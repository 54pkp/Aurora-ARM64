//! Stage 3 — Steam Game Mode Skin: 14-Category Dual-Pane Settings Renderer.
//!
//! Provides the SteamOS / Steam Deck Game Mode dual-pane settings model,
//! D-pad focus navigation state, responsive layout geometry, and `egui` 0.37
//! painting helpers:
//! - Left 280px category rail (`#171d25`) with 14 SteamOS categories in exact order
//! - 1px vertical divider (`#3d4450`)
//! - Right scrollable content pane (`#141a21`, max content width 1100px) with 28px padding and 52px standard row height
//! - White focus pills (`#ffffff`) with dark ink (`#0e141b`), Steam blue accents (`#1a9fff`),
//!   and muted secondary descriptions (`#8b929a`).

#![allow(dead_code)]

use egui::{Align2, Color32, CornerRadius, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::Lang;
use ui::{icons, widgets as w};

use super::paint;
use super::steam_sp_tokens::SpPalette;

// ---------------------------------------------------------------------------
// Exact SteamOS / Steam Deck Game Mode Visual Tokens (single-source SpPalette)
// ---------------------------------------------------------------------------

/// Left category rail background (`#171d25`, `sp.css` `--color-greyneutral-4`).
pub const COLOR_RAIL_BG: Color32 = SpPalette::GREYNEUTRAL_4;
/// 1px divider between category rail and content pane (`#3d4450`, `sp.css` `--color-greyneutral-8`).
pub const COLOR_DIVIDER: Color32 = SpPalette::GREYNEUTRAL_8;
/// Right scrollable content pane background (`#141a21`, `sp.css` `--color-greyneutral-3`).
pub const COLOR_CONTENT_BG: Color32 = SpPalette::GREYNEUTRAL_3;
/// Active D-pad focus pill background (`#ffffff`, `sp.css` `--color-accent-contrast`).
pub const COLOR_FOCUS_PILL: Color32 = SpPalette::FOCUS_BG;
/// Primary text color on white focus pill (`#0e141b`, `sp.css` `--color-greyneutral-2`).
pub const COLOR_FOCUS_TEXT: Color32 = SpPalette::FOCUS_INK;
/// Secondary description text on white focus pill (`#3d4450`, `sp.css` `--color-greyneutral-8`).
pub const COLOR_FOCUS_SECONDARY_TEXT: Color32 = SpPalette::GREYNEUTRAL_8;
/// SteamOS signature blue accent (`#1a9fff`, `sp.css` `--color-blue-8`).
pub const COLOR_ACCENT: Color32 = SpPalette::BLUE_8;
/// Primary light text on dark surfaces (`#b8bcbf`, `sp.css` `--color-greyneutral-12`).
pub const COLOR_TEXT_PRIMARY: Color32 = SpPalette::GREYNEUTRAL_12;
/// Secondary / description text (`#8b929a`, `sp.css` `--color-greyneutral-11`).
pub const COLOR_TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_11;
/// Subtle surface fill for unfocused settings rows (`#1d1f23`, `sp.css` `--color-greyneutral-5`).
pub const COLOR_ROW_SURFACE: Color32 = SpPalette::GREYNEUTRAL_5;
/// Highlight fill for the selected rail category while focus is in the content pane (`#23262e`, `sp.css` `--color-greyneutral-6`).
pub const COLOR_RAIL_ACTIVE_IDLE: Color32 = SpPalette::GREYNEUTRAL_6;

/// Exact SteamOS left category rail width in logical pixels (`sp.css` 280px).
pub const RAIL_WIDTH: f32 = 280.0;
/// Maximum logical width of the right content column (`sp.css` 1100px).
pub const MAX_CONTENT_WIDTH: f32 = 1100.0;
/// Exact SteamOS divider thickness in logical pixels.
pub const DIVIDER_WIDTH: f32 = 1.0;
/// Exact SteamOS right content pane padding in logical pixels.
pub const CONTENT_PADDING: f32 = 28.0;
/// Exact SteamOS standard settings row height in logical pixels.
pub const STANDARD_ROW_HEIGHT: f32 = 52.0;
/// Standard category rail row height in logical pixels.
pub const RAIL_ROW_HEIGHT: f32 = 44.0;
/// Minimum pointer/touch target height floor in logical pixels.
pub const MIN_TOUCH_TARGET_PX: f32 = 44.0;

/// Compute scaled SteamOS settings rail row height enforcing the `>= 44.0px` touch target floor.
pub fn scaled_rail_row_height(s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    (STANDARD_ROW_HEIGHT * s).max(MIN_TOUCH_TARGET_PX)
}

/// Compute scaled SteamOS settings content value row height enforcing the `>= 44.0px` floor.
pub fn scaled_content_row_height(s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    (STANDARD_ROW_HEIGHT * s).max(MIN_TOUCH_TARGET_PX)
}

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

#[inline]
fn sanitize_viewport(viewport: Rect) -> Rect {
    let min_x = if viewport.min.x.is_finite() { viewport.min.x } else { 0.0 };
    let min_y = if viewport.min.y.is_finite() { viewport.min.y } else { 0.0 };
    let max_x = if viewport.max.x.is_finite() { viewport.max.x.max(min_x) } else { min_x };
    let max_y = if viewport.max.y.is_finite() { viewport.max.y.max(min_y) } else { min_y };
    Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y))
}
/// Horizontal inset inside the category rail.
pub const RAIL_PADDING_X: f32 = 12.0;
/// Vertical inset inside the category rail.
pub const RAIL_PADDING_Y: f32 = 16.0;
/// Standard section header height in logical pixels.
pub const SECTION_HEADER_HEIGHT: f32 = 34.0;
/// Minimum content pane width before the rail begins scaling down proportionally.
const MIN_CONTENT_WIDTH_BEFORE_SHRINK: f32 = 160.0;
/// Maximum rail fraction on very narrow viewports so content remains usable.
const NARROW_RAIL_RATIO: f32 = 0.42;

// ---------------------------------------------------------------------------
// 1. All Steam Game Mode Settings Categories (Contract B2 + Legacy Compat)
// ---------------------------------------------------------------------------

/// All Steam Game Mode / SteamOS settings categories (Contract B2 superset).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(usize)]
pub enum SteamSettingsCategory {
    #[default]
    General = 0,
    System = 1,
    Security = 2,
    Internet = 3,
    Notifications = 4,
    Display = 5,
    Power = 6,
    Audio = 7,
    Bluetooth = 8,
    Controller = 9,
    Keyboard = 10,
    Customization = 11,
    Friends = 12,
    Downloads = 13,
    Cloud = 14,
    Family = 15,
    RemotePlay = 16,
    Storage = 17,
    Home = 18,
    Library = 19,
    Overlay = 20,
    Account = 21,
    Compatibility = 22,
    GameRecording = 23,
    Accessibility = 24,
    Developer = 25,
    CloudAndRemotePlay = 26,
    SecurityAndFamily = 27,
}

impl SteamSettingsCategory {
    /// Total number of Steam Game Mode settings categories.
    pub const COUNT: usize = 28;

