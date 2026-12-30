//! Stage 3 SteamOS Game Mode skin renderers for Store Discovery Queue (N01.07)
//! and Read-Only Community Market (N07.09 / N07.10).
//!
//! Uses the exact `sp.css` neutral-grey SteamOS Game Mode palette and enforces
//! strict read-only / no-purchase-trigger invariants.

use egui::{Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};
use ui::widgets as w;

use super::paint;
use super::steam_skin::SpPalette;

/// Exact SteamOS Game Mode (`sp.css`) neutral-grey palette for Store extra views.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteamStoreSkinPalette {
    /// Deep canvas background (`#0e141b`).
    pub canvas_bg: Color32,
    /// Panel / header surface (`#141a21`).
    pub panel_bg: Color32,
    /// Card / chart container surface (`#171d25`).
    pub card_bg: Color32,
    /// Raised interactive surface / unfocused button / listing row (`#23262e`).
    pub surface_raised: Color32,
    /// Neutral hairline border / divider (`#3d4450`).
    pub border: Color32,
    /// SteamOS focused item fill (`#ffffff`).
    pub focus_fill: Color32,
    /// SteamOS focused item ink (`#0e141b`).
    pub focus_ink: Color32,
    /// SteamOS accent blue (`#1a9fff`).
    pub accent: Color32,
    /// Price / positive highlight green (`#59bf40`).
    pub price_green: Color32,
    /// Discount badge green (`#5c7e10`).
    pub discount_bg: Color32,
    /// Primary light neutral text.
    pub text_primary: Color32,
    /// Secondary neutral text.
    pub text_secondary: Color32,
    /// Muted neutral text.
    pub text_muted: Color32,
}

pub(crate) const STEAM_STORE_PALETTE: SteamStoreSkinPalette = SteamStoreSkinPalette {
    canvas_bg: SpPalette::GREYNEUTRAL_2,
    panel_bg: SpPalette::GREYNEUTRAL_3,
    card_bg: SpPalette::GREYNEUTRAL_4,
    surface_raised: SpPalette::GREYNEUTRAL_6,
    border: SpPalette::GREYNEUTRAL_8,
    focus_fill: SpPalette::FOCUS_BG,
    focus_ink: SpPalette::FOCUS_INK,
    accent: SpPalette::BLUE_8,
    price_green: SpPalette::PLAY_GREEN,
    discount_bg: SpPalette::STORE_GREEN,
    text_primary: SpPalette::HIGH_EMPHASIS,
    text_secondary: SpPalette::GREYNEUTRAL_12,
    text_muted: SpPalette::GREYNEUTRAL_11,
};

/// Mandatory read-only banner badge for Community Market views (N07.09 / N07.10).
#[cfg(test)]
pub(crate) const READ_ONLY_MARKET_BADGE: &str = "只读浏览 · 不触发交易";

/// High-contrast Steam lime-white ink (`>= 4.5:1` WCAG AA) on `#5c7e10` discount badges.
pub(crate) const DISCOUNT_BADGE_TEXT: Color32 = Color32::from_rgb(0xf5, 0xff, 0xcc);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum CartPresence {
    SelfItem,
    GiftsOnly,
    Absent,
    Unknown,
}

pub(super) fn unique_lines(rows: &[model::CartLine]) -> std::collections::HashSet<u64> {
    let (mut seen, mut repeated) = (
        std::collections::HashSet::new(),
        std::collections::HashSet::new(),
    );
    for row in rows {
        if row.line_item_id == 0 || !seen.insert(row.line_item_id) {
            repeated.insert(row.line_item_id);
        }
    }
    seen.retain(|id| !repeated.contains(id));
    seen
}

pub(super) fn cart_presence(rows: Option<&[model::CartLine]>, package: u32) -> CartPresence {
    use CartPresence::*;
    let Some(rows) = rows.filter(|_| package != 0) else {
        return Unknown;
    };
    let keys = unique_lines(rows);
    let mut gift = false;
    let mut ambiguous = false;
    for row in rows
        .iter()
        .filter(|r| r.package_id == package || r.package_id == 0)
    {
        if row.package_id == 0
            || !keys.contains(&row.line_item_id)
            || (!row.is_gift && row.gift_to.is_some())
        {
            ambiguous = true;
        } else if row.is_gift {
            gift = true;
        } else {
            return SelfItem;
        }
    }
    if ambiguous {
        Unknown
    } else if gift {
        GiftsOnly
    } else {
        Absent
    }
}

/// Allocate the read-only description before a trailing action. When both
/// cannot fit at their readable sizes the action moves to its own line.
pub(super) fn data_action_widths(width: f32, wanted: f32, s: f32) -> (f32, f32, bool) {
    let width = width.max(1.0);
    let action = wanted.min(width);
    let available = width - wanted - 14.0 * s;
    if available >= 160.0 * s {
        (available, action, false)
    } else {
        (width, action, true)
    }
}

#[cfg(test)]
mod cart_viewport_tests {
    use super::*;
    fn row(id: u64, pkg: u32, gift: bool, to: Option<u32>) -> model::CartLine {
        model::CartLine {
            line_item_id: id,
            package_id: pkg,
            is_gift: gift,
            gift_to: to,
            ..Default::default()
        }
    }
    #[test]
    fn independent_self_and_gift_require_current_unambiguous_rows() {
        use CartPresence::*;
        let a = row(7, 80, false, None);
        let b = row(8, 80, true, None);
        let c = row(9, 80, true, Some(5));
        assert_eq!(cart_presence(None, 80), Unknown);
        assert_eq!(cart_presence(Some(&[]), 80), Absent);
        assert_eq!(cart_presence(Some(&[b.clone(), c.clone()]), 80), GiftsOnly);
        assert_eq!(cart_presence(Some(&[c.clone(), a.clone()]), 80), SelfItem);
        assert_eq!(cart_presence(Some(&[row(0, 80, false, None)]), 80), Unknown);
        assert_eq!(
            cart_presence(Some(&[row(6, 80, false, Some(5))]), 80),
            Unknown
        );
        assert_eq!(
            cart_presence(Some(&[a.clone(), row(7, 90, true, None)]), 80),
            Unknown
        );
        assert_eq!(
            unique_lines(&[a.clone(), b.clone(), c.clone()]),
            unique_lines(&[c, b, a])
        );
    }
    #[test]
    fn description_and_translated_actions_fit_300_to_900_at_all_scales() {
        for width in [300., 360., 480., 640., 900.] {
            for s in [1., 1.2, 1.42, 1.5] {
                for actual in [112., 221., 470., 1011.] {
                    let (desc, action, stacked) = data_action_widths(width, actual * s, s);
                    assert!(desc > 0. && action > 0. && action <= width && desc <= width);
                    if stacked {
                        assert_eq!(desc, width);
                    } else {
                        assert!(desc >= 160. * s && desc + action + 14. * s <= width + 0.001);
                    }
                }
            }
        }
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

fn rect_is_valid(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
        && rect.width() > 0.0
        && rect.height() > 0.0
}

fn fit_aspect_16_9(max_w: f32, max_h: f32) -> (f32, f32) {
    let w = max_w.max(0.0);
    let h = max_h.max(0.0);
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    const ASPECT: f32 = 16.0 / 9.0;
    if w / h > ASPECT {
        (h * ASPECT, h)
    } else {
        (w, w / ASPECT)
    }
}

// ============================================================================
// Native StoreApp read-only edition comparison (no action or checkout target).
// ============================================================================

pub(crate) struct EditionRowLayout {
    pub rect: Rect,
    name: std::sync::Arc<egui::Galley>,
    amount: std::sync::Arc<egui::Galley>,
    name_pos: Pos2,
    amount_pos: Pos2,
}

impl EditionRowLayout {
    pub(crate) fn name_elided(&self) -> bool { self.name.elided }
}

fn edition_text(p: &Painter, value: &str, font: egui::FontId, width: f32, max_rows: usize) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(value.to_owned(), font, Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.max_rows = max_rows;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

pub(crate) fn paint_edition_caption(p: &Painter, at: Pos2, width: f32, scale: f32,
    value: &str, title: bool) -> f32
{
    let s = sanitize_scale(scale);
    let font = if title { w::font_semibold(20.0 * s) } else { w::font(16.0 * s) };
    let galley = edition_text(p, value, font, width, usize::MAX);
    let height = galley.size().y;
    let ink = if title { STEAM_STORE_PALETTE.text_primary } else { STEAM_STORE_PALETTE.text_secondary };
    let clip = Rect::from_min_size(at, vec2(width.max(1.0), height.max(1.0)));
    p.with_clip_rect(clip).galley(at - galley.rect.min.to_vec2(), galley, ink);
    height
}

pub(crate) fn layout_edition_row(p: &Painter, at: Pos2, width: f32, scale: f32,
    name: &str, amount: &str) -> Option<EditionRowLayout>
{
    let s = sanitize_scale(scale);
    if !at.x.is_finite() || !at.y.is_finite() || !width.is_finite() || width <= 1.0 {
        return None;
    }
    let pad = (14.0 * s).min(width * 0.08);
    let inner = (width - 2.0 * pad).max(1.0);
    let gap = (12.0 * s).min(inner * 0.1);
    let name_font = w::font_semibold(20.0 * s);
    let amount_font = w::font_semibold(19.0 * s);
    let amount_natural = p.layout_no_wrap(amount.to_owned(), amount_font.clone(),
        Color32::PLACEHOLDER).size().x;
    // Narrow pages and long prices stack instead of clipping a currency
    // or letting the amount displace the entire edition name.
    let stack = inner < 380.0 * s || amount_natural > inner * 0.40;
    let amount_w = if stack { inner } else { amount_natural.max(120.0 * s).min(inner * 0.40) };
    let name_w = if stack { inner } else { (inner - amount_w - gap).max(1.0) };
    // The comparison is a list, not a page-sized focus target. A provider
    // caption must not push its own quote (or the next action) below it.
    // Only the name elides; keep every price digit and the currency visible.
    let name = edition_text(p, name, name_font, name_w, 2);
    let amount = edition_text(p, amount, amount_font, amount_w, usize::MAX);
    let content_h = if stack { name.size().y + gap + amount.size().y }
        else { name.size().y.max(amount.size().y) };
    let height = (content_h + 2.0 * pad).max((52.0 * s).max(paint::MIN_HIT_TARGET_PX));
    let rect = Rect::from_min_size(at, vec2(width, height));
    let content_top = rect.center().y - content_h * 0.5;
    let name_pos = pos2(at.x + pad, if stack { content_top } else { rect.center().y - name.size().y * 0.5 });
    let amount_pos = if stack {
        pos2(at.x + pad, content_top + name.size().y + gap)
    } else {
        pos2(rect.right() - pad - amount.size().x, rect.center().y - amount.size().y * 0.5)
    };
    Some(EditionRowLayout { rect, name, amount, name_pos, amount_pos })
}

pub(crate) fn paint_edition_row(p: &Painter, row: &EditionRowLayout, focused: bool, known: bool, scale: f32) {
    let s = sanitize_scale(scale);
    let pal = STEAM_STORE_PALETTE;
    let p = p.with_clip_rect(row.rect);
    let fill = if focused { pal.focus_fill } else { pal.surface_raised };
    let name_ink = if focused { pal.focus_ink } else { pal.text_primary };
    let amount_ink = if focused { pal.focus_ink } else if known { pal.price_green } else { pal.text_secondary };
    p.rect_filled(row.rect, paint::radius(4.0 * s), fill);
    p.galley(row.name_pos - row.name.rect.min.to_vec2(), row.name.clone(), name_ink);
    p.galley(row.amount_pos - row.amount.rect.min.to_vec2(), row.amount.clone(), amount_ink);
}

#[cfg(test)]
#[test]
fn w52_native_edition_row_wraps_long_names_and_amounts_at_all_scales() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut out = ctx.run_ui(Default::default(), |ui| {
        let painter = ui.painter();
        for scale in [0.85, 1.0, 1.25, 1.42, 1.5] {
            for width in [230.0, 480.0, 960.0] {
                let row = layout_edition_row(painter, pos2(10.0, 10.0), width, scale,
                    "An extremely long edition name with extra words and 独立版本名称很长",
                    "Price: 92233720368547758.07 USD").unwrap();
                let name = Rect::from_min_size(row.name_pos, row.name.size());
                let amount = Rect::from_min_size(row.amount_pos, row.amount.size());
                assert!(row.rect.expand(0.5).contains_rect(name));
                assert!(row.rect.expand(0.5).contains_rect(amount));
                assert!(!name.intersect(amount).is_positive());
                assert!(row.rect.height() >= paint::MIN_HIT_TARGET_PX);
                paint_edition_row(painter, &row, true, true, scale);
                paint_edition_row(painter, &row, false, false, scale);
            }
        }
    });
    textures.finish(&mut out);
}
#[cfg(test)]
#[test]
fn w52_edition_sizing_bounds_extreme_names_without_eliding_the_live_quote() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut out = ctx.run_ui(Default::default(), |ui| {
        let long_name = "真正的超长版本名称 / Super-long localized edition ".repeat(32);
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [240.0, 480.0, 960.0] {
                for quote in ["Price: 0.00 USD", "Price: 19.99 USD", "Price: Unknown",
                    "Price: 92233720368547758.07 USD"] {
                    let row = layout_edition_row(ui.painter(), pos2(31.0, 57.0),
                        width, scale, &long_name, quote).unwrap();
                    assert!(row.name_elided() && row.name.rows.len() == 2);
                    assert_eq!(row.name.text(), long_name); // full provider name for the tooltip
                    assert_eq!(row.amount.text(), quote);
                    assert!(!row.amount.elided);
                    let name = Rect::from_min_size(row.name_pos, row.name.size());
                    let amount = Rect::from_min_size(row.amount_pos, row.amount.size());
                    assert!(row.rect.expand(0.5).contains_rect(name));
                    assert!(row.rect.expand(0.5).contains_rect(amount));
                    assert!(!name.intersect(amount).is_positive());
                    assert!(row.rect.height() >= paint::MIN_HIT_TARGET_PX);
                    assert!(row.rect.bottom() <= row.rect.top() + 240.0 * scale);
                }
                let short = layout_edition_row(ui.painter(), pos2(31.0,57.0),
                    width,scale,"Base","0.00 USD").unwrap();
                assert!(!short.name_elided());
            }
        }
    });
    textures.finish(&mut out);
}

