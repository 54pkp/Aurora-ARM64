// Pure shared glyph painters. Input-to-glyph translation stays in glyphs.rs.

/// Canonical logical button badge rendered via vector `egui::Painter` shapes
/// (zero emoji/symbol tofu on ARM64 Linux; pixel-sharp at 100%/150%/200% DPI).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SteamGlyph {
    Steam,
    /// Xbox guide mark for the measured Odin launcher footer; mappings are unchanged.
    XboxGuide,
    /// Xbox Start/Menu badge used only by the measured Odin Home legend.
    XboxStart,
    QuickAccess,
    Menu,
    View,
    FaceConfirm,
    FaceBack,
    FaceX,
    FaceY,
    Lb,
    Rb,
    Lt,
    Rt,
    LStick,
    RStick,
    L3,
    R3,
    DpadHoriz,
    DpadVert,
    KeyCap(&'static str),
    KeyChord([u8; 16]),
}

impl SteamGlyph {
    // Configurable menu chords use short validated ASCII key and modifier names.
    // Keep the presentation Copy without leaking dynamically allocated strings.
    pub(crate) fn key_chord(label: &str) -> Option<Self> {
        let mut bytes = [0; 16];
        if label.is_empty() || !label.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            return None;
        }
        bytes.get_mut(..label.len())?.copy_from_slice(label.as_bytes());
        Some(Self::KeyChord(bytes))
    }
}

fn chord_cap_text(bytes: &[u8; 16]) -> &str {
    let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..len]).unwrap_or("")
}

/// Visual rendering variant for SteamOS vector glyphs (M1+M2 active variants;
/// M5 adds `OskInline`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum GlyphStyle {
    /// Standard `.BasicFooter` badge: `#ffffff` silhouette with `#0e141b` ink/vectors.
    FooterLight,
    /// Colored face badges on the uncovered Odin launcher, not overlay/OSK glyphs.
    OdinFooterLight,
    /// Same steady-state Deck art as the measured Home footer.
    OdinHomeDeckLight,
    /// Active press flash (`bp.flash` within `0.3s`): `#1a9fff` fill with `#0e141b` ink.
    PressedFlash,
    /// Subtle flanking shoulder badge beside tab bars (`LB`/`RB`, `mod 62645`):
    /// translucent `SpPalette::SURFACE_TRANSLUCENT_15` silhouette with `SpPalette::FIELD_LABEL` ink.
    TabFlank,
}

impl GlyphStyle {
    #[inline]
    const fn colors(self) -> (Color32, Color32) {
        match self {
            Self::FooterLight | Self::OdinFooterLight | Self::OdinHomeDeckLight =>
                (SpPalette::HIGH_EMPHASIS, SpPalette::FOCUS_INK),
            Self::PressedFlash => (SpPalette::BLUE_8, SpPalette::FOCUS_INK),
            Self::TabFlank => (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL),
        }
    }
}

/// Keep the key silhouette and its meaning legible without changing its
/// dimensions. The high-contrast pressed color remains distinct without relying
/// on family-specific letter colors.
fn badge_colors(glyph: SteamGlyph, family: GlyphFamily, style: GlyphStyle, contrast: bool) -> (Color32, Color32) {
    if contrast {
        return (if style == GlyphStyle::PressedFlash { Color32::YELLOW } else { Color32::WHITE }, Color32::BLACK);
    }
    let (fill, ink) = style.colors();
    if style == GlyphStyle::OdinFooterLight && family == GlyphFamily::Xbox {
        let fill = match glyph {
            SteamGlyph::FaceConfirm => SpPalette::PLAY_GREEN,
            SteamGlyph::FaceBack => SpPalette::DANGER,
            SteamGlyph::FaceX => SpPalette::BLUE_9,
            SteamGlyph::FaceY => SpPalette::AMBER,
            _ => fill,
        };
        (fill, ink)
    } else {
        (fill, ink)
    }
}

#[inline]
fn text_width(p: &Painter, text: &str, font: FontId) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    p.layout_no_wrap(text.to_string(), font, Color32::WHITE)
        .size()
        .x
}

// Keep the mark inside its assigned badge even when the footer has already
// compacted the cell. Font hinting (and the minimum design size used for
// normal cells) can make the actual ink wider than the scaled rectangle.
fn draw_fitted_badge_text(p: &Painter, rect: Rect, label: &str, font: FontId, ink: Color32) {
    draw_fitted_badge_text_aligned(p, rect, label, font, ink, false);
}

fn draw_fitted_badge_text_aligned(
    p: &Painter,
    rect: Rect,
    label: &str,
    mut font: FontId,
    ink: Color32,
    center_ink: bool,
) {
    if label.is_empty() || !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    let center = rect.center();
    let room = rect.shrink2(vec2(rect.width() * 0.04, rect.height() * 0.04));
    for _ in 0..4 {
        let galley = p.layout_no_wrap(label.to_owned(), font.clone(), ink);
        let logical_anchor = Align2::CENTER_CENTER.anchor_size(center, galley.size()).min;
        let anchor = if center_ink && rect_is_finite(galley.mesh_bounds) {
            // Keycap labels can mix caps, descenders and narrow symbols. Align
            // the visible ink, not the line box, before checking the cell fit.
            center - galley.mesh_bounds.center().to_vec2()
        } else {
            logical_anchor
        };
        if !rect_is_finite(galley.mesh_bounds) {
            p.galley(anchor, galley, ink);
            return;
        }
        let bounds = galley.mesh_bounds.translate(anchor.to_vec2());
        if room.contains_rect(bounds) {
            p.galley(anchor, galley, ink);
            return;
        }
        // Check the farthest ink edge from the anchor, not just the advance
        // width. Fallback fonts need not have symmetric bearings.
        let dx = (center.x - bounds.left()).max(bounds.right() - center.x);
        let dy = (center.y - bounds.top()).max(bounds.bottom() - center.y);
        let fit = (room.width() * 0.5 / dx.max(f32::EPSILON))
            .min(room.height() * 0.5 / dy.max(f32::EPSILON));
        font.size *= (fit * 0.98).min(0.85);
    }
}

fn layout_footer_label(p: &Painter, label: &str, s: f32, color: Color32) -> Option<Arc<Galley>> {
    if label.is_empty() {
        return None;
    }
    let upper = label.to_uppercase();
    let mut job = LayoutJob::default();
    job.append(
        &upper,
        0.0,
        TextFormat {
            font_id: w::font_bold(SpTypography::FOOTER_LABEL * s),
            extra_letter_spacing: 0.5 * s,
            color,
            ..Default::default()
        },
    );
    Some(p.layout_job(job))
}

#[inline]
const fn steam_pill_label(family: GlyphFamily) -> &'static str {
    match family {
        GlyphFamily::PlayStation => "PS",
        GlyphFamily::Nintendo => "HOME",
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => "STEAM",
    }
}

#[inline]
const fn shoulder_label(glyph: SteamGlyph, family: GlyphFamily) -> &'static str {
    let (left, right) = match family {
        GlyphFamily::PlayStation => ("L1", "R1"),
        GlyphFamily::Nintendo => ("L", "R"),
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => ("LB", "RB"),
    };
    if matches!(glyph, SteamGlyph::Lb) {
        left
    } else {
        right
    }
}

#[inline]
const fn trigger_label(glyph: SteamGlyph, family: GlyphFamily) -> &'static str {
    let (left, right) = match family {
        GlyphFamily::PlayStation => ("L2", "R2"),
        GlyphFamily::Nintendo => ("ZL", "ZR"),
        GlyphFamily::SteamDeck | GlyphFamily::Xbox | GlyphFamily::Keyboard => ("LT", "RT"),
    };
    if matches!(glyph, SteamGlyph::Lt) {
        left
    } else {
        right
    }
}

