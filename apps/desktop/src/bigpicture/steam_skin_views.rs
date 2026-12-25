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

/// Downloads 1:1 SteamOS CSS metrics (`tb1d1.library.downloads.layout.json`).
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

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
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
// 1. Downloads Page
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ThroughputStats {
    pub current_net_bps: f64,
    pub peak_net_bps: f64,
    pub total_bytes: u64,
    pub current_disk_bps: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NormalizedThroughput {
    /// Ceiling used to normalize both network & disk series (includes headroom).
    #[cfg(test)]
    pub scale_max_bps: f64,
    /// Normalized network samples in `[0.0, 1.0]`.
    pub net_norm: Vec<f32>,
    /// Normalized disk samples in `[0.0, 1.0]`.
    pub disk_norm: Vec<f32>,
    pub sample_count: usize,
}

/// Normalize dual-series (network bars + disk activity line) throughput samples into `[0.0, 1.0]`.
///
/// - Empty or all-zero series produce `scale_max_bps = 0.0` and zeroed normalized vectors.
/// - Negative, NaN, and infinite values are sanitized to `0.0`.
/// - When series lengths differ, the shorter series is left-padded with `0.0` so the newest
///   samples align on the right edge.
/// - A 10% headroom multiplier is applied to `raw_max` so spikes stay comfortably inside the plot.
pub(crate) fn normalize_throughput(net_bps: &[f64], disk_bps: &[f64]) -> NormalizedThroughput {
    let sample_count = net_bps.len().max(disk_bps.len());
    if sample_count == 0 {
        return NormalizedThroughput {
            #[cfg(test)]
            scale_max_bps: 0.0,
            net_norm: Vec::new(),
            disk_norm: Vec::new(),
            sample_count: 0,
        };
    }

    let mut net_clean = vec![0.0f64; sample_count];
    let mut disk_clean = vec![0.0f64; sample_count];
    let net_offset = sample_count - net_bps.len();
    let disk_offset = sample_count - disk_bps.len();

    let mut raw_max = 0.0f64;
    for (i, &v) in net_bps.iter().enumerate() {
        let s = sanitize_rate(v);
        net_clean[net_offset + i] = s;
        if s > raw_max {
            raw_max = s;
        }
    }
    for (i, &v) in disk_bps.iter().enumerate() {
        let s = sanitize_rate(v);
        disk_clean[disk_offset + i] = s;
        if s > raw_max {
            raw_max = s;
        }
    }

    if raw_max <= 0.0 {
        return NormalizedThroughput {
            #[cfg(test)]
            scale_max_bps: 0.0,
            net_norm: vec![0.0; sample_count],
            disk_norm: vec![0.0; sample_count],
            sample_count,
        };
    }

    let scale_max_bps = raw_max * 1.10;
    let net_norm = net_clean
        .into_iter()
        .map(|v| ((v / scale_max_bps) as f32).clamp(0.0, 1.0))
        .collect();
    let disk_norm = disk_clean
        .into_iter()
        .map(|v| ((v / scale_max_bps) as f32).clamp(0.0, 1.0))
        .collect();

    NormalizedThroughput {
        #[cfg(test)]
        scale_max_bps,
        net_norm,
        disk_norm,
        sample_count,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DownloadQueueBucket {
    UpNext,
    Scheduled,
    Completed,
}

impl DownloadQueueBucket {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::UpNext => i18n::t!("Up next"),
            Self::Scheduled => i18n::t!("Scheduled"),
            Self::Completed => i18n::t!("Completed"),
        }
    }
}

/// Join non-empty download metadata segments with `"  ·  "` so an empty size or
/// ETA never leaves a dangling separator.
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveDownloadView {
    pub title: String,
    pub subtitle: String,
    pub progress: f32,
    pub paused: bool,
    pub size_text: String,
    pub eta_text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueItemView {
    pub title: String,
    pub status_text: String,
    pub size_text: String,
    pub progress: Option<f32>,
    pub bucket: DownloadQueueBucket,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GraphLayout {
    pub outer: Rect,
    #[cfg(test)]
    pub stats_header: Rect,
    pub stat_cells: [Rect; 4],
    pub plot_rect: Rect,
    pub net_bars: Vec<Rect>,
    pub disk_points: Vec<Pos2>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActiveDownloadHeroLayout {
    pub container: Rect,
    pub art_rect: Rect,
    pub title_rect: Rect,
    pub progress_bar: Rect,
    pub pause_resume_btn: Rect,
    pub cancel_btn: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueRowLayout {
    pub container: Rect,
    pub art_rect: Rect,
    pub text_rect: Rect,
    pub action_rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QueueSectionLayout {
    pub bucket: DownloadQueueBucket,
    pub header_rect: Rect,
    pub rows: Vec<QueueRowLayout>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DownloadsPageLayout {
    #[cfg(test)]
    pub bounds: Rect,
    pub hero_bottom: f32,
    pub graph: GraphLayout,
    pub manage_pill: Rect,
    pub hero: Option<ActiveDownloadHeroLayout>,
    #[cfg(test)]
    pub sections: Vec<QueueSectionLayout>,
    #[cfg(test)]
    pub content_height: f32,
}

/// Compute a single compact SteamOS download queue row (`h = 83 CSS`,
/// sharp `136×63.5 CSS` header cover, right square `36×36 CSS` action target
/// floored at `MIN_INTERACTIVE_HEIGHT`).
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

/// Compute layout geometry for the top dual-series throughput graph.
pub(crate) fn layout_throughput_graph(
    outer: Rect,
    net_bps: &[f64],
    disk_bps: &[f64],
    scale: f32,
) -> GraphLayout {
    let s = clamp_scale(scale);
    let outer = safe_rect(outer.min, outer.size());
    let pad = (14.0 * s).min(outer.width() * 0.25).min(outer.height() * 0.25);
    let inner = safe_rect(
        outer.min + vec2(pad, pad),
        vec2(outer.width() - 2.0 * pad, outer.height() - 2.0 * pad),
    );

    let gap_y = (10.0 * s).min(inner.height() * 0.15);
    let header_h = (42.0 * s).min(inner.height() * 0.45);
    let stats_header = safe_rect(inner.min, vec2(inner.width(), header_h));

    let col_gap = (12.0 * s).min(stats_header.width() * 0.08);
    let cell_w = ((stats_header.width() - 3.0 * col_gap) / 4.0).max(0.0);
    let mut stat_cells = [Rect::NOTHING; 4];
    for (i, cell) in stat_cells.iter_mut().enumerate() {
        let x = stats_header.left() + i as f32 * (cell_w + col_gap);
        *cell = safe_rect(pos2(x, stats_header.top()), vec2(cell_w, stats_header.height()));
    }

    let plot_top = (stats_header.bottom() + gap_y).min(inner.bottom());
    let plot_rect = safe_rect(
        pos2(inner.left(), plot_top),
        vec2(inner.width(), (inner.bottom() - plot_top).max(0.0)),
    );

    let normalized = normalize_throughput(net_bps, disk_bps);
    let n = normalized.sample_count;
    let mut net_bars = Vec::with_capacity(n);
    let mut disk_points = Vec::with_capacity(n);

    if n > 0 && plot_rect.width() > 0.0 && plot_rect.height() > 0.0 {
        let slot_w = plot_rect.width() / n as f32;
        let bar_gap = (slot_w * 0.22).min(3.0 * s);
        let bar_w = (slot_w - bar_gap).max(0.0);
        for i in 0..n {
            let slot_x = plot_rect.left() + i as f32 * slot_w;
            let bar_x = slot_x + bar_gap * 0.5;
            let bar_h = (normalized.net_norm[i] * plot_rect.height()).clamp(0.0, plot_rect.height());
            let bar_top = (plot_rect.bottom() - bar_h).clamp(plot_rect.top(), plot_rect.bottom());
            net_bars.push(safe_rect(pos2(bar_x, bar_top), vec2(bar_w, bar_h)));

            let cx = (slot_x + slot_w * 0.5).clamp(plot_rect.left(), plot_rect.right());
            let cy = (plot_rect.bottom() - normalized.disk_norm[i] * plot_rect.height())
                .clamp(plot_rect.top(), plot_rect.bottom());
            disk_points.push(pos2(cx, cy));
        }
    }

    GraphLayout {
        outer,
        #[cfg(test)]
        stats_header,
        stat_cells,
        plot_rect,
        net_bars,
        disk_points,
    }
}

/// Compute layout geometry for the full SteamOS Downloads page (`1.42×` parity:
/// full-bleed `240 CSS px` top throughput Hero from `y=0` + bottom-left `y=206.5`
/// Manage Downloads pill + active hero + `136×63.5` compact queue rows).
pub(crate) fn layout_downloads_page(
    bounds: Rect,
    net_bps: &[f64],
    disk_bps: &[f64],
    has_active: bool,
    section_counts: [(DownloadQueueBucket, usize); 3],
    scale: f32,
) -> DownloadsPageLayout {
    let s = clamp_scale(scale);
    let bounds = safe_rect(bounds.min, bounds.size());
    let pad_x = (24.0 * s).min(bounds.width() * 0.15);
    #[cfg(test)]
    let pad_y = (12.0 * s).min(bounds.height() * 0.10);
    let content_w = (bounds.width() - 2.0 * pad_x).max(0.0);
    let left = bounds.left() + pad_x;

    // 1. Full-bleed 240 CSS px Hero stage (`y=0..240` behind transparent 40px Group A Header).
    let banner_h = (DOWNLOADS_BANNER_HEIGHT_CSS * s).min(bounds.height() * 0.50);
    let hero_bottom = bounds.top() + banner_h;
    let pill_h = (DOWNLOADS_MANAGE_PILL_H_CSS * s)
        .max(MIN_INTERACTIVE_HEIGHT)
        .min((banner_h * 0.40).max(0.0));
    let pill_gap = (6.0 * s).min(banner_h * 0.08);
    let pill_x = bounds.left() + (DOWNLOADS_MANAGE_PILL_X_CSS * s).min(bounds.width() * 0.08);
    let pill_y = (bounds.top() + DOWNLOADS_MANAGE_PILL_Y_CSS * s)
        .min((hero_bottom - pill_h - (3.0 * s).min(banner_h * 0.05)).max(bounds.top()));
    let pill_w = (220.0 * s).min((bounds.right() - pill_x - pad_x).max(0.0));
    let manage_pill = safe_rect(pos2(pill_x, pill_y), vec2(pill_w, pill_h));

    // Throughput graph fills the upper portion of the 240 CSS Hero above the bottom-left pill.
    let graph_top = (bounds.top() + (40.0 * s).min(banner_h * 0.20)).min(pill_y);
    let graph_bottom = (pill_y - pill_gap).max(graph_top);
    let graph_h = (graph_bottom - graph_top).max(0.0);
    let graph_outer = safe_rect(pos2(left, graph_top), vec2(content_w, graph_h));
    let graph = layout_throughput_graph(graph_outer, net_bps, disk_bps, s);

    // Queue sections begin at `y = 240 + 17 = 257 CSS px` (`tb1d1.library.downloads.layout.json`).
    let mut y = hero_bottom + (DOWNLOADS_SECTION_GAP_CSS * s).min(bounds.height() * 0.08);

    // 3. Active download hero row (`136×63.5` 460:215 art aspect, compact controls).
    let hero = if has_active {
        let hero_h = (104.0 * s).max(MIN_INTERACTIVE_HEIGHT + 24.0 * s);
        let container = safe_rect(pos2(left, y), vec2(content_w, hero_h));
        let pad = (12.0 * s).min(container.width() * 0.15).min(container.height() * 0.25);
        let inner = safe_rect(
            container.min + vec2(pad, pad),
            vec2(container.width() - 2.0 * pad, container.height() - 2.0 * pad),
        );

        let art_aspect = DOWNLOADS_ART_WIDTH_CSS / DOWNLOADS_ART_HEIGHT_CSS;
        let art_h = inner.height();
        let art_w = (art_h * art_aspect).min(inner.width() * 0.28);
        let art_rect = safe_rect(inner.min, vec2(art_w, art_h));

        let btn_gap = (10.0 * s).min(inner.width() * 0.05);
        let btn_h = (DOWNLOADS_ACTION_BTN_CSS * s)
            .max(MIN_INTERACTIVE_HEIGHT)
            .min(inner.height());
        let btn_w = (96.0 * s).min((inner.width() * 0.22).max(0.0));
        let cancel_btn = safe_rect(
            pos2(
                (inner.right() - btn_w).max(art_rect.right()),
                inner.center().y - btn_h * 0.5,
            ),
            vec2(btn_w.min((inner.right() - art_rect.right()).max(0.0)), btn_h),
        );
        let pause_left = (cancel_btn.left() - btn_gap - btn_w).max(art_rect.right());
        let pause_w = (cancel_btn.left() - btn_gap - pause_left).max(0.0);
        let pause_resume_btn = safe_rect(
            pos2(pause_left, inner.center().y - btn_h * 0.5),
            vec2(pause_w, btn_h),
        );

        let mid_left = (art_rect.right() + pad * 1.5).min(pause_resume_btn.left());
        let mid_right = (pause_resume_btn.left() - pad).max(mid_left);
        let mid_w = (mid_right - mid_left).max(0.0);
        let bar_h = (8.0 * s).min(inner.height() * 0.25);
        let progress_bar = safe_rect(
            pos2(mid_left, (inner.bottom() - bar_h).max(inner.top())),
            vec2(mid_w, bar_h),
        );
        let title_h = (progress_bar.top() - inner.top() - 6.0 * s).max(0.0);
        let title_rect = safe_rect(pos2(mid_left, inner.top()), vec2(mid_w, title_h));

        y = container.bottom() + 18.0 * s;
        Some(ActiveDownloadHeroLayout {
            container,
            art_rect,
            title_rect,
            progress_bar,
            pause_resume_btn,
            cancel_btn,
        })
    } else {
        None
    };

    // 4. Queue sections: Up next / Scheduled / Completed (`83 CSS` rows, `136×63.5` art).
    #[cfg(not(test))]
    let _ = (section_counts, y);
    #[cfg(test)]
    let (sections, content_height) = {
        let mut sections = Vec::with_capacity(section_counts.len());
        for (bucket, count) in section_counts {
            let header_h = 30.0 * s;
            let header_rect = safe_rect(pos2(left, y), vec2(content_w, header_h));
            y = header_rect.bottom() + 8.0 * s;

            let mut rows = Vec::with_capacity(count);
            let row_h = (DOWNLOADS_ROW_HEIGHT_CSS * s).max(MIN_INTERACTIVE_HEIGHT + 20.0 * s);
            let row_gap = 6.0 * s;
            for _ in 0..count {
                let container = safe_rect(pos2(left, y), vec2(content_w, row_h));
                let row_layout = layout_download_queue_row(container, s);
                rows.push(row_layout);
                y = container.bottom() + row_gap;
            }
            y += 12.0 * s;
            sections.push(QueueSectionLayout {
                bucket,
                header_rect,
                rows,
            });
        }

        let content_height = (y - bounds.top() + pad_y).max(0.0);
        (sections, content_height)
    };
    DownloadsPageLayout {
        #[cfg(test)]
        bounds,
        hero_bottom,
        graph,
        manage_pill,
        hero,
        #[cfg(test)]
        sections,
        #[cfg(test)]
        content_height,
    }
}

/// Measure tight width for the Hero bottom-left Manage Downloads target pill (`r=[10, 206.5]`).
pub(crate) fn manage_downloads_pill_width(p: &Painter, device_label: &str, scale: f32) -> f32 {
    let s = clamp_scale(scale);
    let font = w::font_bold(12.0 * s);
    let primary = format!("{}:", i18n::t!("Manage Downloads"));
    let pw = paint::text_width(p, &primary, font.clone());
    let dw = if device_label.is_empty() {
        0.0
    } else {
        6.0 * s + paint::text_width(p, device_label, font)
    };
    (pw + dw + 20.0 * s).max(140.0 * s)
}

/// Paint the SteamOS top-banner Manage Downloads capsule (`rgba(0,0,0,0.667)`,
/// `r = 5 CSS`, white `"Manage Downloads:"` + `#1A9FFF` device target label).
pub(crate) fn paint_manage_downloads_pill(
    p: &Painter,
    rect: Rect,
    device_label: &str,
    focused: bool,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let rounding = DOWNLOADS_MANAGE_PILL_RADIUS_CSS * s;
    let r = paint::radius(rounding);
    let bg = if focused {
        SpPalette::FOCUS_BG
    } else {
        Color32::from_black_alpha(170)
    };
    p.rect_filled(rect, r, bg);

    let primary_ink = if focused {
        STEAM_TEXT_ON_FOCUS
    } else {
        STEAM_TEXT_PRIMARY
    };
    let accent_ink = if focused {
        STEAM_TEXT_ON_FOCUS
    } else {
        STEAM_DOWNLOAD_NET_BLUE
    };
    let font = w::font_bold(12.0 * s);
    let pad_x = 8.0 * s;
    let primary = format!("{}:", i18n::t!("Manage Downloads"));
    let primary_w = paint::text_width(p, &primary, font.clone());
    let inner_w = (rect.width() - 2.0 * pad_x).max(1.0);

    if device_label.is_empty() || primary_w + 10.0 * s >= inner_w {
        paint::line(
            p,
            pos2(rect.left() + pad_x, rect.center().y),
            Align2::LEFT_CENTER,
            &primary,
            font,
            primary_ink,
            inner_w,
        );
        return;
    }

    let left_x = rect.left() + pad_x;
    paint::line(
        p,
        pos2(left_x, rect.center().y),
        Align2::LEFT_CENTER,
        &primary,
        font.clone(),
        primary_ink,
        primary_w + 2.0,
    );
    let dev_x = left_x + primary_w + 6.0 * s;
    let dev_w = (rect.right() - pad_x - dev_x).max(1.0);
    paint::line(
        p,
        pos2(dev_x, rect.center().y),
        Align2::LEFT_CENTER,
        device_label,
        font,
        accent_ink,
        dev_w,
    );
}

/// Paint a SteamOS Downloads section header:
/// `20 CSS` regular white title + `16 CSS` `#8B929A` count + `2 CSS` hairline rule
/// (`rgba(103,112,123,0.30)`) + optional right-aligned `12 CSS` bold status tag.
pub(crate) fn paint_download_section_header(
    p: &Painter,
    rect: Rect,
    title: &str,
    count: Option<usize>,
    right_status: Option<&str>,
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
        let count_str = format!("({n})");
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
    if let Some(status) = right_status.filter(|s| !s.is_empty()) {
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

/// Paint the dual-series throughput graph (blue `#1a9fff` network bars + green `#59bf40` disk line).
pub(crate) fn paint_throughput_graph(
    p: &Painter,
    layout: &GraphLayout,
    stats: &ThroughputStats,
    scale: f32,
) {
    if !rect_is_finite(layout.outer) || !layout.outer.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    let r = CornerRadius::ZERO;
    p.rect_filled(layout.outer, r, STEAM_BG_DEEP);
    p.rect_stroke(layout.outer, r, Stroke::new(1.0, DOWNLOADS_SECTION_RULE_COLOR), StrokeKind::Inside);

    // Header stats: Current / Peak / TOTAL / Disk
    let entries = [
        (i18n::t!("Current"), format_throughput_bps(stats.current_net_bps), STEAM_DOWNLOAD_NET_BLUE),
        (i18n::t!("Peak"), format_throughput_bps(stats.peak_net_bps), STEAM_TEXT_PRIMARY),
        (i18n::t!("TOTAL"), format_bytes(stats.total_bytes), STEAM_TEXT_PRIMARY),
        (i18n::t!("Disk"), format_throughput_bps(stats.current_disk_bps), STEAM_DOWNLOAD_DISK_GREEN),
    ];
    for (cell, (label, value, color)) in layout.stat_cells.iter().zip(entries.iter()) {
        if cell.width() <= 1.0 || cell.height() <= 1.0 {
            continue;
        }
        paint::line(
            p,
            pos2(cell.left(), cell.top()),
            Align2::LEFT_TOP,
            label,
            w::font_bold(11.5 * s),
            STEAM_TEXT_MUTED,
            cell.width(),
        );
        paint::line(
            p,
            pos2(cell.left(), cell.top() + 16.0 * s),
            Align2::LEFT_TOP,
            value,
            w::font_bold(17.0 * s),
            *color,
            cell.width(),
        );
    }

    // Plot area background + subtle horizontal guide lines.
    p.rect_filled(layout.plot_rect, CornerRadius::ZERO, Color32::from_rgb(0x0b, 0x10, 0x16));
    for frac in [0.25f32, 0.5, 0.75] {
        let gy = layout.plot_rect.top() + layout.plot_rect.height() * frac;
        p.line_segment(
            [pos2(layout.plot_rect.left(), gy), pos2(layout.plot_rect.right(), gy)],
            Stroke::new(1.0, Color32::from_white_alpha(14)),
        );
    }

    // Blue #1a9fff network bars.
    let bar_r = paint::radius(1.0 * s);
    for bar in &layout.net_bars {
        if bar.width() > 0.2 && bar.height() > 0.2 {
            p.rect_filled(*bar, bar_r, STEAM_DOWNLOAD_NET_BLUE);
        }
    }

    // Green #59bf40 disk activity polyline.
    if layout.disk_points.len() >= 2 {
        p.add(Shape::line(
            layout.disk_points.clone(),
            Stroke::new((2.2 * s).max(1.0), STEAM_DOWNLOAD_DISK_GREEN),
        ));
    } else if let Some(&pt) = layout.disk_points.first() {
        p.circle_filled(pt, (2.5 * s).max(1.5), STEAM_DOWNLOAD_DISK_GREEN);
    }
}

/// Paint the active download hero row with progress bar and Pause/Resume + Cancel buttons.
pub(crate) fn paint_active_download_hero(
    p: &Painter,
    layout: &ActiveDownloadHeroLayout,
    active: &ActiveDownloadView,
    focused_btn: Option<usize>,
    scale: f32,
) {
    if !rect_is_finite(layout.container) || !layout.container.is_positive() {
        return;
    }
    let s = clamp_scale(scale);
    p.rect_filled(layout.container, CornerRadius::ZERO, STEAM_SURFACE_ELEVATED);
    p.rect_stroke(layout.container, CornerRadius::ZERO, Stroke::new(1.0, DOWNLOADS_SECTION_RULE_COLOR), StrokeKind::Inside);

    // Sharp `r=0` 460:215 artwork matte.
    p.rect_filled(layout.art_rect, CornerRadius::ZERO, STEAM_BG_DEEP);

    // Title & status metadata.
    if layout.title_rect.width() > 4.0 {
        paint::line(
            p,
            layout.title_rect.left_top(),
            Align2::LEFT_TOP,
            &active.title,
            w::font(18.0 * s),
            STEAM_TEXT_PRIMARY,
            layout.title_rect.width(),
        );
        let meta = format_download_meta(&[&active.subtitle, &active.size_text, &active.eta_text]);
        paint::line(
            p,
            pos2(layout.title_rect.left(), layout.title_rect.top() + 24.0 * s),
            Align2::LEFT_TOP,
            &meta,
            w::font_bold(11.5 * s),
            STEAM_TEXT_MUTED,
            layout.title_rect.width(),
        );
    }

    // Progress bar.
    let bar_r = paint::radius(layout.progress_bar.height() * 0.5);
    p.rect_filled(layout.progress_bar, bar_r, Color32::from_white_alpha(28));
    let frac = if active.progress.is_finite() {
        active.progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill_rect = safe_rect(
        layout.progress_bar.min,
        vec2(layout.progress_bar.width() * frac, layout.progress_bar.height()),
    );
    if fill_rect.width() > 0.5 {
        let bar_color = if active.paused {
            STEAM_TEXT_MUTED
        } else {
            STEAM_DOWNLOAD_NET_BLUE
        };
        p.rect_filled(fill_rect, bar_r, bar_color);
    }

    // Pause / Resume & Cancel buttons (`r=2 CSS`, `#3D4450` / `#1A9FFF`, white fill on focus).
    let pause_label = if active.paused { i18n::t!("Resume") } else { i18n::t!("Pause") };
    let btns = [
        (0usize, layout.pause_resume_btn, pause_label, STEAM_DOWNLOAD_NET_BLUE),
        (1usize, layout.cancel_btn, i18n::t!("Cancel"), STEAM_BORDER_SUBTLE),
    ];
    for (idx, rect, label, bg) in btns {
        if rect.width() <= 2.0 || rect.height() <= 2.0 {
            continue;
        }
        let focused = focused_btn == Some(idx);
        let br = paint::radius(2.0 * s);
        let (fill, ink) = if focused {
            (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK)
        } else {
            (bg, STEAM_TEXT_PRIMARY)
        };
        p.rect_filled(rect, br, fill);
        paint::line(
            p,
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            w::font_semibold(13.0 * s),
            ink,
            (rect.width() - 10.0 * s).max(1.0),
        );
    }
}

/// Paint one compact SteamOS queue section (`Up next` / `Scheduled` / `Completed`)
/// with `2 CSS` hairline header rule and `136×63.5` sharp-art rows.
pub(crate) fn paint_queue_section(
    p: &Painter,
    layout: &QueueSectionLayout,
    items: &[QueueItemView],
    scale: f32,
) {
    let s = clamp_scale(scale);
    let right_status = (layout.bucket == DownloadQueueBucket::Scheduled)
        .then(|| i18n::t!("Automatic updates"));
    paint_download_section_header(
        p,
        layout.header_rect,
        layout.bucket.label(),
        Some(items.len()),
        right_status,
        s,
    );

    for (row_layout, item) in layout.rows.iter().zip(items.iter()) {
        p.rect_filled(row_layout.container, CornerRadius::ZERO, STEAM_SURFACE_ELEVATED);
        p.rect_filled(row_layout.art_rect, CornerRadius::ZERO, STEAM_BG_DEEP);

        if row_layout.text_rect.width() > 4.0 {
            let title_y = row_layout.text_rect.center().y - 14.0 * s;
            paint::line(
                p,
                pos2(row_layout.text_rect.left(), title_y),
                Align2::LEFT_CENTER,
                &item.title,
                w::font(18.0 * s),
                STEAM_TEXT_PRIMARY,
                row_layout.text_rect.width(),
            );
            let sub = format_download_meta(&[&item.status_text, &item.size_text]);
            paint::line(
                p,
                pos2(row_layout.text_rect.left(), title_y + 22.0 * s),
                Align2::LEFT_CENTER,
                &sub,
                w::font_bold(11.5 * s),
                STEAM_TEXT_MUTED,
                row_layout.text_rect.width(),
            );
            if let Some(frac) = item.progress.filter(|v| v.is_finite() && *v > 0.0) {
                let bar_y = (row_layout.text_rect.bottom() - 4.0 * s).max(title_y + 32.0 * s);
                let bar = safe_rect(
                    pos2(row_layout.text_rect.left(), bar_y),
                    vec2(row_layout.text_rect.width().min(220.0 * s), 4.0 * s),
                );
                p.rect_filled(bar, CornerRadius::ZERO, Color32::from_white_alpha(28));
                let fill = safe_rect(bar.min, vec2(bar.width() * frac.clamp(0.0, 1.0), bar.height()));
                p.rect_filled(fill, CornerRadius::ZERO, STEAM_DOWNLOAD_NET_BLUE);
            }
        }

        if row_layout.action_rect.width() > 4.0 {
            let ar = paint::radius(2.0 * s);
            p.rect_filled(row_layout.action_rect, ar, STEAM_BORDER_SUBTLE);
            let action_label = match layout.bucket {
                DownloadQueueBucket::UpNext => i18n::t!("Move to top"),
                DownloadQueueBucket::Scheduled => i18n::t!("Download now"),
                DownloadQueueBucket::Completed => i18n::t!("Play"),
            };
            paint::line(
                p,
                row_layout.action_rect.center(),
                Align2::CENTER_CENTER,
                action_label,
                w::font_semibold(12.0 * s),
                STEAM_TEXT_PRIMARY,
                (row_layout.action_rect.width() - 6.0 * s).max(1.0),
            );
        }
    }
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
            paint::line(
                p,
                row.text_rect.left_top(),
                Align2::LEFT_TOP,
                &entry.name,
                w::font_semibold(15.0 * s),
                name_ink,
                row.text_rect.width(),
            );
            let sub = match &entry.last_preview {
                Some(preview) if !preview.is_empty() => redact_preview(preview, privacy_mode),
                _ => entry.activity.clone(),
            };
            paint::line(
                p,
                pos2(row.text_rect.left(), row.text_rect.top() + 21.0 * s),
                Align2::LEFT_TOP,
                &sub,
                w::font(12.5 * s),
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

    let tpad_x = (14.0 * s).min(right_card.width() * 0.15);
    let tpad_y = (10.0 * s).min(right_card.height() * 0.15);
    let max_tw = (right_card.width() - 2.0 * tpad_x).max(0.0);
    let max_th = (right_card.height() - 2.0 * tpad_y).max(0.0);
    let thumb_aspect = MEDIA_LIST_THUMB_W_CSS / MEDIA_LIST_THUMB_H_CSS;
    let mut thumb_w = (MEDIA_LIST_THUMB_W_CSS * s).min(max_tw * 0.55);
    let mut thumb_h = (MEDIA_LIST_THUMB_H_CSS * s).min(max_th);
    if thumb_h * thumb_aspect < thumb_w {
        thumb_w = thumb_h * thumb_aspect;
    } else {
        thumb_h = (thumb_w / thumb_aspect).min(max_th);
    }
    let thumb_rect = safe_rect(
        pos2(right_card.left() + tpad_x, right_card.center().y - thumb_h * 0.5),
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

    // Right card: 144×80 preview thumbnail + #1A9FFF bottom accent bar + duration/type label.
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
        let bar_h = (3.0 * s).max(2.0).min(row.thumb_rect.height());
        let accent_bar = safe_rect(
            pos2(row.thumb_rect.left(), row.thumb_rect.bottom() - bar_h),
            vec2(row.thumb_rect.width(), bar_h),
        );
        p.rect_filled(accent_bar, CornerRadius::ZERO, STEAM_DOWNLOAD_NET_BLUE);
    }

    let info_left = row.thumb_rect.right() + 14.0 * s;
    let info_w = (row.right_card.right() - 12.0 * s - info_left).max(0.0);
    if info_w > 8.0 {
        let (label, ink) = if !item.timestamp.is_empty() {
            (item.timestamp.as_str(), STEAM_DOWNLOAD_NET_BLUE)
        } else {
            (i18n::t!("Screenshots"), STEAM_TEXT_MUTED)
        };
        paint::line(
            p,
            pos2(info_left, row.right_card.center().y),
            Align2::LEFT_CENTER,
            label,
            w::font_bold(13.5 * s),
            ink,
            info_w,
        );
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
        let label = if duration.is_empty() { "REC".to_owned() } else { format!("REC {duration}") };
        let rect = safe_rect(
            pos2(tile.rect.left() + 6.0 * s, tile.rect.bottom() - 24.0 * s),
            vec2((tile.rect.width() - 12.0 * s).max(0.0), 21.0 * s),
        );
        fit_label(&clipped, rect, Align2::LEFT_CENTER, &label, w::font(13.0 * s), STEAM_DOWNLOAD_NET_BLUE);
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
    fn download_graph_bar_and_disk_geometry_inside_plot_and_non_overlapping() {
        let outer = Rect::from_min_size(pos2(20.0, 16.0), vec2(1220.0, 180.0));
        let net = [0.0, 5_000_000.0, 42_000_000.0, 18_000_000.0, 95_000_000.0, 30_000_000.0];
        let disk = [2_000_000.0, 10_000_000.0, 60_000_000.0, 40_000_000.0];
        let g = layout_throughput_graph(outer, &net, &disk, 1.0);

        assert_non_negative(g.outer, "graph.outer");
        assert_non_negative(g.stats_header, "graph.stats_header");
        assert_non_negative(g.plot_rect, "graph.plot_rect");
        assert!(!rects_overlap(g.stats_header, g.plot_rect));

        let stat_pairs: Vec<(&str, Rect)> = g
            .stat_cells
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let name = match i {
                    0 => "stat_0",
                    1 => "stat_1",
                    2 => "stat_2",
                    _ => "stat_3",
                };
                (name, *r)
            })
            .collect();
        assert_pairwise_non_overlapping(&stat_pairs);

        assert_eq!(g.net_bars.len(), net.len());
        assert_eq!(g.disk_points.len(), net.len());
        for (i, bar) in g.net_bars.iter().enumerate() {
            assert_non_negative(*bar, "net_bar");
            assert_contains_rect(g.plot_rect, *bar, "net_bar in plot");
            if i + 1 < g.net_bars.len() {
                assert!(!rects_overlap(*bar, g.net_bars[i + 1]));
            }
        }
        for pt in &g.disk_points {
            assert!(
                pt.x >= g.plot_rect.left() - 1e-2
                    && pt.x <= g.plot_rect.right() + 1e-2
                    && pt.y >= g.plot_rect.top() - 1e-2
                    && pt.y <= g.plot_rect.bottom() + 1e-2,
                "disk point {pt:?} outside plot {:?}",
                g.plot_rect
            );
        }
    }

    #[test]
    fn downloads_page_layout_zero_negative_and_non_overlapping_rects() {
        let bounds = logical_viewport(1280.0, 800.0, 1.0);
        let layout = layout_downloads_page(
            bounds,
            &[10_000_000.0, 25_000_000.0, 50_000_000.0],
            &[8_000_000.0, 30_000_000.0, 45_000_000.0],
            true,
            [
                (DownloadQueueBucket::UpNext, 2),
                (DownloadQueueBucket::Scheduled, 1),
                (DownloadQueueBucket::Completed, 2),
            ],
            1.0,
        );

        let hero = layout.hero.as_ref().expect("hero should exist");
        assert_pairwise_non_overlapping(&[
            ("hero.art", hero.art_rect),
            ("hero.title", hero.title_rect),
            ("hero.progress", hero.progress_bar),
            ("hero.pause", hero.pause_resume_btn),
            ("hero.cancel", hero.cancel_btn),
        ]);

        let mut top_level = vec![
            ("graph", layout.graph.outer),
            ("manage_pill", layout.manage_pill),
            ("hero", hero.container),
        ];
        for sec in &layout.sections {
            top_level.push(("sec.header", sec.header_rect));
            for row in &sec.rows {
                top_level.push(("sec.row", row.container));
                assert_pairwise_non_overlapping(&[
                    ("row.art", row.art_rect),
                    ("row.text", row.text_rect),
                    ("row.action", row.action_rect),
                ]);
            }
        }
        assert_pairwise_non_overlapping(&top_level);

        // Verify bucket labels match localized headings.
        assert_eq!(DownloadQueueBucket::UpNext.label(), i18n::t!("Up next"));
        assert_eq!(DownloadQueueBucket::Scheduled.label(), i18n::t!("Scheduled"));
        assert_eq!(DownloadQueueBucket::Completed.label(), i18n::t!("Completed"));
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
        let ctx = egui::Context::default();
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
        out.textures_delta.clear();
        let captions: Vec<_> = out.shapes.iter().filter_map(|sh| match &sh.shape {
            Shape::Text(t) => Some(t.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert_eq!(captions, ["REC 2:59"]);
        let boxes = out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == MEDIA_GRID_MATTE && r.stroke.width == 0.0)).count();
        assert_eq!(boxes, 4);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Mesh(m) if m.texture_id == tex)).count(), 2);
    }

    #[test]
    fn re5_media_loading_field_paints_inert_nondark_bays_and_one_focus_frame() {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_size(pos2(0.0, 40.0), vec2(1353.5, 400.0));
        let clip = Rect::from_min_max(pos2(0.0, 56.0), pos2(1353.5, 280.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), time: Some(0.0), ..Default::default() }, |ui| {
            paint_media_loading_grid(&ui.painter().with_clip_rect(clip), bounds, true, 1.0);
        });
        out.textures_delta.clear();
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

        let dl = layout_downloads_page(
            tiny,
            &[100.0, 200.0],
            &[50.0, 150.0],
            true,
            [
                (DownloadQueueBucket::UpNext, 1),
                (DownloadQueueBucket::Scheduled, 1),
                (DownloadQueueBucket::Completed, 1),
            ],
            1.0,
        );
        assert_non_negative(dl.graph.outer, "tiny.dl.graph");
        assert_non_negative(dl.graph.plot_rect, "tiny.dl.plot");
        if let Some(hero) = &dl.hero {
            assert_non_negative(hero.container, "tiny.dl.hero");
            assert_non_negative(hero.progress_bar, "tiny.dl.progress");
            assert_non_negative(hero.pause_resume_btn, "tiny.dl.pause");
            assert_non_negative(hero.cancel_btn, "tiny.dl.cancel");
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
            ctx.set_pixels_per_point(dpi);
            let mut output = ctx.run_ui(Default::default(), |ui| {
                fit_label(ui.painter(), band, Align2::CENTER_CENTER, text,
                          egui::FontId::proportional(15.0), Color32::WHITE);
                paint_focus_glow_ring(ui.painter(), band, 8.0, 1.0);
            });
            output.textures_delta.clear();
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
        // Use deterministic egui fonts without reading system fonts or a user profile.
        let mut defs = egui::FontDefinitions::default();
        let base = defs.families[&egui::FontFamily::Proportional].clone();
        for family in ["bold", "semibold"] {
            defs.families.insert(egui::FontFamily::Name(family.into()), base.clone());
        }
        ctx.set_fonts(defs);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let render = |top: f32, supply: usize, collapsed: bool| {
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
            out.textures_delta.clear();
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
        out.textures_delta.clear();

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

            let dl = layout_downloads_page(
                vp,
                &[1000.0],
                &[1000.0],
                true,
                [
                    (DownloadQueueBucket::UpNext, 1),
                    (DownloadQueueBucket::Scheduled, 0),
                    (DownloadQueueBucket::Completed, 0),
                ],
                scale,
            );
            let hero = dl.hero.as_ref().expect("hero");
            assert!(hero.pause_resume_btn.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
            assert!(hero.cancel_btn.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
            assert!(dl.sections[0].rows[0].action_rect.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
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
    fn b8_downloads_manage_pill_and_136x63_5_compact_rows_match_142_golden() {
        let vp = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        let dl = layout_downloads_page(
            vp,
            &[12_000_000.0, 48_000_000.0],
            &[8_000_000.0, 32_000_000.0],
            false,
            [
                (DownloadQueueBucket::UpNext, 1),
                (DownloadQueueBucket::Scheduled, 2),
                (DownloadQueueBucket::Completed, 1),
            ],
            s,
        );
        assert!(dl.manage_pill.height() >= MIN_INTERACTIVE_HEIGHT - 1e-3);
        assert!(!rects_overlap(dl.graph.outer, dl.manage_pill));
        let row = &dl.sections[0].rows[0];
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
                local_only: true,
            };
            paint_media_list_row(p, &list.rows[0], &media_entry, None, false, true, 1.0);

            let grid = layout_search_results_grid(20.0, 420.0, 900.0, 1, 1.0);
            paint_search_landscape_card(p, &grid.cards[0], "Portal 2", None, "Library", true, 1.0);
        });
        out.textures_delta.clear();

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
    fn re3_downloads_240px_hero_and_bottom_left_manage_pill_match_golden() {
        let vp = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = STEAMOS_VIEWS_DPR;
        assert_eq!(DOWNLOADS_BANNER_HEIGHT_CSS, 240.0);
        let dl = layout_downloads_page(
            vp,
            &[12_000_000.0, 48_000_000.0],
            &[8_000_000.0, 32_000_000.0],
            false,
            [
                (DownloadQueueBucket::UpNext, 0),
                (DownloadQueueBucket::Scheduled, 3),
                (DownloadQueueBucket::Completed, 0),
            ],
            s,
        );
        assert!((dl.hero_bottom / s - 240.0).abs() < 0.5);
        assert!((dl.manage_pill.left() / s - DOWNLOADS_MANAGE_PILL_X_CSS).abs() < 0.5);
        assert!(dl.manage_pill.top() / s >= 200.0 && dl.manage_pill.top() / s <= 207.0);
        assert!(dl.manage_pill.bottom() <= dl.hero_bottom + 1e-2);
        assert!(!rects_overlap(dl.graph.outer, dl.manage_pill));
        // Section header begins at y = 257 CSS px (`tb1d1.library.downloads.layout.json`).
        assert!((dl.sections[0].header_rect.top() / s - 257.0).abs() < 0.5);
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
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let date_r = Rect::from_min_size(pos2(24.0, 44.0), vec2(400.0, MEDIA_LIST_DATE_HEADER_H_CSS));
            let game_r = Rect::from_min_size(pos2(24.0, 76.0), vec2(400.0, MEDIA_LIST_GAME_SUBHEADER_H_CSS));
            paint_media_list_date_header(p, date_r, "3 days ago", 1.0);
            paint_media_list_game_subheader(ui, p, game_r, Some(70300), "VVVVVV", 1.0);
        });
        out.textures_delta.clear();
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
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|sh| matches!(&sh.shape, Shape::Rect(r) if r.fill == SpPalette::FOCUS_BG)));
        let triangles = out.shapes.iter().filter(|sh| matches!(&sh.shape, Shape::Path(p) if p.closed && p.points.len() == 3)).count();
        assert_eq!(triangles, 2);
    }
}