// ============================================================================
// 1. Discovery Queue Card (N01.07)
// ============================================================================

/// Handheld compatibility tier shown on the Discovery Queue card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompatTier {
    DeckVerified,
    Playable,
    Unsupported,
    Unknown,
}

impl CompatTier {
    /// The report supplied by the store is scoped to Steam Deck, not local Odin 3 QA.
    pub(crate) fn label(self) -> String {
        let rating = match self {
            Self::DeckVerified => i18n::t!("Verified"),
            Self::Playable => i18n::t!("Playable"),
            Self::Unsupported => i18n::t!("Unsupported"),
            Self::Unknown => i18n::t!("Unknown"),
        };
        format!("{}: {rating}", i18n::t!("Steam Deck"))
    }

    pub(crate) const fn badge_accent(self) -> Color32 {
        match self {
            Self::DeckVerified => STEAM_STORE_PALETTE.price_green,
            Self::Playable => SpPalette::AMBER,
            Self::Unsupported | Self::Unknown => STEAM_STORE_PALETTE.text_muted,
        }
    }
}

/// Focusable actions in the Discovery Queue action strip.
///
/// Strictly browsing/curation actions only — no purchase or checkout triggers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiscoveryAction {
    Next,
    ViewStorePage,
    AddToWishlist,
    Ignore,
}

impl DiscoveryAction {
    pub(crate) const ALL: [DiscoveryAction; 4] = [
        Self::Next,
        Self::ViewStorePage,
        Self::AddToWishlist,
        Self::Ignore,
    ];

    pub(crate) fn enabled(self, advancing: bool, wished: Option<bool>) -> bool {
        match self {
            Self::Next | Self::Ignore => !advancing,
            Self::AddToWishlist => wished.is_some(),
            Self::ViewStorePage => true,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Next => i18n::t!("Next"),
            Self::ViewStorePage => i18n::t!("View store page"),
            Self::AddToWishlist => i18n::t!("Add to wishlist"),
            Self::Ignore => i18n::t!("Ignore"),
        }
    }
}

/// Render specification for a single Discovery Queue card.
#[derive(Clone, Debug)]
pub(crate) struct DiscoveryQueueCardSpec<'a> {
    /// Actual one-based current index; unknown/out-of-range is not a new item.
    pub queue_index: usize,
    /// Actual total items, including an empty queue.
    pub queue_total: usize,
    pub title: &'a str,
    pub tags: &'a [&'a str],
    pub price_label: &'a str,
    pub original_price_label: Option<&'a str>,
    pub discount_percent: Option<u8>,
    pub compat: CompatTier,
    pub focused_action: Option<DiscoveryAction>,
    pub wished: Option<bool>,
    pub next_label: &'a str,
    pub advancing: bool,
}

impl<'a> DiscoveryQueueCardSpec<'a> {
    fn action_label(&self, action: DiscoveryAction) -> std::borrow::Cow<'_, str> {
        use std::borrow::Cow;
        match (action, self.wished) {
            (DiscoveryAction::Next, _) => Cow::Borrowed(self.next_label),
            (DiscoveryAction::AddToWishlist, None) => Cow::Owned(format!("{} · {}", i18n::t!("Wishlist"), i18n::t!("Unavailable"))),
            (DiscoveryAction::AddToWishlist, Some(true)) => Cow::Borrowed(i18n::t!("On your wishlist")),
            _ => Cow::Borrowed(action.label()),
        }
    }

    pub(crate) fn progress_label(&self) -> String {
        let total = self.queue_total;
        let label = i18n::t!("Discovery queue");
        if total == 0 {
            return format!("{label} · 0 / 0");
        }
        if (1..=total).contains(&self.queue_index) {
            format!("{label} · {} / {total}", self.queue_index)
        } else {
            // A stale or missing cursor should not invent the first/last game.
            format!("{label} · – / {total}")
        }
    }
}

/// Precomputed geometry for the Discovery Queue card.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DiscoveryQueueLayout {
    pub card: Rect,
    pub header_bar: Rect,
    pub progress_pill: Rect,
    pub hero_art: Rect,
    #[cfg(test)]
    pub info_panel: Rect,
    pub title_rect: Rect,
    pub tags_rect: Rect,
    #[cfg(test)]
    pub meta_row: Rect,
    pub price_badge: Rect,
    pub compat_pill: Rect,
    pub action_strip: Rect,
    pub action_rects: [Rect; 4],
}

impl DiscoveryQueueLayout {
    pub(crate) const ZERO: Self = Self {
        card: Rect::ZERO,
        header_bar: Rect::ZERO,
        progress_pill: Rect::ZERO,
        hero_art: Rect::ZERO,
        #[cfg(test)]
        info_panel: Rect::ZERO,
        title_rect: Rect::ZERO,
        tags_rect: Rect::ZERO,
        #[cfg(test)]
        meta_row: Rect::ZERO,
        price_badge: Rect::ZERO,
        compat_pill: Rect::ZERO,
        action_strip: Rect::ZERO,
        action_rects: [Rect::ZERO; 4],
    };
}

/// Computes non-overlapping, viewport-clamped geometry for the Discovery Queue card.
pub(crate) fn compute_discovery_layout(viewport: Rect, scale: f32) -> DiscoveryQueueLayout {
    if !rect_is_valid(viewport) {
        return DiscoveryQueueLayout::ZERO;
    }
    let s = sanitize_scale(scale);

    let margin = (20.0 * s)
        .min(viewport.width() * 0.05)
        .min(viewport.height() * 0.05);
    let avail = viewport.shrink(margin);
    let avail = if rect_is_valid(avail) { avail } else { viewport };

    let card_w = (1160.0 * s).min(avail.width());
    let card_h = (660.0 * s).min(avail.height());
    let card = Rect::from_center_size(avail.center(), vec2(card_w, card_h));

    let pad = (18.0 * s)
        .min(card.width() * 0.04)
        .min(card.height() * 0.04);
    let inner = card.shrink(pad);
    let inner = if rect_is_valid(inner) { inner } else { card };

    let gap = (12.0 * s)
        .min(inner.height() * 0.04)
        .min(inner.width() * 0.03);

    let header_h = (32.0 * s).min(inner.height() * 0.14);
    let action_h = (44.0 * s)
        .min(inner.height() * 0.18)
        .min((inner.height() - header_h).max(0.0));

    let header_bar = Rect::from_min_size(inner.min, vec2(inner.width(), header_h));
    let pill_w = (200.0 * s).min(header_bar.width());
    let progress_pill = Rect::from_min_size(header_bar.min, vec2(pill_w, header_bar.height()));

    let action_strip = Rect::from_min_max(
        pos2(inner.left(), (inner.bottom() - action_h).max(header_bar.bottom())),
        inner.max,
    );

    let body_top = (header_bar.bottom() + gap).min(action_strip.top());
    let body_bottom = (action_strip.top() - gap).max(body_top);
    let body_rect = Rect::from_min_max(pos2(inner.left(), body_top), pos2(inner.right(), body_bottom));

    // Use side-by-side 16:9 hero + info panel on wide viewports; stack cleanly on tiny viewports.
    let side_by_side = body_rect.width() >= (520.0 * s.min(1.25)) && body_rect.height() >= 140.0;
    let (hero_art, info_panel) = if side_by_side {
        let hero_max_w = ((body_rect.width() - gap) * 0.58).max(0.0);
        let (hw, hh) = fit_aspect_16_9(hero_max_w, body_rect.height());
        let hero_y = body_rect.top() + ((body_rect.height() - hh) * 0.5).max(0.0);
        let hero = Rect::from_min_size(pos2(body_rect.left(), hero_y), vec2(hw, hh));
        let info_left = (hero.right() + gap).min(body_rect.right());
        let info = Rect::from_min_max(pos2(info_left, body_rect.top()), body_rect.max);
        (hero, info)
    } else {
        let hero_max_h = ((body_rect.height() - gap) * 0.52).max(0.0);
        let (hw, hh) = fit_aspect_16_9(body_rect.width(), hero_max_h);
        let hero_x = body_rect.left() + ((body_rect.width() - hw) * 0.5).max(0.0);
        let hero = Rect::from_min_size(pos2(hero_x, body_rect.top()), vec2(hw, hh));
        let info_top = (hero.bottom() + gap).min(body_rect.bottom());
        let info = Rect::from_min_max(pos2(body_rect.left(), info_top), body_rect.max);
        (hero, info)
    };

    // Split info_panel into title, tags, and bottom meta row (price + compat pill).
    let info_h = info_panel.height();
    let title_h = (56.0 * s).min(info_h * 0.36);
    let meta_h = (34.0 * s)
        .min(info_h * 0.34)
        .min((info_h - title_h).max(0.0));
    let info_gap = (8.0 * s).min(((info_h - title_h - meta_h) * 0.25).max(0.0));

    let title_rect = Rect::from_min_size(info_panel.min, vec2(info_panel.width(), title_h));
    let meta_row = Rect::from_min_max(
        pos2(info_panel.left(), (info_panel.bottom() - meta_h).max(title_rect.bottom())),
        info_panel.max,
    );
    let tags_top = (title_rect.bottom() + info_gap).min(meta_row.top());
    let tags_bottom = (meta_row.top() - info_gap).max(tags_top);
    let tags_rect = Rect::from_min_max(pos2(info_panel.left(), tags_top), pos2(info_panel.right(), tags_bottom));

    let meta_gap = (8.0 * s).min(meta_row.width() * 0.06);
    let price_w = ((meta_row.width() - meta_gap) * 0.48).max(0.0);
    let price_badge = Rect::from_min_size(meta_row.min, vec2(price_w, meta_row.height()));
    let compat_left = (price_badge.right() + meta_gap).min(meta_row.right());
    let compat_pill = Rect::from_min_max(pos2(compat_left, meta_row.top()), meta_row.max);

    // 4 equal-width SteamOS focusable action buttons.
    let btn_gap = (10.0 * s).min(action_strip.width() * 0.04);
    let btn_w = ((action_strip.width() - 3.0 * btn_gap) / 4.0).max(0.0);
    let mut action_rects = [Rect::ZERO; 4];
    for (i, slot) in action_rects.iter_mut().enumerate() {
        let x0 = (action_strip.left() + i as f32 * (btn_w + btn_gap)).min(action_strip.right());
        let x1 = if i == 3 {
            action_strip.right().max(x0)
        } else {
            (x0 + btn_w).min(action_strip.right())
        };
        *slot = Rect::from_min_max(pos2(x0, action_strip.top()), pos2(x1, action_strip.bottom()));
    }

    DiscoveryQueueLayout {
        card,
        header_bar,
        progress_pill,
        hero_art,
        #[cfg(test)]
        info_panel,
        title_rect,
        tags_rect,
        #[cfg(test)]
        meta_row,
        price_badge,
        compat_pill,
        action_strip,
        action_rects,
    }
}

// Width-only truncation cannot confine vertical glyphs in a narrow high-scale
// card. The actual field, not a neighboring tag/price/action, owns this paint.
fn discovery_font(mut font: egui::FontId, field: Rect) -> egui::FontId {
    font.size = font.size.min(field.height() * 0.84);
    font
}

fn discovery_line(p: &Painter, field: Rect, anchor: Pos2, align: Align2, label: &str,
    font: egui::FontId, color: Color32, width: f32) {
    let clip = field.intersect(p.clip_rect());
    if !rect_is_valid(clip) || !rect_is_valid(field) { return; }
    let font = discovery_font(font, field);
    let width = width.min(field.width());
    if width <= 0.0 || font.size <= 0.0 { return; }
    paint::line(&p.with_clip_rect(clip), anchor, align, label, font, color, width);
}

fn discovery_discount(percent: Option<u8>) -> Option<u8> {
    percent.filter(|v| (1..=100).contains(v))
}

// Keep the provider's current localized amount (including currency) first.
// An optional longer comparison price must never displace that amount.
fn discovery_price_text(p: &Painter, spec: &DiscoveryQueueCardSpec<'_>, font: egui::FontId,
    width: f32) -> String {
    let current = spec.price_label;
    if current.trim().is_empty() { return String::new(); }
    if let Some(orig) = spec.original_price_label.filter(|v| !v.trim().is_empty())
        && discovery_discount(spec.discount_percent).is_some()
    {
        let both = format!("{current}  ({orig})");
        if paint::text_width(p, &both, font) <= width { return both; }
    }
    current.to_owned()
}

