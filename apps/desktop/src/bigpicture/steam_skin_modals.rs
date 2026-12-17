//! Stage-3 Steam Game Mode skin styling & layout helpers for:
//! - SteamOS Confirmation & Power Modals (dimmed `#060a0e` 72% scrim backdrop,
//!   `#23262e` card surface, `1px` `#3d4450` border, `8px` radius, full-width
//!   vertical button stack with default-Cancel safety invariant, `#ffffff`/`#0e141b`
//!   white-inverted focused pill, `#1a9fff` accent, and `#d94126` destructive/warning
//!   indicators).
//! - SteamOS OSK Keyboard Palette (`OskSteamPalette`: `#23262e` deck, `#0e141b`
//!   keycaps, `#ffffff`/`#0e141b` focused keycap, `#1a9fff` action key, `#3d4450`
//!   modifier keys, and `#0e141b`/`#1a9fff` Pinyin candidate strip).
//! - Steam Deck Toast Notification Styling (`SteamToastStyle`: bottom-right
//!   slide-in `#23262e` card with `#1a9fff` standard / `#ffc53d` achievement
//!   left accent bar, `#3d4450` border, and strict `.interactable(false)` invariant).

#![allow(dead_code)]

use egui::text::LayoutJob;
use egui::{
    Align2, Area, Color32, Context, CornerRadius, FontId, Id, Order, Painter, Rect, Sense, Stroke,
    StrokeKind, pos2, vec2,
};

/// Reference height (Steam Deck native 1280x800) used to derive UI scale.
const REFERENCE_HEIGHT: f32 = 800.0;

/// Compute a clamped Steam Game Mode scale factor for a given screen rect.
/// - `1280x800` (Steam Deck native) -> `1.0`
/// - `1920x1080` (1080p TV / desktop) -> `1.35`
/// - Non-finite or non-positive heights safely fall back to `1.0`.
pub(crate) fn ui_scale(screen: Rect) -> f32 {
    let h = screen.height();
    if h.is_finite() && h > 0.0 {
        (h / REFERENCE_HEIGHT).clamp(0.75, 1.5)
    } else {
        1.0
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
}

fn corner_radius(r: f32) -> CornerRadius {
    let clamped = if r.is_finite() { r.clamp(0.0, 255.0).round() as u8 } else { 0 };
    CornerRadius::same(clamped)
}

fn ease_out_cubic(t: f32) -> f32 {
    let clamped = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    1.0 - (1.0 - clamped).powi(3)
}

/// Paint a single-line truncated label inside `max_width`.
fn paint_single_line(
    painter: &Painter,
    pos: egui::Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> Rect {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let rect = align.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

/// Paint wrapped text bounded to `max_rows` lines inside `max_width`.
fn paint_wrapped(
    painter: &Painter,
    pos: egui::Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    max_rows: usize,
) -> Rect {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
    job.wrap.max_rows = max_rows.max(1);
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let rect = Rect::from_min_size(pos, galley.size());
    painter.galley(pos, galley, color);
    rect
}

/// WCAG 2.1 relative luminance for an opaque sRGB `Color32`.
pub(crate) fn relative_luminance(color: Color32) -> f32 {
    fn channel(c: u8) -> f32 {
        let s = c as f32 / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// WCAG 2.1 contrast ratio (`1.0..=21.0`) between two opaque colors.
pub(crate) fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

// ============================================================================
// 1. SteamOS Confirmation & Power Modal
// ============================================================================

/// Visual palette for SteamOS Game Mode confirmation and power modals.
/// Calibrated to verified `sp.css` neutral-grey tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteamModalPalette {
    /// Dimmed full-screen scrim (`#060a0e` @ 72% alpha = `0xb8`).
    pub backdrop: Color32,
    /// Modal card surface (`#23262e`, `--color-greyneutral-6`).
    pub card_surface: Color32,
    /// Hairline border around the modal card (`#3d4450`, `--color-greyneutral-8`).
    pub card_border: Color32,
    /// Crisp modal header title color (`#ffffff`).
    pub header_text: Color32,
    /// Descriptive modal body copy color (`#b8bcbf`, `--color-greyneutral-12`).
    pub body_text: Color32,
    /// Standard unfocused button surface (`#2d323d`, `--color-greyneutral-7`).
    pub button_fill: Color32,
    /// Standard unfocused button label color (`#ffffff`).
    pub button_text: Color32,
    /// White-inverted focused button pill (`#ffffff`).
    pub button_focused_fill: Color32,
    /// Dark label on white-inverted focused pill (`#0e141b`, `--color-greyneutral-2`).
    pub button_focused_text: Color32,
    /// Primary Steam accent blue (`#1a9fff`, `--color-blue-8`).
    pub accent_blue: Color32,
    /// Destructive action / download-warning accent (`#d94126`).
    pub destructive_accent: Color32,
    /// Recessed control / warning banner well (`#1d1f23`, `--color-greyneutral-5`).
    pub warning_surface: Color32,
    /// Disabled button fill (`#1d1f23`, `--color-greyneutral-5`).
    pub disabled_fill: Color32,
    /// Disabled button text (`#67707b`, `--color-greyneutral-10`).
    pub disabled_text: Color32,
}

impl SteamModalPalette {
    pub(crate) fn steam_deck() -> Self {
        Self {
            backdrop: Color32::from_rgba_unmultiplied(0x06, 0x0a, 0x0e, 0xb8),
            card_surface: Color32::from_rgb(0x23, 0x26, 0x2e),
            card_border: Color32::from_rgb(0x3d, 0x44, 0x50),
            header_text: Color32::from_rgb(0xff, 0xff, 0xff),
            body_text: Color32::from_rgb(0xb8, 0xbc, 0xbf),
            button_fill: Color32::from_rgb(0x2d, 0x32, 0x3d),
            button_text: Color32::from_rgb(0xff, 0xff, 0xff),
            button_focused_fill: Color32::from_rgb(0xff, 0xff, 0xff),
            button_focused_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
            accent_blue: Color32::from_rgb(0x1a, 0x9f, 0xff),
            destructive_accent: Color32::from_rgb(0xd9, 0x41, 0x26),
            warning_surface: Color32::from_rgb(0x1d, 0x1f, 0x23),
            disabled_fill: Color32::from_rgb(0x1d, 0x1f, 0x23),
            disabled_text: Color32::from_rgb(0x67, 0x70, 0x7b),
        }
    }

    /// Resolve `(fill, text)` colors for a modal button given its role & state.
    pub(crate) const fn button_colors(
        &self,
        _role: ModalButtonRole,
        focused: bool,
        enabled: bool,
    ) -> (Color32, Color32) {
        if !enabled {
            return (self.disabled_fill, self.disabled_text);
        }
        if focused {
            (self.button_focused_fill, self.button_focused_text)
        } else {
            (self.button_fill, self.button_text)
        }
    }
}

impl Default for SteamModalPalette {
    fn default() -> Self {
        Self::steam_deck()
    }
}

/// Steam Deck Power Menu actions in canonical top-to-bottom order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerMenuAction {
    Sleep,
    SwitchToDesktop,
    Restart,
    Shutdown,
    SignOut,
    Cancel,
}

impl PowerMenuAction {
    /// Canonical Steam Deck Power Menu stack order.
    pub(crate) const ALL: [Self; 6] = [
        Self::Sleep,
        Self::SwitchToDesktop,
        Self::Restart,
        Self::Shutdown,
        Self::SignOut,
        Self::Cancel,
    ];

    /// Localized Steam Deck Power Menu label.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Sleep => "睡眠",
            Self::SwitchToDesktop => "切换至桌面",
            Self::Restart => "重新启动",
            Self::Shutdown => "关机",
            Self::SignOut => "退出账户",
            Self::Cancel => "取消",
        }
    }

    /// Whether the action interrupts or tears down the active session/system.
    pub(crate) const fn is_destructive(self) -> bool {
        matches!(self, Self::Restart | Self::Shutdown | Self::SignOut)
    }

    /// Whether this action is the safe Cancel dismissal choice.
    pub(crate) const fn is_cancel(self) -> bool {
        matches!(self, Self::Cancel)
    }

    /// Default safe focus index for the Power Menu (always `Cancel`).
    pub(crate) const fn default_focus_index() -> usize {
        Self::ALL.len() - 1
    }
}

/// Semantic role of a modal button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModalButtonRole {
    Normal,
    Destructive,
    Cancel,
}

