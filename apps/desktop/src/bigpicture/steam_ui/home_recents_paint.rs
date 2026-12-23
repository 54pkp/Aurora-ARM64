// Shared Home recents geometry and no-art/Library-tail paint. No application state, input or assets.

const FEATURED_SEPARATOR_WIDTH_PX: f32 = 2.0;
const FEATURED_SEPARATOR_HEIGHT_RATIO: f32 = 230.0 / 258.0;
// Same-handheld Steam's Home strip uses the mid-size portrait preset, not
// the 172-point upper preset. Other pages and the user's zoom do not change.
const RECENTS_PORTRAIT_WIDTH: f32 = 144.0;
const RECENTS_GUTTER_VW: f32 = 0.024;
const LOWER_TABS_GAP: f32 = 8.0;
const POPULATED_TAB_BOTTOM_PAD: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HomeCarouselCardLayout {
    pub index: usize,
    pub rect: Rect,
    /// `true` strictly for card `0` (`460:215` wide capsule).
    pub is_featured_wide: bool,
    /// `true` strictly for the tail `GoToLibrary` tile (`index == game_count`).
    pub is_go_to_library: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HomeCarouselLayout {
    pub gutter: f32,
    card_gap: f32,
    pub header_rect: Rect,
    pub strip_rect: Rect,
    /// Optional `2px` vertical `.FeaturedSeparator` between card `0` and card `1`.
    pub featured_separator: Option<Rect>,
    /// Reserved `52px * s` `.CarouselGameLabelWrapper` band immediately beneath `strip_rect`.
    pub label_band_rect: Rect,
    /// Total horizontal scrollable width (for `Scroller::clamp`).
    pub content_width: f32,
    /// All game cards (`0..game_count`) plus tail `GoToLibrary` card at index `game_count` (empty when `game_count == 0`).
    pub cards: Vec<HomeCarouselCardLayout>,
}

/// Compute exact SteamOS Home "Recent Games" carousel geometry (`sp.js @ 10435123`):
/// - Card `0`: strictly `460:215` (`featured_w = card_h * (460.0 / 215.0)`).
/// - Cards `1..game_count`: strictly `2:3` (`portrait_w × card_h`).
/// - Tail `GoToLibrary` card (`index == game_count`): strictly `2:3` (`portrait_w × card_h`).
/// - Uniform `12px * s` (`SpMetrics::CAROUSEL_CARD_GAP`) gap between cards.
pub(crate) fn compute_home_carousel_layout(
    viewport: Rect,
    top_y: f32,
    game_count: usize,
    scroll_x: f32,
    scale: f32,
) -> HomeCarouselLayout {
    compute_home_carousel_layout_with_gap(
        viewport, top_y, game_count, scroll_x, scale, SpMetrics::CAROUSEL_CARD_GAP,
    )
}

fn compute_home_carousel_layout_with_gap(
    viewport: Rect,
    top_y: f32,
    game_count: usize,
    scroll_x: f32,
    scale: f32,
    gap_points: f32,
) -> HomeCarouselLayout {
    let s = primitives::sanitize_scale(scale);
    let gap = gap_points * s;
    let safe_vp = if primitives::rect_is_finite(viewport) {
        viewport
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))
    };
    let safe_top = if top_y.is_finite() { top_y } else { safe_vp.top() };
    let safe_scroll = if scroll_x.is_finite() {
        scroll_x.max(0.0)
    } else {
        0.0
    };

    let gutter = (safe_vp.width() * RECENTS_GUTTER_VW)
        .clamp(12.0 * s, (safe_vp.width() * 0.08).max(12.0 * s));
    let avail_w = (safe_vp.width() - 2.0 * gutter).max(1.0);
    let left_edge = safe_vp.left() + gutter;

    let header_h = 28.0 * s;
    let header_gap = 12.0 * s;

    // SteamOS portrait & featured-wide aspect formulas (`sp.js @ 10435123`),
    // scaling down proportionally only on ultra-narrow/ultra-short viewports while
    // preserving the exact `460:215` and `2:3` aspect ratios.
    let base_portrait_w = RECENTS_PORTRAIT_WIDTH * s;
    let max_featured_w = (avail_w * 0.92).max(120.0 * s);
    let max_portrait_by_w =
        max_featured_w / ((1.0 / SpMetrics::CAPSULE_PORTRAIT_ASPECT) * SpMetrics::HOME_FEATURED_ASPECT);
    let max_portrait_by_h =
        ((safe_vp.height() * 0.55).max(120.0 * s)) * SpMetrics::CAPSULE_PORTRAIT_ASPECT;
    let portrait_w = base_portrait_w
        .min(max_portrait_by_w)
        .min(max_portrait_by_h)
        .max(64.0 * s);
    let card_h = portrait_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT;
    let featured_w = card_h * SpMetrics::HOME_FEATURED_ASPECT;

    let label_h = SpMetrics::CAROUSEL_LABEL_HEIGHT * s;
    let min_offset = 12.0 * s + header_h + header_gap;
    // Keep the hero open above the populated strip. Reserve the label and
    // lower tabs at the foot of the first viewport; the active tab's content
    // is the continuation of the same scroll page, not another first-screen
    // row. Anchor to the body height and subtract scrolling only via top_y.
    let tail = label_h + LOWER_TABS_GAP * s + home_tab_bar_height(s) + POPULATED_TAB_BOTTOM_PAD * s;
    let strip_offset = if game_count == 0 {
        min_offset
    } else {
        (safe_vp.height() - card_h - tail).max(min_offset)
    };
    let strip_top = safe_top + strip_offset;
    let header_rect = Rect::from_min_size(
        pos2(left_edge, strip_top - header_gap - header_h), vec2(avail_w, header_h),
    );
    let strip_rect = Rect::from_min_size(pos2(left_edge, strip_top), vec2(avail_w, card_h));
    let label_band_rect = Rect::from_min_size(
        pos2(left_edge, strip_rect.bottom()), vec2(avail_w, label_h),
    );

    if game_count == 0 {
        return HomeCarouselLayout {
            gutter,
            card_gap: gap,
            header_rect,
            strip_rect,
            featured_separator: None,
            label_band_rect,
            content_width: 0.0,
            cards: Vec::new(),
        };
    }

    let total_cards = game_count + 1; // 0..game_count games + GoToLibrary tail card
    let mut cards = Vec::with_capacity(total_cards);
    let mut cursor_x = left_edge - safe_scroll;

    for idx in 0..total_cards {
        let is_featured_wide = idx == 0;
        let is_go_to_library = idx == game_count;
        let w = if is_featured_wide { featured_w } else { portrait_w };
        let rect = Rect::from_min_size(pos2(cursor_x, strip_top), vec2(w, card_h));
        cards.push(HomeCarouselCardLayout {
            index: idx,
            rect,
            is_featured_wide,
            is_go_to_library,
        });
        cursor_x += w + gap;
    }

    let featured_separator = if cards.len() >= 2 {
        let sep_w = (FEATURED_SEPARATOR_WIDTH_PX * s).min(gap);
        let sep_h = (card_h * FEATURED_SEPARATOR_HEIGHT_RATIO).min(card_h);
        let mid_x = (cards[0].rect.right() + cards[1].rect.left()) * 0.5;
        let mid_y = strip_rect.center().y;
        Some(Rect::from_center_size(pos2(mid_x, mid_y), vec2(sep_w, sep_h)))
    } else {
        None
    };

    let content_width = featured_w + (game_count as f32) * (gap + portrait_w);

    HomeCarouselLayout {
        gutter,
        card_gap: gap,
        header_rect,
        strip_rect,
        featured_separator,
        label_band_rect,
        content_width,
        cards,
    }
}

