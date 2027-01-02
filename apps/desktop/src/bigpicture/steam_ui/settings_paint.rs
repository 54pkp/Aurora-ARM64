//! Paint-only Settings geometry and controls shared by the Steam shell and
//! the fixture rasterizer. Evidence, live values, text and input stay with callers.
use std::sync::atomic::{AtomicBool, Ordering};

use super::{SpPalette, w};
use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, pos2,
    text::{LayoutJob, TextFormat},
    vec2,
};

// This painter is shared with the headless rasterizer, which has no desktop
// crate root. Compile the exact same pure T policy used by accessibility.
#[path = "../system/ui_text_scale.rs"]
mod ui_text_scale;
use self::ui_text_scale::{clamp_ui_text_scale_pct, DEFAULT_UI_TEXT_SCALE_PCT};

pub(crate) const NATIVE_TEXT_SCALE_KEY: &str = "aurora_native_display_text_scale_pct";

/// Keep native T independent of either the responsive viewport unit or
/// Decky's merged zoom/high-contrast projection.
pub(crate) fn publish_native_text_scale(ctx: &egui::Context, pct: u8) {
    let pct = clamp_ui_text_scale_pct(pct);
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique(NATIVE_TEXT_SCALE_KEY), pct));
}

/// A Settings paint sample may not cross an egui pass or viewport. In
/// particular, a discarded pass must not appear in ROOT's render readback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettingsPaintPass {
    viewport: egui::ViewportId,
    frame: u64,
    pass: u64,
    index: usize,
}

impl SettingsPaintPass {
    pub(crate) fn current(ctx: &egui::Context) -> Self {
        Self {
            viewport: ctx.viewport_id(),
            frame: ctx.cumulative_frame_nr(),
            pass: ctx.cumulative_pass_nr(),
            index: ctx.current_pass_index(),
        }
    }
}

fn settings_text_preview_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("aurora-settings-text-preview-pass", ctx.viewport_id()))
}

pub(crate) fn publish_settings_text_preview(ctx: &egui::Context, pct: Option<u8>) {
    let id = settings_text_preview_id(ctx);
    let stamp = SettingsPaintPass::current(ctx);
    ctx.data_mut(|d| {
        if let Some(pct) = pct {
            let pct = clamp_ui_text_scale_pct(pct);
            d.insert_temp(id, (stamp, pct));
        } else {
            d.remove::<(SettingsPaintPass, u8)>(id);
        }
    });
}

pub(crate) fn settings_text_scale_pct(ctx: &egui::Context) -> u8 {
    let stamp = SettingsPaintPass::current(ctx);
    // Resolving this viewport-dependent key re-enters Context::read.
    // Capture it before the data read; do not hold nested Context locks.
    let id = settings_text_preview_id(ctx);
    ctx.data(|d| d.get_temp::<(SettingsPaintPass, u8)>(id))
        .filter(|(at, _)| *at == stamp)
        .map_or_else(|| native_text_scale_pct(ctx), |(_, pct)| pct)
}

type SettingsScaleReadback = (u8, f32, f32, bool);

#[cfg(test)]
mod w19_settings_scale_tests {
    use super::*;

    #[test]
    fn w19_settings_readback_requires_a_nondiscarded_painted_pass() {
        let ctx = egui::Context::default();
        let mut passes = 0;
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            assert_eq!(settings_scale_readback(ctx), None);
            if ctx.current_pass_index() == 0 {
                publish_settings_scale_readback(ctx, Some((130, 1.2, 1.73, true)));
                assert_eq!(settings_scale_readback(ctx), Some((130, 1.2, 1.73, true)));
                ctx.request_discard("discard first Settings paint pass");
                assert_eq!(settings_scale_readback(ctx), None);
            } else {
                publish_settings_scale_readback(ctx, Some((125, 1.0, 1.42, false)));
                assert_eq!(settings_scale_readback(ctx), Some((125, 1.0, 1.42, false)));
            }
            passes += 1;
        }));
        assert_eq!(passes, 2);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            assert_eq!(settings_scale_readback(ctx), None);
            publish_settings_scale_readback(ctx, Some((100, f32::NAN, 1.42, false)));
            assert_eq!(settings_scale_readback(ctx), None);
            publish_settings_scale_readback(ctx, Some((100, 1.0, 1.0, false)));
            publish_settings_scale_readback(ctx, None);
            assert_eq!(settings_scale_readback(ctx), None);
        }));
    }

    #[test]
    fn w50_settings_text_preview_lookup_uses_live_pass_and_clear_without_nested_lock() {
        let ctx = egui::Context::default();
        let mut passes = 0;
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            if ctx.current_pass_index() == 0 {
                publish_native_text_scale(ctx, 125);
                // Real getter with a missing key and the saved-value fallback.
                assert_eq!(settings_text_scale_pct(ctx),125);
                publish_settings_text_preview(ctx,Some(150));
                assert_eq!(settings_text_scale_pct(ctx),150);
                assert_eq!(native_text_scale_pct(ctx),125);
                ctx.request_discard("discard text preview paint pass");
            } else {
                // The same viewport's discarded pass cannot leak its draft.
                assert_eq!(settings_text_scale_pct(ctx),125);
                publish_settings_text_preview(ctx,Some(110));
                assert_eq!(settings_text_scale_pct(ctx),110);
                publish_settings_text_preview(ctx,None);
                assert_eq!(settings_text_scale_pct(ctx),125);
                assert_eq!(native_text_scale_pct(ctx),125);
            }
            passes += 1;
        }));
        assert_eq!(passes,2);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(settings_text_scale_pct(ui.ctx()),125);
        }));
    }

    #[test]
    fn w19_settings_text_preview_is_pass_local_and_preserves_legacy_saved_size() {
        let ctx = egui::Context::default();
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            publish_native_text_scale(ctx, 125);
            assert_eq!(settings_text_scale_pct(ctx), 125);
            for pct in [100, 110, 120, 130, 140, 150] {
                publish_settings_text_preview(ctx, Some(pct));
                assert_eq!(settings_text_scale_pct(ctx), pct);
                assert_eq!(with_text_scale(FontId::proportional(20.0), text_scale_factor(pct)).size,
                    20.0 * (f32::from(pct) / 100.0));
                assert_eq!(native_text_scale_pct(ctx), 125);
            }
            // The shared paint leaf applies the same bounded native policy
            // without mutating the saved value or carrying the preview forward.
            for (requested, expected) in [(0, 100), (99, 100), (151, 150), (255, 150)] {
                publish_settings_text_preview(ctx, Some(requested));
                assert_eq!(settings_text_scale_pct(ctx), expected);
                assert_eq!(with_text_scale(FontId::proportional(20.0), text_scale_factor(requested)).size,
                    20.0 * (f32::from(expected) / 100.0));
                assert_eq!(native_text_scale_pct(ctx), 125);
            }
        }));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(settings_text_scale_pct(ui.ctx()), 125);
        }));
    }

    #[test]
    fn m49g_text_preview_cancel_and_resized_return_repaint_the_category() {
        let ctx = egui::Context::default();
        // The production/headless category uses the bundled UI face, not
        // whatever proportional fallback this egui build happens to install.
        // Make the fixture's fit/elision boundaries independent of that
        // fallback; this does not change any product font or rail geometry.
        let mut fonts = egui::FontDefinitions::empty();
        fonts.font_data.insert(
            "preview-category-inter".into(),
            egui::FontData::from_static(include_bytes!(
                "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
            )).into(),
        );
        fonts.families.insert(
            egui::FontFamily::Proportional, vec!["preview-category-inter".into()],
        );
        ctx.set_fonts(fonts);
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        // At 560 points the real Inter category fits at T100 but not T150.
        // Keep the compact rail, including its regular horizontal clip.
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(560.0, 360.0));
        let label = "Accessibility";
        let paint = |ui: &mut egui::Ui| {
            let screen = ui.ctx().content_rect();
            let measured = launcher_shell_metrics(screen, screen, 2.0, 1.0, 1.0, 1.0)
                .expect("current viewport must supply the shell ruler");
            let scale = measured.rail_scale;
            let rail = Rect::from_min_size(
                screen.min,
                vec2(rail_width(screen.width(), scale), screen.height()),
            );
            let row = rail_row(
                rail,
                screen.top() + 40.0 * scale,
                launcher_rail_row_height(scale, 1.0, 44.0),
            );
            let content = launcher_category_content(row, screen.width(), scale, false);
            let bounds = content.label;
            let painter = ui.painter().with_clip_rect(bounds);
            let galley = launcher_category_galley(
                &painter,
                label,
                FontId::proportional(16.0),
                Color32::WHITE,
                bounds.width(),
                content.ink_scale,
            );
            // Check actual intrinsic width and rendered glyphs, not just
            // the elision flag. Both measurements consume the real atlas.
            let mut natural_job = galley.job.as_ref().clone();
            natural_job.wrap.max_width = f32::INFINITY;
            natural_job.wrap.max_rows = usize::MAX;
            let natural = painter.layout_job(natural_job);
            let sample = (
                galley.job.sections[0].format.font_id.size,
                galley.elided,
                bounds,
                content.ink_scale,
                galley.rows.iter().map(|r| r.glyphs.len()).sum::<usize>(),
                natural.size().x,
            );
            painter.galley(bounds.min, galley, Color32::WHITE);
            sample
        };
        let draw = |screen, frame: &mut dyn FnMut(&mut egui::Ui)| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| frame(ui),
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            out.shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(shape.clip_rect)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let (mut first, mut cancelled) = (None, None);
        let wide_clips = draw(wide, &mut |ui| {
            publish_native_text_scale(ui.ctx(), 100);
            publish_settings_text_preview(ui.ctx(), Some(150));
            first = Some(paint(ui));
            publish_settings_text_preview(ui.ctx(), None);
            cancelled = Some(paint(ui));
            // Another draft is active when the page stops drawing. The
            // later painter must not need an affirmative clear from it.
            publish_settings_text_preview(ui.ctx(), Some(150));
        });
        let first = first.unwrap();
        let cancelled = cancelled.unwrap();
        assert!((first.3 - 1.42).abs() < 0.001);
        assert!((first.0 - 16.0 * 1.42 * 1.5).abs() < 0.001);
        assert!((cancelled.0 - 16.0 * 1.42).abs() < 0.001);
        assert!(!first.1 && !cancelled.1);
        for sample in [first, cancelled] {
            assert_eq!(sample.4, label.chars().count());
            assert!(sample.5 <= sample.2.width(), "wide label must actually fit");
        }
        assert_eq!(wide_clips, [first.2, cancelled.2]);

        let away_clips = draw(narrow, &mut |_| {});
        assert!(
            away_clips.is_empty(),
            "no Settings painter on the away frame"
        );

        let (mut returned, mut manual_min, mut manual_max) = (None, None, None);
        let narrow_clips = draw(narrow, &mut |ui| {
            returned = Some(paint(ui));
            publish_settings_text_preview(ui.ctx(), Some(100));
            manual_min = Some(paint(ui));
            publish_settings_text_preview(ui.ctx(), Some(150));
            manual_max = Some(paint(ui));
        });
        let returned = returned.unwrap();
        let manual_min = manual_min.unwrap();
        let manual_max = manual_max.unwrap();
        assert_eq!(returned.0, 16.0, "the old 150% draft must not repaint");
        assert_eq!(returned.3, 1.0);
        assert_eq!(manual_min, returned);
        assert_eq!(manual_max.0, 24.0);
        assert!(
            !manual_min.1 && manual_max.1,
            "the narrow width must exercise elision"
        );
        assert_eq!(manual_min.4, label.chars().count());
        assert!(manual_min.5 <= manual_min.2.width());
        assert!(manual_max.5 > manual_max.2.width());
        assert!(manual_max.4 < label.chars().count(), "actual narrow glyphs must elide");
        assert!(
            first.2.right() > returned.2.right(),
            "the old rail clip is not reused"
        );
        assert_eq!(narrow_clips, [returned.2, manual_min.2, manual_max.2]);
    }
}

fn scale_readback_id() -> egui::Id {
    egui::Id::new("aurora-settings-painted-scale-pass")
}

pub(crate) fn publish_settings_scale_readback(
    ctx: &egui::Context,
    sample: Option<(u8, f32, f32, bool)>,
) {
    let stamp = SettingsPaintPass::current(ctx);
    if stamp.viewport != egui::ViewportId::ROOT {
        return;
    }
    ctx.data_mut(|data| {
        if let Some(sample) = sample.filter(|&(_, page, css, _)| {
            page.is_finite() && page > 0.0 && css.is_finite() && css > 0.0
        }) {
            data.insert_temp(scale_readback_id(), (stamp, sample));
        } else {
            data.remove::<(SettingsPaintPass, SettingsScaleReadback)>(scale_readback_id());
        }
    });
}

/// Returns this pass's actually painted Settings values, not the saved or
/// drafted preferences. The existing ROOT readback is the only consumer.
pub(crate) fn settings_scale_readback(ctx: &egui::Context) -> Option<(u8, f32, f32, bool)> {
    let stamp = SettingsPaintPass::current(ctx);
    if stamp.viewport != egui::ViewportId::ROOT || ctx.will_discard() {
        return None;
    }
    ctx.data(|data| data.get_temp::<(SettingsPaintPass, SettingsScaleReadback)>(scale_readback_id()))
        .filter(|(at, _)| *at == stamp)
        .map(|(_, sample)| sample)
}

pub(crate) fn native_text_scale_pct(ctx: &egui::Context) -> u8 {
    ctx.data(|data| data.get_temp::<u8>(egui::Id::unique(NATIVE_TEXT_SCALE_KEY)))
        .unwrap_or(DEFAULT_UI_TEXT_SCALE_PCT)
}

pub(crate) fn text_scale_factor(pct: u8) -> f32 {
    f32::from(clamp_ui_text_scale_pct(pct)) / 100.0
}

pub(crate) fn with_text_scale(mut font: FontId, factor: f32) -> FontId {
    font.size *= factor;
    font
}

pub(crate) const CARD_GAP: f32 = 6.0;
pub(crate) const CATEGORY_SCALE: f32 = 1.1;
pub(crate) const CATEGORY_LINE: f32 = 22.0 * CATEGORY_SCALE;
pub(crate) const CATEGORY_BASELINE: f32 = 18.5;
pub(crate) const CATEGORY_TRANSPARENT_BORDER: f32 = 1.40845;
pub(crate) const SECONDARY_BASELINE: f32 = 15.125;
pub(crate) const CALIBRATED_TOP_BAR_CSS: f32 = 40.0;
pub(crate) const CALIBRATED_FOOTER_CSS: f32 = 41.5;
pub(crate) const CALIBRATED_HEADER_TOP_CSS: f32 = 24.0;
pub(crate) const CALIBRATED_HEADER_HEIGHT_CSS: f32 = 28.0;
pub(crate) const CALIBRATED_ROWS_TOP_CSS: f32 = 62.0;

/// Align a calibrated 1.42× launcher Settings view vertically to the painted
/// 40 CSS px top bar and 41.5 CSS px bottom bar while preserving horizontal
/// slide translation (`dx` / `view_settled`) and any larger OSK bottom reserve.
pub(crate) fn calibrated_launcher_view(
    screen: Rect,
    view: Rect,
    frame_scale: f32,
    rail_scale: f32,
) -> Rect {
    if !screen.is_finite()
        || !view.is_finite()
        || !frame_scale.is_finite()
        || !rail_scale.is_finite()
        || frame_scale <= 0.0
        || rail_scale <= 0.0
    {
        return view;
    }
    let cal_top = (screen.top() + CALIBRATED_TOP_BAR_CSS * rail_scale).min(screen.bottom());
    let top = if view.top() > cal_top { cal_top } else { view.top() };
    let cal_bottom = (screen.bottom() - CALIBRATED_FOOTER_CSS * rail_scale).max(top);
    let bottom_reserve = screen.bottom() - view.bottom();
    let max_footer_reserve = (44.0 * frame_scale).max(44.0 * rail_scale) + 2.0;
    let bottom = if view.bottom() < cal_bottom && bottom_reserve <= max_footer_reserve {
        cal_bottom
    } else {
        view.bottom()
    };
    if bottom > top {
        Rect::from_min_max(pos2(view.left(), top), pos2(view.right(), bottom))
    } else {
        view
    }
}

/// Only the caller's current-pass ROOT chrome receipt proves that the
/// incoming view already reserves the painted bands. Do not expand it into
/// the header/footer (or across the keyboard reserve) using a CSS estimate.
/// No receipt retains the historical calibration, including its slide.
pub(crate) fn calibrated_launcher_view_for_root(
    screen: Rect, view: Rect, frame_scale: f32, rail_scale: f32, current_root: Option<f32>,
) -> Rect {
    if current_root.is_some() {
        view
    } else {
        calibrated_launcher_view(screen, view, frame_scale, rail_scale)
    }
}

/// The 1920x1080 System reference has 1353 CSS columns (DPR 1.42).
/// Only cap automatic launcher enlargement: never shrink an already smaller
/// desktop scale or squeeze compact text below its 1x logical size. The caller
/// omits the reference for other skins, in-game and large-text/contrast modes.
pub(crate) fn launcher_page_scale(scale: f32, unit: Option<f32>, zoom: f32, rail_bias: f32) -> f32 {
    let Some(unit) = unit.filter(|u| u.is_finite() && *u > 0.0) else { return scale };
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    scale.min((unit * 1.42 / rail_bias).max(1.0) * zoom)
}