/// Single button entry in a SteamOS modal's vertical stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModalButton {
    pub label: String,
    pub role: ModalButtonRole,
    pub enabled: bool,
}

impl ModalButton {
    pub(crate) fn new(label: impl Into<String>, role: ModalButtonRole) -> Self {
        Self {
            label: label.into(),
            role,
            enabled: true,
        }
    }

    pub(crate) fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }
}

/// Specification for a SteamOS confirmation or power modal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SteamModalSpec {
    pub title: String,
    pub body: String,
    pub buttons: Vec<ModalButton>,
}

impl SteamModalSpec {
    /// Build the canonical Steam Deck Power Menu modal:
    /// `睡眠 / 切换至桌面 / 重新启动 / 关机 / 退出账户 / 取消`.
    pub(crate) fn power_menu() -> Self {
        let buttons = PowerMenuAction::ALL
            .iter()
            .map(|&action| {
                let role = if action.is_cancel() {
                    ModalButtonRole::Cancel
                } else if action.is_destructive() {
                    ModalButtonRole::Destructive
                } else {
                    ModalButtonRole::Normal
                };
                ModalButton::new(action.label(), role)
            })
            .collect();
        Self {
            title: "电源".to_owned(),
            body: "选择电源选项或按 B 取消。".to_owned(),
            buttons,
        }
    }

    /// Build a standard two-button SteamOS confirmation modal (`[confirm, 取消]`).
    pub(crate) fn confirmation(
        title: impl Into<String>,
        body: impl Into<String>,
        confirm_label: impl Into<String>,
        destructive: bool,
    ) -> Self {
        let confirm_role = if destructive {
            ModalButtonRole::Destructive
        } else {
            ModalButtonRole::Normal
        };
        Self {
            title: title.into(),
            body: body.into(),
            buttons: vec![
                ModalButton::new(confirm_label, confirm_role),
                ModalButton::new("取消", ModalButtonRole::Cancel),
            ],
        }
    }

    /// Default Cancel safety invariant:
    /// Always focus the enabled `Cancel` button by default so an accidental
    /// confirm press on open can never trigger a power or destructive action.
    pub(crate) fn default_focus_index(&self) -> usize {
        if let Some(idx) = self
            .buttons
            .iter()
            .rposition(|b| b.enabled && b.role == ModalButtonRole::Cancel)
        {
            return idx;
        }
        if let Some(idx) = self
            .buttons
            .iter()
            .position(|b| b.enabled && b.role != ModalButtonRole::Destructive)
        {
            return idx;
        }
        self.buttons.iter().position(|b| b.enabled).unwrap_or(0)
    }
}

/// Interactive focus state for a SteamOS modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteamModalState {
    pub focus_index: usize,
}

impl SteamModalState {
    /// Initialize modal focus using the default-Cancel safety invariant.
    pub(crate) fn for_spec(spec: &SteamModalSpec) -> Self {
        Self {
            focus_index: spec.default_focus_index(),
        }
    }

    /// Move focus upward to the previous enabled button (clamped at top).
    pub(crate) fn move_up(&mut self, spec: &SteamModalSpec) {
        if self.focus_index == 0 || spec.buttons.is_empty() {
            return;
        }
        let start = self.focus_index.min(spec.buttons.len());
        if let Some(prev) = (0..start).rev().find(|&i| spec.buttons[i].enabled) {
            self.focus_index = prev;
        }
    }

