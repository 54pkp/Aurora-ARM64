//! First M4 Quick Settings slice: reuse the live Do Not Disturb preference.
//! Keep the renderer from changing shared flags or notification state itself.

use egui::{Id, Rect, Ui};
use i18n::t;
use ui::{icons, widgets as w};
use crate::bigpicture::paint;

use super::panel_paint::{self, QamRowIcon};
use super::rail;
use super::super::super::focus::{Focus, Place};
use super::super::super::steam_skin_panels::{self, SteamSkinPalette};
use super::super::primitives;

#[derive(Clone, Copy, Debug)]
pub(crate) struct QuickSettingsModel {
    pub do_not_disturb: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsAction {
    ToggleDoNotDisturb,
}

// The host's QAM navigation uses this same namespace for pointer and pad input.
fn row_id(key: &'static str) -> Id {
    Id::unique(("bp-qa", key))
}
fn dnd_id() -> Id {
    row_id("quick-dnd")
}

/// Keep the existing QAM row ID and emit only a UI intent. The caller owns
/// the shared preference, popup refresh, and confirmation sound.
pub(crate) fn draw(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    scale: f32,
    active: bool,
    model: &QuickSettingsModel,
) -> Option<QuickSettingsAction> {
    // A covered page may still be painted during transitions. It must not
    // register a second live D-pad target or consume the owning page's A edge.
    let active = active && ui.is_enabled();
    let mut passive = Focus::default();
    let focus = if active { focus } else { &mut passive };
    let hit = primitives::sp_row_toggle(
        ui,
        focus,
        if active {
            dnd_id()
        } else {
            dnd_id().with("passive-paint")
        },
        rect,
        if active {
            clip.intersect(ui.clip_rect())
        } else {
            Rect::NOTHING
        },
        t!("Do Not Disturb"),
        None,
        model.do_not_disturb,
        scale,
    );
    (active && hit.activated).then_some(QuickSettingsAction::ToggleDoNotDisturb)
}

/// Render typed, local page navigation only. Settings remains the sole owner
/// of page history and the controller configuration workflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsNavigation {
    OpenControllerSettings,
    OpenGeneralSettings,
}

impl QuickSettingsNavigation {
    fn id(self) -> Id {
        row_id(match self {
            Self::OpenControllerSettings => "reorder-controllers",
            Self::OpenGeneralSettings => "settings",
        })
    }
}

// Prefer text over decorative bookends when the measured label cannot fit.
fn compact_navigation(width: f32, label_width: f32, value_width: f32, s: f32) -> bool {
    width < label_width + value_width + (32.0 + 28.0 + 8.0) * s
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_navigation(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    scale: f32,
    active: bool,
    place: Place,
    target: QuickSettingsNavigation,
) -> Option<QuickSettingsNavigation> {
    use QuickSettingsNavigation as N;
    let (icon, label) = match target {
        N::OpenControllerSettings => (icons::CONTROLLER, t!("Controller settings")),
        N::OpenGeneralSettings => (icons::GEAR, t!("Settings")),
    };
    let clip = clip.intersect(ui.clip_rect());
    let active = active && ui.is_enabled();
    let hit = active.then(|| focus.item(ui, target.id(), rect, clip, place));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused {
        focus.hide_ring();
    } // The QAM row owns the focused surface.
    let visible = clip.intersect(rect);
    let whole = rail::visible_whole_row(rect, clip, ui.clip_rect(), false);
    if let Some(visible) = whole.or_else(|| (rect.height() > clip.height() + 0.5 && visible.is_positive()).then_some(visible)) {
        let p = ui.painter().with_clip_rect(visible);
        let s = primitives::sanitize_scale(scale);
        let font = w::font_medium(15.0 * s);
        let palette = SteamSkinPalette::steam_deck_dark();
        if compact_navigation(rect.width(), paint::text_width(&p, label, font.clone()),
            paint::text_width(&p, icons::CARET_RIGHT, w::font_medium(14.0 * s)), s)
        {
            steam_skin_panels::paint_qam_field_surface(&p, rect, focused, s);
            let inset = (8.0 * s).min(rect.width() * 0.1);
            let width = (rect.width() - 2.0 * inset).max(1.0);
            let cell = Rect::from_min_size(
                egui::pos2(rect.left() + inset, rect.top()), egui::vec2(width, rect.height()));
            super::super::chrome::paint_cell_label(&p, cell, label, font, palette.text_primary);
        } else {
            steam_skin_panels::paint_qam_action_row(&p, rect, icon, label, icons::CARET_RIGHT,
                focused, false, s, &palette);
        }
    }
    hit.is_some_and(|h| h.activated).then_some(target)
}

/// Interactive state for the canonical SteamOS Quick Settings 4-section layout
/// (`亮度` / `音频(音量+麦克风)` / `其他(飞行模式/Wi-Fi/蓝牙/夜间模式)` / `内置屏幕 显示缩放`),
/// painted through the shared [`panel_paint`] engine (`HL_DRIFT = 0`) with whole-row
/// bottom-clipping protection above the global footer bar.
#[allow(dead_code, reason = "shared production Quick Settings layout ready for quick_access.rs")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuickSettingsSectionsModel {
    pub brightness: f32,
    pub volume: f32,
    pub volume_muted: bool,
    pub microphone: Option<f32>,
    pub airplane_mode: bool,
    pub wifi_enabled: bool,
    pub bluetooth_enabled: bool,
    pub night_mode: bool,
    pub auto_scale_ui: bool,
}