/// Paints the SteamOS Game Mode Discovery Queue card using the `sp.css` palette.
pub(crate) fn paint_discovery_card(
    p: &Painter,
    layout: &DiscoveryQueueLayout,
    spec: &DiscoveryQueueCardSpec<'_>,
    scale: f32,
) {
    if !rect_is_valid(layout.card) {
        return;
    }
    let card_clip = layout.card.intersect(p.clip_rect());
    if !rect_is_valid(card_clip) { return; }
    let card_painter = p.with_clip_rect(card_clip);
    let p = &card_painter;
    let s = sanitize_scale(scale);
    let pal = &STEAM_STORE_PALETTE;

    // Card frame (#171d25) with subtle neutral border (#3d4450).
    let card_r = paint::radius(10.0 * s);
    p.rect_filled(layout.card, card_r, pal.card_bg);
    p.rect_stroke(layout.card, card_r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);

    // Header progress pill: "探索队列 · 1 / 12"
    if rect_is_valid(layout.progress_pill) {
        let pill_r = paint::radius(layout.progress_pill.height() * 0.5);
        p.rect_filled(layout.progress_pill, pill_r, pal.surface_raised);
        p.rect_stroke(
            layout.progress_pill,
            pill_r,
            Stroke::new(1.0 * s, pal.border),
            StrokeKind::Inside,
        );
        let progress = spec.progress_label();
        discovery_line(
            p,
            layout.progress_pill,
            layout.progress_pill.center(),
            Align2::CENTER_CENTER,
            &progress,
            w::font_semibold(14.0 * s),
            pal.text_primary,
            (layout.progress_pill.width() - 16.0 * s).max(1.0),
        );
    }

    // 16:9 hero art container.
    if rect_is_valid(layout.hero_art) {
        let hero_r = paint::radius(6.0 * s);
        p.rect_filled(layout.hero_art, hero_r, pal.canvas_bg);
        p.rect_stroke(layout.hero_art, hero_r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);
        discovery_line(
            p,
            layout.hero_art,
            layout.hero_art.center(),
            Align2::CENTER_CENTER,
            spec.title,
            w::font_bold(20.0 * s),
            pal.text_muted,
            (layout.hero_art.width() - 24.0 * s).max(1.0),
        );
    }

    // Title
    if rect_is_valid(layout.title_rect) {
        discovery_line(
            p,
            layout.title_rect,
            pos2(layout.title_rect.left(), layout.title_rect.center().y),
            Align2::LEFT_CENTER,
            spec.title,
            w::font_bold(24.0 * s),
            pal.text_primary,
            layout.title_rect.width().max(1.0),
        );
    }

    // Tags strip (single-row neutral chips clipped to tags_rect).
    if rect_is_valid(layout.tags_rect) && !spec.tags.is_empty() {
        let tag_p = p.with_clip_rect(layout.tags_rect.intersect(p.clip_rect()));
        let chip_h = (24.0 * s).min(layout.tags_rect.height());
        let chip_y = layout.tags_rect.top() + ((layout.tags_rect.height() - chip_h) * 0.5).max(0.0);
        let tag_font = w::font((13.0 * s).min(chip_h * 0.84));
        let mut cursor_x = layout.tags_rect.left();
        for tag in spec.tags {
            let tw = paint::text_width(&tag_p, tag, tag_font.clone());
            let chip_w = tw + 16.0 * s;
            if cursor_x + chip_w > layout.tags_rect.right() && cursor_x > layout.tags_rect.left() {
                break;
            }
            let chip_r = Rect::from_min_size(
                pos2(cursor_x, chip_y),
                vec2(chip_w.min((layout.tags_rect.right() - cursor_x).max(0.0)), chip_h),
            );
            if rect_is_valid(chip_r) {
                let cr = paint::radius(4.0 * s);
                tag_p.rect_filled(chip_r, cr, pal.surface_raised);
                tag_p.rect_stroke(chip_r, cr, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);
                discovery_line(
                    &tag_p,
                    chip_r,
                    chip_r.center(),
                    Align2::CENTER_CENTER,
                    tag,
                    tag_font.clone(),
                    pal.text_secondary,
                    (chip_r.width() - 8.0 * s).max(1.0),
                );
            }
            cursor_x += chip_w + 6.0 * s;
        }
    }

    // The discount is only supplementary to a current price. Partial Details
    // may retain discount metadata after the amount or currency is unavailable.
    if rect_is_valid(layout.price_badge) && !spec.price_label.trim().is_empty() {
        let pr = paint::radius(4.0 * s);
        p.rect_filled(layout.price_badge, pr, pal.panel_bg);
        p.rect_stroke(layout.price_badge, pr, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);

        let left_pad = (8.0 * s).min(layout.price_badge.width() * 0.10);
        let right_pad = (6.0 * s).min(layout.price_badge.width() * 0.08);
        let amount_rect = |left| Rect::from_min_max(
            pos2(left, layout.price_badge.top()),
            pos2(layout.price_badge.right() - right_pad, layout.price_badge.bottom()),
        ).intersect(layout.price_badge);
        let mut amount = amount_rect(layout.price_badge.left() + left_pad);
        if let Some(pct) = discovery_discount(spec.discount_percent) {
            let disc_w = (46.0 * s).min(layout.price_badge.width() * 0.42);
            let disc_rect = Rect::from_min_size(
                layout.price_badge.min,
                vec2(disc_w, layout.price_badge.height()),
            );
            let beside = amount_rect(disc_rect.right() + left_pad);
            // Keep the real localized amount intact whenever it fits the badge
            // without decoration; never let the chip take its width first.
            if rect_is_valid(beside)
                && paint::text_width(p, spec.price_label, discovery_font(w::font_semibold(14.5 * s), beside))
                    <= beside.width()
            {
                amount = beside;
                p.rect_filled(disc_rect, pr, pal.discount_bg);
                discovery_line(
                    p,
                    disc_rect,
                    disc_rect.center(),
                    Align2::CENTER_CENTER,
                    &format!("-{pct}%"),
                    w::font_bold(14.0 * s),
                    DISCOUNT_BADGE_TEXT,
                    (disc_rect.width() - 4.0 * s).max(1.0),
                );
            }
        }

        if rect_is_valid(amount) {
            let font = discovery_font(w::font_semibold(14.5 * s), amount);
            let price_text = discovery_price_text(p, spec, font.clone(), amount.width());
            discovery_line(
                p, amount, amount.left_center(), Align2::LEFT_CENTER, &price_text,
                font, pal.price_green, amount.width(),
            );
        }
    }

    // Official Deck rating only. Runtime compatibility on this device is a separate signal.
    if rect_is_valid(layout.compat_pill) {
        let cr = paint::radius(layout.compat_pill.height() * 0.5);
        p.rect_filled(layout.compat_pill, cr, pal.surface_raised);
        p.rect_stroke(
            layout.compat_pill,
            cr,
            Stroke::new(1.0 * s, spec.compat.badge_accent().gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
        discovery_line(
            p,
            layout.compat_pill,
            layout.compat_pill.center(),
            Align2::CENTER_CENTER,
            &spec.compat.label(),
            w::font_semibold(13.0 * s),
            spec.compat.badge_accent(),
            (layout.compat_pill.width() - 14.0 * s).max(1.0),
        );
    }

    // Subtle sp.css hairline above the Discovery action strip.
    if rect_is_valid(layout.action_strip) && layout.action_strip.top() > layout.header_bar.bottom() + 4.0 * s {
        let sep_y = (layout.action_strip.top() - 6.0 * s).max(layout.header_bar.bottom());
        p.line_segment(
            [pos2(layout.action_strip.left(), sep_y), pos2(layout.action_strip.right(), sep_y)],
            Stroke::new(1.0 * s, pal.border.gamma_multiply(0.75)),
        );
    }

    // SteamOS focusable action strip (strictly no purchase triggers).
    for (action, rect) in DiscoveryAction::ALL.iter().zip(layout.action_rects.iter()) {
        if !rect_is_valid(*rect) {
            continue;
        }
        let enabled = action.enabled(spec.advancing, spec.wished);
        let focused = enabled && spec.focused_action == Some(*action);
        let r = paint::radius(6.0 * s);
        let (fill, ink) = if !enabled {
            (pal.card_bg, pal.text_muted)
        } else if focused {
            (pal.focus_fill, pal.focus_ink)
        } else {
            (pal.surface_raised, pal.text_primary)
        };
        p.rect_filled(*rect, r, fill);
        if focused {
            p.rect_stroke(
                *rect,
                r,
                Stroke::new(2.0 * s, pal.accent),
                StrokeKind::Inside,
            );
        } else {
            p.rect_stroke(*rect, r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);
        }

        let label = spec.action_label(*action);
        let action_clip = rect.intersect(p.clip_rect());
        if rect_is_valid(action_clip) {
            let label_rect = rect.shrink2(vec2((6.0 * s).min(rect.width() * 0.20), 0.0));
            super::steam_skin_views::fit_label(
                &p.with_clip_rect(action_clip), label_rect, Align2::CENTER_CENTER,
                label.as_ref(), discovery_font(w::font_semibold(15.0 * s), label_rect), ink,
            );
        }
    }
}

// ============================================================================
// 2. Read-Only Community Market View (N07.09 / N07.10)
// ============================================================================

/// Three-tab selector for the Read-Only Community Market view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarketTab {
    BuyOrders,
    History,
    Listings,
}

impl MarketTab {
    pub(crate) const ALL: [MarketTab; 3] = [Self::BuyOrders, Self::History, Self::Listings];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::BuyOrders => i18n::t!("Buy orders"),
            Self::History => i18n::t!("History"),
            Self::Listings => i18n::t!("My listings"),
        }
    }
}

/// A single price-history sample for the pure-egui sparkline chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MarketPricePoint {
    pub price: f32,
}

/// Render specification for a single read-only Market listing row.
#[derive(Clone, Debug)]
pub(crate) struct MarketListingRowSpec<'a> {
    pub item_name: &'a str,
    pub listing_price: &'a str,
    pub status: &'a str,
    pub highlight_status: bool,
    pub focused: bool,
}

/// The display status is not a grant. Only the existing actor ticket permits
/// an edit; the last applied same-owner rows may still be read during refresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WishlistMembership {
    Unavailable,
    Loading,
    Offline,
    Reconnecting,
    Saving,
    Failed,
    Unconfirmed,
    Ready,
}

impl WishlistMembership {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Unavailable => i18n::t!("Unavailable"),
            Self::Loading => i18n::t!("Loading…"),
            Self::Offline => i18n::t!("Steam is offline"),
            Self::Reconnecting => i18n::t!("Reconnecting…"),
            Self::Saving => i18n::t!("Saving…"),
            Self::Failed => i18n::t!("Couldn't load your wishlist."),
            Self::Unconfirmed => i18n::t!("Your wishlist change hasn't been confirmed. Reload to check it."),
            Self::Ready => "",
        }
    }
}

pub(super) fn wishlist_members(
    state: &client::State,
    demo: bool,
) -> (WishlistMembership, &[(model::AppId, u64)]) {
    use WishlistMembership as Seen;

    let snapshot = state.wishlist.as_deref();
    if demo {
        return match (state.account.as_str(), snapshot) {
            ("demo", Some(entries)) => (Seen::Ready, entries),
            _ => (Seen::Unavailable, &[]),
        };
    }
    if crate::offline_ui::session_owner(state).is_none() {
        return (Seen::Unavailable, &[]);
    }

    let status = match state.link {
        client::Link::Offline => Seen::Offline,
        client::Link::Reconnecting { .. } => Seen::Reconnecting,
        client::Link::Online => match &state.wishlist_status {
            client::WishlistStatus::Unavailable => Seen::Unavailable,
            client::WishlistStatus::Initial(_) | client::WishlistStatus::Loading => Seen::Loading,
            client::WishlistStatus::Saving => Seen::Saving,
            client::WishlistStatus::Failed(_) => Seen::Failed,
            client::WishlistStatus::Unconfirmed(_) => Seen::Unconfirmed,
            client::WishlistStatus::Ready(_) if snapshot.is_some() => Seen::Ready,
            client::WishlistStatus::Ready(_) => Seen::Unavailable,
        },
    };
    (status, snapshot.unwrap_or_default())
}

/// Match the store provider's locale resolver. The caller still invokes its
/// ordinary entry point, which retires old scope before returning without a fetch.
pub(super) fn offline_store_locale_missing(state: &client::State, demo: bool) -> bool {
    !demo
        && crate::offline_ui::session_owner(state).is_some()
        && state.link == client::Link::Offline
        && model::store_country(state.wallet.map(|w| w.1), state.country.trim()).is_none()
}

