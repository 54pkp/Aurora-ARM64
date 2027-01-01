//! Listen to window transitions from the private compositor only. Ignore
//! titles. Never read command lines or process environments. Commands use a
//! separate request/reply socket and fixed selectors with numeric IDs.
use super::{
    Result,
    focus::{
        Process, Reason, StackingDrop, View, Watch,
        split::{Lease, Plan, RESTORE_WAIT},
    },
    scanout_guard::{PresentOutcome, PresentationHealth, ScanoutWatchdog, SwapchainRecoveryAction},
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
const SEND_TICK: u32 = 10;
pub(super) const REPAINT_TICK_PAYLOAD: &str = "aurora-repaint";
const WORKSPACE: u32 = 0x80000000;
const OUTPUT: u32 = 0x80000001;
const WINDOW: u32 = 0x80000003;
const MENU_BINDING: u32 = 0x80000005;
const MENU_TICK: u32 = 0x80000007;

// Negative authority only. Do not dispatch input, keep payloads, accept the
// initial subscription tick, or treat ordinary navigation as opening a menu.
fn explicit_menu_visit(kind: u32, event: &Value) -> bool {
    match kind {
        MENU_BINDING if event["change"] == "run" =>
            matches!(event["binding"]["command"].as_str(), Some("nop aurora-guide" | "nop aurora-qam")),
        MENU_TICK if event["first"] == false =>
            matches!(event["payload"].as_str(), Some("aurora-guide" | "aurora-qam")),
        _ => false,
    }
}

/// Coalesce the initial layout burst after a new mapping or fullscreen exit.
#[cfg(test)]
const DEBOUNCE: Duration = Duration::from_millis(40);
#[cfg(not(test))]
const DEBOUNCE: Duration = Duration::from_millis(85);
/// Cap restore delay in unit tests so async scenarios finish rapidly.
#[cfg(test)]
const RESTORE_DELAY: Duration = Duration::from_millis(20);
#[cfg(test)]
const RESTORE_WAIT_RETRY: Duration = Duration::from_millis(200);
#[cfg(not(test))]
const RESTORE_WAIT_RETRY: Duration = Duration::from_millis(250);
const RESTORE_WINDOW: Duration = Duration::from_secs(15);

// Retain the lease after the timed budget: a new workspace/window event can
// still wake the planner. One attempt at the deadline is permitted; no spin.
fn restore_backoff(elapsed: Duration, retries: u8) -> Option<Duration> {
    let left = RESTORE_WINDOW.checked_sub(elapsed)?;
    if left.is_zero() { return None; }
    Some((RESTORE_WAIT_RETRY * (1u32 << retries.min(3))).min(Duration::from_secs(1)).min(left))
}
const ACTION_TIMEOUT: Duration = Duration::from_millis(800);
const MAX_CONSECUTIVE_TIMEOUTS: u32 = 3;
#[cfg(any(test, target_os = "linux"))]
const RECONNECT_BACKOFF_MS: [u64; 5] = [100, 250, 500, 1000, 2000];
#[cfg(target_os = "linux")]
const MAX_RECONNECT_ATTEMPTS: usize = 30;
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
    // Some: this exact late mapping already passed its original bounded poll.
    LateNative(Option<Reason>),
    Park(View),
    RefocusParked(View),
    Restore,
}

struct Restore {
    /// When the game window closed. The scope wait is bounded from here, so
    /// re-reading the tree on unrelated events cannot postpone it.
    since: Instant,
}

enum Outcome {
    Parked(Lease),
    Promoted(View),
    RetryNative(Reason),
    RetryLateNative,
    RecheckAfterFrame { reason: Reason, late: bool },
    Restore(RestoreFlow),
}

enum RestoreFlow {
    /// The leased launcher is back on its workspace or no longer ours to
    /// manage. Stop holding the lease.
    Release { foreground: bool },
    /// The user is using the home workspace, another window is in the way, the
    /// output is not ready, or the tree changed while we looked. Keep the
    /// lease and retry from the next relevant event.
    Wait,
}

const MAGIC: &[u8; 6] = b"i3-ipc";
const ODIN_OWNER: u32 = 0x4f44_494e;

// Only the authenticated OWNER stream carries these states. Menu (3) restores
// brightness early without claiming LUT removal or retiring the stream; fault (2) is terminal.
// An idle stream carries no timer or polling; a started frame must finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeadroomEdge {
    On,
    Off,
    Menu(u64),
}

pub(super) async fn headroom_transition<S: AsyncRead + Unpin>(s: &mut S) -> Result<HeadroomEdge> {
    let mut header = [0u8; 14];
    s.read_exact(&mut header[..1]).await?;
    if header[0] != MAGIC[0] {
        return Err("invalid headroom frame".into());
    }
    tokio::time::timeout(IPC_READ_TIMEOUT, async {
        s.read_exact(&mut header[1..]).await?;
        let (len, kind) = decode_header(&header)?;
        if kind != ODIN_OWNER || !(1..=21).contains(&len) {
            return Err("invalid headroom frame".into());
        }
        let mut body = [0u8; 21];
        s.read_exact(&mut body[..len]).await?;
        match &body[..len] {
            b"1" => Ok(HeadroomEdge::On),
            b"0" | b"3" => Ok(HeadroomEdge::Off), // old one-byte PAUSE has no receipt
            b"2" => Err("headroom fault".into()),
            [b'P', digits @ ..] if matches!(digits.first(), Some(b'1'..=b'9'))
                && digits.iter().all(u8::is_ascii_digit) => {
                    Ok(HeadroomEdge::Menu(std::str::from_utf8(digits)?.parse::<u64>()?))
                }
            _ => Err("invalid headroom state".into()),
        }
    }).await?
}

// One-way reply on the same authenticated OWNER stream, never a public IPC tick.
pub(super) async fn menu_readback<W: AsyncWrite + Unpin>(s: &mut W, serial: u64, proven: bool) -> Result<()> {
    let payload = format!("{}{serial}", if proven { 'R' } else { 'N' });
    let packet = encode_ipc_request(ODIN_OWNER, &payload)?;
    tokio::time::timeout(IPC_WRITE_TIMEOUT, s.write_all(&packet)).await??;
    Ok(())
}

async fn recv_header<S: AsyncRead + Unpin>(s: &mut S) -> Result<(usize, u32)> {
    let mut header = [0; 14];
    s.read_exact(&mut header).await?;
    decode_header(&header)
}

fn decode_header(header: &[u8; 14]) -> Result<(usize, u32)> {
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

fn encode_ipc_request(kind: u32, body: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(14 + body.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&u32::try_from(body.len())?.to_ne_bytes());
    bytes.extend_from_slice(&kind.to_ne_bytes());
    bytes.extend_from_slice(body.as_bytes());
    Ok(bytes)
}

async fn request_with_timeout<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    kind: u32,
    body: &str,
    write_timeout: Duration,
    read_timeout: Duration,
) -> Result<Value> {
    let bytes = encode_ipc_request(kind, body)?;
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

/// Paired G22 protocol v1 names one exact built-in Uniform table epoch and
/// the only Phase-1 reviewed selections (Stock and SoftHighlights). This is
/// not an output or input authority; Sway owns admission and per-flip proof.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedHdrProfile {
    pub(crate) version: u8,
    pub(crate) output: u64,
    pub(crate) activation: u64,
    pub(crate) binding: u64,
    pub(crate) revision: u64,
    pub(crate) selected: u8,
    #[serde(deserialize_with = "deserialize_hdr_applied")]
    pub(crate) applied: Option<u8>,
    #[serde(deserialize_with = "deserialize_hdr_applied")]
    pub(crate) confirmed: Option<u8>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn deserialize_hdr_applied<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u8>, D::Error> {
    <Option<u8> as serde::Deserialize>::deserialize(d)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl ManagedHdrProfile {
    pub(crate) fn valid(self) -> bool {
        self.version == 1
            && self.output != 0
            && self.activation != 0
            && self.binding != 0
            && self.revision >= self.binding
            && self.selected <= 1
            && self.applied.is_none_or(|applied| applied == self.selected && self.confirmed == Some(applied))
            && self.confirmed.is_none_or(|confirmed| confirmed == self.selected)
    }

    pub(crate) fn unconfirmed(mut self) -> Self {
        self.applied = None;
        self.confirmed = None;
        self
    }

    pub(crate) fn same_binding(self, other: Self) -> bool {
        (self.version, self.output, self.activation, self.binding)
            == (other.version, other.output, other.activation, other.binding)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) async fn managed_hdr_profile<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut S,
    edit: Option<(ManagedHdrProfile, u8)>,
) -> Option<ManagedHdrProfile> {
    let body = match edit {
        Some((s, v)) if s.valid() && v <= 1 && v != s.selected => format!(
            "G22_SET1 {} {} {} {} {} {}",
            s.version,
            s.output,
            s.activation,
            s.binding,
            s.revision,
            v + 1
        ),
        Some(_) => return None,
        None => "G22_PROFILE1".into(),
    };
    let packet = encode_ipc_request(ODIN_OWNER, &body).ok()?;
    let mut out = tokio::time::timeout(Duration::from_millis(350), async {
        socket.write_all(&packet).await.ok()?;
        socket.flush().await.ok()?;
        let (len, kind) = recv_header(socket).await.ok()?;
        if kind != ODIN_OWNER || !(2..=255).contains(&len) {
            return None;
        }
        let mut reply = vec![0u8; len];
        socket.read_exact(&mut reply).await.ok()?;
        if !reply.starts_with(b"{") {
            return None;
        }
        let proof: ManagedHdrProfile = serde_json::from_slice(&reply).ok()?;
        proof.valid().then_some(proof)
    })
    .await
    .ok()
    .flatten()?;
    if let Some((old, requested)) = edit {
        if !old.same_binding(out) || out.revision <= old.revision || out.selected != requested {
            return None;
        }
        // Even a positive SET receipt acknowledges only the selection.
        // Only a separate fresh GET after the physical flip can show Applied.
        out = out.unconfirmed();
    }
    Some(out)
}

#[cfg(test)]
mod managed_hdr_profile_tests {
    use super::*;

    const STOCK: &str = r#"{"version":1,"output":7,"activation":9,"binding":11,"revision":13,"selected":0,"applied":0,"confirmed":0}"#;
    const SOFT: &str = r#"{"version":1,"output":7,"activation":9,"binding":11,"revision":14,"selected":1,"applied":1,"confirmed":1}"#;

    async fn exchange(body: &str, reply: &str, edit: Option<(ManagedHdrProfile, u8)>) -> Option<ManagedHdrProfile> {
        let (mut client, mut server) = tokio::io::duplex(512);
        let server = async {
            let expected = encode_ipc_request(ODIN_OWNER, body).unwrap();
            let mut request = vec![0; expected.len()];
            server.read_exact(&mut request).await.unwrap();
            assert_eq!(request, expected);
            server.write_all(&encode_ipc_request(ODIN_OWNER, reply).unwrap()).await.unwrap();
        };
        tokio::join!(server, managed_hdr_profile(&mut client, edit)).1
    }

    #[tokio::test]
    async fn managed_hdr_set_ack_is_pending_and_only_a_separate_exact_get_can_confirm() {
        let stock = exchange("G22_PROFILE1", STOCK, None).await.unwrap();
        let selected = exchange("G22_SET1 1 7 9 11 13 2", SOFT, Some((stock, 1))).await.unwrap();
        assert_eq!((selected.selected, selected.applied, selected.confirmed), (1, None, None));
        let confirmed = exchange("G22_PROFILE1", SOFT, None).await.unwrap();
        assert_eq!((confirmed.selected, confirmed.applied, confirmed.confirmed), (1, Some(1), Some(1)));
        let restored = STOCK.replace("\"revision\":13", "\"revision\":15");
        let pending_stock = exchange("G22_SET1 1 7 9 11 14 1", &restored, Some((confirmed, 0))).await.unwrap();
        assert_eq!((pending_stock.selected, pending_stock.applied, pending_stock.confirmed), (0, None, None));
        let confirmed_stock = exchange("G22_PROFILE1", &restored, None).await.unwrap();
        assert_eq!((confirmed_stock.selected, confirmed_stock.applied), (0, Some(0)));
    }

    #[tokio::test]
    async fn managed_hdr_rejects_unknown_old_wrong_generation_and_contradictory_feedback() {
        let stock: ManagedHdrProfile = serde_json::from_str(STOCK).unwrap();
        for wrong in [
            SOFT.replace("\"version\":1", "\"version\":2"),
            SOFT.replace("\"output\":7", "\"output\":8"),
            SOFT.replace("\"activation\":9", "\"activation\":10"),
            SOFT.replace("\"binding\":11", "\"binding\":12"),
            SOFT.replace("\"revision\":14", "\"revision\":13"),
            SOFT.replace("\"applied\":1", "\"applied\":0"),
            SOFT.replace(",\"applied\":1", ""),
            SOFT.replace("\"version\":1", "\"version\":1,\"version\":1"),
            SOFT.replace("\"confirmed\":1", "\"confirmed\":null"),
        ] {
            assert!(exchange("G22_SET1 1 7 9 11 13 2", &wrong, Some((stock, 1))).await.is_none(), "{wrong}");
        }
        assert!(exchange("G22_PROFILE1", "{}", None).await.is_none());
        // Out-of-range mapping ID (> 1) or no-op same selection never writes wire bytes.
        let (mut client, _server) = tokio::io::duplex(64);
        assert!(managed_hdr_profile(&mut client, Some((stock, 2))).await.is_none());
        assert!(managed_hdr_profile(&mut client, Some((stock, 0))).await.is_none());
    }
}

/// SEND_TICK accepts a raw fixed UTF-8 body, not a RUN_COMMAND or JSON string.
async fn send_repaint_tick<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<bool> {
    let reply = request(s, SEND_TICK, REPAINT_TICK_PAYLOAD).await?;
    reply.get("success").and_then(Value::as_bool).ok_or_else(|| "malformed Sway SEND_TICK receipt".into())
}

async fn run_command<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, cmd: &str) -> Result<Value> {
    if super::command_toggles_dpms(cmd) {
        return Err("refusing DPMS or output power toggle on Odin 3 DSI panel".into());
    }
    request(s, RUN_COMMAND, cmd).await
}

/// Every step is separately acknowledged and uses both numeric selectors.
async fn view_command<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, v: View, op: &str) -> Result<bool> {
    let reply = run_command(s, &format!("[con_id={} pid={}] {op}", v.id, v.pid)).await?;
    Ok(reply.as_array().is_some_and(|rows| !rows.is_empty() && rows.iter().all(|r| r["success"] == true)))
}

// Sway 1.12 replaces the old workspace fullscreen in cmd_fullscreen.
// cmd_focus releases an obstructing fullscreen for a non-fullscreen
// companion. Always address the destination alone, so an unmap before
// dispatch cannot leave the previously covered window demoted.
pub(super) async fn present_owned<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S, v: View, main: bool,
) -> Result<bool> {
    let op = if main { "border none, fullscreen enable" } else { "border none, focus" };
    view_command(s, v, op).await
}

pub(super) async fn outputs<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<Value> {
    request(s, GET_OUTPUTS, "").await
}

// The supervisor's WINDOW/WORKSPACE/OUTPUT stream is in another process.
// The launcher display broker needs its own observation-only stream; never
// use the supervisor's self-healing command initialization here.
pub(super) async fn subscribe_display_output<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<()> {
    let response = request(s, SUBSCRIBE, r#"["output"]"#).await?;
    if response["success"] != true { return Err("display output subscription refused".into()); }
    Ok(())
}

pub(super) async fn next_display_output<S: AsyncRead + Unpin>(s: &mut S) -> Result<()> {
    // Idle observation may sleep indefinitely. Once a packet starts, require
    // the entire header and body within the bounded timeout, or retire it.
    let mut header = [0; 14];
    s.read_exact(&mut header[..1]).await?;
    tokio::time::timeout(IPC_READ_TIMEOUT, async {
        s.read_exact(&mut header[1..]).await?;
        let (len, kind) = decode_header(&header)?;
        if kind != OUTPUT { return Err("unexpected display event".into()); }
        let _ = recv_body(s, len).await?;
        Ok(())
    }).await.map_err(|_| -> Box<dyn std::error::Error> { "display event frame timed out".into() })?
}

pub(super) async fn window_tree<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S) -> Result<Value> {
    request(s, GET_TREE, "").await
}

/// The current private compositor is authenticated by SO_PEERCRED. These GETs
/// are read-only observations, not the missing compositor scene authorization.
pub(super) async fn recording_candidate_connection(path: &str, sway: u32) -> Result<UnixStream> {
    connect_verified_socket(path, sway, "recording observation").await
}

pub(super) async fn recording_candidate_snapshot(s: &mut UnixStream) -> std::result::Result<(Value, Value, Value), String> {
    const GET_SEATS: u32 = 101;
    // Keep each IPC error local to its completed await; the observation is
    // spawned on a Send task and failure must remain no candidate.
    let tree = window_tree(s).await.map_err(|e| e.to_string())?;
    let output = outputs(s).await.map_err(|e| e.to_string())?;
    let seats = request(s, GET_SEATS, "").await.map_err(|e| e.to_string())?;
    Ok((tree, output, seats))
}

/// Runtime-valid Sway IPC command preventing Wine/Proton popups or layer-shell
/// focus shifts from breaking fullscreen into a side-by-side split layout.
/// Sway uses "stacking" in commands and "stacked" on the wire.
const SELF_HEAL_POPUP_CMD: &str = "popup_during_fullscreen smart";
const EMPTY_WS_LAYOUT: &str = "layout stacking";
const DEFAULT_LAUNCHER_APP_ID: &str = "SteamInRust";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StackingSelfHealPlan {
    workspace_id: Option<u64>,
    workspace_output: Option<String>,
    launcher_pid: Option<u32>,
    launcher_app_id: String,
    verified_at_read: bool,
    pub(super) workspace_1_layout: Option<String>,
    pub(super) workspace_1_populated: bool,
    pub(super) workspace_1_needs_stacking: bool,
    pub(super) commands: Vec<String>,
}

// GET_TREE coordinates are logical and may have a nonzero origin. Missing
// fields, fractional values and empty modes cannot witness a fullscreen leaf.
fn logical_rect(node: &Value) -> Option<[i64; 4]> {
    let r = &node["rect"];
    let rect = [
        r["x"].as_i64()?, r["y"].as_i64()?,
        r["width"].as_i64()?, r["height"].as_i64()?,
    ];
    (rect[2] > 0 && rect[3] > 0).then_some(rect)
}

// Only the supervised nested compositor has a fixed, known 1080p surface.
fn odin_rect(node: &Value) -> bool {
    logical_rect(node) == Some([0, 0, 1920, 1080])
}

fn managed_workspace_output(name: &str) -> bool {
    name == "HEADLESS-1" || (name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && ["DSI-", "eDP-", "DP-", "HDMI-", "DVI-", "VGA-"].iter()
            .any(|prefix| name.strip_prefix(*prefix).is_some_and(|tail| !tail.is_empty())))
}

// GET_TREE has no workspace.visible. Bind the workspace to its real output,
// not the focused client (a layer surface can temporarily own input).
pub(super) fn active_workspace_one(tree: &Value) -> Option<&Value> {
    workspace_on(tree, None)
}

fn workspace_on<'a>(tree: &'a Value, nested: Option<&str>) -> Option<&'a Value> {
    if tree["type"] != "root" { return None; }
    let outputs = tree["nodes"].as_array()?;
    if outputs.iter().filter(|o| o["type"] == "output" && o["active"] == true).count() != 1 {
        return None;
    }
    let mut found = None;
    for output in outputs {
        if output["type"] != "output" { continue; }
        for ws in output["nodes"].as_array()? {
            if ws["type"] != "workspace" || ws["name"] != "1" { continue; }
            if found.is_some() || output["active"] != true || output["current_workspace"] != "1"
                || !match nested {
                    Some(name) => output["name"] == name && odin_rect(output),
                    None => managed_workspace_output(output["name"].as_str()?),
                }
                || ws["output"] != output["name"] || ws["visible"] == false
                || ws["id"].as_u64()? == 0 || logical_rect(ws)? != logical_rect(output)?
            { return None; }
            found = Some(ws);
        }
    }
    found
}

fn stacked_scene(ws: &Value) -> bool {
    fn matches_stack(node: &Value, bounds: [i64; 4]) -> bool {
        let Some(children) = node["nodes"].as_array() else { return false };
        if node["type"] == "workspace" || !children.is_empty() {
            return node["layout"] == "stacked" && children.iter().all(|child|
                child["type"] == "con" && matches_stack(child, bounds));
        }
        node["visible"] == false || (node["visible"] == true && (logical_rect(node) == Some(bounds)
            || (node["rect"]["width"] == 1 && node["rect"]["height"] == 1)))
    }
    // workspace_on already bound the workspace to its unique active output.
    ws["type"] == "workspace" && logical_rect(ws).is_some_and(|bounds| matches_stack(ws, bounds))
}

fn empty_current_workspace(tree: &Value) -> Option<&Value> {
    let ws = active_workspace_one(tree)?;
    (ws["focused"] == true && ws["nodes"].as_array()?.is_empty()
        && ws["floating_nodes"].as_array()?.is_empty()).then_some(ws)
}

/// Only before launch on the credential-checked private compositor. An
/// unqualified command targets the already focused *empty workspace* itself.
/// Never change focus, cancel fullscreen or run this on reconnect.
async fn prepare_empty_workspace<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S) -> Result<bool> {
    let before = window_tree(commands).await?;
    let Some(ws) = empty_current_workspace(&before) else { return Ok(false) };
    match ws["layout"].as_str() {
        Some("stacked") => return Ok(true),
        Some("splith" | "splitv" | "tabbed") => (),
        _ => return Ok(false),
    }
    let reply = run_command(commands, EMPTY_WS_LAYOUT).await?;
    if !reply.as_array().is_some_and(|r| r.len() == 1 && r[0]["success"] == true) {
        return Ok(false);
    }
    let after = window_tree(commands).await?;
    Ok(empty_current_workspace(&after).is_some_and(|fresh|
        fresh["id"] == ws["id"] && fresh["output"] == ws["output"] && stacked_scene(fresh)))
}

// Sway changes a selected container's *parent*. For a split root with
// siblings this can only wrap them; a fresh readback must still reject the
// split root. Never wrap an already solitary stack again. Match the exact
// workspace again at dispatch so a reparented or floated anchor is not changed.
fn collect_layout_repairs(node: &Value, commands: &mut Vec<String>) {
    let Some(children) = node["nodes"].as_array() else { return };
    if matches!(node["layout"].as_str(), Some("splith" | "splitv" | "tabbed"))
        && (node["type"] == "con" || children.len() > 1)
        && let Some(first) = children.first().filter(|n| n["type"] == "con")
        && let Some(id) = first["id"].as_u64().filter(|&i| i > 0 && i <= i32::MAX as u64)
    {
        commands.push(format!(r#"[con_id={id} workspace="^1$" tiling] layout stacking"#));
    }
    for child in children {
        collect_layout_repairs(child, commands);
    }
}

fn is_game_identifier(s: &str) -> bool {
    s.starts_with("steam_app_")
        || s.as_bytes()
            .last_chunk::<4>()
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b".exe"))
}

fn is_tiling_game_container(node: &Value, launcher_pid: Option<u32>, launcher_app_id: &str) -> bool {
    if node["type"] != "con" {
        return false;
    }
    let Some(view) = View::from(node) else {
        return false;
    };
    if launcher_pid == Some(view.pid) || node["app_id"].as_str() == Some(launcher_app_id) {
        return false;
    }
    if let (Some(w), Some(h)) = (node["rect"]["width"].as_u64(), node["rect"]["height"].as_u64())
        && w <= 1
        && h <= 1
    {
        return false;
    }
    let shell = node["shell"].as_str();
    let app_id = node["app_id"].as_str().unwrap_or("");
    let class = node["window_properties"]["class"].as_str().unwrap_or("");
    let has_proton_mark = node["marks"]
        .as_array()
        .is_some_and(|marks| marks.iter().any(|m| m.as_str() == Some("proton-game")));
    shell == Some("xwayland")
        || is_game_identifier(app_id)
        || is_game_identifier(class)
        || has_proton_mark
        || (shell == Some("xdg_shell") && !app_id.is_empty())
}

fn collect_ws1_self_heal_targets(
    node: &Value,
    launcher_pid: Option<u32>,
    launcher_app_id: &str,
    bordered_games: &mut Vec<View>,
) {
    let children = node["nodes"].as_array();
    if node["type"] == "con" {
        if is_tiling_game_container(node, launcher_pid, launcher_app_id)
            && node["border"].as_str() != Some("none")
            && let Some(view) = View::from(node)
        {
            bordered_games.push(view);
        }
    }
    if let Some(arr) = children {
        for child in arr {
            collect_ws1_self_heal_targets(
                child,
                launcher_pid,
                launcher_app_id,
                bordered_games,
            );
        }
    }
}

