//! D03 keyboard dock material & TB-1d-3 SteamOS 1:1 OSK panel shell geometry.
//! Host supplies actual animated panel and backend; this painter never owns
//! keys, hit targets, geometry of the editor or input.

use egui::{Color32, CornerRadius, Painter, Rect, pos2, vec2};

const WASH_DIM: f32 = 0.70;
const WASH_SIGMA_CSS: f32 = 8.0;

/// Official SteamOS 1080p OSK reference DPR (`1353.5 × 761.5 CSS → 1920 × 1080 px`).
pub(crate) const OSK_REFERENCE_DPR: f32 = 1.42;
/// Centered OSK shell width in CSS px (`tb1d3.osk.*` & `osk.default`: `x = 35..1319 CSS`).
pub(crate) const OSK_PANEL_WIDTH_CSS: f32 = 1280.0;
/// Inner key row width in CSS px (`1280 - pad_left(1) - pad_right(3)`).
pub(crate) const OSK_INNER_ROW_WIDTH_CSS: f32 = 1276.0;
/// Shell padding `[top, right, bottom, left]` in CSS px from `tb1d3.osk.*.layout.json`.
pub(crate) const OSK_SHELL_PAD_TOP_CSS: f32 = 3.0;
pub(crate) const OSK_SHELL_PAD_RIGHT_CSS: f32 = 3.0;
pub(crate) const OSK_SHELL_PAD_BOTTOM_CSS: f32 = 1.0;
pub(crate) const OSK_SHELL_PAD_LEFT_CSS: f32 = 1.0;
/// Horizontal inter-key seam in CSS px (`#23262E` panel color showing between caps).
pub(crate) const OSK_KEY_GAP_CSS: f32 = 2.0;
/// Painted keycap height in CSS px (`44.0 CSS = 62.48 px` at `1.42×`).
pub(crate) const OSK_KEY_HEIGHT_CSS: f32 = 44.0;
/// osk.default Row_0..4: each row is 47 CSS, including a 3 CSS vertical seam.
pub(crate) const OSK_ROW_GAP_CSS: f32 = 3.0;
pub(crate) const OSK_ROW_PITCH_CSS: f32 = OSK_KEY_HEIGHT_CSS + OSK_ROW_GAP_CSS;
/// The 44 CSS face is inset 1 CSS from its row top and 2 CSS from its bottom.
pub(crate) const OSK_FIRST_FACE_TOP_CSS: f32 = OSK_SHELL_PAD_TOP_CSS + 1.0;
pub(crate) const OSK_LAST_FACE_BOTTOM_CSS: f32 = OSK_SHELL_PAD_BOTTOM_CSS + 2.0;
/// Standard SteamOS keycap corner radius (`r = 0` square caps).
pub(crate) const OSK_KEY_RADIUS_CSS: f32 = 0.0;
/// Standard 5-row English OSK height in CSS px (`osk.default`, `tb1d3.osk.shift`).
pub(crate) const OSK_STANDARD_HEIGHT_CSS: f32 = OSK_SHELL_PAD_TOP_CSS + 5.0 * OSK_ROW_PITCH_CSS + OSK_SHELL_PAD_BOTTOM_CSS;
/// Top candidate / preview strip height in CSS px (`osk.zh-pinyin`, `tb1d3.osk.symbols*`).
pub(crate) const OSK_CANDIDATE_BAR_HEIGHT_CSS: f32 = 28.0;
/// 5-row OSK height with `28 CSS` Chinese candidate / preview bar (`239 + 28 = 267 CSS`).
pub(crate) const OSK_WITH_CANDIDATE_HEIGHT_CSS: f32 = OSK_STANDARD_HEIGHT_CSS + OSK_CANDIDATE_BAR_HEIGHT_CSS;
/// Emoji picker panel height in CSS px (`tb1d3.osk.emoji`: 47 cat + 3×44 grid + 47 bottom + 4 pad).
pub(crate) const OSK_EMOJI_PANEL_HEIGHT_CSS: f32 = 230.0;
/// OSK panel shell & inter-key seam color (`#23262E`).
pub(crate) const OSK_SHELL_BG: Color32 = Color32::from_rgb(0x23, 0x26, 0x2e);
/// Flanking dark curtain gutter fill (`rgba(0, 0, 0, 0.70)`).
pub(crate) const OSK_GUTTER_BG: Color32 = Color32::from_black_alpha(179);