    /// All categories in canonical order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::General,
        Self::System,
        Self::Security,
        Self::Internet,
        Self::Notifications,
        Self::Display,
        Self::Power,
        Self::Audio,
        Self::Bluetooth,
        Self::Controller,
        Self::Keyboard,
        Self::Customization,
        Self::Friends,
        Self::Downloads,
        Self::Cloud,
        Self::Family,
        Self::RemotePlay,
        Self::Storage,
        Self::Home,
        Self::Library,
        Self::Overlay,
        Self::Account,
        Self::Compatibility,
        Self::GameRecording,
        Self::Accessibility,
        Self::Developer,
        Self::CloudAndRemotePlay,
        Self::SecurityAndFamily,
    ];

    /// Zero-based index in `ALL`.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Look up a category by zero-based index.
    pub const fn from_index(index: usize) -> Option<Self> {
        if index < Self::COUNT {
            Some(Self::ALL[index])
        } else {
            None
        }
    }

    /// Next category in SteamOS order (wrapping from last to first).
    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::COUNT]
    }

    /// Previous category in SteamOS order (wrapping from first to last).
    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::COUNT - 1) % Self::COUNT]
    }

    /// English title matching SteamOS Game Mode.
    pub const fn title_en(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::System => "System",
            Self::Security => "Security",
            Self::Internet => "Internet",
            Self::Notifications => "Notifications",
            Self::Display => "Display",
            Self::Power => "Power",
            Self::Audio => "Audio",
            Self::Bluetooth => "Bluetooth",
            Self::Controller => "Controller",
            Self::Keyboard => "Keyboard",
            Self::Customization => "Customization",
            Self::Friends => "Friends",
            Self::Downloads => "Downloads",
            Self::Cloud => "Cloud",
            Self::Family => "Family",
            Self::RemotePlay => "Remote Play",
            Self::Storage => "Storage",
            Self::Home => "Home",
            Self::Library => "Library",
            Self::Overlay => "Overlay",
            Self::Account => "Account",
            Self::Compatibility => "Compatibility",
            Self::GameRecording => "Game Recording",
            Self::Accessibility => "Accessibility",
            Self::Developer => "Developer",
            Self::CloudAndRemotePlay => "Cloud & Remote Play",
            Self::SecurityAndFamily => "Security & Family",
        }
    }

    /// Simplified Chinese (`zh-CN`) title matching SteamOS Game Mode.
    pub const fn title_zh(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::System => "系统",
            Self::Security => "安全",
            Self::Internet => "互联网",
            Self::Notifications => "通知",
            Self::Display => "显示",
            Self::Power => "电源",
            Self::Audio => "音频",
            Self::Bluetooth => "蓝牙",
            Self::Controller => "控制器",
            Self::Keyboard => "键盘",
            Self::Customization => "自定义",
            Self::Friends => "好友",
            Self::Downloads => "下载",
            Self::Cloud => "云服务",
            Self::Family => "家庭",
            Self::RemotePlay => "远程畅玩",
            Self::Storage => "存储空间",
            Self::Home => "主页",
            Self::Library => "库",
            Self::Overlay => "游戏内叠加界面",
            Self::Account => "账户",
            Self::Compatibility => "兼容性",
            Self::GameRecording => "游戏录制",
            Self::Accessibility => "辅助功能",
            Self::Developer => "开发者",
            Self::CloudAndRemotePlay => "云存档与远程畅玩",
            Self::SecurityAndFamily => "安全与家庭",
        }
    }

    /// Localized category title (`zh-CN` for `Lang::SimplifiedChinese`, English otherwise).
    pub const fn title(self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.title_zh(),
            _ => self.title_en(),
        }
    }

    /// Localized category title resolved through `i18n::t!(...)` for the active UI language.
    pub fn localized_title(self) -> &'static str {
        match self {
            Self::General => i18n::t!("General"),
            Self::System => i18n::t!("System"),
            Self::Security => i18n::t!("Security"),
            Self::Internet => i18n::t!("Internet"),
            Self::Notifications => i18n::t!("Notifications"),
            Self::Display => i18n::t!("Display"),
            Self::Power => i18n::t!("Power"),
            Self::Audio => i18n::t!("Audio"),
            Self::Bluetooth => i18n::t!("Bluetooth"),
            Self::Controller => i18n::t!("Controller"),
            Self::Keyboard => i18n::t!("Keyboard"),
            Self::Customization => i18n::t!("Customization"),
            Self::Friends => i18n::t!("Friends"),
            Self::Downloads => i18n::t!("Downloads"),
            Self::Cloud => i18n::t!("Cloud"),
            Self::Family => i18n::t!("Family"),
            Self::RemotePlay => i18n::t!("Remote Play Together"),
            Self::Storage => i18n::t!("Storage"),
            Self::Home => i18n::t!("Home"),
            Self::Library => i18n::t!("Library"),
            Self::Overlay => i18n::t!("In-game overlay"),
            Self::Account => i18n::t!("Account"),
            Self::Compatibility => i18n::t!("Compatibility"),
            Self::GameRecording => i18n::t!("Game Recording"),
            Self::Accessibility => i18n::t!("Accessibility"),
            Self::Developer => i18n::t!("Developer"),
            Self::CloudAndRemotePlay => i18n::t!("Cloud"),
            Self::SecurityAndFamily => i18n::t!("Security"),
        }
    }

    /// English short description shown in category headers / summaries.
    pub const fn description_en(self) -> &'static str {
        match self {
            Self::General => "Language, time zone, startup behavior, and 24-hour clock.",
            Self::System => "OS updates, device info, beta channels, and hardware diagnostics.",
            Self::Security => "Lock screen PIN, wake-from-sleep lock, and sign-in protection.",
            Self::Internet => "Wi-Fi networks, wired connection status, and proxy preferences.",
            Self::Notifications => "Toast alerts, sounds, friend invites, and achievement popups.",
            Self::Display => "Resolution, refresh rate, scaling, HDR, and night mode.",
            Self::Power => "Sleep timers, battery charge limit, and dim-screen behavior.",
            Self::Audio => "Output device, volume balance, UI sounds, and microphone gain.",
            Self::Bluetooth => "Pair headphones, controllers, and wireless accessories.",
            Self::Controller => "Gamepad calibration, Steam Input, haptics, and button layout.",
            Self::Keyboard => "On-screen keyboard themes, layout, scale, and input languages.",
            Self::Customization => "Startup movies, visual skin, and Game Mode appearance.",
            Self::Friends => "Online status, chat privacy, and friend notifications.",
            Self::Downloads => "Download region, bandwidth cap, scheduling, and shader cache.",
            Self::Cloud => "Steam Cloud save synchronization and conflict preferences.",
            Self::Family => "Steam Family library sharing and parental PIN controls.",
            Self::RemotePlay => "Streaming quality, hardware decoding, and Remote Play Together.",
            Self::Storage => "Internal drive and SD card libraries, free space, and transfers.",
            Self::Home => "Home screen shelves, What's New feed, and recommendations.",
            Self::Library => "Library display density, collections, and hidden games.",
            Self::Overlay => "In-game overlay shortcut, pinned windows, and FPS counter.",
            Self::Account => "Signed-in account details, Steam Guard, and credentials.",
            Self::Compatibility => "Proton versions, per-game compatibility tools, and shaders.",
            Self::GameRecording => "Background ring buffer, manual clip capture, and storage quota.",
            Self::Accessibility => "High contrast, reduced motion, UI scale, and text legibility.",
            Self::Developer => "Developer tools, diagnostics, and advanced runtime toggles.",
            Self::CloudAndRemotePlay => "Steam Cloud sync, streaming quality, and Remote Play Together.",
            Self::SecurityAndFamily => "Lock screen PIN, Family View, and account sign-in protection.",
        }
    }

    /// Simplified Chinese (`zh-CN`) short description.
    pub const fn description_zh(self) -> &'static str {
        match self {
            Self::General => "语言、时区、启动行为与 24 小时制设置。",
            Self::System => "系统更新、设备信息、测试版通道与硬件诊断。",
            Self::Security => "锁屏 PIN 码、休眠唤醒锁定与账户登录保护。",
            Self::Internet => "Wi-Fi 网络、有线连接状态与代理偏好设置。",
            Self::Notifications => "弹窗提醒、提示音、好友邀请与成就通知。",
            Self::Display => "分辨率、刷新率、界面缩放、HDR 与夜间模式。",
            Self::Power => "睡眠计时、电池充电上限与息屏省电行为。",
            Self::Audio => "输出设备、音量平衡、界面音效与麦克风增益。",
            Self::Bluetooth => "配对耳机、手柄及其他无线外设。",
            Self::Controller => "手柄校准、Steam 输入、触觉反馈与按键布局。",
            Self::Keyboard => "屏幕键盘主题、布局、缩放与输入语言设置。",
            Self::Customization => "开机动画、皮肤外观与游戏模式视觉定制。",
            Self::Friends => "在线状态、聊天隐私与好友动态提醒。",
            Self::Downloads => "下载地区、带宽限制、计划任务与着色器缓存。",
            Self::Cloud => "Steam 云存档同步与冲突处理偏好。",
            Self::Family => "Steam 家庭游戏库共享与家长监护设置。",
            Self::RemotePlay => "串流画质、硬件解码与远程同乐设置。",
            Self::Storage => "内置存储与 SD 卡库管理、剩余空间与移动游戏。",
            Self::Home => "主页货架、新鲜事动态与游玩推荐。",
            Self::Library => "游戏库视图密度、合集与隐藏游戏管理。",
            Self::Overlay => "游戏内叠加界面快捷键、固定窗口与帧率显示。",
            Self::Account => "当前登录账户信息、令牌安全与凭据管理。",
            Self::Compatibility => "Proton 兼容层版本、单游戏兼容工具与着色器。",
            Self::GameRecording => "后台缓冲录制、手动录屏、画质与本地存储上限。",
            Self::Accessibility => "高对比度、减弱动效、界面缩放与文字可读性。",
            Self::Developer => "开发者工具、诊断日志与高级运行时选项。",
            Self::CloudAndRemotePlay => "Steam 云同步、串流画质与远程同乐设置。",
            Self::SecurityAndFamily => "锁屏 PIN 码、家庭监护与账户登录保护。",
        }
    }

    /// Localized short description (`zh-CN` for `Lang::SimplifiedChinese`, English otherwise).
    pub const fn description(self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.description_zh(),
            _ => self.description_en(),
        }
    }

    /// Bundled Phosphor icon glyph from `ui::icons` (guaranteed zero-tofu PUA scalar).
    pub const fn icon(self) -> &'static str {
        match self {
            Self::General => icons::GEAR,
            Self::System => icons::INFO,
            Self::Security => icons::LOCK,
            Self::Internet => icons::GLOBE,
            Self::Notifications => icons::BELL,
            Self::Display => icons::MONITOR,
            Self::Power => icons::LIGHTNING,
            Self::Audio => icons::SPEAKER_HIGH,
            Self::Bluetooth => icons::LINK,
            Self::Controller => icons::CONTROLLER,
            Self::Keyboard => icons::KEYBOARD,
            Self::Customization => icons::PALETTE,
            Self::Friends => icons::USERS,
            Self::Downloads => icons::DOWNLOAD,
            Self::Cloud => icons::CLOUD_CHECK,
            Self::Family => icons::USERS_THREE,
            Self::RemotePlay => icons::DESKTOP,
            Self::Storage => icons::DRIVES,
            Self::Home => icons::HOUSE,
            Self::Library => icons::BOOKS,
            Self::Overlay => icons::STACK,
            Self::Account => icons::USER_CIRCLE,
            Self::Compatibility => icons::PUZZLE,
            Self::GameRecording => icons::CAMERA,
            Self::Accessibility => icons::EYE,
            Self::Developer => icons::SLIDERS,
            Self::CloudAndRemotePlay => icons::CLOUD_CHECK,
            Self::SecurityAndFamily => icons::SHIELD,
        }
    }

    /// Short ASCII glyph/badge label useful for compact telemetry, tests, or icon fallbacks.
    pub const fn glyph_label(self) -> &'static str {
        match self {
            Self::General => "GEN",
            Self::System => "SYS",
            Self::Security => "PIN",
            Self::Internet => "NET",
            Self::Notifications => "NTF",
            Self::Display => "DSP",
            Self::Power => "PWR",
            Self::Audio => "AUD",
            Self::Bluetooth => "BT",
            Self::Controller => "PAD",
            Self::Keyboard => "KBD",
            Self::Customization => "CUS",
            Self::Friends => "FRD",
            Self::Downloads => "DL",
            Self::Cloud => "SYN",
            Self::Family => "FAM",
            Self::RemotePlay => "RMP",
            Self::Storage => "STO",
            Self::Home => "HOM",
            Self::Library => "LIB",
            Self::Overlay => "OVL",
            Self::Account => "ACC",
            Self::Compatibility => "CMP",
            Self::GameRecording => "REC",
            Self::Accessibility => "A11Y",
            Self::Developer => "DEV",
            Self::CloudAndRemotePlay => "CLD",
            Self::SecurityAndFamily => "SEC",
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Focus Pane & D-Pad Navigation State
// ---------------------------------------------------------------------------

/// Which pane currently owns D-pad focus in the dual-pane settings view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SettingsFocusPane {
    #[default]
    CategoryRail,
    ContentList,
}