/// Measure width in logical pixels of `glyph` rendered at `height`
/// (already scaled or `SpMetrics::FOOTER_GLYPH_HEIGHT * s`).
pub(crate) fn measure_glyph(
    p: &Painter,
    glyph: SteamGlyph,
    family: GlyphFamily,
    height: f32,
    _scale: f32,
) -> f32 {
    if !height.is_finite() || height <= 0.0 {
        return 0.0;
    }
    match glyph {
        SteamGlyph::Steam => {
            let label = steam_pill_label(family);
            let font = w::font_bold((height * 0.42).max(6.0));
            (text_width(p, label, font) + height * 0.72).max(height * 1.65)
        }
        SteamGlyph::XboxGuide => height,
        SteamGlyph::XboxStart => height * 1.15,
        SteamGlyph::QuickAccess => height * 1.45,
        // The Deck Options control occupies 28 CSS px beside a 25 px
        // face badge in the Home legend; its visible capsule is shallower.
        SteamGlyph::Menu if family == GlyphFamily::SteamDeck => height * (28.0 / 25.0),
        SteamGlyph::Menu | SteamGlyph::View => height * 1.35,
        SteamGlyph::FaceConfirm
        | SteamGlyph::FaceBack
        | SteamGlyph::FaceX
        | SteamGlyph::FaceY
        | SteamGlyph::LStick
        | SteamGlyph::RStick
        | SteamGlyph::L3
        | SteamGlyph::R3
        | SteamGlyph::DpadHoriz
        | SteamGlyph::DpadVert => height,
        SteamGlyph::Lb | SteamGlyph::Rb => {
            let label = shoulder_label(glyph, family);
            let font = w::font_bold((height * 0.46).max(6.0));
            (text_width(p, label, font) + height * 0.60).max(height * 1.45)
        }
        SteamGlyph::Lt | SteamGlyph::Rt => {
            let label = trigger_label(glyph, family);
            let font = w::font_bold((height * 0.45).max(6.0));
            (text_width(p, label, font) + height * 0.65).max(height * 1.40)
        }
        SteamGlyph::KeyCap(_) | SteamGlyph::KeyChord(_) => {
            let cap = match &glyph {
                SteamGlyph::KeyCap(cap) => cap,
                SteamGlyph::KeyChord(bytes) => chord_cap_text(bytes),
                _ => unreachable!(),
            };
            let font = w::font_bold((height * 0.48).max(6.0));
            let pad = height * 0.45;
            (text_width(p, cap, font) + pad).max(height)
        }
    }
}

fn paint_playstation_face(p: &Painter, c: Pos2, r: f32, glyph: SteamGlyph, ink: Color32) {
    let sw = (r * 0.21).clamp(1.5, 3.5).min(r * 0.8);
    let stroke = Stroke::new(sw, ink);
    match glyph {
        SteamGlyph::FaceConfirm => {
            let arm = r * 0.44;
            p.line_segment([pos2(c.x - arm, c.y - arm), pos2(c.x + arm, c.y + arm)], stroke);
            p.line_segment([pos2(c.x + arm, c.y - arm), pos2(c.x - arm, c.y + arm)], stroke);
        }
        SteamGlyph::FaceBack => {
            p.circle_stroke(c, r * 0.48, stroke);
        }
        SteamGlyph::FaceX => {
            let sq = Rect::from_center_size(c, vec2(r * 0.88, r * 0.88));
            p.rect_stroke(sq, CornerRadius::ZERO, stroke, StrokeKind::Middle);
        }
        SteamGlyph::FaceY => {
            let top = pos2(c.x, c.y - r * 0.50);
            let br = pos2(c.x + r * 0.50, c.y + r * 0.38);
            let bl = pos2(c.x - r * 0.50, c.y + r * 0.38);
            p.add(Shape::closed_line(vec![top, br, bl], stroke));
        }
        _ => {}
    }
}

fn paint_trigger(p: &Painter, rect: Rect, is_left: bool, label: &str, fill: Color32, ink: Color32) {
    let h = rect.height();
    let w = rect.width();
    let top = rect.top() + h * 0.06;
    let bot = rect.bottom() - h * 0.06;
    let left = rect.left();
    let right = rect.right();
    let slope = (w * 0.18).min(w * 0.30);
    let bevel = (h * 0.14).min(w * 0.20).min((bot - top) * 0.25);
    let shoulder_y = top + (bot - top) * 0.36;

    let points = if is_left {
        vec![
            pos2(left + slope, top),
            pos2(right - bevel, top),
            pos2(right, top + bevel),
            pos2(right, bot - bevel),
            pos2(right - bevel, bot),
            pos2(left + bevel, bot),
            pos2(left, bot - bevel),
            pos2(left, shoulder_y),
        ]
    } else {
        vec![
            pos2(left + bevel, top),
            pos2(right - slope, top),
            pos2(right, shoulder_y),
            pos2(right, bot - bevel),
            pos2(right - bevel, bot),
            pos2(left + bevel, bot),
            pos2(left, bot - bevel),
            pos2(left, top + bevel),
        ]
    };

    p.add(Shape::convex_polygon(points, fill, Stroke::NONE));
    let font = w::font_bold((h * 0.45).max(6.0));
    // Keep the established downward optical offset while fitting the mark
    // between the sloped shoulders, even in a compressed legend slot.
    let mark = rect
        .shrink2(vec2(w * 0.10, h * 0.10))
        .translate(vec2(0.0, h * 0.04));
    draw_fitted_badge_text(p, mark, label, font, ink);
}

fn paint_dpad(p: &Painter, rect: Rect, horizontal: bool, fill: Color32, ink: Color32) {
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let arm_thick = (size * 0.34).max(2.0).min(size);
    let r_arm = corner_radius((size * 0.08).max(1.0));
    let horiz = Rect::from_center_size(c, vec2(size, arm_thick));
    let vert = Rect::from_center_size(c, vec2(arm_thick, size));
    let dim_fill = fill.gamma_multiply(0.35);

    let pad = size * 0.08;
    let tri_depth = size * 0.14;
    let tri_half = arm_thick * 0.26;

    if horizontal {
        p.rect_filled(vert, r_arm, dim_fill);
        p.rect_filled(horiz, r_arm, fill);
        let left_tri = vec![
            pos2(horiz.left() + pad, c.y),
            pos2(horiz.left() + pad + tri_depth, c.y - tri_half),
            pos2(horiz.left() + pad + tri_depth, c.y + tri_half),
        ];
        let right_tri = vec![
            pos2(horiz.right() - pad, c.y),
            pos2(horiz.right() - pad - tri_depth, c.y + tri_half),
            pos2(horiz.right() - pad - tri_depth, c.y - tri_half),
        ];
        p.add(Shape::convex_polygon(left_tri, ink, Stroke::NONE));
        p.add(Shape::convex_polygon(right_tri, ink, Stroke::NONE));
    } else {
        p.rect_filled(horiz, r_arm, dim_fill);
        p.rect_filled(vert, r_arm, fill);
        let up_tri = vec![
            pos2(c.x, vert.top() + pad),
            pos2(c.x + tri_half, vert.top() + pad + tri_depth),
            pos2(c.x - tri_half, vert.top() + pad + tri_depth),
        ];
        let down_tri = vec![
            pos2(c.x, vert.bottom() - pad),
            pos2(c.x - tri_half, vert.bottom() - pad - tri_depth),
            pos2(c.x + tri_half, vert.bottom() - pad - tri_depth),
        ];
        p.add(Shape::convex_polygon(up_tri, ink, Stroke::NONE));
        p.add(Shape::convex_polygon(down_tri, ink, Stroke::NONE));
    }
}

fn paint_menu_badge(p: &Painter, rect: Rect, compact: bool, fill: Color32, ink: Color32) {
    let badge = if compact {
        let h = (rect.height() * 0.52).min(rect.width());
        Rect::from_center_size(rect.center(), vec2(rect.width(), h))
    } else {
        rect
    };
    p.rect_filled(badge, corner_radius(badge.height() * 0.5), fill);
    let bar_w = (badge.width() * 0.52).min(badge.height() * 0.75);
    let bar_h = badge.height() * 0.095;
    let gap_y = badge.height() * 0.21;
    let bar_r = corner_radius(bar_h * 0.5);
    for dy in [-gap_y, 0.0, gap_y] {
        let bar = Rect::from_center_size(badge.center() + vec2(0.0, dy), vec2(bar_w, bar_h));
        p.rect_filled(bar, bar_r, ink);
    }
}