/// Active SteamOS OSK vertical shell mode (`TB-1d-3` 4+2 states).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamOskPanelMode {
    Standard,
    WithCandidateBar,
    Emoji,
}

impl SteamOskPanelMode {
    pub(crate) const fn height_css(self) -> f32 {
        match self {
            Self::Standard => OSK_STANDARD_HEIGHT_CSS,
            Self::WithCandidateBar => OSK_WITH_CANDIDATE_HEIGHT_CSS,
            Self::Emoji => OSK_EMOJI_PANEL_HEIGHT_CSS,
        }
    }
}

/// Pure `TB-1d-3` OSK shell geometry computed at single logical scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SteamOskPanelLayout {
    pub outer_band: Rect,
    pub shell_rect: Rect,
    pub inner_rect: Rect,
    pub candidate_bar: Option<Rect>,
    pub rows: [Rect; 5],
    pub key_height: f32,
    pub key_gap: f32,
    pub scale: f32,
}

/// Lock standard Steam Game Mode OSK sizing to a single `1.42×` CSS scale on
/// 1080p so `user_scale = 1.3` never double-inflates the keyboard shell.
pub(crate) fn steam_osk_single_css_scale(
    screen: Rect,
    scale: f32,
    pixels_per_point: f32,
) -> f32 {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    if !screen.is_finite()
        || !screen.is_positive()
        || !pixels_per_point.is_finite()
        || pixels_per_point <= 0.0
    {
        return s;
    }
    let unit = (screen.width() / 1920.0).min(screen.height() / 1080.0);
    let reference_css = (unit * OSK_REFERENCE_DPR).max(1.0);
    s.min(reference_css)
}

/// All six utility columns on the official multi-language bottom row have
/// the same 108 CSS px outer pitch (osk.default and osk.zh-pinyin sidecars).
/// Express that pitch relative to the shell width, then subtract the actual
/// renderer seam; the existing host flex algorithm allocates the remaining
/// width to Space while preserving touch floors and narrow-screen behavior.
pub(crate) fn steam_osk_bottom_utility_fraction(row_width: f32, gap: f32) -> f32 {
    if !row_width.is_finite() || row_width <= 0.0 || !gap.is_finite() {
        return 0.0;
    }
    const UTILITY_PITCH_CSS: f32 = 108.0;
    (UTILITY_PITCH_CSS / OSK_PANEL_WIDTH_CSS - gap.max(0.0) / row_width).max(0.0)
}

