//! SteamOS / Steam Deck Game Mode skin for the Game Detail screen below the
//! hero banner: primary action bar, compact icon actions, metadata columns,
//! sub-tab bar, and achievement progress card.

#![allow(dead_code)]

use egui::text::LayoutJob;
use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::{icons, widgets as w};

use super::steam_sp_tokens::SpPalette;

/// SteamOS Game Mode exact `sp.css` neutral-grey palette tokens for the detail header,
/// consolidated onto [`SpPalette`] as single source of truth.
pub const STEAM_PLAY_GREEN: Color32 = SpPalette::PLAY_GREEN;
pub const STEAM_ACTION_BLUE: Color32 = SpPalette::BLUE_8;
pub const STEAM_UPDATE_BLUE: Color32 = SpPalette::BLUE_8;
pub const STEAM_RESUME_BLUE: Color32 = SpPalette::BLUE_9;
pub const STEAM_UNAVAILABLE_BG: Color32 = SpPalette::GREYNEUTRAL_8;

pub const STEAM_VIEWPORT_BG: Color32 = SpPalette::GREYNEUTRAL_3;
pub const STEAM_STRIP_BG: Color32 = SpPalette::GREYNEUTRAL_3;
pub const STEAM_CARD_BG: Color32 = SpPalette::GREYNEUTRAL_6;
pub const STEAM_BORDER: Color32 = SpPalette::GREYNEUTRAL_8;
pub const STEAM_ICON_BTN_BG: Color32 = SpPalette::GREYNEUTRAL_6;
pub const STEAM_ICON_BTN_FOCUS_BG: Color32 = SpPalette::GREYNEUTRAL_7;
pub const STEAM_TEXT_PRIMARY: Color32 = SpPalette::HIGH_EMPHASIS;
pub const STEAM_TEXT_ON_ACCENT: Color32 = SpPalette::FOCUS_INK;
pub const STEAM_TEXT_MUTED: Color32 = SpPalette::GREYNEUTRAL_11;
pub const STEAM_TEXT_DIM: Color32 = SpPalette::GREYNEUTRAL_10;
pub const STEAM_FAVORITE_GOLD: Color32 = SpPalette::AMBER;
pub const STEAM_WARNING_AMBER: Color32 = SpPalette::AMBER;
pub const STEAM_ERROR_RED: Color32 = SpPalette::DANGER;
/// WCAG AA lightened tint of [`SpPalette::DANGER`] for legible error text on [`SpPalette::GREYNEUTRAL_3`].
pub const STEAM_ERROR_TEXT: Color32 = Color32::from_rgb(0xf2, 0x6b, 0x52);
pub const STEAM_PROTON_CYAN: Color32 = SpPalette::FRIEND_ONLINE;
pub const STEAM_MIN_HIT_TARGET: f32 = 44.0;

/// Layout constants matching SteamOS Game Mode proportions.
pub const HERO_HEIGHT_RATIO: f32 = 0.38;
pub const HERO_MIN_HEIGHT: f32 = 180.0;
pub const HERO_MAX_HEIGHT: f32 = 360.0;
pub const ACTION_STRIP_HEIGHT: f32 = 68.0;
pub const SUBTAB_BAR_HEIGHT: f32 = 44.0;

/// Primary action button state on the Game Detail action bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PrimaryActionKind {
    #[default]
    Play,
    Running,
    Install,
    Update,
    ResumeDownload,
    Unavailable,
}

impl PrimaryActionKind {
    pub const ALL: [Self; 6] = [
        Self::Play,
        Self::Running,
        Self::Install,
        Self::Update,
        Self::ResumeDownload,
        Self::Unavailable,
    ];

    pub fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            match self {
                Self::Play => "开始游戏",
                Self::Running => "正在运行",
                Self::Install => "安装",
                Self::Update => "更新",
                Self::ResumeDownload => "继续下载",
                Self::Unavailable => "不可用",
            }
        } else {
            match self {
                Self::Play => "Play",
                Self::Running => "Running",
                Self::Install => "Install",
                Self::Update => "Update",
                Self::ResumeDownload => "Resume",
                Self::Unavailable => "Unavailable",
            }
        }
    }

    pub fn label_for(self, lang: i18n::Lang) -> &'static str {
        self.label(lang == i18n::Lang::SimplifiedChinese)
    }

    pub fn fill_color(self) -> Color32 {
        match self {
            Self::Play => STEAM_PLAY_GREEN,
            Self::Running => STEAM_ACTION_BLUE,
            Self::Install => STEAM_ACTION_BLUE,
            Self::Update => STEAM_UPDATE_BLUE,
            Self::ResumeDownload => STEAM_RESUME_BLUE,
            Self::Unavailable => STEAM_UNAVAILABLE_BG,
        }
    }

    pub fn text_color(self) -> Color32 {
        match self {
            // WCAG AA+ dark ink (#0e141b) on vibrant #59bf40 / #1a9fff / #3b9eff CTAs,
            // and #b8bcbf (--color-greyneutral-12) on #3d4450 unavailable surface.
            Self::Unavailable => SpPalette::GREYNEUTRAL_12,
            _ => STEAM_TEXT_ON_ACCENT,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Play => icons::PLAY,
            Self::Running => icons::STOP,
            Self::Install => icons::DOWNLOAD,
            Self::Update => icons::REFRESH,
            Self::ResumeDownload => icons::DOWNLOAD,
            Self::Unavailable => icons::LOCK,
        }
    }

    pub fn is_interactive(self) -> bool {
        !matches!(self, Self::Unavailable)
    }
}

/// Steam Cloud sync badge state shown in the metadata strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CloudBadgeState {
    #[default]
    UpToDate,
    Syncing,
    Conflict,
    OfflineLocal,
    Unsupported,
}

impl CloudBadgeState {
    pub const ALL: [Self; 5] = [
        Self::UpToDate,
        Self::Syncing,
        Self::Conflict,
        Self::OfflineLocal,
        Self::Unsupported,
    ];

