//! SteamOS Game Mode global top bar (`40px`) and bottom action footer (`40px`).
//!
//! Matches empirical Odin 3 / SteamOS `sp.css` (`mod 30557`, `mod 61651`,
//! `mod 11555`, `mod 35552`) measurements:
//! - Strictly `40px` logical top bar with ZERO Aurora navigation tabs — left
//!   flex-grow Search / Title container + right status cluster strictly L→R:
//!   `[Download*] [Bell] [Recording*] [BT*] [Wi-Fi] [Battery % + 22px Icon*] [Clock] [32×32 Square Avatar]`.
//! - Hero-page transparent-to-scrolled backdrop fade (`0.0 -> rgba(0,0,0,0.5)`),
//!   opaque `#000000` on Settings / QAM / Main Menu / Modals / High-Contrast,
//!   and forced visible backdrop when focus enters the top bar.
//! - Strictly `40px` logical bottom action bar with `1px` center-peaked gradient
//!   top hairline and crisp `25px` vector gamepad glyphs (zero leaked keyboard
//!   strings in gamepad mode).

use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Id, Painter, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::Place;
use super::super::input::Press;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, Frame, Page, Tab, nav_sound, quick_access, screens};
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::home::HomeFooter;
use super::primitives;

// ---------- Canonical Focus IDs (SSoT — shared by `mod.rs::is_bar_id` and `AuroraDefault`) ----------

pub(crate) fn top_search_id() -> Id {
    Id::unique("bp-top-search")
}

pub(crate) fn top_download_id() -> Id {
    Id::unique("bp-top-download")
}

pub(crate) fn top_bell_id() -> Id {
    Id::unique("bp-top-bell")
}

pub(crate) fn top_avatar_id() -> Id {
    Id::unique("bp-top-avatar")
}

// ---------- Bar Height Helpers (used by `mod.rs::frame`, `mod.rs::toast_metrics`, `chrome.rs`) ----------

/// Scaled logical height of the `40px` SteamOS Top Bar, clamped to `25%` of `screen.height()`.
pub(crate) fn header_height(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let base = SpMetrics::HEADER_HEIGHT * s;
    let max_h = if screen.height().is_finite() && screen.height() > 0.0 {
        screen.height() * 0.25
    } else {
        base
    };
    base.min(max_h).max(0.0)
}

/// Scaled logical height of the `40px` SteamOS Bottom Action Bar, clamped to `25%` of `screen.height()`.
pub(crate) fn footer_height(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    // Reserve the touch height in the layout itself on compact screens:
    // expanding only the interaction rectangle would steal hits above the bar.
    let natural = SpMetrics::FOOTER_HEIGHT * s;
    let base = if screen.width() <= 720.0 { natural.max(paint::MIN_HIT_TARGET_PX) } else { natural };
    let max_h = if screen.height().is_finite() && screen.height() > 0.0 {
        screen.height() * 0.25
    } else {
        base
    };
    base.min(max_h).max(0.0)
}

/// Lay out the whole localized string within its own action cell. Prefer
/// wrapping at the normal font size; only fit down if height is exhausted.
pub(in crate::bigpicture) fn paint_cell_label(p: &Painter, cell: Rect, label: &str, font: FontId, ink: Color32) {
    if !cell.is_positive() || label.is_empty() { return; }
    let layout = |size: f32| {
        let mut f = font.clone();
        f.size = size;
        p.layout(label.to_owned(), f, ink, cell.width())
    };
    let fits = |size: egui::Vec2| size.x <= cell.width() && size.y <= cell.height();
    let mut galley = layout(font.size);
    if !fits(galley.size()) {
        let (mut lo, mut hi) = (0.5_f32.min(font.size), font.size);
        for _ in 0..8 {
            let mid = (lo + hi) * 0.5;
            if fits(layout(mid).size()) { lo = mid; } else { hi = mid; }
        }
        galley = layout(lo);
    }
    let origin = Align2::LEFT_CENTER.anchor_size(cell.left_center(), galley.size()).min;
    p.with_clip_rect(cell.intersect(p.clip_rect())).galley(origin, galley, ink);
}

#[cfg(test)]
#[test]
fn w33_compact_footer_reserves_touch_height_in_layout() {
    for scale in [0.67, 1.0, 1.5] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        assert!(footer_height(screen, scale) >= paint::MIN_HIT_TARGET_PX);
    }
}

// ---------- Pure Top Bar Geometry & Painter (headlessly unit-testable) ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum UserPresence {
    #[default]
    Online,
    InGame,
    Away,
    Offline,
}

