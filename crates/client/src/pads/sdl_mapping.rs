//! Linux `evdev` capability-grounded validation and repair for SDL gamepad
//! mapping strings (`SDL_GAMECONTROLLERCONFIG`).
//!
//! Why this exists:
//! Aurora exports connected controllers' SDL3 mapping strings to launched games
//! via `SDL_GAMECONTROLLERCONFIG`. If SDL3's `SDL_GetGamepadMappingForID`
//! returns an incomplete or mismatched entry (for example, an `045e:028e` Xbox
//! 360 Controller mapping that omits all analog stick/trigger axes and maps
//! D-pad to `dpup:b9..b12` instead of Linux `xpad`'s hat `h0.1/h0.4/h0.8/h0.2`),
//! injecting that broken line into `SDL_GAMECONTROLLERCONFIG` actively overrides
//! SDL2/SDL3/Proton's built-in mappings in-game and kills sticks, triggers, and
//! D-pad.
//!
//! Two complementary layers prevent this cleanly:
//! 1. **General Linux `evdev` capability repair** ([`repair_linux_evdev_sdl_mapping`]):
//!    Reads the real kernel `capabilities/key` and `capabilities/abs` bitmasks
//!    and derives SDL's exact `SDL_sysjoystick.c` (`ConfigJoystick`) button,
//!    axis, and hat indices. Any missing/out-of-range axes, broken D-pad
//!    bindings, or missing buttons are repaired generically for all Linux
//!    `evdev` gamepads while preserving valid existing bindings and metadata.
//! 2. **Cross-platform launch-time guard** ([`repair_sdl_mapping_line`]):
//!    Pure string-level safety net ensuring a broken Linux USB `xpad`
//!    (`045e:028e`) mapping can never be injected into `SDL_GAMECONTROLLERCONFIG`
//!    even when sysfs capabilities are unavailable.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

const BTN_JOYSTICK: usize = 0x120;
const KEY_MAX: usize = 0x2ff;

const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133; // Linux UAPI alias: BTN_X on xpad
const BTN_WEST: u16 = 0x134;  // Linux UAPI alias: BTN_Y on xpad
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;
const BTN_DPAD_UP: u16 = 0x220;
const BTN_DPAD_DOWN: u16 = 0x221;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: usize = 0x10;
const ABS_HAT3Y: usize = 0x17;
const ABS_MT_SLOT: usize = 0x2f;

/// Canonical Linux `xpad` (`045e:028e`) sysfs `capabilities/key` bitmap (64-bit
/// words, MSW first): `BTN_SOUTH`, `BTN_EAST`, `BTN_X`/`BTN_NORTH`,
/// `BTN_Y`/`BTN_WEST`, `BTN_TL`, `BTN_TR`, `BTN_SELECT`, `BTN_START`,
/// `BTN_MODE`, `BTN_THUMBL`, `BTN_THUMBR`.
const XPAD_360_KEY_CAPS: &str = "7cdb000000000000 0 0 0 0";
/// Canonical Linux `xpad` (`045e:028e`) sysfs `capabilities/abs` bitmap:
/// `ABS_X`, `ABS_Y`, `ABS_Z`, `ABS_RX`, `ABS_RY`, `ABS_RZ`, `ABS_HAT0X`, `ABS_HAT0Y`.
const XPAD_360_ABS_CAPS: &str = "3003f";

/// Linux `evdev` capability-derived SDL joystick indices matching
/// `SDL_sysjoystick.c` (`ConfigJoystick`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EvdevGamepadLayout {
    pub nbuttons: u16,
    pub naxes: u16,
    pub nhats: u16,
    // SDL numbers compact hat pairs, even if only one axis is reported.
    // X supplies left/right, Y supplies up/down; count alone is not proof.
    hat_masks: [u8; 4],
    pub a: Option<u16>,
    pub b: Option<u16>,
    pub x: Option<u16>,
    pub y: Option<u16>,
    pub leftshoulder: Option<u16>,
    pub rightshoulder: Option<u16>,
    pub back: Option<u16>,
    pub start: Option<u16>,
    pub guide: Option<u16>,
    pub leftstick: Option<u16>,
    pub rightstick: Option<u16>,
    /// `[up, down, left, right]` button indices when `BTN_DPAD_UP..RIGHT` are advertised.
    pub dpad_buttons: Option<[u16; 4]>,
    /// Hat index (normally `0`) when `ABS_HAT0X` and `ABS_HAT0Y` are advertised.
    pub hat0: Option<u16>,
    pub leftx: Option<u16>,
    pub lefty: Option<u16>,
    pub rightx: Option<u16>,
    pub righty: Option<u16>,
    pub lefttrigger: Option<u16>,
    pub righttrigger: Option<u16>,
}

/// Check a bit in a Linux sysfs `/sys/class/input/*/device/capabilities/*`
/// bitmap (space-separated hex `unsigned long` words, most-significant word first).
pub(crate) fn cap_bit(caps: &str, bit: usize) -> bool {
    let bits_per_word = usize::BITS as usize;
    let words: Vec<&str> = caps.split_whitespace().collect();
    let word_from_lsb = bit / bits_per_word;
    if word_from_lsb >= words.len() {
        return false;
    }
    let idx = words.len() - 1 - word_from_lsb;
    usize::from_str_radix(words[idx], 16).is_ok_and(|w| (w >> (bit % bits_per_word)) & 1 != 0)
}

fn is_steam_deck_evdev(vendor: u16, product: u16, name: &str) -> bool {
    vendor == 0x28de && (product == 0x1205 || product == 0x12f0 || name.to_ascii_lowercase().contains("steam deck"))
}

impl EvdevGamepadLayout {
    /// Derive SDL's exact Linux `evdev` button/axis/hat numbering from sysfs
    /// `capabilities/key` and `capabilities/abs` bitmaps.
    pub(crate) fn from_sysfs_caps(
        key_caps: &str,
        abs_caps: &str,
        vendor: u16,
        product: u16,
        name: &str,
    ) -> Option<Self> {
        // `hid-steam` repurposes ABS_HAT0X..ABS_HAT2Y for trackpads and triggers.
        if is_steam_deck_evdev(vendor, product, name) {
            return None;
        }

        // Mirror SDL's `SDL_sysjoystick.c` (`ConfigJoystick`) button scan order:
        // `BTN_JOYSTICK..=KEY_MAX` first, then `0..BTN_JOYSTICK`.
        let mut key_map: BTreeMap<u16, u16> = BTreeMap::new();
        let mut nbuttons = 0u16;
        for code in BTN_JOYSTICK..=KEY_MAX {
            if cap_bit(key_caps, code) {
                key_map.insert(code as u16, nbuttons);
                nbuttons = nbuttons.saturating_add(1);
            }
        }
        for code in 0..BTN_JOYSTICK {
            if cap_bit(key_caps, code) {
                key_map.insert(code as u16, nbuttons);
                nbuttons = nbuttons.saturating_add(1);
            }
        }

        // Mirror `ConfigJoystick` axis & hat scan order: `0..ABS_MT_SLOT`
        // skipping `ABS_HAT0X..=ABS_HAT3Y`, followed by hat pairs.
        let mut abs_map: BTreeMap<u16, u16> = BTreeMap::new();
        let mut naxes = 0u16;
        for code in 0..ABS_MT_SLOT {
            if (ABS_HAT0X..=ABS_HAT3Y).contains(&code) {
                continue;
            }
            if cap_bit(abs_caps, code) {
                abs_map.insert(code as u16, naxes);
                naxes = naxes.saturating_add(1);
            }
        }
        let mut nhats = 0u16;
        let mut hat_masks = [0u8; 4];
        let mut hat0 = None;
        for hat_pair in 0..4usize {
            let hx = ABS_HAT0X + hat_pair * 2;
            let hy = hx + 1;
            let has_x = cap_bit(abs_caps, hx);
            let has_y = cap_bit(abs_caps, hy);
            if has_x || has_y {
                hat_masks[nhats as usize] =
                    (if has_x { 2 | 8 } else { 0 }) | (if has_y { 1 | 4 } else { 0 });
                if hat_pair == 0 && has_x && has_y {
                    hat0 = Some(nhats);
                }
                nhats = nhats.saturating_add(1);
            }
        }

        if nbuttons == 0 && naxes == 0 && nhats == 0 {
            return None;
        }

        // Linux `xpad` uses `BTN_X` (`0x133`) for X and `BTN_Y` (`0x134`) for Y;
        // positional Linux gamepad drivers (`hid-playstation`, etc.) use
        // `BTN_WEST` (`0x134`) for X and `BTN_NORTH` (`0x133`) for Y.
        let lower_name = name.to_ascii_lowercase();
        let xpad_xy = vendor == 0x045e || lower_name.contains("xbox") || lower_name.contains("x-box");
        let (x_code, y_code) = if xpad_xy { (BTN_NORTH, BTN_WEST) } else { (BTN_WEST, BTN_NORTH) };

        let dpad_buttons = match (
            key_map.get(&BTN_DPAD_UP).copied(),
            key_map.get(&BTN_DPAD_DOWN).copied(),
            key_map.get(&BTN_DPAD_LEFT).copied(),
            key_map.get(&BTN_DPAD_RIGHT).copied(),
        ) {
            (Some(up), Some(down), Some(left), Some(right)) => Some([up, down, left, right]),
            _ => None,
        };

        let leftx = abs_map.get(&ABS_X).copied();
        let lefty = abs_map.get(&ABS_Y).copied();
        let rightx = abs_map.get(&ABS_RX).copied();
        let righty = abs_map.get(&ABS_RY).copied();
        let has_right_stick = rightx.is_some() && righty.is_some();
        // Only treat ABS_Z/ABS_RZ as triggers when ABS_RX/ABS_RY are also
        // present (Linux Gamepad Spec); legacy HID pads without ABS_RX/ABS_RY
        // use ABS_Z/ABS_RZ for the right stick.
        let lefttrigger = if has_right_stick {
            abs_map.get(&ABS_Z).copied()
        } else {
            None
        }
        .or_else(|| abs_map.get(&ABS_BRAKE).copied());
        let righttrigger = if has_right_stick {
            abs_map.get(&ABS_RZ).copied()
        } else {
            None
        }
        .or_else(|| abs_map.get(&ABS_GAS).copied());

        Some(Self {
            nbuttons,
            naxes,
            nhats,
            hat_masks,
            a: key_map.get(&BTN_SOUTH).copied(),
            b: key_map.get(&BTN_EAST).copied(),
            x: key_map.get(&x_code).copied(),
            y: key_map.get(&y_code).copied(),
            leftshoulder: key_map.get(&BTN_TL).copied(),
            rightshoulder: key_map.get(&BTN_TR).copied(),
            back: key_map.get(&BTN_SELECT).copied(),
            start: key_map.get(&BTN_START).copied(),
            guide: key_map.get(&BTN_MODE).copied(),
            leftstick: key_map.get(&BTN_THUMBL).copied(),
            rightstick: key_map.get(&BTN_THUMBR).copied(),
            dpad_buttons,
            hat0,
            leftx,
            lefty,
            rightx,
            righty,
            lefttrigger,
            righttrigger,
        })
    }

    fn supports_hat(&self, hat: u16, mask: u8) -> bool {
        hat < self.nhats && self.hat_masks.get(hat as usize)
            .is_some_and(|&supported| supported & mask == mask)
    }

