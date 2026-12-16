//! SteamOS Game Mode visual skin for the Controller Settings & Layout Editor.
//!
//! Uses the exact `sp.css` neutral-grey surface palette and white focus inversion
//! (`#ffffff` fill with `#0e141b` ink) with `#1a9fff` active accent and `#59bf40`
//! active status badges.

#![allow(dead_code)]

use egui::{Align2, Color32, CornerRadius, Painter, Rect, Stroke, StrokeKind, pos2, vec2};
use i18n::Lang;
use ui::widgets as w;

use super::paint;

// ---------------------------------------------------------------------------
// Exact SteamOS Game Mode (sp.css) neutral-grey palette
// ---------------------------------------------------------------------------

/// Deepest canvas background & high-contrast focus ink (`#0e141b`).
pub(crate) const SP_BG_DEEP: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
/// Right binding-list pane background (`#141a21`).
pub(crate) const SP_BG_PANE: Color32 = Color32::from_rgb(0x14, 0x1a, 0x21);
/// Left input-section rail & header summary surface (`#171d25`).
pub(crate) const SP_BG_RAIL: Color32 = Color32::from_rgb(0x17, 0x1d, 0x25);
/// Elevated row / pill / tab surface (`#23262e`).
pub(crate) const SP_SURFACE_CARD: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
/// Hairline border / divider / inactive pill outline (`#3d4450`).
pub(crate) const SP_BORDER: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
/// SteamOS Game Mode focus fill (`#ffffff`).
pub(crate) const SP_FOCUS_FILL: Color32 = Color32::WHITE;
/// SteamOS Game Mode focus ink (`#0e141b`).
pub(crate) const SP_FOCUS_INK: Color32 = SP_BG_DEEP;
/// Active selection / accent indicator (`#1a9fff`).
pub(crate) const SP_ACCENT_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
/// Active Steam Input / modified badge (`#59bf40`).
pub(crate) const SP_BADGE_GREEN: Color32 = Color32::from_rgb(0x59, 0xbf, 0x40);

/// Primary neutral light text on dark SteamOS surfaces.
pub(crate) const SP_TEXT_PRIMARY: Color32 = Color32::from_rgb(0xdc, 0xde, 0xdf);
/// Secondary neutral muted text on dark SteamOS surfaces.
pub(crate) const SP_TEXT_SECONDARY: Color32 = Color32::from_rgb(0x8b, 0x92, 0x9a);
/// Warning accent for unsupported gyro banner.
pub(crate) const SP_WARN_AMBER: Color32 = Color32::from_rgb(0xe8, 0xa2, 0x38);
/// Warning banner surface tint.
pub(crate) const SP_WARN_BG: Color32 = Color32::from_rgb(0x28, 0x23, 0x1b);

// ---------------------------------------------------------------------------
// Layout constants (logical px at 100% scale)
// ---------------------------------------------------------------------------

pub(crate) const HEADER_HEIGHT: f32 = 76.0;
pub(crate) const ACTION_SET_BAR_HEIGHT: f32 = 44.0;
pub(crate) const SECTION_RAIL_WIDTH: f32 = 240.0;
pub(crate) const BINDING_ROW_HEIGHT: f32 = 50.0;
pub(crate) const GYRO_BANNER_HEIGHT: f32 = 44.0;

// ---------------------------------------------------------------------------
// 1. ControllerBindingSection
// ---------------------------------------------------------------------------

/// Left-rail input category for the SteamOS Controller Layout Editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub(crate) enum ControllerBindingSection {
    #[default]
    Buttons,
    Dpad,
    Triggers,
    Joysticks,
    BackPaddles,
    Gyro,
    ActionSets,
}

impl ControllerBindingSection {
    pub(crate) const ALL: [Self; 7] = [
        Self::Buttons,
        Self::Dpad,
        Self::Triggers,
        Self::Joysticks,
        Self::BackPaddles,
        Self::Gyro,
        Self::ActionSets,
    ];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::Buttons => 0,
            Self::Dpad => 1,
            Self::Triggers => 2,
            Self::Joysticks => 3,
            Self::BackPaddles => 4,
            Self::Gyro => 5,
            Self::ActionSets => 6,
        }
    }

    pub(crate) const fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    /// Cycle forward (D-pad Down) with wraparound.
    pub(crate) const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Cycle backward (D-pad Up) with wraparound.
    pub(crate) const fn prev(self) -> Self {
        let len = Self::ALL.len();
        Self::ALL[(self.index() + len - 1) % len]
    }

    /// Cycle by signed delta (D-pad Up/Down) with clean Euclidean wraparound.
    pub(crate) fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[idx]
    }

    pub(crate) const fn title_zh(self) -> &'static str {
        match self {
            Self::Buttons => "按键",
            Self::Dpad => "方向键",
            Self::Triggers => "扳机",
            Self::Joysticks => "摇杆",
            Self::BackPaddles => "背键",
            Self::Gyro => "陀螺仪",
            Self::ActionSets => "操作集",
        }
    }

    pub(crate) const fn title_en(self) -> &'static str {
        match self {
            Self::Buttons => "Buttons",
            Self::Dpad => "D-Pad",
            Self::Triggers => "Triggers",
            Self::Joysticks => "Joysticks",
            Self::BackPaddles => "Back Paddles",
            Self::Gyro => "Gyro",
            Self::ActionSets => "Action Sets",
        }
    }

    pub(crate) const fn title(self, lang: Lang) -> &'static str {
        match lang {
            Lang::SimplifiedChinese => self.title_zh(),
            _ => self.title_en(),
        }
    }

    pub(crate) fn localized_title(self) -> &'static str {
        self.title(i18n::language())
    }
}

