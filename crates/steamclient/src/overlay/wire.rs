//! Messages between the in-game overlay (inside the steamclient DLL) and the
//! Aurora app. Shared source: the app includes this file with `#[path]`,
//! like `protocol.rs`. Plain std, no egui: the DLL stays small.
//!
//! Transport: the named pipe `<ipc pipe>-overlay`, one connection per game
//! process, kept open. Under Proton on Linux (Wine's named pipes don't reach
//! Linux programs) it's a loopback TCP connection instead: the IPC address is
//! then `tcp:127.0.0.1:<ipc port>/<overlay port>`. Every message is
//! `u32 length` + `u8 kind` + payload, little-endian.
//!
//! The DLL connects once the game's first frame went through our hook, so a
//! connection means "this game draws the overlay itself". The app then runs
//! the overlay's UI and sends what to draw (egui triangles and textures); the
//! DLL sends back the game's mouse and keyboard while the overlay is open.

use std::io::{self, Read, Write};

/// Pipe name for a game's overlay connection, or `tcp:<host>:<port>` under
/// Proton.
pub fn pipe_name(ipc_pipe: &str) -> String {
    if let Some(rest) = ipc_pipe.strip_prefix("tcp:") {
        if let Some((addr, port)) = rest.split_once('/') {
            let host = addr.rsplit_once(':').map(|(h, _)| h).unwrap_or("127.0.0.1");
            return format!("tcp:{host}:{port}");
        }
    }
    format!("{ipc_pipe}-overlay")
}

/// The steamclient IPC socket address in a `tcp:` IPC value (without the
/// overlay port).
pub fn ipc_addr(tcp: &str) -> &str {
    tcp.split_once('/').map_or(tcp, |(a, _)| a)
}

/// Largest message accepted (a full font atlas fits easily).
pub const MAX_MESSAGE: usize = 256 << 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Pointer position in back-buffer pixels.
    Move { x: f32, y: f32 },
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward.
    Button { button: u8, down: bool, x: f32, y: f32 },
    /// Wheel, in notches (120 units = 1.0); `y` up is positive.
    Wheel { x: f32, y: f32 },
    /// Windows virtual-key code.
    Key { vk: u32, down: bool, repeat: bool },
    Text(String),
    /// Clipboard text for Ctrl+V.
    Paste(String),
    /// The pointer left the window.
    Leave,
}

/// Modifier bits sent with every input batch.
pub const MOD_SHIFT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_ALT: u8 = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum FromGame {
    /// First message: who we are and the back buffer's size.
    Hello { token: String, pid: u32, width: u32, height: u32 },
    /// Same legacy HELLO prefix, followed by a versioned opt-in. An older host
    /// ignores the suffix and receives only its original message family.
    LayerHello {
        token: String,
        pid: u32,
        width: u32,
        height: u32,
    },
    RenderOffer {
        connection: u64,
        chain: u64,
        half_rate: bool,
        pacing: bool,
        /// True only for this live native surface's owned, reversible hint endpoint.
        tearing: bool,
    },
    RenderReply(RenderTicket, RenderReply),
    /// Negotiated, read-only VRS observation. Never a grant or submission receipt.
    HalfRateReadback { connection: u64, chain: u64, ticket: Option<RenderTicket>, reason: HalfRateReason },
    Resize { width: u32, height: u32 },
    /// Shift+Tab (or the game) opened or closed the overlay.
    Opened(bool),
    Input { modifiers: u8, events: Vec<Input> },
    /// Frames the game presented in the last second.
    Fps(u32),
    /// An F12 screenshot was saved (true) or failed.
    Screenshot(bool),
    /// Begin streaming a captured RGB screenshot from `vk_overlay`.
    ScreenshotStart { width: u32, height: u32 },
    /// Raw RGB chunk (fits under the 64 KiB post-hello cap).
    ScreenshotChunk(Vec<u8>),
    /// Finish streaming a captured RGB screenshot.
    ScreenshotEnd,
    /// A separate, generation-bound RGB reply for one explicit public-HUD shot.
    PublicShotStart { connection: u64, chain: u64, request: u64, width: u32, height: u32 },
    PublicShotChunk { connection: u64, chain: u64, request: u64, offset: u32, bytes: Vec<u8> },
    PublicShotEnd { connection: u64, chain: u64, request: u64, ok: bool },
    PublicShotReady { connection: u64, chain: u64 },
}

/// One texture change, in egui's terms (`TexturesDelta`).
#[derive(Debug, Clone, PartialEq)]
pub struct TexSet {
    pub id: u64,
    /// `None` replaces the whole texture, else a patch at this pixel.
    pub pos: Option<[u32; 2]>,
    pub size: [u32; 2],
    pub linear: bool,
    /// Premultiplied sRGBA, `size[0] * size[1] * 4` bytes.
    pub rgba: Vec<u8>,
}

/// Triangles with one texture and one clip rectangle.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    /// min x, min y, max x, max y, in points.
    pub clip: [f32; 4],
    pub texture: u64,
    /// `VERTEX_SIZE` bytes each: pos.x, pos.y, u, v (f32), then RGBA bytes.
    pub vertices: Vec<u8>,
    pub indices: Vec<u32>,
}

pub const VERTEX_SIZE: usize = 20;