    /// Move focus downward to the next enabled button (clamped at bottom).
    pub(crate) fn move_down(&mut self, spec: &SteamModalSpec) {
        if spec.buttons.is_empty() {
            return;
        }
        let start = self.focus_index.saturating_add(1);
        if let Some(next) = (start..spec.buttons.len()).find(|&i| spec.buttons[i].enabled) {
            self.focus_index = next;
        }
    }

    /// Currently focused button, if any.
    pub(crate) fn focused_button<'a>(&self, spec: &'a SteamModalSpec) -> Option<&'a ModalButton> {
        spec.buttons.get(self.focus_index)
    }

    /// Whether focus currently rests on a `Cancel` button.
    pub(crate) fn is_cancel_focused(&self, spec: &SteamModalSpec) -> bool {
        self.focused_button(spec)
            .is_some_and(|b| b.role == ModalButtonRole::Cancel)
    }
}

/// Computed screen geometry for a SteamOS modal dialog.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ModalLayout {
    pub backdrop_rect: Rect,
    pub card_rect: Rect,
    pub header_rect: Rect,
    pub body_rect: Option<Rect>,
    pub button_rects: Vec<Rect>,
    pub card_radius: f32,
    pub button_radius: f32,
    pub scale: f32,
}

/// Compute centered modal card and full-width vertical button stack geometry.
pub(crate) fn compute_modal_layout(screen: Rect, spec: &SteamModalSpec) -> ModalLayout {
    let safe_screen = if rect_is_finite(screen) { screen } else { Rect::ZERO };
    let s = ui_scale(safe_screen);
    let margin = 24.0 * s;
    let pad_x = 24.0 * s;
    let pad_y = 24.0 * s;
    let header_h = 30.0 * s;
    let has_body = !spec.body.trim().is_empty();
    let body_gap = if has_body { 8.0 * s } else { 0.0 };
    let body_h = if has_body { 40.0 * s } else { 0.0 };
    let stack_gap = 16.0 * s;
    let btn_h = 46.0 * s;
    let btn_gap = 8.0 * s;

    let n = spec.buttons.len();
    let buttons_total_h = if n == 0 {
        0.0
    } else {
        (n as f32) * btn_h + ((n - 1) as f32) * btn_gap
    };

    let max_card_w = (safe_screen.width() - margin * 2.0).max(240.0);
    let card_w = (460.0 * s).min(max_card_w);
    let natural_h = pad_y * 2.0 + header_h + body_gap + body_h + stack_gap + buttons_total_h;
    let max_card_h = (safe_screen.height() - margin * 2.0).max(160.0);
    let card_h = natural_h.min(max_card_h);

    let card_rect = Rect::from_center_size(safe_screen.center(), vec2(card_w, card_h));
    let inner_left = card_rect.left() + pad_x;
    let inner_w = (card_rect.width() - pad_x * 2.0).max(1.0);

    let header_rect = Rect::from_min_size(pos2(inner_left, card_rect.top() + pad_y), vec2(inner_w, header_h));

    let body_rect = if has_body {
        Some(Rect::from_min_size(
            pos2(inner_left, header_rect.bottom() + body_gap),
            vec2(inner_w, body_h),
        ))
    } else {
        None
    };

    let stack_top = body_rect.map_or(header_rect.bottom(), |r| r.bottom()) + stack_gap;
    let available_stack_h = (card_rect.bottom() - pad_y - stack_top).max(0.0);
    let effective_btn_h = if n > 0 && buttons_total_h > available_stack_h && available_stack_h > 0.0 {
        ((available_stack_h - ((n - 1) as f32) * btn_gap) / (n as f32)).max(24.0)
    } else {
        btn_h
    };

    let mut button_rects = Vec::with_capacity(n);
    for i in 0..n {
        let y = stack_top + (i as f32) * (effective_btn_h + btn_gap);
        button_rects.push(Rect::from_min_size(pos2(inner_left, y), vec2(inner_w, effective_btn_h)));
    }

    ModalLayout {
        backdrop_rect: safe_screen,
        card_rect,
        header_rect,
        body_rect,
        button_rects,
        card_radius: 8.0 * s,
        button_radius: 4.0 * s,
        scale: s,
    }
}

/// Paint a centered `#23262e` SteamOS modal shell (`8px` radius, `1px` `#3d4450`
/// border) over the dimmed `#060a0e` 72% scrim scaled by `extent` (`0.0..=1.0`).
pub(crate) fn paint_modal_shell(
    painter: &Painter,
    screen: Rect,
    card_rect: Rect,
    scale: f32,
    extent: f32,
    palette: &SteamModalPalette,
) {
    if !rect_is_finite(screen) || !rect_is_finite(card_rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let ext = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    let scrim = palette.backdrop.gamma_multiply(ext);
    painter.rect_filled(screen, CornerRadius::ZERO, scrim);
    let card_r = corner_radius(8.0 * s);
    painter.rect_filled(card_rect, card_r, palette.card_surface);
    painter.rect_stroke(
        card_rect,
        card_r,
        Stroke::new(1.0 * s, palette.card_border),
        StrokeKind::Inside,
    );
}

/// Paint a download-aware warning banner inside a SteamOS modal card.
/// Returns the bounding rect occupied by the banner.
pub(crate) fn paint_download_warning_banner(
    painter: &Painter,
    rect: Rect,
    text: &str,
    scale: f32,
    palette: &SteamModalPalette,
) -> Rect {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return rect;
    }
    let s = sanitize_scale(scale);
    let r = corner_radius(4.0 * s);
    painter.rect_filled(rect, r, palette.warning_surface);
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0 * s, palette.destructive_accent.gamma_multiply(0.65)),
        StrokeKind::Inside,
    );
    let bar = Rect::from_min_max(
        rect.min,
        pos2(rect.left() + 3.0 * s, rect.bottom()),
    );
    painter.rect_filled(bar, corner_radius(2.0 * s), palette.destructive_accent);
    let pad_x = 12.0 * s;
    let pad_y = 8.0 * s;
    let _ = paint_wrapped(
        painter,
        pos2(rect.left() + pad_x, rect.top() + pad_y),
        text,
        FontId::proportional(14.0 * s),
        palette.header_text,
        (rect.width() - pad_x * 2.0).max(20.0),
        3,
    );
    rect
}

