//! ISteamInput (and the older ISteamController): game actions from Xbox-style
//! pads. The pads are read through XInput (plus, on Windows, the pads
//! XInput can't see, which the app reads with SDL3: see pads.rs); which
//! button does which action comes from the game's Steam Input bindings (a controller_mappings VDF:
//! the player's configuration, the one the game ships, or the game's
//! official one), which Aurora finds like Steam's client does.
//!
//! Without bindings no controller is reported, so the game uses its own
//! controller support, as it would without Steam Input. Gyro, trackpads,
//! mouse-style modes, haptics other than rumble and the binding panel
//! (Steam's overlay configurator) aren't available.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::ifaces::{This, text};
use crate::pads::{LegacySeat, Pad, SteamInputPad};
use crate::pads_shm::{self, PadCalibration};
use crate::protocol::{CursorSetExchange, CursorSetPolicy, InputActionApi, InputActionObservation, Reply, Request};
use vdf::controller::{ActionLayerScope, Control, CursorVisibility, LayoutDocument, LegacyMap, Output};
#[cfg(windows)]
use crate::state::Bytes;
use crate::state::lock;
use crate::vt::Fp;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::c_char;
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn imp(name: &str) -> Option<Fp> {
    macro_rules! f {
        ($f:expr) => {
            Some($f as Fp)
        };
    }
    match name {
        "Init" => f!(init),
        "Shutdown" => f!(shutdown),
        "BNewDataAvailable" | "BWaitForData" => f!(yes),
        "SetInputActionManifestFilePath" => f!(set_manifest_path),
        "RunFrame" => f!(run_frame),
        "GetConnectedControllers" => f!(connected),
        "GetActionSetHandle" => f!(set_handle),
        "ActivateActionSet" => f!(activate_set),
        "GetCurrentActionSet" => f!(current_set),
        "ActivateActionSetLayer" => f!(activate_layer),
        "DeactivateActionSetLayer" => f!(deactivate_layer),
        "DeactivateAllActionSetLayers" => f!(deactivate_layers),
        "GetActiveActionSetLayers" => f!(active_layers),
        "GetDigitalActionHandle" => f!(digital_handle),
        "GetDigitalActionData" => f!(digital_data),
        "GetDigitalActionOrigins" => f!(digital_origins),
        "GetAnalogActionHandle" => f!(analog_handle),
        "GetAnalogActionData" => f!(analog_data),
        "GetAnalogActionOrigins" => f!(analog_origins),
        "GetStringForDigitalActionName" | "GetStringForAnalogActionName" => f!(action_name),
        "GetStringForActionOrigin" => f!(origin_name),
        "TriggerVibration" => f!(vibrate),
        "TriggerVibrationExtended" => f!(vibrate),
        "GetMotionData" => f!(motion_data),
        "GetInputTypeForHandle" => f!(input_type),
        "GetControllerForGamepadIndex" => f!(for_index),
        "GetGamepadIndexForController" => f!(index_of),
        "GetActionOriginFromXboxOrigin" => f!(from_xbox_origin),
        "TranslateActionOrigin" => f!(translate_origin),
        _ => None,
    }
}

extern "C" fn yes() -> bool {
    true
}

// ------------------------------------------------------------------ XInput

const A: u16 = 0x1000;
const B: u16 = 0x2000;
const X: u16 = 0x4000;
const Y: u16 = 0x8000;
const UP: u16 = 0x0001;
const DOWN: u16 = 0x0002;
const LEFT: u16 = 0x0004;
const RIGHT: u16 = 0x0008;
const START: u16 = 0x0010;
const BACK: u16 = 0x0020;
const LS: u16 = 0x0040;
const RS: u16 = 0x0080;
const LB: u16 = 0x0100;
const RB: u16 = 0x0200;

// ---------------------------------------------------------------- bindings

/// One group (a source's mode): its digital inputs and analog game actions.
#[derive(Default, Debug)]
struct Group {
    mode: String,
    /// (input name, actions bound to it).
    inputs: Vec<(String, Vec<String>)>,
    /// Analog actions the whole group drives.
    analog: Vec<String>,
}

#[derive(Default, Debug)]
pub struct Bindings {
    groups: HashMap<String, Group>,
    target_hint: Option<i32>,
    /// Action set or layer name → (source, group id) when it's active.
    presets: HashMap<String, Vec<(String, String)>>,
    layers: Vec<String>,
    // Sparse: marker-free imports keep their existing cross-set behavior.
    private_layers: HashMap<String, ActionLayerScope>,
    legacy_first: Option<String>,
    /// Deterministic default if a game has not activated a set yet.
    first: Option<String>,
    overrides: Vec<(Control, Output)>,
}

fn game_actions(input: &vdf::Obj) -> Vec<String> {
    vdf::controller::commands(input).filter_map(|command| match Output::parse(command) {
        Some(Output::Native(_, action)) => Some(action),
        _ => None,
    }).collect()
}

impl Bindings {
    pub fn parse(text: &str) -> Option<Bindings> {
        Self::compile(&LayoutDocument::parse(text).ok()?)
    }

    fn compile(doc: &LayoutDocument) -> Option<Bindings> {
        let m = doc.mappings();
        let mut b = Bindings { target_hint: layout_target(m.str("controller_type").unwrap_or_default()), ..Default::default() };
        let mut order = Vec::new();
        for (k, v) in m.iter() {
            let Some(o) = v.as_obj() else { continue };
            match k.to_ascii_lowercase().as_str() {
                "group" => {
                    let id = o.str("id").unwrap_or_default().to_string();
                    let mut g = Group { mode: o.str("mode").unwrap_or_default().to_string(), ..Default::default() };
                    if let Some(inputs) = o.obj("inputs") {
                        for (name, input) in inputs.iter() {
                            if let Some(input) = input.as_obj() {
                                let acts = game_actions(input);
                                if !acts.is_empty() {
                                    g.inputs.push((name.to_string(), acts));
                                }
                            }
                        }
                    }
                    if let Some(ga) = o.obj("gameactions") {
                        g.analog.extend(ga.iter().filter_map(|(_, a)| a.as_str()).map(str::to_string));
                    }
                    b.groups.insert(id, g);
                }
                "preset" => {
                    let name = o.str("name").unwrap_or_default().to_string();
                    let list = o
                        .obj("group_source_bindings")
                        .map(|g| {
                            g.iter()
                                .filter_map(|(gid, v)| {
                                    let mut w = v.as_str()?.split_whitespace();
                                    let source = w.next()?.to_string();
                                    (w.next() == Some("active")).then(|| (source, gid.to_string()))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if name.is_empty() { continue; }
                    order.push(name.clone());
                    b.presets.insert(name, list);
                }
                "action_layers" => b.layers.extend(o.iter().map(|(n, _)| n.to_string())),
                _ => {}
            }
        }
        b.first = order.into_iter().find(|name| !b.layers.contains(name));
        for key in &b.layers {
            let scope = doc.action_layer_scope(key);
            if scope != ActionLayerScope::Imported { b.private_layers.insert(key.clone(), scope); }
        }
        b.legacy_first = doc.effective_legacy_startup_key().map(str::to_owned);
        b.overrides = doc.overrides().collect();
        b.first.is_some().then_some(b)
    }

    fn layer_fits(&self, name: &str, base: Option<&str>) -> bool {
        self.presets.contains_key(name) && self.layers.iter().any(|key| key == name)
            && self.private_layers.get(name).is_none_or(|scope| scope.permits(base))
    }

    fn base_key<'a>(&'a self, names: &'a [String], handle: u64, legacy: bool) -> Option<&'a str> {
        if handle == IMPLICIT_SET {
            return if legacy { self.legacy_first.as_deref() } else { self.first.as_deref() };
        }
        named(names, handle).filter(|key| self.presets.contains_key(*key) && !self.layers.contains(*key))
            .map(String::as_str)
    }

    /// Active (source, group) for a set plus layers (a layer's sources win).
    fn active(&self, set: &str, layers: &[String]) -> Vec<(&str, &Group)> {
        let mut by_source: HashMap<&str, &Group> = HashMap::new();
        let name = if set.is_empty() { self.first.as_deref().unwrap_or_default() } else { set };
        let Some(base) = self.presets.get(name) else { return Vec::new() };
        let overlays = layers.iter().filter(|l| self.layer_fits(l, Some(name))).filter_map(|l| self.presets.get(l));
        for preset in std::iter::once(base).chain(overlays) {
            for (source, gid) in preset {
                if let Some(g) = self.groups.get(gid) {
                    by_source.insert(source.as_str(), g);
                }
            }
        }
        by_source.into_iter().collect()
    }
}

// Digital directions and analog actions share the same radial response.
// Camera inversion and scaling belong to analog output only.
fn stick_value(x: i16, y: i16, deadzone: f32, calibrated: bool) -> (f32, f32) {
    if !calibrated && !deadzone.is_finite() { return (0.0, 0.0); }
    let axis = |v: i16| (v as f32 / 32767.0).clamp(-1.0, 1.0);
    pads_shm::apply_stick_f32(axis(x), axis(y), if calibrated { 0.0 } else { deadzone })
}

fn trigger_value(raw: u8, threshold: f32, calibrated: bool) -> f32 {
    let value = f32::from(raw) / 255.0;
    if calibrated { value }
    else if threshold.is_finite() { pads_shm::apply_trigger_f32(value, threshold) }
    else { 0.0 }
}

/// Is `input` of a group on `source` pressed?
fn pressed(p: &Pad, source: &str, mode: &str, input: &str, cal: &PadCalibration, calibrated: bool) -> bool {
    let trigger = |v| trigger_value(v, cal.trigger_threshold, calibrated);
    let dir = |(x, y): (f32, f32), input: &str| match input {
        "dpad_north" => y > 0.5,
        "dpad_south" => y < -0.5,
        "dpad_east" => x > 0.5,
        "dpad_west" => x < -0.5,
        "edge" => (x * x + y * y).sqrt() > 0.9,
        _ => false,
    };
    let b = |m: u16| p.buttons & m != 0;
    match (source, input) {
        ("button_diamond", "button_a") => b(A),
        ("button_diamond", "button_b") => b(B),
        ("button_diamond", "button_x") => b(X),
        ("button_diamond", "button_y") => b(Y),
        ("dpad", "dpad_north") => b(UP),
        ("dpad", "dpad_south") => b(DOWN),
        ("dpad", "dpad_east") => b(RIGHT),
        ("dpad", "dpad_west") => b(LEFT),
        ("switch", "button_escape") => b(START),
        ("switch", "button_menu") => b(BACK),
        ("switch", "left_bumper") => b(LB),
        ("switch", "right_bumper") => b(RB),
        ("left_joystick", "click") => b(LS),
        ("right_joystick", "click") => b(RS),
        ("left_joystick", i) if mode != "trigger" => dir(stick_value(p.lx, p.ly, cal.left_deadzone, calibrated), i),
        ("right_joystick", i) => dir(stick_value(p.rx, p.ry, cal.right_deadzone, calibrated), i),
        ("left_trigger", "click") => trigger(p.lt) > 216.0 / 255.0,
        ("right_trigger", "click") => trigger(p.rt) > 216.0 / 255.0,
        ("left_trigger", "edge") => trigger(p.lt) > 0.0,
        ("right_trigger", "edge") => trigger(p.rt) > 0.0,
        _ => false,
    }
}

/// (EInputSourceMode, x, y) of a source driving an analog action.
fn analog_value(p: &Pad, source: &str, mode: &str, cal: &PadCalibration, already_calibrated: bool) -> (i32, f32, f32) {
    let trigger = |v| trigger_value(v, cal.trigger_threshold, already_calibrated);
    let (x, y) = match source {
        "left_joystick" => stick_value(p.lx, p.ly, cal.left_deadzone, already_calibrated),
        "right_joystick" => stick_value(p.rx, p.ry, cal.right_deadzone, already_calibrated),
        "left_trigger" => (trigger(p.lt), 0.0),
        "right_trigger" => (trigger(p.rt), 0.0),
        "dpad" => (((p.buttons & RIGHT != 0) as i32 - (p.buttons & LEFT != 0) as i32) as f32, ((p.buttons & UP != 0) as i32 - (p.buttons & DOWN != 0) as i32) as f32),
        _ => (0.0, 0.0),
    };
    match mode {
        "trigger" => (10, x, 0.0),
        // Mouse-like deltas, roughly what Steam's camera mode gives per frame.
        "joystick_camera" => (8, x * 12.0, -y * 12.0),
        "dpad" => (1, x, y),
        _ => (6, x, y),
    }
}

/// EInputActionOrigin for an Xbox One pad input (Steam Input's numbering).
fn origin(source: &str, input: &str) -> i32 {
    match (source, input) {
        ("button_diamond", "button_a") => 114,
        ("button_diamond", "button_b") => 115,
        ("button_diamond", "button_x") => 116,
        ("button_diamond", "button_y") => 117,
        ("switch", "left_bumper") => 118,
        ("switch", "right_bumper") => 119,
        ("switch", "button_escape") => 120,
        ("switch", "button_menu") => 121,
        ("left_trigger", "click") => 123,
        ("left_trigger", _) => 122,
        ("right_trigger", "click") => 125,
        ("right_trigger", _) => 124,
        ("left_joystick", "click") => 127,
        ("left_joystick", "dpad_north") => 128,
        ("left_joystick", "dpad_south") => 129,
        ("left_joystick", "dpad_west") => 130,
        ("left_joystick", "dpad_east") => 131,
        ("left_joystick", _) => 126,
        ("right_joystick", "click") => 133,
        ("right_joystick", "dpad_north") => 134,
        ("right_joystick", "dpad_south") => 135,
        ("right_joystick", "dpad_west") => 136,
        ("right_joystick", "dpad_east") => 137,
        ("right_joystick", _) => 132,
        ("dpad", "dpad_north") => 138,
        ("dpad", "dpad_south") => 139,
        ("dpad", "dpad_west") => 140,
        ("dpad", "dpad_east") => 141,
        ("dpad", _) => 142,
        _ => 0,
    }
}

// Shared layout positions in EXboxOrigin order (plus analog d-pad at index 28).
// Numbers are Steamworks EInputActionOrigin constants, *not* XInput masks or
// bitness-dependent SteamController legacy constants. https://partner.steamgames.com/doc/api/ISteamInput
const ORIGINS: &[(i32, [i32; 29])] = &[
    (2,  [153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181]), // xb360
    (3,  [114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142]),
    (5,  [50,51,53,52,54,55,56,57,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,103]),
    (10, [193,192,195,194,196,197,198,199,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,225]),
    (13, [258,259,261,260,262,263,264,265,288,289,290,291,292,293,294,295,296,297,298,299,300,301,302,303,304,305,306,307,312]), // ds5
    (14, [333,334,335,336,337,338,339,340,355,356,357,358,359,360,361,362,363,364,366,367,368,369,370,371,378,379,380,381,377]), // deck-uhid
];

fn origin_position(o: i32) -> Option<(i32, usize)> {
    ORIGINS.iter().find_map(|(kind, row)| row.iter().position(|&v| v == o).map(|i| (*kind, i)))
}

fn origin_at(kind: i32, pos: usize) -> i32 {
    // With an unknown/generic target the bridge provides Xbox-shaped logical
    // controls. Never assume a physical model from a slot number or face label.
    let target = match kind { 0 | 4 => 3, 12 => 5, other => other };
    ORIGINS.iter().find(|(t, _)| *t == target).and_then(|(_, row)| row.get(pos)).copied().unwrap_or(0)
}

fn translate(kind: i32, o: i32) -> i32 {
    origin_position(o).map_or(0, |(_, pos)| origin_at(kind, pos))
}

fn layout_target(name: &str) -> Option<i32> {
    match name {
        "xb360" | "controller_xbox360" => Some(2),
        "ds5" | "controller_ps5" => Some(13),
        "deck-uhid" | "controller_neptune" | "controller_steamdeck" => Some(14),
        _ => None,
    }
}

fn reported_type(family: u8, layout: Option<i32>) -> i32 {
    let coarse = family_input_type(family);
    match (coarse, layout) {
        (3, Some(2)) => 2,
        (5, Some(13)) => 13,
        (0 | 4, Some(14)) => 14,
        _ => coarse,
    }
}

fn origin_text(o: i32) -> &'static str {
    let Some((kind, pos)) = origin_position(o) else { return "" };
    if matches!(kind, 5 | 13) && pos < 4 {
        return ["Cross", "Circle", "Square", "Triangle"][pos];
    }
    if kind == 10 && pos < 4 { return ["B Button", "A Button", "Y Button", "X Button"][pos]; }
    match pos {
        0 => "A Button", 1 => "B Button", 2 => "X Button", 3 => "Y Button",
        4 => "Left Bumper", 5 => "Right Bumper", 6 => "Menu Button", 7 => "View Button",
        8 => "Left Trigger", 9 => "Left Trigger Click", 10 => "Right Trigger", 11 => "Right Trigger Click",
        12 => "Left Stick", 13 => "Left Stick Click", 18 => "Right Stick", 19 => "Right Stick Click",
        14..=17 | 20..=23 => "Stick Direction",
        24 => "D-Pad Up", 25 => "D-Pad Down", 26 => "D-Pad Left", 27 => "D-Pad Right", 28 => "D-Pad",
        _ => "",
    }
}

// ------------------------------------------------------------------- state

#[derive(Default)]
enum LoadState {
    #[default]
    Idle,
    Loading,
    Loaded,
    Absent,
    TransientError,
}

#[cfg(target_os="linux")]
#[path="input_native_right.rs"]
mod native_right;
// Make the platform-neutral mailbox/codec checks directly runnable by Windows
// CI without enabling Linux sockets or linking a production reader on Windows.
#[cfg(all(test, windows))]
#[path = "native_right_wire.rs"]
mod wire;
#[cfg(all(test, windows))]
#[path = "native_right_mailbox.rs"]
mod native_right_mailbox;
#[derive(Default)]
struct Input {
    #[cfg(target_os="linux")]
    native_seat:Option<(u64,u32)>,
    #[cfg(target_os="linux")]
    native_probe:Option<Instant>,
    bindings: Option<Bindings>,
    manifest_bindings: Option<Bindings>,
    manifest_path: Option<String>,
    load_state: LoadState,
    waited_once: bool,
    disabled_logged: bool,
    stopped: bool,
    /// Interned names: handle = index + 1.
    sets: Vec<String>,
    actions: Vec<String>,
    /// Per controller: active set and layers.
    active: HashMap<u64, (u64, Vec<u64>)>,
    pads: [Option<SteamInputPad>; 4],
    polled: Option<Instant>,
    cal: Option<PadCalibration>,
    action_document: Option<InputActionDocument>,
    action_sequence: u64,
    action_outbox: HashMap<u32, PendingNativeReadback>,
    early_action_observations: HashMap<u32, (Instant, LegacySeat)>,
    legacy_map_generation: Option<u64>,
    legacy_document: Option<LayoutDocument>,
    // Unlike the native SDK's broadcast default, a Legacy override is
    // witnessed only on the connections present when that operation ran.
    legacy_active: BTreeMap<LegacySeat, (u64, Vec<u64>)>,
    cursor_maps: CursorMaps,
    cursor: CursorPoll,
    analog_reader: AnalogReaderSlot,
    // Canonical parsed document hash, captured once at actual layout replace.
    // It is independent of the host context response, never a per-getter hash.
    analog_document_digest: Option<String>,
}

// Local lifetime evidence only. The device number in the IPC payload is not
// a connection generation, so it must never be used to adopt a queued reply.
struct PendingNativeReadback {
    at: Instant,
    seat: LegacySeat,
    observation: InputActionObservation,
}

static I: LazyLock<Mutex<Input>> = LazyLock::new(|| Mutex::new(Input::default()));
static LOAD_CV: LazyLock<Condvar> = LazyLock::new(Condvar::new);

const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;

fn st() -> MutexGuard<'static, Input> {
    I.lock().unwrap_or_else(|e| e.into_inner())
}

fn cal(s: &mut Input) -> PadCalibration {
    *s.cal.get_or_insert_with(crate::pads::calibration)
}

// Validate the already-open file, not a second lookup of a pathname that can
// be replaced between canonicalize() and open(). Missing handle evidence is
// a failure, not permission to read outside the manifest directory.
#[cfg(windows)]
fn opened_path(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(h: *mut std::ffi::c_void, path: *mut u16, len: u32, flags: u32) -> u32;
    }
    let handle = file.as_raw_handle();
    let len = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
    if len == 0 || len > 32768 { return None; }
    let mut wide = vec![0; len as usize];
    let n = unsafe { GetFinalPathNameByHandleW(handle, wide.as_mut_ptr(), len, 0) };
    if n == 0 || n >= len { return None; }
    Some(std::ffi::OsString::from_wide(&wide[..n as usize]).into())
}

#[cfg(unix)]
fn opened_path(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")] let prefix = "/proc/self/fd";
    #[cfg(not(target_os = "linux"))] let prefix = "/dev/fd";
    std::fs::canonicalize(std::path::Path::new(prefix).join(file.as_raw_fd().to_string())).ok()
}

fn read_bounded_text(path: &std::path::Path, root: Option<&std::path::Path>, budget: &mut u64) -> Option<String> {
    use std::io::Read;
    let cap = MAX_MANIFEST_BYTES.min(*budget);
    if cap == 0 { return None; }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > cap { return None; }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64", target_arch = "x86")))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Linux O_NONBLOCK: don't hang if a just-checked file becomes a FIFO.
        options.custom_flags(0x800);
    }
    let f = options.open(path).ok()?;
    let opened = f.metadata().ok()?;
    if !opened.is_file() || opened.len() > cap { return None; }
    if let Some(root) = root {
        let resolved = opened_path(&f)?;
        if !resolved.starts_with(root) || resolved == root { return None; }
    }
    let mut buf = Vec::new();
    let result = f.take(cap + 1).read_to_end(&mut buf);
    *budget = budget.saturating_sub(buf.len() as u64);
    if result.is_err() || buf.len() as u64 > cap { return None; }
    String::from_utf8(buf).ok()
}