/// Mouse cursor shapes the overlay asks for.
pub mod cursor {
    pub const ARROW: u8 = 0;
    pub const HAND: u8 = 1;
    pub const TEXT: u8 = 2;
    pub const RESIZE_H: u8 = 3;
    pub const RESIZE_V: u8 = 4;
    pub const RESIZE_NWSE: u8 = 5;
    pub const RESIZE_NESW: u8 = 6;
    pub const MOVE: u8 = 7;
    pub const NOT_ALLOWED: u8 = 8;
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToGame {
    /// What to draw from now on. Textures are applied in order, before the
    /// meshes; an empty mesh list draws nothing.
    Frame { pixels_per_point: f32, cursor: u8, set: Vec<TexSet>, free: Vec<u64>, meshes: Vec<Mesh> },
    /// Self-contained public HUD only, not an ordinary overlay-frame update.
    PublicShotFrame { connection: u64, chain: u64, request: u64, pixels_per_point: f32, cursor: u8,
        set: Vec<TexSet>, free: Vec<u64>, meshes: Vec<Mesh> },
    /// Open or close the overlay (its close button, Esc, the game asking).
    SetOpen(bool),
    /// Live hotkey configuration (modifiers bitmask MOD_* + Windows VK code).
    Config { overlay_mods: u8, overlay_vk: u32, shot_mods: u8, shot_vk: u32 },
    /// Ask the game's hook to capture the next frame as a screenshot.
    TakeScreenshot,
    /// Sent only to a verified native peer that explicitly negotiated this version.
    RenderWelcome(u64),
    /// Local transport-only proof; no token, account or other application data
    /// ever crosses the abstract Unix credential socket.
    RenderChallenge { host_pid: u32, connection: u64 },
    RenderRequest {
        ticket: RenderTicket,
        lane: RenderLane,
        target: u32,
    },
}

/// Closed/versioned protocol. Capability, admission and real post-submit
/// evidence are different messages, and FPS observation is never an ACK.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderLane {
    HalfRate,
    FramePacing,
    /// Read-only observation, never a feature admission or setting.
    PresentIntervals,
    /// Controls an owned native surface hint, not the compositor or monitor.
    WaylandTearing,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderTicket {
    pub connection_generation: u64,
    pub launch_generation: u64,
    pub output_generation: u64,
    pub chain_generation: u64,
    pub request_id: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderAdmission {
    Armed,
    Rejected,
    NextLaunchRequired,
    Released,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderReply {
    /// Consecutive successful present-call intervals, oldest first. This is
    /// not a physical scanout timestamp or a frame-pacing admission.
    PresentIntervals { last_sequence: u64, count: u8, intervals_us: [u32; PRESENT_CAP] },
    Admission(RenderLane, RenderAdmission),
    /// The owned endpoint sent the requested hint (or restored it). No scanout claim.
    TearingHintSent { submit_sequence: u64, allow: bool },
    Shaded {
        submit_sequence: u64,
        image_index: u32,
        fragment_width: u32,
        fragment_height: u32,
        covered_draws: u32,
    },
    Paced {
        present_sequence: u64,
        target_fps: u32,
        waited_ns: u64,
        interval_ns: u64,
        present_result: i32,
        call_duration_ns: u64,
        per_chain_result: Option<i32>,
    },
}
/// V1 reasons deliberately contain no driver handles, arbitrary strings or grants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum HalfRateReason {
    Unknown, FeatureNotEnabled, RateUnavailable, TargetUnknown, ApplicationOwned,
    NoObservedOpportunity, PrebuiltWithoutGrant, VariantFailed, WaitingForDraw, WaitingForSubmit,
}
impl HalfRateReason {
    fn read(n: u8) -> io::Result<Self> {
        use HalfRateReason::*;
        Ok(match n {
            0 => Unknown, 1 => FeatureNotEnabled, 2 => RateUnavailable, 3 => TargetUnknown,
            4 => ApplicationOwned, 5 => NoObservedOpportunity, 6 => PrebuiltWithoutGrant,
            7 => VariantFailed, 8 => WaitingForDraw, 9 => WaitingForSubmit, _ => return Err(bad()),
        })
    }
    pub fn requires_ticket(self) -> bool {
        matches!(self, Self::VariantFailed | Self::WaitingForDraw | Self::WaitingForSubmit)
    }
}
impl RenderTicket {
    fn write(self, w: &mut W) {
        for v in [
            self.connection_generation,
            self.launch_generation,
            self.output_generation,
            self.chain_generation,
            self.request_id,
        ] {
            w.u64(v);
        }
    }
    fn read(r: &mut R<'_>) -> io::Result<Self> {
        Ok(Self {
            connection_generation: r.nonzero()?,
            launch_generation: r.nonzero()?,
            output_generation: r.nonzero()?,
            chain_generation: r.nonzero()?,
            request_id: r.nonzero()?,
        })
    }
}
impl RenderLane {
    fn read(r: &mut R<'_>) -> io::Result<Self> {
        match r.u8()? {
            0 => Ok(Self::HalfRate),
            1 => Ok(Self::FramePacing),
            3 => Ok(Self::WaylandTearing), // 2 is the separate, read-only probe
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unknown render lane: request not accepted")),
        }
    }
}
pub fn supported_target(lane: RenderLane, n: u32) -> bool {
    match lane {
        RenderLane::PresentIntervals => n == 0,
        RenderLane::HalfRate | RenderLane::WaylandTearing => n <= 1,
        RenderLane::FramePacing => n == 0 || (24..=120).contains(&n),
    }
}
pub const PRESENT_CAP: usize = 32;
pub const PRESENT_TTL_US: u32 = 1_500_000;
const PROBE_V1: &[u8; 4] = b"ATP\x01";
const VK_V2: &[u8; 4] = b"AVK\x02";
pub fn credential_socket(host_pid: u32, connection: u64) -> String {
    format!("aurora.managed.v1.{host_pid:08x}.{connection:016x}")
}
const RENDER_CHALLENGE: u8 = 18;
const RENDER_WELCOME: u8 = 14;
const RENDER_OFFER: u8 = 15;
const RENDER_REQUEST: u8 = 16;
const RENDER_REPLY: u8 = 17;
const PUBLIC_SHOT_FRAME: u8 = 19;
const PUBLIC_SHOT_START: u8 = 20;
const PUBLIC_SHOT_CHUNK: u8 = 21;
const PUBLIC_SHOT_END: u8 = 22;
const PUBLIC_SHOT_READY: u8 = 23;
const HALF_RATE_READBACK: u8 = 24;
const HALF_RATE_OBSERVER_V1: &[u8;4] = b"AVR\x01";
pub const PUBLIC_SHOT_MAX_FRAME: usize = 64 << 20;
pub const PUBLIC_SHOT_MAX_RGB: usize = 3840 * 2160 * 3;
// Length prefix + kind + three u64 + offset + byte length; wire total <64KiB.
pub const PUBLIC_SHOT_MAX_CHUNK_BYTES: usize = (64 << 10) - 38;
const PUBLIC_SHOT_MAX_TEXTURES: usize = 1024;
const PUBLIC_SHOT_MAX_MESHES: usize = 16_384;
pub fn is_managed_to_game(kind: u8) -> bool {
    matches!(kind, RENDER_REQUEST | RENDER_WELCOME | RENDER_CHALLENGE | PUBLIC_SHOT_FRAME)
}
const HELLO: u8 = 1;
const RESIZE: u8 = 2;
const OPENED: u8 = 3;
const INPUT: u8 = 4;
const FPS: u8 = 5;
const SCREENSHOT: u8 = 6;
const SCREENSHOT_START: u8 = 7;
const SCREENSHOT_CHUNK: u8 = 8;
const SCREENSHOT_END: u8 = 9;
const FRAME: u8 = 10;
const SET_OPEN: u8 = 11;
const CONFIG: u8 = 12;
const TAKE_SCREENSHOT: u8 = 13;
const PUBLIC_SHOT_CONFIG_V1:&[u8;4]=b"APS\x01";
const NORMAL_CONFIG_BYTES:usize=11;
const PUBLIC_SHOT_CONFIG_BYTES:usize=NORMAL_CONFIG_BYTES+4+24;

/// A version marker is only a protocol feature, never an authorization or
/// user action. Old Config decoders apply the same four hotkeys and ignore it.
pub fn public_shot_config(body:&[u8])->Option<(u64,u64,u64)>{
    if body.len()!=PUBLIC_SHOT_CONFIG_BYTES||body[0]!=CONFIG
        || &body[NORMAL_CONFIG_BYTES..NORMAL_CONFIG_BYTES+4]!=PUBLIC_SHOT_CONFIG_V1
        || !real_public_shot_hotkeys(&body[..NORMAL_CONFIG_BYTES]){return None;}
    let mut r=R(&body[NORMAL_CONFIG_BYTES+4..]);
    let connection=r.nonzero().ok()?;
    let chain=r.nonzero().ok()?;
    let cancel=r.u64().ok()?;
    r.end().ok()?;
    Some((connection,chain,cancel))
}

/// Append-only zero-hotkey feature negotiation; a previous layer simply
/// ignores the unknown suffix and changes no hotkeys. Send only after Welcome.
pub fn half_rate_observer_config(connection: u64) -> Vec<u8> {
    let mut body = vec![CONFIG];
    body.extend_from_slice(&[0; 10]);
    body.extend_from_slice(HALF_RATE_OBSERVER_V1);
    body.extend_from_slice(&connection.to_le_bytes());
    body
}
pub fn half_rate_observer_opt_in(body: &[u8]) -> Option<u64> {
    if body.len() != 23 || body[0] != CONFIG || body[1..11] != [0; 10]
        || &body[11..15] != HALF_RATE_OBSERVER_V1 { return None; }
    R(&body[15..]).nonzero().ok()
}

pub fn is_config_message(kind:u8)->bool{kind==CONFIG}

pub(crate) fn real_public_shot_hotkeys(body:&[u8])->bool{
    if body.len()!=NORMAL_CONFIG_BYTES||body[0]!=CONFIG{return false;}
    // Both zero VKs are an ignored/probe configuration, not a real key
    // update. Never use such a packet as a public-shot capability probe.
    let overlay=u32::from_le_bytes(body[2..6].try_into().unwrap());
    let shot=u32::from_le_bytes(body[7..11].try_into().unwrap());
    overlay!=0||shot!=0
}

pub fn encode_public_shot_config(base:&[u8],connection:u64,chain:u64,cancel_request:u64)->Option<Vec<u8>>{
    if !real_public_shot_hotkeys(base)||connection==0||chain==0{return None;}
    let mut out=Vec::with_capacity(PUBLIC_SHOT_CONFIG_BYTES);
    out.extend_from_slice(base);
    out.extend_from_slice(PUBLIC_SHOT_CONFIG_V1);
    out.extend_from_slice(&connection.to_le_bytes());
    out.extend_from_slice(&chain.to_le_bytes());
    out.extend_from_slice(&cancel_request.to_le_bytes());
    Some(out)
}

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    fn str(&mut self, v: &str) {
        self.bytes(v.as_bytes());
    }
}

struct R<'a>(&'a [u8]);

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "bad overlay message")
}

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn nonzero(&mut self) -> io::Result<u64> {
        let n = self.u64()?;
        if n == 0 { Err(bad()) } else { Ok(n) }
    }
    fn bool(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(bad()),
        }
    }
    fn end(&self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(bad())
        }
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn str(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    /// A count of items at least `min` bytes each (guards huge allocations).
    fn count(&mut self, min: usize) -> io::Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min.max(1)) > self.0.len() {
            return Err(bad());
        }
        Ok(n)
    }
}