/// Inspect a real active Odin workspace; a command plan is never proof of a repaired layout.
pub(super) fn plan_workspace_stacking_self_heal(
    tree: &Value,
    launcher_pid: Option<u32>,
    launcher_app_id: &str,
) -> StackingSelfHealPlan {
    let Some(ws1) = active_workspace_one(tree) else {
        return StackingSelfHealPlan {
            workspace_id: None,
            workspace_output: None,
            launcher_pid,
            launcher_app_id: launcher_app_id.to_owned(),
            verified_at_read: false,
            workspace_1_layout: None,
            workspace_1_populated: false,
            workspace_1_needs_stacking: false,
            commands: Vec::new(),
        };
    };
    let workspace_1_layout = ws1["layout"].as_str().map(str::to_owned);
    let workspace_1_populated = ws1["nodes"].as_array().is_some_and(|n| !n.is_empty());
    let mut commands = Vec::new();
    collect_layout_repairs(ws1, &mut commands);
    let mut bordered_games = Vec::new();
    if let Some(children) = ws1["nodes"].as_array() {
        for child in children {
            collect_ws1_self_heal_targets(
                child,
                launcher_pid,
                launcher_app_id,
                &mut bordered_games,
            );
        }
    }

    for view in &bordered_games {
        commands.push(format!(r#"[con_id={} pid={} workspace="^1$" tiling] border none"#,view.id,view.pid));
    }

    StackingSelfHealPlan {
        workspace_id: ws1["id"].as_u64(),
        workspace_output: ws1["output"].as_str().map(str::to_owned),
        launcher_pid,
        launcher_app_id: launcher_app_id.to_owned(),
        verified_at_read: stacked_scene(ws1) && bordered_games.is_empty(),
        workspace_1_layout,
        workspace_1_populated,
        workspace_1_needs_stacking: !stacked_scene(ws1),
        commands,
    }
}

async fn apply_stacking_self_heal_plan<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    plan: &StackingSelfHealPlan,
) -> Result<bool> {
    let mut all_accepted = true;
    for cmd in &plan.commands {
        debug_assert!(!super::command_toggles_dpms(cmd));
        let reply = run_command(commands, cmd).await?;
        let accepted = reply
            .as_array()
            .is_some_and(|rows| !rows.is_empty() && rows.iter().all(|r| r["success"] == true));
        if !accepted {
            all_accepted = false;
            eprintln!("aurora-sway: layout self-heal command not applied ({cmd}): {reply}");
        }
    }
    if !all_accepted { return Ok(false); }
    if plan.commands.is_empty() { return Ok(plan.verified_at_read); }
    let fresh = window_tree(commands).await?;
    // Rebuild the read-only plan from the exact active output/workspace and
    // original launcher identity. An ACK does not prove borders disappeared,
    // and another output's otherwise healthy stack cannot satisfy this repair.
    let observed = plan_workspace_stacking_self_heal(
        &fresh, plan.launcher_pid, &plan.launcher_app_id,
    );
    Ok(observed.workspace_id == plan.workspace_id
        && observed.workspace_output == plan.workspace_output
        && observed.verified_at_read && observed.commands.is_empty())
}

fn stacking_drop_plan<F:Fn(u32)->Option<Process>>(tree:&Value,watch:&Watch<F>,drop:StackingDrop)
    ->Option<(Vec<String>,bool)> {
    let (ws,node)=watch.stacking_drop_workspace(tree,drop)?;
    let layout=ws["layout"].as_str()?;
    if !matches!(layout,"stacked"|"splith"|"splitv"|"tabbed"){return None;}
    let mut commands=Vec::new();
    collect_layout_repairs(ws, &mut commands);
    if node["border"]!="none" {
        commands.push(format!(r#"[con_id={} pid={} workspace="^1$" tiling] border none"#,drop.view.id,drop.view.pid));
    }
    // Geometry is a readback, not a mutation target. Check exact origin and
    // size of the real workspace; don't equate a successful ACK with a frame.
    let full_rect=["x","y","width","height"].into_iter().all(|field|
        ws["rect"][field].as_i64().is_some() && ws["rect"][field]==node["rect"][field]);
    let healthy=commands.is_empty() && full_rect && stacked_scene(ws);
    Some((commands,healthy))
}

async fn repair_stacking_drop<F:Fn(u32)->Option<Process>,S:AsyncRead+AsyncWrite+Unpin>(
    commands:&mut S,watch:&Watch<F>,drop:StackingDrop)->Result<bool> {
    let tree=window_tree(commands).await?;
    let Some((plan,healthy))=stacking_drop_plan(&tree,watch,drop) else{return Ok(false);};
    if plan.is_empty(){return Ok(healthy);}
    // At most one plan for the observed edge. Never move/focus/fullscreen,
    // poll a timer, or resend after a rejected or uncertain command.
    for cmd in plan {
        if watch.stacking_drop_workspace(&tree,drop).is_none(){return Ok(false);}
        let reply=run_command(commands,&cmd).await?;
        if !reply.as_array().is_some_and(|rows|!rows.is_empty() && rows.iter().all(|r|r["success"]==true)) {
            eprintln!("aurora-sway: fullscreen-drop layout command rejected; no automatic retry");
            return Ok(false);
        }
    }
    let verified=stacking_drop_plan(&window_tree(commands).await?,watch,drop)
        .is_some_and(|(remaining,healthy)|remaining.is_empty() && healthy);
    if !verified {
        eprintln!("aurora-sway: fullscreen-drop stacking/geometry not confirmed by GET_TREE; no automatic retry");
    }
    Ok(verified)
}

#[derive(Debug)]
pub(super) struct StackingSelfHealReceipt {
    plan: StackingSelfHealPlan,
    popup_accepted: bool,
    layout_verified: bool,
}

impl StackingSelfHealReceipt {
    fn verified(&self) -> bool {
        self.popup_accepted && self.layout_verified
    }
}

/// Idempotently enforce runtime-valid anti-split-screen Sway IPC invariants on
/// startup/connect/reconnect:
/// 1. `popup_during_fullscreen smart`
/// 2. `GET_TREE` inspection -> anchored workspace-1 tiling layout if `splith`/`splitv`
///    plus `border none` on tiling game containers.
/// Never emits config-only `workspace_layout` or any DPMS/output power command.
pub(super) async fn self_heal_compositor_layout<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    launcher_pid: Option<u32>,
    launcher_app_id: &str,
) -> Result<StackingSelfHealReceipt> {
    debug_assert!(!super::command_toggles_dpms(SELF_HEAL_POPUP_CMD));
    let popup_reply = run_command(commands, SELF_HEAL_POPUP_CMD).await?;
    let popup_accepted = popup_reply
        .as_array()
        .is_some_and(|rows| rows.len() == 1 && rows[0]["success"] == true);
    if !popup_accepted {
        eprintln!(
            "aurora-sway: self-heal command not applied ({SELF_HEAL_POPUP_CMD}): {popup_reply}"
        );
    }
    let tree = window_tree(commands).await?;
    let plan = plan_workspace_stacking_self_heal(&tree, launcher_pid, launcher_app_id);
    let layout_verified = apply_stacking_self_heal_plan(commands, &plan).await?;
    Ok(StackingSelfHealReceipt { plan, popup_accepted, layout_verified })
}

async fn initialize_ipc_session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    commands: &mut S,
) -> Result<StackingSelfHealReceipt> {
    if request(stream, SUBSCRIBE, r#"["window","workspace","output","binding","tick"]"#).await?["success"] != true {
        return Err("window event subscription failed".into());
    }
    tokio::time::timeout(
        ACTION_TIMEOUT,
        self_heal_compositor_layout(commands, None, DEFAULT_LAUNCHER_APP_ID),
    )
    .await
    .map_err(|_| -> Box<dyn std::error::Error> { "startup layout self-heal timed out".into() })?
}

pub(super) trait CommandSocket: AsyncRead + AsyncWrite + Unpin + Sized {
    #[cfg(target_os = "linux")]
    fn reconnect_command_socket(
        target: Option<&(String, u32)>,
    ) -> impl std::future::Future<Output = Option<Result<Self>>> {
        let _ = target;
        async { None }
    }
}

#[cfg(target_os = "linux")]
async fn connect_verified_socket(path: &str, pid: u32, role: &str) -> Result<UnixStream> {
    let fd = tokio::time::timeout(IPC_CONNECT_TIMEOUT, UnixStream::connect(path))
        .await
        .map_err(|_| format!("Sway IPC {role} socket connect timed out"))??;
    let cred = fd.peer_cred()?;
    // SAFETY: geteuid has no preconditions.
    if cred.pid() != Some(pid as i32) || cred.uid() != unsafe { libc::geteuid() } {
        return Err("IPC peer changed".into());
    }
    Ok(fd)
}

// Nominate only the exact managed Aurora PID. No game id, BIND, AUTO_SDR,
// color/headroom switch or output command belongs on this stream. An ACK
// attests the parent/child identity only, never a game ticket or a flip.
async fn sdr_owner_lease<S: AsyncRead + AsyncWrite + Unpin>(mut socket: S, app: u32) -> Result<()> {
    if !(2..=i32::MAX as u32).contains(&app) {
        return Err("invalid managed Aurora PID".into());
    }
    let packet = encode_ipc_request(ODIN_OWNER, &format!("TEAR_OWNER1 {app}"))?;
    tokio::time::timeout(IPC_WRITE_TIMEOUT, async {
        socket.write_all(&packet).await?;
        socket.flush().await
    }).await??;
    let bytes = tokio::time::timeout(IPC_READ_TIMEOUT, async {
        let (len, kind) = recv_header(&mut socket).await?;
        if kind != ODIN_OWNER || !(1..=128).contains(&len) {
            return Err("unexpected SDR supervisor receipt".into());
        }
        let mut body = vec![0; len];
        socket.read_exact(&mut body).await?;
        Ok::<_, Box<dyn std::error::Error>>(body)
    }).await??;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ack { success: bool }
    // JSON struct deserializers may also accept a positional array. Require
    // an actual object; the typed pass rejects duplicate/unknown fields.
    if !bytes.iter().copied().filter(|b| !b.is_ascii_whitespace()).take(2).eq(b"[{".iter().copied())
        || !matches!(serde_json::from_slice::<[Ack; 1]>(&bytes), Ok([Ack { success: true }]))
    {
        return Err("SDR supervisor identity not accepted".into());
    }
    // No further messages are supported. EOF, error, unexpected bytes,
    // or cancellation by the supervisor all release just this connection.
    let _ = socket.read(&mut [0u8; 1]).await;
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) async fn hold_sdr_tear_owner(path: &str, sway: u32, app: u32) {
    // Never demote to another socket, to an unauthenticated BIND or to
    // global allow_tearing on rejection, timeout or older compositors.
    if let Ok(socket) = connect_verified_socket(path, sway, "SDR supervisor").await {
        let _ = sdr_owner_lease(socket, app).await;
    }
    std::future::pending::<()>().await
}

#[cfg(target_os = "linux")]
pub(super) async fn register_hdr_owner(path: &str, sway: u32, app: u32, selected: Option<u32>) -> Result<UnixStream> {
    let mut socket = connect_verified_socket(path, sway, "native HDR owner").await?;
    let owner = match selected {
        Some(id) => format!("OWNER {app} {id}"),
        None => format!("OWNER {app}"),
    };
    let reply = request(&mut socket, ODIN_OWNER, &owner).await?;
    if reply != serde_json::json!([{"success": true}]) {
        return Err("native HDR owner refused".into());
    }
    Ok(socket)
}

#[cfg(target_os = "linux")]
impl CommandSocket for UnixStream {
    async fn reconnect_command_socket(target: Option<&(String, u32)>) -> Option<Result<Self>> {
        let (path, pid) = target?;
        Some(connect_verified_socket(path, *pid, "command").await)
    }
}

#[cfg(test)]
impl CommandSocket for tokio::io::DuplexStream {}

pub(super) struct Events<S> {
    stream: S,
    commands: S,
    #[cfg(target_os = "linux")]
    reconnect: Option<(String, u32)>,
    #[cfg(test)]
    reconnect_commands_override: Option<Box<dyn FnMut() -> Option<S>>>,
    #[cfg(test)]
    stacking_drop_fixture: bool,
}

#[cfg(test)]
impl<S> Events<S> {
    pub(super) fn mock_connection(stream: S, commands: S) -> Self {
        Self {
            stream,
            commands,
            #[cfg(target_os = "linux")]
            reconnect: None,
            reconnect_commands_override: None,
            stacking_drop_fixture:false,
        }
    }

    fn with_stacking_drop_fixture(mut self)->Self {
        self.stacking_drop_fixture=true;
        self
    }

    pub(super) fn with_command_reconnector(
        mut self,
        reconnector: impl FnMut() -> Option<S> + 'static,
    ) -> Self {
        self.reconnect_commands_override = Some(Box::new(reconnector));
        self
    }
}

#[cfg(any(test, target_os = "linux"))]
fn reconnect_backoff(attempt: usize) -> Duration {
    let idx = attempt.min(RECONNECT_BACKOFF_MS.len() - 1);
    Duration::from_millis(RECONNECT_BACKOFF_MS[idx])
}

fn is_transient_timeout_error(err: &(dyn std::error::Error + 'static)) -> bool {
    let msg = err.to_string();
    msg.contains("timed out") || msg.contains("deadline has elapsed")
}

fn log_watchdog_action(context: &str, action: SwapchainRecoveryAction, watchdog: &ScanoutWatchdog) {
    let summary = watchdog.health_summary();
    let health = match summary.health {
        PresentationHealth::Healthy => "healthy",
        PresentationHealth::Degraded => "degraded",
        PresentationHealth::Critical => "critical",
    };
    match action {
        SwapchainRecoveryAction::None => {}
        SwapchainRecoveryAction::RecreateNow => {
            eprintln!("aurora-sway: scanout watchdog ({context}, {health}): recreate requested");
        }
        SwapchainRecoveryAction::BackoffMs(ms) => {
            eprintln!(
                "aurora-sway: scanout watchdog ({context}, {health}): backing off {ms}ms (timeouts={}, recreates={})",
                summary.consecutive_timeouts, summary.consecutive_recreate_events
            );
        }
        SwapchainRecoveryAction::RequestCompositorRepaint => {
            eprintln!(
                "aurora-sway: scanout watchdog ({context}, {health}): blank-frame deadline tripped (recoveries={})",
                summary.blank_frame_recoveries
            );
        }
        SwapchainRecoveryAction::FallbackSafeRefresh60Hz => {
            eprintln!(
                "aurora-sway: scanout watchdog ({context}, {health}): recommending safe 60Hz fallback"
            );
        }
    }
}

enum BoundedAction<T> {
    Ok(T),
    TransientTimeout,
}

async fn run_bounded_action<T, Fut>(
    fut: Fut,
    context: &str,
    consecutive_timeouts: &mut u32,
) -> Result<BoundedAction<T>>
where
    Fut: std::future::Future<Output = Result<T>>,
{
    // Control-socket timing is not display timing. Reconnect on real IPC
    // timeouts without escalating an unrelated swapchain or claiming a frame.
    let timed = tokio::time::timeout(ACTION_TIMEOUT, fut).await;
    match timed {
        Ok(Ok(val)) => {
            *consecutive_timeouts = 0;
            // A successful IPC roundtrip confirms a command, not a physical
            // present. It must not cancel a pending blank-frame deadline.
            Ok(BoundedAction::Ok(val))
        }
        Ok(Err(err)) if is_transient_timeout_error(err.as_ref()) => {
            *consecutive_timeouts = consecutive_timeouts.saturating_add(1);
            if *consecutive_timeouts <= MAX_CONSECUTIVE_TIMEOUTS {
                eprintln!(
                    "aurora-sway: transient IPC timeout during {context} ({}/{MAX_CONSECUTIVE_TIMEOUTS}): {err}",
                    *consecutive_timeouts
                );
                Ok(BoundedAction::TransientTimeout)
            } else {
                Err(err)
            }
        }
        Ok(Err(err)) => Err(err),
        Err(_) => {
            *consecutive_timeouts = consecutive_timeouts.saturating_add(1);
            if *consecutive_timeouts <= MAX_CONSECUTIVE_TIMEOUTS {
                eprintln!(
                    "aurora-sway: transient ACTION_TIMEOUT during {context} ({}/{MAX_CONSECUTIVE_TIMEOUTS})",
                    *consecutive_timeouts
                );
                Ok(BoundedAction::TransientTimeout)
            } else {
                Err(format!("Sway IPC {context} timed out consecutively").into())
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Events<UnixStream> {
    pub(super) async fn connect_for_launch(path: &str, pid: u32) -> Result<Self> {
        Self::connect(path, pid, true).await
    }

    async fn connect(path: &str, pid: u32, startup: bool) -> Result<Self> {
        let mut stream = connect_verified_socket(path, pid, "event").await?;
        let mut commands = connect_verified_socket(path, pid, "command").await?;
        if startup && !prepare_empty_workspace(&mut commands).await? {
            return Err("Odin startup: no verified empty stacked workspace 1".into());
        }
        let receipt = initialize_ipc_session(&mut stream, &mut commands).await?;
        // Before the launcher exists, the private compositor must actually
        // accept popup-smart and still show the verified stacked workspace.
        // On reconnect a live game may still be correcting an observed edge;
        // retain observation without claiming success or forcing a retry loop.
        if !receipt.verified() {
            eprintln!(
                "aurora-sway: RE8 layout gate unverified (popup_accepted={}, layout_verified={}, workspace={:?})",
                receipt.popup_accepted, receipt.layout_verified, receipt.plan.workspace_id
            );
            if startup {
                return Err("Odin startup: popup smart or stacked workspace readback unverified".into());
            }
        }
        Ok(Self {
            stream,
            commands,
            reconnect: Some((path.to_owned(), pid)),
            #[cfg(test)]
            reconnect_commands_override: None,
            #[cfg(test)]
            stacking_drop_fixture:false,
        })
    }

    pub(super) async fn follow(self, pid: u32, headless: bool) {
        let enabled = std::env::var_os("AURORA_GAME_FOCUS").as_deref() != Some(std::ffi::OsStr::new("0"));
        let reconnect_target = self.reconnect.clone();
        follow_with_reconnect(
            self,
            pid,
            headless,
            move |p| if enabled { super::focus::process(p, pid) } else { None },
            move || {
                let target = reconnect_target.clone();
                async move {
                    let Some((path, sway_pid)) = target else {
                        return Err("missing Sway IPC reconnect target".into());
                    };
                    Events::connect(&path, sway_pid, false).await
                }
            },
            MAX_RECONNECT_ATTEMPTS,
            None,
        )
        .await;
        std::future::pending::<()>().await
    }
}

#[cfg(any(test, target_os = "linux"))]
async fn follow_with_reconnect<S, Conn, Fut, F>(
    mut events: Events<S>,
    pid: u32,
    headless: bool,
    identify: F,
    mut reconnect_fn: Conn,
    max_attempts: usize,
    backoff_override: Option<Duration>,
) where
    S: CommandSocket,
    Conn: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Events<S>>>,
    F: Fn(u32) -> Option<Process> + Clone,
{
    let mut attempts = 0usize;
    let mut repaint_budget = super::RepaintTickBudget::default();
    let mut watch = Watch::new(pid, identify.clone());
    loop {
        let launcher = watch.launcher_app_id();
        match events.run(pid, &mut watch, headless, &mut repaint_budget).await {
            Ok(()) => {
                eprintln!("aurora-sway: window event stream closed; attempting reconnect");
            }
            Err(e) => {
                // An unavailable window manager interface must never kill games.
                eprintln!("aurora-sway: window events interrupted: {e}");
            }
        }
        let mut needs_reconciliation = true;
        loop {
            if attempts >= max_attempts {
                eprintln!(
                    "aurora-sway: window events stopped after {attempts} failed reconnect attempt(s)"
                );
                return;
            }
            let delay = backoff_override.unwrap_or_else(|| reconnect_backoff(attempts));
            attempts += 1;
            tokio::time::sleep(delay).await;
            match reconnect_fn().await {
                Ok(mut reconnected) => {
                    if std::mem::take(&mut needs_reconciliation) {
                        let synchronized = match tokio::time::timeout(
                            ACTION_TIMEOUT,
                            reconcile_with_snapshot(&mut reconnected.commands, pid, launcher, |tree| {
                                watch.seed_reconnect(tree, Instant::now());
                            }),
                        )
                        .await
                        {
                            Ok(Ok(true)) => {
                                eprintln!(
                                    "aurora-sway: recovered orphaned launcher from workspace 9001 after IPC reconnect"
                                );
                                true
                            }
                            Ok(Ok(false)) => true,
                            Ok(Err(err)) => {
                                eprintln!(
                                    "aurora-sway: workspace 9001 reconciliation failed after reconnect: {err}"
                                );
                                false
                            }
                            Err(_) => {
                                eprintln!(
                                    "aurora-sway: workspace 9001 reconciliation timed out after reconnect"
                                );
                                false
                            }
                        };
                        // A cancelled request can leave a partial frame or a late reply.
                        // Keep the subscription if the command socket can be replaced.
                        if !synchronized {
                            // No usable snapshot: do not carry stale IDs into normal observation.
                            watch = Watch::new(pid, identify.clone());
                        }
                        if !synchronized
                            && !reconnect_commands_after_timeout(
                                &mut reconnected.commands,
                                #[cfg(target_os = "linux")]
                                reconnected.reconnect.as_ref(),
                                #[cfg(test)]
                                &mut reconnected.reconnect_commands_override,
                            )
                            .await
                        {
                            // Drop both sockets if needed. On the fresh pair, resume
                            // observing without replaying a possibly completed move.
                            continue;
                        }
                    }
                    attempts = 0;
                    events = reconnected;
                    break;
                }
                Err(err) => {
                    eprintln!(
                        "aurora-sway: IPC reconnect attempt {attempts}/{max_attempts} failed: {err}"
                    );
                }
            }
        }
    }
}

fn park_split_enabled(headless: bool, value: Option<&std::ffi::OsStr>) -> bool {
    super::drm_default_enabled(headless, value)
}

async fn reconnect_commands_after_timeout<S: CommandSocket>(
    commands: &mut S,
    #[cfg(target_os = "linux")] reconnect: Option<&(String, u32)>,
    #[cfg(test)] reconnect_override: &mut Option<Box<dyn FnMut() -> Option<S>>>,
) -> bool {
    let _ = &*commands;
    #[cfg(test)]
    if let Some(factory) = reconnect_override
        && let Some(fresh) = factory()
    {
        *commands = fresh;
        return true;
    }
    #[cfg(target_os = "linux")]
    if let Some(res) = S::reconnect_command_socket(reconnect).await {
        match res {
            Ok(fresh) => {
                *commands = fresh;
                eprintln!("aurora-sway: reconnected Sway IPC command socket after interrupted exchange");
                return true;
            }
            Err(err) => {
                eprintln!(
                    "aurora-sway: failed to reconnect Sway IPC command socket after interrupted exchange: {err}"
                );
            }
        }
    }
    false
}

impl<S: CommandSocket> Events<S> {
    pub(super) async fn run<F: Fn(u32) -> Option<Process>>(
        &mut self,
        pid: u32,
        watch: &mut Watch<F>,
        headless: bool,
        repaint_budget: &mut super::RepaintTickBudget,
    ) -> Result<()> {
        // Default-enable workspace parking on real --drm sessions unless
        // explicitly disabled with AURORA_SWAY_PARK_SPLIT=0; keep --virtual opt-in.
        let park_split = park_split_enabled(headless, std::env::var_os(super::PARK_SPLIT).as_deref());
        self.observe(pid, watch, park_split, repaint_budget).await
    }

    #[cfg(test)]
    pub(super) async fn run_with<F: Fn(u32) -> Option<Process>>(
        &mut self,
        pid: u32,
        mut watch: Watch<F>,
        park_split: bool,
    ) -> Result<()> {
        let mut budget = super::RepaintTickBudget::default();
        self.observe(pid, &mut watch, park_split, &mut budget).await
    }

    async fn observe<F: Fn(u32) -> Option<Process>>(
        &mut self, pid: u32, watch: &mut Watch<F>, park_split: bool,
        repaint_budget: &mut super::RepaintTickBudget,
    ) -> Result<()> {
        // A pending Focus correction or Park move can be coalesced. Restore
        // is driven by the same timer, but keeps its lease until the game's
        // launch scope is gone and the tree says it is safe to return.
        let mut pending: Option<(tokio::time::Instant, Action)> = None;
        let mut parked: Option<Lease> = None;
        let mut parked_home_focused = false;
        let mut restore: Option<Restore> = None;
        let mut restore_wait_retries: u8 = 0;
        let mut launcher_dedupe = RefocusDedupe::default();
        let mut launcher_restore_pending = false;
        let mut consecutive_timeouts: u32 = 0;
        let started = Instant::now();
        let mut watchdog = ScanoutWatchdog::default();
        watchdog.begin_workspace_return(0);
        #[cfg(target_os="linux")]
        let real_stacking_drop=self.reconnect.is_some();
        #[cfg(not(target_os="linux"))]
        let real_stacking_drop=false;
        #[cfg(test)]
        let stacking_drop_enabled=real_stacking_drop || self.stacking_drop_fixture;
        #[cfg(not(test))]
        let stacking_drop_enabled=real_stacking_drop;
        #[cfg(target_os = "linux")]
        let mut workspace_1_stacking_verified = false;
        #[cfg(target_os = "linux")]
        if self.reconnect.is_some() {
            if std::env::var_os("AURORA_GAME_FOCUS").as_deref() != Some(std::ffi::OsStr::new("0")) {
                watch.enable_late_native(super::focus::late::birth);
                watch.enable_original_home();
            }
            // One bounded GET_TREE on a real, credential-checked IPC pair; never
            // reuse a partially read reply after a timeout.
            let tree = tokio::time::timeout(ACTION_TIMEOUT, window_tree(&mut self.commands)).await
                .map_err(|_| "startup GET_TREE timed out")??;
            // Already-running games also need a known previous fullscreen
            // state. A tree seeds identity only; it never invents a drop.
            if !watch.has_mapped_games(){watch.seed_reconnect(&tree,Instant::now());}
            let heal = plan_workspace_stacking_self_heal(&tree, Some(pid), watch.launcher_app_id());
            let applied = if heal.commands.is_empty() {
                heal.verified_at_read
            } else {
                tokio::time::timeout(
                    ACTION_TIMEOUT,
                    apply_stacking_self_heal_plan(&mut self.commands, &heal),
                )
                .await
                .map_err(|_| "startup layout self-heal timed out")??
            };
            workspace_1_stacking_verified = heal.workspace_1_populated && applied;
            if tree_launcher_foreground(&tree, pid, watch.launcher_app_id(), None) {
                watchdog.record_present(PresentOutcome::OkForeground, started.elapsed().as_millis() as u64);
            }
        }
        loop {
            // recv_event() uses read_exact. Keep the partially read frame across
            // timer firings instead of losing bytes to select cancellation.
            let packet = recv_event(&mut self.stream);
            tokio::pin!(packet);
            let mut next_frame = None;
            let (kind, event) = loop {
                let now_ms = started.elapsed().as_millis() as u64;
                let due = watchdog.poll_deadline(now_ms);
                if due != SwapchainRecoveryAction::None {
                    log_watchdog_action("transition-deadline", due, &watchdog);
                }
                if due == SwapchainRecoveryAction::RequestCompositorRepaint {
                    if repaint_budget.begin(Instant::now()) {
                        let receipt = run_bounded_action(send_repaint_tick(&mut self.commands),
                            "repaint-tick", &mut consecutive_timeouts).await;
                        let accepted = matches!(&receipt, Ok(BoundedAction::Ok(true)));
                        repaint_budget.finish(accepted);
                        match receipt {
                            Ok(BoundedAction::Ok(true)) => repaint_budget.log("acknowledged"),
                            Ok(BoundedAction::Ok(false)) => {
                                repaint_budget.log("rejected; reconnecting");
                                return Err("Sway rejected SEND_TICK".into());
                            }
                            Ok(BoundedAction::TransientTimeout) => {
                                repaint_budget.log("timed out; reconnecting command socket");
                                if !reconnect_commands_after_timeout(
                                    &mut self.commands,
                                    #[cfg(target_os = "linux")]
                                    self.reconnect.as_ref(),
                                    #[cfg(test)]
                                    &mut self.reconnect_commands_override,
                                ).await {
                                    return Err("Sway SEND_TICK timed out; fresh IPC pair required".into());
                                }
                            }
                            Err(err) => {
                                repaint_budget.log("failed; reconnecting");
                                return Err(err);
                            }
                        }
                    } else {
                        repaint_budget.log("throttled");
                    }
                }
                let repaint_in = watchdog.repaint_wait_ms(started.elapsed().as_millis() as u64);
                // The placeholder action is disabled below; never run a restore
                // unless a real focus/restore deadline has been scheduled.
                let (deadline, reason) = pending.unwrap_or((tokio::time::Instant::now(), Action::Restore));
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep(Duration::from_millis(repaint_in.unwrap_or(0))), if repaint_in.is_some() => continue,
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
                    }, if pending.is_some() => {
                        pending = None;
                        // Use the same pinned reader, including a partially consumed frame.
                        // A completed frame stays in arrival order and is dispatched below;
                        // nothing here grants input or executes additional compositor commands.
                        let mut frame_waiting = || {
                            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                            match std::future::Future::poll(packet.as_mut(), &mut cx) {
                                std::task::Poll::Ready(frame) => {
                                    let menu = frame.as_ref().is_ok_and(|(kind, event)| explicit_menu_visit(*kind, event));
                                    next_frame = Some(frame);
                                    Some(menu)
                                }
                                std::task::Poll::Pending => None,
                            }
                        };
                        let action = async {
                            match reason {
                                Action::Focus(why) => {
                                    Ok::<Option<Outcome>, Box<dyn std::error::Error>>(
                                        correct(&mut self.commands, watch, why, &mut frame_waiting).await?,
                                    )
                                }
                                Action::LateNative(checked) => correct_late_native(
                                    &mut self.commands, watch, checked, &mut frame_waiting,
                                ).await,
                                Action::Park(game) => Ok(park(&mut self.commands, watch, game).await?.map(Outcome::Parked)),
                                Action::RefocusParked(game) => {
                                    if let Some(lease) = parked.as_ref().filter(|lease| lease.pair.game() == game)
                                        && restore.is_none()
                                    {
                                        refocus_parked_game(&mut self.commands, watch, lease).await?;
                                    }
                                    Ok(None)
                                }
                                Action::Restore => {
                                    let flow = match parked.as_ref() {
                                        Some(lease) if lease.populated() == Some(true)
                                            && restore.as_ref().is_some_and(|r| r.since.elapsed() < RESTORE_WINDOW)
                                            => RestoreFlow::Wait,
                                        Some(lease) => restore_now(&mut self.commands, watch, lease).await?,
                                        None => RestoreFlow::Release { foreground: false },
                                    };
                                    Ok(Some(Outcome::Restore(flow)))
                                }
                            }
                        };
                        // Tolerate bounded transient ACTION_TIMEOUT spikes (e.g.
                        // during Vulkan shader compilation) without parking the
                        // event loop forever; escalate after consecutive failures.
                        match run_bounded_action(
                            action,
                            "scheduled-action",
                            &mut consecutive_timeouts,
                        )
                        .await?
                        {
                            BoundedAction::Ok(Some(Outcome::Parked(lease))) => {
                                parked = Some(lease);
                                parked_home_focused = false;
                                restore = None;
                                restore_wait_retries = 0;
                                watchdog.begin_game_launch(started.elapsed().as_millis() as u64);
                            }
                            BoundedAction::Ok(Some(Outcome::Promoted(promoted))) => {
                                if restore.is_none()
                                    && let Some(lease) = parked.as_mut()
                                    && lease.pair.game() != promoted
                                    && watch.view_in_scope(promoted, lease.pair.scope())
                                    && let Some((next, game_started, xwayland)) =
                                        watch.real_window_info(promoted)
                                {
                                    lease.pair.rebind_game(next, game_started, xwayland);
                                }
                            }
                            BoundedAction::Ok(Some(Outcome::Restore(RestoreFlow::Release { foreground }))) => {
                                if foreground { watchdog.record_present(PresentOutcome::OkForeground, started.elapsed().as_millis() as u64); }
                                parked = None;
                                parked_home_focused = false;
                                restore = None;
                                restore_wait_retries = 0;
                            }
                            BoundedAction::Ok(Some(Outcome::Restore(RestoreFlow::Wait))) => {
                                if parked.is_some()
                                    && let Some(delay) = restore.as_ref().and_then(|r| {
                                        restore_backoff(r.since.elapsed(), restore_wait_retries)
                                    })
                                {
                                    restore_wait_retries = restore_wait_retries.saturating_add(1);
                                    pending = Some((
                                        tokio::time::Instant::now() + delay,
                                        Action::Restore,
                                    ));
                                }
                            }
                            BoundedAction::Ok(Some(Outcome::RetryNative(why))) => {
                                pending = Some((tokio::time::Instant::now() + Duration::from_millis(200), Action::Focus(why)));
                            }
                            BoundedAction::Ok(Some(Outcome::RecheckAfterFrame { reason, late })) => {
                                // Keep the existing ticket and absolute expiry. Dispatch the
                                // queued frame before re-reading both trees; a menu revokes it.
                                let action = if late { Action::LateNative(Some(reason)) } else { Action::Focus(reason) };
                                pending = Some((tokio::time::Instant::now(), action));
                            }
                            BoundedAction::Ok(Some(Outcome::RetryLateNative)) => {
                                pending = Some((tokio::time::Instant::now() + Duration::from_millis(200), Action::LateNative(None)));
                            }
                            BoundedAction::Ok(None) => {}
                            BoundedAction::TransientTimeout => {
                                watch.cancel_late_native();
                                reconnect_commands_after_timeout(
                                    &mut self.commands,
                                    #[cfg(target_os = "linux")]
                                    self.reconnect.as_ref(),
                                    #[cfg(test)]
                                    &mut self.reconnect_commands_override,
                                )
                                .await;
                                if matches!(reason, Action::Restore) && parked.is_some() {
                                    pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::Restore));
                                }
                            }
                        }
                        if let Some(frame) = next_frame.take() { break frame?; }
                    }
                }
            };
            #[cfg(target_os = "linux")]
            if self.reconnect.is_some()
                && !workspace_1_stacking_verified
                && ((kind == WINDOW && event["change"] == "new")
                    || (kind == WORKSPACE
                        && matches!(event["change"].as_str(), Some("init" | "focus"))))
            {
                let launcher_id = watch.launcher_app_id();
                match run_bounded_action(
                    async {
                        let tree = window_tree(&mut self.commands).await?;
                        let heal = plan_workspace_stacking_self_heal(&tree, Some(pid), launcher_id);
                        let applied = apply_stacking_self_heal_plan(&mut self.commands, &heal).await?;
                        Ok(heal.workspace_1_populated && applied)
                    },
                    "workspace-stacking-self-heal",
                    &mut consecutive_timeouts,
                )
                .await?
                {
                    BoundedAction::Ok(verified) => {
                        workspace_1_stacking_verified = verified;
                    }
                    BoundedAction::TransientTimeout => {
                        reconnect_commands_after_timeout(
                            &mut self.commands,
                            self.reconnect.as_ref(),
                            #[cfg(test)]
                            &mut self.reconnect_commands_override,
                        )
                        .await;
                    }
                }
            }
            if kind == MENU_BINDING || kind == MENU_TICK {
                if explicit_menu_visit(kind, &event) {
                    let focus = match pending { Some((_, Action::Focus(why))) => Some(why), _ => None };
                    watch.native_menu_boundary(focus);
                    if matches!(pending, Some((_, Action::LateNative(_)))) && watch.late_native_target().is_none() {
                        pending = None;
                    }
                }
                continue;
            }
            if kind != WINDOW {
                if kind == OUTPUT || kind == WORKSPACE {
                    watch.cancel_late_native();
                    if matches!(pending, Some((_, Action::LateNative(_)))) { pending = None; }
                }
                if kind == WORKSPACE && event["change"] == "focus" {
                    let now_ms = started.elapsed().as_millis() as u64;
                    watchdog.begin_workspace_return(now_ms);
                    // Sway's workspace::focus carries the focused workspace subtree.
                    // When an owned foreground surface is already visible and focused
                    // there (e.g. after layer-shell QAM close without a duplicate
                    // window::focus event), settle the transition immediately so no
                    // spurious blank-frame deadline trips.
                    if restore.is_none()
                        && workspace_event_foreground(&event["current"], pid, watch, parked.as_ref())
                    {
                        watchdog.record_present(PresentOutcome::OkForeground, now_ms);
                    }
                }
                if kind == OUTPUT {
                    watchdog.begin_display_transition(started.elapsed().as_millis() as u64);
                }
                if let Some(lease) = parked.as_ref() {
                    // A structural display/workspace change revokes a queued
                    // game correction, never the existing restore lease.
                    if kind == OUTPUT || (kind == WORKSPACE
                        && matches!(event["change"].as_str(), Some("empty" | "move" | "rename")))
                    {
                        parked_home_focused = false;
                        if matches!(pending, Some((_, Action::RefocusParked(_)))) {
                            pending = None;
                        }
                    }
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
                            restore_wait_retries = 0;
                            pending = Some((tokio::time::Instant::now(), Action::Restore));
                        }
                    } else if kind == OUTPUT
                        && lease.populated() == Some(false)
                        && !watch.scope_open(lease.pair.scope())
                    {
                        // A parked game may have exited while suspended; restore
                        // the launcher once the output returns and the scope is empty.
                        restore = Some(Restore { since: Instant::now() });
                        restore_wait_retries = 0;
                        watchdog.begin_game_exit(started.elapsed().as_millis() as u64);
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
                    match run_bounded_action(
                        async {
                            let launcher = watch.launcher_app_id();
                            let tree = window_tree(&mut self.commands).await?;
                            let shown = tree_launcher_foreground(&tree, pid, launcher, None);
                            let restored = restore_launcher_from_tree(
                                &mut self.commands, &tree, pid, launcher,
                                |node| watch.ignorable_companion(node), &mut launcher_dedupe,
                                Instant::now(), "aurora-sway: launcher no longer eligible after output wake",
                            ).await?;
                            // The ACK (or a dedupe hit) by itself is not a frame.
                            // A real window focus/fullscreen event can also settle this later.
                            let verified = if !shown && restored {
                                tree_launcher_foreground(&window_tree(&mut self.commands).await?, pid, launcher, None)
                            } else { shown };
                            Ok((restored, verified))
                        },
                        "output-wake-restore",
                        &mut consecutive_timeouts,
                    )
                    .await?
                    {
                        BoundedAction::Ok((restored, foreground)) => {
                            if restored { launcher_restore_pending = false; }
                            if foreground { watchdog.record_present(PresentOutcome::OkForeground, started.elapsed().as_millis() as u64); }
                        }
                        BoundedAction::TransientTimeout => {
                            reconnect_commands_after_timeout(
                                &mut self.commands,
                                #[cfg(target_os = "linux")]
                                self.reconnect.as_ref(),
                                #[cfg(test)]
                                &mut self.reconnect_commands_override,
                            )
                            .await;
                        }
                    }
                }
                continue;
            }
            let now = Instant::now();
            // Independent of the connect-time verification latch. Consume
            // only an actual previous 1 -> 0 event before the existing watch
            // updates fullscreen state; repeated zero/focus/resize is inert.
            if stacking_drop_enabled && let Some(drop)=watch.stacking_drop(&event) {
                match run_bounded_action(
                    repair_stacking_drop(&mut self.commands,watch,drop),
                    "fullscreen-drop-stacking",&mut consecutive_timeouts,
                ).await? {
                    BoundedAction::Ok(verified)=>{
                        #[cfg(target_os="linux")]
                        if verified {workspace_1_stacking_verified=true;}
                        #[cfg(not(target_os="linux"))]
                        let _=verified;
                    }
                    BoundedAction::TransientTimeout=>{
                        if !reconnect_commands_after_timeout(
                            &mut self.commands,
                            #[cfg(target_os="linux")]
                            self.reconnect.as_ref(),
                            #[cfg(test)]
                            &mut self.reconnect_commands_override,
                        ).await {
                            return Err("fullscreen-drop layout IPC timed out; fresh command socket required".into());
                        }
                    }
                }
            }
            let close = event["change"] == "close";
            let original_home = watch.original_home_on_close(&event);
            let view = View::from(&event["container"]);
            let node = &event["container"];
            let late_revoked = watch.revoke_late_native_on_event(&event);
            if late_revoked && matches!(pending, Some((_, Action::LateNative(_)))) { pending = None; }
            if !late_revoked && parked.is_none() && pending.is_none() {
                watch.reserve_late_native(&event, now);
            }
            let foreground_event = match event["change"].as_str() {
                Some("focus") => true,
                Some("fullscreen_mode") => matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2)),
                _ => false,
            };
            if restore.is_none() && foreground_event && foreground_node(node) {
                let home = launcher_foreground(node, pid, watch.launcher_app_id())
                    && parked.as_ref().is_none_or(|l| Some(l.pair.launcher()) == view);
                let game = parked.as_ref().is_some_and(|l| {
                    parked_game_foreground(node, l.pair.game()) && watch.parked_game_is_live(l)
                });
                if home || game { watchdog.record_present(PresentOutcome::OkForeground, started.elapsed().as_millis() as u64); }
            }
            if let Some(pair) = parked.as_ref().map(|l| l.pair.clone()) {
                let reason = watch.event(&event, now);
                let change = event["change"].as_str();
                let from_home = if change == Some("focus") {
                    let from_home = parked_home_focused;
                    parked_home_focused = view == Some(pair.launcher())
                        && event["container"]["shell"] == "xdg_shell"
                        && event["container"]["app_id"].as_str() == Some(watch.launcher_app_id());
                    from_home
                } else {
                    false
                };
                if close && view == Some(pair.launcher()) {
                    // Nothing to bring back.
                    parked_home_focused = false;
                    parked = None;
                    restore = None;
                    restore_wait_retries = 0;
                    pending = None;
                } else if restore.is_some() {
                    // A new real child window mapped in the same verified scope
                    // before Aurora Home finished restoring: cancel Home restore,
                    // rebind the lease to the child, and promote it cleanly.
                    if let Some(why @ (Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game })) = reason
                        && watch.view_in_scope(game, pair.scope())
                        && let Some((next, started, xwayland)) = watch.real_window_info(game)
                    {
                        if let Some(lease) = parked.as_mut() {
                            lease.pair.rebind_game(next, started, xwayland);
                        }
                        restore = None;
                        restore_wait_retries = 0;
                        pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::Focus(why)));
                    } else if (matches!(
                        event["change"].as_str(),
                        Some("close" | "new" | "focus" | "fullscreen_mode" | "floating" | "move")
                    ) || (view == Some(pair.launcher()) && urgent_native_home(&event, pid, watch.launcher_app_id())))
                        && !matches!(pending, Some((_, Action::Restore)))
                    {
                        restore_wait_retries = 0;
                        pending = Some((tokio::time::Instant::now(), Action::Restore));
                    }
                } else if close && view == Some(pair.game()) {
                    if watch.scope_has_real_windows(pair.scope())
                        && let Some((next_role, next_view, next_started, next_xwayland)) =
                            watch.next_real_window_in_scope(pair.scope())
                    {
                        // Another real owned window remains in this launch scope:
                        // rebind the lease and promote it instead of restoring Home.
                        if let Some(lease) = parked.as_mut() {
                            lease.pair.rebind_game(next_view, next_started, next_xwayland);
                        }
                        watch.clear_applied(next_view);
                        parked_home_focused = false;
                        let next_reason = match reason {
                            Some(why @ (Reason::PromoteGameFullscreen { .. } | Reason::RevealGameWindow { .. })) => why,
                            _ => next_role.reason(next_view),
                        };
                        pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::Focus(next_reason)));
                    } else {
                        // Window destruction can precede the last process in the
                        // launch scope. If the scope has already exited cleanly,
                        // restore Aurora Home immediately (`Duration::ZERO`);
                        // otherwise wait briefly, then watch the scope retire.
                        let populated = parked.as_ref().and_then(Lease::populated);
                        let delay = super::restore_delay_for_scope(
                            populated,
                            watch.scope_open(pair.scope()),
                        );
                        #[cfg(test)]
                        let delay = delay.min(RESTORE_DELAY);
                        restore = Some(Restore { since: Instant::now() });
                        restore_wait_retries = 0;
                        watchdog.begin_game_exit(started.elapsed().as_millis() as u64);
                        parked_home_focused = false;
                        pending = Some((tokio::time::Instant::now() + delay, Action::Restore));
                    }
                } else {
                    if matches!(change, Some("new" | "fullscreen_mode"))
                        && node["fullscreen_mode"] == 1
                        && !super::focus::is_transient_or_placeholder_focus(node)
                        && let Some(v) = view
                        && v != pair.game()
                        && watch.view_in_scope(v, pair.scope())
                        && let Some((next, game_started, xwayland)) = watch.real_window_info(v)
                        && let Some(lease) = parked.as_mut()
                    {
                        lease.pair.rebind_game(next, game_started, xwayland);
                    }
                    if (close || change == Some("new"))
                        && matches!(pending, Some((_, Action::Focus(_))))
                        && should_cancel_pending_on_new_or_close(
                            pending.as_ref().map(|(_, action)| action),
                            close,
                            view,
                        )
                    {
                        pending = None;
                    }
                    if matches!(pending, Some((_, Action::RefocusParked(_))))
                        && ((change == Some("focus") && view != Some(pair.game()))
                            || view.is_some_and(|v| (v.id == pair.game().id || v.id == pair.launcher().id)
                                && matches!(change, Some("new" | "close" | "move" | "floating")))
                            || (view == Some(pair.game()) && change == Some("fullscreen_mode")
                                && event["container"]["fullscreen_mode"] != 0))
                    {
                        pending = None;
                    }
                    let same_scope_present = match reason {
                        Some(why @ (Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game }))
                            if watch.view_in_scope(game, pair.scope()) =>
                        {
                            Some(why)
                        }
                        _ => None,
                    };
                    if let Some(why) = same_scope_present {
                        let preserve = match pending {
                            Some((_, Action::Focus(a))) if a == why => true,
                            Some((_, Action::Focus(Reason::PromoteGameFullscreen { game: cur })))
                                if matches!(why, Reason::RevealGameWindow { game: next } if cur != next) => true,
                            _ => false,
                        };
                        if !preserve {
                            pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::Focus(why)));
                        }
                    } else if from_home && reason == Some(Reason::RefocusGame { game: pair.game() })
                        && watch.scope_real_window_count(pair.scope()) == 1
                        && matches!(event["container"]["shell"].as_str(), Some("xdg_shell" | "xwayland"))
                        && parked.as_ref().is_some_and(|lease| watch.parked_game_is_live(lease))
                    {
                        // A rejection/timeout is not a successful correction.
                        // Never auto-retry; a new Home -> game visit must
                        // produce its own transition and pass fresh checks.
                        pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::RefocusParked(pair.game())));
                    } else if from_home
                        && let Some(Reason::RefocusGame { game }) = reason
                        && (game != pair.game() || watch.scope_real_window_count(pair.scope()) > 1)
                        && watch.view_in_scope(game, pair.scope())
                        && matches!(event["container"]["shell"].as_str(), Some("xdg_shell" | "xwayland"))
                        && parked.as_ref().is_some_and(|lease| lease.populated() == Some(true))
                    {
                        watch.clear_applied(game);
                        pending = Some((
                            tokio::time::Instant::now() + DEBOUNCE,
                            Action::Focus(Reason::PromoteGameFullscreen { game }),
                        ));
                    }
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
                    } else if event["container"]["fullscreen_mode"] == 1 && event["container"]["focused"] == true {
                        // An urgent but still-unfocused fullscreen view is not
                        // evidence that the launcher actually regained focus.
                        launcher_restore_pending = false;
                    }
                } else if event["change"] == "focus" && (
                    matches!(pending, Some((_, Action::Focus(Reason::Console { .. } | Reason::Return { .. } | Reason::RefocusGame { .. }))))
                    || matches!(pending, Some((_, Action::Focus(why))) if watch.is_initial_native_retry(why))
                ) {
                    pending = None;
                }
            }
            if close || event["change"] == "new" {
                if should_cancel_pending_on_new_or_close(
                    pending.as_ref().map(|(_, action)| action),
                    close,
                    view,
                ) {
                    pending = None;
                }
            }
            let split = if park_split { watch.split_trigger(&event, now) } else { None };
            let focus = watch.event_inner(&event, now, split.is_none()).map(Action::Focus);
            // A pending park is a structural repair of the split. Closing an
            // in-process dialog must not replace it with a fullscreen replay.
            let keep_park = matches!(pending, Some((_, Action::Park(_))));
            // Never let a same-window title burst postpone the deadline,
            // or a launcher/console event displace a newly mapped main.
            let preserve = match (pending, focus) {
                (Some((_, Action::LateNative(_))), Some(Action::Focus(Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game })))
                    if watch.late_native_target() == Some(game) => true,
                (Some((_, Action::Focus(a))), Some(Action::Focus(b))) if a == b => true,
                (Some((_, Action::Focus(Reason::PromoteGameFullscreen { game: cur }))),
                    Some(Action::Focus(Reason::RevealGameWindow { game: next }))) if cur != next => true,
                (Some((_, Action::Focus(Reason::PromoteGameFullscreen { .. } | Reason::RevealGameWindow { .. }))),
                    Some(Action::Focus(Reason::Console { .. } | Reason::Return { .. }))) => true,
                _ => false,
            };
            // The edge is already reserved. Always update the watch above, but never
            // replace its structural repair with a simultaneous presentation hint.
            let reason = if keep_park {
                None
            } else if let Some(game) = split {
                Some(Action::Park(game))
            } else if preserve {
                None
            } else {
                focus
            };
            if let Some(reason) = reason {
                // Sway emits new before evaluating floating rules and
                // fullscreen requests. Coalesce the initial resize burst.
                if !matches!(reason, Action::Focus(Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game }) if watch.late_native_target() == Some(game)) {
                    watch.cancel_late_native();
                }
                pending = Some((tokio::time::Instant::now() + DEBOUNCE, reason));
            } else if pending.is_none() && watch.late_native_waiting(now) {
                pending = Some((tokio::time::Instant::now() + DEBOUNCE, Action::LateNative(None)));
            }
            if close {
                match run_bounded_action(
                    async {
                        if let Some(witness) = original_home.as_ref() {
                            restore_original_home(&mut self.commands, witness).await
                        } else {
                            restore_launcher_if_needed(
                                &mut self.commands, pid, watch.launcher_app_id(),
                                |node| watch.ignorable_companion(node), &mut launcher_dedupe, now,
                                "aurora-sway: launcher no longer eligible",
                            ).await
                        }
                    },
                    "close-launcher-restore",
                    &mut consecutive_timeouts,
                )
                .await?
                {
                    BoundedAction::Ok(true) => {
                        launcher_restore_pending = false;
                    }
                    BoundedAction::Ok(false) => {
                        if view.is_some_and(|v| v.pid != pid) && !watch.has_real_game_windows() {
                            launcher_restore_pending = true;
                        }
                    }
                    BoundedAction::TransientTimeout => {
                        reconnect_commands_after_timeout(
                            &mut self.commands,
                            #[cfg(target_os = "linux")]
                            self.reconnect.as_ref(),
                            #[cfg(test)]
                            &mut self.reconnect_commands_override,
                        )
                        .await;
                        if view.is_some_and(|v| v.pid != pid) && !watch.has_real_game_windows() {
                            launcher_restore_pending = true;
                        }
                    }
                }
            } else if launcher_restore_pending
                && view.is_some_and(|v| v.pid == pid)
                && ((event["change"] == "focus" && event["container"]["fullscreen_mode"] == 0)
                    || urgent_native_home(&event, pid, watch.launcher_app_id()))
            {
                match run_bounded_action(
                    restore_launcher_if_needed(
                        &mut self.commands,
                        pid,
                        watch.launcher_app_id(),
                        |node| watch.ignorable_companion(node),
                        &mut launcher_dedupe,
                        now,
                        "aurora-sway: launcher no longer eligible after focus return",
                    ),
                    "focus-return-restore",
                    &mut consecutive_timeouts,
                )
                .await?
                {
                    BoundedAction::Ok(true) => {
                        launcher_restore_pending = false;
                    }
                    BoundedAction::Ok(false) => {}
                    BoundedAction::TransientTimeout => {
                        reconnect_commands_after_timeout(
                            &mut self.commands,
                            #[cfg(target_os = "linux")]
                            self.reconnect.as_ref(),
                            #[cfg(test)]
                            &mut self.reconnect_commands_override,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

// Sway can prove ownership/foreground, but cannot supply GPU frame timing.
fn foreground_node(node: &Value) -> bool {
    node["type"] == "con" && node["visible"] == true && node["focused"] == true
        && View::from(node).is_some()
}

fn launcher_foreground(node: &Value, pid: u32, launcher: &str) -> bool {
    foreground_node(node) && node["pid"] == pid && node["shell"] == "xdg_shell"
        && node["app_id"] == launcher
}

fn tree_launcher_foreground(tree: &Value, pid: u32, launcher: &str, exact: Option<View>) -> bool {
    if launcher_foreground(tree, pid, launcher)
        && exact.is_none_or(|v| View::from(tree) == Some(v)) {
        return true;
    }
    ["nodes", "floating_nodes"].into_iter().any(|key|
        tree[key].as_array().into_iter().flatten()
            .any(|n| tree_launcher_foreground(n, pid, launcher, exact)))
}

fn parked_game_foreground(node: &Value, target: View) -> bool {
    foreground_node(node)
        && View::from(node) == Some(target)
        && matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland"))
}

fn tree_parked_game_foreground(tree: &Value, target: View) -> bool {
    if parked_game_foreground(tree, target) {
        return true;
    }
    ["nodes", "floating_nodes"].into_iter().any(|key| {
        tree[key]
            .as_array()
            .into_iter()
            .flatten()
            .any(|n| tree_parked_game_foreground(n, target))
    })
}

fn workspace_event_foreground<F: Fn(u32) -> Option<Process>>(
    current: &Value,
    pid: u32,
    watch: &Watch<F>,
    parked: Option<&Lease>,
) -> bool {
    if current["type"] != "workspace" {
        return false;
    }
    let home = tree_launcher_foreground(
        current,
        pid,
        watch.launcher_app_id(),
        parked.map(|l| l.pair.launcher()),
    );
    let game = parked.is_some_and(|l| {
        watch.parked_game_is_live(l) && tree_parked_game_foreground(current, l.pair.game())
    });
    home || game
}

// An urgency hint only wakes a pending post-close review. It never authorizes
// a focus change by itself: restore_launcher_if_needed re-reads the live tree.
fn urgent_native_home(event: &Value, launcher_pid: u32, launcher: &str) -> bool {
    let v = &event["container"];
    event["change"] == "urgent" && v["urgent"] == true
        && v["pid"] == launcher_pid && v["app_id"] == launcher
        && v["type"] == "con" && v["shell"] == "xdg_shell" && View::from(v).is_some()
}

fn should_cancel_pending_on_new_or_close(
    pending: Option<&Action>,
    close: bool,
    view: Option<View>,
) -> bool {
    match pending {
        // A game window closing makes a queued move pointless; a
        // dialog mapping or closing does not. Let split_pair()
        // validate the scene when the timer fires.
        Some(Action::Park(game)) => close && view == Some(*game),
        // Do not cancel a queued game-refocus fullscreen restore on
        // unrelated transient window::new / window::close bursts during
        // the 85 ms debounce window (G06.03); let select_refocus_game()
        // re-validate the fresh tree when the debounce timer fires.
        Some(Action::Focus(Reason::RefocusGame { game } | Reason::RevealGameWindow { game } | Reason::PromoteGameFullscreen { game })) => close && view == Some(*game),
        _ => true,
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
    if reply[0]["success"] == true {
        eprintln!("aurora-sway: park-split con={} pid={}", game.id, game.pid);
        Ok(Some(lease))
    } else {
        Ok(None)
    }
}

/// The game already owns focus. Only fullscreen the exact verified tile;
/// never move the launcher or send a focus command on this return path.
async fn refocus_parked_game<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    watch: &Watch<F>,
    lease: &Lease,
) -> Result<()> {
    let tree = window_tree(s).await?;
    let Some(scene) = lease.pair.parked_game_scene(&tree) else { return Ok(()) };
    if !watch.parked_game_is_live(lease) {
        return Ok(());
    }
    let fresh = window_tree(s).await?;
    if lease.pair.parked_game_scene(&fresh) != Some(scene) || !watch.parked_game_is_live(lease) {
        return Ok(());
    }
    if !fullscreen(s, lease.pair.game()).await? {
        eprintln!("aurora-sway: parked-game fullscreen rejected; no automatic retry");
    }
    Ok(())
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
    let populated = lease.populated();
    if populated.is_none() || (populated == Some(true) && watch.scope_open(pair.scope())) {
        return Ok(RestoreFlow::Wait);
    }
    for _ in 0..3 {
        let tree = window_tree(s).await?;
        let plan = pair.plan(&tree);
        match &plan {
            Plan::Done => return Ok(RestoreFlow::Release {
                foreground: tree_launcher_foreground(&tree, pair.launcher().pid, watch.launcher_app_id(), Some(pair.launcher())),
            }),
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
            Plan::FocusHome { .. } => {
                if pair.plan(&window_tree(s).await?) != plan {
                    continue;
                }
                if !focus_and_fullscreen(s, pair.launcher()).await? {
                    return Ok(RestoreFlow::Wait);
                }
            }
        }
    }
    Ok(RestoreFlow::Wait)
}

// Numeric selectors only. Sway's workspace fullscreen operation also focuses
// the destination. Never issue a separate focus against an unverified view.
/// A fullscreen command can affect every Sway seat. Our managed transition
/// is valid only with one actual seat, not an unrelated concurrent focus.
pub(super) async fn one_seat<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S) -> Result<bool> {
    const GET_SEATS: u32 = 101;
    Ok(request(commands, GET_SEATS, "").await?.as_array().is_some_and(|s| s.len() == 1))
}
/// Called only after our managed menu's native teardown barrier, on a
/// recorded original 1->0. No app-wide chooser and no standalone focus.
pub(super) async fn restore_managed_menu<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, original: &super::focus::MenuFullscreen, launcher: u32,
    identify: impl Fn(u32) -> Option<Process>,
) -> Result<bool> {
    if !one_seat(commands).await? { return Ok(false); }
    for _ in 0..2 {
        if super::focus::managed_menu_scene(&window_tree(commands).await?, launcher, Some(original),
            super::focus::MenuPhase::Returned, &identify).is_none() { return Ok(false); }
    }
    if !fullscreen(commands, original.game).await? { return Ok(false); }
    Ok(super::focus::managed_menu_scene(&window_tree(commands).await?, launcher, Some(original),
        super::focus::MenuPhase::Before, identify).is_some())
}

pub(super) async fn fullscreen<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={} tiling] fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply[0]["success"] == true)
}