/// Abstract D-pad / gamepad input actions for the dual-pane settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsNavAction {
    Up,
    Down,
    Left,
    Right,
    Confirm,
    Back,
}

/// Outcome returned by [`SteamSettingsNavState::handle_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsNavOutcome {
    /// Focus moved within the current pane.
    Moved,
    /// Focus moved from the category rail into the right content list.
    EnteredContent,
    /// Focus returned from the right content list to the category rail.
    ReturnedToRail,
    /// Confirm was pressed on a focused content row.
    ActivatedContent {
        category: SteamSettingsCategory,
        row: usize,
    },
    /// Back was pressed while already on the category rail (caller should close settings).
    ExitSettings,
    /// Input had no effect (e.g., clamped edge or empty content list).
    NoOp,
}

/// D-pad navigation state for the dual-pane Steam Game Mode settings renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SteamSettingsNavState {
    pub pane: SettingsFocusPane,
    pub selected_category: SteamSettingsCategory,
    pub content_row: usize,
    /// Whether Up/Down wraps around at the ends of the 14-item category rail.
    pub wrap_rail: bool,
    /// Whether Up/Down wraps around in the right content list (false = clamp).
    pub wrap_content: bool,
}

impl Default for SteamSettingsNavState {
    fn default() -> Self {
        Self::new()
    }
}

impl SteamSettingsNavState {
    /// Create a new navigation state focused on `General` in the category rail.
    pub const fn new() -> Self {
        Self {
            pane: SettingsFocusPane::CategoryRail,
            selected_category: SteamSettingsCategory::General,
            content_row: 0,
            wrap_rail: true,
            wrap_content: false,
        }
    }

