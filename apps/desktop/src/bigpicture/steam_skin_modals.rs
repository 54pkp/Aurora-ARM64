//! Stage-3 Steam Game Mode skin styling & layout helpers for SteamOS
//! Confirmation & Power Modals (dimmed `#060a0e` 72% scrim backdrop, `#23262e`
//! card surface, `1px` `#3d4450` border, `8px` radius, `#ffffff`/`#0e141b`
//! white-inverted focused pill, `#1a9fff` accent, and `#d94126` destructive /
//! download-warning indicators).

#[cfg(test)]
use egui::{text::LayoutJob, FontId, pos2};
use egui::{Color32, CornerRadius, Painter, Rect, Stroke, StrokeKind};

use super::steam_skin::SpPalette;

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 3.0)
    } else {
        1.0
    }
}

fn rect_is_finite(rect: Rect) -> bool {
    rect.min.x.is_finite()
        && rect.min.y.is_finite()
        && rect.max.x.is_finite()
        && rect.max.y.is_finite()
}

fn corner_radius(r: f32) -> CornerRadius {
    let clamped = if r.is_finite() { r.clamp(0.0, 255.0).round() as u8 } else { 0 };
    CornerRadius::same(clamped)
}

/// Paint wrapped text bounded to `max_rows` lines inside `max_width`.
#[cfg(test)]
fn paint_wrapped(
    painter: &Painter,
    pos: egui::Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
    max_rows: usize,
) -> Rect {
    let mut job = LayoutJob::simple(text.to_owned(), font, color, max_width.max(1.0));
    job.wrap.max_rows = max_rows.max(1);
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let rect = Rect::from_min_size(pos, galley.size());
    painter.galley(pos, galley, color);
    rect
}

/// Visual palette for SteamOS Game Mode confirmation and power modals.
/// Calibrated to verified `sp.css` neutral-grey tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SteamModalPalette {
    /// Dimmed full-screen scrim (`#060a0e` @ 72% alpha = `0xb8`).
    pub backdrop: Color32,
    /// Modal card surface (`#23262e`, `--color-greyneutral-6`).
    pub card_surface: Color32,
    /// Hairline border around the modal card (`#3d4450`, `--color-greyneutral-8`).
    pub card_border: Color32,
    /// Crisp modal header title color (`#ffffff`).
    pub header_text: Color32,
    /// Descriptive modal body copy color (`#b8bcbf`, `--color-greyneutral-12`).
    pub body_text: Color32,
    /// Standard unfocused button surface (`#2d323d`, `--color-greyneutral-7`).
    pub button_fill: Color32,
    /// Standard unfocused button label color (`#ffffff`).
    pub button_text: Color32,
    /// White-inverted focused button pill (`#ffffff`).
    pub button_focused_fill: Color32,
    /// Dark label on white-inverted focused pill (`#0e141b`, `--color-greyneutral-2`).
    pub button_focused_text: Color32,
    /// Primary Steam accent blue (`#1a9fff`, `--color-blue-8`).
    pub accent_blue: Color32,
    /// Destructive action / download-warning accent (`#d94126`).
    pub destructive_accent: Color32,
    /// Recessed control / warning banner well (`#1d1f23`, `--color-greyneutral-5`).
    pub warning_surface: Color32,
    /// Disabled button fill (`#1d1f23`, `--color-greyneutral-5`).
    pub disabled_fill: Color32,
    /// Disabled button text (`#67707b`, `--color-greyneutral-10`).
    pub disabled_text: Color32,
}

impl SteamModalPalette {
    pub(crate) fn steam_deck() -> Self {
        Self {
            backdrop: Color32::from_rgba_unmultiplied(
                SpPalette::GREYNEUTRAL_1.r(),
                SpPalette::GREYNEUTRAL_1.g(),
                SpPalette::GREYNEUTRAL_1.b(),
                0xb8,
            ),
            card_surface: SpPalette::GREYNEUTRAL_6,
            card_border: SpPalette::GREYNEUTRAL_8,
            header_text: SpPalette::HIGH_EMPHASIS,
            body_text: SpPalette::GREYNEUTRAL_12,
            button_fill: SpPalette::GREYNEUTRAL_7,
            button_text: SpPalette::HIGH_EMPHASIS,
            button_focused_fill: SpPalette::FOCUS_BG,
            button_focused_text: SpPalette::FOCUS_INK,
            accent_blue: SpPalette::BLUE_8,
            destructive_accent: SpPalette::DANGER,
            warning_surface: SpPalette::GREYNEUTRAL_5,
            disabled_fill: SpPalette::GREYNEUTRAL_5,
            disabled_text: SpPalette::GREYNEUTRAL_10,
        }
    }
}

impl Default for SteamModalPalette {
    fn default() -> Self {
        Self::steam_deck()
    }
}

