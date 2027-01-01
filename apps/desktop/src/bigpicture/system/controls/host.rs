use super::{
    Audio, Backend, Backlight, DefaultRoute, Light, MixerSnapshot, Output, RadioRequest, RadioState, Radios,
    RadioError, Target, WifiAp, WifiDisconnectTarget, WifiScanDevice, WifiSnapshot, selectable_bssid,
};
use super::super::audio_mixer::{
    WpctlStatusSnapshot, parse_pactl_list_cards_bluetooth,
    parse_wpctl_status, set_card_profile, set_default_source,
};
use super::super::net_diag::{
    self, WifiNetworkDetails, WifiSecurity, build_nmcli_add_profile_args, build_nmcli_connect_open_args,
    WifiLinkRates, default_network_details::parse_station_rates,
    build_nmcli_delete_uuid_args, build_nmcli_saved_wifi_args,
    build_nmcli_up_uuid_args, build_nmcli_wifi_scan_args, extract_nmcli_added_uuid,
    format_nmcli_passwd_file, parse_nmcli_device_detail, parse_nmcli_saved_wifi,
    parse_nmcli_wifi_scan, validate_wifi_ssid,
};
use super::super::telemetry::{self, Health};
use crate::bigpicture::quick_access::app_volume_target::{
    Intent, PulsePriority, execute_pulse, observe_pulse_inventory, resolve_mixer_inventory,
};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DEFAULT: &str = "@DEFAULT_AUDIO_SINK@";
const DEFAULT_SOURCE: &str = "@DEFAULT_AUDIO_SOURCE@";
const DEFAULT_PULSE_SOURCE: &str = "@DEFAULT_SOURCE@";
const LIMIT: u64 = 512 * 1024;
const SYSFS_LIMIT: usize = 8 * 1024;
const PROC_NET_LIMIT: usize = 512 * 1024;
const PROBE_CACHE_TTL: Duration = Duration::from_millis(1500);
const DEFAULT_CMD_TIMEOUT: Duration = Duration::from_millis(900);
const BT_WRITE_CMD_TIMEOUT: Duration = Duration::from_millis(2500);
const NMCLI_WIFI_CMD_TIMEOUT: Duration = Duration::from_secs(16);
const ODIN3_BACKLIGHT_PATH: &str = "/sys/class/backlight/ae94000.dsi.0";

pub(super) fn command_timeout(tool: &str, args: &[&str]) -> Duration {
    let is_bt_write = (tool == "bluetoothctl" && args.first() == Some(&"power"))
        || (tool == "rfkill"
            && args.first().is_some_and(|a| matches!(*a, "unblock" | "block"))
            && args.get(1) == Some(&"bluetooth"));
    let is_nmcli_wifi_op = matches!(tool, "/usr/bin/nmcli" | "nmcli")
        && (args.contains(&"connect")
            || args.contains(&"up")
            || args.contains(&"delete")
            || args.contains(&"disconnect")
            || args.windows(2).any(|w| w == ["--rescan", "yes"]));
    if is_nmcli_wifi_op {
        NMCLI_WIFI_CMD_TIMEOUT
    } else if is_bt_write {
        BT_WRITE_CMD_TIMEOUT
    } else {
        DEFAULT_CMD_TIMEOUT
    }
}

/// Ephemeral `0o600` tmpfs file under `$XDG_RUNTIME_DIR` for `nmcli ... passwd-file <path>`.
/// Zeroed and unlinked immediately on [`Drop`] so Wi-Fi PSKs never appear in argv or persist on disk.
struct EphemeralPasswdFile {
    path: PathBuf,
    len: usize,
}

impl EphemeralPasswdFile {
    fn create(psk: &str) -> Result<Self, &'static str> {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let payload = format_nmcli_passwd_file(psk)?;
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let uid = unsafe { libc::geteuid() };
                PathBuf::from(format!("/run/user/{uid}"))
            });
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = runtime_dir.join(format!("aurora-nm-psk-{}-{seq}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| "Failed to create secure temporary credential file")?;
        if file.write_all(payload.as_bytes()).is_err() || file.sync_all().is_err() {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err("Failed to write secure temporary credential file");
        }
        Ok(Self { path, len: payload.len() })
    }

    fn path_str(&self) -> Option<&str> {
        self.path.to_str()
    }
}

impl Drop for EphemeralPasswdFile {
    fn drop(&mut self) {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        if let Ok(mut file) = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            let zeros = vec![0u8; self.len.max(64)];
            let _ = file.write_all(&zeros);
            let _ = file.flush();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn sane_sysfs_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 128
        && !name.contains('/')
        && !name.chars().any(char::is_control)
}

fn read_sysfs_bounded(path: &Path, max_bytes: usize) -> Option<String> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let mut buf = Vec::with_capacity(max_bytes.min(256));
    file.take((max_bytes as u64).saturating_add(1)).read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

const POWER_SUPPLY_LIMIT: usize = 32;

// Only a complete directory walk can prove that no system battery is present.
// Keep at most 32 names; the next entry is evidence of an incomplete sample.
fn bounded_power_supply_names(
    entries: impl IntoIterator<Item = Option<String>>,
) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for entry in entries {
        if names.len() == POWER_SUPPLY_LIMIT {
            return None;
        }
        let name = entry?;
        if !sane_sysfs_name(&name) {
            return None;
        }
        names.push(name);
    }
    names.sort_unstable();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return None;
    }
    Some(names)
}

fn scan_power_supplies() -> Option<Vec<String>> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    bounded_power_supply_names(entries.map(|entry| entry.ok()?.file_name().into_string().ok()))
}

fn brightnessctl_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| super::super::command_exists("brightnessctl"))
}

fn resolve_tool_path(tool: &str) -> &str {
    fn cached(slot: &'static OnceLock<String>, name: &str, usr_bin: &str) -> &'static str {
        slot.get_or_init(|| {
            if Path::new(usr_bin).is_file() {
                usr_bin.to_owned()
            } else {
                name.to_owned()
            }
        })
        .as_str()
    }
    static PACTL: OnceLock<String> = OnceLock::new();
    static WPCTL: OnceLock<String> = OnceLock::new();
    static RFKILL: OnceLock<String> = OnceLock::new();
    static BLUETOOTHCTL: OnceLock<String> = OnceLock::new();
    static BRIGHTNESSCTL: OnceLock<String> = OnceLock::new();
    match tool {
        "pactl" => cached(&PACTL, "pactl", "/usr/bin/pactl"),
        "wpctl" => cached(&WPCTL, "wpctl", "/usr/bin/wpctl"),
        "rfkill" => cached(&RFKILL, "rfkill", "/usr/bin/rfkill"),
        "bluetoothctl" => cached(&BLUETOOTHCTL, "bluetoothctl", "/usr/bin/bluetoothctl"),
        "brightnessctl" => cached(&BRIGHTNESSCTL, "brightnessctl", "/usr/bin/brightnessctl"),
        other => other,
    }
}

/// A second local witness for the selected netdevice. The same display
/// name after removal/rename does not identify the same kernel link.
#[derive(Debug, PartialEq, Eq)]
struct KernelLinkPort {
    ifindex: u32,
    address: Option<String>,
    permanent_address: Option<String>,
}

fn kernel_link_port(raw: &str, device: &str) -> Option<KernelLinkPort> {
    use serde_json::Value;
    let rows = serde_json::from_str::<Vec<Value>>(raw).ok()?;
    let [row] = rows.as_slice() else { return None };
    if row["ifname"].as_str()? != device {
        return None;
    }
    let ifindex = u32::try_from(row["ifindex"].as_u64()?).ok().filter(|index| *index != 0)?;
    let flags = row["flags"].as_array()?;
    for required in ["UP", "LOWER_UP"] {
        if !flags.iter().any(|flag| flag.as_str() == Some(required)) {
            return None;
        }
    }
    // Link addresses stay on the worker and are useful corroboration,
    // not labels or an excuse to match a different interface.
    let address = |field: &str| -> Option<Option<String>> {
        let Some(value) = row.get(field) else { return Some(None) };
        let text = value.as_str()?;
        (!text.is_empty() && text.len() <= 64 && text.bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b':'))
            .then(|| Some(text.to_ascii_lowercase()))
    };
    Some(KernelLinkPort { ifindex, address: address("address")?, permanent_address: address("permaddr")? })
}

#[derive(Debug, PartialEq)]
struct KernelDefaultRoute {
    device: String,
    // A change of gateway, metrics, or selected route facts is a torn read,
    // even when the interface name happens to stay the same.
    fingerprint: serde_json::Value,
}

fn builtin_route_table(value: &serde_json::Value, name: &str, id: u64) -> bool {
    value.as_u64() == Some(id)
        || value.as_str().is_some_and(|s| s == name || s.parse::<u64>().ok() == Some(id))
}

/// Only the ordinary local -> main -> default routing policy is representable
/// as a single system-default interface per IP family. A VPN/policy rule with
/// selectors is not equivalent to a selected Internet settings row.
#[cfg(test)]
fn simple_default_policy(raw: &str, ipv6: bool) -> bool {
    default_policy_shape(raw, ipv6).is_some()
}

fn default_policy_shape(raw: &str, ipv6: bool) -> Option<usize> {
    use serde_json::Value;
    let rules = serde_json::from_str::<Vec<Value>>(raw).ok()?;
    let ordinary = [(0, "local", 255), (32766, "main", 254), (32767, "default", 253)];
    // Linux normally omits the empty 'default' rule in the IPv6 family.
    ((rules.len() == 3 || (ipv6 && rules.len() == 2))
        && rules.iter().zip(ordinary).all(|(rule, (priority, name, table))| {
            rule.as_object().is_some_and(|fields| fields.keys().all(|key| matches!(
                key.as_str(), "priority" | "src" | "dst" | "table" | "protocol"
            )))
                && rule["priority"].as_u64() == Some(priority)
                && rule["src"].as_str() == Some("all")
                && rule.get("dst").is_none_or(|dst| dst.as_str() == Some("all"))
                && rule.get("protocol").is_none_or(|p| p.as_str() == Some("kernel"))
                && builtin_route_table(&rule["table"], name, table)
        })).then_some(rules.len())
}

#[cfg(test)]
fn kernel_default_route(raw: &str, ipv6: bool) -> Option<KernelDefaultRoute> {
    match kernel_default_observation(raw, ipv6) {
        DefaultRoute::Present(route) => Some(route),
        _ => None,
    }
}

fn kernel_default_observation(raw: &str, ipv6: bool) -> DefaultRoute<KernelDefaultRoute> {
    let Ok(routes) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else {
        return DefaultRoute::Unknown;
    };
    // Only a literal empty route inventory can prove absence. Nonempty but
    // unsupported, ambiguous, or unselected routes are not evidence of absence.
    if routes.is_empty() { DefaultRoute::VerifiedAbsent }
    else { select_kernel_default(&routes, ipv6).into() }
}

fn select_kernel_default(routes: &[serde_json::Value], ipv6: bool) -> Option<KernelDefaultRoute> {
    use serde_json::Value;
    let mut best = None::<(u32, &Value, &str)>;
    let mut tied = false;
    for route in routes {
        let fields = route.as_object()?;
        let table = route.get("table");
        // A fallback/local default would require modelling another table;
        // never endorse a main-table route on incomplete policy evidence.
        if table.is_some_and(|t| builtin_route_table(t, "local", 255)
            || builtin_route_table(t, "default", 253))
        {
            return None;
        }
        if table.is_some_and(|t| !builtin_route_table(t, "main", 254)) {
            // Tables with no lookup rule are not candidates. Require an
            // actual table label to distinguish them from the main table.
            let table = table?;
            if !table.is_u64() && !table.as_str().is_some_and(|s| !s.is_empty()) {
                return None;
            }
            continue;
        }
        let prefix = if ipv6 { "::/0" } else { "0.0.0.0/0" };
        if !matches!(route["dst"].as_str(), Some("default"))
            && route["dst"].as_str() != Some(prefix)
        {
            return None;
        }
        // Fail closed for on-link ambiguity, source/TOS rules, multipath,
        // nexthop IDs and policy-specific route fields. The normal FIB metric
        // is actual routing evidence, unrelated to a link's negotiated speed.
        if fields.keys().any(|key| !matches!(
            key.as_str(), "type" | "dst" | "table" | "gateway" | "dev" | "protocol"
                | "prefsrc" | "metric" | "flags" | "pref" | "scope" | "expires" | "mtu"
                | "advmss" | "hoplimit"
        ))
            || !route.get("type").is_none_or(|kind| kind.as_str() == Some("unicast"))
            || !route.get("flags").is_none_or(|flags| flags.as_array().is_some_and(Vec::is_empty))
        {
            return None;
        }
        let device = route["dev"].as_str().filter(|d| net_diag::is_valid_net_device(d))?;
        let metric = match route.get("metric") {
            None => 0, // ip omits an unset RTA_PRIORITY
            Some(value) => u32::try_from(value.as_u64()?).ok()?,
        };
        match best {
            None => best = Some((metric, route, device)),
            Some((previous, ..)) if metric < previous => {
                best = Some((metric, route, device));
                tied = false;
            }
            Some((previous, ..)) if metric == previous => tied = true,
            _ => {}
        }
    }
    let (_, route, device) = best?;
    if tied {
        return None;
    }
    let mut fingerprint = route.as_object()?.clone();
    // IPv6 router advertisements count down this lifetime between two
    // otherwise identical FIB replies. The outer worker owns the short TTL.
    fingerprint.remove("expires");
    Some(KernelDefaultRoute { device: device.to_owned(), fingerprint: Value::Object(fingerprint) })
}

pub(super) trait Executor {
    fn begin(&mut self, _deadline: Instant) {}
    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String>;
    fn track_output_policy(&self) -> bool { false } // fast read-only and test executors opt out
    fn qam_pulse_peer(&self) -> Option<(String, u64, u64)> { None }
    fn invalidate_radio_cache(&mut self) {}
    fn sleep_settle(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn ssh_env_active(&self) -> bool {
        false
    }
    fn read_proc_net_tcp(&mut self, path: &str) -> Option<String> {
        self.command("/usr/bin/cat", &[path])
    }
    fn list_power_supplies(&mut self) -> Option<Vec<String>> {
        self.command("/usr/bin/ls", &["-1", "--", "/sys/class/power_supply"])
            .and_then(|s| bounded_power_supply_names(s.lines().map(|name| Some(name.to_owned()))))
    }
    fn read_power_supply_field(&mut self, name: &str, field: &str) -> Option<String> {
        self.command("/usr/bin/cat", &[&format!("/sys/class/power_supply/{name}/{field}")])
    }
}

pub(super) fn ssh_env_present(
    connection: Option<&std::ffi::OsStr>,
    client: Option<&std::ffi::OsStr>,
    tty: Option<&std::ffi::OsStr>,
) -> bool {
    [connection, client, tty].into_iter().flatten().any(|v| !v.is_empty())
}

pub(super) struct Timed {
    runtime: tokio::runtime::Runtime,
    deadline: Instant,
    rfkill_cache: Option<(Instant, Option<String>)>,
    bt_show_cache: Option<(Instant, Option<String>)>,
}

impl Timed {
    fn exec_command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        use std::process::Stdio;
        use tokio::{io::AsyncReadExt, process::Command, time::timeout};

        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        let resolved = resolve_tool_path(tool);
        self.runtime.block_on(async {
            let mut child = Command::new(resolved)
                .args(args)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .ok()?;
            let result = timeout(remaining.min(command_timeout(tool, args)), async {
                let mut bytes = Vec::new();
                child.stdout.take()?.take(LIMIT + 1).read_to_end(&mut bytes).await.ok()?;
                if bytes.len() as u64 > LIMIT || !child.wait().await.ok()?.success() {
                    return None;
                }
                String::from_utf8(bytes).ok()
            })
            .await;
            if let Ok(Some(output)) = result {
                return Some(output);
            }
            // On timeout or excessive output, terminate and reap only our
            // own child. kill_on_drop is the last resort if reaping stalls.
            let _ = child.start_kill();
            let _ = timeout(Duration::from_millis(150), child.wait()).await;
            None
        })
    }
}

impl Executor for Timed {
    fn track_output_policy(&self) -> bool { true }
    fn qam_pulse_peer(&self) -> Option<(String, u64, u64)> {
        let local = settings_output_peer()?;
        if std::env::var_os("PULSE_SERVER").is_some_and(|server| server.as_os_str() != std::ffi::OsStr::new(local.0.as_str())) {
            return None; // a different default frontend namespace is not this route
        }
        Some(local)
    }
    fn begin(&mut self, deadline: Instant) {
        self.deadline = deadline;
    }
    fn invalidate_radio_cache(&mut self) {
        self.rfkill_cache = None;
        self.bt_show_cache = None;
    }
    fn ssh_env_active(&self) -> bool {
        ssh_env_present(
            std::env::var_os("SSH_CONNECTION").as_deref(),
            std::env::var_os("SSH_CLIENT").as_deref(),
            std::env::var_os("SSH_TTY").as_deref(),
        )
    }
    fn read_proc_net_tcp(&mut self, path: &str) -> Option<String> {
        if !matches!(path, "/proc/net/tcp" | "/proc/net/tcp6") {
            return None;
        }
        read_sysfs_bounded(Path::new(path), PROC_NET_LIMIT)
    }
    fn list_power_supplies(&mut self) -> Option<Vec<String>> {
        // A first USB-only scan must not hide a later or renumbered battery.
        scan_power_supplies()
    }
    fn read_power_supply_field(&mut self, name: &str, field: &str) -> Option<String> {
        if !sane_sysfs_name(name) || !sane_sysfs_name(field) {
            return None;
        }
        let path = Path::new("/sys/class/power_supply").join(name).join(field);
        read_sysfs_bounded(&path, SYSFS_LIMIT)
    }
    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        // Deduplicate read-only rfkill & bluetoothctl probes shared between
        // read_radios() and telemetry::collect() within the same poll window.
        if tool == "rfkill" && args == ["-n", "-o", "TYPE,SOFT,HARD"] {
            if let Some((at, ref cached)) = self.rfkill_cache
                && at.elapsed() < PROBE_CACHE_TTL
            {
                return cached.clone();
            }
            let out = self.exec_command(tool, args);
            self.rfkill_cache = Some((Instant::now(), out.clone()));
            return out;
        }
        if tool == "bluetoothctl" && args == ["show"] {
            if let Some((at, ref cached)) = self.bt_show_cache
                && at.elapsed() < PROBE_CACHE_TTL
            {
                return cached.clone();
            }
            let out = self.exec_command(tool, args);
            self.bt_show_cache = Some((Instant::now(), out.clone()));
            return out;
        }
        // Any radio mutation invalidates cached read-only probes so post-write
        // readback always observes fresh hardware state.
        if matches!(tool, "rfkill" | "bluetoothctl")
            || (tool == "/usr/bin/nmcli" && args.contains(&"radio") && (args.contains(&"on") || args.contains(&"off")))
        {
            self.rfkill_cache = None;
            self.bt_show_cache = None;
        }
        self.exec_command(tool, args)
    }
}

pub(super) struct Host<E> {
    pub(super) exec: E,
}
pub(super) type Live = Host<Timed>;

use super::super::audio_mixer::{
    AudioOutputDevice, AudioUiPrefs, ReplugPlan, USB_WITNESS_MARKER, clamp_volume_to_ceiling,
    hotplug_volume, same_returned_output, usb_physical_witness,
};
#[cfg(not(test))]
use super::super::audio_mixer::{HeadphoneUnplugGuard, HotplugWork};

// All output mutations, including the exceptional shared-port recovery, pass the
// same gate. A user write either invalidates the recovery or runs after it and wins.
#[derive(Default)]
struct OutputWrites { last_mute: Option<(Target, std::sync::Weak<()>)> }
static OUTPUT_WRITES: std::sync::Mutex<OutputWrites> = std::sync::Mutex::new(OutputWrites { last_mute: None });
static OUTPUT_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(super) fn settings_output_epoch() -> u64 {
    OUTPUT_EPOCH.load(Ordering::Acquire)
}

/// Existing local native Pulse socket, not an inherited remote server alias.
fn settings_output_peer() -> Option<(String,u64,u64)> {
    use std::os::unix::fs::{FileTypeExt,MetadataExt};
    let runtime=std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    if !runtime.is_absolute(){return None;}
    let root=std::fs::symlink_metadata(&runtime).ok()?;
    let socket=runtime.join("pulse").join("native");
    let meta=std::fs::symlink_metadata(&socket).ok()?;
    if !root.is_dir() || !meta.file_type().is_socket() || meta.uid()!=root.uid(){return None;}
    Some((format!("unix:{}",socket.to_str()?),meta.dev(),meta.ino()))
}
#[derive(Clone, Debug, Eq, PartialEq)]
enum PhysicalWitness {
    None,
    Unique(String),
    Ambiguous(String),
}

struct AudioObservation {
    audio: Audio,
    current_witness: PhysicalWitness,
    witnesses: Vec<PhysicalWitness>,
}

impl AudioObservation {
    fn unwitnessed(audio: Audio) -> Self {
        let len = audio.outputs.len();
        Self {
            audio,
            current_witness: PhysicalWitness::None,
            witnesses: vec![PhysicalWitness::None; len],
        }
    }
}

struct RouteSample {
    active: AudioOutputDevice,
    epoch: u64,
    inventory: Vec<Output>,
    witnesses: Vec<PhysicalWitness>,
    target: Target,
    target_witness: PhysicalWitness,
}
thread_local! {
    static OUTPUT_SAMPLE: std::cell::RefCell<Option<RouteSample>> = const { std::cell::RefCell::new(None) };
}

fn same_physical_analog_sink(a: &Target, b: &Target) -> bool {
    matches!((a, b), (Target::PulsePort { name: an, index: ai, port: ap },
        Target::PulsePort { name: bn, index: bi, port: bp }) if an == bn && ai == bi && ap != bp)
}

// Device identity includes the Pulse index and port, or the Wire serial, plus
// any verified unique USB physical witness. Never restore to a recycled node
// under the same display label or non-unique USB Pulse name.
fn route_key(target: &Target) -> String { format!("{target:?}") }

fn route_key_with_witness(target: &Target, witness: &PhysicalWitness) -> String {
    match witness {
        PhysicalWitness::Unique(token) => format!("{target:?}{USB_WITNESS_MARKER}{token}"),
        PhysicalWitness::None | PhysicalWitness::Ambiguous(_) => route_key(target),
    }
}

// None means the inventory is incomplete/ambiguous, not "unplugged".
fn returning_target(
    outputs: &[Output],
    witnesses: &[PhysicalWitness],
    current: &Target,
    previous: &AudioOutputDevice,
    old_key: &str,
) -> Option<Option<Target>> {
    if outputs.len() != witnesses.len() || !outputs.iter().any(|o| &o.target == current) {
        return None;
    }
    let old_usb = usb_physical_witness(old_key);
    let mut found = None;
    for (o, witness) in outputs.iter().zip(witnesses) {
        if let PhysicalWitness::Ambiguous(token) = witness
            && old_usb == Some(token.as_str())
        {
            return None;
        }
        // Only identity fields of this conversion are consulted. Volume and
        // mute are read separately from the live endpoint before any mutation.
        let Some(identity) = super::output_to_mixer_device(o, 0, false) else { continue; };
        if same_returned_output(previous, &identity, old_key, &route_key_with_witness(&o.target, witness)) {
            if found.is_some() {
                return None;
            }
            found = Some(o.target.clone());
        }
    }
    Some(found)
}

#[cfg(not(test))]
impl HeadphoneUnplugGuard {
    pub(in crate::bigpicture::system) fn host_witness(output: &AudioOutputDevice) -> (String, u64) {
        let epoch = OUTPUT_EPOCH.load(Ordering::Acquire);
        OUTPUT_SAMPLE.with(|sample| sample.borrow().as_ref()
            .filter(|s| &s.active == output && s.epoch == epoch)
            .map(|s| (route_key_with_witness(&s.target, &s.target_witness), s.epoch))
            .unwrap_or_else(|| (String::new(), epoch)))
    }

    pub(in crate::bigpicture::system) fn return_presence(
        speaker: &AudioOutputDevice,
        previous: &AudioOutputDevice,
        old_key: &str,
        epoch: u64,
    ) -> Option<bool> {
        OUTPUT_SAMPLE.with(|s| {
            let s = s.borrow();
            let sample = s.as_ref()?;
            if &sample.active != speaker || sample.epoch != epoch {
                return None;
            }
            returning_target(&sample.inventory, &sample.witnesses, &sample.target, previous, old_key)
                .map(|t| t.is_some())
        })
    }

    pub(in crate::bigpicture::system) fn queue_hotplug(work: HotplugWork, lifetime: std::sync::Weak<()>) -> bool {
        type Work = (HotplugWork, std::sync::Weak<()>, Instant);
        static QUEUE: OnceLock<Option<std::sync::mpsc::SyncSender<Work>>> = OnceLock::new();
        let queue = QUEUE.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::sync_channel::<Work>(1);
            std::thread::Builder::new().name("bp-audio-replug".into()).spawn(move || {
                while let Ok((work, alive, until)) = rx.recv() {
                    if alive.strong_count() == 0 || Instant::now() >= until { continue; }
                    let Some(mut host) = Live::new() else { continue; };
                    host.begin(until);
                    // Never hold State's mutex during probing or mixer I/O.
                    let mut writes = OUTPUT_WRITES.lock().unwrap_or_else(|e| e.into_inner());
                    let current = OUTPUT_EPOCH.load(Ordering::Acquire);
                    let valid = || alive.strong_count() != 0 && Instant::now() < until;
                    match work {
                        HotplugWork::Speakers { key, observed, epoch, mute } if current == epoch => {
                            let (changed, receipt) = host.protect_speakers(&key, &observed, mute, valid, AudioUiPrefs::load_from_disk);
                            if changed {
                                OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
                                writes.last_mute = receipt.map(|target| (target, alive.clone()));
                            }
                        }
                        HotplugWork::Return{previous,personal_key,speaker_key,epoch} if current==epoch => {
                            let receipt=writes.last_mute.as_ref().filter(|(_,o)|o.ptr_eq(&alive)).map(|(t,_)|t);
                            if host.restore_route(&previous,&personal_key,&speaker_key,receipt,valid,AudioUiPrefs::load_from_disk) {
                                OUTPUT_EPOCH.fetch_add(1,Ordering::AcqRel);
                            }
                        }
                        HotplugWork::Personal(plan) if current == plan.write_epoch => {
                            // ANY external/manual write removed this receipt, even a mute on the same sink.
                            let receipt = writes.last_mute.as_ref().filter(|(_, owner)| owner.ptr_eq(&alive)).map(|(t, _)| t);
                            if host.restore_replug(&plan, receipt, valid, AudioUiPrefs::load_from_disk) {
                                OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
                                writes.last_mute = None;
                            }
                        }
                        _ => {}
                    }
                }
            }).ok()?;
            Some(tx)
        });
        queue.as_ref().is_some_and(|tx|
            tx.try_send((work, lifetime, Instant::now() + Duration::from_millis(1500))).is_ok())
    }
}

impl<E: Executor> Host<E> {
    fn protect_speakers(
        &mut self,
        key: &str,
        observed: &AudioOutputDevice,
        want_mute: bool,
        fresh: impl Fn() -> bool,
        mut preferences: impl FnMut() -> AudioUiPrefs,
    ) -> (bool, Option<Target>) {
        if !fresh() {
            return (false, None);
        }
        let Some(before) = self.physical_audio_observation() else {
            return (false, None);
        };
        let target = &before.audio.current.target;
        let Some(dev) = super::output_to_mixer_device(&before.audio.current, before.audio.volume, before.audio.muted)
            else { return (false, None); };
        if route_key_with_witness(target, &before.current_witness) != key
            || dev != *observed
            || dev.device_kind != super::super::audio_mixer::AudioDeviceKind::BuiltInSpeakers
        {
            return (false, None);
        }
        let mut changed = false;
        let mut receipt = None;
        let mut level = before.audio.volume;
        if want_mute && !before.audio.muted && preferences().auto_mute_on_unplug && fresh() {
            let muted = self.write(target, "set-sink-mute", "1");
            changed = muted;
            // Even if muting was refused, lower an unsafe level on the still
            // verified speaker. Never use a stale read to touch a new route.
            let Some(after) = self.physical_audio() else {
                return (changed, None);
            };
            if after.current.target != *target {
                return (changed, None);
            }
            level = after.volume;
            if muted && after.muted && after.volume == before.audio.volume {
                receipt = Some(target.clone());
            }
        }
        let safe = hotplug_volume(level, preferences().max_safe_volume_pct);
        if u16::from(safe) < level && fresh() {
            changed |= self.write(target, "set-sink-volume", &format!("{safe}%"));
        }
        (changed, receipt)
    }