/// Steam Deck's settled Home badges. Other controls keep their ordinary
/// glyphs; flash retains the production style and actions stay in chrome.
pub(crate) fn paint_home_deck_badge(p: &Painter, rect: Rect, glyph: SteamGlyph, s: f32) -> bool {
    let size = rect.width().min(rect.height());
    let c = rect.center();
    let ink = Color32::from_rgb(35, 38, 46);
    match glyph {
        SteamGlyph::FaceConfirm | SteamGlyph::FaceBack => {
            p.circle_filled(c, size * 0.44, Color32::WHITE);
            let face_scale = s.min(size / SpMetrics::FOOTER_GLYPH_HEIGHT);
            draw_fitted_badge_text(
                p,
                Rect::from_center_size(c, vec2(size, size)),
                if glyph == SteamGlyph::FaceConfirm { "A" } else { "B" },
                FontId::new(13.0 * face_scale, egui::FontFamily::Name("bold".into())),
                ink,
            );
        }
        SteamGlyph::XboxStart => paint_menu_badge(p, rect, true, Color32::WHITE, ink),
        SteamGlyph::XboxGuide => {
            // The old text pill does not fit this 25 CSS-pixel cell.
            let r = size * 0.44;
            let joint = c + r * vec2(-0.24, 0.25);
            let wheel = c + r * vec2(0.32, -0.30);
            p.circle_filled(c, r, Color32::WHITE);
            p.line_segment([c + r * vec2(-0.88, -0.09), joint], Stroke::new(0.20*r, ink));
            p.line_segment([joint, wheel], Stroke::new(0.25*r, ink));
            p.circle_filled(joint, 0.20*r, ink);
            p.circle_filled(wheel, 0.31*r, ink);
            p.circle_filled(wheel, 0.18*r, Color32::WHITE);
            p.circle_filled(wheel, 0.11*r, ink);
        }
        _ => return false,
    }
    true
}

#[derive(Clone, Copy)]
pub(super) struct SteamSvgPath {
    pub(super) d: &'static str,
    pub(super) even_odd: bool,
}
#[derive(Clone, Copy)]
pub(super) struct SteamSvg {
    pub(super) name: &'static str,
    pub(super) view: [f32; 2],
    pub(super) paths: &'static [SteamSvgPath],
}
// Same bounded, pure-Rust cubic flattening and AA mask pattern as the
// official OSK utility SVG painter. The captured paths have only absolute
// M/L/H/V/C/Z commands, except the case-insensitive close-path command.
pub(super) fn parse_steam_svg_edges(d: &str) -> Option<Vec<(f32, f32, f32, f32)>> {
    let bytes = d.as_bytes();
    let mut i = 0usize;
    let skip_sep = |i: &mut usize| {
        while *i < bytes.len() && (bytes[*i].is_ascii_whitespace() || bytes[*i] == b',') {
            *i += 1;
        }
    };
    let next_num = |i: &mut usize| -> Option<f32> {
        skip_sep(i);
        let start = *i;
        if *i < bytes.len() && matches!(bytes[*i], b'+' | b'-') {
            *i += 1;
        }
        let mut saw_digit = false;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            saw_digit = true;
            *i += 1;
        }
        if *i < bytes.len() && bytes[*i] == b'.' {
            *i += 1;
            while *i < bytes.len() && bytes[*i].is_ascii_digit() {
                saw_digit = true;
                *i += 1;
            }
        }
        if !saw_digit {
            *i = start;
            return None;
        }
        d[start..*i].parse::<f32>().ok()
    };
    let mut edges = Vec::new();
    let mut push_edge = |x0: f32, y0: f32, x1: f32, y1: f32| {
        if (y1 - y0).abs() > 1e-6 {
            edges.push((x0, y0, x1, y1));
        }
    };
    let mut cmd = 0u8;
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    loop {
        skip_sep(&mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        }
        match cmd {
            b'M' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else { return None };
                cx = x; cy = y; sx = x; sy = y;
                cmd = b'L';
            }
            b'L' => {
                let (Some(x), Some(y)) = (next_num(&mut i), next_num(&mut i)) else { return None };
                push_edge(cx, cy, x, y);
                cx = x; cy = y;
            }
            b'H' => {
                let Some(x) = next_num(&mut i) else { return None };
                push_edge(cx, cy, x, cy);
                cx = x;
            }
            b'V' => {
                let Some(y) = next_num(&mut i) else { return None };
                push_edge(cx, cy, cx, y);
                cy = y;
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) = (
                    next_num(&mut i), next_num(&mut i), next_num(&mut i),
                    next_num(&mut i), next_num(&mut i), next_num(&mut i),
                ) else { return None };
                let (x0, y0) = (cx, cy);
                let (mut px, mut py) = (x0, y0);
                const STEPS: usize = 16;
                for step in 1..=STEPS {
                    let t = step as f32 / STEPS as f32;
                    let mt = 1.0 - t;
                    let nx = mt * mt * mt * x0 + 3.0 * mt * mt * t * x1 + 3.0 * mt * t * t * x2 + t * t * t * x3;
                    let ny = mt * mt * mt * y0 + 3.0 * mt * mt * t * y1 + 3.0 * mt * t * t * y2 + t * t * t * y3;
                    push_edge(px, py, nx, ny);
                    px = nx; py = ny;
                }
                cx = x3; cy = y3;
            }
            b'Z' | b'z' => {
                push_edge(cx, cy, sx, sy);
                cx = sx; cy = sy;
                cmd = 0;
            }
            _ => return None,
        }
    }
    Some(edges)
}

pub(super) fn rasterize_steam_svg_mask(svg: SteamSvg, dim: usize) -> Option<egui::ColorImage> {
    let layers = svg.paths.iter().map(|path| {
        Some((parse_steam_svg_edges(path.d)?, path.even_odd))
    }).collect::<Option<Vec<_>>>()?;
    let mut rgba = vec![0_u8; dim * dim * 4];
    let extent = svg.view[0].max(svg.view[1]);
    let offset = [(extent - svg.view[0]) / 2.0, (extent - svg.view[1]) / 2.0];
    let scale = extent / dim as f32;
    for py in 0..dim {
        let y_lo = py as f32 * scale - offset[1];
        let y_hi = (py + 1) as f32 * scale - offset[1];
        let rows: Vec<_> = layers.iter().map(|(edges, even_odd)| {
            (edges.iter().filter(|&&(_, y0, _, y1)| {
                y0.min(y1) <= y_hi && y0.max(y1) >= y_lo
            }).collect::<Vec<_>>(), *even_odd)
        }).collect();
        for px in 0..dim {
            let mut hits = 0_u32;
            for sy in 0..4 {
                let y = (py as f32 + (sy as f32 + 0.5) * 0.25) * scale - offset[1];
                if !(0.0..svg.view[1]).contains(&y) { continue; }
                for sx in 0..4 {
                    let x = (px as f32 + (sx as f32 + 0.5) * 0.25) * scale - offset[0];
                    if !(0.0..svg.view[0]).contains(&x) { continue; }
                    // Each original path is one layer; multiple paths are unioned.
                    // Nonzero winding is SVG's default; parity is used only when
                    // the source explicitly specifies the evenodd rule.
                    let inside = rows.iter().any(|(edges, even_odd)| {
                        let mut winding = 0_i32;
                        for &&(x0,y0,x1,y1) in edges {
                            if (y0 > y) != (y1 > y)
                                && x < x0 + (y - y0) * (x1 - x0) / (y1 - y0)
                            {
                                winding += if y1 > y0 { 1 } else { -1 };
                            }
                        }
                        if *even_odd { winding % 2 != 0 } else { winding != 0 }
                    });
                    hits += u32::from(inside);
                }
            }
            if hits > 0 {
                let off = (py * dim + px) * 4;
                rgba[off..off+4].copy_from_slice(&[255,255,255,((hits * 255 + 8) / 16) as u8]);
            }
        }
    }
    Some(egui::ColorImage::from_rgba_unmultiplied([dim, dim], &rgba))
}