impl UserPresence {
    const fn accent_color(self) -> Color32 {
        match self {
            Self::Online => SpPalette::FRIEND_ONLINE,
            Self::InGame => SpPalette::FRIEND_IN_GAME,
            Self::Away => SpPalette::AMBER,
            Self::Offline => SpPalette::FRIEND_OFFLINE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TopBarLayout {
    status_unit: f32,
    pub bar_rect: Rect,
    pub search_rect: Rect,
    pub download_rect: Option<Rect>,
    pub bell_rect: Rect,
    pub recording_rect: Option<Rect>,
    pub bt_rect: Option<Rect>,
    pub wifi_rect: Rect,
    pub battery_rect: Option<Rect>,
    pub clock_rect: Rect,
    pub avatar_rect: Rect,
}

#[derive(Clone, Debug)]
pub(crate) struct TopBarState<'a> {
    /// Normalized backdrop opacity `0.0..=1.0` (`0.0` transparent at Hero top; `1.0` = `rgba(0,0,0,0.5)`).
    pub bg_opacity: f32,
    /// When `true` (Settings / QAM / Menu / Modal / High-Contrast), paints solid `#000000`.
    pub opaque: bool,
    /// Optional subpage title displayed on the left when search is not focused (e.g. `None` on Home/Library/Detail).
    pub page_title: Option<&'a str>,
    pub search_focused: bool,
    pub home_edge_search: bool,
    pub search_placeholder: &'a str,
    pub download_summary: Option<(f32, &'a str)>,
    pub download_focused: bool,
    pub unread_notifications: usize,
    pub bell_focused: bool,
    pub is_recording: bool,
    pub bluetooth_active: bool,
    /// Wi-Fi strength 1..=4, known disconnect (0), or unknown (None).
    pub wifi_strength: Option<u8>,
    /// Host battery percentage `Some(0..=100)` when a battery is present.
    pub battery_percent: Option<u8>,
    pub battery_charging: bool,
    pub clock_text: &'a str,
    pub avatar_initials: &'a str,
    pub presence: UserPresence,
    pub avatar_focused: bool,
    /// When `true`, skips drawing fallback monogram because caller painted real texture cover.
    pub skip_avatar_fill: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageChrome {
    Home,
    Library,
    Detail,
    Settings,
}

impl PageChrome {
    fn for_page(
        page: &Page, steam_skin: bool, covered: bool, screen: Rect, pixels_per_point: f32,
    ) -> Option<Self> {
        // The Steam skin owns this route. Layout is in logical points; output
        // density is only a validity check, never a device or resolution selector.
        if !steam_skin || covered || !primitives::rect_is_finite(screen)
            || !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
            return None;
        }
        match page {
            Page::Tab(Tab::Home) => Some(Self::Home),
            Page::Tab(Tab::Library) => Some(Self::Library),
            Page::Game(_) => Some(Self::Detail),
            Page::Settings => Some(Self::Settings),
            _ => None,
        }
    }

}

// Reserve the actual optional cells, a usable leading search target, gaps
// and safe edges before allocating one shared icon/text scale to the cluster.
mod status_flow {
    pub(super) fn unit(
        base: f32,
        width: f32,
        height: f32,
        download: bool,
        recording: bool,
        bluetooth: bool,
        battery: bool,
        native: bool,
    ) -> f32 {
        let gap = if native { 14.0 } else { 10.0 };
        let mut budget = 44.0 + 48.0 + 32.0 + 58.0 + 22.0 + 32.0 + 4.0 * gap;
        for (present, points) in [
            (download, 72.0),
            (recording, 22.0),
            (bluetooth, 18.0),
            (battery, if native { 62.0 } else { 82.0 }),
        ] {
            if present {
                budget += points + gap;
            }
        }
        base.min(width / budget).min(height / 32.0)
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn optional_cells_at_logical_dpi_fit_without_a_resolution_or_skin_cutoff() {
            for (w, h) in [
                (1280.0, 720.0),
                (1280.0, 800.0),
                (1920.0, 1080.0),
                (1007.0, 661.0),
            ] {
                for dpi in [1.0, 1.5] {
                    for skin in [false, true] {
                        for bits in 0u8..16 {
                            let fit = |width| {
                                unit(
                                    2.6,
                                    width,
                                    40.0_f32.min(h / dpi * 0.25),
                                    bits & 1 != 0,
                                    bits & 2 != 0,
                                    bits & 4 != 0,
                                    bits & 8 != 0,
                                    skin,
                                )
                            };
                            let s = fit(w / dpi);
                            assert!(s > 0.0 && s <= 2.6 && fit(w / dpi + 1.0) >= s);
                        }
                    }
                }
            }
            let fit = |all| unit(3.0, 760.0, 120.0, all, all, all, all, true);
            assert!(fit(true) < fit(false));
        }
    }
}

/// Compute pure, strictly non-overlapping `40px` Top Bar layout with ZERO Aurora nav tabs
/// and right status cluster strictly L→R:
/// `[Download*] [Bell] [Recording*] [BT*] [Wi-Fi] [Battery*] [Clock] [32×32 Square Avatar]`.
fn compute_top_bar_layout(
    screen: Rect,
    scale: f32,
    has_download: bool,
    is_recording: bool,
    has_bluetooth: bool,
    has_battery: bool,
    odin: Option<PageChrome>,
) -> TopBarLayout {
    let s = primitives::sanitize_scale(scale);
    let safe_screen=screen;
    if !primitives::rect_is_finite(screen) {
        return TopBarLayout {status_unit:s,bar_rect:Rect::NOTHING,search_rect:Rect::NOTHING,
            download_rect:None,bell_rect:Rect::NOTHING,recording_rect:None,bt_rect:None,
            wifi_rect:Rect::NOTHING,battery_rect:None,clock_rect:Rect::NOTHING,avatar_rect:Rect::NOTHING};
    }

    let bar_h = header_height(safe_screen, s);
    let bar_rect = Rect::from_min_max(
        safe_screen.min,
        pos2(safe_screen.right(), safe_screen.top() + bar_h),
    );
    let s = status_flow::unit(s,bar_rect.width(),bar_h,has_download,is_recording,has_bluetooth,has_battery,odin.is_some());
    let cy = bar_rect.center().y;
    let pad_right = if odin.is_some() {
        (bar_rect.width() * 0.018).clamp(12.0 * s, 24.0 * s)
    } else {
        (10.0 * s).min(bar_rect.width() * 0.04)
    };
    let left_ratio = if odin == Some(PageChrome::Library) { 0.013 } else { SpMetrics::PAGE_GUTTER_VW };
    let pad_left = (bar_rect.width() * left_ratio)
        .clamp(8.0 * s, (bar_rect.width() * 0.08).max(8.0 * s));
    let gap = if odin.is_some() { 14.0 * s } else { 10.0 * s }
        .min(bar_rect.width() * 0.015);

    let slot = |right: f32, w: f32, h: f32| {
        let h = h.min(bar_h).max(1.0);
        let y = (cy - h * 0.5).max(bar_rect.top()).min(bar_rect.bottom() - h);
        Rect::from_min_size(pos2(right - w, y), vec2(w, h))
    };
    let mut rx = bar_rect.right() - pad_right;

    // Reserve the same square at the trailing edge on every route.
    let side = (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0);
    let avatar_rect = slot(rx, side, side);
    rx = avatar_rect.left() - gap;

    // 7. Tabular-nums Clock (.Clock).
    let clock_w = (58.0 * s).min((bar_rect.width() * 0.12).max(24.0 * s));
    let clock_rect = slot(rx, clock_w, 24.0 * s);
    rx = clock_rect.left() - gap;

    // 6. Optional Host Battery (% + 22px Icon).
    let battery_rect = if has_battery {
        let max_battery_w = if odin.is_some() { 62.0 } else { 82.0 };
        let bat_w = (max_battery_w * s).min((bar_rect.width() * 0.14).max(40.0 * s));
        let r = slot(rx, bat_w, SpMetrics::HEADER_BATTERY_HEIGHT * s);
        rx = r.left() - if odin.is_some() { 5.0 * s } else { gap };
        Some(r)
    } else {
        None
    };

    // 5. Wi-Fi Signal Icon (18px glyph in 22px slot).
    let wifi_size = (SpMetrics::HEADER_ICON_SIZE * s + 4.0 * s).min(bar_h).max(1.0);
    let wifi_rect = slot(rx, wifi_size, wifi_size);
    rx = wifi_rect.left() - if odin.is_some() { 7.0 * s } else { gap };

    // 4. Optional Bluetooth Indicator.
    let bt_rect = if has_bluetooth {
        let bt_size = (SpMetrics::HEADER_ICON_SIZE * s).min(bar_h).max(1.0);
        let r = slot(rx, bt_size, bt_size);
        rx = r.left() - gap;
        Some(r)
    } else {
        None
    };

    // 3. Optional Game Recording Indicator.
    let recording_rect = if is_recording {
        let rec_w = (22.0 * s).min(bar_h).max(1.0);
        let rec_h = (SpMetrics::HEADER_ICON_SIZE * s).min(bar_h).max(1.0);
        let r = slot(rx, rec_w, rec_h);
        rx = r.left() - gap;
        Some(r)
    } else {
        None
    };

    // 2. Notification Bell (.NotificationsIcon).
    let bell_side = (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0);
    let bell_h = if odin == Some(PageChrome::Home) {
        // Keep the wide focus cell, but leave vertical room for the
        // measured lower baseline instead of clamping it back to the center.
        bell_side.min(bar_h * 0.74)
    } else { bell_side };
    let bell_rect = slot(rx, bell_side, bell_h);
    rx = bell_rect.left() - if odin.is_some() { 5.0 * s } else { gap };

    // 1. Optional Download Progress Capsule (.HeaderDownloadContainer).
    let download_rect = if has_download {
        let dl_w = (72.0 * s).min((bar_rect.width() * 0.12).max(48.0 * s));
        let dl_h = (28.0 * s).min((bar_h - 4.0 * s).max(1.0)).max(1.0);
        let r = slot(rx, dl_w, dl_h);
        rx = r.left() - gap;
        Some(r)
    } else {
        None
    };

    // Left flex-grow Search / Title Container (.SearchAndTitleContainer).
    let search_h = (SpMetrics::AVATAR_SIZE * s).min(bar_h).max(1.0);
    let search_right = (rx - 4.0 * s).max(bar_rect.left() + 1.0);
    let search_left = (bar_rect.left() + pad_left).min((search_right - 1.0).max(bar_rect.left()));
    let search_rect = slot(
        search_right.max(search_left + 1.0),
        search_right.max(search_left + 1.0) - search_left,
        search_h,
    ).intersect(bar_rect);

    TopBarLayout {
        status_unit:s,
        bar_rect,
        search_rect,
        download_rect,
        bell_rect,
        recording_rect,
        bt_rect,
        wifi_rect,
        battery_rect,
        clock_rect,
        avatar_rect,
    }
}

// Reserve measured ink only when the search control remains usable.
fn split_status_readout(search: Rect, label_w: f32, unit: f32) -> Option<(Rect, Rect)> {
    if !search.is_positive() || !label_w.is_finite() || label_w <= 0.0 || !unit.is_finite() || unit <= 0.0 {
        return None;
    }
    let gap = 8.0 * unit;
    let edge = search.right() - label_w - unit;
    if edge - gap - search.left() < 44.0 * unit { return None; }
    Some((Rect::from_min_max(search.min, pos2(edge - gap, search.bottom())),
          Rect::from_min_max(pos2(edge, search.top()), search.max)))
}

#[inline]
fn tabular_status_font(scale: f32) -> FontId {
    FontId::new(SpTypography::HEADER_STATUS * scale, FontFamily::Monospace)
}

#[derive(Clone)]
struct DetailBackdrop {
    app_id: model::AppId,
    pass: u64,
    hero_rect: Rect,
    url: String,
}

fn detail_backdrop_id() -> Id {
    Id::unique("steam-game-detail-backdrop")
}

pub(super) fn remember_detail_backdrop(
    ui: &Ui,
    app_id: model::AppId,
    hero_rect: Rect,
    url: Option<String>,
) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx().data_mut(|data| {
        if let Some(url) = url {
            data.insert_temp(detail_backdrop_id(), DetailBackdrop { app_id, pass, hero_rect, url });
        } else {
            data.remove::<DetailBackdrop>(detail_backdrop_id());
        }
    });
}

/// Reuse the Hero cover transform and sample only the region underneath the header.
fn detail_blur_shape(
    texture: egui::load::SizedTexture,
    hero: Rect,
    bar: Rect,
    opacity: f32,
) -> Option<egui::Shape> {
    let part = hero.intersect(bar);
    if !primitives::rect_is_finite(hero) || !primitives::rect_is_finite(bar)
        || !part.is_positive() || !opacity.is_finite() || opacity <= 0.001
        || !texture.size.x.is_finite() || !texture.size.y.is_finite()
        || texture.size.x <= 0.0 || texture.size.y <= 0.0
    {
        return None;
    }
    let scale = (hero.width() / texture.size.x).max(hero.height() / texture.size.y);
    let cover = Rect::from_center_size(hero.center(), texture.size * scale);
    let uv = |p: Pos2| pos2(
        (p.x - cover.left()) / cover.width(),
        (p.y - cover.top()) / cover.height(),
    );
    Some(egui::Shape::image(
        texture.id,
        part,
        Rect::from_min_max(uv(part.min), uv(part.max)),
        Color32::WHITE.gamma_multiply(opacity.clamp(0.0, 1.0)),
    ))
}

fn paint_detail_blur(ui: &Ui, bar: Rect, app_id: model::AppId, opacity: f32) {
    let data = ui.ctx().data(|d| d.get_temp::<DetailBackdrop>(detail_backdrop_id()));
    let Some(data) = data.filter(|d| d.app_id == app_id && d.pass == ui.ctx().cumulative_pass_nr())
    else {
        return;
    };
    if !data.hero_rect.intersect(bar).is_positive() || opacity <= 0.001 {
        return;
    }
    let px = (data.hero_rect.size() * ui.ctx().pixels_per_point() * 0.5).max(vec2(16.0, 16.0));
    let mut uri = w::sized_url(&data.url, px, false);
    if uri == data.url {
        // The sized decoder cannot blur local artwork; keep the normal scrim.
        return;
    }
    uri.push_str(w::BLUR_SUFFIX);
    if let Ok(egui::load::TexturePoll::Ready { texture }) = ui.ctx().try_load_texture(
        &uri,
        egui::TextureOptions::LINEAR,
        egui::load::SizeHint::default(),
    ) && let Some(shape) = detail_blur_shape(texture, data.hero_rect, bar, opacity) {
        ui.painter().add(shape);
    }
}

fn solid_native_status_bell(odin: Option<PageChrome>, opaque: bool) -> bool {
    !opaque && matches!(odin, Some(PageChrome::Home | PageChrome::Detail))
}

/// Pure painter for the SteamOS `40px` Top Bar.
fn paint_top_bar_chrome(
    p: &Painter,
    layout: &TopBarLayout,
    state: &TopBarState<'_>,
    _scale: f32,
    odin: Option<PageChrome>,
) {
    if !primitives::rect_is_finite(layout.bar_rect) {
        return;
    }
    let s = layout.status_unit;
    let odin_home = odin == Some(PageChrome::Home) && !state.opaque;

    // 1. Dynamic backdrop: solid `#000000` when opaque, else scroll-faded `rgba(0,0,0,0.5)`.
    if state.opaque {
        let fill = if odin == Some(PageChrome::Settings) {
            // Settings has a dark slate header even when its content panes
            // are individually opaque. Modal / QAM / high-contrast stay black.
            Color32::from_rgb(33, 35, 41)
        } else {
            SpPalette::FOOTER_QAM_BG
        };
        p.rect_filled(layout.bar_rect, CornerRadius::ZERO, fill);
    } else {
        if odin_home {
            paint_odin_home_header_wash(p, layout.bar_rect);
        }
        let op = if state.bg_opacity.is_finite() {
            state.bg_opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if op > 0.001 {
            let bg = if op >= 0.999 {
                SpPalette::BAR_TRANSLUCENT_BG
            } else {
                let a = (f32::from(SpPalette::BAR_TRANSLUCENT_BG.a()) * op)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                Color32::from_rgba_unmultiplied(0, 0, 0, a)
            };
            p.rect_filled(layout.bar_rect, CornerRadius::ZERO, bg);
        }
    }

    // 2. Left Search / Title container.
    if layout.search_rect.is_positive() && odin_home
        && !state.search_focused && state.page_title.is_none()
    {
        let slot = layout.search_rect;
        let center = pos2(slot.right() - 11.5 * s, layout.bell_rect.center().y - s);
        let r = (5.7 * s).min(slot.height() * 0.20);
        let stroke = Stroke::new((2.5 * s).min(r * 0.50), SpPalette::HIGH_EMPHASIS);
        let clipped = p.with_clip_rect(slot);
        clipped.circle_stroke(center, r, stroke);
        clipped.line_segment(
            [center + vec2(r * 0.70, r * 0.70), center + vec2(r * 1.36, r * 1.36)],
            stroke,
        );
    } else if layout.search_rect.is_positive() {
        paint_search_bar(
            p,
            layout.search_rect,
            state.search_focused,
            state.search_placeholder,
            state.page_title,
            s,
            state.home_edge_search,
            odin == Some(PageChrome::Library),
        );
    }

    // 3. Optional Download progress capsule.
    if let (Some(dl_rect), Some((progress, label))) = (layout.download_rect, state.download_summary)
        && dl_rect.is_positive()
    {
        paint_download_capsule(p, dl_rect, label, progress, state.download_focused, s);
    }

    // 4. Notification bell cell.
    if layout.bell_rect.is_positive() {
        paint_bell_cell(
            p, layout.bell_rect, state.unread_notifications, state.bell_focused, s,
            solid_native_status_bell(odin, state.opaque),
        );
    }

    // 5. Optional Game Recording indicator.
    if state.is_recording
        && let Some(rec_rect) = layout.recording_rect
        && rec_rect.is_positive()
    {
        paint_recording_indicator(p, rec_rect, s);
    }

    // 6. Optional Bluetooth indicator.
    if state.bluetooth_active
        && let Some(bt_rect) = layout.bt_rect
        && bt_rect.is_positive()
    {
        paint_bluetooth_icon(p, bt_rect, s);
    }

    // 7. Wi-Fi signal bars.
    if layout.wifi_rect.is_positive() {
        paint_status_wifi(p, layout.wifi_rect, state.wifi_strength, odin.is_some(), s);
    }

    // 8. Optional Host Battery (% + 22px icon).
    if let (Some(bat_rect), Some(pct)) = (layout.battery_rect, state.battery_percent)
        && bat_rect.is_positive()
    {
        paint_battery_indicator(p, bat_rect, pct, state.battery_charging, s, odin.is_some());
    }

    // 9. Tabular-nums clock.
    if layout.clock_rect.is_positive() && !state.clock_text.is_empty() {
        let cell = layout.clock_rect;
        let mut font = if odin_home {
            w::font_bold(SpTypography::HEADER_STATUS * s)
        } else {
            tabular_status_font(s)
        };
        // Keep the complete localized clock (including AM/PM) in its own
        // cell at fractional scale; do not elide digits or steal avatar space.
        let ink = SpPalette::HIGH_EMPHASIS;
        let measured = p.layout_no_wrap(state.clock_text.to_owned(), font.clone(), ink);
        let fit = (cell.width() / measured.size().x.max(1.0))
            .min(cell.height() / measured.size().y.max(1.0)).min(1.0);
        font.size *= fit;
        let galley = if fit < 1.0 {
            p.layout_no_wrap(state.clock_text.to_owned(), font, ink)
        } else { measured };
        let origin = Align2::CENTER_CENTER.anchor_size(cell.center(), galley.size()).min;
        p.with_clip_rect(cell).galley(origin, galley, ink);
    }

    // 10. Square 32×32px user avatar with 2px micro-radius & focused cell inversion.
    if layout.avatar_rect.is_positive() {
        let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        if state.avatar_focused {
            let focus_cell = layout.avatar_rect.expand(2.0 * s).intersect(layout.bar_rect);
            p.rect_filled(focus_cell, r_sm, SpPalette::FOCUS_BG);
        }
        if !state.skip_avatar_fill {
            paint_avatar_fallback(p, layout.avatar_rect, state.avatar_initials, s);
            paint_avatar_presence_border(p, layout.avatar_rect, state.presence, s, odin.is_some());
        }
    }
}

fn paint_odin_home_header_wash(p: &Painter, bar: Rect) {
    // The stable Home header continues the blue-grey scene, it is not its
    // own black strip. Fade into the live game backdrop; never copy a capture.
    let mut mesh = egui::Mesh::default();
    for (position, color) in [
        (bar.left_top(), Color32::from_rgba_unmultiplied(21, 34, 47, 228)),
        (bar.right_top(), Color32::from_rgba_unmultiplied(15, 23, 32, 228)),
        (bar.left_bottom(), Color32::TRANSPARENT),
        (bar.right_bottom(), Color32::TRANSPARENT),
    ] {
        mesh.colored_vertex(position, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    p.add(mesh);
}

// The focused field on the uncovered Steam Home touches the top and left
// edges. Keep the right boundary computed from the live optional status
// widgets, so downloads and other statuses do not overlap the search area.
fn home_search_area(bar: Rect, search: Rect, home: bool) -> Rect {
    if home {
        Rect::from_min_max(bar.min, pos2(search.right(), bar.bottom())).intersect(bar)
    } else {
        search
    }
}

fn paint_search_bar(
    p: &Painter,
    rect: Rect,
    focused: bool,
    placeholder: &str,
    page_title: Option<&str>,
    s: f32,
    home_edge: bool,
    inline_library: bool,
) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let cy = rect.center().y;
    let icon_font = w::font(SpMetrics::HEADER_ICON_SIZE * s);

    if focused {
        let clipped;
        let (p, radius, icon_inset, text_inset) = if home_edge {
            // An expanding strip may briefly be narrower than its content.
            // Clip the magnifier and placeholder to the actual white field.
            clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
            (&clipped, CornerRadius::ZERO, 20.0, 54.0)
        } else {
            (p, r_sm, 10.0, 34.0)
        };
        p.rect_filled(rect, radius, SpPalette::FOCUS_BG);
        let icon_pos = pos2(rect.left() + icon_inset * s, cy);
        p.text(icon_pos, Align2::LEFT_CENTER, icons::SEARCH, icon_font, SpPalette::FOCUS_INK);
        let text_x = rect.left() + text_inset * s;
        let max_w = (rect.right() - text_x - 10.0 * s).max(1.0);
        paint::line(
            p,
            pos2(text_x, cy),
            Align2::LEFT_CENTER,
            placeholder,
            w::font_medium(SpTypography::HEADER_SEARCH * s),
            SpPalette::GREYNEUTRAL_11,
            max_w,
        );
    } else if inline_library && page_title.is_none() {
        // Leave the Library's search affordance visible at the leading edge
        // when focus remains on the game grid; it still opens Aurora's real
        // Search page and advertises only the query it supports.
        let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
        clipped.text(
            pos2(rect.left() + 3.0 * s, cy), Align2::LEFT_CENTER,
            icons::SEARCH, icon_font, SpPalette::HIGH_EMPHASIS,
        );
        let x = rect.left() + 36.0 * s;
        if rect.right() > x + 1.0 {
            paint::line(
                &clipped, pos2(x, cy), Align2::LEFT_CENTER, placeholder,
                w::font_medium(SpTypography::HEADER_SEARCH * s), SpPalette::GREYNEUTRAL_11,
                rect.right() - x,
            );
        }
    } else {
        if let Some(title) = page_title
            && !title.is_empty()
        {
            let max_w = (rect.width() - 34.0 * s).max(1.0);
            paint::line(
                p,
                pos2(rect.left(), cy),
                Align2::LEFT_CENTER,
                title,
                w::font_semibold(SpTypography::HEADER_SEARCH * s),
                SpPalette::FIELD_LABEL,
                max_w,
            );
        }
        let icon_pos = pos2(rect.right() - 8.0 * s, cy);
        p.text(icon_pos, Align2::RIGHT_CENTER, icons::SEARCH, icon_font, SpPalette::HIGH_EMPHASIS);
    }
}

fn paint_download_capsule(
    p: &Painter,
    rect: Rect,
    label: &str,
    progress: f32,
    focused: bool,
    s: f32,
) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let (bg, fg) = if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::HIGH_EMPHASIS)
    };
    p.rect_filled(rect, r_sm, bg);

    let frac = if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if !focused && frac > 0.005 {
        let fill_rect = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
        p.with_clip_rect(fill_rect)
            .rect_filled(rect, r_sm, SpPalette::BLUE_8.gamma_multiply(0.55));
    }
    if !focused {
        p.rect_stroke(
            rect,
            r_sm,
            Stroke::new(1.0, SpPalette::BLUE_8.gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
    }

    let cy = rect.center().y;
    p.text(
        pos2(rect.left() + 8.0 * s, cy),
        Align2::LEFT_CENTER,
        icons::DOWNLOAD,
        w::font(13.0 * s),
        if focused { fg } else { SpPalette::BLUE_8 },
    );
    paint::line(
        p,
        pos2(rect.left() + 24.0 * s, cy),
        Align2::LEFT_CENTER,
        label,
        w::font_bold((SpTypography::BADGE_TINY + 1.5) * s),
        fg,
        (rect.width() - 30.0 * s).max(1.0),
    );
}

fn paint_bell_cell(
    p: &Painter, rect: Rect, unread: usize, focused: bool, s: f32, solid_native: bool,
) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let fg = if focused {
        p.rect_filled(rect, r_sm, SpPalette::FOCUS_BG);
        SpPalette::FOCUS_INK
    } else if solid_native || unread > 0 {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };

    if solid_native {
        let c = rect.center();
        let u = (7.5 * s).min(rect.height() * 0.27);
        let pt = |x, y| c + vec2(u * x, u * y);
        p.circle_filled(pt(0.0, -0.30), u * 0.67, fg);
        p.add(egui::Shape::convex_polygon(
            vec![pt(-0.64, -0.30), pt(0.64, -0.30), pt(0.73, 0.29),
                 pt(1.0, 0.60), pt(-1.0, 0.60), pt(-0.73, 0.29)],
            fg, Stroke::NONE,
        ));
        p.circle_filled(pt(0.0, 0.86), u * 0.20, fg);
    } else {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            icons::BELL,
            w::font(SpMetrics::HEADER_ICON_SIZE * s),
            fg,
        );
    }

    if unread > 0 {
        let dot_pos = pos2(rect.center().x + 6.5 * s, rect.center().y - 6.5 * s);
        let dot_r = (3.5 * s).clamp(2.5, 6.0);
        p.circle_filled(dot_pos, dot_r, SpPalette::BLUE_8);
    }
}

fn paint_recording_indicator(p: &Painter, rect: Rect, s: f32) {
    let c = rect.center();
    let outer_r = (6.5 * s).min(rect.width().min(rect.height()) * 0.45);
    let inner_r = (4.0 * s).min(outer_r * 0.7);
    p.circle_filled(c, outer_r, SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35));
    p.circle_filled(c, inner_r, SpPalette::DESTRUCTIVE_RED);
}

