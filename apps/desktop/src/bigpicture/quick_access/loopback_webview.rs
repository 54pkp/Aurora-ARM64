//! Sandboxed embedded WebView for approved local loopback management UIs
//! (`P01a.06`, e.g. Decky Clash `yacd` at `http://127.0.0.1:9090/ui/yacd/...`).
//!
//! Security boundaries (defense-in-depth):
//! - Strictly accepts only `http://` loopback targets (`127.0.0.1`, `localhost`,
//!   `[::1]`) on unprivileged ports `>= 1024`, explicitly rejecting Decky Loader
//!   (`1337`), Wine Cellar (`8887`), Aurora single-instance (`47630`), NPU paths,
//!   userinfo, path traversal, `file://`, and all LAN/public origins.
//! - Runs in a dedicated `bwrap --unshare-all --clearenv --die-with-parent`
//!   sandbox with ZERO network namespace sharing, ZERO Decky document token,
//!   ZERO `window.AuroraDecky` / `script-message-handler` bridge, and an
//!   ephemeral WebKit `NetworkSession`.
//! - Reaches ONLY the single validated host loopback `(host, port)` through a
//!   host-owned private Unix domain socket tunnel; the sandbox never selects
//!   the upstream host or port.
//! - Pressing `B` (or clicking the native Back button) tears down the child
//!   process, tunnel, and temp directory immediately and returns cleanly to QAM.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use super::super::{focus::Dir, input::Press, paint};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, Event, Id, InputState, Order, PointerButton, Pos2,
    Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, TouchPhase, pos2, vec2,
};
use i18n::{Lang, t};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::mpsc};
use ui::{Theme, icons, widgets as w};

/// Lowest port permitted for embedded loopback management UIs.
pub(crate) const MIN_LOOPBACK_PORT: u16 = 1024;
/// Maximum permitted URL byte length.
pub(crate) const MAX_URL_LEN: usize = 2048;
/// Loopback ports reserved by internal local services and permanently blocked:
/// - `1337`: Decky Loader WebSocket/HTTP API
/// - `8887`: Wine Cellar local backend
/// - `47630`: Aurora single-instance `steam://` forwarder (`links.rs`)
pub(crate) const FORBIDDEN_LOOPBACK_PORTS: &[u16] = &[1337, 8887, 47630];

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const BLOCKED_BANNER_DURATION: Duration = Duration::from_secs(4);
const TOUCH_SLOP: i32 = 8;
const MAX_TOUCH_STARTS: usize = 4;

/// Canonical loopback host kind for an approved local Web UI target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LoopbackHost {
    Ipv4,
    Ipv6,
    Localhost,
}

impl LoopbackHost {
    pub(crate) const fn canonical_str(self) -> &'static str {
        match self {
            Self::Ipv4 => "127.0.0.1",
            Self::Ipv6 => "[::1]",
            Self::Localhost => "localhost",
        }
    }
}

/// Reason a candidate URL was rejected by the loopback WebView policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoopbackReject {
    InvalidFormat,
    ForbiddenPath,
    UnsupportedScheme,
    UserInfoNotAllowed,
    NonLoopbackOrMissingPort,
    ForbiddenPort,
    PathTraversal,
}

/// Validated, fail-closed loopback HTTP UI target.
///
/// The raw URL may contain a local panel secret in its query or fragment (for
/// example `yacd`'s `?hostname=127.0.0.1&port=9090&secret=...`). `Debug` and
/// [`Self::redacted_display`] strip all query/fragment components so secrets
/// never appear in UI chrome, screenshots, telemetry, or logs.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LoopbackTarget {
    url: String,
    host: LoopbackHost,
    port: u16,
    redacted_display: String,
}

impl fmt::Debug for LoopbackTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopbackTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("display", &self.redacted_display)
            .finish()
    }
}

impl LoopbackTarget {
    /// Parse and validate an `http://` loopback management panel URL.
    pub(crate) fn parse(raw: &str) -> Result<Self, LoopbackReject> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_URL_LEN
            || trimmed.chars().any(char::is_control)
            || trimmed.contains('\\')
        {
            return Err(LoopbackReject::InvalidFormat);
        }
        let lower_full = trimmed.to_ascii_lowercase();
        if lower_full.contains("/run/vela-npu") || lower_full.contains("%2frun%2fvela-npu") {
            return Err(LoopbackReject::ForbiddenPath);
        }
        let Some(rest) = trimmed.strip_prefix("http://") else {
            return Err(LoopbackReject::UnsupportedScheme);
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        if authority.is_empty() {
            return Err(LoopbackReject::InvalidFormat);
        }
        if authority.contains('@') {
            return Err(LoopbackReject::UserInfoNotAllowed);
        }
        let path_and_more = &rest[end..];
        let path = path_and_more.split(['?', '#']).next().unwrap_or("");
        if has_traversal_segment(path) {
            return Err(LoopbackReject::PathTraversal);
        }

        let lower_auth = authority.to_ascii_lowercase();
        let (host, port) = if let Some(after) = lower_auth.strip_prefix("[::1]") {
            let Some(p) = after.strip_prefix(':').and_then(|s| s.parse::<u16>().ok()) else {
                return Err(LoopbackReject::NonLoopbackOrMissingPort);
            };
            (LoopbackHost::Ipv6, p)
        } else if let Some((h, p)) = lower_auth.rsplit_once(':') {
            let Ok(port) = p.parse::<u16>() else {
                return Err(LoopbackReject::NonLoopbackOrMissingPort);
            };
            let host = match h {
                "127.0.0.1" => LoopbackHost::Ipv4,
                "localhost" => LoopbackHost::Localhost,
                _ => return Err(LoopbackReject::NonLoopbackOrMissingPort),
            };
            (host, port)
        } else {
            return Err(LoopbackReject::NonLoopbackOrMissingPort);
        };

        if port < MIN_LOOPBACK_PORT || FORBIDDEN_LOOPBACK_PORTS.contains(&port) {
            return Err(LoopbackReject::ForbiddenPort);
        }

        // Cross-check with `reqwest::Url` so there is no parser differential
        // between our authority/path checks and the WebKit URL parser.
        let parsed = reqwest::Url::parse(trimmed).map_err(|_| LoopbackReject::InvalidFormat)?;
        if parsed.scheme() != "http" {
            return Err(LoopbackReject::UnsupportedScheme);
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(LoopbackReject::UserInfoNotAllowed);
        }
        if parsed.port() != Some(port) || parsed.host_str() != Some(host.canonical_str()) {
            return Err(LoopbackReject::NonLoopbackOrMissingPort);
        }
        if has_traversal_segment(parsed.path()) {
            return Err(LoopbackReject::PathTraversal);
        }

        let redacted_display = format_redacted_display(host, port, parsed.path());
        Ok(Self {
            url: trimmed.to_owned(),
            host,
            port,
            redacted_display,
        })
    }

    pub(crate) fn as_url(&self) -> &str {
        &self.url
    }

    #[allow(dead_code)]
    pub(crate) const fn host(&self) -> LoopbackHost {
        self.host
    }

    pub(crate) const fn port(&self) -> u16 {
        self.port
    }

    /// Safe header display label with query and fragment completely stripped.
    pub(crate) fn redacted_display(&self) -> &str {
        &self.redacted_display
    }

    /// Fixed host loopback socket addresses that the Unix-socket tunnel may dial.
    pub(crate) fn connect_addrs(&self) -> Vec<SocketAddr> {
        let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port);
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), self.port);
        match self.host {
            LoopbackHost::Ipv4 => vec![v4],
            LoopbackHost::Ipv6 => vec![v6],
            LoopbackHost::Localhost => vec![v4, v6],
        }
    }

    /// Choose a sandbox-internal Broadway display index whose port (`8080 + N`)
    /// never collides with the tunneled loopback port on sandbox `lo`.
    pub(crate) const fn broadway_display(&self) -> u16 {
        if self.port == 8089 { 10 } else { 9 }
    }

    /// Whether an in-view navigation candidate stays within this target's
    /// approved loopback port and safety policy.
    #[allow(dead_code)]
    pub(crate) fn allows_navigation(&self, candidate: &str) -> bool {
        Self::parse(candidate).is_ok_and(|next| next.port == self.port)
    }
}

fn has_traversal_segment(path: &str) -> bool {
    path.split('/').any(|seg| {
        let lower = seg.to_ascii_lowercase();
        matches!(lower.as_str(), ".." | "%2e%2e" | "%2e." | ".%2e")
    })
}

fn format_redacted_display(host: LoopbackHost, port: u16, path: &str) -> String {
    let clean_path: String = path
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .collect();
    let suffix = if clean_path.is_empty() { "/" } else { clean_path.as_str() };
    let full = format!("{}:{port}{suffix}", host.canonical_str());
    const MAX_CHARS: usize = 96;
    if full.chars().count() <= MAX_CHARS {
        full
    } else {
        let mut out: String = full.chars().take(MAX_CHARS - 1).collect();
        out.push('…');
        out
    }
}

/// Compute a crisp CSS pixel size for the embedded loopback WebView below its
/// native header bar.
pub(crate) fn viewport_size(screen: Rect, scale: f32) -> [u32; 2] {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.75, 2.0)
    } else {
        1.0
    };
    let header_h = 52.0 * s;
    let pad = 24.0 * s;
    let avail_w = if screen.width().is_finite() && screen.width() > 0.0 {
        (screen.width() - pad) / s
    } else {
        1200.0
    };
    let avail_h = if screen.height().is_finite() && screen.height() > 0.0 {
        (screen.height() - header_h - pad) / s
    } else {
        640.0
    };
    [
        avail_w.clamp(codec::MIN_WIDTH as f32, 1280.0).round() as u32,
        avail_h.clamp(codec::MIN_HEIGHT as f32, 960.0).round() as u32,
    ]
}

/// Terminal or recoverable failure state of the embedded loopback viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewerError {
    #[cfg(not(target_os = "linux"))]
    Unsupported,
    Unavailable,
    LoadFailed,
    Command,
    Protocol,
    Frame,
    Timeout,
    Exited,
    Cancelled,
}

impl ViewerError {
    pub(crate) const fn is_retryable(self) -> bool {
        match self {
            #[cfg(not(target_os = "linux"))]
            Self::Unsupported => false,
            Self::Cancelled => false,
            Self::Unavailable
            | Self::LoadFailed
            | Self::Command
            | Self::Protocol
            | Self::Frame
            | Self::Timeout
            | Self::Exited => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewerEvent {
    State {
        loading: bool,
        can_back: bool,
        can_forward: bool,
    },
    BlockedNavigation,
    LoadFailed,
    Failure(ViewerError),
}

/// Outcome of routing a Big Picture controller/keyboard [`Press`] while the
/// loopback WebView overlay is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoopbackInputResult {
    /// Handled (or absorbed) by the loopback WebView; do not leak to QAM/plugin.
    Consumed,
    /// User pressed `B`: close the loopback WebView and return cleanly to QAM.
    Close,
    /// Pass through (only `Press::QuickAccess` so QAM can close cleanly).
    PassThrough,
}

/// UI action returned by [`LoopbackWebView::show`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoopbackAction {
    None,
    Close,
}

pub(crate) mod codec {
    use super::{LoopbackTarget, Value, ViewerError, json};
    use image::{ColorType, ImageDecoder, codecs::png::PngDecoder};
    use std::io::{self, Cursor};

    pub(crate) const MIN_WIDTH: usize = 320;
    pub(crate) const MAX_WIDTH: usize = 1920;
    pub(crate) const MIN_HEIGHT: usize = 200;
    pub(crate) const MAX_HEIGHT: usize = 1200;
    pub(crate) const MAX_CMD_LINE: usize = 64 * 1024;
    pub(crate) const MAX_HEADER: usize = 16 * 1024;
    pub(crate) const MAX_PNG: usize = 6 * 1024 * 1024;

    pub(crate) fn boot_command(target: &LoopbackTarget, size: [u32; 2]) -> Value {
        let w = (size[0] as usize).clamp(MIN_WIDTH, MAX_WIDTH);
        let h = (size[1] as usize).clamp(MIN_HEIGHT, MAX_HEIGHT);
        json!({
            "action": "boot",
            "url": target.as_url(),
            "port": target.port(),
            "width": w,
            "height": h,
        })
    }

    pub(crate) fn write_line(value: &Value, out: &mut Vec<u8>) -> Result<(), ViewerError> {
        struct Bounded<'a>(&'a mut Vec<u8>);
        impl io::Write for Bounded<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if bytes.len() >= MAX_CMD_LINE.saturating_sub(self.0.len()) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        out.clear();
        let mut buf = Bounded(out);
        serde_json::to_writer(&mut buf, value).map_err(|_| ViewerError::Command)?;
        out.push(b'\n');
        Ok(())
    }