    /// Create a new navigation state pre-selected to a specific category.
    pub const fn with_category(category: SteamSettingsCategory) -> Self {
        Self {
            pane: SettingsFocusPane::CategoryRail,
            selected_category: category,
            content_row: 0,
            wrap_rail: true,
            wrap_content: false,
        }
    }

    /// Zero-based index of the currently selected category (`0..14`).
    pub const fn category_index(&self) -> usize {
        self.selected_category.index()
    }

    /// Select a category directly and reset content row focus to the top.
    pub fn select_category(&mut self, category: SteamSettingsCategory) {
        if self.selected_category != category {
            self.selected_category = category;
            self.content_row = 0;
        }
    }

    /// Clamp `content_row` to valid bounds for the given row count.
    pub fn clamp_content_row(&mut self, content_row_count: usize) {
        if content_row_count == 0 {
            self.content_row = 0;
            if self.pane == SettingsFocusPane::ContentList {
                self.pane = SettingsFocusPane::CategoryRail;
            }
        } else if self.content_row >= content_row_count {
            self.content_row = content_row_count - 1;
        }
    }

    /// Move focus up within the active pane.
    pub fn move_up(&mut self, content_row_count: usize) -> SettingsNavOutcome {
        match self.pane {
            SettingsFocusPane::CategoryRail => {
                let idx = self.selected_category.index();
                if idx > 0 {
                    self.selected_category = SteamSettingsCategory::ALL[idx - 1];
                    self.content_row = 0;
                    SettingsNavOutcome::Moved
                } else if self.wrap_rail {
                    self.selected_category = self.selected_category.prev();
                    self.content_row = 0;
                    SettingsNavOutcome::Moved
                } else {
                    SettingsNavOutcome::NoOp
                }
            }
            SettingsFocusPane::ContentList => {
                if content_row_count == 0 {
                    self.pane = SettingsFocusPane::CategoryRail;
                    self.content_row = 0;
                    return SettingsNavOutcome::ReturnedToRail;
                }
                self.content_row = self.content_row.min(content_row_count - 1);
                if self.content_row > 0 {
                    self.content_row -= 1;
                    SettingsNavOutcome::Moved
                } else if self.wrap_content && content_row_count > 1 {
                    self.content_row = content_row_count - 1;
                    SettingsNavOutcome::Moved
                } else {
                    SettingsNavOutcome::NoOp
                }
            }
        }
    }

    /// Move focus down within the active pane.
    pub fn move_down(&mut self, content_row_count: usize) -> SettingsNavOutcome {
        match self.pane {
            SettingsFocusPane::CategoryRail => {
                let idx = self.selected_category.index();
                if idx + 1 < SteamSettingsCategory::COUNT {
                    self.selected_category = SteamSettingsCategory::ALL[idx + 1];
                    self.content_row = 0;
                    SettingsNavOutcome::Moved
                } else if self.wrap_rail {
                    self.selected_category = self.selected_category.next();
                    self.content_row = 0;
                    SettingsNavOutcome::Moved
                } else {
                    SettingsNavOutcome::NoOp
                }
            }
            SettingsFocusPane::ContentList => {
                if content_row_count == 0 {
                    self.pane = SettingsFocusPane::CategoryRail;
                    self.content_row = 0;
                    return SettingsNavOutcome::ReturnedToRail;
                }
                self.content_row = self.content_row.min(content_row_count - 1);
                if self.content_row + 1 < content_row_count {
                    self.content_row += 1;
                    SettingsNavOutcome::Moved
                } else if self.wrap_content && content_row_count > 1 {
                    self.content_row = 0;
                    SettingsNavOutcome::Moved
                } else {
                    SettingsNavOutcome::NoOp
                }
            }
        }
    }

    /// Transition from the category rail into the right content list.
    pub fn enter_content(&mut self, content_row_count: usize) -> SettingsNavOutcome {
        if content_row_count == 0 {
            return SettingsNavOutcome::NoOp;
        }
        self.content_row = self.content_row.min(content_row_count - 1);
        if self.pane == SettingsFocusPane::CategoryRail {
            self.pane = SettingsFocusPane::ContentList;
            SettingsNavOutcome::EnteredContent
        } else {
            SettingsNavOutcome::NoOp
        }
    }

    /// Return from the right content list back to the category rail.
    pub fn return_to_rail(&mut self) -> SettingsNavOutcome {
        if self.pane == SettingsFocusPane::ContentList {
            self.pane = SettingsFocusPane::CategoryRail;
            SettingsNavOutcome::ReturnedToRail
        } else {
            SettingsNavOutcome::NoOp
        }
    }