    /// Canonical Linux `xpad` / InputPlumber `xb360` (`045e:028e`) layout.
    pub(crate) fn linux_xpad_360() -> Self {
        Self::from_sysfs_caps(
            XPAD_360_KEY_CAPS,
            XPAD_360_ABS_CAPS,
            0x045e,
            0x028e,
            "Microsoft X-Box 360 pad",
        )
        .expect("canonical xpad 360 capability bitmaps are non-empty")
    }
}

fn parse_btn(raw: &str) -> Option<u16> {
    let digits = raw.strip_prefix('b')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn parse_hat(raw: &str) -> Option<(u16, u8)> {
    let rest = raw.strip_prefix('h')?;
    let (hat_str, mask_str) = rest.split_once('.')?;
    if hat_str.is_empty() || !hat_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hat: u16 = hat_str.parse().ok()?;
    let mask: u8 = match mask_str {
        "1" => 1,
        "2" => 2,
        "4" => 4,
        "8" => 8,
        _ => return None,
    };
    Some((hat, mask))
}

fn parse_axis(raw: &str) -> Option<u16> {
    let s = raw.strip_prefix('+').or_else(|| raw.strip_prefix('-')).unwrap_or(raw);
    let s = s.strip_suffix('~').unwrap_or(s);
    let digits = s.strip_prefix('a')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn binding_valid_for_layout(raw: &str, layout: &EvdevGamepadLayout) -> bool {
    if let Some(b) = parse_btn(raw) {
        b < layout.nbuttons
    } else if let Some((h, mask)) = parse_hat(raw) {
        layout.supports_hat(h, mask)
    } else if let Some(a) = parse_axis(raw) {
        a < layout.naxes
    } else {
        false
    }
}

fn is_linux_usb_xbox360_guid(guid: &str) -> bool {
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    // Linux evdev USB GUID (16 bytes LE):
    // [0..4]   bustype = 0x0003 (USB)
    // [4..8]   crc16 (any 4 hex chars)
    // [8..16]  vendor  = 0x045e -> "5e040000"
    // [16..24] product = 0x028e -> "8e020000"
    // [24..28] version (0100 InputPlumber, 1001/1401 xpad, 0001, etc.)
    // [28..32] driver_signature + driver_data = "0000" (Linux evdev)
    guid[0..4].eq_ignore_ascii_case("0300")
        && guid[8..16].eq_ignore_ascii_case("5e040000")
        && guid[16..24].eq_ignore_ascii_case("8e020000")
        && &guid[28..32] == "0000"
}

/// Extract the little-endian 16-bit USB/BT vendor ID from a 32-hex-char SDL
/// joystick GUID (bytes 4..6 LE with bytes 6..8 == `0000`).
#[allow(dead_code)]
pub(crate) fn sdl_guid_vendor_id(guid: &str) -> Option<u16> {
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if &guid[12..16] != "0000" {
        return None;
    }
    let lo = u8::from_str_radix(&guid[8..10], 16).ok()?;
    let hi = u8::from_str_radix(&guid[10..12], 16).ok()?;
    Some(u16::from_le_bytes([lo, hi]))
}

/// True for standard first-party gamepad vendors that SDL2/SDL3 and Proton
/// `winebus.sys` handle natively via evdev/HIDAPI (`045e:*` Microsoft/Xbox,
/// `054c:*` Sony/DualShock/DualSense, `057e:*` Nintendo/Switch Pro,
/// `28de:*` Valve/Steam Deck/Steam Controller).
#[allow(dead_code)]
pub(crate) fn is_standard_sdl_gamepad_guid(guid: &str) -> bool {
    matches!(
        sdl_guid_vendor_id(guid),
        Some(0x045e | 0x054c | 0x057e | 0x28de)
    )
}

fn is_metadata_field(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "platform" | "crc" | "hint" | "sdk" | "type" | "face"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AxisHalf {
    Full,
    Positive,
    Negative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PhysicalToken {
    Button(u16),
    Hat(u16, u8),
    Axis(u16, AxisHalf),
}

fn parse_physical_token(raw: &str) -> Option<PhysicalToken> {
    if let Some(b) = parse_btn(raw) {
        return Some(PhysicalToken::Button(b));
    }
    if let Some((h, mask)) = parse_hat(raw) {
        return Some(PhysicalToken::Hat(h, mask));
    }
    let (half, rest) = if let Some(r) = raw.strip_prefix('+') {
        (AxisHalf::Positive, r)
    } else if let Some(r) = raw.strip_prefix('-') {
        (AxisHalf::Negative, r)
    } else {
        (AxisHalf::Full, raw)
    };
    let rest = rest.strip_suffix('~').unwrap_or(rest);
    let digits = rest.strip_prefix('a')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let axis = digits.parse().ok()?;
    Some(PhysicalToken::Axis(axis, half))
}

fn canonical_stick_axis(key: &str) -> Option<&'static str> {
    let lower = key.to_ascii_lowercase();
    let stripped = lower
        .strip_prefix('+')
        .or_else(|| lower.strip_prefix('-'))
        .unwrap_or(&lower);
    match stripped {
        "leftx" => Some("leftx"),
        "lefty" => Some("lefty"),
        "rightx" => Some("rightx"),
        "righty" => Some("righty"),
        _ => None,
    }
}

fn validate_fields_common(
    guid: &str,
    fields: &[(String, String)],
    layout: Option<&EvdevGamepadLayout>,
) -> Result<(), &'static str> {
    const MAX_GENERIC_BUTTONS: u16 = 128;
    const MAX_GENERIC_AXES: u16 = 64;
    const MAX_GENERIC_HATS: u16 = 16;

    let is_linux_xpad360 = is_linux_usb_xbox360_guid(guid) && !has_non_linux_platform(fields);
    let has_xpad_dpad_buttons = is_linux_xpad360
        && ["dpup", "dpdown", "dpleft", "dpright"].into_iter().all(|k| {
            find_field(fields, k)
                .and_then(parse_btn)
                .is_some_and(|b| (11..=14).contains(&b))
        });

    let (max_buttons, max_axes, max_hats) = if let Some(l) = layout {
        (l.nbuttons, l.naxes, l.nhats)
    } else if is_linux_xpad360 {
        (if has_xpad_dpad_buttons { 15 } else { 11 }, 6, 1)
    } else {
        (MAX_GENERIC_BUTTONS, MAX_GENERIC_AXES, MAX_GENERIC_HATS)
    };

    let mut seen_logical: BTreeSet<String> = BTreeSet::new();
    let mut seen_buttons: BTreeSet<u16> = BTreeSet::new();
    let mut seen_hats: BTreeSet<(u16, u8)> = BTreeSet::new();
    let mut seen_axes: BTreeMap<u16, Vec<AxisHalf>> = BTreeMap::new();
    let mut stick_axes: BTreeSet<&'static str> = BTreeSet::new();

    for (key, val) in fields {
        if is_metadata_field(key) {
            continue;
        }
        let logical = canonical_face_key(key).map(str::to_owned).unwrap_or_else(|| key.to_ascii_lowercase());
        if !seen_logical.insert(logical) {
            return Err("duplicate logical control key");
        }
        let Some(token) = parse_physical_token(val) else {
            return Err("malformed physical binding token");
        };
        match token {
            PhysicalToken::Button(b) => {
                if b >= max_buttons {
                    return Err("button index out of range");
                }
                if !seen_buttons.insert(b) {
                    return Err("conflicting physical button index");
                }
            }
            PhysicalToken::Hat(h, mask) => {
                if h >= max_hats {
                    return Err("hat index out of range");
                }
                if layout.is_some_and(|l| !l.supports_hat(h, mask)) {
                    return Err("hat direction absent from evdev layout");
                }
                if !seen_hats.insert((h, mask)) {
                    return Err("conflicting physical hat binding");
                }
            }
            PhysicalToken::Axis(a, half) => {
                if a >= max_axes {
                    return Err("axis index out of range");
                }
                let entry = seen_axes.entry(a).or_default();
                let conflicts = entry.iter().any(|&existing| {
                    existing == AxisHalf::Full || half == AxisHalf::Full || existing == half
                });
                if conflicts {
                    return Err("conflicting physical axis index");
                }
                entry.push(half);
            }
        }
        if let Some(stick) = canonical_stick_axis(key) {
            stick_axes.insert(stick);
        }
    }

    if stick_axes.is_empty() {
        return Err("missing all four stick axes (leftx/lefty/rightx/righty)");
    }

    if is_linux_xpad360 {
        for required in ["leftx", "lefty", "rightx", "righty"] {
            if !stick_axes.contains(required) {
                return Err("incomplete stick axes on Linux USB Xbox 360 mapping");
            }
        }
    }

    if let Some(l) = layout {
        for (name, present) in [
            ("leftx", l.leftx.is_some()),
            ("lefty", l.lefty.is_some()),
            ("rightx", l.rightx.is_some()),
            ("righty", l.righty.is_some()),
        ] {
            if present && !stick_axes.contains(name) {
                return Err("mapping missing stick axis advertised by evdev layout");
            }
        }
    }

    Ok(())
}

/// Fail-closed validation for any candidate `SDL_GAMECONTROLLERCONFIG` mapping
/// line after repair. Returns `Err(reason)` if the line is malformed, lacks all
/// 4 stick axes (`leftx`/`lefty`/`rightx`/`righty`), has out-of-range indices,
/// or binds conflicting indices.
#[allow(dead_code)]
pub(crate) fn validate_sdl_mapping_line(raw: &str) -> Result<(), &'static str> {
    let Some((guid, _, fields)) = parse_mapping_line(raw) else {
        return Err("malformed SDL mapping syntax");
    };
    validate_fields_common(guid, &fields, None)
}

/// Fail-closed validation against a concrete Linux `evdev` capability layout.
#[allow(dead_code)]
pub(crate) fn validate_sdl_mapping_for_layout(
    raw: &str,
    layout: &EvdevGamepadLayout,
) -> Result<(), &'static str> {
    let Some((guid, _, fields)) = parse_mapping_line(raw) else {
        return Err("malformed SDL mapping syntax");
    };
    if has_non_linux_platform(&fields) {
        return Ok(());
    }
    validate_fields_common(guid, &fields, Some(layout))
}

fn parse_mapping_line(raw: &str) -> Option<(&str, &str, Vec<(String, String)>)> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let mut parts = raw.split(',');
    let guid = parts.next()?;
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let name = parts.next()?;
    let mut fields = Vec::new();
    for field in parts {
        if field.is_empty() {
            continue;
        }
        let (k, v) = field.split_once(':')?;
        if k.is_empty() || v.is_empty() {
            return None;
        }
        fields.push((k.to_owned(), v.to_owned()));
    }
    Some((guid, name, fields))
}

// SDL3 positional aliases and legacy SDL2 face names denote the same
// logical control. A manual alias must not be treated as a missing button,
// and mixed spellings must not evade duplicate-control validation.
fn canonical_face_key(key: &str) -> Option<&'static str> {
    for (legacy, positional) in [("a", "south"), ("b", "east"), ("x", "west"), ("y", "north")] {
        if key.eq_ignore_ascii_case(legacy) || key.eq_ignore_ascii_case(positional) {
            return Some(legacy);
        }
    }
    None
}

fn same_logical_field(field: &str, key: &str) -> bool {
    field.eq_ignore_ascii_case(key) || canonical_face_key(field)
        .is_some_and(|face| canonical_face_key(key) == Some(face))
}

fn find_field<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields.iter().find(|(k, _)| same_logical_field(k, key)).map(|(_, v)| v.as_str())
}

