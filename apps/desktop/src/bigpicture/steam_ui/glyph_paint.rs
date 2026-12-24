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

#[inline]
fn draw_centered_text(p: &Painter, center: Pos2, text: &str, font: FontId, color: Color32) {
    if text.is_empty() {
        return;
    }
    let galley = p.layout_no_wrap(text.to_string(), font, color);
    let rect = Align2::CENTER_CENTER.anchor_size(center, galley.size());
    p.galley(rect.min, galley, color);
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
    scale: f32,
) -> f32 {
    if !height.is_finite() || height <= 0.0 {
        return 0.0;
    }
    let s = sanitize_scale(scale);
    match glyph {
        SteamGlyph::Steam => {
            let label = steam_pill_label(family);
            let font = w::font_bold((height * 0.42).max(6.0));
            (text_width(p, label, font) + height * 0.72).max(height * 1.65)
        }
        SteamGlyph::XboxGuide => height,
        SteamGlyph::XboxStart => height * 1.15,
        SteamGlyph::QuickAccess => height * 1.45,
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
        SteamGlyph::KeyCap(cap) => {
            let font = w::font_bold((height * 0.48).max(6.0));
            let pad = (10.0 * s).max(height * 0.45);
            (text_width(p, cap, font) + pad).max(height)
        }
    }
}

fn paint_playstation_face(p: &Painter, c: Pos2, r: f32, glyph: SteamGlyph, ink: Color32) {
    let sw = (r * 0.21).clamp(1.5, 3.5);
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
    draw_centered_text(p, pos2(rect.center().x, rect.center().y + h * 0.04), label, font, ink);
}