    pub(crate) fn line(value: &Value) -> Result<Vec<u8>, ViewerError> {
        let mut out = Vec::new();
        write_line(value, &mut out)?;
        Ok(out)
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Header {
        Frame(usize),
        State {
            loading: bool,
            can_back: bool,
            can_forward: bool,
        },
        Blocked,
        LoadError,
        Error,
    }

    /// Strict wire-header allowlist from the loopback viewer process.
    /// Rejects Decky RPC/bridge/service messages and any unexpected frame type.
    pub(crate) fn parse_header(line: &[u8]) -> Result<Header, ViewerError> {
        if line.is_empty() || line.len() > MAX_HEADER || line.last() != Some(&b'\n') {
            return Err(ViewerError::Protocol);
        }
        let meta: Value = serde_json::from_slice(line).map_err(|_| ViewerError::Protocol)?;
        let Some(obj) = meta.as_object() else {
            return Err(ViewerError::Protocol);
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("frame") if obj.len() == 2 => {
                let count = obj
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .filter(|n| (1..=MAX_PNG as u64).contains(n))
                    .ok_or(ViewerError::Protocol)?;
                Ok(Header::Frame(count as usize))
            }
            Some("state") => Ok(Header::State {
                loading: obj.get("loading").and_then(Value::as_bool).unwrap_or(false),
                can_back: obj.get("can_back").and_then(Value::as_bool).unwrap_or(false),
                can_forward: obj.get("can_forward").and_then(Value::as_bool).unwrap_or(false),
            }),
            Some("blocked") => Ok(Header::Blocked),
            Some("load_error") => Ok(Header::LoadError),
            Some("error") => Ok(Header::Error),
            _ => Err(ViewerError::Protocol),
        }
    }

    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub(crate) struct FrameSignature {
        len: usize,
        hash_a: u64,
        hash_b: u64,
    }

    impl FrameSignature {
        pub(crate) fn of(bytes: &[u8]) -> Self {
            const FNV_OFFSET_A: u64 = 0xcbf2_9ce4_8422_2325;
            const FNV_PRIME_A: u64 = 0x0000_0100_0000_01b3;
            const FNV_OFFSET_B: u64 = 0x9e37_79b9_7f4a_7c15;
            const FNV_PRIME_B: u64 = 0xbf58_476d_1ce4_e5b9;
            let mut hash_a = FNV_OFFSET_A;
            let mut hash_b = FNV_OFFSET_B;
            for &byte in bytes {
                hash_a ^= u64::from(byte);
                hash_a = hash_a.wrapping_mul(FNV_PRIME_A);
                hash_b = hash_b.rotate_left(7) ^ u64::from(byte);
                hash_b = hash_b.wrapping_mul(FNV_PRIME_B);
            }
            Self {
                len: bytes.len(),
                hash_a,
                hash_b,
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct FrameDeduplicator {
        last: Option<([usize; 2], FrameSignature)>,
    }

    impl FrameDeduplicator {
        pub(crate) const fn new() -> Self {
            Self { last: None }
        }

        pub(crate) fn check(&self, size: [usize; 2], png: &[u8]) -> Option<FrameSignature> {
            let sig = FrameSignature::of(png);
            if self.last == Some((size, sig)) { None } else { Some(sig) }
        }

        pub(crate) fn record(&mut self, size: [usize; 2], sig: FrameSignature) {
            self.last = Some((size, sig));
        }
    }

    #[derive(Default)]
    pub(crate) struct DecodeBuffers {
        pub(crate) png: Vec<u8>,
        pub(crate) pixels: Vec<u8>,
    }

    impl DecodeBuffers {
        const MAX_RETAINED_PNG: usize = 1024 * 1024;
        const MAX_RETAINED_PIXELS: usize = 6 * 1024 * 1024;

        pub(crate) fn trim(&mut self) {
            if self.png.capacity() > Self::MAX_RETAINED_PNG {
                self.png.clear();
                self.png.shrink_to(Self::MAX_RETAINED_PNG);
            }
            if self.pixels.capacity() > Self::MAX_RETAINED_PIXELS {
                self.pixels.clear();
                self.pixels.shrink_to(Self::MAX_RETAINED_PIXELS);
            }
        }
    }

    pub(crate) fn check_png(png: &[u8], [w, h]: [usize; 2]) -> Result<(), ViewerError> {
        if !(45..=MAX_PNG).contains(&png.len())
            || png[..16] != *b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
            || png[16..20] != (w as u32).to_be_bytes()
            || png[20..24] != (h as u32).to_be_bytes()
            || png[24] != 8
            || !matches!(png[25], 2 | 6)
            || png[26..29] != [0, 0, 0]
        {
            return Err(ViewerError::Frame);
        }
        let mut rest = &png[33..];
        let mut pixels = false;
        for _ in 0..4096 {
            if rest.len() < 12 {
                break;
            }
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            if n > rest.len() - 12 {
                break;
            }
            match &rest[4..8] {
                b"IDAT" => pixels = true,
                b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" => break,
                b"IEND" => {
                    if pixels && rest == b"\0\0\0\0IEND\xaeB\x60\x82" {
                        return Ok(());
                    }
                    break;
                }
                _ => {}
            }
            rest = &rest[12 + n..];
        }
        Err(ViewerError::Frame)
    }

    pub(crate) fn decode_into(
        png: &[u8],
        size: [usize; 2],
        scratch: &mut Vec<u8>,
    ) -> Result<egui::ColorImage, ViewerError> {
        check_png(png, size)?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_WIDTH as u32);
        limits.max_image_height = Some(MAX_HEIGHT as u32);
        limits.max_alloc = Some(16 * 1024 * 1024);
        let decoder = PngDecoder::with_limits(Cursor::new(png), limits).map_err(|_| ViewerError::Frame)?;
        let color = decoder.color_type();
        if decoder.dimensions() != (size[0] as u32, size[1] as u32)
            || !matches!(color, ColorType::Rgb8 | ColorType::Rgba8)
        {
            return Err(ViewerError::Frame);
        }
        let total = decoder.total_bytes() as usize;
        scratch.resize(total, 0);
        decoder.read_image(scratch).map_err(|_| ViewerError::Frame)?;
        Ok(if color == ColorType::Rgb8 {
            egui::ColorImage::from_rgb(size, scratch)
        } else {
            egui::ColorImage::from_rgba_unmultiplied(size, scratch)
        })
    }
}

pub(crate) mod sandbox {
    use super::{OsString, Path};

    pub(crate) const PROXY_SOCKET_GUEST_PATH: &str = "/run/loopback-proxy.sock";
    pub(crate) const VIEWER_SCRIPT_GUEST_PATH: &str = "/app/viewer.py";

    /// Build `/usr/bin/bwrap` arguments for the isolated loopback WebView.
    ///
    /// Uses `--unshare-all` (including full network namespace isolation!),
    /// `--clearenv`, and `--die-with-parent`. Mounts ONLY read-only system
    /// libraries/fonts, the standalone Decky-free viewer script, and the
    /// single-target host Unix socket tunnel.
    pub(crate) fn bwrap_args(
        viewer_script: &Path,
        proxy_socket: &Path,
        broadway_display: u16,
    ) -> Vec<OsString> {
        let disp = if broadway_display == 10 { 10 } else { 9 };
        let broadway_env = format!(":{disp}");
        let broadway_sock = format!("/tmp/run/broadway{}.socket", disp + 1);
        let bootstrap = format!(
            "umask 077\n\
             mkdir -p /tmp/home /tmp/run /var/tmp /var/lib/dbus\n\
             dbus-uuidgen --ensure=/etc/machine-id\n\
             echo \"root:x:0:0::/root:/bin/false\" > /etc/passwd\n\
             echo \"aurora:x:$(id -u):$(id -g)::/tmp/home:/bin/false\" >> /etc/passwd\n\
             echo \"aurora:x:$(id -g):\" > /etc/group\n\
             printf '127.0.0.1 localhost\\n::1 localhost\\n' > /etc/hosts\n\
             cat > /tmp/renderer.conf <<'EOF'\n\
             <busconfig>\n\
              <type>session</type><listen>unix:tmpdir=/tmp/run</listen><auth>EXTERNAL</auth>\n\
              <policy context=\"default\">\n\
               <allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/>\n\
              </policy>\n\
             </busconfig>\n\
             EOF\n\
             gtk4-broadwayd -a 127.0.0.1 :{disp} </dev/null >&2 &\n\
             bpid=$!\n\
             trap 'kill $bpid 2>/dev/null || :' EXIT\n\
             i=0\n\
             while [ ! -S {broadway_sock} ]; do\n\
               i=$((i+1))\n\
               [ \"$i\" -lt 100 ] || exit 1\n\
               sleep 0.01\n\
             done\n\
             dbus-run-session --config-file=/tmp/renderer.conf -- python3 -I -B {VIEWER_SCRIPT_GUEST_PATH}\n"
        );

        let mut args: Vec<OsString> = Vec::with_capacity(80);
        let push = |out: &mut Vec<OsString>, items: &[&str]| {
            for s in items {
                out.push(OsString::from(s));
            }
        };
        push(
            &mut args,
            &[
                "--unshare-all",
                "--die-with-parent",
                "--new-session",
                "--clearenv",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/bin",
                "/bin",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib64",
                "/lib64",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--tmpfs",
                "/tmp",
                "--dir",
                "/run",
                "--dir",
                "/var",
                "--dir",
                "/etc",
                "--dir",
                "/sys/block",
                "--dir",
                "/sys/bus",
                "--dir",
                "/sys/class",
                "--dir",
                "/sys/dev",
                "--dir",
                "/sys/devices",
                "--dir",
                "/sys/fs",
                "--dir",
                "/sys/module",
                "--dir",
                "/sys/firmware",
                "--dir",
                "/sys/kernel",
                "--ro-bind",
                "/etc/fonts",
                "/etc/fonts",
                "--ro-bind",
                "/etc/ld.so.cache",
                "/etc/ld.so.cache",
            ],
        );
        args.push(OsString::from("--ro-bind"));
        args.push(viewer_script.as_os_str().to_owned());
        args.push(OsString::from(VIEWER_SCRIPT_GUEST_PATH));
        args.push(OsString::from("--bind"));
        args.push(proxy_socket.as_os_str().to_owned());
        args.push(OsString::from(PROXY_SOCKET_GUEST_PATH));
        push(
            &mut args,
            &[
                "--setenv",
                "PATH",
                "/usr/bin",
                "--setenv",
                "LANG",
                "C.UTF-8",
                "--setenv",
                "USER",
                "aurora",
                "--setenv",
                "HOME",
                "/tmp/home",
                "--setenv",
                "XDG_RUNTIME_DIR",
                "/tmp/run",
                "--setenv",
                "GDK_BACKEND",
                "broadway",
                "--setenv",
                "BROADWAY_DISPLAY",
                &broadway_env,
                "--setenv",
                "GTK_A11Y",
                "none",
                "--setenv",
                "GSK_RENDERER",
                "cairo",
                "--setenv",
                "GSETTINGS_BACKEND",
                "memory",
                "--setenv",
                "WEBKIT_DISABLE_DMABUF_RENDERER",
                "1",
                "--setenv",
                "AURORA_LOOPBACK_PRIVATE",
                "1",
                "--chdir",
                "/tmp",
                "--",
                "/bin/sh",
                "-ec",
                &bootstrap,
            ],
        );
        args
    }

    /// Standalone, Decky-free WebKitGTK 6.0 offscreen renderer for loopback
    /// management UIs. Contains NO Decky token, NO `script-message-handler`,
    /// NO host bridge, and NO access to host network or filesystem.
    pub(crate) const LOOPBACK_VIEWER_PY: &str = r#"#!/usr/bin/python3
"""Isolated GTK4/WebKit6 loopback UI viewer.
No Decky bridge, no host token, no display socket, no host network namespace.
"""

import json
import os
import socket
import struct
import sys
import threading
import time
import urllib.parse
import zlib
from pathlib import Path

wire = os.fdopen(os.dup(1), "wb", buffering=0)
os.dup2(2, 1)

MAX_COMMAND = 64 * 1024
MAX_PNG = 6 * 1024 * 1024
PROXY_SOCK = "/run/loopback-proxy.sock"
FORBIDDEN_PORTS = {1337, 8887, 47630}


def send(meta, payload=b""):
    line = (json.dumps(meta, ensure_ascii=True, separators=(",", ":")) + "\n").encode()
    for data in (line, payload):
        view = memoryview(data)
        while view:
            n = wire.write(view)
            if not n:
                os._exit(1)
            view = view[n:]


def require(value):
    if not value:
        raise RuntimeError("Invalid viewer context")


def allowed_uri(uri, allowed_port):
    if not isinstance(uri, str) or not uri or len(uri) > 2048:
        return False
    if "\\" in uri or any(ord(ch) < 32 or ord(ch) == 127 for ch in uri):
        return False
    low = uri.lower()
    if "/run/vela-npu" in low or "%2frun%2fvela-npu" in low:
        return False
    if not uri.startswith("http://"):
        return False
    try:
        parsed = urllib.parse.urlsplit(uri)
    except ValueError:
        return False
    if parsed.scheme != "http" or parsed.username is not None or parsed.password is not None:
        return False
    if "@" in (parsed.netloc or ""):
        return False
    if (parsed.hostname or "").lower() not in ("127.0.0.1", "localhost", "::1"):
        return False
    try:
        port = parsed.port
    except ValueError:
        return False
    if port != allowed_port or port < 1024 or port in FORBIDDEN_PORTS:
        return False
    for seg in (parsed.path or "").split("/"):
        if seg.lower() in ("..", "%2e%2e", "%2e.", ".%2e"):
            return False
    return True


def _pump(src, dst):
    try:
        while True:
            chunk = src.recv(65536)
            if not chunk:
                break
            dst.sendall(chunk)
    except OSError:
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def _handle_client(client):
    upstream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        upstream.settimeout(5.0)
        upstream.connect(PROXY_SOCK)
        upstream.settimeout(None)
    except OSError:
        client.close()
        upstream.close()
        return
    t1 = threading.Thread(target=_pump, args=(client, upstream), daemon=True)
    t2 = threading.Thread(target=_pump, args=(upstream, client), daemon=True)
    t1.start()
    t2.start()
    t1.join()
    t2.join()
    for sock in (client, upstream):
        try:
            sock.close()
        except OSError:
            pass


def _serve_listener(listener):
    while True:
        try:
            client, _ = listener.accept()
        except OSError:
            break
        threading.Thread(target=_handle_client, args=(client,), daemon=True).start()


def start_local_tunnel(port):
    listeners = []
    v4 = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    v4.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    v4.bind(("127.0.0.1", port))
    v4.listen(32)
    listeners.append(v4)
    try:
        v6 = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
        v6.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        if hasattr(socket, "IPV6_V6ONLY"):
            v6.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
        v6.bind(("::1", port))
        v6.listen(32)
        listeners.append(v6)
    except OSError:
        pass
    for srv in listeners:
        threading.Thread(target=_serve_listener, args=(srv,), daemon=True).start()
    return listeners


def _raw_frame(texture, gdk, width, height):
    try:
        downloader = gdk.TextureDownloader.new(texture)
        downloader.set_format(gdk.MemoryFormat.R8G8B8A8)
        block, stride = downloader.download_bytes()
        data = bytes(block.get_data())
        if stride >= width * 4 and len(data) == stride * height:
            return "rgba", stride, data
    except (AttributeError, TypeError, ValueError, NotImplementedError):
        pass
    stride = width * 4
    sentinel = b"\x97" * (stride * height)
    buf = bytearray(sentinel)
    try:
        result = texture.download(buf, stride)
        if isinstance(result, (bytes, bytearray)) and len(result) == len(buf):
            buf = result
        elif buf == sentinel:
            return None
        return "argb-native", stride, bytes(buf)
    except (AttributeError, TypeError, ValueError, NotImplementedError):
        return None


def _png_rgba(frame, width, height):
    fmt, stride, data = frame

    def chunk(tag, payload):
        return (
            struct.pack(">I", len(payload))
            + tag
            + payload
            + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
        )

    size = width * 4
    stream = bytearray((size + 1) * height)
    for y in range(height):
        row = data[y * stride : y * stride + size]
        if fmt != "rgba":
            if sys.byteorder == "little":
                b, g, r, a = row[0::4], row[1::4], row[2::4], row[3::4]
            else:
                a, r, g, b = row[0::4], row[1::4], row[2::4], row[3::4]
            rgba = bytearray(size)
            if a.count(255) == width:
                rgba[0::4], rgba[1::4], rgba[2::4] = r, g, b
            else:
                for c, plane in enumerate((r, g, b)):
                    rgba[c::4] = bytes(
                        min(255, (v * 255 + alpha // 2) // alpha) if alpha else 0
                        for v, alpha in zip(plane, a)
                    )
            rgba[3::4] = a
            row = rgba
        offset = y * (size + 1) + 1
        stream[offset : offset + size] = row
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(stream, 1))
        + chunk(b"IEND", b"")
    )


POINTER_JS = r"""
((ev) => {
  const scrollAt = (el, dy) => {
    for (let p = el; p && p !== document.documentElement; p = p.parentElement) {
      const st = getComputedStyle(p);
      if ((p.scrollHeight > p.clientHeight) && /auto|scroll/.test(st.overflowY)) {
        const before = p.scrollTop;
        p.scrollTop += dy;
        if (p.scrollTop !== before) return;
      }
    }
    window.scrollBy(0, dy);
  };
  const x = ev.x, y = ev.y, kind = ev.kind;
  if (!Number.isFinite(x) || !Number.isFinite(y)) return;
  const hit = document.elementFromPoint(x, y);
  if (kind === "wheel") {
    if (hit) scrollAt(hit, Number(ev.delta) || 0);
    return;
  }
  const st = window.__auroraLoopbackPtr;
  const targetOf = el => el && (el.closest("a[href],button,input,select,textarea,[role=button],[role=tab],[role=switch],label") || el);
  const emit = (el, type, buttons) => {
    const Ctor = type.startsWith("pointer") ? PointerEvent : MouseEvent;
    el.dispatchEvent(new Ctor(type, {bubbles:true, cancelable:true, clientX:x, clientY:y,
      pointerId:1, isPrimary:true, pointerType:"touch", buttons}));
  };
  if (typeof ev.contact !== "string" || !ev.contact.length) return;
  if (kind === "down") {
    window.__auroraLoopbackPtr = null;
    if (st && st.hit.isConnected) emit(st.hit, "pointercancel", 0);
    if (!hit) return;
    window.__auroraLoopbackPtr = {id:ev.contact, hit, target:targetOf(hit), href:window.location.href,
      x, y, lastY:y, dragged:false};
    emit(hit, "pointerdown", 1);
    emit(hit, "mousedown", 1);
    return;
  }
  if (!st || st.id !== ev.contact) return;
  if (kind === "cancel" || !hit || !st.hit.isConnected || st.href !== window.location.href) {
    window.__auroraLoopbackPtr = null;
    if (st.hit.isConnected) emit(st.hit, "pointercancel", 0);
    return;
  }
  if (kind !== "move" && kind !== "up") return;
  // An up can be the only sample after down. Include its movement exactly once.
  st.dragged ||= ev.tap === false || Math.hypot(x - st.x, y - st.y) > 8;
  if (st.dragged && y !== st.lastY) {
    scrollAt(st.hit, st.lastY - y);
    st.lastY = y;
  }
  if (kind === "move") {
    if (!st.dragged) emit(hit, "pointermove", 1);
    return;
  }
  window.__auroraLoopbackPtr = null;
  const sameTarget = () => st.target.isConnected && st.href === window.location.href &&
    st.target === targetOf(document.elementFromPoint(x, y));
  const tap = !st.dragged && targetOf(hit) === st.target && sameTarget();
  const release = tap ? hit : st.hit;
  emit(release, "pointerup", 0);
  emit(release, "mouseup", 0);
  // A release or focus handler can itself navigate or replace the row.
  if (tap && sameTarget()) {
    if (typeof st.target.focus === "function") st.target.focus({preventScroll:true});
    if (sameTarget()) emit(document.elementFromPoint(x, y), "click", 0);
  }
})
"""

KEY_JS = r"""
((k) => {
  const sel = 'a[href],button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),[tabindex]:not([tabindex="-1"]),[role="button"],[role="tab"],[role="switch"],[role="menuitem"],[role="option"]';
  const visible = (el) => {
    if (!el || !el.isConnected) return false;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return false;
    const s = getComputedStyle(el);
    return s.visibility !== "hidden" && s.display !== "none" && s.pointerEvents !== "none";
  };
  const focusables = () => Array.from(document.querySelectorAll(sel)).filter(visible);
  let cur = document.activeElement;
  if (!cur || cur === document.body || cur === document.documentElement || !visible(cur)) {
    cur = null;
  }
  if (k === "accept") {
    if (!cur) {
      const first = focusables()[0];
      if (first) { first.focus({ preventScroll: false }); first.scrollIntoView({ block: "nearest", inline: "nearest" }); }
      return;
    }
    cur.click();
    return;
  }
  const dir = k;
  const items = focusables();
  if (!items.length) {
    if (dir === "down") window.scrollBy(0, 180);
    else if (dir === "up") window.scrollBy(0, -180);
    return;
  }
  if (!cur) {
    items[0].focus({ preventScroll: false });
    items[0].scrollIntoView({ block: "nearest", inline: "nearest" });
    return;
  }
  const cr = cur.getBoundingClientRect();
  const cx = cr.left + cr.width / 2;
  const cy = cr.top + cr.height / 2;
  let best = null;
  let bestScore = Infinity;
  for (const el of items) {
    if (el === cur) continue;
    const r = el.getBoundingClientRect();
    const ex = r.left + r.width / 2;
    const ey = r.top + r.height / 2;
    const dx = ex - cx;
    const dy = ey - cy;
    let primary = 0;
    let secondary = 0;
    if (dir === "down") { if (dy <= 4) continue; primary = dy; secondary = Math.abs(dx); }
    else if (dir === "up") { if (dy >= -4) continue; primary = -dy; secondary = Math.abs(dx); }
    else if (dir === "right") { if (dx <= 4) continue; primary = dx; secondary = Math.abs(dy); }
    else if (dir === "left") { if (dx >= -4) continue; primary = -dx; secondary = Math.abs(dy); }
    else continue;
    const score = primary + secondary * 2.5;
    if (score < bestScore) { bestScore = score; best = el; }
  }
  if (best) {
    best.focus({ preventScroll: false });
    best.scrollIntoView({ block: "nearest", inline: "nearest" });
  } else if (dir === "down") {
    window.scrollBy(0, 180);
  } else if (dir === "up") {
    window.scrollBy(0, -180);
  }
})
"""


def main():
    require(os.environ.get("AURORA_LOOPBACK_PRIVATE") == "1")
    require(
        os.environ.get("HOME") == "/tmp/home"
        and os.environ.get("XDG_RUNTIME_DIR") == "/tmp/run"
    )
    require(os.environ.get("GDK_BACKEND") == "broadway")
    require(
        not any(
            Path(p).exists()
            for p in ("/run/dbus/system_bus_socket", "/dev/input", "/dev/dri", "/home")
        )
    )
    require(Path(PROXY_SOCK).exists())

    import gi

    gi.require_version("WebKit", "6.0")
    gi.require_version("Gtk", "4.0")
    from gi.repository import Gdk, GLib, Gtk, WebKit

    buf = bytearray()
    while b"\n" not in buf and len(buf) <= MAX_COMMAND:
        part = os.read(0, 65536)
        if not part:
            return 0
        buf.extend(part)
    require(len(buf) <= MAX_COMMAND)
    line, _, buf = buf.partition(b"\n")
    first = json.loads(line)
    require(first.get("action") == "boot")
    url = first.get("url")
    allowed_port = first.get("port")
    width = first.get("width")
    height = first.get("height")
    require(isinstance(allowed_port, int) and 1024 <= allowed_port <= 65535)
    require(allowed_port not in FORBIDDEN_PORTS)
    require(isinstance(width, int) and 320 <= width <= 1920)
    require(isinstance(height, int) and 200 <= height <= 1200)
    require(allowed_uri(url, allowed_port))

    listeners = start_local_tunnel(allowed_port)

    loop = GLib.MainLoop()
    window = Gtk.Window()
    window.set_decorated(False)
    window.set_default_size(width, height)
    window.set_resizable(False)

    session = WebKit.NetworkSession.new_ephemeral()
    web = WebKit.WebView(network_session=session)
    web.set_size_request(width, height)
    window.set_child(web)

    settings = web.get_settings()
    settings.set_enable_webgl(False)
    settings.set_enable_media(False)
    settings.set_enable_media_stream(False)
    settings.set_javascript_can_open_windows_automatically(False)
    settings.set_allow_file_access_from_file_urls(False)
    settings.set_allow_universal_access_from_file_urls(False)

    web.connect("permission-request", lambda w, q: (q.deny(), True)[1])
    web.connect("run-file-chooser", lambda w, q: (q.cancel(), True)[1])
    web.connect("script-dialog", lambda *_: True)
    web.connect("create", lambda *_: None)

    terminal = None
    stopping = False
    drawing = False
    prev_frame = None
    burst_until = time.monotonic() + 2.5
    snapshot_failures = 0
    initial_loaded = False

    def settle(status):
        nonlocal terminal
        if terminal is None:
            terminal = status
            loop.quit()
        return False

    web.connect("web-process-terminated", lambda *_: settle(74))

    def emit_state(loading):
        if stopping or terminal is not None:
            return
        try:
            send(
                {
                    "type": "state",
                    "loading": bool(loading),
                    "can_back": bool(web.can_go_back()),
                    "can_forward": bool(web.can_go_forward()),
                }
            )
        except OSError:
            settle(75)

    def on_policy(_view, decision, kind):
        if kind == WebKit.PolicyDecisionType.RESPONSE:
            try:
                if not decision.is_mime_type_supported():
                    decision.ignore()
                    return True
            except (AttributeError, TypeError):
                pass
            return False
        if kind not in (
            WebKit.PolicyDecisionType.NAVIGATION_ACTION,
            WebKit.PolicyDecisionType.NEW_WINDOW_ACTION,
        ):
            return False
        try:
            uri = decision.get_navigation_action().get_request().get_uri() or ""
        except (AttributeError, TypeError, ValueError):
            uri = ""
        if kind == WebKit.PolicyDecisionType.NEW_WINDOW_ACTION:
            decision.ignore()
            if allowed_uri(uri, allowed_port):
                web.load_uri(uri)
            else:
                try:
                    send({"type": "blocked"})
                except OSError:
                    settle(75)
            return True
        if uri == "about:blank" and not initial_loaded:
            return False
        if not allowed_uri(uri, allowed_port):
            decision.ignore()
            try:
                send({"type": "blocked"})
            except OSError:
                settle(75)
            return True
        return False

    def on_load_changed(_view, load_event):
        nonlocal burst_until, initial_loaded
        burst_until = time.monotonic() + 2.0
        if load_event == WebKit.LoadEvent.COMMITTED:
            initial_loaded = True
        loading = load_event != WebKit.LoadEvent.FINISHED
        emit_state(loading)

    def on_load_failed(_view, _load_event, failing_uri, error):
        if not allowed_uri(failing_uri or "", allowed_port):
            return True
        try:
            if error is not None:
                domain = str(getattr(error, "domain", "") or "")
                msg = str(getattr(error, "message", "") or "").lower()
                if "policy" in domain.lower() or "cancelled" in msg:
                    return True
        except Exception:
            pass
        try:
            send({"type": "load_error"})
        except OSError:
            settle(75)
        return True

    web.connect("decide-policy", on_policy)
    web.connect("load-changed", on_load_changed)
    web.connect("load-failed", on_load_failed)

    def snapshot_done(view, result):
        nonlocal drawing, prev_frame, snapshot_failures
        try:
            texture = view.get_snapshot_finish(result)
            if stopping or terminal is not None:
                return
            if (texture.get_width(), texture.get_height()) != (width, height):
                return
            try:
                frame = _raw_frame(texture, Gdk, width, height)
            except GLib.Error:
                frame = None
            if frame is None:
                png = bytes(texture.save_to_png_bytes().get_data())
                require(0 < len(png) <= MAX_PNG)
                frame = ("png", 0, png)
            snapshot_failures = 0
            if frame != prev_frame:
                if frame[0] != "png":
                    png = _png_rgba(frame, width, height)
                else:
                    png = frame[2]
                require(0 < len(png) <= MAX_PNG)
                send({"type": "frame", "bytes": len(png)}, png)
                prev_frame = frame
        except OSError:
            settle(75)
            return
        except (ValueError, RuntimeError, TypeError, KeyError, GLib.Error):
            snapshot_failures += 1
            if snapshot_failures >= 10 and not stopping and terminal is None:
                try:
                    send({"type": "error"})
                except OSError:
                    pass
                settle(75)
            return
        finally:
            drawing = False

    def schedule_tick():
        nonlocal drawing
        if stopping or terminal is not None:
            return False
        if not drawing:
            drawing = True
            web.get_snapshot(
                WebKit.SnapshotRegion.VISIBLE,
                WebKit.SnapshotOptions.NONE,
                None,
                snapshot_done,
            )
        delay_ms = 66 if time.monotonic() < burst_until else 250
        GLib.timeout_add(delay_ms, schedule_tick)
        return False

    def eval_js(fn_src, arg):
        raw = json.dumps(arg, ensure_ascii=True, separators=(",", ":"), allow_nan=False)
        script = f"({fn_src})({raw});void 0"
        web.evaluate_javascript(script, -1, None, None, None, None)

    def handle_command(cmd):
        nonlocal burst_until, stopping
        op = cmd.get("action")
        if op == "dispose":
            stopping = True
            settle(0)
            return False
        burst_until = time.monotonic() + 1.5
        if op == "pointer":
            data = cmd.get("data")
            if isinstance(data, dict):
                eval_js(POINTER_JS, data)
        elif op == "key":
            k = cmd.get("data")
            if isinstance(k, str):
                eval_js(KEY_JS, k)
        elif op == "reload":
            web.reload()
        elif op == "nav":
            direction = cmd.get("data")
            if direction == "back" and web.can_go_back():
                web.go_back()
            elif direction == "forward" and web.can_go_forward():
                web.go_forward()
        return True

    def receive(_channel, condition):
        nonlocal buf, stopping
        if stopping or terminal is not None:
            return False
        try:
            if condition:
                part = os.read(0, 65536)
                if not part:
                    stopping = True
                    settle(0)
                    return False
                buf.extend(part)
            if len(buf) > MAX_COMMAND:
                raise ValueError("command overflow")
            while b"\n" in buf:
                line, _, buf = buf.partition(b"\n")
                if not line:
                    continue
                if not handle_command(json.loads(line)):
                    return False
        except (OSError, ValueError, RuntimeError, TypeError, KeyError, GLib.Error):
            settle(75)
            return False
        return True

    if buf and not receive(None, None):
        for srv in listeners:
            try:
                srv.close()
            except OSError:
                pass
        return terminal if terminal is not None else 0

    GLib.io_add_watch(0, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, receive)
    window.present()
    emit_state(True)
    web.load_uri(url)
    GLib.timeout_add(60, schedule_tick)
    loop.run()
    window.destroy()
    for srv in listeners:
        try:
            srv.close()
        except OSError:
            pass
    return terminal if terminal is not None else 75


if __name__ == "__main__":
    try:
        sys.exit(main())
    except BrokenPipeError:
        pass
    except (OSError, ValueError, RuntimeError, TypeError, KeyError, ImportError):
        try:
            send({"type": "error"})
        except OSError:
            pass
        sys.exit(1)
"#;
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{LoopbackTarget, Value, ViewerError, ViewerEvent, codec, sandbox};
    use egui::ColorImage;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::Path,
        process::Stdio,
        sync::{Arc, Mutex},
        time::Duration,
    };
    use tokio::{
        io::{self, AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpStream, UnixListener},
        process::{Child, ChildStdin, ChildStdout, Command},
        sync::{Semaphore, mpsc, oneshot},
        task::spawn_blocking,
        time::{Instant, timeout, timeout_at},
    };

    const STARTUP_WAIT: Duration = Duration::from_secs(20);
    const IO_TIMEOUT: Duration = Duration::from_secs(5);
    const GRACE_TIMEOUT: Duration = Duration::from_secs(2);
    const MAX_TUNNEL_CONNS: usize = 32;

    async fn run_tunnel(listener: UnixListener, addrs: Vec<std::net::SocketAddr>) {
        let permits = Arc::new(Semaphore::new(MAX_TUNNEL_CONNS));
        loop {
            let Ok((mut guest, _)) = listener.accept().await else {
                break;
            };
            let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                drop(guest);
                continue;
            };
            let targets = addrs.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let mut upstream = None;
                for addr in targets {
                    if let Ok(Ok(stream)) = timeout(IO_TIMEOUT, TcpStream::connect(addr)).await {
                        upstream = Some(stream);
                        break;
                    }
                }
                let Some(mut upstream) = upstream else {
                    return;
                };
                let _ = tokio::io::copy_bidirectional(&mut guest, &mut upstream).await;
            });
        }
    }

    pub(super) async fn launch(
        target: LoopbackTarget,
        size: [u32; 2],
        input: mpsc::Receiver<Value>,
        events: mpsc::Sender<ViewerEvent>,
        frames: Arc<Mutex<Option<ColorImage>>>,
        ctx: egui::Context,
    ) -> Result<(), ViewerError> {
        let (live, mut cancelled) = oneshot::channel::<()>();
        let owner = tokio::spawn(async move {
            let bwrap = Path::new("/usr/bin/bwrap");
            if !bwrap.is_file() {
                return Err(ViewerError::Unavailable);
            }
            let tempdir = tempfile::Builder::new()
                .prefix("aurora-loopback-")
                .tempdir()
                .map_err(|_| ViewerError::Unavailable)?;
            fs::set_permissions(tempdir.path(), fs::Permissions::from_mode(0o700))
                .map_err(|_| ViewerError::Unavailable)?;

            let script_path = tempdir.path().join("viewer.py");
            fs::write(&script_path, sandbox::LOOPBACK_VIEWER_PY.as_bytes())
                .map_err(|_| ViewerError::Unavailable)?;
            fs::set_permissions(&script_path, fs::Permissions::from_mode(0o400))
                .map_err(|_| ViewerError::Unavailable)?;

            let sock_path = tempdir.path().join("proxy.sock");
            let listener = UnixListener::bind(&sock_path).map_err(|_| ViewerError::Unavailable)?;
            fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600))
                .map_err(|_| ViewerError::Unavailable)?;

            let boot = codec::boot_command(&target, size);
            let initial = codec::line(&boot)?;
            let frame_size = [
                (size[0] as usize).clamp(codec::MIN_WIDTH, codec::MAX_WIDTH),
                (size[1] as usize).clamp(codec::MIN_HEIGHT, codec::MAX_HEIGHT),
            ];
            let args = sandbox::bwrap_args(&script_path, &sock_path, target.broadway_display());
            let tunnel = tokio::spawn(run_tunnel(listener, target.connect_addrs()));

            let mut child = Command::new(bwrap)
                .args(&args)
                .current_dir("/")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| ViewerError::Unavailable)?;

            let result = tokio::select! {
                biased;
                _ = &mut cancelled => Err(ViewerError::Cancelled),
                outcome = interact(&mut child, initial, frame_size, input, &events, &frames, &ctx) => outcome,
            };

            tunnel.abort();
            if child.id().is_some() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            drop(tempdir);
            result
        });
        let result = owner.await;
        drop(live);
        result.map_err(|_| ViewerError::Exited)?
    }

    async fn interact(
        child: &mut Child,
        initial: Vec<u8>,
        size: [usize; 2],
        input: mpsc::Receiver<Value>,
        events: &mpsc::Sender<ViewerEvent>,
        frames: &Arc<Mutex<Option<ColorImage>>>,
        ctx: &egui::Context,
    ) -> Result<(), ViewerError> {
        let mut writer = child.stdin.take().ok_or(ViewerError::Unavailable)?;
        let mut reader = BufReader::with_capacity(
            16 * 1024,
            child.stdout.take().ok_or(ViewerError::Unavailable)?,
        );
        let requested = tokio::select! {
            biased;
            result = commands(&mut writer, initial, input, events) => match result {
                Ok(()) => true,
                Err(ViewerError::Exited) => false,
                Err(err) => return Err(err),
            },
            status = child.wait() => return exit_result(status, false),
            result = receive(&mut reader, size, events, frames, ctx) => match result {
                Err(ViewerError::Exited) => false,
                other => return other,
            },
        };
        timeout(GRACE_TIMEOUT, dispose(child, writer, &mut reader, requested))
            .await
            .map_err(|_| ViewerError::Timeout)?
    }

    async fn commands(
        writer: &mut ChildStdin,
        initial: Vec<u8>,
        mut input: mpsc::Receiver<Value>,
        events: &mpsc::Sender<ViewerEvent>,
    ) -> Result<(), ViewerError> {
        async fn send(writer: &mut ChildStdin, bytes: &[u8]) -> Result<(), ViewerError> {
            timeout(IO_TIMEOUT, writer.write_all(bytes))
                .await
                .map_err(|_| ViewerError::Timeout)?
                .map_err(|_| ViewerError::Exited)
        }
        send(writer, &initial).await?;
        drop(initial);
        let mut buf = Vec::with_capacity(256);
        loop {
            let cmd = tokio::select! {
                biased;
                _ = events.closed() => return Ok(()),
                cmd = input.recv() => match cmd {
                    None => return Ok(()),
                    Some(v) => v,
                },
            };
            match cmd["action"].as_str() {
                Some("dispose") => return Ok(()),
                Some("pointer" | "key" | "reload" | "nav") => {
                    codec::write_line(&cmd, &mut buf)?;
                    send(writer, &buf).await?;
                }
                _ => return Err(ViewerError::Command),
            }
        }
    }

    fn exit_result(status: io::Result<std::process::ExitStatus>, sent: bool) -> Result<(), ViewerError> {
        match status.ok().and_then(|s| s.code()) {
            Some(0) if sent => Ok(()),
            _ => Err(ViewerError::Exited),
        }
    }

    async fn dispose(
        child: &mut Child,
        mut writer: ChildStdin,
        reader: &mut BufReader<ChildStdout>,
        requested: bool,
    ) -> Result<(), ViewerError> {
        let finish = async {
            let sent = requested && writer.write_all(b"{\"action\":\"dispose\"}\n").await.is_ok();
            drop(writer);
            exit_result(child.wait().await, sent)
        };
        tokio::pin!(finish);
        let mut sink = io::sink();
        tokio::select! {
            res = &mut finish => res,
            _ = io::copy(reader, &mut sink) => finish.await,
        }
    }

    async fn packet<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        line: &mut Vec<u8>,
        buffers: &mut codec::DecodeBuffers,
        dedup: &mut codec::FrameDeduplicator,
        size: [usize; 2],
    ) -> Result<Option<Packet>, ViewerError> {
        if reader.fill_buf().await.map_err(|_| ViewerError::Exited)?.is_empty() {
            return Err(ViewerError::Exited);
        }
        timeout(IO_TIMEOUT, async {
            line.clear();
            let mut capped = (&mut *reader).take(codec::MAX_HEADER as u64 + 1);
            capped.read_until(b'\n', line).await.map_err(|_| ViewerError::Protocol)?;
            match codec::parse_header(line)? {
                codec::Header::State {
                    loading,
                    can_back,
                    can_forward,
                } => Ok(Some(Packet::Event(ViewerEvent::State {
                    loading,
                    can_back,
                    can_forward,
                }))),
                codec::Header::Blocked => Ok(Some(Packet::Event(ViewerEvent::BlockedNavigation))),
                codec::Header::LoadError => Ok(Some(Packet::Event(ViewerEvent::LoadFailed))),
                codec::Header::Error => Err(ViewerError::Exited),
                codec::Header::Frame(n) => {
                    buffers.png.resize(n, 0);
                    reader
                        .read_exact(&mut buffers.png)
                        .await
                        .map_err(|_| ViewerError::Protocol)?;
                    let Some(sig) = dedup.check(size, &buffers.png) else {
                        buffers.trim();
                        return Ok(None);
                    };
                    let mut owned = std::mem::take(buffers);
                    let (owned, decoded) = spawn_blocking(move || {
                        let res = codec::decode_into(&owned.png, size, &mut owned.pixels);
                        (owned, res)
                    })
                    .await
                    .map_err(|_| ViewerError::Frame)?;
                    *buffers = owned;
                    buffers.trim();
                    let pixels = decoded?;
                    dedup.record(size, sig);
                    Ok(Some(Packet::Frame(pixels)))
                }
            }
        })
        .await
        .map_err(|_| ViewerError::Timeout)?
    }

    enum Packet {
        Frame(ColorImage),
        Event(ViewerEvent),
    }

    async fn receive<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        size: [usize; 2],
        events: &mpsc::Sender<ViewerEvent>,
        frames: &Arc<Mutex<Option<ColorImage>>>,
        ctx: &egui::Context,
    ) -> Result<(), ViewerError> {
        let first_deadline = Instant::now() + STARTUP_WAIT;
        let mut ready = false;
        let mut line = Vec::with_capacity(512);
        let mut buffers = codec::DecodeBuffers::default();
        let mut dedup = codec::FrameDeduplicator::new();
        let (mut since, mut count) = (Instant::now(), 0u32);
        loop {
            let next = packet(reader, &mut line, &mut buffers, &mut dedup, size);
            let pkt = if ready {
                next.await?
            } else {
                timeout_at(first_deadline, next)
                    .await
                    .map_err(|_| ViewerError::Timeout)??
            };
            if since.elapsed() >= Duration::from_secs(1) {
                since = Instant::now();
                count = 0;
            }
            count += 1;
            if count > 128 {
                return Err(ViewerError::Protocol);
            }
            match pkt {
                None => {}
                Some(Packet::Frame(img)) => {
                    ready = true;
                    if let Ok(mut slot) = frames.lock() {
                        *slot = Some(img);
                    }
                    ctx.request_repaint();
                }
                Some(Packet::Event(ev)) => {
                    if matches!(ev, ViewerEvent::LoadFailed) {
                        ready = true;
                    }
                    if timeout(IO_TIMEOUT, events.send(ev))
                        .await
                        .map_err(|_| ViewerError::Timeout)?
                        .is_err()
                    {
                        return Err(ViewerError::Exited);
                    }
                    ctx.request_repaint();
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PointerOwner {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Debug, Clone, Copy)]
struct PointerSample {
    kind: &'static str,
    pos: [i32; 2],
    serial: u64,
    dragged: bool,
}

#[derive(Clone, Copy)]
struct TouchContact {
    owner: PointerOwner,
    serial: u64,
    size: [u32; 2],
    last_frame: u64,
    origin: [i32; 2],
    last: [i32; 2],
    rect: Rect,
    dragged: bool,
}

impl TouchContact {
    fn beyond_slop(&self, p: [i32; 2]) -> bool {
        let dx = i64::from(p[0]) - i64::from(self.origin[0]);
        let dy = i64::from(p[1]) - i64::from(self.origin[1]);
        dx * dx + dy * dy > i64::from(TOUCH_SLOP).pow(2)
    }
}

/// Embedded loopback WebView controller & full-screen egui overlay.
pub(crate) struct LoopbackWebView {
    rt: Handle,
    target: LoopbackTarget,
    size: [u32; 2],
    commands: Option<mpsc::Sender<Value>>,
    events: mpsc::Receiver<ViewerEvent>,
    frames: Arc<Mutex<Option<ColorImage>>>,
    texture: Option<TextureHandle>,
    loading: bool,
    can_back: bool,
    can_forward: bool,
    failure: Option<ViewerError>,
    blocked_notice_until: Option<Instant>,
    started_at: Instant,
    contact: Option<TouchContact>,
    next_contact: u64,
    retry_requested: bool,
}

impl Drop for LoopbackWebView {
    fn drop(&mut self) {
        self.teardown();
    }
}

impl LoopbackWebView {
    /// Start a new isolated loopback WebView for an already-validated target.
    pub(crate) fn start(
        rt: Handle,
        ctx: egui::Context,
        target: LoopbackTarget,
        screen: Rect,
        scale: f32,
    ) -> Self {
        let size = viewport_size(screen, scale);
        let (commands, cmd_rx) = mpsc::channel(40);
        let (ev_tx, events) = mpsc::channel(32);
        let frames = Arc::new(Mutex::new(None));
        Self::spawn_worker(&rt, target.clone(), size, cmd_rx, ev_tx, frames.clone(), ctx);
        Self {
            rt,
            target,
            size,
            commands: Some(commands),
            events,
            frames,
            texture: None,
            loading: true,
            can_back: false,
            can_forward: false,
            failure: None,
            blocked_notice_until: None,
            started_at: Instant::now(),
            contact: None,
            next_contact: 0,
            retry_requested: false,
        }
    }

    fn spawn_worker(
        rt: &Handle,
        target: LoopbackTarget,
        size: [u32; 2],
        cmd_rx: mpsc::Receiver<Value>,
        ev_tx: mpsc::Sender<ViewerEvent>,
        frames: Arc<Mutex<Option<ColorImage>>>,
        ctx: egui::Context,
    ) {
        #[cfg(target_os = "linux")]
        {
            rt.spawn(async move {
                if let Err(err) = linux::launch(target, size, cmd_rx, ev_tx.clone(), frames, ctx.clone()).await
                    && err != ViewerError::Cancelled
                {
                    let _ = ev_tx.send(ViewerEvent::Failure(err)).await;
                    ctx.request_repaint();
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (target, size, cmd_rx, frames);
            rt.spawn(async move {
                let _ = ev_tx.send(ViewerEvent::Failure(ViewerError::Unsupported)).await;
                ctx.request_repaint();
            });
        }
    }

    #[cfg(test)]
    pub(crate) fn test_harness(
        rt: Handle,
        target: LoopbackTarget,
        size: [u32; 2],
    ) -> (Self, mpsc::Receiver<Value>, mpsc::Sender<ViewerEvent>, Arc<Mutex<Option<ColorImage>>>) {
        let (cmd_tx, cmd_rx) = mpsc::channel(40);
        let (ev_tx, ev_rx) = mpsc::channel(32);
        let frames = Arc::new(Mutex::new(None));
        let view = Self {
            rt,
            target,
            size,
            commands: Some(cmd_tx),
            events: ev_rx,
            frames: frames.clone(),
            texture: None,
            loading: true,
            can_back: false,
            can_forward: false,
            failure: None,
            blocked_notice_until: None,
            started_at: Instant::now(),
            contact: None,
            next_contact: 0,
            retry_requested: false,
        };
        (view, cmd_rx, ev_tx, frames)
    }

    #[allow(dead_code)]
    pub(crate) fn target(&self) -> &LoopbackTarget {
        &self.target
    }

    #[allow(dead_code)]
    pub(crate) fn failure(&self) -> Option<ViewerError> {
        self.failure
    }

    pub(crate) fn teardown(&mut self) {
        if let Some(tx) = self.commands.take() {
            let _ = tx.try_send(json!({"action": "dispose"}));
        }
        self.events.close();
        while self.events.try_recv().is_ok() {}
        if let Ok(mut slot) = self.frames.try_lock() {
            *slot = None;
        }
        self.texture = None;
        self.contact = None;
    }

    fn restart(&mut self, ctx: &egui::Context) {
        self.teardown();
        let (commands, cmd_rx) = mpsc::channel(40);
        let (ev_tx, events) = mpsc::channel(32);
        let frames = Arc::new(Mutex::new(None));
        Self::spawn_worker(
            &self.rt,
            self.target.clone(),
            self.size,
            cmd_rx,
            ev_tx,
            frames.clone(),
            ctx.clone(),
        );
        self.commands = Some(commands);
        self.events = events;
        self.frames = frames;
        self.loading = true;
        self.can_back = false;
        self.can_forward = false;
        self.failure = None;
        self.blocked_notice_until = None;
        self.started_at = Instant::now();
        self.retry_requested = false;
        ctx.request_repaint();
    }

    fn send_cmd(&mut self, value: Value) {
        let Some(tx) = &self.commands else {
            return;
        };
        if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(value) {
            self.failure.get_or_insert(ViewerError::Exited);
            self.loading = false;
            self.can_back = false;
            self.can_forward = false;
            self.contact = None;
            self.texture = None;
            self.commands = None;
        }
    }

    /// Drain viewer events and upload the newest decoded frame texture.
    pub(crate) fn update(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                ViewerEvent::State {
                    loading,
                    can_back,
                    can_forward,
                } => {
                    // WebKit emits FINISHED even after load-failed. Neither
                    // that signal nor a queued snapshot acknowledges recovery;
                    // only a fresh worker created by explicit retry does.
                    if self.failure.is_some() {
                        continue;
                    }
                    if loading { self.cancel_touch(); }
                    self.loading = loading;
                    self.can_back = can_back;
                    self.can_forward = can_forward;
                }
                ViewerEvent::BlockedNavigation => {
                    self.blocked_notice_until = Some(Instant::now() + BLOCKED_BANNER_DURATION);
                }
                ViewerEvent::LoadFailed => {
                    self.cancel_touch();
                    self.loading = false;
                    self.can_back = false;
                    self.can_forward = false;
                    self.texture = None;
                    self.failure.get_or_insert(ViewerError::LoadFailed);
                }
                ViewerEvent::Failure(err) => {
                    self.loading = false;
                    self.can_back = false;
                    self.can_forward = false;
                    self.contact = None;
                    self.texture = None;
                    self.failure = Some(err);
                    self.commands = None;
                }
            }
        }
        if self.blocked_notice_until.is_some_and(|until| Instant::now() >= until) {
            self.blocked_notice_until = None;
        }
        let next = match self.frames.try_lock() {
            Ok(mut slot) => slot.take(),
            Err(std::sync::TryLockError::WouldBlock) => {
                ctx.request_repaint();
                None
            }
            Err(std::sync::TryLockError::Poisoned(_)) => None,
        };
        if let Some(frame) = next && self.failure.is_none() {
            if let Some(tex) = &mut self.texture {
                tex.set(frame, TextureOptions::LINEAR);
            } else {
                self.texture = Some(ctx.load_texture("aurora-loopback-frame", frame, TextureOptions::LINEAR));
            }
        }
        if self.failure.is_none()
            && self.texture.is_none()
            && self.started_at.elapsed() >= STARTUP_TIMEOUT
        {
            self.loading = false;
            self.failure = Some(ViewerError::Timeout);
            self.teardown();
        }
    }

    /// Route Big Picture controller/keyboard input while the loopback WebView is open.
    pub(crate) fn input(&mut self, press: Press) -> LoopbackInputResult {
        match press {
            Press::QuickAccess => LoopbackInputResult::PassThrough,
            Press::B => {
                self.teardown();
                LoopbackInputResult::Close
            }
            Press::Y => {
                if let Some(err) = self.failure {
                    if err.is_retryable() {
                        self.retry_requested = true;
                    }
                } else {
                    self.cancel_touch();
                    self.loading = true;
                    self.send_cmd(json!({"action": "reload"}));
                }
                LoopbackInputResult::Consumed
            }
            Press::Lb => {
                if self.failure.is_none() {
                    self.cancel_touch();
                    self.send_cmd(json!({"action": "nav", "data": "back"}));
                }
                LoopbackInputResult::Consumed
            }
            Press::Rb => {
                if self.failure.is_none() {
                    self.cancel_touch();
                    self.send_cmd(json!({"action": "nav", "data": "forward"}));
                }
                LoopbackInputResult::Consumed
            }
            Press::A => {
                if self.failure.is_none() {
                    self.send_cmd(json!({"action": "key", "data": "accept"}));
                }
                LoopbackInputResult::Consumed
            }
            Press::Move(dir) => {
                if self.failure.is_none() {
                    let key = match dir {
                        Dir::Up => "up",
                        Dir::Down => "down",
                        Dir::Left => "left",
                        Dir::Right => "right",
                    };
                    self.send_cmd(json!({"action": "key", "data": key}));
                }
                LoopbackInputResult::Consumed
            }
            Press::Scroll(delta) => {
                if self.failure.is_none() {
                    let dy = (80 * i32::from(delta)).clamp(-400, 400);
                    self.send_cmd(json!({
                        "action": "pointer",
                        "data": {
                            "kind": "wheel",
                            "x": self.size[0] / 2,
                            "y": self.size[1] / 2,
                            "delta": dy,
                        }
                    }));
                }
                LoopbackInputResult::Consumed
            }
            _ => LoopbackInputResult::Consumed,
        }
    }

    fn cancel_touch(&mut self) {
        if let Some(contact) = self.contact.take() {
            let [x, y] = contact.last;
            self.send_cmd(json!({
                "action": "pointer",
                "data": {"kind": "cancel", "contact": contact.serial.to_string(), "x": x, "y": y}
            }));
        }
    }

    fn forward_pointer(&mut self, ctx: &egui::Context, rect: Rect, active: bool) {
        if !active || self.loading || self.failure.is_some() || self.texture.is_none() {
            self.cancel_touch();
            return;
        }
        if ctx.current_pass_index() != 0 {
            return;
        }
        let mut next = self.contact;
        let frame = ctx.cumulative_frame_nr();
        let (events, wheel) = ctx.input(|input| collect_pointer(&mut next, &mut self.next_contact, frame, input, rect, self.size));
        // All commands share this sender on the UI thread: do not enqueue only
        // half a frame's gesture, and keep room to retire an outstanding down.
        let capacity = self.commands.as_ref().map_or(0, mpsc::Sender::capacity);
        if !events.is_empty() && events.len() + usize::from(next.is_some()) > capacity {
            self.cancel_touch();
            return;
        }
        self.contact = next;
        for sample in events {
            let [x, y] = sample.pos;
            self.send_cmd(json!({
                "action": "pointer",
                "data": {"kind":sample.kind, "x":x, "y":y, "contact":sample.serial.to_string(), "tap":!sample.dragged}
            }));
        }
        if let Some(([x, y], delta)) = wheel
            && self.commands.as_ref().is_some_and(|tx| tx.capacity() > usize::from(self.contact.is_some())) {
            self.send_cmd(json!({
                "action": "pointer",
                "data": {"kind": "wheel", "x": x, "y": y, "delta": delta}
            }));
        }
    }

    /// Render the full-screen embedded loopback WebView overlay.
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        theme: &Theme,
        scale: f32,
        active: bool,
    ) -> LoopbackAction {
        let s = if scale.is_finite() && scale > 0.0 {
            scale.clamp(0.75, 2.0)
        } else {
            1.0
        };
        let screen = ctx.content_rect();
        if !screen.is_positive() {
            self.cancel_touch();
            return LoopbackAction::None;
        }
        let steam_skin = paint::is_steam_skin_ctx(ctx);
        let backdrop_bg = if steam_skin {
            Color32::from_rgb(0x0e, 0x14, 0x1b)
        } else {
            theme.bg
        };
        let bar_bg = if steam_skin {
            Color32::from_rgb(0x1b, 0x20, 0x28)
        } else {
            theme.chrome
        };
        let border_color = if steam_skin {
            Color32::from_rgb(0x3d, 0x44, 0x50)
        } else {
            theme.border
        };
        let accent = if steam_skin {
            Color32::from_rgb(0x1a, 0x9f, 0xff)
        } else {
            theme.accent
        };
        let text_primary = if steam_skin { Color32::WHITE } else { theme.text };
        let text_secondary = if steam_skin {
            Color32::from_rgb(0xb8, 0xc3, 0xd4)
        } else {
            theme.text_dim
        };

        let mut close_clicked = false;
        let mut reload_clicked = false;
        let mut retry_clicked = active && std::mem::take(&mut self.retry_requested);
        let mut back_hist_clicked = false;
        let mut fwd_hist_clicked = false;
        let mut viewport_rect = Rect::NOTHING;

        egui::Area::new(Id::unique("aurora-loopback-webview"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .default_size(screen.size())
            .constrain(false)
            .fade_in(false)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                ui.set_clip_rect(screen);
                // Absorb background clicks so nothing leaks into QAM or plugin underneath.
                let _ = ui.interact(
                    screen,
                    Id::unique("aurora-loopback-backdrop"),
                    Sense::click_and_drag(),
                );
                let painter = ui.painter().clone();
                painter.rect_filled(screen, CornerRadius::ZERO, backdrop_bg);

                // Top native chrome bar.
                let bar_h = 52.0 * s;
                let bar = Rect::from_min_size(screen.min, vec2(screen.width(), bar_h));
                painter.rect_filled(bar, CornerRadius::ZERO, bar_bg);
                painter.line_segment(
                    [pos2(bar.left(), bar.bottom()), pos2(bar.right(), bar.bottom())],
                    Stroke::new(1.0, border_color),
                );

                let btn_h = 34.0 * s;
                let btn_y = bar.center().y - btn_h * 0.5;
                let mut x = bar.left() + 14.0 * s;
                let pad_x = 8.0 * s;

                let back_label = format!("{} {} [B]", icons::BACK, t!("Back"));
                let back_w = (paint::text_width(&painter, &back_label, w::font_semibold(14.5 * s)) + 24.0 * s).max(88.0 * s);
                let back_r = Rect::from_min_size(pos2(x, btn_y), vec2(back_w, btn_h));
                if chrome_button(ui, Id::unique("loopback-back"), back_r, &back_label, s, true, bar_bg, border_color, accent, text_primary) {
                    close_clicked = true;
                }
                x = back_r.right() + pad_x;

                let hist_w = 38.0 * s;
                let hist_back_r = Rect::from_min_size(pos2(x, btn_y), vec2(hist_w, btn_h));
                if chrome_button(ui, Id::unique("loopback-hist-back"), hist_back_r, icons::CARET_LEFT, s, self.can_back && self.failure.is_none(), bar_bg, border_color, accent, text_primary) {
                    back_hist_clicked = true;
                }
                x = hist_back_r.right() + 4.0 * s;

                let hist_fwd_r = Rect::from_min_size(pos2(x, btn_y), vec2(hist_w, btn_h));
                if chrome_button(ui, Id::unique("loopback-hist-fwd"), hist_fwd_r, icons::CARET_RIGHT, s, self.can_forward && self.failure.is_none(), bar_bg, border_color, accent, text_primary) {
                    fwd_hist_clicked = true;
                }
                x = hist_fwd_r.right() + pad_x;

                let reload_label = format!("{} [Y]", icons::REFRESH);
                let reload_w = (paint::text_width(&painter, &reload_label, w::font_semibold(14.5 * s)) + 20.0 * s).max(66.0 * s);
                let reload_r = Rect::from_min_size(pos2(x, btn_y), vec2(reload_w, btn_h));
                if chrome_button(ui, Id::unique("loopback-reload"), reload_r, &reload_label, s, true, bar_bg, border_color, accent, text_primary) {
                    if self.failure.is_some() {
                        retry_clicked = true;
                    } else {
                        reload_clicked = true;
                    }
                }
                x = reload_r.right() + 14.0 * s;

                // Right-side compact gamepad hint.
                let hint = local_hint_label();
                let hint_w = paint::text_width(&painter, hint, w::font_medium(13.0 * s));
                let right_limit = (bar.right() - 16.0 * s - hint_w - 16.0 * s).max(x + 80.0 * s);
                paint::line(
                    &painter,
                    pos2(bar.right() - 16.0 * s, bar.center().y),
                    Align2::RIGHT_CENTER,
                    hint,
                    w::font_medium(13.0 * s),
                    text_secondary,
                    hint_w + 8.0,
                );

                // Center redacted address pill (NEVER contains query/fragment secrets).
                let addr_r = Rect::from_min_max(
                    pos2(x, btn_y),
                    pos2(right_limit, btn_y + btn_h),
                );
                if addr_r.width() > 60.0 * s {
                    painter.rect_filled(addr_r, CornerRadius::same(4), backdrop_bg);
                    painter.rect_stroke(addr_r, CornerRadius::same(4), Stroke::new(1.0, border_color), StrokeKind::Inside);
                    let status_prefix = if self.loading { "● " } else { "" };
                    let addr_text = format!(
                        "{}{} {}",
                        status_prefix,
                        icons::SHIELD,
                        self.target.redacted_display()
                    );
                    paint::line(
                        &painter,
                        pos2(addr_r.left() + 10.0 * s, addr_r.center().y),
                        Align2::LEFT_CENTER,
                        &addr_text,
                        w::font_medium(14.0 * s),
                        text_primary,
                        (addr_r.width() - 20.0 * s).max(20.0),
                    );
                }

                // Content area below header bar.
                let mut content_top = bar.bottom() + 8.0 * s;
                if self.blocked_notice_until.is_some() {
                    let banner_h = 30.0 * s;
                    let banner = Rect::from_min_size(
                        pos2(screen.left() + 12.0 * s, content_top),
                        vec2((screen.width() - 24.0 * s).max(1.0), banner_h),
                    );
                    painter.rect_filled(banner, CornerRadius::same(4), Color32::from_rgb(0x3a, 0x26, 0x28));
                    painter.rect_stroke(
                        banner,
                        CornerRadius::same(4),
                        Stroke::new(1.0, Color32::from_rgb(0xc8, 0x5a, 0x62)),
                        StrokeKind::Inside,
                    );
                    paint::line(
                        &painter,
                        pos2(banner.left() + 12.0 * s, banner.center().y),
                        Align2::LEFT_CENTER,
                        t!("This web link is invalid or not allowed."),
                        w::font_medium(13.5 * s),
                        Color32::WHITE,
                        (banner.width() - 24.0 * s).max(40.0),
                    );
                    content_top = banner.bottom() + 8.0 * s;
                }

                let content = Rect::from_min_max(
                    pos2(screen.left() + 12.0 * s, content_top),
                    pos2(screen.right() - 12.0 * s, (screen.bottom() - 12.0 * s).max(content_top + 1.0)),
                );

                if let Some(err) = self.failure {
                    let card_w = (540.0 * s).min(content.width() - 24.0 * s).max(260.0);
                    let card_h = 190.0 * s;
                    let card = Rect::from_center_size(content.center(), vec2(card_w, card_h));
                    painter.rect_filled(card, CornerRadius::same(6), bar_bg);
                    painter.rect_stroke(card, CornerRadius::same(6), Stroke::new(1.0, border_color), StrokeKind::Inside);
                    paint::line(
                        &painter,
                        pos2(card.left() + 20.0 * s, card.top() + 26.0 * s),
                        Align2::LEFT_CENTER,
                        self.target.redacted_display(),
                        w::font_semibold(16.0 * s),
                        text_primary,
                        card.width() - 40.0 * s,
                    );
                    let msg = error_message(err);
                    let wrapped = paint::wrapped(
                        &painter,
                        pos2(card.left() + 20.0 * s, card.top() + 48.0 * s),
                        msg,
                        w::font_medium(14.5 * s),
                        text_secondary,
                        card.width() - 40.0 * s,
                        3,
                    );
                    let action_y = (wrapped.bottom() + 18.0 * s).min(card.bottom() - 48.0 * s);
                    let mut ax = card.left() + 20.0 * s;
                    if err.is_retryable() {
                        let retry_r = Rect::from_min_size(pos2(ax, action_y), vec2(120.0 * s, 36.0 * s));
                        if chrome_button(ui, Id::unique("loopback-err-retry"), retry_r, t!("Retry"), s, true, bar_bg, accent, accent, text_primary) {
                            retry_clicked = true;
                        }
                        ax = retry_r.right() + 12.0 * s;
                    }
                    let close_r = Rect::from_min_size(pos2(ax, action_y), vec2(120.0 * s, 36.0 * s));
                    if chrome_button(ui, Id::unique("loopback-err-back"), close_r, t!("Back"), s, true, bar_bg, border_color, accent, text_primary) {
                        close_clicked = true;
                    }
                } else if let Some(tex) = &self.texture {
                    let fw = self.size[0].max(1) as f32;
                    let fh = self.size[1].max(1) as f32;
                    let fit = (content.width() / fw).min(content.height() / fh).max(0.0);
                    let fitted = vec2(fw * fit, fh * fit);
                    let rect = Rect::from_center_size(content.center(), fitted);
                    painter.rect_stroke(rect, CornerRadius::same(2), Stroke::new(1.0, border_color), StrokeKind::Outside);
                    painter.image(
                        tex.id(),
                        rect,
                        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    viewport_rect = rect;
                } else {
                    paint::line(
                        &painter,
                        pos2(content.center().x, content.center().y - 12.0 * s),
                        Align2::CENTER_CENTER,
                        t!("Loading…"),
                        w::font_semibold(18.0 * s),
                        text_primary,
                        content.width() - 32.0 * s,
                    );
                    paint::line(
                        &painter,
                        pos2(content.center().x, content.center().y + 18.0 * s),
                        Align2::CENTER_CENTER,
                        self.target.redacted_display(),
                        w::font_medium(14.0 * s),
                        text_secondary,
                        content.width() - 32.0 * s,
                    );
                    let remaining = STARTUP_TIMEOUT
                        .saturating_sub(self.started_at.elapsed())
                        .max(Duration::from_millis(50));
                    ctx.request_repaint_after(remaining);
                }
            });

        if active && close_clicked {
            self.teardown();
            return LoopbackAction::Close;
        }
        if active && retry_clicked {
            self.restart(ctx);
            return LoopbackAction::None;
        }
        if active && reload_clicked {
            self.cancel_touch();
            self.loading = true;
            self.send_cmd(json!({"action": "reload"}));
        }
        if active && back_hist_clicked {
            self.cancel_touch();
            self.send_cmd(json!({"action": "nav", "data": "back"}));
        }
        if active && fwd_hist_clicked {
            self.cancel_touch();
            self.send_cmd(json!({"action": "nav", "data": "forward"}));
        }
        if viewport_rect.is_positive() {
            self.forward_pointer(ctx, viewport_rect, active);
        } else {
            self.cancel_touch();
        }
        LoopbackAction::None
    }
}

#[allow(clippy::too_many_arguments)]
fn chrome_button(
    ui: &mut egui::Ui,
    id: Id,
    rect: Rect,
    label: &str,
    s: f32,
    enabled: bool,
    bg: Color32,
    border: Color32,
    accent: Color32,
    text: Color32,
) -> bool {
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let fill = if !enabled {
        bg.gamma_multiply(0.7)
    } else if resp.hovered() {
        accent.gamma_multiply(0.35)
    } else {
        bg
    };
    let fg = if enabled { text } else { text.gamma_multiply(0.45) };
    let stroke = if enabled && resp.hovered() { accent } else { border };
    ui.painter().rect_filled(rect, CornerRadius::same(4), fill);
    ui.painter()
        .rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, stroke), StrokeKind::Inside);
    paint::line(
        ui.painter(),
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        w::font_semibold(14.0 * s),
        fg,
        (rect.width() - 8.0 * s).max(12.0),
    );
    enabled && resp.clicked()
}

fn local_hint_label() -> &'static str {
    if i18n::language() == Lang::SimplifiedChinese {
        "B 返回 · A 选择 · Y 刷新"
    } else {
        "B Back · A Select · Y Reload"
    }
}

fn error_message(err: ViewerError) -> &'static str {
    match err {
        ViewerError::LoadFailed => {
            t!("The local backend is not running or could not be verified. The local connection is unavailable.")
        }
        ViewerError::Unavailable => t!("Not available in Aurora"),
        #[cfg(not(target_os = "linux"))]
        ViewerError::Unsupported => t!("Not available in Aurora"),
        ViewerError::Timeout
        | ViewerError::Exited
        | ViewerError::Protocol
        | ViewerError::Frame
        | ViewerError::Command
        | ViewerError::Cancelled => {
            t!("The local backend disconnected. The displayed state may be out of date; reopen the plugin to try again.")
        }
    }
}