fn paint_bluetooth_icon(p: &Painter, rect: Rect, s: f32) {
    let stroke = Stroke::new((1.5 * s).clamp(1.0, 2.5), SpPalette::FIELD_LABEL);
    let cx = rect.center().x;
    let cy = rect.center().y;
    let top = rect.top() + 2.5 * s;
    let bot = rect.bottom() - 2.5 * s;
    let dx = (rect.width() * 0.30).max(2.5 * s);
    let dy = ((bot - top) * 0.25).max(2.5 * s);
    let pts = [
        pos2(cx - dx * 0.85, cy - dy),
        pos2(cx + dx, cy + dy),
        pos2(cx, bot),
        pos2(cx, top),
        pos2(cx + dx, cy - dy),
        pos2(cx - dx * 0.85, cy + dy),
    ];
    for pair in pts.windows(2) {
        p.line_segment([pair[0], pair[1]], stroke);
    }
}

fn paint_status_wifi(p: &Painter, rect: Rect, signal: Option<u8>, native: bool, s: f32) {
    if native {
        paint_odin_wifi_icon(p, rect, signal, s);
    } else if let Some(strength) = signal {
        // Unknown radio data must not become a red disconnect slash when
        // an Odin detail overlay temporarily uses the legacy painter.
        paint_wifi_icon(p, rect, strength, s);
    }
}

fn paint_wifi_icon(p: &Painter, rect: Rect, strength: u8, s: f32) {
    let bars = 4usize;
    let gap = 2.0 * s;
    let bar_w = ((rect.width() - gap * (bars as f32 - 1.0)) / bars as f32).max(2.0);
    let bottom = rect.bottom() - 3.0 * s;
    let max_h = (rect.height() - 6.0 * s).max(4.0);

    for i in 0..bars {
        let frac = (i as f32 + 1.0) / bars as f32;
        let h = max_h * (0.30 + 0.70 * frac);
        let x = rect.left() + i as f32 * (bar_w + gap);
        let r = Rect::from_min_max(pos2(x, bottom - h), pos2(x + bar_w, bottom));
        let active = (i as u8) < strength.min(4);
        let color = if active {
            SpPalette::HIGH_EMPHASIS
        } else {
            SpPalette::GREYNEUTRAL_11.gamma_multiply(0.35)
        };
        p.rect_filled(r, primitives::corner_radius(1.0 * s), color);
    }

    if strength == 0 {
        p.line_segment(
            [
                pos2(rect.left() + 2.0 * s, rect.bottom() - 2.0 * s),
                pos2(rect.right() - 2.0 * s, rect.top() + 2.0 * s),
            ],
            Stroke::new((1.5 * s).clamp(1.0, 2.5), SpPalette::DESTRUCTIVE_RED),
        );
    }
}

fn paint_odin_wifi_icon(p: &Painter, rect: Rect, strength: Option<u8>, s: f32) {
    // Three nested sector arcs plus the point: paint the four existing levels
    // and keep the disconnect slash. Never infer connectivity from the skin.
    let side = rect.width().min(rect.height()) * 0.72;
    let corner = rect.center() + vec2(-side * 0.44, side * 0.44);
    let known_strength = strength.map_or(0, |level| level.min(4));
    let ink = |level| if level <= known_strength {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_11.gamma_multiply(0.35)
    };
    let sw = (1.7 * s).clamp(1.0, 3.1);
    p.circle_filled(corner, (side * 0.068).max(1.0), ink(1));
    for level in 2..=4 {
        let radius = side * (0.30 + 0.27 * f32::from(level - 2));
        let points = (0..=8).map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2
                + std::f32::consts::FRAC_PI_2 * (i as f32 / 8.0);
            corner + vec2(angle.cos() * radius, angle.sin() * radius)
        }).collect();
        p.add(egui::Shape::line(points, Stroke::new(sw, ink(level))));
    }
    if strength == Some(0) {
        p.line_segment([
            rect.left_bottom() + vec2(3.0 * s, -3.0 * s),
            rect.right_top() + vec2(-3.0 * s, 3.0 * s),
        ], Stroke::new(sw, SpPalette::DESTRUCTIVE_RED));
    }
}

fn paint_battery_indicator(
    p: &Painter, rect: Rect, percent: u8, charging: bool, s: f32, odin: bool,
) {
    let pct = percent.min(100);
    let (fill_color, text_color) = if charging {
        (SpPalette::PLAY_GREEN, SpPalette::HIGH_EMPHASIS)
    } else if pct <= 10 {
        (SpPalette::DESTRUCTIVE_RED, SpPalette::DESTRUCTIVE_RED)
    } else if pct <= 20 {
        (SpPalette::BATTERY_LOW_YELLOW, SpPalette::BATTERY_LOW_YELLOW)
    } else {
        (SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS)
    };

    let cy = rect.center().y;
    let icon_h = (SpMetrics::HEADER_BATTERY_HEIGHT * s).min(rect.height());
    let body_h = (icon_h * 0.62).clamp(8.0 * s, icon_h);
    let body_w = (body_h * 1.75).min(rect.width() * if odin { 0.37 } else { 0.42 });
    let cap_w = (2.5 * s).max(1.5);
    let cap_h = (body_h * 0.44).max(3.0 * s);

    let cap_right = rect.right() - 2.0 * s;
    let cap = Rect::from_min_size(pos2(cap_right - cap_w, cy - cap_h * 0.5), vec2(cap_w, cap_h));
    let body = Rect::from_min_size(
        pos2(cap.left() - 1.0 * s - body_w, cy - body_h * 0.5),
        vec2(body_w, body_h),
    );

    // Tabular-nums percentage to the left of the battery icon.
    let pct_right = body.left() - 5.0 * s;
    let max_label_w = (pct_right - rect.left()).max(1.0);
    let label = format!("{pct}%");
    paint::line(
        p,
        pos2(pct_right, cy),
        Align2::RIGHT_CENTER,
        &label,
        tabular_status_font(if odin { s * 0.70 } else { s }),
        text_color,
        max_label_w,
    );

    // Battery outline + terminal cap + charge level fill.
    let r_body = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_stroke(
        body,
        r_body,
        Stroke::new((1.4 * s).clamp(1.0, 2.5), SpPalette::FIELD_LABEL),
        StrokeKind::Inside,
    );
    p.rect_filled(cap, primitives::corner_radius(1.0 * s), SpPalette::FIELD_LABEL);

    let inner = body.shrink(2.2 * s);
    if inner.is_positive() && pct > 0 {
        let level_w = (inner.width() * (f32::from(pct) / 100.0)).max(1.5 * s);
        let level = Rect::from_min_size(inner.min, vec2(level_w, inner.height()));
        p.rect_filled(level, primitives::corner_radius(1.0 * s), fill_color);
    }

    // Crisp vector charging bolt overlaid inside the battery body (zero font/emoji dependency).
    if charging {
        let bx = body.center().x;
        let by = body.center().y;
        let bw = body.width() * 0.16;
        let bh = body.height() * 0.34;
        let bolt = [
            pos2(bx + bw * 0.45, by - bh),
            pos2(bx - bw, by + bh * 0.12),
            pos2(bx + bw * 0.15, by + bh * 0.12),
            pos2(bx - bw * 0.45, by + bh),
        ];
        let bolt_stroke = Stroke::new((1.6 * s).clamp(1.0, 2.5), SpPalette::FOCUS_INK);
        for pair in bolt.windows(2) {
            p.line_segment([pair[0], pair[1]], bolt_stroke);
        }
    }
}

fn paint_avatar_fallback(p: &Painter, rect: Rect, initials: &str, s: f32) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    p.rect_filled(rect, r_sm, SpPalette::GREYNEUTRAL_7);
    if !initials.is_empty() {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials,
            w::font_bold(13.0 * s),
            SpPalette::HIGH_EMPHASIS,
        );
    } else {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            icons::USER,
            w::font(15.0 * s),
            SpPalette::HIGH_EMPHASIS,
        );
    }
}

fn paint_avatar_presence_border(
    p: &Painter, rect: Rect, presence: UserPresence, s: f32, odin: bool,
) {
    let r_sm = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
    let border_w = if odin { s.clamp(1.0, 2.0) } else { (2.0 * s).clamp(1.0, 3.0) };
    p.rect_stroke(
        rect,
        r_sm,
        Stroke::new(border_w, presence.accent_color()),
        StrokeKind::Inside,
    );
}

/// Determine whether SteamOS global chrome bars (`40px` top & bottom) must paint
/// solid `#000000` opaque backdrops (`Settings`, `GameManage` Properties modal, drawers,
/// modals, Gear menu, Library Filter drawer, or high-contrast mode).
pub(crate) fn is_chrome_opaque(
    page: &Page,
    drawer_open: bool,
    modal_open: bool,
    high_contrast: bool,
) -> bool {
    matches!(page, Page::Settings | Page::GameManage(_)) || drawer_open || modal_open || high_contrast
}

fn properties_header_owns_fill(
    page: &Page, drawer_open: bool, modal_open: bool, high_contrast: bool,
    focus_in_bar: bool, bg_opacity: f32,
) -> bool {
    matches!(page, Page::GameManage(_))
        && !drawer_open && !modal_open && !high_contrast && !focus_in_bar
        && bg_opacity.is_finite() && bg_opacity <= 0.001
}

