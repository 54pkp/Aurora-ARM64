//! Steam Game Mode virtual controller emulation profile model and read-only
//! InputPlumber target descriptor generation.
//!
//! This module is intentionally pure and side-effect free: it models virtual
//! controller targets, Steam Input glyph sets, face-button layout swaps,
//! gyro-to-stick/mouse routing, validation, and read-only InputPlumber
//! descriptor generation without mutating any system files.

use serde::{Deserialize, Serialize};
use std::fmt;

use super::ControllerFamily;

/// Virtual controller device exposed to games in Steam Game Mode.
///
/// Aligned 100% with real Odin 3 InputPlumber v0.83.0 `ARMADA_IP_TARGETS`
/// (`deck-uhid`, `xbox-series`, `xb360`, `ds5`). Nintendo/Switch ABXY label
/// swapping is modeled orthogonally via [`FaceButtonLayout`], because
/// InputPlumber v0.83.0 does not expose a `"switch-pro"` target device ID.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmulatedDevice {
    #[default]
    #[serde(alias = "steam_deck")]
    DeckUhid,
    XboxSeries,
    Xbox360,
    DualSense,
}

impl EmulatedDevice {
    /// Exact Odin 3 Armada InputPlumber v0.83.0 advertised target order.
    pub const ARMADA_IP_TARGETS: [Self; 4] = [
        Self::DeckUhid,
        Self::XboxSeries,
        Self::Xbox360,
        Self::DualSense,
    ];

    /// Exact Odin 3 Armada InputPlumber v0.83.0 advertised target device IDs.
    pub const ARMADA_IP_TARGET_IDS: [&'static str; 4] = [
        Self::DeckUhid.inputplumber_target_id(),
        Self::XboxSeries.inputplumber_target_id(),
        Self::Xbox360.inputplumber_target_id(),
        Self::DualSense.inputplumber_target_id(),
    ];

    pub const ALL: [Self; 4] = Self::ARMADA_IP_TARGETS;

    pub const fn label(self) -> &'static str {
        match self {
            Self::DeckUhid => "Steam Deck",
            Self::XboxSeries => "Xbox Series",
            Self::Xbox360 => "Xbox 360",
            Self::DualSense => "DualSense",
        }
    }

    /// Device brands have the same canonical display name in every language.
    pub const fn label_localized(self, _zh_cn: bool) -> &'static str {
        self.label()
    }

    /// Canonical InputPlumber v0.83.0 virtual target device identifier.
    pub const fn inputplumber_target_id(self) -> &'static str {
        self.armada_target_devices()[0]
    }

    /// Exact `SetTargetDevices` array sent by `/usr/libexec/armada/controller-type`
    /// on Odin 3 Armada OS for this virtual controller target.
    pub const fn armada_target_devices(self) -> &'static [&'static str] {
        match self {
            Self::DeckUhid => &["deck-uhid", "keyboard", "mouse"],
            Self::XboxSeries => &["xbox-series", "keyboard", "mouse", "touchpad"],
            Self::Xbox360 => &["xb360", "keyboard", "mouse", "touchpad"],
            Self::DualSense => &["ds5", "keyboard", "mouse"],
        }
    }

    /// Parse a real InputPlumber v0.83.0 target ID into an [`EmulatedDevice`].
    ///
    /// Invalid target IDs such as `"switch-pro"` return `None`.
    pub fn from_target_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deck-uhid" | "deck" => Some(Self::DeckUhid),
            "xbox-series" => Some(Self::XboxSeries),
            "xb360" | "xbox-360" | "xbox360" => Some(Self::Xbox360),
            "ds5" => Some(Self::DualSense),
            _ => None,
        }
    }

    /// Standard USB `(vendor_id, product_id)` for the emulated virtual pad.
    pub const fn usb_vid_pid(self) -> (u16, u16) {
        match self {
            Self::DeckUhid => (0x28de, 0x1205),
            Self::XboxSeries => (0x045e, 0x0b12),
            Self::Xbox360 => (0x045e, 0x028e),
            Self::DualSense => (0x054c, 0x0ce6),
        }
    }

    /// Default Steam Input glyph set paired with this virtual target.
    pub const fn default_glyph_set(self) -> GlyphSet {
        match self {
            Self::DeckUhid => GlyphSet::SteamDeck,
            Self::XboxSeries | Self::Xbox360 => GlyphSet::Xbox,
            Self::DualSense => GlyphSet::PlayStation,
        }
    }

    /// Default physical-to-logical face-button layout for this target.
    ///
    /// Nintendo/Switch ABXY swapping is configured orthogonally via
    /// [`FaceButtonLayout::NintendoABXY`].
    pub const fn default_face_layout(self) -> FaceButtonLayout {
        FaceButtonLayout::XboxABXY
    }

    /// Whether this virtual target exposes native IMU/gyro HID reports.
    ///
    /// On Odin 3 InputPlumber v0.83.0, `deck-uhid` and `ds5` support native
    /// gyro while `xb360` and `xbox-series` do not.
    pub const fn is_motion_capable(self) -> bool {
        matches!(self, Self::DeckUhid | Self::DualSense)
    }

    /// Alias for [`Self::is_motion_capable`].
    pub const fn supports_native_gyro(self) -> bool {
        self.is_motion_capable()
    }

    /// Whether the emulated virtual gamepad itself exposes a native touchpad.
    pub const fn supports_touchpad(self) -> bool {
        matches!(self, Self::DeckUhid | Self::DualSense)
    }

    /// Whether the emulated virtual target exposes rear grip paddles (L4/R4/L5/R5).
    pub const fn supports_back_paddles(self) -> bool {
        matches!(self, Self::DeckUhid)
    }

    /// Broad controller family used by Steam Input family toggles.
    pub const fn controller_family(self) -> ControllerFamily {
        match self {
            Self::DeckUhid => ControllerFamily::Generic,
            Self::XboxSeries | Self::Xbox360 => ControllerFamily::Xbox,
            Self::DualSense => ControllerFamily::PlayStation,
        }
    }
}

/// Steam Input button prompt glyph family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlyphSet {
    Xbox,
    PlayStation,
    Nintendo,
    SteamDeck,
}