// ---------------------------------------------------------------------------
// 2. ControllerLayoutSummarySpec & BindingRowSpec
// ---------------------------------------------------------------------------

/// Quick action targets inside the 76px header summary bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ControllerHeaderAction {
    EditLayout,
    BrowseTemplates,
}

impl ControllerHeaderAction {
    pub(crate) const fn label(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Self::EditLayout, Lang::SimplifiedChinese) => "编辑布局",
            (Self::EditLayout, _) => "Edit Layout",
            (Self::BrowseTemplates, Lang::SimplifiedChinese) => "浏览模板",
            (Self::BrowseTemplates, _) => "Browse Templates",
        }
    }
}

/// One binding row rendered in the right-hand binding list (`50px` row height).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BindingRowSpec {
    pub section: ControllerBindingSection,
    /// Short controller glyph text (e.g. `"A"`, `"RT"`, `"L4"`, `"GYRO"`).
    pub input_glyph: String,
    /// Human-readable input name (e.g. `"A 键"` or `"Right Trigger"`).
    pub input_label: String,
    /// Bound game or system action (e.g. `"跳跃"` or `"Fire"`).
    pub mapped_action: String,
    /// Optional activator badge (e.g. `"长按"`, `"双击"`, `"Soft Pull"`).
    pub activator: Option<String>,
    /// True when the binding differs from the base template.
    pub is_modified: bool,
}

impl BindingRowSpec {
    pub(crate) fn new(
        section: ControllerBindingSection,
        input_glyph: impl Into<String>,
        input_label: impl Into<String>,
        mapped_action: impl Into<String>,
        activator: Option<String>,
    ) -> Self {
        Self {
            section,
            input_glyph: input_glyph.into(),
            input_label: input_label.into(),
            mapped_action: mapped_action.into(),
            activator,
            is_modified: false,
        }
    }
}

/// Complete view-model for the SteamOS Controller Settings / Layout Editor header & body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ControllerLayoutSummarySpec {
    pub game_title: String,
    pub active_template_name: String,
    /// Target controller badge label, e.g. `"Steam Deck"`, `"Xbox Series"`, `"DualSense"`.
    pub target_device_label: String,
    pub steam_input_enabled: bool,
    pub gyro_supported: bool,
    pub action_set_names: Vec<String>,
    pub active_action_set: usize,
    pub binding_rows: Vec<BindingRowSpec>,
}

impl ControllerLayoutSummarySpec {
    /// Returns the active action-set index safely clamped to `action_set_names`.
    pub(crate) fn clamped_action_set(&self) -> usize {
        if self.action_set_names.is_empty() {
            0
        } else {
            self.active_action_set.min(self.action_set_names.len() - 1)
        }
    }

    /// Switches the active action set (LB = `-1`, RB = `+1`) with wraparound.
    pub(crate) fn cycle_action_set(&mut self, delta: isize) {
        let len = self.action_set_names.len();
        if len == 0 {
            self.active_action_set = 0;
            return;
        }
        let cur = self.clamped_action_set() as isize;
        self.active_action_set = (cur + delta).rem_euclid(len as isize) as usize;
    }

    /// Filters `binding_rows` for the selected input section.
    pub(crate) fn rows_for_section(&self, section: ControllerBindingSection) -> Vec<&BindingRowSpec> {
        self.binding_rows.iter().filter(|row| row.section == section).collect()
    }
}

// ---------------------------------------------------------------------------
// 3. compute_controller_layout(viewport)
// ---------------------------------------------------------------------------

/// Non-overlapping SteamOS Controller Layout screen geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ControllerSkinLayout {
    pub viewport: Rect,
    /// 76px header summary bar (clamped cleanly on tiny viewports).
    pub header: Rect,
    /// Target controller badge slot inside `header`.
    pub header_device_badge: Rect,
    /// Active template pill slot inside `header`.
    pub header_template_pill: Rect,
    /// "编辑布局" / "Edit Layout" quick-action button inside `header`.
    pub header_edit_button: Rect,
    /// "浏览模板" / "Browse Templates" quick-action button inside `header`.
    pub header_browse_button: Rect,
    /// 38px horizontal action-set tab strip (LB/RB switchable).
    pub action_set_bar: Rect,
    /// Dual-pane body area below `action_set_bar`.
    pub body: Rect,
    /// 240px left input-section rail (`#171d25`).
    pub section_rail: Rect,
    /// Right binding pane (`#141a21`), containing optional gyro banner + binding list.
    pub binding_pane: Rect,
    /// Reserved gyro-unsupported warning banner slot at the top of `binding_pane`.
    pub gyro_banner_slot: Rect,
    /// Binding list area below `gyro_banner_slot` when `!gyro_supported`.
    pub binding_list_with_banner: Rect,
    /// Row height for right-pane binding entries (`50px` at normal viewports).
    pub binding_row_height: f32,
}

impl ControllerSkinLayout {
    /// Returns the active gyro warning banner rect when `!gyro_supported`, or `None` when supported.
    pub(crate) fn gyro_banner_rect(&self, gyro_supported: bool) -> Option<Rect> {
        if gyro_supported || !self.gyro_banner_slot.is_positive() {
            None
        } else {
            Some(self.gyro_banner_slot)
        }
    }

    /// Returns the binding list container rect, reclaiming the banner slot when gyro is supported.
    pub(crate) fn binding_list_rect(&self, gyro_supported: bool) -> Rect {
        if gyro_supported {
            self.binding_pane
        } else {
            self.binding_list_with_banner
        }
    }

