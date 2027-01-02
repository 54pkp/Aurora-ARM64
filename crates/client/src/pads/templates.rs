//! Steam Deck Game Mode built-in controller templates and per-game local layout
//! snapshots.
//!
//! Design invariants:
//! - All 7 built-in templates provide complete `en` and `zh-CN` names,
//!   descriptions, and structured input bindings.
//! - Per-game template selections and customizations (`GameControllerLayout`)
//!   are stored strictly in Aurora's own local metadata directory
//!   (`controller_layouts.json`), never mutating Steam's `.vdf` files or
//!   `userdata` directories.
//! - In the legacy app-only store, unknown or missing identifiers fall back to
//!   [`ControllerTemplateId::GamepadWithJoystickTrackpad`], while structurally
//!   corrupt or out-of-range JSON payloads are rejected cleanly. Scoped
//!   personal previews require an explicit canonical template identity.

use super::emulation::EmulatedDevice;
use super::reorder::PaddleAction;
use model::AppId;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCHEMA_VERSION: u32 = 1;
pub const LAYOUTS_FILENAME: &str = "controller_layouts.json";
pub const MAX_LAYOUT_JSON_BYTES: usize = 512 * 1024;
pub const MAX_CUSTOM_BINDINGS: usize = 64;
pub const MAX_CUSTOM_NAME_CHARS: usize = 128;
pub const MIN_SENSITIVITY_PERCENT: u16 = 10;
pub const MAX_SENSITIVITY_PERCENT: u16 = 400;

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

fn is_zh_locale(locale: &str) -> bool {
    let lower = locale.trim().to_ascii_lowercase();
    lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_")
}

/// Steam Deck Game Mode built-in controller templates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControllerTemplateId {
    #[default]
    GamepadWithJoystickTrackpad,
    GamepadWithMouseTrackpad,
    GamepadWithCameraControls,
    KeyboardWasdAndMouse,
    WebBrowser,
    NintendoFaceLayout,
    OfficialGameDefault,
}

impl ControllerTemplateId {
    pub const ALL: [Self; 7] = [
        Self::GamepadWithJoystickTrackpad,
        Self::GamepadWithMouseTrackpad,
        Self::GamepadWithCameraControls,
        Self::KeyboardWasdAndMouse,
        Self::WebBrowser,
        Self::NintendoFaceLayout,
        Self::OfficialGameDefault,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GamepadWithJoystickTrackpad => "gamepad_with_joystick_trackpad",
            Self::GamepadWithMouseTrackpad => "gamepad_with_mouse_trackpad",
            Self::GamepadWithCameraControls => "gamepad_with_camera_controls",
            Self::KeyboardWasdAndMouse => "keyboard_wasd_and_mouse",
            Self::WebBrowser => "web_browser",
            Self::NintendoFaceLayout => "nintendo_face_layout",
            Self::OfficialGameDefault => "official_game_default",
        }
    }

    /// Parse a template identifier from either its canonical `snake_case` name
    /// or its Rust `PascalCase` variant name.
    pub fn parse_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gamepad_with_joystick_trackpad" | "gamepadwithjoysticktrackpad" => {
                Some(Self::GamepadWithJoystickTrackpad)
            }
            "gamepad_with_mouse_trackpad" | "gamepadwithmousetrackpad" => {
                Some(Self::GamepadWithMouseTrackpad)
            }
            "gamepad_with_camera_controls" | "gamepadwithcameracontrols" => {
                Some(Self::GamepadWithCameraControls)
            }
            "keyboard_wasd_and_mouse" | "keyboardwasdandmouse" => Some(Self::KeyboardWasdAndMouse),
            "web_browser" | "webbrowser" => Some(Self::WebBrowser),
            "nintendo_face_layout" | "nintendofacelayout" => Some(Self::NintendoFaceLayout),
            "official_game_default" | "officialgamedefault" => Some(Self::OfficialGameDefault),
            _ => None,
        }
    }

    /// Parse a template identifier, safely falling back to
    /// [`Self::GamepadWithJoystickTrackpad`] when the input is empty or unknown.
    pub fn from_id_or_default(raw: &str) -> Self {
        Self::parse_id(raw).unwrap_or(Self::GamepadWithJoystickTrackpad)
    }

    pub const fn name_en(self) -> &'static str {
        match self {
            Self::GamepadWithJoystickTrackpad => "Gamepad With Joystick Trackpad",
            Self::GamepadWithMouseTrackpad => "Gamepad With Mouse Trackpad",
            Self::GamepadWithCameraControls => "Gamepad With Camera Controls",
            Self::KeyboardWasdAndMouse => "Keyboard (WASD) and Mouse",
            Self::WebBrowser => "Web Browser",
            Self::NintendoFaceLayout => "Nintendo Face Layout",
            Self::OfficialGameDefault => "Official Game Default",
        }
    }

    pub const fn name_zh_cn(self) -> &'static str {
        match self {
            Self::GamepadWithJoystickTrackpad => "带有摇杆触控板的游戏手柄",
            Self::GamepadWithMouseTrackpad => "带有鼠标触控板的游戏手柄",
            Self::GamepadWithCameraControls => "带有视角控制的游戏手柄",
            Self::KeyboardWasdAndMouse => "键盘（WASD）与鼠标",
            Self::WebBrowser => "网页浏览器",
            Self::NintendoFaceLayout => "任天堂按键布局",
            Self::OfficialGameDefault => "游戏官方默认布局",
        }
    }

    pub fn name(self, locale: &str) -> &'static str {
        if is_zh_locale(locale) {
            self.name_zh_cn()
        } else {
            self.name_en()
        }
    }

    pub const fn description_en(self) -> &'static str {
        match self {
            Self::GamepadWithJoystickTrackpad => {
                "Standard dual-stick gamepad layout with the right trackpad acting as a virtual right joystick for camera control."
            }
            Self::GamepadWithMouseTrackpad => {
                "Standard gamepad controls paired with a high-precision mouse trackpad and gyro fine aim for shooters and cursor-driven games."
            }
            Self::GamepadWithCameraControls => {
                "Gamepad layout tuned for third-person and action games with right-stick and trackpad camera look plus gyro fine aim."
            }
            Self::KeyboardWasdAndMouse => {
                "Maps the left stick to WASD movement, the right trackpad and stick to mouse look, and triggers to mouse clicks for PC-first games."
            }
            Self::WebBrowser => {
                "Cursor navigation, smooth scrolling, and quick page shortcuts for browsing web pages and launcher overlays."
            }
            Self::NintendoFaceLayout => {
                "Standard gamepad layout with A/B and X/Y face buttons swapped to match Nintendo Switch Pro and handheld button labels."
            }
            Self::OfficialGameDefault => {
                "Defers to the game's native or developer-recommended controller bindings without applying Aurora template overrides."
            }
        }
    }

    pub const fn description_zh_cn(self) -> &'static str {
        match self {
            Self::GamepadWithJoystickTrackpad => {
                "标准双摇杆手柄布局，右侧触控板模拟右摇杆用于视角控制。"
            }
            Self::GamepadWithMouseTrackpad => {
                "标准手柄按键搭配高精度鼠标触控板与陀螺仪微调，适合射击及需要指针操作的游戏。"
            }
            Self::GamepadWithCameraControls => {
                "面向第三人称与动作游戏优化的手柄布局，结合右摇杆与触控板视角控制及陀螺仪微调。"
            }
            Self::KeyboardWasdAndMouse => {
                "将左摇杆映射为 WASD 移动、右触控板与右摇杆映射为鼠标视角、扳机映射为鼠标点击，适配键鼠优先的 PC 游戏。"
            }
            Self::WebBrowser => {
                "提供指针导航、平滑滚轮与常用翻页快捷键，适合浏览网页与启动器内置界面。"
            }
            Self::NintendoFaceLayout => {
                "标准手柄布局，并互换 A/B 与 X/Y 面板按键，以匹配任天堂 Switch Pro 与掌机按键习惯。"
            }
            Self::OfficialGameDefault => {
                "遵循游戏原生或开发者推荐的默认手柄映射，不施加 Aurora 模板覆盖。"
            }
        }
    }

    pub fn description(self, locale: &str) -> &'static str {
        if is_zh_locale(locale) {
            self.description_zh_cn()
        } else {
            self.description_en()
        }
    }

    /// Build the full built-in template definition including structured input bindings.
    pub fn template(self) -> ControllerTemplate {
        let bindings = match self {
            Self::GamepadWithJoystickTrackpad => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove),
                InputBinding::simple(InputSource::RightStick, BindingMode::JoystickCamera),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::DirectionalPad),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::JoystickCamera,
                    Some("right_stick_click"),
                    Some(100),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::DirectionalPad),
                InputBinding::simple(InputSource::FaceButtons, BindingMode::StandardFaceButtons),
                InputBinding::simple(InputSource::Bumpers, BindingMode::ShoulderButtons),
                InputBinding::simple(InputSource::Triggers, BindingMode::AnalogTriggers),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GripModifiers),
                InputBinding::simple(InputSource::Gyro, BindingMode::Disabled),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::GamepadWithMouseTrackpad => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove),
                InputBinding::simple(InputSource::RightStick, BindingMode::JoystickCamera),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::ScrollWheel),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::AsMouse,
                    Some("mouse_left"),
                    Some(120),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::DirectionalPad),
                InputBinding::simple(InputSource::FaceButtons, BindingMode::StandardFaceButtons),
                InputBinding::simple(InputSource::Bumpers, BindingMode::ShoulderButtons),
                InputBinding::simple(InputSource::Triggers, BindingMode::AnalogTriggers),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GripModifiers),
                InputBinding::new(InputSource::Gyro, BindingMode::GyroAsMouse, None, Some(100)),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::GamepadWithCameraControls => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove),
                InputBinding::new(
                    InputSource::RightStick,
                    BindingMode::JoystickCamera,
                    Some("camera_reset"),
                    Some(110),
                ),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::DirectionalPad),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::JoystickCamera,
                    Some("camera_reset"),
                    Some(115),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::DirectionalPad),
                InputBinding::simple(InputSource::FaceButtons, BindingMode::StandardFaceButtons),
                InputBinding::simple(InputSource::Bumpers, BindingMode::ShoulderButtons),
                InputBinding::simple(InputSource::Triggers, BindingMode::AnalogTriggers),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GripModifiers),
                InputBinding::new(InputSource::Gyro, BindingMode::GyroAsJoystick, None, Some(90)),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::KeyboardWasdAndMouse => vec![
                InputBinding::new(
                    InputSource::LeftStick,
                    BindingMode::WasdKeys,
                    Some("left_shift"),
                    None,
                ),
                InputBinding::new(InputSource::RightStick, BindingMode::AsMouse, None, Some(100)),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::ScrollWheel),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::AsMouse,
                    Some("mouse_left"),
                    Some(125),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::ArrowKeys),
                InputBinding::new(
                    InputSource::FaceButtons,
                    BindingMode::KeyboardActions,
                    Some("space_enter_esc_tab"),
                    None,
                ),
                InputBinding::simple(InputSource::Bumpers, BindingMode::MouseClicks),
                InputBinding::simple(InputSource::Triggers, BindingMode::MouseClicks),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GripModifiers),
                InputBinding::simple(InputSource::Gyro, BindingMode::Disabled),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::WebBrowser => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::ScrollWheel),
                InputBinding::new(InputSource::RightStick, BindingMode::AsMouse, None, Some(95)),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::ScrollWheel),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::AsMouse,
                    Some("mouse_left"),
                    Some(110),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::ArrowKeys),
                InputBinding::new(
                    InputSource::FaceButtons,
                    BindingMode::BrowserShortcuts,
                    Some("enter_back_tab_refresh"),
                    None,
                ),
                InputBinding::simple(InputSource::Bumpers, BindingMode::BrowserNavigation),
                InputBinding::simple(InputSource::Triggers, BindingMode::MouseClicks),
                InputBinding::simple(InputSource::BackGrip, BindingMode::Disabled),
                InputBinding::simple(InputSource::Gyro, BindingMode::Disabled),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::NintendoFaceLayout => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::JoystickMove),
                InputBinding::simple(InputSource::RightStick, BindingMode::JoystickCamera),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::DirectionalPad),
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::JoystickCamera,
                    Some("right_stick_click"),
                    Some(100),
                ),
                InputBinding::simple(InputSource::Dpad, BindingMode::DirectionalPad),
                InputBinding::simple(
                    InputSource::FaceButtons,
                    BindingMode::NintendoSwappedFaceButtons,
                ),
                InputBinding::simple(InputSource::Bumpers, BindingMode::ShoulderButtons),
                InputBinding::simple(InputSource::Triggers, BindingMode::AnalogTriggers),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GripModifiers),
                InputBinding::simple(InputSource::Gyro, BindingMode::Disabled),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
            Self::OfficialGameDefault => vec![
                InputBinding::simple(InputSource::LeftStick, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::RightStick, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::LeftTrackpad, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::RightTrackpad, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::Dpad, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::FaceButtons, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::Bumpers, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::Triggers, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::BackGrip, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::Gyro, BindingMode::GameNativeDefault),
                InputBinding::simple(InputSource::MenuButtons, BindingMode::SystemMenu),
            ],
        };

        ControllerTemplate {
            id: self,
            name_en: self.name_en(),
            name_zh_cn: self.name_zh_cn(),
            description_en: self.description_en(),
            description_zh_cn: self.description_zh_cn(),
            nintendo_face_swap: matches!(self, Self::NintendoFaceLayout),
            gyro_enabled: matches!(
                self,
                Self::GamepadWithMouseTrackpad | Self::GamepadWithCameraControls
            ),
            bindings,
        }
    }
}

/// Return all 7 built-in Steam Game Mode controller templates in canonical UI order.
pub fn builtin_templates() -> Vec<ControllerTemplate> {
    ControllerTemplateId::ALL.into_iter().map(ControllerTemplateId::template).collect()
}

/// Physical controller input groups modeled by Game Mode templates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputSource {
    LeftStick,
    RightStick,
    LeftTrackpad,
    RightTrackpad,
    Dpad,
    FaceButtons,
    Bumpers,
    Triggers,
    BackGrip,
    Gyro,
    MenuButtons,
}