/// Human-readable prompt labels for a [`GlyphSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphLabels {
    pub south: &'static str,
    pub east: &'static str,
    pub west: &'static str,
    pub north: &'static str,
    pub left_bumper: &'static str,
    pub right_bumper: &'static str,
    pub left_trigger: &'static str,
    pub right_trigger: &'static str,
    pub select: &'static str,
    pub start: &'static str,
}

impl GlyphSet {
    pub fn steam_input_key(self) -> &'static str {
        match self {
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::Nintendo => "nintendo",
            Self::SteamDeck => "steamdeck",
        }
    }

    pub fn labels(self) -> GlyphLabels {
        match self {
            Self::Xbox => GlyphLabels {
                south: "A",
                east: "B",
                west: "X",
                north: "Y",
                left_bumper: "LB",
                right_bumper: "RB",
                left_trigger: "LT",
                right_trigger: "RT",
                select: "View",
                start: "Menu",
            },
            Self::PlayStation => GlyphLabels {
                south: "Cross",
                east: "Circle",
                west: "Square",
                north: "Triangle",
                left_bumper: "L1",
                right_bumper: "R1",
                left_trigger: "L2",
                right_trigger: "R2",
                select: "Create",
                start: "Options",
            },
            Self::Nintendo => GlyphLabels {
                south: "B",
                east: "A",
                west: "Y",
                north: "X",
                left_bumper: "L",
                right_bumper: "R",
                left_trigger: "ZL",
                right_trigger: "ZR",
                select: "Minus",
                start: "Plus",
            },
            Self::SteamDeck => GlyphLabels {
                south: "A",
                east: "B",
                west: "X",
                north: "Y",
                left_bumper: "L1",
                right_bumper: "R1",
                left_trigger: "L2",
                right_trigger: "R2",
                select: "View",
                start: "Menu",
            },
        }
    }
}

/// Physical compass positions of the four face buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaceButton {
    South,
    East,
    West,
    North,
}

impl FaceButton {
    pub fn inputplumber_name(self) -> &'static str {
        match self {
            Self::South => "South",
            Self::East => "East",
            Self::West => "West",
            Self::North => "North",
        }
    }
}

/// Face-button layout convention (Xbox ABXY vs Nintendo BAYX).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FaceButtonLayout {
    #[default]
    XboxABXY,
    NintendoABXY,
}

impl FaceButtonLayout {
    pub fn is_swapped(self) -> bool {
        matches!(self, Self::NintendoABXY)
    }

    /// Map a physical compass button to its logical face button under this layout.
    pub fn remap_face(self, physical: FaceButton) -> FaceButton {
        match self {
            Self::XboxABXY => physical,
            Self::NintendoABXY => match physical {
                FaceButton::South => FaceButton::East,
                FaceButton::East => FaceButton::South,
                FaceButton::West => FaceButton::North,
                FaceButton::North => FaceButton::West,
            },
        }
    }

    /// Apply face-button layout swap to an XInput button bitmask
    /// (`A=0x1000`, `B=0x2000`, `X=0x4000`, `Y=0x8000`), leaving all other bits intact.
    pub fn remap_xinput_mask(self, mask: u16) -> u16 {
        const A: u16 = 0x1000;
        const B: u16 = 0x2000;
        const X: u16 = 0x4000;
        const Y: u16 = 0x8000;
        if !self.is_swapped() {
            return mask;
        }
        let mut out = mask & !(A | B | X | Y);
        if mask & A != 0 {
            out |= B;
        }
        if mask & B != 0 {
            out |= A;
        }
        if mask & X != 0 {
            out |= Y;
        }
        if mask & Y != 0 {
            out |= X;
        }
        out
    }
}

/// How handheld/controller gyroscope motion is routed to the emulated target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GyroRoutingMode {
    #[default]
    Disabled,
    RightStick,
    LeftStick,
    Mouse,
    NativePassthrough,
}

impl GyroRoutingMode {
    pub fn descriptor_key(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::RightStick => "right_stick",
            Self::LeftStick => "left_stick",
            Self::Mouse => "mouse",
            Self::NativePassthrough => "native_passthrough",
        }
    }
}

/// Trigger condition for gyro activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GyroActivation {
    AlwaysOn,
    #[default]
    LeftTrigger,
    RightStickTouch,
    Toggle,
}

impl GyroActivation {
    pub fn descriptor_key(self) -> &'static str {
        match self {
            Self::AlwaysOn => "always_on",
            Self::LeftTrigger => "left_trigger",
            Self::RightStickTouch => "right_stick_touch",
            Self::Toggle => "toggle",
        }
    }
}

/// Gyroscope routing parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GyroConfig {
    pub mode: GyroRoutingMode,
    pub activation: GyroActivation,
    /// Sensitivity multiplier in `[0.1, 5.0]`.
    pub sensitivity: f32,
    /// Angular velocity deadzone in degrees per second in `[0.0, 25.0]`.
    pub deadzone_dps: f32,
    pub invert_x: bool,
    pub invert_y: bool,
}

impl Default for GyroConfig {
    fn default() -> Self {
        Self {
            mode: GyroRoutingMode::Disabled,
            activation: GyroActivation::LeftTrigger,
            sensitivity: 1.0,
            deadzone_dps: 1.5,
            invert_x: false,
            invert_y: false,
        }
    }
}

impl GyroConfig {
    pub const MIN_SENSITIVITY: f32 = 0.1;
    pub const MAX_SENSITIVITY: f32 = 5.0;
    pub const MIN_DEADZONE_DPS: f32 = 0.0;
    pub const MAX_DEADZONE_DPS: f32 = 25.0;

    /// Return a sanitized copy with finite values clamped to valid bounds.
    pub fn clamped(self) -> Self {
        let sensitivity = if self.sensitivity.is_finite() {
            self.sensitivity.clamp(Self::MIN_SENSITIVITY, Self::MAX_SENSITIVITY)
        } else {
            1.0
        };
        let deadzone_dps = if self.deadzone_dps.is_finite() {
            let clamped = self.deadzone_dps.clamp(Self::MIN_DEADZONE_DPS, Self::MAX_DEADZONE_DPS);
            if clamped == 0.0 { 0.0 } else { clamped }
        } else {
            1.5
        };
        Self { sensitivity, deadzone_dps, ..self }
    }
}