/// Build the pure contextual SteamOS footer prompt list for M3/M2 screens (testable headlessly).
fn steam_page_footer_prompts(
    page: &Page,
    drawer_open: bool,
    modal_open: bool,
    shortcut_picker_open: bool,
    (x_hint, y_hint): (Option<String>, Option<String>),
    back_label: &str,
    home: Option<HomeFooter>,
) -> Vec<(Press, String)> {
    if !drawer_open && !modal_open && matches!(page, Page::Tab(Tab::Home))
        && let Some(home) = home
    {
        let mut hints = vec![(Press::Guide, t!("Menu").into())];
        match home {
            HomeFooter::Carousel { options } => {
                if options {
                    hints.push((Press::Start, t!("Options").into()));
                }
                hints.push((Press::A, t!("Select").into()));
                hints.push((Press::QuickAccess, t!("Quick Access").into()));
            }
            HomeFooter::LowerTabs => {
                // Separate hit rects for each shoulder, a single label for the pair.
                hints.push((Press::Lb, String::new()));
                hints.push((Press::Rb, t!("Switch tabs|home").into()));
                hints.push((Press::A, t!("Select").into()));
                hints.push((Press::B, t!("Back to top").into()));
            }
        }
        return hints;
    }
    let mut hints: Vec<(Press, String)> = Vec::with_capacity(7);
    let is_properties = matches!(page, Page::GameManage(_));
    let show_system_left =
        !drawer_open && !modal_open && !matches!(page, Page::Settings) && !is_properties;
    if show_system_left {
        hints.push((Press::Guide, t!("Menu").into()));
    }

    if !drawer_open && !modal_open && !is_properties {
        match page {
            Page::Tab(Tab::Library) => {
                if shortcut_picker_open {
                    if let Some(y) = y_hint {
                        hints.push((Press::Y, y));
                    }
                } else {
                    hints.push((Press::Start, t!("Sort").into()));
                    hints.push((Press::X, t!("Filters").into()));
                    hints.push((Press::Y, t!("Search").into()));
                }
            }
            Page::Game(_) => {
                hints.push((Press::Start, t!("Options").into()));
            }
            Page::Tab(Tab::Home) => {
                hints.push((Press::Start, t!("Options").into()));
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
            _ => {
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
        }
    }

    hints.push((Press::A, t!("Select").into()));
    hints.push((Press::B, back_label.into()));

    if !drawer_open && !modal_open && !matches!(page, Page::Settings) && !is_properties {
        hints.push((Press::QuickAccess, t!("Quick Access").into()));
    }
    hints
}

fn home_chrome_visible(
    is_home: bool, drawer_open: bool, modal_open: bool, osk_open: bool, high_contrast: bool,
) -> bool {
    is_home && !drawer_open && !modal_open && !osk_open && !high_contrast
}

fn use_home_chrome(bp: &BigPicture, high_contrast: bool) -> bool {
    home_chrome_visible(
        bp.is_steam_home_page(),
        bp.quick_access.is_some() || bp.menu.is_some() || bp.library_filter_drawer.is_some(),
        bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.pin_modal_open()
            || bp.game_gear_menu.is_some(),
        bp.osk_open(),
        high_contrast,
    )
}

fn home_chrome_high_contrast(
    steam_home: bool, inherited: bool, interface: impl FnOnce() -> bool,
) -> bool {
    if steam_home { interface() } else { inherited }
}

fn launcher_detail_interface_contrast(
    page: &Page,
    steam_skin: bool,
    covered: bool,
    interface: impl FnOnce() -> bool,
) -> Option<bool> {
    (steam_skin && !covered && matches!(page, Page::Game(_) | Page::GameManage(_)))
        .then(interface)
}

/// Detail and its chrome must agree on the live interface setting, not the
/// merged Decky flag (which also includes the FPS-counter ink preference).
/// Covered routes keep their legacy contrast and existing safety paint.
pub(super) fn launcher_detail_high_contrast(
    bp: &mut BigPicture, ui: &Ui, steam_skin: bool,
) -> Option<bool> {
    let page = bp.page();
    let properties_covered = if let Page::GameManage(app) = &page {
        #[cfg(target_os = "linux")]
        let tool_sheet = bp.manage.gap5_tools.is_some();
        #[cfg(not(target_os = "linux"))]
        let tool_sheet = false;
        tool_sheet || bp.manage.confirm_uninstall
            || bp.manage.cleanup_plan.is_some()
            || bp.manage.beta_preview.is_some()
            || bp.manage.dlc_plan.is_some()
            || bp.manage.launch.is_some()
            || super::game_menus::properties_dropdown_is_open(ui, *app)
    } else {
        false
    };
    let covered = properties_covered
        || bp.in_game()
        || bp.menu.is_some()
        || bp.quick_access.is_some()
        || bp.library_filter_drawer.is_some()
        || bp.game_gear_menu.is_some()
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.osk_open()
        || bp.shortcut_picker.is_some();
    launcher_detail_interface_contrast(&page, steam_skin && bp.is_steam_skin(), covered, || {
        bp.settings.ensure_accessibility_loaded().high_contrast
    })
}

fn chrome_high_contrast(bp: &mut BigPicture, ui: &Ui, steam_skin: bool) -> bool {
    if let Some(actual) = launcher_detail_high_contrast(bp, ui, steam_skin) {
        return actual;
    }
    let inherited = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    // The Decky key also combines the separate FPS-counter green-ink switch.
    // Only the real UI accessibility choice should mask the uncovered Steam
    // Home chrome. Keep the existing fallback for other surfaces.
    let steam_home = steam_skin && use_home_chrome(bp, false);
    home_chrome_high_contrast(steam_home, inherited, || {
        bp.settings.ensure_accessibility_loaded().high_contrast
    })
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn measured_wifi_strength(signal: Option<u8>, known_disconnected: bool) -> Option<u8> {
    if known_disconnected {
        Some(0)
    } else {
        // A zero/stale reading with unknown radio state is not a disconnect.
        signal.filter(|pct| *pct > 0).map(|pct| u16::from(pct).div_ceil(25).min(4) as u8)
    }
}

/// Stateful Top Bar entry point called from `BigPicture::top_bar()` when `self.is_steam_skin()`.
pub(crate) fn draw_top_bar(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame<'_>, screen: Rect) {
    let s = f.s;
    let dl_summary = super::super::active_download_summary(&f.app.state.downloads);
    let is_recording = super::super::system::recording::RecordingManager::global()
        .try_lock()
        .ok()
        .is_some_and(|m| m.is_recording());
    let bt_active = bp.sys_status.bluetooth_active();
    let battery_percent = bp.sys_status.battery_percent;
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let home_edge_search = use_home_chrome(bp, high_contrast);
    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let route_page = bp.page();
    let sort_chrome = matches!(route_page, Page::Tab(Tab::Library))
        && bp.library_filter_drawer.as_ref().is_some_and(|d| d.is_sort_menu())
        && super::library::w201_sort_chrome_unit(ui, screen, s).is_some();
    let odin = if sort_chrome { Some(PageChrome::Library) } else { PageChrome::for_page(
        &route_page, steam_skin,
        drawer_open || modal_open || bp.osk_open() || high_contrast || bp.in_game()
            || bp.shortcut_picker.is_some() || super::super::settings::settings_dropdown_visible(bp),
        screen, ui.ctx().pixels_per_point(),
    ) };

    let mut layout = compute_top_bar_layout(
        screen,
        s,
        dl_summary.is_some(),
        is_recording,
        bt_active,
        battery_percent.is_some(),
        odin,
    );

    layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, home_edge_search);
    // Use only the fresh background sample. Never poll hardware or label charger
    // input as system draw. Unknown readings cost no space on either skin.
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
    let watts = odin.is_some().then(super::super::system::SystemStatus::latest_pack_readout)
        .flatten().and_then(|sample| sample.system_power_watts);
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
    let watts: Option<f32> = None;
    let watt_cell = watts.filter(|w| w.is_finite() && *w >= 0.0 && *w <= 250.0)
        .and_then(|w| {
            let label = format!("{w:.1} W");
            let u = layout.status_unit;
            let width = paint::text_width(ui.painter(), &label, tabular_status_font(u));
            let (search, cell) = split_status_readout(layout.search_rect, width, u)?;
            layout.search_rect = search;
            Some((cell, label))
        });

    // Register strictly the 4 canonical SteamOS focus targets (0 Aurora nav tabs).
    let search_hit = bp.focus.item(ui, top_search_id(), layout.search_rect, screen, Place::Bar);
    if search_hit.focused {
        bp.focus.hide_ring();
    }
    if search_hit.activated {
        bp.open(Page::Search, f.now);
    }

    let mut dl_focused = false;
    if let Some(dl_rect) = layout.download_rect {
        let dl_hit = bp.focus.item(ui, top_download_id(), dl_rect, screen, Place::Bar);
        dl_focused = dl_hit.focused;
        if dl_hit.focused {
            bp.focus.hide_ring();
        }
        if dl_hit.activated {
            bp.switch_tab(Tab::Downloads, f.now, true);
            nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, bp.nav_sound_policy(f.app));
        }
    }

    let bell_hit = bp.focus.item(ui, top_bell_id(), layout.bell_rect, screen, Place::Bar);
    if bell_hit.focused {
        bp.focus.hide_ring();
    }
    if bell_hit.activated {
        bp.open_quick_access(&ui.ctx().clone(), quick_access::Section::Notifications, f.now);
    }

    // An anonymous avatar is a status icon, not a dead-end profile button.
    let avatar_focused = if f.app.state.steam_id != 0 {
        let hit = bp.focus.item(ui, top_avatar_id(), layout.avatar_rect, screen, Place::Bar);
        if hit.focused { bp.focus.hide_ring(); }
        if hit.activated { bp.open(Page::Profile(f.app.state.steam_id), f.now); }
        hit.focused
    } else {
        false
    };

    // Animate right-to-left white search expansion over `SpMotion::SEARCH_EXPAND_SECS` (`160ms`).
    let expand_secs = if paint::is_reduced_motion_ctx(ui.ctx()) {
        0.0
    } else {
        SpMotion::SEARCH_EXPAND_SECS
    };
    let expand_t = ui
        .ctx()
        .animate_bool_with_time(top_search_id().with("expand"), search_hit.focused, expand_secs)
        .clamp(0.0, 1.0);
    let mut paint_layout = layout;
    if search_hit.focused && expand_t < 0.999 {
        let min_w = (36.0 * s).min(layout.search_rect.width());
        let cur_w = min_w + (layout.search_rect.width() - min_w) * expand_t;
        paint_layout.search_rect = Rect::from_min_max(
            pos2(layout.search_rect.right() - cur_w, layout.search_rect.top()),
            layout.search_rect.max,
        );
    }

    // Focus activation can open the notification drawer or navigate in this
    // frame. Re-read the live cover state before painting the backdrop.
    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let focus_in_bar = search_hit.focused || dl_focused || bell_hit.focused || avatar_focused;
    let bg_opacity = if focus_in_bar {
        1.0
    } else {
        (bp.header_bg_opacity / super::super::DEFAULT_HEADER_BG_OPACITY).clamp(0.0, 1.0)
    };

    let page = bp.page();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let opaque = is_chrome_opaque(&page, drawer_open, modal_open, high_contrast)
        && !properties_header_owns_fill(&page, drawer_open, modal_open, high_contrast, focus_in_bar, bg_opacity);
    let odin = odin.filter(|o| *o != PageChrome::Home
        || (page == route_page && !opaque && !bp.osk_open()));

    let unread = f.app.state.notification_badge();

    // A Steam login (including Ethernet) tells us nothing about the radio.
    // Unknown stays unknown on pages and platforms without a measurement.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wifi_strength = measured_wifi_strength(
        bp.sys_status.health.wifi_details.signal, bp.sys_status.wifi_known_disconnected(),
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let wifi_strength = None;

    let me = f.app.state.me();
    let initials: String = me
        .and_then(|m| m.name.chars().find(|c| !c.is_whitespace()))
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let presence = if f.app.state.playing.is_some() || me.is_some_and(|m| m.in_game()) {
        UserPresence::InGame
    } else if let Some(m) = me {
        match m.state {
            model::PersonaState::Offline | model::PersonaState::Invisible => UserPresence::Offline,
            model::PersonaState::Away | model::PersonaState::Snooze => UserPresence::Away,
            _ => UserPresence::Online,
        }
    } else if f.app.state.online() {
        UserPresence::Online
    } else {
        UserPresence::Offline
    };

    let session_clock = (!bp.in_game() && !high_contrast && steam_skin)
        .then(|| bp.settings.gap2_session_clock()).flatten();
    let clock_text = if let Some(text) = session_clock.as_deref() {
        text
    } else if bp.sys_status.clock.is_empty() {
        ""
    } else {
        bp.sys_status.clock.as_str()
    };

    let download_summary = dl_summary.as_ref().map(|(frac, label)| (*frac, label.as_str()));
    let state = TopBarState {
        bg_opacity,
        opaque,
        page_title: matches!(route_page, Page::Settings).then(|| t!("Settings")),
        search_focused: search_hit.focused,
        home_edge_search,
        search_placeholder: t!("Search games"),
        download_summary,
        download_focused: dl_focused,
        unread_notifications: unread,
        bell_focused: bell_hit.focused,
        is_recording,
        bluetooth_active: bt_active,
        wifi_strength,
        battery_percent,
        battery_charging: bp.sys_status.battery_charging,
        clock_text,
        avatar_initials: &initials,
        presence,
        avatar_focused,
        skip_avatar_fill: true,
    };

    if !state.opaque && let Page::Game(app_id) = bp.page() {
        paint_detail_blur(ui, paint_layout.bar_rect, app_id, state.bg_opacity);
    }
    if sort_chrome {
        // The official sort modal suppresses Search but keeps the real status
        // strip bright. Undo ONLY the disabled painter factor, not disabled
        // input or transition opacity; timings/identity/radio data stay live.
        paint_layout.search_rect = Rect::NOTHING;
        let disabled = ui.visuals().disabled_alpha();
        if !ui.is_enabled() && disabled.is_finite() && disabled > 0.0 {
            ui.set_opacity((ui.opacity() / disabled).clamp(0.0, 1.0));
        }
    }
    let p = ui.painter().clone();
    paint_top_bar_chrome(&p, &paint_layout, &state, s, odin);
    if let Some((cell, label)) = watt_cell {
        let p = p.with_clip_rect(p.clip_rect().intersect(cell));
        paint::line(&p, cell.center(), Align2::CENTER_CENTER, &label,
            tabular_status_font(paint_layout.status_unit), SpPalette::HIGH_EMPHASIS, cell.width());
    }

    // Paint real square 32×32px avatar texture (fallback to `#2d323d` square + initials when unloaded).
    let avatar_url = me.and_then(|m| m.avatar_hash.as_deref())
        .filter(|hash| !hash.is_empty() && !hash.bytes().all(|byte| byte == b'0'))
        .map(|hash| model::art::avatar_full(Some(hash)));
    let av_rect = layout.avatar_rect;
    if av_rect.is_positive() {
        let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        if !avatar_url.as_deref().is_some_and(|url| w::paint_cover(ui, av_rect, url, cr)) {
            paint_avatar_fallback(&p, av_rect, &initials, s);
        }
        paint_avatar_presence_border(&p, av_rect, presence, s, odin.is_some());
    }
}

// ---------- Pure Bottom Action Bar Geometry & Painter (headlessly unit-testable) ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FooterPrompt<'a> {
    pub glyph: SteamGlyph,
    pub label: &'a str,
    pub align_left: bool,
    pub flashed: bool,
    pub hint_index: usize,
}

fn footer_safe_inset(width: f32, s: f32, home: bool) -> f32 {
    // Use page-relative safe edges, with a minimum measured in logical units.
    let inset = if home {
        width * 0.026
    } else {
        width * (SpMetrics::PAGE_GUTTER_VW * 0.5) + 4.0 * s
    };
    inset.clamp(8.0 * s, (width * 0.08).max(8.0 * s))
}

fn paint_home_footer_wash(p: &Painter, rect: Rect) {
    let mut mesh = egui::Mesh::default();
    let edge = Color32::TRANSPARENT;
    let top = Color32::from_rgba_unmultiplied(44, 60, 69, 136);
    let bottom = Color32::from_rgba_unmultiplied(60, 79, 89, 162);
    let x = rect.center().x;
    mesh.colored_vertex(rect.left_top(), edge);
    mesh.colored_vertex(pos2(x, rect.top()), top);
    mesh.colored_vertex(rect.right_top(), edge);
    mesh.colored_vertex(rect.left_bottom(), edge);
    mesh.colored_vertex(pos2(x, rect.bottom()), bottom);
    mesh.colored_vertex(rect.right_bottom(), edge);
    mesh.add_triangle(0, 1, 4);
    mesh.add_triangle(0, 4, 3);
    mesh.add_triangle(1, 2, 5);
    mesh.add_triangle(1, 5, 4);
    p.add(mesh);
}

fn paint_odin_home_footer_wash(p: &Painter, bar: Rect) -> Rect {
    // Only the paint band bleeds above the existing layout. Input and space
    // reservations still begin at the original 40-point footer boundary.
    let paint_band = Rect::from_min_max(
        bar.left_top() - vec2(0.0, bar.height() * 0.28),
        bar.right_bottom(),
    );
    let mut mesh = egui::Mesh::default();
    for (fraction, top, bottom) in [
        (0.0, [15, 22, 29], [17, 25, 31]),
        (0.35, [30, 38, 45], [37, 47, 55]),
        (0.66, [41, 55, 62], [53, 71, 79]),
        (1.0, [16, 24, 30], [18, 29, 35]),
    ] {
        let x = paint_band.left() + paint_band.width() * fraction;
        mesh.colored_vertex(pos2(x, paint_band.top()), Color32::from_rgb(top[0], top[1], top[2]));
        mesh.colored_vertex(pos2(x, paint_band.bottom()), Color32::from_rgb(bottom[0], bottom[1], bottom[2]));
    }
    for i in [0, 2, 4] {
        mesh.add_triangle(i, i + 2, i + 1);
        mesh.add_triangle(i + 2, i + 3, i + 1);
    }
    p.add(mesh);
    paint_band
}

/// Pure painter for the `40px` SteamOS `.BasicFooter` / `.QuickAccessFooter`:
/// translucent `rgba(0,0,0,0.5)` (or `#000000` when `opaque`) + `sp_gradient_divider` top hairline,
/// left prompts (`STEAM Menu`) and right contextual prompts rendered exclusively via
/// `glyphs::paint_prompt_item`. Returns `(hint_index, visual_rect)` pairs for pointer click mapping.
pub(crate) fn paint_footer_chrome(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
) -> Vec<(usize, Rect)> {
    paint_footer_chrome_for_home(p, bar_rect, prompts, family, scale, opaque, false, None)
}