impl InputSource {
    pub const ALL: [Self; 11] = [
        Self::LeftStick,
        Self::RightStick,
        Self::LeftTrackpad,
        Self::RightTrackpad,
        Self::Dpad,
        Self::FaceButtons,
        Self::Bumpers,
        Self::Triggers,
        Self::BackGrip,
        Self::Gyro,
        Self::MenuButtons,
    ];

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::LeftStick => "Left Stick",
            Self::RightStick => "Right Stick",
            Self::LeftTrackpad => "Left Trackpad",
            Self::RightTrackpad => "Right Trackpad",
            Self::Dpad => "D-Pad",
            Self::FaceButtons => "Face Buttons",
            Self::Bumpers => "Bumpers (L1/R1)",
            Self::Triggers => "Triggers (L2/R2)",
            Self::BackGrip => "Back Grip Buttons",
            Self::Gyro => "Gyroscope",
            Self::MenuButtons => "Menu & View Buttons",
        }
    }

    pub const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::LeftStick => "左摇杆",
            Self::RightStick => "右摇杆",
            Self::LeftTrackpad => "左触控板",
            Self::RightTrackpad => "右触控板",
            Self::Dpad => "十字键",
            Self::FaceButtons => "面板按键",
            Self::Bumpers => "肩键（L1/R1）",
            Self::Triggers => "扳机键（L2/R2）",
            Self::BackGrip => "背键",
            Self::Gyro => "陀螺仪",
            Self::MenuButtons => "菜单与视图键",
        }
    }

    pub fn label(self, locale: &str) -> &'static str {
        if is_zh_locale(locale) {
            self.label_zh_cn()
        } else {
            self.label_en()
        }
    }
}

/// Logical behavior assigned to an [`InputSource`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingMode {
    JoystickMove,
    JoystickCamera,
    AsMouse,
    DirectionalPad,
    WasdKeys,
    ArrowKeys,
    StandardFaceButtons,
    NintendoSwappedFaceButtons,
    KeyboardActions,
    BrowserShortcuts,
    BrowserNavigation,
    MouseClicks,
    ScrollWheel,
    AnalogTriggers,
    ShoulderButtons,
    GripModifiers,
    GyroAsMouse,
    GyroAsJoystick,
    SystemMenu,
    GameNativeDefault,
    Disabled,
}

/// One structured binding rule within a controller template or per-game override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputBinding {
    pub source: InputSource,
    pub mode: BindingMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitivity_percent: Option<u16>,
}

impl InputBinding {
    pub fn simple(source: InputSource, mode: BindingMode) -> Self {
        Self {
            source,
            mode,
            click_action: None,
            sensitivity_percent: None,
        }
    }

    pub fn new(
        source: InputSource,
        mode: BindingMode,
        click_action: Option<&str>,
        sensitivity_percent: Option<u16>,
    ) -> Self {
        Self {
            source,
            mode,
            click_action: click_action.map(str::to_owned),
            sensitivity_percent: sensitivity_percent.map(clamp_sensitivity),
        }
    }
}

/// Complete descriptor of a built-in Game Mode controller template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerTemplate {
    pub id: ControllerTemplateId,
    pub name_en: &'static str,
    pub name_zh_cn: &'static str,
    pub description_en: &'static str,
    pub description_zh_cn: &'static str,
    pub nintendo_face_swap: bool,
    pub gyro_enabled: bool,
    pub bindings: Vec<InputBinding>,
}

impl ControllerTemplate {
    pub fn name(&self, locale: &str) -> &'static str {
        if is_zh_locale(locale) {
            self.name_zh_cn
        } else {
            self.name_en
        }
    }

    pub fn description(&self, locale: &str) -> &'static str {
        if is_zh_locale(locale) {
            self.description_zh_cn
        } else {
            self.description_en
        }
    }

    pub fn binding_for(&self, source: InputSource) -> Option<&InputBinding> {
        self.bindings.iter().find(|binding| binding.source == source)
    }

    /// Validate structural template invariants (non-empty localized metadata,
    /// unique input sources, and in-range sensitivity percentages).
    pub fn is_valid(&self) -> bool {
        if self.name_en.trim().is_empty()
            || self.name_zh_cn.trim().is_empty()
            || self.description_en.trim().is_empty()
            || self.description_zh_cn.trim().is_empty()
        {
            return false;
        }
        let mut seen = std::collections::BTreeSet::new();
        for binding in &self.bindings {
            if !seen.insert(binding.source) {
                return false;
            }
            if let Some(sens) = binding.sensitivity_percent
                && !(MIN_SENSITIVITY_PERCENT..=MAX_SENSITIVITY_PERCENT).contains(&sens)
            {
                return false;
            }
        }
        seen.len() == InputSource::ALL.len()
    }
}

fn clamp_sensitivity(value: u16) -> u16 {
    value.clamp(MIN_SENSITIVITY_PERCENT, MAX_SENSITIVITY_PERCENT)
}

fn validate_sensitivity(field: &'static str, value: Option<u16>) -> Result<(), LayoutIoError> {
    if let Some(v) = value
        && !(MIN_SENSITIVITY_PERCENT..=MAX_SENSITIVITY_PERCENT).contains(&v)
    {
        return Err(LayoutIoError::InvalidSensitivity { field, value: v });
    }
    Ok(())
}

fn sanitize_optional_label(raw: Option<String>) -> Option<String> {
    raw.and_then(|text| {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        let cleaned: String = filtered.trim().chars().take(MAX_CUSTOM_NAME_CHARS).collect();
        let cleaned = cleaned.trim_end().to_owned();
        (!cleaned.is_empty()).then_some(cleaned)
    })
}

fn deserialize_template_id_with_fallback<'de, D>(
    deserializer: D,
) -> Result<ControllerTemplateId, D::Error>
where
    D: Deserializer<'de>,
{
    struct TemplateIdVisitor;

    impl<'de> Visitor<'de> for TemplateIdVisitor {
        type Value = ControllerTemplateId;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a controller template identifier string or null")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(ControllerTemplateId::GamepadWithJoystickTrackpad)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(ControllerTemplateId::GamepadWithJoystickTrackpad)
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(ControllerTemplateId::from_id_or_default(value))
        }
    }

    deserializer.deserialize_any(TemplateIdVisitor)
}

/// Errors returned during controller layout validation, JSON import/export, or local I/O.
#[derive(Debug, thiserror::Error)]
pub enum LayoutIoError {
    #[error("controller layout payload too large ({size} bytes, max {max} bytes)")]
    PayloadTooLarge { size: usize, max: usize },
    #[error("invalid controller layout JSON: {0}")]
    InvalidJson(String),
    #[error("unsupported controller layout schema version {found} (max supported: {max_supported})")]
    UnsupportedSchemaVersion { found: u32, max_supported: u32 },
    #[error("controller layout requires a non-zero app_id")]
    InvalidAppId,
    #[error("too many binding overrides ({count}, max {max})")]
    TooManyOverrides { count: usize, max: usize },
    #[error("binding override source mismatch: key is {key:?} but binding specifies {binding_source:?}")]
    MismatchedOverrideSource {
        key: InputSource,
        binding_source: InputSource,
    },
    #[error("sensitivity for `{field}` out of range ({value}, expected 10..=400)")]
    InvalidSensitivity { field: &'static str, value: u16 },
    #[error("map key app_id {key} does not match embedded layout app_id {embedded}")]
    MismatchedAppId { key: AppId, embedded: AppId },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Local, descriptive four-grip snapshot, keyed by the labels on the handheld.
/// Absence is different from explicitly recording four unbound buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BackPaddleSnapshot {
    pub l4: PaddleAction,
    pub r4: PaddleAction,
    pub l5: PaddleAction,
    pub r5: PaddleAction,
}

impl<'de> Deserialize<'de> for BackPaddleSnapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Require a named map, not an ordered array; never accept duplicate or
        // partial bindings. Reuse the closed gamepad action vocabulary as-is.
        #[derive(Deserialize)]
        #[serde(field_identifier, rename_all = "lowercase")]
        enum Grip { L4, R4, L5, R5 }

        struct Grips;
        impl<'de> Visitor<'de> for Grips {
            type Value = BackPaddleSnapshot;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map with exactly l4, r4, l5 and r5")
            }

            fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let (mut l4, mut r4, mut l5, mut r5) = (None, None, None, None);
                while let Some(grip) = map.next_key::<Grip>()? {
                    let (slot, name) = match grip {
                        Grip::L4 => (&mut l4, "l4"),
                        Grip::R4 => (&mut r4, "r4"),
                        Grip::L5 => (&mut l5, "l5"),
                        Grip::R5 => (&mut r5, "r5"),
                    };
                    if slot.is_some() {
                        return Err(de::Error::duplicate_field(name));
                    }
                    let raw: String = map.next_value()?;
                    *slot = Some(PaddleAction::deserialize(
                        de::value::StringDeserializer::<M::Error>::new(raw),
                    )?);
                }
                Ok(BackPaddleSnapshot {
                    l4: l4.ok_or_else(|| <M::Error as de::Error>::missing_field("l4"))?,
                    r4: r4.ok_or_else(|| <M::Error as de::Error>::missing_field("r4"))?,
                    l5: l5.ok_or_else(|| <M::Error as de::Error>::missing_field("l5"))?,
                    r5: r5.ok_or_else(|| <M::Error as de::Error>::missing_field("r5"))?,
                })
            }
        }

        deserializer.deserialize_map(Grips)
    }
}

/// Per-game controller template selection and customization snapshot.
///
/// Stored strictly in Aurora's local metadata (`controller_layouts.json`) so
/// Steam's own `.vdf` controller configurations are never mutated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameControllerLayout {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub app_id: AppId,
    /// Selected built-in template. Unknown or missing template strings safely
    /// fall back to [`ControllerTemplateId::GamepadWithJoystickTrackpad`].
    #[serde(default, deserialize_with = "deserialize_template_id_with_fallback")]
    pub template_id: ControllerTemplateId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binding_overrides: BTreeMap<InputSource, InputBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nintendo_face_swap: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gyro_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gyro_sensitivity_percent: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trackpad_sensitivity_percent: Option<u16>,
    /// Local snapshot only; never applied to the live device or Steam's VDF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_paddles: Option<BackPaddleSnapshot>,
}

impl GameControllerLayout {
    pub fn for_app(app_id: AppId, template_id: ControllerTemplateId) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            app_id,
            template_id,
            custom_name: None,
            binding_overrides: BTreeMap::new(),
            nintendo_face_swap: None,
            gyro_enabled: None,
            gyro_sensitivity_percent: None,
            trackpad_sensitivity_percent: None,
            back_paddles: None,
        }
    }

    /// Describe a catalog preset for the verified device scope of a personal
    /// snapshot. A generic source VDF, a display name or a configured preference
    /// is not evidence of the selected target's rear-grip capabilities.
    pub fn for_personal_template(scope: &PersonalScope, template_id: ControllerTemplateId) -> Self {
        let mut layout = Self::for_app(scope.app, template_id);
        let target_has_grips = scope.valid()
            && scope.device.backend != "XInput"
            && EmulatedDevice::ARMADA_IP_TARGETS.iter().any(|target| {
                target.supports_back_paddles()
                    && target.usb_vid_pid() == (scope.device.vendor, scope.device.product)
            });
        if target_has_grips {
            use ControllerTemplateId::*;
            use PaddleAction::{A, B, L3, R3, X, Y};
            layout.back_paddles = match template_id {
                GamepadWithJoystickTrackpad | GamepadWithMouseTrackpad =>
                    Some(BackPaddleSnapshot { l4: X, r4: A, l5: Y, r5: B }),
                GamepadWithCameraControls =>
                    Some(BackPaddleSnapshot { l4: L3, r4: R3, l5: X, r5: A }),
                NintendoFaceLayout =>
                    Some(BackPaddleSnapshot { l4: Y, r4: B, l5: X, r5: A }),
                // No invented gamepad outputs for keyboard/browser/native policies.
                KeyboardWasdAndMouse | WebBrowser | OfficialGameDefault => None,
            };
        }
        layout
    }

    /// Validate structural invariants for export/import.
    pub fn validate(&self) -> Result<(), LayoutIoError> {
        if self.schema_version == 0 || self.schema_version > SCHEMA_VERSION {
            return Err(LayoutIoError::UnsupportedSchemaVersion {
                found: self.schema_version,
                max_supported: SCHEMA_VERSION,
            });
        }
        if self.app_id == 0 {
            return Err(LayoutIoError::InvalidAppId);
        }
        if self.binding_overrides.len() > MAX_CUSTOM_BINDINGS {
            return Err(LayoutIoError::TooManyOverrides {
                count: self.binding_overrides.len(),
                max: MAX_CUSTOM_BINDINGS,
            });
        }
        for (key, binding) in &self.binding_overrides {
            if binding.source != *key {
                return Err(LayoutIoError::MismatchedOverrideSource {
                    key: *key,
                    binding_source: binding.source,
                });
            }
            validate_sensitivity("binding.sensitivity_percent", binding.sensitivity_percent)?;
        }
        validate_sensitivity("gyro_sensitivity_percent", self.gyro_sensitivity_percent)?;
        validate_sensitivity("trackpad_sensitivity_percent", self.trackpad_sensitivity_percent)?;
        Ok(())
    }

    /// Normalize user-editable text fields and clamp sensitivity values in place.
    pub fn sanitize(&mut self) {
        self.schema_version = SCHEMA_VERSION;
        self.custom_name = sanitize_optional_label(self.custom_name.take());
        self.gyro_sensitivity_percent = self.gyro_sensitivity_percent.map(clamp_sensitivity);
        self.trackpad_sensitivity_percent =
            self.trackpad_sensitivity_percent.map(clamp_sensitivity);
        self.binding_overrides.retain(|key, binding| binding.source == *key);
        for binding in self.binding_overrides.values_mut() {
            binding.click_action = sanitize_optional_label(binding.click_action.take());
            binding.sensitivity_percent = binding.sensitivity_percent.map(clamp_sensitivity);
        }
    }

    /// Set or replace a per-source binding override on this game's layout.
    pub fn set_binding_override(&mut self, mut binding: InputBinding) {
        binding.click_action = sanitize_optional_label(binding.click_action.take());
        binding.sensitivity_percent = binding.sensitivity_percent.map(clamp_sensitivity);
        self.binding_overrides.insert(binding.source, binding);
    }

    /// Clear a per-source override so the base template binding takes effect again.
    pub fn clear_binding_override(&mut self, source: InputSource) -> bool {
        self.binding_overrides.remove(&source).is_some()
    }

    /// Clear all per-game customizations while keeping `app_id` and `template_id`.
    pub fn reset_customizations(&mut self) {
        self.custom_name = None;
        self.binding_overrides.clear();
        self.nintendo_face_swap = None;
        self.gyro_enabled = None;
        self.gyro_sensitivity_percent = None;
        self.trackpad_sensitivity_percent = None;
        self.back_paddles = None;
    }

    /// Resolve effective bindings by merging `binding_overrides` onto the selected built-in template.
    pub fn effective_bindings(&self) -> Vec<InputBinding> {
        let mut resolved = self.template_id.template().bindings;
        for (source, override_binding) in &self.binding_overrides {
            if let Some(existing) = resolved.iter_mut().find(|b| b.source == *source) {
                *existing = override_binding.clone();
            } else {
                resolved.push(override_binding.clone());
            }
        }
        resolved
    }

    pub fn effective_nintendo_face_swap(&self) -> bool {
        self.nintendo_face_swap
            .unwrap_or_else(|| self.template_id.template().nintendo_face_swap)
    }

    pub fn effective_gyro_enabled(&self) -> bool {
        self.gyro_enabled.unwrap_or_else(|| self.template_id.template().gyro_enabled)
    }

    /// Export this game's layout snapshot to validated pretty-printed JSON.
    pub fn export_json(&self) -> Result<String, LayoutIoError> {
        self.validate()?;
        let mut clean = self.clone();
        clean.sanitize();
        serde_json::to_string_pretty(&clean)
            .map_err(|err| LayoutIoError::InvalidJson(err.to_string()))
    }

    /// Import and validate a single-game layout snapshot from JSON.
    ///
    /// Unknown or missing `template_id` strings safely fall back to
    /// [`ControllerTemplateId::GamepadWithJoystickTrackpad`]. Corrupt JSON,
    /// invalid schema versions, `app_id == 0`, mismatched override keys, or
    /// out-of-range sensitivities are rejected.
    pub fn import_json(raw: &str) -> Result<Self, LayoutIoError> {
        if raw.len() > MAX_LAYOUT_JSON_BYTES {
            return Err(LayoutIoError::PayloadTooLarge {
                size: raw.len(),
                max: MAX_LAYOUT_JSON_BYTES,
            });
        }
        let mut layout: Self = serde_json::from_str(raw)
            .map_err(|err| LayoutIoError::InvalidJson(err.to_string()))?;
        layout.validate()?;
        layout.sanitize();
        Ok(layout)
    }

    /// Import a layout JSON snapshot and bind it to `target_app_id`.
    pub fn import_json_for_app(raw: &str, target_app_id: AppId) -> Result<Self, LayoutIoError> {
        if target_app_id == 0 {
            return Err(LayoutIoError::InvalidAppId);
        }
        let mut layout = Self::import_json(raw)?;
        layout.app_id = target_app_id;
        Ok(layout)
    }
}

