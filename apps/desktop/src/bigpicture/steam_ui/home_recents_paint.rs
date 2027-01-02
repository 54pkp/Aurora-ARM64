// Shared Home recents geometry and no-art/Library-tail paint. No application state, input or assets.

const FEATURED_SEPARATOR_WIDTH_PX: f32 = 2.0;
const FEATURED_SEPARATOR_HEIGHT_RATIO: f32 = 230.0 / 258.0;
// Same-handheld Steam's Home strip uses the mid-size portrait preset, not
// the 172-point upper preset. Other pages and the user's zoom do not change.
const RECENTS_PORTRAIT_WIDTH: f32 = 144.0;
const RECENTS_GUTTER_VW: f32 = 0.024;
const LOWER_TABS_GAP: f32 = 8.0;
const POPULATED_TAB_BOTTOM_PAD: f32 = 24.0;
// Official SteamOS 1080p Home viewport reference (`home.topbar.default.layout.json`,
// 1353.5 × 761.5 CSS @ DPR 1.42).
const HOME_REF_CSS_W: f32 = 1353.5;
const HOME_REF_CSS_H: f32 = 761.5;

/// Single-DPR (`1.42×` at 1080p) Home CSS unit locked when standard text scale
/// (`ui_text_scale_pct == 100`) is active, preventing `user_scale` double-scaling
/// while preserving user accessibility scaling when `ui_text_scale_pct > 100`.
pub(crate) fn home_calibrated_css_unit(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    ui_text_scale_pct: u8,
) -> Option<f32> {
    if ui_text_scale_pct != 100
        || !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(view)
        || !scale.is_finite()
        || scale <= 0.0
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return None;
    }
    let width = view.width().min(screen.width());
    let height = screen.height();
    if width < 640.0 / pixels_per_point || height < 360.0 / pixels_per_point {
        return None;
    }
    let css = (width / HOME_REF_CSS_W).min(height / HOME_REF_CSS_H);
    (css.is_finite() && css > 0.0).then_some(css)
}

/// Official SteamOS Home calibrated carousel layout (`home.topbar.default.layout.json`):
/// - Featured card 0: `[26.5, 406.0, 480.5, 224.5]` CSS (`682 × 319px` @ 1080p, `y=576..895`)
/// - Portrait cards 1..: `146.0 × 219.5` CSS (`207 × 312px` @ 1080p, `y=580..892`),
///   `4.5` CSS gap after featured, `10.5` CSS gap between portraits (`156.5` CSS = `222px` pitch).
pub(crate) fn compute_home_carousel_layout_calibrated(
    screen: Rect,
    viewport: Rect,
    top_y: f32,
    game_count: usize,
    scroll_x: f32,
    css: f32,
) -> HomeCarouselLayout {
    if !primitives::rect_is_finite(screen)
        || !primitives::rect_is_finite(viewport)
        || !top_y.is_finite()
        || !css.is_finite()
        || css <= 0.0
    {
        return compute_home_carousel_layout(viewport, top_y, game_count, scroll_x, 1.0);
    }
    let safe_scroll = if scroll_x.is_finite() { scroll_x.max(0.0) } else { 0.0 };
    let scroll_y = viewport.top() - top_y;
    let gutter = 26.5 * css;
    let left_edge = viewport.left() + gutter;
    let avail_w = (viewport.width() - 2.0 * gutter).max(1.0);

    let featured_w = 480.5 * css;
    let featured_h = 224.5 * css;
    let portrait_w = 146.0 * css;
    let portrait_h = 219.5 * css;
    let first_gap = 4.5 * css;
    let portrait_gap = 10.5 * css;

    let min_top = top_y + 12.0 * css;
    let strip_top = (screen.top() + 406.0 * css - scroll_y).max(min_top);
    let portrait_top = strip_top + 2.5 * css;
    let header_h = 24.0 * css;
    let header_gap = 10.0 * css;
    let header_rect = Rect::from_min_size(
        pos2(left_edge, strip_top - header_gap - header_h),
        vec2(avail_w, header_h),
    );
    let strip_rect = Rect::from_min_size(pos2(left_edge, strip_top), vec2(avail_w, featured_h));
    // Reserve `45.5` CSS px beneath featured card (`630.5..676.0`) so lower tabs
    // (`+8.0` CSS) land at `684.0..706.0` CSS (`y=971..1003px` @ 1080p).
    let label_band_rect = Rect::from_min_size(
        pos2(left_edge, strip_rect.bottom()),
        vec2(avail_w, 45.5 * css),
    );

    if game_count == 0 {
        return HomeCarouselLayout {
            gutter,
            card_gap: portrait_gap,
            header_rect,
            strip_rect,
            featured_separator: None,
            label_band_rect,
            content_width: 0.0,
            cards: Vec::new(),
        };
    }

    let total_cards = game_count + 1;
    let mut cards = Vec::with_capacity(total_cards);
    let mut cursor_x = left_edge - safe_scroll;
    for idx in 0..total_cards {
        let is_featured_wide = idx == 0;
        let is_go_to_library = idx == game_count;
        let (w, h, y) = if is_featured_wide {
            (featured_w, featured_h, strip_top)
        } else {
            (portrait_w, portrait_h, portrait_top)
        };
        cards.push(HomeCarouselCardLayout {
            index: idx,
            rect: Rect::from_min_size(pos2(cursor_x, y), vec2(w, h)),
            is_featured_wide,
            is_go_to_library,
        });
        cursor_x += w + if is_featured_wide { first_gap } else { portrait_gap };
    }

    let featured_separator = None;
    let content_width =
        featured_w + first_gap + (game_count as f32) * portrait_w + (game_count.saturating_sub(1) as f32) * portrait_gap;

    HomeCarouselLayout {
        gutter,
        card_gap: portrait_gap,
        header_rect,
        strip_rect,
        featured_separator,
        label_band_rect,
        content_width,
        cards,
    }
}

/// Shared SteamOS Home calibrated subtitle layout (`home.topbar.default.layout.json`
/// node 26: `12px/700`, `line-height: 14px`, `letter-spacing: 0.5px`).
pub(crate) fn home_calibrated_subtitle_job(
    text: String,
    max_width: f32,
    css: f32,
    color: Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple_format(
        text,
        egui::text::TextFormat {
            font_id: w::font_bold(12.0 * css),
            line_height: Some(14.0 * css),
            extra_letter_spacing: 0.5 * css,
            color,
            ..Default::default()
        },
    );
    job.wrap.max_width = max_width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('\u{2026}');
    job
}

/// Shared tracked single-line galley helper using `Color32::PLACEHOLDER` so callers
/// supply the final ink via `Painter::galley(..., ink)` while preserving exact
/// SteamOS CSS `letter-spacing: 0.5px` (`home.topbar.default` & `home.tab.*.default`).
pub(crate) fn home_tracked_no_wrap(
    p: &Painter,
    text: String,
    font: egui::FontId,
    letter_spacing: f32,
    line_height: Option<f32>,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_format(
        text,
        egui::text::TextFormat {
            font_id: font,
            line_height,
            extra_letter_spacing: letter_spacing,
            color: Color32::PLACEHOLDER,
            ..Default::default()
        },
    );
    job.wrap.max_width = f32::INFINITY;
    p.layout_job(job)
}