fn shot_ticket(connection:u64,chain:u64,request:u64)->bool {
    connection!=0 && chain!=0 && request!=0
}
fn shot_rgb_size(width:u32,height:u32)->Option<usize>{
    if width==0||height==0||width>3840||height>2160{return None;}
    (width as usize).checked_mul(height as usize)?.checked_mul(3).filter(|n|*n<=PUBLIC_SHOT_MAX_RGB)
}
fn shot_chunk_valid(offset:u32,len:usize)->bool{
    len!=0 && len<=PUBLIC_SHOT_MAX_CHUNK_BYTES
        && (offset as usize).checked_add(len).is_some_and(|end|end<=PUBLIC_SHOT_MAX_RGB)
}
fn write_shot_ticket(w:&mut W,connection:u64,chain:u64,request:u64){
    w.u64(connection);w.u64(chain);w.u64(request);
}
fn read_shot_ticket(r:&mut R<'_>)->io::Result<(u64,u64,u64)>{
    Ok((r.nonzero()?,r.nonzero()?,r.nonzero()?))
}
fn shot_reply_bound(b:&[u8])->io::Result<()>{
    if b.len().checked_add(4).is_some_and(|n|n<(64<<10)){Ok(())}else{Err(bad())}
}

impl FromGame {
    pub fn encode(&self) -> Vec<u8> {
        // Keep the established infallible signature. Empty is an invalid wire body,
        // never a fallback to the old screenshot family.
        match self {
            Self::PublicShotStart{connection,chain,request,width,height}
                if !shot_ticket(*connection,*chain,*request)||shot_rgb_size(*width,*height).is_none()=>return Vec::new(),
            Self::PublicShotChunk{connection,chain,request,offset,bytes}
                if !shot_ticket(*connection,*chain,*request)||!shot_chunk_valid(*offset,bytes.len())=>return Vec::new(),
            Self::PublicShotEnd{connection,chain,request,..}
                if !shot_ticket(*connection,*chain,*request)=>return Vec::new(),
            Self::PublicShotReady{connection,chain} if *connection==0||*chain==0=>return Vec::new(),
            _=>{}
        }
        let mut w = W(Vec::new());
        match self {
            FromGame::RenderOffer {
                connection,
                chain,
                half_rate,
                pacing,
                tearing,
            } => {
                w.u8(RENDER_OFFER);
                w.u64(*connection);
                w.u64(*chain);
                w.u8(*half_rate as u8);
                w.u8(*pacing as u8);
                w.u8(*tearing as u8);
            }
            FromGame::HalfRateReadback { connection, chain, ticket, reason } => {
                w.u8(HALF_RATE_READBACK);
                w.u8(1); // readback schema, independent of the existing offers/replies
                w.u64(*connection); w.u64(*chain);
                w.u8(ticket.is_some() as u8);
                if let Some(t) = ticket { t.write(&mut w); }
                w.u8(*reason as u8);
            }
            FromGame::RenderReply(ticket, reply) => {
                w.u8(RENDER_REPLY);
                ticket.write(&mut w);
                match *reply {
                    RenderReply::PresentIntervals { last_sequence, count, intervals_us } => {
                        w.u8(3);
                        w.u64(last_sequence);
                        w.u8(count);
                        for &us in intervals_us.iter().take(usize::from(count)) { w.u32(us); }
                    }
                    RenderReply::Admission(lane, status) => {
                        w.u8(0);
                        w.u8(lane as u8);
                        w.u8(status as u8);
                    }
                    RenderReply::TearingHintSent { submit_sequence, allow } => {
                        w.u8(4);
                        w.u64(submit_sequence);
                        w.u8(allow as u8);
                    }
                    RenderReply::Shaded {
                        submit_sequence,
                        image_index,
                        fragment_width,
                        fragment_height,
                        covered_draws,
                    } => {
                        w.u8(1);
                        w.u64(submit_sequence);
                        w.u32(image_index);
                        w.u32(fragment_width);
                        w.u32(fragment_height);
                        w.u32(covered_draws);
                    }
                    RenderReply::Paced {
                        present_sequence,
                        target_fps,
                        waited_ns,
                        interval_ns,
                        present_result,
                        call_duration_ns,
                        per_chain_result,
                    } => {
                        w.u8(2);
                        w.u64(present_sequence);
                        w.u32(target_fps);
                        w.u64(waited_ns);
                        w.u64(interval_ns);
                        w.u32(present_result as u32);
                        w.u64(call_duration_ns);
                        w.u8(per_chain_result.is_some() as u8);
                        if let Some(r) = per_chain_result {
                            w.u32(r as u32);
                        }
                    }
                }
            }
            FromGame::Hello {
                token,
                pid,
                width,
                height,
            }
            | FromGame::LayerHello {
                token,
                pid,
                width,
                height,
            } => {
                w.u8(HELLO);
                w.str(token);
                w.u32(*pid);
                w.u32(*width);
                w.u32(*height);
                if matches!(self, FromGame::LayerHello { .. }) {
                    w.0.extend_from_slice(VK_V2);
                }
            }
            FromGame::Resize { width, height } => {
                w.u8(RESIZE);
                w.u32(*width);
                w.u32(*height);
            }
            FromGame::Opened(open) => {
                w.u8(OPENED);
                w.u8(*open as u8);
            }
            FromGame::Input { modifiers, events } => {
                w.u8(INPUT);
                w.u8(*modifiers);
                w.u32(events.len() as u32);
                for e in events {
                    match e {
                        Input::Move { x, y } => {
                            w.u8(0);
                            w.f32(*x);
                            w.f32(*y);
                        }
                        Input::Button { button, down, x, y } => {
                            w.u8(1);
                            w.u8(*button);
                            w.u8(*down as u8);
                            w.f32(*x);
                            w.f32(*y);
                        }
                        Input::Wheel { x, y } => {
                            w.u8(2);
                            w.f32(*x);
                            w.f32(*y);
                        }
                        Input::Key { vk, down, repeat } => {
                            w.u8(3);
                            w.u32(*vk);
                            w.u8(*down as u8);
                            w.u8(*repeat as u8);
                        }
                        Input::Text(s) => {
                            w.u8(4);
                            w.str(s);
                        }
                        Input::Paste(s) => {
                            w.u8(5);
                            w.str(s);
                        }
                        Input::Leave => w.u8(6),
                    }
                }
            }
            FromGame::Fps(n) => {
                w.u8(FPS);
                w.u32(*n);
            }
            FromGame::Screenshot(ok) => {
                w.u8(SCREENSHOT);
                w.u8(*ok as u8);
            }
            FromGame::ScreenshotStart { width, height } => {
                w.u8(SCREENSHOT_START);
                w.u32(*width);
                w.u32(*height);
            }
            FromGame::ScreenshotChunk(bytes) => {
                w.u8(SCREENSHOT_CHUNK);
                w.bytes(bytes);
            }
            FromGame::ScreenshotEnd => {
                w.u8(SCREENSHOT_END);
            }
            FromGame::PublicShotStart{connection,chain,request,width,height}=>{
                w.u8(PUBLIC_SHOT_START);write_shot_ticket(&mut w,*connection,*chain,*request);
                w.u32(*width);w.u32(*height);
            }
            FromGame::PublicShotChunk{connection,chain,request,offset,bytes}=>{
                w.u8(PUBLIC_SHOT_CHUNK);write_shot_ticket(&mut w,*connection,*chain,*request);
                w.u32(*offset);w.bytes(bytes);
            }
            FromGame::PublicShotEnd{connection,chain,request,ok}=>{
                w.u8(PUBLIC_SHOT_END);write_shot_ticket(&mut w,*connection,*chain,*request);
                w.u8(*ok as u8);
            }
            FromGame::PublicShotReady{connection,chain}=>{
                w.u8(PUBLIC_SHOT_READY);w.u64(*connection);w.u64(*chain);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> io::Result<Self> {
        let mut r = R(b);
        Ok(match r.u8()? {
            HELLO => {
                let (token, pid, width, height) = (r.str()?, r.u32()?, r.u32()?, r.u32()?);
                if r.0 == VK_V2 {
                    FromGame::LayerHello {
                        token,
                        pid,
                        width,
                        height,
                    }
                } else {
                    FromGame::Hello {
                        token,
                        pid,
                        width,
                        height,
                    }
                }
            }
            RENDER_OFFER => {
                let m = FromGame::RenderOffer {
                    connection: r.nonzero()?,
                    chain: r.nonzero()?,
                    half_rate: r.bool()?,
                    pacing: r.bool()?,
                    tearing: r.bool()?,
                };
                r.end()?;
                m
            }
            HALF_RATE_READBACK => {
                if r.u8()? != 1 { return Err(bad()); }
                let (connection, chain) = (r.nonzero()?, r.nonzero()?);
                let ticket = if r.bool()? { Some(RenderTicket::read(&mut r)?) } else { None };
                let reason = HalfRateReason::read(r.u8()?)?;
                r.end()?;
                if ticket.is_some_and(|t| t.connection_generation != connection || t.chain_generation != chain)
                    || (reason.requires_ticket() && ticket.is_none()) { return Err(bad()); }
                FromGame::HalfRateReadback { connection, chain, ticket, reason }
            }
            RENDER_REPLY => {
                let t = RenderTicket::read(&mut r)?;
                let reply = match r.u8()? {
                    3 => {
                        let last_sequence = r.nonzero()?;
                        let count = r.u8()?;
                        if count == 0 || usize::from(count) > PRESENT_CAP
                            || last_sequence <= u64::from(count) { return Err(bad()); }
                        let mut intervals_us = [0; PRESENT_CAP];
                        for us in &mut intervals_us[..usize::from(count)] {
                            *us = r.u32()?;
                            if *us == 0 || *us >= PRESENT_TTL_US { return Err(bad()); }
                        }
                        RenderReply::PresentIntervals { last_sequence, count, intervals_us }
                    }
                    4 => RenderReply::TearingHintSent { submit_sequence: r.nonzero()?, allow: r.bool()? },
                    0 => RenderReply::Admission(
                        RenderLane::read(&mut r)?,
                        match r.u8()? {
                            0 => RenderAdmission::Armed,
                            1 => RenderAdmission::Rejected,
                            2 => RenderAdmission::NextLaunchRequired,
                            3 => RenderAdmission::Released,
                            _ => return Err(bad()),
                        },
                    ),
                    1 => {
                        let (
                            submit_sequence,
                            image_index,
                            fragment_width,
                            fragment_height,
                            covered_draws,
                        ) = (r.nonzero()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                        if !matches!((fragment_width, fragment_height), (2, 1) | (1, 2))
                            || covered_draws == 0
                        {
                            return Err(bad());
                        }
                        RenderReply::Shaded {
                            submit_sequence,
                            image_index,
                            fragment_width,
                            fragment_height,
                            covered_draws,
                        }
                    }
                    2 => {
                        let (present_sequence, target_fps, waited_ns, interval_ns, present_result) = (
                            r.nonzero()?,
                            r.u32()?,
                            r.nonzero()?,
                            r.nonzero()?,
                            r.u32()? as i32,
                        );
                        let call_duration_ns = r.u64()?;
                        let per_chain_result = if r.bool()? {
                            Some(r.u32()? as i32)
                        } else {
                            None
                        };
                        if !per_chain_result.is_none_or(|v| matches!(v, 0 | 1000001003))
                            || !matches!(present_result, 0 | 1000001003)
                            || target_fps == 0
                            || !supported_target(RenderLane::FramePacing, target_fps)
                        {
                            return Err(bad());
                        }
                        RenderReply::Paced {
                            present_sequence,
                            target_fps,
                            waited_ns,
                            interval_ns,
                            present_result,
                            call_duration_ns,
                            per_chain_result,
                        }
                    }
                    _ => return Err(bad()),
                };
                r.end()?;
                FromGame::RenderReply(t, reply)
            }

            RESIZE => FromGame::Resize { width: r.u32()?, height: r.u32()? },
            OPENED => FromGame::Opened(r.u8()? != 0),
            INPUT => {
                let modifiers = r.u8()?;
                let n = r.count(1)?;
                let mut events = Vec::with_capacity(n);
                for _ in 0..n {
                    events.push(match r.u8()? {
                        0 => Input::Move { x: r.f32()?, y: r.f32()? },
                        1 => Input::Button { button: r.u8()?, down: r.u8()? != 0, x: r.f32()?, y: r.f32()? },
                        2 => Input::Wheel { x: r.f32()?, y: r.f32()? },
                        3 => Input::Key { vk: r.u32()?, down: r.u8()? != 0, repeat: r.u8()? != 0 },
                        4 => Input::Text(r.str()?),
                        5 => Input::Paste(r.str()?),
                        6 => Input::Leave,
                        _ => return Err(bad()),
                    });
                }
                FromGame::Input { modifiers, events }
            }
            FPS => FromGame::Fps(r.u32()?),
            SCREENSHOT => FromGame::Screenshot(r.u8()? != 0),
            SCREENSHOT_START => {
                let width = r.u32()?;
                let height = r.u32()?;
                if width == 0 || height == 0 {
                    return Err(bad());
                }
                FromGame::ScreenshotStart { width, height }
            }
            SCREENSHOT_CHUNK => FromGame::ScreenshotChunk(r.bytes()?.to_vec()),
            SCREENSHOT_END => FromGame::ScreenshotEnd,
            PUBLIC_SHOT_START=>{
                shot_reply_bound(b)?;
                let (connection,chain,request)=read_shot_ticket(&mut r)?;
                let (width,height)=(r.u32()?,r.u32()?);
                r.end()?;
                if shot_rgb_size(width,height).is_none(){return Err(bad());}
                FromGame::PublicShotStart{connection,chain,request,width,height}
            }
            PUBLIC_SHOT_CHUNK=>{
                shot_reply_bound(b)?;
                let (connection,chain,request)=read_shot_ticket(&mut r)?;
                let offset=r.u32()?;
                let bytes=r.bytes()?;
                r.end()?;
                if !shot_chunk_valid(offset,bytes.len()){return Err(bad());}
                FromGame::PublicShotChunk{connection,chain,request,offset,bytes:bytes.to_vec()}
            }
            PUBLIC_SHOT_END=>{
                shot_reply_bound(b)?;
                let (connection,chain,request)=read_shot_ticket(&mut r)?;
                let ok=r.bool()?;r.end()?;
                FromGame::PublicShotEnd{connection,chain,request,ok}
            }
            PUBLIC_SHOT_READY=>{
                shot_reply_bound(b)?;
                let (connection,chain)=(r.nonzero()?,r.nonzero()?);r.end()?;
                FromGame::PublicShotReady{connection,chain}
            }
            _ => return Err(bad()),
        })
    }
}

fn write_frame(w:&mut W,pixels_per_point:f32,cursor:u8,set:&[TexSet],free:&[u64],meshes:&[Mesh]){
    w.f32(pixels_per_point);
    w.u8(cursor);
    w.u32(set.len() as u32);
    for t in set {
        w.u64(t.id);
        match t.pos {
            Some([x, y]) => {
                w.u8(1);
                w.u32(x);
                w.u32(y);
            }
            None => w.u8(0),
        }
        w.u32(t.size[0]);
        w.u32(t.size[1]);
        w.u8(t.linear as u8);
        w.bytes(&t.rgba);
    }
    w.u32(free.len() as u32);
    for f in free {
        w.u64(*f);
    }
    w.u32(meshes.len() as u32);
    for m in meshes {
        for c in m.clip {
            w.f32(c);
        }
        w.u64(m.texture);
        w.bytes(&m.vertices);
        w.u32(m.indices.len() as u32);
        for i in &m.indices {
            w.u32(*i);
        }
    }
}

fn read_frame(r:&mut R<'_>,strict:bool)->io::Result<(f32,u8,Vec<TexSet>,Vec<u64>,Vec<Mesh>)>{
    let pixels_per_point = r.f32()?;
    let cursor = r.u8()?;
    let n = r.count(8 + 1 + 8 + 1 + 4)?;
    if strict && n>PUBLIC_SHOT_MAX_TEXTURES{return Err(bad());}
    let mut set = Vec::with_capacity(n);
    for _ in 0..n {
        let id = r.u64()?;
        let has_pos=if strict{r.bool()?}else{r.u8()?!=0};
        if strict&&has_pos{return Err(bad());}
        let pos=if has_pos{Some([r.u32()?,r.u32()?])}else{None};
        let size = [r.u32()?, r.u32()?];
        let linear=if strict{r.bool()?}else{r.u8()?!=0};
        let rgba = r.bytes()?.to_vec();
        let expected = (size[0] as u64)
            .checked_mul(size[1] as u64)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(bad)?;
        if rgba.len() as u64 != expected {
            return Err(bad());
        }
        set.push(TexSet { id, pos, size, linear, rgba });
    }
    let n = r.count(8)?;
    if strict&&n>PUBLIC_SHOT_MAX_TEXTURES{return Err(bad());}
    let mut free = Vec::with_capacity(n);
    for _ in 0..n {
        free.push(r.u64()?);
    }
    let n = r.count(16 + 8 + 8)?;
    if strict&&n>PUBLIC_SHOT_MAX_MESHES{return Err(bad());}
    let mut meshes = Vec::with_capacity(n);
    for _ in 0..n {
        let clip = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        let texture = r.u64()?;
        let vertices = r.bytes()?.to_vec();
        if vertices.len() % VERTEX_SIZE != 0 {
            return Err(bad());
        }
        let k = r.count(4)?;
        let raw = r.take(k * 4)?;
        let indices = raw.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        meshes.push(Mesh { clip, texture, vertices, indices });
    }
    Ok((pixels_per_point,cursor,set,free,meshes))
}

// For the public shot there is one self-contained full namespace: no offset,
// old atlas, ambiguous texture definition, used-id Free or empty draw. Validate
// before allocation/encode and again on decode; ordinary Frame stays unchanged.
fn public_shot_frame_size(pixels_per_point:f32,cursor:u8,set:&[TexSet],free:&[u64],meshes:&[Mesh])->Option<usize>{
    use std::collections::HashSet;
    if !pixels_per_point.is_finite()||pixels_per_point<=0.0||cursor>self::cursor::NOT_ALLOWED
        ||set.is_empty()||set.len()>PUBLIC_SHOT_MAX_TEXTURES
        ||free.len()>PUBLIC_SHOT_MAX_TEXTURES||meshes.is_empty()||meshes.len()>PUBLIC_SHOT_MAX_MESHES{return None;}
    let mut total=42usize;
    let mut defined=HashSet::with_capacity(set.len());
    for t in set{
        if t.pos.is_some()||t.size.contains(&0)||!defined.insert(t.id){return None;}
        let rgba=(t.size[0] as usize).checked_mul(t.size[1] as usize)?.checked_mul(4)?;
        if rgba!=t.rgba.len(){return None;}
        total=total.checked_add(22)?.checked_add(rgba)?;
        if total>PUBLIC_SHOT_MAX_FRAME{return None;}
    }
    total=total.checked_add(free.len().checked_mul(8)?)?;
    let mut freed=HashSet::with_capacity(free.len());
    for id in free{
        if !defined.contains(id)||!freed.insert(*id){return None;}
    }
    for m in meshes{
        if !defined.contains(&m.texture)||freed.contains(&m.texture)
            ||!m.clip.iter().all(|v|v.is_finite())||m.clip[0]>=m.clip[2]||m.clip[1]>=m.clip[3]
            ||m.vertices.is_empty()||m.vertices.len()%VERTEX_SIZE!=0
            ||m.indices.is_empty()||m.indices.len()%3!=0{return None;}
        let count=m.vertices.len()/VERTEX_SIZE;
        if m.indices.iter().any(|i|*i as usize>=count){return None;}
        total=total.checked_add(32)?.checked_add(m.vertices.len())?.checked_add(m.indices.len().checked_mul(4)?)?;
        if total>PUBLIC_SHOT_MAX_FRAME{return None;}
        for vertex in m.vertices.chunks_exact(VERTEX_SIZE){
            if !vertex[..16].chunks_exact(4).all(|b|f32::from_le_bytes(b.try_into().unwrap()).is_finite()){return None;}
        }
        let point=|i:u32|{
            let v=&m.vertices[i as usize*VERTEX_SIZE..][..8];
            (f32::from_le_bytes(v[..4].try_into().unwrap()) as f64,f32::from_le_bytes(v[4..8].try_into().unwrap()) as f64)
        };
        if !m.indices.chunks_exact(3).any(|t|{
            let (a,b,c)=(point(t[0]),point(t[1]),point(t[2]));
            (b.0-a.0)*(c.1-a.1)-(b.1-a.1)*(c.0-a.0)!=0.0
        }){return None;}
    }
    Some(total)
}

impl ToGame {
    pub fn encode(&self) -> Vec<u8> {
        let capacity = match self {
            ToGame::Frame { set, free, meshes, .. } => {
                let textures: usize = set.iter().map(|t| 22 + 8 * usize::from(t.pos.is_some()) + t.rgba.len()).sum();
                let geometry: usize = meshes.iter().map(|m| 32 + m.vertices.len() + 4 * m.indices.len()).sum();
                18 + textures + free.len() * 8 + geometry
            }
            ToGame::PublicShotFrame{connection,chain,request,pixels_per_point,cursor,set,free,meshes}=>{
                if !shot_ticket(*connection,*chain,*request){return Vec::new();}
                let Some(n)=public_shot_frame_size(*pixels_per_point,*cursor,set,free,meshes)else{return Vec::new();};
                n
            }
            ToGame::SetOpen(_) => 2,
            ToGame::Config { .. } => 11,
            ToGame::TakeScreenshot => 1,
            ToGame::RenderChallenge { .. } => 13,
            ToGame::RenderWelcome(_) => 9,
            ToGame::RenderRequest { lane: RenderLane::PresentIntervals, .. } => 55,
            ToGame::RenderRequest { .. } => 46,
        };
        let mut w = W(Vec::with_capacity(capacity));
        match self {
            ToGame::Frame { pixels_per_point, cursor, set, free, meshes } => {
                w.u8(FRAME);
                write_frame(&mut w,*pixels_per_point,*cursor,set,free,meshes);
            }
            ToGame::PublicShotFrame{connection,chain,request,pixels_per_point,cursor,set,free,meshes}=>{
                w.u8(PUBLIC_SHOT_FRAME);write_shot_ticket(&mut w,*connection,*chain,*request);
                write_frame(&mut w,*pixels_per_point,*cursor,set,free,meshes);
            }
            ToGame::SetOpen(open) => {
                w.u8(SET_OPEN);
                w.u8(*open as u8);
            }
            ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk } => {
                w.u8(CONFIG);
                w.u8(*overlay_mods);
                w.u32(*overlay_vk);
                w.u8(*shot_mods);
                w.u32(*shot_vk);
            }
            ToGame::RenderChallenge {
                host_pid,
                connection,
            } => {
                w.u8(RENDER_CHALLENGE);
                w.u32(*host_pid);
                w.u64(*connection);
            }
            ToGame::RenderWelcome(c) => {
                w.u8(RENDER_WELCOME);
                w.u64(*c);
            }
            ToGame::RenderRequest { ticket, lane: RenderLane::PresentIntervals, target: 0 } => {
                // A v1 native peer reads both zero VKs and changes nothing.
                // No new reply can be sent without an explicit native-host probe.
                w.u8(CONFIG);
                w.u8(0); w.u32(0); w.u8(0); w.u32(0);
                w.0.extend_from_slice(PROBE_V1);
                ticket.write(&mut w);
            }
            ToGame::RenderRequest {
                ticket,
                lane,
                target,
            } => {
                w.u8(RENDER_REQUEST);
                ticket.write(&mut w);
                w.u8(*lane as u8);
                w.u32(*target);
            }
            ToGame::TakeScreenshot => {
                w.u8(TAKE_SCREENSHOT);
            }
        }
        w.0
    }

    pub fn decode(b: &[u8]) -> io::Result<Self> {
        let mut r = R(b);
        Ok(match r.u8()? {
            FRAME => {
                let (pixels_per_point,cursor,set,free,meshes)=read_frame(&mut r,false)?;
                ToGame::Frame { pixels_per_point, cursor, set, free, meshes }
            }
            PUBLIC_SHOT_FRAME=>{
                if b.len()>PUBLIC_SHOT_MAX_FRAME{return Err(bad());}
                let (connection,chain,request)=read_shot_ticket(&mut r)?;
                let (pixels_per_point,cursor,set,free,meshes)=read_frame(&mut r,true)?;
                r.end()?;
                if public_shot_frame_size(pixels_per_point,cursor,&set,&free,&meshes)!=Some(b.len()){return Err(bad());}
                ToGame::PublicShotFrame{connection,chain,request,pixels_per_point,cursor,set,free,meshes}
            }
            SET_OPEN => ToGame::SetOpen(r.u8()? != 0),
            CONFIG => {
                let (overlay_mods, overlay_vk, shot_mods, shot_vk) =
                    (r.u8()?, r.u32()?, r.u8()?, r.u32()?);
                if (overlay_mods, overlay_vk, shot_mods, shot_vk) == (0, 0, 0, 0)
                    && r.0.starts_with(PROBE_V1) {
                    r.take(PROBE_V1.len())?;
                    let ticket = RenderTicket::read(&mut r)?;
                    r.end()?;
                    ToGame::RenderRequest {ticket, lane: RenderLane::PresentIntervals, target: 0}
                } else { ToGame::Config { overlay_mods, overlay_vk, shot_mods, shot_vk } }
            }
            RENDER_CHALLENGE => {
                let host_pid = r.u32()?;
                let connection = r.nonzero()?;
                r.end()?;
                if host_pid == 0 {
                    return Err(bad());
                }
                ToGame::RenderChallenge {
                    host_pid,
                    connection,
                }
            }
            RENDER_WELCOME => {
                let c = r.nonzero()?;
                r.end()?;
                ToGame::RenderWelcome(c)
            }
            RENDER_REQUEST => {
                let ticket = RenderTicket::read(&mut r)?;
                let lane = RenderLane::read(&mut r)?;
                let target = r.u32()?;
                r.end()?;
                if !supported_target(lane, target) {
                    return Err(bad());
                }
                ToGame::RenderRequest {
                    ticket,
                    lane,
                    target,
                }
            }
            TAKE_SCREENSHOT => ToGame::TakeScreenshot,
            _ => return Err(bad()),
        })
    }
}

/// Write one message (length prefix + body).
pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    if body.is_empty()||body.len()>MAX_MESSAGE{return Err(bad());}
    let mut buf = Vec::with_capacity(body.len() + 4);
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(body);
    w.write_all(&buf)?;
    w.flush()
}

/// Read one message body.
pub fn read_message(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n == 0 || n > MAX_MESSAGE {
        return Err(bad());
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn public_fixture() -> (Vec<TexSet>,Vec<Mesh>) {
        // Synthetic RGBA and the three actual vertices of one triangle only.
        // Managed texture zero is a legitimate local texture id.
        let texture=TexSet{id:0,pos:None,size:[1,1],linear:true,rgba:vec![255;4]};
        let mut vertices=Vec::new();
        for [x,y] in [[1.0f32,1.0],[5.0,1.0],[1.0,5.0]] {
            for f in [x,y,0.0,0.0] {vertices.extend_from_slice(&f.to_le_bytes());}
            vertices.extend_from_slice(&[255;4]);
        }
        (vec![texture],vec![Mesh{clip:[0.0,0.0,10.0,10.0],texture:0,vertices,indices:vec![0,1,2]}])
    }
    fn raw_public(connection:u64,chain:u64,request:u64,ppp:f32,cursor:u8,
        set:&[TexSet],free:&[u64],meshes:&[Mesh])->Vec<u8>{
        let mut w=W(vec![19]);write_shot_ticket(&mut w,connection,chain,request);
        write_frame(&mut w,ppp,cursor,set,free,meshes);w.0
    }

    #[test]
    fn public_shot_config_extension_strict_and_old_hotkeys_unchanged(){
        let cfg=ToGame::Config{overlay_mods:MOD_SHIFT,overlay_vk:9,shot_mods:MOD_CTRL,shot_vk:0x7b};
        let base=cfg.encode();
        assert_eq!(base.len(),11);
        assert!(public_shot_config(&base).is_none());
        for request in [0,7,u64::MAX]{
            let b=encode_public_shot_config(&base,19,3,request).unwrap();
            assert_eq!(b.len(),39);assert_eq!(&b[..11],&base);
            assert_eq!(&b[11..15],b"APS\x01");
            assert_eq!(public_shot_config(&b),Some((19,3,request)));
            assert_eq!(ToGame::decode(&b).unwrap(),cfg);
            for cut in 0..b.len(){assert!(public_shot_config(&b[..cut]).is_none());}
            let mut tail=b.clone();tail.push(0);assert!(public_shot_config(&tail).is_none());
            let mut version=b.clone();version[14]=2;assert!(public_shot_config(&version).is_none());
            for start in [15,23]{
                let mut zero=b.clone();zero[start..start+8].fill(0);assert!(public_shot_config(&zero).is_none());
            }
        }
        assert!(encode_public_shot_config(&base,0,3,0).is_none());
        assert!(encode_public_shot_config(&base,19,0,0).is_none());
        let zeros=ToGame::Config{overlay_mods:0,overlay_vk:0,shot_mods:0,shot_vk:0}.encode();
        assert!(encode_public_shot_config(&zeros,19,3,0).is_none());
        let mut spoof=zeros.clone();spoof.extend_from_slice(PUBLIC_SHOT_CONFIG_V1);
        spoof.extend_from_slice(&19u64.to_le_bytes());spoof.extend_from_slice(&3u64.to_le_bytes());spoof.extend_from_slice(&0u64.to_le_bytes());
        assert!(public_shot_config(&spoof).is_none());
        let ticket=RenderTicket{connection_generation:1,launch_generation:2,output_generation:3,chain_generation:4,request_id:5};
        let probe=ToGame::RenderRequest{ticket,lane:RenderLane::PresentIntervals,target:0};
        assert!(public_shot_config(&probe.encode()).is_none());
        assert_eq!(ToGame::decode(&probe.encode()).unwrap(),probe);
    }

    #[test]
    fn public_shot_frame_roundtrip_is_separate_and_legacy_payload_is_unchanged(){
        let(set,meshes)=public_fixture();
        let frame=ToGame::PublicShotFrame{connection:3,chain:4,request:5,pixels_per_point:1.5,
            cursor:0,set:set.clone(),free:vec![],meshes:meshes.clone()};
        let legacy=ToGame::Frame{pixels_per_point:1.5,cursor:0,set,free:vec![],meshes};
        let b=frame.encode();let old=legacy.encode();
        assert_eq!(b[0],19);
        assert_eq!(old[0],10);
        assert_eq!(&b[25..],&old[1..]);
        assert_eq!(ToGame::decode(&b).unwrap(),frame);
        assert_eq!(ToGame::decode(&old).unwrap(),legacy);
        assert!(is_managed_to_game(19));
        for kind in [1,6,7,8,9,10,11,12,13,20,21,22,23] {assert!(!is_managed_to_game(kind));}
        assert_eq!(ToGame::TakeScreenshot.encode(),vec![13]);
        assert_eq!(ToGame::SetOpen(true).encode(),vec![11,1]);
        assert_eq!(FromGame::Screenshot(true).encode(),vec![6,1]);
        assert_eq!(FromGame::ScreenshotEnd.encode(),vec![9]);
        assert_eq!(FromGame::ScreenshotStart{width:1,height:2}.encode(),vec![7,1,0,0,0,2,0,0,0]);
        assert_eq!(FromGame::ScreenshotChunk(vec![7]).encode(),vec![8,1,0,0,0,7]);
        let empty=ToGame::Frame{pixels_per_point:1.0,cursor:0,set:vec![],free:vec![],meshes:vec![]};
        assert_eq!(empty.encode(),vec![10,0,0,128,63,0,0,0,0,0,0,0,0,0,0,0,0,0]);
        for n in 0..b.len(){assert!(ToGame::decode(&b[..n]).is_err(),"truncation {n}");}
        let mut tail=b.clone();tail.push(0);assert!(ToGame::decode(&tail).is_err());
        for start in [1,9,17] {
            let mut invalid=b.clone();invalid[start..start+8].fill(0);
            assert!(ToGame::decode(&invalid).is_err());
        }
        // Strict bool encoding for public textures only; legacy still tolerates
        // its historical nonzero linear flag.
        let mut invalid=b.clone();invalid[51]=2;assert!(ToGame::decode(&invalid).is_err());
        let mut old_flag=old.clone();old_flag[27]=2;assert_eq!(ToGame::decode(&old_flag).unwrap(),legacy);
        let mut oversized_count=b.clone();oversized_count[30..34].fill(255);
        assert!(ToGame::decode(&oversized_count).is_err());
    }

    #[test]
    fn public_shot_frame_requires_one_current_full_texture_namespace_and_draw(){
        let(set,meshes)=public_fixture();
        let invalid=|s:&[TexSet],f:&[u64],m:&[Mesh]| {
            // Bypass typed validation, exercise the actual untrusted decoder.
            assert!(ToGame::decode(&raw_public(3,4,5,1.0,0,s,f,m)).is_err());
            assert!(ToGame::PublicShotFrame{connection:3,chain:4,request:5,pixels_per_point:1.0,
                cursor:0,set:s.to_vec(),free:f.to_vec(),meshes:m.to_vec()}.encode().is_empty());
        };
        invalid(&[],&[],&meshes); // no old atlas/cache fallback
        invalid(&[set[0].clone(),set[0].clone()],&[],&meshes);
        let mut patch=set.clone();patch[0].pos=Some([0,0]);invalid(&patch,&[],&meshes);
        let mut bad_size=set.clone();bad_size[0].size=[u32::MAX,u32::MAX];invalid(&bad_size,&[],&meshes);
        let mut missing=set.clone();missing[0].rgba.pop();invalid(&missing,&[],&meshes);
        invalid(&set,&[0],&meshes); // used-id Free
        invalid(&set,&[1],&meshes); // not defined on this ticket
        invalid(&set,&[],&[]);
        let mut bad_mesh=meshes.clone();bad_mesh[0].texture=1;invalid(&set,&[],&bad_mesh);
        let mut bad_mesh=meshes.clone();bad_mesh[0].indices=vec![0,1,3];invalid(&set,&[],&bad_mesh);
        let mut bad_mesh=meshes.clone();bad_mesh[0].indices=vec![0,1,1];invalid(&set,&[],&bad_mesh);
        let mut bad_mesh=meshes.clone();bad_mesh[0].vertices[..4].copy_from_slice(&f32::NAN.to_le_bytes());invalid(&set,&[],&bad_mesh);
        let mut bad_mesh=meshes.clone();bad_mesh[0].clip=[0.0,0.0,0.0,4.0];invalid(&set,&[],&bad_mesh);
        assert!(ToGame::decode(&raw_public(3,4,5,f32::INFINITY,0,&set,&[],&meshes)).is_err());
        assert!(ToGame::decode(&raw_public(3,4,5,1.0,255,&set,&[],&meshes)).is_err());
        // A second, unused, fully defined texture may be retired; ordinary
        // legacy frames still support their delta/empty draw semantics.
        let mut complete=set.clone();let mut other=set[0].clone();other.id=7;complete.push(other);
        assert!(ToGame::decode(&raw_public(3,4,5,1.0,0,&complete,&[7],&meshes)).is_ok());
        invalid(&complete,&[7,7],&meshes);
        let old=ToGame::Frame{pixels_per_point:1.0,cursor:0,set:patch,free:vec![0],meshes:vec![]};
        assert_eq!(ToGame::decode(&old.encode()).unwrap(),old);
    }

    #[test]
    fn public_shot_replies_are_strict_bounded_and_never_legacy(){
        let max=PUBLIC_SHOT_MAX_CHUNK_BYTES;
        for (message,kind) in [
            (FromGame::PublicShotStart{connection:1,chain:2,request:3,width:3840,height:2160},20),
            (FromGame::PublicShotChunk{connection:1,chain:2,request:3,offset:(PUBLIC_SHOT_MAX_RGB-max) as u32,bytes:vec![0;max]},21),
            (FromGame::PublicShotEnd{connection:1,chain:2,request:3,ok:false},22),
            (FromGame::PublicShotEnd{connection:1,chain:2,request:3,ok:true},22),
            (FromGame::PublicShotReady{connection:1,chain:2},23),
        ] {
            let b=message.encode();
            assert_eq!(b[0],kind);
            assert!(b.len()+4<65536);
            assert_eq!(FromGame::decode(&b).unwrap(),message);
            assert!(FromGame::decode(&b[..b.len()-1]).is_err());
            let mut tail=b.clone();tail.push(0);assert!(FromGame::decode(&tail).is_err());
            for start in if kind==23{vec![1,9]}else{vec![1,9,17]}{
                let mut zero=b.clone();zero[start..start+8].fill(0);assert!(FromGame::decode(&zero).is_err());
            }
        }
        for (width,height) in [(0,1),(1,0),(3841,2160),(3840,2161),(u32::MAX,u32::MAX)]{
            let msg=FromGame::PublicShotStart{connection:1,chain:2,request:3,width,height};
            assert!(msg.encode().is_empty());
            let mut w=W(vec![20]);write_shot_ticket(&mut w,1,2,3);w.u32(width);w.u32(height);
            assert!(FromGame::decode(&w.0).is_err());
        }
        for (offset,len) in [(0,0),(0,max+1),(PUBLIC_SHOT_MAX_RGB as u32,1),(u32::MAX,4)]{
            let bytes=vec![0;len];
            assert!(FromGame::PublicShotChunk{connection:1,chain:2,request:3,offset,bytes:bytes.clone()}.encode().is_empty());
            let mut w=W(vec![21]);write_shot_ticket(&mut w,1,2,3);w.u32(offset);w.bytes(&bytes);
            assert!(FromGame::decode(&w.0).is_err());
        }
        let mut bad_end=FromGame::PublicShotEnd{connection:1,chain:2,request:3,ok:true}.encode();
        *bad_end.last_mut().unwrap()=2;assert!(FromGame::decode(&bad_end).is_err());
        let mut buffered=Vec::new();
        assert!(write_message(&mut buffered,&[]).is_err());assert!(buffered.is_empty());
        let good=FromGame::PublicShotReady{connection:1,chain:2}.encode();
        write_message(&mut buffered,&good).unwrap();
        assert_eq!(read_message(&mut buffered.as_slice()).unwrap(),good);
    }

    #[test]
    fn uiw35_present_extension_is_optional_bounded_and_keeps_legacy_fps() {
        use super::*;
        let t = RenderTicket { connection_generation: 1, launch_generation: 2,
            output_generation: 3, chain_generation: 4, request_id: 5 };
        let q = ToGame::RenderRequest { ticket: t, lane: RenderLane::PresentIntervals, target: 0 };
        let b = q.encode();
        assert_eq!(&b[..11], &[CONFIG,0,0,0,0,0,0,0,0,0,0]); // v1 native VK 0 = unchanged.
        assert_eq!(ToGame::decode(&b).unwrap(), q);
        assert!(ToGame::decode(&b[..b.len()-1]).is_err());
        assert_eq!(FromGame::Fps(60).encode(), [5,60,0,0,0]);
        let mut d = [0; PRESENT_CAP]; d[..3].copy_from_slice(&[8_000,24_000,64_000]);
        let reply = FromGame::RenderReply(t, RenderReply::PresentIntervals {
            last_sequence: 10, count: 3, intervals_us: d });
        let good = reply.encode(); assert_eq!(FromGame::decode(&good).unwrap(), reply);
        let mut bad_count = good.clone(); bad_count[50] = (PRESENT_CAP + 1) as u8;
        assert!(FromGame::decode(&bad_count).is_err());
        let mut zero = good.clone(); zero[51..55].fill(0);
        assert!(FromGame::decode(&zero).is_err());
        assert!(FromGame::decode(&good[..good.len()-1]).is_err());
    }
    #[test]
    fn w52_half_rate_observer_is_opt_in_and_strictly_scoped() {
        let cfg = half_rate_observer_config(7);
        assert_eq!(half_rate_observer_opt_in(&cfg), Some(7));
        assert!(matches!(ToGame::decode(&cfg).unwrap(), ToGame::Config {
            overlay_vk: 0, shot_vk: 0, .. }));
        for i in [1, 11, 14] {
            let mut wrong = cfg.clone(); wrong[i] ^= 1;
            assert!(half_rate_observer_opt_in(&wrong).is_none());
        }
        let t = RenderTicket { connection_generation: 7, launch_generation: 8,
            output_generation: 9, chain_generation: 10, request_id: 11 };
        let message = FromGame::HalfRateReadback { connection: 7, chain: 10,
            ticket: Some(t), reason: HalfRateReason::VariantFailed };
        let body = message.encode();
        assert_eq!(FromGame::decode(&body).unwrap(), message);
        for i in 0..body.len() { assert!(FromGame::decode(&body[..i]).is_err()); }
        let mut wrong = body.clone(); wrong[1] = 2;
        assert!(FromGame::decode(&wrong).is_err());
        let mut wrong = body.clone(); wrong.push(0);
        assert!(FromGame::decode(&wrong).is_err());
        let invalid = FromGame::HalfRateReadback { connection: 7, chain: 11,
            ticket: Some(t), reason: HalfRateReason::VariantFailed };
        assert!(FromGame::decode(&invalid.encode()).is_err());
        let invalid = FromGame::HalfRateReadback { connection: 7, chain: 10,
            ticket: None, reason: HalfRateReason::WaitingForSubmit };
        assert!(FromGame::decode(&invalid.encode()).is_err());
    }

    #[test]
    fn versioned_layer_preserves_legacy_hello_and_never_upgrades_unknown_versions() {
        use super::*;
        let legacy = FromGame::Hello {
            token: "fixture".into(),
            pid: 17,
            width: 32,
            height: 32,
        };
        let new = FromGame::LayerHello {
            token: "fixture".into(),
            pid: 17,
            width: 32,
            height: 32,
        };
        let mut body = new.encode();
        assert_eq!(body[..body.len() - 4], legacy.encode());
        assert_eq!(FromGame::decode(&body).unwrap(), new);
        *body.last_mut().unwrap() = 1; // v1 cannot negotiate v2 request/reply layouts
        assert_eq!(FromGame::decode(&body).unwrap(), legacy);
        *body.last_mut().unwrap() = 3;
        assert_eq!(FromGame::decode(&body).unwrap(), legacy);
        assert_eq!(FromGame::Fps(50).encode(), [5, 50, 0, 0, 0]);
    }
    #[test]
    fn strict_native_protocol_refuses_unscoped_or_incomplete_proof() {
        use super::*;
        let t = RenderTicket {
            connection_generation: 5,
            launch_generation: 7,
            output_generation: 11,
            chain_generation: 13,
            request_id: 17,
        };
        for (lane, target) in [
            (RenderLane::HalfRate, 1),
            (RenderLane::FramePacing, 0),
            (RenderLane::FramePacing, 45),
            (RenderLane::WaylandTearing, 0),
            (RenderLane::WaylandTearing, 1),
        ] {
            let m = ToGame::RenderRequest {
                ticket: t,
                lane,
                target,
            };
            assert_eq!(ToGame::decode(&m.encode()).unwrap(), m);
            let mut trailing = m.encode();
            trailing.push(0);
            assert!(ToGame::decode(&trailing).is_err());
        }
        for t in [
            RenderTicket { request_id: 0, ..t },
            RenderTicket {
                chain_generation: 0,
                ..t
            },
            RenderTicket {
                launch_generation: 0,
                ..t
            },
        ] {
            assert!(
                ToGame::decode(
                    &ToGame::RenderRequest {
                        ticket: t,
                        lane: RenderLane::HalfRate,
                        target: 1
                    }
                    .encode()
                )
                .is_err()
            );
        }
        assert!(
            ToGame::decode(
                &ToGame::RenderRequest {
                    ticket: t,
                    lane: RenderLane::FramePacing,
                    target: 121
                }
                .encode()
            )
            .is_err()
        );
        let hint = |seq, allow| FromGame::RenderReply(t, RenderReply::TearingHintSent { submit_sequence: seq, allow });
        for allow in [false, true] {
            let m = hint(17, allow);
            assert_eq!(FromGame::decode(&m.encode()).unwrap(), m);
        }
        assert!(FromGame::decode(&hint(0, true).encode()).is_err());
        let mut malformed = hint(17, true).encode();
        *malformed.last_mut().unwrap() = 2;
        assert!(FromGame::decode(&malformed).is_err());
        let mut unknown = ToGame::RenderRequest {ticket:t,lane:RenderLane::WaylandTearing,target:1}.encode();
        unknown[41] = 99;
        assert!(ToGame::decode(&unknown).is_err());
        let invalid = ToGame::RenderRequest {ticket:t,lane:RenderLane::WaylandTearing,target:2};
        assert!(ToGame::decode(&invalid.encode()).is_err());
        let shaded = |count| {
            FromGame::RenderReply(
                t,
                RenderReply::Shaded {
                    submit_sequence: 1,
                    image_index: 0,
                    fragment_width: 2,
                    fragment_height: 1,
                    covered_draws: count,
                },
            )
        };
        let paced = |result, waited| {
            FromGame::RenderReply(
                t,
                RenderReply::Paced {
                    present_sequence: 2,
                    target_fps: 30,
                    waited_ns: waited,
                    interval_ns: 33_333_333,
                    present_result: result,
                    call_duration_ns: 9,
                    per_chain_result: None,
                },
            )
        };
        assert_eq!(FromGame::decode(&shaded(4).encode()).unwrap(), shaded(4));
        assert_eq!(
            FromGame::decode(&paced(0, 100).encode()).unwrap(),
            paced(0, 100)
        );
        for m in [shaded(0), paced(-4, 100), paced(0, 0)] {
            assert!(FromGame::decode(&m.encode()).is_err());
        }
        let bad_chain = FromGame::RenderReply(
            t,
            RenderReply::Paced {
                present_sequence: 4,
                target_fps: 45,
                waited_ns: 1,
                interval_ns: 22_222_222,
                call_duration_ns: 10,
                present_result: 0,
                per_chain_result: Some(-4),
            },
        );
        assert!(FromGame::decode(&bad_chain.encode()).is_err());
        let challenge = ToGame::RenderChallenge {
            host_pid: 17,
            connection: 19,
        };
        assert_eq!(ToGame::decode(&challenge.encode()).unwrap(), challenge);
        assert!(
            ToGame::decode(
                &ToGame::RenderChallenge {
                    host_pid: 0,
                    connection: 19
                }
                .encode()
            )
            .is_err()
        );
        let mut unknown = shaded(1).encode();
        unknown.pop();
        assert!(FromGame::decode(&unknown).is_err());
    }

    #[test]
    fn overlay_address_under_proton() {
        assert_eq!(super::pipe_name(r"\\.\pipe\steaminrust-1-ab"), r"\\.\pipe\steaminrust-1-ab-overlay");
        assert_eq!(super::pipe_name("tcp:127.0.0.1:4000/4001"), "tcp:127.0.0.1:4001");
        assert_eq!(super::ipc_addr("127.0.0.1:4000/4001"), "127.0.0.1:4000");
        assert_eq!(super::ipc_addr("127.0.0.1:4000"), "127.0.0.1:4000");
    }

    use super::*;

    #[test]
    fn round_trips() {
        let msgs = [
            FromGame::Hello { token: "abc".into(), pid: 7, width: 1920, height: 1080 },
            FromGame::Resize { width: 1, height: 2 },
            FromGame::Opened(true),
            FromGame::Fps(144),
            FromGame::Screenshot(true),
            FromGame::ScreenshotStart { width: 2, height: 1 },
            FromGame::ScreenshotChunk(vec![1, 2, 3, 4, 5, 6]),
            FromGame::ScreenshotEnd,
            FromGame::Input {
                modifiers: MOD_SHIFT | MOD_CTRL,
                events: vec![
                    Input::Move { x: 1.5, y: 2.5 },
                    Input::Button { button: 1, down: true, x: 3.0, y: 4.0 },
                    Input::Wheel { x: 0.0, y: -1.0 },
                    Input::Key { vk: 0x41, down: false, repeat: true },
                    Input::Text("привет".into()),
                    Input::Paste("x".into()),
                    Input::Leave,
                ],
            },
        ];
        for m in msgs {
            assert_eq!(FromGame::decode(&m.encode()).unwrap(), m);
        }
        let frame = ToGame::Frame {
            pixels_per_point: 1.25,
            cursor: cursor::TEXT,
            set: vec![TexSet { id: 3, pos: Some([4, 5]), size: [1, 2], linear: true, rgba: vec![1; 8] }],
            free: vec![9],
            meshes: vec![Mesh { clip: [0.0, 0.0, 10.0, 10.0], texture: 3, vertices: vec![0; VERTEX_SIZE * 3], indices: vec![0, 1, 2] }],
        };
        assert_eq!(ToGame::decode(&frame.encode()).unwrap(), frame);
        assert_eq!(ToGame::decode(&ToGame::SetOpen(false).encode()).unwrap(), ToGame::SetOpen(false));
        let cfg = ToGame::Config { overlay_mods: MOD_SHIFT, overlay_vk: 0x09, shot_mods: 0, shot_vk: 0x7B };
        assert_eq!(ToGame::decode(&cfg.encode()).unwrap(), cfg);
        assert_eq!(ToGame::decode(&ToGame::TakeScreenshot.encode()).unwrap(), ToGame::TakeScreenshot);
        let mut pipe = Vec::new();
        write_message(&mut pipe, &frame.encode()).unwrap();
        assert_eq!(ToGame::decode(&read_message(&mut &pipe[..]).unwrap()).unwrap(), frame);
    }

    #[test]
    fn rejects_garbage() {
        assert!(ToGame::decode(&[FRAME, 0, 0]).is_err());
        assert!(FromGame::decode(&[INPUT, 0, 255, 255, 255, 255]).is_err());
        assert!(FromGame::decode(&[SCREENSHOT_START, 0, 0, 0, 0, 10, 0, 0, 0]).is_err());
        assert!(read_message(&mut &[0u8, 0, 0, 0][..]).is_err());
    }
}
