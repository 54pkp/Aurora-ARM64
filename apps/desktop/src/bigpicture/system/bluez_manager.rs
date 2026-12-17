//! BlueZ (`org.bluez`, `bluetooth.service`) Bluetooth device manager and
//! SSH-safe radio guard for Big Picture / Steam Deck Game Mode on Odin 3.
//!
//! Verified Odin 3 hardware topology:
//! - `rfkill0` / `hci0`: Bluetooth controller (`org.bluez`)
//! - `rfkill1` / `phy0`: Wi-Fi 7 controller (`ath12k_wifi7_pci`)
//!
//! Safety redline:
//! - Bluetooth radio commands MUST ONLY ever address Bluetooth (`hci0` / `bluetooth`).
//! - NEVER block/unblock `rfkill1` (`phy0` / Wi-Fi) or `all`, so active Wi-Fi and
//!   SSH sessions are never disrupted.
//!
//! This module is 100% pure / portable (no live subprocess spawning or D-Bus I/O),
//! providing strict MAC validation, BlueZ object-path formatting, read-only parsers
//! for `bluetoothctl` and `rfkill`, safe argv-only command builders with an SSH-safe
//! radio guard, Game Mode device sorting, and `zh-CN` / `en` display helpers.

#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;

/// Default BlueZ HCI adapter name on Odin 3.
pub const DEFAULT_ADAPTER: &str = "hci0";

/// High-level category of a Bluetooth device for Game Mode icons and labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BluetoothDeviceKind {
    Gamepad,
    AudioHeadphones,
    AudioSpeaker,
    Keyboard,
    Mouse,
    Phone,
    #[default]
    Other,
}

/// Read-only snapshot of a Bluetooth device parsed from BlueZ / `bluetoothctl`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDeviceInfo {
    /// Canonical uppercase MAC address (`AA:BB:CC:DD:EE:FF`).
    pub mac: String,
    /// Human-readable device name (falls back to `Alias` or `mac`).
    pub name: String,
    /// Classified device kind derived from BlueZ `Icon` / `Class`.
    pub kind: BluetoothDeviceKind,
    pub paired: bool,
    pub connected: bool,
    pub trusted: bool,
    /// Received Signal Strength Indicator in dBm (negative values; closer to 0 is stronger).
    pub rssi: Option<i16>,
    /// Reported battery charge percentage (`0..=100`).
    pub battery_pct: Option<u8>,
}

/// Read-only snapshot of the local Bluetooth adapter (`hci0`) and its rfkill state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BluetoothAdapterState {
    pub powered: bool,
    pub discovering: bool,
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

impl BluetoothAdapterState {
    /// Returns `true` if either soft or hard rfkill is active on the Bluetooth adapter.
    pub const fn is_blocked(&self) -> bool {
        self.soft_blocked || self.hard_blocked
    }

    /// Returns `true` if the adapter is powered and not blocked by rfkill.
    pub const fn is_usable(&self) -> bool {
        self.powered && !self.soft_blocked && !self.hard_blocked
    }
}

/// Radio device class reported by `rfkill list`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RfkillKind {
    Bluetooth,
    Wifi,
    Other,
}

/// Single entry parsed from `rfkill list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RfkillEntry {
    pub index: u32,
    pub name: String,
    pub raw_type: String,
    pub kind: RfkillKind,
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

/// Argv-only command descriptor (never passed through a shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl ArgvCommand {
    pub fn new(program: impl Into<String>, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

/// Errors produced by MAC validation, BlueZ path construction, or the SSH-safe radio guard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BluezError {
    InvalidMac(String),
    InvalidAdapter(String),
    HardBlocked,
    UnsafeRadioCommand(String),
    UnsafeRfkillTarget(String),
}

impl fmt::Display for BluezError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMac(raw) => write!(f, "invalid Bluetooth MAC address: {raw:?}"),
            Self::InvalidAdapter(raw) => write!(f, "invalid BlueZ adapter name: {raw:?}"),
            Self::HardBlocked => write!(f, "Bluetooth adapter is hard-blocked by a hardware switch"),
            Self::UnsafeRadioCommand(reason) => write!(f, "blocked unsafe radio command: {reason}"),
            Self::UnsafeRfkillTarget(target) => {
                write!(f, "refused rfkill target {target:?}: only Bluetooth (hci*) is permitted")
            }
        }
    }
}

impl std::error::Error for BluezError {}

// ---------------------------------------------------------------------------
// Strict MAC address validation & BlueZ object path helpers
// ---------------------------------------------------------------------------