/// A returned product isn't by itself an offer. The provider supplies the
/// advertised price/discount; never turn an absent amount into a zero quote.
pub(super) fn wishlist_offer_discount(
    is_free: bool,
    formatted_price: Option<&str>,
    final_price: Option<u64>,
    currency: &str,
    discount: u8,
) -> Option<u8> {
    if is_free {
        return (discount == 0 && final_price.is_none_or(|cents| cents == 0)).then_some(0);
    }
    // QueryItem may carry bare cents but no currency. Price::format would
    // interpret "" as USD; only accept numeric prices with the source's ISO.
    let numeric = final_price.is_some_and(|cents| i64::try_from(cents).is_ok())
        && currency.len() == 3 && currency.bytes().all(|byte| byte.is_ascii_uppercase());
    (discount <= 100
        && (formatted_price.is_some_and(|text| !text.trim().is_empty()) || numeric))
        .then_some(discount)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WishlistOffers {
    pub(super) known: usize,
    pub(super) discounted: usize,
    pub(super) missing: usize,
    pub(super) pending: bool,
    pub(super) failed: bool,
}

impl WishlistOffers {
    pub(super) fn observe(
        rows: impl Iterator<Item = Option<u8>>,
        done: bool,
        failed: bool,
    ) -> Self {
        let mut state = Self {
            known: 0,
            discounted: 0,
            missing: 0,
            pending: !done && !failed,
            failed,
        };
        for discount in rows {
            if let Some(discount) = discount {
                state.known += 1;
                state.discounted += usize::from(discount > 0);
            } else {
                state.missing += 1;
            }
        }
        state
    }

    pub(super) fn exact(self) -> bool {
        !self.pending && !self.failed && self.missing == 0
    }

    pub(super) fn message(self) -> String {
        if self.failed {
            i18n::t!("Couldn't load the games on your wishlist.").to_string()
        } else if self.pending {
            i18n::t!("Loading…").to_string()
        } else if self.missing > 0 {
            i18n::t!("Store details unavailable for {n} wishlist entries.", n = self.missing)
        } else {
            String::new()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WishlistEmpty {
    MembersPending,
    EmptyWishlist,
    OffersPending,
    NoMatchingGames,
}

pub(super) fn wishlist_empty(
    members: WishlistMembership,
    member_count: usize,
    offers: WishlistOffers,
) -> WishlistEmpty {
    if members != WishlistMembership::Ready {
        WishlistEmpty::MembersPending
    } else if member_count == 0 {
        WishlistEmpty::EmptyWishlist
    } else if offers.exact() {
        WishlistEmpty::NoMatchingGames
    } else {
        WishlistEmpty::OffersPending
    }
}

pub(super) fn paint_wishlist_summary(
    painter: &Painter,
    at: Pos2,
    summary: &str,
    ink: Color32,
    width: f32,
    scale: f32,
) -> Rect {
    paint::wrapped(painter, at, summary, w::font_medium(19.0 * scale), ink, width, 3)
}

/// Paint a wrapped, inert Store status in the regular empty-state region.
pub(super) fn paint_store_status(
    painter: &Painter,
    area: Rect,
    (icon, title, body): (&str, &str, &str),
    [icon_ink, title_ink, body_ink]: [Color32; 3],
    scale: f32,
) -> Rect {
    let center = area.center().x;
    let width = (area.width() - 16.0 * scale).max(1.0);
    let icon_rect = painter.text(
        pos2(center, area.top() + 150.0 * scale),
        Align2::CENTER_CENTER,
        icon,
        w::font(64.0 * scale),
        icon_ink,
    );
    let line = |text, y, font: egui::FontId, ink| {
        let line_width = (paint::text_width(painter, text, font.clone()) + 1.0).clamp(1.0, width);
        paint::wrapped(painter, pos2(center - line_width * 0.5, y), text, font, ink, line_width, 3)
    };
    let title_rect = line(title, area.top() + 220.0 * scale, w::font_bold(26.0 * scale), title_ink);
    let ink = icon_rect.union(title_rect);
    if body.is_empty() {
        ink
    } else {
        ink.union(line(body, title_rect.bottom() + 12.0 * scale, w::font(18.0 * scale), body_ink))
    }
}

// A paging destination is registered on the *next* UI pass; feeding it to
// Focus::end while the previous page is registered would select the All chip.
// Keep this ticket in view-local egui temp state and consume it after the new
// rows register. It contains no text, query payload, or submit capability.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WishlistPageFocus {
    pub owner: model::SteamId,
    pub view: egui::Id, // visit + filter/sort + destination page
    pub issued_frame: u64,
    pub first_app: model::AppId,
}

impl WishlistPageFocus {
    pub(crate) fn destination(self, owner: model::SteamId, view: egui::Id, frame: u64,
        explicit_navigation: bool, page_apps: &[model::AppId]) -> Option<egui::Id> {
        if self.owner != owner || self.view != view || explicit_navigation
            || !matches!(frame.checked_sub(self.issued_frame), Some(1 | 2)) { return None; }
        let app = if self.first_app != 0 && page_apps.contains(&self.first_app) { self.first_app }
            else { page_apps.iter().copied().find(|id| *id != 0)? };
        Some(egui::Id::unique(("bp-wish-row", app)))
    }
}

// This layer can authorize displaying a review or refreshing a quote, never
// placing a sale. Regional policy outranks even a valid fee quote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MarketFeeGate { Overview, Restricted, Missing { retry: bool }, ReviewOnly }

impl MarketFeeGate {
    pub(crate) fn wallet_unavailable_reason() -> &'static str {
        i18n::t!("Wallet currency unavailable. Selling is disabled.")
    }

    pub(crate) fn for_quote(restricted: bool, can_query: bool, in_flight: bool,
        rules: Option<model::fees::Rules>, item_fee: Option<f64>) -> Self {
        if restricted { return Self::Restricted; }
        let verified = rules.is_some_and(|r| (0.0..=1.0).contains(&r.percent)
            && (0.0..=1.0).contains(&r.game_default)
            && item_fee.is_none_or(|fee| (0.0..=1.0).contains(&fee))
            && r.base <= i32::MAX as u64 && r.minimum <= i32::MAX as u64);
        if can_query && !in_flight && verified { Self::ReviewOnly }
        else { Self::Missing { retry: can_query && !in_flight } }
    }

    pub(crate) fn reason(self) -> Option<&'static str> {
        match self {
            Self::Overview => Some(i18n::t!("Read-only · No transactions")),
            Self::Restricted => Some(i18n::t!("Market region unavailable or restricted. Selling is disabled.")),
            Self::Missing { .. } => Some(i18n::t!("Market fees unavailable. Selling is disabled.")),
            Self::ReviewOnly => None,
        }
    }

    // Re-evaluate the current live account and item on the explicit Retry
    // click. A stale quote, a duplicate click or a region block cannot sell.
    pub(crate) fn retry_quote(state: &client::State, owner: model::SteamId, app: model::AppId,
        name: &str, item_fee: Option<f64>, restricted: bool, in_flight: bool) -> Option<client::Command> {
        let currency = state.market_currency()?;
        let allowed = owner != 0 && owner == state.steam_id && app != 0 && !name.trim().is_empty()
            && state.account != "demo" && state.phase == client::state::Phase::LoggedIn && state.online();
        if Self::for_quote(restricted, allowed, in_flight, state.market_fee_rules(app, name), item_fee)
            != (Self::Missing { retry: true }) { return None; }
        Some(client::Command::MarketPrice { app_id: app, hash_name: name.to_owned(), currency,
            country: state.country.clone(), full: true, retry_web: true })
    }
}

/// Top-level render specification for the Read-Only Community Market screen.
#[derive(Clone, Debug)]
pub(crate) struct MarketViewSpec<'a> {
    pub title: &'a str,
    pub active_tab: MarketTab,
    pub focused_tab: Option<MarketTab>,
    pub currency_symbol: &'a str,
    pub price_history: &'a [MarketPricePoint],
    pub rows: &'a [MarketListingRowSpec<'a>],
}

impl<'a> MarketViewSpec<'a> {
    /// Always returns the explicit read-only invariant badge.
    pub(crate) fn read_only_badge(&self) -> &'static str {
        MarketFeeGate::Overview.reason().expect("overview always has a read-only label")
    }
}

/// Normalized geometry output for the price-history sparkline.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SparklineGeometry {
    pub points: Vec<Pos2>,
    pub min_price: Option<f32>,
    pub max_price: Option<f32>,
    #[cfg(test)]
    pub is_constant: bool,
    #[cfg(test)]
    pub valid_count: usize,
    #[cfg(test)]
    pub ignored_non_finite: usize,
}

/// Normalizes raw price samples into screen-space points inside `plot_rect`.
///
/// Safely filters `NaN` / `±inf`, handles empty slices, single-point series,
/// and constant series without division by zero.
pub(crate) fn normalize_sparkline_points(
    data: &[MarketPricePoint],
    plot_rect: Rect,
) -> SparklineGeometry {
    let mut valid_prices: Vec<f32> = Vec::with_capacity(data.len());
    #[cfg(test)]
    let mut ignored_non_finite = 0usize;
    for pt in data {
        if pt.price.is_finite() {
            valid_prices.push(pt.price);
        } else {
            #[cfg(test)]
            {
                ignored_non_finite += 1;
            }
        }
    }

    if valid_prices.is_empty() || !rect_is_valid(plot_rect) {
        return SparklineGeometry {
            points: Vec::new(),
            min_price: None,
            max_price: None,
            #[cfg(test)]
            is_constant: false,
            #[cfg(test)]
            valid_count: 0,
            #[cfg(test)]
            ignored_non_finite,
        };
    }

    let mut min_p = valid_prices[0];
    let mut max_p = valid_prices[0];
    for &v in &valid_prices[1..] {
        if v < min_p {
            min_p = v;
        }
        if v > max_p {
            max_p = v;
        }
    }

    let span = max_p - min_p;
    let is_constant = valid_prices.len() == 1
        || !span.is_finite()
        || span.abs() <= f32::EPSILON * max_p.abs().max(1.0);

    let count = valid_prices.len();
    let mut points = Vec::with_capacity(count);
    for (i, &price) in valid_prices.iter().enumerate() {
        let x = if count == 1 {
            plot_rect.center().x
        } else {
            plot_rect.left() + (i as f32 / (count - 1) as f32) * plot_rect.width()
        };
        let y = if is_constant {
            plot_rect.center().y
        } else {
            let norm = ((price - min_p) / span).clamp(0.0, 1.0);
            plot_rect.bottom() - norm * plot_rect.height()
        };
        points.push(pos2(x, y));
    }

    SparklineGeometry {
        points,
        min_price: Some(min_p),
        max_price: Some(max_p),
        #[cfg(test)]
        is_constant,
        #[cfg(test)]
        valid_count: count,
        #[cfg(test)]
        ignored_non_finite,
    }
}

/// Precomputed geometry for the Read-Only Community Market view.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MarketLayout {
    pub panel: Rect,
    pub header_rect: Rect,
    pub title_rect: Rect,
    pub read_only_badge_rect: Rect,
    pub tab_strip_rect: Rect,
    pub tab_rects: [Rect; 3],
    pub sparkline_card_rect: Rect,
    pub sparkline_plot_rect: Rect,
    pub table_header_rect: Rect,
    pub rows_container_rect: Rect,
    pub row_rects: Vec<Rect>,
}

impl MarketLayout {
    pub(crate) fn empty() -> Self {
        Self {
            panel: Rect::ZERO,
            header_rect: Rect::ZERO,
            title_rect: Rect::ZERO,
            read_only_badge_rect: Rect::ZERO,
            tab_strip_rect: Rect::ZERO,
            tab_rects: [Rect::ZERO; 3],
            sparkline_card_rect: Rect::ZERO,
            sparkline_plot_rect: Rect::ZERO,
            table_header_rect: Rect::ZERO,
            rows_container_rect: Rect::ZERO,
            row_rects: Vec::new(),
        }
    }
}

