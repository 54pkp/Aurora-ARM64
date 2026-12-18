//! M5 controller overview: read-only observations, not input configuration.
//! Layout and colours follow cbe4aa5c; only the Settings navigation from
//! def70c08 is retained. The host owns observing pads and changing pages.

use client::{ControllerFamily, DetectedController, DetectionSnapshot};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::AppId;
use ui::{icons, widgets as w};

use super::super::focus::Focus;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpPalette};
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::primitives::{self, SpButtonKind};

const TOP_BACKGROUND: Color32 = Color32::from_rgb(0x0a, 0x0e, 0x13);
const MAX_VISIBLE_PADS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerInputPreference {
    FollowDefault,
    Enabled,
    Disabled,
    Unknown,
}

impl ControllerInputPreference {
    pub(crate) fn from_override(value: u8) -> Self {
        match value {
            0 => Self::FollowDefault,
            1 => Self::Enabled,
            2 => Self::Disabled,
            _ => Self::Unknown,
        }
    }
}

pub(crate) struct ControllerOverviewModel<'a> {
    pub app_id: AppId,
    pub game_title: &'a str,
    /// These are preferences, not evidence a physical device is connected.
    pub steam_input_preference: ControllerInputPreference,
    pub virtual_target_label: Option<&'a str>,
    /// Current snapshot obtained by the host's existing controller observer.
    /// Pass None during initialization or when the host cannot attest freshness.
    pub observed: Option<&'a DetectionSnapshot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControllerOverviewAction {
    OpenControllerSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    NotObserved,
    NoDevices,
    Detected(usize),
}

fn observation(snapshot: Option<&DetectionSnapshot>) -> Observation {
    match snapshot.filter(|snapshot| !snapshot.backend.trim().is_empty()) {
        None => Observation::NotObserved,
        Some(snapshot) if snapshot.controllers.is_empty() => Observation::NoDevices,
        Some(snapshot) => Observation::Detected(snapshot.controllers.len()),
    }
}

fn has_input(pad: &DetectedController) -> bool {
    matches!(pad.backend, "SDL3" | "XInput" | "evdev" | "js")
}

fn device_glyph_family(pad: &DetectedController) -> Option<GlyphFamily> {
    if !has_input(pad) {
        return None;
    }
    match pad.family {
        ControllerFamily::Xbox => Some(GlyphFamily::Xbox),
        ControllerFamily::PlayStation => Some(GlyphFamily::PlayStation),
        ControllerFamily::SwitchPro => Some(GlyphFamily::Nintendo),
        // Neither a virtual target nor an unverified name becomes a glyph
        // family. Odin may expose a Valve VID/PID, so corroborate the name.
        ControllerFamily::Generic
            if pad.vendor_id == 0x28de
                && pad.product_id == 0x1205
                && pad.name.to_ascii_lowercase().contains("steam deck") =>
        {
            Some(GlyphFamily::SteamDeck)
        }
        ControllerFamily::Generic => None,
    }
}

fn safe_device_label(pad: &DetectedController) -> String {
    let label = pad
        .name
        .chars()
        .filter(|c| !matches!(
            c,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
        ))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let label = label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(80)
        .collect::<String>();
    if label.is_empty() {
        t!("Controller").to_owned()
    } else {
        label.trim_end().to_owned()
    }
}

pub(crate) fn settings_id(app_id: AppId) -> Id {
    Id::unique(("bp-game-controller-settings", app_id))
}

