//! SDR root only. The legacy mesh remains the fallback between two ordered
//! Glow callbacks. Successful grading replaces it from the *untinted* source.
use super::{ColorPassPlan, DisplayColorParams, MAX_TIER2_TINT_ALPHA};
use super::ColorOutputIdentity;
use crate::bigpicture::system::display_ergonomics::NightTint;
use egui::{Context, Id, Rect, ViewportId};
use std::sync::Arc;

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
    if cfg!(all(target_os = "linux", target_arch = "aarch64")) && ctx.viewport_id() == ViewportId::ROOT {
        ctx.data_mut(|d| d.remove::<PreparedNight>(prepared_key()));
        if let (Some(tint), Some(strength)) = (tint, strength)
            && let Some(scope) = Scope::current(ctx)
        {
            let plan = attach(plan, tint, strength, params);
            if matches!(plan, ColorPassPlan::Tier2ViewportOverlay { night: Some(_), .. }) {
                // Read-only plan callers do not queue a draw. The final root
                // paint may consume this exact plan only on the same scope.
                scope.prepare(ctx, plan);
            }
            return plan;
        }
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

type ObservedOutput = (u64, Option<ColorOutputIdentity>);

// The GL preparation/actual draw witness needs the same typed SDR veto as
// the viewport and native drawer. A raw false HDR flag alone is insufficient.
fn advanced_sdr_observed(output: super::ColorOutputObservation) -> bool {
    output.managed && output.hdr == Some(false) && output.direct_scanout == Some(false)
        && !output.hdr_protected(false, false)
}

// The independent veto reads may straddle a broker publication or a wake.
// One old SDR sample plus a later false veto is not a current output proof.
// Read the same passive broker again after those checks; a normal new flip
// on the same activation is fine, but an output replacement or protection
// change must retire the offer rather than rebind it.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn checked_safe_output(
    mut wake_now: impl FnMut() -> u64,
    mut sample: impl FnMut(u64) -> Option<(ColorOutputIdentity, super::ColorOutputObservation)>,
    mut veto: impl FnMut() -> bool,
) -> Option<ObservedOutput> {
    let wake = wake_now();
    let (identity, observed) = sample(wake)?;
    if !advanced_sdr_observed(observed) || veto() { return None; }
    let (latest, observed) = sample(wake)?;
    (latest == identity && advanced_sdr_observed(observed) && !veto()
        && wake_now() == wake).then_some((wake, Some(identity)))
}