fn has_non_linux_platform(fields: &[(String, String)]) -> bool {
    fields
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("platform") && !v.eq_ignore_ascii_case("Linux"))
}

fn has_valid_hat_dpad(fields: &[(String, String)], layout: &EvdevGamepadLayout) -> bool {
    let mut seen = BTreeSet::new();
    for key in ["dpup", "dpdown", "dpleft", "dpright"] {
        let Some(val) = find_field(fields, key) else {
            return false;
        };
        let Some((h, mask)) = parse_hat(val) else {
            return false;
        };
        if !layout.supports_hat(h, mask) || !seen.insert((h, mask)) {
            return false;
        }
    }
    true
}

fn has_valid_button_dpad(
    fields: &[(String, String)],
    nbuttons: u16,
    forbidden: &[Option<u16>],
) -> bool {
    let mut seen = BTreeSet::new();
    for key in ["dpup", "dpdown", "dpleft", "dpright"] {
        let Some(val) = find_field(fields, key) else {
            return false;
        };
        let Some(btn) = parse_btn(val) else {
            return false;
        };
        if btn >= nbuttons
            || forbidden.iter().any(|&f| f == Some(btn))
            || !seen.insert(btn)
        {
            return false;
        }
    }
    true
}

fn axis_output_half(field: &str, key: &str) -> Option<AxisHalf> {
    let (half, name) = if let Some(name) = field.strip_prefix('+') {
        (AxisHalf::Positive, name)
    } else if let Some(name) = field.strip_prefix('-') {
        (AxisHalf::Negative, name)
    } else {
        (AxisHalf::Full, field)
    };
    name.eq_ignore_ascii_case(key).then_some(half)
}

fn physical_inputs_overlap(a: PhysicalToken, b: PhysicalToken) -> bool {
    match (a, b) {
        (PhysicalToken::Axis(a, a_half), PhysicalToken::Axis(b, b_half)) => {
            a == b && (a_half == b_half || a_half == AxisHalf::Full || b_half == AxisHalf::Full)
        }
        _ => a == b,
    }
}

fn input_used_by_another_output(
    fields: &[(String, String)],
    key: &str,
    input: PhysicalToken,
) -> bool {
    fields.iter().any(|(field, value)| {
        !is_metadata_field(field)
            && axis_output_half(field, key).is_none()
            && parse_physical_token(value).is_some_and(|other| physical_inputs_overlap(other, input))
    })
}

fn repair_analog_output(
    fields: &mut Vec<(String, String)>,
    key: &str,
    axis: u16,
    layout: &EvdevGamepadLayout,
) -> bool {
    let mut candidates: BTreeMap<AxisHalf, usize> = BTreeMap::new();
    let mut count = 0;
    for (index, (field, value)) in fields.iter().enumerate() {
        let Some(output) = axis_output_half(field, key) else {
            continue;
        };
        count += 1;
        let Some(input) = parse_physical_token(value) else {
            continue;
        };
        let valid = match input {
            PhysicalToken::Axis(index, _) => index < layout.naxes,
            _ => {
                binding_valid_for_layout(value, layout)
                    && (output != AxisHalf::Full
                        || (key.ends_with("trigger")
                            && !input_used_by_another_output(fields, key, input)))
            }
        };
        if !valid {
            continue;
        }
        if let Some(&previous) = candidates.get(&output) {
            if fields[previous].1.as_str() != value.as_str() {
                // Two plausible definitions. Do not guess which one was intended;
                // keep the existing launch validator's duplicate rejection.
                return false;
            }
        } else {
            candidates.insert(output, index);
        }
    }

    if candidates.contains_key(&AxisHalf::Full) && candidates.len() > 1 {
        // Do not choose between a whole-axis mapping and explicit halves.
        return false;
    }

    if !candidates.is_empty() {
        if count == candidates.len() {
            return false;
        }
        // Keep the exact spelling, half, inversion and ordering of each viable
        // binding. A valid single half does not authorize an extra full axis.
        let mut index = 0;
        fields.retain(|(field, _)| {
            let keep = axis_output_half(field, key)
                .is_none_or(|half| candidates.get(&half) == Some(&index));
            index += 1;
            keep
        });
        return true;
    }

    // A canonical default is valid only if no other control owns either half.
    if input_used_by_another_output(fields, key, PhysicalToken::Axis(axis, AxisHalf::Full)) {
        return false;
    }
    fields.retain(|(field, _)| axis_output_half(field, key).is_none());
    insert_before_platform(fields, key, format!("a{axis}"));
    true
}

// No canonical source is known for this output. Drop only a well-formed
// physical reference proven absent by this device's capability layout. Keep
// genuine manual buttons/half axes/hats and any ambiguous syntax for the
// existing fail-closed validator; never invent a replacement capability.
fn prune_absent_source(
    fields: &mut Vec<(String, String)>, layout: &EvdevGamepadLayout,
    applies: impl Fn(&str) -> bool,
) -> bool {
    let before = fields.len();
    fields.retain(|(key, value)| {
        !applies(key) || parse_physical_token(value).is_none()
            || binding_valid_for_layout(value, layout)
    });
    fields.len() != before
}

fn insert_before_platform(fields: &mut Vec<(String, String)>, key: &str, val: String) {
    if let Some(pos) = fields.iter().position(|(k, _)| k.eq_ignore_ascii_case("platform")) {
        fields.insert(pos, (key.to_owned(), val));
    } else {
        fields.push((key.to_owned(), val));
    }
}

/// Validate and repair an SDL mapping string against real Linux `evdev`
/// capabilities (`layout`). Returns `Some(repaired)` if any missing/broken
/// axes, D-pad bindings, or standard buttons were repaired, or `None` when
/// `raw` is already consistent with `layout` (or targets another OS).
pub(crate) fn repair_linux_evdev_sdl_mapping(
    raw: &str,
    layout: &EvdevGamepadLayout,
) -> Option<String> {
    let (guid, name, mut fields) = parse_mapping_line(raw)?;
    if has_non_linux_platform(&fields) {
        return None;
    }

    let mut changed = false;

    // 1. Repair D-pad first so any erroneously claimed buttons (such as
    //    `dpup:b9,dpdown:b10,dpleft:b11,dpright:b12` colliding with
    //    `leftstick:b9,rightstick:b10`) are released before button repair.
    let stick_clicks = [layout.leftstick, layout.rightstick];
    match (layout.hat0, layout.dpad_buttons) {
        (Some(hat), None) => {
            if !has_valid_hat_dpad(&fields, layout) {
                fields.retain(|(k, _)| {
                    !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "dpup" | "dpdown" | "dpleft" | "dpright"
                    )
                });
                for (key, mask) in [("dpup", 1u8), ("dpdown", 4), ("dpleft", 8), ("dpright", 2)] {
                    insert_before_platform(&mut fields, key, format!("h{hat}.{mask}"));
                }
                changed = true;
            }
        }
        (None, Some([up, down, left, right])) => {
            if !has_valid_button_dpad(&fields, layout.nbuttons, &stick_clicks) {
                fields.retain(|(k, _)| {
                    !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "dpup" | "dpdown" | "dpleft" | "dpright"
                    )
                });
                for (key, btn) in [("dpup", up), ("dpdown", down), ("dpleft", left), ("dpright", right)] {
                    insert_before_platform(&mut fields, key, format!("b{btn}"));
                }
                changed = true;
            }
        }
        (Some(hat), Some(_)) => {
            if !has_valid_hat_dpad(&fields, layout)
                && !has_valid_button_dpad(&fields, layout.nbuttons, &stick_clicks)
            {
                fields.retain(|(k, _)| {
                    !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "dpup" | "dpdown" | "dpleft" | "dpright"
                    )
                });
                for (key, mask) in [("dpup", 1u8), ("dpdown", 4), ("dpleft", 8), ("dpright", 2)] {
                    insert_before_platform(&mut fields, key, format!("h{hat}.{mask}"));
                }
                changed = true;
            }
        }
        (None, None) => {
            changed |= prune_absent_source(&mut fields, layout, |key| {
                ["dpup", "dpdown", "dpleft", "dpright"].iter().any(|k| key.eq_ignore_ascii_case(k))
            });
        }
    }

    // 2. Repair missing or out-of-range standard buttons while preserving
    //    existing valid bindings (e.g. DualSense `x:b3,y:b2` or user swaps).
    let mut used_buttons: BTreeSet<u16> = fields
        .iter()
        .filter_map(|(_, v)| parse_btn(v))
        .filter(|&b| b < layout.nbuttons)
        .collect();

    for (key, expected) in [
        ("a", layout.a),
        ("b", layout.b),
        ("x", layout.x),
        ("y", layout.y),
        ("leftshoulder", layout.leftshoulder),
        ("rightshoulder", layout.rightshoulder),
        ("back", layout.back),
        ("start", layout.start),
        ("guide", layout.guide),
        ("leftstick", layout.leftstick),
        ("rightstick", layout.rightstick),
    ] {
        // Never choose between two definitions of an output, including one
        // legacy and one positional alias. Let the validator fail closed.
        if canonical_face_key(key).is_some()
            && fields.iter().filter(|(field, _)| same_logical_field(field, key)).count() > 1 {
            continue;
        }
        let Some(btn) = expected else {
            changed |= prune_absent_source(&mut fields, layout, |field| same_logical_field(field, key));
            continue;
        };
        let valid_existing = find_field(&fields, key)
            .is_some_and(|v| binding_valid_for_layout(v, layout));
        if valid_existing {
            continue;
        }
        let had_invalid = find_field(&fields, key).is_some();
        if had_invalid {
            fields.retain(|(k, _)| !same_logical_field(k, key));
        }
        if !used_buttons.contains(&btn) {
            insert_before_platform(&mut fields, key, format!("b{btn}"));
            used_buttons.insert(btn);
            changed = true;
        } else if had_invalid {
            changed = true;
        }
    }

    // 3. Repair missing or out-of-range analog stick & trigger axes.
    for (key, expected) in [
        ("leftx", layout.leftx),
        ("lefty", layout.lefty),
        ("rightx", layout.rightx),
        ("righty", layout.righty),
        ("lefttrigger", layout.lefttrigger),
        ("righttrigger", layout.righttrigger),
    ] {
        let Some(axis) = expected else {
            changed |= prune_absent_source(&mut fields, layout, |field| axis_output_half(field, key).is_some());
            continue;
        };
        changed |= repair_analog_output(&mut fields, key, axis, layout);
    }

    if !changed {
        return None;
    }

    let mut out = format!("{guid},{name},");
    for (k, v) in fields {
        out.push_str(&k);
        out.push(':');
        out.push_str(&v);
        out.push(',');
    }
    Some(out)
}