    pub fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            match self {
                Self::UpToDate => "最新",
                Self::Syncing => "正在同步",
                Self::Conflict => "云冲突",
                Self::OfflineLocal => "本地存档",
                Self::Unsupported => "不支持",
            }
        } else {
            match self {
                Self::UpToDate => "Up to date",
                Self::Syncing => "Syncing",
                Self::Conflict => "Cloud conflict",
                Self::OfflineLocal => "Offline local",
                Self::Unsupported => "Unsupported",
            }
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            Self::UpToDate => STEAM_PLAY_GREEN,
            Self::Syncing => STEAM_ACTION_BLUE,
            Self::Conflict => STEAM_WARNING_AMBER,
            Self::OfflineLocal => STEAM_TEXT_MUTED,
            Self::Unsupported => STEAM_TEXT_MUTED,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::UpToDate => icons::CLOUD_CHECK,
            Self::Syncing => icons::REFRESH,
            Self::Conflict => icons::WARNING,
            Self::OfflineLocal => icons::DRIVES,
            Self::Unsupported => icons::MINUS,
        }
    }
}

/// Compatibility badge shown in the right-side metadata strip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompatBadgeKind {
    #[default]
    VerifiedOdin3,
    Playable,
    Unsupported,
    NativeLinux,
    ProtonFex,
}

impl CompatBadgeKind {
    pub const ALL: [Self; 5] = [
        Self::VerifiedOdin3,
        Self::Playable,
        Self::Unsupported,
        Self::NativeLinux,
        Self::ProtonFex,
    ];

    pub fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            match self {
                Self::VerifiedOdin3 => "Odin3 已验证",
                Self::Playable => "可玩",
                Self::Unsupported => "不支持",
                Self::NativeLinux => "Linux 原生",
                Self::ProtonFex => "Proton / FEX",
            }
        } else {
            match self {
                Self::VerifiedOdin3 => "Odin3 Verified",
                Self::Playable => "Playable",
                Self::Unsupported => "Unsupported",
                Self::NativeLinux => "Linux Native",
                Self::ProtonFex => "Proton / FEX",
            }
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            Self::VerifiedOdin3 => STEAM_PLAY_GREEN,
            Self::Playable => STEAM_WARNING_AMBER,
            Self::Unsupported => STEAM_ERROR_TEXT,
            Self::NativeLinux => STEAM_ACTION_BLUE,
            Self::ProtonFex => STEAM_PROTON_CYAN,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::VerifiedOdin3 => icons::CHECK,
            Self::Playable => icons::INFO,
            Self::Unsupported => icons::WARNING,
            Self::NativeLinux => icons::LINUX,
            Self::ProtonFex => icons::LIGHTNING,
        }
    }
}

/// Sub-tabs beneath the Game Detail action bar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GameDetailSubTab {
    #[default]
    Activity,
    Friends,
    Achievements,
    Dlc,
    Media,
    Guides,
}

impl GameDetailSubTab {
    pub const ALL: [Self; 6] = [
        Self::Activity,
        Self::Friends,
        Self::Achievements,
        Self::Dlc,
        Self::Media,
        Self::Guides,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Activity => 0,
            Self::Friends => 1,
            Self::Achievements => 2,
            Self::Dlc => 3,
            Self::Media => 4,
            Self::Guides => 5,
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Step forward or backward by `delta` tabs with wrap-around.
    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as i128;
        let idx = (self.index() as i128 + delta as i128).rem_euclid(len) as usize;
        Self::ALL[idx]
    }

    /// Localized tab label via `i18n::t!()` for the active application language.
    pub fn localized_label(self) -> &'static str {
        match self {
            Self::Activity => i18n::t!("Activity"),
            Self::Friends => i18n::t!("Friends"),
            Self::Achievements => i18n::t!("Achievements"),
            Self::Dlc => i18n::t!("DLC"),
            Self::Media => i18n::t!("Media"),
            Self::Guides => i18n::t!("Guides"),
        }
    }

    pub fn label(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            match self {
                Self::Activity => "动态",
                Self::Friends => "好友",
                Self::Achievements => "成就",
                Self::Dlc => "DLC",
                Self::Media => "媒体",
                Self::Guides => "指南",
            }
        } else {
            match self {
                Self::Activity => "Activity",
                Self::Friends => "Friends",
                Self::Achievements => "Achievements",
                Self::Dlc => "DLC",
                Self::Media => "Media",
                Self::Guides => "Guides",
            }
        }
    }
}

/// Focus target within the Game Detail action bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DetailActionFocus {
    Primary,
    Controller,
    Manage,
    Info,
    Favorite,
}

/// Complete specification for rendering the Game Detail header & sub-tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameDetailHeaderSpec {
    pub title: String,
    pub primary_action: PrimaryActionKind,
    pub play_time_label: String,
    pub last_played_label: String,
    pub cloud_state: CloudBadgeState,
    pub compat_badge: CompatBadgeKind,
    pub is_favorite: bool,
    pub has_controller_layout: bool,
    pub active_tab: GameDetailSubTab,
}

/// Achievement progress summary rendered inside the content viewport.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AchievementProgressSpec {
    pub unlocked: u32,
    pub total: u32,
    pub recent_names: Vec<String>,
}

impl AchievementProgressSpec {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.unlocked.min(self.total) as f32 / self.total as f32).clamp(0.0, 1.0)
        }
    }

    pub fn percent(&self) -> u32 {
        (self.fraction() * 100.0).round() as u32
    }
}

/// Non-overlapping SteamOS Game Detail layout rects derived from `viewport`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DetailLayout {
    pub viewport: Rect,
    pub hero_banner: Rect,
    pub action_meta_strip: Rect,
    pub primary_button: Rect,
    /// Compact icon buttons: `[Controller, Manage/Gear, Game Info, Favorite]`.
    pub icon_buttons: [Rect; 4],
    pub metadata_strip: Rect,
    /// Metadata columns: `[Last Played, Play Time, Cloud Saves, Compatibility]`.
    pub metadata_columns: [Rect; 4],
    pub subtab_bar: Rect,
    pub subtab_rects: [Rect; 6],
    pub content_viewport: Rect,
}

