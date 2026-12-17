//! Steam Game Mode real-hardware audio mixer, Bluetooth codec/mic model,
//! safe PipeWire/PulseAudio parsers, validated argv command builders, and
//! headphone-unplug speaker protection for Odin 3 ARM64 Linux.
//!
//! Pure data structures, read-only parsers, and validated command builders are
//! platform-independent so they compile and unit-test cleanly on both Linux
//! ARM64 and Windows CI without touching live host audio daemons.

#![allow(dead_code)]

use std::fmt;

use serde::{Deserialize, Serialize};

/// Hard upper bound for sink volume, source gain, and stream volume (150%).
pub const MAX_VOLUME_PCT: u8 = 150;
/// Minimum configurable safe volume ceiling in [`AudioUiPrefs`].
pub const MIN_SAFE_VOLUME_PCT: u8 = 50;
/// Maximum configurable safe volume ceiling in [`AudioUiPrefs`].
pub const MAX_SAFE_VOLUME_PCT: u8 = 150;
/// Default safe volume ceiling in [`AudioUiPrefs`].
pub const DEFAULT_SAFE_VOLUME_PCT: u8 = 100;
/// Maximum accepted length for a PipeWire/PulseAudio sink or source identifier.
const MAX_AUDIO_ID_LEN: usize = 256;

/// Hardware category of an audio output sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioDeviceKind {
    BuiltInSpeakers,
    WiredHeadphones,
    HdmiDisplayPort,
    BluetoothA2dp,
    BluetoothHandsfree,
    UsbAudio,
}

impl AudioDeviceKind {
    /// Localized display label (`zh_cn == true` for Simplified Chinese, `false` for English).
    pub const fn display_name(self, zh_cn: bool) -> &'static str {
        if zh_cn { self.label_zh_cn() } else { self.label_en() }
    }

    /// English display label for Steam Game Mode Audio UI.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::BuiltInSpeakers => "Built-in Speakers",
            Self::WiredHeadphones => "Wired Headphones",
            Self::HdmiDisplayPort => "HDMI / DisplayPort",
            Self::BluetoothA2dp => "Bluetooth Audio (A2DP)",
            Self::BluetoothHandsfree => "Bluetooth Headset (HFP/HSP)",
            Self::UsbAudio => "USB Audio",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label for Steam Game Mode Audio UI.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::BuiltInSpeakers => "内置扬声器",
            Self::WiredHeadphones => "有线耳机",
            Self::HdmiDisplayPort => "HDMI / DisplayPort 音频",
            Self::BluetoothA2dp => "蓝牙音频 (A2DP)",
            Self::BluetoothHandsfree => "蓝牙通话耳机 (HFP/HSP)",
            Self::UsbAudio => "USB 音频设备",
        }
    }

    /// Whether this output kind represents personal headphones/earbuds/headsets that
    /// should trigger speaker auto-mute when disconnected.
    pub const fn is_personal_headphone(self) -> bool {
        matches!(
            self,
            Self::WiredHeadphones | Self::BluetoothA2dp | Self::BluetoothHandsfree
        )
    }
}

/// Active Bluetooth audio codec negotiated by PipeWire / BlueZ5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BluetoothAudioCodec {
    Sbc,
    Aac,
    AptX,
    AptXAdaptive,
    Ldac,
    Unknown,
}

impl BluetoothAudioCodec {
    /// Parse a PipeWire / BlueZ5 codec token (e.g. `"ldac"`, `"aptx_adaptive"`, `"sbc_xq"`).
    pub fn from_token(raw: &str) -> Self {
        let normalized: String = raw
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .chars()
            .map(|c| {
                if c == '-' || c == ' ' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();

        if normalized.is_empty() {
            return Self::Unknown;
        }
        if normalized.contains("ldac") {
            Self::Ldac
        } else if normalized.contains("aptx_adaptive") || normalized.contains("aptxadaptive") {
            Self::AptXAdaptive
        } else if normalized.contains("aptx") {
            Self::AptX
        } else if normalized.contains("aac") {
            Self::Aac
        } else if normalized.contains("sbc") {
            Self::Sbc
        } else {
            Self::Unknown
        }
    }

    /// Localized display label (`zh_cn == true` for Simplified Chinese, `false` for English).
    pub const fn display_name(self, zh_cn: bool) -> &'static str {
        if zh_cn { self.label_zh_cn() } else { self.label_en() }
    }

    /// English display label for Bluetooth codec badges.
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Sbc => "SBC",
            Self::Aac => "AAC",
            Self::AptX => "aptX",
            Self::AptXAdaptive => "aptX Adaptive",
            Self::Ldac => "LDAC",
            Self::Unknown => "Unknown Codec",
        }
    }

    /// Simplified Chinese (`zh-CN`) display label for Bluetooth codec badges.
    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Sbc => "SBC (标准蓝牙编码)",
            Self::Aac => "AAC (高清蓝牙编码)",
            Self::AptX => "aptX (低延迟编码)",
            Self::AptXAdaptive => "aptX Adaptive (自适应编码)",
            Self::Ldac => "LDAC (高解析编码)",
            Self::Unknown => "未知蓝牙编码",
        }
    }
}

/// Output sink exposed in Settings -> Audio and the Quick Access Menu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOutputDevice {
    pub id: String,
    pub friendly_name: String,
    pub device_kind: AudioDeviceKind,
    /// Output volume percentage, clamped to `0..=150`.
    pub volume_pct: u8,
    pub muted: bool,
    pub is_default: bool,
    pub bluetooth_codec: Option<BluetoothAudioCodec>,
}

/// Input microphone / capture source exposed in Settings -> Audio and QAM.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInputDevice {
    pub id: String,
    pub friendly_name: String,
    /// Input gain percentage, clamped to `0..=150`.
    pub gain_pct: u8,
    pub muted: bool,
    pub is_default: bool,
}

/// Per-application playback stream (`pactl list sink-inputs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppAudioStream {
    pub stream_id: String,
    pub app_name: String,
    pub binary_name: String,
    pub app_id: Option<u32>,
    /// Per-stream volume percentage, clamped to `0..=150`.
    pub volume_pct: u8,
    pub muted: bool,
}

/// Aggregated read-only mixer snapshot for UI rendering and per-app stream lookup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMixerSnapshot {
    pub outputs: Vec<AudioOutputDevice>,
    pub inputs: Vec<AudioInputDevice>,
    pub streams: Vec<AppAudioStream>,
}

impl AudioMixerSnapshot {
    /// Currently active default output device, if any.
    pub fn default_output(&self) -> Option<&AudioOutputDevice> {
        self.outputs.iter().find(|d| d.is_default)
    }

    /// Currently active default input device, if any.
    pub fn default_input(&self) -> Option<&AudioInputDevice> {
        self.inputs.iter().find(|d| d.is_default)
    }

    /// Isolate all active playback streams belonging to a specific Steam `app_id`.
    pub fn streams_for_app(&self, app_id: u32) -> Vec<&AppAudioStream> {
        self.streams.iter().filter(|s| s.app_id == Some(app_id)).collect()
    }

    /// Isolate all active playback streams matching a binary name (case-insensitive).
    pub fn streams_for_binary(&self, binary_name: &str) -> Vec<&AppAudioStream> {
        self.streams
            .iter()
            .filter(|s| s.binary_name.eq_ignore_ascii_case(binary_name))
            .collect()
    }

    /// Look up a single playback stream by its PipeWire/PulseAudio `stream_id`.
    pub fn stream_by_id(&self, stream_id: &str) -> Option<&AppAudioStream> {
        self.streams.iter().find(|s| s.stream_id == stream_id)
    }
}