/// Resolve a relative VDF path referenced by a manifest strictly inside `dir`.
fn safe_manifest_child(dir: &std::path::Path, rel: &str) -> Option<std::path::PathBuf> {
    use std::path::Component;
    if rel.is_empty() || rel.chars().any(|ch| ch.is_control() || ch == ':') { return None; }
    // Manifests move between Windows and Proton: parse both separator styles,
    // retaining component boundaries instead of trusting the host's parser.
    let portable = rel.replace('\\', "/");
    if portable.starts_with('/') || portable.split('/').any(|part| part == "..") { return None; }
    let rel_path = std::path::Path::new(&portable);
    if rel_path.is_absolute()
        || !rel_path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    let canon_child = std::fs::canonicalize(dir.join(rel_path)).ok()?;
    (canon_child.starts_with(&canon_dir) && canon_child.is_file()).then_some(canon_child)
}

/// Try to load an Xbox-compatible `controller_mappings` VDF referenced by a
/// game's `SetInputActionManifestFilePath` (either directly or from its
/// `configuration` / `default_bindings` entries in the same directory).
fn load_bindings_from_manifest(manifest_path: &str) -> Option<Bindings> {
    let path = std::path::Path::new(manifest_path);
    let mut budget = MAX_MANIFEST_BYTES * 4; // includes the manifest and all attempted bindings
    let text = read_bounded_text(path, None, &mut budget)?;
    if let Some(b) = Bindings::parse(&text) {
        return Some(b);
    }
    let parent = path.parent()?;
    let dir = std::fs::canonicalize(if parent.as_os_str().is_empty() { std::path::Path::new(".") } else { parent }).ok()?;
    let doc = vdf::parse(&text).ok()?;
    let root = doc.obj("In Game Actions").or_else(|| doc.obj("actions"))?;
    let mut candidates: Vec<(usize, std::path::PathBuf)> = Vec::new();
    if let Some(cfg) = root.obj("configuration").or_else(|| root.obj("default_bindings")) {
        // Bound candidate enumeration and aggregate manifest I/O independently
        // of the individual file-size limit.
        for (_, v) in cfg.iter().take(64) {
            if let Some(o) = v.as_obj() {
                let ctype = o.str("controller_type").unwrap_or_default();
                let rel = o.str("path").unwrap_or_default();
                let Some(child) = safe_manifest_child(&dir, rel) else { continue };
                let rank = match ctype {
                    "controller_xboxone" => 0,
                    "controller_xbox360" => 1,
                    "controller_xboxelite" => 2,
                    "controller_generic" => 3,
                    "controller_ps4" | "controller_ps5" => 4,
                    _ => 5,
                };
                candidates.push((rank, child));
            } else if let Some(rel) = v.as_str()
                && let Some(child) = safe_manifest_child(&dir, rel)
            {
                candidates.push((5, child));
            }
        }
    }
    candidates.sort_by_key(|(r, _)| *r);
    let mut seen = std::collections::HashSet::new();
    for (_, p) in candidates {
        if budget == 0 { break; }
        if !seen.insert(p.clone()) { continue; }
        if let Some(vdf_text) = read_bounded_text(&p, Some(&dir), &mut budget)
            && let Some(b) = Bindings::parse(&vdf_text)
        {
            return Some(b);
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InputActionDocument {
    instance: u64,
    revision: u64,
    sha256: String,
}

// This is the game reader's independently observed shared-slot identity,
// not a host IMU binding, foreground lease, or HID sample timestamp. Native
// XInput has only a local index/connection and cannot claim this scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedAnalogReadScope {
    pub instance: u64,
    pub revision: u64,
    pub digest: String,
    pub device: u32,
    pub slot: u8,
    pub connection: u32,
    pub set: String,
    pub layers: Vec<String>,
    pub action: String,
}

impl SharedAnalogReadScope {
    fn document_matches(&self, doc: &InputActionDocument) -> bool {
        self.instance == doc.instance && self.revision == doc.revision && self.digest == doc.sha256
    }
    fn seat_matches(&self, seat: LegacySeat) -> bool {
        matches!(seat, LegacySeat::Shared { slot, device_id, connection }
            if slot == usize::from(self.slot) && device_id == self.device && connection == self.connection)
    }
    fn well_formed(&self) -> bool {
        let name = |n: &str| !n.is_empty() && n.len() <= 128 && !n.chars().any(char::is_control);
        self.instance != 0 && self.device != 0 && self.connection != 0 && self.slot < 4
            && self.digest.len() == 64 && self.digest.bytes().all(|b| b.is_ascii_hexdigit())
            && name(&self.set) && name(&self.action)
            && self.layers.len() <= MAX_ACTIVE_LAYERS
            && self.layers.iter().enumerate().all(|(i, l)| name(l) && !self.layers[..i].contains(l))
    }
}

fn analog_document_digest(doc: &LayoutDocument) -> String {
    use sha2::{Digest, Sha256};
    // Identical canonical parsed layout bytes to client input_config::layout_sha256.
    format!("{:x}", Sha256::digest(doc.write().as_bytes()))
}

const ANALOG_READ_MAX_AGE: Duration = Duration::from_millis(20);

/// Actual final game-side right-stick read. observed_at is when this guest
/// read the pad snapshot, NOT a fresh physical producer timestamp. The future
/// managed Linux handshake must separately establish same host pad, native
/// reader and raw IMU/physical sample times before creating an OwnedAnalogTicket.
#[derive(Clone, Debug)]
pub(crate) struct SharedAnalogRead {
    pub scope: SharedAnalogReadScope,
    pub sequence: u64,
    pub observed_at: Instant,
    pub physical: [f32; 2], // actual game-side post-calibration/deadzone value, +Y up
}

impl SharedAnalogRead {
    fn current_at(&self, now: Instant) -> bool {
        self.sequence != 0 && now.checked_duration_since(self.observed_at).is_some_and(|age| age < ANALOG_READ_MAX_AGE)
    }
}

#[derive(Default)]
struct AnalogReaderSlot {
    sequence: u64,
    latest: Option<SharedAnalogRead>,
    consumed: bool,
    retired_through: Option<Instant>,
}
impl AnalogReaderSlot {
    fn retire(&mut self) {
        if let Some(old) = self.latest.take() {
            self.retired_through = Some(self.retired_through.map_or(old.observed_at, |at| at.max(old.observed_at)));
        }
        self.consumed = false;
    }
    fn observe(&mut self, scope: SharedAnalogReadScope, physical: [f32; 2], at: Instant) {
        if self.retired_through.is_some_and(|old| at <= old) {
            return; // an invalidated sample cannot be relabeled under a new action
        }
        if self.latest.as_ref().is_some_and(|old|
            old.scope == scope && old.observed_at == at && old.physical == physical) {
            return; // repeated getter on a cached poll does not reissue a witness
        }
        let Some(sequence) = self.sequence.checked_add(1) else { self.retire(); return; };
        self.sequence = sequence;
        self.latest = Some(SharedAnalogRead { scope, sequence, observed_at: at, physical });
        self.consumed = false;
    }
    fn expire(&mut self, now: Instant) {
        if self.latest.as_ref().is_some_and(|read| !read.current_at(now)) { self.retire(); }
    }
    fn take(&mut self, now: Instant) -> Option<SharedAnalogRead> {
        self.expire(now);
        if self.consumed || self.latest.is_none() {
            return None;
        }
        self.consumed = true;
        self.latest.clone()
    }
}

/// Future handoff only: a genuinely authenticated provider must construct
/// this after proving host-source, launch/foreground and original sample
/// times. No live constructor or transport is present in this task.
struct VerifiedAnalogProjection {
    scope: SharedAnalogReadScope,
    read_sequence: u64,
    expires_at: Instant,
    axes: [i16; 2],
}

fn compose_shared_right_stick(
    read: &SharedAnalogRead, projection: Option<&VerifiedAnalogProjection>, now: Instant,
) -> (i32, f32, f32) {
    let [x, y] = read.physical;
    // The ENTIRE real physical vector wins. Never overlay one axis, invent
    // centered input from a failed poll, or reuse an expired/other read.
    if [x, y] == [0.0, 0.0] && read.current_at(now)
        && let Some(p) = projection.filter(|p| p.scope == read.scope
            && p.read_sequence == read.sequence && now < p.expires_at)
    {
        let axis = |v:i16| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
        return (6, axis(p.axes[0]), axis(p.axes[1]));
    }
    (6, x, y)
}

const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(30);
const CURSOR_EXCHANGE_TIMEOUT: Duration = Duration::from_millis(45);

#[derive(Default)]
struct CursorMaps {
    visible: Option<(String, LegacyMap)>,
    hidden: Option<(String, LegacyMap)>,
}
impl CursorMaps {
    // Compile the two exact configured base keys from the loaded document
    // outside the Input lock. Never borrow a title/layer/default, nor
    // introduce keyboard/mouse output in this transient controller route.
    fn compile(doc: Option<&LayoutDocument>) -> Self {
        let Some(doc) = doc else { return Self::default() };
        let Ok(options) = doc.cursor_action_sets() else { return Self::default() };
        let compile = |side| {
            let key = options.target(side)?;
            let map = doc.legacy_map_for_set(Some(key), &[])?;
            map.0.values().flatten().all(|o|
                matches!(o, Output::Pad(_) | Output::Unassigned))
                .then(|| (key.to_owned(), map))
        };
        Self { visible: compile(CursorVisibility::Visible), hidden: compile(CursorVisibility::Hidden) }
    }

    fn any(&self) -> bool { self.visible.is_some() || self.hidden.is_some() }

    fn resolve(&self, policy: &CursorSetPolicy) -> Option<&LegacyMap> {
        let (key, map) = if policy.visible { self.visible.as_ref()? } else { self.hidden.as_ref()? };
        (key == &policy.key).then_some(map)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CursorScope {
    instance: u64, revision: u64, digest: String, seat: LegacySeat,
}
impl CursorScope {
    fn matches(&self, doc: &InputActionDocument, seat: LegacySeat) -> bool {
        self.instance == doc.instance && self.revision == doc.revision
            && self.digest == doc.sha256 && self.seat == seat
    }

    fn query(&self, delivered: Option<u64>) -> Option<CursorSetExchange> {
        let LegacySeat::Shared { slot, device_id, connection } = self.seat else { return None };
        let q = CursorSetExchange { instance:self.instance, revision:self.revision,
            digest:self.digest.clone(), device:device_id, slot:u8::try_from(slot).ok()?,
            connection, delivered };
        q.valid().then_some(q)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CursorTicket {
    scope: CursorScope, epoch: u64, sent: Instant, query: CursorSetExchange,
}
struct CursorInstalled {
    serial: u64, until: Instant, visible: bool, key: String,
}
#[derive(Default)]
struct CursorPoll {
    scope: Option<CursorScope>,
    epoch: u64,
    pending: Option<CursorTicket>,
    last_start: Option<Instant>,
    installed: Option<CursorInstalled>,
    // Same connection's deliberate game operation wins even if its set or
    // layer change is a no-op. No inherited override on a new connection.
    manual: BTreeSet<LegacySeat>,
}
impl CursorPoll {
    fn invalidate(&mut self) -> bool {
        let was_installed = self.installed.take().is_some();
        if self.scope.take().is_some() || was_installed {
            // Keep the actual in-flight slot occupied until that call returns.
            // The generation retires the reply even if the same scope reappears.
            self.epoch = self.epoch.saturating_add(1);
        }
        was_installed
    }
    fn remaining(&self, now: Instant) -> Duration {
        self.last_start.map_or(Duration::ZERO, |start|
            CURSOR_POLL_INTERVAL.saturating_sub(now.saturating_duration_since(start)))
    }
}

enum CursorBegin {
    Idle,
    Wait(Duration),
    Send(CursorTicket),
}

/// State of the supported revisioned InputLayout response path. A transport
/// receipt is deliberately separate from what a later game poll observes.
#[derive(Default)]
pub(crate) struct RevisionedInputLayout {
    known_revision: Option<u64>,
    ack: Option<u64>,
}

impl RevisionedInputLayout {
    pub(crate) fn request(&self) -> Request {
        Request::InputLayout {
            known_revision: self.known_revision,
        }
    }

    pub(crate) fn accept_reply(&mut self, reply: Option<Reply>) -> bool {
        match reply {
            Some(Reply::InputLayout {
                revision,
                bindings,
                source,
            }) => {
                let has = replace(&bindings, &source);
                let mut s = st();
                s.load_state = if has {
                    LoadState::Loaded
                } else {
                    LoadState::Absent
                };
                drop(s);
                LOAD_CV.notify_all();
                self.known_revision = Some(revision);
                self.ack = Some(revision);
                true
            }
            Some(Reply::Ok) => true,
            _ => false,
        }
    }
}

/// Start the launch-scoped refresh worker. IPC and compilation stay off the
/// game's input thread. A loaded layout and an empty layout both carry a revision.
pub(crate) fn load() {
    if !crate::pads::steam_input_enabled() {
        let mut s = st();
        s.clear_actions();
        if !s.disabled_logged {
            s.disabled_logged = true;
            crate::log!("input: Steam Input disabled for this game");
        }
        return;
    }
    let Some(issued) = crate::ipc::target() else {
        cursor_poll_stop();
        return;
    };
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        {
            let mut s = st();
            s.load_state = LoadState::Loading;
        }
        let cursor_carrier = crate::ipc::CursorCarrier::new(issued);
        let spawned = std::thread::Builder::new().name("controller-layout".into()).spawn(move || {
            struct AbortGuard(bool);
            impl Drop for AbortGuard {
                fn drop(&mut self) {
                    cursor_poll_stop();
                    if !self.0 {
                        let mut s = st();
                        if matches!(s.load_state, LoadState::Loading) {
                            s.load_state = LoadState::TransientError;
                        }
                        LOAD_CV.notify_all();
                    }
                }
            }
            let mut guard = AbortGuard(false);
            let mut layout = RevisionedInputLayout::default();
            loop {
                let reply = crate::ipc::request(layout.request());
                match layout.accept_reply(reply) {
                    true => {}
                    false if layout.known_revision.is_none() => {
                        // Older Aurora builds only answer the legacy request.
                        match crate::ipc::request(Request::InputConfig) {
                            Some(Reply::InputConfig { bindings, source }) => {
                                let has = replace(&bindings, &source);
                                let mut s = st();
                                s.load_state = if has { LoadState::Loaded } else { LoadState::Absent };
                                drop(s);
                                LOAD_CV.notify_all();
                                guard.0 = true;
                                break;
                            }
                            _ => {
                                let mut s = st();
                                s.load_state = LoadState::TransientError;
                                drop(s);
                                LOAD_CV.notify_all();
                            }
                        }
                    }
                    false => {
                        // Stop keyboard/mouse output if the session disappeared.
                        replace("", "");
                        let mut s = st();
                        s.load_state = LoadState::TransientError;
                        drop(s);
                        LOAD_CV.notify_all();
                        layout = RevisionedInputLayout::default();
                    }
                }
                if let Some(revision) = layout.ack
                    && matches!(crate::ipc::request(Request::InputLayoutApplied { revision }), Some(Reply::Ok))
                {
                    layout.ack = None;
                }
                if let Some(revision) = layout.known_revision {
                    let need_context = {
                        let s = st();
                        (s.bindings.is_some() || s.legacy_map_generation.is_some()) && s.action_document.is_none()
                    };
                    if need_context
                        && let Some(Reply::InputActionContext { instance, layout_sha256 }) =
                            crate::ipc::request(Request::InputActionContext { revision })
                        && instance != 0
                        && layout_sha256.len() == 64
                        && layout_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        let mut s = st();
                        if s.bindings.is_some() || s.legacy_map_generation.is_some() {
                            s.action_document = Some(InputActionDocument { instance, revision, sha256: layout_sha256 });
                            poll(&mut s);
                            for (device, (observed_at, seat)) in std::mem::take(&mut s.early_action_observations) {
                                if observed_at.elapsed() <= Duration::from_millis(750)
                                    && s.native_readback_seat(device) == Some(seat) {
                                    s.queue_action_readback((1u64 << 32) | u64::from(device), observed_at);
                                }
                            }
                        }
                    }
                    let batch = {
                        let mut s = st();
                        // Read current connections before draining. An observed
                        // unplug removes that device's pending observation.
                        poll(&mut s);
                        std::mem::take(&mut s.action_outbox)
                    };
                    let legacy_batch = {
                        let mut s = st();
                        s.take_legacy_readbacks()
                    };
                    for observation in legacy_batch {
                        let _ = crate::ipc::request(Request::InputActionObserved(observation));
                    }
                    for (device, pending) in batch {
                        if pending.at.elapsed() > Duration::from_millis(750)
                            || !st().native_readback_current(&pending) { continue; }
                        if crate::ipc::request(Request::InputActionObserved(pending.observation.clone())).is_none() {
                            let mut s = st();
                            poll(&mut s);
                            // A mouse layer released, or its controller reconnected, while
                            // the request was outside the lock. Never reinstall its receipt.
                            if s.native_readback_current(&pending) {
                                s.action_outbox.entry(device).or_insert(pending);
                            }
                        }
                    }
                }
                #[cfg(target_os="linux")]
                {
                    let doc={let s=st();s.action_document.as_ref().filter(|d|
                        !s.stopped && crate::pads::steam_input_enabled() && s.analog_document_digest.as_deref()==Some(d.sha256.as_str()))
                        .cloned()};
                    if let Some(doc)=doc{native_right::prepare(&doc);}
                }
                cursor_refresh_window(cursor_carrier.as_ref());
            }
        });
        if spawned.is_err() {
            let mut s = st();
            s.load_state = LoadState::TransientError;
            LOAD_CV.notify_all();
        }
    });
}

fn active_bindings(s: &Input) -> Option<&Bindings> {
    if s.stopped {
        return None;
    }
    s.bindings
        .as_ref()
        .filter(|b| !b.presets.is_empty())
        .or_else(|| s.manifest_bindings.as_ref().filter(|b| !b.presets.is_empty()))
}

fn replace(text: &str, source: &str) -> bool {
    let doc = LayoutDocument::parse(text).ok();
    let bindings = doc.as_ref().and_then(Bindings::compile);
    let cursor_maps = CursorMaps::compile(doc.as_ref());
    let analog_digest = doc.as_ref().map(analog_document_digest);
    let has = bindings.as_ref().is_some_and(|b| !b.presets.is_empty());
    let mut state = st();
    state.cursor_revoke();
    state.cursor_maps = cursor_maps;
    state.legacy_document = doc;
    state.polled = None;
    state.action_document = None;
    #[cfg(target_os="linux")]
    {
        if let Some((e,_))=state.native_seat.take(){state.active.remove(&native_right::handle(e));}
        state.native_probe=None; native_right::retire();
    }
    state.analog_reader.retire();
    state.analog_document_digest = analog_digest;
    state.action_outbox.clear();
    state.early_action_observations.clear();
    // Interned handles and game-selected active set/layers survive reloads.
    state.replace_game_bindings(bindings);
    state.publish_legacy(true);
    if !source.is_empty() {
        crate::log!("input: loaded controller layout from {source}");
    }
    has
}

fn has_bindings(s: &Input) -> bool {
    active_bindings(s).is_some()
}

/// Read the pads (pads.rs asks empty XInput slots only once a second).
fn poll(s: &mut Input) -> bool {
    if s.stopped || !crate::pads::steam_input_enabled() {
        s.clear_actions();
        return false;
    }
    s.analog_reader.expire(Instant::now());
    if s.polled.is_none_or(|t| t.elapsed() >= Duration::from_millis(2)) {
        s.polled = Some(Instant::now());
        s.replace_pads(crate::pads::steam_input_pads());
        #[cfg(target_os="linux")]
        {
            // A real, uniquely scoped supplemental reader only when there is
            // no independent ordinary pad to duplicate or guess an identity for.
            let now=Instant::now();
            if !s.pads.iter().all(Option::is_none) || s.native_probe.is_none_or(|at|now.duration_since(at)>=Duration::from_millis(8)) {
            s.native_probe=Some(now);
            let next=s.pads.iter().all(Option::is_none).then(||s.action_document.as_ref())
                .flatten().filter(|d|s.analog_document_digest.as_deref()==Some(d.sha256.as_str()))
                .and_then(native_right::seat);
            if next!=s.native_seat {
                if let Some((epoch,_))=s.native_seat {s.active.remove(&native_right::handle(epoch));}
                s.native_seat=next;
            }
            }
        }
    }
    true
}

// Service the transient cursor route during the existing layout worker's
// refresh interval. Ordinary and explicitly selected mappings stay on their
// original path. No worker is started for this feature.
fn cursor_refresh_window(carrier: Option<&crate::ipc::CursorCarrier>) {
    let period = Duration::from_millis(500);
    let end = Instant::now() + period;
    loop {
        if Instant::now() >= end { break; }
        let delay = carrier.filter(|c| c.current())
            .filter(|_| st().cursor_candidate().is_some())
            .and_then(|c| cursor_poll_step(|q, budget| {
                let remaining = end.saturating_duration_since(Instant::now());
                c.exchange(q, remaining.min(budget))
            }));
        if delay.is_none() { cursor_poll_stop(); }
        let left = end.saturating_duration_since(Instant::now());
        std::thread::sleep(delay.unwrap_or(left).max(Duration::from_millis(1)).min(left));
    }
}

struct CursorFlightGuard {
    ticket: CursorTicket,
    armed: bool,
}
impl Drop for CursorFlightGuard {
    fn drop(&mut self) {
        if !self.armed { return; }
        let mut s=st();
        if s.cursor.pending.as_ref()==Some(&self.ticket) {
            s.cursor.pending=None;
            s.cursor_revoke();
        }
    }
}

/// Background-only single-flight exchange. Return Some(delay) for the next
/// bounded opportunity, None when there is no admitted scope or a call is
/// already outstanding. Neither return is an action/readback receipt.
pub(crate) fn cursor_poll_step(exchange: impl FnOnce(&CursorSetExchange,Duration)->Option<CursorSetPolicy>)
    -> Option<Duration> {
    let begin = {
        let mut s=st();
        // Obtain the current actual seat on this background step, not a
        // sample cached by the normal game's two-millisecond polling path.
        s.polled=None;
        if !poll(&mut s) { return None; }
        s.cursor_begin(Instant::now(),crate::pads::pop_cursor_delivery,&mut crate::pads::clear_cursor_route)
    };
    let ticket = match begin {
        CursorBegin::Idle => return None,
        CursorBegin::Wait(delay) => return Some(delay),
        CursorBegin::Send(ticket) => ticket,
    };
    let mut flight=CursorFlightGuard {ticket,armed:true};
    // No Input or Legacy lock held across the real authenticated exchange.
    let reply=exchange(&flight.ticket.query,CURSOR_EXCHANGE_TIMEOUT);
    let next = {
        let mut s=st();
        // Refresh genuine input state after the round trip; a disappeared
        // or changed endpoint cannot receive a late policy.
        s.polled=None;
        let live=poll(&mut s);
        let now=Instant::now();
        s.cursor_finish(&flight.ticket,reply,now,&mut crate::pads::clear_cursor_route,
            |seat,serial,until,map| crate::pads::set_cursor_route(seat,serial,until,||Some(map)));
        (live && s.cursor_candidate().is_some()).then(||
            s.cursor.remaining(now).max(Duration::from_millis(1)))
    };
    flight.armed=false;
    next
}

/// The actual transport owner must revoke on disconnect/stop rather than
/// leaving a last response live, even when no subsequent exchange is made.
pub(crate) fn cursor_poll_stop() { st().cursor_revoke(); }

// Action getters and setters can run without an intervening RunFrame.
// Do not recreate an override for a disconnected controller.
fn action_input(handle: u64) -> Option<MutexGuard<'static, Input>> {
    let mut s = st();
    if !poll(&mut s) {return None;}
    #[cfg(target_os="linux")]
    if handle!=ALL && s.native_seat.is_some_and(|(e,_)|native_right::handle(e)==handle){return Some(s);}
    if handle != ALL && slot_for(&s.pads, handle).is_none() {
        return None;
    }
    Some(s)
}

fn named(names: &[String], handle: u64) -> Option<&String> {
    names.get(usize::try_from(handle.checked_sub(1)?).ok()?).filter(|n| !n.is_empty())
}

fn intern(list: &mut Vec<String>, name: &str) -> u64 {
    if name.is_empty() { return 0; }
    match list.iter().position(|n| n == name) {
        Some(i) => i as u64 + 1,
        None => {
            list.push(name.to_string());
            list.len() as u64
        }
    }
}

fn pad_handle(index: usize, pad: SteamInputPad) -> u64 {
    if pad.device_id == 0 { index as u64 + 1 } else { (1u64 << 32) | u64::from(pad.device_id) }
}

fn slot_for(pads: &[Option<SteamInputPad>; 4], handle: u64) -> Option<usize> {
    pads.iter().enumerate().find_map(|(i, p)| p.filter(|p| pad_handle(i, *p) == handle).map(|_| i))
}

fn current_slot(handle: u64) -> Option<usize> {
    let mut s = st();
    poll(&mut s);
    slot_for(&s.pads, handle)
}

const ALL: u64 = u64::MAX;
// Set handles are one-based. Zero means invalid; a layer activated before any
// explicit base set applies to the layout default, never whichever name was interned first.
const IMPLICIT_SET: u64 = u64::MAX;
const MAX_ACTIVE_LAYERS: usize = 16; // STEAM_INPUT_MAX_ACTIVE_LAYERS in ISteamInput.

#[derive(Clone, Copy)]
enum ActionUpdate {
    Set(u64),
    Activate(u64),
    Deactivate(u64),
    ClearLayers,
}

impl Input {
    // Only the actual unique shared endpoint, with a scoped document and
    // no explicit set/layer ownership on that connection, can offer a query.
    fn cursor_candidate(&self) -> Option<(&InputActionDocument, LegacySeat)> {
        if self.stopped || !self.cursor_maps.any() || self.cursor.epoch == u64::MAX {
            return None;
        }
        let doc = self.action_document.as_ref()?;
        let mut shared = self.pads.iter().flatten().filter_map(|pad| match pad.legacy_seat {
            Some(seat @ LegacySeat::Shared {..}) => Some((seat,pad.device_id)),
            _ => None,
        });
        let (seat, reported_device) = shared.next()?;
        let LegacySeat::Shared { slot,device_id,connection } = seat else {return None};
        // Count all shared candidates before testing validity. A second
        // malformed/ambiguous seat is not permission to choose the first.
        if shared.next().is_some() || slot>=4 || device_id==0 || connection==0 || reported_device!=device_id
            || self.pads.iter().flatten().filter(|p| p.device_id == device_id).count() != 1
            || self.cursor.manual.contains(&seat) || self.legacy_active.contains_key(&seat) {
            return None;
        }
        Some((doc, seat))
    }

    fn cursor_revoke_with(&mut self, clear: &mut impl FnMut()) {
        if self.cursor.invalidate() { clear(); }
    }
    fn cursor_revoke(&mut self) { self.cursor_revoke_with(&mut crate::pads::clear_cursor_route); }

    fn cursor_refresh_with(&mut self, now: Instant, clear: &mut impl FnMut()) {
        let changed = self.cursor.scope.as_ref().is_some_and(|old|
            self.cursor_candidate().is_none_or(|(doc,seat)| !old.matches(doc,seat)));
        let expired = self.cursor.installed.as_ref().is_some_and(|route| now >= route.until);
        if changed || expired { self.cursor_revoke_with(clear); }
    }

    fn cursor_begin(&mut self, now: Instant, mut pop: impl FnMut(LegacySeat)->Option<u64>,
        clear: &mut impl FnMut()) -> CursorBegin {
        self.cursor_refresh_with(now,clear);
        let Some((doc,seat)) = self.cursor_candidate() else { return CursorBegin::Idle };
        if self.cursor.pending.is_some() { return CursorBegin::Idle; }
        let delay = self.cursor.remaining(now);
        if !delay.is_zero() { return CursorBegin::Wait(delay); }
        let scope = CursorScope {instance:doc.instance,revision:doc.revision,digest:doc.sha256.clone(),seat};
        // Acknowledgment is consumed only for an admitted query, only from
        // the actual changed payload delivery of this installed serial.
        let delivered = self.cursor.installed.as_ref().and_then(|active|
            pop(seat).filter(|serial| *serial == active.serial));
        let Some(query) = scope.query(delivered) else {
            self.cursor_revoke_with(clear);
            return CursorBegin::Idle;
        };
        self.cursor.scope = Some(scope.clone());
        let ticket = CursorTicket {scope,epoch:self.cursor.epoch,sent:now,query};
        self.cursor.last_start = Some(now);
        self.cursor.pending = Some(ticket.clone());
        CursorBegin::Send(ticket)
    }

    fn cursor_finish(&mut self, ticket: &CursorTicket, reply: Option<CursorSetPolicy>, now: Instant,
        clear: &mut impl FnMut(), install: impl FnOnce(LegacySeat,u64,Instant,LegacyMap)->bool) {
        if self.cursor.pending.as_ref() != Some(ticket) { return; }
        self.cursor.pending = None;
        self.cursor_refresh_with(now,clear);
        let same = self.cursor.epoch == ticket.epoch && self.cursor.scope.as_ref() == Some(&ticket.scope)
            && self.cursor_candidate().is_some_and(|(doc,seat)| ticket.scope.matches(doc,seat));
        if !same { return; }
        let Some(policy) = reply else { self.cursor_revoke_with(clear); return };
        let Some(until) = policy.until(ticket.sent,now) else { self.cursor_revoke_with(clear); return };
        // Serial reuse for a different visibility/key must not extend the
        // old route (pads.rs may reuse an existing live serial's route).
        if self.cursor.installed.as_ref().is_some_and(|active| policy.serial < active.serial
            || (active.serial == policy.serial
                && (active.visible != policy.visible || active.key != policy.key))) {
            self.cursor_revoke_with(clear);
            return;
        }
        let Some(map) = self.cursor_maps.resolve(&policy).cloned() else {
            self.cursor_revoke_with(clear);
            return;
        };
        if !install(ticket.scope.seat,policy.serial,until,map) {
            self.cursor_revoke_with(clear);
            return;
        }
        self.cursor.installed=Some(CursorInstalled {serial:policy.serial,until,visible:policy.visible,key:policy.key});
    }

    // Retire only runtime state. Names, saved layouts and the game's
    // manifest must remain intact across controller changes.
    fn clear_actions(&mut self) {
        self.cursor_revoke();
        self.cursor.manual.clear();
        self.active.clear();
        self.action_document = None;
        #[cfg(target_os="linux")]
        {self.native_seat=None;self.native_probe=None;native_right::retire();}
        self.analog_reader.retire();
        self.action_outbox.clear();
        self.early_action_observations.clear();
        self.pads = [None; 4];
        self.polled = None;
        self.cal = None;
        self.legacy_active.clear();
        self.publish_legacy(false);
    }

    fn replace_pads(&mut self, next: [Option<SteamInputPad>; 4]) {
        // A physical connection can move between game-visible slots. Its SDK
        // handle alone is not a lifetime: either backend can replace a pad
        // between polls without ever exposing an empty frame.
        for (index, old) in self.pads.iter().enumerate() {
            if let Some(pad) = *old {
                let handle = pad_handle(index, pad);
                let mut owners = next.iter().enumerate().filter_map(|(i, p)|
                    p.filter(|candidate| pad_handle(i, *candidate) == handle));
                if owners.next().is_none_or(|candidate| candidate.legacy_seat != pad.legacy_seat)
                    || owners.next().is_some() {
                    // Keep the game's broadcast default and other pads' manual mappings.
                    self.active.remove(&handle);
                    self.action_outbox.remove(&pad.device_id);
                    self.early_action_observations.remove(&pad.device_id);
                }
            }
        }
        self.pads = next;
        if self.analog_reader.latest.as_ref().is_some_and(|read|
            self.shared_analog_seat((1u64 << 32) | u64::from(read.scope.device))
                .is_none_or(|seat| !read.scope.seat_matches(seat))) {
            self.analog_reader.retire();
        }
        self.cursor.manual.retain(|seat| next.iter().flatten().any(|pad| pad.legacy_seat == Some(*seat)));
        if self.cursor.scope.is_some() {
            self.cursor_refresh_with(Instant::now(),&mut crate::pads::clear_cursor_route);
        }
        let old_count = self.legacy_active.len();
        self.legacy_active.retain(|seat, _|
            next.iter().flatten().any(|pad| pad.legacy_seat == Some(*seat)));
        if old_count != self.legacy_active.len() {
            self.publish_legacy(false);
        }
    }

    fn action_state(&self, handle: u64) -> Option<&(u64, Vec<u64>)> {
        self.active.get(&handle).or_else(|| self.active.get(&ALL))
    }

    fn cursor_manual_for(&mut self, handle:u64, clear:&mut impl FnMut()) {
        // A game-owned action operation is authoritative even without an
        // output-map diff. Retire the transient policy before changing the
        // manually selected set/layers and keep that same physical seat
        // manual until the observed connection ends.
        let mut preempt=false;
        for (slot,pad) in self.pads.iter().copied().enumerate() {
            let Some(pad)=pad else {continue};
            if handle!=ALL && pad_handle(slot,pad)!=handle {continue;}
            if let Some(seat @ LegacySeat::Shared {..})=pad.legacy_seat {
                self.cursor.manual.insert(seat);
                preempt |= self.cursor.scope.as_ref().is_some_and(|scope| scope.seat==seat);
            }
        }
        if preempt { self.cursor_revoke_with(clear); }
    }

    fn update_actions(&mut self, handle: u64, update: ActionUpdate) {
        use ActionUpdate::*;
        if let Activate(layer) = update
            && let Some(name) = named(&self.sets, layer)
            && let Some(b) = active_bindings(self).filter(|b| b.private_layers.contains_key(name))
        {
            // A rejected private activation is not a manual switch. In a
            // broadcast the unchanged controllers keep their own transient
            // routes; a late pad can still inherit an admitted native default.
            let native_fits = |h| b.layer_fits(name, b.base_key(&self.sets,
                self.action_state(h).map_or(IMPLICIT_SET, |s| s.0), false));
            let seats: [Option<u64>; 4] = std::array::from_fn(|i| {
                let pad = self.pads[i]?;
                let h = pad_handle(i, pad);
                if handle != ALL && handle != h { return None; }
                let legacy_fits = pad.legacy_seat.is_some_and(|seat| b.layer_fits(name,
                    b.base_key(&self.sets, self.legacy_active.get(&seat).map_or(IMPLICIT_SET, |s| s.0), true)));
                (native_fits(h) || legacy_fits).then_some(h)
            });
            if !native_fits(handle) && seats.iter().all(Option::is_none)
                && !(handle == ALL && self.active.keys().any(|h| native_fits(*h))) { return; }
            for h in seats.into_iter().flatten() {
                self.cursor_manual_for(h, &mut crate::pads::clear_cursor_route);
            }
        } else {
            self.cursor_manual_for(handle, &mut crate::pads::clear_cursor_route);
        }
        self.analog_reader.retire(); // never carry an effective action across accepted changes
        // https://partner.steamgames.com/doc/features/steam_controller/action_set_layers
        let game = self.bindings.as_ref().filter(|b| !b.presets.is_empty());
        let native = game.or(self.manifest_bindings.as_ref());
        let names = &self.sets;
        let admitted = |base, legacy| match update {
            Activate(layer) => native.is_none_or(|b|
                named(names, layer).is_some_and(|name| b.layer_fits(name, b.base_key(names, base, legacy)))),
            _ => true,
        };
        let apply = |(current, layers): &mut (u64, Vec<u64>), legacy| match update {
            Set(set) if *current != set => {
                *current = set;
                layers.clear();
            }
            Activate(layer) if layer != 0 && admitted(*current, legacy) && layers.len() < MAX_ACTIVE_LAYERS && !layers.contains(&layer) => layers.push(layer),
            Deactivate(layer) => layers.retain(|&l| l != layer),
            ClearLayers => layers.clear(),
            _ => {}
        };
        let activating = matches!(update, Set(_) | Activate(_));
        if handle == ALL {
            // Keep the shared default and each controller's overrides in sync.
            // A set change clears only the controllers switching sets.
            if activating && admitted(IMPLICIT_SET, false) {
                self.active.entry(ALL).or_insert((IMPLICIT_SET, Vec::new()));
            }
            // Each controller can have a different base than the broadcast default.
            self.active.values_mut().for_each(|state| apply(state, false));
        } else if let Some(state) = self.active.get_mut(&handle) {
            apply(state, false);
        } else if let Some(mut state) = self.active.get(&ALL).cloned().or_else(|| activating.then(|| (IMPLICIT_SET, Vec::new()))) {
            // A first per-device edit inherits the last broadcast, including layers.
            if admitted(state.0, false) {
                apply(&mut state, false);
                self.active.insert(handle, state);
            }
        }
        let mut changed = false;
        for (slot, pad) in self.pads.iter().copied().enumerate() {
            let Some(pad) = pad else { continue };
            if handle != ALL && pad_handle(slot, pad) != handle { continue; }
            let Some(seat) = pad.legacy_seat else { continue };
            if let Some(selection) = self.legacy_active.get_mut(&seat) {
                let previous = selection.clone();
                apply(selection, true);
                changed |= *selection != previous;
            } else if activating && admitted(IMPLICIT_SET, true) {
                let mut selection = (IMPLICIT_SET, Vec::new());
                apply(&mut selection, true);
                self.legacy_active.insert(seat, selection);
                changed = true;
            }
        }
        if changed {
            self.publish_legacy(false);
        }
    }

    fn retain_layers<'a>(states: impl Iterator<Item = &'a mut (u64, Vec<u64>)>, names: &[String],
        bindings: Option<&Bindings>, previous: Option<&Bindings>, legacy: bool) {
        for (base, layers) in states {
            layers.retain(|h| named(names, *h).is_some_and(|name| bindings.is_some_and(|b| {
                // An old handle or an early unclassified request cannot acquire
                // a new private owner by reusing its name on reload.
                b.layer_fits(name, b.base_key(names, *base, legacy))
                    && b.private_layers.get(name) == previous.and_then(|old| old.private_layers.get(name))
            })));
        }
    }

    fn replace_game_bindings(&mut self, next: Option<Bindings>) {
        let previous = std::mem::replace(&mut self.bindings, next);
        let native = self.bindings.as_ref().or(self.manifest_bindings.as_ref());
        let old_native = previous.as_ref().or(self.manifest_bindings.as_ref());
        Self::retain_layers(self.active.values_mut(), &self.sets, native, old_native, false);
        if self.bindings.is_none() { self.legacy_active.clear(); }
        Self::retain_layers(self.legacy_active.values_mut(), &self.sets,
            self.bindings.as_ref(), previous.as_ref(), true);
    }

    fn legacy_mapping(&self, doc: &LayoutDocument, base: u64, layers: &[u64]) -> LegacyMap {
        let base = if base == IMPLICIT_SET { None } else {
            let Some(name) = named(&self.sets, base) else { return LegacyMap::default() };
            Some(name.as_str())
        };
        let layers: Vec<_> = layers.iter().filter_map(|handle| named(&self.sets, *handle))
            .map(String::as_str).collect();
        doc.legacy_map_for_set(base, &layers).unwrap_or_default()
    }

    fn publish_legacy(&mut self, layout_changed: bool) {
        if !layout_changed && self.legacy_document.is_none() && self.legacy_map_generation.is_none() {
            return;
        }
        // Real publication itself clears pads' transient route. Retire the
        // corresponding local serial/in-flight generation before publishing.
        self.cursor_revoke();
        let document = self.legacy_document.as_ref().filter(|_| !self.stopped && crate::pads::steam_input_enabled());
        let default = document.map(LayoutDocument::legacy_map).unwrap_or_default();
        let maps = document.map(|doc| self.legacy_active.iter().map(|(&seat, (base, layers))|
            (seat, self.legacy_mapping(doc, *base, layers))).collect()).unwrap_or_default();
        self.legacy_map_generation = crate::pads::publish_legacy_maps(default, maps, layout_changed);
    }

    // The authenticated shared seat is the only path which can attribute a
    // native game observation to a host controller. Neither an XInput index
    // nor a recycled SDK handle proves who made the original operation.
    fn native_readback_seat(&self, device: u32) -> Option<LegacySeat> {
        let mut candidates = self.pads.iter().flatten().filter(|p| p.device_id == device);
        let seat = candidates.next()?.legacy_seat?;
        match seat {
            LegacySeat::Shared { slot, device_id, connection } if slot < 4 && device != 0
                && device_id == device && connection != 0 && candidates.next().is_none() => Some(seat),
            _ => None,
        }
    }

    fn native_readback_current(&self, pending: &PendingNativeReadback) -> bool {
        let obs = &pending.observation;
        !self.stopped && self.native_readback_seat(obs.device) == Some(pending.seat)
            && self.action_document.as_ref().is_some_and(|doc| doc.instance == obs.instance
                && doc.revision == obs.revision && doc.sha256 == obs.layout_sha256)
            && self.action_outbox.get(&obs.device)
                .is_none_or(|newer| newer.observation.sequence <= obs.sequence)
    }

    /// Reconstruct the effective state from the post-operation mixer, not the
    /// requested handle or the presence of a loaded document. Anonymous
    /// XInput slots have no independently linkable controller generation.
    fn queue_action_readback(&mut self, handle: u64, observed_at: Instant) {
        let stamp = self.action_document.clone();
        let Some(bindings) = self.bindings.as_ref().filter(|b| !b.presets.is_empty()) else { return };
        for (slot, pad) in self.pads.into_iter().enumerate().filter_map(|(n, p)| Some((n, p?))) {
            let Some(seat) = self.native_readback_seat(pad.device_id) else { continue };
            let derived = pad_handle(slot, pad);
            if handle != ALL && derived != handle { continue; }
            let Some(stamp) = stamp.as_ref() else {
                self.early_action_observations.insert(pad.device_id, (observed_at, seat));
                continue;
            };
            let Some((base, active_layers)) = self.action_state(derived) else { continue };
            let set = if *base == IMPLICIT_SET {
                bindings.first.clone()
            } else {
                named(&self.sets, *base).filter(|name|
                    bindings.presets.contains_key(*name) && !bindings.layers.contains(*name)).cloned()
            };
            let layers: Vec<_> = active_layers.iter()
                .filter_map(|n| named(&self.sets, *n))
                .filter(|name| bindings.layer_fits(name, set.as_deref()))
                .cloned().collect();
            let Some(sequence) = self.action_sequence.checked_add(1) else { return };
            let next = InputActionObservation {
                instance: stamp.instance, revision: stamp.revision, layout_sha256: stamp.sha256.clone(),
                device: pad.device_id, sequence, api: InputActionApi::Native, set, layers,
            };
            if next.well_formed() {
                self.action_sequence = sequence;
                self.action_outbox.insert(pad.device_id,
                    PendingNativeReadback { at: observed_at, seat, observation: next });
            }
        }
    }

    fn take_legacy_readbacks(&mut self) -> Vec<InputActionObservation> {
        let (Some(stamp), Some(map_generation)) = (&self.action_document, self.legacy_map_generation)
            else { return Vec::new(); };
        if self.stopped || !crate::pads::steam_input_enabled() { return Vec::new(); }
        crate::pads::take_legacy_observations(map_generation).into_iter().flatten().filter_map(|sample| {
            if sample.map_generation != map_generation || sample.observed_at.elapsed() > Duration::from_millis(750) {
                return None;
            }
            self.action_sequence = self.action_sequence.checked_add(1)?;
            let observed = InputActionObservation {
                instance: stamp.instance, revision: stamp.revision, layout_sha256: stamp.sha256.clone(),
                device: sample.device, sequence: self.action_sequence,
                api: InputActionApi::Legacy { slot: sample.slot, connection: sample.connection },
                set: None, layers: Vec::new(),
            };
            observed.well_formed().then_some(observed)
        }).collect()
    }

    fn replace_manifest_bindings(&mut self, mut next: Option<Bindings>) {
        // A fallback game manifest cannot vouch for an Aurora-authored scope.
        if let Some(b) = &mut next {
            b.private_layers.values_mut().for_each(|scope| *scope = ActionLayerScope::Unverified);
        }
        let previous = std::mem::replace(&mut self.manifest_bindings, next);
        if self.bindings.is_none() {
            Self::retain_layers(self.active.values_mut(), &self.sets, self.manifest_bindings.as_ref(),
                previous.as_ref(), false);
        }
    }

    fn reported_layers(&self, handle: u64) -> &[u64] {
        // GetActiveActionSetLayers callers provide exactly MAX_ACTIVE_LAYERS slots.
        self.action_state(handle).map_or(&[], |(_, layers)| &layers[..layers.len().min(MAX_ACTIVE_LAYERS)])
    }
}

/// The pad, the active set's name, active layers, and calibration context for a controller.
fn context(s: &mut Input, handle: u64) -> Option<(Pad, bool, PadCalibration, String, Vec<String>)> {
    if !poll(s) { return None; }
    context_current(s, handle)
}

fn context_current(s: &mut Input, handle: u64) -> Option<(Pad, bool, PadCalibration, String, Vec<String>)> {
    let mut entry = s.pads.get(slot_for(&s.pads, handle)?).copied().flatten()?;
    let c = cal(s);
    if !entry.calibrated && c.nintendo_layout {
        entry.pad.buttons = pads_shm::swap_nintendo_buttons(entry.pad.buttons);
    }
    let (set_name, layers) = match s.action_state(handle) {
        Some((set, layers)) => {
            let base = if *set == IMPLICIT_SET { String::new() } else { named(&s.sets, *set)?.clone() };
            (base, layers.iter().filter_map(|h| named(&s.sets, *h).cloned()).collect())
        }
        None => (String::new(), Vec::new()),
    };
    Some((entry.pad, entry.calibrated, c, set_name, layers))
}

// ----------------------------------------------------------------- exports

extern "C" fn shutdown(_t: This) -> bool {
    let mut s = st();
    s.stopped = true;
    s.clear_actions();
    true
}

extern "C" fn init(_t: This) -> bool {
    {
        let mut s = st();
        s.stopped = false;
        s.publish_legacy(false);
    }
    load();
    true
}

extern "C" fn run_frame(_t: This) {
    poll(&mut st());
}

extern "C" fn set_manifest_path(_t: This, path: *const c_char) -> bool {
    let p = unsafe { text(path) };
    if p.is_empty() {
        return false;
    }
    let parsed = load_bindings_from_manifest(&p);
    let mut s = st();
    s.analog_reader.retire();
    if let Some(b) = parsed {
        crate::log!("input: loaded fallback bindings from manifest {p}: {} group(s), {} set(s)/layer(s)", b.groups.len(), b.presets.len());
        s.manifest_path = Some(p);
        s.replace_manifest_bindings(Some(b));
        s.polled = None;
        LOAD_CV.notify_all();
        true
    } else {
        s.manifest_path = Some(p);
        s.replace_manifest_bindings(None);
        false
    }
}

extern "C" fn connected(_t: This, out: *mut u64) -> i32 {
    if !crate::pads::steam_input_enabled() {
        st().clear_actions();
        return 0;
    }
    load();
    let mut s = st();
    // Avoid returning 0 on the very first frame right after Init() while the
    // background IPC fetch is still in flight.
    if s.stopped {
        return 0;
    }
    if !has_bindings(&s) && matches!(s.load_state, LoadState::Loading) && !s.waited_once {
        s.waited_once = true;
        let deadline = Instant::now() + Duration::from_millis(400);
        while !has_bindings(&s) && matches!(s.load_state, LoadState::Loading) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else { break };
            let (guard, timeout) = LOAD_CV.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner());
            s = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
    if !has_bindings(&s) {
        return 0;
    }
    poll(&mut s);
    let mut n = 0;
    for (i, p) in s.pads.iter().enumerate() {
        if let Some(p) = p {
            if !out.is_null() {
                unsafe { out.add(n).write_unaligned(pad_handle(i, *p)) };
            }
            n += 1;
        }
    }
    #[cfg(target_os="linux")]
    if n==0 && let Some((e,_))=s.native_seat {
        if !out.is_null(){unsafe {out.write_unaligned(native_right::handle(e));}}
        return 1;
    }
    n as i32
}

extern "C" fn set_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().sets, &n)
}