/// Pure launch-time safety net: if `raw` is a Linux USB `xpad` (`045e:028e`)
/// mapping that is missing standard analog axes (`leftx/lefty/rightx/righty/
/// lefttrigger/righttrigger`), missing `leftstick`/`rightstick`, or maps the
/// D-pad to erroneous buttons (`dpup:b9..b12`), repair it to the canonical
/// Linux `xpad` layout while preserving GUID, name, CRC, platform, and valid
/// user button bindings.
///
/// Leaves all healthy mappings and all non-`045e:028e` mappings untouched.
pub(crate) fn repair_sdl_mapping_line(raw: &str) -> Cow<'_, str> {
    let Some((guid, _, fields)) = parse_mapping_line(raw) else {
        return Cow::Borrowed(raw);
    };
    if !is_linux_usb_xbox360_guid(guid) || has_non_linux_platform(&fields) {
        return Cow::Borrowed(raw);
    }

    let has_stick_clicks = find_field(&fields, "leftstick").and_then(parse_btn) == Some(9)
        && find_field(&fields, "rightstick").and_then(parse_btn) == Some(10);
    let dpad_b11_14 = {
        let mut seen = BTreeSet::new();
        ["dpup", "dpdown", "dpleft", "dpright"].into_iter().all(|k| {
            find_field(&fields, k)
                .and_then(parse_btn)
                .is_some_and(|b| (11..=14).contains(&b) && seen.insert(b))
        })
    };
    let mut layout = EvdevGamepadLayout::linux_xpad_360();
    // A trusted xpad dpad_to_buttons=1 shape still owns b11..b14 even
    // if other fields require repair or use valid non-axis triggers.
    if has_stick_clicks && dpad_b11_14 {
        layout.nbuttons = 15;
        layout.dpad_buttons = Some([11, 12, 13, 14]);
    }

    match repair_linux_evdev_sdl_mapping(raw, &layout) {
        Some(repaired) => Cow::Owned(repaired),
        None => Cow::Borrowed(raw),
    }
}

/// Launch-local provenance of a mapping already sanitized against one opened
/// controller's capabilities. This is data from inventory, NOT a route or a
/// claim that another controller with the same GUID has the same capabilities.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SdlMappingEvidence {
    layout: Option<EvdevGamepadLayout>,
    conflict: bool,
}

// The launch adapter's logical permutation accepts SDL2 face names. Only
// canonicalize the four aliases on this private copy, retaining every physical
// token, GUID/name, field order and metadata. Inventory readback is untouched.
fn launch_face_keys(line: &str) -> Option<String> {
    let (guid, name, fields) = parse_mapping_line(line)?;
    if !fields.iter().any(|(key, _)| canonical_face_key(key)
        .is_some_and(|face| !key.eq_ignore_ascii_case(face))) {
        return None;
    }
    let mut out = format!("{guid},{name},");
    for (key, value) in fields {
        out.push_str(canonical_face_key(&key).unwrap_or(&key));
        out.push(':'); out.push_str(&value); out.push(',');
    }
    Some(out)
}

impl SdlMappingEvidence {
    pub(crate) fn combine(&mut self, other: &Self) {
        if self != other {
            // One line can describe multiple live objects. Disagreeing
            // capabilities, including known vs unknown, cannot be merged.
            self.layout = None;
            self.conflict = true;
        }
    }

    pub(crate) fn launch_line<'a>(&self, raw: &'a str) -> Option<Cow<'a, str>> {
        if self.conflict {
            return None;
        }
        if self.layout.is_some() {
            // Inventory already repaired using the actual layout. In
            // particular, do NOT fill intentional missing sources again
            // before or after a manual logical permutation.
            Some(launch_face_keys(raw).map_or(Cow::Borrowed(raw), Cow::Owned))
        } else {
            let line = repair_sdl_mapping_line(raw);
            Some(launch_face_keys(&line).map_or(line, Cow::Owned))
        }
    }

    pub(crate) fn validate_launch_line(&self, raw: &str) -> Result<(), &'static str> {
        if self.conflict {
            return Err("conflicting live SDL capability evidence");
        }
        if let Some(layout) = &self.layout {
            validate_sdl_mapping_for_layout(raw, layout)?;
        }
        Ok(())
    }
}

/// Pure half of the opened-controller sanitizer. Return the exact layout
/// along with the resulting line, including when the line needed no repairs.
pub(crate) fn sanitize_observed_sdl_mapping(
    raw: Option<String>, layout: Option<EvdevGamepadLayout>,
) -> (Option<String>, bool, SdlMappingEvidence) {
    let Some(raw) = raw else { return (None, false, SdlMappingEvidence::default()); };
    if let Some(layout) = layout {
        let fixed = repair_linux_evdev_sdl_mapping(&raw, &layout);
        let changed = fixed.is_some();
        return (Some(fixed.unwrap_or(raw)), changed, SdlMappingEvidence { layout: Some(layout), conflict: false });
    }
    let evidence = SdlMappingEvidence::default();
    match repair_sdl_mapping_line(&raw) {
        Cow::Owned(fixed) => (Some(fixed), true, evidence),
        Cow::Borrowed(_) => (Some(raw), false, evidence),
    }
}


