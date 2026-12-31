//! Stage-3 SteamOS / Steam Deck Game Mode skin view layout calculators and
//! `egui` painting helpers for:
//! - Downloads Page (manage-downloads pill, dual-series throughput graph, active hero row, `136×63.5` compact queue sections)
//! - Friends & Chat Page (collapsible status sections, Steam chat bubbles, privacy redaction)
//! - Media / Screenshots Gallery (4-column art-only grid and dual-card list view)
//! - Global Search (top-bar white search box, centered result-count pills, 7-col `172×80.5` landscape grid)

use egui::{
    Align2, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Vec2, pos2, vec2,
};
use ui::widgets as w;

use super::paint;
use super::steam_skin::SpPalette;

// ---------------------------------------------------------------------------
// SteamOS / Steam Deck Game Mode Palette & Common Geometry Helpers (single-source SpPalette)
// ---------------------------------------------------------------------------

pub(crate) const STEAM_BG_DEEP: Color32 = SpPalette::GREYNEUTRAL_2;
pub(crate) const STEAM_SURFACE: Color32 = SpPalette::GREYNEUTRAL_3;
pub(crate) const STEAM_SURFACE_ELEVATED: Color32 = SpPalette::GREYNEUTRAL_6;
pub(crate) const STEAM_SURFACE_HOVER: Color32 = SpPalette::GREYNEUTRAL_7;
pub(crate) const STEAM_BORDER_SUBTLE: Color32 = SpPalette::GREYNEUTRAL_8;
pub(crate) const STEAM_FOCUS_RING: Color32 = SpPalette::FOCUS_BG;
pub(crate) const STEAM_TEXT_ON_FOCUS: Color32 = SpPalette::FOCUS_INK;
pub(crate) const STEAM_TEXT_PRIMARY: Color32 = SpPalette::HIGH_EMPHASIS;
pub(crate) const STEAM_TEXT_SECONDARY: Color32 = SpPalette::GREYNEUTRAL_12;
pub(crate) const STEAM_TEXT_MUTED: Color32 = SpPalette::GREYNEUTRAL_11;

/// Downloads dual-series throughput graph colors.
pub(crate) const STEAM_DOWNLOAD_NET_BLUE: Color32 = SpPalette::BLUE_8;
pub(crate) const STEAM_DOWNLOAD_DISK_GREEN: Color32 = SpPalette::PLAY_GREEN;

/// Friends status accents (exact SteamOS Game Mode hex values).
pub(crate) const STEAM_FRIEND_IN_GAME: Color32 = SpPalette::FRIEND_IN_GAME;
pub(crate) const STEAM_FRIEND_ONLINE: Color32 = SpPalette::FRIEND_ONLINE;
pub(crate) const STEAM_FRIEND_OFFLINE: Color32 = SpPalette::FRIEND_OFFLINE;

/// Steam chat bubble fills.
pub(crate) const STEAM_BUBBLE_INCOMING: Color32 = SpPalette::GREYNEUTRAL_7;
pub(crate) const STEAM_BUBBLE_OUTGOING: Color32 = Color32::from_rgb(0x1a, 0x4b, 0x73);

/// Official SteamOS 1080p reference DPR (`1353.5 × 761.5 CSS → 1920 × 1080 px`).
pub(crate) const STEAMOS_VIEWS_DPR: f32 = 1.42;

/// Downloads 1:1 SteamOS CSS metrics (`tb1d1.library.downloads.layout.json`, `sp.js` mod 29558 & 11698).
pub(crate) const DOWNLOADS_BANNER_HEIGHT_CSS: f32 = 240.0;
pub(crate) const DOWNLOADS_MANAGE_PILL_X_CSS: f32 = 10.0;
pub(crate) const DOWNLOADS_MANAGE_PILL_Y_CSS: f32 = 206.5;
pub(crate) const DOWNLOADS_MANAGE_PILL_H_CSS: f32 = 30.5;
pub(crate) const DOWNLOADS_MANAGE_PILL_RADIUS_CSS: f32 = 5.0;
pub(crate) const DOWNLOADS_SECTION_GAP_CSS: f32 = 17.0;
pub(crate) const DOWNLOADS_ROW_HEIGHT_CSS: f32 = 83.0;
pub(crate) const DOWNLOADS_ART_WIDTH_CSS: f32 = 136.0;
pub(crate) const DOWNLOADS_ART_HEIGHT_CSS: f32 = 63.5;
pub(crate) const DOWNLOADS_ACTION_BTN_CSS: f32 = 36.0;
pub(crate) const DOWNLOADS_GRAPH_SAMPLES: usize = crate::builtin::downloads::NATIVE_THROUGHPUT_SLOTS;
pub(crate) const DOWNLOADS_ACTIVE_LEFT_RATIO: f32 = 0.55;
pub(crate) const DOWNLOADS_FOCUS_ROW_BG: Color32 = Color32::from_rgb(0x3d, 0x44, 0x50);
pub(crate) const DOWNLOADS_SECTION_RULE_COLOR: Color32 =
    Color32::from_rgba_unmultiplied_const(103, 112, 123, 77);

/// Media gallery constants (`tb1d1.media.grid` & `tb1d1.media.list` @ `1.42×`).
pub(crate) const MEDIA_GRID_COLUMNS: usize = 4;
pub(crate) const MEDIA_TILE_REF_W_CSS: f32 = 316.5;
pub(crate) const MEDIA_TILE_REF_H_CSS: f32 = 176.0;
pub(crate) const MEDIA_TILE_ASPECT: f32 = MEDIA_TILE_REF_W_CSS / MEDIA_TILE_REF_H_CSS;
pub(crate) const MEDIA_GRID_PAD_X_CSS: f32 = 25.5;
pub(crate) const MEDIA_GRID_GAP_CSS: f32 = 12.0;
#[cfg(any(test, target_os = "linux"))]
const MEDIA_GRID_COLUMN_GAP_CSS: f32 = 11.8;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_GRID_TOP_OFFSET_CSS: f32 = 16.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_DATE_HEADER_COLOR: Color32 = Color32::from_rgb(0x67, 0x70, 0x7b);
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_DATE_HEADER_H_CSS: f32 = 28.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_GAME_SUBHEADER_H_CSS: f32 = 30.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_GAME_ICON_CSS: f32 = 24.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_ROW_HEIGHT_CSS: f32 = 123.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_CARD_GAP_CSS: f32 = 4.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_THUMB_W_CSS: f32 = 144.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_THUMB_H_CSS: f32 = 80.0;
#[cfg(any(test, target_os = "linux"))]
pub(crate) const MEDIA_LIST_CARD_BG: Color32 =
    Color32::from_rgba_unmultiplied_const(61, 68, 80, 85);

/// Global Search constants (`tb1d1.search.all` & `tb1d3.osk.*` @ `1.42×`).
pub(crate) const SEARCH_PILL_HEIGHT_CSS: f32 = 34.0;
pub(crate) const SEARCH_PILL_RADIUS_CSS: f32 = 64.0;
pub(crate) const SEARCH_GRID_COLUMNS: usize = 7;
pub(crate) const SEARCH_GRID_PAD_X_CSS: f32 = 38.0;
pub(crate) const SEARCH_CARD_GAP_X_CSS: f32 = 12.25;
pub(crate) const SEARCH_CARD_REF_W_CSS: f32 = 172.0;
pub(crate) const SEARCH_CARD_REF_H_CSS: f32 = 80.5;
pub(crate) const SEARCH_CARD_ROW_PITCH_CSS: f32 = 140.0;
pub(crate) const SEARCH_CARD_ASPECT: f32 = SEARCH_CARD_REF_W_CSS / SEARCH_CARD_REF_H_CSS;

/// Minimum interactive touch/controller target height floor in logical px.
pub(crate) const MIN_INTERACTIVE_HEIGHT: f32 = 44.0;

/// Single-`1.42×` SteamOS CSS scale for Downloads / Media / Search views.
/// Eliminates `user_scale = 1.3` double-inflation on 1080p handhelds while
/// preserving explicit >100% accessibility scaling, high-contrast mode, and
/// smaller desktop scales.
pub(crate) fn steam_views_css_scale(
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
    standard_text_scale: bool,
    high_contrast: bool,
) -> f32 {
    let s = clamp_scale(scale);
    if !standard_text_scale
        || high_contrast
        || !rect_is_finite(screen)
        || !screen.is_positive()
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let unit = (screen.width() / 1920.0).min(screen.height() / 1080.0);
    let reference_css = (unit * STEAMOS_VIEWS_DPR).max(pixels_per_point.recip());
    s.min(reference_css)
}
/// Old media views still import this fixed Chinese label as a const `&str`.
/// Keep that interface intact until those views can call the runtime accessor.
pub(crate) const LOCAL_ONLY_BADGE_TEXT: &str = super::system::accessibility::fixed_label(
    i18n::Lang::SimplifiedChinese, "Local only",
);

#[inline]
fn local_only_badge() -> &'static str {
    i18n::t!("Local only")
}

/// Stable English catalog key; use the translated text for display.
pub(crate) const PRIVACY_REDACTED_PLACEHOLDER: &str = "Message preview hidden";

#[inline]
fn rect_is_finite(r: Rect) -> bool {
    r.min.x.is_finite() && r.min.y.is_finite() && r.max.x.is_finite() && r.max.y.is_finite()
}

/// Fit localized copy to its assigned band. Prefer wrapping at the design size
/// to shrinking every label. Keep using the regular paint path for QA bounds.
pub(super) fn fit_label(
    p: &Painter, band: Rect, align: Align2, text: &str, font: egui::FontId, ink: Color32,
) {
    if text.is_empty() || !rect_is_finite(band) || band.width() < 1.0 || band.height() < 1.0 {
        return;
    }
    let painter = p.with_clip_rect(band.intersect(p.clip_rect()));
    for factor in [1.0, 0.9, 0.8] {
        let mut f = font.clone();
        f.size *= factor;
        let galley = p.layout(text.to_owned(), f.clone(), ink, band.width());
        if galley.size().x <= band.width() && galley.size().y <= band.height() {
            let placed = align.align_size_within_rect(galley.size(), band);
            paint::wrapped(&painter, placed.min, text, f, ink, band.width(), galley.rows.len().max(1));
            return;
        }
    }
    // Unbounded user titles have no finite fit. Ellipsize instead of bleeding
    // into the next control; ordinary translated actions took the wrapping path.
    let mut f = font;
    f.size *= 0.8;
    paint::line(&painter, align.pos_in_rect(&band), align, text, f, ink, band.width());
}

/// The launch card needs a readable title/label and space for its controls.
pub(crate) fn launch_preparation_fits(view: Rect, scale: f32) -> bool {
    rect_is_finite(view) && scale.is_finite() && scale > 0.0
        && view.width() >= 620.0*scale && view.height() >= 320.0*scale
}

/// Construct a finite, non-negative `Rect` from `min` and `size`, clamping non-finite or negative values to `0.0`.
#[inline]
pub(crate) fn safe_rect(min: Pos2, size: Vec2) -> Rect {
    let x = if min.x.is_finite() { min.x } else { 0.0 };
    let y = if min.y.is_finite() { min.y } else { 0.0 };
    let w = if size.x.is_finite() { size.x.max(0.0) } else { 0.0 };
    let h = if size.y.is_finite() { size.y.max(0.0) } else { 0.0 };
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}

/// Convert a physical display resolution and UI scale factor (e.g. 1920x1080 @ 1.5, 1280x800 @ 1.0)
/// into its logical `egui` viewport rect.
#[cfg(test)]
pub(crate) fn logical_viewport(physical_w: f32, physical_h: f32, scale_factor: f32) -> Rect {
    let denom = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    safe_rect(
        Pos2::ZERO,
        vec2((physical_w / denom).max(0.0), (physical_h / denom).max(0.0)),
    )
}

#[inline]
fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

#[inline]
fn sanitize_rate(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

pub(crate) fn format_throughput_bps(bytes_per_sec: f64) -> String {
    let bps = sanitize_rate(bytes_per_sec);
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bps >= GB {
        format!("{:.2} GB/s", bps / GB)
    } else if bps >= MB {
        format!("{:.1} MB/s", bps / MB)
    } else if bps >= KB {
        format!("{:.0} KB/s", bps / KB)
    } else {
        format!("{:.0} B/s", bps)
    }
}

#[cfg(test)]
pub(crate) fn paint_focus_glow_ring(p: &Painter, rect: Rect, rounding: f32, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let rounding = if rounding.is_finite() { rounding.max(0.0) } else { 0.0 };
    let r = paint::radius(rounding);
    // Keep the only focus outline inside the hit box, even at fractional DPI.
    p.rect_stroke(rect, r, Stroke::new(2.5 * s, STEAM_FOCUS_RING), StrokeKind::Inside);
}

/// Sharp 0px SteamOS white focus border for artwork tiles/cards (zero rounded glow ring).
#[inline]
fn paint_sharp_focus_frame(p: &Painter, rect: Rect, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    p.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
        StrokeKind::Inside,
    );
}

// ---------------------------------------------------------------------------
// 1. Downloads Page (`sp.js` mod 29558 + mod 11698 unified 240 CSS TopSection)
// ---------------------------------------------------------------------------

/// Calculate the axis ceiling without allocating normalized copies. Each
/// plotted series keeps its own scale; the test helper can compare two on
/// a common scale using the same scalar math.
fn throughput_ceiling(first: &[f64], second: &[f64]) -> f64 {
    first.iter().chain(second).copied().map(sanitize_rate).fold(0.0_f64, f64::max) * 1.10
}

fn normalized_rate(value: f64, ceiling: f64) -> f32 {
    if ceiling > 0.0 {
        ((sanitize_rate(value) / ceiling) as f32).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NormalizedThroughput {
    pub scale_max_bps: f64,
    pub net_norm: Vec<f32>,
    pub disk_norm: Vec<f32>,
    pub sample_count: usize,
}

/// Comparison helper: align unequal series on their newest slot.
#[cfg(test)]
pub(crate) fn normalize_throughput(net_bps: &[f64], disk_bps: &[f64]) -> NormalizedThroughput {
    let sample_count = net_bps.len().max(disk_bps.len());
    let scale_max_bps = throughput_ceiling(net_bps, disk_bps);
    let align = |series: &[f64]| {
        std::iter::repeat_n(0.0, sample_count - series.len())
            .chain(series.iter().map(|&v| normalized_rate(v, scale_max_bps)))
            .collect()
    };
    NormalizedThroughput {
        scale_max_bps,
        net_norm: align(net_bps),
        disk_norm: align(disk_bps),
        sample_count,
    }
}

/// Official `sp.js:14058550` section visibility predicate:
/// Section 0 (`即将进行` / Up Next) is ALWAYS visible; `已安排`, `未安排`, and
/// `已完成` are hidden (`display: none`) whenever `row_count == 0`.
#[inline]
pub(crate) fn download_section_visible(section_index: usize, row_count: usize) -> bool {
    section_index == 0 || row_count > 0
}

/// Official `sp.js:14060070` `RemoteClientManagementRow` & footer `Y 更改设备`
/// visibility predicate: strictly hidden when `remote_clients == 0`.
#[inline]
pub(crate) fn show_remote_client_management(remote_clients: usize) -> bool {
    remote_clients > 0
}

/// Official `tb1d1.library.downloads.layout.json` section count format with
/// inner spaces: `( 0 )`, `( 3 )`.
#[inline]
pub(crate) fn format_download_section_count(count: usize) -> String {
    format!("( {count} )")
}

/// Join non-empty download metadata segments with `"  ·  "` so an empty size or
/// ETA never leaves a dangling separator.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn format_download_meta(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("  ·  ");
        }
        out.push_str(trimmed);
    }
    out
}

/// Vector SVG icons matching `sp.js` `mod 69385` (`viewBox="0 0 36 36"`).
/// Zero font-glyph substitutes (`⬇`, `ⓘ`, `▶`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DownloadActionIcon {
    /// `S.Download` (`$e` in `sp.js`): downward arrow into bottom tray.
    DownloadTray,
    /// `S.Pause` (`$t` in `sp.js`): two rounded vertical bars.
    Pause,
    /// `S.Play` (`ce` in `sp.js`): solid right-pointing play triangle.
    Play,
    /// Circular retry arrow, only for a real retry operation.
    Reload,
    /// Opens details/management without pretending to retry a transfer.
    Inspect,
}

/// RE-8 Downloads artwork badge: 23 CSS shell, 20 CSS SteamOS glyph.
pub(crate) fn paint_downloads_compatible_badge(p: &Painter, art: Rect, s: f32) {
    if !art.is_finite() || !art.is_positive() || !s.is_finite() || s <= 0.0
        || art.width().min(art.height()) < 23.0 * s { return; }
    let center = art.right_bottom() - vec2(11.5 * s, 11.5 * s);
    let p = p.with_clip_rect(art.intersect(p.clip_rect()));
    let backing = STEAM_BG_DEEP;
    p.circle_filled(center, 11.5 * s, backing);
    // The canonical 20 CSS glyph has a radius-9 disc with a dark check cutout.
    p.circle_filled(center, 9.0 * s, Color32::from_rgb(25, 159, 255));
    let pt = |x: f32, y: f32| center + vec2(x - 10.0, y - 10.0) * s;
    p.add(Shape::line(vec![pt(4.25, 9.8), pt(8.33, 13.9), pt(15.48, 6.75)],
        Stroke::new(2.77 * s, backing)));
}

/// Paint official `S.BarGraph` (`gt` in `sp.js` `mod 69385`, `viewBox="0 0 36 36"`):
/// three vertical bars at `x = 6..10 (18..34)`, `16..20 (4..34)`, `26..30 (12..34)`.
pub(crate) fn paint_bar_graph_icon(p: &Painter, rect: Rect, color: Color32) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let sx = rect.width() / 36.0;
    let sy = rect.height() / 36.0;
    let bar = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(
            pos2(rect.left() + x * sx, rect.top() + y * sy),
            vec2((w * sx).max(1.0), (h * sy).max(1.0)),
        )
    };
    p.rect_filled(bar(6.0, 18.0, 4.0, 16.0), CornerRadius::ZERO, color);
    p.rect_filled(bar(16.0, 4.0, 4.0, 30.0), CornerRadius::ZERO, color);
    p.rect_filled(bar(26.0, 12.0, 4.0, 22.0), CornerRadius::ZERO, color);
}

/// Paint official `sp.js` `mod 69385` vector SVG icons inside `rect` (`viewBox="0 0 36 36"`).
pub(crate) fn paint_download_action_icon(
    p: &Painter,
    rect: Rect,
    icon: DownloadActionIcon,
    color: Color32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let sx = rect.width() / 36.0;
    let sy = rect.height() / 36.0;
    let pt = |x: f32, y: f32| pos2(rect.left() + x * sx, rect.top() + y * sy);
    let r = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(pt(x, y), vec2((w * sx).max(1.0), (h * sy).max(1.0)))
    };

    match icon {
        DownloadActionIcon::DownloadTray => {
            // Tray base (`M29 23V27H7V23H2V32H34V23H29Z`) built from 3 crisp convex rects.
            p.rect_filled(r(2.0, 23.0, 5.0, 9.0), CornerRadius::ZERO, color);
            p.rect_filled(r(29.0, 23.0, 5.0, 9.0), CornerRadius::ZERO, color);
            p.rect_filled(r(2.0, 27.0, 32.0, 5.0), CornerRadius::ZERO, color);
            // Arrow shaft (`x=16..20, y=2..17`) + chevron wings (`M20 14.17 L24.59 9.59 L27.41 12.41 L18 21.83 L8.59 12.41 L11.41 9.59 L16 14.17`).
            p.rect_filled(r(16.0, 2.0, 4.0, 15.0), CornerRadius::ZERO, color);
            p.add(Shape::convex_polygon(
                vec![pt(8.59, 12.41), pt(11.41, 9.59), pt(18.0, 16.17), pt(18.0, 21.83)],
                color,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![pt(18.0, 16.17), pt(24.59, 9.59), pt(27.41, 12.41), pt(18.0, 21.83)],
                color,
                Stroke::NONE,
            ));
        }
        DownloadActionIcon::Pause => {
            let rad = paint::radius((1.0 * sx.min(sy)).max(0.5));
            p.rect_filled(r(6.5, 4.5, 8.0, 27.0), rad, color);
            p.rect_filled(r(21.5, 4.5, 8.0, 27.0), rad, color);
        }
        DownloadActionIcon::Play => {
            p.add(Shape::convex_polygon(
                vec![pt(6.5, 4.73), pt(30.5, 18.0), pt(6.5, 31.27)],
                color,
                Stroke::NONE,
            ));
        }
        DownloadActionIcon::Inspect => {
            p.add(Shape::line(vec![pt(13.0, 7.0), pt(24.0, 18.0), pt(13.0, 29.0)],
                Stroke::new((3.0 * sx.min(sy)).max(1.0), color)));
        }
        DownloadActionIcon::Reload => {
            // Circular arc centered at (18, 18), radius 12, sweeping ~270 deg + upper-left arrowhead.
            let steps = 20usize;
            let start_deg = 135.0_f32;
            let end_deg = -140.0_f32;
            let mut pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let rad = (start_deg + (end_deg - start_deg) * t).to_radians();
                pts.push(pt(18.0 + 12.0 * rad.cos(), 18.0 + 12.0 * rad.sin()));
            }
            let stroke_w = (4.0 * sx.min(sy)).max(1.5);
            p.add(Shape::line(pts, Stroke::new(stroke_w, color)));
            // Arrowhead at top-left (`M15 18 H2 V5`) matching `et` in `sp.js`.
            p.add(Shape::convex_polygon(
                vec![pt(3.0, 5.0), pt(15.0, 17.0), pt(3.0, 17.0)],
                color,
                Stroke::NONE,
            ));
        }
    }
}