/// Paint a SteamOS confirmation or power modal onto `painter`.
pub(crate) fn paint_steam_modal(
    painter: &Painter,
    screen: Rect,
    spec: &SteamModalSpec,
    focus_index: usize,
    palette: &SteamModalPalette,
) -> ModalLayout {
    let layout = compute_modal_layout(screen, spec);
    let s = layout.scale;

    // 1. Dimmed #060a0e 72% scrim backdrop + #23262e card surface + #3d4450 border.
    paint_modal_shell(painter, layout.backdrop_rect, layout.card_rect, s, 1.0, palette);

    // 3. Crisp header & descriptive body.
    paint_single_line(
        painter,
        pos2(layout.header_rect.left(), layout.header_rect.center().y),
        Align2::LEFT_CENTER,
        &spec.title,
        FontId::proportional(22.0 * s),
        palette.header_text,
        layout.header_rect.width(),
    );

    if let Some(body_rect) = layout.body_rect {
        paint_wrapped(
            painter,
            body_rect.min,
            &spec.body,
            FontId::proportional(14.5 * s),
            palette.body_text,
            body_rect.width(),
            2,
        );
    }

    // 3b. Subtle sp.css hairline separating header/body copy from the action stack.
    if let Some(first_btn) = layout.button_rects.first() {
        let header_block_bottom = layout.body_rect.map_or(layout.header_rect.bottom(), |r| r.bottom());
        let sep_y = (header_block_bottom + first_btn.top()) * 0.5;
        painter.line_segment(
            [pos2(layout.header_rect.left(), sep_y), pos2(layout.header_rect.right(), sep_y)],
            Stroke::new(1.0 * s, palette.card_border),
        );
    }

    // 4. Full-width vertical button stack with white-inverted focused pill.
    let pill_r = corner_radius(layout.button_radius);
    for (i, (button, &rect)) in spec.buttons.iter().zip(layout.button_rects.iter()).enumerate() {
        let focused = i == focus_index && button.enabled;
        let (fill, fg) = palette.button_colors(button.role, focused, button.enabled);
        painter.rect_filled(rect, pill_r, fill);
        if !focused {
            painter.rect_stroke(
                rect,
                pill_r,
                Stroke::new(1.0 * s, palette.card_border),
                StrokeKind::Inside,
            );
        }

        // Destructive indicator remains legible in both unfocused and focused states.
        if button.role == ModalButtonRole::Destructive && button.enabled {
            let dot_r = 3.5 * s;
            painter.circle_filled(
                pos2(rect.left() + 18.0 * s, rect.center().y),
                dot_r,
                palette.destructive_accent,
            );
        }

        paint_single_line(
            painter,
            rect.center(),
            Align2::CENTER_CENTER,
            &button.label,
            FontId::proportional(16.5 * s),
            fg,
            (rect.width() - 32.0 * s).max(1.0),
        );
    }

    layout
}

// ============================================================================
// 2. SteamOS OSK Keyboard Palette
// ============================================================================

/// Visual keycap category on the SteamOS on-screen keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OskKeyRole {
    /// Standard alphanumeric or punctuation key (`#2d323e`).
    Standard,
    /// Modifier or navigation key such as Shift, Caps, Sym, Backspace (`#3d4450`).
    Modifier,
    /// Primary Enter / Done action key (`#1a9fff`).
    Action,
}

/// SteamOS / Steam Deck Game Mode on-screen keyboard color palette.
/// Calibrated to `virtualkeyboard.css` & `sp.css` neutral-grey tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OskSteamPalette {
    /// Keyboard deck backdrop (`#23262e`, `--color-greyneutral-6`).
    pub deck_bg: Color32,
    /// Hairline top separator above the keyboard deck (`#3d4450`, `--color-greyneutral-8`).
    pub deck_border: Color32,
    /// Standard keycap fill (`#0e141b`, `--color-greyneutral-2`).
    pub keycap_bg: Color32,
    /// Standard keycap glyph (`#ffffff`).
    pub keycap_text: Color32,
    /// Focused keycap fill (`#ffffff`).
    pub keycap_focused_bg: Color32,
    /// Focused keycap dark glyph (`#0e141b`).
    pub keycap_focused_text: Color32,
    /// Enter / Done action key fill (`#1a9fff`).
    pub action_key_bg: Color32,
    /// Enter / Done action key glyph (`#0e141b` for WCAG AA+ contrast on `#1a9fff`).
    pub action_key_text: Color32,
    /// Modifier key fill (`#3d4450`, `--color-greyneutral-8`).
    pub modifier_key_bg: Color32,
    /// Modifier key glyph (`#ffffff`).
    pub modifier_key_text: Color32,
    /// Pinyin candidate strip surface (`#0e141b`, `--color-greyneutral-2`).
    pub pinyin_strip_bg: Color32,
    /// Unfocused Pinyin candidate glyph (`#b8bcbf`, `--color-greyneutral-12`).
    pub pinyin_candidate_text: Color32,
    /// Active Pinyin candidate pill (`#1a9fff`).
    pub pinyin_active_bg: Color32,
    /// Active Pinyin candidate text (`#0e141b` for WCAG AA+ contrast on `#1a9fff`).
    pub pinyin_active_text: Color32,
}

impl OskSteamPalette {
    pub(crate) fn steam_deck() -> Self {
        Self {
            deck_bg: Color32::from_rgb(0x23, 0x26, 0x2e),
            deck_border: Color32::from_rgb(0x3d, 0x44, 0x50),
            keycap_bg: Color32::from_rgb(0x0e, 0x14, 0x1b),
            keycap_text: Color32::from_rgb(0xff, 0xff, 0xff),
            keycap_focused_bg: Color32::from_rgb(0xff, 0xff, 0xff),
            keycap_focused_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
            action_key_bg: Color32::from_rgb(0x1a, 0x9f, 0xff),
            action_key_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
            modifier_key_bg: Color32::from_rgb(0x3d, 0x44, 0x50),
            modifier_key_text: Color32::from_rgb(0xff, 0xff, 0xff),
            pinyin_strip_bg: Color32::from_rgb(0x0e, 0x14, 0x1b),
            pinyin_candidate_text: Color32::from_rgb(0xb8, 0xbc, 0xbf),
            pinyin_active_bg: Color32::from_rgb(0x1a, 0x9f, 0xff),
            pinyin_active_text: Color32::from_rgb(0x0e, 0x14, 0x1b),
        }
    }