// Exact, bounded display readback from an OPEN SDL_Gamepad, never the exported,
// repaired or per-ID fallback mapping. Only normalized joystick tokens survive;
// GUID, name, platform, hints and arbitrary text are not UI data.
type LocalRows = Vec<(&'static str, String)>;
const LOGICAL_BUTTONS: [&str; 15] = [
    "a", "b", "x", "y", "back", "guide", "start", "leftstick", "rightstick",
    "leftshoulder", "rightshoulder", "dpup", "dpdown", "dpleft", "dpright",
];
const LOCAL_RECHECK: std::time::Duration = std::time::Duration::from_millis(500);
const LOCAL_TTL: std::time::Duration = std::time::Duration::from_millis(1000);

pub(crate) fn opened_button_rows(line: &str, has_button: impl Fn(i32) -> bool) -> LocalRows {
    if line.len() > 8192 || line.contains(['\0', '\r', '\n']) { return vec![]; }
    let mut fields = line.split(',');
    let Some(guid) = fields.next() else { return vec![]; };
    if guid.len() != 32 || !guid.bytes().all(|b| b.is_ascii_hexdigit()) || fields.next().is_none() {
        return vec![];
    }
    let mut tokens: [Option<&str>; 15] = [None; 15];
    let mut seen = [false; 15];
    for field in fields {
        let (key, value) = field.split_once(':').unwrap_or((field, ""));
        let key = canonical_face_key(key).unwrap_or(key);
        let Some(i) = LOGICAL_BUTTONS.iter().position(|&k| k == key) else { continue; };
        // Conflicting or duplicate fields are ambiguous even if the last value is valid.
        if seen[i] { tokens[i] = None; continue; }
        seen[i] = true;
        if value.len() <= 10 && parse_physical_token(value).is_some() {
            tokens[i] = Some(value);
        }
    }
    tokens.into_iter().enumerate().filter_map(|(i,t)| {
        let token = t?;
        has_button(i as i32).then(|| (LOGICAL_BUTTONS[i], token.to_owned()))
    }).collect()
}

pub(crate) fn fenced_button_read(expected: u32, mut live_id: impl FnMut() -> Option<u32>,
    read: impl FnOnce() -> Option<LocalRows>) -> Option<LocalRows> {
    if expected == 0 || live_id() != Some(expected) { return None; }
    let rows = read()?;
    (live_id() == Some(expected)).then_some(rows)
}

/// Read-only SDL logical-button → joystick binding. A retained UI snapshot
/// cannot extend the open handle, grant gameplay input, or hold a stale mapping live.
#[derive(Clone)]
pub struct LocalButtonObservation {
    device: std::sync::Arc<str>,
    generation: u32,
    sampled: std::time::Instant,
    rows: std::sync::Arc<[(&'static str, String)]>,
    owner: std::sync::Weak<()>,
}

impl std::fmt::Debug for LocalButtonObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The internal connection scope can carry a hardware token. Never log it.
        f.debug_struct("LocalButtonObservation").field("buttons", &self.rows.len()).finish_non_exhaustive()
    }
}
impl PartialEq for LocalButtonObservation {
    fn eq(&self, rhs: &Self) -> bool {
        self.sampled == rhs.sampled && self.owner.ptr_eq(&rhs.owner)
    }
}
impl Eq for LocalButtonObservation {}

impl LocalButtonObservation {
    pub fn belongs_to(&self, device: &str) -> bool {
        !device.is_empty() && self.device.as_ref() == device && self.generation != 0 && self.buttons().is_some()
    }

    pub fn matches(&self, device: &str, generation: u32) -> bool {
        !device.is_empty() && generation != 0 && self.device.as_ref() == device
            && self.generation == generation && self.buttons().is_some()
    }

    pub fn buttons(&self) -> Option<&[(&'static str, String)]> {
        self.at(std::time::Instant::now())
    }

    fn at(&self, now: std::time::Instant) -> Option<&[(&'static str, String)]> {
        (self.owner.strong_count() > 0 && now.checked_duration_since(self.sampled)? < LOCAL_TTL)
            .then_some(self.rows.as_ref())
    }
}

#[derive(Default)]
pub(crate) struct LocalButtonReader {
    scope: Option<(std::sync::Arc<str>, u32)>,
    last: Option<std::time::Instant>,
    current: Option<(std::sync::Arc<()>, LocalButtonObservation)>,
    // If Aurora installed a repair, only fields ALSO read from the opened handle
    // before the repair can be displayed. Never promote newly inferred fields.
    original: Option<LocalRows>,
}

impl LocalButtonReader {
    pub(crate) fn new(original: Option<LocalRows>) -> Self {
        Self { original, ..Self::default() }
    }
    pub(crate) fn retire(&mut self) {
        self.current = None; self.scope = None; self.last = None;
    }
    pub(crate) fn sample(&mut self, device: &str, generation: u32, now: std::time::Instant,
        read: impl FnOnce() -> Option<LocalRows>) -> Option<LocalButtonObservation> {
        if device.is_empty() || generation == 0 { self.retire(); return None; }
        if self.scope.as_ref().is_none_or(|(id, g)| id.as_ref() != device || *g != generation) {
            self.retire();
            self.scope = Some((std::sync::Arc::from(device), generation));
        }
        if !self.last.is_some_and(|t| now.checked_duration_since(t).is_some_and(|d| d < LOCAL_RECHECK)) {
            self.last = Some(now);
            let mut rows = read().unwrap_or_default();
            if let Some(original) = &self.original { rows.retain(|r| original.contains(r)); }
            if rows.is_empty() { self.current = None; }
            else if let Some((_, old)) = &mut self.current
                && old.rows.as_ref() == rows.as_slice() && old.at(now).is_some() {
                old.sampled = now;
            } else {
                let token = std::sync::Arc::new(());
                let receipt = LocalButtonObservation {device: self.scope.as_ref()?.0.clone(),
                    generation, sampled: now, rows: rows.into(), owner: std::sync::Arc::downgrade(&token)};
                self.current = Some((token, receipt));
            }
        }
        self.current.as_ref().map(|(_, observation)| observation.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn local_layout_readback_preserves_real_positions_and_filters_unsupported_or_ambiguous() {
        let guid = "0123456789abcdef0123456789abcdef";
        let line = format!("{guid},fixture,a:b8,b:b0,x:b2,west:b5,dpup:h0.1,dpleft:h0.8,rightshoulder:+a2~,leftstick:q9,back:b65536,guide:b6,type:private,platform:Linux,");
        let rows = opened_button_rows(&line, |i| i != 5);
        assert_eq!(rows, vec![("a","b8".into()),("b","b0".into()),("rightshoulder","+a2~".into()),
            ("dpup","h0.1".into()),("dpleft","h0.8".into())]);
        for bad in ["placeholder,fixture,a:b1", "x,fixture,a:b0", "line\nbreak"] {
            assert!(opened_button_rows(bad, |_| true).is_empty());
        }
        assert!(opened_button_rows(&format!("{guid},fixture,a:b0,{:8200}", "x"), |_|true).is_empty());
        assert!(opened_button_rows(&format!("{guid},fixture,x:b1,x,x:b2,dpleft:h0.3"), |_|true).is_empty());
    }

    #[test]
    fn local_layout_opened_id_is_fenced_on_both_sides_of_the_read() {
        let read = || Some(vec![("a", "b3".into())]);
        let mut exact=[Some(7),Some(7)].into_iter();
        assert_eq!(fenced_button_read(7, || exact.next().flatten(), read),read());
        for tail in [None,Some(8),Some(0)] {
            let mut sides=[Some(7),tail].into_iter();
            assert!(fenced_button_read(7,|| sides.next().flatten(),read).is_none());
        }
        for head in [None,Some(0),Some(8)] {
            assert!(fenced_button_read(7,||head,||panic!("wrong handle read")).is_none());
        }
        assert!(fenced_button_read(0,||Some(0),||panic!("invalid zero instance")).is_none());
    }

    #[test]
    fn local_layout_scope_changes_revoke_even_the_same_instance_and_same_numeric_binding() {
        use std::time::Instant;
        let t=Instant::now(); let rows=||Some(vec![("a","b0".into())]);
        let mut r=LocalButtonReader::default();
        let a=r.sample("first",1,t,rows).unwrap();
        assert!(a.belongs_to("first") && a.matches("first",1) && !a.matches("first",2));
        assert!(r.sample("first",1,t,||panic!("duplicate read")).is_some());
        let b=r.sample("first",2,t,rows).unwrap();
        assert!(a.at(t).is_none());
        let c=r.sample("other",2,t,rows).unwrap();
        assert!(b.at(t).is_none()); assert!(c.at(t).is_some());
        assert!(r.sample("",2,t,rows).is_none()); assert!(c.at(t).is_none());
        assert!(r.sample("first",0,t,rows).is_none());
        let d=r.sample("first",3,t,rows).unwrap(); drop(r); assert!(d.at(t).is_none());
    }

    #[test]
    fn local_layout_readback_failure_change_expiry_and_repair_never_revive_old_receipts() {
        use std::time::{Instant,Duration};
        let t=Instant::now();
        let mut r=LocalButtonReader::new(Some(vec![("a","b2".into()),("b","b3".into())]));
        let get=||Some(vec![("a","b2".into()),("b","b99".into()),("guide","b0".into())]);
        let a=r.sample("same",1,t,get).unwrap();
        assert_eq!(a.at(t).unwrap(), &[("a","b2".to_owned())]);
        assert!(a.at(t- Duration::from_millis(1)).is_none());
        assert!(a.at(t+LOCAL_TTL).is_none());
        let b=r.sample("same",1,t+LOCAL_TTL,get).unwrap(); assert!(a.at(t).is_none());
        let c=r.sample("same",1,t+LOCAL_TTL+LOCAL_RECHECK,||Some(vec![("b","b3".into())])).unwrap();
        assert!(b.at(t+LOCAL_TTL).is_none()); assert_eq!(c.rows.as_ref(), &[("b","b3".to_owned())]);
        assert!(r.sample("same",1,t+LOCAL_TTL+2*LOCAL_RECHECK,||None).is_none());
        assert!(c.at(t+LOCAL_TTL+LOCAL_RECHECK).is_none());
        assert!(LocalButtonReader::new(Some(vec![])).sample("x",9,t,get).is_none());
    }

    fn token_map(line: &str) -> BTreeMap<String, String> {
        let (_, _, fields) = parse_mapping_line(line).expect("valid SDL mapping");
        fields.into_iter().collect()
    }

    #[test]
    fn xpad_360_evdev_capabilities_match_linux_kernel_contract() {
        let layout = EvdevGamepadLayout::linux_xpad_360();
        assert_eq!((layout.nbuttons, layout.naxes, layout.nhats), (11, 6, 1));
        assert_eq!(layout.a, Some(0));
        assert_eq!(layout.b, Some(1));
        assert_eq!(layout.x, Some(2));
        assert_eq!(layout.y, Some(3));
        assert_eq!(layout.leftshoulder, Some(4));
        assert_eq!(layout.rightshoulder, Some(5));
        assert_eq!(layout.back, Some(6));
        assert_eq!(layout.start, Some(7));
        assert_eq!(layout.guide, Some(8));
        assert_eq!(layout.leftstick, Some(9));
        assert_eq!(layout.rightstick, Some(10));
        assert_eq!(layout.dpad_buttons, None);
        assert_eq!(layout.hat0, Some(0));
        assert_eq!(layout.leftx, Some(0));
        assert_eq!(layout.lefty, Some(1));
        assert_eq!(layout.lefttrigger, Some(2));
        assert_eq!(layout.rightx, Some(3));
        assert_eq!(layout.righty, Some(4));
        assert_eq!(layout.righttrigger, Some(5));
    }

    #[test]
    fn repairs_broken_xb360_mapping_missing_all_axes_and_having_b9_b12_dpad() {
        let broken = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,x:b2,y:b3,platform:Linux,";
        let repaired = repair_sdl_mapping_line(broken);
        assert!(matches!(repaired, Cow::Owned(_)));
        let s = repaired.as_ref();
        assert!(s.starts_with("030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,"));
        assert!(!s.contains("dpup:b9"));
        assert!(!s.contains("dpdown:b10"));
        assert!(!s.contains("dpleft:b11"));
        assert!(!s.contains("dpright:b12"));

        let map = token_map(s);
        // Full 6 analog axes
        assert_eq!(map.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(map.get("lefty").map(String::as_str), Some("a1"));
        assert_eq!(map.get("lefttrigger").map(String::as_str), Some("a2"));
        assert_eq!(map.get("rightx").map(String::as_str), Some("a3"));
        assert_eq!(map.get("righty").map(String::as_str), Some("a4"));
        assert_eq!(map.get("righttrigger").map(String::as_str), Some("a5"));
        // Standard Linux xpad hat D-pad
        assert_eq!(map.get("dpup").map(String::as_str), Some("h0.1"));
        assert_eq!(map.get("dpdown").map(String::as_str), Some("h0.4"));
        assert_eq!(map.get("dpleft").map(String::as_str), Some("h0.8"));
        assert_eq!(map.get("dpright").map(String::as_str), Some("h0.2"));
        // Full 11 buttons (face, shoulders, menu, stick clicks)
        assert_eq!(map.get("a").map(String::as_str), Some("b0"));
        assert_eq!(map.get("b").map(String::as_str), Some("b1"));
        assert_eq!(map.get("x").map(String::as_str), Some("b2"));
        assert_eq!(map.get("y").map(String::as_str), Some("b3"));
        assert_eq!(map.get("leftshoulder").map(String::as_str), Some("b4"));
        assert_eq!(map.get("rightshoulder").map(String::as_str), Some("b5"));
        assert_eq!(map.get("back").map(String::as_str), Some("b6"));
        assert_eq!(map.get("start").map(String::as_str), Some("b7"));
        assert_eq!(map.get("guide").map(String::as_str), Some("b8"));
        assert_eq!(map.get("leftstick").map(String::as_str), Some("b9"));
        assert_eq!(map.get("rightstick").map(String::as_str), Some("b10"));
        assert_eq!(map.get("platform").map(String::as_str), Some("Linux"));

        // Idempotent on second pass.
        assert!(matches!(repair_sdl_mapping_line(s), Cow::Borrowed(_)));
    }

    #[test]
    fn healthy_xb360_mapping_and_user_button_swaps_stay_untouched() {
        let healthy = "030000005e0400008e02000014010000,Xbox 360 Controller,a:b1,b:b0,x:b2,y:b3,back:b6,guide:b8,start:b7,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:h0.4,dpdown:h0.1,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        assert!(matches!(repair_sdl_mapping_line(healthy), Cow::Borrowed(s) if s == healthy));

        // Windows platform entry is never altered.
        let win = "030000005e0400008e02000000000000,Xbox 360 Controller,a:b0,b:b1,dpup:b9,platform:Windows,";
        assert!(matches!(repair_sdl_mapping_line(win), Cow::Borrowed(s) if s == win));

        // Complete xpad dpad_to_buttons=1 entry is preserved.
        let dpad_btns = "030000005e0400008e02000014010000,Xbox 360 Controller,a:b0,b:b1,x:b2,y:b3,back:b6,guide:b8,start:b7,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:b11,dpdown:b12,dpleft:b13,dpright:b14,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        assert!(matches!(repair_sdl_mapping_line(dpad_btns), Cow::Borrowed(s) if s == dpad_btns));
    }

    #[test]
    fn generic_evdev_repair_fixes_other_controllers_too() {
        // 1. Xbox Series BLE (`045e:0b13`) with ABS_GAS (9) and ABS_BRAKE (10)
        //    instead of ABS_Z/ABS_RZ: abs bitmap = 0x3061b (0,1,3,4,9,10,16,17).
        let ble_layout = EvdevGamepadLayout::from_sysfs_caps(
            XPAD_360_KEY_CAPS,
            "3061b",
            0x045e,
            0x0b13,
            "Xbox Wireless Controller",
        )
        .unwrap();
        let broken_ble = "050000005e040000130b000009050000,Xbox Wireless Controller,a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,dpup:b9,dpdown:b10,dpleft:b11,dpright:b12,platform:Linux,";
        let fixed_ble = repair_linux_evdev_sdl_mapping(broken_ble, &ble_layout).unwrap();
        let m = token_map(&fixed_ble);
        assert_eq!(m.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(m.get("lefty").map(String::as_str), Some("a1"));
        assert_eq!(m.get("rightx").map(String::as_str), Some("a2"));
        assert_eq!(m.get("righty").map(String::as_str), Some("a3"));
        assert_eq!(m.get("righttrigger").map(String::as_str), Some("a4"));
        assert_eq!(m.get("lefttrigger").map(String::as_str), Some("a5"));
        assert_eq!(m.get("dpup").map(String::as_str), Some("h0.1"));
        assert_eq!(m.get("leftstick").map(String::as_str), Some("b9"));
        assert_eq!(m.get("rightstick").map(String::as_str), Some("b10"));

        // 2. DualSense (`054c:0ce6`) over evdev preserves `x:b3,y:b2` while
        //    restoring missing axes, hat D-pad, and `leftstick:b11,rightstick:b12`.
        //    Buttons: 0x130,131,133,134,136,137,138,139,13a,13b,13c,13d,13e -> 0x7fdb000000000000
        let ds5_layout = EvdevGamepadLayout::from_sysfs_caps(
            "7fdb000000000000 0 0 0 0",
            "3003f",
            0x054c,
            0x0ce6,
            "Sony Interactive Entertainment DualSense Wireless Controller",
        )
        .unwrap();
        let broken_ds5 = "030000004c050000e60c000011810000,DualSense,a:b0,b:b1,x:b3,y:b2,leftshoulder:b4,rightshoulder:b5,back:b8,start:b9,guide:b10,platform:Linux,";
        let fixed_ds5 = repair_linux_evdev_sdl_mapping(broken_ds5, &ds5_layout).unwrap();
        let dm = token_map(&fixed_ds5);
        assert_eq!(dm.get("x").map(String::as_str), Some("b3"));
        assert_eq!(dm.get("y").map(String::as_str), Some("b2"));
        assert_eq!(dm.get("leftstick").map(String::as_str), Some("b11"));
        assert_eq!(dm.get("rightstick").map(String::as_str), Some("b12"));
        assert_eq!(dm.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(dm.get("lefttrigger").map(String::as_str), Some("a2"));
        assert_eq!(dm.get("rightx").map(String::as_str), Some("a3"));
        assert_eq!(dm.get("righttrigger").map(String::as_str), Some("a5"));
        assert_eq!(dm.get("dpup").map(String::as_str), Some("h0.1"));

        // 3. Button-only D-pad evdev device (`BTN_DPAD_UP..RIGHT`, no ABS_HAT0X/Y)
        //    maps D-pad to its real button indices `b11..b14`, NOT hats.
        let btn_dpad_layout = EvdevGamepadLayout::from_sysfs_caps(
            "f00000000 0 0 0 7cdb000000000000 0 0 0 0",
            "3f",
            0x045e,
            0x02a1,
            "Xbox 360 Wireless Receiver",
        )
        .unwrap();
        let broken_wireless = "030000005e040000a102000000010000,Xbox 360 Wireless,a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,dpup:h0.1,platform:Linux,";
        let fixed_wireless = repair_linux_evdev_sdl_mapping(broken_wireless, &btn_dpad_layout).unwrap();
        let wm = token_map(&fixed_wireless);
        assert_eq!(wm.get("dpup").map(String::as_str), Some("b11"));
        assert_eq!(wm.get("dpdown").map(String::as_str), Some("b12"));
        assert_eq!(wm.get("dpleft").map(String::as_str), Some("b13"));
        assert_eq!(wm.get("dpright").map(String::as_str), Some("b14"));
        assert_eq!(wm.get("leftstick").map(String::as_str), Some("b9"));
        assert_eq!(wm.get("rightstick").map(String::as_str), Some("b10"));
        assert_eq!(wm.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(wm.get("righttrigger").map(String::as_str), Some("a5"));

        // 4. Steam Deck evdev is skipped so hid-steam trackpad/trigger hats aren't misread.
        assert!(EvdevGamepadLayout::from_sysfs_caps(
            XPAD_360_KEY_CAPS,
            "3f003f",
            0x28de,
            0x1205,
            "Steam Deck"
        )
        .is_none());
    }

    #[test]
    fn rejects_control_characters_and_preserves_crc_metadata() {
        let with_ctrl = "030000005e0400008e02000001000000,Pad,a:b0\n,";
        assert!(matches!(repair_sdl_mapping_line(with_ctrl), Cow::Borrowed(s) if s == with_ctrl));

        let with_crc = "030000005e0400008e02000001000000,Microsoft X-Box 360 pad,crc:93c4,a:b0,b:b1,dpup:b9,dpdown:b10,dpleft:b11,dpright:b12,platform:Linux,";
        let repaired = repair_sdl_mapping_line(with_crc);
        assert!(repaired.contains("crc:93c4,"));
        assert!(repaired.contains("dpup:h0.1,"));
        assert!(repaired.contains("leftx:a0,"));
        assert!(repaired.contains("righttrigger:a5,"));
    }

    #[test]
    fn repairs_partial_xb360_variants_and_preserves_xbox_series_share_and_legacy_4axis_pads() {
        // 1. Axes present, only D-pad broken (b9..b12) + out-of-range stick clicks (b13/b14)
        //    and digital triggers colliding with back/start (b6/b7).
        let broken_dpad_and_trig = "030000005e0400008e02000010010000,Microsoft X-Box 360 pad,a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,dpup:b9,dpdown:b10,dpleft:b11,dpright:b12,leftstick:b13,rightstick:b14,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:b6,righttrigger:b7,";
        let fixed = repair_sdl_mapping_line(broken_dpad_and_trig);
        let m = token_map(&fixed);
        assert_eq!(m.get("dpup").map(String::as_str), Some("h0.1"));
        assert_eq!(m.get("dpdown").map(String::as_str), Some("h0.4"));
        assert_eq!(m.get("dpleft").map(String::as_str), Some("h0.8"));
        assert_eq!(m.get("dpright").map(String::as_str), Some("h0.2"));
        assert_eq!(m.get("leftstick").map(String::as_str), Some("b9"));
        assert_eq!(m.get("rightstick").map(String::as_str), Some("b10"));
        assert_eq!(m.get("lefttrigger").map(String::as_str), Some("a2"));
        assert_eq!(m.get("righttrigger").map(String::as_str), Some("a5"));

        // 2. Xbox Series (`045e:0b12`) with KEY_RECORD (0xa7 = bit 167 -> word 2 bit 39 = 0x8000000000)
        //    assigns Share to b11 AFTER BTN_JOYSTICK..KEY_MAX (`b0..b10`), never shifting a..rightstick.
        let series_layout = EvdevGamepadLayout::from_sysfs_caps(
            "7cdb000000000000 0 8000000000 0 0",
            "3003f",
            0x045e,
            0x0b12,
            "Microsoft Xbox Series S|X Controller",
        )
        .unwrap();
        assert_eq!(series_layout.nbuttons, 12);
        assert_eq!(series_layout.a, Some(0));
        assert_eq!(series_layout.leftstick, Some(9));
        assert_eq!(series_layout.rightstick, Some(10));
        let broken_series = "030000005e040000120b000001000000,Microsoft Xbox Series S|X Controller,a:b0,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,misc1:b11,dpup:b9,dpdown:b10,dpleft:b11,dpright:b12,platform:Linux,";
        let fixed_series = repair_linux_evdev_sdl_mapping(broken_series, &series_layout).unwrap();
        let sm = token_map(&fixed_series);
        assert_eq!(sm.get("misc1").map(String::as_str), Some("b11"));
        assert_eq!(sm.get("dpup").map(String::as_str), Some("h0.1"));
        assert_eq!(sm.get("leftstick").map(String::as_str), Some("b9"));
        assert_eq!(sm.get("rightstick").map(String::as_str), Some("b10"));
        assert_eq!(sm.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(sm.get("righttrigger").map(String::as_str), Some("a5"));

        // 3. Legacy 4-axis HID pad (`ABS_X, ABS_Y, ABS_Z, ABS_RZ`, NO `ABS_RX/ABS_RY`):
        //    must NOT misclassify ABS_Z/ABS_RZ as analog triggers.
        let legacy4 = EvdevGamepadLayout::from_sysfs_caps(
            XPAD_360_KEY_CAPS,
            "30027", // bits 0,1,2,5,16,17
            0x0079,
            0x0006,
            "Generic USB Joystick",
        )
        .unwrap();
        assert_eq!(legacy4.leftx, Some(0));
        assert_eq!(legacy4.lefty, Some(1));
        assert_eq!(legacy4.rightx, None);
        assert_eq!(legacy4.righty, None);
        assert_eq!(legacy4.lefttrigger, None);
        assert_eq!(legacy4.righttrigger, None);
    }

    #[test]
    fn standard_sdl_gamepad_guid_classifies_first_party_vs_generic() {
        // Standard first-party vendors (045e, 054c, 057e, 28de)
        assert!(is_standard_sdl_gamepad_guid("030093c45e0400008e02000001000000")); // Microsoft Xbox 360
        assert!(is_standard_sdl_gamepad_guid("050000005e040000130b000009050000")); // Microsoft Xbox Series BLE
        assert!(is_standard_sdl_gamepad_guid("030000004c050000e60c000011810000")); // Sony DualSense
        assert!(is_standard_sdl_gamepad_guid("030000007e0500000920000011810000")); // Nintendo Switch Pro
        assert!(is_standard_sdl_gamepad_guid("03000000de2800000512000011010000")); // Valve Steam Deck
        assert!(is_standard_sdl_gamepad_guid("03000000de280000f012000011010000")); // Valve Steam Virtual / Deck UHID

        // Non-standard generic gamepads
        assert!(!is_standard_sdl_gamepad_guid("03000000790000000600000010010000")); // 0079:0006 Generic USB
        assert!(!is_standard_sdl_gamepad_guid("03000000202000000130000001000000")); // 2020:3001 AYN Odin3 raw
        assert!(!is_standard_sdl_gamepad_guid("03000000000000000000000000000000")); // 0000:0000 synthetic
        assert!(!is_standard_sdl_gamepad_guid("not-a-guid"));
    }

    #[test]
    fn fail_closed_validation_rejects_missing_axes_conflicts_and_out_of_range() {
        // Missing all 4 stick axes -> rejected fail-closed.
        let no_sticks = "03000000dead0000beef000001000000,Broken Generic,a:b0,b:b1,x:b2,y:b3,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        assert!(validate_sdl_mapping_line(no_sticks).is_err());

        // Conflicting physical button index (dpup:b9 and leftstick:b9) -> rejected.
        let btn_conflict = "03000000dead0000beef000001000000,Conflicting Pad,a:b0,b:b1,leftstick:b9,dpup:b9,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        assert!(validate_sdl_mapping_line(btn_conflict).is_err());

        // Conflicting physical axis index (leftx:a0 and rightx:a0) -> rejected.
        let axis_conflict = "03000000dead0000beef000001000000,Conflicting Axis,a:b0,b:b1,leftx:a0,lefty:a1,rightx:a0,righty:a4,platform:Linux,";
        assert!(validate_sdl_mapping_line(axis_conflict).is_err());

        // Duplicate logical control key -> rejected.
        let dup_key = "03000000dead0000beef000001000000,Dup Key,a:b0,A:b1,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        assert!(validate_sdl_mapping_line(dup_key).is_err());

        // Out-of-range button/axis/hat indices -> rejected.
        let oob_axis = "03000000dead0000beef000001000000,OOB Axis,a:b0,leftx:a99,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        assert!(validate_sdl_mapping_line(oob_axis).is_err());
        let oob_xpad_btn = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,dpup:b9,dpdown:b10,dpleft:b11,dpright:b12,leftx:a0,lefty:a1,rightx:a3,righty:a4,platform:Linux,";
        assert!(validate_sdl_mapping_line(oob_xpad_btn).is_err());

        // Healthy repaired Xbox 360 mapping passes both generic and layout checks.
        let broken_xb360 = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b0,b:b1,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,x:b2,y:b3,platform:Linux,";
        let repaired = repair_sdl_mapping_line(broken_xb360);
        assert!(validate_sdl_mapping_line(&repaired).is_ok());
        assert!(validate_sdl_mapping_for_layout(&repaired, &EvdevGamepadLayout::linux_xpad_360()).is_ok());

        // Layout-grounded validation rejects missing right stick on a 6-axis device.
        let half_axes = "03000000dead0000beef000001000000,Half Pad,a:b0,b:b1,leftx:a0,lefty:a1,platform:Linux,";
        assert!(validate_sdl_mapping_line(half_axes).is_ok());
        assert!(validate_sdl_mapping_for_layout(half_axes, &EvdevGamepadLayout::linux_xpad_360()).is_err());
    }

    #[test]
    fn valid_manual_trigger_inputs_preserve_buttons_inversion_and_xpad_dpad_mode() {
        let raw = "030000005e0400008e02000014010000,Synthetic Pad,b:b1,x:b2,y:b3,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,leftstick:b9,rightstick:b10,dpup:b13,dpdown:b14,dpleft:b11,dpright:b12,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:b0,righttrigger:-a5~,platform:Linux,";
        assert!(validate_sdl_mapping_line(raw).is_ok());
        assert!(matches!(repair_sdl_mapping_line(raw), Cow::Borrowed(s) if s == raw));

        let incomplete = raw.replace("righty:a4,", "");
        let repaired = repair_sdl_mapping_line(&incomplete);
        let map = token_map(&repaired);
        assert_eq!(map.get("lefttrigger").map(String::as_str), Some("b0"));
        assert_eq!(map.get("righttrigger").map(String::as_str), Some("-a5~"));
        assert_eq!(map.get("righty").map(String::as_str), Some("a4"));
        assert_eq!(map.get("dpup").map(String::as_str), Some("b13"));
        assert_eq!(map.get("dpright").map(String::as_str), Some("b12"));
        assert!(!map.contains_key("a"), "default a must not acquire the trigger's b0");
        assert!(validate_sdl_mapping_line(&repaired).is_ok());
        assert!(matches!(repair_sdl_mapping_line(&repaired), Cow::Borrowed(_)));
    }

    #[test]
    fn repairs_only_unambiguous_axis_fields_and_keeps_a_proven_single_signed_half() {
        let raw = "030000005e0400008e02000014010000,Synthetic Pad,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,+leftx:b200,-leftx:-a99~,lefty:a1,LEFTY:a99,LEFTY:a1,+rightx:+a3~,-rightx:-a99~,righty:a4,lefttrigger:a2,righttrigger:a5,crc:93c4,platform:Linux,";
        let repaired = repair_sdl_mapping_line(raw);
        let map = token_map(&repaired);
        assert_eq!(map.get("leftx").map(String::as_str), Some("a0"));
        assert_eq!(map.get("lefty").map(String::as_str), Some("a1"));
        assert_eq!(map.get("+rightx").map(String::as_str), Some("+a3~"));
        for absent in ["+leftx", "-leftx", "LEFTY", "-rightx", "rightx"] {
            assert!(!map.contains_key(absent), "unexpected {absent}");
        }
        assert_eq!(map.get("crc").map(String::as_str), Some("93c4"));
        assert!(validate_sdl_mapping_for_layout(&repaired, &EvdevGamepadLayout::linux_xpad_360()).is_ok());
        assert!(matches!(repair_sdl_mapping_line(&repaired), Cow::Borrowed(_)));
    }

    #[test]
    fn axis_default_does_not_claim_another_controls_signed_input() {
        let raw = "030000005e0400008e02000014010000,Synthetic Pad,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,misc1:-a0~,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let repaired = repair_sdl_mapping_line(raw);
        assert!(!token_map(&repaired).contains_key("leftx"));
        assert_eq!(token_map(&repaired).get("misc1").map(String::as_str), Some("-a0~"));
        assert!(validate_sdl_mapping_line(&repaired).is_err());
    }

    #[test]
    fn distinct_valid_duplicates_remain_ambiguous_for_the_fail_closed_validator() {
        let raw = "030000005e0400008e02000014010000,Synthetic Pad,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,LEFTX:a0~,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let repaired = repair_sdl_mapping_line(raw);
        assert!(repaired.contains("leftx:a0,LEFTX:a0~,"));
        assert_eq!(validate_sdl_mapping_line(&repaired), Err("duplicate logical control key"));
    }

    #[test]
    fn w53_m29e_swapped_layout_and_same_slot_reconnect_update_physical_labels_by_identity() {
        use std::time::Instant;
        let guid_a = "030000005e0400008e02000014010000";
        let guid_b = "030000004c050000e60c000011810000";
        let xbox_line = format!("{guid_a},Synthetic A,a:b0,b:b1,x:b2,y:b3,platform:Linux,");
        let nintendo_line = format!("{guid_a},Synthetic A,south:b1,east:b0,west:b3,north:b2,platform:Linux,");
        let swapped_dev_b_line = format!("{guid_b},Synthetic B,a:b1,b:b2,x:b0,y:b3,platform:Linux,");

        let t1 = Instant::now();
        let t0 = t1 - LOCAL_RECHECK;
        let mut reader = LocalButtonReader::default();

        // Initial Xbox physical labels on slot-0 device A (generation 1).
        let obs_a1 = reader
            .sample("slot-0-dev-a", 1, t0, || Some(opened_button_rows(&xbox_line, |_| true)))
            .unwrap();
        assert!(obs_a1.matches("slot-0-dev-a", 1));
        assert!(!obs_a1.matches("slot-0-dev-a", 0));
        assert!(!obs_a1.matches("", 1));
        assert_eq!(
            obs_a1.at(t0).unwrap(),
            &[
                ("a", "b0".to_owned()),
                ("b", "b1".to_owned()),
                ("x", "b2".to_owned()),
                ("y", "b3".to_owned()),
            ]
        );

        // Swapping to Nintendo layout (via SDL3 positional aliases) revokes the old receipt
        // and updates physical labels for the same identity.
        let obs_a1_swapped = reader
            .sample("slot-0-dev-a", 1, t1, || Some(opened_button_rows(&nintendo_line, |_| true)))
            .unwrap();
        assert!(obs_a1.at(t1).is_none(), "pre-swap receipt must be revoked immediately");
        assert_eq!(
            obs_a1_swapped.at(t1).unwrap(),
            &[
                ("a", "b1".to_owned()),
                ("b", "b0".to_owned()),
                ("x", "b3".to_owned()),
                ("y", "b2".to_owned()),
            ]
        );

        // Reconnect of the same controller increments generation and revokes the previous receipt.
        let obs_a2 = reader
            .sample("slot-0-dev-a", 2, t1, || Some(opened_button_rows(&xbox_line, |_| true)))
            .unwrap();
        assert!(obs_a1_swapped.at(t1).is_none(), "prior generation receipt must not survive reconnect");
        assert!(obs_a2.matches("slot-0-dev-a", 2));
        assert!(!obs_a2.matches("slot-0-dev-a", 1));

        // Same-slot replacement with a different device revokes device A and updates labels to B.
        let obs_b3 = reader
            .sample("slot-0-dev-b", 3, t1, || Some(opened_button_rows(&swapped_dev_b_line, |_| true)))
            .unwrap();
        assert!(obs_a2.at(t1).is_none(), "old slot occupant must be revoked on device swap");
        assert!(obs_b3.matches("slot-0-dev-b", 3));
        assert!(!obs_b3.belongs_to("slot-0-dev-a"));
        assert_eq!(
            obs_b3.at(t1).unwrap(),
            &[
                ("a", "b1".to_owned()),
                ("b", "b2".to_owned()),
                ("x", "b0".to_owned()),
                ("y", "b3".to_owned()),
            ]
        );
    }

    #[test]
    fn w53_m29e_unknown_origin_retires_labels_and_repair_preserves_swapped_face_buttons() {
        use std::time::Instant;
        // Unknown transport without signed Odin source must never classify as real hardware.
        assert_eq!(crate::pads::local_button_origin(None, None), None);

        let t0 = Instant::now();
        let mut reader = LocalButtonReader::default();
        let live = reader
            .sample("slot-0-physical", 5, t0, || Some(vec![("a", "b1".into()), ("b", "b0".into())]))
            .unwrap();
        assert!(live.at(t0).is_some());
        if crate::pads::local_button_origin(None, None).is_none() {
            reader.retire();
        }
        assert!(live.at(t0).is_none(), "unknown origin must retire prior physical label receipt");
        assert!(!live.matches("slot-0-physical", 5));
        assert!(!live.belongs_to("slot-0-physical"));

        // Swapped Nintendo face buttons survive Linux xpad axis/D-pad repair without reverting to A:b0/B:b1.
        let broken_swapped = "030093c45e0400008e02000001000000,Microsoft X-Box 360 pad,a:b1,b:b0,x:b3,y:b2,back:b6,dpdown:b10,dpleft:b11,dpright:b12,dpup:b9,guide:b8,leftshoulder:b4,rightshoulder:b5,start:b7,platform:Linux,";
        let repaired = repair_sdl_mapping_line(broken_swapped);
        assert!(validate_sdl_mapping_for_layout(&repaired, &EvdevGamepadLayout::linux_xpad_360()).is_ok());
        let map = token_map(&repaired);
        assert_eq!(map.get("a").map(String::as_str), Some("b1"));
        assert_eq!(map.get("b").map(String::as_str), Some("b0"));
        assert_eq!(map.get("x").map(String::as_str), Some("b3"));
        assert_eq!(map.get("y").map(String::as_str), Some("b2"));
        assert_eq!(map.get("dpup").map(String::as_str), Some("h0.1"));
        assert_eq!(map.get("leftx").map(String::as_str), Some("a0"));
    }


    #[test]
    fn m52v_partial_hat_never_advertises_missing_direction_after_hotplug() {
        let guid = "03000000790000000600000010010000";
        // Same advertised name, same sequential SDL hat slot, different kernel capabilities.
        for (caps, kept, removed) in [
            ("1003f", ["dpleft", "dpright"], ["dpup","dpdown"]),
            ("2003f", ["dpup", "dpdown"], ["dpleft","dpright"]),
        ] {
            let layout=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,caps,0x0079,6,"Synthetic Same Name").unwrap();
            assert_eq!(layout.nhats,1);
            assert_eq!(layout.hat0,None);
            let raw=format!("{guid},Synthetic Same Name,a:b0,b:b1,leftx:a0,lefty:a1,lefttrigger:a2,rightx:a3,righty:a4,righttrigger:a5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,");
            assert!(validate_sdl_mapping_for_layout(&raw,&layout).is_err(),"missing hat direction must fail grounded validation");
            let repaired=repair_linux_evdev_sdl_mapping(&raw,&layout).expect("only absent physical direction removed");
            let map=token_map(&repaired);
            for k in kept {assert!(map.contains_key(k),"present direction lost {k}");}
            for k in removed {assert!(!map.contains_key(k),"unsupported direction retained {k}");}
            assert!(validate_sdl_mapping_for_layout(&repaired,&layout).is_ok());
        }
    }

    #[test]
    fn m52v_reused_name_missing_analog_capability_prunes_stale_tokens_but_preserves_manual_signed_halves() {
        let a=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"3003f",0x0079,6,"Synthetic Same Name").unwrap();
        let b=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"3",0x0079,7,"Synthetic Same Name").unwrap();
        assert_eq!((a.naxes,a.nhats,b.naxes,b.nhats),(6,1,2,0));
        let line_a="03000000790000000600000010010000,Synthetic Same Name,a:b0,b:b1,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:-a5~,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        assert!(validate_sdl_mapping_for_layout(line_a,&a).is_ok());
        let line_b="03000000790000000700000010010000,Synthetic Same Name,a:b1,b:b0,+leftx:+a0~,-leftx:-a0~,+lefty:+a1,righttrigger:-a1~,rightx:+a4~,righty:-a3,lefttrigger:a5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        assert!(validate_sdl_mapping_for_layout(line_b,&b).is_err());
        let repaired=repair_linux_evdev_sdl_mapping(line_b,&b).expect("unsupported old sources should be pruned");
        let m=token_map(&repaired);
        for k in ["rightx","righty","lefttrigger","dpup","dpdown","dpleft","dpright"] {
            assert!(!m.contains_key(k),"stale missing capability {k}");
        }
        for (k,v) in [("a","b1"),("b","b0"),("+leftx","+a0~"),("-leftx","-a0~"),("+lefty","+a1"),("righttrigger","-a1~")] {
            assert_eq!(m.get(k).map(String::as_str),Some(v),"manual valid input lost {k}");
        }
        assert!(validate_sdl_mapping_for_layout(&repaired,&b).is_ok());
        assert!(repair_linux_evdev_sdl_mapping(&repaired,&b).is_none());
    }

    #[test]
    fn m52v_second_partial_hat_cannot_satisfy_a_full_dpad_or_manual_missing_direction() {
        let layout=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"7003f",0x0079,6,"Synthetic Same Name").unwrap();
        assert_eq!((layout.nhats,layout.hat0),(2,Some(0)));
        let raw="03000000790000000600000010010000,Synthetic Same Name,a:b0,b:b1,leftx:a0,lefty:a1,lefttrigger:a2,rightx:a3,righty:a4,righttrigger:a5,dpup:h1.1,dpdown:h1.4,dpleft:h1.8,dpright:h1.2,guide:h1.1,platform:Linux,";
        assert!(validate_sdl_mapping_for_layout(raw,&layout).is_err());
        let fixed=repair_linux_evdev_sdl_mapping(raw,&layout).expect("invalid second-hat directions need repair");
        let map=token_map(&fixed);
        assert_eq!(map.get("dpup").map(String::as_str),Some("h0.1"));
        assert_eq!(map.get("dpdown").map(String::as_str),Some("h0.4"));
        assert_eq!(map.get("dpleft").map(String::as_str),Some("h0.8"));
        assert_eq!(map.get("dpright").map(String::as_str),Some("h0.2"));
        assert_eq!(map.get("guide").map(String::as_str),layout.guide.map(|_| "b8"));
        assert!(validate_sdl_mapping_for_layout(&fixed,&layout).is_ok());
    }

    #[test]
    fn m52v_same_name_slot_reuse_labels_use_new_opened_capabilities_and_original_receipt() {
        use std::time::Instant;
        let t=Instant::now();
        let a="03000000790000000600000010010000,Synthetic Same Name,a:b0,b:b1,dpup:h0.1,leftshoulder:+a2~,platform:Linux,";
        let b="03000000790000000700000010010000,Synthetic Same Name,a:b1,b:b0,dpup:b8,leftshoulder:-a1~,platform:Linux,";
        let mut old=LocalButtonReader::new(Some(opened_button_rows(a,|_| true)));
        let receipt=old.sample("slot-0-instance-7",11,t,||Some(opened_button_rows(a,|_|true))).unwrap();
        assert!(receipt.matches("slot-0-instance-7",11));
        assert_eq!(receipt.at(t).unwrap().iter().find(|r|r.0=="dpup").unwrap().1,"h0.1");
        // Production drops the old SdlPad and creates a new LocalButtonReader on open;
        // even a reused instance/slot must receive a distinct launcher generation.
        drop(old);
        assert!(receipt.at(t).is_none());
        let b_rows=opened_button_rows(b,|_|true);
        let mut new=LocalButtonReader::new(Some(b_rows.clone()));
        let mut ids=[Some(7),Some(7)].into_iter();
        let observed=new.sample("slot-0-instance-7",12,t,||fenced_button_read(7,||ids.next().flatten(),||Some(b_rows.clone()))).unwrap();
        assert_eq!(observed.at(t).unwrap(),b_rows.as_slice());
        assert!(observed.matches("slot-0-instance-7",12));
        assert!(!observed.matches("slot-0-instance-7",11));
        let mapping_without_shoulder=opened_button_rows(b,|i|i!=9);
        let changed=new.sample("slot-0-instance-7",12,t+LOCAL_RECHECK,||Some(mapping_without_shoulder.clone())).unwrap();
        assert!(observed.at(t+LOCAL_RECHECK).is_none());
        assert!(changed.at(t+LOCAL_RECHECK).unwrap().iter().all(|r|r.0!="leftshoulder"));
        let mut torn=[Some(7),Some(8)].into_iter();
        assert!(new.sample("slot-0-instance-7",12,t+2*LOCAL_RECHECK,||fenced_button_read(7,||torn.next().flatten(),||Some(b_rows))).is_none());
        assert!(changed.at(t+2*LOCAL_RECHECK).is_none());
    }

    #[test]
    fn m52v_manual_complete_hat_and_reversed_analog_mapping_remain_unchanged() {
        let layout=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"3003f",0x0079,6,"Synthetic Same Name").unwrap();
        let raw="03000000790000000600000010010000,Synthetic Same Name,a:b1,b:b0,x:b3,y:b2,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,leftstick:b9,rightstick:b10,+leftx:-a0~,-leftx:+a0~,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:-a5~,dpup:h0.4,dpdown:h0.1,dpleft:h0.2,dpright:h0.8,platform:Linux,";
        assert!(validate_sdl_mapping_for_layout(raw,&layout).is_ok());
        assert!(repair_linux_evdev_sdl_mapping(raw,&layout).is_none());
    }

    #[test]
    fn m52v_sparse_hat_numbers_are_compact_and_manual_supported_sources_survive() {
        // Only HAT1XY and HAT3X, so physical indices 0 and 1, not 1 and 3.
        let layout=EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"4c003f",0x0079,6,"Synthetic Sparse").unwrap();
        assert_eq!((layout.nhats,layout.hat0),(2,None));
        let raw="03000000790000000600000010010000,Synthetic Sparse,a:b1,b:b0,x:b3,y:b2,leftshoulder:b4,rightshoulder:b5,back:b6,start:b7,guide:b8,leftstick:b9,rightstick:b10,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,dpup:h0.4,dpdown:h0.1,dpleft:h1.8,dpright:h1.2,platform:Linux,";
        assert!(validate_sdl_mapping_for_layout(raw,&layout).is_ok());
        assert!(repair_linux_evdev_sdl_mapping(raw,&layout).is_none());
        let unsupported=raw.replace("dpup:h0.4","dpup:h1.4");
        assert!(validate_sdl_mapping_for_layout(&unsupported,&layout).is_err());
        let repaired=repair_linux_evdev_sdl_mapping(&unsupported,&layout).unwrap();
        assert!(!token_map(&repaired).contains_key("dpup"));
        assert_eq!(token_map(&repaired).get("dpleft").map(String::as_str),Some("h1.8"));
        assert!(validate_sdl_mapping_for_layout(&repaired,&layout).is_ok());
    }
    #[test]
    fn m52v_absent_named_capability_never_promotes_malformed_or_overwrites_valid_manual_sources() {
        // One actual button (BTN_SOUTH), two axes, no named guide/trigger sources.
        let layout=EvdevGamepadLayout::from_sysfs_caps("1000000000000 0 0 0 0","3",0x0079,6,"Synthetic Tiny").unwrap();
        let raw="03000000790000000600000010010000,Synthetic Tiny,a:b0,guide:b55,leftx:a0,+lefty:+a1,righttrigger:-a1~,rightx:invalid,platform:Linux,";
        let fixed=repair_linux_evdev_sdl_mapping(raw,&layout).unwrap();
        let m=token_map(&fixed);
        assert!(!m.contains_key("guide"));
        assert_eq!(m.get("righttrigger").map(String::as_str),Some("-a1~"));
        assert_eq!(m.get("rightx").map(String::as_str),Some("invalid"));
        assert_eq!(validate_sdl_mapping_for_layout(&fixed,&layout),Err("malformed physical binding token"));
    }



    #[test]
    fn m53f_residual_real_layout_is_not_replaced_by_guid_canonical_layout() {
        let layout = EvdevGamepadLayout::from_sysfs_caps(
            XPAD_360_KEY_CAPS, "3", 0x045e, 0x028e, "Synthetic Xpad").unwrap();
        let raw = "030000005e0400008e02000014010000,Synthetic Xpad,a:b0,b:b1,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:-a5~,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        let (line, changed, evidence) = sanitize_observed_sdl_mapping(Some(raw.to_owned()), Some(layout));
        assert!(changed);
        let line = line.unwrap();
        assert!(!token_map(&line).contains_key("righttrigger"));
        assert!(!token_map(&line).contains_key("dpup"));
        // The former bare GUID-only path is a genuine negative control.
        let unsafe_fallback = repair_sdl_mapping_line(&line);
        assert!(token_map(&unsafe_fallback).contains_key("righttrigger"));
        assert!(token_map(&unsafe_fallback).contains_key("dpup"));
        let launch = evidence.launch_line(&line).unwrap();
        assert!(matches!(launch, Cow::Borrowed(_)));
        assert!(!token_map(&launch).contains_key("righttrigger") && !token_map(&launch).contains_key("dpup"));
        // A physically two-axis xpad still cannot override the child with a
        // four-stick-incomplete line. Keep the existing fail-closed guard.
        assert!(evidence.validate_launch_line(&launch).is_err());
    }


    #[test]
    fn m57f_same_name_positional_aliases_preserve_manual_face_and_shoulders() {
        // Held physical positions use noncanonical manual sources. The usual
        // repair defaults b0..b3 remain unused; adding them alongside aliases
        // would silently replace four user's mappings in SDL3.
        let raw = "03000000790000000600000010010000,Synthetic Same Name,south:b6,east:b7,west:b8,north:b9,leftshoulder:b5,rightshoulder:b4,start:b10,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,platform:Linux,";
        let layout = EvdevGamepadLayout::from_sysfs_caps(XPAD_360_KEY_CAPS,"3003f",0x0079,6,"Synthetic Same Name").unwrap();
        let rows = opened_button_rows(raw, |_| true);
        let (line, _, evidence) = sanitize_observed_sdl_mapping(Some(raw.into()), Some(layout.clone()));
        let line = line.unwrap();
        let map = token_map(&line);
        for (key, value) in [("south","b6"),("east","b7"),("west","b8"),("north","b9"),("leftshoulder","b5"),("rightshoulder","b4")] {
            assert_eq!(map.get(key).map(String::as_str), Some(value));
        }
        for legacy in ["a","b","x","y"] { assert!(!map.contains_key(legacy)); }
        assert!(validate_sdl_mapping_for_layout(&line,&layout).is_ok());
        let launch = evidence.launch_line(&line).unwrap();
        let projected = token_map(&launch);
        for (key,value) in [("a","b6"),("b","b7"),("x","b8"),("y","b9"),("leftshoulder","b5"),("rightshoulder","b4")] {
            assert_eq!(projected.get(key).map(String::as_str),Some(value));
        }
        assert_eq!(opened_button_rows(&launch, |_|true).into_iter().filter(|(key,_)| ["a","b","x","y","leftshoulder","rightshoulder"].contains(key)).collect::<Vec<_>>(),
            rows.into_iter().filter(|(key,_)| ["a","b","x","y","leftshoulder","rightshoulder"].contains(key)).collect::<Vec<_>>());
        assert!(evidence.validate_launch_line(&launch).is_ok());
        // The same logical control with different spellings and distinct
        // physical tokens was previously accepted. Never guess either one.
        let conflicting = format!("{raw}A:b0,");
        assert_eq!(validate_sdl_mapping_for_layout(&conflicting,&layout), Err("duplicate logical control key"));
        let repaired=repair_linux_evdev_sdl_mapping(&conflicting,&layout).unwrap_or(conflicting);
        assert_eq!(validate_sdl_mapping_for_layout(&repaired,&layout), Err("duplicate logical control key"));
        assert!(opened_button_rows(&repaired, |_|true).iter().all(|r| r.0!="a"));
        // Missing physical source on a different device may retire its
        // out-of-range alias; a usable manual alias itself must survive.
        let invalid=raw.replace("south:b6","south:b99");
        let repaired=repair_linux_evdev_sdl_mapping(&invalid,&layout).unwrap();
        assert!(token_map(&repaired).get("south").is_none());
        assert_eq!(token_map(&repaired).get("a").map(String::as_str),Some("b0"));
        assert_eq!(token_map(&repaired).get("leftshoulder").map(String::as_str),Some("b5"));
    }
}