fn paint_dpad(p: &Painter, rect: Rect, horizontal: bool, fill: Color32, ink: Color32) {
    let c = rect.center();
    let size = rect.width().min(rect.height());
    let arm_thick = (size * 0.34).max(2.0);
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

/// Steam Deck's settled Home badges. Other controls keep their ordinary
/// glyphs; flash retains the production style and actions stay in chrome.
pub(crate) fn paint_home_deck_badge(p: &Painter, rect: Rect, glyph: SteamGlyph, s: f32) -> bool {
    let size = rect.width().min(rect.height());
    let c = rect.center();
    let ink = Color32::from_rgb(35, 38, 46);
    match glyph {
        SteamGlyph::FaceConfirm | SteamGlyph::FaceBack => {
            p.circle_filled(c, size * 0.44, Color32::WHITE);
            p.text(c, Align2::CENTER_CENTER,
                if glyph == SteamGlyph::FaceConfirm { "A" } else { "B" },
                FontId::new(13.0 * s, egui::FontFamily::Name("bold".into())), ink);
        }
        SteamGlyph::XboxStart => {
            let pill = Rect::from_center_size(c, vec2(rect.width(), 13.0 * s));
            p.rect_filled(pill, corner_radius(7.0 * s), Color32::WHITE);
            for y in [-2.7, 0.0, 2.7] {
                let row = c + vec2(0.0, y * s);
                p.line_segment([row - vec2(4.3 * s, 0.0), row + vec2(4.3 * s, 0.0)],
                    Stroke::new(1.3 * s, ink));
            }
        }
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
    if !rect_is_finite(rect) {
        return;
    }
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
            draw_centered_text(p, c, steam_pill_label(family), font, ink);
        }
        SteamGlyph::XboxGuide => {
            let r = h.min(w) * 0.5;
            p.circle_filled(c, r, fill);
            // An X across the circular guide badge, made from geometry instead of a font.
            let q = |x, y| c + vec2(r * x, r * y);
            let stroke = Stroke::new((r * 0.16).clamp(1.0, 3.5), ink);
            for sign in [-1.0, 1.0] {
                p.add(Shape::line(vec![
                    q(-0.77 * sign, -0.61), q(-0.48 * sign, -0.44),
                    q(-0.18 * sign, -0.12), q(0.22 * sign, 0.37), q(0.47 * sign, 0.84),
                ], stroke));
            }
        }
        SteamGlyph::QuickAccess => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let dot_r = (h * 0.115).max(1.5);
            let dx = (w * 0.25).min(h * 0.36);
            p.circle_filled(pos2(c.x - dx, c.y), dot_r, ink);
            p.circle_filled(c, dot_r, ink);
            p.circle_filled(pos2(c.x + dx, c.y), dot_r, ink);
        }
        SteamGlyph::XboxStart => {
            let pill = Rect::from_center_size(c, vec2(w, h * 0.60));
            p.rect_filled(pill, corner_radius(pill.height() * 0.5), fill);
            p.add(Shape::convex_polygon(
                vec![c + vec2(-h * 0.09, -h * 0.18),
                     c + vec2(h * 0.13, 0.0),
                     c + vec2(-h * 0.09, h * 0.18)],
                ink, Stroke::NONE,
            ));
        }
        SteamGlyph::Menu => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let bar_w = (w * 0.52).max(4.0);
            let bar_h = (h * 0.095).max(1.5);
            let gap_y = h * 0.21;
            let bar_r = corner_radius(bar_h * 0.5);
            for dy in [-gap_y, 0.0, gap_y] {
                let bar = Rect::from_center_size(pos2(c.x, c.y + dy), vec2(bar_w, bar_h));
                p.rect_filled(bar, bar_r, ink);
            }
        }
        SteamGlyph::View => {
            p.rect_filled(rect, corner_radius(h * 0.5), fill);
            let stroke_w = (h * 0.08).clamp(1.2, 2.5);
            let stroke = Stroke::new(stroke_w, ink);
            let box_w = (h * 0.44).min(w * 0.55);
            let box_h = h * 0.34;
            let shift_x = h * 0.13;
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
                let font = w::font_bold((h * 0.56).max(7.0));
                draw_centered_text(p, c, letter, font, ink);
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
            draw_centered_text(p, c, shoulder_label(glyph, family), font, ink);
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
            p.circle_stroke(c, r * 0.78, Stroke::new(groove_w, ink));
            let (label, font_scale) = match glyph {
                SteamGlyph::LStick => ("L", 0.48),
                SteamGlyph::RStick => ("R", 0.48),
                SteamGlyph::L3 => ("L3", 0.40),
                SteamGlyph::R3 => ("R3", 0.40),
                _ => ("", 0.44),
            };
            draw_centered_text(p, c, label, w::font_bold((h * font_scale).max(6.0)), ink);
        }
        SteamGlyph::DpadHoriz => paint_dpad(p, rect, true, fill, ink),
        SteamGlyph::DpadVert => paint_dpad(p, rect, false, fill, ink),
        SteamGlyph::KeyCap(cap) => {
            let cr = corner_radius((SpMetrics::RADIUS_SM * 2.0 * s).max(2.0).min(h * 0.35));
            p.rect_filled(rect, cr, fill);
            p.rect_stroke(
                rect,
                cr,
                Stroke::new(s.clamp(1.0, 1.5), ink.gamma_multiply(0.32)),
                StrokeKind::Inside,
            );
            let font = w::font_bold((h * 0.48).max(6.0));
            draw_centered_text(p, c, cap, font, ink);
        }
    }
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
        .map_or(0.0, |g| g.size().x);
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
    let label_w = galley.as_ref().map_or(0.0, |g| g.size().x);
    let total_w = if label_w > 0.0 {
        pad_x + glyph_w + gap + label_w + pad_x
    } else {
        pad_x + glyph_w + pad_x
    };
    let item_h = glyph_h + pad_y * 2.0;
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
        let text_pos = Align2::LEFT_CENTER
            .anchor_size(pos2(glyph_rect.right() + gap, pos.y), g.size())
            .min;
        p.galley(text_pos, g, SpPalette::HIGH_EMPHASIS);
    }

    item_rect
}