const STEAM_SVG_MASK_DIM: usize = 96;
#[derive(Clone, Copy)]
pub(super) struct SvgMaskRun {
    x0: usize,
    x1: usize,
    y: usize,
    alpha: u8,
}

pub(super) fn cached_steam_svg_mask(ctx: &egui::Context, svg: SteamSvg) -> Option<Arc<Vec<SvgMaskRun>>> {
    let key = egui::Id::unique(("steam-official-svg-coverage", svg.name));
    if let Some(runs) = ctx.data(|d| d.get_temp::<Arc<Vec<SvgMaskRun>>>(key)) {
        return Some(runs);
    }
    let dim = STEAM_SVG_MASK_DIM;
    let image = rasterize_steam_svg_mask(svg, dim)?;
    let mut runs = Vec::new();
    for y in 0..dim {
        let mut x0 = 0;
        while x0 < dim {
            let alpha = image.pixels[y * dim + x0].a();
            let mut x1 = x0 + 1;
            while x1 < dim && image.pixels[y * dim + x1].a() == alpha { x1 += 1; }
            if alpha != 0 { runs.push(SvgMaskRun { x0, x1, y, alpha }); }
            x0 = x1;
        }
    }
    let runs = Arc::new(runs);
    ctx.data_mut(|d| d.insert_temp(key, runs.clone()));
    Some(runs)
}

pub(super) fn paint_steam_svg_mask(p: &Painter, rect: Rect, svg: SteamSvg, ink: Color32) -> bool {
    if !rect_is_finite(rect) { return false; }
    let Some(runs) = cached_steam_svg_mask(p.ctx(), svg) else { return false; };
    // This is the same AA coverage as the mask texture. Submit it through one
    // white-atlas mesh, not a newly allocated GPU image: the shared headless
    // single-frame fixture rejects unplanned texture uploads. All holes remain
    // transparent, and production and Lane C share these exact vertices.
    let scale = rect.size() / STEAM_SVG_MASK_DIM as f32;
    let mut mesh = egui::Mesh::default();
    for &SvgMaskRun { x0, x1, y, alpha } in runs.iter() {
        let r = Rect::from_min_max(
            rect.min + vec2(x0 as f32 * scale.x, y as f32 * scale.y),
            rect.min + vec2(x1 as f32 * scale.x, (y+1) as f32 * scale.y),
        );
        mesh.add_colored_rect(r, ink.gamma_multiply(f32::from(alpha) / 255.0));
    }
    p.add(Shape::mesh(mesh));
    true
}