    // Only the full passive hotplug lane can reach this operation. The fast
    // first-frame reader cannot enqueue writes. Never select by a label/id alone.
    fn restore_route(
        &mut self,
        previous: &AudioOutputDevice,
        old_key: &str,
        speaker_key: &str,
        owned_mute: Option<&Target>,
        fresh: impl Fn() -> bool,
        mut preferences: impl FnMut() -> AudioUiPrefs,
    ) -> bool {
        let Some(owned) = owned_mute else {
            return false;
        };
        let prefs = preferences();
        if !fresh() || !prefs.auto_mute_on_unplug || route_key(owned) != speaker_key {
            return false;
        }
        let Some(before) = self.physical_audio_observation() else {
            return false;
        };
        let speaker = &before.audio.current.target;
        if speaker != owned
            || !before.audio.muted
            || !super::output_to_mixer_device(&before.audio.current, before.audio.volume, before.audio.muted)
                .is_some_and(|dev| dev.device_kind == super::super::audio_mixer::AudioDeviceKind::BuiltInSpeakers)
        {
            return false;
        }
        let Some(Some(target)) = returning_target(
            &before.audio.outputs,
            &before.witnesses,
            speaker,
            previous,
            old_key,
        ) else {
            return false;
        };
        if target == *speaker {
            return false;
        }
        let target_witness = before
            .audio
            .outputs
            .iter()
            .zip(&before.witnesses)
            .find(|(o, _)| o.target == target)
            .map(|(_, w)| w.clone())
            .unwrap_or(PhysicalWitness::None);
        let shared = same_physical_analog_sink(speaker, &target);
        let read = |host: &mut Self| -> Option<u16> {
            if shared {
                let a = host.pulse()?;
                return (a.current.target == *speaker && a.muted).then_some(a.volume);
            }
            match &target {
                Target::Pulse { name, .. } | Target::PulsePort { name, .. } => {
                    let data = host
                        .exec
                        .command("pactl", &["--format=json", "list", "sinks"])?;
                    let a = pulse_snapshot_detailed(name, &data)?;
                    (a.audio.current.target == target && a.current_witness == target_witness)
                        .then_some(a.audio.volume)
                }
                Target::Wire { id, .. } => {
                    let id = id.to_string();
                    let probe =
                        |host: &mut Self| wire_output(&host.exec.command("wpctl", &["inspect", &id])?);
                    if probe(host)?.target != target {
                        return None;
                    }
                    let (n, _) = wire_levels(&host.exec.command("wpctl", &["get-volume", &id])?)?;
                    (probe(host)?.target == target).then_some(n)
                }
            }
        };
        let Some(level) = read(self) else {
            return false;
        };
        let ceiling = hotplug_volume(level, prefs.max_safe_volume_pct);
        let mut changed = false;
        if level > u16::from(ceiling) {
            if !fresh() || !self.write(&target, "set-sink-volume", &format!("{ceiling}%")) {
                return false;
            }
            changed = true;
        }
        let Some(level) = read(self) else {
            return changed;
        };
        let prefs = preferences();
        if !fresh()
            || !prefs.auto_mute_on_unplug
            || level > u16::from(hotplug_volume(level, prefs.max_safe_volume_pct))
        {
            return changed;
        }
        let Some(check) = self.physical_audio_observation() else {
            return changed;
        };
        if !check.audio.muted
            || check.audio.current.target != *speaker
            || returning_target(
                &check.audio.outputs,
                &check.witnesses,
                speaker,
                previous,
                old_key,
            ) != Some(Some(target.clone()))
            || !fresh()
        {
            return changed;
        }
        // Do not unmute either endpoint. A shared jack can undo only this
        // guard's mute after the *next observed default* confirms the route.
        let selected = match &target {
            Target::PulsePort { name, port, .. } if shared => {
                self.exec.command("pactl", &["set-sink-port", name, port])
            }
            Target::Pulse { name, .. } | Target::PulsePort { name, .. } => {
                self.exec.command("pactl", &["set-default-sink", name])
            }
            Target::Wire { id, .. } => self
                .exec
                .command("wpctl", &["set-default", &id.to_string()]),
        };
        selected.is_some() || changed
    }

    // Only called for a one-shot guard intent, never from an audio/levels read.
    fn restore_replug(&mut self, plan: &ReplugPlan, last_mute: Option<&Target>,
        fresh: impl Fn() -> bool, mut preferences: impl FnMut() -> AudioUiPrefs) -> bool
    {
        if !fresh() { return false; }
        let Some(actual) = self.physical_audio_observation() else { return false; };
        let Some(dev) = super::output_to_mixer_device(&actual.audio.current, actual.audio.volume, actual.audio.muted)
            else { return false; };
        let target = &actual.audio.current.target;
        if route_key_with_witness(target, &actual.current_witness) != plan.personal_key
            || dev != plan.observed
            || !dev.device_kind.protects_speaker_fallback()
        {
            return false;
        }
        let owned_port_mute = last_mute.is_some_and(|old|
            route_key(old) == plan.speaker_key && same_physical_analog_sink(old, target));
        let prefs = preferences();
        let (volume, unmute) = plan.levels(prefs.max_safe_volume_pct, owned_port_mute, prefs.auto_mute_on_unplug);
        let ceiling = hotplug_volume(actual.audio.volume, prefs.max_safe_volume_pct);
        let volume = volume.or_else(|| (u16::from(ceiling) < actual.audio.volume).then_some(ceiling));
        let mut changed = false;
        if owned_port_mute && plan.protected && prefs.auto_mute_on_unplug && plan.previous.muted && !dev.muted && fresh() {
            if !self.write(target, "set-sink-mute", "1") { return false; }
            changed = true;
            let after = self.physical_audio();
            if !after.is_some_and(|a| a.current.target == *target && a.muted && a.volume == actual.audio.volume) { return true; }
        }
        if let Some(level) = volume {
            if !fresh() || !self.write(target, "set-sink-volume", &format!("{level}%")) { return false; }
            changed = true;
        }
        if unmute && fresh() {
            // Re-read even when no level write was needed; a moved route, lower live ceiling
            // or disabled preference must never cause a stale unmute.
            let Some(now) = self.physical_audio() else { return changed; };
            let prefs = preferences();
            if prefs.auto_mute_on_unplug && now.current.target == *target && now.muted
                && now.volume == volume.map(u16::from).unwrap_or(actual.audio.volume)
                && now.volume <= u16::from(hotplug_volume(u16::MAX, prefs.max_safe_volume_pct))
                && fresh()
            {
                changed |= self.write(target, "set-sink-mute", "0");
            }
        }
        changed
    }
}

#[cfg(test)]
mod hotplug_tests {
    use super::*;

    struct Synthetic { port: &'static str, volume: u16, mute: bool, writes: Vec<String> }
    impl Executor for Synthetic {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            if tool != "pactl" { return None; }
            match args {
                ["get-default-sink"] => Some("alsa_output.synthetic".into()),
                ["--format=json", "list", "sinks"] => Some(serde_json::json!([{
                    "index": 7, "name": "alsa_output.synthetic", "active_port": self.port,
                    "description": self.port, "mute": self.mute,
                    "ports": [{"name":"analog-output-speaker","availability":"yes"},{"name":"analog-output-headphones","availability":"yes"}],
                    "volume": {"mono": {"value_percent": format!("{}%", self.volume)}}
                }]).to_string()),
                ["set-sink-port","alsa_output.synthetic","analog-output-headphones"]=>{
                    self.port="analog-output-headphones";self.writes.push("route:headphones".into());Some(String::new())
                }
                ["set-sink-mute", "alsa_output.synthetic", level] => {
                    self.mute = *level == "1"; self.writes.push(format!("mute:{level}")); Some(String::new())
                }
                ["set-sink-volume", "alsa_output.synthetic", level] => {
                    self.volume = level.strip_suffix('%')?.parse().ok()?;
                    self.writes.push(format!("volume:{level}")); Some(String::new())
                }
                _ => None,
            }
        }
    }

    #[test]
    fn w53_m33f_mono_host_readback_never_exposes_virtual_levels_and_preserves_unplug() {
        use super::super::{State, Report, Request};
        const BT: &str = "bluez_output.synthetic_a.a2dp";
        const SP: &str = "alsa_output.internal.speaker";
        const IN: &str = "aurora.accessibility.mono.17-3.in";
        struct Fixture {
            default: &'static str, speaker_level: u16, speaker_mute: bool,
            writes: Vec<String>, wire_reads: usize, text_path: bool,
        }
        impl Executor for Fixture {
            fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
                if tool == "wpctl" { self.wire_reads += 1; return None; }
                if tool != "pactl" { return None; }
                let row = |index, name, label, level, mute| serde_json::json!({
                    "index":index, "name":name, "description":label, "mute":mute,
                    "volume":{"mono":{"value_percent":format!("{level}%")}}, "properties":{"object.serial":index},
                });
                match args {
                    ["get-default-sink"] => Some(self.default.into()),
                    ["--format=json", "list", "sinks"] if !self.text_path => Some(serde_json::json!([
                        row(1, BT, "Bluetooth A", 65, false),
                        row(2, SP, "Built-in Speakers", self.speaker_level, self.speaker_mute),
                        row(3, IN, "Aurora Mono Audio", 100, false),
                    ]).to_string()),
                    ["list","short","sinks"] => Some(format!("1 {BT}\n2 {SP}\n3 {IN}\n")),
                    ["set-sink-mute", SP, "1"] => {
                        self.speaker_mute = true; self.writes.push("speaker mute".into()); Some(String::new())
                    }
                    ["set-sink-volume", SP, value] => {
                        self.speaker_level = value.strip_suffix('%')?.parse().ok()?;
                        self.writes.push(format!("speaker {value}")); Some(String::new())
                    }
                    ["set-sink-volume" | "set-sink-mute" | "set-default-sink", ..] =>
                        panic!("unrequested/virtual write: {args:?}"),
                    _ => None,
                }
            }
        }
        let mut host = Host { exec: Fixture { default: BT, speaker_level: 140,
            speaker_mute:false, writes:vec![], wire_reads:0, text_path:false } };
        let mut state = State::default();
        state.audio_prefs_override = Some(AudioUiPrefs {auto_mute_on_unplug:true,
            max_safe_volume_pct:75, ..Default::default()});
        let read = |s: &mut State, h: &mut Host<Fixture>| {
            s.queued.read_audio = true;
            let job=s.next();
            let report=super::super::execute(h,&job,||true);
            s.complete(report);
        };
        read(&mut state, &mut host);
        assert!(state.queued.audio.is_none());
        assert_eq!(state.cached().volume_percent, Some(65));
        assert!(state.cached().controls.outputs.iter().all(|o| !super::super::mono_inlet_target(&o.target)));
        let inlet = Target::Pulse { name:IN.into(),index:3 };
        assert!(super::super::output_to_mixer_device(&Output {
            target:inlet.clone(), label:"Aurora Mono Audio".into()},100,false).is_none());
        host.exec.default=IN;
        read(&mut state,&mut host);
        assert!(state.report.audio.is_none());
        assert!(state.cached().volume_percent.is_none() && !state.cached().can_set_volume);
        assert!(state.queued.audio.is_none());
        assert_eq!(host.exec.wire_reads,0, "a positively virtual Pulse default must not fall back to another graph");
        assert!(!host.set_volume(&inlet,80) && !host.set_mute(&inlet,true) && !host.select(&inlet));
        assert!(host.exec.writes.is_empty());
        let short=host.pulse_outputs().unwrap();
        assert!(short.iter().all(|o| !super::super::mono_inlet_target(&o.target)));
        host.exec.text_path=true;
        assert!(host.physical_audio_observation().is_none());
        assert_eq!(host.exec.wire_reads,0);
        host.exec.text_path=false;
        host.exec.default=SP;
        read(&mut state,&mut host);
        assert!(matches!(&state.queued.audio,Some(Request::LimitSpeaker {target:Target::Pulse {name,..},ceiling:75,mute:true}) if name==SP));
        let job=state.next_fast();
        let result=super::super::execute(&mut host,&job,||true);
        assert!(!result.audio_error);
        assert_eq!(result.audio.as_ref().map(|a|(a.volume,a.muted)),Some((75,true)));
        state.complete_fast(result);
        assert_eq!(host.exec.writes,["speaker mute","speaker 75%"]);
        assert!(wire_output(&format!("id 4, type PipeWire:Interface:Node\n media.class = \"Audio/Sink\"\n node.name = \"{IN}\"\n object.serial = \"99\"")).is_none());
    }

    #[test]
    fn synthetic_shared_port_reselects_only_owned_muted_fallback_and_keeps_it_muted() {
        let mut h = Host {
            exec: Synthetic {
                port: "analog-output-speaker",
                volume: 74,
                mute: true,
                writes: vec![],
            },
        };
        let a = h.audio().unwrap();
        let sp = a.current.target;
        let returned = a
            .outputs
            .iter()
            .find(|o| matches!(&o.target,Target::PulsePort{port,..} if port.ends_with("headphones")))
            .unwrap();
        let previous = super::super::output_to_mixer_device(returned, 65, false).unwrap();
        let key = route_key(&returned.target);
        let speaker_key = route_key(&sp);
        assert!(!h.restore_route(
            &previous,
            &key,
            &speaker_key,
            None,
            || true,
            AudioUiPrefs::default
        ));
        assert!(h.exec.writes.is_empty());
        assert!(h.restore_route(
            &previous,
            &key,
            &speaker_key,
            Some(&sp),
            || true,
            AudioUiPrefs::default
        ));
        assert_eq!(h.exec.writes, ["route:headphones"]);
        let after = h.audio().unwrap();
        assert_eq!(route_key(&after.current.target), key);
        assert!(after.muted);
    }

    #[test]
    fn synthetic_host_fallback_and_replug_order_requires_owned_receipt_and_live_preference() {
        let prefs = |enabled| AudioUiPrefs { auto_mute_on_unplug: enabled, max_safe_volume_pct: 75, ..Default::default() };
        for enabled in [false, true] {
            let mut h = Host { exec: Synthetic { port: "analog-output-speaker", volume: 140, mute: false, writes: Vec::new() } };
            let audio = h.audio().unwrap();
            let speaker = super::super::output_to_mixer_device(&audio.current, audio.volume, audio.muted).unwrap();
            let speaker_key = route_key(&audio.current.target);
            let (changed, receipt) = h.protect_speakers(&speaker_key, &speaker, enabled, || true, || prefs(enabled));
            assert!(changed);
            assert_eq!(receipt.is_some(), enabled);
            assert_eq!(h.exec.mute, enabled);
            assert_eq!(h.exec.volume, 75);
            if enabled { assert_eq!(h.exec.writes, ["mute:1", "volume:75%"]); }
            else { assert_eq!(h.exec.writes, ["volume:75%"]); }
            h.exec.port = "analog-output-headphones";
            h.exec.volume = 125; h.exec.mute = true; h.exec.writes.clear();
            let audio = h.audio().unwrap();
            let current = super::super::output_to_mixer_device(&audio.current, audio.volume, audio.muted).unwrap();
            let mut previous = current.clone(); previous.volume_pct = 90; previous.muted = false;
            let plan = ReplugPlan { personal_key: route_key(&audio.current.target), speaker_key, previous,
                observed: current, write_epoch: 1, protected: enabled };
            assert!(!h.restore_replug(&plan, receipt.as_ref(), || false, || prefs(enabled)));
            assert!(h.exec.writes.is_empty());
            assert!(h.restore_replug(&plan, receipt.as_ref(), || true, || prefs(enabled)));
            if enabled { assert_eq!(h.exec.writes, ["volume:75%", "mute:0"]); }
            else { assert_eq!(h.exec.writes, ["volume:75%"]); }
            h.exec.volume = 125; h.exec.mute = true; h.exec.writes.clear();
            assert!(h.restore_replug(&plan, None, || true, || prefs(true)));
            assert_eq!(h.exec.writes, ["volume:75%"], "an explicit/user mute has no guard receipt");
            h.exec.volume = 125; h.exec.mute = true; h.exec.writes.clear();
            let mut checks = 0;
            h.restore_replug(&plan, receipt.as_ref(), || true, || { checks += 1; prefs(checks == 1) });
            assert_eq!(h.exec.writes, ["volume:75%"], "no unmute after switch turns off");
            h.exec.port = "analog-output-speaker"; h.exec.writes.clear();
            assert!(!h.restore_replug(&plan, receipt.as_ref(), || true, || prefs(true)));
            assert!(h.exec.writes.is_empty(), "no action on a different route");
        }
    }

    #[test]
    fn w53_usb_replug_requires_physical_witness_before_route_or_gain() {
        use super::super::super::audio_mixer::HeadphoneUnplugGuard;
        use serde_json::{Value, json};

        const SPEAKER_NAME: &str = "alsa_output.platform-sound.stereo";
        const USB_NAME: &str = "alsa_output.usb-Acme_DAC-00.analog-stereo";

        struct UsbSynthetic {
            default: String,
            sinks: Vec<Value>,
            writes: Vec<String>,
            swap_on_list_call: Option<(usize, Vec<Value>)>,
            list_calls: usize,
        }
        impl UsbSynthetic {
            fn new(default: &str, sinks: Vec<Value>) -> Self {
                Self {
                    default: default.into(),
                    sinks,
                    writes: Vec::new(),
                    swap_on_list_call: None,
                    list_calls: 0,
                }
            }
        }
        impl Executor for UsbSynthetic {
            fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
                if tool != "pactl" {
                    return None;
                }
                match args {
                    ["get-default-sink"] => Some(self.default.clone()),
                    ["--format=json", "list", "sinks"] => {
                        self.list_calls += 1;
                        if let Some((trigger, replacement)) = self.swap_on_list_call.take() {
                            if self.list_calls >= trigger {
                                self.sinks = replacement;
                            } else {
                                self.swap_on_list_call = Some((trigger, replacement));
                            }
                        }
                        Some(Value::Array(self.sinks.clone()).to_string())
                    }
                    ["set-default-sink", name] => {
                        self.default = (*name).to_owned();
                        self.writes.push(format!("route:{name}"));
                        Some(String::new())
                    }
                    ["set-sink-mute", name, level] => {
                        if let Some(sink) = self.sinks.iter_mut().find(|s| s["name"] == *name) {
                            sink["mute"] = Value::Bool(*level == "1");
                        }
                        self.writes.push(format!("mute:{name}:{level}"));
                        Some(String::new())
                    }
                    ["set-sink-volume", name, level] => {
                        let pct: u16 = level.strip_suffix('%')?.parse().ok()?;
                        if let Some(sink) = self.sinks.iter_mut().find(|s| s["name"] == *name) {
                            sink["volume"] = json!({"mono": {"value_percent": format!("{pct}%")}});
                        }
                        self.writes.push(format!("volume:{name}:{level}"));
                        Some(String::new())
                    }
                    _ => None,
                }
            }
        }

        let speaker_sink = |volume: u16, mute: bool| {
            json!({
                "index": 7,
                "name": SPEAKER_NAME,
                "active_port": "analog-output-speaker",
                "description": "Built-in Speakers",
                "mute": mute,
                "ports": [{"name": "analog-output-speaker", "availability": "yes"}],
                "volume": {"mono": {"value_percent": format!("{volume}%")}},
                "properties": {"device.bus": "platform", "object.serial": 10}
            })
        };
        let usb_sink = |index: u32, name: &str, volume: u16, mute: bool, props: Value| {
            json!({
                "index": index,
                "name": name,
                "description": "Acme USB DAC Analog Stereo",
                "mute": mute,
                "volume": {"mono": {"value_percent": format!("{volume}%")}},
                "properties": props
            })
        };
        let usb_props_a = || {
            json!({
                "device.bus": "usb",
                "device.vendor.id": "0x1234",
                "device.product.id": "0x5678",
                "device.vendor.name": "Acme",
                "device.product.name": "USB DAC",
                "device.bus_path": "platform-a600000.usb-usb-0:1:1.0",
                "ID_SERIAL_SHORT": "DAC-A-001",
                "device.serial": "Acme_USB_DAC_DAC-A-001",
                "object.serial": 401
            })
        };
        let usb_props_b_different = || {
            json!({
                "device.bus": "usb",
                "device.vendor.id": "0x1234",
                "device.product.id": "0x5678",
                "device.vendor.name": "Acme",
                "device.product.name": "USB DAC",
                "device.bus_path": "platform-a600000.usb-usb-0:1:1.0",
                "ID_SERIAL_SHORT": "DAC-B-002",
                "device.serial": "Acme_USB_DAC_DAC-B-002",
                "object.serial": 702
            })
        };
        let usb_props_no_serial = || {
            json!({
                "device.bus": "usb",
                "device.vendor.id": "0x1234",
                "device.product.id": "0x5678",
                "device.vendor.name": "Acme",
                "device.product.name": "USB DAC",
                "device.bus_path": "platform-a600000.usb-usb-0:1:1.0",
                "sysfs.path": "/devices/platform/a600000.usb/usb1/1-1/1-1:1.0/sound/card1",
                "device.serial": "Acme_USB_DAC",
                "object.serial": 703
            })
        };
        let prefs = || AudioUiPrefs {
            auto_mute_on_unplug: true,
            max_safe_volume_pct: 75,
            ..Default::default()
        };

        // 1 & 2. A(index=41, witnessed or unwitnessed) -> built-in speaker + real absence ->
        // B(index=72, same Pulse name, different or missing physical witness):
        // no route, no cap-for-return, no restore, no unmute.
        for (a_props, b_props, label) in [
            (usb_props_a(), usb_props_b_different(), "witnessed A vs different B"),
            (usb_props_a(), usb_props_no_serial(), "witnessed A vs unwitnessed B"),
            (usb_props_no_serial(), usb_props_no_serial(), "unwitnessed A vs unwitnessed B"),
        ] {
            let mut h = Host {
                exec: UsbSynthetic::new(
                    USB_NAME,
                    vec![
                        speaker_sink(60, false),
                        usb_sink(41, USB_NAME, 65, false, a_props),
                    ],
                ),
            };
            let obs_a = h.pulse_detailed().unwrap();
            let dev_a = super::super::output_to_mixer_device(
                &obs_a.audio.current,
                obs_a.audio.volume,
                obs_a.audio.muted,
            ).unwrap();
            let key_a = route_key_with_witness(&obs_a.audio.current.target, &obs_a.current_witness);
            let mut guard = HeadphoneUnplugGuard::default();
            assert_eq!(
                guard.test_observe_with_witness(&dev_a, &key_a, 10, true, None),
                (false, None, false),
                "{label}: initial USB A"
            );

            // Unplug A -> built-in speakers active and protected.
            h.exec.default = SPEAKER_NAME.into();
            h.exec.sinks = vec![speaker_sink(90, false)];
            let obs_sp = h.pulse_detailed().unwrap();
            let dev_sp = super::super::output_to_mixer_device(
                &obs_sp.audio.current,
                obs_sp.audio.volume,
                obs_sp.audio.muted,
            ).unwrap();
            let key_sp =
                route_key_with_witness(&obs_sp.audio.current.target, &obs_sp.current_witness);
            assert_eq!(
                guard.test_observe_with_witness(&dev_sp, &key_sp, 10, true, Some(false)),
                (true, None, false),
                "{label}: unplug A must mute speakers"
            );
            let (changed, receipt) = h.protect_speakers(&key_sp, &dev_sp, true, || true, prefs);
            assert!(changed && receipt.is_some(), "{label}: speaker protection receipt");
            h.exec.writes.clear();

            // Observe real absence window while built-in speakers are muted.
            let obs_absent = h.pulse_detailed().unwrap();
            let dev_sp_muted = super::super::output_to_mixer_device(
                &obs_absent.audio.current,
                obs_absent.audio.volume,
                obs_absent.audio.muted,
            ).unwrap();
            assert_eq!(
                returning_target(
                    &obs_absent.audio.outputs,
                    &obs_absent.witnesses,
                    &obs_absent.audio.current.target,
                    &dev_a,
                    &key_a,
                ),
                Some(None),
                "{label}: real absence window"
            );
            assert_eq!(
                guard.test_observe_with_witness(&dev_sp_muted, &key_sp, 11, true, Some(false)),
                (false, None, false),
                "{label}: absence must not return"
            );

            // Plug B at index=72 with same Pulse name and high volume (135%).
            h.exec.sinks = vec![
                speaker_sink(75, true),
                usb_sink(72, USB_NAME, 135, false, b_props),
            ];
            let obs_b_present = h.pulse_detailed().unwrap();
            assert_eq!(
                returning_target(
                    &obs_b_present.audio.outputs,
                    &obs_b_present.witnesses,
                    &obs_b_present.audio.current.target,
                    &dev_a,
                    &key_a,
                ),
                Some(None),
                "{label}: B must not match A"
            );
            assert_eq!(
                guard.test_observe_with_witness(&dev_sp_muted, &key_sp, 11, true, Some(false)),
                (false, None, false),
                "{label}: guard must not queue Return for B"
            );
            assert!(
                !h.restore_route(&dev_a, &key_a, &key_sp, receipt.as_ref(), || true, prefs),
                "{label}: restore_route must refuse B"
            );
            assert!(
                h.exec.writes.is_empty(),
                "{label}: no route/cap-for-return/restore/unmute writes for B"
            );

            // Even if OS auto-switches default to B, guard must not emit ReplugPlan.
            h.exec.default = USB_NAME.into();
            let obs_b_default = h.pulse_detailed().unwrap();
            let dev_b = super::super::output_to_mixer_device(
                &obs_b_default.audio.current,
                obs_b_default.audio.volume,
                obs_b_default.audio.muted,
            ).unwrap();
            let key_b = route_key_with_witness(
                &obs_b_default.audio.current.target,
                &obs_b_default.current_witness,
            );
            assert_eq!(
                guard.test_observe_with_witness(&dev_b, &key_b, 11, true, None),
                (false, None, false),
                "{label}: OS-selected B must not trigger replug restore"
            );
            assert!(h.exec.writes.is_empty(), "{label}: still no writes on B");
        }

        // 3. Same verifiable A returns from index 41 -> 85, plus transient duplicate rows,
        // late A receipt, and real manual re-selection control.
        let mut h = Host {
            exec: UsbSynthetic::new(
                USB_NAME,
                vec![
                    speaker_sink(60, false),
                    usb_sink(41, USB_NAME, 65, false, usb_props_a()),
                ],
            ),
        };
        let obs_a = h.pulse_detailed().unwrap();
        let dev_a = super::super::output_to_mixer_device(
            &obs_a.audio.current,
            obs_a.audio.volume,
            obs_a.audio.muted,
        ).unwrap();
        let key_a = route_key_with_witness(&obs_a.audio.current.target, &obs_a.current_witness);
        let mut guard = HeadphoneUnplugGuard::default();
        assert_eq!(
            guard.test_observe_with_witness(&dev_a, &key_a, 20, true, None),
            (false, None, false)
        );

        // Unplug A -> speaker protected.
        h.exec.default = SPEAKER_NAME.into();
        h.exec.sinks = vec![speaker_sink(90, false)];
        let obs_sp = h.pulse_detailed().unwrap();
        let dev_sp = super::super::output_to_mixer_device(
            &obs_sp.audio.current,
            obs_sp.audio.volume,
            obs_sp.audio.muted,
        ).unwrap();
        let key_sp = route_key_with_witness(&obs_sp.audio.current.target, &obs_sp.current_witness);
        assert_eq!(
            guard.test_observe_with_witness(&dev_sp, &key_sp, 20, true, Some(false)),
            (true, None, false)
        );
        let (changed, receipt) = h.protect_speakers(&key_sp, &dev_sp, true, || true, prefs);
        assert!(changed && receipt.is_some());
        h.exec.writes.clear();

        // Real absence window.
        let obs_absent = h.pulse_detailed().unwrap();
        let dev_sp_muted = super::super::output_to_mixer_device(
            &obs_absent.audio.current,
            obs_absent.audio.volume,
            obs_absent.audio.muted,
        ).unwrap();
        assert_eq!(
            guard.test_observe_with_witness(&dev_sp_muted, &key_sp, 21, true, Some(false)),
            (false, None, false)
        );

        // Transient duplicate rows with same USB physical witness A -> ambiguous (None),
        // must neither route nor cap.
        h.exec.sinks = vec![
            speaker_sink(75, true),
            usb_sink(85, USB_NAME, 130, false, usb_props_a()),
            usb_sink(86, "alsa_output.usb-Acme_DAC-01.analog-stereo", 130, false, usb_props_a()),
        ];
        let obs_dup = h.pulse_detailed().unwrap();
        assert_eq!(
            returning_target(
                &obs_dup.audio.outputs,
                &obs_dup.witnesses,
                &obs_dup.audio.current.target,
                &dev_a,
                &key_a,
            ),
            None,
            "transient duplicate witness rows must be ambiguous"
        );
        assert_eq!(
            guard.test_observe_with_witness(&dev_sp_muted, &key_sp, 21, true, None),
            (false, None, false)
        );
        assert!(!h.restore_route(&dev_a, &key_a, &key_sp, receipt.as_ref(), || true, prefs));
        assert!(h.exec.writes.is_empty());

        // Late / stale A receipt (fresh == false, or no owned mute receipt, or mid-flight swap to B).
        h.exec.sinks = vec![
            speaker_sink(75, true),
            usb_sink(85, USB_NAME, 130, false, usb_props_a()),
        ];
        assert!(!h.restore_route(&dev_a, &key_a, &key_sp, receipt.as_ref(), || false, prefs));
        assert!(!h.restore_route(&dev_a, &key_a, &key_sp, None, || true, prefs));
        assert!(h.exec.writes.is_empty());

        // Mid-flight swap: A@85 vanishes and B@72 takes its name before closing check -> no route!
        h.exec.list_calls = 0;
        h.exec.swap_on_list_call = Some((
            3,
            vec![
                speaker_sink(75, true),
                usb_sink(72, USB_NAME, 75, false, usb_props_b_different()),
            ],
        ));
        h.exec.sinks = vec![
            speaker_sink(75, true),
            usb_sink(85, USB_NAME, 70, false, usb_props_a()),
        ];
        assert!(!h.restore_route(&dev_a, &key_a, &key_sp, receipt.as_ref(), || true, prefs));
        assert!(
            !h.exec.writes.iter().any(|w| w.starts_with("route:")),
            "late A receipt must not route after B replaces A"
        );
        h.exec.writes.clear();
        h.exec.swap_on_list_call = None;

        // Legitimate same A returns uniquely at index 85 with volume 130% (> 75% ceiling).
        h.exec.sinks = vec![
            speaker_sink(75, true),
            usb_sink(85, USB_NAME, 130, false, usb_props_a()),
        ];
        let obs_a_back = h.pulse_detailed().unwrap();
        let returned = returning_target(
            &obs_a_back.audio.outputs,
            &obs_a_back.witnesses,
            &obs_a_back.audio.current.target,
            &dev_a,
            &key_a,
        );
        assert_eq!(
            returned,
            Some(Some(Target::Pulse { name: USB_NAME.into(), index: 85 }))
        );
        assert_eq!(
            guard.test_observe_with_witness(&dev_sp_muted, &key_sp, 21, true, Some(true)),
            (false, None, true)
        );
        assert!(h.restore_route(&dev_a, &key_a, &key_sp, receipt.as_ref(), || true, prefs));
        assert_eq!(
            h.exec.writes,
            [format!("volume:{USB_NAME}:75%"), format!("route:{USB_NAME}")]
        );
        h.exec.writes.clear();

        // Next default observation confirms A@85 -> guard emits ReplugPlan, independent USB stays un-unmuted.
        let obs_a_active = h.pulse_detailed().unwrap();
        let dev_a_active = super::super::output_to_mixer_device(
            &obs_a_active.audio.current,
            obs_a_active.audio.volume,
            obs_a_active.audio.muted,
        ).unwrap();
        let key_a_active = route_key_with_witness(
            &obs_a_active.audio.current.target,
            &obs_a_active.current_witness,
        );
        let (_, plan, _) = guard.test_observe_with_witness(&dev_a_active, &key_a_active, 22, true, None);
        let plan = plan.expect("same physical USB A must produce ReplugPlan");
        assert!(!h.restore_replug(&plan, receipt.as_ref(), || true, prefs));
        assert!(h.exec.writes.is_empty(), "already at safe 75% and not muted");

        // Real manual re-selection control: user explicitly selects unwitnessed B@72.
        h.exec.default = SPEAKER_NAME.into();
        h.exec.sinks = vec![
            speaker_sink(75, true),
            usb_sink(72, USB_NAME, 70, false, usb_props_no_serial()),
        ];
        let target_b = Target::Pulse { name: USB_NAME.into(), index: 72 };
        assert!(h.select(&target_b));
        assert_eq!(h.exec.writes, [format!("route:{USB_NAME}")]);
        assert_eq!(h.exec.default, USB_NAME);
    }
}