fn home_tab_bar_height(s: f32) -> f32 {
    (44.0 * s).max(paint::MIN_HIT_TARGET_PX)
}

fn paint_vertical_featured_separator(p: &Painter, rect: Rect) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(6);
    mesh.indices.reserve(12);
    let edge = Color32::TRANSPARENT;
    let peak = SpPalette::FEATURED_SEPARATOR;
    let cy = rect.center().y;
    mesh.colored_vertex(pos2(rect.left(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.right(), rect.top()), edge);
    mesh.colored_vertex(pos2(rect.left(), cy), peak);
    mesh.colored_vertex(pos2(rect.right(), cy), peak);
    mesh.colored_vertex(pos2(rect.left(), rect.bottom()), edge);
    mesh.colored_vertex(pos2(rect.right(), rect.bottom()), edge);
    mesh.add_triangle(0, 1, 3);
    mesh.add_triangle(0, 3, 2);
    mesh.add_triangle(2, 3, 5);
    mesh.add_triangle(2, 5, 4);
    p.add(mesh);
}

fn paint_home_capsule_placeholder(p: &Painter, shown: Rect, title: &str, s: f32) {
    let title = title.trim();
    let bounds = shown.shrink(10.0 * s);
    if !bounds.is_positive() {
        return;
    }
    let clip = p.clip_rect().intersect(bounds);
    if !clip.is_positive() {
        return;
    }
    if title.is_empty() {
        // No cover AND no title: use a neutral game glyph, never invent a title.
        p.with_clip_rect(clip).text(clip.center(), Align2::CENTER_CENTER, icons::CONTROLLER,
            w::font((20.0*s).min(clip.width()).min(clip.height())), SpPalette::GREYNEUTRAL_11);
        return;
    }
    paint::line(
        &p.with_clip_rect(clip),
        clip.center(),
        Align2::CENTER_CENTER,
        title,
        w::font_semibold(16.0 * s),
        SpPalette::HIGH_EMPHASIS,
        clip.width(),
    );
}

