//! SteamOS Game Mode visual skin for the Controller Settings & Layout Editor.
//!
//! Uses the exact `sp.css` neutral-grey surface palette and white focus inversion
//! (`#ffffff` fill with `#0e141b` ink) with `#1a9fff` active accent and `#59bf40`
//! active status badges.

use std::f32::consts::{FRAC_PI_2, TAU};

use egui::{Align2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use i18n::{Lang, t};
use ui::widgets as w;

// Current UI text uses t!; explicit-language const callers share the same
// catalog resolver as the other Big Picture display and accessibility pages.
use super::system::accessibility::fixed_label as explicit_catalog_label;

fn gyro_banner_text(lang: Lang, target_device_label: &str) -> String {
    if lang == i18n::language() {
        t!("Gyro input is not supported on {target_device_label}", target_device_label = target_device_label)
    } else {
        explicit_catalog_label(lang, "Gyro input is not supported on {target_device_label}")
            .replace("{target_device_label}", target_device_label)
    }
}


use super::paint;
use super::steam_skin::SpPalette;

// ---------------------------------------------------------------------------
// Exact SteamOS Game Mode (sp.css) neutral-grey palette (single-source SpPalette)
// ---------------------------------------------------------------------------

/// Deepest canvas background & high-contrast focus ink (`#0e141b`).
pub(crate) const SP_BG_DEEP: Color32 = SpPalette::GREYNEUTRAL_2;
/// Right binding-list pane background (`#141a21`).
pub(crate) const SP_BG_PANE: Color32 = SpPalette::GREYNEUTRAL_3;
/// Left input-section rail & header summary surface (`#171d25`).
pub(crate) const SP_BG_RAIL: Color32 = SpPalette::GREYNEUTRAL_4;
/// Elevated row / pill / tab surface (`#23262e`).
pub(crate) const SP_SURFACE_CARD: Color32 = SpPalette::GREYNEUTRAL_6;
/// Hairline border / divider / inactive pill outline (`#3d4450`).
pub(crate) const SP_BORDER: Color32 = SpPalette::GREYNEUTRAL_8;
/// SteamOS Game Mode focus fill (`#ffffff`).
pub(crate) const SP_FOCUS_FILL: Color32 = SpPalette::FOCUS_BG;
/// SteamOS Game Mode focus ink (`#0e141b`).
pub(crate) const SP_FOCUS_INK: Color32 = SpPalette::FOCUS_INK;
/// Active selection / accent indicator (`#1a9fff`).
pub(crate) const SP_ACCENT_BLUE: Color32 = SpPalette::BLUE_8;
/// Active Steam Input / modified badge (`#59bf40`).
pub(crate) const SP_BADGE_GREEN: Color32 = SpPalette::PLAY_GREEN;

/// Primary neutral light text on dark SteamOS surfaces (`#b8bcbf`, `--color-greyneutral-12`).
pub(crate) const SP_TEXT_PRIMARY: Color32 = SpPalette::GREYNEUTRAL_12;
/// Secondary neutral muted text on dark SteamOS surfaces (`#8b929a`, `--color-greyneutral-11`).
pub(crate) const SP_TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_11;
/// Warning accent for unsupported gyro banner (`#ffc53d`).
pub(crate) const SP_WARN_AMBER: Color32 = SpPalette::AMBER;
/// Warning banner surface tint (`#1d1f23`, `--color-greyneutral-5`).
pub(crate) const SP_WARN_BG: Color32 = SpPalette::GREYNEUTRAL_5;

// ---------------------------------------------------------------------------
// Layout constants (logical px at 100% scale)
// ---------------------------------------------------------------------------

pub(crate) const HEADER_HEIGHT: f32 = 76.0;
pub(crate) const ACTION_SET_BAR_HEIGHT: f32 = 44.0;
pub(crate) const SECTION_RAIL_WIDTH: f32 = 240.0;
pub(crate) const RAIL_ROW_MIN_HEIGHT: f32 = 44.0;
pub(crate) const BINDING_ROW_HEIGHT: f32 = 50.0;
pub(crate) const GYRO_BANNER_HEIGHT: f32 = 44.0;
pub(crate) const RADIAL_MAX_SLOTS: usize = 16;

/// Sanitizes an arbitrary UI scale factor, clamping valid positive values to `[0.5, 3.0]`
/// and falling back to `1.0` for `NaN`, `±Inf`, or `<= 0.0`.
#[inline]
pub(crate) fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

#[inline]
fn rect_is_valid(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
        && rect.is_positive()
}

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

    /// Cycle forward (D-pad Down) with wraparound.
    pub(crate) const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Cycle backward (D-pad Up) with wraparound.
    #[cfg(test)]
    pub(crate) const fn prev(self) -> Self {
        let len = Self::ALL.len();
        Self::ALL[(self.index() + len - 1) % len]
    }

    /// Cycle by signed delta (D-pad Up/Down) with clean Euclidean wraparound.
    #[cfg(test)]
    pub(crate) fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = (self.index() as isize + delta).rem_euclid(len) as usize;
        Self::ALL[idx]
    }

    pub(crate) const fn title_zh(self) -> &'static str {
        self.title(Lang::SimplifiedChinese)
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
        explicit_catalog_label(lang, self.title_en())
    }

    fn display_title(self, lang: Lang) -> &'static str {
        if lang != i18n::language() {
            return self.title(lang);
        }
        match self {
            Self::Buttons => t!("Buttons"),
            Self::Dpad => t!("D-Pad"),
            Self::Triggers => t!("Triggers"),
            Self::Joysticks => t!("Joysticks"),
            Self::BackPaddles => t!("Back Paddles"),
            Self::Gyro => t!("Gyro"),
            Self::ActionSets => t!("Action Sets"),
        }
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
        let key = match self {
            Self::EditLayout => "Edit Layout",
            Self::BrowseTemplates => "Browse Templates",
        };
        explicit_catalog_label(lang, key)
    }

    fn display_label(self, lang: Lang) -> &'static str {
        if lang != i18n::language() {
            return self.label(lang);
        }
        match self {
            Self::EditLayout => t!("Edit Layout"),
            Self::BrowseTemplates => t!("Browse Templates"),
        }
    }
}