/// Shared SteamOS first-screen focused caption painter (`home.topbar.default.layout.json`
/// nodes 24–26: title `18px/800` at `y=636.5`, play mark `10×10` `#59BF40` at `y=657.5`,
/// playtime `12px/700` `white 50%` at `x=45, y=657`).
pub(crate) fn paint_home_captured_caption_shared(
    p: &Painter,
    card_origin_x: f32,
    card_bottom_y: f32,
    max_width: f32,
    css: f32,
    title: &str,
    playtime_subtitle: Option<&str>,
    alpha: f32,
) {
    if !css.is_finite()
        || css <= 0.0
        || !alpha.is_finite()
        || alpha <= 0.01
        || !card_origin_x.is_finite()
        || !card_bottom_y.is_finite()
        || !max_width.is_finite()
        || max_width <= 1.0
    {
        return;
    }
    let title_x = card_origin_x + 3.0 * css;
    let title_y = card_bottom_y + 6.0 * css;
    let meta_y = card_bottom_y + 26.5 * css;
    let subtitle = playtime_subtitle.filter(|s| !s.is_empty());
    let bounds = p.clip_rect();
    let clip = bounds.intersect(Rect::from_min_max(
        pos2(title_x, bounds.top()),
        pos2(title_x + max_width, bounds.bottom()),
    ));
    if !clip.is_positive() {
        return;
    }

    // The status row retains its own paint space even when a long title
    // contains an oversized fallback glyph. Clipping during a slide never
    // changes either line's layout width or position.
    let title_clip = if subtitle.is_some() {
        Rect::from_min_max(clip.min, pos2(clip.right(), clip.bottom().min(meta_y)))
    } else {
        clip
    };
    if title_clip.is_positive() {
        paint::line(
            &p.with_clip_rect(title_clip),
            pos2(title_x, title_y),
            Align2::LEFT_TOP,
            title,
            w::font_bold(18.0 * css),
            SpPalette::HIGH_EMPHASIS.gamma_multiply(alpha),
            max_width,
        );
    }
    if let Some(sub) = subtitle {
        let meta_clip =
            Rect::from_min_max(pos2(clip.left(), clip.top().max(meta_y)), clip.max);
        if !meta_clip.is_positive() {
            return;
        }
        let meta = p.with_clip_rect(meta_clip);
        home_scene_paint::paint_home_play_triangle(
            &meta,
            pos2(title_x, card_bottom_y + 32.0 * css),
            css,
            SpPalette::PLAY_GREEN.gamma_multiply(alpha),
        );
        let text_x = title_x + 15.5 * css;
        let text_w = max_width - 15.5 * css;
        if text_w > 1.0 {
            let text_clip = Rect::from_min_max(
                pos2(meta_clip.left().max(text_x), meta_clip.top()),
                meta_clip.max,
            );
            if text_clip.is_positive() {
                let ink = SpPalette::LABEL_SUBTEXT.gamma_multiply(alpha);
                let galley =
                    meta.layout_job(home_calibrated_subtitle_job(sub.to_owned(), text_w, css, ink));
                meta.with_clip_rect(text_clip).galley(pos2(text_x, meta_y), galley, ink);
            }
        }
    }
}

/// Shared SteamOS first-screen lower 3-tab legend (`home.topbar.default.layout.json`
/// nodes 64–70: `新情报速递` + blue unread dot `10×10`, `好友` + green `22px` online pill, `推荐`,
/// `12px/700`, `letter-spacing: 0.5px`).
pub(crate) fn paint_home_lower_tabs_legend_shared(
    p: &Painter,
    center_x: f32,
    center_y: f32,
    css: f32,
    labels: [&str; 3],
    unread_news: bool,
    online_friends: Option<usize>,
) {
    if !css.is_finite() || css <= 0.0 {
        return;
    }
    let label_font = w::font_bold(12.0 * css);
    let count_font = w::font_bold(12.0 * css);
    let tracking = 0.5 * css;
    let addon_gap = 8.0 * css;
    let tab_gap = 26.0 * css;
    let dot_d = 10.0 * css;
    let badge_h = 22.0 * css;
    let badge_pad = 5.5 * css;
    let badge_icon = 16.0 * css;
    let badge_icon_gap = 2.5 * css;

    let label_galleys: [_; 3] =
        labels.map(|l| home_tracked_no_wrap(p, l.to_owned(), label_font.clone(), tracking, None));
    let count_galley = online_friends
        .filter(|&n| n > 0)
        .map(|n| home_tracked_no_wrap(p, n.to_string(), count_font.clone(), tracking, Some(10.0 * css)));
    let badge_w = count_galley
        .as_ref()
        .map_or(0.0, |g| 2.0 * badge_pad + badge_icon + badge_icon_gap + g.size().x);

    let widths = [
        label_galleys[0].size().x + if unread_news { addon_gap + dot_d } else { 0.0 },
        label_galleys[1].size().x + if badge_w > 0.0 { addon_gap + badge_w } else { 0.0 },
        label_galleys[2].size().x,
    ];
    let total_w = widths[0] + widths[1] + widths[2] + 2.0 * tab_gap;
    let mut x = center_x - total_w * 0.5;
    let text_ink = Color32::from_rgb(169, 171, 174);

    for (idx, galley) in label_galleys.into_iter().enumerate() {
        let lw = galley.size().x;
        let pos = Align2::LEFT_CENTER.anchor_size(pos2(x, center_y), galley.size()).min;
        p.galley(pos, galley, text_ink);
        let mut right = x + lw;
        if idx == 0 && unread_news {
            right += addon_gap;
            p.circle_filled(pos2(right + dot_d * 0.5, center_y), dot_d * 0.5, Color32::from_rgb(22, 124, 198));
        } else if idx == 1 && let Some(count) = count_galley.as_ref() {
            right += addon_gap;
            let badge = Rect::from_min_size(pos2(right, center_y - badge_h * 0.5), vec2(badge_w, badge_h));
            p.rect_filled(badge, primitives::corner_radius(badge_h * 0.5), Color32::from_rgb(29, 86, 50));
            let icon_center = pos2(badge.left() + badge_pad + 0.5 * badge_icon, center_y);
            home_scene_paint::paint_home_friend_silhouettes(
                p,
                Rect::from_center_size(icon_center, vec2(badge_icon, badge_icon)),
                Color32::from_rgb(169, 171, 174),
            );
            let count_x = badge.left() + badge_pad + badge_icon + badge_icon_gap;
            let count_pos = Align2::LEFT_CENTER.anchor_size(pos2(count_x, center_y), count.size()).min;
            p.galley(count_pos, count.clone(), Color32::from_rgb(187, 190, 193));
        }
        x += widths[idx] + tab_gap;
    }
}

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
    // Keep the normal minimum only when it fits the actual reveal viewport.
    // An oversized card can never pass Home's settled, fully visible confirm
    // check, even at the end of both scrollers. Cap the shared height so both
    // the wide leading card and portraits (including the Library tail) fit.
    let reveal_h = safe_vp.height().min(avail_w / SpMetrics::HOME_FEATURED_ASPECT);
    let portrait_w = base_portrait_w
        .min(max_portrait_by_w)
        .min(max_portrait_by_h)
        .max(64.0 * s)
        .min(reveal_h * SpMetrics::CAPSULE_PORTRAIT_ASPECT);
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
    // The viewport only scissors the card. Keep title elision and glyph size
    // relative to the full card so a scroll edge cannot reflow or shift them.
    let p = p.with_clip_rect(clip);
    if title.is_empty() {
        // No cover AND no title: use a neutral game glyph, never invent a title.
        p.text(
            bounds.center(),
            Align2::CENTER_CENTER,
            icons::CONTROLLER,
            w::font((20.0 * s).min(bounds.width()).min(bounds.height())),
            SpPalette::GREYNEUTRAL_11,
        );
        return;
    }
    primitives::paint_missing_home_capsule_title(
        &p, bounds, title, w::font_semibold(16.0 * s), SpPalette::HIGH_EMPHASIS,
    );
}