#[derive(Clone, Copy)]
pub(crate) struct LauncherShellMetrics {
    pub(crate) page_scale: f32,
    pub(crate) rail_scale: f32,
}

/// The standard launcher shell (ui_text_scale_pct == 100, non-HC) locks BOTH
/// the left rail AND the right content pane to the same single 1.42× CSS DPR
/// ruler rather than double-magnifying the body with the global Big Picture
/// scale preference (e.g. 1.3×). Accessibility text scaling (>100%),
/// high-contrast, in-game Settings, and AuroraDefault bypass this path.
pub(crate) fn launcher_shell_metrics(
    screen: Rect,
    view: Rect,
    scale: f32,
    pixels_per_point: f32,
    _user_zoom: f32,
    rail_bias: f32,
) -> Option<LauncherShellMetrics> {
    if !screen.is_finite() || !view.is_finite() || !scale.is_finite() || scale <= 0.0
        || !pixels_per_point.is_finite() || pixels_per_point <= 0.0
        || !rail_bias.is_finite() || rail_bias <= 0.0
    {
        return None;
    }
    let visible = screen.intersect(view);
    if !visible.is_positive() {
        return None;
    }
    // A translating page is still the same size: clipping the moving view
    // against the viewport must not resize its rail or body on the way in.
    let rail_unit = (view.width().min(screen.width()) / 1920.0).min(screen.height() / 1080.0);
    let rail_css = (rail_unit * 1.42).max(pixels_per_point.recip());
    let rail_scale = (scale * rail_bias).min(rail_css);
    if !rail_scale.is_finite() || rail_scale <= 0.0 {
        return None;
    }
    let page_scale = (rail_scale / rail_bias).min(scale);
    Some(LauncherShellMetrics { page_scale, rail_scale })
}

/// Capture rows have 22 CSS px of line height and 10 px vertical padding.
/// Native interactive rows additionally keep their absolute touch target.
pub(crate) fn rail_row_height(scale: f32, min_hit: f32) -> f32 {
    (42.0 * scale).max(min_hit)
}

/// In the calibrated launcher layout the native target minimum is physical
/// pixels, not egui points. Preserve legacy point floors on every other path.
pub(crate) fn launcher_rail_row_height(scale: f32, ppp: f32, min_hit_px: f32) -> f32 {
    let min_hit = if ppp.is_finite() && ppp > 0.0 { min_hit_px / ppp } else { min_hit_px };
    rail_row_height(scale, min_hit)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LauncherRailTrace {
    pub(crate) screen: Rect,
    pub(crate) view: Rect,
    pub(crate) ppp: f32,
    pub(crate) egui_zoom: f32,
    pub(crate) user_scale: f32,
    pub(crate) frame_scale: f32,
    pub(crate) page_scale: f32,
    pub(crate) high_contrast: bool,
    pub(crate) text_scale_pct: u8,
    pub(crate) decky_high_contrast: bool,
    pub(crate) fps_high_contrast: bool,
    pub(crate) native_qam: bool,
    pub(crate) launcher_material: bool,
    pub(crate) standard: bool,
    pub(crate) calibrated: bool,
    pub(crate) system_selected: bool,
    pub(crate) rail_scale: f32,
    pub(crate) rail: Rect,
    pub(crate) row_height: f32,
}

fn launcher_rail_view_settled(screen: Rect, view: Rect, ppp: f32) -> bool {
    ppp.is_finite() && ppp > 0.0 && (view.center().x - screen.center().x).abs() * ppp <= 1.0
}

impl LauncherRailTrace {
    pub(crate) fn view_settled(self) -> bool {
        launcher_rail_view_settled(self.screen, self.view, self.ppp)
    }

    // A geometry sample is eligible for correlation with a separate live
    // capture, not proof of pixels, focus, or release acceptance.
    pub(crate) fn reference_frame_candidate(self) -> bool {
        self.standard && self.calibrated && self.system_selected && self.view_settled()
    }
}

#[derive(Default)]
struct RailTraceBudget {
    last: Option<LauncherRailTrace>,
    emitted: u8,
    saw_reference_frame: bool,
}

impl RailTraceBudget {
    fn claim(&mut self, sample: LauncherRailTrace) -> bool {
        let reference = sample.reference_frame_candidate();
        // A slide, different section or accessibility fallback must not use
        // up the last slot before the settled standard System rail is seen.
        if self.emitted >= 8 || self.last == Some(sample)
            || (!self.saw_reference_frame && !reference && self.emitted == 7)
        {
            return false;
        }
        self.last = Some(sample);
        self.emitted += 1;
        self.saw_reference_frame |= reference;
        true
    }
}

/// Only explicitly armed diagnostic processes emit additional geometry.
/// The normal one-time gate receipt contains no titles or identifiers.
pub(crate) fn launcher_rail_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("AURORA_SETTINGS_RAIL_TRACE").as_deref()
        == Some(std::ffi::OsStr::new("1")))
}

fn claim_settled_launcher_rail_trace(first: &AtomicBool, screen: Rect, view: Rect, ppp: f32) -> bool {
    launcher_rail_view_settled(screen, view, ppp) && !first.swap(true, Ordering::Relaxed)
}

/// Emit the ordinary one-shot INFO only once the actual launcher view settles.
/// A transient frame is available only through the bounded diagnostic trace.
pub(crate) fn claim_first_launcher_rail_trace(screen: Rect, view: Rect, ppp: f32) -> bool {
    static FIRST: AtomicBool = AtomicBool::new(false);
    claim_settled_launcher_rail_trace(&FIRST, screen, view, ppp)
}

pub(crate) fn claim_launcher_rail_trace(sample: LauncherRailTrace) -> bool {
    if !launcher_rail_trace_enabled() { return false; }
    static BUDGET: std::sync::Mutex<RailTraceBudget> =
        std::sync::Mutex::new(RailTraceBudget { last: None, emitted: 0, saw_reference_frame: false });
    BUDGET.lock().is_ok_and(|mut budget| budget.claim(sample))
}

pub(crate) fn rail_row(rail: Rect, top: f32, height: f32) -> Rect {
    Rect::from_min_size(pos2(rail.left(), top), vec2(rail.width(), height))
}

/// Steam's measured 20vw column has a CSS minimum; both renderers reserve
/// the native detail-pane budget on compact or magnified screens.
pub(crate) fn rail_width(width: f32, css_scale: f32) -> f32 {
    (width * 0.20).max(240.0 * css_scale).min(width * 0.34)
}

/// PageListItem horizontal padding uses the full logical Settings viewport;
/// a narrow rail caps the inset without changing the focus rectangle.
pub(crate) fn rail_label_inset(rail_width: f32, viewport_width: f32, scale: f32) -> f32 {
    (12.0 * scale + 0.014 * viewport_width.max(0.0)).min(rail_width * 0.22)
}

/// Paint a Settings group separator with the caller's measured center and
/// thickness. Group membership, scrolling and hit areas remain caller-owned.
pub(crate) fn paint_rail_divider(p: &Painter, rail: Rect, y: f32, inset: f32, thickness: f32) {
    if !rail.is_finite() || !rail.is_positive()
        || !y.is_finite() || !inset.is_finite() || inset < 0.0
        || !thickness.is_finite() || thickness <= 0.0
    {
        return;
    }
    let ppp = p.ctx().pixels_per_point();
    let (top, bottom) = if thickness <= 1.05 && ppp.is_finite() && ppp > 1.0 {
        let py = (y * ppp).floor();
        (py / ppp, (py + 1.0) / ppp)
    } else {
        // Native standard launcher passes the CSS ruler (1.42 at 1080p),
        // whereas fractional-DPR capture passes one logical unit. The line
        // should not gain thickness when native has already resolved its DPR.
        let h = if ppp == 1.0 && thickness <= 1.42 { thickness.min(1.0) } else { thickness };
        (y - h * 0.5, y + h * 0.5)
    };
    let line = Rect::from_min_max(
        pos2(rail.left() + inset, top),
        pos2(rail.right() - inset, bottom),
    ).intersect(rail);
    if line.is_positive() && line.intersects(p.clip_rect()) {
        p.rect_filled(line, CornerRadius::ZERO, SpPalette::FIELD_SEPARATOR);
    }
}

pub(crate) fn columns(screen: Rect, rail_width: f32) -> (Rect, Rect) {
    let split = screen.left() + rail_width;
    (
        Rect::from_min_max(screen.min, pos2(split, screen.bottom())),
        Rect::from_min_max(pos2(split, screen.top()), screen.max),
    )
}

fn erfc_approx(x: f32) -> f32 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t * (0.254_829_6
        + t * (-0.284_496_74
            + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let r = poly * (-z * z).exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

// The actual body layout owns the split. Chrome may have a different sizing
// ruler for its glyphs and reserved height, including manual V / independent
// text scale T. Keep those rulers; only the background reuses this paint proof.
#[derive(Clone, Copy)]
struct SettingsBodyColumns {
    pass: SettingsPaintPass,
    screen: Rect,
    ppp: f32,
    split: f32,
}

fn settings_body_columns_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("aurora-settings-body-columns", ctx.viewport_id()))
}

fn adjacent_columns(rail: Rect, pane: Rect) -> bool {
    rail.is_finite() && pane.is_finite() && rail.is_positive() && pane.is_positive()
        && rail.right() == pane.left() && rail.top() == pane.top()
        && rail.bottom() == pane.bottom()
}

/// Publish only the actual painted Settings columns, never a nominal scale.
/// Invalid or clipped-away geometry retires any previous proof on this pass.
pub(crate) fn paint_settings_body_columns(p: &Painter, rail: Rect, pane: Rect) {
    let ctx = p.ctx();
    let screen = ctx.content_rect();
    let ppp = ctx.pixels_per_point();
    let pass = SettingsPaintPass::current(ctx);
    let id = settings_body_columns_id(ctx);
    let visible = adjacent_columns(rail, pane) && screen.is_finite() && screen.is_positive()
        && ppp.is_finite() && ppp > 0.0
        && rail.union(pane).intersect(screen).intersect(p.clip_rect()).is_positive();
    ctx.data_mut(|d| {
        if visible {
            d.insert_temp(id, SettingsBodyColumns { pass, screen, ppp, split: rail.right() });
        } else {
            d.remove::<SettingsBodyColumns>(id);
        }
    });
    paint_columns(p, rail, pane);
}

/// Project the current body split into the actual chrome band. An old pass,
/// another viewport, or changed output/DPR is not a valid paint witness.
/// The caller retains its existing local fallback for independently painted
/// chrome (including the fixture renderer), not a previous-frame split.
pub(crate) fn settings_chrome_columns(
    ctx: &egui::Context, band: Rect, fallback_width: f32,
) -> (Rect, Rect) {
    let pass = SettingsPaintPass::current(ctx);
    let id = settings_body_columns_id(ctx);
    let screen = ctx.content_rect();
    let ppp = ctx.pixels_per_point();
    let proof = ctx.data(|d| d.get_temp::<SettingsBodyColumns>(id))
        .filter(|m| !ctx.will_discard() && m.pass == pass && m.screen == screen && m.ppp == ppp);
    if let Some(m) = proof.filter(|_| band.is_finite() && band.is_positive()) {
        // Clamp only the material to this painted aperture; never move hits,
        // labels, focus, layout or the underlying body split.
        columns(band, (m.split - band.left()).clamp(0.0, band.width()))
    } else {
        columns(band, fallback_width)
    }
}

#[derive(Clone, Copy)]
struct FooterCardSpan {
    pass: SettingsPaintPass,
    screen: Rect,
    ppp: f32,
    x0: f32,
    x1: f32,
    bottom: f32,
}

fn footer_card_span_id(ctx: &egui::Context) -> egui::Id {
    egui::Id::new(("sp_settings_footer_card_span", ctx.viewport_id()))
}

fn record_footer_card_span(p: &Painter, row: Rect) {
    let pass = SettingsPaintPass::current(p.ctx());
    let screen = p.ctx().content_rect();
    let ppp = p.ctx().pixels_per_point();
    let id = footer_card_span_id(p.ctx());
    p.ctx().data_mut(|d| {
        let replace = match d.get_temp::<FooterCardSpan>(id) {
            Some(prev) if prev.pass == pass && prev.screen == screen && prev.ppp == ppp => row.bottom() >= prev.bottom,
            _ => true,
        };
        if replace {
            d.insert_temp(
                id,
                FooterCardSpan {
                    pass, screen, ppp,
                    x0: row.left(),
                    x1: row.right(),
                    bottom: row.bottom(),
                },
            );
        }
    });
}

fn footer_card_span(p: &Painter, rail: Rect, pane: Rect) -> Option<(f32, f32)> {
    let pass = SettingsPaintPass::current(p.ctx());
    let screen = p.ctx().content_rect();
    let ppp = p.ctx().pixels_per_point();
    let id = footer_card_span_id(p.ctx());
    let span = p.ctx().data(|d| d.get_temp::<FooterCardSpan>(id))?;
    if !p.ctx().will_discard() && span.pass == pass && span.screen == screen && span.ppp == ppp
        && span.bottom >= rail.top() - 2.0
        && span.x0 >= pane.left()
        && span.x1 > span.x0
        && span.x1 <= pane.right() + 2.0
    {
        Some((span.x0, span.x1.min(pane.right())))
    } else {
        None
    }
}

/// SteamOS `.BasicFooter` applies a CSS `backdrop-filter: blur(...)` (`sigma ≈ 88 CSS px`
/// = `0.325 * rail.width()`) across the rail (`#2B2D33`), pane (`#1A1C21`), and any
/// scrolling `#23262E` field column reaching the footer beneath `rgba(0,0,0,0.5)`,
/// while body and header seams remain razor-sharp.
fn paint_footer_seam_blur(p: &Painter, rail: Rect, pane: Rect) {
    let split = rail.right();
    let sigma = (rail.width() * 0.325).max(1.0);
    let card = footer_card_span(p, rail, pane);
    let x0 = (split - 2.6 * sigma).max(rail.left());
    let x1 = if card.is_some() {
        pane.right()
    } else {
        (split + 2.6 * sigma).min(pane.right())
    };
    if x1 <= x0 {
        return;
    }
    let steps: usize = if card.is_some() { 64 } else { 24 };
    let [rr, rg, rb, _] = SpPalette::PROPERTIES_NAV_BG.to_array();
    let [pr, pg, pb, _] = SpPalette::PROPERTIES_CONTENT_BG.to_array();
    let [cr, cg, cb, _] = SpPalette::GREYNEUTRAL_6.to_array();
    let mut mesh = egui::Mesh::default();
    let inv_denom = 1.0 / (sigma * std::f32::consts::SQRT_2);
    let cdf_below = |x: f32, edge: f32| (0.5 * erfc_approx((x - edge) * inv_denom)).clamp(0.0, 1.0);
    for i in 0..=steps {
        let frac = i as f32 / steps as f32;
        let x = x0 + (x1 - x0) * frac;
        let w_nav = cdf_below(x, split);
        let w_card = card.map_or(0.0, |(cx0, cx1)| (cdf_below(x, cx1) - cdf_below(x, cx0)).clamp(0.0, 1.0));
        let w_pane = (1.0 - w_nav - w_card).clamp(0.0, 1.0);
        let mix = |nav: u8, bg: u8, cd: u8| -> u8 {
            (f32::from(nav) * w_nav + f32::from(bg) * w_pane + f32::from(cd) * w_card)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        let col = Color32::from_rgb(mix(rr, pr, cr), mix(rg, pg, cg), mix(rb, pb, cb));
        mesh.colored_vertex(pos2(x, rail.top()), col);
        mesh.colored_vertex(pos2(x, rail.bottom()), col);
        if i > 0 {
            let base = ((i - 1) * 2) as u32;
            mesh.add_triangle(base, base + 2, base + 1);
            mesh.add_triangle(base + 1, base + 2, base + 3);
        }
    }
    p.add(egui::Shape::mesh(mesh));
}

/// Flat header/body material; its role is explicit, never inferred from height.
pub(crate) fn paint_columns(p: &Painter, rail: Rect, pane: Rect) {
    p.rect_filled(rail, CornerRadius::ZERO, SpPalette::PROPERTIES_NAV_BG);
    p.rect_filled(pane, CornerRadius::ZERO, SpPalette::PROPERTIES_CONTENT_BG);
}

/// Actual footer aperture: the same horizontal blur covers the full reserved
/// band at any supported scale/text size. Never use a fixed 80pt cutoff.
pub(crate) fn paint_footer_columns(p: &Painter, rail: Rect, pane: Rect) {
    paint_columns(p, rail, pane);
    if adjacent_columns(rail, pane) {
        paint_footer_seam_blur(p, rail, pane);
    }
}

/// Shared Settings top-bar status presentation contract.
/// Default SteamOS Settings extends its two-column rail/content backdrop cleanly
/// to `y = 0` behind the transparent global top bar and NEVER displays wattage
/// (wattage belongs exclusively to the QAM Performance tab).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SettingsTopBarPolicy {
    pub(crate) transparent_backdrop: bool,
    pub(crate) show_gear: bool,
    pub(crate) show_wifi: bool,
    pub(crate) show_battery: bool,
    pub(crate) show_clock: bool,
    pub(crate) show_wattage: bool,
}

impl SettingsTopBarPolicy {
    pub(crate) fn for_surface(steam_launcher: bool, high_contrast: bool, covered: bool) -> Self {
        let transparent_backdrop = steam_launcher && !high_contrast && !covered;
        Self {
            transparent_backdrop,
            show_gear: steam_launcher,
            show_wifi: true,
            show_battery: true,
            show_clock: true,
            show_wattage: false,
        }
    }
}