extern "C" fn activate_set(_t: This, handle: u64, set: u64) {
    if let Some(mut s) = action_input(handle) {
        // Invalid or removed sets must stay neutral, not fall back to the first layout.
        let base = named(&s.sets, set).filter(|name| active_bindings(&s)
            .is_none_or(|b| !b.layers.contains(name) && b.presets.contains_key(*name))).map_or(0, |_| set);
        s.update_actions(handle, ActionUpdate::Set(base));
        s.queue_action_readback(handle, Instant::now());
    }
}

extern "C" fn current_set(_t: This, handle: u64) -> u64 {
    action_input(handle).and_then(|s| s.action_state(handle).map(|a| a.0)).filter(|h| *h != IMPLICIT_SET).unwrap_or(0)
}

impl Input {
    fn activate_named_layer(&mut self, handle: u64, layer: u64, now: Instant) {
        let Some(name) = named(&self.sets, layer) else { return };
        let b = active_bindings(self);
        if b.is_some_and(|b| !b.layers.contains(name) || !b.presets.contains_key(name)) { return; }
        let private = b.is_some_and(|b| b.private_layers.contains_key(name));
        self.update_actions(handle, ActionUpdate::Activate(layer));
        if private {
            // Do not renew a native observation for a rejected seat just
            // because some other seat in this broadcast accepted the layer.
            for (i, pad) in self.pads.into_iter().enumerate() {
                let Some(pad) = pad else { continue };
                let h = pad_handle(i, pad);
                if (handle == ALL || handle == h) && self.reported_layers(h).contains(&layer) {
                    self.queue_action_readback(h, now);
                }
            }
        } else {
            self.queue_action_readback(handle, now);
        }
    }
}