#[allow(dead_code, reason = "typed intents emitted by draw_quick_settings_sections")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsSectionIntent {
    ToggleAirplaneMode,
    ToggleWifi,
    ToggleBluetooth,
    ToggleNightMode,
    ToggleAutoScaleUi,
}

/// Render the canonical 4-section SteamOS Quick Settings controls using the single
/// shared [`panel_paint`] geometry (`1.42×` calibrated scale, `42.5 CSS px` toggles,
/// `44 CSS px` sliders, whole-row bottom-clip guard). Returns `(next_y, intent)`.
#[allow(dead_code, reason = "shared production Quick Settings layout ready for quick_access.rs")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_quick_settings_sections(
    ui: &Ui,
    focus: &mut Focus,
    content_pane: Rect,
    viewport: Rect,
    start_y: f32,
    scale: f32,
    active: bool,
    allow_partial_bottom: bool,
    place: Place,
    model: &QuickSettingsSectionsModel,
) -> (f32, Option<QuickSettingsSectionIntent>) {
    use QuickSettingsSectionIntent as Intent;
    let s = panel_paint::sanitize_scale(scale);
    let pad_l = ((panel_paint::CONTENT_PAD_X_CSS + 0.5) * s).min(content_pane.width() * 0.12);
    let pad_r = ((panel_paint::CONTENT_PAD_X_CSS - 1.0) * s).min(content_pane.width() * 0.12);
    let span = egui::Rangef::new(
        content_pane.left() + pad_l,
        (content_pane.right() - pad_r).max(content_pane.left() + pad_l),
    );
    let clip = viewport.intersect(ui.clip_rect());
    let active = active && ui.is_enabled();
    let mut y = start_y;
    let mut intent = None;

    let section = |y: &mut f32, title: &str| {
        let r = Rect::from_min_max(
            egui::pos2(span.min, *y),
            egui::pos2(span.max, *y + panel_paint::SECTION_HEADER_HEIGHT_CSS * s),
        );
        if let Some(vis) = rail::visible_whole_row(r, viewport, ui.clip_rect(), allow_partial_bottom) {
            panel_paint::paint_qam_section_header(&ui.painter().with_clip_rect(vis), r, title, s);
        }
        *y = r.bottom() + panel_paint::SECTION_HEADER_GAP_CSS * s;
    };

    // 1. 亮度
    section(&mut y, t!("Brightness"));
    {
        let rect = Rect::from_min_max(
            egui::pos2(content_pane.left(), y),
            egui::pos2(content_pane.right(), y + panel_paint::SLIDER_ROW_HEIGHT_CSS * s),
        );
        let id = row_id("brightness");
        focus.mark_steppable(id);
        let hit = active.then(|| focus.item(ui, id, rect, clip, place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused {
            focus.hide_ring();
        }
        if let Some(vis) = rail::visible_whole_row(rect, viewport, ui.clip_rect(), allow_partial_bottom) {
            panel_paint::paint_qam_slider_row(
                &ui.painter().with_clip_rect(vis),
                rect,
                span,
                QamRowIcon::BrightnessSun,
                model.brightness,
                focused,
                true,
                s,
            );
        }
        y = rect.bottom() + panel_paint::SECTION_GAP_CSS * s;
    }

    // 2. 音频 (音量 + 可选麦克风)
    section(&mut y, t!("Audio"));
    {
        let rect = Rect::from_min_max(
            egui::pos2(content_pane.left(), y),
            egui::pos2(content_pane.right(), y + panel_paint::SLIDER_ROW_HEIGHT_CSS * s),
        );
        let id = row_id("volume");
        focus.mark_steppable(id);
        let hit = active.then(|| focus.item(ui, id, rect, clip, place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused {
            focus.hide_ring();
        }
        if let Some(vis) = rail::visible_whole_row(rect, viewport, ui.clip_rect(), allow_partial_bottom) {
            let icon = if model.volume_muted {
                QamRowIcon::VolumeMuted
            } else {
                QamRowIcon::VolumeSpeaker
            };
            panel_paint::paint_qam_slider_row(
                &ui.painter().with_clip_rect(vis),
                rect,
                span,
                icon,
                model.volume,
                focused,
                true,
                s,
            );
        }
        y = rect.bottom();

        if let Some(mic) = model.microphone {
            let mic_rect = Rect::from_min_max(
                egui::pos2(content_pane.left(), y),
                egui::pos2(content_pane.right(), y + panel_paint::SLIDER_ROW_HEIGHT_CSS * s),
            );
            let mic_id = row_id("microphone");
            focus.mark_steppable(mic_id);
            let hit = active.then(|| focus.item(ui, mic_id, mic_rect, clip, place));
            let focused = hit.as_ref().is_some_and(|h| h.focused);
            if focused {
                focus.hide_ring();
            }
            if let Some(vis) = rail::visible_whole_row(mic_rect, viewport, ui.clip_rect(), allow_partial_bottom) {
                panel_paint::paint_qam_slider_row(
                    &ui.painter().with_clip_rect(vis),
                    mic_rect,
                    span,
                    QamRowIcon::Microphone,
                    mic,
                    focused,
                    true,
                    s,
                );
            }
            y = mic_rect.bottom();
        }
        y += panel_paint::SECTION_GAP_CSS * s;
    }

    // 3. 其他 (飞行模式 / Wi-Fi / 蓝牙 / 夜间模式)
    section(&mut y, t!("Other"));
    for (key, icon, label, on, action) in [
        ("system-airplane", QamRowIcon::Airplane, t!("Airplane mode"), model.airplane_mode, Intent::ToggleAirplaneMode),
        ("system-wifi", QamRowIcon::Wifi, t!("Wi-Fi"), model.wifi_enabled, Intent::ToggleWifi),
        ("system-bluetooth", QamRowIcon::Bluetooth, t!("Bluetooth"), model.bluetooth_enabled, Intent::ToggleBluetooth),
        ("night-mode", QamRowIcon::NightMode, t!("Night mode"), model.night_mode, Intent::ToggleNightMode),
    ] {
        let rect = Rect::from_min_max(
            egui::pos2(content_pane.left(), y),
            egui::pos2(content_pane.right(), y + panel_paint::TOGGLE_ROW_HEIGHT_CSS * s),
        );
        let id = row_id(key);
        let hit = active.then(|| focus.item(ui, id, rect, clip, place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused {
            focus.hide_ring();
        }
        if let Some(vis) = rail::visible_whole_row(rect, viewport, ui.clip_rect(), allow_partial_bottom) {
            panel_paint::paint_qam_toggle_row(
                &ui.painter().with_clip_rect(vis),
                rect,
                span,
                icon,
                label,
                on,
                focused,
                true,
                s,
            );
            if intent.is_none() && hit.is_some_and(|h| h.activated) {
                intent = Some(action);
            }
        }
        y = rect.bottom();
    }
    y += panel_paint::SECTION_GAP_CSS * s;

    // 4. 内置屏幕 显示缩放 (自动缩放 UI)
    section(&mut y, t!("Display"));
    {
        let rect = Rect::from_min_max(
            egui::pos2(content_pane.left(), y),
            egui::pos2(content_pane.right(), y + panel_paint::TOGGLE_ROW_HEIGHT_CSS * s),
        );
        let id = row_id("auto-scale-ui");
        let hit = active.then(|| focus.item(ui, id, rect, clip, place));
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused {
            focus.hide_ring();
        }
        if let Some(vis) = rail::visible_whole_row(rect, viewport, ui.clip_rect(), allow_partial_bottom) {
            panel_paint::paint_qam_toggle_row(
                &ui.painter().with_clip_rect(vis),
                rect,
                span,
                QamRowIcon::None,
                t!("Automatically scale UI"),
                model.auto_scale_ui,
                focused,
                true,
                s,
            );
            if intent.is_none() && hit.is_some_and(|h| h.activated) {
                intent = Some(Intent::ToggleAutoScaleUi);
            }
        }
        y = rect.bottom();
    }

    (y, intent)
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};

    use super::*;

    #[test]
    fn quick_settings_sections_fit_cleanly_at_1080p_1_42x_without_bottom_clip() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let launcher = Rect::from_min_max(screen.min, egui::pos2(screen.right(), 1080.0 - 40.0 * 1.42));
        let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
        let model = QuickSettingsSectionsModel {
            brightness: 0.48,
            volume: 0.10,
            volume_muted: false,
            microphone: Some(0.77),
            airplane_mode: false,
            wifi_enabled: true,
            bluetooth_enabled: false,
            night_mode: false,
            auto_scale_ui: true,
        };
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut end_y = 0.0;
        let mut intent = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(row_id("system-wifi"));
            focus.begin(ui, None, true);
            (end_y, intent) = draw_quick_settings_sections(
                ui,
                &mut focus,
                layout.content_pane,
                layout.viewport,
                layout.panel_rect.top() + panel_paint::BODY_TOP_CSS * s,
                s,
                true,
                false,
                Place::Page,
                &model,
            );
        });
        out.textures_delta.clear();
        assert_eq!(intent, Some(QuickSettingsSectionIntent::ToggleWifi));
        assert!(end_y <= layout.viewport.bottom(), "end_y={end_y} exceeded viewport bottom {}", layout.viewport.bottom());
        assert!(layout.panel_rect.bottom() - end_y >= 80.0, "expected ample clearance above footer");
    }

    #[test]
    fn w27b_qam_navigation_changes_decoration_on_content_pressure_not_resolution() {
        for s in [0.8_f32, 1.0, 1.5, 2.0] {
            assert!(compact_navigation(140.0 * s, 105.0 * s, 10.0 * s, s));
            assert!(!compact_navigation(140.0 * s, 42.0 * s, 10.0 * s, s));
        }
    }

    #[test]
    fn m4_quick_settings_dnd_intent_respects_active_focus_and_confirm() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(390.0, 100.0), vec2(300.0, 48.0));
        for enabled in [false, true] {
            for (active, focused, pressed, expect_action) in [
                (true, true, true, true),
                (true, true, false, false),
                (true, false, true, false),
                (false, true, true, false),
            ] {
                let ctx = egui::Context::default();
                let mut focus = Focus::default();
                let model = QuickSettingsModel {
                    do_not_disturb: enabled,
                };
                let mut action = None;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        focus.current = focused.then(|| Id::unique(("bp-qa", "quick-dnd")));
                        focus.begin(ui, None, pressed);
                        action = draw(ui, &mut focus, rect, screen, 1.0, active, &model);
                    },
                )
                .textures_delta
                .clear();
                assert_eq!(focus.exists(dnd_id()), active);
                assert_eq!(
                    action,
                    expect_action.then_some(QuickSettingsAction::ToggleDoNotDisturb),
                    "enabled={enabled}, active={active}, focused={focused}, pressed={pressed}",
                );
            }
        }
    }

    #[test]
    fn covered_duplicate_leaves_confirm_for_the_single_owning_navigation_row() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 360.));
        let target = QuickSettingsNavigation::OpenGeneralSettings;
        let mut f = Focus::default();
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                f.current = Some(target.id());
                f.begin(ui, None, true);
                let mut draw = |active| {
                    draw_navigation(ui, &mut f, screen, screen, 1., active, Place::Page, target)
                };
                assert_eq!(draw(false), None);
                assert_eq!(draw(true), Some(target));
                assert_eq!(draw(true), None);
            },
        )
        .textures_delta
        .clear();
    }

    #[test]
    fn m4_quick_settings_navigation_only_confirms_the_original_local_page_ids() {
        use QuickSettingsNavigation as N;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let rect = Rect::from_min_size(Pos2::new(380.0, 100.0), vec2(252.0, 48.0));
        for (key, target) in [
            ("reorder-controllers", N::OpenControllerSettings),
            ("settings", N::OpenGeneralSettings),
        ] {
            let id = Id::unique(("bp-qa", key));
            for (active, press, initial, expect) in [
                (true, true, id, Some(target)),
                (true, false, id, None),
                (false, true, id, None),
                (true, true, Id::unique(("bp-qa", "offline")), None),
            ] {
                let ctx = egui::Context::default();
                let mut focus = Focus::default();
                let mut action = None;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        focus.current = Some(initial);
                        focus.begin(ui, None, press);
                        action = draw_navigation(
                            ui,
                            &mut focus,
                            rect,
                            screen,
                            1.0,
                            active,
                            Place::Page,
                            target,
                        );
                    },
                )
                .textures_delta
                .clear();
                assert_eq!(focus.exists(id), active);
                assert_eq!(action, expect);
            }
        }
    }
}