/// Compute the header-band continuation `(rail_top, pane_top)` directly above
/// `rail` and `pane` up to `screen.top()`, so PagedSettings' two materials
/// (`#2B2D33` / `#1A1C21`) extend behind the transparent global top bar.
pub(crate) fn header_backdrop_columns(
    screen: Rect,
    rail: Rect,
    pane: Rect,
) -> Option<(Rect, Rect)> {
    if !screen.is_finite() || !rail.is_finite() || !pane.is_finite() {
        return None;
    }
    let top = screen.top();
    let bottom = rail.top().min(pane.top()).min(screen.bottom());
    if bottom <= top {
        return None;
    }
    let rail_top = Rect::from_min_max(pos2(rail.left(), top), pos2(rail.right(), bottom));
    let pane_top = Rect::from_min_max(pos2(pane.left(), top), pos2(pane.right(), bottom));
    (rail_top.is_positive() && pane_top.is_positive()).then_some((rail_top, pane_top))
}

/// Paint the two-column Settings material behind the transparent top bar.
pub(crate) fn paint_header_backdrop(p: &Painter, screen: Rect, rail: Rect, pane: Rect) {
    let Some((rail_top, pane_top)) = header_backdrop_columns(screen, rail, pane) else {
        return;
    };
    let clipped = p.with_clip_rect(p.clip_rect().intersect(screen));
    paint_columns(&clipped, rail_top, pane_top);
}

/// Compute the footer-band continuation `(rail_bottom, pane_bottom)` directly
/// below `rail` and `pane` down to `screen.bottom()`, so the shared translucent
/// `rgba(0,0,0,0.50)` bottom bar composites to SteamOS `#151619` (rail) and
/// `#0D0E10`/`#111317` (pane) rather than falling through to `#0E141B` (`#070A0D`).
pub(crate) fn footer_backdrop_columns(
    screen: Rect,
    rail: Rect,
    pane: Rect,
) -> Option<(Rect, Rect)> {
    if !screen.is_finite() || !rail.is_finite() || !pane.is_finite() {
        return None;
    }
    let top = rail.bottom().max(pane.bottom()).max(screen.top());
    let bottom = screen.bottom();
    if bottom <= top {
        return None;
    }
    let rail_bottom = Rect::from_min_max(pos2(rail.left(), top), pos2(rail.right(), bottom));
    let pane_bottom = Rect::from_min_max(pos2(pane.left(), top), pos2(pane.right(), bottom));
    (rail_bottom.is_positive() && pane_bottom.is_positive()).then_some((rail_bottom, pane_bottom))
}

/// Paint the two-column Settings material behind the translucent bottom bar.
pub(crate) fn paint_footer_backdrop(p: &Painter, screen: Rect, rail: Rect, pane: Rect) {
    let Some((rail_bottom, pane_bottom)) = footer_backdrop_columns(screen, rail, pane) else {
        return;
    };
    let clipped = p.with_clip_rect(p.clip_rect().intersect(screen));
    // The body-to-output gap can also include a keyboard/overlay reserve.
    // Continue its flat material here; only the actual chrome bar painter
    // owns the footer blur aperture and may apply the full-height gradient.
    paint_columns(&clipped, rail_bottom, pane_bottom);
}

/// Actual Steam friends-chat #134 radiogroup: adjacent equal-width cells
/// with 6 CSS inset/gap, 33 CSS inner and 45 CSS outer height. Narrow
/// touch targets stack instead of overlapping or becoming too small.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChatFontRadioGeometry {
    pub(crate) row: Rect,
    pub(crate) cells: [Rect;3],
    pub(crate) stacked: bool,
}
pub(crate) fn chat_font_radio_geometry(origin: Pos2, width: f32, scale: f32,
    content_height: f32) -> Option<ChatFontRadioGeometry>
{
    if !origin.x.is_finite() || !origin.y.is_finite() || !width.is_finite()
        || !scale.is_finite() || scale<=0.0 || !content_height.is_finite() { return None; }
    let inset=6.0*scale;
    let gap=6.0*scale;
    let inner=width-2.0*inset;
    let min=44.0;
    if inner<min {return None;}
    let stacked=inner<3.0*min+2.0*gap;
    let cell_w=if stacked {inner} else {(inner-2.0*gap)/3.0};
    let cell_h=(33.0*scale).max(min).max(content_height+8.0*scale);
    let h=2.0*inset+if stacked {3.0*cell_h+2.0*gap} else {cell_h};
    let row=Rect::from_min_size(origin,vec2(width,h));
    let cells=std::array::from_fn(|index| {
        let offset=index as f32;
        let min=origin+if stacked {vec2(inset,inset+offset*(cell_h+gap))}
            else {vec2(inset+offset*(cell_w+gap),inset)};
        Rect::from_min_size(min,vec2(cell_w,cell_h))
    });
    Some(ChatFontRadioGeometry{row,cells,stacked})
}

pub(crate) fn paint_chat_font_radio_cell(p: &Painter, cell: Rect, selected: bool,
    focused: bool, scale: f32) -> Color32
{
    if selected { p.rect_filled(cell,2.0*scale,SpPalette::BLUE_8); }
    if focused {
        p.rect_stroke(cell,2.0*scale,Stroke::new((2.0*scale).max(1.0),SpPalette::FOCUS_BG),egui::StrokeKind::Inside);
    }
    if selected || focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 }
}

#[test]
fn w52_chat_font_radio_geometry_keeps_whole_independent_touch_choices() {
    for (width,scale) in [(1429.9,1.42),(900.0,1.0),(390.0,1.5),(140.0,1.5),(260.0,1.25)] {
        let origin=pos2(48.0,13.0);
        let base=chat_font_radio_geometry(origin,width,scale,0.0).unwrap();
        let long=chat_font_radio_geometry(origin,width,scale,90.0*scale).unwrap();
        for layout in [base,long] {
            for (i,cell) in layout.cells.into_iter().enumerate() {
                assert!(layout.row.contains_rect(cell));
                assert!(cell.width()>=44.0-0.01 && cell.height()>=44.0-0.01);
                assert!(layout.cells.iter().enumerate().all(|(j,other)| i==j || !other.contains(cell.center())));
            }
            assert!(if layout.stacked { layout.cells[0].bottom() < layout.cells[1].top() }
                else { layout.cells[0].right() < layout.cells[1].left() });
        }
    }
    assert!(chat_font_radio_geometry(Pos2::ZERO,20.0,1.0,0.0).is_none());
}

/// Independent focus/hit columns for a real notification event. The same
/// geometry is used for its heading, label and both actual on/off controls.
/// Return None rather than shrinking touch targets on an impossibly narrow pane.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NotificationMatrixGeometry {
    pub(crate) label: Rect,
    pub(crate) cells: [Rect; 2],
}

pub(crate) fn notification_matrix_geometry(row: Rect, scale: f32) -> Option<NotificationMatrixGeometry> {
    if !row.is_finite() || !row.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = row.width();
    let inset = (12.0 * scale).min(width * 0.04);
    let gap = (8.0 * scale).min(width * 0.025);
    let min_label = (48.0 * scale).max(32.0);
    let min_cell = (44.0 * scale).max(44.0);
    // Official #096/#100: 122 CSS center pitch, last center 35 CSS
    // from the row tail. The ink is 38x22 CSS; hit lanes stay larger.
    // Compress the pitch/lanes together only when the actual pane needs it.
    let sound_center = row.right() - (35.0 * scale).max(min_cell * 0.5);
    let label_min_right = row.left() + inset + min_label;
    let lane_space = sound_center - label_min_right - 2.0 * gap;
    let cell_width = (70.0 * scale).max(min_cell).min(lane_space / 1.5);
    if !cell_width.is_finite() || cell_width < min_cell { return None; }
    let half = cell_width * 0.5;
    let max_pitch = sound_center - label_min_right - gap - half;
    let min_pitch = cell_width + gap;
    if max_pitch + 0.01 < min_pitch { return None; }
    let pitch = (122.0 * scale).max(min_pitch).min(max_pitch);
    let sound = Rect::from_min_max(pos2(sound_center - half,row.top()),
        pos2(sound_center + half,row.bottom()));
    let popup_center = sound_center - pitch;
    let popup = Rect::from_min_max(pos2(popup_center - half,row.top()),
        pos2(popup_center + half,row.bottom()));
    let label = Rect::from_min_max(pos2(row.left() + inset,row.top()),
        pos2(popup.left() - gap,row.bottom()));
    (label.is_positive() && label.width() >= min_label - 0.01
        && row.contains_rect(label) && row.contains_rect(popup) && row.contains_rect(sound))
        .then_some(NotificationMatrixGeometry { label, cells: [popup,sound] })
}

/// Independent account delivery cells. The reference has 60-unit column
/// pitch and 22-unit checkbox ink; the entire safe column is a hit target.
/// Narrow unrepresentable geometry falls back to the original labeled rows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AccountNotificationGeometry {
    pub(crate) label: Rect,
    pub(crate) cells: [Rect; 3],
}