#[allow(clippy::too_many_arguments)]
fn paint_footer_chrome_for_home(
    p: &Painter,
    bar_rect: Rect,
    prompts: &[FooterPrompt<'_>],
    family: GlyphFamily,
    scale: f32,
    opaque: bool,
    home: bool,
    odin: Option<PageChrome>,
) -> Vec<(usize, Rect)> {
    if !primitives::rect_is_finite(bar_rect) {
        return Vec::new();
    }
    let s = primitives::sanitize_scale(scale);

    // 1. Backdrop (`#000000` when opaque, `rgba(0,0,0,0.5)` translucent otherwise).
    let fill = if opaque {
        SpPalette::FOOTER_QAM_BG
    } else {
        SpPalette::BAR_TRANSLUCENT_BG
    };
    let odin_home = home && !opaque && odin == Some(PageChrome::Home);
    let paint_band = if odin_home {
        paint_odin_home_footer_wash(p, bar_rect)
    } else {
        p.rect_filled(bar_rect, CornerRadius::ZERO, fill);
        bar_rect
    };
    if home && !opaque {
        if !odin_home {
            paint_home_footer_wash(p, bar_rect);
        }
    } else if odin.is_some() {
        // The recorded uncovered Library/Detail/Settings bars are charcoal,
        // not the flat black used by a modal. Keep the scene's own frame
        // below and preserve the original Home wash exactly.
        let (top, bottom) = if odin == Some(PageChrome::Settings) {
            (Color32::from_rgb(25, 27, 31), Color32::from_rgb(20, 22, 25))
        } else {
            (Color32::from_rgba_unmultiplied(37, 40, 42, 192),
             Color32::from_rgba_unmultiplied(31, 34, 36, 192))
        };
        w::gradient(p, bar_rect, top, bottom, false);
    }

    // 2. Top 1px center-peaked gradient hairline (`rgba(255,255,255,0.05)` peak).
    let hairline_rect = Rect::from_min_max(
        paint_band.min,
        pos2(paint_band.right(), (paint_band.top() + 1.0).min(paint_band.bottom())),
    );
    primitives::sp_gradient_divider(p, hairline_rect, SpPalette::FOOTER_TOP_HAIRLINE);

    // 3. Safe horizontal padding (`padding: 0 calc(12px + 1.4vw - 8px)`).
    let pad_x = footer_safe_inset(bar_rect.width(), s, odin.is_some() || (home && !opaque));
    let inner = Rect::from_min_max(
        pos2(bar_rect.left() + pad_x, bar_rect.top()),
        pos2(bar_rect.right() - pad_x, bar_rect.bottom()),
    );
    if !inner.is_positive() {
        return Vec::new();
    }

    let min_target = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    let s = odin.map_or(s, |_| s.min(bar_rect.height()/30.0));
    let cy = bar_rect.center().y;
    let item_gap = if odin.is_some() { 16.0 * s } else { 12.0 * s };
    let item_inset = if odin.is_some() { 1.35 } else { 8.0 };
    let flash_radius = primitives::corner_radius(SpMetrics::RADIUS_MD * s);
    let clipped = p.with_clip_rect(inner);
    let mut hit_rects = Vec::with_capacity(prompts.len());

    // 4. Left-aligned prompts (e.g. `[STEAM] MENU`).
    let style_for = |item: &FooterPrompt<'_>| {
        if item.flashed {
            GlyphStyle::PressedFlash
        } else if odin.is_some() {
            GlyphStyle::OdinFooterLight
        } else {
            GlyphStyle::FooterLight
        }
    };
    let glyph_for = |item: &FooterPrompt<'_>| {
        match (odin, family, item.glyph) {
            (Some(_), GlyphFamily::Xbox, SteamGlyph::Steam) => SteamGlyph::XboxGuide,
            (Some(PageChrome::Home), GlyphFamily::Xbox, SteamGlyph::Menu) if odin_home =>
                SteamGlyph::XboxStart,
            _ => item.glyph,
        }
    };

    let ordered: Vec<_> = prompts.iter().filter(|i| i.align_left)
        .chain(prompts.iter().filter(|i| !i.align_left)).collect();
    let left_count = ordered.iter().filter(|i| i.align_left).count();
    let measures: Vec<_> = ordered.iter().map(|i| {
        let width = |label: &str| glyphs::measure_prompt_item_inset(
            p, glyph_for(i), label, family, s, item_inset);
        (width(""), width(i.label))
    }).collect();
    let slots = footer_flow::legend(inner.width(), item_gap, &measures, left_count, min_target);
    for ((item, (min, natural)), (a,b)) in ordered.into_iter().zip(measures).zip(slots) {
        let slot = Rect::from_min_max(pos2(inner.left()+a,bar_rect.top()),
            pos2(inner.left()+b,bar_rect.bottom()));
        if !slot.is_positive() { continue; }
        let cell = clipped.with_clip_rect(clipped.clip_rect().intersect(slot));
        let style = style_for(item);
        let glyph = glyph_for(item);
        let visual = if natural <= slot.width()+0.01 {
            glyphs::paint_prompt_item_inset(&cell,pos2(slot.left(),cy),glyph,item.label,family,style,s,item_inset)
        } else {
            if item.flashed { cell.rect_filled(slot, flash_radius, SpPalette::SURFACE_TRANSLUCENT_15); }
            let glyph_height = (SpMetrics::FOOTER_GLYPH_HEIGHT*s).min(slot.height());
            let width = glyphs::measure_glyph(&cell,glyph,family,glyph_height,s);
            let fit = (slot.width()/min.max(1.0)).min(1.0);
            let gr = Rect::from_min_size(pos2(slot.left()+item_inset*s*fit,cy-glyph_height*fit*0.5),
                vec2(width*fit,glyph_height*fit));
            glyphs::paint_glyph(&cell,gr,glyph,family,style,s);
            let caption = Rect::from_min_max(
                pos2(gr.right() + 8.0 * s, slot.top()),
                pos2(slot.right() - item_inset * s, slot.bottom()),
            );
            paint_cell_label(&cell, caption, &item.label.to_uppercase(),
                w::font_bold(SpTypography::FOOTER_LABEL * s), SpPalette::HIGH_EMPHASIS);
            slot
        };
        let visual = visual.intersect(slot);
        // The caption and glyph may occupy less than the reserved touch cell.
        hit_rects.push((item.hint_index, Rect::from_min_max(
            pos2(slot.left(), visual.top()), pos2(slot.right(), visual.bottom()),
        )));
    }

    hit_rects
}

// Logical keyboard/legend geometry. Measure content first; place it against
// the actual safe edges. A viewport's pixel resolution never selects a route.
pub(in crate::bigpicture) mod footer_flow {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Key {
        Menu,
        Filter,
        Sort,
        Options,
        Select,
        Back,
    }
    pub(super) fn unit(w: f32, h: f32, target: f32) -> Option<f32> {
        if ![w, h, target].into_iter().all(|v| v.is_finite() && v > 0.0)
            || w < 3.0 * target
            || h < target
        {
            return None;
        }
        Some(h / (target + 20.0))
    }
    pub(super) type Slot = (Key, f32, f32, f32, f32);
    pub(super) fn fitted_slots(
        lib: bool,
        opt: bool,
        w: f32,
        mut measure: impl FnMut(Key) -> (f32, f32),
    ) -> Option<Vec<Slot>> {
        use Key::*;
        if !w.is_finite() || w <= 0.0 {
            return None;
        }
        let inset = (w * 0.026).clamp(8.0, 52.0);
        let gap = 12.0;
        let mut keys = vec![Menu];
        if lib {
            keys.extend([Filter, Sort]);
        }
        if opt {
            keys.push(Options);
        }
        keys.extend([Select, Back]);
        let mut slots = Vec::with_capacity(keys.len());
        let mut trailing = w - inset;
        for key in keys.into_iter().rev() {
            let (cap_text, label) = measure(key);
            if ![cap_text, label]
                .into_iter()
                .all(|x| x.is_finite() && x >= 0.0)
            {
                return None;
            }
            let cap = (cap_text + 18.0).max(42.0);
            let span = cap + gap + label + 2.0;
            let x = if key == Menu { inset } else { trailing - span };
            if x < inset || x + span > trailing + 0.001 {
                return None;
            }
            slots.push((key, x, cap, x + cap + gap, x + span));
            trailing = x - gap;
        }
        slots.reverse();
        Some(slots)
    }