/// Complete Steam Game Mode virtual controller emulation profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmulationProfile {
    pub name: String,
    pub target: EmulatedDevice,
    /// Optional explicit glyph set override; `None` inherits `target.default_glyph_set()`.
    pub glyph_override: Option<GlyphSet>,
    pub face_layout: FaceButtonLayout,
    pub gyro: GyroConfig,
    pub rumble_enabled: bool,
    pub enable_back_paddles: bool,
}

impl Default for EmulationProfile {
    fn default() -> Self {
        Self::for_device(EmulatedDevice::DeckUhid)
    }
}

impl EmulationProfile {
    /// Construct a sensible default profile for `target`.
    pub fn for_device(target: EmulatedDevice) -> Self {
        Self {
            name: format!("{} Default", target.label()),
            target,
            glyph_override: None,
            face_layout: target.default_face_layout(),
            gyro: GyroConfig {
                mode: if target.is_motion_capable() {
                    GyroRoutingMode::NativePassthrough
                } else {
                    GyroRoutingMode::Disabled
                },
                ..GyroConfig::default()
            },
            rumble_enabled: true,
            enable_back_paddles: target.supports_back_paddles(),
        }
    }

    /// Apply Nintendo/Switch ABXY face-button layout swap orthogonally to the
    /// underlying InputPlumber virtual target device.
    pub fn with_nintendo_face_swap(mut self, enabled: bool) -> Self {
        if enabled {
            self.face_layout = FaceButtonLayout::NintendoABXY;
            self.glyph_override = Some(GlyphSet::Nintendo);
        } else {
            self.face_layout = FaceButtonLayout::XboxABXY;
            if self.glyph_override == Some(GlyphSet::Nintendo) {
                self.glyph_override = None;
            }
        }
        self
    }

    /// Resolve the active Steam Input glyph set for this profile.
    pub fn effective_glyph_set(&self) -> GlyphSet {
        self.glyph_override.unwrap_or_else(|| self.target.default_glyph_set())
    }

    /// Resolve button prompt labels for this profile.
    pub fn effective_glyph_labels(&self) -> GlyphLabels {
        self.effective_glyph_set().labels()
    }

    /// Validate profile invariants without performing any I/O.
    ///
    /// Returns `Ok(warnings)` when the profile is valid, or `Err(issues)` when
    /// at least one hard validation error is present.
    pub fn validate(&self) -> Result<Vec<ValidationIssue>, Vec<ValidationIssue>> {
        let mut issues = Vec::new();
        let trimmed = self.name.trim();
        if trimmed.is_empty() {
            issues.push(ValidationIssue {
                code: ValidationCode::EmptyName,
                severity: ValidationSeverity::Error,
                message: "Profile name must not be empty.".into(),
            });
        } else if trimmed.chars().count() > 64 || trimmed.chars().any(|c| c.is_control()) {
            issues.push(ValidationIssue {
                code: ValidationCode::InvalidName,
                severity: ValidationSeverity::Error,
                message: "Profile name must be at most 64 printable characters.".into(),
            });
        }

        if !self.gyro.sensitivity.is_finite()
            || !(GyroConfig::MIN_SENSITIVITY..=GyroConfig::MAX_SENSITIVITY).contains(&self.gyro.sensitivity)
        {
            issues.push(ValidationIssue {
                code: ValidationCode::InvalidGyroSensitivity,
                severity: ValidationSeverity::Error,
                message: format!(
                    "Gyro sensitivity must be between {} and {}.",
                    GyroConfig::MIN_SENSITIVITY,
                    GyroConfig::MAX_SENSITIVITY
                ),
            });
        }

        if !self.gyro.deadzone_dps.is_finite()
            || !(GyroConfig::MIN_DEADZONE_DPS..=GyroConfig::MAX_DEADZONE_DPS).contains(&self.gyro.deadzone_dps)
        {
            issues.push(ValidationIssue {
                code: ValidationCode::InvalidGyroDeadzone,
                severity: ValidationSeverity::Error,
                message: format!(
                    "Gyro deadzone must be between {} and {} deg/s.",
                    GyroConfig::MIN_DEADZONE_DPS,
                    GyroConfig::MAX_DEADZONE_DPS
                ),
            });
        }

        if self.gyro.mode == GyroRoutingMode::NativePassthrough && !self.target.supports_native_gyro() {
            issues.push(ValidationIssue {
                code: ValidationCode::UnsupportedNativeGyro,
                severity: ValidationSeverity::Error,
                message: format!(
                    "{} does not support native gyro passthrough; use RightStick, LeftStick, or Mouse routing instead.",
                    self.target.label()
                ),
            });
        }

        if self.enable_back_paddles && !self.target.supports_back_paddles() {
            issues.push(ValidationIssue {
                code: ValidationCode::BackPaddlesUnsupportedByTarget,
                severity: ValidationSeverity::Warning,
                message: format!(
                    "{} does not expose dedicated back paddles; rear paddles will be ignored.",
                    self.target.label()
                ),
            });
        }

        let glyphs = self.effective_glyph_set();
        if self.face_layout == FaceButtonLayout::NintendoABXY && glyphs != GlyphSet::Nintendo {
            issues.push(ValidationIssue {
                code: ValidationCode::LayoutGlyphMismatch,
                severity: ValidationSeverity::Warning,
                message: format!(
                    "Nintendo ABXY face-button swap is active with {} glyphs.",
                    glyphs.steam_input_key()
                ),
            });
        }

        if issues.iter().any(|i| i.severity == ValidationSeverity::Error) {
            Err(issues)
        } else {
            Ok(issues)
        }
    }