    /// Computes non-overlapping horizontal tab rects inside `action_set_bar`,
    /// reserving left/right LB & RB bumper hint caps.
    pub(crate) fn action_set_tab_rects(&self, count: usize) -> Vec<Rect> {
        if count == 0 || !self.action_set_bar.is_positive() {
            return Vec::new();
        }
        let bar = self.action_set_bar;
        let pad_x = 12.0_f32.min(bar.width() * 0.04);
        let pad_y = 4.0_f32.min(bar.height() * 0.12);
        let bumper_w = 42.0_f32.min(bar.width() * 0.12);
        let inner_left = (bar.left() + pad_x + bumper_w).min(bar.right());
        let inner_right = (bar.right() - pad_x - bumper_w).max(inner_left);
        let avail_w = (inner_right - inner_left).max(0.0);
        let top = bar.top() + pad_y;
        let bottom = (bar.bottom() - pad_y).max(top);

        let gap = if count > 1 {
            6.0_f32.min(avail_w / (count as f32 * 4.0))
        } else {
            0.0
        };
        let total_gaps = gap * (count.saturating_sub(1) as f32);
        let max_tab_w = 180.0_f32;
        let tab_w = ((avail_w - total_gaps).max(0.0) / count as f32).min(max_tab_w);

        let mut rects = Vec::with_capacity(count);
        let mut x = inner_left;
        for _ in 0..count {
            let right = (x + tab_w).min(inner_right);
            rects.push(Rect::from_min_max(pos2(x, top), pos2(right, bottom)));
            x = (right + gap).min(inner_right);
        }
        rects
    }

    /// Computes the `index`-th binding row rect inside `list_rect` (with outer padding and gap).
    pub(crate) fn binding_row_rect(&self, list_rect: Rect, index: usize) -> Rect {
        let pad_x = 16.0_f32.min(list_rect.width() * 0.05);
        let pad_y = 10.0_f32.min(list_rect.height() * 0.05);
        let gap = 6.0_f32.min(self.binding_row_height * 0.15);
        let row_h = self.binding_row_height.max(0.0);
        let left = list_rect.left() + pad_x;
        let right = (list_rect.right() - pad_x).max(left);
        let top = list_rect.top() + pad_y + index as f32 * (row_h + gap);
        Rect::from_min_max(pos2(left, top), pos2(right, top + row_h))
    }
}

/// Computes clean, non-overlapping SteamOS Controller Settings rects for any `viewport`.
pub(crate) fn compute_controller_layout(viewport: Rect) -> ControllerSkinLayout {
    // Normalize degenerate or inverted viewports so widths/heights are never negative.
    let vp_w = if viewport.width().is_finite() { viewport.width().max(0.0) } else { 0.0 };
    let vp_h = if viewport.height().is_finite() { viewport.height().max(0.0) } else { 0.0 };
    let origin = pos2(
        if viewport.min.x.is_finite() { viewport.min.x } else { 0.0 },
        if viewport.min.y.is_finite() { viewport.min.y } else { 0.0 },
    );
    let vp = Rect::from_min_size(origin, vec2(vp_w, vp_h));

    // Vertical split: header (76px) -> action-set bar (38px) -> dual-pane body.
    let header_h = HEADER_HEIGHT.min(vp.height() * 0.35);
    let header = Rect::from_min_size(vp.min, vec2(vp.width(), header_h));

    let rem_after_header = (vp.height() - header_h).max(0.0);
    let tab_h = ACTION_SET_BAR_HEIGHT.min(rem_after_header * 0.25);
    let action_set_bar = Rect::from_min_size(pos2(vp.left(), header.bottom()), vec2(vp.width(), tab_h));

    let body_h = (vp.height() - header_h - tab_h).max(0.0);
    let body = Rect::from_min_size(pos2(vp.left(), action_set_bar.bottom()), vec2(vp.width(), body_h));

    // Header sub-rects: device badge | active template pill | 编辑布局 | 浏览模板
    let h_pad_x = 16.0_f32.min(header.width() * 0.04);
    let h_pad_y = 14.0_f32.min(header.height() * 0.18);
    let h_left = header.left() + h_pad_x;
    let h_right = (header.right() - h_pad_x).max(h_left);
    let h_top = header.top() + h_pad_y;
    let h_bottom = (header.bottom() - h_pad_y).max(h_top);
    let inner_w = (h_right - h_left).max(0.0);
    let gap = 10.0_f32.min(inner_w / 3.0);
    let avail = (inner_w - 3.0 * gap).max(0.0);

    let badge_want = 190.0_f32;
    let edit_want = 132.0_f32;
    let browse_want = 132.0_f32;
    let pill_min = 180.0_f32;

    let (badge_w, pill_w, edit_w, browse_w) =
        if avail >= badge_want + pill_min + edit_want + browse_want {
            (
                badge_want,
                avail - badge_want - edit_want - browse_want,
                edit_want,
                browse_want,
            )
        } else {
            let b = avail * 0.25;
            let p = avail * 0.35;
            let e = avail * 0.20;
            let br = (avail - b - p - e).max(0.0);
            (b, p, e, br)
        };

    let x0 = h_left;
    let r0 = (x0 + badge_w).min(h_right);
    let header_device_badge = Rect::from_min_max(pos2(x0, h_top), pos2(r0, h_bottom));

    let x1 = (r0 + gap).min(h_right);
    let r1 = (x1 + pill_w).min(h_right);
    let header_template_pill = Rect::from_min_max(pos2(x1, h_top), pos2(r1, h_bottom));

    let x2 = (r1 + gap).min(h_right);
    let r2 = (x2 + edit_w).min(h_right);
    let header_edit_button = Rect::from_min_max(pos2(x2, h_top), pos2(r2, h_bottom));

    let x3 = (r2 + gap).min(h_right);
    let r3 = (x3 + browse_w).min(h_right);
    let header_browse_button = Rect::from_min_max(pos2(x3, h_top), pos2(r3, h_bottom));

    // Dual-pane body: 240px left section rail + right binding pane.
    let rail_w = SECTION_RAIL_WIDTH.min(body.width() * 0.34);
    let section_rail = Rect::from_min_size(body.min, vec2(rail_w, body.height()));
    let pane_w = (body.width() - rail_w).max(0.0);
    let binding_pane = Rect::from_min_size(pos2(section_rail.right(), body.top()), vec2(pane_w, body.height()));

    // Gyro warning banner slot at the top of binding_pane (when !gyro_supported).
    let banner_h = GYRO_BANNER_HEIGHT.min(binding_pane.height() * 0.35);
    let gyro_banner_slot = Rect::from_min_size(binding_pane.min, vec2(binding_pane.width(), banner_h));
    let list_h = (binding_pane.height() - banner_h).max(0.0);
    let binding_list_with_banner = Rect::from_min_size(
        pos2(binding_pane.left(), gyro_banner_slot.bottom()),
        vec2(binding_pane.width(), list_h),
    );

    let binding_row_height = BINDING_ROW_HEIGHT.min(binding_pane.height().max(0.0));

    ControllerSkinLayout {
        viewport: vp,
        header,
        header_device_badge,
        header_template_pill,
        header_edit_button,
        header_browse_button,
        action_set_bar,
        body,
        section_rail,
        binding_pane,
        gyro_banner_slot,
        binding_list_with_banner,
        binding_row_height,
    }
}