pub(crate) fn account_notification_geometry(row: Rect, scale: f32) -> Option<AccountNotificationGeometry> {
    if !row.is_finite() || !row.is_positive() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = row.width();
    let left_inset=(12.0*scale).min(width*0.04);
    let right_inset=(8.0*scale).min(width*0.025);
    let gap = (4.0 * scale).min(width * 0.012);
    let min_label = (48.0 * scale).max(32.0);
    let min_cell = (44.0 * scale).max(44.0);
    let cell_width = ((width-left_inset-right_inset-3.0*gap-min_label)/3.0)
        .min((56.0*scale).max(min_cell));
    if !cell_width.is_finite() || cell_width < min_cell { return None; }
    let right = row.right() - right_inset;
    let cells = std::array::from_fn(|i| {
        let offset = (2 - i) as f32 * (cell_width + gap);
        Rect::from_min_max(pos2(right - offset - cell_width,row.top()),pos2(right-offset,row.bottom()))
    });
    let label = Rect::from_min_max(pos2(row.left()+left_inset,row.top()),pos2(cells[0].left()-gap,row.bottom()));
    (label.is_positive() && label.width() >= min_label-0.01 && row.contains_rect(label)
        && cells.into_iter().all(|cell| row.contains_rect(cell)))
        .then_some(AccountNotificationGeometry { label, cells })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AccountEmailMatrixGeometry {
    pub(crate) label: Rect,
    pub(crate) cells: [Rect; 4],
}
pub(crate) fn account_email_matrix_geometry(row: Rect, scale: f32) -> Option<AccountEmailMatrixGeometry> {
    if !row.is_finite() || !row.is_positive() || !scale.is_finite() || scale <= 0.0 { return None; }
    let width=row.width();
    let left_inset=(12.0*scale).min(width*0.04);
    let right_inset=(8.0*scale).min(width*0.025);
    let gap=(4.0*scale).min(width*0.012);
    let min_label=(48.0*scale).max(32.0);
    let min_cell=(44.0*scale).max(44.0);
    let cell_width=((width-left_inset-right_inset-4.0*gap-min_label)/4.0)
        .min((56.0*scale).max(min_cell));
    if !cell_width.is_finite() || cell_width < min_cell { return None; }
    let right=row.right()-right_inset;
    let cells=std::array::from_fn(|i| {
        let offset=(3-i) as f32*(cell_width+gap);
        Rect::from_min_max(pos2(right-offset-cell_width,row.top()),pos2(right-offset,row.bottom()))
    });
    let label=Rect::from_min_max(pos2(row.left()+left_inset,row.top()),pos2(cells[0].left()-gap,row.bottom()));
    (label.is_positive() && label.width()>=min_label-0.01 && row.contains_rect(label)
        && cells.into_iter().all(|cell| row.contains_rect(cell)))
        .then_some(AccountEmailMatrixGeometry{label,cells})
}

#[test]
fn w52_account_email_matrix_four_columns_keep_original_three_centres() {
    for scale in [1.0,1.25,1.42,1.5] {
        let row=Rect::from_min_size(pos2(10.0,20.0),vec2(1430.0,120.0));
        let old=account_notification_geometry(row,scale).unwrap();
        let new=account_email_matrix_geometry(row,scale).unwrap();
        assert_eq!(&new.cells[1..], &old.cells);
        assert!(new.label.right()<new.cells[0].left());
        for (i,cell) in new.cells.iter().enumerate() {
            assert!(row.contains_rect(*cell)&&cell.width()>=44.0);
            assert!(new.cells.iter().enumerate().all(|(j,other)|i==j||!other.intersects(*cell)));
        }
        assert!((new.cells[1].center().x-new.cells[0].center().x-60.0*scale).abs()<0.01);
        assert!(account_email_matrix_geometry(Rect::from_min_size(pos2(0.,0.),vec2(170.,100.)),scale).is_none());
    }
}

/// Account settings use square checks, not the local audio/pop-up switches.
/// A disabled linked or pending check still displays the observed value.
pub(crate) fn paint_account_notification_checkbox(p: &Painter, cell: Rect, on: bool,
    enabled: bool, scale: f32) -> Rect
{
    let size = (22.0*scale).min(cell.width()).min(cell.height()).max(0.0);
    let r = Rect::from_center_size(cell.center(),vec2(size,size));
    p.rect_filled(r,2.0*scale,SpPalette::GREYNEUTRAL_4);
    if on && r.is_positive() {
        let ink = if enabled { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_10 };
        let point=|x:f32,y:f32|pos2(r.left()+r.width()*x,r.top()+r.height()*y);
        let a=point(0.23,0.52);
        let b=point(0.43,0.73);
        let c=point(0.78,0.27);
        p.line_segment([a,b],Stroke::new((2.5*scale).max(1.0),ink));
        p.line_segment([b,c],Stroke::new((2.5*scale).max(1.0),ink));
    }
    r
}

#[cfg(test)]
#[test]
fn w48_account_notification_geometry_three_disjoint_columns_and_narrow_fallback() {
    for (width,scale) in [(1430.0,1.42),(920.0,1.0),(320.0,1.5),(280.0,1.0)] {
        let row = Rect::from_min_size(pos2(10.0,20.0),vec2(width,110.0));
        let geometry = account_notification_geometry(row,scale).unwrap();
        assert!(row.contains_rect(geometry.label));
        assert!(geometry.label.right()<geometry.cells[0].left());
        for (i,cell) in geometry.cells.into_iter().enumerate() {
            assert!(row.contains_rect(cell) && cell.width()>=44.0);
            assert_eq!(cell.height(),row.height());
            assert!(geometry.cells.iter().enumerate().all(|(j,other)| i==j || !other.contains(cell.center())));
        }
        assert!(geometry.cells[0].right()<geometry.cells[1].left());
        assert!(geometry.cells[1].right()<geometry.cells[2].left());
        if width==1430.0 {
            // Official 60 CSS-unit pitch; 22-unit ink, enlarged hit lane.
            assert!((geometry.cells[1].center().x-geometry.cells[0].center().x-60.0*scale).abs()<0.01);
            assert!((row.right()-geometry.cells[2].center().x-36.0*scale).abs()<0.01);
        }
    }
    assert!(account_notification_geometry(Rect::from_min_size(Pos2::ZERO,vec2(180.0,80.0)),1.5).is_none());
    assert!(account_notification_geometry(Rect::NOTHING,1.0).is_none());
}

#[cfg(test)]
#[test]
fn w46_notification_matrix_columns_are_distinct_touch_targets_at_supported_widths() {
    for (width, scale) in [(1430.0,1.42),(920.0,1.0),(320.0,1.5),(320.0,1.0)] {
        let row = Rect::from_min_size(pos2(12.0,7.0),vec2(width,96.0));
        let geometry = notification_matrix_geometry(row,scale).unwrap();
        let [popup,sound] = geometry.cells;
        assert!(row.contains_rect(geometry.label) && row.contains_rect(popup) && row.contains_rect(sound));
        assert!(geometry.label.right() < popup.left() && popup.right() < sound.left());
        assert!(popup.width() >= 44.0 && sound.width() >= 44.0);
        assert_eq!(popup.height(),row.height());
        assert_eq!(sound.height(),row.height());
    }
    // Header and row use the same measured CSS centers at every viewport.
    for scale in [1.0,1.25,1.42,1.5,1.725,2.07] {
        let row = Rect::from_min_size(pos2(53.25 * scale,7.0),vec2(1007.0 * scale,46.0 * scale));
        let heading = notification_matrix_geometry(
            Rect::from_min_size(row.min,vec2(row.width(),1.0)),scale).unwrap();
        let geometry = notification_matrix_geometry(row,scale).unwrap();
        let [popup,sound] = geometry.cells;
        assert!((sound.center().x - popup.center().x - 122.0 * scale).abs() < 0.01);
        assert!((row.right() - sound.center().x - 35.0 * scale).abs() < 0.01);
        for (head,cell) in heading.cells.into_iter().zip(geometry.cells) {
            assert!((head.center().x - cell.center().x).abs() < 0.01);
            assert!(cell.width() >= (44.0 * scale).max(44.0) - 0.01);
            // Native track ink is verified by the caller's own test;
            // this shared fixture has no desktop crate root.
        }
    }
    let narrow = Rect::from_min_size(Pos2::ZERO,vec2(90.0,48.0));
    assert!(notification_matrix_geometry(narrow,1.0).is_none());
    assert!(notification_matrix_geometry(Rect::NOTHING,1.0).is_none());
    assert!(notification_matrix_geometry(Rect::from_min_size(Pos2::ZERO,vec2(320.0,48.0)),f32::NAN).is_none());
}

#[derive(Clone, Copy)]
pub(crate) struct RowColumn {
    pub(crate) x: f32,
    pub(crate) width: f32,
}

impl RowColumn {
    pub(crate) fn measured(pane: Rect, full_width: f32) -> Self {
        let pad = (full_width * 0.028).min(pane.width() * 0.20);
        let width = (pane.width() - 2.0 * pad).clamp(1.0, 1100.0);
        Self {
            x: pane.center().x - width * 0.5,
            width,
        }
    }

    pub(crate) fn measured_peer(full_width: f32, rail_width: f32, left: f32) -> Self {
        let pane = full_width - rail_width;
        let pad = (full_width * 0.028).min(pane * 0.20);
        let width = (pane - 2.0 * pad).clamp(1.0, 1100.0);
        Self {
            x: left + rail_width + (pane - width) * 0.5,
            width,
        }
    }

    pub(crate) fn row(self, y: f32, height: f32) -> Rect {
        Rect::from_min_size(pos2(self.x, y), vec2(self.width, height))
    }

    /// Lay out the next card in the same semantic scroll flow. This does not
    /// register focus or read any device state.
    pub(crate) fn next(self, cursor: &mut f32, height: f32, gap: f32) -> Rect {
        let row = self.row(*cursor, height);
        *cursor = row.bottom() + gap;
        row
    }

    pub(crate) fn peer(self, top: f32, i: usize, height: f32, gap: f32) -> Rect {
        self.row(top + i as f32 * (height + gap), height)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LauncherCategoryContent {
    pub(crate) icon: Rect,
    pub(crate) label: Rect,
    pub(crate) ink_scale: f32,
}

/// QA45 System/Internet PageListItem: reserve the transparent left border on
/// every row. The 12% scale origin belongs to the inner flex box, not the
/// complete rail. Keep 20/16/22 CSS px icon/font/line-box and the 16px gap.
pub(crate) fn launcher_category_content(
    row: Rect, viewport_width: f32, scale: f32, hot: bool,
) -> LauncherCategoryContent {
    let pad = rail_label_inset(row.width(), viewport_width, scale);
    let border = (CATEGORY_TRANSPARENT_BORDER * scale).min(row.width() * 0.08);
    let inner = (row.width() - border - 2.0 * pad).max(0.0);
    let zoom = if hot { CATEGORY_SCALE } else { 1.0 };
    let ink_scale = scale * zoom;
    let left = row.left() + border + pad - inner * 0.12 * (zoom - 1.0);
    let label_left = (left + 36.0 * ink_scale).min(row.right());
    let label_right = (left + inner * zoom).clamp(label_left, row.right());
    let cy = row.center().y;
    // Align egui's 22 CSS px line-box glyph metrics with Chromium/SteamOS flex
    // half-leading so CJK and Latin category captions sit at the measured center.
    // The active reference's 24 CSS px box places the caption ink one
    // framebuffer row above the old geometric centering; retain idle ink.
    let label_cy = cy - if hot { 1.55 } else { 0.90 } * ink_scale;
    LauncherCategoryContent {
        icon: Rect::from_min_size(pos2(left, cy - 10.0 * ink_scale), vec2(20.0, 20.0) * ink_scale),
        label: Rect::from_min_max(pos2(label_left, label_cy - 11.0 * ink_scale), pos2(label_right, label_cy + 11.0 * ink_scale)),
        ink_scale,
    }
}

/// One bounded line box for both hosts; callers retain their own font family,
/// semantic label recording and input registration.
pub(crate) fn launcher_category_galley(
    p: &Painter, label: &str, mut font: FontId, ink: Color32, width: f32, ink_scale: f32,
) -> std::sync::Arc<egui::Galley> {
    let text_scale = text_scale_factor(settings_text_scale_pct(p.ctx()));
    font.size = 16.0 * ink_scale * text_scale;
    let mut job = LayoutJob::simple(label.to_owned(), font, ink, width.max(1.0));
    for section in &mut job.sections {
        section.format.line_height = Some(22.0 * ink_scale * text_scale);
        section.format.valign = egui::Align::Center;
    }
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

/// The 12% transform origin belongs to descendants, not to the registered hit rectangle.
pub(crate) fn category_x(row: Rect, offset: f32, zoom: f32) -> f32 {
    let origin = row.width() * 0.12;
    row.left() + origin + (offset - origin) * zoom
}

pub(crate) fn unfocused_category_positions(
    row: Rect,
    pad: f32,
    border: f32,
    scale: f32,
) -> (f32, f32) {
    let child_width = (row.width() - border - 2.0 * pad).max(0.0);
    let left = row.left() + border + pad - child_width * 0.12 * (CATEGORY_SCALE - 1.0);
    (
        left + 20.0 * scale * CATEGORY_SCALE * 0.5,
        left + (20.0 + 16.0) * scale * CATEGORY_SCALE,
    )
}

pub(crate) fn paint_category_highlight(p: &Painter, row: Rect, border: f32, focus_width: f32) {
    let area = Rect::from_min_max(row.min + vec2(border, 0.0), row.max);
    if area.is_positive() {
        let active = if focus_width > 0.0 {
            SpPalette::ACTIVE_TAB_BLUE_40
        } else {
            SpPalette::ACTIVE_TAB_BLUE_22
        };
        w::gradient(p, area, active, Color32::TRANSPARENT, true);
    }
    if focus_width > 0.0 {
        let indicator =
            Rect::from_min_size(row.min, vec2(focus_width.min(row.width()), row.height()));
        p.rect_filled(indicator, CornerRadius::ZERO, SpPalette::BLUE_8);
    }
}

pub(crate) fn action_button(row: Rect, inset: f32, width: f32, height: f32) -> Rect {
    Rect::from_min_size(
        pos2(row.right() - inset - width, row.center().y - height * 0.5),
        vec2(width, height),
    )
}

fn radius(r: f32) -> CornerRadius {
    CornerRadius::same(r.round().clamp(0.0, 255.0) as u8)
}

pub(crate) fn paint_card(p: &Painter, row: Rect, focused: bool, scale: f32) {
    if !row.min.is_finite()
        || !row.max.is_finite()
        || !row.is_positive()
        || !row.intersects(p.clip_rect())
    {
        return;
    }
    record_footer_card_span(p, row);
    let fill = if focused {
        SpPalette::SETTINGS_FOCUS_END
    } else {
        SpPalette::GREYNEUTRAL_6
    };
    p.rect_filled(row, radius(2.0 * scale), fill);
}

/// Convert legacy 1.90× reference-unit helpers (`gap1a`/`gap7`/`gap8`) onto
/// the single 1.42× Settings control ruler across every host pixel density.
pub(crate) fn calibrated_gap_unit(control_scale: f32) -> f32 {
    if control_scale.is_finite() && control_scale > 0.0 {
        (control_scale / 1.90).max(0.01)
    } else {
        1.0
    }
}

pub(crate) fn paint_switch_track(p: &Painter, track: Rect, fill: Color32) {
    p.rect_filled(track, radius(track.height() * 0.5), fill);
}

/// Unknown snapshots pass no thumb. A live caller passes the verified
/// (possibly animating) thumb center; geometry never establishes radio state.
pub(crate) fn paint_switch_thumb(p: &Painter, thumb: Option<(Pos2, f32)>, fill: Color32) {
    if let Some((center, r)) = thumb
        && r > 0.0
    {
        // SteamOS `/zoo/toggles`: `box-shadow: 0 0 5px 0 rgba(0,0,0,0.35)`.
        for (spread, alpha) in [(1.30, 5), (1.17, 10), (1.07, 13)] {
            p.circle_filled(center, r * spread, Color32::from_rgba_unmultiplied(0, 0, 0, alpha));
        }
        p.circle_filled(center, r, fill);
    }
}

/// Anonymous appearance only. None/invalid scan is Unknown; zero is a
/// real reported zero, not an assertion that the radio is disconnected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PeerSignal {
    Unknown,
    Zero,
    One,
    Two,
    Three,
    Four,
}

impl PeerSignal {
    pub(crate) fn from_scan_percent(percent: Option<u8>) -> Self {
        match percent {
            Some(0) => Self::Zero,
            Some(1..=19) => Self::One,
            Some(20..=39) => Self::Two,
            Some(40..=69) => Self::Three,
            Some(70..=100) => Self::Four,
            _ => Self::Unknown,
        }
    }

    fn treatment(self, ink: Color32) -> (Color32, Option<usize>) {
        // Center wedge + three arcs are the four marks. Retain the old
        // 40/70 boundaries and split the low range at 20; these are our
        // live presentation bins, not measured reference-network states.
        match self {
            Self::Unknown => {
                let [r, g, b, a] = ink.to_srgba_unmultiplied();
                let alpha = ((u16::from(a) + 2) / 4) as u8;
                (Color32::from_rgba_unmultiplied(r, g, b, alpha), None)
            }
            Self::Zero => (ink, Some(0)),
            Self::One => (ink, Some(1)),
            Self::Two => (ink, Some(2)),
            Self::Three => (ink, Some(3)),
            Self::Four => (ink, Some(4)),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PeerGlyphs {
    pub(crate) security: Option<Rect>,
    pub(crate) signal: Rect,
    pub(crate) strength: PeerSignal,
    pub(crate) signal_ink: Color32,
    pub(crate) row_surface: Color32,
}

impl PeerGlyphs {
    pub(crate) fn paint(self, p: &Painter) {
        if let Some(security) = self.security {
            paint_lock(p, security, SpPalette::GREYNEUTRAL_10, self.row_surface);
        }
        let (ink, marks) = self.strength.treatment(self.signal_ink);
        paint_wireless_geometry(p, self.signal, ink, marks);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Caption {
    pub(crate) font_size: f32,
    pub(crate) line_height: f32,
    pub(crate) baseline: f32,
}

impl Caption {
    fn layout(
        self,
        p: &Painter,
        label: &str,
        mut font: FontId,
        ink: Color32,
        max_width: Option<f32>,
    ) -> std::sync::Arc<egui::Galley> {
        font.size = self.font_size;
        let mut job = LayoutJob::default();
        job.append(
            label,
            0.0,
            TextFormat {
                font_id: font,
                color: ink,
                line_height: Some(self.line_height),
                ..Default::default()
            },
        );
        job.wrap.max_rows = 1;
        if let Some(width) = max_width {
            job.wrap.max_width = width;
            job.wrap.break_anywhere = true;
            job.wrap.overflow_character = Some('…');
        }
        p.layout_job(job)
    }

    pub(crate) fn paint(
        self,
        p: &Painter,
        anchor: Pos2,
        align: Align2,
        label: &str,
        font: FontId,
        ink: Color32,
    ) {
        let galley = self.layout(p, label, font, ink, None);
        if let Some(line) = galley.rows.first()
            && let Some(glyph) = line.row.glyphs.first()
        {
            let x = align.anchor_size(anchor, galley.size()).min.x;
            let y = self.baseline - (line.pos.y + glyph.pos.y);
            p.galley(pos2(x, y), galley, ink);
        }
    }
}

/// SteamOS `/zoo/buttons` focused button drop shadow: `0 4px 4px 0 rgba(0,0,0,0.25)`.
pub(crate) fn paint_button_focus_shadow(p: &Painter, button: Rect, scale: f32) {
    if !button.is_finite() || !button.is_positive() {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    p.rect_filled(
        button.translate(vec2(0.0, 4.0 * s)).expand(2.0 * s),
        radius(4.0 * s),
        Color32::from_rgba_unmultiplied(0, 0, 0, 22),
    );
    p.rect_filled(
        button.translate(vec2(0.0, 3.0 * s)).expand(0.5 * s),
        radius(2.5 * s),
        Color32::from_rgba_unmultiplied(0, 0, 0, 36),
    );
}

/// Paint a standard Settings DialogButton Secondary face (`r = 2 CSS`) and
/// return its foreground ink color: unfocused `rgba(255,255,255,0.15)` /
/// `#DCDEDF`, focused solid `#FFFFFF` + `#23262E` ink + `0 4px 4px` shadow.
pub(crate) fn paint_action_button_face(
    p: &Painter,
    button: Rect,
    focused: bool,
    scale: f32,
) -> Color32 {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (fill, ink) = if focused {
        paint_button_focus_shadow(p, button, s);
        (SpPalette::FOCUS_BG, SpPalette::GREYNEUTRAL_6)
    } else {
        (SpPalette::SURFACE_TRANSLUCENT_15, SpPalette::FIELD_LABEL)
    };
    p.with_clip_rect(button.intersect(p.clip_rect()))
        .rect_filled(button, radius(2.0 * s), fill);
    ink
}

pub(crate) fn paint_secondary_button(
    p: &Painter,
    button: Rect,
    label: &str,
    font: FontId,
    focused: bool,
    baseline: f32,
    scale: f32,
) {
    if !button.is_finite() || !button.is_positive() || !button.intersects(p.clip_rect()) {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let ink = paint_action_button_face(p, button, focused, s);
    let text = text_scale_factor(settings_text_scale_pct(p.ctx()));
    let bounds = button.shrink2(vec2((8.0 * s).min(button.width() * 0.125), 0.0));
    let p = p.with_clip_rect(bounds.intersect(p.clip_rect()));
    let caption = Caption {
        font_size: 16.0 * s * text,
        line_height: 20.0 * s * text,
        baseline: button.top() + 10.0 * s + baseline,
    };
    let galley = caption.layout(&p, label, font, ink, Some(bounds.width()));
    let x = bounds.center().x - galley.size().x * 0.5;
    let Some(line) = galley.rows.first() else { return; };
    let Some(glyph) = line.row.glyphs.first() else { return; };
    // Keep the measured default baseline. Enlarged ink uses the entire existing
    // face height, not the 20 CSS px reference caption band or the hit rectangle.
    let y = if text == 1.0 {
        caption.baseline - (line.pos.y + glyph.pos.y)
    } else {
        bounds.center().y - galley.size().y * 0.5
    };
    p.galley(pos2(x, y), galley, ink);
}

#[test]
fn w52_secondary_caption_scales_and_stays_in_its_existing_face() {
    for scale in [1.0, 1.5] {
        for pct in [100, 150] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 240.0));
            let wide = Rect::from_min_size(pos2(10.0, 10.0), vec2(160.0, 40.0) * scale);
            let narrow = Rect::from_min_size(pos2(10.0, 85.0), vec2(100.0, 40.0) * scale);
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            }, |ui| {
                publish_native_text_scale(ui.ctx(), 100);
                publish_settings_text_preview(ui.ctx(), Some(pct));
                paint_secondary_button(ui.painter(), wide, "Colors", FontId::proportional(16.0 * scale),
                    false, SECONDARY_BASELINE * scale, scale);
                paint_secondary_button(ui.painter(), narrow, "Adjust external display colors",
                    FontId::proportional(16.0 * scale), true, SECONDARY_BASELINE * scale, scale);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let labels: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(label) => Some((shape.clip_rect, label)),
                _ => None,
            }).collect();
            assert_eq!(labels.len(), 2);
            for (((clip, label), button), elided) in labels.into_iter()
                .zip([wide, narrow]).zip([false, true])
            {
                let size = 16.0 * scale * f32::from(pct) / 100.0;
                assert!((label.galley.job.sections[0].format.font_id.size - size).abs() < 0.001);
                assert_eq!(label.galley.elided, elided);
                assert_eq!(label.galley.rows.len(), 1);
                assert!(button.contains_rect(clip));
                assert!(clip.contains_rect(Rect::from_min_size(label.pos, label.galley.size())));
            }
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Rect(rect) if rect.rect == narrow && rect.fill == SpPalette::FOCUS_BG)));
        }
    }
}

pub(crate) fn paint_internet_category(p: &Painter, rect: Rect, ink: Color32) {
    // Use the exact SteamOS 36x36 solid wedge + three thick arcs vector
    // (static category silhouette, no connectivity state).
    paint_wireless_geometry(p, rect, ink, None);
}

// Static category or neutral/known peer arcs from the pinned Settings vector.
pub(crate) fn paint_wireless_geometry(p: &Painter, rect: Rect, ink: Color32, marks: Option<usize>) {
    let u = rect.width().min(rect.height()) / 36.0;
    let center = rect.min + vec2(3.4, 32.7) * u;
    let point = |r: f32, i: usize| {
        let a = std::f32::consts::FRAC_PI_2 * i as f32 / 24.0;
        center + vec2(a.sin(), -a.cos()) * r * u
    };
    let mut wedge = vec![center];
    wedge.extend((0..=24).map(|i| point(7.2, i)));
    let mark_ink = |i| {
        if marks.is_none_or(|n| i < n) { ink } else { ink.gamma_multiply(0.25) }
    };
    p.add(egui::Shape::convex_polygon(wedge, mark_ink(0), Stroke::NONE));
    for (i, radius) in [12.5, 20.0, 27.5].into_iter().enumerate() {
        p.add(egui::Shape::line(
            (0..=24).map(|i| point(radius, i)).collect(),
            Stroke::new(
                4.15 * u,
                mark_ink(i + 1),
            ),
        ));
    }
}

// Observed Lock silhouette (static SteamUI sp.js @14472032/@7345154,
// 36x36 viewBox). No real security bit or action is represented.
pub(crate) fn paint_lock(p: &Painter, rect: Rect, ink: Color32, surface: Color32) {
    let u = rect.width().min(rect.height()) / 36.0;
    let xy = |x: f32, y: f32| rect.min + vec2(x, y) * u;
    // Shackle outer radius 8, inner radius 4, vertical legs.
    let mut shackle = vec![xy(12.0, 16.0)];
    shackle.extend((0..=24).map(|i| {
        let a = std::f32::consts::PI * (1.0 - i as f32 / 24.0);
        xy(18.0 + 6.0 * a.cos(), 10.0 - 6.0 * a.sin())
    }));
    shackle.push(xy(24.0, 16.0));
    p.add(egui::Shape::line(shackle, Stroke::new(4.0 * u, ink)));
    let mut body = vec![xy(6.0, 16.0), xy(30.0, 16.0)];
    body.extend((0..=32).map(|i| {
        let a = std::f32::consts::PI * i as f32 / 32.0;
        xy(18.0 + 12.0 * a.cos(), 22.0 + 12.0 * a.sin())
    }));
    p.add(egui::Shape::convex_polygon(body, ink, Stroke::NONE));
    p.rect_filled(
        Rect::from_min_max(xy(15.8, 21.0), xy(20.2, 26.2)),
        CornerRadius::ZERO,
        surface,
    );
}

/// Shared SteamOS filled/solid Settings left-rail category icons.
/// Used directly by both live Settings (`steam_skin_settings.rs`) and headless
/// `settings_capture.rs` (`HL_DRIFT = 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailIcon {
    System,
    Internet,
    Storage,
    Bluetooth,
    Display,
    Power,
    Audio,
    Controller,
    Keyboard,
    Customization,
    Accessibility,
    Security,
    Notifications,
    FriendsChat,
    Downloads,
    Cloud,
    InGame,
    Compatibility,
    Family,
    RemotePlay,
    GameRecording,
    Home,
    Library,
    Store,
    Account,
}

impl RailIcon {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 25] = [
        Self::System,
        Self::Internet,
        Self::Storage,
        Self::Bluetooth,
        Self::Display,
        Self::Power,
        Self::Audio,
        Self::Controller,
        Self::Keyboard,
        Self::Customization,
        Self::Accessibility,
        Self::Security,
        Self::Notifications,
        Self::FriendsChat,
        Self::Downloads,
        Self::Cloud,
        Self::InGame,
        Self::Compatibility,
        Self::Family,
        Self::RemotePlay,
        Self::GameRecording,
        Self::Home,
        Self::Library,
        Self::Store,
        Self::Account,
    ];

    pub(crate) fn from_category_key(key: &str) -> Option<Self> {
        Some(match key {
            "System" | "General" => Self::System,
            "Internet" => Self::Internet,
            "Storage" => Self::Storage,
            "Bluetooth" => Self::Bluetooth,
            "Display" | "Interface" => Self::Display,
            "Power" => Self::Power,
            "Audio" | "Voice" | "Music" => Self::Audio,
            "Controller" => Self::Controller,
            "Keyboard" => Self::Keyboard,
            "Customization" | "Appearance" => Self::Customization,
            "Accessibility" => Self::Accessibility,
            "Security" | "Security|gap19-title" => Self::Security,
            "Notifications" => Self::Notifications,
            "Friends & Chat" => Self::FriendsChat,
            "Downloads" => Self::Downloads,
            "Cloud" | "Cloud|settings_rail" => Self::Cloud,
            "In Game" | "In-game overlay" => Self::InGame,
            "Compatibility" => Self::Compatibility,
            "Family" => Self::Family,
            "Remote Play" | "Broadcast" => Self::RemotePlay,
            "Game Recording" => Self::GameRecording,
            "Home" => Self::Home,
            "Library" => Self::Library,
            "Store" => Self::Store,
            "Account" => Self::Account,
            _ => return None,
        })
    }
}

