//! SDR root only. The legacy mesh remains the fallback between two ordered
//! Glow callbacks. Successful grading replaces it from the *untinted* source.
use super::{ColorPassPlan, DisplayColorParams, MAX_TIER2_TINT_ALPHA};
use crate::bigpicture::system::display_ergonomics::NightTint;
use egui::{Context, Id, Rect, ViewportId};

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
mod gl;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NightPass {
    tint: NightTint,
    strength: f32,
    base: [u8; 4],
}

fn valid(tint: NightTint, strength: f32) -> bool {
    tint.hue_deg <= 60 && (50..=100).contains(&tint.peak_pct)
        && (-100..=100).contains(&tint.shadow_pct) && (0.0..=1.0).contains(&strength)
        && strength > 0.0
}

fn attach(mut plan: ColorPassPlan, tint: NightTint, strength: f32, params: &DisplayColorParams) -> ColorPassPlan {
    if valid(tint, strength) && params.night_mode_enabled && params.night_mode_strength == strength
        && let ColorPassPlan::Tier2ViewportOverlay { night, .. } = &mut plan
    {
        let day = DisplayColorParams { night_mode_enabled: false, night_mode_strength: 0.0, ..*params };
        let base = match super::evaluate_color_pipeline_for_scanout(&day, false, false, false) {
            ColorPassPlan::Tier2ViewportOverlay { tint_rgba, .. } => tint_rgba,
            _ => [0; 4],
        };
        *night = Some(NightPass { tint, strength, base });
    }
    plan
}

pub(crate) fn with_advanced_night(
    ctx: &Context, plan: ColorPassPlan, tint: Option<NightTint>, strength: Option<f32>, params: &DisplayColorParams,
) -> ColorPassPlan {
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) && ctx.viewport_id() == ViewportId::ROOT
        && let (Some(tint), Some(strength)) = (tint, strength)
    {
        return attach(plan, tint, strength, params);
    }
    plan
}

