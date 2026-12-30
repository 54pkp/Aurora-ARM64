//! Stage 3 — Steam Game Mode Skin: Dual-Pane Settings Palette, Categories, and
//! `egui` 0.37 Painting Helpers.
//!
//! Provides the SteamOS / Steam Deck Game Mode settings visual tokens,
//! [`SteamSettingsCategory`] icon/title mapping, and painting primitives for
//! rail rows, section headers, value rows, and storage breakdown bars.

use super::steam_ui::settings_paint;
use egui::{Align2, Color32, Painter, Rect, pos2, vec2};
use i18n::Lang;
use crate::bigpicture::system::accessibility::fixed_label;
use ui::{icons, widgets as w};

use super::paint;
use super::steam_skin::{SpMetrics, SpPalette, SpTypography};

// ---------------------------------------------------------------------------
// Exact SteamOS / Steam Deck Game Mode Visual Tokens (single-source SpPalette)
// ---------------------------------------------------------------------------

/// Settings and Properties share PagedSettingsDialog's nav column (#2b2d33).
pub const COLOR_RAIL_BG: Color32 = SpPalette::PROPERTIES_NAV_BG;
/// 1px divider between category rail and content pane (`#3d4450`, `sp.css` `--color-greyneutral-8`).
pub const COLOR_DIVIDER: Color32 = SpPalette::GREYNEUTRAL_8;
/// PagedSettingsDialog's content column (#1a1c21).
pub const COLOR_CONTENT_BG: Color32 = SpPalette::PROPERTIES_CONTENT_BG;
/// Active D-pad focus pill background (`#ffffff`, `sp.css` `--color-accent-contrast`).
pub const COLOR_FOCUS_PILL: Color32 = SpPalette::FOCUS_BG;
/// Primary text color on white focus pill (`#0e141b`, `sp.css` `--color-greyneutral-2`).
pub const COLOR_FOCUS_TEXT: Color32 = SpPalette::FOCUS_INK;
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

// The official Settings Field ink sampled from o-76/o-78 on Odin 3.
pub(super) const COLOR_SETTING_LABEL: Color32 = Color32::from_rgb(0xdc, 0xde, 0xdf);
pub(super) const COLOR_SETTING_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_12;
pub(super) const COLOR_SETTING_VALUE: Color32 = SpPalette::BLUE_10;
// Read-only Field values are not links or choices (Settings reference §8, Info Row).
pub(super) const COLOR_INFO_LABEL: Color32 = SpPalette::GREYNEUTRAL_12;
pub(super) const COLOR_INFO_VALUE: Color32 = SpPalette::HIGH_EMPHASIS;
pub(super) const COLOR_SETTING_DANGER: Color32 = Color32::from_rgb(0xff, 0xa1, 0x92);
#[cfg(test)]
const COLOR_SETTING_FOCUS: Color32 = SpPalette::SETTINGS_FOCUS_END;
#[cfg(test)]
const COLOR_SETTING_CARD: Color32 = SpPalette::GREYNEUTRAL_6;
pub(super) const COLOR_SETTING_SELECTOR: Color32 = Color32::from_rgb(0x44, 0x46, 0x4d);

/// Maximum logical width of the right content column (`sp.css` 1100px).
pub const MAX_CONTENT_WIDTH: f32 = 1100.0;
/// Exact SteamOS standard settings row height in logical pixels.
pub const STANDARD_ROW_HEIGHT: f32 = 52.0;
/// Minimum pointer/touch target height floor in logical pixels.
pub const MIN_TOUCH_TARGET_PX: f32 = 44.0;

/// o-76/o-78/o-80: 23px field inset, 11–12px inter-card gap and a
/// 475×76px selector at the reference ~1.9x Settings scale.
pub(super) const SETTINGS_CARD_GAP: f32 = settings_paint::CARD_GAP;
pub(super) const SETTINGS_FIELD_PAD: f32 = 12.0;
pub(super) const SETTINGS_SELECTOR_WIDTH: f32 = 250.0;
pub(super) const SETTINGS_SELECTOR_HEIGHT: f32 = 40.0;

pub(super) fn settings_field_inset(width: f32, scale: f32) -> f32 {
    let width = if width.is_finite() { width.max(0.0) } else { 0.0 };
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    (SETTINGS_FIELD_PAD * scale).min(width * 0.12)
}

/// Compute scaled SteamOS settings rail row height enforcing the `>= 44.0px` touch target floor.
pub fn scaled_rail_row_height(s: f32) -> f32 {
    let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
    settings_paint::rail_row_height(s, MIN_TOUCH_TARGET_PX)
}

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

/// Derive a proportional layout/typography scale factor from a row's rendered height
/// relative to its 100% baseline height (`STANDARD_ROW_HEIGHT` or `16.0` for bars),
/// keeping all existing `pub fn` signatures unchanged while scaling cleanly at 150% DPI.
#[inline]
fn scale_from_height(height: f32, base_height: f32) -> f32 {
    if height.is_finite() && base_height.is_finite() && base_height > 0.0 && height > 0.0 {
        (height / base_height).clamp(0.625, 2.5)
    } else {
        1.0
    }
}

// ---------------------------------------------------------------------------
// 1. Live Steam Game Mode Settings Categories
// ---------------------------------------------------------------------------

/// Steam Game Mode / SteamOS settings categories mapped by `bigpicture/settings.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum SteamSettingsCategory {
    #[default]
    General,
    System,
    Security,
    Internet,
    Notifications,
    Display,
    Power,
    Audio,
    Bluetooth,
    Controller,
    Keyboard,
    Customization,
    Accessibility,
    Downloads,
    Storage,
    Library,
    Overlay,
    Account,
    #[cfg(target_os = "linux")]
    Compatibility,
    GameRecording,
    FriendsChat,
    Home,
    Interface,
    Cloud,
    Family,
    RemotePlay,
    Store,
    Voice,
}

// Mark a literal for the t! coverage scanner without translating it into the
// process language. The same key feeds the explicit and current-language paths.
macro_rules! catalog_key {
    (t!($key:literal)) => { $key };
}