/// Persistent user preferences for the Game Mode Audio UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioUiPrefs {
    pub ui_sounds_enabled: bool,
    pub auto_mute_on_unplug: bool,
    /// Maximum allowed output/stream volume percentage, clamped to `50..=150`.
    pub max_safe_volume_pct: u8,
}

impl Default for AudioUiPrefs {
    fn default() -> Self {
        Self {
            ui_sounds_enabled: true,
            auto_mute_on_unplug: true,
            max_safe_volume_pct: DEFAULT_SAFE_VOLUME_PCT,
        }
    }
}

impl AudioUiPrefs {
    /// Return a copy with `max_safe_volume_pct` clamped to `50..=150`.
    pub const fn sanitized(mut self) -> Self {
        self.max_safe_volume_pct = clamp_safe_volume_ceiling(self.max_safe_volume_pct);
        self
    }

    /// Serialize preferences to compact JSON after clamping invariants.
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(&self.sanitized())
    }

    /// Deserialize preferences from JSON and clamp `max_safe_volume_pct` to `50..=150`.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        let parsed: Self = serde_json::from_str(raw)?;
        Ok(parsed.sanitized())
    }
}

/// Clamp a safe volume ceiling into `50..=150`.
pub const fn clamp_safe_volume_ceiling(ceiling_pct: u8) -> u8 {
    if ceiling_pct < MIN_SAFE_VOLUME_PCT {
        MIN_SAFE_VOLUME_PCT
    } else if ceiling_pct > MAX_SAFE_VOLUME_PCT {
        MAX_SAFE_VOLUME_PCT
    } else {
        ceiling_pct
    }
}

/// Clamp a volume or gain percentage into `0..=150`.
pub const fn clamp_volume_pct(pct: u16) -> u8 {
    if pct > MAX_VOLUME_PCT as u16 {
        MAX_VOLUME_PCT
    } else {
        pct as u8
    }
}

/// Clamp an output/stream volume percentage to `0..=min(ceiling, 150)`.
pub const fn clamp_volume_to_ceiling(pct: u16, max_safe_volume_pct: u8) -> u8 {
    let ceiling = clamp_safe_volume_ceiling(max_safe_volume_pct) as u16;
    if pct > ceiling {
        ceiling as u8
    } else {
        pct as u8
    }
}

// ---------------------------------------------------------------------------
// Read-only `wpctl status` parser
// ---------------------------------------------------------------------------

/// Parsed entry from a `wpctl status` Audio Sinks / Sources / Streams tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WpctlNodeEntry {
    pub id: String,
    pub friendly_name: String,
    pub volume_pct: Option<u8>,
    pub muted: bool,
    pub is_default: bool,
}

/// Parsed audio sections from `wpctl status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WpctlStatusSnapshot {
    pub sinks: Vec<WpctlNodeEntry>,
    pub sources: Vec<WpctlNodeEntry>,
    pub streams: Vec<WpctlNodeEntry>,
}

/// Safely parse `wpctl status` output (Audio Sinks, Sources, and Streams).
///
/// Handles Unicode box-drawing characters (`│`, `├`, `└`, `─`), localized
/// device names, missing `[vol: ...]` blocks, and malformed lines without panicking.
pub fn parse_wpctl_status(raw: &str) -> WpctlStatusSnapshot {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TopSection {
        None,
        Audio,
        Other,
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AudioSubSection {
        None,
        Sinks,
        Sources,
        Streams,
        Other,
    }

    let mut snap = WpctlStatusSnapshot::default();
    let mut top = TopSection::None;
    let mut sub = AudioSubSection::None;

    for raw_line in raw.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Top-level section headers have no leading tree/whitespace characters.
        if !raw_line.starts_with(' ')
            && !raw_line.starts_with('\t')
            && !raw_line.starts_with('│')
            && !raw_line.starts_with('├')
            && !raw_line.starts_with('└')
        {
            if trimmed.eq_ignore_ascii_case("Audio") {
                top = TopSection::Audio;
                sub = AudioSubSection::None;
            } else if top == TopSection::Audio
                || trimmed.eq_ignore_ascii_case("Video")
                || trimmed.eq_ignore_ascii_case("Settings")
                || trimmed.eq_ignore_ascii_case("Clients")
            {
                top = TopSection::Other;
                sub = AudioSubSection::None;
            }
            continue;
        }

        if top != TopSection::Audio {
            continue;
        }

        let cleaned = strip_wpctl_tree_prefix(raw_line);
        if cleaned.is_empty() {
            continue;
        }

        if let Some(header) = cleaned.strip_suffix(':') {
            let header = header.trim();
            sub = if header.eq_ignore_ascii_case("Sinks") {
                AudioSubSection::Sinks
            } else if header.eq_ignore_ascii_case("Sources") {
                AudioSubSection::Sources
            } else if header.eq_ignore_ascii_case("Streams") {
                AudioSubSection::Streams
            } else {
                AudioSubSection::Other
            };
            continue;
        }

        if matches!(sub, AudioSubSection::Sinks | AudioSubSection::Sources | AudioSubSection::Streams) {
            // WirePlumber lists per-port stream links directly under Streams
            // (e.g. `90. output_FL > Built-in Audio:playback_FL [active]`).
            // Skip those link lines so only real audio streams are returned.
            if sub == AudioSubSection::Streams && is_wpctl_stream_link_line(cleaned) {
                continue;
            }
            if let Some(entry) = parse_wpctl_node_line(cleaned) {
                match sub {
                    AudioSubSection::Sinks => snap.sinks.push(entry),
                    AudioSubSection::Sources => snap.sources.push(entry),
                    AudioSubSection::Streams => snap.streams.push(entry),
                    AudioSubSection::None | AudioSubSection::Other => {}
                }
            }
        }
    }

    snap
}

fn strip_wpctl_tree_prefix(line: &str) -> &str {
    line.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '│' | '├' | '└' | '─' | '|' | '+' | '`')
    })
    .trim()
}

fn is_wpctl_stream_link_line(cleaned: &str) -> bool {
    let Some((_, after_dot)) = cleaned.split_once('.') else {
        return false;
    };
    after_dot.contains(" > ") || after_dot.contains(" < ")
}

fn parse_wpctl_node_line(line: &str) -> Option<WpctlNodeEntry> {
    let (is_default, rest) = if let Some(after_star) = line.strip_prefix('*') {
        (true, after_star.trim_start())
    } else {
        (false, line)
    };

    let (id_part, after_dot) = rest.split_once('.')?;
    let id = id_part.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    let after_dot = after_dot.trim();
    let (name_part, vol_pct, muted) = if let Some(vol_idx) = after_dot.rfind("[vol:") {
        let name = after_dot[..vol_idx].trim();
        let vol_block = after_dot[vol_idx + 5..].trim();
        let vol_inner = vol_block
            .split_once(']')
            .map_or(vol_block, |(inner, _)| inner)
            .trim();
        let (v, m) = parse_wpctl_vol_block(vol_inner);
        (name, v, m)
    } else {
        (after_dot, None, false)
    };

    if name_part.is_empty() {
        return None;
    }

    Some(WpctlNodeEntry {
        id: id.to_string(),
        friendly_name: name_part.to_string(),
        volume_pct: vol_pct,
        muted,
        is_default,
    })
}

fn parse_wpctl_vol_block(inner: &str) -> (Option<u8>, bool) {
    let mut vol: Option<u8> = None;
    let mut muted = false;
    for raw_token in inner.split_whitespace() {
        let token = raw_token.trim_matches(|c| c == ',' || c == ';');
        if token.eq_ignore_ascii_case("MUTED") {
            muted = true;
        } else if vol.is_none()
            && let Ok(f) = token.parse::<f32>()
            && f.is_finite()
            && f >= 0.0
        {
            let pct = (f * 100.0).round();
            let clamped = if pct > MAX_VOLUME_PCT as f32 {
                MAX_VOLUME_PCT
            } else {
                pct as u8
            };
            vol = Some(clamped);
        }
    }
    (vol, muted)
}