// Official light asset variants read from the local installed Steam
// controller_base/images/api/light directory, identified by the captured
// SteamInputGlyph filenames. Each original SVG path is kept exact; the
// source white silhouette and dark lettering are rendered as two masks.
fn official_osk_svgs(glyph: SteamGlyph, family: GlyphFamily) -> Option<(SteamSvg, SteamSvg)> {
    Some(match glyph {
        // sd_r2.svg SHA-256 62a3dc325fa06807944ac4e63ec8a7bcb09482b3acba857ef452689bee0d91fa
        SteamGlyph::Rt if family == GlyphFamily::SteamDeck => (
            SteamSvg { name: "sd_r2.svg-light-base", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M25.333 30.444C29.015 30.444 32 27.503 32 22.594C32 22.594 31.444 18.371 31.25 16.625C31.084 15.132 30.75 13.156 31.156 8.687C31.268 7.458 32 3.778 32 3.778C32 2.796 31.403 2 30.667 2H1.334C0.598 2 0 2.796 0 3.778V28.666C0 29.648 0.598 30.444 1.334 30.444H25.333Z", even_odd: false },
            ] },
            SteamSvg { name: "sd_r2.svg-light-letter", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M15.352 22.4444H12.744L10.488 18.6684H10.216H8.55195V22.4444H6.19995V11.2444H10.392C11.928 11.2444 13.0586 11.5537 13.784 12.1724C14.5093 12.7804 14.872 13.6337 14.872 14.7324C14.872 15.5964 14.68 16.3164 14.296 16.8924C13.9226 17.4684 13.3946 17.9057 12.712 18.2044L15.352 22.4444ZM8.55195 13.2444V16.6524H10.392C11.0106 16.6524 11.4906 16.4977 11.832 16.1884C12.184 15.8684 12.36 15.431 12.36 14.8764C12.36 14.3324 12.1893 13.927 11.848 13.6604C11.5173 13.383 10.984 13.2444 10.248 13.2444H8.55195Z", even_odd: false },
                SteamSvgPath { d: "M19.9726 20.4124H25.3646V22.4444H16.9966V20.4924L20.2286 17.8044L20.5006 17.5644C20.9913 17.1484 21.3646 16.8124 21.6206 16.5564C21.8873 16.3004 22.1006 16.0284 22.2606 15.7404C22.4206 15.4524 22.5006 15.1377 22.5006 14.7964C22.5006 14.2417 22.298 13.8257 21.8926 13.5484C21.498 13.2604 20.986 13.1164 20.3566 13.1164C19.8873 13.1164 19.4286 13.191 18.9806 13.3404C18.5433 13.4897 18.1593 13.6764 17.8286 13.9004L17.0286 12.1724C17.5193 11.831 18.0793 11.559 18.7086 11.3564C19.3486 11.1537 20.0313 11.0524 20.7566 11.0524C22.0473 11.0524 23.082 11.335 23.8606 11.9004C24.6393 12.4657 25.0286 13.271 25.0286 14.3164C25.0286 15.0844 24.8046 15.783 24.3566 16.4124C23.9086 17.031 23.2206 17.7244 22.2926 18.4924L19.9726 20.4124Z", even_odd: false },
            ] },
        ),
        // sd_l2.svg SHA-256 2520e6f7e4230e33bd8b27e42b3b5ed8d5685b2e90829667f91ac38f297abd33
        SteamGlyph::Lt if family == GlyphFamily::SteamDeck => (
            SteamSvg { name: "sd_l2.svg-light-base", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M6.667 30.444C2.985 30.444 0 27.503 0 22.594C0 22.594 0.556 18.371 0.75 16.625C0.916 15.132 1.25 13.156 0.844 8.687C0.732 7.458 0 3.778 0 3.778C0 2.796 0.597 2 1.333 2H30.666C31.402 2 32 2.796 32 3.778V28.666C32 29.648 31.402 30.444 30.666 30.444H6.667Z", even_odd: false },
            ] },
            SteamSvg { name: "sd_l2.svg-light-letter", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M15.8086 22.4444H8.28857V11.2444H10.6406V20.3324H15.8086V22.4444Z", even_odd: false },
                SteamSvgPath { d: "M20.4519 20.4124H25.8439V22.4444H17.4759V20.4924L20.7079 17.8044L20.9799 17.5644C21.4706 17.1484 21.8439 16.8124 22.0999 16.5564C22.3666 16.3004 22.5799 16.0284 22.7399 15.7404C22.8999 15.4524 22.9799 15.1378 22.9799 14.7964C22.9799 14.2418 22.7772 13.8258 22.3719 13.5484C21.9772 13.2604 21.4652 13.1164 20.8359 13.1164C20.3666 13.1164 19.9079 13.1911 19.4599 13.3404C19.0226 13.4898 18.6386 13.6764 18.3079 13.9004L17.5079 12.1724C17.9986 11.8311 18.5586 11.5591 19.1879 11.3564C19.8279 11.1538 20.5106 11.0524 21.2359 11.0524C22.5266 11.0524 23.5612 11.3351 24.3399 11.9004C25.1186 12.4658 25.5079 13.2711 25.5079 14.3164C25.5079 15.0844 25.2839 15.7831 24.8359 16.4124C24.3879 17.0311 23.6999 17.7244 22.7719 18.4924L20.4519 20.4124Z", even_odd: false },
            ] },
        ),
        // shared_l3.svg SHA-256 82195d2215675309708625063d240a7df6b6f523facf1121b659a1c8b9868b64
        SteamGlyph::L3 if matches!(family, GlyphFamily::SteamDeck | GlyphFamily::Xbox) => (
            SteamSvg { name: "shared_l3.svg-light-base", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M16 6.22225L10.6667 0.888916H21.3333L16 6.22225ZM4.91852 8.00003C2.18423 8.00003 0 10.2593 0 13.0059C0 15.7525 2.18423 18.0117 4.91852 18.0117H6.04444V28.4445H24.1778H25.9556V18.0117H27.0815C29.8158 18.0117 32 15.7525 32 13.0059C32 10.2593 29.8158 8.00003 27.0815 8.00003H4.91852Z", even_odd: true },
            ] },
            SteamSvg { name: "shared_l3.svg-light-letter", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M15.4366 23.7254H10.1843V16.2221H12.0387V22.0532H15.4366V23.7254Z", even_odd: false },
                SteamSvgPath { d: "M18.7393 16.0399C19.654 16.0399 20.3436 16.2186 20.8081 16.5759C21.2726 16.9332 21.5048 17.3941 21.5048 17.9586C21.5048 18.323 21.3976 18.6482 21.1833 18.934C20.9689 19.2199 20.658 19.4485 20.2507 19.62V19.6629C20.7295 19.7629 21.1082 19.9666 21.3869 20.2739C21.6728 20.5812 21.8157 20.9956 21.8157 21.5173C21.8157 21.9961 21.6763 22.4177 21.3976 22.7821C21.1189 23.1394 20.7402 23.4181 20.2614 23.6182C19.7898 23.8111 19.2681 23.9076 18.6965 23.9076C18.1391 23.9076 17.6103 23.8326 17.1101 23.6825C16.6099 23.5324 16.1918 23.3181 15.856 23.0394L16.617 21.6673C17.1315 22.1175 17.7675 22.3426 18.525 22.3426C18.9394 22.3426 19.261 22.2605 19.4897 22.0961C19.7255 21.9246 19.8434 21.6888 19.8434 21.3886C19.8434 20.8027 19.4075 20.5097 18.5357 20.5097H17.4852V19.1377H18.4071C18.7715 19.1377 19.0538 19.0734 19.2539 18.9447C19.4611 18.809 19.5647 18.6196 19.5647 18.3766C19.5647 18.148 19.4611 17.9622 19.2539 17.8193C19.0538 17.6763 18.7715 17.6049 18.4071 17.6049C18.1141 17.6049 17.8247 17.6549 17.5388 17.7549C17.253 17.8478 16.9993 17.9765 16.7778 18.1408L16.006 16.951C16.3776 16.6509 16.7957 16.4258 17.2601 16.2757C17.7318 16.1185 18.2248 16.0399 18.7393 16.0399Z", even_odd: false },
            ] },
        ),
        // shared_button_x.svg SHA-256 9b6aec90400b09bd31a92bee3a0b923cad0b4156cd084554f575020e3ba68376
        SteamGlyph::FaceX if matches!(family, GlyphFamily::SteamDeck | GlyphFamily::Xbox) => (
            SteamSvg { name: "shared_button_x.svg-light-base", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M30.5 16C30.5 24.0081 24.0081 30.5 16 30.5C7.99187 30.5 1.5 24.0081 1.5 16C1.5 7.99187 7.99187 1.5 16 1.5C24.0081 1.5 30.5 7.99187 30.5 16Z", even_odd: false },
            ] },
            SteamSvg { name: "shared_button_x.svg-light-letter", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M18.5059 9H22.0775L17.3538 15.4221L22.5 22.5H19.0436L15.8944 17.5821L12.8796 22.5H9.5L14.2814 15.5186L9.69202 9H13.1677L15.8368 13.3393L18.5059 9Z", even_odd: false },
            ] },
        ),
        // shared_button_y.svg SHA-256 f554a4eb82711f9bc11227c78f8be43ed9a056fc6f5c66a4f5214cac46f41c61
        SteamGlyph::FaceY if matches!(family, GlyphFamily::SteamDeck | GlyphFamily::Xbox) => (
            SteamSvg { name: "shared_button_y.svg-light-base", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M30.5 16C30.5 24.0081 24.0081 30.5 16 30.5C7.99187 30.5 1.5 24.0081 1.5 16C1.5 7.99187 7.99187 1.5 16 1.5C24.0081 1.5 30.5 7.99187 30.5 16Z", even_odd: false },
            ] },
            SteamSvg { name: "shared_button_y.svg-light-letter", view: [32.0, 32.0], paths: &[
                SteamSvgPath { d: "M17.3817 22.5H14.6183V17.1193L10 9H13.2177L16.0946 14.4L18.9905 9H22L17.3817 17.1386V22.5Z", even_odd: false },
            ] },
        ),
        _ => return None,
    })
}

pub(crate) fn paint_official_osk_badge(
    p: &Painter, rect: Rect, glyph: SteamGlyph, family: GlyphFamily, inverted: bool,
) -> bool {
    let Some((base, letters)) = official_osk_svgs(glyph, family) else { return false; };
    if !rect_is_finite(rect) { return false; }
    let side = rect.width().min(rect.height());
    let rect = Rect::from_center_size(rect.center(), vec2(side, side));
    let dark = Color32::from_rgb(0x0e, 0x14, 0x1b);
    let (base_ink, text_ink) = if inverted { (dark, Color32::WHITE) } else { (Color32::WHITE, dark) };
    paint_steam_svg_mask(p, rect, base, base_ink)
        && paint_steam_svg_mask(p, rect, letters, text_ink)
}

#[cfg(test)]
#[test]
fn official_osk_light_svg_masks_cover_all_five_named_assets_and_keep_family_semantics() {
    let family = GlyphFamily::SteamDeck;
    let mut masks = Vec::new();
    for glyph in [SteamGlyph::Rt, SteamGlyph::Lt, SteamGlyph::L3, SteamGlyph::FaceX, SteamGlyph::FaceY] {
        let (base, letters) = official_osk_svgs(glyph, family).unwrap();
        let base = rasterize_steam_svg_mask(base, 96).unwrap();
        let letters = rasterize_steam_svg_mask(letters, 96).unwrap();
        assert!(base.pixels.iter().any(|p| p.a() == 255));
        assert!(base.pixels.iter().any(|p| p.a() == 0));
        assert!(letters.pixels.iter().any(|p| p.a() == 255));
        // Every painted letter pixel lies within the official silhouette.
        assert!(base.pixels.iter().zip(letters.pixels.iter()).all(|(b,t)| t.a() == 0 || b.a() > 0));
        assert!(masks.iter().all(|previous: &egui::ColorImage| previous.pixels != letters.pixels));
        masks.push(letters);
    }
    assert!(official_osk_svgs(SteamGlyph::Lt, GlyphFamily::Xbox).is_none());
    assert!(official_osk_svgs(SteamGlyph::Rt, GlyphFamily::PlayStation).is_none());
    assert!(official_osk_svgs(SteamGlyph::FaceX, GlyphFamily::Nintendo).is_none());
    assert!(official_osk_svgs(SteamGlyph::FaceY, GlyphFamily::Xbox).is_some());
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let r = Rect::from_center_size(pos2(40.,40.), vec2(28.,28.));
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        assert!(paint_official_osk_badge(ui.painter(), r, SteamGlyph::Rt, family, false));
    });
    textures.with_frame(&mut out, |_, out| {
        let meshes = out.shapes.iter().filter_map(|s| match &s.shape {
            Shape::Mesh(mesh) if mesh.vertices.iter().all(|v| r.contains(v.pos)) => Some(mesh),
            _ => None
        }).collect::<Vec<_>>();
        assert_eq!(meshes.len(), 2);
        assert!(meshes[0].vertices.iter().any(|v| v.color == Color32::WHITE));
        assert!(meshes[1].vertices.iter().any(|v| v.color == Color32::from_rgb(0x0e,0x14,0x1b)));
    });
}