fn paint_home_library_tail(p: &Painter, shown: Rect, focused: bool, s: f32, label: &str) {
    let visible = shown.intersect(p.clip_rect());
    if !primitives::rect_is_finite(shown) || !visible.is_positive() {
        return;
    }
    let p = p.with_clip_rect(visible);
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
    p.add(mesh);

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
    let label_top = shown.center().y + 8.0 * s;
    let text_bounds = Rect::from_min_max(
        pos2(shown.left() + 14.0 * s, label_top),
        pos2(shown.right() - 14.0 * s, shown.bottom() - 4.0 * s),
    );
    if !text_bounds.is_positive() || label.is_empty() {
        return;
    }
    let text_clip = visible.intersect(text_bounds);
    if !text_clip.is_positive() {
        return;
    }

    // At the compact portrait minimum, three translated lines do not
    // always fit under the fixed Library icon. Elide the lowest line that
    // fits the full card; the scrolling viewport only scissors the result.
    let mut job = egui::text::LayoutJob::simple(
        label.to_owned(),
        w::font_semibold(14.0 * s),
        fg,
        text_bounds.width(),
    );
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    for max_rows in (1..=3).rev() {
        job.wrap.max_rows = max_rows;
        let galley = p.layout_job(job.clone());
        if galley.size().y <= text_bounds.height() {
            let text_pos = Align2::CENTER_TOP
                .anchor_size(text_bounds.center_top(), galley.size())
                .min;
            p.with_clip_rect(text_clip).galley(text_pos, galley, fg);
            break;
        }
    }
}

// A previously presented game anchors only scroll geometry, never permission to open.
// Coordinates are relative to the clipped rail rather than to a particular cover texture.
#[derive(Clone, Copy)]
struct RecentRailAnchor {
    owner: Option<(SteamId, u64)>,
    app: AppId,
    focus: egui::Id,
    visit: u64,
    covered: bool,
    head: AppId,
    rank: usize,
    left: f32,
    width: f32,
    view: f32,
}

impl RecentRailAnchor {
    fn returning(self, visit: u64) -> bool {
        self.visit != visit || self.covered
    }

    fn fully_visible(self) -> bool {
        self.view.is_finite() && self.width.is_finite() && self.width > 0.0
            && self.left.is_finite() && self.left >= -0.005
            && self.left + self.width <= self.view + 0.005
    }

    fn restore(self, next: Self, pos: f32, max: f32) -> Option<f32> {
        if self.app == 0 || self.app != next.app || self.focus != next.focus
            || self.owner != next.owner || !self.fully_visible()
            || !next.left.is_finite() || !next.width.is_finite() || next.width <= 0.0
            || !next.view.is_finite() || next.view <= 0.0 || !pos.is_finite() || !max.is_finite()
        {
            return None;
        }
        // A cover upgrade and a reorder between already-visible portraits do not move the view.
        // A changed leading card or scale does: keep the same fractional leading margin of
        // the focused game. Also rescue a card that moved outside the view at unchanged count.
        if !self.returning(next.visit) && self.head == next.head
            && (self.width - next.width).abs() <= 0.005 && (self.view - next.view).abs() <= 0.005
            && (self.rank == next.rank || next.fully_visible())
        {
            return None;
        }
        let room = self.view - self.width;
        let fraction = if room > 0.005 { (self.left / room).clamp(0.0, 1.0) } else { 0.0 };
        let wanted = fraction * (next.view - next.width).max(0.0);
        let target = (pos + next.left - wanted).clamp(0.0, max.max(0.0));
        ((target - pos).abs() > 0.005).then_some(target)
    }
}

#[cfg(test)]
mod home_recents_paint_tests {
    use super::*;

    #[test]
    fn w52_recent_viewport_preserves_position_only_for_the_same_selected_game() {
        let old = RecentRailAnchor {
            owner: Some((7, 3)), app: 42, focus: egui::Id::new(42), visit: 10, covered: false,
            head: 42, rank: 0, left: 0.0, width: 460.0, view: 800.0,
        };
        let portrait = RecentRailAnchor { head: 99, rank: 1, left: 472.0, width: 146.0, ..old };
        assert_eq!(old.restore(portrait, 0.0, 1300.0), Some(472.0));
        let center = RecentRailAnchor { rank: 2, left: 300.0, width: 200.0, ..portrait };
        let enlarged = RecentRailAnchor { left: 700.0, width: 300.0, view: 900.0, ..center };
        assert_eq!(center.restore(enlarged, 100.0, 1350.0), Some(500.0));
        let gone_right = RecentRailAnchor { rank: 9, left: 950.0, ..center };
        assert_eq!(center.restore(gone_right, 100.0, 1350.0), Some(750.0));
        assert_eq!(center.restore(gone_right, 100.0, 640.0), Some(640.0));
        assert_eq!(center.restore(RecentRailAnchor { rank: 3, left: 502.0, ..center }, 100.0, 1350.0),
            None, "already-visible portraits with the same head need no viewport jump");
        assert_eq!(center.restore(center, 100.0, 1350.0), None, "art or status refresh is not geometry");
        assert_eq!(center.restore(RecentRailAnchor { app: 99, ..gone_right }, 100.0, 1350.0), None);
        assert_eq!(center.restore(RecentRailAnchor { owner: Some((7, 4)), ..gone_right }, 100.0, 1350.0), None);
        assert_eq!(RecentRailAnchor { left: -40.0, ..center }.restore(gone_right, 100.0, 1350.0),
            None, "do not undo a deliberately clipped manual position");
    }