async fn focus_and_fullscreen<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={} tiling] focus, fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply
        .as_array()
        .is_some_and(|arr| !arr.is_empty() && arr.iter().all(|r| r["success"] == true)))
}

async fn fullscreen_borderless<S: AsyncRead + AsyncWrite + Unpin>(commands: &mut S, v: View) -> Result<bool> {
    let reply = run_command(
        commands,
        &format!("[con_id={} pid={}] border none, fullscreen enable", v.id, v.pid),
    )
    .await?;
    Ok(reply[0]["success"] == true)
}

/// The same presentation implementation is used for a buffered initial
/// mapping and ordinary window events. A late mapping adds, not removes,
/// checks on the two trees and the post-lowering readback.
async fn correct_presentation<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, watch: &mut Watch<F>, reason: Reason, tree: &Value, late: bool,
    frame_waiting: &mut impl FnMut() -> Option<bool>,
) -> Result<Option<Outcome>> {
    let select = |watch: &Watch<F>, tree: &Value| {
        if late { watch.late_presentation(tree, reason, Instant::now()) }
        else { watch.presentation(tree, reason) }
    };
    let retry = |watch: &mut Watch<F>| {
        if late { return None; }
        if watch.retry_initial_native(reason, Instant::now()) {
            return Some(Outcome::RetryNative(reason));
        }
        if matches!(reason, Reason::PromoteGameFullscreen { game } | Reason::RevealGameWindow { game }
            if watch.late_native_target() == Some(game)) && watch.late_native_waiting(Instant::now()) {
            return Some(Outcome::RetryLateNative);
        }
        None
    };
    if watch.menu_retired_presentation(tree, reason) { return Ok(None); }
    let Some(plan) = select(watch, tree) else { return Ok(retry(watch)); };
    let fresh = window_tree(commands).await?;
    if watch.menu_retired_presentation(&fresh, reason) { return Ok(None); }
    if select(watch, &fresh).as_ref() != Some(&plan) {
        return Ok(retry(watch));
    }
    // Both GET_TREE replies can describe the very same Home across a
    // layer-shell menu visit. Never send a native command ahead of an
    // already-readable frame on the original event stream.
    if watch.interruptible_native_start(&fresh, plan.target)
        && let Some(menu) = frame_waiting()
    {
        if menu {
            // Preserve identity even if this was the last retry. Ordinary
            // event dispatch still receives the exact frame, once.
            watch.native_menu_boundary(Some(reason));
            return Ok(None);
        }
        // A different frame does not authorize or cancel a game. Re-read the
        // same proof without extending the ordinary startup budget or the
        // late reservation's absolute expiry.
        if late || watch.retry_initial_native(reason, Instant::now()) {
            return Ok(Some(Outcome::RecheckAfterFrame { reason, late }));
        }
        return Ok(None);
    }
    // Once ANY presentation command may be issued, never replay an early-map
    // attempt via the fallback. Late commands retain the guard for readback.
    if !late { watch.cancel_late_native(); }
    let main = matches!(reason, Reason::PromoteGameFullscreen { .. });
    let witness = plan.home.filter(|_| plan.lower_home)
        .and_then(|home| watch.original_home_witness(&fresh, plan.target, home));
    if present_owned(commands, plan.target, main).await? {
        if plan.lower_home { watch.remember_original_home(witness); }
        for sibling in plan.lower_siblings { watch.note_sibling_lowered(sibling); }
        watch.consume(reason);
        eprintln!("aurora-sway: {} con={} pid={}",
            if main { "promote-game-fullscreen" } else { "reveal-game-window" },
            plan.target.id, plan.target.pid);
        return Ok(main.then_some(Outcome::Promoted(plan.target)));
    }
    Ok(None)
}

async fn correct_late_native<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, watch: &mut Watch<F>, checked: Option<Reason>,
    frame_waiting: &mut impl FnMut() -> Option<bool>,
) -> Result<Option<Outcome>> {
    if checked.map_or_else(|| !watch.late_native_waiting(Instant::now()),
        |reason| !matches!(reason, Reason::PromoteGameFullscreen { game } if watch.late_native_target() == Some(game))) {
        watch.cancel_late_native();
        return Ok(None);
    }
    let tree = window_tree(commands).await?;
    // A frame interruption must not invent another new event, extend the
    // poll budget, or upgrade a late ticket to a normal presentation.
    let polled = match checked {
        Some(reason) => super::focus::late::Poll::Ready(reason),
        None => watch.poll_late_native(&tree, Instant::now()),
    };
    match polled {
        super::focus::late::Poll::Stop => Ok(None),
        super::focus::late::Poll::Wait => Ok(Some(Outcome::RetryLateNative)),
        super::focus::late::Poll::Ready(reason) => {
            let outcome = correct_presentation(commands, watch, reason, &tree, true, frame_waiting).await;
            if !matches!(outcome, Ok(Some(Outcome::RecheckAfterFrame { .. }))) {
                watch.cancel_late_native();
            }
            outcome
        }
    }
}

async fn correct<F: Fn(u32) -> Option<Process>, S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    watch: &mut Watch<F>,
    reason: Reason,
    frame_waiting: &mut impl FnMut() -> Option<bool>,
) -> Result<Option<Outcome>> {
    let tree = window_tree(commands).await?;
    if matches!(reason, Reason::RevealGameWindow { .. } | Reason::PromoteGameFullscreen { .. }) {
        let reason = watch.initial_native_reason(reason, &tree);
        return correct_presentation(commands, watch, reason, &tree, false, frame_waiting).await;
    }
    let Some(target) = watch.select(&tree, reason, Instant::now()) else {
        return Ok(None);
    };
    // Verify the scope, process identity, launcher, and scene again. In
    // particular a modal mapping invalidates even a pending correction.
    let fresh = window_tree(commands).await?;
    if watch.select(&fresh, reason, Instant::now()) != Some(target) {
        return Ok(None);
    }
    watch.consume(reason);
    #[cfg(test)]
    eprintln!("focus probe correction");
    let ok = match reason {
        Reason::RefocusGame { .. } => {
            let _ = fullscreen_borderless(commands, target).await?;
            let observed = window_tree(commands).await?;
            // A fresh selection returns Some only if the very same, owned
            // window is still focused and still *not* fullscreen. Do not
            // retry when the user changed games or a dialog became active.
            if watch.refocus_confirmed(&observed, target) {
                true
            } else if watch.select(&observed, reason, Instant::now()) == Some(target) {
                let _ = fullscreen_borderless(commands, target).await?;
                watch.refocus_confirmed(&window_tree(commands).await?, target)
            } else {
                false
            }
        }
        Reason::PromoteGameFullscreen { .. } | Reason::RevealGameWindow { .. } => unreachable!(),
        Reason::Console { .. } | Reason::Return { .. } => fullscreen(commands, target).await?,
    };
    if !ok {
        eprintln!("aurora-sway: game no longer eligible");
    }
    Ok(None)
}

// Identity of the original launcher under a supervised nested Wayland
// output. This is not a new allowed output for the DRM observer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct NestedHome {
    output: String,
    output_id: u64,
    workspace: u64,
    home: View,
}

fn nested_home(tree: &Value, pid: u32) -> Option<NestedHome> {
    let mut active = tree["nodes"].as_array()?.iter()
        .filter(|o| o["type"] == "output" && o["active"] == true);
    let out = active.next()?;
    let output = out["name"].as_str()?;
    let number = output.strip_prefix("WL-")?;
    if active.next().is_some() || !odin_rect(out) || number.starts_with('0')
        || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit())
    { return None; }
    let ws = workspace_on(tree, Some(output))?;
    if ws["layout"] != "stacked" || tree["focus"][0] != out["id"] || out["focus"][0] != ws["id"]
        || !ws["floating_nodes"].as_array()?.is_empty()
    { return None; }
    let mut leaves = ws["nodes"].as_array()?.iter().filter(|n| n["pid"] == pid);
    let home = leaves.next()?;
    if leaves.next().is_some() || home["type"] != "con" || home["shell"] != "xdg_shell"
        || home["app_id"] != "SteamInRust" || home["window"].is_number()
        || home["sticky"] == true || !odin_rect(home) || home["border"] != "none"
        || home["deco_rect"]["height"] != 0
    { return None; }
    Some(NestedHome { output: output.to_owned(), output_id: out["id"].as_u64().filter(|&id| id != 0)?,
        workspace: ws["id"].as_u64()?, home: View::from(home)? })
}

pub(crate) mod nested {
    use super::*;
    use super::super::focus::identify;
    use std::sync::{Mutex, OnceLock};

    static SESSION: OnceLock<Session> = OnceLock::new();

    struct Session {
        socket: String,
        peer: u32,
        identity: Process,
        state: Mutex<Lifecycle>,
    }

    #[derive(Default)]
    pub(super) struct Lifecycle {
        pub(super) active: Option<(u64, u32, u64)>, // owner, AppID, playing revision
        pub(super) home: Option<NestedHome>,
        pub(super) layers: usize,
        pending: bool,
        epoch: u64,
    }

    impl Lifecycle {
        pub(super) fn cancel(&mut self) {
            self.pending = false;
            self.epoch = self.epoch.wrapping_add(1);
        }
        pub(super) fn stop(&mut self, game: (u64, u32, u64)) -> Option<(NestedHome, u64)> {
            if self.active != Some(game) { return None; }
            self.active = None;
            self.pending = true;
            self.take_ready()
        }
        pub(super) fn take_ready(&mut self) -> Option<(NestedHome, u64)> {
            if !self.pending || self.layers != 0 { return None; }
            self.pending = false;
            Some((self.home.take()?, self.epoch))
        }
        pub(super) fn current(&self, epoch: u64) -> bool {
            self.layers == 0 && self.active.is_none() && self.epoch == epoch
        }
    }

    fn identity(peer: u32) -> Option<Process> {
        identify(peer, std::process::id(), |group, _| Some(group.to_owned()))
    }

    pub(crate) fn register(peer: u32, socket: String) {
        let Some(identity) = identity(peer) else { return };
        let _ = SESSION.set(Session { socket, peer, identity, state: Mutex::default() });
    }