/// Paint `glyph` strictly inside `rect` using vector `egui::Painter` primitives.
/// Guards non-finite/degenerate `rect` and `scale`.
pub(crate) fn paint_glyph(
    p: &Painter,
    rect: Rect,
    glyph: SteamGlyph,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
) {
    if !rect_is_finite(rect) || !rect.is_positive() {
        return;
    }
    // Independently compacted prompts and tab flanks own one badge cell.
    // Vector/stroke and fallback-font ink may never enter the next cell.
    let cell=p.with_clip_rect(p.clip_rect().intersect(rect));
    let p=&cell;
    let s = sanitize_scale(scale);
    let h = rect.height();
    let w = rect.width();
    let c = rect.center();
    let contrast = p.ctx().data(|d| d.get_temp::<bool>(egui::Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
    if !contrast && family == GlyphFamily::SteamDeck && style == GlyphStyle::OdinHomeDeckLight
        && paint_home_deck_badge(p, rect, glyph, s)
    {
        return;
    }
    let (fill, ink) = badge_colors(glyph, family, style, contrast);

    match glyph {
        SteamGlyph::Steam => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let font = w::font_bold((h * 0.42).max(6.0));
            // Center the visible mark in the shallow pill, including compact rows.
            draw_fitted_badge_text_aligned(p, rect, steam_pill_label(family), font, ink, true);
        }
        SteamGlyph::XboxGuide => {
            let r = h.min(w) * 0.5;
            p.circle_filled(c, r, fill);
            // An X across the circular guide badge, made from geometry instead of a font.
            let q = |x, y| c + vec2(r * x, r * y);
            let stroke = Stroke::new((r * 0.16).clamp(1.0, 3.5).min(r * 0.28), ink);
            for sign in [-1.0, 1.0] {
                p.add(Shape::line(vec![
                    q(-0.77 * sign, -0.61), q(-0.48 * sign, -0.44),
                    q(-0.18 * sign, -0.12), q(0.22 * sign, 0.37), q(0.47 * sign, 0.84),
                ], stroke));
            }
        }
        SteamGlyph::QuickAccess => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let dx = (w * 0.25).min(h * 0.36);
            // A compact footer cell can shrink the center spacing below the
            // usual minimum dot diameter. Keep the three marks separated.
            let dot_r = (h * 0.115)
                .max(1.5)
                .min(w * 0.15)
                .min(h * 0.30)
                .min(dx * 0.45);
            p.circle_filled(pos2(c.x - dx, c.y), dot_r, ink);
            p.circle_filled(c, dot_r, ink);
            p.circle_filled(pos2(c.x + dx, c.y), dot_r, ink);
        }
        SteamGlyph::Menu | SteamGlyph::View if family == GlyphFamily::Nintendo => {
            // Switch's right/left auxiliary buttons are +/-. Keep the logical
            // Menu/View values so footer gestures and Guide chords stay distinct.
            let badge = Rect::from_center_size(c, vec2(1.0, 0.78) * h.min(w));
            p.rect_filled(badge, corner_radius(badge.height() * 0.5), fill);
            let weight = badge.height() * 0.12;
            let span = badge.height() * 0.56;
            p.rect_filled(
                Rect::from_center_size(c, vec2(span, weight)),
                CornerRadius::ZERO,
                ink,
            );
            if glyph == SteamGlyph::Menu {
                p.rect_filled(
                    Rect::from_center_size(c, vec2(weight, span)),
                    CornerRadius::ZERO,
                    ink,
                );
            }
        }
        SteamGlyph::XboxStart | SteamGlyph::Menu => {
            // Xbox Home's Start is the physical Menu button, not Play.
            // Keep its compact outline and the Deck Options outline across
            // the press flash and contrast modes.
            let compact = glyph == SteamGlyph::XboxStart || family == GlyphFamily::SteamDeck;
            paint_menu_badge(p, rect, compact, fill, ink);
        }
        SteamGlyph::View => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let stroke_w = (h * 0.08).clamp(1.2, 2.5).min(w * 0.10).min(h * 0.12);
            let stroke = Stroke::new(stroke_w, ink);
            let box_w = (h * 0.44).min(w * 0.55);
            let box_h = h * 0.34;
            let shift_x = (h * 0.13).min(w * 0.20);
            let shift_y = h * 0.11;
            let box_r = corner_radius((h * 0.06).max(1.0));
            let back = Rect::from_center_size(
                pos2(c.x - shift_x * 0.5, c.y - shift_y * 0.5),
                vec2(box_w, box_h),
            );
            let front = Rect::from_center_size(
                pos2(c.x + shift_x * 0.5, c.y + shift_y * 0.5),
                vec2(box_w, box_h),
            );
            p.rect_stroke(back, box_r, stroke, StrokeKind::Middle);
            p.rect_filled(front, box_r, fill);
            p.rect_stroke(front, box_r, stroke, StrokeKind::Middle);
        }
        SteamGlyph::FaceConfirm | SteamGlyph::FaceBack | SteamGlyph::FaceX | SteamGlyph::FaceY => {
            let r = h.min(w) * 0.5;
            if matches!(style, GlyphStyle::FooterLight | GlyphStyle::OdinFooterLight | GlyphStyle::OdinHomeDeckLight | GlyphStyle::PressedFlash) {
                let face = Rect::from_center_size(c, vec2(2.0*r, 2.0*r));
                p.rect_filled(face, corner_radius(r * 0.54), fill);
            } else {
                p.circle_filled(c, r, fill);
            }
            if matches!(family, GlyphFamily::PlayStation) {
                paint_playstation_face(p, c, r, glyph, ink);
            } else {
                let letter = match (family, glyph) {
                    (GlyphFamily::Nintendo, SteamGlyph::FaceConfirm) => "B",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceBack) => "A",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceX) => "Y",
                    (GlyphFamily::Nintendo, SteamGlyph::FaceY) => "X",
                    (_, SteamGlyph::FaceConfirm) => "A",
                    (_, SteamGlyph::FaceBack) => "B",
                    (_, SteamGlyph::FaceX) => "X",
                    (_, SteamGlyph::FaceY) => "Y",
                    _ => "",
                };
                let font = w::font_bold((r * 1.12).max(7.0));
                let face = Rect::from_center_size(c, vec2(2.0 * r, 2.0 * r));
                draw_fitted_badge_text(p, face, letter, font, ink);
            }
        }
        SteamGlyph::Lb | SteamGlyph::Rb => {
            let big = (h * 0.48).round().clamp(3.0, 255.0) as u8;
            let small = (h * 0.16).round().clamp(1.0, 255.0) as u8;
            let cr = if matches!(glyph, SteamGlyph::Lb) {
                CornerRadius {
                    nw: big,
                    ne: small,
                    sw: small,
                    se: small,
                }
            } else {
                CornerRadius {
                    nw: small,
                    ne: big,
                    sw: small,
                    se: small,
                }
            };
            let bumper = Rect::from_center_size(c, vec2(w, h * 0.86));
            p.rect_filled(bumper, cr, fill);
            let font = w::font_bold((h * 0.46).max(6.0));
            // The cap is vertically shallower than the cell. Center real ink
            // rather than the line box so both shoulders share a visual baseline.
            draw_fitted_badge_text_aligned(p, bumper, shoulder_label(glyph, family), font, ink, true);
        }
        SteamGlyph::Lt | SteamGlyph::Rt => {
            paint_trigger(
                p,
                rect,
                matches!(glyph, SteamGlyph::Lt),
                trigger_label(glyph, family),
                fill,
                ink,
            );
        }
        SteamGlyph::LStick | SteamGlyph::RStick | SteamGlyph::L3 | SteamGlyph::R3 => {
            let r = h.min(w) * 0.5;
            p.circle_filled(c, r, fill);
            let is_click = matches!(glyph, SteamGlyph::L3 | SteamGlyph::R3);
            let groove_w = if is_click {
                (h * 0.09).clamp(1.2, 2.4)
            } else {
                (h * 0.065).clamp(1.0, 1.8)
            };
            p.circle_stroke(c, r * 0.78, Stroke::new(groove_w.min(r * 0.4), ink));
            let (label, font_scale) = match glyph {
                SteamGlyph::LStick => ("L", 0.48),
                SteamGlyph::RStick => ("R", 0.48),
                SteamGlyph::L3 => ("L3", 0.40),
                SteamGlyph::R3 => ("R3", 0.40),
                _ => ("", 0.44),
            };
            let mark = Rect::from_center_size(c, vec2(r * 1.5, r * 1.5));
            draw_fitted_badge_text(p, mark, label, w::font_bold((h * font_scale).max(6.0)), ink);
        }
        SteamGlyph::DpadHoriz => paint_dpad(p, rect, true, fill, ink),
        SteamGlyph::DpadVert => paint_dpad(p, rect, false, fill, ink),
        SteamGlyph::KeyCap(_) | SteamGlyph::KeyChord(_) => {
            let cap = match &glyph {
                SteamGlyph::KeyCap(cap) => cap,
                SteamGlyph::KeyChord(bytes) => chord_cap_text(bytes),
                _ => unreachable!(),
            };
            let cr = corner_radius((SpMetrics::RADIUS_SM * 2.0 * s).max(2.0).min(h * 0.35));
            p.rect_filled(rect, cr, fill);
            p.rect_stroke(
                rect,
                cr,
                Stroke::new(s.clamp(1.0, 1.5), ink.gamma_multiply(0.32)),
                StrokeKind::Inside,
            );
            let font = w::font_bold((h * 0.48).max(6.0));
            draw_fitted_badge_text_aligned(p, rect, cap, font, ink, true);
        }
    }
}