/// Local metadata store mapping each `AppId` to its isolated [`GameControllerLayout`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameControllerLayoutStore {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub games: BTreeMap<AppId, GameControllerLayout>,
}

impl Default for GameControllerLayoutStore {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            games: BTreeMap::new(),
        }
    }
}

impl GameControllerLayoutStore {
    /// Return the stored layout for `app_id`, or a fresh default layout using
    /// [`ControllerTemplateId::GamepadWithJoystickTrackpad`].
    pub fn layout_for(&self, app_id: AppId) -> GameControllerLayout {
        if app_id != 0
            && let Some(existing) = self.games.get(&app_id)
        {
            return existing.clone();
        }
        GameControllerLayout::for_app(app_id, ControllerTemplateId::GamepadWithJoystickTrackpad)
    }

    pub fn get(&self, app_id: AppId) -> Option<&GameControllerLayout> {
        (app_id != 0).then(|| self.games.get(&app_id)).flatten()
    }

    /// Insert or replace the layout for `layout.app_id`, isolated from all other games.
    pub fn set_layout(&mut self, mut layout: GameControllerLayout) -> Result<(), LayoutIoError> {
        layout.validate()?;
        layout.sanitize();
        self.games.insert(layout.app_id, layout);
        Ok(())
    }

    /// Select a built-in template for `app_id`, resetting any previous template's
    /// binding overrides so only the new template applies for this game.
    pub fn select_template(
        &mut self,
        app_id: AppId,
        template_id: ControllerTemplateId,
    ) -> Result<&GameControllerLayout, LayoutIoError> {
        if app_id == 0 {
            return Err(LayoutIoError::InvalidAppId);
        }
        let layout = GameControllerLayout::for_app(app_id, template_id);
        self.games.insert(app_id, layout);
        Ok(self.games.get(&app_id).expect("just inserted"))
    }

    /// Apply a per-source binding override strictly to `app_id`.
    pub fn set_binding_override(
        &mut self,
        app_id: AppId,
        binding: InputBinding,
    ) -> Result<(), LayoutIoError> {
        if app_id == 0 {
            return Err(LayoutIoError::InvalidAppId);
        }
        validate_sensitivity("binding.sensitivity_percent", binding.sensitivity_percent)?;
        let entry = self.games.entry(app_id).or_insert_with(|| {
            GameControllerLayout::for_app(app_id, ControllerTemplateId::GamepadWithJoystickTrackpad)
        });
        entry.set_binding_override(binding);
        Ok(())
    }

    /// Remove a per-source binding override for `app_id`.
    pub fn clear_binding_override(&mut self, app_id: AppId, source: InputSource) -> bool {
        self.games
            .get_mut(&app_id)
            .is_some_and(|layout| layout.clear_binding_override(source))
    }

    /// Remove all saved template metadata for `app_id`, reverting it to the default template.
    pub fn remove_layout(&mut self, app_id: AppId) -> Option<GameControllerLayout> {
        self.games.remove(&app_id)
    }

    pub fn validate(&self) -> Result<(), LayoutIoError> {
        if self.schema_version == 0 || self.schema_version > SCHEMA_VERSION {
            return Err(LayoutIoError::UnsupportedSchemaVersion {
                found: self.schema_version,
                max_supported: SCHEMA_VERSION,
            });
        }
        for (key, layout) in &self.games {
            if *key == 0 {
                return Err(LayoutIoError::InvalidAppId);
            }
            if layout.app_id != *key {
                return Err(LayoutIoError::MismatchedAppId {
                    key: *key,
                    embedded: layout.app_id,
                });
            }
            layout.validate()?;
        }
        Ok(())
    }

    pub fn sanitize(&mut self) {
        self.schema_version = SCHEMA_VERSION;
        self.games.retain(|app_id, layout| *app_id != 0 && layout.app_id == *app_id);
        for layout in self.games.values_mut() {
            layout.sanitize();
        }
    }

    pub fn export_json(&self) -> Result<String, LayoutIoError> {
        self.validate()?;
        let mut clean = self.clone();
        clean.sanitize();
        serde_json::to_string_pretty(&clean)
            .map_err(|err| LayoutIoError::InvalidJson(err.to_string()))
    }

    pub fn import_json(raw: &str) -> Result<Self, LayoutIoError> {
        if raw.len() > MAX_LAYOUT_JSON_BYTES {
            return Err(LayoutIoError::PayloadTooLarge {
                size: raw.len(),
                max: MAX_LAYOUT_JSON_BYTES,
            });
        }
        let mut store: Self = serde_json::from_str(raw)
            .map_err(|err| LayoutIoError::InvalidJson(err.to_string()))?;
        store.validate()?;
        store.sanitize();
        Ok(store)
    }
}

/// Outcome of loading [`GameControllerLayoutStore`] from Aurora's local metadata file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutLoadStatus {
    Loaded,
    Missing,
    CorruptFallback,
}

/// Path to Aurora's local controller layout metadata file (never inside Steam's directories).
pub fn default_store_path() -> PathBuf {
    crate::store::config_dir().join(LAYOUTS_FILENAME)
}

/// Load the layout store from `path`, falling back cleanly to an empty default store on
/// missing, symlinked, oversized, or corrupt files.
pub fn load_store_from_path(path: &Path) -> (GameControllerLayoutStore, LayoutLoadStatus) {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (GameControllerLayoutStore::default(), LayoutLoadStatus::Missing);
        }
        Err(err) => {
            tracing::warn!("could not stat controller layouts at {}: {err}", path.display());
            return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        tracing::warn!(
            "refusing non-regular controller layouts file at {}, falling back to defaults",
            path.display()
        );
        return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!("could not open controller layouts at {}: {err}", path.display());
            return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
        }
    };
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    if let Err(err) = file.take((MAX_LAYOUT_JSON_BYTES as u64) + 1).read_to_end(&mut bytes) {
        tracing::warn!("could not read controller layouts at {}: {err}", path.display());
        return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
    }
    if bytes.len() > MAX_LAYOUT_JSON_BYTES {
        tracing::warn!(
            "controller layouts at {} exceeded size limit, falling back to defaults",
            path.display()
        );
        return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
    }
    let raw = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!(
                "non-UTF-8 controller layouts at {} ({err}), falling back to defaults",
                path.display()
            );
            return (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback);
        }
    };
    match GameControllerLayoutStore::import_json(raw) {
        Ok(store) => (store, LayoutLoadStatus::Loaded),
        Err(err) => {
            tracing::warn!(
                "corrupt controller layouts at {} ({err}), falling back to defaults",
                path.display()
            );
            (GameControllerLayoutStore::default(), LayoutLoadStatus::CorruptFallback)
        }
    }
}

fn open_unique_temp(dir: &Path, base_name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{base_name}.{pid}-{seq}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temporary file for controller layouts",
    ))
}

/// Atomically persist `store` to `path` (unique temp file -> write -> fsync -> rename),
/// refusing symlinks and never touching Steam VDF files.
pub fn save_store_to_path(path: &Path, store: &GameControllerLayoutStore) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory")
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to overwrite symlink controller layouts file",
        ));
    }

    let mut payload = store
        .export_json()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?
        .into_bytes();
    payload.push(b'\n');

    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or(LAYOUTS_FILENAME);
    let (mut file, tmp) = open_unique_temp(dir, base_name)?;
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn load_store() -> (GameControllerLayoutStore, LayoutLoadStatus) {
    load_store_from_path(&default_store_path())
}

pub fn save_store(store: &GameControllerLayoutStore) -> std::io::Result<()> {
    save_store_to_path(&default_store_path(), store)
}