    /// Handle a single D-pad / confirm / back input action.
    pub fn handle_action(
        &mut self,
        action: SettingsNavAction,
        content_row_count: usize,
    ) -> SettingsNavOutcome {
        match action {
            SettingsNavAction::Up => self.move_up(content_row_count),
            SettingsNavAction::Down => self.move_down(content_row_count),
            SettingsNavAction::Right => match self.pane {
                SettingsFocusPane::CategoryRail => self.enter_content(content_row_count),
                SettingsFocusPane::ContentList => SettingsNavOutcome::NoOp,
            },
            SettingsNavAction::Confirm => match self.pane {
                SettingsFocusPane::CategoryRail => self.enter_content(content_row_count),
                SettingsFocusPane::ContentList => {
                    if content_row_count == 0 {
                        self.pane = SettingsFocusPane::CategoryRail;
                        self.content_row = 0;
                        SettingsNavOutcome::ReturnedToRail
                    } else {
                        self.content_row = self.content_row.min(content_row_count - 1);
                        SettingsNavOutcome::ActivatedContent {
                            category: self.selected_category,
                            row: self.content_row,
                        }
                    }
                }
            },
            SettingsNavAction::Left => self.return_to_rail(),
            SettingsNavAction::Back => match self.pane {
                SettingsFocusPane::ContentList => self.return_to_rail(),
                SettingsFocusPane::CategoryRail => SettingsNavOutcome::ExitSettings,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// 3. SteamOS Dual-Pane Layout Geometry
// ---------------------------------------------------------------------------

/// Computed dual-pane geometry for the SteamOS Game Mode Settings screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteamSettingsLayout {
    /// Clamped non-negative viewport rectangle.
    pub viewport: Rect,
    /// Left 280px category rail rectangle (`#171d25`).
    pub rail_rect: Rect,
    /// Padded inner area of the category rail for category rows.
    pub rail_inner_rect: Rect,
    /// 1px vertical divider rectangle (`#3d4450`).
    pub divider_rect: Rect,
    /// Right scrollable content pane rectangle (`#141a21`).
    pub content_rect: Rect,
    /// Padded inner area of the content pane (28px padding, capped at 1100px width).
    pub content_inner_rect: Rect,
    /// Effective padding applied around `content_inner_rect`.
    pub content_padding: f32,
    /// Standard row height (52px).
    pub row_height: f32,
    /// Category rail row height (44px).
    pub rail_row_height: f32,
}

impl SteamSettingsLayout {
    /// Compute the rectangle for category row `index` inside `rail_inner_rect`.
    pub fn rail_row_rect(&self, index: usize) -> Rect {
        let gap = 4.0;
        let y = self.rail_inner_rect.top() + index as f32 * (self.rail_row_height + gap);
        Rect::from_min_size(
            pos2(self.rail_inner_rect.left(), y),
            vec2(self.rail_inner_rect.width().max(0.0), self.rail_row_height),
        )
    }

    /// Compute a full-width content row rectangle inside `content_inner_rect` at `y_offset`.
    pub fn content_row_rect(&self, y_offset: f32, height: Option<f32>) -> Rect {
        let dy = if y_offset.is_finite() { y_offset } else { 0.0 };
        let h = height
            .filter(|v| v.is_finite())
            .unwrap_or(self.row_height)
            .max(0.0);
        Rect::from_min_size(
            pos2(self.content_inner_rect.left(), self.content_inner_rect.top() + dy),
            vec2(self.content_inner_rect.width().max(0.0), h),
        )
    }
}

/// Split `viewport` into exact SteamOS `sp.css` proportions:
/// - 280px left category rail (`#171d25`)
/// - 1px vertical divider (`#3d4450`)
/// - Right scrollable content pane (`#141a21`, max inner width 1100px) with 28px padding and 52px standard row height.
///
/// On very narrow or degenerate viewports, dimensions clamp gracefully so no
/// rectangle ever has negative width/height or overlaps an adjacent pane.
pub fn compute_settings_layout(viewport: Rect) -> SteamSettingsLayout {
    let safe_viewport = sanitize_viewport(viewport);
    let origin = safe_viewport.min;
    let total_w = safe_viewport.width().max(0.0);
    let total_h = safe_viewport.height().max(0.0);

    let divider_w = if total_w >= DIVIDER_WIDTH {
        DIVIDER_WIDTH
    } else {
        0.0
    };
    let usable_w = (total_w - divider_w).max(0.0);

    let rail_w = if total_w >= RAIL_WIDTH + divider_w + MIN_CONTENT_WIDTH_BEFORE_SHRINK {
        RAIL_WIDTH
    } else {
        (usable_w * NARROW_RAIL_RATIO).min(RAIL_WIDTH).max(0.0)
    };
    let content_w = (usable_w - rail_w).max(0.0);

    let rail_rect = Rect::from_min_size(origin, vec2(rail_w, total_h));
    let divider_rect = Rect::from_min_size(
        pos2(rail_rect.right(), origin.y),
        vec2(divider_w, total_h),
    );
    let content_rect = Rect::from_min_size(
        pos2(divider_rect.right(), origin.y),
        vec2(content_w, total_h),
    );

    let rail_pad_x = RAIL_PADDING_X.min(rail_w * 0.5).max(0.0);
    let rail_pad_y = RAIL_PADDING_Y.min(total_h * 0.5).max(0.0);
    let rail_inner_rect = Rect::from_min_size(
        pos2(rail_rect.left() + rail_pad_x, rail_rect.top() + rail_pad_y),
        vec2((rail_w - 2.0 * rail_pad_x).max(0.0), (total_h - 2.0 * rail_pad_y).max(0.0)),
    );

    let content_padding = CONTENT_PADDING
        .min(content_w * 0.5)
        .min(total_h * 0.5)
        .max(0.0);
    let content_inner_w = (content_w - 2.0 * content_padding)
        .max(0.0)
        .min(MAX_CONTENT_WIDTH);
    let content_inner_rect = Rect::from_min_size(
        pos2(
            content_rect.left() + content_padding,
            content_rect.top() + content_padding,
        ),
        vec2(
            content_inner_w,
            (total_h - 2.0 * content_padding).max(0.0),
        ),
    );

    SteamSettingsLayout {
        viewport: safe_viewport,
        rail_rect,
        rail_inner_rect,
        divider_rect,
        content_rect,
        content_inner_rect,
        content_padding,
        row_height: STANDARD_ROW_HEIGHT,
        rail_row_height: RAIL_ROW_HEIGHT,
    }
}

// ---------------------------------------------------------------------------
// 4. SteamOS egui 0.37 Painting Helpers
// ---------------------------------------------------------------------------

/// Paint the dual-pane SteamOS background chrome: left rail (`#171d25`),
/// 1px vertical divider (`#3d4450`), and right content pane (`#141a21`).
pub fn paint_settings_chrome(painter: &Painter, layout: &SteamSettingsLayout) {
    if rect_is_finite(layout.rail_rect) && layout.rail_rect.width() > 0.0 && layout.rail_rect.height() > 0.0 {
        painter.rect_filled(layout.rail_rect, CornerRadius::ZERO, COLOR_RAIL_BG);
    }
    if rect_is_finite(layout.divider_rect) && layout.divider_rect.width() > 0.0 && layout.divider_rect.height() > 0.0 {
        painter.rect_filled(layout.divider_rect, CornerRadius::ZERO, COLOR_DIVIDER);
    }
    if rect_is_finite(layout.content_rect) && layout.content_rect.width() > 0.0 && layout.content_rect.height() > 0.0 {
        painter.rect_filled(layout.content_rect, CornerRadius::ZERO, COLOR_CONTENT_BG);
    }
}

/// Paint a single category row in the left SteamOS rail.
///
/// - When `focused` is true: white focus pill (`#ffffff`) with dark ink (`#0e141b`)
///   and a subtle `#1a9fff` focus border.
/// - When `selected` is true (and focus is in the right content pane): subtle elevated
///   surface with a 3px `#1a9fff` left accent bar.
/// - Otherwise: transparent row with muted icon (`#8b929a`) and light label.
pub fn paint_settings_rail_row(
    painter: &Painter,
    rect: Rect,
    category: SteamSettingsCategory,
    lang: Lang,
    selected: bool,
    focused: bool,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let rounding = CornerRadius::same(4);

    if focused {
        painter.rect_filled(rect, rounding, COLOR_FOCUS_PILL);
        painter.rect_stroke(
            rect,
            rounding,
            Stroke::new(1.5, COLOR_ACCENT),
            StrokeKind::Inside,
        );
    } else if selected {
        painter.rect_filled(rect, rounding, COLOR_RAIL_ACTIVE_IDLE);
        let indicator = Rect::from_min_size(
            pos2(rect.left() + 2.0, rect.top() + 8.0),
            vec2(3.0, (rect.height() - 16.0).max(0.0)),
        );
        if indicator.height() > 0.0 {
            painter.rect_filled(indicator, CornerRadius::same(2), COLOR_ACCENT);
        }
    }

    let (icon_color, text_color) = if focused {
        (COLOR_FOCUS_TEXT, COLOR_FOCUS_TEXT)
    } else if selected {
        (COLOR_ACCENT, COLOR_TEXT_PRIMARY)
    } else {
        (COLOR_TEXT_SECONDARY, COLOR_TEXT_PRIMARY)
    };

    let center_y = rect.center().y;
    let icon_x = rect.left() + 14.0;
    let text_x = rect.left() + 42.0;

    if rect.width() > 36.0 {
        painter.text(
            pos2(icon_x, center_y),
            Align2::LEFT_CENTER,
            category.icon(),
            w::font(18.0),
            icon_color,
        );
    }

    let max_text_w = (rect.right() - text_x - 10.0).max(0.0);
    if max_text_w > 4.0 {
        let font = if focused || selected {
            w::font_semibold(16.0)
        } else {
            w::font(16.0)
        };
        paint::line(
            painter,
            pos2(text_x, center_y),
            Align2::LEFT_CENTER,
            category.title(lang),
            font,
            text_color,
            max_text_w,
        );
    }
}

/// Scaled typography and rule metrics for the SteamOS settings section header.
pub fn settings_section_header_metrics(scale: f32) -> (f32, f32, f32) {
    let s = if scale.is_finite() { scale.max(0.5) } else { 1.0 };
    (18.0 * s, 14.0 * s, (1.0 * s).max(1.0))
}

/// Paint a section header in the right SteamOS content pane at logical `scale = 1.0`.
///
/// Renders a `#1a9fff` uppercase/semibold title, an optional `#8b929a` secondary
/// subtitle, and a crisp bottom separator rule.
pub fn paint_settings_section_header(
    painter: &Painter,
    rect: Rect,
    title: &str,
    subtitle: Option<&str>,
) {
    paint_settings_section_header_scaled(painter, rect, title, subtitle, 1.0);
}

/// Paint a section header in the right SteamOS content pane scaled by `scale`.
///
/// Renders a `#1a9fff` bold title (`18 * scale`), an optional `#8b929a` secondary
/// subtitle (`14 * scale`), and a `(1 * scale).max(1.0)` bottom separator rule.
pub fn paint_settings_section_header_scaled(
    painter: &Painter,
    rect: Rect,
    title: &str,
    subtitle: Option<&str>,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let s = if scale.is_finite() { scale.max(0.5) } else { 1.0 };
    let (title_px, subtitle_px, rule_h) = settings_section_header_metrics(s);
    let max_w = rect.width().max(1.0);
    if let Some(sub) = subtitle {
        paint::line(
            painter,
            pos2(rect.left(), rect.top() + 2.0 * s),
            Align2::LEFT_TOP,
            title,
            w::font_bold(title_px),
            COLOR_ACCENT,
            max_w,
        );
        paint::line(
            painter,
            pos2(rect.left(), rect.top() + 24.0 * s),
            Align2::LEFT_TOP,
            sub,
            w::font(subtitle_px),
            COLOR_TEXT_SECONDARY,
            max_w,
        );
    } else {
        paint::line(
            painter,
            pos2(rect.left(), rect.center().y),
            Align2::LEFT_CENTER,
            title,
            w::font_bold(title_px),
            COLOR_ACCENT,
            max_w,
        );
    }

    let rule = Rect::from_min_size(
        pos2(rect.left(), (rect.bottom() - rule_h).max(rect.top())),
        vec2(rect.width(), rule_h),
    );
    painter.rect_filled(rule, CornerRadius::ZERO, COLOR_DIVIDER);
}

/// Paint a standard SteamOS settings value row (52px standard height).
///
/// - When `focused` is true: `#ffffff` focus pill with `#0e141b` dark text and
///   `#1a9fff` accent border/value highlight.
/// - When `focused` is false: subtle `#1b222c` surface with `#f2f5f8` label,
///   `#8b929a` secondary description, and `#1a9fff` right-aligned value text.
pub fn paint_settings_value_row(
    painter: &Painter,
    rect: Rect,
    label: &str,
    description: Option<&str>,
    value: &str,
    focused: bool,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let rounding = CornerRadius::same(4);
    if focused {
        painter.rect_filled(rect, rounding, COLOR_FOCUS_PILL);
        painter.rect_stroke(
            rect,
            rounding,
            Stroke::new(1.5, COLOR_ACCENT),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, rounding, COLOR_ROW_SURFACE);
    }

    let (label_color, desc_color, value_color) = if focused {
        (COLOR_FOCUS_TEXT, COLOR_FOCUS_SECONDARY_TEXT, COLOR_FOCUS_TEXT)
    } else {
        (COLOR_TEXT_PRIMARY, COLOR_TEXT_SECONDARY, COLOR_ACCENT)
    };

    let pad_x = 16.0;
    let inner_left = rect.left() + pad_x;
    let inner_right = rect.right() - pad_x;
    let inner_w = (inner_right - inner_left).max(0.0);
    if inner_w <= 4.0 {
        return;
    }

    let value_font = w::font_semibold(15.0);
    let value_max_w = if value.is_empty() {
        0.0
    } else {
        paint::text_width(painter, value, value_font.clone()).min(inner_w * 0.45)
    };

    if !value.is_empty() && value_max_w > 2.0 {
        paint::line(
            painter,
            pos2(inner_right, rect.center().y),
            Align2::RIGHT_CENTER,
            value,
            value_font,
            value_color,
            value_max_w,
        );
    }

    let label_gap = if value_max_w > 0.0 { 16.0 } else { 0.0 };
    let label_max_w = (inner_w - value_max_w - label_gap).max(0.0);
    if label_max_w <= 4.0 {
        return;
    }

    let label_font = if focused {
        w::font_semibold(16.0)
    } else {
        w::font(16.0)
    };

    if let Some(desc) = description.filter(|d| !d.is_empty()) {
        let top_y = rect.center().y - 9.0;
        let bottom_y = rect.center().y + 10.0;
        paint::line(
            painter,
            pos2(inner_left, top_y),
            Align2::LEFT_CENTER,
            label,
            label_font,
            label_color,
            label_max_w,
        );
        paint::line(
            painter,
            pos2(inner_left, bottom_y),
            Align2::LEFT_CENTER,
            desc,
            w::font(12.5),
            desc_color,
            label_max_w,
        );
    } else {
        paint::line(
            painter,
            pos2(inner_left, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            label_font,
            label_color,
            label_max_w,
        );
    }
}

/// Paint a segmented storage category breakdown bar (Games / Shaders / Compatdata / Workshop / Free).
pub fn paint_storage_breakdown_bar(
    painter: &Painter,
    rect: Rect,
    segments: &[(f32, Color32)],
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let rounding = CornerRadius::same(4);
    painter.rect_filled(rect, rounding, COLOR_RAIL_ACTIVE_IDLE);
    let mut x = rect.left();
    for &(frac, color) in segments {
        let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
        let w = (rect.width() * f).min(rect.right() - x).max(0.0);
        if w > 0.5 {
            let seg = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
            painter.rect_filled(seg, CornerRadius::same(2), color);
            x += w;
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_categories_match_contract_b2_icons_labels_and_zero_tofu() {
        let expected = [
            SteamSettingsCategory::General,
            SteamSettingsCategory::System,
            SteamSettingsCategory::Security,
            SteamSettingsCategory::Internet,
            SteamSettingsCategory::Notifications,
            SteamSettingsCategory::Display,
            SteamSettingsCategory::Power,
            SteamSettingsCategory::Audio,
            SteamSettingsCategory::Bluetooth,
            SteamSettingsCategory::Controller,
            SteamSettingsCategory::Keyboard,
            SteamSettingsCategory::Customization,
            SteamSettingsCategory::Friends,
            SteamSettingsCategory::Downloads,
            SteamSettingsCategory::Cloud,
            SteamSettingsCategory::Family,
            SteamSettingsCategory::RemotePlay,
            SteamSettingsCategory::Storage,
            SteamSettingsCategory::Home,
            SteamSettingsCategory::Library,
            SteamSettingsCategory::Overlay,
            SteamSettingsCategory::Account,
            SteamSettingsCategory::Compatibility,
            SteamSettingsCategory::GameRecording,
            SteamSettingsCategory::Accessibility,
            SteamSettingsCategory::Developer,
            SteamSettingsCategory::CloudAndRemotePlay,
            SteamSettingsCategory::SecurityAndFamily,
        ];

        assert_eq!(SteamSettingsCategory::COUNT, 28);
        assert_eq!(SteamSettingsCategory::ALL, expected);

        let mut en_titles = HashSet::new();
        let mut zh_titles = HashSet::new();
        let mut glyph_labels = HashSet::new();

        for (i, &cat) in SteamSettingsCategory::ALL.iter().enumerate() {
            assert_eq!(cat.index(), i);
            assert_eq!(SteamSettingsCategory::from_index(i), Some(cat));

            let en = cat.title_en();
            let zh = cat.title_zh();
            let localized = cat.localized_title();
            let desc_en = cat.description_en();
            let desc_zh = cat.description_zh();
            let icon = cat.icon();
            let glyph = cat.glyph_label();

            assert!(!en.is_empty(), "missing en title for {cat:?}");
            assert!(!zh.is_empty(), "missing zh-CN title for {cat:?}");
            assert!(!localized.is_empty(), "missing localized title for {cat:?}");
            assert!(!desc_en.is_empty(), "missing en description for {cat:?}");
            assert!(!desc_zh.is_empty(), "missing zh-CN description for {cat:?}");
            assert!(!icon.is_empty(), "missing icon for {cat:?}");
            assert!(!glyph.is_empty(), "missing glyph label for {cat:?}");

            // Zero-tofu guarantee: every icon must be a single Phosphor PUA scalar in ui::icons::ALL.
            let mut chars = icon.chars();
            let ch = chars.next().expect("icon scalar");
            assert!(chars.next().is_none(), "icon for {cat:?} must be single scalar");
            assert!(
                ('\u{E000}'..='\u{F8FF}').contains(&ch),
                "icon for {cat:?} must reside in Phosphor PUA block"
            );
            assert!(
                icons::ALL.iter().any(|&(_, g)| g == icon),
                "icon for {cat:?} must be a bundled ui::icons constant"
            );

            assert_eq!(cat.title(Lang::English), en);
            assert_eq!(cat.title(Lang::SimplifiedChinese), zh);
            assert_eq!(cat.description(Lang::English), desc_en);
            assert_eq!(cat.description(Lang::SimplifiedChinese), desc_zh);

            assert!(en_titles.insert(en), "duplicate en title: {en}");
            assert!(zh_titles.insert(zh), "duplicate zh-CN title: {zh}");
            assert!(glyph_labels.insert(glyph), "duplicate glyph label: {glyph}");
        }

        assert_eq!(SteamSettingsCategory::from_index(SteamSettingsCategory::COUNT), None);
        assert_eq!(
            SteamSettingsCategory::General.prev(),
            SteamSettingsCategory::SecurityAndFamily
        );
        assert_eq!(
            SteamSettingsCategory::SecurityAndFamily.next(),
            SteamSettingsCategory::General
        );
    }

    #[test]
    fn nav_state_rail_wrapping_and_clamping() {
        let mut nav = SteamSettingsNavState::new();
        assert_eq!(nav.pane, SettingsFocusPane::CategoryRail);
        assert_eq!(nav.selected_category, SteamSettingsCategory::General);

        // Wrapping enabled by default on rail: Up from General wraps to SecurityAndFamily.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Up, 5),
            SettingsNavOutcome::Moved
        );
        assert_eq!(
            nav.selected_category,
            SteamSettingsCategory::SecurityAndFamily
        );

        // Down from SecurityAndFamily wraps back to General.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Down, 5),
            SettingsNavOutcome::Moved
        );
        assert_eq!(nav.selected_category, SteamSettingsCategory::General);

        // With wrap_rail = false, Up at top clamps cleanly.
        nav.wrap_rail = false;
        assert_eq!(
            nav.handle_action(SettingsNavAction::Up, 5),
            SettingsNavOutcome::NoOp
        );
        assert_eq!(nav.selected_category, SteamSettingsCategory::General);

        nav.select_category(SteamSettingsCategory::SecurityAndFamily);
        assert_eq!(
            nav.handle_action(SettingsNavAction::Down, 5),
            SettingsNavOutcome::NoOp
        );
        assert_eq!(
            nav.selected_category,
            SteamSettingsCategory::SecurityAndFamily
        );
    }

    #[test]
    fn nav_state_rail_to_content_and_back() {
        let mut nav = SteamSettingsNavState::with_category(SteamSettingsCategory::Display);
        assert_eq!(nav.pane, SettingsFocusPane::CategoryRail);

        // Empty content list cannot be entered.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Right, 0),
            SettingsNavOutcome::NoOp
        );
        assert_eq!(nav.pane, SettingsFocusPane::CategoryRail);

        // Right enters ContentList when rows exist.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Right, 3),
            SettingsNavOutcome::EnteredContent
        );
        assert_eq!(nav.pane, SettingsFocusPane::ContentList);
        assert_eq!(nav.content_row, 0);

        // Up clamps at row 0 when wrap_content is false.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Up, 3),
            SettingsNavOutcome::NoOp
        );
        assert_eq!(nav.content_row, 0);

        // Down moves through rows and clamps at the end.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Down, 3),
            SettingsNavOutcome::Moved
        );
        assert_eq!(nav.content_row, 1);
        assert_eq!(
            nav.handle_action(SettingsNavAction::Down, 3),
            SettingsNavOutcome::Moved
        );
        assert_eq!(nav.content_row, 2);
        assert_eq!(
            nav.handle_action(SettingsNavAction::Down, 3),
            SettingsNavOutcome::NoOp
        );
        assert_eq!(nav.content_row, 2);

        // Confirm activates focused content row.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Confirm, 3),
            SettingsNavOutcome::ActivatedContent {
                category: SteamSettingsCategory::Display,
                row: 2,
            }
        );