    #[test]
    fn w52_recent_return_preserves_origin_only_for_the_original_shortcut() {
        let key = egui::Id::new(("shortcut", 0x8000_002au32));
        let saved = RecentRailAnchor {
            owner: Some((7, 3)), app: 0x8000_002a, focus: key, visit: 10, covered: false,
            head: 99, rank: 2, left: 260.0, width: 180.0, view: 700.0,
        };
        let current = RecentRailAnchor { left: 640.0, ..saved };
        assert_eq!(saved.restore(current, 0.0, 1300.0), None, "ordinary same-rank draw");
        assert_eq!(saved.restore(RecentRailAnchor { visit: 12, ..current }, 0.0, 1300.0),
            Some(380.0), "the child page can reset the scroller without changing the order");
        let drawer = RecentRailAnchor { covered: true, ..saved };
        let visible_reorder = RecentRailAnchor { rank: 3, left: 440.0, ..saved };
        assert_eq!(drawer.restore(visible_reorder, 0.0, 1300.0), Some(180.0));
        assert_eq!(drawer.restore(saved, 100.0, 1300.0), None, "unchanged return does not move");
        assert_eq!(drawer.restore(RecentRailAnchor { focus: egui::Id::new("replacement"), ..current },
            0.0, 1300.0), None);
        assert_eq!(drawer.restore(RecentRailAnchor { app: 42, ..current }, 0.0, 1300.0), None);
    }