// The legacy app-only template store above remains readable and untouched.
// Personal snapshots are a separate document namespace, not live bindings.
const PERSONAL_FILENAME: &str = "controller_personal_templates.json";
const PERSONAL_MAX_BYTES: usize = 24 * 1024 * 1024;
const PERSONAL_MAX_RECORDS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalDevice {
    pub id: String,
    pub backend: String,
    pub vendor: u16,
    pub product: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalScope {
    pub owner: model::SteamId,
    pub app: AppId,
    pub device: PersonalDevice,
}
impl PersonalScope {
    fn valid(&self) -> bool {
        self.owner != 0 && model::account_id(self.owner) != 0 && self.app != 0
            && !self.device.id.is_empty() && self.device.id.len() <= 512
            && matches!(self.device.backend.as_str(), "SDL3" | "XInput" | "evdev" | "js")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalOrigin {
    pub choice: crate::BindingChoice,
    pub revision: u64,
    // Complete canonical ordered VDF; never a legacy-map projection.
    pub document: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PersonalContent {
    Document(String),
    // Seven descriptive layout previews do not claim a VDF BindingChoice mapping.
    // Unlike legacy layouts, a saved personal record must not manufacture
    // the default template from an unknown/missing identifier at readback.
    Preview(#[serde(deserialize_with = "deserialize_personal_preview")] GameControllerLayout),
}

fn deserialize_personal_preview<'de, D>(deserializer: D) -> Result<GameControllerLayout, D::Error>
where D: Deserializer<'de>
{
    #[derive(Deserialize)]
    struct StrictPreview {
        // Required (no default), string and exactly the canonical spelling.
        // The outer serde struct also rejects a duplicate template_id field.
        template_id: String,
        // Reuse the legacy shape/defaults for every other layout field, not
        // its identifier fallback. The explicit field above owns the wire ID.
        #[serde(flatten)]
        layout: GameControllerLayout,
    }
    let raw = StrictPreview::deserialize(deserializer)?;
    let template_id = ControllerTemplateId::parse_id(&raw.template_id)
        .filter(|id| id.as_str() == raw.template_id.as_str())
        .ok_or_else(|| <D::Error as de::Error>::custom("personal preview requires a canonical template_id"))?;
    let mut layout = raw.layout;
    layout.template_id = template_id;
    layout.validate().map_err(<D::Error as de::Error>::custom)?;
    Ok(layout)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalTemplate {
    pub id: u64,
    pub revision: u64,
    pub scope: PersonalScope,
    pub origin: PersonalOrigin,
    pub content: PersonalContent,
}
fn canonical_personal_document(raw: &str) -> Option<crate::LayoutDocument> {
    // Keep the same unique-root rule as the authenticated Current reader.
    // The canonical encoder deliberately preserves duplicate VDF keys.
    let doc = crate::LayoutDocument::parse(raw).ok()?;
    crate::input_config::current::unique_root(raw).ok()?;
    (doc.write() == raw && crate::input_config::current::declared_controller_kind(&doc)
        .ok().flatten().is_some()).then_some(doc)
}
impl PersonalTemplate {
    pub fn document(&self) -> Option<crate::LayoutDocument> {
        let PersonalContent::Document(raw) = &self.content else { return None };
        let original = canonical_personal_document(&self.origin.document)?;
        let candidate = canonical_personal_document(raw)?;
        // Never infer a device adaptation or silently translate opaque actions,
        // duplicate keys, chords, layers, or another controller's mapping.
        let original_kind = crate::input_config::current::declared_controller_kind(&original).ok()??;
        let candidate_kind = crate::input_config::current::declared_controller_kind(&candidate).ok()??;
        (original_kind == candidate_kind).then_some(candidate)
    }
    /// Same title equivalence used by the private copy confirmation UI.
    pub fn matches_folded_title(&self, folded: &str) -> bool {
        match &self.content {
            PersonalContent::Document(_) => self.document().is_some_and(|doc|
                doc.title().is_some_and(|name| name.to_lowercase() == folded)),
            PersonalContent::Preview(layout) => layout.template_id.name_en().to_lowercase() == folded,
        }
    }
    fn valid(&self) -> bool {
        self.id != 0 && self.revision != 0 && self.scope.valid()
            && !matches!(&self.origin.choice, crate::BindingChoice::LocalFile(_) | crate::BindingChoice::Workshop(_))
            && canonical_personal_document(&self.origin.document).is_some()
            && match &self.content {
                PersonalContent::Document(_) => self.document().is_some(),
                PersonalContent::Preview(layout) => layout.app_id == self.scope.app && layout.validate().is_ok(),
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalStore {
    schema_version: u32,
    next_id: u64,
    records: Vec<PersonalTemplate>,
}
impl Default for PersonalStore {
    fn default() -> Self { Self { schema_version: 1, next_id: 1, records: Vec::new() } }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonalFailure { Invalid, Conflict, Unavailable }

pub fn personal_template_name_valid(title: &str) -> bool {
    !title.is_empty() && title.trim() == title && !title.starts_with('#')
        && title.chars().count() <= 128 && !title.chars().any(char::is_control)
}
impl PersonalStore {
    fn valid(&self) -> bool {
        self.schema_version == 1 && self.next_id != 0 && self.records.len() <= PERSONAL_MAX_RECORDS
            && self.records.iter().all(|r| r.id < self.next_id && r.valid())
            && self.records.iter().map(|r| r.id).collect::<std::collections::BTreeSet<_>>().len() == self.records.len()
    }
    fn save(&mut self, scope: &PersonalScope, expected: Option<&PersonalTemplate>,
        origin: PersonalOrigin, content: PersonalContent) -> Result<PersonalTemplate, PersonalFailure> {
        if !scope.valid() { return Err(PersonalFailure::Invalid); }
        let (id, revision, index) = if let Some(old) = expected {
            let index = self.records.iter().position(|r| r == old && &r.scope == scope)
                .ok_or(PersonalFailure::Conflict)?;
            (old.id, old.revision.checked_add(1).ok_or(PersonalFailure::Conflict)?, Some(index))
        } else {
            if self.records.len() >= PERSONAL_MAX_RECORDS || self.next_id == u64::MAX {
                return Err(PersonalFailure::Unavailable);
            }
            (self.next_id, 1, None)
        };
        let next = PersonalTemplate { id, revision, scope: scope.clone(), origin, content };
        if !next.valid() { return Err(PersonalFailure::Invalid); }
        if let Some(i) = index { self.records[i] = next.clone(); }
        else { self.records.push(next.clone()); self.next_id += 1; }
        Ok(next)
    }
    fn rename(&mut self, scope: &PersonalScope, expected: &PersonalTemplate, title: &str)
        -> Result<PersonalTemplate, PersonalFailure>
    {
        if !self.records.iter().any(|r| r == expected && &r.scope == scope) {
            return Err(PersonalFailure::Conflict);
        }
        let Some(mut doc) = expected.document() else { return Err(PersonalFailure::Invalid); };
        if !personal_template_name_valid(title) {
            return Err(PersonalFailure::Invalid);
        }
        let folded = title.to_lowercase();
        if self.records.iter().filter(|r| &r.scope == scope && r.id != expected.id).any(|r| {
            match &r.content {
                PersonalContent::Document(_) => r.document().and_then(|doc|
                    doc.title().map(|name| name.to_lowercase() == folded)).unwrap_or(false),
                PersonalContent::Preview(layout) => layout.template_id.name_en().to_lowercase() == folded,
            }
        }) {
            return Err(PersonalFailure::Invalid);
        }
        if doc.title() == Some(title) {
            return Ok(expected.clone());
        }
        doc.set_title(title);
        if doc.title() != Some(title) {
            return Err(PersonalFailure::Invalid);
        }
        self.save(scope, Some(expected), expected.origin.clone(), PersonalContent::Document(doc.write()))
    }
    fn delete(&mut self, scope: &PersonalScope, expected: &PersonalTemplate) -> Result<(), PersonalFailure> {
        let index = self.records.iter().position(|r| r == expected && &r.scope == scope)
            .ok_or(PersonalFailure::Conflict)?;
        self.records.remove(index);
        Ok(())
    }
}

fn personal_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}
fn personal_path() -> PathBuf { crate::store::config_dir().join(PERSONAL_FILENAME) }
fn personal_regular(meta: &std::fs::Metadata, dir: bool) -> bool {
    if meta.file_type().is_symlink() || (if dir { !meta.is_dir() } else { !meta.is_file() }) { return false; }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return false; }
    }
    true
}
fn personal_parent_ok(path: &Path) -> Result<(), PersonalFailure> {
    let parent = path.parent().ok_or(PersonalFailure::Unavailable)?;
    for ancestor in parent.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if ancestor.as_os_str().is_empty() { continue; }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if personal_regular(&meta, true) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(PersonalFailure::Unavailable),
        }
    }
    Ok(())
}
fn read_personal(path: &Path) -> Result<PersonalStore, PersonalFailure> {
    personal_parent_ok(path)?;
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PersonalStore::default()),
        Ok(meta) if personal_regular(&meta, false) && meta.len() <= PERSONAL_MAX_BYTES as u64 => (),
        _ => return Err(PersonalFailure::Unavailable),
    }
    let file = std::fs::File::open(path).map_err(|_| PersonalFailure::Unavailable)?;
    let mut raw = Vec::new();
    file.take(PERSONAL_MAX_BYTES as u64 + 1).read_to_end(&mut raw).map_err(|_| PersonalFailure::Unavailable)?;
    if raw.len() > PERSONAL_MAX_BYTES { return Err(PersonalFailure::Unavailable); }
    let store: PersonalStore = serde_json::from_slice(&raw).map_err(|_| PersonalFailure::Unavailable)?;
    if !store.valid() { return Err(PersonalFailure::Unavailable); }
    Ok(store)
}
fn write_personal(path: &Path, before: &PersonalStore, next: &PersonalStore) -> Result<(), PersonalFailure> {
    write_personal_guarded(path, before, next, &|| true)
}

fn write_personal_guarded(path: &Path, before: &PersonalStore, next: &PersonalStore,
    current: &impl Fn() -> bool,
) -> Result<(), PersonalFailure> {
    write_personal_at_publication(path, before, next, current, &|| true)
}

fn write_personal_at_publication(path: &Path, before: &PersonalStore, next: &PersonalStore,
    current: &impl Fn() -> bool, begin_commit: &impl Fn() -> bool,
) -> Result<(), PersonalFailure> {
    if !current() { return Err(PersonalFailure::Conflict); }
    if !next.valid() { return Err(PersonalFailure::Invalid); }
    let payload = serde_json::to_vec(next).map_err(|_| PersonalFailure::Invalid)?;
    if payload.len() > PERSONAL_MAX_BYTES { return Err(PersonalFailure::Unavailable); }
    let parent = path.parent().ok_or(PersonalFailure::Unavailable)?;
    personal_parent_ok(path)?;
    std::fs::create_dir_all(parent).map_err(|_| PersonalFailure::Unavailable)?;
    personal_parent_ok(path)?;
    // Shared process lock surrounds the full read/modify/write/readback,
    // including rechecking the previous document, not only a record number.
    if read_personal(path)? != *before { return Err(PersonalFailure::Conflict); }
    let (mut file, temp) = open_unique_temp(parent, PERSONAL_FILENAME).map_err(|_| PersonalFailure::Unavailable)?;
    let wrote = file.write_all(&payload).and_then(|_| file.sync_all());
    drop(file);
    if wrote.is_err() { let _ = std::fs::remove_file(&temp); return Err(PersonalFailure::Unavailable); }
    if read_personal(path).as_ref() != Ok(before) {
        let _ = std::fs::remove_file(&temp);
        return Err(PersonalFailure::Conflict);
    }
    if !current() || !begin_commit() {
        let _ = std::fs::remove_file(&temp);
        return Err(PersonalFailure::Conflict);
    }
    if std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err(PersonalFailure::Unavailable);
    }
    if read_personal(path)? != *next { return Err(PersonalFailure::Unavailable); }
    Ok(())
}
pub fn personal_templates(scope: &PersonalScope) -> Result<Vec<PersonalTemplate>, PersonalFailure> {
    if !scope.valid() { return Err(PersonalFailure::Invalid); }
    let _lock = personal_lock().lock().map_err(|_| PersonalFailure::Unavailable)?;
    Ok(read_personal(&personal_path())?.records.into_iter().filter(|r| &r.scope == scope).collect())
}
pub fn save_personal_template(scope: &PersonalScope, expected: Option<&PersonalTemplate>,
    origin: PersonalOrigin, content: PersonalContent) -> Result<PersonalTemplate, PersonalFailure> {
    let _lock = personal_lock().lock().map_err(|_| PersonalFailure::Unavailable)?;
    let path = personal_path();
    let before = read_personal(&path)?;
    let mut next = before.clone();
    let record = next.save(scope, expected, origin, content)?;
    write_personal(&path, &before, &next)?;
    Ok(record)
}
/// Overwrite only the exact, uniquely named copy from the retained confirmation.
pub fn overwrite_personal_template_copy(scope: &PersonalScope, expected: &PersonalTemplate,
    title: &str, origin: PersonalOrigin, content: PersonalContent, current: impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalFailure> {
    overwrite_personal_template_copy_with_commit(scope,expected,title,origin,content,current,||true)
}

pub fn overwrite_personal_template_copy_with_commit(scope: &PersonalScope, expected: &PersonalTemplate,
    title: &str, origin: PersonalOrigin, content: PersonalContent, current: impl Fn() -> bool,
    begin_commit: impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalFailure> {
    overwrite_personal_template_copy_at_commit(&personal_path(), scope, expected, title, origin, content, &current, &begin_commit)
}

#[cfg(test)]
fn overwrite_personal_template_copy_at(path: &Path, scope: &PersonalScope, expected: &PersonalTemplate,
    title: &str, origin: PersonalOrigin, content: PersonalContent, current: &impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalFailure> {
    overwrite_personal_template_copy_at_commit(path, scope, expected, title, origin, content, current, &|| true)
}

fn overwrite_personal_template_copy_at_commit(path: &Path, scope: &PersonalScope, expected: &PersonalTemplate,
    title: &str, origin: PersonalOrigin, content: PersonalContent, current: &impl Fn() -> bool,
    begin_commit: &impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalFailure> {
    let _lock = personal_lock().lock().map_err(|_| PersonalFailure::Unavailable)?;
    if !current() { return Err(PersonalFailure::Conflict); }
    if !personal_template_name_valid(title) { return Err(PersonalFailure::Invalid); }
    // A title is only a collision key. It can never authorize conversion of
    // a descriptive snapshot into an applicable VDF, or the reverse.
    if std::mem::discriminant(&expected.content) != std::mem::discriminant(&content) {
        return Err(PersonalFailure::Conflict);
    }
    let before = read_personal(path)?;
    let folded = title.to_lowercase();
    let mut matches = before.records.iter().filter(|record|
        &record.scope == scope && record.matches_folded_title(&folded));
    if matches.next() != Some(expected) || matches.next().is_some() {
        return Err(PersonalFailure::Conflict);
    }
    let mut next = before.clone();
    let saved = next.save(scope, Some(expected), origin, content)?;
    if !saved.matches_folded_title(&folded) { return Err(PersonalFailure::Invalid); }
    // Recheck the same confirmation lease after staging/fsync, just before
    // publication. A cancelled or superseded lease cannot acquire a new target.
    write_personal_at_publication(path, &before, &next, current, begin_commit)?;
    Ok(saved)
}

/// Result of a preview's explicitly named, create-only personal copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonalCopyFailure { Duplicate, Invalid, Stale, Retry, Unconfirmed }

impl PersonalStore {
    fn create_copy(&mut self, scope: &PersonalScope, origin: PersonalOrigin,
        content: PersonalContent, title: &str) -> Result<PersonalTemplate, PersonalCopyFailure> {
        if !personal_template_name_valid(title) {
            return Err(PersonalCopyFailure::Invalid);
        }
        let content = match content {
            PersonalContent::Document(raw) => {
                if !matches!(&origin.choice, crate::BindingChoice::Community(id) if *id != 0)
                    || raw != origin.document { return Err(PersonalCopyFailure::Invalid); }
                let mut doc = canonical_personal_document(&raw).ok_or(PersonalCopyFailure::Invalid)?;
                doc.set_title(title);
                if doc.title() != Some(title) { return Err(PersonalCopyFailure::Invalid); }
                PersonalContent::Document(doc.write())
            }
            // Keep built-in descriptive snapshots exactly that. Their source
            // and fixed name are not a synthetic, applicable mapping.
            PersonalContent::Preview(layout) if title == layout.template_id.name_en() =>
                PersonalContent::Preview(layout),
            PersonalContent::Preview(_) => return Err(PersonalCopyFailure::Invalid),
        };
        let folded = title.to_lowercase();
        if self.records.iter().filter(|record| &record.scope == scope).any(|record| {
            match &record.content {
                PersonalContent::Document(_) => record.document().is_some_and(|doc|
                    doc.title().is_some_and(|name| name.to_lowercase() == folded)),
                PersonalContent::Preview(layout) => layout.template_id.name_en().to_lowercase() == folded,
            }
        }) {
            return Err(PersonalCopyFailure::Duplicate);
        }
        self.save(scope, None, origin, content).map_err(|failure| match failure {
            PersonalFailure::Invalid => PersonalCopyFailure::Invalid,
            PersonalFailure::Conflict => PersonalCopyFailure::Stale,
            PersonalFailure::Unavailable => PersonalCopyFailure::Retry,
        })
    }
}

/// Single create under the existing store lock and guarded file/readback CAS.
/// No write is retried here, including a failed post-publication readback.
pub fn create_personal_template_copy(scope: &PersonalScope, origin: PersonalOrigin,
    content: PersonalContent, title: &str, current: impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalCopyFailure> {
    create_personal_template_copy_with_commit(scope,origin,content,title,current,||true)
}

pub fn create_personal_template_copy_with_commit(scope: &PersonalScope, origin: PersonalOrigin,
    content: PersonalContent, title: &str, current: impl Fn() -> bool, begin_commit: impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalCopyFailure> {
    let _lock = personal_lock().lock().map_err(|_| PersonalCopyFailure::Retry)?;
    if !current() { return Err(PersonalCopyFailure::Stale); }
    let path = personal_path();
    let before = read_personal(&path).map_err(|_| PersonalCopyFailure::Retry)?;
    let mut next = before.clone();
    let record = next.create_copy(scope, origin, content, title)?;
    match write_personal_at_publication(&path, &before, &next, &current, &begin_commit) {
        Ok(()) => Ok(record),
        Err(_) => Err(personal_copy_failed(&before, current(), || read_personal(&path))),
    }
}

fn personal_copy_failed(before: &PersonalStore, current: bool,
    read: impl FnOnce() -> Result<PersonalStore, PersonalFailure>,
) -> PersonalCopyFailure {
    if !current { return PersonalCopyFailure::Stale; }
    if read().is_ok_and(|actual| &actual == before) { PersonalCopyFailure::Retry }
    else { PersonalCopyFailure::Unconfirmed }
}

pub fn rename_personal_template(scope: &PersonalScope, expected: &PersonalTemplate, title: &str,
    current: impl Fn() -> bool,
) -> Result<PersonalTemplate, PersonalFailure> {
    let _lock = personal_lock().lock().map_err(|_| PersonalFailure::Unavailable)?;
    if !current() { return Err(PersonalFailure::Conflict); }
    let path = personal_path();
    let before = read_personal(&path)?;
    let mut next = before.clone();
    let record = next.rename(scope, expected, title)?;
    if next != before { write_personal_guarded(&path, &before, &next, &current)?; }
    Ok(record)
}
pub fn delete_personal_template(scope: &PersonalScope, expected: &PersonalTemplate) -> Result<(), PersonalFailure> {
    let _lock = personal_lock().lock().map_err(|_| PersonalFailure::Unavailable)?;
    let path = personal_path();
    let before = read_personal(&path)?;
    let mut next = before.clone();
    next.delete(scope, expected)?;
    write_personal(&path, &before, &next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m29g_handheld_scope() -> PersonalScope {
        let (vendor, product) = EmulatedDevice::DeckUhid.usb_vid_pid();
        PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "synthetic-rear-grips".into(), backend: "SDL3".into(), vendor, product,
        }}
    }

    #[test]
    fn m29g_back_paddles_round_trip_through_local_snapshot_and_personal_copy() {
        use PaddleAction::{A, B, X, Y};
        let scope = m29g_handheld_scope();
        let template = ControllerTemplateId::GamepadWithJoystickTrackpad;
        let mut snapshot = GameControllerLayout::for_personal_template(&scope, template);
        assert_eq!(snapshot.back_paddles, Some(BackPaddleSnapshot { l4: X, r4: A, l5: Y, r5: B }));
        let legacy = GameControllerLayout::for_app(scope.app, template);
        assert_eq!(snapshot.effective_bindings(), legacy.effective_bindings());

        // Explicit unbound is a choice, not an omitted preset.
        snapshot.back_paddles.as_mut().unwrap().r5 = PaddleAction::Unbound;
        let raw = snapshot.export_json().unwrap();
        let encoded: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(encoded["back_paddles"], serde_json::json!({
            "l4":"x", "r4":"a", "l5":"y", "r5":"unbound"
        }));
        assert_eq!(GameControllerLayout::import_json(&raw).unwrap(), snapshot);
        assert_eq!(GameControllerLayout::import_json_for_app(&raw, 43).unwrap().back_paddles, snapshot.back_paddles);
        let dir = tempfile::tempdir().unwrap();
        let mut store = GameControllerLayoutStore::default();
        store.set_layout(snapshot.clone()).unwrap();
        let store_path = dir.path().join(LAYOUTS_FILENAME);
        save_store_to_path(&store_path, &store).unwrap();
        assert_eq!(load_store_from_path(&store_path), (store, LayoutLoadStatus::Loaded));

        // The actual scoped copy store writes and reads only synthetic local
        // metadata; even a generic source document survives byte-for-byte.
        let doc = crate::LayoutDocument::automatic();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 3, document: doc.write() };
        let before = PersonalStore::default();
        let mut next = before.clone();
        let canonical = GameControllerLayout::for_personal_template(&scope, template);
        let payload = PersonalContent::Preview(canonical.clone());
        let copy = next.create_copy(&scope, origin.clone(), payload.clone(), template.name_en()).unwrap();
        assert_eq!(next.create_copy(&scope, origin.clone(), payload, template.name_en()), Err(PersonalCopyFailure::Duplicate));
        let path = dir.path().join(PERSONAL_FILENAME);
        assert_eq!(write_personal_guarded(&path, &before, &next, &|| false), Err(PersonalFailure::Conflict));
        assert_eq!(read_personal(&path).unwrap(), before);
        write_personal_guarded(&path, &before, &next, &|| true).unwrap();
        assert_eq!(read_personal(&path).unwrap().records, vec![copy.clone()]);
        assert_eq!(copy.content, PersonalContent::Preview(canonical));
        assert_eq!(copy.origin.document, doc.write());
        assert!(copy.document().is_none(), "a saved preview is not an applicable device document");
        snapshot.reset_customizations();
        assert_eq!(snapshot, legacy);
    }

    #[test]
    fn m29g_back_paddles_legacy_and_capability_boundaries() {
        let legacy = GameControllerLayout::import_json(r#"{"app_id":42}"#).unwrap();
        assert_eq!(legacy.back_paddles, None);
        assert!(!legacy.export_json().unwrap().contains("back_paddles"));
        assert_eq!(GameControllerLayout::import_json(r#"{"app_id":42,"back_paddles":null}"#).unwrap(), legacy);
        let scope = m29g_handheld_scope();
        use ControllerTemplateId::*;
        for id in [KeyboardWasdAndMouse, WebBrowser, OfficialGameDefault] {
            assert_eq!(GameControllerLayout::for_personal_template(&scope, id), GameControllerLayout::for_app(scope.app, id));
        }
        let base = GameControllerLayout::for_personal_template(&scope, GamepadWithJoystickTrackpad);
        let mouse = GameControllerLayout::for_personal_template(&scope, GamepadWithMouseTrackpad);
        let camera = GameControllerLayout::for_personal_template(&scope, GamepadWithCameraControls);
        let nintendo = GameControllerLayout::for_personal_template(&scope, NintendoFaceLayout);
        assert_eq!(mouse.back_paddles, base.back_paddles);
        assert_eq!(camera.back_paddles.unwrap().r4, PaddleAction::R3);
        assert_eq!(nintendo.back_paddles.unwrap().r4, PaddleAction::B);
        for (vendor, product) in [EmulatedDevice::DualSense.usb_vid_pid(), EmulatedDevice::XboxSeries.usb_vid_pid(),
                                  EmulatedDevice::Xbox360.usb_vid_pid(), (scope.device.vendor, 0), (0, 0)] {
            let mut other = scope.clone();
            (other.device.vendor, other.device.product) = (vendor, product);
            assert!(GameControllerLayout::for_personal_template(&other, base.template_id).back_paddles.is_none());
        }
        let mut unqualified = scope.clone();
        unqualified.device.backend = "XInput".into();
        assert!(GameControllerLayout::for_personal_template(&unqualified, base.template_id).back_paddles.is_none());
        unqualified = scope; unqualified.device.id.clear();
        assert!(GameControllerLayout::for_personal_template(&unqualified, base.template_id).back_paddles.is_none());
    }

    #[test]
    fn m29g_back_paddles_reject_invalid_snapshot_payloads() {
        for bad in [
            r#"{}"#,
            r#"{"l4":"a","r4":"b","l5":"x"}"#,
            r#"{"l4":"a","r4":"b","l5":"x","r5":"unbound","l6":"y"}"#,
            r#"{"l4":"a","r4":"b","l5":"x","r5":"y","l4":"x"}"#,
            r#"{"l4":"macro","r4":"b","l5":"x","r5":"y"}"#,
            r#"{"l4":null,"r4":"b","l5":"x","r5":"y"}"#,
            r#"{"l4":{"a":null},"r4":"b","l5":"x","r5":"y"}"#,
            r#"["a","b","x","y"]"#, "false",
        ] {
            let raw = format!(r#"{{"app_id":42,"template_id":"gamepad_with_joystick_trackpad","back_paddles":{bad}}}"#);
            assert!(matches!(GameControllerLayout::import_json(&raw), Err(LayoutIoError::InvalidJson(_))), "{bad}");
            assert!(serde_json::from_str::<PersonalContent>(&format!(r#"{{"Preview":{raw}}}"#)).is_err(), "{bad}");
        }
        let oversized = format!(r#"{{"app_id":42,"back_paddles":{{"l4":"{}"}}}}"#, "a".repeat(MAX_LAYOUT_JSON_BYTES));
        assert!(matches!(GameControllerLayout::import_json(&oversized), Err(LayoutIoError::PayloadTooLarge { .. })));
    }

    #[test]
    fn w52_preview_copy_names_are_scope_local_and_keep_original_material() {
        let scope = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let mut other = scope.clone();
        other.device.id = "fixture-b".into();
        let mut source = crate::LayoutDocument::automatic();
        source.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::B));
        source.add_action_set("Driving").unwrap();
        // set_title appends the field. Use the same title position in the
        // fixture so restoring it checks full ordered material equality.
        source.set_title("Original");
        let raw = source.write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Community(42), revision: 7, document: raw.clone() };
        let payload = PersonalContent::Document(raw.clone());
        let mut store = PersonalStore::default();
        let copy = store.create_copy(&scope, origin.clone(), payload.clone(), "Straße").unwrap();
        let mut document = copy.document().unwrap();
        assert_eq!(document.title(), Some("Straße"));
        document.set_title("Original");
        assert_eq!(document, source);
        assert_eq!(copy.origin, origin);
        let after_first = store.clone();
        assert_eq!(store.create_copy(&scope, origin.clone(), payload.clone(), "STRAßE"), Err(PersonalCopyFailure::Duplicate));
        assert_eq!(store.create_copy(&scope, origin.clone(), payload.clone(), " invalid"), Err(PersonalCopyFailure::Invalid));
        let mut changed = source.clone();
        changed.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::X));
        assert_eq!(store.create_copy(&scope, origin.clone(), PersonalContent::Document(changed.write()),
            "Not the reviewed document"), Err(PersonalCopyFailure::Invalid));
        assert_eq!(store, after_first);
        let foreign_copy = store.create_copy(&other, origin.clone(), payload.clone(), "STRAßE").unwrap();
        assert_eq!(foreign_copy.scope, other);
        assert_ne!(foreign_copy.id, copy.id);
        let builtin = ControllerTemplateId::ALL.into_iter().find(|id| *id != ControllerTemplateId::OfficialGameDefault).unwrap();
        let descriptive = PersonalContent::Preview(GameControllerLayout::for_app(scope.app, builtin));
        let official_origin = PersonalOrigin { choice: crate::BindingChoice::Auto, ..origin.clone() };
        assert_eq!(store.create_copy(&scope, official_origin.clone(), descriptive.clone(), "Not its title"),
            Err(PersonalCopyFailure::Invalid));
        let saved = store.create_copy(&scope, official_origin, descriptive, builtin.name_en()).unwrap();
        assert!(matches!(&saved.content, PersonalContent::Preview(_)));
        assert!(saved.document().is_none());
        assert_eq!(store.create_copy(&scope, origin, payload, builtin.name_en()), Err(PersonalCopyFailure::Duplicate));
    }

    #[test]
    fn w52_preview_copy_failed_readback_never_suggests_retry_without_exact_preimage() {
        use std::cell::Cell;
        let before = PersonalStore::default();
        let mut changed = before.clone();
        changed.next_id += 1;
        assert_eq!(personal_copy_failed(&before, true, || Ok(before.clone())), PersonalCopyFailure::Retry);
        assert_eq!(personal_copy_failed(&before, true, || Ok(changed)), PersonalCopyFailure::Unconfirmed);
        assert_eq!(personal_copy_failed(&before, true, || Err(PersonalFailure::Unavailable)), PersonalCopyFailure::Unconfirmed);
        let observed = Cell::new(false);
        assert_eq!(personal_copy_failed(&before, false, || { observed.set(true); Ok(before.clone()) }),
            PersonalCopyFailure::Stale);
        assert!(!observed.get());
    }

    #[test]
    fn w31_personal_template_cas_preserves_original_document_and_foreign_records() {
        let scope = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let mut foreign = scope.clone(); foreign.owner = 8;
        let mut wrong_device = scope.clone(); wrong_device.device.id = "fixture-b".into();
        let raw = crate::LayoutDocument::parse(r#""controller_mappings" {
            "version" "3" "controller_type" "controller_xboxone" "opaque" "x" "opaque" "y"
        }"#).unwrap().write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 13, document: raw.clone() };
        let mut store = PersonalStore::default();
        let first = store.save(&scope, None, origin.clone(), PersonalContent::Document(raw.clone())).unwrap();
        let other = store.save(&foreign, None, origin.clone(), PersonalContent::Document(raw.clone())).unwrap();
        assert_eq!(store.save(&wrong_device, Some(&first), origin.clone(), first.content.clone()), Err(PersonalFailure::Conflict));
        assert_eq!(store.delete(&foreign, &first), Err(PersonalFailure::Conflict));
        let mut edited = first.document().unwrap();
        edited.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::B));
        let edited_raw = edited.write();
        let newer = store.save(&scope, Some(&first), origin.clone(), PersonalContent::Document(edited_raw.clone())).unwrap();
        assert_eq!(newer.revision, first.revision + 1);
        assert_eq!(store.delete(&scope, &first), Err(PersonalFailure::Conflict));
        assert_eq!(newer.origin.document, raw);
        assert_eq!(newer.document().unwrap().write(), edited_raw);
        assert_eq!(newer.document().unwrap().mappings().iter().filter(|(k,_)| *k == "opaque").count(), 2);
        let reopened: PersonalStore = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert!(reopened.valid());
        assert_eq!(reopened.records, vec![newer.clone(), other.clone()]);
        store.delete(&scope, &newer).unwrap();
        assert_eq!(store.records, vec![other]);
    }

    #[test]
    fn w52_personal_rename_preserves_mappings_and_rejects_stale_duplicate_or_long_title() {
        let scope = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let mut doc = crate::LayoutDocument::automatic();
        doc.set_title("Original");
        doc.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::B));
        doc.add_action_set("Driving").unwrap();
        let raw = doc.write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 13, document: raw.clone() };
        let mut store = PersonalStore::default();
        let old = store.save(&scope, None, origin.clone(), PersonalContent::Document(raw)).unwrap();
        let mut second = doc.clone();
        second.set_title("Straße");
        store.save(&scope, None, origin, PersonalContent::Document(second.write())).unwrap();
        assert_eq!(store.rename(&scope, &old, "STRAßE"), Err(PersonalFailure::Invalid));
        assert_eq!(store.rename(&scope, &old, &"界".repeat(129)), Err(PersonalFailure::Invalid));
        assert_eq!(store.rename(&scope, &old, "Original"), Ok(old.clone()));
        let title = "界".repeat(128);
        let renamed = store.rename(&scope, &old, &title).unwrap();
        assert_eq!(renamed.revision, old.revision + 1);
        assert_eq!(renamed.origin, old.origin);
        assert_eq!(renamed.id, old.id);
        let mut reopened = renamed.document().unwrap();
        assert_eq!(reopened.title(), Some(title.as_str()));
        reopened.set_title("Original");
        doc.set_title("Original");
        assert_eq!(reopened, doc);
        assert_eq!(store.rename(&scope, &old, "Stale"), Err(PersonalFailure::Conflict));

        // Synthetic file only. Invalidate after staging and check the exact
        // preimage on disk; a late worker must not publish the new name.
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-personal-rename-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("synthetic.json");
        let mut before = store.clone();
        let before_record = before.rename(&scope, &renamed, "Before").unwrap();
        let empty = PersonalStore::default();
        write_personal(&path, &empty, &before).unwrap();
        let mut next = before.clone();
        next.rename(&scope, &before_record, "Do not publish").unwrap();
        let checks = std::cell::Cell::new(0);
        assert_eq!(write_personal_guarded(&path, &before, &next, &|| {
            let count = checks.get() + 1;
            checks.set(count);
            count == 1
        }), Err(PersonalFailure::Conflict));
        assert_eq!(checks.get(), 2);
        assert_eq!(read_personal(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }


    #[test]
    fn m45s_copy_same_title_is_not_a_content_conversion() {
        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "pad-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let mut other = scope.clone();
        other.device.id = "pad-b".into();
        let template = ControllerTemplateId::ALL[0];
        let title = template.name_en();
        let mut doc = crate::LayoutDocument::automatic();
        doc.set_title(title);
        let text = doc.write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Community(99), revision: 3, document: text.clone() };
        let editable = PersonalContent::Document(text);
        let snapshot = PersonalContent::Preview(GameControllerLayout::for_app(scope.app, template));
        for (old_content, incoming) in [(editable.clone(),snapshot.clone()),(snapshot.clone(),editable.clone())] {
            let mut before = PersonalStore::default();
            let old = before.save(&scope,None,origin.clone(),old_content.clone()).unwrap();
            let foreign = before.save(&other,None,origin.clone(),incoming.clone()).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("private-copies.json");
            write_personal(&path,&PersonalStore::default(),&before).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(overwrite_personal_template_copy_at_commit(&path,&scope,&old,title,origin.clone(),incoming,
                &|| true,&|| panic!("a cross-kind copy must not reach publication")),Err(PersonalFailure::Conflict));
            assert_eq!(std::fs::read(&path).unwrap(),bytes);
            assert_eq!(read_personal(&path).unwrap(),before);
            let saved = overwrite_personal_template_copy_at(&path,&scope,&old,title,origin.clone(),old_content,&||true).unwrap();
            assert_eq!((saved.id,saved.revision),(old.id,old.revision+1));
            let actual = read_personal(&path).unwrap();
            assert_eq!(actual.records,vec![saved.clone(),foreign]);
            let mut renamed = actual.clone();
            let separate = renamed.create_copy(&scope,origin.clone(),editable.clone(),"Alternative").unwrap();
            write_personal(&path,&actual,&renamed).unwrap();
            assert_ne!(separate.id,saved.id);
            assert_eq!(separate.revision,1);
            let reloaded=read_personal(&path).unwrap();
            assert_eq!(reloaded.records[0],saved);
            assert_eq!(reloaded.records[2],separate);
        }
    }

    #[test]
    fn w53_personal_copy_overwrite_retired_endpoint_never_publishes() {
        use std::cell::Cell;

        let a = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let mut b = a.clone();
        b.device.id = "fixture-b".into();
        assert_eq!((a.device.vendor, a.device.product), (b.device.vendor, b.device.product));
        let mut original = crate::LayoutDocument::automatic();
        original.set_title("Arena");
        original.add_action_set("Driving").unwrap();
        let raw = original.write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Community(99), revision: 13,
            document: raw.clone() };
        let mut before = PersonalStore::default();
        let old_a = before.save(&a, None, origin.clone(), PersonalContent::Document(raw.clone())).unwrap();
        let old_b = before.save(&b, None, origin.clone(), PersonalContent::Document(raw)).unwrap();
        let mut revised = original.clone();
        revised.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::B));
        let contents = PersonalContent::Document(revised.write());
        assert_ne!(contents, old_a.content);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("overwrite-fixture.json");
        write_personal(&path, &PersonalStore::default(), &before).unwrap();
        let old_bytes = std::fs::read(&path).unwrap();
        let a_confirmed = ("fixture-a", 11);
        for replacement in [("fixture-b", 12), ("fixture-a", 12)] {
            let live = Cell::new(a_confirmed);
            let staged = Cell::new(false);
            let current = || {
                // The production guard calls back after fsync, before rename.
                // At that instant the staged file exists but the public file
                // must still be the exact original byte sequence.
                if dir.path().read_dir().unwrap().any(|entry| entry.unwrap().path() != path) {
                    assert_eq!(std::fs::read(&path).unwrap(), old_bytes);
                    staged.set(true);
                    live.set(replacement);
                }
                live.get() == a_confirmed
            };
            assert_eq!(overwrite_personal_template_copy_at(
                &path, &a, &old_a, "ARENA", origin.clone(), contents.clone(), &current,
            ), Err(PersonalFailure::Conflict));
            assert!(staged.get(), "withdraw the exact lease at the real publication boundary");
            assert_eq!(std::fs::read(&path).unwrap(), old_bytes);
            assert_eq!(read_personal(&path).unwrap(), before);
            assert_eq!(dir.path().read_dir().unwrap().count(), 1, "retired stage must be gone");
        }

        // A new confirmation of the exact A row publishes once. The old
        // confirmation cannot spend a revision again or affect same-name B.
        let fresh = Cell::new(a_confirmed);
        let current = || fresh.get() == a_confirmed;
        let saved = overwrite_personal_template_copy_at(
            &path, &a, &old_a, "ARENA", origin.clone(), contents.clone(), &current,
        ).unwrap();
        assert_eq!(saved.id, old_a.id);
        assert_eq!(saved.revision, old_a.revision + 1);
        assert_eq!(saved.content, contents);
        assert_eq!(read_personal(&path).unwrap().records, vec![saved.clone(), old_b.clone()]);
        assert_eq!(overwrite_personal_template_copy_at(
            &path, &a, &old_a, "ARENA", origin.clone(), contents.clone(), &current,
        ), Err(PersonalFailure::Conflict));

        // Duplicate on A's own scope added after confirmation: the full record
        // can still match, but the name is no longer uniquely owned by it.
        let single = read_personal(&path).unwrap();
        let mut ambiguous = single.clone();
        ambiguous.save(&a, None, origin.clone(), contents.clone()).unwrap();
        write_personal(&path, &single, &ambiguous).unwrap();
        let ambiguous_bytes = std::fs::read(&path).unwrap();
        assert_eq!(overwrite_personal_template_copy_at(
            &path, &a, &saved, "ARENA", origin, contents, &current,
        ), Err(PersonalFailure::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), ambiguous_bytes);
        assert_eq!(read_personal(&path).unwrap().records[1], old_b);
    }

    #[test]
    fn w52_personal_document_does_not_accept_same_name_or_ambiguous_controller_identity() {
        let scope = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let encode = |body: &str| {
            let text = format!(r#""controller_mappings" {{ "title" "Same" {body} }}"#);
            crate::LayoutDocument::parse(&text).unwrap().write()
        };
        let valid = encode(r#""controller_type" "controller_xboxone" "opaque" "a" "opaque" "b""#);
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 13, document: valid.clone() };
        let mut store = PersonalStore::default();
        let saved = store.save(&scope, None, origin.clone(), PersonalContent::Document(valid.clone())).unwrap();
        assert_eq!(saved.document().unwrap().write(), valid);
        let before = store.clone();
        let duplicate_root = crate::LayoutDocument::parse(&format!(
            r#"{valid} "CONTROLLER_MAPPINGS" {{ "title" "Same" "controller_type" "controller_ps5" }}"#,
        )).unwrap().write();
        for candidate in [
            duplicate_root,
            encode(r#""controller_type" "controller_ps5""#),
            encode(r#""controller_type" "controller_xboxone" "CONTROLLER_TYPE" "controller_ps5""#),
            encode(r#""controller_type" "controller_xboxone" "controller_type" "controller_xboxone""#),
            encode(""),
        ] {
            assert_eq!(store.save(&scope, Some(&saved), origin.clone(), PersonalContent::Document(candidate)),
                Err(PersonalFailure::Invalid));
            assert_eq!(store, before);
        }
        let ambiguous_origin = PersonalOrigin {
            document: encode(r#""controller_type" "controller_xboxone" "controller_type" "controller_ps5""#),
            ..origin
        };
        assert_eq!(store.save(&scope, Some(&saved), ambiguous_origin, PersonalContent::Document(valid)),
            Err(PersonalFailure::Invalid));
        assert_eq!(store, before);
    }

    #[test]
    fn w50_personal_preview_requires_explicit_canonical_id_without_changing_legacy_fallback() {
        use serde_json::json;
        // Every already-valid canonical personal preview remains readable,
        // including old descriptive placeholders (not actual bindings).
        for template in ControllerTemplateId::ALL {
            let content = PersonalContent::Preview(GameControllerLayout::for_app(42, template));
            let wire = serde_json::to_value(&content).unwrap();
            assert_eq!(wire["Preview"]["template_id"], json!(template.as_str()));
            assert_eq!(serde_json::from_value::<PersonalContent>(wire).unwrap(), content);
        }
        let mut custom = GameControllerLayout::for_app(42, ControllerTemplateId::WebBrowser);
        custom.custom_name = Some("Fixture".into());
        custom.gyro_enabled = Some(false);
        custom.trackpad_sensitivity_percent = Some(135);
        let good = PersonalContent::Preview(custom.clone());
        let wire = serde_json::to_value(&good).unwrap();
        assert_eq!(serde_json::from_value::<PersonalContent>(wire.clone()).unwrap(), good);

        let mut missing = wire.clone();
        missing["Preview"].as_object_mut().unwrap().remove("template_id");
        assert!(serde_json::from_value::<PersonalContent>(missing.clone()).is_err());
        assert_eq!(serde_json::from_value::<GameControllerLayout>(missing["Preview"].clone()).unwrap().template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad, "legacy missing ID remains compatible");
        let mut unknown = wire.clone();
        unknown["Preview"]["template_id"] = json!("future_unknown_template");
        assert!(serde_json::from_value::<PersonalContent>(unknown.clone()).is_err());
        assert_eq!(serde_json::from_value::<GameControllerLayout>(unknown["Preview"].clone()).unwrap().template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad, "legacy unknown ID remains compatible");
        for legacy in [missing["Preview"].clone(), unknown["Preview"].clone()] {
            let stored: GameControllerLayoutStore = serde_json::from_value(json!({
                "schema_version": SCHEMA_VERSION, "games": { "42": legacy }
            })).unwrap();
            assert_eq!(stored.get(42).unwrap().template_id, ControllerTemplateId::GamepadWithJoystickTrackpad);
        }
        let mut invalid_layout = wire.clone();
        invalid_layout["Preview"]["trackpad_sensitivity_percent"] = json!(1);
        assert!(serde_json::from_value::<PersonalContent>(invalid_layout).is_err());

        for id in [json!(null), json!(0), json!(""), json!("WebBrowser"), json!(" web_browser ")] {
            let mut bad = wire.clone();
            bad["Preview"]["template_id"] = id;
            assert!(serde_json::from_value::<PersonalContent>(bad).is_err());
        }
        assert!(serde_json::from_str::<PersonalContent>(
            r#"{"Preview":{"app_id":42,"template_id":"web_browser","template_id":"gamepad_with_joystick_trackpad"}}"#
        ).is_err(), "duplicate template identity must not resolve to a default");

        let doc = crate::LayoutDocument::automatic().write();
        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 13, document: doc.clone() };
        let mut store = PersonalStore::default();
        store.save(&scope, None, origin.clone(), good).unwrap();
        // Other personal document records remain fully compatible.
        store.save(&scope, None, origin, PersonalContent::Document(doc)).unwrap();
        let encoded = serde_json::to_value(&store).unwrap();
        assert_eq!(serde_json::from_value::<PersonalStore>(encoded.clone()).unwrap(), store);
        for bad in [missing, unknown] {
            let mut corrupted = encoded.clone();
            corrupted["records"][0]["content"] = bad;
            // read_personal decodes this exact PersonalStore and propagates
            // failure; never produces a store eligible to repair or rewrite.
            assert!(serde_json::from_value::<PersonalStore>(corrupted).is_err());
        }
        assert_eq!(serde_json::to_value(&store).unwrap(), encoded);
    }

    #[test]
    fn w31_personal_preview_or_changed_controller_type_never_invents_binding_choice() {
        let scope = PersonalScope { owner: 7, app: 42,
            device: PersonalDevice { id: "fixture-a".into(), backend: "SDL3".into(), vendor: 1, product: 2 } };
        let doc = crate::LayoutDocument::automatic().write();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 0, document: doc };
        let mut store = PersonalStore::default();
        let preview = store.save(&scope, None, origin.clone(),
            PersonalContent::Preview(GameControllerLayout::for_app(scope.app, ControllerTemplateId::WebBrowser))).unwrap();
        assert!(preview.document().is_none());
        let different = crate::LayoutDocument::parse(r#""controller_mappings" { "controller_type" "controller_ps4" }"#).unwrap().write();
        let before = store.clone();
        assert_eq!(store.save(&scope, Some(&preview), origin, PersonalContent::Document(different)), Err(PersonalFailure::Invalid));
        assert_eq!(store, before);
    }

    use std::collections::BTreeSet;

    #[test]
    fn all_seven_builtin_templates_are_defined_and_distinct() {
        let templates = builtin_templates();
        assert_eq!(templates.len(), 7);
        assert_eq!(ControllerTemplateId::ALL.len(), 7);

        let ids: BTreeSet<ControllerTemplateId> = templates.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 7);
        assert!(ids.contains(&ControllerTemplateId::GamepadWithJoystickTrackpad));
        assert!(ids.contains(&ControllerTemplateId::GamepadWithMouseTrackpad));
        assert!(ids.contains(&ControllerTemplateId::GamepadWithCameraControls));
        assert!(ids.contains(&ControllerTemplateId::KeyboardWasdAndMouse));
        assert!(ids.contains(&ControllerTemplateId::WebBrowser));
        assert!(ids.contains(&ControllerTemplateId::NintendoFaceLayout));
        assert!(ids.contains(&ControllerTemplateId::OfficialGameDefault));

        for template in &templates {
            assert_eq!(
                ControllerTemplateId::parse_id(template.id.as_str()),
                Some(template.id),
                "round-trip parse_id failed for {:?}",
                template.id
            );
            assert!(
                !template.bindings.is_empty(),
                "template {:?} must define structured input bindings",
                template.id
            );
            let sources: BTreeSet<InputSource> = template.bindings.iter().map(|b| b.source).collect();
            assert_eq!(
                sources.len(),
                InputSource::ALL.len(),
                "template {:?} must cover every InputSource without duplicates",
                template.id
            );
            assert_eq!(sources.len(), template.bindings.len());
        }

        // Verify distinguishing characteristics of key templates.
        let mouse_pad = ControllerTemplateId::GamepadWithMouseTrackpad.template();
        assert_eq!(
            mouse_pad.binding_for(InputSource::RightTrackpad).map(|b| b.mode),
            Some(BindingMode::AsMouse)
        );
        assert!(mouse_pad.gyro_enabled);

        let wasd = ControllerTemplateId::KeyboardWasdAndMouse.template();
        assert_eq!(
            wasd.binding_for(InputSource::LeftStick).map(|b| b.mode),
            Some(BindingMode::WasdKeys)
        );

        let nintendo = ControllerTemplateId::NintendoFaceLayout.template();
        assert!(nintendo.nintendo_face_swap);
        assert_eq!(
            nintendo.binding_for(InputSource::FaceButtons).map(|b| b.mode),
            Some(BindingMode::NintendoSwappedFaceButtons)
        );

        let official = ControllerTemplateId::OfficialGameDefault.template();
        assert_eq!(
            official.binding_for(InputSource::LeftStick).map(|b| b.mode),
            Some(BindingMode::GameNativeDefault)
        );
    }

    #[test]
    fn zh_cn_and_en_localization_is_complete_and_distinct() {
        let mut en_names = BTreeSet::new();
        let mut zh_names = BTreeSet::new();

        for id in ControllerTemplateId::ALL {
            let en_name = id.name("en-US");
            let zh_name = id.name("zh-CN");
            let en_desc = id.description("en");
            let zh_desc = id.description("zh_CN");

            assert!(!en_name.trim().is_empty(), "{id:?} missing en name");
            assert!(!zh_name.trim().is_empty(), "{id:?} missing zh-CN name");
            assert!(!en_desc.trim().is_empty(), "{id:?} missing en description");
            assert!(!zh_desc.trim().is_empty(), "{id:?} missing zh-CN description");
            assert_ne!(en_name, zh_name, "{id:?} zh-CN name must be localized");
            assert_ne!(en_desc, zh_desc, "{id:?} zh-CN description must be localized");
            assert!(
                zh_name.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{id:?} zh-CN name should contain Chinese characters: {zh_name}"
            );
            assert!(
                zh_desc.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "{id:?} zh-CN description should contain Chinese characters: {zh_desc}"
            );

            assert!(en_names.insert(en_name), "duplicate en template name: {en_name}");
            assert!(zh_names.insert(zh_name), "duplicate zh-CN template name: {zh_name}");

            let template = id.template();
            assert_eq!(template.name("en"), en_name);
            assert_eq!(template.name("zh-Hans"), zh_name);
            assert_eq!(template.description("en"), en_desc);
            assert_eq!(template.description("zh"), zh_desc);
        }

        for source in InputSource::ALL {
            assert!(!source.label("en").trim().is_empty());
            assert!(!source.label("zh-CN").trim().is_empty());
            assert_ne!(source.label("en"), source.label("zh-CN"));
        }
    }

    #[test]
    fn per_game_override_isolation_prevents_cross_game_leakage() {
        let mut store = GameControllerLayoutStore::default();
        let game_a: AppId = 730;
        let game_b: AppId = 1245620;
        let game_c: AppId = 1091500;

        store
            .select_template(game_a, ControllerTemplateId::GamepadWithMouseTrackpad)
            .expect("select template for game A");
        store
            .set_binding_override(
                game_a,
                InputBinding::new(
                    InputSource::RightTrackpad,
                    BindingMode::AsMouse,
                    Some("mouse_right"),
                    Some(180),
                ),
            )
            .expect("override right trackpad for game A");

        store
            .select_template(game_b, ControllerTemplateId::NintendoFaceLayout)
            .expect("select template for game B");

        // Game A retains its template and custom override.
        let layout_a = store.layout_for(game_a);
        assert_eq!(layout_a.template_id, ControllerTemplateId::GamepadWithMouseTrackpad);
        assert_eq!(
            layout_a
                .effective_bindings()
                .into_iter()
                .find(|b| b.source == InputSource::RightTrackpad)
                .and_then(|b| b.sensitivity_percent),
            Some(180)
        );
        assert!(!layout_a.effective_nintendo_face_swap());

        // Game B is completely unaffected by Game A's overrides.
        let layout_b = store.layout_for(game_b);
        assert_eq!(layout_b.template_id, ControllerTemplateId::NintendoFaceLayout);
        assert!(layout_b.binding_overrides.is_empty());
        assert!(layout_b.effective_nintendo_face_swap());

        // Game C (unconfigured) falls back cleanly to GamepadWithJoystickTrackpad.
        let layout_c = store.layout_for(game_c);
        assert_eq!(layout_c.app_id, game_c);
        assert_eq!(layout_c.template_id, ControllerTemplateId::GamepadWithJoystickTrackpad);
        assert!(layout_c.binding_overrides.is_empty());

        // Removing Game A does not touch Game B.
        assert!(store.remove_layout(game_a).is_some());
        assert_eq!(
            store.layout_for(game_a).template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad
        );
        assert_eq!(
            store.layout_for(game_b).template_id,
            ControllerTemplateId::NintendoFaceLayout
        );
    }

    #[test]
    fn json_export_import_round_trip_and_fallback_behavior() {
        let mut layout = GameControllerLayout::for_app(570, ControllerTemplateId::WebBrowser);
        layout.custom_name = Some("  Desktop Browsing\n".to_owned());
        layout.gyro_enabled = Some(true);
        layout.gyro_sensitivity_percent = Some(135);
        layout.trackpad_sensitivity_percent = Some(150);
        layout.set_binding_override(InputBinding::new(
            InputSource::LeftTrackpad,
            BindingMode::DirectionalPad,
            Some("middle_click"),
            Some(110),
        ));

        let exported = layout.export_json().expect("export valid layout");
        let imported = GameControllerLayout::import_json(&exported).expect("import valid layout");
        assert_eq!(imported.app_id, 570);
        assert_eq!(imported.template_id, ControllerTemplateId::WebBrowser);
        assert_eq!(imported.custom_name.as_deref(), Some("Desktop Browsing"));
        assert_eq!(imported.gyro_enabled, Some(true));
        assert_eq!(imported.gyro_sensitivity_percent, Some(135));
        assert_eq!(imported.trackpad_sensitivity_percent, Some(150));
        assert_eq!(imported.binding_overrides.len(), 1);

        // Re-binding imported layout onto another game keeps all customizations.
        let rebound =
            GameControllerLayout::import_json_for_app(&exported, 440).expect("rebind to app 440");
        assert_eq!(rebound.app_id, 440);
        assert_eq!(rebound.template_id, ControllerTemplateId::WebBrowser);
        assert_eq!(rebound.binding_overrides, imported.binding_overrides);

        // Unknown or missing template_id safely falls back to GamepadWithJoystickTrackpad.
        let unknown_template_json = r#"{
            "schema_version": 1,
            "app_id": 620,
            "template_id": "future_removed_template_v9"
        }"#;
        let fallback_unknown = GameControllerLayout::import_json(unknown_template_json)
            .expect("unknown template id should fall back");
        assert_eq!(
            fallback_unknown.template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad
        );

        let missing_template_json = r#"{
            "schema_version": 1,
            "app_id": 620
        }"#;
        let fallback_missing = GameControllerLayout::import_json(missing_template_json)
            .expect("missing template id should fall back");
        assert_eq!(
            fallback_missing.template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad
        );

        let null_template_json = r#"{
            "schema_version": 1,
            "app_id": 620,
            "template_id": null
        }"#;
        let fallback_null = GameControllerLayout::import_json(null_template_json)
            .expect("null template id should fall back");
        assert_eq!(
            fallback_null.template_id,
            ControllerTemplateId::GamepadWithJoystickTrackpad
        );
    }

    #[test]
    fn json_import_rejects_corrupt_or_invalid_payloads() {
        // Malformed / truncated JSON.
        assert!(matches!(
            GameControllerLayout::import_json("{not valid json"),
            Err(LayoutIoError::InvalidJson(_))
        ));

        // Wrong JSON type for template_id (array/number instead of string/null).
        assert!(matches!(
            GameControllerLayout::import_json(r#"{"schema_version":1,"app_id":570,"template_id":123}"#),
            Err(LayoutIoError::InvalidJson(_))
        ));

        // Zero AppId rejected.
        assert!(matches!(
            GameControllerLayout::import_json(r#"{"schema_version":1,"app_id":0,"template_id":"web_browser"}"#),
            Err(LayoutIoError::InvalidAppId)
        ));

        // Unsupported future or zero schema version rejected.
        assert!(matches!(
            GameControllerLayout::import_json(r#"{"schema_version":99,"app_id":570,"template_id":"web_browser"}"#),
            Err(LayoutIoError::UnsupportedSchemaVersion { found: 99, .. })
        ));
        assert!(matches!(
            GameControllerLayout::import_json(r#"{"schema_version":0,"app_id":570,"template_id":"web_browser"}"#),
            Err(LayoutIoError::UnsupportedSchemaVersion { found: 0, .. })
        ));

        // Mismatched override map key vs binding.source rejected.
        let mismatched_source = r#"{
            "schema_version": 1,
            "app_id": 570,
            "template_id": "web_browser",
            "binding_overrides": {
                "left_stick": {
                    "source": "right_stick",
                    "mode": "as_mouse"
                }
            }
        }"#;
        assert!(matches!(
            GameControllerLayout::import_json(mismatched_source),
            Err(LayoutIoError::MismatchedOverrideSource {
                key: InputSource::LeftStick,
                binding_source: InputSource::RightStick
            })
        ));

        // Out-of-range sensitivity rejected.
        let bad_sensitivity = r#"{
            "schema_version": 1,
            "app_id": 570,
            "template_id": "web_browser",
            "gyro_sensitivity_percent": 999
        }"#;
        assert!(matches!(
            GameControllerLayout::import_json(bad_sensitivity),
            Err(LayoutIoError::InvalidSensitivity { value: 999, .. })
        ));

        // Oversized payload rejected before JSON parsing.
        let oversized = " ".repeat(MAX_LAYOUT_JSON_BYTES + 1);
        assert!(matches!(
            GameControllerLayout::import_json(&oversized),
            Err(LayoutIoError::PayloadTooLarge { .. })
        ));

        // Store with mismatched map key vs embedded layout app_id rejected.
        let bad_store = r#"{
            "schema_version": 1,
            "games": {
                "570": {
                    "schema_version": 1,
                    "app_id": 730,
                    "template_id": "web_browser"
                }
            }
        }"#;
        assert!(matches!(
            GameControllerLayoutStore::import_json(bad_store),
            Err(LayoutIoError::MismatchedAppId { key: 570, embedded: 730 })
        ));
    }

    #[test]
    fn local_store_persistence_round_trip_and_corrupt_file_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(LAYOUTS_FILENAME);

        // Missing file returns empty store + Missing status.
        let (empty, status) = load_store_from_path(&path);
        assert_eq!(status, LayoutLoadStatus::Missing);
        assert!(empty.games.is_empty());

        // Save and reload round-trip.
        let mut store = GameControllerLayoutStore::default();
        store
            .select_template(1091500, ControllerTemplateId::GamepadWithCameraControls)
            .expect("select template");
        save_store_to_path(&path, &store).expect("save store");

        let (loaded, status) = load_store_from_path(&path);
        assert_eq!(status, LayoutLoadStatus::Loaded);
        assert_eq!(loaded, store);

        // Corrupt file on disk falls back safely without panicking.
        std::fs::write(&path, b"{corrupt truncated").expect("write corrupt file");
        let (fallback, status) = load_store_from_path(&path);
        assert_eq!(status, LayoutLoadStatus::CorruptFallback);
        assert!(fallback.games.is_empty());
    }

    #[test]
    fn all_builtin_templates_pass_structural_validation() {
        for template in builtin_templates() {
            assert!(
                template.is_valid(),
                "built-in template {:?} failed structural validation",
                template.id
            );
        }

        // Duplicate source fails validation.
        let mut dup = ControllerTemplateId::GamepadWithJoystickTrackpad.template();
        dup.bindings.push(InputBinding::simple(
            InputSource::LeftStick,
            BindingMode::JoystickMove,
        ));
        assert!(!dup.is_valid());

        // Out-of-range sensitivity fails validation.
        let mut bad_sens = ControllerTemplateId::GamepadWithMouseTrackpad.template();
        bad_sens.bindings[0].sensitivity_percent = Some(MAX_SENSITIVITY_PERCENT + 1);
        assert!(!bad_sens.is_valid());
    }

    #[test]
    fn sanitize_optional_label_strips_control_chars_before_trimming_and_truncates() {
        let mut layout = GameControllerLayout::for_app(570, ControllerTemplateId::WebBrowser);
        layout.custom_name = Some("\x07   \x00   \x1b".to_owned());
        layout.sanitize();
        assert_eq!(layout.custom_name, None);

        layout.custom_name = Some("\x07  My Layout \n ".to_owned());
        layout.sanitize();
        assert_eq!(layout.custom_name.as_deref(), Some("My Layout"));

        layout.custom_name = Some("x".repeat(MAX_CUSTOM_NAME_CHARS + 20));
        layout.sanitize();
        assert_eq!(
            layout.custom_name.as_ref().map(|s| s.chars().count()),
            Some(MAX_CUSTOM_NAME_CHARS)
        );
    }

    #[test]
    fn layout_validation_enforces_sensitivity_bounds_and_zero_app_id_for_rebind() {
        let valid_json = GameControllerLayout::for_app(570, ControllerTemplateId::WebBrowser)
            .export_json()
            .expect("export");
        assert!(matches!(
            GameControllerLayout::import_json_for_app(&valid_json, 0),
            Err(LayoutIoError::InvalidAppId)
        ));

        let low_sens = r#"{
            "schema_version": 1,
            "app_id": 570,
            "template_id": "web_browser",
            "trackpad_sensitivity_percent": 9
        }"#;
        assert!(matches!(
            GameControllerLayout::import_json(low_sens),
            Err(LayoutIoError::InvalidSensitivity { value: 9, .. })
        ));

        let mut store = GameControllerLayoutStore::default();
        assert!(matches!(
            store.select_template(0, ControllerTemplateId::WebBrowser),
            Err(LayoutIoError::InvalidAppId)
        ));
        assert!(matches!(
            store.set_binding_override(
                570,
                InputBinding {
                    source: InputSource::Gyro,
                    mode: BindingMode::GyroAsMouse,
                    click_action: None,
                    sensitivity_percent: Some(500),
                }
            ),
            Err(LayoutIoError::InvalidSensitivity { value: 500, .. })
        ));
    }

    #[test]
    fn m46r_same_title_and_device_id_remain_scoped_across_controller_families() {
        let shared_id = "synthetic-template-device";
        let scope = |backend: &str, device: EmulatedDevice| {
            let (vendor, product) = device.usb_vid_pid();
            PersonalScope {
                owner: 7,
                app: 42,
                device: PersonalDevice {
                    id: shared_id.into(),
                    backend: backend.into(),
                    vendor,
                    product,
                },
            }
        };
        let xbox = scope("XInput", EmulatedDevice::XboxSeries);
        let sony = scope("SDL3", EmulatedDevice::DualSense);
        let make = |kind: &str, output: crate::Control| {
            let raw = format!(r#""controller_mappings" {{ "controller_type" "{kind}" }}"#);
            let mut document = crate::LayoutDocument::parse(&raw).unwrap();
            document.set_title("Twin");
            document.set_binding(crate::Control::A, &crate::Output::Pad(output));
            let raw = document.write();
            (PersonalOrigin { choice: crate::BindingChoice::Community(99), revision: 7,
                document: raw.clone() }, PersonalContent::Document(raw))
        };
        let (xbox_origin, xbox_doc) = make("controller_xboxone", crate::Control::X);
        let (sony_origin, sony_doc) = make("controller_ps5", crate::Control::Y);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PERSONAL_FILENAME);

        let before = PersonalStore::default();
        let mut xbox_only = before.clone();
        let xbox_copy = xbox_only.create_copy(&xbox, xbox_origin, xbox_doc, "Twin").unwrap();
        write_personal(&path, &before, &xbox_only).unwrap();
        let xbox_bytes = std::fs::read(&path).unwrap();

        let mut both = read_personal(&path).unwrap();
        let sony_copy = both.create_copy(&sony, sony_origin.clone(), sony_doc.clone(), "Twin").unwrap();
        assert_ne!(xbox_copy.id, sony_copy.id);
        assert!(xbox_copy.matches_folded_title("twin"));
        assert!(sony_copy.matches_folded_title("twin"));
        assert_ne!(xbox_copy.document().unwrap().write(), sony_copy.document().unwrap().write());
        assert_eq!(
            both.create_copy(&sony, sony_origin, sony_doc, "TWIN"),
            Err(PersonalCopyFailure::Duplicate)
        );
        assert_eq!(both.records, vec![xbox_copy.clone(), sony_copy.clone()]);

        assert_eq!(write_personal_guarded(&path, &xbox_only, &both, &|| false),
            Err(PersonalFailure::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), xbox_bytes);
        assert_eq!(read_personal(&path).unwrap(), xbox_only);
        write_personal_guarded(&path, &xbox_only, &both, &|| true).unwrap();

        let mut loaded = read_personal(&path).unwrap();
        assert_eq!(loaded.records, vec![xbox_copy.clone(), sony_copy.clone()]);
        // A row from the other family cannot be removed by a same-name
        // action. Exercise backend and tuple independently as well.
        let mut same_backend = sony.clone();
        same_backend.device.backend = xbox.device.backend.clone();
        let mut same_usb_tuple = sony.clone();
        same_usb_tuple.device.vendor = xbox.device.vendor;
        same_usb_tuple.device.product = xbox.device.product;
        for other in [&sony, &same_backend, &same_usb_tuple] {
            assert_eq!(loaded.delete(other, &xbox_copy), Err(PersonalFailure::Conflict));
            assert_eq!(loaded, both);
        }
        loaded.delete(&sony, &sony_copy).unwrap();
        assert_eq!(loaded.records, vec![xbox_copy]);
    }

    #[test]
    fn m46r_builtin_metadata_is_required_even_when_another_locale_is_available() {
        let template = ControllerTemplateId::GamepadWithMouseTrackpad.template();
        assert!(template.is_valid());
        assert_eq!(template.name(" zh-Hans "), template.name_zh_cn);
        assert_eq!(template.description("fr-FR"), template.description_en);
        for invalid in [
            ControllerTemplate { name_en: "", ..template.clone() },
            ControllerTemplate { name_zh_cn: " \t", ..template.clone() },
            ControllerTemplate { description_en: "\n", ..template.clone() },
            ControllerTemplate { description_zh_cn: "\u{3000}", ..template.clone() },
            ControllerTemplate { bindings: Vec::new(), ..template.clone() },
        ] {
            assert!(!invalid.is_valid(), "{invalid:?}");
        }
    }

    #[test]
    fn m54d_template_replacements_and_dismissed_previews_isolate_manual_controls() {
        use BindingMode::*;
        use ControllerTemplateId::*;
        use InputSource::{BackGrip, Gyro, Triggers};
        use PaddleAction::{A, B, L3, R3, X, Y};

        let app = 701;
        let other = 702;
        let (vendor, product) = EmulatedDevice::DeckUhid.usb_vid_pid();
        let scope = PersonalScope {
            owner: 76_561_197_960_265_735,
            app,
            device: PersonalDevice {
                id: "synthetic-template-editor".to_owned(),
                backend: "SDL3".to_owned(),
                vendor,
                product,
            },
        };
        let mut manual = GameControllerLayout::for_app(app, GamepadWithMouseTrackpad);
        manual.back_paddles = Some(BackPaddleSnapshot { l4: R3, r4: X, l5: L3, r5: Y });
        manual.gyro_enabled = Some(true);
        manual.gyro_sensitivity_percent = Some(169);
        manual.set_binding_override(InputBinding::new(Triggers, MouseClicks, Some("manual_trigger"), Some(135)));
        manual.set_binding_override(InputBinding::new(BackGrip, GripModifiers, Some("manual_grip"), None));
        manual.set_binding_override(InputBinding::new(Gyro, GyroAsMouse, Some("manual_aim"), Some(169)));

        let mut store = GameControllerLayoutStore::default();
        store.set_layout(manual.clone()).unwrap();
        let mut unrelated = manual.clone();
        unrelated.app_id = other;
        store.set_layout(unrelated.clone()).unwrap();
        let baseline = store.export_json().unwrap();

        let mapping = |layout: &GameControllerLayout, source| {
            layout.effective_bindings().into_iter().find(|binding| binding.source == source).unwrap()
        };
        for (template, trigger, grip, gyro, gyro_sensitivity, paddles) in [
            (GamepadWithCameraControls, AnalogTriggers, GripModifiers, GyroAsJoystick, Some(90),
                Some(BackPaddleSnapshot { l4: L3, r4: R3, l5: X, r5: A })),
            (WebBrowser, MouseClicks, Disabled, Disabled, None, None),
            (NintendoFaceLayout, AnalogTriggers, GripModifiers, Disabled, None,
                Some(BackPaddleSnapshot { l4: Y, r4: B, l5: X, r5: A })),
        ] {
            // The editor previews a fresh snapshot, not a mutable view of the saved one.
            {
                let preview = GameControllerLayout::for_personal_template(&scope, template);
                assert_eq!(preview.back_paddles, paddles, "preview paddle assignments: {template:?}");
                assert_eq!(mapping(&preview, Triggers), InputBinding::simple(Triggers, trigger));
                assert_eq!(mapping(&preview, BackGrip), InputBinding::simple(BackGrip, grip));
                assert_eq!(mapping(&preview, Gyro), InputBinding::new(Gyro, gyro, None, gyro_sensitivity));
            }

            assert_eq!(store.export_json().unwrap(), baseline, "dismissal must not publish the preview");
            assert_eq!(store.get(app), Some(&manual), "manual snapshot must survive dismissal");

            // An explicit selection replaces the previous template wholesale. This
            // legacy store does not carry device-scoped preview paddles into the save.
            let mut applied = store.clone();
            let saved = applied.select_template(app, template).unwrap();
            assert_eq!(saved.template_id, template);
            assert_eq!(saved.back_paddles, None, "selection must not retain old manual paddles");
            assert_eq!(mapping(saved, Triggers), InputBinding::simple(Triggers, trigger));
            assert_eq!(mapping(saved, BackGrip), InputBinding::simple(BackGrip, grip));
            assert_eq!(mapping(saved, Gyro), InputBinding::new(Gyro, gyro, None, gyro_sensitivity));
            assert_eq!(saved.gyro_sensitivity_percent, None, "no stale gyro override");
            assert_eq!(saved.effective_gyro_enabled(), gyro == GyroAsJoystick);
            assert_eq!(applied.get(other), Some(&unrelated));
        }
    }


    #[test]
    fn m57f_default_fallback_keeps_custom_fields_and_never_repairs_personal_copy() {
        use serde_json::json;

        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "synthetic-local-template".into(), backend: "SDL3".into(), vendor: 1, product: 2,
        }};
        let template = ControllerTemplateId::GamepadWithMouseTrackpad;
        let fallback = ControllerTemplateId::GamepadWithJoystickTrackpad;
        let mut custom = GameControllerLayout::for_app(scope.app, template);
        custom.custom_name = Some("手動配置 • Profil".into());
        custom.gyro_enabled = Some(false);
        custom.gyro_sensitivity_percent = Some(173);
        custom.trackpad_sensitivity_percent = Some(132);
        custom.nintendo_face_swap = Some(true);
        custom.back_paddles = Some(BackPaddleSnapshot {
            l4: PaddleAction::Y, r4: PaddleAction::X, l5: PaddleAction::R3, r5: PaddleAction::L3,
        });
        custom.set_binding_override(InputBinding::new(InputSource::RightTrackpad,
            BindingMode::AsMouse, Some("custom_pointer"), Some(173)));
        let mut other = custom.clone();
        other.app_id += 1;
        let mut legacy = GameControllerLayoutStore::default();
        legacy.set_layout(custom.clone()).unwrap();
        legacy.set_layout(other.clone()).unwrap();
        let wire = serde_json::to_value(&legacy).unwrap();

        let doc = crate::LayoutDocument::automatic();
        let origin = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 3, document: doc.write() };
        let mut saved = PersonalStore::default();
        let personal = saved.save(&scope, None, origin.clone(), PersonalContent::Preview(custom.clone())).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let private_path = dir.path().join("personal-fixture.json");
        let legacy_path = dir.path().join("legacy-fixture.json");
        write_personal(&private_path, &PersonalStore::default(), &saved).unwrap();
        let personal_bytes = std::fs::read(&private_path).unwrap();
        for id in [None, Some(json!("unknown_future_id"))] {
            let mut packet = wire.clone();
            let mut invalid_personal = serde_json::to_value(&saved).unwrap();
            let field = &mut packet["games"]["42"];
            let personal_field = &mut invalid_personal["records"][0]["content"]["Preview"];
            for target in [field, personal_field] {
                if let Some(value) = id.as_ref() {
                    target["template_id"] = value.clone();
                } else {
                    target.as_object_mut().unwrap().remove("template_id");
                }
            }
            std::fs::write(&legacy_path, serde_json::to_vec(&packet).unwrap()).unwrap();
            let (loaded, status) = load_store_from_path(&legacy_path);
            assert_eq!(status, LayoutLoadStatus::Loaded);
            let mut expected = custom.clone();
            expected.template_id = fallback;
            assert_eq!(loaded.get(scope.app), Some(&expected), "only unknown legacy identity falls back");
            assert_eq!(loaded.get(other.app_id), Some(&other));
            let mut projected = loaded.layout_for(scope.app);
            projected.reset_customizations(); // dismiss a separate preview, no saved mutation
            assert_eq!(loaded.get(scope.app), Some(&expected));
            assert_eq!(std::fs::read(&private_path).unwrap(), personal_bytes);
            assert_eq!(read_personal(&private_path).unwrap(), saved);
            assert_eq!(read_personal(&private_path).unwrap().records[0], personal);

            let malformed = dir.path().join("invalid-personal-fixture.json");
            let bytes = serde_json::to_vec(&invalid_personal).unwrap();
            std::fs::write(&malformed, &bytes).unwrap();
            assert_eq!(read_personal(&malformed), Err(PersonalFailure::Unavailable));
            assert_eq!(write_personal(&malformed, &PersonalStore::default(), &saved),
                Err(PersonalFailure::Unavailable));
            assert_eq!(std::fs::read(&malformed).unwrap(), bytes);
        }

        // Both canonical description locales remain nonempty. Unsupported/
        // missing localization must not alter the chosen ID or custom content.
        for locale in ["zh-CN", " zh_Hans ", "en-US", "fr-FR", ""] {
            assert!(!template.name(locale).trim().is_empty());
            assert!(!template.description(locale).trim().is_empty());
            assert_eq!(ControllerTemplateId::parse_id(template.as_str()), Some(template));
        }
        assert_eq!(template.description("fr-FR"), template.description_en());
        assert_eq!(template.description(""), template.description_en());
    }

    #[test]
    fn m57f_ambiguous_same_title_sources_cannot_authorize_copy_or_cancel_publication() {
        use std::cell::Cell;
        let scope = PersonalScope { owner: 7, app: 42, device: PersonalDevice {
            id: "synthetic-same-title".into(), backend: "SDL3".into(), vendor: 1, product: 2,
        }};
        let template = ControllerTemplateId::WebBrowser;
        let title = template.name_en();
        let mut doc = crate::LayoutDocument::automatic();
        doc.set_title(title);
        // Some local/community layouts have only a title and mapping, no
        // description or localized metadata; exact document remains intact.
        doc.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::B));
        let raw = doc.write();
        let official = PersonalOrigin { choice: crate::BindingChoice::Auto, revision: 1, document: raw.clone() };
        let community = PersonalOrigin { choice: crate::BindingChoice::Community(99), revision: 2, document: raw.clone() };
        let mut store = PersonalStore::default();
        let local = store.save(&scope, None, community.clone(), PersonalContent::Document(raw.clone())).unwrap();
        let preview = store.save(&scope, None, official.clone(),
            PersonalContent::Preview(GameControllerLayout::for_personal_template(&scope, template))).unwrap();
        assert_ne!(preview.id, local.id);
        assert_ne!(preview.origin.choice, local.origin.choice);
        assert!(preview.document().is_none());
        assert_eq!(local.document().unwrap(), doc);
        assert!(preview.matches_folded_title(&title.to_lowercase()));
        assert!(local.matches_folded_title(&title.to_lowercase()));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same-title-fixture.json");
        write_personal(&path, &PersonalStore::default(), &store).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut edited = doc.clone();
        edited.set_binding(crate::Control::A, &crate::Output::Pad(crate::Control::X));
        let candidate = PersonalContent::Document(edited.write());
        assert_eq!(overwrite_personal_template_copy_at_commit(&path, &scope, &local, title,
            community.clone(), candidate.clone(), &|| true, &|| panic!("ambiguous title is not authorization")),
            Err(PersonalFailure::Conflict));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(read_personal(&path).unwrap(), store);

        // Remove only the selected descriptive record from a cloned review;
        // dismissal performs no persistence or cross-source conversion.
        let mut review = store.clone();
        review.delete(&scope, &preview).unwrap();
        assert_eq!(review.records, vec![local.clone()]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        write_personal(&path, &store, &review).unwrap(); // explicit synthetic deletion
        let unique_bytes = std::fs::read(&path).unwrap();
        let commit = Cell::new(false);
        assert_eq!(overwrite_personal_template_copy_at_commit(&path, &scope, &local, title,
            community.clone(), candidate.clone(), &|| true, &|| { commit.set(true); false }),
            Err(PersonalFailure::Conflict));
        assert!(commit.get());
        assert_eq!(std::fs::read(&path).unwrap(), unique_bytes);
        let confirmed = overwrite_personal_template_copy_at_commit(&path, &scope, &local, title,
            community, candidate, &|| true, &|| true).unwrap();
        assert_eq!((confirmed.id, confirmed.revision), (local.id, local.revision + 1));
        assert_eq!(confirmed.document().unwrap(), edited);
        assert_eq!(read_personal(&path).unwrap().records, vec![confirmed]);
    }

}
