//! Self-contained, pure-`egui` SteamOS Game Mode Quick Access Menu (QAM) painter.
//!
//! Single production source of truth shared by BOTH `apps/desktop` (`aurora`) and
//! `tools/steam-ui-headless` (`#[path = ".../qam/panel_paint.rs"]`, `HL_DRIFT = 0`).
//!
//! Geometry, typography, spacing, and palette tokens follow `sp.css` and the
//! official SteamOS QAM captures. The standard launcher and measured native
//! 1080p game drawer have different horizontal shells; row/typography tokens
//! stay independent of that choice.
//!
//! Zero platform/OS/network/input side effects live here; callers retain all
//! live state, focus arbitration, controller glyphs, and hardware controls.

use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Painter, Pos2, Rangef, Rect, Shape, Stroke,
    StrokeKind, pos2, vec2,
};

// ---------------------------------------------------------------------------
// Canonical SteamOS QAM CSS-px metrics (`sp.css` / 1080p DPR 1.42 baseline)
// ---------------------------------------------------------------------------

/// Official SteamOS 1080p logical DPR (`1353×761` CSS viewport inside `1920×1080`).
pub const REFERENCE_DPR: f32 = 1.42;
/// Nominal SteamOS CSS panel width: 48 px rail + 300 px content.
/// Reference-token parity only; not a calibrated launcher or in-game size.
#[cfg(test)]
pub const PANEL_WIDTH_CSS: f32 = 348.0;
/// Nominal SteamOS CSS rail width, distinct from either host's geometry.
#[cfg(test)]
pub const RAIL_WIDTH_CSS: f32 = 48.0;
/// Standard launcher shell width at the calibrated scale (492px at 1.42x).
pub const PANEL_DRAWER_WIDTH_CSS: f32 = 346.5;
/// Standard launcher inner rail (about 67.5px at 1.42x).
pub const RAIL_DRAWER_WIDTH_CSS: f32 = 47.5;
// The matched native game overlay has x=1260..1920 opaque. 90px is the
// historical rail reference, not measured by the overlay alpha boundary.
const NATIVE_DRAWER_WIDTH_RATIO: f32 = 660.0 / 1920.0;
const NATIVE_RAIL_WIDTH_RATIO: f32 = 90.0 / 1920.0;
/// Horizontal inner gutter inside the content pane (`16 CSS px` -> `268 CSS px` inner span).
pub const CONTENT_PAD_X_CSS: f32 = 16.0;
/// Vertical pitch of each rail tab (`64 CSS px`).
pub const RAIL_TAB_HEIGHT_CSS: f32 = 64.0;
/// Top offset of the QAM page heading inside the panel (`14 CSS px` + `2.5 CSS px` optical pad -> `y=89..119` @ 1080p).
pub const HEADER_TOP_CSS: f32 = 14.0;
pub const HEADER_PAD_TOP_CSS: f32 = 2.5;
pub const HEADER_HEIGHT_CSS: f32 = 34.0;
/// Top of the first section inside the content pane (`64 CSS px` below panel top).
pub const BODY_TOP_CSS: f32 = 64.0;
/// Bottom breathing clearance above the global footer so the last visible row
/// never touches or half-line clips at the footer boundary.
pub const BOTTOM_SAFE_PAD_CSS: f32 = 16.0;
/// Section header height (`22 CSS px` line height, `8 CSS px` gap to first row).
pub const SECTION_HEADER_HEIGHT_CSS: f32 = 22.0;
pub const SECTION_HEADER_GAP_CSS: f32 = 8.0;
/// Vertical gap between sections (`24 CSS px`, `sp.css:258:1471`).
pub const SECTION_GAP_CSS: f32 = 24.0;
/// Mode switching reserves space around the 40 CSS-px button, separately from its hit face.
pub(super) const PERFORMANCE_MODE_ROW_HEIGHT_CSS: f32 = 60.0;

/// The unavailable Performance toggle keeps one horizontal label/reason lane.
/// The reason must not restart at the row inset and paint under the glyph.
#[derive(Clone, Copy, Debug)]
pub(super) struct PerformanceToggleColumns {
    pub icon: Option<Rangef>,
    pub text: Rangef,
    pub switch: Rangef,
}

pub(super) fn performance_toggle_columns(
    width: f32,
    scale: f32,
    has_icon: bool,
) -> PerformanceToggleColumns {
    let s = sanitize_scale(scale);
    let width = if width.is_finite() { width.max(0.0) } else { 0.0 };
    let inset = (CONTENT_PAD_X_CSS * s).min(width * 0.16);
    let right = width - inset;
    let inner = (right - inset).max(0.0);
    let switch_width = (TOGGLE_WIDTH_CSS * s).min(inner * 0.36);
    let switch = Rangef::new(right - switch_width, right);
    let before_switch = (switch.min - inset).max(0.0);
    let text_end = switch.min - (10.0 * s).min(before_switch * 0.20);
    let icon = (has_icon && before_switch >= 86.0 * s)
        .then(|| Rangef::new(inset, inset + 20.0 * s));
    let text_start = if icon.is_some() { inset + 28.0 * s } else { inset };
    let text = Rangef::new(text_start, text_end.max(text_start));
    PerformanceToggleColumns { icon, text, switch }
}
/// Quick Settings slider row height (`44 CSS px`).
pub const SLIDER_ROW_HEIGHT_CSS: f32 = 44.0;
/// Standard toggle row height (`42.5 CSS px`).
pub const TOGGLE_ROW_HEIGHT_CSS: f32 = 42.5;
/// Additional Bluetooth navigation is a live extension, not part of the
/// stock off-state measurements. Its full-width links use their own compact
/// height, and the expanded Quick Settings sections reserve less empty space.
pub(super) const QUICK_BT_NAV_ROW_HEIGHT_CSS: f32 = 36.0;
pub(super) const QUICK_EXPANDED_SECTION_GAP_CSS: f32 = 12.0;
/// Full-width action button height (`40 CSS px`, `20 CSS px` gap -> `60 CSS px` pitch).
pub const ACTION_BUTTON_HEIGHT_CSS: f32 = 40.0;
pub const ACTION_BUTTON_GAP_CSS: f32 = 20.0;
/// SteamOS compact toggle pill dimensions (`38 x 22 CSS px`, `16 CSS px` travel).
pub const TOGGLE_WIDTH_CSS: f32 = 38.0;
pub const TOGGLE_HEIGHT_CSS: f32 = 22.0;
/// SteamOS slim slider track height (`6 CSS px`) and circular handle diameter (`24 CSS px`).
pub const SLIDER_TRACK_HEIGHT_CSS: f32 = 6.0;
pub const SLIDER_HANDLE_DIAMETER_CSS: f32 = 24.0;
/// Left backdrop dim alpha (`rgba(0, 0, 0, 0.70)`, SteamOS `BackgroundGlass` `.darkblur`).
pub const BACKDROP_DIM_ALPHA: u8 = 179;

// ---------------------------------------------------------------------------
// Exact SteamOS QAM Palette (`sp.css` cool-neutral ramp)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QamPalette;

impl QamPalette {
    /// `#0e141b` — continuous rail & content pane surface.
    pub const PANEL_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    pub const RAIL_BG: Color32 = Color32::from_rgb(0x0e, 0x14, 0x1b);
    /// `rgba(255, 255, 255, 0.10)` — 1px vertical rail divider & horizontal row hairlines.
    pub const HAIRLINE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 26);
    /// `rgba(255, 255, 255, 0.10)` — active rail tab background when rail owns focus (`rgb(39,44,50)` on `#0e141b`).
    pub const RAIL_TAB_FOCUSED_BG: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 26);
    /// `#23262e` (`rgb(35, 38, 46)`) — active rail tab background when body owns focus.
    pub const RAIL_TAB_UNFOCUSED_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// `#8b929a` — idle rail tab icon & secondary muted ink.
    pub const RAIL_ICON_IDLE: Color32 = Color32::from_rgb(0x8b, 0x92, 0x9a);
    /// `#ffffff` — active rail icon, heading, focused label, thumbs.
    pub const WHITE: Color32 = Color32::WHITE;
    /// `rgba(255, 255, 255, 0.70)` — QAM section headers (`亮度`, `音频`, `其他`, `内置屏幕 显示缩放`).
    pub const SECTION_HEADER_INK: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 179);
    /// `#dcdedf` — field row labels & toggle icons.
    pub const FIELD_LABEL_INK: Color32 = Color32::from_rgb(0xdc, 0xde, 0xdf);
    /// `rgb(150, 150, 150)` — slider leading icons & notch labels.
    pub const SLIDER_ICON_INK: Color32 = Color32::from_rgb(150, 150, 150);
    /// `#b8bcbf` — subtle secondary description (`正在使用默认配置文件`).
    pub const FIELD_SUBTEXT_INK: Color32 = Color32::from_rgb(0xb8, 0xbc, 0xbf);
    /// `rgba(255, 255, 255, 0.15)` — focused row fill, idle buttons, slider/toggle OFF tracks (`rgb(50,55,61)`).
    pub const SURFACE_15: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 38);
    /// `#23262e` — dark ink on white focused action button & focused OFF toggle track.
    pub const BUTTON_FOCUSED_INK: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// `#1a9fff` — Steam accent blue for active slider fill & ON toggle track.
    pub const ACCENT_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
    /// `#59bf40` — battery fill green in Performance tab.
    pub const BATTERY_GREEN: Color32 = Color32::from_rgb(0x59, 0xbf, 0x40);
    /// `#de3618` — critical battery / warning red.
    pub const DANGER_RED: Color32 = Color32::from_rgb(0xde, 0x36, 0x18);
    /// `rgb(255, 165, 0)` — Decky / plugin tab status dot.
    pub const PLUGIN_DOT_ORANGE: Color32 = Color32::from_rgb(255, 165, 0);
    /// Soft drop shadow under slider/toggle circular handle (`rgba(0,0,0,0.35)`).
    pub const HANDLE_SHADOW: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 90);
    /// `#67707b` — focused toggle thumb border (`1.41 CSS px`, `qam.quick-settings.bottom-focus.layout.json`).
    pub const TOGGLE_FOCUS_BORDER: Color32 = Color32::from_rgb(0x67, 0x70, 0x7b);
    /// `#23262e` — SteamOS card surface (`Notifications` / `Decky` cards & dropdown listbox).
    pub const CARD_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
    /// `#32373d` — composite QAM focused row surface (`rgba(255,255,255,0.15)` over `#0e141b`).
    pub const FOCUS_ROW_BG: Color32 = Color32::from_rgb(0x32, 0x37, 0x3d);
    /// Subtle focused button drop shadow (`0 4px 4px rgba(0,0,0,0.25)`, `/zoo/buttons`).
    pub const BUTTON_SHADOW: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 64);
    /// `rgba(0, 0, 0, 0.85)` — centered dropdown modal scrim (`/zoo/dropdowns`).
    pub const MODAL_SCRIM: Color32 = Color32::from_rgba_unmultiplied_const(0, 0, 0, 217);
    /// `#000000` — `2 CSS px` dropdown listbox row separator (`/zoo/dropdowns`).
    pub const MODAL_DIVIDER: Color32 = Color32::BLACK;
    /// `#59bf40` — friend in-game status green.
    pub const FRIEND_ONLINE_BLUE: Color32 = Color32::from_rgb(0x1a, 0x9f, 0xff);
}

// ---------------------------------------------------------------------------
// Shared Pure Geometry & Bottom-Clipping Protection
// ---------------------------------------------------------------------------

/// Computed geometry for the SteamOS QAM overlay shell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QamShellGeometry {
    /// Area between top bar and footer bar (`bounds`).
    pub bounds: Rect,
    /// Exposed area to the left of the sliding QAM panel (`bounds.min .. panel_rect.left()`).
    pub exposed_backdrop: Rect,
    /// Full QAM right drawer (`rail_rect` + `content_pane`).
    pub panel_rect: Rect,
    /// Inner-left vertical icon rail, on the drawer side of the native divider.
    pub rail_rect: Rect,
    /// X coordinate of the 1px vertical rail/content divider.
    pub divider_x: f32,
    /// Right content pane, from the rail divider to the drawer's right edge.
    pub content_pane: Rect,
    /// Non-scrolling title bar at top of `content_pane`.
    pub header_rect: Rect,
    /// Scrollable content viewport with bottom safe clearance above the footer.
    pub viewport: Rect,
    /// Horizontal span (`x = content_pane.left() + 16*s .. content_pane.right() - 16*s`).
    pub content_span_x: Rangef,
}

impl QamShellGeometry {
    fn visible_panel(self, ancestor: Rect) -> Rect {
        self.panel_rect.intersect(self.bounds).intersect(ancestor)
    }
}

/// Outcome of a full QAM paint pass for caller scroll/focus/layout verification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QamPaintResult {
    pub geometry: QamShellGeometry,
    /// Total logical height of the rendered content (including bottom safe padding).
    pub content_height: f32,
    /// Number of body rows actually painted cleanly inside `viewport`.
    pub visible_rows: usize,
    /// Number of body rows withheld because they would clip mid-line past `viewport.bottom()`.
    pub withheld_clipped_rows: usize,
}

/// Visibility decision for a body row inside a scroll viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowVisibility {
    /// Row is fully inside `viewport` (or explicitly allowed partial edge while scrolling).
    Paint(Rect),
    /// Row crosses the bottom boundary and would slice text mid-line — withhold paint.
    WithheldBottomClip,
    /// Row is completely outside `viewport`.
    Outside,
}

#[inline]
pub fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 4.0)
    } else {
        1.0
    }
}

/// Keep vertical pitch, typography and controls at the 1.42 reference scale
/// without double-applying the 1.3 theme scale. The output-bound shell and
/// the user-scaled controls are independent.
pub fn qam_calibrated_scale(
    screen: Rect,
    raw_scale: f32,
    pixels_per_point: f32,
    ui_text_scale_pct: u8,
    high_contrast: bool,
) -> f32 {
    let raw = sanitize_scale(raw_scale);
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };
    if high_contrast || !rect_is_finite(screen) || !screen.is_positive() {
        return raw;
    }
    let unit = (screen.width() / 1920.0).min(screen.height() / 1080.0);
    let ref_scale = (unit * REFERENCE_DPR).max(ppp.recip());
    if ui_text_scale_pct == 100 {
        raw.min(ref_scale)
    } else {
        let zoom = (f32::from(ui_text_scale_pct.clamp(75, 200)) / 100.0).max(0.75);
        sanitize_scale(ref_scale * zoom)
    }
}

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

#[inline]
fn corner_radius(r: f32) -> CornerRadius {
    CornerRadius::same(r.round().clamp(0.0, 255.0) as u8)
}

#[inline]
fn font_regular(size: f32) -> FontId {
    FontId::new(size.max(1.0), FontFamily::Proportional)
}

#[inline]
fn font_semibold(size: f32) -> FontId {
    FontId::new(size.max(1.0), FontFamily::Name("semibold".into()))
}

#[inline]
fn font_bold(size: f32) -> FontId {
    FontId::new(size.max(1.0), FontFamily::Name("bold".into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamWidthProfile {
    Standard,
    NativeGameDrawer1080,
}

/// Bind the native reference to a real game drawer and the measured physical
/// framebuffer size. Logical egui points and UI/HTML scale alone cannot select
/// it. Unknown sizes and standard launcher keep the existing CSS geometry.
fn qam_width_profile(screen: Rect, ppp: f32, game_drawer: bool) -> QamWidthProfile {
    if game_drawer && rect_is_finite(screen) && ppp.is_finite() && ppp > 0.0
        && (screen.width() * ppp - 1920.0).abs() < 0.5
        && (screen.height() * ppp - 1080.0).abs() < 0.5
    {
        QamWidthProfile::NativeGameDrawer1080
    } else {
        QamWidthProfile::Standard
    }
}

fn qam_horizontal_widths(available: f32, scale: f32, profile: QamWidthProfile) -> (f32, f32) {
    if profile == QamWidthProfile::NativeGameDrawer1080 {
        // This profile is selected only for the physical 1920×1080 game
        // surface. Accessibility grows the controls, not its 660/90px shell.
        return (
            available * NATIVE_DRAWER_WIDTH_RATIO,
            available * NATIVE_RAIL_WIDTH_RATIO,
        );
    }
    let desired = PANEL_DRAWER_WIDTH_CSS * scale;
    let width = desired.min(available * 0.90);
    let desired_rail = RAIL_DRAWER_WIDTH_CSS * scale;
    (width, (desired_rail * (width / desired)).min(width))
}

/// Shared body inset for paint and hit testing, including compact drawers.
pub(crate) fn qam_content_span(content_pane: Rect, scale: f32) -> Rangef {
    let s = sanitize_scale(scale);
    let pad_cap = content_pane.width().max(0.0) * 0.12;
    let pad_l = ((CONTENT_PAD_X_CSS + 0.5) * s).min(pad_cap);
    let pad_r = ((CONTENT_PAD_X_CSS - 1.0) * s).min(pad_cap);
    Rangef::new(
        content_pane.left() + pad_l,
        (content_pane.right() - pad_r).max(content_pane.left() + pad_l),
    )
}

/// The exposed left side ends at the same moving edge as the visible shell.
pub(crate) fn qam_exposed_backdrop(bounds: Rect, panel: Rect) -> Rect {
    Rect::from_min_max(
        bounds.min,
        pos2(panel.left().clamp(bounds.left(), bounds.right()), bounds.bottom()),
    )
}

/// Compute standard SteamOS QAM geometry for callers without an output binding.
///
/// - Launcher (`is_ingame == false`): `bounds` spans `screen.top() + header_h .. screen.bottom() - footer_h`.
/// - In-game (`is_ingame == true`): `bounds` spans `screen.top() .. screen.bottom() - footer_h`.
/// - `viewport` always reserves `BOTTOM_SAFE_PAD_CSS * s` above `panel_rect.bottom()` so the
///   last visible row never collides with or clips against the global footer bar.
pub fn compute_steam_qam_layout(
    screen: Rect,
    header_h: f32,
    footer_h: f32,
    scale: f32,
    extent: f32,
    is_ingame: bool,
) -> QamShellGeometry {
    compute_steam_qam_layout_profiled(
        screen, header_h, footer_h, scale, extent, is_ingame, QamWidthProfile::Standard,
    )
}

/// Output-aware layout used by the live shell, without changing the CSS
/// standard fixture API or coupling chrome scale to the wider game drawer.
pub(super) fn compute_steam_qam_layout_for_output(
    screen: Rect,
    header_h: f32,
    footer_h: f32,
    scale: f32,
    extent: f32,
    is_game_drawer: bool,
    pixels_per_point: f32,
) -> QamShellGeometry {
    let profile = qam_width_profile(screen, pixels_per_point, is_game_drawer);
    compute_steam_qam_layout_profiled(screen, header_h, footer_h, scale, extent, is_game_drawer, profile)
}

fn compute_steam_qam_layout_profiled(
    screen: Rect,
    header_h: f32,
    footer_h: f32,
    scale: f32,
    extent: f32,
    is_ingame: bool,
    profile: QamWidthProfile,
) -> QamShellGeometry {
    let s = sanitize_scale(scale);
    let e = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 0.0 };
    let hh = if header_h.is_finite() && header_h >= 0.0 { header_h } else { 0.0 };
    let fh = if footer_h.is_finite() && footer_h >= 0.0 { footer_h } else { 0.0 };
    let screen = if rect_is_finite(screen) && screen.width().is_finite() {
        screen
    } else {
        // An invalid transient viewport cannot safely paint or accept input.
        Rect::from_min_max(Pos2::ZERO, Pos2::ZERO)
    };
    let screen_bottom = screen.bottom().max(screen.top());
    let right = screen.right().max(screen.left());
    let top = if is_ingame { screen.top() } else { (screen.top() + hh).clamp(screen.top(), screen_bottom) };
    let bottom = (screen_bottom - fh).clamp(top, screen_bottom);
    let bounds = Rect::from_min_max(pos2(screen.left(), top), pos2(right, bottom));

    let (width, rail_w) = qam_horizontal_widths(bounds.width(), s, profile);
    let panel_rect = Rect::from_min_max(
        pos2(right - width * e, top),
        pos2(right + width * (1.0 - e), bottom),
    );
    let exposed_backdrop = qam_exposed_backdrop(bounds, panel_rect);
    let rail_right = (panel_rect.left() + rail_w).min(panel_rect.right());
    let rail_rect = Rect::from_min_max(panel_rect.min, pos2(rail_right, panel_rect.bottom()));
    let content_pane = Rect::from_min_max(pos2(rail_right, panel_rect.top()), panel_rect.max);

    let header_top = (content_pane.top() + HEADER_TOP_CSS * s).min(content_pane.bottom());
    let header_bottom = (header_top + HEADER_HEIGHT_CSS * s).min(content_pane.bottom());
    let header_rect = Rect::from_min_max(
        pos2(content_pane.left(), header_top),
        pos2(content_pane.right(), header_bottom),
    );

    let safe_bottom = (content_pane.bottom() - BOTTOM_SAFE_PAD_CSS * s).max(header_rect.bottom());
    let viewport = Rect::from_min_max(
        pos2(content_pane.left(), header_rect.bottom()),
        pos2(content_pane.right(), safe_bottom),
    );
    let content_span_x = qam_content_span(content_pane, s);

    QamShellGeometry {
        bounds,
        exposed_backdrop,
        panel_rect,
        rail_rect,
        divider_x: rail_rect.right(),
        content_pane,
        header_rect,
        viewport,
        content_span_x,
    }
}

/// Compute vertically centered, non-overlapping `64 CSS px` rail tab slots inside `rail_rect`.
///
/// Works identically for 6 stock tabs or 7 tabs (with Plugins/Decky as the 7th slot),
/// matching `qam.quick-settings.default.layout.json` (`[0, 117, 48, 448]` for 7 tabs).
/// On compact viewports the slot height shrinks continuously so slots never overlap or clip.
pub fn compute_rail_slots(rail_rect: Rect, tab_count: usize, scale: f32) -> Vec<Rect> {
    if tab_count == 0 || !rect_is_finite(rail_rect) || !rail_rect.is_positive() {
        return Vec::new();
    }
    let s = sanitize_scale(scale);
    let usable_h = rail_rect.height().max(0.0);
    let slot_h = (RAIL_TAB_HEIGHT_CSS * s).min(usable_h / tab_count as f32);
    let total_h = slot_h * tab_count as f32;
    let start_y = (rail_rect.center().y - total_h * 0.5).max(rail_rect.top());
    // Both bands must use the same computation at their shared edge. In a
    // compact fractional-DPR viewport, adding the pitch to the previous edge
    // can leave a representable pointer coordinate between the painted bands.
    let edge = |i| (start_y + i as f32 * slot_h).min(rail_rect.bottom());
    (0..tab_count)
        .map(|i| {
            Rect::from_min_max(
                pos2(rail_rect.left(), edge(i)),
                pos2(rail_rect.right(), edge(i + 1)),
            )
        })
        .collect()
}

/// Decide whether a row should be painted inside `viewport`, preventing half-line
/// bottom-row clipping (e.g., `刷新设备` sliced across the bottom edge above the footer).
///
/// - When `allow_partial_bottom` is `false` (default resting state), any row whose
///   bottom extends more than `1.0 px` past `viewport.bottom()` is withheld cleanly
///   (never sliced mid-text) unless it is taller than the entire viewport.
/// - When `allow_partial_bottom` is `true` (active mid-scroll), rows clip smoothly
///   at `viewport` bounds.
pub fn row_clip_decision(row: Rect, viewport: Rect, allow_partial_bottom: bool) -> RowVisibility {
    if !rect_is_finite(row) || !rect_is_finite(viewport) || !row.is_positive() || !viewport.is_positive() {
        return RowVisibility::Outside;
    }
    let clipped = row.intersect(viewport);
    if !clipped.is_positive() {
        return RowVisibility::Outside;
    }
    if !allow_partial_bottom
        && row.height() <= viewport.height() + 0.5
        && (row.bottom() > viewport.bottom() + 1.0 || row.top() < viewport.top() - 1.0)
    {
        return RowVisibility::WithheldBottomClip;
    }
    RowVisibility::Paint(clipped)
}

/// Keep the shared 1 CSS px border inside the viewport and all ancestor
/// clips. The extension is paint-only: focus, hit testing and scroll use
/// the original row rectangle, including for partially visible rows.
pub(crate) fn row_border_paint_clip(visible: Rect, viewport: Rect, ancestor: Rect, scale: f32) -> Rect {
    let bounds = viewport.intersect(ancestor);
    let row = visible.intersect(bounds);
    if !row.is_positive() {
        return Rect::NOTHING;
    }
    Rect::from_min_max(
        row.min,
        pos2(row.right(), (row.bottom() + sanitize_scale(scale)).min(bounds.bottom())),
    )
}

/// Clamp `scroll_offset` cleanly to `[0, max_scroll]` with bottom safe clearance so
/// scrolling to the bottom always reveals the last row completely above the footer.
pub fn clamp_scroll_offset(content_height: f32, viewport_height: f32, scroll_offset: f32) -> f32 {
    if !content_height.is_finite() || !viewport_height.is_finite() || !scroll_offset.is_finite() {
        return 0.0;
    }
    let max_scroll = (content_height - viewport_height).max(0.0);
    scroll_offset.clamp(0.0, max_scroll)
}

// ---------------------------------------------------------------------------
// Tab & Row Icon Definitions + Vector Painters
// ---------------------------------------------------------------------------

/// Official SteamOS QAM vertical rail icon tabs (7-tab order matching `qam.*.png`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QamTabIcon {
    Notifications,
    Friends,
    QuickSettings,
    Performance,
    Soundtrack,
    Help,
    Voice,
    Plugins,
}

/// Canonical 7-tab rail order matching `steamos-golden-1080p/qam.*.png`.
pub const DEFAULT_RAIL_TABS_7: [QamTabIcon; 7] = [
    QamTabIcon::Notifications,
    QamTabIcon::Friends,
    QamTabIcon::QuickSettings,
    QamTabIcon::Performance,
    QamTabIcon::Soundtrack,
    QamTabIcon::Help,
    QamTabIcon::Plugins,
];

/// Canonical 6-tab stock rail order (when Plugins/Decky is absent).
pub const DEFAULT_RAIL_TABS_6: [QamTabIcon; 6] = [
    QamTabIcon::Notifications,
    QamTabIcon::Friends,
    QamTabIcon::QuickSettings,
    QamTabIcon::Performance,
    QamTabIcon::Soundtrack,
    QamTabIcon::Help,
];

/// Vector row icons for Quick Settings and Performance controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QamRowIcon {
    None,
    BrightnessSun,
    VolumeSpeaker,
    VolumeZero,
    VolumeMuted,
    VolumeUnavailable,
    Microphone,
    MicrophoneMuted,
    Airplane,
    Wifi,
    Bluetooth,
    NightMode,
    DisableFrameLimit,
    AllowTearing,
    HalfRateShading,
    ManualGpuClock,
    Gear,
}

fn poly(p: &Painter, pts: Vec<Pos2>, fill: Color32) {
    p.add(Shape::convex_polygon(pts, fill, Stroke::NONE));
}