impl SteamSettingsCategory {
    const fn title_key(self) -> &'static str {
        match self {
            Self::General => catalog_key!(t!("General")),
            Self::System => catalog_key!(t!("System")),
            Self::Security => catalog_key!(t!("Security|gap19-title")),
            Self::Internet => catalog_key!(t!("Internet")),
            Self::Notifications => catalog_key!(t!("Notifications")),
            Self::Display => catalog_key!(t!("Display")),
            Self::Power => catalog_key!(t!("Power")),
            Self::Audio => catalog_key!(t!("Audio")),
            Self::Bluetooth => catalog_key!(t!("Bluetooth")),
            Self::Controller => catalog_key!(t!("Controller")),
            Self::Keyboard => catalog_key!(t!("Keyboard")),
            Self::Customization => catalog_key!(t!("Customization")),
            Self::Accessibility => catalog_key!(t!("Accessibility")),
            Self::Downloads => catalog_key!(t!("Downloads")),
            Self::Storage => catalog_key!(t!("Storage")),
            Self::Library => catalog_key!(t!("Library")),
            Self::Overlay => catalog_key!(t!("In Game")),
            Self::Account => catalog_key!(t!("Account")),
            #[cfg(target_os = "linux")]
            Self::Compatibility => catalog_key!(t!("Compatibility")),
            Self::GameRecording => catalog_key!(t!("Game Recording")),
            Self::FriendsChat => catalog_key!(t!("Friends & Chat")),
            Self::Home => catalog_key!(t!("Home")),
            Self::Interface => catalog_key!(t!("Interface")),
            Self::Cloud => catalog_key!(t!("Cloud|settings_rail")),
            Self::Family => catalog_key!(t!("Family")),
            Self::RemotePlay => catalog_key!(t!("Remote Play")),
            Self::Store => catalog_key!(t!("Store")),
            Self::Voice => catalog_key!(t!("Voice")),
        }
    }

    /// English and Simplified Chinese compatibility accessors remain const.
    pub const fn title_en(self) -> &'static str { self.title(Lang::English) }
    pub const fn title_zh(self) -> &'static str { self.title(Lang::SimplifiedChinese) }

    /// Resolve the requested locale without changing the application's language.
    pub const fn title(self, lang: Lang) -> &'static str { fixed_label(lang, self.title_key()) }

    /// The live rail uses the translator's indexed lookup, not a catalog scan per frame.
    fn painted_title(self, lang: Lang) -> &'static str {
        if lang == i18n::language() { i18n::tr(self.title_key()) } else { self.title(lang) }
    }

    /// Shared monochrome SteamOS vector rail icon in `settings_paint::RailIcon`.
    pub(super) fn rail_icon(self) -> Option<settings_paint::RailIcon> {
        settings_paint::RailIcon::from_category_key(self.title_key())
    }

    /// Bundled Phosphor icon glyph from `ui::icons` (guaranteed zero-tofu PUA scalar).
    pub const fn icon(self) -> &'static str {
        match self {
            Self::General => icons::GEAR,
            Self::System => icons::GEAR,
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
            Self::Accessibility => icons::USER_CIRCLE,
            Self::Downloads => icons::DOWNLOAD,
            Self::Storage => icons::DRIVES,
            Self::Library => icons::BOOKS,
            Self::Overlay => icons::STACK,
            Self::Account => icons::USER_CIRCLE,
            #[cfg(target_os = "linux")]
            Self::Compatibility => icons::PUZZLE,
            Self::GameRecording => icons::CAMERA,
            Self::FriendsChat => icons::USERS,
            Self::Home => icons::HOUSE,
            Self::Interface => icons::MONITOR,
            Self::Cloud => icons::CLOUD_CHECK,
            Self::Family => icons::USERS,
            Self::RemotePlay => icons::MONITOR,
            Self::Store => icons::STORE,
            Self::Voice => icons::SPEAKER_HIGH,
        }
    }
}

// ---------------------------------------------------------------------------
// 2. SteamOS egui 0.37 Painting Helpers
// ---------------------------------------------------------------------------

/// One unobscured viewport for every Settings → Display focus state. Do not
/// let focus, a conditional row, pixel density, or a device identifier move the pane.
pub(super) fn display_rows_viewport(view: Rect, content_x: f32, width: f32, rows_top: f32, scale: f32) -> Rect {
    let pad = 12.0 * scale;
    let bottom = (view.bottom() - 6.0 * scale).max(view.top());
    let top = rows_top.clamp(view.top(), bottom);
    let left = (content_x - pad).clamp(view.left(), view.right());
    let right = (content_x + width + pad).clamp(left, view.right());
    Rect::from_min_max(pos2(left, top), pos2(right, bottom))
}

/// PageListItem contents scale around 12% horizontally, but not the hit area.
/// CSS viewport units use the full page width, not the rail width or physical DPI.
pub(super) fn rail_label_metrics(rect: Rect, viewport_w: f32, s: f32, hot: bool) -> (f32, f32, f32) {
    let inset = settings_paint::rail_label_inset(rect.width(), viewport_w, s);
    let zoom = if hot { settings_paint::CATEGORY_SCALE } else { 1.0 };
    let x = |offset: f32| settings_paint::category_x(rect, offset, zoom);
    (x(inset), x(inset + 36.0 * s), s * zoom)
}

#[derive(Clone, Copy)]
pub(super) struct SettingsRailRowState {
    pub selected: bool,
    pub focused: bool,
    pub launcher_reference_icons: bool,
}

fn launcher_rail_icon_box(icon_left: f32, cy: f32, scale: f32, ink_scale: f32) -> Rect {
    // Preserve the same centre when the selected icon grows, rather than
    // letting a different glyph's font advance move the icon rightward.
    Rect::from_center_size(pos2(icon_left + 11.5 * scale, cy), vec2(20.0, 20.0) * ink_scale)
}

/// Shared monochrome SteamOS rail icons for all launcher categories.
/// Delegates directly to `settings_paint::RailIcon` / `paint_rail_icon_by_key` so live
/// Settings and headless `settings_capture` render identical silhouettes.
fn paint_launcher_rail_icon(
    p: &Painter, slot: Rect, category: SteamSettingsCategory, ink: Color32, surface: Color32,
) -> bool {
    if let Some(icon) = category.rail_icon() {
        settings_paint::paint_rail_icon(p, slot, icon, ink, surface);
        true
    } else {
        settings_paint::paint_rail_icon_by_key(p, slot, category.title_key(), ink, surface)
    }
}

/// Focused rows fade from 40% Steam blue to transparent; active rows use 22%.
/// Only glyphs and text grow. Keep the existing pointer and controller rectangle.
#[cfg(test)]
pub(super) fn paint_settings_rail_row(
    painter: &Painter, rect: Rect, category: SteamSettingsCategory, lang: Lang,
    state: SettingsRailRowState, scale: f32, viewport_w: f32,
) {
    paint_settings_rail_row_with_reference(painter, rect, category, lang, state, scale, viewport_w, false);
}