/// One binding row rendered in the right-hand binding list (`50px` row height).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BindingRowSpec {
    #[cfg(test)]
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
        #[cfg(not(test))]
        let _ = section;
        Self {
            #[cfg(test)]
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
    #[cfg(test)]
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
    #[cfg(test)]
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
    #[cfg(test)]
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
    #[cfg(test)]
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

/// Local x-extents of both bumper caps plus their common height. Keeping the
/// calculation in points makes it independent of viewport origin and pixel ratio.
fn bumper_dimensions(width: f32, height: f32, scale: f32) -> (f32, f32, f32) {
    let pad = (12.0 * scale).min(width * 0.04);
    let cap_w = (30.0 * scale).min(width * 0.08);
    let cap_h = (22.0 * scale).min(height * 0.8);
    (pad, cap_w, cap_h)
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

    /// Use the same measured bumper lanes for painting and hit geometry.
    fn bumper_rects(&self, scale: f32) -> [Rect; 2] {
        let bar = self.action_set_bar;
        let s = sanitize_scale(scale);
        let (pad, w, h) = bumper_dimensions(bar.width(), bar.height(), s);
        [bar.left() + pad + w * 0.5, bar.right() - pad - w * 0.5]
            .map(|x| Rect::from_center_size(pos2(x, bar.center().y), vec2(w, h)))
    }

    /// Computes non-overlapping horizontal tab rects inside `action_set_bar`,
    /// reserving left/right LB & RB bumper hint caps.
    pub(crate) fn action_set_tab_rects(&self, count: usize, scale: f32) -> Vec<Rect> {
        if count == 0 || !self.action_set_bar.is_positive() {
            return Vec::new();
        }
        let bar = self.action_set_bar;
        let s = sanitize_scale(scale);
        let [lb, rb] = self.bumper_rects(s);
        let edge_gap = (8.0 * s).min(bar.width() * 0.03);
        let pad_y = (4.0 * s).min(bar.height() * 0.12);
        let inner_left = (lb.right() + edge_gap).min(bar.right());
        let inner_right = (rb.left() - edge_gap).max(inner_left);
        let avail_w = (inner_right - inner_left).max(0.0);
        let top = bar.top() + pad_y;
        let bottom = (bar.bottom() - pad_y).max(top);

        let gap = if count > 1 {
            6.0_f32.min(avail_w / (count as f32 * 4.0))
        } else {
            0.0
        };
        let total_gaps = gap * (count.saturating_sub(1) as f32);
        let max_tab_w = 180.0 * s;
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
pub(crate) fn compute_controller_layout(viewport: Rect, scale: f32) -> ControllerSkinLayout {
    let s = sanitize_scale(scale);
    // Normalize degenerate or inverted viewports so widths/heights are never negative.
    let vp_w = if viewport.width().is_finite() { viewport.width().max(0.0) } else { 0.0 };
    let vp_h = if viewport.height().is_finite() { viewport.height().max(0.0) } else { 0.0 };
    let origin = pos2(
        if viewport.min.x.is_finite() { viewport.min.x } else { 0.0 },
        if viewport.min.y.is_finite() { viewport.min.y } else { 0.0 },
    );
    let vp = Rect::from_min_size(origin, vec2(vp_w, vp_h));

    // Vertical split: header (76px*s) -> action-set bar (38px*s) -> dual-pane body.
    let header_h = (HEADER_HEIGHT * s).min(vp.height() * 0.35);
    let header = Rect::from_min_size(vp.min, vec2(vp.width(), header_h));

    let rem_after_header = (vp.height() - header_h).max(0.0);
    let tab_h = (ACTION_SET_BAR_HEIGHT * s).min(rem_after_header * 0.25);
    let action_set_bar = Rect::from_min_size(pos2(vp.left(), header.bottom()), vec2(vp.width(), tab_h));

    let body_h = (vp.height() - header_h - tab_h).max(0.0);
    let body = Rect::from_min_size(pos2(vp.left(), action_set_bar.bottom()), vec2(vp.width(), body_h));

    // Header sub-rects: device badge | active template pill | Edit Layout | Browse Templates
    let h_pad_x = (16.0 * s).min(header.width() * 0.04);
    let h_pad_y = (14.0 * s).min(header.height() * 0.18);
    let h_left = header.left() + h_pad_x;
    let h_right = (header.right() - h_pad_x).max(h_left);
    let h_top = header.top() + h_pad_y;
    let h_bottom = (header.bottom() - h_pad_y).max(h_top);
    let inner_w = (h_right - h_left).max(0.0);
    let gap = (10.0 * s).min(inner_w / 3.0);
    let avail = (inner_w - 3.0 * gap).max(0.0);

    let badge_want = 190.0 * s;
    let edit_want = 132.0 * s;
    let browse_want = 132.0 * s;
    let pill_min = 180.0 * s;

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

    // Dual-pane body: 240px*s left section rail + right binding pane.
    let rail_w = (SECTION_RAIL_WIDTH * s).min(body.width() * 0.34);
    let section_rail = Rect::from_min_size(body.min, vec2(rail_w, body.height()));
    let pane_w = (body.width() - rail_w).max(0.0);
    let binding_pane = Rect::from_min_size(pos2(section_rail.right(), body.top()), vec2(pane_w, body.height()));

    // Gyro warning banner slot at the top of binding_pane (when !gyro_supported).
    let banner_h = (GYRO_BANNER_HEIGHT * s).min(binding_pane.height() * 0.35);
    let gyro_banner_slot = Rect::from_min_size(binding_pane.min, vec2(binding_pane.width(), banner_h));
    let list_h = (binding_pane.height() - banner_h).max(0.0);
    let binding_list_with_banner = Rect::from_min_size(
        pos2(binding_pane.left(), gyro_banner_slot.bottom()),
        vec2(binding_pane.width(), list_h),
    );

    let binding_row_height = (BINDING_ROW_HEIGHT * s).max(RAIL_ROW_MIN_HEIGHT).min(binding_pane.height().max(0.0));

    ControllerSkinLayout {
        #[cfg(test)]
        viewport: vp,
        header,
        header_device_badge,
        header_template_pill,
        header_edit_button,
        header_browse_button,
        action_set_bar,
        #[cfg(test)]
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
/// active template pill, and localized edit/browse quick actions.
pub(crate) fn paint_controller_header(
    painter: &Painter,
    layout: &ControllerSkinLayout,
    spec: &ControllerLayoutSummarySpec,
    focused_action: Option<ControllerHeaderAction>,
    lang: Lang,
    scale: f32,
) {
    if !rect_is_valid(layout.header) {
        return;
    }
    let s = sanitize_scale(scale);

    // Header surface (#171d25) + bottom hairline (#3d4450)
    painter.rect_filled(layout.header, CornerRadius::ZERO, SP_BG_RAIL);
    painter.line_segment(
        [layout.header.left_bottom(), layout.header.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    // 1. Target controller badge (e.g. Steam Deck / Xbox Series / DualSense)
    let badge = layout.header_device_badge;
    if badge.is_positive() {
        let r = paint::radius(6.0 * s);
        painter.rect_filled(badge, r, SP_SURFACE_CARD);
        painter.rect_stroke(badge, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

        let dot_r = (5.0 * s).min(badge.height() * 0.22);
        let dot_center = pos2(badge.left() + 14.0 * s, badge.center().y);
        let dot_color = if spec.steam_input_enabled { SP_BADGE_GREEN } else { SP_BORDER };
        painter.circle_filled(dot_center, dot_r, dot_color);

        let text_left = dot_center.x + dot_r + 8.0 * s;
        let max_w = (badge.right() - text_left - 10.0 * s).max(1.0);
        paint::line(
            painter,
            pos2(text_left, badge.center().y),
            Align2::LEFT_CENTER,
            &spec.target_device_label,
            w::font_semibold(14.0 * s),
            SP_TEXT_PRIMARY,
            max_w,
        );
    }

    // 2. Active template pill
    let pill = layout.header_template_pill;
    if pill.is_positive() {
        let r = paint::radius(6.0 * s);
        painter.rect_filled(pill, r, SP_SURFACE_CARD);
        painter.rect_stroke(pill, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

        // Left active accent bar (#1a9fff)
        let accent_bar = Rect::from_min_max(
            pos2(pill.left(), pill.top() + 6.0 * s),
            pos2((pill.left() + 3.0 * s).min(pill.right()), (pill.bottom() - 6.0 * s).max(pill.top() + 6.0 * s)),
        );
        if accent_bar.is_positive() {
            painter.rect_filled(accent_bar, paint::radius(2.0 * s), SP_ACCENT_BLUE);
        }

        let text_left = pill.left() + 12.0 * s;
        let max_w = (pill.right() - text_left - 12.0 * s).max(1.0);
        let summary_top = pill.top() + pill.height() * 0.30;
        let summary_bot = pill.top() + pill.height() * 0.72;
        paint::line(
            painter,
            pos2(text_left, summary_top),
            Align2::LEFT_CENTER,
            &spec.game_title,
            w::font(11.5 * s),
            SP_TEXT_SECONDARY,
            max_w,
        );
        paint::line(
            painter,
            pos2(text_left, summary_bot),
            Align2::LEFT_CENTER,
            &spec.active_template_name,
            w::font_bold(14.0 * s),
            SP_TEXT_PRIMARY,
            max_w,
        );
    }

    // 3. Quick actions: Edit Layout / Browse Templates
    paint_header_action_button(
        painter,
        layout.header_edit_button,
        ControllerHeaderAction::EditLayout.display_label(lang),
        focused_action == Some(ControllerHeaderAction::EditLayout),
        s,
    );
    paint_header_action_button(
        painter,
        layout.header_browse_button,
        ControllerHeaderAction::BrowseTemplates.display_label(lang),
        focused_action == Some(ControllerHeaderAction::BrowseTemplates),
        s,
    );
}

fn paint_header_action_button(painter: &Painter, rect: Rect, label: &str, focused: bool, scale: f32) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let r = paint::radius(6.0 * s);
    let (fill, ink) = if focused {
        (SP_FOCUS_FILL, SP_FOCUS_INK)
    } else {
        (SP_SURFACE_CARD, SP_TEXT_PRIMARY)
    };
    painter.rect_filled(rect, r, fill);
    if !focused {
        painter.rect_stroke(rect, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
    }
    paint::line(
        painter,
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        w::font_semibold(13.5 * s),
        ink,
        (rect.width() - 14.0 * s).max(1.0),
    );
}

/// Paints the 38px horizontal Action-Set tab strip with LB/RB bumper hints.
pub(crate) fn paint_action_set_tabs(
    painter: &Painter,
    layout: &ControllerSkinLayout,
    spec: &ControllerLayoutSummarySpec,
    focused: bool,
    scale: f32,
) {
    let bar = layout.action_set_bar;
    if !rect_is_valid(bar) {
        return;
    }
    let s = sanitize_scale(scale);
    painter.rect_filled(bar, CornerRadius::ZERO, SP_BG_DEEP);
    painter.line_segment(
        [bar.left_bottom(), bar.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    // LB / RB bumper caps
    let [lb, rb] = layout.bumper_rects(s);
    if lb.height() > 4.0 && lb.width() > 8.0 {
        for (cap, text) in [(lb, "LB"), (rb, "RB")] {
            let radius = paint::radius(cap.height() * 0.5);
            painter.rect_filled(cap, radius, SP_SURFACE_CARD);
            painter.rect_stroke(cap, radius, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
            super::steam_skin_views::fit_label(
                painter, cap, Align2::CENTER_CENTER, text, w::font_bold(11.0 * s), SP_TEXT_SECONDARY,
            );
        }
    }

    let tabs = layout.action_set_tab_rects(spec.action_set_names.len(), s);
    let active_idx = spec.clamped_action_set();
    for (idx, (tab_rect, name)) in tabs.into_iter().zip(spec.action_set_names.iter()).enumerate() {
        if !tab_rect.is_positive() {
            continue;
        }
        let is_active = idx == active_idx;
        let r = paint::radius(4.0 * s);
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
            let ul_left = (tab_rect.left() + 8.0 * s).min(tab_rect.right());
            let ul_right = (tab_rect.right() - 8.0 * s).max(ul_left);
            let underline = Rect::from_min_max(
                pos2(ul_left, (tab_rect.bottom() - 2.5 * s).max(tab_rect.top())),
                pos2(ul_right, tab_rect.bottom()),
            );
            if underline.is_positive() {
                painter.rect_filled(underline, paint::radius(1.5 * s), SP_ACCENT_BLUE);
            }
        }
        super::steam_skin_views::fit_label(
            painter, tab_rect.shrink2(vec2(6.0 * s, 0.0)), Align2::CENTER_CENTER, name,
            if is_active { w::font_semibold(13.0 * s) } else { w::font(13.0 * s) }, ink,
        );
    }
}

/// Computes non-squished (`>= 44.0px` height) left section-rail item rects,
/// scrolling to keep `focused_section` (or `active_section`) visible when `rect`
/// is shorter than the full 7-item stack.
pub(crate) fn compute_section_rail_rects(
    rect: Rect,
    active_section: ControllerBindingSection,
    focused_section: Option<ControllerBindingSection>,
    scale: f32,
) -> Vec<(ControllerBindingSection, Rect)> {
    if !rect_is_valid(rect) {
        return Vec::new();
    }
    let s = sanitize_scale(scale);

    let count = ControllerBindingSection::ALL.len();
    let pad_x = (12.0 * s).min(rect.width() * 0.08);
    let pad_y = (12.0 * s).min(rect.height() * 0.05);
    let inner_h = (rect.height() - 2.0 * pad_y).max(0.0);
    let gap = 4.0 * s;
    let item_h = (RAIL_ROW_MIN_HEIGHT * s).max(RAIL_ROW_MIN_HEIGHT);
    let total_content_h = count as f32 * item_h + (count.saturating_sub(1) as f32) * gap;
    let max_scroll = (total_content_h - inner_h).max(0.0);
    let scroll_y = if max_scroll <= 0.0 {
        0.0
    } else {
        let anchor_idx = focused_section.unwrap_or(active_section).index();
        let anchor_center = anchor_idx as f32 * (item_h + gap) + item_h * 0.5;
        (anchor_center - inner_h * 0.5).clamp(0.0, max_scroll)
    };

    let left = rect.left() + pad_x;
    let right = (rect.right() - pad_x).max(left);
    let mut out = Vec::with_capacity(count);
    for (idx, section) in ControllerBindingSection::ALL.into_iter().enumerate() {
        let top = rect.top() + pad_y + idx as f32 * (item_h + gap) - scroll_y;
        let item_rect = Rect::from_min_max(pos2(left, top), pos2(right, top + item_h));
        out.push((section, item_rect));
    }
    out
}

/// Paints the 240px left input-section rail (`#171d25`) with SteamOS white focus inversion
/// (`#ffffff` fill + `#0e141b` ink) and `#1a9fff` active selection bar.
///
/// Rail items always preserve the `>= 44.0px` touch-target floor; overflow is scrolled
/// and clipped to `rect` rather than squished below 44px.
pub(crate) fn paint_controller_section_rail(
    painter: &Painter,
    rect: Rect,
    active_section: ControllerBindingSection,
    focused_section: Option<ControllerBindingSection>,
    lang: Lang,
    scale: f32,
) {
    let items = compute_section_rail_rects(rect, active_section, focused_section, scale);
    paint_controller_section_rail_items(
        painter, rect, &items, active_section, focused_section, lang, scale,
    );
}

/// Paint the exact map already used for focus registration. A newly focused
/// or activated item changes its ink, not the hit geometry of this pass.
fn paint_controller_section_rail_items(
    painter: &Painter,
    rect: Rect,
    items: &[(ControllerBindingSection, Rect)],
    active_section: ControllerBindingSection,
    focused_section: Option<ControllerBindingSection>,
    lang: Lang,
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);

    painter.rect_filled(rect, CornerRadius::ZERO, SP_BG_RAIL);
    painter.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, SP_BORDER),
    );

    let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));

    for &(section, item_rect) in items {
        if !rect_is_valid(item_rect) || item_rect.bottom() < rect.top() || item_rect.top() > rect.bottom() {
            continue;
        }

        let is_focused = focused_section == Some(section);
        let is_active = active_section == section;
        let r = paint::radius(5.0 * s);

        let (fill, ink) = if is_focused {
            (SP_FOCUS_FILL, SP_FOCUS_INK)
        } else if is_active {
            (SP_SURFACE_CARD, SP_TEXT_PRIMARY)
        } else {
            (Color32::TRANSPARENT, SP_TEXT_SECONDARY)
        };

        if fill != Color32::TRANSPARENT {
            clipped.rect_filled(item_rect, r, fill);
        }

        if is_active && !is_focused {
            let accent = Rect::from_min_max(
                pos2(item_rect.left(), item_rect.top() + 6.0 * s),
                pos2(
                    (item_rect.left() + 3.0 * s).min(item_rect.right()),
                    (item_rect.bottom() - 6.0 * s).max(item_rect.top() + 6.0 * s),
                ),
            );
            if accent.is_positive() {
                clipped.rect_filled(accent, paint::radius(2.0 * s), SP_ACCENT_BLUE);
            }
        }

        let text_left = item_rect.left() + 14.0 * s;
        let max_w = (item_rect.right() - text_left - 10.0 * s).max(1.0);
        paint::line(
            &clipped,
            pos2(text_left, item_rect.center().y),
            Align2::LEFT_CENTER,
            section.display_title(lang),
            if is_focused || is_active { w::font_semibold(14.5 * s) } else { w::font(14.5 * s) },
            ink,
            max_w,
        );
    }
}

/// Per-visit scroll anchor. Hover may change the logical focus but must not
/// move the registered rows beneath a mouse/touch down or up. An actual
/// directional/restore move or committed section change may reveal a new row.
#[derive(Clone, Copy)]
struct ControllerRailAnchor {
    active: ControllerBindingSection,
    anchor: ControllerBindingSection,
    focused: Option<ControllerBindingSection>,
}

impl ControllerRailAnchor {
    fn update(
        previous: Option<Self>,
        active: ControllerBindingSection,
        focused: Option<ControllerBindingSection>,
        moved: bool,
        pointer_focus: bool,
    ) -> Self {
        let controller_changed = !pointer_focus && focused.is_some()
            && (moved || previous.is_some_and(|prior| prior.focused != focused));
        let anchor = if controller_changed {
            focused.unwrap_or(active)
        } else if let Some(previous) = previous {
            if previous.active != active { active } else { previous.anchor }
        } else {
            focused.unwrap_or(active)
        };
        Self { active, anchor, focused }
    }
}

/// Compact/accessibility editor rail: one anchor, one geometry map and one
/// clipped registration/paint pass. The visit-scoped IDs stay caller-owned.
#[allow(clippy::too_many_arguments)]
pub(crate) fn controller_section_rail_interactive(
    ui: &egui::Ui,
    focus: &mut super::focus::Focus,
    rect: Rect,
    active: ControllerBindingSection,
    state_key: egui::Id,
    id_for: impl Fn(ControllerBindingSection) -> egui::Id,
    ready: bool,
    lang: Lang,
    scale: f32,
) -> Option<ControllerBindingSection> {
    use super::focus::Place;
    let key = state_key.with(ui.ctx().viewport_id());
    let prior = ui.ctx().data(|d| d.get_temp::<ControllerRailAnchor>(key));
    let before = ControllerBindingSection::ALL.into_iter()
        .find(|&section| focus.current == Some(id_for(section)));
    let anchor = ControllerRailAnchor::update(prior, active, before, focus.moved, focus.by_pointer);
    if ui.is_enabled() && ui.is_visible() {
        ui.ctx().data_mut(|d| d.insert_temp(key, anchor));
    }
    let items = compute_section_rail_rects(rect, active, Some(anchor.anchor), scale);
    let clip = rect.intersect(ui.clip_rect());
    let mut focused = None;
    let mut selected = None;
    for &(section, item_rect) in &items {
        // Keep the offscreen logical rows available to direction navigation,
        // while their pointer targets are clipped exactly like their paint.
        let hit = focus.item(ui, id_for(section), item_rect, clip, Place::Page);
        if hit.focused {
            focused = Some(section);
            focus.hide_ring();
        }
        if ready && hit.activated && !focus.moved && item_rect.intersect(clip).is_positive() {
            selected = Some(section);
        }
    }
    paint_controller_section_rail_items(
        ui.painter(), rect, &items, selected.unwrap_or(active), focused, lang, scale,
    );
    selected
}

/// Paints one 50px binding row inside the right `#141a21` pane:
/// input glyph cap -> input label -> mapped action + optional activator badge.
pub(crate) fn paint_binding_row(
    painter: &Painter,
    rect: Rect,
    row: &BindingRowSpec,
    focused: bool,
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);

    let r = paint::radius(6.0 * s);
    let (fill, primary_ink, secondary_ink) = if focused {
        (SP_FOCUS_FILL, SP_FOCUS_INK, SpPalette::GREYNEUTRAL_8)
    } else {
        (SP_SURFACE_CARD, SP_TEXT_PRIMARY, SP_TEXT_SECONDARY)
    };
    painter.rect_filled(rect, r, fill);
    if !focused {
        painter.rect_stroke(rect, r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
    }

    let cy = rect.center().y;
    let pad_x = (12.0 * s).min(rect.width() * 0.04);

    // 1. Input glyph badge on the left
    let glyph_h = (28.0 * s).min((rect.height() - 10.0 * s).max(0.0));
    let glyph_font = w::font_bold(12.5 * s);
    let glyph_tw = paint::text_width(painter, &row.input_glyph, glyph_font.clone());
    let glyph_w = (glyph_tw + 16.0 * s).max(glyph_h).min(rect.width() * 0.22);
    let glyph_rect = Rect::from_min_size(
        pos2(rect.left() + pad_x, cy - glyph_h * 0.5),
        vec2(glyph_w, glyph_h),
    );
    if glyph_rect.is_positive() {
        let (g_fill, g_ink) = if focused {
            (SP_BG_DEEP, Color32::WHITE)
        } else {
            (SP_BG_PANE, SP_TEXT_PRIMARY)
        };
        let g_r = paint::radius(glyph_h * 0.35);
        painter.rect_filled(glyph_rect, g_r, g_fill);
        if !focused {
            painter.rect_stroke(glyph_rect, g_r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
        }
        paint::line(
            painter,
            glyph_rect.center(),
            Align2::CENTER_CENTER,
            &row.input_glyph,
            glyph_font,
            g_ink,
            (glyph_rect.width() - 6.0 * s).max(1.0),
        );
    }

    // 2. Optional activator badge pinned to the right
    let mut right_cursor = rect.right() - pad_x;
    if let Some(activator) = row.activator.as_deref().filter(|s| !s.is_empty()) {
        let act_font = w::font_semibold(11.5 * s);
        let act_tw = paint::text_width(painter, activator, act_font.clone());
        let act_h = (24.0 * s).min((rect.height() - 12.0 * s).max(0.0));
        let act_w = (act_tw + 16.0 * s).min(rect.width() * 0.26);
        let act_left = (right_cursor - act_w).max(glyph_rect.right() + 8.0 * s);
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
                (act_rect.width() - 8.0 * s).max(1.0),
            );
            right_cursor = (act_rect.left() - 10.0 * s).max(glyph_rect.right());
        }
    }

    // 3. Input label -> mapped action in the middle span
    let mid_left = glyph_rect.right() + 12.0 * s;
    let mid_w = (right_cursor - mid_left).max(0.0);
    if mid_w > 12.0 * s {
        let label_w = (mid_w * 0.42).min(200.0 * s);
        paint::line(
            painter,
            pos2(mid_left, cy),
            Align2::LEFT_CENTER,
            &row.input_label,
            w::font(13.5 * s),
            secondary_ink,
            label_w.max(1.0),
        );

        let arrow_x = mid_left + label_w + 6.0 * s;
        if arrow_x + 18.0 * s < right_cursor {
            painter.text(
                pos2(arrow_x, cy),
                Align2::LEFT_CENTER,
                "→",
                w::font_bold(13.5 * s),
                if focused { SP_FOCUS_INK } else { SP_ACCENT_BLUE },
            );
            let action_x = arrow_x + 20.0 * s;
            let action_w = (right_cursor - action_x).max(1.0);
            paint::line(
                painter,
                pos2(action_x, cy),
                Align2::LEFT_CENTER,
                &row.mapped_action,
                w::font_semibold(14.0 * s),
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
    scale: f32,
) {
    if !rect_is_valid(rect) {
        return;
    }
    let s = sanitize_scale(scale);

    let pad_x = (16.0 * s).min(rect.width() * 0.05);
    let pad_y = (6.0 * s).min(rect.height() * 0.14);
    let card = Rect::from_min_max(
        pos2(rect.left() + pad_x, rect.top() + pad_y),
        pos2((rect.right() - pad_x).max(rect.left() + pad_x), (rect.bottom() - pad_y).max(rect.top() + pad_y)),
    );
    if !card.is_positive() {
        return;
    }

    let r = paint::radius(6.0 * s);
    painter.rect_filled(card, r, SP_WARN_BG);
    painter.rect_stroke(card, r, Stroke::new(1.0, SP_WARN_AMBER), StrokeKind::Inside);

    // Amber left accent strip inset cleanly inside the 1px border (no double-border overlap).
    let strip = Rect::from_min_max(
        pos2(card.left() + 1.0, card.top() + 1.0),
        pos2((card.left() + 4.0 * s).min(card.right() - 1.0), (card.bottom() - 1.0).max(card.top() + 1.0)),
    );
    if strip.is_positive() {
        painter.rect_filled(strip, paint::radius(2.0 * s), SP_WARN_AMBER);
    }

    let msg = gyro_banner_text(lang, target_device_label);
    let text_left = card.left() + 14.0 * s;
    let max_w = (card.right() - text_left - 12.0 * s).max(1.0);
    paint::line(
        painter,
        pos2(text_left, card.center().y),
        Align2::LEFT_CENTER,
        &msg,
        w::font_semibold(13.0 * s),
        SP_WARN_AMBER,
        max_w,
    );
}

// ---------------------------------------------------------------------------
// 5. SteamOS Live Radial & Touch Menu Overlay Preview Painters
// ---------------------------------------------------------------------------

/// Pure layout geometry for one pie sector of the SteamOS radial menu preview.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RadialSectorGeometry {
    pub index: usize,
    #[cfg(test)]
    pub start_angle: f32,
    #[cfg(test)]
    pub end_angle: f32,
    pub badge_center: Pos2,
    pub polygon: Vec<Pos2>,
    pub is_active: bool,
}

/// Pure layout geometry for the SteamOS radial menu live overlay preview.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RadialPreviewGeometry {
    pub card_rect: Rect,
    pub header_rect: Rect,
    #[cfg(test)]
    pub canvas_rect: Rect,
    pub center: Pos2,
    pub outer_radius: f32,
    pub hub_radius: f32,
    pub sectors: Vec<RadialSectorGeometry>,
    pub active_slot: Option<usize>,
}

/// Computes pure, finite-scale-guarded geometry for a SteamOS radial menu preview
/// with 4–16 circular pie sectors (capped at [`RADIAL_MAX_SLOTS`]).
pub(crate) fn compute_radial_menu_preview_geometry(
    rect: Rect,
    slot_count: usize,
    active_slot: Option<usize>,
    scale: f32,
) -> Option<RadialPreviewGeometry> {
    if !rect_is_valid(rect) {
        return None;
    }
    let s = sanitize_scale(scale);
    let count = slot_count.min(RADIAL_MAX_SLOTS);
    let active = active_slot.filter(|&idx| idx < count);

    let pad = (12.0 * s).min(rect.width() * 0.08).min(rect.height() * 0.08);
    let header_h = (32.0 * s).min(rect.height() * 0.26);
    let header_rect = Rect::from_min_size(rect.min, vec2(rect.width(), header_h));
    let canvas_left = rect.left() + pad;
    let canvas_top = header_rect.bottom() + pad * 0.5;
    let canvas_right = (rect.right() - pad).max(canvas_left);
    let canvas_bottom = (rect.bottom() - pad).max(canvas_top);
    let canvas_rect = Rect::from_min_max(pos2(canvas_left, canvas_top), pos2(canvas_right, canvas_bottom));

    let center = canvas_rect.center();
    let max_fit_r = (canvas_rect.width().min(canvas_rect.height()) * 0.5).max(0.0);
    let outer_radius = max_fit_r * 0.92;
    let active_radius = (outer_radius * 1.04).min(max_fit_r);
    let hub_radius = outer_radius * 0.31;
    let badge_radius = outer_radius * 0.67;

    let mut sectors = Vec::with_capacity(count);
    if count > 0 && outer_radius > 2.0 {
        let step = TAU / count as f32;
        let gap_rad = (0.028_f32).min(step * 0.14);
        let arc_steps: usize = if count <= 6 { 10 } else { 7 };

        for idx in 0..count {
            let base = -FRAC_PI_2 - step * 0.5 + idx as f32 * step;
            let start_angle = base + gap_rad * 0.5;
            let end_angle = (base + step - gap_rad * 0.5).max(start_angle + 0.01);
            let mid_angle = (start_angle + end_angle) * 0.5;
            let is_active = active == Some(idx);
            let r = if is_active { active_radius } else { outer_radius };

            // Convex pie wedge from center to outer arc (for count >= 3, span < PI so strictly convex).
            let mut polygon = Vec::with_capacity(arc_steps + 2);
            polygon.push(center);
            for k in 0..=arc_steps {
                let frac = k as f32 / arc_steps as f32;
                let ang = start_angle + (end_angle - start_angle) * frac;
                polygon.push(pos2(center.x + ang.cos() * r, center.y + ang.sin() * r));
            }

            let badge_center = pos2(
                center.x + mid_angle.cos() * badge_radius,
                center.y + mid_angle.sin() * badge_radius,
            );
            sectors.push(RadialSectorGeometry {
                index: idx,
                #[cfg(test)]
                start_angle,
                #[cfg(test)]
                end_angle,
                badge_center,
                polygon,
                is_active,
            });
        }
    }

    Some(RadialPreviewGeometry {
        card_rect: rect,
        header_rect,
        #[cfg(test)]
        canvas_rect,
        center,
        outer_radius,
        hub_radius,
        sectors,
        active_slot: active,
    })
}

/// Paints a SteamOS translucent circular radial-menu overlay preview with 4–16 pie sectors,
/// center deadzone hub, slot glyph/label badges, and `#1A9FFF` / `#FFFFFF` active highlight.
pub(crate) fn paint_radial_menu_preview(
    painter: &Painter,
    rect: Rect,
    title: &str,
    slots: &[(&str, &str)],
    active_slot: Option<usize>,
    scale: f32,
) {
    let Some(geom) = compute_radial_menu_preview_geometry(rect, slots.len(), active_slot, scale) else {
        return;
    };
    let s = sanitize_scale(scale);
    let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));

    // Card container (#171d25) with single crisp 1px border (#3d4450)
    let card_r = paint::radius(8.0 * s);
    clipped.rect_filled(geom.card_rect, card_r, SP_BG_RAIL);
    clipped.rect_stroke(geom.card_rect, card_r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

    // Header title + bottom divider
    let hdr_pad = (12.0 * s).min(geom.header_rect.width() * 0.08);
    paint::line(
        &clipped,
        pos2(geom.header_rect.left() + hdr_pad, geom.header_rect.center().y),
        Align2::LEFT_CENTER,
        title,
        w::font_semibold((13.0 * s).clamp(10.0, 20.0)),
        SP_TEXT_PRIMARY,
        (geom.header_rect.width() - 2.0 * hdr_pad).max(1.0),
    );
    clipped.line_segment(
        [
            pos2(geom.header_rect.left() + 1.0, geom.header_rect.bottom()),
            pos2((geom.header_rect.right() - 1.0).max(geom.header_rect.left() + 1.0), geom.header_rect.bottom()),
        ],
        Stroke::new(1.0, SP_BORDER),
    );

    if geom.outer_radius <= 2.0 {
        return;
    }

    // Translucent dark circular backdrop ring
    clipped.circle_filled(
        geom.center,
        geom.outer_radius,
        Color32::from_rgba_unmultiplied(
            SpPalette::GREYNEUTRAL_2.r(),
            SpPalette::GREYNEUTRAL_2.g(),
            SpPalette::GREYNEUTRAL_2.b(),
            208,
        ),
    );

    // Paint inactive sectors first, then active sector on top for crisp highlight edge
    let inactive_fill = Color32::from_rgba_unmultiplied(
        SpPalette::GREYNEUTRAL_6.r(),
        SpPalette::GREYNEUTRAL_6.g(),
        SpPalette::GREYNEUTRAL_6.b(),
        224,
    );
    let active_fill = Color32::from_rgba_unmultiplied(
        SpPalette::BLUE_8.r(),
        SpPalette::BLUE_8.g(),
        SpPalette::BLUE_8.b(),
        232,
    );
    let active_stroke = Stroke::new((2.0 * s).clamp(1.5, 3.0), SP_FOCUS_FILL);
    let inactive_stroke = Stroke::new(1.0, SP_BORDER);

    for pass_active in [false, true] {
        for sector in &geom.sectors {
            if sector.is_active != pass_active {
                continue;
            }
            let (fill, stroke) = if sector.is_active {
                (active_fill, active_stroke)
            } else {
                (inactive_fill, inactive_stroke)
            };
            if sector.polygon.len() >= 3 {
                clipped.add(Shape::convex_polygon(sector.polygon.clone(), fill, stroke));
            }
        }
    }

    // Slot glyph & short label badges inside each sector
    let dense = geom.sectors.len() > 8;
    let glyph_font = w::font_bold(((if dense { 10.0 } else { 11.5 }) * s).clamp(8.5, 16.0));
    let label_font = w::font_semibold(((if dense { 9.0 } else { 10.5 }) * s).clamp(8.0, 14.0));
    let pill_h = ((if dense { 16.0 } else { 20.0 }) * s).clamp(13.0, 26.0);
    let max_label_w = (geom.outer_radius * if dense { 0.34 } else { 0.46 }).max(18.0);

    for sector in &geom.sectors {
        let Some(&(glyph, label)) = slots.get(sector.index) else {
            continue;
        };
        let pill_min_w = pill_h.min(max_label_w);
        let pill_w = (paint::text_width(&clipped, glyph, glyph_font.clone()) + 10.0 * s)
            .clamp(pill_min_w, max_label_w);
        let glyph_y = if dense || geom.outer_radius < 72.0 {
            sector.badge_center.y
        } else {
            sector.badge_center.y - 7.0 * s
        };
        let pill_rect = Rect::from_center_size(pos2(sector.badge_center.x, glyph_y), vec2(pill_w, pill_h));
        let (pill_fill, pill_ink, label_ink) = if sector.is_active {
            (SP_FOCUS_FILL, SP_FOCUS_INK, SP_FOCUS_FILL)
        } else {
            (SP_BG_DEEP, SP_ACCENT_BLUE, SP_TEXT_PRIMARY)
        };
        clipped.rect_filled(pill_rect, paint::radius(pill_h * 0.45), pill_fill);
        paint::line(
            &clipped,
            pill_rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            glyph_font.clone(),
            pill_ink,
            (pill_rect.width() - 4.0).max(1.0),
        );
        if !dense && geom.outer_radius >= 72.0 && !label.is_empty() {
            paint::line(
                &clipped,
                pos2(sector.badge_center.x, pill_rect.bottom() + 7.5 * s),
                Align2::CENTER_CENTER,
                label,
                label_font.clone(),
                label_ink,
                max_label_w,
            );
        }
    }

    // Center deadzone hub
    clipped.circle_filled(geom.center, geom.hub_radius, SP_BG_DEEP);
    let hub_border = if geom.active_slot.is_some() { SP_ACCENT_BLUE } else { SP_BORDER };
    clipped.circle_stroke(
        geom.center,
        geom.hub_radius,
        Stroke::new((1.5 * s).clamp(1.0, 2.5), hub_border),
    );
    if let Some(active_idx) = geom.active_slot
        && let Some(&(glyph, label)) = slots.get(active_idx)
    {
        let hub_w = (geom.hub_radius * 1.75).max(12.0);
        paint::line(
            &clipped,
            pos2(geom.center.x, geom.center.y - 7.0 * s),
            Align2::CENTER_CENTER,
            glyph,
            w::font_bold((12.0 * s).clamp(9.0, 18.0)),
            SP_ACCENT_BLUE,
            hub_w,
        );
        paint::line(
            &clipped,
            pos2(geom.center.x, geom.center.y + 8.0 * s),
            Align2::CENTER_CENTER,
            label,
            w::font_semibold((10.0 * s).clamp(8.0, 14.0)),
            SP_TEXT_PRIMARY,
            hub_w,
        );
    } else {
        clipped.circle_filled(geom.center, (3.0 * s).clamp(2.0, 5.0), SP_BORDER);
    }
}

/// Pure layout geometry for one tile of the SteamOS touch menu preview.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TouchTileGeometry {
    pub index: usize,
    pub rect: Rect,
    pub is_active: bool,
}

/// Pure layout geometry for the SteamOS touch menu live overlay preview.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchPreviewGeometry {
    pub card_rect: Rect,
    pub header_rect: Rect,
    #[cfg(test)]
    pub grid_rect: Rect,
    #[cfg(test)]
    pub cols: usize,
    #[cfg(test)]
    pub rows: usize,
    pub tiles: Vec<TouchTileGeometry>,
    pub active_slot: Option<usize>,
}

/// Computes pure, finite-scale-guarded tile grid geometry for a SteamOS touch menu preview
/// (e.g., 2×2, 3×3, 4×4; up to 16 tiles).
pub(crate) fn compute_touch_menu_preview_geometry(
    rect: Rect,
    cols: usize,
    slot_count: usize,
    active_slot: Option<usize>,
    scale: f32,
) -> Option<TouchPreviewGeometry> {
    if !rect_is_valid(rect) {
        return None;
    }
    let s = sanitize_scale(scale);
    let safe_cols = cols.clamp(1, 4);
    let count = slot_count.min(RADIAL_MAX_SLOTS);
    let rows = if count == 0 { 0 } else { count.div_ceil(safe_cols) };
    let active = active_slot.filter(|&idx| idx < count);

    let pad = (12.0 * s).min(rect.width() * 0.08).min(rect.height() * 0.08);
    let header_h = (32.0 * s).min(rect.height() * 0.26);
    let header_rect = Rect::from_min_size(rect.min, vec2(rect.width(), header_h));

    let grid_left = rect.left() + pad;
    let grid_top = header_rect.bottom() + pad * 0.75;
    let grid_right = (rect.right() - pad).max(grid_left);
    let grid_bottom = (rect.bottom() - pad).max(grid_top);
    let grid_rect = Rect::from_min_max(pos2(grid_left, grid_top), pos2(grid_right, grid_bottom));

    let mut tiles = Vec::with_capacity(count);
    if count > 0 && rows > 0 && grid_rect.is_positive() {
        let gap = (8.0 * s)
            .min(grid_rect.width() / (safe_cols as f32 * 4.0))
            .min(grid_rect.height() / (rows as f32 * 4.0));
        let tile_w = ((grid_rect.width() - gap * (safe_cols.saturating_sub(1) as f32)).max(0.0))
            / safe_cols as f32;
        let tile_h = ((grid_rect.height() - gap * (rows.saturating_sub(1) as f32)).max(0.0))
            / rows as f32;

        for idx in 0..count {
            let row = idx / safe_cols;
            let col = idx % safe_cols;
            let x = grid_rect.left() + col as f32 * (tile_w + gap);
            let y = grid_rect.top() + row as f32 * (tile_h + gap);
            let tile_rect = Rect::from_min_size(pos2(x, y), vec2(tile_w, tile_h));
            tiles.push(TouchTileGeometry {
                index: idx,
                rect: tile_rect,
                is_active: active == Some(idx),
            });
        }
    }

    Some(TouchPreviewGeometry {
        card_rect: rect,
        header_rect,
        #[cfg(test)]
        grid_rect,
        #[cfg(test)]
        cols: safe_cols,
        #[cfg(test)]
        rows,
        tiles,
        active_slot: active,
    })
}

/// Paints a SteamOS rounded tile-grid touch-menu overlay preview (e.g. 2×2, 3×3, 4×4)
/// with highlighted active tile (`#FFFFFF` / `#0E141B`) and crisp `#1A9FFF` Steam focus ring.
pub(crate) fn paint_touch_menu_preview(
    painter: &Painter,
    rect: Rect,
    title: &str,
    cols: usize,
    slots: &[(&str, &str)],
    active_slot: Option<usize>,
    scale: f32,
) {
    let Some(geom) = compute_touch_menu_preview_geometry(rect, cols, slots.len(), active_slot, scale)
    else {
        return;
    };
    let s = sanitize_scale(scale);
    let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));

    // Card container (#171d25) with single crisp 1px border (#3d4450)
    let card_r = paint::radius(8.0 * s);
    clipped.rect_filled(geom.card_rect, card_r, SP_BG_RAIL);
    clipped.rect_stroke(geom.card_rect, card_r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);

    // Header title + bottom divider
    let hdr_pad = (12.0 * s).min(geom.header_rect.width() * 0.08);
    paint::line(
        &clipped,
        pos2(geom.header_rect.left() + hdr_pad, geom.header_rect.center().y),
        Align2::LEFT_CENTER,
        title,
        w::font_semibold((13.0 * s).clamp(10.0, 20.0)),
        SP_TEXT_PRIMARY,
        (geom.header_rect.width() - 2.0 * hdr_pad).max(1.0),
    );
    clipped.line_segment(
        [
            pos2(geom.header_rect.left() + 1.0, geom.header_rect.bottom()),
            pos2((geom.header_rect.right() - 1.0).max(geom.header_rect.left() + 1.0), geom.header_rect.bottom()),
        ],
        Stroke::new(1.0, SP_BORDER),
    );

    let tile_r = paint::radius(6.0 * s);
    let inactive_fill = Color32::from_rgba_unmultiplied(
        SpPalette::GREYNEUTRAL_6.r(),
        SpPalette::GREYNEUTRAL_6.g(),
        SpPalette::GREYNEUTRAL_6.b(),
        232,
    );
    let glyph_font = w::font_bold((12.0 * s).clamp(9.0, 17.0));
    let label_font = w::font_semibold((11.0 * s).clamp(8.5, 15.0));

    for tile in &geom.tiles {
        if !rect_is_valid(tile.rect) {
            continue;
        }
        let Some(&(glyph, label)) = slots.get(tile.index) else {
            continue;
        };

        if tile.is_active {
            clipped.rect_filled(tile.rect, tile_r, SP_FOCUS_FILL);
            clipped.rect_stroke(
                tile.rect,
                tile_r,
                Stroke::new((2.0 * s).clamp(1.5, 3.0), SP_ACCENT_BLUE),
                StrokeKind::Outside,
            );
        } else {
            clipped.rect_filled(tile.rect, tile_r, inactive_fill);
            clipped.rect_stroke(tile.rect, tile_r, Stroke::new(1.0, SP_BORDER), StrokeKind::Inside);
        }

        let max_w = (tile.rect.width() - 10.0 * s).max(1.0);
        let pill_h = (20.0 * s).min(tile.rect.height() * 0.42).max(12.0);
        let pill_min_w = pill_h.min(max_w);
        let pill_w = (paint::text_width(&clipped, glyph, glyph_font.clone()) + 12.0 * s)
            .clamp(pill_min_w, max_w);
        let show_label = tile.rect.height() >= 40.0 * s && !label.is_empty();
        let pill_y = if show_label {
            tile.rect.center().y - 9.0 * s
        } else {
            tile.rect.center().y
        };
        let pill_rect = Rect::from_center_size(pos2(tile.rect.center().x, pill_y), vec2(pill_w, pill_h));
        let (pill_fill, pill_ink, label_ink) = if tile.is_active {
            (SP_BG_DEEP, SP_ACCENT_BLUE, SP_FOCUS_INK)
        } else {
            (SP_BG_DEEP, SP_ACCENT_BLUE, SP_TEXT_PRIMARY)
        };
        clipped.rect_filled(pill_rect, paint::radius(pill_h * 0.38), pill_fill);
        paint::line(
            &clipped,
            pill_rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            glyph_font.clone(),
            pill_ink,
            (pill_rect.width() - 4.0).max(1.0),
        );
        if show_label {
            paint::line(
                &clipped,
                pos2(tile.rect.center().x, pill_rect.bottom() + 9.0 * s),
                Align2::CENTER_CENTER,
                label,
                label_font.clone(),
                label_ink,
                max_w,
            );
        }
    }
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
        let l = compute_controller_layout(vp, 1.0);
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
        let tabs = l.action_set_tab_rects(4, 1.0);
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
    fn bumper_dimensions_scale_continuously_and_leave_the_middle_for_tabs() {
        for width in [1280.0, 853.3333, 375.0, 128.0, 3.0] {
            for scale in [0.8, 1.0, 1.25, 1.5, 1.75] {
                let height = 38.0 * scale;
                let (pad, w, h) = bumper_dimensions(width, height, scale);
                assert!(pad >= 0.0 && w > 0.0 && h > 0.0 && h <= height);
                assert!((pad + w) * 2.0 < width);
                assert!(w <= width * 0.08 && h <= height * 0.8);
            }
        }
        assert_eq!(bumper_dimensions(1280.0, 57.0, 1.5), (18.0, 45.0, 33.0));
    }

    #[test]
    fn bumper_and_tab_lanes_do_not_intersect_at_fractional_scales() {
        for (width, scale) in [(1280.0, 1.5), (1280.0, 1.0), (375.0, 1.25)] {
            let layout = compute_controller_layout(Rect::from_min_size(pos2(17.0, 9.0), vec2(width, 720.0)), scale);
            let [lb, rb] = layout.bumper_rects(scale);
            assert_eq!(lb.center().y, rb.center().y);
            for tab in layout.action_set_tab_rects(5, scale) {
                assert!(tab.left() >= lb.right() && tab.right() <= rb.left());
                assert!((tab.center().y - lb.center().y).abs() < 0.01);
            }
        }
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
            // Not-yet-integrated catalog entries fall back to their English key.
            for lang in Lang::ALL {
                assert_eq!(cur.display_title(lang), cur.title(lang));
            }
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
    fn explicit_and_active_controller_labels_match_native_catalog_text() {
        for (lang, buttons, edit, banner) in [
            (Lang::Spanish, "Botones", "Editar configuración", "Pad {LB} no admite la entrada de giroscopio"),
            (Lang::French, "Boutons", "Modifier la configuration", "La saisie gyroscopique n’est pas prise en charge par Pad {LB}"),
            (Lang::Russian, "Кнопки", "Изменить раскладку", "Ввод с гироскопа не поддерживается на Pad {LB}"),
        ] {
            // Verify active t! and explicit lookup with a different UI language.
            for active in [lang, Lang::English] {
                crate::builtin::with_language(active, || {
                    assert_eq!(ControllerBindingSection::Buttons.display_title(lang), buttons);
                    assert_eq!(ControllerHeaderAction::EditLayout.display_label(lang), edit);
                    assert_eq!(gyro_banner_text(lang, "Pad {LB}"), banner);
                    assert_eq!(i18n::language(), active);
                });
            }
        }
    }

    #[test]
    fn explicit_controller_language_is_independent_of_the_ui_language() {
        const FR: &str = ControllerBindingSection::Dpad.title(Lang::French);
        const ES: &str = ControllerHeaderAction::EditLayout.label(Lang::Spanish);
        assert_eq!(FR, "Croix directionnelle");
        assert_eq!(ES, "Editar configuración");
        for lang in Lang::ALL {
            for action in [ControllerHeaderAction::EditLayout, ControllerHeaderAction::BrowseTemplates] {
                assert_eq!(action.display_label(lang), action.label(lang));
            }
            let message = gyro_banner_text(lang, "fixture {LB}");
            assert!(message.contains("fixture {LB}") && !message.contains("{target_device_label}"));
        }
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

    #[test]
    fn section_rail_never_shrinks_below_44px_touch_floor() {
        let viewports = [
            Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 600.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 320.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(240.0, 180.0)),
            Rect::from_min_size(pos2(0.0, 0.0), vec2(180.0, 96.0)),
        ];
        for rail_rect in viewports {
            for focused in [None, Some(ControllerBindingSection::Buttons), Some(ControllerBindingSection::ActionSets)] {
                let items = compute_section_rail_rects(rail_rect, ControllerBindingSection::Gyro, focused, 1.0);
                assert_eq!(items.len(), ControllerBindingSection::ALL.len());
                for (_, r) in &items {
                    assert_non_negative(*r, "section_rail_item");
                    assert!(
                        r.height() >= RAIL_ROW_MIN_HEIGHT - 1e-4,
                        "rail item shrunk below 44px: height={} in rail={rail_rect:?}",
                        r.height()
                    );
                }
                for pair in items.windows(2) {
                    assert_no_overlap(pair[0].1, pair[1].1, "section_rail_adjacent");
                }
            }
        }
    }

    #[test]
    fn radial_menu_preview_geometry_4_8_12_slots_and_active_highlight() {
        let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(380.0, 380.0));
        for count in [4_usize, 8, 12] {
            let active = Some(count / 2);
            let geom = compute_radial_menu_preview_geometry(card, count, active, 1.0)
                .expect("valid radial geometry");
            assert_non_negative(geom.card_rect, "radial_card");
            assert_non_negative(geom.header_rect, "radial_header");
            assert_non_negative(geom.canvas_rect, "radial_canvas");
            assert!(geom.center.x.is_finite() && geom.center.y.is_finite());
            assert!(geom.outer_radius.is_finite() && geom.outer_radius > 0.0);
            assert!(geom.hub_radius.is_finite() && geom.hub_radius > 0.0 && geom.hub_radius < geom.outer_radius);
            assert_eq!(geom.sectors.len(), count);
            assert_eq!(geom.active_slot, active);

            let active_count = geom.sectors.iter().filter(|s| s.is_active).count();
            assert_eq!(active_count, 1, "exactly one sector must be active for {count} slots");
            for sector in &geom.sectors {
                assert!(sector.start_angle.is_finite() && sector.end_angle.is_finite());
                assert!(sector.end_angle > sector.start_angle);
                assert!(sector.badge_center.x.is_finite() && sector.badge_center.y.is_finite());
                assert!(sector.polygon.len() >= 3);
                for pt in &sector.polygon {
                    assert!(pt.x.is_finite() && pt.y.is_finite());
                }
            }
        }

        // Out-of-bounds active slot is safely ignored without panicking.
        let oob = compute_radial_menu_preview_geometry(card, 4, Some(99), 1.0).unwrap();
        assert_eq!(oob.active_slot, None);
        assert!(oob.sectors.iter().all(|s| !s.is_active));
    }

    #[test]
    fn touch_menu_preview_geometry_2x2_3x3_4x4_and_active_highlight() {
        let card = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 360.0));
        for (cols, slots, expected_rows) in [(2_usize, 4_usize, 2_usize), (3, 9, 3), (4, 16, 4)] {
            let active = Some(slots - 1);
            let geom = compute_touch_menu_preview_geometry(card, cols, slots, active, 1.0)
                .expect("valid touch geometry");
            assert_eq!(geom.cols, cols);
            assert_eq!(geom.rows, expected_rows);
            assert_eq!(geom.tiles.len(), slots);
            assert_eq!(geom.active_slot, active);

            let active_count = geom.tiles.iter().filter(|t| t.is_active).count();
            assert_eq!(active_count, 1);
            for tile in &geom.tiles {
                assert_non_negative(tile.rect, "touch_tile");
                assert_contained(tile.rect, geom.grid_rect, "touch_tile");
            }
            for i in 0..geom.tiles.len() {
                for j in (i + 1)..geom.tiles.len() {
                    assert_no_overlap(geom.tiles[i].rect, geom.tiles[j].rect, "touch_tiles");
                }
            }
        }
    }

    #[test]
    fn preview_painters_guard_nan_and_non_positive_scales_and_rects() {
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
        assert_eq!(sanitize_scale(f32::NEG_INFINITY), 1.0);
        assert_eq!(sanitize_scale(0.0), 1.0);
        assert_eq!(sanitize_scale(-2.0), 1.0);
        assert_eq!(sanitize_scale(1.5), 1.5);

        let valid_rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 300.0));
        for bad_scale in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            let r = compute_radial_menu_preview_geometry(valid_rect, 8, Some(2), bad_scale)
                .expect("bad scale falls back cleanly for radial");
            assert!(r.outer_radius.is_finite() && r.outer_radius > 0.0);
            let t = compute_touch_menu_preview_geometry(valid_rect, 3, 9, Some(4), bad_scale)
                .expect("bad scale falls back cleanly for touch");
            assert_eq!(t.tiles.len(), 9);
            assert!(t.tiles.iter().all(|tile| tile.rect.width().is_finite() && tile.rect.height().is_finite()));
        }

        let nan_rect = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(200.0, 200.0));
        let zero_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0));
        assert!(compute_radial_menu_preview_geometry(nan_rect, 8, Some(0), 1.0).is_none());
        assert!(compute_radial_menu_preview_geometry(zero_rect, 8, Some(0), 1.0).is_none());
        assert!(compute_touch_menu_preview_geometry(nan_rect, 2, 4, Some(0), 1.0).is_none());
        assert!(compute_touch_menu_preview_geometry(zero_rect, 2, 4, Some(0), 1.0).is_none());
    }

    #[test]
    fn controller_layout_scales_cleanly_at_150_percent_dpi() {
        let vp_150 = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let layout_100 = compute_controller_layout(vp_150, 1.0);
        let layout_150 = compute_controller_layout(vp_150, 1.5);

        assert!(layout_150.header.height() > layout_100.header.height());
        assert!(layout_150.action_set_bar.height() > layout_100.action_set_bar.height());
        assert!(layout_150.section_rail.width() >= layout_100.section_rail.width());
        assert!(layout_150.binding_row_height >= RAIL_ROW_MIN_HEIGHT);
        assert_no_overlap(layout_150.header, layout_150.action_set_bar, "150% header vs bar");
        assert_no_overlap(layout_150.section_rail, layout_150.binding_pane, "150% rail vs pane");

        let rail_items = compute_section_rail_rects(
            layout_150.section_rail,
            ControllerBindingSection::Buttons,
            Some(ControllerBindingSection::Gyro),
            1.5,
        );
        assert_eq!(rail_items.len(), ControllerBindingSection::ALL.len());
        for (_, r) in rail_items {
            assert!(r.height() >= RAIL_ROW_MIN_HEIGHT);
        }
    }

    #[test]
    fn m48a_controller_focus_projection_does_not_linger_on_a_prior_control() {
        use ControllerHeaderAction::{BrowseTemplates, EditLayout};
        use ControllerBindingSection::{Buttons, Dpad};
        let spec = ControllerLayoutSummarySpec {
            game_title: "Synthetic title".into(),
            active_template_name: "Synthetic template".into(),
            target_device_label: "Synthetic controller".into(),
            steam_input_enabled: true,
            gyro_supported: true,
            action_set_names: vec!["Default".into()],
            active_action_set: 0,
            binding_rows: Vec::new(),
        };
        crate::builtin::with_language(Lang::French, || {
            for (scale, dpr) in [(1.0, 1.0), (1.42, 1.42), (1.5, 1.42)] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1152.0, 832.0));
                let viewport = Rect::from_min_size(pos2(21.0, 34.0), vec2(1000.0, 480.0 * scale));
                let layout = compute_controller_layout(viewport, scale);
                let rail = compute_section_rail_rects(layout.section_rail, Buttons, None, scale);
                let dpad = rail.iter().find(|(s, _)| *s == Dpad).unwrap().1;
                let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(viewport.right() - 24.0, screen.bottom()));
                // Only the caller owns the transitions. These are real paints of
                // the focus arguments emitted by that caller, not fabricated input.
                for (header, section, expected) in [
                    (Some(BrowseTemplates), None, Some(layout.header_browse_button)),
                    (None, None, None),
                    (Some(BrowseTemplates), None, Some(layout.header_browse_button)),
                    (None, Some(Dpad), Some(dpad)),
                    (Some(EditLayout), None, Some(layout.header_edit_button)),
                ] {
                    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                    input.viewports.get_mut(&input.viewport_id).unwrap().native_pixels_per_point = Some(dpr);
                    let mut frame = ctx.run_ui(input, |ui| {
                        let painter = ui.painter().with_clip_rect(clip);
                        paint_controller_header(&painter, &layout, &spec, header, Lang::French, scale);
                        paint_controller_section_rail(&painter, layout.section_rail, Buttons, section, Lang::French, scale);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut frame);
                    let mut focus = Vec::new();
                    for clipped in &frame.shapes {
                        if let egui::Shape::Rect(rect) = &clipped.shape
                            && rect.fill == SP_FOCUS_FILL
                        {
                            assert!(clip.contains_rect(clipped.clip_rect), "parent clip was lost");
                            assert!(clipped.clip_rect.intersect(rect.rect).is_positive());
                            focus.push(rect.rect);
                        }
                    }
                    assert_eq!(focus, expected.into_iter().collect::<Vec<_>>(),
                        "painted focus differs from the current registered header or rail face");
                }
            }
        });
    }

    #[test]
    fn m50p_compact_rail_shared_map_and_fresh_touch_after_controller_navigation() {
        use crate::bigpicture::focus::{Dir, Focus, Place};
        use egui::{Event, Id, Modifiers, PointerButton, RawInput, TouchDeviceId, TouchId, TouchPhase};
        use ControllerBindingSection::*;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        // The actual compact caller's four-row minimum at 75% gives a
        // 270pt rail, overflowing seven 44pt controls plus gaps and padding.
        let scale = 0.75;
        let panel = Rect::from_min_size(pos2(20.0, 30.0), vec2(760.0, 360.0));
        let rail = compute_controller_layout(panel, scale).section_rail;
        let id = |section: ControllerBindingSection| Id::unique(("m50p-compact", section.index()));
        let key = Id::unique("m50p-rail-visit");
        let mut focus = Focus::default();
        focus.current = Some(id(Buttons));

        let mut live = None;
        for frame in 0..7 {
            let dir = (frame > 0 && frame < 6).then_some(Dir::Down);
            let mut selected = None;
            let mut registered = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.0 + frame as f64 * 0.1), ..Default::default()
            }, |ui| {
                focus.begin(ui, dir, false);
                selected = controller_section_rail_interactive(
                    ui, &mut focus, rail, Buttons, key, id, true, Lang::English, scale,
                );
                registered = focus.focused().map(|(rect, place)| {
                    assert_eq!(place, Place::Page);
                    rect
                });
            });
            textures.finish(&mut out);
            assert_eq!(selected, None);
            let current = out.shapes.iter().find_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill == SP_FOCUS_FILL => Some((r.rect, s.clip_rect)),
                _ => None,
            }).expect("actual focused rail face");
            assert_eq!(Some(current.0), registered, "paint and registered controller target must use one map");
            assert_eq!(current.1, rail.intersect(screen));
            if frame >= 5 {
                assert_eq!(focus.current, Some(id(Gyro)));
                assert!(rail.contains_rect(current.0));
                let hit = ctx.read_response(id(Gyro)).expect("actual Gyro response");
                assert_eq!(hit.interact_rect, current.0);
                live = Some(current.0.center());
            }
        }

        let target = live.unwrap();
        let pointer = |pressed| Event::PointerButton { pos: target, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let touch = |phase| Event::Touch { device_id: TouchDeviceId(7), id: TouchId(1),
            phase, pos: target, force: None };
        // A fresh touch after the controller move uses the same revealed map.
        // The hover/press does not re-anchor the rail beneath the contact.
        for (frame, events, expected) in [
            (7, vec![touch(TouchPhase::Start), Event::PointerMoved(target), pointer(true)], None),
            (8, vec![touch(TouchPhase::End), pointer(false)], Some(Gyro)),
        ] {
            let mut chosen = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(1.0 + frame as f64 * 0.1), events,
                ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                chosen = controller_section_rail_interactive(
                    ui, &mut focus, rail, Buttons, key, id, true, Lang::English, scale,
                );
            });
            textures.finish(&mut out);
            assert_eq!(chosen, expected);
        }
    }

    #[test]
    fn m50p_compact_hover_stays_on_the_shared_map_and_hidden_rows_have_no_pointer_hit() {
        use crate::bigpicture::focus::Focus;
        use egui::{Event, Id, Modifiers, PointerButton, RawInput};
        use ControllerBindingSection::*;

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rail = compute_controller_layout(
            Rect::from_min_size(pos2(20.0, 30.0), vec2(760.0, 360.0)), 0.75,
        ).section_rail;
        let id = |section: ControllerBindingSection| Id::unique(("m50p-pointer", section.index()));
        let key = Id::unique("m50p-pointer-visit");
        let items = compute_section_rail_rects(rail, Buttons, Some(Gyro), 0.75);
        let j = items[Joysticks.index()].1;
        let target = j.center();
        let pointer = |pressed| Event::PointerButton { pos: target, button: PointerButton::Primary,
            pressed, modifiers: Modifiers::NONE };
        let mut focus = Focus::default();
        focus.current = Some(id(Gyro));
        let mut active = Buttons;

        for (time, events, expected) in [
            (1.0, vec![Event::PointerMoved(pos2(8.0, 8.0))], None),
            (2.0, vec![Event::PointerMoved(target)], None),
            (2.1, vec![pointer(true)], None),
            (2.2, vec![pointer(false)], Some(Joysticks)),
        ] {
            let mut chosen = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(time), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                chosen = controller_section_rail_interactive(
                    ui, &mut focus, rail, active, key, id, true, Lang::English, 0.75,
                );
            });
            textures.finish(&mut out);
            assert_eq!(chosen, expected);
            assert!(ctx.read_response(id(Buttons)).is_none(),
                "fully clipped retired row is not a touch target");
            assert_eq!(ctx.read_response(id(Joysticks)).unwrap().interact_rect, j,
                "hover/down/up cannot move the registered row underneath the contact");
            if time >= 2.0 {
                let focused = out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == SP_FOCUS_FILL => Some(r.rect),
                    _ => None,
                });
                assert_eq!(focused, Some(j), "the newly hovered white face cannot re-scroll in this pass");
                assert_eq!(focus.current, Some(id(Joysticks)));
            }
            if let Some(section) = chosen { active = section; }
        }
        assert_eq!(active, Joysticks);
        // A held/covered owner's confirm cannot claim an action with ready=false.
        // The following independent neutral and fresh confirm can reach the row.
        for (time, ready, press, expected) in [
            (2.3, false, true, None), (2.4, true, false, None),
            (2.5, true, true, Some(Joysticks)),
        ] {
            let mut chosen = None;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                focus.begin(ui, None, press);
                chosen = controller_section_rail_interactive(
                    ui, &mut focus, rail, active, key, id, ready, Lang::English, 0.75,
                );
            });
            textures.finish(&mut out);
            assert_eq!(chosen, expected);
        }
    }

}