// ---------------------------------------------------------------------------
// Read-only `pactl list sinks` / `sources` / `sink-inputs` parsers
// ---------------------------------------------------------------------------

/// Parse `pactl list sinks` output into structured [`AudioOutputDevice`] entries.
///
/// `default_sink_name` may come from `pactl get-default-sink` (trimmed).
/// Missing fields, localized/Unicode sink names, and unknown codec tokens are
/// handled cleanly without panicking.
pub fn parse_pactl_list_sinks(
    raw: &str,
    default_sink_name: Option<&str>,
) -> Vec<AudioOutputDevice> {
    let default_trimmed = default_sink_name.map(str::trim).filter(|s| !s.is_empty());
    let mut devices = Vec::new();

    for block in split_pactl_blocks(raw, "Sink #") {
        let mut name = String::new();
        let mut description = String::new();
        let mut muted = false;
        let mut volume_pct: u8 = 0;
        let mut volume_buf = String::new();
        let mut in_volume = false;
        let mut active_port = String::new();
        let mut in_properties = false;

        let mut prop_description = String::new();
        let mut prop_nick = String::new();
        let mut prop_bus = String::new();
        let mut prop_icon = String::new();
        let mut prop_form_factor = String::new();
        let mut prop_bt_codec = String::new();
        let mut prop_bt_profile = String::new();

        for line in block.body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                in_volume = false;
                continue;
            }
            if in_volume {
                if is_pactl_volume_continuation(line, trimmed) {
                    volume_buf.push(' ');
                    volume_buf.push_str(trimmed);
                    continue;
                }
                in_volume = false;
            }
            if trimmed == "Properties:" {
                in_properties = true;
                continue;
            }
            if in_properties {
                if let Some((k, v)) = parse_pactl_property_line(trimmed) {
                    match k {
                        "device.description" => prop_description = v.to_string(),
                        "node.nick" => prop_nick = v.to_string(),
                        "device.bus" => prop_bus = v.to_string(),
                        "device.icon_name" => prop_icon = v.to_string(),
                        "device.form_factor" => prop_form_factor = v.to_string(),
                        "api.bluez5.codec" | "bluez.codec" | "bluetooth.codec" => {
                            prop_bt_codec = v.to_string();
                        }
                        "api.bluez5.profile" | "bluez.profile" | "bluetooth.protocol" => {
                            prop_bt_profile = v.to_string();
                        }
                        _ => {}
                    }
                    continue;
                }
                // Non-property line ends the Properties section.
                if !line.starts_with("\t\t") && !line.starts_with("        ") {
                    in_properties = false;
                }
            }

            if let Some(val) = trimmed.strip_prefix("Name:") {
                name = val.trim().to_string();
            } else if let Some(val) = trimmed.strip_prefix("Description:") {
                description = val.trim().to_string();
            } else if let Some(val) = trimmed.strip_prefix("Mute:") {
                muted = parse_pactl_bool(val);
            } else if let Some(val) = trimmed.strip_prefix("Volume:") {
                volume_buf.clear();
                volume_buf.push_str(val);
                in_volume = true;
            } else if let Some(val) = trimmed.strip_prefix("Active Port:") {
                active_port = val.trim().to_string();
            }
        }
        if let Some(pct) = parse_pactl_volume_pct(&volume_buf) {
            volume_pct = pct;
        }

        let id = if !name.is_empty() {
            name
        } else if !block.header_id.is_empty() {
            block.header_id.to_string()
        } else {
            continue;
        };

        let friendly_name = first_non_empty(&[
            &description,
            &prop_description,
            &prop_nick,
            &id,
        ])
        .to_string();

        let device_kind = classify_output_device_kind(
            &id,
            &friendly_name,
            &active_port,
            &prop_bus,
            &prop_icon,
            &prop_form_factor,
            &prop_bt_profile,
        );

        let bluetooth_codec = if matches!(
            device_kind,
            AudioDeviceKind::BluetoothA2dp | AudioDeviceKind::BluetoothHandsfree
        ) {
            if prop_bt_codec.is_empty() {
                Some(BluetoothAudioCodec::Unknown)
            } else {
                Some(BluetoothAudioCodec::from_token(&prop_bt_codec))
            }
        } else if !prop_bt_codec.is_empty() {
            Some(BluetoothAudioCodec::from_token(&prop_bt_codec))
        } else {
            None
        };

        let is_default = default_trimmed.is_some_and(|def| def == id || def == block.header_id);

        devices.push(AudioOutputDevice {
            id,
            friendly_name,
            device_kind,
            volume_pct,
            muted,
            is_default,
            bluetooth_codec,
        });
    }

    devices
}

/// Parse `pactl list sources` output into structured [`AudioInputDevice`] entries.
///
/// Loopback monitor sources (names ending in `.monitor`) are skipped so only
/// real microphone / capture inputs appear in the mic selector.
pub fn parse_pactl_list_sources(
    raw: &str,
    default_source_name: Option<&str>,
) -> Vec<AudioInputDevice> {
    let default_trimmed = default_source_name.map(str::trim).filter(|s| !s.is_empty());
    let mut devices = Vec::new();

    for block in split_pactl_blocks(raw, "Source #") {
        let mut name = String::new();
        let mut description = String::new();
        let mut prop_description = String::new();
        let mut prop_nick = String::new();
        let mut muted = false;
        let mut gain_pct: u8 = 0;
        let mut volume_buf = String::new();
        let mut in_volume = false;
        let mut is_monitor = false;
        let mut in_properties = false;

        for line in block.body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                in_volume = false;
                continue;
            }
            if in_volume {
                if is_pactl_volume_continuation(line, trimmed) {
                    volume_buf.push(' ');
                    volume_buf.push_str(trimmed);
                    continue;
                }
                in_volume = false;
            }
            if trimmed == "Properties:" {
                in_properties = true;
                continue;
            }
            if in_properties {
                if let Some((k, v)) = parse_pactl_property_line(trimmed) {
                    match k {
                        "device.description" => prop_description = v.to_string(),
                        "node.nick" => prop_nick = v.to_string(),
                        "device.class" if v.eq_ignore_ascii_case("monitor") => {
                            is_monitor = true;
                        }
                        _ => {}
                    }
                    continue;
                }
                if !line.starts_with("\t\t") && !line.starts_with("        ") {
                    in_properties = false;
                }
            }

            if let Some(val) = trimmed.strip_prefix("Name:") {
                name = val.trim().to_string();
            } else if let Some(val) = trimmed.strip_prefix("Description:") {
                description = val.trim().to_string();
            } else if let Some(val) = trimmed.strip_prefix("Mute:") {
                muted = parse_pactl_bool(val);
            } else if let Some(val) = trimmed.strip_prefix("Volume:") {
                volume_buf.clear();
                volume_buf.push_str(val);
                in_volume = true;
            } else if let Some(val) = trimmed.strip_prefix("Monitor of Sink:") {
                let v = val.trim();
                if !v.is_empty() && !v.eq_ignore_ascii_case("n/a") {
                    is_monitor = true;
                }
            }
        }
        if let Some(pct) = parse_pactl_volume_pct(&volume_buf) {
            gain_pct = pct;
        }

        if is_monitor || name.ends_with(".monitor") {
            continue;
        }

        let id = if !name.is_empty() {
            name
        } else if !block.header_id.is_empty() {
            block.header_id.to_string()
        } else {
            continue;
        };

        let friendly_name = first_non_empty(&[
            &description,
            &prop_description,
            &prop_nick,
            &id,
        ])
        .to_string();

        let is_default = default_trimmed.is_some_and(|def| def == id || def == block.header_id);

        devices.push(AudioInputDevice {
            id,
            friendly_name,
            gain_pct,
            muted,
            is_default,
        });
    }

    devices
}

