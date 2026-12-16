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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmulatedDevice {
    Xbox360,
    DualSense,
    SwitchPro,
    SteamDeck,
}

impl EmulatedDevice {
    pub const ALL: [Self; 4] = [Self::Xbox360, Self::DualSense, Self::SwitchPro, Self::SteamDeck];

    pub fn label(self) -> &'static str {
        match self {
            Self::Xbox360 => "Xbox 360",
            Self::DualSense => "DualSense",
            Self::SwitchPro => "Nintendo Switch Pro",
            Self::SteamDeck => "Steam Deck",
        }
    }

    /// Canonical InputPlumber virtual target device identifier.
    pub fn inputplumber_target_id(self) -> &'static str {
        match self {
            Self::Xbox360 => "xb360",
            Self::DualSense => "ds5",
            Self::SwitchPro => "switch-pro",
            Self::SteamDeck => "deck-uhid",
        }
    }

    /// Standard USB `(vendor_id, product_id)` for the emulated virtual pad.
    pub fn usb_vid_pid(self) -> (u16, u16) {
        match self {
            Self::Xbox360 => (0x045e, 0x028e),
            Self::DualSense => (0x054c, 0x0ce6),
            Self::SwitchPro => (0x057e, 0x2009),
            Self::SteamDeck => (0x28de, 0x1205),
        }
    }

    /// Default Steam Input glyph set paired with this virtual target.
    pub fn default_glyph_set(self) -> GlyphSet {
        match self {
            Self::Xbox360 => GlyphSet::Xbox,
            Self::DualSense => GlyphSet::PlayStation,
            Self::SwitchPro => GlyphSet::Nintendo,
            Self::SteamDeck => GlyphSet::SteamDeck,
        }
    }

    /// Default physical-to-logical face-button layout for this target.
    pub fn default_face_layout(self) -> FaceButtonLayout {
        match self {
            Self::SwitchPro => FaceButtonLayout::NintendoABXY,
            Self::Xbox360 | Self::DualSense | Self::SteamDeck => FaceButtonLayout::XboxABXY,
        }
    }

    /// Whether the emulated virtual target exposes a native IMU/gyro sensor.
    pub fn supports_native_gyro(self) -> bool {
        match self {
            Self::Xbox360 => false,
            Self::DualSense | Self::SwitchPro | Self::SteamDeck => true,
        }
    }

    /// Whether the emulated virtual target exposes a touchpad.
    pub fn supports_touchpad(self) -> bool {
        matches!(self, Self::DualSense | Self::SteamDeck)
    }

    /// Whether the emulated virtual target exposes rear grip paddles (L4/R4/L5/R5).
    pub fn supports_back_paddles(self) -> bool {
        matches!(self, Self::SteamDeck)
    }

    /// Broad controller family used by Steam Input family toggles.
    pub fn controller_family(self) -> ControllerFamily {
        match self {
            Self::Xbox360 => ControllerFamily::Xbox,
            Self::DualSense => ControllerFamily::PlayStation,
            Self::SwitchPro => ControllerFamily::SwitchPro,
            Self::SteamDeck => ControllerFamily::Generic,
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
            self.deadzone_dps.clamp(Self::MIN_DEADZONE_DPS, Self::MAX_DEADZONE_DPS)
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
        Self::for_device(EmulatedDevice::Xbox360)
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
                mode: if target.supports_native_gyro() {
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
            usb_vendor_id,
            usb_product_id,
            glyph_set: self.effective_glyph_set().steam_input_key().to_owned(),
            face_layout_swapped: self.face_layout.is_swapped(),
            capabilities,
            gyro_routing: self.gyro.mode.descriptor_key().to_owned(),
            gyro_activation: self.gyro.activation.descriptor_key().to_owned(),
            gyro_sensitivity: self.gyro.sensitivity,
            gyro_deadzone_dps: self.gyro.deadzone_dps,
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
    fn emulated_devices_have_distinct_ids_vid_pids_and_defaults() {
        let mut ids = std::collections::HashSet::new();
        let mut vid_pids = std::collections::HashSet::new();
        for dev in EmulatedDevice::ALL {
            assert!(ids.insert(dev.inputplumber_target_id()));
            assert!(vid_pids.insert(dev.usb_vid_pid()));
            assert!(!dev.label().is_empty());
        }
        assert_eq!(EmulatedDevice::Xbox360.default_glyph_set(), GlyphSet::Xbox);
        assert_eq!(EmulatedDevice::DualSense.default_glyph_set(), GlyphSet::PlayStation);
        assert_eq!(EmulatedDevice::SwitchPro.default_glyph_set(), GlyphSet::Nintendo);
        assert_eq!(EmulatedDevice::SteamDeck.default_glyph_set(), GlyphSet::SteamDeck);

        assert!(!EmulatedDevice::Xbox360.supports_native_gyro());
        assert!(EmulatedDevice::DualSense.supports_native_gyro());
        assert!(EmulatedDevice::SwitchPro.supports_native_gyro());
        assert!(EmulatedDevice::SteamDeck.supports_native_gyro());
        assert!(EmulatedDevice::SteamDeck.supports_back_paddles());
        assert!(!EmulatedDevice::DualSense.supports_back_paddles());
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
    fn inputplumber_descriptor_generation_for_steam_deck_and_switch_pro() {
        let deck = EmulationProfile::for_device(EmulatedDevice::SteamDeck);
        let desc = deck.to_inputplumber_descriptor().expect("steam deck default should be valid");
        assert_eq!(desc.schema_version, InputPlumberTargetDescriptor::SCHEMA_VERSION);
        assert_eq!(desc.target_device, "deck-uhid");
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

        let mut switch_profile = EmulationProfile::for_device(EmulatedDevice::SwitchPro);
        switch_profile.gyro.mode = GyroRoutingMode::RightStick;
        switch_profile.gyro.activation = GyroActivation::LeftTrigger;
        let sw_desc = switch_profile.to_inputplumber_descriptor().expect("switch pro should be valid");
        assert_eq!(sw_desc.target_device, "switch-pro");
        assert_eq!(sw_desc.glyph_set, "nintendo");
        assert!(sw_desc.face_layout_swapped);
        assert_eq!(sw_desc.button_mappings.len(), 4);
        assert_eq!(sw_desc.gyro_routing, "right_stick");
        assert!(sw_desc.capabilities.contains(&"gyro_to_right_stick".to_owned()));
        assert!(sw_desc.warnings.is_empty());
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
}
