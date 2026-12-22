//! First M5 Settings journey, derived from the 1fa0506f category and Themes model.
//! Project real host rows; never copy their actions or manufacture settings.

use i18n::t;
use ui::icons;

use super::super::{self as host, Row};
use super::ThemeIntent;

pub(super) const THEME_ENTRY: &str = "appearance-open-themes";
pub(super) const THEME_CRUMB: &str = "subpage-breadcrumb";
pub(super) const SKIN: &str = "appearance-interface-skin";
pub(super) const DEFAULT_THEME: &str = "theme-default";

/// The leading groups follow official Odin 3 shots o-76/o-78..o-82.
/// A divider has neither a Settings page nor a focus target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailEntry {
    Live(usize),
    Unavailable(&'static str),
    Divider,
}

use RailEntry::{Divider, Live, Unavailable};

const CAPTURED_PREFIX: &[RailEntry] = &[
    Live(host::SYSTEM),
    Live(host::INTERNET),
    Live(host::STORAGE),
    Live(host::BLUETOOTH),
    Divider,
    Live(host::DISPLAY),
    Live(host::POWER),
    Live(host::AUDIO),
    Live(host::CONTROLLER),
    Live(host::KEYBOARD),
    Live(host::APPEARANCE),
    Live(host::ACCESSIBILITY),
    Live(host::SECURITY),
    Divider,
];

// Still reachable, but the captures do not establish an official order
// for this tail. Keep the original actions and honest unavailable entries.
const REMAINING: &[RailEntry] = &[
    Live(host::GENERAL),
    Live(host::NOTIFICATIONS),
    Live(host::FRIENDS_CHAT),
    Live(host::DOWNLOADS),
    Live(host::CLOUD_READOUT),
    Live(host::FAMILY_READOUT),
    Unavailable("Remote Play"),
    Live(host::SETTINGS_HOME),
    Live(host::LIBRARY),
    Live(host::STORE_SETTINGS),
    Live(host::ACCOUNT),
    Live(host::OVERLAY),
    #[cfg(target_os = "linux")]
    Live(host::COMPATIBILITY),
    #[cfg(not(target_os = "linux"))]
    Unavailable("Compatibility"),
    Live(host::INTERFACE),
    Unavailable("Music"),
    Unavailable("Broadcast"),
    Unavailable("Voice"),
    Live(host::GAME_RECORDING),
];

impl RailEntry {
    pub(crate) fn section(self) -> Option<usize> {
        if let Self::Live(index) = self { Some(index) } else { None }
    }

    /// A read-only rail caption, never a focusable action or a fabricated backend.
    pub(crate) fn unavailable_label(self) -> Option<&'static str> {
        Some(match self {
            Self::Unavailable("Remote Play") => t!("Remote Play"),
            Self::Unavailable("Music") => t!("Music"),
            Self::Unavailable("Broadcast") => t!("Broadcast"),
            Self::Unavailable("Voice") => t!("Voice"),
            Self::Unavailable("Compatibility") => t!("Compatibility"),
            Self::Unavailable(name) => i18n::tr(name),
            _ => return None,
        })
    }

    #[cfg(test)]
    pub(crate) fn unavailable_name(self) -> Option<&'static str> {
        if let Self::Unavailable(name) = self { Some(name) } else { None }
    }
}

pub(crate) fn rail_entries() -> impl Iterator<Item = RailEntry> {
    CAPTURED_PREFIX.iter().chain(REMAINING).copied()
}

#[derive(Clone, Copy)]
pub(crate) struct RailSlot {
    pub entry: RailEntry,
    pub top: f32,
    pub height: f32,
}