    #[test]
    fn home_missing_cover_fallback_keeps_its_layout_across_a_scroll_edge() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0));
        let partial = Rect::from_min_max(pos2(90.0, 0.0), screen.max);
        let long_title = "An intentionally long game title";
        // Scroll clips the laid-out ink; only card dimensions may change the row count.
        for (title, height, expected_rows) in [
            (long_title, 180.0, 2),
            ("", 180.0, 1),
            ("Go", 180.0, 1),
            (long_title, 43.0, 1),
        ] {
            let card = Rect::from_min_size(pos2(40.0, 20.0), vec2(120.0, height));
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let painter = ui.painter().with_clip_rect(screen);
                    paint_home_capsule_placeholder(&painter, card, title, 1.0);
                    paint_home_capsule_placeholder(&painter.with_clip_rect(partial), card, title, 1.0);
                },
            );
            textures.finish(&mut frame);
            let text: Vec<_> = frame.shapes.iter().filter_map(|clipped| {
                if let egui::Shape::Text(text) = &clipped.shape {
                    Some((clipped.clip_rect, text))
                } else {
                    None
                }
            }).collect();
            assert_eq!(text.len(), 2);
            let (full_clip, full) = text[0];
            let (partial_clip, clipped) = text[1];
            assert_eq!(full_clip, card.shrink(10.0));
            assert_eq!(partial_clip, full_clip.intersect(partial));
            assert_ne!(partial_clip, full_clip);
            assert_eq!(full.pos, clipped.pos);
            assert_eq!(full.galley.size(), clipped.galley.size());
            assert_eq!(full.galley.job.text, clipped.galley.job.text);
            let expected_text = if title.is_empty() { icons::CONTROLLER } else { title };
            assert_eq!(full.galley.job.text, expected_text);
            for shape in [full, clipped] {
                assert_eq!(
                    shape.galley.rows.len(), expected_rows,
                    "fallback for {title:?} in a {height}pt-tall card",
                );
                assert!(shape.galley.rows.iter().all(|row| !row.glyphs.is_empty()));
                let ink_box = shape.galley.rect.translate(shape.pos.to_vec2());
                assert!(full_clip.expand(0.001).contains_rect(ink_box));
            }
        }
    }

    #[test]
    fn home_compact_library_tail_elides_before_the_card_edge_without_scroll_reflow() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(460.0, 300.0));
        let card = Rect::from_min_size(pos2(100.0, 58.0), vec2(96.0, 144.0));
        let partial = Rect::from_min_max(pos2(142.0, 0.0), screen.max);
        let label = "View all of these games in your Steam Library";
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let p = ui.painter().with_clip_rect(screen);
                paint_home_library_tail(&p, card, true, 1.5, label);
                paint_home_library_tail(&p.with_clip_rect(partial), card, true, 1.5, label);
            },
        );
        textures.finish(&mut frame);
        let labels: Vec<_> = frame.shapes.iter().filter_map(|shape| {
            match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == label => Some((shape.clip_rect, t)),
                _ => None,
            }
        }).collect();
        assert_eq!(labels.len(), 2);
        let (full_clip, full) = labels[0];
        let (partial_clip, clipped) = labels[1];
        assert_eq!(partial_clip, full_clip.intersect(partial));
        assert_ne!(partial_clip, full_clip);
        assert_eq!(full.pos, clipped.pos);
        assert_eq!(full.galley.size(), clipped.galley.size());
        assert!((1..3).contains(&full.galley.rows.len()));
        assert!(full.pos.y + full.galley.size().y <= card.bottom() - 6.0);
        assert!(card.contains_rect(full_clip));
    }

    #[test]
    fn home_sliding_long_title_and_play_status_stay_in_their_own_rows() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(460.0, 300.0));
        let partial = Rect::from_min_max(pos2(105.0, 0.0), screen.max);
        let title = "An intentionally long mixed-script title 長いゲームのタイトル";
        let status = "Ready to play";
        let mut frame = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                let p = ui.painter().with_clip_rect(screen);
                for p in [&p, &p.with_clip_rect(partial)] {
                    paint_home_captured_caption_shared(
                        p, 90.0, 128.0, 122.0, 1.0, title, Some(status), 0.45,
                    );
                }
            },
        );
        textures.finish(&mut frame);
        let texts: Vec<_> = frame.shapes.iter().filter_map(|shape| {
            match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == title || t.galley.job.text == status =>
                    Some((shape.clip_rect, t)),
                _ => None,
            }
        }).collect();
        assert_eq!(texts.len(), 4);
        for i in 0..2 {
            let (before, a) = texts[i];
            let (after, b) = texts[i + 2];
            assert_eq!(a.galley.job.text, b.galley.job.text);
            assert_eq!(a.pos, b.pos);
            assert_eq!(a.galley.size(), b.galley.size());
            assert_eq!(a.galley.rows.len(), 1);
            assert_eq!(after, before.intersect(partial));
        }
        assert_eq!(texts[0].0.bottom(), 154.5);
        assert_eq!(texts[1].0.top(), 154.5);
        assert_eq!(texts[0].1.galley.job.text, title);
        assert_eq!(texts[1].1.galley.job.text, status);
    }

    #[test]
    fn w91_home_shared_caption_and_tab_legend_enforce_steamos_tracking_and_bounds() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(screen);
            paint_home_captured_caption_shared(
                &p,
                26.5,
                630.5,
                480.5,
                1.0,
                "VVVVVV",
                Some("60 min past 2 weeks"),
                1.0,
            );
            paint_home_lower_tabs_legend_shared(
                &p,
                screen.center().x,
                695.5,
                1.0,
                ["What's New", "Friends", "Recommended"],
                true,
                Some(36),
            );
        });
        textures.finish(&mut frame);
        let mut has_subtitle_tracking = false;
        let mut has_tab_tracking = false;
        let mut has_blue_dot = false;
        let mut has_green_pill = false;
        for clipped in &frame.shapes {
            match &clipped.shape {
                egui::Shape::Text(t) if t.galley.job.text == "60 min past 2 weeks" => {
                    let fmt = &t.galley.job.sections[0].format;
                    assert!((fmt.extra_letter_spacing - 0.5).abs() < 0.001);
                    assert_eq!(fmt.line_height, Some(14.0));
                    has_subtitle_tracking = true;
                }
                egui::Shape::Text(t) if t.galley.job.text == "Friends" => {
                    let fmt = &t.galley.job.sections[0].format;
                    assert!((fmt.extra_letter_spacing - 0.5).abs() < 0.001);
                    has_tab_tracking = true;
                }
                egui::Shape::Circle(c) if c.fill == Color32::from_rgb(22, 124, 198) => {
                    assert!((c.radius - 5.0).abs() < 0.01);
                    has_blue_dot = true;
                }
                egui::Shape::Rect(r) if r.fill == Color32::from_rgb(29, 86, 50) => {
                    assert!((r.rect.height() - 22.0).abs() < 0.01);
                    has_green_pill = true;
                }
                _ => {}
            }
        }
        assert!(has_subtitle_tracking && has_tab_tracking && has_blue_dot && has_green_pill);
    }

    #[test]
    fn w53_m55z_home_end_reversal_keeps_painted_cover_and_caption_separate() {
        use egui::load::{
            LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicU8, Ordering},
        };

        const LAST: usize = 4;
        const PREVIOUS: usize = 3;
        const TARGET: &str = "https://fixture.invalid/m55z/last.jpg";
        const NEIGHBOUR: &str = "https://fixture.invalid/m55z/neighbour.jpg";
        const TITLE: &str = "The last game has a long but independent caption";
        const STATUS: &str = "Played recently";
        struct Covers {
            stage: AtomicU8,
            low: SizedTexture,
            high: SizedTexture,
            other: SizedTexture,
        }
        impl TextureLoader for Covers {
            fn id(&self) -> &str {
                "m55z-recents-end-reversal-fixture"
            }
            fn load(
                &self,
                _: &egui::Context,
                uri: &str,
                _: egui::TextureOptions,
                _: SizeHint,
            ) -> TextureLoadResult {
                let (source, ..) = w::parse_sized(uri).ok_or(LoadError::NotSupported)?;
                let texture = match (source, self.stage.load(Ordering::Relaxed)) {
                    (NEIGHBOUR, _) => self.other,
                    (TARGET, 0) => self.low,
                    (TARGET, 1) => return Ok(TexturePoll::Pending { size: None }),
                    (TARGET, _) => self.high,
                    _ => return Err(LoadError::NotSupported),
                };
                Ok(TexturePoll::Ready { texture })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize {
                0
            }
        }
        fn visit<'a>(outline: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            if let egui::Shape::Vec(children) = outline {
                for shape in children {
                    visit(shape, out);
                }
            } else {
                out.push(outline);
            }
        }
        let ctx = egui::Context::default();
        let mut frames = crate::test_textures::FrameTextures::default();
        let texture = |label, size: [usize; 2], color| {
            ctx.load_texture(
                label,
                egui::ColorImage::filled(size, color),
                egui::TextureOptions::LINEAR,
            )
        };
        let low = texture("m55z-low", [8, 12], Color32::LIGHT_BLUE);
        let high = texture("m55z-high", [96, 144], Color32::LIGHT_GREEN);
        let other = texture("m55z-other", [32, 48], Color32::LIGHT_RED);
        let covers = Arc::new(Covers {
            stage: AtomicU8::new(0),
            low: (&low).into(),
            high: (&high).into(),
            other: (&other).into(),
        });
        ctx.add_texture_loader(covers.clone());

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 380.0));
        let layout = compute_home_carousel_layout(screen, 0.0, 5, 0.0, 1.0);
        let end = layout.content_width - layout.strip_rect.width();
        // Exact end, rapid reverse, then revisit end. Start with a genuinely
        // drawn low-resolution source, not a cached but still unseen image.
        let inputs = [
            (0.00, end, LAST, 0),
            (0.01, end - 24.0, PREVIOUS, 1),
            (0.02, end, LAST, 1),
            (0.03, end - 16.0, LAST, 2),
            (0.08, end, LAST, 2),
            (0.21, end, LAST, 2),
        ];
        for (sample, (time, scroll, focused, stage)) in inputs.into_iter().enumerate() {
            covers.stage.store(stage, Ordering::Relaxed);
            let layout = compute_home_carousel_layout(screen, 0.0, 5, scroll, 1.0);
            let mut selected = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(screen));
                    child.set_clip_rect(screen);
                    // Same two-pass contract as Home: draw the focused card last,
                    // then overlay ink and the separate, below-card caption.
                    let unfocused = if focused == LAST { PREVIOUS } else { LAST };
                    for index in [unfocused, focused] {
                        let rect = layout.cards[index].rect;
                        let active = index == focused;
                        let hit = Hit {
                            focused: active,
                            activated: false,
                            glow: if active { 1.0 } else { 0.0 },
                            response: None,
                        };
                        let meta = primitives::CapsuleCoverMeta {
                            account: 7,
                            app_id: 700 + index as u32,
                            kind: primitives::CapsuleCoverKind::Portrait,
                            request_size: rect.size(),
                            upstream_pending: gap15::CardArtProbe::Checked(egui::Id::unique((
                                "m55z-art", index,
                            ))),
                        };
                        let uri = if index == LAST { TARGET } else { NEIGHBOUR };
                        let shown = primitives::sp_capsule_card_with_meta(
                            &child,
                            rect,
                            &[uri],
                            meta,
                            &hit,
                            SpCapsuleStyle::default(),
                            1.0,
                            0.0,
                            primitives::CapsuleArtTreatment::Standard,
                            |p, rect| {
                                paint_home_capsule_placeholder(p, rect, "M55Z MUST NOT SHOW", 1.0)
                            },
                        );
                        if active {
                            selected = shown;
                            home_scene_paint::paint_focused_portrait_contrast_lift(
                                child.painter(),
                                shown,
                            );
                        }
                    }
                    paint_home_captured_caption_shared(
                        child.painter(),
                        selected.left(),
                        selected.bottom(),
                        selected.width(),
                        1.0,
                        TITLE,
                        Some(STATUS),
                        1.0,
                    );
                },
            );
            frames.with_frame(&mut out, |textures, frame| {
                let mut art = Vec::new();
                let mut title_index = None;
                let mut status_index = None;
                let mut lift_index = None;
                for (index, clipped) in frame.shapes.iter().enumerate() {
                    let mut leaves = Vec::new();
                    visit(&clipped.shape, &mut leaves);
                    for shape in leaves {
                        if let egui::Shape::Text(text) = shape {
                            let s = &text.galley.job.text;
                            assert_ne!(s, "M55Z MUST NOT SHOW", "sample {sample}");
                            if s == TITLE || s == STATUS {
                                assert!(text.pos.y >= selected.bottom());
                                if s == TITLE {
                                    assert!(title_index.replace(index).is_none());
                                } else {
                                    assert!(status_index.replace(index).is_none());
                                }
                            }
                        }
                        let texture = match shape {
                            egui::Shape::Rect(rect) => rect
                                .brush
                                .as_ref()
                                .map(|b| (b.fill_texture_id, rect.fill.a())),
                            egui::Shape::Mesh(mesh) => Some((
                                mesh.texture_id,
                                mesh.vertices.iter().map(|v| v.color.a()).max().unwrap_or(0),
                            )),
                            _ => None,
                        };
                        if let Some((id, alpha)) = texture
                            && [low.id(), high.id(), other.id()].contains(&id)
                        {
                            assert!(
                                textures.image(id).is_some(),
                                "sample {sample}: dead cover texture"
                            );
                            art.push((index, id, alpha));
                        }
                        if let egui::Shape::Rect(rect) = shape
                            && rect.rect == selected
                            && rect.fill == Color32::from_rgba_unmultiplied(128, 128, 128, 13)
                        {
                            lift_index = Some(index);
                        }
                    }
                }
                let inks: Vec<_> = art.iter().map(|&(_, id, alpha)| (id, alpha)).collect();
                let solid_low = (low.id(), 255);
                let solid_other = (other.id(), 255);
                match sample {
                    0 | 2 | 3 => assert_eq!(inks, [solid_other, solid_low], "sample {sample}"),
                    1 => assert_eq!(
                        inks,
                        [solid_low, solid_other],
                        "reverse focus must paint last"
                    ),
                    4 => {
                        assert_eq!(&inks[..2], [solid_other, solid_low]);
                        assert_eq!(inks.len(), 3);
                        assert_eq!(inks[2].0, high.id());
                        assert!((1..255).contains(&inks[2].1));
                    }
                    5 => assert_eq!(inks, [solid_other, (high.id(), 255)]),
                    _ => unreachable!(),
                }
                assert!(
                    art.last().unwrap().0 < lift_index.unwrap(),
                    "lift must follow art"
                );
                assert!(
                    lift_index.unwrap() < title_index.unwrap(),
                    "lift cannot overpaint title"
                );
                assert!(title_index.unwrap() < status_index.unwrap());
            });
        }
    }

}