/// Paint a centered `#23262e` SteamOS modal shell (`8px` radius, `1px` `#3d4450`
/// border) over the dimmed `#060a0e` 72% scrim scaled by `extent` (`0.0..=1.0`).
pub(crate) fn paint_modal_shell(
    painter: &Painter,
    screen: Rect,
    card_rect: Rect,
    scale: f32,
    extent: f32,
    palette: &SteamModalPalette,
) {
    if !rect_is_finite(screen) || !screen.is_positive() || !rect_is_finite(card_rect) || !card_rect.is_positive() {
        return;
    }
    let s = sanitize_scale(scale);
    let ext = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    let scrim = palette.backdrop.gamma_multiply(ext);
    painter.rect_filled(screen, CornerRadius::ZERO, scrim);
    // Keep partially animated cards inside the same viewport as their scrim.
    // Clip, do not resize: layout and pointer coordinates keep their original origin.
    let clip = painter.clip_rect().intersect(screen);
    if !card_rect.intersect(clip).is_positive() { return; }
    let painter = painter.with_clip_rect(clip);
    let card_r = corner_radius((8.0 * s).min(card_rect.width().min(card_rect.height()) * 0.5));
    painter.rect_filled(card_rect, card_r, palette.card_surface);
    painter.rect_stroke(
        card_rect,
        card_r,
        Stroke::new(1.0 * s, palette.card_border),
        StrokeKind::Inside,
    );
}

/// Build a canonical dark SteamOS Game Mode [`ui::Theme`] derived strictly from
/// [`SpPalette`] tokens while preserving non-palette metadata from `base`.
/// Call ONLY when `ActiveSkin::SteamGameMode` is active; never mutate `app.prefs.theme`.
pub(crate) fn steam_surface_theme(base: &ui::Theme) -> ui::Theme {
    let mut t = base.clone();
    t.dark = true;
    t.bg = SpPalette::GREYNEUTRAL_3;
    t.chrome = SpPalette::GREYNEUTRAL_2;
    t.surface = SpPalette::GREYNEUTRAL_6;
    t.surface_hover = SpPalette::GREYNEUTRAL_7;
    t.raised = SpPalette::GREYNEUTRAL_7;
    t.border = SpPalette::GREYNEUTRAL_8;
    t.text = SpPalette::HIGH_EMPHASIS;
    t.text_dim = SpPalette::GREYNEUTRAL_12;
    t.text_faint = SpPalette::GREYNEUTRAL_11;
    t.accent = SpPalette::BLUE_8;
    t.accent_2 = SpPalette::BLUE_9;
    t.on_accent = SpPalette::FOCUS_INK;
    t.play = SpPalette::PLAY_GREEN;
    t.online = SpPalette::FRIEND_ONLINE;
    t.in_game = SpPalette::FRIEND_IN_GAME;
    t.away = SpPalette::AMBER;
    t.danger = SpPalette::DANGER;
    t.discount = SpPalette::STORE_GREEN;
    t.radius = 4;
    t
}