impl Live {
    pub(super) fn new() -> Option<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        Some(Self {
            exec: Timed {
                runtime,
                deadline: Instant::now(),
                rfkill_cache: None,
                bt_show_cache: None,
            },
        })
    }
}

fn sane_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn sane_port(port: &str) -> bool {
    !port.trim().is_empty()
        && port.len() <= 255
        && !port.starts_with('-')
        && !port.chars().any(char::is_control)
}

fn label(desc: Option<&str>, name: &str) -> String {
    super::super::friendly_audio_sink_name(desc, name)
}

fn norm_usb_token(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut sep = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            sep = false;
        } else if !sep {
            out.push('_');
            sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn valid_usb_serial_token(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 128 || raw.chars().any(char::is_control) {
        return false;
    }
    if !raw.chars().any(|c| c.is_ascii_alphanumeric()) {
        return false;
    }
    if raw.chars().all(|c| matches!(c, '0' | 'f' | 'F' | '-' | '_' | ':' | ' ')) {
        return false;
    }
    let low = raw.to_ascii_lowercase();
    !matches!(
        low.as_str(),
        "none" | "null" | "unknown" | "n/a" | "na" | "default" | "generic"
            | "usb" | "audio" | "serial" | "0x0" | "0x0000" | "undefined" | "empty"
    )
}

fn normalize_usb_hex_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    (!hex.is_empty() && hex.len() <= 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

// Extract a cross-replug physical USB witness from Pulse/PipeWire sink
// properties. Sink names, vendor/product models, USB port paths, display
// descriptions and ephemeral object.serial values are never unique hardware
// identity across distinct units of the same model.
fn pulse_usb_physical_witness(sink: &serde_json::Value, name: &str) -> Option<String> {
    if !name.starts_with("alsa_output.usb-") {
        return None;
    }
    let props = sink.get("properties")?.as_object()?;
    if let Some(bus) = props.get("device.bus") {
        if !bus.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("usb")) {
            return None;
        }
    }
    let object_serial = props.get("object.serial").and_then(|v| {
        v.as_str()
            .map(|s| s.trim().to_owned())
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    });
    let mut non_identity = Vec::new();
    for key in [
        "device.bus_path",
        "device.bus-path",
        "device.bus-id",
        "sysfs.path",
        "device.string",
        "alsa.id",
        "alsa.name",
        "alsa.card_name",
        "alsa.long_card_name",
        "device.description",
        "device.product.name",
        "device.vendor.name",
        "node.name",
        "node.description",
    ] {
        if let Some(val) = props.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            non_identity.push(val.to_owned());
        }
    }
    if let Some(desc) = sink.get("description").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        non_identity.push(desc.to_owned());
    }
    if let (Some(vendor), Some(product)) = (
        props.get("device.vendor.name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()),
        props.get("device.product.name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()),
    ) {
        non_identity.push(format!("{vendor}_{product}"));
    }
    let norm_name = norm_usb_token(name);
    let conflicts = |candidate: &str, check_desc_prefix: bool| -> bool {
        let norm = norm_usb_token(candidate);
        if norm.is_empty() || norm == norm_name || object_serial.as_deref() == Some(candidate) {
            return true;
        }
        let prefix = format!("{norm}_");
        non_identity.iter().any(|field| {
            let nf = norm_usb_token(field);
            !nf.is_empty() && (nf == norm || (check_desc_prefix && nf.starts_with(&prefix)))
        })
    };

    let explicit_keys = [
        "ID_SERIAL_SHORT",
        "usb.serial",
        "device.serial.short",
        "api.alsa.usb.serial",
    ];
    let serial = if let Some(key) = explicit_keys.iter().find(|k| props.contains_key(**k)) {
        let raw = props.get(*key)?.as_str()?.trim();
        if !valid_usb_serial_token(raw) || conflicts(raw, false) {
            return None;
        }
        raw
    } else {
        let raw = props.get("device.serial")?.as_str()?.trim();
        if !valid_usb_serial_token(raw) || conflicts(raw, true) {
            return None;
        }
        raw
    };

    let vid = match props.get("device.vendor.id") {
        None => None,
        Some(v) => Some(normalize_usb_hex_id(v.as_str()?)?),
    };
    let pid = match props.get("device.product.id") {
        None => None,
        Some(v) => Some(normalize_usb_hex_id(v.as_str()?)?),
    };
    let mut witness = String::new();
    if let Some(v) = vid {
        witness.push_str("vid=");
        witness.push_str(&v);
        witness.push(':');
    }
    if let Some(p) = pid {
        witness.push_str("pid=");
        witness.push_str(&p);
        witness.push(':');
    }
    witness.push_str("sn=");
    witness.push_str(serial);
    Some(witness)
}

fn pulse_snapshot_detailed(default: &str, json: &str) -> Option<AudioObservation> {
    if super::super::audio_mixer::mono::auxiliary_inlet(Some(default)) { return None; }
    let sinks: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut staged = vec![];
    let mut active = None;
    let mut names = std::collections::HashSet::new();
    let mut indices = std::collections::HashSet::new();
    let mut witness_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for sink in sinks.as_array()? {
        let name = sink.get("name")?.as_str()?;
        if !sane_name(name) {
            continue;
        }
        let index = u32::try_from(sink.get("index")?.as_u64()?).ok()?;
        if !names.insert(name) || !indices.insert(index) {
            return None;
        }
        if super::super::audio_mixer::mono::auxiliary_inlet(Some(name)) { continue; }
        let raw_witness = pulse_usb_physical_witness(sink, name);
        if let Some(ref token) = raw_witness {
            *witness_counts.entry(token.clone()).or_insert(0) += 1;
        }
        let sink_desc = sink.get("description").and_then(|v| v.as_str());
        let target = match sink.get("active_port") {
            None | Some(serde_json::Value::Null) => Target::Pulse { name: name.into(), index },
            Some(value) => {
                let port = value.as_str().or_else(|| value.get("name")?.as_str())?;
                if port.trim().is_empty() {
                    Target::Pulse { name: name.into(), index }
                } else if !sane_port(port) {
                    return None;
                } else {
                    Target::PulsePort { name: name.into(), index, port: port.into() }
                }
            }
        };
        let fallback_output = Output { target: target.clone(), label: label(sink_desc, name) };
        let mut current_output = fallback_output.clone();
        if let Target::PulsePort { port: active_port, .. } = &target
            && let Some(ports) = sink.get("ports").and_then(|v| v.as_array())
            && !ports.is_empty()
        {
            let mut seen_ports = std::collections::HashSet::new();
            let mut found_active = false;
            for entry in ports {
                let Some(port_name) = entry.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                if !sane_port(port_name) || !seen_ports.insert(port_name) {
                    continue;
                }
                let unavailable = entry
                    .get("availability")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "not available" | "no"));
                if port_name != active_port.as_str() && unavailable {
                    continue;
                }
                let port_desc = entry
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty());
                let item = Output {
                    target: Target::PulsePort { name: name.into(), index, port: port_name.into() },
                    label: if let Some(desc) = port_desc {
                        label(Some(desc), port_name)
                    } else {
                        label(sink_desc, name)
                    },
                };
                if port_name == active_port.as_str() {
                    current_output = item.clone();
                    found_active = true;
                }
                staged.push((item, raw_witness.clone()));
            }
            if !found_active {
                staged.push((fallback_output, raw_witness.clone()));
            }
        } else {
            staged.push((fallback_output, raw_witness.clone()));
        }
        if name == default {
            if active.is_some() {
                return None;
            }
            let muted = sink.get("mute")?.as_bool()?;
            let channels = sink.get("volume")?.as_object()?;
            let mut volume = None;
            for ch in channels.values() {
                let v = measured_level::pulse(
                    ch.get("value_percent").and_then(|v|v.as_str()), ch.get("value").and_then(|v|v.as_u64())
                )?;
                volume = Some(volume.unwrap_or(0).max(v));
            }
            active = Some((current_output, raw_witness, volume?, muted));
        }
    }
    let resolve = |target: &Target, raw: Option<String>| -> PhysicalWitness {
        let Some(base) = raw else {
            return PhysicalWitness::None;
        };
        let ambiguous = witness_counts.get(&base).copied().unwrap_or(0) > 1;
        let full = match target {
            Target::PulsePort { port, .. } => format!("{base}:port={port}"),
            _ => base,
        };
        if ambiguous {
            PhysicalWitness::Ambiguous(full)
        } else {
            PhysicalWitness::Unique(full)
        }
    };
    let (current, current_raw, volume, muted) = active?;
    let current_witness = resolve(&current.target, current_raw);
    let mut outputs = Vec::with_capacity(staged.len());
    let mut witnesses = Vec::with_capacity(staged.len());
    for (item, raw) in staged {
        let w = resolve(&item.target, raw);
        outputs.push(item);
        witnesses.push(w);
    }
    Some(AudioObservation {
        audio: Audio { current, outputs, volume, muted },
        current_witness,
        witnesses,
    })
}

fn wire_output(text: &str) -> Option<Output> {
    wire_node(text, "Audio/Sink")
}

fn wire_node(text: &str, media_class: &str) -> Option<Output> {
    let id = text.lines().next()?.trim().strip_prefix("id ")?.split_once(',')?.0.parse().ok()?;
    let property = |key: &str| {
        text.lines().find_map(|line| {
            let (k, v) = line.trim().trim_start_matches('*').trim().split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"'))
        })
    };
    if property("media.class")? != media_class {
        return None;
    }
    let name = property("node.name")?;
    if media_class == "Audio/Sink" && super::super::audio_mixer::mono::auxiliary_inlet(Some(name)) {
        return None;
    }
    let serial = property("object.serial")?.parse().ok()?;
    Some(Output {
        target: Target::Wire { id, serial, name: name.to_owned() },
        label: label(property("node.description"), name),
    })
}

// The tolerant status parser intentionally skips malformed rows. An empty
// parsed vector alone is not evidence that the audio source section was empty.
fn wpctl_status_confirms_empty_sources(raw: &str) -> bool {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section { BeforeAudio, Audio, Sinks, Sources, Filters, Streams, Complete }
    use Section::*;
    if raw.len() > 4 * 1024 * 1024 { return false; }
    let mut section = BeforeAudio;
    for line in raw.lines() {
        let text = line.trim();
        if text.is_empty() { continue; }
        let top = !line.starts_with([' ', '\t', '│', '├', '└']);
        if top {
            if text == "Audio" {
                if section != BeforeAudio { return false; }
                section = Audio;
            } else if !matches!(section, BeforeAudio | Complete) {
                if section != Streams || !matches!(text, "Video" | "Settings") { return false; }
                section = Complete;
            }
            continue;
        }
        if matches!(section, BeforeAudio | Complete) { continue; }
        let clean = text.trim_start_matches([' ', '\t', '│', '├', '└', '─']).trim();
        if clean.is_empty() { continue; }
        match clean {
            "Sinks:" if section == Audio => section = Sinks,
            "Sources:" if section == Sinks => section = Sources,
            "Filters:" if section == Sources => section = Filters,
            "Streams:" if matches!(section, Sources | Filters) => section = Streams,
            "Sinks:" | "Sources:" | "Filters:" | "Streams:" => return false,
            // Anything except a known next header is an actual or malformed
            // source row. Neither can establish absence.
            _ if section == Sources => return false,
            _ => {}
        }
    }
    section == Complete
}

#[cfg(test)]
#[test]
fn w52_empty_audio_sources_requires_explicit_complete_ordered_status_section() {
    let empty = "PipeWire fixture\nAudio\n ├─ Devices:\n ├─ Sinks:\n │ * 31. Synthetic output [vol: 0.50]\n ├─ Sources:\n │\n ├─ Filters:\n └─ Streams:\nVideo\n";
    assert!(wpctl_status_confirms_empty_sources(empty));
    assert!(wpctl_status_confirms_empty_sources(&empty.replace(" ├─ Filters:\n", "")));
    for invalid in [
        "".to_owned(), "Audio\n ├─ Sinks:\n ├─ Sources:\n".to_owned(),
        empty.replace(" ├─ Sources:\n", ""),
        empty.replace(" ├─ Sources:\n │\n", " ├─ Sources:\n │ * 17. Synthetic input\n"),
        empty.replace(" ├─ Sources:\n │\n", " ├─ Sources:\n │ broken input row\n"),
        empty.replace(" ├─ Sources:\n", " ├─ Sources:\n ├─ Sources:\n"),
        empty.replace("Video\n", ""), empty.replace("Audio\n", "Video\n"),
        empty.replace(" └─ Streams:\n", ""), format!("{empty}Audio\n"),
    ] {
        assert!(!wpctl_status_confirms_empty_sources(&invalid), "{invalid}");
    }
}

#[cfg(test)]
#[test]
fn w52_mic_empty_graph_with_untrusted_success_is_unknown_without_extra_queries() {
    struct Fixture {
        malformed_reply: Option<usize>,
        calls: Vec<String>,
    }
    impl Executor for Fixture {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            let index = self.calls.len();
            self.calls.push(format!("{tool} {}", args.join(" ")));
            if index == 0 {
                return Some("PipeWire fixture\nAudio\n ├─ Sinks:\n ├─ Sources:\n │\n └─ Streams:\nVideo\n".into());
            }
            (Some(index) == self.malformed_reply).then(|| "undecodable synthetic response".into())
        }
    }
    let expected = [
        "wpctl status".to_owned(),
        format!("wpctl inspect {DEFAULT_SOURCE}"),
        format!("wpctl get-volume {DEFAULT_SOURCE}"),
        format!("pactl get-source-volume {DEFAULT_PULSE_SOURCE}"),
        "pactl info".to_owned(),
        "pactl list sink-inputs".to_owned(),
        "pactl list cards".to_owned(),
    ];
    for malformed_reply in [None, Some(1), Some(2), Some(3)] {
        let mut host = Host { exec: Fixture { malformed_reply, calls: Vec::new() } };
        let observation = host.read_mixer_snapshot(None);
        assert_eq!(observation.observed_no_mic_source, malformed_reply.is_none());
        assert!(observation.mic_source_id.is_none());
        assert!(observation.mic_volume_pct.is_none());
        assert!(observation.mic_muted.is_none());
        assert!(observation.mic_target.is_none());
        assert_eq!(host.exec.calls.as_slice(), expected.as_slice());
    }
}

// Microphone controls require the same positive identity as the Settings
// input graph and must not interpret an output monitor as a capture source.
fn wire_mic_node(text: &str) -> Option<Output> {
    let property = |key: &str| -> Option<Option<&str>> {
        let mut values = text.lines().filter_map(|line| {
            let (k, v) = line.trim().trim_start_matches('*').trim().split_once('=')?;
            (k.trim() == key).then(|| v.trim().trim_matches('"'))
        });
        let first = values.next();
        values.next().is_none().then_some(first)
    };
    let node = wire_node(text, "Audio/Source")?;
    let Target::Wire { id, serial, name } = &node.target else { return None };
    for key in ["media.class", "node.name", "object.serial"] {
        property(key)??;
    }
    if *id == 0 || *id == u32::MAX || *serial == 0 || name.is_empty()
        || name.chars().any(char::is_control) || name.ends_with(".monitor")
        || property("device.class")? == Some("monitor")
        || matches!(property("stream.monitor")?, Some("true" | "1"))
        || property("api.alsa.pcm.stream")? == Some("playback")
    {
        return None;
    }
    Some(node)
}

// A first frame is a readback, never an implicit write or a guessed zero.
// Pulse's machine value is 16.16 with 65536 at 100%; wpctl uses a unit ratio.
mod measured_level {
    pub(super) fn pulse(percent: Option<&str>, raw: Option<u64>) -> Option<u16> {
        let pct = percent.and_then(|v| v.trim().strip_suffix('%')?.trim().parse::<u16>().ok());
        let raw_pct = raw.and_then(|n| {
            let n = u32::try_from(n).ok()?;
            let rounded = (u64::from(n) * 100 + 32768) / 65536;
            u16::try_from(rounded.max(u64::from(n != 0))).ok()
        });
        // Prefer an actual machine value over a rounded display string.
        raw_pct.or(pct)
    }

    pub(super) fn wire(text: &str) -> Option<(u16, bool)> {
        let mut parts = text.trim().strip_prefix("Volume:")?.split_whitespace();
        let ratio = parts.next()?.parse::<f64>().ok()?;
        if !ratio.is_finite() || ratio < 0.0 || ratio > f64::from(u16::MAX) / 100.0 {
            return None;
        }
        let muted = match parts.next() {
            None => false,
            Some("[MUTED]") => true,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        let pct = (ratio * 100.0).round() as u16;
        Some((pct.max(u16::from(ratio > 0.0)), muted))
    }

    pub(super) fn panel(max: u32, actual: Option<u32>, actual_absent: bool,
        requested: Option<u32>) -> Option<u32> {
        if max == 0 {
            return None;
        }
        // A valid actual_brightness is the observed value, including zero.
        // A present but invalid/unreadable readback cannot be replaced by the
        // requested register and presented as a successful observation.
        // Retain the existing fallback only if this driver has no actual
        // attribute at all, not during a transient read failure.
        match actual {
            Some(v) => (v <= max).then_some(v),
            None if actual_absent => requested.filter(|&v| v <= max),
            None => None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn first_audio_read_preserves_live_volume_under_mute_and_distinguishes_unknown() {
            assert_eq!(pulse(Some("0%"), Some(1)), Some(1));
            assert_eq!(pulse(None, Some(32768)), Some(50));
            assert_eq!(pulse(Some("0%"), Some(0)), Some(0));
            assert_eq!(pulse(Some("73%"), None), Some(73));
            assert_eq!(pulse(Some("missing"), None), None);
            assert_eq!(wire("Volume: 0.734 [MUTED]"), Some((73, true)));
            assert_eq!(wire("Volume: 0.001"), Some((1, false)));
            assert_eq!(wire("Volume: 0.0"), Some((0, false)));
            for bad in [
                "",
                "Volume: NaN",
                "Volume: inf",
                "Volume: -0.1",
                "Volume: 0.2 unknown",
            ] {
                assert_eq!(wire(bad), None);
            }
        }
        #[test]
        fn first_backlight_prefers_measured_nonzero_but_never_invents_light() {
            assert_eq!(panel(4095, Some(1536), false, Some(0)), Some(1536));
            assert_eq!(panel(4095, Some(0), false, Some(1536)), Some(0));
            assert_eq!(panel(4095, None, true, Some(1536)), Some(1536));
            assert_eq!(panel(4095, None, false, Some(1536)), None);
            assert_eq!(panel(100, Some(101), false, Some(32)), None);
            assert_eq!(panel(100, Some(101), true, Some(32)), None);
            assert_eq!(panel(100, None, true, Some(101)), None);
            assert_eq!(panel(100, None, true, None), None);
            assert_eq!(panel(0, Some(0), false, Some(0)), None);
        }
    }
}

fn wire_levels(text: &str) -> Option<(u16, bool)> {
    measured_level::wire(text)
}

fn qam_pulse_sinks(
    raw: &str, server: super::super::audio_mixer::SettingsAudioServer,
) -> Option<Vec<super::QamPulseSink>> {
    use super::super::audio_mixer::{SettingsAudioKind, SettingsAudioTarget};
    use serde_json::Value;
    if raw.len() > 4 * 1024 * 1024 {
        return None;
    }
    let rows: Vec<Value> = serde_json::from_str(raw).ok()?;
    if rows.is_empty() || rows.len() > 128 {
        return None;
    }
    let mut sinks = Vec::new();
    let (mut names, mut indices, mut serials) = (
        std::collections::BTreeSet::new(), std::collections::BTreeSet::new(), std::collections::BTreeSet::new(),
    );
    for row in &rows {
        let name = row.get("name")?.as_str()?;
        let index = u32::try_from(row.get("index")?.as_u64()?).ok()?;
        if !sane_name(name) || index == u32::MAX || !names.insert(name) || !indices.insert(index) {
            return None;
        }
        let Some(serial) = row.pointer("/properties/object.serial").and_then(|value| {
            value.as_u64().or_else(|| value.as_str().filter(|s| {
                !s.is_empty() && s.bytes().all(|byte| byte.is_ascii_digit())
            }).and_then(|s| s.parse().ok()))
        }).filter(|serial| *serial != 0) else {
            continue; // still part of the visible snapshot, not authority
        };
        if !serials.insert(serial) {
            return None;
        }
        if super::super::audio_mixer::mono::auxiliary_inlet(Some(name)) { continue; }
        let active_port = match row.get("active_port") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let name = value.as_str().or_else(|| value.get("name")?.as_str())?;
                if name.is_empty() { None } else { Some(sane_port(name).then_some(name.to_owned())?) }
            }
        };
        let ports = match row.get("ports") {
            None | Some(Value::Null) => &[][..],
            Some(value) => value.as_array()?.as_slice(),
        };
        if ports.len() > 64 || (active_port.is_none() && !ports.is_empty()) {
            return None; // not an explicitly portless endpoint
        }
        let mut all = std::collections::BTreeSet::new();
        let mut selectable_ports = Vec::new();
        for entry in ports {
            let port = entry.get("name")?.as_str()?;
            if !sane_port(port) || !all.insert(port) {
                return None;
            }
            // Unknown jack state is not an absent port. A reported
            // unavailable port is never a destination, even if active.
            let availability = entry.get("availability").or_else(|| entry.get("available"));
            let selectable = match availability {
                None => true,
                Some(Value::Bool(value)) => *value,
                Some(Value::String(value)) => matches!(
                    value.trim().to_ascii_lowercase().as_str(), "available" | "yes" | "unknown"
                ),
                _ => false,
            };
            if selectable {
                selectable_ports.push(port.to_owned());
            }
        }
        selectable_ports.sort_unstable();
        sinks.push(super::QamPulseSink {
            identity: SettingsAudioTarget { server, kind: SettingsAudioKind::Output, index, serial, name: name.into() },
            active_port,
            selectable_ports,
        });
    }
    sinks.sort_unstable_by_key(|sink| sink.identity.index);
    Some(sinks)
}

impl<E: Executor> Host<E> {
    fn qam_pulse_epoch(&self) -> u64 {
        if self.exec.track_output_policy() { settings_output_epoch() } else { 0 }
    }