    /// Resolve `(background, glyph)` colors for an OSK keycap.
    pub(crate) const fn keycap_colors(&self, role: OskKeyRole, focused: bool) -> (Color32, Color32) {
        if focused {
            return (self.keycap_focused_bg, self.keycap_focused_text);
        }
        match role {
            OskKeyRole::Standard => (self.keycap_bg, self.keycap_text),
            OskKeyRole::Modifier => (self.modifier_key_bg, self.modifier_key_text),
            OskKeyRole::Action => (self.action_key_bg, self.action_key_text),
        }
    }

    /// Resolve `(background, text)` colors for a Pinyin candidate chip.
    pub(crate) const fn candidate_colors(&self, active: bool) -> (Color32, Color32) {
        if active {
            (self.pinyin_active_bg, self.pinyin_active_text)
        } else {
            (self.pinyin_strip_bg, self.pinyin_candidate_text)
        }
    }
}

impl Default for OskSteamPalette {
    fn default() -> Self {
        Self::steam_deck()
    }
}

/// Paint a single SteamOS-styled OSK keycap.
pub(crate) fn paint_osk_keycap(
    painter: &Painter,
    rect: Rect,
    label: &str,
    role: OskKeyRole,
    focused: bool,
    scale: f32,
    palette: &OskSteamPalette,
) {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let s = sanitize_scale(scale);
    let (bg, fg) = palette.keycap_colors(role, focused);
    let r = corner_radius(6.0 * s);
    painter.rect_filled(rect, r, bg);
    if !focused && role != OskKeyRole::Action {
        painter.rect_stroke(rect, r, Stroke::new(1.0 * s, palette.deck_border), StrokeKind::Inside);
    }
    paint_single_line(
        painter,
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(17.0 * s),
        fg,
        (rect.width() - 8.0 * s).max(1.0),
    );
}

/// Paint the `#0e141b` Pinyin candidate strip with `#1a9fff` active candidate pill.
pub(crate) fn paint_osk_pinyin_strip(
    painter: &Painter,
    rect: Rect,
    preedit: &str,
    candidates: &[&str],
    active_index: usize,
    scale: f32,
    palette: &OskSteamPalette,
) {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let s = sanitize_scale(scale);
    painter.rect_filled(rect, CornerRadius::ZERO, palette.pinyin_strip_bg);
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0 * s, palette.deck_border),
    );

    let pad_x = 12.0 * s;
    let mut cursor_x = rect.left() + pad_x;
    let center_y = rect.center().y;
    let font = FontId::proportional(15.5 * s);

    if !preedit.is_empty() {
        let preedit_rect = paint_single_line(
            painter,
            pos2(cursor_x, center_y),
            Align2::LEFT_CENTER,
            preedit,
            font.clone(),
            palette.pinyin_active_bg,
            (rect.width() * 0.25).max(40.0 * s),
        );
        cursor_x = preedit_rect.right() + 14.0 * s;
    }

    let chip_h = (rect.height() - 10.0 * s).max(20.0);
    let chip_r = corner_radius(chip_h * 0.5);
    let chip_pad = 12.0 * s;
    let chip_gap = 6.0 * s;

    for (i, candidate) in candidates.iter().enumerate() {
        let galley = painter.layout_no_wrap((*candidate).to_owned(), font.clone(), palette.pinyin_candidate_text);
        let chip_w = galley.size().x + chip_pad * 2.0;
        if cursor_x + chip_w > rect.right() - pad_x {
            break;
        }
        let chip_rect = Rect::from_center_size(pos2(cursor_x + chip_w * 0.5, center_y), vec2(chip_w, chip_h));
        let active = i == active_index;
        let (bg, fg) = palette.candidate_colors(active);
        if active {
            painter.rect_filled(chip_rect, chip_r, bg);
        }
        paint_single_line(
            painter,
            chip_rect.center(),
            Align2::CENTER_CENTER,
            candidate,
            font.clone(),
            fg,
            (chip_rect.width() - 8.0 * s).max(1.0),
        );
        cursor_x = chip_rect.right() + chip_gap;
    }
}

// ============================================================================
// 3. Steam Deck Toast Notification Styling
// ============================================================================

/// Semantic category for a Steam Deck toast notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    /// Standard notification (`#67c1f5` Steam blue left accent bar).
    Standard,
    /// Achievement unlock notification (`#f0c451` achievement gold left accent bar).
    Achievement,
}

/// Visual styling and interaction invariants for Steam Deck toast cards.
/// Calibrated to `sp.css` neutral-grey tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteamToastStyle {
    /// Toast card background (`#23262e`, `--color-greyneutral-6`).
    pub card_bg: Color32,
    /// Left accent bar for standard notifications (`#1a9fff`, `--color-blue-8`).
    pub accent_bar: Color32,
    /// Left accent bar for achievement unlocks (`#ffc53d`, `--color-amber-9`).
    pub achievement_accent_bar: Color32,
    /// Toast title text (`#ffffff`).
    pub title_text: Color32,
    /// Toast body text (`#b8bcbf`, `--color-greyneutral-12`).
    pub body_text: Color32,
    /// Subtle border for standard toasts (`#3d4450`, `--color-greyneutral-8`).
    pub border: Color32,
    /// Subtle border for achievement toasts.
    pub achievement_border: Color32,
    /// Invariant: toasts must never capture pointer or gamepad focus.
    pub interactable: bool,
}