fn safe_output() -> Option<ObservedOutput> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return checked_safe_output(
            crate::odin_resume::recovery::global_wake_epoch,
            |wake| {
                let output = super::scoped_color_feedback_for_wake(wake)?;
                Some((super::color_output_identity(&output)?, output.color_observation()))
            },
            || super::live_output_hdr_active() || super::live_direct_scanout_active()
                || super::live_compositor_supports_ctm(),
        );
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scope {
    frame: u64,
    screen: Rect,
    ppp: f32,
    output: ObservedOutput,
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
        let output = safe_output()?;
        (screen.is_finite() && screen.is_positive() && ppp.is_finite() && ppp > 0.0)
            .then_some(Self { frame: ctx.cumulative_frame_nr(), screen, ppp, output })
    }
    fn follows(self, previous: Self) -> bool {
        self.output.1.is_some()
            && previous.frame.checked_add(1) == Some(self.frame)
            && Self { frame: self.frame, ..previous } == self
    }

    fn prepare(self, ctx: &Context, plan: ColorPassPlan) {
        ctx.data_mut(|d| d.insert_temp(prepared_key(), PreparedNight { scope: self, plan }));
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn offer(self, ctx: &Context) -> Offer {
        // The same frame/output can close and reopen with identical settings.
        // A retained callback keeps its allocation alive, so reissue after
        // retirement cannot accidentally authorize it again (even on wrap).
        let token = Arc::new(());
        ctx.data_mut(|d| d.insert_temp(offer_key(), Arc::clone(&token)));
        Offer { scope: self, token }
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
struct Offer {
    scope: Scope,
    token: Arc<()>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Offer {
    fn is_offered(&self, ctx: &Context) -> bool {
        ctx.data(|d| d.get_temp::<Arc<()>>(offer_key()))
            .is_some_and(|current| Arc::ptr_eq(&self.token, &current))
    }

    fn admits_output(&self, ctx: &Context, current: Option<Scope>, ppp: f32) -> bool {
        self.scope.output.1.is_some() && self.is_offered(ctx)
            && current == Some(self.scope) && self.scope.ppp == ppp
    }

    fn admits_draw(&self, ctx: &Context, current: Option<Scope>) -> bool {
        self.is_offered(ctx) && current.is_some_and(|now| now.follows(self.scope))
    }
}

#[derive(Clone, Copy)]
struct PreparedNight {
    scope: Scope,
    plan: ColorPassPlan,
}

fn prepared_key() -> Id { Id::unique("night-sdr-prepared-plan") }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn admits_prepared_night(ctx: &Context, current: Option<Scope>, plan: &ColorPassPlan) -> bool {
    let prepared = ctx.data_mut(|d| {
        let prepared = d.get_temp::<PreparedNight>(prepared_key());
        d.remove::<PreparedNight>(prepared_key());
        prepared
    });
    prepared.is_some_and(|p| {
        p.scope.output.1.is_some() && current == Some(p.scope) && *plan == p.plan
    })
}

#[derive(Clone, Copy)]
struct Receipt {
    scope: Scope,
    applied: Option<NightPass>,
}

fn receipt_key() -> Id { Id::unique("night-sdr-executed") }
fn request_key() -> Id { Id::unique("night-sdr-settings-visible") }
fn offer_key() -> Id { Id::unique("night-sdr-root-frame-offer") }

fn receipt(ctx: &Context, scope: Scope) -> Option<Receipt> {
    ctx.data(|d| d.get_temp::<Receipt>(receipt_key())).filter(|r| scope.follows(r.scope))
}

// Do not project last frame's capability or grade if the current witness
// changes while the execution receipt is being read. In particular a same-
// wake output activation or a managed-to-protected transition is not a
// confirmation of the old grade in the reopened window.
fn current_night_receipt(
    ctx: &Context, mut current: impl FnMut(&Context) -> Option<Scope>,
) -> Option<(Scope, Option<Receipt>)> {
    let scope = current(ctx)?;
    let previous = receipt(ctx, scope);
    (current(ctx) == Some(scope)).then_some((scope, previous))
}

pub(crate) fn advanced_night_available(ctx: &Context) -> bool {
    let Some((scope, previous)) = current_night_receipt(ctx, Scope::current) else { return false };
    ctx.data_mut(|d| d.insert_temp(request_key(), scope));
    previous.is_some()
}

pub(crate) fn advanced_night_applied(ctx: &Context, tint: NightTint, strength: f32) -> bool {
    current_night_receipt(ctx, Scope::current).and_then(|(_, previous)| previous)
        .and_then(|r| r.applied)
        .is_some_and(|pass| pass.tint == tint && pass.strength == strength)
}

pub(crate) fn retire_root_night(ctx: &Context) {
    if ctx.viewport_id() == ViewportId::ROOT {
        ctx.data_mut(|d| {
            d.remove::<PreparedNight>(prepared_key());
            d.remove::<Receipt>(receipt_key());
            d.remove::<Scope>(request_key());
            d.remove::<Arc<()>>(offer_key());
        });
    }
}

pub(crate) fn paint_root_color_pass(ctx: &Context, plan: &ColorPassPlan, eligible: bool) {
    if !eligible {
        retire_root_night(ctx);
        return super::paint_tier2_color_pass(ctx, plan);
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    let current = Scope::current(ctx);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if matches!(plan, ColorPassPlan::Tier2ViewportOverlay { night: Some(_), .. })
        && !admits_prepared_night(ctx, current, plan)
    {
        // A switch during plan handoff retires both the GPU replacement
        // and its old tint for this frame. The next pass selects a fresh route.
        retire_root_night(ctx);
        ctx.request_repaint();
        return;
    }
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(scope) = current {
        let request = match *plan {
            ColorPassPlan::Tier2ViewportOverlay { night, tint_rgba, .. } => Some((night, tint_rgba)),
            ColorPassPlan::Identity => Some((None, [0; 4])),
            _ => None,
        };
        let probe = ctx.data(|d| d.get_temp::<Scope>(request_key()) == Some(scope));
        if let Some((night, fallback)) = request && (night.is_some() || probe) {
            let offer = scope.offer(ctx);
            let plugin = ctx.plugin_or_default::<gl::FinalPass>();
            plugin.lock().queue(offer, night, fallback);
            if night.is_none() {
                super::paint_tier2_color_pass(ctx, plan);
            }
            return;
        }
    }
    retire_root_night(ctx);
    super::paint_tier2_color_pass(ctx, plan);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_advanced_night_requires_actual_sdr_not_only_false_signaling() {
        use crate::bigpicture::color_pass::{ColorOutputObservation, OutputColorMapping};
        let sdr = ColorOutputObservation { managed: true, hdr: Some(false),
            direct_scanout: Some(false), mapping: OutputColorMapping::Legacy };
        assert!(advanced_sdr_observed(sdr));
        for mapping in [OutputColorMapping::NativePq, OutputColorMapping::StandardPq,
            OutputColorMapping::Auto, OutputColorMapping::Unconfirmed] {
            assert!(!advanced_sdr_observed(ColorOutputObservation { mapping, ..sdr }));
        }
        assert!(!advanced_sdr_observed(ColorOutputObservation { managed: false, ..sdr }));
        assert!(!advanced_sdr_observed(ColorOutputObservation { hdr: None, ..sdr }));
        assert!(!advanced_sdr_observed(ColorOutputObservation { direct_scanout: None, ..sdr }));
        assert!(!advanced_sdr_observed(ColorOutputObservation { direct_scanout: Some(true), ..sdr }));
        assert!(advanced_sdr_observed(sdr));
    }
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
        {
            let mut textures = crate::test_textures::FrameTextures::default();
            for eligible in [false,true] {
                let mut out = ctx.run_ui(Default::default(), |ui| paint_root_color_pass(ui.ctx(),&plan,eligible));
                textures.finish(&mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(s.shape,egui::Shape::Rect(_))).count(),1);
                assert!(!out.shapes.iter().any(|s| matches!(s.shape,egui::Shape::Callback(_))));
            }
        }
    }

    #[test]
    fn w52_night_receipts_are_single_frame_and_wake_bound() {
        let first_output = ColorOutputIdentity { node: 5, activation: 39 };
        let scope = Scope { frame: 1, screen: Rect::ZERO, ppp: 1.0, output: (3, Some(first_output)) };
        let next = Scope { frame: 2, ..scope };
        assert!(next.follows(scope));
        let unidentified = Scope { output: (3, None), ..scope };
        assert!(!Scope { frame: 2, ..unidentified }.follows(unidentified));
        for stale in [scope, Scope { frame: 3, ..next }, Scope { output: (4, Some(first_output)), ..next },
            Scope { output: (3, Some(ColorOutputIdentity { node: 6, activation: 40 })), ..next },
            Scope { output: (3, Some(ColorOutputIdentity { activation: 40, ..first_output })), ..next },
            Scope { output: (3, None), ..next },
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

    #[test]
    fn m42v_night_readback_rechecks_output_before_reporting_the_grade() {
        let ctx = Context::default();
        let output = ColorOutputIdentity { node: 7, activation: 9 };
        let first = Scope { frame: 20, screen: Rect::from_min_size(egui::Pos2::ZERO,
            egui::vec2(80.0, 60.0)), ppp: 1.0, output: (4, Some(output)) };
        let current = Scope { frame: 21, ..first };
        let switched = Scope { output: (4, Some(ColorOutputIdentity { activation: 10, ..output })), ..current };
        let woken = Scope { output: (5, Some(output)), ..current };
        let old = NightPass { tint: NightTint::default(), strength: 0.5, base: [0; 4] };
        ctx.data_mut(|d| d.insert_temp(receipt_key(), Receipt { scope: first, applied: Some(old) }));

        let read = |first, last| {
            let mut scopes = [first, last].into_iter();
            current_night_receipt(&ctx, |_| scopes.next().unwrap())
        };
        assert_eq!(read(Some(current), Some(current)).unwrap().1.unwrap().applied, Some(old));
        for changed in [Some(switched), Some(woken), None] {
            assert!(read(Some(current), changed).is_none());
        }
        assert!(read(Some(switched), Some(switched)).unwrap().1.is_none());
        let new = NightPass { strength: 0.75, ..old };
        ctx.data_mut(|d| d.insert_temp(receipt_key(),
            Receipt { scope: Scope { frame: first.frame, ..switched }, applied: Some(new) }));
        assert_eq!(read(Some(switched), Some(switched)).unwrap().1.unwrap().applied, Some(new));
    }

    #[test]
    fn w52_night_prepared_plan_cannot_rebind_to_a_new_output_or_grade() {
        let ctx = Context::default();
        let output = ColorOutputIdentity { node: 7, activation: 9 };
        let scope = Scope {
            frame: 10,
            screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0, 60.0)),
            ppp: 1.0,
            output: (2, Some(output)),
        };
        let warm = DisplayColorParams {
            temperature_k: 2700,
            night_mode_enabled: true,
            night_mode_strength: 0.8,
            ..Default::default()
        };
        let cold = DisplayColorParams { temperature_k: 9300, ..warm };
        let grade = |params: &DisplayColorParams| {
            attach(evaluate(params, false, false, false), NightTint::default(), 0.8, params)
        };
        let warm = grade(&warm);
        let cold = grade(&cold);
        assert!(matches!(warm, ColorPassPlan::Tier2ViewportOverlay { night: Some(_), .. }));
        assert!(matches!(cold, ColorPassPlan::Tier2ViewportOverlay { night: Some(_), .. }));
        assert_ne!(warm, cold, "same Night Tint and strength do not identify the whole color plan");
        for current in [
            None,
            Some(Scope { frame: 11, ..scope }),
            Some(Scope { output: (3, Some(output)), ..scope }),
            Some(Scope { output: (2, None), ..scope }),
            Some(Scope { output: (2, Some(ColorOutputIdentity { activation: 10, ..output })), ..scope }),
            Some(Scope { output: (2, Some(ColorOutputIdentity { node: 8, ..output })), ..scope }),
        ] {
            scope.prepare(&ctx, warm);
            assert!(!admits_prepared_night(&ctx, current, &warm));
        }
        for ppp in [1.25, 1.42, 1.5] {
            scope.prepare(&ctx, warm);
            assert!(!admits_prepared_night(&ctx, Some(Scope { ppp, ..scope }), &warm));
        }

        scope.prepare(&ctx, warm);
        scope.prepare(&ctx, cold);
        assert!(!admits_prepared_night(&ctx, Some(scope), &warm));
        scope.prepare(&ctx, cold);
        assert!(admits_prepared_night(&ctx, Some(scope), &cold));
        assert!(!admits_prepared_night(&ctx, Some(scope), &cold));

        scope.prepare(&ctx, cold);
        retire_root_night(&ctx);
        assert!(!admits_prepared_night(&ctx, Some(scope), &cold));
    }

    #[test]
    fn w52_night_output_and_gpu_draw_reject_retired_or_replaced_scope() {
        let ctx = Context::default();
        let output = ColorOutputIdentity { node: 7, activation: 9 };
        let queued = Scope {
            frame: 10,
            screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(80.0, 60.0)),
            ppp: 1.0,
            output: (2, Some(output)),
        };
        let next = Scope { frame: 11, ..queued };
        let ticket = queued.offer(&ctx);
        assert!(ticket.admits_output(&ctx, Some(queued), 1.0));
        assert!(ticket.admits_draw(&ctx, Some(next)));
        assert!(!ticket.admits_output(&ctx, Some(queued), 1.25));
        let switched = Scope { output: (2, Some(ColorOutputIdentity { activation: 10, ..output })), ..queued };
        assert!(!ticket.admits_output(&ctx, Some(switched), 1.0));
        assert!(!ticket.admits_draw(&ctx, Some(Scope { frame: next.frame, ..switched })));
        assert!(!ticket.admits_output(&ctx, None, 1.0));
        assert!(!ticket.admits_draw(&ctx, None));
        let unidentified = Scope { output: (2, None), ..queued };
        let unknown = unidentified.offer(&ctx);
        assert!(!unknown.admits_output(&ctx, Some(unidentified), 1.0));
        assert!(!unknown.admits_draw(&ctx, Some(Scope { frame: next.frame, ..unidentified })));
        let ticket = queued.offer(&ctx);

        // A game host takeover in the same UI pass must not leave an old
        // CPU fallback or GPU replacement to race the current legacy route.
        retire_root_night(&ctx);
        assert!(!ticket.admits_output(&ctx, Some(queued), 1.0));
        assert!(!ticket.admits_draw(&ctx, Some(next)));
        let next_ticket = next.offer(&ctx);
        assert!(next_ticket.admits_output(&ctx, Some(next), 1.0));
        assert!(!ticket.admits_draw(&ctx, Some(next)));
    }

    #[test]
    fn m26o_same_frame_reopen_or_regrade_never_revives_a_retired_offer() {
        let ctx = Context::default();
        let now = Scope {
            frame: 12, screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(16., 16.)),
            ppp: 1., output: (3, Some(ColorOutputIdentity { node: 5, activation: 10 })),
        };
        let draw = Some(Scope { frame: now.frame + 1, ..now });
        let old = now.offer(&ctx);
        assert!(old.admits_output(&ctx, Some(now), 1.) && old.admits_draw(&ctx, draw));
        retire_root_night(&ctx);                      // HDR handoff / night off
        let reopened = now.offer(&ctx);               // same frame and the same physical output
        assert!(!old.admits_output(&ctx, Some(now), 1.) && !old.admits_draw(&ctx, draw));
        assert!(reopened.admits_output(&ctx, Some(now), 1.) && reopened.admits_draw(&ctx, draw));
        let replacement = now.offer(&ctx);            // even a regrade without a retirement boundary
        assert!(!reopened.admits_output(&ctx, Some(now), 1.) && !reopened.admits_draw(&ctx, draw));
        assert!(!old.is_offered(&ctx));
        assert!(replacement.admits_output(&ctx, Some(now), 1.));
        assert!(replacement.admits_draw(&ctx, draw));
        assert!(!replacement.admits_draw(&ctx, Some(now)));
    }

    #[test]
    fn m53z_night_output_rechecks_broker_after_veto_and_wake() {
        use crate::bigpicture::color_pass::{ColorOutputObservation, OutputColorMapping};
        let id = ColorOutputIdentity { node: 7, activation: 19 };
        let replacement = ColorOutputIdentity { node: 8, activation: 20 };
        let sdr = ColorOutputObservation { managed: true, hdr: Some(false),
            direct_scanout: Some(false), mapping: OutputColorMapping::Legacy };
        let check = |latest, wake_after, final_veto| {
            let mut samples = [Some((id, sdr)), latest].into_iter();
            let mut wakes = [4, wake_after].into_iter();
            let mut vetoes = [false, final_veto].into_iter();
            checked_safe_output(|| wakes.next().unwrap(), |wake| {
                assert_eq!(wake, 4);
                samples.next().unwrap()
            }, || vetoes.next().unwrap())
        };
        assert_eq!(check(Some((id, sdr)), 4, false), Some((4, Some(id))));
        for latest in [
            None,
            Some((replacement, sdr)),
            Some((ColorOutputIdentity { activation: 20, ..id }, sdr)),
            Some((id, ColorOutputObservation { hdr: None, ..sdr })),
            Some((id, ColorOutputObservation { hdr: Some(true), ..sdr })),
            Some((id, ColorOutputObservation { direct_scanout: Some(true), ..sdr })),
            Some((id, ColorOutputObservation { direct_scanout: None, ..sdr })),
            Some((id, ColorOutputObservation { managed: false, ..sdr })),
            Some((id, ColorOutputObservation { mapping: OutputColorMapping::Auto, ..sdr })),
            Some((id, ColorOutputObservation { mapping: OutputColorMapping::Unconfirmed, ..sdr })),
        ] {
            assert_eq!(check(latest, 4, false), None, "old SDR offer cannot cross the second broker sample");
        }
        assert_eq!(check(Some((id, sdr)), 5, false), None, "wake during the read");
        assert_eq!(check(Some((id, sdr)), 4, true), None, "late independent protection/CTM");
        // New output/wake must acquire its own proof. Old GPU/readback
        // receipts cannot return just because the drawer reopened.
        let fresh = checked_safe_output(|| 5, |_| Some((replacement, sdr)), || false).unwrap();
        let ctx = Context::default();
        let old = Scope { frame: 30, screen: Rect::from_min_size(egui::Pos2::ZERO,
            egui::vec2(200., 120.)), ppp: 1., output: (4, Some(id)) };
        let new = Scope { frame: 31, output: fresh, ..old };
        let grade = NightPass { tint: NightTint::default(), strength: 0.6, base: [0; 4] };
        let old_offer = old.offer(&ctx);
        ctx.data_mut(|d| d.insert_temp(receipt_key(), Receipt { scope: old, applied: Some(grade) }));
        assert!(!old_offer.admits_draw(&ctx, Some(new)));
        assert!(current_night_receipt(&ctx, |_| Some(new)).unwrap().1.is_none());
        let new_offer = new.offer(&ctx);
        assert!(new_offer.admits_output(&ctx, Some(new), 1.));
        assert!(!old_offer.is_offered(&ctx));
        ctx.data_mut(|d| d.insert_temp(receipt_key(), Receipt { scope: new, applied: Some(grade) }));
        let following = Scope { frame: 32, ..new };
        assert_eq!(current_night_receipt(&ctx, |_| Some(following)).unwrap().1.unwrap().applied, Some(grade));
    }

    #[test]
    fn m56n_midnight_hdr_and_confirmed_day_regrade_never_reuse_old_base() {
        use crate::bigpicture::system::display_ergonomics::{
            NightModeConfig, NightModeSchedule, NightModeStatus, NightWallTime,
        };
        use super::super::{ColorPreset, DisplayColorEngine, HdrColorGuard};
        let _guard = super::super::tests::CTM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tint = NightTint { hue_deg: 32, peak_pct: 85, shadow_pct: -40 };
        let mut cfg = NightModeConfig {
            enabled: true, use_schedule: true, schedule: NightModeSchedule::from_hm(22, 0, 5, 0),
            color_temp_kelvin: 3400, advanced: Some(tint),
        };
        let at = |second, minute| NightWallTime::from_parts(second, minute).unwrap();
        // Keep an independent timed override one hour past the scheduled end.
        let start = at(32 * 86400 + 23 * 3600, 23 * 60);
        let midnight = at(33 * 86400, 0);
        let after_schedule = at(33 * 86400 + 5 * 3600, 5 * 60);
        let deadline = 33 * 86400 + 6 * 3600;
        assert_eq!(cfg.set_manual_until_morning_at(true, Some((start, deadline))), Ok(true));
        let original = cfg;
        let mut engine = DisplayColorEngine::default();
        engine.settings.set_temperature_k(5200);
        engine.settings.set_vibrancy(1.2);
        let strength = 3100.0_f32 / 3800.0; // 3400 K target, D65-to-2700 range.
        let input = |engine: &DisplayColorEngine, active| {
            engine.to_pass_params(active, if active { strength } else { 0.0 })
                .with_colorblind(ColorblindFilterMode::Protanopia, 0.5)
        };
        let plan = |engine: &DisplayColorEngine, active, hdr| {
            let curve = input(engine, active);
            let basic = curve.with_confirmed_night_target(cfg.clamped_kelvin());
            let fallback = evaluate(&basic, hdr, false, false);
            attach(fallback, tint, if active { strength } else { 0.0 }, &curve)
        };
        let expected_base = |engine: &DisplayColorEngine| {
            let ColorPassPlan::Tier2ViewportOverlay { tint_rgba, night: None, .. }
                = evaluate(&input(engine, false), false, false, false) else { panic!() };
            tint_rgba
        };
        let check_active = |engine: &DisplayColorEngine| {
            let grade = plan(engine, true, false);
            let ColorPassPlan::Tier2ViewportOverlay { night: Some(night), .. } = grade else { panic!() };
            assert_eq!(night.base, expected_base(engine));
            assert_eq!(night.strength, strength);
            assert_eq!(attach(grade, tint, strength, &input(engine, true)), grade);
            grade
        };
        for now in [start, midnight, after_schedule] {
            assert_eq!(cfg.evaluate_at(Some(now), false, false).status, NightModeStatus::Active);
            assert_eq!(cfg.evaluate_at(Some(now), false, true).status, NightModeStatus::BypassedForHdr);
        }
        let original_grade = check_active(&engine);
        let ctx = Context::default();
        let scope = Scope { frame: 20, screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(120., 80.)),
            ppp: 1., output: (17, Some(ColorOutputIdentity { node: 6, activation: 1 })) };
        let old = scope.offer(&ctx);
        scope.prepare(&ctx, original_grade);
        assert!(old.admits_draw(&ctx, Some(Scope { frame: 21, ..scope })));
        // HDR handoff revokes the old prepared curve and receipt. Preference
        // changes while protected are not an excuse to restore an old day plan.
        assert_eq!(plan(&engine, true, true), ColorPassPlan::BypassedForHdr);
        retire_root_night(&ctx);
        assert!(!old.is_offered(&ctx));
        assert!(!admits_prepared_night(&ctx, Some(scope), &original_grade));
        engine.hdr_guard = HdrColorGuard::HDR_ACTIVE;
        engine.settings.set_temperature_k(7900);
        engine.settings.set_vibrancy(1.35);
        assert_eq!(engine.to_pass_params(true, strength), DisplayColorParams::default());
        engine.hdr_guard = HdrColorGuard::SDR;
        assert_eq!(engine.settings.preset, ColorPreset::Custom);
        let current_grade = check_active(&engine);
        assert_ne!(current_grade, original_grade);
        assert_ne!(expected_base(&engine), expected_base(&DisplayColorEngine::default()));
        let fresh = scope.offer(&ctx);
        scope.prepare(&ctx, current_grade);
        assert!(!old.is_offered(&ctx));
        assert!(fresh.admits_output(&ctx, Some(scope), 1.));
        assert!(admits_prepared_night(&ctx, Some(scope), &current_grade));
        assert!(!admits_prepared_night(&ctx, Some(scope), &current_grade));
        // Crossing the timed deadline retires the manual lease; a late
        // clock rollback cannot resuscitate it. Daytime color remains current.
        assert_eq!(cfg.evaluate_at(Some(at(deadline, 6 * 60)), false, false).status,
            NightModeStatus::ScheduledInactive);
        assert_eq!(cfg.evaluate_at(Some(after_schedule), false, false).status,
            NightModeStatus::ScheduledInactive);
        assert_eq!(cfg, original);
        assert_eq!(plan(&engine, false, false), evaluate(&input(&engine, false), false, false, false));
        retire_root_night(&ctx);
        assert!(!fresh.is_offered(&ctx));
    }

    #[test]
    fn m56n_strength_sweep_is_linear_light_and_rejects_invalid_samples() {
        let tint = NightTint { hue_deg: 32, peak_pct: 85, shadow_pct: -40 };
        for rgb in [[24, 95, 192], [180, 180, 180], [230, 100, 17]] {
            let end = advanced_night_sample(rgb, tint, 1.0);
            let mut previous = rgb;
            // The transfer is linear light, not byte-space. Quantization
            // permits roughly two byte steps after encoding and rounding.
            for i in 0..=16 {
                let s = i as f32 / 16.0;
                let sample = advanced_night_sample(rgb, tint, s);
                for channel in 0..3 {
                    let a = linear(f32::from(rgb[channel]) / 255.0);
                    let b = linear(f32::from(end[channel]) / 255.0);
                    let observed = linear(f32::from(sample[channel]) / 255.0);
                    assert!((observed - (a + (b - a) * s)).abs() <= 0.013);
                    if end[channel] >= rgb[channel] {
                        assert!(sample[channel] >= previous[channel] && sample[channel] <= end[channel]);
                    } else {
                        assert!(sample[channel] <= previous[channel] && sample[channel] >= end[channel]);
                    }
                }
                previous = sample;
            }
            for s in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25, 1.01, -0.0] {
                assert_eq!(advanced_night_sample(rgb, tint, s), rgb);
            }
            for invalid in [NightTint { hue_deg: 61, ..tint }, NightTint { peak_pct: 49, ..tint },
                NightTint { peak_pct: 101, ..tint }, NightTint { shadow_pct: -101, ..tint },
                NightTint { shadow_pct: 101, ..tint }] {
                assert_eq!(advanced_night_sample(rgb, invalid, 1.0), rgb);
                let params = DisplayColorParams { night_mode_enabled: true, night_mode_strength: 1.0,
                    temperature_k: 5200, ..Default::default() };
                let fallback = evaluate(&params, false, false, false);
                assert_eq!(attach(fallback, invalid, 1.0, &params), fallback);
            }
        }
    }
}