#[inline]
pub(super) fn bounded_label_rect(size: egui::Vec2, mesh_bounds: Rect) -> Rect {
    let logical = if size.x.is_finite() && size.y.is_finite() && size.x >= 0.0 && size.y >= 0.0 {
        Rect::from_min_size(Pos2::ZERO, size)
    } else {
        Rect::from_min_size(Pos2::ZERO, vec2(0.0, 0.0))
    };
    if rect_is_finite(mesh_bounds) {
        logical.union(mesh_bounds)
    } else {
        logical
    }
}

fn footer_label_bounds(galley: &Galley) -> Rect {
    bounded_label_rect(galley.size(), galley.mesh_bounds)
}

/// Measure total logical width of a `.ActionButtonLegend` prompt
/// (`padding + glyph + 8px gap + uppercase label + padding`).
pub(crate) fn measure_prompt_item(
    p: &Painter,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    scale: f32,
) -> f32 {
    measure_prompt_item_inset(p, glyph, label, family, scale, 8.0)
}

pub(super) fn measure_prompt_item_inset(
    p: &Painter,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    scale: f32,
    inset: f32,
) -> f32 {
    let s = sanitize_scale(scale);
    let pad_x = inset * s;
    let glyph_h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
    let glyph_w = measure_glyph(p, glyph, family, glyph_h, s);
    let label_w = layout_footer_label(p, label, s, SpPalette::HIGH_EMPHASIS)
        .map_or(0.0, |g| footer_label_bounds(&g).width());
    if label_w > 0.0 {
        pad_x + glyph_w + 8.0 * s + label_w + pad_x
    } else {
        pad_x + glyph_w + pad_x
    }
}

/// Paint a complete `.ActionButtonLegend` prompt anchored at left-center `pos`
/// (`25px * s` glyph + `8px * s` gap + `12px * s` Bold uppercase `#ffffff` label)
/// and return its occupied visual `Rect`.
pub(crate) fn paint_prompt_item(
    p: &Painter,
    pos: Pos2,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
) -> Rect {
    paint_prompt_item_inset(p, pos, glyph, label, family, style, scale, 8.0)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_prompt_item_inset(
    p: &Painter,
    pos: Pos2,
    glyph: SteamGlyph,
    label: &str,
    family: GlyphFamily,
    style: GlyphStyle,
    scale: f32,
    inset: f32,
) -> Rect {
    if !pos.x.is_finite() || !pos.y.is_finite() {
        return Rect::NOTHING;
    }
    let s = sanitize_scale(scale);
    let pad_x = inset * s;
    let pad_y = 5.0 * s;
    let gap = 8.0 * s;
    let glyph_h = SpMetrics::FOOTER_GLYPH_HEIGHT * s;
    let glyph_w = measure_glyph(p, glyph, family, glyph_h, s);
    let galley = layout_footer_label(p, label, s, SpPalette::HIGH_EMPHASIS);
    let label_bounds=galley.as_ref().map(|g|footer_label_bounds(g));
    let label_w=label_bounds.map_or(0.0,|bounds|bounds.width());
    let total_w = if label_w > 0.0 {
        pad_x + glyph_w + gap + label_w + pad_x
    } else {
        pad_x + glyph_w + pad_x
    };
    let item_h = glyph_h.max(label_bounds.map_or(0.0,|bounds|bounds.height()))+pad_y*2.0;
    let item_rect = Rect::from_min_size(pos2(pos.x, pos.y - item_h * 0.5), vec2(total_w, item_h));

    if matches!(style, GlyphStyle::PressedFlash) {
        p.rect_filled(
            item_rect,
            corner_radius(SpMetrics::RADIUS_MD * s),
            SpPalette::SURFACE_TRANSLUCENT_15,
        );
    }

    let glyph_rect = Rect::from_min_size(
        pos2(pos.x + pad_x, pos.y - glyph_h * 0.5),
        vec2(glyph_w, glyph_h),
    );
    paint_glyph(p, glyph_rect, glyph, family, style, s);

    if let Some(g) = galley {
        let bounds=footer_label_bounds(&g);
        let text_pos=pos2(glyph_rect.right()+gap-bounds.left(),pos.y-bounds.center().y);
        p.galley(text_pos,g,SpPalette::HIGH_EMPHASIS);
    }

    item_rect
}

#[cfg(test)]
mod m48j_controller_hint_tests {
    use super::*;

    #[test]
    fn long_keyboard_chord_ink_centers_at_native_dpr_in_full_and_compacted_badges() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let label = "Shift+Ctrl+F12";
        let glyph = SteamGlyph::key_chord(label).expect("configured chord");
        let mut centers = Vec::new();
        for dpr in [1.0, 1.25, 1.42, 1.5] {
            for fraction in [1.0, 0.70] {
                let mut badge = Rect::NOTHING;
                let mut raw = egui::RawInput::default();
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
                raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 120.0)));
                let mut out = ctx.run_ui(raw, |ui| {
                    let height = SpMetrics::FOOTER_GLYPH_HEIGHT;
                    let width = measure_glyph(ui.painter(), glyph, GlyphFamily::Keyboard, height, 1.0);
                    badge = Rect::from_center_size(pos2(174.3, 30.7), vec2(width * fraction, height));
                    paint_glyph(ui.painter(), badge, glyph, GlyphFamily::Keyboard, GlyphStyle::FooterLight, 1.0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert!((out.pixels_per_point - dpr).abs() < 0.01);
                let (ink, clip) = out.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Text(t) if t.galley.job.text == label => Some((t.visual_bounding_rect(), s.clip_rect)),
                    _ => None,
                }).expect("non-blank complete chord");
                assert!(ink.is_positive(), "real chord glyph ink");
                assert!(badge.contains_rect(ink) && clip.contains_rect(ink), "{badge:?} {clip:?} {ink:?}");
                centers.push((dpr, fraction, (ink.center() - badge.center()) * dpr));
            }
        }
        assert!(centers.iter().all(|(_, _, offset)| offset.length() <= 0.85), "physical ink offsets: {centers:?}");
    }

    // The standalone renderer accepts explicit presentation inputs. The native
    // host separately retains the original event-to-hint-mode/family test.
    #[test]
    fn m50l_explicit_family_repaint_uses_only_current_back_ink_and_full_caption() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let labels = ["Zurück", "返回前一页并保留当前浏览位置和选择状态"];
        // Adjacent frames share one actual context/atlas: pad -> keyboard
        // (the same renderer family selected by mouse) -> keyboard with no
        // physical pad -> Nintendo -> Xbox again.
        let cases = [
            (GlyphFamily::Xbox, SteamGlyph::FaceBack, "B"),
            (GlyphFamily::Keyboard, SteamGlyph::KeyCap("Esc"), "Esc"),
            (GlyphFamily::Keyboard, SteamGlyph::KeyCap("Esc"), "Esc"),
            (GlyphFamily::Nintendo, SteamGlyph::FaceBack, "A"),
            (GlyphFamily::Xbox, SteamGlyph::FaceBack, "B"),
        ];
        for (family, glyph, expected_ink) in cases {
            for label in labels {
                let mut measured = 0.0;
                let mut occupied = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 160.0))),
                    ..Default::default()
                }, |ui| {
                    let p = ui.painter();
                    measured = measure_prompt_item(p, glyph, label, family, 1.5);
                    occupied = paint_prompt_item(p, pos2(20.0, 50.0), glyph, label, family, GlyphStyle::FooterLight, 1.5);
                });
                textures.finish(&mut out);
                assert!((measured - occupied.width()).abs() < 0.01);
                let ink: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Text(t) if occupied.contains_rect(t.visual_bounding_rect()) =>
                        Some((t.galley.job.text.as_str(), t.visual_bounding_rect(), s.clip_rect, t.galley.elided)),
                    _ => None,
                }).collect();
                let expected_caption = label.to_uppercase();
                assert_eq!(ink.iter().map(|(text, ..)| *text).collect::<Vec<_>>(),
                           [expected_ink, expected_caption.as_str()], "only current family + complete caption");
                assert!(ink.iter().all(|(_, rect, clip, elided)|
                    rect.is_positive() && clip.contains_rect(*rect) && !elided));
                assert!(ink[0].1.right() < ink[1].1.left());
            }
        }
    }
}