impl SteamToastStyle {
    /// Hard-coded `.interactable(false)` invariant for Steam Deck toasts.
    pub(crate) const INTERACTABLE: bool = false;

    pub(crate) fn steam_deck() -> Self {
        Self {
            card_bg: Color32::from_rgb(0x23, 0x26, 0x2e),
            accent_bar: Color32::from_rgb(0x1a, 0x9f, 0xff),
            achievement_accent_bar: Color32::from_rgb(0xff, 0xc5, 0x3d),
            title_text: Color32::from_rgb(0xff, 0xff, 0xff),
            body_text: Color32::from_rgb(0xb8, 0xbc, 0xbf),
            border: Color32::from_rgb(0x3d, 0x44, 0x50),
            achievement_border: Color32::from_rgba_unmultiplied(0xff, 0xc5, 0x3d, 0x4d),
            interactable: Self::INTERACTABLE,
        }
    }

    pub(crate) const fn accent_color(&self, kind: ToastKind) -> Color32 {
        match kind {
            ToastKind::Standard => self.accent_bar,
            ToastKind::Achievement => self.achievement_accent_bar,
        }
    }

    pub(crate) const fn border_color(&self, kind: ToastKind) -> Color32 {
        match kind {
            ToastKind::Standard => self.border,
            ToastKind::Achievement => self.achievement_border,
        }
    }
}

impl Default for SteamToastStyle {
    fn default() -> Self {
        Self::steam_deck()
    }
}

/// Computed bottom-right slide-in geometry for a Steam Deck toast card.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToastLayout {
    pub card_rect: Rect,
    pub accent_bar_rect: Rect,
    pub text_rect: Rect,
    pub card_radius: f32,
    pub scale: f32,
}

/// Compute bottom-right slide-in toast geometry for `screen`.
///
/// - `stack_index`: `0` is the bottom-most toast; higher indices stack upward.
/// - `slide_progress`: `0.0` (off-screen right) to `1.0` (fully settled at bottom-right).
/// - `keyboard_inset`: vertical clearance in points above an open OSK.
pub(crate) fn compute_toast_layout(
    screen: Rect,
    stack_index: usize,
    slide_progress: f32,
    keyboard_inset: f32,
) -> ToastLayout {
    let safe_screen = if rect_is_finite(screen) { screen } else { Rect::ZERO };
    let s = ui_scale(safe_screen);
    let safe_inset = if keyboard_inset.is_finite() { keyboard_inset.max(0.0) } else { 0.0 };
    let margin_right = 20.0 * s;
    let margin_bottom = 24.0 * s + safe_inset;
    let stack_gap = 10.0 * s;

    let card_w = (340.0 * s).min((safe_screen.width() - margin_right * 2.0).max(200.0));
    let card_h = 76.0 * s;

    let eased = ease_out_cubic(slide_progress);
    let slide_offset = (1.0 - eased) * (card_w + margin_right);

    let resting_left = safe_screen.right() - margin_right - card_w;
    let card_left = resting_left + slide_offset;
    let card_bottom = safe_screen.bottom() - margin_bottom - (stack_index as f32) * (card_h + stack_gap);
    let card_top = card_bottom - card_h;

    let card_rect = Rect::from_min_size(pos2(card_left, card_top), vec2(card_w, card_h));

    let bar_w = 4.0 * s;
    let bar_inset_y = 6.0 * s;
    let accent_bar_rect = Rect::from_min_max(
        pos2(card_rect.left() + 2.0 * s, card_rect.top() + bar_inset_y),
        pos2(card_rect.left() + 2.0 * s + bar_w, card_rect.bottom() - bar_inset_y),
    );

    let text_left = accent_bar_rect.right() + 12.0 * s;
    let text_right = (card_rect.right() - 14.0 * s).max(text_left + 1.0);
    let text_rect = Rect::from_min_max(
        pos2(text_left, card_rect.top() + 12.0 * s),
        pos2(text_right, card_rect.bottom() - 12.0 * s),
    );

    ToastLayout {
        card_rect,
        accent_bar_rect,
        text_rect,
        card_radius: 8.0 * s,
        scale: s,
    }
}

/// Paint a Steam Deck toast card onto `painter`.
pub(crate) fn paint_steam_toast(
    painter: &Painter,
    layout: &ToastLayout,
    kind: ToastKind,
    title: &str,
    body: &str,
    style: &SteamToastStyle,
) {
    let s = layout.scale;
    let r = corner_radius(layout.card_radius);
    let accent = style.accent_color(kind);

    painter.rect_filled(layout.card_rect, r, style.card_bg);
    painter.rect_stroke(
        layout.card_rect,
        r,
        Stroke::new(1.0 * s, style.border_color(kind)),
        StrokeKind::Inside,
    );
    painter.rect_filled(layout.accent_bar_rect, corner_radius(2.0 * s), accent);

    let title_y = if body.is_empty() {
        layout.text_rect.center().y
    } else {
        layout.text_rect.top() + 11.0 * s
    };

    paint_single_line(
        painter,
        pos2(layout.text_rect.left(), title_y),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(15.0 * s),
        style.title_text,
        layout.text_rect.width(),
    );

    if !body.is_empty() {
        paint_single_line(
            painter,
            pos2(layout.text_rect.left(), layout.text_rect.bottom() - 10.0 * s),
            Align2::LEFT_CENTER,
            body,
            FontId::proportional(13.0 * s),
            style.body_text,
            layout.text_rect.width(),
        );
    }
}