fn paint_four_point_star(p: &Painter, center: Pos2, outer: f32, inner: f32, ink: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(center, ink);
    for i in 0..8 {
        let a = std::f32::consts::FRAC_PI_4 * i as f32;
        let r = if i % 2 == 0 { outer } else { inner };
        mesh.colored_vertex(center + vec2(a.cos(), a.sin()) * r, ink);
    }
    for i in 0..8u32 {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 8);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn paint_domed_torso(p: &Painter, cx: f32, top_y: f32, bottom_y: f32, half_w: f32, ink: Color32) {
    let mut pts = Vec::with_capacity(19);
    pts.push(pos2(cx - half_w, bottom_y));
    let h = (bottom_y - top_y).max(0.0);
    for i in 0..=16 {
        let t = std::f32::consts::PI * (1.0 - i as f32 / 16.0);
        pts.push(pos2(cx + half_w * t.cos(), bottom_y - h * t.sin()));
    }
    pts.push(pos2(cx + half_w, bottom_y));
    p.add(egui::Shape::convex_polygon(pts, ink, Stroke::NONE));
}

/// Paint one filled/solid SteamOS Settings rail category glyph inside `rect`.
pub(crate) fn paint_rail_icon(
    p: &Painter,
    rect: Rect,
    icon: RailIcon,
    ink: Color32,
    surface: Color32,
) {
    if !rect.is_finite() || !rect.is_positive() {
        return;
    }
    let side = rect.width().min(rect.height());
    let origin = rect.center() - vec2(side, side) * 0.5;
    let square = Rect::from_min_size(origin, vec2(side, side));
    let u = side / 20.0;
    let xy = |x: f32, y: f32| origin + vec2(x, y) * u;
    let box_fill = |x0, y0, x1, y1, col| {
        p.rect_filled(Rect::from_min_max(xy(x0, y0), xy(x1, y1)), CornerRadius::ZERO, col);
    };
    let line = |width, points: &[(f32, f32)], col| {
        p.add(egui::Shape::line(
            points.iter().map(|&(x, y)| xy(x, y)).collect(),
            Stroke::new(width * u, col),
        ));
    };

    match icon {
        RailIcon::System => {
            let c = xy(10.0, 9.5);
            for i in 0..8 {
                let a = std::f32::consts::FRAC_PI_4 * i as f32;
                let dir = vec2(a.cos(), a.sin());
                let perp = vec2(-dir.y, dir.x);
                let inner_hw = 1.85 * u;
                let outer_hw = 1.45 * u;
                let tooth = vec![
                    c + dir * (5.0 * u) - perp * inner_hw,
                    c + dir * (8.5 * u) - perp * outer_hw,
                    c + dir * (8.5 * u) + perp * outer_hw,
                    c + dir * (5.0 * u) + perp * inner_hw,
                ];
                p.add(egui::Shape::convex_polygon(tooth, ink, Stroke::NONE));
            }
            p.circle_filled(c, 6.25 * u, ink);
            p.circle_filled(c, 3.0 * u, surface);
        }
        RailIcon::Internet => paint_wireless_geometry(p, square, ink, None),
        RailIcon::Storage => {
            p.add(egui::Shape::convex_polygon(
                vec![xy(4.1, 3.0), xy(15.7, 3.0), xy(18.2, 10.5), xy(1.5, 10.5)],
                ink,
                Stroke::NONE,
            ));
            box_fill(1.5, 12.6, 18.2, 17.0, ink);
            box_fill(12.2, 14.0, 13.9, 15.6, surface);
            box_fill(15.5, 14.0, 17.2, 15.6, surface);
        }
        RailIcon::Bluetooth => line(
            2.25,
            &[
                (4.5, 6.0),
                (14.3, 13.8),
                (8.9, 17.8),
                (8.9, 1.8),
                (14.3, 5.8),
                (4.5, 13.5),
            ],
            ink,
        ),
        RailIcon::Display => {
            let screen = Rect::from_min_max(xy(1.1, 3.6), xy(18.8, 15.5));
            p.rect_stroke(screen, CornerRadius::ZERO, Stroke::new(2.2 * u, ink), egui::StrokeKind::Inside);
            p.add(egui::Shape::convex_polygon(
                vec![xy(6.0, 15.5), xy(13.9, 15.5), xy(14.8, 18.7), xy(5.1, 18.7)],
                ink,
                Stroke::NONE,
            ));
        }
        RailIcon::Power => {
            let mut bolt = egui::Mesh::default();
            for (x, y) in [
                (13.3, 1.0),
                (11.6, 7.5),
                (16.5, 7.5),
                (6.8, 17.8),
                (8.7, 10.7),
                (4.6, 10.7),
            ] {
                bolt.colored_vertex(xy(x, y), ink);
            }
            for [a, b, c] in [[0, 1, 5], [1, 4, 5], [1, 2, 4], [2, 3, 4]] {
                bolt.add_triangle(a, b, c);
            }
            p.add(egui::Shape::mesh(bolt));
        }
        RailIcon::Audio => {
            box_fill(0.9, 6.9, 4.4, 13.1, ink);
            p.add(egui::Shape::convex_polygon(
                vec![xy(4.1, 6.9), xy(8.0, 3.3), xy(8.0, 16.7), xy(4.1, 13.1)],
                ink,
                Stroke::NONE,
            ));
            p.circle_filled(xy(11.1, 10.0), 1.1 * u, ink);
            let arc = |radius: f32, span: f32, alpha: f32| {
                let pts = (0..=14)
                    .map(|i| {
                        let a = -span + 2.0 * span * (i as f32 / 14.0);
                        xy(9.0 + radius * a.cos(), 10.0 + radius * a.sin())
                    })
                    .collect();
                p.add(egui::Shape::line(pts, Stroke::new(1.9 * u, ink.gamma_multiply(alpha))));
            };
            arc(5.4, 0.62, 0.72);
            arc(8.6, 0.66, 0.32);
        }
        RailIcon::Controller => {
            // Smooth arched SteamOS gamepad silhouette spanning rows 2.7..15.9 (`28x20` @ 1.42x).
            p.rect_filled(Rect::from_min_max(xy(3.3, 2.7), xy(16.7, 12.6)), radius(2.8 * u), ink);
            p.add(egui::Shape::convex_polygon(
                vec![
                    xy(3.5, 2.8),
                    xy(8.2, 2.8),
                    xy(6.4, 12.3),
                    xy(3.7, 15.9),
                    xy(1.2, 15.9),
                    xy(0.3, 12.2),
                    xy(1.5, 5.4),
                ],
                ink,
                Stroke::NONE,
            ));
            p.add(egui::Shape::convex_polygon(
                vec![
                    xy(11.8, 2.8),
                    xy(16.5, 2.8),
                    xy(18.5, 5.4),
                    xy(19.7, 12.2),
                    xy(18.8, 15.9),
                    xy(16.3, 15.9),
                    xy(13.6, 12.3),
                ],
                ink,
                Stroke::NONE,
            ));
            p.circle_filled(xy(10.0, 17.5), 4.0 * u, surface);
            box_fill(3.3, 6.1, 6.4, 7.3, surface);
            box_fill(4.3, 5.0, 5.4, 8.4, surface);
            for (dx, dy) in [(0.0, -1.45), (0.0, 1.45), (-1.45, 0.0), (1.45, 0.0)] {
                p.circle_filled(xy(15.0 + dx, 6.4 + dy), 0.68 * u, surface);
            }
            p.circle_filled(xy(7.8, 9.6), 1.0 * u, surface);
            p.circle_filled(xy(12.2, 9.6), 1.0 * u, surface);
        }
        RailIcon::Keyboard => {
            // Solid slab (`rows 4.7..14.7`) with 3 fine key rows + centered spacebar.
            box_fill(1.0, 4.7, 19.0, 14.7, ink);
            for y in [6.9, 9.1] {
                for key in 0..7 {
                    let x = 2.6 + 2.18 * key as f32;
                    box_fill(x, y, x + 0.9, y + 0.9, surface);
                }
            }
            box_fill(2.6, 11.5, 4.2, 12.5, surface);
            box_fill(5.5, 11.5, 14.4, 12.5, surface);
            box_fill(15.7, 11.5, 17.3, 12.5, surface);
        }
        RailIcon::Customization => {
            p.circle_filled(xy(9.9, 11.2), 2.35 * u, ink);
            paint_domed_torso(p, xy(9.9, 0.0).x, xy(0.0, 15.3).y, xy(0.0, 19.2).y, 4.4 * u, ink);
            paint_four_point_star(p, xy(13.8, 4.3), 2.65 * u, 1.05 * u, ink);
            paint_four_point_star(p, xy(3.8, 7.4), 1.95 * u, 0.78 * u, ink);
            paint_four_point_star(p, xy(16.6, 11.2), 1.65 * u, 0.65 * u, ink);
        }
        RailIcon::Accessibility => {
            // Exact `r = 7.45u` ring centered at `(9.9, 9.5)` matching official Accessibility silhouette.
            p.circle_stroke(xy(9.9, 9.5), 7.45 * u, Stroke::new(1.55 * u, ink));
            p.circle_filled(xy(9.9, 5.2), 1.35 * u, ink);
            line(1.6, &[(5.2, 7.9), (9.9, 8.0), (14.6, 7.9)], ink);
            line(1.95, &[(9.9, 7.9), (9.9, 11.4)], ink);
            line(1.6, &[(7.7, 14.7), (9.9, 11.1), (12.1, 14.7)], ink);
        }
        RailIcon::Security => paint_lock(p, square.translate(vec2(0.0, -0.5 * u)), ink, surface),
        RailIcon::Notifications => {
            p.circle_filled(xy(9.9, 10.1), 8.3 * u, ink);
            // Tapered exclamation bar + bold dot matching official SteamOS Notifications glyph.
            p.add(egui::Shape::convex_polygon(
                vec![xy(8.3, 4.8), xy(11.5, 4.8), xy(10.9, 11.1), xy(8.9, 11.1)],
                surface,
                Stroke::NONE,
            ));
            p.circle_filled(xy(9.9, 14.0), 1.55 * u, surface);
        }
        RailIcon::FriendsChat => {
            // Left person in foreground + slightly higher right person behind (`26x22` @ 1.42x).
            p.circle_filled(xy(14.3, 4.5), 2.35 * u, ink);
            paint_domed_torso(p, xy(14.3, 0.0).x, xy(0.0, 9.0).y, xy(0.0, 16.0).y, 4.3 * u, ink);
            paint_domed_torso(p, xy(5.8, 0.0).x, xy(0.0, 9.4).y, xy(0.0, 17.1).y, 4.9 * u, surface);
            p.circle_filled(xy(5.8, 5.3), 2.35 * u, ink);
            paint_domed_torso(p, xy(5.8, 0.0).x, xy(0.0, 10.0).y, xy(0.0, 17.0).y, 4.6 * u, ink);
        }
        RailIcon::Downloads => {
            box_fill(8.9, 1.3, 10.9, 9.8, ink);
            line(2.2, &[(5.3, 6.2), (9.9, 10.8), (14.5, 6.2)], ink);
            box_fill(1.1, 12.8, 3.6, 17.8, ink);
            box_fill(16.3, 12.8, 18.8, 17.8, ink);
            box_fill(1.1, 15.4, 18.8, 17.8, ink);
        }
        RailIcon::Cloud => {
            p.rect_filled(Rect::from_min_max(xy(1.8, 9.9), xy(18.2, 16.3)), radius(2.8 * u), ink);
            p.circle_filled(xy(5.6, 10.9), 3.6 * u, ink);
            p.circle_filled(xy(10.4, 7.3), 4.6 * u, ink);
            p.circle_filled(xy(15.0, 11.1), 3.2 * u, ink);
            // Crisp up/down sync arrow cutouts matching official SteamOS Cloud rail glyph.
            box_fill(7.6, 9.1, 8.8, 14.3, surface);
            p.add(egui::Shape::convex_polygon(
                vec![xy(6.3, 10.3), xy(8.2, 7.7), xy(10.1, 10.3)],
                surface,
                Stroke::NONE,
            ));
            box_fill(11.6, 8.3, 12.8, 13.3, surface);
            p.add(egui::Shape::convex_polygon(
                vec![xy(10.3, 12.3), xy(12.2, 14.9), xy(14.1, 12.3)],
                surface,
                Stroke::NONE,
            ));
        }
        RailIcon::InGame => {
            // Display frame with lower-right controller overlay silhouette.
            let frame = Rect::from_min_max(xy(1.2, 2.9), xy(16.6, 13.9));
            p.rect_stroke(frame, radius(1.2 * u), Stroke::new(1.9 * u, ink), egui::StrokeKind::Inside);
            p.rect_filled(Rect::from_min_max(xy(7.8, 8.9), xy(19.2, 17.3)), radius(2.2 * u), surface);
            p.rect_filled(Rect::from_min_max(xy(8.8, 9.9), xy(18.6, 15.7)), radius(1.8 * u), ink);
            p.circle_filled(xy(11.1, 12.8), 0.78 * u, surface);
            p.circle_filled(xy(16.2, 12.8), 0.78 * u, surface);
        }
        RailIcon::Compatibility => {
            // Neutral solid circular compatibility-tool badge (non-trademark vector).
            let c = xy(10.0, 10.0);
            p.circle_filled(c, 8.1 * u, ink);
            p.circle_filled(c, 4.6 * u, surface);
            for i in 0..6 {
                let a = std::f32::consts::FRAC_PI_3 * i as f32;
                let dir = vec2(a.cos(), a.sin());
                let perp = vec2(-dir.y, dir.x);
                let tooth = vec![
                    c + dir * (3.2 * u) - perp * (1.25 * u),
                    c + dir * (5.6 * u) - perp * (0.95 * u),
                    c + dir * (5.6 * u) + perp * (0.95 * u),
                    c + dir * (3.2 * u) + perp * (1.25 * u),
                ];
                p.add(egui::Shape::convex_polygon(tooth, ink, Stroke::NONE));
            }
            p.circle_filled(c, 3.3 * u, ink);
            p.circle_filled(c, 1.5 * u, surface);
        }
        RailIcon::Family => {
            // 3-person group matching 3x zoomed SteamOS Family glyph: taller flanking adults + shorter center child.
            p.circle_filled(xy(4.8, 4.8), 2.25 * u, ink);
            paint_domed_torso(p, xy(4.8, 0.0).x, xy(0.0, 9.0).y, xy(0.0, 16.2).y, 3.5 * u, ink);
            p.circle_filled(xy(15.2, 4.8), 2.25 * u, ink);
            paint_domed_torso(p, xy(15.2, 0.0).x, xy(0.0, 9.0).y, xy(0.0, 16.2).y, 3.5 * u, ink);
            p.circle_filled(xy(10.0, 9.4), 1.95 * u, ink);
            paint_domed_torso(p, xy(10.0, 0.0).x, xy(0.0, 13.2).y, xy(0.0, 17.4).y, 3.5 * u, ink);
        }
        RailIcon::RemotePlay => {
            // Screen frame with cast/stream arcs in bottom-left corner.
            let frame = Rect::from_min_max(xy(1.2, 3.4), xy(18.6, 16.0));
            p.rect_stroke(frame, radius(1.2 * u), Stroke::new(1.9 * u, ink), egui::StrokeKind::Inside);
            box_fill(0.8, 8.6, 9.2, 16.8, surface);
            let corner = xy(1.8, 16.0);
            p.circle_filled(corner, 1.35 * u, ink);
            for rad in [3.6, 6.4] {
                let pts = (0..=14)
                    .map(|i| {
                        let a = std::f32::consts::FRAC_PI_2 * (i as f32 / 14.0);
                        corner + vec2(a.sin(), -a.cos()) * rad * u
                    })
                    .collect();
                p.add(egui::Shape::line(pts, Stroke::new(1.6 * u, ink)));
            }
        }
        RailIcon::GameRecording => {
            // Square solid REC badge matching 3x zoomed SteamOS Game Recording rail silhouette.
            p.rect_filled(Rect::from_min_max(xy(0.9, 1.7), xy(19.1, 18.1)), radius(1.4 * u), ink);
            // Crisp geometric R-E-C cutouts centered vertically (`y = 6.0..13.4`).
            box_fill(2.9, 6.0, 4.3, 13.4, surface);
            box_fill(4.3, 6.0, 6.5, 7.4, surface);
            box_fill(4.3, 9.3, 6.3, 10.6, surface);
            box_fill(5.6, 6.8, 7.0, 9.9, surface);
            line(1.35, &[(5.1, 10.2), (6.9, 13.3)], surface);
            box_fill(8.4, 6.0, 9.8, 13.4, surface);
            box_fill(9.8, 6.0, 12.2, 7.3, surface);
            box_fill(9.8, 9.2, 11.7, 10.5, surface);
            box_fill(9.8, 12.1, 12.2, 13.4, surface);
            box_fill(13.6, 6.0, 15.0, 13.4, surface);
            box_fill(15.0, 6.0, 17.2, 7.3, surface);
            box_fill(15.0, 12.1, 17.2, 13.4, surface);
        }
        RailIcon::Home => {
            p.add(egui::Shape::convex_polygon(
                vec![xy(10.0, 2.0), xy(18.4, 9.4), xy(1.6, 9.4)],
                ink,
                Stroke::NONE,
            ));
            box_fill(2.8, 8.8, 17.2, 17.4, ink);
            box_fill(7.4, 12.0, 12.6, 17.4, surface);
        }
        RailIcon::Library => {
            // 2×2 solid square grid matching official SteamOS Library icon.
            for (x0, y0) in [(2.6, 2.6), (11.0, 2.6), (2.6, 11.0), (11.0, 11.0)] {
                p.rect_filled(Rect::from_min_max(xy(x0, y0), xy(x0 + 6.4, y0 + 6.4)), radius(1.0 * u), ink);
            }
        }
        RailIcon::Store => {
            // Tilted solid price-tag polygon with circular punch hole.
            p.add(egui::Shape::convex_polygon(
                vec![
                    xy(2.8, 3.0),
                    xy(10.2, 3.0),
                    xy(17.6, 10.4),
                    xy(10.6, 17.4),
                    xy(3.0, 10.0),
                ],
                ink,
                Stroke::NONE,
            ));
            p.circle_filled(xy(6.7, 6.7), 1.45 * u, surface);
        }
        RailIcon::Account => {
            p.circle_filled(xy(10.0, 6.8), 3.1 * u, ink);
            paint_domed_torso(p, xy(10.0, 0.0).x, xy(0.0, 11.0).y, xy(0.0, 17.4).y, 6.2 * u, ink);
        }
    }
}

/// Return the rail surface color directly beneath an icon (`x ≈ 60px`) so
/// icon cutouts (gear center, keyhole, notification `!`, gamepad buttons)
/// blend seamlessly on idle, selected, and focused rows alike.
pub(crate) fn rail_icon_surface(selected: bool, focused: bool) -> Color32 {
    if focused {
        Color32::from_rgb(37, 85, 122)
    } else if selected {
        Color32::from_rgb(40, 68, 92)
    } else {
        SpPalette::PROPERTIES_NAV_BG
    }
}

/// SteamOS `SettingsDialogSubHeader` band (`36 CSS px` box, `18 CSS px` top gap
/// after a preceding `6 CSS px` card gap, `#DCDEDF` `16 CSS px` medium, zero underline).
pub(crate) fn section_subheader_rect(origin: Pos2, width: f32, scale: f32, first_under_title: bool) -> Rect {
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let top_gap = if first_under_title { 0.0 } else { 18.0 * s };
    Rect::from_min_size(origin + vec2(0.0, top_gap), vec2(width.max(0.0), 36.0 * s))
}

/// Paint a SteamOS `SettingsDialogSubHeader` label (`16 CSS px` medium `#DCDEDF`,
/// aligned `-0.5 CSS px` above box center to match Chromium/SteamOS half-leading,
/// with zero divider underline).
pub(crate) fn paint_section_subheader(
    p: &Painter,
    rect: Rect,
    title: &str,
    font: FontId,
    scale: f32,
) {
    if !rect.is_finite() || !rect.is_positive() || !rect.intersects(p.clip_rect()) {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mut job = LayoutJob::simple(title.to_owned(), font, SpPalette::FIELD_LABEL, rect.width().max(1.0));
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let galley = p.layout_job(job);
    let cy = rect.center().y - 0.5 * s;
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.galley(pos2(rect.left(), cy - galley.size().y * 0.5), galley, SpPalette::FIELD_LABEL);
}

/// Paint the SteamOS Storage segmented usage bar (`8 CSS px` = `11.4px @ 1.42x`,
/// `#3D4450` free track, `2 CSS px` outer radius, crisp flush category segments).
pub(crate) fn paint_storage_bar(
    p: &Painter,
    rect: Rect,
    segments: &[(f32, Color32)],
    scale: f32,
) {
    if !rect.is_finite() || !rect.is_positive() || !rect.intersects(p.clip_rect()) {
        return;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let outer_r = radius((2.0 * s).min(rect.height() * 0.5));
    let clipped = p.with_clip_rect(rect.intersect(p.clip_rect()));
    clipped.rect_filled(rect, outer_r, SpPalette::GREYNEUTRAL_8);
    let mut x = rect.left();
    for (idx, &(frac, color)) in segments.iter().enumerate() {
        let f = if frac.is_finite() { frac.clamp(0.0, 1.0) } else { 0.0 };
        let w = (rect.width() * f).min(rect.right() - x).max(0.0);
        if w >= 0.5 {
            let seg = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
            let touches_right = seg.right() >= rect.right() - 0.5;
            let cr = CornerRadius {
                nw: if idx == 0 { outer_r.nw } else { 0 },
                sw: if idx == 0 { outer_r.sw } else { 0 },
                ne: if touches_right { outer_r.ne } else { 0 },
                se: if touches_right { outer_r.se } else { 0 },
            };
            clipped.rect_filled(seg, cr, color);
            x += w;
        }
    }
}

/// Convenience dispatch by Settings catalog key for shared callers.
pub(crate) fn paint_rail_icon_by_key(
    p: &Painter,
    rect: Rect,
    key: &str,
    ink: Color32,
    surface: Color32,
) -> bool {
    let Some(icon) = RailIcon::from_category_key(key) else {
        return false;
    };
    paint_rail_icon(p, rect, icon, ink, surface);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_signal_tiers_distinguish_reported_zero_from_unknown() {
        for (sample, tier) in [
            (None, PeerSignal::Unknown),
            (Some(0), PeerSignal::Zero),
            (Some(1), PeerSignal::One), (Some(19), PeerSignal::One),
            (Some(20), PeerSignal::Two), (Some(39), PeerSignal::Two),
            (Some(40), PeerSignal::Three), (Some(69), PeerSignal::Three),
            (Some(70), PeerSignal::Four), (Some(100), PeerSignal::Four),
            (Some(101), PeerSignal::Unknown), (Some(255), PeerSignal::Unknown),
        ] {
            assert_eq!(PeerSignal::from_scan_percent(sample), tier);
        }
    }

    #[test]
    fn peer_signal_changes_ink_for_zero_to_four_marks_not_geometry() {
        use egui::epaint::ColorMode;
        let ctx = egui::Context::default();
        let slot = Rect::from_min_size(pos2(10.0, 8.0), vec2(24.0, 24.0));
        let ink = SpPalette::FIELD_LABEL;
        let [r, g, b, _] = ink.to_array();
        let neutral = Color32::from_rgba_unmultiplied(r, g, b, 64);
        let paint_paths = |strength| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(80.0, 64.0))),
                    ..Default::default()
                },
                |ui| PeerGlyphs {
                    security: None, signal: slot, strength, signal_ink: ink,
                    row_surface: SpPalette::GREYNEUTRAL_6,
                }.paint(ui.painter()),
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            out.shapes.into_iter().filter_map(|item| match item.shape {
                egui::Shape::Path(path) => Some(path), _ => None
            }).collect::<Vec<_>>()
        };
        let unknown = paint_paths(PeerSignal::Unknown);
        assert_eq!(unknown.len(), 4);
        assert_eq!(unknown[0].fill, neutral);
        assert!(unknown[1..].iter().all(|arc| arc.stroke.color == ColorMode::Solid(neutral)));
        assert_eq!(PeerSignal::Zero.treatment(ink).1, Some(0));
        assert_eq!(PeerSignal::Unknown.treatment(ink).1, None);
        for (tier, lit) in [
            (PeerSignal::Zero,0), (PeerSignal::One,1), (PeerSignal::Two,2),
            (PeerSignal::Three,3), (PeerSignal::Four,4),
        ] {
            let paths = paint_paths(tier);
            assert_eq!(paths.len(), 4);
            for (i, (path, reference)) in paths.iter().zip(&unknown).enumerate() {
                assert_eq!(path.points, reference.points);
                assert_eq!(path.stroke.width, reference.stroke.width);
                let color = if i < lit { ink } else { ink.gamma_multiply(0.25) };
                if i == 0 { assert_eq!(path.fill, color); }
                else { assert_eq!(path.stroke.color, ColorMode::Solid(color)); }
            }
        }
    }

    #[test]
    fn measured_launcher_density_respects_compact_fonts_zoom_and_touch() {
        let density = |natural, unit, zoom| launcher_page_scale(natural, unit, zoom, 1.06);
        let css = density(1.765, Some(1.0), 1.0) * 1.06;
        assert!((rail_width(1920.0, css) - 384.0).abs() < 0.01);
        assert!((rail_row_height(css, 44.0) - 59.64).abs() < 0.01);
        assert_eq!(rail_row_height(1.0, 0.0), 42.0); // capture CSS units
        assert_eq!(rail_row_height(0.75, 44.0), 44.0); // native hit target
        assert_eq!(density(0.8, Some(0.4), 1.0), 0.8);
        assert_eq!(density(1.5, Some(0.4), 1.0), 1.0);
        assert!((density(2.1, Some(1.0), 1.25) * 1.06 - 1.775).abs() < 0.001);
        assert_eq!(density(1.765, None, 1.0), 1.765);
        assert_eq!(rail_width(600.0, 1.0), 204.0);
    }

    #[test]
    fn scroll_origin_preserves_the_independent_peer_row_pitch() {
        let column = RowColumn {
            x: 308.5,
            width: 1007.0,
        };
        let mut cursor = 77.5 - 25.0;
        for i in 0..10 {
            let observed = column.peer(77.5 - 25.0, i, 46.5, CARD_GAP);
            let live = column.next(&mut cursor, 46.5, CARD_GAP);
            assert_eq!(observed, live);
            assert_eq!(observed.width(), column.width);
        }
        assert_eq!(cursor, 577.5);
    }

    #[test]
    fn rail_divider_shares_viewport_padding_and_preserves_caller_thickness() {
        let rail = Rect::from_min_size(pos2(4.0, 10.0), vec2(100.0, 80.0));
        assert!((rail_label_inset(320.0, 1600.0, 1.0) - 34.4).abs() < 0.001);
        let inset = rail_label_inset(rail.width(), 960.0, 2.0);
        assert!((inset - 22.0).abs() < 0.001);
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(160.0, 120.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            paint_rail_divider(ui.painter(), rail, 40.0, inset, 2.0);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let expected = Rect::from_min_max(pos2(26.0, 39.0), pos2(82.0, 41.0));
        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == expected && r.fill == SpPalette::FIELD_SEPARATOR)
        }));
    }

    #[test]
    fn unfocused_rail_centers_track_responsive_flex_origin() {
        let row = Rect::from_min_size(pos2(0.0, 40.0), vec2(270.5, 42.0));
        let (icon, label) =
            unfocused_category_positions(row, 30.9493, CATEGORY_TRANSPARENT_BORDER, 1.0);
        assert!((icon - 40.871).abs() < 0.02);
        assert!((label - 69.471).abs() < 0.02);
        let moved = row.translate(vec2(33.0, -40.0));
        let (moved_icon, moved_label) =
            unfocused_category_positions(moved, 30.9493, CATEGORY_TRANSPARENT_BORDER, 1.0);
        assert!((moved_icon - icon - 33.0).abs() < 0.001);
        assert!((moved_label - label - 33.0).abs() < 0.001);
        assert_eq!(row.height(), moved.height());
    }

    #[test]
    fn switch_unknown_draws_no_thumb_and_never_selects_an_endpoint() {
        let ctx = egui::Context::default();
        let track = Rect::from_min_size(pos2(20.0, 20.0), vec2(38.0, 22.0));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            paint_switch_track(ui.painter(), track, SpPalette::SURFACE_TRANSLUCENT_15);
            paint_switch_thumb(ui.painter(), None, SpPalette::HIGH_EMPHASIS);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(
            out.shapes
                .iter()
                .any(|s| { matches!(&s.shape, egui::Shape::Rect(r) if r.rect == track) })
        );
        assert!(
            !out.shapes
                .iter()
                .any(|s| matches!(s.shape, egui::Shape::Circle(_)))
        );
    }
}