    fn pinned_qam_pulse_detailed(&mut self) -> Option<(AudioObservation, super::QamPulseRoute)> {
        use super::super::audio_mixer::{self, SettingsAudioServer};
        let sampled_at = Instant::now();
        let epoch = self.qam_pulse_epoch();
        let (peer, dev, ino) = self.exec.qam_pulse_peer()?;
        let start = self.exec.command("pactl", &["--server", &peer, "info"])?;
        let (cookie, default, _) = audio_mixer::settings_audio_server_info(&start)?;
        let default = default.filter(|name| sane_name(name))?;
        let raw = self.exec.command("pactl", &["--server", &peer, "--format=json", "list", "sinks"])?;
        let end = self.exec.command("pactl", &["--server", &peer, "info"])?;
        let (end_cookie, end_default, _) = audio_mixer::settings_audio_server_info(&end)?;
        if (cookie, Some(default)) != (end_cookie, end_default)
            || self.exec.qam_pulse_peer().as_ref() != Some(&(peer.clone(), dev, ino))
            || self.qam_pulse_epoch() != epoch
        {
            return None;
        }
        let server = SettingsAudioServer { cookie, socket_device: dev, socket_inode: ino };
        let sinks = qam_pulse_sinks(&raw, server)?;
        let obs = pulse_snapshot_detailed(default, &raw)?;
        let route = super::QamPulseRoute { peer, server, epoch, sampled_at, current: obs.audio.current.target.clone(), sinks };
        let source = route.endpoint(&route.current)?;
        let current_port = match &route.current {
            Target::PulsePort { port, .. } => Some(port),
            Target::Pulse { .. } => None,
            Target::Wire { .. } => return None,
        };
        (source.active_port.as_ref() == current_port).then_some((obs, route))
    }

    fn pinned_qam_pulse(&mut self) -> Option<(Audio, super::QamPulseRoute)> {
        self.pinned_qam_pulse_detailed().map(|(obs, route)| (obs.audio, route))
    }

    fn qam_pulse_peer_is(&self, switch: &super::QamPulseSwitch) -> bool {
        self.exec.qam_pulse_peer().is_some_and(|(peer, dev, ino)| {
            peer == switch.peer && dev == switch.server.socket_device && ino == switch.server.socket_inode
        })
    }

    fn qam_pulse_readback(&mut self) -> Option<Audio> {
        self.pinned_qam_pulse().map(|(audio, _)| audio).or_else(|| self.audio())
    }

    fn qam_port_switch(
        &mut self, switch: &super::QamPulseSwitch, allowed: &dyn Fn() -> bool,
    ) -> (Option<Audio>, bool) {
        if !allowed() || !switch.live(Instant::now()) {
            return (self.qam_pulse_readback(), false);
        }
        let mut write_gate = if self.exec.track_output_policy() {
            let Ok(guard) = OUTPUT_WRITES.try_lock() else { return (self.qam_pulse_readback(), false) };
            Some(guard)
        } else {
            None
        };
        let same_sink = switch.source == switch.destination;
        let Some((mut actual, mut proof)) = self.pinned_qam_pulse() else { return (self.audio(), false) };
        let mut epoch = switch.epoch;
        let identity_matches = |route: &super::QamPulseRoute, epoch: u64, current: &Target,
            port: &Option<String>| {
            route.peer == switch.peer && route.server == switch.server && route.epoch == epoch
                && &route.current == current
                && route.sinks.iter().any(|s| s.identity == switch.source)
                && route.endpoint(&switch.to).is_some_and(|sink| {
                    sink.identity == switch.destination && &sink.active_port == port
                        && switch.destination_port.as_ref().is_none_or(|name| sink.selectable_ports.contains(name))
                })
                && (current != &switch.from || route.endpoint(&switch.from).is_some_and(|s| {
                    // The initially inactive target's port is separately
                    // checked. The source must still be the exact default.
                    s.identity == switch.source
                }))
        };
        if !identity_matches(&proof, epoch, &switch.from, &switch.previous_destination_port)
            || !allowed() || !switch.live(Instant::now()) || !self.qam_pulse_peer_is(switch)
        {
            return (Some(actual), false);
        }

        let mut wrote_port = false;
        if switch.previous_destination_port != switch.destination_port {
            let Some(port) = switch.destination_port.as_deref() else { return (Some(actual), false) };
            if let Some(gate) = &mut write_gate {
                epoch = OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                gate.last_mute = None;
            }
            let set_port = allowed() && switch.live(Instant::now()) && self.exec.command("pactl", &[
                "--server", &switch.peer, "set-sink-port", &switch.destination.name, port,
            ]).is_some();
            let Some((readback, observed)) = self.pinned_qam_pulse() else { return (self.audio(), false) };
            actual = readback;
            proof = observed;
            let expected_default = if same_sink { &switch.to } else { &switch.from };
            if !set_port || !identity_matches(&proof, epoch, expected_default, &switch.destination_port)
                || !allowed() || !switch.live(Instant::now())
            {
                // No blind rollback/retry. Report the host's actual route
                // even when the port command failed or an external actor won.
                return (Some(actual), false);
            }
            wrote_port = true;
        }
        if same_sink {
            return (Some(actual), wrote_port); // never reselect the existing default
        }
        if !identity_matches(&proof, epoch, &switch.from, &switch.destination_port)
            || !allowed() || !switch.live(Instant::now()) || !self.qam_pulse_peer_is(switch)
        {
            return (Some(actual), false);
        }
        if !wrote_port && let Some(gate) = &mut write_gate {
            epoch = OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            gate.last_mute = None;
        }
        let set_default = allowed() && switch.live(Instant::now()) && self.exec.command("pactl", &[
            "--server", &switch.peer, "set-default-sink", &switch.destination.name,
        ]).is_some();
        let Some((readback, observed)) = self.pinned_qam_pulse() else { return (self.audio(), false) };
        let confirmed = set_default && allowed() && switch.live(Instant::now())
            && identity_matches(&observed, epoch, &switch.to, &switch.destination_port)
            && readback.current.target == switch.to;
        (Some(readback), confirmed)
    }

    fn pulse_outputs(&mut self) -> Option<Vec<Output>> {
        let mut names = std::collections::HashSet::new();
        let mut indices = std::collections::HashSet::new();
        let list = self.exec.command("pactl", &["list", "short", "sinks"])?;
        let mut outputs = vec![];
        for row in list.lines().filter(|s| !s.trim().is_empty()) {
            let mut cols = row.split_whitespace();
            let index = cols.next()?.parse().ok()?;
            let name = cols.next()?;
            if !sane_name(name) {
                continue;
            }
            if !names.insert(name) || !indices.insert(index) {
                return None;
            }
            if super::super::audio_mixer::mono::auxiliary_inlet(Some(name)) { continue; }
            let target = Target::Pulse { name: name.into(), index };
            outputs.push(Output { target, label: label(None, name) });
        }
        Some(outputs)
    }

    fn pulse_text(&mut self, default: &str) -> Option<Audio> {
        // A same-name replacement can occur between the separate level reads.
        let outputs = self.pulse_outputs()?;
        let current = outputs.iter().find(|o| matches!(&o.target, Target::Pulse { name, .. } if name == default))?.clone();
        let raw = self.exec.command("pactl", &["get-sink-volume", default])?;
        let volume = raw
            .strip_prefix("Volume:")?
            .split_whitespace()
            .filter_map(|v| v.strip_suffix('%'))
            .map(str::parse::<u16>)
            .collect::<Result<Vec<_>, _>>()
            .ok()?
            .into_iter()
            .max()?;
        let muted = match self.exec.command("pactl", &["get-sink-mute", default])?.trim() {
            "Mute: yes" => true,
            "Mute: no" => false,
            _ => return None,
        };
        if self.pulse_outputs()? != outputs {
            return None;
        }
        Some(Audio { current, outputs, volume, muted })
    }

    /// Only Settings' slow, read-only request uses the pinned local peer
    /// and exact JSON row for both managed Audio and its stronger evidence.
    /// Never equate a Wire numeric node id with a Pulse index.
    fn pinned_settings_output(&mut self) -> Option<(AudioObservation,super::SettingsOutputWitness)> {
        use super::super::audio_mixer::{self,SettingsAudioKind,SettingsAudioServer};
        let epoch=settings_output_epoch();
        let (peer,dev,ino)=settings_output_peer()?;
        let first=self.exec.command("pactl",&["--server",&peer,"info"])?;
        let info=audio_mixer::settings_audio_server_info(&first)?;
        let default=info.1.filter(|name|sane_name(name))?;
        let raw=self.exec.command("pactl",&["--server",&peer,"--format=json","list","sinks"])?;
        let second=self.exec.command("pactl",&["--server",&peer,"info"])?;
        if audio_mixer::settings_audio_server_info(&second)!=Some(info)
            || settings_output_peer().as_ref()!=Some(&(peer,dev,ino))
            || settings_output_epoch()!=epoch {return None;}
        let server=SettingsAudioServer{cookie:info.0,socket_device:dev,socket_inode:ino};
        let rows=audio_mixer::settings_audio_nodes(&raw,SettingsAudioKind::Output,server,Some(default))?;
        let mut defaults=rows.iter().filter(|node|node.is_default);
        let node=defaults.next()?;
        if defaults.next().is_some(){return None;}
        let port=super::Controls::settings_output_port(&raw,&node.target)?;
        let obs=pulse_snapshot_detailed(default,&raw)?;
        let same=match (&obs.audio.current.target,&port) {
            (Target::Pulse{name,index},None)=>name==&node.target.name && *index==node.target.index,
            (Target::PulsePort{name,index,port:active},Some(port))=>
                name==&node.target.name && *index==node.target.index && active==port,
            _=>false,
        };
        if !same || node.volume.map(u16::from)!=Some(obs.audio.volume) || node.mute!=Some(obs.audio.muted)
            || settings_output_epoch()!=epoch {return None;}
        let observed_at=Instant::now();
        let proof=super::SettingsOutputWitness{target:node.target.clone(),port,
            managed:obs.audio.current.target.clone(),host_epoch:epoch,observed_at};
        Some((obs,proof))
    }

    // A positively observed internal default is not a generic backend
    // failure: do not fall back to a different graph and guess its physical sink.
    fn pulse_observation(&mut self) -> Result<Option<AudioObservation>, ()> {
        let Some(before) = self.exec.command("pactl", &["get-default-sink"]) else { return Ok(None); };
        let default = before.trim();
        if super::super::audio_mixer::mono::auxiliary_inlet(Some(default)) { return Err(()); }
        if !sane_name(default) { return Ok(None); }
        let obs = match self.exec.command("pactl", &["--format=json", "list", "sinks"]) {
            Some(data) => pulse_snapshot_detailed(default, &data),
            None => self.pulse_text(default).map(AudioObservation::unwitnessed),
        };
        let Some(after) = self.exec.command("pactl", &["get-default-sink"]) else { return Ok(None); };
        if super::super::audio_mixer::mono::auxiliary_inlet(Some(after.trim())) { return Err(()); }
        if default != after.trim() { return Ok(None); }
        Ok(obs)
    }

    fn pulse_detailed(&mut self) -> Option<AudioObservation> {
        self.pulse_observation().ok().flatten()
    }

    fn physical_audio_observation(&mut self) -> Option<AudioObservation> {
        self.pulse_observation().ok()?.or_else(|| self.wire_detailed())
    }

    fn physical_audio(&mut self) -> Option<Audio> {
        self.physical_audio_observation().map(|obs| obs.audio)
    }

    fn pulse(&mut self) -> Option<Audio> {
        self.pulse_detailed().map(|obs| obs.audio)
    }

    fn wire_detailed(&mut self) -> Option<AudioObservation> {
        self.wire().map(AudioObservation::unwitnessed)
    }

    fn wire_choices(&mut self, current: &Output) -> Option<Vec<Output>> {
        let status = self.exec.command("wpctl", &["status", "-n"])?;
        let mut audio = false;
        let mut sinks = false;
        let mut choices = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut found = false;
        for line in status.lines() {
            let text = line.trim_start_matches(|c: char| c.is_whitespace() || "│├└─|+-".contains(c)).trim();
            if text.is_empty() {
                continue;
            }
            if !audio {
                audio = text == "Audio";
                continue;
            }
            if !sinks {
                if matches!(text, "Video" | "Settings") {
                    return None;
                }
                sinks = text == "Sinks:";
                continue;
            }
            if text.ends_with(':') || matches!(text, "Video" | "Settings") {
                break;
            }
            // Never offer a video node, stream, source or unchecked numeric ID.
            let (left, tail) = text.trim_start_matches('*').trim().split_once(". ")?;
            let id = left.parse::<u32>().ok()?;
            let name = tail.split_whitespace().next()?;
            if seen.len() >= 8 || !sane_name(name) || !seen.insert(id)
            {
                return None;
            }
            if super::super::audio_mixer::mono::auxiliary_inlet(Some(name)) {
                if text.starts_with('*') { return None; }
                continue;
            }
            let item = if text.starts_with('*') {
                if found {
                    return None;
                }
                found = true;
                current.clone()
            } else {
                let Some(inspected) = self.exec.command("wpctl", &["inspect", &id.to_string()]) else {
                    // A non-default output disappeared mid-hotplug (e.g. headphones unplugged).
                    // Skip it instead of discarding the rest of the verified sink inventory.
                    continue;
                };
                wire_output(&inspected)?
            };
            if !matches!(&item.target,Target::Wire{id:i,name:n,..} if *i==id && n==name) {
                return None;
            }
            choices.push(item);
        }
        found.then_some(choices)
    }

    fn wire(&mut self) -> Option<Audio> {
        let inspect = ["inspect", DEFAULT];
        let current = wire_output(&self.exec.command("wpctl", &inspect)?)?;
        let Target::Wire { id, .. } = &current.target else { return None };
        let (volume, muted) = wire_levels(&self.exec.command("wpctl", &["get-volume", &id.to_string()])?)?;
        let outputs = self.wire_choices(&current).unwrap_or_default();
        let after = wire_output(&self.exec.command("wpctl", &inspect)?)?;
        if current.target != after.target {
            return None;
        }
        // Without a verified inventory, keep output selection disabled.
        Some(Audio { current, outputs, volume, muted })
    }

    pub(super) fn set_named_light(&mut self, path: &Path, raw: u32) -> bool {
        let Some(name) = path.file_name().and_then(|s| s.to_str()).filter(|s| sane_name(s)) else {
            return false;
        };
        self.exec.command("brightnessctl", &["--class=backlight", "--device", name, "set", &raw.to_string()]).is_some()
    }
    fn write(&mut self, target: &Target, operation: &str, value: &str) -> bool {
        if super::mono_inlet_target(target) { return false; }
        match target {
            Target::Pulse { name, .. } | Target::PulsePort { name, .. } => {
                self.exec.command("pactl", &[operation, name, value]).is_some()
            }
            Target::Wire { id, .. } => {
                let op = match operation {
                    "set-sink-volume" => "set-volume",
                    "set-sink-mute" => "set-mute",
                    _ => return false,
                };
                self.exec.command("wpctl", &[op, &id.to_string(), value]).is_some()
            }
        }
    }