/// Computes non-overlapping, viewport-clamped geometry for the Read-Only Market view.
pub(crate) fn compute_market_layout(
    viewport: Rect,
    scale: f32,
    visible_rows: usize,
) -> MarketLayout {
    if !rect_is_valid(viewport) {
        return MarketLayout::empty();
    }
    let s = sanitize_scale(scale);

    let margin = (18.0 * s)
        .min(viewport.width() * 0.05)
        .min(viewport.height() * 0.05);
    let panel = viewport.shrink(margin);
    let panel = if rect_is_valid(panel) { panel } else { viewport };

    let pad = (16.0 * s)
        .min(panel.width() * 0.04)
        .min(panel.height() * 0.04);
    let inner = panel.shrink(pad);
    let inner = if rect_is_valid(inner) { inner } else { panel };

    let total_h = inner.height();
    let header_h = (36.0 * s).min(total_h * 0.14);
    let tab_h = (44.0 * s).min(total_h * 0.14);
    let spark_h = (140.0 * s).min(total_h * 0.32);
    let table_hdr_h = (28.0 * s).min(total_h * 0.10);

    let remaining_for_rows_and_gaps = (total_h - header_h - tab_h - spark_h - table_hdr_h).max(0.0);
    let gap = (10.0 * s).min(remaining_for_rows_and_gaps * 0.12);

    let mut y = inner.top();
    let header_rect = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), header_h));
    y = (header_rect.bottom() + gap).min(inner.bottom());

    let tab_strip_rect = Rect::from_min_size(
        pos2(inner.left(), y),
        vec2(inner.width(), tab_h.min((inner.bottom() - y).max(0.0))),
    );
    y = (tab_strip_rect.bottom() + gap).min(inner.bottom());

    let sparkline_card_rect = Rect::from_min_size(
        pos2(inner.left(), y),
        vec2(inner.width(), spark_h.min((inner.bottom() - y).max(0.0))),
    );
    y = (sparkline_card_rect.bottom() + gap).min(inner.bottom());

    let table_header_rect = Rect::from_min_size(
        pos2(inner.left(), y),
        vec2(inner.width(), table_hdr_h.min((inner.bottom() - y).max(0.0))),
    );
    y = (table_header_rect.bottom() + gap).min(inner.bottom());

    let rows_container_rect = Rect::from_min_max(pos2(inner.left(), y), inner.max);

    // Header split: title (left) + explicit read-only badge (right).
    let header_gap = (8.0 * s).min(header_rect.width() * 0.04);
    let badge_w = (220.0 * s).min((header_rect.width() - header_gap) * 0.52).max(0.0);
    let read_only_badge_rect = Rect::from_min_max(
        pos2((header_rect.right() - badge_w).max(header_rect.left()), header_rect.top()),
        header_rect.max,
    );
    let title_right = (read_only_badge_rect.left() - header_gap).max(header_rect.left());
    let title_rect = Rect::from_min_max(header_rect.min, pos2(title_right, header_rect.bottom()));

    // Three-tab strip: "求购单" / "交易记录" / "我的挂单".
    let tab_gap = (10.0 * s).min(tab_strip_rect.width() * 0.04);
    let tab_w = ((tab_strip_rect.width() - tab_gap * 2.0) / 3.0)
        .min(168.0 * s)
        .max(0.0);
    let tab0 = Rect::from_min_size(tab_strip_rect.min, vec2(tab_w, tab_strip_rect.height()));
    let tab1_left = (tab0.right() + tab_gap).min(tab_strip_rect.right());
    let tab1 = Rect::from_min_max(
        pos2(tab1_left, tab_strip_rect.top()),
        pos2((tab1_left + tab_w).min(tab_strip_rect.right()), tab_strip_rect.bottom()),
    );
    let tab2_left = (tab1.right() + tab_gap).min(tab_strip_rect.right());
    let tab2 = Rect::from_min_max(
        pos2(tab2_left, tab_strip_rect.top()),
        pos2((tab2_left + tab_w).min(tab_strip_rect.right()), tab_strip_rect.bottom()),
    );

    // Sparkline plot area inset inside sparkline_card_rect (leaving room for min/max labels).
    let sp_pad_x = (14.0 * s).min(sparkline_card_rect.width() * 0.08);
    let sp_pad_top = (24.0 * s).min(sparkline_card_rect.height() * 0.26);
    let sp_pad_bot = (20.0 * s).min(sparkline_card_rect.height() * 0.22);
    let plot_left = (sparkline_card_rect.left() + sp_pad_x).min(sparkline_card_rect.right());
    let plot_right = (sparkline_card_rect.right() - sp_pad_x).max(plot_left);
    let plot_top = (sparkline_card_rect.top() + sp_pad_top).min(sparkline_card_rect.bottom());
    let plot_bottom = (sparkline_card_rect.bottom() - sp_pad_bot).max(plot_top);
    let sparkline_plot_rect = Rect::from_min_max(pos2(plot_left, plot_top), pos2(plot_right, plot_bottom));

    // Listing rows inside rows_container_rect.
    let mut row_rects = Vec::with_capacity(visible_rows);
    if visible_rows > 0 && rect_is_valid(rows_container_rect) {
        let row_gap = (6.0 * s).min(rows_container_rect.height() * 0.04);
        let total_gaps = row_gap * visible_rows.saturating_sub(1) as f32;
        let max_row_h = ((rows_container_rect.height() - total_gaps).max(0.0)) / visible_rows as f32;
        let row_h = (44.0 * s).min(max_row_h);
        let mut ry = rows_container_rect.top();
        for _ in 0..visible_rows {
            let r_bottom = (ry + row_h).min(rows_container_rect.bottom());
            row_rects.push(Rect::from_min_max(
                pos2(rows_container_rect.left(), ry),
                pos2(rows_container_rect.right(), r_bottom.max(ry)),
            ));
            ry = (r_bottom + row_gap).min(rows_container_rect.bottom());
        }
    }

    MarketLayout {
        panel,
        header_rect,
        title_rect,
        read_only_badge_rect,
        tab_strip_rect,
        tab_rects: [tab0, tab1, tab2],
        sparkline_card_rect,
        sparkline_plot_rect,
        table_header_rect,
        rows_container_rect,
        row_rects,
    }
}

/// Paints the pure-egui Community Market price-history sparkline chart.
pub(crate) fn paint_market_sparkline(
    p: &Painter,
    card_rect: Rect,
    plot_rect: Rect,
    points: &[MarketPricePoint],
    currency_symbol: &str,
    scale: f32,
) -> SparklineGeometry {
    let geom = normalize_sparkline_points(points, plot_rect);
    if !rect_is_valid(card_rect) {
        return geom;
    }
    let s = sanitize_scale(scale);
    let pal = &STEAM_STORE_PALETTE;
    let r = paint::radius(8.0 * s);

    p.rect_filled(card_rect, r, pal.card_bg);
    p.rect_stroke(card_rect, r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);

    if !rect_is_valid(plot_rect) {
        return geom;
    }

    // Subtle horizontal gridlines.
    let grid_stroke = Stroke::new(1.0, pal.border.gamma_multiply(0.45));
    for frac in [0.0_f32, 0.5, 1.0] {
        let gy = plot_rect.top() + plot_rect.height() * frac;
        p.line_segment([pos2(plot_rect.left(), gy), pos2(plot_rect.right(), gy)], grid_stroke);
    }

    // Min / max price labels anchored inside the card header & footer margins.
    let label_font = w::font(12.5 * s);
    let label_max_w = (plot_rect.width() * 0.48).max(1.0);
    if let (Some(min_p), Some(max_p)) = (geom.min_price, geom.max_price) {
        let max_text = format!("{} {currency_symbol}{max_p:.2}", i18n::t!("High"));
        let min_text = format!("{} {currency_symbol}{min_p:.2}", i18n::t!("Low"));
        let top_y = card_rect.top() + ((plot_rect.top() - card_rect.top()) * 0.5).max(0.0);
        let bot_y = plot_rect.bottom() + ((card_rect.bottom() - plot_rect.bottom()) * 0.5).max(0.0);
        paint::line(
            p,
            pos2(plot_rect.left(), top_y),
            Align2::LEFT_CENTER,
            i18n::t!("Price history"),
            w::font_semibold(12.5 * s),
            pal.text_secondary,
            label_max_w,
        );
        paint::line(
            p,
            pos2(plot_rect.right(), top_y),
            Align2::RIGHT_CENTER,
            &max_text,
            label_font.clone(),
            pal.price_green,
            label_max_w,
        );
        paint::line(
            p,
            pos2(plot_rect.right(), bot_y),
            Align2::RIGHT_CENTER,
            &min_text,
            label_font,
            pal.text_muted,
            label_max_w,
        );
    } else {
        paint::line(
            p,
            plot_rect.center(),
            Align2::CENTER_CENTER,
            i18n::t!("No valid price history available"),
            w::font(13.5 * s),
            pal.text_muted,
            plot_rect.width().max(1.0),
        );
        return geom;
    }

    // Draw sparkline curve in #1a9fff.
    let line_stroke = Stroke::new((2.0 * s).max(1.2), pal.accent);
    if geom.points.len() == 1 {
        let pt = geom.points[0];
        p.line_segment(
            [pos2(plot_rect.left(), pt.y), pos2(plot_rect.right(), pt.y)],
            Stroke::new((1.5 * s).max(1.0), pal.accent.gamma_multiply(0.65)),
        );
        p.circle_filled(pt, (3.5 * s).max(2.0), pal.accent);
    } else {
        for seg in geom.points.windows(2) {
            p.line_segment([seg[0], seg[1]], line_stroke);
        }
        if let Some(&first) = geom.points.first() {
            p.circle_filled(first, (2.5 * s).max(1.5), pal.accent);
        }
        if let Some(&last) = geom.points.last() {
            p.circle_filled(last, (3.5 * s).max(2.0), pal.accent);
        }
    }

    geom
}

fn market_row_columns(row_rect: Rect, scale: f32) -> (Rect, Rect, Rect) {
    let s = sanitize_scale(scale);
    let pad_x = (12.0 * s).min(row_rect.width() * 0.05);
    let inner = Rect::from_min_max(
        pos2((row_rect.left() + pad_x).min(row_rect.right()), row_rect.top()),
        pos2((row_rect.right() - pad_x).max(row_rect.left()), row_rect.bottom()),
    );
    let gap = (8.0 * s).min(inner.width() * 0.03);
    let usable_w = (inner.width() - 2.0 * gap).max(0.0);
    let name_w = usable_w * 0.54;
    let price_w = usable_w * 0.24;

    let name_rect = Rect::from_min_size(inner.min, vec2(name_w, inner.height()));
    let price_left = (name_rect.right() + gap).min(inner.right());
    let price_rect = Rect::from_min_max(
        pos2(price_left, inner.top()),
        pos2((price_left + price_w).min(inner.right()), inner.bottom()),
    );
    let status_left = (price_rect.right() + gap).min(inner.right());
    let status_rect = Rect::from_min_max(pos2(status_left, inner.top()), inner.max);
    (name_rect, price_rect, status_rect)
}

/// Paints a single read-only Community Market listing row (物品名称, 挂单价, 状态).
pub(crate) fn paint_market_listing_row(
    p: &Painter,
    row_rect: Rect,
    spec: &MarketListingRowSpec<'_>,
    scale: f32,
) {
    if !rect_is_valid(row_rect) {
        return;
    }
    let s = sanitize_scale(scale);
    let pal = &STEAM_STORE_PALETTE;
    let r = paint::radius(6.0 * s);

    let (fill, name_col, price_col, status_col) = if spec.focused {
        (pal.focus_fill, pal.focus_ink, pal.focus_ink, pal.focus_ink)
    } else {
        let st = if spec.highlight_status {
            pal.accent
        } else {
            pal.text_secondary
        };
        (pal.surface_raised, pal.text_primary, pal.price_green, st)
    };

    p.rect_filled(row_rect, r, fill);
    if spec.focused {
        p.rect_stroke(
            row_rect,
            r,
            Stroke::new(2.0 * s, pal.accent),
            StrokeKind::Inside,
        );
    } else {
        p.rect_stroke(row_rect, r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);
    }

    let (name_rect, price_rect, status_rect) = market_row_columns(row_rect, s);
    let font_size = (14.5 * s).min(row_rect.height() * 0.65).max(8.0);

    if rect_is_valid(name_rect) {
        super::steam_skin_views::fit_label(
            p, name_rect, Align2::LEFT_CENTER, spec.item_name, w::font_semibold(font_size), name_col,
        );
    }
    if rect_is_valid(price_rect) {
        paint::line(
            p,
            pos2(price_rect.right(), price_rect.center().y),
            Align2::RIGHT_CENTER,
            spec.listing_price,
            w::font_semibold(font_size),
            price_col,
            price_rect.width().max(1.0),
        );
    }
    if rect_is_valid(status_rect) {
        paint::line(
            p,
            pos2(status_rect.right(), status_rect.center().y),
            Align2::RIGHT_CENTER,
            spec.status,
            w::font(font_size),
            status_col,
            status_rect.width().max(1.0),
        );
    }
}