#[cfg(test)]
mod w53_m43f_home_missing_title_tests {
    use super::*;

    #[test]
    fn w53_m43f_home_missing_title_wraps_with_full_card_layout_before_clipping() {
        let inputs = [
            "UNBROKENMISSINGTITLE".repeat(5),
            "合成游戏名称日本語韓国語한글".repeat(8),
            "Long missing capsule title ".repeat(5),
        ];
        let ctx = egui::Context::default();
        ui::theme::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(egui::Pos2::ZERO, vec2(560.0, 360.0));
        for (scale, dpr) in [(1.0, 1.0), (1.0, 1.42), (1.5, 1.5)] {
            ctx.set_pixels_per_point(dpr);
            let box_rect = Rect::from_min_size(pos2(20.0, 40.0), vec2(112.0, 132.0) * scale);
            let bounds = box_rect.shrink(10.0 * scale);
            for title in &inputs {
                let mut first = None;
                for clip in [view, Rect::from_min_max(bounds.left_top(), pos2(bounds.center().x, bounds.bottom()))] {
                    let mut output = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(view), ..Default::default() },
                        |ui| paint_home_capsule_placeholder(
                            &ui.painter().with_clip_rect(clip), box_rect, title, scale,
                        ),
                    );
                    textures.with_frame(&mut output, |_, output| {
                        let mut matches = output.shapes.iter().filter_map(|entry| match &entry.shape {
                            egui::Shape::Text(shape) if shape.galley.text() == title.trim() => {
                                Some((entry.clip_rect, shape))
                            }
                            _ => None,
                        });
                        let (ink_clip, shape) = matches.next().expect("missing title must paint");
                        assert!(matches.next().is_none());
                        assert_eq!(shape.galley.rows.len(), 2, "use the second readable row");
                        assert!(shape.galley.rows.iter().all(|r| !r.glyphs.is_empty()));
                        assert_eq!(ink_clip, clip.intersect(bounds));
                        let ink_box = shape.galley.rect.translate(shape.pos.to_vec2());
                        assert!(bounds.expand(0.001).contains_rect(ink_box));
                        assert!(ctx.tessellate(output.shapes.clone(), output.pixels_per_point)
                            .iter().any(|prim| prim.clip_rect == ink_clip
                                && matches!(&prim.primitive, egui::epaint::Primitive::Mesh(m)
                                    if !m.indices.is_empty())));
                        if let Some(expected) = first {
                            assert_eq!(ink_box, expected, "scroll scissor must not reflow text");
                        } else {
                            first = Some(ink_box);
                        }
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod m46q_recents_carousel_extent_tests {
    use super::*;

    #[test]
    fn narrow_scaled_recent_featured_can_be_fully_revealed() {
        let view = Rect::from_min_size(pos2(17.0, 44.0), vec2(320.0, 240.0));
        let layout = compute_home_carousel_layout(view, view.top(), 4, 0.0, 1.5);
        let featured = layout.cards[0];
        let hit_view = layout.strip_rect.intersect(view);
        assert!(
            featured.rect.right() <= hit_view.right() + 0.005,
            "leading card width {} cannot be revealed in inner width {}",
            featured.rect.width(),
            hit_view.width(),
        );
        assert!((featured.rect.width() / featured.rect.height() - SpMetrics::HOME_FEATURED_ASPECT).abs() < 0.001);
        assert_eq!(featured.index, 0);
        assert!(!featured.is_go_to_library);
    }

    #[test]
    fn short_scaled_recent_last_game_and_library_tail_fit_after_reveal() {
        let view = Rect::from_min_size(pos2(17.0, 44.0), vec2(560.0, 150.0));
        let count = 4;
        let initial = compute_home_carousel_layout(view, view.top(), count, 0.0, 1.5);
        // Alignment after ordinary vertical and horizontal scroller reveal.
        let top = view.top() - (initial.strip_rect.top() - view.top());
        let max_scroll = (initial.content_width - initial.strip_rect.width()).max(0.0);
        let settled = compute_home_carousel_layout(view, top, count, max_scroll, 1.5);
        let rail = settled.strip_rect.intersect(view);
        let game = settled.cards[count - 1];
        let tail = settled.cards[count];
        assert_eq!(game.index, count - 1);
        assert!(!game.is_go_to_library);
        assert!(tail.is_go_to_library);
        for card in [game, tail] {
            assert!(
                rail.expand(0.005).contains_rect(card.rect),
                "card {} is not fully reachable at scroll bounds: {:?} vs {:?}",
                card.index, card.rect, rail,
            );
            assert!((card.rect.width() / card.rect.height() - SpMetrics::CAPSULE_PORTRAIT_ASPECT).abs() < 0.001);
        }
        assert!(game.rect.right() < tail.rect.left());
        // An earlier scroll position changes visibility, not the tail's ownership or sizing.
        let partial = compute_home_carousel_layout(view, top, count, max_scroll - tail.rect.width() / 2.0, 1.5);
        let partial_tail = partial.cards[count];
        assert_eq!(partial_tail.index, tail.index);
        assert!((partial_tail.rect.width() - tail.rect.width()).abs() < 0.001);
        let visible = partial_tail.rect.intersect(partial.strip_rect).intersect(view);
        assert!(visible.is_positive() && visible.width() < partial_tail.rect.width());
        assert!(!visible.contains(partial_tail.rect.right_center()));
    }

    #[test]
    fn ordinary_recent_carousel_preserves_portrait_preset() {
        let view = Rect::from_min_size(pos2(0.0, 60.0), vec2(1280.0, 600.0));
        for scale in [1.0, 1.5] {
            let layout = compute_home_carousel_layout(view, view.top(), 4, 0.0, scale);
            assert_eq!(layout.cards[1].rect.width(), 144.0 * scale);
            assert!((layout.cards[1].rect.height() - 216.0 * scale).abs() < 0.001);
            assert!((layout.cards[1].rect.left() - layout.cards[0].rect.right() - 12.0 * scale).abs() < 0.001);
        }
    }
}

#[cfg(test)]
mod m57v_120hz_recents_tests {
    use super::*;
    use crate::bigpicture::focus::{Dir, Focus, Place, Scroller};
    use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

    #[test]
    fn rapid_120hz_directions_retarget_recents_without_moving_cover_or_tail_identity() {
        const COUNT: usize = 12;
        const LAST: usize = COUNT - 1;
        const TAIL: usize = COUNT;
        struct SyntheticCovers(Vec<SizedTexture>);
        impl TextureLoader for SyntheticCovers {
            fn id(&self) -> &str { "m57v-recents-synthetic" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                let (source, ..) = w::parse_sized(uri).ok_or(LoadError::NotSupported)?;
                let idx: usize = source.strip_prefix("https://fixture.invalid/m57v/")
                    .and_then(|suffix| suffix.strip_suffix(".jpg")).and_then(|s| s.parse().ok())
                    .ok_or(LoadError::NotSupported)?;
                self.0.get(idx).copied().map(|texture| TexturePoll::Ready { texture })
                    .ok_or(LoadError::NotSupported)
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        fn leaves<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            if let egui::Shape::Vec(children) = shape {
                for child in children { leaves(child, out); }
            } else { out.push(shape); }
        }

        for (size, s, calibrated, dpr) in [
            (vec2(860.0, 620.0), 1.0_f32, false, 1.0_f32),
            (vec2(1353.5, 761.5), 1.0, true, 1.42),
            (vec2(930.0, 680.0), 1.5, false, 1.5),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let handles: Vec<_> = (0..COUNT).map(|index| ctx.load_texture(
                format!("m57v-{}", index),
                // Normal portrait (4:5) forces a center crop; a deliberate
                // wide fallback is a contained banner, per existing art policy.
                egui::ColorImage::filled(if index == 0 || index % 3 == 0 { [40, 16] } else { [16, 20] }, Color32::from_rgb(40 + index as u8 * 12, 70, 100)),
                egui::TextureOptions::LINEAR,
            )).collect();
            ctx.add_texture_loader(std::sync::Arc::new(SyntheticCovers(handles.iter().map(SizedTexture::from).collect())));
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let layout_at = |offset| if calibrated {
                compute_home_carousel_layout_calibrated(screen, screen, screen.top(), COUNT, offset, s)
            } else {
                compute_home_carousel_layout(screen, screen.top(), COUNT, offset, s)
            };
            let ids: Vec<_> = (0..=COUNT).map(|index| Id::unique(("m57v-recent", index))).collect();
            let mut focus = Focus::default();
            focus.current = Some(ids[0]);
            let mut scroller = Scroller::default();
            let theme = ui::Theme::default();
            let mut selected = 0;
            let mut seen_tail_partial = false;
            let mut seen_tail_full = false;
            let mut ring_settled = 0;
            let mut last_pos: f32 = 0.0;
            let mut last_target: f32 = 0.0;
            let mut reversed_while_moving = false;
            // One new direction each 8.333ms through right, immediate left,
            // right again, final tail, then reverse after settling.
            for sample in 0..155 {
                let dir = match sample {
                    1..=11 | 22..=32 => Some(Dir::Right),
                    12..=21 | 90..=93 => Some(Dir::Left),
                    94..=97 => Some(Dir::Right),
                    _ => None,
                };
                let previous = selected;
                match dir {
                    Some(Dir::Right) => selected = (selected + 1).min(TAIL),
                    Some(Dir::Left) => selected = selected.saturating_sub(1),
                    _ => {}
                }
                let pos_before = scroller.pos;
                let layout = layout_at(pos_before);
                let clip = screen;
                let rail_w = layout.strip_rect.width();
                let max = (layout.content_width - rail_w).max(0.0);
                let card_view = Rect::from_min_max(pos2(layout.strip_rect.left(), screen.top()),
                    pos2(layout.strip_rect.right(), screen.bottom()));
                let mut shown = vec![Rect::NOTHING; COUNT + 1];
                let mut ring_from = 0;
                let mut raw = egui::RawInput { screen_rect: Some(screen),
                    time: Some(sample as f64 / 120.0), predicted_dt: 1.0 / 120.0, ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                let mut output = ctx.run_ui(raw, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(screen));
                    child.set_clip_rect(clip);
                    focus.begin(&child, dir, false);
                    assert_eq!(focus.current, Some(ids[selected]), "direction at frame {sample}");
                    let hits: Vec<_> = layout.cards.iter().enumerate().map(|(index, card)| {
                        focus.item(&child, ids[index], card.rect,
                            if scroller.pos != scroller.target { Rect::NOTHING } else { card_view }, Place::Page)
                    }).collect();
                    if focus.moved {
                        let card = layout.cards[selected];
                        let start = card.rect.left() - (screen.left() + layout.gutter) + pos_before;
                        scroller.reveal(start, start + card.rect.width(), rail_w,
                            card.rect.width() * 0.35 + layout.card_gap);
                    }
                    scroller.clamp(layout.content_width, rail_w);
                    scroller.step(&child);
                    assert!(scroller.pos.is_finite() && (0.0..=max).contains(&scroller.pos));
                    assert!(scroller.target.is_finite() && (0.0..=max).contains(&scroller.target));
                    // Already-painted position is pos-before (actual Home chronology).
                    // An in-flight target change reverses smoothly rather than snapping.
                    if sample > 0 {
                        let delta = scroller.pos - pos_before;
                        let wanted = scroller.target - pos_before;
                        assert!(delta * wanted >= -0.001 && delta.abs() <= wanted.abs() + 0.001);
                        if selected < previous && last_target > last_pos && scroller.target < last_target {
                            reversed_while_moving = true;
                        }
                    }
                    for index in (0..=COUNT).filter(|index| *index != selected).chain(std::iter::once(selected)) {
                        let rect = layout.cards[index].rect;
                        if index != selected && (rect.right() < clip.left() - 60.0*s || rect.left() > clip.right() + 60.0*s) {
                            continue;
                        }
                        let hit = &hits[index];
                        assert_eq!(hit.focused, index == selected);
                        shown[index] = if index == TAIL {
                            let art = primitives::sp_capsule_card_rect(rect, hit.glow, false);
                            paint_home_library_tail(child.painter(), art, hit.focused, s, "View more in your Library");
                            art
                        } else {
                            let uri = format!("https://fixture.invalid/m57v/{index}.jpg");
                            let meta = primitives::CapsuleCoverMeta { account: 7, app_id: 700 + index as u32,
                                kind: if index == 0 { primitives::CapsuleCoverKind::Header } else { primitives::CapsuleCoverKind::Portrait },
                                request_size: rect.size(), upstream_pending: gap15::CardArtProbe::Checked(ids[index]) };
                            primitives::sp_capsule_card_with_meta(&child, rect, &[uri.as_str()], meta, hit,
                                SpCapsuleStyle::default(), s, 0.0, primitives::CapsuleArtTreatment::Standard,
                                |p, bounds| paint_home_capsule_placeholder(p, bounds, "M57V NO ART", s))
                        };
                    }
                    assert!(shown[selected].is_positive());
                    focus.ring_around_clipped(shown[selected], SpMetrics::RADIUS_SM*s, clip);
                    focus.end(&[ids[0]], ids[0]);
                    // Save ring shape boundary for the actual focus painter.
                    ring_from = child.painter().add(egui::Shape::Noop).0;
                    focus.paint_ring(&child, &theme, s, SpMetrics::RADIUS_SM*s, clip);
                });
                // Validate geometry and actual texture/UV inside the real
                // FrameTextures transaction, including failure unwinding.
                textures.with_frame(&mut output, |frame, out| {
                    assert_eq!(focus.current, Some(ids[selected]));
                    let tail = layout.cards[TAIL].rect;
                    let vis = tail.intersect(card_view);
                    if vis.is_positive() && vis.width()+0.005 < tail.width() { seen_tail_partial = true; }
                    if card_view.expand(0.005).contains_rect(tail) { seen_tail_full = true; }
                    // The previous position is what the actual Home frame paints.
                    // If easing reaches target this frame, do not claim the
                    // unpainted post-step offset for the current tail.
                    assert!((tail.right() - card_view.right() - (max - pos_before)).abs() < 0.005);
                    if sample > 0 {
                        let before = layout_at(last_pos);
                        let moved = pos_before - last_pos;
                        assert!((layout.cards[LAST].rect.left()-before.cards[LAST].rect.left()+moved).abs() < 0.005);
                        assert!((tail.left()-before.cards[TAIL].rect.left()+moved).abs() < 0.005);
                    }
                    let mut covered = vec![false; COUNT];
                    let mut settled_ring_visible = false;
                    for (i, clipped) in out.shapes.iter().enumerate() {
                        let mut parts = vec![];
                        leaves(&clipped.shape, &mut parts);
                        for shape in parts {
                            if let egui::Shape::Rect(rect) = shape {
                                if let Some(brush) = rect.brush.as_ref()
                                    && let Some(index) = handles.iter().position(|h| h.id() == brush.fill_texture_id)
                                {
                                    let banner = index != 0 && index % 3 == 0;
                                    let expected = if banner {
                                        Rect::from_center_size(shown[index].center(),
                                            vec2(shown[index].width(), shown[index].width() * 16.0 / 40.0))
                                    } else { shown[index] };
                                    // Image::paint_at snaps to the physical pixel lattice.
                                    let px = (1.0 / dpr) + 0.005;
                                    assert!((rect.rect.min.x-expected.min.x).abs() <= px && (rect.rect.min.y-expected.min.y).abs() <= px
                                        && (rect.rect.max.x-expected.max.x).abs() <= px && (rect.rect.max.y-expected.max.y).abs() <= px,
                                        "art placement must track its own box (or intentional centered banner), frame {sample}: {:?} vs {:?}", rect.rect, expected);
                                    assert!(frame.image(brush.fill_texture_id).is_some());
                                    assert!(clip.expand(0.005).contains_rect(clipped.clip_rect));
                                    assert!(brush.uv.min.x >= 0.0 && brush.uv.min.y >= 0.0
                                        && brush.uv.max.x <= 1.0 && brush.uv.max.y <= 1.0);
                                    if banner {
                                        assert_eq!(brush.uv, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)));
                                    } else if index != 0 {
                                        let expected_uv = shown[index].width() / shown[index].height() / (16.0/20.0);
                                        assert!((brush.uv.width()-expected_uv).abs() < 0.001
                                            && (brush.uv.center().x - 0.5).abs() < 0.001);
                                    }
                                    covered[index] = true;
                                }
                                if i > ring_from && rect.stroke.width > 0.0 {
                                    assert!(clip.expand(0.005).contains_rect(clipped.clip_rect));
                                    let expected = shown[selected].expand(SpMetrics::FOCUS_RING_OFFSET*s);
                                    if (rect.rect.center() - expected.center()).length() < 0.5
                                        && (rect.rect.size()-expected.size()).length() < 0.5 {
                                        settled_ring_visible = true;
                                    }
                                }
                            }
                        }
                    }
                    if selected != TAIL && shown[selected].intersect(clip).is_positive() {
                        assert!(covered[selected], "visible focused game must paint its own cover");
                    }
                    if (sample == 89 || sample == 154) && selected == TAIL {
                        eprintln!("m57v s={s} calibrated={calibrated} frame={sample} before={pos_before:.4} after={:.4} target={:.4} residual={:.4} ring={settled_ring_visible}",
                            scroller.pos, scroller.target, max-pos_before);
                        if sample == 154 || (pos_before == scroller.target && scroller.pos == scroller.target) {
                            assert_eq!(pos_before, scroller.target, "final frame is actually painted at its settled offset");
                            assert_eq!(scroller.pos, scroller.target);
                            assert!(card_view.expand(0.005).contains_rect(layout.cards[LAST].rect), "last recent game also fully revealed");
                            assert!(covered[LAST], "last actual game cover survives tail focus");
                            assert!(card_view.expand(0.005).contains_rect(tail), "settled tail fully revealed");
                            assert!(settled_ring_visible, "settled ring fits final shown card");
                            ring_settled += 1;
                        }
                    }
                });
                last_pos = pos_before;
                last_target = scroller.target;
            }
            assert!(reversed_while_moving);
            assert!(seen_tail_partial && seen_tail_full);
            assert!(ring_settled > 0, "the fixed sequence must paint its settled final tail");
            assert_eq!(selected, TAIL);
        }
    }
}