/// Paint a crisp, resolution-independent SteamOS rail icon centered at `center`.
pub fn paint_rail_icon(
    p: &Painter,
    center: Pos2,
    size: f32,
    icon: QamTabIcon,
    ink: Color32,
    cut: Color32,
) {
    if !size.is_finite() || size <= 0.5 {
        return;
    }
    let u = size / 24.0;
    let at = |x: f32, y: f32| center + vec2(x, y) * u;
    match icon {
        QamTabIcon::Notifications => {
            // Solid bell dome + smooth flared skirt + rim + clean gap + semicircular clapper.
            p.circle_filled(at(0.0, -9.0), 1.9 * u, ink);
            p.circle_filled(at(0.0, -2.4), 7.1 * u, ink);
            poly(p, vec![at(-7.1, -2.4), at(7.1, -2.4), at(8.0, 4.0), at(-8.0, 4.0)], ink);
            p.rect_filled(Rect::from_min_max(at(-9.2, 3.0), at(9.2, 5.4)), corner_radius(1.2 * u), ink);
            p.rect_filled(
                Rect::from_min_max(at(-3.2, 7.4), at(3.2, 10.3)),
                CornerRadius { nw: 0, ne: 0, sw: (3.2 * u).round() as u8, se: (3.2 * u).round() as u8 },
                ink,
            );
        }
        QamTabIcon::Friends => {
            // Two silhouettes: right back silhouette sits higher, left front silhouette larger & rounded.
            p.circle_filled(at(4.8, -5.8), 3.3 * u, ink);
            p.rect_filled(
                Rect::from_min_max(at(0.2, -1.0), at(10.6, 6.2)),
                CornerRadius { nw: (4.8 * u).round() as u8, ne: (4.8 * u).round() as u8, sw: 1, se: 1 },
                ink,
            );
            p.circle_filled(at(-4.2, -4.6), 4.6 * u, cut);
            p.rect_filled(
                Rect::from_min_max(at(-11.2, -0.4), at(2.6, 8.2)),
                CornerRadius { nw: (6.0 * u).round() as u8, ne: (6.0 * u).round() as u8, sw: 1, se: 1 },
                cut,
            );
            p.circle_filled(at(-4.2, -4.6), 3.6 * u, ink);
            p.rect_filled(
                Rect::from_min_max(at(-10.4, 0.4), at(1.8, 7.8)),
                CornerRadius { nw: (5.6 * u).round() as u8, ne: (5.6 * u).round() as u8, sw: 1, se: 1 },
                ink,
            );
        }
        QamTabIcon::QuickSettings => {
            // 8-tooth solid gear with circular center cutout.
            let c = at(0.4, 0.2);
            p.circle_filled(c, 7.7 * u, ink);
            for tooth in 0..8 {
                let theta = tooth as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = theta.sin_cos();
                let n = vec2(cos, sin) * u;
                let t = vec2(-sin, cos) * u;
                poly(
                    p,
                    vec![
                        c + n * 6.5 - t * 2.5,
                        c + n * 10.2 - t * 1.7,
                        c + n * 10.2 + t * 1.7,
                        c + n * 6.5 + t * 2.5,
                    ],
                    ink,
                );
            }
            p.circle_filled(c, 3.0 * u, cut);
        }
        QamTabIcon::Performance => {
            // One connected zigzag, not two offset triangles. Keep the
            // cut in the selected/idle rail surface without a bright seam.
            let c = at(0.3, 0.3);
            p.circle_filled(c, 10.2 * u, ink);
            let mut bolt = egui::Mesh::default();
            for (x, y) in [(2.0, -7.0), (-4.9, 1.3), (-1.3, 1.3), (-2.2, 7.0), (4.9, -1.7), (1.0, -1.7)] {
                bolt.colored_vertex(c + vec2(x, y) * u, cut);
            }
            bolt.add_triangle(0, 1, 5);
            bolt.add_triangle(1, 2, 5);
            bolt.add_triangle(2, 4, 5);
            bolt.add_triangle(2, 3, 4);
            p.add(bolt);
        }
        QamTabIcon::Soundtrack => {
            // Solid circle with compact beamed double eighth-note cutout.
            let c = at(0.3, 0.8);
            let p_at = |x: f32, y: f32| c + vec2(x, y) * u;
            p.circle_filled(c, 10.0 * u, ink);
            let stem = Stroke::new(2.0 * u, cut);
            p.circle_filled(p_at(-3.5, 3.2), 2.1 * u, cut);
            p.circle_filled(p_at(2.7, 2.0), 2.1 * u, cut);
            p.line_segment([p_at(-1.7, 3.0), p_at(-1.7, -4.4)], stem);
            p.line_segment([p_at(4.4, 1.8), p_at(4.4, -5.6)], stem);
            poly(p, vec![p_at(-2.3, -4.8), p_at(5.3, -6.2), p_at(5.3, -4.0), p_at(-2.3, -2.6)], cut);
        }
        QamTabIcon::Help => {
            // Solid speech bubble with bold question mark cutout.
            p.circle_filled(at(0.2, -1.2), 9.0 * u, ink);
            poly(p, vec![at(-3.8, 5.4), at(4.4, 5.4), at(-0.8, 11.6)], ink);
            p.line(
                vec![
                    at(-2.4, -3.8),
                    at(-1.4, -5.6),
                    at(1.5, -5.8),
                    at(3.0, -4.3),
                    at(2.0, -2.4),
                    at(0.2, -1.1),
                    at(0.2, 0.9),
                ],
                Stroke::new(2.2 * u, cut),
            );
            p.circle_filled(at(0.2, 3.5), 1.4 * u, cut);
        }
        QamTabIcon::Voice => {
            // Aurora's call affordance; the stock icon shapes are unchanged.
            let stroke = Stroke::new(1.8 * u, ink);
            p.rect_stroke(
                Rect::from_min_max(at(-3.0, -9.0), at(3.0, 1.0)), corner_radius(3.0 * u),
                stroke, StrokeKind::Inside,
            );
            p.line(vec![at(-6.0, 0.0), at(-5.0, 3.0), at(-2.5, 5.0), at(2.5, 5.0),
                at(5.0, 3.0), at(6.0, 0.0)], stroke);
            p.line_segment([at(0.0, 5.0), at(0.0, 9.0)], stroke);
            p.line_segment([at(-3.0, 9.0), at(3.0, 9.0)], stroke);
        }
        QamTabIcon::Plugins => {
            // Vertical 2-prong electric plug shifted slightly lower to match golden slot center.
            let prong = Stroke::new(2.4 * u, ink);
            p.line_segment([at(-3.6, -9.8), at(-3.6, -3.2)], prong);
            p.line_segment([at(3.6, -9.8), at(3.6, -3.2)], prong);
            p.rect_filled(Rect::from_min_max(at(-8.2, -3.8), at(8.2, -0.4)), corner_radius(1.1 * u), ink);
            p.rect_filled(
                Rect::from_min_max(at(-6.8, -0.8), at(6.8, 7.0)),
                CornerRadius { nw: 0, ne: 0, sw: (6.0 * u).round() as u8, se: (6.0 * u).round() as u8 },
                ink,
            );
            p.rect_filled(Rect::from_min_max(at(-1.7, 6.6), at(1.7, 12.6)), corner_radius(0.8 * u), ink);
        }
    }
}

/// Paint a crisp `20x20 CSS px` Quick Settings / Performance row icon centered at `center`.
pub fn paint_row_icon(p: &Painter, center: Pos2, size: f32, icon: QamRowIcon, ink: Color32, bg: Color32) {
    if icon == QamRowIcon::None || !size.is_finite() || size <= 0.5 {
        return;
    }
    let u = size / 20.0;
    let at = |x: f32, y: f32| center + vec2(x, y) * u;
    match icon {
        QamRowIcon::None => {}
        QamRowIcon::BrightnessSun => {
            let c = at(-0.4, -0.5);
            p.circle_filled(c, 4.3 * u, ink);
            let ray = Stroke::new(1.7 * u, ink);
            for i in 0..8 {
                let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                let d = vec2(cos, sin) * u;
                p.line_segment([c + d * 6.3, c + d * 8.7], ray);
            }
        }
        QamRowIcon::VolumeSpeaker | QamRowIcon::VolumeZero | QamRowIcon::VolumeMuted
        | QamRowIcon::VolumeUnavailable => {
            // Larger speaker cone positioned flush-left in 20x20 box (1519..1545 x 352..370).
            p.rect_filled(Rect::from_min_max(at(-9.2, -3.1), at(-4.8, 3.1)), corner_radius(0.6 * u), ink);
            poly(p, vec![at(-5.2, -3.1), at(0.2, -7.2), at(0.2, 7.2), at(-5.2, 3.1)], ink);
            if icon == QamRowIcon::VolumeMuted {
                let s = Stroke::new(1.6 * u, ink);
                p.line_segment([at(2.8, -2.8), at(7.8, 2.8)], s);
                p.line_segment([at(7.8, -2.8), at(2.8, 2.8)], s);
            } else if icon == QamRowIcon::VolumeUnavailable {
                // Unknown readback is neither a muted X nor a measured zero.
                let mark = Stroke::new(1.45 * u, ink);
                p.line(
                    vec![at(2.8, -2.8), at(4.2, -4.0), at(6.3, -4.0),
                         at(7.5, -2.8), at(7.5, -1.2), at(5.2, 0.6), at(5.2, 1.5)],
                    mark,
                );
                p.circle_filled(at(5.2, 3.8), 0.85 * u, ink);
            } else if icon == QamRowIcon::VolumeSpeaker {
                let outer_ink = Color32::from_rgba_unmultiplied(
                    ink.r(),
                    ink.g(),
                    ink.b(),
                    (f32::from(ink.a()) * 0.42).round() as u8,
                );
                for (idx, r) in [3.6_f32, 6.8].into_iter().enumerate() {
                    let wave = Stroke::new(1.5 * u, if idx == 0 { ink } else { outer_ink });
                    let pts: Vec<Pos2> = (-3..=3)
                        .map(|k| {
                            let a = k as f32 * 0.24;
                            at(0.6 + r * a.cos(), r * a.sin())
                        })
                        .collect();
                    p.line(pts, wave);
                }
            }
        }
        QamRowIcon::Microphone | QamRowIcon::MicrophoneMuted => {
            // Fuller capsule head + wider U cradle + crisp stem & foot (1523..1542 x 410..435).
            p.rect_filled(
                Rect::from_min_max(at(-3.3, -8.8), at(3.3, 1.4)),
                corner_radius(3.3 * u),
                ink,
            );
            let cradle = Stroke::new(1.7 * u, ink);
            let arc: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let a = std::f32::consts::PI * (i as f32 / 10.0);
                    at(-5.8 * a.cos(), -0.6 + 5.8 * a.sin())
                })
                .collect();
            p.line(arc, cradle);
            p.line_segment([at(0.0, 5.2), at(0.0, 8.4)], cradle);
            p.line_segment([at(-3.6, 8.4), at(3.6, 8.4)], cradle);
            if icon == QamRowIcon::MicrophoneMuted {
                let mark = Stroke::new(1.7 * u, ink);
                p.line_segment([at(4.4, -8.4), at(8.8, -4.0)], mark);
                p.line_segment([at(8.8, -8.4), at(4.4, -4.0)], mark);
            }
        }
        QamRowIcon::Airplane => {
            // Sleek horizontal jet pointing right with swept-back main wings & upper tail fin.
            poly(p, vec![at(-9.2, -1.5), at(7.4, -1.5), at(9.8, 0.2), at(7.4, 1.6), at(-9.2, 1.6)], ink);
            // Swept-back main wings (angled toward rear like SteamOS glyph).
            poly(p, vec![at(-1.2, -1.2), at(2.8, -1.2), at(-1.6, -7.2), at(-4.0, -7.2)], ink);
            poly(p, vec![at(-1.2, 1.3), at(2.8, 1.3), at(-1.6, 7.2), at(-4.0, 7.2)], ink);
            // Upper swept tail fin only (no lower ventral fin).
            poly(p, vec![at(-8.4, -1.2), at(-5.6, -1.2), at(-8.0, -5.0), at(-9.6, -5.0)], ink);
        }
        QamRowIcon::Wifi => {
            // Bottom-left broadcast Wi-Fi symbol filling 20x20 box (1522..1544 x 609..631).
            let origin = at(-7.4, 7.2);
            p.circle_filled(origin + vec2(1.8 * u, -1.8 * u), 2.1 * u, ink);
            let stroke = Stroke::new(2.0 * u, ink);
            for r in [6.4_f32, 10.6, 14.6] {
                let pts: Vec<Pos2> = (0..=12)
                    .map(|i| {
                        let a = -std::f32::consts::FRAC_PI_2 * (i as f32 / 12.0);
                        origin + vec2(r * a.cos(), r * a.sin()) * u
                    })
                    .collect();
                p.line(pts, stroke);
            }
        }
        QamRowIcon::Bluetooth => {
            let s = Stroke::new(2.3 * u, ink);
            p.line(
                vec![
                    at(-5.2, -4.4),
                    at(4.6, 3.8),
                    at(-0.6, 8.2),
                    at(-0.6, -8.2),
                    at(4.6, -3.8),
                    at(-5.2, 4.4),
                ],
                s,
            );
        }
        QamRowIcon::NightMode => {
            // A thin orbit, an independently drawn crescent and detached rays.
            // No background-colored cutout: the opening keeps the real surface.
            let c = at(-0.4, -0.35);
            p.circle_stroke(c, 4.4 * u, Stroke::new(0.75 * u, ink));
            let mut crescent = egui::Mesh::default();
            const STRIPS: u32 = 12;
            for i in 0..=STRIPS {
                let t = 2.0 * i as f32 / STRIPS as f32 - 1.0;
                let curve = (1.0 - t * t).sqrt();
                let y = 3.65 * t;
                crescent.colored_vertex(c + vec2(0.4 - 1.35 * curve, y) * u, ink);
                crescent.colored_vertex(c + vec2(0.4 + 3.45 * curve, y) * u, ink);
                if i > 0 {
                    let prev = 2 * (i - 1);
                    crescent.add_triangle(prev, prev + 1, prev + 2);
                    crescent.add_triangle(prev + 1, prev + 3, prev + 2);
                }
            }
            p.add(crescent);
            let ray = Stroke::new(1.8 * u, ink);
            for i in 0..8 {
                let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                let d = vec2(cos, sin) * u;
                p.line_segment([c + d * 7.0, c + d * 8.8], ray);
            }
        }
        QamRowIcon::DisableFrameLimit => {
            // 4 vertical frame-pacing bars with decreasing width & fade (1533..1556 x 825..843).
            let bars: [(f32, f32, f32); 4] = [
                (-8.0, 5.6, 1.00),
                (-0.4, 3.0, 0.92),
                (4.2, 1.8, 0.72),
                (7.2, 1.0, 0.45),
            ];
            for (x0, w, alpha) in bars {
                let col = Color32::from_rgba_unmultiplied(
                    ink.r(),
                    ink.g(),
                    ink.b(),
                    (f32::from(ink.a()) * alpha).round() as u8,
                );
                p.rect_filled(Rect::from_min_max(at(x0, -6.2), at(x0 + w, 6.2)), 0.0, col);
            }
        }
        QamRowIcon::AllowTearing => {
            // Horizontally sheared/torn heart outline (screen tearing motif, 1532..1556 x 886..904).
            let s = Stroke::new(1.5 * u, ink);
            // Top intact lobes (y = -5.4 .. -0.2).
            p.line(
                vec![
                    at(-7.0, -0.2),
                    at(-7.0, -2.6),
                    at(-4.8, -5.0),
                    at(-2.0, -4.6),
                    at(0.2, -2.6),
                    at(2.4, -4.6),
                    at(5.2, -5.0),
                    at(7.4, -2.6),
                    at(7.4, -0.2),
                ],
                s,
            );
            // Middle band sheared left by -1.4u (y = +0.2 .. +3.6).
            p.line_segment([at(-8.0, 0.4), at(-4.0, 3.8)], s);
            p.line_segment([at(6.2, 0.4), at(2.2, 3.8)], s);
            // Bottom V-tip sheared left by -2.4u (y = +4.0 .. +6.8).
            p.line(vec![at(-5.2, 4.0), at(-2.4, 6.8), at(0.4, 4.0)], s);
        }
        QamRowIcon::HalfRateShading => {
            // 3x4 coarse left checkerboard (3.7u) + 3x8 fine right checkerboard (1.85u, inverted phase).
            for r in 0..4 {
                for c in 0..3 {
                    if (r + c) % 2 == 0 {
                        let x0 = -8.4 + c as f32 * 3.7;
                        let y0 = -7.3 + r as f32 * 3.7;
                        p.rect_filled(Rect::from_min_max(at(x0, y0), at(x0 + 3.7, y0 + 3.7)), 0.0, ink);
                    }
                }
            }
            for r in 0..8 {
                for c in 0..3 {
                    if (r + c) % 2 == 1 {
                        let x0 = 2.7 + c as f32 * 1.85;
                        let y0 = -7.3 + r as f32 * 1.85;
                        p.rect_filled(Rect::from_min_max(at(x0, y0), at(x0 + 1.85, y0 + 1.85)), 0.0, ink);
                    }
                }
            }
        }
        QamRowIcon::ManualGpuClock => {
            // Large dashed upper semicircle speedometer arch + compact needle (1532..1556 x 1004..1021).
            let pivot = at(0.0, 5.4);
            let tick_stroke = Stroke::new(1.1 * u, ink);
            for i in 0..=12 {
                let a = std::f32::consts::PI * (0.94 + 1.12 * (i as f32 / 12.0));
                let dir = vec2(a.cos(), a.sin());
                p.line_segment([pivot + dir * (7.6 * u), pivot + dir * (9.2 * u)], tick_stroke);
            }
            p.line_segment([pivot, pivot + vec2(3.6, -4.6) * u], Stroke::new(1.5 * u, ink));
            p.circle_filled(pivot, 1.4 * u, ink);
        }
        QamRowIcon::Gear => {
            paint_rail_icon(p, center, size * 0.9, QamTabIcon::QuickSettings, ink, bg);
        }
    }
}

// ---------------------------------------------------------------------------
// Shared Primitives (Shell, Rail, Header, Sections, Sliders, Toggles, Buttons)
// ---------------------------------------------------------------------------