// ---------------------------------------------------------------------------
// 4. egui 0.37 Painting Helpers
// ---------------------------------------------------------------------------

/// Paints the 76px SteamOS header summary bar: target controller badge,
/// active template pill, and "编辑布局" / "浏览模板" quick actions.
pub(crate) fn paint_controller_header(
    painter: &Painter,
    layout: &ControllerSkinLayout,
    spec: &ControllerLayoutSummarySpec,
    focused_action: Option<ControllerHeaderAction>,
    lang: Lang,
) {
    if !layout.header.is_positive() {
        return;
    }

    // Header surface (#171d25) + bottom hairline (#3d4450)
    painter.rect_filled(layout.header, CornerRadius::ZERO, SP_BG_RAIL);
    painter.line_segment(
        [layout.header.left_bottom(), layout.header.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    // 1. Target controller badge (e.g. Steam Deck / Xbox Series / DualSense)
    let badge = layout.header_device_badge;
    if badge.is_positive() {
        let r = paint::radius(6.0);
        painter.rect_filled(badge, r, SP_SURFACE_CARD);
        painter.rect_stroke(badge, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

        let dot_r = 5.0_f32.min(badge.height() * 0.22);
        let dot_center = pos2(badge.left() + 14.0, badge.center().y);
        let dot_color = if spec.steam_input_enabled { SP_BADGE_GREEN } else { SP_BORDER };
        painter.circle_filled(dot_center, dot_r, dot_color);

        let text_left = dot_center.x + dot_r + 8.0;
        let max_w = (badge.right() - text_left - 10.0).max(1.0);
        paint::line(
            painter,
            pos2(text_left, badge.center().y),
            Align2::LEFT_CENTER,
            &spec.target_device_label,
            w::font_semibold(14.0),
            SP_TEXT_PRIMARY,
            max_w,
        );
    }

    // 2. Active template pill
    let pill = layout.header_template_pill;
    if pill.is_positive() {
        let r = paint::radius(6.0);
        painter.rect_filled(pill, r, SP_SURFACE_CARD);
        painter.rect_stroke(pill, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

        // Left active accent bar (#1a9fff)
        let accent_bar = Rect::from_min_max(
            pos2(pill.left(), pill.top() + 6.0),
            pos2((pill.left() + 3.0).min(pill.right()), (pill.bottom() - 6.0).max(pill.top() + 6.0)),
        );
        if accent_bar.is_positive() {
            painter.rect_filled(accent_bar, paint::radius(2.0), SP_ACCENT_BLUE);
        }

        let text_left = pill.left() + 12.0;
        let max_w = (pill.right() - text_left - 12.0).max(1.0);
        let summary_top = pill.top() + pill.height() * 0.30;
        let summary_bot = pill.top() + pill.height() * 0.72;
        paint::line(
            painter,
            pos2(text_left, summary_top),
            Align2::LEFT_CENTER,
            &spec.game_title,
            w::font(11.5),
            SP_TEXT_SECONDARY,
            max_w,
        );
        paint::line(
            painter,
            pos2(text_left, summary_bot),
            Align2::LEFT_CENTER,
            &spec.active_template_name,
            w::font_bold(14.0),
            SP_TEXT_PRIMARY,
            max_w,
        );
    }

    // 3. Quick actions: 编辑布局 / 浏览模板
    paint_header_action_button(
        painter,
        layout.header_edit_button,
        ControllerHeaderAction::EditLayout.label(lang),
        focused_action == Some(ControllerHeaderAction::EditLayout),
    );
    paint_header_action_button(
        painter,
        layout.header_browse_button,
        ControllerHeaderAction::BrowseTemplates.label(lang),
        focused_action == Some(ControllerHeaderAction::BrowseTemplates),
    );
}

fn paint_header_action_button(painter: &Painter, rect: Rect, label: &str, focused: bool) {
    if !rect.is_positive() {
        return;
    }
    let r = paint::radius(6.0);
    let (fill, ink, border) = if focused {
        (SP_FOCUS_FILL, SP_FOCUS_INK, SP_FOCUS_FILL)
    } else {
        (SP_SURFACE_CARD, SP_TEXT_PRIMARY, SP_BORDER)
    };
    painter.rect_filled(rect, r, fill);
    painter.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    paint::line(
        painter,
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        w::font_semibold(13.5),
        ink,
        (rect.width() - 14.0).max(1.0),
    );
}

/// Paints the 38px horizontal Action-Set tab strip with LB/RB bumper hints.
pub(crate) fn paint_action_set_tabs(
    painter: &Painter,
    layout: &ControllerSkinLayout,
    spec: &ControllerLayoutSummarySpec,
    focused: bool,
) {
    let bar = layout.action_set_bar;
    if !bar.is_positive() {
        return;
    }
    painter.rect_filled(bar, CornerRadius::ZERO, SP_BG_DEEP);
    painter.line_segment(
        [bar.left_bottom(), bar.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    // LB / RB bumper caps
    let cap_h = 22.0_f32.min((bar.height() - 6.0).max(0.0));
    let cap_w = 30.0_f32.min(bar.width() * 0.08);
    if cap_h > 4.0 && cap_w > 8.0 {
        let lb = Rect::from_center_size(pos2(bar.left() + 12.0 + cap_w * 0.5, bar.center().y), vec2(cap_w, cap_h));
        let rb = Rect::from_center_size(pos2(bar.right() - 12.0 - cap_w * 0.5, bar.center().y), vec2(cap_w, cap_h));
        for (cap, text) in [(lb, "LB"), (rb, "RB")] {
            painter.rect_filled(cap, paint::radius(4.0), SP_SURFACE_CARD);
            painter.rect_stroke(cap, paint::radius(4.0), Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
            painter.text(cap.center(), Align2::CENTER_CENTER, text, w::font_bold(11.0), SP_TEXT_SECONDARY);
        }
    }

    let tabs = layout.action_set_tab_rects(spec.action_set_names.len());
    let active_idx = spec.clamped_action_set();
    for (idx, (tab_rect, name)) in tabs.into_iter().zip(spec.action_set_names.iter()).enumerate() {
        if !tab_rect.is_positive() {
            continue;
        }
        let is_active = idx == active_idx;
        let r = paint::radius(4.0);
        let (fill, ink) = if is_active && focused {
            (SP_FOCUS_FILL, SP_FOCUS_INK)
        } else if is_active {
            (SP_SURFACE_CARD, SP_TEXT_PRIMARY)
        } else {
            (Color32::TRANSPARENT, SP_TEXT_SECONDARY)
        };
        if fill != Color32::TRANSPARENT {
            painter.rect_filled(tab_rect, r, fill);
        }
        if is_active && !focused {
            let ul_left = (tab_rect.left() + 8.0).min(tab_rect.right());
            let ul_right = (tab_rect.right() - 8.0).max(ul_left);
            let underline = Rect::from_min_max(
                pos2(ul_left, (tab_rect.bottom() - 2.5).max(tab_rect.top())),
                pos2(ul_right, tab_rect.bottom()),
            );
            if underline.is_positive() {
                painter.rect_filled(underline, paint::radius(1.5), SP_ACCENT_BLUE);
            }
        }
        paint::line(
            painter,
            tab_rect.center(),
            Align2::CENTER_CENTER,
            name,
            if is_active { w::font_semibold(13.0) } else { w::font(13.0) },
            ink,
            (tab_rect.width() - 12.0).max(1.0),
        );
    }
}

/// Paints the 240px left input-section rail (`#171d25`) with SteamOS white focus inversion
/// (`#ffffff` fill + `#0e141b` ink) and `#1a9fff` active selection bar.
pub(crate) fn paint_controller_section_rail(
    painter: &Painter,
    rect: Rect,
    active_section: ControllerBindingSection,
    focused_section: Option<ControllerBindingSection>,
    lang: Lang,
) {
    if !rect.is_positive() {
        return;
    }

    painter.rect_filled(rect, CornerRadius::ZERO, SP_BG_RAIL);
    painter.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    let count = ControllerBindingSection::ALL.len();
    let pad_x = 12.0_f32.min(rect.width() * 0.08);
    let pad_y = 12.0_f32.min(rect.height() * 0.05);
    let inner_h = (rect.height() - 2.0 * pad_y).max(0.0);
    let gap = 4.0_f32.min(inner_h / (count as f32 * 4.0));
    let total_gaps = gap * (count.saturating_sub(1) as f32);
    let item_h = 44.0_f32.min(((inner_h - total_gaps).max(0.0)) / count as f32);
    let left = rect.left() + pad_x;
    let right = (rect.right() - pad_x).max(left);

    for (idx, section) in ControllerBindingSection::ALL.into_iter().enumerate() {
        let top = rect.top() + pad_y + idx as f32 * (item_h + gap);
        let item_rect = Rect::from_min_max(pos2(left, top), pos2(right, (top + item_h).min(rect.bottom())));
        if !item_rect.is_positive() {
            continue;
        }

        let is_focused = focused_section == Some(section);
        let is_active = active_section == section;
        let r = paint::radius(5.0);

        let (fill, ink) = if is_focused {
            (SP_FOCUS_FILL, SP_FOCUS_INK)
        } else if is_active {
            (SP_SURFACE_CARD, SP_TEXT_PRIMARY)
        } else {
            (Color32::TRANSPARENT, SP_TEXT_SECONDARY)
        };

        if fill != Color32::TRANSPARENT {
            painter.rect_filled(item_rect, r, fill);
        }

        if is_active && !is_focused {
            let accent = Rect::from_min_max(
                pos2(item_rect.left(), item_rect.top() + 6.0),
                pos2(
                    (item_rect.left() + 3.0).min(item_rect.right()),
                    (item_rect.bottom() - 6.0).max(item_rect.top() + 6.0),
                ),
            );
            if accent.is_positive() {
                painter.rect_filled(accent, paint::radius(2.0), SP_ACCENT_BLUE);
            }
        }

        let text_left = item_rect.left() + 14.0;
        let max_w = (item_rect.right() - text_left - 10.0).max(1.0);
        paint::line(
            painter,
            pos2(text_left, item_rect.center().y),
            Align2::LEFT_CENTER,
            section.title(lang),
            if is_focused || is_active { w::font_semibold(14.5) } else { w::font(14.5) },
            ink,
            max_w,
        );
    }
}

/// Paints one 50px binding row inside the right `#141a21` pane:
/// input glyph cap -> input label -> mapped action + optional activator badge.
pub(crate) fn paint_binding_row(
    painter: &Painter,
    rect: Rect,
    row: &BindingRowSpec,
    focused: bool,
) {
    if !rect.is_positive() {
        return;
    }

    let r = paint::radius(6.0);
    let (fill, primary_ink, secondary_ink, stroke_col) = if focused {
        (SP_FOCUS_FILL, SP_FOCUS_INK, Color32::from_rgb(0x3a, 0x43, 0x50), SP_FOCUS_FILL)
    } else {
        (SP_SURFACE_CARD, SP_TEXT_PRIMARY, SP_TEXT_SECONDARY, SP_BORDER)
    };
    painter.rect_filled(rect, r, fill);
    painter.rect_stroke(rect, r, Stroke::new(1.0, stroke_col), StrokeKind::Inside);

    let cy = rect.center().y;
    let pad_x = 12.0_f32.min(rect.width() * 0.04);

    // 1. Input glyph badge on the left
    let glyph_h = 28.0_f32.min((rect.height() - 10.0).max(0.0));
    let glyph_font = w::font_bold(12.5);
    let glyph_tw = paint::text_width(painter, &row.input_glyph, glyph_font.clone());
    let glyph_w = (glyph_tw + 16.0).max(glyph_h).min(rect.width() * 0.22);
    let glyph_rect = Rect::from_min_size(
        pos2(rect.left() + pad_x, cy - glyph_h * 0.5),
        vec2(glyph_w, glyph_h),
    );
    if glyph_rect.is_positive() {
        let (g_fill, g_ink, g_stroke) = if focused {
            (SP_BG_DEEP, Color32::WHITE, SP_BG_DEEP)
        } else {
            (SP_BG_PANE, SP_TEXT_PRIMARY, SP_BORDER)
        };
        let g_r = paint::radius(glyph_h * 0.35);
        painter.rect_filled(glyph_rect, g_r, g_fill);
        painter.rect_stroke(glyph_rect, g_r, Stroke::new(1.0, g_stroke), StrokeKind::Inside);
        paint::line(
            painter,
            glyph_rect.center(),
            Align2::CENTER_CENTER,
            &row.input_glyph,
            glyph_font,
            g_ink,
            (glyph_rect.width() - 6.0).max(1.0),
        );
    }

    // 2. Optional activator badge pinned to the right
    let mut right_cursor = rect.right() - pad_x;
    if let Some(activator) = row.activator.as_deref().filter(|s| !s.is_empty()) {
        let act_font = w::font_semibold(11.5);
        let act_tw = paint::text_width(painter, activator, act_font.clone());
        let act_h = 24.0_f32.min((rect.height() - 12.0).max(0.0));
        let act_w = (act_tw + 16.0).min(rect.width() * 0.26);
        let act_left = (right_cursor - act_w).max(glyph_rect.right() + 8.0);
        let act_rect = Rect::from_min_max(
            pos2(act_left, cy - act_h * 0.5),
            pos2(right_cursor.max(act_left), cy + act_h * 0.5),
        );
        if act_rect.is_positive() {
            let (a_fill, a_ink) = if focused {
                (SP_BG_DEEP, SP_ACCENT_BLUE)
            } else if row.is_modified {
                (SP_BADGE_GREEN, SP_BG_DEEP)
            } else {
                (SP_BG_RAIL, SP_ACCENT_BLUE)
            };
            painter.rect_filled(act_rect, paint::radius(act_h * 0.5), a_fill);
            paint::line(
                painter,
                act_rect.center(),
                Align2::CENTER_CENTER,
                activator,
                act_font,
                a_ink,
                (act_rect.width() - 8.0).max(1.0),
            );
            right_cursor = (act_rect.left() - 10.0).max(glyph_rect.right());
        }
    }

    // 3. Input label -> mapped action in the middle span
    let mid_left = glyph_rect.right() + 12.0;
    let mid_w = (right_cursor - mid_left).max(0.0);
    if mid_w > 12.0 {
        let label_w = (mid_w * 0.42).min(200.0);
        paint::line(
            painter,
            pos2(mid_left, cy),
            Align2::LEFT_CENTER,
            &row.input_label,
            w::font(13.5),
            secondary_ink,
            label_w.max(1.0),
        );

        let arrow_x = mid_left + label_w + 6.0;
        if arrow_x + 18.0 < right_cursor {
            painter.text(
                pos2(arrow_x, cy),
                Align2::LEFT_CENTER,
                "→",
                w::font_bold(13.5),
                if focused { SP_FOCUS_INK } else { SP_ACCENT_BLUE },
            );
            let action_x = arrow_x + 20.0;
            let action_w = (right_cursor - action_x).max(1.0);
            paint::line(
                painter,
                pos2(action_x, cy),
                Align2::LEFT_CENTER,
                &row.mapped_action,
                w::font_semibold(14.0),
                primary_ink,
                action_w,
            );
        }
    }
}

/// Paints the unsupported-gyro warning banner (e.g. for `xb360` / `xbox-series` controllers).
pub(crate) fn paint_gyro_unsupported_banner(
    painter: &Painter,
    rect: Rect,
    target_device_label: &str,
    lang: Lang,
) {
    if !rect.is_positive() {
        return;
    }

    let pad_x = 16.0_f32.min(rect.width() * 0.05);
    let pad_y = 6.0_f32.min(rect.height() * 0.14);
    let card = Rect::from_min_max(
        pos2(rect.left() + pad_x, rect.top() + pad_y),
        pos2((rect.right() - pad_x).max(rect.left() + pad_x), (rect.bottom() - pad_y).max(rect.top() + pad_y)),
    );
    if !card.is_positive() {
        return;
    }

    let r = paint::radius(6.0);
    painter.rect_filled(card, r, SP_WARN_BG);
    painter.rect_stroke(card, r, Stroke::new(1.0, SP_WARN_AMBER), StrokeKind::Inside);

    // Amber left accent strip
    let strip = Rect::from_min_max(
        card.left_top(),
        pos2((card.left() + 4.0).min(card.right()), card.bottom()),
    );
    painter.rect_filled(strip, paint::radius(2.0), SP_WARN_AMBER);

    let msg = match lang {
        Lang::SimplifiedChinese => format!("当前控制器 ({target_device_label}) 不支持陀螺仪输入"),
        _ => format!("Gyro input is not supported on {target_device_label}"),
    };
    let text_left = card.left() + 14.0;
    let max_w = (card.right() - text_left - 12.0).max(1.0);
    paint::line(
        painter,
        pos2(text_left, card.center().y),
        Align2::LEFT_CENTER,
        &msg,
        w::font_semibold(13.0),
        SP_WARN_AMBER,
        max_w,
    );
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_non_negative(r: Rect, label: &str) {
        assert!(r.min.x.is_finite() && r.min.y.is_finite(), "{label} min not finite: {r:?}");
        assert!(r.max.x.is_finite() && r.max.y.is_finite(), "{label} max not finite: {r:?}");
        assert!(r.width() >= 0.0, "{label} negative width: {}", r.width());
        assert!(r.height() >= 0.0, "{label} negative height: {}", r.height());
    }

    fn assert_contained(inner: Rect, outer: Rect, label: &str) {
        let eps = 1e-3;
        assert!(inner.left() + eps >= outer.left(), "{label} left out of bounds: {inner:?} vs {outer:?}");
        assert!(inner.top() + eps >= outer.top(), "{label} top out of bounds: {inner:?} vs {outer:?}");
        assert!(inner.right() <= outer.right() + eps, "{label} right out of bounds: {inner:?} vs {outer:?}");
        assert!(inner.bottom() <= outer.bottom() + eps, "{label} bottom out of bounds: {inner:?} vs {outer:?}");
    }

    fn assert_no_overlap(a: Rect, b: Rect, label: &str) {
        let inter = a.intersect(b);
        let overlap_area = inter.width().max(0.0) * inter.height().max(0.0);
        assert!(
            overlap_area <= 1e-3,
            "{label} overlap detected: {a:?} vs {b:?} (area={overlap_area})"
        );
    }

    fn assert_layout_invariants(vp: Rect) -> ControllerSkinLayout {
        let l = compute_controller_layout(vp);
        let rects = [
            ("viewport", l.viewport),
            ("header", l.header),
            ("header_device_badge", l.header_device_badge),
            ("header_template_pill", l.header_template_pill),
            ("header_edit_button", l.header_edit_button),
            ("header_browse_button", l.header_browse_button),
            ("action_set_bar", l.action_set_bar),
            ("body", l.body),
            ("section_rail", l.section_rail),
            ("binding_pane", l.binding_pane),
            ("gyro_banner_slot", l.gyro_banner_slot),
            ("binding_list_with_banner", l.binding_list_with_banner),
        ];
        for (name, r) in rects {
            assert_non_negative(r, name);
            assert_contained(r, l.viewport, name);
        }

        // Top-level vertical regions never overlap
        assert_no_overlap(l.header, l.action_set_bar, "header vs action_set_bar");
        assert_no_overlap(l.action_set_bar, l.body, "action_set_bar vs body");
        assert_no_overlap(l.header, l.body, "header vs body");

        // Header children contained and non-overlapping
        let header_items = [
            l.header_device_badge,
            l.header_template_pill,
            l.header_edit_button,
            l.header_browse_button,
        ];
        for item in header_items {
            assert_contained(item, l.header, "header child");
        }
        for i in 0..header_items.len() {
            for j in (i + 1)..header_items.len() {
                assert_no_overlap(header_items[i], header_items[j], "header children");
            }
        }

        // Body dual-pane children contained and non-overlapping
        assert_contained(l.section_rail, l.body, "section_rail");
        assert_contained(l.binding_pane, l.body, "binding_pane");
        assert_no_overlap(l.section_rail, l.binding_pane, "section_rail vs binding_pane");

        // Gyro banner slot & binding list non-overlapping inside binding_pane
        assert_contained(l.gyro_banner_slot, l.binding_pane, "gyro_banner_slot");
        assert_contained(l.binding_list_with_banner, l.binding_pane, "binding_list_with_banner");
        assert_no_overlap(l.gyro_banner_slot, l.binding_list_with_banner, "gyro_banner vs list");

        // Action-set tab rects non-overlapping and contained
        let tabs = l.action_set_tab_rects(4);
        for tab in &tabs {
            assert_non_negative(*tab, "action_set_tab");
            assert_contained(*tab, l.action_set_bar, "action_set_tab");
        }
        for i in 0..tabs.len() {
            for j in (i + 1)..tabs.len() {
                assert_no_overlap(tabs[i], tabs[j], "action_set_tabs");
            }
        }

        l
    }

    #[test]
    fn layout_1080p_at_150_percent() {
        // 1920x1080 @ 150% DPI = 1280x720 logical pixels
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let l = assert_layout_invariants(vp);
        assert_eq!(l.header.height(), HEADER_HEIGHT);
        assert_eq!(l.action_set_bar.height(), ACTION_SET_BAR_HEIGHT);
        assert_eq!(l.section_rail.width(), SECTION_RAIL_WIDTH);
        assert_eq!(l.binding_pane.width(), 1280.0 - SECTION_RAIL_WIDTH);
        assert_eq!(l.gyro_banner_slot.height(), GYRO_BANNER_HEIGHT);
        assert_eq!(l.binding_row_height, BINDING_ROW_HEIGHT);

        let list = l.binding_list_rect(false);
        let r0 = l.binding_row_rect(list, 0);
        let r1 = l.binding_row_rect(list, 1);
        assert_eq!(r0.height(), BINDING_ROW_HEIGHT);
        assert_no_overlap(r0, r1, "binding rows");
    }

    #[test]
    fn layout_800p_at_100_percent() {
        // Steam Deck native 1280x800 @ 100%
        let vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let l = assert_layout_invariants(vp);
        assert!(ACTION_SET_BAR_HEIGHT >= 44.0);
        assert_eq!(l.header.height(), 76.0);
        assert_eq!(l.action_set_bar.height(), 44.0);
        assert_eq!(l.body.height(), 800.0 - 76.0 - 44.0);
        assert_eq!(l.section_rail.width(), 240.0);
        assert!(l.gyro_banner_rect(false).is_some());
        assert!(l.gyro_banner_rect(true).is_none());
        assert_eq!(l.binding_list_rect(true), l.binding_pane);
    }

    #[test]
    fn layout_tiny_and_degenerate_viewports() {
        let cases = [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 200.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(160.0, 90.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(48.0, 32.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)),
            Rect::from_min_size(pos2(120.0, 64.0), vec2(400.0, 300.0)),
            Rect::from_min_max(pos2(100.0, 100.0), pos2(20.0, 20.0)),
        ];
        for vp in cases {
            let _ = assert_layout_invariants(vp);
        }
    }

    #[test]
    fn section_dpad_cycling_and_titles() {
        let mut cur = ControllerBindingSection::Buttons;
        for expected in ControllerBindingSection::ALL {
            assert_eq!(cur, expected);
            assert!(!cur.title_zh().is_empty());
            assert!(!cur.title_en().is_empty());
            assert_ne!(cur.title_zh(), cur.title_en());
            assert_eq!(cur.title(Lang::SimplifiedChinese), cur.title_zh());
            assert_eq!(cur.title(Lang::English), cur.title_en());
            cur = cur.next();
        }
        // Full wraparound back to Buttons
        assert_eq!(cur, ControllerBindingSection::Buttons);
        assert_eq!(cur.prev(), ControllerBindingSection::ActionSets);
        assert_eq!(ControllerBindingSection::Buttons.step(-2), ControllerBindingSection::Gyro);
        assert_eq!(ControllerBindingSection::Gyro.step(3), ControllerBindingSection::Dpad);
    }

    #[test]
    fn action_set_cycling_and_section_filtering() {
        let mut spec = ControllerLayoutSummarySpec {
            game_title: "Hades II".to_string(),
            active_template_name: "Official Layout".to_string(),
            target_device_label: "Xbox Series".to_string(),
            steam_input_enabled: true,
            gyro_supported: false,
            action_set_names: vec!["Default".into(), "Menu".into(), "Combat".into()],
            active_action_set: 0,
            binding_rows: vec![
                BindingRowSpec::new(ControllerBindingSection::Buttons, "A", "A Button", "Dash", None),
                BindingRowSpec::new(
                    ControllerBindingSection::Triggers,
                    "RT",
                    "Right Trigger",
                    "Cast",
                    Some("Soft Pull".into()),
                ),
            ],
        };

        spec.cycle_action_set(-1);
        assert_eq!(spec.active_action_set, 2);
        spec.cycle_action_set(1);
        assert_eq!(spec.active_action_set, 0);
        assert_eq!(spec.rows_for_section(ControllerBindingSection::Buttons).len(), 1);
        assert_eq!(spec.rows_for_section(ControllerBindingSection::Gyro).len(), 0);
    }

    #[test]
    fn palette_matches_sp_css_constants() {
        assert_eq!(SP_BG_DEEP, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(SP_BG_PANE, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(SP_BG_RAIL, Color32::from_rgb(0x17, 0x1d, 0x25));
        assert_eq!(SP_SURFACE_CARD, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(SP_BORDER, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(SP_FOCUS_FILL, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(SP_FOCUS_INK, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(SP_ACCENT_BLUE, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(SP_BADGE_GREEN, Color32::from_rgb(0x59, 0xbf, 0x40));
    }
}