// HSV hue is an sRGB wheel. Decode its green channel before interpolating
// linear-light chroma. The shadow control moves from peak toward neutral
// (-100) or fully saturated (+100), with highlights unchanged.
fn linear(x: f32) -> f32 {
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

fn coefficients(tint: NightTint, strength: f32) -> [f32; 4] {
    let peak = f32::from(tint.peak_pct) / 100.0;
    let delta = f32::from(tint.shadow_pct) / 100.0;
    let shadow = peak + delta * if delta < 0.0 { peak } else { 1.0 - peak };
    [linear(f32::from(tint.hue_deg) / 60.0), peak, shadow, strength * f32::from(MAX_TIER2_TINT_ALPHA) / 255.0]
}

/// Local, synthetic swatch. Same transfer, luminance and coefficients as the
/// fragment shader, independent of any framebuffer or hardware readback.
pub(crate) fn advanced_night_sample(rgb: [u8; 3], tint: NightTint, strength: f32) -> [u8; 3] {
    if !valid(tint, strength) { return rgb; }
    let [green, peak, shadow, weight] = coefficients(tint, strength);
    let input = rgb.map(|x| linear(f32::from(x) / 255.0));
    let y = input[0] * 0.2126 + input[1] * 0.7152 + input[2] * 0.0722;
    let t = y * y * (3.0 - 2.0 * y);
    let sat = shadow + (peak - shadow) * t;
    let dye = [1.0, 1.0 - sat * (1.0 - green), 1.0 - sat];
    std::array::from_fn(|i| {
        let x = input[i] + (y * dye[i] - input[i]) * weight;
        let encoded = if x <= 0.0031308 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
        (encoded * 255.0).round() as u8
    })
}

fn safe_wake() -> Option<u64> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let wake = crate::odin_resume::recovery::global_wake_epoch();
        let output = super::scoped_color_feedback_for_wake(wake)?;
        return (output.managed && output.hdr == Some(false) && output.direct_scanout == Some(false)
            && !super::live_output_hdr_active() && !super::live_direct_scanout_active()
            && !super::live_compositor_supports_ctm()).then_some(wake);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scope {
    frame: u64,
    screen: Rect,
    ppp: f32,
    wake: u64,
}

impl Scope {
    fn current(ctx: &Context) -> Option<Self> {
        if ctx.viewport_id() != ViewportId::ROOT
            || !ctx.data(|d| d.get_temp::<bool>(Id::unique("steam-home-footer-glow")).unwrap_or(false))
        {
            return None;
        }
        let screen = ctx.content_rect();
        let ppp = ctx.pixels_per_point();
        let wake = safe_wake()?;
        (screen.is_finite() && screen.is_positive() && ppp.is_finite() && ppp > 0.0)
            .then_some(Self { frame: ctx.cumulative_frame_nr(), screen, ppp, wake })
    }
    fn follows(self, previous: Self) -> bool {
        previous.frame.checked_add(1) == Some(self.frame) && Self { frame: self.frame, ..previous } == self
    }
}

#[derive(Clone, Copy)]
struct Receipt {
    scope: Scope,
    applied: Option<NightPass>,
}

fn receipt_key() -> Id { Id::unique("night-sdr-executed") }
fn request_key() -> Id { Id::unique("night-sdr-settings-visible") }

fn receipt(ctx: &Context, scope: Scope) -> Option<Receipt> {
    ctx.data(|d| d.get_temp::<Receipt>(receipt_key())).filter(|r| scope.follows(r.scope))
}

pub(crate) fn advanced_night_available(ctx: &Context) -> bool {
    let Some(scope) = Scope::current(ctx) else { return false };
    ctx.data_mut(|d| d.insert_temp(request_key(), scope));
    receipt(ctx, scope).is_some()
}

pub(crate) fn advanced_night_applied(ctx: &Context, tint: NightTint, strength: f32) -> bool {
    Scope::current(ctx).and_then(|scope| receipt(ctx, scope)).and_then(|r| r.applied)
        .is_some_and(|pass| pass.tint == tint && pass.strength == strength)
}

pub(crate) fn retire_root_night(ctx: &Context) {
    if ctx.viewport_id() == ViewportId::ROOT {
        ctx.data_mut(|d| {
            d.remove::<Receipt>(receipt_key());
            d.remove::<Scope>(request_key());
        });
    }
}

pub(crate) fn paint_root_color_pass(ctx: &Context, plan: &ColorPassPlan, eligible: bool) {
    if !eligible {
        retire_root_night(ctx);
        return super::paint_tier2_color_pass(ctx, plan);
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(scope) = Scope::current(ctx) {
        let request = match *plan {
            ColorPassPlan::Tier2ViewportOverlay { night, tint_rgba, .. } => (night, tint_rgba),
            ColorPassPlan::Identity => (None, [0; 4]),
            _ => return super::paint_tier2_color_pass(ctx, plan),
        };
        let probe = ctx.data(|d| d.get_temp::<Scope>(request_key()) == Some(scope));
        if request.0.is_some() || probe {
            let plugin = ctx.plugin_or_default::<gl::FinalPass>();
            plugin.lock().queue(scope, request.0, request.1);
            if request.0.is_some() { return; }
        }
    }
    super::paint_tier2_color_pass(ctx, plan);
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{ColorblindFilterMode, evaluate_color_pipeline_for_scanout as evaluate};

    #[test]
    fn w52_advanced_night_strength_hue_and_luminance_bands_are_independent() {
        let tint = NightTint::default();
        let sample = advanced_night_sample;
        for rgb in [[0;3], [255;3], [25,141,220]] {
            assert_eq!(sample(rgb, tint, 0.0), rgb);
            assert_eq!(sample(rgb, tint, f32::NAN), rgb);
            assert_eq!(sample(rgb, NightTint { peak_pct: 49, ..tint }, 1.0), rgb);
        }
        assert_eq!(sample([0;3], tint, 1.0), [0;3]);
        let red = sample([255;3], NightTint { hue_deg: 0, ..tint }, 1.0);
        let yellow = sample([255;3], NightTint { hue_deg: 60, ..tint }, 1.0);
        assert_eq!(red[1], red[2]);
        assert_eq!(yellow[0], yellow[1]);
        assert!(red[1] < yellow[1]);
        let low = NightTint { shadow_pct: -100, ..tint };
        let high = NightTint { shadow_pct: 100, ..tint };
        assert!(sample([64;3], low, 1.0)[2] > sample([64;3], high, 1.0)[2]);
        assert_eq!(sample([255;3], low, 1.0), sample([255;3], high, 1.0));
        assert!(sample([255;3], NightTint { peak_pct: 50, ..tint }, 1.0)[2] > red[2]);
    }

    #[test]
    fn w52_night_uses_day_base_once_and_never_upgrades_a_bypass() {
        let _guard = super::super::tests::CTM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let day = DisplayColorParams { temperature_k: 5200, ..Default::default() }
            .with_colorblind(ColorblindFilterMode::Protanopia, 0.5);
        let params = DisplayColorParams { night_mode_enabled: true, night_mode_strength: 0.8, ..day };
        let tint = NightTint::default();
        for plan in [ColorPassPlan::Identity, evaluate(&params,true,false,false),
            evaluate(&params,false,true,false), evaluate(&params,false,false,true)] {
            assert_eq!(attach(plan,tint,0.8,&params),plan);
        }
        let fallback = evaluate(&params,false,false,false);
        let plan = attach(fallback,tint,0.8,&params);
        assert_eq!(attach(plan,tint,0.8,&params),plan);
        let ColorPassPlan::Tier2ViewportOverlay { night: Some(night), tint_rgba, .. } = plan else { panic!() };
        let ColorPassPlan::Tier2ViewportOverlay { tint_rgba: base, .. } = evaluate(&day,false,false,false) else { panic!() };
        assert_eq!(night.base,base);
        assert_ne!(night.base,tint_rgba);
        let ctx = Context::default();
        assert!(!advanced_night_available(&ctx));
        assert!(!advanced_night_applied(&ctx,tint,0.8));
        assert_eq!(with_advanced_night(&ctx,fallback,None,Some(0.8),&params),fallback);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        for eligible in [false,true] {
            let mut out = ctx.run_ui(Default::default(), |ui| paint_root_color_pass(ui.ctx(),&plan,eligible));
            out.textures_delta.clear();
            assert_eq!(out.shapes.iter().filter(|s| matches!(s.shape,egui::Shape::Rect(_))).count(),1);
            assert!(!out.shapes.iter().any(|s| matches!(s.shape,egui::Shape::Callback(_))));
        }
    }

    #[test]
    fn w52_night_receipts_are_single_frame_and_wake_bound() {
        let scope = Scope { frame: 1, screen: Rect::ZERO, ppp: 1.0, wake: 3 };
        let next = Scope { frame: 2, ..scope };
        assert!(next.follows(scope));
        for stale in [scope, Scope { frame: 3, ..next }, Scope { wake: 4, ..next },
            Scope { ppp: 1.5, ..next }, Scope { screen: Rect::NOTHING, ..next }] {
            assert!(!stale.follows(scope));
        }
        let ctx = Context::default();
        let grade = NightPass { tint: NightTint::default(), strength: 0.5, base: [0; 4] };
        ctx.data_mut(|d| {
            d.insert_temp(receipt_key(), Receipt { scope, applied: Some(grade) });
            d.insert_temp(request_key(), next);
        });
        assert_eq!(receipt(&ctx, next).unwrap().applied, Some(grade));
        paint_root_color_pass(&ctx, &ColorPassPlan::Identity, false);
        assert!(receipt(&ctx, next).is_none());
        assert!(ctx.data(|d| d.get_temp::<Scope>(request_key())).is_none());
    }
}