fn paint_home_library_tail(p: &Painter, shown: Rect, focused: bool, s: f32, label: &str) {
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    // Base fill + `313deg` diagonal `#333333ab -> #555555ab` gradient (`mod 20566`).
    p.rect_filled(shown, cr, SpPalette::GO_TO_LIBRARY_START);
    let mid = w::mix(SpPalette::GO_TO_LIBRARY_START, SpPalette::GO_TO_LIBRARY_END, 0.5);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(shown.left_top(), SpPalette::GO_TO_LIBRARY_END);
    mesh.colored_vertex(shown.right_top(), mid);
    mesh.colored_vertex(shown.right_bottom(), SpPalette::GO_TO_LIBRARY_START);
    mesh.colored_vertex(shown.left_bottom(), mid);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.with_clip_rect(shown.intersect(p.clip_rect())).add(mesh);

    let border_col = if focused {
        SpPalette::HIGH_EMPHASIS.gamma_multiply(0.35)
    } else {
        SpPalette::GREYNEUTRAL_8.gamma_multiply(0.7)
    };
    p.rect_stroke(shown, cr, Stroke::new(1.0, border_col), StrokeKind::Inside);

    let fg = if focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::FIELD_LABEL
    };
    p.text(
        pos2(shown.center().x, shown.center().y - 24.0 * s),
        Align2::CENTER_CENTER,
        icons::BOOKS,
        w::font(28.0 * s),
        fg,
    );
    let pad = 14.0 * s;
    let max_w = (shown.width() - pad * 2.0).max(1.0);
    let galley = {
        let mut job =
            egui::text::LayoutJob::simple(label.to_string(), w::font_semibold(14.0 * s), fg, max_w);
        job.wrap.max_rows = 3;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    };
    let text_pos = Align2::CENTER_TOP
        .anchor_size(pos2(shown.center().x, shown.center().y + 8.0 * s), galley.size())
        .min;
    p.with_clip_rect(shown.intersect(p.clip_rect())).galley(text_pos, galley, fg);
}