    fn check_ssh_session_active(&mut self) -> bool {
        if self.exec.ssh_env_active() {
            return true;
        }
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            if self
                .exec
                .read_proc_net_tcp(path)
                .is_some_and(|text| proc_net_has_established_ssh(&text))
            {
                return true;
            }
        }
        false
    }

    fn read_radios(&mut self) -> Radios {
        let rfkill = self
            .exec
            .command("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"])
            .as_deref()
            .and_then(parse_rfkill);
        let nm_wifi = self
            .exec
            .command("/usr/bin/nmcli", &["--wait", "1", "--colors", "no", "radio", "wifi"])
            .as_deref()
            .and_then(parse_nmcli_radio);
        let bt_ctrl = self
            .exec
            .command("bluetoothctl", &["show"])
            .as_deref()
            .map(parse_bluetoothctl_show)
            .unwrap_or(RadioState::Unknown);

        let wifi = match (rfkill.and_then(|r| r.wifi), nm_wifi) {
            (Some(RadioState::Unavailable), _) => RadioState::Unavailable,
            (Some(RadioState::Off), _) => RadioState::Off,
            (_, Some(true)) => RadioState::On,
            (_, Some(false)) => RadioState::Off,
            (Some(state), None) => state,
            (None, None) => {
                if rfkill.is_some_and(|r| r.any) {
                    RadioState::Unavailable
                } else {
                    RadioState::Unknown
                }
            }
        };
        let bluetooth = match (rfkill.and_then(|r| r.bluetooth), bt_ctrl) {
            (Some(RadioState::Unavailable), _) => RadioState::Unavailable,
            (Some(RadioState::Off), _) => RadioState::Off,
            (_, state @ (RadioState::On | RadioState::Off | RadioState::Unavailable)) => state,
            (Some(state), RadioState::Unknown) => state,
            (None, RadioState::Unknown) => {
                if rfkill.is_some_and(|r| r.any) {
                    RadioState::Unavailable
                } else {
                    RadioState::Unknown
                }
            }
        };
        let airplane_mode = if rfkill.is_some_and(|r| r.other_unblocked)
            || wifi == RadioState::On
            || bluetooth == RadioState::On
        {
            RadioState::Off
        } else if (wifi == RadioState::Off || bluetooth == RadioState::Off)
            && wifi != RadioState::Unknown
            && bluetooth != RadioState::Unknown
        {
            RadioState::On
        } else if wifi == RadioState::Unavailable && bluetooth == RadioState::Unavailable {
            RadioState::Unavailable
        } else {
            RadioState::Unknown
        };
        let ssh_active = self.check_ssh_session_active();
        Radios { wifi, bluetooth, airplane_mode, ssh_active }
    }

    fn read_default_mic(
        &mut self,
        wpctl_snap: Option<&WpctlStatusSnapshot>,
    ) -> (Option<String>, Option<u8>, Option<bool>, bool) {
        // A successful but undecodable independent response is not proof of
        // absence. Keep that witness separately from the parsed readback.
        if wpctl_snap.is_some_and(|s| s.sources.iter().any(|row| row.is_default)
            && s.unique_default_source().is_none())
        {
            return (None, None, None, true);
        }
        if let Some(src) = wpctl_snap.and_then(WpctlStatusSnapshot::unique_default_source) {
            let id = src.id.clone();
            if let Some(vol) = src.volume_pct {
                return (Some(id), Some(vol.min(100)), Some(src.muted), true);
            }
            if let Some((vol, muted)) = self
                .exec
                .command("wpctl", &["get-volume", &id])
                .as_deref()
                .and_then(wire_levels)
            {
                return (Some(id), Some(vol.min(100) as u8), Some(muted), true);
            }
            return (Some(id), None, None, true);
        }
        let wire_reply = self.exec.command("wpctl", &["get-volume", DEFAULT_SOURCE]);
        if let Some((vol, muted)) = wire_reply.as_deref().and_then(wire_levels) {
            return (
                Some(DEFAULT_SOURCE.to_owned()),
                Some(vol.min(100) as u8),
                Some(muted),
                true,
            );
        }
        let pulse_reply = self.exec.command("pactl", &["get-source-volume", DEFAULT_PULSE_SOURCE]);
        if let Some(vol) = pulse_reply.as_deref().and_then(super::super::parse_pactl_volume) {
            let muted = self
                .exec
                .command("pactl", &["get-source-mute", DEFAULT_PULSE_SOURCE])
                .as_deref()
                .and_then(super::super::parse_pactl_mute);
            return (Some(DEFAULT_PULSE_SOURCE.to_owned()), Some(vol.min(100)), muted, true);
        }
        (None, None, None, wire_reply.is_some() || pulse_reply.is_some())
    }

    fn read_mixer_snapshot(&mut self, priority: Option<PulsePriority>) -> MixerSnapshot {
        let wpctl_raw = self.exec.command("wpctl", &["status"]);
        let no_sources = wpctl_raw.as_deref().is_some_and(wpctl_status_confirms_empty_sources);
        let wpctl_snap = wpctl_raw.as_deref().map(parse_wpctl_status);
        // Prioritize the exact, bracketed identity/levels within the existing
        // probe budget. A missing [vol:] or status must not spend it on a
        // redundant alias/number read before inspect. A contradictory actual
        // graph is still a failure; aliases remain observation-only fallback.
        let inspected_raw = self.exec.command("wpctl", &["inspect", DEFAULT_SOURCE]);
        let inspected_mic = inspected_raw.as_deref().and_then(wire_mic_node).map(|node| node.target);
        let independent_inspect_reply = inspected_raw.is_some();
        let mic = inspected_mic.and_then(|target| {
            let Target::Wire { id, serial, name } = &target else { return None };
            if wpctl_snap.as_ref().is_some_and(|s| s.conflicts_with_default_source(*id)) {
                return None;
            }
            let concrete = id.to_string();
            let (volume, muted) = wire_levels(&self.exec.command("wpctl", &["get-volume", &concrete])?)?;
            if self.default_mic_target().as_ref() != Some(&target) { return None; }
            let source = format!("wire:{id}:{serial}:{name}");
            Some((source, volume.min(u16::from(super::super::audio_mixer::MAX_VOLUME_PCT)) as u8, muted, target))
        });
        let (mic_source_id, mic_volume_pct, mic_muted, mic_target, independent_source_reply) = if let Some((source, level, muted, target)) = mic {
            (Some(source), Some(level), Some(muted), Some(target), true)
        } else {
            let (source, level, muted, reply) = self.read_default_mic(wpctl_snap.as_ref());
            (source, level, muted, None, reply)
        };

        let pulse = observe_pulse_inventory(&mut |tool, args| self.exec.command(tool, args), priority);
        let (streams, stream_backend) = resolve_mixer_inventory(pulse, wpctl_snap);
        let bt_audio_cards = self
            .exec
            .command("pactl", &["list", "cards"])
            .as_deref()
            .map(parse_pactl_list_cards_bluetooth)
            .unwrap_or_default();
        // Preserve a positive inspect even if its level read later failed.
        // An undecodable successful independent response also leaves presence
        // unknown. Only a complete, explicit empty graph without any such
        // witness is a confirmed absent source.
        let observed_no_mic_source = no_sources && !independent_inspect_reply && !independent_source_reply
            && mic_source_id.is_none() && mic_volume_pct.is_none()
            && mic_muted.is_none() && mic_target.is_none();
        MixerSnapshot {
            streams,
            stream_backend,
            mic_source_id,
            mic_volume_pct,
            mic_muted,
            mic_target,
            observed_no_mic_source,
            bt_audio_cards,
        }
    }

    fn write_bt_card_profile(&mut self, card_name: &str, profile_name: &str) -> bool {
        let Ok(cmd) = set_card_profile(card_name, profile_name) else {
            return false;
        };
        let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
        let Some(raw) = self.exec.command("pactl", &["list","cards"]) else { return false };
        if !parse_pactl_list_cards_bluetooth(&raw).iter().any(|c| c.card_name == card_name
            && c.profiles.iter().any(|p| p.name == profile_name && p.available)) { return false; }
        self.exec.command(&cmd.program, &args).is_some() && self.exec.command("pactl", &["list","cards"])
            .is_some_and(|raw| parse_pactl_list_cards_bluetooth(&raw).iter()
                .any(|c| c.card_name == card_name && c.active_profile == profile_name))
    }

    fn wifi_device_object(&mut self, device: &str) -> Option<String> {
        if !net_diag::is_valid_net_device(device) { return None; }
        let raw = self.exec.command("/usr/bin/nmcli", &[
            "--wait", "2", "--colors", "no", "-g", "GENERAL.DBUS-PATH", "device", "show", device,
        ])?;
        let path = raw.trim();
        let id = path.strip_prefix("/org/freedesktop/NetworkManager/Devices/")?;
        (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| path.to_owned())
    }

    fn unique_wifi_device(&mut self) -> Option<WifiScanDevice> {
        let raw = self.exec.command("/usr/bin/nmcli", &[
            "--wait", "2", "--colors", "no", "-t", "-f", "DEVICE,TYPE", "device", "status",
        ])?;
        let mut wifi = raw.lines().filter_map(|row| {
            let (name, kind) = row.trim().split_once(':')?;
            (kind == "wifi").then_some(name)
        });
        let name = wifi.next()?;
        if wifi.next().is_some() { return None; }
        Some(WifiScanDevice { name: name.to_owned(), object: self.wifi_device_object(name)? })
    }

    fn nm_service_owner(&mut self) -> Option<String> {
        let output = self.exec.command("/usr/bin/busctl", &[
            "--system", "--no-pager", "call", "org.freedesktop.DBus",
            "/org/freedesktop/DBus", "org.freedesktop.DBus",
            "GetNameOwner", "s", "org.freedesktop.NetworkManager",
        ])?;
        let owner = net_diag::decode_busctl_string(&output)?;
        net_diag::is_nm_bus_owner(owner).then(|| owner.to_owned())
    }

    fn read_profile_proxy_mode(
        &mut self,
        owner: &str,
        identity: &net_diag::WifiLinkIdentity,
    ) -> net_diag::HttpProxyState {
        use net_diag::HttpProxyState;
        let uuid_out = self.exec.command("/usr/bin/busctl", &[
            "--system", "--no-pager", "get-property", owner, &identity.activation_path,
            "org.freedesktop.NetworkManager.Connection.Active", "Uuid",
        ]);
        let Some(uuid) = uuid_out.as_deref().and_then(net_diag::decode_busctl_string)
            .filter(|uuid| net_diag::is_valid_nmcli_uuid(uuid)) else {
            return HttpProxyState::Unknown;
        };
        // Query only the enum. Never dump a whole profile, PAC script/URL,
        // HTTP endpoint, secrets or the user's inherited environment.
        self.exec.command("/usr/bin/nmcli", &[
            "--wait", "2", "--colors", "no", "-g", "proxy.method",
            "connection", "show", "uuid", uuid,
        ]).as_deref().map(net_diag::nm_http_proxy_mode).unwrap_or_default()
    }

    pub(super) fn read_scoped_wifi_details(
        &mut self,
    ) -> (Option<net_diag::WifiConnectionDetail>, Option<(WifiNetworkDetails, Instant)>) {
        let owner = self.nm_service_owner();
        let before = self.exec.command("/usr/bin/nmcli", &[
            "--wait", "2", "--colors", "no", "-t", "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,GENERAL.CONNECTION,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.DNS",
            "device", "show",
        ]);
        let detail = before.as_deref().and_then(parse_nmcli_device_detail);
        let observed = (|| {
            let observed_at = Instant::now();
            let owner = owner?;
            let mut fresh = detail.clone()?;
            let before = net_diag::active_wifi_identity(before.as_deref()?)?;
            if fresh.device != before.device {
                return None;
            }
            let proxy = self.read_profile_proxy_mode(&owner, &before);
            let after = self.exec.command("/usr/bin/nmcli", &[
                "--wait", "2", "--colors", "no", "-t", "-f",
                "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH",
                "device", "show",
            ])?;
            if net_diag::active_wifi_identity(&after).as_ref() != Some(&before)
                || self.nm_service_owner().as_deref() != Some(owner.as_str())
            {
                return None;
            }
            // GENERAL.CONNECTION is a profile label, not the broadcast name.
            fresh.ssid.clear();
            Some((WifiNetworkDetails { detail: fresh, proxy }, observed_at))
        })();
        (detail, observed)
    }

    fn nm_wifi_properties(
        &mut self, owner: &str, path: &str, interface: &str, properties: &[&str],
    ) -> Option<String> {
        let mut args = vec!["--system", "--no-pager", "get-property", owner, path, interface];
        args.extend_from_slice(properties);
        self.exec.command("/usr/bin/busctl", &args)
    }

    fn ethernet_witness(
        &mut self, owner: &str, sample: &net_diag::EthernetSample,
    ) -> Option<net_diag::EthernetWitness> {
        let props = self.nm_wifi_properties(owner, &sample.device_path,
            "org.freedesktop.NetworkManager.Device",
            &["DeviceType", "State", "ActiveConnection", "Ip4Config", "Ip6Config",
              "Ip4Connectivity", "Ip6Connectivity"])?;
        let mut fields = props.lines();
        let unsigned = |value: &str| value.trim().strip_prefix("u ")?.parse::<u32>().ok();
        if unsigned(fields.next()?)? != 1 || unsigned(fields.next()?)? != sample.state {
            return None;
        }
        let activation = net_diag::decode_nm_object(fields.next()?,
            "/org/freedesktop/NetworkManager/ActiveConnection/")?;
        if activation != sample.activation.as_deref() {
            return None;
        }
        let ip4 = net_diag::decode_nm_object(fields.next()?,
            "/org/freedesktop/NetworkManager/IP4Config/")?.map(str::to_owned);
        let ip6 = net_diag::decode_nm_object(fields.next()?,
            "/org/freedesktop/NetworkManager/IP6Config/")?.map(str::to_owned);
        let connectivity = [unsigned(fields.next()?)?, unsigned(fields.next()?)?];
        if fields.next().is_some() {
            return None;
        }
        let carrier = net_diag::decode_nm_bool(&self.nm_wifi_properties(
            owner, &sample.device_path, "org.freedesktop.NetworkManager.Device.Wired", &["Carrier"],
        )?)?;
        let (default4, default6) = if carrier && sample.state == 100 && let Some(path) = activation {
            let props = self.nm_wifi_properties(owner, path,
                "org.freedesktop.NetworkManager.Connection.Active", &["Default", "Default6"])?;
            let mut fields = props.lines();
            let default = (net_diag::decode_nm_bool(fields.next()?)?,
                net_diag::decode_nm_bool(fields.next()?)?);
            if fields.next().is_some() { return None; }
            default
        } else {
            (false, false)
        };
        Some(net_diag::EthernetWitness { carrier, ip4, ip6, default4, default6, connectivity })
    }

    fn ip_route_observation(&mut self, args: &[&str]) -> Option<String> {
        // Only fixed, read-only iproute2 queries to the local kernel. No
        // simulated destination probe, service activation or PATH lookup.
        self.exec.command("/usr/sbin/ip", args)
            .or_else(|| self.exec.command("/usr/bin/ip", args))
    }

    fn read_kernel_default(&mut self, ipv6: bool, closing: bool)
        -> (DefaultRoute<KernelDefaultRoute>, Option<usize>)
    {
        let family = if ipv6 { "-6" } else { "-4" };
        let prefix = if ipv6 { "::/0" } else { "0.0.0.0/0" };
        let rule = ["-j", family, "rule", "show"];
        let route = ["-j", family, "route", "show", "table", "all", "exact", prefix];
        if closing {
            let Some(raw) = self.ip_route_observation(&route) else { return Default::default() };
            let policy = self.ip_route_observation(&rule).as_deref().and_then(|raw| default_policy_shape(raw, ipv6));
            return (policy.map_or(DefaultRoute::Unknown, |_| kernel_default_observation(&raw, ipv6)), policy);
        }
        let policy = self.ip_route_observation(&rule).as_deref().and_then(|raw| default_policy_shape(raw, ipv6));
        if policy.is_none() { return Default::default(); }
        let observed = self.ip_route_observation(&route).map_or(DefaultRoute::Unknown,
            |raw| kernel_default_observation(&raw, ipv6));
        (observed, policy)
    }

    fn kernel_link_observation(&mut self, device: &str) -> Option<String> {
        if !net_diag::is_valid_net_device(device) {
            return None;
        }
        // Read only this exact selected port. Never broadcast, scan or probe
        // a destination. Run through the same bounded executor as route reads.
        self.ip_route_observation(&["-j", "link", "show", "dev", device])
    }

    fn read_kernel_link_port(&mut self, device: &str) -> Option<KernelLinkPort> {
        kernel_link_port(&self.kernel_link_observation(device)?, device)
    }

    fn read_default_port(&mut self, ipv6: bool, closing: bool)
        -> (DefaultRoute<(KernelDefaultRoute, KernelLinkPort)>, Option<usize>)
    {
        let (route, policy) = self.read_kernel_default(ipv6, closing);
        let observation = match route {
            DefaultRoute::Present(route) => self.read_kernel_link_port(&route.device)
                .map(|port| (route, port)).into(),
            DefaultRoute::VerifiedAbsent => DefaultRoute::VerifiedAbsent,
            DefaultRoute::Unknown => DefaultRoute::Unknown,
        };
        (observation, policy)
    }

    fn read_bound_default_interfaces(&mut self) -> [DefaultRoute<String>; 2] {
        let v4 = self.read_default_port(false, false);
        let v6 = self.read_default_port(true, false);
        // Bracket the two families in one bounded read. A disappeared or
        // replaced port invalidates only its family; split defaults remain
        // distinct and are display-only (never a speed-source selector).
        let v6_after = self.read_default_port(true, true);
        let v4_after = self.read_default_port(false, true);
        type Witness = (DefaultRoute<(KernelDefaultRoute, KernelLinkPort)>, Option<usize>);
        let keep = |before: Witness, after: Witness| {
            // Even two valid policies cannot be stitched if an IPv6 rule
            // appeared/disappeared between the opening and closing samples.
            if before == after { before.0 } else { DefaultRoute::Unknown }
        };
        let (v4, v6) = (keep(v4, v4_after), keep(v6, v6_after));
        if let (Some((r4, p4)), Some((r6, p6))) = (v4.interface(), v6.interface())
            && ((r4.device == r6.device) != (p4.ifindex == p6.ifindex)
                || (p4.ifindex == p6.ifindex && p4 != p6))
        {
            // Same name with two ifindices or one ifindex renamed between
            // family reads: there is no coherent joint observation.
            return Default::default();
        }
        [v4.map(|(r, _)| r.device), v6.map(|(r, _)| r.device)]
    }

    fn read_bound_ethernet(&mut self) -> Option<net_diag::EthernetReadback> {
        // Use the same bounded, locale-stable device-show executor as Wi-Fi,
        // without scan/connect, profile names, route probes or global status.
        const ROUTES: &[&str] = &[
            "--wait", "1", "--colors", "no", "-t", "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS,IP6.GATEWAY,IP6.DNS",
            "device", "show",
        ];
        let owner = self.nm_service_owner()?;
        let before = net_diag::ethernet_samples(&self.exec.command("/usr/bin/nmcli", ROUTES)?)?;
        let proofs = before.iter().map(|sample| self.ethernet_witness(&owner, sample))
            .collect::<Option<Vec<_>>>()?;
        // Rates are separate optional evidence, bracketed by the same
        // device/activation/carrier/route/service proofs as the address group.
        // A missing property does not invalidate otherwise proven IP data.
        let rates = before.iter().zip(&proofs).map(|(sample, proof)| {
            if !proof.carrier || sample.state != 100 || sample.activation.is_none() {
                return None;
            }
            let raw = self.nm_wifi_properties(&owner, &sample.device_path,
                "org.freedesktop.NetworkManager.Device.Wired", &["Speed"])?;
            net_diag::decode_nm_link_rate(&raw, true)
        }).collect::<Vec<_>>();
        let mut during = net_diag::ethernet_samples(&self.exec.command("/usr/bin/nmcli", ROUTES)?)?;
        if during != before || during.iter().zip(&proofs)
            .any(|(sample, proof)| self.ethernet_witness(&owner, sample).as_ref() != Some(proof))
            || self.nm_service_owner().as_deref() != Some(owner.as_str())
        {
            return None;
        }
        for (sample, rate) in during.iter_mut().zip(rates) {
            sample.routes.link_rate_kbps = rate;
        }
        net_diag::project_ethernet(during, proofs)
    }

    fn wifi_route_witness(
        &mut self, owner: &str, link: &net_diag::WifiLinkIdentity,
    ) -> Option<net_diag::WifiRouteWitness> {
        // Add only properties to the existing local, owner-bound bracket.
        // Older services without Connectivity properties must retain their
        // proved routes/AP, with unknown (not no-Internet) reachability.
        let interface = "org.freedesktop.NetworkManager.Device";
        let (config, reachability_fields) = match self.nm_wifi_properties(owner, &link.device_path,
            interface, &["ActiveConnection", "Ip4Config", "Ip6Config", "Ip4Connectivity", "Ip6Connectivity"])
        {
            Some(config) => (config, true),
            None => (self.nm_wifi_properties(owner, &link.device_path,
                interface, &["ActiveConnection", "Ip4Config", "Ip6Config"])?, false),
        };
        let mut fields = config.lines();
        let activation = net_diag::decode_nm_object(fields.next()?,
            concat!("/org/freedesktop/NetworkManager/", "ActiveConnection/"))??;
        if activation != link.activation_path.as_str() {
            return None;
        }
        let ip4 = net_diag::decode_nm_object(fields.next()?,
            concat!("/org/freedesktop/NetworkManager/", "IP4Config/"))?.map(str::to_owned);
        let ip6 = net_diag::decode_nm_object(fields.next()?,
            concat!("/org/freedesktop/NetworkManager/", "IP6Config/"))?.map(str::to_owned);
        let connectivity = if reachability_fields {
            let parse = |field: Option<&str>| field.and_then(|raw| {
                raw.trim().strip_prefix("u ")?.parse::<u8>().ok().filter(|code| (1..=4).contains(code))
            });
            [parse(fields.next()), parse(fields.next())]
        } else { [None; 2] };
        if fields.next().is_some() { return None; }
        let ap = self.nm_wifi_properties(owner, &link.device_path,
            "org.freedesktop.NetworkManager.Device.Wireless", &["ActiveAccessPoint"])?;
        let ap = net_diag::decode_nm_object(&ap,
            concat!("/org/freedesktop/NetworkManager/", "AccessPoint/"))?.map(str::to_owned);
        let default = self.nm_wifi_properties(owner, &link.activation_path,
            "org.freedesktop.NetworkManager.Connection.Active", &["Default", "Default6"])?;
        let mut defaults = default.lines();
        let default4 = net_diag::decode_nm_bool(defaults.next()?)?;
        let default6 = net_diag::decode_nm_bool(defaults.next()?)?;
        if defaults.next().is_some() { return None; }
        Some(net_diag::WifiRouteWitness { ap, ip4, ip6, default4, default6, connectivity })
    }

    /// Optional nl80211 station readback. An unavailable optional command
    /// never becomes a fake directional sample. A positively observed
    /// replacement retires this Wi-Fi group without touching wired/default
    /// evidence. Call after proving the independent legacy sample so a
    /// missing iw/driver feature cannot consume its proof budget.
    fn read_wifi_station_rates(
        &mut self,
        owner: &str,
        link: &net_diag::WifiLinkIdentity,
        ap: &str,
        identity_args: &[&str],
        read_only_peer: &mut Option<String>,
    ) -> Result<Option<WifiLinkRates>, ()> {
        let ap_iface = "org.freedesktop.NetworkManager.AccessPoint";
        let Some(raw) = self.nm_wifi_properties(owner, ap, ap_iface, &["HwAddress"]) else {
            return Ok(None);
        };
        let Some(peer) = net_diag::nm_station_peer(&raw) else { return Ok(None) };
        // Reuse this already-read BSSID. The caller still has to close the
        // device/activation/AP/service bracket; no optional rate is required.
        *read_only_peer = Some(peer.to_ascii_lowercase());
        let Some(port) = self.read_kernel_link_port(&link.device) else { return Ok(None) };
        let args = ["dev", link.device.as_str(), "station", "get", peer];
        // GET for exactly the verified station. No scan, active probe,
        // interface writes, global station dump, shell or PATH resolution.
        let raw_rates = self.exec.command("/usr/sbin/iw", &args)
            .or_else(|| self.exec.command("/usr/bin/iw", &args));
        let Some(rates) = raw_rates.as_deref()
            .and_then(|raw| parse_station_rates(raw, &link.device, peer))
        else {
            return Ok(None);
        };
        let Some(raw_port) = self.kernel_link_observation(&link.device) else { return Ok(None) };
        if kernel_link_port(&raw_port, &link.device).as_ref() != Some(&port) {
            return Err(());
        }
        let Some(raw_identity) = self.exec.command("/usr/bin/nmcli", identity_args) else {
            return Ok(None);
        };
        if net_diag::active_wifi_identity(&raw_identity).as_ref() != Some(link) {
            return Err(());
        }
        let Some(raw_ap) = self.nm_wifi_properties(owner, &link.device_path,
            "org.freedesktop.NetworkManager.Device.Wireless", &["ActiveAccessPoint"])
        else {
            return Ok(None);
        };
        let Some(current_ap) = net_diag::decode_nm_object(
            &raw_ap, "/org/freedesktop/NetworkManager/AccessPoint/")
        else {
            return Ok(None);
        };
        if current_ap != Some(ap) {
            return Err(());
        }
        let Some(closing_peer) = self.nm_wifi_properties(owner, ap, ap_iface, &["HwAddress"]) else {
            return Ok(None);
        };
        let Some(closing_peer) = net_diag::nm_station_peer(&closing_peer) else { return Ok(None) };
        if !closing_peer.eq_ignore_ascii_case(peer) {
            return Err(());
        }
        match self.nm_service_owner().as_deref() {
            Some(current) if current == owner => Ok(Some(rates)),
            Some(_) => Err(()),
            None => Ok(None),
        }
    }

    #[cfg(test)]
    fn read_bound_wifi_details(
        &mut self,
    ) -> (Option<net_diag::WifiConnectionDetail>, Option<(net_diag::ScopedWifiReadback, Instant)>) {
        let (detail, readback, _) = self.read_bound_wifi_details_and_target();
        (detail, readback)
    }

    fn read_bound_wifi_details_and_target(&mut self) -> (
        Option<net_diag::WifiConnectionDetail>, Option<(net_diag::ScopedWifiReadback, Instant)>,
        Option<WifiDisconnectTarget>,
    ) {
        const IDENTITY: &[&str] = &[
            "--wait", "2", "--colors", "no", "-t", "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH",
            "device", "show",
        ];
        let observed_at = Instant::now();
        let owner = self.nm_service_owner();
        let before = owner.as_ref().and_then(|_| self.exec.command("/usr/bin/nmcli", IDENTITY))
            .as_deref().and_then(net_diag::active_wifi_identity);
        // A reused interface name cannot authenticate any address family.
        // Bracket the existing NM union with the exact physical port (including
        // ifindex); this read is the same bounded, selected-device witness
        // already used by directional rates and system default interfaces.
        let port = before.as_ref().and_then(|link| self.read_kernel_link_port(&link.device));
        let witness = owner.as_deref().zip(before.as_ref())
            .filter(|_| port.is_some())
            .and_then(|(owner, link)| self.wifi_route_witness(owner, link));
        const ROUTES: &[&str] = &[
            "--wait", "2", "--colors", "no", "-t", "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,GENERAL.CONNECTION,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS,IP6.GATEWAY,IP6.DNS",
            "device", "show",
        ];
        let raw = self.exec.command("/usr/bin/nmcli", ROUTES);
        // Picker/write confirmation has its own established legacy input.
        let detail = raw.as_deref().and_then(parse_nmcli_device_detail);
        let mut disconnect = None;
        let readback = (|| {
            let owner = owner.as_deref()?;
            let before = before.as_ref()?;
            let port = port.as_ref()?;
            let witness = witness?;
            let (during, routes, ipv6) = net_diag::scoped_wifi_lease(raw.as_deref()?)?;
            if &during != before { return None; }
            let ap = witness.ap.as_deref().and_then(|path| {
                let readings = self.nm_wifi_properties(owner, path,
                    "org.freedesktop.NetworkManager.AccessPoint", &["Ssid", "Strength"])?;
                let mut fields = readings.lines();
                let ssid = fields.next()?;
                let strength = fields.next();
                if fields.next().is_some() { return None; }
                net_diag::decode_wifi_broadcast(ssid, strength)
            });
            // An active AP object (not an SSID or AP advertised maximum)
            // binds the negotiated Wireless.Bitrate to this association.
            let link_rate_kbps = witness.ap.as_ref().and_then(|_| {
                let raw = self.nm_wifi_properties(owner, &before.device_path,
                    "org.freedesktop.NetworkManager.Device.Wireless", &["Bitrate"])?;
                net_diag::decode_nm_link_rate(&raw, false)
            });
            let proxy = self.read_profile_proxy_mode(owner, before);
            let closing = self.wifi_route_witness(owner, before)?;
            if !witness.same_routes(&closing)
                || self.exec.command("/usr/bin/nmcli", IDENTITY).as_deref()
                    .and_then(net_diag::active_wifi_identity).as_ref() != Some(before)
                || self.nm_service_owner().as_deref() != Some(owner)
            {
                return None;
            }
            let mut group = witness.finish(routes, ipv6, proxy, ap);
            group.link_rate_kbps = link_rate_kbps;
            // A reachability-only change invalidates that part, not the
            // otherwise stable witnessed local association.
            group.reachability = witness.stable_reachability(&closing, &group.network.detail, &group.ipv6);
            let mut read_only_peer = None;
            if let Some(ap_path) = witness.ap.as_deref() {
                group.network.detail.directional_link_rates =
                    self.read_wifi_station_rates(owner, before, ap_path, IDENTITY, &mut read_only_peer).ok()?;
            }
            if self.read_kernel_link_port(&before.device).as_ref() != Some(port) {
                return None;
            }
            // Same command slot as the former identity-only final read. A
            // lease can change inside the very same NM IP config object.
            let latest = self.exec.command("/usr/bin/nmcli", ROUTES)?;
            let (closing_link, closing_routes, closing_ipv6) =
                net_diag::scoped_wifi_lease(&latest)?;
            if &closing_link != before { return None; }
            // ROUTES carries activation and address payload, not the active AP.
            // Same-name roaming can preserve both. Close the AP/config/default
            // witness after the last payload read (also for an anonymous AP),
            // rather than accepting a route read taken after our last AP proof.
            // The optional station rate read is still inside this bracket.
            let final_witness = self.wifi_route_witness(owner, before)?;
            if !witness.same_routes(&final_witness)
                || self.nm_service_owner().as_deref() != Some(owner) {
                return None;
            }
            if group.reachability != witness.stable_reachability(
                &final_witness, &group.network.detail, &group.ipv6,
            ) {
                group.reachability = net_diag::WifiReachability::Unknown;
            }
            disconnect = witness.ap.as_ref().map(|ap| WifiDisconnectTarget {
                owner: owner.to_owned(), link: before.clone(), ap: ap.clone(), read_only_peer,
            });
            // A changing address withdraws the display group, but cannot
            // authorize or retire the independently exact disconnect target.
            witness.same_lease_payload(&group, closing_routes, closing_ipv6)
                .then_some((group, observed_at))
        })();
        (detail, readback, disconnect)
    }

    fn read_wifi_picker_snapshot(&mut self, rescan: bool) -> WifiSnapshot {
        let saved_args = build_nmcli_saved_wifi_args();
        let saved_refs: Vec<&str> = saved_args.iter().map(String::as_str).collect();
        let saved = self
            .exec
            .command("/usr/bin/nmcli", &saved_refs)
            .as_deref()
            .map(parse_nmcli_saved_wifi)
            .unwrap_or_default();

        let mut scan_device = self.unique_wifi_device();
        let mut scan_args = build_nmcli_wifi_scan_args(rescan);
        if let Some(device) = &scan_device {
            scan_args.extend(["ifname".into(), device.name.clone()]);
        }
        let scan_refs: Vec<&str> = scan_args.iter().map(String::as_str).collect();
        let scan_raw = self.exec.command("/usr/bin/nmcli", &scan_refs);
        if scan_raw.is_none() || scan_device.as_ref().is_some_and(|device|
            self.wifi_device_object(&device.name).as_ref() != Some(&device.object))
        {
            scan_device = None;
        }
        // The general diagnostic parser collapses by SSID. Parse one physical
        // row at a time here so the production picker keeps distinct APs.
        let mut networks: Vec<_> = scan_raw.as_deref().unwrap_or("").lines()
            .flat_map(|line| parse_nmcli_wifi_scan(line, &saved)).collect();
        networks.retain(|ap| selectable_bssid(&ap.bssid));
        for ap in &mut networks {
            let mut profiles = saved.iter().filter(|profile| profile.name == ap.ssid);
            let first = profiles.next();
            ap.saved_uuid = first.filter(|_| profiles.next().is_none()).map(|profile| profile.uuid.clone());
        }
        networks.sort_by(|a, b| b.in_use.cmp(&a.in_use).then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| a.ssid.cmp(&b.ssid)).then_with(|| a.bssid.cmp(&b.bssid)));

        WifiSnapshot { networks, saved, scan_device, ..WifiSnapshot::default() }
    }

    fn read_wifi_snapshot(&mut self, rescan: bool) -> WifiSnapshot {
        let mut snap = self.read_wifi_picker_snapshot(rescan);
        (snap.detail, snap.scoped_details) = self.read_scoped_wifi_details();
        snap
    }

    fn write_wifi_connect(
        &mut self,
        ssid: &str,
        psk: Option<&str>,
        security: WifiSecurity,
        hidden: bool,
    ) -> Result<(), &'static str> {
        let clean_ssid = validate_wifi_ssid(ssid)?;
        if psk.is_none() && !security.requires_password() && !hidden {
            let args = build_nmcli_connect_open_args(clean_ssid)?;
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            return self
                .exec
                .command("/usr/bin/nmcli", &refs)
                .map(|_| ())
                .ok_or("Failed to connect to Wi-Fi network");
        }

        let passwd_file = match psk {
            Some(secret) => Some(EphemeralPasswdFile::create(secret)?),
            None if security.requires_password() => return Err("Password is required for this network"),
            None => None,
        };

        let add_args = build_nmcli_add_profile_args(clean_ssid, security, hidden)?;
        let add_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
        let added = self
            .exec
            .command("/usr/bin/nmcli", &add_refs)
            .ok_or("Failed to create Wi-Fi profile")?;
        let uuid = extract_nmcli_added_uuid(&added)
            .ok_or("NetworkManager did not return a valid profile UUID")?;

        let pf_path = match &passwd_file {
            Some(pf) => Some(pf.path_str().ok_or("Invalid passwd-file path")?),
            None => None,
        };
        let up_args = build_nmcli_up_uuid_args(&uuid, pf_path)?;
        let up_refs: Vec<&str> = up_args.iter().map(String::as_str).collect();
        let connected = self.exec.command("/usr/bin/nmcli", &up_refs).is_some();
        drop(passwd_file);

        if !connected {
            if let Ok(del_args) = build_nmcli_delete_uuid_args(&uuid) {
                let del_refs: Vec<&str> = del_args.iter().map(String::as_str).collect();
                let _ = self.exec.command("/usr/bin/nmcli", &del_refs);
            }
            return Err("Failed to connect to Wi-Fi network");
        }
        Ok(())
    }

    fn activate_wifi_ap(
        &mut self, ap: &WifiAp, uuid: &str, passwd_file: Option<&str>, fresh: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        let mut args = build_nmcli_up_uuid_args(uuid, passwd_file)?;
        args.extend(["ifname".into(), ap.device.name.clone(), "ap".into(), ap.bssid.clone()]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if !fresh() || self.wifi_device_object(&ap.device.name).as_ref() != Some(&ap.device.object)
            || !fresh()
        {
            return Err("Wi-Fi device changed. Scan and select the access point again.");
        }
        self.exec.command("/usr/bin/nmcli", &refs).map(|_| ())
            .ok_or("Failed to connect to Wi-Fi network")
    }

    fn write_wifi_connect_ap(
        &mut self, ap: &WifiAp, psk: Option<&str>, fresh: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        if !selectable_bssid(&ap.bssid) || !net_diag::is_valid_net_device(&ap.device.name) {
            return Err("Invalid Wi-Fi access point");
        }
        let ssid = validate_wifi_ssid(&ap.ssid)?;
        if !fresh() || self.wifi_device_object(&ap.device.name).as_ref() != Some(&ap.device.object)
            || !fresh()
        {
            return Err("Wi-Fi device changed. Scan and select the access point again.");
        }
        if let Some(uuid) = ap.saved_uuid.as_deref().filter(|_| psk.is_none()) {
            if !net_diag::is_valid_nmcli_uuid(uuid) { return Err("Invalid NetworkManager connection UUID"); }
            // Profile labels are not broadcast SSIDs. Read only the profile's
            // configured network identity, without requesting any secrets.
            let read = self.exec.command("/usr/bin/nmcli", &[
                "--wait", "2", "--colors", "no", "--escape", "no", "-g", "802-11-wireless.ssid",
                "connection", "show", "uuid", uuid,
            ]);
            if !read.as_deref().is_some_and(|raw| raw.trim_end_matches(['\r','\n']) == ssid) {
                return Err("Saved Wi-Fi profile no longer matches the selected network");
            }
            return self.activate_wifi_ap(ap, uuid, None, fresh);
        }
        if ap.security == WifiSecurity::Open && psk.is_none() {
            return self.exec.command("/usr/bin/nmcli", &[
                "--wait", "15", "--colors", "no", "device", "wifi", "connect",
                &ap.bssid, "ifname", &ap.device.name,
            ]).map(|_| ()).ok_or("Failed to connect to Wi-Fi network");
        }
        let secret = psk.ok_or("Password is required for this network")?;
        let mut args = build_nmcli_add_profile_args(ssid, ap.security, false)?;
        let passwd_file = EphemeralPasswdFile::create(secret)?;
        let path = passwd_file.path_str().ok_or("Invalid passwd-file path")?;
        // This profile may not auto-associate before the explicitly targeted
        // activation. Do not permanently pin later roaming to this AP.
        args.extend(["connection.autoconnect".into(), "no".into()]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        if !fresh() { return Err("Wi-Fi connection request expired"); }
        let added = self.exec.command("/usr/bin/nmcli", &refs)
            .ok_or("Failed to create Wi-Fi profile")?;
        let uuid = extract_nmcli_added_uuid(&added)
            .ok_or("NetworkManager did not return a valid profile UUID")?;
        let result = self.activate_wifi_ap(ap, &uuid, Some(path), fresh);
        drop(passwd_file);
        if result.is_err() && let Ok(args) = build_nmcli_delete_uuid_args(&uuid) {
            // Only roll back the profile created by this attempt, not a saved one.
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let _ = self.exec.command("/usr/bin/nmcli", &refs);
        }
        result
    }

    fn write_wifi_reconnect_saved(&mut self, uuid: &str) -> Result<(), &'static str> {
        let args = build_nmcli_up_uuid_args(uuid, None)?;
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.exec
            .command("/usr/bin/nmcli", &refs)
            .map(|_| ())
            .ok_or("Failed to connect to saved Wi-Fi network")
    }

    fn write_wifi_forget_saved(&mut self, uuid: &str) -> Result<(), &'static str> {
        let args = build_nmcli_delete_uuid_args(uuid)?;
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.exec
            .command("/usr/bin/nmcli", &refs)
            .map(|_| ())
            .ok_or("Failed to forget saved Wi-Fi network")
    }

    fn write_wifi_disconnect_exact(
        &mut self, target: &WifiDisconnectTarget, fresh: &dyn Fn() -> bool,
    ) -> Result<(), RadioError> {
        use RadioError::{SshSessionActive, Unconfirmed};
        const NM: &str = "org.freedesktop.NetworkManager";
        const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/";
        const AP: &str = "/org/freedesktop/NetworkManager/AccessPoint/";
        if !fresh() || self.nm_service_owner().as_deref() != Some(target.owner.as_str()) {
            return Err(Unconfirmed);
        }
        let identity = self.exec.command("/usr/bin/nmcli", &[
            "--wait", "2", "--colors", "no", "-t", "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH",
            "device", "show",
        ]).as_deref().and_then(net_diag::active_wifi_identity);
        if identity.as_ref() != Some(&target.link) { return Err(Unconfirmed); }

        let current_ap = self.nm_wifi_properties(&target.owner, &target.link.device_path,
            "org.freedesktop.NetworkManager.Device.Wireless", &["ActiveAccessPoint"]);
        let current_activation = self.nm_wifi_properties(&target.owner, &target.link.device_path,
            "org.freedesktop.NetworkManager.Device", &["ActiveConnection"]);
        if current_ap.as_deref().and_then(|raw| net_diag::decode_nm_object(raw, AP)).flatten()
                != Some(target.ap.as_str())
            || current_activation.as_deref().and_then(|raw| net_diag::decode_nm_object(raw, ACTIVE)).flatten()
                != Some(target.link.activation_path.as_str())
            || self.nm_service_owner().as_deref() != Some(target.owner.as_str())
        {
            return Err(Unconfirmed);
        }
        if self.check_ssh_session_active() { return Err(SshSessionActive); }
        if !fresh() { return Err(Unconfirmed); }

        // Never fall back to a name or Device.Disconnect: a delayed request
        // for retired A must not disconnect the replacement B on that device.
        // The unique bus owner also fences recycled paths after NM restarts.
        self.exec.command("/usr/bin/busctl", &[
            "--system", "--no-pager", "call", &target.owner,
            "/org/freedesktop/NetworkManager", NM, "DeactivateConnection", "o",
            &target.link.activation_path,
        ]).map(|_| ()).ok_or(Unconfirmed)
    }

    fn default_mic_target(&mut self) -> Option<Target> {
        let raw = self.exec.command("wpctl", &["inspect", DEFAULT_SOURCE])?;
        Some(wire_mic_node(&raw)?.target)
    }

    fn write_mic_change(
        &mut self, expected: &Target, gain: Option<u8>, mute: Option<bool>, fresh: &dyn Fn() -> bool,
    ) -> bool {
        let Target::Wire { id, .. } = expected else { return false };
        let concrete = id.to_string();
        if !fresh() || self.default_mic_target().as_ref() != Some(expected) { return false; }
        let Some((_, was_muted)) = self.exec.command("wpctl", &["get-volume", &concrete])
            .as_deref().and_then(wire_levels) else { return false };
        if self.default_mic_target().as_ref() != Some(expected) || !fresh() { return false; }
        let wanted_gain = gain.map(|v| v.min(super::super::audio_mixer::MAX_VOLUME_PCT));
        let wrote = match (wanted_gain, mute) {
            (Some(volume), None) =>
                self.exec.command("wpctl", &["set-volume", &concrete, &format!("{volume}%")]).is_some(),
            (None, Some(value)) =>
                self.exec.command("wpctl", &["set-mute", &concrete, if value { "1" } else { "0" }]).is_some(),
            _ => false,
        };
        // A gain change never writes mute, including gain=0. Confirm both the
        // requested level and the original mute state on the same source.
        wrote && fresh() && self.exec.command("wpctl", &["get-volume", &concrete])
            .as_deref().and_then(wire_levels)
            .is_some_and(|(actual, muted)| muted == mute.unwrap_or(was_muted)
                && wanted_gain.is_none_or(|v| actual.abs_diff(u16::from(v)) <= 1))
            && self.default_mic_target().as_ref() == Some(expected) && fresh()
    }

    fn write_default_source(&mut self, source_id: &str) -> bool {
        let Ok(cmd) = set_default_source(source_id) else { return false };
        if source_id.bytes().all(|b| b.is_ascii_digit()) {
            let Some(raw) = self.exec.command("wpctl", &["status"]) else { return false };
            let snap = parse_wpctl_status(&raw);
            let Some(node) = snap.sources.iter().find(|n| n.id == source_id) else { return false };
            return snap.matches_route(true, source_id, &node.friendly_name, false)
                && self.exec.command("wpctl", &["set-default", source_id]).is_some()
                && self.exec.command("wpctl", &["status"]).is_some_and(|raw|
                    parse_wpctl_status(&raw).matches_route(true, source_id, &node.friendly_name, true));
        }
        let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
        self.exec.command(&cmd.program, &args).is_some() && self.exec.command("pactl", &["get-default-source"])
            .is_some_and(|name| name.trim() == source_id)
    }

    fn write_radio(&mut self, request: RadioRequest) -> bool {
        match request {
            RadioRequest::Wifi(enable) => {
                let nm_arg = if enable { "on" } else { "off" };
                if self
                    .exec
                    .command("/usr/bin/nmcli", &["--wait", "2", "--colors", "no", "radio", "wifi", nm_arg])
                    .is_some()
                {
                    return true;
                }
                let rf_arg = if enable { "unblock" } else { "block" };
                self.exec.command("rfkill", &[rf_arg, "wifi"]).is_some()
            }
            RadioRequest::Bluetooth(true) => {
                // SSH-safe hci*/Bluetooth-only: unblock bluetooth rfkill before
                // asking BlueZ to power on the adapter (never touch all/wifi/phy0).
                let rf = self.exec.command("rfkill", &["unblock", "bluetooth"]).is_some();
                let bt = self.exec.command("bluetoothctl", &["power", "on"]).is_some();
                rf || bt
            }
            RadioRequest::Bluetooth(false) => {
                if self.exec.command("bluetoothctl", &["power", "off"]).is_some() {
                    return true;
                }
                self.exec.command("rfkill", &["block", "bluetooth"]).is_some()
            }
            RadioRequest::Airplane(true) => {
                let nm = self
                    .exec
                    .command("/usr/bin/nmcli", &["--wait", "2", "--colors", "no", "radio", "all", "off"])
                    .is_some();
                let bt = self.exec.command("bluetoothctl", &["power", "off"]).is_some();
                let rf = self.exec.command("rfkill", &["block", "all"]).is_some();
                nm || bt || rf
            }
            RadioRequest::Airplane(false) => {
                // Unblock rfkill first so NetworkManager and BlueZ can power radios back on.
                let rf = self.exec.command("rfkill", &["unblock", "all"]).is_some();
                let nm = self
                    .exec
                    .command("/usr/bin/nmcli", &["--wait", "2", "--colors", "no", "radio", "all", "on"])
                    .is_some();
                let bt = self.exec.command("bluetoothctl", &["power", "on"]).is_some();
                rf || nm || bt
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Rfkill {
    wifi: Option<RadioState>,
    bluetooth: Option<RadioState>,
    other_unblocked: bool,
    any: bool,
}

fn merge_rfkill_entry(slot: &mut Option<RadioState>, soft_blocked: bool, hard_blocked: bool) {
    let next = if hard_blocked {
        RadioState::Unavailable
    } else if soft_blocked {
        RadioState::Off
    } else {
        RadioState::On
    };
    *slot = Some(match (*slot, next) {
        (Some(RadioState::On), _) | (_, RadioState::On) => RadioState::On,
        (Some(RadioState::Off), _) | (_, RadioState::Off) => RadioState::Off,
        _ => RadioState::Unavailable,
    });
}

fn parse_rfkill(text: &str) -> Option<Rfkill> {
    let mut out = Rfkill::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let kind = parts.next()?.to_ascii_lowercase();
        let soft = match parts.next()? {
            "blocked" => true,
            "unblocked" => false,
            _ => return None,
        };
        let hard = match parts.next()? {
            "blocked" => true,
            "unblocked" => false,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        out.any = true;
        match kind.as_str() {
            "wlan" | "wifi" => merge_rfkill_entry(&mut out.wifi, soft, hard),
            "bluetooth" => merge_rfkill_entry(&mut out.bluetooth, soft, hard),
            _ => {
                if !soft && !hard {
                    out.other_unblocked = true;
                }
            }
        }
    }
    Some(out)
}

fn parse_nmcli_radio(text: &str) -> Option<bool> {
    match text.trim() {
        "enabled" => Some(true),
        "disabled" => Some(false),
        _ => None,
    }
}

pub(super) fn parse_bluetoothctl_show(text: &str) -> RadioState {
    let cleaned = telemetry::strip_ansi(text);
    if cleaned.lines().any(|l| l.trim().eq_ignore_ascii_case("no default controller available")) {
        return RadioState::Unavailable;
    }
    let mut powered = None;
    for line in cleaned.lines() {
        let Some(val) = line.trim().strip_prefix("Powered:") else { continue };
        let next = match val.trim() {
            "yes" => RadioState::On,
            "no" => RadioState::Off,
            _ => return RadioState::Unknown,
        };
        if powered.is_some_and(|prev| prev != next) {
            return RadioState::Unknown;
        }
        powered = Some(next);
    }
    powered.unwrap_or(RadioState::Unknown)
}

pub(super) fn proc_net_has_established_ssh(text: &str) -> bool {
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(_) = cols.next() else { continue };
        let Some(local) = cols.next() else { continue };
        let Some(_) = cols.next() else { continue };
        let Some(state) = cols.next() else { continue };
        if state != "01" {
            continue;
        }
        if let Some((_, port_hex)) = local.rsplit_once(':')
            && u16::from_str_radix(port_hex, 16) == Ok(22)
        {
            return true;
        }
    }
    false
}

fn read_number(path: &Path) -> Option<u32> {
    read_sysfs_bounded(path, 64)?.trim().parse().ok()
}

fn read_panel(path: &Path) -> Option<Light> {
    let max = read_number(&path.join("max_brightness"))?;
    let actual_path = path.join("actual_brightness");
    let actual = read_number(&actual_path);
    // Distinguish an unsupported attribute from a transient inaccessible or
    // malformed observed value. Permission/metadata errors stay unknown.
    let actual_absent = actual.is_none() && matches!(actual_path.try_exists(), Ok(false));
    let requested = actual_absent.then(|| read_number(&path.join("brightness"))).flatten();
    let raw = measured_level::panel(max, actual, actual_absent, requested)?;
    let writable = std::fs::OpenOptions::new().write(true).open(path.join("brightness")).is_ok()
        || (sane_name(path.file_name()?.to_str()?) && brightnessctl_available());
    Some(Light { id: Backlight { path: path.to_owned(), max }, raw, writable })
}

pub(super) fn choose_panel(mut paths: Vec<PathBuf>, read: impl Fn(&Path) -> Option<Light>) -> Option<Light> {
    paths.sort();
    paths.into_iter().filter_map(|p| read(&p)).max_by_key(|p| p.writable)
}

// The explicitly identified internal panel owns its own readback even if it
// is temporarily read-only or unavailable. A cached generic fallback is not
// proof that it is the same output; once the internal panel has been observed,
// losing it must not silently retarget the slider to a different panel.
pub(super) fn prefer_internal_panel(
    present: impl Fn() -> Option<bool>, seen: &OnceLock<()>,
    read_internal: impl FnOnce() -> Option<Light>,
    read_fallback: impl FnOnce() -> Option<Light>,
) -> Option<Light> {
    match present() {
        Some(true) => {
            let _ = seen.set(());
            read_internal()
        }
        Some(false) if seen.get().is_none() => {
            let candidate = read_fallback();
            // Recheck the same known path after the fallback probe. An
            // internal panel appearing during enumeration wins immediately,
            // and concurrent known observations retire the generic result.
            match present() {
                Some(true) => {
                    let _ = seen.set(());
                    read_internal()
                }
                Some(false) if seen.get().is_none() => candidate,
                _ => None,
            }
        }
        _ => None,
    }
}

fn cached_light() -> Option<Light> {
    static INTERNAL_SEEN: OnceLock<()> = OnceLock::new();
    static BACKLIGHT_PATH: OnceLock<PathBuf> = OnceLock::new();
    let odin_path = Path::new(ODIN3_BACKLIGHT_PATH);
    prefer_internal_panel(
        || odin_path.try_exists().ok(), &INTERNAL_SEEN,
        || read_panel(odin_path),
        || {
            if let Some(cached) = BACKLIGHT_PATH.get()
                && let Some(light) = read_panel(cached)
            {
                return Some(light);
            }
            let paths = std::fs::read_dir("/sys/class/backlight").ok()?.flatten()
                .map(|e| e.path()).filter(|path| path.as_path() != odin_path).collect();
            let light = choose_panel(paths, read_panel)?;
            let _ = BACKLIGHT_PATH.set(light.id.path.clone());
            Some(light)
        },
    )
}

// Automatic brightness never uses the generic backlight chooser or
// brightnessctl name fallback. Pin the pre-existing exact DSI objects
// with the caller's own direct permission; there is no new path/service.
pub(super) struct PinnedAdaptivePanel {
    brightness: std::fs::File,
    actual: std::fs::File,
    max: std::fs::File,
    identity: super::adaptive::PanelIdentity,
}
fn adaptive_fd_identity(meta: std::fs::Metadata)->(u64,u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(),meta.ino())
}
fn adaptive_number(file:&std::fs::File)->Option<u32> {
    use std::os::unix::fs::FileExt;
    let mut bytes=[0u8;64];
    let n=file.read_at(&mut bytes,0).ok()?;
    if n==0 || n==bytes.len(){return None;}
    std::str::from_utf8(&bytes[..n]).ok()?.trim().parse().ok()
}
impl PinnedAdaptivePanel {
    fn current(&self)->bool {
        let path=Path::new(ODIN3_BACKLIGHT_PATH);
        let fd=[&self.brightness,&self.actual,&self.max];
        let names=["brightness","actual_brightness","max_brightness"];
        std::fs::metadata(path).ok().map(adaptive_fd_identity)==Some(self.identity.0[0])
            && fd.iter().zip(names).enumerate().all(|(i,(file,name))|
                file.metadata().ok().map(adaptive_fd_identity)==Some(self.identity.0[i+1])
                    && std::fs::metadata(path.join(name)).ok().map(adaptive_fd_identity)==Some(self.identity.0[i+1]))
    }
    fn raw(&self,max:u32)->Option<u32> {
        if !self.current() || adaptive_number(&self.max)!=Some(max){return None;}
        let raw=adaptive_number(&self.actual)?;
        (raw>0 && raw<=max && self.current()).then_some(raw)
    }
    fn write_checked(&self, expected:u32,max:u32,target:u32,valid:&dyn Fn()->bool)->bool {
        use std::os::unix::fs::FileExt;
        if !(1..=max).contains(&target) || target==expected
            || self.raw(max)!=Some(expected) || !valid()
            || self.raw(max)!=Some(expected) || !valid() {return false;}
        // Direct pinned FD, not a name/path reopen. A rejected or partial
        // write is unconfirmed; there is no second write and no rollback.
        let bytes=target.to_string();
        if self.brightness.write_at(bytes.as_bytes(),0).ok()!=Some(bytes.len()){return false;}
        self.raw(max)==Some(target) && valid()
    }
}
fn probe_adaptive_panel()->Option<super::adaptive::Panel> {
    use std::os::unix::fs::OpenOptionsExt;
    let path=Path::new(ODIN3_BACKLIGHT_PATH);
    let directory=adaptive_fd_identity(std::fs::metadata(path).ok()?);
    let brightness=std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NOFOLLOW).open(path.join("brightness")).ok()?;
    let actual=std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path.join("actual_brightness")).ok()?;
    let max=std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path.join("max_brightness")).ok()?;
    let identity=super::adaptive::PanelIdentity([directory,
        adaptive_fd_identity(brightness.metadata().ok()?),adaptive_fd_identity(actual.metadata().ok()?),
        adaptive_fd_identity(max.metadata().ok()?)]);
    let pinned=PinnedAdaptivePanel{brightness,actual,max,identity};
    let max=adaptive_number(&pinned.max).filter(|n|*n>0)?;
    let raw=pinned.raw(max)?;
    Some(super::adaptive::Panel{key:Backlight{path:path.to_owned(),max},raw,identity,
        native:Some(std::sync::Arc::new(pinned))})
}