#[cfg(test)]
mod m55q_touch_glyph_tests {
    use super::*;

    #[test]
    fn compressed_quick_access_keeps_three_distinct_dots() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 220.0));
        for dpr in [1.0, 1.42, 1.5] {
            for scale in [1.0, 1.5] {
                for style in [GlyphStyle::FooterLight, GlyphStyle::PressedFlash] {
                    let sizes = [
                        vec2(36.25, 25.0) * scale,
                        vec2(36.25, 25.0) * scale * 0.20,
                        vec2(36.25, 25.0) * scale * 0.14,
                        vec2(7.0, 21.0),
                        vec2(24.0, 5.0),
                    ];
                    let cells = std::array::from_fn::<_, 5, _>(|i| {
                        Rect::from_center_size(pos2(52.0 + i as f32 * 95.0, 32.0), sizes[i])
                    });
                    let mut input = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    input
                        .viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(dpr);
                    let mut out = ctx.run_ui(input, |ui| {
                        for rect in cells {
                            paint_glyph(
                                ui.painter(),
                                rect,
                                SteamGlyph::QuickAccess,
                                GlyphFamily::SteamDeck,
                                style,
                                scale,
                            );
                        }
                    });
                    textures.finish(&mut out);
                    for (i, cell) in cells.iter().enumerate() {
                        let dots: Vec<_> = out
                            .shapes
                            .iter()
                            .filter_map(|shape| {
                                if let Shape::Circle(dot) = &shape.shape {
                                    cell.contains(dot.center).then_some(dot)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        assert_eq!(dots.len(), 3);
                        for dot in &dots {
                            let bounds =
                                Rect::from_center_size(dot.center, vec2(2.0, 2.0) * dot.radius);
                            assert!(dot.radius > 0.0 && cell.expand(0.01).contains_rect(bounds));
                        }
                        if i == 0 {
                            assert!(
                                (dots[1].radius - cell.height() * 0.115).abs() < 0.01,
                                "nominal badge radius changed"
                            );
                        }
                        for pair in dots.windows(2) {
                            let center_gap = pair[1].center.x - pair[0].center.x;
                            assert!(
                                center_gap > pair[0].radius + pair[1].radius,
                                "dots overlap in cell {:?}: centers {}, radii {} + {}",
                                cell.size(),
                                center_gap,
                                pair[0].radius,
                                pair[1].radius
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn touch_then_accepted_pad_repaints_auxiliary_prompts_without_stale_keychord() {
        use egui::{Event, TouchDeviceId, TouchId, TouchPhase};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1350.0, 180.0));
        let ctx = egui::Context::default();
        crate::bigpicture::steam_ui::install_controller_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        // An actual touch event, then an accepted pad edge supplied by the caller.
        let tap = Event::Touch {
            device_id: TouchDeviceId(7),
            id: TouchId(4),
            phase: TouchPhase::Start,
            pos: pos2(33.0, 90.0),
            force: None,
        };
        let touch = HintInputContext::observe(&[tap], |_| false).unwrap();
        assert_eq!(touch, HintInputContext::Touch);
        let chord = SteamGlyph::key_chord("Ctrl+Alt+F10").expect("ASCII chord");
        let label = "Maintenir pour ouvrir les commandes supplémentaires";
        for (mode, connected, dpr, scale) in
            [(touch, 0, 1.42, 1.0), (HintInputContext::Pad, 1, 1.42, 1.5)]
        {
            let pad = effective_steam_pad_mode_for_input(
                ButtonHintMode::Auto,
                false,
                connected,
                Device::Keyboard,
                false,
                mode,
            );
            assert_eq!(pad, connected > 0);
            let live =
                PromptPresentation::capture(pad, true, || (Some(GlyphFamily::SteamDeck), false));
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(dpr);
            let mut occupied = Vec::new();
            let mut out = ctx.run_ui(input, |ui| {
                let p = ui.painter();
                let mut x = 24.0;
                for (press, caption, style) in [
                    (Press::Guide, label, GlyphStyle::PressedFlash),
                    (Press::Start, "", GlyphStyle::FooterLight),
                    (Press::Select, "", GlyphStyle::FooterLight),
                    (Press::QuickAccess, "", GlyphStyle::FooterLight),
                ] {
                    let glyph = if press == Press::Guide && !pad {
                        chord
                    } else {
                        live.glyph(press)
                    };
                    let rect = paint_prompt_item(
                        p,
                        pos2(x, 48.0),
                        glyph,
                        caption,
                        live.family,
                        style,
                        scale,
                    );
                    assert!(
                        (measure_prompt_item(p, glyph, caption, live.family, scale) - rect.width())
                            .abs()
                            < 0.02
                    );
                    x = rect.right() + 3.0;
                    occupied.push(rect);
                }
            });
            textures.finish(&mut out);
            assert_eq!(occupied.len(), 4);
            assert!(occupied.windows(2).all(|p| p[0].right() < p[1].left()));
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                if let Shape::Text(text) = &clipped.shape {
                    texts.push(text.galley.job.text.clone());
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(
                        occupied
                            .iter()
                            .any(|rect| rect.expand(0.04).contains_rect(ink))
                    );
                }
            }
            assert!(texts.contains(&label.to_uppercase()));
            assert_eq!(texts.iter().any(|s| s == "Ctrl+Alt+F10"), !pad);
            assert_eq!(texts.iter().any(|s| s == "STEAM"), pad);
            if pad {
                assert_eq!(
                    [Press::Start, Press::Select, Press::QuickAccess]
                        .map(|press| live.glyph(press)),
                    [SteamGlyph::Menu, SteamGlyph::View, SteamGlyph::QuickAccess]
                );
            }
        }
    }
}