    /// Generate a read-only InputPlumber target profile descriptor.
    ///
    /// Performs full validation first and never writes to disk.
    pub fn to_inputplumber_descriptor(
        &self,
    ) -> Result<InputPlumberTargetDescriptor, Vec<ValidationIssue>> {
        let warnings = self.validate()?;
        let (usb_vendor_id, usb_product_id) = self.target.usb_vid_pid();
        let mut capabilities = vec!["gamepad".to_owned()];
        if self.rumble_enabled {
            capabilities.push("rumble".to_owned());
        }
        if self.gyro.mode != GyroRoutingMode::Disabled {
            capabilities.push(match self.gyro.mode {
                GyroRoutingMode::NativePassthrough => "gyro_native".to_owned(),
                GyroRoutingMode::RightStick => "gyro_to_right_stick".to_owned(),
                GyroRoutingMode::LeftStick => "gyro_to_left_stick".to_owned(),
                GyroRoutingMode::Mouse => "gyro_to_mouse".to_owned(),
                GyroRoutingMode::Disabled => unreachable!(),
            });
        }
        if self.target.supports_touchpad() {
            capabilities.push("touchpad".to_owned());
        }
        if self.enable_back_paddles && self.target.supports_back_paddles() {
            capabilities.push("back_paddles".to_owned());
        }

        let button_mappings = if self.face_layout.is_swapped() {
            [FaceButton::South, FaceButton::East, FaceButton::West, FaceButton::North]
                .into_iter()
                .map(|src| ButtonMapping {
                    source: src.inputplumber_name().to_owned(),
                    target: self.face_layout.remap_face(src).inputplumber_name().to_owned(),
                })
                .collect()
        } else {
            Vec::new()
        };

        Ok(InputPlumberTargetDescriptor {
            schema_version: InputPlumberTargetDescriptor::SCHEMA_VERSION,
            profile_name: self.name.trim().to_owned(),
            target_device: self.target.inputplumber_target_id().to_owned(),
            target_devices: self
                .target
                .armada_target_devices()
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            usb_vendor_id,
            usb_product_id,
            glyph_set: self.effective_glyph_set().steam_input_key().to_owned(),
            face_layout_swapped: self.face_layout.is_swapped(),
            capabilities,
            gyro_routing: self.gyro.mode.descriptor_key().to_owned(),
            gyro_activation: self.gyro.activation.descriptor_key().to_owned(),
            gyro_sensitivity: self.gyro.sensitivity,
            gyro_deadzone_dps: if self.gyro.deadzone_dps == 0.0 {
                0.0
            } else {
                self.gyro.deadzone_dps
            },
            gyro_invert_x: self.gyro.invert_x,
            gyro_invert_y: self.gyro.invert_y,
            button_mappings,
            warnings: warnings.into_iter().map(|w| w.message).collect(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationCode {
    EmptyName,
    InvalidName,
    InvalidGyroSensitivity,
    InvalidGyroDeadzone,
    UnsupportedNativeGyro,
    BackPaddlesUnsupportedByTarget,
    LayoutGlyphMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub code: ValidationCode,
    pub severity: ValidationSeverity,
    pub message: String,
}

impl fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({:?}): {}", self.severity, self.code, self.message)
    }
}

/// One explicit source-to-target button mapping in an InputPlumber descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonMapping {
    pub source: String,
    pub target: String,
}

/// Read-only InputPlumber target profile descriptor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputPlumberTargetDescriptor {
    pub schema_version: u32,
    pub profile_name: String,
    pub target_device: String,
    pub target_devices: Vec<String>,
    pub usb_vendor_id: u16,
    pub usb_product_id: u16,
    pub glyph_set: String,
    pub face_layout_swapped: bool,
    pub capabilities: Vec<String>,
    pub gyro_routing: String,
    pub gyro_activation: String,
    pub gyro_sensitivity: f32,
    pub gyro_deadzone_dps: f32,
    pub gyro_invert_x: bool,
    pub gyro_invert_y: bool,
    pub button_mappings: Vec<ButtonMapping>,
    pub warnings: Vec<String>,
}

impl InputPlumberTargetDescriptor {
    pub const SCHEMA_VERSION: u32 = 1;

    /// Serialize the descriptor to deterministic pretty-printed JSON without
    /// touching the filesystem.
    pub fn to_pretty_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulated_device_brand_labels_are_locale_independent() {
        for (device, id) in EmulatedDevice::ALL.into_iter().zip(EmulatedDevice::ARMADA_IP_TARGET_IDS) {
            assert_eq!(EmulatedDevice::from_target_id(id), Some(device));
            assert_eq!(device.armada_target_devices()[0], id);
            assert_eq!(device.armada_target_devices().contains(&"touchpad"), !device.supports_touchpad());
            assert_eq!(device.label_localized(true), device.label());
            assert_eq!(device.label_localized(false), device.label());
        }
    }

    #[test]
    fn emulated_devices_have_distinct_ids_vid_pids_and_defaults() {
        let mut ids = std::collections::HashSet::new();
        let mut vid_pids = std::collections::HashSet::new();
        for dev in EmulatedDevice::ALL {
            assert!(ids.insert(dev.inputplumber_target_id()));
            assert!(vid_pids.insert(dev.usb_vid_pid()));
            assert!(!dev.label().is_empty());
        }
        assert_eq!(EmulatedDevice::DeckUhid.default_glyph_set(), GlyphSet::SteamDeck);
        assert_eq!(EmulatedDevice::XboxSeries.default_glyph_set(), GlyphSet::Xbox);
        assert_eq!(EmulatedDevice::Xbox360.default_glyph_set(), GlyphSet::Xbox);
        assert_eq!(EmulatedDevice::DualSense.default_glyph_set(), GlyphSet::PlayStation);

        assert!(EmulatedDevice::DeckUhid.is_motion_capable());
        assert!(EmulatedDevice::DualSense.is_motion_capable());
        assert!(!EmulatedDevice::XboxSeries.is_motion_capable());
        assert!(!EmulatedDevice::Xbox360.is_motion_capable());
        assert_eq!(EmulatedDevice::DeckUhid.supports_native_gyro(), true);
        assert_eq!(EmulatedDevice::DualSense.supports_native_gyro(), true);
        assert_eq!(EmulatedDevice::XboxSeries.supports_native_gyro(), false);
        assert_eq!(EmulatedDevice::Xbox360.supports_native_gyro(), false);
        assert!(EmulatedDevice::DeckUhid.supports_back_paddles());
        assert!(!EmulatedDevice::DualSense.supports_back_paddles());
        assert!(!EmulatedDevice::XboxSeries.supports_back_paddles());
    }