    // Only an observation for this launch. Never extend the output set
    // used by the DRM observer, focus commands, or fullscreen restoration.
    pub(in crate::odin_sway) fn menu_workspace<'a>(
        tree: &'a Value, socket: &std::path::Path, peer: u32, game: (u64, u32, u64),
    ) -> std::result::Result<&'a Value, &'static str> {
        let session = SESSION.get().ok_or("scene_unregistered")?;
        if session.peer != peer || std::path::Path::new(&session.socket) != socket
            || identity(peer).as_ref() != Some(&session.identity)
        { return Err("no_peer"); }
        let state = session.state.lock().map_err(|_| "scene_unavailable")?;
        if state.layers == 0 { return Err("scene_layer"); }
        if state.active != Some(game) { return Err("scene_game"); }
        let bound = state.home.as_ref().ok_or("scene_home")?;
        let home = nested_home(tree, std::process::id()).ok_or("scene_layout")?;
        if &home != bound { return Err("scene_owner"); }
        workspace_on(tree, Some(&bound.output)).ok_or("scene_layout")
    }

    // One bounded IPC exchange per event, off the paint and layer workers.
    // No timer to wait for a preferred tree, no subscription or retries.
    fn exchange(session: &'static Session, job: impl AsyncFnOnce(UnixStream) + Send + 'static) {
        let _ = std::thread::Builder::new().name("nested-home".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(1), async {
                    let Ok(stream) = connect_verified_socket(&session.socket, session.peer, "nested").await else { return };
                    if identity(session.peer).as_ref() == Some(&session.identity) { job(stream).await; }
                }).await;
            });
        });
    }

    pub(crate) fn start(owner: u64, app: u32, revision: u64) {
        let Some(session) = SESSION.get() else { return };
        let game = (owner, app, revision);
        {
            let Ok(mut state) = session.state.lock() else { return };
            state.cancel();
            state.active = Some(game);
            state.home = None;
        }
        exchange(session, async move |mut stream: UnixStream| {
            let Ok(tree) = window_tree(&mut stream).await else { return };
            let Some(home) = nested_home(&tree, std::process::id()) else { return };
            if let Ok(mut state) = session.state.lock() && state.active == Some(game) {
                state.home = Some(home);
            }
        });
    }

    pub(crate) fn invalidate(new_launch: bool) {
        if let Some(session) = SESSION.get() && let Ok(mut state) = session.state.lock() {
            state.cancel();
            if new_launch { state.active = None; state.home = None; }
        }
    }

    pub(crate) fn stopped(owner: u64, app: u32, revision: u64) {
        let Some(session) = SESSION.get() else { return };
        let ready = session.state.lock().ok().and_then(|mut state| state.stop((owner, app, revision)));
        if let Some(job) = ready { send(session, job); }
    }

    fn send(session: &'static Session, (binding, epoch): (NestedHome, u64)) {
        exchange(session, async move |mut stream: UnixStream| {
            let Ok(tree) = window_tree(&mut stream).await else { return };
            let current = || session.state.lock().is_ok_and(|state| state.current(epoch));
            let _ = focus_home_on(&mut stream, &tree, std::process::id(), "SteamInRust", Some(&binding), current).await;
        });
    }

    pub(crate) struct Layer(bool);

    impl Layer {
        pub(crate) fn enter() -> Option<Self> {
            let mut state = SESSION.get()?.state.lock().ok()?;
            state.cancel();
            state.layers += 1;
            Some(Self(false))
        }

        pub(crate) fn released(mut self) { self.0 = true; }
    }

    impl Drop for Layer {
        fn drop(&mut self) {
            let Some(session) = SESSION.get() else { return };
            let ready = session.state.lock().ok().and_then(|mut state| {
                state.layers -= 1;
                if !self.0 { state.cancel(); state.active = None; }
                state.take_ready()
            });
            if let Some(job) = ready { send(session, job); }
        }
    }
}

/// Only the workspace itself may hand focus to a remaining full-size
/// launcher. A layer owning keyboard focus or a second client vetoes this.
/// Layout is an input: a decorated or half-sized leaf is never fixed here.
pub(super) fn titleless_home(tree: &Value, pid: u32, launcher: &str) -> Option<(View, u64, bool)> {
    titleless_home_on(tree, pid, launcher, None)
}

fn titleless_home_on(tree: &Value, pid: u32, launcher: &str, bound: Option<&NestedHome>) -> Option<(View, u64, bool)> {
    let ws = workspace_on(tree, bound.map(|b| b.output.as_str()))?;
    if let Some(b) = bound {
        if nested_home(tree, pid).as_ref() != Some(b) { return None; }
    }
    let output = tree["nodes"].as_array()?.iter()
        .find(|o| o["type"] == "output" && o["active"] == true && o["name"] == ws["output"])?;
    let bounds = logical_rect(ws)?;
    if ws["layout"] != "stacked" || tree["focus"][0] != output["id"] || output["focus"][0] != ws["id"]
        || output["id"].as_u64()? == 0 || ws["fullscreen_mode"] == 2
    { return None; }
    let mut parent = ws;
    loop {
        let [child] = parent["nodes"].as_array()?.as_slice() else { return None };
        if !parent["floating_nodes"].as_array()?.is_empty()
            || child["type"] != "con" || logical_rect(child) != Some(bounds)
            || child["sticky"] == true || child["deco_rect"]["height"] != 0
            || child["id"].as_u64()? == 0 || child["window"].is_number()
            || child["scratchpad_state"].as_str().is_some_and(|s| s != "none")
            || child["border"] != "none" || parent["focus"].as_array()?.as_slice() != [child["id"].clone()]
        { return None; }
        if child["layout"] == "stacked" && child["pid"].is_null() && child["shell"].is_null()
            && child["app_id"].is_null() && child["focused"] == false && child["fullscreen_mode"] == 0
        {
            parent = child;
            continue;
        }
        let home = View::from(child)?;
        let focused = child["focused"].as_bool()?;
        if home.pid != pid || child["app_id"] != launcher || child["shell"] != "xdg_shell"
            || child["visible"] != true || child["window"].is_number()
            || !matches!(child["fullscreen_mode"].as_u64(), Some(0 | 1))
            || !child["nodes"].as_array()?.is_empty() || !child["floating_nodes"].as_array()?.is_empty()
            || ws["focused"].as_bool()? == focused
        { return None; }
        return Some((home, ws["id"].as_u64()?, focused));
    }
}

async fn focus_titleless_home<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, tree: &Value, pid: u32, launcher: &str,
) -> Result<bool> {
    focus_home_on(commands, tree, pid, launcher, None, || true).await
}

async fn focus_home_on<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, tree: &Value, pid: u32, launcher: &str,
    bound: Option<&NestedHome>, current: impl Fn() -> bool,
) -> Result<bool> {
    let Some((home, workspace, focused)) = titleless_home_on(tree, pid, launcher, bound) else { return Ok(false) };
    if focused { return Ok(true); }
    const GET_SEATS: u32 = 101;
    let seats = request(commands, GET_SEATS, "").await?;
    let Some([seat]) = seats.as_array().map(Vec::as_slice) else { return Ok(false) };
    if seat["focus"] != workspace || !seat["name"].as_str().is_some_and(|s| !s.is_empty()) {
        return Ok(false);
    }
    let fresh = window_tree(commands).await?;
    let output = bound.map(|b| b.output.as_str());
    if titleless_home_on(&fresh, pid, launcher, bound) != Some((home, workspace, false))
        || workspace_on(tree, output) != workspace_on(&fresh, output)
        || request(commands, GET_SEATS, "").await? != seats || !current()
    { return Ok(false); }
    let selector = format!(r#"[con_id={} pid={} workspace="^1$" tiling] focus"#, home.id, home.pid);
    let reply = run_command(commands, &selector).await?;
    if !reply.as_array().is_some_and(|r| r.len() == 1 && r[0]["success"] == true) { return Ok(false); }
    let after = window_tree(commands).await?;
    if titleless_home_on(&after, pid, launcher, bound) != Some((home, workspace, true)) { return Ok(false); }
    let after_seats = request(commands, GET_SEATS, "").await?;
    Ok(after_seats.as_array().is_some_and(|s| s.len() == 1 && s[0]["name"] == seat["name"]
        && s[0]["focus"] == home.id))
}

async fn restore_original_home<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, witness: &super::focus::OriginalHome,
) -> Result<bool> {
    let tree = window_tree(commands).await?;
    if super::focus::original_home_scene(&tree, witness).is_none() { return Ok(false); }
    focus_titleless_home(commands, &tree, witness.home.pid, "SteamInRust").await
}

async fn restore_launcher_if_needed<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    pid: u32,
    launcher: &str,
    ignore: impl Fn(&Value) -> bool,
    dedupe: &mut RefocusDedupe,
    now: Instant,
    ineligible_msg: &str,
) -> Result<bool> {
    let tree = window_tree(commands).await?;
    restore_launcher_from_tree(commands, &tree, pid, launcher, ignore, dedupe, now, ineligible_msg).await
}

async fn restore_launcher_from_tree<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, tree: &Value, pid: u32, launcher: &str, ignore: impl Fn(&Value) -> bool,
    dedupe: &mut RefocusDedupe, now: Instant, ineligible_msg: &str,
) -> Result<bool> {
    if tree["nodes"].as_array().into_iter().flatten()
        .flat_map(|out| out["nodes"].as_array().into_iter().flatten())
        .any(|ws| ws["type"] == "workspace" && ws["name"] == "1" && ws["layout"] == "stacked")
    {
        return focus_titleless_home(commands, tree, pid, launcher).await;
    }
    let Some(found) = restore_target_ignoring(tree, pid, launcher, &ignore) else {
        return Ok(false);
    };
    let target = View { id: found.id, pid };
    if dedupe.is_duplicate(target, now) {
        return Ok(true);
    }
    let ok = if found.needs_focus {
        focus_and_fullscreen(commands, target).await?
    } else {
        fullscreen(commands, target).await?
    };
    if ok {
        dedupe.record(target, now);
        eprintln!("aurora-sway: restore-home con={} pid={}", target.id, target.pid);
        Ok(true)
    } else {
        eprintln!("{ineligible_msg}");
        Ok(false)
    }
}

#[cfg(any(test, target_os = "linux"))]
fn sole_reconnect_launcher(
    tree: &Value, pid: u32, launcher: &str, workspace: &str,
) -> Option<(View, bool)> {
    fn collect<'a>(
        node: &'a Value,
        workspace: Option<&'a str>,
        out: &mut Vec<(Option<&'a str>, &'a Value)>,
    ) {
        let ws = if node["type"] == "workspace" {
            node["name"].as_str()
        } else {
            workspace
        };
        if node["pid"].is_u64() || node["shell"].is_string() {
            out.push((ws, node));
        }
        for list in ["nodes", "floating_nodes"] {
            for child in node[list].as_array().into_iter().flatten() {
                collect(child, ws, out);
            }
        }
    }
    let mut views = Vec::new();
    collect(tree, None, &mut views);
    // Reconnect has no parking lease. A second mapped view, including an
    // in-process dialog, prevents us from treating the launcher as orphaned.
    let [(ws, v)] = views.as_slice() else { return None };
    let view = View::from(v)?;
    if *ws != Some(workspace) || view.pid != pid || v["app_id"] != launcher
        || v["type"] != "con" || v["shell"] != "xdg_shell"
    {
        return None;
    }
    Some((view, v["focused"] == true && v["fullscreen_mode"] == 1))
}

#[cfg(test)]
async fn reconcile_orphaned_parked_launcher<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S,
    pid: u32,
    launcher: &str,
) -> Result<bool> {
    reconcile_with_snapshot(commands, pid, launcher, |_| {}).await
}