/// Read only IIO illuminance (processed lux or explicitly calibrated raw
/// illuminance) per Linux Documentation/ABI/testing/sysfs-bus-iio. No units
/// are inferred from intensity counts, device names, or panel backlight.
struct NativeIio;

struct IioDevice {
    // Pin the complete chosen channel and calibration files until observe()
    // has rechecked the live bus inventory and calibration values.
    _dir: std::fs::File,
    input: std::fs::File,
    _scale: Option<std::fs::File>,
    _offset: Option<std::fs::File>,
}

fn iio_attribute_present(anchor: &Path, name: &str) -> Result<bool, super::AmbientIssue> {
    use std::io::ErrorKind;
    match std::fs::symlink_metadata(anchor.join(name)) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(super::AmbientIssue::ReadFailed),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(super::super::display_ergonomics::ambient_io_issue(e)),
    }
}

fn open_iio_attribute(anchor: &Path, name: &str, dir_dev: u64)
    -> Result<(std::fs::File, (u64, u64)), super::AmbientIssue>
{
    use super::AmbientIssue;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let path = anchor.join(name);
    let before = std::fs::symlink_metadata(&path)
        .map_err(super::super::display_ergonomics::ambient_io_issue)?;
    if !before.is_file() { return Err(AmbientIssue::ReadFailed); }
    let file = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
        .map_err(super::super::display_ergonomics::ambient_io_issue)?;
    let current = file.metadata().map_err(super::super::display_ergonomics::ambient_io_issue)?;
    let key = (before.dev(), before.ino());
    if !current.is_file() || current.dev() != dir_dev || (current.dev(), current.ino()) != key {
        return Err(AmbientIssue::ReadFailed);
    }
    Ok((file, key))
}

fn read_iio_text(input: &std::fs::File) -> Result<String, super::AmbientIssue> {
    use super::AmbientIssue;
    use super::ambient_light::INPUT_LIMIT;
    use std::io::Read;
    let mut bytes = Vec::with_capacity(INPUT_LIMIT + 1);
    input.take((INPUT_LIMIT + 1) as u64).read_to_end(&mut bytes)
        .map_err(super::super::display_ergonomics::ambient_io_issue)?;
    if bytes.len() > INPUT_LIMIT { return Err(AmbientIssue::ReadFailed); }
    String::from_utf8(bytes).map_err(|_| AmbientIssue::ReadFailed)
}

impl super::ambient_light::Iio for NativeIio {
    type OpenDevice = IioDevice;

    fn candidates(
        &mut self,
        valid: &dyn Fn() -> bool,
    ) -> Result<Vec<(super::ambient_light::Source, IioDevice)>, super::AmbientIssue> {
        use super::AmbientIssue;
        use super::ambient_light::{Calibration, Channel, Source, is_iio_device, select_channel};
        use std::fs::{self, OpenOptions};
        use std::io::ErrorKind;
        use std::os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}};

        const IIO_BUS: &str = "/sys/bus/iio/devices";
        const MAX_ENTRIES: usize = 96;
        let entries = match fs::read_dir(IIO_BUS) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(super::super::display_ergonomics::ambient_io_issue(error)),
        };
        let mut found = Vec::new();
        for (index, entry) in entries.enumerate() {
            if !valid() {
                return Err(AmbientIssue::Stale);
            }
            if index >= MAX_ENTRIES {
                return Err(AmbientIssue::ReadFailed);
            }
            let entry = entry.map_err(super::super::display_ergonomics::ambient_io_issue)?;
            let name = entry.file_name();
            if !name.to_str().is_some_and(is_iio_device) {
                continue;
            }
            // Kernel bus entries are symlinks to device directories. Pin the
            // selected directory, then access only its fixed attribute.
            let target = entry.path().canonicalize().map_err(super::super::display_ergonomics::ambient_io_issue)?;
            if !target.starts_with("/sys/devices") || target.file_name() != Some(name.as_os_str()) {
                return Err(AmbientIssue::ReadFailed);
            }
            let dir = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(target)
                .map_err(super::super::display_ergonomics::ambient_io_issue)?;
            let dir_meta = dir.metadata().map_err(super::super::display_ergonomics::ambient_io_issue)?;
            let anchor = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            let Some(channel) = select_channel(|name| {
                if !valid() { return Err(AmbientIssue::Stale); }
                iio_attribute_present(&anchor, name)
            })? else { continue; };
            if !valid() { return Err(AmbientIssue::Stale); }
            let (name, scale, offset) = match channel {
                Channel::Processed(name) => (name, None, None),
                Channel::Calibrated { raw, scale, offset } => (raw, Some(scale), offset),
            };
            let (input, key) = open_iio_attribute(&anchor, name, dir_meta.dev())?;
            let mut scale_file = None;
            let mut offset_file = None;
            let calibration = if let Some(scale) = scale {
                if !valid() { return Err(AmbientIssue::Stale); }
                let (file, inode) = open_iio_attribute(&anchor, scale, dir_meta.dev())?;
                let scale_text = read_iio_text(&file)?;
                scale_file = Some(file);
                if !valid() { return Err(AmbientIssue::Stale); }
                let offset_value = if let Some(offset) = offset {
                    let (file, inode) = open_iio_attribute(&anchor, offset, dir_meta.dev())?;
                    let text = read_iio_text(&file)?;
                    offset_file = Some(file);
                    Some((inode, text))
                } else { None };
                Some(Calibration::new((inode, &scale_text),
                    offset_value.as_ref().map(|(inode, text)| (*inode, text.as_str())))?)
            } else { None };
            if !valid() { return Err(AmbientIssue::Stale); }
            found.push((Source {
                directory: (dir_meta.dev(), dir_meta.ino()),
                attribute: key,
                calibration,
            }, IioDevice { _dir: dir, input, _scale: scale_file, _offset: offset_file }));
            if found.len() > 1 {
                break; // Ambiguity is definitive; do not read either value.
            }
        }
        Ok(found)
    }

    fn input(&mut self, device: &mut IioDevice) -> Result<String, super::AmbientIssue> {
        read_iio_text(&device.input)
    }
}

// Resolve the launcher's default frontend at both ends of the pinned read.
// Identical names on two daemon/socket generations are not interchangeable.
fn mono_frontend_matches(first: &str, last: &str, peer: &(String, u64, u64),
    after: Option<&(String, u64, u64)>, proof: &super::SettingsOutputWitness, epoch: u64) -> bool
{
    let parse = super::super::audio_mixer::settings_audio_server_info;
    let Some(a) = parse(first) else { return false };
    after == Some(peer) && (peer.1, peer.2) == (proof.target.server.socket_device, proof.target.server.socket_inode)
        && epoch == proof.host_epoch && a.0 == proof.target.server.cookie
        && a.1 == Some(proof.target.name.as_str()) && parse(last) == Some(a)
}

#[test]
fn w53_m43f_mono_frontend_requires_stable_server_default_socket_and_epoch_at_both_ends() {
    let peer = ("unix:/fixture".to_owned(), 22, 33);
    for (sink, port) in [("fixture-speaker", "speaker"), ("fixture-headphones", "jack")] {
        let (_, proof) = super::m43f_mono_fixture(Instant::now(), 10, sink, port);
        let info = format!("Server Name: PulseAudio (on PipeWire)\nCookie: 00:0b\nDefault Sink: {sink}\n");
        let ok = |a: &str, b: &str, p, e| mono_frontend_matches(a, b, &peer, p, &proof, e);
        assert!(ok(&info, &info, Some(&peer), proof.host_epoch));
        for broken in [info.replace("00:0b", "00:0c"), info.replace(sink, "other"),
            info.replace("PipeWire", "other"), format!("{info}Default Sink: {sink}\n")] {
            assert!(!ok(&broken, &info, Some(&peer), proof.host_epoch));
            assert!(!ok(&info, &broken, Some(&peer), proof.host_epoch));
        }
        let moved = (peer.0.clone(), peer.1, peer.2 + 1);
        assert!(!ok(&info, &info, Some(&moved), proof.host_epoch));
        assert!(!ok(&info, &info, None, proof.host_epoch));
        assert!(!ok(&info, &info, Some(&peer), proof.host_epoch.wrapping_add(1)));
    }
}

impl<E: Executor> Backend for Host<E> {
    fn ambient_lux(&mut self, valid: &dyn Fn() -> bool) -> Result<super::ambient_light::Sample, super::AmbientIssue> {
        let observation = super::ambient_light::observe(&mut NativeIio, valid);
        super::ambient_light::with_missing_input_context(observation, valid, || {
            // Only query systemd's unit metadata. Never contact or activate the
            // sensor service itself, claim a sensor, or treat a unit as lux.
            self.exec.command("/usr/bin/systemctl", &[
                "--system", "--no-pager", "show", "--property=LoadState",
                "--property=ActiveState", "--", "iio-sensor-proxy.service",
            ])
        })
    }

    fn begin(&mut self, deadline: std::time::Instant) {
        self.exec.begin(deadline);
    }
    fn audio(&mut self) -> Option<Audio> {
        let epoch = OUTPUT_EPOCH.load(Ordering::Acquire);
        let obs = self.physical_audio_observation();
        if self.exec.track_output_policy() {
            OUTPUT_SAMPLE.with(|sample| *sample.borrow_mut() = obs.as_ref()
                .filter(|_| epoch == OUTPUT_EPOCH.load(Ordering::Acquire))
                .and_then(|o| Some(RouteSample {
                    active: super::output_to_mixer_device(&o.audio.current, o.audio.volume, o.audio.muted)?,
                    target: o.audio.current.target.clone(),
                    target_witness: o.current_witness.clone(),
                    inventory: o.audio.outputs.clone(),
                    witnesses: o.witnesses.clone(),
                    epoch,
                })));
        }
        obs.map(|o| o.audio)
    }
    fn qam_pulse_read(&mut self) -> (Option<Audio>, Option<super::QamPulseRoute>) {
        // Join the scoped, pinned graph to the same default daemon used by
        // ordinary output readback before publishing it to the existing UI.
        if let Some((obs, proof)) = self.pinned_qam_pulse_detailed()
            && self.exec.command("pactl", &["info"]).as_deref()
                .and_then(super::super::audio_mixer::settings_audio_server_info)
                .is_some_and(|(cookie, default, _)| cookie == proof.server.cookie
                    && proof.endpoint(&proof.current).is_some_and(|sink| default == Some(sink.identity.name.as_str())))
            && self.qam_pulse_epoch() == proof.epoch
        {
            if self.exec.track_output_policy() {
                OUTPUT_SAMPLE.with(|sample| *sample.borrow_mut() = super::output_to_mixer_device(&obs.audio.current, obs.audio.volume, obs.audio.muted)
                    .map(|active| RouteSample {
                    active,
                    target: obs.audio.current.target.clone(),
                    target_witness: obs.current_witness,
                    inventory: obs.audio.outputs.clone(),
                    witnesses: obs.witnesses,
                    epoch: proof.epoch,
                }));
            }
            return (Some(obs.audio), Some(proof));
        }
        (self.audio(), None)
    }

    fn commit_qam_pulse_switch(
        &mut self, switch: &super::QamPulseSwitch, allowed: &dyn Fn() -> bool,
    ) -> (Option<Audio>, bool) {
        self.qam_port_switch(switch, allowed)
    }

    fn mono_output_read(&mut self) -> Option<(Target, super::SettingsOutputWitness)> {
        // Never call audio()/settings_audio_read(): those publish OUTPUT_SAMPLE
        // for the ordinary hotplug policy. Only return exact passive evidence
        // for this Mono visit, with no fallback to an alias or another daemon.
        let started = Instant::now();
        let peer = self.exec.qam_pulse_peer()?;
        let first = self.exec.command("pactl", &["info"])?;
        let (obs, mut proof) = self.pinned_settings_output()?;
        let last = self.exec.command("pactl", &["info"])?;
        if !mono_frontend_matches(&first, &last, &peer, self.exec.qam_pulse_peer().as_ref(),
            &proof, settings_output_epoch()) { return None; }
        proof.observed_at = started; // parsing/scheduling cannot renew an old sample
        Some((obs.audio.current.target, proof))
    }

    fn settings_audio_read(&mut self) -> (Option<Audio>,Option<super::SettingsOutputWitness>) {
        if self.exec.track_output_policy() && let Some((obs,proof))=self.pinned_settings_output()
            && settings_output_epoch()==proof.host_epoch
        {
            OUTPUT_SAMPLE.with(|sample|*sample.borrow_mut()=super::output_to_mixer_device(&obs.audio.current,obs.audio.volume,obs.audio.muted)
                .map(|active| RouteSample {
                active,
                target:obs.audio.current.target.clone(),
                target_witness:obs.current_witness,
                inventory:obs.audio.outputs.clone(),
                witnesses:obs.witnesses,
                epoch:proof.host_epoch}));
            return (Some(obs.audio),Some(proof));
        }
        // Preserve the existing ordinary read/fallback for other controls.
        // An unsupported or unproved namespace carries no Settings authority.
        (self.audio(),None)
    }