#[test]
fn measured_category_descendants_follow_inner_flex_and_explicit_line_box() {
    let row = Rect::from_min_size(pos2(0.0, 40.0), vec2(270.5, 42.0));
    let idle = launcher_category_content(row, 1353.5, 1.0, false);
    let hot = launcher_category_content(row.translate(vec2(0.0, 42.0)), 1353.5, 1.0, true);
    assert!((idle.icon.left() - 32.5).abs() < 0.2);
    assert!((idle.label.left() - 68.5).abs() < 0.2);
    assert_eq!(idle.label.height(), 22.0);
    assert!((hot.icon.left() - 30.0).abs() < 0.2);
    assert!((hot.label.left() - 69.5).abs() < 0.2);
    assert!((hot.label.height() - 24.2).abs() < 0.001);
    assert!((idle.label.center().y - 60.10).abs() < 0.01);
    assert!((hot.label.center().y - 101.295).abs() < 0.01);
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        for content in [idle, hot] {
            let galley = launcher_category_galley(
                ui.painter(), "A very long category label", FontId::proportional(99.0),
                Color32::WHITE, 45.0, content.ink_scale,
            );
            assert_eq!(galley.job.sections[0].format.font_id.size, 16.0 * content.ink_scale);
            assert_eq!(galley.job.sections[0].format.line_height, Some(22.0 * content.ink_scale));
            assert_eq!(galley.rows.len(), 1);
            assert!(galley.size().x <= 46.0);
        }
    });
    crate::test_textures::finish_frame(&ctx, &mut output);
    let tiny = Rect::from_min_size(pos2(10.0, 20.0), vec2(45.0, 44.0));
    let content = launcher_category_content(tiny, 220.0, 1.5, true);
    assert!(content.label.right() <= tiny.right());
    assert!(content.label.width() >= 0.0);
}

#[test]
fn launcher_rail_is_reference_sized_at_native_and_fractional_density() {
    for ppp in [1.0, 1.25, 1.42, 2.0] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
        let view = Rect::from_min_max(pos2(0.0, 84.0 / ppp), screen.max);
        let m = launcher_shell_metrics(screen, view, 1.765 / ppp, ppp, 1.0, 1.06).unwrap();
        let (rail, pane) = columns(view, rail_width(view.width(), m.rail_scale));
        assert!((rail.right() * ppp - 384.0).abs() < 0.01);
        assert_eq!(rail.right(), pane.left());
        assert!((16.0 * m.rail_scale * ppp - 22.72).abs() < 0.01);
        let row_height = launcher_rail_row_height(m.rail_scale, ppp, 44.0);
        assert!(row_height * ppp >= 44.0);
        assert!((row_height * ppp - 59.64).abs() < 0.01);
        if ppp > 1.42 {
            let old = rail_row_height(m.rail_scale, 44.0);
            assert!(old * ppp > 59.64);
        }
        if ppp == 2.0 {
            let old = launcher_page_scale(1.765 / ppp, Some(1.0 / ppp), 1.0, 1.06) * 1.06;
            assert!((rail_width(view.width(), old) * ppp - 449.016).abs() < 0.01);
        }
    }
}