    #[test]
    fn armada_ip_targets_match_odin3_inputplumber_v0_83_contract() {
        assert_eq!(
            EmulatedDevice::ARMADA_IP_TARGETS,
            [
                EmulatedDevice::DeckUhid,
                EmulatedDevice::XboxSeries,
                EmulatedDevice::Xbox360,
                EmulatedDevice::DualSense,
            ]
        );
        assert_eq!(
            EmulatedDevice::DeckUhid.armada_target_devices(),
            &["deck-uhid", "keyboard", "mouse"]
        );
        assert_eq!(
            EmulatedDevice::XboxSeries.armada_target_devices(),
            &["xbox-series", "keyboard", "mouse", "touchpad"]
        );
        assert_eq!(
            EmulatedDevice::Xbox360.armada_target_devices(),
            &["xb360", "keyboard", "mouse", "touchpad"]
        );
        assert_eq!(
            EmulatedDevice::DualSense.armada_target_devices(),
            &["ds5", "keyboard", "mouse"]
        );

        assert_eq!(EmulatedDevice::from_target_id("deck-uhid"), Some(EmulatedDevice::DeckUhid));
        assert_eq!(EmulatedDevice::from_target_id("xbox-series"), Some(EmulatedDevice::XboxSeries));
        assert_eq!(EmulatedDevice::from_target_id("xb360"), Some(EmulatedDevice::Xbox360));
        assert_eq!(EmulatedDevice::from_target_id("ds5"), Some(EmulatedDevice::DualSense));
        // InputPlumber v0.83.0 on Odin 3 does NOT support a "switch-pro" target ID.
        assert_eq!(EmulatedDevice::from_target_id("switch-pro"), None);
    }

    #[test]
    fn glyph_set_labels_and_override_resolution() {
        assert_eq!(GlyphSet::Xbox.labels().south, "A");
        assert_eq!(GlyphSet::PlayStation.labels().south, "Cross");
        assert_eq!(GlyphSet::Nintendo.labels().south, "B");
        assert_eq!(GlyphSet::Nintendo.labels().east, "A");
        assert_eq!(GlyphSet::SteamDeck.labels().left_bumper, "L1");

        let mut profile = EmulationProfile::for_device(EmulatedDevice::Xbox360);
        assert_eq!(profile.effective_glyph_set(), GlyphSet::Xbox);
        assert_eq!(profile.effective_glyph_labels().east, "B");

        profile.glyph_override = Some(GlyphSet::PlayStation);
        assert_eq!(profile.effective_glyph_set(), GlyphSet::PlayStation);
        assert_eq!(profile.effective_glyph_labels().east, "Circle");
    }

    #[test]
    fn face_button_layout_swap_remaps_face_buttons_and_xinput_masks() {
        for btn in [FaceButton::South, FaceButton::East, FaceButton::West, FaceButton::North] {
            assert_eq!(FaceButtonLayout::XboxABXY.remap_face(btn), btn);
        }
        assert_eq!(FaceButtonLayout::NintendoABXY.remap_face(FaceButton::South), FaceButton::East);
        assert_eq!(FaceButtonLayout::NintendoABXY.remap_face(FaceButton::East), FaceButton::South);
        assert_eq!(FaceButtonLayout::NintendoABXY.remap_face(FaceButton::West), FaceButton::North);
        assert_eq!(FaceButtonLayout::NintendoABXY.remap_face(FaceButton::North), FaceButton::West);

        // Preserve non-face bits (D-pad Up 0x0001, Left Shoulder 0x0100, Guide 0x0400).
        let other_bits = 0x0001 | 0x0100 | 0x0400;
        let a_and_x = 0x1000 | 0x4000 | other_bits;
        let b_and_y = 0x2000 | 0x8000 | other_bits;
        assert_eq!(FaceButtonLayout::XboxABXY.remap_xinput_mask(a_and_x), a_and_x);
        assert_eq!(FaceButtonLayout::NintendoABXY.remap_xinput_mask(a_and_x), b_and_y);
        // Double swap is identity.
        assert_eq!(
            FaceButtonLayout::NintendoABXY.remap_xinput_mask(
                FaceButtonLayout::NintendoABXY.remap_xinput_mask(a_and_x)
            ),
            a_and_x
        );
    }

    #[test]
    fn gyro_config_clamped_sanitizes_extremes_and_non_finite_values() {
        let bad = GyroConfig {
            mode: GyroRoutingMode::Mouse,
            activation: GyroActivation::AlwaysOn,
            sensitivity: f32::NAN,
            deadzone_dps: f32::INFINITY,
            invert_x: true,
            invert_y: false,
        };
        let clean = bad.clamped();
        assert_eq!(clean.sensitivity, 1.0);
        assert_eq!(clean.deadzone_dps, 1.5);
        assert!(clean.invert_x);

        let extreme = GyroConfig {
            sensitivity: 99.0,
            deadzone_dps: -5.0,
            ..GyroConfig::default()
        }
        .clamped();
        assert_eq!(extreme.sensitivity, GyroConfig::MAX_SENSITIVITY);
        assert_eq!(extreme.deadzone_dps, GyroConfig::MIN_DEADZONE_DPS);
    }

    #[test]
    fn validation_rejects_invalid_names_gyro_bounds_and_xbox_native_gyro() {
        let mut p = EmulationProfile::for_device(EmulatedDevice::Xbox360);
        p.name = "   ".into();
        p.gyro.mode = GyroRoutingMode::NativePassthrough;
        p.gyro.sensitivity = 12.0;
        p.gyro.deadzone_dps = -1.0;

        let errs = p.validate().expect_err("expected validation errors");
        let codes: Vec<_> = errs.iter().map(|i| i.code).collect();
        assert!(codes.contains(&ValidationCode::EmptyName));
        assert!(codes.contains(&ValidationCode::UnsupportedNativeGyro));
        assert!(codes.contains(&ValidationCode::InvalidGyroSensitivity));
        assert!(codes.contains(&ValidationCode::InvalidGyroDeadzone));
        assert!(p.to_inputplumber_descriptor().is_err());
    }