/// Show a non-interactive Steam Deck toast notification in a foreground `egui::Area`.
///
/// Enforces the `.interactable(false)` invariant so notifications never intercept
/// gamepad or pointer input.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_steam_toast(
    ctx: &Context,
    id: Id,
    screen: Rect,
    stack_index: usize,
    slide_progress: f32,
    keyboard_inset: f32,
    kind: ToastKind,
    title: &str,
    body: &str,
    style: &SteamToastStyle,
) -> ToastLayout {
    let layout = compute_toast_layout(screen, stack_index, slide_progress, keyboard_inset);
    Area::new(id)
        .order(Order::Foreground)
        .interactable(SteamToastStyle::INTERACTABLE)
        .fixed_pos(layout.card_rect.min)
        .show(ctx, |ui| {
            let _ = ui.allocate_exact_size(layout.card_rect.size(), Sense::hover());
            paint_steam_toast(ui.painter(), &layout, kind, title, body, style);
        });
    layout
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn screen_1080p() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0))
    }

    fn screen_800p() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 800.0))
    }

    #[test]
    fn power_menu_has_exact_steam_deck_labels_and_defaults_to_cancel() {
        let spec = SteamModalSpec::power_menu();
        let labels: Vec<&str> = spec.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["睡眠", "切换至桌面", "重新启动", "关机", "退出账户", "取消"]
        );

        assert_eq!(PowerMenuAction::default_focus_index(), 5);
        assert_eq!(spec.default_focus_index(), 5);

        let state = SteamModalState::for_spec(&spec);
        assert_eq!(state.focus_index, 5);
        assert!(state.is_cancel_focused(&spec));
        assert_eq!(
            state.focused_button(&spec).map(|b| b.label.as_str()),
            Some("取消")
        );
    }

    #[test]
    fn destructive_confirmation_modal_defaults_to_cancel() {
        let spec = SteamModalSpec::confirmation(
            "确认关机",
            "正在运行的游戏将被关闭。",
            "关机",
            true,
        );
        assert_eq!(spec.buttons.len(), 2);
        assert_eq!(spec.buttons[0].role, ModalButtonRole::Destructive);
        assert_eq!(spec.buttons[1].role, ModalButtonRole::Cancel);

        // Must never default to index 0 (destructive).
        assert_eq!(spec.default_focus_index(), 1);
        let state = SteamModalState::for_spec(&spec);
        assert_eq!(state.focus_index, 1);
        assert!(state.is_cancel_focused(&spec));
    }

    #[test]
    fn modal_focus_navigation_moves_and_skips_disabled_buttons() {
        let mut spec = SteamModalSpec::power_menu();
        // Disable "退出账户" (index 4) to verify navigation skips disabled items.
        spec.buttons[4].enabled = false;

        let mut state = SteamModalState::for_spec(&spec);
        assert_eq!(state.focus_index, 5);

        // Moving down at bottom stays on Cancel.
        state.move_down(&spec);
        assert_eq!(state.focus_index, 5);

        // Moving up skips disabled index 4 and lands on "关机" (index 3).
        state.move_up(&spec);
        assert_eq!(state.focus_index, 3);
        assert!(!state.is_cancel_focused(&spec));

        // Moving down skips disabled index 4 and returns to Cancel (index 5).
        state.move_down(&spec);
        assert_eq!(state.focus_index, 5);
        assert!(state.is_cancel_focused(&spec));
    }

    #[test]
    fn modal_palette_matches_steamos_hex_spec() {
        let p = SteamModalPalette::steam_deck();
        assert_eq!(p.backdrop, Color32::from_rgba_unmultiplied(0x06, 0x0a, 0x0e, 0xb8));
        assert_eq!(p.backdrop.a(), 0xb8);
        assert_eq!(p.card_surface, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(p.card_border, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(p.button_focused_fill, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(p.button_focused_text, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.accent_blue, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(p.destructive_accent, Color32::from_rgb(0xd9, 0x41, 0x26));

        let (focused_bg, focused_fg) = p.button_colors(ModalButtonRole::Cancel, true, true);
        assert_eq!(focused_bg, Color32::WHITE);
        assert_eq!(focused_fg, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert!(contrast_ratio(focused_bg, focused_fg) >= 15.0);
    }

    #[test]
    fn osk_palette_matches_steamos_hex_spec() {
        let p = OskSteamPalette::steam_deck();
        assert_eq!(p.deck_bg, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(p.deck_border, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(p.keycap_bg, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.keycap_focused_bg, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(p.keycap_focused_text, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.action_key_bg, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(p.modifier_key_bg, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(p.pinyin_strip_bg, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(p.pinyin_active_bg, Color32::from_rgb(0x1a, 0x9f, 0xff));
    }

    #[test]
    fn osk_keycap_contrast_ratios_exceed_wcag_aa() {
        let p = OskSteamPalette::steam_deck();

        let (std_bg, std_fg) = p.keycap_colors(OskKeyRole::Standard, false);
        assert!(
            contrast_ratio(std_bg, std_fg) >= 10.0,
            "standard keycap contrast should exceed AAA: {}",
            contrast_ratio(std_bg, std_fg)
        );

        let (foc_bg, foc_fg) = p.keycap_colors(OskKeyRole::Standard, true);
        assert!(
            contrast_ratio(foc_bg, foc_fg) >= 15.0,
            "focused keycap contrast should exceed AAA: {}",
            contrast_ratio(foc_bg, foc_fg)
        );

        let (mod_bg, mod_fg) = p.keycap_colors(OskKeyRole::Modifier, false);
        assert!(
            contrast_ratio(mod_bg, mod_fg) >= 7.0,
            "modifier keycap contrast should exceed AAA: {}",
            contrast_ratio(mod_bg, mod_fg)
        );

        let (act_bg, act_fg) = p.keycap_colors(OskKeyRole::Action, false);
        assert!(
            contrast_ratio(act_bg, act_fg) >= 4.5,
            "action keycap contrast should exceed WCAG AA (4.5:1): {}",
            contrast_ratio(act_bg, act_fg)
        );

        let (cand_bg, cand_fg) = p.candidate_colors(false);
        assert!(
            contrast_ratio(cand_bg, cand_fg) >= 7.0,
            "unfocused Pinyin candidate contrast should exceed AAA: {}",
            contrast_ratio(cand_bg, cand_fg)
        );

        let (act_cand_bg, act_cand_fg) = p.candidate_colors(true);
        assert!(
            contrast_ratio(act_cand_bg, act_cand_fg) >= 4.5,
            "active Pinyin candidate contrast should exceed WCAG AA (4.5:1): {}",
            contrast_ratio(act_cand_bg, act_cand_fg)
        );
    }

    #[test]
    fn modal_layout_geometry_1080p_and_800p() {
        let spec = SteamModalSpec::power_menu();
        let s800 = screen_800p();
        let s1080 = screen_1080p();
        let layout_800 = compute_modal_layout(s800, &spec);
        let layout_1080 = compute_modal_layout(s1080, &spec);

        for (screen, layout) in [(s800, &layout_800), (s1080, &layout_1080)] {
            assert_eq!(layout.backdrop_rect, screen);
            assert!(screen.contains_rect(layout.card_rect));
            assert!((layout.card_rect.center().x - screen.center().x).abs() < 0.5);
            assert!((layout.card_rect.center().y - screen.center().y).abs() < 0.5);

            assert_eq!(layout.button_rects.len(), 6);
            let first_w = layout.button_rects[0].width();
            for (i, rect) in layout.button_rects.iter().enumerate() {
                assert!(layout.card_rect.contains_rect(*rect));
                assert!((rect.width() - first_w).abs() < 0.5, "buttons must be full-width");
                assert!(rect.height() >= 32.0);
                if i > 0 {
                    assert!(
                        layout.button_rects[i - 1].bottom() < rect.top(),
                        "vertical button stack must not overlap"
                    );
                }
            }
        }

        // 1080p modal scales proportionally larger than 800p.
        assert!(layout_1080.scale > layout_800.scale);
        assert!(layout_1080.card_rect.width() > layout_800.card_rect.width());
        assert!(layout_1080.card_rect.height() > layout_800.card_rect.height());
    }

    #[test]
    fn toast_layout_geometry_1080p_and_800p() {
        let s800 = screen_800p();
        let s1080 = screen_1080p();
        for screen in [s800, s1080] {
            let settled = compute_toast_layout(screen, 0, 1.0, 0.0);
            let hidden = compute_toast_layout(screen, 0, 0.0, 0.0);
            let mid = compute_toast_layout(screen, 0, 0.5, 0.0);
            let stacked = compute_toast_layout(screen, 1, 1.0, 0.0);
            let lifted = compute_toast_layout(screen, 0, 1.0, 260.0);

            // Settled toast sits strictly inside the bottom-right quadrant.
            assert!(screen.contains_rect(settled.card_rect));
            assert!(settled.card_rect.left() > screen.center().x);
            assert!(settled.card_rect.top() > screen.center().y);

            // Slide-in starts off the right edge and moves monotonically leftward.
            assert!(hidden.card_rect.left() >= screen.right() - 1.0);
            assert!(mid.card_rect.left() < hidden.card_rect.left());
            assert!(mid.card_rect.left() > settled.card_rect.left());

            // Left accent bar sits inside card_rect and to the left of text_rect.
            assert!(settled.card_rect.contains_rect(settled.accent_bar_rect));
            assert!(settled.card_rect.contains_rect(settled.text_rect));
            assert!(settled.accent_bar_rect.right() < settled.text_rect.left());

            // Stacked toasts sit cleanly above each other without overlapping.
            assert!(screen.contains_rect(stacked.card_rect));
            assert!(stacked.card_rect.bottom() < settled.card_rect.top());

            // Keyboard inset lifts the toast upward by the inset distance.
            assert!((settled.card_rect.bottom() - lifted.card_rect.bottom() - 260.0).abs() < 0.5);
        }

        let t800 = compute_toast_layout(s800, 0, 1.0, 0.0);
        let t1080 = compute_toast_layout(s1080, 0, 1.0, 0.0);
        assert!(t1080.card_rect.width() > t800.card_rect.width());
        assert!(t1080.card_rect.height() > t800.card_rect.height());
    }

    #[test]
    fn toast_style_colors_and_non_interactable_invariant() {
        let style = SteamToastStyle::steam_deck();
        assert_eq!(style.card_bg, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(style.border, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(style.accent_color(ToastKind::Standard), Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(style.accent_color(ToastKind::Achievement), Color32::from_rgb(0xff, 0xc5, 0x3d));
        assert!(!SteamToastStyle::INTERACTABLE);
        assert!(!style.interactable);
    }

    #[test]
    fn modal_and_toast_guard_non_finite_inputs_and_wcag_contrast() {
        let bad_screen = Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(f32::INFINITY, f32::NAN));
        assert_eq!(ui_scale(bad_screen), 1.0);
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(-2.0), 1.0);
        assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
        assert_eq!(corner_radius(f32::NAN), CornerRadius::ZERO);
        assert_eq!(ease_out_cubic(f32::NAN), 0.0);

        let spec = SteamModalSpec::power_menu();
        let layout = compute_modal_layout(bad_screen, &spec);
        assert!(rect_is_finite(layout.card_rect));
        assert!(layout.scale.is_finite());

        let toast = compute_toast_layout(bad_screen, 0, f32::NAN, f32::INFINITY);
        assert!(rect_is_finite(toast.card_rect));
        assert!(toast.scale.is_finite());

        // Modal WCAG AA+ contrast checks across card, buttons, and toast text.
        let p = SteamModalPalette::steam_deck();
        assert!(contrast_ratio(p.card_surface, p.header_text) >= 14.0);
        assert!(contrast_ratio(p.card_surface, p.body_text) >= 7.0);
        assert!(contrast_ratio(p.button_fill, p.button_text) >= 10.0);
        assert!(contrast_ratio(p.button_focused_fill, p.button_focused_text) >= 15.0);
        assert!(contrast_ratio(p.warning_surface, p.header_text) >= 14.0);

        // Standard 800p / 1080p modal buttons meet >= 44px hit-target floor.
        for screen in [screen_800p(), screen_1080p()] {
            let l = compute_modal_layout(screen, &spec);
            for btn in &l.button_rects {
                assert!(btn.height() >= 44.0, "modal button height {} must be >= 44px", btn.height());
            }
        }
    }
}