/// Parse `pactl list sink-inputs` output into per-app [`AppAudioStream`] entries.
pub fn parse_pactl_list_sink_inputs(raw: &str) -> Vec<AppAudioStream> {
    let mut streams = Vec::new();

    for block in split_pactl_blocks(raw, "Sink Input #") {
        let stream_id = block.header_id.trim();
        if stream_id.is_empty() || !stream_id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        let mut muted = false;
        let mut volume_pct: u8 = 100;
        let mut volume_buf = String::new();
        let mut in_volume = false;
        let mut app_name = String::new();
        let mut media_name = String::new();
        let mut binary_name = String::new();
        let mut app_id: Option<u32> = None;
        let mut in_properties = false;

        for line in block.body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                in_volume = false;
                continue;
            }
            if in_volume {
                if is_pactl_volume_continuation(line, trimmed) {
                    volume_buf.push(' ');
                    volume_buf.push_str(trimmed);
                    continue;
                }
                in_volume = false;
            }
            if trimmed == "Properties:" {
                in_properties = true;
                continue;
            }
            if in_properties {
                if let Some((k, v)) = parse_pactl_property_line(trimmed) {
                    match k {
                        "application.name" => app_name = v.to_string(),
                        "media.name" => media_name = v.to_string(),
                        "application.process.binary" => binary_name = v.to_string(),
                        "steam.app_id" | "SteamAppId" | "application.steam_app_id" => {
                            if let Ok(id) = v.trim().parse::<u32>()
                                && id > 0
                            {
                                app_id = Some(id);
                            }
                        }
                        "pipewire.access.portal.app_id"
                        | "application.id"
                        | "application.process.arg0" => {
                            if app_id.is_none() {
                                app_id = extract_steam_app_id_hint(v);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                if !line.starts_with("\t\t") && !line.starts_with("        ") {
                    in_properties = false;
                }
            }

            if let Some(val) = trimmed.strip_prefix("Mute:") {
                muted = parse_pactl_bool(val);
            } else if let Some(val) = trimmed.strip_prefix("Volume:") {
                volume_buf.clear();
                volume_buf.push_str(val);
                in_volume = true;
            }
        }
        if let Some(pct) = parse_pactl_volume_pct(&volume_buf) {
            volume_pct = pct;
        }

        if app_id.is_none() {
            app_id = extract_steam_app_id_hint(&app_name)
                .or_else(|| extract_steam_app_id_hint(&media_name))
                .or_else(|| extract_steam_app_id_hint(&binary_name));
        }

        let resolved_name = first_non_empty(&[&app_name, &media_name, &binary_name, "Unknown App"]);

        streams.push(AppAudioStream {
            stream_id: stream_id.to_string(),
            app_name: resolved_name.to_string(),
            binary_name,
            app_id,
            volume_pct,
            muted,
        });
    }

    streams
}

struct PactlBlock<'a> {
    header_id: &'a str,
    body: &'a str,
}

fn split_pactl_blocks<'a>(raw: &'a str, prefix: &str) -> Vec<PactlBlock<'a>> {
    let mut starts: Vec<(usize, &'a str, usize)> = Vec::new();
    let mut offset = 0usize;

    for line in raw.split_inclusive('\n') {
        let line_no_nl = line.trim_end_matches(['\r', '\n']);
        if let Some(rest) = line_no_nl.strip_prefix(prefix) {
            let header_id = rest.trim();
            let body_start = offset + line.len();
            starts.push((offset, header_id, body_start));
        }
        offset += line.len();
    }

    let mut blocks = Vec::with_capacity(starts.len());
    for (idx, &(_, header_id, body_start)) in starts.iter().enumerate() {
        let body_end = starts.get(idx + 1).map_or(raw.len(), |next| next.0);
        let body = if body_start <= body_end && body_end <= raw.len() {
            &raw[body_start..body_end]
        } else {
            ""
        };
        blocks.push(PactlBlock { header_id, body });
    }
    blocks
}

fn parse_pactl_property_line(trimmed: &str) -> Option<(&str, &str)> {
    let (key, val) = trimmed.split_once('=')?;
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let val = val.trim();
    let unquoted = val
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(val);
    Some((key, unquoted))
}

fn parse_pactl_bool(val: &str) -> bool {
    matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "yes" | "true" | "1" | "muted"
    )
}

fn is_pactl_volume_continuation(raw_line: &str, trimmed: &str) -> bool {
    (raw_line.starts_with("\t\t") || raw_line.starts_with("\t ") || raw_line.starts_with("        "))
        && trimmed.contains('%')
        && !trimmed.starts_with("balance ")
}

fn parse_pactl_volume_pct(val: &str) -> Option<u8> {
    let mut sum: u32 = 0;
    let mut count: u32 = 0;

    for token in val.split(|c: char| c.is_whitespace() || c == ',' || c == '/') {
        if let Some(num_str) = token.strip_suffix('%')
            && let Ok(pct) = num_str.trim().parse::<u32>()
        {
            sum = sum.saturating_add(pct.min(u32::from(MAX_VOLUME_PCT)));
            count += 1;
        }
    }

    if count == 0 {
        return None;
    }
    let avg = ((sum + count / 2) / count) as u16;
    Some(clamp_volume_pct(avg))
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .copied()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn extract_steam_app_id_hint(text: &str) -> Option<u32> {
    let lower = text.to_ascii_lowercase();
    for marker in [
        "steam_app_",
        "steamappid=",
        "steam_app_id=",
        "compatdata/",
        "compatdata\\",
        "appid=",
    ] {
        if let Some(idx) = lower.find(marker) {
            let tail = &lower[idx + marker.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = digits.parse::<u32>()
                && id > 0
            {
                return Some(id);
            }
        }
    }
    None
}

fn classify_output_device_kind(
    id: &str,
    friendly_name: &str,
    active_port: &str,
    bus: &str,
    icon_name: &str,
    form_factor: &str,
    bt_profile: &str,
) -> AudioDeviceKind {
    let id_l = id.to_ascii_lowercase();
    let name_l = friendly_name.to_ascii_lowercase();
    let port_l = active_port.to_ascii_lowercase();
    let bus_l = bus.to_ascii_lowercase();
    let icon_l = icon_name.to_ascii_lowercase();
    let form_l = form_factor.to_ascii_lowercase();
    let profile_l = bt_profile.to_ascii_lowercase();

    let is_bluetooth = bus_l.contains("bluetooth")
        || id_l.starts_with("bluez")
        || id_l.contains("bluetooth")
        || icon_l.contains("bluetooth")
        || !profile_l.is_empty();

    if is_bluetooth {
        let is_handsfree = profile_l.contains("headset")
            || profile_l.contains("hfp")
            || profile_l.contains("hsp")
            || profile_l.contains("handsfree")
            || id_l.contains("headset_head_unit")
            || id_l.contains("handsfree");
        return if is_handsfree {
            AudioDeviceKind::BluetoothHandsfree
        } else {
            AudioDeviceKind::BluetoothA2dp
        };
    }

    if port_l.contains("hdmi")
        || port_l.contains("displayport")
        || port_l.contains("display-port")
        || port_l.contains("dp-output")
        || id_l.contains("hdmi")
        || id_l.contains("displayport")
        || name_l.contains("hdmi")
        || name_l.contains("displayport")
    {
        return AudioDeviceKind::HdmiDisplayPort;
    }

    if bus_l == "usb" || id_l.contains(".usb-") || id_l.contains("usb_") || icon_l.contains("usb") {
        return AudioDeviceKind::UsbAudio;
    }

    if port_l.contains("headphone")
        || port_l.contains("headset")
        || form_l.contains("headphone")
        || form_l.contains("headset")
        || icon_l.contains("headphone")
        || name_l.contains("headphone")
        || name_l.contains("headset")
        || friendly_name.contains("耳机")
    {
        return AudioDeviceKind::WiredHeadphones;
    }

    AudioDeviceKind::BuiltInSpeakers
}

// ---------------------------------------------------------------------------
// Validated safe command builders (argv-only, never shell interpolation)
// ---------------------------------------------------------------------------

/// Structured process invocation (`program` + discrete `args`), avoiding any shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgvCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// Validation errors returned by audio command builders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCommandError {
    EmptyTargetId,
    InvalidTargetId,
    InvalidStreamId,
}

impl fmt::Display for AudioCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyTargetId => f.write_str("audio target ID must not be empty"),
            Self::InvalidTargetId => f.write_str("audio target ID contains disallowed characters"),
            Self::InvalidStreamId => f.write_str("audio stream ID must be a non-empty unsigned integer"),
        }
    }
}