    #[test]
    fn inputplumber_descriptor_generation_for_deck_uhid_and_orthogonal_nintendo_swap() {
        let deck = EmulationProfile::for_device(EmulatedDevice::DeckUhid);
        let desc = deck.to_inputplumber_descriptor().expect("deck-uhid default should be valid");
        assert_eq!(desc.schema_version, InputPlumberTargetDescriptor::SCHEMA_VERSION);
        assert_eq!(desc.target_device, "deck-uhid");
        assert_eq!(desc.target_devices, vec!["deck-uhid", "keyboard", "mouse"]);
        assert_eq!((desc.usb_vendor_id, desc.usb_product_id), (0x28de, 0x1205));
        assert_eq!(desc.glyph_set, "steamdeck");
        assert!(!desc.face_layout_swapped);
        assert!(desc.button_mappings.is_empty());
        assert!(desc.capabilities.contains(&"gyro_native".to_owned()));
        assert!(desc.capabilities.contains(&"touchpad".to_owned()));
        assert!(desc.capabilities.contains(&"back_paddles".to_owned()));
        assert!(desc.warnings.is_empty());

        let json = desc.to_pretty_json().expect("descriptor JSON serialization");
        assert!(json.contains("\"deck-uhid\""));

        // Nintendo ABXY swap is orthogonal to the virtual target (never emits "switch-pro").
        let mut nintendo_on_series = EmulationProfile::for_device(EmulatedDevice::XboxSeries)
            .with_nintendo_face_swap(true);
        nintendo_on_series.gyro.mode = GyroRoutingMode::RightStick;
        nintendo_on_series.gyro.activation = GyroActivation::LeftTrigger;
        let sw_desc = nintendo_on_series
            .to_inputplumber_descriptor()
            .expect("xbox-series with orthogonal Nintendo ABXY swap should be valid");
        assert_eq!(sw_desc.target_device, "xbox-series");
        assert_eq!(
            sw_desc.target_devices,
            vec!["xbox-series", "keyboard", "mouse", "touchpad"]
        );
        assert_eq!(sw_desc.glyph_set, "nintendo");
        assert!(sw_desc.face_layout_swapped);
        assert_eq!(sw_desc.button_mappings.len(), 4);
        assert_eq!(sw_desc.gyro_routing, "right_stick");
        assert!(sw_desc.capabilities.contains(&"gyro_to_right_stick".to_owned()));
        assert!(sw_desc.warnings.is_empty());

        // Xbox Series does not support native gyro passthrough.
        let mut bad_series = EmulationProfile::for_device(EmulatedDevice::XboxSeries);
        bad_series.gyro.mode = GyroRoutingMode::NativePassthrough;
        let errs = bad_series.validate().expect_err("xbox-series lacks native gyro");
        assert!(errs.iter().any(|i| i.code == ValidationCode::UnsupportedNativeGyro));
    }

    #[test]
    fn validation_emits_non_fatal_warnings_for_paddles_and_layout_glyph_mismatch() {
        let mut p = EmulationProfile::for_device(EmulatedDevice::Xbox360);
        p.face_layout = FaceButtonLayout::NintendoABXY;
        p.enable_back_paddles = true;
        p.gyro.mode = GyroRoutingMode::Mouse;

        let warnings = p.validate().expect("warnings should not block validity");
        let codes: Vec<_> = warnings.iter().map(|i| i.code).collect();
        assert!(codes.contains(&ValidationCode::BackPaddlesUnsupportedByTarget));
        assert!(codes.contains(&ValidationCode::LayoutGlyphMismatch));

        let desc = p.to_inputplumber_descriptor().expect("descriptor should still generate");
        assert_eq!(desc.gyro_routing, "mouse");
        assert!(!desc.capabilities.contains(&"back_paddles".to_owned()));
        assert_eq!(desc.warnings.len(), 2);
    }

    #[test]
    fn profile_serde_roundtrip_preserves_fields() {
        let mut p = EmulationProfile::for_device(EmulatedDevice::DualSense);
        p.name = "FPS Gyro Mouse".into();
        p.glyph_override = Some(GlyphSet::Xbox);
        p.gyro = GyroConfig {
            mode: GyroRoutingMode::Mouse,
            activation: GyroActivation::RightStickTouch,
            sensitivity: 2.25,
            deadzone_dps: 0.5,
            invert_x: false,
            invert_y: true,
        };
        let encoded = serde_json::to_string(&p).expect("serialize");
        let decoded: EmulationProfile = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, p);
    }

    #[test]
    fn armada_ip_targets_never_expose_switch_pro_and_reject_invalid_ids() {
        let actual_ids: Vec<&str> = EmulatedDevice::ARMADA_IP_TARGETS
            .iter()
            .map(|d| d.inputplumber_target_id())
            .collect();
        assert_eq!(actual_ids, EmulatedDevice::ARMADA_IP_TARGET_IDS);
        assert!(!actual_ids.contains(&"switch-pro"));

        for dev in EmulatedDevice::ARMADA_IP_TARGETS {
            assert!(!dev.armada_target_devices().contains(&"switch-pro"));
            let desc = EmulationProfile::for_device(dev)
                .to_inputplumber_descriptor()
                .expect("default profile must be valid");
            assert_ne!(desc.target_device, "switch-pro");
            assert!(!desc.target_devices.iter().any(|id| id == "switch-pro"));
        }

        for invalid in [
            "switch-pro",
            "switch_pro",
            "SWITCH-PRO",
            "nintendo",
            "pro-controller",
            "",
            "   ",
        ] {
            assert_eq!(
                EmulatedDevice::from_target_id(invalid),
                None,
                "invalid target ID `{invalid}` must be rejected"
            );
        }
        assert_eq!(EmulatedDevice::from_target_id("  DS5  "), Some(EmulatedDevice::DualSense));
        assert_eq!(
            EmulatedDevice::from_target_id("  Xbox-Series "),
            Some(EmulatedDevice::XboxSeries)
        );
    }