/// One geometry for drawing, hit registration, focus reveal and scrollbar
/// limits. A group gap consumes only its own height, not a full item slot.
pub(crate) fn layout_rail_rows(
    entries: impl IntoIterator<Item = RailEntry>,
    row_height: f32,
    row_gap: f32,
    divider_height: f32,
) -> (Vec<RailSlot>, f32) {
    let pitch = row_height + row_gap;
    let mut rows = 0;
    let mut dividers = 0;
    let mut slots = Vec::new();
    for entry in entries {
        let top = rows as f32 * pitch + dividers as f32 * divider_height;
        let height = if entry == Divider {
            dividers += 1;
            divider_height
        } else {
            rows += 1;
            row_height
        };
        slots.push(RailSlot { entry, top, height });
    }
    (slots, rows as f32 * pitch + dividers as f32 * divider_height)
}

fn row_key(row: &Row) -> Option<&str> {
    match row {
        Row::Toggle { key, .. } | Row::Choice { key, .. } | Row::Button { key, .. } => Some(key),
        Row::Info { .. } | Row::StorageBar { .. } | Row::ColorPreview { .. } => None,
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        Row::SystemGroupHeading { .. } => None,
    }
}

fn is_theme(row: &Row) -> bool {
    row_key(row).is_some_and(|key| key.starts_with("theme-"))
}

fn navigation_row(key: &str, icon: &'static str, label: String, act: host::Act) -> Row {
    Row::Button {
        key: key.into(),
        icon,
        label,
        danger: false,
        checked: false,
        act,
    }
}