pub(super) fn paint_settings_rail_row_with_reference(
    painter: &Painter,
    rect: Rect,
    category: SteamSettingsCategory,
    lang: Lang,
    state: SettingsRailRowState,
    scale: f32,
    viewport_w: f32,
    calibrated: bool,
) {
    let SettingsRailRowState { selected, focused, launcher_reference_icons } = state;
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }

    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let internet_selected = launcher_reference_icons && selected && !focused
        && matches!(category, SteamSettingsCategory::Internet) && rect.width() >= 96.0 * s;
    let measured = calibrated && launcher_reference_icons;
    let border = if internet_selected || measured { settings_paint::CATEGORY_TRANSPARENT_BORDER * s } else { 0.0 };
    if selected || focused {
        let focus_width = if !focused { 0.0 } else if measured { border } else { 2.0 * s };
        settings_paint::paint_category_highlight(painter, rect, border, focus_width);
    }

    let (icon_color, text_color) = if focused || selected {
        (Color32::WHITE, Color32::WHITE)
    } else {
        (COLOR_TEXT_PRIMARY, COLOR_TEXT_PRIMARY)
    };

    let center_y = rect.center().y;
    let (icon_x, text_x, ink_scale) = rail_label_metrics(rect, viewport_w, s, selected || focused);

    if internet_selected {
        let pad = settings_paint::rail_label_inset(rect.width(), viewport_w, s);
        let (icon_x, text_x) = settings_paint::unfocused_category_positions(rect, pad, border, s);
        let slot = Rect::from_center_size(pos2(icon_x, center_y), vec2(20.0, 20.0) * ink_scale);
        let p = painter.with_clip_rect(rect);
        settings_paint::paint_wireless_geometry(
            &p, slot, SpPalette::HIGH_EMPHASIS, None,
        );
        let line_height = settings_paint::CATEGORY_LINE * s;
        settings_paint::Caption {
            font_size: 16.0 * ink_scale, line_height,
            baseline: rect.center().y - line_height * 0.5 + settings_paint::CATEGORY_BASELINE * s,
        }.paint(&p, pos2(text_x, center_y), Align2::LEFT_CENTER, category.painted_title(lang),
            w::font(16.0 * ink_scale), SpPalette::HIGH_EMPHASIS);
        return;
    }

    if measured {
        let content = settings_paint::launcher_category_content(rect, viewport_w, s, selected || focused);
        let p = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        if rect.width() > 36.0 * s {
            let surface = settings_paint::rail_icon_surface(selected, focused);
            let custom = paint_launcher_rail_icon(
                &p.with_clip_rect(content.icon.intersect(rect)), content.icon, category, icon_color, surface,
            );
            if !custom {
                p.text(content.icon.center(), Align2::CENTER_CENTER, category.icon(),
                    w::font(content.icon.width()), icon_color);
            }
        }
        if content.label.width() > 4.0 {
            let label = category.painted_title(lang);
            let galley = settings_paint::launcher_category_galley(
                &p, label, w::font(16.0 * content.ink_scale), text_color,
                content.label.width(), content.ink_scale,
            );
            paint::line_galley(&p, content.label.left_center(), Align2::LEFT_CENTER, label, galley, text_color);
        }
        return;
    }

    if rect.width() > 36.0 * s {
        let icon_box = launcher_rail_icon_box(icon_x, center_y, s, ink_scale);
        let surface = settings_paint::rail_icon_surface(selected, focused);
        let custom = launcher_reference_icons && paint_launcher_rail_icon(
            &painter.with_clip_rect(icon_box.intersect(rect)), icon_box, category, icon_color, surface,
        );
        if !custom {
            painter.text(
                pos2(icon_x, center_y),
                Align2::LEFT_CENTER,
                category.icon(),
                w::font(20.0 * ink_scale),
                icon_color,
            );
        }
    }

    let max_text_w = (rect.right() - text_x - 10.0 * s).max(0.0);
    if max_text_w > 4.0 {
        let font = w::font(16.0 * ink_scale);
        paint::line(
            painter,
            pos2(text_x, center_y),
            Align2::LEFT_CENTER,
            category.painted_title(lang),
            font,
            text_color,
            max_text_w,
        );
    }
}

/// Paint-only separator between Settings groups. The launcher reference
/// (qa-dsh45) aligns both ends to the unzoomed row's horizontal padding.
/// Other Steam Settings variants keep the previous o-76 geometry.
pub(super) fn paint_settings_rail_divider(
    p: &Painter,
    rect: Rect,
    scale: f32,
    launcher_viewport_width: Option<f32>,
) {
    if !rect_is_finite(rect) || !rect.is_positive() || !rect.intersects(p.clip_rect()) {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let inset = launcher_viewport_width.map_or_else(
        || (26.0 * s).min(rect.width() * 0.19),
        |width| settings_paint::rail_label_inset(rect.width(), width, s),
    );
    let h = s.max(1.0).min(rect.height());
    settings_paint::paint_rail_divider(p, rect, rect.center().y, inset, h);
}

/// Scaled typography and rule metrics for the SteamOS settings section header.
pub fn settings_section_header_metrics(scale: f32) -> (f32, f32, f32) {
    let s = if scale.is_finite() { scale.max(0.5) } else { 1.0 };
    (18.0 * s, 14.0 * s, (1.0 * s).max(1.0))
}

/// Paint a section header in the right SteamOS content pane scaled by `scale`.
///
/// Delegates to the shared `settings_paint::paint_section_subheader` painter
/// (`16 CSS px` medium `#DCDEDF` `SettingsDialogSubHeader` with zero divider
/// underline) and draws any optional `#8b929a` secondary subtitle below it.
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
    let (_, subtitle_px, _) = settings_section_header_metrics(s);
    let max_w = rect.width().max(1.0);
    if let Some(sub) = subtitle {
        let subheader = settings_paint::section_subheader_rect(rect.min, max_w, s, true);
        let title_rect = Rect::from_min_max(
            rect.min,
            pos2(rect.right(), subheader.bottom().min(rect.top() + 24.0 * s).min(rect.bottom())),
        );
        settings_paint::paint_section_subheader(painter, title_rect, title, w::font_medium(16.0 * s), s);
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
        let subheader = settings_paint::section_subheader_rect(rect.min, max_w, s, true);
        let title_rect = Rect::from_min_max(
            rect.min,
            pos2(rect.right(), subheader.bottom().min(rect.bottom())),
        );
        settings_paint::paint_section_subheader(painter, title_rect, title, w::font_medium(16.0 * s), s);
    }
}