    #[test]
    fn emulated_device_serde_rejects_switch_pro_and_accepts_deck_alias() {
        assert!(serde_json::from_str::<EmulatedDevice>("\"switch_pro\"").is_err());
        assert!(serde_json::from_str::<EmulatedDevice>("\"switch-pro\"").is_err());
        assert_eq!(
            serde_json::from_str::<EmulatedDevice>("\"steam_deck\"").expect("steam_deck alias"),
            EmulatedDevice::DeckUhid
        );
        assert_eq!(
            serde_json::from_str::<EmulatedDevice>("\"deck_uhid\"").expect("deck_uhid"),
            EmulatedDevice::DeckUhid
        );
    }

    #[test]
    fn gyro_config_clamped_normalizes_negative_zero_and_neg_infinity() {
        let cfg = GyroConfig {
            sensitivity: f32::NEG_INFINITY,
            deadzone_dps: -0.0,
            ..GyroConfig::default()
        }
        .clamped();
        assert_eq!(cfg.sensitivity, 1.0);
        assert_eq!(cfg.deadzone_dps, 0.0);
        assert!(cfg.deadzone_dps.is_sign_positive());
    }

    #[test]
    fn validation_rejects_control_chars_overlong_names_and_non_finite_gyro() {
        let mut p = EmulationProfile::for_device(EmulatedDevice::DeckUhid);
        p.name = "Bad\x00Name".into();
        p.gyro.sensitivity = f32::NAN;
        p.gyro.deadzone_dps = f32::INFINITY;
        let errs = p.validate().expect_err("expected validation errors");
        let codes: Vec<_> = errs.iter().map(|i| i.code).collect();
        assert!(codes.contains(&ValidationCode::InvalidName));
        assert!(codes.contains(&ValidationCode::InvalidGyroSensitivity));
        assert!(codes.contains(&ValidationCode::InvalidGyroDeadzone));

        let mut long_name = EmulationProfile::for_device(EmulatedDevice::DeckUhid);
        long_name.name = "a".repeat(65);
        let errs = long_name.validate().expect_err("overlong name must fail");
        assert!(errs.iter().any(|i| i.code == ValidationCode::InvalidName));
    }

    #[test]
    fn with_nintendo_face_swap_toggles_cleanly_without_clobbering_other_glyph_overrides() {
        let mut p = EmulationProfile::for_device(EmulatedDevice::DeckUhid);
        p.glyph_override = Some(GlyphSet::PlayStation);
        let toggled_off = p.with_nintendo_face_swap(false);
        assert_eq!(toggled_off.face_layout, FaceButtonLayout::XboxABXY);
        assert_eq!(toggled_off.glyph_override, Some(GlyphSet::PlayStation));

        let toggled_on = toggled_off.with_nintendo_face_swap(true);
        assert_eq!(toggled_on.face_layout, FaceButtonLayout::NintendoABXY);
        assert_eq!(toggled_on.glyph_override, Some(GlyphSet::Nintendo));

        let restored = toggled_on.with_nintendo_face_swap(false);
        assert_eq!(restored.face_layout, FaceButtonLayout::XboxABXY);
        assert_eq!(restored.glyph_override, None);
    }

    #[test]
    fn w53_target_preview_roundtrip_keeps_face_policy_and_canonical_prompts() {
        let faces = [FaceButton::South, FaceButton::East, FaceButton::West, FaceButton::North];
        let expected = [("South", "East"), ("East", "South"), ("West", "North"), ("North", "West")];
        for original in EmulatedDevice::ALL {
            for alternative in EmulatedDevice::ALL.into_iter().filter(|&target| target != original) {
                for swapped in [false, true] {
                    for glyph_override in [None, Some(GlyphSet::PlayStation), Some(GlyphSet::Nintendo)] {
                        let mut committed = EmulationProfile::for_device(original);
                        committed.name = "Synthetic mapping preview".into();
                        committed.gyro.mode = GyroRoutingMode::Mouse;
                        committed.rumble_enabled = false;
                        committed.face_layout = if swapped { FaceButtonLayout::NintendoABXY }
                            else { FaceButtonLayout::XboxABXY };
                        committed.glyph_override = glyph_override;
                        let encoded = serde_json::to_string(&committed).unwrap();
                        let before = committed.to_inputplumber_descriptor().unwrap();
                        let mut preview = committed.clone();

                        for target in [alternative, alternative, original, alternative, original] {
                            // A target-only review does not toggle, infer or
                            // regenerate the saved face convention or glyph override.
                            preview.target = target;
                            let desc = preview.to_inputplumber_descriptor().unwrap();
                            let labels = preview.effective_glyph_labels();
                            let expected_glyphs = glyph_override.unwrap_or(match target {
                                EmulatedDevice::DeckUhid => GlyphSet::SteamDeck,
                                EmulatedDevice::XboxSeries | EmulatedDevice::Xbox360 => GlyphSet::Xbox,
                                EmulatedDevice::DualSense => GlyphSet::PlayStation,
                            });
                            let names = match expected_glyphs {
                                GlyphSet::Xbox | GlyphSet::SteamDeck => ["A", "B", "X", "Y"],
                                GlyphSet::PlayStation => ["Cross", "Circle", "Square", "Triangle"],
                                GlyphSet::Nintendo => ["B", "A", "Y", "X"],
                            };
                            assert_eq!([labels.south, labels.east, labels.west, labels.north], names);
                            assert_eq!(desc.glyph_set, expected_glyphs.steam_input_key());
                            assert_eq!(desc.target_device, target.inputplumber_target_id());
                            assert_eq!((desc.usb_vendor_id, desc.usb_product_id), target.usb_vid_pid());
                            assert_eq!(desc.face_layout_swapped, swapped);
                            assert_eq!(preview.face_layout, committed.face_layout);
                            assert_eq!(preview.glyph_override, glyph_override);
                            assert_eq!(preview.gyro, committed.gyro);
                            assert_eq!(preview.rumble_enabled, committed.rumble_enabled);
                            assert_eq!(preview.enable_back_paddles, committed.enable_back_paddles);
                            assert_eq!(desc.button_mappings, before.button_mappings);
                            if swapped {
                                assert_eq!(desc.button_mappings.iter().map(|m| (m.source.as_str(), m.target.as_str())).collect::<Vec<_>>(),
                                    expected);
                                assert_eq!(faces.map(|face| preview.face_layout.remap_face(face)),
                                    [faces[1], faces[0], faces[3], faces[2]]);
                            } else {
                                assert!(desc.button_mappings.is_empty());
                                assert_eq!(faces.map(|face| preview.face_layout.remap_face(face)), faces);
                            }
                            let json = desc.to_pretty_json().unwrap();
                            assert_eq!(serde_json::from_str::<InputPlumberTargetDescriptor>(&json).unwrap(), desc);
                            assert_eq!(serde_json::to_string(&committed).unwrap(), encoded);
                        }
                        assert_eq!(preview, committed);
                        assert_eq!(preview.to_inputplumber_descriptor().unwrap(), before);
                    }
                }
            }
        }
    }