#[test]
fn launcher_body_locks_single_142_ruler_and_compact_pane_budget() {
    let wide = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let base = launcher_shell_metrics(wide, wide, 1.765, 1.0, 1.0, 1.06).unwrap();
    let zoomed = launcher_shell_metrics(wide, wide, 1.765 * 1.25, 1.0, 1.25, 1.06).unwrap();
    // Standard Steam launcher (ui_text_scale_pct == 100): neither rail nor body
    // double-magnifies with global bigpicture_scale.
    assert_eq!(zoomed.page_scale, base.page_scale);
    assert_eq!(zoomed.rail_scale, base.rail_scale);
    assert!((base.page_scale * 1.06 - 1.42).abs() < 0.001);
    let compact = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 850.0));
    let large = launcher_shell_metrics(compact, compact, 1.5, 1.0, 1.5, 1.06).unwrap();
    assert!(rail_width(compact.width(), large.rail_scale) <= 204.01);
    assert_eq!(rail_row_height(0.25, 44.0), 44.0);
    let offscreen = compact.translate(vec2(2500.0, 0.0));
    assert!(launcher_shell_metrics(wide, offscreen, 1.0, 1.0, 1.0, 1.06).is_none());
    assert!(launcher_shell_metrics(wide, wide, 1.0, f32::NAN, 1.0, 1.06).is_none());
}

#[test]
fn launcher_first_rail_trace_waits_for_actual_qa113_settled_geometry() {
    for ppp in [1.0, 1.42, 2.0] {
        let first = AtomicBool::new(false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
        let view = Rect::from_min_max(pos2(0.0, 70.7 / ppp), pos2(1920.0, 1009.3) / ppp);
        for dx in [137.3338, 100.3424, 21.6553, 1.01, 2.0] {
            let moved = view.translate(vec2(dx / ppp, 0.0));
            let rail = columns(moved, 384.0 / ppp).0;
            assert!((rail.right() * ppp - (384.0 + dx)).abs() < 0.01);
            assert!(!claim_settled_launcher_rail_trace(&first, screen, moved, ppp));
        }
        assert!(!claim_settled_launcher_rail_trace(&first, screen, view, 0.0));
        assert!(!claim_settled_launcher_rail_trace(&first, screen, view, f32::NAN));
        assert!(!first.load(Ordering::Relaxed), "motion must not spend the one-shot INFO");
        let settled = view.translate(vec2(0.8385 / ppp, 0.0));
        assert!((columns(settled, 384.0 / ppp).0.right() * ppp - 384.8385).abs() < 0.01);
        assert!(claim_settled_launcher_rail_trace(&first, screen, settled, ppp));
        assert!(!claim_settled_launcher_rail_trace(&first, screen, view, ppp));
    }
}

#[test]
fn launcher_rail_trace_budget_deduplicates_and_stops_after_eight() {
    let rect = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let mut sample = LauncherRailTrace {
        screen: rect, view: rect, ppp: 1.0, egui_zoom: 1.0, user_scale: 1.0,
        frame_scale: 1.765, page_scale: 1.42 / 1.06, high_contrast: false,
        text_scale_pct: 100, decky_high_contrast: false, fps_high_contrast: true,
        native_qam: false, launcher_material: false, standard: true, calibrated: true,
        system_selected: true, rail_scale: 1.42, rail: columns(rect, 384.0).0, row_height: 59.64,
    };
    let mut budget = RailTraceBudget::default();
    assert!(budget.claim(sample));
    assert!(!budget.claim(sample));
    for i in 1..8 {
        sample.user_scale = 1.0 + i as f32 * 0.05;
        assert!(budget.claim(sample));
        assert!(!budget.claim(sample));
    }
    sample.standard = false;
    assert!(!budget.claim(sample));
    let mut slide_budget = RailTraceBudget::default();
    sample.standard = true;
    for dx in (2..=9).rev() {
        sample.view = rect.translate(vec2(dx as f32, 0.0));
        assert!(!sample.reference_frame_candidate());
        assert_eq!(slide_budget.claim(sample), dx != 2);
    }
    sample.view = rect;
    sample.system_selected = false;
    assert!(sample.view_settled());
    assert!(!slide_budget.claim(sample), "a different section cannot spend the last sample");
    sample.system_selected = true;
    sample.standard = false;
    sample.calibrated = false;
    assert!(!slide_budget.claim(sample), "an accessible fallback cannot spend the last sample");
    sample.standard = true;
    sample.calibrated = true;
    assert!(sample.reference_frame_candidate());
    assert!(slide_budget.claim(sample), "reserve a sample for settled calibrated System");
    sample.user_scale = 1.2;
    assert!(!slide_budget.claim(sample), "stay within the original eight samples");
    assert_eq!(rail_row_height(0.25, 44.0), 44.0);
}

#[test]
fn qa109_rail_and_body_are_not_magnified_again_by_global_zoom() {
    for ppp in [1.0, 1.25, 1.42, 2.0] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
        let view = Rect::from_min_max(pos2(0.0, 70.7 / ppp), pos2(1920.0, 1009.3) / ppp);
        let old_rail_scale = (1.42_f32 / ppp) * 1.3;
        assert!((rail_width(view.width(), old_rail_scale) * ppp - 443.04).abs() < 0.01);
        for dx in [136.9, 5.8, 0.0] {
            let moved = view.translate(vec2(dx / ppp, 0.0));
            let m = launcher_shell_metrics(screen, moved, 1.7665554 / ppp, ppp, 1.3, 1.06).unwrap();
            assert!((rail_width(moved.width(), m.rail_scale) * ppp - 384.0).abs() < 0.01);
            assert!((launcher_rail_row_height(m.rail_scale, ppp, 44.0) * ppp - 59.64).abs() < 0.01);
            assert!((16.0 * m.rail_scale * ppp - 22.72).abs() < 0.01);
            // Wave 89: right-pane body also locks to the single 1.42x CSS DPR
            // ruler (standard card 90.88px, compact card 66.03px, dropdown 355x56.8px).
            let control_scale = m.page_scale * 1.06;
            assert!((control_scale * ppp - 1.42).abs() < 0.001);
            assert!((64.0 * control_scale * ppp - 90.88).abs() < 0.02);
            assert!((46.5 * control_scale * ppp - 66.03).abs() < 0.02);
            assert!((250.0 * control_scale * ppp - 355.0).abs() < 0.05);
            assert!((40.0 * control_scale * ppp - 56.8).abs() < 0.02);
        }
    }
}

#[test]
fn settings_header_backdrop_and_topbar_policy_omit_wattage() {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let view = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1022.0));
    let (rail, pane) = columns(view, rail_width(view.width(), 1.42));
    let (rail_top, pane_top) = header_backdrop_columns(screen, rail, pane).unwrap();
    assert_eq!(rail_top, Rect::from_min_max(pos2(0.0, 0.0), pos2(384.0, 56.8)));
    assert_eq!(pane_top, Rect::from_min_max(pos2(384.0, 0.0), pos2(1920.0, 56.8)));
    assert!(header_backdrop_columns(screen, screen, screen).is_none());

    let (rail_bot, pane_bot) = footer_backdrop_columns(screen, rail, pane).unwrap();
    assert_eq!(rail_bot, Rect::from_min_max(pos2(0.0, 1022.0), pos2(384.0, 1080.0)));
    assert_eq!(pane_bot, Rect::from_min_max(pos2(384.0, 1022.0), pos2(1920.0, 1080.0)));
    assert!(footer_backdrop_columns(screen, screen, screen).is_none());

    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(
        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
        |ui| {
            paint_header_backdrop(ui.painter(), screen, rail, pane);
            paint_footer_backdrop(ui.painter(), screen, rail, pane);
        },
    );
    crate::test_textures::finish_frame(&ctx, &mut out);
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == rail_top && r.fill == SpPalette::PROPERTIES_NAV_BG)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == pane_top && r.fill == SpPalette::PROPERTIES_CONTENT_BG)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == rail_bot && r.fill == SpPalette::PROPERTIES_NAV_BG)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == pane_bot && r.fill == SpPalette::PROPERTIES_CONTENT_BG)));

    let standard = SettingsTopBarPolicy::for_surface(true, false, false);
    assert!(standard.transparent_backdrop);
    assert!(standard.show_gear && standard.show_wifi && standard.show_battery && standard.show_clock);
    assert!(!standard.show_wattage);
    for (launcher, hc, covered) in [(true, true, false), (true, false, true), (false, false, false)] {
        let p = SettingsTopBarPolicy::for_surface(launcher, hc, covered);
        assert!(!p.transparent_backdrop);
        assert!(!p.show_wattage);
    }
}

#[test]
fn solid_steamos_rail_icons_cover_all_25_categories_and_match_wireless_vector() {
    let ctx = egui::Context::default();
    let slot = Rect::from_min_size(pos2(30.0, 20.0), vec2(20.0, 20.0));
    for icon in RailIcon::ALL {
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(80.0, 80.0))), ..Default::default() },
            |ui| paint_rail_icon(ui.painter(), slot, icon, SpPalette::HIGH_EMPHASIS, SpPalette::PROPERTIES_NAV_BG),
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(!out.shapes.is_empty(), "expected solid shapes for {icon:?}");
    }
    for key in [
        "System", "Internet", "Storage", "Bluetooth", "Display", "Power", "Audio",
        "Controller", "Keyboard", "Customization", "Accessibility", "Security|gap19-title",
        "Notifications", "Friends & Chat", "Downloads", "Cloud|settings_rail", "In Game",
        "Compatibility", "Family", "Remote Play", "Game Recording", "Home", "Library",
        "Store", "Account", "General", "Appearance", "Interface", "Voice",
    ] {
        assert!(RailIcon::from_category_key(key).is_some(), "missing rail icon mapping for {key}");
    }
    assert!(RailIcon::from_category_key("UnknownCategory").is_none());
    let mut inet = ctx.run_ui(
        egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(80.0, 80.0))), ..Default::default() },
        |ui| paint_internet_category(ui.painter(), slot, SpPalette::HIGH_EMPHASIS),
    );
    crate::test_textures::finish_frame(&ctx, &mut inet);
    let mut wire = ctx.run_ui(
        egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(80.0, 80.0))), ..Default::default() },
        |ui| paint_wireless_geometry(ui.painter(), slot, SpPalette::HIGH_EMPHASIS, None),
    );
    crate::test_textures::finish_frame(&ctx, &mut wire);
    assert_eq!(inet.shapes.len(), wire.shapes.len());
}

#[test]
fn zoo_field_focus_card_button_shadow_and_calibrated_gap_unit() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 200.0));
    let card = Rect::from_min_size(pos2(10.0, 10.0), vec2(300.0, 64.0));
    let btn = Rect::from_min_size(pos2(140.0, 22.0), vec2(160.0, 40.0));
    let mut focused_ink = Color32::TRANSPARENT;
    let mut idle_ink = Color32::TRANSPARENT;
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_card(ui.painter(), card, false, 1.0);
        paint_card(ui.painter(), card.translate(vec2(0.0, 80.0)), true, 1.0);
        idle_ink = paint_action_button_face(ui.painter(), btn, false, 1.0);
        focused_ink = paint_action_button_face(ui.painter(), btn.translate(vec2(0.0, 80.0)), true, 1.0);
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    assert_eq!(idle_ink, SpPalette::FIELD_LABEL);
    assert_eq!(focused_ink, SpPalette::GREYNEUTRAL_6);
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == card && r.fill == SpPalette::GREYNEUTRAL_6)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == card.translate(vec2(0.0, 80.0)) && r.fill == SpPalette::SETTINGS_FOCUS_END)));
    // Focused button emits shadow rects below the button face plus the solid #FFF face.
    let focused_btn = btn.translate(vec2(0.0, 80.0));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect == focused_btn && r.fill == SpPalette::FOCUS_BG)));
    assert!(out.shapes.iter().any(|s| matches!(&s.shape,
        egui::Shape::Rect(r) if r.rect.bottom() > focused_btn.bottom() && r.fill.a() > 0)));
    for ppp in [1.0_f32, 1.25, 1.42, 2.0] {
        let u = calibrated_gap_unit(1.42 / ppp);
        assert!((76.0 * u * ppp - 56.8).abs() < 0.05);
        assert!((304.0 * u * ppp - 227.2).abs() < 0.1);
        assert!((122.0 * u * ppp - 91.18).abs() < 0.2);
    }
}

#[test]
fn section_subheader_and_storage_bar_match_steamos_142_metrics() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let s = 1.42;
    let first = section_subheader_rect(pos2(438.0, 145.0), 1428.0, s, true);
    assert_eq!(first.top(), 145.0);
    assert!((first.height() - 36.0 * s).abs() < 0.01);
    let next = section_subheader_rect(pos2(438.0, 240.0), 1428.0, s, false);
    assert!((next.top() - (240.0 + 18.0 * s)).abs() < 0.01);
    assert!((next.height() - 36.0 * s).abs() < 0.01);
    let bar = Rect::from_min_size(pos2(438.0, 304.0), vec2(1428.0, 8.0 * s));
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_section_subheader(ui.painter(), first, "Updates", w::font_medium(16.0 * s), s);
        paint_storage_bar(
            ui.painter(),
            bar,
            &[(0.45, SpPalette::BLUE_8), (0.15, Color32::from_rgb(0x8c, 0x6c, 0xf0))],
            s,
        );
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    // Subheader emits text with #DCDEDF and zero underline rects inside `first`.
    assert!(out.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::Text(t) if t.galley.job.text == "Updates" && t.fallback_color == SpPalette::FIELD_LABEL)));
    assert!(!out.shapes.iter().any(|item| matches!(&item.shape,
        egui::Shape::Rect(r) if first.intersects(r.rect))));
    // Storage bar emits the #3D4450 free track plus two flush segments.
    let bar_rects: Vec<_> = out.shapes.iter().filter_map(|item| match &item.shape {
        egui::Shape::Rect(r) if bar.intersects(r.rect) => Some(r),
        _ => None,
    }).collect();
    assert_eq!(bar_rects.len(), 3);
    assert_eq!(bar_rects[0].fill, SpPalette::GREYNEUTRAL_8);
    assert_eq!(bar_rects[1].fill, SpPalette::BLUE_8);
    assert!((bar_rects[1].rect.right() - bar_rects[2].rect.left()).abs() < 0.01);
    assert_eq!(bar_rects[2].corner_radius.ne, 0);
    // When segments fill 100% to the bar's right edge, the final segment rounds its right corners.
    let mut full_out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_storage_bar(
            ui.painter(),
            bar,
            &[(0.6, SpPalette::BLUE_8), (0.4, Color32::from_rgb(0xe5, 0xb5, 0x26))],
            s,
        );
    });
    crate::test_textures::finish_frame(&ctx, &mut full_out);
    let full_rects: Vec<_> = full_out.shapes.iter().filter_map(|item| match &item.shape {
        egui::Shape::Rect(r) if bar.intersects(r.rect) => Some(r),
        _ => None,
    }).collect();
    assert_eq!(full_rects.len(), 3);
    assert!(full_rects[2].corner_radius.ne > 0 && full_rects[2].corner_radius.se > 0);
}

#[test]
fn w52_settings_body_split_follows_current_scale_and_actual_chrome_bands() {
    let ctx = egui::Context::default();
    for (ppp, w, h) in [(1.0, 1920.0, 1080.0), (1.42, 1920.0, 1080.0), (1.0, 1080.0, 1920.0)] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w / ppp, h / ppp));
        for (auto, v) in [(true, 1.0), (false, 1.0), (false, 1.25), (false, 1.5)] {
            for t in [1.0, 1.25, 1.5] {
                let scale = 1.38 * v / ppp;
                let head_h = 40.0 * scale;
                let foot_h = (42.0 + 18.0 * (t - 1.0)) * scale;
                let header = Rect::from_min_max(screen.min, pos2(screen.right(), screen.top() + head_h));
                let footer = Rect::from_min_max(pos2(screen.left(), screen.bottom() - foot_h), screen.max);
                let body = Rect::from_min_max(pos2(screen.left(), header.bottom()), pos2(screen.right(), footer.top()));
                let rail_scale = if auto && t == 1.0 {
                    launcher_shell_metrics(screen, body, scale, ppp, v, 1.06).unwrap().rail_scale
                } else { scale * 1.06 };
                let (rail, pane) = columns(body, rail_width(body.width(), rail_scale));
                let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                let mut out = ctx.run_ui(input, |ui| {
                    let p = ui.painter();
                    paint_settings_body_columns(p, rail, pane);
                    let (hr, hp) = settings_chrome_columns(ui.ctx(), header, rail_width(header.width(), 1.0));
                    let (fr, fp) = settings_chrome_columns(ui.ctx(), footer, rail_width(footer.width(), scale));
                    assert!((hr.right() - rail.right()).abs() < 0.01 && (fr.right() - rail.right()).abs() < 0.01);
                    assert_eq!(hr.right(), hp.left());
                    assert_eq!(fr.right(), fp.left());
                    assert_eq!(hr.bottom(), body.top());
                    assert_eq!(fr.top(), body.bottom());
                    paint_columns(&p.with_clip_rect(header), hr, hp);
                    paint_footer_columns(&p.with_clip_rect(footer), fr, fp);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let nav: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Rect(r) if r.fill == SpPalette::PROPERTIES_NAV_BG => Some(r.rect),
                    _ => None,
                }).collect();
                assert_eq!(nav.len(), 3);
                assert!(nav.iter().all(|r| (r.right() - rail.right()).abs() < 0.01));
                let blur: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) => Some((s.clip_rect, m)), _ => None,
                }).collect();
                assert_eq!(blur.len(), 1, "only the actual footer receives blur {v}/{t}/{ppp}");
                assert!(blur[0].1.vertices.iter().all(|v| footer.expand(0.01).contains(v.pos)));
                assert!(blur[0].1.vertices.iter().any(|v| v.pos.y == footer.top()));
                assert!(blur[0].1.vertices.iter().any(|v| v.pos.y == footer.bottom()));
                assert!(footer.expand(0.01).contains_rect(blur[0].0));
            }
        }
    }
}