/// Paint the left exposed dim veil (`rgba(0,0,0,0.70 * extent)`).
/// Callers invoking `modal_backdrop_paint::paint_launcher_qam_underlay` MUST call
/// that BEFORE this function so the same-frame Gaussian blur runs beneath the dim.
pub fn paint_qam_backdrop_veil(p: &Painter, exposed: Rect, extent: f32) {
    if !rect_is_finite(exposed) || !exposed.is_positive() || !extent.is_finite() {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    if e <= 0.0 {
        return;
    }
    let alpha = (f32::from(BACKDROP_DIM_ALPHA) * e).round().clamp(0.0, 255.0) as u8;
    if alpha > 0 {
        p.with_clip_rect(exposed.intersect(p.clip_rect()))
            .rect_filled(exposed, 0.0, Color32::from_black_alpha(alpha));
    }
}

/// Paint the continuous dark QAM panel (`#0e141b`) and crisp 1px vertical rail divider.
pub fn paint_qam_shell(p: &Painter, geom: &QamShellGeometry, scale: f32) {
    let clip = geom.visible_panel(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let sp = p.with_clip_rect(clip);
    sp.rect_filled(geom.panel_rect, 0.0, QamPalette::PANEL_BG);
    let _ = scale;
    let ppp = p.ctx().pixels_per_point();
    if ppp.is_finite() && ppp > 0.0 {
        let div_x = ((geom.divider_x * ppp).floor() + 0.5) / ppp;
        // The divider does not own a physical pixel until its snapped
        // center has entered the visible aperture. Do not leak its fringe
        // at the right edge of a rail-only opening/closing frame.
        if div_x >= clip.left() && div_x < clip.right() {
            sp.line_segment(
                [pos2(div_x, geom.panel_rect.top()), pos2(div_x, geom.panel_rect.bottom())],
                Stroke::new(1.0 / ppp, QamPalette::HAIRLINE),
            );
        }
    }
}

/// Paint a single icon rail slot (`48 x 64 CSS px`).
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_rail_tab(
    p: &Painter,
    slot: Rect,
    icon: QamTabIcon,
    selected: bool,
    rail_focused: bool,
    orange_dot: bool,
    unread_count: usize,
    scale: f32,
) {
    let icon_scale = if selected && rail_focused { 26.5 / 24.0 } else { 1.0 };
    paint_qam_rail_tab_scaled(p, slot, icon, selected, rail_focused, orange_dot, unread_count, scale, icon_scale);
}

/// Fit the label against the whole slot, then test its current painter
/// clip. An opening drawer must not show a sliced count or move it to the
/// temporarily exposed edge. Compact rails shrink the badge, not its hitbox.
fn rail_unread_badge(slot: Rect, visible: Rect, count: usize, scale: f32) -> Option<(Rect, f32, String)> {
    if count == 0 || !slot.is_positive() || !rect_is_finite(slot) {
        return None;
    }
    let text = if count > 99 { "99+".to_owned() } else { count.to_string() };
    let height = 16.0_f32;
    let width = (text.len() as f32 * 7.5 + 8.0).max(height);
    let s = scale.min(slot.width() / (width + 8.0)).min(slot.height() / (height + 10.0));
    let badge = Rect::from_min_size(
        pos2(slot.right() - (width + 4.0) * s, slot.top() + 5.0 * s),
        vec2(width * s, height * s),
    );
    (badge.is_positive() && visible.contains_rect(badge)).then_some((badge, s, text))
}

fn rail_update_dot(slot: Rect, scale: f32) -> (Pos2, f32) {
    let fitted = scale.min(slot.width() / 48.0).min(slot.height() / 28.0);
    (pos2(slot.right() - 12.2 * fitted, slot.top() + 13.0 * fitted), 5.0 * fitted)
}

fn rail_dot_rect(center: Pos2, radius: f32) -> Rect {
    Rect::from_center_size(center, vec2(radius * 2.0, radius * 2.0))
}

fn rail_icon_layout(
    slot: Rect, scale: f32, icon_scale: f32, markers: [Option<Rect>; 2],
) -> (Pos2, f32) {
    // Conservative ink envelope for the 24-unit glyphs, including plug stem.
    const INK_HALF: f32 = 0.56;
    let fit = |size: f32| size.min(slot.width() * 0.78).min(slot.height() * 0.78);
    let size = fit(24.0 * scale * icon_scale);
    let spread = fit(26.5 * scale).max(size);
    let mut center = slot.center();
    let gap = scale.min(0.04 * slot.height());
    let half = INK_HALF * spread;
    let Some(marker_bottom) = markers.into_iter().flatten()
        .filter(|marker| marker.left() < center.x + half + gap
            && marker.right() > center.x - half - gap)
        .map(|marker| marker.bottom()).reduce(f32::max)
    else {
        return (center, size);
    };
    let lane_top = marker_bottom + gap;
    let fitted = spread.min(((slot.bottom() - lane_top) / (2.0 * INK_HALF)).max(0.0));
    center.y = center.y.max(lane_top + fitted * INK_HALF);
    (center, size.min(fitted))
}

/// Live focus progress enlarges the icon in its ink lane. The slot/hit band
/// is unchanged, and partial drawer exposure cannot move either marker.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_qam_rail_tab_scaled(
    p: &Painter,
    slot: Rect,
    icon: QamTabIcon,
    selected: bool,
    rail_focused: bool,
    orange_dot: bool,
    unread_count: usize,
    scale: f32,
    icon_scale: f32,
) {
    let visible = slot.intersect(p.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let s = sanitize_scale(scale);
    let sp = p.with_clip_rect(visible);
    let (bg, ink) = if selected && rail_focused {
        (Some(QamPalette::RAIL_TAB_FOCUSED_BG), QamPalette::WHITE)
    } else if selected {
        (Some(QamPalette::RAIL_TAB_UNFOCUSED_BG), QamPalette::RAIL_ICON_IDLE)
    } else {
        (None, QamPalette::RAIL_ICON_IDLE)
    };
    if let Some(fill) = bg {
        sp.rect_filled(slot, 0.0, fill);
    }
    let cut = match (selected, rail_focused) {
        (true, true) => Color32::from_rgb(38, 43, 50),
        (true, false) => QamPalette::RAIL_TAB_UNFOCUSED_BG,
        (false, _) => QamPalette::RAIL_BG,
    };
    let unread = rail_unread_badge(slot, slot, unread_count, s);
    let dot = orange_dot.then(|| rail_update_dot(slot, s));
    let dot_rect = dot.map(|(center, radius)| rail_dot_rect(center, radius));
    let (icon_center, icon_size) = rail_icon_layout(
        slot, s, icon_scale, [unread.as_ref().map(|badge| badge.0), dot_rect],
    );
    paint_rail_icon(&sp, icon_center, icon_size, icon, ink, cut);

    if let Some((center, radius)) = dot
        && dot_rect.is_some_and(|rect| visible.contains_rect(rect))
    {
        sp.circle_filled(center, radius, QamPalette::PLUGIN_DOT_ORANGE);
    }
    if let Some((badge, badge_scale, text)) = unread.filter(|badge| visible.contains_rect(badge.0)) {
        sp.rect_filled(badge, corner_radius(3.0 * badge_scale), QamPalette::ACCENT_BLUE);
        sp.with_clip_rect(badge).text(
            badge.center(),
            Align2::CENTER_CENTER,
            text,
            font_bold(10.0 * badge_scale),
            // Opaque accent blue needs dark ink for small numerals in every focus state.
            QamPalette::BUTTON_FOCUSED_INK,
        );
    }
}

/// Paint the non-scrolling QAM heading (`22 CSS px` Bold `#ffffff`, no divider hairline).
pub fn paint_qam_header(p: &Painter, geom: &QamShellGeometry, title: &str, scale: f32) {
    let s = sanitize_scale(scale);
    let left = geom.content_span_x.min + 0.6 * s;
    let title_bounds = Rect::from_min_max(
        pos2(left, geom.header_rect.top()),
        pos2(geom.content_span_x.max, geom.header_rect.bottom()),
    );
    let clip = title_bounds.intersect(geom.visible_panel(p.clip_rect()));
    if !clip.is_positive() {
        return;
    }
    let sp = p.with_clip_rect(clip);
    // Elide at the settled title width. The moving aperture only clips
    // the existing galley; it does not cause frame-by-frame reflow.
    let max_w = title_bounds.width();
    let mut job = egui::text::LayoutJob::simple(
        title.to_owned(),
        font_bold(22.0 * s),
        QamPalette::WHITE,
        max_w,
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    let galley = sp.layout_job(job);
    // Official DOM node 20: header line-box aligns glyph top at y=89px (`top + 18.1 CSS` center, +0.6 CSS X).
    let cy = geom.header_rect.top() + 18.1 * s;
    sp.galley(pos2(left, cy - galley.size().y * 0.5), galley, QamPalette::WHITE);
}

/// Paint a QAM section heading (`16 CSS px` SemiBold `rgba(255,255,255,0.70)`, NO underline).
pub fn paint_qam_section_header(p: &Painter, rect: Rect, title: &str, scale: f32) {
    paint_qam_section_header_tinted(p, rect, title, QamPalette::SECTION_HEADER_INK, scale);
}

pub(super) fn paint_qam_section_header_tinted(p: &Painter, rect: Rect, title: &str, color: Color32, scale: f32) {
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let s = sanitize_scale(scale);
    let sp = p.with_clip_rect(clip);
    // Official SteamOS QAM DOM: `fontSize: 16px`, `fontWeight: 600`, `letterSpacing: 0.5px`.
    let inset = 0.6 * s;
    let mut job = egui::text::LayoutJob::default();
    // Exclude the optical inset before ellipsizing long localized headings.
    job.wrap.max_width = (rect.width() - inset).max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    job.append(
        title,
        0.0,
        egui::text::TextFormat {
            font_id: font_semibold(16.0 * s),
            color,
            extra_letter_spacing: 0.5 * s,
            ..Default::default()
        },
    );
    let galley = sp.layout_job(job);
    let y = rect.center().y - galley.size().y * 0.5 - 1.2 * s;
    sp.galley(pos2(rect.left() + inset, y), galley, color);
}

pub(super) fn paint_row_separator(p: &Painter, content_span_x: Rangef, y: f32, scale: f32) {
    let ppp = p.ctx().pixels_per_point().max(1.0);
    // SteamOS CSS `border-bottom: 1px solid rgba(255,255,255,0.10)` snaps to integer
    // physical pixel rows (1 or 2 crisp physical px at DPR 1.42, zero half-alpha AA fringes).
    let top_px = ((y - 0.4 * scale) * ppp).round();
    let bot_px = ((y + 0.52 * scale) * ppp).round().max(top_px + 1.0);
    let sep = Rect::from_min_max(
        pos2(content_span_x.min, top_px / ppp),
        pos2(content_span_x.max, bot_px / ppp),
    );
    p.rect_filled(sep, 0.0, QamPalette::HAIRLINE);
}

/// Paint a Quick Settings compact icon + slider row (`44 CSS px` tall, matching `亮度` / `音频` rows).
///
/// Layout matches `qam.quick-settings.default.layout.json`:
/// - Leading icon `20x20 CSS px` at `x = content_span_x.min`.
/// - Slider track `240 CSS px` wide (`6 CSS px` tall, `r=3`) starting `30 CSS px` right of `content_span_x.min`.
/// - Circular white thumb `24 CSS px` diameter centered along track travel `[left+12 .. right-12]`.
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_slider_row(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    icon: QamRowIcon,
    fraction: f32,
    focused: bool,
    show_separator: bool,
    scale: f32,
) -> Rect {
    paint_qam_slider_row_at_scale(p, row_rect, content_span_x, icon, fraction, focused, show_separator, scale, 1.0).track
}

// Draw and hit-test the same rail and thumb center. The focus pop enlarges
// the white ink, not the value travel or the geometry of an existing lease.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct QuickSliderGeometry {
    track: Rect,
    ink_bounds: Rect,
    thumb_r: f32,
    travel_min: f32,
    travel_max: f32,
}

impl QuickSliderGeometry {
    fn new(track: Rect, thumb_r: f32, ink_bounds: Rect) -> Self {
        let travel_min = (track.left() + thumb_r).min(track.center().x);
        let travel_max = (track.right() - thumb_r).max(travel_min);
        Self { track, ink_bounds, thumb_r, travel_min, travel_max }
    }

    pub(super) fn thumb_center(self, fraction: f32) -> Pos2 {
        pos2(
            self.travel_min + fraction * (self.travel_max - self.travel_min),
            self.track.center().y,
        )
    }

    pub(super) fn is_adjustable(self) -> bool {
        self.track.is_finite() && self.track.is_positive() && self.travel_max > self.travel_min
    }

    pub(super) fn fraction_at(self, x: f32) -> f32 {
        ((x - self.travel_min) / (self.travel_max - self.travel_min)).clamp(0.0, 1.0)
    }

    /// The one actual painted icon rectangle, independent of rail/knob.
    /// A direction navigation hit may use this region, never the gain lane.
    pub(super) fn icon_rect(self, row: Rect, span: Rangef) -> Option<Rect> {
        let start = span.min.max(row.left());
        let size = (self.ink_bounds.left() - start).min(row.height());
        (size > 0.5).then(|| Rect::from_min_size(
            pos2(start, row.center().y - size * 0.5), vec2(size, size)))
    }

    fn resting_hit_band(self) -> Rect {
        Rect::from_center_size(self.track.center(), vec2(self.track.width(), 2.0 * self.thumb_r))
            .intersect(self.ink_bounds)
    }

    fn knob_radius(self, center: Pos2, knob_scale: f32) -> f32 {
        (self.thumb_r * knob_scale).max(0.0).min(circle_room(self.ink_bounds, center))
    }

    pub(super) fn pointer_bounds(self, fraction: f32, knob_scale: f32) -> Rect {
        if !self.is_adjustable() || !fraction.is_finite() {
            return Rect::NOTHING;
        }
        let center = self.thumb_center(fraction.clamp(0.0, 1.0));
        let diameter = 2.0 * self.knob_radius(center, knob_scale);
        self.resting_hit_band().union(Rect::from_center_size(center, vec2(diameter, diameter)))
            .intersect(self.ink_bounds)
    }

    /// Only an already admitted contact may use this wider adjustment lane.
    /// The original rail/pop still owns the down; the lane excludes the icon,
    /// other rows and the separate navigation rail, and is never a hit widget.
    pub(super) fn contains_drag(self, pos: Pos2) -> bool {
        self.is_adjustable() && pos.x.is_finite() && pos.y.is_finite() && self.ink_bounds.contains(pos)
    }

    pub(super) fn contains(self, pos: Pos2, fraction: f32, knob_scale: f32) -> bool {
        if !self.is_adjustable() || !fraction.is_finite() || !self.ink_bounds.contains(pos) {
            return false;
        }
        let center = self.thumb_center(fraction.clamp(0.0, 1.0));
        let ink_r = self.knob_radius(center, knob_scale);
        self.resting_hit_band().contains(pos) || (pos - center).length_sq() <= ink_r * ink_r
    }
}

fn circle_room(rect: Rect, center: Pos2) -> f32 {
    (center.x - rect.left()).min(rect.right() - center.x)
        .min(center.y - rect.top()).min(rect.bottom() - center.y).max(0.0)
}

/// Preserve the reference slider in normal drawers. In a narrowed drawer,
/// fit the icon column and thumb before deriving travel from the real rail.
/// Paint, pointer hit testing and controller stepping use this one geometry.
pub(super) fn qam_slider_geometry(
    row: Rect, span: Rangef, icon: QamRowIcon, scale: f32,
) -> QuickSliderGeometry {
    let s = sanitize_scale(scale);
    if !row.is_positive() || !rect_is_finite(row) || !span.min.is_finite() || !span.max.is_finite() {
        return QuickSliderGeometry::new(Rect::ZERO, 0.0, Rect::ZERO);
    }
    let left = span.min.clamp(row.left(), row.right());
    let right_gap = (12.0 * s).min(row.width() * 0.12);
    // Golden DOM extends 1.8 CSS px beyond the nominal content span.
    let right = (span.max + 1.8 * s).min(row.right() - right_gap).max(left);
    let icon_column = if icon == QamRowIcon::None { 0.0 }
        else { (30.0 * s).min((right - left) * 0.42) };
    let track_h = ((SLIDER_TRACK_HEIGHT_CSS + 0.3) * s).min(row.height());
    let track = Rect::from_min_max(
        pos2(left + icon_column, row.center().y - track_h * 0.5),
        pos2(right, row.center().y + track_h * 0.5),
    );
    let thumb = (SLIDER_HANDLE_DIAMETER_CSS * 0.5 * s)
        .min(track.width() * 0.25)
        .min(row.height() * 0.32);
    // The lane allows the stock pop to extend beyond the track, but never
    // into the neighboring icon or out of the logical row. Do not fit against
    // the moving viewport clip: scrolling must not change travel or hit size.
    let icon_w = (20.0 * s).min((track.left() - left) * (2.0 / 3.0));
    let ink_bounds = Rect::from_min_max(
        pos2(if icon == QamRowIcon::None { row.left() } else { left + icon_w }, row.top()),
        row.max,
    );
    QuickSliderGeometry::new(track, thumb, ink_bounds)
}

// Keep the readback and the painted glyph independent of adjustment geometry.
fn quick_slider_icon(icon: QamRowIcon, fraction: f32) -> QamRowIcon {
    match icon {
        QamRowIcon::VolumeSpeaker | QamRowIcon::VolumeMuted if !fraction.is_finite() => {
            QamRowIcon::VolumeUnavailable
        }
        QamRowIcon::VolumeSpeaker if fraction <= 0.0 => QamRowIcon::VolumeZero,
        _ => icon,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_qam_slider_row_at_scale(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    icon: QamRowIcon,
    fraction: f32,
    focused: bool,
    show_separator: bool,
    scale: f32,
    knob_scale: f32,
) -> QuickSliderGeometry {
    let s = sanitize_scale(scale);
    let measured = fraction.is_finite();
    let frac = if measured { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let clip = row_rect.intersect(p.clip_rect());
    let geometry = qam_slider_geometry(row_rect, content_span_x, icon, s);
    if !clip.is_positive() {
        return geometry;
    }
    let row_paint = p.with_clip_rect(clip);
    if focused {
        row_paint.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }
    let icon_color = if focused { QamPalette::WHITE } else { QamPalette::SLIDER_ICON_INK };
    let icon_bg = if focused { QamPalette::FOCUS_ROW_BG } else { QamPalette::PANEL_BG };
    let track = geometry.track;
    if icon != QamRowIcon::None && let Some(icon_rect) = geometry.icon_rect(row_rect, content_span_x) {
        let icon_clip = clip.intersect(icon_rect);
        if icon_clip.is_positive() {
            paint_row_icon(
                &row_paint.with_clip_rect(icon_clip),
                icon_rect.center(), icon_rect.width(), quick_slider_icon(icon, fraction), icon_color, icon_bg,
            );
        }
    }
    let rail_paint = row_paint.with_clip_rect(clip.intersect(geometry.ink_bounds));
    let r = corner_radius(track.height() * 0.5);
    if track.is_positive() {
        rail_paint.rect_filled(track, r, QamPalette::SURFACE_15);
    }
    if !measured || !geometry.is_adjustable() {
        // A retained rail explains geometry only; it certifies no zero value or knob.
        if show_separator { paint_row_separator(p, content_span_x, row_rect.bottom(), s); }
        return geometry;
    }

    let thumb = geometry.thumb_center(frac);
    if frac > 0.001 {
        let active_right = if frac >= 0.999 { track.right() } else { thumb.x };
        let active = Rect::from_min_max(track.min, pos2(active_right.max(track.left()), track.bottom()));
        rail_paint.rect_filled(active, r, QamPalette::ACCENT_BLUE);
    }
    let ink_r = geometry.knob_radius(thumb, knob_scale);
    let room = circle_room(geometry.ink_bounds, thumb);
    let ring_width = (3.0 * s).min((room - ink_r).max(0.0));
    if focused && ring_width > 0.0 {
        let ring_r = (ink_r + 2.0 * s).min(room - ring_width * 0.5);
        rail_paint.circle_stroke(thumb, ring_r, Stroke::new(ring_width, QamPalette::SURFACE_15));
    }
    rail_paint.circle_filled(thumb, (ink_r + s).min(room), QamPalette::HANDLE_SHADOW);
    rail_paint.circle_filled(thumb, ink_r, QamPalette::WHITE);

    if show_separator {
        paint_row_separator(p, content_span_x, row_rect.bottom(), s);
    }
    geometry
}

/// Paint a labeled + optionally notched Performance slider row (e.g., `性能叠加界面等级`, `帧率限制`, `缩放模式`).
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_labeled_slider_row(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    label: &str,
    value_text: &str,
    fraction: f32,
    tick_labels: &[&str],
    focused: bool,
    show_separator: bool,
    scale: f32,
) -> Rect {
    let s = sanitize_scale(scale);
    let frac = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { 0.0 };
    let clip = row_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return Rect::NOTHING;
    }
    let sp = p.with_clip_rect(clip);
    if focused {
        sp.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }
    let ink = if focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
    // Official SteamOS DOM: label & value sit in a `20 CSS px` line-height box starting `10 CSS px`
    // below `row_rect.top()` -> CJK center at `top + 19.0 CSS`, Latin cap center at `top + 20.6 CSS`.
    let label_cy = row_rect.top() + 19.0 * s;
    let value_w = if value_text.is_empty() {
        0.0
    } else {
        sp.layout_no_wrap(value_text.to_owned(), font_regular(16.0 * s), ink).size().x + 8.0 * s
    };
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        font_regular(16.0 * s),
        ink,
        (content_span_x.span() - value_w).max(1.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('\u{2026}');
    let label_g = sp.layout_job(job);
    sp.galley(pos2(content_span_x.min, label_cy - label_g.size().y * 0.5 - 0.6 * s), label_g, ink);
    if !value_text.is_empty() {
        sp.text(
            pos2(content_span_x.max + 0.6 * s, label_cy + 1.7 * s),
            Align2::RIGHT_CENTER,
            value_text,
            font_regular(16.0 * s),
            ink,
        );
    }

    let track_h = SLIDER_TRACK_HEIGHT_CSS * s;
    let track_cy = row_rect.top() + 48.3 * s;
    let track_right = (content_span_x.max + 1.8 * s).min(row_rect.right() - 12.0 * s);
    let track = Rect::from_min_max(
        pos2(content_span_x.min, track_cy - track_h * 0.5),
        pos2(track_right.max(content_span_x.min + 1.0), track_cy + track_h * 0.5),
    );
    let r = corner_radius(track_h * 0.5);
    sp.rect_filled(track, r, QamPalette::SURFACE_15);

    let thumb_r = (SLIDER_HANDLE_DIAMETER_CSS * 0.5) * s;
    let travel_min = (track.left() + thumb_r).min(track.center().x);
    let travel_max = (track.right() - thumb_r).max(travel_min);
    let thumb_x = travel_min + frac * (travel_max - travel_min);
    if frac > 0.001 {
        let active_right = if frac >= 0.999 { track.right() } else { thumb_x };
        sp.rect_filled(Rect::from_min_max(track.min, pos2(active_right, track.bottom())), r, QamPalette::ACCENT_BLUE);
    }
    sp.circle_filled(pos2(thumb_x, track_cy), thumb_r + 0.8 * s, QamPalette::HANDLE_SHADOW);
    sp.circle_filled(pos2(thumb_x, track_cy), thumb_r, QamPalette::WHITE);

    if tick_labels.len() >= 2 {
        let n = tick_labels.len();
        // DOM JSON: notch text (`fs=10px, fw=700, ls=0.5px`) sits `8.8 CSS` below thumb bottom.
        let tick_cy = track_cy + thumb_r + 8.8 * s;
        // Official SteamOS DOM: 2-endpoint (`24`/`120`) and 3-notch (`线性`/`像素`/`锐化`)
        // sliders flush outer labels to track edges; 4+ notched sliders (`关闭 1 2 3 4`,
        // `自动 整数 适应 拉伸 填充`) center every label beneath its handle detent.
        let endpoint_flush = n == 2 || n == 3;
        for (i, &text) in tick_labels.iter().enumerate() {
            let t = i as f32 / (n - 1) as f32;
            let x = travel_min + t * (travel_max - travel_min);
            let mut tjob = egui::text::LayoutJob::default();
            tjob.append(
                text,
                0.0,
                egui::text::TextFormat {
                    font_id: font_bold(10.0 * s),
                    color: QamPalette::SLIDER_ICON_INK,
                    extra_letter_spacing: 0.5 * s,
                    ..Default::default()
                },
            );
            let tg = sp.layout_job(tjob);
            let tx = if endpoint_flush && i == 0 {
                track.left()
            } else if endpoint_flush && i + 1 == n {
                track.right() - tg.size().x
            } else {
                x - tg.size().x * 0.5
            };
            sp.galley(pos2(tx, tick_cy - tg.size().y * 0.5), tg, QamPalette::SLIDER_ICON_INK);
        }
    }
    if show_separator {
        paint_row_separator(p, content_span_x, row_rect.bottom(), s);
    }
    track
}

/// Paint a SteamOS QAM toggle row (`42.5 CSS px`, matching `飞行模式` / `Wi-Fi` / `蓝牙` / `夜间模式` / `自动缩放 UI`).
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_toggle_row(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    icon: QamRowIcon,
    label: &str,
    on: bool,
    focused: bool,
    show_separator: bool,
    scale: f32,
) {
    paint_qam_toggle_row_sampled(p, row_rect, content_span_x, icon, label, on, focused, show_separator, scale, None);
}

/// The common ToggleMotion owner supplies an already-sampled thumb/rail pair.
/// None preserves steady-state rendering for headless/disabled or unbound callers.
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_toggle_row_sampled(
    p: &Painter, row_rect: Rect, content_span_x: Rangef, icon: QamRowIcon,
    label: &str, on: bool, focused: bool, show_separator: bool, scale: f32,
    sample: Option<(f32, f32)>,
) {
    paint_qam_toggle_row_with_icon_slot(
        p,
        row_rect,
        content_span_x,
        icon,
        20.0,
        30.5,
        label,
        Some(on),
        focused,
        show_separator,
        scale,
        sample,
    );
}

/// Preserve the exact switch row, icon, label and rail without inventing
/// a checked or unchecked endpoint when authoritative readback is missing.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_qam_toggle_row_unavailable(
    p: &Painter, row_rect: Rect, content_span_x: Rangef, icon: QamRowIcon,
    label: &str, show_separator: bool, scale: f32,
) {
    paint_qam_toggle_row_with_icon_slot(
        p, row_rect, content_span_x, icon, 20.0, 30.5, label, None,
        false, show_separator, scale, None,
    );
}

/// The stock checkbox hit face, not the enclosing focus highlight, label or halo.
pub(super) fn qam_toggle_pill(row: Rect, span: Rangef, scale: f32) -> Rect {
    if !row.is_positive() || !rect_is_finite(row) || !span.min.is_finite() || !span.max.is_finite() {
        return Rect::NOTHING;
    }
    let s = sanitize_scale(scale);
    let left = span.min.max(row.left());
    let right = span.max.min(row.right());
    if right <= left {
        return Rect::NOTHING;
    }
    let width = (TOGGLE_WIDTH_CSS * s).min(right - left);
    let height = (TOGGLE_HEIGHT_CSS * s).min(row.height()).min(width);
    // Normal DOM x = 290..328 CSS. Keep the exact painted face inside a compact row too.
    let right = (right - 3.3 * s).max(left + width);
    let cy = if row.height() > 50.0 * s {
        row.top() + 21.3 * s
    } else {
        row.center().y - 0.3 * s
    };
    let top = (cy - 0.5 * height).max(row.top()).min(row.bottom() - height);
    Rect::from_min_size(pos2(right - width, top), vec2(width, height)).intersect(row)
}

#[allow(clippy::too_many_arguments)]
fn paint_qam_toggle_row_with_icon_slot(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    icon: QamRowIcon,
    icon_slot_w_css: f32,
    text_offset_css: f32,
    label: &str,
    on: Option<bool>,
    focused: bool,
    show_separator: bool,
    scale: f32,
    sample: Option<(f32, f32)>,
) {
    let s = sanitize_scale(scale);
    let clip = row_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let sp = p.with_clip_rect(clip);
    if focused {
        sp.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }

    let toggle_rect = qam_toggle_pill(row_rect, content_span_x, s);
    if !toggle_rect.is_positive() {
        return;
    }
    let toggle_w = toggle_rect.width();
    let toggle_h = toggle_rect.height();
    let cy = toggle_rect.center().y;
    let multiline_row = row_rect.height() > 50.0 * s;

    let ink = if focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
    let icon_bg = if focused { QamPalette::FOCUS_ROW_BG } else { QamPalette::PANEL_BG };
    let mut text_x = content_span_x.min.max(row_rect.left());
    let before_toggle = (toggle_rect.left() - text_x).max(0.0);
    let copy_end = toggle_rect.left() - (12.0 * s).min(before_toggle * 0.20);
    let copy_clip = clip.intersect(Rect::from_min_max(
        pos2(text_x, row_rect.top()), pos2(copy_end, row_rect.bottom()),
    ));
    let copy = sp.with_clip_rect(copy_clip);
    // Surrender the optional icon before it crowds the actual caption or switch.
    if icon != QamRowIcon::None && copy_end - text_x >= (text_offset_css + 12.0) * s {
        let center = pos2(text_x + (icon_slot_w_css * 0.5) * s, cy);
        let icon_clip = copy_clip.intersect(Rect::from_center_size(center, vec2(20.0 * s, 20.0 * s)));
        if icon_clip.is_positive() {
            paint_row_icon(&copy.with_clip_rect(icon_clip), center, 20.0 * s, icon, ink, icon_bg);
        }
        text_x += text_offset_css * s;
    }
    // DOM JSON (`qam.performance.scrolled-bottom.layout.json` node 75): label column max width is
    // `214 CSS px` (`290 - 64 - 12`), ensuring `在 Steam 内显示性能叠加界面` wraps cleanly before the pill.
    if copy_clip.is_positive() && copy_end > text_x {
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = (copy_end - text_x).min(214.0 * s);
        job.wrap.max_rows = 2;
        job.wrap.overflow_character = Some('\u{2026}');
        job.append(
            label,
            0.0,
            egui::text::TextFormat {
                font_id: font_regular(16.0 * s),
                color: ink,
                line_height: if multiline_row { Some(21.4 * s) } else { None },
                ..Default::default()
            },
        );
        let galley = copy.layout_job(job);
        let text_y = if multiline_row {
            row_rect.top() + 7.9 * s
        } else {
            cy - galley.size().y * 0.5 - 1.1 * s
        };
        copy.galley(pos2(text_x, text_y), galley, ink);
    }

    let thumb_lane = Rect::from_min_max(pos2(copy_end, row_rect.top()), row_rect.max);
    // Focused toggle outer halo (`sp.css:19:27655`: 132% height, 120% width, `#8b929a`).
    if focused {
        let center = toggle_rect.center();
        let halo_w = (toggle_w * 1.20).min(
            2.0 * (center.x - thumb_lane.left()).min(thumb_lane.right() - center.x),
        );
        let halo_h = (toggle_h * 1.32).min(
            2.0 * (center.y - thumb_lane.top()).min(thumb_lane.bottom() - center.y),
        );
        let halo = Rect::from_center_size(center, vec2(halo_w, halo_h));
        sp.rect_filled(halo, corner_radius(halo_h * 0.5), QamPalette::RAIL_ICON_IDLE);
    }

    let Some(on) = on else {
        // Same pill silhouette, no On/Off thumb, no accent or animation.
        // The separate reason note remains under the owner's row layout.
        sp.rect_filled(toggle_rect, corner_radius(toggle_h * 0.5), QamPalette::SURFACE_15);
        sp.rect_stroke(
            toggle_rect, corner_radius(toggle_h * 0.5),
            Stroke::new(s.max(1.0), QamPalette::RAIL_ICON_IDLE), StrokeKind::Inside,
        );
        if show_separator {
            paint_row_separator(p, content_span_x, row_rect.bottom(), s);
        }
        return;
    };
    let endpoint = f32::from(u8::from(on));
    let (thumb, rail) = sample.filter(|(thumb, rail)| thumb.is_finite() && rail.is_finite())
        .map_or((endpoint, endpoint), |(thumb, rail)| (thumb.clamp(-0.25, 1.25), rail.clamp(0.0, 1.0)));
    let off = if focused { QamPalette::BUTTON_FOCUSED_INK } else { QamPalette::SURFACE_15 };
    let target = QamPalette::ACCENT_BLUE;
    let track_fill = if rail == 0.0 { off } else if rail == 1.0 { target } else {
        let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * rail).round() as u8;
        Color32::from_rgba_premultiplied(lerp(off.r(), target.r()), lerp(off.g(), target.g()),
            lerp(off.b(), target.b()), lerp(off.a(), target.a()))
    };
    sp.rect_filled(toggle_rect, corner_radius(toggle_h * 0.5), track_fill);
    let thumb_r = toggle_h * 0.5;
    let thumb_x = if thumb == 0.0 { toggle_rect.left() + thumb_r }
        else if thumb == 1.0 { toggle_rect.right() - thumb_r }
        else { toggle_rect.left() + thumb_r + thumb * (toggle_rect.width() - 2.0 * thumb_r) };
    // Allow the existing spring overshoot wherever it fits, but do not paint
    // a sheared knob or move the real hit face in compressed rows.
    let radius_budget = (thumb_lane.width() * 0.5)
        .min(cy - thumb_lane.top()).min(thumb_lane.bottom() - cy).max(0.0);
    let fit_thumb_x = |x: f32, radius: f32| {
        let lo = thumb_lane.left() + radius;
        x.clamp(lo, (thumb_lane.right() - radius).max(lo))
    };
    if focused {
        // Focused toggle thumb expands to `25×26 CSS` with `1.41 CSS` `#67707b` border (`/zoo/toggles`).
        let focus_r = (thumb_r + 1.5 * s).min(radius_budget);
        let shadow_r = (focus_r + 0.8 * s).min(radius_budget);
        let focus_x = fit_thumb_x(thumb_x + (0.5 - rail) * s, shadow_r);
        sp.circle_filled(pos2(focus_x, cy), shadow_r, QamPalette::HANDLE_SHADOW);
        sp.circle_filled(pos2(focus_x, cy), focus_r, QamPalette::WHITE);
        let border = (1.4 * s).max(1.0).min(focus_r);
        if border > 0.0 {
            sp.circle_stroke(
                pos2(focus_x, cy),
                (focus_r - 0.7 * s).clamp(border * 0.5, focus_r - border * 0.5),
                Stroke::new(border, QamPalette::TOGGLE_FOCUS_BORDER),
            );
        }
    } else {
        // Subtle inner drop shadow clipped inside track (zero outer halo or heavy band).
        let shadow_dx = if rail == 1.0 { -0.4 * s } else if rail == 0.0 { 0.3 * s } else { (0.3 - 0.7 * rail) * s };
        sp.with_clip_rect(toggle_rect.intersect(clip)).circle_filled(
            pos2(thumb_x + shadow_dx, cy),
            thumb_r,
            Color32::from_rgba_unmultiplied(0, 0, 0, 28),
        );
        let thumb_r = thumb_r.min(radius_budget);
        sp.circle_filled(pos2(fit_thumb_x(thumb_x, thumb_r), cy), thumb_r, QamPalette::WHITE);
    }

    if show_separator && !focused {
        paint_row_separator(p, content_span_x, row_rect.bottom(), s);
    }
}

/// Paint a full-width QAM action button (`268 x 40 CSS px`, `r=2px`).
pub fn paint_qam_action_button(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    label: &str,
    focused: bool,
    scale: f32,
) {
    paint_qam_action_button_sep(p, row_rect, content_span_x, label, focused, false, scale);
}

fn paint_qam_action_button_sep(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    label: &str,
    focused: bool,
    show_separator: bool,
    scale: f32,
) {
    let s = sanitize_scale(scale);
    let clip = row_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let sp = p.with_clip_rect(clip);
    if focused {
        // Outer full-pane subtle wrapper highlight matching qam.performance.basic-view.png.
        sp.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }
    let btn_h = (ACTION_BUTTON_HEIGHT_CSS * s).min(row_rect.height());
    let btn = Rect::from_min_max(
        pos2(content_span_x.min, row_rect.center().y - btn_h * 0.5),
        pos2(content_span_x.max, row_rect.center().y + btn_h * 0.5),
    );
    let (bg, fg) = if focused {
        // Official `/zoo/buttons` focused shadow `0 4px 4px rgba(0,0,0,0.25)` (non-overlapping smooth fade).
        let strips: [(f32, f32, u8); 5] = [
            (0.0, 2.2, 54),
            (2.2, 3.6, 46),
            (3.6, 4.9, 32),
            (4.9, 6.2, 18),
            (6.2, 7.4, 8),
        ];
        for (y0, y1, alpha) in strips {
            let sr = Rect::from_min_max(
                pos2(btn.left(), btn.bottom() + y0 * s),
                pos2(btn.right(), btn.bottom() + y1 * s),
            );
            sp.rect_filled(sr, CornerRadius::ZERO, Color32::from_black_alpha(alpha));
        }
        (QamPalette::WHITE, QamPalette::BUTTON_FOCUSED_INK)
    } else {
        (QamPalette::SURFACE_15, QamPalette::FIELD_LABEL_INK)
    };
    sp.rect_filled(btn, corner_radius(2.0 * s), bg);
    sp.text(btn.center() + vec2(0.5 * s, -1.4 * s), Align2::CENTER_CENTER, label, font_regular(16.0 * s), fg);
    if show_separator && !focused {
        paint_row_separator(p, content_span_x, row_rect.bottom(), s);
    }
}

/// Pure soundtrack card geometry shared by the visible art and input host.
#[derive(Clone, Copy)]
pub struct SoundtrackCardLayout {
    pub title: Rect,
    subtitle: Option<Rect>,
    pub controls: [Rect; 3],
}

impl SoundtrackCardLayout {
    pub fn new(card: Rect, scale: f32, with_album: bool) -> Option<Self> {
        if !rect_is_finite(card) || !card.is_positive() {
            return None;
        }
        let s = sanitize_scale(scale);
        let inset = (10.0 * s).min(card.width() * 0.10);
        let left = card.left() + inset;
        let right = card.right() - inset;
        let gap = (6.0 * s).min((right - left) * 0.12);
        let width = (right - left - 2.0 * gap) / 3.0;
        let title_bottom = card.top() + card.height() * if with_album { 0.62 } else { 0.44 };
        let top = title_bottom + if with_album { (4.0 * s).min(card.height() * 0.04) } else { 0.0 };
        let bottom = card.bottom() - (8.0 * s).min(card.height() * 0.12);
        let inset_top = if with_album { (4.0 * s).min(card.height() * 0.04) } else { 0.0 };
        let title = Rect::from_min_max(pos2(left, card.top() + inset_top), pos2(right, title_bottom));
        let subtitle = with_album.then(|| {
            Rect::from_min_max(pos2(left, title.top() + title.height() * 0.55), title.max)
        });
        let controls = std::array::from_fn(|i| {
            let x = left + i as f32 * (width + gap);
            let end = if i == 2 { right } else { x + width };
            Rect::from_min_max(pos2(x, top), pos2(end, bottom))
        });
        Some(Self { title, subtitle, controls })
    }

    /// Official CurrentTrack Art: 64 CSS square, 6 CSS gap. Shrink only
    /// when the title row cannot keep a useful text column. The detail and
    /// transport hit rectangles never depend on asynchronous artwork.
    pub fn cover_rect(self, scale: f32) -> Option<Rect> {
        self.subtitle?;
        let s = sanitize_scale(scale);
        let gap = (6.0 * s).min(self.title.width() * 0.08);
        let text_min = (88.0 * s).min(self.title.width() * 0.55);
        let side = (64.0 * s).min(self.title.height())
            .min(self.title.width() - gap - text_min);
        if !side.is_finite() || side < 20.0 * s { return None; }
        Some(Rect::from_min_size(
            pos2(self.title.left(), self.title.center().y - side * 0.5),
            vec2(side, side),
        ))
    }
}

fn soundtrack_cover_uv(texture: egui::load::SizedTexture) -> Option<Rect> {
    let size = texture.size;
    if !size.x.is_finite() || !size.y.is_finite() || size.x <= 0.0 || size.y <= 0.0 {
        return None;
    }
    let crop = size.x.min(size.y);
    let half = vec2(crop / size.x, crop / size.y) * 0.5;
    Some(Rect::from_center_size(pos2(0.5, 0.5), half * 2.0))
}

#[derive(Clone, Copy)]
pub struct SoundtrackControlVisual {
    pub glyph: &'static str,
    pub available: bool,
    pub focused: bool,
}

fn soundtrack_label_inner(rect:Rect,scale:f32,lines:usize)->Rect {
    let pad = if lines == 1 { 0.0 } else { (5.0 * scale).min(rect.width() * 0.12) };
    rect.shrink2(vec2(pad,0.0))
}
fn soundtrack_label_layout(
    p: &Painter, rect: Rect, label: &str, scale: f32, size: f32, lines: usize, ink: Color32,
) -> Option<(Rect, Pos2, std::sync::Arc<egui::Galley>)> {
    let inner = soundtrack_label_inner(rect,scale,lines);
    if !rect_is_finite(inner) || !inner.is_positive() || label.is_empty() {
        return None;
    }

    let ppp = p.ctx().pixels_per_point();
    if !ppp.is_finite() || ppp <= 0.0 {
        return None;
    }
    let font_size = size * scale;
    // The lane is fixed, not a width negotiation with a UI layout pass.
    // Do not let epaint's GUI rounding add its normal half-point wrap slack.
    // Measure physical glyph ink as well as the galley's logical rectangle:
    // side bearings, overflow glyphs and pixel snapping can otherwise turn
    // an apparently fitting run into clipped or entirely omitted metadata.
    for font_size in [font_size, font_size * 0.875, font_size * 0.75] {
        for max_rows in (1..=lines).rev() {
            for reserve_px in [0.0, 2.0] {
                let wrap_width = inner.width() - reserve_px / ppp;
                if wrap_width <= 0.0 {
                    continue;
                }
                let mut job = egui::text::LayoutJob::default();
                job.round_output_to_gui = false;
                job.wrap.max_width = wrap_width;
                job.wrap.max_rows = max_rows;
                job.wrap.break_anywhere = true;
                job.wrap.overflow_character = Some('\u{2026}');
                job.append(label, 0.0, egui::text::TextFormat {
                    font_id: font_regular(font_size), color: ink, ..Default::default()
                });
                let text = p.layout_job(job);
                if !text.mesh_bounds.is_positive() {
                    continue;
                }
                let bounds = Rect::from_min_size(Pos2::ZERO, text.size()).union(text.mesh_bounds);
                let min_x = ((inner.left() - bounds.left()) * ppp).ceil();
                let max_x = ((inner.right() - bounds.right()) * ppp).floor();
                let min_y = ((inner.top() - bounds.top()) * ppp).ceil();
                let max_y = ((inner.bottom() - bounds.bottom()) * ppp).floor();
                if min_x <= max_x && min_y <= max_y {
                    let centered_y = ((inner.center().y - text.size().y * 0.5) * ppp).round();
                    let origin = pos2(min_x / ppp, centered_y.clamp(min_y, max_y) / ppp);
                    return Some((inner, origin, text));
                }
            }
        }
    }
    None
}

/// Dwell at both ends and traverse a single bounded span. No wrap jump or
/// second copy can leave the card lane; elapsed time comes from its live host.
fn soundtrack_reveal_distance(overflow: f32, scale: f32, elapsed: f64) -> f32 {
    if !overflow.is_finite() || overflow <= 0.0 || !elapsed.is_finite() || elapsed < 0.0 {
        return 0.0;
    }
    let speed = f64::from(40.0 * sanitize_scale(scale));
    let travel = f64::from(overflow) / speed;
    let dwell = 0.75;
    let phase = elapsed.rem_euclid(2.0 * (dwell + travel));
    let distance = if phase < dwell { 0.0 }
        else if phase < dwell + travel { (phase - dwell) * speed }
        else if phase < 2.0 * dwell + travel { f64::from(overflow) }
        else { f64::from(overflow) - (phase - 2.0 * dwell - travel) * speed };
    (distance as f32).clamp(0.0, overflow)
}

fn soundtrack_reveal_layout(p: &Painter, inner: Rect, label: &str, scale: f32, size: f32,
    ink: Color32, elapsed: f64) -> Option<(Pos2, std::sync::Arc<egui::Galley>)> {
    let ppp = p.ctx().pixels_per_point();
    if !ppp.is_finite() || ppp <= 0.0 || !elapsed.is_finite() { return None; }
    let label=if label.contains(['\r','\n']) {std::borrow::Cow::Owned(label.replace(['\r','\n']," "))}
        else{std::borrow::Cow::Borrowed(label)};
    for size in [size * scale, size * scale * 0.875, size * scale * 0.75] {
        // Unlike the static fallback, measure the complete unellipsized line.
        let mut job = egui::text::LayoutJob::default();
        job.round_output_to_gui = false;
        job.append(label.as_ref(), 0.0, egui::text::TextFormat {
            font_id: font_regular(size), color: ink, ..Default::default()
        });
        let text = p.layout_job(job);
        if text.elided || text.rows.len() != 1 || !text.mesh_bounds.is_positive() { continue; }
        let bounds = Rect::from_min_size(Pos2::ZERO, text.size()).union(text.mesh_bounds);
        let min_y = ((inner.top() - bounds.top()) * ppp).ceil();
        let max_y = ((inner.bottom() - bounds.bottom()) * ppp).floor();
        if min_y > max_y { continue; }
        let start = ((inner.left() - bounds.left()) * ppp).ceil();
        let end = ((inner.right() - bounds.right()) * ppp).floor();
        let overflow = (start - end) / ppp;
        // No animation if the complete line fits (including ink bearings).
        if overflow <= 1.0 / ppp { return None; }
        let distance = soundtrack_reveal_distance(overflow, scale, elapsed);
        let x = (start - distance * ppp).round().clamp(end, start) / ppp;
        let y = ((inner.center().y - text.size().y * 0.5) * ppp).round().clamp(min_y, max_y) / ppp;
        return Some((pos2(x, y), text));
    }
    None
}

fn paint_soundtrack_label(
    p: &Painter, rect: Rect, label: &str, scale: f32, size: f32, lines: usize, ink: Color32,
    reveal_elapsed: Option<f64>,
) -> bool {
    let inner=soundtrack_label_inner(rect,scale,lines);
    if !rect_is_finite(inner) || !inner.is_positive() || label.is_empty(){return false;}
    let visible = p.clip_rect().intersect(inner);
    // A covered row is not a live marquee. Keep the static ancestor-clipped
    // layout, and never wake the host to animate text the player cannot see.
    if visible.contains_rect(inner) && let Some(elapsed) = reveal_elapsed
        && let Some((origin, text)) = soundtrack_reveal_layout(p, inner, label, scale, size, ink, elapsed) {
        p.with_clip_rect(visible).galley(origin, text, ink);
        return true;
    }
    // Ancestor clipping does not change the chosen wrap, order or anchor.
    let Some((_,origin,text))=soundtrack_label_layout(p,rect,label,scale,size,lines,ink) else{return false;};
    if visible.is_positive() && visible.intersect(text.mesh_bounds.translate(origin.to_vec2())).is_positive() {
        p.with_clip_rect(visible).galley(origin, text, ink);
    }
    false
}

/// No session, audio, input or app dependencies: the host supplies only the
/// currently observed title and the affordances for that observation.
pub fn paint_soundtrack_card(
    painter: &Painter,
    card: Rect,
    layout: SoundtrackCardLayout,
    title: &str,
    album: Option<&str>,
    cover: Option<egui::load::SizedTexture>,
    summary_focused: bool,
    controls: [SoundtrackControlVisual; 3],
    scale: f32,
    reveal_elapsed: Option<f64>,
) -> bool {
    let clip = card.intersect(painter.clip_rect());
    if !clip.is_positive() {
        return false;
    }
    let reveal_elapsed = reveal_elapsed.filter(|_| summary_focused);
    let mut reveal_active = false;
    let p = painter.with_clip_rect(clip);
    let s = sanitize_scale(scale);
    p.rect_filled(card, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    if let (Some(album), Some(subtitle)) = (album, layout.subtitle) {
        let (bg, ink) = if summary_focused {
            (QamPalette::WHITE, QamPalette::BUTTON_FOCUSED_INK)
        } else {
            (QamPalette::SURFACE_15, QamPalette::FIELD_LABEL_INK)
        };
        p.rect_filled(layout.title, corner_radius(2.0 * s), bg);
        let title_rect = Rect::from_min_max(layout.title.min, pos2(layout.title.right(), subtitle.top()));
        let (first, second) = if let Some((texture, art, uv)) = cover.zip(layout.cover_rect(s))
            .and_then(|(texture, art)| soundtrack_cover_uv(texture).map(|uv| (texture, art, uv)))
        {
            let gap = (6.0 * s).min(layout.title.width() * 0.08);
            let text_left = art.right() + gap;
            p.with_clip_rect(clip.intersect(layout.title)).image(texture.id, art, uv, Color32::WHITE);
            (Rect::from_min_max(pos2(text_left, title_rect.top()), title_rect.max),
             Rect::from_min_max(pos2(text_left, subtitle.top()), subtitle.max))
        } else {
            // Pending, missing or invalid cover has the same semantic order
            // and typography, with the full text width and no fake art.
            (title_rect, subtitle)
        };
        // The observed album-first hierarchy is invariant under async cover
        // completion. The narrower secondary row always uses measured fit.
        reveal_active |= paint_soundtrack_label(&p, first, album, s, 16.0, 2, ink, reveal_elapsed);
        reveal_active |= paint_soundtrack_label(&p, second, title, s, 14.0, 2, ink.gamma_multiply(0.7), reveal_elapsed);
    } else {
        reveal_active |= paint_soundtrack_label(&p, layout.title, title, s, 16.0, 1, QamPalette::FIELD_LABEL_INK, reveal_elapsed);
    }
    for (rect, control) in layout.controls.into_iter().zip(controls) {
        let (bg, fg) = match (control.available, control.focused) {
            (true, true) => (QamPalette::WHITE, QamPalette::BUTTON_FOCUSED_INK),
            (true, false) => (QamPalette::SURFACE_15, QamPalette::FIELD_LABEL_INK),
            (false, _) => (
                QamPalette::SURFACE_15.gamma_multiply(0.55),
                QamPalette::FIELD_LABEL_INK.gamma_multiply(0.45),
            ),
        };
        let control_clip = clip.intersect(rect);
        if control_clip.is_positive() {
            let item = p.with_clip_rect(control_clip);
            item.rect_filled(rect, corner_radius(2.0 * s), bg);
            item.text(rect.center(), Align2::CENTER_CENTER, control.glyph, font_regular(18.0 * s), fg);
        }
    }
    reveal_active
}


#[test]
fn w52_soundtrack_cover_geometry_is_square_and_never_owns_transport() {
    for (scale, width) in [(1.0, 268.0), (1.42, 381.0), (1.5, 157.0), (1.5, 268.0)] {
        let card = Rect::from_min_size(pos2(40.0, 50.0), vec2(width, 138.0 * scale));
        let layout = SoundtrackCardLayout::new(card, scale, true).unwrap();
        let art = layout.cover_rect(scale).unwrap();
        assert!(layout.title.contains_rect(art));
        assert!((art.width() - art.height()).abs() < 0.001);
        assert!(art.width() <= 64.0 * scale + 0.001);
        assert!(layout.title.right() - art.right() > 20.0 * scale);
        assert!(layout.controls.iter().all(|r| !r.intersects(art)));
        assert!(SoundtrackCardLayout::new(card, scale, false).unwrap().cover_rect(scale).is_none());
    }
    let landscape = egui::load::SizedTexture::new(egui::TextureId::User(31), vec2(16.0, 8.0));
    let portrait = egui::load::SizedTexture::new(egui::TextureId::User(32), vec2(8.0, 16.0));
    assert_eq!(soundtrack_cover_uv(landscape), Some(Rect::from_min_max(pos2(0.25, 0.0), pos2(0.75, 1.0))));
    assert_eq!(soundtrack_cover_uv(portrait), Some(Rect::from_min_max(pos2(0.0, 0.25), pos2(1.0, 0.75))));
    assert!(soundtrack_cover_uv(egui::load::SizedTexture::new(egui::TextureId::User(33), vec2(0.0, 8.0))).is_none());
}

#[test]
fn m29v_soundtrack_card_metadata_order_and_galley_fit_with_and_without_cover() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    // Silent synthetic color metadata/art, never a real album or audio.
    let art = ctx.load_texture("synthetic cover", egui::ColorImage::filled([8, 8], Color32::BLUE),
        egui::TextureOptions::NEAREST);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0));
    for scale in [1.0, 1.42, 1.5] {
        for width in [157.0, 268.0, 381.0] {
            let card = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, 138.0 * scale));
            let layout = SoundtrackCardLayout::new(card, scale, true).unwrap();
            let subtitle = layout.subtitle.unwrap();
            for (album,title) in [
                ("Synthetic lengthy album name for clipping", "Synthetic lengthy track name with many words"),
                ("\u{5408}\u{6210}\u{4e13}\u{8f91}\u{957f}\u{6807}\u{9898}\u{6587}\u{5b57}\u{7ec3}\u{4e60}\u{4e0d}\u{88ab}\u{622a}\u{65ad}",
                 "\u{5408}\u{6210}\u{97f3}\u{8f68}\u{957f}\u{6807}\u{9898}\u{4e24}\u{884c}\u{6587}\u{5b57}\u{4e0d}\u{88ab}\u{622a}\u{65ad}"),
                ("\u{0414}\u{043b}\u{0438}\u{043d}\u{043d}\u{044b}\u{0439} \u{0430}\u{043b}\u{044c}\u{0431}\u{043e}\u{043c} \u{043f}\u{0440}\u{043e}\u{0431}\u{0430} \u{0442}\u{0435}\u{043a}\u{0441}\u{0442}\u{0430}",
                 "\u{0414}\u{043b}\u{0438}\u{043d}\u{043d}\u{044b}\u{0439} \u{0442}\u{0440}\u{0435}\u{043a} \u{043f}\u{0440}\u{043e}\u{0431}\u{0430} \u{0442}\u{0435}\u{043a}\u{0441}\u{0442}\u{0430}"),
                ("Album synth\u{00e9}tique intitul\u{00e9} particuli\u{00e8}rement long",
                 "Piste synth\u{00e9}tique avec des mots particuli\u{00e8}rement longs"),
            ] {
                for cover in [None, Some(egui::load::SizedTexture::from_handle(&art)), None] {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        paint_soundtrack_card(ui.painter(), card, layout, title, Some(album), cover, false,
                            [SoundtrackControlVisual { glyph: ">", available: true, focused: false }; 3], scale, None);
                    });
                    textures.with_frame(&mut out, |cache, output| {
                        let mut positions = Vec::new();
                        for shape in &output.shapes {
                            if let Shape::Text(text) = &shape.shape {
                                let label = text.galley.text();
                                if label == album || label == title {
                                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                                    assert!(shape.clip_rect.expand(0.01).contains_rect(bounds),
                                        "painted metadata galley must fit, width={width} scale={scale}");
                                    assert!(text.galley.size().y <= shape.clip_rect.height() + 0.01);
                                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                                    assert!(ink.is_positive() && shape.clip_rect.expand(0.01).contains_rect(ink));
                                    assert!((1..=2).contains(&text.galley.rows.len()));
                                    assert!(text.galley.rows.iter().flat_map(|row| &row.glyphs)
                                        .any(|glyph| !glyph.chr.is_whitespace() && glyph.chr != '\u{2026}'),
                                        "metadata retains readable text, not just an overflow marker");
                                    let primitives = ctx.tessellate(vec![shape.clone()], output.pixels_per_point);
                                    assert!(!primitives.is_empty(), "painted metadata produces glyph geometry");
                                    for primitive in primitives {
                                        let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive
                                            else { panic!("metadata must tessellate into glyph meshes"); };
                                        assert!(!mesh.vertices.is_empty() && !mesh.indices.is_empty());
                                        assert!(cache.image(mesh.texture_id).is_some(), "glyph atlas was uploaded");
                                        assert!(mesh.vertices.iter().all(|v| primitive.clip_rect.expand(0.01).contains(v.pos)),
                                            "tessellated metadata must fit its clip, width={width} scale={scale}");
                                    }
                                    positions.push((label, bounds));
                                }
                            }
                        }
                        assert_eq!(positions.len(), 2,
                            "both metadata lanes required, width={width} scale={scale} cover={}", cover.is_some());
                        assert_eq!(positions[0].0, album);
                        assert_eq!(positions[1].0, title);
                        assert!(positions[0].1.bottom() <= subtitle.top()+0.01
                            && positions[1].1.top() >= subtitle.top()-0.01);
                        if cover.is_some() { assert!(cache.image(art.id()).is_some()); }
                    });
                }
            }
        }
    }
    // An ancestor scissor may hide a whole metadata lane. It must not move
    // the surviving label or squeeze its layout into the exposed sliver.
    let card = Rect::from_min_size(pos2(20.25, 20.75), vec2(157.0, 207.0));
    let layout = SoundtrackCardLayout::new(card, 1.5, true).unwrap();
    let subtitle = layout.subtitle.unwrap();
    let album = "Synthetic longer album caption";
    let title = "Synthetic longer track caption";
    let mut reference = None;
    for ancestor in [screen, Rect::from_min_max(
        screen.min, pos2(layout.title.center().x, subtitle.top()),
    )] {
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
        let mut out = ctx.run_ui(input, |ui| {
            paint_soundtrack_card(&ui.painter().with_clip_rect(ancestor), card, layout, title,
                Some(album), None, false,
                [SoundtrackControlVisual { glyph: ">", available: true, focused: false }; 3], 1.5, None);
        });
        textures.with_frame(&mut out, |_, output| {
            let metadata: Vec<_> = output.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Text(t) if [album, title].contains(&t.galley.text()) => Some((t, s.clip_rect)),
                _ => None,
            }).collect();
            if ancestor == screen {
                assert_eq!(metadata.len(), 2);
                reference = Some((metadata[0].0.pos, metadata[0].0.galley.size(), metadata[0].1));
            } else {
                assert_eq!(metadata.len(), 1, "fully occluded track must not paint");
                let (text, clip) = metadata[0];
                let (pos, size, full_clip) = reference.expect("reference album was painted");
                assert_eq!(text.galley.text(), album);
                assert_eq!((text.pos, text.galley.size()), (pos, size), "clipping must not reflow");
                assert_eq!(clip, full_clip.intersect(ancestor));
            }
        });
    }
}