    #[test]
    fn w53_manual_physical_mapping_and_key_overrides_survive_target_preview_and_one_swap() {
        use super::super::sdl_mapping::{opened_button_rows, repair_sdl_mapping_line};
        use crate::{Control, LayoutDocument, Output};
        use FaceButton::{South, East, West, North};

        // Same synthetic physical pad, not derived from the emulated target.
        // Both button pairs are deliberately reversed in its actual SDL map.
        let source = "030000005e0400008e02000014010000,Synthetic pad,a:b1,b:b0,x:b3,y:b2,back:b6,guide:b8,start:b7,leftstick:b9,rightstick:b10,leftshoulder:b4,rightshoulder:b5,dpup:h0.1,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,leftx:a0,lefty:a1,rightx:a3,righty:a4,lefttrigger:a2,righttrigger:a5,platform:Linux,";
        let initial = opened_button_rows(source, |_| true);
        let face_rows = [("a", "b1"), ("b", "b0"), ("x", "b3"), ("y", "b2")];
        for (logical, physical) in face_rows {
            assert!(initial.iter().any(|(key, token)| *key == logical && token == physical));
        }
        let mut document = LayoutDocument::automatic();
        document.set_binding(Control::A, &Output::Key(0x4b)); // K
        document.set_binding(Control::B, &Output::Pad(Control::Y));
        document.set_binding(Control::X, &Output::MouseButton(3));
        document.set_binding(Control::Y, &Output::Pad(Control::LB));
        let original_vdf = document.write();
        let original_bindings = document.overrides().collect::<Vec<_>>();
        let physical_order = ["b0", "b1", "b2", "b3"];
        let initial_controls = [East, South, North, West];
        let expected_off = [Output::Pad(Control::Y), Output::Key(0x4b), Output::Pad(Control::LB), Output::MouseButton(3)];
        let expected_on = [Output::Key(0x4b), Output::Pad(Control::Y), Output::MouseButton(3), Output::Pad(Control::LB)];
        let logical_to_control = |face| match face {
            South => Control::A, East => Control::B, West => Control::X, North => Control::Y
        };
        let bit = |face| match face { South => 0x1000, East => 0x2000, West => 0x4000, North => 0x8000 };

        for origin in EmulatedDevice::ALL {
            for destination in EmulatedDevice::ALL.into_iter().filter(|&target| target != origin) {
                for swapped in [false, true] {
                    let mut preview = EmulationProfile::for_device(origin).with_nintendo_face_swap(swapped);
                    preview.gyro.mode = GyroRoutingMode::Mouse; // valid on every model
                    let first = preview.to_inputplumber_descriptor().unwrap();

                    for target in [destination, destination, origin] {
                        preview.target = target;
                        let desc = preview.to_inputplumber_descriptor().unwrap();
                        assert_eq!(desc.button_mappings, first.button_mappings);
                        assert_eq!(desc.face_layout_swapped, swapped);
                        let repaired = repair_sdl_mapping_line(source);
                        assert_eq!(repaired.as_ref(), source, "a healthy custom pad mapping may not be normalized");
                        let rows = opened_button_rows(repaired.as_ref(), |_| true);
                        assert_eq!(rows, initial);
                        let readback = LayoutDocument::parse(&document.write()).unwrap();
                        assert_eq!(readback.write(), original_vdf);
                        assert_eq!(readback.overrides().collect::<Vec<_>>(), original_bindings);
                        let map = readback.legacy_map();

                        for (i, token) in physical_order.iter().enumerate() {
                            let logical = rows.iter().find(|(_, binding)| binding.as_str() == *token).unwrap().0;
                            let input = match logical { "a" => South, "b" => East, "x" => West, "y" => North, _ => unreachable!() };
                            assert_eq!(input, initial_controls[i]);
                            let mapped = preview.face_layout.remap_face(input);
                            let mask = preview.face_layout.remap_xinput_mask(bit(input) | 0x0401);
                            assert_eq!(mask, bit(mapped) | 0x0401);
                            let current = map.0.get(&logical_to_control(mapped)).unwrap();
                            let expected = if swapped { &expected_on[i] } else { &expected_off[i] };
                            assert_eq!(current.as_slice(), std::slice::from_ref(expected),
                                "synthetic physical button {token} must pass through exactly one face permutation");
                        }
                    }
                    assert_eq!(preview.to_inputplumber_descriptor().unwrap(), first);
                    assert_eq!(document.write(), original_vdf);
                }
            }
        }
    }

    #[test]
    fn w53_face_mask_remapping_is_a_lossless_permutation_for_every_u16_mask() {
        for mask in 0..=u16::MAX {
            let expected = (mask & 0x0fff) | ((mask & 0x5000) << 1) | ((mask & 0xa000) >> 1);
            assert_eq!(FaceButtonLayout::XboxABXY.remap_xinput_mask(mask), mask);
            let once = FaceButtonLayout::NintendoABXY.remap_xinput_mask(mask);
            assert_eq!(once, expected);
            assert_eq!(once & 0x0fff, mask & 0x0fff);
            assert_eq!(once.count_ones(), mask.count_ones());
            assert_eq!(FaceButtonLayout::NintendoABXY.remap_xinput_mask(once), mask);
        }
    }

}