// The full texture maps to [0,width) x [0,height), not width-1 pixel centers.
// Match the main Decky renderer; the right and bottom edges belong to no pixel.
fn loopback_pixel(rect: Rect, size: [u32; 2], pos: Pos2) -> Option<[i32; 2]> {
    if !rect.is_finite()
        || !rect.is_positive()
        || !pos.is_finite()
        || size.iter().any(|&n| n == 0 || n > i32::MAX as u32)
        || pos.x < rect.left()
        || pos.x >= rect.right()
        || pos.y < rect.top()
        || pos.y >= rect.bottom()
    {
        return None;
    }
    let axis = |p: f32, min: f32, max: f32, n: u32| {
        (((f64::from(p) - f64::from(min)) * f64::from(n) / (f64::from(max) - f64::from(min))) as i32)
            .clamp(0, (n - 1) as i32)
    };
    Some([axis(pos.x, rect.left(), rect.right(), size[0]), axis(pos.y, rect.top(), rect.bottom(), size[1])])
}

fn collect_pointer(
    contact: &mut Option<TouchContact>,
    next_contact: &mut u64,
    frame: u64,
    input: &InputState,
    rect: Rect,
    size: [u32; 2],
) -> (Vec<PointerSample>, Option<([i32; 2], f32)>) {
    let mut events = Vec::new();
    let mut wheel = None;
    let sample =
        |kind, c: TouchContact| PointerSample { kind, pos: c.last, serial: c.serial, dragged: c.dragged };
    let cancel = |contact: &mut Option<TouchContact>, out: &mut Vec<PointerSample>| {
        if let Some(c) = contact.take() {
            out.push(sample("cancel", c));
        }
    };
    if !input.focused
        || !rect.is_finite()
        || !rect.is_positive()
        || input.events.iter().any(|e| matches!(e, Event::WindowFocused(false)))
    {
        cancel(contact, &mut events);
        return (events, None);
    }
    if contact.is_some_and(|c| {
        c.rect != rect
            || c.size != size
            || (frame != c.last_frame && c.last_frame.checked_add(1) != Some(frame))
    }) {
        cancel(contact, &mut events);
    }
    if let Some(c) = contact.as_mut() {
        c.last_frame = frame;
    }
    let pixel = |pos| loopback_pixel(rect, size, pos);
    let have_touch = input.events.iter().any(|e| matches!(e, Event::Touch { .. }));
    let touch_stream = have_touch || contact.is_some_and(|c| matches!(c.owner, PointerOwner::Touch(..)));
    if have_touch && contact.is_some_and(|c| c.owner == PointerOwner::Mouse) {
        cancel(contact, &mut events);
    }
    let mut starts = 0usize;
    let mut trailing = None;
    for event in &input.events {
        let (owner, phase, pos) = match *event {
            Event::Touch { device_id, id, phase, pos, .. } => {
                (PointerOwner::Touch(device_id, id), phase, pos)
            }
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } if !touch_stream => {
                (PointerOwner::Mouse, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos)
            }
            Event::PointerMoved(pos) if !touch_stream => (PointerOwner::Mouse, TouchPhase::Move, pos),
            Event::PointerGone if !have_touch => {
                cancel(contact, &mut events);
                trailing = None;
                continue;
            }
            _ => continue,
        };
        if phase == TouchPhase::Start {
            if contact.is_some_and(|c| c.owner != owner) {
                continue;
            }
            if contact.is_some() {
                // Duplicate down without a matching release does not create a
                // new target for the first contact's eventual release.
                cancel(contact, &mut events);
                trailing = None;
                continue;
            }
            trailing = None;
            let Some(p) = pixel(pos) else { continue };
            if starts >= MAX_TOUCH_STARTS {
                continue;
            }
            let Some(serial) = next_contact.checked_add(1) else { continue };
            *next_contact = serial;
            starts += 1;
            let c = TouchContact {
                owner,
                serial,
                size,
                last_frame: frame,
                origin: p,
                last: p,
                rect,
                dragged: false,
            };
            events.push(sample("down", c));
            *contact = Some(c);
            continue;
        }
        let Some(c) = contact.as_mut().filter(|c| c.owner == owner) else { continue };
        let p = pixel(pos);
        if phase == TouchPhase::Cancel || p.is_none() {
            cancel(contact, &mut events);
            trailing = None;
            continue;
        }
        let p = p.unwrap();
        let first_crossing = !c.dragged && c.beyond_slop(p);
        c.dragged |= first_crossing;
        if phase == TouchPhase::End {
            c.last = p;
            events.push(sample("up", *c));
            *contact = None;
            trailing = None;
        } else if c.last != p {
            c.last = p;
            if first_crossing {
                // Seal the first threshold crossing, even if the last event in
                // this raw-input batch returns inside the original tap radius.
                if let Some(i) = trailing.take() {
                    events[i] = sample("move", *c);
                } else {
                    events.push(sample("move", *c));
                }
            } else if let Some(i) = trailing {
                events[i] = sample("move", *c);
            } else {
                trailing = Some(events.len());
                events.push(sample("move", *c));
            }
        }
    }
    if input.smooth_scroll_delta.y != 0.0
        && let Some(pos) = input.pointer.hover_pos()
        && let Some(p) = pixel(pos)
    {
        wheel = Some((p, (-input.smooth_scroll_delta.y).clamp(-400.0, 400.0)));
    }
    (events, wheel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    fn synthetic_png(w: u32, h: u32) -> Vec<u8> {
        let pixels = vec![0x22u8; (w * h * 4) as usize];
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&pixels, w, h, ExtendedColorType::Rgba8)
            .unwrap();
        bytes
    }

    #[test]
    fn loopback_target_accepts_yacd_and_redacts_secrets_from_display_and_debug() {
        let raw = "http://127.0.0.1:9090/ui/yacd/#/proxies?hostname=127.0.0.1&port=9090&secret=top-secret-tok";
        let target = LoopbackTarget::parse(raw).expect("yacd loopback URL must be allowed");
        assert_eq!(target.host(), LoopbackHost::Ipv4);
        assert_eq!(target.port(), 9090);
        assert_eq!(target.redacted_display(), "127.0.0.1:9090/ui/yacd/");
        assert!(!target.redacted_display().contains("top-secret-tok"));
        assert!(!format!("{target:?}").contains("top-secret-tok"));
        assert_eq!(target.broadway_display(), 9);
        assert!(target.allows_navigation("http://localhost:9090/ui/yacd/#/rules"));
        assert!(target.allows_navigation("http://[::1]:9090/ui/metacubexd/"));
        assert!(!target.allows_navigation("http://127.0.0.1:9091/other"));
        assert!(!target.allows_navigation("http://127.0.0.1:1337/auth"));
        assert!(!target.allows_navigation("https://github.com/haishanh/yacd"));

        // Port 8089 avoids colliding with sandbox Broadway display :9 (port 8089).
        let on_8089 = LoopbackTarget::parse("http://localhost:8089/panel").unwrap();
        assert_eq!(on_8089.broadway_display(), 10);
        assert_eq!(on_8089.connect_addrs().len(), 2);

        let ipv6 = LoopbackTarget::parse("http://[::1]:9090/ui/metacubexd/").unwrap();
        assert_eq!(ipv6.host(), LoopbackHost::Ipv6);
        assert_eq!(ipv6.redacted_display(), "[::1]:9090/ui/metacubexd/");
    }

    #[test]
    fn loopback_target_rejects_loader_wine_npu_privileged_and_public_urls_fail_closed() {
        let forbidden = [
            "",
            "   ",
            "https://example.org/docs",
            "http://example.org:9090/ui/yacd/",
            "https://127.0.0.1:9090/ui/yacd/",
            "http://127.0.0.1:1337/",
            "http://localhost:1337/plugins",
            "http://[::1]:1337/ws",
            "http://127.0.0.1:8887/",
            "http://localhost:8887/api",
            "http://127.0.0.1:47630/",
            "http://127.0.0.1:80/ui",
            "http://127.0.0.1:443/ui",
            "http://127.0.0.1/ui",
            "http://0.0.0.0:9090/ui",
            "http://127.0.0.2:9090/ui",
            "http://192.168.1.10:9090/ui",
            "http://user:pass@127.0.0.1:9090/ui",
            "http://127.0.0.1:9090/../../etc/passwd",
            "http://127.0.0.1:9090/%2e%2e/secret",
            "http://127.0.0.1:9090/run/vela-npu/power",
            "http://127.0.0.1:9090/ui\\..\\x",
            "http://127.0.0.1:9090/ui\nX-Inject: 1",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "steam://openurl/http://127.0.0.1:9090/ui",
        ];
        for url in forbidden {
            assert!(
                LoopbackTarget::parse(url).is_err(),
                "expected loopback policy to reject {url:?}"
            );
        }
    }

    #[test]
    fn loopback_sandbox_enforces_unshare_all_and_zero_decky_bridge_or_token() {
        let args = sandbox::bwrap_args(
            Path::new("/tmp/aurora-loopback-test/viewer.py"),
            Path::new("/tmp/aurora-loopback-test/proxy.sock"),
            9,
        );
        let joined: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.iter().any(|a| a == "--unshare-all"));
        assert!(joined.iter().any(|a| a == "--die-with-parent"));
        assert!(joined.iter().any(|a| a == "--clearenv"));
        assert!(!joined.iter().any(|a| a == "--share-net"));
        assert!(!joined.iter().any(|a| a.contains("libexec/decky")));
        assert!(!joined.iter().any(|a| a.contains("/run/vela-npu")));
        assert!(!joined.iter().any(|a| a.contains("host.js")));
        assert!(!joined.iter().any(|a| a.contains("bridge.py")));
        assert!(!joined.iter().any(|a| a.contains("secret=")));

        let py = sandbox::LOOPBACK_VIEWER_PY;
        for forbidden_symbol in [
            "AuroraDecky",
            "__AURORA_HOST_TOKEN",
            "register_script_message_handler",
            "messageHandlers",
            "host.js",
            "bridge.py",
        ] {
            assert!(
                !py.contains(forbidden_symbol),
                "loopback viewer script must never contain Decky symbol {forbidden_symbol}"
            );
        }
        assert!(py.contains("NetworkSession.new_ephemeral()"));
        assert!(py.contains("FORBIDDEN_PORTS = {1337, 8887, 47630}"));
        assert!(!py.contains('\r'), "embedded viewer script must use LF endings");
    }

    #[test]
    fn loopback_codec_validates_headers_png_bounds_and_rejects_decky_rpc() {
        assert_eq!(
            codec::parse_header(b"{\"type\":\"frame\",\"bytes\":128}\n"),
            Ok(codec::Header::Frame(128))
        );
        assert_eq!(
            codec::parse_header(b"{\"type\":\"state\",\"loading\":false,\"can_back\":true,\"can_forward\":false}\n"),
            Ok(codec::Header::State {
                loading: false,
                can_back: true,
                can_forward: false,
            })
        );
        assert_eq!(codec::parse_header(b"{\"type\":\"blocked\"}\n"), Ok(codec::Header::Blocked));
        assert_eq!(codec::parse_header(b"{\"type\":\"load_error\"}\n"), Ok(codec::Header::LoadError));

        // Decky protocol messages must never be accepted on the loopback viewer wire.
        for rejected in [
            &b"{\"type\":\"call\",\"id\":1,\"method\":\"x\"}\n"[..],
            &b"{\"type\":\"service\",\"id\":1,\"method\":\"open_external_url\"}\n"[..],
            &b"{\"type\":\"bridge_open\"}\n"[..],
            &b"{\"type\":\"storage_sync\"}\n"[..],
            &b"{\"type\":\"frame\",\"bytes\":0}\n"[..],
            &b"{\"type\":\"frame\",\"bytes\":10,\"extra\":1}\n"[..],
        ] {
            assert_eq!(codec::parse_header(rejected), Err(ViewerError::Protocol));
        }

        let png = synthetic_png(320, 200);
        let mut scratch = Vec::new();
        let img = codec::decode_into(&png, [320, 200], &mut scratch).expect("valid PNG decodes");
        assert_eq!(img.size, [320, 200]);
        assert_eq!(
            codec::decode_into(&png, [321, 200], &mut scratch).err(),
            Some(ViewerError::Frame)
        );
    }

    #[test]
    fn loopback_webview_b_returns_to_qam_and_routes_navigation_safely() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let target = LoopbackTarget::parse("http://127.0.0.1:9090/ui/yacd/?secret=hidden").unwrap();
        let (mut view, mut cmds, ev_tx, frames) =
            LoopbackWebView::test_harness(rt.handle().clone(), target, [640, 400]);

        // D-pad / A / Y / LB / RB / Scroll stay inside the loopback WebView.
        assert_eq!(view.input(Press::Move(Dir::Down)), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::A), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::Lb), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::Rb), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::Scroll(2)), LoopbackInputResult::Consumed);
        assert_eq!(view.input(Press::QuickAccess), LoopbackInputResult::PassThrough);

        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "key", "data": "down"}));
        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "key", "data": "accept"}));
        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "reload"}));
        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "nav", "data": "back"}));
        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "nav", "data": "forward"}));
        let scroll = cmds.try_recv().unwrap();
        assert_eq!(scroll["action"], "pointer");
        assert_eq!(scroll["data"]["kind"], "wheel");

        // Blocked navigation notice + decoded frame update cleanly.
        let ctx = egui::Context::default();
        ev_tx.try_send(ViewerEvent::BlockedNavigation).unwrap();
        ev_tx
            .try_send(ViewerEvent::State {
                loading: false,
                can_back: true,
                can_forward: false,
            })
            .unwrap();
        *frames.lock().unwrap() = Some(ColorImage::filled([640, 400], Color32::BLACK));
        view.update(&ctx);
        assert!(!view.loading);
        assert!(view.can_back);
        assert!(view.blocked_notice_until.is_some());
        assert!(view.texture.is_some());

        // Pressing B immediately disposes the sandboxed viewer and signals QAM return.
        assert_eq!(view.input(Press::B), LoopbackInputResult::Close);
        assert_eq!(cmds.try_recv().unwrap(), json!({"action": "dispose"}));
        assert!(view.texture.is_none());
        assert!(view.commands.is_none());
    }

    // Standalone Node/vm companion to the Rust packet/geometry regression below.
    // Extract this raw string and pass the production POINTER_JS string as
    // pointerSource. No Node, WebKit or service dependency in ordinary Rust tests.
    #[allow(dead_code)]
    const LOOPBACK_TAP_NODE_REPLAY: &str = r##"