extern "C" fn activate_layer(_t: This, handle: u64, layer: u64) {
    if let Some(mut s) = action_input(handle) {
        s.activate_named_layer(handle, layer, Instant::now());
    }
}

extern "C" fn deactivate_layer(_t: This, handle: u64, layer: u64) {
    if let Some(mut s) = action_input(handle) {
        s.update_actions(handle, ActionUpdate::Deactivate(layer));
        s.queue_action_readback(handle, Instant::now());
    }
}

extern "C" fn deactivate_layers(_t: This, handle: u64) {
    if let Some(mut s) = action_input(handle) {
        s.update_actions(handle, ActionUpdate::ClearLayers);
        s.queue_action_readback(handle, Instant::now());
    }
}

extern "C" fn active_layers(_t: This, handle: u64, out: *mut u64) -> i32 {
    let Some(s) = action_input(handle) else { return 0 };
    let layers = s.reported_layers(handle);
    for (i, l) in layers.iter().enumerate() {
        if !out.is_null() {
            unsafe { out.add(i).write_unaligned(*l) };
        }
    }
    layers.len() as i32
}

extern "C" fn digital_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().actions, &n)
}

extern "C" fn analog_handle(_t: This, name: *const c_char) -> u64 {
    let n = unsafe { text(name) };
    intern(&mut st().actions, &n)
}