/// Compute exact non-overlapping SteamOS Game Detail rects for any viewport.
///
/// Guarantees:
/// - Non-finite viewport coordinates sanitize cleanly to `Rect::ZERO`.
/// - Hero banner is 38% of viewport height clamped to `180..=360` px when the
///   viewport is tall enough to host the 68px action strip and 44px sub-tab bar.
/// - Primary CTA, compact icon buttons, and sub-tabs target `>= 44px` hit areas
///   on standard viewports (800p / 1080p).
/// - On tiny viewports (`height < 292px` or narrow widths), regions gracefully
///   compress while preserving zero negative dimensions and zero overlap.
pub fn compute_detail_layout(viewport: Rect) -> DetailLayout {
    let safe_viewport = if rect_is_finite(viewport) { viewport } else { Rect::ZERO };
    let left = safe_viewport.left().min(safe_viewport.right());
    let top = safe_viewport.top().min(safe_viewport.bottom());
    let width = (safe_viewport.right() - safe_viewport.left()).max(0.0);
    let height = (safe_viewport.bottom() - safe_viewport.top()).max(0.0);
    let norm_viewport = Rect::from_min_size(pos2(left, top), vec2(width, height));

    let fixed_bars = ACTION_STRIP_HEIGHT + SUBTAB_BAR_HEIGHT;
    let (hero_h, action_h, subtab_h) = if height >= HERO_MIN_HEIGHT + fixed_bars {
        let hero_h = (height * HERO_HEIGHT_RATIO)
            .clamp(HERO_MIN_HEIGHT, HERO_MAX_HEIGHT)
            .min(height - fixed_bars);
        (hero_h, ACTION_STRIP_HEIGHT, SUBTAB_BAR_HEIGHT)
    } else {
        let action_h = ACTION_STRIP_HEIGHT.min(height * 0.34);
        let subtab_h = SUBTAB_BAR_HEIGHT.min((height - action_h).max(0.0) * 0.30);
        let hero_h = (height - action_h - subtab_h).max(0.0) * 0.65;
        (hero_h, action_h, subtab_h)
    };

    let hero_banner = Rect::from_min_size(pos2(left, top), vec2(width, hero_h));
    let action_meta_strip = Rect::from_min_size(pos2(left, hero_banner.bottom()), vec2(width, action_h));
    let subtab_bar = Rect::from_min_size(pos2(left, action_meta_strip.bottom()), vec2(width, subtab_h));
    let content_h = (norm_viewport.bottom() - subtab_bar.bottom()).max(0.0);
    let content_viewport = Rect::from_min_size(pos2(left, subtab_bar.bottom()), vec2(width, content_h));

    // Horizontal partition of the action + metadata strip.
    let pad_x = 24.0_f32.min(width * 0.04);
    let inner_left = left + pad_x;
    let inner_right = (left + width - pad_x).max(inner_left);
    let inner_w = (inner_right - inner_left).max(0.0);

    let btn_h = STEAM_MIN_HIT_TARGET.min(action_h);
    let btn_top = action_meta_strip.center().y - btn_h * 0.5;
    let primary_w = if inner_w >= 420.0 {
        176.0_f32.min(inner_w)
    } else {
        (inner_w * 0.42).min(176.0)
    };
    let primary_button = Rect::from_min_size(pos2(inner_left, btn_top), vec2(primary_w, btn_h));

    // Four compact circular/pill icon buttons next to the primary button (>=44px hit target).
    let nominal_icon = STEAM_MIN_HIT_TARGET.min(action_h);
    let nominal_gap = 10.0_f32.min(inner_w * 0.02);
    let rem_after_primary = (inner_right - primary_button.right()).max(0.0);
    let icons_full_need = nominal_gap + 4.0 * nominal_icon + 3.0 * nominal_gap;

    let (icon_w, icon_h, icon_gap) = if rem_after_primary >= icons_full_need + 24.0 {
        (nominal_icon, nominal_icon, nominal_gap)
    } else {
        let icon_budget = rem_after_primary * 0.52;
        let gap = (icon_budget * 0.06).min(nominal_gap);
        let w_each = ((icon_budget - 4.0 * gap).max(0.0) / 4.0).min(nominal_icon);
        let h_each = w_each.min(action_h);
        (w_each, h_each, gap)
    };
    let icon_top = action_meta_strip.center().y - icon_h * 0.5;

    let mut icon_buttons = [Rect::NOTHING; 4];
    let mut cursor_x = primary_button.right();
    for slot in &mut icon_buttons {
        let x0 = (cursor_x + icon_gap).min(inner_right);
        let x1 = (x0 + icon_w).min(inner_right);
        *slot = Rect::from_min_max(pos2(x0, icon_top), pos2(x1, icon_top + icon_h));
        cursor_x = x1;
    }

    // Right-side metadata strip (4 columns: Last Played, Play Time, Cloud, Compat).
    let meta_gap = 16.0_f32.min((inner_right - cursor_x).max(0.0) * 0.15);
    let meta_left = (cursor_x + meta_gap).min(inner_right);
    let metadata_strip = Rect::from_min_max(
        pos2(meta_left, action_meta_strip.top()),
        pos2(inner_right, action_meta_strip.bottom()),
    );
    let meta_w = metadata_strip.width();
    let col_gap = 8.0_f32.min(meta_w * 0.02);
    let col_w = ((meta_w - 3.0 * col_gap).max(0.0)) / 4.0;
    let mut metadata_columns = [Rect::NOTHING; 4];
    let mut col_x = metadata_strip.left();
    for (i, slot) in metadata_columns.iter_mut().enumerate() {
        let x0 = col_x.min(metadata_strip.right());
        let x1 = if i == 3 {
            metadata_strip.right()
        } else {
            (x0 + col_w).min(metadata_strip.right())
        };
        *slot = Rect::from_min_max(
            pos2(x0, metadata_strip.top()),
            pos2(x1, metadata_strip.bottom()),
        );
        col_x = (x1 + col_gap).min(metadata_strip.right());
    }

    // Sub-tab bar horizontal partition (6 tabs).
    let tab_count = GameDetailSubTab::ALL.len();
    let tab_gap = 6.0_f32.min(inner_w * 0.01);
    let max_tab_w = ((inner_w - (tab_count as f32 - 1.0) * tab_gap).max(0.0)) / tab_count as f32;
    let tab_w = max_tab_w.min(136.0);
    let mut subtab_rects = [Rect::NOTHING; 6];
    let mut tab_x = inner_left;
    for slot in &mut subtab_rects {
        let x0 = tab_x.min(inner_right);
        let x1 = (x0 + tab_w).min(inner_right);
        *slot = Rect::from_min_max(pos2(x0, subtab_bar.top()), pos2(x1, subtab_bar.bottom()));
        tab_x = (x1 + tab_gap).min(inner_right);
    }

    DetailLayout {
        viewport: norm_viewport,
        hero_banner,
        action_meta_strip,
        primary_button,
        icon_buttons,
        metadata_strip,
        metadata_columns,
        subtab_bar,
        subtab_rects,
        content_viewport,
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

fn corner_radius(r: f32) -> CornerRadius {
    let clamped = if r.is_finite() { r.round().clamp(0.0, 255.0) as u8 } else { 0 };
    CornerRadius::same(clamped)
}

fn paint_clipped_line(
    painter: &Painter,
    pos: Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) {
    if !max_width.is_finite() || max_width < 4.0 || !pos.x.is_finite() || !pos.y.is_finite() || text.is_empty() {
        return;
    }
    let mut job = LayoutJob::simple(text.to_string(), font, color, max_width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let rect = align.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
}

/// Paint the SteamOS Game Detail action bar (primary CTA + 4 compact icon buttons).
pub fn paint_detail_action_bar(
    painter: &Painter,
    layout: &DetailLayout,
    spec: &GameDetailHeaderSpec,
    zh_cn: bool,
    focused_action: Option<DetailActionFocus>,
) {
    let strip = layout.action_meta_strip;
    if !rect_is_finite(strip) || strip.width() <= 0.5 || strip.height() <= 0.5 {
        return;
    }

    painter.rect_filled(strip, CornerRadius::ZERO, STEAM_STRIP_BG);
    // Subtle bottom hairline separator.
    let hairline = Rect::from_min_max(
        pos2(strip.left(), (strip.bottom() - 1.0).max(strip.top())),
        strip.max,
    );
    painter.rect_filled(hairline, CornerRadius::ZERO, STEAM_BORDER);

    // Primary action button (#59bf40 green Play, #1a9fff blue Install/Running, etc.).
    let btn = layout.primary_button;
    if btn.width() > 4.0 && btn.height() > 4.0 {
        let is_focused = focused_action == Some(DetailActionFocus::Primary);
        let fill = if is_focused && spec.primary_action.is_interactive() {
            w::mix(spec.primary_action.fill_color(), Color32::WHITE, 0.12)
        } else {
            spec.primary_action.fill_color()
        };
        let r = corner_radius(4.0);
        painter.rect_filled(btn, r, fill);
        if is_focused {
            painter.rect_stroke(btn, r, Stroke::new(2.0, STEAM_TEXT_PRIMARY), StrokeKind::Inside);
        }
        let label = format!("{}  {}", spec.primary_action.icon(), spec.primary_action.label(zh_cn));
        let font_size = (btn.height() * 0.40).clamp(11.0, 18.0);
        paint_clipped_line(
            painter,
            btn.center(),
            Align2::CENTER_CENTER,
            &label,
            w::font_bold(font_size),
            spec.primary_action.text_color(),
            (btn.width() - 16.0).max(4.0),
        );
    }

    // Compact circular/pill icon buttons: Controller, Manage/Gear, Game Info, Favorite.
    let icon_specs: [(DetailActionFocus, &str, Color32); 4] = [
        (
            DetailActionFocus::Controller,
            icons::CONTROLLER,
            if spec.has_controller_layout { STEAM_ACTION_BLUE } else { STEAM_TEXT_PRIMARY },
        ),
        (DetailActionFocus::Manage, icons::GEAR, STEAM_TEXT_PRIMARY),
        (DetailActionFocus::Info, icons::INFO, STEAM_TEXT_PRIMARY),
        (
            DetailActionFocus::Favorite,
            icons::STAR,
            if spec.is_favorite { STEAM_FAVORITE_GOLD } else { STEAM_TEXT_MUTED },
        ),
    ];

    for (idx, (focus_kind, glyph, fg)) in icon_specs.into_iter().enumerate() {
        let rect = layout.icon_buttons[idx];
        if rect.width() < 8.0 || rect.height() < 8.0 {
            continue;
        }
        let is_focused = focused_action == Some(focus_kind);
        let bg = if is_focused { STEAM_ICON_BTN_FOCUS_BG } else { STEAM_ICON_BTN_BG };
        let fg = if is_focused && focus_kind == DetailActionFocus::Favorite && !spec.is_favorite {
            STEAM_TEXT_PRIMARY
        } else {
            fg
        };
        let r = corner_radius(rect.height() * 0.5);
        painter.rect_filled(rect, r, bg);
        if is_focused {
            painter.rect_stroke(rect, r, Stroke::new(2.0, STEAM_TEXT_PRIMARY), StrokeKind::Inside);
        } else {
            painter.rect_stroke(rect, r, Stroke::new(1.0, STEAM_BORDER), StrokeKind::Inside);
        }
        let font_size = (rect.height() * 0.45).clamp(10.0, 18.0);
        painter.text(rect.center(), Align2::CENTER_CENTER, glyph, w::font(font_size), fg);
    }
}

/// Paint the right-side metadata columns: Last Played, Play Time, Cloud Saves, Compatibility.
pub fn paint_detail_metadata_strip(
    painter: &Painter,
    layout: &DetailLayout,
    spec: &GameDetailHeaderSpec,
    zh_cn: bool,
) {
    if layout.metadata_strip.width() < 24.0 || layout.metadata_strip.height() < 20.0 {
        return;
    }

    let cloud_val = format!("{} {}", spec.cloud_state.icon(), spec.cloud_state.label(zh_cn));
    let compat_val = format!("{} {}", spec.compat_badge.icon(), spec.compat_badge.label(zh_cn));

    let columns: [(&str, &str, Color32); 4] = if zh_cn {
        [
            ("上次运行", spec.last_played_label.as_str(), STEAM_TEXT_PRIMARY),
            ("游戏时间", spec.play_time_label.as_str(), STEAM_TEXT_PRIMARY),
            ("云存档", cloud_val.as_str(), spec.cloud_state.color()),
            ("兼容性", compat_val.as_str(), spec.compat_badge.color()),
        ]
    } else {
        [
            ("LAST PLAYED", spec.last_played_label.as_str(), STEAM_TEXT_PRIMARY),
            ("PLAY TIME", spec.play_time_label.as_str(), STEAM_TEXT_PRIMARY),
            ("CLOUD STATUS", cloud_val.as_str(), spec.cloud_state.color()),
            ("COMPATIBILITY", compat_val.as_str(), spec.compat_badge.color()),
        ]
    };

    let header_size = (layout.metadata_strip.height() * 0.17).clamp(9.0, 11.5);
    let value_size = (layout.metadata_strip.height() * 0.21).clamp(10.0, 14.0);

    for (idx, (header, value, value_color)) in columns.into_iter().enumerate() {
        let col = layout.metadata_columns[idx];
        if col.width() < 16.0 || col.height() < 16.0 {
            continue;
        }
        let max_w = (col.width() - 4.0).max(4.0);
        let y_header = col.center().y - value_size * 0.65;
        let y_value = col.center().y + header_size * 0.65;
        paint_clipped_line(
            painter,
            pos2(col.left(), y_header),
            Align2::LEFT_CENTER,
            header,
            w::font_semibold(header_size),
            STEAM_TEXT_MUTED,
            max_w,
        );
        paint_clipped_line(
            painter,
            pos2(col.left(), y_value),
            Align2::LEFT_CENTER,
            value,
            w::font_semibold(value_size),
            value_color,
            max_w,
        );
    }
}

/// Paint the 44px SteamOS Game Detail sub-tab bar with active `#ffffff` underline.
pub fn paint_detail_subtabs(
    painter: &Painter,
    layout: &DetailLayout,
    active_tab: GameDetailSubTab,
    zh_cn: bool,
    focused_tab: Option<GameDetailSubTab>,
) {
    let bar = layout.subtab_bar;
    if !rect_is_finite(bar) || bar.width() <= 0.5 || bar.height() <= 0.5 {
        return;
    }

    painter.rect_filled(bar, CornerRadius::ZERO, STEAM_STRIP_BG);
    let divider = Rect::from_min_max(
        pos2(bar.left(), (bar.bottom() - 1.0).max(bar.top())),
        bar.max,
    );
    painter.rect_filled(divider, CornerRadius::ZERO, STEAM_BORDER);

    let font_size = (bar.height() * 0.36).clamp(10.0, 15.0);
    let underline_h = 3.0_f32.min(bar.height());

    for (idx, tab) in GameDetailSubTab::ALL.into_iter().enumerate() {
        let rect = layout.subtab_rects[idx];
        if rect.width() < 8.0 || rect.height() < 8.0 {
            continue;
        }
        let is_active = tab == active_tab;
        let is_focused = focused_tab == Some(tab);

        if is_focused {
            let focus_rect = rect.shrink2(vec2(2.0, 4.0));
            if focus_rect.width() > 2.0 && focus_rect.height() > 2.0 {
                painter.rect_filled(
                    focus_rect,
                    corner_radius(4.0),
                    Color32::from_white_alpha(22),
                );
            }
        }

        let fg = if is_active || is_focused { STEAM_TEXT_PRIMARY } else { STEAM_TEXT_MUTED };
        let font = if is_active { w::font_bold(font_size) } else { w::font_semibold(font_size) };
        paint_clipped_line(
            painter,
            rect.center(),
            Align2::CENTER_CENTER,
            tab.label(zh_cn),
            font,
            fg,
            (rect.width() - 8.0).max(4.0),
        );

        if is_active {
            let underline = Rect::from_min_max(
                pos2(rect.left(), (rect.bottom() - underline_h).max(rect.top())),
                rect.max,
            );
            painter.rect_filled(underline, CornerRadius::ZERO, STEAM_TEXT_PRIMARY);
        }
    }
}

/// Paint a SteamOS achievement progress card inside `rect`.
pub fn paint_achievement_progress_card(
    painter: &Painter,
    rect: Rect,
    progress: &AchievementProgressSpec,
    zh_cn: bool,
) {
    if rect.width() < 24.0 || rect.height() < 24.0 {
        return;
    }

    let r = corner_radius(6.0);
    painter.rect_filled(rect, r, STEAM_CARD_BG);
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0, STEAM_BORDER),
        StrokeKind::Inside,
    );

    let pad = 14.0_f32.min(rect.width() * 0.08).min(rect.height() * 0.18);
    let inner = rect.shrink(pad);
    if inner.width() < 8.0 || inner.height() < 8.0 {
        return;
    }

    let title = if zh_cn {
        format!("{} 成就进度", icons::TROPHY)
    } else {
        format!("{} Achievements", icons::TROPHY)
    };
    let summary = if progress.total == 0 {
        if zh_cn { "暂无成就".to_string() } else { "No achievements".to_string() }
    } else {
        format!(
            "{} / {} ({}%)",
            progress.unlocked.min(progress.total),
            progress.total,
            progress.percent()
        )
    };

    let header_y = inner.top() + 9.0_f32.min(inner.height() * 0.25);
    paint_clipped_line(
        painter,
        pos2(inner.left(), header_y),
        Align2::LEFT_CENTER,
        &title,
        w::font_bold(14.0),
        STEAM_TEXT_PRIMARY,
        inner.width() * 0.58,
    );
    paint_clipped_line(
        painter,
        pos2(inner.right(), header_y),
        Align2::RIGHT_CENTER,
        &summary,
        w::font_semibold(13.0),
        STEAM_TEXT_MUTED,
        inner.width() * 0.40,
    );

    // Progress bar track + fill (recessed #141a21 well inside #23262e card).
    let bar_h = 8.0_f32.min((inner.height() * 0.22).max(2.0));
    let bar_top = (header_y + 16.0).min((inner.bottom() - bar_h).max(inner.top()));
    let bar_rect = Rect::from_min_size(pos2(inner.left(), bar_top), vec2(inner.width(), bar_h));
    let bar_r = corner_radius(bar_h * 0.5);
    painter.rect_filled(bar_rect, bar_r, STEAM_STRIP_BG);
    painter.rect_stroke(bar_rect, bar_r, Stroke::new(1.0, STEAM_BORDER), StrokeKind::Inside);

    let frac = progress.fraction();
    if frac > 0.0 {
        let fill_w = (bar_rect.width() * frac).max(bar_h.min(bar_rect.width()));
        let fill_rect = Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height()));
        let fill_color = if frac >= 1.0 { STEAM_PLAY_GREEN } else { STEAM_ACTION_BLUE };
        painter.rect_filled(fill_rect, bar_r, fill_color);
    }

    // Recent unlocked achievements summary if vertical space permits.
    let recent_y = bar_rect.bottom() + 14.0;
    if !progress.recent_names.is_empty() && recent_y + 6.0 <= inner.bottom() {
        let prefix = if zh_cn { "最近解锁: " } else { "Recent: " };
        let joined = format!("{prefix}{}", progress.recent_names.join(" · "));
        paint_clipped_line(
            painter,
            pos2(inner.left(), recent_y),
            Align2::LEFT_CENTER,
            &joined,
            w::font(12.0),
            STEAM_TEXT_MUTED,
            inner.width(),
        );
    }
}