const assert = require("node:assert/strict"), vm = require("node:vm");
let checked = 0;
for (const [lang, labels] of [["en", ["Settings", "Details"]], ["zh-CN", ["\u8bbe\u7f6e", "\u8be6\u60c5"]]]) {
  for (const scale of [1, 1.42]) {
    for (const test of ["tap","fast","moved","return","edge","cancel","orphan","sibling","old","lostMove","replace","eight","nine","navigate","twice"]) {
      let page = "A", removed = false, removeOnUp = false;
      const focus = [], clicks = [], scroll = [], history = ["A"];
      const window = {location:{href:"fixture:A"},scrollBy:(_, y)=>scroll.push(y)};
      class E { constructor(type, opts) { Object.assign(this,opts,{type}); } }
      const row = (key, label) => ({
        key, label, isConnected:true, closest(){return this;},
        focus(){focus.push(this.label);}, dispatchEvent(e) {
          if(e.type==="pointerup" && removeOnUp){this.isConnected=false;removed=true;}
          if(e.type==="click"){clicks.push(key);if(key==="A"){page="B";history.push(page);window.location.href="fixture:B";}}
        }
      });
      const a=row("A",labels[0]), b=row("B",labels[1]), other=row("other","other");
      const document={body:null,documentElement:{},elementFromPoint:(x,y)=>
        x<0||x>=320||y<0||y>=200?null:page==="B"?b:x<104&&!removed?a:other};
      const send=vm.runInNewContext(pointerSource,{window,document,PointerEvent:E,MouseEvent:E,getComputedStyle:()=>({overflowY:"visible"})});
      const css=(physical,origin)=>Math.floor((physical-origin)/scale);
      const at=(kind,x,y,contact="1",tap=true)=>send({kind,contact,tap,
        x:css(11+(x+.2)*scale,11),y:css(23+(y+.2)*scale,23)});
      if(test!=="orphan")at("down",100,100);
      let expectedScroll=[], accepted=false;
      switch(test){
        case "tap": case "twice": at("up",101,101);accepted=true;if(test==="twice")at("up",101,101);break;
        case "fast": at("up",100,135);expectedScroll=[-35];break;
        case "moved": at("move",100,135);at("up",100,135);expectedScroll=[-35];break;
        case "return": at("move",100,135);at("move",100,100);at("up",100,100);expectedScroll=[-35,35];break;
        case "edge": at("up",320,100);break;
        case "cancel": at("cancel",100,100); at("up",100,100);break;
        case "orphan": at("up",100,100);break;
        case "sibling": at("up",104,100);break;
        case "old": at("up",101,100,"another");break;
        case "lostMove": at("up",101,100,"1",false);break;
        case "replace": removeOnUp=true;at("up",101,100);break;
        case "eight": at("up",100,108);accepted=true;break;
        case "nine": at("up",100,109);expectedScroll=[-9];break;
        case "navigate": window.location.href="fixture:other";at("up",100,100);break;
      }
      const id=lang+"/"+scale+"/"+test;
      assert.deepEqual(scroll,expectedScroll,id);assert.deepEqual(clicks,accepted?["A"]:[],id);
      assert.deepEqual(focus,accepted?[labels[0]]:[],id);assert.deepEqual(history,accepted?["A","B"]:["A"],id);
      checked++;
    }
  }
}
console.log("production POINTER_JS: "+checked+" synthetic cases passed");
"##;

    #[test]
    fn loopback_touch_distinguishes_release_swipe_from_tap() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for lang in [Lang::SimplifiedChinese, Lang::English] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let rect = Rect::from_min_size(pos2(12., 60.), vec2(320., 200.) * scale);
                    let xy = |x, y| rect.min + vec2(x, y) * scale;
                    let button = |pos, pressed| Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    };
                    let finger = |device, id, phase, pos| Event::Touch {
                        device_id: egui::TouchDeviceId(device),
                        id: egui::TouchId(id),
                        phase,
                        pos,
                        force: None,
                    };
                    let target = LoopbackTarget::parse("http://localhost:9090/fixture-A").unwrap();
                    let (mut view, mut cmds, state, frames) =
                        LoopbackWebView::test_harness(rt.handle().clone(), target, [320, 200]);
                    let loaded = |can_back| ViewerEvent::State { loading: false, can_back, can_forward: false };
                    state.try_send(loaded(false)).unwrap();
                    *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::BLACK));
                    let draw = |v: &mut LoopbackWebView,
                                textures: &mut crate::test_textures::FrameTextures,
                                events,
                                active| {
                        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                            v.update(ui.ctx());
                            v.forward_pointer(ui.ctx(), rect, active);
                        });
                        textures.finish(&mut out);
                    };
                    let packets = |rx: &mut mpsc::Receiver<Value>| {
                        let mut list = Vec::new();
                        while let Ok(msg) = rx.try_recv() {
                            assert_eq!(msg["action"], "pointer");
                            list.push(msg["data"].clone());
                        }
                        list
                    };
                    let kinds = |pkt: &[Value]| {
                        pkt.iter().map(|v| v["kind"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
                    };
                    let start = xy(100.25, 100.25);
                    let far = xy(100.25, 135.25);
                    let right = pos2(rect.right(), start.y);
                    assert_eq!(loopback_pixel(rect, [320, 200], right), None);
                    assert_eq!(loopback_pixel(rect, [320, 200], pos2(start.x, rect.bottom())), None);
                    assert_eq!(loopback_pixel(rect, [320, 200], xy(319.1, 199.1)), Some([319, 199]));
                    assert_eq!(loopback_pixel(rect, [320, 200], xy(297.1, 99.1)), Some([297, 99]));
                    draw(&mut view, &mut textures, vec![button(start, true), button(far, false)], true);
                    let p = packets(&mut cmds);
                    assert_eq!(kinds(&p), ["down", "up"]);
                    assert_eq!(p[0]["contact"], p[1]["contact"]);
                    assert_eq!(p[1]["tap"], false);
                    assert_eq!(p[1]["y"], 135);

                    draw(
                        &mut view,
                        &mut textures,
                        vec![
                            button(start, true),
                            Event::PointerMoved(far),
                            Event::PointerMoved(start),
                            button(start, false),
                        ],
                        true,
                    );
                    let p = packets(&mut cmds);
                    assert_eq!(kinds(&p), ["down", "move", "move", "up"]);
                    assert_eq!(p[1]["y"], 135);
                    assert_eq!(p[2]["y"], 100);
                    assert_eq!(p[3]["tap"], false);

                    draw(
                        &mut view,
                        &mut textures,
                        vec![button(start, true), button(right, false), button(start, false)],
                        true,
                    );
                    assert_eq!(kinds(&packets(&mut cmds)), ["down", "cancel"]);
                    draw(
                        &mut view,
                        &mut textures,
                        vec![button(start, true), button(start, true), button(start, false)],
                        true,
                    );
                    assert_eq!(kinds(&packets(&mut cmds)), ["down", "cancel"]);
                    // Egui mirror events and another device reusing the finger ID
                    // cannot complete or replace the original, still-drawn owner.
                    draw(
                        &mut view,
                        &mut textures,
                        vec![
                            finger(1, 7, TouchPhase::Start, start),
                            button(start, true),
                            finger(2, 7, TouchPhase::End, start),
                            button(start, false),
                        ],
                        true,
                    );
                    let owned = packets(&mut cmds);
                    assert_eq!(kinds(&owned), ["down"]);
                    draw(&mut view, &mut textures, vec![finger(1, 7, TouchPhase::End, start)], true);
                    let tap = packets(&mut cmds);
                    assert_eq!(kinds(&tap), ["up"]);
                    assert_eq!(tap[0]["tap"], true);
                    assert_eq!(tap[0]["contact"], owned[0]["contact"]);

                    // A navigation between down and up retires the original
                    // drawn contact even when both load-state events arrive together.
                    draw(&mut view, &mut textures, vec![button(start, true)], true);
                    assert_eq!(kinds(&packets(&mut cmds)), ["down"]);
                    state
                        .try_send(ViewerEvent::State { loading: true, can_back: true, can_forward: false })
                        .unwrap();
                    state.try_send(loaded(true)).unwrap();
                    draw(&mut view, &mut textures, vec![button(start, false)], true);
                    assert!(view.can_back && !view.can_forward);
                    assert_eq!(kinds(&packets(&mut cmds)), ["cancel"]);
                    draw(&mut view, &mut textures, vec![button(start, true)], true);
                    assert_eq!(kinds(&packets(&mut cmds)), ["down"]);
                    draw(&mut view, &mut textures, vec![], false);
                    draw(&mut view, &mut textures, vec![button(start, false)], true);
                    assert_eq!(kinds(&packets(&mut cmds)), ["cancel"]);
                }
            });
        }
    }

    #[test]
    fn loopback_viewport_size_dedup_and_retry_state_behave_safely() {
        assert_eq!(
            viewport_size(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), 1.0),
            [1256, 644]
        );
        assert_eq!(
            viewport_size(Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0)), 1.0),
            [320, 200]
        );
        assert_eq!(
            viewport_size(Rect::from_min_size(pos2(0.0, 0.0), vec2(f32::NAN, -1.0)), f32::NAN),
            [1200, 640]
        );

        let png_a = synthetic_png(320, 200);
        let mut dedup = codec::FrameDeduplicator::new();
        let sig = dedup.check([320, 200], &png_a).expect("first frame accepted");
        dedup.record([320, 200], sig);
        assert!(dedup.check([320, 200], &png_a).is_none());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let target = LoopbackTarget::parse("http://127.0.0.1:9090/ui/yacd/?secret=s1").unwrap();
        let (mut view, _cmds, ev_tx, _frames) =
            LoopbackWebView::test_harness(rt.handle().clone(), target, [640, 400]);
        let ctx = egui::Context::default();
        ev_tx.try_send(ViewerEvent::LoadFailed).unwrap();
        view.update(&ctx);
        assert_eq!(view.failure(), Some(ViewerError::LoadFailed));
        assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
        assert!(view.retry_requested);
    }

    // WebKit's load-failed signal is followed by load-changed(FINISHED),
    // and the snapshot mailbox may still contain pixels from the failed load.
    #[test]
    fn load_failure_survives_finished_signal_and_late_snapshot() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for late_state in [false, true] {
            let target = LoopbackTarget::parse("http://127.0.0.1:9090/fixture-old?secret=synthetic").unwrap();
            let (mut view, mut cmds, events, frames) =
                LoopbackWebView::test_harness(rt.handle().clone(), target, [320, 200]);
            let ctx = egui::Context::default();
            let loaded = ViewerEvent::State { loading: false, can_back: true, can_forward: true };
            let redraw = |v: &mut LoopbackWebView| {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| v.update(ui.ctx()));
                crate::test_textures::finish_frame(&ctx, &mut out);
            };
            events.try_send(loaded).unwrap();
            *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
            redraw(&mut view);
            assert!(view.texture.is_some());
            assert!(!view.loading);
            assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
            assert_eq!(cmds.try_recv().unwrap(), json!({"action":"reload"}));
            assert!(view.loading);
            events.try_send(ViewerEvent::LoadFailed).unwrap();
            if late_state {
                events.try_send(loaded).unwrap();
            } else {
                *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
            }
            redraw(&mut view);
            assert_eq!(view.failure(), Some(ViewerError::LoadFailed), "late_state={late_state}");
            assert!(!view.loading && !view.can_back && !view.can_forward);
            assert!(view.texture.is_none());
            assert_eq!(view.input(Press::A), LoopbackInputResult::Consumed);
            assert_eq!(view.input(Press::Lb), LoopbackInputResult::Consumed);
            assert!(cmds.try_recv().is_err());
            assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
            assert!(view.retry_requested);
            assert!(cmds.try_recv().is_err(), "retry is not another command to failed page");

            // Retire the old view and create a different plugin target using
            // independent channels, as the production host does after close.
            assert_eq!(view.input(Press::B), LoopbackInputResult::Close);
            assert_eq!(cmds.try_recv().unwrap(), json!({"action":"dispose"}));
            assert!(events.try_send(loaded).is_err());
            *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
            let next = LoopbackTarget::parse("http://localhost:9091/fixture-new").unwrap();
            let (mut reopened, _new_cmds, new_events, new_frames) =
                LoopbackWebView::test_harness(rt.handle().clone(), next, [320, 200]);
            redraw(&mut reopened);
            assert!(reopened.loading && reopened.texture.is_none() && reopened.failure().is_none());
            assert_eq!(reopened.target().redacted_display(), "localhost:9091/fixture-new");
            new_events.try_send(loaded).unwrap();
            *new_frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::GREEN));
            redraw(&mut reopened);
            assert!(!reopened.loading && reopened.failure().is_none());
            let id = reopened.texture.as_ref().unwrap().id();
            assert_eq!(crate::test_textures::context_resident_image(&ctx, id).unwrap().pixels[0], Color32::GREEN);
        }
    }

    #[test]
    fn load_failure_retires_drawn_contact_before_next_input() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let target = LoopbackTarget::parse("http://localhost:9090/fixture").unwrap();
        let (mut view, mut cmds, events, frames) =
            LoopbackWebView::test_harness(rt.handle().clone(), target, [320, 200]);
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(10.0, 60.0), vec2(320.0, 200.0));
        let button = |pressed| Event::PointerButton {
            pos: rect.center(), button: PointerButton::Primary, pressed,
            modifiers: Default::default(),
        };
        let draw = |v: &mut LoopbackWebView, input| {
            let mut out = ctx.run_ui(egui::RawInput { events: input, ..Default::default() }, |ui| {
                v.update(ui.ctx());
                v.forward_pointer(ui.ctx(), rect, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        };
        events.try_send(ViewerEvent::State { loading: false, can_back: false, can_forward: false }).unwrap();
        *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
        draw(&mut view, vec![button(true)]);
        let down = cmds.try_recv().unwrap();
        assert_eq!(down["data"]["kind"], "down");
        events.try_send(ViewerEvent::LoadFailed).unwrap();
        events.try_send(ViewerEvent::State { loading: false, can_back: false, can_forward: false }).unwrap();
        draw(&mut view, vec![button(false)]);
        let cancelled = cmds.try_recv().unwrap();
        assert_eq!(cancelled["data"]["kind"], "cancel");
        assert_eq!(cancelled["data"]["contact"], down["data"]["contact"]);
        assert!(view.contact.is_none() && view.texture.is_none());
        assert_eq!(view.failure(), Some(ViewerError::LoadFailed));
        assert!(cmds.try_recv().is_err());
    }

    #[test]
    fn disconnected_refresh_stops_pending_and_rejects_late_worker_state() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for worker_exit_event in [false, true] {
            let target = LoopbackTarget::parse("http://localhost:9090/fixture").unwrap();
            let (mut view, mut cmds, events, frames) =
                LoopbackWebView::test_harness(rt.handle().clone(), target, [320, 200]);
            let ctx = egui::Context::default();
            let loaded = ViewerEvent::State { loading: false, can_back: true, can_forward: true };
            let redraw = |v: &mut LoopbackWebView| {
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| v.update(ui.ctx()));
                crate::test_textures::finish_frame(&ctx, &mut out);
            };
            events.try_send(loaded).unwrap();
            *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
            redraw(&mut view);
            let old_texture = view.texture.as_ref().unwrap().id();
            if worker_exit_event {
                assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
                assert_eq!(cmds.try_recv().unwrap(), json!({"action":"reload"}));
                events.try_send(ViewerEvent::Failure(ViewerError::Exited)).unwrap();
            } else {
                cmds.close();
                assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
            }
            events.try_send(ViewerEvent::State { loading: true, can_back: true, can_forward: true }).unwrap();
            *frames.lock().unwrap() = Some(ColorImage::filled([320, 200], Color32::RED));
            redraw(&mut view);
            assert_eq!(view.failure(), Some(ViewerError::Exited));
            assert!(!view.loading && !view.can_back && !view.can_forward);
            assert!(view.texture.is_none() && view.commands.is_none());
            assert!(crate::test_textures::context_resident_image(&ctx, old_texture).is_none());
            assert_eq!(view.input(Press::Y), LoopbackInputResult::Consumed);
            assert!(view.retry_requested);
        }
    }


}