fn read_digital_data(handle: u64, action: u64) -> (bool, bool) {
    let mut s = st();
    let Some(name) = named(&s.actions, action).cloned() else { return (false, false) };
    let (mut state, mut active) = (false, false);
    if let Some((pad, calibrated, cal, set, layers)) = context(&mut s, handle) {
        if let Some(b) = active_bindings(&s) {
            for (source, g) in b.active(&set, &layers) {
                for (input, acts) in &g.inputs {
                    if acts.contains(&name) {
                        active = true;
                        state |= pressed(&pad, source, &g.mode, input, &cal, calibrated);
                    }
                }
            }
        }
    }
    (state, active)
}

/// InputDigitalActionData_t: bState, bActive.
#[cfg(windows)]
extern "C" fn digital_data(_t: This, ret: *mut u8, handle: u64, action: u64) -> *mut u8 {
    let (state, active) = read_digital_data(handle, action);
    if !ret.is_null() {
        unsafe { ret.copy_from_nonoverlapping([state as u8, active as u8].as_ptr(), 2) };
    }
    ret
}

/// InputDigitalActionData_t: bState, bActive.
#[cfg(unix)]
extern "C" fn digital_data(_t: This, handle: u64, action: u64) -> crate::vt::DigitalActionData {
    let (state, active) = read_digital_data(handle, action);
    crate::vt::DigitalActionData { state: state as u8, active: active as u8 }
}

impl Input {
    fn shared_analog_seat(&self, handle: u64) -> Option<LegacySeat> {
        if self.stopped || handle == ALL { return None; }
        let pad = self.pads.get(slot_for(&self.pads, handle)?).copied().flatten()?;
        let seat @ LegacySeat::Shared { slot, device_id, connection } = pad.legacy_seat? else {
            return None; // XInput connection is not an authenticated host device
        };
        if !pad.calibrated || device_id == 0 || pad.device_id != device_id || slot >= 4 || connection == 0
            || self.pads.iter().flatten().filter(|p| p.device_id == device_id
                || matches!(p.legacy_seat, Some(LegacySeat::Shared { slot: other, .. }) if other == slot)).count() != 1
        {
            return None;
        }
        Some(seat)
    }

    fn shared_right_stick_scope(&self, handle: u64, action: &str, set: &str, layers: &[String], active: &[(&str, &Group)])
        -> Option<SharedAnalogReadScope> {
        let doc = self.action_document.as_ref()?;
        if self.analog_document_digest.as_deref() != Some(doc.sha256.as_str()) { return None; }
        // A game-supplied fallback manifest is not the acknowledged layout.
        let b = self.bindings.as_ref()?;
        let LegacySeat::Shared { slot, device_id, connection } = self.shared_analog_seat(handle)? else { return None; };
        let set = if set.is_empty() { b.first.as_deref()? } else { set };
        if !b.presets.contains_key(set) || b.layers.iter().any(|l| l == set)
            || layers.iter().any(|l| !b.layers.contains(l) || !b.presets.contains_key(l)) {
            return None;
        }
        let mut selected = active.iter().filter(|(_, g)| g.analog.iter().any(|a| a == action));
        let (source, group) = selected.next()?;
        // Exactly one full right-stick action. A trigger, left stick, gyro
        // mouse/camera, multi-source action or unknown mode is not this route.
        if *source != "right_joystick" || group.mode != "joystick_move"
            || group.analog.iter().filter(|a| a.as_str() == action).count() != 1
            || selected.next().is_some() {
            return None;
        }
        let scope = SharedAnalogReadScope {
            instance: doc.instance, revision: doc.revision, digest: doc.sha256.clone(),
            device: device_id, slot: u8::try_from(slot).ok()?, connection,
            set: set.to_owned(), layers: layers.to_vec(), action: action.to_owned(),
        };
        scope.well_formed().then_some(scope)
    }

    fn read_analog_current(&mut self, handle: u64, action: u64, now: Instant) -> Option<(i32, f32, f32)> {
        let name = named(&self.actions, action)?.clone();
        #[cfg(target_os="linux")]
        if let Some((epoch,dev))=self.native_seat.filter(|(e,_)|native_right::handle(*e)==handle) {
            let doc=self.action_document.as_ref()?;
            if self.stopped || !self.pads.iter().all(Option::is_none)
                || self.analog_document_digest.as_deref()!=Some(doc.sha256.as_str()){return None;}
            let b=self.bindings.as_ref()?;
            let (set,layers)=match self.action_state(handle){
                Some((v,ls))=>{
                    let base=if *v==IMPLICIT_SET{b.first.as_deref()?}else{named(&self.sets,*v)?.as_str()};
                    (base,ls.iter().map(|v|named(&self.sets,*v).cloned()).collect::<Option<Vec<_>>>()?)
                }
                None=>(b.first.as_deref()?,Vec::new())
            };
            if !b.presets.contains_key(set) || b.layers.iter().any(|l|l==set)
                || layers.iter().any(|l|!b.layers.contains(l) || !b.presets.contains_key(l)){return None;}
            let active=b.active(set,&layers);
            let matches=active.iter().filter(|(_,g)|g.analog.contains(&name))
                .map(|(src,g)|(*src,g.mode.as_str(),g.analog.iter().filter(|n|*n==&name).count()));
            return native_right::read_action(matches,||native_right::query(doc,(epoch,dev)));
        }
        let current = context_current(self, handle).and_then(|(pad, calibrated, cal, set, layers)| {
            // Resolve the effective user-selected groups only once for both
            // the returned axes and their optional reader witness.
            let active = active_bindings(self)?.active(&set, &layers);
            let value = active.iter().copied().filter(|(_, g)| g.analog.contains(&name))
                .map(|(src, g)| analog_value(&pad, src, &g.mode, &cal, calibrated))
                .max_by(|a, b| (a.1.abs() + a.2.abs()).total_cmp(&(b.1.abs() + b.2.abs())))?;
            let scope = if value.0 == 6 && value.1.is_finite() && value.2.is_finite() {
                self.shared_right_stick_scope(handle, &name, &set, &layers, &active)
            } else { None };
            Some((value, scope))
        });
        let Some((value, scope)) = current else {
            if self.analog_reader.latest.as_ref().is_some_and(|read|
                read.scope.action == name && handle == ((1u64 << 32) | u64::from(read.scope.device))) {
                self.analog_reader.retire();
            }
            return None;
        };
        if let Some(at) = self.polled.filter(|at| now.checked_duration_since(*at)
                .is_some_and(|age| age < ANALOG_READ_MAX_AGE))
            && let Some(scope) = scope
        {
            self.analog_reader.observe(scope, [value.1, value.2], at);
            // The actual getter uses the same final composition seam as the
            // synthetic tests. Until the independent host association and
            // transport exist, **no** projection is installed or requested.
            return self.analog_reader.latest.as_ref()
                .map(|read| compose_shared_right_stick(read, None, now)).or(Some(value));
        }
        // An unrelated ordinary getter cannot refresh this witness. If the
        // same action no longer resolves, retire its old reader record.
        if self.analog_reader.latest.as_ref().is_some_and(|read|
            read.scope.action == name && handle == ((1u64 << 32) | u64::from(read.scope.device))) {
            self.analog_reader.retire();
        }
        Some(value)
    }

    fn take_shared_analog_read(&mut self, now: Instant) -> Option<SharedAnalogRead> {
        let read = self.analog_reader.latest.as_ref()?;
        let handle = (1u64 << 32) | u64::from(read.scope.device);
        let actual = match self.action_state(handle) {
            Some((set, layers)) => {
                let base = if *set == IMPLICIT_SET { Some(String::new()) } else { named(&self.sets, *set).cloned() };
                let layers = layers.iter().map(|h| named(&self.sets, *h).cloned()).collect::<Option<Vec<_>>>();
                base.zip(layers)
            }
            None => Some((String::new(), Vec::new())),
        };
        if !read.current_at(now)
            // A newer RunFrame/pad poll may already contain different axes.
            // It is not a game getter and must not renew the previous sample.
            || self.polled != Some(read.observed_at)
            || !self.action_document.as_ref().is_some_and(|doc| read.scope.document_matches(doc))
            || !self.shared_analog_seat(handle).is_some_and(|seat| read.scope.seat_matches(seat))
            || actual.and_then(|(set, layers)| {
                let active = self.bindings.as_ref()?.active(&set, &layers);
                self.shared_right_stick_scope(handle, &read.scope.action, &set, &layers, &active)
            })
                .as_ref() != Some(&read.scope)
        {
            self.analog_reader.retire();
            return None;
        }
        self.analog_reader.take(now)
    }
}

/// Local bounded one-shot reader witness for a future independently verified
/// host/guest provider. No IPC, polling, authority or motion output here.
#[allow(dead_code)]
pub(crate) fn take_shared_analog_read() -> Option<SharedAnalogRead> {
    if !crate::pads::steam_input_enabled() {
        if let Ok(mut state) = I.try_lock() { state.analog_reader.retire(); }
        return None;
    }
    I.try_lock().ok()?.take_shared_analog_read(Instant::now())
}

fn read_analog_data(handle: u64, action: u64) -> Option<(i32, f32, f32)> {
    let mut s = st();
    if !poll(&mut s) { return None; }
    s.read_analog_current(handle, action, Instant::now())
}

/// InputAnalogActionData_t: eMode, x, y, bActive.
#[cfg(windows)]
extern "C" fn analog_data(_t: This, ret: *mut u8, handle: u64, action: u64) -> *mut u8 {
    let mut b = Bytes::new(16);
    if let Some((mode, x, y)) = read_analog_data(handle, action) {
        b.i32(0, mode).u32(4, x.to_bits()).u32(8, y.to_bits()).u8(12, 1);
    }
    if !ret.is_null() {
        unsafe { ret.copy_from_nonoverlapping(b.0.as_ptr(), 16) };
    }
    ret
}

/// InputAnalogActionData_t: eMode, x, y, bActive.
#[cfg(unix)]
extern "C" fn analog_data(_t: This, handle: u64, action: u64) -> crate::vt::AnalogActionData {
    match read_analog_data(handle, action) {
        Some((mode, x, y)) => crate::vt::AnalogActionData { mode, x, y, active: 1, _pad: [0; 3] },
        None => crate::vt::AnalogActionData::default(),
    }
}

/// Origins bound to an action in a set (at most 8, like k_unMaxOrigins).
fn origins(handle: u64, set: u64, action: u64, analog: bool, out: *mut i32) -> i32 {
    if !crate::pads::steam_input_enabled() {
        st().clear_actions();
        return 0;
    }
    let Some(s) = action_input(handle) else { return 0 };
    let (Some(b), Some(set_name), Some(name)) = (active_bindings(&s), named(&s.sets, set), named(&s.actions, action)) else { return 0 };
    let Some(pad) = slot_for(&s.pads, handle).and_then(|i| s.pads[i]) else { return 0 };
    let kind = reported_type(pad.family, b.target_hint);
    let layers: Vec<String> = s.action_state(handle).filter(|(active, _)| *active == set
        || (*active == IMPLICIT_SET && b.first.as_deref() == Some(set_name.as_str())))
        .into_iter().flat_map(|(_, layers)| layers).filter_map(|&h| named(&s.sets, h).cloned()).collect();
    let mut list = Vec::new();
    for (source, g) in b.active(set_name, &layers) {
        if analog && g.analog.contains(name) {
            list.push(origin(source, ""));
        }
        if !analog {
            list.extend(g.inputs.iter().filter(|(_, a)| a.contains(name)).map(|(i, _)| origin(source, i)));
        }
    }
    for o in &mut list { *o = translate(kind, *o); }
    list.retain(|o| *o != 0);
    list.sort_unstable();
    list.dedup();
    list.truncate(8);
    for (i, o) in list.iter().enumerate() {
        if !out.is_null() {
            unsafe { out.add(i).write_unaligned(*o) };
        }
    }
    list.len() as i32
}

extern "C" fn digital_origins(_t: This, handle: u64, set: u64, action: u64, out: *mut i32) -> i32 {
    origins(handle, set, action, false, out)
}

extern "C" fn analog_origins(_t: This, handle: u64, set: u64, action: u64, out: *mut i32) -> i32 {
    origins(handle, set, action, true, out)
}

extern "C" fn action_name(_t: This, action: u64) -> *const c_char {
    let n = named(&st().actions, action).cloned().unwrap_or_default();
    lock().intern(&n)
}

extern "C" fn origin_name(_t: This, o: i32) -> *const c_char {
    lock().intern(origin_text(o))
}

fn rumble_seats(pads: &[Option<SteamInputPad>; 4], handle: u64) -> Vec<LegacySeat> {
    let mut seats = Vec::new();
    for (index, pad) in pads.iter().enumerate().filter_map(|(i, p)| p.map(|pad| (i, pad))) {
        if (handle == ALL || pad_handle(index, pad) == handle)
            && let Some(seat) = pad.legacy_seat
            && !seats.contains(&seat)
        {
            seats.push(seat);
        }
    }
    // A duplicated public handle is ambiguous, not permission to vibrate
    // multiple physical controllers. Explicit broadcast remains supported.
    if handle != ALL && seats.len() != 1 { seats.clear(); }
    seats
}

extern "C" fn vibrate(_t: This, handle: u64, left: u16, right: u16) {
    let seats = {
        let mut state = st();
        if !poll(&mut state) { return; }
        rumble_seats(&state.pads, handle)
    };
    for seat in seats {
        crate::pads::rumble(seat, left, right);
    }
}

fn read_motion_data(handle: u64) -> [f32; 10] {
    // Identity orientation quaternion (0, 0, 0, 1).
    let mut out = [0.0f32; 10];
    out[3] = 1.0;
    if let Some(slot) = current_slot(handle)
        && let Some((accel, gyro)) = crate::pads::motion(slot)
    {
        const G: f32 = 9.80665;
        out[4] = accel[0] / G;
        out[5] = accel[1] / G;
        out[6] = accel[2] / G;
        out[7] = gyro[0].to_degrees();
        out[8] = gyro[1].to_degrees();
        out[9] = gyro[2].to_degrees();
    }
    out
}

/// InputMotionData_t (40 bytes): rotQuat (xyzw), posAccel (xyz in G), rotVel (xyz in deg/s).
#[cfg(windows)]
extern "C" fn motion_data(_t: This, ret: *mut u8, handle: u64) -> *mut u8 {
    if !ret.is_null() {
        let vals = read_motion_data(handle);
        let mut b = Bytes::new(40);
        for (i, v) in vals.into_iter().enumerate() {
            b.u32(i * 4, v.to_bits());
        }
        unsafe { std::ptr::copy_nonoverlapping(b.0.as_ptr(), ret, 40) };
    }
    ret
}

/// InputMotionData_t (40 bytes): rotQuat (xyzw), posAccel (xyz in G), rotVel (xyz in deg/s).
#[cfg(unix)]
extern "C" fn motion_data(_t: This, handle: u64) -> crate::vt::MotionData {
    crate::vt::MotionData(read_motion_data(handle))
}

fn family_input_type(family: u8) -> i32 {
    match family {
        pads_shm::SLOT_FAMILY_XBOX => 3,
        pads_shm::SLOT_FAMILY_PLAYSTATION => 5,
        pads_shm::SLOT_FAMILY_SWITCH_PRO => 10,
        pads_shm::SLOT_FAMILY_GENERIC => 4,
        _ => 0,
    }
}

extern "C" fn input_type(_t: This, handle: u64) -> i32 {
    if !crate::pads::steam_input_enabled() {
        st().clear_actions();
        return 0;
    }
    let mut s = st();
    poll(&mut s);
    #[cfg(target_os="linux")]
    if s.native_seat.is_some_and(|(e,_)|native_right::handle(e)==handle){return 4;} // a real generic, axis-only controller
    slot_for(&s.pads, handle).and_then(|i| s.pads[i]).map_or(0, |p| reported_type(p.family, active_bindings(&s).and_then(|b| b.target_hint)))
}

extern "C" fn for_index(_t: This, i: i32) -> u64 {
    let mut s = st();
    poll(&mut s);
    #[cfg(target_os="linux")]
    if i==0 && let Some((e,_))=s.native_seat{return native_right::handle(e);}
    s.pads.get(i as usize).copied().flatten().map_or(0, |p| pad_handle(i as usize, p))
}