impl std::error::Error for AudioCommandError {}

fn validate_audio_target_id(id: &str) -> Result<&str, AudioCommandError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(AudioCommandError::EmptyTargetId);
    }
    if trimmed != id || trimmed.len() > MAX_AUDIO_ID_LEN || trimmed.starts_with('-') {
        return Err(AudioCommandError::InvalidTargetId);
    }
    let valid = trimmed.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/' | b'@')
    });
    if !valid {
        return Err(AudioCommandError::InvalidTargetId);
    }
    Ok(trimmed)
}

fn validate_stream_id(stream_id: &str) -> Result<&str, AudioCommandError> {
    if stream_id.is_empty() || !stream_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AudioCommandError::InvalidStreamId);
    }
    Ok(stream_id)
}

/// Build a safe argv command to switch the default audio output sink.
pub fn set_default_sink(sink_id: &str) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(sink_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-default-sink".into(), id.into()],
    })
}

/// Build a safe argv command to switch the default audio input source.
pub fn set_default_source(source_id: &str) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-default-source".into(), id.into()],
    })
}

/// Build a safe argv command to set sink volume clamped to `0..=max_safe_volume_pct` (and <= 150%).
pub fn set_sink_volume_clamped(
    sink_id: &str,
    volume_pct: u16,
    max_safe_volume_pct: u8,
) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(sink_id)?;
    let clamped = clamp_volume_to_ceiling(volume_pct, max_safe_volume_pct);
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-sink-volume".into(), id.into(), format!("{clamped}%")],
    })
}

/// Build a safe argv command to mute or unmute a sink.
pub fn set_sink_mute(sink_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(sink_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

/// Build a safe argv command to mute or unmute a capture source (microphone).
pub fn set_source_mute(source_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-source-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

/// Build a safe argv command to set microphone/source gain clamped to `0..=150%`.
pub fn set_source_gain_clamped(
    source_id: &str,
    gain_pct: u16,
) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_audio_target_id(source_id)?;
    let clamped = clamp_volume_pct(gain_pct);
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec!["set-source-volume".into(), id.into(), format!("{clamped}%")],
    })
}

/// Build a safe argv command to set per-app playback stream volume clamped to
/// `0..=max_safe_volume_pct` (and <= 150%).
pub fn set_stream_volume_clamped(
    stream_id: &str,
    volume_pct: u16,
    max_safe_volume_pct: u8,
) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_stream_id(stream_id)?;
    let clamped = clamp_volume_to_ceiling(volume_pct, max_safe_volume_pct);
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-input-volume".into(),
            id.into(),
            format!("{clamped}%"),
        ],
    })
}

/// Build a safe argv command to mute or unmute a per-app playback stream.
pub fn set_stream_mute(stream_id: &str, muted: bool) -> Result<ArgvCommand, AudioCommandError> {
    let id = validate_stream_id(stream_id)?;
    Ok(ArgvCommand {
        program: "pactl".into(),
        args: vec![
            "set-sink-input-mute".into(),
            id.into(),
            if muted { "1" } else { "0" }.into(),
        ],
    })
}

// ---------------------------------------------------------------------------
// Headphone-unplug auto-mute state machine
// ---------------------------------------------------------------------------

/// Tracks the previously active output device kind and emits a speaker mute
/// command when transitioning from wired headphones or Bluetooth A2DP to
/// built-in speakers while `auto_mute_on_unplug` is enabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeadphoneUnplugGuard {
    last_active_kind: Option<AudioDeviceKind>,
    last_active_sink_id: Option<String>,
}

impl HeadphoneUnplugGuard {
    /// Create a fresh guard with no prior output observed.
    pub const fn new() -> Self {
        Self {
            last_active_kind: None,
            last_active_sink_id: None,
        }
    }

    /// Last observed active output device kind.
    pub const fn last_active_kind(&self) -> Option<AudioDeviceKind> {
        self.last_active_kind
    }

    /// Last observed active output sink ID.
    pub fn last_active_sink_id(&self) -> Option<&str> {
        self.last_active_sink_id.as_deref()
    }

    /// Observe the default output from an [`AudioMixerSnapshot`].
    pub fn observe_snapshot(
        &mut self,
        snapshot: &AudioMixerSnapshot,
        auto_mute_on_unplug: bool,
    ) -> Option<ArgvCommand> {
        self.observe_active_output(snapshot.default_output(), auto_mute_on_unplug)
    }

    /// Observe the currently active default output device.
    ///
    /// Returns `Some(ArgvCommand)` to mute built-in speakers when:
    /// 1. `auto_mute_on_unplug` is `true`,
    /// 2. the previous active output was personal audio
    ///    ([`AudioDeviceKind::WiredHeadphones`], [`AudioDeviceKind::BluetoothA2dp`],
    ///    or [`AudioDeviceKind::BluetoothHandsfree`]),
    /// 3. the new active output is [`AudioDeviceKind::BuiltInSpeakers`], and
    /// 4. the new output is not already muted.
    pub fn observe_active_output(
        &mut self,
        current: Option<&AudioOutputDevice>,
        auto_mute_on_unplug: bool,
    ) -> Option<ArgvCommand> {
        let prev_kind = self.last_active_kind;

        let Some(output) = current else {
            // Keep `last_active_kind` intact across brief PipeWire device-switch
            // gaps so a transient `None` between unplug and speaker fallback
            // still triggers protection once speakers become active.
            return None;
        };

        self.last_active_kind = Some(output.device_kind);
        self.last_active_sink_id = Some(output.id.clone());

        if !auto_mute_on_unplug {
            return None;
        }

        let unplugged_personal_audio = prev_kind.is_some_and(AudioDeviceKind::is_personal_headphone);
        if unplugged_personal_audio
            && output.device_kind == AudioDeviceKind::BuiltInSpeakers
            && !output.muted
        {
            return set_sink_mute(&output.id, true).ok();
        }

        None
    }