#[test]
fn w53_soundtrack_title_focus_reveals_full_metadata_inside_lane_scissors() {
    // Offline synthetic strings and solid cover; no soundtrack source is used.
    let ctx=egui::Context::default();
    // The shared painter also compiles in the standalone headless crate.
    // Use its checked-in proportional and CJK fixtures without a desktop UI dependency.
    let mut fonts=egui::FontDefinitions::default();
    fonts.font_data.insert("qam-test-regular".into(),egui::FontData::from_static(
        include_bytes!("../../../../../../crates/ui/assets/fonts/Inter-Regular.ttf")).into());
    fonts.font_data.insert("qam-test-cjk".into(),egui::FontData::from_static(
        include_bytes!("../sort_font_w52/DroidSansFallback-W52.ttf")).into());
    let fallback=fonts.families.entry(FontFamily::Proportional).or_default();
    fallback.insert(0,"qam-test-regular".into());
    fallback.push("qam-test-cjk".into());
    ctx.set_fonts(fonts);
    let mut textures=crate::test_textures::FrameTextures::default();
    let art=ctx.load_texture("synthetic title geometry",egui::ColorImage::filled([8,8],Color32::BLUE),egui::TextureOptions::NEAREST);
    let screen=Rect::from_min_size(Pos2::ZERO,vec2(800.0,500.0));
    for scale in [1.0,1.42,1.5] {
        for width in [157.0,268.0,381.0] {
            let card=Rect::from_min_size(pos2(20.25,20.75),vec2(width,138.0*scale));
            let layout=SoundtrackCardLayout::new(card,scale,true).unwrap();
            let subtitle=layout.subtitle.unwrap();
            let cover_rect=layout.cover_rect(scale).unwrap();
            let synth=[
                ("Synthetic album with unusually lengthy invented descriptive text", "Synthetic track with additional invented descriptive text"),
                ("合成专辑测试标题与文字裁剪缩放演示长文字", "合成曲目测试标题与文字裁剪缩放演示长文字"),
                ("Длинный синтетический альбом для проверки текста", "Длинная синтетическая дорожка для проверки текста"),
                ("Álbum sintético de título excepcionalmente largo", "Pista sintética de título excepcionalmente largo"),
            ];
            for (album,title) in synth {
                let album=album.repeat(3);let title=title.repeat(3);
                for cover in [None,Some(egui::load::SizedTexture::from_handle(&art))] {
                    let mut start=None;
                    for (focused,elapsed) in [(false,None),(true,Some(0.0)),(true,Some(1.75)),(false,Some(1.75))] {
                        let mut moving=false;
                        let mut raw=egui::RawInput{screen_rect:Some(screen),..Default::default()};
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(scale);
                        let mut out=ctx.run_ui(raw,|ui| {
                            moving=paint_soundtrack_card(ui.painter(),card,layout,&title,Some(&album),cover,
                                focused,[SoundtrackControlVisual{glyph:">",available:true,focused:false};3],scale,elapsed);
                        });
                        textures.with_frame(&mut out,|frame,output| {
                            assert_eq!(moving,focused,"long text must reveal only when focused: width={width} scale={scale}");
                            let mut positions=Vec::new();
                            for shape in &output.shapes {
                                let Shape::Text(text)=&shape.shape else{continue;};
                                let label=text.galley.text();
                                if label!=album && label!=title {continue;}
                                let lane=if label==album {
                                    Rect::from_min_max(layout.title.min,pos2(layout.title.right(),subtitle.top()))
                                }else{subtitle};
                                assert!(lane.expand(0.01).contains_rect(shape.clip_rect));
                                if cover.is_some(){assert!(shape.clip_rect.left()>cover_rect.right());}
                                assert!(layout.controls.iter().all(|r|!r.intersects(shape.clip_rect)));
                                let ink=text.galley.mesh_bounds.translate(text.pos.to_vec2());
                                assert!(ink.top()>=shape.clip_rect.top()-0.01 && ink.bottom()<=shape.clip_rect.bottom()+0.01);
                                if focused {assert!(!text.galley.elided);assert_eq!(text.galley.rows.len(),1);}
                                else {assert!(shape.clip_rect.expand(0.01).contains_rect(ink));}
                                // The production epaint tessellator provides the exact scissor
                                // consumed by rasterizers. Check it on every glyph mesh, not
                                // just against the logical galley bounds. Scrolling vertices
                                // may span the lane but cannot paint beyond this scissor.
                                let primitives=ctx.tessellate(vec![shape.clone()],output.pixels_per_point);
                                assert!(!primitives.is_empty());
                                for primitive in primitives {
                                    assert_eq!(primitive.clip_rect,shape.clip_rect);
                                    let egui::epaint::Primitive::Mesh(mesh)=primitive.primitive else{panic!("glyph mesh")};
                                    assert!(!mesh.indices.is_empty());
                                    assert!(frame.image(mesh.texture_id).is_some());
                                    assert!(mesh.vertices.iter().all(|v|v.pos.x.is_finite()&&v.pos.y.is_finite()));
                                    assert!(mesh.calc_bounds().intersect(primitive.clip_rect).is_positive());
                                }
                                positions.push((label,text.pos.x));
                            }
                            assert_eq!(positions.len(),2);
                            assert_eq!(positions[0].0,album);assert_eq!(positions[1].0,title);
                            if focused && elapsed==Some(0.0){start=Some([positions[0].1,positions[1].1]);}
                            if focused && elapsed==Some(1.75){
                                let initial=start.expect("start painted");
                                assert!(positions[0].1<initial[0]-1.0 && positions[1].1<initial[1]-1.0);
                            }
                            if cover.is_some(){assert!(frame.image(art.id()).is_some());}
                        });
                    }
                }
            }
        }
    }
    // Both travel ends stay bounded; fitting and covered rows return no wake.
    assert_eq!(soundtrack_reveal_distance(80.0,1.0,0.0),0.0);
    assert_eq!(soundtrack_reveal_distance(80.0,1.0,2.9),80.0);
    assert_eq!(soundtrack_reveal_distance(80.0,1.0,5.5),0.0);
    for elapsed in [0.0,0.7,0.8,1.5,2.75,3.0,4.5,100_000.0] {
        assert!((0.0..=80.0).contains(&soundtrack_reveal_distance(80.0,1.0,elapsed)));
    }
    let card=Rect::from_min_size(pos2(20.0,20.0),vec2(381.0,138.0));
    let layout=SoundtrackCardLayout::new(card,1.0,true).unwrap();
    for (album,title,clip) in [("A","B",screen),("Synthesized long album text with an exceptionally long description","Synthesized long track name with additional long description",Rect::from_min_max(screen.min,pos2(layout.title.center().x,screen.bottom())))] {
        let mut moving=true;
        let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui| {
            moving=paint_soundtrack_card(&ui.painter().with_clip_rect(clip),card,layout,title,Some(album),None,true,
                [SoundtrackControlVisual{glyph:">",available:true,focused:false};3],1.0,Some(1.75));
        });
        textures.finish(&mut out);
        assert!(!moving);
    }
}