    /// Reserve separate touch cells first, then give any excess to glyphs
    /// and captions in that order. When the room cannot hold even the touch
    /// cells, share it among actions rather than dropping an action.
    pub(in crate::bigpicture) fn legend(
        w: f32,
        gap: f32,
        measures: &[(f32, f32)],
        left: usize,
        target: f32,
    ) -> Vec<(f32, f32)> {
        let n = measures.len();
        if n == 0 || !w.is_finite() || w <= 0.0 {
            return vec![];
        }
        let target = target.max(0.0).min(w / n as f32);
        let touch = target * n as f32;
        let gaps = n.saturating_sub(1) as f32;
        let gap = gap.max(0.0).min(w / (3.0 * n as f32))
            .min((w - touch).max(0.0) / gaps.max(1.0));
        let room = (w - touch - gap * gaps).max(0.0);
        let glyph = |min: f32| (min - target).max(0.0);
        let caption = |min: f32, natural: f32| (natural - min.max(target)).max(0.0);
        let glyph_sum = measures.iter().map(|m| glyph(m.0)).sum::<f32>();
        let extra = measures.iter().map(|m| caption(m.0, m.1)).sum::<f32>();
        let glyph_ratio = (room / glyph_sum.max(f32::EPSILON)).min(1.0);
        let text_ratio = ((room - glyph_sum).max(0.0) / extra.max(f32::EPSILON)).min(1.0);
        let widths: Vec<f32> = measures
            .iter()
            .map(|&(min, natural)| target + glyph(min) * glyph_ratio + caption(min, natural) * text_ratio)
            .collect();
        let left = left.min(n);
        let rw = widths[left..].iter().sum::<f32>() + gap * n.saturating_sub(left + 1) as f32;
        let mut x = 0.0_f32;
        widths
            .into_iter()
            .enumerate()
            .map(|(i, width)| {
                if i == left {
                    x = (w - rw).max(x);
                }
                let start = x.min(w);
                let end = (x + width).min(w);
                x = end + gap;
                (start, end)
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn live_edges_follow_logical_room_and_actual_text_not_reference_offsets() {
            for (physical, dpi) in [(1280.0, 1.0), (1280.0, 1.5), (1920.0, 1.5), (1717.0, 1.25)] {
                let w = physical / dpi;
                for lib in [false, true] {
                    for opt in [false, true] {
                        let r = fitted_slots(lib, opt, w, |_| (26.0, 45.0)).unwrap();
                        assert_eq!(r.iter().any(|v| v.0 == Key::Options), opt);
                        assert_eq!(r.iter().any(|v| v.0 == Key::Filter), lib);
                        assert!(r.windows(2).all(|a| a[0].4 < a[1].1));
                        assert!(r.iter().all(|s| s.1 >= 0.0
                            && s.1 + s.2 < s.3
                            && s.3 + 45.0 <= s.4
                            && s.4 <= w));
                    }
                }
            }
            assert!(fitted_slots(true, true, 400.0, |_| (90.0, 400.0)).is_none());
            assert_eq!(unit(f32::NAN, 64.0, 44.0), None);
        }
        #[test]
        fn every_localized_hint_keeps_its_own_target_on_overflow() {
            let m = [
                (32.0, 80.0),
                (48.0, 400.0),
                (55.0, 620.0),
                (21.0, 84.0),
                (32.0, 206.0),
            ];
            for w in [90.0, 300.0, 853.0, 1280.0, 2000.0] {
                for left in 0..=m.len() {
                    let r = legend(w, 16.0, &m, left, 44.0);
                    assert_eq!(r.len(), m.len());
                    assert!(r.windows(2).all(|a| a[0].1 <= a[1].0));
                    assert!(r.iter().all(|&(a, b)| a >= 0.0 && a < b && b <= w));
                    assert!(r.iter().all(|&(a, b)| b - a >= 44.0_f32.min(w / m.len() as f32) - 0.01));
                    if w > 1600.0 {
                        for (&(a, b), m) in r.iter().zip(m) {
                            assert!((b - a - m.1).abs() < 0.01);
                        }
                    }
                }
            }
        }
    }
}

/// Logical layout gate shared by the semantic footer and its keyboard-only F9 menu.
/// Compute a readable logical unit; actual translated labels are measured before painting.
pub(in crate::bigpicture) fn gap6_keyboard_unit(bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, keyboard: bool) -> Option<f32> {
    let eligible = keyboard && !bp.in_game() && bp.is_steam_skin()
        && !bp.launch_dialog && bp.menu.as_ref().is_none_or(|m| m.gap6_main_root()) && bp.quick_access.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open() && !bp.osk_open()
        && bp.shortcut_picker.is_none() && ui.is_enabled()
        && !bp.settings.ensure_accessibility_loaded().high_contrast;
    if !eligible || !primitives::rect_is_finite(screen) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    // Use the adaptive legend when the fixed keyboard hints have no room.
    footer_flow::unit(screen.width(), footer_height(screen, scale), paint::MIN_HIT_TARGET_PX)
}

fn draw_gap6_keyboard_footer(bp: &mut BigPicture, ui: &mut Ui, f: &Frame<'_>, screen: Rect,
    page: &Page) -> bool {
    use footer_flow::Key;
    // Overlay owners still receive A/B/Guide from their existing input paths;
    // they must never reveal the covered grid's options or sort action.
    let sort = matches!(page, Page::Tab(Tab::Library))
        && bp.library_filter_drawer.as_ref().is_some_and(|d| d.is_sort_menu());
    let overlay = if let Some(gear) = &bp.game_gear_menu {
        if !gear.gap6_legend { return false; }
        true
    } else { bp.menu.is_some() || sort };
    let home = matches!(page, Page::Tab(Tab::Home));
    let library = matches!(page, Page::Tab(Tab::Library));
    if !(home || library || matches!(page, Page::Game(_))) { return false; }
    let keyboard = bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints);
    let profile = if sort {
        // Only a genuine keyboard edge/explicit keyboard preference gets keycaps;
        // the controller legend and other modals/OSK stay on their normal paths.
        if !keyboard || !ui.is_enabled() { return false; }
        super::library::w201_sort_chrome_unit(ui, screen, f.s)
    } else { gap6_keyboard_unit(bp, ui, screen, f.s, keyboard) };
    let Some(u) = profile else { return false; };
    let bar_h = footer_height(screen, f.s);
    let mut card = None;
    let options = if overlay { false } else if home {
        match bp.steam_home_navigation.footer(&bp.focus) {
            HomeFooter::Carousel { options } => options,
            HomeFooter::LowerTabs => return false,
        }
    } else if library {
        if bp.library_search_open || bp.steam_library_tab != super::library::LibraryTab::AllGames { return false; }
        let Some(painted) = super::library::gap6_footer_card(ui, bp.focus.current) else { return false; };
        card = painted;
        card.is_some()
    } else { true };
    let bar = Rect::from_min_max(pos2(screen.left(),screen.bottom()-bar_h), screen.max);
    let p = ui.painter().with_clip_rect(bar);
    let command = |key| match key {
            Key::Menu => ("Home", t!("Menu"), Some(Press::Guide)),
            Key::Filter => ("F3", t!("Filters"), Some(Press::X)),
            Key::Sort => ("F4", t!("Sort by"), Some(Press::Start)),
            Key::Options => ("F9", t!("Options"), (!library).then_some(Press::Start)),
            Key::Select => ("Enter", t!("Select"), Some(Press::A)),
            Key::Back => ("Esc", t!("Back"), Some(Press::B)),
        };
    let Some(slots) = footer_flow::fitted_slots(library && !overlay, options, bar.width() / u, |key| {
        let (cap,label,_) = command(key);
        let width = |v: &str| p.layout_no_wrap(v.to_owned(), w::font(29.0 * u), Color32::WHITE).size().x / u;
        (width(cap),width(label))
    }) else { return false; };
    let odin = Some(if home { PageChrome::Home } else if library { PageChrome::Library } else { PageChrome::Detail });
    if sort {
        // Measured bottom strip is near-neutral charcoal, not solid black.
        p.rect_filled(bar, CornerRadius::ZERO, Color32::from_gray(6));
    } else {
        paint_footer_chrome_for_home(&p, bar, &[], GlyphFamily::Keyboard, f.s, overlay, home && !overlay, if overlay { None } else { odin });
    }
    let cy = bar.center().y;
    let x = |v| screen.left() + v * u;
    let last = bp.flash.filter(|(_, at)| (0.0..0.3).contains(&(f.now - at))).map(|(press,_)| press);
    for (key,l,kw,tx,r) in slots {
        let (cap,label,press) = command(key);
        let key_rect = Rect::from_min_size(pos2(x(l),cy-22.5*u), vec2(kw*u,45.0*u));
        let hit = Rect::from_min_max(pos2(x(l),bar.top()),pos2(x(r),bar.bottom()));
        let resp = ui.interact(hit, Id::unique(("w195-gap6-footer",cap)), Sense::click());
        let active = resp.is_pointer_button_down_on() || (press.is_some() && last==press);
        let ink = Color32::from_rgb(35,38,46);
        p.rect_filled(key_rect, primitives::corner_radius(5.0*u),
            if active { Color32::from_rgb(180,210,237) } else { Color32::WHITE });
        p.text(key_rect.center(), Align2::CENTER_CENTER, cap, w::font(29.0*u), ink);
        p.with_clip_rect(hit).text(pos2(x(tx),cy), Align2::LEFT_CENTER, label,
            w::font(29.0*u), Color32::WHITE);
        if resp.clicked() {
            if let Some(press) = press { bp.pointer_hint = Some(press); }
            else if let Some(id) = card { bp.open_game_gear_menu(id, f.now); }
            ui.ctx().request_repaint();
        }
    }
    true
}

/// Stateful Bottom Action Bar entry point called from `BigPicture::hint_bar()` when `self.is_steam_skin()`.
/// Builds contextual prompts per screen (ignoring Aurora raw text `left` strings so 0 keyboard strings leak).
pub(crate) fn draw_footer_bar(bp: &mut BigPicture, ui: &mut Ui, f: &Frame<'_>, screen: Rect) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let drawer_open =
        bp.menu.is_some() || bp.quick_access.is_some() || bp.library_filter_drawer.is_some();
    let conflict_open = bp.cloud_conflict.is_open();
    let activate_open = bp.activate_product.is_open();
    let pin_open = bp.pin_modal_open();
    let gear_open = bp.game_gear_menu.is_some();
    let modal_open = conflict_open || activate_open || pin_open || gear_open;
    let osk_open = bp.osk_open();

    let back = if conflict_open || pin_open {
        t!("Cancel")
    } else if activate_open {
        if bp.activate_product.is_activated() {
            t!("Close")
        } else {
            t!("Cancel")
        }
    } else if let Some(gear) = &bp.game_gear_menu {
        if gear.view == super::game_menus::GearMenuView::Root {
            t!("Close")
        } else {
            t!("Back")
        }
    } else if bp.library_filter_drawer.as_ref().is_some_and(|drawer| drawer.is_sort_menu()) {
        t!("Cancel")
    } else if let Some(menu) = &bp.menu {
        menu.back_label()
    } else if drawer_open || osk_open {
        t!("Close")
    } else {
        t!("Back")
    };

    let page = bp.page();
    if draw_gap6_keyboard_footer(bp, ui, f, screen, &page) { return; }
    let hints = steam_page_footer_prompts(
        &page,
        drawer_open,
        modal_open,
        bp.shortcut_picker.is_some(),
        (screens::x_hint(bp), screens::y_hint(bp)),
        back,
        bp.is_steam_home_page().then(|| bp.steam_home_navigation.footer(&bp.focus)),
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut hints = hints;

    if !drawer_open && !modal_open {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(select_idx) = hints.iter().position(|(p, _)| *p == Press::A) {
            if matches!(page, Page::Broadcasts(_, Some(_))) {
                hints[select_idx].1 = t!("Play / pause").into();
                hints.insert(select_idx, (Press::X, t!("Mute / unmute").into()));
            } else if let Some(Page::CommunityNews(
                _,
                screens::community_news::View::Article {
                    alternate,
                    revealed,
                    ..
                },
            )) = bp.stack.last()
            {
                if alternate.is_some() {
                    hints[select_idx].1 = if *revealed {
                        t!("Hide spoilers")
                    } else {
                        t!("Show spoilers")
                    }
                    .into();
                } else {
                    hints.remove(select_idx);
                }
            } else if matches!(
                bp.stack.last(),
                Some(
                    Page::Broadcasts(_, None)
                        | Page::CommunityNews(_, screens::community_news::View::Headlines(_))
                )
            ) && f.app.state.online()
            {
                hints.insert(select_idx, (Press::Y, t!("Refresh").into()));
            }
        }
    }

    draw_footer_items(bp, ui, f.s, screen, pad_mode, f.now, &hints);
}

/// Stateful entry point called from `BigPicture::draw_hint_bar_items()` when `self.is_steam_skin()`
/// (covers `login.rs:578` and any explicit hint slice caller).
pub(crate) fn draw_footer_items(
    bp: &mut BigPicture,
    ui: &mut Ui,
    s: f32,
    screen: Rect,
    pad_mode: bool,
    now: f64,
    hints: &[(Press, String)],
) {
    let bar_h = footer_height(screen, s);
    let bar_rect = Rect::from_min_max(pos2(screen.left(), screen.bottom() - bar_h), screen.max);
    let family = bp.active_glyph_family(pad_mode);
    let page = bp.page();
    let keyboard_delete = matches!(page, Page::Search | Page::Chat(_))
        || (page.library_field() && bp.library_search_open)
        || bp.profile.active_text_mut(&page).is_some();
    let flash_press = bp
        .flash
        .filter(|(_, at)| (0.0..0.3).contains(&(now - at)))
        .map(|(press, _)| press);
    let has_guide = hints.iter().any(|(p, _)| *p == Press::Guide);

    let prompts: Vec<FooterPrompt<'_>> = hints
        .iter()
        .enumerate()
        .map(|(idx, (press, label))| {
            let glyph = if !pad_mode && *press == Press::X && keyboard_delete {
                SteamGlyph::KeyCap("Backspace")
            } else {
                SteamGlyph::from_press(*press, family)
            };
            let align_left =
                matches!(press, Press::Guide) || (*press == Press::Start && !has_guide);
            FooterPrompt {
                glyph,
                label: label.as_str(),
                align_left,
                flashed: flash_press == Some(*press),
                hint_index: idx,
            }
        })
        .collect();

    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let opaque = is_chrome_opaque(&bp.page(), drawer_open, modal_open, high_contrast);

    let odin = PageChrome::for_page(
        &page, steam_skin,
        drawer_open || modal_open || bp.osk_open() || high_contrast || bp.in_game()
            || bp.shortcut_picker.is_some() || super::super::settings::settings_dropdown_visible(bp),
        screen, ui.ctx().pixels_per_point(),
    );
    let p = ui.painter().with_clip_rect(screen);
    let home = use_home_chrome(bp, high_contrast);
    let hit_rects = if home || odin.is_some() {
        paint_footer_chrome_for_home(&p, bar_rect, &prompts, family, s, opaque, home, odin)
    } else {
        paint_footer_chrome(&p, bar_rect, &prompts, family, s, opaque)
    };

    let min_target = (44.0 * s).max(paint::MIN_HIT_TARGET_PX);
    for (i, &(hint_index, item_rect)) in hit_rects.iter().enumerate() {
        let Some((press, label)) = hints.get(hint_index) else {
            continue;
        };
        let hit = Rect::from_center_size(
            item_rect.center(),
            vec2(item_rect.width().max(min_target), item_rect.height().max(min_target)),
        )
        .intersect(bar_rect);
        // The paint slots are ordered left-to-right; expanded touch targets
        // share the gap but never steal a neighbouring action on narrow bars.
        let left = i.checked_sub(1).map_or(bar_rect.left(), |j|
            (hit_rects[j].1.right() + item_rect.left()) * 0.5);
        let right = hit_rects.get(i + 1).map_or(bar_rect.right(), |(_, next)|
            (item_rect.right() + next.left()) * 0.5);
        let hit = hit.intersect(Rect::from_min_max(pos2(left, bar_rect.top()), pos2(right, bar_rect.bottom())));
        if !hit.is_positive() { continue; }
        let resp = ui.interact(
            hit,
            Id::unique(("bp-steam-footer", hint_index, label)),
            Sense::click(),
        );
        if resp.clicked() {
            bp.pointer_hint = Some(if bp.in_game() && *press == Press::Guide {
                Press::Start
            } else {
                *press
            });
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scrolled_detail_frost_draws_only_the_intersected_hero_with_cover_uvs() {
        let ctx = egui::Context::default();
        let bar = Rect::from_min_max(pos2(80.0, 0.0), pos2(880.0, 40.0));
        let hero = Rect::from_min_max(pos2(80.0, -100.0), pos2(880.0, 300.0));
        let mut texture_id = None;
        let mut keep_texture = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let handle = ui.ctx().load_texture(
                "offline-detail-hero-fixture",
                egui::ColorImage::filled([4, 3], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            let texture = egui::load::SizedTexture { id: handle.id(), size: vec2(4.0, 3.0) };
            texture_id = Some(handle.id());
            keep_texture = Some(handle);
            assert!(detail_blur_shape(texture, hero, bar, 0.0).is_none());
            assert!(detail_blur_shape(texture, hero.translate(vec2(0.0, -320.0)), bar, 1.0).is_none());
            ui.painter().add(detail_blur_shape(texture, hero, bar, 0.5).expect("blur mesh"));
        });
        out.textures_delta.clear();
        let mesh = out.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Mesh(mesh) if Some(mesh.texture_id) == texture_id => Some(mesh),
            _ => None,
        }).expect("header painter did not emit a textured mesh");
        assert_eq!(mesh.vertices.len(), 4);
        for v in &mesh.vertices {
            assert!(bar.contains(v.pos));
            assert!((v.uv.x - (v.pos.x - 80.0) / 800.0).abs() < 1e-4);
            assert!((v.uv.y - (v.pos.y + 200.0) / 600.0).abs() < 1e-4);
            assert!(v.color.a() < 255);
        }
        assert!(keep_texture.is_some());
    }

    use super::*;

    fn collect_shapes<'a>(clipped: &'a [egui::epaint::ClippedShape]) -> Vec<&'a egui::Shape> {
        fn push_shape<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            match shape {
                egui::Shape::Vec(v) => {
                    for child in v {
                        push_shape(child, out);
                    }
                }
                other => out.push(other),
            }
        }
        let mut out = Vec::new();
        for c in clipped {
            push_shape(&c.shape, &mut out);
        }
        out
    }

    fn overlap_area(a: Rect, b: Rect) -> f32 {
        let inter = a.intersect(b);
        if inter.is_positive() {
            inter.width() * inter.height()
        } else {
            0.0
        }
    }

    #[test]
    fn measured_power_leaves_search_and_other_status_cells_intact() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            for (width, density) in [(1280.0, 1.0), (1920.0, 1.5), (960.0, 1.5)] {
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(width / density, 720.0));
                let native = matches!(skin, ActiveSkin::SteamGameMode);
                let route = PageChrome::for_page(&Page::Tab(Tab::Home), native, false, screen, density);
                let bar = compute_top_bar_layout(screen, 1.0, true, true, true, true, route);
                let extra = route.and_then(|_| split_status_readout(bar.search_rect, 46.0, bar.status_unit));
                assert_eq!(extra.is_some(), native);
                if let Some((search, watts)) = extra {
                    assert!(search.right() < watts.left());
                    assert!(watts.right() < bar.download_rect.unwrap().left());
                }
            }
        }
        for scale in [0.75, 1.0, 1.5, 2.0] {
            for w in [40.0, 180.0, 360.0, 1280.0] {
                let r = Rect::from_min_size(pos2(9.0, 6.0), vec2(w, 32.0 * scale));
                let split = split_status_readout(r, 60.0 * scale, scale);
                if let Some((search, watts)) = split {
                    assert!(r.contains_rect(search) && r.contains_rect(watts));
                    assert!(search.width() >= 44.0 * scale && search.right() < watts.left());
                } else { assert!(w < 113.0 * scale); }
            }
        }
    }

    fn sample_top_state() -> TopBarState<'static> {
        TopBarState {
            bg_opacity: 1.0,
            opaque: false,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "Search games",
            download_summary: Some((0.42, "42%")),
            download_focused: false,
            unread_notifications: 3,
            bell_focused: false,
            is_recording: true,
            bluetooth_active: true,
            wifi_strength: Some(4),
            battery_percent: Some(85),
            battery_charging: false,
            clock_text: "14:30",
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        }
    }




    #[test]
    fn w20_home_chrome_selects_real_room() {
        let page = Page::Tab(Tab::Home);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(768.0, 432.0));
        assert_eq!(PageChrome::for_page(&page, true, false, screen, 2.5), Some(PageChrome::Home));
        for scale in [0.0, f32::NAN, f32::INFINITY] {
            assert_eq!(PageChrome::for_page(&page, true, false, screen, scale), None);
        }
        assert_eq!(PageChrome::for_page(&page, true, true, screen, 2.5), None);
        assert_eq!(PageChrome::for_page(&page, false, false, screen, 2.5), None);
        assert_eq!(PageChrome::for_page(&Page::Tab(Tab::Library), true, false, screen, 2.5), Some(PageChrome::Library));
    }


    #[test]
    fn w26_detail_chrome_paints_only_measured_wifi_and_reuses_native_bell() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(99), true), Some(0));
        assert_eq!(measured_wifi_strength(Some(42), false), Some(2));
        assert!(solid_native_status_bell(Some(PageChrome::Detail), false));
        assert!(solid_native_status_bell(Some(PageChrome::Home), false));
        assert!(!solid_native_status_bell(Some(PageChrome::Detail), true));
        assert!(!solid_native_status_bell(Some(PageChrome::Library), false));

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bell = Rect::from_min_size(pos2(1395.0, 10.0), vec2(76.0, 52.0));
        let wifi = Rect::from_min_size(pos2(1512.0, 10.0), vec2(72.0, 52.0));
        for (i, (odin, covered, value, expected_arc, slash)) in [
            (Some(PageChrome::Detail), false, None, true, false),
            (Some(PageChrome::Detail), false, Some(2), true, false),
            (None, true, None, false, false),
            (None, true, Some(0), false, true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + i as f64),
                ..Default::default() }, |ui| {
                paint_bell_cell(ui.painter(), bell, 1, false, 1.8, solid_native_status_bell(odin, covered));
                paint_status_wifi(ui.painter(), wifi, value, odin.is_some(), 1.8);
            });
            out.textures_delta.clear();
            // Foreground geometry only: do not claim a screenshot-pass with
            // modeled telemetry or satisfy it with a red/white fabricated icon.
            let solid = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS && path.points.iter().all(|p| bell.contains(*p))));
            assert_eq!(solid, odin == Some(PageChrome::Detail) && !covered);
            let has_arcs = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Path(path)
                if !path.closed && path.points.len() == 9 && path.points.iter().all(|p| wifi.contains(*p))));
            assert_eq!(has_arcs, expected_arc);
            let has_slash = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::LineSegment { points, stroke }
                if stroke.color == SpPalette::DESTRUCTIVE_RED && points.iter().all(|p| wifi.contains(*p))));
            assert_eq!(has_slash, slash);
        }
    }

    #[test]
    fn w22_odin_detail_and_properties_use_real_accessibility_without_unmasking_overlays() {
        // The inherited flag is true even when only FPS ink is configured.
        let inherited = true;
        for page in [Page::Game(440), Page::GameManage(440)] {
            let normal = launcher_detail_interface_contrast(&page, true, false, || false)
                .unwrap_or(inherited);
            let accessibility = launcher_detail_interface_contrast(&page, true, false, || true)
                .unwrap_or(inherited);
            assert!(!normal);
            assert!(accessibility);
            if matches!(page, Page::Game(_)) {
                assert!(!is_chrome_opaque(&page, false, false, normal));
                assert!(is_chrome_opaque(&page, false, false, accessibility));
                assert!(is_chrome_opaque(&page, true, false, normal));
                assert!(is_chrome_opaque(&page, false, true, normal));
            } else {
                assert!(properties_header_owns_fill(&page, false, false, normal, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, false, accessibility, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, true, normal, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, false, normal, true, 0.0));
            }
            assert_eq!(
                launcher_detail_interface_contrast(&page, true, true, || panic!("covered")),
                None,
            );
            assert_eq!(
                launcher_detail_interface_contrast(&page, false, false, || panic!("non-Odin")),
                None,
            );
        }
        assert_eq!(
            launcher_detail_interface_contrast(&Page::Settings, true, false, || panic!("other route")),
            None,
        );
    }

    #[test]
    fn w20_home_uses_interface_contrast_not_fps_tint() {
        assert!(!home_chrome_high_contrast(true, true, || false), "FPS digits are not interface contrast");
        assert!(home_chrome_high_contrast(true, false, || true), "actual accessibility takes precedence");
        assert!(home_chrome_high_contrast(false, true, || panic!("other panels must not read it")));
    }

    #[test]
    fn w20_odin_home_header_wash_moves_ink_without_changing_reserved_band() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Home);
        let mut layout = compute_top_bar_layout(screen, 1.5, false, false, false, false, odin);
        assert_eq!(layout.bar_rect.height(), header_height(screen, 1.5));
        layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, true);
        assert_eq!(layout.search_rect.min, screen.min);
        assert!(layout.search_rect.right() < layout.bell_rect.left());
        assert!((layout.bell_rect.center().y - layout.bar_rect.center().y).abs() < 0.5);
        let mut state = sample_top_state();
        state.bg_opacity = 0.0;
        state.home_edge_search = true;
        state.wifi_strength = Some(2);
        state.battery_percent = None;
        state.clock_text = "07:58";
        for (focus, opaque, route) in [
            (false, false, odin), (true, false, odin), (false, true, None), (false, false, None),
        ] {
            state.search_focused = focus;
            state.opaque = opaque;
            state.unread_notifications = usize::from(focus);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, route),
            );
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
                if m.vertices.len() == 4 && m.vertices[0].pos == layout.bar_rect.left_top()
                    && m.vertices[2].color == Color32::TRANSPARENT)), route.is_some());
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == layout.search_rect && r.fill == SpPalette::FOCUS_BG)), focus);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Circle(circle)
                if circle.fill == SpPalette::BLUE_8 && layout.bell_rect.contains(circle.center))), focus);
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == state.clock_text)));
            assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text.ends_with('%'))));
        }
    }

    #[test]
    fn w20_home_wifi_does_not_substitute_steam_login_for_signal() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(71), false), Some(3));
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(100), true), Some(0));
        let ctx = egui::Context::default();
        let slot = Rect::from_min_size(pos2(30.0, 30.0), vec2(42.0, 42.0));
        for (signal, white_arcs, slash) in [(None, 0, false), (Some(0), 0, true), (Some(2), 1, false), (Some(4), 3, false)] {
            let mut out = ctx.run_ui(egui::RawInput::default(),
                |ui| paint_odin_wifi_icon(ui.painter(), slot, signal, 1.5));
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().filter(|shape| matches!(shape, egui::Shape::Path(path)
                if path.stroke.color == egui::epaint::ColorMode::Solid(SpPalette::HIGH_EMPHASIS))).count(), white_arcs);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
                if stroke.color == SpPalette::DESTRUCTIVE_RED)), slash);
        }
    }

    #[test]
    fn w20_odin_home_options_badge_does_not_turn_into_a_fictitious_back_action() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let page = Page::Tab(Tab::Home);
        let hints = steam_page_footer_prompts(
            &page, false, false, false, (None, None), t!("Back"),
            Some(HomeFooter::Carousel { options: true }),
        );
        assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(),
            [Press::Guide, Press::Start, Press::A, Press::QuickAccess]);
        for (family, odin, home, expected_arrow) in [
            (GlyphFamily::Xbox, Some(PageChrome::Home), true, true),
            (GlyphFamily::Xbox, None, true, false),
            (GlyphFamily::Keyboard, Some(PageChrome::Home), true, false),
            (GlyphFamily::Nintendo, Some(PageChrome::Home), true, false),
        ] {
            let prompts = hints.iter().enumerate().map(|(i, (press, label))| FooterPrompt {
                glyph: SteamGlyph::from_press(*press, family), label, align_left: *press == Press::Guide,
                flashed: false, hint_index: i,
            }).collect::<Vec<_>>();
            let mut hit_rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { hit_rects = paint_footer_chrome_for_home(
                    ui.painter(), bar, &prompts, family, 1.5, false, home, odin,
                ); },
            );
            out.textures_delta.clear();
            assert_eq!(hit_rects.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2, 3]);
            assert!(hit_rects.iter().all(|(_, r)| r.is_positive() && bar.contains_rect(*r)));
            let options = hit_rects[1].1;
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
                if path.closed && path.points.len() == 3
                    && path.fill == SpPalette::FOCUS_INK
                    && path.points.iter().all(|pt| options.contains(*pt)))), expected_arrow);
        }
    }

    #[test]
    fn odin_status_cluster_is_inset_without_moving_the_home_bands_or_hit_order() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let legacy = compute_top_bar_layout(screen, 1.5, false, false, false, true, None);
        let home = compute_top_bar_layout(
            screen, 1.5, false, false, false, true, Some(PageChrome::Home),
        );
        assert_eq!(home.bar_rect, legacy.bar_rect);
        assert_eq!(home.avatar_rect.width(), SpMetrics::AVATAR_SIZE * 1.5);
        assert_eq!(home.avatar_rect.width(), home.avatar_rect.height());
        assert!(home.clock_rect.right() <= home.avatar_rect.left());
        let search = home_search_area(home.bar_rect, home.search_rect, true);
        assert_eq!(search.min, screen.min);
        assert!(search.right() < home.bell_rect.left());

        for (size, base) in [(vec2(1920.0, 1080.0), 1.8), (vec2(960.0, 540.0), 2.6)] {
            let view = Rect::from_min_size(pos2(12.0, 20.0), size);
            for bits in 0u8..16 {
                let l = compute_top_bar_layout(
                    view, base, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0,
                    Some(PageChrome::Library),
                );
                let slots: Vec<_> = [
                    Some(l.search_rect), l.download_rect, Some(l.bell_rect), l.recording_rect,
                    l.bt_rect, Some(l.wifi_rect), l.battery_rect, Some(l.clock_rect),
                    Some(l.avatar_rect),
                ].into_iter().flatten().collect();
                assert!(slots.iter().all(|r| r.is_positive() && l.bar_rect.contains_rect(*r)), "{l:?}");
                assert!(slots.windows(2).all(|p| p[0].right() <= p[1].left()), "{l:?}");
            }
        }
    }

    #[test]
    fn odin_reference_chrome_does_not_opt_in_overlays_compact_or_other_platforms() {
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let library = Page::Tab(Tab::Library);
        assert_eq!(PageChrome::for_page(&library, true, false, wide, 1.0), Some(PageChrome::Library));
        assert_eq!(PageChrome::for_page(&library, true, true, wide, 1.0), None);
        assert_eq!(PageChrome::for_page(&library, false, false, wide, 1.0), None);
        assert_eq!(PageChrome::for_page(&library, true, false, compact, 1.0), Some(PageChrome::Library));
        assert_eq!(PageChrome::for_page(&Page::GameManage(1), true, false, wide, 1.0), None);
    }

    #[test]
    fn odin_top_library_draws_search_at_left_and_retains_actual_status_information() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Library);
        let layout = compute_top_bar_layout(screen, 1.8, false, false, false, true, odin);
        let mut state = sample_top_state();
        state.search_focused = false;
        state.search_placeholder = "Search games";
        state.page_title = None;
        state.clock_text = "07:58";
        state.battery_percent = Some(100);
        state.battery_charging = true;
        state.wifi_strength = Some(0);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.8, odin),
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        for expected in ["Search games", "07:58", "100%"] {
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == expected && !t.galley.elided)), "lost {expected}");
        }
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
            if stroke.color == SpPalette::DESTRUCTIVE_RED)), "disconnect indicator hidden");
    }

    #[test]
    fn odin_home_footer_centers_on_reference_and_keeps_action_indices_and_paint_band() {
        let ctx = egui::Context::default();
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), pos2(1920.0, 1080.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let family = GlyphFamily::Xbox;
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::Steam, label: "Menu",
                align_left: true, flashed: false, hint_index: 3 },
            FooterPrompt { glyph: SteamGlyph::FaceConfirm, label: "Select",
                align_left: false, flashed: false, hint_index: 7 },
            FooterPrompt { glyph: SteamGlyph::QuickAccess, label: "Quick Access",
                align_left: false, flashed: false, hint_index: 9 },
        ];
        let mut hits = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| { hits = paint_footer_chrome_for_home(
                ui.painter(), bar, &prompts, family, 1.5, false, true, Some(PageChrome::Home),
            ); },
        );
        out.textures_delta.clear();
        assert_eq!(hits.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [3, 7, 9]);
        assert!(hits.iter().all(|(_, r)| bar.contains_rect(*r)));
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(x)
            if x.fill == SpPalette::PLAY_GREEN && (x.rect.center().y - bar.center().y).abs() < 1.0)));
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
            if t.galley.job.text == "STEAM")));
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
            if m.vertices.len() == 8
                && (m.vertices[0].pos.y - 1003.2).abs() < 0.01
                && m.vertices[1].pos.y == bar.bottom()
                && m.vertices[5].color == Color32::from_rgb(53, 71, 79))));
    }

    #[test]
    fn dock_skin_routing_reserves_the_correct_footer_and_keeps_status_cells_separate() {
        use crate::bigpicture::{hint_bar_height, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let page = Page::Tab(Tab::Library);
        for skin in ActiveSkin::ALL {
            bp.skin.set_skin(skin);
            for (physical_w, physical_h, dpi) in [(1280.,720.,1.),(1280.,800.,1.),(1280.,720.,1.5),(1280.,800.,1.5),(1920.,1080.,1.5),(1920.,1080.,1.),(2560.,1440.,1.),(3840.,2160.,1.)] {
                let (w,h) = (physical_w/dpi,physical_h/dpi);
                let screen = Rect::from_min_size(pos2(11.,23.), vec2(w,h));
                for zoom in [1.,1.25,1.5,1.75,2.] {
                    let s = bp.launcher_page_scale(bp.compute_scale(&ctx, screen, zoom));
                    let (_, inset) = bp.toast_metrics(&ctx, screen, zoom);
                    let chrome = PageChrome::for_page(&page,bp.is_steam_skin(),false,screen,1.);
                    let footer = if skin.is_steam_game_mode() {
                        assert_eq!(chrome,Some(PageChrome::Library));
                        for page_chrome in [chrome,None] {
                            let g = compute_top_bar_layout(screen,s,true,true,true,true,page_chrome);
                            let cells = [g.search_rect,g.download_rect.unwrap(),g.bell_rect,g.recording_rect.unwrap(),
                                g.bt_rect.unwrap(),g.wifi_rect,g.battery_rect.unwrap(),g.clock_rect,g.avatar_rect];
                            assert!(cells.iter().all(|r| r.is_positive() && g.bar_rect.contains_rect(*r)));
                            assert!(cells.windows(2).all(|r| r[0].right() <= r[1].left() + 0.001));
                        }
                        footer_height(screen,s)
                    } else {
                        assert_eq!(chrome,None);
                        hint_bar_height(screen,s)
                    };
                    assert!((inset - footer - 14.0*s).abs() < 0.001 && inset < h);
                }
            }
        }
    }

    #[test]
    fn top_bar_is_40px_zero_aurora_tabs_square_32px_avatar_and_non_overlapping() {
        // Canonical focus IDs must all be distinct.
        let ids = [
            top_search_id(),
            top_download_id(),
            top_bell_id(),
            top_avatar_id(),
        ];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "top bar focus IDs must be distinct");
            }
        }

        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.5_f32),
            (Rect::from_min_size(pos2(32.0, 16.0), vec2(1920.0, 1080.0)), 1.5_f32),
        ];

        for (screen, scale) in cases {
            assert!((header_height(screen, scale) - 40.0 * scale).abs() < 1e-4);
            let layout = compute_top_bar_layout(screen, scale, true, true, true, true, None);
            assert!((layout.bar_rect.height() - 40.0 * scale).abs() < 1e-4);
            assert!(screen.contains_rect(layout.bar_rect));

            // Avatar is strictly square 32×32 * scale.
            assert!((layout.avatar_rect.width() - 32.0 * scale).abs() < 1e-4);
            assert!((layout.avatar_rect.height() - 32.0 * scale).abs() < 1e-4);

            // Strict L→R ordering and zero overlap across all 9 slots.
            let ordered: [(&str, Rect); 9] = [
                ("search", layout.search_rect),
                ("download", layout.download_rect.expect("download rect")),
                ("bell", layout.bell_rect),
                ("recording", layout.recording_rect.expect("recording rect")),
                ("bt", layout.bt_rect.expect("bt rect")),
                ("wifi", layout.wifi_rect),
                ("battery", layout.battery_rect.expect("battery rect")),
                ("clock", layout.clock_rect),
                ("avatar", layout.avatar_rect),
            ];
            for (name, r) in &ordered {
                assert!(r.is_positive(), "{name} must have positive area");
                assert!(layout.bar_rect.contains_rect(*r), "{name} must stay inside bar_rect");
            }
            for pair in ordered.windows(2) {
                let (na, ra) = pair[0];
                let (nb, rb) = pair[1];
                assert!(
                    ra.right() <= rb.left() + 1e-3,
                    "expected `{na}` (right={:.2}) strictly left of `{nb}` (left={:.2})",
                    ra.right(),
                    rb.left()
                );
                assert!(
                    overlap_area(ra, rb) <= 1e-4,
                    "`{na}` and `{nb}` must not overlap"
                );
            }
        }

        // Paint at 1280×800 @ 1.0x and inspect shapes.
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, true, true, true, true, None);
        let state = sample_top_state();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_top_bar_chrome(ui.painter(), &layout, &state, 1.0, None);
            },
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);

        // Square 32×32 avatar with CornerRadius::same(2), NEVER circular.
        let has_square_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == layout.avatar_rect && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_square_avatar, "avatar must paint as 32×32 square with 2px radius");
        let has_circular_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Circle(c) => {
                (c.center - layout.avatar_rect.center()).length() < 1.0 && c.radius >= 10.0
            }
            _ => false,
        });
        assert!(!has_circular_avatar, "avatar must NOT be circular");

        // Zero Aurora top nav tabs painted.
        let forbidden_tabs = [
            "Home",
            "Library",
            "Store",
            "Screenshots",
            "Downloads",
            "Friends",
            "主页",
            "库",
            "商店",
            "截图",
            "下载",
            "好友",
        ];
        for shape in &shapes {
            if let egui::Shape::Text(t) = shape {
                let txt = t.galley.job.text.trim();
                for forbidden in forbidden_tabs {
                    assert!(
                        !txt.eq_ignore_ascii_case(forbidden),
                        "Aurora nav tab `{forbidden}` must not appear in SteamOS top bar (found `{txt}`)"
                    );
                }
            }
        }
    }

    #[test]
    fn top_bar_scroll_fade_transparent_translucent_and_opaque() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, false, false, false, true, None);

        // 1. Hero top (bg_opacity = 0.0, opaque = false): emits NO backdrop rect.
        let mut state_hero = sample_top_state();
        state_hero.bg_opacity = 0.0;
        state_hero.opaque = false;
        let mut out_hero = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_hero, 1.0, None),
        );
        out_hero.textures_delta.clear();
        let hero_bg = collect_shapes(&out_hero.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => r.rect == layout.bar_rect,
            _ => false,
        });
        assert!(!hero_bg, "bg_opacity = 0.0 must emit no top bar backdrop rect");

        // 2. Mid-scroll (bg_opacity = 0.5, opaque = false): emits partial alpha translucent backdrop.
        let mut state_mid = sample_top_state();
        state_mid.bg_opacity = 0.5;
        state_mid.opaque = false;
        let mut out_mid = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_mid, 1.0, None),
        );
        out_mid.textures_delta.clear();
        let mid_fill = collect_shapes(&out_mid.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("mid-scroll top bar must paint partial-alpha backdrop rect");
        assert!(
            mid_fill.a() > 0 && mid_fill.a() < SpPalette::BAR_TRANSLUCENT_BG.a(),
            "mid-scroll alpha {} must sit strictly between 0 and {}",
            mid_fill.a(),
            SpPalette::BAR_TRANSLUCENT_BG.a()
        );

        // 3. Scrolled (bg_opacity = 1.0, opaque = false): emits SpPalette::BAR_TRANSLUCENT_BG.
        let mut state_scrolled = sample_top_state();
        state_scrolled.bg_opacity = 1.0;
        state_scrolled.opaque = false;
        let mut out_scrolled = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_scrolled, 1.0, None),
        );
        out_scrolled.textures_delta.clear();
        let scrolled_fill = collect_shapes(&out_scrolled.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("scrolled top bar must paint backdrop rect");
        assert_eq!(scrolled_fill, SpPalette::BAR_TRANSLUCENT_BG);

        // 3. Opaque (Settings / QAM / Menu / Modal / High-Contrast): emits #000000 even when bg_opacity = 0.0.
        let mut state_opaque = sample_top_state();
        state_opaque.bg_opacity = 0.0;
        state_opaque.opaque = true;
        let mut out_opaque = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_opaque, 1.0, None),
        );
        out_opaque.textures_delta.clear();
        let opaque_fill = collect_shapes(&out_opaque.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("opaque top bar must paint #000000 backdrop rect");
        assert_eq!(opaque_fill, Color32::BLACK);

        // 4. Focused search emits #ffffff expanded search bar with 2px micro-radius.
        let mut state_search = sample_top_state();
        state_search.search_focused = true;
        state_search.bg_opacity = f32::NAN; // Also verifies NaN safety.
        let mut out_search = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_search, f32::NAN, None),
        );
        out_search.textures_delta.clear();
        let has_white_search = collect_shapes(&out_search.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == layout.search_rect
                    && r.fill == SpPalette::FOCUS_BG
                    && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_white_search, "focused search must paint #ffffff expanded bar");
    }

    #[test]
    fn w13_home_search_paints_to_left_and_top_without_moving_the_status_widgets() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        for (width, scale) in [(1920.0, 1.5), (640.0, 1.0)] {
            let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(width, 720.0));
            for has_download in [false, true] {
                let base = compute_top_bar_layout(screen, scale, has_download, true, true, true, None);
                let area = home_search_area(base.bar_rect, base.search_rect, true);
                assert!(base.bar_rect.contains_rect(area));
                assert_eq!(area.min, base.bar_rect.min);
                assert_eq!(area.bottom(), base.bar_rect.bottom());
                assert_eq!(area.right(), base.search_rect.right());
                assert_eq!(home_search_area(base.bar_rect, base.search_rect, false), base.search_rect);
                for status in [base.download_rect, Some(base.bell_rect), Some(base.avatar_rect)].into_iter().flatten() {
                    assert!(!status.intersect(area).is_positive());
                }
                for (target, flush) in [(area, true), (base.search_rect, false)] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| paint_search_bar(ui.painter(), target, true, "Search games", None, scale, flush, false),
                    );
                    out.textures_delta.clear();
                    let shadow = out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.rect == target && r.fill == SpPalette::FOCUS_BG =>
                            Some((r.corner_radius, s.clip_rect)),
                        _ => None,
                    }).expect("focused highlight");
                    assert_eq!(shadow.0 == CornerRadius::ZERO, flush);
                    if flush {
                        assert_eq!(shadow.1, target);
                    }
                }
            }
        }
    }

    #[test]
    fn w13_only_uncovered_home_enables_wider_footer_pad_and_accent_wash() {
        let visible = |r: (bool, bool, bool, bool, bool)| home_chrome_visible(r.0, r.1, r.2, r.3, r.4);
        assert!(visible((true, false, false, false, false)));
        assert!(!visible((false, false, false, false, false)));
        assert!(!visible((true, true, false, false, false)));
        assert!(!visible((true, false, true, false, false)));
        assert!(!visible((true, false, false, true, false)));
        assert!(!visible((true, false, false, false, true)));
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        assert!((footer_safe_inset(screen.width(), 1.5, true) - 49.92).abs() < 0.01);
        assert!((footer_safe_inset(screen.width(), 1.5, false) - 32.88).abs() < 0.01);
        for (home, opaque) in [(true, false), (false, false), (true, true)] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { paint_footer_chrome_for_home(ui.painter(), bar, &[], GlyphFamily::SteamDeck, 1.5, opaque, home, None); },
            );
            out.textures_delta.clear();
            let wash = out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Mesh(m) if m.vertices.len() == 6
                    && m.vertices[1].pos == bar.center_top()
                    && m.vertices[4].pos == bar.center_bottom()
                    && m.vertices[1].color.a() == 136 && m.vertices[4].color.a() == 162 => Some(m),
                _ => None,
            });
            assert_eq!(wash.is_some(), home && !opaque);
            if let Some(m) = wash {
                assert!(m.vertices.iter().all(|v| bar.contains(v.pos)));
                assert!(m.vertices[0].color == Color32::TRANSPARENT && m.vertices[5].color == Color32::TRANSPARENT);
            }
        }
    }

    #[test]
    fn steam_home_footer_paints_separate_carousel_and_lower_tab_prompts() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.5;
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(use_home_chrome(&bp, false));
        let home = Page::Tab(Tab::Home);
        for (region, want_presses, click) in [
            (HomeFooter::Carousel { options: true }, vec![Press::Guide, Press::Start, Press::A, Press::QuickAccess], Press::Start),
            (HomeFooter::LowerTabs, vec![Press::Guide, Press::Lb, Press::Rb, Press::A, Press::B], Press::B),
        ] {
            let hints = steam_page_footer_prompts(
                &home, false, false, false, (None, Some(t!("Manage").into())), t!("Back"), Some(region),
            );
            assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(), want_presses);
            let mut frame = |events| {
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                    |ui| draw_footer_items(&mut bp, ui, s, screen, true, 1.0, &hints),
                );
                out.textures_delta.clear();
                out
            };
            let out = frame(vec![]);
            let shapes = collect_shapes(&out.shapes);
            for forbidden in [t!("Manage"), t!("Back")] {
                // Back to top is a separate, working action and not a generic Back hint.
                let label = forbidden.to_uppercase();
                assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label)));
            }
            for (_, hint) in hints.iter().filter(|(_, label)| !label.is_empty()) {
                let label = hint.to_uppercase();
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label
                        && bar.contains(text.visual_bounding_rect().center()))), "{hint}");
            }
            let (index, (_, label)) = hints.iter().enumerate().find(|(_, (press, _))| *press == click).unwrap();
            let id = Id::unique(("bp-steam-footer", index, label));
            let pos = ctx.read_response(id).expect("painted footer prompt hit target").rect.center();
            assert!(bar.contains(pos));
            let pointer = |pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = frame(pointer(true));
            let _ = frame(pointer(false));
            assert_eq!(bp.pointer_hint.take(), Some(click));
        }
        assert_eq!(SteamGlyph::from_press(Press::Start, GlyphFamily::SteamDeck), SteamGlyph::Menu);
    }

    #[test]
    fn steam_footer_wraps_zh_cn_captions_inside_distinct_click_targets() {
        check_localized_footer_cells(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
    }

    #[test]
    fn aurora_footer_wraps_zh_cn_captions_without_scaling_down_touch_targets() {
        check_localized_footer_cells(crate::bigpicture::steam_skin_switch::ActiveSkin::AuroraDefault);
    }

    fn check_localized_footer_cells(skin: crate::bigpicture::steam_skin_switch::ActiveSkin) {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(skin);
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 360.0));
        let steam = skin.is_steam_game_mode();
        let bar_h = if steam { footer_height(screen, 1.0) }
            else { crate::bigpicture::hint_bar_height(screen, 1.0) };
        let bar = Rect::from_min_max(pos2(screen.left(), screen.bottom() - bar_h), screen.max);
        let hints: Vec<_> = [
            (Press::Guide, "主菜单"),
            (Press::X, "按游戏名称和最近游玩时间重新排列收藏库"),
            (Press::A, "显示当前筛选条件下可以下载安装的游戏"),
            (Press::B, "返回"),
        ].into_iter().map(|(press, label)| (press, label.to_owned())).collect();
        let mut frame = |events: Vec<egui::Event>| {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), events, ..Default::default()
            }, |ui| bp.draw_hint_bar_items(ui, &theme, 1.0, screen, 12.0, true, 0.0, "", &hints));
            out.textures_delta.clear();
            (out, bp.pointer_hint.take())
        };
        let (out, _) = frame(vec![]);
        let mut hits = Vec::new();
        for (index, (_, label)) in hints.iter().enumerate() {
            let id = if steam { Id::unique(("bp-steam-footer", index, label)) }
                else { Id::unique(("bp-hint", index, label)) };
            let hit = ctx.read_response(id).expect("each hint has its own response").interact_rect;
            assert!(bar.contains_rect(hit), "{skin:?} {hit:?}");
            assert!(hit.width() >= paint::MIN_HIT_TARGET_PX - 0.01);
            assert!(hit.height() >= paint::MIN_HIT_TARGET_PX - 0.01);
            let (text, clip) = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == *label => Some((text, shape.clip_rect)),
                _ => None,
            }).expect("complete localized caption");
            assert!(!text.galley.elided);
            assert!(hit.expand(0.01).contains_rect(clip));
            assert!(clip.expand(0.5).contains_rect(text.visual_bounding_rect()), "{skin:?} {label}");
            if matches!(index, 1 | 2) {
                assert!(text.galley.rows.len() > 1, "{skin:?} {label} should wrap");
            }
            hits.push(hit);
        }
        assert!(hits.windows(2).all(|h| overlap_area(h[0], h[1]) == 0.0));
        for (hit, (press, _)) in hits.into_iter().zip(hints.iter()) {
            let pos = hit.center();
            let _ = frame(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE,
            }]);
            let (_, click) = frame(vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(click, Some(*press), "{skin:?}");
        }
    }

    #[test]
    fn steam_keyboard_footer_menu_shows_the_real_home_shortcut() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let hints = steam_page_footer_prompts(
            &Page::Tab(Tab::Home), false, false, false, (None, None), "Back",
            Some(HomeFooter::Carousel { options: true }),
        );
        let keyboard = egui::Event::Key {
            key: egui::Key::Home,
            physical_key: Some(egui::Key::Home),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![keyboard],
                ..Default::default()
            },
            |ui| {
                let presses = crate::bigpicture::input::keyboard(ui.ctx(), false);
                assert_eq!(presses, vec![Press::Guide], "Home must reach the menu action");
                draw_footer_items(&mut bp, ui, 1.0, screen, false, 0.0, &hints);
            },
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        let text: Vec<&str> = shapes.iter().filter_map(|shape| match shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(text.contains(&"Home"), "menu shortcut is not Home: {text:?}");
        assert!(!text.contains(&"Guide"), "controller-only wording leaked: {text:?}");
    }

    #[test]
    fn footer_bar_is_40px_25px_glyphs_and_zero_keyboard_strings_in_gamepad_mode() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let bar_h = footer_height(screen, 1.0);
        assert!((bar_h - 40.0).abs() < 1e-4, "footer bar height must be 40.0px");
        assert!((SpMetrics::FOOTER_GLYPH_HEIGHT - 25.0).abs() < 1e-4);

        let bar_rect = Rect::from_min_max(pos2(0.0, screen.bottom() - bar_h), screen.max);
        let gamepad_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
        ];
        let forbidden_keys = ["M", "Q", "E", "Q / E", "Enter", "Esc", "F2", "Tab", "Backspace"];

        for family in gamepad_families {
            let prompts = [
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Guide, family),
                    label: "Menu",
                    align_left: true,
                    flashed: false,
                    hint_index: 0,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Start, family),
                    label: "Options",
                    align_left: false,
                    flashed: false,
                    hint_index: 1,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::A, family),
                    label: "Select",
                    align_left: false,
                    flashed: true,
                    hint_index: 2,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::B, family),
                    label: "Back",
                    align_left: false,
                    flashed: false,
                    hint_index: 3,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::QuickAccess, family),
                    label: "Quick Access",
                    align_left: false,
                    flashed: false,
                    hint_index: 4,
                },
            ];

            // Translucent mode (`opaque = false`).
            let mut rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    rects = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, false);
                },
            );
            out.textures_delta.clear();
            assert_eq!(rects.len(), prompts.len());

            // Left vs right alignment + 25px glyph vertical span.
            let menu_rect = rects.iter().find(|(i, _)| *i == 0).unwrap().1;
            let select_rect = rects.iter().find(|(i, _)| *i == 2).unwrap().1;
            assert!(menu_rect.center().x < bar_rect.center().x, "Menu prompt must align left");
            assert!(select_rect.center().x > bar_rect.center().x, "Select prompt must align right");
            for (_, r) in &rects {
                assert!(
                    r.height() >= SpMetrics::FOOTER_GLYPH_HEIGHT - 1e-3
                        && r.height() <= bar_rect.height() + 1e-3,
                    "footer prompt visual rect height {:.2} must house 25px glyph inside 40px bar",
                    r.height()
                );
            }

            let shapes = collect_shapes(&out.shapes);
            let bg_fill = shapes
                .iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("translucent footer backdrop rect");
            assert_eq!(bg_fill, SpPalette::BAR_TRANSLUCENT_BG);

            let has_top_hairline_mesh = shapes.iter().any(|s| match s {
                egui::Shape::Mesh(m) => {
                    !m.vertices.is_empty()
                        && m.vertices.iter().all(|v| {
                            v.pos.y >= bar_rect.top() - 0.5 && v.pos.y <= bar_rect.top() + 2.5
                        })
                }
                _ => false,
            });
            assert!(
                has_top_hairline_mesh,
                "footer must emit 1px center-peaked top gradient hairline mesh"
            );

            // Strictly 0 raw keyboard strings in emitted Shape::Text under gamepad mode.
            for shape in &shapes {
                if let egui::Shape::Text(t) = shape {
                    let txt = t.galley.job.text.trim();
                    for key in forbidden_keys {
                        assert!(
                            !txt.eq_ignore_ascii_case(key),
                            "keyboard key `{key}` must never appear in gamepad footer for {family:?} (found `{txt}`)"
                        );
                    }
                }
            }

            // Opaque mode (`opaque = true` -> `#000000`).
            let mut out_opaque = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let _ = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, true);
                },
            );
            out_opaque.textures_delta.clear();
            let opaque_fill = collect_shapes(&out_opaque.shapes)
                .into_iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("opaque footer backdrop rect");
            assert_eq!(opaque_fill, Color32::BLACK);
        }
    }

    #[test]
    fn m3_chrome_opacity_and_library_detail_properties_footer_prompts_exact() {
        // Opaque on Settings, GameManage (Properties modal), overlays, and high-contrast.
        assert!(is_chrome_opaque(&Page::GameManage(570), false, false, false));
        assert!(is_chrome_opaque(&Page::Tab(Tab::Library), true, false, false));
        assert!(is_chrome_opaque(&Page::Game(570), false, true, false));
        assert!(!is_chrome_opaque(&Page::Tab(Tab::Library), false, false, false));
        assert!(!is_chrome_opaque(&Page::Game(570), false, false, false));

        // Library footer: Menu, Sort, Filters, Search, Select, Back, Quick Access.
        let lib = steam_page_footer_prompts(
            &Page::Tab(Tab::Library),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let lib_presses: Vec<Press> = lib.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            lib_presses,
            vec![
                Press::Guide,
                Press::Start,
                Press::X,
                Press::Y,
                Press::A,
                Press::B,
                Press::QuickAccess,
            ]
        );
        assert_eq!(lib[1].1, t!("Sort"));
        assert_eq!(lib[2].1, t!("Filters"));
        assert_eq!(lib[3].1, t!("Search"));

        // Game Detail footer: Menu, Options, Select, Back, Quick Access.
        let detail = steam_page_footer_prompts(
            &Page::Game(570),
            false,
            false,
            false,
            (Some("Favorite".into()), Some("Manage".into())),
            "Back",
            None,
        );
        let detail_presses: Vec<Press> = detail.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            detail_presses,
            vec![Press::Guide, Press::Start, Press::A, Press::B, Press::QuickAccess]
        );
        assert_eq!(detail[1].1, t!("Options"));

        // Game Properties modal footer: strictly Select & Back (no Menu / Quick Access).
        let props = steam_page_footer_prompts(
            &Page::GameManage(570),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let props_presses: Vec<Press> = props.iter().map(|(p, _)| *p).collect();
        assert_eq!(props_presses, vec![Press::A, Press::B]);
    }
    #[test]
    fn w17_properties_background_only_replaces_opaque_bar_in_its_normal_state() {
        let game = Page::GameManage(440);
        assert!(properties_header_owns_fill(&game, false, false, false, false, 0.0));
        for (drawer, modal, contrast, focus, fade) in [
            (true, false, false, false, 0.0), (false, true, false, false, 0.0),
            (false, false, true, false, 0.0), (false, false, false, true, 0.0),
            (false, false, false, false, 1.0), (false, false, false, false, f32::NAN),
        ] {
            assert!(!properties_header_owns_fill(&game, drawer, modal, contrast, focus, fade));
        }
        assert!(!properties_header_owns_fill(&Page::Settings, false, false, false, false, 0.0));
        assert!(!properties_header_owns_fill(&Page::Game(440), false, false, false, false, 0.0));
    }

}