/// Paint a SteamOS Game Notes summary card inside `rect`.
pub fn paint_game_notes_card(
    painter: &Painter,
    rect: Rect,
    notes: &[(&str, &str, bool)],
    zh_cn: bool,
) {
    if rect.width() < 24.0 || rect.height() < 24.0 {
        return;
    }
    let r = corner_radius(6.0);
    painter.rect_filled(rect, r, STEAM_CARD_BG);
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0, STEAM_BORDER),
        StrokeKind::Inside,
    );

    let pad = 14.0_f32.min(rect.width() * 0.08).min(rect.height() * 0.18);
    let inner = rect.shrink(pad);
    if inner.width() < 8.0 || inner.height() < 8.0 {
        return;
    }

    let title = if zh_cn {
        format!("{} 游戏笔记", icons::NOTE)
    } else {
        format!("{} Game Notes", icons::NOTE)
    };
    let count_label = if notes.is_empty() {
        if zh_cn { "暂无笔记".to_string() } else { "No notes yet".to_string() }
    } else if zh_cn {
        format!("{} 条笔记", notes.len())
    } else {
        format!("{} notes", notes.len())
    };

    let header_y = inner.top() + 9.0_f32.min(inner.height() * 0.25);
    paint_clipped_line(
        painter,
        pos2(inner.left(), header_y),
        Align2::LEFT_CENTER,
        &title,
        w::font_bold(14.0),
        STEAM_TEXT_PRIMARY,
        inner.width() * 0.60,
    );
    paint_clipped_line(
        painter,
        pos2(inner.right(), header_y),
        Align2::RIGHT_CENTER,
        &count_label,
        w::font_semibold(12.5),
        STEAM_TEXT_MUTED,
        inner.width() * 0.38,
    );

    let mut line_y = header_y + 22.0;
    if notes.is_empty() {
        let hint = if zh_cn {
            "本地保存的游戏笔记会显示在这里。"
        } else {
            "Local notes saved for this game appear here."
        };
        if line_y + 8.0 <= inner.bottom() {
            paint_clipped_line(
                painter,
                pos2(inner.left(), line_y),
                Align2::LEFT_CENTER,
                hint,
                w::font(12.5),
                STEAM_TEXT_MUTED,
                inner.width(),
            );
        }
        return;
    }

    for (note_title, note_body, pinned) in notes.iter().take(3) {
        if line_y + 8.0 > inner.bottom() {
            break;
        }
        let prefix = if *pinned { "★ " } else { "• " };
        let preview = if note_title.trim().is_empty() {
            format!("{prefix}{}", note_body.lines().next().unwrap_or(""))
        } else if note_body.trim().is_empty() {
            format!("{prefix}{}", note_title.trim())
        } else {
            format!(
                "{prefix}{} — {}",
                note_title.trim(),
                note_body.lines().next().unwrap_or("").trim()
            )
        };
        paint_clipped_line(
            painter,
            pos2(inner.left(), line_y),
            Align2::LEFT_CENTER,
            &preview,
            w::font(12.5),
            STEAM_TEXT_PRIMARY,
            inner.width(),
        );
        line_y += 20.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_non_negative(r: Rect, name: &str) {
        assert!(r.width() >= 0.0, "{name} has negative width: {}", r.width());
        assert!(r.height() >= 0.0, "{name} has negative height: {}", r.height());
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        let ix0 = a.left().max(b.left());
        let iy0 = a.top().max(b.top());
        let ix1 = a.right().min(b.right());
        let iy1 = a.bottom().min(b.bottom());
        (ix1 - ix0) > 1e-3 && (iy1 - iy0) > 1e-3
    }

    fn assert_contained(inner: Rect, outer: Rect, name: &str) {
        assert!(
            inner.left() >= outer.left() - 1e-3
                && inner.right() <= outer.right() + 1e-3
                && inner.top() >= outer.top() - 1e-3
                && inner.bottom() <= outer.bottom() + 1e-3,
            "{name} ({inner:?}) is not contained in outer ({outer:?})"
        );
    }

    fn assert_layout_invariants(layout: &DetailLayout) {
        let bands = [
            ("hero_banner", layout.hero_banner),
            ("action_meta_strip", layout.action_meta_strip),
            ("subtab_bar", layout.subtab_bar),
            ("content_viewport", layout.content_viewport),
        ];
        for (name, r) in bands {
            assert_non_negative(r, name);
            assert_contained(r, layout.viewport, name);
        }
        for i in 0..bands.len() {
            for j in (i + 1)..bands.len() {
                assert!(
                    !rects_overlap(bands[i].1, bands[j].1),
                    "{} overlaps {}",
                    bands[i].0,
                    bands[j].0
                );
            }
        }

        // Action strip children: primary + 4 icon buttons + metadata strip.
        assert_non_negative(layout.primary_button, "primary_button");
        assert_contained(layout.primary_button, layout.action_meta_strip, "primary_button");
        assert_non_negative(layout.metadata_strip, "metadata_strip");
        assert_contained(layout.metadata_strip, layout.action_meta_strip, "metadata_strip");
        assert!(!rects_overlap(layout.primary_button, layout.metadata_strip));

        for (i, icon) in layout.icon_buttons.iter().enumerate() {
            assert_non_negative(*icon, "icon_button");
            assert_contained(*icon, layout.action_meta_strip, "icon_button");
            assert!(!rects_overlap(layout.primary_button, *icon));
            assert!(!rects_overlap(*icon, layout.metadata_strip));
            for other in &layout.icon_buttons[(i + 1)..] {
                assert!(!rects_overlap(*icon, *other));
            }
        }

        for (i, col) in layout.metadata_columns.iter().enumerate() {
            assert_non_negative(*col, "metadata_column");
            assert_contained(*col, layout.metadata_strip, "metadata_column");
            for other in &layout.metadata_columns[(i + 1)..] {
                assert!(!rects_overlap(*col, *other));
            }
        }

        // Sub-tabs.
        for (i, tab) in layout.subtab_rects.iter().enumerate() {
            assert_non_negative(*tab, "subtab_rect");
            assert_contained(*tab, layout.subtab_bar, "subtab_rect");
            for other in &layout.subtab_rects[(i + 1)..] {
                assert!(!rects_overlap(*tab, *other));
            }
        }
    }

    #[test]
    fn primary_action_all_six_colors_and_bilingual_labels() {
        let expected: [(PrimaryActionKind, Color32, &str, &str, bool); 6] = [
            (PrimaryActionKind::Play, Color32::from_rgb(0x59, 0xbf, 0x40), "开始游戏", "Play", true),
            (PrimaryActionKind::Running, Color32::from_rgb(0x1a, 0x9f, 0xff), "正在运行", "Running", true),
            (PrimaryActionKind::Install, Color32::from_rgb(0x1a, 0x9f, 0xff), "安装", "Install", true),
            (PrimaryActionKind::Update, STEAM_UPDATE_BLUE, "更新", "Update", true),
            (PrimaryActionKind::ResumeDownload, STEAM_RESUME_BLUE, "继续下载", "Resume", true),
            (PrimaryActionKind::Unavailable, STEAM_UNAVAILABLE_BG, "不可用", "Unavailable", false),
        ];

        assert_eq!(PrimaryActionKind::ALL.len(), 6);
        for (kind, color, zh, en, interactive) in expected {
            assert_eq!(kind.fill_color(), color);
            assert_eq!(kind.label(true), zh);
            assert_eq!(kind.label(false), en);
            assert_eq!(kind.label_for(i18n::Lang::SimplifiedChinese), zh);
            assert_eq!(kind.label_for(i18n::Lang::English), en);
            assert_eq!(kind.is_interactive(), interactive);
            assert!(!kind.icon().is_empty());
        }
    }

    #[test]
    fn layout_1080p_at_150_percent() {
        // 1920x1080 @ 150% DPI = 1280x720 logical pixels.
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let layout = compute_detail_layout(vp);
        assert_layout_invariants(&layout);

        assert!((layout.hero_banner.height() - 273.6).abs() < 0.05);
        assert!((layout.action_meta_strip.height() - 68.0).abs() < 1e-3);
        assert!((layout.subtab_bar.height() - 44.0).abs() < 1e-3);
        assert!((layout.content_viewport.height() - (720.0 - 273.6 - 68.0 - 44.0)).abs() < 0.05);
        assert!(layout.primary_button.width() >= 170.0);
        assert!(layout.metadata_strip.width() > 300.0);
    }

    #[test]
    fn layout_800p_at_100_percent() {
        // Steam Deck / Odin3 handheld 1280x800 @ 100%.
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let layout = compute_detail_layout(vp);
        assert_layout_invariants(&layout);

        assert!((layout.hero_banner.height() - 304.0).abs() < 0.05);
        assert!((layout.action_meta_strip.height() - 68.0).abs() < 1e-3);
        assert!((layout.subtab_bar.height() - 44.0).abs() < 1e-3);
        assert!((layout.content_viewport.height() - 384.0).abs() < 0.05);
    }

    #[test]
    fn layout_1080p_at_100_percent_clamps_hero_max() {
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let layout = compute_detail_layout(vp);
        assert_layout_invariants(&layout);
        assert!((layout.hero_banner.height() - HERO_MAX_HEIGHT).abs() < 1e-3);
    }

    #[test]
    fn layout_tiny_and_degenerate_viewports() {
        let tiny_cases = [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 200.0)),
            Rect::from_min_size(pos2(10.0, 20.0), vec2(120.0, 90.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 30.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)),
            Rect::from_min_max(pos2(100.0, 100.0), pos2(20.0, 10.0)),
        ];

        for vp in tiny_cases {
            let layout = compute_detail_layout(vp);
            assert_layout_invariants(&layout);
        }
    }

    #[test]
    fn subtab_cycling_wraps_both_directions() {
        let mut tab = GameDetailSubTab::Activity;
        let mut forward = Vec::new();
        for _ in 0..GameDetailSubTab::ALL.len() {
            forward.push(tab);
            tab = tab.next();
        }
        assert_eq!(forward.as_slice(), &GameDetailSubTab::ALL);
        assert_eq!(tab, GameDetailSubTab::Activity);

        // Reverse full cycle.
        let mut backward = Vec::new();
        for _ in 0..GameDetailSubTab::ALL.len() {
            tab = tab.prev();
            backward.push(tab);
        }
        backward.reverse();
        assert_eq!(backward.as_slice(), &GameDetailSubTab::ALL);
        assert_eq!(tab, GameDetailSubTab::Activity);

        for t in GameDetailSubTab::ALL {
            assert!(!t.label(true).is_empty());
            assert!(!t.label(false).is_empty());
            assert!(!t.localized_label().is_empty());
        }
    }

    #[test]
    fn subtab_step_wraps_arbitrarily_without_overflow() {
        assert_eq!(GameDetailSubTab::Activity.step(0), GameDetailSubTab::Activity);
        assert_eq!(GameDetailSubTab::Activity.step(1), GameDetailSubTab::Friends);
        assert_eq!(GameDetailSubTab::Activity.step(-1), GameDetailSubTab::Guides);
        assert_eq!(GameDetailSubTab::Guides.step(1), GameDetailSubTab::Activity);
        assert_eq!(GameDetailSubTab::Activity.step(6), GameDetailSubTab::Activity);
        assert_eq!(GameDetailSubTab::Activity.step(-6), GameDetailSubTab::Activity);
        assert_eq!(GameDetailSubTab::Friends.step(7), GameDetailSubTab::Achievements);
        assert_eq!(GameDetailSubTab::Friends.step(-7), GameDetailSubTab::Activity);
        assert_eq!(GameDetailSubTab::Dlc.step(14), GameDetailSubTab::Guides);
        assert_eq!(GameDetailSubTab::Dlc.step(-14), GameDetailSubTab::Friends);
        // Extreme deltas must not panic or overflow.
        let _ = GameDetailSubTab::Activity.step(isize::MAX);
        let _ = GameDetailSubTab::Activity.step(isize::MIN);
    }

    #[test]
    fn badges_and_achievement_progress_math() {
        for cloud in CloudBadgeState::ALL {
            assert!(!cloud.label(true).is_empty());
            assert!(!cloud.label(false).is_empty());
            assert!(!cloud.icon().is_empty());
        }
        for compat in CompatBadgeKind::ALL {
            assert!(!compat.label(true).is_empty());
            assert!(!compat.label(false).is_empty());
            assert!(!compat.icon().is_empty());
        }

        let empty = AchievementProgressSpec { unlocked: 0, total: 0, recent_names: vec![] };
        assert_eq!(empty.fraction(), 0.0);
        assert_eq!(empty.percent(), 0);

        let partial = AchievementProgressSpec {
            unlocked: 18,
            total: 40,
            recent_names: vec!["First Blood".into()],
        };
        assert!((partial.fraction() - 0.45).abs() < 1e-6);
        assert_eq!(partial.percent(), 45);

        let overflow = AchievementProgressSpec { unlocked: 99, total: 50, recent_names: vec![] };
        assert_eq!(overflow.fraction(), 1.0);
        assert_eq!(overflow.percent(), 100);
    }

    #[test]
    fn detail_palette_matches_sp_css_neutral_grey_spec() {
        assert_eq!(STEAM_VIEWPORT_BG, SpPalette::GREYNEUTRAL_3);
        assert_eq!(STEAM_STRIP_BG, SpPalette::GREYNEUTRAL_3);
        assert_eq!(STEAM_CARD_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(STEAM_ICON_BTN_BG, SpPalette::GREYNEUTRAL_6);
        assert_eq!(STEAM_ICON_BTN_FOCUS_BG, SpPalette::GREYNEUTRAL_7);
        assert_eq!(STEAM_BORDER, SpPalette::GREYNEUTRAL_8);
        assert_eq!(STEAM_PLAY_GREEN, SpPalette::PLAY_GREEN);
        assert_eq!(STEAM_ACTION_BLUE, SpPalette::BLUE_8);
        assert_eq!(STEAM_RESUME_BLUE, SpPalette::BLUE_9);
        assert_eq!(STEAM_TEXT_PRIMARY, SpPalette::HIGH_EMPHASIS);
        assert_eq!(STEAM_TEXT_ON_ACCENT, SpPalette::FOCUS_INK);
        assert_eq!(STEAM_TEXT_MUTED, SpPalette::GREYNEUTRAL_11);
        assert_eq!(STEAM_TEXT_DIM, SpPalette::GREYNEUTRAL_10);
        assert_eq!(STEAM_FAVORITE_GOLD, SpPalette::AMBER);
        assert_eq!(STEAM_ERROR_RED, SpPalette::DANGER);
        assert_eq!(STEAM_PROTON_CYAN, SpPalette::FRIEND_ONLINE);
    }

    fn wcag_contrast(a: Color32, b: Color32) -> f32 {
        fn lum(c: Color32) -> f32 {
            fn ch(v: u8) -> f32 {
                let s = v as f32 / 255.0;
                if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            }
            0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
        }
        let (la, lb) = (lum(a), lum(b));
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn detail_primary_cta_and_badges_meet_wcag_aa_contrast() {
        for kind in PrimaryActionKind::ALL {
            let ratio = wcag_contrast(kind.fill_color(), kind.text_color());
            assert!(
                ratio >= 4.5,
                "{kind:?} CTA contrast {ratio:.2}:1 must meet WCAG AA (>= 4.5:1)"
            );
        }
        for cloud in CloudBadgeState::ALL {
            let ratio = wcag_contrast(STEAM_STRIP_BG, cloud.color());
            assert!(
                ratio >= 4.5,
                "CloudBadgeState::{cloud:?} contrast {ratio:.2}:1 on strip bg must meet WCAG AA"
            );
        }
        for compat in CompatBadgeKind::ALL {
            let ratio = wcag_contrast(STEAM_STRIP_BG, compat.color());
            assert!(
                ratio >= 4.5,
                "CompatBadgeKind::{compat:?} contrast {ratio:.2}:1 on strip bg must meet WCAG AA"
            );
        }
        assert!(wcag_contrast(STEAM_STRIP_BG, STEAM_TEXT_MUTED) >= 4.5);
        assert!(wcag_contrast(STEAM_CARD_BG, STEAM_TEXT_MUTED) >= 4.5);
    }

    #[test]
    fn detail_hit_targets_meet_44px_on_standard_viewports_and_guard_non_finite() {
        for vp in [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
        ] {
            let layout = compute_detail_layout(vp);
            assert!(layout.primary_button.height() >= STEAM_MIN_HIT_TARGET);
            assert!(layout.subtab_bar.height() >= STEAM_MIN_HIT_TARGET);
            for (i, icon) in layout.icon_buttons.iter().enumerate() {
                assert!(
                    icon.width() >= STEAM_MIN_HIT_TARGET && icon.height() >= STEAM_MIN_HIT_TARGET,
                    "icon_buttons[{i}] ({icon:?}) must be >= 44x44px"
                );
            }
        }

        for bad_vp in [
            Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(1280.0, 800.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(f32::INFINITY, 800.0)),
            Rect::from_min_size(pos2(0.0, f32::NEG_INFINITY), vec2(1280.0, 800.0)),
        ] {
            let layout = compute_detail_layout(bad_vp);
            assert!(rect_is_finite(layout.viewport));
            assert!(rect_is_finite(layout.primary_button));
            assert_layout_invariants(&layout);
        }
        assert_eq!(corner_radius(f32::NAN), CornerRadius::ZERO);
        assert_eq!(corner_radius(f32::INFINITY), CornerRadius::ZERO);
    }
}