#[test]
fn w52_soundtrack_cover_paints_only_current_synthetic_texture_and_clips() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let old = ctx.load_texture(
        "old album red block", egui::ColorImage::filled([8, 16], Color32::RED),
        egui::TextureOptions::NEAREST);
    let new = ctx.load_texture(
        "new album blue block", egui::ColorImage::filled([16, 8], Color32::BLUE),
        egui::TextureOptions::NEAREST);
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(550.0, 500.0));
    for (scale, width) in [(1.0, 268.0), (1.42, 381.0), (1.5, 157.0), (1.5, 268.0)] {
        let card = Rect::from_min_size(pos2(40.0, 50.0), vec2(width, 138.0 * scale));
        let layout = SoundtrackCardLayout::new(card, scale, true).unwrap();
        let art = layout.cover_rect(scale).unwrap();
        for (texture, wanted) in [
            (Some(egui::load::SizedTexture::from_handle(&old)), Some(old.id())),
            (None, None), // a missing/revoked readback has no lingering texture
            (Some(egui::load::SizedTexture::from_handle(&new)), Some(new.id())),
        ] {
            let clip = Rect::from_min_max(screen.min, pos2(art.center().x, screen.bottom()));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_soundtrack_card(&ui.painter().with_clip_rect(clip), card, layout,
                    "Synthetic track", Some("Synthetic album"), texture, false,
                    [SoundtrackControlVisual { glyph: ">", available: true, focused: false }; 3], scale, None);
            });
            textures.with_frame(&mut out, |frame, out| {
                let mut ids = Vec::new();
                for clipped in &out.shapes {
                    if let Shape::Mesh(mesh) = &clipped.shape
                        && (mesh.texture_id == old.id() || mesh.texture_id == new.id())
                    {
                        assert_eq!(clipped.clip_rect, clip.intersect(layout.title));
                        assert!(mesh.vertices.iter().all(|vertex| art.expand(0.001).contains(vertex.pos)));
                        ids.push(mesh.texture_id);
                    }
                }
                assert_eq!(ids, wanted.into_iter().collect::<Vec<_>>());
                if let Some(id) = wanted {
                    let image = frame.image(id).expect("selected album texture uploaded");
                    let (size, ink) = if id == old.id() { ([8, 16], Color32::RED) } else { ([16, 8], Color32::BLUE) };
                    assert_eq!(image.size, size);
                    assert!(image.pixels.iter().all(|pixel| *pixel == ink));
                }
            });
        }
    }
}

const PROFILE_DROPDOWN_ROW_CSS: f32 = 86.0;
const PROFILE_DROPDOWN_FACE_TOP_CSS: f32 = 36.0;
const PROFILE_DROPDOWN_FACE_HEIGHT_CSS: f32 = 40.0;
const PROFILE_DROPDOWN_TAIL_CSS: f32 = 10.0;

struct ProfileDropdownColumns {
    title: Rangef,
    face: Rangef,
    value: Rangef,
    chevron_x: f32,
    chevron_scale: f32,
}

fn profile_dropdown_columns(
    row: Rangef, content: Rangef, s: f32,
) -> Option<ProfileDropdownColumns> {
    let title = Rangef::new(row.min.max(content.min), row.max.min(content.max));
    let face_width = (title.span() + 2.2 * s).min(row.span() - (27.0 * s).min(row.span() * 0.4))
        .min(row.max - title.min);
    if !(title.span() > 1.0 && face_width > 1.0) {
        return None;
    }
    let face = Rangef::new(title.min, title.min + face_width);
    let chevron_scale = s.min(face_width / 54.0);
    let chevron_x = face.max - 23.0 * chevron_scale;
    let value = Rangef::new(face.min + (15.5 * s).min(face_width * 0.2),
        chevron_x - 10.0 * chevron_scale);
    Some(ProfileDropdownColumns { title, face, value, chevron_x, chevron_scale })
}

fn profile_dropdown_copy(
    p: &Painter, text: &str, width: f32, s: f32, max_height: Option<f32>,
) -> std::sync::Arc<egui::Galley> {
    let font = font_regular(16.0 * s);
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), Color32::PLACEHOLDER, width);
    job.wrap.break_anywhere = text.split_whitespace().any(|word|
        p.layout_no_wrap(word.to_owned(), font.clone(), Color32::PLACEHOLDER).size().x > width);
    if let Some(height) = max_height {
        let line = p.layout_no_wrap("Ag".to_owned(), font, Color32::PLACEHOLDER).size().y;
        job.wrap.max_rows = (height / line.max(1.0)).floor().max(1.0) as usize;
        job.wrap.overflow_character = Some('\u{2026}');
    }
    p.layout_job(job)
}

struct ProfileDropdownText {
    title: std::sync::Arc<egui::Galley>,
    value: std::sync::Arc<egui::Galley>,
    face_top: f32,
    face_height: f32,
}

impl ProfileDropdownText {
    fn measure(p: &Painter, columns: &ProfileDropdownColumns, label: &str, value: &str, s: f32) -> Self {
        let title = profile_dropdown_copy(p, label, columns.title.span(), s, None);
        let value = profile_dropdown_copy(p, value, columns.value.span(), s, None);
        let face_top = (PROFILE_DROPDOWN_FACE_TOP_CSS * s).max(title.size().y + 4.0 * s);
        let face_height = (PROFILE_DROPDOWN_FACE_HEIGHT_CSS * s).max(value.size().y + 4.0 * s);
        Self { title, value, face_top, face_height }
    }

    fn height(&self, s: f32) -> f32 {
        PROFILE_DROPDOWN_ROW_CSS.max((self.face_top + self.face_height) / s + PROFILE_DROPDOWN_TAIL_CSS)
    }
}

/// The CSS height of the exact painted row. Keep the reference's 86 CSS px
/// when the translated copy fits; grow vertically instead of growing the rail.
pub fn qam_dropdown_row_height(
    p: &Painter, row: Rangef, content: Rangef, label: &str, value: &str, scale: f32,
) -> f32 {
    let s = sanitize_scale(scale);
    profile_dropdown_columns(row, content, s).map_or(PROFILE_DROPDOWN_ROW_CSS, |columns|
        ProfileDropdownText::measure(p, &columns, label, value, s).height(s))
}

fn paint_profile_dropdown_copy(
    p: &Painter, lane: Rect, center_y: f32, text: &str, galley: std::sync::Arc<egui::Galley>,
    s: f32, ink: Color32,
) {
    let visible = lane.intersect(p.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let galley = if galley.size().y > lane.height() + 0.01 {
        // A caller with an undersized row must not borrow another row's
        // space or the indicator lane, even during a clipped scroll frame.
        profile_dropdown_copy(p, text, lane.width(), s, Some(lane.height()))
    } else {
        galley
    };
    let top = (center_y - galley.size().y * 0.5)
        .clamp(lane.top(), (lane.bottom() - galley.size().y).max(lane.top()));
    p.with_clip_rect(visible).galley(pos2(lane.left(), top), galley, ink);
}

/// Paint a QAM dropdown/combobox row (heading, selected value and down indicator).
pub fn paint_qam_dropdown_row(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    label: &str,
    selected_value: &str,
    focused: bool,
    scale: f32,
) {
    paint_qam_dropdown_row_sep(p, row_rect, content_span_x, label, selected_value, focused, false, scale);
}

#[allow(clippy::too_many_arguments)]
fn paint_qam_dropdown_row_sep(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    label: &str,
    selected_value: &str,
    focused: bool,
    show_separator: bool,
    scale: f32,
) {
    let s = sanitize_scale(scale);
    let clip = row_rect.intersect(p.clip_rect());
    if !rect_is_finite(row_rect) || !clip.is_positive() {
        return;
    }
    let row = Rangef::new(row_rect.left(), row_rect.right());
    let Some(columns) = profile_dropdown_columns(row, content_span_x, s) else { return };
    let measured = ProfileDropdownText::measure(p, &columns, label, selected_value, s);
    let sp = p.with_clip_rect(clip);
    if focused {
        sp.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }
    let ink = if focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
    let (face_top, face_height) = if row_rect.height() + 0.01 >= measured.height(s) * s {
        (measured.face_top, measured.face_height)
    } else {
        (PROFILE_DROPDOWN_FACE_TOP_CSS * s, PROFILE_DROPDOWN_FACE_HEIGHT_CSS * s)
    };
    let box_rect = Rect::from_min_size(
        pos2(columns.face.min, row_rect.top() + face_top), vec2(columns.face.span(), face_height),
    );
    // The ordinary one-line label remains centered at the reference +18.8 CSS.
    let title_lane = Rect::from_min_max(pos2(columns.title.min, row_rect.top() + 2.0 * s),
        pos2(columns.title.max, box_rect.top() - 2.0 * s));
    paint_profile_dropdown_copy(&sp, title_lane, row_rect.top() + 18.8 * s, label, measured.title, s, ink);
    let (box_bg, box_fg) = if focused {
        for (dy, alpha) in [(1.5_f32, 34u8), (3.5, 22u8), (5.5, 10u8)] {
            sp.rect_filled(
                box_rect.translate(vec2(0.0, dy * s)),
                corner_radius(2.0 * s),
                Color32::from_black_alpha(alpha),
            );
        }
        (QamPalette::WHITE, QamPalette::BUTTON_FOCUSED_INK)
    } else {
        (QamPalette::SURFACE_15, QamPalette::FIELD_LABEL_INK)
    };
    sp.rect_filled(box_rect, corner_radius(2.0 * s), box_bg);
    let value_lane = Rect::from_min_max(pos2(columns.value.min, box_rect.top() + 2.0 * s),
        pos2(columns.value.max, box_rect.bottom() - 2.0 * s));
    paint_profile_dropdown_copy(&sp, value_lane, box_rect.center().y - 1.0 * s,
        selected_value, measured.value, s, box_fg);
    // Reserve the right lane for the reference down indicator even under zoom.
    let cx = columns.chevron_x;
    let cy = box_rect.center().y + 0.4 * s;
    let c = columns.chevron_scale;
    poly(
        &sp,
        vec![
            pos2(cx - 5.8 * c, cy - 3.0 * c),
            pos2(cx + 5.8 * c, cy - 3.0 * c),
            pos2(cx, cy + 4.0 * c),
        ],
        box_fg,
    );
    if show_separator && !focused {
        paint_row_separator(p, content_span_x, row_rect.bottom(), s);
    }
}

/// Paint the centered SteamOS dropdown modal overlay (`qam.performance-profile-dropdown.default.png`,
/// `/zoo/dropdowns`: optional `rgba(0,0,0,0.85)` scrim, `280 CSS` `#23262e` `r=0` listbox,
/// `48 CSS` rows, pure white focused row `#ffffff` with `#0e141b` ink, crisp 1px dark dividers).
pub fn paint_qam_dropdown_overlay(
    p: &Painter,
    bounds: Rect,
    options: &[&str],
    focused_index: usize,
    paint_scrim: bool,
    scale: f32,
) -> Rect {
    let s = sanitize_scale(scale);
    if !rect_is_finite(bounds) || !bounds.is_positive() || options.is_empty() {
        return Rect::NOTHING;
    }
    let sp = p.with_clip_rect(bounds.intersect(p.clip_rect()));
    if paint_scrim {
        sp.rect_filled(bounds, 0.0, QamPalette::MODAL_SCRIM);
    }
    let box_w = (280.0 * s).min(bounds.width() * 0.90);
    let row_h = 48.0 * s;
    let total_h = (options.len() as f32 * row_h).min(bounds.height() * 0.85);
    // Centered horizontally and optically shifted `-13.5 CSS` (`y=384..658` @ 1080p) matching SteamOS modal dialog.
    let center = pos2(bounds.center().x, bounds.center().y - 13.5 * s);
    let list_rect = Rect::from_center_size(center, vec2(box_w, total_h));
    sp.rect_filled(list_rect, CornerRadius::ZERO, QamPalette::CARD_BG);
    let ppp = p.ctx().pixels_per_point().max(1.0);
    let mut y = list_rect.top();
    for (idx, &label) in options.iter().enumerate() {
        let row = Rect::from_min_size(pos2(list_rect.left(), y), vec2(box_w, row_h)).intersect(list_rect);
        if row.is_positive() {
            let focused = idx == focused_index;
            let (bg, fg) = if focused {
                (QamPalette::WHITE, QamPalette::PANEL_BG)
            } else {
                (QamPalette::CARD_BG, QamPalette::FIELD_SUBTEXT_INK)
            };
            sp.rect_filled(row, CornerRadius::ZERO, bg);
            sp.text(
                pos2(row.left() + 14.0 * s, row.center().y),
                Align2::LEFT_CENTER,
                label,
                font_regular(16.0 * s),
                fg,
            );
            if idx + 1 < options.len() && !focused && idx + 1 != focused_index {
                let div_y = ((row.bottom() * ppp - 0.55).floor() + 0.5) / ppp;
                sp.line_segment(
                    [pos2(row.left(), div_y), pos2(row.right(), div_y)],
                    Stroke::new(1.0 / ppp, QamPalette::PANEL_BG),
                );
            }
        }
        y += row_h;
    }
    list_rect
}

/// The resolved battery ink shared by the live read-only row and the QAM painter.
/// This does not own hardware sampling, focus, or tooltip input.
pub(crate) struct BatterySummary<'a> {
    pub(crate) label: &'a str,
    pub(crate) level: Option<f32>,
    pub(crate) fill: Color32,
    pub(crate) ink: Color32,
    pub(crate) lightning: bool,
}

pub(crate) fn paint_battery_summary(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    scale: f32,
    state: &BatterySummary<'_>,
) {
    let clip = row_rect.intersect(p.clip_rect());
    let span = content_span_x.span();
    if !clip.is_positive() || !span.is_finite() || span <= 0.0 {
        return;
    }
    let s = sanitize_scale(scale);
    let u = s.min(row_rect.height() / 60.0);
    let sp = p.with_clip_rect(clip);
    // Align on the same divider even though the live and reference hosts
    // give this summary different row heights. Official 1080p: icon
    // is 24x40 CSS including tip, with a 36 CSS regular-weight status.
    let bat_w = (23.8 * u).min(span * 0.23);
    let bat_h = 37.0 * u;
    let bat_x = content_span_x.min;
    let bat_y = row_rect.bottom() - 47.0 * u;
    let tip = Rect::from_min_size(
        pos2(bat_x + bat_w * 0.32, bat_y - 3.0 * u),
        vec2(bat_w * 0.36, 3.0 * u),
    );
    sp.rect_filled(tip, 0.0, QamPalette::WHITE);
    let body = Rect::from_min_size(pos2(bat_x, bat_y), vec2(bat_w, bat_h));
    let rim = (1.8 * u).min(bat_w * 0.22);
    sp.rect_stroke(
        body,
        CornerRadius::same(1),
        Stroke::new(rim, QamPalette::WHITE),
        StrokeKind::Inside,
    );

    let well = body.shrink(rim + 1.9 * u);
    if well.is_positive() {
        let level = state.level.unwrap_or(0.0).clamp(0.0, 1.0);
        if level > 0.0 {
            let fill_top = well.bottom() - level * well.height();
            sp.rect_filled(
                Rect::from_min_max(pos2(well.left(), fill_top), well.max),
                0.0,
                state.fill,
            );
        }
        if state.lightning && bat_h >= 17.0 && well.width() >= 10.4 * u {
            let c = well.center() + vec2(0.0, -1.8 * u);
            poly(&sp, vec![c + vec2(0.4, -7.0) * u, c + vec2(-5.2, 0.2) * u, c + vec2(1.0, 0.2) * u], QamPalette::WHITE);
            poly(&sp, vec![c + vec2(-0.4, 7.0) * u, c + vec2(5.2, -0.2) * u, c + vec2(-1.0, -0.2) * u], QamPalette::WHITE);
        }
    }

    // The normal text anchor is 30 CSS from the icon origin. Keep the
    // neighboring row, divider and hit target where the host put them.
    let text_x = body.right() + (6.2 * u).min(span * 0.07);
    let text_y = body.center().y + u;
    let margin = 0.5 / sp.ctx().pixels_per_point().max(0.5);
    let width = content_span_x.max - text_x - margin;
    if width > 0.0 && !state.label.is_empty() {
        let layout = |size| sp.layout_no_wrap(state.label.to_owned(), font_regular(size), state.ink);
        let fits = |g: &egui::Galley| {
            let y = text_y - g.size().y * 0.5;
            let ink = g.mesh_bounds.translate(vec2(text_x, y));
            !g.elided
                && g.size().x <= width
                && (!ink.is_positive()
                    || (ink.left() >= body.right()
                        && ink.right() <= content_span_x.max - margin
                        && ink.top() >= row_rect.top() && ink.bottom() <= row_rect.bottom()))
        };
        let size = (36.0 * u).max(1.0);
        let normal = layout(size);
        let galley = if fits(&normal) {
            Some(normal)
        } else {
            // Pixel rounding and fallback glyphs are not linear in size.
            // Only paint a Galley measured to fit; leave the icon unchanged.
            let smallest = layout(1.0);
            if fits(&smallest) {
                let (mut lo, mut hi, mut best) = (1.0, size, smallest);
                for _ in 0..8 {
                    let mid = (lo + hi) * 0.5;
                    let candidate = layout(mid);
                    if fits(&candidate) {
                        lo = mid;
                        best = candidate;
                    } else {
                        hi = mid;
                    }
                }
                Some(best)
            } else {
                None
            }
        };
        if let Some(galley) = galley {
            sp.galley(pos2(text_x, text_y - galley.size().y * 0.5), galley, state.ink);
        }
    }
    paint_row_separator(p, content_span_x, row_rect.bottom(), s);
}

/// Paint the single primary Performance battery status. The existing caller
/// still supplies non-primary diagnostics for compatibility.
#[allow(clippy::too_many_arguments)]
pub fn paint_qam_battery_hero(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    percent: Option<u8>,
    charging: bool,
    full: bool,
    status_text: &str,
    _wattage_detail: Option<&str>,
    focused: bool,
    scale: f32,
) {
    let s = sanitize_scale(scale);
    let clip = row_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    if focused {
        p.with_clip_rect(clip)
            .rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }

    let level = percent.map(|v| f32::from(v.min(100)) / 100.0).or(full.then_some(1.0));
    let fill = if percent.is_some_and(|v| v <= 15) && !charging && !full {
        QamPalette::DANGER_RED
    } else if full || charging {
        QamPalette::BATTERY_GREEN
    } else {
        QamPalette::WHITE
    };
    paint_battery_summary(
        p,
        row_rect,
        content_span_x,
        s,
        &BatterySummary { label: status_text, level, fill, ink: QamPalette::WHITE, lightning: full || charging },
    );
}

/// Paint an extra key/value or button row in the scrollable Odin 3 hardware section.
#[allow(clippy::too_many_arguments)]
fn paint_qam_extra_row(
    p: &Painter,
    row_rect: Rect,
    content_span_x: Rangef,
    row: &QamExtraRow<'_>,
    scale: f32,
) {
    let s = sanitize_scale(scale);
    let clip = row_rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let sp = p.with_clip_rect(clip);
    if row.focused {
        sp.rect_filled(row_rect, corner_radius(2.0 * s), QamPalette::SURFACE_15);
    }
    let cy = row_rect.center().y + 0.25 * s;
    let ink = if row.focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
    let val_ink = if row.focused { QamPalette::WHITE } else { QamPalette::RAIL_ICON_IDLE };
    let mut left = content_span_x.min;
    if row.icon != QamRowIcon::None {
        paint_row_icon(&sp, pos2(left + 10.0 * s, cy), 20.0 * s, row.icon, ink, QamPalette::PANEL_BG);
        left += 34.0 * s;
    }
    let val_w = if row.value.is_empty() {
        0.0
    } else {
        sp.layout_no_wrap(row.value.to_owned(), font_regular(14.0 * s), val_ink).size().x + 10.0 * s
    };
    let mut job = egui::text::LayoutJob::simple(
        row.label.to_owned(),
        font_regular(16.0 * s),
        ink,
        (content_span_x.max - left - val_w).max(1.0),
    );
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('\u{2026}');
    let g = sp.layout_job(job);
    sp.galley(pos2(left, cy - g.size().y * 0.5), g, ink);
    if !row.value.is_empty() {
        sp.text(pos2(content_span_x.max, cy), Align2::RIGHT_CENTER, row.value, font_regular(14.0 * s), val_ink);
    }
    paint_row_separator(&sp, content_span_x, row_rect.bottom(), s);
}

// ---------------------------------------------------------------------------
// Public High-Level Shared QAM Overlay Entrypoint (`HL_DRIFT = 0`)
// ---------------------------------------------------------------------------

/// Optional Odin 3 hardware row cleanly placed below core Quick Settings sections.
#[derive(Clone, Copy, Debug)]
pub struct QamExtraRow<'a> {
    pub icon: QamRowIcon,
    pub label: &'a str,
    pub value: &'a str,
    pub focused: bool,
}

/// Complete Quick Settings tab model matching `qam.quick-settings.{default,top,bottom-focus}.png`.
#[derive(Clone, Copy, Debug)]
pub struct QuickSettingsView<'a> {
    pub title: &'a str,
    pub brightness_heading: &'a str,
    pub brightness: f32,
    pub brightness_focused: bool,
    pub audio_heading: &'a str,
    pub volume: f32,
    pub volume_muted: bool,
    pub volume_focused: bool,
    pub microphone: Option<f32>,
    pub microphone_focused: bool,
    pub other_heading: &'a str,
    pub airplane_label: &'a str,
    pub airplane_on: bool,
    pub airplane_focused: bool,
    pub wifi_label: &'a str,
    pub wifi_on: bool,
    pub wifi_focused: bool,
    pub bluetooth_label: &'a str,
    pub bluetooth_on: bool,
    pub bluetooth_focused: bool,
    pub night_mode_label: &'a str,
    pub night_mode_on: bool,
    pub night_mode_focused: bool,
    pub display_scaling_heading: &'a str,
    pub auto_scale_label: &'a str,
    pub auto_scale_on: bool,
    pub auto_scale_focused: bool,
    /// Optional Odin 3 hardware controls section placed cleanly below `内置屏幕 显示缩放`.
    pub hardware_heading: Option<&'a str>,
    pub extra_rows: &'a [QamExtraRow<'a>],
}

/// Performance tab model matching `qam.performance.{default,basic-view,scrolled-bottom}.png`.
#[derive(Clone, Copy, Debug)]
pub struct PerformanceView<'a> {
    pub title: &'a str,
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub battery_full: bool,
    pub battery_status: &'a str,
    /// Host diagnostic data; not painted as a primary battery row.
    pub wattage_detail: Option<&'a str>,
    pub battery_focused: bool,
    pub overlay_label: &'a str,
    pub overlay_level: usize,
    pub overlay_ticks: [&'a str; 5],
    pub overlay_focused: bool,
    pub profile_label: &'a str,
    pub profile_value: &'a str,
    pub profile_focused: bool,
    pub view_toggle_label: &'a str,
    pub view_toggle_focused: bool,
    pub advanced_view: bool,
    pub settings_heading: &'a str,
    pub settings_subtitle: &'a str,
    pub frame_limit_label: &'a str,
    pub frame_limit_value: &'a str,
    pub frame_limit_fraction: f32,
    pub frame_limit_ticks: [&'a str; 2],
    pub disable_frame_limit_label: &'a str,
    pub disable_frame_limit: bool,
    pub allow_tearing_label: &'a str,
    pub allow_tearing: bool,
    pub half_rate_label: &'a str,
    pub half_rate: bool,
    pub manual_gpu_label: &'a str,
    pub manual_gpu: bool,
    /// Optional scrolled-bottom scaling & overlay controls (`qam.performance.scrolled-bottom.png`).
    pub scaling_mode_label: Option<&'a str>,
    pub scaling_mode_index: usize,
    pub scaling_mode_ticks: &'a [&'a str],
    pub scaling_filter_label: Option<&'a str>,
    pub scaling_filter_index: usize,
    pub scaling_filter_ticks: &'a [&'a str],
    pub overlay_in_steam_label: Option<&'a str>,
    pub overlay_in_steam: bool,
    pub reset_label: &'a str,
    pub reset_focused: bool,
}

/// Notification card rendered inside the shared QAM Notifications tab.
#[derive(Clone, Copy, Debug)]
pub struct NotificationCard<'a> {
    pub title: &'a str,
    pub age: &'a str,
    pub unread: bool,
    pub focused: bool,
}

/// Shared QAM Notifications tab model.
#[derive(Clone, Copy, Debug)]
pub struct NotificationsView<'a> {
    pub title: &'a str,
    pub summary_heading: &'a str,
    pub settings_label: &'a str,
    pub settings_focused: bool,
    pub empty_label: &'a str,
    pub items: &'a [NotificationCard<'a>],
}

/// Friend presence card rendered inside the shared QAM Friends tab.
#[derive(Clone, Copy, Debug)]
pub struct FriendCard<'a> {
    pub name: &'a str,
    pub status: &'a str,
    pub status_color: Color32,
    pub unread: usize,
    pub focused: bool,
}

/// Shared QAM Friends tab model.
#[derive(Clone, Copy, Debug)]
pub struct FriendsView<'a> {
    pub title: &'a str,
    pub open_friends_label: &'a str,
    pub open_friends_focused: bool,
    pub empty_label: &'a str,
    pub items: &'a [FriendCard<'a>],
}

/// Installed Decky/plugin row rendered using shared SteamOS QAM rail/panel tokens (`qam.md` Q09).
#[derive(Clone, Copy, Debug)]
pub struct PluginCard<'a> {
    pub name: &'a str,
    pub version_or_status: &'a str,
    pub update_available: bool,
    pub focused: bool,
}

/// Shared QAM Decky/Plugins tab model (uses Aurora's QAM tokens without fabricating official menus).
#[derive(Clone, Copy, Debug)]
pub struct PluginsView<'a> {
    pub title: &'a str,
    pub section_heading: &'a str,
    pub empty_label: &'a str,
    pub plugins: &'a [PluginCard<'a>],
}