extern "C" fn index_of(_t: This, handle: u64) -> i32 {
    #[cfg(target_os="linux")]
    {
        let mut s=st();poll(&mut s);
        if s.native_seat.is_some_and(|(e,_)|native_right::handle(e)==handle){return 0;}
        slot_for(&s.pads,handle).map_or(-1,|i|i as i32)
    }
    #[cfg(not(target_os="linux"))]
    {current_slot(handle).map_or(-1, |i| i as i32)}
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn handle_follows_device_when_seats_move() {
        let p = SteamInputPad { device_id: 1, ..Default::default() };
        let fallback = SteamInputPad::default();
        let handle = pad_handle(2, p);
        assert_eq!(pad_handle(0, fallback), 1);
        assert_eq!(slot_for(&[Some(fallback), None, Some(p), None], handle), Some(2));
        assert_eq!(slot_for(&[Some(p), None, None, None], handle), Some(0));
        assert_eq!(slot_for(&[Some(fallback), None, None, None], handle), None);
    }

    #[test]
    fn w53_vibration_uses_observed_connection_not_refreshed_index() {
        let shared = |id, slot, connection| SteamInputPad { device_id: id,
            legacy_seat: Some(LegacySeat::Shared { slot, device_id: id, connection }),
            ..Default::default() };
        let original = shared(7, 0, 11);
        let replacement = shared(8, 0, 12);
        let handle = pad_handle(2, original);
        let expected = original.legacy_seat.unwrap();
        let seats = rumble_seats(&[None, None, Some(original), None], handle);
        assert_eq!(seats, [expected]);
        assert_eq!(rumble_seats(&[Some(original), None, None, None], handle), [expected]);
        assert!(rumble_seats(&[None, None, Some(replacement), None], handle).is_empty());
        assert!(rumble_seats(&[Some(original), None, Some(shared(7, 1, 13)), None], handle).is_empty());
        assert_eq!(rumble_seats(&[Some(original), None, Some(replacement), None], ALL),
            [expected, replacement.legacy_seat.unwrap()]);
    }

    #[test]
    fn recycled_slot_inherits_only_broadcast_actions() {
        use ActionUpdate::*;
        let mut s = Input::default();
        let pad = Some(SteamInputPad::default());
        s.replace_pads([pad, None, None, None]);
        s.update_actions(ALL, Set(3));
        s.update_actions(ALL, Activate(4));
        s.update_actions(1, Set(5));
        s.update_actions(1, Activate(6));
        s.replace_pads([None; 4]);
        s.replace_pads([pad, None, None, None]);
        assert!(!s.active.contains_key(&1));
        assert_eq!(s.action_state(1).unwrap().0, 3);
        assert_eq!(s.reported_layers(1), &[4]);
    }

    #[test]
    fn moving_a_pad_keeps_its_layers_but_replacing_one_drops_them() {
        let mut s = Input::default();
        let pad = |device_id| SteamInputPad { device_id, ..Default::default() };
        let handle = pad_handle(0, pad(9));
        s.replace_pads([Some(pad(9)), None, None, None]);
        s.update_actions(handle, ActionUpdate::Activate(12));
        s.replace_pads([None, Some(pad(9)), None, None]);
        assert_eq!(s.reported_layers(handle), &[12]);
        s.replace_pads([None, Some(pad(10)), None, None]);
        assert!(s.active.is_empty());
        s.replace_pads([Some(pad(9)), None, None, None]);
        assert!(s.reported_layers(handle).is_empty());
    }

    #[test]
    fn disabling_forgets_all_runtime_actions_without_losing_names() {
        let mut s = Input::default();
        s.sets.push("Driving".into());
        s.actions.push("Shift".into());
        s.polled = Some(Instant::now());
        s.replace_pads([Some(SteamInputPad::default()), None, None, None]);
        s.update_actions(ALL, ActionUpdate::Set(3));
        s.update_actions(1, ActionUpdate::Activate(4));
        s.clear_actions();
        assert!(s.pads.iter().all(Option::is_none) && s.polled.is_none());
        assert!(s.active.is_empty());
        assert_eq!(s.sets, ["Driving"]);
        assert_eq!(s.actions, ["Shift"]);
    }

    fn shared_analog_fixture(at: Instant) -> (Input, u64) {
        let text = r##""controller_mappings" {
            "version" "3" "controller_type" "controller_xboxone"
            "actions" { "Game" { "title" "#Game" } "Menu" { "title" "#Menu" } }
            "action_layers" { "Mix" { "title" "#Mix" } "MouseHold" { "title" "#MouseHold" } }
            "group" { "id" "1" "mode" "joystick_move" "gameactions" { "Game" "Look" } }
            "group" { "id" "2" "mode" "joystick_move" "gameactions" { "Game" "Look" } }
            "group" { "id" "3" "mode" "joystick_camera" "gameactions" { "Menu" "Look" } }
            "preset" { "id" "0" "name" "Game" "group_source_bindings" { "1" "right_joystick active" } }
            "preset" { "id" "1" "name" "Menu" "group_source_bindings" { "3" "right_joystick active" } }
            "preset" { "id" "2" "name" "Mix" "group_source_bindings" { "2" "left_joystick active" } }
            "preset" { "id" "3" "name" "MouseHold" "group_source_bindings" { "3" "right_joystick active" } }
        }"##;
        let pad = SteamInputPad {
            device_id: 19, calibrated: true,
            legacy_seat: Some(LegacySeat::Shared { slot: 2, device_id: 19, connection: 7 }),
            ..Default::default()
        };
        let doc = LayoutDocument::parse(text).unwrap();
        let digest = analog_document_digest(&doc);
        let s = Input {
            bindings: Bindings::compile(&doc), actions: vec!["Look".into()],
            sets: vec!["Game".into(), "Menu".into(), "Mix".into(), "MouseHold".into()],
            action_document: Some(InputActionDocument { instance: 5, revision: 9, sha256: digest.clone() }),
            analog_document_digest: Some(digest),
            pads: [Some(pad), None, None, None], polled: Some(at), cal: Some(PadCalibration::default()),
            ..Default::default()
        };
        (s, pad_handle(0, pad))
    }

    #[test]
    fn w52_steaminput_owned_analog_reader_actual_getter_scope_and_one_shot() {
        let at = Instant::now();
        let (mut s, handle) = shared_analog_fixture(at);
        let now = at + Duration::from_millis(1);
        assert_eq!(s.read_analog_current(handle, 1, now), Some((6, 0.0, 0.0)));
        let read = s.take_shared_analog_read(now).unwrap();
        assert_eq!((read.scope.instance, read.scope.revision, read.scope.device, read.scope.slot, read.scope.connection),
                   (5, 9, 19, 2, 7));
        assert_eq!((&*read.scope.set, &*read.scope.action), ("Game", "Look"));
        assert_eq!(read.observed_at, at);
        assert_eq!(s.read_analog_current(handle, 1, now), Some((6, 0.0, 0.0)));
        assert!(s.take_shared_analog_read(now).is_none()); // same cached poll
        let next = at + Duration::from_millis(3);
        s.polled = Some(next);
        assert_eq!(s.read_analog_current(handle, 1, next), Some((6, 0.0, 0.0)));
        let fresh = s.take_shared_analog_read(next).unwrap();
        assert_eq!(fresh.sequence, read.sequence + 1);
        assert_eq!(fresh.observed_at, next);
        let valid = VerifiedAnalogProjection { scope: fresh.scope.clone(), read_sequence: fresh.sequence,
            expires_at: next + Duration::from_millis(6), axes: [16384, -8192] };
        let result = compose_shared_right_stick(&fresh, Some(&valid), next);
        assert_eq!(result, (6, 16384.0 / 32767.0, -8192.0 / 32767.0));
        let mut wrong_scope = fresh.scope.clone();
        wrong_scope.connection += 1;
        let wrong = VerifiedAnalogProjection { scope: wrong_scope, read_sequence: fresh.sequence,
            expires_at: next + Duration::from_millis(6), axes: [16384, -8192] };
        assert_eq!(compose_shared_right_stick(&fresh, Some(&wrong), next), (6, 0.0, 0.0));
        assert_eq!(compose_shared_right_stick(&fresh, Some(&valid), valid.expires_at), (6, 0.0, 0.0));
        let old = VerifiedAnalogProjection { read_sequence: read.sequence, ..valid };
        assert_eq!(compose_shared_right_stick(&fresh, Some(&old), next), (6, 0.0, 0.0));
        assert_eq!(compose_shared_right_stick(&read, Some(&old), at + ANALOG_READ_MAX_AGE), (6, 0.0, 0.0));
    }

    #[test]
    fn w52_steaminput_owned_analog_reader_preserves_physical_and_rejects_unproven_seats() {
        let at = Instant::now();
        let (mut s, handle) = shared_analog_fixture(at);
        s.pads[0].as_mut().unwrap().pad.rx = 10000;
        let ordinary = s.read_analog_current(handle, 1, at).unwrap();
        let read = s.take_shared_analog_read(at).unwrap();
        let synthetic = VerifiedAnalogProjection { scope: read.scope.clone(), read_sequence: read.sequence,
            expires_at: at + Duration::from_millis(5), axes: [0, 16000] };
        assert_eq!(compose_shared_right_stick(&read, Some(&synthetic), at), ordinary);
        assert_ne!(ordinary.1, 0.0);
        let mut p = s.pads[0].unwrap();
        p.device_id = 0;
        p.legacy_seat = Some(LegacySeat::NativeXInput { slot: 0, connection: 1 });
        s.replace_pads([Some(p), None, None, None]);
        assert!(s.read_analog_current(1, 1, at).is_some());
        assert!(s.take_shared_analog_read(at).is_none());
        let (mut s, handle) = shared_analog_fixture(at);
        let p = s.pads[0].unwrap();
        s.replace_pads([Some(p), Some(p), None, None]); // duplicate identity, never choose first for motion
        assert!(s.read_analog_current(handle, 1, at).is_some());
        assert!(s.take_shared_analog_read(at).is_none());
        let (mut s, handle) = shared_analog_fixture(at);
        s.pads[0].as_mut().unwrap().calibrated = false;
        assert!(s.read_analog_current(handle, 1, at).is_some());
        assert!(s.take_shared_analog_read(at).is_none());
    }

    #[test]
    fn w52_steaminput_client_readout_new_poll_cannot_deliver_an_old_centered_stick() {
        let at = Instant::now();
        let (mut s, handle) = shared_analog_fixture(at);
        assert_eq!(s.read_analog_current(handle, 1, at), Some((6, 0.0, 0.0)));

        let next = at + Duration::from_millis(3);
        let mut pads = s.pads;
        pads[0].as_mut().unwrap().pad.ry = -8192;
        s.polled = Some(next);
        s.replace_pads(pads);
        // Same launch/seat/action, even inside the freshness window: there is
        // no actual game getter for the new physical sample yet.
        assert!(s.take_shared_analog_read(next).is_none());
        let value = s.read_analog_current(handle, 1, next).unwrap();
        assert!(value.2 < 0.0);
        assert_eq!(s.take_shared_analog_read(next).unwrap().physical, [value.1, value.2]);
    }

    #[test]
    fn w52_steaminput_client_readout_reconnect_retires_sample_but_keeps_live_manual_camera() {
        let at = Instant::now();
        let (mut s, handle) = shared_analog_fixture(at);
        assert!(s.read_analog_current(handle, 1, at).is_some());
        let mut pads = s.pads;
        let p = pads[0].as_mut().unwrap();
        p.legacy_seat = Some(LegacySeat::Shared { slot: 2, device_id: 19, connection: 8 });
        p.pad.ry = 16384;
        let next = at + Duration::from_millis(3);
        s.polled = Some(next);
        s.replace_pads(pads);
        assert!(s.take_shared_analog_read(next).is_none());
        let ordinary = s.read_analog_current(handle, 1, next).unwrap();
        assert!(ordinary.2 > 0.0);
        let fresh = s.take_shared_analog_read(next).unwrap();
        assert_eq!((fresh.scope.connection, fresh.physical), (8, [ordinary.1, ordinary.2]));
        s.update_actions(handle, ActionUpdate::Set(2));
        let camera = s.read_analog_current(handle, 1, next).unwrap();
        assert_eq!(camera, (8, ordinary.1 * 12.0, -ordinary.2 * 12.0));
        assert!(s.take_shared_analog_read(next).is_none());
    }

    #[test]
    fn m29e_held_mouse_layer_release_set_switch_and_reconnect_retire_original_owner() {
        use ActionUpdate::{Activate, Deactivate, Set};
        let now = Instant::now();
        let (mut s, handle) = shared_analog_fixture(now);
        // The parsed MouseHold preset and the manual Menu base both use the
        // camera group; only their ownership, not their output values, differs.
        s.pads[0].as_mut().unwrap().pad.ry = 16384;
        let read = |s: &mut Input| s.read_analog_current(handle, 1, now).unwrap();
        let physical = read(&mut s);
        assert_eq!(physical.0, 6);
        assert!(physical.2 > 0.0);
        let mouse = (8, physical.1 * 12.0, -physical.2 * 12.0);

        // Game's explicit base is manual. Activating the layer does not
        // authorize a competing cursor-visibility map on this connection.
        s.update_actions(ALL, Set(1));
        s.update_actions(handle, Activate(4));
        assert_eq!(read(&mut s), mouse);
        let seat = s.pads[0].unwrap().legacy_seat.unwrap();
        assert!(s.cursor.manual.contains(&seat));
        s.queue_action_readback(handle, now);
        let held = s.action_outbox.remove(&19).unwrap();
        assert_eq!(held.observation.layers, ["MouseHold"]);
        assert!(s.native_readback_current(&held));
        s.update_actions(handle, Deactivate(4)); // physical key-up delivered by game
        s.queue_action_readback(handle, now);
        assert!(!s.native_readback_current(&held)); // newer release already queued
        assert!(s.reported_layers(handle).is_empty());
        assert_eq!(read(&mut s), physical);
        s.update_actions(handle, Activate(4));
        s.update_actions(handle, Set(2)); // opening menu while modifier still held
        assert!(s.reported_layers(handle).is_empty());
        assert_eq!(read(&mut s), mouse); // legitimate manual menu camera is not muted
        s.update_actions(handle, Set(1));
        assert_eq!(read(&mut s), physical);

        s.update_actions(handle, Activate(4));
        let initial = s.pads[0].unwrap();
        s.replace_pads([None, Some(initial), None, None]); // display slot only
        assert_eq!(s.reported_layers(handle), &[4]);
        s.queue_action_readback(handle, now);
        let in_flight = s.action_outbox.remove(&19).unwrap();
        s.queue_action_readback(handle, now); // also leave a receipt in the queue
        let mut replacement = initial;
        replacement.legacy_seat = Some(LegacySeat::Shared { slot: 2, device_id: 19, connection: 8 });
        s.replace_pads([None, Some(replacement), None, None]); // same handle, no empty poll
        assert_eq!(s.action_state(handle).unwrap().0, 1); // broadcast default survives
        assert!(s.reported_layers(handle).is_empty());
        assert!(s.action_outbox.is_empty() && !s.native_readback_current(&in_flight));
        assert!(!s.cursor.manual.contains(&seat));
        assert_eq!(read(&mut s), physical);
        s.update_actions(handle, Set(2)); // a genuinely new manual selection still wins
        assert_eq!(read(&mut s), mouse);
        s.queue_action_readback(handle, now);
        let current = s.action_outbox.remove(&19).unwrap();
        assert!(s.native_readback_current(&current) && current.seat != in_flight.seat);
        assert_eq!(current.observation.set.as_deref(), Some("Menu"));
        assert!(current.observation.layers.is_empty());
    }

    #[test]
    fn m29e_context_wait_cannot_transfer_an_early_layer_to_a_reused_device() {
        let now = Instant::now();
        let (mut s, handle) = shared_analog_fixture(now);
        s.action_document = None;
        s.update_actions(handle, ActionUpdate::Activate(4));
        s.queue_action_readback(handle, now);
        let old_seat = s.early_action_observations[&19].1;
        let mut next = s.pads;
        next[0].as_mut().unwrap().legacy_seat =
            Some(LegacySeat::Shared { slot: 2, device_id: 19, connection: 8 });
        s.replace_pads(next);
        assert!(s.early_action_observations.is_empty() && s.reported_layers(handle).is_empty());
        assert_ne!(s.native_readback_seat(19), Some(old_seat));
    }

    #[test]
    fn w52_steaminput_client_readout_versioned_action_interfaces_share_one_getter() {
        for version in ["SteamController003", "SteamController004", "SteamController005",
            "SteamController006", "SteamController007", "SteamController008",
            "SteamInput001", "SteamInput002", "SteamInput005", "SteamInput006", "SteamInput007"] {
            let (kind, slots) = crate::vt::target_layout(version).unwrap();
            assert!(slots.contains(&"GetAnalogActionData"), "{version}");
            assert_eq!(crate::extras::imp(kind, "GetAnalogActionData"), Some(analog_data as Fp), "{version}");
            let (kind32, slots32) = crate::vt::layout32(version).unwrap();
            assert_eq!(kind32, kind);
            assert!(slots32.contains(&("GetAnalogActionData", 20)), "{version}");
        }
    }

    #[test]
    fn w52_steaminput_owned_analog_reader_retires_document_connection_and_action_change() {
        let at = Instant::now();
        for case in 0..6 {
            let (mut s, handle) = shared_analog_fixture(at);
            assert_eq!(s.read_analog_current(handle, 1, at), Some((6, 0.0, 0.0)));
            match case {
                0 => s.action_document.as_mut().unwrap().revision += 1,
                1 => s.pads[0].as_mut().unwrap().legacy_seat = Some(LegacySeat::Shared { slot:2, device_id:19, connection:8 }),
                2 => { s.active.insert(handle, (2, vec![])); }, // camera mode, ordinary still works
                3 => { s.active.insert(handle, (1, vec![3])); }, // multiple action sources
                4 => s.stopped = true,
                5 => s.analog_document_digest = Some("b".repeat(64)),
                _ => unreachable!(),
            }
            assert!(s.take_shared_analog_read(at).is_none(), "{case}");
            if case == 2 { assert_eq!(s.read_analog_current(handle, 1, at), Some((8, 0.0, -0.0))); }
            if case == 3 { assert!(s.read_analog_current(handle, 1, at).is_some()); assert!(s.take_shared_analog_read(at).is_none()); }
        }
        let (mut s, handle) = shared_analog_fixture(at);
        assert_eq!(s.read_analog_current(handle, 1, at), Some((6, 0.0, 0.0)));
        assert!(s.take_shared_analog_read(at + ANALOG_READ_MAX_AGE).is_none());
        assert_eq!(s.read_analog_current(handle, 1, at), Some((6, 0.0, 0.0)));
        assert!(s.take_shared_analog_read(at).is_none()); // stale sample cannot resurrect after retirement
        let newer = at + Duration::from_millis(2);
        s.polled = Some(newer);
        assert_eq!(s.read_analog_current(handle, 1, newer), Some((6, 0.0, 0.0)));
        assert!(s.take_shared_analog_read(newer).is_some());
    }

    #[test]
    fn steamworks_family_values() {
        use pads_shm::*;
        assert_eq!([SLOT_FAMILY_UNKNOWN, SLOT_FAMILY_XBOX, SLOT_FAMILY_PLAYSTATION, SLOT_FAMILY_SWITCH_PRO, SLOT_FAMILY_GENERIC].map(family_input_type), [0, 3, 5, 10, 4]);
    }
}

/// EXboxOrigin → EInputActionOrigin (A, B, X, Y, LB, RB, Menu, View, LT pull/click, RT…).
extern "C" fn from_xbox_origin(_t: This, handle: u64, x: i32) -> i32 {
    if !(0..28).contains(&x) { return 0; }
    let Some(s) = action_input(handle) else { return 0 };
    let Some(pad) = slot_for(&s.pads, handle).and_then(|i| s.pads[i]) else { return 0 };
    origin_at(reported_type(pad.family, active_bindings(&s).and_then(|b| b.target_hint)), x as usize)
}