/// Compute exact `TB-1d-3` SteamOS OSK shell, `28 CSS` candidate bar, and
/// 5 key rows (`h = 44 CSS`, `gap = 2 CSS`, `w = 1280 CSS`, `#23262E`).
pub(crate) fn layout_steam_osk_panel(
    screen: Rect,
    scale: f32,
    mode: SteamOskPanelMode,
    dock_top: bool,
) -> SteamOskPanelLayout {
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    };
    if !screen.is_finite() || !screen.is_positive() {
        return SteamOskPanelLayout {
            outer_band: Rect::NOTHING,
            shell_rect: Rect::NOTHING,
            inner_rect: Rect::NOTHING,
            candidate_bar: None,
            rows: [Rect::NOTHING; 5],
            key_height: 0.0,
            key_gap: 0.0,
            scale: s,
        };
    }
    let total_h = (mode.height_css() * s).min(screen.height());
    let band_y = if dock_top {
        screen.top()
    } else {
        screen.bottom() - total_h
    };
    let outer_band = Rect::from_min_size(pos2(screen.left(), band_y), vec2(screen.width(), total_h));
    let shell_w = (OSK_PANEL_WIDTH_CSS * s).min(screen.width());
    let shell_x = screen.center().x - shell_w * 0.5;
    let shell_rect = Rect::from_min_size(pos2(shell_x, band_y), vec2(shell_w, total_h));

    let pad_l = OSK_SHELL_PAD_LEFT_CSS * s;
    let pad_r = OSK_SHELL_PAD_RIGHT_CSS * s;
    let pad_t = OSK_SHELL_PAD_TOP_CSS * s;
    let pad_b = OSK_SHELL_PAD_BOTTOM_CSS * s;
    let inner_w = (shell_w - pad_l - pad_r).min(OSK_INNER_ROW_WIDTH_CSS * s).max(0.0);
    let inner_h = (total_h - pad_t - pad_b).max(0.0);
    let inner_rect = Rect::from_min_size(pos2(shell_x + pad_l, band_y + pad_t), vec2(inner_w, inner_h));

    let key_gap = OSK_KEY_GAP_CSS * s;
    let key_h = OSK_KEY_HEIGHT_CSS * s;
    let row_pitch = if mode == SteamOskPanelMode::Emoji { OSK_KEY_HEIGHT_CSS + OSK_KEY_GAP_CSS } else { OSK_ROW_PITCH_CSS } * s;

    let (candidate_bar, rows_top) = match mode {
        SteamOskPanelMode::WithCandidateBar => {
            let bar_h = (OSK_CANDIDATE_BAR_HEIGHT_CSS * s).min(inner_h);
            let bar = Rect::from_min_size(inner_rect.min, vec2(inner_w, bar_h));
            (Some(bar), bar.bottom())
        }
        SteamOskPanelMode::Standard | SteamOskPanelMode::Emoji => (None, inner_rect.top()),
    };

    let cap_inset_l = 0.0;
    let cap_inset_r = 0.0 * s;
    let cap_inset_t = if mode == SteamOskPanelMode::Emoji { 0.0 } else { (OSK_FIRST_FACE_TOP_CSS - OSK_SHELL_PAD_TOP_CSS) * s };
    let cap_w = (inner_w - cap_inset_l - cap_inset_r).max(0.0);
    let rows = std::array::from_fn(|i| {
        let y = rows_top + i as f32 * row_pitch + cap_inset_t;
        let max_y = (y + key_h).min(inner_rect.bottom());
        Rect::from_min_max(
            pos2(inner_rect.left() + cap_inset_l, y.min(max_y)),
            pos2(inner_rect.left() + cap_inset_l + cap_w, max_y),
        )
    });

    SteamOskPanelLayout {
        outer_band,
        shell_rect,
        inner_rect,
        candidate_bar,
        rows,
        key_height: key_h,
        key_gap,
        scale: s,
    }
}

/// Paint the `TB-1d-3` OSK outer gutters (`rgba(0,0,0,0.70)`) and centered
/// `1280 CSS` `#23262E` `r = 0` shell backing.
pub(crate) fn paint_steam_osk_shell(p: &Painter, screen: Rect, layout: &SteamOskPanelLayout) {
    if !screen.is_finite()
        || !layout.outer_band.is_finite()
        || !layout.shell_rect.is_finite()
        || !layout.shell_rect.is_positive()
    {
        return;
    }
    paint_osk_wash(p, screen, layout.shell_rect, layout.scale, false, |_, _, _, _| {});
    let clip = layout.shell_rect.intersect(p.clip_rect());
    if clip.is_positive() {
        let radius = CornerRadius::same(OSK_KEY_RADIUS_CSS.max(0.0) as u8);
        p.with_clip_rect(clip)
            .rect_filled(layout.shell_rect, radius, OSK_SHELL_BG);
    }
}