/// Active tab content payload for [`paint_qam_overlay`].
#[derive(Clone, Copy, Debug)]
pub enum QamTabContent<'a> {
    Notifications(NotificationsView<'a>),
    Friends(FriendsView<'a>),
    QuickSettings(QuickSettingsView<'a>),
    Performance(PerformanceView<'a>),
    Soundtrack {
        title: &'a str,
        browse_label: &'a str,
        focused: bool,
    },
    Help {
        title: &'a str,
        buttons: &'a [&'a str],
        focused_index: Option<usize>,
    },
    Plugins(PluginsView<'a>),
    CustomHeaderOnly {
        title: &'a str,
    },
}

/// Complete state passed to the single shared QAM overlay painter [`paint_qam_overlay`].
#[derive(Clone, Copy, Debug)]
pub struct QamOverlayState<'a> {
    pub active_tab: QamTabIcon,
    pub rail_tabs: &'a [QamTabIcon],
    pub rail_focused: bool,
    pub decky_update_dot: bool,
    pub unread_notifications: usize,
    pub unread_friends: usize,
    pub extent: f32,
    pub is_ingame: bool,
    pub header_h: f32,
    pub footer_h: f32,
    pub scroll_offset_css: f32,
    /// When `false`, the caller already painted the left backdrop dim veil (e.g., via
    /// `modal_backdrop_paint::paint_launcher_qam_backdrop`). When `true`, `paint_qam_overlay`
    /// paints the exact `0.70` dim veil over `exposed_backdrop`.
    pub paint_backdrop_veil: bool,
    pub content: QamTabContent<'a>,
}

/// Single shared production QAM overlay painter (`HL_DRIFT = 0`).
///
/// Used by BOTH production `aurora` and `tools/steam-ui-headless` (`scene.rs`).
/// Paints:
/// 1. Optional left exposed `rgba(0,0,0,0.70)` dim veil (after caller's same-frame blur),
/// 2. Right-hand native-width `#0e141b` QAM drawer + 1px rail divider,
/// 3. Centered 6/7-icon vertical `48 CSS px` rail with active/focused states,
/// 4. Non-scrolling `22 CSS px` Bold page heading,
/// 5. Bottom-clipping-safe tab content inside `viewport` (never half-line slicing rows above footer).
pub fn paint_qam_overlay(
    p: &Painter,
    screen: Rect,
    scale: f32,
    state: &QamOverlayState<'_>,
) -> QamPaintResult {
    let s = sanitize_scale(scale);
    // The standalone render is also used as a geometry reference. A
    // known physical game output must match the live shell; do not infer
    // the native profile from logical width, text zoom, or host alone.
    let geom = compute_steam_qam_layout_for_output(
        screen,
        state.header_h,
        state.footer_h,
        s,
        state.extent,
        state.is_ingame,
        p.ctx().pixels_per_point(),
    );

    if state.paint_backdrop_veil && !state.is_ingame {
        paint_qam_backdrop_veil(p, geom.exposed_backdrop, state.extent);
        if screen.bottom() > geom.bounds.bottom() + 0.5 {
            let footer_band = Rect::from_min_max(
                pos2(geom.bounds.left(), geom.bounds.bottom()),
                pos2(geom.bounds.right(), screen.bottom()),
            );
            paint_qam_backdrop_veil(p, footer_band, state.extent);
        }
    }
    paint_qam_shell(p, &geom, s);

    // Rail tabs
    let slots = compute_rail_slots(geom.rail_rect, state.rail_tabs.len(), s);
    let rail_clip = geom.rail_rect.intersect(geom.visible_panel(p.clip_rect()));
    if rail_clip.is_positive() {
        let rp = p.with_clip_rect(rail_clip);
        for (&tab, slot) in state.rail_tabs.iter().zip(slots) {
            let unread = match tab {
                QamTabIcon::Notifications => state.unread_notifications,
                QamTabIcon::Friends => state.unread_friends,
                _ => 0,
            };
            paint_qam_rail_tab(
                &rp,
                slot,
                tab,
                tab == state.active_tab,
                state.rail_focused,
                tab == QamTabIcon::Plugins && state.decky_update_dot,
                unread,
                s,
            );
        }
    }

    // Header
    let title = match &state.content {
        QamTabContent::Notifications(v) => v.title,
        QamTabContent::Friends(v) => v.title,
        QamTabContent::QuickSettings(v) => v.title,
        QamTabContent::Performance(v) => v.title,
        QamTabContent::Soundtrack { title, .. } => title,
        QamTabContent::Help { title, .. } => title,
        QamTabContent::Plugins(v) => v.title,
        QamTabContent::CustomHeaderOnly { title } => title,
    };
    paint_qam_header(p, &geom, title, s);

    // Performance Advanced is a multi-screen scroll container whose trailing rows
    // clip smoothly at `panel_rect.bottom()` (`qam.performance.{default,scrolled-bottom}.png`),
    // while Quick Settings retains strict whole-row bottom-clip protection above the footer.
    let perf_scroll_clip = matches!(&state.content, QamTabContent::Performance(v) if v.advanced_view);
    let effective_viewport = if perf_scroll_clip {
        Rect::from_min_max(geom.viewport.min, pos2(geom.viewport.right(), geom.content_pane.bottom()))
    } else {
        geom.viewport
    };
    let body_clip = effective_viewport.intersect(geom.visible_panel(p.clip_rect()));
    let scroll_px = if state.scroll_offset_css.is_finite() {
        state.scroll_offset_css.max(0.0) * s
    } else {
        0.0
    };
    let allow_partial = scroll_px > 0.5 || perf_scroll_clip;
    let mut visible_rows = 0usize;
    let mut withheld_clipped_rows = 0usize;

    let content_bottom = if body_clip.is_positive() {
        let bp = p.with_clip_rect(body_clip);
        match &state.content {
            QamTabContent::Notifications(v) => paint_notifications_body(
                &bp,
                &geom,
                scroll_px,
                allow_partial,
                s,
                v,
                &mut visible_rows,
                &mut withheld_clipped_rows,
            ),
            QamTabContent::Friends(v) => paint_friends_body(
                &bp,
                &geom,
                scroll_px,
                allow_partial,
                s,
                v,
                &mut visible_rows,
                &mut withheld_clipped_rows,
            ),
            QamTabContent::QuickSettings(v) => paint_quick_settings_body(
                &bp,
                &geom,
                scroll_px,
                allow_partial,
                s,
                v,
                &mut visible_rows,
                &mut withheld_clipped_rows,
            ),
            QamTabContent::Performance(v) => paint_performance_body(
                &bp,
                &geom,
                effective_viewport,
                scroll_px,
                allow_partial,
                s,
                v,
                &mut visible_rows,
                &mut withheld_clipped_rows,
            ),
            QamTabContent::Soundtrack { browse_label, focused, .. } => {
                // DOM JSON: button at [64, 72, 268, 40] -> 24 CSS px below header bottom (48).
                let top = geom.panel_rect.top() + 62.0 * s - scroll_px;
                let row = Rect::from_min_max(
                    pos2(geom.content_pane.left(), top),
                    pos2(geom.content_pane.right(), top + 60.0 * s),
                );
                match row_clip_decision(row, geom.viewport, allow_partial) {
                    RowVisibility::Paint(c) => {
                        paint_qam_action_button(&bp.with_clip_rect(c), row, geom.content_span_x, browse_label, *focused, s);
                        visible_rows += 1;
                    }
                    RowVisibility::WithheldBottomClip => withheld_clipped_rows += 1,
                    RowVisibility::Outside => {}
                }
                row.bottom() + scroll_px
            }
            QamTabContent::Help { buttons, focused_index, .. } => {
                // DOM JSON: buttons at y=74, 134, 194 (`[64, y, 268, 40]`, pitch 60 CSS px).
                let mut y = geom.panel_rect.top() + 64.0 * s - scroll_px;
                for (idx, &label) in buttons.iter().enumerate() {
                    let row = Rect::from_min_max(
                        pos2(geom.content_pane.left(), y),
                        pos2(geom.content_pane.right(), y + 60.0 * s),
                    );
                    match row_clip_decision(row, geom.viewport, allow_partial) {
                        RowVisibility::Paint(c) => {
                            paint_qam_action_button(
                                &bp.with_clip_rect(c),
                                row,
                                geom.content_span_x,
                                label,
                                *focused_index == Some(idx),
                                s,
                            );
                            visible_rows += 1;
                        }
                        RowVisibility::WithheldBottomClip => withheld_clipped_rows += 1,
                        RowVisibility::Outside => {}
                    }
                    y = row.bottom();
                }
                y + scroll_px
            }
            QamTabContent::Plugins(v) => paint_plugins_body(
                &bp,
                &geom,
                scroll_px,
                allow_partial,
                s,
                v,
                &mut visible_rows,
                &mut withheld_clipped_rows,
            ),
            QamTabContent::CustomHeaderOnly { .. } => geom.viewport.top(),
        }
    } else {
        geom.viewport.top()
    };

    // Official SteamOS DOM node 20: sticky QAM header casts `box-shadow: rgb(14,20,27) 0px 0px 7px 12px`
    // downward over scrolled body rows (`qam.performance.scrolled-bottom.png`).
    if scroll_px > 0.5 && body_clip.is_positive() {
        let sp = p.with_clip_rect(body_clip);
        let stops: [(f32, u8); 6] = [
            (0.0, 255),
            (6.5, 240),
            (10.0, 180),
            (13.0, 100),
            (16.5, 26),
            (20.5, 0),
        ];
        let base_y = geom.header_rect.bottom();
        let bg = QamPalette::PANEL_BG;
        for w in stops.windows(2) {
            let (y0, a0) = w[0];
            let (y1, a1) = w[1];
            let r = Rect::from_min_max(
                pos2(geom.content_pane.left(), base_y + y0 * s),
                pos2(geom.content_pane.right(), base_y + y1 * s),
            );
            let top_c = Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), a0);
            let bot_c = Color32::from_rgba_unmultiplied(bg.r(), bg.g(), bg.b(), a1);
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(r.left_top(), top_c);
            mesh.colored_vertex(r.right_top(), top_c);
            mesh.colored_vertex(r.right_bottom(), bot_c);
            mesh.colored_vertex(r.left_bottom(), bot_c);
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            sp.add(mesh);
        }
    }

    let content_height = (content_bottom - geom.viewport.top()).max(0.0) + BOTTOM_SAFE_PAD_CSS * s;
    QamPaintResult {
        geometry: geom,
        content_height,
        visible_rows,
        withheld_clipped_rows,
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_quick_settings_body(
    p: &Painter,
    geom: &QamShellGeometry,
    scroll_px: f32,
    allow_partial: bool,
    s: f32,
    v: &QuickSettingsView<'_>,
    visible_rows: &mut usize,
    withheld: &mut usize,
) -> f32 {
    let mut y = geom.panel_rect.top() + BODY_TOP_CSS * s - scroll_px;
    let span = geom.content_span_x;
    let pane_l = geom.content_pane.left();
    let pane_r = geom.content_pane.right();
    // Allow 1 CSS px bottom border to snap cleanly onto row_rect.bottom() without exceeding viewport.
    let row_clip = |c: Rect| row_border_paint_clip(c, geom.viewport, p.clip_rect(), s);

    let section = |y: &mut f32, heading: &str| {
        let r = Rect::from_min_max(pos2(span.min, *y), pos2(span.max, *y + SECTION_HEADER_HEIGHT_CSS * s));
        if let RowVisibility::Paint(c) = row_clip_decision(r, geom.viewport, allow_partial) {
            paint_qam_section_header(&p.with_clip_rect(c), r, heading, s);
        }
        *y = r.bottom() + SECTION_HEADER_GAP_CSS * s;
    };

    // 1. 亮度
    section(&mut y, v.brightness_heading);
    {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + SLIDER_ROW_HEIGHT_CSS * s));
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_slider_row(
                    &p.with_clip_rect(row_clip(c)),
                    row,
                    span,
                    QamRowIcon::BrightnessSun,
                    v.brightness,
                    v.brightness_focused,
                    true,
                    s,
                );
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom() + SECTION_GAP_CSS * s;
    }

    // 2. 音频 (音量 + 麦克风)
    section(&mut y, v.audio_heading);
    {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + SLIDER_ROW_HEIGHT_CSS * s));
        let vol_icon = if v.volume_muted {
            QamRowIcon::VolumeMuted
        } else {
            QamRowIcon::VolumeSpeaker
        };
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_slider_row(&p.with_clip_rect(row_clip(c)), row, span, vol_icon, v.volume, v.volume_focused, true, s);
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom();

        if let Some(mic) = v.microphone {
            let mic_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + SLIDER_ROW_HEIGHT_CSS * s));
            match row_clip_decision(mic_row, geom.viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    paint_qam_slider_row(
                        &p.with_clip_rect(row_clip(c)),
                        mic_row,
                        span,
                        QamRowIcon::Microphone,
                        mic,
                        v.microphone_focused,
                        true,
                        s,
                    );
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = mic_row.bottom();
        }
        y += SECTION_GAP_CSS * s;
    }

    // 3. 其他 (飞行模式 / Wi-Fi / 蓝牙 / 夜间模式)
    section(&mut y, v.other_heading);
    for (icon, label, on, focused) in [
        (QamRowIcon::Airplane, v.airplane_label, v.airplane_on, v.airplane_focused),
        (QamRowIcon::Wifi, v.wifi_label, v.wifi_on, v.wifi_focused),
        (QamRowIcon::Bluetooth, v.bluetooth_label, v.bluetooth_on, v.bluetooth_focused),
        (QamRowIcon::NightMode, v.night_mode_label, v.night_mode_on, v.night_mode_focused),
    ] {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + TOGGLE_ROW_HEIGHT_CSS * s));
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_toggle_row(&p.with_clip_rect(row_clip(c)), row, span, icon, label, on, focused, true, s);
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom();
    }
    y += SECTION_GAP_CSS * s;

    // 4. 内置屏幕 显示缩放 (自动缩放 UI)
    section(&mut y, v.display_scaling_heading);
    {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + TOGGLE_ROW_HEIGHT_CSS * s));
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_toggle_row(
                    &p.with_clip_rect(row_clip(c)),
                    row,
                    span,
                    QamRowIcon::None,
                    v.auto_scale_label,
                    v.auto_scale_on,
                    v.auto_scale_focused,
                    true,
                    s,
                );
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom();
    }

    // 5. Optional Odin 3 hardware controls cleanly below core Quick Settings (never half-clipped).
    if !v.extra_rows.is_empty() {
        y += SECTION_GAP_CSS * s;
        if let Some(hw_heading) = v.hardware_heading {
            let hdr = Rect::from_min_max(pos2(span.min, y), pos2(span.max, y + SECTION_HEADER_HEIGHT_CSS * s));
            // Withhold trailing section heading too if its first row cannot fit cleanly.
            let first_row_bottom = hdr.bottom() + SECTION_HEADER_GAP_CSS * s + TOGGLE_ROW_HEIGHT_CSS * s;
            let first_fits = allow_partial || first_row_bottom <= geom.viewport.bottom() + 1.0;
            if first_fits {
                if let RowVisibility::Paint(c) = row_clip_decision(hdr, geom.viewport, allow_partial) {
                    paint_qam_section_header(&p.with_clip_rect(c), hdr, hw_heading, s);
                }
            }
            y = hdr.bottom() + SECTION_HEADER_GAP_CSS * s;
        }
        for extra in v.extra_rows {
            let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + TOGGLE_ROW_HEIGHT_CSS * s));
            match row_clip_decision(row, geom.viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    paint_qam_extra_row(&p.with_clip_rect(c), row, span, extra, s);
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = row.bottom();
        }
    }

    y + scroll_px
}

#[allow(clippy::too_many_arguments)]
fn paint_notifications_body(
    p: &Painter,
    geom: &QamShellGeometry,
    scroll_px: f32,
    allow_partial: bool,
    s: f32,
    v: &NotificationsView<'_>,
    visible_rows: &mut usize,
    withheld: &mut usize,
) -> f32 {
    let mut y = geom.panel_rect.top() + BODY_TOP_CSS * s - scroll_px;
    let span = geom.content_span_x;
    let pane_l = geom.content_pane.left();
    let pane_r = geom.content_pane.right();

    // Header row: summary count on left + compact Settings button pill on right.
    let head_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 36.0 * s));
    if let RowVisibility::Paint(c) = row_clip_decision(head_row, geom.viewport, allow_partial) {
        let hp = p.with_clip_rect(c);
        let btn_w = (88.0 * s).min(span.span() * 0.42);
        let btn_rect = Rect::from_min_max(
            pos2(span.max - btn_w, head_row.center().y - 16.0 * s),
            pos2(span.max, head_row.center().y + 16.0 * s),
        );
        let hdr_rect = Rect::from_min_max(
            pos2(span.min, head_row.top()),
            pos2((btn_rect.left() - 8.0 * s).max(span.min + 1.0), head_row.bottom()),
        );
        paint_qam_section_header(&hp, hdr_rect, v.summary_heading, s);
        let (bg, fg) = if v.settings_focused {
            hp.rect_filled(btn_rect.translate(vec2(0.0, 2.0 * s)), corner_radius(2.0 * s), QamPalette::BUTTON_SHADOW);
            (QamPalette::WHITE, QamPalette::BUTTON_FOCUSED_INK)
        } else {
            (QamPalette::SURFACE_15, QamPalette::FIELD_LABEL_INK)
        };
        hp.rect_filled(btn_rect, corner_radius(2.0 * s), bg);
        hp.text(btn_rect.center(), Align2::CENTER_CENTER, v.settings_label, font_regular(13.0 * s), fg);
    }
    y = head_row.bottom() + 8.0 * s;

    if v.items.is_empty() {
        let empty = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 48.0 * s));
        if let RowVisibility::Paint(c) = row_clip_decision(empty, geom.viewport, allow_partial) {
            p.with_clip_rect(c).text(
                pos2(span.min, empty.center().y),
                Align2::LEFT_CENTER,
                v.empty_label,
                font_regular(14.0 * s),
                QamPalette::FIELD_SUBTEXT_INK,
            );
            *visible_rows += 1;
        }
        return empty.bottom() + scroll_px;
    }

    for item in v.items {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 72.0 * s));
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                let sp = p.with_clip_rect(c);
                if item.focused {
                    sp.rect_filled(row, corner_radius(2.0 * s), QamPalette::SURFACE_15);
                }
                let thumb_sz = 44.0 * s;
                let thumb = Rect::from_min_size(
                    pos2(span.min, row.center().y - thumb_sz * 0.5),
                    vec2(thumb_sz, thumb_sz),
                );
                sp.rect_filled(thumb, corner_radius(2.0 * s), QamPalette::CARD_BG);
                paint_rail_icon(&sp, thumb.center(), 20.0 * s, QamTabIcon::Notifications, QamPalette::FIELD_LABEL_INK, QamPalette::CARD_BG);

                let text_l = thumb.right() + 12.0 * s;
                let dot_space = if item.unread { 14.0 * s } else { 0.0 };
                let text_w = (span.max - dot_space - text_l).max(1.0);
                let ink = if item.focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
                let mut job = egui::text::LayoutJob::simple(item.title.to_owned(), font_regular(15.0 * s), ink, text_w);
                job.wrap.max_rows = 2;
                job.wrap.overflow_character = Some('\u{2026}');
                let g = sp.layout_job(job);
                sp.galley(pos2(text_l, row.top() + 10.0 * s), g, ink);
                sp.text(
                    pos2(text_l, row.bottom() - 10.0 * s),
                    Align2::LEFT_BOTTOM,
                    item.age,
                    font_regular(12.0 * s),
                    QamPalette::FIELD_SUBTEXT_INK,
                );
                if item.unread {
                    sp.circle_filled(pos2(span.max - 4.0 * s, row.center().y), 3.5 * s, QamPalette::ACCENT_BLUE);
                }
                if !item.focused {
                    paint_row_separator(&sp, span, row.bottom(), s);
                }
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom();
    }
    y + scroll_px
}

#[allow(clippy::too_many_arguments)]
fn paint_friends_body(
    p: &Painter,
    geom: &QamShellGeometry,
    scroll_px: f32,
    allow_partial: bool,
    s: f32,
    v: &FriendsView<'_>,
    visible_rows: &mut usize,
    withheld: &mut usize,
) -> f32 {
    let mut y = geom.panel_rect.top() + BODY_TOP_CSS * s - scroll_px;
    let span = geom.content_span_x;
    let pane_l = geom.content_pane.left();
    let pane_r = geom.content_pane.right();

    let open_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 56.0 * s));
    if let RowVisibility::Paint(c) = row_clip_decision(open_row, geom.viewport, allow_partial) {
        paint_qam_action_button(&p.with_clip_rect(c), open_row, span, v.open_friends_label, v.open_friends_focused, s);
        *visible_rows += 1;
    }
    y = open_row.bottom() + 8.0 * s;

    if v.items.is_empty() {
        let empty = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 48.0 * s));
        if let RowVisibility::Paint(c) = row_clip_decision(empty, geom.viewport, allow_partial) {
            p.with_clip_rect(c).text(
                pos2(span.min, empty.center().y),
                Align2::LEFT_CENTER,
                v.empty_label,
                font_regular(14.0 * s),
                QamPalette::FIELD_SUBTEXT_INK,
            );
            *visible_rows += 1;
        }
        return empty.bottom() + scroll_px;
    }

    for friend in v.items {
        let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 56.0 * s));
        match row_clip_decision(row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                let sp = p.with_clip_rect(c);
                if friend.focused {
                    sp.rect_filled(row, corner_radius(2.0 * s), QamPalette::SURFACE_15);
                }
                let av_sz = 38.0 * s;
                let avatar = Rect::from_min_size(
                    pos2(span.min, row.center().y - av_sz * 0.5),
                    vec2(av_sz, av_sz),
                );
                sp.rect_filled(avatar, corner_radius(2.0 * s), QamPalette::CARD_BG);
                paint_rail_icon(&sp, avatar.center(), 18.0 * s, QamTabIcon::Friends, QamPalette::RAIL_ICON_IDLE, QamPalette::CARD_BG);
                let strip = Rect::from_min_size(pos2(avatar.right() + 2.0 * s, avatar.top()), vec2(3.0 * s, av_sz));
                sp.rect_filled(strip, 0.0, friend.status_color);

                let text_l = strip.right() + 9.0 * s;
                let badge_reserve = if friend.unread > 0 { 28.0 * s } else { 0.0 };
                let text_w = (span.max - badge_reserve - text_l).max(1.0);
                let name_ink = if friend.focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
                let mut job = egui::text::LayoutJob::simple(friend.name.to_owned(), font_regular(15.0 * s), name_ink, text_w);
                job.wrap.max_rows = 1;
                job.wrap.overflow_character = Some('\u{2026}');
                let g = sp.layout_job(job);
                sp.galley(pos2(text_l, row.center().y - g.size().y - 1.0 * s), g, name_ink);
                sp.text(
                    pos2(text_l, row.center().y + 2.0 * s),
                    Align2::LEFT_TOP,
                    friend.status,
                    font_regular(12.0 * s),
                    friend.status_color,
                );
                if friend.unread > 0 {
                    let count = if friend.unread > 99 { "99+".to_owned() } else { friend.unread.to_string() };
                    let bh = 18.0 * s;
                    let bw = (count.len() as f32 * 8.0 * s + 10.0 * s).max(bh);
                    let badge = Rect::from_min_size(pos2(span.max - bw, row.center().y - bh * 0.5), vec2(bw, bh));
                    sp.rect_filled(badge, corner_radius(3.0 * s), QamPalette::ACCENT_BLUE);
                    sp.text(badge.center(), Align2::CENTER_CENTER, count, font_bold(11.0 * s), QamPalette::WHITE);
                }
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = row.bottom();
    }
    y + scroll_px
}

#[allow(clippy::too_many_arguments)]
fn paint_plugins_body(
    p: &Painter,
    geom: &QamShellGeometry,
    scroll_px: f32,
    allow_partial: bool,
    s: f32,
    v: &PluginsView<'_>,
    visible_rows: &mut usize,
    withheld: &mut usize,
) -> f32 {
    let mut y = geom.panel_rect.top() + BODY_TOP_CSS * s - scroll_px;
    let span = geom.content_span_x;
    let pane_l = geom.content_pane.left();
    let pane_r = geom.content_pane.right();

    let hdr = Rect::from_min_max(pos2(span.min, y), pos2(span.max, y + SECTION_HEADER_HEIGHT_CSS * s));
    if let RowVisibility::Paint(c) = row_clip_decision(hdr, geom.viewport, allow_partial) {
        paint_qam_section_header(&p.with_clip_rect(c), hdr, v.section_heading, s);
    }
    y = hdr.bottom() + SECTION_HEADER_GAP_CSS * s;

    if v.plugins.is_empty() {
        let empty = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 48.0 * s));
        if let RowVisibility::Paint(c) = row_clip_decision(empty, geom.viewport, allow_partial) {
            p.with_clip_rect(c).text(
                pos2(span.min, empty.center().y),
                Align2::LEFT_CENTER,
                v.empty_label,
                font_regular(14.0 * s),
                QamPalette::FIELD_SUBTEXT_INK,
            );
            *visible_rows += 1;
        }
        return empty.bottom() + scroll_px;
    }

    for plugin in v.plugins {
        // Card row (`r=2 CSS`, `#23262e` card fill / `#32373d` focused, `6 CSS` vertical gap).
        let card_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 54.0 * s));
        match row_clip_decision(card_row, geom.viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                let sp = p.with_clip_rect(c);
                let card = Rect::from_min_max(
                    pos2(span.min, card_row.top() + 3.0 * s),
                    pos2(span.max, card_row.bottom() - 3.0 * s),
                );
                let bg = if plugin.focused { QamPalette::FOCUS_ROW_BG } else { QamPalette::CARD_BG };
                sp.rect_filled(card, corner_radius(2.0 * s), bg);
                let cy = card.center().y;
                let ink = if plugin.focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
                paint_rail_icon(&sp, pos2(card.left() + 20.0 * s, cy), 18.0 * s, QamTabIcon::Plugins, ink, bg);
                if plugin.update_available {
                    sp.circle_filled(pos2(card.left() + 28.0 * s, cy - 7.0 * s), 3.5 * s, QamPalette::PLUGIN_DOT_ORANGE);
                }
                let text_l = card.left() + 40.0 * s;
                let chevron_x = card.right() - 16.0 * s;
                let status_w = if plugin.version_or_status.is_empty() {
                    0.0
                } else {
                    sp.layout_no_wrap(plugin.version_or_status.to_owned(), font_regular(12.0 * s), QamPalette::FIELD_SUBTEXT_INK).size().x + 10.0 * s
                };
                let max_name_w = (chevron_x - 10.0 * s - status_w - text_l).max(1.0);
                let mut job = egui::text::LayoutJob::simple(plugin.name.to_owned(), font_regular(15.0 * s), ink, max_name_w);
                job.wrap.max_rows = 1;
                job.wrap.overflow_character = Some('\u{2026}');
                let g = sp.layout_job(job);
                sp.galley(pos2(text_l, cy - g.size().y * 0.5), g, ink);
                if !plugin.version_or_status.is_empty() {
                    sp.text(
                        pos2(chevron_x - 10.0 * s, cy),
                        Align2::RIGHT_CENTER,
                        plugin.version_or_status,
                        font_regular(12.0 * s),
                        if plugin.focused { QamPalette::WHITE } else { QamPalette::FIELD_SUBTEXT_INK },
                    );
                }
                // Right chevron `›`.
                let ch_stroke = Stroke::new((1.5 * s).max(1.0), ink);
                sp.line(
                    vec![
                        pos2(chevron_x - 2.5 * s, cy - 4.5 * s),
                        pos2(chevron_x + 2.5 * s, cy),
                        pos2(chevron_x - 2.5 * s, cy + 4.5 * s),
                    ],
                    ch_stroke,
                );
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = card_row.bottom();
    }
    y + scroll_px
}