extern "C" fn translate_origin(_t: This, kind: i32, o: i32) -> i32 {
    translate(kind, o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor_fixture() -> Input {
        let mut doc=LayoutDocument::parse(r#""controller_mappings" {
            "preset" {"id" "0" "name" "Default" "group_source_bindings" {"1" "button_diamond active"}}
            "preset" {"id" "1" "name" "Look" "group_source_bindings" {"2" "button_diamond active"}}
            "preset" {"id" "2" "name" "Drive" "group_source_bindings" {"3" "button_diamond active"}}
            "group" {"id" "1" "inputs" {"button_a" {"activators" {"Full_Press" {"bindings" {"binding" "xinput_button A"}}}}}}
            "group" {"id" "2" "inputs" {"button_a" {"activators" {"Full_Press" {"bindings" {"binding" "xinput_button B"}}}}}}
            "group" {"id" "3" "inputs" {"button_a" {"activators" {"Full_Press" {"bindings" {"binding" "xinput_button Y"}}}}}}
        }"#).unwrap();
        doc.set_cursor_action_set(CursorVisibility::Visible,Some("Look")).unwrap();
        doc.set_cursor_action_set(CursorVisibility::Hidden,Some("Drive")).unwrap();
        let maps=CursorMaps::compile(Some(&doc));
        assert!(maps.visible.is_some()&&maps.hidden.is_some());
        // No publication of actual global maps or real pads in this fixture.
        Input { bindings:Bindings::compile(&doc),
            sets:vec!["Default".into(),"Look".into(),"Drive".into()],
            cursor_maps:maps,
            action_document:Some(InputActionDocument{instance:23,revision:7,sha256:"a".repeat(64)}),
            pads:[Some(cursor_test_pad(0,42,5)),None,None,None], ..Input::default() }
    }

    fn cursor_test_pad(slot:usize,device_id:u32,connection:u32)->SteamInputPad {
        SteamInputPad{device_id,legacy_seat:Some(LegacySeat::Shared{slot,device_id,connection}),..Default::default()}
    }

    fn cursor_test_policy(serial:u64,visible:bool,remaining_ms:u8)->CursorSetPolicy {
        CursorSetPolicy{serial,visible,key:(if visible{"Look"}else{"Drive"}).into(),remaining_ms}
    }

    fn cursor_send(s:&mut Input,now:Instant,pop:impl FnMut(LegacySeat)->Option<u64>)->CursorTicket {
        match s.cursor_begin(now,pop,&mut ||panic!("unexpected route retirement")) {
            CursorBegin::Send(t)=>t,
            _=>panic!("expected one admitted exchange"),
        }
    }

    #[test]
    fn m46j_cursor_wire_cancellation_releases_inflight_without_rearming_manual() {
        let mut s=cursor_fixture();
        let now=Instant::now();
        let first=cursor_send(&mut s,now,|_|None);
        let frame=serde_json::to_vec(&Request::CursorExchange(first.query.clone())).unwrap();
        assert!(matches!(serde_json::from_slice::<Request>(&frame).unwrap(),
            Request::CursorExchange(q) if q==first.query && q.delivered.is_none()));
        let seat=first.scope.seat;
        // A manual operation while the cursor response is in flight must win.
        s.cursor.manual.insert(seat);
        s.cursor_refresh_with(now,&mut ||panic!("nothing installed yet"));
        let bytes=serde_json::to_vec(&Reply::CursorPolicy(cursor_test_policy(4,true,45))).unwrap();
        let Reply::CursorPolicy(p)=serde_json::from_slice::<Reply>(&bytes).unwrap() else {panic!()};
        s.cursor_finish(&first,Some(p),now+Duration::from_millis(2),
            &mut ||panic!("no synthetic clear"),|_,_,_,_|panic!("stale reply"));
        assert!(s.cursor.pending.is_none() && s.cursor.installed.is_none());
        assert!(matches!(s.cursor_begin(now+Duration::from_millis(40),|_|panic!(),
            &mut ||panic!()),CursorBegin::Idle));
        assert!(s.cursor.manual.contains(&seat));
    }

    #[test]
    fn w52_cursor_input_real_delivery_only_and_single_flight_bounded_scope() {
        let mut s=cursor_fixture();
        let t=Instant::now();
        let seat=s.pads[0].unwrap().legacy_seat.unwrap();
        let first=cursor_send(&mut s,t,|_|panic!("no installed map to acknowledge"));
        assert_eq!((first.query.instance,first.query.revision,first.query.device,first.query.slot,first.query.connection),
            (23,7,42,0,5));
        assert_eq!(first.query.digest,"a".repeat(64));
        assert_eq!(first.query.delivered,None);
        assert!(matches!(s.cursor_begin(t+Duration::from_millis(2),
            |_|panic!("inflight"),&mut ||panic!("inflight")),CursorBegin::Idle));
        let apply=|seat_got,serial,until,map:LegacyMap|{
            assert_eq!(seat_got,seat);
            assert_eq!(serial,11);
            assert_eq!(until,t+Duration::from_millis(45));
            assert_eq!(map.0.get(&Control::A),Some(&vec![Output::Pad(Control::B)]));
            true
        };
        s.cursor_finish(&first,Some(cursor_test_policy(11,true,45)),t+Duration::from_millis(5),
            &mut ||panic!("valid policy"),apply);
        assert!(s.cursor.installed.is_some());
        // A successfully armed mapping is not a delivery. Wrong serial or
        // missing real changed-payload witness cannot mint an acknowledgment.
        assert!(matches!(s.cursor_begin(t+Duration::from_millis(10),
            |_|panic!("throttled"),&mut ||panic!("throttled")),CursorBegin::Wait(d) if d==Duration::from_millis(20)));
        let second=cursor_send(&mut s,t+Duration::from_millis(30),|seen|{assert_eq!(seen,seat);Some(99)});
        assert_eq!(second.query.delivered,None);
        s.cursor_finish(&second,Some(cursor_test_policy(11,true,45)),t+Duration::from_millis(32),
            &mut ||panic!("same verified policy"),|_,serial,until,_|{
                assert_eq!(serial,11);assert_eq!(until,t+Duration::from_millis(75));true
            });
        let third=cursor_send(&mut s,t+Duration::from_millis(60),|seen|{assert_eq!(seen,seat);Some(11)});
        assert_eq!(third.query.delivered,Some(11)); // input to the actual exchange only
        let mut cleared=0;
        s.cursor_finish(&third,Some(cursor_test_policy(11,false,45)),t+Duration::from_millis(61),
            &mut ||cleared+=1,|_,_,_,_|panic!("same serial cannot change key/visibility"));
        assert_eq!(cleared,1);
        assert!(s.cursor.installed.is_none());
    }

    #[test]
    fn w52_cursor_input_manual_operation_immediately_retires_same_connection_and_late_reply() {
        let mut s=cursor_fixture();
        let t=Instant::now();
        let pad=s.pads[0].unwrap();
        let handle=pad_handle(0,pad);
        let seat=pad.legacy_seat.unwrap();
        let pending=cursor_send(&mut s,t,|_|None);
        // Real update path: no-op layer clear still belongs to this game.
        s.update_actions(handle,ActionUpdate::ClearLayers);
        assert!(s.cursor.manual.contains(&seat));
        s.cursor_finish(&pending,Some(cursor_test_policy(1,true,45)),t+Duration::from_millis(3),
            &mut ||panic!("no active route"),|_,_,_,_|panic!("manual preemption must retire reply"));
        assert!(matches!(s.cursor_begin(t+Duration::from_millis(35),|_|None,
            &mut ||panic!("manual idle")),CursorBegin::Idle));
        let next=cursor_test_pad(0,42,6);
        s.replace_pads([Some(next),None,None,None]);
        assert!(!s.cursor.manual.contains(&seat));
        let fresh=cursor_send(&mut s,t+Duration::from_millis(36),|_|None);
        assert_eq!(fresh.query.connection,6);
        let mut cleared=0;
        s.cursor_finish(&fresh,Some(cursor_test_policy(2,false,45)),t+Duration::from_millis(40),
            &mut ||panic!("valid"),|_,_,_,map|{assert_eq!(map.0.get(&Control::A),Some(&vec![Output::Pad(Control::Y)]));true});
        // The helper is the exact one invoked BEFORE update_actions writes
        // its normal mapping, with a synthetic clear sink in this test.
        s.cursor_manual_for(pad_handle(0,next),&mut ||cleared+=1);
        assert_eq!(cleared,1);
        assert!(s.cursor.installed.is_none() && s.cursor_candidate().is_none());
    }

    #[test]
    fn w52_cursor_input_connection_timeout_document_and_no_reply_retire_without_replay() {
        let mut s=cursor_fixture();
        let t=Instant::now();
        let first=cursor_send(&mut s,t,|_|None);
        s.cursor_finish(&first,Some(cursor_test_policy(1,true,45)),t+Duration::from_millis(45),
            &mut ||panic!("nothing installed"),|_,_,_,_|panic!("expiry inclusive"));
        assert!(s.cursor.installed.is_none());
        let second=cursor_send(&mut s,t+Duration::from_millis(60),|_|None);
        // Observe a replacement connection, never inherit the old request.
        let newer=cursor_test_pad(0,42,8);
        s.replace_pads([Some(newer),None,None,None]);
        assert!(matches!(s.cursor_begin(t+Duration::from_millis(100),|_|None,
            &mut ||panic!("pending")),CursorBegin::Idle)); // still one outstanding call
        s.cursor_finish(&second,Some(cursor_test_policy(2,true,45)),t+Duration::from_millis(101),
            &mut ||panic!("nothing installed"),|_,_,_,_|panic!("old endpoint"));
        let third=cursor_send(&mut s,t+Duration::from_millis(105),|_|None);
        s.action_document.as_mut().unwrap().revision=8;
        s.cursor_finish(&third,Some(cursor_test_policy(3,true,45)),t+Duration::from_millis(106),
            &mut ||panic!("nothing installed"),|_,_,_,_|panic!("old document"));
        let fresh=cursor_send(&mut s,t+Duration::from_millis(140),|_|None);
        assert_eq!(fresh.query.revision,8);
        s.cursor_finish(&fresh,None,t+Duration::from_millis(141),
            &mut ||panic!("nothing installed"),|_,_,_,_|panic!("missing reply"));
        assert!(s.cursor.installed.is_none());
        let fourth=cursor_send(&mut s,t+Duration::from_millis(172),|_|None);
        let mut wrong=cursor_test_policy(9,true,45);
        wrong.key="Drive".into();
        s.cursor_finish(&fourth,Some(wrong),t+Duration::from_millis(173),
            &mut ||panic!("nothing installed"),|_,_,_,_|panic!("wrong configured side"));
        assert!(s.cursor.installed.is_none());
        // An ambiguous second shared seat cannot be ignored, even malformed.
        s.replace_pads([Some(newer),Some(cursor_test_pad(1,0,0)),None,None]);
        assert!(matches!(s.cursor_begin(t+Duration::from_millis(205),|_|panic!("no query"),
            &mut ||panic!("nothing installed")),CursorBegin::Idle));
    }

    #[test]
    fn w52_cursor_input_expiry_retires_real_route_and_never_replays_old_delivery() {
        let mut s=cursor_fixture();
        let t=Instant::now();
        let first=cursor_send(&mut s,t,|_|None);
        s.cursor_finish(&first,Some(cursor_test_policy(6,true,30)),t+Duration::from_millis(2),
            &mut ||panic!("valid"),|_,_,_,_|true);
        let mut clears=0;
        s.cursor_refresh_with(t+Duration::from_millis(30),&mut ||clears+=1);
        assert_eq!(clears,1);
        assert!(s.cursor.installed.is_none());
        let fresh=cursor_send(&mut s,t+Duration::from_millis(31),|_|panic!("expired delivery not acknowledged"));
        assert_eq!(fresh.query.delivered,None);
        s.cursor_finish(&fresh,Some(cursor_test_policy(7,true,45)),t+Duration::from_millis(32),
            &mut ||panic!("no old route"),|_,_,_,_|false);
        assert!(s.cursor.installed.is_none(),"refused real route is not a receipt");
    }

    #[test]
    fn w53_authored_layer_wrong_parent_never_enters_effective_stack_or_receipt() {
        use ActionUpdate::{Activate, ClearLayers, Set};
        const PRIVATE: &str = "AuroraLayer_1";
        // Identical captions, distinct immutable keys. Only this synthetic
        // private layer has a real native group; ordinary authored mappings
        // alone do not create Steam Input actions.
        let walk = r#""preset" { "id" "0" "name" "Walk" "group_source_bindings" { "1" "right_joystick active" } }"#;
        let drive = r#""preset" { "id" "1" "name" "Drive" "group_source_bindings" { "1" "right_joystick active" } "aurora_ordinary_bindings" { "A" "xinput_button Y" } }"#;
        let source = r#""controller_mappings" {
            "actions" { "Walk" { "title" "Same" } "Drive" { "title" "Same" } }
            "aurora_layer_serial" "1"
            "action_layers" { "AuroraLayer_1" { "title" "Overlay" "aurora_layer_author_version" "1" "aurora_parent_set_key" "Walk" } CAP_DEFS }
            "group" { "id" "1" "mode" "joystick_move" "gameactions" { "Walk" "Look" } }
            "group" { "id" "2" "mode" "joystick_camera" "gameactions" { "Walk" "Look" } }
            BASE_PRESETS
            "preset" { "id" "2" "name" "AuroraLayer_1" "group_source_bindings" { "2" "right_joystick active" } "aurora_ordinary_bindings" { "A" "xinput_button X" } }
            CAP_PRESETS
        }"#;
        let extras = (0..MAX_ACTIVE_LAYERS).map(|i| format!("Imported{i}")).collect::<Vec<_>>();
        let source = source.replace("CAP_DEFS", &extras.iter().map(|key| format!(r#""{key}" {{}}"#)).collect::<Vec<_>>().join(" "))
            .replace("CAP_PRESETS", &extras.iter().enumerate().map(|(n, key)| format!(r#""preset" {{ "id" "{}" "name" "{key}" }}"#, n + 3)).collect::<Vec<_>>().join(" "));
        let fixture = |first_walk: bool| source.replace("BASE_PRESETS", &if first_walk {
            format!("{walk} {drive}")
        } else { format!("{drive} {walk}") });
        let doc = LayoutDocument::parse(&fixture(true)).unwrap();
        let compile = |d: &LayoutDocument| Some(Bindings::compile(d).unwrap());
        let now = Instant::now();
        let shared = |slot, device_id| SteamInputPad {
            device_id, calibrated: true, pad: Pad { rx: 10000, ..Default::default() },
            legacy_seat: Some(LegacySeat::Shared { slot, device_id, connection: 5 }), ..Default::default()
        };
        let one = shared(0, 41); let two = shared(1, 42);
        let h1 = pad_handle(0, one); let h2 = pad_handle(1, two);
        let mut s = Input { bindings: compile(&doc), sets: vec!["Walk".into(), "Drive".into(), PRIVATE.into()],
            actions: vec!["Look".into()], pads: [Some(one), Some(two), None, None], polled: Some(now),
            cal: Some(PadCalibration::default()),
            action_document: Some(InputActionDocument { instance: 2, revision: 7, sha256: analog_document_digest(&doc) }),
            ..Input::default() };
        let legacy_output = |s: &Input, p: SteamInputPad| {
            let (base, ls) = &s.legacy_active[&p.legacy_seat.unwrap()];
            s.legacy_mapping(&doc, *base, ls).0.get(&Control::A).cloned()
        };

        s.update_actions(h2, Set(2));
        s.queue_action_readback(h2, now);
        let drive_receipt = s.action_outbox[&42].observation.sequence;
        for _ in 0..2 { s.activate_named_layer(ALL, 3, now); }
        assert_eq!(s.action_outbox[&42].observation.sequence, drive_receipt,
            "a rejected private operation must not renew the Drive receipt");
        assert_eq!(s.reported_layers(h1), &[3]); // native implicit Walk
        assert!(s.reported_layers(h2).is_empty()); // explicit Drive
        assert_eq!(s.action_outbox[&41].observation.layers, [PRIVATE]);
        assert_eq!(s.action_outbox[&42].observation.set.as_deref(), Some("Drive"));
        assert!(s.action_outbox[&42].observation.layers.is_empty());
        assert_eq!(s.read_analog_current(h1, 1, now).unwrap().0, 8);
        assert_eq!(s.read_analog_current(h2, 1, now).unwrap().0, 6);
        assert_eq!(legacy_output(&s, one), Some(vec![Output::Pad(Control::X)]));
        assert_eq!(legacy_output(&s, two), Some(vec![Output::Pad(Control::Y)]));
        assert!(s.legacy_active[&two.legacy_seat.unwrap()].1.is_empty());
        // Even a stale unfiltered name cannot override the native mixer.
        assert!(s.bindings.as_ref().unwrap().active("Drive", &[PRIVATE.into()]).iter()
            .all(|(_, group)| group.mode != "joystick_camera"));

        for import in &extras {
            let id = intern(&mut s.sets, import);
            s.update_actions(h2, Activate(id));
        }
        assert_eq!(s.reported_layers(h2).len(), MAX_ACTIVE_LAYERS);
        assert_eq!(s.reported_layers(h2).last(), Some(&(3 + MAX_ACTIVE_LAYERS as u64)));
        assert!(!s.reported_layers(h2).contains(&3));
        s.update_actions(h2, ClearLayers);
        s.update_actions(h2, Set(1));
        s.update_actions(h2, Activate(3)); // explicit Walk survives order changes
        let reordered = LayoutDocument::parse(&fixture(false)).unwrap();
        s.action_outbox.clear();
        s.action_document = None;
        s.replace_game_bindings(compile(&reordered));
        s.action_document = Some(InputActionDocument { instance: 2, revision: 8, sha256: analog_document_digest(&reordered) });
        s.queue_action_readback(ALL, now);
        assert_eq!(s.action_outbox[&41].observation.set.as_deref(), Some("Drive"));
        assert!(s.reported_layers(h1).is_empty());  // native implicit is now Drive
        assert_eq!(s.reported_layers(h2), &[3]);
        assert_eq!(s.read_analog_current(h1, 1, now).unwrap().0, 6);
        assert_eq!(s.read_analog_current(h2, 1, now).unwrap().0, 8);
        // The actual legacy startup still selects id 0 (Walk), unlike native preset order.
        assert_eq!(s.legacy_active[&one.legacy_seat.unwrap()].1, vec![3]);
        s.update_actions(h2, Set(2)); s.update_actions(h2, Set(1));
        assert!(s.reported_layers(h2).is_empty());
        s.update_actions(h2, Activate(3));

        let plain = fixture(true).replace(r#""aurora_layer_author_version" "1" "aurora_parent_set_key" "Walk""#, "");
        let imported = LayoutDocument::parse(&plain).unwrap();
        s.replace_game_bindings(compile(&imported));
        assert!(s.reported_layers(h2).is_empty(), "private activation must not turn into an import");
        s.update_actions(h2, Set(2)); s.update_actions(h2, Activate(3));
        assert_eq!(s.reported_layers(h2), &[3], "marker-free import is still explicit and unrestricted");
        s.update_actions(h2, Set(1)); s.update_actions(h2, Activate(3));
        s.replace_game_bindings(compile(&doc));
        assert!(s.reported_layers(h2).is_empty(), "old imported handle cannot acquire verified ownership by reload");
        s.update_actions(h2, Activate(3));
        for broken in [fixture(true).replace(r#""aurora_layer_author_version" "1""#, ""),
                       fixture(true).replace(r#""aurora_parent_set_key" "Walk""#, r#""aurora_parent_set_key" "absent""#)] {
            s.replace_game_bindings(compile(&LayoutDocument::parse(&broken).unwrap()));
            s.update_actions(h2, Activate(3));
            assert!(s.reported_layers(h2).is_empty());
        }
        s.replace_game_bindings(compile(&doc));
        assert!(s.reported_layers(h2).is_empty(), "retired entry must not resurrect");
        s.update_actions(h2, Set(0)); s.update_actions(h2, Activate(3));
        assert!(s.reported_layers(h2).is_empty(), "unknown base is not a parent");
        s.replace_game_bindings(None);
        s.replace_manifest_bindings(compile(&doc));
        s.update_actions(h2, Set(1)); s.update_actions(h2, Activate(3));
        assert!(s.reported_layers(h2).is_empty(), "a manifest alone cannot certify a private parent");
    }

    #[test]
    fn w52_legacy_active_layers_are_pinned_to_live_connections_and_not_resurrected() {
        use Control::*;
        let source = r#""controller_mappings" {
            "action_layers" { "Aux" {} }
            "preset" { "id" "0" "name" "Default" "group_source_bindings" { "1" "button_diamond active" } }
            "preset" { "id" "1" "name" "Aux" "group_source_bindings" { "2" "button_diamond active" } }
            "preset" { "id" "2" "name" "Drive" }
            "group" { "id" "1" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button B" } } } } } }
            "group" { "id" "2" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "xinput_button Y" } } } } } }
        }"#;
        let doc = LayoutDocument::parse(source).unwrap();
        let pad = |slot, device_id, connection| SteamInputPad { device_id,
            legacy_seat: Some(LegacySeat::Shared { slot, device_id, connection }), ..Default::default() };
        let first = pad(0, 42, 5);
        let other = pad(1, 55, 3);
        let first_seat = first.legacy_seat.unwrap();
        let other_seat = other.legacy_seat.unwrap();
        // The test feeds the production action-state mixer but has no live
        // document publication, so no global routes, devices or I/O are used.
        let mut s = Input { bindings: Bindings::compile(&doc),
            sets: vec!["Default".into(), "Aux".into(), "Drive".into()],
            pads: [Some(first), Some(other), None, None], ..Input::default() };
        let maps_a = |s: &Input, seat| {
            let (base, layers) = s.legacy_active.get(&seat)?;
            s.legacy_mapping(&doc, *base, layers).0.remove(&A)
        };
        s.update_actions(ALL, ActionUpdate::Activate(2));
        assert_eq!(maps_a(&s, first_seat), Some(vec![Output::Pad(Y)]));
        assert_eq!(maps_a(&s, other_seat), Some(vec![Output::Pad(Y)]));
        s.update_actions(pad_handle(0, first), ActionUpdate::Deactivate(2));
        assert_eq!(maps_a(&s, first_seat), Some(vec![Output::Pad(B)]));
        assert_eq!(maps_a(&s, other_seat), Some(vec![Output::Pad(Y)]));
        s.update_actions(ALL, ActionUpdate::Activate(2));
        s.update_actions(pad_handle(0, first), ActionUpdate::Set(3));
        assert_eq!(maps_a(&s, first_seat), None); // explicit set switch clears its layers
        let replacement = pad(0, 42, 6);
        s.replace_pads([Some(replacement), Some(other), None, None]);
        assert!(!s.legacy_active.contains_key(&first_seat));
        assert!(!s.legacy_active.contains_key(&replacement.legacy_seat.unwrap()));
        assert_eq!(maps_a(&s, other_seat), Some(vec![Output::Pad(Y)]));
        let without_layer = source.replace(
            r#""preset" { "id" "1" "name" "Aux" "group_source_bindings" { "2" "button_diamond active" } }"#, "");
        s.replace_game_bindings(Bindings::compile(&LayoutDocument::parse(&without_layer).unwrap()));
        s.replace_game_bindings(Bindings::compile(&doc));
        assert_eq!(maps_a(&s, other_seat), Some(vec![Output::Pad(B)]));
    }

    #[test]
    fn action_set_changes_clear_layers_but_repeats_preserve_order() {
        use ActionUpdate::*;
        let mut s = Input::default();
        s.update_actions(1, Set(10));
        s.update_actions(1, Activate(11));
        s.update_actions(1, Activate(12));
        s.update_actions(1, Set(10));
        s.update_actions(1, Activate(11));
        assert_eq!(s.reported_layers(1), &[11, 12]);
        s.update_actions(1, Deactivate(11));
        s.update_actions(1, Activate(11));
        assert_eq!(s.reported_layers(1), &[12, 11]);
        s.update_actions(1, Set(20));
        assert_eq!(s.action_state(1).unwrap().0, 20);
        assert!(s.reported_layers(1).is_empty());
    }

    #[test]
    fn action_set_broadcast_preserves_per_device_state() {
        use ActionUpdate::*;
        let mut s = Input::default();
        s.update_actions(ALL, Set(10));
        s.update_actions(ALL, Activate(11));
        s.update_actions(1, Activate(12));
        assert_eq!(s.action_state(1).unwrap().0, 10);
        assert_eq!(s.reported_layers(1), &[11, 12]);
        assert_eq!(s.reported_layers(2), &[11]);
        s.update_actions(2, Set(20));
        assert!(s.reported_layers(2).is_empty());
        s.update_actions(2, Activate(21));
        s.update_actions(ALL, Set(10));
        assert_eq!(s.reported_layers(1), &[11, 12]);
        assert_eq!(s.action_state(2).unwrap().0, 10);
        assert!(s.reported_layers(2).is_empty());
        s.update_actions(ALL, Activate(13));
        s.update_actions(ALL, Activate(11));
        assert_eq!(s.reported_layers(1), &[11, 12, 13]);
        assert_eq!(s.reported_layers(2), &[13, 11]);
        assert_eq!(s.reported_layers(3), &[11, 13]);
        s.update_actions(3, Deactivate(11));
        assert_eq!(s.reported_layers(3), &[13]);
        s.update_actions(ALL, Deactivate(13));
        assert_eq!(s.reported_layers(1), &[11, 12]);
        assert_eq!(s.reported_layers(2), &[11]);
        assert!(s.reported_layers(3).is_empty());
        s.update_actions(ALL, ClearLayers);
        for handle in [1, 2, 3, ALL] {
            assert_eq!(s.action_state(handle).unwrap().0, 10);
            assert!(s.reported_layers(handle).is_empty());
        }
    }

    #[test]
    fn action_set_output_respects_sdk_buffer_size() {
        use ActionUpdate::*;
        let mut s = Input::default();
        s.update_actions(ALL, ClearLayers);
        s.update_actions(1, Deactivate(11));
        assert!(s.action_state(1).is_none());
        s.update_actions(1, Set(10));
        for layer in 11..=27 {
            s.update_actions(1, Activate(layer));
        }
        assert_eq!(s.reported_layers(1).len(), 16);
    }

    const CONFIG: &str = r##""controller_mappings"
{
	"version"		"3"
	"controller_type"		"controller_xboxone"
	"actions" { "InGame" { "title" "#Set" } "Menu" { "title" "#Menu" } }
	"action_layers" { "Aim" { "title" "#Aim" } }
	"group" { "id" "0" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame jump, Jump, " } } } } } }
	"group" { "id" "1" "mode" "joystick_move" "gameactions" { "InGame" "Move" } }
	"group" { "id" "2" "mode" "trigger" "inputs" { "click" { "activators" { "Full_Press" { "bindings" { "binding" "game_action InGame fire, , " } } } } } "gameactions" { "InGame" "Throttle" } }
	"group" { "id" "3" "mode" "four_buttons" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" { "binding" "game_action Menu select, , " } } } } } }
	"preset" { "id" "0" "name" "InGame" "group_source_bindings" { "0" "button_diamond active" "1" "left_joystick active" "2" "right_trigger active" } }
	"preset" { "id" "1" "name" "Menu" "group_source_bindings" { "3" "button_diamond active" } }
	"preset" { "id" "2" "name" "Aim" "group_source_bindings" { "3" "button_diamond active" } }
}"##;

    #[test]
    fn invalid_handles_and_removed_sets_do_not_reactivate_other_actions() {
        let names = vec!["old".into()];
        assert!(named(&names, 0).is_none() && named(&names, u64::MAX).is_none());
        assert_eq!(named(&names, 1).map(String::as_str), Some("old"));
        let b = Bindings::parse(CONFIG).unwrap();
        assert!(b.active("removed", &["Aim".into()]).is_empty());
        assert!(b.active("InGame", &["Menu".into()]).iter().all(|(_, g)| !g.inputs.iter().any(|(_, a)| a.contains(&"select".to_owned()))));
        assert!(!b.active("", &[]).is_empty());
        let actions_for = |layer: &[String]| b.active("InGame", layer).into_iter()
            .filter(|(s, _)| *s == "button_diamond").flat_map(|(_, g)| g.inputs.iter())
            .flat_map(|(_, a)| a.iter().cloned()).collect::<Vec<_>>();
        assert_eq!(actions_for(&[]), ["jump"]);
        assert_eq!(actions_for(&["Aim".into()]), ["select"]);
        assert_eq!(actions_for(&[]), ["jump"]);
    }

    #[test]
    fn activating_a_layer_first_does_not_choose_the_first_interned_name_as_a_set() {
        let mut s = Input::default();
        let aim = intern(&mut s.sets, "Aim");
        s.update_actions(1, ActionUpdate::Activate(aim));
        assert_eq!(s.action_state(1).unwrap().0, IMPLICIT_SET);
        s.replace_game_bindings(Bindings::parse(CONFIG));
        assert_eq!(s.reported_layers(1), &[aim]);
        let mut changed = Bindings::parse(CONFIG).unwrap();
        changed.layers.clear();
        s.replace_game_bindings(Some(changed));
        assert!(s.reported_layers(1).is_empty());
    }

    #[test]
    fn corrupt_calibration_is_neutral() {
        let pad = Pad { lx: 12000, lt: 255, ..Default::default() };
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let cal = PadCalibration { left_deadzone: bad, trigger_threshold: bad, ..Default::default() };
            assert_eq!(analog_value(&pad, "left_joystick", "joystick_move", &cal, false), (6, 0.0, 0.0));
            assert_eq!(analog_value(&pad, "left_trigger", "trigger", &cal, false), (10, 0.0, 0.0));
            assert!(!pressed(&pad, "left_trigger", "trigger", "edge", &cal, false));
            assert!(!pressed(&pad, "left_trigger", "trigger", "click", &cal, false));
        }
    }

    #[test]
    fn opened_binding_must_remain_under_the_root_and_within_the_shared_budget() {
        let dir = std::env::temp_dir().join(format!("aurora-bound-child-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("inside")).unwrap();
        let root = std::fs::canonicalize(dir.join("inside")).unwrap();
        let child = root.join("config.vdf");
        let outside = dir.join("sibling.vdf");
        std::fs::write(&child, b"yes").unwrap();
        std::fs::write(&outside, b"no").unwrap();
        let mut budget = 5;
        assert_eq!(read_bounded_text(&outside, Some(&root), &mut budget), None);
        assert_eq!(read_bounded_text(&child, Some(&root), &mut budget).as_deref(), Some("yes"));
        assert_eq!(budget, 2);
        assert_eq!(read_bounded_text(&child, Some(&root), &mut budget), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn child_paths_are_portable_relative_regular_files_only() {
        let dir = std::env::temp_dir().join(format!("aurora-child-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("test.vdf"), b"ok").unwrap();
        assert!(safe_manifest_child(&dir, r"sub\test.vdf").is_some());
        for bad in [r"..\outer.vdf", "../outer.vdf", "/outside", r"C:\outside", r"\\server\path", "a:b", "sub", "sub\n"] {
            assert!(safe_manifest_child(&dir, bad).is_none());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stick_directions_follow_each_sides_radial_deadzone() {
        let cal = PadCalibration { left_deadzone: 0.25, right_deadzone: 0.10, ..Default::default() };
        for (x, y, direction) in [
            (19660, 0, "dpad_east"),
            (-19660, 0, "dpad_west"),
            (0, 19660, "dpad_north"),
            (0, -19660, "dpad_south"),
        ] {
            let p = Pad { lx: x, rx: x, ly: y, ry: y, ..Default::default() };
            for (source, expected) in [("left_joystick", false), ("right_joystick", true)] {
                let (_, ax, ay) = analog_value(&p, source, "joystick_move", &cal, false);
                assert_eq!(ax.abs().max(ay.abs()) > 0.5, expected);
                assert_eq!(pressed(&p, source, "dpad", direction, &cal, false), expected);
                assert!(pressed(&p, source, "dpad", direction, &cal, true));
                assert!(!pressed(&Pad::default(), source, "dpad", direction, &cal, true));
            }
        }
    }

    #[test]
    fn edge_uses_vector_length_and_camera_does_not_flip_digital_north() {
        let cal = PadCalibration { left_deadzone: 0.25, ..Default::default() };
        let p = Pad { lx: 21100, ly: 21100, ry: i16::MAX, ..Default::default() };
        assert!(!pressed(&p, "left_joystick", "dpad", "edge", &cal, false));
        assert!(pressed(&p, "left_joystick", "dpad", "edge", &cal, true));
        assert!(pressed(&p, "right_joystick", "joystick_camera", "dpad_north", &cal, false));
        assert_eq!(analog_value(&p, "right_joystick", "joystick_camera", &cal, false), (8, 0.0, -12.0));
    }

    #[test]
    fn common_origin_positions_round_trip_across_xb360_ds5_and_deck() {
        for (target, family, south, west, right_click, east) in [
            ("xb360", pads_shm::SLOT_FAMILY_XBOX, 153, 155, 164, 180),
            ("ds5", pads_shm::SLOT_FAMILY_PLAYSTATION, 258, 261, 291, 307),
            ("deck-uhid", pads_shm::SLOT_FAMILY_GENERIC, 333, 335, 358, 381),
        ] {
            let kind = reported_type(family, layout_target(target));
            for (src, dst) in [(114, south), (116, west), (125, right_click), (141, east)] {
                assert_eq!(translate(kind, src), dst);
                assert_eq!(translate(3, dst), src);
            }
            assert_eq!(translate(kind, -1), 0);
            assert_eq!(origin_at(kind, usize::MAX), 0);
            assert_eq!(translate(kind, 147), 0); // Share has no common EXboxOrigin
        }
        assert_eq!(reported_type(pads_shm::SLOT_FAMILY_XBOX, layout_target("ds5")), 3);
        assert_eq!(origin_text(261), "Square");
    }

    #[test]
    fn maps_pad_to_actions() {
        let b = Bindings::parse(CONFIG).unwrap();
        assert_eq!(b.layers, vec!["Aim"]);
        let pad = Pad { buttons: A, rt: 255, lx: 32767, ..Default::default() };
        let cal = PadCalibration::default();
        let act = b.active("InGame", &[]);
        let jump = act.iter().any(|(s, g)| g.inputs.iter().any(|(i, a)| a.contains(&"jump".to_string()) && pressed(&pad, s, &g.mode, i, &cal, false)));
        let fire = act.iter().any(|(s, g)| g.inputs.iter().any(|(i, a)| a.contains(&"fire".to_string()) && pressed(&pad, s, &g.mode, i, &cal, false)));
        assert!(jump && fire);
        let (mode, x, _) = act.iter().find(|(_, g)| g.analog.contains(&"Move".to_string())).map(|(s, g)| analog_value(&pad, s, &g.mode, &cal, false)).unwrap();
        assert_eq!(mode, 6);
        assert!(x > 0.99);
        // Deadzone filters small stick movement on uncalibrated pads, skips double-deadzone on calibrated pads.
        let small = Pad { lx: 4000, ..Default::default() };
        assert_eq!(analog_value(&small, "left_joystick", "joystick_move", &cal, false).1, 0.0);
        assert!(analog_value(&small, "left_joystick", "joystick_move", &cal, true).1 > 0.1);
        // The layer replaces button_diamond: A now selects.
        let layered = b.active("InGame", &["Aim".to_string()]);
        assert!(layered.iter().any(|(s, g)| *s == "button_diamond" && g.inputs.iter().any(|(_, a)| a.contains(&"select".to_string()))));
        assert_eq!(origin("right_trigger", "click"), 125);
    }

    #[test]
    fn manifest_path_loads_adjacent_xbox_bindings() {
        let dir = std::env::temp_dir().join(format!("aurora-input-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let xbox_vdf = dir.join("xbox.vdf");
        std::fs::write(&xbox_vdf, CONFIG).unwrap();
        let manifest = dir.join("game_actions.vdf");
        std::fs::write(
            &manifest,
            r#""In Game Actions"
{
    "configuration"
    {
        "0" { "controller_type" "controller_xboxone" "path" "xbox.vdf" }
    }
}"#,
        )
        .unwrap();
        let loaded = load_bindings_from_manifest(manifest.to_str().unwrap()).expect("should load xbox.vdf from manifest");
        assert!(!loaded.presets.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