/// Paints the full Read-Only Community Market view (header, read-only badge,
/// dual tabs, sparkline chart, column header, and listing rows).
pub(crate) fn paint_market_view(
    p: &Painter,
    layout: &MarketLayout,
    spec: &MarketViewSpec<'_>,
    scale: f32,
) -> SparklineGeometry {
    if !rect_is_valid(layout.panel) {
        return normalize_sparkline_points(spec.price_history, Rect::ZERO);
    }
    let s = sanitize_scale(scale);
    let pal = &STEAM_STORE_PALETTE;

    // Outer panel (#141a21) + neutral border (#3d4450).
    let panel_r = paint::radius(10.0 * s);
    p.rect_filled(layout.panel, panel_r, pal.panel_bg);
    p.rect_stroke(layout.panel, panel_r, Stroke::new(1.0 * s, pal.border), StrokeKind::Inside);

    // Header title
    if rect_is_valid(layout.title_rect) {
        paint::line(
            p,
            pos2(layout.title_rect.left(), layout.title_rect.center().y),
            Align2::LEFT_CENTER,
            spec.title,
            w::font_bold(22.0 * s),
            pal.text_primary,
            layout.title_rect.width().max(1.0),
        );
    }

    // Explicit read-only badge: "只读浏览 · 不触发交易"
    if rect_is_valid(layout.read_only_badge_rect) {
        let br = paint::radius(layout.read_only_badge_rect.height() * 0.5);
        p.rect_filled(layout.read_only_badge_rect, br, pal.surface_raised);
        p.rect_stroke(
            layout.read_only_badge_rect,
            br,
            Stroke::new(1.2 * s, pal.accent),
            StrokeKind::Inside,
        );
        paint::line(
            p,
            layout.read_only_badge_rect.center(),
            Align2::CENTER_CENTER,
            spec.read_only_badge(),
            w::font_semibold(13.0 * s),
            pal.accent,
            (layout.read_only_badge_rect.width() - 16.0 * s).max(1.0),
        );
    }

    // Dual-tab strip: "我的挂单" / "市场行情"
    for (tab, rect) in MarketTab::ALL.iter().zip(layout.tab_rects.iter()) {
        if !rect_is_valid(*rect) {
            continue;
        }
        let focused = spec.focused_tab == Some(*tab);
        let active = spec.active_tab == *tab;
        let tr = paint::radius(6.0 * s);
        let (fill, ink) = if focused {
            (pal.focus_fill, pal.focus_ink)
        } else if active {
            (pal.surface_raised, pal.text_primary)
        } else {
            (pal.card_bg, pal.text_muted)
        };
        p.rect_filled(*rect, tr, fill);
        p.rect_stroke(
            *rect,
            tr,
            Stroke::new(if active || focused { 1.5 * s } else { 1.0 * s }, if active || focused { pal.accent } else { pal.border }),
            StrokeKind::Inside,
        );
        if active && !focused {
            let bar_h = (3.0 * s).min(rect.height() * 0.25);
            let bar = Rect::from_min_max(
                pos2(rect.left() + 8.0 * s, (rect.bottom() - bar_h).max(rect.top())),
                pos2((rect.right() - 8.0 * s).max(rect.left() + 8.0 * s), rect.bottom()),
            );
            p.rect_filled(bar, paint::radius(1.5 * s), pal.accent);
        }
        paint::line(
            p,
            rect.center(),
            Align2::CENTER_CENTER,
            tab.label(),
            w::font_semibold(14.5 * s),
            ink,
            (rect.width() - 12.0 * s).max(1.0),
        );
    }

    // Price-history sparkline chart.
    let geom = paint_market_sparkline(
        p,
        layout.sparkline_card_rect,
        layout.sparkline_plot_rect,
        spec.price_history,
        spec.currency_symbol,
        s,
    );

    // Table header: 物品名称 / 挂单价 / 状态
    if rect_is_valid(layout.table_header_rect) {
        let (name_col, price_col, status_col) = market_row_columns(layout.table_header_rect, s);
        let hdr_font = w::font_semibold(13.0 * s);
        if rect_is_valid(name_col) {
            paint::line(
                p,
                pos2(name_col.left(), name_col.center().y),
                Align2::LEFT_CENTER,
                i18n::t!("ITEM"),
                hdr_font.clone(),
                pal.text_muted,
                name_col.width().max(1.0),
            );
        }
        if rect_is_valid(price_col) {
            paint::line(
                p,
                pos2(price_col.right(), price_col.center().y),
                Align2::RIGHT_CENTER,
                i18n::t!("PRICE"),
                hdr_font.clone(),
                pal.text_muted,
                price_col.width().max(1.0),
            );
        }
        if rect_is_valid(status_col) {
            paint::line(
                p,
                pos2(status_col.right(), status_col.center().y),
                Align2::RIGHT_CENTER,
                i18n::t!("Status"),
                hdr_font,
                pal.text_muted,
                status_col.width().max(1.0),
            );
        }
        p.line_segment(
            [layout.table_header_rect.left_bottom(), layout.table_header_rect.right_bottom()],
            Stroke::new(1.0 * s, pal.border),
        );
    }

    // Listing rows
    for (row_rect, row_spec) in layout.row_rects.iter().zip(spec.rows.iter()) {
        paint_market_listing_row(p, *row_rect, row_spec, s);
    }

    geom
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn store_fixture(owner: model::SteamId, epoch: u64) -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: format!("fixture-{owner}") });
        state.apply(&client::Event::LaunchEpoch { owner, epoch });
        state
    }

    #[test]
    fn w52_wishlist_members_require_current_ready_even_when_cache_was_empty() {
        use WishlistMembership::*;
        use client::{Event, Link, WishlistStatus};
        use std::sync::Arc;

        let mut state = store_fixture(77, 101);
        let offers = WishlistOffers::observe(std::iter::empty(), false, false);
        let status = |s: &client::State| wishlist_members(s, false).0;
        assert_eq!(status(&state), Unavailable);
        assert_eq!(wishlist_empty(status(&state), 0, offers), WishlistEmpty::MembersPending);
        state.apply(&Event::WishlistStatus(WishlistStatus::Initial(Arc::new(()))));
        assert_eq!(status(&state), Loading);
        assert!(matches!(state.wishlist_load(false), Some(client::Command::LoadWishlist { .. })));
        state.apply(&Event::WishlistStatus(WishlistStatus::Loading));
        assert_eq!(status(&state), Loading);
        assert!(state.wishlist_ticket().is_none());

        state.apply(&Event::WishlistStatus(WishlistStatus::Failed(Arc::new(()))));
        assert_eq!(status(&state), Failed);
        assert_eq!(wishlist_empty(status(&state), 0, offers), WishlistEmpty::MembersPending);
        assert!(matches!(state.wishlist_load(true), Some(client::Command::LoadWishlist { .. })));
        state.apply(&Event::Wishlist(Vec::new()));
        assert_eq!(status(&state), Unavailable, "a separate ready receipt is needed");
        state.apply(&Event::WishlistStatus(WishlistStatus::Ready(Arc::new(()))));
        assert_eq!(wishlist_empty(status(&state), 0, offers), WishlistEmpty::EmptyWishlist);

        state.apply(&Event::WishlistStatus(WishlistStatus::Saving));
        assert_eq!(status(&state), Saving);
        assert_eq!(wishlist_empty(status(&state), 0, offers), WishlistEmpty::MembersPending);
        state.apply(&Event::WishlistStatus(WishlistStatus::Unconfirmed(Arc::new(()))));
        assert_eq!(status(&state), Unconfirmed);
        state.apply(&Event::Link(Link::Offline));
        assert_eq!(status(&state), Offline);
        assert_eq!(wishlist_empty(status(&state), 0, offers), WishlistEmpty::MembersPending);
        assert!(state.wishlist_load(true).is_none());
    }

    #[test]
    fn w52_wishlist_late_rows_reconnect_and_account_replace_keep_owner_and_read_gate() {
        use WishlistMembership::*;
        use client::{Event, Link, WishlistStatus};
        use std::sync::Arc;

        let mut state = store_fixture(7, 17);
        state.apply(&Event::WishlistStatus(WishlistStatus::Loading));
        state.apply(&Event::Wishlist(vec![(100, 1)]));
        assert_eq!(wishlist_members(&state, false), (Unavailable, &[(100, 1)][..]));
        assert!(state.wishlist_ticket().is_none());
        let old_ticket = Arc::new(());
        state.apply(&Event::WishlistStatus(WishlistStatus::Ready(old_ticket.clone())));
        assert_eq!(wishlist_members(&state, false), (Ready, &[(100, 1)][..]));
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 2 }));
        assert_eq!(wishlist_members(&state, false), (Reconnecting, &[(100, 1)][..]));
        assert!(state.wishlist_ticket().is_none());
        state.apply(&Event::Link(Link::Online));
        assert_eq!(wishlist_members(&state, false).0, Unavailable, "Online alone must not restore Ready");
        state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture-8".into() });
        state.apply(&Event::LaunchEpoch { owner: 8, epoch: 18 });
        assert_eq!(wishlist_members(&state, false), (Unavailable, &[][..]));
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture-7".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 19 });
        assert_eq!(wishlist_members(&state, false), (Unavailable, &[][..]));
        assert!(state.wishlist_ticket().is_none());
        assert_eq!(wishlist_members(&state, true), (Unavailable, &[][..]));
    }

    #[test]
    fn w52_wishlist_price_partial_missing_and_failure_do_not_claim_exact_no_match() {
        assert_eq!(wishlist_offer_discount(false, None, None, "", 0), None);
        assert_eq!(wishlist_offer_discount(false, Some("  "), None, "", 70), None);
        assert_eq!(wishlist_offer_discount(false, Some("$5"), None, "", 25), Some(25));
        assert_eq!(wishlist_offer_discount(false, None, Some(0), "EUR", 0), Some(0));
        assert_eq!(wishlist_offer_discount(false, None, Some(499), "", 25), None);
        assert_eq!(wishlist_offer_discount(false, None, Some(u64::MAX), "EUR", 25), None);
        assert_eq!(wishlist_offer_discount(true, None, None, "", 0), Some(0));
        assert_eq!(wishlist_offer_discount(true, None, Some(499), "EUR", 0), None);

        let mut rows = vec![None; 61];
        rows[0] = Some(0);
        rows[30] = Some(25);
        rows[60] = Some(50);
        let part = WishlistOffers::observe(rows.iter().copied(), false, false);
        assert_eq!((part.known, part.discounted, part.missing), (3, 2, 58));
        assert!(part.pending);
        assert!(!part.exact());
        let missing = WishlistOffers::observe(rows.iter().copied(), true, false);
        assert!(!missing.exact());
        let failed = WishlistOffers::observe(rows.iter().copied(), true, true);
        assert!(failed.failed);
        assert!(!failed.exact());
        for unfinished in [part, missing, failed] {
            assert_eq!(wishlist_empty(WishlistMembership::Ready, rows.len(), unfinished), WishlistEmpty::OffersPending);
        }
        rows.fill(Some(0));
        let final_batch = WishlistOffers::observe(rows.iter().copied(), true, false);
        assert!(final_batch.exact());
        assert_eq!(final_batch.discounted, 0);
        assert_eq!(wishlist_empty(WishlistMembership::Ready, rows.len(), final_batch), WishlistEmpty::NoMatchingGames);
        assert!(!WishlistOffers::observe(rows.into_iter(), true, true).exact());
    }

    #[test]
    fn w52_offline_store_short_reason_requires_current_cached_login_and_missing_region() {
        use client::{Event, Link};
        let mut state = store_fixture(7, 17);
        assert!(!offline_store_locale_missing(&state, false));
        state.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 0 }));
        assert!(!offline_store_locale_missing(&state, false));
        state.country = " ".into();
        state.apply(&Event::Link(Link::Offline));
        assert!(offline_store_locale_missing(&state, false));
        assert!(!offline_store_locale_missing(&state, true));
        state.wallet = Some((100, 1));
        assert!(!offline_store_locale_missing(&state, false));
        state.wallet = None;
        state.country = "ca".into();
        assert!(!offline_store_locale_missing(&state, false));
        state.apply(&Event::LoggedIn { steam_id: 8, account: "fixture-8".into() });
        assert!(offline_store_locale_missing(&state, false), "old country's proof is not transferable");
        state.country = "fr".into();
        assert!(!offline_store_locale_missing(&state, false), "same current account's country restores normal provider");
        state.phase = client::state::Phase::Connecting;
        state.country.clear();
        assert!(!offline_store_locale_missing(&state, false));
    }

    #[test]
    fn w52_store_status_and_wishlist_summary_wrap_inside_scaled_bounds() {
        let title = i18n::t!("Steam is offline");
        let body = i18n::t!("Connect to Steam to view this page.");
        let summary = format!("61 items · {}: ≥2 · (30 / 61) · {}", i18n::t!("Specials"), i18n::t!("Loading…"));
        for scale in [0.85, 1.0, 1.25, 1.42, 1.5] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(980.0, 720.0));
            let area = Rect::from_min_size(pos2(24.0, 10.0), vec2(380.0, 380.0 * scale));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let readout = paint_store_status(ui.painter(), area, ("•", title, body), [Color32::WHITE; 3], scale);
                    assert!(area.contains_rect(readout), "{scale}: {readout:?}");
                    let line = paint_wishlist_summary(
                        ui.painter(), area.left_top(), &summary, Color32::WHITE, area.width(), scale,
                    );
                    assert!(area.contains_rect(line), "{scale}: {line:?}");
                },
            );
            textures.finish(&mut output);
            for line in [title, body, summary.as_str()] {
                assert!(output.shapes.iter().any(|s| matches!(
                    &s.shape, egui::Shape::Text(text) if text.galley.text() == line
                )), "{scale}: missing {line}");
            }
        }
    }

    fn assert_non_negative_and_inside(label: &str, r: Rect, container: Rect) {
        assert!(r.min.x.is_finite() && r.min.y.is_finite(), "{label} min not finite: {r:?}");
        assert!(r.max.x.is_finite() && r.max.y.is_finite(), "{label} max not finite: {r:?}");
        assert!(r.width() >= 0.0, "{label} negative width: {r:?}");
        assert!(r.height() >= 0.0, "{label} negative height: {r:?}");
        let eps = 0.05;
        assert!(
            r.left() >= container.left() - eps
                && r.top() >= container.top() - eps
                && r.right() <= container.right() + eps
                && r.bottom() <= container.bottom() + eps,
            "{label} escapes container: rect={r:?}, container={container:?}"
        );
    }

    fn assert_pairwise_disjoint(named: &[(&str, Rect)]) {
        let eps = 0.05;
        for i in 0..named.len() {
            for j in (i + 1)..named.len() {
                let (la, a) = named[i];
                let (lb, b) = named[j];
                if a.width() <= 0.0 || a.height() <= 0.0 || b.width() <= 0.0 || b.height() <= 0.0 {
                    continue;
                }
                let inter = a.intersect(b);
                let overlaps = inter.width() > eps && inter.height() > eps;
                assert!(
                    !overlaps,
                    "rects overlap: {la}={a:?} and {lb}={b:?}, intersection={inter:?}"
                );
            }
        }
    }

    // --- Palette & Invariant Tests ---

    #[test]
    fn palette_matches_exact_sp_css_hex_values() {
        assert_eq!(STEAM_STORE_PALETTE.canvas_bg, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(STEAM_STORE_PALETTE.panel_bg, Color32::from_rgb(0x14, 0x1a, 0x21));
        assert_eq!(STEAM_STORE_PALETTE.card_bg, Color32::from_rgb(0x17, 0x1d, 0x25));
        assert_eq!(STEAM_STORE_PALETTE.surface_raised, Color32::from_rgb(0x23, 0x26, 0x2e));
        assert_eq!(STEAM_STORE_PALETTE.border, Color32::from_rgb(0x3d, 0x44, 0x50));
        assert_eq!(STEAM_STORE_PALETTE.focus_fill, Color32::from_rgb(0xff, 0xff, 0xff));
        assert_eq!(STEAM_STORE_PALETTE.focus_ink, Color32::from_rgb(0x0e, 0x14, 0x1b));
        assert_eq!(STEAM_STORE_PALETTE.accent, Color32::from_rgb(0x1a, 0x9f, 0xff));
        assert_eq!(STEAM_STORE_PALETTE.price_green, Color32::from_rgb(0x59, 0xbf, 0x40));
        assert_eq!(STEAM_STORE_PALETTE.discount_bg, Color32::from_rgb(0x5c, 0x7e, 0x10));
    }

    #[test]
    fn w09_discovery_deck_ratings_never_claim_odin_compatibility() {
        use CompatTier::{DeckVerified, Playable, Unknown, Unsupported};
        let tiers = [DeckVerified, Playable, Unsupported, Unknown];
        for (lang, expected) in [
            (i18n::Lang::English, ["Verified", "Playable", "Unsupported", "Unknown"]),
            (i18n::Lang::SimplifiedChinese, ["已通过验证", "可玩", "不支持", "未知"]),
        ] {
            crate::builtin::with_language(lang, || {
                for (tier, rating) in tiers.into_iter().zip(expected) {
                    assert_eq!(tier.label(), format!("Steam Deck: {rating}"));
                }
            });
        }
        assert_eq!(DeckVerified.badge_accent(), SpPalette::PLAY_GREEN);
        assert_eq!(Playable.badge_accent(), SpPalette::AMBER);
        assert_eq!(Unsupported.badge_accent(), STEAM_STORE_PALETTE.text_muted);
        assert_eq!(Unknown.badge_accent(), STEAM_STORE_PALETTE.text_muted);
    }

    #[test]
    fn w09_discovery_paints_playable_as_an_amber_deck_rating() {
        crate::builtin::with_language(i18n::Lang::English, || {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
            let layout = compute_discovery_layout(screen, 1.0);
            let spec = DiscoveryQueueCardSpec {
                queue_index: 1, queue_total: 1, title: "Fixture", tags: &[],
                price_label: "", original_price_label: None, discount_percent: None,
                compat: CompatTier::Playable, focused_action: None, wished: Some(false), next_label: i18n::t!("Next"), advancing: false,
            };
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_discovery_card(ui.painter(), &layout, &spec, 1.0),
            );
            textures.finish(&mut out);
            let text = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Steam Deck: Playable" => Some(t),
                _ => None,
            }).expect("real card must paint the official rating in its own name");
            assert_eq!(text.fallback_color, SpPalette::AMBER);
            assert!(layout.compat_pill.contains_rect(text.visual_bounding_rect()));
        });
    }

    #[test]
    fn paging_ticket_targets_current_destination_rows_only_and_never_all() {
        let view = egui::Id::unique(("visit", 2));
        let ticket = WishlistPageFocus { owner: 19, view, issued_frame: 40, first_app: 31 };
        let row = |app: model::AppId| egui::Id::unique(("bp-wish-row", app));
        assert_eq!(ticket.destination(19, view, 41, false, &[32, 31]), Some(row(31)));
        assert_eq!(ticket.destination(19, view, 41, false, &[32]), Some(row(32)));
        for (owner, dest, frame, moved) in [(20, view, 41, false), (19, egui::Id::NULL, 41, false),
            (19, view, 39, false), (19, view, 40, false), (19, view, 43, false), (19, view, 41, true)] {
            assert_eq!(ticket.destination(owner, dest, frame, moved, &[31]), None);
        }
        assert_eq!(ticket.destination(19, view, 42, false, &[31]), Some(row(31)));
        assert_eq!(ticket.destination(19, view, 41, false, &[]), None);
        let demo = WishlistPageFocus { owner: 0, ..ticket };
        assert_eq!(demo.destination(0, view, 42, false, &[31]), Some(row(31)));
        assert_eq!(demo.destination(19, view, 42, false, &[31]), None);
        let end = WishlistPageFocus { issued_frame: u64::MAX-1, ..ticket };
        assert_eq!(end.destination(19, view, u64::MAX, false, &[31]), Some(row(31)));
        assert_eq!(end.destination(19, view, 0, false, &[31]), None);
    }

    #[test]
    fn uncertain_fees_can_only_retry_the_read_and_region_wins() {
        use MarketFeeGate::*;
        let rules = model::fees::Rules { percent: 0.05, minimum: 1, base: 0, game_default: 0.1 };
        assert_eq!(MarketFeeGate::for_quote(false, true, false, Some(rules), None), ReviewOnly);
        assert_eq!(MarketFeeGate::for_quote(true, true, false, Some(rules), None), Restricted);
        for rate in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
            assert_eq!(MarketFeeGate::for_quote(false, true, false, Some(rules), Some(rate)), Missing { retry: true });
        }
        // A valid item override does not authenticate a malformed wallet quote.
        let invalid = model::fees::Rules { game_default: f64::NAN, ..rules };
        assert_eq!(MarketFeeGate::for_quote(false, true, false, Some(invalid), Some(0.1)), Missing { retry: true });
        assert_eq!(MarketFeeGate::for_quote(false, true, true, Some(invalid), Some(0.1)), Missing { retry: false });
        for (query, flight, retry) in [(true, false, true), (true, true, false), (false, false, false)] {
            let gate = MarketFeeGate::for_quote(false, query, flight, None, None);
            assert_eq!(gate, Missing { retry });
            assert!(gate.reason().is_some());
        }
        assert!(MarketFeeGate::retry_quote(&client::State::default(), 19, 7, "synthetic", None, false, false).is_none());
    }

    #[test]
    fn w35_retry_only_constructs_a_scoped_full_read() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 19, account: "fixture".to_owned() });
        state.apply(&client::Event::Wallet { balance: 0, pending: 0, currency: 23 });
        state.country = "CN".to_owned();
        let retry = |owner, restricted, flight| MarketFeeGate::retry_quote(&state, owner, 7, "fixture", None, restricted, flight);
        assert!(matches!(retry(19, false, false), Some(client::Command::MarketPrice {
            app_id: 7, hash_name, currency: 23, country, full: true, retry_web: true
        }) if hash_name == "fixture" && country == "CN"));
        for (owner, restricted, flight) in [(20,false,false),(19,true,false),(19,false,true)] {
            assert!(retry(owner, restricted, flight).is_none());
        }
    }

    #[test]
    fn read_only_market_badge_invariant() {
        let spec = MarketViewSpec {
            title: "社区市场",
            active_tab: MarketTab::Listings,
            focused_tab: Some(MarketTab::Listings),
            currency_symbol: "¥",
            price_history: &[],
            rows: &[],
        };
        assert_eq!(spec.read_only_badge(), i18n::t!("Read-only · No transactions"));
        assert_eq!(READ_ONLY_MARKET_BADGE, "只读浏览 · 不触发交易");
        assert_eq!(MarketTab::ALL.len(), 3);
        assert_eq!(MarketTab::BuyOrders.label(), i18n::t!("Buy orders"));
        assert_eq!(MarketTab::History.label(), i18n::t!("History"));
        assert_eq!(MarketTab::Listings.label(), i18n::t!("My listings"));
    }

    #[test]
    fn w51_discovery_queue_does_not_invent_progress_or_discount() {
        let mut spec = DiscoveryQueueCardSpec {
            queue_index:0,queue_total:0,title:"Fixture",tags:&[],price_label:"",
            original_price_label:None,discount_percent:None,compat:CompatTier::Unknown,
            focused_action:None,wished: Some(false), next_label: i18n::t!("Next"), advancing: false,
        };
        let label=i18n::t!("Discovery queue");
        assert_eq!(spec.progress_label(),format!("{label} · 0 / 0"));
        spec.queue_total=12;
        assert_eq!(spec.progress_label(),format!("{label} · – / 12"));
        spec.queue_index=13;
        assert_eq!(spec.progress_label(),format!("{label} · – / 12"));
        spec.queue_index=1;
        assert_eq!(spec.progress_label(),format!("{label} · 1 / 12"));
        assert_eq!(discovery_discount(Some(101)),None);
        assert_eq!(discovery_discount(Some(0)),None);
        assert_eq!(discovery_discount(Some(100)),Some(100));
    }

    #[test]
    fn w51_discovery_card_clips_own_fields_and_keeps_current_localized_price_first() {
        let spec = DiscoveryQueueCardSpec {
            queue_index:1,queue_total:6,title:"Synthetic title 超长",tags:&["合成标签","Some tag"],
            price_label:"¥108.00", original_price_label:Some("¥200.00 long comparison"),
            discount_percent:Some(46),compat:CompatTier::Playable,
            focused_action:Some(DiscoveryAction::Next),wished: Some(false), next_label: i18n::t!("Next"), advancing: false,
        };
        for (size,scale) in [(vec2(320.0,240.0),1.5),(vec2(1280.0,720.0),1.42)] {
            let screen=Rect::from_min_size(pos2(0.0,0.0),size);
            let layout=compute_discovery_layout(screen,scale);
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let font=w::font_semibold(14.5*scale);
                assert_eq!(discovery_price_text(ui.painter(),&spec,font.clone(),1.0),"¥108.00");
                assert_eq!(discovery_price_text(ui.painter(),&spec,font,2000.0),"¥108.00  (¥200.00 long comparison)");
                paint_discovery_card(ui.painter(),&layout,&spec,scale);
            });
            textures.finish(&mut out);
            let mut price=false;
            for item in &out.shapes {
                if let egui::Shape::Text(text)=&item.shape {
                    assert!(layout.card.contains_rect(item.clip_rect),"text uses its field clip");
                    if text.fallback_color==STEAM_STORE_PALETTE.price_green {
                        price=true;
                        assert!(layout.price_badge.contains_rect(item.clip_rect));
                    }
                    if text.fallback_color==SpPalette::AMBER {
                        assert!(layout.compat_pill.contains_rect(item.clip_rect));
                    }
                }
            }
            assert!(price,"real current amount is painted");
        }
    }

    #[test]
    fn w52_discovery_discount_needs_a_current_amount_and_yields_its_width() {
        let details = ::store::Details {
            price: Some(::store::Price {
                initial: Some(2600),
                final_: Some(1950),
                discount: 25,
                currency: String::new(),
            }),
            ..Default::default()
        };
        let missing = crate::builtin::localized_details_price(&details);
        assert!(missing.is_none(), "currency-less paid details are not a quote");
        let scale = 1.5;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        for (quote, tight, show_discount) in [
            (missing.as_deref().unwrap_or_default(), false, false),
            ("US$ 19.50", true, false),
            ("US$ 19.50", false, true),
        ] {
            let spec = DiscoveryQueueCardSpec {
                queue_index: 1, queue_total: 2, title: "Fixture", tags: &[],
                price_label: quote, original_price_label: None,
                discount_percent: details.price.as_ref().map(|p| p.discount),
                compat: CompatTier::Unknown, focused_action: None, wished: Some(false), next_label: i18n::t!("Next"), advancing: false,
            };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut layout = compute_discovery_layout(screen, scale);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    if tight {
                        let font = discovery_font(w::font_semibold(14.5 * scale), layout.price_badge);
                        let width = paint::text_width(ui.painter(), quote, font) + 16.0 * scale;
                        assert!(width < layout.price_badge.width());
                        layout.price_badge.max.x = layout.price_badge.left() + width;
                    }
                    paint_discovery_card(ui.painter(), &layout, &spec, scale);
                },
            );
            textures.finish(&mut out);
            let texts = out.shapes.iter().filter_map(|item| match &item.shape {
                egui::Shape::Text(text) => Some(text),
                _ => None,
            });
            assert_eq!(
                texts.clone().any(|text| text.galley.text() == "-25%"),
                show_discount,
                "discount must not stand alone or crowd out the amount",
            );
            let amount = texts.clone().find(|text| text.fallback_color == STEAM_STORE_PALETTE.price_green);
            assert_eq!(amount.is_some(), !quote.is_empty());
            if let Some(amount) = amount {
                assert_eq!(amount.galley.text(), quote);
                assert!(!amount.galley.elided, "keep the complete amount in constrained card geometry");
            }
        }
    }

    #[test]
    fn discovery_queue_actions_never_trigger_purchases() {
        let labels: Vec<&str> = DiscoveryAction::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(
            labels,
            vec![
                i18n::t!("Next"),
                i18n::t!("View store page"),
                i18n::t!("Add to wishlist"),
                i18n::t!("Ignore"),
            ]
        );
        let spec = DiscoveryQueueCardSpec {
            queue_index: 1,
            queue_total: 12,
            title: "Hades II",
            tags: &["动作", "肉鸽"],
            price_label: "¥108.00",
            original_price_label: None,
            discount_percent: None,
            compat: CompatTier::DeckVerified,
            focused_action: Some(DiscoveryAction::Next),
            wished: Some(false), next_label: i18n::t!("Next"), advancing: false,
        };
        assert_eq!(spec.progress_label(), format!("{} · 1 / 12", i18n::t!("Discovery queue")));
        let mut last = DiscoveryQueueCardSpec { next_label: i18n::t!("Finish queue"), wished: None, ..spec };
        assert_eq!(last.action_label(DiscoveryAction::Next), i18n::t!("Finish queue"));
        assert!(!DiscoveryAction::AddToWishlist.enabled(false, last.wished));
        assert_eq!(last.action_label(DiscoveryAction::AddToWishlist), format!("{} · {}", i18n::t!("Wishlist"), i18n::t!("Unavailable")));
        last.next_label = i18n::t!("Saving…");
        last.advancing = true;
        assert_eq!(last.action_label(DiscoveryAction::Next), i18n::t!("Saving…"));
        assert!(!DiscoveryAction::Next.enabled(last.advancing, Some(false)));
        assert!(!DiscoveryAction::Ignore.enabled(last.advancing, Some(true)));
    }

    // --- Sparkline Normalization Tests ---

    #[test]
    fn sparkline_empty_returns_empty_geometry() {
        let plot = Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 100.0));
        let geom = normalize_sparkline_points(&[], plot);
        assert!(geom.points.is_empty());
        assert_eq!(geom.min_price, None);
        assert_eq!(geom.max_price, None);
        assert_eq!(geom.valid_count, 0);
        assert_eq!(geom.ignored_non_finite, 0);
    }

    #[test]
    fn sparkline_single_point_centers_safely() {
        let plot = Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 100.0));
        let data = [MarketPricePoint { price: 42.5 }];
        let geom = normalize_sparkline_points(&data, plot);
        assert_eq!(geom.points.len(), 1);
        assert!(geom.is_constant);
        assert_eq!(geom.min_price, Some(42.5));
        assert_eq!(geom.max_price, Some(42.5));
        assert!((geom.points[0].x - plot.center().x).abs() < 1e-3);
        assert!((geom.points[0].y - plot.center().y).abs() < 1e-3);
    }

    #[test]
    fn sparkline_constant_series_avoids_div_by_zero() {
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 80.0));
        let data = [
            MarketPricePoint { price: 15.0 },
            MarketPricePoint { price: 15.0 },
            MarketPricePoint { price: 15.0 },
            MarketPricePoint { price: 15.0 },
        ];
        let geom = normalize_sparkline_points(&data, plot);
        assert_eq!(geom.points.len(), 4);
        assert!(geom.is_constant);
        assert_eq!(geom.min_price, Some(15.0));
        assert_eq!(geom.max_price, Some(15.0));
        for pt in &geom.points {
            assert!(pt.x.is_finite() && pt.y.is_finite());
            assert!((pt.y - plot.center().y).abs() < 1e-3);
        }
        assert!((geom.points[0].x - plot.left()).abs() < 1e-3);
        assert!((geom.points[3].x - plot.right()).abs() < 1e-3);
    }

    #[test]
    fn sparkline_spike_maps_min_to_bottom_and_max_to_top() {
        let plot = Rect::from_min_size(pos2(20.0, 10.0), vec2(400.0, 100.0));
        let data = [
            MarketPricePoint { price: 10.0 },
            MarketPricePoint { price: 10.0 },
            MarketPricePoint { price: 110.0 },
            MarketPricePoint { price: 60.0 },
            MarketPricePoint { price: 10.0 },
        ];
        let geom = normalize_sparkline_points(&data, plot);
        assert_eq!(geom.points.len(), 5);
        assert!(!geom.is_constant);
        assert_eq!(geom.min_price, Some(10.0));
        assert_eq!(geom.max_price, Some(110.0));
        assert!((geom.points[0].y - plot.bottom()).abs() < 1e-3);
        assert!((geom.points[2].y - plot.top()).abs() < 1e-3);
        assert!((geom.points[3].y - plot.center().y).abs() < 1e-3);
        for pt in &geom.points {
            assert!(pt.x >= plot.left() - 1e-3 && pt.x <= plot.right() + 1e-3);
            assert!(pt.y >= plot.top() - 1e-3 && pt.y <= plot.bottom() + 1e-3);
        }
    }

    #[test]
    fn sparkline_filters_nan_and_infinity_safely() {
        let plot = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let mixed = [
            MarketPricePoint { price: f32::NAN },
            MarketPricePoint { price: 5.0 },
            MarketPricePoint { price: f32::INFINITY },
            MarketPricePoint { price: 25.0 },
            MarketPricePoint { price: f32::NEG_INFINITY },
        ];
        let geom = normalize_sparkline_points(&mixed, plot);
        assert_eq!(geom.valid_count, 2);
        assert_eq!(geom.ignored_non_finite, 3);
        assert_eq!(geom.min_price, Some(5.0));
        assert_eq!(geom.max_price, Some(25.0));
        assert!((geom.points[0].y - plot.bottom()).abs() < 1e-3);
        assert!((geom.points[1].y - plot.top()).abs() < 1e-3);

        let all_nan = [
            MarketPricePoint { price: f32::NAN },
            MarketPricePoint { price: f32::INFINITY },
        ];
        let empty = normalize_sparkline_points(&all_nan, plot);
        assert!(empty.points.is_empty());
        assert_eq!(empty.valid_count, 0);
        assert_eq!(empty.ignored_non_finite, 2);
    }

    // --- Viewport Geometry Tests (Discovery Queue) ---

    fn verify_discovery_viewport(name: &str, viewport: Rect, scale: f32, expect_16_9: bool) {
        let l = compute_discovery_layout(viewport, scale);
        assert_non_negative_and_inside(&format!("{name}.card"), l.card, viewport);
        assert_non_negative_and_inside(&format!("{name}.header_bar"), l.header_bar, l.card);
        assert_non_negative_and_inside(&format!("{name}.progress_pill"), l.progress_pill, l.header_bar);
        assert_non_negative_and_inside(&format!("{name}.hero_art"), l.hero_art, l.card);
        assert_non_negative_and_inside(&format!("{name}.info_panel"), l.info_panel, l.card);
        assert_non_negative_and_inside(&format!("{name}.title_rect"), l.title_rect, l.info_panel);
        assert_non_negative_and_inside(&format!("{name}.tags_rect"), l.tags_rect, l.info_panel);
        assert_non_negative_and_inside(&format!("{name}.meta_row"), l.meta_row, l.info_panel);
        assert_non_negative_and_inside(&format!("{name}.price_badge"), l.price_badge, l.meta_row);
        assert_non_negative_and_inside(&format!("{name}.compat_pill"), l.compat_pill, l.meta_row);
        assert_non_negative_and_inside(&format!("{name}.action_strip"), l.action_strip, l.card);
        for (i, ar) in l.action_rects.iter().enumerate() {
            assert_non_negative_and_inside(&format!("{name}.action[{i}]"), *ar, l.action_strip);
        }

        // Major sibling regions must not overlap.
        assert_pairwise_disjoint(&[
            ("header_bar", l.header_bar),
            ("hero_art", l.hero_art),
            ("info_panel", l.info_panel),
            ("action_strip", l.action_strip),
        ]);
        // Info panel children must not overlap.
        assert_pairwise_disjoint(&[
            ("title_rect", l.title_rect),
            ("tags_rect", l.tags_rect),
            ("meta_row", l.meta_row),
        ]);
        // Meta row children must not overlap.
        assert_pairwise_disjoint(&[
            ("price_badge", l.price_badge),
            ("compat_pill", l.compat_pill),
        ]);
        // Action buttons must not overlap.
        assert_pairwise_disjoint(&[
            ("action[0]", l.action_rects[0]),
            ("action[1]", l.action_rects[1]),
            ("action[2]", l.action_rects[2]),
            ("action[3]", l.action_rects[3]),
        ]);

        if expect_16_9 {
            assert!(l.hero_art.width() > 0.0 && l.hero_art.height() > 0.0);
            let ratio = l.hero_art.width() / l.hero_art.height();
            assert!(
                (ratio - (16.0 / 9.0)).abs() < 0.02,
                "{name}: expected 16:9 hero_art, got ratio={ratio:.4} ({:?})",
                l.hero_art
            );
        }
    }

    #[test]
    fn discovery_layout_geometry_1080p_150_800p_100_and_tiny() {
        // 1080p @ 150% (physical 1920x1080 and logical 1280x720)
        verify_discovery_viewport(
            "1080p@150%_phys",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
            1.5,
            true,
        );
        verify_discovery_viewport(
            "1080p@150%_logical",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)),
            1.5,
            true,
        );
        // 800p @ 100% (Steam Deck / Odin 3 1280x800)
        verify_discovery_viewport(
            "800p@100%",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0)),
            1.0,
            true,
        );
        // Tiny viewports
        verify_discovery_viewport(
            "tiny_320x240",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0)),
            1.0,
            true,
        );
        verify_discovery_viewport(
            "tiny_160x120",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(160.0, 120.0)),
            1.0,
            false,
        );
        // Degenerate zero viewport
        let zero = compute_discovery_layout(Rect::ZERO, 1.0);
        assert_eq!(zero, DiscoveryQueueLayout::ZERO);
    }

    // --- Viewport Geometry Tests (Read-Only Community Market) ---

    fn verify_market_viewport(name: &str, viewport: Rect, scale: f32, rows: usize) {
        let l = compute_market_layout(viewport, scale, rows);
        assert_non_negative_and_inside(&format!("{name}.panel"), l.panel, viewport);
        assert_non_negative_and_inside(&format!("{name}.header_rect"), l.header_rect, l.panel);
        assert_non_negative_and_inside(&format!("{name}.title_rect"), l.title_rect, l.header_rect);
        assert_non_negative_and_inside(
            &format!("{name}.read_only_badge_rect"),
            l.read_only_badge_rect,
            l.header_rect,
        );
        assert_non_negative_and_inside(&format!("{name}.tab_strip_rect"), l.tab_strip_rect, l.panel);
        assert_non_negative_and_inside(&format!("{name}.tab[0]"), l.tab_rects[0], l.tab_strip_rect);
        assert_non_negative_and_inside(&format!("{name}.tab[1]"), l.tab_rects[1], l.tab_strip_rect);
        assert_non_negative_and_inside(&format!("{name}.tab[2]"), l.tab_rects[2], l.tab_strip_rect);
        assert_non_negative_and_inside(
            &format!("{name}.sparkline_card_rect"),
            l.sparkline_card_rect,
            l.panel,
        );
        assert_non_negative_and_inside(
            &format!("{name}.sparkline_plot_rect"),
            l.sparkline_plot_rect,
            l.sparkline_card_rect,
        );
        assert_non_negative_and_inside(
            &format!("{name}.table_header_rect"),
            l.table_header_rect,
            l.panel,
        );
        assert_non_negative_and_inside(
            &format!("{name}.rows_container_rect"),
            l.rows_container_rect,
            l.panel,
        );

        // Major vertical bands must not overlap.
        assert_pairwise_disjoint(&[
            ("header_rect", l.header_rect),
            ("tab_strip_rect", l.tab_strip_rect),
            ("sparkline_card_rect", l.sparkline_card_rect),
            ("table_header_rect", l.table_header_rect),
            ("rows_container_rect", l.rows_container_rect),
        ]);
        // Header title & read-only badge must not overlap.
        assert_pairwise_disjoint(&[
            ("title_rect", l.title_rect),
            ("read_only_badge_rect", l.read_only_badge_rect),
        ]);
        // Tabs must not overlap.
        assert_pairwise_disjoint(&[
            ("tab[0]", l.tab_rects[0]),
            ("tab[1]", l.tab_rects[1]),
            ("tab[2]", l.tab_rects[2]),
        ]);

        // Listing rows must stay inside container and never overlap each other.
        let mut named_rows = Vec::with_capacity(l.row_rects.len());
        for (i, rr) in l.row_rects.iter().enumerate() {
            assert_non_negative_and_inside(&format!("{name}.row[{i}]"), *rr, l.rows_container_rect);
            named_rows.push(("row", *rr));
        }
        assert_pairwise_disjoint(&named_rows);
    }

    #[test]
    fn market_layout_geometry_1080p_150_800p_100_and_tiny() {
        verify_market_viewport(
            "1080p@150%_phys",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
            1.5,
            6,
        );
        verify_market_viewport(
            "1080p@150%_logical",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)),
            1.5,
            5,
        );
        verify_market_viewport(
            "800p@100%",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0)),
            1.0,
            6,
        );
        verify_market_viewport(
            "tiny_320x240",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0)),
            1.0,
            4,
        );
        verify_market_viewport(
            "tiny_160x120",
            Rect::from_min_size(pos2(0.0, 0.0), vec2(160.0, 120.0)),
            1.0,
            3,
        );
        let zero = compute_market_layout(Rect::ZERO, 1.0, 5);
        assert_eq!(zero, MarketLayout::empty());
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
    fn store_extra_wcag_contrast_hit_targets_and_non_finite_scale_guards() {
        let pal = &STEAM_STORE_PALETTE;
        assert!(wcag_contrast(pal.discount_bg, DISCOUNT_BADGE_TEXT) >= 4.5);
        assert!(wcag_contrast(pal.panel_bg, pal.price_green) >= 7.0);
        assert!(wcag_contrast(pal.surface_raised, pal.accent) >= 4.5);
        assert!(wcag_contrast(pal.focus_fill, pal.focus_ink) >= 15.0);
        assert!(wcag_contrast(pal.card_bg, pal.text_primary) >= 14.0);
        assert!(wcag_contrast(pal.card_bg, pal.text_muted) >= 4.5);

        // Standard 800p@100% Discovery action buttons and Market tabs/rows meet >= 44px hit targets.
        let vp_800 = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let disc = compute_discovery_layout(vp_800, 1.0);
        for btn in &disc.action_rects {
            assert!(btn.height() >= 44.0, "discovery action height {} must be >= 44px", btn.height());
        }
        let mkt = compute_market_layout(vp_800, 1.0, 6);
        for tab in &mkt.tab_rects {
            assert!(tab.height() >= 44.0, "market tab height {} must be >= 44px", tab.height());
        }
        for row in &mkt.row_rects {
            assert!(row.height() >= 44.0, "market row height {} must be >= 44px", row.height());
        }

        // Non-finite / non-positive scale sanitizes safely to 1.0.
        assert_eq!(sanitize_scale(f32::NAN), 1.0);
        assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
        assert_eq!(sanitize_scale(-3.0), 1.0);
        assert_eq!(sanitize_scale(0.0), 1.0);
    }
}