#[allow(clippy::too_many_arguments)]
fn paint_performance_body(
    p: &Painter,
    geom: &QamShellGeometry,
    viewport: Rect,
    scroll_px: f32,
    allow_partial: bool,
    s: f32,
    v: &PerformanceView<'_>,
    visible_rows: &mut usize,
    withheld: &mut usize,
) -> f32 {
    let mut y = geom.panel_rect.top() + BODY_TOP_CSS * s - scroll_px;
    let span = geom.content_span_x;
    let pane_l = geom.content_pane.left();
    let pane_r = geom.content_pane.right();
    // Allow 1 CSS px bottom border to snap cleanly onto row_rect.bottom() without exceeding viewport.
    let row_clip = |c: Rect| row_border_paint_clip(c, viewport, p.clip_rect(), s);

    // 1. Battery summary hero (`y=64..124 CSS`); diagnostics never move the level rail.
    let bat_h = 60.0 * s;
    let bat_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + bat_h));
    match row_clip_decision(bat_row, viewport, allow_partial) {
        RowVisibility::Paint(c) => {
            paint_qam_battery_hero(
                &p.with_clip_rect(row_clip(c)),
                bat_row,
                span,
                v.battery_percent,
                v.battery_charging,
                v.battery_full,
                v.battery_status,
                v.wattage_detail,
                v.battery_focused,
                s,
            );
            *visible_rows += 1;
        }
        RowVisibility::WithheldBottomClip => *withheld += 1,
        RowVisibility::Outside => {}
    }
    y = bat_row.bottom();

    // 2. Performance overlay level (`y=124..209 CSS`, label `134`, track `cy=172`,
    //    5 centered notch ticks `关闭 1 2 3 4`, separator at `209 CSS` -> `353px`).
    let ov_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 85.0 * s));
    match row_clip_decision(ov_row, viewport, allow_partial) {
        RowVisibility::Paint(c) => {
            let frac = (v.overlay_level.min(4)) as f32 / 4.0;
            paint_qam_labeled_slider_row(
                &p.with_clip_rect(row_clip(c)),
                ov_row,
                span,
                v.overlay_label,
                "",
                frac,
                &v.overlay_ticks,
                v.overlay_focused,
                true,
                s,
            );
            *visible_rows += 1;
        }
        RowVisibility::WithheldBottomClip => *withheld += 1,
        RowVisibility::Outside => {}
    }
    y = ov_row.bottom();

    // 3. Performance profile dropdown (`y=209..295 CSS`, label `219`, box `245..285`,
    //    separator at `295 CSS` -> `476px`).
    let dd_height = qam_dropdown_row_height(
        p, Rangef::new(pane_l, pane_r), span, v.profile_label, v.profile_value, s,
    );
    let dd_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + dd_height * s));
    match row_clip_decision(dd_row, viewport, allow_partial) {
        RowVisibility::Paint(c) => {
            paint_qam_dropdown_row_sep(
                &p.with_clip_rect(row_clip(c)),
                dd_row,
                span,
                v.profile_label,
                v.profile_value,
                v.profile_focused,
                true,
                s,
            );
            *visible_rows += 1;
        }
        RowVisibility::WithheldBottomClip => *withheld += 1,
        RowVisibility::Outside => {}
    }
    y = dd_row.bottom();

    // 4. Basic / Advanced view toggle button (`y=295..355 CSS`, button `305..345`,
    //    separator at `354.5 CSS` -> `560px` when advanced settings follow).
    let btn_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + PERFORMANCE_MODE_ROW_HEIGHT_CSS * s));
    match row_clip_decision(btn_row, viewport, allow_partial) {
        RowVisibility::Paint(c) => {
            paint_qam_action_button_sep(
                &p.with_clip_rect(row_clip(c)),
                btn_row,
                span,
                v.view_toggle_label,
                v.view_toggle_focused,
                v.advanced_view,
                s,
            );
            *visible_rows += 1;
        }
        RowVisibility::WithheldBottomClip => *withheld += 1,
        RowVisibility::Outside => {}
    }
    y = btn_row.bottom();

    if v.advanced_view {
        // 5. `性能设置` heading (`y=379..401 CSS`, color `#8b929a`) + `(i)` glyph (`cx=span.max-10.2, cy=394`).
        y += SECTION_GAP_CSS * s;
        let hdr = Rect::from_min_max(pos2(span.min, y), pos2(span.max, y + SECTION_HEADER_HEIGHT_CSS * s));
        if let RowVisibility::Paint(c) = row_clip_decision(hdr, viewport, allow_partial) {
            paint_qam_section_header_tinted(&p.with_clip_rect(c), hdr, v.settings_heading, QamPalette::RAIL_ICON_IDLE, s);
            let ic = pos2(span.max - 10.2 * s, hdr.top() + 14.8 * s);
            let icon_clip = Rect::from_center_size(ic, vec2(20.0 * s, 20.0 * s)).intersect(viewport);
            if icon_clip.is_positive() {
                let ip = p.with_clip_rect(icon_clip);
                ip.circle_filled(ic, 8.8 * s, QamPalette::FIELD_LABEL_INK);
                ip.circle_filled(ic + vec2(0.0, -3.5 * s), 1.35 * s, QamPalette::PANEL_BG);
                ip.rect_filled(
                    Rect::from_center_size(ic + vec2(0.0, 1.9 * s), vec2(2.3 * s, 6.4 * s)),
                    0.0,
                    QamPalette::PANEL_BG,
                );
            }
        }
        y = hdr.bottom() + 22.0 * s;

        // 6. Subtitle (`正在使用默认配置文件`, `y=423..439 CSS`, `12px/16px #b8bcbf`).
        let sub = Rect::from_min_max(pos2(span.min, y), pos2(span.max, y + 16.0 * s));
        if let RowVisibility::Paint(c) = row_clip_decision(sub, viewport, allow_partial) {
            p.with_clip_rect(c).text(
                sub.left_center() - vec2(0.0, 1.4 * s),
                Align2::LEFT_CENTER,
                v.settings_subtitle,
                font_regular(12.0 * s),
                QamPalette::FIELD_SUBTEXT_INK,
            );
        }
        y = sub.bottom() + 3.0 * s;

        // 7. Frame limit slider (`y=442..527 CSS`, label/value `452`, track `cy=490.3`,
        //    endpoint ticks `24`/`120`, separator at `527 CSS` -> `805px`).
        let fps_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 85.0 * s));
        match row_clip_decision(fps_row, viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_labeled_slider_row(
                    &p.with_clip_rect(row_clip(c)),
                    fps_row,
                    span,
                    v.frame_limit_label,
                    v.frame_limit_value,
                    v.frame_limit_fraction,
                    &v.frame_limit_ticks,
                    false,
                    true,
                    s,
                );
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = fps_row.bottom();

        // 8. 4 Performance toggles (`y=527, 569, 611, 653`, exact `42.0 CSS` pitch,
        //    `36 CSS` SVG icon slot matching DOM `[64, y, 36, 20]` -> `text_x = span.min + 45.6`).
        for (icon, label, on) in [
            (QamRowIcon::DisableFrameLimit, v.disable_frame_limit_label, v.disable_frame_limit),
            (QamRowIcon::AllowTearing, v.allow_tearing_label, v.allow_tearing),
            (QamRowIcon::HalfRateShading, v.half_rate_label, v.half_rate),
            (QamRowIcon::ManualGpuClock, v.manual_gpu_label, v.manual_gpu),
        ] {
            let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 42.0 * s));
            match row_clip_decision(row, viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    paint_qam_toggle_row_with_icon_slot(
                        &p.with_clip_rect(row_clip(c)),
                        row,
                        span,
                        icon,
                        36.0,
                        45.6,
                        label,
                        Some(on),
                        false,
                        true,
                        s,
                        None,
                    );
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = row.bottom();
        }

        // 9. Optional scrolled-bottom scaling controls (`缩放模式` 5-notch, `缩放滤波器` 3-notch,
        //    `在 Steam 内显示性能叠加界面` 2-line toggle) matching `qam.performance.scrolled-bottom.png`.
        if let Some(scale_label) = v.scaling_mode_label {
            let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 85.0 * s));
            match row_clip_decision(row, viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    let denom = v.scaling_mode_ticks.len().saturating_sub(1).max(1);
                    let frac = v.scaling_mode_index.min(denom) as f32 / denom as f32;
                    paint_qam_labeled_slider_row(
                        &p.with_clip_rect(row_clip(c)),
                        row,
                        span,
                        scale_label,
                        "",
                        frac,
                        v.scaling_mode_ticks,
                        false,
                        true,
                        s,
                    );
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = row.bottom();
        }

        if let Some(filter_label) = v.scaling_filter_label {
            let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 84.5 * s));
            match row_clip_decision(row, viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    let denom = v.scaling_filter_ticks.len().saturating_sub(1).max(1);
                    let frac = v.scaling_filter_index.min(denom) as f32 / denom as f32;
                    paint_qam_labeled_slider_row(
                        &p.with_clip_rect(row_clip(c)),
                        row,
                        span,
                        filter_label,
                        "",
                        frac,
                        v.scaling_filter_ticks,
                        false,
                        true,
                        s,
                    );
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = row.bottom();
        }

        if let Some(steam_ov_label) = v.overlay_in_steam_label {
            let row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 60.0 * s));
            match row_clip_decision(row, viewport, allow_partial) {
                RowVisibility::Paint(c) => {
                    paint_qam_toggle_row(
                        &p.with_clip_rect(row_clip(c)),
                        row,
                        span,
                        QamRowIcon::None,
                        steam_ov_label,
                        v.overlay_in_steam,
                        false,
                        true,
                        s,
                    );
                    *visible_rows += 1;
                }
                RowVisibility::WithheldBottomClip => *withheld += 1,
                RowVisibility::Outside => {}
            }
            y = row.bottom();
        }

        let reset_row = Rect::from_min_max(pos2(pane_l, y), pos2(pane_r, y + 60.0 * s));
        match row_clip_decision(reset_row, viewport, allow_partial) {
            RowVisibility::Paint(c) => {
                paint_qam_action_button(&p.with_clip_rect(c), reset_row, span, v.reset_label, v.reset_focused, s);
                *visible_rows += 1;
            }
            RowVisibility::WithheldBottomClip => *withheld += 1,
            RowVisibility::Outside => {}
        }
        y = reset_row.bottom();
    }

    y + scroll_px
}