    fn set_volume(&mut self, target: &Target, value: u8) -> bool {
        if !self.exec.track_output_policy() { return self.write(target, "set-sink-volume", &format!("{value}%")); }
        let mut writes = OUTPUT_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
        writes.last_mute = None;
        let limit = AudioUiPrefs::load_from_disk().max_safe_volume_pct;
        let value = clamp_volume_to_ceiling(u16::from(value), limit);
        self.write(target, "set-sink-volume", &format!("{value}%"))
    }
    fn set_mute(&mut self, target: &Target, value: bool) -> bool {
        if !self.exec.track_output_policy() { return self.write(target, "set-sink-mute", if value { "1" } else { "0" }); }
        let mut writes = OUTPUT_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
        let ok = self.write(target, "set-sink-mute", if value { "1" } else { "0" });
        writes.last_mute = None; // Ordinary/explicit mute is never a guard-owned receipt.
        ok
    }
    fn select(&mut self, target: &Target) -> bool {
        if super::mono_inlet_target(target) { return false; }
        let _gate = self.exec.track_output_policy().then(|| {
            let mut writes = OUTPUT_WRITES.lock().unwrap_or_else(|e| e.into_inner());
            OUTPUT_EPOCH.fetch_add(1, Ordering::AcqRel);
            writes.last_mute = None;
            writes
        });
        match target {
            Target::Pulse { name, .. } => {
                self.exec.command("pactl", &["set-default-sink", name]).is_some()
            }
            Target::PulsePort { name, port, .. } => {
                sane_port(port)
                    && self.exec.command("pactl", &["set-default-sink", name]).is_some()
                    && self.exec.command("pactl", &["set-sink-port", name, port]).is_some()
            }
            Target::Wire { id, .. } => self.exec.command("wpctl", &["set-default", &id.to_string()]).is_some(),
        }
    }
    fn light(&mut self) -> Option<Light> {
        cached_light()
    }
    fn adaptive_panel(&mut self)->Option<super::adaptive::Panel> {probe_adaptive_panel()}
    fn set_adaptive_light(&mut self,ticket:&super::adaptive::WriteTicket,valid:&dyn Fn()->bool)->bool {
        ticket.panel.native.as_ref().is_some_and(|panel|
            ticket.panel.key.path==Path::new(ODIN3_BACKLIGHT_PATH)
                && panel.identity==ticket.panel.identity
                && panel.write_checked(ticket.panel.raw,ticket.panel.key.max,ticket.desired,valid))
    }
    fn set_light(&mut self, light: &Backlight, raw: u32) -> bool {
        use std::io::Write;
        let path = &light.path;
        if read_number(&path.join("max_brightness")) != Some(light.max) || !(1..=light.max).contains(&raw) {
            return false;
        }
        match std::fs::OpenOptions::new().write(true).open(path.join("brightness")) {
            Ok(mut file) => match write!(file, "{raw}") {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => self.set_named_light(path, raw),
                Err(_) => false,
            },
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => self.set_named_light(path, raw),
            Err(_) => false,
        }
    }
    fn telemetry(&mut self) -> Health {
        collect(&mut self.exec)
    }
    fn radios(&mut self) -> Radios {
        self.read_radios()
    }
    fn set_radio(&mut self, request: RadioRequest) -> bool {
        self.write_radio(request)
    }
    fn invalidate_radio_cache(&mut self) {
        self.exec.invalidate_radio_cache();
    }
    fn retry_bluetooth_power_on(&mut self) -> bool {
        self.exec.command("bluetoothctl", &["power", "on"]).is_some()
    }
    fn sleep_settle(&mut self, duration: Duration) {
        self.exec.sleep_settle(duration);
    }
    fn mixer_snapshot(&mut self) -> MixerSnapshot {
        self.read_mixer_snapshot(None)
    }

    fn mixer_snapshot_for(&mut self, priority: Option<PulsePriority>) -> MixerSnapshot {
        self.read_mixer_snapshot(priority)
    }
    fn set_qam_stream_volume(
        &mut self,
        intent: &Intent,
        max_safe_volume_pct: u8,
        fresh: &dyn Fn() -> bool,
    ) -> bool {
        execute_pulse(intent, max_safe_volume_pct, fresh, |tool, args| self.exec.command(tool, args))
    }
    fn set_mic_mute(&mut self, target: &Target, muted: bool, fresh: &dyn Fn() -> bool) -> bool {
        self.write_mic_change(target, None, Some(muted), fresh)
    }
    fn set_mic_gain(&mut self, target: &Target, volume_pct: u8, fresh: &dyn Fn() -> bool) -> bool {
        self.write_mic_change(target, Some(volume_pct), None, fresh)
    }
    fn set_default_source(&mut self, source_id: &str) -> bool {
        self.write_default_source(source_id)
    }
    fn set_bt_card_profile(&mut self, card_name: &str, profile_name: &str) -> bool {
        self.write_bt_card_profile(card_name, profile_name)
    }
    fn ethernet_readback(&mut self) -> Option<net_diag::EthernetReadback> {
        self.read_bound_ethernet()
    }
    fn default_route_interfaces(&mut self) -> [DefaultRoute<String>; 2] {
        self.read_bound_default_interfaces()
    }
    fn wifi_snapshot(&mut self, rescan: bool) -> WifiSnapshot {
        self.read_wifi_snapshot(rescan)
    }
    fn wifi_snapshot_with_details(
        &mut self,
    ) -> (WifiSnapshot, Option<(net_diag::ScopedWifiReadback, Instant)>, Option<WifiDisconnectTarget>) {
        let mut snap = self.read_wifi_picker_snapshot(false);
        let (detail, readback, disconnect) = self.read_bound_wifi_details_and_target();
        snap.detail = detail;
        snap.scoped_details = readback.as_ref().map(|(group, at)| {
            let mut legacy = group.network.clone();
            // Directional observations belong only to the fresh source-
            // bound Details receipt, not to the older picker cache.
            legacy.detail.directional_link_rates = None;
            (legacy, *at)
        });
        (snap, readback, disconnect)
    }
    fn wifi_connect(
        &mut self,
        ssid: &str,
        psk: Option<&str>,
        security: WifiSecurity,
        hidden: bool,
    ) -> Result<(), &'static str> {
        self.write_wifi_connect(ssid, psk, security, hidden)
    }
    fn wifi_connect_ap(
        &mut self, ap: &WifiAp, psk: Option<&str>, fresh: &dyn Fn() -> bool,
    ) -> Result<(), &'static str> {
        self.write_wifi_connect_ap(ap, psk, fresh)
    }
    fn wifi_reconnect_saved(&mut self, uuid: &str) -> Result<(), &'static str> {
        self.write_wifi_reconnect_saved(uuid)
    }
    fn wifi_forget_saved(&mut self, uuid: &str) -> Result<(), &'static str> {
        self.write_wifi_forget_saved(uuid)
    }
    fn wifi_disconnect_exact(
        &mut self, target: &WifiDisconnectTarget, fresh: &dyn Fn() -> bool,
    ) -> Result<(), RadioError> {
        self.write_wifi_disconnect_exact(target, fresh)
    }
}

// Prefer the driver's single uevent sample. Some kernels return an error
// for the whole uevent when a single property is temporarily unavailable.
// Keep fallback reads to a fixed set of single-line sysfs attributes.
fn read_supply<E: Executor>(exec: &mut E, name: &str, allowed: &dyn Fn() -> bool) -> Option<String> {
    use crate::bigpicture::perf_hud_layout::ExternalInput;
    let mut read = |field: &str| allowed().then(|| exec.read_power_supply_field(name, field)).flatten();
    if let Some(row) = read("uevent")
        && row.lines().any(|l| l.starts_with("POWER_SUPPLY_TYPE="))
    {
        if let Some(kind) = row.lines().find_map(|l| l.strip_prefix("POWER_SUPPLY_TYPE="))
            && ExternalInput::needs_fields(kind, &row) {
            return ExternalInput::fallback_row(name, kind.trim(), read);
        }
        return Some(format!("POWER_SUPPLY_NAME={name}\n{row}"));
    }
    let kind = read("type")?;
    let kind = kind.trim();
    if kind.is_empty() || kind.contains(['\n', '\r']) {
        return None;
    }
    if ExternalInput::is_external(kind) {
        return ExternalInput::fallback_row(name, kind, read);
    }
    let mut row = format!("POWER_SUPPLY_NAME={name}\nPOWER_SUPPLY_TYPE={kind}\n");
    if kind.eq_ignore_ascii_case("Battery") {
        for field in ["scope", "present", "capacity", "status"] {
            if let Some(value) = read(field) {
                let value = value.trim();
                if value.contains(['\n', '\r']) {
                    return None;
                }
                row.push_str(&format!("POWER_SUPPLY_{}={value}\n", field.to_ascii_uppercase()));
                if (field == "scope" && value.eq_ignore_ascii_case("device")) || (field == "present" && value == "0") {
                    break;
                }
            }
        }
    }
    Some(row)
}

/// The original battery provider, independently schedulable before slow
/// network work. Reuse the same bounded sysfs/firmware parsers and name guard.
pub(super) fn collect_battery<E: Executor>(exec: &mut E, allowed: &dyn Fn() -> bool) -> telemetry::Battery {
    let names = allowed().then(|| exec.list_power_supplies()).flatten();
    let mut samples = Vec::new();
    if let Some(names) = names.filter(|names| names.len() <= POWER_SUPPLY_LIMIT) {
        for name in names {
            if !sane_sysfs_name(&name) {
                samples.push(None);
                continue;
            }
            samples.push(read_supply(exec, &name, allowed));
        }
    } else {
        // Missing, unreadable or over-budget enumeration is not battery absence.
        // Preserve the existing independent firmware readback on supported hosts.
        samples.push(None);
    }
    if !allowed() { return telemetry::Battery::Unknown; }
    telemetry::sample_battery(samples.iter().map(Option::as_deref))
}

/// Read-only legacy S02 telemetry collection. Kept as the single-worker
/// fallback; the normal independent lanes do not execute this combined read.
pub(super) fn collect<E: Executor>(exec: &mut E) -> Health {
    let battery = collect_battery(exec, &|| true);
    let nm_status = exec.command(
        "/usr/bin/nmcli",
        &["--wait", "1", "--colors", "no", "-t", "-f", "TYPE,STATE", "device", "status"],
    );
    let nm_wifi = nm_status.as_deref().map(telemetry::wifi).unwrap_or_default();
    let active_wifi = if nm_wifi == telemetry::Wifi::Connected {
        exec.command(
            "/usr/bin/nmcli",
            &[
                "--wait",
                "1",
                "--colors",
                "no",
                "-t",
                "-f",
                "ACTIVE,SSID,SIGNAL",
                "dev",
                "wifi",
                "list",
                "--rescan",
                "no",
            ],
        )
    } else {
        None
    };
    let rfkill_raw = if !matches!(nm_wifi, telemetry::Wifi::Connected | telemetry::Wifi::Connecting) {
        exec.command("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"])
    } else {
        None
    };
    let (wifi, wifi_details) =
        telemetry::resolve_wifi(nm_status.as_deref(), rfkill_raw.as_deref(), active_wifi.as_deref());

    let bt_show = exec.command("bluetoothctl", &["show"]);
    let bt_power = telemetry::resolve_bluetooth_power(bt_show.as_deref(), rfkill_raw.as_deref());
    let bt_connected = if bt_power == telemetry::BluetoothPower::On {
        exec.command("bluetoothctl", &["devices", "Connected"])
    } else {
        None
    };
    let bluetooth = telemetry::resolve_bluetooth(bt_show.as_deref(), rfkill_raw.as_deref(), bt_connected.as_deref());

    Health { battery, wifi, wifi_details, bluetooth }
}


#[cfg(test)]
#[test]
fn w50_collect_battery_passive_reads_only_supply_and_refuses_revoked_source() {
    struct Fixture<'a> {
        calls: Vec<&'static str>,
        revoke_on_read: Option<&'a std::cell::Cell<bool>>,
    }
    impl Executor for Fixture<'_> {
        fn command(&mut self, _: &str, _: &[&str]) -> Option<String> {
            panic!("battery must never call a radio or system command");
        }
        fn list_power_supplies(&mut self) -> Option<Vec<String>> {
            self.calls.push("list");
            Some(vec!["BAT0".into()])
        }
        fn read_power_supply_field(&mut self, name: &str, field: &str) -> Option<String> {
            assert_eq!(name, "BAT0");
            assert_eq!(field, "uevent");
            self.calls.push("uevent");
            if let Some(allowed) = self.revoke_on_read {
                allowed.set(false);
            }
            Some("POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_CAPACITY=63\nPOWER_SUPPLY_STATUS=Charging\n".into())
        }
    }
    let allowed = std::cell::Cell::new(true);
    let mut backend = Fixture { calls: Vec::new(), revoke_on_read: None };
    assert!(matches!(collect_battery(&mut backend, &|| true),
        telemetry::Battery::Present { percent: Some(63), charge: telemetry::Charge::Charging, .. }));
    assert_eq!(backend.calls, ["list", "uevent"]);
    backend.calls.clear();
    assert_eq!(collect_battery(&mut backend, &|| false), telemetry::Battery::Unknown);
    assert!(backend.calls.is_empty());
    backend.revoke_on_read = Some(&allowed);
    assert_eq!(collect_battery(&mut backend, &|| allowed.get()), telemetry::Battery::Unknown);
    assert_eq!(backend.calls, ["list", "uevent"]);
}

#[cfg(test)]
mod w52_power_supply_hotplug_tests {
    use super::*;

    #[derive(Default)]
    struct Fixture {
        entries: Vec<Option<String>>,
        pack: Option<(&'static str, u8)>,
        calls: Vec<String>,
    }

    impl Executor for Fixture {
        fn command(&mut self, _: &str, _: &[&str]) -> Option<String> {
            panic!("battery collection must not launch commands");
        }

        fn list_power_supplies(&mut self) -> Option<Vec<String>> {
            self.calls.push("list".into());
            bounded_power_supply_names(self.entries.iter().cloned())
        }

        fn read_power_supply_field(&mut self, name: &str, field: &str) -> Option<String> {
            self.calls.push(format!("{name}/{field}"));
            if field != "uevent" {
                assert_eq!(field, "type");
                return None;
            }
            if name == "USB0" {
                return Some("POWER_SUPPLY_TYPE=USB\nPOWER_SUPPLY_ONLINE=0\n".into());
            }
            let (pack, percent) = self.pack?;
            (name == pack).then(|| format!(
                "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_SCOPE=System\nPOWER_SUPPLY_PRESENT=1\n\
                 POWER_SUPPLY_CAPACITY={percent}\nPOWER_SUPPLY_STATUS=Discharging\n"
            ))
        }
    }

    #[test]
    fn w52_power_supply_hotplug_reenumerates_after_usb_only_unplug_and_renumber() {
        let mut exec = Fixture { entries: vec![Some("USB0".into())], ..Fixture::default() };
        assert_eq!(collect_battery(&mut exec, &|| true), telemetry::Battery::Absent);
        assert_eq!(exec.calls, ["list", "USB0/uevent"]);
        exec.calls.clear();
        exec.entries.push(Some("BAT0".into()));
        exec.pack = Some(("BAT0", 63));
        assert!(matches!(collect_battery(&mut exec, &|| true),
            telemetry::Battery::Present { percent: Some(63), .. }));
        assert_eq!(exec.calls, ["list", "BAT0/uevent", "USB0/uevent"]);
        exec.calls.clear();
        exec.entries.pop();
        exec.pack = None;
        assert_eq!(collect_battery(&mut exec, &|| true), telemetry::Battery::Absent);
        assert_eq!(exec.calls, ["list", "USB0/uevent"]);
        exec.calls.clear();
        exec.entries.push(Some("BAT7".into()));
        exec.pack = Some(("BAT7", 0));
        assert!(matches!(collect_battery(&mut exec, &|| true),
            telemetry::Battery::Present { percent: Some(0), .. }));
        assert_eq!(exec.calls, ["list", "BAT7/uevent", "USB0/uevent"]);
    }

    #[test]
    fn w52_power_supply_hotplug_distinguishes_incomplete_inventory_and_recovers() {
        let mut exec = Fixture {
            entries: vec![Some("USB0".into()), None, Some("BAT2".into())],
            ..Fixture::default()
        };
        assert_eq!(collect_battery(&mut exec, &|| true), telemetry::Battery::Unknown);
        assert_eq!(exec.calls, ["list"]);
        exec.calls.clear();
        exec.entries.remove(1);
        // Inventory succeeded, but the listed pack disappeared before its fields were read.
        assert_eq!(collect_battery(&mut exec, &|| true), telemetry::Battery::Unknown);
        assert_eq!(exec.calls, ["list", "BAT2/uevent", "BAT2/type", "USB0/uevent"]);
        exec.calls.clear();
        exec.pack = Some(("BAT2", 37));
        assert!(matches!(collect_battery(&mut exec, &|| true),
            telemetry::Battery::Present { percent: Some(37), .. }));
        assert_eq!(exec.calls, ["list", "BAT2/uevent", "USB0/uevent"]);
    }

    #[test]
    fn w52_power_supply_hotplug_inventory_rejects_partial_or_over_budget_walks() {
        use std::cell::Cell;
        assert_eq!(bounded_power_supply_names(std::iter::empty::<Option<String>>()), Some(vec![]));
        let names = bounded_power_supply_names((0..32).rev().map(|i| Some(format!("S{i:02}")))).unwrap();
        assert_eq!(names.len(), 32);
        assert_eq!(names.first().map(String::as_str), Some("S00"));
        assert_eq!(names.last().map(String::as_str), Some("S31"));
        let visited = Cell::new(0);
        let oversized = (0..80).map(|i| {
            visited.set(visited.get() + 1);
            Some(format!("S{i:02}"))
        });
        assert_eq!(bounded_power_supply_names(oversized), None);
        assert_eq!(visited.get(), 33);
        assert_eq!(bounded_power_supply_names([Some("bad\nname".into())]), None);
        assert_eq!(bounded_power_supply_names([Some("BAT0".into()), Some("BAT0".into())]), None);
    }
}

#[cfg(test)]
mod w41_bound_wifi_tests {
    use super::*;
    use std::collections::VecDeque;

    const OWNER: &str = "/usr/bin/busctl --system --no-pager call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus GetNameOwner s org.freedesktop.NetworkManager";
    const IDENTITY: &str = "/usr/bin/nmcli --wait 2 --colors no -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH device show";
    const ROUTES: &str = "/usr/bin/nmcli --wait 2 --colors no -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,GENERAL.CONNECTION,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS,IP6.GATEWAY,IP6.DNS device show";
    const CONFIG: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/4 org.freedesktop.NetworkManager.Device ActiveConnection Ip4Config Ip6Config Ip4Connectivity Ip6Connectivity";
    const OLD_CONFIG: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/4 org.freedesktop.NetworkManager.Device ActiveConnection Ip4Config Ip6Config";
    const ACTIVE_AP: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/4 org.freedesktop.NetworkManager.Device.Wireless ActiveAccessPoint";
    const DEFAULTS: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/ActiveConnection/9 org.freedesktop.NetworkManager.Connection.Active Default Default6";
    const AP: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/AccessPoint/6 org.freedesktop.NetworkManager.AccessPoint Ssid Strength";
    const BITRATE: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/4 org.freedesktop.NetworkManager.Device.Wireless Bitrate";
    const PEER: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/AccessPoint/6 org.freedesktop.NetworkManager.AccessPoint HwAddress";
    const PORT: &str = "/usr/sbin/ip -j link show dev wlan-fixture";
    const STATION: &str = "/usr/sbin/iw dev wlan-fixture station get 02:11:22:33:44:55";
    const PEER_VALUE: &str = "s \"02:11:22:33:44:55\"";
    const LINK_PORT: &str = r#"[{"ifindex":7,"ifname":"wlan-fixture","flags":["UP","LOWER_UP"],"address":"02:00:00:00:12:34"}]"#;
    const STATION_SAMPLE: &str = concat!(
        "Station 02:11:22:33:44:55 (on wlan-fixture)\n",
        "\tsignal:\t-47 dBm\n\ttx bytes:\t987654\n",
        "\trx bitrate:\t600.0 MBit/s HE-MCS 8\n\ttx bitrate:\t866.7 MBit/s VHT-MCS 9\n",
    );
    const UUID: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/ActiveConnection/9 org.freedesktop.NetworkManager.Connection.Active Uuid";

    const LINK: &str = concat!(
        "GENERAL.DEVICE:wlan-fixture\nGENERAL.TYPE:wifi\nGENERAL.STATE:100 (connected)\n",
        "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/4\n",
        "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
    );
    const DEVICE_CONFIG: &str = concat!(
        "o \"/org/freedesktop/NetworkManager/ActiveConnection/9\"\n",
        "o \"/\"\n",
        "o \"/org/freedesktop/NetworkManager/IP6Config/3\"\n",
    );
    const AP6: &str = "o \"/org/freedesktop/NetworkManager/AccessPoint/6\"\n";
    const AP7: &str = "o \"/org/freedesktop/NetworkManager/AccessPoint/7\"\n";

    #[derive(Default)]
    struct Stub(VecDeque<(&'static str, Option<String>)>);

    impl Stub {
        fn push(&mut self, command: &'static str, reply: impl Into<String>) {
            self.0.push_back((command, Some(reply.into())));
        }
    }

    impl Executor for Stub {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            let (command, response) = self.0.pop_front().expect("only expected fixture calls");
            assert_eq!(format!("{tool} {}", args.join(" ")), command);
            response
        }
    }

    #[test]
    fn w52_disconnect_emits_only_the_expected_activation_on_current_owner() {
        const ACTIVE_ONLY: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/4 org.freedesktop.NetworkManager.Device ActiveConnection";
        const DEACTIVATE: &str = "/usr/bin/busctl --system --no-pager call :1.22 /org/freedesktop/NetworkManager org.freedesktop.NetworkManager DeactivateConnection o /org/freedesktop/NetworkManager/ActiveConnection/9";
        let target = WifiDisconnectTarget {
            owner: ":1.22".into(), link: net_diag::active_wifi_identity(LINK).unwrap(),
            ap: "/org/freedesktop/NetworkManager/AccessPoint/6".into(),
            read_only_peer: None,
        };
        let changed = LINK.replace("ActiveConnection/9", "ActiveConnection/19");
        for case in 0..8 {
            let mut script = Stub::default();
            if case != 7 {
                script.push(OWNER, if case == 1 { "s \":1.23\"" } else { "s \":1.22\"" });
            }
            if !matches!(case, 1 | 7) {
                script.push(IDENTITY, if case == 2 { changed.as_str() } else { LINK });
            }
            if !matches!(case, 1 | 2 | 7) {
                script.push(ACTIVE_AP, if case == 3 { AP7 } else { AP6 });
                script.push(ACTIVE_ONLY, if case == 4 { "o \"/\"" }
                    else { "o \"/org/freedesktop/NetworkManager/ActiveConnection/9\"" });
            }
            if matches!(case, 0 | 5 | 6) {
                script.push(OWNER, if case == 5 { "s \":1.23\"" } else { "s \":1.22\"" });
            }
            if case == 6 {
                script.push("/usr/bin/cat /proc/net/tcp",
                    "  sl  local_address rem_address   st\n   0: 0A000005:0016 0A000001:C350 01\n");
            }
            if case == 0 {
                script.0.push_back(("/usr/bin/cat /proc/net/tcp", None));
                script.0.push_back(("/usr/bin/cat /proc/net/tcp6", None));
                script.push(DEACTIVATE, "");
            }
            let mut host = Host { exec: script };
            let expect = match case { 0 => Ok(()), 6 => Err(RadioError::SshSessionActive),
                _ => Err(RadioError::Unconfirmed) };
            assert_eq!(host.write_wifi_disconnect_exact(&target, &|| case != 7), expect, "case {case}");
            assert!(host.exec.0.is_empty(), "case {case}");
        }
    }

    const ETH_QUERY: &str = "/usr/bin/nmcli --wait 1 --colors no -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.ADDRESS,IP6.GATEWAY,IP6.DNS device show";
    const ETH_CONFIG: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/8 org.freedesktop.NetworkManager.Device DeviceType State ActiveConnection Ip4Config Ip6Config Ip4Connectivity Ip6Connectivity";
    const ETH_CARRIER: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/8 org.freedesktop.NetworkManager.Device.Wired Carrier";
    const ETH_SPEED: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/Devices/8 org.freedesktop.NetworkManager.Device.Wired Speed";
    const ETH_DEFAULT: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/ActiveConnection/14 org.freedesktop.NetworkManager.Connection.Active Default Default6";
    const ETH_DEVICE: &str = concat!(
        "GENERAL.DEVICE:eth-fixture\nGENERAL.TYPE:ethernet\nGENERAL.STATE:100 (connected)\n",
        "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/8\n",
        "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/14\n",
        "IP4.ADDRESS[1]:192.0.2.91/24\nIP4.GATEWAY:192.0.2.1\n",
    );
    const ETH_WITNESS: &str = concat!(
        "u 1\nu 100\n",
        "o \"/org/freedesktop/NetworkManager/ActiveConnection/14\"\n",
        "o \"/org/freedesktop/NetworkManager/IP4Config/7\"\no \"/\"\nu 4\nu 1\n",
    );

    #[test]
    fn w49_bound_ethernet_rejects_changes_and_only_reads_selected_device() {
        // Stub rejects every command outside this exact nmcli/busctl read script.
        for (after, carrier, owner, accepted) in [
            (ETH_DEVICE.to_owned(), true, ":1.22", true),
            (ETH_DEVICE.to_owned(), false, ":1.22", false),
            (ETH_DEVICE.to_owned(), true, ":1.23", false),
            (ETH_DEVICE.replace("ActiveConnection/14", "ActiveConnection/15"), true, ":1.22", false),
        ] {
            let mut script = Stub::default();
            script.push(OWNER, "s \":1.22\"");
            script.push(ETH_QUERY, format!("{LINK}{ETH_DEVICE}"));
            script.push(ETH_CONFIG, ETH_WITNESS);
            script.push(ETH_CARRIER, "b true");
            script.push(ETH_DEFAULT, "b true\nb false\n");
            script.push(ETH_SPEED, "u 2500");
            // Cables and routes have independent receipts; Wi-Fi disappearance
            // is irrelevant to the Ethernet bracket.
            script.push(ETH_QUERY, after.as_str());
            if after == ETH_DEVICE {
                script.push(ETH_CONFIG, ETH_WITNESS);
                script.push(ETH_CARRIER, format!("b {carrier}"));
                if carrier {
                    script.push(ETH_DEFAULT, "b true\nb false\n");
                    script.push(OWNER, format!("s \"{owner}\""));
                }
            }
            let mut host = Host { exec: script };
            let result = host.read_bound_ethernet();
            assert_eq!(result.is_some(), accepted);
            if let Some(readback) = result {
                let routes = readback.routes.unwrap();
                assert_eq!(routes.gateway4, "192.0.2.1");
                assert_eq!(routes.link_rate_kbps, Some(2_500_000));
            }
            assert!(host.exec.0.is_empty());
        }
    }

    fn fixture(after_ap: &str, after_default6: bool, final_owner: Option<&str>) -> Host<Stub> {
        let mut script = Stub::default();
        script.push(OWNER, "s \":1.22\"");
        script.push(IDENTITY, LINK);
        script.push(PORT, LINK_PORT);
        script.push(CONFIG, format!("{DEVICE_CONFIG}u 1\nu 4\n"));
        script.push(ACTIVE_AP, AP6);
        script.push(DEFAULTS, "b false\nb true\n");
        let routes = format!(
            "{LINK}GENERAL.CONNECTION:profile alias\nIP6.ADDRESS[1]:fe80::1234/64\nIP6.ADDRESS[2]:2001:db8::17/64\nIP6.GATEWAY:fe80::1\nIP6.DNS[1]:2001:db8::53\n"
        );
        script.push(ROUTES, routes.clone());
        script.push(AP, "ay 4 65 58 92 66\ny 0\n");
        script.push(BITRATE, "u 866700");
        script.0.push_back((UUID, None)); // Exact mode may independently be unknown.
        script.push(CONFIG, format!("{DEVICE_CONFIG}u 1\nu 4\n"));
        script.push(ACTIVE_AP, after_ap);
        script.push(DEFAULTS, format!("b false\nb {after_default6}\n"));
        if after_ap == AP6 && after_default6 {
            script.push(IDENTITY, LINK);
            let final_owner = final_owner.expect("stable preflight reaches final owner check");
            script.push(OWNER, final_owner);
            if final_owner == "s \":1.22\"" {
                // Existing AP/route/Bitrate fixture is unchanged even if
                // directional evidence is absent from the managed service.
                script.0.push_back((PEER, None));
                script.push(PORT, LINK_PORT);
                script.push(ROUTES, routes);
                script.push(CONFIG, format!("{DEVICE_CONFIG}u 1\nu 4\n"));
                script.push(ACTIVE_AP, AP6);
                script.push(DEFAULTS, "b false\nb true\n");
                script.push(OWNER, "s \":1.22\"");
            }
        }
        Host { exec: script }
    }

    #[test]
    fn bound_sample_reports_ipv6_even_without_ipv4_and_never_uses_profile_alias() {
        let mut host = fixture(AP6, true, Some("s \":1.22\""));
        let (_, scoped) = host.read_bound_wifi_details();
        let (sample, _) = scoped.expect("stable documented fixture");
        assert_eq!(sample.ap.unwrap(), net_diag::WifiBroadcast { ssid: "A:\\B".to_owned(), signal: Some(0) });
        assert_eq!(sample.link_rate_kbps, Some(866_700));
        assert_eq!(sample.reachability, net_diag::WifiReachability::Full);
        assert!(sample.network.detail.ssid.is_empty());
        assert!(sample.network.detail.ip4_address.is_empty());
        assert_eq!(sample.network.detail.dns, ["2001:db8::53"]);
        assert_eq!(sample.ipv6.address.unwrap().0.to_string(), "2001:db8::17");
        assert_eq!(sample.ipv6.address.unwrap().1, 64);
        assert_eq!(sample.ipv6.gateway.unwrap().to_string(), "fe80::1");
        assert!(host.exec.0.is_empty());
    }

    #[test]
    fn w52_wifi_reachability_uses_only_same_owner_association_and_stable_family_read() {
        use net_diag::WifiReachability::*;
        for (first, closing, expected) in [
            ("u 1\nu 4\n", "u 1\nu 4\n", Full),
            ("u 1\nu 2\n", "u 1\nu 2\n", Portal),
            ("u 1\nu 3\n", "u 1\nu 3\n", Limited),
            ("u 1\nu 1\n", "u 1\nu 1\n", NoInternet),
            ("u 1\nu 0\n", "u 1\nu 0\n", Unknown),
            ("u 4\nu 0\n", "u 4\nu 0\n", Unknown), // no IPv4 config object
            ("u 1\nu 4\n", "u 1\nu 2\n", Unknown),
            ("u 1\ns bad\n", "u 1\ns bad\n", Unknown),
        ] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            for ((_, reply), value) in host.exec.0.iter_mut().filter(|(command,_)| *command==CONFIG)
                .zip([first, closing, closing])
            {
                *reply=Some(format!("{DEVICE_CONFIG}{value}"));
            }
            let sample = host.read_bound_wifi_details().1.expect("stable association/route").0;
            assert_eq!(sample.reachability, expected);
            assert!(sample.ap.is_some() && sample.ipv6.address.is_some());
            assert!(host.exec.0.is_empty());
        }
        // An older NM returns no extended property reply. The already
        // supported local route query stays usable, without asserting access.
        let mut old = fixture(AP6, true, Some("s \":1.22\""));
        let mut script=VecDeque::new();
        for (command, reply) in std::mem::take(&mut old.exec.0) {
            if command==CONFIG {
                script.push_back((CONFIG,None));
                script.push_back((OLD_CONFIG,Some(DEVICE_CONFIG.to_owned())));
            } else {
                script.push_back((command,reply));
            }
        }
        old.exec.0=script;
        let sample=old.read_bound_wifi_details().1.expect("old local route receipt preserved").0;
        assert_eq!(sample.reachability, Unknown);
        assert!(sample.ap.is_some() && sample.ipv6.address.is_some());
        assert!(old.exec.0.is_empty());
    }