        // Left returns to category rail keeping selected category.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Left, 3),
            SettingsNavOutcome::ReturnedToRail
        );
        assert_eq!(nav.pane, SettingsFocusPane::CategoryRail);
        assert_eq!(nav.selected_category, SteamSettingsCategory::Display);

        // Confirm from rail also enters content list.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Confirm, 3),
            SettingsNavOutcome::EnteredContent
        );
        assert_eq!(nav.pane, SettingsFocusPane::ContentList);

        // Back from content returns to rail; Back from rail exits settings.
        assert_eq!(
            nav.handle_action(SettingsNavAction::Back, 3),
            SettingsNavOutcome::ReturnedToRail
        );
        assert_eq!(nav.pane, SettingsFocusPane::CategoryRail);
        assert_eq!(
            nav.handle_action(SettingsNavAction::Back, 3),
            SettingsNavOutcome::ExitSettings
        );
    }

    fn assert_layout_invariants(layout: &SteamSettingsLayout) {
        let rects = [
            layout.viewport,
            layout.rail_rect,
            layout.rail_inner_rect,
            layout.divider_rect,
            layout.content_rect,
            layout.content_inner_rect,
        ];
        for r in rects {
            assert!(r.width() >= 0.0, "negative width: {r:?}");
            assert!(r.height() >= 0.0, "negative height: {r:?}");
        }

        // Contiguous, non-overlapping horizontal partition.
        assert!((layout.rail_rect.left() - layout.viewport.left()).abs() <= 1e-3);
        assert!((layout.rail_rect.right() - layout.divider_rect.left()).abs() <= 1e-3);
        assert!((layout.divider_rect.right() - layout.content_rect.left()).abs() <= 1e-3);
        assert!((layout.content_rect.right() - layout.viewport.right()).abs() <= 1e-3);

        // Inner rects stay inside their outer panes.
        assert!(layout.rail_inner_rect.left() >= layout.rail_rect.left() - 1e-3);
        assert!(layout.rail_inner_rect.right() <= layout.rail_rect.right() + 1e-3);
        assert!(layout.rail_inner_rect.top() >= layout.rail_rect.top() - 1e-3);
        assert!(layout.rail_inner_rect.bottom() <= layout.rail_rect.bottom() + 1e-3);

        assert!(layout.content_inner_rect.left() >= layout.content_rect.left() - 1e-3);
        assert!(layout.content_inner_rect.right() <= layout.content_rect.right() + 1e-3);
        assert!(layout.content_inner_rect.top() >= layout.content_rect.top() - 1e-3);
        assert!(layout.content_inner_rect.bottom() <= layout.content_rect.bottom() + 1e-3);
    }

    #[test]
    fn layout_1080p_at_150_percent_and_800p_at_100_percent() {
        // 1920x1080 @ 150% DPI => 1280x720 logical points.
        let layout_1080p_150 = compute_settings_layout(Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(1280.0, 720.0),
        ));
        assert_layout_invariants(&layout_1080p_150);
        assert_eq!(layout_1080p_150.rail_rect.width(), 280.0);
        assert_eq!(layout_1080p_150.divider_rect.width(), 1.0);
        assert_eq!(layout_1080p_150.content_rect.width(), 999.0);
        assert_eq!(layout_1080p_150.content_padding, 28.0);
        assert_eq!(layout_1080p_150.row_height, 52.0);
        assert_eq!(layout_1080p_150.content_inner_rect.width(), 999.0 - 56.0);
        assert_eq!(layout_1080p_150.content_inner_rect.height(), 720.0 - 56.0);

        // 1280x800 @ 100% DPI (Steam Deck native 800p).
        let layout_800p_100 = compute_settings_layout(Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(1280.0, 800.0),
        ));
        assert_layout_invariants(&layout_800p_100);
        assert_eq!(layout_800p_100.rail_rect.width(), 280.0);
        assert_eq!(layout_800p_100.divider_rect.width(), 1.0);
        assert_eq!(layout_800p_100.content_rect.width(), 999.0);
        assert_eq!(layout_800p_100.content_padding, 28.0);
        assert_eq!(layout_800p_100.row_height, 52.0);
        assert_eq!(layout_800p_100.content_inner_rect.height(), 800.0 - 56.0);

        // 1920x1080 @ 100% DPI caps right pane inner content width at 1100px.
        let layout_1080p_100 = compute_settings_layout(Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(1920.0, 1080.0),
        ));
        assert_layout_invariants(&layout_1080p_100);
        assert_eq!(layout_1080p_100.rail_rect.width(), 280.0);
        assert_eq!(layout_1080p_100.divider_rect.width(), 1.0);
        assert_eq!(layout_1080p_100.content_rect.width(), 1639.0);
        assert_eq!(layout_1080p_100.content_inner_rect.width(), MAX_CONTENT_WIDTH);
    }

    #[test]
    fn layout_tiny_and_degenerate_viewports_never_overlap_or_go_negative() {
        let cases = [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 200.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(120.0, 80.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 20.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.5, 0.5)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)),
            Rect::from_min_size(pos2(64.0, 32.0), vec2(240.0, 160.0)),
        ];

        for vp in cases {
            let layout = compute_settings_layout(vp);
            assert_layout_invariants(&layout);
            let row0 = layout.content_row_rect(0.0, None);
            assert!(row0.width() >= 0.0);
            assert_eq!(row0.height(), STANDARD_ROW_HEIGHT);
        }
    }

    #[test]
    fn steamos_color_palette_matches_exact_hex_spec() {
        assert_eq!(COLOR_RAIL_BG, SpPalette::GREYNEUTRAL_4);
        assert_eq!(COLOR_DIVIDER, SpPalette::GREYNEUTRAL_8);
        assert_eq!(COLOR_CONTENT_BG, SpPalette::GREYNEUTRAL_3);
        assert_eq!(COLOR_FOCUS_PILL, SpPalette::FOCUS_BG);
        assert_eq!(COLOR_FOCUS_TEXT, SpPalette::FOCUS_INK);
        assert_eq!(COLOR_FOCUS_SECONDARY_TEXT, SpPalette::GREYNEUTRAL_8);
        assert_eq!(COLOR_ACCENT, SpPalette::BLUE_8);
        assert_eq!(COLOR_TEXT_PRIMARY, SpPalette::GREYNEUTRAL_12);
        assert_eq!(COLOR_TEXT_SECONDARY, SpPalette::GREYNEUTRAL_11);
        assert_eq!(COLOR_ROW_SURFACE, SpPalette::GREYNEUTRAL_5);
        assert_eq!(COLOR_RAIL_ACTIVE_IDLE, SpPalette::GREYNEUTRAL_6);
        assert_eq!(RAIL_WIDTH, 280.0);
        assert_eq!(MAX_CONTENT_WIDTH, 1100.0);
        assert!(scaled_rail_row_height(0.67) >= 44.0);
        assert!(scaled_rail_row_height(1.0) >= 52.0);
        assert!(scaled_rail_row_height(f32::NAN) >= 44.0);
    }

    #[test]
    fn settings_section_header_metrics_scale_with_bigpicture_factor() {
        let (t1, s1, r1) = settings_section_header_metrics(1.0);
        assert_eq!((t1, s1, r1), (18.0, 14.0, 1.0));

        let (t_odin, s_odin, r_odin) = settings_section_header_metrics(2.07);
        assert!((t_odin - 18.0 * 2.07).abs() < 1e-3);
        assert!((s_odin - 14.0 * 2.07).abs() < 1e-3);
        assert!((r_odin - 2.07).abs() < 1e-3);

        let (t_nan, s_nan, r_nan) = settings_section_header_metrics(f32::NAN);
        assert_eq!((t_nan, s_nan, r_nan), (18.0, 14.0, 1.0));
    }

    #[test]
    fn settings_hit_targets_focus_contrast_and_nan_resilience() {
        use super::super::steam_skin_widgets::contrast_ratio;

        // Crisp white-inverted focus contrast must meet WCAG AAA (>= 7:1).
        assert!(contrast_ratio(COLOR_FOCUS_TEXT, COLOR_FOCUS_PILL) >= 7.0);
        assert!(contrast_ratio(COLOR_FOCUS_SECONDARY_TEXT, COLOR_FOCUS_PILL) >= 7.0);

        // Rail and content row heights always enforce >= 44px across scales and NaN.
        assert!(RAIL_ROW_HEIGHT >= 44.0);
        assert!(STANDARD_ROW_HEIGHT >= 44.0);
        for s in [0.67_f32, 1.0, 1.5, 0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(scaled_rail_row_height(s) >= 44.0, "rail height failed for scale {s}");
            assert!(scaled_content_row_height(s) >= 44.0, "content height failed for scale {s}");
        }

        // NaN/Inf viewports produce strictly finite, non-negative layout rects.
        let bad_vp = Rect::from_min_max(pos2(f32::NAN, f32::INFINITY), pos2(f32::NEG_INFINITY, f32::NAN));
        let layout = compute_settings_layout(bad_vp);
        assert_layout_invariants(&layout);
        assert!(rect_is_finite(layout.viewport));
        assert!(rect_is_finite(layout.rail_rect));
        assert!(rect_is_finite(layout.content_rect));
        let row = layout.content_row_rect(f32::NAN, Some(f32::INFINITY));
        assert!(rect_is_finite(row));
        assert!(row.height() >= 44.0);
    }
}