/// Strictly validates a Bluetooth MAC address in `XX:XX:XX:XX:XX:XX` format.
///
/// Rejects leading/trailing whitespace, non-hex characters, wrong separators,
/// shell metacharacters, NUL/control bytes, and path-traversal payloads.
pub fn is_valid_mac(mac: &str) -> bool {
    let bytes = mac.as_bytes();
    if bytes.len() != 17 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if idx % 3 == 2 {
            if b != b':' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Validates and normalizes a Bluetooth MAC address to uppercase `AA:BB:CC:DD:EE:FF`.
pub fn normalize_mac(mac: &str) -> Result<String, BluezError> {
    if !is_valid_mac(mac) {
        return Err(BluezError::InvalidMac(mac.to_owned()));
    }
    Ok(mac.to_ascii_uppercase())
}

/// Validates a BlueZ HCI adapter name (`hci0`, `hci1`, ...).
/// Rejects Wi-Fi names (`phy0`), path traversal (`../`), or injection strings.
pub fn is_valid_hci_adapter(adapter: &str) -> bool {
    let Some(suffix) = adapter.strip_prefix("hci") else {
        return false;
    };
    !suffix.is_empty() && suffix.len() <= 4 && suffix.bytes().all(|b| b.is_ascii_digit())
}

/// Converts a validated MAC address into its BlueZ D-Bus object path on `hci0`:
/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF`.
pub fn mac_to_bluez_object_path(mac: &str) -> Option<String> {
    mac_to_bluez_object_path_on(DEFAULT_ADAPTER, mac).ok()
}

/// Converts a validated HCI adapter and MAC address into a BlueZ D-Bus object path:
/// `/org/bluez/<adapter>/dev_AA_BB_CC_DD_EE_FF`.
pub fn mac_to_bluez_object_path_on(adapter: &str, mac: &str) -> Result<String, BluezError> {
    if !is_valid_hci_adapter(adapter) {
        return Err(BluezError::InvalidAdapter(adapter.to_owned()));
    }
    let normalized = normalize_mac(mac)?;
    let underscored = normalized.replace(':', "_");
    Ok(format!("/org/bluez/{adapter}/dev_{underscored}"))
}

// ---------------------------------------------------------------------------
// Read-only parsers: bluetoothctl & rfkill
// ---------------------------------------------------------------------------

/// Strips ANSI CSI escape sequences (e.g. `\x1b[0;94m`) that `bluetoothctl`
/// may emit when attached to a PTY.
fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for seq_c in chars.by_ref() {
                    if ('@'..='~').contains(&seq_c) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn parse_yes_no(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parses a `bluetoothctl info` RSSI value such as `0xffffffc6 (-58)`, `-58`,
/// or `0xffffffc6 (-58 dBm)`.
fn parse_rssi_value(raw: &str) -> Option<i16> {
    fn strip_dbm(s: &str) -> &str {
        let t = s.trim();
        t.strip_suffix("dBm")
            .or_else(|| t.strip_suffix("dbm"))
            .or_else(|| t.strip_suffix("DBM"))
            .unwrap_or(t)
            .trim()
    }
    let trimmed = strip_dbm(raw);
    if let Some(start) = trimmed.rfind('(')
        && let Some(end_rel) = trimmed[start + 1..].find(')')
    {
        let inner = strip_dbm(&trimmed[start + 1..start + 1 + end_rel]);
        if let Ok(val) = inner.parse::<i16>() {
            return Some(val);
        }
    }
    if let Ok(val) = trimmed.parse::<i16>() {
        return Some(val);
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))
        && let Ok(bits) = u32::from_str_radix(hex, 16)
    {
        let signed = bits as i32;
        if let Ok(narrow) = i16::try_from(signed) {
            return Some(narrow);
        }
    }
    None
}

/// Parses a `bluetoothctl info` Battery Percentage value such as `0x64 (100)`,
/// `0x55 (85)`, `0x55 (85%)`, `85%`, `85`, or `0x55`. Values above 100 are rejected.
fn parse_battery_pct_value(raw: &str) -> Option<u8> {
    fn strip_pct(s: &str) -> &str {
        s.trim().trim_end_matches('%').trim()
    }
    let trimmed = raw.trim();
    if let Some(start) = trimmed.rfind('(')
        && let Some(end_rel) = trimmed[start + 1..].find(')')
    {
        let inner = strip_pct(&trimmed[start + 1..start + 1 + end_rel]);
        if let Ok(val) = inner.parse::<u8>() {
            return (val <= 100).then_some(val);
        }
    }
    if let Ok(val) = strip_pct(trimmed).parse::<u8>() {
        return (val <= 100).then_some(val);
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X"))
        && let Ok(val) = u8::from_str_radix(hex, 16)
    {
        return (val <= 100).then_some(val);
    }
    None
}

/// Maps a BlueZ `Icon:` string to [`BluetoothDeviceKind`].
pub fn kind_from_bluez_icon(icon: &str) -> Option<BluetoothDeviceKind> {
    match icon.trim().to_ascii_lowercase().as_str() {
        "input-gaming" => Some(BluetoothDeviceKind::Gamepad),
        "audio-headphones" | "audio-headset" => Some(BluetoothDeviceKind::AudioHeadphones),
        "audio-speakers" | "audio-card" | "multimedia-player" => {
            Some(BluetoothDeviceKind::AudioSpeaker)
        }
        "input-keyboard" => Some(BluetoothDeviceKind::Keyboard),
        "input-mouse" | "input-tablet" => Some(BluetoothDeviceKind::Mouse),
        "phone" => Some(BluetoothDeviceKind::Phone),
        _ => None,
    }
}

/// Maps a 24-bit Bluetooth Class of Device (CoD, e.g. `0x00002508`) to [`BluetoothDeviceKind`].
pub fn kind_from_device_class(cod: u32) -> BluetoothDeviceKind {
    let major = (cod >> 8) & 0x1F;
    let minor = (cod >> 2) & 0x3F;
    match major {
        // Major 0x02: Phone
        0x02 => BluetoothDeviceKind::Phone,
        // Major 0x04: Audio/Video
        0x04 => match minor {
            0x01 | 0x02 | 0x06 => BluetoothDeviceKind::AudioHeadphones,
            _ => BluetoothDeviceKind::AudioSpeaker,
        },
        // Major 0x05: Peripheral (HID)
        0x05 => {
            let sub_low = minor & 0x0F;
            if matches!(sub_low, 0x01 | 0x02) {
                BluetoothDeviceKind::Gamepad
            } else {
                match minor & 0x30 {
                    0x10 | 0x30 => BluetoothDeviceKind::Keyboard,
                    0x20 => BluetoothDeviceKind::Mouse,
                    _ => BluetoothDeviceKind::Other,
                }
            }
        }
        _ => BluetoothDeviceKind::Other,
    }
}

fn parse_hex_u32(raw: &str) -> Option<u32> {
    let token = raw.split_whitespace().next()?;
    let hex = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"))?;
    u32::from_str_radix(hex, 16).ok()
}

/// Parses read-only output of `bluetoothctl devices` (or `devices Paired` / `Connected`
/// and interactive `[NEW] Device ...` discovery output).
///
/// Expected line formats:
/// - `Device AA:BB:CC:DD:EE:FF <Device Name>`
/// - `[NEW] Device AA:BB:CC:DD:EE:FF <Device Name>`
///
/// `[DEL]` and `[CHG]` event lines, malformed lines, and invalid MAC addresses are
/// ignored. Duplicate MAC entries are deduplicated in first-seen order while
/// preferring non-empty names.
pub fn parse_bluetoothctl_devices(output: &str) -> Vec<BluetoothDeviceInfo> {
    let cleaned = strip_ansi_escapes(output);
    let mut devices: Vec<BluetoothDeviceInfo> = Vec::new();
    let mut index_by_mac: HashMap<String, usize> = HashMap::new();

    for raw_line in cleaned.lines() {
        let mut line = raw_line.trim();
        if let Some(after_prompt) = line.strip_prefix("[bluetooth]#") {
            line = after_prompt.trim_start();
        }
        if line.starts_with("[DEL]") || line.starts_with("[CHG]") {
            continue;
        }
        if let Some(after_new) = line.strip_prefix("[NEW]") {
            line = after_new.trim_start();
        }
        let Some(rest) = line.strip_prefix("Device ") else {
            continue;
        };
        let rest = rest.trim_start();
        let (mac_token, name_raw) = match rest.find(char::is_whitespace) {
            Some(pos) => (&rest[..pos], rest[pos..].trim()),
            None => (rest, ""),
        };
        let Ok(mac) = normalize_mac(mac_token) else {
            continue;
        };
        let clean_name: String = name_raw.chars().filter(|c| !c.is_control()).collect();
        let name_part = clean_name.trim();
        let name = if name_part.is_empty() {
            mac.clone()
        } else {
            name_part.to_owned()
        };

        if let Some(&existing_idx) = index_by_mac.get(&mac) {
            if !name_part.is_empty() && devices[existing_idx].name == mac {
                devices[existing_idx].name = name;
            }
            continue;
        }

        index_by_mac.insert(mac.clone(), devices.len());
        devices.push(BluetoothDeviceInfo {
            mac,
            name,
            kind: BluetoothDeviceKind::Other,
            paired: false,
            connected: false,
            trusted: false,
            rssi: None,
            battery_pct: None,
        });
    }

    devices
}

/// Parses read-only output of `bluetoothctl info <MAC>`.
///
/// Extracts `Name` (falling back to `Alias` then MAC), `Icon`/`Class` -> [`BluetoothDeviceKind`],
/// `Paired`, `Connected`, `Trusted`, `RSSI`, and `Battery Percentage: 0x.. (N)`.
/// Returns `None` if no valid `Device <MAC>` header is present.
pub fn parse_bluetoothctl_info(output: &str) -> Option<BluetoothDeviceInfo> {
    let cleaned = strip_ansi_escapes(output);
    let mut mac: Option<String> = None;
    let mut name: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut icon_kind: Option<BluetoothDeviceKind> = None;
    let mut class_kind: Option<BluetoothDeviceKind> = None;
    let mut paired = false;
    let mut connected = false;
    let mut trusted = false;
    let mut rssi: Option<i16> = None;
    let mut battery_pct: Option<u8> = None;

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if mac.is_none()
            && let Some(rest) = trimmed.strip_prefix("Device ")
        {
            if let Some(token) = rest.split_whitespace().next() {
                mac = normalize_mac(token).ok();
            }
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Name" if !val.is_empty() => name = Some(val.to_owned()),
            "Alias" if !val.is_empty() => alias = Some(val.to_owned()),
            "Icon" => icon_kind = kind_from_bluez_icon(val),
            "Class" => {
                if let Some(cod) = parse_hex_u32(val) {
                    class_kind = Some(kind_from_device_class(cod));
                }
            }
            "Paired" => {
                if let Some(b) = parse_yes_no(val) {
                    paired = b;
                }
            }
            "Connected" => {
                if let Some(b) = parse_yes_no(val) {
                    connected = b;
                }
            }
            "Trusted" => {
                if let Some(b) = parse_yes_no(val) {
                    trusted = b;
                }
            }
            "RSSI" => {
                if let Some(v) = parse_rssi_value(val) {
                    rssi = Some(v);
                }
            }
            "Battery Percentage" => {
                if let Some(v) = parse_battery_pct_value(val) {
                    battery_pct = Some(v);
                }
            }
            _ => {}
        }
    }

    let mac = mac?;
    let resolved_name = name.or(alias).unwrap_or_else(|| mac.clone());
    let kind = icon_kind
        .or(class_kind)
        .unwrap_or(BluetoothDeviceKind::Other);

    Some(BluetoothDeviceInfo {
        mac,
        name: resolved_name,
        kind,
        paired,
        connected,
        trusted,
        rssi,
        battery_pct,
    })
}

/// Parses read-only output of `bluetoothctl show` for `Powered` and `Discovering`.
/// Leaves `soft_blocked` / `hard_blocked` as `false` until merged with `rfkill list`.
pub fn parse_bluetoothctl_show(output: &str) -> Option<BluetoothAdapterState> {
    let cleaned = strip_ansi_escapes(output);
    let mut saw_controller = false;
    let mut state = BluetoothAdapterState::default();

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("Controller ") {
            saw_controller = true;
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Powered" => {
                if let Some(b) = parse_yes_no(val) {
                    state.powered = b;
                }
            }
            "Discovering" => {
                if let Some(b) = parse_yes_no(val) {
                    state.discovering = b;
                }
            }
            _ => {}
        }
    }

    saw_controller.then_some(state)
}

fn classify_rfkill_entry(name: &str, raw_type: &str) -> RfkillKind {
    let ty = raw_type.trim().to_ascii_lowercase();
    let nm = name.trim().to_ascii_lowercase();
    if ty == "bluetooth" || nm.starts_with("hci") {
        RfkillKind::Bluetooth
    } else if ty == "wireless lan"
        || ty == "wlan"
        || ty == "wifi"
        || nm.starts_with("phy")
        || nm.starts_with("wlan")
        || nm.starts_with("ath")
    {
        RfkillKind::Wifi
    } else {
        RfkillKind::Other
    }
}

/// Parses read-only output of `rfkill list`, distinguishing Bluetooth (`hci0`) from
/// Wi-Fi (`phy0` / `Wireless LAN`).
pub fn parse_rfkill_list(output: &str) -> Vec<RfkillEntry> {
    let mut entries: Vec<RfkillEntry> = Vec::new();

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Header line: "<index>: <name>: <type>"
        if !raw_line.starts_with(char::is_whitespace) {
            let mut parts = trimmed.splitn(3, ':');
            if let (Some(idx_s), Some(name_s), Some(type_s)) =
                (parts.next(), parts.next(), parts.next())
                && let Ok(index) = idx_s.trim().parse::<u32>()
            {
                let name = name_s.trim().to_owned();
                let raw_type = type_s.trim().to_owned();
                let kind = classify_rfkill_entry(&name, &raw_type);
                entries.push(RfkillEntry {
                    index,
                    name,
                    raw_type,
                    kind,
                    soft_blocked: false,
                    hard_blocked: false,
                });
            }
            continue;
        }

        if let Some(current) = entries.last_mut()
            && let Some((key, val)) = trimmed.split_once(':')
        {
            match key.trim().to_ascii_lowercase().as_str() {
                "soft blocked" => {
                    if let Some(b) = parse_yes_no(val) {
                        current.soft_blocked = b;
                    }
                }
                "hard blocked" => {
                    if let Some(b) = parse_yes_no(val) {
                        current.hard_blocked = b;
                    }
                }
                _ => {}
            }
        }
    }

    entries
}

/// Finds the primary Bluetooth `hci*` rfkill entry (preferring `hci0`, otherwise
/// the first `RfkillKind::Bluetooth` entry with a valid `hci*` adapter name).
/// Never returns a Wi-Fi (`phy0`) or non-`hci*` entry.
pub fn find_bluetooth_rfkill(entries: &[RfkillEntry]) -> Option<&RfkillEntry> {
    entries
        .iter()
        .find(|e| e.kind == RfkillKind::Bluetooth && e.name == DEFAULT_ADAPTER)
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.kind == RfkillKind::Bluetooth && is_valid_hci_adapter(&e.name))
        })
}

/// Merges Bluetooth-only rfkill state into [`BluetoothAdapterState`], strictly
/// ignoring Wi-Fi (`phy0`) and other radio entries.
pub fn apply_bluetooth_rfkill(state: &mut BluetoothAdapterState, entries: &[RfkillEntry]) {
    if let Some(bt) = find_bluetooth_rfkill(entries) {
        state.soft_blocked = bt.soft_blocked;
        state.hard_blocked = bt.hard_blocked;
        if state.is_blocked() {
            state.powered = false;
            state.discovering = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Safe ArgvCommand builders & SSH-Safe Radio Guard
// ---------------------------------------------------------------------------

/// Verifies that an [`ArgvCommand`] obeys the SSH-safe Bluetooth radio guard:
/// - Only allowlisted non-shell binaries (`bluetoothctl`, `rfkill`).
/// - `rfkill` commands may ONLY target `"bluetooth"` or a numeric index explicitly
///   classified as [`RfkillKind::Bluetooth`] in `rfkill_entries` — NEVER `"all"`,
///   `"wifi"`, `"wlan"`, `phy0`, or an unknown index.
/// - `bluetoothctl` commands must not contain control characters and any device-targeted
///   verb must carry a strictly validated MAC address.
pub fn validate_safe_radio_command(
    cmd: &ArgvCommand,
    rfkill_entries: &[RfkillEntry],
) -> Result<(), BluezError> {
    if cmd.args.iter().any(|a| a.chars().any(char::is_control)) {
        return Err(BluezError::UnsafeRadioCommand(
            "control characters are forbidden in argv".into(),
        ));
    }

    match cmd.program.as_str() {
        "rfkill" => {
            if cmd.args.len() == 1 && cmd.args[0] == "list" {
                return Ok(());
            }
            if cmd.args.len() != 2 {
                return Err(BluezError::UnsafeRadioCommand(format!(
                    "unexpected rfkill argument count: {:?}",
                    cmd.args
                )));
            }
            let action = cmd.args[0].as_str();
            if action != "block" && action != "unblock" {
                return Err(BluezError::UnsafeRadioCommand(format!(
                    "unsupported rfkill action: {action:?}"
                )));
            }
            let target = cmd.args[1].as_str();
            if target.eq_ignore_ascii_case("bluetooth") {
                return Ok(());
            }
            if let Ok(index) = target.parse::<u32>() {
                if let Some(entry) = rfkill_entries.iter().find(|e| e.index == index) {
                    if entry.kind == RfkillKind::Bluetooth && is_valid_hci_adapter(&entry.name) {
                        return Ok(());
                    }
                    return Err(BluezError::UnsafeRfkillTarget(format!(
                        "{index} ({}: {})",
                        entry.name, entry.raw_type
                    )));
                }
                return Err(BluezError::UnsafeRfkillTarget(format!(
                    "unverified rfkill index {index}"
                )));
            }
            Err(BluezError::UnsafeRfkillTarget(target.to_owned()))
        }
        "bluetoothctl" => {
            let Some(verb) = cmd.args.first().map(String::as_str) else {
                return Err(BluezError::UnsafeRadioCommand("empty bluetoothctl argv".into()));
            };
            match verb {
                "pair" | "connect" | "disconnect" | "remove" | "info" | "trust" | "untrust" => {
                    if cmd.args.len() != 2 || !is_valid_mac(&cmd.args[1]) {
                        return Err(BluezError::UnsafeRadioCommand(format!(
                            "bluetoothctl {verb} requires a single valid MAC address"
                        )));
                    }
                    Ok(())
                }
                "power" | "scan" => {
                    if cmd.args.len() != 2
                        || (cmd.args[1] != "on" && cmd.args[1] != "off")
                    {
                        return Err(BluezError::UnsafeRadioCommand(format!(
                            "bluetoothctl {verb} requires 'on' or 'off'"
                        )));
                    }
                    Ok(())
                }
                "devices" => {
                    if cmd.args.len() == 1
                        || (cmd.args.len() == 2
                            && matches!(
                                cmd.args[1].as_str(),
                                "Paired" | "Bonded" | "Trusted" | "Connected"
                            ))
                    {
                        Ok(())
                    } else {
                        Err(BluezError::UnsafeRadioCommand(format!(
                            "disallowed bluetoothctl devices arguments: {:?}",
                            cmd.args
                        )))
                    }
                }
                "show" => {
                    if cmd.args.len() == 1 || (cmd.args.len() == 2 && is_valid_mac(&cmd.args[1])) {
                        Ok(())
                    } else {
                        Err(BluezError::UnsafeRadioCommand(format!(
                            "disallowed bluetoothctl show arguments: {:?}",
                            cmd.args
                        )))
                    }
                }
                other => Err(BluezError::UnsafeRadioCommand(format!(
                    "disallowed bluetoothctl subcommand: {other:?}"
                ))),
            }
        }
        other => Err(BluezError::UnsafeRadioCommand(format!(
            "disallowed program {other:?} (only 'bluetoothctl' and 'rfkill' are permitted)"
        ))),
    }
}

/// Builds a safe `bluetoothctl pair <MAC>` command.
pub fn build_pair_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["pair", mac.as_str()]))
}

/// Builds a safe `bluetoothctl connect <MAC>` command.
pub fn build_connect_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["connect", mac.as_str()]))
}

/// Builds a safe `bluetoothctl disconnect <MAC>` command.
pub fn build_disconnect_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["disconnect", mac.as_str()]))
}

/// Builds a safe `bluetoothctl remove <MAC>` (forget device) command.
pub fn build_remove_forget_cmd(mac: &str) -> Result<ArgvCommand, BluezError> {
    let mac = normalize_mac(mac)?;
    Ok(ArgvCommand::new("bluetoothctl", ["remove", mac.as_str()]))
}

/// Builds a safe `bluetoothctl scan on` command.
pub fn build_scan_on_cmd() -> ArgvCommand {
    ArgvCommand::new("bluetoothctl", ["scan", "on"])
}

/// Builds a safe `bluetoothctl scan off` command.
pub fn build_scan_off_cmd() -> ArgvCommand {
    ArgvCommand::new("bluetoothctl", ["scan", "off"])
}

/// Builds an SSH-safe `rfkill block/unblock` command strictly scoped to Bluetooth.
///
/// If `bt_entry` is provided, it MUST have `kind == RfkillKind::Bluetooth` (Wi-Fi /
/// `phy0` entries are unconditionally rejected), and unblocking a hard-blocked
/// adapter returns [`BluezError::HardBlocked`].
/// If `bt_entry` is `None`, emits `rfkill <action> bluetooth` (never `wifi` or `all`).
pub fn build_rfkill_bluetooth_cmd(
    block: bool,
    bt_entry: Option<&RfkillEntry>,
) -> Result<ArgvCommand, BluezError> {
    let action = if block { "block" } else { "unblock" };
    let target = match bt_entry {
        Some(entry) => {
            if entry.kind != RfkillKind::Bluetooth || !is_valid_hci_adapter(&entry.name) {
                return Err(BluezError::UnsafeRfkillTarget(format!(
                    "{} ({}: {})",
                    entry.index, entry.name, entry.raw_type
                )));
            }
            if !block && entry.hard_blocked {
                return Err(BluezError::HardBlocked);
            }
            entry.index.to_string()
        }
        None => "bluetooth".to_owned(),
    };

    let cmd = ArgvCommand::new("rfkill", [action, target.as_str()]);
    let check_slice: &[RfkillEntry] = match bt_entry {
        Some(e) => std::slice::from_ref(e),
        None => &[],
    };
    validate_safe_radio_command(&cmd, check_slice)?;
    Ok(cmd)
}

/// Builds the ordered argv command sequence to power the Bluetooth adapter on or off.
///
/// - When `enable == true`:
///   - Rejects with [`BluezError::HardBlocked`] if Bluetooth is hard-blocked.
///   - Prepends a Bluetooth-only `rfkill unblock` step if Bluetooth is soft-blocked.
///   - Appends `bluetoothctl power on`.
/// - When `enable == false`:
///   - Emits `bluetoothctl power off` (never touching Wi-Fi / `rfkill1`).
///
/// Every emitted command is verified by [`validate_safe_radio_command`].
pub fn build_set_adapter_power_cmds(
    enable: bool,
    rfkill_entries: &[RfkillEntry],
) -> Result<Vec<ArgvCommand>, BluezError> {
    let mut cmds = Vec::new();
    let bt_entry = find_bluetooth_rfkill(rfkill_entries);

    if enable {
        if let Some(entry) = bt_entry {
            if entry.hard_blocked {
                return Err(BluezError::HardBlocked);
            }
            if entry.soft_blocked {
                cmds.push(build_rfkill_bluetooth_cmd(false, Some(entry))?);
            }
        }
        cmds.push(ArgvCommand::new("bluetoothctl", ["power", "on"]));
    } else {
        cmds.push(ArgvCommand::new("bluetoothctl", ["power", "off"]));
    }

    for cmd in &cmds {
        validate_safe_radio_command(cmd, rfkill_entries)?;
    }
    Ok(cmds)
}

/// Outcome parsed from `bluetoothctl connect <MAC>` stdout/stderr.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BluetoothConnectOutcome {
    Connected,
    AlreadyConnected,
    InProgress,
    Timeout,
    DeviceNotFound,
    AdapterUnavailable,
    Failed,
}

impl BluetoothConnectOutcome {
    /// Returns `true` when the device is connected after the command completes.
    pub const fn is_connected(self) -> bool {
        matches!(self, Self::Connected | Self::AlreadyConnected)
    }
}

/// Parses read-only stdout/stderr of `bluetoothctl connect <MAC>` into a
/// structured [`BluetoothConnectOutcome`] for reconnect state machines.
pub fn parse_bluetoothctl_connect_output(output: &str) -> BluetoothConnectOutcome {
    let cleaned = strip_ansi_escapes(output).to_ascii_lowercase();
    if cleaned.contains("connection successful") {
        BluetoothConnectOutcome::Connected
    } else if cleaned.contains("already connected") || cleaned.contains("alreadyconnected") {
        BluetoothConnectOutcome::AlreadyConnected
    } else if cleaned.contains("in progress") || cleaned.contains("inprogress") {
        BluetoothConnectOutcome::InProgress
    } else if cleaned.contains("no default controller") || cleaned.contains("error.notready") {
        BluetoothConnectOutcome::AdapterUnavailable
    } else if cleaned.contains("not available") || cleaned.contains("does not exist") {
        BluetoothConnectOutcome::DeviceNotFound
    } else if cleaned.contains("timeout")
        || cleaned.contains("timed out")
        || cleaned.contains("page-timeout")
    {
        BluetoothConnectOutcome::Timeout
    } else {
        BluetoothConnectOutcome::Failed
    }
}

/// Builds a validated SSH-safe reconnect sequence (`[trust <MAC>,] connect <MAC>`).
pub fn build_reconnect_cmds(mac: &str, trust_first: bool) -> Result<Vec<ArgvCommand>, BluezError> {
    let normalized = normalize_mac(mac)?;
    let mut cmds = Vec::with_capacity(if trust_first { 2 } else { 1 });
    if trust_first {
        cmds.push(ArgvCommand::new("bluetoothctl", ["trust", normalized.as_str()]));
    }
    cmds.push(ArgvCommand::new("bluetoothctl", ["connect", normalized.as_str()]));
    for cmd in &cmds {
        validate_safe_radio_command(cmd, &[])?;
    }
    Ok(cmds)
}

/// Selects paired, currently disconnected devices eligible for auto-reconnect,
/// ordered with trusted devices first and then by Game Mode priority.
pub fn select_reconnect_candidates(devices: &[BluetoothDeviceInfo]) -> Vec<&BluetoothDeviceInfo> {
    let mut candidates: Vec<&BluetoothDeviceInfo> = devices
        .iter()
        .filter(|d| d.paired && !d.connected && is_valid_mac(&d.mac))
        .collect();
    candidates.sort_by(|a, b| {
        b.trusted
            .cmp(&a.trusted)
            .then_with(|| cmp_devices_for_game_mode(a, b))
    });
    candidates
}

// ---------------------------------------------------------------------------
// Game Mode sorting
// ---------------------------------------------------------------------------

fn device_sort_tier(dev: &BluetoothDeviceInfo) -> u8 {
    if dev.connected {
        0
    } else if dev.paired {
        1
    } else {
        2
    }
}

/// Compares two Bluetooth devices in Game Mode priority order:
/// 1. Connected devices first
/// 2. Paired (not connected) devices second
/// 3. Discoverable / unpaired devices third
/// 4. Within the same tier: strongest RSSI first (`Some(-45)` before `Some(-80)` before `None`)
/// 5. Deterministic tie-breaker: case-insensitive `name`, then `mac`.
pub fn cmp_devices_for_game_mode(a: &BluetoothDeviceInfo, b: &BluetoothDeviceInfo) -> Ordering {
    device_sort_tier(a)
        .cmp(&device_sort_tier(b))
        .then_with(|| b.rssi.cmp(&a.rssi))
        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        .then_with(|| a.mac.cmp(&b.mac))
}

/// Sorts Bluetooth devices in-place for Game Mode UI display.
pub fn sort_devices_for_game_mode(devices: &mut [BluetoothDeviceInfo]) {
    devices.sort_by(cmp_devices_for_game_mode);
}

// ---------------------------------------------------------------------------
// zh-CN / en display helpers
// ---------------------------------------------------------------------------

/// Returns `true` when the active Aurora UI language is Simplified Chinese (`zh-CN`).
pub fn is_zh_cn() -> bool {
    i18n::language() == i18n::Lang::SimplifiedChinese
}

/// Localized label for a [`BluetoothDeviceKind`] (`zh-CN` or `en`).
pub fn device_kind_label(kind: BluetoothDeviceKind, zh_cn: bool) -> &'static str {
    match (kind, zh_cn) {
        (BluetoothDeviceKind::Gamepad, true) => "手柄",
        (BluetoothDeviceKind::Gamepad, false) => "Gamepad",
        (BluetoothDeviceKind::AudioHeadphones, true) => "耳机",
        (BluetoothDeviceKind::AudioHeadphones, false) => "Headphones",
        (BluetoothDeviceKind::AudioSpeaker, true) => "扬声器",
        (BluetoothDeviceKind::AudioSpeaker, false) => "Speaker",
        (BluetoothDeviceKind::Keyboard, true) => "键盘",
        (BluetoothDeviceKind::Keyboard, false) => "Keyboard",
        (BluetoothDeviceKind::Mouse, true) => "鼠标",
        (BluetoothDeviceKind::Mouse, false) => "Mouse",
        (BluetoothDeviceKind::Phone, true) => "手机",
        (BluetoothDeviceKind::Phone, false) => "Phone",
        (BluetoothDeviceKind::Other, true) => "其他设备",
        (BluetoothDeviceKind::Other, false) => "Other Device",
    }
}

/// Localized connection/pairing state label for a device (`zh-CN` or `en`).
pub fn device_status_label(dev: &BluetoothDeviceInfo, zh_cn: bool) -> &'static str {
    if dev.connected {
        if zh_cn { "已连接" } else { "Connected" }
    } else if dev.paired {
        if zh_cn { "已配对" } else { "Paired" }
    } else if zh_cn {
        "可发现"
    } else {
        "Available"
    }
}

/// Localized status label for [`BluetoothAdapterState`] (`zh-CN` or `en`).
pub fn adapter_status_label(state: &BluetoothAdapterState, zh_cn: bool) -> &'static str {
    if state.hard_blocked {
        if zh_cn { "硬件开关已关闭" } else { "Hardware Switch Off" }
    } else if state.soft_blocked {
        if zh_cn { "蓝牙已软禁用" } else { "Bluetooth Soft Blocked" }
    } else if !state.powered {
        if zh_cn { "已关闭" } else { "Off" }
    } else if state.discovering {
        if zh_cn { "正在扫描..." } else { "Scanning..." }
    } else if zh_cn {
        "已开启"
    } else {
        "On"
    }
}

/// Localized signal strength description from RSSI in dBm (`zh-CN` or `en`).
pub fn signal_strength_label(rssi: Option<i16>, zh_cn: bool) -> Option<&'static str> {
    let dbm = rssi?;
    let label = if dbm >= -55 {
        if zh_cn { "信号极佳" } else { "Excellent" }
    } else if dbm >= -70 {
        if zh_cn { "信号良好" } else { "Good" }
    } else if dbm >= -85 {
        if zh_cn { "信号一般" } else { "Fair" }
    } else if zh_cn {
        "信号较弱"
    } else {
        "Weak"
    };
    Some(label)
}

/// Localized battery badge text (`zh-CN` or `en`), or `None` if battery is unavailable.
pub fn battery_badge(battery_pct: Option<u8>, zh_cn: bool) -> Option<String> {
    let pct = battery_pct?.min(100);
    if zh_cn {
        Some(format!("电量 {pct}%"))
    } else {
        Some(format!("Battery {pct}%"))
    }
}

/// Builds a concise single-line Game Mode subtitle for a Bluetooth device.
pub fn device_summary_line(dev: &BluetoothDeviceInfo, zh_cn: bool) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    parts.push(device_kind_label(dev.kind, zh_cn).to_owned());
    parts.push(device_status_label(dev, zh_cn).to_owned());
    if let Some(bat) = battery_badge(dev.battery_pct, zh_cn) {
        parts.push(bat);
    }
    if let Some(sig) = signal_strength_label(dev.rssi, zh_cn) {
        parts.push(sig.to_owned());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn odin3_rfkill_entries(bt_soft: bool, bt_hard: bool, wifi_soft: bool) -> Vec<RfkillEntry> {
        vec![
            RfkillEntry {
                index: 0,
                name: "hci0".into(),
                raw_type: "Bluetooth".into(),
                kind: RfkillKind::Bluetooth,
                soft_blocked: bt_soft,
                hard_blocked: bt_hard,
            },
            RfkillEntry {
                index: 1,
                name: "phy0".into(),
                raw_type: "Wireless LAN".into(),
                kind: RfkillKind::Wifi,
                soft_blocked: wifi_soft,
                hard_blocked: false,
            },
        ]
    }

    #[test]
    fn mac_validation_accepts_valid_and_rejects_malformed_or_injection() {
        assert!(is_valid_mac("AA:BB:CC:DD:EE:FF"));
        assert!(is_valid_mac("00:11:22:33:44:55"));
        assert!(is_valid_mac("a1:b2:c3:d4:e5:f6"));

        let invalid_cases = [
            "",
            "AA:BB:CC:DD:EE",
            "AA:BB:CC:DD:EE:FF:00",
            "AA-BB-CC-DD-EE-FF",
            "AABBCCDDEEFF",
            "GG:BB:CC:DD:EE:FF",
            " AA:BB:CC:DD:EE:FF",
            "AA:BB:CC:DD:EE:FF ",
            "AA:BB:CC:DD:EE:FF\n",
            "AA:BB:CC:DD:EE:FF; rm -rf /",
            "$(whoami)",
            "../../etc/passwd",
            "AA:BB:CC:DD:EE:F\0",
        ];
        for bad in invalid_cases {
            assert!(!is_valid_mac(bad), "expected invalid MAC: {bad:?}");
            assert_eq!(mac_to_bluez_object_path(bad), None);
        }
    }

    #[test]
    fn mac_to_bluez_object_path_formats_and_validates_adapter() {
        assert_eq!(
            mac_to_bluez_object_path("aa:bb:cc:dd:ee:ff").as_deref(),
            Some("/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF")
        );
        assert_eq!(
            mac_to_bluez_object_path_on("hci1", "1c:a0:b8:12:34:56"),
            Ok("/org/bluez/hci1/dev_1C_A0_B8_12_34_56".to_owned())
        );
        assert!(matches!(
            mac_to_bluez_object_path_on("phy0", "AA:BB:CC:DD:EE:FF"),
            Err(BluezError::InvalidAdapter(_))
        ));
        assert!(matches!(
            mac_to_bluez_object_path_on("../hci0", "AA:BB:CC:DD:EE:FF"),
            Err(BluezError::InvalidAdapter(_))
        ));
    }

    #[test]
    fn parse_bluetoothctl_devices_handles_ansi_duplicates_and_garbage() {
        let sample = "\
\x1b[0;94mDevice\x1b[0m 1c:a0:b8:12:34:56 DualSense Wireless Controller
Device AA:BB:CC:DD:EE:FF
Device AA:BB:CC:DD:EE:FF Sony WH-1000XM5
Device NOT_A_MAC Bad Device
Some unrelated banner line
Device 1C:A0:B8:12:34:56 DualSense Duplicate
";
        let list = parse_bluetoothctl_devices(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].mac, "1C:A0:B8:12:34:56");
        assert_eq!(list[0].name, "DualSense Wireless Controller");
        assert_eq!(list[1].mac, "AA:BB:CC:DD:EE:FF");
        assert_eq!(list[1].name, "Sony WH-1000XM5");
    }

    #[test]
    fn parse_bluetoothctl_info_extracts_all_fields() {
        let sample = "\
Device 1c:a0:b8:12:34:56 (public)
\tName: DualSense Wireless Controller
\tAlias: DualSense
\tClass: 0x00002508
\tIcon: input-gaming
\tPaired: yes
\tBonded: yes
\tTrusted: yes
\tBlocked: no
\tConnected: yes
\tRSSI: 0xffffffc6 (-58)
\tBattery Percentage: 0x55 (85)
";
        let dev = parse_bluetoothctl_info(sample).expect("should parse valid info");
        assert_eq!(dev.mac, "1C:A0:B8:12:34:56");
        assert_eq!(dev.name, "DualSense Wireless Controller");
        assert_eq!(dev.kind, BluetoothDeviceKind::Gamepad);
        assert!(dev.paired);
        assert!(dev.connected);
        assert!(dev.trusted);
        assert_eq!(dev.rssi, Some(-58));
        assert_eq!(dev.battery_pct, Some(85));
    }

    #[test]
    fn parse_bluetoothctl_info_class_and_alias_fallbacks() {
        // No Name and no Icon -> falls back to Alias and Class (Audio Headphones: major 0x04, minor 0x06 -> 0x00240418)
        let headphones = "\
Device 11:22:33:44:55:66 (public)
\tAlias: Studio Buds
\tClass: 0x00240418
\tPaired: yes
\tConnected: no
\tTrusted: no
\tRSSI: -67
\tBattery Percentage: 0x64 (100)
";
        let dev = parse_bluetoothctl_info(headphones).expect("should parse headphones");
        assert_eq!(dev.name, "Studio Buds");
        assert_eq!(dev.kind, BluetoothDeviceKind::AudioHeadphones);
        assert_eq!(dev.rssi, Some(-67));
        assert_eq!(dev.battery_pct, Some(100));

        // Keyboard via Class (major 0x05, minor 0x10 -> 0x00002540)
        assert_eq!(kind_from_device_class(0x00002540), BluetoothDeviceKind::Keyboard);
        // Mouse via Class (major 0x05, minor 0x20 -> 0x00002580)
        assert_eq!(kind_from_device_class(0x00002580), BluetoothDeviceKind::Mouse);
        // Speaker via Class (major 0x04, minor 0x05 -> 0x00240414)
        assert_eq!(kind_from_device_class(0x00240414), BluetoothDeviceKind::AudioSpeaker);
        // Phone via Class (major 0x02 -> 0x005A020C)
        assert_eq!(kind_from_device_class(0x005A020C), BluetoothDeviceKind::Phone);

        // Missing header returns None
        assert_eq!(parse_bluetoothctl_info("Device 99:ZZ:00:11:22:33 not available"), None);
    }

    #[test]
    fn parse_bluetoothctl_show_extracts_adapter_flags() {
        let sample = "\
Controller AA:BB:CC:DD:EE:FF (public)
\tName: odin3
\tPowered: yes
\tDiscoverable: no
\tDiscovering: yes
";
        let state = parse_bluetoothctl_show(sample).expect("should parse controller show");
        assert!(state.powered);
        assert!(state.discovering);
        assert!(!state.soft_blocked);
        assert!(!state.hard_blocked);
        assert!(state.is_usable());
        assert_eq!(parse_bluetoothctl_show("No default controller available"), None);
    }

    #[test]
    fn parse_rfkill_list_distinguishes_hci0_and_phy0() {
        let sample = "\
0: hci0: Bluetooth
\tSoft blocked: yes
\tHard blocked: no
1: phy0: Wireless LAN
\tSoft blocked: no
\tHard blocked: no
";
        let entries = parse_rfkill_list(sample);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].index, 0);
        assert_eq!(entries[0].name, "hci0");
        assert_eq!(entries[0].kind, RfkillKind::Bluetooth);
        assert!(entries[0].soft_blocked);
        assert!(!entries[0].hard_blocked);

        assert_eq!(entries[1].index, 1);
        assert_eq!(entries[1].name, "phy0");
        assert_eq!(entries[1].kind, RfkillKind::Wifi);
        assert!(!entries[1].soft_blocked);

        // Wi-Fi being blocked must NEVER mark Bluetooth adapter as blocked.
        let wifi_blocked = odin3_rfkill_entries(false, false, true);
        let mut adapter = BluetoothAdapterState {
            powered: true,
            discovering: false,
            soft_blocked: false,
            hard_blocked: false,
        };
        apply_bluetooth_rfkill(&mut adapter, &wifi_blocked);
        assert!(adapter.is_usable());
        assert!(!adapter.soft_blocked);
    }

    #[test]
    fn argv_builders_and_ssh_safe_radio_guard() {
        let pair = build_pair_cmd("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(pair.program, "bluetoothctl");
        assert_eq!(pair.args, vec!["pair", "AA:BB:CC:DD:EE:FF"]);

        assert_eq!(
            build_connect_cmd("AA:BB:CC:DD:EE:FF").unwrap().args,
            vec!["connect", "AA:BB:CC:DD:EE:FF"]
        );
        assert_eq!(
            build_disconnect_cmd("AA:BB:CC:DD:EE:FF").unwrap().args,
            vec!["disconnect", "AA:BB:CC:DD:EE:FF"]
        );
        assert_eq!(
            build_remove_forget_cmd("AA:BB:CC:DD:EE:FF").unwrap().args,
            vec!["remove", "AA:BB:CC:DD:EE:FF"]
        );
        assert_eq!(build_scan_on_cmd().args, vec!["scan", "on"]);
        assert_eq!(build_scan_off_cmd().args, vec!["scan", "off"]);
        assert!(build_pair_cmd("AA:BB:CC:DD:EE:FF; rfkill block all").is_err());

        // Soft-blocked hci0: enabling power unblocks ONLY index 0 (hci0), then powers on.
        let entries_soft = odin3_rfkill_entries(true, false, false);
        let on_cmds = build_set_adapter_power_cmds(true, &entries_soft).unwrap();
        assert_eq!(
            on_cmds,
            vec![
                ArgvCommand::new("rfkill", ["unblock", "0"]),
                ArgvCommand::new("bluetoothctl", ["power", "on"]),
            ]
        );

        // Hard-blocked hci0: returns HardBlocked error instead of futile commands.
        let entries_hard = odin3_rfkill_entries(false, true, false);
        assert_eq!(
            build_set_adapter_power_cmds(true, &entries_hard),
            Err(BluezError::HardBlocked)
        );

        // Disabling Bluetooth only runs bluetoothctl power off (never touches Wi-Fi).
        let off_cmds = build_set_adapter_power_cmds(false, &entries_soft).unwrap();
        assert_eq!(off_cmds, vec![ArgvCommand::new("bluetoothctl", ["power", "off"])]);

        // Directly targeting phy0 (Wi-Fi) is unconditionally rejected.
        let wifi_entry = &entries_soft[1];
        assert!(matches!(
            build_rfkill_bluetooth_cmd(true, Some(wifi_entry)),
            Err(BluezError::UnsafeRfkillTarget(_))
        ));

        // Guard rejects all dangerous rfkill / shell / network commands.
        let forbidden = [
            ArgvCommand::new("rfkill", ["block", "all"]),
            ArgvCommand::new("rfkill", ["unblock", "all"]),
            ArgvCommand::new("rfkill", ["block", "wifi"]),
            ArgvCommand::new("rfkill", ["unblock", "wlan"]),
            ArgvCommand::new("rfkill", ["block", "1"]), // phy0 Wi-Fi
            ArgvCommand::new("rfkill", ["unblock", "99"]), // unverified index
            ArgvCommand::new("sh", ["-c", "rfkill block all"]),
            ArgvCommand::new("nmcli", ["radio", "wifi", "off"]),
        ];
        for bad in &forbidden {
            assert!(
                validate_safe_radio_command(bad, &entries_soft).is_err(),
                "guard must reject: {bad:?}"
            );
        }

        // Guard permits Bluetooth-only rfkill commands.
        assert!(
            validate_safe_radio_command(
                &ArgvCommand::new("rfkill", ["unblock", "bluetooth"]),
                &entries_soft
            )
            .is_ok()
        );
        assert!(
            validate_safe_radio_command(
                &ArgvCommand::new("rfkill", ["unblock", "0"]),
                &entries_soft
            )
            .is_ok()
        );
    }

    #[test]
    fn game_mode_sorting_orders_connected_then_paired_then_strongest_rssi() {
        let mk = |mac: &str, name: &str, paired: bool, connected: bool, rssi: Option<i16>| {
            BluetoothDeviceInfo {
                mac: mac.into(),
                name: name.into(),
                kind: BluetoothDeviceKind::Other,
                paired,
                connected,
                trusted: paired,
                rssi,
                battery_pct: None,
            }
        };

        let mut list = vec![
            mk("00:00:00:00:00:01", "Disc Weak", false, false, Some(-88)),
            mk("00:00:00:00:00:02", "Disc None", false, false, None),
            mk("00:00:00:00:00:03", "Disc Strong", false, false, Some(-45)),
            mk("00:00:00:00:00:04", "Paired Weak", true, false, Some(-75)),
            mk("00:00:00:00:00:05", "Paired Strong", true, false, Some(-52)),
            mk("00:00:00:00:00:06", "Connected B", true, true, Some(-60)),
            mk("00:00:00:00:00:07", "Connected A", true, true, Some(-40)),
        ];

        sort_devices_for_game_mode(&mut list);
        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Connected A",
                "Connected B",
                "Paired Strong",
                "Paired Weak",
                "Disc Strong",
                "Disc Weak",
                "Disc None",
            ]
        );
    }

    #[test]
    fn display_helpers_render_zh_cn_and_en() {
        assert_eq!(device_kind_label(BluetoothDeviceKind::Gamepad, true), "手柄");
        assert_eq!(device_kind_label(BluetoothDeviceKind::Gamepad, false), "Gamepad");
        assert_eq!(device_kind_label(BluetoothDeviceKind::AudioHeadphones, true), "耳机");
        assert_eq!(device_kind_label(BluetoothDeviceKind::AudioSpeaker, false), "Speaker");

        let dev = BluetoothDeviceInfo {
            mac: "1C:A0:B8:12:34:56".into(),
            name: "DualSense".into(),
            kind: BluetoothDeviceKind::Gamepad,
            paired: true,
            connected: true,
            trusted: true,
            rssi: Some(-50),
            battery_pct: Some(85),
        };
        assert_eq!(
            device_summary_line(&dev, true),
            "手柄 · 已连接 · 电量 85% · 信号极佳"
        );
        assert_eq!(
            device_summary_line(&dev, false),
            "Gamepad · Connected · Battery 85% · Excellent"
        );

        let hard = BluetoothAdapterState {
            powered: false,
            discovering: false,
            soft_blocked: false,
            hard_blocked: true,
        };
        assert_eq!(adapter_status_label(&hard, true), "硬件开关已关闭");
        assert_eq!(adapter_status_label(&hard, false), "Hardware Switch Off");

        let scanning = BluetoothAdapterState {
            powered: true,
            discovering: true,
            soft_blocked: false,
            hard_blocked: false,
        };
        assert_eq!(adapter_status_label(&scanning, true), "正在扫描...");
        assert_eq!(adapter_status_label(&scanning, false), "Scanning...");
    }

    #[test]
    fn discovery_parses_new_events_and_ignores_del_and_chg_noise() {
        let sample = "\
[NEW] Device 1c:a0:b8:12:34:56 DualSense Edge
[CHG] Device 1c:a0:b8:12:34:56 RSSI: -52
[DEL] Device AA:BB:CC:DD:EE:FF Removed Headset
[bluetooth]# Device 22:33:44:55:66:77 8BitDo Pro 2
";
        let list = parse_bluetoothctl_devices(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].mac, "1C:A0:B8:12:34:56");
        assert_eq!(list[0].name, "DualSense Edge");
        assert_eq!(list[1].mac, "22:33:44:55:66:77");
        assert_eq!(list[1].name, "8BitDo Pro 2");
    }

    #[test]
    fn battery_percent_and_rssi_dbm_variants_parse_safely() {
        let sample = "\
Device 1c:a0:b8:12:34:56 (public)
\tName: Pro Controller
\tPaired: yes
\tConnected: yes
\tRSSI: 0xffffffc6 (-58 dBm)
\tBattery Percentage: 0x55 (85%)
";
        let dev = parse_bluetoothctl_info(sample).expect("should parse % and dBm variants");
        assert_eq!(dev.rssi, Some(-58));
        assert_eq!(dev.battery_pct, Some(85));

        assert_eq!(parse_battery_pct_value("75%"), Some(75));
        assert_eq!(parse_battery_pct_value("101%"), None);
        assert_eq!(parse_rssi_value("-62 dBm"), Some(-62));
    }

    #[test]
    fn hci_only_guard_rejects_non_hci_bluetooth_rfkill_and_bad_bluetoothctl_args() {
        let non_hci_bt = RfkillEntry {
            index: 2,
            name: "tpacpi_bluetooth_sw".into(),
            raw_type: "Bluetooth".into(),
            kind: RfkillKind::Bluetooth,
            soft_blocked: true,
            hard_blocked: false,
        };
        // Non-hci* entry is never selected or targeted by index.
        assert_eq!(find_bluetooth_rfkill(std::slice::from_ref(&non_hci_bt)), None);
        assert!(matches!(
            build_rfkill_bluetooth_cmd(false, Some(&non_hci_bt)),
            Err(BluezError::UnsafeRfkillTarget(_))
        ));
        assert!(matches!(
            validate_safe_radio_command(
                &ArgvCommand::new("rfkill", ["unblock", "2"]),
                std::slice::from_ref(&non_hci_bt)
            ),
            Err(BluezError::UnsafeRfkillTarget(_))
        ));

        // bluetoothctl devices/show allowlisted arguments only.
        assert!(validate_safe_radio_command(&ArgvCommand::new("bluetoothctl", ["devices", "Paired"]), &[]).is_ok());
        assert!(validate_safe_radio_command(&ArgvCommand::new("bluetoothctl", ["devices", "--evil"]), &[]).is_err());
        assert!(validate_safe_radio_command(&ArgvCommand::new("bluetoothctl", ["show", "AA:BB:CC:DD:EE:FF"]), &[]).is_ok());
        assert!(validate_safe_radio_command(&ArgvCommand::new("bluetoothctl", ["show", "--all"]), &[]).is_err());
    }

    #[test]
    fn reconnect_output_parsing_commands_and_candidate_selection() {
        assert_eq!(
            parse_bluetoothctl_connect_output("Attempting to connect to AA:BB:CC:DD:EE:FF\nConnection successful\n"),
            BluetoothConnectOutcome::Connected
        );
        assert!(BluetoothConnectOutcome::Connected.is_connected());
        assert!(BluetoothConnectOutcome::AlreadyConnected.is_connected());
        assert_eq!(
            parse_bluetoothctl_connect_output("Failed to connect: org.bluez.Error.AlreadyConnected"),
            BluetoothConnectOutcome::AlreadyConnected
        );
        assert_eq!(
            parse_bluetoothctl_connect_output("Failed to connect: org.bluez.Error.InProgress"),
            BluetoothConnectOutcome::InProgress
        );
        assert_eq!(
            parse_bluetoothctl_connect_output("Failed to connect: org.bluez.Error.Failed br-connection-page-timeout"),
            BluetoothConnectOutcome::Timeout
        );
        assert_eq!(
            parse_bluetoothctl_connect_output("Device AA:BB:CC:DD:EE:FF not available"),
            BluetoothConnectOutcome::DeviceNotFound
        );
        assert_eq!(
            parse_bluetoothctl_connect_output("No default controller available"),
            BluetoothConnectOutcome::AdapterUnavailable
        );

        let cmds = build_reconnect_cmds("1c:a0:b8:12:34:56", true).unwrap();
        assert_eq!(
            cmds,
            vec![
                ArgvCommand::new("bluetoothctl", ["trust", "1C:A0:B8:12:34:56"]),
                ArgvCommand::new("bluetoothctl", ["connect", "1C:A0:B8:12:34:56"]),
            ]
        );
        assert!(build_reconnect_cmds("not-a-mac", false).is_err());

        let devices = vec![
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:01".into(),
                name: "Already Connected".into(),
                kind: BluetoothDeviceKind::Gamepad,
                paired: true,
                connected: true,
                trusted: true,
                rssi: Some(-40),
                battery_pct: Some(90),
            },
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:02".into(),
                name: "Paired Untrusted".into(),
                kind: BluetoothDeviceKind::AudioHeadphones,
                paired: true,
                connected: false,
                trusted: false,
                rssi: Some(-55),
                battery_pct: None,
            },
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:03".into(),
                name: "Paired Trusted".into(),
                kind: BluetoothDeviceKind::Gamepad,
                paired: true,
                connected: false,
                trusted: true,
                rssi: Some(-70),
                battery_pct: None,
            },
            BluetoothDeviceInfo {
                mac: "00:00:00:00:00:04".into(),
                name: "Unpaired".into(),
                kind: BluetoothDeviceKind::Other,
                paired: false,
                connected: false,
                trusted: false,
                rssi: Some(-30),
                battery_pct: None,
            },
        ];
        let candidates = select_reconnect_candidates(&devices);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].mac, "00:00:00:00:00:03");
        assert_eq!(candidates[1].mac, "00:00:00:00:00:02");
    }
}