/// Full-width wash follows the visible keyboard band, not the whole screen,
/// fade transition, independent editor or keyboard in another viewport.
pub(crate) fn paint_osk_wash(
    painter: &Painter,
    screen: Rect,
    panel: Rect,
    ui_scale: f32,
    use_backdrop: bool,
    paint_backdrop: impl FnOnce(&Painter, Rect, f32, f32),
) {
    if !screen.is_finite() || !panel.is_finite() {
        return;
    }
    let panel = panel.intersect(screen);
    let clip = painter.clip_rect().intersect(screen);
    if !panel.is_positive() || !clip.is_positive() {
        return;
    }
    let band = Rect::from_min_max(
        pos2(screen.left(), panel.top()), pos2(screen.right(), panel.bottom()),
    );
    if !band.intersect(clip).is_positive() {
        return;
    }
    let p = painter.with_clip_rect(clip);
    if use_backdrop && ui_scale.is_finite() && ui_scale > 0.0 {
        // Backend reads already painted lower pixels before tinting. The
        // host opts in only when the subsequently painted shell is opaque.
        // CSS px become points here; backend alone converts to physical px.
        paint_backdrop(&p, band, WASH_DIM, WASH_SIGMA_CSS * ui_scale);
        return;
    }
    // On a backend without readable lower pixels, or a user-translucent
    // shell, tint only exposed gutters; do not darken the shell twice.
    for (left, right) in [(screen.left(), panel.left()), (panel.right(), screen.right())] {
        let gutter = Rect::from_min_max(pos2(left, panel.top()), pos2(right, panel.bottom()));
        if gutter.intersect(clip).is_positive() {
            p.rect_filled(gutter, 0.0, OSK_GUTTER_BG);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, RawInput, Shape, vec2};

    #[test]
    fn d03_wash_requests_only_visible_band_with_scaled_css_sigma() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(12., 20.), vec2(1354., 762.));
        for top in [true, false] {
            let y = if top { screen.top() - 25. } else { screen.bottom() - 214. };
            let panel = Rect::from_min_size(pos2(47., y), vec2(1284., 239.));
            let clip = screen.shrink(8.);
            let mut called = 0;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_osk_wash(&p, screen, panel, 1.25, true, |p, band, dim, sigma| {
                    called += 1;
                    let panel = panel.intersect(screen);
                    assert_eq!(band.min, pos2(screen.left(), panel.top()));
                    assert_eq!(band.max, pos2(screen.right(), panel.bottom()));
                    assert_eq!(p.clip_rect(), clip);
                    assert_eq!((dim, sigma), (0.70, 10.));
                });
            });
            textures.finish(&mut out);
            assert!(called > 0);
            assert!(!out.shapes.iter().any(|item| matches!(&item.shape, Shape::Rect(r) if r.fill == Color32::from_black_alpha(179))));
        }
    }

    #[test]
    fn d03_fallback_never_double_tints_panel_or_requests_backdrop() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(1354., 762.));
        for y in [0., 523.] {
            let panel = Rect::from_min_size(pos2(37., y), vec2(1280., 239.));
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                paint_osk_wash(p, screen, panel, 1., false, |_, _, _, _| panic!("fallback sampled"));
                paint_osk_wash(p, screen, screen, 1., false, |_, _, _, _| panic!("fallback sampled"));
            });
            textures.finish(&mut out);
            let gutters: Vec<_> = out.shapes.iter().filter_map(|item| match &item.shape {
                Shape::Rect(r) if r.fill == Color32::from_black_alpha(179) => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(gutters.len(), 2);
            assert_eq!(gutters[0].right(), panel.left());
            assert_eq!(gutters[1].left(), panel.right());
            assert!(gutters.iter().all(|r| r.top() == panel.top() && r.bottom() == panel.bottom()));
        }
    }

    #[test]
    fn d03_offscreen_invalid_or_empty_clip_never_requests_backdrop() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0., 0.), vec2(100., 100.));
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let p = ui.painter();
            let hidden = screen.translate(vec2(0., 100.));
            for panel in [Rect::NOTHING, hidden] {
                paint_osk_wash(p, screen, panel, 1., true, |_, _, _, _| panic!("invalid sample"));
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w103_bottom_utility_pitch_matches_official_dom_in_both_layouts() {
        // The same seven-slot row occurs in official QWERTY and Pinyin.
        for mode in [SteamOskPanelMode::Standard, SteamOskPanelMode::WithCandidateBar] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
            let layout = layout_steam_osk_panel(screen, 1.42, mode, false);
            let row = layout.rows[4];
            let gap = layout.key_gap;
            let fraction = steam_osk_bottom_utility_fraction(row.width(), gap);
            let pitch = row.width() * fraction + gap;
            assert!((pitch / row.width() - 108.0 / 1280.0).abs() < 1e-5);
            // Four equal utility pitches to the right of Space. Its official
            // face ends at CSS x=883 (1253.86 physical), within the shell seam.
            assert!((row.right() - 4.0 * pitch - 883.0 * 1.42).abs() < 3.0);
            let css_fraction = steam_osk_bottom_utility_fraction(1276.0, 2.0);
            assert!((fraction - css_fraction).abs() < 1e-5);
        }
    }

    #[test]
    fn w103_bottom_utility_fraction_is_finite_for_narrow_or_invalid_viewports() {
        for (width, gap) in [(0.0, 2.0), (-1.0, 2.0), (f32::NAN, 2.0),
            (100.0, f32::NAN), (1.0, 2.0), (100.0, 100.0)] {
            assert_eq!(steam_osk_bottom_utility_fraction(width, gap), 0.0);
        }
        assert_eq!(steam_osk_bottom_utility_fraction(100.0, -1.0), 108.0 / 1280.0);
        let fraction = steam_osk_bottom_utility_fraction(320.0, 2.0);
        assert!(fraction > 0.0 && fraction < 108.0 / 1280.0);
    }

    #[test]
    fn re5_osk_shell_geometry_matches_1280_css_and_single_142_scale() {
        // 1353.5x761.5 CSS @ 1.0 (DPR 1.42 applied at rasterizer)
        let css_vp = Rect::from_min_size(pos2(0.0, 0.0), vec2(1353.5, 761.5));
        let std_lay = layout_steam_osk_panel(css_vp, 1.0, SteamOskPanelMode::Standard, false);
        assert!((std_lay.shell_rect.width() - 1280.0).abs() < 1e-3);
        assert!((std_lay.shell_rect.height() - 239.0).abs() < 1e-3);
        assert!((std_lay.shell_rect.top() - 522.5).abs() < 1e-3);
        assert!((std_lay.inner_rect.width() - 1276.0).abs() < 1e-3);
        assert!((std_lay.key_height - 44.0).abs() < 1e-3);
        assert!((std_lay.key_gap - 2.0).abs() < 1e-3);
        assert!(std_lay.candidate_bar.is_none());
        assert_eq!(std_lay.rows.map(|r| r.top()), [526.5, 573.5, 620.5, 667.5, 714.5]);
        for row in std_lay.rows {
            assert!((row.height() - 44.0).abs() < 1e-3);
        }
        for pair in std_lay.rows.windows(2) {
            assert!((pair[1].top() - pair[0].bottom() - 3.0).abs() < 1e-3);
        }

        // Chinese Pinyin / Symbols with 28 CSS top candidate bar -> 267 CSS total
        let zh_lay = layout_steam_osk_panel(css_vp, 1.0, SteamOskPanelMode::WithCandidateBar, false);
        assert!((zh_lay.shell_rect.height() - 267.0).abs() < 1e-3);
        assert!((zh_lay.shell_rect.top() - 494.5).abs() < 1e-3);
        let cand = zh_lay.candidate_bar.expect("28 CSS candidate bar");
        assert!((cand.height() - 28.0).abs() < 1e-3);
        assert!((cand.width() - 1276.0).abs() < 1e-3);
        assert!((cand.top() - 497.5).abs() < 1e-3);

        // Emoji mode -> 230 CSS total
        let emoji_lay = layout_steam_osk_panel(css_vp, 1.0, SteamOskPanelMode::Emoji, false);
        assert!((emoji_lay.shell_rect.height() - 230.0).abs() < 1e-3);
        assert!((emoji_lay.shell_rect.top() - 531.5).abs() < 1e-3);

        // Single 1.42x scale eliminates 1.3x double-inflation on 1920x1080 Odin 3
        let odin = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let s = steam_osk_single_css_scale(odin, 1.7665, 1.0);
        assert!((s - 1.42).abs() < 1e-4);
        let px_lay = layout_steam_osk_panel(odin, s, SteamOskPanelMode::Standard, false);
        assert!((px_lay.shell_rect.width() - 1280.0 * 1.42).abs() < 0.1);
        assert!((px_lay.key_height - 44.0 * 1.42).abs() < 0.1);
        assert!((px_lay.key_gap - 2.0 * 1.42).abs() < 0.1);

        // Paint shell verifies #23262E r=0 backing and flanking gutters
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(css_vp), ..Default::default() }, |ui| {
            paint_steam_osk_shell(ui.painter(), css_vp, &std_lay);
        });
        textures.finish(&mut out);
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape,
            Shape::Rect(r) if r.rect == std_lay.shell_rect && r.fill == OSK_SHELL_BG && r.corner_radius == CornerRadius::ZERO
        )));
    }
}