/// Paint the official `TopSection` bottom hairline and `0px 4px 8px rgba(0, 0, 0, 0.5)` drop shadow.
pub(crate) fn paint_downloads_top_section_shadow(p: &Painter, top_rect: Rect, scale: f32) {
    if !rect_is_finite(top_rect) || !top_rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let y0 = top_rect.bottom();
    let y_mid = y0 + 4.0 * s;
    let y1 = y0 + 12.0 * s;
    let left = top_rect.left();
    let right = top_rect.right();

    let mut mesh = egui::Mesh::default();
    let c0 = Color32::from_black_alpha(128);
    let c_mid = Color32::from_black_alpha(52);
    let c1 = Color32::TRANSPARENT;
    for (pos, col) in [
        (pos2(left, y0), c0),
        (pos2(right, y0), c0),
        (pos2(left, y_mid), c_mid),
        (pos2(right, y_mid), c_mid),
        (pos2(left, y1), c1),
        (pos2(right, y1), c1),
    ] {
        mesh.colored_vertex(pos, col);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    mesh.add_triangle(2, 3, 4);
    mesh.add_triangle(3, 5, 4);
    p.add(Shape::mesh(mesh));
}

/// Paint the official Idle `TopSection` (`HeroAndLogo.Empty`, `sp.js:14025829` & `css/sp.css @1869079`):
/// half-width (`width: 50%`) left-origin royal-blue radial glow (`linear-gradient(to right, #0056d6 0%, #1a9fff 100%)`
/// @ `0.30` alpha, `radial-gradient(circle at 0%, #0e141b 30%, transparent 90%)`) over `#0E141B`
/// + bottom `0px 4px 8px rgba(0,0,0,0.5)` drop shadow.
pub(crate) fn paint_downloads_idle_top_section(p: &Painter, top_rect: Rect, scale: f32) {
    if !rect_is_finite(top_rect) || !top_rect.is_positive() {
        return;
    }
    p.rect_filled(top_rect, CornerRadius::ZERO, STEAM_BG_DEEP);

    // Exact `css/sp.css @1869079`: `width: 50%`, `opacity: .3`,
    // `-webkit-mask-image: radial-gradient(circle at 0%, #0e141b 30%, rgba(14, 20, 27, 0) 90%)`.
    let glow_w = (top_rect.width() * 0.50).max(1.0);
    let h = top_rect.height();
    let cols = 20usize;
    let rows = 8usize;
    let origin = pos2(top_rect.left(), top_rect.center().y);
    let radius = glow_w.hypot(h * 0.5).max(1.0);
    let mut mesh = egui::Mesh::default();
    for iy in 0..=rows {
        let ty = iy as f32 / rows as f32;
        let py = top_rect.top() + h * ty;
        for ix in 0..=cols {
            let tx = ix as f32 / cols as f32;
            let px = top_rect.left() + glow_w * tx;
            let dist = pos2(px, py).distance(origin);
            let u = (dist / radius).clamp(0.0, 1.0);
            let falloff = if u <= 0.30 {
                1.0
            } else if u >= 0.90 {
                0.0
            } else {
                (0.90 - u) / 0.60
            };
            let r = (0.0 + 26.0 * tx).round() as u8;
            let g = (86.0 + (159.0 - 86.0) * tx).round() as u8;
            let b = (214.0 + (255.0 - 214.0) * tx).round() as u8;
            let a = (0.30 * falloff * 255.0).round().clamp(0.0, 255.0) as u8;
            mesh.colored_vertex(pos2(px, py), Color32::from_rgba_unmultiplied(r, g, b, a));
        }
    }
    let stride = (cols + 1) as u32;
    for iy in 0..rows as u32 {
        for ix in 0..cols as u32 {
            let i0 = iy * stride + ix;
            let i1 = i0 + 1;
            let i2 = i0 + stride;
            let i3 = i2 + 1;
            mesh.add_triangle(i0, i1, i2);
            mesh.add_triangle(i1, i3, i2);
        }
    }
    p.with_clip_rect(top_rect.intersect(p.clip_rect()))
        .add(Shape::mesh(mesh));

    paint_downloads_top_section_shadow(p, top_rect, scale);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ActiveProgressBarRects {
    pub label_row: Rect,
    pub bar_rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveTopSectionLayout {
    pub top_rect: Rect,
    /// Left 55% (`HeroAndLogo` + `DownloadGraphWrapper`).
    pub left_rect: Rect,
    /// Logo container inside left 55% (`left: 20 CSS, max-w: 530 CSS, height: 90%`).
    pub logo_rect: Rect,
    /// Lower 60% graph region inside left 55% (`margin-left: 100 CSS`).
    pub graph_rect: Rect,
    /// Right 45% (`ActiveItemRightColumn`, `y = 40..240 CSS`).
    pub right_rect: Rect,
    /// Strictly 3 legend stats (`Network`, `Peak`, `Disk Usage`).
    pub stat_cells: [Rect; 3],
    pub throttle_rect: Option<Rect>,
    pub net_bar: Option<ActiveProgressBarRects>,
    pub disk_bar: Option<ActiveProgressBarRects>,
    pub fallback_status_rect: Rect,
    pub bottom_row: Rect,
    pub eta_rect: Rect,
    /// Single `36×36 CSS` SVG icon button (`⏸` Pause / `▶` Resume).
    pub action_btn: Rect,
}

/// Compute unified `240 CSS px` `TopSection` `55% : 45%` layout matching `sp.js`
/// `DownloadSectionActiveItem` (`mod 29558` + `mod 11698`) and `sp.css` `.BasicUI`.
pub(crate) fn layout_downloads_active_top_section(
    top_rect: Rect,
    has_net_bar: bool,
    has_disk_bar: bool,
    has_throttle: bool,
    has_action_btn: bool,
    scale: f32,
) -> ActiveTopSectionLayout {
    let s = clamp_scale(scale);
    let top_rect = safe_rect(top_rect.min, top_rect.size());
    let left_w = top_rect.width() * DOWNLOADS_ACTIVE_LEFT_RATIO;
    let right_w = (top_rect.width() - left_w).max(0.0);
    let left_rect = safe_rect(top_rect.min, vec2(left_w, top_rect.height()));

    let logo_left = left_rect.left() + (20.0 * s).min(left_rect.width() * 0.15);
    let logo_w = (left_rect.width() * 0.50)
        .min(530.0 * s)
        .min((left_rect.right() - logo_left).max(0.0));
    let logo_h = left_rect.height() * 0.90;
    let logo_rect = safe_rect(
        pos2(logo_left, left_rect.center().y - logo_h * 0.5),
        vec2(logo_w, logo_h),
    );

    let graph_margin_left = (100.0 * s).min(left_rect.width() * 0.35);
    let graph_h = left_rect.height() * 0.60;
    let graph_rect = safe_rect(
        pos2(left_rect.left() + graph_margin_left, left_rect.bottom() - graph_h),
        vec2((left_rect.width() - graph_margin_left).max(0.0), graph_h),
    );

    // `.BasicUI .ActiveItemRightColumn { margin-top: 40px; height: calc(100% - 40px); padding: 20px 12px 12px 12px; gap: 5px }`
    let header_clear = (40.0 * s).min(top_rect.height() * 0.35);
    let right_rect = safe_rect(
        pos2(left_rect.right(), top_rect.top() + header_clear),
        vec2(right_w, (top_rect.height() - header_clear).max(0.0)),
    );
    let pad_l = (12.0 * s).min(right_rect.width() * 0.12);
    let pad_r = pad_l;
    let pad_t = (20.0 * s).min(right_rect.height() * 0.16);
    let pad_b = (12.0 * s).min(right_rect.height() * 0.12);
    let inner = safe_rect(
        pos2(right_rect.left() + pad_l, right_rect.top() + pad_t),
        vec2(
            (right_rect.width() - pad_l - pad_r).max(0.0),
            (right_rect.height() - pad_t - pad_b).max(0.0),
        ),
    );

    // 1. DownloadGraphStats (strictly 3 columns, gap = 10 CSS).
    let stats_h = (34.0 * s).min(inner.height() * 0.30);
    // On a narrow banner, use some of the column's lateral padding for the
    // legend only. The graph, progress bars, ETA, and action keep their lanes.
    // This is a width budget, not a guarantee that any localized value fits.
    let stats_pad = pad_l.min(((right_rect.width() - 92.0 * s) * 0.5).max(2.0 * s));
    let stats_width = (right_rect.width() - 2.0 * stats_pad).max(0.0);
    let col_gap = (10.0 * s).min(stats_width * 0.06);
    let cell_w = ((stats_width - 2.0 * col_gap) / 3.0).max(0.0);
    let mut stat_cells = [Rect::NOTHING; 3];
    for (i, cell) in stat_cells.iter_mut().enumerate() {
        *cell = safe_rect(
            pos2(right_rect.left() + stats_pad + i as f32 * (cell_w + col_gap), inner.top()),
            vec2(cell_w, stats_h),
        );
    }

    let mut band_top = (inner.top() + stats_h + (5.0 * s).min(inner.height() * 0.05)).min(inner.bottom());

    // 2. Optional throttle / notice row.
    let throttle_rect = if has_throttle && inner.bottom() - band_top > 18.0 * s {
        let th = (15.0 * s).min((inner.bottom() - band_top) * 0.25);
        let r = safe_rect(pos2(inner.left(), band_top), vec2(inner.width(), th));
        band_top = (r.bottom() + 4.0 * s).min(inner.bottom());
        Some(r)
    } else {
        None
    };

    // 3. Bottom row (`h = 36 CSS`, left `#Downloads_Time_Remaining` + right single `36×36 CSS` SVG icon button).
    let btn_size = (DOWNLOADS_ACTION_BTN_CSS * s)
        .min(inner.height() * 0.36)
        .min(inner.width() * 0.25);
    let bottom_h = btn_size;
    let bottom_row = safe_rect(
        pos2(inner.left(), (inner.bottom() - bottom_h).max(band_top)),
        vec2(inner.width(), bottom_h),
    );
    let action_btn = if has_action_btn && btn_size > 1.0 {
        safe_rect(
            pos2((bottom_row.right() - btn_size).max(bottom_row.left()), bottom_row.top()),
            vec2(btn_size, btn_size),
        )
    } else {
        Rect::ZERO
    };
    let eta_right = if has_action_btn && action_btn.is_positive() {
        (action_btn.left() - (10.0 * s).min(inner.width() * 0.05)).max(bottom_row.left())
    } else {
        bottom_row.right()
    };
    let eta_rect = safe_rect(
        bottom_row.min,
        vec2((eta_right - bottom_row.left()).max(0.0), bottom_row.height()),
    );

    // 4. Dual stacked ProgressBars centered vertically between stats/throttle and bottom row (`gap = 10 CSS`).
    let mid_bottom = (bottom_row.top() - (6.0 * s).min(inner.height() * 0.05)).max(band_top);
    let mid_h = (mid_bottom - band_top).max(0.0);
    let bar_gap = (10.0 * s).min(mid_h * 0.20);
    let label_h = (16.0 * s).min(mid_h * 0.45);
    let track_gap = (4.0 * s).min(mid_h * 0.12);
    let track_h = (4.0 * s).max(2.0).min(mid_h * 0.20);
    let single_block_h = label_h + track_gap + track_h;
    let count = usize::from(has_net_bar) + usize::from(has_disk_bar);
    let total_bars_h = if count == 0 {
        0.0
    } else {
        single_block_h * count as f32 + bar_gap * (count - 1) as f32
    };
    let mut cur_y = band_top + ((mid_h - total_bars_h) * 0.5).max(0.0);
    let mut make_block = || {
        let lbl = safe_rect(pos2(inner.left(), cur_y), vec2(inner.width(), label_h));
        let bar = safe_rect(pos2(inner.left(), (lbl.bottom() + track_gap).min(mid_bottom)), vec2(inner.width(), track_h));
        cur_y = (bar.bottom() + bar_gap).min(mid_bottom);
        ActiveProgressBarRects { label_row: lbl, bar_rect: bar }
    };
    let net_bar = has_net_bar.then(&mut make_block);
    let disk_bar = has_disk_bar.then(&mut make_block);
    let fallback_status_rect = safe_rect(pos2(inner.left(), band_top), vec2(inner.width(), mid_h));

    ActiveTopSectionLayout {
        top_rect,
        left_rect,
        logo_rect,
        graph_rect,
        right_rect,
        stat_cells,
        throttle_rect,
        net_bar,
        disk_bar,
        fallback_status_rect,
        bottom_row,
        eta_rect,
        action_btn,
    }
}

/// Paint the official `HeroGradient` (`transparent 15% -> #0056d6 90%`) and
/// right-fade mask into `#0E141B` (`fade_start_frac..fade_end_frac`) over the active hero art.
pub(crate) fn paint_downloads_hero_overlay_and_fade(
    p: &Painter,
    left_rect: Rect,
    fade_start_frac: f32,
    fade_end_frac: f32,
) {
    if !rect_is_finite(left_rect) || !left_rect.is_positive() {
        return;
    }
    let w = left_rect.width();
    let t = left_rect.top();
    let b = left_rect.bottom();

    // 1. HeroGradient blue wash (`transparent 15% -> #0056d6 @ 42% at 90%`).
    let gx0 = left_rect.left() + w * 0.15;
    let gx1 = left_rect.left() + w * 0.90;
    let gx2 = left_rect.right();
    let tint = Color32::from_rgba_unmultiplied(0, 86, 214, 108);
    let mut grad = egui::Mesh::default();
    for (x, col) in [(gx0, Color32::TRANSPARENT), (gx1, tint), (gx2, tint)] {
        grad.colored_vertex(pos2(x, t), col);
        grad.colored_vertex(pos2(x, b), col);
    }
    grad.add_triangle(0, 2, 1);
    grad.add_triangle(2, 3, 1);
    grad.add_triangle(2, 4, 3);
    grad.add_triangle(4, 5, 3);
    p.add(Shape::mesh(grad));

    // 2. Right-fade mask dissolving cleanly into `#0E141B` (`fade_start_frac..fade_end_frac`).
    let f0 = fade_start_frac.clamp(0.0, 1.0);
    let f1 = fade_end_frac.clamp(f0, 1.0);
    let fx0 = left_rect.left() + w * f0;
    let fx1 = left_rect.left() + w * f1;
    let fx2 = left_rect.right();
    let clear = Color32::from_rgba_unmultiplied(14, 20, 27, 0);
    let solid = STEAM_BG_DEEP;
    let mut mask = egui::Mesh::default();
    for (x, col) in [(fx0, clear), (fx1, solid), (fx2, solid)] {
        mask.colored_vertex(pos2(x, t), col);
        mask.colored_vertex(pos2(x, b), col);
    }
    mask.add_triangle(0, 2, 1);
    mask.add_triangle(2, 3, 1);
    mask.add_triangle(2, 4, 3);
    mask.add_triangle(4, 5, 3);
    p.add(Shape::mesh(mask));
}

/// A historical disk rate can begin a new trace without representing a
/// missing or zero sample. Plain standalone fixtures contain only values.
pub(crate) trait DownloadDiskPlot {
    fn values(&self) -> &[f64];
    fn break_before(&self, _slot: usize) -> bool { false }
}

impl DownloadDiskPlot for [f64] {
    fn values(&self) -> &[f64] { self }
}

impl<const N: usize> DownloadDiskPlot for [f64; N] {
    fn values(&self) -> &[f64] { self }
}

impl DownloadDiskPlot for crate::builtin::downloads::NativeDiskThroughput {
    fn values(&self) -> &[f64] { &self.values }

    fn break_before(&self, slot: usize) -> bool {
        self.breaks.get(slot).copied().unwrap_or(false)
    }
}

/// Paint the frameless 120-sample throughput plot (sp.js module 29558).
/// The graph wrapper begins at 100 CSS px; the inner mask's 138..180 px
/// stops are relative to that wrapper, not to the hero's left edge.
pub(crate) fn paint_downloads_active_graph<D: DownloadDiskPlot + ?Sized>(
    p: &Painter,
    layout: &ActiveTopSectionLayout,
    net_bps: &[f64],
    disk_bps: &D,
    scale: f32,
) {
    let plot = layout.graph_rect;
    if !rect_is_finite(plot) || !plot.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let slots = DOWNLOADS_GRAPH_SAMPLES;
    let net_window = &net_bps[net_bps.len().saturating_sub(slots)..];
    let disk_values = disk_bps.values();
    let disk_offset = disk_values.len().saturating_sub(slots);
    let disk_window = &disk_values[disk_offset..];
    let break_before = |i| disk_bps.break_before(disk_offset + i);
    let net_ceiling = throughput_ceiling(net_window, &[]);
    let disk_ceiling = throughput_ceiling(disk_window, &[]);
    // SVG viewBox is 120.5 x 120, stretched to the plot; GraphBar is one
    // SVG unit wide, not a percentage of a CSS pixel or a rounded UI card.
    let unit_x = plot.width() / (slots as f32 + 0.5);
    let unit_y = plot.height() / 120.0;
    let magnitude = |v: f32| (v * 1.10).min(1.0); // SVG's upper 20 units supply headroom.
    // Preserve the official CSS mask at its normal width. On a short
    // plot these absolute stops otherwise hide *every* observed sample.
    // Scale the mask to the wrapper only when the physical aperture requires
    // it; keep a solid tail for the newest real network/disk samples.
    let fade_start = (138.0 * s).min(plot.width() * 0.58);
    let fade_end = (180.0 * s).min(plot.width() * 0.78).max(fade_start);
    let alpha_at = |x: f32| ((x - plot.left() - fade_start)
        / (fade_end - fade_start).max(f32::EPSILON)).clamp(0.0, 1.0);
    let p = p.with_clip_rect(plot.intersect(p.clip_rect()));

    let net_start_slot = slots - net_window.len();
    for (i, &rate) in net_window.iter().enumerate() {
        // Missing observation occupies a timestamp slot, but it is not
        // a measured zero. Never paint a bar for that slot.
        if !rate.is_finite() || rate < 0.0 { continue; }
        let val = normalized_rate(rate, net_ceiling);
        let x = plot.left() + (net_start_slot + i) as f32 * unit_x;
        let fade = alpha_at(x + unit_x * 0.5);
        let bar_h = magnitude(val) * 100.0 * unit_y;
        if fade <= 0.0 || bar_h < 0.5 {
            continue;
        }
        let bar = safe_rect(pos2(x, plot.bottom() - bar_h), vec2(unit_x, bar_h));
        let col = Color32::from_rgba_unmultiplied(26, 159, 255, (127.5 * fade).round() as u8);
        p.rect_filled(bar, CornerRadius::ZERO, col);
    }

    // DiskGraph occupies the lower 60% of the hero; its 2 CSS px stroke
    // is non-scaling with the SVG viewBox. Align it to the network samples.
    let disk_start_slot = slots - disk_window.len();
    if disk_ceiling.is_finite() && disk_ceiling > 0.0 {
        let observed = |i: usize| disk_window.get(i).is_some_and(|&v| v.is_finite() && v >= 0.0);
        let ink = |fade: f32| Color32::from_rgba_unmultiplied(89, 191, 64, (255.0 * fade).round() as u8);
        let mut prev: Option<Pos2> = None;
        for (i, &rate) in disk_window.iter().enumerate() {
            // Missing values and consecutive Link segments never join.
            // A real sampled zero remains a valid baseline endpoint.
            if !observed(i) {
                prev = None;
                continue;
            }
            if break_before(i) { prev = None; }
            let val = normalized_rate(rate, disk_ceiling);
            let cx = plot.left() + (disk_start_slot as f32 + i as f32 + 0.5) * unit_x;
            let dist = ((magnitude(val) * 1000.0).round() * 0.1 - 1.0).max(0.0);
            let pt = pos2(cx, plot.bottom() - dist * unit_y);
            if let Some(p0) = prev {
                let fade = alpha_at((p0.x + pt.x) * 0.5);
                if fade > 0.0 {
                    p.line_segment([p0, pt], Stroke::new(2.0 * s, ink(fade)));
                }
            } else if disk_window[i] > 0.0 && (!observed(i + 1) || break_before(i + 1)) {
                // Preserve a measured DiskPoint at its sampled position,
                // even when no valid neighboring point can form a stroke.
                let fade = alpha_at(pt.x);
                if fade > 0.0 { p.circle_filled(pt, s, ink(fade)); }
            }
            prev = Some(pt);
        }
    }
}

/// MT-32: 1s linear translateX(-40% -> 200%) with scaleX(.4).
/// Reduced motion keeps a static centered unknown-progress mark, not 0%.
fn preallocating_sweep(track: Rect, now: Option<f64>) -> Rect {
    if !rect_is_finite(track) || !track.is_positive() { return Rect::NOTHING; }
    let offset = now.filter(|t| t.is_finite()).map_or(0.3, |t| -0.4+2.4*t.rem_euclid(1.0) as f32);
    let fill = Rect::from_min_size(pos2(track.left()+track.width()*offset,track.top()),
        vec2(track.width()*0.4,track.height()));
    fill.intersect(track)
}

#[cfg(test)]
mod re9_sweep_tests {
    use super::*;
    #[test]
    fn re9_mt32_sweep_uses_real_clip_period_and_static_unknown_mark() {
        let track=Rect::from_min_size(pos2(10.0,20.0),vec2(100.0,4.0));
        let static_mark=preallocating_sweep(track,None);
        assert!((static_mark.left()-40.0).abs()<0.001 && (static_mark.width()-40.0).abs()<0.001);
        assert_eq!(preallocating_sweep(track,Some(f64::NAN)),static_mark);
        assert!(!preallocating_sweep(track,Some(0.0)).is_positive());
        assert!(!preallocating_sweep(track,Some(0.9)).is_positive());
        let a=preallocating_sweep(track,Some(0.25));
        assert!((a.left()-30.0).abs()<0.001 && (a.width()-40.0).abs()<0.001);
        assert_eq!(a,preallocating_sweep(track,Some(1.25)));
        assert!(track.contains_rect(a));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveNetBarData {
    pub label: String,
    pub bytes_text: String,
    pub fraction: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveDiskBarData {
    pub label: String,
    pub percent: u8,
    pub fraction: f32,
    /// Preparing/preallocating has unknown completion; never show percentage.
    pub indeterminate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveTopSectionData {
    pub net_rate_text: String,
    pub peak_rate_text: String,
    pub disk_rate_text: String,
    pub throttle_text: Option<String>,
    pub net_bar: Option<ActiveNetBarData>,
    pub disk_bar: Option<ActiveDiskBarData>,
    pub fallback_status: Option<String>,
    pub eta_text: Option<String>,
    pub paused: bool,
}

/// Legend strings are already sampled, localized and unit-converted by the
/// active transfer. Never parse, round again, or synthesize a missing rate.
fn download_legend_stats(data: &ActiveTopSectionData) -> [(String, &str); 3] {
    [
        (i18n::steam_loc_upper("#Downloads_Legend_Network", "NETWORK"), &data.net_rate_text),
        (i18n::steam_loc_upper("#Downloads_Stats_PeakRate", "PEAK"), &data.peak_rate_text),
        (i18n::steam_loc_upper("#Downloads_Legend_Disk", "DISK USAGE"), &data.disk_rate_text),
    ]
}

/// The estimate is provided by the current transfer projection. A paused
/// face must never present a lingering estimate, even if a caller retained it.
pub(crate) fn download_eta_readout(data: &ActiveTopSectionData) -> Option<&str> {
    (!data.paused).then_some(data.eta_text.as_deref()).flatten()
        .filter(|text| !text.is_empty())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DownloadTopReadoutNeeds {
    pub legend: bool,
    pub eta: bool,
}

/// Exact read-only copy for the active transfer's existing controller Options.
pub(crate) fn download_legend_readout(data: &ActiveTopSectionData) -> String {
    let [(network, net), (peak, max), (disk, io)] = download_legend_stats(data);
    format!("{network}: {net}\n{peak}: {max}\n{disk}: {io}")
}

fn download_legend_marker(p: &Painter, rect: Rect, network: bool, s: f32) {
    if network {
        paint_bar_graph_icon(p, rect, Color32::from_rgba_unmultiplied(26, 159, 255, 230));
    } else {
        let h = (2.0 * s).max(1.5).min(rect.height());
        let line = safe_rect(pos2(rect.left(), rect.center().y - h * 0.5), vec2(rect.width(), h));
        p.rect_filled(line, CornerRadius::ZERO, STEAM_DOWNLOAD_DISK_GREEN);
    }
}

// Logical advance alone misses the last glyph's right-side overhang. Keep
// both the layout and the ink inside the painter's actual visible bounds.
fn paint_download_legend_row_fits(
    anchor: Pos2,
    align: Align2,
    galley: &egui::Galley,
    visible: Rect,
) -> Option<(Pos2, Rect)> {
    if galley.elided || !visible.is_positive() {
        return None;
    }
    let positioned = |at| {
        let r = align.anchor_size(at, galley.size());
        let origin = r.min - galley.rect.min.to_vec2();
        r.union(galley.mesh_bounds.translate(origin.to_vec2()))
    };
    let bounds = positioned(anchor);
    if bounds.width() > visible.width() || bounds.height() > visible.height() {
        return None;
    }
    let dx = (visible.left() - bounds.left()).max(0.0) + (visible.right() - bounds.right()).min(0.0);
    let dy = (visible.top() - bounds.top()).max(0.0) + (visible.bottom() - bounds.bottom()).min(0.0);
    let at = anchor + vec2(dx, dy);
    let bounds = positioned(at);
    visible.contains_rect(bounds).then_some((at, bounds))
}

/// The original three equal cells stay unchanged when all values fit. On
/// narrow surfaces the same band holds three rows sharing its full width.
/// Measure the actual glyphs, not a character count or viewport breakpoint.
fn paint_download_legend(
    p: &Painter,
    layout: &ActiveTopSectionLayout,
    data: &ActiveTopSectionData,
    s: f32,
) -> bool {
    let stats = download_legend_stats(data);
    let rate_font = w::font_bold(12.0 * s);
    let cells_fit = layout.stat_cells.iter().zip(&stats).all(|(cell, (_, rate))| {
        let icon = (14.0 * s).min(cell.width() * 0.30).min(cell.height() * 0.45);
        let gap = (6.0 * s).min(cell.width() * 0.12);
        let x = if cell.width() < 80.0 * s { cell.left() } else { cell.left() + icon + gap };
        let y = cell.top() + (14.0 * s).min(cell.height() * 0.45) + 2.0 * s;
        let g = p.layout_no_wrap((*rate).to_owned(), rate_font.clone(), STEAM_TEXT_PRIMARY);
        x + g.size().x <= cell.right().min(p.clip_rect().right())
            && x >= p.clip_rect().left()
            && y + g.size().y <= cell.bottom()
    });

    if cells_fit {
        for (i, (cell, (label, rate))) in layout.stat_cells.iter().zip(stats).enumerate() {
            if cell.width() <= 2.0 || cell.height() <= 2.0 {
                continue;
            }
            let cell_p = p.with_clip_rect(cell.intersect(p.clip_rect()));
            let legend = (14.0 * s).min(cell.width() * 0.30).min(cell.height() * 0.45);
            let gap = (6.0 * s).min(cell.width() * 0.12);
            let icon = safe_rect(cell.min, vec2(legend, legend));
            download_legend_marker(&cell_p, icon, i != 2, s);
            let label_x = cell.left() + legend + gap;
            paint::line(&cell_p, pos2(label_x, icon.center().y), Align2::LEFT_CENTER, &label,
                w::font_bold(10.0 * s), STEAM_TEXT_SECONDARY, (cell.right() - label_x).max(1.0));
            let x = if cell.width() < 80.0 * s { cell.left() } else { label_x };
            let y = cell.top() + (14.0 * s).min(cell.height() * 0.45) + 2.0 * s;
            let g = cell_p.layout_no_wrap(rate.to_owned(), rate_font.clone(), STEAM_TEXT_PRIMARY);
            paint::line_galley(&cell_p, pos2(x, y), Align2::LEFT_TOP, rate, g, STEAM_TEXT_PRIMARY);
        }
        return false;
    }

    let band = layout.stat_cells[0].union(layout.stat_cells[2]);
    let left = band.left().max(p.clip_rect().left());
    let right = band.right().min(p.clip_rect().right());
    if right - left <= 2.0 || band.height() <= 3.0 {
        return true;
    }
    let short = [i18n::t!("Network"), i18n::t!("Peak"), i18n::t!("Disk")];
    let h = band.height() / 3.0;
    let mut needs_readout = false;
    for (i, ((full, rate), short)) in stats.into_iter().zip(short).enumerate() {
        let row = Rect::from_min_size(pos2(left, band.top() + i as f32 * h), vec2(right - left, h));
        let row_p = p.with_clip_rect(row.intersect(p.clip_rect()));
        let gap = (4.0 * s).min(row.width() * 0.07);
        let marker = (9.0 * s).min(h * 0.70);
        // Try the full label, the localized short label, then omit the marker
        // if that alone makes the exact number and unit fit.
        let mut fitted = None;
        for size in [12.0_f32, 11.0, 10.0, 9.0, 8.0, 7.5] {
            let rate_g = row_p.layout_no_wrap(rate.to_owned(), w::font_bold(size * s), STEAM_TEXT_PRIMARY);
            if rate_g.size().y > h {
                continue;
            }
            let visible = row_p.clip_rect();
            let Some((rate_at, rate_ink)) =
                paint_download_legend_row_fits(row.right_center(), Align2::RIGHT_CENTER, &rate_g, visible)
            else {
                continue;
            };
            for (label, icon) in [(full.as_str(), true), (short, true), (short, false)] {
                let label_g = row_p.layout_no_wrap(label.to_owned(), w::font_bold(size.min(10.0) * s), STEAM_TEXT_SECONDARY);
                let inset = if icon { marker + gap } else { 0.0 };
                let label_at = row.left_center() + vec2(inset, 0.0);
                let label_visible = Rect::from_min_max(pos2(label_at.x, visible.top()), visible.max).intersect(visible);
                // Give the exact value priority in the last, markerless
                // layout while retaining a real separation from its label.
                let text_gap = if icon { gap } else { gap.min(s) };
                if let Some((label_at, label_ink)) =
                    paint_download_legend_row_fits(label_at, Align2::LEFT_CENTER, &label_g, label_visible)
                    && label_ink.right() + text_gap <= rate_ink.left()
                {
                    fitted = Some((label, label_g, rate_g.clone(), inset, label_at, rate_at));
                    break;
                }
            }
            if fitted.is_some() {
                break;
            }
        }
        if let Some((label, label_g, rate_g, inset, label_at, rate_at)) = fitted {
            if inset > 0.0 {
                let rect = safe_rect(pos2(row.left(), row.center().y - marker * 0.5), vec2(marker, marker));
                download_legend_marker(&row_p, rect, i != 2, s);
            }
            paint::line_galley(&row_p, label_at, Align2::LEFT_CENTER,
                label, label_g, STEAM_TEXT_SECONDARY);
            paint::line_galley(&row_p, rate_at, Align2::RIGHT_CENTER, rate, rate_g, STEAM_TEXT_PRIMARY);
        } else {
            needs_readout = true;
            // No misleading, unitless fragment. The same three exact values
            // remain available via Options even for a heavily clipped band.
            paint::line(&row_p, row.left_center(), Align2::LEFT_CENTER, short,
                w::font_bold(8.0 * s), STEAM_TEXT_SECONDARY, row.width());
        }
    }
    needs_readout
}

/// Paint the official `ActiveItemRightColumn` (`45%` right column inside `240 CSS px` `TopSection`):
/// 1. Strictly 3 legend stats (`#Downloads_Legend_Network`, `#Downloads_Stats_PeakRate`, `#Downloads_Legend_Disk`)
/// 2. Dual stacked Network (`#1A9FFF`) + Disk (`#59BF40`) progress bars
/// 3. Bottom `#Downloads_Time_Remaining` + single `36×36 CSS` SVG icon button (`⏸` / `▶`)
#[cfg(test)]
pub(crate) fn paint_downloads_active_right_column(
    p: &Painter,
    layout: &ActiveTopSectionLayout,
    data: &ActiveTopSectionData,
    action_focused: bool,
    scale: f32,
    preparing_motion: Option<f64>,
) {
    paint_downloads_top_progress(p, layout, data, action_focused, scale, preparing_motion, None);
}

// Preserve the wide single-line face. On narrow layouts try complete wrapped
// galleys within the original ETA lane; the Pause/Play face never moves.
// Return a readout requirement rather than painting a unitless/partial number.
fn paint_download_eta(p: &Painter, lane: Rect, data: &ActiveTopSectionData, s: f32) -> bool {
    let Some(text) = download_eta_readout(data) else { return false; };
    let visible = lane.intersect(p.clip_rect());
    if !rect_is_finite(lane) || !visible.is_positive() || visible.width() <= 4.0 {
        return true;
    }
    let row_p = p.with_clip_rect(visible);
    for size in [12.0_f32, 11.0, 10.0] {
        let font = w::font(size * s);
        for wrapped in [false, true] {
            let galley = if wrapped {
                paint::wrapped_galley(&row_p, text, font.clone(), STEAM_TEXT_SECONDARY, lane.width(), 2)
            } else {
                row_p.layout_no_wrap(text.to_owned(), font.clone(), STEAM_TEXT_SECONDARY)
            };
            if galley.elided { continue; }
            let bounds = Align2::LEFT_CENTER.anchor_size(lane.left_center(), galley.size());
            let origin = bounds.min - galley.rect.min.to_vec2();
            let ink = galley.mesh_bounds.translate(origin.to_vec2());
            if visible.contains_rect(bounds) && visible.contains_rect(ink) {
                paint::line_galley(&row_p, lane.left_center(), Align2::LEFT_CENTER,
                    text, galley, STEAM_TEXT_SECONDARY);
                return false;
            }
        }
    }
    true
}

pub(crate) fn paint_downloads_top_progress(
    p: &Painter,
    layout: &ActiveTopSectionLayout,
    data: &ActiveTopSectionData,
    action_focused: bool,
    scale: f32,
    preparing_motion: Option<f64>,
    paused_percent: Option<u8>,
) -> DownloadTopReadoutNeeds {
    if !rect_is_finite(layout.right_rect) || !layout.right_rect.is_positive() {
        return DownloadTopReadoutNeeds { legend: false, eta: download_eta_readout(data).is_some() };
    }
    let s = clamp_scale(scale);

    let legend_needs_readout = paint_download_legend(p, layout, data, s);

    // 2. Optional throttle notice.
    if let (Some(tr), Some(txt)) = (layout.throttle_rect, data.throttle_text.as_deref())
        && tr.width() > 4.0
    {
        paint::line(
            p,
            tr.left_center(),
            Align2::LEFT_CENTER,
            txt,
            w::font(11.0 * s),
            STEAM_TEXT_SECONDARY,
            tr.width(),
        );
    }

    // 3. Dual stacked ProgressBars (Network + Disk) or fallback status.
    let track_bg = Color32::from_rgba_unmultiplied(103, 112, 123, 90);
    if let (Some(rects), Some(net)) = (layout.net_bar, data.net_bar.as_ref()) {
        let icon_sz = (16.0 * s).min(rects.label_row.height());
        let icon_rect = safe_rect(
            pos2(
                (rects.label_row.right() - icon_sz).max(rects.label_row.left()),
                rects.label_row.center().y - icon_sz * 0.5,
            ),
            vec2(icon_sz, icon_sz),
        );
        paint_download_action_icon(p, icon_rect, DownloadActionIcon::DownloadTray, STEAM_TEXT_PRIMARY);
        let bytes_font = w::font_bold(12.0 * s);
        let bytes_w = paint::text_width(p, &net.bytes_text, bytes_font.clone())
            .min((icon_rect.left() - rects.label_row.left() - 8.0 * s).max(0.0));
        let bytes_right = (icon_rect.left() - 5.0 * s).max(rects.label_row.left());
        if bytes_w > 1.0 {
            paint::line(
                p,
                pos2(bytes_right, rects.label_row.center().y),
                Align2::RIGHT_CENTER,
                &net.bytes_text,
                bytes_font,
                STEAM_TEXT_PRIMARY,
                bytes_w + 2.0,
            );
        }
        let lbl_w = (bytes_right - bytes_w - 8.0 * s - rects.label_row.left()).max(1.0);
        paint::line(
            p,
            rects.label_row.left_center(),
            Align2::LEFT_CENTER,
            &net.label,
            w::font(12.0 * s),
            STEAM_TEXT_PRIMARY,
            lbl_w,
        );
        let bar_r = paint::radius(rects.bar_rect.height() * 0.5);
        p.rect_filled(rects.bar_rect, bar_r, track_bg);
        let frac = if net.fraction.is_finite() { net.fraction.clamp(0.0, 1.0) } else { 0.0 };
        let fill = safe_rect(rects.bar_rect.min, vec2(rects.bar_rect.width() * frac, rects.bar_rect.height()));
        if fill.width() > 0.5 {
            p.rect_filled(fill, bar_r, STEAM_DOWNLOAD_NET_BLUE);
        }
    }

    if let (Some(rects), Some(disk)) = (layout.disk_bar, data.disk_bar.as_ref()) {
        let pct_w = if disk.indeterminate {
            0.0
        } else {
            let pct_str = i18n::steam_loc_args("#DisplayStatus_Percent_Fmt", "%1$s%", &[&disk.percent.to_string()]);
            let pct_font = w::font_bold(12.0 * s);
            let pct_w = paint::text_width(p, &pct_str, pct_font.clone()).min(rects.label_row.width() * 0.30);
            paint::line(p, rects.label_row.right_center(), Align2::RIGHT_CENTER,
                &pct_str, pct_font, STEAM_TEXT_PRIMARY, pct_w + 2.0);
            pct_w
        };
        let lbl_w = (rects.label_row.width() - pct_w - 8.0 * s).max(1.0);
        paint::line(
            p,
            rects.label_row.left_center(),
            Align2::LEFT_CENTER,
            &disk.label,
            w::font(12.0 * s),
            STEAM_TEXT_PRIMARY,
            lbl_w,
        );
        let bar_r = paint::radius(rects.bar_rect.height() * 0.5);
        p.rect_filled(rects.bar_rect, bar_r, track_bg);
        if disk.indeterminate {
            let motion = preparing_motion.filter(|t| t.is_finite()
                && rects.bar_rect.intersect(p.clip_rect()).is_positive()
                && p.opacity() >= 0.999 && !data.paused);
            let fill = preallocating_sweep(rects.bar_rect, motion);
            if fill.is_positive() {
                p.with_clip_rect(rects.bar_rect.intersect(p.clip_rect()))
                    .rect_filled(fill, bar_r, STEAM_DOWNLOAD_DISK_GREEN);
            }
            if motion.is_some() {
                p.ctx().request_repaint_after(std::time::Duration::from_millis(32));
            }
        } else {
            let frac = if disk.fraction.is_finite() { disk.fraction.clamp(0.0, 1.0) } else { 0.0 };
            let fill = safe_rect(rects.bar_rect.min, vec2(rects.bar_rect.width() * frac, rects.bar_rect.height()));
            if fill.width() > 0.5 {
                p.rect_filled(fill, bar_r, STEAM_DOWNLOAD_DISK_GREEN);
            }
        }
    }

    if layout.net_bar.is_none()
        && layout.disk_bar.is_none()
        && let Some(status) = data.fallback_status.as_deref()
        && layout.fallback_status_rect.width() > 4.0
    {
        let band = layout.fallback_status_rect;
        if let Some(pct) = paused_percent.filter(|_| data.paused) {
            // Reuse the compact Fe track, not the active network/disk painters.
            let compact = safe_rect(pos2((band.right() - 217.0 * s).max(band.left()), band.top()),
                vec2(band.width().min(217.0 * s), band.height()));
            paint_downloads_paused_mini_bar(p, compact, status, pct, action_focused, s);
        } else {
            paint::line(p, band.left_center(), Align2::LEFT_CENTER, status, w::font(13.0 * s),
                STEAM_TEXT_PRIMARY, band.width());
        }
    }

    // 4. Bottom row: `#Downloads_Time_Remaining` + ONLY a single `36×36 CSS` SVG icon button.
    let eta_needs_readout = paint_download_eta(p, layout.eta_rect, data, s);
    if layout.action_btn.is_positive() {
        let (fill, ink) = if action_focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (DOWNLOADS_FOCUS_ROW_BG, STEAM_TEXT_PRIMARY)
        };
        p.rect_filled(layout.action_btn, paint::radius(2.0 * s), fill);
        let icon_inset = (layout.action_btn.width() * (8.0 / 36.0)).max(2.0);
        let icon_rect = layout.action_btn.shrink(icon_inset);
        let icon = if data.paused {
            DownloadActionIcon::Play
        } else {
            DownloadActionIcon::Pause
        };
        paint_download_action_icon(p, icon_rect, icon, ink);
    }
    DownloadTopReadoutNeeds { legend: legend_needs_readout, eta: eta_needs_readout }
}

/// Paint the official right-column paused mini-progress bar (`Fe` in `sp.js:14031200`,
/// `sp.css` `_1_uxK_0wz2NWDqpHB-os-Z` + `_2XedpgsgZ3gMAUuPRtnfld`) inside `x = 1052.5, w = 217 CSS`.
pub(crate) fn paint_downloads_paused_mini_bar(
    p: &Painter,
    rect: Rect,
    label: &str,
    percent: u8,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let pct_clamped = percent.min(100);
    let pct_str = i18n::steam_loc_args("#DisplayStatus_Percent_Fmt", "%1$s%", &[&pct_clamped.to_string()]);
    let font = w::font_bold(12.0 * s);
    let text_ink = if focused { STEAM_TEXT_PRIMARY } else { STEAM_TEXT_MUTED };
    let label_y = rect.center().y - 6.0 * s;
    let pct_w = paint::text_width(p, &pct_str, font.clone()).min(rect.width() * 0.35);
    paint::line(
        p,
        pos2(rect.right(), label_y),
        Align2::RIGHT_CENTER,
        &pct_str,
        font.clone(),
        text_ink,
        pct_w + 2.0,
    );
    let lbl_w = (rect.width() - pct_w - 8.0 * s).max(1.0);
    paint::line(
        p,
        pos2(rect.left(), label_y),
        Align2::LEFT_CENTER,
        label,
        font,
        text_ink,
        lbl_w,
    );

    let bar_h = (4.0 * s).max(2.0);
    let bar_rect = safe_rect(pos2(rect.left(), rect.center().y + 6.0 * s), vec2(rect.width(), bar_h));
    let bar_r = paint::radius(bar_h * 0.5);
    p.rect_filled(bar_rect, bar_r, Color32::from_rgba_unmultiplied(103, 112, 123, 90));
    let fill_w = bar_rect.width() * (f32::from(pct_clamped) / 100.0);
    if fill_w > 0.5 {
        let fill_col = if focused { STEAM_TEXT_MUTED } else { Color32::from_rgb(0x67, 0x70, 0x7b) };
        p.rect_filled(safe_rect(bar_rect.min, vec2(fill_w, bar_rect.height())), bar_r, fill_col);
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueRowLayout {
    pub container: Rect,
    pub art_rect: Rect,
    pub text_rect: Rect,
    pub action_rect: Rect,
}

/// Compute a single compact SteamOS download queue row (`h = 83 CSS`,
/// sharp `136×63.5 CSS` header cover, right square `36×36 CSS` action target
/// floored at `MIN_INTERACTIVE_HEIGHT`).
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn layout_download_queue_row(container: Rect, scale: f32) -> QueueRowLayout {
    let s = clamp_scale(scale);
    let container = safe_rect(container.min, container.size());
    let pad_x = (12.0 * s).min(container.width() * 0.15);
    let pad_y = (9.5 * s).min(container.height() * 0.25);
    let inner = safe_rect(
        container.min + vec2(pad_x, pad_y),
        vec2(container.width() - 2.0 * pad_x, container.height() - 2.0 * pad_y),
    );
    let target_art_h = (DOWNLOADS_ART_HEIGHT_CSS * s).min(inner.height());
    let target_art_w = (DOWNLOADS_ART_WIDTH_CSS * s).min(inner.width() * 0.30);
    let art_aspect = DOWNLOADS_ART_WIDTH_CSS / DOWNLOADS_ART_HEIGHT_CSS;
    let (art_w, art_h) = if target_art_h * art_aspect <= target_art_w {
        (target_art_h * art_aspect, target_art_h)
    } else {
        (target_art_w, (target_art_w / art_aspect).min(inner.height()))
    };
    let art_rect = safe_rect(
        pos2(inner.left(), inner.center().y - art_h * 0.5),
        vec2(art_w, art_h),
    );

    let act_h = (DOWNLOADS_ACTION_BTN_CSS * s)
        .max(MIN_INTERACTIVE_HEIGHT)
        .min(inner.height());
    let act_w = act_h.min((inner.width() * 0.25).max(0.0));
    let action_rect = safe_rect(
        pos2(
            (inner.right() - act_w).max(art_rect.right()),
            inner.center().y - act_h * 0.5,
        ),
        vec2(act_w.min((inner.right() - art_rect.right()).max(0.0)), act_h),
    );

    let text_gap = (24.0 * s).min((action_rect.left() - art_rect.right()).max(0.0) * 0.35);
    let text_left = (art_rect.right() + text_gap).min(action_rect.left());
    let text_right = (action_rect.left() - pad_x).max(text_left);
    let text_rect = safe_rect(
        pos2(text_left, inner.top()),
        vec2((text_right - text_left).max(0.0), inner.height()),
    );

    QueueRowLayout {
        container,
        art_rect,
        text_rect,
        action_rect,
    }
}

/// Paint a SteamOS Downloads section header:
/// `20 CSS` regular white title + `16 CSS` `#8B929A` inner-spaced `( {n} )` count +
/// `2 CSS` hairline rule (`rgba(103,112,123,0.30)`) + optional right-aligned status
/// or reserved width for `#Downloads_RemoveAll`.
pub(crate) fn paint_download_section_header_reserved(
    p: &Painter,
    rect: Rect,
    title: &str,
    count: Option<usize>,
    right_status: Option<&str>,
    right_reserve_w: f32,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let title_font = w::font(20.0 * s);
    let title_w = paint::text_width(p, title, title_font.clone()).min(rect.width() * 0.68);
    paint::line(
        p,
        rect.left_center(),
        Align2::LEFT_CENTER,
        title,
        title_font,
        STEAM_TEXT_PRIMARY,
        title_w + 2.0,
    );

    let mut rule_left = rect.left() + title_w + 10.0 * s;
    if let Some(n) = count {
        let count_str = format_download_section_count(n);
        let count_font = w::font_medium(16.0 * s);
        let count_w = paint::text_width(p, &count_str, count_font.clone());
        if rule_left + count_w < rect.right() {
            paint::line(
                p,
                pos2(rule_left, rect.center().y),
                Align2::LEFT_CENTER,
                &count_str,
                count_font,
                STEAM_TEXT_MUTED,
                count_w + 2.0,
            );
            rule_left += count_w + 12.0 * s;
        }
    }

    let mut rule_right = rect.right();
    if right_reserve_w > 0.0 {
        rule_right = (rect.right() - right_reserve_w - 12.0 * s).max(rule_left);
    } else if let Some(status) = right_status.filter(|s| !s.is_empty()) {
        let status_font = w::font_bold(12.0 * s);
        let status_w = paint::text_width(p, status, status_font.clone()).min(rect.width() * 0.32);
        paint::line(
            p,
            rect.right_center(),
            Align2::RIGHT_CENTER,
            status,
            status_font,
            STEAM_TEXT_MUTED,
            status_w + 2.0,
        );
        rule_right = (rect.right() - status_w - 12.0 * s).max(rule_left);
    }

    if rule_right > rule_left + 8.0 * s {
        let rule_h = (2.0 * s).max(1.0);
        let rule_rect = Rect::from_min_size(
            pos2(rule_left, rect.center().y - rule_h * 0.5),
            vec2(rule_right - rule_left, rule_h),
        );
        p.rect_filled(rule_rect, CornerRadius::ZERO, DOWNLOADS_SECTION_RULE_COLOR);
    }
}

#[cfg(test)]
pub(crate) fn paint_download_section_header(
    p: &Painter,
    rect: Rect,
    title: &str,
    count: Option<usize>,
    right_status: Option<&str>,
    scale: f32,
) {
    paint_download_section_header_reserved(p, rect, title, count, right_status, 0.0, scale);
}

// ---------------------------------------------------------------------------
// 2. Friends & Chat Page
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FriendStatus {
    InGame,
    Online,
    Offline,
}

impl FriendStatus {
    /// Exact SteamOS Game Mode status accent color.
    pub(crate) fn accent_color(self) -> Color32 {
        match self {
            Self::InGame => STEAM_FRIEND_IN_GAME,   // #90ba3c
            Self::Online => STEAM_FRIEND_ONLINE,    // #57cbde
            Self::Offline => STEAM_FRIEND_OFFLINE,  // #898989
        }
    }

    pub(crate) fn section_label(self) -> &'static str {
        match self {
            Self::InGame => i18n::t!("In-Game"),
            Self::Online => i18n::t!("Online"),
            Self::Offline => i18n::t!("Offline"),
        }
    }
}

/// Format the name from known profile and nickname fields. Only an accepted
/// friendship can expose its private nickname. The preference changes the
/// label, not the identity or the existing search fields.
pub(crate) fn friend_display_name(
    persona: &model::Persona,
    is_friend: bool,
    show_nickname_parens: bool,
) -> String {
    let profile = Some(persona.name.as_str()).filter(|name| !name.trim().is_empty());
    let nickname = persona.nickname.as_deref()
        .filter(|name| is_friend && !name.trim().is_empty());
    match (profile, nickname) {
        (Some(name), Some(alias)) if show_nickname_parens && name.trim() != alias.trim() => {
            format!("{name} ({alias})")
        }
        (_, Some(alias)) => alias.to_owned(),
        (Some(name), None) => name.to_owned(),
        (None, None) => persona.steam_id.to_string(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FriendEntryView {
    pub name: String,
    pub status: FriendStatus,
    pub activity: String,
    pub last_preview: Option<String>,
    pub unread_count: u32,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FriendSectionSpec {
    pub status: FriendStatus,
    pub collapsed: bool,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatMessageView {
    pub body: String,
    pub timestamp: String,
    #[cfg(test)]
    pub outgoing: bool,
}

/// Apply privacy redaction to a chat preview or bubble body.
pub(crate) fn redact_preview(text: &str, privacy_mode: bool) -> String {
    if privacy_mode && !text.is_empty() {
        i18n::tr(PRIVACY_REDACTED_PLACEHOLDER).to_owned()
    } else {
        text.to_owned()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FriendRowLayout {
    pub container: Rect,
    pub avatar_rect: Rect,
    pub text_rect: Rect,
    pub badge_rect: Option<Rect>,
}

pub(crate) fn native_friend_row_height(scale: f32, compact: bool) -> f32 {
    ((if compact { 44.0 } else { 60.0 }) * scale).max(if compact {
        paint::MIN_HIT_TARGET_PX
    } else {
        paint::MIN_HIT_TARGET_PX.max(48.0)
    })
}

/// Row geometry is derived from the very rectangle registered for controller
/// focus, view scrolling, and visible pointer/touch interaction.
pub(crate) fn native_friend_row_layout(
    container: Rect, scale: f32, compact: bool,
) -> FriendRowLayout {
    let inset = ((if compact { 6.0 } else { 8.0 }) * scale)
        .min(container.width() * 0.12).min(container.height() * 0.25);
    let height = (container.height() - 2.0 * inset).max(0.0);
    let width = (container.width() - 2.0 * inset).max(0.0);
    let avatar = height.min(width * 0.36);
    let badge = ((if compact { 18.0 } else { 24.0 }) * scale).min(height).min(width * 0.25);
    let avatar_rect = Rect::from_min_size(
        pos2(container.left() + inset, container.center().y - avatar * 0.5),
        vec2(avatar, avatar),
    );
    let badge_rect = Rect::from_min_size(
        pos2(container.right() - inset - badge, container.center().y - badge * 0.5),
        vec2(badge, badge),
    );
    let gap = ((if compact { 10.0 } else { 14.0 }) * scale).min(width * 0.1);
    let text_left = avatar_rect.right() + gap;
    let text_right = (badge_rect.left() - gap).max(text_left);
    let text_rect = Rect::from_min_max(
        pos2(text_left, container.top() + inset),
        pos2(text_right, container.bottom() - inset),
    );
    FriendRowLayout { container, avatar_rect, text_rect, badge_rect: Some(badge_rect) }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FriendSectionLayout {
    pub status: FriendStatus,
    pub collapsed: bool,
    pub header_rect: Rect,
    pub rows: Vec<FriendRowLayout>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChatBubbleLayout {
    pub bubble_rect: Rect,
    pub outgoing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FriendsChatLayout {
    #[cfg(test)]
    pub bounds: Rect,
    #[cfg(test)]
    pub roster_rect: Rect,
    pub chat_rect: Rect,
    pub chat_header_rect: Rect,
    pub chat_messages_rect: Rect,
    pub chat_input_rect: Rect,
    #[cfg(test)]
    pub sections: Vec<FriendSectionLayout>,
    pub bubbles: Vec<ChatBubbleLayout>,
}

/// Compute layout for the split Friends roster (collapsible `游戏中` / `在线` / `离线` sections)
/// and Steam-style chat bubble thread.
#[cfg(test)]
pub(crate) fn layout_friends_chat_page(
    bounds: Rect,
    section_specs: &[FriendSectionSpec],
    messages: &[ChatMessageView],
    privacy_mode: bool,
    scale: f32,
) -> FriendsChatLayout {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let pad = (20.0 * s).min(bounds.width() * 0.12).min(bounds.height() * 0.12);
    let inner = safe_rect(
        bounds.min + vec2(pad, pad),
        vec2(bounds.width() - 2.0 * pad, bounds.height() - 2.0 * pad),
    );

    let col_gap = (16.0 * s).min(inner.width() * 0.10);
    let roster_w = (inner.width() * 0.34)
        .clamp(0.0, (inner.width() - col_gap).max(0.0));
    let roster_rect = safe_rect(inner.min, vec2(roster_w, inner.height()));
    let chat_left = (roster_rect.right() + col_gap).min(inner.right());
    let chat_rect = safe_rect(
        pos2(chat_left, inner.top()),
        vec2((inner.right() - chat_left).max(0.0), inner.height()),
    );

    // Collapsible friend sections inside roster_rect.
    let rpad = (10.0 * s).min(roster_rect.width() * 0.15);
    let r_left = roster_rect.left() + rpad;
    let r_w = (roster_rect.width() - 2.0 * rpad).max(0.0);
    let mut ry = roster_rect.top() + rpad;
    let mut sections = Vec::with_capacity(section_specs.len());

    for spec in section_specs {
        let header_h = 32.0 * s;
        let header_rect = safe_rect(pos2(r_left, ry), vec2(r_w, header_h));
        ry = header_rect.bottom() + 6.0 * s;

        let mut rows = Vec::new();
        if !spec.collapsed {
            let row_h = 56.0 * s;
            let row_gap = 6.0 * s;
            for _ in 0..spec.count {
                let container = safe_rect(pos2(r_left, ry), vec2(r_w, row_h));
                let ip = (8.0 * s).min(container.width() * 0.15).min(container.height() * 0.25);
                let av_size = (container.height() - 2.0 * ip).max(0.0).min(container.width() * 0.30);
                let avatar_rect = safe_rect(
                    pos2(container.left() + ip, container.center().y - av_size * 0.5),
                    vec2(av_size, av_size),
                );
                let badge_size = (22.0 * s).min(container.height() - 2.0 * ip).max(0.0);
                let badge_rect = if container.width() > av_size + badge_size + 4.0 * ip {
                    Some(safe_rect(
                        pos2(
                            container.right() - ip - badge_size,
                            container.center().y - badge_size * 0.5,
                        ),
                        vec2(badge_size, badge_size),
                    ))
                } else {
                    None
                };
                let text_left = (avatar_rect.right() + ip).min(container.right());
                let text_right = badge_rect
                    .map(|b| (b.left() - ip).max(text_left))
                    .unwrap_or((container.right() - ip).max(text_left));
                let text_rect = safe_rect(
                    pos2(text_left, container.top() + ip),
                    vec2((text_right - text_left).max(0.0), (container.height() - 2.0 * ip).max(0.0)),
                );
                rows.push(FriendRowLayout {
                    container,
                    avatar_rect,
                    text_rect,
                    badge_rect,
                });
                ry = container.bottom() + row_gap;
            }
        }
        ry += 8.0 * s;
        sections.push(FriendSectionLayout {
            status: spec.status,
            collapsed: spec.collapsed,
            header_rect,
            rows,
        });
    }

    // Chat pane: header + messages + input bar.
    let cpad = (14.0 * s).min(chat_rect.width() * 0.15).min(chat_rect.height() * 0.15);
    let c_inner = safe_rect(
        chat_rect.min + vec2(cpad, cpad),
        vec2(chat_rect.width() - 2.0 * cpad, chat_rect.height() - 2.0 * cpad),
    );
    let header_h = (48.0 * s).min(c_inner.height() * 0.30);
    let input_h = (MIN_INTERACTIVE_HEIGHT * s)
        .max(MIN_INTERACTIVE_HEIGHT)
        .min((c_inner.height() - header_h).max(0.0));
    let v_gap = (10.0 * s).min((c_inner.height() - header_h - input_h).max(0.0) * 0.25);

    let chat_header_rect = safe_rect(c_inner.min, vec2(c_inner.width(), header_h));
    let chat_input_rect = safe_rect(
        pos2(c_inner.left(), (c_inner.bottom() - input_h).max(chat_header_rect.bottom())),
        vec2(c_inner.width(), input_h),
    );
    let msg_top = (chat_header_rect.bottom() + v_gap).min(chat_input_rect.top());
    let msg_bottom = (chat_input_rect.top() - v_gap).max(msg_top);
    let chat_messages_rect = safe_rect(
        pos2(c_inner.left(), msg_top),
        vec2(c_inner.width(), (msg_bottom - msg_top).max(0.0)),
    );

    // Steam-style chat bubbles (incoming left-aligned, outgoing right-aligned).
    let mut bubbles = Vec::with_capacity(messages.len());
    let max_bubble_w = (chat_messages_rect.width() * 0.72).max(0.0);
    let min_bubble_w = (120.0 * s).min(max_bubble_w);
    let mut by = chat_messages_rect.top();
    let bubble_gap = 10.0 * s;
    for msg in messages {
        let display_text = redact_preview(&msg.body, privacy_mode);
        let char_count = display_text.chars().count().max(1);
        let est_w = (char_count as f32 * 9.5 * s + 36.0 * s).clamp(min_bubble_w, max_bubble_w);
        let chars_per_line = ((est_w - 24.0 * s) / (9.0 * s).max(1.0)).floor().max(8.0) as usize;
        let line_count = char_count.div_ceil(chars_per_line).clamp(1, 6);
        let bubble_h = 24.0 * s + line_count as f32 * 20.0 * s;

        let row_rect = safe_rect(
            pos2(chat_messages_rect.left(), by),
            vec2(chat_messages_rect.width(), bubble_h),
        );
        let bx = if msg.outgoing {
            (row_rect.right() - est_w).max(row_rect.left())
        } else {
            row_rect.left()
        };
        let bubble_rect = safe_rect(pos2(bx, row_rect.top()), vec2(est_w, bubble_h));
        bubbles.push(ChatBubbleLayout {
            bubble_rect,
            outgoing: msg.outgoing,
        });
        by = row_rect.bottom() + bubble_gap;
    }

    FriendsChatLayout {
        bounds,
        roster_rect,
        chat_rect,
        chat_header_rect,
        chat_messages_rect,
        chat_input_rect,
        sections,
        bubbles,
    }
}

/// Paint an interactive SteamOS `CollapsableFriendGroupRow` (`sp.js@13398`):
/// flat `#1A1C21` / `#FFFFFF` focus-inverted group header with vector chevron,
/// status-colored title + `(count)`, and subtle collapse/expand indicator.
pub(crate) fn paint_collapsable_friend_group_row(
    p: &Painter,
    rect: Rect,
    status: FriendStatus,
    member_count: usize,
    collapsed: bool,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let (bg, title_ink, count_ink) = if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK, SpPalette::GREYNEUTRAL_6)
    } else {
        (SpPalette::GREYNEUTRAL_4, status.accent_color(), SpPalette::GREYNEUTRAL_11)
    };
    p.rect_filled(rect, CornerRadius::ZERO, bg);
    if !focused {
        p.line_segment(
            [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
            Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
        );
    }

    let pad_x = 14.0 * s;
    let chevron_size = 9.0 * s;
    let chevron_center = pos2(rect.left() + pad_x + chevron_size * 0.5, rect.center().y);
    paint::chevron_triangle(p, chevron_center, chevron_size, !collapsed, title_ink);

    let title_x = rect.left() + pad_x + chevron_size + 10.0 * s;
    let title = status.section_label();
    let title_font = w::font_bold(14.5 * s);
    let count_str = format!("({member_count})");
    let count_font = w::font_semibold(13.0 * s);
    let count_w = paint::text_width(p, &count_str, count_font.clone());
    let right_hint_w = 18.0 * s;
    let max_title_w = (rect.right() - pad_x - right_hint_w - count_w - 10.0 * s - title_x).max(1.0);
    let title_w = paint::text_width(p, title, title_font.clone()).min(max_title_w);
    paint::line(
        p,
        pos2(title_x, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        title_font,
        title_ink,
        title_w + 2.0,
    );
    let count_x = title_x + title_w + 8.0 * s;
    if count_x + count_w < rect.right() - pad_x {
        paint::line(
            p,
            pos2(count_x, rect.center().y),
            Align2::LEFT_CENTER,
            &count_str,
            count_font,
            count_ink,
            count_w + 2.0,
        );
    }

    // Crisp vector minus/plus collapse toggle indicator on the right edge.
    let cx = rect.right() - pad_x - 6.0 * s;
    let cy = rect.center().y;
    let half = 4.5 * s;
    let toggle_stroke = Stroke::new((1.5 * s).max(1.0), count_ink);
    p.line_segment([pos2(cx - half, cy), pos2(cx + half, cy)], toggle_stroke);
    if collapsed {
        p.line_segment([pos2(cx, cy - half), pos2(cx, cy + half)], toggle_stroke);
    }
}

/// Paint one collapsible friends section (`游戏中` / `在线` / `离线`).
pub(crate) fn paint_friend_section(
    p: &Painter,
    layout: &FriendSectionLayout,
    entries: &[FriendEntryView],
    privacy_mode: bool,
    focused_row: Option<usize>,
    scale: f32,
) {
    paint_friend_section_window(p, layout, entries, entries.len(), privacy_mode, focused_row, scale);
}

/// Paint only the supplied viewport rows; the header still describes the whole group.
pub(crate) fn paint_friend_section_window(
    p: &Painter,
    layout: &FriendSectionLayout,
    entries: &[FriendEntryView],
    total_members: usize,
    privacy_mode: bool,
    focused_row: Option<usize>,
    scale: f32,
) {
    paint_native_friend_section_window(
        p, layout, entries, total_members, privacy_mode, focused_row, scale, false,
    );
}

pub(crate) fn paint_native_friend_section_window(
    p: &Painter,
    layout: &FriendSectionLayout,
    entries: &[FriendEntryView],
    total_members: usize,
    privacy_mode: bool,
    focused_row: Option<usize>,
    scale: f32,
    compact: bool,
) {
    let s = clamp_scale(scale);
    let accent = layout.status.accent_color();
    let clip = p.clip_rect();
    if layout.header_rect.intersect(clip).is_positive() {
        let chevron_size = 9.0 * s;
        let chevron_center = pos2(
            layout.header_rect.left() + chevron_size * 0.5,
            layout.header_rect.center().y,
        );
        paint::chevron_triangle(p, chevron_center, chevron_size, !layout.collapsed, accent);
        let text_offset = chevron_size + 8.0 * s;
        let header_label = format!("{} ({})", layout.status.section_label(), total_members);

        paint::line(
            p,
            pos2(
                layout.header_rect.left() + text_offset,
                layout.header_rect.center().y,
            ),
            Align2::LEFT_CENTER,
            &header_label,
            w::font_bold(15.0 * s),
            accent,
            (layout.header_rect.width() - text_offset).max(1.0),
        );
    }

    if layout.collapsed {
        return;
    }

    for (idx, (row, entry)) in layout.rows.iter().zip(entries.iter()).enumerate() {
        if !row.container.intersect(clip).is_positive() {
            continue;
        }
        let p = &p.with_clip_rect(row.container.intersect(clip));
        let focused = focused_row == Some(idx);
        let bg = if focused {
            SpPalette::FOCUS_BG
        } else {
            SpPalette::GREYNEUTRAL_6
        };
        p.rect_filled(row.container, CornerRadius::ZERO, bg);
        if !focused {
            p.line_segment(
                [pos2(row.container.left(), row.container.bottom()), pos2(row.container.right(), row.container.bottom())],
                Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
            );
        }

        // Square SteamOS avatar tile with exact Steam status accent border.
        let av_r = paint::radius(2.0 * s);
        p.rect(
            row.avatar_rect,
            av_r,
            STEAM_BG_DEEP,
            Stroke::new((2.5 * s).max(1.5), entry.status.accent_color()),
            StrokeKind::Inside,
        );

        let name_ink = if focused { SpPalette::FOCUS_INK } else { entry.status.accent_color() };
        let sub_ink = if focused { SpPalette::GREYNEUTRAL_6 } else { STEAM_TEXT_SECONDARY };
        if row.text_rect.width() > 4.0 {
            let text_p = &p.with_clip_rect(row.text_rect.intersect(p.clip_rect()));
            paint::line(
                text_p,
                row.text_rect.left_top(),
                Align2::LEFT_TOP,
                &entry.name,
                w::font_semibold((if compact { 14.0 } else { 15.0 }) * s),
                name_ink,
                row.text_rect.width(),
            );
            let sub = match &entry.last_preview {
                Some(preview) if !preview.is_empty() => redact_preview(preview, privacy_mode),
                _ => entry.activity.clone(),
            };
            paint::line(
                text_p,
                pos2(row.text_rect.left(), row.text_rect.top() + (if compact { 16.0 } else { 21.0 }) * s),
                Align2::LEFT_TOP,
                &sub,
                w::font((if compact { 11.0 } else { 12.5 }) * s),
                sub_ink,
                row.text_rect.width(),
            );
        }

        if let Some(badge_rect) = row.badge_rect
            && entry.unread_count > 0
            && badge_rect.width() > 2.0
        {
            p.circle_filled(badge_rect.center(), badge_rect.height() * 0.5, STEAM_DOWNLOAD_NET_BLUE);
            let count_txt = if entry.unread_count > 99 {
                "99+".to_owned()
            } else {
                entry.unread_count.to_string()
            };
            paint::line(
                p,
                badge_rect.center(),
                Align2::CENTER_CENTER,
                &count_txt,
                w::font_bold(11.0 * s),
                Color32::WHITE,
                badge_rect.width(),
            );
        }
    }
}

/// Paint the Steam-style chat bubble thread (with optional privacy redaction).
pub(crate) fn paint_chat_bubbles(
    p: &Painter,
    layout: &FriendsChatLayout,
    messages: &[ChatMessageView],
    peer_name: &str,
    peer_status: FriendStatus,
    privacy_mode: bool,
    scale: f32,
) {
    let s = clamp_scale(scale);
    p.rect_filled(layout.chat_rect, CornerRadius::ZERO, STEAM_BG_DEEP);

    // Chat header.
    if layout.chat_header_rect.width() > 4.0 && layout.chat_header_rect.height() > 4.0 {
        let status_dot_r = 5.0 * s;
        let dot_center = pos2(
            layout.chat_header_rect.left() + status_dot_r,
            layout.chat_header_rect.center().y,
        );
        p.circle_filled(dot_center, status_dot_r, peer_status.accent_color());
        paint::line(
            p,
            pos2(dot_center.x + 12.0 * s, layout.chat_header_rect.center().y),
            Align2::LEFT_CENTER,
            peer_name,
            w::font_bold(18.0 * s),
            STEAM_TEXT_PRIMARY,
            (layout.chat_header_rect.width() - 24.0 * s).max(1.0),
        );
    }

    // Clipped message area.
    let clip_p = p.with_clip_rect(layout.chat_messages_rect.intersect(p.clip_rect()));
    for (bubble, msg) in layout.bubbles.iter().zip(messages.iter()) {
        let fill = if bubble.outgoing {
            STEAM_BUBBLE_OUTGOING
        } else {
            STEAM_BUBBLE_INCOMING
        };
        let br = paint::radius(10.0 * s);
        clip_p.rect_filled(bubble.bubble_rect, br, fill);

        let bpad = 10.0 * s;
        let text_w = (bubble.bubble_rect.width() - 2.0 * bpad).max(1.0);
        let body = redact_preview(&msg.body, privacy_mode);
        let body_color = if privacy_mode {
            STEAM_TEXT_MUTED
        } else {
            STEAM_TEXT_PRIMARY
        };
        paint::wrapped(
            &clip_p,
            pos2(bubble.bubble_rect.left() + bpad, bubble.bubble_rect.top() + 6.0 * s),
            &body,
            w::font(14.0 * s),
            body_color,
            text_w,
            6,
        );
        paint::line(
            &clip_p,
            pos2(bubble.bubble_rect.right() - bpad, bubble.bubble_rect.bottom() - 6.0 * s),
            Align2::RIGHT_BOTTOM,
            &msg.timestamp,
            w::font(11.0 * s),
            STEAM_TEXT_MUTED,
            text_w,
        );
    }

    // Input bar placeholder.
    if layout.chat_input_rect.width() > 4.0 && layout.chat_input_rect.height() > 4.0 {
        let ir = paint::radius(8.0 * s);
        p.rect_filled(layout.chat_input_rect, ir, STEAM_BG_DEEP);
        p.rect_stroke(layout.chat_input_rect, ir, Stroke::new(1.0, STEAM_BORDER_SUBTLE), StrokeKind::Inside);
        let hint = if privacy_mode {
            i18n::t!("Privacy mode on · Press A to type")
        } else {
            i18n::t!("Press A to send a message…")
        };
        paint::line(
            p,
            pos2(layout.chat_input_rect.left() + 12.0 * s, layout.chat_input_rect.center().y),
            Align2::LEFT_CENTER,
            hint,
            w::font(14.0 * s),
            STEAM_TEXT_MUTED,
            (layout.chat_input_rect.width() - 24.0 * s).max(1.0),
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Media / Screenshots Gallery
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MediaItemView {
    pub title: String,
    pub game_name: String,
    pub timestamp: String,
    pub clip_duration: Option<String>,
    pub local_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MediaFilterState {
    pub selected_game: Option<String>,
    pub dropdown_open: bool,
    pub total_matching: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MediaTileLayout {
    #[cfg(test)]
    pub index: usize,
    #[cfg(test)]
    pub row: usize,
    #[cfg(test)]
    pub col: usize,
    pub rect: Rect,
    pub local_badge_rect: Rect,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MediaGalleryLayout {
    pub bounds: Rect,
    pub header_rect: Rect,
    pub filter_pill_rect: Rect,
    pub grid_rect: Rect,
    pub tiles: Vec<MediaTileLayout>,
    pub content_height: f32,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MediaViewMode {
    #[default]
    Grid,
    List,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MediaListRowLayout {
    #[cfg(test)]
    pub index: usize,
    pub container: Rect,
    pub left_card: Rect,
    pub right_card: Rect,
    pub thumb_rect: Rect,
    pub local_badge_rect: Rect,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MediaListLayout {
    pub bounds: Rect,
    pub rows: Vec<MediaListRowLayout>,
    pub content_height: f32,
}

/// Official `tb1d1.media.grid` direct 4-column `316.5×176` (`r=0px`) grid starting
/// immediately at `y = bounds.top() + 16 CSS px` (`56 CSS px` beneath the `40px` Header)
/// with zero inline top control bars.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn layout_media_grid_direct(
    bounds: Rect,
    item_count: usize,
    scale: f32,
) -> Vec<MediaTileLayout> {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let pad_x = (MEDIA_GRID_PAD_X_CSS * s).min(bounds.width() * 0.12);
    let content_w = (bounds.width() - 2.0 * pad_x).max(0.0);
    let left = bounds.left() + pad_x;
    let grid_top = bounds.top() + MEDIA_GRID_TOP_OFFSET_CSS * s;
    let col_gap = (MEDIA_GRID_COLUMN_GAP_CSS * s).min(content_w * 0.06);
    let row_gap = MEDIA_GRID_GAP_CSS * s;
    let cols = MEDIA_GRID_COLUMNS;
    let tile_w = ((content_w - (cols - 1) as f32 * col_gap) / cols as f32)
        .clamp(0.0, MEDIA_TILE_REF_W_CSS * s);
    let tile_h = tile_w / MEDIA_TILE_ASPECT;

    let mut tiles = Vec::with_capacity(item_count);
    for idx in 0..item_count {
        let row = idx / cols;
        let col = idx % cols;
        let x = left + col as f32 * (tile_w + col_gap);
        let y = grid_top + row as f32 * (tile_h + row_gap);
        let rect = safe_rect(pos2(x, y), vec2(tile_w, tile_h));

        let bpad = (8.0 * s).min(rect.width() * 0.15).min(rect.height() * 0.15);
        let badge_w = (62.0 * s).min((rect.width() - 2.0 * bpad).max(0.0));
        let badge_h = (22.0 * s).min((rect.height() - 2.0 * bpad).max(0.0));
        let local_badge_rect = safe_rect(
            pos2(
                (rect.right() - bpad - badge_w).max(rect.left()),
                (rect.top() + bpad).min(rect.bottom()),
            ),
            vec2(badge_w, badge_h),
        );
        tiles.push(MediaTileLayout {
            #[cfg(test)]
            index: idx,
            #[cfg(test)]
            row,
            #[cfg(test)]
            col,
            rect,
            local_badge_rect,
        });
    }
    tiles
}

/// Compute layout for a single SteamOS Dual-Card Media List row (`h = 123 CSS`, `2:1` split,
/// `144×80 CSS` thumbnail on the right card).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn layout_media_list_single_row(container: Rect, scale: f32) -> MediaListRowLayout {
    let s = clamp_scale(scale);
    let container = safe_rect(container.min, container.size());
    let content_w = container.width().max(0.0);
    let card_gap = (MEDIA_LIST_CARD_GAP_CSS * s).min(content_w * 0.10);
    let usable_w = (content_w - card_gap).max(0.0);
    let left_w = usable_w * (2.0 / 3.0);
    let right_w = (usable_w - left_w).max(0.0);
    let left_card = safe_rect(container.min, vec2(left_w, container.height()));
    let right_card = safe_rect(
        pos2(left_card.right() + card_gap, container.top()),
        vec2(right_w, container.height()),
    );

    let tpad_x = (16.0 * s).min(right_card.width() * 0.15);
    let tpad_y = (12.0 * s).min(right_card.height() * 0.12);
    let footer_reserve = (24.0 * s).min((right_card.height() - 2.0 * tpad_y).max(0.0) * 0.35);
    let max_tw = (right_card.width() - 2.0 * tpad_x).max(0.0);
    let max_th = (right_card.height() - tpad_y - footer_reserve).max(0.0);
    let thumb_aspect = MEDIA_LIST_THUMB_W_CSS / MEDIA_LIST_THUMB_H_CSS;
    let mut thumb_w = (MEDIA_LIST_THUMB_W_CSS * s).min(max_tw * 0.55);
    let mut thumb_h = (MEDIA_LIST_THUMB_H_CSS * s).min(max_th);
    if thumb_h * thumb_aspect < thumb_w {
        thumb_w = thumb_h * thumb_aspect;
    } else {
        thumb_h = (thumb_w / thumb_aspect).min(max_th);
    }
    let thumb_rect = safe_rect(
        pos2(right_card.left() + tpad_x, right_card.top() + tpad_y),
        vec2(thumb_w, thumb_h),
    );

    let bpad = (10.0 * s).min(left_card.width() * 0.15).min(left_card.height() * 0.15);
    let badge_w = (62.0 * s).min((left_card.width() - 2.0 * bpad).max(0.0));
    let badge_h = (22.0 * s).min((left_card.height() - 2.0 * bpad).max(0.0));
    let local_badge_rect = safe_rect(
        pos2(
            (left_card.right() - bpad - badge_w).max(left_card.left()),
            (left_card.top() + bpad).min(left_card.bottom()),
        ),
        vec2(badge_w, badge_h),
    );

    MediaListRowLayout {
        #[cfg(test)]
        index: 0,
        container,
        left_card,
        right_card,
        thumb_rect,
        local_badge_rect,
    }
}

/// Official `tb1d1.media.list` date group header (`16px fw=800 #67707B`).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn paint_media_list_date_header(p: &Painter, rect: Rect, date_label: &str, scale: f32) {
    if !rect_is_finite(rect) || !rect.is_positive() || date_label.is_empty() {
        return;
    }
    let s = clamp_scale(scale);
    paint::line(
        p,
        rect.left_center(),
        Align2::LEFT_CENTER,
        date_label,
        w::font_bold(16.0 * s),
        MEDIA_LIST_DATE_HEADER_COLOR,
        rect.width(),
    );
}

/// Official `tb1d1.media.list` game subheader (`24×24` icon + `14px fw=500 #67707B`).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn paint_media_list_game_subheader(
    ui: &egui::Ui,
    p: &Painter,
    rect: Rect,
    app_id: Option<model::AppId>,
    game_name: &str,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let icon_side = (MEDIA_LIST_GAME_ICON_CSS * s).min(rect.height()).min(rect.width());
    let icon_rect = safe_rect(
        pos2(rect.left(), rect.center().y - icon_side * 0.5),
        vec2(icon_side, icon_side),
    );
    p.rect_filled(icon_rect, CornerRadius::ZERO, STEAM_SURFACE_ELEVATED);
    if let Some(id) = app_id.filter(|&id| id != 0) {
        let _ = w::paint_cover(ui, icon_rect, &model::art::capsule(id), CornerRadius::ZERO)
            || w::paint_cover(ui, icon_rect, &model::art::header(id), CornerRadius::ZERO);
    }
    let text_x = icon_rect.right() + 8.0 * s;
    let text_w = (rect.right() - text_x).max(1.0);
    if !game_name.is_empty() {
        paint::line(
            p,
            pos2(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            game_name,
            w::font_medium(14.0 * s),
            MEDIA_LIST_DATE_HEADER_COLOR,
            text_w,
        );
    }
}

/// Compute layout for the SteamOS Media / Screenshots Gallery (`tb1d1.media.grid` @ `1.42×`):
/// - Filterable game dropdown pill in the top header bar
/// - Exact 4-column `316.5×176` (`~16:9`) sharp thumbnail grid with local-only badge rects strictly inside each tile
#[cfg(test)]
pub(crate) fn layout_media_gallery(
    bounds: Rect,
    item_count: usize,
    scale: f32,
) -> MediaGalleryLayout {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let pad_x = (MEDIA_GRID_PAD_X_CSS * s).min(bounds.width() * 0.12);
    let pad_y = (14.0 * s).min(bounds.height() * 0.10);
    let content_w = (bounds.width() - 2.0 * pad_x).max(0.0);
    let left = bounds.left() + pad_x;
    let top = bounds.top() + pad_y;

    let header_h = (MIN_INTERACTIVE_HEIGHT * s)
        .max(MIN_INTERACTIVE_HEIGHT)
        .min(bounds.height() * 0.30);
    let header_rect = safe_rect(pos2(left, top), vec2(content_w, header_h));

    let pill_w = (240.0 * s).min(header_rect.width());
    let pill_h = (MIN_INTERACTIVE_HEIGHT * s)
        .max(MIN_INTERACTIVE_HEIGHT)
        .min(header_rect.height());
    let filter_pill_rect = safe_rect(
        pos2(header_rect.left(), header_rect.center().y - pill_h * 0.5),
        vec2(pill_w, pill_h),
    );

    let grid_top = header_rect.bottom() + 14.0 * s;
    let col_gap = (MEDIA_GRID_GAP_CSS * s).min(content_w * 0.06);
    let row_gap = MEDIA_GRID_GAP_CSS * s;
    let cols = MEDIA_GRID_COLUMNS;
    let tile_w = ((content_w - (cols - 1) as f32 * col_gap) / cols as f32).max(0.0);
    let tile_h = (tile_w / MEDIA_TILE_ASPECT).max(0.0);

    let mut tiles = Vec::with_capacity(item_count);
    let mut max_bottom = grid_top;

    for idx in 0..item_count {
        let row = idx / cols;
        let col = idx % cols;
        let x = left + col as f32 * (tile_w + col_gap);
        let y = grid_top + row as f32 * (tile_h + row_gap);
        let rect = safe_rect(pos2(x, y), vec2(tile_w, tile_h));

        let bpad = (8.0 * s).min(rect.width() * 0.15).min(rect.height() * 0.15);
        let badge_w = (62.0 * s).min((rect.width() - 2.0 * bpad).max(0.0));
        let badge_h = (22.0 * s).min((rect.height() - 2.0 * bpad).max(0.0));
        let local_badge_rect = safe_rect(
            pos2(
                (rect.right() - bpad - badge_w).max(rect.left()),
                (rect.top() + bpad).min(rect.bottom()),
            ),
            vec2(badge_w, badge_h),
        );

        max_bottom = max_bottom.max(rect.bottom());
        tiles.push(MediaTileLayout {
            #[cfg(test)]
            index: idx,
            #[cfg(test)]
            row,
            #[cfg(test)]
            col,
            rect,
            local_badge_rect,
        });
    }

    let grid_rect = safe_rect(
        pos2(left, grid_top),
        vec2(content_w, (max_bottom - grid_top).max(0.0)),
    );
    let content_height = (max_bottom - bounds.top() + pad_y).max(0.0);

    MediaGalleryLayout {
        #[cfg(test)]
        bounds,
        header_rect,
        filter_pill_rect,
        grid_rect,
        tiles,
        content_height,
    }
}

/// Compute layout for the SteamOS Dual-Card Media List view (`tb1d1.media.list` @ `1.42×`):
/// `h = 123 CSS` rows split `2:1` (`875.5 + 4 + 438 CSS`) with `144×80 CSS` thumbnail on the right card.
#[cfg(test)]
pub(crate) fn layout_media_list(
    viewport: Rect,
    item_count: usize,
    scale: f32,
) -> MediaListLayout {
    let s = clamp_scale(scale);
    let bounds = safe_rect(viewport.min, viewport.size());
    let content_w = bounds.width().max(0.0);
    let left = bounds.left();
    let row_h = (MEDIA_LIST_ROW_HEIGHT_CSS * s).max(MIN_INTERACTIVE_HEIGHT);
    let row_gap = 8.0 * s;

    let mut rows = Vec::with_capacity(item_count);
    let mut y = bounds.top();
    let mut max_bottom = y;

    for index in 0..item_count {
        let container = safe_rect(pos2(left, y), vec2(content_w, row_h));
        let mut row = layout_media_list_single_row(container, s);
        row.index = index;
        max_bottom = max_bottom.max(row.container.bottom());
        y = row.container.bottom() + row_gap;
        rows.push(row);
    }

    MediaListLayout {
        bounds,
        rows,
        content_height: (max_bottom - bounds.top()).max(0.0),
    }
}

/// Paint one SteamOS Dual-Card Media List row (`rgba(61,68,80,0.333)` split `2:1`,
/// `144×80 CSS` preview thumb with `#1A9FFF` bottom accent bar + local-only badge).
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn paint_media_list_row(
    p: &Painter,
    row: &MediaListRowLayout,
    item: &MediaItemView,
    texture: Option<(egui::TextureId, [usize; 2])>,
    selected: bool,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(row.container) || !row.container.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let card_bg = if selected && !focused {
        STEAM_SURFACE_HOVER
    } else {
        MEDIA_LIST_CARD_BG
    };
    p.rect_filled(row.left_card, CornerRadius::ZERO, card_bg);
    p.rect_filled(row.right_card, CornerRadius::ZERO, card_bg);

    // Left card: title, game name / timestamp metadata, and mandatory local-only badge.
    let lpad = 16.0 * s;
    let text_right = if item.local_only && row.local_badge_rect.width() > 4.0 {
        (row.local_badge_rect.left() - 10.0 * s).max(row.left_card.left() + lpad)
    } else {
        (row.left_card.right() - lpad).max(row.left_card.left() + lpad)
    };
    let text_w = (text_right - (row.left_card.left() + lpad)).max(0.0);
    if text_w > 8.0 {
        let title = if !item.title.is_empty() {
            item.title.as_str()
        } else {
            item.game_name.as_str()
        };
        let title_band = safe_rect(
            pos2(row.left_card.left() + lpad, row.left_card.top() + 14.0 * s),
            vec2(text_w, (row.left_card.height() * 0.45).max(20.0 * s)),
        );
        fit_label(
            p,
            title_band,
            Align2::LEFT_TOP,
            title,
            w::font_bold(15.5 * s),
            STEAM_TEXT_PRIMARY,
        );
        let meta = format_download_meta(&[&item.game_name, &item.timestamp]);
        if !meta.is_empty() {
            paint::line(
                p,
                pos2(row.left_card.left() + lpad, (row.left_card.bottom() - 24.0 * s).max(title_band.bottom())),
                Align2::LEFT_CENTER,
                &meta,
                w::font_medium(13.0 * s),
                STEAM_TEXT_MUTED,
                (row.left_card.width() - 2.0 * lpad).max(1.0),
            );
        }
    }

    if item.local_only && row.local_badge_rect.width() > 4.0 && row.local_badge_rect.height() > 4.0 {
        let br = paint::radius(row.local_badge_rect.height() * 0.5);
        p.rect_filled(row.local_badge_rect, br, Color32::from_rgba_unmultiplied(0x0e, 0x14, 0x1b, 220));
        p.rect_stroke(
            row.local_badge_rect,
            br,
            Stroke::new(1.0, STEAM_BORDER_SUBTLE),
            StrokeKind::Inside,
        );
        paint::line(
            p,
            row.local_badge_rect.center(),
            Align2::CENTER_CENTER,
            local_only_badge(),
            w::font_bold(11.0 * s),
            STEAM_TEXT_PRIMARY,
            (row.local_badge_rect.width() - 6.0 * s).max(1.0),
        );
    }

    // Right card: 144×80 preview thumbnail; for clips only, place the #1A9FFF
    // bar and duration strictly below `thumb_rect` (`tb1d1.media.list` [018]-[021])
    // without occluding thumbnail pixels. Screenshots omit the blue bar entirely.
    let mut clip_bar_bottom = row.thumb_rect.bottom();
    if row.thumb_rect.width() > 2.0 && row.thumb_rect.height() > 2.0 {
        let tex = texture.filter(|(_, size)| media_texture_is_drawable(row.thumb_rect, *size));
        p.rect_filled(row.thumb_rect, CornerRadius::ZERO, STEAM_BG_DEEP);
        if let Some((tex_id, [w, h])) = tex {
            let k = (row.thumb_rect.width() / w as f32).min(row.thumb_rect.height() / h as f32);
            let dst = Rect::from_center_size(row.thumb_rect.center(), vec2(w as f32 * k, h as f32 * k));
            let clipped = p.with_clip_rect(row.thumb_rect.intersect(p.clip_rect()));
            clipped.image(
                tex_id,
                dst,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        if item.clip_duration.is_some() {
            let below_h = (row.right_card.bottom() - row.thumb_rect.bottom()).max(0.0);
            let bar_h = (3.0 * s).max(2.0).min(below_h);
            let bar_w = (7.0 * s).max(4.0).min(row.thumb_rect.width());
            if bar_h > 0.0 && bar_w > 0.0 {
                let accent_bar = safe_rect(
                    pos2(row.thumb_rect.left(), row.thumb_rect.bottom()),
                    vec2(bar_w, bar_h),
                );
                p.rect_filled(accent_bar, CornerRadius::ZERO, STEAM_DOWNLOAD_NET_BLUE);
                clip_bar_bottom = accent_bar.bottom();
            }
        }
    }

    if let Some(duration) = item.clip_duration.as_deref() {
        let label = if duration.is_empty() {
            i18n::t!("Duration unknown")
        } else {
            duration
        };
        let below_top = clip_bar_bottom + 4.0 * s;
        let below_avail = (row.right_card.bottom() - below_top).max(0.0);
        let below_w = (row.right_card.right() - 12.0 * s - row.thumb_rect.left()).max(0.0);
        if below_avail >= 12.0 * s && below_w > 8.0 {
            let band = safe_rect(
                pos2(row.thumb_rect.left(), below_top),
                vec2(below_w, below_avail),
            );
            fit_label(
                p,
                band,
                Align2::LEFT_TOP,
                label,
                w::font_bold(14.0 * s),
                STEAM_DOWNLOAD_NET_BLUE,
            );
        } else {
            let info_left = row.thumb_rect.right() + 14.0 * s;
            let info_w = (row.right_card.right() - 12.0 * s - info_left).max(0.0);
            if info_w > 8.0 {
                paint::line(
                    p,
                    pos2(info_left, row.right_card.center().y),
                    Align2::LEFT_CENTER,
                    label,
                    w::font_bold(14.0 * s),
                    STEAM_DOWNLOAD_NET_BLUE,
                    info_w,
                );
            }
        }
    } else {
        let info_left = row.thumb_rect.right() + 14.0 * s;
        let info_w = (row.right_card.right() - 12.0 * s - info_left).max(0.0);
        if info_w > 8.0 {
            paint::line(
                p,
                pos2(info_left, row.right_card.center().y),
                Align2::LEFT_CENTER,
                i18n::t!("Screenshots"),
                w::font_bold(13.5 * s),
                STEAM_TEXT_MUTED,
                info_w,
            );
        }
    }

    if focused {
        paint_sharp_focus_frame(p, row.container, s);
    } else if selected {
        p.rect_stroke(
            row.container,
            CornerRadius::ZERO,
            Stroke::new((2.0 * s).max(1.5), STEAM_DOWNLOAD_NET_BLUE),
            StrokeKind::Inside,
        );
    }
}

// Loading bays are inert and use the exact same grid geometry as real items.
#[cfg(any(test, target_os = "linux"))]
const MEDIA_LOADING_ROWS: usize = 3;
#[cfg(any(test, target_os = "linux"))]
const MEDIA_GRID_MATTE: Color32 = Color32::from_rgb(0x18, 0x1a, 0x21);
#[cfg(any(test, target_os = "linux"))]
const MEDIA_GRID_BADGE_SCRIM: Color32 =
    Color32::from_rgba_unmultiplied_const(0x0e, 0x14, 0x1b, 228);


#[cfg(test)]
// Solid red 4x3 Adobe CMYK JPEG, generated from a flat color (no real media).
pub(crate) const RE5_TEST_CMYK_JPEG: &[u8] = &[
    0xff, 0xd8, 0xff, 0xee, 0x00, 0x0e, 0x41, 0x64, 0x6f, 0x62, 0x65, 0x00, 0x64, 0x00, 0x00, 0x00,
    0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08, 0x07, 0x07,
    0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12, 0x13, 0x0f,
    0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27, 0x20, 0x22, 0x2c,
    0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27, 0x39, 0x3d,
    0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x14, 0x08, 0x00, 0x03, 0x00, 0x04,
    0x04, 0x43, 0x11, 0x00, 0x4d, 0x11, 0x00, 0x59, 0x11, 0x00, 0x4b, 0x11, 0x00, 0xff, 0xc4, 0x00,
    0x15, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x07, 0x08, 0xff, 0xc4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xda, 0x00, 0x0e, 0x04, 0x43,
    0x00, 0x4d, 0x00, 0x59, 0x00, 0x4b, 0x00, 0x00, 0x3f, 0x00, 0x7f, 0x4f, 0xe9, 0xfc, 0xfe, 0xff,
    0xd9,
];

#[cfg(any(test, target_os = "linux"))]
fn media_grid_pending_fill(p: &Painter) -> Color32 {
    let time = p.ctx().input(|i| i.time);
    let phase = (time * std::f64::consts::TAU / 1.4).sin().max(0.0);
    let shade = (phase * 5.0).round() as u8;
    // Also keep queued visible cards serviced if a completion and paint race.
    p.ctx().request_repaint_after(std::time::Duration::from_millis(80));
    Color32::from_rgb(0x18 + shade, 0x1a + shade, 0x21 + shade)
}

#[cfg(any(test, target_os = "linux"))]
fn layout_media_loading_grid(bounds: Rect, scale: f32) -> Vec<MediaTileLayout> {
    layout_media_grid_direct(bounds, MEDIA_GRID_COLUMNS * MEDIA_LOADING_ROWS, scale)
}

/// Paint the scoped loading field without focusable placeholder cards or false media.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn paint_media_loading_grid(p: &Painter, bounds: Rect, focus_region: bool, scale: f32) {
    let visible = bounds.intersect(p.clip_rect());
    if !rect_is_finite(visible) || !visible.is_positive() {
        return;
    }
    let p = p.with_clip_rect(visible);
    let fill = media_grid_pending_fill(&p);
    p.rect_filled(visible, CornerRadius::ZERO, STEAM_BG_DEEP);
    let layout = layout_media_loading_grid(bounds, scale);
    for tile in &layout {
        if tile.rect.intersects(visible) {
            p.rect_filled(tile.rect, CornerRadius::ZERO, fill);
        }
    }
    if focus_region && let Some(first) = layout.first() {
        paint_sharp_focus_frame(&p, first.rect, scale);
    }
}

/// Compute non-overlapping dropdown option rows directly beneath `filter_pill`.
#[cfg(test)]
pub(crate) fn layout_media_filter_dropdown(
    filter_pill: Rect,
    option_count: usize,
    bounds: Rect,
    scale: f32,
) -> Vec<Rect> {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let mut out = Vec::with_capacity(option_count);
    let row_h = (MIN_INTERACTIVE_HEIGHT * s).max(MIN_INTERACTIVE_HEIGHT);
    let width = filter_pill.width().min(bounds.width()).max(0.0);
    let left = filter_pill.left().clamp(bounds.left(), (bounds.right() - width).max(bounds.left()));
    let mut y = filter_pill.bottom() + 6.0 * s;
    for _ in 0..option_count {
        let r = safe_rect(pos2(left, y), vec2(width, row_h));
        out.push(r);
        y = r.bottom();
    }
    out
}

/// Paint the SteamOS flat filterable game dropdown trigger (`全部游戏 ▾` or selected game name).
#[cfg(test)]
pub(crate) fn paint_filter_dropdown_pill(
    p: &Painter,
    rect: Rect,
    filter: &MediaFilterState,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let r = paint::radius(2.0 * s);
    let (bg, ink) = if focused {
        (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
    } else {
        (SpPalette::GREYNEUTRAL_6, STEAM_TEXT_PRIMARY)
    };
    p.rect_filled(rect, r, bg);
    if !focused {
        p.rect_stroke(rect, r, Stroke::new(1.0, STEAM_BORDER_SUBTLE), StrokeKind::Inside);
    }

    let label = match &filter.selected_game {
        Some(game) => format!("{game} ({})", filter.total_matching),
        None => format!("{} ({})", i18n::t!("All Games"), filter.total_matching),
    };
    let arrow_size = 8.5 * s;
    let arrow_right_pad = 14.0 * s;
    let arrow_center = pos2(rect.right() - arrow_right_pad - arrow_size * 0.5, rect.center().y);
    let label_band = Rect::from_min_max(
        pos2(rect.left() + arrow_right_pad, rect.top()),
        pos2(arrow_center.x - arrow_size * 0.5 - 8.0 * s, rect.bottom()),
    );
    fit_label(p, label_band, Align2::LEFT_CENTER, &label, w::font_semibold(14.5 * s), ink);
    if filter.dropdown_open {
        paint::chevron_triangle_up(p, arrow_center, arrow_size, ink);
    } else {
        paint::chevron_triangle(p, arrow_center, arrow_size, true, ink);
    }
}

fn media_texture_is_drawable(rect: Rect, [w, h]: [usize; 2]) -> bool {
    w > 0 && h > 0 && rect.width() > 1.0 && rect.height() > 1.0
}

/// The live grid keeps failure distinct from loading; neither may display another
/// row's pixels, a filename, or a local-only status badge.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy)]
pub(crate) enum MediaGridPreview {
    Pending,
    Unavailable,
    Texture(egui::TextureId, [usize; 2]),
}

/// Steam Grid only: sharp 16:9 art, a focus frame on the focused tile, and
/// recording metadata only for clips. The list and AuroraDefault are separate.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn paint_media_grid_tile(
    p: &Painter,
    tile: &MediaTileLayout,
    preview: MediaGridPreview,
    recording: Option<&str>,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(tile.rect) || !tile.rect.is_positive() || !tile.rect.intersects(p.clip_rect()) {
        return;
    }
    let s = clamp_scale(scale);
    let fill = if matches!(preview, MediaGridPreview::Pending) {
        media_grid_pending_fill(p)
    } else {
        MEDIA_GRID_MATTE
    };
    p.rect_filled(tile.rect, CornerRadius::ZERO, fill);
    let clipped = p.with_clip_rect(tile.rect.intersect(p.clip_rect()));

    if let MediaGridPreview::Texture(tex_id, size @ [w, h]) = preview
        && media_texture_is_drawable(tile.rect, size)
    {
        let k = (tile.rect.width() / w as f32).min(tile.rect.height() / h as f32);
        let dst = Rect::from_center_size(tile.rect.center(), vec2(w as f32 * k, h as f32 * k));
        clipped.image(
            tex_id,
            dst,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    if let Some(duration) = recording {
        let kind = i18n::t!("Video");
        let label = if duration.is_empty() {
            format!("{} {kind}", ui::icons::PLAY)
        } else {
            format!("{} {kind} · {duration}", ui::icons::PLAY)
        };
        let pad_x = 6.0 * s;
        let max_w = (tile.rect.width() - 12.0 * s).max(0.0);
        let font = w::font_semibold(13.0 * s);
        let text_w = paint::text_width(&clipped, &label, font.clone());
        let badge_w = (text_w + 2.0 * pad_x + 2.0 * s).min(max_w);
        let badge_h = (22.0 * s).min((tile.rect.height() - 6.0 * s).max(0.0));
        let scrim_rect = safe_rect(
            pos2(tile.rect.left() + 6.0 * s, tile.rect.bottom() - badge_h - 4.0 * s),
            vec2(badge_w, badge_h),
        );
        if scrim_rect.width() > 2.0 && scrim_rect.height() > 2.0 {
            clipped.rect_filled(scrim_rect, paint::radius(3.0 * s), MEDIA_GRID_BADGE_SCRIM);
            let text_rect = safe_rect(
                pos2(scrim_rect.left() + pad_x, scrim_rect.top()),
                vec2((scrim_rect.width() - 2.0 * pad_x).max(0.0), scrim_rect.height()),
            );
            fit_label(
                &clipped,
                text_rect,
                Align2::LEFT_CENTER,
                &label,
                font,
                STEAM_DOWNLOAD_NET_BLUE,
            );
        }
    }
    if focused {
        paint_sharp_focus_frame(p, tile.rect, s);
    }
}

// ---------------------------------------------------------------------------
// 4. Global Search (`tb1d1.search.all` @ `1.42×`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchPillsLayout {
    pub lb_rect: Option<Rect>,
    pub rb_rect: Option<Rect>,
    pub pills: Vec<Rect>,
    pub bottom: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchCardLayout {
    pub container: Rect,
    pub art_rect: Rect,
    pub caption_rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SearchGridLayout {
    #[cfg(test)]
    pub columns: usize,
    pub cards: Vec<SearchCardLayout>,
    pub bottom: f32,
}

/// Compute centered SteamOS Search category/result-count pills (`h = 34 CSS`, `r = 64 CSS`,
/// floored at `MIN_INTERACTIVE_HEIGHT`), flanked by `32×32 CSS` shoulder glyph slots.
pub(crate) fn layout_centered_search_pills(
    bounds: Rect,
    pill_widths: &[f32],
    scale: f32,
) -> SearchPillsLayout {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let pill_h = (SEARCH_PILL_HEIGHT_CSS * s).max(MIN_INTERACTIVE_HEIGHT);
    let gap = 8.0 * s;
    let flank = 32.0 * s;
    let flank_gap = 12.0 * s;

    if pill_widths.is_empty() {
        return SearchPillsLayout {
            lb_rect: None,
            rb_rect: None,
            pills: Vec::new(),
            bottom: bounds.top(),
        };
    }

    let pills_total: f32 = pill_widths.iter().copied().map(|w| w.max(0.0)).sum::<f32>()
        + gap * pill_widths.len().saturating_sub(1) as f32;
    let with_flanks = pills_total + 2.0 * (flank + flank_gap);

    if with_flanks <= bounds.width() {
        let start_x = bounds.center().x - with_flanks * 0.5;
        let y = bounds.top();
        let lb_rect = safe_rect(
            pos2(start_x, y + (pill_h - flank) * 0.5),
            vec2(flank, flank),
        );
        let mut x = lb_rect.right() + flank_gap;
        let mut pills = Vec::with_capacity(pill_widths.len());
        for &w in pill_widths {
            let r = safe_rect(pos2(x, y), vec2(w.max(0.0), pill_h));
            x = r.right() + gap;
            pills.push(r);
        }
        let rb_x = pills.last().map_or(lb_rect.right(), |r| r.right()) + flank_gap;
        let rb_rect = safe_rect(pos2(rb_x, y + (pill_h - flank) * 0.5), vec2(flank, flank));
        return SearchPillsLayout {
            lb_rect: Some(lb_rect),
            rb_rect: Some(rb_rect),
            pills,
            bottom: y + pill_h,
        };
    }

    // Fallback wrap on compact viewports: keep centered rows with no negative or overlapping rects.
    let cols = if pill_widths.len() >= 2 && bounds.width() >= 220.0 * s { 2 } else { 1 };
    let cell_w = ((bounds.width() - gap * (cols - 1) as f32) / cols as f32).max(0.0);
    let mut pills = Vec::with_capacity(pill_widths.len());
    let mut max_bottom = bounds.top();
    for (idx, _) in pill_widths.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let x = bounds.left() + col as f32 * (cell_w + gap);
        let y = bounds.top() + row as f32 * (pill_h + gap);
        let r = safe_rect(pos2(x, y), vec2(cell_w, pill_h));
        max_bottom = max_bottom.max(r.bottom());
        pills.push(r);
    }
    SearchPillsLayout {
        lb_rect: None,
        rb_rect: None,
        pills,
        bottom: max_bottom,
    }
}

/// Paint one centered SteamOS Search category + optional count pill (`r = 64 CSS`).
pub(crate) fn paint_search_category_pill(
    p: &Painter,
    rect: Rect,
    label: &str,
    count: Option<usize>,
    active: bool,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let rounding = (SEARCH_PILL_RADIUS_CSS * s).min(rect.height() * 0.5);
    let r = paint::radius(rounding);
    let (bg, label_ink, count_ink) = if focused {
        (STEAM_FOCUS_RING, STEAM_TEXT_ON_FOCUS, STEAM_TEXT_ON_FOCUS)
    } else if active {
        (Color32::from_white_alpha(38), STEAM_TEXT_PRIMARY, STEAM_TEXT_MUTED)
    } else {
        (Color32::TRANSPARENT, STEAM_TEXT_MUTED, STEAM_TEXT_MUTED)
    };
    if bg != Color32::TRANSPARENT {
        p.rect_filled(rect, r, bg);
    }

    let font = w::font_bold(12.5 * s);
    let pad_x = 12.0 * s;
    let avail = (rect.width() - 2.0 * pad_x).max(1.0);
    if let Some(n) = count {
        let count_txt = n.to_string();
        let lw = paint::text_width(p, label, font.clone());
        let cw = paint::text_width(p, &count_txt, font.clone());
        let gap = 6.0 * s;
        if lw + gap + cw <= avail {
            let start = rect.center().x - (lw + gap + cw) * 0.5;
            paint::line(
                p,
                pos2(start, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                font.clone(),
                label_ink,
                lw + 2.0,
            );
            paint::line(
                p,
                pos2(start + lw + gap, rect.center().y),
                Align2::LEFT_CENTER,
                &count_txt,
                font,
                count_ink,
                cw + 2.0,
            );
            return;
        }
    }
    paint::line(
        p,
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font,
        label_ink,
        avail,
    );
}

/// Compute layout for the SteamOS 7-column landscape Search results grid
/// (`tb1d1.search.all` @ `1.42×`: `172×80.5 CSS` `460:215` sharp cards, `gap_x = 12.25 CSS`, `row_pitch = 140 CSS`).
pub(crate) fn layout_search_results_grid(
    left: f32,
    top: f32,
    content_width: f32,
    item_count: usize,
    scale: f32,
) -> SearchGridLayout {
    let s = clamp_scale(scale);
    let content_w = if content_width.is_finite() { content_width.max(0.0) } else { 0.0 };
    let left = if left.is_finite() { left } else { 0.0 };
    let top = if top.is_finite() { top } else { 0.0 };

    let cols = ((content_w / (140.0 * s)).floor() as usize).clamp(1, SEARCH_GRID_COLUMNS);
    let gap_x = (SEARCH_CARD_GAP_X_CSS * s).min(content_w * 0.05);
    let card_w = ((content_w - (cols - 1) as f32 * gap_x) / cols as f32).max(0.0);
    let art_h = (card_w / SEARCH_CARD_ASPECT).max(0.0);
    let caption_h = 38.0 * s;
    let card_h = art_h + caption_h;
    let row_pitch = (SEARCH_CARD_ROW_PITCH_CSS * s).max(card_h + 12.0 * s);

    let mut cards = Vec::with_capacity(item_count);
    let mut bottom = top;
    for idx in 0..item_count {
        let row = idx / cols;
        let col = idx % cols;
        let x = left + col as f32 * (card_w + gap_x);
        let y = top + row as f32 * row_pitch;
        let art_rect = safe_rect(pos2(x, y), vec2(card_w, art_h));
        let caption_rect = safe_rect(pos2(x, art_rect.bottom() + 4.0 * s), vec2(card_w, caption_h));
        let container = safe_rect(pos2(x, y), vec2(card_w, art_h + 4.0 * s + caption_h));
        bottom = bottom.max(container.bottom());
        cards.push(SearchCardLayout {
            container,
            art_rect,
            caption_rect,
        });
    }

    SearchGridLayout {
        #[cfg(test)]
        columns: cols,
        cards,
        bottom,
    }
}

/// Paint one SteamOS 7-column landscape Search result card's matte, caption, and focus frame
/// (caller paints real cover texture into `card.art_rect` with `CornerRadius::ZERO`).
pub(crate) fn paint_search_landscape_card(
    p: &Painter,
    card: &SearchCardLayout,
    title: &str,
    badge_icon: Option<&str>,
    subtitle: &str,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(card.container) || !card.container.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let title_ink = if focused {
        STEAM_TEXT_PRIMARY
    } else {
        SpPalette::GREYNEUTRAL_12
    };
    let sub_ink = if focused {
        STEAM_TEXT_PRIMARY
    } else {
        STEAM_TEXT_MUTED
    };

    if card.caption_rect.width() > 4.0 && card.caption_rect.height() > 4.0 {
        let title_h = (18.0 * s).min(card.caption_rect.height());
        paint::line(
            p,
            card.caption_rect.left_top(),
            Align2::LEFT_TOP,
            title,
            w::font_semibold(12.5 * s),
            title_ink,
            card.caption_rect.width(),
        );
        let sub_y = card.caption_rect.top() + title_h + 2.0 * s;
        if sub_y < card.caption_rect.bottom() && (!subtitle.is_empty() || badge_icon.is_some()) {
            let mut sx = card.caption_rect.left();
            if let Some(icon) = badge_icon {
                p.text(
                    pos2(sx, sub_y),
                    Align2::LEFT_TOP,
                    icon,
                    w::font(12.0 * s),
                    sub_ink,
                );
                sx += 16.0 * s;
            }
            let sub_w = (card.caption_rect.right() - sx).max(1.0);
            if !subtitle.is_empty() {
                paint::line(
                    p,
                    pos2(sx, sub_y),
                    Align2::LEFT_TOP,
                    subtitle,
                    w::font_bold(11.5 * s),
                    sub_ink,
                    sub_w,
                );
            }
        }
    }

    if focused {
        paint_sharp_focus_frame(p, card.art_rect, s);
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    fn assert_non_negative(rect: Rect, label: &str) {
        assert!(
            rect.min.x.is_finite()
                && rect.min.y.is_finite()
                && rect.max.x.is_finite()
                && rect.max.y.is_finite(),
            "{label}: rect has non-finite coords: {rect:?}"
        );
        assert!(
            rect.width() >= 0.0 && rect.height() >= 0.0,
            "{label}: rect has negative dimensions: {rect:?}"
        );
    }

    fn rects_overlap(a: Rect, b: Rect) -> bool {
        const EPS: f32 = 1e-3;
        a.min.x + EPS < b.max.x
            && b.min.x + EPS < a.max.x
            && a.min.y + EPS < b.max.y
            && b.min.y + EPS < a.max.y
    }

    fn assert_pairwise_non_overlapping(rects: &[(&str, Rect)]) {
        for i in 0..rects.len() {
            assert_non_negative(rects[i].1, rects[i].0);
            for j in (i + 1)..rects.len() {
                assert!(
                    !rects_overlap(rects[i].1, rects[j].1),
                    "overlap between {} ({:?}) and {} ({:?})",
                    rects[i].0,
                    rects[i].1,
                    rects[j].0,
                    rects[j].1,
                );
            }
        }
    }

    fn assert_contains_rect(outer: Rect, inner: Rect, label: &str) {
        const EPS: f32 = 1e-2;
        assert!(
            inner.min.x + EPS >= outer.min.x
                && inner.min.y + EPS >= outer.min.y
                && inner.max.x <= outer.max.x + EPS
                && inner.max.y <= outer.max.y + EPS,
            "{label}: inner {inner:?} exceeds outer {outer:?}"
        );
    }

    #[test]
    fn download_graph_normalization_empty_and_zero_series() {
        let empty = normalize_throughput(&[], &[]);
        assert_eq!(empty.sample_count, 0);
        assert_eq!(empty.scale_max_bps, 0.0);
        assert!(empty.net_norm.is_empty());
        assert!(empty.disk_norm.is_empty());

        let zeros = normalize_throughput(&[0.0, 0.0, 0.0], &[0.0, 0.0]);
        assert_eq!(zeros.sample_count, 3);
        assert_eq!(zeros.scale_max_bps, 0.0);
        assert_eq!(zeros.net_norm, vec![0.0, 0.0, 0.0]);
        assert_eq!(zeros.disk_norm, vec![0.0, 0.0, 0.0]);
    }

    #[test]
    fn download_graph_normalization_spike_and_non_finite_sanitization() {
        let net = [10.0, -50.0, f64::NAN, 1_000_000.0, f64::INFINITY, 250_000.0];
        let disk = [50_000.0, 500_000.0, 100_000.0];
        let norm = normalize_throughput(&net, &disk);

        assert_eq!(norm.sample_count, 6);
        assert!((norm.scale_max_bps - 1_100_000.0).abs() < 1e-3);
        // Sanitized invalid entries become 0.0
        assert_eq!(norm.net_norm[1], 0.0);
        assert_eq!(norm.net_norm[2], 0.0);
        assert_eq!(norm.net_norm[4], 0.0);
        // Spike is normalized with 10% headroom (~0.909) and strictly <= 1.0
        assert!(norm.net_norm[3] > 0.90 && norm.net_norm[3] <= 1.0);
        // Shorter disk series is right-aligned (left-padded with 0.0)
        assert_eq!(norm.disk_norm[0], 0.0);
        assert_eq!(norm.disk_norm[1], 0.0);
        assert_eq!(norm.disk_norm[2], 0.0);
        assert!(norm.disk_norm[4] > norm.disk_norm[3]);
        for &v in norm.net_norm.iter().chain(norm.disk_norm.iter()) {
            assert!((0.0..=1.0).contains(&v), "normalized value out of [0,1]: {v}");
        }
    }

    #[test]
    fn re8_active_top_section_55_45_layout_three_stats_dual_bars_and_single_svg_btn() {
        let s = STEAMOS_VIEWS_DPR;
        let top_rect = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let layout = layout_downloads_active_top_section(top_rect, true, true, false, true, s);

        // Exact 55% : 45% split inside 240 CSS px TopSection.
        assert!((layout.left_rect.width() / top_rect.width() - 0.55).abs() < 1e-3);
        assert!((layout.right_rect.left() - layout.left_rect.right()).abs() < 1e-2);
        assert!((layout.right_rect.top() / s - 40.0).abs() < 0.1);
        assert!((layout.right_rect.height() / s - 200.0).abs() < 0.1);
        assert!((layout.graph_rect.height() / layout.left_rect.height() - 0.60).abs() < 1e-3);
        assert!((layout.logo_rect.height() / layout.left_rect.height() - 0.90).abs() < 1e-3);
        assert!((layout.action_btn.width() / s - 36.0).abs() < 0.1);
        assert!((layout.action_btn.height() / s - 36.0).abs() < 0.1);

        let net_b = layout.net_bar.expect("network progress bar");
        let disk_b = layout.disk_bar.expect("disk progress bar");
        assert_pairwise_non_overlapping(&[
            ("stat0", layout.stat_cells[0]),
            ("stat1", layout.stat_cells[1]),
            ("stat2", layout.stat_cells[2]),
            ("net_lbl", net_b.label_row),
            ("net_bar", net_b.bar_rect),
            ("disk_lbl", disk_b.label_row),
            ("disk_bar", disk_b.bar_rect),
            ("eta", layout.eta_rect),
            ("action_btn", layout.action_btn),
        ]);

        // Render and assert strictly 3 legend stats, zero "TOTAL" / "Current", zero text Pause/Cancel buttons.
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let data = ActiveTopSectionData {
                net_rate_text: "24.5 MB/s".into(),
                peak_rate_text: "31.2 MB/s".into(),
                disk_rate_text: "48.0 MB/s".into(),
                throttle_text: None,
                net_bar: Some(ActiveNetBarData {
                    label: i18n::steam_loc_or("#Downloads_DetailedState_Downloading", "Downloading data"),
                    bytes_text: i18n::steam_loc_args("#Downloads_DownloadedBytesInProgress_Short", "%1$s / %2$s", &["24.4 MB", "86.9 MB"]),
                    fraction: 0.28,
                }),
                disk_bar: Some(ActiveDiskBarData {
                    label: i18n::steam_loc_or("#Downloads_DetailedState_Installing", "Installing files"),
                    percent: 28,
                    fraction: 0.28,
                    indeterminate: false,
                }),
                fallback_status: None,
                eta_text: Some(i18n::steam_loc_args("#Downloads_Time_Remaining", "Estimated %1$s remaining", &["3 分钟"])),
                paused: false,
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                paint_downloads_hero_overlay_and_fade(p, layout.left_rect, 0.40, 1.0);
                paint_downloads_active_graph(p, &layout, &[0.0, 12e6, 24.5e6, 31.2e6], &[0.0, 20e6, 48e6], s);
                paint_downloads_active_right_column(p, &layout, &data, true, s, None);
                paint_downloads_top_section_shadow(p, top_rect, s);
            });
            textures.finish(&mut out);
            let texts: Vec<&str> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert!(texts.contains(&"网络"), "missing #Downloads_Legend_Network: {texts:?}");
            assert!(texts.contains(&"峰值"), "missing #Downloads_Stats_PeakRate: {texts:?}");
            assert!(texts.contains(&"磁盘使用量"), "missing #Downloads_Legend_Disk: {texts:?}");
            assert!(texts.contains(&"正在下载数据"), "missing network bar state: {texts:?}");
            assert!(texts.contains(&"正在安装文件"), "missing disk bar state: {texts:?}");
            assert!(texts.contains(&"24.4 MB / 86.9 MB"), "missing short bytes: {texts:?}");
            assert!(texts.contains(&"28%"), "missing disk percent: {texts:?}");
            assert!(texts.iter().any(|t| t.contains("估计剩余时间：3 分钟")), "missing ETA: {texts:?}");
            for forbidden in ["TOTAL", "总计", "当前", "Current", "暂停", "取消", "Pause", "Cancel"] {
                assert!(!texts.contains(&forbidden), "legacy forbidden label leaked: {forbidden:?} in {texts:?}");
            }
            // Focused 36x36 action button paints #FFFFFF fill, and ZERO outer box borders around graph.
            assert!(out.shapes.iter().any(|sh| matches!(&sh.shape,
                Shape::Rect(r) if r.rect == layout.action_btn && r.fill == SpPalette::FOCUS_BG)));
            assert!(!out.shapes.iter().any(|sh| matches!(&sh.shape,
                Shape::Rect(r) if r.stroke.width > 0.0 && r.rect.width() > 200.0)));
        });
    }

    #[test]
    fn re8_idle_glow_empty_sections_spaced_counts_and_paused_mini_bar() {
        assert!(!show_remote_client_management(0));
        assert!(show_remote_client_management(1));
        assert!(download_section_visible(0, 0));
        assert!(!download_section_visible(1, 0));
        assert!(!download_section_visible(2, 0));
        assert!(!download_section_visible(3, 0));
        assert!(download_section_visible(1, 3));
        assert!(download_section_visible(3, 1));
        assert_eq!(format_download_section_count(0), "( 0 )");
        assert_eq!(format_download_section_count(3), "( 3 )");

        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let s = STEAMOS_VIEWS_DPR;
            let top_rect = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
            let hdr_rect = Rect::from_min_size(pos2(24.0 * s, 257.0 * s), vec2(1305.5 * s, 25.0 * s));
            let paused_rect = Rect::from_min_size(pos2(1052.5 * s, 376.0 * s), vec2(217.0 * s, 83.0 * s));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                paint_downloads_idle_top_section(p, top_rect, s);
                paint_download_section_header(p, hdr_rect, "即将进行", Some(0), Some("已启用自动更新"), s);
                paint_downloads_paused_mini_bar(p, paused_rect, "已暂停", 42, false, s);
                for (i, icon) in [
                    DownloadActionIcon::DownloadTray,
                    DownloadActionIcon::Pause,
                    DownloadActionIcon::Play,
                    DownloadActionIcon::Reload,
                ].into_iter().enumerate() {
                    let r = Rect::from_min_size(pos2(40.0 + i as f32 * 40.0, 500.0), vec2(20.0, 20.0));
                    paint_download_action_icon(p, r, icon, Color32::WHITE);
                }
            });
            textures.finish(&mut out);

            // Idle glow + bottom shadow emit vertex-colored meshes (at least 2 meshes: glow + shadow).
            let meshes = out.shapes.iter().filter(|sh| matches!(&sh.shape, Shape::Mesh(_))).count();
            assert!(meshes >= 2, "expected idle radial glow + bottom shadow meshes, got {meshes}");
            // Section header emits "( 0 )" with inner spaces, and paused mini-bar emits "已暂停" + "42%".
            let texts: Vec<&str> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            assert!(texts.contains(&"( 0 )"), "expected inner-spaced count: {texts:?}");
            assert!(texts.contains(&"已暂停"), "expected paused label: {texts:?}");
            assert!(texts.contains(&"42%"), "expected paused percent: {texts:?}");
            // Action icons are pure vector shapes (zero font-glyph downloads/info/play chars).
            for txt in &texts {
                assert!(!txt.contains('⬇') && !txt.contains('ⓘ') && !txt.contains('▶'));
            }
        });
    }

    #[test]
    fn w50_download_graph_keeps_the_latest_measured_samples_at_narrow_scales() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 720.0));
        for s in [1.0, 1.25, 1.42, 1.5] {
            for width in [320.0, 420.0, 540.0] {
                let top = Rect::from_min_size(pos2(13.0, 42.0), vec2(width, DOWNLOADS_BANNER_HEIGHT_CSS * s));
                let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
                assert!(layout.graph_rect.is_positive());
                let measured = [20.0, 4.0, f64::NAN, 10.0, 15.0];
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_downloads_active_graph(ui.painter(), &layout, &measured, &measured, s);
                });
                textures.finish(&mut out);
                let mut bars = 0;
                let mut lines = 0;
                for clipped in &out.shapes {
                    match &clipped.shape {
                        Shape::Rect(r) if r.fill.a() > 0 && r.fill.b() > r.fill.r() => {
                            bars += 1;
                            assert_contains_rect(layout.graph_rect, r.rect, "narrow network observation");
                        }
                        Shape::LineSegment { points, stroke } if stroke.color.g() > stroke.color.b() => {
                            lines += 1;
                            assert!(points.iter().all(|point| layout.graph_rect.contains(*point)));
                        }
                        _ => {}
                    }
                }
                assert_eq!(bars, 4, "actual observations must not vanish behind the fixed CSS mask");
                assert_eq!(lines, 2, "missing observation must not bridge the disk trace");
            }
        }
    }

    #[test]
    fn w53_download_legend_preserves_number_unit_and_pad_readout_at_narrow_scale() {
        assert_download_legend_at_narrow_scales(&egui::Context::default());
    }

    #[test]
    fn m35b_download_legend_checks_live_font_ink_at_narrow_scale() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        assert_download_legend_at_narrow_scales(&ctx);
    }

    fn assert_download_legend_at_narrow_scales(ctx: &egui::Context) {
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 620.0));
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                for s in [1.0, 1.42, 1.5] {
                    for width in [320.0, 420.0, 540.0] {
                        let top = Rect::from_min_size(pos2(13.0, 42.0), vec2(width, DOWNLOADS_BANNER_HEIGHT_CSS * s));
                        let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
                        let legend = layout.stat_cells[0].union(layout.stat_cells[2]);
                        for (bits, paused) in [(false, false), (true, false), (true, true)] {
                            let rate = |bps| crate::builtin::downloads::download_rate::observed_rate_label_in(bps, bits, lang);
                            let data = ActiveTopSectionData {
                                net_rate_text: rate(106_250_000),
                                peak_rate_text: rate(850_000_000),
                                disk_rate_text: rate(741_250_000),
                                throttle_text: None,
                                net_bar: Some(ActiveNetBarData {
                                    label: "Download".into(), bytes_text: "8 MB / 30 MB".into(), fraction: 0.28,
                                }),
                                disk_bar: Some(ActiveDiskBarData {
                                    label: "Install".into(), percent: 28, fraction: 0.28, indeterminate: false,
                                }),
                                fallback_status: None, eta_text: Some("3 min".into()), paused,
                            };
                            let mut needs_readout = DownloadTopReadoutNeeds::default();
                            let mut out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), ..Default::default()
                            }, |ui| {
                                needs_readout = paint_downloads_top_progress(ui.painter(), &layout, &data, true, s, None, None);
                            });
                            textures.finish(&mut out);
                            let mut rate_bounds = Vec::new();
                            for expected in [&data.net_rate_text, &data.peak_rate_text, &data.disk_rate_text] {
                                let bound = out.shapes.iter().find_map(|clipped| {
                                    let Shape::Text(text) = &clipped.shape else { return None; };
                                    let glyphs: String = text.galley.rows.iter()
                                        .flat_map(|row| row.row.glyphs.iter().map(|glyph| glyph.chr)).collect();
                                    if glyphs.as_str() != expected.as_str() { return None; }
                                    assert!(!text.galley.elided);
                                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                                    assert_contains_rect(clipped.clip_rect, ink, "full rate glyphs and unit");
                                    assert_contains_rect(legend, ink, "rate inside legend");
                                    Some(ink)
                                }).unwrap_or_else(|| panic!("missing {expected} at {width} pt, {s} scale, {lang:?}"));
                                rate_bounds.push(bound);
                            }
                            for (i, bound) in rate_bounds.iter().enumerate() {
                                assert!(!layout.action_btn.intersects(*bound));
                                assert!(!layout.eta_rect.intersects(*bound));
                                assert!(rate_bounds[..i].iter().all(|other| !other.intersects(*bound)));
                            }
                            assert!(!needs_readout.legend, "supported width must paint all three rates");
                            // A clipped sliver cannot draw an intact number plus unit.
                            // Require the real painter to signal the existing Options fallback.
                            let mut clipped_fallback = false;
                            let mut clipped_out = ctx.run_ui(egui::RawInput {
                                screen_rect: Some(screen), ..Default::default()
                            }, |ui| {
                                let sliver = Rect::from_min_size(legend.min, vec2(13.0, legend.height()));
                                let p = ui.painter().with_clip_rect(sliver);
                                clipped_fallback = paint_download_legend(&p, &layout, &data, s);
                            });
                            textures.finish(&mut clipped_out);
                            assert!(clipped_fallback);
                            let exact = download_legend_readout(&data);
                            let lines: Vec<_> = exact.lines().collect();
                            assert_eq!(lines.len(), 3);
                            for (line, expected) in lines.iter().zip([&data.net_rate_text, &data.peak_rate_text, &data.disk_rate_text]) {
                                assert!(line.ends_with(expected.as_str()));
                            }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_download_qualified_eta_is_complete_or_uses_existing_options_without_clipping() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 720.0));
        let mut compact_fallback = false;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let duration = ui::playtime(751);
                let eta = i18n::steam_loc_args("#Downloads_Time_Remaining",
                    "Estimated %1$s remaining", &[&duration]);
                let normalized = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
                for scale in [1.0, 1.42, 1.5] {
                    for width in [320.0, 420.0, 540.0, 1400.0] {
                        let top = Rect::from_min_size(pos2(13.0, 42.0),
                            vec2(width, DOWNLOADS_BANNER_HEIGHT_CSS * scale));
                        let layout = layout_downloads_active_top_section(top, true, true, false, true, scale);
                        let mut data = ActiveTopSectionData {
                            net_rate_text: "850.0 Mbps".into(), peak_rate_text: "925.3 Mbps".into(),
                            disk_rate_text: "34.7 MB/s".into(), throttle_text: None,
                            net_bar: Some(ActiveNetBarData { label: "Download".into(),
                                bytes_text: "8 MB / 30 MB".into(), fraction: 0.28 }),
                            disk_bar: Some(ActiveDiskBarData { label: "Install".into(),
                                percent: 28, fraction: 0.28, indeterminate: false }),
                            fallback_status: None, eta_text: Some(eta.clone()), paused: false,
                        };
                        let mut needs = DownloadTopReadoutNeeds::default();
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            needs = paint_downloads_top_progress(ui.painter(), &layout, &data, true, scale, None, None);
                        });
                        textures.finish(&mut out);
                        let actual_eta = out.shapes.iter().find_map(|shape| {
                            let Shape::Text(text) = &shape.shape else { return None; };
                            if text.galley.text() != eta { return None; }
                            let glyphs: String = text.galley.rows.iter().flat_map(|row|
                                row.row.glyphs.iter().map(|g| g.chr)).collect();
                            let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                            assert!(!text.galley.elided);
                            assert_eq!(normalized(&glyphs), normalized(&eta));
                            assert!(normalized(&glyphs).contains(normalized(&duration).as_str()));
                            assert_contains_rect(shape.clip_rect, ink, "complete ETA glyphs inside its clip");
                            assert_contains_rect(layout.eta_rect, ink, "ETA inside original bottom lane");
                            assert!(!layout.action_btn.intersects(ink), "do not move or cover Pause/Play");
                            Some(ink)
                        });
                        assert_eq!(actual_eta.is_none(), needs.eta, "either intact ETA or passive readout");
                        if width == 1400.0 { assert!(!needs.eta, "wide layout retains original inline ETA"); }
                        else { compact_fallback |= needs.eta; }

                        // A clipped lane cannot pretend that a partial localized
                        // duration is a readable estimate; Options is signalled.
                        let mut clipped = DownloadTopReadoutNeeds::default();
                        let mut clipped_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            let sliver = Rect::from_min_size(layout.eta_rect.min, vec2(9.0, layout.eta_rect.height()));
                            let p = ui.painter().with_clip_rect(sliver);
                            clipped = paint_downloads_top_progress(&p, &layout, &data, true, scale, None, None);
                        });
                        textures.finish(&mut clipped_out);
                        assert!(clipped.eta);
                        assert!(!clipped_out.shapes.iter().any(|shape| matches!(&shape.shape,
                            Shape::Text(text) if text.galley.text() == eta)));

                        // Even a stale caller string cannot be revived on a paused face.
                        data.paused = true;
                        let mut paused = DownloadTopReadoutNeeds::default();
                        let mut paused_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            paused = paint_downloads_top_progress(ui.painter(), &layout, &data, false, scale, None, None);
                        });
                        textures.finish(&mut paused_out);
                        assert!(!paused.eta && download_eta_readout(&data).is_none());
                        assert!(!paused_out.shapes.iter().any(|shape| matches!(&shape.shape,
                            Shape::Text(text) if text.galley.text() == eta)));
                    }
                }
            });
        }
        assert!(compact_fallback, "at least one narrow localized duration requires the passive menu");
    }

    #[test]
    fn w115_re8_downloads_graph_wrapper_owns_mask_and_svg_units() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        let top = Rect::from_min_size(pos2(23.0, 70.0), vec2(1850.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
        let plot = layout.graph_rect;
        let svg_w = plot.width() / 120.5;
        let svg_h = plot.height() / 120.0;
        let mut net = vec![9000.0; DOWNLOADS_GRAPH_SAMPLES + 1];
        net[1..].fill(100.0); // Stale first sample is outside the 120-slot viewBox.
        let disk = [10.0, 30.0, 20.0];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_downloads_active_graph(ui.painter(), &layout, &net, &disk, s);
        });
        textures.finish(&mut out);
        let mut bars = 0;
        let mut has_fade = false;
        let mut has_solid = false;
        let mut disk_segments = 0;
        for clipped in &out.shapes {
            match &clipped.shape {
                Shape::Rect(r) if r.fill.a() > 0 && r.fill.b() > r.fill.r() => {
                    bars += 1;
                    assert!((r.rect.width() - svg_w).abs() < 0.01);
                    assert!((r.rect.height() - 100.0 * svg_h).abs() < 0.01);
                    assert!(r.rect.center().x > plot.left() + 138.0 * s);
                    assert_contains_rect(plot, r.rect, "network bar");
                    if r.rect.center().x < plot.left() + 180.0 * s {
                        has_fade |= r.fill.a() < 128;
                    } else {
                        has_solid |= r.fill.a() == 128;
                    }
                }
                Shape::LineSegment { points, stroke } if stroke.color.g() > stroke.color.b() => {
                    disk_segments += 1;
                    assert!((stroke.width - 2.0 * s).abs() < 0.01);
                    assert!(points.iter().all(|pt| plot.contains(*pt)));
                }
                _ => {}
            }
        }
        assert!(bars > 0 && bars < DOWNLOADS_GRAPH_SAMPLES && has_fade && has_solid);
        assert_eq!(disk_segments, disk.len() - 1);
    }

    #[test]
    fn w47_downloads_graph_distinguishes_missing_slots_from_measured_zero() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        let top = Rect::from_min_size(pos2(23.0, 70.0), vec2(1850.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
        let plot = layout.graph_rect;
        let svg_w = plot.width() / 120.5;
        let rates = [20.0, 0.0, f64::NAN, 10.0, 0.0];
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_downloads_active_graph(ui.painter(), &layout, &rates, &rates, s);
        });
        textures.finish(&mut out);
        let start = DOWNLOADS_GRAPH_SAMPLES - rates.len();
        let x = |i: usize| plot.left() + (start as f32 + i as f32 + 0.5) * svg_w;
        let mut bars = Vec::new();
        let mut lines = Vec::new();
        for clipped in &out.shapes {
            match &clipped.shape {
                Shape::Rect(r) if r.fill.a() > 0 && r.fill.b() > r.fill.r() => {
                    bars.push(r.rect.center().x);
                }
                Shape::LineSegment { points, stroke } if stroke.color.g() > stroke.color.b() => {
                    lines.push(*points);
                }
                _ => {}
            }
        }
        assert_eq!(bars.len(), 2);
        assert!((bars[0] - x(0)).abs() < 0.02 && (bars[1] - x(3)).abs() < 0.02);
        assert_eq!(lines.len(), 2);
        for (points, (from, to)) in lines.iter().zip([(0, 1), (3, 4)]) {
            assert!((points[0].x - x(from)).abs() < 0.02 && (points[1].x - x(to)).abs() < 0.02);
            assert!((points[1].y - plot.bottom()).abs() < 0.02, "measured zero stays at baseline");
        }
    }

    #[test]
    fn w52_download_wave_disk_points_survive_first_sample_and_short_link_gaps() {
        use crate::builtin::downloads::NativeDiskThroughput;

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        let top = Rect::from_min_size(pos2(23.0, 70.0), vec2(1850.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let layout = layout_downloads_active_top_section(top, true, true, false, true, s);
        let plot = layout.graph_rect;
        let svg_w = plot.width() / 120.5;
        let mut paint = |disk: &NativeDiskThroughput| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_downloads_active_graph(ui.painter(), &layout, &[], disk, s);
            });
            textures.finish(&mut out);
            let mut points = Vec::new();
            let mut lines = Vec::new();
            for clipped in out.shapes {
                match clipped.shape {
                    Shape::Circle(c) if c.fill.g() > c.fill.b() => {
                        assert!(plot.contains(c.center));
                        assert!((c.radius - s).abs() < 0.01);
                        points.push(c.center);
                    }
                    Shape::LineSegment { points, stroke } if stroke.color.g() > stroke.color.b() =>
                        lines.push(points),
                    _ => {}
                }
            }
            (points, lines)
        };
        let single = NativeDiskThroughput::from_slices(&[50.0], &[true]);
        let (points, lines) = paint(&single);
        assert!(lines.is_empty());
        assert_eq!(points.len(), 1);
        assert!((points[0].x - (plot.left() + 119.5 * svg_w)).abs() < 0.02);

        // Two neighboring measured buckets separated by a subsecond Link
        // break, then a real zero endpoint and an entirely missing second.
        let mixed = NativeDiskThroughput::from_slices(
            &[300.0, 40.0, 0.0, f64::NAN, 25.0],
            &[false, true, false, false, false],
        );
        let (points, lines) = paint(&mixed);
        let x = |i: usize| plot.left() + (115.5 + i as f32) * svg_w;
        assert_eq!(points.len(), 2);
        assert!((points[0].x - x(0)).abs() < 0.02 && (points[1].x - x(4)).abs() < 0.02);
        assert_eq!(lines.len(), 1);
        assert!((lines[0][0].x - x(1)).abs() < 0.02 && (lines[0][1].x - x(2)).abs() < 0.02);
        assert!((lines[0][1].y - plot.bottom()).abs() < 0.02);
        let zero = NativeDiskThroughput::from_slices(&[0.0], &[true]);
        let (points, lines) = paint(&zero);
        assert!(points.is_empty() && lines.is_empty());
    }

    #[test]
    fn w127_paused_header_draws_one_label_one_compact_track_and_no_active_fills() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let top = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 240.0));
        let layout = layout_downloads_active_top_section(top, false, false, false, true, 1.0);
        let data = ActiveTopSectionData { net_rate_text: "0".into(), peak_rate_text: "2".into(),
            disk_rate_text: "0".into(), throttle_text: None, net_bar: None, disk_bar: None,
            fallback_status: Some("Paused".into()), eta_text: None, paused: true };
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(top), ..Default::default() }, |ui| {
            paint_downloads_top_progress(ui.painter(), &layout, &data, true, 1.0, None, Some(21));
        });
        textures.finish(&mut output);
        let status = layout.fallback_status_rect;
        assert_eq!(output.shapes.iter().filter(|x| matches!(&x.shape, Shape::Text(t)
            if t.galley.job.text == "Paused")).count(), 1);
        assert_eq!(output.shapes.iter().filter(|x| matches!(&x.shape, Shape::Rect(r)
            if status.contains_rect(r.rect) && (r.rect.width() - 217.0).abs() < 0.01
            && r.fill == Color32::from_rgba_unmultiplied(103, 112, 123, 90))).count(), 1);
        assert!(!output.shapes.iter().any(|x| matches!(&x.shape, Shape::Rect(r)
            if status.contains_rect(r.rect) && [STEAM_DOWNLOAD_NET_BLUE, STEAM_DOWNLOAD_DISK_GREEN].contains(&r.fill))));
    }

    #[test]
    fn w115_re8_downloads_paused_hero_uses_same_button_with_play_vector() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        let top = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let layout = layout_downloads_active_top_section(top, false, false, false, true, s);
        let data = ActiveTopSectionData {
            net_rate_text: "0 B/s".into(),
            peak_rate_text: "12 MB/s".into(),
            disk_rate_text: "0 B/s".into(),
            throttle_text: None,
            net_bar: None,
            disk_bar: None,
            fallback_status: Some("Paused".into()),
            eta_text: None,
            paused: true,
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_downloads_active_right_column(ui.painter(), &layout, &data, true, s, None);
        });
        textures.finish(&mut out);
        assert!((layout.action_btn.width() / s - 36.0).abs() < 0.01);
        assert_eq!(out.shapes.iter().filter(|clipped| matches!(&clipped.shape,
            Shape::Rect(r) if r.rect == layout.action_btn && r.fill == SpPalette::FOCUS_BG)).count(), 1);
        assert_eq!(out.shapes.iter().filter(|clipped| matches!(&clipped.shape,
            Shape::Path(path) if path.fill == SpPalette::FOCUS_INK && path.points.len() == 3
                && path.points.iter().all(|pt| layout.action_btn.contains(*pt)))).count(), 1);
    }

    #[test]
    fn w49_friend_name_keeps_known_identity_and_never_shares_a_nonfriend_alias() {
        let mut person = model::Persona {
            steam_id: 42, name: "Profile".into(), nickname: Some("Alias".into()),
            ..Default::default()
        };
        assert_eq!(friend_display_name(&person, true, false), "Alias");
        assert_eq!(friend_display_name(&person, true, true), "Profile (Alias)");
        assert_eq!(friend_display_name(&person, false, true), "Profile");
        person.nickname = Some("Profile".into());
        assert_eq!(friend_display_name(&person, true, true), "Profile");
        person.nickname = Some("  ".into());
        assert_eq!(friend_display_name(&person, true, true), "Profile");
        person.name.clear();
        assert_eq!(friend_display_name(&person, true, true), "42");
        person.nickname = Some("Alias".into());
        assert_eq!(friend_display_name(&person, true, true), "Alias");
        assert_eq!(friend_display_name(&person, false, false), "42");
    }

    #[test]
    fn w49_native_friend_compact_geometry_retains_minimum_target_and_separate_readouts() {
        for scale in [1.0, 1.25, 1.5] {
            let compact_h = native_friend_row_height(scale, true);
            let normal_h = native_friend_row_height(scale, false);
            assert!(compact_h < normal_h && compact_h >= paint::MIN_HIT_TARGET_PX);
            for width in [28.0, 260.0, 840.0] {
                for (height, compact) in [(compact_h, true), (normal_h, false)] {
                    let container = Rect::from_min_size(pos2(12.0, 30.0), vec2(width, height));
                    let row = native_friend_row_layout(container, scale, compact);
                    let badge = row.badge_rect.unwrap();
                    assert_eq!(row.container, container);
                    assert!(container.contains_rect(row.avatar_rect) && container.contains_rect(row.text_rect));
                    assert!(container.contains_rect(badge));
                    assert!(row.avatar_rect.right() <= row.text_rect.left());
                    assert!(row.text_rect.right() <= badge.left());
                }
            }
        }
    }

    #[test]
    fn friends_status_exact_steamos_colors_and_labels() {
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(
                FriendStatus::InGame.accent_color(),
                Color32::from_rgb(0x90, 0xba, 0x3c)
            );
            assert_eq!(
                FriendStatus::Online.accent_color(),
                Color32::from_rgb(0x57, 0xcb, 0xde)
            );
            assert_eq!(
                FriendStatus::Offline.accent_color(),
                Color32::from_rgb(0x89, 0x89, 0x89)
            );
            assert_eq!(FriendStatus::InGame.section_label(), i18n::t!("In-Game"));
            assert_eq!(FriendStatus::Online.section_label(), i18n::t!("Online"));
            assert_eq!(FriendStatus::Offline.section_label(), i18n::t!("Offline"));
        });
    }

    #[test]
    fn friends_collapsible_sections_and_privacy_redaction() {
        crate::builtin::with_language(i18n::Lang::English, || {
            assert_eq!(redact_preview("一起打黑神话吗？", false), "一起打黑神话吗？");
            assert_eq!(redact_preview("一起打黑神话吗？", true), i18n::t!("Message preview hidden"));
            assert_eq!(redact_preview("", true), "");
        });

        let bounds = logical_viewport(1280.0, 800.0, 1.0);
        let msgs = vec![
            ChatMessageView {
                body: "开黑吗？".into(),
                timestamp: "21:05".into(),
                outgoing: false,
            },
            ChatMessageView {
                body: "马上上线！".into(),
                timestamp: "21:06".into(),
                outgoing: true,
            },
        ];

        let expanded = layout_friends_chat_page(
            bounds,
            &[
                FriendSectionSpec { status: FriendStatus::InGame, collapsed: false, count: 2 },
                FriendSectionSpec { status: FriendStatus::Online, collapsed: false, count: 2 },
                FriendSectionSpec { status: FriendStatus::Offline, collapsed: true, count: 5 },
            ],
            &msgs,
            true,
            1.0,
        );

        assert_eq!(expanded.sections[0].rows.len(), 2);
        assert_eq!(expanded.sections[1].rows.len(), 2);
        // Collapsed offline section hides all 5 rows.
        assert!(expanded.sections[2].rows.is_empty());

        // Incoming bubble is left-aligned; outgoing bubble is right-aligned.
        assert!(!expanded.bubbles[0].outgoing);
        assert!(expanded.bubbles[1].outgoing);
        assert!(
            (expanded.bubbles[0].bubble_rect.left() - expanded.chat_messages_rect.left()).abs() < 1e-2
        );
        assert!(
            (expanded.bubbles[1].bubble_rect.right() - expanded.chat_messages_rect.right()).abs() < 1e-2
        );
    }

    #[test]
    fn friends_chat_layout_zero_negative_and_non_overlapping_rects() {
        let bounds = logical_viewport(1920.0, 1080.0, 1.5);
        let msgs = vec![
            ChatMessageView {
                body: "Hello from Steam Deck!".into(),
                timestamp: "10:00".into(),
                outgoing: false,
            },
            ChatMessageView {
                body: "Testing Game Mode chat bubble layout.".into(),
                timestamp: "10:01".into(),
                outgoing: true,
            },
        ];
        let layout = layout_friends_chat_page(
            bounds,
            &[
                FriendSectionSpec { status: FriendStatus::InGame, collapsed: false, count: 2 },
                FriendSectionSpec { status: FriendStatus::Online, collapsed: false, count: 2 },
                FriendSectionSpec { status: FriendStatus::Offline, collapsed: false, count: 1 },
            ],
            &msgs,
            false,
            1.0,
        );

        assert_pairwise_non_overlapping(&[
            ("roster", layout.roster_rect),
            ("chat", layout.chat_rect),
        ]);
        assert_pairwise_non_overlapping(&[
            ("chat.header", layout.chat_header_rect),
            ("chat.messages", layout.chat_messages_rect),
            ("chat.input", layout.chat_input_rect),
        ]);

        let mut roster_items = Vec::new();
        for sec in &layout.sections {
            roster_items.push(("sec.header", sec.header_rect));
            for row in &sec.rows {
                roster_items.push(("sec.row", row.container));
                let mut inner = vec![("row.avatar", row.avatar_rect), ("row.text", row.text_rect)];
                if let Some(b) = row.badge_rect {
                    inner.push(("row.badge", b));
                }
                assert_pairwise_non_overlapping(&inner);
            }
        }
        assert_pairwise_non_overlapping(&roster_items);

        let bubble_items: Vec<(&str, Rect)> = layout
            .bubbles
            .iter()
            .map(|b| ("bubble", b.bubble_rect))
            .collect();
        assert_pairwise_non_overlapping(&bubble_items);
    }

    #[test]
    fn w43_media_loading_grid_reference_geometry_and_clip() {
        let s = STEAMOS_VIEWS_DPR;
        let bounds = Rect::from_min_size(pos2(0.0, 40.0 * s), vec2(1353.5 * s, 490.0 * s));
        let loading = layout_media_loading_grid(bounds, s);
        let live = layout_media_grid_direct(bounds, loading.len(), s);
        assert_eq!(loading.len(), 12);
        assert_eq!(MEDIA_GRID_COLUMNS, 4);
        assert_eq!(loading, live);
        let close = |a: f32, b: f32| assert!((a - b).abs() < 0.001, "{a} != {b}");
        for (idx, tile) in loading.iter().enumerate() {
            close(tile.rect.left() / s, 25.5 + 328.3 * (idx % 4) as f32);
            close(tile.rect.top() / s, 56.0 + 188.0 * (idx / 4) as f32);
            close(tile.rect.width() / s, 316.5);
            close(tile.rect.height() / s, 176.0);
        }
        assert_eq!(loading[11].rect.intersect(bounds).bottom(), bounds.bottom());
    }

    #[test]
    fn w43_media_loading_grid_scales_but_is_clipped_to_its_stage() {
        let bounds = Rect::from_min_size(pos2(25.0, 90.0), vec2(960.0, 340.0));
        let s = 0.71;
        let loading = layout_media_loading_grid(bounds, s);
        let close = |a: f32, b: f32| assert!((a - b).abs() < 0.001, "{a} != {b}");
        close(loading[0].rect.left(), 25.0 + 25.5 * s);
        close(loading[0].rect.top(), 90.0 + 16.0 * s);
        close(loading[1].rect.left() - loading[0].rect.right(), 11.8 * s);
        close(loading[4].rect.top() - loading[0].rect.bottom(), 12.0 * s);
        assert_eq!(loading[11].rect.intersect(bounds).bottom(), bounds.bottom());

        let empty = safe_rect(pos2(f32::NAN, 0.0), vec2(0.0, f32::NAN));
        assert!(!empty.is_positive());
        assert!(layout_media_loading_grid(empty, s).iter().all(|tile| !tile.rect.is_positive()));
    }

    #[test]
    fn re5_media_grid_only_clips_paint_a_caption_and_pending_is_not_black() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 760.0));
            let tiles = layout_media_grid_direct(bounds, 4, 1.0);
            let tex = egui::TextureId::User(37);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(0.0), ..Default::default() }, |ui| {
                let p = ui.painter();
                paint_media_grid_tile(p, &tiles[0], MediaGridPreview::Pending, None, false, 1.0);
                paint_media_grid_tile(p, &tiles[1], MediaGridPreview::Unavailable, None, false, 1.0);
                paint_media_grid_tile(p, &tiles[2], MediaGridPreview::Texture(tex, [384, 216]), None, false, 1.0);
                paint_media_grid_tile(p, &tiles[3], MediaGridPreview::Texture(tex, [384, 216]), Some("2:59"), true, 1.0);
            });
            textures.finish(&mut out);
            let captions: Vec<_> = out.shapes.iter().filter_map(|sh| match &sh.shape {
                Shape::Text(t) => Some(t.galley.job.text.as_str()),
                _ => None,
            }).collect();
            let expected = format!("{} Video · 2:59", ui::icons::PLAY);
            assert_eq!(captions, [expected.as_str()]);
            let scrims = out.shapes.iter().filter(|s| matches!(&s.shape,
                Shape::Rect(r) if r.fill == MEDIA_GRID_BADGE_SCRIM && r.stroke.width == 0.0)).count();
            assert_eq!(scrims, 1);
            let boxes = out.shapes.iter().filter(|s| matches!(&s.shape,
                Shape::Rect(r) if r.fill == MEDIA_GRID_MATTE && r.stroke.width == 0.0)).count();
            assert_eq!(boxes, 4);
            assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                Shape::Mesh(m) if m.texture_id == tex)).count(), 2);
        });
    }

    #[test]
    fn re5_media_loading_field_paints_inert_nondark_bays_and_one_focus_frame() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_size(pos2(0.0, 40.0), vec2(1353.5, 400.0));
        let clip = Rect::from_min_max(pos2(0.0, 56.0), pos2(1353.5, 280.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(0.0), ..Default::default() }, |ui| {
            paint_media_loading_grid(&ui.painter().with_clip_rect(clip), bounds, true, 1.0);
        });
        textures.finish(&mut out);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == MEDIA_GRID_MATTE)).count(), 8);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.stroke.width > 0.0 && r.stroke.color == Color32::WHITE)).count(), 1);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(_))));
    }

    #[test]
    fn re5_media_pinned_image_decoder_normalizes_cmyk_rgb_gray_and_rgba() {
        use std::io::Cursor;
        let decode = |bytes: &[u8]| image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format().unwrap().decode().unwrap().into_rgba8();
        let cmyk = decode(RE5_TEST_CMYK_JPEG);
        let red = cmyk.get_pixel(1, 1).0;
        assert!(red[0] > 240 && red[1] < 16 && red[2] < 16 && red[3] == 255, "{red:?}");
        let encode = |im: image::DynamicImage, format: image::ImageFormat| {
            let mut bytes = Cursor::new(Vec::new());
            im.write_to(&mut bytes, format).unwrap();
            bytes.into_inner()
        };
        let rgb = image::RgbImage::from_pixel(4, 3, image::Rgb([15, 155, 80]));
        let rgb = decode(&encode(rgb.into(), image::ImageFormat::Jpeg));
        let rgb = rgb.get_pixel(1, 1).0;
        assert!(rgb[0].abs_diff(15) <= 8 && rgb[1].abs_diff(155) <= 8 && rgb[2].abs_diff(80) <= 8);
        assert_eq!(rgb[3], 255);
        let gray = image::GrayImage::from_pixel(4, 3, image::Luma([175]));
        let gray = decode(&encode(gray.into(), image::ImageFormat::Jpeg));
        assert_eq!(gray.get_pixel(1, 1).0, [175, 175, 175, 255]);
        let rgba = image::RgbaImage::from_pixel(4, 3, image::Rgba([15, 155, 80, 96]));
        let rgba = decode(&encode(rgba.into(), image::ImageFormat::Png));
        assert_eq!(rgba.get_pixel(1, 1).0, [15, 155, 80, 96]);
    }

    #[test]
    fn w43_media_decoded_texture_overrides_placeholder() {
        let tile = Rect::from_min_size(Pos2::ZERO, vec2(449.0, 250.0));
        assert!(media_texture_is_drawable(tile, [1920, 1080]));
        assert!(media_texture_is_drawable(tile, [100, 250]));
        assert!(!media_texture_is_drawable(tile, [0, 1080]));
        assert!(!media_texture_is_drawable(tile, [1920, 0]));
        assert!(!media_texture_is_drawable(safe_rect(Pos2::ZERO, vec2(1.0, 250.0)), [1920, 1080]));
    }

    #[test]
    fn media_gallery_1080p_142_and_800p_100_percent_4col_316_5x176_grid() {
        // Case A: 1080p @ 1.42× SteamOS reference (1920×1080)
        let vp_1080p = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        // Case B: 1080p @ 150% DPI scaling -> 1280x720 logical points
        let vp_1080p_150 = logical_viewport(1920.0, 1080.0, 1.5);
        assert!((vp_1080p_150.width() - 1280.0).abs() < 1e-3);
        assert!((vp_1080p_150.height() - 720.0).abs() < 1e-3);

        // Case C: 800p @ 100% DPI scaling (Steam Deck native) -> 1280x800 logical points
        let vp_800p_100 = logical_viewport(1280.0, 800.0, 1.0);
        assert!((vp_800p_100.width() - 1280.0).abs() < 1e-3);
        assert!((vp_800p_100.height() - 800.0).abs() < 1e-3);

        let ref_gallery = layout_media_gallery(vp_1080p, 8, STEAMOS_VIEWS_DPR);
        assert!((ref_gallery.tiles[0].rect.width() / STEAMOS_VIEWS_DPR - MEDIA_TILE_REF_W_CSS).abs() < 0.5);
        assert!((ref_gallery.tiles[0].rect.height() / STEAMOS_VIEWS_DPR - MEDIA_TILE_REF_H_CSS).abs() < 0.5);

        for (label, vp, scale) in [
            ("1080p@1.42", vp_1080p, STEAMOS_VIEWS_DPR),
            ("1080p@150%", vp_1080p_150, 1.0),
            ("800p@100%", vp_800p_100, 1.0),
        ] {
            let gallery = layout_media_gallery(vp, 9, scale);
            assert_eq!(gallery.tiles.len(), 9, "{label}");
            assert!(!rects_overlap(gallery.header_rect, gallery.grid_rect), "{label}");
            assert_contains_rect(gallery.header_rect, gallery.filter_pill_rect, label);

            // Verify 4-column indexing and strict 316.5:176 aspect ratio on every tile.
            let mut rects = vec![("filter_pill", gallery.filter_pill_rect)];
            for (idx, tile) in gallery.tiles.iter().enumerate() {
                assert_eq!(tile.index, idx);
                assert_eq!(tile.row, idx / 4);
                assert_eq!(tile.col, idx % 4);
                assert_non_negative(tile.rect, label);
                assert_non_negative(tile.local_badge_rect, label);
                assert_contains_rect(tile.rect, tile.local_badge_rect, label);

                let aspect = tile.rect.width() / tile.rect.height();
                assert!(
                    (aspect - MEDIA_TILE_ASPECT).abs() < 1e-3,
                    "{label}: expected 316.5:176 aspect, got {aspect} for {:?}",
                    tile.rect
                );
                rects.push(("tile", tile.rect));
            }
            assert_pairwise_non_overlapping(&rects);

            // Dropdown options sit cleanly below filter pill without overlapping each other.
            let opts = layout_media_filter_dropdown(gallery.filter_pill_rect, 4, vp, scale);
            assert_eq!(opts.len(), 4);
            let mut opt_rects: Vec<(&str, Rect)> = vec![("filter_pill", gallery.filter_pill_rect)];
            for r in &opts {
                opt_rects.push(("dropdown_opt", *r));
            }
            assert_pairwise_non_overlapping(&opt_rects);
        }
    }

    #[test]
    fn tiny_viewport_all_views_zero_negative_and_non_overlapping_rects() {
        let tiny = Rect::from_min_size(Pos2::ZERO, vec2(40.0, 30.0));

        let dl = layout_downloads_active_top_section(tiny, true, true, true, true, 1.0);
        assert_non_negative(dl.left_rect, "tiny.dl.left");
        assert_non_negative(dl.right_rect, "tiny.dl.right");
        assert_non_negative(dl.graph_rect, "tiny.dl.graph");
        assert_non_negative(dl.action_btn, "tiny.dl.action_btn");
        if let Some(nb) = dl.net_bar {
            assert_non_negative(nb.label_row, "tiny.dl.net_lbl");
            assert_non_negative(nb.bar_rect, "tiny.dl.net_bar");
        }
        if let Some(db) = dl.disk_bar {
            assert_non_negative(db.label_row, "tiny.dl.disk_lbl");
            assert_non_negative(db.bar_rect, "tiny.dl.disk_bar");
        }

        let fc = layout_friends_chat_page(
            tiny,
            &[
                FriendSectionSpec { status: FriendStatus::InGame, collapsed: false, count: 1 },
                FriendSectionSpec { status: FriendStatus::Online, collapsed: false, count: 1 },
            ],
            &[ChatMessageView {
                body: "Hi".into(),
                timestamp: "00:00".into(),
                outgoing: true,
            }],
            true,
            1.0,
        );
        assert_non_negative(fc.roster_rect, "tiny.fc.roster");
        assert_non_negative(fc.chat_rect, "tiny.fc.chat");
        assert_non_negative(fc.chat_messages_rect, "tiny.fc.messages");
        for b in &fc.bubbles {
            assert_non_negative(b.bubble_rect, "tiny.fc.bubble");
        }

        let mg = layout_media_gallery(tiny, 3, 1.0);
        assert_non_negative(mg.header_rect, "tiny.mg.header");
        assert_non_negative(mg.filter_pill_rect, "tiny.mg.pill");
        for t in &mg.tiles {
            assert_non_negative(t.rect, "tiny.mg.tile");
            assert_non_negative(t.local_badge_rect, "tiny.mg.badge");
        }
    }

    #[test]
    fn sp_css_neutral_grey_palette_calibration() {
        assert_eq!(STEAM_BG_DEEP, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(STEAM_SURFACE, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(STEAM_SURFACE_ELEVATED, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(STEAM_SURFACE_HOVER, Color32::from_rgb(0x2d, 0x32, 0x3d));
        assert_eq!(STEAM_BORDER_SUBTLE, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(STEAM_DOWNLOAD_NET_BLUE, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(STEAM_DOWNLOAD_DISK_GREEN, Color32::from_rgb(0x59, 0xbf, 0x40));
        assert_eq!(STEAM_FOCUS_RING, Color32::from_rgb(0xff, 0xff, 0xff));
    }

    #[test]
    fn badge_and_private_previews_follow_each_language_switch() {
        for (lang, badge, hidden) in [
            (i18n::Lang::English, "Local only", "Message preview hidden"),
            (i18n::Lang::Spanish, "Solo local", "Vista previa del mensaje oculta"),
            (i18n::Lang::French, "Local uniquement", "Aperçu du message masqué"),
            (i18n::Lang::Russian, "Только локально", "Предпросмотр сообщения скрыт"),
            (i18n::Lang::SimplifiedChinese, "仅本地", "已隐藏消息内容"),
        ] {
            crate::builtin::with_language(lang, || {
                let painted = local_only_badge();
                assert_eq!(painted, badge);
                assert_eq!(redact_preview("secret", true), hidden);
                assert_eq!(redact_preview("", true), "");
                assert_eq!(redact_preview("secret", false), "secret");
            });
        }
    }

    #[test]
    fn fitted_copy_wraps_without_eliding_and_focus_has_only_one_inside_stroke() {
        let text = "Long localization / 通知设置和控制器布局";
        let band = Rect::from_min_size(pos2(16.0, 16.0), vec2(104.0, 82.0));
        for dpi in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            ctx.set_pixels_per_point(dpi);
            let mut output = ctx.run_ui(Default::default(), |ui| {
                fit_label(ui.painter(), band, Align2::CENTER_CENTER, text,
                          egui::FontId::proportional(15.0), Color32::WHITE);
                paint_focus_glow_ring(ui.painter(), band, 8.0, 1.0);
            });
            textures.finish(&mut output);
            let label = output.shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(t) if t.galley.job.text == text => Some(t), _ => None,
            }).expect("localized copy");
            assert!(!label.galley.elided && label.galley.rows.len() > 1);
            assert!(band.expand(0.1).contains_rect(Rect::from_min_size(label.pos, label.galley.size())));
            assert_eq!(output.shapes.iter().filter(|shape| matches!(&shape.shape,
                Shape::Rect(r) if r.rect == band && r.stroke.color == STEAM_FOCUS_RING
                    && r.stroke_kind == StrokeKind::Inside)).count(), 1);
        }
    }

    #[test]
    fn w36_friends_300_clip_has_bounded_mesh_and_real_total() {
        crate::builtin::with_language(i18n::Lang::English, || {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        // Use deterministic egui fonts without reading system fonts or a user profile.
        let mut defs = egui::FontDefinitions::default();
        let base = defs.families[&egui::FontFamily::Proportional].clone();
        for family in ["bold", "semibold"] {
            defs.families.insert(egui::FontFamily::Name(family.into()), base.clone());
        }
        ctx.set_fonts(defs);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut render = |top: f32, supply: usize, collapsed: bool| {
            let rr = |x, y, w, h| Rect::from_min_size(pos2(x, y), vec2(w, h));
            let layout = FriendSectionLayout {
                status: FriendStatus::Online, collapsed, header_rect: rr(32.0, top, 1200.0, 48.0),
                rows: (0..supply).map(|i| {
                    let y = top + 58.0 + i as f32 * 72.0;
                    FriendRowLayout { container: rr(32.0, y, 1200.0, 64.0),
                        avatar_rect: rr(40.0, y + 8.0, 48.0, 48.0),
                        text_rect: rr(102.0, y + 8.0, 1032.0, 48.0),
                        badge_rect: Some(rr(1192.0, y + 20.0, 24.0, 24.0)) }
                }).collect(),
            };
            let entries = (0..supply).map(|i| FriendEntryView {
                name: format!("Friend {i:03}"), status: FriendStatus::Online,
                activity: "Online".into(), last_preview: None, unread_count: (i % 3) as u32,
            }).collect::<Vec<_>>();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint_friend_section_window(&ui.painter().with_clip_rect(screen), &layout, &entries,
                                            300, false, Some(1), 1.0);
            });
            textures.finish(&mut out);
            let count = out.shapes.iter().filter(|s| !matches!(s.shape, egui::Shape::Noop)).count();
            let header = out.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.job.text.ends_with("(300)")));
            let vertices: usize = ctx.tessellate(out.shapes, out.pixels_per_point).iter().map(|p|
                match &p.primitive { egui::epaint::Primitive::Mesh(m) => m.vertices.len(), _ => 0 }).sum();
            (count, vertices, header)
        };
        let full = render(0.0, 300, false);
        let window = render(0.0, 10, false);
        assert_eq!(full, window, "offscreen rows contribute zero shapes and vertices");
        assert!(full.2 && full.0 > 0 && full.1 > 0);
        assert!(full.0 < 450 && full.1 < 4000, "300-friend section: {full:?}");
        assert!(render(0.0, 0, true).2, "collapsed header must still say 300");
        assert_eq!(render(800.0, 300, false), (0, 0, false));
        eprintln!("W36 300-friend section 1280x720: {} shapes, {} vertices", full.0, full.1);
        });
    }

    #[test]
    fn friend_section_and_filter_pill_paint_vector_chevrons_without_tofu_glyphs() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(600.0, 400.0));
        let collapsed_sec = FriendSectionLayout {
            status: FriendStatus::Online,
            collapsed: true,
            header_rect: Rect::from_min_size(pos2(20.0, 20.0), vec2(320.0, 36.0)),
            rows: Vec::new(),
        };
        let expanded_sec = FriendSectionLayout {
            status: FriendStatus::InGame,
            collapsed: false,
            header_rect: Rect::from_min_size(pos2(20.0, 70.0), vec2(320.0, 36.0)),
            rows: Vec::new(),
        };
        let pill_rect = Rect::from_min_size(pos2(20.0, 130.0), vec2(260.0, 38.0));
        let closed_filter = MediaFilterState {
            selected_game: None,
            dropdown_open: false,
            total_matching: 4,
        };
        let open_filter = MediaFilterState {
            selected_game: Some("TUNIC".into()),
            dropdown_open: true,
            total_matching: 2,
        };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_friend_section(ui.painter(), &collapsed_sec, &[], false, None, 1.0);
            paint_friend_section(ui.painter(), &expanded_sec, &[], false, None, 1.0);
            paint_filter_dropdown_pill(ui.painter(), pill_rect, &closed_filter, false, 1.0);
            paint_filter_dropdown_pill(ui.painter(), pill_rect, &open_filter, true, 1.0);
        });
        textures.finish(&mut out);

        let triangles = out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Path(p) if p.closed && p.points.len() == 3))
            .count();
        assert_eq!(triangles, 4, "all 4 chevron/dropdown indicators must be vector triangles");

        for shape in &out.shapes {
            if let egui::Shape::Text(t) = &shape.shape {
                let txt = t.galley.job.text.as_str();
                assert!(
                    !txt.contains('▸') && !txt.contains('▾') && !txt.contains('▴'),
                    "painted text must not contain missing-glyph triangle characters: {txt:?}"
                );
            }
        }
    }

    #[test]
    fn views_hit_targets_meet_44px_floor_and_nan_scale_resilience() {
        let vp = logical_viewport(1920.0, 1080.0, 1.5); // 1280x720
        for scale in [0.67_f32, 1.0, 1.5, f32::NAN, -1.0, f32::INFINITY] {
            let fc = layout_friends_chat_page(
                vp,
                &[FriendSectionSpec { status: FriendStatus::Online, collapsed: false, count: 1 }],
                &[],
                false,
                scale,
            );
            assert_non_negative(fc.chat_input_rect, "chat_input_rect");
            assert!(
                fc.chat_input_rect.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3,
                "scale={scale}: chat_input_rect height {} < 44px",
                fc.chat_input_rect.height()
            );

            let mg = layout_media_gallery(vp, 3, scale);
            assert_non_negative(mg.filter_pill_rect, "media filter_pill_rect");
            assert!(
                mg.filter_pill_rect.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3,
                "scale={scale}: filter_pill_rect height {} < 44px",
                mg.filter_pill_rect.height()
            );
            let opts = layout_media_filter_dropdown(mg.filter_pill_rect, 3, vp, scale);
            for opt in opts {
                assert_non_negative(opt, "media dropdown opt");
                assert!(
                    opt.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3,
                    "scale={scale}: dropdown opt height {} < 44px",
                    opt.height()
                );
            }

            let dl = layout_downloads_active_top_section(
                Rect::from_min_size(Pos2::ZERO, vec2(vp.width(), DOWNLOADS_BANNER_HEIGHT_CSS)),
                true,
                true,
                false,
                true,
                scale,
            );
            assert_non_negative(dl.left_rect, "dl.left");
            assert_non_negative(dl.right_rect, "dl.right");
            assert_non_negative(dl.action_btn, "dl.action_btn");
            let row = layout_download_queue_row(
                Rect::from_min_size(Pos2::ZERO, vec2(vp.width(), DOWNLOADS_ROW_HEIGHT_CSS)),
                scale,
            );
            assert!(row.action_rect.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
        }

        // NaN bounds produce strictly finite non-negative rects.
        let nan_bounds = Rect::from_min_max(pos2(f32::NAN, f32::INFINITY), pos2(f32::NEG_INFINITY, f32::NAN));
        let fc_nan = layout_friends_chat_page(nan_bounds, &[], &[], false, f32::NAN);
        assert_non_negative(fc_nan.bounds, "nan fc bounds");
        assert_non_negative(fc_nan.chat_input_rect, "nan fc input");
        let mg_nan = layout_media_gallery(nan_bounds, 2, f32::NAN);
        assert_non_negative(mg_nan.bounds, "nan mg bounds");
        assert_non_negative(mg_nan.filter_pill_rect, "nan mg pill");
    }

    #[test]
    fn format_download_meta_suppresses_empty_and_dangling_separators() {
        assert_eq!(format_download_meta(&["Downloading", "1.2 GB / 4.0 GB", "5 min left"]), "Downloading  ·  1.2 GB / 4.0 GB  ·  5 min left");
        assert_eq!(format_download_meta(&["Paused", "1.2 GB / 4.0 GB", ""]), "Paused  ·  1.2 GB / 4.0 GB");
        assert_eq!(format_download_meta(&["Paused", "", "   "]), "Paused");
        assert_eq!(format_download_meta(&["", "   ", ""]), "");
        let joined = format_download_meta(&["Verifying", "", "2 min left"]);
        assert_eq!(joined, "Verifying  ·  2 min left");
        assert!(!joined.ends_with("  ·  "));
        assert!(!joined.starts_with("  ·  "));
    }

    #[test]
    fn b8_steam_views_css_scale_eliminates_130_percent_double_inflation() {
        let screen_1080p = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        // Double-inflated handheld scale (1.5 * 1.3 = 1.95) clamps to single 1.42x at 100% text.
        let standard = steam_views_css_scale(screen_1080p, 1.95, 1.0, true, false);
        assert!((standard - STEAMOS_VIEWS_DPR).abs() < 1e-3);
        // Smaller desktop scale (1.0) is never artificially enlarged.
        assert!((steam_views_css_scale(screen_1080p, 1.0, 1.0, true, false) - 1.0).abs() < 1e-3);
        // Accessibility text zoom or high-contrast preserves explicit scale.
        assert!((steam_views_css_scale(screen_1080p, 1.95, 1.0, false, false) - 1.95).abs() < 1e-3);
        assert!((steam_views_css_scale(screen_1080p, 1.95, 1.0, true, true) - 1.95).abs() < 1e-3);
    }

    #[test]
    fn b8_downloads_compact_rows_match_142_golden() {
        let s = STEAMOS_VIEWS_DPR;
        let row = layout_download_queue_row(
            Rect::from_min_size(pos2(12.0 * s, 376.0 * s), vec2(1329.5 * s, DOWNLOADS_ROW_HEIGHT_CSS * s)),
            s,
        );
        assert!((row.container.height() / s - DOWNLOADS_ROW_HEIGHT_CSS).abs() < 1e-2);
        assert!((row.art_rect.width() / s - DOWNLOADS_ART_WIDTH_CSS).abs() < 0.5);
        assert!((row.art_rect.height() / s - DOWNLOADS_ART_HEIGHT_CSS).abs() < 0.5);
        assert!(row.action_rect.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
    }

    #[test]
    fn b8_media_dual_card_list_2_to_1_split_and_local_only_badge() {
        let vp = Rect::from_min_size(pos2(39.76, 120.0), vec2(1840.48, 860.0));
        let s = STEAMOS_VIEWS_DPR;
        let list = layout_media_list(vp, 3, s);
        assert_eq!(list.rows.len(), 3);
        let row = &list.rows[0];
        assert!((row.container.height() / s - MEDIA_LIST_ROW_HEIGHT_CSS).abs() < 1e-2);
        let ratio = row.left_card.width() / row.right_card.width();
        assert!((ratio - 2.0).abs() < 0.02, "expected 2:1 dual-card split, got {ratio}");
        assert!((row.right_card.left() - row.left_card.right() - MEDIA_LIST_CARD_GAP_CSS * s).abs() < 0.1);
        assert_contains_rect(row.right_card, row.thumb_rect, "list thumb in right card");
        assert_contains_rect(row.left_card, row.local_badge_rect, "list badge in left card");
        assert!((row.thumb_rect.width() / s - MEDIA_LIST_THUMB_W_CSS).abs() < 0.5);
        assert!((row.thumb_rect.height() / s - MEDIA_LIST_THUMB_H_CSS).abs() < 0.5);
        assert_pairwise_non_overlapping(&[
            ("row0", list.rows[0].container),
            ("row1", list.rows[1].container),
            ("row2", list.rows[2].container),
        ]);
    }

    #[test]
    fn b8_search_centered_pills_and_7col_172x80_5_landscape_grid() {
        let s = STEAMOS_VIEWS_DPR;
        let bounds = Rect::from_min_size(pos2(54.0, 80.0), vec2(1812.0, 48.0));
        let widths = [96.0 * s, 112.0 * s, 108.0 * s, 100.0 * s];
        let pills = layout_centered_search_pills(bounds, &widths, s);
        assert_eq!(pills.pills.len(), 4);
        let lb = pills.lb_rect.expect("LB flank");
        let rb = pills.rb_rect.expect("RB flank");
        let group_center = (lb.left() + rb.right()) * 0.5;
        assert!((group_center - bounds.center().x).abs() < 1e-2, "pills must be horizontally centered");
        let mut pill_pairs: Vec<(&str, Rect)> = vec![("lb", lb), ("rb", rb)];
        for r in &pills.pills {
            assert!(r.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
            pill_pairs.push(("pill", *r));
        }
        assert_pairwise_non_overlapping(&pill_pairs);

        let grid = layout_search_results_grid(54.0, 148.0, 1812.0, 10, s);
        assert_eq!(grid.columns, SEARCH_GRID_COLUMNS);
        assert_eq!(grid.cards.len(), 10);
        let c0 = &grid.cards[0];
        assert!((c0.art_rect.width() / s - SEARCH_CARD_REF_W_CSS).abs() < 0.5);
        assert!((c0.art_rect.height() / s - SEARCH_CARD_REF_H_CSS).abs() < 0.5);
        assert!((grid.cards[7].art_rect.top() - grid.cards[0].art_rect.top() - SEARCH_CARD_ROW_PITCH_CSS * s).abs() < 0.5);
        let card_pairs: Vec<(&str, Rect)> = grid.cards.iter().map(|c| ("card", c.container)).collect();
        assert_pairwise_non_overlapping(&card_pairs);
    }

    #[test]
    fn sh5_views_focus_uses_white_inversion_and_sharp_frame_without_cyan_glow() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            // 1. Focused filter dropdown pill -> `#FFFFFF` fill, zero cyan glow ring.
            let pill = Rect::from_min_size(pos2(20.0, 20.0), vec2(260.0, 44.0));
            let filter = MediaFilterState { selected_game: None, dropdown_open: false, total_matching: 3 };
            paint_filter_dropdown_pill(p, pill, &filter, true, 1.0);

            // 2. Focused friend row -> `#FFFFFF` fill, zero cyan glow ring.
            let sec = FriendSectionLayout {
                status: FriendStatus::Online,
                collapsed: false,
                header_rect: Rect::from_min_size(pos2(20.0, 80.0), vec2(400.0, 32.0)),
                rows: vec![FriendRowLayout {
                    container: Rect::from_min_size(pos2(20.0, 120.0), vec2(400.0, 56.0)),
                    avatar_rect: Rect::from_min_size(pos2(28.0, 128.0), vec2(40.0, 40.0)),
                    text_rect: Rect::from_min_size(pos2(80.0, 128.0), vec2(300.0, 40.0)),
                    badge_rect: None,
                }],
            };
            let entry = FriendEntryView {
                name: "Gordon".into(),
                status: FriendStatus::Online,
                activity: "Online".into(),
                last_preview: None,
                unread_count: 0,
            };
            paint_friend_section_window(p, &sec, &[entry], 1, false, Some(0), 1.0);

            // 3. Focused media list row & search card -> sharp 0px `#FFFFFF` inside stroke, zero cyan glow.
            let list = layout_media_list(Rect::from_min_size(pos2(20.0, 200.0), vec2(900.0, 200.0)), 1, 1.0);
            let media_entry = MediaItemView {
                title: "Shot".into(),
                game_name: "Half-Life 2".into(),
                timestamp: "Today".into(),
                clip_duration: None,
                local_only: true,
            };
            paint_media_list_row(p, &list.rows[0], &media_entry, None, false, true, 1.0);

            let grid = layout_search_results_grid(20.0, 420.0, 900.0, 1, 1.0);
            paint_search_landscape_card(p, &grid.cards[0], "Portal 2", None, "Library", true, 1.0);
        });
        textures.finish(&mut out);

        // Zero legacy Aurora cyan glow strokes (`#66C0F4` / `#1A9FFF` outline) across all four surfaces.
        let cyan_strokes = out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.stroke.width > 0.0
                && (r.stroke.color == Color32::from_rgb(0x66, 0xc0, 0xf4)
                    || r.stroke.color == STEAM_DOWNLOAD_NET_BLUE)
        )).count();
        assert_eq!(cyan_strokes, 0, "SteamGameMode views must emit zero cyan glow focus rings");

        // White inversion fills present for focused filter pill & focused friend row.
        let white_fills = out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG
        )).count();
        assert!(white_fills >= 2, "expected >= 2 white focus inversion fills, got {white_fills}");

        // Crisp sharp white inside strokes present for focused media list row & search card.
        let sharp_white_strokes = out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.stroke.color == SpPalette::FOCUS_BG
                && r.stroke_kind == StrokeKind::Inside
                && r.corner_radius == CornerRadius::ZERO
        )).count();
        assert!(sharp_white_strokes >= 2, "expected >= 2 sharp white inside focus frames, got {sharp_white_strokes}");
    }

    #[test]
    fn re3_downloads_240px_top_section_and_active_split_match_golden() {
        let s = STEAMOS_VIEWS_DPR;
        assert_eq!(DOWNLOADS_BANNER_HEIGHT_CSS, 240.0);
        let top_rect = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, DOWNLOADS_BANNER_HEIGHT_CSS * s));
        let active = layout_downloads_active_top_section(top_rect, true, false, false, true, s);
        assert!((active.top_rect.bottom() / s - 240.0).abs() < 0.5);
        assert!((active.left_rect.width() / s - 743.66).abs() < 2.0);
        assert!((active.right_rect.top() / s - 40.0).abs() < 0.5);
        assert!((active.right_rect.bottom() / s - 240.0).abs() < 0.5);
    }

    #[test]
    fn re3_media_direct_grid_y56_and_list_date_game_headers() {
        let s = STEAMOS_VIEWS_DPR;
        // Header bottom is 40 CSS px; direct grid starts at 40 + 16 = 56 CSS px (`tb1d1.media.grid.layout.json`).
        let header_bottom = 40.0 * s;
        let view = Rect::from_min_max(pos2(0.0, header_bottom), pos2(1920.0, 1080.0 - 41.5 * s));
        let tiles = layout_media_grid_direct(view, 8, s);
        assert_eq!(tiles.len(), 8);
        assert!((tiles[0].rect.left() / s - MEDIA_GRID_PAD_X_CSS).abs() < 0.5);
        assert!((tiles[0].rect.top() / s - 56.0).abs() < 0.5);
        assert!((tiles[0].rect.width() / s - MEDIA_TILE_REF_W_CSS).abs() < 0.5);
        assert!((tiles[0].rect.height() / s - MEDIA_TILE_REF_H_CSS).abs() < 0.5);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let date_r = Rect::from_min_size(pos2(24.0, 44.0), vec2(400.0, MEDIA_LIST_DATE_HEADER_H_CSS));
            let game_r = Rect::from_min_size(pos2(24.0, 76.0), vec2(400.0, MEDIA_LIST_GAME_SUBHEADER_H_CSS));
            paint_media_list_date_header(p, date_r, "3 days ago", 1.0);
            paint_media_list_game_subheader(ui, p, game_r, Some(70300), "VVVVVV", 1.0);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Text(t) if t.galley.job.text == "3 days ago")));
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Text(t) if t.galley.job.text == "VVVVVV")));
    }

    #[test]
    fn re3_search_5_tabs_centered_and_collapsable_friend_group_row() {
        let s = STEAMOS_VIEWS_DPR;
        let bounds = Rect::from_min_size(pos2(54.0, 74.0), vec2(1812.0, 48.0));
        let widths = [92.0 * s, 96.0 * s, 94.0 * s, 92.0 * s, 88.0 * s];
        let pills = layout_centered_search_pills(bounds, &widths, s);
        assert_eq!(pills.pills.len(), 5);
        let lb = pills.lb_rect.expect("LB flank");
        let rb = pills.rb_rect.expect("RB flank");
        assert!(((lb.left() + rb.right()) * 0.5 - bounds.center().x).abs() < 1e-2);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 300.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint_collapsable_friend_group_row(
                ui.painter(),
                Rect::from_min_size(pos2(20.0, 20.0), vec2(500.0, 44.0)),
                FriendStatus::InGame,
                3,
                false,
                true,
                1.0,
            );
            paint_collapsable_friend_group_row(
                ui.painter(),
                Rect::from_min_size(pos2(20.0, 72.0), vec2(500.0, 44.0)),
                FriendStatus::Offline,
                12,
                true,
                false,
                1.0,
            );
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG)));
        let triangles = out.shapes.iter().filter(|sh| matches!(&sh.shape, Shape::Path(p) if p.closed && p.points.len() == 3)).count();
        assert_eq!(triangles, 2);
    }

    #[test]
    fn m29e_media_list_row_clip_bar_and_no_duration_duplication_and_screenshot_has_no_blue_bar() {
        fn collect_shapes(shape: &Shape, rects: &mut Vec<(Rect, Color32, f32)>, texts: &mut Vec<(Pos2, String)>) {
            match shape {
                Shape::Rect(r) => rects.push((r.rect, r.fill, r.stroke.width)),
                Shape::Text(t) => texts.push((t.pos, t.galley.text().to_owned())),
                Shape::Vec(shapes) => {
                    for s in shapes {
                        collect_shapes(s, rects, texts);
                    }
                }
                _ => {}
            }
        }
        crate::builtin::with_language(i18n::Lang::English, || {
            for scale in [1.0_f32, STEAMOS_VIEWS_DPR, 1.5] {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5 * scale, 400.0 * scale));
                let row_rect = Rect::from_min_size(
                    pos2(28.0 * scale, 24.0 * scale),
                    vec2(1297.5 * scale, MEDIA_LIST_ROW_HEIGHT_CSS * scale),
                );
                let layout = layout_media_list_single_row(row_rect, scale);

                // Screenshot row must emit zero #1A9FFF accent bars.
                let shot_item = MediaItemView {
                    title: "boss_shot.png".into(),
                    game_name: "VVVVVV".into(),
                    timestamp: "1.2 MB".into(),
                    clip_duration: None,
                    local_only: true,
                };
                let mut shot_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_media_list_row(ui.painter(), &layout, &shot_item, None, false, false, scale);
                });
                crate::test_textures::finish_frame(&ctx, &mut shot_out);
                let mut shot_rects = Vec::new();
                let mut shot_texts = Vec::new();
                for s in &shot_out.shapes {
                    collect_shapes(&s.shape, &mut shot_rects, &mut shot_texts);
                }
                assert!(
                    !shot_rects.iter().any(|(_, fill, stroke_w)| *fill == STEAM_DOWNLOAD_NET_BLUE && *stroke_w == 0.0),
                    "screenshot list row must not emit a #1A9FFF recording bar at scale {scale}"
                );
                assert!(shot_texts.iter().any(|(pos, text)| text == "Screenshots" && layout.right_card.contains(*pos)));

                // Clip row paints #1A9FFF bar strictly below thumb_rect (non-overlapping)
                // and displays duration once on the right card without duplicating it on the left.
                let clip_item = MediaItemView {
                    title: "aurora_clip_70.mp4".into(),
                    game_name: "VVVVVV".into(),
                    timestamp: "42.0 MB".into(),
                    clip_duration: Some("2:59".into()),
                    local_only: true,
                };
                let mut clip_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    paint_media_list_row(ui.painter(), &layout, &clip_item, None, false, false, scale);
                });
                crate::test_textures::finish_frame(&ctx, &mut clip_out);
                let mut clip_rects = Vec::new();
                let mut clip_texts = Vec::new();
                for s in &clip_out.shapes {
                    collect_shapes(&s.shape, &mut clip_rects, &mut clip_texts);
                }
                let blue_bars: Vec<Rect> = clip_rects
                    .iter()
                    .filter(|(_, fill, stroke_w)| *fill == STEAM_DOWNLOAD_NET_BLUE && *stroke_w == 0.0)
                    .map(|(r, _, _)| *r)
                    .collect();
                assert_eq!(blue_bars.len(), 1, "clip list row should emit one #1A9FFF bar at scale {scale}");
                let bar = blue_bars[0];
                assert!(bar.min.y >= layout.thumb_rect.max.y - 1e-3, "blue bar must sit below thumb_rect");
                assert!(!bar.intersect(layout.thumb_rect).is_positive(), "blue bar must not occlude thumb_rect");
                assert_contains_rect(layout.right_card, bar, "clip blue bar inside right_card");

                let duration_hits: Vec<_> = clip_texts.iter().filter(|(_, t)| t.contains("2:59")).collect();
                assert_eq!(duration_hits.len(), 1, "duration must appear once on right card, not duplicated: {duration_hits:?}");
                assert!(layout.right_card.contains(duration_hits[0].0));
                assert!(!layout.left_card.contains(duration_hits[0].0));
                assert!(clip_texts.iter().any(|(pos, t)| t.contains("42.0 MB") && layout.left_card.contains(*pos)));
                assert!(!clip_texts.iter().any(|(pos, t)| t.contains("42.0 MB") && layout.right_card.contains(*pos)));
            }
        });
    }

    #[test]
    fn m29e_media_grid_clip_badge_paints_dark_scrim_and_localized_text() {
        for (lang, expected_word) in [
            (i18n::Lang::English, "Video"),
            (i18n::Lang::SimplifiedChinese, "视频"),
            (i18n::Lang::Russian, "Видео"),
            (i18n::Lang::French, "Vidéo"),
            (i18n::Lang::Spanish, "Vídeo"),
        ] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, STEAMOS_VIEWS_DPR] {
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    let bounds = Rect::from_min_size(Pos2::ZERO, vec2(1353.5 * scale, 761.5 * scale));
                    let tiles = layout_media_grid_direct(bounds, 3, scale);
                    let tex = egui::TextureId::User(91);
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(0.0), ..Default::default() }, |ui| {
                        let p = ui.painter();
                        // Tile 0: screenshot -> no badge scrim or text.
                        paint_media_grid_tile(p, &tiles[0], MediaGridPreview::Texture(tex, [384, 216]), None, false, scale);
                        // Tile 1: clip with duration -> dark scrim + localized badge with duration.
                        paint_media_grid_tile(p, &tiles[1], MediaGridPreview::Texture(tex, [384, 216]), Some("2:59"), false, scale);
                        // Tile 2: clip with unknown duration -> dark scrim + localized badge without "REC".
                        paint_media_grid_tile(p, &tiles[2], MediaGridPreview::Texture(tex, [384, 216]), Some(""), false, scale);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);

                    let mut scrim_positions = Vec::new();
                    let mut text_positions = Vec::new();
                    for (idx, sh) in out.shapes.iter().enumerate() {
                        match &sh.shape {
                            Shape::Rect(r) if r.fill == MEDIA_GRID_BADGE_SCRIM && r.stroke.width == 0.0 => {
                                assert!(paint::relative_luminance(r.fill) < 0.08 && r.fill.a() >= 200);
                                scrim_positions.push((idx, r.rect));
                            }
                            Shape::Text(t) => {
                                let txt = t.galley.text().to_owned();
                                assert!(!txt.contains("REC"), "grid clip badge must not hardcode 'REC': {txt}");
                                text_positions.push((idx, t.pos, txt));
                            }
                            _ => {}
                        }
                    }
                    assert_eq!(scrim_positions.len(), 2, "only the 2 clip tiles should paint a dark scrim");
                    assert_eq!(text_positions.len(), 2, "only the 2 clip tiles should paint badge text");
                    assert_contains_rect(tiles[1].rect, scrim_positions[0].1, "timed clip scrim in tile 1");
                    assert_contains_rect(tiles[2].rect, scrim_positions[1].1, "unknown clip scrim in tile 2");
                    assert!(!tiles[0].rect.intersects(scrim_positions[0].1));
                    assert!(scrim_positions[0].0 < text_positions[0].0, "scrim must paint behind timed clip text");
                    assert!(scrim_positions[1].0 < text_positions[1].0, "scrim must paint behind unknown clip text");
                    assert!(text_positions[0].2.contains(expected_word) && text_positions[0].2.contains("2:59"));
                    assert!(text_positions[1].2.contains(expected_word));
                }
            });
        }
    }
}