/// Paint a download-aware warning banner inside a SteamOS modal card.
/// Returns the bounding rect occupied by the banner.
#[cfg(test)]
fn paint_download_warning_banner(
    painter: &Painter,
    rect: Rect,
    text: &str,
    scale: f32,
    palette: &SteamModalPalette,
) -> Rect {
    if !rect_is_finite(rect) || rect.width() <= 0.5 || rect.height() <= 0.5 {
        return rect;
    }
    let s = sanitize_scale(scale);
    let r = corner_radius(4.0 * s);
    painter.rect_filled(rect, r, palette.warning_surface);
    painter.rect_stroke(
        rect,
        r,
        Stroke::new(1.0 * s, palette.destructive_accent.gamma_multiply(0.65)),
        StrokeKind::Inside,
    );
    let bar = Rect::from_min_max(
        rect.min,
        pos2(rect.left() + 3.0 * s, rect.bottom()),
    );
    painter.rect_filled(bar, corner_radius(2.0 * s), palette.destructive_accent);
    let pad_x = 12.0 * s;
    let pad_y = 8.0 * s;
    let _ = paint_wrapped(
        painter,
        pos2(rect.left() + pad_x, rect.top() + pad_y),
        text,
        FontId::proportional(14.0 * s),
        palette.header_text,
        (rect.width() - pad_x * 2.0).max(20.0),
        3,
    );
    rect
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w27_modal_shell_clips_without_moving_card_or_restyling_aurora() {
        let base = ui::Theme::daylight();
        let original = base.clone();
        assert_ne!(steam_surface_theme(&base).surface, base.surface);
        assert_eq!(base, original);
        for s in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let host = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1280.0, 720.0));
            let screen = host.shrink(20.0);
            let card = Rect::from_min_size(screen.min - egui::vec2(30.0, 0.0), egui::vec2(400.0, 220.0));
            let pal = SteamModalPalette::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(host), ..Default::default() }, |ui| {
                paint_modal_shell(ui.painter(), screen, card, s, 1.0, &pal);
            });
            textures.finish(&mut out);
            let fills: Vec<_> = out.shapes.iter().filter(|c| matches!(&c.shape,
                egui::Shape::Rect(r) if r.rect == card && r.fill == pal.card_surface)).collect();
            assert_eq!(fills.len(), 1);
            assert!(screen.contains_rect(fills[0].clip_rect));
        }
    }

    use crate::bigpicture::steam_skin::wcag_contrast_ratio;

    #[test]
    fn modal_palette_matches_sp_css_and_meets_wcag_contrast() {
        let p = SteamModalPalette::steam_deck();
        assert_eq!(p.card_surface, SpPalette::GREYNEUTRAL_6);
        assert_eq!(p.card_border, SpPalette::GREYNEUTRAL_8);
        assert_eq!(p.button_focused_fill, SpPalette::FOCUS_BG);
        assert_eq!(p.button_focused_text, SpPalette::FOCUS_INK);
        assert_eq!(p.accent_blue, SpPalette::BLUE_8);
        assert_eq!(p.destructive_accent, SpPalette::DANGER);

        assert!(wcag_contrast_ratio(p.header_text, p.card_surface) >= 7.0);
        assert!(wcag_contrast_ratio(p.body_text, p.card_surface) >= 4.5);
        assert!(wcag_contrast_ratio(p.button_focused_text, p.button_focused_fill) >= 15.0);
        assert!(wcag_contrast_ratio(p.button_text, p.button_fill) >= 7.0);
    }

    #[test]
    fn modal_shell_and_warning_banner_paint_and_guard_non_finite_inputs() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1280.0, 800.0));
        let card = Rect::from_center_size(screen.center(), egui::vec2(460.0, 320.0));
        let banner = Rect::from_min_size(pos2(card.left() + 24.0, card.top() + 80.0), egui::vec2(412.0, 48.0));
        let palette = SteamModalPalette::steam_deck();

        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let painter = ui.painter();
            paint_modal_shell(painter, screen, card, 1.0, 1.0, &palette);
            let occupied = paint_download_warning_banner(painter, banner, "Download in progress", 1.0, &palette);
            assert_eq!(occupied, banner);
            // Non-finite inputs must not panic.
            paint_modal_shell(painter, Rect::from_min_size(pos2(f32::NAN, 0.0), egui::vec2(100.0, 100.0)), card, f32::NAN, f32::NAN, &palette);
            let _ = paint_download_warning_banner(painter, Rect::ZERO, "ignored", f32::NAN, &palette);
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn steam_surface_theme_overrides_light_aurora_with_wcag_aa_and_preserves_base() {
        let light = ui::Theme::daylight();
        let light_snapshot = light.clone();
        let steam = steam_surface_theme(&light);

        // Base AuroraDefault Light theme is never mutated.
        assert_eq!(light, light_snapshot);
        assert!(!light.dark);

        // Derived SteamGameMode theme is dark and uses canonical SpPalette tokens.
        assert!(steam.dark);
        assert_eq!(steam.bg, SpPalette::GREYNEUTRAL_3);
        assert_eq!(steam.surface, SpPalette::GREYNEUTRAL_6);
        assert_eq!(steam.border, SpPalette::GREYNEUTRAL_8);
        assert_eq!(steam.text, SpPalette::HIGH_EMPHASIS);
        assert_eq!(steam.text_dim, SpPalette::GREYNEUTRAL_12);
        assert_eq!(steam.text_faint, SpPalette::GREYNEUTRAL_11);
        assert_eq!(steam.accent, SpPalette::BLUE_8);
        assert_eq!(steam.on_accent, SpPalette::FOCUS_INK);
        assert_eq!(steam.away, SpPalette::AMBER);
        assert_eq!(steam.danger, SpPalette::DANGER);
        assert_eq!(steam.radius, 4);

        // WCAG AA (>= 4.5:1) contrast on primary dark canvas and elevated modal surface.
        assert!(wcag_contrast_ratio(steam.text, steam.bg) >= 7.0);
        assert!(wcag_contrast_ratio(steam.text, steam.surface) >= 7.0);
        assert!(wcag_contrast_ratio(steam.text_dim, steam.bg) >= 7.0);
        assert!(wcag_contrast_ratio(steam.text_dim, steam.surface) >= 4.5);
        assert!(wcag_contrast_ratio(steam.text_faint, steam.bg) >= 4.5);
        assert!(wcag_contrast_ratio(steam.on_accent, steam.accent) >= 4.5);
        assert!(wcag_contrast_ratio(steam.away, steam.surface) >= 7.0);
    }
}