/// Paint a status section. The caller can retain the legacy controls below
/// this section; selecting settings is the only event this painter can emit.
pub(crate) fn draw_controller_overview(
    ui: &Ui,
    focus: &mut Focus,
    view: Rect,
    top: f32,
    scale: f32,
    model: &ControllerOverviewModel<'_>,
) -> (f32, Option<ControllerOverviewAction>) {
    if !primitives::rect_is_finite(view) || !view.is_positive() || !top.is_finite() {
        return (0.0, None);
    }
    let s = primitives::sanitize_scale(scale);
    let p = ui.painter().with_clip_rect(view.intersect(ui.clip_rect()));
    let section_w = (view.width() * 0.66)
        .clamp(580.0 * s, 800.0 * s)
        .min((view.width() - 32.0 * s).max(1.0));
    let left = view.center().x - section_w * 0.5;
    let right = left + section_w;
    let state = observation(model.observed);
    let shown = match state {
        Observation::Detected(count) => count.min(MAX_VISIBLE_PADS),
        Observation::NotObserved | Observation::NoDevices => 0,
    };
    let top_layout_h = 176.0 * s;
    let bottom_layout_h = (106.0 + 44.0 * shown as f32) * s;
    p.rect_filled(
        Rect::from_min_max(pos2(view.left(), top), pos2(view.right(), top + top_layout_h)),
        CornerRadius::ZERO, TOP_BACKGROUND,
    );
    p.rect_filled(
        Rect::from_min_max(
            pos2(view.left(), top + top_layout_h),
            pos2(view.right(), top + top_layout_h + bottom_layout_h),
        ),
        CornerRadius::ZERO, SpPalette::GREYNEUTRAL_2,
    );
    paint::line(
        &p, pos2(left, top + 24.0 * s), Align2::LEFT_TOP, model.game_title,
        w::font_bold(28.0 * s), SpPalette::HIGH_EMPHASIS, section_w,
    );
    let pill = Rect::from_min_size(pos2(left, top + 68.0 * s), vec2(section_w, 80.0 * s));
    p.rect_filled(pill, primitives::corner_radius(SpMetrics::RADIUS_SM * s), SpPalette::GREYNEUTRAL_6);
    let input = match model.steam_input_preference {
        ControllerInputPreference::FollowDefault => t!("Use the default settings"),
        ControllerInputPreference::Enabled => t!("Enabled"),
        ControllerInputPreference::Disabled => t!("Disabled"),
        ControllerInputPreference::Unknown => t!("Unknown"),
    };
    paint::line(
        &p, pos2(left + 12.0 * s, top + 89.0 * s), Align2::LEFT_CENTER,
        &format!("{}: {input}", t!("Steam Input")), w::font(14.0 * s),
        SpPalette::HIGH_EMPHASIS, (section_w - 24.0 * s).max(1.0),
    );
    if let Some(target) = model.virtual_target_label {
        paint::line(
            &p, pos2(left + 12.0 * s, top + 124.0 * s), Align2::LEFT_CENTER,
            &format!("{}: {target}", t!("Virtual controller target")), w::font(14.0 * s),
            SpPalette::GREYNEUTRAL_12, (section_w - 24.0 * s).max(1.0),
        );
    }

    let mut y = top + top_layout_h + 16.0 * s;
    let heading = match state {
        Observation::NotObserved => t!("Input unavailable").to_owned(),
        Observation::NoDevices => t!("No controllers detected").to_owned(),
        Observation::Detected(count) => format!("{} ({count})", t!("Controller")),
    };
    paint::line(&p, pos2(left, y), Align2::LEFT_TOP, &heading, w::font_semibold(16.0 * s),
        SpPalette::HIGH_EMPHASIS, section_w);
    y += 28.0 * s;
    if let Some(snapshot) = model.observed {
        for pad in snapshot.controllers.iter().take(shown) {
            let cy = y + 19.0 * s;
            let family = device_glyph_family(pad);
            let has_glyphs = family.is_some() && section_w >= 220.0 * s;
            if let Some(family) = family.filter(|_| has_glyphs) {
                for (idx, glyph) in [SteamGlyph::FaceConfirm, SteamGlyph::FaceBack].into_iter().enumerate() {
                    let rect = Rect::from_center_size(
                        pos2(left + (12.0 + 24.0 * idx as f32) * s, cy), vec2(20.0 * s, 20.0 * s),
                    );
                    glyphs::paint_glyph(&p, rect, glyph, family, GlyphStyle::FooterLight, s);
                }
            }
            let inset = if has_glyphs { 50.0 * s } else { 0.0 };
            paint::line(&p, pos2(left + inset, cy), Align2::LEFT_CENTER, &safe_device_label(pad),
                w::font(14.0 * s), SpPalette::HIGH_EMPHASIS, (section_w * 0.60 - inset).max(1.0));
            if section_w >= 220.0 * s {
                let (label, ink) = if has_input(pad) {
                    (t!("Connected"), SpPalette::PLAY_GREEN)
                } else {
                    (t!("Input unavailable"), SpPalette::GREYNEUTRAL_12)
                };
                paint::line(&p, pos2(right, cy), Align2::RIGHT_CENTER, label, w::font(13.0 * s),
                    ink, section_w * 0.35);
            }
            y += 44.0 * s;
        }
    }

    let rect = Rect::from_min_size(pos2(left, y), vec2(section_w, 40.0 * s));
    let clip = view.intersect(ui.clip_rect());
    // Register even when scrolled out; the existing Page focus reveal moves
    // it onscreen. Pointer hits and activation are confined to visible content.
    let hit = primitives::sp_button(ui, focus, settings_id(model.app_id), rect, clip,
        Some(icons::GEAR), t!("Controller settings"), SpButtonKind::Neutral, None, s);
    let action = (ui.is_enabled() && rect.intersect(clip).is_positive() && hit.activated)
        .then_some(ControllerOverviewAction::OpenControllerSettings);
    (top_layout_h + bottom_layout_h, action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(family: ControllerFamily, backend: &'static str) -> DetectedController {
        DetectedController {
            id: "synthetic-pad".into(), name: "fixture".into(), family,
            vendor_id: 0, product_id: 0, connection: client::ConnectionKind::Unknown,
            slot: None, battery_percent: None, backend, has_rumble: false, has_gyro: false,
            live: client::LiveInput::default(),
        }
    }

    #[test]
    fn controller_status_requires_an_observed_snapshot_and_suppresses_metadata_glyphs() {
        assert_eq!(observation(None), Observation::NotObserved);
        assert_eq!(observation(Some(&DetectionSnapshot::default())), Observation::NotObserved);
        let mut observed = DetectionSnapshot { backend: "SDL3", ..Default::default() };
        assert_eq!(observation(Some(&observed)), Observation::NoDevices);
        observed.controllers.push(pad(ControllerFamily::Xbox, "sysfs"));
        assert_eq!(observation(Some(&observed)), Observation::Detected(1));
        assert!(!has_input(&observed.controllers[0]));
        assert_eq!(device_glyph_family(&observed.controllers[0]), None);
        for (family, glyph) in [
            (ControllerFamily::Xbox, GlyphFamily::Xbox),
            (ControllerFamily::PlayStation, GlyphFamily::PlayStation),
            (ControllerFamily::SwitchPro, GlyphFamily::Nintendo),
        ] {
            assert_eq!(device_glyph_family(&pad(family, "SDL3")), Some(glyph));
        }
        let mut generic = pad(ControllerFamily::Generic, "evdev");
        generic.vendor_id = 0x28de;
        generic.product_id = 0x1205;
        generic.name = "AYN Odin 3".into();
        assert_eq!(device_glyph_family(&generic), None);
        generic.name = "Steam Deck".into();
        assert_eq!(device_glyph_family(&generic), Some(GlyphFamily::SteamDeck));
        generic.name = "\u{202e}\n\t".into();
        assert_eq!(safe_device_label(&generic), t!("Controller"));
    }

    #[test]
    fn configured_virtual_controller_does_not_count_as_connected_and_only_settings_can_open() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut focus = Focus::default();
        let empty = DetectionSnapshot { backend: "SDL3", ..Default::default() };
        let model = ControllerOverviewModel {
            app_id: 42, game_title: "Synthetic game", steam_input_preference: ControllerInputPreference::Enabled,
            virtual_target_label: Some("Configured virtual pad"), observed: Some(&empty),
        };
        for press in [false, true] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    focus.current = Some(settings_id(model.app_id));
                    focus.begin(ui, None, press);
                    let (_, intent) = draw_controller_overview(ui, &mut focus, screen, 0.0, 1.0, &model);
                    assert_eq!(intent, press.then_some(ControllerOverviewAction::OpenControllerSettings));
                },
            );
            out.textures_delta.clear();
            let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            }).collect();
            assert!(text.iter().any(|item| item.contains("Configured virtual pad")));
            assert!(text.contains(&t!("No controllers detected")));
            assert!(!text.contains(&t!("Connected")));
        }
    }
}