    #[test]
    fn w52_bound_wifi_missing_rate_preserves_routes_without_signal_fallback() {
        for property in [None, Some("u 0".into()), Some("y 75".into())] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            host.exec.0.iter_mut().find(|(command, _)| *command == BITRATE).unwrap().1 = property;
            let (_, scoped) = host.read_bound_wifi_details();
            let sample = scoped.unwrap().0;
            assert_eq!(sample.link_rate_kbps, None);
            assert!(sample.ap.is_some());
            assert!(sample.ipv6.address.is_some());
            assert!(host.exec.0.is_empty());
        }
    }

    #[test]
    fn w52_wifi_link_detail_real_station_reply_and_physical_retirement() {
        for (port_after, ap_after, station, accepted) in [
            (LINK_PORT.to_owned(), AP6, STATION_SAMPLE, true),
            (LINK_PORT.replace("\"ifindex\":7", "\"ifindex\":21"), AP6, STATION_SAMPLE, false),
            (LINK_PORT.to_owned(), AP7, STATION_SAMPLE, false),
            (LINK_PORT.to_owned(), AP6, "Station 02:aa:22:33:44:55 (on wlan-fixture)\n", true),
        ] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            let peer = host.exec.0.iter().position(|(command, _)| *command == PEER).unwrap();
            let mut final_bracket = host.exec.0.split_off(peer + 1);
            let (_, reply) = host.exec.0.back_mut().unwrap();
            *reply = Some(PEER_VALUE.into());
            host.exec.push(PORT, LINK_PORT);
            host.exec.push(STATION, station);
            if station == STATION_SAMPLE {
                host.exec.push(PORT, port_after.as_str());
                if port_after == LINK_PORT {
                    host.exec.push(IDENTITY, LINK);
                    host.exec.push(ACTIVE_AP, ap_after);
                    if ap_after == AP6 {
                        host.exec.push(PEER, PEER_VALUE);
                        host.exec.push(OWNER, "s \":1.22\"");
                    }
                }
            }
            if accepted { host.exec.0.append(&mut final_bracket); }
            let (legacy, scoped) = host.read_bound_wifi_details();
            assert!(legacy.unwrap().directional_link_rates.is_none());
            assert_eq!(scoped.is_some(), accepted);
            if let Some((group, _)) = scoped {
                assert_eq!(group.network.detail.directional_link_rates,
                    (station == STATION_SAMPLE).then_some(WifiLinkRates {
                        tx_kbps: Some(866_700), rx_kbps: Some(600_000),
                    }));
                assert_eq!(group.link_rate_kbps, Some(866_700));
                assert!(group.ipv6.address.is_some());
            }
            assert!(host.exec.0.is_empty());
        }
    }

    #[test]
    fn w52_wifi_whole_receipt_rejects_late_reused_ifindex_and_same_name_ap_route_change() {
        for changed in [PORT, ACTIVE_AP, DEFAULTS] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            let pos = host.exec.0.iter().rposition(|(command, _)| *command == changed).unwrap();
            host.exec.0[pos].1 = Some(match changed {
                PORT => LINK_PORT.replace("\"ifindex\":7", "\"ifindex\":21"),
                ACTIVE_AP => AP7.to_owned(),
                _ => "b true\nb false\n".to_owned(),
            });
            // A changed port short-circuits before the last identity/owner;
            // changed AP still reads its same witness defaults before rejecting.
            let consumed = if changed == ACTIVE_AP { pos + 2 } else { pos + 1 };
            host.exec.0.truncate(consumed);
            let (legacy, group) = host.read_bound_wifi_details();
            assert!(legacy.is_some());
            assert!(group.is_none());
            assert!(host.exec.0.is_empty());
        }
        let mut local_only = fixture(AP6, true, Some("s \":1.22\""));
        for (_, raw) in local_only.exec.0.iter_mut().filter(|(command, _)| *command == ROUTES) {
            *raw = raw.take().map(|raw| raw.replace("2001:db8::17/64", "fd00::17/64"));
        }
        let group = local_only.read_bound_wifi_details().1.expect("local association remains real").0;
        assert_eq!(group.reachability, net_diag::WifiReachability::Unknown);
        assert_eq!(group.ipv6.address.unwrap().0.to_string(), "fd00::17");
        assert!(group.ap.is_some() && local_only.exec.0.is_empty());
    }

    #[test]
    fn m28y_wifi_final_route_payload_cannot_mask_same_ssid_ap_roam() {
        let mut old = fixture(AP6, true, Some("s \":1.22\""));
        let final_routes = old.exec.0.iter().rposition(|(cmd, _)| *cmd == ROUTES).unwrap();
        let final_ap = old.exec.0.iter().rposition(|(cmd, _)| *cmd == ACTIVE_AP).unwrap();
        assert!(final_ap > final_routes, "same activation and lease can hide a late AP switch");
        // Keep the actual final activation, IPv6, gateway, DNS and profile
        // payload unchanged; only the current AP object moves after ROUTES.
        old.exec.0[final_ap].1 = Some(AP7.into());
        old.exec.0.truncate(final_ap + 2); // closing default fields, then fail closed
        let (legacy, group, disconnect) = old.read_bound_wifi_details_and_target();
        assert!(legacy.is_some());
        assert!(group.is_none(), "no old name/signal/address/DNS/rate may publish");
        assert!(disconnect.is_none(), "old AP is no longer a proved target");
        assert!(old.exec.0.is_empty());

        // Next independent sample sees that new AP throughout, broadcasting
        // the exact same bytes but a new genuine signal and lease.
        const AP_AT_7: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/AccessPoint/7 org.freedesktop.NetworkManager.AccessPoint Ssid Strength";
        const PEER_AT_7: &str = "/usr/bin/busctl --system --no-pager get-property :1.22 /org/freedesktop/NetworkManager/AccessPoint/7 org.freedesktop.NetworkManager.AccessPoint HwAddress";
        let mut next = fixture(AP6, true, Some("s \":1.22\""));
        for (cmd, reply) in &mut next.exec.0 {
            match *cmd {
                ACTIVE_AP => *reply = Some(AP7.into()),
                AP => {
                    *cmd = AP_AT_7;
                    *reply = Some("ay 4 65 58 92 66\ny 42\n".into());
                }
                PEER => *cmd = PEER_AT_7,
                ROUTES => *reply = reply.take().map(|raw| raw
                    .replace("2001:db8::17/64", "2001:db8::27/64")
                    .replace("IP6.GATEWAY:fe80::1", "IP6.GATEWAY:fe80::2")
                    .replace("2001:db8::53", "2001:db8::54")),
                _ => {}
            }
        }
        let (_, group, disconnect) = next.read_bound_wifi_details_and_target();
        let group = group.expect("coherent new AP").0;
        assert_eq!(group.ap.unwrap(), net_diag::WifiBroadcast { ssid: "A:\\B".into(), signal: Some(42) });
        assert_eq!(group.ipv6.address.unwrap().0.to_string(), "2001:db8::27");
        assert_eq!(group.ipv6.gateway.unwrap().to_string(), "fe80::2");
        assert_eq!(group.network.detail.dns, ["2001:db8::54"]);
        assert_eq!(disconnect.unwrap().ap, "/org/freedesktop/NetworkManager/AccessPoint/7");
        assert!(next.exec.0.is_empty());
    }

    #[test]
    fn m28y_wifi_final_ap_presence_change_retires_anonymous_or_named_group() {
        const NO_AP: &str = "o \"/\"\n";
        for (anonymous, closing_ap, accepted) in [
            (false, NO_AP, false), (true, AP7, false), (true, NO_AP, true),
        ] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            if anonymous {
                // No SSID/rate commands are permitted without an established AP.
                host.exec.0.retain(|(cmd, _)| ![AP, BITRATE, PEER].contains(cmd));
                for (_, reply) in host.exec.0.iter_mut().filter(|(cmd, _)| *cmd == ACTIVE_AP) {
                    *reply = Some(NO_AP.into());
                }
            }
            let final_ap = host.exec.0.iter().rposition(|(cmd, _)| *cmd == ACTIVE_AP).unwrap();
            host.exec.0[final_ap].1 = Some(closing_ap.into());
            if !accepted { host.exec.0.truncate(final_ap + 2); }
            let (_, group, disconnect) = host.read_bound_wifi_details_and_target();
            assert_eq!(group.is_some(), accepted);
            assert!(disconnect.is_none());
            if let Some((group, _)) = group {
                assert!(group.ap.is_none() && group.link_rate_kbps.is_none());
                assert_eq!(group.reachability, net_diag::WifiReachability::Unknown);
                assert!(group.ipv6.address.is_some(), "stable anonymous routes remain usable");
            }
            assert!(host.exec.0.is_empty());
        }
    }

    #[test]
    fn w52_wifi_same_activation_dhcp_change_withdraws_old_group_until_next_read() {
        for (old, new) in [
            ("2001:db8::17/64", "2001:db8::27/64"),
            ("IP6.GATEWAY:fe80::1", "IP6.GATEWAY:fe80::2"),
            ("2001:db8::53", "2001:db8::54"),
        ] {
            let mut host = fixture(AP6, true, Some("s \":1.22\""));
            let (_, raw) = host.exec.0.iter_mut().rfind(|(command, _)| *command == ROUTES).unwrap();
            *raw = raw.take().map(|text| text.replace(old, new));
            let (legacy, scoped, target) = host.read_bound_wifi_details_and_target();
            assert!(legacy.is_some(), "the legacy path is unchanged");
            assert!(scoped.is_none(), "old AP, signal and routes must all withdraw");
            assert!(target.is_some(), "the exact same owner/AP remains independently proved");
            assert!(host.exec.0.is_empty());

            let mut next = fixture(AP6, true, Some("s \":1.22\""));
            for (_, raw) in next.exec.0.iter_mut().filter(|(command, _)| *command == ROUTES) {
                *raw = raw.take().map(|text| text.replace(old, new));
            }
            assert!(next.read_bound_wifi_details().1.is_some(), "stable replacement is admitted");
            assert!(next.exec.0.is_empty());
        }
    }

    #[test]
    fn replaced_ap_route_owner_or_service_cannot_publish_any_part_of_old_group() {
        for (ap, default6, owner) in [
            (AP7, true, None), // The other AP could broadcast exactly the same SSID.
            (AP6, false, None),
            (AP6, true, Some("s \":1.23\"")),
        ] {
            let mut host = fixture(ap, default6, owner);
            let (legacy, scoped) = host.read_bound_wifi_details();
            assert!(legacy.is_some(), "picker diagnostics are not a scoped route proof");
            assert!(scoped.is_none());
            assert!(host.exec.0.is_empty());
        }
    }
}

#[cfg(test)]
pub(super) mod w52_cold_route_tests {
    use super::*;

    const RULE4: &str = r#"[{"priority":0,"src":"all","table":"local"},
        {"priority":32766,"src":"all","table":"main"},{"priority":32767,"src":"all","table":"default"}]"#;
    const RULE6: &str = r#"[{"priority":0,"src":"all","table":"local"},
        {"priority":32766,"src":"all","table":"main"}]"#;
    const MIX: &str = r#"[{"dst":"default","dev":"a-one","metric":600,"flags":[]},
        {"dst":"default","dev":"b-two","metric":100,"flags":[]}]"#;
    const V6: &str = r#"[{"dst":"default","dev":"a-one","metric":100,"expires":89,"flags":[]}]"#;

    #[test]
    fn w52_cold_route_requires_unambiguous_kernel_policy_and_metric() {
        assert!(simple_default_policy(RULE4, false));
        assert!(simple_default_policy(RULE6, true));
        assert!(!simple_default_policy(RULE6, false));
        assert!(!simple_default_policy(&RULE4.replace(r#""src":"all","table":"main""#,
            r#""src":"all","fwmark":"0x1","table":"main""#), false));
        assert_eq!(kernel_default_route(MIX, false).map(|r| r.device).as_deref(), Some("b-two"));
        assert!(kernel_default_route(&MIX.replace("600", "100"), false).is_none());
        assert!(kernel_default_route(&MIX.replace(r#""flags":[]"#, r#""flags":["linkdown"]"#), false).is_none());
        assert!(kernel_default_route(&MIX.replace(r#""flags":[]"#, r#""nhid":10,"flags":[]"#), false).is_none());
        assert!(kernel_default_route("[]", false).is_none());
    }

    #[derive(Default)]
    struct Fixture {
        replies: std::collections::VecDeque<(&'static str, &'static str, Option<String>)>,
    }

    impl Executor for Fixture {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            let (family, what, raw) = self.replies.pop_front().expect("no unplanned command");
            let (path, what) = if what == "route-fallback" { ("/usr/bin/ip", "route") }
                else { ("/usr/sbin/ip", what) };
            assert_eq!(tool, path, "only the fixed, local read path");
            match (family, what) {
                (family, "rule") => assert_eq!(args, ["-j", family, "rule", "show"]),
                (device, "link") => assert_eq!(args, ["-j", "link", "show", "dev", device]),
                ("-4", "route") => assert_eq!(args, ["-j", "-4", "route", "show", "table", "all", "exact", "0.0.0.0/0"]),
                ("-6", "route") => assert_eq!(args, ["-j", "-6", "route", "show", "table", "all", "exact", "::/0"]),
                _ => unreachable!(),
            }
            raw
        }
    }

    const PORT_A: &str = r#"[{"ifindex":3,"ifname":"a-one","flags":["UP","LOWER_UP"],"address":"02:00:00:00:11:11"}]"#;
    const PORT_B: &str = r#"[{"ifindex":4,"ifname":"b-two","flags":["UP","LOWER_UP"],"address":"02:00:00:00:22:22"}]"#;

    fn observed_ports(after4: &str, after6: &str, port4: Option<&str>, port6: Option<&str>)
        -> [Option<String>; 2]
    {
        let mut exec = Fixture::default();
        let mut push = |name, what, raw: &str| {
            exec.replies.push_back((name, what, Some(raw.into())));
        };
        push("-4", "rule", RULE4);
        push("-4", "route", MIX);
        push("b-two", "link", PORT_B);
        push("-6", "rule", RULE6);
        push("-6", "route", V6);
        push("a-one", "link", PORT_A);
        push("-6", "route", after6);
        push("-6", "rule", RULE6);
        if let Some(port) = port6 { push("a-one", "link", port); }
        push("-4", "route", after4);
        push("-4", "rule", RULE4);
        if let Some(port) = port4 {
            let name = if port.contains("a-one") { "a-one" } else { "b-two" };
            push(name, "link", port);
        }
        let mut host = Host { exec };
        let routes = host.read_bound_default_interfaces();
        assert!(host.exec.replies.is_empty());
        routes.each_ref().map(|route| route.interface().cloned())
    }

    fn observed(after4: &str, after6: &str) -> [Option<String>; 2] {
        let port4 = if after4.contains("\"metric\":50") { PORT_A } else { PORT_B };
        observed_ports(after4, after6, Some(port4), (after6 != "[]").then_some(PORT_A))
    }

    pub(in crate::bigpicture::system::controls) fn m29yr_execute_default_fixture(
        job: &super::super::Job, case: u8,
    ) -> super::super::Report {
        let mut exec = Fixture::default();
        let mut push = |family, key, raw: Option<&str>| {
            exec.replies.push_back((family, key, raw.map(str::to_owned)));
        };
        let four = case == 5 || case == 6;
        let six = !four;
        let bypass = r#"[{"dst":"default","dev":"b-two","table":100}]"#;
        let complex = RULE4.replace(r#""src":"all","table":"main""#, r#""src":"all","fwmark":"0x1","table":"main""#);
        push("-4", "rule", Some(RULE4));
        push("-4", "route", match case { 1 => Some("{}"), 4 => Some(bypass), 7 => None,
            _ if four => Some(MIX), _ => Some("[]") });
        if case == 7 { push("-4", "route-fallback", None); }
        if four { push("b-two", "link", Some(PORT_B)); }
        push("-6", "rule", Some(RULE6));
        push("-6", "route", Some(if six { V6 } else { "[]" }));
        if six { push("a-one", "link", Some(PORT_A)); }
        push("-6", "route", Some(if six { V6 } else { "[]" }));
        push("-6", "rule", Some(if case == 6 { RULE4 } else { RULE6 }));
        if six { push("a-one", "link", Some(PORT_A)); }
        push("-4", "route", Some(if four || case == 2 { MIX } else if case == 4 { bypass } else { "[]" }));
        push("-4", "rule", Some(if case == 3 { &complex } else { RULE4 }));
        if four || case == 2 { push("b-two", "link", Some(PORT_B)); }
        let mut host = Host { exec };
        let report = super::super::execute(&mut host, job, || true);
        assert!(host.exec.replies.is_empty(), "all passive observations were consumed");
        report
    }

    #[test]
    fn w52_wifi_link_detail_replaced_same_name_port_retires_only_its_family() {
        let replaced = PORT_B.replace("\"ifindex\":4", "\"ifindex\":14");
        let down = PORT_A.replace(",\"LOWER_UP\"", "");
        assert_eq!(observed_ports(MIX, V6, Some(&replaced), Some(PORT_A)),
            [None, Some("a-one".into())]);
        assert_eq!(observed_ports(MIX, V6, Some(PORT_B), Some(&down)),
            [Some("b-two".into()), None]);
        let duplicate = format!("[{},{}]", &PORT_A[1..PORT_A.len()-1], &PORT_A[1..PORT_A.len()-1]);
        assert_eq!(observed_ports(MIX, V6, Some(PORT_B), Some(&duplicate)),
            [Some("b-two".into()), None]);
    }

    #[test]
    fn w52_cold_route_split_remains_independent_and_switch_retires_pre_cutover_result() {
        assert_eq!(observed(MIX, &V6.replace("89", "88")),
            [Some("b-two".into()), Some("a-one".into())]);
        assert_eq!(observed(&MIX.replace("600", "50"), V6), [None, Some("a-one".into())]);
        assert_eq!(observed(MIX, "[]"), [Some("b-two".into()), None]);
    }
}

#[cfg(test)]
#[test]
fn w53_host_read_mixer_snapshot_preserves_four_states_and_mic() {
    use crate::bigpicture::quick_access::app_volume_target::StreamBackend;
    struct Fixture {
        wpctl_status: Option<String>,
        pactl_info: Option<String>,
        pactl_inputs: Option<String>,
        pactl_sinks: Option<String>,
        proc_stat: Option<String>,
    }
    impl Executor for Fixture {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            match (tool, args) {
                ("wpctl", ["status"]) => self.wpctl_status.clone(),
                ("wpctl", ["inspect", "@DEFAULT_AUDIO_SOURCE@"]) => Some(
                    "id 17, type PipeWire:Interface:Node\n    media.class = \"Audio/Source\"\n    node.name = \"alsa_input.synthetic\"\n    node.description = \"Synthetic Mic\"\n    object.serial = \"81\"\n".into()
                ),
                ("wpctl", ["get-volume", "17"]) => Some("Volume: 0.65\n".into()),
                ("pactl", ["info"]) => self.pactl_info.clone(),
                ("pactl", ["list", "sink-inputs"]) => self.pactl_inputs.clone(),
                ("pactl", ["list", "sinks"]) => self.pactl_sinks.clone(),
                ("/usr/bin/cat", ["/proc/19/stat"]) => self.proc_stat.clone(),
                ("pactl", ["list", "cards"]) => Some(String::new()),
                _ => None,
            }
        }
    }
    let wpctl_with_stale = "PipeWire fixture\nAudio\n ├─ Sinks:\n │ * 31. Speaker [vol: 0.50]\n ├─ Sources:\n │ * 17. Synthetic Mic [vol: 0.65]\n └─ Streams:\n   99. Stale Previous Song [vol: 0.80]\nVideo\n";
    let wpctl_empty = "PipeWire fixture\nAudio\n ├─ Sinks:\n │ * 31. Speaker [vol: 0.50]\n ├─ Sources:\n │ * 17. Synthetic Mic [vol: 0.65]\n └─ Streams:\nVideo\n";
    let info = "Server Name: PulseAudio (on PipeWire)\nCookie: 0000:0007\n";
    let sinks = "Sink #9\n\tProperties:\n\t\tobject.serial = \"501\"\n";
    let live_input = "Sink Input #41\n\tSink: 9\n\tMute: no\n\tVolume: mono: 32768 / 50% / -1 dB\n\tProperties:\n\t\tapplication.name = \"Player\"\n\t\tapplication.process.binary = \"player\"\n\t\tapplication.process.id = \"19\"\n\t\tpipewire.sec.pid = \"19\"\n\t\tobject.serial = \"74\"\n";
    let stat = "19 (player) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 732 0 0\n";

    // 1. Confirmed empty Pulse wins over a stale WirePlumber stream and preserves mic.
    let mut host = Host { exec: Fixture {
        wpctl_status: Some(wpctl_with_stale.into()),
        pactl_info: Some(info.into()),
        pactl_inputs: Some(String::new()),
        pactl_sinks: Some(sinks.into()),
        proc_stat: Some(stat.into()),
    }};
    let confirmed_empty = host.read_mixer_snapshot(None);
    assert_eq!(confirmed_empty.stream_backend, Some(StreamBackend::ObservedPulseSinkInput));
    assert!(confirmed_empty.streams.is_empty());
    assert_eq!(confirmed_empty.mic_volume_pct, Some(65));
    assert_eq!(confirmed_empty.mic_muted, Some(false));

    // 2. Pulse failure + empty WirePlumber stays Unknown (None), never ConfirmedEmpty.
    let mut host = Host { exec: Fixture {
        wpctl_status: Some(wpctl_empty.into()),
        pactl_info: Some(info.into()),
        pactl_inputs: None,
        pactl_sinks: Some(sinks.into()),
        proc_stat: None,
    }};
    let failed = host.read_mixer_snapshot(None);
    assert_eq!(failed.stream_backend, None);
    assert!(failed.streams.is_empty());
    assert_eq!(failed.mic_volume_pct, Some(65));

    // 3. Unparseable Pulse + non-empty WirePlumber yields read-only WirePlumberNode fallback.
    let mut host = Host { exec: Fixture {
        wpctl_status: Some(wpctl_with_stale.into()),
        pactl_info: Some(info.into()),
        pactl_inputs: Some("Connection failure: Connection refused\n".into()),
        pactl_sinks: Some(sinks.into()),
        proc_stat: None,
    }};
    let fallback = host.read_mixer_snapshot(None);
    assert_eq!(fallback.stream_backend, Some(StreamBackend::WirePlumberNode));
    assert_eq!(fallback.streams.len(), 1);
    assert!(fallback.streams[0].pulse_receipt.is_none());
    assert_eq!(fallback.mic_volume_pct, Some(65));

    // 4. Proven live Pulse stream yields ObservedPulseSinkInput with track_owner.
    let mut host = Host { exec: Fixture {
        wpctl_status: Some(wpctl_empty.into()),
        pactl_info: Some(info.into()),
        pactl_inputs: Some(live_input.into()),
        pactl_sinks: Some(sinks.into()),
        proc_stat: Some(stat.into()),
    }};
    let live = host.read_mixer_snapshot(None);
    assert_eq!(live.stream_backend, Some(StreamBackend::ObservedPulseSinkInput));
    assert_eq!(live.streams.len(), 1);
    assert!(live.streams[0].pulse_receipt.and_then(|r| r.track_owner).is_some());
    assert_eq!(live.mic_volume_pct, Some(65));
}