pub(super) fn project(section: usize, themes_open: bool, mut rows: Vec<Row>) -> Vec<Row> {
    // Keep every other category's established rows, in order, with their closures.
    if section != host::APPEARANCE {
        return rows;
    }
    let Some(first) = rows.iter().position(is_theme) else {
        return rows;
    };
    if themes_open {
        rows.retain(is_theme);
        rows.insert(
            0,
            navigation_row(
                THEME_CRUMB,
                icons::PALETTE,
                format!("{}  /  {}", t!("Customization"), t!("Themes")),
                host::Act::Themes(ThemeIntent::Back),
            ),
        );
    } else {
        // At the first real theme row, replace the partition with one actual route.
        rows.retain(|row| !is_theme(row));
        rows.insert(
            first,
            navigation_row(
                THEME_ENTRY,
                icons::PALETTE,
                t!("Themes").into(),
                host::Act::Themes(ThemeIntent::Enter),
            ),
        );
        if let Some(index) = rows.iter().position(|row| row_key(row) == Some(SKIN)) {
            if index != 0 {
                let skin = rows.remove(index);
                rows.insert(0, skin);
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(key: &str) -> Row {
        navigation_row(key, "", key.into(), host::act(|_, _, _| {}))
    }

    fn keys(rows: &[Row]) -> Vec<&str> {
        rows.iter().filter_map(row_key).collect()
    }

    #[test]
    fn official_visual_order_maps_to_each_unchanged_section_once() {
        let all: Vec<_> = rail_entries().collect();
        assert_eq!(&all[..14], &[
            Live(host::SYSTEM), Live(host::INTERNET), Live(host::STORAGE), Live(host::BLUETOOTH),
            Divider, Live(host::DISPLAY), Live(host::POWER), Live(host::AUDIO),
            Live(host::CONTROLLER), Live(host::KEYBOARD), Live(host::APPEARANCE),
            Live(host::ACCESSIBILITY), Live(host::SECURITY), Divider,
        ]);
        assert_eq!(all[14], Live(host::GENERAL));
        let mut by_section: Vec<_> = all.into_iter().filter_map(RailEntry::section).collect();
        assert_eq!(by_section.last(), Some(&host::GAME_RECORDING));
        by_section.sort_unstable();
        assert_eq!(by_section, (0..host::sections().len()).collect::<Vec<_>>());
        let gaps: Vec<_> = rail_entries().filter_map(RailEntry::unavailable_name).collect();
        assert_eq!(gaps, [
            "Remote Play",
            #[cfg(not(target_os = "linux"))]
            "Compatibility",
            "Music", "Broadcast", "Voice",
        ]);
    }

    #[test]
    fn w11_compact_captured_group_spacing_and_scroll_do_not_create_focus_targets() {
        // Official o-76/o-78: first row begins at y=76, Display at y~427
        // after four 80px rows and a 31px gap. Row selection never targets a divider.
        let (slots, extent) = layout_rail_rows(rail_entries(), 80.0, 0.0, 30.4);
        assert_eq!((slots[0].top, slots[0].height), (0.0, 80.0));
        assert_eq!((slots[4].top, slots[4].height), (320.0, 30.4));
        assert!((76.0 + slots[5].top - 427.0).abs() < 1.0);
        assert_eq!(slots[3].entry.section(), Some(host::BLUETOOTH));
        assert_eq!(slots[4].entry.section(), None);
        assert_eq!(slots[4].entry.unavailable_name(), None);
        assert_eq!(slots[5].entry.section(), Some(host::DISPLAY));
        assert!((76.0 + slots[11].top - 907.0).abs() < 1.0);
        assert!(slots[13].entry == Divider && slots[14].entry == Live(host::GENERAL));
        let last = slots.last().unwrap();
        assert_eq!(extent, last.top + last.height);

        // Legacy entries do not carry gap slots; keep their exact pitch.
        let (legacy, extent) = layout_rail_rows([Live(0), Live(1), Live(2)], 64.0, 6.0, 0.0);
        assert_eq!(legacy.iter().map(|slot| slot.top).collect::<Vec<_>>(), [0.0, 70.0, 140.0]);
        assert_eq!(extent, 210.0);
    }

    #[test]
    fn readonly_family_and_cloud_are_unique_live_tail_entries_and_other_gaps_stay_passive() {
        let all: Vec<_> = rail_entries().collect();
        for id in [host::FRIENDS_CHAT, host::SETTINGS_HOME, host::INTERFACE, host::CLOUD_READOUT, host::FAMILY_READOUT] {
            assert_eq!(all.iter().filter(|entry| entry.section() == Some(id)).count(), 1);
        }
        let downloads = all.iter().position(|row| *row == Live(host::DOWNLOADS)).unwrap();
        assert_eq!(all[downloads + 1], Live(host::CLOUD_READOUT));
        assert_eq!(all[downloads + 2], Live(host::FAMILY_READOUT));
        assert!(host::is_new_local_steam_category(host::CLOUD_READOUT));
        assert!(host::is_new_local_steam_category(host::FAMILY_READOUT));
        for name in ["Remote Play", "Music", "Broadcast", "Voice"] {
            let row = all.iter().find(|row| row.unavailable_name() == Some(name))
                .expect("explicit unsupported entry");
            assert_eq!(row.section(), None);
        }
        assert!(all.iter().all(|row| !row.unavailable_name()
            .is_some_and(|name| matches!(name, "Friends & Chat" | "Home" | "Interface" | "Cloud" | "Family"))));
    }

    #[test]
    fn only_theme_keys_move_and_empty_page_gets_no_fake_entry() {
        let rows = || {
            vec![
                button("unrelated-one"),
                button(DEFAULT_THEME),
                button(SKIN),
                button("theme-opt-local-choice"),
                button("theme-reload"),
                button("unrelated-two"),
            ]
        };
        assert_eq!(
            keys(&project(host::APPEARANCE, false, rows())),
            [SKIN, "unrelated-one", THEME_ENTRY, "unrelated-two"],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, true, rows())),
            [
                THEME_CRUMB,
                DEFAULT_THEME,
                "theme-opt-local-choice",
                "theme-reload"
            ],
        );
        assert_eq!(
            keys(&project(host::APPEARANCE, false, vec![button(SKIN)])),
            [SKIN]
        );
        // Even a same-named key on another category cannot enter this subpage.
        assert_eq!(
            keys(&project(host::STORAGE, true, vec![button(DEFAULT_THEME)])),
            [DEFAULT_THEME]
        );
    }
}

// Shared field and rail geometry; the settings host retains focus ownership and action dispatch.
use egui::{Align2, Color32, Id, Painter, Rect, pos2, vec2};
use ui::widgets as w;
use host::{Dir, SettingsActionField, SettingsColumnMove, SettingsPageLayout, paint, primitives, steam_skin_settings, steam_settings_reference_scale};
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use host::SteamSystemStatus;

impl SettingsPageLayout {
    /// PagedSettingsDialog (sp.css 91371): use the 20vw column, with a 240 logical
    /// px minimum. On very narrow/high-zoom windows, preserve the detail pane.
    pub(in crate::bigpicture::settings) fn steam_rail_width(total_w: f32, s: f32) -> f32 {
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
        // total_w is already in viewport points: only the CSS px minimum scales.
        (total_w * 0.20).max(steam_skin_settings::MIN_RAIL_WIDTH * s).min(total_w * 0.34)
    }

    /// Responsive section rail width: keeps Chinese and English section names
    /// readable while preserving right-column space at 150% UI scale.
    pub(in crate::bigpicture::settings) fn nav_column_width(total_w: f32, s: f32) -> f32 {
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let total_w = if total_w.is_finite() && total_w > 0.0 { total_w } else { 0.0 };
        let max_w = (total_w * 0.32).min(380.0 * s);
        let min_w = (240.0 * s).min(max_w);
        (total_w * 0.26).clamp(min_w, max_w)
    }

    /// AuroraDefault keeps its usual rail, 30px gutter and capped content width when
    /// there is room. In a narrow resize, padding and gutter yield to the actual pane.
    pub(in crate::bigpicture::settings) fn default_settings_columns(view: Rect, pad: f32, scale: f32) -> (Rect, Rect) {
        let s = primitives::sanitize_scale(scale);
        let pad = pad.max(0.0).min(view.width().max(0.0) * 0.12);
        let left = view.left() + pad;
        let inner = (view.width() - 2.0 * pad).max(0.0);
        let nav = Self::nav_column_width(inner, s);
        let remaining = (inner - nav).max(0.0);
        let gap = (30.0 * s).min(remaining * 0.25);
        let x = left + nav + gap;
        let width = (remaining - gap).min(1120.0 * s);
        (
            Rect::from_min_max(pos2(left, view.top()), pos2(left + nav, view.bottom())),
            Rect::from_min_max(pos2(x, view.top()), pos2(x + width, view.bottom())),
        )
    }

    /// Shared by the read-only network and storage detail pages so their rows
    /// and controller/pointer targets use the same content span and height floor.
    pub(in crate::bigpicture::settings) fn settings_detail_row(span: egui::Rangef, top: f32, height: f32, scale: f32) -> Rect {
        Rect::from_min_max(
            pos2(span.min, top),
            pos2(span.max.max(span.min), top + paint::row_height(height, scale)),
        )
    }

    /// A clipped picker must still have room for its header and one selectable row.
    pub(in crate::bigpicture::settings) fn settings_picker_fits(screen: Rect, scale: f32) -> bool {
        let s = primitives::sanitize_scale(scale);
        primitives::rect_is_finite(screen) && screen.width() >= 120.0 * s && screen.height() >= 135.0 * s
    }

    /// Compute row height from wrapped label and note heights so multi-line
    /// Chinese labels and descriptions never clip or truncate at 150% scale.
    pub(in crate::bigpicture::settings) fn compute_row_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let min_h = (if has_note { 98.0 } else { 76.0 } * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        let content_h = if has_note {
            16.0 * s + label_h + 6.0 * s + note_h + 16.0 * s
        } else {
            18.0 * s + label_h + 18.0 * s
        };
        content_h.max(min_h)
    }

    /// Described Steam fields fit a 40px control plus 12px above/below it.
    /// Short single-line rows keep their own density and absolute hit floor.
    pub(in crate::bigpicture::settings) fn steam_field_height(label_h: f32, note_h: f32, has_note: bool, s: f32) -> f32 {
        let content = label_h + if has_note { 6.0 * s + note_h } else { 0.0 };
        let (padding, minimum) = if has_note {
            let reference = steam_settings_reference_scale(s);
            (2.0 * steam_skin_settings::SETTINGS_FIELD_PAD * reference, 64.0 * reference)
        } else {
            (20.0 * s, 48.0 * s)
        };
        (padding + content).max(minimum).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
    }

    /// Use the rail/selector calibration only for matching Steam launcher fields.
    /// In-game Settings keeps its existing density and AuroraDefault never uses it.
    pub(in crate::bigpicture::settings) fn steam_settings_control_scale(scale: f32, launcher: bool) -> f32 {
        if launcher {
            primitives::sanitize_scale(steam_settings_reference_scale(scale))
        } else {
            primitives::sanitize_scale(scale)
        }
    }

    pub(in crate::bigpicture::settings) fn steam_settings_card_gap(s: f32) -> f32 {
        steam_skin_settings::SETTINGS_CARD_GAP * steam_settings_reference_scale(s)
    }

    /// Preserve gamepad focus inside the right-hand settings pane across value,
    /// scale, theme, and hint updates, falling back to the nearest surviving row
    /// if a conditional or theme-option row disappears.
    pub(in crate::bigpicture::settings) fn resolve_row_focus(
        current: Option<Id>,
        rendered: &[Id],
        fallback_index: Option<usize>,
    ) -> Option<Id> {
        if let Some(id) = current && rendered.contains(&id) {
            return Some(id);
        }
        if rendered.is_empty() {
            return None;
        }
        let idx = fallback_index.unwrap_or(0).min(rendered.len() - 1);
        Some(rendered[idx])
    }

    pub(in crate::bigpicture::settings) fn layout_wrapped(
        painter: &egui::Painter,
        text: &str,
        font: egui::FontId,
        color: Color32,
        max_width: f32,
        max_rows: usize,
    ) -> std::sync::Arc<egui::Galley> {
        let mut job = egui::text::LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
        job.wrap.max_rows = max_rows;
        job.wrap.overflow_character = Some('…');
        painter.layout_job(job)
    }

    /// A Steam launcher surface may use these metrics on any device or aspect ratio.
    /// Keep accessible and in-game layouts separate. No device, DPI, or reference-size gate.
    pub(in crate::bigpicture::settings) fn launcher_settings_unit(screen: Rect, view: Rect, scale: f32) -> Option<f32> {
        if !screen.is_finite() || !screen.is_positive() || !view.is_finite()
            || !view.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
        let available = view.intersect(screen);
        if !available.is_positive() { return None; }
        let unit = (available.width() / 1920.0).min(screen.height() / 1080.0).min(scale);
        (unit.is_finite() && unit > 0.0).then_some(unit)
    }

    pub(in crate::bigpicture::settings) fn settings_column_move(
        dir: Option<Dir>, source: Option<Id>, source_is_nav: bool, rows: &[Id],
        step_left: bool, root: bool,
    ) -> SettingsColumnMove {
        if !root { return SettingsColumnMove::Stay; }
        match (dir, source) {
            (Some(Dir::Left), Some(id)) if !step_left
                && (rows.contains(&id) || (!source_is_nav && !crate::bigpicture::is_bar_id(id))) =>
                    SettingsColumnMove::ReturnToRail,
            (Some(Dir::Right), Some(_)) if source_is_nav => SettingsColumnMove::EnterRows,
            _ => SettingsColumnMove::Stay,
        }
    }

    /// Keep an assigned row visible through resizes and asynchronous row changes.
    /// A wheel, stick or pointer can deliberately scroll away from that row.
    pub(in crate::bigpicture::settings) fn follow_row(
        paused: &mut Option<Id>,
        row: Option<(Id, f32, f32)>,
        manual: bool,
        navigating: bool,
    ) -> Option<(f32, f32)> {
        let Some((id, top, bottom)) = row else {
            *paused = None;
            return None;
        };
        if navigating || *paused != Some(id) {
            *paused = None;
        }
        if manual {
            *paused = Some(id);
        }
        paused.is_none().then_some((top, bottom))
    }

    /// When focus returns to the first actionable row, extend the reveal span to
    /// `0.0` so leading non-focusable `Row::Info` cards above it are never clipped
    /// at the top edge—provided `0.0..=bottom` fits within the viewport.
    pub(in crate::bigpicture::settings) fn adjust_first_row_reveal(
        reveal: Option<(f32, f32)>,
        focused: Option<Id>,
        first_row: Option<(Id, f32, f32)>,
        view: f32,
    ) -> Option<(f32, f32)> {
        let (a, b) = reveal?;
        if let Some((first_id, _, _)) = first_row
            && focused == Some(first_id)
            && a > 0.0
            && b.is_finite()
            && view.is_finite()
            && b <= view
        {
            return Some((0.0, b));
        }
        Some((a, b))
    }

    /// Compute adaptive height for a wrapped SteamOS `Row::Info` card (stacked
    /// label + multi-line value) while preserving the minimum row/touch height.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn steam_system_group_rect(origin: egui::Pos2, width: f32, scale: f32) -> Rect {
        let s = primitives::sanitize_scale(scale);
        Rect::from_min_size(origin + vec2(0.0, 24.0 * s), vec2(width, 24.0 * s))
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn layout_steam_system_status(
        p: &Painter, label: &str, value: &str, width: f32, scale: f32,
    ) -> SteamSystemStatus {
        let s = primitives::sanitize_scale(scale);
        let pad = steam_skin_settings::settings_field_inset(width, s);
        let inner = (width - 2.0 * pad).max(1.0);
        let stacked = !value.is_empty() && inner < 320.0 * s;
        let gap = if stacked { 4.0 * s } else { 16.0 * s };
        let (label_width, value_width) = if value.is_empty() {
            (inner, 0.0)
        } else if stacked {
            (inner, inner)
        } else {
            let value_width = inner * 0.50;
            ((inner - value_width - gap).max(1.0), value_width)
        };
        let layout = |text: &str, col, max_width, max_rows, break_anywhere| {
            let mut job = egui::text::LayoutJob::simple(text.into(), w::font(16.0 * s), col, max_width);
            job.wrap.max_rows = max_rows;
            job.wrap.break_anywhere = break_anywhere;
            job.wrap.overflow_character = Some('…');
            p.layout_job(job)
        };
        let label = layout(label, steam_skin_settings::COLOR_SETTING_LABEL, label_width, 2, true);
        let value = (!value.is_empty()).then(|| {
            layout(value, steam_skin_settings::COLOR_SETTING_SECONDARY, value_width, if stacked { 4 } else { 3 }, false)
        });
        let label_h = label.size().y;
        let value_h = value.as_ref().map_or(0.0, |g| g.size().y);
        let content_h = if stacked { label_h + gap + value_h } else { label_h.max(value_h) };
        let height = (content_h + 22.0 * s).max(47.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        SteamSystemStatus { label, value, pad, label_width, value_width, stacked, gap, height }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(in crate::bigpicture::settings) fn paint_steam_system_status(p: &Painter, row: Rect, status: SteamSystemStatus) {
        let label_h = status.label.size().y;
        let left = row.left() + status.pad;
        let right = row.right() - status.pad;
        let value_h = status.value.as_ref().map_or(0.0, |g| g.size().y);
        let label_top = if status.stacked {
            row.center().y - (label_h + status.gap + value_h) * 0.5
        } else {
            row.center().y - label_h * 0.5
        };
        let label_right = if status.stacked { right } else { (left + status.label_width).min(right) };
        let label_clip = Rect::from_min_max(pos2(left, row.top()), pos2(label_right, row.bottom()));
        p.with_clip_rect(label_clip).galley(
            pos2(left, label_top), status.label, steam_skin_settings::COLOR_SETTING_LABEL,
        );
        if let Some(value) = status.value {
            let value_top = if status.stacked { label_top + label_h + status.gap } else { row.center().y - value_h * 0.5 };
            let value_left = if status.stacked { left } else { right - status.value_width };
            let text_x = if status.stacked { left } else { (right - value.size().x).max(value_left) };
            let value_clip = Rect::from_min_max(pos2(value_left, row.top()), pos2(right, row.bottom()));
            p.with_clip_rect(value_clip).galley(
                pos2(text_x, value_top), value, steam_skin_settings::COLOR_SETTING_SECONDARY,
            );
        }
    }

    pub(in crate::bigpicture::settings) fn steam_wrapped_info_row_height(label_h: f32, value_h: f32, s: f32) -> f32 {
        let s = if s.is_finite() && s > 0.0 { s } else { 1.0 };
        let min_h = (steam_skin_settings::STANDARD_ROW_HEIGHT * s)
            .max(steam_skin_settings::MIN_TOUCH_TARGET_PX);
        let label_h = if label_h.is_finite() { label_h.max(0.0) } else { 0.0 };
        let value_h = if value_h.is_finite() { value_h.max(0.0) } else { 0.0 };
        (label_h + 6.0 * s + value_h + 24.0 * s).max(min_h)
    }

    pub(in crate::bigpicture::settings) fn settings_action_card_height(label_h: f32, scale: f32) -> f32 {
        let s = primitives::sanitize_scale(scale);
        (label_h + 24.0 * s).max(64.0 * s).max(steam_skin_settings::MIN_TOUCH_TARGET_PX)
    }

    pub(in crate::bigpicture::settings) fn settings_action_field(row: Rect, scale: f32) -> Option<SettingsActionField> {
        let s = primitives::sanitize_scale(scale);
        // Keep the existing single-column layout on narrow screens rather than
        // leave room for neither a localized title nor a usable action label.
        if !row.is_positive() || row.width() < 240.0 * s {
            return None;
        }
        let pad = steam_skin_settings::settings_field_inset(row.width(), s);
        let button_w = (160.0 * s).min(row.width() * 0.40);
        let button_h = (40.0 * s).min(row.height());
        let button = Rect::from_min_size(
            pos2(row.right() - pad - button_w, row.center().y - button_h * 0.5),
            vec2(button_w, button_h),
        );
        let title = Rect::from_min_max(
            pos2(row.left() + pad + 32.0 * s, row.top()),
            pos2(button.left() - 12.0 * s, row.bottom()),
        );
        title.is_positive().then_some(SettingsActionField {
            title,
            button,
            icon: pos2(row.left() + pad + 12.0 * s, row.center().y),
        })
    }

    pub(in crate::bigpicture::settings) fn paint_settings_action_field(
        p: &Painter, field: SettingsActionField, leading_icon: &str, title: &std::sync::Arc<egui::Galley>,
        title_color: Color32, button: &str, focused: bool, s: f32,
    ) {
        if !title.job.text.is_empty() {
            p.text(field.icon, Align2::CENTER_CENTER, leading_icon, w::font(24.0 * s), title_color);
            p.with_clip_rect(field.title.intersect(p.clip_rect())).galley(
                pos2(field.title.left(), field.title.center().y - title.size().y * 0.5),
                title.clone(), title_color,
            );
        }
        let (fill, ink) = if focused {
            (steam_skin_settings::COLOR_FOCUS_PILL, steam_skin_settings::COLOR_FOCUS_TEXT)
        } else {
            (steam_skin_settings::COLOR_SETTING_SELECTOR, steam_skin_settings::COLOR_SETTING_LABEL)
        };
        let p = p.with_clip_rect(field.button.intersect(p.clip_rect()));
        p.rect_filled(field.button, paint::radius(2.0 * s), fill);
        paint::line(&p, field.button.center(), Align2::CENTER_CENTER, button, w::font(16.0 * s),
            ink, (field.button.width() - 16.0 * s).max(0.0));
    }

    pub(in crate::bigpicture::settings) fn steam_step_value_font(steam_skin: bool, scale: f32) -> egui::FontId {
        if steam_skin { w::font(16.0 * scale) } else { w::font_medium(22.0 * scale) }
    }

    /// Existing W10/ref rasters: update cards occupy 122 px, the time-zone card
    /// 183 px at the 1.9 control scale. Wrapped content remains the lower bound.
    pub(in crate::bigpicture::settings) fn gap2_system_card_height(measured: f32, control_scale: f32, time_zone: bool) -> f32 {
        measured.max((if time_zone { 96.0 } else { 64.0 }) * primitives::sanitize_scale(control_scale))
    }
}

#[cfg(test)]
mod wave6_column_tests {
    use super::host::{sections, nav_id, REMOTE_READOUT, Dir, Id, SettingsColumnMove, SettingsPageLayout};
    #[test]
    fn settings_every_root_category_uses_real_source_and_respects_steppers_and_overlays() {
        // Include the appended read-only Remote Play category, not only the
        // 14 categories in the device acceptance matrix.
        assert!(sections().len() >= 14);
        for section in 0..=REMOTE_READOUT {
            let rail = nav_id(section);
            let row = Id::unique(("bp-set-row", section, "fixture-control"));
            let top = crate::bigpicture::top_search_id();
            let rows = [row];
            for (dir, source, step, open, expected) in [
                (Dir::Left, row, false, false, SettingsColumnMove::ReturnToRail),
                (Dir::Right, rail, false, false, SettingsColumnMove::EnterRows),
                (Dir::Left, row, true, false, SettingsColumnMove::Stay),
                (Dir::Right, row, true, false, SettingsColumnMove::Stay),
                (Dir::Left, top, false, false, SettingsColumnMove::Stay),
                (Dir::Down, rail, false, false, SettingsColumnMove::Stay),
                (Dir::Up, row, false, false, SettingsColumnMove::Stay),
                (Dir::Left, row, false, true, SettingsColumnMove::Stay),
                (Dir::Right, rail, false, true, SettingsColumnMove::Stay),
            ] {
                assert_eq!(SettingsPageLayout::settings_column_move(Some(dir), Some(source), source == rail, &rows,
                    step, !open), expected, "section {section}, {dir:?}");
            }
        }
    }
}

#[cfg(test)]
#[test]
fn settings_page_boundary_keeps_both_skins_geometry_and_touch_floor() {
    let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
    let (rail, body) = host::default_settings_columns(view, 24.0, 1.0);
    assert!(rail.is_positive() && body.is_positive() && rail.right() <= body.left());
    assert_eq!(host::steam_rail_width(view.width(), 1.0), 256.0);
    assert!(host::steam_field_height(14.0, 0.0, false, 0.5) >= steam_skin_settings::MIN_TOUCH_TARGET_PX);
    assert!(host::compute_row_height(36.0, 60.0, true, 1.0) > host::compute_row_height(36.0, 0.0, false, 1.0));
    let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(170.0, 70.0));
    assert!(host::settings_action_field(narrow, 1.0).is_none());
    let wide = Rect::from_min_size(narrow.min, vec2(720.0, 70.0));
    let field = host::settings_action_field(wide, 1.0).unwrap();
    assert!(field.title.right() < field.button.left() && wide.contains_rect(field.button));
}