/// Steam Settings fields are separate, small-radius cards. Draw within
/// the existing hit rect so the visual focus does not grow over card gaps.
pub(super) fn paint_settings_field_card(painter: &Painter, rect: Rect, focused: bool, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() || !rect.intersects(painter.clip_rect()) {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    settings_paint::paint_card(painter, rect, focused, s);
}

/// Main Settings content title, backed by the official Odin 3 System shot.
pub(super) fn paint_settings_page_title(p: &Painter, rect: Rect, title: &str, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    paint::line(
        &p, pos2(rect.left(), rect.center().y), Align2::LEFT_CENTER,
        title, w::font_bold(SpTypography::PAGE_TITLE * s), Color32::WHITE, rect.width(),
    );
}

/// Split a Settings Field once for wrapping, clipping and control placement.
#[derive(Clone, Copy)]
pub(super) struct SettingsToggleGeometry {
    pub label: Rect,
    pub track: Rect,
}

pub(super) fn settings_toggle_geometry(row: Rect, scale: f32, has_note: bool) -> SettingsToggleGeometry {
    if !rect_is_finite(row) || !row.is_positive() {
        return SettingsToggleGeometry { label: Rect::NOTHING, track: Rect::NOTHING };
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let inset = settings_field_inset(row.width(), s);
    let switch_inset = (16.0 * s).min(row.width() * 0.12);
    let track_right = row.right() - switch_inset;
    let track_w = (SpMetrics::TOGGLE_WIDTH * s).min((row.width() - inset - switch_inset) * 0.55);
    let track_h = (SpMetrics::TOGGLE_HEIGHT * s).min(row.height());
    let track_left = track_right - track_w;
    let label_left = row.left() + inset;
    let gap = (12.0 * s).min((track_left - label_left) * 0.5);
    let label_right = track_left - gap;
    let center_offset = (row.height() - track_h) * 0.5;
    // In reference fields with descriptions the switch aligns to the first
    // line; wrapping the second line must not move it down the resulting row.
    let offset = if has_note { (SETTINGS_FIELD_PAD * s).min(center_offset) } else { center_offset };
    SettingsToggleGeometry {
        label: Rect::from_min_max(pos2(label_left, row.top()), pos2(label_right, row.bottom())),
        track: Rect::from_min_size(pos2(track_left, row.top() + offset), vec2(track_w, track_h)),
    }
}

pub(super) fn paint_settings_toggle_text(
    p: &Painter,
    label_rect: Rect,
    label: std::sync::Arc<egui::Galley>,
    note: Option<std::sync::Arc<egui::Galley>>,
    colors: (Color32, Color32),
    s: f32,
) {
    if !label_rect.is_positive() {
        return;
    }
    // A single glyph can exceed even a wrapped text budget. Clip both lines
    // rather than letting them paint under the toggle or outside the pane.
    let p = p.with_clip_rect(label_rect.intersect(p.clip_rect()));
    let label_h = label.size().y;
    let gap = 6.0 * s;
    let total_h = label_h + note.as_ref().map_or(0.0, |g| gap + g.size().y);
    let y = label_rect.center().y - total_h * 0.5;
    p.galley(pos2(label_rect.left(), y), label, colors.0);
    if let Some(note) = note {
        p.galley(pos2(label_rect.left(), y + label_h + gap), note, colors.1);
    }
}

/// Muted visual, but the thumb still represents the actual locked state.
pub(super) fn paint_locked_settings_toggle(p: &Painter, track: Rect, on: bool) {
    if !rect_is_finite(track) || !track.is_positive() {
        return;
    }
    let r = track.height().min(track.width()) * 0.5;
    settings_paint::paint_switch_track(p, track, SpPalette::GREYNEUTRAL_10);
    let x = if on { track.right() - r } else { track.left() + r };
    settings_paint::paint_switch_thumb(p, Some((pos2(x, track.center().y), r)), COLOR_TEXT_SECONDARY);
}

/// Paint a standard SteamOS settings value row (52px standard height).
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

    let s = scale_from_height(rect.height(), STANDARD_ROW_HEIGHT);
    paint_settings_field_card(painter, rect, focused, s);
    let label_color = COLOR_INFO_LABEL;
    let desc_color = COLOR_SETTING_SECONDARY;
    let value_color = COLOR_INFO_VALUE;

    let pad_x = settings_field_inset(rect.width(), s);
    let inner_left = rect.left() + pad_x;
    let inner_right = rect.right() - pad_x;
    let inner_w = (inner_right - inner_left).max(0.0);
    if inner_w <= 4.0 {
        return;
    }

    let value_font = w::font_semibold(15.0 * s);
    let value_max_w = if value.is_empty() {
        0.0
    } else {
        paint::text_width(painter, value, value_font.clone()).min(inner_w * 0.45)
    };

    if !value.is_empty() && value_max_w > 2.0 {
        let column = Rect::from_min_max(pos2(inner_right - value_max_w, rect.top()), pos2(inner_right, rect.bottom()));
        paint::line(
            &painter.with_clip_rect(column.intersect(painter.clip_rect())),
            pos2(inner_right, rect.center().y),
            Align2::RIGHT_CENTER,
            value,
            value_font,
            value_color,
            value_max_w,
        );
    }

    let label_gap = if value_max_w > 0.0 { (16.0 * s).min(inner_w * 0.12) } else { 0.0 };
    let label_max_w = (inner_w - value_max_w - label_gap).max(0.0);
    if label_max_w <= 4.0 {
        return;
    }

    let column = Rect::from_min_max(pos2(inner_left, rect.top()), pos2(inner_left + label_max_w, rect.bottom()));
    let clipped = painter.with_clip_rect(column.intersect(painter.clip_rect()));
    let painter = &clipped;
    let label_font = if focused {
        w::font_semibold(16.0 * s)
    } else {
        w::font(16.0 * s)
    };

    if let Some(desc) = description.filter(|d| !d.is_empty()) {
        let top_y = rect.center().y - 9.0 * s;
        let bottom_y = rect.center().y + 10.0 * s;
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
            w::font(12.5 * s),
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

/// Paint a segmented storage category breakdown bar (Games / Shaders / Compatdata / Workshop / Free)
/// via the shared `settings_paint::paint_storage_bar` painter (`#3D4450` free track, `2 CSS px` outer radius).
pub fn paint_storage_breakdown_bar(
    painter: &Painter,
    rect: Rect,
    segments: &[(f32, Color32)],
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = scale_from_height(rect.height(), 8.0);
    settings_paint::paint_storage_bar(painter, rect, segments, s);
}

/// Paint a measured, wrapped information row without adding an interactive target.
pub(super) fn paint_wrapped_settings_info(
    q: &Painter, r: Rect, pad_x: f32,
    label_g: std::sync::Arc<egui::Galley>, val_g: std::sync::Arc<egui::Galley>, s: f32,
) {
    let label_h = label_g.size().y;
    let val_h = val_g.size().y;
    paint_settings_field_card(q, r, false, s);
    let gap = 6.0 * s;
    let top_y = r.center().y - (label_h + gap + val_h) * 0.5;
    q.galley(
        pos2(r.left() + pad_x, top_y),
        label_g,
        COLOR_INFO_LABEL,
    );
    q.galley(
        pos2(r.left() + pad_x, top_y + label_h + gap),
        val_g,
        COLOR_INFO_VALUE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w27_long_value_and_description_use_separate_clips() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let row = Rect::from_min_size(pos2(40.0, 60.0), vec2(134.0, 52.0));
        let label = "\u{957f}\u{6807}\u{9898}".repeat(12);
        let value = "\u{53c2}\u{6570}".repeat(12);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_settings_value_row(ui.painter(), row, &label, Some("Description"), &value, true);
        });
        textures.finish(&mut out);
        let find_clip = |text: &str| out.shapes.iter().find_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.galley.job.text == text => Some(c.clip_rect),
            _ => None,
        }).unwrap();
        let a = find_clip(&label);
        let b = find_clip(&value);
        assert!(row.contains_rect(a) && row.contains_rect(b) && a.right() < b.left());
        assert_eq!(find_clip("Description"), a);
    }

    use crate::bigpicture::steam_skin::wcag_contrast_ratio;

    #[test]
    fn account_category_uses_the_account_catalog_spelling() {
        assert_eq!(SteamSettingsCategory::Account.title(Lang::SimplifiedChinese), "账号");
        assert_eq!(SteamSettingsCategory::Account.title(Lang::English), "Account");
    }

    #[test]
    fn rail_homographs_keep_their_context_without_showing_the_key_suffix() {
        use SteamSettingsCategory::*;
        assert_eq!(Security.title_key(), "Security|gap19-title");
        assert_eq!(Cloud.title_key(), "Cloud|settings_rail");
        assert_eq!(Overlay.title_en(), "In Game");
        assert_eq!(Cloud.title_en(), "Cloud");
        for lang in Lang::ALL {
            for category in [Account, Security, Cloud, Overlay] {
                let title = category.title(lang);
                assert!(!title.is_empty() && !title.contains('|'));
                assert_eq!(category.painted_title(lang), title);
            }
        }
    }

    #[test]
    fn w10_settings_page_title_uses_official_white_without_underline() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let rect = Rect::from_min_size(pos2(256.0, 72.0), vec2(900.0, 54.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_page_title(ui.painter(), rect, "System", 1.5);
        });
        textures.finish(&mut out);
        let mut found = false;
        for clipped in out.shapes {
            match clipped.shape {
                egui::Shape::Text(t) if t.galley.job.text == "System" => {
                    assert!(rect.contains(t.pos));
                    assert_eq!(t.fallback_color, Color32::WHITE);
                    assert!((t.galley.job.sections[0].format.font_id.size - 33.0).abs() < 0.01);
                    assert_eq!(clipped.clip_rect, rect);
                    found = true;
                }
                egui::Shape::Rect(r) => assert!(
                    !(r.rect.left() == rect.left() && r.rect.right() == rect.right() && r.rect.bottom() == rect.bottom()),
                    "the official page title has no underline",
                ),
                _ => {}
            }
        }
        assert!(found);
    }

    #[test]
    fn w10_toggle_has_valve_dimensions_and_never_overlaps_label_on_narrow_settings() {
        for scale in [0.65_f32, 1.0, 1.3, 1.5, 2.0] {
            for logical_width in [12.0, 48.0, 80.0, 120.0, 600.0] {
                let row = Rect::from_min_size(pos2(22.0, 42.0), vec2(logical_width * scale, 56.0 * scale));
                let g = settings_toggle_geometry(row, scale, true);
                assert!(row.expand(0.001).contains(g.track.min) && row.expand(0.001).contains(g.track.max));
                assert!(g.label.left() >= row.left() && g.label.right() > g.label.left());
                assert!(g.label.right() <= g.track.left());
                if logical_width >= 120.0 {
                    assert!((g.track.width() - 38.0 * scale).abs() < 0.001);
                    assert!((g.track.height() - 22.0 * scale).abs() < 0.001);
                    assert!(g.track.left() - g.label.right() >= 12.0 * scale - 0.001);
                }
            }
        }
    }

    #[test]
    fn w10_disabled_toggle_paints_actual_thumb_side_and_clips_overlong_text() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 360.0));
        let row = Rect::from_min_size(pos2(40.0, 30.0), vec2(100.0, 70.0));
        let g = settings_toggle_geometry(row, 1.5, true);
        let off_track = g.track.translate(vec2(0.0, 80.0));
        let label = "Only enabled input language remains on";
        let note = "Can't disable the last input language";
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let make_unwrapped = |str: &str| p.layout_no_wrap(str.to_owned(), w::font(16.0), Color32::WHITE);
            paint_settings_toggle_text(p, g.label, make_unwrapped(label), Some(make_unwrapped(note)),
                (COLOR_SETTING_LABEL, COLOR_SETTING_SECONDARY), 1.5);
            paint_locked_settings_toggle(p, g.track, true);
            paint_locked_settings_toggle(p, off_track, false);
        });
        textures.finish(&mut out);
        for expected in [label, note] {
            let emitted = out.shapes.iter().find(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == expected)).expect("production text painter emitted both lines");
            assert_eq!(emitted.clip_rect, g.label);
        }
        let circles: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Circle(c) if c.fill.a() == 255 => Some(c),
            _ => None,
        }).collect();
        let shadows = out.shapes.iter().filter(|s| matches!(&s.shape,
            egui::Shape::Circle(c) if c.fill.a() > 0 && c.fill.a() < 255)).count();
        assert_eq!(circles.len(), 2);
        assert_eq!(shadows, 6);
        let on = circles[0];
        let off = circles[1];
        assert_eq!((on.fill, off.fill), (COLOR_TEXT_SECONDARY, COLOR_TEXT_SECONDARY));
        assert!((on.center.x - (g.track.right() - on.radius)).abs() < 0.001);
        assert!((off.center.x - (off_track.left() + off.radius)).abs() < 0.001);
        assert!(on.center.x > g.track.center().x && off.center.x < off_track.center().x);
    }

    #[test]
    fn settings_categories_have_non_empty_icons_and_localized_titles() {
        let cats = [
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
            SteamSettingsCategory::Accessibility,
            SteamSettingsCategory::Downloads,
            SteamSettingsCategory::Storage,
            SteamSettingsCategory::Library,
            SteamSettingsCategory::Overlay,
            SteamSettingsCategory::Account,
            #[cfg(target_os = "linux")]
            SteamSettingsCategory::Compatibility,
            SteamSettingsCategory::GameRecording,
            SteamSettingsCategory::FriendsChat,
            SteamSettingsCategory::Home,
            SteamSettingsCategory::Interface,
            SteamSettingsCategory::Cloud,
            SteamSettingsCategory::Family,
            SteamSettingsCategory::Store,
        ];
        for cat in cats {
            assert!(!cat.icon().is_empty());
            assert!(!cat.title(Lang::English).is_empty());
            assert!(!cat.title(Lang::SimplifiedChinese).is_empty());
        }
    }

    #[test]
    fn section_header_metrics_scale_and_guard_nan() {
        let (t_odin, s_odin, r_odin) = settings_section_header_metrics(2.07);
        assert!((t_odin - 18.0 * 2.07).abs() < 1e-3);
        assert!((s_odin - 14.0 * 2.07).abs() < 1e-3);
        assert!((r_odin - 2.07).abs() < 1e-3);

        let (t_nan, s_nan, r_nan) = settings_section_header_metrics(f32::NAN);
        assert_eq!((t_nan, s_nan, r_nan), (18.0, 14.0, 1.0));
    }

    #[test]
    fn settings_hit_targets_focus_contrast_and_painters() {
        assert!(wcag_contrast_ratio(COLOR_FOCUS_TEXT, COLOR_FOCUS_PILL) >= 7.0);

        assert!(STANDARD_ROW_HEIGHT >= MIN_TOUCH_TARGET_PX);
        for s in [0.67_f32, 1.0, 1.5, 0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(scaled_rail_row_height(s) >= 44.0, "rail height failed for scale {s}");
        }

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_settings_rail_row(p, Rect::from_min_size(pos2(12.0, 16.0), vec2(256.0, 44.0)), SteamSettingsCategory::Display, Lang::English, SettingsRailRowState { selected: true, focused: true, launcher_reference_icons: false }, 1.0, 1280.0);
            paint_settings_section_header_scaled(p, Rect::from_min_size(pos2(300.0, 20.0), vec2(600.0, 48.0)), "Display", Some("HDR and scaling"), 1.0);
            paint_settings_value_row(p, Rect::from_min_size(pos2(300.0, 80.0), vec2(600.0, 52.0)), "Refresh", Some("Panel Hz"), "120 Hz", false);
            paint_storage_breakdown_bar(p, Rect::from_min_size(pos2(300.0, 140.0), vec2(600.0, 16.0)), &[(0.4, COLOR_ACCENT), (0.2, COLOR_TEXT_SECONDARY)]);
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn settings_painters_draw_rail_fades_and_discrete_cards_with_readable_text() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 480.0));
        let rail = [40.0, 96.0, 152.0].map(|y| Rect::from_min_size(pos2(24.0, y), vec2(280.0, 52.0)));
        let idle = Rect::from_min_size(pos2(342.0, 40.0), vec2(500.0, 52.0));
        let focused = idle.translate(vec2(0.0, 56.0));
        let clip = screen.shrink(8.0);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let painter = ui.painter().with_clip_rect(clip);
                for (index, rect) in rail.into_iter().enumerate() {
                    paint_settings_rail_row(
                        &painter, rect, SteamSettingsCategory::Display, Lang::English,
                        SettingsRailRowState { selected: index != 2, focused: index == 1, launcher_reference_icons: false }, 1.0, screen.width(),
                    );
                }
                paint_settings_value_row(&painter, idle, "Idle label", None, "120 Hz", false);
                paint_settings_value_row(&painter, focused, "Focused label", Some("Explanation"), "90 Hz", true);
            },
        );
        textures.finish(&mut out);
        let has_rect = |rect, color: Option<Color32>| {
            out.shapes.iter().any(|clipped| {
                clipped.clip_rect == clip
                    && matches!(&clipped.shape, egui::Shape::Rect(shape)
                        if shape.rect == rect && color.is_none_or(|c| shape.fill == c))
            })
        };
        let mesh_for = |rect: Rect| {
            out.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(mesh) if mesh.vertices.first().is_some_and(|v| v.pos == rect.left_top()) => {
                    assert_eq!(clipped.clip_rect, clip);
                    Some(mesh)
                }
                _ => None,
            })
        };
        for (rect, opacity) in [(rail[0], 56), (rail[1], 102)] {
            let mesh = mesh_for(rect).expect("active rail row uses a fade mesh");
            assert_eq!(mesh.vertices.len(), 4);
            let expected_blue = Color32::from_rgba_unmultiplied(26, 159, 255, opacity);
            assert_eq!(mesh.vertices[0].color, expected_blue);
            assert_eq!(mesh.vertices[0].color.a(), opacity);
            assert_eq!(mesh.vertices[3].color.a(), opacity);
            assert_eq!(mesh.vertices[1].color.a(), 0);
            assert_eq!(mesh.vertices[2].color.a(), 0);
            let marker = Rect::from_min_size(rect.min, vec2(2.0, rect.height()));
            assert_eq!(has_rect(marker, Some(COLOR_ACCENT)), rect == rail[1],
                "the focus border must leave the rail when focus moves into the active page");
            assert!(!has_rect(rect, None), "active rail must not cover the fade with a pill");
        }
        assert!(!has_rect(rail[2], None) && mesh_for(rail[2]).is_none());
        assert!(has_rect(idle, Some(Color32::from_rgb(0x23, 0x26, 0x2e))));
        assert!(has_rect(focused, Some(Color32::from_rgb(0x38, 0x3a, 0x41))));
        for rect in [idle, focused] {
            let rule = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 1.0), rect.max);
            assert!(!has_rect(rule, None), "cards must not draw the old line over their gap");
        }
        for (label, bg) in [
            ("Idle label", COLOR_SETTING_CARD),
            ("120 Hz", COLOR_SETTING_CARD),
            ("Focused label", COLOR_SETTING_FOCUS),
            ("Explanation", COLOR_SETTING_FOCUS),
            ("90 Hz", COLOR_SETTING_FOCUS),
        ] {
            let text = out.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text),
                _ => None,
            }).expect("real settings painter must emit every label and value");
            assert!(wcag_contrast_ratio(text.fallback_color, bg) >= 4.5, "{label}");
            if label.ends_with("Hz") {
                assert_eq!(text.fallback_color, Color32::WHITE, "read-only values are not blue links");
            } else if label.ends_with("label") {
                assert_eq!(text.fallback_color, Color32::from_rgb(0xb8, 0xbc, 0xbf));
            }
        }
        assert!(wcag_contrast_ratio(COLOR_SETTING_DANGER, COLOR_SETTING_FOCUS) >= 4.5);
    }

    #[test]
    fn w22_launcher_rail_icons_use_vector_shapes_and_the_original_title() {
        use SteamSettingsCategory as C;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(0.0, 76.0), vec2(456.0, 80.0));
        let scale = 1.9;
        let (icon_x, _, ink_scale) = rail_label_metrics(row, screen.width(), scale, false);
        let icon = launcher_rail_icon_box(icon_x, row.center().y, scale, ink_scale);
        for (category, count) in [
            (C::Internet, 4), (C::Storage, 4), (C::Bluetooth, 1), (C::Display, 2),
            (C::Power, 1), (C::Keyboard, 18), (C::Accessibility, 5),
        ] {
            let mut full = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_settings_rail_row(ui.painter(), row, category, Lang::SimplifiedChinese,
                    SettingsRailRowState { selected: false, focused: false, launcher_reference_icons: true },
                    scale, screen.width());
            });
            textures.finish(&mut full);
            let glyph_shapes = full.shapes.iter().filter(|s| s.clip_rect == icon);
            assert_eq!(glyph_shapes.count(), count, "{category:?}: count vector elements, not text");
            let texts: Vec<_> = full.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert_eq!(texts, [category.title(Lang::SimplifiedChinese)], "{category:?}");
        }
    }

    #[test]
    fn w22_launcher_rail_icon_geometry_tracks_reference_slots_and_inherited_clip() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let row = Rect::from_min_size(pos2(0.0, 156.0), vec2(456.0, 80.0));
        let clip = Rect::from_min_max(pos2(45.0, 190.0), pos2(400.0, 450.0));
        let s = 1.9;
        let (px, tx, ink) = rail_label_metrics(row, screen.width(), s, true);
        let slot = launcher_rail_icon_box(px, row.center().y, s, ink);
        assert!((slot.center().x - 71.0).abs() < 1.0);
        assert!(slot.right() + 20.0 < tx && row.contains_rect(slot));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_rail_row(&ui.painter().with_clip_rect(clip), row, SteamSettingsCategory::Accessibility,
                Lang::English, SettingsRailRowState { selected: true, focused: true, launcher_reference_icons: true },
                s, screen.width());
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|q| q.clip_rect == clip.intersect(slot)
            && matches!(&q.shape, egui::Shape::Circle(c) if c.stroke.color == Color32::WHITE
                && (c.radius * 2.0 + c.stroke.width - 34.4).abs() < 0.3)));
        assert!(out.shapes.iter().any(|q| q.clip_rect == clip
            && matches!(&q.shape, egui::Shape::Mesh(m) if m.vertices.len() == 4 && m.vertices[0].pos == row.left_top())));
    }

    #[test]
    fn w22_existing_fallback_and_narrow_slot_remain_unchanged() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0));
        for (category, launcher, narrow, expect_vector) in [
            (SteamSettingsCategory::Internet, false, false, false), // unchanged in-game icon
            (SteamSettingsCategory::Interface, true, false, true),  // unified solid SteamOS vector icon
            (SteamSettingsCategory::Internet, true, true, false),   // icon generation does not claim another slot
        ] {
            let row = Rect::from_min_size(pos2(10.0, 50.0), vec2(if narrow { 35.0 } else { 280.0 }, 58.0));
            let (px, _, ink) = rail_label_metrics(row, screen.width(), 1.0, false);
            let slot = launcher_rail_icon_box(px, row.center().y, 1.0, ink).intersect(row);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_settings_rail_row(ui.painter(),
                    row,
                    category, Lang::English, SettingsRailRowState {
                        selected: false, focused: false, launcher_reference_icons: launcher,
                    }, 1.0, screen.width());
            });
            textures.finish(&mut out);
            let old_icon_drawn = out.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.job.text == category.icon()));
            assert_eq!(old_icon_drawn, !narrow && !expect_vector);
            let has_vector = out.shapes.iter().any(|s| s.clip_rect == slot && matches!(&s.shape,
                egui::Shape::Path(_) | egui::Shape::Circle(_) | egui::Shape::Mesh(_) | egui::Shape::Rect(_)));
            assert_eq!(has_vector, expect_vector);
        }
    }

    #[test]
    fn w11_settings_rail_divider_is_inset_and_keeps_its_own_span() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1920.0, 1080.0));
        let gap = Rect::from_min_size(pos2(0.0, 396.0), vec2(456.0, 30.4));
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_settings_rail_divider(ui.painter(), gap, 1.9, None),
        );
        textures.finish(&mut out);
        let ink: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(shape) if shape.rect.intersects(gap) => Some(shape),
            _ => None,
        }).collect();
        assert_eq!(ink.len(), 1);
        assert!((ink[0].rect.left() - 50.0).abs() < 1.0);
        assert!((ink[0].rect.right() - 406.0).abs() < 1.0);
        assert!((ink[0].rect.center().y - 411.0).abs() < 1.0);
        assert_eq!(ink[0].fill, SpPalette::FIELD_SEPARATOR);
    }

    #[test]
    fn launcher_settings_dividers_align_to_unzoomed_page_padding() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // qa-dsh45 System/Display/Keyboard share the same unscrolled
        // 270.5 CSS px rail and separator samples (x=44..339 at 1.42 DPR).
        for scale in [1.0_f32, 1.42, 1.5] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.0, 761.0) * scale);
            for (top, height) in [(208.0, 17.0), (561.0, 16.5)] {
                let gap = Rect::from_min_size(pos2(0.0, top * scale), vec2(270.5, height) * scale);
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_settings_rail_divider(ui.painter(), gap, scale, Some(screen.width())),
                );
                textures.finish(&mut out);
                let rulers: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(shape) if shape.rect.intersects(gap) => Some(shape),
                    _ => None,
                }).collect();
                assert_eq!(rulers.len(), 1);
                let rule = rulers[0];
                let expected = 30.942 * scale;
                assert!((rule.rect.left() - expected).abs() < 0.01);
                assert!((gap.right() - rule.rect.right() - expected).abs() < 0.01);
                assert!((rule.rect.center().y - gap.center().y).abs() < 0.01);
                assert_eq!(rule.fill, SpPalette::FIELD_SEPARATOR);
                assert!(gap.contains_rect(rule.rect));
            }
        }
    }

    #[test]
    fn w12_card_inset_and_disabled_switch_stay_local_to_settings() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1024.0, 720.0));
        let row = Rect::from_min_size(pos2(30.0, 40.0), vec2(600.0, 122.0));
        let scale = 1.9;
        let toggle = settings_toggle_geometry(row, scale, true);
        assert!((row.right() - toggle.track.right() - 30.4).abs() < 0.001);
        assert!((toggle.track.width() - 72.2).abs() < 0.001);
        assert!((toggle.track.height() - 41.8).abs() < 0.001);
        assert!(toggle.label.right() < toggle.track.left() - 1.0);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_settings_field_card(ui.painter(), row, false, scale);
            paint_locked_settings_toggle(ui.painter(), toggle.track, true);
        });
        textures.finish(&mut out);
        let filled: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(shape) if shape.rect.intersects(row) => Some(shape),
            _ => None,
        }).collect();
        assert_eq!(filled.len(), 2);
        assert_eq!((filled[0].rect, filled[0].fill), (row, Color32::from_rgb(35, 38, 46)));
        assert_eq!((filled[1].rect, filled[1].fill), (toggle.track, Color32::from_rgb(103, 112, 123)));
        let thumb = out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Circle(c) => Some(c), _ => None,
        }).expect("locked toggle still has a visible thumb");
        assert!(thumb.center.x > toggle.track.center().x);
    }

    #[test]
    fn w15_described_toggle_matches_accessibility_reference_first_line_anchor() {
        let row = Rect::from_min_max(pos2(510.0, 382.0), pos2(1867.0, 503.0));
        let g = settings_toggle_geometry(row, 1.9, true);
        assert!((g.track.left() - 1764.4).abs() < 0.01);
        assert!((g.track.right() - 1836.6).abs() < 0.01);
        assert!((g.track.top() - 404.8).abs() < 0.01);
        assert!((g.track.height() - 41.8).abs() < 0.01);
        let taller = Rect::from_min_max(row.min, pos2(row.right(), row.bottom() + 50.0));
        assert_eq!(g.track, settings_toggle_geometry(taller, 1.9, true).track);
        assert_eq!(settings_toggle_geometry(row, 1.9, false).track.center().y, row.center().y);
        for (width, height, scale) in [(12.0, 10.0, 0.65), (48.0, 22.0, 1.5), (120.0, 48.0, 2.0)] {
            let small = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
            let t = settings_toggle_geometry(small, scale, true);
            assert!(small.contains(t.track.min) && small.contains(t.track.max));
            assert!(t.label.right() < t.track.left());
        }
    }

    #[test]
    fn w06_settings_rail_ink_uses_viewport_spacing_and_scales_about_twelve_percent() {
        let row = Rect::from_min_size(pos2(13.0, 60.0), vec2(256.0, 44.0));
        let (idle_icon, idle_text, idle_scale) = rail_label_metrics(row, 1280.0, 1.0, false);
        let (hot_icon, hot_text, hot_scale) = rail_label_metrics(row, 1280.0, 1.0, true);
        let pivot = row.left() + 0.12 * row.width();
        assert!((idle_icon - row.left() - 29.92).abs() < 0.001);
        assert!((idle_text - idle_icon - 36.0).abs() < 0.001);
        assert!((hot_icon - pivot - (idle_icon - pivot) * 1.1).abs() < 0.001);
        assert!((hot_text - pivot - (idle_text - pivot) * 1.1).abs() < 0.001);
        assert_eq!((idle_scale, hot_scale), (1.0, 1.1));
        assert_eq!(scaled_rail_row_height(1.0), 44.0);
        assert_eq!(scaled_rail_row_height(1.5), 63.0);
        assert_eq!(COLOR_RAIL_BG, Color32::from_rgb(43, 45, 51));
        assert_eq!(COLOR_CONTENT_BG, Color32::from_rgb(26, 28, 33));
    }

    #[test]
    fn settings_rows_and_storage_bar_scale_proportionally_at_150_dpi() {
        assert!((scale_from_height(STANDARD_ROW_HEIGHT, STANDARD_ROW_HEIGHT) - 1.0).abs() < 1e-4);
        assert!((scale_from_height(STANDARD_ROW_HEIGHT * 1.5, STANDARD_ROW_HEIGHT) - 1.5).abs() < 1e-4);
        assert!((scale_from_height(24.0, 16.0) - 1.5).abs() < 1e-4);
        assert_eq!(scale_from_height(f32::NAN, STANDARD_ROW_HEIGHT), 1.0);
        assert_eq!(scale_from_height(0.0, STANDARD_ROW_HEIGHT), 1.0);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let mut out_100 = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_settings_rail_row(p, Rect::from_min_size(pos2(12.0, 16.0), vec2(256.0, 52.0)), SteamSettingsCategory::Display, Lang::English, SettingsRailRowState { selected: true, focused: false, launcher_reference_icons: false }, 1.0, 1280.0);
            paint_settings_value_row(p, Rect::from_min_size(pos2(300.0, 80.0), vec2(600.0, 52.0)), "Refresh", Some("Panel Hz"), "120 Hz", true);
            paint_storage_breakdown_bar(p, Rect::from_min_size(pos2(300.0, 150.0), vec2(600.0, 16.0)), &[(0.5, COLOR_ACCENT), (0.25, COLOR_TEXT_SECONDARY)]);
        });
        textures.finish(&mut out_100);

        let mut out_150 = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            paint_settings_rail_row(p, Rect::from_min_size(pos2(18.0, 24.0), vec2(384.0, 78.0)), SteamSettingsCategory::Display, Lang::English, SettingsRailRowState { selected: true, focused: false, launcher_reference_icons: false }, 1.5, 1920.0);
            paint_settings_value_row(p, Rect::from_min_size(pos2(450.0, 120.0), vec2(900.0, 78.0)), "Refresh", Some("Panel Hz"), "120 Hz", true);
            paint_storage_breakdown_bar(p, Rect::from_min_size(pos2(450.0, 225.0), vec2(900.0, 24.0)), &[(0.5, COLOR_ACCENT), (0.25, COLOR_TEXT_SECONDARY)]);
        });
        textures.finish(&mut out_150);

        let max_text_h = |shapes: &[egui::epaint::ClippedShape]| -> f32 {
            shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.size().y),
                    _ => None,
                })
                .fold(0.0_f32, f32::max)
        };
        assert!(
            max_text_h(&out_150.shapes) > max_text_h(&out_100.shapes),
            "150% DPI settings row typography must scale larger than 100% baseline"
        );
    }

    #[test]
    fn sh3_settings_shared_painters_cover_all_25_rail_icons_subheader_and_storage_bar() {
        let cats = [
            SteamSettingsCategory::System,
            SteamSettingsCategory::Internet,
            SteamSettingsCategory::Storage,
            SteamSettingsCategory::Bluetooth,
            SteamSettingsCategory::Display,
            SteamSettingsCategory::Power,
            SteamSettingsCategory::Audio,
            SteamSettingsCategory::Controller,
            SteamSettingsCategory::Keyboard,
            SteamSettingsCategory::Customization,
            SteamSettingsCategory::Accessibility,
            SteamSettingsCategory::Security,
            SteamSettingsCategory::Notifications,
            SteamSettingsCategory::FriendsChat,
            SteamSettingsCategory::Downloads,
            SteamSettingsCategory::Cloud,
            SteamSettingsCategory::Overlay,
            #[cfg(target_os = "linux")]
            SteamSettingsCategory::Compatibility,
            SteamSettingsCategory::Family,
            SteamSettingsCategory::RemotePlay,
            SteamSettingsCategory::GameRecording,
            SteamSettingsCategory::Home,
            SteamSettingsCategory::Library,
            SteamSettingsCategory::Store,
            SteamSettingsCategory::Account,
        ];
        for icon in settings_paint::RailIcon::ALL {
            #[cfg(not(target_os = "linux"))]
            if icon == settings_paint::RailIcon::Compatibility {
                continue;
            }
            assert!(
                cats.iter().any(|c| c.rail_icon() == Some(icon)),
                "missing live SteamSettingsCategory mapping for RailIcon::{icon:?}"
            );
        }

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let header_rect = Rect::from_min_size(pos2(300.0, 40.0), vec2(600.0, 36.0));
        let bar_rect = Rect::from_min_size(pos2(300.0, 100.0), vec2(600.0, 12.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            for (idx, cat) in cats.iter().enumerate() {
                let slot = Rect::from_min_size(pos2(16.0, 16.0 + idx as f32 * 24.0), vec2(20.0, 20.0));
                assert!(paint_launcher_rail_icon(p, slot, *cat, Color32::WHITE, COLOR_RAIL_BG));
            }
            paint_settings_section_header_scaled(p, header_rect, "Storage Drives", None, 1.0);
            paint_storage_breakdown_bar(p, bar_rect, &[(0.45, COLOR_ACCENT), (0.20, SpPalette::PLAY_GREEN)]);
        });
        textures.finish(&mut out);
        assert_eq!(COLOR_DIVIDER, SpPalette::GREYNEUTRAL_8);
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape,
            egui::Shape::Text(t) if t.galley.job.text == "Storage Drives" && t.fallback_color == SpPalette::FIELD_LABEL
        )));
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape,
            egui::Shape::Rect(r) if r.rect == bar_rect && r.fill == SpPalette::GREYNEUTRAL_8
        )));
    }
}

#[cfg(test)]
mod display_viewport_tests {
    use super::*;
    #[test]
    fn display_focus_rows_never_move_the_header_or_leave_the_viewport() {
        for (width, height, scale) in [(1280.0, 800.0, 1.25), (1920.0, 1080.0, 1.8), (2560.0, 1440.0, 2.0)] {
            let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(width, height - 40.0));
            let area = display_rows_viewport(view, width * 0.3, width * 0.65, 120.0, scale);
            assert_eq!(area.top(), 120.0);
            assert!(area.left() >= view.left() && area.right() <= view.right() && area.bottom() < view.bottom());
            assert!(area.is_positive());
        }
    }
}