#[test]
fn w52_settings_body_columns_discard_resize_and_unpainted_pass_never_reuse_split() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let header = Rect::from_min_max(screen.min, pos2(screen.right(), 85.0));
    let body = Rect::from_min_max(pos2(0.0, 85.0), pos2(screen.right(), 992.0));
    let mut passes = 0;
    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let p = ui.painter();
        assert_eq!(settings_chrome_columns(ui.ctx(), header, 384.0).0.right(), 384.0);
        let split = if ui.ctx().current_pass_index() == 0 { 527.0 } else { 448.0 };
        let (rail, pane) = columns(body, split);
        paint_settings_body_columns(p, rail, pane);
        assert_eq!(settings_chrome_columns(ui.ctx(), header, 384.0).0.right(), split);
        if ui.ctx().current_pass_index() == 0 {
            ui.ctx().request_discard("replace actual settings geometry");
            assert_eq!(settings_chrome_columns(ui.ctx(), header, 384.0).0.right(), 384.0);
        } else {
            // A retired / wholly clipped body on the same pass cannot leave a
            // material witness for the chrome drawn after it.
            let off = Rect::from_min_size(pos2(-1000.0, -1000.0), vec2(4.0, 4.0));
            let (r, q) = columns(off, 2.0);
            paint_settings_body_columns(p, r, q);
            assert_eq!(settings_chrome_columns(ui.ctx(), header, 384.0).0.right(), 384.0);
        }
        passes += 1;
    }));
    assert_eq!(passes, 2);
    let rotated = Rect::from_min_size(Pos2::ZERO, vec2(1080.0, 1920.0));
    let rotated_head = Rect::from_min_max(rotated.min, pos2(rotated.right(), 85.0));
    let rotated_body = Rect::from_min_max(pos2(0.0, 85.0), pos2(rotated.right(), 1818.0));
    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(rotated), ..Default::default() }, |ui| {
        assert_eq!(settings_chrome_columns(ui.ctx(), rotated_head, 216.0).0.right(), 216.0);
        let (rail, pane) = columns(rotated_body, 300.0);
        paint_settings_body_columns(ui.painter(), rail, pane);
        assert_eq!(settings_chrome_columns(ui.ctx(), rotated_head, 216.0).0.right(), 300.0);
    }));
}

#[test]
fn footer_seam_blur_applies_only_to_footer_strip_and_rail_divider_snaps_to_physical_px() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1352.11, 760.56));
    let header_bar = Rect::from_min_max(pos2(0.0, 0.0), pos2(screen.right(), 40.0));
    let body_bar = Rect::from_min_max(pos2(0.0, 40.0), pos2(screen.right(), 719.06));
    let footer_bar = Rect::from_min_max(pos2(0.0, 719.06), screen.max);
    let rw = rail_width(screen.width(), 1.0);
    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.42);
    let mut out = ctx.run_ui(input, |ui| {
        let (hr, hp) = columns(header_bar, rw);
        let (br, bp) = columns(body_bar, rw);
        let (fr, fp) = columns(footer_bar, rw);
        paint_columns(ui.painter(), hr, hp);
        paint_columns(ui.painter(), br, bp);
        paint_footer_columns(ui.painter(), fr, fp);
        paint_rail_divider(ui.painter(), br, 216.5, 30.9, 1.0);
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    // Only the footer strip emits the Gaussian seam blur mesh; body & header stay razor-sharp.
    let blur_meshes: Vec<_> = out.shapes.iter().filter(|s| matches!(s.shape, egui::Shape::Mesh(_))).collect();
    assert_eq!(blur_meshes.len(), 1);
    let egui::Shape::Mesh(blur) = &blur_meshes[0].shape else { unreachable!() };
    assert!(blur.vertices.iter().all(|v| footer_bar.expand(0.01).contains(v.pos)));
    assert!(blur.vertices.iter().any(|v| v.pos.y == footer_bar.top()));
    assert!(blur.vertices.iter().any(|v| v.pos.y == footer_bar.bottom()));
    // Rail divider at 216.5 CSS px * 1.42 = 307.43 snaps cleanly to [307..308] physical px.
    let div = out.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Rect(r) if r.fill == SpPalette::FIELD_SEPARATOR => Some(r.rect),
        _ => None,
    }).expect("rail divider rect");
    assert!((div.top() * 1.42 - 307.0).abs() < 0.01);
    assert!((div.bottom() * 1.42 - 308.0).abs() < 0.01);
}

#[test]
fn w98_reference_rail_rule_is_one_native_pixel_and_ignores_invalid_ranges() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let rail = Rect::from_min_max(pos2(0.0, 57.0), pos2(384.0, 1022.0));
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        paint_rail_divider(ui.painter(), rail, 307.43, 44.0, 1.42);
        paint_rail_divider(ui.painter(), rail, 307.43, 200.0, 1.42);
        paint_rail_divider(ui.painter(), rail, f32::NAN, 44.0, 1.42);
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    let rules = out.shapes.iter().filter_map(|s| match &s.shape {
        egui::Shape::Rect(r) if r.fill == SpPalette::FIELD_SEPARATOR => Some(r.rect),
        _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].width(), 296.0);
    assert!((rules[0].height() - 1.0).abs() < 0.001);
    assert!((rules[0].center().y - 307.43).abs() < 0.001);
}

#[test]
fn launcher_scale_fits_qa92_rail_and_keeps_user_zoom() {
    let scale = launcher_page_scale(1.765, Some(1.0), 1.0, 1.06) * 1.06;
    assert!((rail_width(1920.0, scale) - 384.0).abs() < 0.01);
    assert!((rail_row_height(scale, 44.0) - 59.64).abs() < 0.01);
    assert_eq!(launcher_page_scale(1.765, None, 1.0, 1.06), 1.765);
    assert!(launcher_page_scale(1.765, Some(1.0), 1.25, 1.06) * 1.06 > scale);
}

#[test]
fn calibrated_launcher_view_aligns_vertical_chrome_while_preserving_slide_and_osk() {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let uncalibrated = Rect::from_min_max(pos2(0.0, 70.66), pos2(1920.0, 1009.34));
    let settled = calibrated_launcher_view(screen, uncalibrated, 1.7665554, 1.42);
    assert!((settled.top() - 56.8).abs() < 0.01);
    assert!((settled.bottom() - 1021.07).abs() < 0.01);
    assert_eq!(settled.left(), 0.0);
    assert_eq!(settled.right(), 1920.0);
    assert!(launcher_rail_view_settled(screen, settled, 1.0));

    // Horizontal page slide animation must stay identical so view_settled remains false.
    let sliding = uncalibrated.translate(vec2(48.0, 0.0));
    let cal_slide = calibrated_launcher_view(screen, sliding, 1.7665554, 1.42);
    assert_eq!(cal_slide.left(), sliding.left());
    assert_eq!(cal_slide.right(), sliding.right());
    assert!(!launcher_rail_view_settled(screen, cal_slide, 1.0));

    // An active OSK reserves a large bottom band; never cover the keyboard.
    let with_osk = Rect::from_min_max(pos2(0.0, 70.66), pos2(1920.0, 620.0));
    let cal_osk = calibrated_launcher_view(screen, with_osk, 1.7665554, 1.42);
    assert!((cal_osk.top() - 56.8).abs() < 0.01);
    assert_eq!(cal_osk.bottom(), 620.0);
}

#[test]
fn w52_published_root_view_never_expands_into_painted_bands_or_osk() {
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
    let live = Rect::from_min_max(pos2(0.0, 83.0), pos2(1920.0, 994.0));
    let old = calibrated_launcher_view(screen, live, 2.07, 1.42);
    assert!(old.top() < live.top() && old.bottom() > live.bottom());
    assert_eq!(calibrated_launcher_view_for_root(screen, live, 2.07, 1.42, None), old);
    for live in [live, live.translate(vec2(48.0, 0.0)),
        Rect::from_min_max(live.min, pos2(live.right(), 620.0))] {
        assert_eq!(calibrated_launcher_view_for_root(screen, live, 2.07, 1.42, Some(2.07)), live);
    }
    let auto = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1021.07));
    assert_eq!(calibrated_launcher_view_for_root(screen, auto, 1.7665554, 1.42, Some(1.42)), auto);
}

#[test]
fn footer_blur_blends_scrolling_card_column_only_when_cards_reach_footer() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1352.11, 760.56));
    let body = Rect::from_min_max(pos2(0.0, 40.0), pos2(screen.right(), 719.06));
    let footer = Rect::from_min_max(pos2(0.0, 719.06), screen.max);
    let rw = rail_width(screen.width(), 1.0);
    let flow = RowColumn::measured(columns(body, rw).1, screen.width());

    // Frame 1: scrollable page where bottom card extends into the footer band.
    let mut out_scroll = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let (fr, fp) = columns(footer, rw);
        paint_card(ui.painter(), flow.row(682.0, 46.5), false, 1.0);
        paint_footer_columns(ui.painter(), fr, fp);
    });
    crate::test_textures::finish_frame(&ctx, &mut out_scroll);
    let scroll_mesh = out_scroll.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Mesh(m) => Some(m),
        _ => None,
    }).expect("scrollable footer blur mesh");
    let mid_col = scroll_mesh.vertices.iter()
        .min_by(|a, b| (a.pos.x - 800.0).abs().total_cmp(&(b.pos.x - 800.0).abs()))
        .unwrap()
        .color;
    assert_eq!(mid_col, SpPalette::GREYNEUTRAL_6, "card column should carry #23262E under footer");

    // Frame 2: short page whose lowest card stops well above the footer.
    let mut out_short = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let (fr, fp) = columns(footer, rw);
        paint_card(ui.painter(), flow.row(200.0, 46.5), false, 1.0);
        paint_footer_columns(ui.painter(), fr, fp);
    });
    crate::test_textures::finish_frame(&ctx, &mut out_short);
    let short_mesh = out_short.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Mesh(m) => Some(m),
        _ => None,
    }).expect("short-page footer seam blur mesh");
    let max_x = short_mesh.vertices.iter().map(|v| v.pos.x).fold(0.0_f32, f32::max);
    assert!(max_x < 650.0, "short page blur should stay localized to the rail seam, got max_x={max_x}");
}

#[test]
fn w11_native_text_metrics_consume_all_six_t_values_independent_of_decky_v() {
    let ctx = egui::Context::default();
    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
        for t in [100u8, 110, 120, 130, 140, 150] {
            publish_native_text_scale(ui.ctx(), t);
            for view in [85u8, 100, 115, 130, 150] {
                ui.ctx().data_mut(|data| data.insert_temp(egui::Id::unique("aurora_decky_live_scale_pct"), view));
                let galley = launcher_category_galley(ui.painter(), "Display", FontId::proportional(20.0),
                    Color32::WHITE, 180.0, 1.42);
                let scale = 1.42 * f32::from(t) / 100.0;
                let format = &galley.job.sections[0].format;
                assert!((format.font_id.size - 16.0 * scale).abs() < 0.005);
                assert!((format.line_height.unwrap() - 22.0 * scale).abs() < 0.005);
            }
        }
    }));
}

#[cfg(test)]
#[test]
fn w14_settings_text_preview_does_not_publish_a_live_scale_or_survive_clearing() {
    let ctx = egui::Context::default();
    publish_native_text_scale(&ctx, 125);
    publish_settings_text_preview(&ctx, Some(150));
    assert_eq!(settings_text_scale_pct(&ctx), 150);
    assert_eq!(native_text_scale_pct(&ctx), 125);
    publish_settings_text_preview(&ctx, None);
    assert_eq!(settings_text_scale_pct(&ctx), 125);
}

#[cfg(test)]
#[test]
fn m55x_settings_tail_density_keeps_live_ink_and_focus_above_current_footer() {
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "density-inter".into(),
        egui::FontData::from_static(include_bytes!(
            "../../../../../crates/ui/assets/fonts/Inter-Regular.ttf"
        ))
        .into(),
    );
    fonts
        .families
        .insert(egui::FontFamily::Proportional, vec!["density-inter".into()]);
    ctx.set_fonts(fonts);
    // The caller has already revealed the last row (scroll is owned by
    // Settings navigation). Exercise the paint leaf against its current
    // ROOT footer and compare actual highlight/icon/text shapes on reflow.
    for (size, ppp, scale, pct, title, focused, elided) in [
        (
            vec2(1280.0, 720.0),
            1.0,
            1.25,
            100,
            "Accessibility",
            true,
            false,
        ),
        (
            vec2(480.0, 340.0),
            1.42,
            1.5,
            150,
            "Paramètres d’accessibilité avancés",
            true,
            true,
        ),
        (
            vec2(480.0, 340.0),
            1.42,
            1.5,
            150,
            "Accessibility",
            false,
            true,
        ),
        (
            vec2(1280.0, 720.0),
            1.0,
            1.25,
            100,
            "Accessibility",
            true,
            false,
        ),
    ] {
        let screen = Rect::from_min_size(Pos2::ZERO, size);
        let footer = Rect::from_min_max(
            pos2(screen.left(), screen.bottom() - 43.0 * scale),
            screen.max,
        );
        let reserved = Rect::from_min_max(
            pos2(screen.left(), screen.top() + 40.0 * scale),
            pos2(screen.right(), footer.top()),
        );
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(ppp);
        let mut expected = None;
        let mut out = ctx.run_ui(raw, |ui| {
            let body =
                calibrated_launcher_view_for_root(screen, reserved, scale, scale, Some(scale));
            assert_eq!(
                body.bottom(),
                footer.top(),
                "never expand a live footer reserve"
            );
            publish_native_text_scale(ui.ctx(), pct);
            let (rail, pane) = columns(body, rail_width(body.width(), scale));
            paint_settings_body_columns(ui.painter(), rail, pane);
            let h = launcher_rail_row_height(scale, ppp, 44.0);
            let row = rail_row(rail, rail.bottom() - h, h);
            let p = ui.painter().with_clip_rect(row);
            let border = CATEGORY_TRANSPARENT_BORDER * scale;
            paint_category_highlight(&p, row, border, if focused { border } else { 0.0 });
            // Selected rows keep their current title/icon geometry even if
            // focus has moved to the settings body.
            let content = launcher_category_content(row, body.width(), scale, true);
            assert!(row.contains_rect(content.icon));
            assert!(content.icon.right() < content.label.left());
            assert!(paint_rail_icon_by_key(
                &p.with_clip_rect(content.icon),
                content.icon,
                "Accessibility",
                Color32::WHITE,
                rail_icon_surface(true, focused),
            ));
            let galley = launcher_category_galley(
                &p,
                title,
                FontId::proportional(16.0),
                Color32::WHITE,
                content.label.width(),
                content.ink_scale,
            );
            let target =
                Align2::LEFT_CENTER.anchor_size(content.label.left_center(), galley.size());
            p.galley(
                target.min - galley.rect.min.to_vec2(),
                galley,
                Color32::WHITE,
            );
            let (fr, fp) = settings_chrome_columns(ui.ctx(), footer, rail_width(body.width(), 1.0));
            assert_eq!(fr.right(), rail.right());
            paint_footer_columns(&ui.painter().with_clip_rect(footer), fr, fp);
            expected = Some((row, content, target, border, h));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let (row, content, bounds, border, h) = expected.unwrap();
        let caption = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == title => Some((s.clip_rect, t)),
                _ => None,
            })
            .expect("the current language must emit actual caption ink");
        assert_eq!(caption.0, row);
        assert_eq!(caption.1.galley.elided, elided);
        let format = &caption.1.galley.job.sections[0].format;
        assert!(
            (format.font_id.size - 16.0 * content.ink_scale * f32::from(pct) / 100.0).abs() < 0.01
        );
        assert!(h * ppp >= 44.0 - 0.01);
        assert!(row.expand(0.01).contains_rect(bounds));
        assert!(out.shapes.iter().any(|s| s.clip_rect == content.icon));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Mesh(m) if s.clip_rect == row
                && m.vertices[0].pos.x == row.left() + border
                && m.vertices[0].color == if focused { SpPalette::ACTIVE_TAB_BLUE_40 } else { SpPalette::ACTIVE_TAB_BLUE_22 })));
        let focus_count = out
            .shapes
            .iter()
            .filter(|s| {
                matches!(&s.shape,
            egui::Shape::Rect(r) if r.fill == SpPalette::BLUE_8 && s.clip_rect == row
                && r.rect.min == row.min && (r.rect.width() - border).abs() < 0.01)
            })
            .count();
        assert_eq!(focus_count, usize::from(focused));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Mesh(m) if s.clip_rect == footer
                && m.vertices.iter().all(|v| footer.expand(0.01).contains(v.pos)))));
    }
}