    /// Reset tracked output history (e.g. after system resume or session reset).
    pub fn reset(&mut self) {
        self.last_active_kind = None;
        self.last_active_sink_id = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_wpctl_status_handles_tree_unicode_and_volume_flags() {
        let sample = r#"
PipeWire 'pipewire-0' [1.0.7, odin@odin3]

Audio
 ├─ Devices:
 │      41. Built-in Audio                      [alsa]
 │
 ├─ Sinks:
 │  *   46. 内置扬声器 (Odin3 Stereo)           [vol: 0.72]
 │      52. 索尼 WH-1000XM5                     [vol: 1.35 MUTED]
 │      59. Overboosted Test Sink               [vol: 2.10]
 │      61. Missing Volume Sink
 │
 ├─ Sources:
 │  *   47. 内置麦克风                          [vol: 0.85]
 │
 └─ Streams:
        88. Hades II                            [vol: 1.00]
        bad. Malformed Line

Video
 └─ Devices:
        99. Ignored Camera
"#;

        let snap = parse_wpctl_status(sample);
        assert_eq!(snap.sinks.len(), 4);
        assert_eq!(snap.sinks[0].id, "46");
        assert_eq!(snap.sinks[0].friendly_name, "内置扬声器 (Odin3 Stereo)");
        assert_eq!(snap.sinks[0].volume_pct, Some(72));
        assert!(!snap.sinks[0].muted);
        assert!(snap.sinks[0].is_default);

        assert_eq!(snap.sinks[1].id, "52");
        assert_eq!(snap.sinks[1].friendly_name, "索尼 WH-1000XM5");
        assert_eq!(snap.sinks[1].volume_pct, Some(135));
        assert!(snap.sinks[1].muted);
        assert!(!snap.sinks[1].is_default);

        assert_eq!(snap.sinks[2].volume_pct, Some(150));
        assert_eq!(snap.sinks[3].volume_pct, None);

        assert_eq!(snap.sources.len(), 1);
        assert_eq!(snap.sources[0].id, "47");
        assert!(snap.sources[0].is_default);
        assert_eq!(snap.sources[0].volume_pct, Some(85));

        assert_eq!(snap.streams.len(), 1);
        assert_eq!(snap.streams[0].id, "88");
        assert_eq!(snap.streams[0].friendly_name, "Hades II");
    }

    #[test]
    fn parse_pactl_list_sinks_classifies_devices_and_bluetooth_codecs() {
        let sample = r#"Sink #46
	State: RUNNING
	Name: alsa_output.platform-sound.HiFi__Speaker__sink
	Description: 内置扬声器
	Mute: no
	Volume: front-left: 49152 /  75% / -7.50 dB,   front-right: 49152 /  75% / -7.50 dB
	Active Port: [Out] Speaker
	Properties:
		device.bus = "platform"

Sink #47
	State: IDLE
	Name: alsa_output.platform-sound.HiFi__Headphones__sink
	Description: 3.5mm 有线耳机
	Mute: no
	Volume: front-left: 65536 / 100% / 0.00 dB
	Active Port: analog-output-headphones
	Properties:
		device.form_factor = "headphone"

Sink #48
	State: SUSPENDED
	Name: alsa_output.hdmi-stereo
	Description: HDMI / DisplayPort 1
	Mute: yes
	Volume: front-left: 117965 / 180% / 15.32 dB
	Active Port: hdmi-output-0
	Properties:
		device.bus = "pci"

Sink #49
	State: RUNNING
	Name: bluez_output.AA_BB_CC_DD_EE_FF.1
	Description: 索尼 WH-1000XM5
	Mute: no
	Volume: front-left: 52429 /  80% / -5.81 dB
	Properties:
		device.bus = "bluetooth"
		api.bluez5.profile = "a2dp-sink"
		api.bluez5.codec = "ldac"

Sink #50
	State: IDLE
	Name: bluez_output.11_22_33_44_55_66.1
	Description: AirPods Pro 通话模式
	Mute: no
	Volume: mono: 39322 /  60% / -13.31 dB
	Properties:
		device.bus = "bluetooth"
		api.bluez5.profile = "headset-head-unit-msbc"
		api.bluez5.codec = "aptx_adaptive"

Sink #51
	State: IDLE
	Name: alsa_output.usb-DAC_Pro-00.analog-stereo
	Description: USB Hi-Fi DAC
	Mute: no
	Volume: front-left: 65536 / 100% / 0.00 dB
	Properties:
		device.bus = "usb"
"#;

        let sinks = parse_pactl_list_sinks(sample, Some("bluez_output.AA_BB_CC_DD_EE_FF.1"));
        assert_eq!(sinks.len(), 6);

        assert_eq!(sinks[0].device_kind, AudioDeviceKind::BuiltInSpeakers);
        assert_eq!(sinks[0].friendly_name, "内置扬声器");
        assert_eq!(sinks[0].volume_pct, 75);
        assert_eq!(sinks[0].bluetooth_codec, None);
        assert!(!sinks[0].is_default);

        assert_eq!(sinks[1].device_kind, AudioDeviceKind::WiredHeadphones);
        assert_eq!(sinks[1].volume_pct, 100);

        assert_eq!(sinks[2].device_kind, AudioDeviceKind::HdmiDisplayPort);
        assert_eq!(sinks[2].volume_pct, 150);
        assert!(sinks[2].muted);

        assert_eq!(sinks[3].device_kind, AudioDeviceKind::BluetoothA2dp);
        assert_eq!(sinks[3].bluetooth_codec, Some(BluetoothAudioCodec::Ldac));
        assert!(sinks[3].is_default);

        assert_eq!(sinks[4].device_kind, AudioDeviceKind::BluetoothHandsfree);
        assert_eq!(
            sinks[4].bluetooth_codec,
            Some(BluetoothAudioCodec::AptXAdaptive)
        );

        assert_eq!(sinks[5].device_kind, AudioDeviceKind::UsbAudio);
        assert_eq!(sinks[5].bluetooth_codec, None);
    }

    #[test]
    fn parse_pactl_list_sources_skips_monitors_and_clamps_gain() {
        let sample = r#"Source #10
	Name: alsa_output.platform-sound.HiFi__Speaker__sink.monitor
	Description: Monitor of Built-in Speakers
	Mute: no
	Volume: front-left: 65536 / 100%
	Monitor of Sink: alsa_output.platform-sound.HiFi__Speaker__sink

Source #11
	Name: alsa_input.platform-sound.HiFi__Mic1__source
	Description: 内置降噪麦克风
	Mute: no
	Volume: mono: 111411 / 170%
	Monitor of Sink: n/a
	Properties:
		device.description = "Internal Mic"

Source #12
	Name: bluez_input.AA_BB_CC_DD_EE_FF.0
	Description: Bluetooth Mic
	Mute: yes
	Volume: mono: 52429 /  80%
"#;

        let sources = parse_pactl_list_sources(
            sample,
            Some("alsa_input.platform-sound.HiFi__Mic1__source"),
        );
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].id, "alsa_input.platform-sound.HiFi__Mic1__source");
        assert_eq!(sources[0].friendly_name, "内置降噪麦克风");
        assert_eq!(sources[0].gain_pct, 150);
        assert!(!sources[0].muted);
        assert!(sources[0].is_default);