// ---------------------------------------------------------------------------
// Comprehensive Unit + Software-Raster Verification Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {

    #[test]
    fn m46l_rail_bands_tile_exactly_for_both_shells_and_all_tab_counts() {
        for dpr in [1.0_f32, 1.42, 1.50] {
            for (width, height) in [(1920.0, 1080.0), (960.0, 372.0), (540.0, 300.0)] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(width / dpr, height / dpr));
                for text_zoom in [100, 142, 150] {
                    let scale = qam_calibrated_scale(screen, 1.5 / dpr, dpr, text_zoom, false);
                    for game in [false, true] {
                        let shell = compute_steam_qam_layout_for_output(
                            screen, 60.0 / dpr, 60.0 / dpr, scale, 1.0, game, dpr,
                        );
                        let (panel, rail) = if game && width == 1920.0 {
                            (660.0 / dpr, 90.0 / dpr)
                        } else {
                            qam_horizontal_widths(screen.width(), scale, QamWidthProfile::Standard)
                        };
                        assert!((shell.panel_rect.width() - panel).abs() < 0.001);
                        assert!((shell.rail_rect.width() - rail).abs() < 0.001);
                        assert!(shell.viewport.bottom() < shell.bounds.bottom());
                        for count in [6, 7, 8] {
                            let slots = compute_rail_slots(shell.rail_rect, count, scale);
                            assert_eq!(slots.len(), count);
                            let visible = shell.panel_rect.intersect(shell.bounds);
                            assert!(slots.iter().all(|r| r.is_positive() && visible.contains_rect(*r)));
                            for pair in slots.windows(2) {
                                assert_eq!(pair[0].bottom(), pair[1].top(),
                                    "a physical boundary must not split: game={game} dpr={dpr} width={width} height={height} text={text_zoom} tabs={count}");
                            }
                        }
                    }
                }
            }
        }
    }
    use super::*;

    fn golden_quick_settings<'a>(extra: &'a [QamExtraRow<'a>]) -> QamOverlayState<'a> {
        QamOverlayState {
            active_tab: QamTabIcon::QuickSettings,
            rail_tabs: &DEFAULT_RAIL_TABS_7,
            rail_focused: true,
            decky_update_dot: true,
            unread_notifications: 0,
            unread_friends: 0,
            extent: 1.0,
            is_ingame: false,
            header_h: 40.0,
            footer_h: 39.0,
            scroll_offset_css: 0.0,
            paint_backdrop_veil: true,
            content: QamTabContent::QuickSettings(QuickSettingsView {
                title: "快速设置",
                brightness_heading: "亮度",
                brightness: 0.477,
                brightness_focused: false,
                audio_heading: "音频",
                volume: 0.10,
                volume_muted: false,
                volume_focused: false,
                microphone: Some(0.768),
                microphone_focused: false,
                other_heading: "其他",
                airplane_label: "飞行模式",
                airplane_on: false,
                airplane_focused: false,
                wifi_label: "Wi-Fi",
                wifi_on: true,
                wifi_focused: false,
                bluetooth_label: "蓝牙",
                bluetooth_on: false,
                bluetooth_focused: false,
                night_mode_label: "夜间模式",
                night_mode_on: false,
                night_mode_focused: false,
                display_scaling_heading: "内置屏幕 显示缩放",
                auto_scale_label: "自动缩放 UI",
                auto_scale_on: true,
                auto_scale_focused: false,
                hardware_heading: (!extra.is_empty()).then_some("设备"),
                extra_rows: extra,
            }),
        }
    }

    #[test]
    fn w52_qam_switch_face_and_slider_hit_stay_inside_narrow_rows() {
        for s in [1.42 * 0.85, 1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            for width in [24.0, 120.0, 300.0] {
                let row = Rect::from_min_size(pos2(100.0, 80.0),
                    vec2(width * s, TOGGLE_ROW_HEIGHT_CSS * s));
                let span = qam_content_span(row, s);
                let face = qam_toggle_pill(row, span, s);
                assert!(row.contains_rect(face) && face.is_positive());
                assert!(face.width() + 0.001 >= face.height());
                assert!(face.width() <= (TOGGLE_WIDTH_CSS + 0.01) * s);
                if width == 300.0 {
                    assert!((face.width() - TOGGLE_WIDTH_CSS * s).abs() < 0.01);
                    assert!((face.height() - TOGGLE_HEIGHT_CSS * s).abs() < 0.01);
                }
                let rail = qam_slider_geometry(row, span, QamRowIcon::VolumeSpeaker, s);
                let thumb = rail.thumb_center(0.5);
                let bounds = rail.pointer_bounds(0.5, 1.4);
                assert!(bounds.contains(thumb) && rail.contains(thumb, 0.5, 1.4));
                assert!(!bounds.contains(pos2(row.left(), thumb.y)));
                assert!(!rail.contains(pos2(row.left(), thumb.y), 0.5, 1.4));
            }
        }
    }

    #[test]
    fn w52_qam_slider_pop_paints_and_hits_within_one_logical_lane() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(32.0, 14.0), vec2(800.0, 600.0));
        for s in [0.85_f32, 1.0, 1.25, 1.42, 1.5] {
            for units in [24.0, 68.0, 300.0] {
                let row = Rect::from_min_size(pos2(80.5, 42.25),
                    vec2(units * s, SLIDER_ROW_HEIGHT_CSS * s));
                let span = qam_content_span(row, s);
                let icon = QamRowIcon::VolumeSpeaker;
                let g = qam_slider_geometry(row, span, icon, s);
                assert!(g.is_adjustable() && g.ink_bounds.contains_rect(g.track));
                for fraction in [0.0_f32, 1.0] {
                    let center = g.thumb_center(fraction);
                    let pop_r = g.knob_radius(center, 1.4);
                    let pop = Rect::from_center_size(center, vec2(pop_r * 2.0, pop_r * 2.0));
                    assert!(g.ink_bounds.expand(0.001).contains_rect(pop));
                    assert!(g.ink_bounds.expand(0.001).contains_rect(g.pointer_bounds(fraction, 1.4)));
                    assert!(!g.contains(pos2(g.ink_bounds.left() - 0.1, center.y), fraction, 1.4));
                    assert!((g.fraction_at(center.x) - fraction).abs() < 0.001);
                    if units == 300.0 {
                        assert!((pop_r - 12.0 * s * 1.4).abs() < 0.001, "stock focus pop");
                    }
                    // Simulate a row crossing the ancestor viewport during a
                    // slide/scroll. Clipping the painter cannot resize controls.
                    let clip = Rect::from_min_max(
                        row.min + vec2(0.2 * row.width(), 2.0 * s), row.max,
                    );
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| assert_eq!(
                            paint_qam_slider_row_at_scale(&ui.painter().with_clip_rect(clip),
                                row, span, icon, fraction, true, false, s, 1.4),
                            g,
                        ),
                    );
                    textures.finish(&mut output);
                    assert!(output.shapes.iter().any(|clipped| {
                        matches!(&clipped.shape, Shape::Circle(c)
                            if c.fill == QamPalette::WHITE && c.center == center
                                && (c.radius - pop_r).abs() < 0.001)
                            && clipped.clip_rect == clip.intersect(g.ink_bounds)
                    }), "the knob and its hit stay on the measured lane");
                }
            }
        }
    }

    #[test]
    fn w52_qam_compact_switch_keeps_copy_and_overshoot_out_of_its_neighbor() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(32.0, 14.0), vec2(800.0, 600.0));
        let label = "Wireless power saving on this exceptionally small panel";
        for s in [0.85_f32, 1.0, 1.25, 1.42, 1.5] {
            for units in [24.0, 68.0, 300.0] {
                let row = Rect::from_min_size(pos2(81.5, 116.25),
                    vec2(units * s, TOGGLE_ROW_HEIGHT_CSS * s));
                let span = qam_content_span(row, s);
                let face = qam_toggle_pill(row, span, s);
                let copy_width = (face.left() - span.min).max(0.0);
                let copy_end = face.left() - (12.0 * s).min(copy_width * 0.20);
                let lane = Rect::from_min_max(pos2(copy_end, row.top()), row.max);
                for (on, thumb, rail) in [(false, -0.25, 0.0), (true, 1.25, 1.0)] {
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| paint_qam_toggle_row_sampled(
                            ui.painter(), row, span, QamRowIcon::NightMode, label, on,
                            true, false, s, Some((thumb, rail)),
                        ),
                    );
                    textures.finish(&mut output);
                    let mut has_copy = false;
                    let mut has_face = false;
                    let mut has_thumb = false;
                    for clipped in &output.shapes {
                        match &clipped.shape {
                            Shape::Text(t) if t.galley.text().starts_with("Wireless") => {
                                has_copy = true;
                                assert!(clipped.clip_rect.right() <= face.left() + 0.001);
                            }
                            Shape::Rect(r) if r.rect == face => has_face = true,
                            Shape::Circle(c) if c.fill == QamPalette::WHITE
                                && lane.contains(c.center) =>
                            {
                                has_thumb = true;
                                assert!(lane.expand(0.001).contains_rect(Rect::from_center_size(
                                    c.center, vec2(c.radius * 2.0, c.radius * 2.0),
                                )));
                            }
                            _ => {}
                        }
                    }
                    assert!(has_face && has_thumb);
                    if units == 300.0 {
                        assert!(has_copy, "ordinary width retains the caption");
                    }
                }
            }
        }
    }

    #[test]
    fn w41_qam_unknown_night_mode_keeps_pill_without_either_thumb() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 600.0));
        for scale in [1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            let row = Rect::from_min_size(pos2(100.0, 100.0), vec2(660.0, TOGGLE_ROW_HEIGHT_CSS * scale));
            let span = Rangef::new(130.0, 730.0);
            let right = (span.max - 3.3 * scale).max(span.min + TOGGLE_WIDTH_CSS * scale);
            let cy = row.center().y - 0.3 * scale;
            let rail = Rect::from_min_max(
                pos2(right - TOGGLE_WIDTH_CSS * scale, cy - TOGGLE_HEIGHT_CSS * scale * 0.5),
                pos2(right, cy + TOGGLE_HEIGHT_CSS * scale * 0.5),
            );
            for state in [Some(false), Some(true), None] {
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| match state {
                        Some(on) => paint_qam_toggle_row(ui.painter(), row, span, QamRowIcon::NightMode,
                            "Night mode", on, false, true, scale),
                        None => paint_qam_toggle_row_unavailable(ui.painter(), row, span, QamRowIcon::NightMode,
                            "Night mode", true, scale),
                    },
                );
                textures.finish(&mut out);
                let mut pill = false;
                let mut thumbs = Vec::new();
                for shape in &out.shapes {
                    match &shape.shape {
                        Shape::Rect(rect) if rect.rect.min.distance(rail.min) < 0.01
                            && rect.rect.max.distance(rail.max) < 0.01 => pill = true,
                        Shape::Circle(circle) if rail.contains(circle.center) && circle.fill == QamPalette::WHITE =>
                            thumbs.push(circle.center.x),
                        _ => {}
                    }
                }
                assert!(pill, "known and unknown all preserve identical pill bounds");
                match state {
                    Some(on) => {
                        assert_eq!(thumbs.len(), 1);
                        assert_eq!(thumbs[0] > rail.center().x, on);
                    }
                    None => assert!(thumbs.is_empty(), "unknown has no endpoint ink"),
                }
            }
        }
    }

    #[test]
    fn w06_battery_summary_fixture_diagnostics_do_not_move_or_paint_ink() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let pane = Rect::from_min_size(Pos2::ZERO, vec2(300.0, 100.0));
        let row = Rect::from_min_size(pos2(0.0, 15.0), vec2(300.0, 60.0));
        let mut previous = None;
        for detail in [None, Some("4.2 W · 31 C")] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(pane), ..Default::default() },
                |ui| paint_qam_battery_hero(
                    ui.painter(), row, Rangef::new(16.0, 286.0), Some(100),
                    false, true, "Full", detail, false, 1.0,
                ),
            );
            textures.finish(&mut out);
            let text: Vec<_> = out.shapes.iter().filter_map(|item| match &item.shape {
                Shape::Text(t) => Some((t.galley.text(), t.pos)),
                _ => None,
            }).collect();
            assert_eq!(text.len(), 1);
            assert_eq!(text[0].0, "Full");
            if let Some(pos) = previous {
                assert_eq!(text[0].1, pos);
            }
            previous = Some(text[0].1);
        }
    }

    #[test]
    fn w52_battery_summary_measures_full_galleys_at_native_scale_and_narrow_width() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (dpr, text_pct) in [(1.0, 100), (1.25, 125), (REFERENCE_DPR, 100), (1.5, 150)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.entry(egui::ViewportId::ROOT).or_default()
                .native_pixels_per_point = Some(dpr);
            let s = qam_calibrated_scale(screen, dpr, dpr, text_pct, false);
            let mut cases = Vec::new();
            let mut out = ctx.run_ui(input, |ui| {
                cases.clear();
                for (i, (label, width)) in [
                    ("Full", 430.0), ("电量充满", 430.0), ("Chargée", 205.0),
                    ("Reste de batterie", 155.0), ("Идёт зарядка", 155.0), ("7%", 155.0),
                ].into_iter().enumerate() {
                    let row = Rect::from_min_size(pos2(40.0, 15.0 + i as f32 * 130.0), vec2(width, 66.0 * s));
                    let span = Rangef::new(row.left() + 8.0, row.right() - 8.0);
                    let content = BatterySummary {
                        label, level: None, fill: QamPalette::WHITE,
                        ink: QamPalette::WHITE, lightning: false,
                    };
                    paint_battery_summary(ui.painter(), row, span, s, &content);
                    cases.push((label, row, span));
                }
            });
            textures.finish(&mut out);
            assert_eq!(cases.len(), 6);
            for (index, (label, row, span)) in cases.into_iter().enumerate() {
                let (shape, clip) = out.shapes.iter().find_map(|item| match &item.shape {
                    Shape::Text(text) if text.galley.text() == label => Some((text, item.clip_rect)),
                    _ => None,
                }).expect("complete battery label");
                let bounds = shape.galley.mesh_bounds.translate(shape.pos.to_vec2());
                assert!(!shape.galley.elided && clip.contains_rect(bounds), "{dpr} {label}");
                assert!(bounds.left() >= span.min && bounds.right() <= span.max, "{dpr} {label}");
                assert!(row.contains_rect(bounds), "{dpr} {label}");
                if index < 2 {
                    assert!((shape.pos.x - span.min - 30.0 * s).abs() < 0.01, "{dpr} {label}");
                } else {
                    assert!(shape.pos.x > span.min + (23.8 * s).min(span.span() * 0.23));
                }
                let font = &shape.galley.job.sections[0].format.font_id;
                assert_eq!(font.family, FontFamily::Proportional);
                if index < 2 {
                    assert_eq!(font.size, 36.0 * s);
                } else {
                    assert!(font.size <= 36.0 * s);
                }
            }
        }
    }

    #[test]
    fn w36_rail_unread_fits_compact_slots_without_moving_inside_slide_clip() {
        for slot in [
            Rect::from_min_size(pos2(19.0, 15.0), vec2(90.0, 90.0)),
            Rect::from_min_size(pos2(19.0, 15.0), vec2(29.0, 24.0)),
        ] {
            for scale in [1.0, 1.42, 1.5, 2.13] {
                assert!(rail_unread_badge(slot, slot, 0, scale).is_none());
                for (unread, label) in [(1, "1"), (99, "99"), (100, "99+"), (usize::MAX, "99+")] {
                    let (badge, fitted, actual) = rail_unread_badge(slot, slot, unread, scale).unwrap();
                    assert_eq!(actual, label);
                    assert!(slot.contains_rect(badge) && fitted > 0.0 && fitted <= scale);
                    let sliced = Rect::from_min_max(slot.min, pos2(badge.center().x, slot.bottom()));
                    assert!(sliced.intersect(badge).is_positive());
                    assert!(rail_unread_badge(slot, sliced, unread, scale).is_none());
                    let revealed = Rect::from_min_max(slot.min, pos2(badge.right(), slot.bottom()));
                    assert_eq!(rail_unread_badge(slot, revealed, unread, scale).unwrap().0, badge);
                }
            }
        }
    }

    #[test]
    fn w52_qam_audio_ink_distinguishes_volume_from_mute_and_missing_readback() {
        use QamRowIcon::*;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let cases = [
            (VolumeSpeaker, 0.35, VolumeSpeaker, 2, 0, 0),
            (VolumeSpeaker, 0.0, VolumeZero, 0, 0, 0),
            (VolumeMuted, 0.0, VolumeMuted, 0, 2, 0),
            (VolumeMuted, 0.35, VolumeMuted, 0, 2, 0),
            (VolumeSpeaker, f32::NAN, VolumeUnavailable, 1, 0, 1),
            (VolumeMuted, f32::NAN, VolumeUnavailable, 1, 0, 1),
        ];
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [68.0, 300.0] {
                let row = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, 44.0) * s);
                let span = qam_content_span(row, s);
                for (icon, fraction, expect, waves_or_mark, cross, dot) in cases {
                    assert_eq!(quick_slider_icon(icon, fraction), expect);
                    let g = qam_slider_geometry(row, span, icon, s);
                    assert_eq!(g, qam_slider_geometry(row, span, expect, s));
                    let icon_x = span.min.max(row.left());
                    let size = (g.ink_bounds.left() - icon_x).min(row.height());
                    let icon_rect = Rect::from_min_size(
                        pos2(icon_x, row.center().y - size * 0.5), vec2(size, size),
                    );
                    assert!(icon_rect.is_positive() && icon_rect.right() <= g.ink_bounds.left() + 0.001);
                    assert!(!g.contains(icon_rect.center(), fraction, 1.4));
                    for focused in [false, true] {
                        let mut output = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| assert_eq!(
                                paint_qam_slider_row_at_scale(
                                    ui.painter(), row, span, icon, fraction, focused, false, s, 1.4,
                                ),
                                g,
                            ),
                        );
                        textures.finish(&mut output);
                        let shapes = output.shapes.iter()
                            .filter(|painted| painted.clip_rect == icon_rect);
                        let mut paths = 0;
                        let mut segments = 0;
                        let mut circles = 0;
                        for shape in shapes {
                            match &shape.shape {
                                Shape::Rect(r) => assert_eq!(r.fill, if focused {
                                    QamPalette::WHITE
                                } else {
                                    QamPalette::SLIDER_ICON_INK
                                }),
                                Shape::Path(_) => paths += 1,
                                Shape::LineSegment { .. } => segments += 1,
                                Shape::Circle(_) => circles += 1,
                                _ => {}
                            }
                        }
                        // One filled path for the cone, plus waves or an unavailable mark.
                        assert_eq!((paths, segments, circles), (1 + waves_or_mark, cross, dot));
                        assert_eq!(g.pointer_bounds(fraction, 1.4).is_positive(), fraction.is_finite());
                        assert_eq!(output.shapes.iter().any(|painted| {
                            painted.clip_rect == g.ink_bounds
                                && matches!(&painted.shape, Shape::Circle(c) if c.fill == QamPalette::WHITE)
                        }), fraction.is_finite(), "only a measured level paints a knob");
                    }
                }
            }
        }
    }

    #[test]
    fn w52_qam_night_keeps_a_real_open_crescent_and_stays_left_of_the_switch() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            // Narrower than the stock 300 CSS row, with the icon column still present.
            let row = Rect::from_min_size(pos2(30.0, 40.0), vec2(145.0, 44.0) * s);
            let span = qam_content_span(row, s);
            let face = qam_toggle_pill(row, span, s);
            for (on, focused) in [(Some(false), false), (Some(true), true), (None, false)] {
                let mut output = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| {
                        if let Some(on) = on {
                            paint_qam_toggle_row(
                                ui.painter(), row, span, QamRowIcon::NightMode, "Night mode",
                                on, focused, false, s,
                            );
                        } else {
                            paint_qam_toggle_row_unavailable(
                                ui.painter(), row, span, QamRowIcon::NightMode, "Night mode", false, s,
                            );
                        }
                    },
                );
                textures.finish(&mut output);
                let painted = output.shapes.iter().find(|painted| matches!(&painted.shape, Shape::Mesh(_)))
                    .expect("crescent mesh");
                let Shape::Mesh(mesh) = &painted.shape else { unreachable!() };
                let ink = if focused { QamPalette::WHITE } else { QamPalette::FIELD_LABEL_INK };
                let left_middle = span.min.max(row.left()) + 7.0 * s;
                assert!(mesh.vertices.iter().all(|v| v.color == ink && v.pos.x > left_middle));
                assert!(row.contains_rect(painted.clip_rect) && painted.clip_rect.right() < face.left());
                let icon_shapes = || output.shapes.iter()
                    .filter(|shape| shape.clip_rect == painted.clip_rect);
                assert_eq!(icon_shapes().filter(|shape| matches!(&shape.shape, Shape::LineSegment { .. })).count(), 8);
                assert!(icon_shapes().any(|shape| matches!(&shape.shape, Shape::Circle(c)
                    if c.fill == Color32::TRANSPARENT && c.stroke.color == ink)));
                assert!(!icon_shapes().any(|shape| matches!(&shape.shape, Shape::Circle(c)
                    if c.fill != Color32::TRANSPARENT)));
            }
        }
    }

    #[test]
    fn w52_qam_rail_badges_never_share_ink_with_the_focus_pop_or_another_slot() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        for (w, h) in [(29.0, 24.0), (68.0, 90.0)] {
            let slot = Rect::from_min_size(pos2(18.0, 21.0), vec2(w, h));
            let next = slot.translate(vec2(0.0, h));
            for s in [1.0, 1.42, 1.50, 2.13] {
                for (icon, dot, count) in [
                    (QamTabIcon::Notifications, false, 1),
                    (QamTabIcon::Friends, false, 150),
                    (QamTabIcon::Plugins, true, 0),
                ] {
                    let marker = if dot {
                        let (center, radius) = rail_update_dot(slot, s);
                        rail_dot_rect(center, radius)
                    } else {
                        rail_unread_badge(slot, slot, count, s).unwrap().0
                    };
                    let (idle, _) = rail_icon_layout(slot, s, 1.0, [Some(marker), None]);
                    let pop = 26.5 / 24.0;
                    let (center, size) = rail_icon_layout(slot, s, pop, [Some(marker), None]);
                    assert!((center - idle).length_sq() < 0.001 && size > 0.5);
                    let ink = Rect::from_center_size(center, vec2(1.12, 1.12) * size);
                    assert!(slot.expand(0.001).contains_rect(ink) && !marker.intersects(ink));
                    assert!(slot.contains_rect(marker) && marker.bottom() < next.top());
                    let partial = Rect::from_min_max(slot.min, pos2(marker.center().x, slot.bottom()));
                    for draw_clip in [slot, partial] {
                        let mut output = ctx.run_ui(
                            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                            |ui| paint_qam_rail_tab_scaled(
                                &ui.painter().with_clip_rect(draw_clip),
                                slot, icon, true, true, dot, count, s, pop,
                            ),
                        );
                        textures.finish(&mut output);
                        let has_marker = output.shapes.iter().any(|painted| match &painted.shape {
                            Shape::Circle(c) => dot && c.fill == QamPalette::PLUGIN_DOT_ORANGE,
                            Shape::Rect(r) => !dot && r.rect == marker && r.fill == QamPalette::ACCENT_BLUE,
                            _ => false,
                        });
                        assert_eq!(has_marker, draw_clip == slot, "never show a sliced marker");
                    }
                }
            }
        }
    }

    #[test]
    fn w37_quick_slider_hits_the_painted_pop_at_125_and_150_percent() {
        for s in [1.42 * 1.25, 1.42 * 1.50] {
            let track = Rect::from_min_size(pos2(501.0, 248.0), egui::vec2(202.0 * s, 6.3 * s));
            let geometry = QuickSliderGeometry::new(track, 12.0 * s, track.expand(24.0 * s));
            for fraction in [0.0, 0.5, 1.0] {
                let center = geometry.thumb_center(fraction);
                let popped_ink = center + egui::vec2(0.0, 15.0 * s);
                assert!(!geometry.contains(popped_ink, fraction, 1.0));
                assert!(geometry.contains(popped_ink, fraction, 1.4));
                assert!(!geometry.contains(center + egui::vec2(0.0, 18.0 * s), fraction, 1.4));
                assert!((geometry.fraction_at(popped_ink.x) - fraction).abs() < 0.0001);
            }
            // A narrow collapsed rail does not manufacture a writable slider.
            let narrow = Rect::from_min_size(track.min, egui::vec2(10.0 * s, track.height()));
            let collapsed = QuickSliderGeometry::new(narrow, 12.0 * s, track.expand(24.0 * s));
            assert!(!collapsed.contains(narrow.center(), 0.5, 1.4));
        }
    }

    #[test]
    fn w47_quick_slider_keeps_real_bounded_travel_in_compact_drawers() {
        for factor in [1.0, 1.25, 1.5] {
            let s = 1.42 * factor;
            for width in [35.0, 56.0, 95.0, 298.6] {
                let row = Rect::from_min_size(pos2(20.0, 100.0), vec2(width, 44.0 * s));
                let geom = qam_slider_geometry(row, qam_content_span(row, s), QamRowIcon::VolumeSpeaker, s);
                assert!(geom.is_adjustable() && row.contains_rect(geom.track));
                let low = geom.thumb_center(0.0);
                let high = geom.thumb_center(1.0);
                assert!(high.x > low.x && row.contains(low) && row.contains(high));
                assert_eq!(geom.fraction_at(low.x), 0.0);
                assert!((geom.fraction_at(high.x) - 1.0).abs() < 0.0001);
                assert!(geom.contains(low, 0.0, 1.0));
                assert!(geom.contains(high, 1.0, 1.0));
            }
        }
    }

    #[test]
    fn w98_qam_row_border_uses_paint_only_clearance_and_keeps_ancestor_clip() {
        let row = Rect::from_min_max(pos2(5.0, 10.0), pos2(100.0, 30.0));
        let pane = Rect::from_min_max(pos2(0.0, 0.0), pos2(105.0, 40.0));
        let clip = row_border_paint_clip(row, pane, pane, 1.5);
        assert_eq!(clip, Rect::from_min_max(row.min, pos2(100.0, 31.5)));

        let ancestor = Rect::from_min_max(pos2(8.0, 20.0), pos2(98.0, 30.5));
        let clipped = row_border_paint_clip(row.intersect(ancestor), pane, ancestor, 1.5);
        assert_eq!(clipped, Rect::from_min_max(ancestor.min, ancestor.max));
        assert_eq!(row.bottom(), 30.0, "divider must not alter the hit rectangle");
        assert_eq!(row_border_paint_clip(Rect::NOTHING, pane, pane, 1.5), Rect::NOTHING);
    }

    #[test]
    fn w05_qam_standard_width_is_independent_of_raw_control_scale_at_1080p() {
        // Odin 3 runtime: 1920x1080 logical points (ppp=1.0) with user_scale=1.3 inflated raw_scale (1.495 / 1.74 / 1.90).
        let odin_screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for raw in [1.495_f32, 1.7407, 1.90] {
            let s = qam_calibrated_scale(odin_screen, raw, 1.0, 100, false);
            assert!((s - 1.42).abs() < 0.001, "raw={raw} -> s={s}");
            let g = compute_steam_qam_layout(odin_screen, 40.0 * s, 40.0 * s, s, 1.0, false);
            assert!((g.panel_rect.width() - 492.03).abs() < 0.5);
            assert!((g.rail_rect.width() - 67.45).abs() < 0.8);
            assert!((g.content_pane.width() - 424.58).abs() < 0.8);
            let slots = compute_rail_slots(g.rail_rect, 7, s);
            assert!((slots[0].height() - 90.88).abs() < 0.5);
            assert!((TOGGLE_ROW_HEIGHT_CSS * s - 60.35).abs() < 0.8);
            assert!((SLIDER_HANDLE_DIAMETER_CSS * s - 34.08).abs() < 0.5);
            assert!((TOGGLE_WIDTH_CSS * s - 53.96).abs() < 0.5);
            assert!((TOGGLE_HEIGHT_CSS * s - 31.24).abs() < 0.5);
        }
        // Headless CSS-point viewport (1352.11 x 760.56 @ ppp=1.42) yields 1.0 logical -> exact same physical pixels!
        let css_screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / 1.42, 1080.0 / 1.42));
        let hs = qam_calibrated_scale(css_screen, 1.0, 1.42, 100, false);
        assert!((hs - 1.0).abs() < 0.001, "headless s={hs}");
        // Accessibility large-text and high-contrast modes are never clamped down.
        assert!(qam_calibrated_scale(odin_screen, 1.90, 1.0, 125, false) > 1.70);
        assert_eq!(qam_calibrated_scale(odin_screen, 1.90, 1.0, 100, true), 1.90);
    }

    #[test]
    fn w05_qam_standard_1080p_edges_match_in_css_point_viewport() {
        let dpr = 1.42_f32;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / dpr, 1080.0 / dpr));
        let g = compute_steam_qam_layout(screen, 40.0, 39.0, 1.0, 1.0, false);
        assert!((g.panel_rect.width() - PANEL_DRAWER_WIDTH_CSS).abs() < 0.01);
        assert!((g.rail_rect.width() - RAIL_DRAWER_WIDTH_CSS).abs() < 0.01);
        assert!(g.panel_rect.width() < PANEL_WIDTH_CSS);
        assert!(g.rail_rect.width() < RAIL_WIDTH_CSS);
        assert!((g.content_pane.width() - (PANEL_DRAWER_WIDTH_CSS - RAIL_DRAWER_WIDTH_CSS)).abs() < 0.01);
        assert_eq!(g.content_pane.left(), g.divider_x);
        assert_eq!(g.content_pane.right(), g.panel_rect.right());
        assert_eq!(g.exposed_backdrop.right(), g.panel_rect.left());
        assert!((g.content_span_x.span() - 267.5).abs() < 0.5);
        assert!((g.panel_rect.left() * dpr - 1428.0).abs() < 0.5);
        assert!((g.divider_x * dpr - 1495.4).abs() < 0.6);
        // 7 centered 64px rail slots: top ~117 CSS px relative to rail top.
        let slots = compute_rail_slots(g.rail_rect, 7, 1.0);
        assert_eq!(slots.len(), 7);
        assert!(((slots[0].top() - g.rail_rect.top()) - 116.78).abs() < 1.5);
        assert!((slots[0].height() - 64.0).abs() < 0.01);
        assert!(slots.windows(2).all(|w| (w[0].bottom() - w[1].top()).abs() < 0.01));
        assert!(slots.iter().all(|r| g.rail_rect.expand(0.01).contains_rect(*r)));
        // Safe bottom clearance above footer bar.
        assert!((g.panel_rect.bottom() - g.viewport.bottom() - BOTTOM_SAFE_PAD_CSS).abs() < 0.01);
    }

    #[test]
    fn w05_qam_compact_zoom_and_partial_retraction_stay_in_viewport() {
        let origin = pos2(23.0, 17.0);
        for (available, s, expected_width, expected_rail) in [
            (1920.0, 1.42, 492.03, 67.45),
            (1920.0, 2.25, 779.625, 106.875),
            (220.0, 2.0, 198.0, 198.0 * 47.5 / 346.5),
            (0.0, 1.0, 0.0, 0.0),
        ] {
            let screen = Rect::from_min_size(origin, vec2(available, 360.0));
            for (extent, expected) in [(1.0, 1.0), (0.5, 0.5), (0.0, 0.0), (f32::NAN, 0.0)] {
                // This is not the measured 1080p output; the game host alone
                // must not force the native width, including at high zoom.
                let g = compute_steam_qam_layout_for_output(screen, 0.0, 42.0, s, extent, true, 1.0);
                let covered = g.panel_rect.intersect(g.bounds).width().max(0.0);
                assert!((covered - expected_width * expected).abs() < 0.01);
                assert!((g.rail_rect.width() - expected_rail).abs() < 0.01);
                assert!(g.panel_rect.left() >= screen.left() + available * 0.10 - 0.01);
                assert_eq!(g.exposed_backdrop.right(), g.panel_rect.left());
                assert_eq!(g.rail_rect.right(), g.content_pane.left());
                assert!(g.content_span_x.min >= g.content_pane.left());
                assert!(g.content_span_x.max <= g.content_pane.right());
                assert!(g.viewport.bottom() <= g.bounds.bottom());
            }
        }
        let bad = Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(1920.0, 1080.0));
        let g = compute_steam_qam_layout(bad, 0.0, 42.0, 1.42, 1.0, true);
        assert!(!g.bounds.is_positive());
        assert!(!g.panel_rect.is_positive());
        assert!(!g.exposed_backdrop.is_positive());
    }

    #[test]
    fn w52_qam_overlay_uses_live_output_profile_without_double_scaling() {
        for ppp in [1.0_f32, 1.42, 2.0] {
            for (physical, game, native) in [
                ([1920.0, 1080.0], true, true),
                ([1920.0, 1080.0], false, false),
                ([1918.0, 1080.0], true, false),
            ] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.set_pixels_per_point(ppp);
                let screen = Rect::from_min_size(pos2(7.0, 11.0), vec2(physical[0] / ppp, physical[1] / ppp));
                for zoom in [1.0_f32, 1.25, 1.5] {
                    for extent in [0.0_f32, 0.095, 0.6, 1.0, 0.6, 0.095, 0.0] {
                        let mut state = golden_quick_settings(&[]);
                        state.is_ingame = game;
                        state.extent = extent;
                        let s = REFERENCE_DPR * zoom / ppp;
                        let mut out = ctx.run_ui(egui::RawInput {
                            screen_rect: Some(screen), ..Default::default()
                        }, |ui| {
                            assert!((ui.ctx().pixels_per_point() - ppp).abs() < 0.001);
                            let g = paint_qam_overlay(ui.painter(), screen, s, &state).geometry;
                            let width = if native { 660.0 } else { PANEL_DRAWER_WIDTH_CSS * REFERENCE_DPR * zoom };
                            let rail = if native { 90.0 } else { RAIL_DRAWER_WIDTH_CSS * REFERENCE_DPR * zoom };
                            assert!((g.panel_rect.width() * ppp - width).abs() < 0.02);
                            assert!((g.rail_rect.width() * ppp - rail).abs() < 0.02);
                            assert!(((screen.right() - g.panel_rect.left()) * ppp - width * extent).abs() < 0.02);
                            assert_eq!(g.content_pane.left(), g.rail_rect.right());
                            assert_eq!(g.exposed_backdrop.right(), g.panel_rect.left());
                        });
                        textures.finish(&mut out);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_qam_shell_waits_for_visible_divider_pixel_and_bounds_header() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        for (extent, has_panel, has_divider, has_header) in [
            (0.0, false, false, false),
            (0.1, true, false, false),
            (89.75 / 660.0, true, false, false),
            (91.0 / 660.0, true, true, false),
            (0.35, true, true, true),
            (1.0, true, true, true),
            (0.35, true, true, true),
            (0.1, true, false, false),
            (0.0, false, false, false),
        ] {
            let g = compute_steam_qam_layout_for_output(screen, 0.0, 42.0, 2.13, extent, true, 1.0);
            // Use a painter deliberately wider than the physical output.
            let ancestor = screen.expand(200.0);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(ancestor), ..Default::default()
            }, |ui| {
                let p = ui.painter().with_clip_rect(ancestor);
                paint_qam_shell(&p, &g, 2.13);
                paint_qam_header(&p, &g, "Quick Settings", 2.13);
            });
            textures.finish(&mut out);
            let mut panel = false;
            let mut divider = false;
            let mut header = false;
            for item in out.shapes {
                match item.shape {
                    egui::Shape::Rect(r) if r.fill == QamPalette::PANEL_BG => panel = true,
                    egui::Shape::LineSegment { stroke, .. } if stroke.color == QamPalette::HAIRLINE => divider = true,
                    egui::Shape::Text(_) => {
                        header = true;
                        assert!(item.clip_rect.left() >= g.content_span_x.min);
                        assert!(item.clip_rect.right() <= g.content_span_x.max);
                    }
                    _ => continue,
                }
                assert!(g.visible_panel(ancestor).contains_rect(item.clip_rect));
            }
            assert_eq!((panel, divider, header), (has_panel, has_divider, has_header));
        }
    }

    #[test]
    fn bottom_row_never_half_clips_with_odin_extra_rows() {
        let extra = [
            QamExtraRow { icon: QamRowIcon::Bluetooth, label: "蓝牙快速连接", value: "hci0", focused: false },
            QamExtraRow { icon: QamRowIcon::Gear, label: "刷新设备", value: "", focused: false },
        ];
        let dpr = 1.42_f32;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / dpr, 1080.0 / dpr));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut res = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            res = Some(paint_qam_overlay(ui.painter(), screen, 1.0, &golden_quick_settings(&extra)));
        });
        textures.finish(&mut out);
        let res = res.unwrap();
        // Core 8 rows (brightness, volume, mic, 4 toggles, auto-scale) fit completely cleanly.
        assert_eq!(res.visible_rows, 8);
        // The extra row crossing the viewport bottom is withheld (never half-sliced); rows completely past bottom are Outside.
        assert_eq!(res.withheld_clipped_rows, 1);
        // Zero text shapes leak past viewport bottom or get half-sliced across viewport.bottom().
        for entry in &out.shapes {
            if let Shape::Text(t) = &entry.shape {
                let bounds = Rect::from_min_size(t.pos, t.galley.size());
                if bounds.left() >= res.geometry.content_pane.left() && bounds.top() >= res.geometry.viewport.top() {
                    assert!(
                        bounds.bottom() <= res.geometry.viewport.bottom() + 1.0,
                        "text {:?} clipped bottom: {:?} vs {:?}",
                        t.galley.text(),
                        bounds,
                        res.geometry.viewport
                    );
                }
            }
        }
        // Scrolling down cleanly reveals `刷新设备` completely above the footer!
        let max_scroll = clamp_scroll_offset(res.content_height, res.geometry.viewport.height(), 9999.0);
        assert!(max_scroll > 0.0);
        let mut scrolled_state = golden_quick_settings(&extra);
        scrolled_state.scroll_offset_css = max_scroll;
        let mut scrolled_res = None;
        let mut out2 = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            scrolled_res = Some(paint_qam_overlay(ui.painter(), screen, 1.0, &scrolled_state));
        });
        textures.finish(&mut out2);
        let refresh = out2.shapes.iter().find_map(|e| match &e.shape {
            Shape::Text(t) if t.galley.text() == "刷新设备" => Some(Rect::from_min_size(t.pos, t.galley.size())),
            _ => None,
        }).expect("scrolled bottom reveals 刷新设备");
        let vp = scrolled_res.unwrap().geometry.viewport;
        assert!(refresh.top() >= vp.top() && refresh.bottom() <= vp.bottom() + 1.0);
    }

    #[test]
    fn quick_settings_performance_soundtrack_help_render_cleanly_at_all_scales() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (w, h, s) in [(1280.0, 720.0, 1.0), (1352.11, 760.56, 1.0), (1920.0, 1080.0, 1.5), (640.0, 480.0, 0.85)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
            let perf = QamOverlayState {
                active_tab: QamTabIcon::Performance,
                rail_tabs: &DEFAULT_RAIL_TABS_7,
                rail_focused: true,
                decky_update_dot: true,
                unread_notifications: 0,
                unread_friends: 0,
                extent: 1.0,
                is_ingame: false,
                header_h: 40.0 * s,
                footer_h: 40.0 * s,
                scroll_offset_css: 0.0,
                paint_backdrop_veil: true,
                content: QamTabContent::Performance(PerformanceView {
                    title: "性能",
                    battery_percent: Some(100),
                    battery_charging: false,
                    battery_full: true,
                    battery_status: "电量充满",
                    wattage_detail: Some("100% · 4.2 W · 31.0 °C"),
                    battery_focused: false,
                    overlay_label: "性能叠加界面等级",
                    overlay_level: 2,
                    overlay_ticks: ["关闭", "1", "2", "3", "4"],
                    overlay_focused: false,
                    profile_label: "性能配置文件",
                    profile_value: "均衡",
                    profile_focused: false,
                    view_toggle_label: "基础视图",
                    view_toggle_focused: false,
                    advanced_view: true,
                    settings_heading: "性能设置",
                    settings_subtitle: "正在使用默认配置文件",
                    frame_limit_label: "帧率限制",
                    frame_limit_value: "120 FPS (120 Hz)",
                    frame_limit_fraction: 1.0,
                    frame_limit_ticks: ["24", "120"],
                    disable_frame_limit_label: "禁用帧率限制",
                    disable_frame_limit: false,
                    allow_tearing_label: "允许撕裂",
                    allow_tearing: true,
                    half_rate_label: "半速率着色",
                    half_rate: true,
                    manual_gpu_label: "手动 GPU 频率",
                    manual_gpu: false,
                    scaling_mode_label: Some("缩放模式"),
                    scaling_mode_index: 0,
                    scaling_mode_ticks: &["自动", "整数", "适应", "拉伸", "填充"],
                    scaling_filter_label: Some("缩放滤波器"),
                    scaling_filter_index: 0,
                    scaling_filter_ticks: &["线性", "像素", "锐化"],
                    overlay_in_steam_label: Some("在 Steam 内显示性能叠加界面"),
                    overlay_in_steam: true,
                    reset_label: "重置为默认设置",
                    reset_focused: false,
                }),
            };
            let notifications = QamOverlayState {
                active_tab: QamTabIcon::Notifications,
                content: QamTabContent::Notifications(NotificationsView {
                    title: "通知",
                    summary_heading: "1 条未读",
                    settings_label: "设置",
                    settings_focused: false,
                    empty_label: "没有新通知",
                    items: &[NotificationCard {
                        title: "好友邀请",
                        age: "2 分钟前",
                        unread: true,
                        focused: true,
                    }],
                }),
                ..perf
            };
            let friends = QamOverlayState {
                active_tab: QamTabIcon::Friends,
                content: QamTabContent::Friends(FriendsView {
                    title: "好友",
                    open_friends_label: "查看全部好友",
                    open_friends_focused: false,
                    empty_label: "暂无在线好友",
                    items: &[FriendCard {
                        name: "AuroraPlayer",
                        status: "正在游戏中",
                        status_color: QamPalette::BATTERY_GREEN,
                        unread: 2,
                        focused: true,
                    }],
                }),
                ..perf
            };
            let plugins = QamOverlayState {
                active_tab: QamTabIcon::Plugins,
                content: QamTabContent::Plugins(PluginsView {
                    title: "Decky",
                    section_heading: "已安装插件",
                    empty_label: "尚未安装插件",
                    plugins: &[PluginCard {
                        name: "PowerTools",
                        version_or_status: "v1.4",
                        update_available: true,
                        focused: true,
                    }],
                }),
                ..perf
            };
            let soundtrack = QamOverlayState {
                active_tab: QamTabIcon::Soundtrack,
                content: QamTabContent::Soundtrack {
                    title: "原声音轨",
                    browse_label: "浏览原声音轨",
                    focused: false,
                },
                ..perf
            };
            let help = QamOverlayState {
                active_tab: QamTabIcon::Help,
                content: QamTabContent::Help {
                    title: "帮助",
                    buttons: &["访问客服站点", "报告错误", "重放导览"],
                    focused_index: None,
                },
                ..perf
            };
            for state in [golden_quick_settings(&[]), notifications, friends, perf, soundtrack, help, plugins] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let res = paint_qam_overlay(ui.painter(), screen, s, &state);
                    assert!(res.geometry.panel_rect.width() <= screen.width() * 0.90 + 0.01);
                    assert!(res.visible_rows >= 1);
                });
                textures.finish(&mut out);
                assert!(!out.shapes.is_empty());
            }
            let mut dd_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let r = paint_qam_dropdown_overlay(ui.painter(), screen, &["节能", "均衡", "性能", "取消"], 1, true, s);
                assert!(r.is_positive() && r.width() <= screen.width() * 0.90 + 0.01);
            });
            textures.finish(&mut dd_out);
            assert!(!dd_out.shapes.is_empty());
        }
    }
}


#[cfg(test)]
mod m56n_actual_rail_ink {
    use super::*;

    #[test]
    fn badge_clearance_uses_emitted_glyph_bounds_across_optional_voice_reflow() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let numeric = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(FontFamily::Name("bold".into()), numeric);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        for ppp in [1.0_f32, 1.42, 2.0] {
            for native in [false, true] {
                for height in [372.0_f32, 1080.0] {
                    let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0 / ppp, height / ppp));
                    for pct in [100_u8, 150, 200] {
                        let s = qam_calibrated_scale(screen, 1.9 / ppp, ppp, pct, false);
                        let geom = compute_steam_qam_layout_for_output(
                            screen, 0.0, 0.0, s, 1.0, native, ppp,
                        );
                        for count in [7, 8] {
                            let slots = compute_rail_slots(geom.rail_rect, count, s);
                            assert_eq!(slots.len(), count);
                            assert!(slots.windows(2).all(|pair| pair[0].bottom() == pair[1].top()));
                            for (slot, icon, dot, unread) in [
                                (slots[0], QamTabIcon::Notifications, false, 127),
                                (slots[1], QamTabIcon::Friends, false, 98),
                                (slots[count - 1], QamTabIcon::Plugins, true, 0),
                            ] {
                                let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                                let mut out = ctx.run_ui(raw, |ui| {
                                    paint_qam_rail_tab_scaled(ui.painter(), slot, icon, true, true, dot,
                                        unread, s, 26.5 / 24.0);
                                });
                                textures.finish(&mut out);
                                let marker = out.shapes.iter().enumerate().find_map(|(index, sh)| match &sh.shape {
                                    Shape::Rect(r) if !dot && r.fill == QamPalette::ACCENT_BLUE => Some((index, r.rect)),
                                    Shape::Circle(c) if dot && c.fill == QamPalette::PLUGIN_DOT_ORANGE =>
                                        Some((index, rail_dot_rect(c.center, c.radius))),
                                    _ => None,
                                }).expect("complete slot has its full marker");
                                assert!(slot.contains_rect(marker.1));
                                // Check actual icon ink, not the helper's claimed envelope.
                                // Selected background is first and marker/text follow the glyph.
                                let ink: Vec<_> = out.shapes[..marker.0].iter()
                                    .filter(|sh| sh.clip_rect == out.shapes[marker.0].clip_rect)
                                    .filter(|sh| !matches!(&sh.shape, Shape::Rect(r)
                                        if r.fill == QamPalette::RAIL_TAB_FOCUSED_BG))
                                    .map(|sh| sh.shape.visual_bounding_rect())
                                    .filter(|r| r.is_positive())
                                    .collect();
                                assert!(!ink.is_empty(), "actual glyph must remain visible with its marker: {icon:?} {slot:?}");
                                assert!(ink.iter().all(|r| !r.intersects(marker.1)),
                                    "actual glyph overlaps marker: {icon:?} {slot:?} {marker:?} {ink:?}");
                                assert!(ink.iter().all(|r| slot.contains_rect(*r)),
                                    "actual glyph cannot spill into the next hit band");
                            }
                        }
                    }
                }
            }
        }
    }
}