#[cfg(any(test, target_os = "linux"))]
async fn reconcile_with_snapshot<S: AsyncRead + AsyncWrite + Unpin>(
    commands: &mut S, pid: u32, launcher: &str, seed: impl FnOnce(&Value),
) -> Result<bool> {
    let tree = window_tree(commands).await?;
    seed(&tree);
    let candidate = |tree: &Value, workspace: &str| {
        sole_reconnect_launcher(tree, pid, launcher, workspace).map(|(view, _)| view)
    };
    let Some(target) = candidate(&tree, "9001") else {
        return Ok(false);
    };
    if candidate(&window_tree(commands).await?, "9001") != Some(target) {
        return Ok(false);
    }
    let id = target.id;
    let move_cmd = format!(
        r#"[con_id={id} pid={pid} app_id="^{launcher}$" workspace="^9001$" tiling] move container to workspace 1"#
    );
    if run_command(commands, &move_cmd).await?[0]["success"] != true {
        return Ok(false);
    }
    // Reconnect has no lease to retry later. Give a partial restore one
    // bounded, fresh observation and only retry display work, never the move.
    let selector = format!(r#"[con_id={id} pid={pid} app_id="^{launcher}$" workspace="^1$" tiling]"#);
    let mut show_acked = false;
    for retry in [false, true] {
        if retry {
            tokio::time::sleep(DEBOUNCE).await;
        }
        let tree = window_tree(commands).await?;
        let home = sole_reconnect_launcher(&tree, pid, launcher, "1");
        if home == Some((target, true)) && show_acked {
            return Ok(true);
        }
        if home.map(|(view, _)| view) != Some(target) {
            if !retry && candidate(&tree, "9001") == Some(target) {
                // The move ACK arrived before the tree showed relocation.
                // Observe once more, but do not issue any command yet.
                continue;
            }
            return Ok(false);
        }
        let (action, reply_count) = match restore_target(&tree, pid, launcher).filter(|v| v.id == id) {
            Some(v) if v.needs_focus => ("focus, fullscreen enable", 2),
            Some(_) => ("fullscreen enable", 1),
            None if home == Some((target, true)) => ("fullscreen enable", 1),
            None => continue,
        };
        let reply = run_command(commands, &format!("{selector} {action}")).await?;
        if !reply.as_array().is_some_and(|acks| {
            acks.len() == reply_count && acks.iter().all(|ack| ack["success"] == true)
        }) {
            continue;
        }
        show_acked = true;
        match sole_reconnect_launcher(&window_tree(commands).await?, pid, launcher, "1") {
            Some((view, shown)) if view == target => {
                if shown {
                    return Ok(true);
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RestoreTarget {
    id: u64,
    needs_focus: bool,
}

fn restore_target(tree: &Value, pid: u32, launcher: &str) -> Option<RestoreTarget> {
    restore_target_ignoring(tree, pid, launcher, &|_| false)
}

fn restore_target_ignoring(
    tree: &Value, pid: u32, launcher: &str, ignore: &impl Fn(&Value) -> bool,
) -> Option<RestoreTarget> {
    // A dialog or another game might still be present. Restrict restoration
    // to a sole native launcher on the active workspace.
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
        use super::plan::{resolve_multi_window_exit_focus, MultiWindowExitFocus, SessionWindow};
        let mut remaining = Vec::with_capacity(views.len());
        let mut home = None;
        for v in views {
            let view = View::from(v)?;
            let launcher_window = view.pid == pid && v["app_id"] == launcher
                && v["type"] == "con" && v["shell"] == "xdg_shell";
            if launcher_window && home.replace(v).is_some() {
                return None;
            }
            let companion = !launcher_window && ignore(v);
            // Never let an unknown or hidden foreign window authorize stealing
            // focus. It is not a placeholder merely because it is invisible.
            if !launcher_window && !companion && v["visible"] != true {
                return None;
            }
            remaining.push(SessionWindow {
                con_id: view.id, is_launcher: launcher_window, visible: v["visible"] == true,
                focused: v["focused"] == true, is_placeholder: companion,
            });
        }
        let MultiWindowExitFocus::RefocusLauncher { con_id: id } =
            resolve_multi_window_exit_focus(&remaining) else { return None };
        let v = home?;
        if v["id"].as_u64() != Some(id) { return None; }
        if v["focused"] == true && v["fullscreen_mode"] == 0 {
            return Some(RestoreTarget { id, needs_focus: false });
        }
        // If Sway left the sole native launcher unfocused on the active
        // workspace (whether tiled or fullscreen), explicitly focus and
        // enforce fullscreen so Aurora Home is never stranded unfocused.
        if v["focused"] == false
            && matches!(v["fullscreen_mode"].as_u64(), Some(0 | 1))
            && (tree["focused"] == true || v["visible"] == true)
        {
            return Some(RestoreTarget { id, needs_focus: true });
        }
        return None;
    }
    tree["nodes"]
        .as_array()?
        .iter()
        .find_map(|child| restore_target_ignoring(child, pid, launcher, ignore))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn w38_sdr_owner_nominates_only_child_and_drops_exact_silent_lease() {
        let (stream, mut peer) = tokio::io::duplex(256);
        let lease = sdr_owner_lease(stream, 42);
        tokio::pin!(lease);
        let expected = encode_ipc_request(ODIN_OWNER, "TEAR_OWNER1 42").unwrap();
        let mut sent = vec![0; expected.len()];
        tokio::select! {
            _ = &mut lease => panic!("ended before owner receipt"),
            n = peer.read_exact(&mut sent) => { n.unwrap(); }
        }
        assert_eq!(sent, expected);
        peer.write_all(&encode_ipc_request(ODIN_OWNER, r#"[{"success":true}]"#).unwrap())
            .await.unwrap();
        // No second command, including TEAR1, HDR BIND or CLEAR.
        tokio::select! {
            biased;
            _ = &mut lease => panic!("successful owner must retain its stream"),
            _ = peer.read_u8() => panic!("unexpected second request"),
            _ = std::future::ready(()) => {}
        }
        drop(peer);
        lease.await.unwrap();

        // Cancellation, including managed replacement, releases the peer
        // without any command on a fresh connection.
        let (stream, mut peer) = tokio::io::duplex(256);
        let mut lease = Box::pin(sdr_owner_lease(stream, 43));
        let expected = encode_ipc_request(ODIN_OWNER, "TEAR_OWNER1 43").unwrap();
        tokio::select! {
            _ = &mut lease => panic!("ended before receipt"),
            n = peer.read_exact(&mut sent) => { n.unwrap(); }
        }
        assert_eq!(sent, expected);
        drop(lease);
        let mut byte = [0; 1];
        assert_eq!(peer.read(&mut byte).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn w38_sdr_unsupported_ambiguous_or_unmatched_owner_is_not_a_grant() {
        for response in [
            encode_ipc_request(ODIN_OWNER, r#"[{"success":false}]"#).unwrap(),
            encode_ipc_request(ODIN_OWNER, "[[true]]").unwrap(),
            encode_ipc_request(ODIN_OWNER, r#"[{"success":true,"ticket":1}]"#).unwrap(),
            encode_ipc_request(ODIN_OWNER, r#"[{"success":false,"success":true}]"#).unwrap(),
            encode_ipc_request(2, r#"[{"success":true}]"#).unwrap(),
            encode_ipc_request(ODIN_OWNER, &" ".repeat(129)).unwrap(),
        ] {
            let (stream, mut peer) = tokio::io::duplex(256);
            peer.write_all(&response).await.unwrap();
            assert!(sdr_owner_lease(stream, 9).await.is_err());
            let mut sent = vec![];
            peer.read_to_end(&mut sent).await.unwrap();
            assert_eq!(sent, encode_ipc_request(ODIN_OWNER, "TEAR_OWNER1 9").unwrap());
        }
        for pid in [0, 1, u32::MAX] {
            let (stream, mut peer) = tokio::io::duplex(256);
            assert!(sdr_owner_lease(stream, pid).await.is_err());
            let mut sent = vec![];
            peer.read_to_end(&mut sent).await.unwrap();
            assert!(sent.is_empty());
        }
    }

    #[tokio::test]
    async fn headroom_fragmented_owner_frames_and_fail_closed_errors() {
        let packet = |v| encode_ipc_request(ODIN_OWNER, v).unwrap();
        let (mut writer, mut reader) = tokio::io::duplex(1);
        let write = async {
            for bytes in [packet("1"), packet("3"), packet("P27"), packet("0"), packet("1"), packet("2")] {
                writer.write_all(&bytes).await.unwrap();
            }
        };
        let read = async {
            for expected in [HeadroomEdge::On, HeadroomEdge::Off, HeadroomEdge::Menu(27), HeadroomEdge::Off, HeadroomEdge::On] {
                assert_eq!(headroom_transition(&mut reader).await.unwrap(), expected);
            }
            assert!(headroom_transition(&mut reader).await.is_err());
        };
        tokio::join!(write, read);
        let mut bad_magic = packet("1");
        bad_magic[0] = 0;
        for invalid in [bad_magic, packet("?"), packet("01"), packet("P0"), packet("P01"), packet("P-1"), packet("P18446744073709551616"), packet("1")[..14].to_vec(),
            encode_ipc_request(WINDOW, "1").unwrap(), vec![]] {
            assert!(headroom_transition(&mut invalid.as_slice()).await.is_err());
        }
    }
    use serde_json::json;
    #[test]
    fn w34_tree_requires_owned_visible_focused_launcher() {
        let v = json!({"id":7,"pid":57,"type":"con","shell":"xdg_shell","app_id":"Home",
            "urgent":true,"visible":true,"focused":true,"fullscreen_mode":1});
        let tree = |v: Value| json!({"nodes":[],"floating_nodes":[v]});
        assert!(tree_launcher_foreground(&tree(v.clone()), 57, "Home", Some(View{id:7,pid:57})));
        assert!(!tree_launcher_foreground(&tree(v.clone()), 57, "Home", Some(View{id:8,pid:57})));
        for (key, val) in [("visible", json!(false)), ("focused", json!(false)),
                            ("pid", json!(58)), ("shell", json!("xwayland")), ("app_id", json!("Other"))] {
            let mut other = v.clone(); other[key] = val;
            assert!(!tree_launcher_foreground(&tree(other), 57, "Home", None));
        }
    }

    #[test]
    fn w20_urgent_post_exit_only_rechecks_our_native_launcher_on_the_visible_workspace() {
        let mut home = json!({"id":7,"pid":57,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "urgent":true,"visible":true,"focused":false,"fullscreen_mode":0,"nodes":[],"floating_nodes":[]});
        let wake = |v: &Value| urgent_native_home(&json!({"change":"urgent","container":v}), 57, "SteamInRust");
        assert!(wake(&home));
        let ws = |v: Vec<Value>| json!({"type":"workspace","focused":true,"nodes":v,"floating_nodes":[]});
        let selected = restore_target(&ws(vec![home.clone()]), 57, "SteamInRust").unwrap();
        assert_eq!((selected.id, selected.needs_focus), (7, true));
        assert!(restore_target(&ws(vec![home.clone(), json!({"type":"con","id":8,"pid":201})]), 57, "SteamInRust").is_none());
        home["pid"] = json!(58); assert!(!wake(&home));
        home["pid"] = json!(57); home["urgent"] = json!(false); assert!(!wake(&home));
    }

    #[test]
    fn w32_close_replay_keeps_real_game_then_restores_home_over_placeholder() {
        let home = json!({"type":"con","id":7,"pid":57,"shell":"xdg_shell","app_id":"FixtureHome",
            "focused":false,"visible":true,"fullscreen_mode":0});
        let placeholder = json!({"type":"con","id":9,"pid":100,"shell":"xwayland",
            "visible":true,"focused":false,"fullscreen_mode":0,"rect":{"width":1,"height":1}});
        let mut game = json!({"type":"con","id":8,"pid":99,"shell":"xwayland",
            "visible":true,"focused":true,"fullscreen_mode":1,"rect":{"width":1920,"height":1080}});
        let scene = |views: Vec<Value>| json!({"type":"workspace","focused":true,"nodes":views});
        let watch = Watch::new(57, |_| None);
        let decide = |tree: &Value| restore_target_ignoring(tree, 57, "FixtureHome",
            &|v| watch.ignorable_companion(v));
        assert_eq!(decide(&scene(vec![home.clone(), game.clone(), placeholder.clone()])), None);
        game["visible"] = json!(false);
        assert_eq!(decide(&scene(vec![home.clone(), game, placeholder.clone()])), None);
        assert_eq!(decide(&scene(vec![home, placeholder])), Some(RestoreTarget { id:7, needs_focus:true }));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w32_close_replay_issues_one_home_ack_only_after_last_real_window() {
        let (mut server, mut commands) = tokio::io::duplex(64 * 1024);
        let home = json!({"type":"con","id":7,"pid":57,"shell":"xdg_shell","app_id":"AuroraFixture",
            "focused":false,"visible":true,"fullscreen_mode":0});
        let small = json!({"type":"con","id":10,"pid":100,"shell":"xwayland",
            "focused":false,"visible":true,"fullscreen_mode":0,"rect":{"width":1,"height":1}});
        let game = json!({"type":"con","id":8,"pid":99,"shell":"xwayland",
            "visible":true,"focused":true,"fullscreen_mode":1,"rect":{"width":1920,"height":1080}});
        let before = json!({"type":"workspace","focused":true,"nodes":[&home,&small,game]});
        let after = json!({"type":"workspace","focused":true,"nodes":[home,small]});
        let drive = async {
            let mut dedupe = RefocusDedupe::default();
            let watch = Watch::new(57, |_| None);
            for expected in [false,true] {
                let ack = restore_launcher_if_needed(&mut commands, 57, "AuroraFixture",
                    |node| watch.ignorable_companion(node), &mut dedupe, Instant::now(), "fixture").await.unwrap();
                assert_eq!(ack, expected);
            }
        };
        let replay = async {
            ipc_exchange(&mut server, GET_TREE, "", &before).await;
            ipc_exchange(&mut server, GET_TREE, "", &after).await;
            ipc_exchange(&mut server, RUN_COMMAND, "[con_id=7 pid=57 tiling] focus, fullscreen enable",
                &json!([{"success":true},{"success":true}])).await;
        };
        tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(drive,replay) }).await.unwrap();
    }

    #[test]
    fn only_restore_a_sole_focused_native_launcher() {
        let view =
            json!({"pid":42,"id":301,"type":"con","shell":"xdg_shell","app_id":"SteamInRust","focused":true,"fullscreen_mode":0});
        let mut tree = json!({"type":"workspace","nodes":[view]});
        assert_eq!(
            restore_target(&tree, 42, "SteamInRust"),
            Some(RestoreTarget { id: 301, needs_focus: false })
        );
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
        // Unfocused sole launcher on the active workspace (or visible) must
        // request `focus, fullscreen enable` for both tiled and fullscreen states.
        for mode in [0, 1] {
            let mut stranded = tree.clone();
            stranded["focused"] = json!(true);
            stranded["nodes"][0]["focused"] = json!(false);
            stranded["nodes"][0]["fullscreen_mode"] = json!(mode);
            assert_eq!(
                restore_target(&stranded, 42, "SteamInRust"),
                Some(RestoreTarget { id: 301, needs_focus: true })
            );
        }
        let mut visible_stranded = tree.clone();
        visible_stranded["nodes"][0]["focused"] = json!(false);
        visible_stranded["nodes"][0]["visible"] = json!(true);
        assert_eq!(
            restore_target(&visible_stranded, 42, "SteamInRust"),
            Some(RestoreTarget { id: 301, needs_focus: true })
        );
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

    #[test]
    fn repaint_request_frame_is_raw_fixed_payload_not_a_command() {
        let frame = encode_ipc_request(SEND_TICK, REPAINT_TICK_PAYLOAD).unwrap();
        assert_eq!(&frame[..6], b"i3-ipc");
        assert_eq!(&frame[6..10], &14_u32.to_ne_bytes());
        assert_eq!(&frame[10..14], &10_u32.to_ne_bytes());
        assert_eq!(&frame[14..], b"aurora-repaint");
        assert_eq!(frame.len(), 28);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn idle_transition_deadline_writes_one_tick_to_command_socket_only() {
        let (events, event_peer) = tokio::io::duplex(128);
        let (commands, mut command_peer) = tokio::io::duplex(128);
        let mut connection = Events::mock_connection(events, commands);
        let mut watch = Watch::new(42, |_| None);
        let mut budget = super::super::RepaintTickBudget::default();
        let peer = async {
            // No window event and no compositor/device are involved. Read the
            // actual bytes the observer emitted after the watchdog deadline.
            let mut frame = [0u8; 28];
            tokio::time::timeout(Duration::from_secs(5), command_peer.read_exact(&mut frame)).await.unwrap().unwrap();
            assert_eq!(frame.as_slice(), encode_ipc_request(10, "aurora-repaint").unwrap());
            command_peer.write_all(&ipc_packet(10, &json!({"success":true}))).await.unwrap();
            drop(event_peer); // let observe finish via the normal EOF path
        };
        let (result, ()) = tokio::join!(connection.observe(42, &mut watch, false, &mut budget), peer);
        assert!(result.is_err());
        assert_eq!((budget.attempts, budget.acknowledged, budget.failed), (1, 1, 0));
        drop(connection);
        let mut rest = Vec::new();
        command_peer.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty(), "a tick must never also send a power/focus command");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn repaint_tick_uses_exact_send_tick_frame_and_requires_boolean_receipt() {
        for (response, expected) in [
            (json!({"success": true}), Some(true)), (json!({"success": false}), Some(false)),
            (json!({"success": "true"}), None), (json!([{"success": true}]), None),
        ] {
            let (mut client, mut peer) = tokio::io::duplex(128);
            let (receipt, ()) = tokio::join!(send_repaint_tick(&mut client),
                ipc_exchange(&mut peer, 10, "aurora-repaint", &response));
            assert_eq!(receipt.ok(), expected);
        }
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

    #[tokio::test(flavor = "current_thread")]
    async fn w31_display_watch_subscribes_output_only_and_bounds_started_frame() {
        let (mut client, mut server) = tokio::io::duplex(256);
        let accept_reply = json!({"success": true});
        let (ack, ()) = tokio::join!(subscribe_display_output(&mut client),
            ipc_exchange(&mut server, SUBSCRIBE, r#"["output"]"#, &accept_reply));
        assert!(ack.is_ok());
        server.write_all(&ipc_packet(OUTPUT, &json!({"change":"unspecified"}))).await.unwrap();
        assert!(next_display_output(&mut client).await.is_ok());
        server.write_all(&ipc_packet(WINDOW, &json!({}))).await.unwrap();
        assert!(next_display_output(&mut client).await.is_err());
        let (mut client, mut server) = tokio::io::duplex(256);
        server.write_all(&MAGIC[..1]).await.unwrap();
        let error = next_display_output(&mut client).await.unwrap_err();
        assert!(error.to_string().contains("display event frame timed out"));
        let (mut client, mut server) = tokio::io::duplex(256);
        let reject_reply = json!({"success": false});
        let (rejection, ()) = tokio::join!(subscribe_display_output(&mut client),
            ipc_exchange(&mut server, SUBSCRIBE, r#"["output"]"#, &reject_reply));
        assert!(rejection.is_err());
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
    async fn w20_empty_workspace_then_urgent_home_refocuses_without_switching_workspaces() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(APP, |_| None);
        let home = json!({"type":"con","id":7,"pid":APP,"app_id":"SteamInRust","shell":"xdg_shell",
            "urgent":true,"visible":true,"focused":false,"fullscreen_mode":1,"nodes":[],"floating_nodes":[]});
        let scenario = async {
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"close","container":{"id":216,"pid":201}}))).await.unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &json!({"type":"workspace","focused":true,"nodes":[],"floating_nodes":[]})).await;
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"fullscreen_mode","container":&home}))).await.unwrap();
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"urgent","container":&home}))).await.unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &json!({"type":"workspace","focused":true,"nodes":[&home],"floating_nodes":[]})).await;
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=7 pid=57 tiling] focus, fullscreen enable",
                &json!([{"success":true},{"success":true}])).await;
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"urgent","container":&home}))).await.unwrap();
            let mut byte = [0; 1];
            assert!(tokio::time::timeout(Duration::from_millis(60), control.read(&mut byte)).await.is_err());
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

    #[test]
    fn reconnect_backoff_scales_and_caps_at_2s() {
        assert_eq!(reconnect_backoff(0), Duration::from_millis(100));
        assert_eq!(reconnect_backoff(1), Duration::from_millis(250));
        assert_eq!(reconnect_backoff(2), Duration::from_millis(500));
        assert_eq!(reconnect_backoff(3), Duration::from_millis(1000));
        assert_eq!(reconnect_backoff(4), Duration::from_millis(2000));
        assert_eq!(reconnect_backoff(12), Duration::from_millis(2000));
    }

    #[test]
    fn orphaned_parked_launcher_requires_no_mapped_games() {
        const APP: u32 = 57;
        let orphaned = json!({
            "type": "root",
            "nodes": [{
                "type": "output",
                "name": "DSI-1",
                "nodes": [
                    {"type": "workspace", "name": "1", "nodes": [], "floating_nodes": []},
                    {"type": "workspace", "name": "9001", "nodes": [{
                        "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                        "app_id": "SteamInRust", "focused": false, "fullscreen_mode": 0
                    }], "floating_nodes": []}
                ]
            }]
        });
        assert_eq!(sole_reconnect_launcher(&orphaned, APP, "SteamInRust", "9001"),
            Some((View { id: 7, pid: APP }, false)));

        let with_game = json!({
            "type": "root",
            "nodes": [{
                "type": "output",
                "name": "DSI-1",
                "nodes": [
                    {"type": "workspace", "name": "1", "nodes": [{
                        "pid": 201, "id": 216, "type": "con", "shell": "xwayland",
                        "focused": true, "fullscreen_mode": 1
                    }], "floating_nodes": []},
                    {"type": "workspace", "name": "9001", "nodes": [{
                        "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                        "app_id": "SteamInRust", "focused": false, "fullscreen_mode": 0
                    }], "floating_nodes": []}
                ]
            }]
        });
        assert_eq!(sole_reconnect_launcher(&with_game, APP, "SteamInRust", "9001"), None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn transient_timeout_continues_event_loop_without_parking() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(APP, |_| None);

        let focused_tree = json!({
            "type": "workspace",
            "nodes": [{
                "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": true, "fullscreen_mode": 0
            }]
        });

        let scenario = async {
            // 1. Game closes, triggering GET_TREE. Read the request header and
            // intentionally do not reply so IPC_READ_TIMEOUT fires transiently.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"close","container":{"id":216,"pid":201,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            let mut stalled_hdr = [0u8; 14];
            tokio::time::timeout(Duration::from_secs(2), control.read_exact(&mut stalled_hdr))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&stalled_hdr[..6], MAGIC);
            assert_eq!(u32::from_ne_bytes(stalled_hdr[10..14].try_into().unwrap()), GET_TREE);

            // Wait slightly past IPC_READ_TIMEOUT so the transient timeout is
            // absorbed and launcher_restore_pending is armed.
            tokio::time::sleep(IPC_READ_TIMEOUT + Duration::from_millis(60)).await;

            // 2. Subsequent launcher focus event must still be processed cleanly
            // (event loop did NOT park or terminate on the single timeout).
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
        };

        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended early on transient timeout: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(3), scenario) => done.unwrap(),
        }
    }

    const RECONNECT_MOVE: &str =
        r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#;
    const RECONNECT_SHOW: &str =
        r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^1$" tiling] fullscreen enable"#;
    const RECONNECT_FOCUS_SHOW: &str =
        r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^1$" tiling] focus, fullscreen enable"#;

    fn reconnect_launcher_tree(parked: bool, fullscreen: bool) -> Value {
        let mut tree = json!({"type":"root","nodes":[{"type":"output","name":"DSI-1","nodes":[
            {"type":"workspace","name":"1","nodes":[],"floating_nodes":[]},
            {"type":"workspace","name":"9001","nodes":[],"floating_nodes":[]}
        ]}]});
        let ws = if parked { 1 } else { 0 };
        tree["nodes"][0]["nodes"][ws]["nodes"] = json!([{
            "pid":57, "id":7, "type":"con", "shell":"xdg_shell", "app_id":"SteamInRust",
            "focused":!parked, "visible":!parked, "fullscreen_mode":u8::from(fullscreen)
        }]);
        tree
    }

    #[tokio::test(flavor = "current_thread")]
    async fn disconnect_triggers_reconnect_and_reconciles_orphaned_workspace_9001() {
        const APP: u32 = 57;
        let (compositor1, stream1) = tokio::io::duplex(4096);
        let (_control1, commands1) = tokio::io::duplex(4096);
        let initial = Events::mock_connection(stream1, commands1);

        let (mut compositor2, stream2) = tokio::io::duplex(64 * 1024);
        let (mut control2, commands2) = tokio::io::duplex(64 * 1024);
        let mut second = Some(Events::mock_connection(stream2, commands2));

        let orphaned_tree = reconnect_launcher_tree(true, false);

        let reconnect_attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts_ref = std::sync::Arc::clone(&reconnect_attempts);

        let runner = follow_with_reconnect(
            initial,
            APP,
            false,
            |_| None,
            move || {
                attempts_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let next = second.take();
                async move {
                    next.ok_or_else(|| Box::<dyn std::error::Error>::from("test reconnect finished"))
                }
            },
            1,
            Some(Duration::from_millis(5)),
        );

        let scenario = async {
            // Drop first compositor stream to trigger EOF disconnect.
            drop(compositor1);

            let ok = json!([{"success":true}]);
            for _ in 0..2 {
                ipc_exchange(&mut control2, GET_TREE, "", &orphaned_tree).await;
            }
            ipc_exchange(&mut control2, RUN_COMMAND, RECONNECT_MOVE, &ok).await;
            let moved = reconnect_launcher_tree(false, false);
            ipc_exchange(&mut control2, GET_TREE, "", &moved).await;
            ipc_exchange(&mut control2, RUN_COMMAND, RECONNECT_SHOW, &json!([{"success":false}])).await;
            // No event kicks off the retry: the reconnect path itself must
            // re-read Home and retry only fullscreen, not the move.
            ipc_exchange(&mut control2, GET_TREE, "", &moved).await;
            ipc_exchange(&mut control2, RUN_COMMAND, RECONNECT_SHOW, &ok).await;
            ipc_exchange(&mut control2, GET_TREE, "", &reconnect_launcher_tree(false, true)).await;

            // Close the reconnected stream so follow_with_reconnect exits cleanly.
            compositor2.shutdown().await.unwrap();
        };

        let (_, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(runner, scenario)
        })
        .await
        .unwrap();
        assert!(
            reconnect_attempts.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "expected at least one reconnect attempt"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_reconnect_timeout_replaces_stale_command_socket_without_replaying_move() {
        const APP: u32 = 57;
        for keep_subscription in [true, false] {
            let (initial_events, initial_stream) = tokio::io::duplex(4096);
            let (_initial_control, initial_commands) = tokio::io::duplex(4096);
            let initial = Events::mock_connection(initial_stream, initial_commands);
            let (mut resumed_events, resumed_stream) = tokio::io::duplex(4096);
            let (mut fallback_events, fallback_stream) = tokio::io::duplex(4096);
            let (mut stale_control, stale_commands) = tokio::io::duplex(4096);
            let (mut clean_control, clean_commands) = tokio::io::duplex(4096);
            let resumed = Events::mock_connection(resumed_stream, stale_commands);
            let (resumed, fallback) = if keep_subscription {
                let mut replacement = Some(clean_commands);
                (resumed.with_command_reconnector(move || replacement.take()), None)
            } else {
                (resumed, Some(Events::mock_connection(fallback_stream, clean_commands)))
            };
            let mut connections = [Some(resumed), fallback].into_iter().flatten();
            let runner = follow_with_reconnect(
                initial, APP, false, |_| None,
                move || {
                    let next = connections.next();
                    async move { next.ok_or_else(|| Box::<dyn std::error::Error>::from("test reconnect finished")) }
                },
                2, Some(Duration::from_millis(5)),
            );
            let scenario = async {
                drop(initial_events);
                let parked = reconnect_launcher_tree(true, false);
                let moved = reconnect_launcher_tree(false, false);
                let ok = json!([{"success":true}]);
                for _ in 0..2 {
                    ipc_exchange(&mut stale_control, GET_TREE, "", &parked).await;
                }
                ipc_exchange(&mut stale_control, RUN_COMMAND, RECONNECT_MOVE, &ok).await;
                ipc_exchange(&mut stale_control, GET_TREE, "", &moved).await;

                let (len, kind) = recv_header(&mut stale_control).await.unwrap();
                assert_eq!((len, kind), (RECONNECT_SHOW.len(), RUN_COMMAND));
                let mut body = vec![0; len];
                stale_control.read_exact(&mut body).await.unwrap();
                assert_eq!(body, RECONNECT_SHOW.as_bytes());
                // IPC_READ_TIMEOUT aborts read_exact while part of the reply
                // header is in flight. The next event must use a fresh socket.
                stale_control.write_all(&ipc_packet(RUN_COMMAND, &ok)[..7]).await.unwrap();
                assert!(stale_control.read_u8().await.is_err(), "stale command socket was reused");

                let active_events = if keep_subscription { &mut resumed_events } else { &mut fallback_events };
                active_events.write_all(&ipc_packet(OUTPUT, &json!({"change":"unspecified"}))).await.unwrap();
                // The only next tree read is from the normal OUTPUT handler;
                // a second reconciliation would ask for GET_TREE again.
                ipc_exchange(&mut clean_control, GET_TREE, "", &moved).await;
                ipc_exchange(&mut clean_control, RUN_COMMAND, "[con_id=7 pid=57 tiling] fullscreen enable", &ok).await;
                active_events.shutdown().await.unwrap();
            };
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(runner, scenario) })
                .await
                .expect("interrupted reconciliation did not resume on clean IPC");
        }
    }

    async fn replay_reconnect_home(
        parked: &Value,
        steps: &[(u32, &str, &Value)],
        expected: bool,
        next_tree: Option<&Value>,
    ) {
        let (mut control, mut commands) = tokio::io::duplex(4096);
        let client = async {
            let reconcile = reconcile_orphaned_parked_launcher(&mut commands, 57, "SteamInRust");
            assert_eq!(reconcile.await.unwrap(), expected);
            if next_tree.is_some() {
                // A later reconnect seeing the window already moved has no move to issue.
                assert!(!reconcile_orphaned_parked_launcher(&mut commands, 57, "SteamInRust").await.unwrap());
            }
            commands.shutdown().await.unwrap();
        };
        let compositor = async {
            ipc_exchange(&mut control, GET_TREE, "", parked).await;
            for &(kind, command, reply) in steps {
                ipc_exchange(&mut control, kind, command, reply).await;
            }
            if let Some(tree) = next_tree {
                ipc_exchange(&mut control, GET_TREE, "", tree).await;
            }
            assert!(control.read_u8().await.is_err(), "unexpected reconnect command");
        };
        tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(client, compositor) })
            .await
            .expect("unexpected reconnect command or missing IPC receipt");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_reconnect_rejects_partial_restore_without_repeating_move() {
        let parked = reconnect_launcher_tree(true, false);
        let moved = reconnect_launcher_tree(false, false);
        let dialog = json!([{"pid":57,"id":81,"type":"con","shell":"xdg_shell","app_id":"dialog"}]);
        let mut occupied_before = parked.clone();
        occupied_before["nodes"][0]["nodes"][0]["floating_nodes"] = dialog.clone();
        let mut occupied_after = moved.clone();
        occupied_after["nodes"][0]["nodes"][0]["floating_nodes"] = dialog;
        let mut replaced = moved.clone();
        replaced["nodes"][0]["nodes"][0]["nodes"][0]["id"] = json!(17);
        let ok = json!([{"success":true}]);
        let refused = json!([{"success":false}]);
        let discovery = (GET_TREE, "", &parked);
        let move_home = (RUN_COMMAND, RECONNECT_MOVE, &ok);
        let observe_moved = (GET_TREE, "", &moved);
        let show_home = (RUN_COMMAND, RECONNECT_SHOW, &ok);
        let reject_show = (RUN_COMMAND, RECONNECT_SHOW, &refused);

        replay_reconnect_home(&parked, &[(GET_TREE, "", &occupied_before)], false, None).await;
        for changed in [&occupied_after, &replaced] {
            replay_reconnect_home(
                &parked, &[discovery, move_home, (GET_TREE, "", changed)], false, Some(changed),
            ).await;
        }
        replay_reconnect_home(
            &parked,
            &[discovery, move_home, observe_moved, reject_show, observe_moved, reject_show],
            false, Some(&moved),
        ).await;
        replay_reconnect_home(
            &parked,
            &[discovery, move_home, observe_moved, show_home, observe_moved,
                observe_moved, show_home, observe_moved],
            false, Some(&moved),
        ).await;
        replay_reconnect_home(
            &parked, &[discovery, move_home, observe_moved, reject_show,
                (GET_TREE, "", &occupied_after)], false, Some(&occupied_after),
        ).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_reconnect_move_ack_is_not_a_relocation() {
        let parked = reconnect_launcher_tree(true, false);
        let moved = reconnect_launcher_tree(false, false);
        let shown = reconnect_launcher_tree(false, true);
        let ok = json!([{"success":true}]);
        let refused = json!([{"success":false}]);
        let discovery = (GET_TREE, "", &parked);
        let move_home = (RUN_COMMAND, RECONNECT_MOVE, &ok);
        replay_reconnect_home(
            &parked, &[discovery, (RUN_COMMAND, RECONNECT_MOVE, &refused)], false, None,
        ).await;
        // Success with a still-parked tree must not cause fullscreen or another move.
        replay_reconnect_home(
            &parked, &[discovery, move_home, discovery, discovery], false, None,
        ).await;
        replay_reconnect_home(
            &parked, &[discovery, move_home, discovery, (GET_TREE, "", &moved),
                (RUN_COMMAND, RECONNECT_SHOW, &ok), (GET_TREE, "", &shown)], true, Some(&shown),
        ).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_reconnect_finishes_partial_home_without_repeating_move() {
        let parked = reconnect_launcher_tree(true, false);
        let moved = reconnect_launcher_tree(false, false);
        let shown = reconnect_launcher_tree(false, true);
        let mut unfocused = shown.clone();
        unfocused["nodes"][0]["nodes"][0]["nodes"][0]["focused"] = json!(false);
        let ok = json!([{"success":true}]);
        let both_ok = json!([{"success":true},{"success":true}]);
        let discovery = (GET_TREE, "", &parked);
        let move_home = (RUN_COMMAND, RECONNECT_MOVE, &ok);
        let observe_moved = (GET_TREE, "", &moved);
        let observe_shown = (GET_TREE, "", &shown);
        let show_home = (RUN_COMMAND, RECONNECT_SHOW, &ok);
        let observe_unfocused = (GET_TREE, "", &unfocused);

        // Normal success control; the next reconnect must not move again.
        replay_reconnect_home(&parked, &[discovery, move_home, observe_moved, show_home, observe_shown],
            true, Some(&shown)).await;
        // An ACK with lagging tree state can be confirmed without a second show command.
        replay_reconnect_home(&parked, &[discovery, move_home, observe_moved, show_home, observe_moved, observe_shown],
            true, Some(&shown)).await;
        replay_reconnect_home(&parked, &[discovery, move_home, observe_moved, show_home, observe_unfocused,
                observe_unfocused, (RUN_COMMAND, RECONNECT_FOCUS_SHOW, &both_ok), observe_shown],
            true, Some(&shown)).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unfocused_sole_launcher_on_active_workspace_issues_focus_and_fullscreen() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(APP, |_| None);

        let stranded_tree = json!({
            "type": "workspace",
            "focused": true,
            "nodes": [{
                "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": false, "visible": true, "fullscreen_mode": 0
            }]
        });

        let scenario = async {
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"close","container":{"id":216,"pid":201,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &stranded_tree).await;
            ipc_exchange(
                &mut control,
                RUN_COMMAND,
                "[con_id=7 pid=57 tiling] focus, fullscreen enable",
                &json!([{"success":true},{"success":true}]),
            )
            .await;
        };

        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(2), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn transient_timeout_reconnects_command_socket_to_avoid_late_reply_desync() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control1, commands1) = tokio::io::duplex(64 * 1024);
        let (mut control2, commands2) = tokio::io::duplex(64 * 1024);
        let mut replacement = Some(commands2);
        let mut events = Events::mock_connection(stream, commands1)
            .with_command_reconnector(move || replacement.take());
        let watch = Watch::new(APP, |_| None);

        let focused_tree = json!({
            "type": "workspace",
            "nodes": [{
                "pid": APP, "id": 7, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "focused": true, "fullscreen_mode": 0
            }]
        });

        let scenario = async {
            // 1. Trigger GET_TREE on control1 and let IPC_READ_TIMEOUT expire.
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"close","container":{"id":216,"pid":201,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            let mut stalled_hdr = [0u8; 14];
            tokio::time::timeout(Duration::from_secs(2), control1.read_exact(&mut stalled_hdr))
                .await
                .unwrap()
                .unwrap();
            tokio::time::sleep(IPC_READ_TIMEOUT + Duration::from_millis(60)).await;

            // Even if a late stale reply arrives on the old command socket, the
            // reconnected socket (control2) handles subsequent commands cleanly.
            let _ = control1.write_all(&ipc_packet(RUN_COMMAND, &json!([{"success":false}]))).await;

            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change":"focus","container":{"id":7,"pid":APP,"fullscreen_mode":0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control2, GET_TREE, "", &focused_tree).await;
            ipc_exchange(
                &mut control2,
                RUN_COMMAND,
                "[con_id=7 pid=57 tiling] fullscreen enable",
                &json!([{"success":true}]),
            )
            .await;
        };

        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(3), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn restore_flow_wait_rearms_bounded_retry_without_further_events() {
        const APP: u32 = 57;
        const GAME_PID: u32 = 201;
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let populated = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(1));
        let mut watch = Watch::new(APP, |pid| {
            (pid == GAME_PID).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 44))
        });
        let pop_clone = std::sync::Arc::clone(&populated);
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, pop_clone.clone()))));

        let split_tree = json!({
            "type": "root",
            "nodes": [
                {"name": "__i3", "type": "output", "nodes": [{"name": "__i3_scratch", "type": "workspace", "nodes": [], "floating_nodes": []}], "floating_nodes": []},
                {
                    "type": "output", "name": "DSI-1", "current_workspace": "1",
                    "active": true, "power": true, "scale": 1.0, "transform": "90",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [{
                        "type": "workspace", "name": "1", "id": 3, "layout": "splith", "output": "DSI-1",
                        "urgent": false, "focused": false,
                        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                        "nodes": [
                            {"id": 7, "pid": APP, "shell": "xdg_shell", "type": "con", "app_id": "SteamInRust", "focused": false, "visible": true, "rect": {"x": 0, "y": 0, "width": 960, "height": 1080}, "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null},
                            {"id": 8, "pid": GAME_PID, "shell": "xdg_shell", "type": "con", "app_id": "game", "focused": true, "visible": true, "rect": {"x": 960, "y": 0, "width": 960, "height": 1080}, "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null}
                        ],
                        "floating_nodes": []
                    }],
                    "floating_nodes": []
                }
            ],
            "floating_nodes": []
        });
        // An unconfirmed output transition must still wait for a stable tree.
        let mut transient_wait_tree = json!({
            "type": "root",
            "nodes": [
                {"name": "__i3", "type": "output", "nodes": [{"name": "__i3_scratch", "type": "workspace", "nodes": [], "floating_nodes": []}], "floating_nodes": []},
                {
                    "type": "output", "name": "DSI-1", "current_workspace": "1",
                    "active": true, "power": true, "scale": 1.0, "transform": "90",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [
                        {"type": "workspace", "name": "1", "id": 3, "layout": "splith", "output": "DSI-1", "urgent": false, "focused": false, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [], "floating_nodes": []},
                        {"type": "workspace", "name": "9001", "id": 9, "layout": "splith", "output": "DSI-1", "urgent": false, "focused": false, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [
                            {"id": 7, "pid": APP, "shell": "xdg_shell", "type": "con", "app_id": "SteamInRust", "focused": false, "visible": false, "rect": {"x": 0, "y": 0, "width": 960, "height": 1080}, "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null}
                        ], "floating_nodes": []}
                    ],
                    "floating_nodes": []
                }
            ],
            "floating_nodes": []
        });
        transient_wait_tree["nodes"][1]["current_workspace"] = json!("unknown");
        let parked_ready_tree = json!({
            "type": "root",
            "nodes": [
                {"name": "__i3", "type": "output", "nodes": [{"name": "__i3_scratch", "type": "workspace", "nodes": [], "floating_nodes": []}], "floating_nodes": []},
                {
                    "type": "output", "name": "DSI-1", "current_workspace": "1",
                    "active": true, "power": true, "scale": 1.0, "transform": "90",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [
                        {"type": "workspace", "name": "1", "id": 3, "layout": "splith", "output": "DSI-1", "urgent": false, "focused": true, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [], "floating_nodes": []},
                        {"type": "workspace", "name": "9001", "id": 9, "layout": "splith", "output": "DSI-1", "urgent": false, "focused": false, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [
                            {"id": 7, "pid": APP, "shell": "xdg_shell", "type": "con", "app_id": "SteamInRust", "focused": false, "visible": false, "rect": {"x": 0, "y": 0, "width": 960, "height": 1080}, "nodes": [], "floating_nodes": [], "fullscreen_mode": 0, "window": null}
                        ], "floating_nodes": []}
                    ],
                    "floating_nodes": []
                }
            ],
            "floating_nodes": []
        });
        let shown_tree = json!({
            "type": "root",
            "nodes": [
                {"name": "__i3", "type": "output", "nodes": [{"name": "__i3_scratch", "type": "workspace", "nodes": [], "floating_nodes": []}], "floating_nodes": []},
                {
                    "type": "output", "name": "DSI-1", "current_workspace": "1",
                    "active": true, "power": true, "scale": 1.0, "transform": "90",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [
                        {"type": "workspace", "name": "1", "id": 3, "layout": "splith", "output": "DSI-1", "urgent": false, "focused": false, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [
                            {"id": 7, "pid": APP, "shell": "xdg_shell", "type": "con", "app_id": "SteamInRust", "focused": true, "visible": true, "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "nodes": [], "floating_nodes": [], "fullscreen_mode": 1, "window": null}
                        ], "floating_nodes": []}
                    ],
                    "floating_nodes": []
                }
            ],
            "floating_nodes": []
        });

        let scenario = async {
            // 1. Park launcher on workspace 9001.
            for (change, mode) in [("new", 0), ("fullscreen_mode", 1), ("fullscreen_mode", 0)] {
                compositor
                    .write_all(&ipc_packet(
                        WINDOW,
                        &json!({"change": change, "container": {"id": 8, "pid": GAME_PID, "fullscreen_mode": mode}}),
                    ))
                    .await
                    .unwrap();
            }
            ipc_exchange(&mut control, GET_TREE, "", &split_tree).await;
            ipc_exchange(&mut control, GET_TREE, "", &split_tree).await;
            ipc_exchange(
                &mut control,
                RUN_COMMAND,
                r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#,
                &json!([{"success":true}]),
            )
            .await;

            // 2. Game closes and scope empties, but initial GET_TREE has no focused node -> RestoreFlow::Wait.
            populated.store(0, std::sync::atomic::Ordering::SeqCst);
            compositor
                .write_all(&ipc_packet(
                    WINDOW,
                    &json!({"change": "close", "container": {"id": 8, "pid": GAME_PID, "fullscreen_mode": 0}}),
                ))
                .await
                .unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &transient_wait_tree).await;

            // 3. Without ANY further Sway events, bounded retry fires after RESTORE_WAIT_RETRY and restores.
            ipc_exchange(&mut control, GET_TREE, "", &parked_ready_tree).await;
            ipc_exchange(&mut control, GET_TREE, "", &parked_ready_tree).await;
            ipc_exchange(
                &mut control,
                RUN_COMMAND,
                r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#,
                &json!([{"success":true}]),
            )
            .await;
            ipc_exchange(&mut control, GET_TREE, "", &shown_tree).await;
        };

        tokio::select! {
            state = events.run_with(APP, watch, true) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(3), scenario) => done.unwrap(),
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum W1102Reply {
        Accepted,
        MoveRejected,
        FullscreenRejected,
        OccupiedOnRecheck,
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_urgent_parked_home_returns_only_after_move_and_fullscreen_ack() {
        replay_w11_02_urgent_parked_home(W1102Reply::Accepted).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_urgent_parked_home_keeps_retry_when_move_is_rejected() {
        replay_w11_02_urgent_parked_home(W1102Reply::MoveRejected).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_urgent_parked_home_keeps_retry_when_fullscreen_is_rejected() {
        replay_w11_02_urgent_parked_home(W1102Reply::FullscreenRejected).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w11_02_urgent_parked_home_does_not_take_over_newly_occupied_workspace() {
        replay_w11_02_urgent_parked_home(W1102Reply::OccupiedOnRecheck).await;
    }

    async fn replay_w11_02_urgent_parked_home(reply: W1102Reply) {
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

        const APP: u32 = 57;
        const GAME: u32 = 201;
        const PARK: &str =
            r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#;
        const MOVE_HOME: &str =
            r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#;
        const SHOW_HOME: &str = "[con_id=7 pid=57 tiling] fullscreen enable";

        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let populated = Arc::new(AtomicU8::new(1));
        let mut watch = Watch::new(APP, |pid| {
            (pid == GAME).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 44))
        });
        let lease_scope = Arc::clone(&populated);
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, lease_scope.clone()))));

        let launcher = |urgent: bool, visible: bool, focused: bool, fullscreen: u8| json!({
            "type":"con", "id":7, "pid":APP, "shell":"xdg_shell", "app_id":"SteamInRust",
            "urgent":urgent, "visible":visible, "focused":focused, "fullscreen_mode":fullscreen,
            "rect":{"x":0,"y":0,"width":960,"height":1080}, "nodes":[], "floating_nodes":[]
        });
        let workspace = |id, name, urgent, focused, nodes: Vec<Value>| json!({
            "type":"workspace", "id":id, "name":name, "layout":"splith", "output":"DSI-1",
            "urgent":urgent, "focused":focused,
            "rect":{"x":0,"y":0,"width":1920,"height":1080}, "nodes":nodes, "floating_nodes":[]
        });
        let tree = |home: Vec<Value>, home_focused, parked: Vec<Value>| {
            let mut workspaces = vec![workspace(3, "1", false, home_focused, home)];
            if !parked.is_empty() {
                workspaces.push(workspace(9, "9001", true, false, parked));
            }
            json!({
                "type":"root", "floating_nodes":[], "nodes":[{
                    "name":"__i3", "type":"output", "floating_nodes":[], "nodes":[{
                        "name":"__i3_scratch", "type":"workspace", "nodes":[], "floating_nodes":[]
                    }]
                }, {
                    "type":"output", "name":"DSI-1", "current_workspace":"1",
                    "active":true, "power":true, "scale":1.0, "transform":"90",
                    "rect":{"x":0,"y":0,"width":1920,"height":1080},
                    "nodes":workspaces, "floating_nodes":[]
                }]
            })
        };
        let split_tree = tree(vec![launcher(false, true, false, 0), json!({
            "type":"con", "id":8, "pid":GAME, "shell":"xdg_shell", "app_id":"game",
            "urgent":false, "visible":true, "focused":true, "fullscreen_mode":0,
            "rect":{"x":960,"y":0,"width":960,"height":1080}, "nodes":[], "floating_nodes":[]
        })], false, vec![]);
        let parked = |focused| tree(vec![], focused, vec![launcher(true, false, false, 0)]);
        let occupied = tree(vec![json!({
            "type":"con", "id":81, "pid":301, "shell":"xdg_shell", "app_id":"other",
            "urgent":false, "visible":true, "focused":true, "fullscreen_mode":0,
            "rect":{"x":0,"y":0,"width":1920,"height":1080}, "nodes":[], "floating_nodes":[]
        })], false, vec![launcher(true, false, false, 0)]);
        let ok = json!([{"success":true}]);
        let rejected = json!([{"success":false,"error":"inert compositor refusal"}]);

        let scenario = async {
            // Obtain the real observer's lease through the existing split launch path.
            for (change, mode) in [("new", 0), ("fullscreen_mode", 1), ("fullscreen_mode", 0)] {
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":change, "container":{"id":8,"pid":GAME,"fullscreen_mode":mode}
                }))).await.unwrap();
            }
            ipc_exchange(&mut control, GET_TREE, "", &split_tree).await;
            ipc_exchange(&mut control, GET_TREE, "", &split_tree).await;
            ipc_exchange(&mut control, RUN_COMMAND, PARK, &ok).await;

            populated.store(0, Ordering::SeqCst);
            compositor.write_all(&ipc_packet(WINDOW, &json!({
                "change":"close", "container":{"id":8,"pid":GAME,"fullscreen_mode":0}
            }))).await.unwrap();

            // An output transition still blocks Move. No further events are fed:
            // the live retry must see an active home before moving urgent Home.
            let mut transitioning = parked(false);
            transitioning["nodes"][1]["current_workspace"] = json!("unknown");
            ipc_exchange(&mut control, GET_TREE, "", &transitioning).await;
            ipc_exchange(&mut control, GET_TREE, "", &parked(true)).await;
            if reply == W1102Reply::OccupiedOnRecheck {
                ipc_exchange(&mut control, GET_TREE, "", &occupied).await;
                // A new foreground blocker invalidates the just-planned move.
                ipc_exchange(&mut control, GET_TREE, "", &occupied).await;
                ipc_exchange(&mut control, GET_TREE, "", &occupied).await;
                return;
            }
            ipc_exchange(&mut control, GET_TREE, "", &parked(true)).await;
            let move_ack = if reply == W1102Reply::MoveRejected { &rejected } else { &ok };
            ipc_exchange(&mut control, RUN_COMMAND, MOVE_HOME, move_ack).await;

            if reply != W1102Reply::MoveRejected {
                // Move ACK is not fullscreen. The compositor only models that
                // effect below, after it has received and accepted SHOW_HOME.
                let moved_tiled = tree(vec![launcher(true, true, true, 0)], false, vec![]);
                ipc_exchange(&mut control, GET_TREE, "", &moved_tiled).await;
                ipc_exchange(&mut control, GET_TREE, "", &moved_tiled).await;
                let show_ack = if reply == W1102Reply::FullscreenRejected { &rejected } else { &ok };
                ipc_exchange(&mut control, RUN_COMMAND, SHOW_HOME, show_ack).await;
                if reply == W1102Reply::Accepted {
                    let shown = tree(vec![launcher(true, true, true, 1)], false, vec![]);
                    ipc_exchange(&mut control, GET_TREE, "", &shown).await;
                    assert!(tokio::time::timeout(
                        RESTORE_WAIT_RETRY + DEBOUNCE, control.read_u8()
                    ).await.is_err(), "confirmed Home should end recovery, not retry or issue another command");
                    return;
                }
            }

            // A failed ACK returns Wait. Reading a byte (cancel-safe in
            // Tokio) detects any immediate follow-up rather than accidentally
            // answering it with a tree that would hide ignored rejection.
            assert!(tokio::time::timeout(
                RESTORE_WAIT_RETRY / 2, control.read_u8()
            ).await.is_err(), "rejected command must not progress before the retry");
            let still_unrestored = if reply == W1102Reply::MoveRejected {
                parked(false)
            } else {
                tree(vec![launcher(true, true, false, 0)], false, vec![])
            };
            // The lease is still live: a retry reads actual fixture state.
            // No successful fullscreen tree is supplied for either refusal.
            ipc_exchange(&mut control, GET_TREE, "", &still_unrestored).await;
        };

        tokio::select! {
            state = events.run_with(APP, watch, true) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(3), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn g06_03_parked_launcher_to_running_game_needs_one_fullscreen_ack() {
        replay_g06_03_parked_game(G0603Replay::Accept).await;
    }

    #[derive(Clone, Copy)]
    enum G0603Replay {
        Accept,
        ChangedFocus,
        ChangedWorkspace,
        ChangedScope,
        ReusedPid,
        UnpinnedScope,
        XwaylandInstead,
        FullscreenRefused,
        CloseDuringRefocus,
    }

    #[tokio::test(flavor = "current_thread")]
    async fn g06_03_parked_game_rejects_unsafe_second_live_tree() {
        for change in [
            G0603Replay::ChangedFocus,
            G0603Replay::ChangedWorkspace,
            G0603Replay::XwaylandInstead,
        ] {
            replay_g06_03_parked_game(change).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn g06_03_parked_game_rejects_changed_pid_start_time_scope_and_lease() {
        for change in [
            G0603Replay::ChangedScope,
            G0603Replay::ReusedPid,
            G0603Replay::UnpinnedScope,
        ] {
            replay_g06_03_parked_game(change).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn g06_03_parked_game_rejected_ack_retries_only_after_new_home_visit() {
        replay_g06_03_parked_game(G0603Replay::FullscreenRefused).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn g06_03_parked_game_close_aborts_refocus_and_restores_home() {
        replay_g06_03_parked_game(G0603Replay::CloseDuringRefocus).await;
    }

    async fn replay_g06_03_parked_game(replay: G0603Replay) {
        use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

        const APP: u32 = 57;
        const GAME: u32 = 201;
        const PARK: &str = r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#;
        const RETURN_GAME: &str = "[con_id=8 pid=201 tiling] fullscreen enable";
        let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
        let (mut control, commands) = tokio::io::duplex(64 * 1024);
        let mut events = Events::mock_connection(stream, commands);
        let process_generation = AtomicU8::new(0);
        let mut watch = Watch::new(APP, |pid| {
            (pid == GAME).then(|| match process_generation.load(Ordering::SeqCst) {
                1 => Process::test_game("app.slice/app-aurora-game43-57.scope", 44),
                2 => Process::test_game("app.slice/app-aurora-game42-57.scope", 45),
                _ => Process::test_game("app.slice/app-aurora-game42-57.scope", 44),
            })
        });
        let live_scope = Arc::new(AtomicU8::new(1));
        let lease_scope = Arc::clone(&live_scope);
        watch.pin_override = Some(Box::new(move |pair| Some(Lease::mock(pair, lease_scope.clone()))));

        let aurora = |visible, focused| json!({
            "type":"con", "id":7, "pid":APP, "shell":"xdg_shell", "app_id":"SteamInRust",
            "focused":focused, "visible":visible, "urgent":false, "window":null, "fullscreen_mode":0,
            "rect":{"x":0,"y":0,"width":960,"height":1080}, "nodes":[], "floating_nodes":[]
        });
        let game = |visible, focused, mode| json!({
            "type":"con", "id":8, "pid":GAME, "shell":"xdg_shell", "app_id":"fixture-game",
            "focused":focused, "visible":visible, "urgent":false, "window":null, "fullscreen_mode":mode,
            "rect":{"x":960,"y":0,"width":960,"height":1080},
            "geometry":{"x":0,"y":0,"width":1920,"height":1080}, "nodes":[], "floating_nodes":[]
        });
        let workspace = |id, name, nodes: Vec<Value>| json!({
            "type":"workspace", "id":id, "name":name, "layout":"splith", "output":"DSI-1",
            "urgent":false, "focused":false,
            "rect":{"x":0,"y":0,"width":1920,"height":1080}, "nodes":nodes, "floating_nodes":[]
        });
        let tree = |workspaces| json!({
            "type":"root", "floating_nodes":[], "nodes":[{
                "name":"__i3", "type":"output", "floating_nodes":[], "nodes":[{
                    "name":"__i3_scratch", "type":"workspace", "nodes":[], "floating_nodes":[]
                }]
            }, {
                "type":"output", "name":"DSI-1", "current_workspace":"1", "active":true,
                "power":true, "scale":1.0, "transform":"90",
                "rect":{"x":0,"y":0,"width":1920,"height":1080},
                "nodes":workspaces, "floating_nodes":[]
            }]
        });
        let split = tree(vec![workspace(3, "1", vec![aurora(true, false), game(true, true, 0)])]);
        let returned_game_still_tiled = tree(vec![
            workspace(3, "1", vec![game(true, true, 0)]),
            workspace(9, "9001", vec![aurora(false, false)]),
        ]);
        let ok = json!([{"success":true}]);

        let scenario = async {
            // Acquire the actual split-parking lease. This is setup only;
            // it is not a game-exit/launcher-restore test.
            for (change, mode) in [("new", 0), ("fullscreen_mode", 1), ("fullscreen_mode", 0)] {
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":change, "container":game(true, true, mode)
                }))).await.unwrap();
            }
            ipc_exchange(&mut control, GET_TREE, "", &split).await;
            ipc_exchange(&mut control, GET_TREE, "", &split).await;
            ipc_exchange(&mut control, RUN_COMMAND, PARK, &ok).await;

            // A running game stays alive in workspace 1 while Home gets
            // focus in 9001, then Sway focuses that very game again.
            compositor.write_all(&ipc_packet(WINDOW, &json!({
                "change":"focus", "container":aurora(true, true)
            }))).await.unwrap();
            compositor.write_all(&ipc_packet(WORKSPACE, &json!({"change":"focus"}))).await.unwrap();
            for _ in 0..2 {
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":"focus", "container":game(true, true, 0)
                }))).await.unwrap();
            }

            if matches!(replay, G0603Replay::CloseDuringRefocus) {
                const MOVE_HOME: &str =
                    r#"[con_id=7 pid=57 app_id="^SteamInRust$" workspace="^9001$" tiling] move container to workspace 1"#;
                const SHOW_HOME: &str = "[con_id=7 pid=57 tiling] fullscreen enable";

                // The real game refocus already accepted its first tree.
                // Close it while the second GET_TREE reply is outstanding.
                ipc_exchange(&mut control, GET_TREE, "", &returned_game_still_tiled).await;
                assert_eq!(recv_header(&mut control).await.unwrap(), (0, GET_TREE));
                live_scope.store(0, Ordering::SeqCst);
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":"close", "container":game(false, false, 0)
                }))).await.unwrap();
                let mut empty_home = workspace(3, "1", vec![]);
                empty_home["focused"] = json!(true);
                let before_move = tree(vec![empty_home, workspace(9, "9001", vec![aurora(false, false)])]);
                control.write_all(&ipc_packet(GET_TREE, &before_move)).await.unwrap();

                // A game fullscreen would be a RUN_COMMAND instead of the
                // first expected Restore GET_TREE and fail this exchange.
                for _ in 0..2 {
                    ipc_exchange(&mut control, GET_TREE, "", &before_move).await;
                }
                ipc_exchange(&mut control, RUN_COMMAND, MOVE_HOME, &ok).await;
                let moved = tree(vec![workspace(3, "1", vec![aurora(true, true)])]);
                for _ in 0..2 {
                    ipc_exchange(&mut control, GET_TREE, "", &moved).await;
                }
                ipc_exchange(&mut control, RUN_COMMAND, SHOW_HOME, &ok).await;
                let mut shown = moved;
                shown["nodes"][1]["nodes"][0]["nodes"][0]["fullscreen_mode"] = json!(1);
                ipc_exchange(&mut control, GET_TREE, "", &shown).await;
                assert!(tokio::time::timeout(DEBOUNCE * 3, control.read_u8()).await.is_err(),
                    "closed game must never interrupt or repeat Home restore");
                return;
            }

            tokio::time::timeout(Duration::from_millis(700), async {
                // Focus and a valid identity alone do not grant fullscreen;
                // require two unchanged trees from the real IPC entry.
                ipc_exchange(&mut control, GET_TREE, "", &returned_game_still_tiled).await;
                // Mutate only after production asked for the second tree, so
                // this proves the live recheck rather than the first fence.
                assert_eq!(recv_header(&mut control).await.unwrap(), (0, GET_TREE));
                let mut second = returned_game_still_tiled.clone();
                match replay {
                    G0603Replay::ChangedFocus => {
                        second["nodes"][1]["nodes"][0]["nodes"][0]["focused"] = json!(false);
                        second["nodes"][1]["nodes"][1]["nodes"][0]["focused"] = json!(true);
                    }
                    G0603Replay::ChangedWorkspace => second["nodes"][1]["nodes"][0]["id"] = json!(11),
                    G0603Replay::ChangedScope => process_generation.store(1, Ordering::SeqCst),
                    G0603Replay::ReusedPid => process_generation.store(2, Ordering::SeqCst),
                    G0603Replay::UnpinnedScope => live_scope.store(2, Ordering::SeqCst),
                    G0603Replay::XwaylandInstead => {
                        let v = &mut second["nodes"][1]["nodes"][0]["nodes"][0];
                        v["shell"] = json!("xwayland");
                        v["window"] = json!(205);
                        v["window_properties"] = json!({"transient_for":null,"window_type":"normal"});
                    }
                    _ => {}
                }
                control.write_all(&ipc_packet(GET_TREE, &second)).await.unwrap();
                match replay {
                    G0603Replay::Accept => ipc_exchange(&mut control, RUN_COMMAND, RETURN_GAME, &ok).await,
                    G0603Replay::FullscreenRefused => {
                        ipc_exchange(&mut control, RUN_COMMAND, RETURN_GAME, &json!([{"success":false}])).await;
                    }
                    _ => {}
                }
            }).await.expect("parked Home -> running tiled game never reached fullscreen IPC/ACK");

            if !matches!(replay, G0603Replay::Accept | G0603Replay::FullscreenRefused) {
                assert!(tokio::time::timeout(DEBOUNCE * 3, control.read_u8()).await.is_err(),
                    "unsafe second observation must not cause any command");
                return;
            }

            if matches!(replay, G0603Replay::FullscreenRefused) {
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":"focus", "container":game(true, true, 0)
                }))).await.unwrap();
                assert!(tokio::time::timeout(DEBOUNCE * 3, control.read_u8()).await.is_err(),
                    "failed ACK may not be followed by a timer retry or a duplicate focus retry");
                // A genuine new trip through the same Home can still succeed.
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":"focus", "container":aurora(true, true)
                }))).await.unwrap();
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":"focus", "container":game(true, true, 0)
                }))).await.unwrap();
                ipc_exchange(&mut control, GET_TREE, "", &returned_game_still_tiled).await;
                ipc_exchange(&mut control, GET_TREE, "", &returned_game_still_tiled).await;
                ipc_exchange(&mut control, RUN_COMMAND, RETURN_GAME, &ok).await;
            }

            // Model fullscreen only after a real success reply. Further
            // focus and fullscreen events must not emit another command.
            for change in ["fullscreen_mode", "focus"] {
                compositor.write_all(&ipc_packet(WINDOW, &json!({
                    "change":change, "container":game(true, true, 1)
                }))).await.unwrap();
            }
            assert!(tokio::time::timeout(DEBOUNCE * 3, control.read_u8()).await.is_err(),
                "one explicit return must not move Home, focus someone else or issue duplicate commands");
        };

        tokio::select! {
            state = events.run_with(APP, watch, true) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(4), scenario) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w9a_witness_frontend_reveal_promote_return_and_restore_ipc() {
        let home = json!({"id":5,"pid":1384591,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let small = json!({"id":9,"pid":1479192,"type":"floating_con","shell":"xdg_shell","name":"The Witness",
            "app_id":"steam_app_210970","floating":"user_on","marks":["proton-game"],"fullscreen_mode":0,
            "focused":false,"visible":false,"rect":{"x":788,"y":354,"width":344,"height":372}});
        let mut main = small.clone();
        main["id"] = json!(10);
        main["rect"] = json!({"x":0,"y":0,"width":1920,"height":1080});
        let mut tiny = small.clone();
        tiny["id"] = json!(11);
        tiny["rect"] = json!({"width":1,"height":1});
        let mut lowered = home.clone();
        lowered["fullscreen_mode"] = json!(0);
        let ws = |h: &Value, windows: &[Value]| json!({"type":"workspace","output":"DSI-1",
            "nodes":[h],"floating_nodes":windows});
        let event = |change: &str, node: &Value| ipc_packet(WINDOW, &json!({"change":change,"container":node}));
        let ok = json!([{"success":true}]);
        let (mut compositor, stream) = tokio::io::duplex(16_384);
        let (mut control, commands) = tokio::io::duplex(16_384);
        let mut events = Events::mock_connection(stream, commands);
        let watch = Watch::new(1384591, |pid| (pid == 1479192)
            .then(|| Process::test_game("app.slice/app-aurora-game210970-1384591.scope", 17)));
        let replay = async {
            compositor.write_all(&event("new", &tiny)).await.unwrap();
            compositor.write_all(&event("new", &small)).await.unwrap();
            let covered = ws(&home, &[small.clone(),tiny.clone()]);
            for _ in 0..2 { ipc_exchange(&mut control, GET_TREE, "", &covered).await; }
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=9 pid=1479192] border none, focus", &ok).await;
            let mut visible = small.clone();
            visible["focused"] = json!(true);
            visible["visible"] = json!(true);
            let mut idle_home = lowered.clone();
            idle_home["focused"] = json!(false);
            let playing = ws(&idle_home, &[visible, tiny.clone(), main.clone()]);
            compositor.write_all(&event("new", &main)).await.unwrap();
            for _ in 0..2 { ipc_exchange(&mut control, GET_TREE, "", &playing).await; }
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=10 pid=1479192] border none, fullscreen enable", &ok).await;
            compositor.write_all(&event("close", &main)).await.unwrap();
            // First tree guards generic Home restore; the remaining actual
            // launcher makes it ineligible. The scheduled action rechecks twice.
            let uncovered = ws(&lowered, &[small.clone(), tiny.clone()]);
            for _ in 0..3 { ipc_exchange(&mut control, GET_TREE, "", &uncovered).await; }
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=9 pid=1479192] border none, focus", &ok).await;
            compositor.write_all(&event("close", &small)).await.unwrap();
            let mut workspace_focused = ws(&idle_home, &[tiny.clone()]);
            workspace_focused["focused"] = json!(true);
            ipc_exchange(&mut control, GET_TREE, "", &workspace_focused).await;
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=5 pid=1384591 tiling] focus, fullscreen enable", &ok).await;
        };
        tokio::select! {
            state = events.run_with(1384591, watch, false) => panic!("observer ended early: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(4), replay) => done.unwrap(),
        }
    }



    fn w126_menu_tree(full: u64, exclusive: bool) -> Value {
        let home = json!({"id":1218,"pid":57,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":0,"focused":false,"visible":false,"rect":{"x":0,"y":81,"width":1920,"height":999}});
        let game = json!({"id":1225,"pid":201,"type":"con","shell":"xdg_shell","app_id":"native game",
            "fullscreen_mode":full,"focused":!exclusive,"visible":true,
            "rect":{"x":0,"y":if full==1 {0} else {81},"width":1920,"height":if full==1 {1080} else {999}}});
        json!({"id":1,"type":"root","focus":[2],"nodes":[{"id":2,"type":"output","name":"DSI-1",
            "active":true,"current_workspace":"1","focus":[4],"rect":{"x":0,"y":0,"width":1920,"height":1080},
            "nodes":[{"id":4,"type":"workspace",
            "name":"1","output":"DSI-1","layout":"stacked","rect":{"x":0,"y":0,"width":1920,"height":1080},
            "focus":[1219],"nodes":[{"id":1219,"type":"con","layout":"stacked","focus":[1225,1218],
            "nodes":[home,game],"floating_nodes":[]}],"floating_nodes":[]}]}]})
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w126_actual_menu_drop_restores_only_after_direct_focus_and_two_matching_trees() {
        use super::super::focus::{managed_menu_scene, MenuPhase};
        let identify = |pid| (pid == 201).then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17));
        let before = w126_menu_tree(1, false);
        let covered = w126_menu_tree(0, true);
        let returned = w126_menu_tree(0, false);
        let original = managed_menu_scene(&before, 57, None, MenuPhase::Before, identify).unwrap();
        assert!(managed_menu_scene(&covered,57,Some(&original),MenuPhase::Exclusive,identify).is_some());
        assert!(managed_menu_scene(&covered,57,Some(&original),MenuPhase::Returned,identify).is_none());
        assert!(managed_menu_scene(&returned,57,None,MenuPhase::Before,identify).is_none(),
            "manual/initial windowed game cannot obtain this lease");
        let (mut control, mut commands) = tokio::io::duplex(16_384);
        let action = async { assert!(restore_managed_menu(&mut commands,&original,57,identify).await.unwrap()); };
        let replay = async {
            ipc_exchange(&mut control,101,"",&json!([{"name":"seat0"}])).await;
            for _ in 0..2 { ipc_exchange(&mut control,GET_TREE,"",&returned).await; }
            ipc_exchange(&mut control,RUN_COMMAND,"[con_id=1225 pid=201 tiling] fullscreen enable",&json!([{"success":true}])).await;
            ipc_exchange(&mut control,GET_TREE,"",&before).await;
        };
        tokio::time::timeout(Duration::from_secs(3),async{tokio::join!(action,replay);}).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(30),control.read_u8()).await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w126_menu_restore_rejects_foreign_layer_pid_reuse_extra_window_and_focus_fork() {
        use std::cell::Cell;
        use super::super::focus::{managed_menu_scene, MenuPhase};
        let before=w126_menu_tree(1,false);
        let returned=w126_menu_tree(0,false);
        for case in ["foreign_layer","pid_reuse","extra_window","focus_fork","wrong_scope","multiple_seats"] {
            let stamp=Cell::new(17);
            let scope=Cell::new("app.slice/app-aurora-game42-57.scope");
            let identify=|pid| (pid==201).then(||Process::test_game(scope.get(),stamp.get()));
            let original=managed_menu_scene(&before,57,None,MenuPhase::Before,identify).unwrap();
            let mut changed=returned.clone();
            let ws=&mut changed["nodes"][0]["nodes"][0];
            let group=&mut ws["nodes"][0];
            match case {
                "foreign_layer"=>group["nodes"][1]["focused"]=json!(false),
                "extra_window"=>{
                    let mut foreign=group["nodes"][1].clone();
                    foreign["id"]=json!(33); foreign["pid"]=json!(301); foreign["focused"]=json!(false);
                    group["nodes"].as_array_mut().unwrap().push(foreign);
                }
                "focus_fork"=>group["focus"]=json!([1218,1225]),
                _=>{}
            }
            let (mut control,mut commands)=tokio::io::duplex(16_384);
            let action=async { assert!(!restore_managed_menu(&mut commands,&original,57,identify).await.unwrap(),"{case}"); };
            let replay=async {
                if case=="multiple_seats" {
                    ipc_exchange(&mut control,101,"",&json!([{"name":"seat0"},{"name":"other"}])).await;
                    return;
                }
                ipc_exchange(&mut control,101,"",&json!([{"name":"seat0"}])).await;
                ipc_exchange(&mut control,GET_TREE,"",&returned).await;
                // Make the adverse change only after the second tree request.
                let mut hdr=[0u8;14];
                control.read_exact(&mut hdr).await.unwrap();
                assert_eq!(u32::from_ne_bytes(hdr[10..14].try_into().unwrap()),GET_TREE);
                if case=="pid_reuse" {stamp.set(18);}
                if case=="wrong_scope" {scope.set("app.slice/app-aurora-game43-57.scope");}
                control.write_all(&ipc_packet(GET_TREE,&changed)).await.unwrap();
            };
            tokio::time::timeout(Duration::from_secs(3),async{tokio::join!(action,replay);}).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(30),control.read_u8()).await.is_err(),"{case}: zero commands");
        }
    }

    #[test]
    fn w126_original_home_matches_only_bound_game_and_rejects_title_gaps() {
        use super::super::focus::original_home_scene;
        let mut tree=w126_menu_tree(0,false);
        let group=&mut tree["nodes"][0]["nodes"][0]["nodes"][0];
        group["focus"]=json!([1218,1225]);
        group["nodes"][0]["fullscreen_mode"]=json!(1);
        group["nodes"][0]["focused"]=json!(true);
        group["nodes"][0]["visible"]=json!(true);
        group["nodes"][0]["rect"]=json!({"x":0,"y":0,"width":1920,"height":1080});
        group["nodes"][1]["focused"]=json!(false);
        group["nodes"][1]["visible"]=json!(false);
        let game=group["nodes"][1].clone();
        let home=View{id:1218,pid:57};
        let gv=View{id:1225,pid:201};
        let mut watch=Watch::new(57,|pid|(pid==201).then(||Process::test_game("app.slice/app-aurora-game42-57.scope",17)));
        watch.enable_original_home();
        watch.event(&json!({"change":"new","container":game}),Instant::now());
        let original=watch.original_home_witness(&tree,gv,home).unwrap();
        watch.remember_original_home(Some(original));
        let witness=watch.original_home_on_close(&json!({"change":"close","container":game})).unwrap();
        let group=&mut tree["nodes"][0]["nodes"][0]["nodes"][0];
        group["nodes"].as_array_mut().unwrap().pop();
        group["nodes"][0]["fullscreen_mode"]=json!(0);
        group["nodes"][0]["rect"]=json!({"x":0,"y":54,"width":1920,"height":1026});
        assert_eq!(original_home_scene(&tree,&witness),None, "a title gap never authorizes a corrective command");
        assert!(watch.original_home_on_close(&json!({"change":"close","container":game})).is_none());
        let mut direct = w130_home(true,0);
        direct["nodes"][1]["focus"]=json!([4]);
        let ws = &mut direct["nodes"][1]["nodes"][0];
        ws["id"]=json!(4);
        ws["focus"]=json!([1218]);
        ws["nodes"][0]["id"]=json!(1218);
        assert_eq!(original_home_scene(&direct,&witness),Some(true));
        direct["nodes"][1]["nodes"][0]["focus"]=json!([99]);
        direct["nodes"][1]["nodes"][0]["nodes"][0]["id"]=json!(99);
        assert_eq!(original_home_scene(&direct,&witness),None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w53_original_home_close_during_menu_or_timeout_arms_launcher_restore_on_menu_close() {
        const APP: u32 = 57;
        const GAME: u32 = 201;
        let ok = json!([{"success": true}]);
        let seat_exclusive = json!([{"name": "seat0", "focus": 999}]);
        let seat_ws = json!([{"name": "seat0", "focus": 3}]);
        let seat_home = json!([{"name": "seat0", "focus": 7}]);
        let game = json!({
            "type": "con",
            "id": 8,
            "pid": GAME,
            "shell": "xdg_shell",
            "app_id": "steam_app_42",
            "fullscreen_mode": 0,
            "focused": false,
            "visible": false,
            "floating": "auto_off",
            "sticky": false,
            "border": "none",
            "deco_rect": {"height": 0},
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [],
            "floating_nodes": []
        });
        let mut promote_tree = w130_home(true, 1);
        let home_fs = promote_tree["nodes"][1]["nodes"][0]["nodes"][0].clone();
        promote_tree["nodes"][1]["nodes"][0]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(game.clone());
        promote_tree["nodes"][1]["nodes"][0]["focus"] = json!([7, 8]);
        let unfocused_home = w130_home(false, 0);
        let focused_home = w130_home(true, 0);
        let mut title_gap_home = w130_home(false, 0);
        title_gap_home["nodes"][1]["nodes"][0]["nodes"][0]["rect"] =
            json!({"x": 0, "y": 54, "width": 1920, "height": 1026});
        let home_urgent = json!({
            "change": "urgent",
            "container": {
                "id": 7, "pid": APP, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "urgent": true, "visible": true,
                "focused": false, "fullscreen_mode": 0
            }
        });
        let home_focus = json!({
            "change": "focus",
            "container": {
                "id": 7, "pid": APP, "type": "con", "shell": "xdg_shell",
                "app_id": "SteamInRust", "visible": true,
                "focused": false, "fullscreen_mode": 0
            }
        });

        for case in [
            "menu_urgent",
            "menu_focus",
            "timeout_urgent",
            "timeout_focus",
            "title_gap",
        ] {
            let (mut compositor, stream) = tokio::io::duplex(64 * 1024);
            let (mut control1, commands1) = tokio::io::duplex(64 * 1024);
            let (mut control2, commands2) = tokio::io::duplex(64 * 1024);
            let mut replacement = Some(commands2);
            let mut events = Events::mock_connection(stream, commands1)
                .with_command_reconnector(move || replacement.take());
            let mut watch = Watch::new(APP, |pid| {
                (pid == GAME)
                    .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17))
            });
            watch.enable_original_home();

            let scenario = async {
                // Promote native game from fullscreen Home so original_home witness is remembered.
                compositor
                    .write_all(&ipc_packet(
                        WINDOW,
                        &json!({"change": "focus", "container": home_fs}),
                    ))
                    .await
                    .unwrap();
                compositor
                    .write_all(&ipc_packet(
                        WINDOW,
                        &json!({"change": "new", "container": game}),
                    ))
                    .await
                    .unwrap();
                for _ in 0..2 {
                    ipc_exchange(&mut control1, GET_TREE, "", &promote_tree).await;
                }
                ipc_exchange(
                    &mut control1,
                    RUN_COMMAND,
                    "[con_id=8 pid=201] border none, fullscreen enable",
                    &ok,
                )
                .await;

                // Game closes abnormally, consuming the one-shot original_home witness.
                compositor
                    .write_all(&ipc_packet(
                        WINDOW,
                        &json!({"change": "close", "container": game}),
                    ))
                    .await
                    .unwrap();
                match case {
                    "menu_urgent" | "menu_focus" => {
                        ipc_exchange(&mut control1, GET_TREE, "", &unfocused_home).await;
                        ipc_exchange(&mut control1, 101, "", &seat_exclusive).await;
                    }
                    "timeout_urgent" | "timeout_focus" => {
                        let mut stalled_hdr = [0u8; 14];
                        tokio::time::timeout(
                            Duration::from_secs(2),
                            control1.read_exact(&mut stalled_hdr),
                        )
                        .await
                        .unwrap()
                        .unwrap();
                        assert_eq!(&stalled_hdr[..6], MAGIC);
                        assert_eq!(
                            u32::from_ne_bytes(stalled_hdr[6..10].try_into().unwrap()),
                            0
                        );
                        assert_eq!(
                            u32::from_ne_bytes(stalled_hdr[10..14].try_into().unwrap()),
                            GET_TREE
                        );
                        tokio::time::sleep(IPC_READ_TIMEOUT + Duration::from_millis(60)).await;
                    }
                    "title_gap" => {
                        ipc_exchange(&mut control1, GET_TREE, "", &title_gap_home).await;
                    }
                    _ => unreachable!(),
                }

                let active_control = if matches!(case, "timeout_urgent" | "timeout_focus") {
                    &mut control2
                } else {
                    &mut control1
                };

                if case == "title_gap" {
                    // Neither urgent_native_home nor fullscreen_mode==0 focus may issue
                    // seat queries or focus commands when workspace 1 has a title gap.
                    for wake in [&home_urgent, &home_focus] {
                        compositor
                            .write_all(&ipc_packet(WINDOW, wake))
                            .await
                            .unwrap();
                        ipc_exchange(active_control, GET_TREE, "", &title_gap_home).await;
                    }
                    assert!(
                        tokio::time::timeout(Duration::from_millis(40), active_control.read_u8())
                            .await
                            .is_err(),
                        "title-gap Home must never receive a focus command"
                    );
                    return;
                }

                // Menu closes: urgent_native_home or fullscreen_mode==0 focus wakes
                // restore_launcher_if_needed -> focus_titleless_home on stacked ws 1.
                let wake = if matches!(case, "menu_urgent" | "timeout_urgent") {
                    &home_urgent
                } else {
                    &home_focus
                };
                compositor
                    .write_all(&ipc_packet(WINDOW, wake))
                    .await
                    .unwrap();
                ipc_exchange(active_control, GET_TREE, "", &unfocused_home).await;
                ipc_exchange(active_control, 101, "", &seat_ws).await;
                ipc_exchange(active_control, GET_TREE, "", &unfocused_home).await;
                ipc_exchange(active_control, 101, "", &seat_ws).await;
                ipc_exchange(
                    active_control,
                    RUN_COMMAND,
                    r#"[con_id=7 pid=57 workspace="^1$" tiling] focus"#,
                    &ok,
                )
                .await;
                ipc_exchange(active_control, GET_TREE, "", &focused_home).await;
                ipc_exchange(active_control, 101, "", &seat_home).await;

                // launcher_restore_pending must now be disarmed; a trailing urgent emits no IPC.
                compositor
                    .write_all(&ipc_packet(WINDOW, &home_urgent))
                    .await
                    .unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_millis(40), active_control.read_u8())
                        .await
                        .is_err(),
                    "{case}: expected no extra IPC after Home focus recovery"
                );
            };

            tokio::select! {
                state = events.run_with(APP, watch, false) => {
                    panic!("observer ended early ({case}): {state:?}");
                }
                done = tokio::time::timeout(Duration::from_secs(3), scenario) => done.unwrap(),
            }
        }
    }

    #[test]
    fn m44r_only_explicit_menu_input_retires_native_start() {
        for action in ["aurora-guide","aurora-qam"] {
            assert!(explicit_menu_visit(MENU_BINDING, &json!({"change":"run","binding":{"command":format!("nop {action}")}})));
            assert!(explicit_menu_visit(MENU_TICK, &json!({"first":false,"payload":action})));
            assert!(!explicit_menu_visit(MENU_TICK, &json!({"first":true,"payload":action})));
            assert!(!explicit_menu_visit(MENU_TICK, &json!({"payload":action})));
            assert!(!explicit_menu_visit(WINDOW, &json!({"first":false,"payload":action})));
            assert!(!explicit_menu_visit(MENU_BINDING, &json!({"change":"release","binding":{"command":format!("nop {action}")}})));
        }
        for action in ["aurora-back","aurora-repaint","aurora-qam-extra"," aurora-qam","aurora-guide; other"] {
            assert!(!explicit_menu_visit(MENU_TICK, &json!({"first":false,"payload":action})));
            assert!(!explicit_menu_visit(MENU_BINDING, &json!({"change":"run","binding":{"command":format!("nop {action}")}})));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m44r_menu_visit_wins_pending_retry_and_next_native_game_still_presents_once() {
        use std::cell::Cell;
        let live = Cell::new(false);
        let mut watch = Watch::new(57, |pid| (matches!(pid,201|202) && live.get())
            .then(|| Process::test_game(if pid == 201 {"app.slice/app-aurora-game42-57.scope"}
                else {"app.slice/app-aurora-game99-57.scope"}, u64::from(pid))));
        watch.enable_late_native(|pid, launcher| (launcher == 57).then_some(u64::from(pid)));
        let home = json!({"id":5,"pid":57,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let node = |id:u64,pid:u32,label:Option<&str>| json!({"id":id,"pid":pid,"type":"con",
            "shell":"xdg_shell","app_id":label,"fullscreen_mode":0,"focused":false,"visible":false,
            "rect":{"width":1280,"height":720}});
        let tree = |target:&Value| json!({"id":4,"type":"workspace","name":"1","output":"DSI-1",
            "layout":"stacked","nodes":[home,target]});
        let (mut compositor, stream) = tokio::io::duplex(16_384);
        let (mut control, commands) = tokio::io::duplex(16_384);
        let mut events = Events::mock_connection(stream, commands);
        let replay = async {
            compositor.write_all(&ipc_packet(WINDOW,&json!({"change":"focus","container":home}))).await.unwrap();
            let early = node(9,201,None);
            compositor.write_all(&ipc_packet(WINDOW,&json!({"change":"new","container":early}))).await.unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &tree(&early)).await;
            compositor.write_all(&ipc_packet(MENU_BINDING,&json!({"change":"run","binding":{"command":"nop aurora-guide"}}))).await.unwrap();
            compositor.write_all(&ipc_packet(MENU_TICK,&json!({"first":false,"payload":"aurora-qam"}))).await.unwrap();
            compositor.write_all(&ipc_packet(MENU_TICK,&json!({"first":false,"payload":"aurora-back"}))).await.unwrap();
            live.set(true);
            assert!(tokio::time::timeout(Duration::from_millis(300),control.read_u8()).await.is_err(),
                "no new GET_TREE or command for the stale native retry after menu/Back");
            live.set(false);
            let fresh = node(10,202,None);
            compositor.write_all(&ipc_packet(WINDOW,&json!({"change":"new","container":fresh}))).await.unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &tree(&fresh)).await;
            compositor.write_all(&ipc_packet(MENU_TICK,&json!({"first":true,"payload":"aurora-qam"}))).await.unwrap();
            compositor.write_all(&ipc_packet(MENU_TICK,&json!({"first":false,"payload":"aurora-back"}))).await.unwrap();
            live.set(true);
            let matured = tree(&node(10,202,Some("steam_app_99")));
            ipc_exchange(&mut control,GET_TREE,"",&matured).await;
            ipc_exchange(&mut control,GET_TREE,"",&matured).await;
            ipc_exchange(&mut control,RUN_COMMAND,"[con_id=10 pid=202] border none, fullscreen enable",
                &json!([{"success":true}])).await;
            assert!(tokio::time::timeout(Duration::from_millis(250),control.read_u8()).await.is_err());
        };
        tokio::select! {
            done = events.run_with(57,watch,false) => panic!("observer ended: {done:?}"),
            result = tokio::time::timeout(Duration::from_secs(4),replay) => result.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m44r_in_flight_second_tree_honors_intervening_guide() {
        for classified in [false, true] {
            replay_m44r_inflight(classified, false,
                Some((MENU_BINDING, json!({"change":"run","binding":{"command":"nop aurora-guide"}})))).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m44r_back_before_qam_does_not_hide_the_menu_frame() {
        for classified in [false, true] {
            replay_m44r_inflight(classified, true,
                Some((MENU_TICK, json!({"first":false,"payload":"aurora-qam"})))).await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn m44r_back_alone_during_second_tree_keeps_original_presentation_once() {
        for classified in [false, true] { replay_m44r_inflight(classified, true, None).await; }
    }

    async fn replay_m44r_inflight(classified: bool, back_first: bool, menu: Option<(u32, Value)>) {
        let expect_veto = menu.is_some();
        use std::cell::Cell;
        let live = Cell::new(false);
        let mut watch = Watch::new(57, |pid| (matches!(pid,201|202) && live.get())
            .then(|| Process::test_game(if pid == 201 {"app.slice/app-aurora-game42-57.scope"}
                else {"app.slice/app-aurora-game99-57.scope"}, u64::from(pid))));
        watch.enable_late_native(|pid, launcher| (launcher == 57).then_some(u64::from(pid)));
        let home = json!({"id":5,"pid":57,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let node = |id:u64,pid:u32,label:Option<&str>| json!({"id":id,"pid":pid,"type":"con",
            "shell":"xdg_shell","app_id":label,"fullscreen_mode":0,"focused":false,"visible":false,
            "rect":{"width":1280,"height":720}});
        let tree = |target:&Value| json!({"id":4,"type":"workspace","name":"1","output":"DSI-1",
            "layout":"stacked","nodes":[home,target]});
        let (mut compositor, stream) = tokio::io::duplex(16_384);
        let (mut control, commands) = tokio::io::duplex(16_384);
        let mut events = Events::mock_connection(stream, commands);
        let replay = async {
            compositor.write_all(&ipc_packet(WINDOW,&json!({"change":"focus","container":home}))).await.unwrap();
            live.set(classified);
            let early = node(9,201,classified.then_some("steam_app_42"));
            compositor.write_all(&ipc_packet(WINDOW,&json!({"change":"new","container":early}))).await.unwrap();
            if !classified { ipc_exchange(&mut control, GET_TREE, "", &tree(&early)).await; }
            live.set(true);
            let matured = tree(&node(9,201,Some("steam_app_42")));
            ipc_exchange(&mut control,GET_TREE,"",&matured).await;
            let mut request = [0u8;14];
            control.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..6],MAGIC);
            assert_eq!(u32::from_ne_bytes(request[10..14].try_into().unwrap()),GET_TREE);
            assert_eq!(u32::from_ne_bytes(request[6..10].try_into().unwrap()),0);
            if back_first {
                compositor.write_all(&ipc_packet(MENU_TICK, &json!({"first":false,"payload":"aurora-back"}))).await.unwrap();
            }
            if let Some((kind, payload)) = menu {
                compositor.write_all(&ipc_packet(kind, &payload)).await.unwrap();
            }
            control.write_all(&ipc_packet(GET_TREE,&matured)).await.unwrap();
            // Do not let a blocked GET_TREE conceal a later presentation attempt.
            let until = tokio::time::Instant::now() + Duration::from_millis(300);
            let mut presentations = 0usize;
            while let Ok(reply) = tokio::time::timeout_at(until, control.read_exact(&mut request)).await {
                reply.unwrap();
                assert_eq!(&request[..6], MAGIC);
                let kind = u32::from_ne_bytes(request[10..14].try_into().unwrap());
                let len = u32::from_ne_bytes(request[6..10].try_into().unwrap()) as usize;
                if kind == RUN_COMMAND {
                    let mut body = vec![0u8; len];
                    control.read_exact(&mut body).await.unwrap();
                    assert!(!expect_veto,
                        "queued Guide/QAM between trees must win before the native action: {}", String::from_utf8_lossy(&body));
                    assert_eq!(body, b"[con_id=9 pid=201] border none, fullscreen enable");
                    presentations += 1;
                    control.write_all(&ipc_packet(RUN_COMMAND, &json!([{"success":true}]))).await.unwrap();
                } else {
                    assert_eq!((kind, len), (GET_TREE, 0));
                    control.write_all(&ipc_packet(GET_TREE, &matured)).await.unwrap();
                }
            }
            assert_eq!(presentations, usize::from(!expect_veto));
        };
        tokio::select! {
            done = events.run_with(57,watch,false) => panic!("observer ended: {done:?}"),
            result = tokio::time::timeout(Duration::from_secs(4),replay) => result.unwrap(),
        }
    }

    // W126: real event loop continuation with no subsequent title/focus event.
    // Neither the initial window label nor a late cgroup alone authorizes it:
    // the original birth, exact Home, final role, and both fresh trees must agree.
    #[tokio::test(flavor = "current_thread")]
    async fn w126_late_owned_game_promotes_once_without_another_event() {
        use std::cell::Cell;
        const APP: u32 = 57;
        const GAME: u32 = 201;
        let owner = Cell::new(false);
        let home = json!({"id":5,"pid":APP,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let early = json!({"id":9,"pid":GAME,"type":"con","shell":"xdg_shell","app_id":null,
            "floating":"user_on","fullscreen_mode":0,"focused":false,"visible":false,
            "rect":{"width":1,"height":1}});
        let mut mature = early.clone();
        mature["app_id"] = json!("steam_app_42");
        mature["rect"] = json!({"width":648,"height":514});
        let ws = |h: &Value, windows: &[Value]| json!({"id":4,"type":"workspace","output":"DSI-1",
            "layout":"stacked","nodes":[h],"floating_nodes":windows});
        let mut watch = Watch::new(APP, |pid| (pid == GAME && owner.get())
            .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17)));
        watch.enable_late_native(|pid, launcher| (pid == GAME && launcher == APP).then_some(17));
        watch.seed_reconnect(&ws(&home, &[]), Instant::now());
        let (mut compositor, stream) = tokio::io::duplex(16_384);
        let (mut control, commands) = tokio::io::duplex(16_384);
        let mut events = Events::mock_connection(stream, commands);
        let replay = async {
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"focus","container":home}))).await.unwrap();
            compositor.write_all(&ipc_packet(WINDOW, &json!({"change":"new","container":early}))).await.unwrap();
            ipc_exchange(&mut control, GET_TREE, "", &ws(&home, &[early.clone()])).await;
            owner.set(true);
            let covered = ws(&home, &[mature.clone()]);
            ipc_exchange(&mut control, GET_TREE, "", &covered).await;
            ipc_exchange(&mut control, GET_TREE, "", &covered).await;
            let ok = json!([{"success":true}]);
            ipc_exchange(&mut control, RUN_COMMAND, "[con_id=9 pid=201] border none, fullscreen enable", &ok).await;
            assert!(tokio::time::timeout(Duration::from_millis(450), control.read_u8()).await.is_err(),
                "one native window::new may not repeatedly steal focus");
        };
        tokio::select! {
            state = events.run_with(APP, watch, false) => panic!("observer ended: {state:?}"),
            done = tokio::time::timeout(Duration::from_secs(4), replay) => done.unwrap(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w126_late_mapping_rejects_identity_focus_popup_and_revocation_before_commands() {
        use std::cell::Cell;
        const APP: u32 = 57;
        const GAME: u32 = 201;
        let home = json!({"id":5,"pid":APP,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let early = json!({"id":9,"pid":GAME,"type":"con","shell":"xdg_shell","app_id":null,
            "floating":"user_on","fullscreen_mode":0,"focused":false,"visible":false,
            "rect":{"width":500,"height":514}});
        let mut mature = early.clone();
        mature["app_id"] = json!("steam_app_42");
        mature["rect"] = json!({"width":648,"height":514});
        let ws = |h: &Value, windows: &[Value]| json!({"id":4,"type":"workspace","output":"DSI-1",
            "layout":"stacked","nodes":[h],"floating_nodes":windows});
        for case in ["foreign_scope", "pid_recycled", "popup", "focus_changed",
            "foreign_window", "revoked_scope", "container_reused", "closed_event"] {
            let state = Cell::new(0u8);
            let mut watch = Watch::new(APP, |pid| {
                if pid != GAME { return None; }
                match state.get() {
                    1 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", 17)),
                    2 => Some(Process::test_game("app.slice/app-aurora-game42-99.scope", 17)),
                    3 => Some(Process::test_game("app.slice/app-aurora-game42-57.scope", 18)),
                    _ => None,
                }
            });
            watch.enable_late_native(|pid, launcher| (pid == GAME && launcher == APP).then_some(17));
            let now = Instant::now();
            watch.seed_reconnect(&ws(&home, &[]), now);
            let event = json!({"change":"new","container":early});
            watch.reserve_late_native(&event, now);
            assert!(watch.event_inner(&event, now, true).is_none());
            if case == "closed_event" {
                assert!(watch.revoke_late_native_on_event(&json!({"change":"close","container":early})));
                assert!(!watch.late_native_waiting(now));
                continue;
            }
            state.set(1);
            let covered = ws(&home, &[mature.clone()]);
            let mut changed = covered.clone();
            match case {
                "foreign_scope" => state.set(2),
                "pid_recycled" => state.set(3),
                "popup" => changed["floating_nodes"][0]["popup"] = json!(true),
                "focus_changed" => {
                    changed["nodes"][0]["focused"] = json!(false);
                    changed["floating_nodes"][0]["focused"] = json!(true);
                    changed["floating_nodes"][0]["visible"] = json!(true);
                }
                "foreign_window" => {
                    let mut foreign = mature.clone();
                    foreign["id"] = json!(11);
                    foreign["pid"] = json!(301);
                    changed["floating_nodes"].as_array_mut().unwrap().push(foreign);
                }
                "container_reused" => changed["floating_nodes"][0]["pid"] = json!(301),
                "revoked_scope" => {},
                _ => unreachable!(),
            }
            let (mut control, mut commands) = tokio::io::duplex(16_384);
            let action = async {
                assert!(correct_late_native(&mut commands, &mut watch, None, &mut || None).await.unwrap().is_none(), "{case}");
            };
            let replay = async {
                if matches!(case, "foreign_scope" | "pid_recycled") {
                    ipc_exchange(&mut control, GET_TREE, "", &covered).await;
                } else {
                    // Identity/focus was valid in tree #1; reject the changed
                    // second tree before *any* RUN_COMMAND can be issued.
                    ipc_exchange(&mut control, GET_TREE, "", &covered).await;
                    if case == "revoked_scope" {
                        // Read the second tree request before revoking.
                        let mut header = [0u8; 14];
                        control.read_exact(&mut header).await.unwrap();
                        assert_eq!(&header[..6], MAGIC);
                        assert_eq!(u32::from_ne_bytes(header[6..10].try_into().unwrap()), 0);
                        assert_eq!(u32::from_ne_bytes(header[10..14].try_into().unwrap()), GET_TREE);
                        state.set(0);
                        control.write_all(&ipc_packet(GET_TREE, &changed)).await.unwrap();
                    } else {
                        ipc_exchange(&mut control, GET_TREE, "", &changed).await;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(action, replay); }).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(30), control.read_u8()).await.is_err(),
                "{case}: no command may be issued after a mismatched/revoked tree");
        }
    }

    #[test]
    fn w126_known_early_reveal_without_label_retains_only_bounded_unissued_fallback() {
        const APP: u32 = 57;
        let home = json!({"id":5,"pid":APP,"type":"con","shell":"xdg_shell","app_id":"SteamInRust",
            "fullscreen_mode":1,"focused":true,"visible":true});
        let early = json!({"id":9,"pid":201,"type":"con","shell":"xdg_shell","app_id":null,
            "floating":"user_on","fullscreen_mode":0,"focused":false,"visible":false,
            "rect":{"width":500,"height":514}});
        let mut mature = early.clone();
        mature["app_id"] = json!("steam_app_42");
        mature["rect"] = json!({"width":648,"height":514});
        let tree = |game: &Value| json!({"id":4,"type":"workspace","output":"DSI-1",
            "nodes":[home],"floating_nodes":[game]});
        let mut watch = Watch::new(APP, |pid| (pid == 201)
            .then(|| Process::test_game("app.slice/app-aurora-game42-57.scope", 17)));
        watch.enable_late_native(|pid, launcher| (pid == 201 && launcher == APP).then_some(17));
        let now = Instant::now();
        watch.seed_reconnect(&json!({"id":4,"type":"workspace","output":"DSI-1","nodes":[home]}), now);
        let event = json!({"change":"new","container":early});
        watch.reserve_late_native(&event, now);
        let reveal = watch.event_inner(&event, now, true).unwrap();
        assert!(matches!(reveal, Reason::RevealGameWindow { .. }));
        assert!(watch.presentation(&tree(&mature), reveal).is_none());
        assert!(!watch.retry_initial_native(reveal, now));
        assert!(matches!(watch.poll_late_native(&tree(&mature), now),
            super::super::focus::late::Poll::Ready(Reason::PromoteGameFullscreen { .. })));
    }

    #[test]
    fn g0603_debounce_does_not_cancel_refocus_game_on_unrelated_window_new_or_close() {
        let game = View { id: 8, pid: 100 };
        let transient = View { id: 99, pid: 101 };
        let refocus = Action::Focus(Reason::RefocusGame { game });

        // Unrelated transient window::new / window::close must NOT cancel queued RefocusGame.
        assert!(!should_cancel_pending_on_new_or_close(Some(&refocus), false, Some(transient)));
        assert!(!should_cancel_pending_on_new_or_close(Some(&refocus), true, Some(transient)));
        assert!(!should_cancel_pending_on_new_or_close(Some(&refocus), false, Some(game)));

        // Closing the game window itself DOES cancel queued RefocusGame.
        assert!(should_cancel_pending_on_new_or_close(Some(&refocus), true, Some(game)));

        // Action::Park preserves the same non-cancellation behavior.
        let park = Action::Park(game);
        assert!(!should_cancel_pending_on_new_or_close(Some(&park), false, Some(transient)));
        assert!(!should_cancel_pending_on_new_or_close(Some(&park), true, Some(transient)));
        assert!(should_cancel_pending_on_new_or_close(Some(&park), true, Some(game)));

        // A delayed real mapping also survives an unrelated companion's burst.
        let main = Action::Focus(Reason::PromoteGameFullscreen { game });
        assert!(!should_cancel_pending_on_new_or_close(Some(&main), false, Some(transient)));
        assert!(!should_cancel_pending_on_new_or_close(Some(&main), true, Some(transient)));
        assert!(should_cancel_pending_on_new_or_close(Some(&main), true, Some(game)));
    }

    #[test]
    fn workspace_focus_foreground_helper_requires_verified_workspace_owner() {
        const APP: u32 = 57;
        let watch = Watch::new(APP, |_| None);
        let launcher_node = json!({
            "type": "con", "id": 7, "pid": APP, "shell": "xdg_shell",
            "app_id": "SteamInRust", "visible": true, "focused": true,
            "nodes": [], "floating_nodes": []
        });
        let ws = |nodes: Vec<Value>| json!({
            "type": "workspace", "name": "1", "nodes": nodes, "floating_nodes": []
        });

        assert!(workspace_event_foreground(&ws(vec![launcher_node.clone()]), APP, &watch, None));
        assert!(!workspace_event_foreground(&Value::Null, APP, &watch, None));
        assert!(!workspace_event_foreground(&ws(vec![]), APP, &watch, None));
        // Non-workspace wrapper or invisible/unfocused launcher must not quiet the watchdog.
        assert!(!workspace_event_foreground(&launcher_node, APP, &watch, None));
        for (k, v) in [("visible", json!(false)), ("focused", json!(false)), ("pid", json!(99)), ("app_id", json!("Other"))] {
            let mut bad = launcher_node.clone();
            bad[k] = v;
            assert!(!workspace_event_foreground(&ws(vec![bad]), APP, &watch, None));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn workspace_focus_with_verified_launcher_does_not_trip_blank_frame_deadline() {
        const APP: u32 = 57;
        let (mut compositor, stream) = tokio::io::duplex(4096);
        let (mut control, commands) = tokio::io::duplex(4096);
        let mut connection = Events::mock_connection(stream, commands);
        let mut watch = Watch::new(APP, |_| None);
        let mut budget = super::super::RepaintTickBudget::default();
        let peer = async {
            let ws_focus = json!({
                "change": "focus",
                "current": {
                    "type": "workspace",
                    "name": "1",
                    "nodes": [{
                        "type": "con", "id": 7, "pid": APP, "shell": "xdg_shell",
                        "app_id": "SteamInRust", "visible": true, "focused": true,
                        "nodes": [], "floating_nodes": []
                    }],
                    "floating_nodes": []
                }
            });
            compositor.write_all(&ipc_packet(WORKSPACE, &ws_focus)).await.unwrap();
            // Wait strictly past the 1500 ms blank-frame deadline: zero SEND_TICK
            // bytes may be written when workspace::focus already confirms launcher foreground.
            assert!(
                tokio::time::timeout(Duration::from_millis(1800), control.read_u8()).await.is_err(),
                "verified foreground workspace::focus must not trip blank-frame deadline"
            );
            drop(compositor);
        };
        let (result, ()) = tokio::join!(connection.observe(APP, &mut watch, false, &mut budget), peer);
        assert!(result.is_err());
        assert_eq!(budget.attempts, 0);
    }

    const WRAP_TOP: &str = r#"[con_id=7 workspace="^1$" tiling] layout stacking"#;

    fn ws1_tree(ws_layout: &str, ws_focused: bool, ws_nodes: Vec<Value>) -> Value {
        json!({
            "type": "root",
            "nodes": [
                {
                    "type": "output",
                    "name": "__i3",
                    "nodes": [{"type": "workspace", "name": "__i3_scratch", "nodes": [], "floating_nodes": []}],
                    "floating_nodes": []
                },
                {
                    "type": "output",
                    "name": "DSI-1", "active": true, "current_workspace": "1",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [{
                        "type": "workspace", "output": "DSI-1",
                        "name": "1",
                        "id": 3,
                        "layout": ws_layout,
                        "focused": ws_focused,
                        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                        "nodes": ws_nodes,
                        "floating_nodes": []
                    }],
                    "floating_nodes": []
                }
            ],
            "floating_nodes": []
        })
    }

    fn w130_home(focused: bool, full: u8) -> Value {
        let node = json!({"type":"con", "pid":57,"id":7,"app_id":"SteamInRust","shell":"xdg_shell",
            "nodes":[],"floating_nodes":[],"focus":[],"visible":true,"focused":focused,"fullscreen_mode":full,
            "border":"none","deco_rect":{"height":0},"rect":{"x":0,"y":0,"width":1920,"height":1080}});
        let mut tree = ws1_tree("stacked", !focused, vec![node]);
        tree["focus"] = json!([2]);
        let out = &mut tree["nodes"][1];
        out["id"] = json!(2);
        out["focus"] = json!([3]);
        out["nodes"][0]["focus"] = json!([7]);
        tree
    }

    #[test]
    fn w53_workspace_1_recovery_uses_the_only_active_connectors_logical_rect() {
        for (name, x, y, width, height) in [
            ("DP-1", 0, 0, 1920, 1080), ("DP-2", -2560, 0, 2560, 1440),
            ("HDMI-A-1", 80, 48, 3840, 2160), ("DSI-1", 0, 0, 1280, 720),
            ("DSI-1", 0, -1920, 1080, 1920), ("eDP-1", 0, 0, 1920, 1200),
            ("DVI-D-1", 0, 0, 1280, 1024), ("VGA-1", 0, 0, 800, 600),
            ("HEADLESS-1", 0, 0, 1280, 720),
        ] {
            let mut tree = w130_home(false, 0);
            let rect = json!({"x":x, "y":y, "width":width, "height":height});
            let out = &mut tree["nodes"][1];
            out["name"] = json!(name);
            out["rect"] = rect.clone();
            let ws = &mut out["nodes"][0];
            ws["output"] = json!(name);
            ws["rect"] = rect.clone();
            ws["nodes"][0]["rect"] = rect;
            assert!(stacked_scene(active_workspace_one(&tree).unwrap()), "{name}");
            let plan = plan_workspace_stacking_self_heal(&tree, Some(57), "SteamInRust");
            assert!(plan.verified_at_read && plan.commands.is_empty());
            assert_eq!(plan.workspace_output.as_deref(), Some(name));
            assert_eq!(titleless_home(&tree, 57, "SteamInRust"), Some((View { id:7, pid:57 }, 3, false)));

            // A split is actionable but not proven healthy until a fresh tree
            // confirms it. Merely producing this plan sends no IPC command.
            let mut split = tree.clone();
            let ws = &mut split["nodes"][1]["nodes"][0];
            ws["layout"] = json!("splith");
            let mut other = ws["nodes"][0].clone();
            other["id"] = json!(12);
            other["pid"] = json!(75);
            other["app_id"] = json!("game");
            ws["nodes"].as_array_mut().unwrap().push(other);
            let repair = plan_workspace_stacking_self_heal(&split, Some(57), "SteamInRust");
            assert_eq!(repair.commands, [WRAP_TOP]);
            assert!(repair.workspace_1_needs_stacking && !repair.verified_at_read);

            tree["nodes"][1]["nodes"][0]["nodes"][0]["rect"]["x"] = json!(x + 1);
            assert!(!stacked_scene(active_workspace_one(&tree).unwrap()));
            assert!(!plan_workspace_stacking_self_heal(&tree, Some(57), "SteamInRust").verified_at_read);
            assert!(titleless_home(&tree, 57, "SteamInRust").is_none());
        }

        let rejected = |tree: &Value| {
            assert!(active_workspace_one(tree).is_none());
            let plan = plan_workspace_stacking_self_heal(tree, Some(57), "SteamInRust");
            assert!(plan.workspace_id.is_none() && !plan.verified_at_read && plan.commands.is_empty());
        };
        for name in ["WL-1", "X11-1", "HEADLESS-2", "HDMI-", "DP-1;bad"] {
            let mut tree = w130_home(false, 0);
            tree["nodes"][1]["name"] = json!(name);
            tree["nodes"][1]["nodes"][0]["output"] = json!(name);
            rejected(&tree);
        }
        for (path, value) in [
            ("/nodes/1/rect", Value::Null), ("/nodes/1/rect/width", json!(0)),
            ("/nodes/1/rect/height", json!(-1)), ("/nodes/1/rect/x", json!(0.5)),
            ("/nodes/1/nodes/0/rect/width", json!(1000)), ("/nodes/1/nodes/0/rect/y", json!(1)),
            ("/nodes/1/active", json!(false)), ("/nodes/1/current_workspace", json!("2")),
        ] {
            let mut tree = w130_home(false, 0);
            *tree.pointer_mut(path).unwrap() = value;
            rejected(&tree);
        }
        let mut hidden = w130_home(false, 0);
        hidden["nodes"][1]["nodes"][0]["visible"] = json!(false);
        rejected(&hidden);
        let mut wrong_parent = w130_home(false, 0);
        wrong_parent["nodes"][1]["nodes"][0]["output"] = json!("DP-1");
        rejected(&wrong_parent);
        let mut missing = w130_home(false, 0);
        missing["nodes"][1].as_object_mut().unwrap().remove("rect");
        rejected(&missing);
        let mut multi = w130_home(false, 0);
        multi["nodes"].as_array_mut().unwrap().push(json!({"type":"output", "name":"DP-1",
            "active":true, "current_workspace":"2", "nodes":[]}));
        rejected(&multi);
        let mut dup = w130_home(false, 0);
        let ws = dup["nodes"][1]["nodes"][0].clone();
        dup["nodes"][1]["nodes"].as_array_mut().unwrap().push(ws);
        rejected(&dup);
    }

    fn nested_tree(focused: bool) -> Value {
        let mut tree = w130_home(focused, 0);
        let out = &mut tree["nodes"][1];
        out["name"] = json!("WL-1");
        out["rect"] = json!({"x":0,"y":0,"width":1920,"height":1080});
        out["nodes"][0]["output"] = json!("WL-1");
        tree
    }

    #[test]
    fn w131_nested_exit_is_single_use_after_layer_release_and_cancels_on_new_claim() {
        let binding = nested_home(&nested_tree(true), 57).unwrap();
        let game = (100, 1299360, 7);
        let mut state = nested::Lifecycle::default();
        state.home = Some(binding.clone());
        state.active = Some(game);
        for stale in [(101,1299360,7), (100,2,7), (100,1299360,6)] {
            assert!(state.stop(stale).is_none());
            assert_eq!(state.active, Some(game));
        }
        // The Guide layer may unmap either before or after GameStopped.
        state.layers = 1;
        assert!(state.stop(game).is_none());
        assert!(state.take_ready().is_none());
        state.layers = 0;
        let (original, epoch) = state.take_ready().unwrap();
        assert_eq!(original, binding);
        assert!(state.current(epoch));
        assert!(state.take_ready().is_none() && state.stop(game).is_none());
        state.cancel();
        assert!(!state.current(epoch));
        state.home = Some(binding.clone());
        state.active = Some(game);
        state.layers = 1;
        assert!(state.stop(game).is_none());
        state.cancel();
        state.layers = 0;
        assert!(state.take_ready().is_none());
        state.active = Some(game);
        let (_, epoch) = state.stop(game).unwrap();
        assert!(state.current(epoch));
        state.active = Some((100,1299360,9));
        assert!(!state.current(epoch));
    }

    #[test]
    fn w131_nested_binding_rejects_foreign_output_client_and_focus_changes() {
        let tree = nested_tree(false);
        let mut in_game = tree.clone();
        let ws = &mut in_game["nodes"][1]["nodes"][0];
        ws["focused"] = json!(false);
        ws["focus"] = json!([9,7]);
        ws["nodes"][0]["visible"] = json!(false);
        ws["nodes"].as_array_mut().unwrap().push(json!({"id":9,"pid":11,"focused":true}));
        let binding = nested_home(&in_game, 57).unwrap();
        let inspect = |tree: &Value| titleless_home_on(tree, 57, "SteamInRust", Some(&binding));
        assert!(active_workspace_one(&tree).is_none() && inspect(&in_game).is_none());
        assert_eq!(inspect(&tree), Some((View{id:7,pid:57},3,false)));
        assert!(nested_home(&w130_home(false,0),57).is_none());
        let mut changed = tree.clone();
        changed["nodes"][1]["name"] = json!("WL-2");
        changed["nodes"][1]["nodes"][0]["output"] = json!("WL-2");
        assert!(inspect(&changed).is_none());
        let mut multi = tree.clone();
        multi["nodes"].as_array_mut().unwrap().push(json!({"type":"output","active":true,"nodes":[]}));
        assert!(inspect(&multi).is_none());
        for (path, bad) in [
            ("/id", json!(23)), ("/nodes/0/id",json!(13)), ("/nodes/0/focused",json!(false)),
            ("/nodes/0/nodes/0/id",json!(17)), ("/nodes/0/nodes/0/pid",json!(5)),
            ("/nodes/0/nodes/0/visible",json!(false)), ("/nodes/0/nodes/0/shell",json!("xwayland")),
            ("/nodes/0/nodes/0/deco_rect/height",json!(27)), ("/nodes/0/nodes/0/rect/width",json!(960)),
            ("/nodes/0/floating_nodes",json!([{"id":9}])),
        ] {
            let mut stale = tree.clone();
            *stale["nodes"][1].pointer_mut(path).unwrap() = bad;
            assert!(inspect(&stale).is_none(), "{path}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w131_nested_focus_handoff_checks_both_seats_and_never_changes_geometry() {
        for case in ["ready", "workspace", "layer", "fresh", "seat", "revoked", "changed", "not_returned"] {
            let (mut peer, mut commands) = tokio::io::duplex(16*1024);
            let tree = nested_tree(case == "ready");
            let binding = nested_home(&tree, 57).unwrap();
            let server = async {
                let seat = json!([{"name":"seat0","focus":3}]);
                let foreign = json!([{"name":"seat0","focus":11}]);
                if case != "ready" {
                    ipc_exchange(&mut peer,101,"",if case=="layer" { &foreign } else { &seat }).await;
                }
                if !matches!(case,"ready"|"layer") {
                    let mut fresh = tree.clone();
                    if case == "fresh" { fresh["nodes"][1]["nodes"][0]["focus"] = json!([22]); }
                    ipc_exchange(&mut peer,GET_TREE,"",&fresh).await;
                    if case != "fresh" {
                        ipc_exchange(&mut peer,101,"",if case=="seat" { &foreign } else { &seat }).await;
                    }
                }
                if matches!(case,"workspace"|"changed"|"not_returned") {
                    ipc_exchange(&mut peer,RUN_COMMAND,r#"[con_id=7 pid=57 workspace="^1$" tiling] focus"#,
                        &json!([{"success":true}])).await;
                    ipc_exchange(&mut peer,GET_TREE,"",&nested_tree(case!="changed")).await;
                    if case != "changed" {
                        let focus = if case=="workspace" { 7 } else { 3 };
                        ipc_exchange(&mut peer,101,"",&json!([{"name":"seat0","focus":focus}])).await;
                    }
                }
                assert!(tokio::time::timeout(Duration::from_millis(20),peer.read_u8()).await.is_err());
            };
            let call = focus_home_on(&mut commands, &tree, 57, "SteamInRust", Some(&binding), || case != "revoked");
            let (ok,()) = tokio::join!(call,server);
            assert_eq!(ok.unwrap(), matches!(case,"ready"|"workspace"), "{case}");
        }
    }

    #[test]
    fn w130_titleless_home_is_complete_at_both_fullscreen_modes() {
        for mode in [0,1] {
            let mut tree = w130_home(true, mode);
            let ready = Some((View{id:7,pid:57}, 3, true));
            assert_eq!(titleless_home(&tree,57,"SteamInRust"),ready);
            let ws = &mut tree["nodes"][1]["nodes"][0];
            let child = ws["nodes"][0].take();
            ws["focus"] = json!([8]);
            ws["nodes"][0] = json!({"type":"con","id":8,"layout":"stacked","focus":[7],"focused":false,
                "nodes":[child],"floating_nodes":[],"fullscreen_mode":0,"border":"none","deco_rect":{"height":0},
                "rect":{"x":0,"y":0,"width":1920,"height":1080}});
            assert_eq!(titleless_home(&tree,57,"SteamInRust"),ready);
            for (k,v) in [("pid",json!(83)),("focused",json!(true)),("app_id",json!("other")),
                ("layout",json!("splith")),("focus",json!([77])),("deco_rect",json!({"height":27})),
                ("floating_nodes",json!([{"id":42}])),("rect",json!({"x":0,"y":0,"width":960,"height":1080}))] {
                let mut stale = tree.clone();
                stale["nodes"][1]["nodes"][0]["nodes"][0][k] = v;
                assert_eq!(titleless_home(&stale,57,"SteamInRust"),None, "{k}");
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w130_fullsize_home_never_gets_forced_fullscreen_or_foreign_focus() {
        for case in ["ready","workspace","layer","change","seat","late","wrong","gap"] {
            let (mut peer, mut commands) = tokio::io::duplex(16*1024);
            let mut tree = w130_home(case=="ready", 0);
            let ws = &mut tree["nodes"][1]["nodes"][0];
            match case {
                "layer" => ws["focused"] = json!(false),
                "wrong" => ws["nodes"][0]["pid"] = json!(11),
                "gap" => ws["nodes"][0]["rect"] = json!({"x":0,"y":54,"width":1920,"height":1026}),
                _ => {}
            }
            let server = async {
                let seat = json!([{"name":"seat0","focus":3}]);
                if matches!(case,"workspace"|"change"|"seat"|"late") {
                    ipc_exchange(&mut peer,101,"",&seat).await;
                    let mut fresh = tree.clone();
                    if case=="late" { fresh["nodes"][1]["nodes"][0]["floating_nodes"] = json!([{"id":22}]); }
                    if case=="change" { fresh["nodes"][1]["nodes"][0]["focus"] = json!([22]); }
                    ipc_exchange(&mut peer,GET_TREE,"",&fresh).await;
                    if matches!(case,"workspace"|"seat") {
                        let next = if case=="seat" { json!([{"name":"seat0","focus":23}]) } else { seat };
                        ipc_exchange(&mut peer,101,"",&next).await;
                    }
                    if case=="workspace" {
                        ipc_exchange(&mut peer,RUN_COMMAND,r#"[con_id=7 pid=57 workspace="^1$" tiling] focus"#,
                            &json!([{"success":true}])).await;
                        ipc_exchange(&mut peer,GET_TREE,"",&w130_home(true,0)).await;
                        ipc_exchange(&mut peer,101,"",&json!([{"name":"seat0","focus":7}])).await;
                    }
                }
                assert!(tokio::time::timeout(Duration::from_millis(20),peer.read_u8()).await.is_err());
            };
            let mut dedupe = RefocusDedupe::default();
            let call = restore_launcher_from_tree(&mut commands,&tree,57,"SteamInRust",|_|false,
                &mut dedupe,Instant::now(),"fixture");
            let (ok,()) = tokio::join!(call,server);
            assert_eq!(ok.unwrap(),matches!(case,"ready"|"workspace"),"{case}");
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w130_empty_workspace_stacks_before_first_mapping_without_a_wrapper() {
        let mut early = w130_home(true,0);
        for expected in [false,true] {
            let (mut peer,mut commands) = tokio::io::duplex(16*1024);
            if expected { early=ws1_tree("stacked",true,vec![]); }
            let wire = async {
                ipc_exchange(&mut peer,GET_TREE,"",&ws1_tree("splith",true,vec![])).await;
                ipc_exchange(&mut peer,RUN_COMMAND,"layout stacking",&json!([{"success":true}])).await;
                ipc_exchange(&mut peer,GET_TREE,"",&early).await;
            };
            let (result,()) = tokio::join!(prepare_empty_workspace(&mut commands),wire);
            assert_eq!(result.unwrap(),expected);
        }
        assert!(stacked_scene(active_workspace_one(&w130_home(true,0)).unwrap()));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w130_handoff_targets_only_the_new_window_even_when_it_disappears() {
        for main in [true,false] {
            for success in [true,false] {
                let (mut peer,mut commands) = tokio::io::duplex(16*1024);
                let wire = async {
                    let target = if main { "[con_id=8 pid=313] border none, fullscreen enable" }
                        else { "[con_id=8 pid=313] border none, focus" };
                    ipc_exchange(&mut peer,RUN_COMMAND,target,&json!([{"success":success}])).await;
                    assert!(tokio::time::timeout(Duration::from_millis(20),peer.read_u8()).await.is_err());
                };
                let (result,()) = tokio::join!(present_owned(&mut commands,View{id:8,pid:313},main),wire);
                assert_eq!(result.unwrap(),success);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w112_sw08_only_an_empty_focused_workspace_can_be_primed_and_ack_is_not_proof() {
        for layout in ["stacked", "stacking", "splith"] {
            let (mut peer, mut commands) = tokio::io::duplex(16 * 1024);
            let replay = async {
                ipc_exchange(&mut peer, GET_TREE, "", &ws1_tree("splith", true, vec![])).await;
                ipc_exchange(&mut peer, RUN_COMMAND, "layout stacking", &json!([{"success": true}])).await;
                ipc_exchange(&mut peer, GET_TREE, "", &ws1_tree(layout, true, vec![])).await;
            };
            let (receipt, ()) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(prepare_empty_workspace(&mut commands), replay)
            }).await.unwrap();
            assert_eq!(receipt.unwrap(), layout == "stacked");
        }
        // Anonymized QA074: output.current_workspace, no ws.visible, H[S[launcher]].
        let stack = json!({"type":"con","id":1173,"layout":"stacked","nodes":[
            {"type":"con","id":1172,"pid":57,"shell":"xdg_shell","app_id":"SteamInRust",
             "border":"none","visible":true,"layout":"none","nodes":[],
             "rect":{"x":0,"y":0,"width":1920,"height":1080}}]});
        let mut home = ws1_tree("splith", false, vec![stack.clone()]);
        let plan = plan_workspace_stacking_self_heal(&home, Some(57), "SteamInRust");
        assert!(plan.commands.is_empty() && !plan.verified_at_read);
        assert!(empty_current_workspace(&home).is_none());
        home["nodes"][1]["nodes"][0]["layout"] = json!("stacked");
        assert!(stacked_scene(active_workspace_one(&home).unwrap()));
        home["nodes"][1]["current_workspace"] = json!("2");
        assert!(active_workspace_one(&home).is_none());
        let two = ws1_tree("splith", false, vec![stack, json!({"type":"con","id":8,"layout":"stacked","nodes":[]})]);
        let plan = plan_workspace_stacking_self_heal(&two, Some(57), "SteamInRust");
        assert_eq!(plan.commands, [r#"[con_id=1173 workspace="^1$" tiling] layout stacking"#]);
        assert!(!plan.verified_at_read);
    }

    fn sw05_game(mode:u32,full:bool,native:bool)->Value {
        let mut game=json!({"type":"con","id":8,"pid":201,"visible":true,"focused":false,
            "fullscreen_mode":mode,"floating":"auto_off","sticky":false,
            "shell":"xwayland","window_properties":{"class":"steam_app_42","transient_for":null,"window_role":null,"window_type":"normal"},
            "geometry":{"width":1920,"height":1080},"rect":{"x":960,"y":0,"width":960,"height":1080},
            "border":"pixel","nodes":[],"floating_nodes":[]});
        if native {
            game["shell"]=json!("xdg_shell");
            game["app_id"]=json!("steam_app_42");
            game["window_properties"]=Value::Null;
        }
        if full {
            game["rect"]=json!({"x":0,"y":0,"width":1920,"height":1080});
            game["border"]=json!("none");
        }
        game
    }

    fn sw05_tree(layout:&str,game:Value)->Value {
        let launcher=json!({"type":"con","id":7,"pid":57,"shell":"xdg_shell","app_id":"SteamInRust",
            "visible":true,"focused":false,"fullscreen_mode":0,"border":"none",
            "rect":{"x":0,"y":0,"width":960,"height":1080},"nodes":[],"floating_nodes":[]});
        let mut tree=ws1_tree(layout,false,vec![launcher,game]);
        tree["nodes"][1]["nodes"][0]["output"]=json!("DSI-1");
        if layout == "stacked" {
            tree["nodes"][1]["nodes"][0]["nodes"][0]["visible"]=json!(false);
        }
        // Deliberately include desktop workspace 10, whose name matches
        // an unanchored workspace="1" regex. It must never receive a command.
        tree["nodes"][1]["nodes"].as_array_mut().unwrap().push(json!({
            "type":"workspace","name":"10","id":33,"output":"DSI-1","layout":"splith",
            "nodes":[{"type":"con","id":99,"pid":301,"shell":"xdg_shell","app_id":"desktop-editor",
                "fullscreen_mode":0,"nodes":[],"floating_nodes":[]}],"floating_nodes":[]}));
        tree
    }

    fn sw05_watch()->Watch<impl Fn(u32)->Option<Process>> {
        Watch::new(57,|pid|(pid==201).then(||Process::test_game("app.slice/app-aurora-game42-57.scope",17)))
    }

    #[test]
    fn w112_sw05_drop_gate_requires_real_previous_mode_exact_game_and_workspace() {
        for native in [false,true] {
            let mut watch=sw05_watch();
            let now=Instant::now();
            let dropped=json!({"change":"fullscreen_mode","container":sw05_game(0,false,native)});
            assert!(watch.stacking_drop(&dropped).is_none());
            assert!(watch.event(&json!({"change":"new","container":sw05_game(1,true,native)}),now).is_none());
            let edge=watch.stacking_drop(&dropped).expect("actual 1 -> 0");
            let tree=sw05_tree("splith",sw05_game(0,false,native));
            let (plan,verified)=stacking_drop_plan(&tree,&watch,edge).unwrap();
            assert!(!verified);
            assert_eq!(plan,vec![WRAP_TOP,
                r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#]);
            assert!(plan.iter().all(|cmd| cmd.contains(r#"workspace="^1$" tiling]"#)
                && !cmd.contains("focus") && !cmd.contains("fullscreen") && !super::super::command_toggles_dpms(cmd)));
            let mut moved=tree.clone();
            moved["nodes"][1]["nodes"][0]["name"]=json!("2");
            assert!(stacking_drop_plan(&moved,&watch,edge).is_none());
            let mut foreign=tree.clone();
            foreign["nodes"][1]["nodes"][0]["nodes"].as_array_mut().unwrap()
                .push(json!({"type":"con","id":55,"pid":313,"shell":"xdg_shell","app_id":"foreign","nodes":[],"floating_nodes":[]}));
            assert!(stacking_drop_plan(&foreign,&watch,edge).is_none());
            let mut floating=tree.clone();
            let game=floating["nodes"][1]["nodes"][0]["nodes"].as_array_mut().unwrap().pop().unwrap();
            floating["nodes"][1]["nodes"][0]["floating_nodes"]=json!([game]);
            assert!(stacking_drop_plan(&floating,&watch,edge).is_none());
            let mut stale=tree.clone();
            stale["nodes"][1]["nodes"][0]["nodes"][1]["pid"]=json!(299);
            assert!(stacking_drop_plan(&stale,&watch,edge).is_none());
            let healthy=sw05_tree("stacked",sw05_game(0,true,native));
            assert_eq!(stacking_drop_plan(&healthy,&watch,edge),Some((vec![],true)));
            let mut half=healthy.clone();
            half["nodes"][1]["nodes"][0]["nodes"][1]["rect"]["width"]=json!(960);
            assert_eq!(stacking_drop_plan(&half,&watch,edge),Some((vec![],false)));
            watch.event(&dropped,now);
            assert!(watch.stacking_drop(&dropped).is_none(),"repeated zero is not a new edge");
            watch.event(&json!({"change":"fullscreen_mode","container":sw05_game(2,true,native)}),now);
            assert!(watch.stacking_drop(&dropped).is_none(),"2 -> 0 is not 1 -> 0");
        }
    }

    #[tokio::test(flavor="current_thread")]
    async fn w112_sw05_observer_layout_only_after_drop_and_readback_no_duplicate() {
        for native in [false,true] {
            let (mut events_peer,events)=tokio::io::duplex(16*1024);
            let (mut commands_peer,commands)=tokio::io::duplex(16*1024);
            let mut connection=Events::mock_connection(events,commands).with_stacking_drop_fixture();
            let drive=async {
                events_peer.write_all(&ipc_packet(WINDOW,&json!({"change":"new","container":sw05_game(1,true,native)}))).await.unwrap();
                let edge=json!({"change":"fullscreen_mode","container":sw05_game(0,false,native)});
                events_peer.write_all(&ipc_packet(WINDOW,&edge)).await.unwrap();
                ipc_exchange(&mut commands_peer,GET_TREE,"",&sw05_tree("splitv",sw05_game(0,false,native))).await;
                let ok=json!([{"success":true}]);
                ipc_exchange(&mut commands_peer,RUN_COMMAND,WRAP_TOP,&ok).await;
                ipc_exchange(&mut commands_peer,RUN_COMMAND,
                    r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#,&ok).await;
                ipc_exchange(&mut commands_peer,GET_TREE,"",&sw05_tree("stacked",sw05_game(0,true,native))).await;
                events_peer.write_all(&ipc_packet(WINDOW,&edge)).await.unwrap();
                assert!(tokio::time::timeout(Duration::from_millis(65),commands_peer.read_u8()).await.is_err(),
                    "no focus, fullscreen, repeat layout or desktop command after duplicate zero");
                drop(events_peer);
            };
            let (result,())=tokio::time::timeout(Duration::from_secs(3),async {
                tokio::join!(connection.run_with(57,sw05_watch(),false),drive)
            }).await.unwrap();
            assert!(result.is_err(),"event stream closed normally");
        }
    }

    #[tokio::test(flavor="current_thread")]
    async fn w112_sw05_rejected_or_bad_geometry_ack_is_not_verified_and_never_retried() {
        for reject in [true,false] {
            let mut watch=sw05_watch();
            watch.event(&json!({"change":"new","container":sw05_game(1,true,false)}),Instant::now());
            let edge=watch.stacking_drop(&json!({"change":"fullscreen_mode","container":sw05_game(0,false,false)})).unwrap();
            let (mut client,mut peer)=tokio::io::duplex(16*1024);
            let replay=async{
                ipc_exchange(&mut peer,GET_TREE,"",&sw05_tree("splith",sw05_game(0,false,false))).await;
                let ack=json!([{"success":!reject}]);
                ipc_exchange(&mut peer,RUN_COMMAND,WRAP_TOP,&ack).await;
                if !reject {
                    ipc_exchange(&mut peer,RUN_COMMAND,r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#,&ack).await;
                    let mut wrong=sw05_game(0,true,false);
                    wrong["rect"]["width"]=json!(960);
                    ipc_exchange(&mut peer,GET_TREE,"",&sw05_tree("stacked",wrong)).await;
                }
                assert!(tokio::time::timeout(Duration::from_millis(65),peer.read_u8()).await.is_err());
            };
            let (receipt,())=tokio::time::timeout(Duration::from_secs(2),async{
                tokio::join!(repair_stacking_drop(&mut client,&watch,edge),replay)
            }).await.unwrap();
            assert!(!receipt.unwrap());
        }
    }

    #[test]
    fn re8_part_e_plan_detects_splith_splitv_and_nested_splits_on_workspace_1() {
        const APP: u32 = 57;
        let launcher = json!({
            "type": "con", "id": 7, "pid": APP, "shell": "xdg_shell",
            "app_id": "SteamInRust", "border": "normal",
            "rect": {"x": 0, "y": 0, "width": 960, "height": 1080},
            "nodes": [], "floating_nodes": []
        });
        let mighty_goose = json!({
            "type": "con", "id": 8, "pid": 201, "shell": "xwayland",
            "window_properties": {"class": "steam_app_1299360"},
            "border": "normal",
            "rect": {"x": 960, "y": 0, "width": 960, "height": 1080},
            "nodes": [], "floating_nodes": []
        });
        let tiny_placeholder = json!({
            "type": "con", "id": 9, "pid": 202, "shell": "xwayland",
            "border": "normal",
            "rect": {"x": 0, "y": 0, "width": 1, "height": 1},
            "nodes": [], "floating_nodes": []
        });

        // 1. Live 50/50 splith regression scene: heal workspace 1 -> stacking + strip game border only.
        let splith = ws1_tree(
            "splith",
            false,
            vec![launcher.clone(), mighty_goose.clone(), tiny_placeholder.clone()],
        );
        let plan = plan_workspace_stacking_self_heal(&splith, Some(APP), "SteamInRust");
        assert_eq!(plan.workspace_1_layout.as_deref(), Some("splith"));
        assert!(plan.workspace_1_populated);
        assert!(plan.workspace_1_needs_stacking);
        assert_eq!(
            plan.commands,
            vec![
                WRAP_TOP.to_owned(),
                r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#.to_owned(),
            ]
        );
        for cmd in &plan.commands {
            assert!(!super::super::command_toggles_dpms(cmd), "DPMS forbidden: {cmd}");
            assert!(!cmd.contains("workspace_layout"), "config-only directive forbidden at runtime: {cmd}");
        }

        // 2. splitv with already-borderless game emits ONLY workspace-1 stacking normalization.
        let mut borderless_game = mighty_goose.clone();
        borderless_game["border"] = json!("none");
        let splitv = ws1_tree("splitv", false, vec![launcher.clone(), borderless_game.clone()]);
        let plan_v = plan_workspace_stacking_self_heal(&splitv, Some(APP), "SteamInRust");
        assert_eq!(plan_v.workspace_1_layout.as_deref(), Some("splitv"));
        assert!(plan_v.workspace_1_needs_stacking);
        assert_eq!(plan_v.commands, vec![WRAP_TOP.to_owned()]);

        // 3. Nested splith container inside stacking workspace 1 is also healed.
        let nested = ws1_tree(
            "stacked",
            false,
            vec![json!({
                "type": "con", "id": 42, "layout": "splith",
                "nodes": [launcher.clone(), borderless_game.clone()],
                "floating_nodes": []
            })],
        );
        let plan_nested = plan_workspace_stacking_self_heal(&nested, Some(APP), "SteamInRust");
        assert!(plan_nested.workspace_1_needs_stacking);
        assert_eq!(plan_nested.commands, vec![WRAP_TOP.to_owned()]);

        // 4. Healthy stacking workspace 1 + borderless game -> zero commands (strictly idempotent).
        let mut healthy = ws1_tree("stacked", false, vec![launcher, borderless_game]);
        let ws = &mut healthy["nodes"][1]["nodes"][0];
        ws["nodes"][0]["visible"] = json!(false);
        ws["nodes"][1]["visible"] = json!(true);
        ws["nodes"][1]["rect"] = json!({"x":0,"y":0,"width":1920,"height":1080});
        let plan_ok = plan_workspace_stacking_self_heal(&healthy, Some(APP), "SteamInRust");
        assert_eq!(plan_ok.workspace_1_layout.as_deref(), Some("stacked"));
        assert!(plan_ok.workspace_1_populated);
        assert!(!plan_ok.workspace_1_needs_stacking);
        assert!(plan_ok.commands.is_empty());

        // 5. Empty focused workspace is deferred until actual mapping;
        // an unqualified layout command could race a desktop focus change.
        let empty_focused = ws1_tree("splith", true, vec![]);
        let plan_empty = plan_workspace_stacking_self_heal(&empty_focused, Some(APP), "SteamInRust");
        assert!(!plan_empty.workspace_1_populated);
        assert!(plan_empty.workspace_1_needs_stacking);
        assert!(plan_empty.commands.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn re8_part_e_startup_session_init_issues_popup_smart_and_heals_splith_workspace_1() {
        let (mut event_server, mut event_client) = tokio::io::duplex(4096);
        let (mut cmd_server, mut cmd_client) = tokio::io::duplex(16 * 1024);

        let split_tree = ws1_tree(
            "splith",
            false,
            vec![
                json!({
                    "type": "con", "id": 7, "pid": 57, "shell": "xdg_shell",
                    "app_id": "SteamInRust", "border": "none",
                    "rect": {"x": 0, "y": 0, "width": 960, "height": 1080},
                    "nodes": [], "floating_nodes": []
                }),
                json!({
                    "type": "con", "id": 8, "pid": 201, "shell": "xwayland",
                    "window_properties": {"class": "steam_app_1299360"},
                    "border": "pixel",
                    "rect": {"x": 960, "y": 0, "width": 960, "height": 1080},
                    "nodes": [], "floating_nodes": []
                }),
            ],
        );
        let ok = json!([{"success": true}]);

        let server = async {
            ipc_exchange(
                &mut event_server,
                SUBSCRIBE,
                r#"["window","workspace","output","binding","tick"]"#,
                &json!({"success": true}),
            )
            .await;
            ipc_exchange(&mut cmd_server, RUN_COMMAND, "popup_during_fullscreen smart", &ok).await;
            ipc_exchange(&mut cmd_server, GET_TREE, "", &split_tree).await;
            ipc_exchange(
                &mut cmd_server,
                RUN_COMMAND,
                WRAP_TOP,
                &ok,
            )
            .await;
            ipc_exchange(&mut cmd_server, RUN_COMMAND, r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#, &ok).await;
            // A successful command is not a proof: this unchanged tree still fails.
            ipc_exchange(&mut cmd_server, GET_TREE, "", &split_tree).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(50), cmd_server.read_u8())
                    .await
                    .is_err(),
                "no unexpected extra commands may be emitted after startup self-heal"
            );
        };

        let (plan, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(initialize_ipc_session(&mut event_client, &mut cmd_client), server)
        })
        .await
        .unwrap();
        let receipt = plan.unwrap();
        assert!(receipt.plan.workspace_1_needs_stacking);
        assert_eq!(receipt.plan.commands.len(), 2);
        assert!(receipt.popup_accepted);
        assert!(!receipt.layout_verified && !receipt.verified());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn w119_re8_part_e_launch_receipt_requires_popup_acceptance_and_exact_readback() {
        let game = json!({
            "type": "con", "id": 8, "pid": 201, "shell": "xwayland",
            "window_properties": {"class": "steam_app_1299360"},
            "border": "none", "visible": true,
            "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "nodes": [], "floating_nodes": []
        });
        let empty = ws1_tree("stacked", true, vec![]);
        let mut bordered = game.clone();
        bordered["border"] = json!("pixel");
        let before = ws1_tree("stacked", false, vec![bordered]);
        let healthy = ws1_tree("stacked", false, vec![game]);
        let mut bad_border = healthy.clone();
        bad_border["nodes"][1]["nodes"][0]["nodes"][0]["border"] = json!("pixel");
        let mut half = healthy.clone();
        half["nodes"][1]["nodes"][0]["nodes"][0]["rect"]["width"] = json!(960);
        let mut moved = healthy.clone();
        moved["nodes"][1]["name"] = json!("HEADLESS-1");
        moved["nodes"][1]["nodes"][0]["output"] = json!("HEADLESS-1");
        let mut reused = healthy.clone();
        reused["nodes"][1]["nodes"][0]["id"] = json!(99);

        // Popup ACK and layout readback are distinct; the command protocol
        // must never retry or repair an unrelated workspace after a bad receipt.
        for (popup, initial, after, border_ack, expected_layout, expected_gate) in [
            (true, empty.clone(), None, true, true, true),
            (false, empty, None, true, true, false),
            (true, before.clone(), Some(healthy), true, true, true),
            (true, before.clone(), Some(bad_border), true, false, false),
            (true, before.clone(), Some(half), true, false, false),
            (true, before.clone(), Some(moved), true, false, false),
            (true, before.clone(), Some(reused), true, false, false),
            (true, before, None, false, false, false),
        ] {
            let (mut event_server, mut event_client) = tokio::io::duplex(4096);
            let (mut server, mut client) = tokio::io::duplex(16384);
            let replay = async {
                ipc_exchange(&mut event_server, SUBSCRIBE, r#"["window","workspace","output","binding","tick"]"#,
                    &json!({"success": true})).await;
                ipc_exchange(&mut server, RUN_COMMAND, SELF_HEAL_POPUP_CMD,
                    &json!([{"success": popup}])).await;
                ipc_exchange(&mut server, GET_TREE, "", &initial).await;
                if initial["nodes"][1]["nodes"][0]["nodes"].as_array().is_some_and(|a| !a.is_empty()) {
                    ipc_exchange(&mut server, RUN_COMMAND,
                        r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#,
                        &json!([{"success": border_ack}])).await;
                }
                if let Some(after) = &after {
                    ipc_exchange(&mut server, GET_TREE, "", after).await;
                }
                assert!(tokio::time::timeout(Duration::from_millis(20), server.read_u8()).await.is_err(),
                    "bad receipt must not cause a second command");
            };
            let (receipt, ()) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(initialize_ipc_session(&mut event_client, &mut client), replay)
            }).await.unwrap();
            let receipt = receipt.unwrap();
            assert_eq!(receipt.popup_accepted, popup);
            assert_eq!(receipt.layout_verified, expected_layout);
            assert_eq!(receipt.verified(), expected_gate);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn re8_part_e_reconnect_heals_stale_split_and_is_idempotent_when_already_stacking() {
        const APP: u32 = 57;
        let ok = json!([{"success": true}]);

        // Part 1: Already-stacking borderless workspace emits ONLY `popup_during_fullscreen smart` + `GET_TREE`.
        {
            let (mut cmd_server, mut cmd_client) = tokio::io::duplex(8192);
            let stacking_tree = ws1_tree(
                "stacked",
                false,
                vec![json!({
                    "type": "con", "id": 8, "pid": 201, "shell": "xwayland", "visible": true,
                    "window_properties": {"class": "steam_app_1299360"},
                    "border": "none",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
                    "nodes": [], "floating_nodes": []
                })],
            );
            let server = async {
                ipc_exchange(&mut cmd_server, RUN_COMMAND, "popup_during_fullscreen smart", &ok).await;
                ipc_exchange(&mut cmd_server, GET_TREE, "", &stacking_tree).await;
                assert!(
                    tokio::time::timeout(Duration::from_millis(50), cmd_server.read_u8())
                        .await
                        .is_err(),
                    "idempotent stacking self-heal must not emit redundant RUN_COMMAND"
                );
            };
            let (plan, ()) = tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(
                    self_heal_compositor_layout(&mut cmd_client, Some(APP), "SteamInRust"),
                    server
                )
            })
            .await
            .unwrap();
            let receipt = plan.unwrap();
            assert!(!receipt.plan.workspace_1_needs_stacking);
            assert!(receipt.plan.commands.is_empty());
            assert!(receipt.popup_accepted && receipt.layout_verified && receipt.verified());
        }

        // Part 2: Reconnect path invoking `initialize_ipc_session` heals stale `splitv` workspace 1.
        let (compositor1, stream1) = tokio::io::duplex(4096);
        let (_control1, commands1) = tokio::io::duplex(4096);
        let initial = Events::mock_connection(stream1, commands1);

        let (mut compositor2, stream2) = tokio::io::duplex(16 * 1024);
        let (mut control2, commands2) = tokio::io::duplex(16 * 1024);
        let mut second_pair = Some((stream2, commands2));

        let stale_splitv = ws1_tree(
            "splitv",
            false,
            vec![
                json!({
                    "type": "con", "id": 7, "pid": APP, "shell": "xdg_shell",
                    "app_id": "SteamInRust", "focused": false, "visible": true,
                    "fullscreen_mode": 0, "border": "none",
                    "rect": {"x": 0, "y": 0, "width": 1920, "height": 540},
                    "nodes": [], "floating_nodes": []
                }),
                json!({
                    "type": "con", "id": 8, "pid": 201, "shell": "xwayland",
                    "window_properties": {"class": "MightyGoose.exe"},
                    "focused": true, "visible": true,
                    "fullscreen_mode": 0, "border": "normal",
                    "rect": {"x": 0, "y": 540, "width": 1920, "height": 540},
                    "nodes": [], "floating_nodes": []
                }),
            ],
        );

        let runner = follow_with_reconnect(
            initial,
            APP,
            false,
            |_| None,
            move || {
                let next = second_pair.take();
                async move {
                    let Some((mut s, mut c)) = next else {
                        return Err("test reconnect finished".into());
                    };
                    let _ = initialize_ipc_session(&mut s, &mut c).await?;
                    Ok(Events::mock_connection(s, c))
                }
            },
            1,
            Some(Duration::from_millis(5)),
        );

        let scenario = async {
            drop(compositor1);
            ipc_exchange(
                &mut compositor2,
                SUBSCRIBE,
                r#"["window","workspace","output","binding","tick"]"#,
                &json!({"success": true}),
            )
            .await;
            ipc_exchange(&mut control2, RUN_COMMAND, "popup_during_fullscreen smart", &ok).await;
            ipc_exchange(&mut control2, GET_TREE, "", &stale_splitv).await;
            ipc_exchange(
                &mut control2,
                RUN_COMMAND,
                WRAP_TOP,
                &ok,
            )
            .await;
            ipc_exchange(&mut control2, RUN_COMMAND, r#"[con_id=8 pid=201 workspace="^1$" tiling] border none"#, &ok).await;
            ipc_exchange(&mut control2, GET_TREE, "", &stale_splitv).await;
            // Reconnect reconciliation GET_TREE follows cleanly without touching workspace 9001.
            ipc_exchange(&mut control2, GET_TREE, "", &stale_splitv).await;
            compositor2.shutdown().await.unwrap();
        };

        let (_, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(runner, scenario)
        })
        .await
        .unwrap();
    }
}