        assert_eq!(sources[1].id, "bluez_input.AA_BB_CC_DD_EE_FF.0");
        assert_eq!(sources[1].gain_pct, 80);
        assert!(sources[1].muted);
        assert!(!sources[1].is_default);
    }

    #[test]
    fn parse_pactl_list_sink_inputs_and_per_app_stream_isolation() {
        let sample = r#"Sink Input #201
	Mute: no
	Volume: front-left: 58982 /  90% / -2.75 dB
	Properties:
		application.name = "黑神话：悟空"
		application.process.binary = "b1-Win64-Shipping.exe"
		steam.app_id = "2358720"

Sink Input #202
	Mute: yes
	Volume: front-left: 131072 / 200% / 18.06 dB
	Properties:
		application.name = "Voice Chat"
		application.process.binary = "discord"
		application.id = "com.discordapp.Discord"

Sink Input #203
	Mute: no
	Volume: front-left: 32768 /  50% / -18.06 dB
	Properties:
		media.name = "Background Music"
		application.process.arg0 = "steam_app_2358720"
		application.process.binary = "b1-Win64-Shipping.exe"
"#;

        let streams = parse_pactl_list_sink_inputs(sample);
        assert_eq!(streams.len(), 3);

        assert_eq!(streams[0].stream_id, "201");
        assert_eq!(streams[0].app_name, "黑神话：悟空");
        assert_eq!(streams[0].binary_name, "b1-Win64-Shipping.exe");
        assert_eq!(streams[0].app_id, Some(2358720));
        assert_eq!(streams[0].volume_pct, 90);
        assert!(!streams[0].muted);

        assert_eq!(streams[1].stream_id, "202");
        assert_eq!(streams[1].app_id, None);
        assert_eq!(streams[1].volume_pct, 150);
        assert!(streams[1].muted);

        assert_eq!(streams[2].stream_id, "203");
        assert_eq!(streams[2].app_name, "Background Music");
        assert_eq!(streams[2].app_id, Some(2358720));

        let snap = AudioMixerSnapshot {
            outputs: Vec::new(),
            inputs: Vec::new(),
            streams,
        };
        let wukong_streams = snap.streams_for_app(2358720);
        assert_eq!(wukong_streams.len(), 2);
        assert_eq!(wukong_streams[0].stream_id, "201");
        assert_eq!(wukong_streams[1].stream_id, "203");

        let discord_streams = snap.streams_for_binary("DISCORD");
        assert_eq!(discord_streams.len(), 1);
        assert_eq!(discord_streams[0].stream_id, "202");
        assert!(snap.streams_for_app(1091500).is_empty());
    }

    #[test]
    fn command_builders_clamp_volumes_and_reject_unsafe_ids() {
        let cmd = set_default_sink("alsa_output.platform-sound.HiFi__Speaker__sink").unwrap();
        assert_eq!(cmd.program, "pactl");
        assert_eq!(
            cmd.args,
            vec!["set-default-sink", "alsa_output.platform-sound.HiFi__Speaker__sink"]
        );

        let vol = set_sink_volume_clamped("@DEFAULT_SINK@", 140, 100).unwrap();
        assert_eq!(vol.args, vec!["set-sink-volume", "@DEFAULT_SINK@", "100%"]);

        let boosted = set_sink_volume_clamped("46", 200, 150).unwrap();
        assert_eq!(boosted.args, vec!["set-sink-volume", "46", "150%"]);

        let min_ceiling = set_sink_volume_clamped("46", 80, 10).unwrap();
        assert_eq!(min_ceiling.args, vec!["set-sink-volume", "46", "50%"]);

        let mute = set_sink_mute("46", true).unwrap();
        assert_eq!(mute.args, vec!["set-sink-mute", "46", "1"]);

        let src_mute = set_source_mute("alsa_input.mic", true).unwrap();
        assert_eq!(src_mute.args, vec!["set-source-mute", "alsa_input.mic", "1"]);

        let gain = set_source_gain_clamped("alsa_input.mic", 190).unwrap();
        assert_eq!(gain.args, vec!["set-source-volume", "alsa_input.mic", "150%"]);

        let stream_vol = set_stream_volume_clamped("201", 135, 120).unwrap();
        assert_eq!(stream_vol.args, vec!["set-sink-input-volume", "201", "120%"]);

        // Reject shell metacharacters, option injection, whitespace, and non-numeric stream IDs.
        assert_eq!(set_default_sink(""), Err(AudioCommandError::EmptyTargetId));
        assert_eq!(
            set_default_sink("--help"),
            Err(AudioCommandError::InvalidTargetId)
        );
        assert_eq!(
            set_sink_mute("sink; rm -rf /", true),
            Err(AudioCommandError::InvalidTargetId)
        );
        assert_eq!(
            set_source_gain_clamped("mic$(id)", 80),
            Err(AudioCommandError::InvalidTargetId)
        );
        assert_eq!(
            set_stream_volume_clamped("201;whoami", 50, 100),
            Err(AudioCommandError::InvalidStreamId)
        );
        assert_eq!(
            set_stream_volume_clamped("-1", 50, 100),
            Err(AudioCommandError::InvalidStreamId)
        );
    }

    #[test]
    fn headphone_unplug_guard_auto_mutes_speakers_only_on_personal_audio_unplug() {
        let speakers = AudioOutputDevice {
            id: "alsa_output.speaker".into(),
            friendly_name: "Built-in Speakers".into(),
            device_kind: AudioDeviceKind::BuiltInSpeakers,
            volume_pct: 80,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        let headphones = AudioOutputDevice {
            id: "alsa_output.headphones".into(),
            friendly_name: "Wired Headphones".into(),
            device_kind: AudioDeviceKind::WiredHeadphones,
            volume_pct: 60,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        let bt_a2dp = AudioOutputDevice {
            id: "bluez_output.AA_BB.1".into(),
            friendly_name: "WH-1000XM5".into(),
            device_kind: AudioDeviceKind::BluetoothA2dp,
            volume_pct: 70,
            muted: false,
            is_default: true,
            bluetooth_codec: Some(BluetoothAudioCodec::Ldac),
        };
        let hdmi = AudioOutputDevice {
            id: "alsa_output.hdmi".into(),
            friendly_name: "HDMI".into(),
            device_kind: AudioDeviceKind::HdmiDisplayPort,
            volume_pct: 100,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };

        let mut guard = HeadphoneUnplugGuard::new();

        // Initial observation of speakers does not auto-mute.
        assert_eq!(guard.observe_active_output(Some(&speakers), true), None);

        // Plug in wired headphones -> unplug to speakers -> emits mute command.
        assert_eq!(guard.observe_active_output(Some(&headphones), true), None);
        // Transient None during PipeWire sink handoff preserves prior state.
        assert_eq!(guard.observe_active_output(None, true), None);
        let cmd = guard
            .observe_active_output(Some(&speakers), true)
            .expect("expected auto-mute command on wired headphone unplug");
        assert_eq!(cmd.program, "pactl");
        assert_eq!(cmd.args, vec!["set-sink-mute", "alsa_output.speaker", "1"]);

        // Bluetooth A2DP -> speakers with auto_mute enabled -> emits mute command.
        assert_eq!(guard.observe_active_output(Some(&bt_a2dp), true), None);
        let cmd_bt = guard
            .observe_active_output(Some(&speakers), true)
            .expect("expected auto-mute command on Bluetooth A2DP disconnect");
        assert_eq!(cmd_bt.args, vec!["set-sink-mute", "alsa_output.speaker", "1"]);

        // Bluetooth A2DP -> speakers when disabled -> no command.
        assert_eq!(guard.observe_active_output(Some(&bt_a2dp), false), None);
        assert_eq!(guard.observe_active_output(Some(&speakers), false), None);

        // HDMI -> speakers does not auto-mute.
        assert_eq!(guard.observe_active_output(Some(&hdmi), true), None);
        assert_eq!(guard.observe_active_output(Some(&speakers), true), None);

        // Already muted speakers -> no redundant mute command.
        let mut muted_speakers = speakers.clone();
        muted_speakers.muted = true;
        assert_eq!(guard.observe_active_output(Some(&headphones), true), None);
        assert_eq!(guard.observe_active_output(Some(&muted_speakers), true), None);
    }

    #[test]
    fn audio_ui_prefs_serde_round_trip_and_clamping() {
        let prefs = AudioUiPrefs {
            ui_sounds_enabled: false,
            auto_mute_on_unplug: true,
            max_safe_volume_pct: 125,
        };
        let json = prefs.to_json_string().unwrap();
        let decoded = AudioUiPrefs::from_json_str(&json).unwrap();
        assert_eq!(decoded, prefs);

        let too_low = AudioUiPrefs::from_json_str(
            r#"{"ui_sounds_enabled":true,"auto_mute_on_unplug":false,"max_safe_volume_pct":15}"#,
        )
        .unwrap();
        assert_eq!(too_low.max_safe_volume_pct, 50);

        let too_high = AudioUiPrefs::from_json_str(r#"{"max_safe_volume_pct":240}"#).unwrap();
        assert_eq!(too_high.max_safe_volume_pct, 150);
        assert!(too_high.ui_sounds_enabled);
        assert!(too_high.auto_mute_on_unplug);
    }

    #[test]
    fn codec_tokens_and_localized_display_helpers_cover_all_variants() {
        assert_eq!(BluetoothAudioCodec::from_token("sbc_xq"), BluetoothAudioCodec::Sbc);
        assert_eq!(BluetoothAudioCodec::from_token("AAC"), BluetoothAudioCodec::Aac);
        assert_eq!(BluetoothAudioCodec::from_token("aptx_hd"), BluetoothAudioCodec::AptX);
        assert_eq!(
            BluetoothAudioCodec::from_token("aptX-Adaptive"),
            BluetoothAudioCodec::AptXAdaptive
        );
        assert_eq!(BluetoothAudioCodec::from_token("ldac"), BluetoothAudioCodec::Ldac);
        assert_eq!(
            BluetoothAudioCodec::from_token("mystery-codec"),
            BluetoothAudioCodec::Unknown
        );

        let kinds = [
            AudioDeviceKind::BuiltInSpeakers,
            AudioDeviceKind::WiredHeadphones,
            AudioDeviceKind::HdmiDisplayPort,
            AudioDeviceKind::BluetoothA2dp,
            AudioDeviceKind::BluetoothHandsfree,
            AudioDeviceKind::UsbAudio,
        ];
        for kind in kinds {
            assert!(!kind.display_name(false).is_empty());
            assert!(!kind.display_name(true).is_empty());
        }

        let codecs = [
            BluetoothAudioCodec::Sbc,
            BluetoothAudioCodec::Aac,
            BluetoothAudioCodec::AptX,
            BluetoothAudioCodec::AptXAdaptive,
            BluetoothAudioCodec::Ldac,
            BluetoothAudioCodec::Unknown,
        ];
        for codec in codecs {
            assert!(!codec.display_name(false).is_empty());
            assert!(!codec.display_name(true).is_empty());
        }
    }

    #[test]
    fn parse_wpctl_status_skips_stream_port_links_and_stops_at_clients() {
        let sample = r#"
PipeWire 'pipewire-0' [1.2.0, odin@odin3]

Audio
 ├─ Sinks:
 │  *   46. Built-in Audio Stereo              [vol: 0.72, MUTED] [active]
 │
 └─ Streams:
        88. Hades II                           [vol: 0.90] [active]
             90. output_FL       > Built-in Audio:playback_FL  [active]
             91. output_FR       > Built-in Audio:playback_FR  [active]
        95. Discord
             96. input_FL        < Built-in Mic:capture_FL     [init]

Clients
 ├─ 101. WirePlumber
 └─ 102. pipewire-pulse
"#;

        let snap = parse_wpctl_status(sample);
        assert_eq!(snap.sinks.len(), 1);
        assert_eq!(snap.sinks[0].volume_pct, Some(72));
        assert!(snap.sinks[0].muted);

        assert_eq!(snap.streams.len(), 2);
        assert_eq!(snap.streams[0].id, "88");
        assert_eq!(snap.streams[0].friendly_name, "Hades II");
        assert_eq!(snap.streams[0].volume_pct, Some(90));
        assert_eq!(snap.streams[1].id, "95");
        assert_eq!(snap.streams[1].friendly_name, "Discord");
        assert_eq!(snap.streams[1].volume_pct, None);
    }

    #[test]
    fn parse_pactl_wrapped_volume_and_proton_compatdata_stream_hints() {
        let sink_sample = r#"Sink #60
	Name: alsa_output.platform-sound.surround51
	Description: Surround Test
	Mute: no
	Volume: front-left: 39322 /  60% / -13.31 dB,   front-right: 39322 /  60% / -13.31 dB,
	        front-center: 52429 /  80% / -5.81 dB,   lfe: 52429 /  80% / -5.81 dB
	        balance 0.00
	Active Port: dp-output-0
"#;
        let sinks = parse_pactl_list_sinks(sink_sample, None);
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].volume_pct, 70);
        assert_eq!(sinks[0].device_kind, AudioDeviceKind::HdmiDisplayPort);

        let stream_sample = r#"Sink Input #305
	Mute: no
	Volume: front-left: 52429 /  80% / -5.81 dB,
	        front-right: 65536 / 100% / 0.00 dB
	Properties:
		application.name = "Wine Preloader"
		media.name = "Audio Stream"
		application.process.arg0 = "/home/odin/.local/share/Steam/steamapps/compatdata/1245620/pfx/drive_c/game.exe"
		application.process.binary = "wine64-preloader"
"#;
        let streams = parse_pactl_list_sink_inputs(stream_sample);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].volume_pct, 90);
        assert_eq!(streams[0].app_id, Some(1245620));
    }

    #[test]
    fn headphone_unplug_guard_handles_bt_handsfree_and_same_sink_port_switch() {
        let mut guard = HeadphoneUnplugGuard::new();

        // Bluetooth HFP/HSP headset disconnect -> BuiltInSpeakers auto-mutes.
        let bt_hfp = AudioOutputDevice {
            id: "bluez_output.11_22.1".into(),
            friendly_name: "AirPods Pro HFP".into(),
            device_kind: AudioDeviceKind::BluetoothHandsfree,
            volume_pct: 65,
            muted: false,
            is_default: true,
            bluetooth_codec: Some(BluetoothAudioCodec::Sbc),
        };
        let speakers = AudioOutputDevice {
            id: "alsa_output.platform-sound.stereo".into(),
            friendly_name: "Built-in Speakers".into(),
            device_kind: AudioDeviceKind::BuiltInSpeakers,
            volume_pct: 80,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        assert_eq!(guard.observe_active_output(Some(&bt_hfp), true), None);
        let cmd = guard
            .observe_active_output(Some(&speakers), true)
            .expect("expected auto-mute on Bluetooth HFP disconnect");
        assert_eq!(
            cmd.args,
            vec!["set-sink-mute", "alsa_output.platform-sound.stereo", "1"]
        );

        // Same-sink ALSA UCM port switch: WiredHeadphones -> BuiltInSpeakers on identical sink ID.
        let same_sink_hp = AudioOutputDevice {
            id: "alsa_output.platform-sound.stereo".into(),
            friendly_name: "3.5mm Headphones".into(),
            device_kind: AudioDeviceKind::WiredHeadphones,
            volume_pct: 60,
            muted: false,
            is_default: true,
            bluetooth_codec: None,
        };
        let snap_hp = AudioMixerSnapshot {
            outputs: vec![same_sink_hp],
            inputs: Vec::new(),
            streams: Vec::new(),
        };
        let snap_spk = AudioMixerSnapshot {
            outputs: vec![speakers],
            inputs: Vec::new(),
            streams: Vec::new(),
        };
        assert_eq!(guard.observe_snapshot(&snap_hp, true), None);
        assert_eq!(
            guard.last_active_sink_id(),
            Some("alsa_output.platform-sound.stereo")
        );
        let cmd_ucm = guard
            .observe_snapshot(&snap_spk, true)
            .expect("expected auto-mute on same-sink UCM headphone unplug");
        assert_eq!(
            cmd_ucm.args,
            vec!["set-sink-mute", "alsa_output.platform-sound.stereo", "1"]
        );

        // Oversized sink ID is rejected.
        let oversized = "a".repeat(MAX_AUDIO_ID_LEN + 1);
        assert_eq!(
            set_default_sink(&oversized),
            Err(AudioCommandError::InvalidTargetId)
        );
    }
}
