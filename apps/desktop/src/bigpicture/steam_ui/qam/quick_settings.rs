//! First M4 Quick Settings slice: reuse the live Do Not Disturb preference.
//! Keep the renderer from changing shared flags or notification state itself.

use egui::{Id, Rect, Ui};
use i18n::t;
use ui::{icons, widgets as w};
use crate::bigpicture::paint;

use super::panel_paint::{self, QamRowIcon};
use super::rail;
use super::super::super::focus::{Dir, Focus, Place};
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

/// The drawer may keep painting under a popup, on a sizing/discard pass, or
/// after its native view lost focus. Logical focus is not input ownership.
pub(in crate::bigpicture) fn quick_surface_current(ui: &Ui, active: bool) -> bool {
    active && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && !ui.is_sizing_pass() && !ui.ctx().will_discard()
        && super::super::super::handoff::focused(ui.ctx())
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.memory(|m| m.allows_interaction(ui.layer_id()))
}

pub(in crate::bigpicture) fn quick_row_current(ui: &Ui, row: Rect, clip: Rect, active: bool) -> bool {
    let visible = clip.intersect(ui.clip_rect());
    quick_surface_current(ui, active) && row.is_finite() && row.is_positive()
        && visible.is_finite() && visible.is_positive() && visible.contains_rect(row)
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
    let active = quick_surface_current(ui, active);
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
    (hit.activated && quick_row_current(ui, rect, clip, active)).then_some(QuickSettingsAction::ToggleDoNotDisturb)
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
    let active = quick_surface_current(ui, active);
    let current = quick_row_current(ui, rect, clip, active);
    // Register the logical target so A can reveal it; a reveal is not navigation.
    let hit = active.then(|| focus.item(ui, target.id(), rect, if current { clip } else { Rect::NOTHING }, place));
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
    (current && hit.is_some_and(|h| h.activated)).then_some(target)
}

pub(crate) fn display_scaling_heading_for(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::SimplifiedChinese => "内置屏幕 显示缩放",
        _ => "Built-in Display Scaling",
    }
}

pub(crate) fn display_scaling_heading() -> &'static str {
    display_scaling_heading_for(i18n::language())
}

/// Interactive state for the canonical SteamOS Quick Settings 4-section layout
/// (`亮度` / `音频(音量+麦克风)` / `其他(飞行模式/Wi-Fi/蓝牙/夜间模式)` / `内置屏幕 显示缩放`),
/// painted through the shared [`panel_paint`] engine (`HL_DRIFT = 0`) with whole-row
/// bottom-clipping protection above the global footer bar.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuickSettingsSectionsModel {
    pub brightness_pct: Option<u8>,
    pub can_set_brightness: bool,
    pub volume_pct: Option<u8>,
    pub volume_muted: bool,
    pub can_set_volume: bool,
    pub microphone_pct: Option<u8>,
    pub airplane_mode: Option<bool>,
    pub wifi_enabled: Option<bool>,
    pub bluetooth_enabled: Option<bool>,
    /// The authoritative manual-until-morning readback. None never means Off.
    pub night_mode: Option<bool>,
    pub auto_scale_ui: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickSettingsSectionIntent {
    SetBrightness(QuickLevelChange),
    SetVolume(u8),
    SetMicrophone(u8),
    OpenAudioSettings(AudioDirection),
    ToggleAirplaneMode(bool),
    ToggleWifi(bool),
    ToggleBluetooth(bool),
    OpenBluetoothSettings(BluetoothSettingsEntry),
    BluetoothDevice { row: Id, publication: Id },
    OpenInGamePadOrder(u64),
    ToggleNightMode,
    ToggleAdaptiveBrightness,
    ToggleAutoScaleUi,
}

// Preserve pointer versus pad intent through native backlight quantization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuickLevelChange { Absolute(u8), Step(u8) }

impl QuickLevelChange {
    pub(crate) fn percent(self) -> u8 {
        match self { Self::Absolute(pct) | Self::Step(pct) => pct }
    }
}

/// Navigation from the two existing gain controls, not a device or gain command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AudioDirection { Output, Input }

impl AudioDirection {
    pub(crate) fn row_id(self) -> Id {
        row_id(match self { Self::Output => "volume", Self::Input => "microphone" })
    }
    pub(crate) fn settings_key(self) -> &'static str {
        match self { Self::Output => "audio-output-device", Self::Input => "audio-input-source" }
    }
    pub(crate) fn gain_label(self) -> &'static str {
        match self { Self::Output => t!("Volume"), Self::Input => t!("Microphone") }
    }
    fn from_slider(index: usize) -> Option<Self> {
        match index { 1 => Some(Self::Output), 2 => Some(Self::Input), _ => None }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct AudioNavigationTarget {
    direction: AudioDirection,
    scope: QuickSettingsDragScope,
    row: Rect,
    icon: Option<Rect>,
    endpoint: Option<u64>,
}

fn audio_navigation_confirm(
    target: Option<AudioNavigationTarget>,
    prior: Option<Option<AudioNavigationTarget>>,
    before_focused: bool, current_focused: bool, activated: bool,
    pointer_batch: bool, step: i32,
) -> Option<AudioDirection> {
    let target = target?;
    (prior == Some(Some(target)) && before_focused && current_focused
        && activated && !pointer_batch && step == 0).then_some(target.direction)
}

#[test]
fn w52_qam_audio_direction_confirmation_never_reuses_scope_geometry_or_gain_contact() {
    let scope = QuickSettingsDragScope {
        account: 1, login: 2, launch_epoch: 3, game: None, launch_revision: 0,
        drawer: 4, visit: 5, page_visit: 6, configure: None, viewport: egui::ViewportId::ROOT,
        pixels_per_point: 1.42f32.to_bits(), bounds: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400., 700.)),
    };
    for direction in [AudioDirection::Output, AudioDirection::Input] {
        let target = AudioNavigationTarget { direction, scope, row: scope.bounds,
            icon: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(20., 20.))), endpoint: Some(9) };
        assert_eq!(audio_navigation_confirm(Some(target), Some(Some(target)), true, true, true, false, 0), Some(direction));
        assert_eq!(audio_navigation_confirm(Some(target), None, true, true, true, false, 0), None);
        assert_eq!(audio_navigation_confirm(Some(target), Some(Some(target)), false, true, true, false, 0), None);
        assert_eq!(audio_navigation_confirm(Some(target), Some(Some(target)), true, true, true, true, 0), None);
        assert_eq!(audio_navigation_confirm(Some(target), Some(Some(target)), true, true, true, false, 1), None);
        for stale in [
            AudioNavigationTarget { endpoint: Some(10), ..target },
            AudioNavigationTarget { icon: None, ..target },
            AudioNavigationTarget { row: target.row.translate(egui::vec2(0., 1.)), ..target },
            AudioNavigationTarget { scope: QuickSettingsDragScope { login: 8, ..scope }, ..target },
            AudioNavigationTarget { scope: QuickSettingsDragScope { visit: 8, ..scope }, ..target },
            AudioNavigationTarget { direction: if direction == AudioDirection::Input { AudioDirection::Output } else { AudioDirection::Input }, ..target },
        ] {
            assert_eq!(audio_navigation_confirm(Some(target), Some(Some(stale)), true, true, true, false, 0), None);
        }
    }
    assert_ne!(AudioDirection::Output.row_id(), AudioDirection::Input.row_id());
    assert_eq!(AudioDirection::Output.settings_key(), "audio-output-device");
    assert_eq!(AudioDirection::Input.settings_key(), "audio-input-source");
    assert!(AudioDirection::from_slider(0).is_none());
    for scale in [1.0, 1.42, 1.5] {
        let row = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(360., 48. * scale));
        let span = egui::Rangef::new(12. * scale, row.right() - 12. * scale);
        for icon in [QamRowIcon::VolumeSpeaker, QamRowIcon::Microphone] {
            let g = panel_paint::qam_slider_geometry(row, span, icon, scale);
            let painted = g.icon_rect(row, span).expect("actual painted icon");
            assert!(row.contains_rect(painted) && !g.contains_drag(painted.center()));
            for fraction in [0., 0.5, 1.] {
                assert!(!g.pointer_bounds(fraction, 1.4).contains(painted.center()));
            }
        }
    }
}

#[test]
fn w52_qam_audio_existing_slider_routes_a_and_exact_icon_without_gain_or_stale_touch() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let model = QuickSettingsSectionsModel {
        brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(50),
        volume_muted: false, can_set_volume: true, microphone_pct: Some(30),
        airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
        night_mode: Some(false), auto_scale_ui: Some(true),
    };
    let availability = QuickSettingsAvailability { audio_navigation_available: true, ..Default::default() };
    for scale in [1.0, 1.42, 1.5] {
        for direction in [AudioDirection::Output, AudioDirection::Input] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 1200.));
            let pane = Rect::from_min_size(egui::pos2(300., 100.), egui::vec2(440., 1000.));
            let span = panel_paint::qam_content_span(pane, scale);
            let layout = QuickRowsLayout::new(pane, span, pane.top(), scale, &model, availability);
            let row = layout.rows.iter().flatten().find(|r| r.id == direction.row_id()).unwrap().rect;
            let glyph = match direction { AudioDirection::Output => QamRowIcon::VolumeSpeaker,
                AudioDirection::Input => QamRowIcon::Microphone };
            let pos = panel_paint::qam_slider_geometry(row, span, glyph, scale).icon_rect(row, span).unwrap().center();
            let mut focus = Focus::default();
            let mut now = 1.;
            // Host device refreshes publish exact endpoint identity. Equal
            // display names do not imply that the current endpoint survived.
            let selected = std::cell::Cell::new(Some(("Synthetic headset", 1_u64)));
            let active = std::cell::Cell::new(true);
            let mut frame = |focus: &mut Focus, visit: u64, viewport: Rect, press: bool, step: i32,
                events: Vec<Event>| {
                now += 0.1;
                let mut got = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                    events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, press);
                    let endpoint = selected.get();
                    let generation = observe_qam_endpoint(
                        ui.ctx(),
                        match direction { AudioDirection::Output => "output", AudioDirection::Input => "microphone" },
                        endpoint.as_ref(),
                    );
                    let drag = QuickSettingsDragTargets { scope: Some(QuickSettingsDragScope {
                        account: 1, login: 2, launch_epoch: 3, game: None, launch_revision: 0,
                        drawer: 4, visit, page_visit: 5, configure: None,
                        viewport: ui.ctx().viewport_id(), pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
                        bounds: viewport,
                    }), volume: if direction == AudioDirection::Output { generation } else { Some(7) },
                        microphone: if direction == AudioDirection::Input { generation } else { Some(8) },
                        ..Default::default() };
                    got = draw_scoped_quick_settings_sections(ui, focus, (step != 0).then_some(direction.row_id()), step,
                        pane, viewport, pane.top(), scale, active.get(), false, Place::Page, &model, availability, drag).1;
                    focus.end(&[row_id("brightness")], row_id("brightness"));
                });
                textures.finish(&mut out);
                got
            };
            let edge = |finger, down| vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(finger),
                    phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
            ];
            let expected = Some(QuickSettingsSectionIntent::OpenAudioSettings(direction));
            assert_eq!(frame(&mut focus, 7, pane, false, 0, vec![]), None);
            focus.current = Some(direction.row_id());
            assert_eq!(frame(&mut focus, 7, pane, true, 0, vec![]), expected);
            assert_eq!(frame(&mut focus, 7, pane, false, 1, vec![]),
                Some(match direction { AudioDirection::Output => QuickSettingsSectionIntent::SetVolume(55),
                    AudioDirection::Input => QuickSettingsSectionIntent::SetMicrophone(35) }));
            assert_eq!(frame(&mut focus, 7, pane, false, 0, vec![]), None);
            assert_eq!(frame(&mut focus, 7, pane, false, 0, edge(1, true)), None);
            assert_eq!(frame(&mut focus, 7, pane, false, 0, edge(1, false)), expected);
            assert_eq!(frame(&mut focus, 7, pane, false, 0, vec![]), None);
            assert_eq!(frame(&mut focus, 7, pane, false, 0, edge(2, true)), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(2, false)), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(3, true)), None);
            let clip = Rect::from_min_max(pane.min, egui::pos2(pane.right(), row.center().y));
            assert_eq!(frame(&mut focus, 8, clip, false, 0, edge(3, false)), None);

            // A synthetic list refresh can expose another endpoint under
            // the same user-visible name. Press/release must not migrate.
            let a = ("Synthetic headset", 1_u64);
            let b = ("Synthetic headset", 2_u64);
            let devices = [a, b];
            selected.set(Some(devices[0]));
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(4, true)), None);
            let reordered = [devices[1], devices[0]];
            selected.set(Some(reordered[0]));
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(4, false)), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            focus.current = Some(direction.row_id());
            assert_eq!(frame(&mut focus, 8, pane, true, 0, vec![]), expected);

            // Even a transient disappearance followed by a new publication
            // of the original endpoint retires the held touch.
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(5, true)), None);
            selected.set(None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            selected.set(Some(reordered[0]));
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(5, false)), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            focus.current = Some(direction.row_id());
            assert_eq!(frame(&mut focus, 8, pane, true, 0, vec![]), expected);

            // No underlying navigation while the drawer has lost input
            // ownership; uncovering is not the missing release edge.
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(6, true)), None);
            active.set(false);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            active.set(true);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, edge(6, false)), None);
            assert_eq!(frame(&mut focus, 8, pane, false, 0, vec![]), None);
            focus.current = Some(direction.row_id());
            assert_eq!(frame(&mut focus, 8, pane, true, 0, vec![]), expected);
        }
    }
}

/// Two different, real navigation controls; neither is a radio command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BluetoothSettingsEntry { AddDevice, Options }

impl BluetoothSettingsEntry {
    pub(crate) fn id(self) -> Id {
        row_id(match self { Self::AddDevice => "bluetooth-add-device", Self::Options => "bluetooth-options" })
    }

    pub(crate) fn label(self) -> &'static str {
        match self { Self::AddDevice => t!("Add Device"), Self::Options => t!("Options") }
    }

    fn icon(self) -> &'static str {
        match self { Self::AddDevice => icons::PLUS, Self::Options => icons::GEAR }
    }

    pub(crate) fn from_id(id: Id) -> Option<Self> {
        [Self::AddDevice, Self::Options].into_iter().find(|entry| entry.id() == id)
    }
}

pub(crate) fn bluetooth_navigation_visible(
    model: &QuickSettingsSectionsModel, availability: QuickSettingsAvailability<'_>,
) -> bool {
    availability.bluetooth_navigation_available && availability.bluetooth_disabled.is_none()
        && model.bluetooth_enabled == Some(true)
}

/// Bluetooth's independently fresh display snapshot never grants a write
/// or Settings route. Keep the host's original raw/permission interlocks.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn bluetooth_disabled_reason(readback: Option<bool>, unavailable: bool,
    pending: bool, busy: bool, raw_confirmed: bool, accepts_writes: bool) -> Option<&'static str> {
    if unavailable { Some(t!("Unavailable")) }
    else if pending { Some(t!("Operation pending")) }
    else if busy { Some(t!("Busy")) }
    else if readback.is_none() { Some(t!("Unknown")) }
    else if !raw_confirmed || !accepts_writes { Some(t!("Read-only")) }
    else { None }
}

/// Build the switch from native radio readback, never AP association or an
/// optimistic requested value. Renderer and dispatcher use the same gate.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WifiRadioView {
    readback: Option<bool>,
    block: Option<WifiRadioBlock>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WifiRadioBlock { Unavailable, Busy, Airplane, RemoteSession }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl WifiRadioView {
    pub(crate) fn from_readback(
        radio: Option<bool>, airplane: Option<bool>, unavailable: bool, pending: bool,
        remote: bool,
    ) -> Self {
        use WifiRadioBlock::*;
        let block = if unavailable || radio.is_none() || airplane.is_none() { Some(Unavailable) }
            else if pending { Some(Busy) }
            else if airplane == Some(true) { Some(Airplane) }
            else if remote && radio == Some(true) { Some(RemoteSession) }
            else { None };
        Self { readback: radio, block }
    }

    pub(crate) fn enabled(self) -> bool {
        self.readback == Some(true)
    }

    pub(crate) fn target(self) -> Option<bool> {
        self.block.is_none().then(|| self.readback.map(|enabled| !enabled)).flatten()
    }

    pub(crate) fn disabled_reason(self) -> Option<&'static str> {
        Some(match self.block? {
            WifiRadioBlock::Unavailable => t!("Unavailable"),
            WifiRadioBlock::Busy => t!("Busy"),
            WifiRadioBlock::Airplane => t!("Airplane mode"),
            WifiRadioBlock::RemoteSession => t!("Permission denied"),
        })
    }
}

#[cfg(test)]
#[test]
fn w18_qam_wifi_uses_radio_not_ap_and_waits_for_real_readback() {
    let snapshot = |radio, airplane, unavailable, pending, remote| {
        WifiRadioView::from_readback(radio, airplane, unavailable, pending, remote)
    };
    let on = snapshot(Some(true), Some(false), false, false, false);
    assert!(on.enabled());
    assert_eq!(on.target(), Some(false));
    for (radio, airplane, unavailable, pending, remote, reason) in [
        (Some(true), Some(false), false, true, false, WifiRadioBlock::Busy),
        (Some(true), Some(false), false, false, true, WifiRadioBlock::RemoteSession),
        (Some(false), Some(true), false, false, false, WifiRadioBlock::Airplane),
        (None, Some(false), false, false, false, WifiRadioBlock::Unavailable),
        (Some(false), None, false, false, false, WifiRadioBlock::Unavailable),
        (Some(false), Some(false), true, false, false, WifiRadioBlock::Unavailable),
    ] {
        let view = snapshot(radio, airplane, unavailable, pending, remote);
        assert_eq!(view.enabled(), radio == Some(true));
        assert_eq!(view.block, Some(reason));
        assert_eq!(view.target(), None);
        assert!(view.disabled_reason().is_some());
    }
    // The old confirmed On still paints throughout a pending Off. A rejection
    // leaves the same state; only a new real Off can switch the painted value.
    assert!(snapshot(Some(true), Some(false), false, true, false).enabled());
    assert_eq!(snapshot(Some(true), Some(false), false, false, false), on);
    assert_eq!(snapshot(Some(false), Some(false), false, false, true).target(), Some(true));
}

#[derive(Clone, Debug)]
pub(crate) struct AdaptiveBrightnessControl {
    pub on: Option<bool>,
    pub token: (u64, bool),
    pub output: Option<u64>,
    pub disabled: Option<std::borrow::Cow<'static, str>>,
}

/// Paint/focus identity is stable; per-publication identity is a separate input witness.
#[derive(Clone, Debug)]
pub(crate) struct QuickBtDevice {
    pub id: Id,
    pub publication: Id,
    pub label: String,
    pub icon: &'static str,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QuickSettingsAvailability<'a> {
    pub adaptive: Option<&'a AdaptiveBrightnessControl>,
    pub airplane_disabled: Option<&'static str>,
    pub wifi_disabled: Option<&'static str>,
    pub bluetooth_disabled: Option<&'static str>,
    // The host must separately prove the live, permitted Settings route;
    // a fixture or generic radio projection alone is not route authority.
    pub bluetooth_navigation_available: bool,
    pub bt_devices: &'a [QuickBtDevice],
    /// Opaque generation of the observed game, drawer visit and controller roster.
    pub pad_order_token: Option<u64>,
    /// Actual host permits opening the existing Audio Settings visit; not gain permission.
    pub audio_navigation_available: bool,
    pub brightness_disabled: Option<&'static str>,
    /// An accepted backlight write is awaiting the same endpoint's readback.
    pub brightness_pending: bool,
    pub microphone_disabled: Option<&'static str>,
    /// Reserve the original rail while the provider cannot yet attest gain
    /// or definite absence. This never supplies a value or input capability.
    pub microphone_placeholder: bool,
    /// Readback from the same physical source as the displayed gain; not a write credential.
    pub microphone_muted: Option<bool>,
    pub night_mode_disabled: Option<&'static str>,
    // Passive identity of the exact preference, output and time being shown.
    // This is an input fence, never a hardware write grant.
    pub night_interaction: Option<NightInteraction>,
    pub auto_scale_disabled: Option<&'static str>,
}

#[test]
fn w52_bluetooth_navigation_is_confirmed_on_only_and_keeps_real_stock_neighbors() {
    let mut model = QuickSettingsSectionsModel {
        brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(50),
        volume_muted: false, can_set_volume: true, microphone_pct: Some(30),
        airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(true),
        night_mode: Some(false), auto_scale_ui: Some(false),
    };
    let available = QuickSettingsAvailability { bluetooth_navigation_available: true, ..Default::default() };
    for scale in [1.0, 1.25, 1.42, 1.5] {
        let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0, 1050.0));
        let span = panel_paint::qam_content_span(pane, scale);
        for on in [None, Some(false), Some(true)] {
            model.bluetooth_enabled = on;
            for reason in [None, Some("Busy"), Some("Unavailable")] {
                for route in [false, true] {
                    let availability = QuickSettingsAvailability {
                        bluetooth_disabled: reason, bluetooth_navigation_available: route, ..available
                    };
                    let expected = on == Some(true) && reason.is_none() && route;
                    let layout = QuickRowsLayout::new(pane, span, pane.top(), scale, &model, availability);
                    assert_eq!(layout.rows[8].is_some(), expected);
                    assert_eq!(layout.rows[9].is_some(), expected);
                    assert!(layout.rows[5].is_some(), "the original Bluetooth switch remains in its stock slot");
                    if expected {
                        let [add, options] = [BluetoothSettingsEntry::AddDevice, BluetoothSettingsEntry::Options];
                        let bt = row_id("system-bluetooth");
                        assert_eq!(layout.neighbor(bt, Dir::Down, pane).map(|r| r.id), Some(add.id()));
                        assert_eq!(layout.neighbor(add.id(), Dir::Down, pane).map(|r| r.id), Some(options.id()));
                        assert_eq!(layout.neighbor(options.id(), Dir::Down, pane).map(|r| r.id), Some(row_id("night-mode")));
                        assert_eq!(layout.neighbor(options.id(), Dir::Up, pane).map(|r| r.id), Some(add.id()));
                        assert!(layout.rows[5].unwrap().rect.bottom() <= layout.rows[8].unwrap().rect.top());
                        assert!(layout.rows[8].unwrap().rect.bottom() <= layout.rows[9].unwrap().rect.top());
                        assert!(layout.rows[9].unwrap().rect.bottom() <= layout.rows[6].unwrap().rect.top());
                    }
                }
            }
        }
    }
}

#[test]
fn w52_bluetooth_snapshot_fallback_and_pending_cannot_own_input() {
    let mut model = QuickSettingsSectionsModel {
        brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(50),
        volume_muted: false, can_set_volume: true, microphone_pct: Some(30),
        airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: None,
        night_mode: Some(false), auto_scale_ui: Some(false),
    };
    let id = row_id("system-bluetooth");
    for (readback, unavailable, pending, busy, raw_confirmed, accepts, expected) in [
        (Some(true), false, false, true, true, true, Some(t!("Busy"))),
        (None, false, true, true, true, true, Some(t!("Operation pending"))),
        (Some(true), false, false, false, false, true, Some(t!("Read-only"))),
        (Some(false), false, false, false, true, false, Some(t!("Read-only"))),
        (None, false, false, false, false, true, Some(t!("Unknown"))),
        (None, true, false, false, false, true, Some(t!("Unavailable"))),
        (Some(true), false, false, false, true, true, None),
        (Some(false), false, false, false, true, true, None),
    ] {
        model.bluetooth_enabled = readback;
        let reason = bluetooth_disabled_reason(readback, unavailable, pending, busy, raw_confirmed, accepts);
        assert_eq!(reason, expected);
        let availability = QuickSettingsAvailability {
            bluetooth_disabled: reason, bluetooth_navigation_available: true, ..Default::default()
        };
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let pane = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(440.0 * scale, 1050.0 * scale));
            let span = panel_paint::qam_content_span(pane, scale);
            let layout = QuickRowsLayout::new(pane, span, pane.top(), scale, &model, availability);
            let row = layout.rows[5].expect("stock Bluetooth row retained for all readback states");
            assert_eq!(row.id, id);
            assert_eq!(row.enabled, expected.is_none() && readback.is_some());
            assert_eq!(bluetooth_navigation_visible(&model, availability), expected.is_none() && readback == Some(true));
            if expected.is_some() {
                let notes = quick_reason_notes(&model, availability, quick_level_reasons(&model, availability));
                assert!(notes[2].iter().any(|note| note.contains(t!("Bluetooth")) && note.contains(reason.unwrap())));
            }
        }
    }
}

#[test]
fn w52_bluetooth_nav_real_paint_requires_current_whole_row_and_same_contact() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let model = QuickSettingsSectionsModel {
        brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(50),
        volume_muted: false, can_set_volume: true, microphone_pct: Some(30),
        airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(true),
        night_mode: Some(false), auto_scale_ui: Some(false),
    };
    let availability = QuickSettingsAvailability { bluetooth_navigation_available: true, ..Default::default() };
    for scale in [1.0, 1.42, 1.5] {
        for entry in [BluetoothSettingsEntry::AddDevice, BluetoothSettingsEntry::Options] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1200.0));
            let pane = Rect::from_min_size(egui::pos2(300.0, 100.0), egui::vec2(440.0, 1000.0));
            let span = panel_paint::qam_content_span(pane, scale);
            let layout = QuickRowsLayout::new(pane, span, pane.top(), scale, &model, availability);
            let rect = layout.rows.iter().flatten().find(|r| r.id == entry.id()).unwrap().rect;
            assert!(pane.contains_rect(rect));
            let pos = rect.center();
            let mut focus = Focus::default();
            let mut now = 1.0;
            let frame_scale = std::cell::Cell::new(scale);
            let navigation_available = std::cell::Cell::new(true);
            let mut frame = |focus: &mut Focus, visit: u64, active: bool, press: bool,
                on: Option<bool>, viewport: Rect, events: Vec<Event>| {
                now += 0.1;
                let mut got = None;
                let current = QuickSettingsSectionsModel { bluetooth_enabled: on, ..model };
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                    events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, press);
                    let drag = QuickSettingsDragTargets { scope: Some(QuickSettingsDragScope {
                        account: 1, login: 2, launch_epoch: 3, game: None, launch_revision: 0,
                        drawer: 4, visit, page_visit: 5, configure: Some(6),
                        viewport: ui.ctx().viewport_id(), pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
                        bounds: viewport,
                    }), ..Default::default() };
                    got = draw_scoped_quick_settings_sections(ui, focus, None, 0, pane, viewport,
                        pane.top(), frame_scale.get(), active, false, Place::Page, &current,
                        QuickSettingsAvailability {
                            bluetooth_navigation_available: navigation_available.get(), ..availability
                        }, drag).1;
                    focus.end(&[row_id("system-bluetooth")], row_id("system-bluetooth"));
                });
                textures.finish(&mut out);
                got
            };
            let edge = |finger, down| vec![
                Event::PointerMoved(pos),
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(finger),
                    phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
            ];
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
            assert!(focus.exists(entry.id()), "actual current navigation row must be registered");
            focus.current = Some(entry.id());
            assert_eq!(frame(&mut focus, 7, true, true, Some(true), pane, vec![]),
                Some(QuickSettingsSectionIntent::OpenBluetoothSettings(entry)));
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(1, true)), None);
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(1, false)),
                Some(QuickSettingsSectionIntent::OpenBluetoothSettings(entry)));
            for (new_visit, covered, on, wrong_finger, clipped) in [
                (8, false, Some(true), false, false), (7, true, Some(true), false, false),
                (7, false, None, false, false), (7, false, Some(true), true, false),
                (7, false, Some(true), false, true),
            ] {
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(2, true)), None);
                let view = if clipped { Rect::from_min_max(pane.min, egui::pos2(pane.right(), rect.center().y)) } else { pane };
                assert_eq!(frame(&mut focus, new_visit, !covered, false, on, view,
                    edge(if wrong_finger { 3 } else { 2 }, false)), None);
                if covered || on.is_none() || clipped { assert!(!focus.exists(entry.id())); }
                if wrong_finger {
                    // Retire the synthetic original contact before the next
                    // independent gesture; this is not an activation edge.
                    assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![
                        Event::Touch { device_id: TouchDeviceId(1), id: TouchId(2),
                            phase: TouchPhase::Cancel, pos, force: None },
                        Event::PointerGone,
                    ]), None);
                }
            }
            // Losing the entire navigation row for a single publication,
            // coverage or bottom clip must retire ownership even when the
            // same row is fully visible again before the original release.
            for (active, on, clipped) in [
                (true, None, false),
                (false, Some(true), false),
                (true, Some(true), true),
            ] {
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(4, true)), None);
                let view = if clipped { Rect::from_min_max(pane.min, egui::pos2(pane.right(), rect.center().y)) } else { pane };
                assert_eq!(frame(&mut focus, 7, active, false, on, view, vec![]), None);
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(4, false)), None);
                assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
                focus.current = Some(entry.id());
                assert_eq!(frame(&mut focus, 7, true, true, Some(true), pane, vec![]),
                    Some(QuickSettingsSectionIntent::OpenBluetoothSettings(entry)));
            }
            // Revoking navigation independently of the radio retires the old
            // contact too. Restoring the same entry before up is not a new tap.
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(5, true)), None);
            navigation_available.set(false);
            assert_eq!(frame(&mut focus, 7, true, true, Some(true), pane, vec![]), None);
            assert!(!focus.exists(entry.id()));
            navigation_available.set(true);
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(5, false)), None);
            assert!(focus.exists(entry.id()));
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(6, true)), None);
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, edge(6, false)),
                Some(QuickSettingsSectionIntent::OpenBluetoothSettings(entry)));
            // The switch's established A still emits only its original toggle,
            // not the new Settings navigation.
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
            focus.current = Some(row_id("system-bluetooth"));
            assert_eq!(frame(&mut focus, 7, true, true, Some(true), pane, vec![]),
                Some(QuickSettingsSectionIntent::ToggleBluetooth(false)));
            // A return/scale change invalidates the old controller gesture
            // even though the typed settings entry ID itself stays stable.
            assert_eq!(frame(&mut focus, 7, true, false, Some(true), pane, vec![]), None);
            focus.current = Some(entry.id());
            frame_scale.set(if scale == 1.5 { 1.0 } else { 1.5 });
            assert_eq!(frame(&mut focus, 8, true, true, Some(true), pane, vec![]), None);
            assert!(focus.exists(entry.id()));
            assert_eq!(frame(&mut focus, 8, true, false, Some(true), pane, vec![]), None);
            focus.current = Some(entry.id());
            assert_eq!(frame(&mut focus, 8, true, true, Some(true), pane, vec![]),
                Some(QuickSettingsSectionIntent::OpenBluetoothSettings(entry)));
        }
    }
}

fn microphone_icon(muted: Option<bool>) -> QamRowIcon {
    if muted == Some(true) { QamRowIcon::MicrophoneMuted }
    else { QamRowIcon::Microphone }
}

#[test]
fn w52_qam_mic_mute_marker_preserves_gain_geometry_at_150_percent() {
    let row = Rect::from_min_max(egui::pos2(120.0, 200.0), egui::pos2(540.0, 272.0));
    let span = egui::Rangef::new(144.0, 516.0);
    assert_eq!(microphone_icon(None), QamRowIcon::Microphone);
    assert_eq!(microphone_icon(Some(false)), QamRowIcon::Microphone);
    assert_eq!(microphone_icon(Some(true)), QamRowIcon::MicrophoneMuted);
    let normal = panel_paint::qam_slider_geometry(row, span, microphone_icon(Some(false)), 1.5);
    let muted = panel_paint::qam_slider_geometry(row, span, microphone_icon(Some(true)), 1.5);
    assert!(normal.is_adjustable());
    assert_eq!(normal, muted, "mute decorates the glyph, never the gain rail");
}

/// An input lease describes what was actually drawn, not what the worker's
/// current default might become while this contact remains down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QuickSettingsDragScope {
    pub account: u64,
    pub login: u64,
    pub launch_epoch: u64,
    pub game: Option<u32>,
    pub launch_revision: u64,
    pub drawer: u64,
    pub visit: u64,
    pub page_visit: u64,
    pub configure: Option<u64>,
    pub viewport: egui::ViewportId,
    pub pixels_per_point: u32,
    pub bounds: Rect,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct QuickSettingsDragTargets {
    pub scope: Option<QuickSettingsDragScope>,
    pub brightness: Option<u64>,
    pub volume: Option<u64>,
    pub microphone: Option<u64>,
}

/// Passive visual proof, not an input grant. It comes from the actual rail
/// painter, never from last pass's widget response or a replayed tab texture.
#[derive(Clone, Copy)]
pub(crate) struct PaintedLevelRow {
    pub scope: QuickSettingsDragScope,
    pass: u64,
    frame: u64,
    pub endpoint: u64,
    pub percent: u8,
    pub muted: bool,
    row: Rect,
    clip: Rect,
}

impl PaintedLevelRow {
    fn visible_in(self, pass: u64, frame: u64, viewport: egui::ViewportId, ppp: u32,
                  unobscured: Rect) -> bool {
        self.pass == pass && self.frame == frame && self.scope.viewport == viewport
            && self.scope.pixels_per_point == ppp && self.row.is_finite() && self.row.is_positive()
            && self.clip.contains_rect(self.row) && self.scope.bounds.contains_rect(self.row)
            && unobscured.contains_rect(self.row)
    }
}

fn painted_level_key(ctx: &egui::Context, row: &'static str) -> Id {
    Id::new(("qam-same-pass-level-row", ctx.viewport_id(), row))
}

pub(crate) fn clear_painted_levels(ctx: &egui::Context) {
    let volume = painted_level_key(ctx, "volume");
    let brightness = painted_level_key(ctx, "brightness");
    ctx.data_mut(|d| {
        d.remove::<PaintedLevelRow>(volume);
        d.remove::<PaintedLevelRow>(brightness);
    });
}

pub(crate) fn painted_level(ctx: &egui::Context, row: &'static str) -> Option<PaintedLevelRow> {
    let key = painted_level_key(ctx, row);
    if ctx.will_discard() { return None; }
    ctx.data(|d| d.get_temp::<PaintedLevelRow>(key)).filter(|r| r.visible_in(
        ctx.cumulative_pass_nr(), ctx.cumulative_frame_nr(), ctx.viewport_id(),
        ctx.pixels_per_point().to_bits(), ctx.content_rect(),
    ))
}

pub(crate) fn qam_endpoint_generation<T: Clone + PartialEq + Send + Sync + 'static>(
    ctx: &egui::Context, row: &'static str, current: Option<&T>,
) -> Option<u64> {
    let current = current?;
    let id = Id::new(("qam-live-target", ctx.viewport_id(), row));
    ctx.data(|d| d.get_temp::<(Option<T>, u64)>(id))
        .filter(|(cached, generation)| *generation != 0 && cached.as_ref() == Some(current))
        .map(|(_, generation)| generation)
}

#[test]
fn w17_level_paint_proof_cannot_use_an_old_pass_or_partial_row() {
    let vp = egui::ViewportId::ROOT;
    let area = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(120.0, 80.0));
    let row = Rect::from_min_max(egui::pos2(10.0, 10.0), egui::pos2(110.0, 40.0));
    let scale = 1.25_f32.to_bits();
    let scope = QuickSettingsDragScope {
        account: 1, login: 2, launch_epoch: 2, game: Some(3), launch_revision: 4,
        drawer: 5, visit: 6, page_visit: 7, configure: Some(8), viewport: vp,
        pixels_per_point: scale, bounds: area,
    };
    let proof = PaintedLevelRow { scope, pass: 41, frame: 40, endpoint: 4, percent: 30,
        muted: false, row, clip: area };
    assert!(proof.visible_in(41, 40, vp, scale, area));
    assert!(!proof.visible_in(42, 40, vp, scale, area)); // replaced egui pass
    assert!(!proof.visible_in(41, 41, vp, scale, area)); // skipped painter / cover
    assert!(!proof.visible_in(41, 40, vp, 1.5_f32.to_bits(), area));
    let clipped = PaintedLevelRow { clip: Rect::from_min_max(area.min, egui::pos2(120.0, 35.0)), ..proof };
    assert!(!clipped.visible_in(41, 40, vp, scale, area));
}

/// Retain exact typed endpoint equality without exposing a worker's private
/// endpoint type or putting identifying strings into focus ids or diagnostics.
pub(crate) fn observe_qam_endpoint<T: Clone + PartialEq + Send + Sync + 'static>(
    ctx: &egui::Context, row: &'static str, current: Option<&T>,
) -> Option<u64> {
    let id = Id::new(("qam-live-target", ctx.viewport_id(), row));
    ctx.data_mut(|data| {
        let (previous, generation) = data.get_temp::<(Option<T>, u64)>(id).unwrap_or((None, 0));
        let changed = previous.as_ref() != current;
        let generation = if changed {
            match generation.checked_add(1) {
                Some(next) => next,
                None => {
                    data.insert_temp(id, (None::<T>, generation));
                    return None;
                }
            }
        } else { generation };
        if changed { data.insert_temp(id, (current.cloned(), generation)); }
        current.map(|_| generation).filter(|g| *g != 0)
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum QamContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct QamLevelDrag {
    row: Id,
    endpoint: u64,
    scope: QuickSettingsDragScope,
    geometry: panel_paint::QuickSliderGeometry,
    contact: QamContact,
    position: egui::Pos2,
    observed: u8,
    muted: Option<bool>,
    request: Option<u64>,
    frame: u64,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn bind_quick_level_drag(ui: &Ui, row: &'static str, request: u64) {
    let frame = ui.ctx().cumulative_frame_nr();
    let key = ui.id().with("qam-quick-level-pointer");
    ui.ctx().data_mut(|data| {
        if let Some(mut hold) = data.get_temp::<QamLevelDrag>(key)
            .filter(|hold| hold.row == row_id(row)
                && hold.frame == frame)
        {
            hold.request = Some(request);
            data.insert_temp(key, hold);
        }
    });
}

// Admission failure is current and row-local; delayed failures may only
// retire the contact that actually queued that exact request.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn retire_quick_level_drag(ui: &Ui, row: &'static str, request: Option<u64>) {
    let key = ui.id().with("qam-quick-level-pointer");
    ui.ctx().data_mut(|data| {
        if data.get_temp::<QamLevelDrag>(key).is_some_and(|hold|
            hold.row == row_id(row)
                && request.is_none_or(|id| hold.request == Some(id)))
        {
            data.remove::<QamLevelDrag>(key);
        }
        if row == "brightness" {
            data.remove::<BacklightPendingFocus>(ui.id().with("qam-quick-backlight-pending-focus"));
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
struct LevelStepTarget {
    scope: QuickSettingsDragScope,
    endpoint: u64,
    geometry: panel_paint::QuickSliderGeometry,
    muted: Option<bool>,
}

impl LevelStepTarget {
    fn same_owner(self, other: Self) -> bool {
        self.scope == other.scope && self.endpoint == other.endpoint && self.muted == other.muted
    }
}

// A live read can be below the write floor. A decrease from there
// must not brighten the panel or become a new manual brightness request.
fn stepped_level_percent(pct: u8, min_pct: u8, delta: i32) -> Option<u8> {
    if delta == 0 || (delta < 0 && pct <= min_pct) {
        return None;
    }
    let next = (i32::from(pct) + 5 * delta.signum()).clamp(i32::from(min_pct), 100) as u8;
    (next != pct).then_some(next)
}

// The producer stamps only a newly accepted native direction. Read the
// exact frame and polarity; neither a held repeat nor a neutral frame proves
// fresh intent for a replacement target.
fn fresh_level_direction(ctx: &egui::Context, frame: u64, delta: i32) -> bool {
    let arrow = match delta.signum() {
        -1 => egui::Key::ArrowLeft,
        1 => egui::Key::ArrowRight,
        _ => return false,
    };
    ctx.data(|data| data.get_temp::<(u64, i32)>(Id::new("qam-fresh-game-gain-direction")))
        == Some((frame, delta.signum()))
        || ctx.input(|i| i.raw.events.iter().any(|event| matches!(event,
            egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == arrow)))
}

#[derive(Clone, Copy)]
struct QuickTargetFrame<T> {
    frame: u64,
    painted: Option<T>,
    prior: Option<Option<T>>,
}

// Egui routes a new click against the previously registered widget; D-pad
// stepping likewise starts from the previous logical ID. Carry across only
// the target from the immediately preceding frame, never a missing paint.
// Preserve that comparison during repeated egui passes of this frame.
fn observe_target<T: Copy + Send + Sync + 'static>(
    ctx: &egui::Context, key: Id, frame: u64, painted: Option<T>,
) -> Option<Option<T>> {
    ctx.data_mut(|data| {
        let prior = data.get_temp::<QuickTargetFrame<T>>(key).and_then(|old| {
            if old.frame == frame {
                old.prior
            } else {
                Some(if old.frame.checked_add(1) == Some(frame) {
                    old.painted
                } else {
                    None
                })
            }
        });
        data.insert_temp(key, QuickTargetFrame { frame, painted, prior });
        prior
    })
}

#[allow(clippy::type_complexity)]
fn observe_level_step(
    ui: &Ui, id: Id, frame: u64, step_target: Option<LevelStepTarget>, scoped: bool,
) -> (Option<Option<LevelStepTarget>>, bool, Id) {
    // The step belongs to a logical stock rail in this viewport, not to
    // its transient child Ui. A replacement child must see the old scoped
    // target (or the missing frame), so a held direction cannot begin a
    // new output/microphone action just because its widget namespace changed.
    // Legacy projections without a live scope retain their local behavior.
    let step_key = if scoped {
        Id::new(("qam-quick-level-scoped-step", ui.ctx().viewport_id(), id))
    } else {
        ui.id().with("qam-quick-level-step").with(id)
    };
    let prior_step = observe_target(ui.ctx(), step_key, frame, step_target);
    let step_matches = prior_step.is_none_or(|previous| previous == step_target);
    let fresh_key = step_key.with("fresh-direction-required");
    if prior_step.is_some_and(|previous| match (previous, step_target) {
        (Some(before), Some(now)) => !before.same_owner(now),
        (None, None) => false,
        _ => true,
    }) {
        ui.ctx().data_mut(|data| data.insert_temp(fresh_key, true));
    }
    (prior_step, step_matches, fresh_key)
}
fn admitted_level_step(
    ui: &Ui, frame: u64, fresh_key: Id, step_target: Option<LevelStepTarget>,
    pct: u8, min_pct: u8, delta: i32,
) -> Option<u8> {
    if delta == 0 {
        return None;
    }
    if ui.ctx().data(|data| data.get_temp::<bool>(fresh_key)).unwrap_or(false) {
        if step_target.is_none() || ui.ctx().will_discard() || !fresh_level_direction(ui.ctx(), frame, delta) {
            return None;
        }
        ui.ctx().data_mut(|data| data.remove::<bool>(fresh_key));
    }
    stepped_level_percent(pct, min_pct, delta)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NightInteraction {
    pub revision: u64,
    pub wake: u64,
    pub output: (u64, u64),
    pub configured: Option<bool>,
    pub manual: bool,
    // New activation's exact civil-morning deadline, not a per-second
    // or per-minute timer lease. Existing manual Off needs no new expiry.
    pub activation_expiry: Option<i64>,
}

impl NightInteraction {
    pub(crate) fn observed(
        cfg: super::super::super::system::display_ergonomics::NightModeConfig,
        revision: u64, wake: u64, output: (u64,u64),
        painted_time: Option<super::super::super::system::display_ergonomics::NightWallTime>,
        activation: Option<(super::super::super::system::display_ergonomics::NightWallTime, i64)>,
    ) -> Option<Self> {
        if output.0 == 0 { return None; }
        let manual = cfg.manual_active_at(painted_time)?;
        let configured = cfg.configured_state_at(painted_time);
        if cfg.requires_wall_clock() && configured.is_none() { return None; }
        // The current activation read may cross a real schedule/expiry
        // boundary after the painted clock sample. Deny that old frame.
        let current_time = activation.map(|(time, _)| time).or(painted_time);
        if cfg.manual_active_at(current_time) != Some(manual)
            || cfg.configured_state_at(current_time) != configured { return None; }
        let activation_expiry = if manual { None } else { Some(activation?.1) };
        Some(Self { revision, wake, output, configured, manual, activation_expiry })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct QuickToggleTarget {
    scope: Option<QuickSettingsDragScope>,
    face: Rect,
    readback: bool,
    night: Option<NightInteraction>,
    adaptive: Option<((u64, bool), Option<u64>)>,
}

#[derive(Clone, Copy)]
struct QuickTogglePress {
    scope: Option<QuickSettingsDragScope>,
    rect: Rect,
    readback: bool,
    night: Option<NightInteraction>,
    adaptive: Option<((u64, bool), Option<u64>)>,
    // Focus as actually owned after the accepted Night contact. A later
    // independent focus change cannot be stolen by the old up.
    night_focus: Option<Id>,
    contact: QamContact,
    frame: u64,
}

fn take_quick_toggle_press(ctx: &egui::Context, key: Id) -> Option<QuickTogglePress> {
    // Egui's remove_temp requires Default. Copy and remove the existing
    // ticket under the same data lock without inventing a press.
    ctx.data_mut(|data| {
        let press = data.get_temp::<QuickTogglePress>(key);
        data.remove::<QuickTogglePress>(key);
        press
    })
}

// A click can be attributed by egui to the previous pass's widget rect.
// Check the current release coordinates and the same physical contact.
fn toggle_release_matches(
    events: &[egui::Event],
    contact: QamContact,
    rect: Rect,
) -> bool {
    use egui::{Event, TouchPhase};
    let mut primary_release = 0;
    let mut touch_end = 0;
    for event in events {
        match *event {
            Event::WindowFocused(false) => return false,
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, .. } => {
                if !rect.contains(pos) { return false; }
                primary_release += 1;
            }
            Event::Touch { device_id, id, phase, pos, .. } => {
                if contact != QamContact::Touch(device_id, id) || !rect.contains(pos) {
                    return false;
                }
                match phase {
                    TouchPhase::End => touch_end += 1,
                    TouchPhase::Cancel => return false,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    primary_release == 1 && match contact {
        QamContact::Mouse => touch_end == 0,
        QamContact::Touch(..) => touch_end == 1,
    }
}

// A pending backlight readback can temporarily hide the observed value.
// This anchor never grants an input lease and stores no value to replay.
#[derive(Clone, Copy)]
struct BacklightPendingFocus {
    scope: QuickSettingsDragScope,
    endpoint: u64,
    frame: u64,
}

fn drag_contact(
    events: &[egui::Event], prior: Option<QamContact>, pressed: bool,
    contains: impl Fn(egui::Pos2) -> bool,
) -> Option<QamContact> {
    use egui::{Event, TouchPhase};
    let mut touched = false;
    let mut contact = None;
    let mut ended = false;
    let mut started = false;
    let mut mouse_start = None;
    for e in events {
        match *e {
            Event::WindowFocused(false) | Event::PointerGone => return None,
            Event::Touch { device_id, id, phase, pos, .. } => {
                touched = true;
                let actual = QamContact::Touch(device_id, id);
                if contact.is_some_and(|value| value != actual) || ended { return None; }
                contact = Some(actual);
                match phase {
                    TouchPhase::Start if !started && pressed && prior.is_none() && contains(pos) => { started = true; }
                    TouchPhase::Move if prior == Some(actual) || pressed && contains(pos) => {}
                    TouchPhase::End if pressed && prior.is_none() && contains(pos) => { ended = true; }
                    _ => return None,
                }
            }
            Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, .. } => {
                if mouse_start.replace(pos).is_some() { return None; }
            }
            _ => {}
        }
    }
    if touched {
        return contact.filter(|actual| started || prior == Some(*actual));
    }
    if pressed { mouse_start.filter(|pos| contains(*pos)).map(|_| QamContact::Mouse) } else { prior }
}

// An admitted hold alone is not another volume request. In particular,
// repainting a newly observed value while the contact sits still must not
// restore the old desired value, and a touch must own its real move event.
fn new_level_motion(events: &[egui::Event], contact: QamContact, previous: egui::Pos2, now: egui::Pos2) -> bool {
    previous != now && events.iter().any(|event| match (contact, event) {
        (QamContact::Mouse, egui::Event::PointerMoved(pos)) => *pos == now,
        (QamContact::Touch(device, touch), egui::Event::Touch {
            device_id, id, phase: egui::TouchPhase::Move, pos, ..
        }) => *device_id == device && *id == touch && *pos == now,
        _ => false,
    })
}

// Only an already admitted hold may consume the final real movement before a
// normal release. A touch's synthetic pointer projection is never its motion.
// The release coordinate is a boundary check, not an extra sample.
fn ended_level_motion(
    events: &[egui::Event], contact: QamContact, previous: egui::Pos2,
    in_lane: impl Fn(egui::Pos2) -> bool,
) -> Option<egui::Pos2> {
    use egui::{Event, PointerButton, TouchPhase};
    let mut movement = None;
    let (mut up, mut end, mut gone) = (false, false, false);
    for event in events {
        match *event {
            Event::WindowFocused(false) => return None,
            Event::PointerGone => {
                if !up || (contact != QamContact::Mouse && !end) || gone { return None; }
                gone = true;
            }
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } => {
                if pressed || up || gone || !in_lane(pos) { return None; }
                up = true;
            }
            Event::PointerMoved(pos) => {
                if up || end || gone || !in_lane(pos) { return None; }
                if contact == QamContact::Mouse { movement = Some(pos); }
            }
            Event::Touch { device_id, id, phase, pos, .. } => {
                if contact != QamContact::Touch(device_id, id) || end || gone || !in_lane(pos) {
                    return None;
                }
                match phase {
                    TouchPhase::Move if !up => movement = Some(pos),
                    TouchPhase::End => end = true,
                    _ => return None,
                }
            }
            _ => {}
        }
    }
    movement.filter(|pos| *pos != previous && up && (contact == QamContact::Mouse || end))
}

const QUICK_ROWS: [&str; 12] = [
    "brightness", "volume", "microphone", "system-airplane", "system-wifi",
    "system-bluetooth", "night-mode", "auto-scale-ui",
    "bluetooth-add-device", "bluetooth-options", "adaptive-brightness", "reorder-controllers",
];
// Keep the eight stable row indexes and put the conditional entries exactly
// after the Bluetooth switch in real vertical paint/traversal order.
const QUICK_ROW_ORDER: [usize; 12] = [0, 10, 1, 2, 3, 4, 5, 8, 9, 6, 11, 7];

// A local navigation/action row never borrows another endpoint's press or a partially painted row.
#[allow(clippy::too_many_arguments)]
fn draw_scoped_action(ui: &Ui, focus: &mut Focus, row: Option<QuickRow>, key: Id,
    label: &str, icon: &str, viewport: Rect, active: bool, allow_partial_bottom: bool,
    place: Place, s: f32, drag_scope: Option<QuickSettingsDragScope>, manual_scroll: bool,
    landing: Option<Id>) -> bool {
    let ui_clip = ui.clip_rect();
    let clip = viewport.intersect(ui_clip);
    let frame = ui.ctx().cumulative_frame_nr();
    let (pointer_pressed, pointer_released, pointer_down, pointer_pos) = ui.input(|i|
        (i.pointer.button_pressed(egui::PointerButton::Primary), i.pointer.button_released(egui::PointerButton::Primary),
         i.pointer.primary_down(), i.pointer.interact_pos()));
    let previous = take_quick_toggle_press(ui.ctx(), key.with("press"));
    let visible = row.and_then(|row| rail::visible_whole_row(row.rect, viewport, ui_clip, allow_partial_bottom));
    // Logical focus registration is independent of transient input
    // ownership. Scrolling or a window focus loss cannot make a still
    // enabled, fully painted navigation row disappear from Focus::end.
    let registered = active && row.zip(visible).is_some_and(|(row, visible)|
        row.enabled && visible.contains_rect(row.rect) && clip.contains_rect(row.rect));
    let target = row.zip(visible).filter(|_| registered
        && quick_surface_current(ui, active) && drag_scope.is_some() && !manual_scroll)
        .map(|(row, _)| QuickToggleTarget { scope: drag_scope, face: row.rect, readback: true, night: None, adaptive: None });
    let prior_target = observe_target(ui.ctx(), key.with("paint"), frame, target);
    let Some((QuickRow { id, rect, .. }, visible)) = row.zip(visible) else { return false; };
    let stable = target.is_some() && prior_target == Some(target);
    let prior = previous.filter(|p| stable && p.scope == drag_scope && p.rect == rect
        && p.readback && (p.frame == frame || p.frame.checked_add(1) == Some(frame)));
    let contains = |pos| rect.contains(pos);
    let (contact, release_matches) = ui.input(|i| {
        let events = &i.raw.events;
        if !stable || (pointer_pressed && pointer_released) || events.iter().any(|event| match event {
            egui::Event::WindowFocused(false) => true,
            egui::Event::Touch { phase: egui::TouchPhase::Move, pos, .. } => !contains(*pos),
            _ => false,
        }) { return (None, false); }
        let contact = if pointer_pressed {
            drag_contact(events, None, true, contains)
        } else if pointer_released {
            prior.map(|p| p.contact)
        } else {
            drag_contact(events, prior.map(|p| p.contact), false, contains)
        };
        let released = pointer_released && contact.is_some_and(|c| toggle_release_matches(events, c, rect));
        (contact, released)
    });
    if registered && landing == Some(id) { focus.redirect_direction(id); }
    if registered && !stable && focus.current == Some(id) {
        // Focus::item registers even with an empty hit clip and can
        // otherwise consume a controller A on that logical row.
        let _ = focus.take_press();
    }
    // Egui assigns a new down using the preceding paint. A restored, permitted
    // row must publish its true hit geometry even while rejecting the old up.
    // Give Focus the click witness so rejection cannot move focus or play a cue.
    let hit_clip = if target.is_some() { visible.intersect(clip) } else { Rect::NOTHING };
    if registered && (!stable || (pointer_released && !release_matches)) {
        focus.witness_next_pointer_click(id, None);
    }
    let hit = registered.then(|| focus.item(ui, id, rect, hit_clip, place));
    if stable && pointer_down && pointer_pos.is_some_and(contains)
        && let Some(contact) = contact
        && (prior.is_some() && !pointer_pressed
            || hit.as_ref().and_then(|h| h.response.as_ref())
                .is_some_and(|r| r.is_pointer_button_down_on()))
    {
        ui.ctx().data_mut(|data| data.insert_temp(key.with("press"), QuickTogglePress {
            scope: drag_scope, rect, readback: true, night: None, adaptive: None, night_focus: None, contact, frame,
        }));
    }
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused { focus.hide_ring(); }
    let p = ui.painter().with_clip_rect(visible);
    let font = w::font_medium(15.0 * s);
    let palette = SteamSkinPalette::steam_deck_dark();
    if compact_navigation(rect.width(), paint::text_width(&p, label, font.clone()),
        paint::text_width(&p, icons::CARET_RIGHT, w::font_medium(14.0 * s)), s)
    {
        steam_skin_panels::paint_qam_field_surface(&p, rect, focused, s);
        let inset = (8.0 * s).min(rect.width() * 0.1);
        let cell = Rect::from_min_size(egui::pos2(rect.left() + inset, rect.top()),
            egui::vec2((rect.width() - 2.0 * inset).max(1.0), rect.height()));
        super::super::chrome::paint_cell_label(&p, cell, label, font, palette.text_primary);
    } else {
        steam_skin_panels::paint_qam_action_row(&p, rect, icon, label, icons::CARET_RIGHT,
            focused, false, s, &palette);
    }
    // A controller A cannot borrow a held/starting pointer. A valid
    // release is the sole pointer-owned activation in this batch.
    let pointer_batch = pointer_pressed || pointer_down || pointer_released;
    stable && (!pointer_batch || (!pointer_pressed && !pointer_down && release_matches))
        && hit.is_some_and(|h| h.activated)
}

// These real content-space rows use the same M45I hit, paint and contact guard as
// the stock Add/Options siblings. A stable focus id alone is not a sampled target.
#[allow(clippy::too_many_arguments)]
fn draw_paired_bluetooth_rows(ui: &Ui, focus: &mut Focus, rows: &[QuickRow],
    devices: &[QuickBtDevice], viewport: Rect, active: bool, partial: bool, place: Place,
    scale: f32, scope: Option<QuickSettingsDragScope>, scrolling: bool, landing: Option<Id>,
) -> Option<(Id, Id)> {
    let mut selected = None;
    for (row, dev) in rows.iter().zip(devices) {
        if row.id == dev.id && draw_scoped_action(ui, focus, Some(*row),
            ui.id().with((dev.id, dev.publication)), &dev.label, dev.icon, viewport, active,
            partial, place, scale, scope, scrolling, landing) && selected.is_none() {
            selected = Some((dev.id, dev.publication));
        }
    }
    selected
}

#[test]
fn w53_paired_qam_real_rows_require_two_paints_and_one_matching_release() {
    use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let pane = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(720.0, 200.0));
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 340.0));
    let dev = |id: u32, pubn: u32, label: &str| QuickBtDevice { id: Id::new(id),
        publication: Id::new(pubn), label: label.into(), icon: "" };
    let a = dev(1, 11, "Twin 1  Audio  Connected  74%  Settings > Disconnect");
    let b = dev(2, 12, "Twin 2  Audio  Disconnected  Connect");
    let mut focus = Focus::default();
    let mut time = 10.0;
    let rect = |n: u32| Rect::from_min_size(egui::pos2(35.0, 35.0 + n as f32 * 46.0),
        egui::vec2(650.0, 44.0));
    let edge = |n, down, finger| { let pos = rect(n).center(); vec![Event::PointerMoved(pos),
        Event::PointerButton { pos, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE },
        Event::Touch { device_id: TouchDeviceId(1), id: TouchId(finger),
            phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None }] };
    let mut frame = |focus: &mut Focus, faces: &[QuickBtDevice], event: Vec<Event>, dpr: f32, area, active, press| {
        time += 0.1; let mut issued = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
            events: event, ..Default::default() }, |ui| {
            focus.begin(ui, None, press);
            let scope = QuickSettingsDragScope { account: 1, login: 2, launch_epoch: 3, game: None,
                launch_revision: 0, drawer: 4, visit: 5, page_visit: 6, configure: Some(7),
                viewport: ui.ctx().viewport_id(), pixels_per_point: dpr.to_bits(), bounds: pane };
            let rows: Vec<_> = faces.iter().enumerate().map(|(i,d)| QuickRow {
                id: d.id, rect: rect(i as u32), enabled: true }).collect();
            issued = draw_paired_bluetooth_rows(ui, focus, &rows, faces, area, active, false,
                Place::Page, 1.0, Some(scope), false, None);
            focus.end(&[a.id, b.id], a.id);
        });
        textures.finish(&mut out);
        let painted: Vec<_> = out.shapes.iter().filter_map(|s| if let egui::Shape::Text(t) = &s.shape {
            Some(t.galley.job.text.clone()) } else { None }).collect();
        (issued, painted)
    };
    let both = vec![a.clone(), b.clone()];
    let first = frame(&mut focus, &both, vec![], 1.0, pane, true, false);
    assert_eq!(first.0, None); assert!(first.1.contains(&a.label) && first.1.contains(&b.label));
    assert!(focus.exists(a.id) && focus.exists(b.id));
    focus.current=Some(b.id);
    assert_eq!(frame(&mut focus, &both, vec![], 1.0, pane, true, true).0, Some((b.id,b.publication)));
    assert_eq!(frame(&mut focus, &both, edge(1,true,1), 1.0, pane, true, false).0, None);
    assert_eq!(frame(&mut focus, &both, edge(1,false,1), 1.0, pane, true, false).0, Some((b.id,b.publication)));
    assert_eq!(frame(&mut focus, &both, vec![], 1.0, pane, true, false).0, None);
    for mode in 0..5 {
        let mut altered = both.clone();
        let mut area = pane; let mut scale = 1.0; let mut active = true;
        frame(&mut focus, &both, vec![], 1.0, pane, true, false);
        frame(&mut focus, &both, vec![], 1.0, pane, true, false);
        assert_eq!(frame(&mut focus, &both, edge(1,true,2), 1.0, pane, true, false).0,None);
        match mode { 0 => altered[1].publication = Id::new("hotplug"),
            1 => altered.swap(0,1), 2 => scale = 1.5,
            3 => area.max.y = rect(1).center().y, _ => active = false }
        assert_eq!(frame(&mut focus, &altered, edge(1,false,2), scale, area, active, false).0,None);
    }
    let off = frame(&mut focus, &[], vec![], 1.0, pane, true, false);
    assert!(off.0.is_none() && !off.1.iter().any(|s|s.contains("Twin")));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_pad_move(ui: &Ui, focus: &mut Focus, id: Id, label: &str, rect: Rect,
    viewport: Rect, active: bool, place: Place, scale: f32, scope: QuickSettingsDragScope) -> bool {
    draw_scoped_action(ui, focus, Some(QuickRow { id, rect, enabled: true }), ui.id().with(id),
        label, icons::CONTROLLER, viewport, active && ui.is_enabled() && ui.is_visible(),
        false, place, scale, Some(scope), false, None)
}

#[derive(Clone, Copy)]
struct QuickRow {
    id: Id,
    rect: Rect,
    enabled: bool,
}

// Group equal display reasons. The reason is a readable non-interactive
// note, never part of a switch label or its hit rectangle.
fn grouped_toggle_reasons<const N: usize>(entries: [(&str, Option<&str>); N]) -> Vec<String> {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for (label, reason) in entries {
        let Some(reason) = reason else { continue; };
        if let Some((_, labels)) = groups.iter_mut().find(|(existing, _)| *existing == reason) {
            labels.push(label);
        } else {
            groups.push((reason, vec![label]));
        }
    }
    groups.into_iter().map(|(reason, labels)| format!("{}: {reason}", labels.join(" / "))).collect()
}

fn toggle_reason<'a>(on: Option<bool>, disabled: Option<&'a str>) -> Option<&'a str> {
    disabled.or_else(|| on.is_none().then(|| t!("Unknown")))
}

// Only this exact provider reason moves out of the scroll flow. The
// original reason still arrives at the toggle interlock unchanged.
fn is_ssh_guard_reason(reason: &str) -> bool {
    reason == t!("Wi-Fi changes blocked while SSH is active")
}

fn inline_wireless_guard_reason(reason: &str) -> bool {
    reason == t!("Airplane mode") || reason == t!("Permission denied")
}

fn radio_ssh_help_id(row: Id) -> Id {
    row.with("ssh-guard-explanation")
}

// The write guard is not a readback: if the provider did not report a
// position, the read-only description must communicate both facts.
fn radio_ssh_help_text(label: &str, on: Option<bool>) -> String {
    let guard = t!("Wi-Fi changes blocked while SSH is active");
    if on.is_some() { format!("{label}: {guard}") }
    else { format!("{label}: {} · {guard}", t!("Unknown")) }
}

// Paint above the row where possible, otherwise below/within the active
// body. This is late, paint-only ink, not a scroll node or pointer target.
fn paint_radio_ssh_help(p: &egui::Painter, anchor: Rect, clip: Rect, span: egui::Rangef, s: f32, description: &str) {
    let bounds = clip.intersect(Rect::from_x_y_ranges(span, clip.y_range()));
    let padding = 8.0 * s;
    if bounds.width() <= 2.0 * padding || bounds.height() <= 2.0 * padding { return; }
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = bounds.width() - 2.0 * padding;
    job.wrap.break_anywhere = true;
    job.append(description, 0.0, egui::text::TextFormat {
            font_id: w::font(13.0 * s), color: panel_paint::QamPalette::WHITE,
            ..Default::default()
        });
    let p = p.with_clip_rect(bounds);
    let galley = p.layout_job(job);
    let height = galley.size().y + 2.0 * padding;
    if height > bounds.height() { return; }
    let gap = 3.0 * s;
    let above = anchor.top() - gap - height;
    let below = anchor.bottom() + gap;
    let y = if above >= bounds.top() { above } else { below.min(bounds.bottom() - height).max(bounds.top()) };
    let tip = Rect::from_min_size(egui::pos2(bounds.left(), y),
        egui::vec2((galley.size().x + 2.0 * padding).min(bounds.width()), height));
    p.rect_filled(tip, 4, panel_paint::QamPalette::PANEL_BG);
    p.rect_stroke(tip, 4, egui::Stroke::new(s, panel_paint::QamPalette::FIELD_SUBTEXT_INK), egui::StrokeKind::Inside);
    p.galley(tip.min + egui::vec2(padding, padding), galley, panel_paint::QamPalette::WHITE);
}

fn quick_level_reasons(
    model: &QuickSettingsSectionsModel,
    availability: QuickSettingsAvailability<'_>,
) -> [Option<&'static str>; 3] {
    [
        availability.brightness_disabled.or_else(|| {
            if model.brightness_pct.is_none() { Some(t!("Backlight unavailable")) }
            else if !model.can_set_brightness { Some(t!("Read-only")) } else { None }
        }),
        if model.volume_pct.is_none() { Some(t!("Unknown")) }
        else if !model.can_set_volume { Some(t!("Read-only")) } else { None },
        if model.microphone_pct.is_some() || availability.microphone_placeholder {
            availability.microphone_disabled.or_else(|| model.microphone_pct.is_none().then(|| t!("Unknown")))
        } else { None },
    ]
}

// Equal wireless guards are stated once beneath the adjacent pair; when the
// reasons differ, each stays with its row. These are scroll-body text only.
fn quick_radio_reason_notes(
    airplane: Option<&str>, wifi: Option<&str>,
) -> [Option<String>; 2] {
    let air_label = t!("Airplane mode");
    let wifi_label = t!("Wi-Fi");
    if let Some(reason) = airplane.filter(|reason| Some(*reason) == wifi) {
        return [None, Some(format!("{air_label} / {wifi_label}: {reason}"))];
    }
    [
        airplane.map(|reason| format!("{air_label}: {reason}")),
        wifi.map(|reason| format!("{wifi_label}: {reason}")),
    ]
}

fn quick_reason_notes(
    model: &QuickSettingsSectionsModel,
    availability: QuickSettingsAvailability<'_>,
    [brightness, volume, microphone]: [Option<&'static str>; 3],
) -> [Vec<String>; 4] {
    [
        grouped_toggle_reasons([
            (t!("Brightness"), brightness),
            (t!("Enable Adaptive Brightness"), availability.adaptive
                .and_then(|view| toggle_reason(view.on, view.disabled.as_deref()))),
        ]),
        grouped_toggle_reasons([(t!("Volume"), volume), (t!("Microphone"), microphone)]),
        grouped_toggle_reasons([
            (t!("Airplane mode"), toggle_reason(model.airplane_mode, availability.airplane_disabled)
                .filter(|reason| !(is_ssh_guard_reason(reason) || inline_wireless_guard_reason(reason)))),
            (t!("Wi-Fi"), toggle_reason(model.wifi_enabled, availability.wifi_disabled)
                .filter(|reason| !(is_ssh_guard_reason(reason) || inline_wireless_guard_reason(reason)))),
            (t!("Bluetooth"), toggle_reason(model.bluetooth_enabled, availability.bluetooth_disabled)),
            (t!("Night mode"), toggle_reason(model.night_mode, availability.night_mode_disabled)),
        ]),
        grouped_toggle_reasons([
            (t!("Automatically scale UI"), toggle_reason(model.auto_scale_ui, availability.auto_scale_disabled)),
        ]),
    ]
}

fn quick_reason_galley(p: &egui::Painter, span: egui::Rangef, s: f32, text: &str) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = span.span().max(1.0);
    job.wrap.break_anywhere = true;
    job.append(text, 0.0, egui::text::TextFormat {
        font_id: w::font(12.5 * s), color: panel_paint::QamPalette::FIELD_SUBTEXT_INK,
        ..Default::default()
    });
    p.layout_job(job)
}

type QuickReasonGalley = std::sync::Arc<egui::Galley>;

fn place_quick_reason(
    notes: &mut Vec<(Rect, QuickReasonGalley)>, y: &mut f32,
    span: egui::Rangef, s: f32, galley: QuickReasonGalley,
) {
    let rect = Rect::from_min_size(egui::pos2(span.min, *y),
        egui::vec2(span.span().max(1.0), galley.size().y.max(s)));
    notes.push((rect, galley));
    *y = rect.bottom() + 3.0 * s;
}

struct QuickRowsLayout {
    headers: [Rect; 4],
    rows: [Option<QuickRow>; 12],
    bt_devices: Vec<QuickRow>,
    notes: Vec<(Rect, QuickReasonGalley)>,
    ssh_help: [bool; 2],
    end: f32,
}

impl QuickRowsLayout {
    fn measured(
        p: &egui::Painter, pane: Rect, span: egui::Rangef, y: f32, s: f32,
        model: &QuickSettingsSectionsModel, availability: QuickSettingsAvailability<'_>,
        levels: [Option<&'static str>; 3],
    ) -> Self {
        let reason_notes = quick_reason_notes(model, availability, levels).map(|group|
            group.iter().map(|text| quick_reason_galley(p, span, s, text)).collect());
        let radio_notes = quick_radio_reason_notes(
            availability.airplane_disabled.filter(|reason| inline_wireless_guard_reason(reason)),
            availability.wifi_disabled.filter(|reason| inline_wireless_guard_reason(reason)),
        ).map(|note| note.as_deref().map(|text| quick_reason_galley(p, span, s, text)));
        Self::with_notes(pane, span, y, s, model, availability, reason_notes, radio_notes)
    }

    #[cfg(test)]
    fn new(pane: Rect, span: egui::Rangef, y: f32, s: f32,
        model: &QuickSettingsSectionsModel, availability: QuickSettingsAvailability<'_>) -> Self {
        Self::with_notes(pane, span, y, s, model, availability,
            std::array::from_fn(|_| Vec::new()), [None, None])
    }

    fn with_notes(
        pane: Rect, span: egui::Rangef, mut y: f32, s: f32,
        model: &QuickSettingsSectionsModel, availability: QuickSettingsAvailability<'_>,
        reason_notes: [Vec<QuickReasonGalley>; 4],
        mut radio_notes: [Option<QuickReasonGalley>; 2],
    ) -> Self {
        // Keep official BT-off geometry exactly stock. Only the actual,
        // actionable expanded Bluetooth routes justify denser spacing.
        // This does not change any readback, permission or note visibility.
        let expanded_bluetooth = bluetooth_navigation_visible(model, availability);
        let enabled = [
            model.brightness_pct.is_some(),
            model.volume_pct.is_some() || availability.audio_navigation_available,
            model.microphone_pct.is_some() || availability.audio_navigation_available,
            model.airplane_mode.is_some() && availability.airplane_disabled.is_none(),
            model.wifi_enabled.is_some() && availability.wifi_disabled.is_none(),
            model.bluetooth_enabled.is_some() && availability.bluetooth_disabled.is_none(),
            model.night_mode.is_some() && availability.night_mode_disabled.is_none(),
            model.auto_scale_ui.is_some() && availability.auto_scale_disabled.is_none(),
            expanded_bluetooth,
            expanded_bluetooth,
            availability.adaptive.is_some_and(|view| view.on.is_some() && view.disabled.is_none()),
            availability.pad_order_token.is_some(),
        ];
        let mut headers = [Rect::NOTHING; 4];
        let mut rows = [None; 12];
        let mut bt_devices = Vec::new();
        let mut notes = Vec::new();
        for (section, (range, group)) in [&QUICK_ROW_ORDER[..2], &QUICK_ROW_ORDER[2..4],
            &QUICK_ROW_ORDER[4..11], &QUICK_ROW_ORDER[11..]]
            .into_iter().zip(reason_notes).enumerate()
        {
            let header = Rect::from_min_max(
                egui::pos2(span.min, y),
                egui::pos2(span.max, y + panel_paint::SECTION_HEADER_HEIGHT_CSS * s),
            );
            headers[section] = header;
            y = header.bottom() + panel_paint::SECTION_HEADER_GAP_CSS * s;
            for &index in range {
                if index == 2 && model.microphone_pct.is_none() && !availability.microphone_placeholder { continue; }
                if matches!(index, 8 | 9 | 11) && !enabled[index] { continue; }
                if index == 10 && availability.adaptive.is_none() { continue; }
                let height = if index < 3 { panel_paint::SLIDER_ROW_HEIGHT_CSS }
                    else if matches!(index, 8 | 9 | 11) { panel_paint::QUICK_BT_NAV_ROW_HEIGHT_CSS }
                    else { panel_paint::TOGGLE_ROW_HEIGHT_CSS };
                let rect = Rect::from_min_max(
                    egui::pos2(pane.left(), y),
                    egui::pos2(pane.right(), y + height * s),
                );
                rows[index] = Some(QuickRow { id: row_id(QUICK_ROWS[index]), rect, enabled: enabled[index] });
                y = rect.bottom();
                if index == 5 && expanded_bluetooth {
                    for device in availability.bt_devices {
                        let rect = Rect::from_min_size(egui::pos2(pane.left(), y),
                            egui::vec2(pane.width(), panel_paint::QUICK_BT_NAV_ROW_HEIGHT_CSS * s));
                        bt_devices.push(QuickRow { id: device.id, rect, enabled: true });
                        y = rect.bottom();
                    }
                }
                if let Some(note) = match index {
                    3 => radio_notes[0].take(),
                    4 => radio_notes[1].take(),
                    _ => None,
                } {
                    y += 3.0 * s;
                    place_quick_reason(&mut notes, &mut y, span, s, note);
                }
            }
            // Keep the one compact seam required for the two native Bluetooth
            // actions and the ordinary-size footer. Do not compact all three
            // inter-group gaps: the later headings drift by another 12 CSS
            // each time. Surface layout, scrolling and focus share these rects.
            let gap = if expanded_bluetooth && section == 0 {
                panel_paint::QUICK_EXPANDED_SECTION_GAP_CSS
            } else { panel_paint::SECTION_GAP_CSS };
            let next_section = y + gap * s;
            if !group.is_empty() {
                // A short reason may fit in the group gap. At high zoom or
                // with a narrow pane always reserve its full measured height,
                // without clipping it or overlapping the next header.
                y += 3.0 * s;
                for galley in group {
                    place_quick_reason(&mut notes, &mut y, span, s, galley);
                }
            }
            if section != 3 {
                y = y.max(next_section);
            }
        }
        let ssh_help = [availability.airplane_disabled, availability.wifi_disabled]
            .map(|reason| reason.is_some_and(is_ssh_guard_reason));
        Self { headers, rows, bt_devices, notes, ssh_help, end: y }
    }

    fn neighbor(&self, from: Id, dir: Dir, clip: Rect) -> Option<QuickRow> {
        let can_reveal = |row: QuickRow| row.enabled && row.rect.is_positive() && row.rect.is_finite()
            && row.rect.height() <= clip.height()
            && row.rect.left() >= clip.left() && row.rect.right() <= clip.right();
        // The host registers this real first extension card even while
        // scrolling. Returning from it must resolve the stock neighbour
        // before the visible-list fallback, which omits a clipped Auto row.
        let mut ordered = Vec::with_capacity(QUICK_ROW_ORDER.len() + self.bt_devices.len());
        for index in QUICK_ROW_ORDER {
            ordered.push(self.rows[index].map(|row| {
            if matches!(index, 3 | 4) && self.ssh_help[index - 3] {
                // A distinct read-only focus target. Never re-enable the switch.
                QuickRow { id: radio_ssh_help_id(row.id), enabled: true, ..row }
            } else {
                row
            }
            }));
            if index == 5 { ordered.extend(self.bt_devices.iter().copied().map(Some)); }
        }
        if dir == Dir::Up && from == row_id("system-output") {
            return ordered.iter().rev().flatten().copied().find(|r| can_reveal(*r));
        }
        let index = ordered.iter().position(|r| r.is_some_and(|r| r.id == from && r.enabled))?;
        match dir {
            Dir::Up => ordered[..index].iter().rev().flatten().copied().find(|r| can_reveal(*r)),
            Dir::Down => ordered[index + 1..].iter().flatten().copied().find(|r| can_reveal(*r)),
            _ => None,
        }
    }

    fn enabled_mask(&self) -> u16 {
        let help = (u16::from(self.ssh_help[0]) << 12) | (u16::from(self.ssh_help[1]) << 13);
        self.rows.iter().enumerate().fold(help, |mask, (i, row)|
            mask | if row.is_some_and(|r| r.enabled) { 1 << i } else { 0 })
    }
}

/// A one-shot, viewport-local geometry offer, never a focus or write grant.
/// The outer Quick Settings scroller owns movement and converts no coordinates
/// on consume: the returned rect is already relative to the scroll origin.
#[derive(Clone, Copy)]
struct RowRevealPass {
    pass: u64,
    scroll_pos: f32,
    manual: bool,
    offer: Option<(Id, Rect)>,
    settled: bool,
}

fn row_reveal_key(ctx: &egui::Context, kind: &'static str) -> Id {
    Id::new(("w21-quick-settings-row-reveal", ctx.viewport_id(), kind))
}

pub(crate) fn begin_row_reveal_pass(ctx: &egui::Context, scroll_pos: f32, manual: bool) {
    let key = row_reveal_key(ctx, "pass");
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(key, RowRevealPass {
        pass, scroll_pos, manual, offer: None, settled: false,
    }));
}

fn current_row_reveal_pass(ctx: &egui::Context) -> Option<RowRevealPass> {
    // The helper's viewport_id() acquires the Context lock. Compute scope
    // and pass before the data read, just as begin_row_reveal_pass does.
    let key = row_reveal_key(ctx, "pass");
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<RowRevealPass>(key)).filter(|value| value.pass == pass)
}

pub(crate) fn current_navigation_scroll(ctx: &egui::Context) -> Option<f32> {
    current_row_reveal_pass(ctx).filter(|p| p.scroll_pos.is_finite() && p.scroll_pos >= 0.0)
        .map(|p| p.scroll_pos)
}

/// Keep the stock first page intact. The real Aurora audio device controls
/// continue in the same scroll body below its first viewport, not as a
/// partially visible ninth stock row. Use the unscrolled fold so the mount
/// never chases the current scroll position or the moving ancestor clip.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn native_audio_continuation(
    span: egui::Rangef, viewport: Rect, stock_end: f32, scroll_px: f32, s: f32,
) -> Option<(Rect, f32)> {
    if !viewport.is_positive() || !viewport.is_finite() || !stock_end.is_finite()
        || !scroll_px.is_finite() || scroll_px < 0.0 || !s.is_finite() || s <= 0.0
        || !span.min.is_finite() || !span.max.is_finite() || span.span() <= 0.0
    {
        return None;
    }
    let top = (stock_end + panel_paint::SECTION_GAP_CSS * s)
        .max(viewport.bottom() - scroll_px);
    let header = Rect::from_min_max(
        egui::pos2(span.min, top),
        egui::pos2(span.max, top + panel_paint::SECTION_HEADER_HEIGHT_CSS * s),
    );
    let next = header.bottom() + panel_paint::SECTION_HEADER_GAP_CSS * s;
    (header.is_finite() && next.is_finite()).then_some((header, next))
}

pub(crate) fn take_row_reveal(ctx: &egui::Context) -> Option<(Id, Rect)> {
    let key = row_reveal_key(ctx, "pass");
    let pass = ctx.cumulative_pass_nr();
    if ctx.will_discard() { return None; }
    ctx.data_mut(|d| {
        let mut current = d.get_temp::<RowRevealPass>(key).filter(|p| p.pass == pass)?;
        let offer = current.offer.take();
        d.insert_temp(key, current);
        offer
    })
}

pub(crate) fn row_reveal_focus_committed(ctx: &egui::Context) -> bool {
    let key = row_reveal_key(ctx, "pass");
    let pass = ctx.cumulative_pass_nr();
    !ctx.will_discard() && ctx.data(|d| d.get_temp::<RowRevealPass>(key))
        .is_some_and(|p| p.pass == pass && p.settled)
}

#[derive(Clone, Copy, PartialEq)]
struct RevealScope {
    owner: QuickSettingsDragScope,
    tab: Id,
    body: Id,
    pane: Rect,
    clip: Rect,
    scale_bits: u32,
    available: u16,
}

#[derive(Clone, Copy)]
struct PendingRowReveal {
    scope: RevealScope,
    from: Id,
    target: Id,
    // None is a same-row Bluetooth reflow, not a directional command.
    dir: Option<Dir>,
    frame: u64,
    expires: f64,
}

impl PendingRowReveal {
    fn live(self, frame: u64, now: f64) -> bool {
        (self.frame == frame || self.frame.checked_add(1) == Some(frame)) && now < self.expires
    }
}

/// The rail begins before the body: suppress same-batch A and horizontal
/// stepping while the one neighbor is moving into view. The body alone can
/// grant focus after checking today's scope, real order, and full paint rect.
pub(super) fn observe_reveal_rail(ui: &Ui, tab: Id, active: bool) -> bool {
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    let frame = ctx.cumulative_frame_nr();
    let now = ui.input(|i| i.time);
    let pass_key = row_reveal_key(ctx, "rail");
    let pending_key = row_reveal_key(ctx, "pending");
    ctx.data_mut(|d| {
        d.insert_temp(pass_key, (pass, tab, active));
        let current = d.get_temp::<PendingRowReveal>(pending_key)
            .is_some_and(|r| active && r.scope.tab == tab && r.live(frame, now));
        if !current { d.remove::<PendingRowReveal>(pending_key); }
        current
    })
}

#[derive(Clone, Copy, PartialEq)]
struct BluetoothLayoutWitness {
    scope: RevealScope,
    expanded: bool,
    readback: bool,
}

struct FocusReveal {
    from: Id,
    target: Id,
    ready: bool,
    delayed: bool,
    bluetooth_reflow: bool,
}

#[allow(clippy::too_many_arguments)]
fn prepare_row_reveal(
    ui: &Ui, focus: &mut Focus, layout: &QuickRowsLayout, owner: Option<QuickSettingsDragScope>,
    place: Place, pane: Rect, viewport: Rect, clip: Rect, scale: f32, bt_readback: Option<bool>,
) -> Option<FocusReveal> {
    let ctx = ui.ctx();
    let viewport_pass = ctx.cumulative_pass_nr();
    let frame = ctx.cumulative_frame_nr();
    let pass_key = row_reveal_key(ctx, "pass");
    let rail_key = row_reveal_key(ctx, "rail");
    let pending_key = row_reveal_key(ctx, "pending");
    let (paint, rail, pending) = ctx.data_mut(|d| {
        let pending = d.get_temp::<PendingRowReveal>(pending_key);
        d.remove::<PendingRowReveal>(pending_key);
        (d.get_temp::<RowRevealPass>(pass_key), d.get_temp::<(u64, Id, bool)>(rail_key), pending)
    });
    let mut paint = paint.filter(|p| p.pass == viewport_pass && p.scroll_pos.is_finite())?;
    let (_, tab, _) = rail.filter(|(pass, _, active)| *pass == viewport_pass && *active)?;
    let scope = RevealScope {
        owner: owner?, tab, body: ui.id(), pane, clip, scale_bits: scale.to_bits(),
        available: layout.enabled_mask(),
    };
    let (now, pointer_took_over) = ui.input(|i| {
        let p = &i.pointer;
        let moved = p.delta().length_sq() > 1.0 && p.interact_pos().is_some_and(|pos| clip.contains(pos));
        let contact = (p.any_down() || p.any_pressed() || p.any_released())
            && [p.press_origin(), p.interact_pos()].into_iter().flatten().any(|pos| clip.contains(pos));
        (i.time, moved || contact)
    });
    let dir = focus.last_dir;
    let bt_id = row_id("system-bluetooth");
    let bt = layout.rows[5].filter(|row| row.enabled && row.rect.is_positive() && row.rect.is_finite());
    let bt_expanded = layout.rows[8].is_some_and(|row| row.enabled)
        && layout.rows[9].is_some_and(|row| row.enabled);
    // The two real expanded navigation rows are the only allowed availability
    // difference. All account/visit/geometry/other-row identity stays exact.
    let mut bt_scope = scope;
    bt_scope.available &= !((1 << 8) | (1 << 9));
    let bt_observation = (place == Place::Page && !paint.manual && !ctx.will_discard()
        && super::super::super::handoff::focused(ctx)
        && focus.current == Some(bt_id) && bt.is_some_and(|row| clip.contains_rect(row.rect)))
        .then_some(bt_readback).flatten().map(|readback| BluetoothLayoutWitness { scope: bt_scope, expanded: bt_expanded, readback });
    let bt_key = row_reveal_key(ctx, "bt-layout");
    let prior_bt = observe_target(ctx, bt_key, frame, bt_observation).flatten();
    // Focus has already given a fresh directional command precedence over
    // the pointer. Retire a pending reveal for touch/mouse takeover only
    // when no new direction owns this frame. Manual scroll still wins.
    if place != Place::Page || !clip.is_positive() || !clip.is_finite()
        || paint.manual || (dir.is_none() && pointer_took_over) || ctx.will_discard()
    {
        return None;
    }
    if matches!(dir, Some(Dir::Left | Dir::Right)) { return None; }
    let previous = pending.filter(|p| p.scope == scope && p.live(frame, now));
    if pending.is_some() && previous.is_none() { return None; }

    let retained_bt = previous.filter(|p| dir.is_none() && p.dir.is_none() && p.from == bt_id && p.target == bt_id);
    if let Some(row) = bt.filter(|row| focus.current == Some(bt_id)
        && row.rect.height() <= clip.height() && row.rect.left() >= clip.left() && row.rect.right() <= clip.right())
        && super::super::super::handoff::focused(ctx)
    {
        // Managed navigation availability can change independently of the
        // confirmed radio bit. Follow the actual expansion, not just On/Off.
        let shifted = previous.is_none() && dir.is_none() && !clip.contains_rect(row.rect)
            && prior_bt.is_some_and(|old| old.scope == bt_scope && old.expanded != bt_expanded
                && bt_readback.is_some_and(|readback| readback || old.readback));
        if shifted || retained_bt.is_some() {
            let ready = clip.contains_rect(row.rect);
            if !ready {
                let rect = row.rect.translate(egui::vec2(0.0, paint.scroll_pos - viewport.top()));
                if !rect.is_finite() || rect.top() < 0.0 { return None; }
                paint.offer = Some((bt_id, rect));
                ctx.data_mut(|d| {
                    d.insert_temp(pass_key, paint);
                    d.insert_temp(pending_key, PendingRowReveal {
                        scope, from: bt_id, target: bt_id, dir: None, frame,
                        expires: retained_bt.map_or(now + 1.5, |p| p.expires),
                    });
                });
            }
            return Some(FocusReveal { from: bt_id, target: bt_id, ready,
                delayed: retained_bt.is_some(), bluetooth_reflow: true });
        }
    }
    // An expired/replaced same-row reveal cannot turn into a direction.
    if dir.is_none() && previous.is_some_and(|p| p.dir.is_none()) { return None; }
    let (from, direction) = if let Some(previous) = previous {
        (previous.from, dir.or(previous.dir)?)
    } else {
        let (from, Place::Page) = focus.direction_source()? else { return None; };
        (from, dir?)
    };
    let target = layout.neighbor(from, direction, clip)?;
    // A delayed reveal cannot land on a replacement at the same list position.
    if dir.is_none() && previous.is_some_and(|p| p.target != target.id) { return None; }
    let same_move = previous.filter(|p| p.dir == Some(direction) && p.target == target.id);
    let ready = clip.contains_rect(target.rect);
    if !ready {
        // Translate only vertical terms: the scroller reads content-space y.
        let rect = target.rect.translate(egui::vec2(0.0, paint.scroll_pos - viewport.top()));
        if !rect.is_finite() || rect.top() < 0.0 { return None; }
        paint.offer = Some((target.id, rect));
        ctx.data_mut(|d| {
            d.insert_temp(pass_key, paint);
            d.insert_temp(pending_key, PendingRowReveal {
                scope, from, target: target.id, dir: Some(direction), frame,
                expires: same_move.map_or(now + 1.5, |p| p.expires),
            });
        });
    }
    Some(FocusReveal { from, target: target.id, ready, delayed: same_move.is_some(), bluetooth_reflow: false })
}

/// Render the canonical 4-section SteamOS Quick Settings controls using the single
/// shared [`panel_paint`] geometry (`1.42×` calibrated scale, `42.5 CSS px` toggles,
/// `44 CSS px` sliders, whole-row bottom-clip guard). Returns `(next_y, intent)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_quick_settings_sections(
    ui: &Ui,
    focus: &mut Focus,
    step_item: Option<Id>,
    step_delta: i32,
    content_pane: Rect,
    viewport: Rect,
    start_y: f32,
    scale: f32,
    active: bool,
    allow_partial_bottom: bool,
    place: Place,
    model: &QuickSettingsSectionsModel,
) -> (f32, Option<QuickSettingsSectionIntent>) {
    draw_quick_settings_sections_with_availability(
        ui, focus, step_item, step_delta, content_pane, viewport, start_y, scale,
        active, allow_partial_bottom, place, model, QuickSettingsAvailability::default(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_quick_settings_sections_with_availability(
    ui: &Ui,
    focus: &mut Focus,
    step_item: Option<Id>,
    step_delta: i32,
    content_pane: Rect,
    viewport: Rect,
    start_y: f32,
    scale: f32,
    active: bool,
    allow_partial_bottom: bool,
    place: Place,
    model: &QuickSettingsSectionsModel,
    availability: QuickSettingsAvailability<'_>,
) -> (f32, Option<QuickSettingsSectionIntent>) {
    #[cfg(test)]
    let drag = QuickSettingsDragTargets {
        scope: Some(QuickSettingsDragScope {
            account: 1, login: 1, launch_epoch: 1, game: None, launch_revision: 0,
            drawer: 1, visit: 1, page_visit: 1, configure: Some(1),
            viewport: ui.ctx().viewport_id(), pixels_per_point: ui.ctx().pixels_per_point().to_bits(),
            bounds: viewport,
        }),
        brightness: Some(1), volume: Some(2), microphone: Some(3),
    };
    #[cfg(not(test))]
    let drag = QuickSettingsDragTargets::default();
    draw_scoped_quick_settings_sections(
        ui, focus, step_item, step_delta, content_pane, viewport, start_y,
        scale, active, allow_partial_bottom, place, model, availability, drag,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_scoped_quick_settings_sections(
    ui: &Ui, focus: &mut Focus, step_item: Option<Id>, step_delta: i32,
    content_pane: Rect, viewport: Rect, start_y: f32, scale: f32,
    active: bool, allow_partial_bottom: bool, place: Place,
    model: &QuickSettingsSectionsModel, availability: QuickSettingsAvailability<'_>,
    drag: QuickSettingsDragTargets,
) -> (f32, Option<QuickSettingsSectionIntent>) {
    use QuickSettingsSectionIntent as Intent;
    let s = panel_paint::sanitize_scale(scale);
    let span = panel_paint::qam_content_span(content_pane, s);
    let active = active && ui.is_enabled() && ui.is_visible();
    let input_current = quick_surface_current(ui, active);
    let clip = if active {
        viewport.intersect(ui.clip_rect())
    } else {
        Rect::NOTHING
    };
    let ui_clip = ui.clip_rect();
    let level_reasons = quick_level_reasons(model, availability);
    let layout = QuickRowsLayout::measured(
        ui.painter(), content_pane, span, start_y, s, model, availability, level_reasons,
    );
    let drag_scope = drag.scope.filter(|_| active && !ui.ctx().will_discard());
    let manual_scroll = current_row_reveal_pass(ui.ctx()).is_some_and(|pass| pass.manual);
    let nav = prepare_row_reveal(ui, focus, &layout, drag_scope, place, content_pane, viewport, clip, s, model.bluetooth_enabled);
    if let Some(nav) = &nav {
        // Discard the rail's tentative jump to the next already-visible item.
        // An offscreen target does not enter the hit list or receive focus.
        focus.current = (!nav.ready).then_some(nav.from);
        focus.by_pointer = false;
        focus.moved = false;
        let _ = focus.take_press();
    }
    let landing = nav.as_ref().filter(|nav| nav.ready).map(|nav| nav.target);
    let step_delta = if nav.is_some() || manual_scroll { 0 } else { step_delta };
    let mut intent = None;

    let section = |index: usize, title: &str| {
        let r = layout.headers[index];
        if let Some(vis) = rail::visible_whole_row(r, viewport, ui_clip, allow_partial_bottom) {
            panel_paint::paint_qam_section_header(&ui.painter().with_clip_rect(vis), r, title, s);
        }
    };

    // Keep a primary gesture bound to the one real rail where it began.
    // Remember the frame as well so hiding/reopening the page while held
    // cannot resume an old gesture.
    let drag_key = ui.id().with("qam-quick-level-pointer");
    let pending_focus_key = ui.id().with("qam-quick-backlight-pending-focus");
    let frame = ui.ctx().cumulative_frame_nr();
    let (pointer_pressed, pointer_released, pointer_down, pointer_origin, pointer_pos, new_or_canceled_touch) = ui.input(|i| {
        (
            i.pointer.button_pressed(egui::PointerButton::Primary),
            i.pointer.button_released(egui::PointerButton::Primary),
            i.pointer.primary_down(),
            i.pointer.press_origin(),
            i.pointer.interact_pos(),
            i.events.iter().any(|event| matches!(event, egui::Event::Touch {
                phase: egui::TouchPhase::Start | egui::TouchPhase::Cancel, ..
            })),
        )
    });
    let backlight_focus = ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<BacklightPendingFocus>(pending_focus_key);
        data.remove::<BacklightPendingFocus>(pending_focus_key);
        previous.filter(|hold| {
            Some(hold.scope) == drag_scope && hold.frame.checked_add(1) == Some(frame)
                && !pointer_pressed && !new_or_canceled_touch
        })
    });
    let keep_backlight_focus = super::super::super::handoff::focused(ui.ctx());
    let mut backlight_focus_next = None;
    let mut may_continue = ui.ctx().data_mut(|data| {
        let previous = data.get_temp::<QamLevelDrag>(drag_key);
        data.remove::<QamLevelDrag>(drag_key);
        previous.filter(|ticket| {
            Some(ticket.scope) == drag_scope && (pointer_down || pointer_released) && !pointer_pressed && !manual_scroll
                && ticket.frame.checked_add(1) == Some(frame)
        })
    });
    let mut drag_owner = None;
    let mut audio_navigation = None;

    let mut draw_slider = |index: usize,
                       focus: &mut Focus,
                       icon: QamRowIcon,
                       pct: Option<u8>,
                       min_pct: u8,
                       writable: bool,
                       endpoint: Option<u64>|
     -> Option<QuickLevelChange> {
        let QuickRow { id, rect, enabled } = layout.rows[index]?;
        let key = QUICK_ROWS[index];
        // Partial paint is still permitted during scrolling; it is never an
        // input surface. This is the same real rect used to choose a neighbor.
        let visible = rail::visible_whole_row(rect, viewport, ui_clip, allow_partial_bottom)?;
        let whole = active && visible.contains_rect(rect) && clip.contains_rect(rect);
        let interactive = whole && enabled && pct.is_some();
        let direction = AudioDirection::from_slider(index);
        let real_geometry = panel_paint::qam_slider_geometry(rect, span, icon, s);
        let nav_target = direction.zip(drag_scope).filter(|_| whole
            && availability.audio_navigation_available && !manual_scroll && nav.is_none()
            && input_current)
            .map(|(direction, scope)| AudioNavigationTarget { direction, scope, row: rect,
                icon: real_geometry.icon_rect(rect, span).filter(|r| visible.contains_rect(*r) && clip.contains_rect(*r)), endpoint });
        let nav_key = ui.id().with("audio-direction-nav").with(id);
        let prior_nav = observe_target(ui.ctx(), nav_key, frame, nav_target);
        let muted = match key {
            "volume" => Some(model.volume_muted),
            "microphone" => availability.microphone_muted,
            _ => None,
        };
        let writable = writable && input_current && real_geometry.is_adjustable();
        let pending_focus = backlight_focus.filter(|hold| {
            key == "brightness" && whole && keep_backlight_focus && pct.is_none()
                && availability.brightness_pending && nav.is_none() && !manual_scroll
                && ui.opacity() >= 0.99 && Some(hold.endpoint) == endpoint
                && focus.current == Some(id)
        });
        if (interactive || nav_target.is_some()) && landing == Some(id) { focus.redirect_direction(id); }
        // Known read-only levels retain their reading location, not step/write.
        // Unknown levels register neither focus nor a fabricated value.
        if interactive && writable {
            focus.mark_steppable(id);
        }
        let measured = pct.map(|pct| pct.min(100));
        let frac = measured.map_or(f32::NAN, |p| f32::from(p) / 100.0);
        let border_clip = panel_paint::row_border_paint_clip(visible, viewport, ui_clip, s);
        let painter = ui.painter().with_clip_rect(border_clip);
        let motion = interactive.then_some(primitives::SpSliderFocus { id, animate: writable });
        let was_focused = focus.current == Some(id);
        let registered_scale = primitives::slider_handle_scale(&painter, rect, was_focused, motion);
        // Keep the row for painting/reveal, but the rail is the input surface.
        // The moving thumb can extend past the stock rectangular track hit band.
        let control = real_geometry.pointer_bounds(frac, registered_scale).intersect(rect);
        let hit = if interactive {
            if control.is_positive() {
                Some(focus.item(ui, id, control, visible.intersect(clip), place))
            } else {
                Some(focus.item(ui, id, rect, Rect::NOTHING, place))
            }
        } else if nav_target.is_some() {
            // An unknown gain remains unknown; this real direction may open
            // Settings but accepts no gain pointer or step.
            Some(focus.item(ui, id, rect, Rect::NOTHING, place))
        } else if let Some(hold) = pending_focus {
            // Preserve the reading location only: no value, pointer response
            // or steppable rail until the backend publishes a new sample.
            backlight_focus_next = Some(BacklightPendingFocus { frame, ..hold });
            Some(focus.item(ui, id, rect, Rect::NOTHING, place))
        } else {
            None
        };
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused {
            focus.hide_ring();
        }
        let knob_scale = if focused == was_focused { registered_scale } else {
            primitives::slider_handle_scale(&painter, rect, focused, motion)
        };
        let geometry = panel_paint::paint_qam_slider_row_at_scale(
            &painter,
            rect,
            span,
            icon,
            frac,
            focused,
            true,
            s,
            knob_scale,
        );
        let step_target = if interactive && writable {
            drag_scope.zip(endpoint).map(|(scope, endpoint)| LevelStepTarget {
                scope, endpoint, geometry, muted,
            })
        } else {
            None
        };
        let (prior_step, step_matches, fresh_key) =
            observe_level_step(ui, id, frame, step_target, drag_scope.is_some());
        let stable_nav = nav_target.is_some() && prior_nav == Some(nav_target);
        let old_icon_press = take_quick_toggle_press(ui.ctx(), nav_key.with("icon-press"));
        // A touch on the actual painted icon is a navigation contact. The
        // gain rail is separately registered, and never participates here.
        if let Some(target) = nav_target && let Some(icon_rect) = target.icon {
            let response = ui.interact(icon_rect, nav_key.with("icon"), egui::Sense::click());
            let help = if target.scope.game.is_some() || target.scope.configure.is_some() {
                format!("{} · {}",t!("Audio"),target.direction.gain_label())
            } else {
                format!("{} > {} · {}", t!("Settings"), t!("Audio"), target.direction.gain_label())
            };
            let _ = response.clone().on_hover_text(help);
            let old = old_icon_press.filter(|p| stable_nav && p.scope == Some(target.scope)
                && p.rect == icon_rect && p.readback
                && (p.frame == frame || p.frame.checked_add(1) == Some(frame)));
            let contains = |pos| icon_rect.contains(pos) && !geometry.contains_drag(pos);
            let (contact, released) = ui.input(|i| {
                let events = &i.raw.events;
                if !stable_nav || (pointer_pressed && pointer_released)
                    || events.iter().any(|event| match event {
                        egui::Event::WindowFocused(false) => true,
                        egui::Event::PointerMoved(pos) |
                        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, .. } |
                        egui::Event::Touch { phase: egui::TouchPhase::Move | egui::TouchPhase::End, pos, .. } => !contains(*pos),
                        _ => false,
                    }) { return (None, false); }
                let contact = if pointer_pressed {
                    drag_contact(events, None, true, contains)
                } else if pointer_released {
                    old.map(|p| p.contact)
                } else {
                    drag_contact(events, old.map(|p| p.contact), false, contains)
                };
                let released = pointer_released && contact.is_some_and(|c| toggle_release_matches(events, c, icon_rect));
                (contact, released)
            });
            if stable_nav && pointer_down && pointer_pos.is_some_and(contains)
                && let Some(contact) = contact
                && (old.is_some() && !pointer_pressed || response.is_pointer_button_down_on())
            {
                ui.ctx().data_mut(|data| data.insert_temp(nav_key.with("icon-press"), QuickTogglePress {
                    scope: Some(target.scope), rect: icon_rect, readback: true, night: None, adaptive: None, night_focus: None, contact, frame,
                }));
            }
            if stable_nav && !pointer_pressed && !pointer_down && released
                && response.clicked_by(egui::PointerButton::Primary) && step_delta == 0
            {
                focus.take_press();
                focus.current = Some(id);
                focus.by_pointer = false;
                audio_navigation = Some(target.direction);
                return None;
            }
        }
        if let Some(direction) = audio_navigation_confirm(
            nav_target, prior_nav, was_focused, focus.current == Some(id),
            hit.as_ref().is_some_and(|h| h.activated),
            pointer_pressed || pointer_down || pointer_released, step_delta,
        ) {
            audio_navigation = Some(direction);
            return None;
        }
        if !interactive { return None; }
        let pct = measured?;
        // Publish only after the real rail was drawn; a partially painted
        // row, muted/value mismatch, or unknown identity cannot replace HUD.
        if whole && focused && matches!(key, "brightness" | "volume")
            && let (Some(scope), Some(endpoint)) = (drag_scope, endpoint)
        {
            let ctx = ui.ctx();
            let id = painted_level_key(ctx, key);
            let proof = PaintedLevelRow {
                scope, pass: ctx.cumulative_pass_nr(), frame, endpoint,
                percent: pct, muted: key == "volume" && model.volume_muted,
                row: rect, clip: visible.intersect(clip).intersect(border_clip),
            };
            ctx.data_mut(|d| d.insert_temp(id, proof));
        }
        let contains = |pos| rect.contains(pos) && geometry.contains(pos, frac, knob_scale);
        let inside = ui.rect_contains_pointer(control) && pointer_pos.is_some_and(contains);
        let response = hit.as_ref().and_then(|h| h.response.as_ref());
        let prior = may_continue.take_if(|p| p.row == id).filter(|ticket| {
            Some(ticket.endpoint) == endpoint && ticket.geometry == geometry
                && ticket.muted == muted && writable && response.is_some()
                && focus.current == Some(id)
        });
        let percent_at = |pos: egui::Pos2| ((geometry.fraction_at(pos.x) * 100.0).round() as u8).clamp(min_pct, 100);
        let tail = prior.filter(|_| index < 2 && pointer_released && !pointer_down)
            .filter(|p| pct == p.observed || pct == percent_at(p.position))
            .and_then(|p| ui.input(|i| ended_level_motion(&i.raw.events, p.contact, p.position,
                |at| geometry.contains_drag(at))).filter(|at| percent_at(*at) != percent_at(p.position)));
        // A terminal sample is one-shot. Never grant an ordinary drag lease
        // on an up frame, including for the microphone (which has no tail).
        let prior = prior.filter(|_| pointer_down);
        let contact = ui.input(|i| drag_contact(&i.events, prior.map(|p| p.contact), pointer_pressed, contains));
        let began = inside && writable && pointer_pressed && !manual_scroll
            && step_target.is_some() && prior_step == Some(step_target)
            && pointer_origin.is_none_or(contains)
            && response.is_some_and(|r| r.is_pointer_button_down_on() || (!pointer_down && r.clicked_by(egui::PointerButton::Primary)));
        let mut pointer_changed = false;
        let dragging = if let (Some(scope), Some(endpoint), Some(contact), Some(pos)) =
            (drag_scope, endpoint, contact, pointer_pos)
        {
            // A held contact that started on the real rail can overshoot an
            // endpoint within its current row's adjustment lane; clamp using
            // the very same travel geometry. Crossing into the icon, another
            // row, the navigation rail, or outside the pane retires the hold,
            // not merely suspends it until the pointer happens to come back.
            let stayed_in_lane = ui.input(|i| i.events.iter().all(|event| match (contact, event) {
                (QamContact::Mouse, egui::Event::PointerMoved(pos)) => geometry.contains_drag(*pos),
                (QamContact::Touch(device, touch), egui::Event::Touch {
                    device_id, id, phase: egui::TouchPhase::Move, pos, ..
                }) if *device_id == device && *id == touch => geometry.contains_drag(*pos),
                _ => true,
            }));
            let admitted = prior.filter(|p| p.contact == contact && stayed_in_lane
                && geometry.contains_drag(pos));
            if began || admitted.is_some() {
                pointer_changed = began || admitted.is_some_and(|p|
                    ui.input(|i| new_level_motion(&i.events, contact, p.position, pos)));
                if pointer_down {
                    drag_owner = Some(QamLevelDrag {
                        row: id, endpoint, scope, geometry, contact, position: pos, observed: pct, muted,
                        request: admitted.and_then(|hold| hold.request), frame,
                    });
                }
                true
            } else { false }
        } else { false };
        if !writable { return None; }
        if let Some(pos) = tail.or_else(|| pointer_pos.filter(|_| dragging)) {
            if tail.is_none() && !pointer_changed { return None; }
            let next = percent_at(pos);
            focus.current = Some(id);
            focus.by_pointer = true;
            if key == "brightness" && next != pct && keep_backlight_focus
                && let (Some(scope), Some(endpoint)) = (drag_scope, endpoint)
            {
                backlight_focus_next = Some(BacklightPendingFocus { scope, endpoint, frame });
            }
            return (next != pct).then_some(QuickLevelChange::Absolute(next));
        }
        // Rail dispatch computes a step from the previous focus. A same-pass
        // pointer handoff, tab switch or press/release can retire that focus
        // before this row actually paints. Never give the old row the step.
        let delta = if step_matches && step_item == Some(id) && focus.current == Some(id)
            && !pointer_down && !pointer_pressed && !pointer_released
        { step_delta } else { 0 };
        let next = admitted_level_step(ui, frame, fresh_key, step_target, pct, min_pct, delta)?;
        if key == "brightness" && keep_backlight_focus
            && let (Some(scope), Some(endpoint)) = (drag_scope, endpoint)
        {
            backlight_focus_next = Some(BacklightPendingFocus { scope, endpoint, frame });
        }
        Some(QuickLevelChange::Step(next))
    };

    let draw_toggle = |index: usize,
                       focus: &mut Focus,
                       icon: QamRowIcon,
                       label: &str,
                       on: Option<bool>,
                       disabled_reason: Option<&str>|
     -> Option<bool> {
        // Stable logical row/surface identity, independent of scroll Y and label.
        let motion_id = ui.id().with(row_id(QUICK_ROWS[index]));
        let night = (index == 6).then_some(availability.night_interaction).flatten();
        let adaptive = (index == 10).then_some(availability.adaptive).flatten()
            .map(|view| (view.token, view.output));
        type ToggleMotionOwner = (u64, Option<QuickSettingsDragScope>, Option<NightInteraction>);
        let motion_lease = motion_id.with("qam-toggle-observed-owner");
        let press_key = motion_id.with("qam-quick-toggle-press");
        let previous = take_quick_toggle_press(ui.ctx(), press_key);
        let Some(QuickRow { id, rect, enabled }) = layout.rows[index] else {
            ui.ctx().data_mut(|data| data.remove::<ToggleMotionOwner>(motion_lease));
            return None;
        };
        let Some(visible) = rail::visible_whole_row(rect, viewport, ui_clip, allow_partial_bottom) else {
            ui.ctx().data_mut(|data| data.remove::<ToggleMotionOwner>(motion_lease));
            return None;
        };
        let reason = toggle_reason(on, disabled_reason);
        let face = panel_paint::qam_toggle_pill(rect, span, s);
        let interactive = active && enabled && reason.is_none() && face.is_positive()
            && (index != 6 || (ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99))
            && visible.contains_rect(rect) && clip.contains_rect(rect);
        if interactive && landing == Some(id) { focus.redirect_direction(id); }
        let revealing_bt = index == 5 && nav.as_ref().is_some_and(|nav| nav.bluetooth_reflow);
        let painted = on.filter(|_| input_current && interactive && !revealing_bt).map(|readback| QuickToggleTarget {
            scope: drag_scope, face, readback, night, adaptive,
        });
        let prior_target = observe_target(ui.ctx(), motion_id.with("qam-quick-toggle-painted"), frame, painted);
        let pointer_live = drag_scope.is_some() && !manual_scroll && painted.is_some() && prior_target == Some(painted);
        let previous = previous.filter(|press| pointer_live
            && (press.frame == frame || press.frame.checked_add(1) == Some(frame))
            && press.scope == drag_scope && press.rect == face && Some(press.readback) == on
            && press.night == night && press.adaptive == adaptive
            && (index != 6 || press.night_focus == focus.current));
        let contains = |pos| face.contains(pos);
        let (contact, release_matches) = ui.input(|i| {
            let contact = if !pointer_live || i.events.iter().any(|event| match event {
                egui::Event::WindowFocused(false) => true,
                egui::Event::Touch { phase: egui::TouchPhase::Move, pos, .. } => !contains(*pos),
                _ => false,
            }) {
                None
            } else if pointer_pressed {
                // Touch End may carry PointerGone after its final button-up
                // in the same batch. Validate the actual End below.
                let events: Vec<_> = i.events.iter().filter(|event|
                    !pointer_released || !matches!(event, egui::Event::PointerGone)
                ).cloned().collect();
                drag_contact(&events, None, true, contains)
            } else if pointer_released {
                previous.map(|press| press.contact)
            } else {
                drag_contact(&i.events, previous.map(|press| press.contact), false, contains)
            };
            let ok = pointer_released
                && contact.is_some_and(|contact| toggle_release_matches(&i.events, contact, face));
            (contact, ok)
        });
        let hit_clip = if revealing_bt || (pointer_released && !release_matches) { Rect::NOTHING }
            else { visible.intersect(clip) };
        let hit = interactive.then(|| focus.item(ui, id, face, hit_clip, place));
        if pointer_down && pointer_pos.is_some_and(contains)
            && let (Some(readback), Some(contact)) = (on, contact)
            && (previous.is_some() && !pointer_pressed
                || hit.as_ref().and_then(|hit| hit.response.as_ref())
                    .is_some_and(|response| response.is_pointer_button_down_on()))
        {
            ui.ctx().data_mut(|data| data.insert_temp(press_key, QuickTogglePress {
                scope: drag_scope, rect: face, readback, night, adaptive,
                night_focus: (index == 6).then_some(focus.current).flatten(), contact, frame,
            }));
        }
        let ssh_help = matches!(index, 3 | 4) && layout.ssh_help[index - 3];
        let help_id = radio_ssh_help_id(id);
        let help_live = ssh_help && active && ui.opacity() >= 0.99 && !manual_scroll && !ui.ctx().will_discard()
            && keep_backlight_focus && visible.contains_rect(rect) && clip.contains_rect(rect);
        if help_live && landing == Some(help_id) { focus.redirect_direction(help_id); }
        let help = help_live.then(|| focus.item(ui, help_id, rect, clip, place));
        if let Some(response) = help.as_ref().and_then(|h| h.response.as_ref()) {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true,
                radio_ssh_help_text(label, on)));
        }
        let help_focused = help.as_ref().is_some_and(|h| h.focused);
        let focused = hit.as_ref().is_some_and(|h| h.focused);
        if focused || help_focused {
            focus.hide_ring();
        }
        let border_clip = panel_paint::row_border_paint_clip(visible, viewport, ui_clip, s);
        let mut painter = ui.painter().with_clip_rect(border_clip);
        if reason.is_some() {
            painter.set_opacity(ui.opacity() * 0.55);
        }
        let title = label;
        // Only a real, visible, input-owning readback can continue motion.
        // Retire the local lease on unknown/covered/disabled/focus-lost rows;
        // the next observed value settles the shared sampler with that value,
        // never a fabricated Off state or stale animation.
        let motion_live = interactive && active && ui.opacity() >= 0.99
            && visible.intersect(clip).is_positive()
            && !paint::is_reduced_motion_ctx(ui.ctx())
            && super::super::super::handoff::focused(ui.ctx());
        let continuing = ui.ctx().data_mut(|data| {
            let last = data.get_temp::<ToggleMotionOwner>(motion_lease);
            if motion_live { data.insert_temp(motion_lease, (frame, drag_scope, night)); }
            else { data.remove::<ToggleMotionOwner>(motion_lease); }
            last.is_some_and(|(last, owner, last_night)|
                owner == drag_scope && last_night == night
                    && frame >= last && frame.saturating_sub(last) <= 1)
        });
        if let Some(on) = on {
            let sample = primitives::toggle_motion_sample(ui.ctx(), motion_id, on, motion_live && continuing);
            panel_paint::paint_qam_toggle_row_sampled(
                &painter, rect, span, icon, title, on, focused, true, s, Some(sample),
            );
        } else {
            // An unobserved managed switch keeps its shape and icon without
            // claiming On or Off. The provider's disabled reason is separate.
            panel_paint::paint_qam_toggle_row_unavailable(
                &painter, rect, span, icon, title, true, s,
            );
        }
        if help_live && help_focused {
            // The gutter beyond the switch belongs to the scrollbar, not the
            // read-only explanation. Keep its focus cue inside the content
            // span; full wording is painted above/below the focused row.
            let ink = rect.intersect(Rect::from_x_y_ranges(span, rect.y_range())).shrink(s);
            if ink.is_positive() {
                ui.painter().with_clip_rect(border_clip).rect_stroke(
                    ink, 2, egui::Stroke::new(s, panel_paint::QamPalette::WHITE), egui::StrokeKind::Inside);
            }
        }
        let pointer_batch = pointer_pressed || pointer_down || pointer_released;
        let night_input_live = index != 6 || (drag_scope.is_some()
            && super::super::super::handoff::focused(ui.ctx())
            && (!pointer_batch || (!pointer_down && pointer_released && release_matches))
            && (night.is_none() || prior_target == Some(painted)));
        let adaptive_input_live = index != 10 || (drag_scope.is_some() && adaptive.is_some()
            && prior_target == Some(painted) && painted.is_some()
            && super::super::super::handoff::focused(ui.ctx())
            && (!pointer_batch || (!pointer_down && pointer_released && release_matches)));
        on.filter(|_| input_current && !revealing_bt && !manual_scroll && night_input_live && adaptive_input_live
            && prior_target.is_none_or(|previous| previous == painted)
            && hit.is_some_and(|h| h.activated)).map(|on| !on)
    };

    // 1. 亮度
    // Keep the stock section headings, even when a capability is unavailable.
    // Readback reasons are measured in the shared scroll body, not ellipsized
    // into the single-line header, and never gain a hit rect.
    section(0, t!("Brightness"));
    if let Some(next) = draw_slider(
        0,
        focus,
        QamRowIcon::BrightnessSun,
        model.brightness_pct,
        5,
        model.can_set_brightness && level_reasons[0].is_none(),
        drag.brightness,
    ) {
        intent = Some(Intent::SetBrightness(next));
    }

    if let Some(view) = availability.adaptive
        && draw_toggle(10, focus, QamRowIcon::BrightnessSun, t!("Enable Adaptive Brightness"),
            view.on, view.disabled.as_deref()).is_some()
        && intent.is_none()
    {
        intent = Some(Intent::ToggleAdaptiveBrightness);
    }

    // 2. 音频 (音量 + 可选麦克风)
    section(1, t!("Audio"));
    let vol_icon = if model.volume_muted {
        QamRowIcon::VolumeMuted
    } else {
        QamRowIcon::VolumeSpeaker
    };
    if let Some(next) = draw_slider(
        1,
        focus,
        vol_icon,
        model.volume_pct,
        0,
        model.can_set_volume,
        drag.volume,
    ) && intent.is_none()
    {
        intent = Some(Intent::SetVolume(next.percent()));
    }
    if let Some(next) = draw_slider(
            2,
            focus,
            microphone_icon(model.microphone_pct.and(availability.microphone_muted)),
            model.microphone_pct,
            0,
            availability.microphone_disabled.is_none(),
            drag.microphone,
        )
        && intent.is_none()
    {
        intent = Some(Intent::SetMicrophone(next.percent()));
    }
    if intent.is_none() && let Some(direction) = audio_navigation {
        intent = Some(Intent::OpenAudioSettings(direction));
    }
    if let Some(ticket) = drag_owner {
        ui.ctx().data_mut(|data| data.insert_temp(drag_key, ticket));
    }
    if let Some(hold) = backlight_focus_next {
        ui.ctx().data_mut(|data| data.insert_temp(pending_focus_key, hold));
    }

    // 3. 其他 (飞行模式 / Wi-Fi / 蓝牙 / 夜间模式)
    section(2, t!("Other"));
    if let Some(next) = draw_toggle(
        3,
        focus,
        QamRowIcon::Airplane,
        t!("Airplane mode"),
        model.airplane_mode,
        availability.airplane_disabled,
    ) && intent.is_none()
    {
        intent = Some(Intent::ToggleAirplaneMode(next));
    }
    if let Some(next) = draw_toggle(
        4,
        focus,
        QamRowIcon::Wifi,
        t!("Wi-Fi"),
        model.wifi_enabled,
        availability.wifi_disabled,
    ) && intent.is_none()
    {
        intent = Some(Intent::ToggleWifi(next));
    }
    if let Some(next) = draw_toggle(
        5,
        focus,
        QamRowIcon::Bluetooth,
        t!("Bluetooth"),
        model.bluetooth_enabled,
        availability.bluetooth_disabled,
    ) && intent.is_none()
    {
        intent = Some(Intent::ToggleBluetooth(next));
    }
    if let Some((row, publication)) = draw_paired_bluetooth_rows(ui, focus, &layout.bt_devices,
        availability.bt_devices, viewport, active, allow_partial_bottom, place, s,
        drag_scope, manual_scroll, landing) && intent.is_none() {
        intent = Some(Intent::BluetoothDevice { row, publication });
    }
    // Paint both siblings even when a prior control owns this frame. Only
    // the first admitted intent can leave the drawer.
    for (index, entry) in [(8, BluetoothSettingsEntry::AddDevice), (9, BluetoothSettingsEntry::Options)] {
        if draw_scoped_action(ui, focus, layout.rows[index], ui.id().with(entry.id()).with("qam-bt-navigation"),
            entry.label(), entry.icon(), viewport, active, allow_partial_bottom, place, s,
            drag_scope, manual_scroll, landing) && intent.is_none() {
            intent = Some(Intent::OpenBluetoothSettings(entry));
        }
    }
    if draw_toggle(
        6,
        focus,
        QamRowIcon::NightMode,
        t!("Night mode"),
        model.night_mode,
        availability.night_mode_disabled,
    )
    .is_some()
        && intent.is_none()
    {
        intent = Some(Intent::ToggleNightMode);
    }

    if let Some(token) = availability.pad_order_token.filter(|_| drag_scope.is_some_and(|scope|
        scope.game.is_some_and(|game|game!=0) && scope.configure.is_some()
            && scope.login!=0 && scope.launch_epoch!=0 && scope.launch_revision!=0))
        && draw_scoped_action(ui, focus, layout.rows[11], ui.id().with(("qam-pad-order", token)),
            t!("Reorder controllers"), icons::CONTROLLER, viewport, active, allow_partial_bottom,
            place, s, drag_scope, manual_scroll, landing) && intent.is_none() {
        intent = Some(Intent::OpenInGamePadOrder(token));
    }

    // 4. 内置屏幕 显示缩放 (自动缩放 UI)
    section(3, display_scaling_heading());
    if draw_toggle(
        7,
        focus,
        QamRowIcon::None,
        t!("Automatically scale UI"),
        model.auto_scale_ui,
        availability.auto_scale_disabled,
    )
    .is_some()
        && intent.is_none()
    {
        intent = Some(Intent::ToggleAutoScaleUi);
    }

    // Reasons are measured independently of controls, including shared
    // safety reasons and unavailable readback. Paint through the
    // same scroll/ancestor clip; a long note can be scrolled, never ellipsized.
    for (rect, galley) in &layout.notes {
        let visible = rect.intersect(viewport).intersect(ui_clip);
        if visible.is_positive() {
            ui.painter().with_clip_rect(visible).galley(
                rect.min, galley.clone(), panel_paint::QamPalette::FIELD_SUBTEXT_INK);
        }
    }

    if active && ui.opacity() >= 0.99 && !manual_scroll && !ui.ctx().will_discard() && keep_backlight_focus {
        for (slot, label) in [t!("Airplane mode"), t!("Wi-Fi")].into_iter().enumerate() {
            if layout.ssh_help[slot]
                && let Some(row) = layout.rows[slot + 3]
                && focus.current == Some(radio_ssh_help_id(row.id))
                && clip.contains_rect(row.rect)
            {
                let on = [model.airplane_mode, model.wifi_enabled][slot];
                paint_radio_ssh_help(ui.painter(), row.rect, clip, span, s, &radio_ssh_help_text(label, on));
                break;
            }
        }
    }

    if let Some(nav) = nav.filter(|nav| nav.ready && nav.delayed)
        && focus.current == Some(nav.target) && focus.exists(nav.target)
    {
        let ctx = ui.ctx();
        let key = row_reveal_key(ctx, "pass");
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| {
            if let Some(mut current) = d.get_temp::<RowRevealPass>(key).filter(|p| p.pass == pass) {
                current.settled = true;
                d.insert_temp(key, current);
            }
        });
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(pass) = current_row_reveal_pass(ui.ctx())
        && let Some((header, next)) = native_audio_continuation(
            span, viewport, layout.end, pass.scroll_pos, s,
        )
    {
        if let Some(visible) = rail::visible_whole_row(header, viewport, ui_clip, false) {
            panel_paint::paint_qam_section_header(
                &ui.painter().with_clip_rect(visible), header, t!("Audio device"), s,
            );
        }
        // The host immediately appends its existing endpoint-bound cards.
        // No reparenting, new selector, hidden action or cached readback.
        return (next, intent);
    }

    (layout.end, intent)
}

/// Only the descriptive part can ellipsize. The entire number must be
/// drawable in the same fully visible QAM row before it can route input.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) struct OutputRouteLabelLine {
    center: egui::Pos2,
    width: f32,
    font: egui::FontId,
    badge_font: egui::FontId,
    gap: f32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl OutputRouteLabelLine {
    pub(in crate::bigpicture) fn new(row: Rect, scale: f32) -> Option<Self> {
        if !row.is_positive() || !row.is_finite() || !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let width = row.width() - 20.0 * scale;
        let size = (16.0 * scale).min(row.height() * 0.26);
        let y = row.bottom() - (26.0 * scale).min(row.height() * 0.33);
        (width >= 1.0 && size >= 1.0).then(|| Self {
            center: egui::pos2(row.center().x, y),
            width,
            font: w::font(size),
            badge_font: egui::FontId::monospace(size),
            gap: 6.0 * scale,
        })
    }

    pub(in crate::bigpicture) fn badge_fits(&self, painter: &egui::Painter, ordinal: usize) -> bool {
        // Monospaced digits: the maximum live ordinal is the widest (or equal).
        paint::text_width(painter, &format!("#{ordinal}"), self.badge_font.clone()) + 1.0 <= self.width
    }

    pub(in crate::bigpicture) fn draw(
        &self, painter: &egui::Painter, name: &str, ordinal: Option<usize>,
        shares_name: bool, color: egui::Color32,
    ) -> Option<Rect> {
        let ordinal = ordinal.filter(|_| shares_name
            || paint::text_width(painter, name, self.font.clone()) > self.width);
        let Some(ordinal) = ordinal else {
            paint::line(painter, self.center, egui::Align2::CENTER_CENTER,
                name, self.font.clone(), color, self.width);
            return None;
        };
        if !self.badge_fits(painter, ordinal) { return None; }
        let badge = format!("#{ordinal}");
        let badge_width = paint::text_width(painter, &badge, self.badge_font.clone());
        let name_width = self.width - badge_width - self.gap - 1.0;
        let description = (name_width > paint::text_width(painter, "…", self.font.clone()))
            .then(|| paint::layout_line(painter, name, self.font.clone(), color, name_width));
        let suffix_width = description.as_ref().map_or(0.0, |g| g.size().x + self.gap);
        let at = egui::pos2(self.center.x - (badge_width + suffix_width) / 2.0, self.center.y);
        let badge_rect = paint::line(painter, at, egui::Align2::LEFT_CENTER, &badge,
            self.badge_font.clone(), color, badge_width + 1.0);
        if let Some(galley) = description {
            paint::line_galley(painter, egui::pos2(at.x + badge_width + self.gap, at.y),
                egui::Align2::LEFT_CENTER, name, galley, color);
        }
        Some(badge_rect)
    }
}

#[test]
fn w52_output_badge_stays_inside_actual_row_at_nominal_narrow_and_auto_scales() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let screen = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(450.0, 310.0));
    let long = "Same long common prefix stretching beyond this audio column ".repeat(4);
    for scale in [1.0, 1.25, 1.5, 1.42] {
        let row = Rect::from_min_size(egui::pos2(20.0, 20.0), egui::vec2(86.0, 80.0));
        let line = OutputRouteLabelLine::new(row, scale).unwrap();
        let mut badges = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            badges.clear();
            let p = ui.painter().with_clip_rect(row);
            for (ordinal, duplicate, name) in [(1, true, "Monitor"), (2, true, "Monitor"),
                (12, false, long.as_str()), (23, true, long.as_str())] {
                assert!(line.badge_fits(&p, ordinal));
                let badge = line.draw(&p, name, Some(ordinal), duplicate, egui::Color32::WHITE).unwrap();
                assert!(row.shrink2(egui::vec2(10.0 * scale - 1.0, 0.0)).contains_rect(badge));
                badges.push(badge);
            }
            assert!(line.draw(&p, "TV", Some(3), false, egui::Color32::WHITE).is_none());
            let tiny = Rect::from_min_size(row.min, egui::vec2(20.0 * scale + 3.0, row.height()));
            let tiny_line = OutputRouteLabelLine::new(tiny, scale).unwrap();
            assert!(!tiny_line.badge_fits(&p, 12));
            assert!(tiny_line.draw(&p, &long, Some(12), true, egui::Color32::WHITE).is_none());
        });
        textures.finish(&mut out);
        assert_eq!(badges.len(), 4);
        for num in ["#1", "#2", "#12", "#23"] {
            assert!(out.shapes.iter().any(|shape| {
                shape.clip_rect == row && matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.job.text == num && !text.galley.elided)
            }), "expected independently painted {num} at scale {scale}");
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::bigpicture) enum RecordingIntent {
    Start,
    Stop,
    Save30,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
// Leave the normal compact action when both strings fit their real columns;
// otherwise the same one hit target owns a measured title and status stack.
fn recording_button_stack(p: &egui::Painter, width: f32, s: f32, icon: &str,
    label: &str, detail: &str)
    -> Option<(f32, f32, std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>)> {
    let pad = (16.0*s).min(width*0.1);
    let inner = (width-2.0*pad).max(1.0);
    let icon_w = if icon.is_empty() { 0.0 } else { (28.0*s).min(inner*0.23) };
    let room = (inner-icon_w).max(1.0);
    let title_font = w::font_medium(15.0*s);
    let detail_font = w::font_medium(14.0*s);
    let title_w = paint::text_width(p, label, title_font.clone()).ceil();
    let detail_w = paint::text_width(p, detail, detail_font.clone()).ceil();
    let gap = if detail.is_empty() { 0.0 } else { (8.0*s).min(inner*0.05) };
    let usable = (room-gap).max(0.0);
    let min_label = (usable-room*0.47).max(0.0);
    let value_w = detail_w.min(usable-title_w.min(min_label));
    // Match the shared action_columns allocation, including its existing
    // short two-line badge layout. Only genuinely clipped content stacks.
    let native_two_lines = title_w <= min_label && detail_w > value_w && detail_w <= room;
    if native_two_lines || (title_w <= usable-value_w && detail_w <= value_w) {
        return None;
    }
    let wrap = |text: &str, font: egui::FontId| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(),font,egui::Color32::PLACEHOLDER,room);
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    };
    Some((pad,icon_w,wrap(label,title_font),wrap(detail,detail_font)))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(in crate::bigpicture) fn recording_button_height(p: &egui::Painter, width: f32,
    s: f32, icon: &str, label: &str, detail: &str) -> f32 {
    recording_button_stack(p,width,s,icon,label,detail).map_or(48.0*s,|(_,_,title,value)| {
        let value_h = if detail.is_empty() { 0.0 } else { value.size().y+4.0*s };
        (title.size().y+value_h+18.0*s).max(48.0*s)
    })
}

/// Recording rows retain their native capsule while unavailable. A covered,
/// clipped or disabled action never participates in focus or pointer capture.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw_recording_button(
    ui: &Ui,
    focus: &mut Focus,
    rect: Rect,
    clip: Rect,
    scale: f32,
    place: Place,
    key: &'static str,
    icon: &str,
    label: &str,
    detail: &str,
    enabled: bool,
) -> bool {
    let paint_clip = rect.intersect(clip).intersect(ui.clip_rect());
    if !paint_clip.is_positive() {
        return false;
    }
    let painter = &mut ui.painter().with_clip_rect(paint_clip);
    let interactive = enabled && ui.is_enabled() && paint_clip.height() + 0.5 >= rect.height()
        && paint_clip.width() + 0.5 >= rect.width();
    let hit = interactive.then(|| focus.item(ui, row_id(key), rect, paint_clip, place));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    if focused {
        focus.hide_ring();
    }
    if !enabled {
        painter.set_opacity(ui.opacity() * 0.55);
    }
    let palette = SteamSkinPalette::steam_deck_dark();
    if let Some((pad,icon_w,title,value)) =
        recording_button_stack(painter,rect.width(),scale,icon,label,detail)
    {
        if focused {
            steam_skin_panels::paint_qam_focused_surface(painter,rect,
                paint::radius(rect.width().min(rect.height())*0.5),scale);
        } else {
            steam_skin_panels::paint_qam_field_surface(painter,rect,false,scale);
        }
        let x = rect.left()+pad;
        let value_h = if detail.is_empty() { 0.0 } else { value.size().y+4.0*scale };
        let y = rect.center().y-(title.size().y+value_h)*0.5;
        paint::qa_record_control(painter,rect,label);
        if !icon.is_empty() {
            paint::line(painter,egui::pos2(x,rect.center().y),egui::Align2::LEFT_CENTER,
                icon,w::font(19.0*scale),palette.text_primary,icon_w);
        }
        paint::line_galley(painter,egui::pos2(x+icon_w,y),egui::Align2::LEFT_TOP,
            label,title.clone(),palette.text_primary);
        if !detail.is_empty() {
            let ink = if focused { palette.text_primary } else { palette.text_secondary };
            paint::line_galley(painter,egui::pos2(x+icon_w,y+title.size().y+4.0*scale),
                egui::Align2::LEFT_TOP,detail,value,ink);
        }
    } else {
        steam_skin_panels::paint_qam_action_row(painter, rect, icon, label, detail, focused, false, scale,
            &palette);
    }
    hit.is_some_and(|h| h.activated)
}

#[cfg(test)]
mod m55y_original_row_tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Cover { Clear, Clipped, Popup, LostFocus, Fading, Inactive }

    #[test]
    fn m55y_settings_navigation_reveals_without_opening_or_replaying_confirm() {
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
            let row = Rect::from_min_size(egui::pos2(80.0, 110.0), egui::vec2(320.0, 48.0) * scale);
            let target = QuickSettingsNavigation::OpenControllerSettings;
            let mut focus = Focus::default();
            focus.current = Some(target.id());
            let mut frame = |cover, press| {
                let mut observed = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), focused: !matches!(cover, Cover::LostFocus),
                    ..Default::default()
                }, |ui| {
                    if matches!(cover, Cover::Popup) { egui::Popup::open_id(&ctx, Id::new("test dropdown")); }
                    else { egui::Popup::close_all(&ctx); }
                    let clip = if matches!(cover, Cover::Clipped) {
                        Rect::from_min_max(row.min, egui::pos2(row.right(), row.bottom() - 2.0))
                    } else { screen };
                    let mut body = ui.new_child(egui::UiBuilder::new().id_salt("body").max_rect(screen));
                    if matches!(cover, Cover::Fading) { body.set_opacity(0.65); }
                    focus.begin(&body, None, press);
                    observed = Some((draw_navigation(&body, &mut focus, row, clip, scale,
                        !matches!(cover, Cover::Inactive), Place::Page, target), focus.moved));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                observed.unwrap()
            };
            assert_eq!(frame(Cover::Clear, false).0, None);
            assert_eq!(frame(Cover::Clipped, true), (None, true), "clipped A is reveal only");
            assert_eq!(frame(Cover::Clear, false).0, None);
            for cover in [Cover::Popup, Cover::LostFocus, Cover::Fading, Cover::Inactive] {
                assert_eq!(frame(cover, true).0, None);
                assert_eq!(frame(Cover::Clear, false).0, None);
            }
            assert_eq!(frame(Cover::Clear, true).0, Some(target));
        }
    }

    #[test]
    fn m55y_stock_wifi_checks_foreground_and_full_current_face() { stock_case(0); }
    #[test]
    fn m55y_stock_volume_only_steps_a_foreground_complete_rail() { stock_case(1); }
    #[test]
    fn m55y_paired_device_only_opens_the_visible_foreground_row() { stock_case(2); }

    fn stock_case(case: usize) {
        for scale in [1.0, 1.5] {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 1150.0) * scale);
            let device = QuickBtDevice { id: Id::new("offline test row"), publication: Id::new("snapshot 1"),
                label: "Offline headset".into(), icon: icons::GEAR };
            let model = QuickSettingsSectionsModel {
                brightness_pct: Some(50), can_set_brightness: true, volume_pct: Some(50),
                volume_muted: false, can_set_volume: true, microphone_pct: None,
                airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(true),
                night_mode: Some(false), auto_scale_ui: Some(false),
            };
            for (id, delta, expected) in [
                (row_id("system-wifi"), 0, QuickSettingsSectionIntent::ToggleWifi(false)),
                (row_id("volume"), 1, QuickSettingsSectionIntent::SetVolume(55)),
                (device.id, 0, QuickSettingsSectionIntent::BluetoothDevice { row: device.id, publication: device.publication }),
            ].into_iter().skip(case).take(1) {
                let ctx = egui::Context::default();
                let mut focus = Focus::default();
                let mut frame = |cover, input: bool| {
                    let mut result = None;
                    let mut events = Vec::new();
                    if delta != 0 { events.push(egui::Event::Key { key: egui::Key::ArrowRight, physical_key: None,
                        pressed: input, repeat: false, modifiers: egui::Modifiers::NONE }); }
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                        focused: !matches!(cover, Cover::LostFocus), events, ..Default::default() }, |ui| {
                        let mut body = ui.new_child(egui::UiBuilder::new().id_salt("stock rows").max_rect(screen));
                        if matches!(cover, Cover::Fading) { body.set_opacity(0.65); }
                        if matches!(cover, Cover::Popup) { egui::Popup::open_id(&ctx, Id::new("test dropdown")); }
                        else { egui::Popup::close_all(&ctx); }
                        let clip = if matches!(cover, Cover::Clipped) {
                            Rect::from_min_max(screen.min, egui::pos2(screen.center().x, screen.bottom()))
                        } else { screen };
                        focus.current = Some(id);
                        focus.begin(&body, None, input && delta == 0);
                        let scope = QuickSettingsDragScope { account: 1, login: 2, launch_epoch: 3, game: None,
                            launch_revision: 0, drawer: 4, visit: 5, page_visit: 6, configure: None,
                            viewport: ctx.viewport_id(), pixels_per_point: ctx.pixels_per_point().to_bits(), bounds: screen };
                        result = draw_scoped_quick_settings_sections(&body, &mut focus, Some(id),
                            if input { delta } else { 0 }, screen, clip, 0.0, scale,
                            !matches!(cover, Cover::Inactive), true, Place::Page, &model,
                            QuickSettingsAvailability { bluetooth_navigation_available: true,
                                bt_devices: std::slice::from_ref(&device), ..Default::default() },
                            QuickSettingsDragTargets { scope: Some(scope), volume: Some(9), ..Default::default() }).1;
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    result
                };
                assert_eq!(frame(Cover::Clear, false), None);
                assert_eq!(frame(Cover::Clear, true), Some(expected), "independent visible control at {scale}");
                for cover in [Cover::Popup, Cover::LostFocus, Cover::Fading, Cover::Clipped, Cover::Inactive] {
                    assert_eq!(frame(cover, true), None, "blocked stock row {id:?} at {scale}");
                    assert_eq!(frame(Cover::Clear, false), None);
                    assert_eq!(frame(Cover::Clear, true), Some(expected), "fresh visible control at {scale}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, vec2};

    use super::*;


    #[test]
    fn m51h_stock_gain_contact_cannot_follow_reflowed_mixer_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        for touch in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
            let mixer = Rect::from_min_size(egui::pos2(340.0, 300.0), vec2(200.0, 30.0));
            let stock = Rect::from_min_size(egui::pos2(340.0, 160.0), vec2(200.0, 30.0));
            let down = |pos, pressed| Event::PointerButton { pos, pressed,
                button: PointerButton::Primary, modifiers: Modifiers::NONE };
            let t = |pos, phase| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(7),
                phase, pos, force: None };
            let start = |pos| if touch {
                vec![t(pos, TouchPhase::Start), Event::PointerMoved(pos), down(pos, true)]
            } else { vec![Event::PointerMoved(pos), down(pos, true)] };
            let moved = |pos| if touch {
                vec![t(pos, TouchPhase::Move), Event::PointerMoved(pos)]
            } else { vec![Event::PointerMoved(pos)] };
            let end = |pos| if touch {
                vec![t(pos, TouchPhase::End), down(pos, false)]
            } else { vec![down(pos, false)] };
            let mut now = 0.0;
            let mut frame = |events: Vec<Event>, prior: Option<QamContact>| {
                now += 0.03;
                let mut observed = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    time: Some(now), events, ..Default::default() }, |ui| {
                    ui.label("Synthetic mixer-to-stock contact boundary");
                    observed = Some(ui.input(|i| {
                        let pressed = i.pointer.primary_pressed();
                        let down = i.pointer.primary_down();
                        (drag_contact(&i.raw.events, prior, pressed, |pos| stock.contains(pos)),
                            pressed, down)
                    }));
                });
                textures.finish(&mut output);
                observed.unwrap()
            };
            // The old game captured this contact before its title or track
            // roster changed. It was not admitted by the stock gain rail.
            assert_eq!(frame(start(mixer.center()), None), (None, true, true));
            assert_eq!(frame(moved(stock.center()), None), (None, false, true));
            assert_eq!(frame(end(stock.center()), None), (None, false, false));
            assert_eq!(frame(vec![], None), (None, false, false));
            let expected = if touch { QamContact::Touch(TouchDeviceId(1), TouchId(7)) }
                else { QamContact::Mouse };
            assert_eq!(frame(start(stock.center()), None), (Some(expected), true, true));
            assert_eq!(frame(moved(stock.center() + vec2(25.0, 0.0)), Some(expected)),
                (Some(expected), false, true));
        }
    }

    #[test]
    fn m51h_stock_renderer_rejects_foreign_mixer_input_across_game_exit() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 700.0));
        let mixer_id = Id::unique(("bp-qa", "synthetic-independent-mixer-track"));
        let volume_id = row_id("volume");
        let mixer_rect = Rect::from_min_size(egui::pos2(450.0, 330.0), vec2(130.0, 30.0));
        let stock = egui::pos2(548.0, 170.0); // stock volume rail, as in w06
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(50), can_set_brightness: true,
            volume_pct: Some(50), volume_muted: false, can_set_volume: true,
            microphone_pct: Some(50), airplane_mode: Some(false), wifi_enabled: Some(false),
            bluetooth_enabled: Some(false), night_mode: Some(false), auto_scale_ui: Some(false),
        };
        let mut focus = Focus::default();
        let mut now = 0.0;
        let mut frame = |show_stock: bool, game: Option<u32>, revision: u64,
            previous: Option<Id>, delta: i32, fresh: bool, events: Vec<Event>| {
            now += 0.03;
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(now), screen_rect: Some(screen),
                events, ..Default::default() }, |ui| {
                if fresh {
                    crate::bigpicture::quick_access::app_volume_target::stamp_gain_direction(&ctx, delta);
                }
                focus.current = Some(if show_stock { volume_id } else { mixer_id });
                focus.begin(ui, None, false);
                if show_stock {
                    let scope = QuickSettingsDragScope {
                        account: 1, login: 2, launch_epoch: 3, game, launch_revision: revision,
                        drawer: 6, visit: 1, page_visit: 7, configure: None,
                        viewport: ctx.viewport_id(), pixels_per_point: ctx.pixels_per_point().to_bits(),
                        bounds: screen,
                    };
                    (_, intent) = draw_scoped_quick_settings_sections(ui, &mut focus, previous,
                        delta, pane, screen, 20.0, 1.0, true, false, Place::Page, &model,
                        QuickSettingsAvailability::default(), QuickSettingsDragTargets {
                            scope: Some(scope), brightness: Some(1), volume: Some(2),
                            microphone: Some(3), ..Default::default()
                        });
                    assert!(focus.exists(volume_id));
                } else {
                    // This is deliberately a foreign focus/contact surface,
                    // not a substitute implementation of the native Mixer.
                    focus.item(ui, mixer_id, mixer_rect, screen, Place::Page);
                }
            });
            textures.finish(&mut out);
            intent
        };
        let press = |pos, pressed| Event::PointerButton { pos, pressed,
            button: PointerButton::Primary, modifiers: Modifiers::NONE };
        assert_eq!(frame(true, Some(42), 5, Some(volume_id), 0, false, vec![]), None);
        assert_eq!(frame(false, Some(42), 5, Some(mixer_id), 0, false, vec![]), None);
        let old = mixer_rect.center();
        assert_eq!(frame(false, Some(42), 5, Some(mixer_id), 0, false,
            vec![Event::PointerMoved(old), press(old, true)]), None);
        // Foreground -> background, with the old mixer contact still held
        // while the stock volume row takes the focus/previous navigation slot.
        assert_eq!(frame(true, None, 6, Some(mixer_id), 1, false,
            vec![Event::PointerMoved(stock)]), None);
        assert_eq!(frame(true, None, 6, Some(mixer_id), 1, false,
            vec![press(stock, false)]), None);
        assert_eq!(frame(true, Some(99), 7, Some(mixer_id), 1, false, vec![]), None);
        assert_eq!(frame(true, Some(99), 7, Some(volume_id), 1, false, vec![]), None,
            "a held direction cannot turn a foreign return into a system write");
        assert_eq!(frame(true, Some(99), 7, Some(volume_id), 1, true, vec![]),
            Some(QuickSettingsSectionIntent::SetVolume(55)));
        assert_eq!(model.volume_pct, Some(50), "readback is not a proposal");
    }


    #[test]
    fn w43_qam_quick_toggle_press_is_consumed_once_without_creating_a_default() {
        let ctx = egui::Context::default();
        let key = Id::NULL.with("w43-qam-press");
        let other_row = key.with("another-row");
        let rect = Rect::from_min_size(egui::pos2(20.0, 30.0), vec2(100.0, 44.0));
        assert!(take_quick_toggle_press(&ctx, key).is_none());

        let press = QuickTogglePress {
            scope: None,
            rect,
            readback: true,
            night: None,
            adaptive: None,
            night_focus: None,
            contact: QamContact::Mouse,
            frame: 7,
        };
        ctx.data_mut(|data| {
            data.insert_temp(key, press);
            data.insert_temp(other_row, QuickTogglePress { frame: 8, ..press });
            data.insert_temp(key, 9_u64);
        });

        let prior = take_quick_toggle_press(&ctx, key).expect("stored press");
        assert_eq!(prior.rect, rect);
        assert!(prior.readback && prior.scope.is_none() && prior.contact == QamContact::Mouse);
        assert_eq!(prior.frame, 7);
        assert!(take_quick_toggle_press(&ctx, key).is_none());
        assert_eq!(ctx.data(|data| data.get_temp::<u64>(key)), Some(9));
        assert_eq!(take_quick_toggle_press(&ctx, other_row).map(|press| press.frame), Some(8));
    }

    #[test]
    fn w50_row_reveal_native_audio_read_uses_the_current_real_context_pass() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut first = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            assert!(current_row_reveal_pass(ctx).is_none());
            begin_row_reveal_pass(ctx, 31.0, true);
            let pass = current_row_reveal_pass(ctx).expect("current scoped paint receipt");
            assert_eq!(pass.pass, ctx.cumulative_pass_nr());
            assert_eq!(pass.scroll_pos, 31.0);
            assert!(pass.manual && !pass.settled && pass.offer.is_none());
            begin_row_reveal_pass(ctx, 92.0, false);
            let next = current_row_reveal_pass(ctx).expect("current replacement");
            assert_eq!(next.scroll_pos, 92.0);
            assert!(!next.manual);
        });
        // The no-backend fixture proves frame-local state, not texture delivery.
        textures.finish(&mut first);
        let mut next = ctx.run_ui(Default::default(), |ui| {
            assert!(current_row_reveal_pass(ui.ctx()).is_none(), "no prior-pass receipt");
        });
        textures.finish(&mut next);
    }

    struct RevealHarness {
        ctx: egui::Context,
        textures: crate::test_textures::FrameTextures,
        focus: Focus,
        viewport: Rect,
        model: QuickSettingsSectionsModel,
        availability: QuickSettingsAvailability<'static>,
        adaptive: Option<AdaptiveBrightnessControl>,
        scale: f32,
        visit: u64,
        now: f64,
        tab: Id,
        game: Option<u32>,
        configure: Option<u64>,
        brightness_endpoint: Option<u64>,
        volume_endpoint: Option<u64>,
        microphone_endpoint: Option<u64>,
        fresh_direction: Option<i32>,
        native_output: bool,
        rejected_level: Option<(&'static str, Option<u64>)>,
        bind_level_request: Option<(&'static str, u64)>,
    }

    impl RevealHarness {
        fn new(mic: bool, view_css: f32, width: f32) -> Self {
            let scale = 1.42 * 1.30;
            Self {
                ctx: egui::Context::default(),
                textures: crate::test_textures::FrameTextures::default(),
                focus: Focus::default(),
                viewport: Rect::from_min_size(egui::pos2(300.0, 100.0), vec2(width, view_css * scale)),
                model: QuickSettingsSectionsModel {
                    brightness_pct: Some(48), can_set_brightness: true,
                    volume_pct: Some(52), volume_muted: false, can_set_volume: true,
                    microphone_pct: mic.then_some(41), airplane_mode: Some(false),
                    wifi_enabled: Some(false), bluetooth_enabled: Some(false), night_mode: Some(false), auto_scale_ui: Some(false),
                },
                availability: QuickSettingsAvailability {
                    airplane_disabled: Some("Unavailable"), wifi_disabled: Some("Unavailable"),
                    bluetooth_disabled: Some("Unavailable"), auto_scale_disabled: Some("Read-only"),
                    ..Default::default()
                },
                adaptive: None,
                scale, visit: 1, now: 2.0, tab: Id::new("w21-quick-settings-test-tab"),
                game: Some(4), configure: Some(8), brightness_endpoint: None, volume_endpoint: None,
                microphone_endpoint: None, fresh_direction: None, native_output: false,
                rejected_level: None, bind_level_request: None,
            }
        }

        fn frame(
            &mut self, scroll_css: f32, dir: Option<Dir>, pressed: bool, manual: bool,
        ) -> (Option<(Id, Rect)>, bool, Option<QuickSettingsSectionIntent>) {
            self.frame_with_events(scroll_css, dir, pressed, manual, Vec::new())
        }

        fn frame_with_events(
            &mut self, scroll_css: f32, dir: Option<Dir>, pressed: bool, manual: bool,
            events: Vec<egui::Event>,
        ) -> (Option<(Id, Rect)>, bool, Option<QuickSettingsSectionIntent>) {
            let ctx = self.ctx.clone();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let view = self.viewport;
            let pos = scroll_css * self.scale;
            self.now += 0.025;
            let fresh_direction = self.fresh_direction.take();
            let mut result = (None, false, None);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(self.now),
                events, ..Default::default() }, |ui| {
                if let Some(delta) = fresh_direction {
                    crate::bigpicture::quick_access::app_volume_target::stamp_gain_direction(&ctx, delta);
                }
                let frame = rail::begin_focus(ui, &mut self.focus, rail::RailInput {
                    preferred_entry: &[], visible_tabs: &[self.tab], active_tab: self.tab,
                    decky_subpage: false, dir, pressed, active: true,
                });
                // A declared rail tab must also have a real Bar registration.
                // Otherwise Left reaches it but end() falls back to Brightness.
                let tab_rect = Rect::from_min_size(
                    egui::pos2(view.right(), view.top()), vec2(48.0, 48.0),
                );
                self.focus.item(ui, self.tab, tab_rect, ui.clip_rect(), Place::Bar);
                begin_row_reveal_pass(&ctx, pos, manual);
                let scope = QuickSettingsDragScope {
                    account: 1, login: 2, launch_epoch: 3, game: self.game, launch_revision: 5,
                    drawer: 6, visit: self.visit, page_visit: 7, configure: self.configure,
                    viewport: ctx.viewport_id(), pixels_per_point: ctx.pixels_per_point().to_bits(), bounds: view,
                };
                if let Some((row, request)) = self.rejected_level.take() {
                    retire_quick_level_drag(ui, row, request);
                }
                let (end, intent) = draw_scoped_quick_settings_sections(
                    ui, &mut self.focus, frame.step.0, frame.step.1, view, view, view.top() - pos,
                    self.scale, true, pos > 0.5, Place::Page, &self.model,
                    QuickSettingsAvailability { adaptive: self.adaptive.as_ref(), ..self.availability },
                    QuickSettingsDragTargets {
                        scope: Some(scope), brightness: self.brightness_endpoint, volume: self.volume_endpoint,
                        microphone: self.microphone_endpoint, ..Default::default()
                    },
                );
                if let Some((row, request)) = self.bind_level_request.take() {
                    bind_quick_level_drag(ui, row, request);
                }
                let settled = row_reveal_focus_committed(&ctx);
                let offer = take_row_reveal(&ctx);
                assert!(take_row_reveal(&ctx).is_none(), "one offer per paint pass");
                if self.native_output {
                    // Match the native host: register only when no body reveal
                    // claimed this pass. The Windows harness projects the
                    // same native mount without calling a platform backend.
                    if offer.is_none() && !settled {
                        let span = panel_paint::qam_content_span(view, self.scale);
                        let top = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
                            end
                        } else {
                            native_audio_continuation(span, view, end, pos, self.scale).unwrap().1
                        };
                        let rect = Rect::from_min_size(egui::pos2(span.min, top),
                            vec2(span.span(), 88.0 * self.scale));
                        self.focus.item(ui, row_id("system-output"), rect, view, Place::Page);
                    }
                } else {
                    // A later Mixer row appears in the old registration
                    // list. The logical Quick Settings neighbour wins first.
                    let mixer = Id::new("w21-test-mixer");
                    self.focus.item(ui, mixer, Rect::from_min_size(view.min, vec2(1.0, 1.0)), view, Place::Page);
                }
                if offer.is_none() {
                    if frame.entered_empty {
                        self.focus.end_drawer_entry(&[], self.tab);
                    } else {
                        self.focus.end(&[], self.tab);
                    }
                }
                result = (offer, settled, intent);
            });
            self.textures.finish(&mut out);
            result
        }
    }

    #[test]
    fn w21_qam_neighbor_130pct_reveals_night_before_mixer_and_returns_to_mic() {
        let mut h = RevealHarness::new(true, 261.05, 300.0);
        let mic = row_id("microphone");
        let night = row_id("night-mode");
        h.focus.current = Some(mic);
        assert_eq!(h.frame(0.0, None, false, false), (None, false, None));
        assert!(h.focus.exists(mic));
        assert!(!h.focus.exists(night));

        let (offer, settled, intent) = h.frame(0.0, Some(Dir::Down), true, false);
        let (id, rect) = offer.expect("logical hidden neighbor");
        assert_eq!((id, settled, intent), (night, false, None));
        assert_eq!(h.focus.current, Some(mic));
        assert!(!h.focus.exists(night));
        assert!((rect.top() / h.scale - 397.5).abs() < 0.01);
        // A repeated Down and A during physical clipping do not hop an item,
        // and the absolute row is not incorrectly offered as content-space y.
        let offer = h.frame(175.0, Some(Dir::Down), true, false);
        assert_eq!(offer.0.map(|(id, _)| id), Some(night));
        assert_eq!((offer.1, offer.2), (false, None));
        assert!((offer.0.unwrap().1.top() - rect.top()).abs() < 0.01);
        assert!(!h.focus.exists(night));

        assert_eq!(h.frame(185.0, None, true, false), (None, true, None));
        assert_eq!(h.focus.current, Some(night));
        assert_eq!(h.frame(185.0, None, true, false).2, Some(QuickSettingsSectionIntent::ToggleNightMode));
        assert_eq!(h.frame(185.0, Some(Dir::Up), false, false).0.map(|(id, _)| id), Some(mic));
        assert_eq!(h.frame(0.0, None, false, false), (None, true, None));
        assert_eq!(h.focus.current, Some(mic));
    }

    #[test]
    fn w30_qam_shared_radio_reason_wraps_once_without_changing_toggle_geometry_or_input() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let labels = [
            ("Airplane mode", "Wi-Fi", "Wi-Fi changes blocked while SSH is active"),
            ("\u{98de}\u{884c}\u{6a21}\u{5f0f}", "Wi-Fi",
                "SSH \u{4f1a}\u{8bdd}\u{5904}\u{4e8e}\u{6d3b}\u{52a8}\u{72b6}\u{6001}\u{65f6}\u{5df2}\u{963b}\u{6b62}\u{66f4}\u{6539} Wi-Fi"),
            ("\u{420}\u{435}\u{436}\u{438}\u{43c} \u{43f}\u{43e}\u{43b}\u{451}\u{442}\u{430}", "Wi-Fi",
                "\u{418}\u{437}\u{43c}\u{435}\u{43d}\u{435}\u{43d}\u{438}\u{435} Wi-Fi \u{437}\u{430}\u{431}\u{43b}\u{43e}\u{43a}\u{438}\u{440}\u{43e}\u{432}\u{430}\u{43d}\u{43e}, \u{43f}\u{43e}\u{43a}\u{430} \u{430}\u{43a}\u{442}\u{438}\u{432}\u{43d}\u{430} \u{441}\u{435}\u{441}\u{441}\u{438}\u{44f} SSH"),
        ];
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(25),
            volume_muted: false, can_set_volume: true, microphone_pct: Some(50),
            airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
            night_mode: Some(false), auto_scale_ui: Some(true),
        };
        for s in [1.0_f32, 1.42, 1.5] {
            for (air, wifi, reason) in labels {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                paint::set_reduced_motion_ctx(&ctx, true);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let pane = Rect::from_min_size(Pos2::new(100.0, 0.0), vec2(260.0 * s, 700.0 * s));
                    let span = egui::Rangef::new(pane.left() + 16.0 * s, pane.right() - 16.0 * s);
                    let availability = QuickSettingsAvailability {
                        airplane_disabled: Some(reason), wifi_disabled: Some(reason), ..Default::default()
                    };
                    let notes = grouped_toggle_reasons([(air, Some(reason)), (wifi, Some(reason))]);
                    assert_eq!(notes.len(), 1);
                    assert_eq!(notes[0].matches(reason).count(), 1);
                    let galley = quick_reason_galley(ui.painter(), span, s, &notes[0]);
                    assert_eq!(galley.text(), notes[0]);
                    assert!(galley.size().x <= span.span() + 1.0);
                    let default = QuickRowsLayout::new(pane, span, 0.0, s, &model, availability);
                    let layout = QuickRowsLayout::with_notes(pane, span, 0.0, s, &model, availability,
                        [vec![], vec![], vec![], vec![]], [None, Some(galley.clone())]);
                    assert_eq!(layout.notes.len(), 1);
                    assert!((layout.notes[0].0.height() - galley.size().y.max(s)).abs() < 0.01);
                    for i in 0..5 {
                        assert_eq!(layout.rows[i].unwrap().rect, default.rows[i].unwrap().rect);
                    }
                    assert!(layout.notes[0].0.top() >= layout.rows[4].unwrap().rect.bottom());
                    assert!(layout.notes[0].0.bottom() <= layout.rows[5].unwrap().rect.top());
                    assert!(layout.notes[0].0.bottom() < layout.rows[6].unwrap().rect.top());
                    assert!(layout.end >= layout.notes[0].0.bottom());

                    let mut focus = Focus::default();
                    focus.current = Some(row_id("system-wifi"));
                    focus.begin(ui, None, true);
                    let (_, action) = draw_quick_settings_sections_with_availability(
                        ui, &mut focus, None, 0, pane, pane, 0.0, s, true, false,
                        Place::Page, &model, availability);
                    assert!(action.is_none());
                    assert!(!focus.exists(row_id("system-airplane")));
                    assert!(!focus.exists(row_id("system-wifi")));
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w28_qam_disabled_night_keeps_row_without_focus_or_activation() {
        let mut h = RevealHarness::new(true, 500.0, 460.0);
        h.availability.night_mode_disabled = Some("HDR");
        let model = &h.model;
        let pane = h.viewport;
        let layout = QuickRowsLayout::new(pane, egui::Rangef::new(pane.left(), pane.right()),
            pane.top(), h.scale, model, h.availability);
        assert!(!layout.rows[6].unwrap().enabled);
        assert!(layout.rows[2].unwrap().enabled);
        h.availability.microphone_disabled = Some("Busy");
        let layout = QuickRowsLayout::new(pane, egui::Rangef::new(pane.left(), pane.right()),
            pane.top(), h.scale, model, h.availability);
        // Known gain is still present/readable, but draw_slider cannot step.
        assert_eq!(model.microphone_pct, Some(41));
        assert!(layout.rows[2].is_some());
        let mic = row_id("microphone");
        h.focus.current = Some(mic);
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        assert!(h.focus.exists(mic));
        assert!(!h.focus.was_steppable(mic));
        assert_eq!(h.frame(0.0, Some(Dir::Right), true, false).2, None);
        assert_eq!(h.focus.current, Some(mic));

        assert_eq!(h.frame(0.0, Some(Dir::Left), true, false).2, None);
        assert_eq!(h.focus.current, Some(h.tab));
        assert_eq!(h.focus.current_place(), Some(Place::Bar));

        let brightness = row_id("brightness");
        assert_eq!(h.frame(0.0, Some(Dir::Right), true, false).2, None,
            "entering from the rail does not step the first slider");
        assert_eq!(h.focus.current, Some(brightness));
        assert_eq!(h.frame(0.0, Some(Dir::Right), true, false).2,
            Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(53))),
            "a separate Right on the focused, writable slider still steps it");

        let night = row_id("night-mode");
        h.focus.current = Some(night);
        assert_eq!(h.frame(0.0, None, true, false).2, None);
        assert!(!h.focus.exists(night));
        assert_ne!(h.focus.current, Some(night));
    }

    #[test]
    fn m30zw_qam_keeps_owned_adaptive_reason_without_a_writable_row() {
        let h = RevealHarness::new(false, 500.0, 460.0);
        let reason = t!("Unavailable: {reason}", reason = "iio-sensor-proxy");
        let adaptive = AdaptiveBrightnessControl {
            on: None, token: (3, false), output: Some(7),
            disabled: Some(std::borrow::Cow::Owned(reason.clone())),
        };
        let availability = QuickSettingsAvailability { adaptive: Some(&adaptive), ..h.availability };
        assert_eq!(quick_reason_notes(&h.model, availability, [None; 3])[0],
            vec![format!("{}: {reason}", t!("Enable Adaptive Brightness"))]);
        let span = panel_paint::qam_content_span(h.viewport, h.scale);
        let layout = QuickRowsLayout::new(h.viewport, span, h.viewport.top(), h.scale, &h.model, availability);
        assert!(!layout.rows[10].expect("disabled adaptive row still displays").enabled);
        assert!(layout.rows[0].expect("ordinary brightness still displays").enabled);
    }

    #[test]
    fn m26g_qam_adaptive_waits_for_first_settled_paint_and_managed_readback() {
        let mut h = RevealHarness::new(false, 500.0, 460.0);
        let id = row_id("adaptive-brightness");
        let ready = AdaptiveBrightnessControl { on: Some(false), token: (3, false), output: Some(7), disabled: None };
        h.adaptive = Some(AdaptiveBrightnessControl {
            on: None, disabled: Some("Brightness change pending.".into()), ..ready
        });
        h.focus.current = Some(id);
        assert_eq!(h.frame(0.0, None, true, false).2, None);
        assert!(!h.focus.exists(id));

        h.adaptive = Some(ready);
        h.focus.current = Some(id);
        assert_eq!(h.frame(0.0, None, true, false).2, None, "do not carry A from the disabled frame");
        h.focus.current = Some(id);
        assert_eq!(h.frame(0.0, None, true, false).2, Some(QuickSettingsSectionIntent::ToggleAdaptiveBrightness));
        assert_eq!(h.frame(0.0, None, true, true).2, None, "manual scroll does not toggle");
    }

    #[test]
    fn m26g_qam_adaptive_release_cannot_change_a_new_mode_or_output() {
        use egui::{Event, Modifiers, PointerButton};
        let mut h = RevealHarness::new(false, 500.0, 460.0);
        let id = row_id("adaptive-brightness");
        let old = AdaptiveBrightnessControl { on: Some(false), token: (3, false), output: Some(7), disabled: None };
        h.adaptive = Some(old.clone());
        h.focus.current = Some(id);
        h.frame(0.0, None, false, false);
        let pos = h.focus.focused().expect("settled switch").0.center();
        let input = |pressed| vec![Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }];
        assert_eq!(h.frame_with_events(0.0, None, false, false, input(true)).2, None);
        h.adaptive = Some(AdaptiveBrightnessControl { token: (4, false), output: Some(8), ..old });
        assert_eq!(h.frame_with_events(0.0, None, false, false, input(false)).2, None);
        h.frame(0.0, None, false, false);
        assert_eq!(h.frame_with_events(0.0, None, false, false, input(true)).2, None);
        assert_eq!(h.frame_with_events(0.0, None, false, false, input(false)).2,
            Some(QuickSettingsSectionIntent::ToggleAdaptiveBrightness));
    }

    #[test]
    fn w28_qam_night_touch_uses_the_same_row_but_requires_current_availability() {
        let mut h = RevealHarness::new(true, 500.0, 460.0);
        let night = row_id("night-mode");
        h.focus.current = Some(night);
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        let (row, place) = h.focus.focused().expect("enabled Night Mode is fully visible");
        assert_eq!(place, Place::Page);
        let pos = row.center();
        let tap = |id, pressed| vec![
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(id),
                phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                pos, force: None,
            },
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                pressed, modifiers: egui::Modifiers::NONE },
        ];

        // HDR can take ownership after contact began but before its release.
        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(1, true)).2, None);
        h.availability.night_mode_disabled = Some("HDR");
        let pane = h.viewport;
        let blocked = QuickRowsLayout::new(pane, egui::Rangef::new(pane.left(), pane.right()),
            pane.top(), h.scale, &h.model, h.availability).rows[6].expect("disabled row remains");
        assert!(blocked.rect.contains_rect(row), "painted disabled row keeps its checkbox face");
        assert!(!blocked.enabled);
        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(1, false)).2, None);
        assert!(!h.focus.exists(night));
        assert_ne!(h.focus.current, Some(night));

        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(2, true)).2, None);
        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(2, false)).2, None);
        assert!(!h.focus.exists(night));

        // An actual new press/release at that same point is live once unblocked.
        h.availability.night_mode_disabled = None;
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        assert!(h.focus.exists(night));
        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(3, true)).2, None);
        assert_eq!(h.frame_with_events(0.0, None, false, false, tap(3, false)).2,
            Some(QuickSettingsSectionIntent::ToggleNightMode));
        assert_eq!(h.focus.current, Some(night));
        assert_eq!(h.frame(0.0, None, false, false).2, None);
    }

    #[test]
    fn w41_qam_unknown_night_mode_never_consumes_old_contact_and_recovers() {
        let night = row_id("night-mode");
        let volume = row_id("volume");
        for scale in [1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            for touch in [false, true] {
                let mut h = RevealHarness::new(true, 500.0, 440.0);
                h.scale = scale;
                h.viewport.max.y = h.viewport.top() + 500.0 * scale;
                h.focus.current = Some(night);
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                let pos = h.focus.focused().expect("known row focus").0.center();
                let events = |id, pressed| {
                    let mut events = Vec::new();
                    if touch {
                        events.push(egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id),
                            phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                            pos, force: None,
                        });
                    }
                    events.push(egui::Event::PointerMoved(pos));
                    events.push(egui::Event::PointerButton {
                        pos, pressed, button: egui::PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    });
                    events
                };
                assert_eq!(h.frame_with_events(0.0, None, false, false, events(1, true)).2, None);
                h.model.night_mode = None;
                h.availability.night_mode_disabled = Some("Unknown");
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                assert!(!h.focus.exists(night));
                let pane = h.viewport;
                let span = egui::Rangef::new(pane.left(), pane.right());
                let unknown = QuickRowsLayout::new(pane, span, pane.top(), h.scale, &h.model, h.availability);
                let row = unknown.rows[6].expect("unknown retains its geometry");
                assert!(!row.enabled);
                assert!(quick_reason_notes(&h.model, h.availability, [None; 3])[2]
                    .iter().any(|note| note.contains("Unknown")));

                // Recover before release: a previous unobserved contact does
                // not become a new command, even at the same physical point.
                h.model.night_mode = Some(true);
                h.availability.night_mode_disabled = None;
                h.focus.current = Some(volume);
                assert_eq!(h.frame_with_events(0.0, None, false, false, events(1, false)).2, None);
                assert!(h.focus.exists(night));
                assert_ne!(h.focus.current, Some(night), "recovery must not grab another row's focus");
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                assert_eq!(h.frame_with_events(0.0, None, false, false, events(2, true)).2, None);
                assert_eq!(h.frame_with_events(0.0, None, false, false, events(2, false)).2,
                    Some(QuickSettingsSectionIntent::ToggleNightMode));

                // Even a missing provider reason cannot make an unknown
                // authoritative value writable by controller/keyboard.
                h.model.night_mode = None;
                h.focus.current = Some(night);
                assert_eq!(h.frame(0.0, None, true, false).2, None);
                assert!(!h.focus.exists(night));
                h.focus.current = Some(volume);
                h.model.night_mode = Some(false);
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                assert_eq!(h.focus.current, Some(volume));
                h.focus.current = Some(night);
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                assert_eq!(h.frame(0.0, None, true, false).2,
                    Some(QuickSettingsSectionIntent::ToggleNightMode));
            }
        }
    }

    #[test]
    fn w52_qam_night_identity_tracks_deadline_not_ordinary_seconds_and_retires_old_contact() {
        use super::super::super::super::system::display_ergonomics::{NightModeConfig,NightModeSchedule,NightWallTime};
        let cfg = NightModeConfig::default();
        let at = |unix, minute| NightWallTime::from_parts(unix, minute).unwrap();
        let witness = |unix, minute, expiry| {
            let t=at(unix,minute);
            NightInteraction::observed(cfg, 9, 2, (7,3), Some(t), Some((t,expiry))).unwrap()
        };
        let initial = witness(86_340, 1439, 108_000);
        let next_second = witness(86_341, 1439, 108_000);
        let midnight = witness(86_400, 0, 108_000);
        assert_eq!(initial, next_second);
        assert_eq!(initial, midnight, "same real morning, not an invented date boundary");
        assert_eq!(midnight, witness(107_940, 359, 108_000));
        let morning = witness(108_000, 360, 194_400);
        assert_ne!(midnight, morning, "06:00 changes the actual next-morning intent");
        let mut scheduled = cfg;
        scheduled.enabled = true;
        scheduled.use_schedule = true;
        scheduled.schedule = NightModeSchedule::from_hm(22,0,6,0);
        // Compare existing underlying schedule, not an invented physical
        // tint. Its actual configured transition is distinct from manual.
        let before = at(107_940, 359);
        let after = at(108_000, 360);
        let before_w = NightInteraction::observed(scheduled,9,2,(7,3),Some(before),Some((before,108_000))).unwrap();
        let after_w = NightInteraction::observed(scheduled,9,2,(7,3),Some(after),Some((after,194_400))).unwrap();
        assert!(!before_w.manual && !after_w.manual);
        assert_eq!(before_w.configured, Some(true));
        assert_eq!(after_w.configured, Some(false));
        assert_ne!(before_w, after_w);
        assert!(NightInteraction::observed(scheduled,9,2,(7,3),Some(before),Some((after,194_400))).is_none(),
            "a schedule boundary between paint and action must retire the old observation");
        assert!(NightInteraction::observed(cfg,9,2,(0,3),None,Some((before,108_000))).is_none());
        assert!(NightInteraction::observed(cfg,9,2,(7,3),None,None).is_none());

        let night = row_id("night-mode");
        for scale in [1.42_f32,1.42*1.25,1.42*1.50] {
            let mut h = RevealHarness::new(true,500.0,440.0);
            h.scale=scale;
            h.viewport.max.y=h.viewport.top()+500.0*scale;
            h.availability.night_interaction=Some(initial);
            h.focus.current=Some(night);
            assert_eq!(h.frame(0.0,None,false,false).2,None);
            let pos=h.focus.focused().unwrap().0.center();
            let tap=|id,pressed| vec![
                egui::Event::Touch{device_id:egui::TouchDeviceId(1),id:egui::TouchId(id),
                    phase:if pressed{egui::TouchPhase::Start}else{egui::TouchPhase::End},pos,force:None},
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton{pos,pressed,button:egui::PointerButton::Primary,modifiers:egui::Modifiers::NONE},
            ];
            let changes=[
                morning,
                NightInteraction{revision:10,..initial},
                NightInteraction{output:(8,3),..initial},
                NightInteraction{output:(7,4),..initial},
                NightInteraction{wake:3,..initial},
                NightInteraction{configured:Some(true),..initial},
            ];
            for (i,changed) in changes.into_iter().enumerate() {
                h.availability.night_interaction=Some(initial);
                h.frame(0.0,None,false,false);
                h.frame(0.0,None,false,false);
                assert_eq!(h.frame_with_events(0.0,None,false,false,tap(i as u64+1,true)).2,None);
                h.availability.night_interaction=Some(changed);
                assert_eq!(h.frame_with_events(0.0,None,false,false,tap(i as u64+1,false)).2,None,
                    "same Bool and rect must not lend old contact to a changed Night identity");
                assert_eq!(h.frame(0.0,None,false,false).2,None);
                assert_eq!(h.frame(0.0,None,true,false).2,Some(QuickSettingsSectionIntent::ToggleNightMode));
                h.frame(0.0,None,false,false);
            }
            h.availability.night_interaction=Some(initial);
            h.frame(0.0,None,false,false);
            assert_eq!(h.frame_with_events(0.0,None,false,false,tap(98,true)).2,None);
            h.focus.current=Some(row_id("volume"));
            assert_eq!(h.frame_with_events(0.0,None,false,false,tap(98,false)).2,None);
            assert_ne!(h.focus.current,Some(night), "old up does not steal an independent focus change");
            h.focus.current=Some(night);
            h.frame(0.0,None,false,false);
            assert_eq!(h.frame_with_events(0.0,None,false,false,tap(99,true)).2,None);
            h.availability.night_interaction=Some(midnight);
            assert_eq!(h.frame_with_events(0.0,None,false,false,tap(99,false)).2,
                Some(QuickSettingsSectionIntent::ToggleNightMode));
        }
    }

    #[test]
    fn w41_qam_night_release_after_scroll_needs_a_fresh_pointer_or_touch() {
        let night = row_id("night-mode");
        for scale in [1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            for touch in [false, true] {
                let mut h = RevealHarness::new(true, 500.0, 440.0);
                h.scale = scale;
                h.viewport.max.y = h.viewport.top() + 500.0 * scale;
                h.focus.current = Some(night);
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                let old_row = h.focus.focused().unwrap().0;
                let tap = |id, pos, pressed| {
                    let mut events = Vec::new();
                    if touch {
                        events.push(egui::Event::Touch {
                            device_id: egui::TouchDeviceId(1), id: egui::TouchId(id),
                            phase: if pressed { egui::TouchPhase::Start } else { egui::TouchPhase::End },
                            pos, force: None,
                        });
                    }
                    events.push(egui::Event::PointerMoved(pos));
                    events.push(egui::Event::PointerButton {
                        pos, pressed, button: egui::PointerButton::Primary,
                        modifiers: egui::Modifiers::NONE,
                    });
                    events
                };
                assert_eq!(h.frame_with_events(0.0, None, false, false, tap(1, old_row.center(), true)).2, None);
                for scrolled_css in [2.0, 5.0, 8.0, 10.0] {
                    assert_eq!(h.frame(scrolled_css, None, false, true).2, None);
                }
                let current_row = h.focus.focused().unwrap().0;
                assert_ne!(old_row, current_row);
                assert!(h.viewport.contains_rect(current_row));
                assert!(current_row.contains(old_row.center()), "a stale tap can still overlap the new checkbox face");
                assert_eq!(h.frame_with_events(10.0, None, false, false, tap(1, old_row.center(), false)).2, None);
                assert_eq!(h.frame(10.0, None, false, false).2, None);
                assert_eq!(h.frame_with_events(10.0, None, false, false, tap(2, current_row.center(), true)).2, None);
                assert_eq!(h.frame_with_events(10.0, None, false, false, tap(2, current_row.center(), false)).2,
                    Some(QuickSettingsSectionIntent::ToggleNightMode));
            }
        }
    }

    #[test]
    fn w52_qam_radio_requires_the_painted_face_current_visit_and_readback() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let radio = row_id("system-bluetooth");
        for scale in [1.42 * 0.85, 1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            let mut h = RevealHarness::new(true, 500.0, 440.0);
            h.scale = scale;
            h.viewport.max.y = h.viewport.top() + 500.0 * scale;
            h.availability.bluetooth_disabled = None;
            h.focus.current = Some(radio);
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            let face = h.focus.focused().unwrap().0;
            let at = face.center();
            let label = egui::pos2(h.viewport.left() + 30.0 * scale, at.y);
            assert!(!face.contains(label));
            let pointer = |pos, pressed| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
            };
            let touch = |id, pos, phase| Event::Touch {
                device_id: TouchDeviceId(1), id: TouchId(id), pos, phase, force: None,
            };
            let start = |id, pos| vec![touch(id, pos, TouchPhase::Start),
                Event::PointerMoved(pos), pointer(pos, true)];
            let end = |id, pos| vec![touch(id, pos, TouchPhase::End),
                pointer(pos, false), Event::PointerGone];

            assert_eq!(h.frame_with_events(0.0, None, false, false, start(1, label)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, end(1, label)).2, None);
            h.frame(0.0, None, false, false);

            assert_eq!(h.frame_with_events(0.0, None, false, false, start(2, at)).2, None);
            let mut release = vec![touch(2, label, TouchPhase::Move)];
            release.extend(end(2, at));
            assert_eq!(h.frame_with_events(0.0, None, false, false, release).2, None,
                "a touch that left the face is not a tap, even if its projected release is inside");
            h.frame(0.0, None, false, false);

            assert_eq!(h.frame_with_events(0.0, None, false, false, start(3, at)).2, None);
            h.model.bluetooth_enabled = Some(true);
            assert_eq!(h.frame_with_events(0.0, None, false, false, end(3, at)).2, None,
                "an intervening confirmed readback invalidates the previous touch");
            h.frame(0.0, None, false, false);

            h.visit += 1;
            let tap = vec![Event::PointerMoved(at), pointer(at, true), pointer(at, false)];
            assert_eq!(h.frame_with_events(0.0, None, false, false, tap).2, None,
                "a batched click from the preceding visit cannot hit the new owner");
            h.frame(0.0, None, false, false);

            assert_eq!(h.frame_with_events(0.0, None, false, false, start(4, at)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, end(4, at)).2,
                Some(QuickSettingsSectionIntent::ToggleBluetooth(false)));
            assert_eq!(h.frame(0.0, None, false, false).2, None);
        }
    }


    #[test]
    fn w53_qam_scoped_steps_cannot_follow_reparented_same_name_output_or_mic() {
        use egui::{Event, Key, Modifiers, UiBuilder};
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 500.0));
        let row = Rect::from_min_size(egui::pos2(20.0, 80.0), egui::vec2(420.0, 64.0));
        for (kind, cache_row, icon) in [("volume", "output", QamRowIcon::VolumeSpeaker),
            ("microphone", "microphone", QamRowIcon::Microphone)] {
            for (skip_paint, keyboard) in [(false, false), (true, true)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let scope = QuickSettingsDragScope {account:1,login:2,launch_epoch:3,game:Some(42),
                    launch_revision:4,drawer:5,visit:6,page_visit:7,configure:Some(8),
                    viewport:egui::ViewportId::ROOT,pixels_per_point:1.0f32.to_bits(),bounds:screen};
                let identity_a = (11_u64, 43_u32, 21_u64, "Twin");
                let identity_b = (12_u64, 45_u32, 22_u64, "Twin");
                let endpoint_a = observe_qam_endpoint(&ctx, cache_row, Some(&identity_a)).unwrap();
                let endpoint_b = observe_qam_endpoint(&ctx, cache_row, Some(&identity_b)).unwrap();
                assert_ne!(endpoint_a, endpoint_b);
                let geometry = panel_paint::qam_slider_geometry(row, egui::Rangef::new(row.left()+12.0,row.right()-12.0),icon,1.0);
                let mut frame = |child: u64, target: Option<LevelStepTarget>, delta: i32, stamp: Option<i32>, events: Vec<Event>, render: bool| {
                    let mut result = None;
                    let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,events,..Default::default()}, |ui| {
                        if let Some(stamp)=stamp {
                            let frame=ctx.cumulative_frame_nr();
                            ctx.data_mut(|d|d.insert_temp(Id::new("qam-fresh-game-gain-direction"),(frame,stamp)));
                        }
                        let ui = ui.new_child(UiBuilder::new().id_salt(("same-qam-row-child",child)).max_rect(screen));
                        if render {
                            let f = ctx.cumulative_frame_nr();
                            let (_, stable, fresh) = observe_level_step(&ui,row_id(kind),f,target,true);
                            let proposed = admitted_level_step(&ui,f,fresh,target,50,0,if stable {delta} else {0});
                            result = proposed.map(|value| (target.unwrap().endpoint,value));
                        }
                    });
                    textures.finish(&mut out);
                    result
                };
                let old = LevelStepTarget {scope,endpoint:endpoint_a,geometry,muted:Some(false)};
                let new = LevelStepTarget {scope:QuickSettingsDragScope {visit:scope.visit+1,
                    page_visit:scope.page_visit+1,configure:Some(9),..scope},endpoint:endpoint_b,..old};
                assert_eq!(frame(1,Some(old),0,None,vec![],true),None);
                let key = |pressed,repeat| Event::Key {key:Key::ArrowRight,physical_key:Some(Key::ArrowRight),
                    pressed,repeat,modifiers:Modifiers::NONE};
                let initial = if keyboard {vec![key(true,false)]} else {vec![]};
                assert_eq!(frame(1,Some(old),1,Some(1),initial,true),Some((endpoint_a,55)));
                if skip_paint {
                    assert_eq!(frame(1,None,0,None,vec![],false),None); // closed panel
                }
                // New Ui id with the same logical gain row; the caller's old
                // stock focus and held Step must not choose a replacement.
                assert_eq!(frame(2,Some(new),1,None,vec![],true),None,
                    "first paint of replacement child inherited a stale horizontal step");
                let repeats = if keyboard {vec![key(true,true)]} else {vec![]};
                assert_eq!(frame(2,Some(new),1,None,repeats,true),None);
                assert_eq!(frame(2,Some(new),1,Some(-1),vec![],true),None);
                if keyboard {
                    assert_eq!(frame(2,Some(new),0,None,vec![key(false,false)],true),None);
                    assert_eq!(frame(2,Some(new),1,None,vec![key(true,false)],true),Some((endpoint_b,55)));
                } else {
                    assert_eq!(frame(2,Some(new),1,Some(1),vec![],true),Some((endpoint_b,55)));
                }
                assert_eq!(frame(2,Some(new),1,None,vec![],true),Some((endpoint_b,55)));
            }
        }
    }

    #[test]
    fn w53_qam_reparented_output_request_does_not_own_new_same_label_contact() {
        use egui::UiBuilder;
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(600.0,500.0));
        let row=Rect::from_min_size(egui::pos2(20.0,80.0),egui::vec2(420.0,64.0));
        let geometry=panel_paint::qam_slider_geometry(row,egui::Rangef::new(32.0,428.0),QamRowIcon::VolumeSpeaker,1.0);
        let base_scope=QuickSettingsDragScope {account:1,login:2,launch_epoch:3,game:Some(42),launch_revision:4,
            drawer:5,visit:6,page_visit:7,configure:Some(8),viewport:egui::ViewportId::ROOT,
            pixels_per_point:1.0f32.to_bits(),bounds:screen};
        let named_a=(41_u64,17_u32,59_u64,"Twin");
        let named_b=(44_u64,18_u32,63_u64,"Twin");
        let gen_a=observe_qam_endpoint(&ctx,"output",Some(&named_a)).unwrap();
        let gen_b=observe_qam_endpoint(&ctx,"output",Some(&named_b)).unwrap();
        let mut frame=|id:u8,generation:u64,visit:u64,request:u64,old_receipt:u64| {
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui|{
                let ui=ui.new_child(UiBuilder::new().id_salt(("qam-contact-child",id)).max_rect(screen));
                let key=ui.id().with("qam-quick-level-pointer");
                // The real renderer forms this ticket from an admitted
                // synthetic rail contact. No actual request is submitted.
                let ticket=QamLevelDrag {row:row_id("volume"),endpoint:generation,
                    scope:QuickSettingsDragScope {visit,..base_scope},geometry,contact:QamContact::Mouse,
                    position:geometry.thumb_center(0.75),observed:50,muted:Some(false),
                    request:None,frame:ctx.cumulative_frame_nr()};
                ctx.data_mut(|d|d.insert_temp(key,ticket));
                bind_quick_level_drag(&ui,"volume",request);
                assert_eq!(ctx.data(|d|d.get_temp::<QamLevelDrag>(key)).unwrap().request,Some(request));
                retire_quick_level_drag(&ui,"volume",Some(old_receipt));
                assert_eq!(ctx.data(|d|d.get_temp::<QamLevelDrag>(key)).unwrap().endpoint,generation);
                retire_quick_level_drag(&ui,"microphone",Some(request));
                assert_eq!(ctx.data(|d|d.get_temp::<QamLevelDrag>(key)).unwrap().request,Some(request));
                retire_quick_level_drag(&ui,"volume",Some(request));
                assert!(ctx.data(|d|d.get_temp::<QamLevelDrag>(key)).is_none());
            });
            textures.finish(&mut out);
        };
        frame(1,gen_a,6,100,99);
        frame(2,gen_b,7,101,100); // same label and new child, stale failure cannot retire
        assert!(qam_endpoint_generation(&ctx,"output",Some(&named_a)).is_none());
        assert_eq!(qam_endpoint_generation(&ctx,"output",Some(&named_b)),Some(gen_b));
    }


    #[test]
    fn w53_qam_real_stock_slider_reparent_never_steps_same_name_replacement() {
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(egui::Pos2::ZERO,vec2(800.0,700.0));
        let pane=Rect::from_min_size(egui::pos2(300.0,0.0),vec2(380.0,700.0));
        let model=QuickSettingsSectionsModel {
            brightness_pct:Some(50),can_set_brightness:true,volume_pct:Some(50),
            volume_muted:false,can_set_volume:true,microphone_pct:Some(50),
            airplane_mode:Some(false),wifi_enabled:Some(false),bluetooth_enabled:Some(false),
            night_mode:Some(false),auto_scale_ui:Some(false),
        };
        let mut focus=Focus::default();
        let mut frame=|child:u64,visit:u64,endpoint:u64,step:i32,fresh:bool,render:bool| {
            let mut intent=None;
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),focused:true,..Default::default()}, |ui| {
                if fresh {
                    crate::bigpicture::quick_access::app_volume_target::stamp_gain_direction(&ctx,step);
                }
                let body=ui.new_child(egui::UiBuilder::new().id_salt(("scoped-stock-slider-child",child)).max_rect(pane));
                if render {
                    focus.current=Some(row_id("volume"));
                    focus.begin(&body,None,false);
                    let scope=QuickSettingsDragScope {account:1,login:2,launch_epoch:3,game:Some(42),
                        launch_revision:4,drawer:5,visit,page_visit:visit,configure:Some(visit),
                        viewport:ctx.viewport_id(),pixels_per_point:ctx.pixels_per_point().to_bits(),bounds:screen};
                    (_,intent)=draw_scoped_quick_settings_sections(&body,&mut focus,Some(row_id("volume")),
                        step,pane,screen,20.0,1.0,true,false,Place::Page,&model,
                        QuickSettingsAvailability::default(),QuickSettingsDragTargets {
                            scope:Some(scope),volume:Some(endpoint),..Default::default()
                        });
                    assert!(focus.exists(row_id("volume")));
                }
            });
            textures.finish(&mut out);
            intent
        };
        let old_identity=(101_u64,41_u32,1_u64,"Twin");
        let new_identity=(102_u64,44_u32,2_u64,"Twin");
        let old=observe_qam_endpoint(&ctx,"output",Some(&old_identity)).unwrap();
        assert_eq!(frame(1,1,old,0,false,true),None);
        assert_eq!(frame(1,1,old,1,true,true),Some(QuickSettingsSectionIntent::SetVolume(55)));
        assert_eq!(frame(1,1,old,0,false,false),None);
        let new=observe_qam_endpoint(&ctx,"output",Some(&new_identity)).unwrap();
        assert_ne!(new,old);
        assert_eq!(frame(2,2,new,1,false,true),None);
        assert_eq!(frame(2,2,new,1,false,true),None);
        assert_eq!(frame(2,2,new,1,true,true),Some(QuickSettingsSectionIntent::SetVolume(55)));
        assert_eq!(model.volume_pct,Some(50),"renderer intents never mutate readback");
    }

    #[test]
    fn w41_qam_pad_volume_does_not_step_a_replacement_endpoint() {
        let mut h = RevealHarness::new(true, 280.0, 420.0);
        let volume = row_id("volume");
        let name = "Long synthetic USB-C audio output with the same name after reconnect";
        h.volume_endpoint = observe_qam_endpoint(&h.ctx, "output", Some(&(1_u64, name)));
        h.focus.current = Some(volume);
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(QuickSettingsSectionIntent::SetVolume(57)));
        let old = h.volume_endpoint;
        h.volume_endpoint = observe_qam_endpoint(&h.ctx, "output", Some(&(2_u64, name)));
        assert_ne!(h.volume_endpoint, old);
        assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
        assert_eq!(h.focus.current, Some(volume));
        assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
        h.fresh_direction = Some(1);
        assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(QuickSettingsSectionIntent::SetVolume(57)));
    }

    #[test]
    fn w53_qam_level_repeats_wait_for_fresh_input_after_scope_or_endpoint_change() {
        use QuickSettingsSectionIntent::{SetMicrophone, SetVolume};
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.50] {
                    let mut h = RevealHarness::new(true, 295.0, 420.0);
                    h.scale = scale;
                    h.viewport.max.y = h.viewport.top() + 295.0 * scale;
                    h.volume_endpoint = Some(2);
                    h.microphone_endpoint = Some(3);
                    h.focus.current = Some(row_id("volume"));
                    assert_eq!(h.frame(0.0, None, false, false).2, None);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetVolume(57)));

                    // Same rendered geometry and unchanged logical focus, but
                    // the game drops to the background and the host configures.
                    h.game = None;
                    h.configure = Some(9);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame(0.0, None, false, false).2, None);
                    h.fresh_direction = Some(-1);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None,
                        "a wrong-polarity or previous-frame stamp cannot clear the latch");
                    h.fresh_direction = Some(1);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetVolume(57)));
                    let arrow = |pressed, repeat| egui::Event::Key {
                        key: egui::Key::ArrowRight, physical_key: Some(egui::Key::ArrowRight),
                        pressed, repeat, modifiers: egui::Modifiers::NONE,
                    };
                    // egui derives repeat from its held key set. Start the
                    // real keyboard hold on the old endpoint before replacing it.
                    assert_eq!(h.frame_with_events(0.0, Some(Dir::Right), false, false,
                        vec![arrow(true, false)]).2, Some(SetVolume(57)));
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetVolume(57)));

                    h.volume_endpoint = Some(4);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame_with_events(0.0, Some(Dir::Right), false, false,
                        vec![arrow(true, true)]).2, None);
                    assert_eq!(h.frame_with_events(0.0, None, false, false,
                        vec![arrow(false, false)]).2, None);
                    assert_eq!(h.frame_with_events(0.0, Some(Dir::Right), false, false,
                        vec![arrow(true, false)]).2, Some(SetVolume(57)));
                    assert_eq!(h.frame_with_events(0.0, None, false, false,
                        vec![arrow(false, false)]).2, None);

                    // Mic remains the same logical row across a short
                    // unavailable gap and a new readback for the same face.
                    h.focus.current = Some(row_id("microphone"));
                    h.fresh_direction = Some(1);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetMicrophone(46)));
                    h.availability.microphone_disabled = Some("Unavailable");
                    assert_eq!(h.frame(0.0, None, false, false).2, None);
                    h.availability.microphone_disabled = None;
                    h.microphone_endpoint = Some(5);
                    h.focus.current = Some(row_id("microphone"));
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    h.fresh_direction = Some(1);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetMicrophone(46)));

                    h.model.volume_muted = true;
                    h.focus.current = Some(row_id("volume"));
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None);
                    h.fresh_direction = Some(1);
                    assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(SetVolume(57)));
                }
            });
        }
    }

    #[test]
    fn w53_qam_mic_drag_retires_only_the_failed_request_or_current_rejection() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        use QuickSettingsSectionIntent::SetMicrophone;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.42_f32, 1.50] {
                    for failed_request in [None, Some(12)] {
                        let mut h = RevealHarness::new(true, 295.0, 420.0);
                        h.scale = scale;
                        h.viewport.max.y = h.viewport.top() + 295.0 * scale;
                        h.microphone_endpoint = Some(3);
                        h.focus.current = Some(row_id("microphone"));
                        assert_eq!(h.frame(0.0, None, false, false).2, None);
                        let face = h.focus.focused().expect("real microphone focus face").0;
                        let at = |part: f32| egui::pos2(face.left() + part * face.width(), face.center().y);
                        let touch = |id, pos, phase| Event::Touch {
                            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos, force: None,
                        };
                        let primary = |pos, pressed| Event::PointerButton {
                            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                        };
                        let start = |id, pos| vec![touch(id, pos, TouchPhase::Start),
                            Event::PointerMoved(pos), primary(pos, true)];
                        let move_to = |pos| vec![touch(1, pos, TouchPhase::Move), Event::PointerMoved(pos)];
                        h.bind_level_request = Some(("microphone", 12));
                        assert!(matches!(h.frame_with_events(0.0, None, false, false, start(1, at(0.70))).2,
                            Some(SetMicrophone(_))));
                        // A stale receipt or another row cannot revoke this contact.
                        h.rejected_level = Some(("microphone", Some(11)));
                        assert!(matches!(h.frame_with_events(0.0, None, false, false, move_to(at(0.77))).2,
                            Some(SetMicrophone(_))));
                        h.rejected_level = Some(("volume", Some(12)));
                        assert!(matches!(h.frame_with_events(0.0, None, false, false, move_to(at(0.84))).2,
                            Some(SetMicrophone(_))));

                        // The two production paths call the same exact request
                        // retirement: a terminal failure, or a current stale refusal.
                        h.rejected_level = Some(("microphone", failed_request));
                        assert_eq!(h.frame_with_events(0.0, None, false, false, move_to(at(0.66))).2, None);
                        assert_eq!(h.frame_with_events(0.0, None, false, false, move_to(at(0.73))).2, None);
                        let end = vec![touch(1, at(0.73), TouchPhase::End),
                            primary(at(0.73), false), Event::PointerGone];
                        assert_eq!(h.frame_with_events(0.0, None, false, false, end).2, None);
                        assert!(matches!(h.frame_with_events(0.0, None, false, false, start(2, at(0.81))).2,
                            Some(SetMicrophone(_))));
                    }
                }
            });
        }
    }

    #[test]
    fn w51_qam_step_after_missing_paint_requires_a_new_visible_target() {
        // The input router can still hold the last logical Volume ID while
        // the drawer is not drawn. The exact production renderer must reject
        // that old step even if the new observation has the same display name.
        for scale in [1.42_f32, 1.42 * 1.25, 1.42 * 1.50, 1.42 * 1.30] {
            for replace_endpoint in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let h = RevealHarness::new(true, 280.0, 420.0);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
                let pane = Rect::from_min_size(
                    egui::pos2(300.0, 100.0), vec2(420.0, 280.0 * scale),
                );
                let volume = row_id("volume");
                let mut focus = Focus::default();
                let mut frame = |render: bool, endpoint: Option<u64>, step: i32, fresh: bool| {
                    let mut intent = None;
                    let mut proof = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        if !render { return; }
                        if fresh {
                            crate::bigpicture::quick_access::app_volume_target::stamp_gain_direction(&ctx, step);
                        }
                        focus.current = Some(volume);
                        focus.begin(ui, None, true);
                        let scope = QuickSettingsDragScope {
                            account: 1, login: 2, launch_epoch: 3, game: Some(4),
                            launch_revision: 5, drawer: 6, visit: 1, page_visit: 7,
                            configure: Some(8), viewport: ctx.viewport_id(),
                            pixels_per_point: ctx.pixels_per_point().to_bits(), bounds: pane,
                        };
                        (_, intent) = draw_scoped_quick_settings_sections(
                            ui, &mut focus, Some(volume), step, pane, pane, pane.top(),
                            scale, true, false, Place::Page, &h.model, h.availability,
                            QuickSettingsDragTargets {
                                scope: Some(scope), volume: endpoint, ..Default::default()
                            },
                        );
                        assert!(focus.exists(volume));
                        proof = painted_level(&ctx, "volume").map(|p| p.endpoint);
                    });
                    textures.finish(&mut out);
                    (intent, proof)
                };
                let name = "Same synthetic USB-C output name";
                let old = observe_qam_endpoint(&ctx, "output", Some(&(1_u64, name)));
                assert!(old.is_some());
                assert_eq!(frame(true, old, 0, false), (None, old));
                assert_eq!(frame(true, old, 1, false),
                    (Some(QuickSettingsSectionIntent::SetVolume(57)), old));

                // The whole QAM renderer misses a frame; there is no new slider
                // paint, even though the supplied logical step item survives.
                assert_eq!(frame(false, old, 0, false), (None, None));
                let current = if replace_endpoint {
                    assert_eq!(observe_qam_endpoint::<(u64, &str)>(&ctx, "output", None), None);
                    let new = observe_qam_endpoint(&ctx, "output", Some(&(2_u64, name)));
                    assert_ne!(new, old);
                    new
                } else {
                    old
                };
                assert!(current.is_some());
                assert_eq!(frame(true, current, 1, false), (None, current),
                    "returning paint cannot spend a step routed from the retired row");
                assert_eq!(frame(true, current, 1, false), (None, current));
                assert_eq!(frame(true, current, 1, true),
                    (Some(QuickSettingsSectionIntent::SetVolume(57)), current),
                    "the freshly observed visible endpoint remains adjustable");
            }
        }
    }

    #[test]
    fn w41_qam_auto_scale_reaches_bottom_after_full_visible_landing() {
        for scale in [1.42 * 0.85, 1.42_f32, 1.42 * 1.25, 1.42 * 1.50] {
            let mut h = RevealHarness::new(true, 261.05, 440.0);
            h.scale = scale;
            h.viewport.max.y = h.viewport.top() + 261.05 * scale;
            h.availability.auto_scale_disabled = None;
            let night = row_id("night-mode");
            let auto = row_id("auto-scale-ui");
            h.focus.current = Some(night);
            assert_eq!(h.frame(185.0, None, false, false).2, None);
            assert!(h.focus.exists(night));
            assert!(!h.focus.exists(auto));

            let pointer = h.viewport.min + vec2(4.0, 4.0);
            assert_eq!(h.frame_with_events(185.0, None, false, false,
                vec![egui::Event::PointerMoved(pointer)]).2, None);
            let (offer, settled, intent) = h.frame_with_events(185.0, Some(Dir::Down), true, false,
                vec![egui::Event::PointerMoved(pointer + vec2(8.0, 0.0))]);
            let (id, last_row) = offer.expect("hover motion cannot skip the last controller row");
            assert_eq!((id, settled, intent), (auto, false, None));
            let bottom_css = last_row.bottom() / scale - 261.05;
            assert_eq!(h.frame(bottom_css - 6.0, None, true, false).0.map(|(id, _)| id), Some(auto));
            assert!(!h.focus.exists(auto));
            assert_eq!(h.frame(bottom_css + 2.0, None, true, false), (None, true, None));
            assert_eq!(h.focus.current, Some(auto));
            assert!(h.viewport.contains_rect(h.focus.focused().unwrap().0));
            assert_eq!(h.frame(bottom_css + 2.0, None, true, false).2,
                Some(QuickSettingsSectionIntent::ToggleAutoScaleUi));
        }
    }

    #[test]
    fn m46a_readonly_radio_help_distinguishes_missing_readback() {
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                let label = t!("Wi-Fi");
                let guard = t!("Wi-Fi changes blocked while SSH is active");
                for on in [Some(true), Some(false)] {
                    assert_eq!(radio_ssh_help_text(label, on), format!("{label}: {guard}"));
                }
                assert_eq!(radio_ssh_help_text(label, None), format!("{label}: {} · {guard}", t!("Unknown")));
            });
        }
    }

    #[test]
    fn m43p_qam_ssh_guard_preserves_stock_layout_and_paints_only_on_readonly_focus() {
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                let reason = t!("Wi-Fi changes blocked while SSH is active");
                let wifi = row_id("system-wifi");
                let help = radio_ssh_help_id(wifi);
                let mut h = RevealHarness::new(true, 580.0, 420.0);
                h.model.wifi_enabled = Some(true);
                h.availability.airplane_disabled = Some(reason);
                h.availability.wifi_disabled = Some(reason);
                h.availability.bluetooth_disabled = None;
                h.availability.auto_scale_disabled = None;
                let ctx = h.ctx.clone();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
                for (width, s) in [(380.0, 1.0), (300.0, 1.42), (165.0, 1.5)] {
                    let pane = Rect::from_min_size(Pos2::new(300.0, 100.0), vec2(width, 850.0));
                    for (current, active, guarded, expected) in [
                        (Some(row_id("brightness")), true, true, false),
                        (Some(help), true, true, true),
                        (Some(help), false, true, false),
                        (Some(help), true, false, false),
                    ] {
                        let stock = QuickSettingsAvailability {
                            airplane_disabled: None, wifi_disabled: None, ..h.availability
                        };
                        let availability = if guarded { h.availability } else { stock };
                        let mut focus = Focus::default();
                        focus.current = current;
                        let mut end = None;
                        let mut geometries = None;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                            let span = panel_paint::qam_content_span(pane, s);
                            let layout = |a| QuickRowsLayout::measured(ui.painter(), pane, span,
                                pane.top(), s, &h.model, a, quick_level_reasons(&h.model, a));
                            let reference = layout(stock);
                            let actual = layout(availability);
                            geometries = Some((
                                actual.notes.is_empty(),
                                [3, 4, 5, 6, 7].map(|i| actual.rows[i].map(|row| row.rect)),
                                [3, 4, 5, 6, 7].map(|i| reference.rows[i].map(|row| row.rect)),
                                [3, 4].map(|i| actual.rows[i].is_some_and(|row| row.enabled)),
                            ));
                            focus.begin(ui, None, true);
                            end = Some(draw_quick_settings_sections_with_availability(ui, &mut focus, None, 0,
                                pane, pane, pane.top(), s, active, false, Place::Page, &h.model, availability));
                        });
                        h.textures.finish(&mut out);
                        let (notes_empty, rows, stock_rows, writable) = geometries.unwrap();
                        assert!(notes_empty);
                        assert_eq!(rows, stock_rows);
                        assert_eq!(writable, [!guarded; 2]);
                        assert_eq!(end.unwrap().1, None);
                        assert_eq!(focus.exists(help), guarded && active);
                        assert_eq!(focus.exists(wifi), !guarded && active);
                        let descriptions: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) if text.galley.text().contains(reason) => Some((shape, text)),
                            _ => None,
                        }).collect();
                        assert!(!out.shapes.iter().any(|shape| matches!(&shape.shape,
                            egui::Shape::Text(t) if t.galley.text() == "?")),
                            "no detached guard glyph in the scrollbar gutter");
                        assert_eq!(descriptions.len(), usize::from(expected));
                        if let Some((shape, text)) = descriptions.first() {
                            assert_eq!(text.galley.text(), format!("{}: {reason}", t!("Wi-Fi")));
                            assert!(!text.galley.elided);
                            let ink = Rect::from_min_size(text.pos, text.galley.size());
                            assert!(shape.clip_rect.expand(1.0).contains_rect(ink));
                            assert!(pane.contains_rect(shape.clip_rect));
                            if width == 165.0 { assert!(text.galley.rows.len() > 1); }
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn w53_qam_bt_expanded_keeps_focus_across_manual_scroll_and_toggle_reflow() {
        for language in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(language, || {
                for scale in [1.0,1.5,2.0] {
                    let mut h=RevealHarness::new(true,170.,(320.0_f32*scale).min(600.));
                    h.scale=scale;
                    h.viewport=Rect::from_min_size(egui::pos2(300.,100.),vec2((320.0_f32*scale).min(600.),170.*scale));
                    ui::install_fonts(&h.ctx);
                    h.model.wifi_enabled=Some(true);
                    h.model.bluetooth_enabled=Some(true);
                    h.availability.bluetooth_disabled=None;
                    h.availability.bluetooth_navigation_available=true;
                    let guard=t!("Wi-Fi changes blocked while SSH is active");
                    h.availability.wifi_disabled=Some(guard);
                    h.availability.airplane_disabled=Some(guard);
                    let bt=row_id("system-bluetooth");
                    let view=h.viewport;
                    let span=panel_paint::qam_content_span(view,scale);
                    let mut on_rows=[None;12];
                    let mut off_rows=[None;12];
                    let mut out=h.ctx.run_ui(egui::RawInput::default(),|ui| {
                        let on=QuickRowsLayout::measured(ui.painter(),view,span,view.top(),scale,&h.model,
                            h.availability,quick_level_reasons(&h.model,h.availability));
                        let mut off=h.model;
                        off.bluetooth_enabled=Some(false);
                        let off=QuickRowsLayout::measured(ui.painter(),view,span,view.top(),scale,&off,
                            h.availability,quick_level_reasons(&off,h.availability));
                        on_rows=on.rows; off_rows=off.rows;
                    });
                    h.textures.finish(&mut out);
                    for (index,entry) in [(8,BluetoothSettingsEntry::AddDevice),(9,BluetoothSettingsEntry::Options)] {
                        let id=entry.id();
                        let row=on_rows[index].unwrap().rect;
                        let scroll=(row.top()-view.top())/scale-20.;
                        h.focus.current=Some(id);
                        assert_eq!(h.frame(scroll,None,false,false).2,None);
                        assert!(h.focus.exists(id));
                        assert_eq!(h.frame(scroll,None,true,true).2,None);
                        assert!(h.focus.exists(id));
                        assert_eq!(h.focus.current,Some(id));
                        // An actual focus loss must not leave this visible action
                        // unregistered or let its simultaneous A navigate.
                        assert_eq!(h.frame_with_events(scroll,None,true,false,
                            vec![egui::Event::WindowFocused(false)]).2,None);
                        assert!(h.focus.exists(id));
                        assert_eq!(h.focus.current,Some(id));
                        assert_eq!(h.frame_with_events(scroll,None,false,false,
                            vec![egui::Event::WindowFocused(true)]).2,None);
                    }
                    for changes_radio in [true, false] {
                        for (was_expanded, old_rect) in [(false, off_rows[5].unwrap().rect),
                            (true, on_rows[5].unwrap().rect)]
                        {
                            // Expanding shifts the switch up; collapsing shifts
                            // it down. The same layout change can come from the
                            // navigation capability alone with the radio still On.
                            let scroll = if was_expanded {
                                (old_rect.bottom() - view.top()) / scale - 170. + 8.
                            } else { (old_rect.top() - view.top()) / scale - 8. };
                            h.model.bluetooth_enabled = Some(!changes_radio || was_expanded);
                            h.availability.bluetooth_navigation_available = changes_radio || was_expanded;
                            h.focus.current = Some(bt);
                            assert_eq!(h.frame(scroll, None, false, false).2, None);
                            assert!(h.focus.exists(bt) && h.focus.current == Some(bt));
                            if changes_radio {
                                h.model.bluetooth_enabled = Some(!was_expanded);
                            } else {
                                h.availability.bluetooth_navigation_available = !was_expanded;
                            }
                            let (offer, settled, intent) = h.frame(scroll, None, true, false);
                            let (id, target) = offer.expect("same scoped Bluetooth row reflow offer");
                            assert_eq!((id, settled, intent), (bt, false, None));
                            assert_eq!(h.focus.current, Some(bt));
                            let adjusted = if was_expanded {
                                (target.bottom() - view.height()) / scale + 4.
                            } else { target.top() / scale - 4. };
                            assert_eq!(h.frame(adjusted, None, true, false), (None, true, None));
                            assert!(h.focus.exists(bt) && h.focus.current == Some(bt));
                            assert!(!h.focus.exists(row_id("system-airplane")));
                            assert!(!h.focus.exists(row_id("system-wifi")));
                            // A distinct fresh edge eventually toggles only the
                            // observed radio bit, not a guarded or adjacent row.
                            assert_eq!(h.frame(adjusted, None, false, false).2, None);
                            assert_eq!(h.frame(adjusted, None, true, false).2,
                                Some(QuickSettingsSectionIntent::ToggleBluetooth(changes_radio && was_expanded)));
                        }
                    }
                }
            });
        }
    }
    #[test]
    fn m27i_qam_expanded_radio_rows_keep_guard_and_reach_auto_scale_at_uiw107_geometry() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
            let guard = t!("Wi-Fi changes blocked while SSH is active");
            let mut h = RevealHarness::new(true, 590.0, 425.0);
            h.model.wifi_enabled = Some(true);
            h.model.bluetooth_enabled = Some(true);
            h.availability.airplane_disabled = Some(guard);
            h.availability.wifi_disabled = Some(guard);
            h.availability.bluetooth_disabled = None;
            h.availability.bluetooth_navigation_available = true;
            h.availability.auto_scale_disabled = None;
            let [add, options] = [BluetoothSettingsEntry::AddDevice, BluetoothSettingsEntry::Options];
            let night = row_id("night-mode");
            let auto = row_id("auto-scale-ui");
            for (scale, width) in [(1.0, 300.0), (1.42, 425.0), (1.42 * 1.30, 425.0), (1.5, 235.0)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let pane = Rect::from_min_max(egui::pos2(1920.0 - width, 57.0), egui::pos2(1920.0, 1021.0));
                    let viewport = Rect::from_min_max(pane.min, egui::pos2(pane.right(),
                        pane.bottom() - panel_paint::BOTTOM_SAFE_PAD_CSS * scale));
                    let span = panel_paint::qam_content_span(pane, scale);
                    let start = pane.top() + panel_paint::BODY_TOP_CSS * scale;
                    let measure = |model: &QuickSettingsSectionsModel| QuickRowsLayout::measured(
                        ui.painter(), pane, span, start, scale, model, h.availability,
                        quick_level_reasons(model, h.availability));
                    let on = measure(&h.model);
                    let mut model_off = h.model;
                    model_off.bluetooth_enabled = Some(false);
                    let off = measure(&model_off);
                    assert!(off.rows[8].is_none() && off.rows[9].is_none());
                    // The public official BT-off scene has neither these
                    // navigation links nor a platform-specific SSH warning.
                    // Keep its original geometry as an independent fixture.
                    let stock_availability = QuickSettingsAvailability {
                        airplane_disabled: None, wifi_disabled: None, ..h.availability
                    };
                    let stock = QuickRowsLayout::measured(ui.painter(), pane, span, start, scale,
                        &model_off, stock_availability, quick_level_reasons(&model_off, stock_availability));
                    assert!(stock.notes.is_empty());
                    let stock_auto = stock.rows[7].unwrap().rect;
                    assert!(((stock_auto.top() - pane.top()) / scale - 558.0).abs() < 0.01);
                    assert!((stock_auto.height() / scale - panel_paint::TOGGLE_ROW_HEIGHT_CSS).abs() < 0.01);
                    assert!((off.headers[1].top() - off.rows[0].unwrap().rect.bottom()
                        - panel_paint::SECTION_GAP_CSS * scale).abs() < 0.01);
                    assert!((on.headers[1].top() - on.rows[0].unwrap().rect.bottom()
                        - panel_paint::QUICK_EXPANDED_SECTION_GAP_CSS * scale).abs() < 0.01);
                    for (section, last) in [(2, 2), (3, 6)] {
                        let gap = on.headers[section].top() - on.rows[last].unwrap().rect.bottom();
                        assert!((gap - panel_paint::SECTION_GAP_CSS * scale).abs() < 0.01,
                            "later headers keep the stock section spacing under expansion");
                    }
                    for idx in [8, 9] {
                        let r = on.rows[idx].unwrap();
                        assert!(r.enabled);
                        assert!((r.rect.height() - panel_paint::QUICK_BT_NAV_ROW_HEIGHT_CSS * scale).abs() < 0.01);
                        assert_eq!(r.rect.width(), pane.width());
                    }
                    assert!(on.notes.is_empty() && off.notes.is_empty());
                    assert_eq!(on.ssh_help, [true, true]);
                    for index in [5, 6, 7] {
                        assert_eq!(off.rows[index].unwrap().rect, stock.rows[index].unwrap().rect);
                    }
                    assert_eq!(off.end, stock.end);
                    assert_eq!(on.neighbor(add.id(), Dir::Up, viewport).unwrap().id, row_id("system-bluetooth"));
                    assert!(!on.rows[3].unwrap().enabled && !on.rows[4].unwrap().enabled);
                    assert_eq!(on.neighbor(add.id(), Dir::Down, viewport).unwrap().id, options.id());
                    assert_eq!(on.neighbor(options.id(), Dir::Down, viewport).unwrap().id, night);
                    assert_eq!(on.neighbor(night, Dir::Down, viewport).unwrap().id, auto);
                    assert_eq!(on.neighbor(auto, Dir::Up, viewport).unwrap().id, night);
                    let row = on.rows[7].unwrap().rect;
                    if (scale - 1.42_f32).abs() < 0.001 {
                        assert!(viewport.contains_rect(row), "ordinary UIW107 full-width Auto row fits above footer");
                    }
                    // Zoomed/narrow layouts may scroll; their actual Auto row
                    // remains the reveal target, not a clipped or hidden item.
                    assert!(row.height() <= viewport.height());
                    assert!(on.end >= row.bottom());
                });
                textures.finish(&mut out);
            }

            // Real focus reveal at a short, enlarged viewport. A coalesced A
            // during scroll must not trigger the Auto action or radio writes.
            h.scale = 1.5;
            h.viewport = Rect::from_min_size(egui::pos2(300.0, 100.0), vec2(300.0, 210.0 * h.scale));
            ui::install_fonts(&h.ctx);
            let mut night_top = 0.0;
            let mut out = h.ctx.run_ui(egui::RawInput::default(), |ui| {
                let span = panel_paint::qam_content_span(h.viewport, h.scale);
                let layout = QuickRowsLayout::measured(ui.painter(), h.viewport, span, h.viewport.top(),
                    h.scale, &h.model, h.availability, quick_level_reasons(&h.model, h.availability));
                night_top = (layout.rows[6].unwrap().rect.top() - h.viewport.top()) / h.scale;
            });
            h.textures.finish(&mut out);
            let scroll = (night_top - 150.0).max(0.0);
            h.focus.current = Some(night);
            assert_eq!(h.frame(scroll, None, false, false).2, None);
            assert!(h.focus.exists(night));
            assert!(!h.focus.exists(auto));
            let (offer, settled, intent) = h.frame(scroll, Some(Dir::Down), true, false);
            let (id, target) = offer.expect("expanded radio page still reveals the Auto row");
            assert_eq!((id, settled, intent), (auto, false, None));
            let bottom_scroll = (target.bottom() - h.viewport.height()) / h.scale + 2.0;
            assert_eq!(h.frame(bottom_scroll, None, true, false), (None, true, None));
            assert_eq!(h.focus.current, Some(auto));
        });
    }

    #[test]
    fn w52_qam_guard_reflow_keeps_readonly_notes_out_of_navigation_at_150_percent() {
        let mut h = RevealHarness::new(true, 210.0, 220.0);
        h.scale = 1.5;
        h.viewport.max.y = h.viewport.top() + 210.0 * h.scale;
        let guard = t!("Wi-Fi changes blocked while SSH is active");
        let ctx = h.ctx.clone();
        ui::install_fonts(&ctx);
        h.availability.airplane_disabled = Some(guard);
        h.availability.wifi_disabled = Some(t!("Airplane mode"));
        h.availability.bluetooth_disabled = None;
        h.availability.auto_scale_disabled = None;
        let pane = h.viewport;
        let s = h.scale;
        let mut measure = |availability| {
            let mut measured = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let span = panel_paint::qam_content_span(pane, s);
                measured = Some(QuickRowsLayout::measured(
                    ui.painter(), pane, span, pane.top(), s, &h.model, availability,
                    quick_level_reasons(&h.model, availability),
                ));
            });
            h.textures.finish(&mut out);
            measured.unwrap()
        };
        let guarded = measure(h.availability);
        assert_eq!(guarded.ssh_help, [true, false]);
        assert_eq!(guarded.notes.len(), 1);
        let (rect, galley) = &guarded.notes[0];
        assert_eq!(galley.text(), format!("{}: {}", t!("Wi-Fi"), t!("Airplane mode")));
        assert!(rect.top() >= guarded.rows[4].unwrap().rect.bottom());
        assert!(rect.bottom() <= guarded.rows[5].unwrap().rect.top());
        assert!(!galley.elided && galley.size().x <= rect.width() + 1.0);
        let night = row_id("night-mode");
        let auto = row_id("auto-scale-ui");
        let wifi = row_id("system-wifi");
        let help = radio_ssh_help_id(row_id("system-airplane"));
        assert_eq!(guarded.neighbor(row_id("system-bluetooth"), Dir::Up, pane).unwrap().id, help);
        assert_eq!(guarded.neighbor(help, Dir::Up, pane).unwrap().id, row_id("microphone"));
        let y_for = |row: Rect| (row.top() - pane.top()) / s - 15.0;
        let radio_scroll = y_for(guarded.rows[4].unwrap().rect);
        h.focus.current = Some(wifi);
        assert_eq!(h.frame(radio_scroll, None, true, false).2, None);
        assert!(!h.focus.exists(wifi));

        let night_scroll = y_for(guarded.rows[6].unwrap().rect);
        // Align near the end of the night row, so Auto must be revealed.
        let night_scroll = night_scroll - 143.0;
        h.focus.current = Some(night);
        assert_eq!(h.frame(night_scroll, None, false, false).2, None);
        assert!(h.focus.exists(night));
        assert!(!h.focus.exists(auto));
        let (offer, settled, intent) = h.frame(night_scroll, Some(Dir::Down), true, false);
        let (id, target) = offer.expect("last row is a real scroll target past the notes");
        assert_eq!((id, settled, intent), (auto, false, None));
        let bottom_scroll = (target.bottom() - pane.height()) / s + 2.0;
        assert_eq!(h.frame(bottom_scroll, None, true, false), (None, true, None));
        assert_eq!(h.focus.current, Some(auto));
        assert_eq!(h.frame(bottom_scroll, None, true, false).2,
            Some(QuickSettingsSectionIntent::ToggleAutoScaleUi));

        // Existing focused-row registration comes back only after a live readback.
        h.availability.wifi_disabled = None;
        h.model.wifi_enabled = Some(true);
        h.focus.current = Some(wifi);
        assert_eq!(h.frame(radio_scroll, None, false, false).2, None);
        assert!(h.focus.exists(wifi));
        assert_eq!(h.frame(radio_scroll, None, true, false).2,
            Some(QuickSettingsSectionIntent::ToggleWifi(false)));
    }

    #[test]
    fn w48_qam_native_audio_continuation_is_below_default_fold_and_scrolls_in_content_space() {
        for (width_css, height_css, stock_css, s) in [
            (268.0, 618.5, 552.0, 1.42_f32),
            (142.0, 355.0, 586.0, 1.42 * 1.3),
            (226.0, 650.0, 554.0, 1.42 * 1.5),
        ] {
            let v = Rect::from_min_size(egui::pos2(100.0, 100.0),
                vec2(width_css * s, height_css * s));
            let span = egui::Rangef::new(v.left(), v.right());
            let end = v.top() + stock_css * s;
            let (header, output_top) = native_audio_continuation(span, v, end, 0.0, s).unwrap();
            assert!(header.top() >= v.bottom());
            assert!(output_top > header.bottom());
            assert!(rail::visible_whole_row(header, v, v, false).is_none());
            let scroll = output_top + 116.0 * s - v.bottom();
            let (revealed_header, revealed_top) =
                native_audio_continuation(span, v, end - scroll, scroll, s).unwrap();
            assert!((revealed_header.top() + scroll - header.top()).abs() < 0.01);
            assert!((revealed_top + scroll - output_top).abs() < 0.01);
            let output = Rect::from_min_size(egui::pos2(span.min, revealed_top),
                vec2(span.span(), 88.0 * s));
            assert!(v.contains_rect(output));
            assert!(rail::visible_whole_row(revealed_header, v, v, false).is_some());
        }
    }

    #[test]
    fn w48_qam_up_from_audio_reveals_auto_before_new_confirm() {
        let mut h = RevealHarness::new(true, 261.05, 300.0);
        h.native_output = true;
        h.availability.auto_scale_disabled = None;
        let auto = row_id("auto-scale-ui");
        let audio = row_id("system-output");
        h.focus.current = Some(audio);
        assert_eq!(h.frame(550.0, None, false, false), (None, false, None));
        assert!(h.focus.exists(audio));
        assert!(!h.focus.exists(auto));
        let (offer, settled, intent) = h.frame(550.0, Some(Dir::Up), true, false);
        let (id, rect) = offer.expect("clipped stock neighbour must be revealed");
        assert_eq!((id, settled, intent), (auto, false, None));
        assert_eq!(h.focus.current, Some(audio));
        let scroll_css = rect.top() / h.scale - 8.0;
        assert_eq!(h.frame(scroll_css, None, true, false), (None, true, None));
        assert_eq!(h.focus.current, Some(auto));
        assert_eq!(h.frame(scroll_css, None, true, false).2,
            Some(QuickSettingsSectionIntent::ToggleAutoScaleUi));
    }

    #[test]
    fn w21_qam_neighbor_no_mic_and_disabled_rows_choose_first_available() {
        let mut h = RevealHarness::new(false, 261.05, 150.0);
        h.availability.wifi_disabled = None;
        let volume = row_id("volume");
        let wifi = row_id("system-wifi");
        h.focus.current = Some(volume);
        h.frame(0.0, None, false, false);
        assert!(!h.focus.exists(row_id("microphone")));
        let queued = h.frame(0.0, Some(Dir::Down), true, false);
        assert_eq!((queued.0.map(|(id, _)| id), queued.1, queued.2), (Some(wifi), false, None));
        assert_eq!(h.frame(60.0, None, false, false), (None, true, None));
        assert_eq!(h.focus.current, Some(wifi));
        assert!(!h.focus.exists(row_id("system-airplane")));

        // An unknown live value cannot be offered as a neighbor just because
        // the hardware row exists. A known read-only level retains its focus.
        h.model.volume_pct = None;
        h.model.wifi_enabled = None;
        h.model.can_set_brightness = false;
        let span = egui::Rangef::new(h.viewport.left(), h.viewport.right());
        let layout = QuickRowsLayout::new(h.viewport, span, h.viewport.top(), h.scale,
            &h.model, h.availability);
        assert!(layout.rows[0].is_some_and(|row| row.enabled));
        assert!(!layout.rows[1].unwrap().enabled && !layout.rows[4].unwrap().enabled);
        assert_eq!(layout.neighbor(row_id("brightness"), Dir::Down, h.viewport).map(|row| row.id),
            Some(row_id("night-mode")));

        let narrow = RevealHarness::new(true, 38.0, 150.0);
        let span = egui::Rangef::new(narrow.viewport.left(), narrow.viewport.right());
        let layout = QuickRowsLayout::new(narrow.viewport, span, narrow.viewport.top(), narrow.scale,
            &narrow.model, narrow.availability);
        assert!(layout.neighbor(row_id("microphone"), Dir::Down, narrow.viewport).is_none());
    }

    #[test]
    fn w21_qam_neighbor_manual_scroll_visit_and_tab_retire_unpainted_offer() {
        for reason in ["manual", "visit", "tab"] {
            let mut h = RevealHarness::new(true, 261.05, 300.0);
            let mic = row_id("microphone");
            h.focus.current = Some(mic);
            h.frame(0.0, None, false, false);
            assert!(h.frame(0.0, Some(Dir::Down), true, false).0.is_some());
            if reason == "visit" { h.visit += 1; }
            if reason == "tab" { h.tab = Id::new("w21-different-tab"); }
            assert_eq!(h.frame(185.0, None, false, reason == "manual"), (None, false, None));
            assert!(!row_reveal_focus_committed(&h.ctx));
        }
    }

    #[test]
    fn w120_mt39_live_quick_settings_knobs_keep_independent_focus_and_step_geometry() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let mut focus = Focus::default();
        let mut sample = |time, row, can_set, step| {
            let mut intent = None;
            let model = QuickSettingsSectionsModel {
                brightness_pct: Some(50), can_set_brightness: can_set, volume_pct: Some(50),
                volume_muted: false, can_set_volume: true, microphone_pct: Some(50),
                airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
                night_mode: Some(false), auto_scale_ui: Some(false),
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time),
                ..Default::default() }, |ui| {
                focus.current = Some(row_id(row));
                focus.begin(ui, None, true);
                let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 800.0));
                (_, intent) = draw_quick_settings_sections(ui, &mut focus, Some(row_id(row)), step,
                    pane, screen, 20.0, 1.0, true, false, Place::Page, &model);
            });
            textures.finish(&mut out);
            let knobs: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Circle(c) if c.fill == egui::Color32::WHITE && c.center.x > 400.0
                    && c.center.x < 520.0 && c.radius >= 12.0 => Some((c.center, c.radius)),
                _ => None,
            }).collect();
            assert_eq!(knobs.len(), 3);
            (knobs, intent)
        };
        let (rest, _) = sample(0.0, "system-wifi", true, 0);
        let (bright, step) = sample(0.01, "brightness", true, 1);
        assert!(matches!(step, Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(55)))));
        assert_eq!(rest[0].0, bright[0].0);
        assert!((bright[0].1 / rest[0].1 - 1.4).abs() < 0.001);
        assert_eq!(rest[1..], bright[1..]);
        let (mid, _) = sample(0.11, "brightness", true, 0);
        assert!(mid[0].1 > rest[0].1 && mid[0].1 < bright[0].1);
        let (volume, _) = sample(0.12, "volume", true, 0);
        assert_eq!(volume[0], rest[0]);
        assert_eq!(volume[1].1, bright[0].1);
        assert_eq!(sample(0.33, "volume", true, 0).0, rest);
        let (disabled, step) = sample(0.34, "brightness", false, 1);
        assert_eq!(disabled, rest);
        assert!(step.is_none());
    }

    #[test]
    fn w52_qam_level_reasons_wrap_in_the_scroll_body_without_gaining_input() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let long = "Aucun accès au rétroéclairage · 回复尚未确认，请稍后重试";
        for s in [1.0_f32, 1.25, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(114.0 * s, 650.0 * s));
            let model = QuickSettingsSectionsModel {
                brightness_pct: None, can_set_brightness: true,
                volume_pct: Some(50), volume_muted: false, can_set_volume: false,
                microphone_pct: Some(60), airplane_mode: Some(false),
                wifi_enabled: Some(false), bluetooth_enabled: Some(false),
                night_mode: Some(false), auto_scale_ui: Some(false),
            };
            let avail = QuickSettingsAvailability {
                brightness_disabled: Some(long), microphone_disabled: Some(t!("Read-only")),
                ..Default::default()
            };
            let reasons = quick_level_reasons(&model, avail);
            let [brightness, audio, _, _] = quick_reason_notes(&model, avail, reasons);
            assert_eq!(brightness, vec![format!("{}: {long}", t!("Brightness"))]);
            assert_eq!(audio, vec![format!("{} / {}: {}", t!("Volume"), t!("Microphone"), t!("Read-only"))]);

            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let span = panel_paint::qam_content_span(pane, s);
                let layout = QuickRowsLayout::with_notes(
                    pane, span, pane.top(), s, &model, avail,
                    quick_reason_notes(&model, avail, reasons).map(|notes| notes.iter()
                        .map(|note| quick_reason_galley(ui.painter(), span, s, note)).collect()),
                    [None, None],
                );
                let (light_rect, light) = &layout.notes[0];
                let (audio_rect, audio_reason) = &layout.notes[1];
                assert_eq!(light.text(), brightness[0]);
                assert_eq!(audio_reason.text(), audio[0]);
                assert!(light.rows.len() > 1);
                assert!(light_rect.top() >= layout.rows[0].unwrap().rect.bottom());
                assert!(light_rect.bottom() <= layout.headers[1].top());
                assert!(audio_rect.top() >= layout.rows[2].unwrap().rect.bottom());
                assert!(audio_rect.bottom() <= layout.headers[2].top());

                let volume = row_id("volume");
                let mut focus = Focus::default();
                focus.current = Some(volume);
                focus.begin(ui, None, true);
                let (_, intent) = draw_quick_settings_sections_with_availability(
                    ui, &mut focus, Some(volume), -1, pane, pane, pane.top(), s, true,
                    false, Place::Page, &model, avail,
                );
                assert!(focus.exists(volume) && !focus.was_steppable(volume));
                assert!(!focus.exists(row_id("brightness")) && intent.is_none());
            });
            textures.finish(&mut out);
            assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.text() == brightness[0])));
        }
    }

    #[test]
    fn w52_qam_mic_pending_keeps_stock_rail_without_focus_and_retires_old_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        for s in [1.0, 1.25, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 800.0));
            let pane = Rect::from_min_size(egui::pos2(420.0, 20.0), vec2(440.0, 760.0));
            let model = QuickSettingsSectionsModel {
                brightness_pct: Some(40), can_set_brightness: true, volume_pct: Some(50),
                volume_muted: false, can_set_volume: true, microphone_pct: Some(41),
                airplane_mode: Some(false), wifi_enabled: Some(false), bluetooth_enabled: Some(false),
                night_mode: Some(false), auto_scale_ui: Some(false),
            };
            let pending = QuickSettingsSectionsModel { microphone_pct: None, ..model };
            let ready = QuickSettingsAvailability::default();
            let waiting = QuickSettingsAvailability { microphone_placeholder: true,
                microphone_disabled: Some(t!("Loading…")), ..ready };
            let span = panel_paint::qam_content_span(pane, s);
            let live_layout = QuickRowsLayout::new(pane, span, pane.top(), s, &model, ready);
            let waiting_layout = QuickRowsLayout::new(pane, span, pane.top(), s, &pending, waiting);
            let absent_layout = QuickRowsLayout::new(pane, span, pane.top(), s, &pending, ready);
            assert_eq!(live_layout.rows[2].unwrap().rect, waiting_layout.rows[2].unwrap().rect);
            assert_eq!(live_layout.headers[2], waiting_layout.headers[2]);
            assert!(!waiting_layout.rows[2].unwrap().enabled);
            assert!(absent_layout.rows[2].is_none());
            assert!(absent_layout.headers[2].top() < waiting_layout.headers[2].top());
            let geometry = panel_paint::qam_slider_geometry(live_layout.rows[2].unwrap().rect,
                span, QamRowIcon::Microphone, s);
            let point = geometry.thumb_center(0.8);
            assert!(geometry.is_adjustable());
            assert!((geometry.fraction_at(point.x) - 0.8).abs() < 0.001);
            assert!(geometry.contains(point, 0.41, 1.0));
            let touch = |phase, pos| Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1),
                phase, pos, force: None };
            let primary = |pressed, pos| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let id = row_id("microphone");
            let mut focus = Focus::default();
            let mut time = 0.0;
            let mut frame = |m: &QuickSettingsSectionsModel, avail: QuickSettingsAvailability<'_>,
                endpoint: Option<u64>, events: Vec<Event>, step: i32| {
                time += 0.025;
                let mut result = (None, false, false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                    time: Some(time), focused: true, events, ..Default::default() }, |ui| {
                    // Deliberately challenge the old logical focus even when unreadable.
                    focus.current = Some(id);
                    focus.begin(ui, None, false);
                    let scope = QuickSettingsDragScope {
                        account: 1, login: 1, launch_epoch: 1, game: None,
                        launch_revision: 0, drawer: 1, visit: 1, page_visit: 1,
                        configure: Some(1), viewport: ui.ctx().viewport_id(),
                        pixels_per_point: ui.ctx().pixels_per_point().to_bits(), bounds: pane,
                    };
                    let (_, action) = draw_scoped_quick_settings_sections(ui, &mut focus,
                        Some(id), step, pane, pane, pane.top(), s, true, false, Place::Page,
                        m, avail, QuickSettingsDragTargets { scope: Some(scope), microphone: endpoint,
                            ..Default::default() });
                    result = (action, focus.exists(id), focus.was_steppable(id));
                });
                textures.finish(&mut out);
                let reason = out.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.text().contains(t!("Microphone"))
                        && text.galley.text().contains(t!("Loading…"))));
                (result, reason)
            };
            assert_eq!(frame(&model, ready, Some(1), vec![], 0).0, (None, true, true));
            assert!(matches!(frame(&model, ready, Some(1), vec![
                touch(TouchPhase::Start, point), Event::PointerMoved(point), primary(true, point),
            ], 0).0.0, Some(QuickSettingsSectionIntent::SetMicrophone(_))));
            assert_eq!(frame(&pending, waiting, None, vec![
                touch(TouchPhase::Move, point), Event::PointerMoved(point),
            ], 1), ((None, false, false), true));
            // Returning at the same geometry with a new endpoint cannot borrow
            // the old touch release or old rail-step witness.
            assert_eq!(frame(&model, ready, Some(2), vec![
                touch(TouchPhase::End, point), primary(false, point), Event::PointerGone,
            ], 1).0, (None, true, true));
            assert_eq!(frame(&model, ready, Some(2), vec![], 0).0, (None, true, true));
            // A neutral frame and a bare step are not new user input.
            assert_eq!(frame(&model, ready, Some(2), vec![], 1).0, (None, true, true));
            let new_right = Event::Key { key: egui::Key::ArrowRight,
                physical_key: Some(egui::Key::ArrowRight), pressed: true, repeat: false,
                modifiers: Modifiers::NONE };
            assert_eq!(frame(&model, ready, Some(2), vec![new_right], 1).0,
                (Some(QuickSettingsSectionIntent::SetMicrophone(46)), true, true));
            assert_eq!(frame(&model, QuickSettingsAvailability {
                microphone_disabled: Some(t!("Read-only")), ..ready }, None, vec![], 1).0,
                (None, true, false));
            assert_eq!(frame(&pending, ready, None, vec![], 1).0, (None, false, false));
        }
    }

    #[test]
    fn m48r_qam_brightness_left_at_or_below_floor_keeps_readback_across_tab_return() {
        let id = row_id("brightness");
        for (shown, left, right) in [
            (0, None, 5), (1, None, 6), (4, None, 9), (5, None, 10), (6, Some(5), 11),
        ] {
            let mut h = RevealHarness::new(false, 300.0, 570.0);
            h.brightness_endpoint = Some(8);
            h.model.brightness_pct = Some(shown);
            h.focus.current = Some(id);
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            assert!(h.focus.was_steppable(id));
            let step = |pct| QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(pct));
            assert_eq!(h.frame(0.0, Some(Dir::Left), false, false).2, left.map(step));
            assert_eq!(h.focus.current, Some(id), "a low reading is still a live rail");
            assert_eq!(h.model.brightness_pct, Some(shown), "intent is not a measurement");

            h.focus.current = Some(h.tab);
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, None,
                "returning from the rail tab only restores focus");
            assert_eq!(h.focus.current, Some(id));
            assert_eq!(h.frame(0.0, Some(Dir::Right), false, false).2, Some(step(right)));
            assert_eq!(h.frame(0.0, None, false, false).2, None, "no idle replay");
        }
    }

    #[test]
    fn w53_brightness_faded_frames_cannot_step_or_replace_measured_value() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 700.0));
        let id = row_id("brightness");
        let mut focus = Focus::default();
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(48), can_set_brightness: true, volume_pct: Some(50),
            volume_muted: false, can_set_volume: true, microphone_pct: None,
            airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
            night_mode: Some(false), auto_scale_ui: Some(false),
        };
        let mut frame = |opacity, delta, fresh| {
            let mut intent = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                ui.set_opacity(opacity);
                if fresh {
                    crate::bigpicture::quick_access::app_volume_target::stamp_gain_direction(ui.ctx(), delta);
                }
                focus.current = Some(id);
                focus.begin(ui, None, false);
                (_, intent) = draw_quick_settings_sections(ui, &mut focus, Some(id), delta,
                    pane, screen, 20.0, 1.0, true, false, Place::Page, &model);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            intent
        };
        assert_eq!(frame(1.0, 0, false), None);
        assert_eq!(frame(0.4, 1, true), None, "faded input is paint only");
        assert_eq!(frame(1.0, 1, false), None, "do not replay a step across the transition");
        assert_eq!(frame(1.0, 1, false), None, "stable paint is not a new press");
        assert_eq!(frame(1.0, 1, true), Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(53))));
        assert_eq!(model.brightness_pct, Some(48), "an intent does not replace backend readback");
    }

    #[test]
    fn w14_unknown_brightness_keeps_visible_row_but_no_value_or_step() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 700.0));
        let mut focus = Focus::default();
        let id = row_id("brightness");
        let model = QuickSettingsSectionsModel {
            brightness_pct: None, can_set_brightness: true, volume_pct: Some(50),
            volume_muted: false, can_set_volume: true, microphone_pct: None,
            airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
            night_mode: Some(false), auto_scale_ui: Some(false),
        };
        let mut intent = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(id);
            focus.begin(ui, None, true);
            (_, intent) = draw_quick_settings_sections(ui, &mut focus, Some(id), 1,
                pane, screen, 20.0, 1.0, true, false, Place::Page, &model);
        });
        textures.finish(&mut out);
        assert!(intent.is_none());
        assert!(!focus.exists(id));
        assert!(!focus.was_steppable(id));
        assert!(focus.exists(row_id("volume")));
        assert!(out.shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(t) => t.galley.text().contains(t!("Backlight unavailable")),
            _ => false,
        }));
    }

    #[test]
    fn w15_quick_settings_endpoint_generations_use_exact_identity() {
        let ctx = egui::Context::default();
        let old = (8_u32, 14_u64, "name");
        let new = (8_u32, 15_u64, "name");
        let first = observe_qam_endpoint(&ctx, "test", Some(&old)).unwrap();
        assert_eq!(observe_qam_endpoint(&ctx, "test", Some(&old)), Some(first));
        let replacement = observe_qam_endpoint(&ctx, "test", Some(&new)).unwrap();
        assert_ne!(first, replacement);
        assert_eq!(observe_qam_endpoint(&ctx, "test", None::<&(u32, u64, &str)>), None);
        assert_ne!(observe_qam_endpoint(&ctx, "test", Some(&new)), Some(replacement));
    }

    #[test]
    fn w06_quick_settings_pointer_cannot_acquire_a_slider_mid_gesture() {
        use egui::{Event, Modifiers, PointerButton};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 700.0));
        let mut focus = Focus::default();
        let mut time = 0.0;
        let mut frame = |events| {
            let mut intent = None;
            time += 0.02;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    focus.begin(ui, None, false);
                    (_, intent) = draw_quick_settings_sections(
                        ui, &mut focus, None, 0, pane, screen, 20.0, 1.0, true, false,
                        Place::Page, &QuickSettingsSectionsModel {
                            brightness_pct: Some(50), can_set_brightness: true,
                            volume_pct: Some(50), volume_muted: false, can_set_volume: true,
                            microphone_pct: Some(50), airplane_mode: Some(false), wifi_enabled: Some(false),
                            bluetooth_enabled: Some(false), night_mode: Some(false), auto_scale_ui: Some(false),
                        },
                    );
                },
            );
            textures.finish(&mut out);
            intent
        };
        let press = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        // The brightness rail lies at y=20+22+8+22, the volume at y=170.
        let blank = egui::pos2(320.0, 72.0);
        let brightness = egui::pos2(514.0, 72.0);
        let brighter = egui::pos2(559.0, 72.0);
        let volume = egui::pos2(548.0, 170.0);
        assert_eq!(frame(vec![]), None);
        assert_eq!(frame(vec![Event::PointerMoved(blank), press(blank, true)]), None);
        assert_eq!(frame(vec![Event::PointerMoved(brightness)]), None);
        assert_eq!(frame(vec![press(brightness, false)]), None);
        assert!(matches!(
            frame(vec![press(brightness, true)]),
            Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Absolute(_)))
        ));
        assert!(matches!(
            frame(vec![Event::PointerMoved(brighter)]),
            Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Absolute(_)))
        ));
        assert_eq!(frame(vec![Event::PointerMoved(volume)]), None);
        assert_eq!(frame(vec![press(volume, false)]), None);
        assert!(matches!(
            frame(vec![press(volume, true)]),
            Some(QuickSettingsSectionIntent::SetVolume(_))
        ));
    }

    #[test]
    fn m43w_terminal_motion_uses_only_a_fresh_matching_move_before_normal_up() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let prior = egui::pos2(20.0, 10.0);
        let last = egui::pos2(80.0, 10.0);
        let end = egui::pos2(95.0, 10.0);
        let off = egui::pos2(20.0, 40.0);
        let lane = |p: egui::Pos2| (0.0..=100.0).contains(&p.x) && (0.0..=20.0).contains(&p.y);
        let held = QamContact::Touch(TouchDeviceId(8), TouchId(42));
        let t = |id, phase, pos| Event::Touch { device_id: TouchDeviceId(8), id: TouchId(id), phase, pos, force: None };
        let b = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let m = |p| Event::PointerMoved(p);
        let mouse = |events: Vec<_>| ended_level_motion(&events, QamContact::Mouse, prior, lane);
        let touch = |events: Vec<_>| ended_level_motion(&events, held, prior, lane);
        assert_eq!(mouse(vec![m(last), b(end, false)]), Some(last)); // not the release coordinate
        let moves = vec![t(42, TouchPhase::Move, last), m(last)];
        let up = vec![t(42, TouchPhase::End, end), b(end, false), Event::PointerGone];
        assert_eq!(touch([moves.clone(), up.clone()].concat()), Some(last));
        assert_eq!(touch([moves.clone(), vec![b(end, false), t(42, TouchPhase::End, end), Event::PointerGone]].concat()), Some(last));
        for batch in [up.clone(), [vec![m(last)], up.clone()].concat(),
            [vec![t(42, TouchPhase::Move, off)], moves.clone(), up.clone()].concat(),
            [vec![t(43, TouchPhase::Move, last)], up.clone()].concat(),
            [moves.clone(), vec![t(43, TouchPhase::End, end), b(end, false)]].concat(),
            [moves.clone(), vec![t(42, TouchPhase::Cancel, end), b(end, false)]].concat(),
            [moves.clone(), vec![t(42, TouchPhase::End, end)]].concat(),
            [moves.clone(), vec![b(end, false)]].concat(),
            [moves.clone(), vec![Event::WindowFocused(false)], up.clone()].concat(),
            [up.clone(), moves].concat(),
        ] { assert_eq!(touch(batch), None); }
        for batch in [vec![b(end, false)], vec![m(prior), b(end, false)],
            vec![m(last), Event::PointerGone, b(end, false)],
            vec![m(last), b(off, false)], vec![m(off), m(last), b(end, false)],
            vec![m(last), b(end, false), b(end, false)], vec![m(last), b(end, false), m(last)],
            vec![m(last), t(42, TouchPhase::End, end), b(end, false)],
        ] { assert_eq!(mouse(batch), None); }
    }

    #[test]
    fn m43w_qam_held_rail_last_move_and_up_match_split_frames_once() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        // Both physical-input projections, both rails and ends, under the same
        // actual page focus / geometry / D-pad / texture harness as the live path.
        for (width, scale) in [(360.0, 1.0), (570.0, 1.42), (570.0, 1.42 * 1.5)] {
            for (index, key, icon, min) in [(0, "brightness", QamRowIcon::BrightnessSun, 5),
                (1, "volume", QamRowIcon::VolumeSpeaker, 0)] {
                for touch in [false, true] { for combined in [false, true] { for high in [false, true] {
                    let mut h = RevealHarness::new(false, 280.0, width);
                    h.scale = scale;
                    h.viewport.max.y = h.viewport.top() + 280.0 * scale;
                    h.brightness_endpoint = Some(8);
                    h.volume_endpoint = Some(9);
                    h.focus.current = Some(row_id(key));
                    assert_eq!(h.frame(0.0, None, false, false).2, None);
                    let span = panel_paint::qam_content_span(h.viewport, scale);
                    let layout = QuickRowsLayout::new(h.viewport, span, h.viewport.top(), scale, &h.model, h.availability);
                    let g = panel_paint::qam_slider_geometry(layout.rows[index].unwrap().rect, span, icon, scale);
                    let start = g.thumb_center(0.75);
                    let at = g.thumb_center(if high { 1.0 } else { 0.0 });
                    let b = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
                    let t = |pos, phase| Event::Touch { device_id: TouchDeviceId(3), id: TouchId(7), phase, pos, force: None };
                    let mut down = vec![Event::PointerMoved(start), b(start, true)];
                    if touch { down.insert(0, t(start, TouchPhase::Start)); }
                    let intent = |pct| if index == 0 {
                        QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Absolute(pct))
                    } else { QuickSettingsSectionIntent::SetVolume(pct) };
                    assert_eq!(h.frame_with_events(0.0, None, false, false, down).2, Some(intent(75)));
                    if index == 0 { h.model.brightness_pct = Some(75); } else { h.model.volume_pct = Some(75); }
                    let mut movement = vec![Event::PointerMoved(at)];
                    let mut release = vec![b(at, false)];
                    if touch {
                        movement.insert(0, t(at, TouchPhase::Move));
                        release.insert(0, t(at, TouchPhase::End));
                        release.push(Event::PointerGone);
                    }
                    let expected = Some(intent(if high { 100 } else { min }));
                    if combined {
                        movement.extend(release);
                        assert_eq!(h.frame_with_events(0.0, None, false, false, movement).2, expected);
                    } else {
                        assert_eq!(h.frame_with_events(0.0, None, false, false, movement).2, expected);
                        assert_eq!(h.frame_with_events(0.0, None, false, false, release).2, None);
                    }
                    assert_eq!(h.frame(0.0, None, false, false).2, None, "no terminal replay");
                }}}
            }
        }
    }

    #[test]
    fn m43w_qam_changed_owner_readback_or_refusal_blocks_terminal_motion() {
        use egui::{Event, Modifiers, PointerButton};
        for gate in ["scope", "endpoint", "missing", "readback", "mute", "refusal", "pending", "mic"] {
            let mut h = RevealHarness::new(true, 340.0, 570.0);
            let key = match gate { "pending" => "brightness", "mic" => "microphone", _ => "volume" };
            h.brightness_endpoint = Some(8);
            h.volume_endpoint = Some(9);
            h.microphone_endpoint = Some(11);
            h.focus.current = Some(row_id(key));
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            let r = h.focus.focused().expect("actual focused rail").0;
            let at = |f| egui::pos2(r.left()+r.width()*f, r.center().y);
            let b = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            h.bind_level_request = Some((key, 18));
            assert!(h.frame_with_events(0.0, None, false, false, vec![Event::PointerMoved(at(0.75)), b(at(0.75), true)]).2.is_some());
            match gate {
                "scope" => h.visit += 1,
                "endpoint" => h.volume_endpoint = Some(10),
                "missing" => h.model.volume_pct = None,
                "readback" => h.model.volume_pct = Some(13),
                "mute" => h.model.volume_muted = true,
                "refusal" => h.rejected_level = Some((key, Some(18))),
                "pending" => { h.model.can_set_brightness = false; h.model.brightness_pct = None;
                    h.availability.brightness_pending = true; }
                _ => {}
            }
            assert_eq!(h.frame_with_events(0.0, None, false, false, vec![Event::PointerMoved(at(0.16)), b(at(0.16), false)]).2, None, "{gate}");
        }
    }

    #[test]
    fn w52_qam_active_touch_clamps_in_its_lane_but_never_reacquires_after_crossing() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        // Compact launcher-equivalent and wide 660px native drawer body.
        for width in [420.0, 570.0] {
            let mut h = RevealHarness::new(true, 280.0, width);
            let id = row_id("volume");
            h.volume_endpoint = Some(9);
            h.focus.current = Some(id);
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            let control = h.focus.focused().expect("visible actual slider").0;
            let span = panel_paint::qam_content_span(h.viewport, h.scale);
            let layout = QuickRowsLayout::new(h.viewport, span, h.viewport.top(), h.scale,
                &h.model, h.availability);
            let row = layout.rows[1].unwrap().rect;
            let g = panel_paint::qam_slider_geometry(row, span, QamRowIcon::VolumeSpeaker, h.scale);
            let left = egui::pos2(span.min + 24.0 * h.scale, row.center().y);
            let right = egui::pos2(row.right() - 1.0, row.center().y);
            let start = egui::pos2(control.left() + 0.78 * control.width(), control.center().y);
            let elsewhere = egui::pos2(row.left() - 2.0, row.center().y);
            assert!(h.viewport.contains_rect(row));
            assert!(g.contains_drag(left) && g.contains_drag(right));
            assert!(!g.contains(left, 0.52, 1.4) && !g.contains(right, 0.52, 1.4));
            assert!(!g.contains_drag(elsewhere));
            let touch = |pos, phase| Event::Touch {
                device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None,
            };
            let button = |pos, pressed| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
            };
            let down = |pos| vec![touch(pos, TouchPhase::Start), Event::PointerMoved(pos), button(pos, true)];
            let movement = |pos| vec![touch(pos, TouchPhase::Move), Event::PointerMoved(pos)];
            let up = |pos| vec![touch(pos, TouchPhase::End), button(pos, false), Event::PointerGone];

            // The widened lane is deliberately not a fresh hit surface.
            assert_eq!(h.frame_with_events(0.0, None, false, false, down(right)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, movement(start)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, up(start)).2, None);
            assert!(matches!(h.frame_with_events(0.0, None, false, false, down(start)).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))));
            assert_eq!(h.frame_with_events(0.0, None, false, false, movement(right)).2,
                Some(QuickSettingsSectionIntent::SetVolume(100)));
            h.model.volume_pct = Some(100);
            assert_eq!(h.frame_with_events(0.0, None, false, false, movement(left)).2,
                Some(QuickSettingsSectionIntent::SetVolume(0)));
            h.model.volume_pct = Some(0);
            // Even if a fast physical move crosses the lane and returns in
            // one event batch, the old contact was retired, not re-admitted.
            let crossed_and_returned = [movement(elsewhere), movement(start)].concat();
            assert_eq!(h.frame_with_events(0.0, None, false, false, crossed_and_returned).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, movement(right)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, up(start)).2, None);
            assert!(matches!(h.frame_with_events(0.0, None, false, false, down(start)).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))));
        }
    }

    #[test]
    fn m28j_qam_matching_output_rejection_retires_only_its_held_contact() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        for width in [420.0, 570.0] {
            let mut h = RevealHarness::new(true, 280.0, width);
            h.volume_endpoint = Some(9);
            h.focus.current = Some(row_id("volume"));
            assert_eq!(h.frame(0.0, None, false, false).2, None);
            let control = h.focus.focused().expect("visible real volume rail").0;
            let start = egui::pos2(control.left() + 0.78 * control.width(), control.center().y);
            let near = egui::pos2(control.left() + 0.3 * control.width(), control.center().y);
            let far = egui::pos2(control.left() + 0.95 * control.width(), control.center().y);
            let touch = |pos, phase| Event::Touch {
                device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None,
            };
            let button = |pos, pressed| Event::PointerButton {
                pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
            };
            let down = || vec![touch(start, TouchPhase::Start), Event::PointerMoved(start), button(start, true)];
            let move_to = |pos| vec![touch(pos, TouchPhase::Move), Event::PointerMoved(pos)];
            h.bind_level_request = Some(("volume", 12));
            assert!(matches!(h.frame_with_events(0.0, None, false, false, down()).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))));
            h.rejected_level = Some(("volume", Some(11)));
            assert!(matches!(h.frame_with_events(0.0, None, false, false, move_to(near)).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))), "an older receipt does not own this contact");
            h.rejected_level = Some(("brightness", None));
            assert!(matches!(h.frame_with_events(0.0, None, false, false, move_to(start)).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))), "other rows cannot retire this contact");
            h.rejected_level = Some(("volume", Some(12)));
            assert_eq!(h.frame_with_events(0.0, None, false, false, move_to(far)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false, move_to(near)).2, None);
            assert_eq!(h.frame_with_events(0.0, None, false, false,
                vec![touch(near, TouchPhase::End), button(near, false), Event::PointerGone]).2, None);
            assert!(matches!(h.frame_with_events(0.0, None, false, false, down()).2,
                Some(QuickSettingsSectionIntent::SetVolume(_))), "fresh contact uses the actual readback");
            h.rejected_level = Some(("volume", None));
            assert_eq!(h.frame_with_events(0.0, None, false, false, move_to(near)).2, None,
                "synchronously rejected admission also retires its row");
        }
    }

    #[test]
    fn w52_qam_stale_horizontal_step_cannot_follow_a_replaced_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let pane = Rect::from_min_size(egui::pos2(600.0, 0.0), vec2(440.0, 720.0));
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(50), can_set_brightness: true, volume_pct: Some(52),
            volume_muted: false, can_set_volume: true, microphone_pct: Some(50),
            airplane_mode: Some(false), wifi_enabled: Some(false), bluetooth_enabled: Some(false),
            night_mode: Some(false), auto_scale_ui: Some(false),
        };
        let volume = row_id("volume");
        let mut focus = Focus::default();
        for (current, expected) in [
            (volume, Some(QuickSettingsSectionIntent::SetVolume(57))),
            (row_id("brightness"), None),
            (volume, Some(QuickSettingsSectionIntent::SetVolume(57))),
        ] {
            // Real prior row registration and the actual renderer are used;
            // the host's formerly computed volume step is held fixed to
            // model transfer to a different focus earlier in the same pass.
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(current);
                focus.begin(ui, None, false);
                let (_, intent) = draw_quick_settings_sections(
                    ui, &mut focus, Some(volume), 1, pane, pane, pane.top(), 1.0,
                    true, false, Place::Page, &model,
                );
                assert_eq!(intent, expected);
                assert_eq!(focus.current, Some(current));
                assert!(focus.exists(volume));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w47_quick_volume_touch_needs_fresh_motion_and_retires_on_mute_readback() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let mut h = RevealHarness::new(true, 280.0, 420.0);
        let id = row_id("volume");
        h.volume_endpoint = Some(2);
        h.focus.current = Some(id);
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        let row = h.focus.focused().expect("complete real volume row").0;
        let at = |f: f32| egui::pos2(row.left() + f * row.width(), row.center().y);
        let touch = |pos, phase| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(1), phase, pos, force: None,
        };
        let primary = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        let start = at(0.78);
        let down = vec![touch(start, TouchPhase::Start), Event::PointerMoved(start), primary(start, true)];
        assert!(matches!(h.frame_with_events(0.0, None, false, false, down).2, Some(QuickSettingsSectionIntent::SetVolume(_))));

        // A real asynchronous readback on a held, stationary contact isn't
        // permission to replay the cached pointer coordinate.
        h.model.volume_pct = Some(28);
        assert_eq!(h.frame(0.0, None, false, false).2, None);
        let move_events = |pos| vec![touch(pos, TouchPhase::Move), Event::PointerMoved(pos)];
        assert!(matches!(h.frame_with_events(0.0, None, false, false, move_events(at(0.83))).2,
            Some(QuickSettingsSectionIntent::SetVolume(_))));
        h.model.volume_muted = true;
        assert_eq!(h.frame_with_events(0.0, None, false, false, move_events(at(0.64))).2, None);
        h.model.volume_muted = false;
        assert_eq!(h.frame_with_events(0.0, None, false, false, move_events(at(0.77))).2, None);
        let up = vec![touch(at(0.77), TouchPhase::End), primary(at(0.77), false), Event::PointerGone];
        assert_eq!(h.frame_with_events(0.0, None, false, false, up).2, None);
        let fresh = at(0.68);
        let down = vec![touch(fresh, TouchPhase::Start), Event::PointerMoved(fresh), primary(fresh, true)];
        assert!(matches!(h.frame_with_events(0.0, None, false, false, down).2, Some(QuickSettingsSectionIntent::SetVolume(_))));
    }

    #[test]
    fn w37_touch_release_retains_only_same_visible_busy_backlight_focus() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let brightness = row_id("brightness");
        let rail = Id::new("w37-synthetic-settings-tab");
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 800.0));
        let pane = Rect::from_min_size(egui::pos2(420.0, 30.0), vec2(440.0, 760.0));

        for s in [1.42 * 1.25, 1.42 * 1.50] {
            for scenario in ["same", "endpoint", "visit", "unavailable", "clip"] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let scope = QuickSettingsDragScope {
                    account: 1, login: 1, launch_epoch: 1, game: None,
                    launch_revision: 0, drawer: 1, visit: 1, page_visit: 1,
                    configure: Some(1), viewport: ctx.viewport_id(),
                    pixels_per_point: ctx.pixels_per_point().to_bits(), bounds: pane,
                };
                // Seed only the presentation anchor for the immediately
                // previous admitted touch. There is no write/drag ticket.
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let frame = ui.ctx().cumulative_frame_nr();
                    let hold_key = ui.id().with("qam-quick-backlight-pending-focus");
                    ui.ctx().data_mut(|data| data.insert_temp(
                        hold_key, BacklightPendingFocus { scope, endpoint: 1, frame },
                    ));
                });
                textures.finish(&mut out);
                let mut input_scope = scope;
                if scenario == "visit" { input_scope.visit += 1; }
                let model = QuickSettingsSectionsModel {
                    brightness_pct: None, can_set_brightness: false,
                    volume_pct: Some(50), volume_muted: false, can_set_volume: true,
                    microphone_pct: None, airplane_mode: Some(false), wifi_enabled: Some(false),
                    bluetooth_enabled: Some(false), night_mode: Some(false), auto_scale_ui: Some(false),
                };
                let pending = scenario != "unavailable";
                let reason = if pending { t!("Brightness change pending.") } else { t!("Backlight unavailable") };
                let avail = QuickSettingsAvailability {
                    brightness_disabled: Some(reason), brightness_pending: pending, ..Default::default()
                };
                let viewport = if scenario == "clip" {
                    Rect::from_min_max(pane.min, egui::pos2(pane.right(), pane.top() + 48.0 * s))
                } else { pane };
                let pos = egui::pos2(700.0, pane.top() + 52.0 * s);
                let events = vec![
                    Event::Touch { device_id: TouchDeviceId(1), id: TouchId(1), phase: TouchPhase::End, pos, force: None },
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE },
                    Event::PointerGone,
                ];
                let raw = egui::RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    focus.begin(ui, None, false);
                    focus.current = Some(brightness);
                    focus.by_pointer = true;
                    let (_, intent) = draw_scoped_quick_settings_sections(
                        ui, &mut focus, Some(brightness), 1, pane, viewport, pane.top(), s, true, true,
                        Place::Page, &model, avail, QuickSettingsDragTargets {
                            scope: Some(input_scope), brightness: Some(if scenario == "endpoint" { 2 } else { 1 }),
                            ..Default::default()
                        },
                    );
                    assert_eq!(intent, None, "{scenario}: release has no write lease");
                    focus.end(&[rail], rail);
                    assert_eq!(focus.current == Some(brightness), scenario == "same", "{scenario}");
                });
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn w53_qam_brightness_pending_write_retains_focus_for_touch_mouse_and_dpad() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let id = row_id("brightness");
        for scale in [1.0, 1.42, 1.42 * 1.5] {
            for input in ["touch", "mouse", "dpad"] {
                let mut h = RevealHarness::new(false, 280.0, 440.0);
                h.scale = scale;
                h.brightness_endpoint = Some(8);
                h.focus.current = Some(id);
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                let control = h.focus.focused().expect("visible brightness control").0;
                let pos = egui::pos2(control.left() + 0.75 * control.width(), control.center().y);
                let button = |pressed| Event::PointerButton {
                    pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                };
                let touch = |phase| Event::Touch {
                    pos, phase, device_id: TouchDeviceId(18), id: TouchId(2), force: None,
                };
                let changed = if input == "dpad" {
                    h.frame(0.0, Some(Dir::Right), false, false).2
                } else {
                    let mut down = vec![Event::PointerMoved(pos), button(true)];
                    if input == "touch" { down.insert(0, touch(TouchPhase::Start)); }
                    h.frame_with_events(0.0, None, false, false, down).2
                };
                let Some(QuickSettingsSectionIntent::SetBrightness(admitted)) = changed else {
                    panic!("{scale} {input}: actual control must propose a brightness write, got {changed:?}");
                };
                assert_eq!(matches!(admitted, QuickLevelChange::Step(_)), input == "dpad");
                let admitted = admitted.percent();
                assert_ne!(admitted, 48);
                h.model.brightness_pct = None;
                h.model.can_set_brightness = false;
                h.availability.brightness_disabled = Some(t!("Brightness change pending."));
                h.availability.brightness_pending = true;

                let mut released = Vec::new();
                if input == "touch" { released.push(touch(TouchPhase::End)); }
                if input != "dpad" { released.extend([button(false), Event::PointerGone]); }
                assert_eq!(h.frame_with_events(0.0, None, false, false, released).2, None);
                assert_eq!(h.focus.current, Some(id), "{scale} {input}: hold the current reading location");
                assert!(!h.focus.was_steppable(id));
                assert_eq!(h.frame(0.0, None, true, false).2, None, "pending confirmation is inert");
                assert_eq!(h.focus.current, Some(id));
                assert!(!h.focus.was_steppable(id));

                h.availability.brightness_pending = false;
                h.availability.brightness_disabled = None;
                h.model.brightness_pct = Some(admitted);
                h.model.can_set_brightness = true;
                assert_eq!(h.frame(0.0, None, false, false).2, None);
                assert_eq!(h.focus.current, Some(id), "readback resumes on this row");
                assert!(h.focus.was_steppable(id));
            }
        }
    }

    #[test]
    fn unavailable_quick_settings_levels_leave_left_for_the_rail() {
        use crate::bigpicture::Dir;
        use super::super::rail::{RailInput, begin_focus};

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(egui::pos2(300.0, 0.0), vec2(300.0, 700.0));
        let rail_id = row_id("settings-tab-test");
        for key in ["brightness", "volume"] {
            for writable in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let id = row_id(key);
                let model = QuickSettingsSectionsModel {
                    brightness_pct: Some(50),
                    can_set_brightness: writable,
                    volume_pct: Some(50),
                    volume_muted: false,
                    can_set_volume: writable,
                    microphone_pct: None,
                    airplane_mode: Some(false),
                    wifi_enabled: Some(false),
                    bluetooth_enabled: Some(false),
                    night_mode: Some(false),
                    auto_scale_ui: Some(false),
                };

                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() },
                    |ui| {
                        focus.current = Some(id);
                        focus.begin(ui, None, false);
                        let (_, intent) = draw_quick_settings_sections(
                            ui, &mut focus, None, 0, pane, screen, 20.0, 1.0, true,
                            false, Place::Page, &model,
                        );
                        assert!(intent.is_none());
                    },
                );
                textures.finish(&mut out);

                assert!(focus.exists(id), "{key} keeps its place in reading order");
                assert_eq!(focus.was_steppable(id), writable, "{key} capability");
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(1.01), ..Default::default() },
                    |ui| {
                        let frame = begin_focus(ui, &mut focus, RailInput {
                            preferred_entry: &[],
                            visible_tabs: &[rail_id],
                            active_tab: rail_id,
                            decky_subpage: false,
                            dir: Some(Dir::Left),
                            pressed: false,
                            active: true,
                        });
                        let (_, intent) = draw_quick_settings_sections(
                            ui, &mut focus, frame.step.0, frame.step.1, pane, screen,
                            20.0, 1.0, true, false, Place::Page, &model,
                        );
                        if writable {
                            let expected = if key == "brightness" {
                                QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(45))
                            } else {
                                QuickSettingsSectionIntent::SetVolume(45)
                            };
                            assert_eq!(focus.current, Some(id), "{key} remains focused");
                            assert_eq!(intent, Some(expected), "{key} takes a step");
                        } else {
                            assert_eq!(focus.current, Some(rail_id), "{key} returns to rail");
                            assert_eq!(frame.step.1, 0);
                            assert!(intent.is_none());
                        }
                    },
                );
                textures.finish(&mut out);
            }
        }
    }

    #[test]
    fn quick_settings_sections_fit_cleanly_at_1080p_1_42x_without_bottom_clip() {
        assert_eq!(display_scaling_heading_for(i18n::Lang::SimplifiedChinese), "内置屏幕 显示缩放");
        assert_eq!(display_scaling_heading_for(i18n::Lang::English), "Built-in Display Scaling");

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let launcher = Rect::from_min_max(screen.min, egui::pos2(screen.right(), 1080.0 - 40.0 * 1.42));
        let (layout, s) = rail::compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(48),
            can_set_brightness: true,
            volume_pct: Some(10),
            volume_muted: false,
            can_set_volume: true,
            microphone_pct: Some(77),
            airplane_mode: Some(false),
            wifi_enabled: Some(true),
            bluetooth_enabled: Some(false),
            night_mode: Some(false),
            auto_scale_ui: Some(true),
        };
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let mut end_y = 0.0;
        let mut intent = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            focus.current = Some(row_id("system-wifi"));
            focus.begin(ui, None, true);
            (end_y, intent) = draw_quick_settings_sections(
                ui,
                &mut focus,
                None,
                0,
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
        textures.finish(&mut out);
        assert_eq!(intent, Some(QuickSettingsSectionIntent::ToggleWifi(false)));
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
    fn w11_qam_hidden_slider_and_toggle_do_not_register_or_consume_input() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let pane = Rect::from_min_size(Pos2::new(400.0, 0.0), vec2(365.0, 600.0));
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(50), can_set_brightness: true, volume_pct: Some(50),
            volume_muted: false, can_set_volume: true, microphone_pct: None,
            airplane_mode: Some(false), wifi_enabled: Some(true), bluetooth_enabled: Some(false),
            night_mode: Some(false), auto_scale_ui: Some(false),
        };
        let header = panel_paint::SECTION_HEADER_HEIGHT_CSS + panel_paint::SECTION_HEADER_GAP_CSS;
        let wifi_top = 3.0 * header + 2.0 * (panel_paint::SLIDER_ROW_HEIGHT_CSS
            + panel_paint::SECTION_GAP_CSS) + panel_paint::TOGGLE_ROW_HEIGHT_CSS;
        for (key, partial_bottom, disabled, full, allow_partial_bottom, expected) in [
            ("brightness", header + 6.0, false, false, false, None),
            ("system-wifi", wifi_top + 6.0, false, false, false, None),
            ("system-wifi", wifi_top + 6.0, true, true, false, None),
            ("brightness", header + 6.0, false, true, false, Some(QuickSettingsSectionIntent::SetBrightness(QuickLevelChange::Step(45)))),
            ("system-wifi", wifi_top + 6.0, false, true, false, Some(QuickSettingsSectionIntent::ToggleWifi(false))),
            // Paint may retain the visible fragment; it must not register,
            // consume input, change brightness or toggle a real setting.
            ("brightness", header + 6.0, false, false, true, None),
            ("system-wifi", wifi_top + 6.0, false, false, true, None),
        ] {
            let viewport = if full { pane } else { Rect::from_min_max(pane.min, Pos2::new(pane.right(), partial_bottom)) };
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let id = row_id(key);
                let mut focus = Focus::default();
                focus.current = Some(id);
                focus.begin(ui, None, true);
                let (_, actual) = draw_quick_settings_sections_with_availability(
                    ui, &mut focus, Some(id), -1, pane, viewport, 0.0, 1.0, true, allow_partial_bottom, Place::Page, &model,
                    QuickSettingsAvailability { wifi_disabled: disabled.then_some("Unavailable"), ..Default::default() },
                );
                assert_eq!(actual, expected, "{key}, full={full}, disabled={disabled}, paint_partial={allow_partial_bottom}");
                assert_eq!(focus.exists(id), full && !disabled);
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w14_unobserved_volume_wifi_and_auto_do_not_own_input() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 700.0));
        let pane = Rect::from_min_size(Pos2::new(300.0, 0.0), vec2(400.0, 700.0));
        let model = QuickSettingsSectionsModel {
            brightness_pct: Some(50), can_set_brightness: true, volume_pct: None,
            volume_muted: false, can_set_volume: true, microphone_pct: None,
            airplane_mode: None, wifi_enabled: None, bluetooth_enabled: None,
            night_mode: Some(false), auto_scale_ui: None,
        };
        for key in ["volume", "system-airplane", "system-wifi", "system-bluetooth", "auto-scale-ui"] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let id = row_id(key);
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, true);
                let (_, intent) = draw_quick_settings_sections(
                    ui, &mut focus, Some(id), 1, pane, screen, 0.0, 1.0, true, false, Place::Page, &model,
                );
                assert_eq!(intent, None, "{key} must not emit a write without readback");
                assert!(!focus.exists(id), "{key} must not be an input target without readback");
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w51_qam_recording_action_measures_long_localized_caption_and_status() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0_f32,1.25,1.42,1.5] {
                let width = 260.0;
                let label = "Autoriser l’enregistrement vidéo uniquement pour ce jeu et cette session";
                let detail = "Grabación activa · 01:24:56 · Uniquement pour cette session";
                let h = recording_button_height(ui.painter(),width,s,icons::PLAY,label,detail);
                let (_,_,title,value) = recording_button_stack(ui.painter(),width,s,icons::PLAY,label,detail)
                    .expect("real long captions must stack");
                assert!(!title.elided && !value.elided);
                assert!(h >= title.size().y+value.size().y+22.0*s-0.01);
                assert_eq!(recording_button_height(ui.painter(),660.0,s,icons::PLAY,"OK",""),48.0*s);
                let row = Rect::from_min_size(egui::pos2(0.0,10.0),egui::vec2(width,h));
                let next = Rect::from_min_size(egui::pos2(0.0,row.bottom()+4.0*s),egui::vec2(width,48.0*s));
                assert!(!row.intersects(next));
            }
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_replay_help_scales_uses_real_multilingual_recording_button_measurement() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        for lang in [i18n::Lang::Russian, i18n::Lang::Spanish, i18n::Lang::French] {
            crate::builtin::with_language(lang, || {
                let title = t!("Allow video recording for this game");
                let detail = t!("Manual recording stopped. Save or discard this recording.");
                assert_ne!(detail, "Manual recording stopped. Save or discard this recording.");
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    for s in [1.0, 1.25, 1.42, 1.5] {
                        for width in [132.0, 260.0, 660.0] {
                            let h = recording_button_height(ui.painter(), width, s, icons::PLAY, title, detail);
                            assert!(h >= 48.0*s);
                            if let Some((pad, icon, head, body)) =
                                recording_button_stack(ui.painter(), width, s, icons::PLAY, title, detail)
                            {
                                assert_eq!(head.text(), title);
                                assert_eq!(body.text(), detail);
                                assert!(!head.elided && !body.elided);
                                assert!(head.size().x <= width-2.0*pad-icon+0.5);
                                assert!(body.size().x <= width-2.0*pad-icon+0.5);
                                assert!(h >= head.size().y+body.size().y+22.0*s-0.01);
                            } else {
                                assert!(width > 132.0, "long actual catalog text must stack in the narrow drawer");
                                assert_eq!(h, 48.0*s);
                            }
                        }
                    }
                });
                textures.finish(&mut out);
            });
        }
    }

    #[test]
    fn w09_qam_recording_button_keeps_disabled_and_clipped_actions_inert() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let button = Rect::from_min_size(Pos2::new(80.0, 120.0), vec2(380.0, 48.0));
        for (enabled, clip, expect) in [
            (false, screen, false),
            (true, Rect::from_min_max(Pos2::ZERO, Pos2::new(640.0, 134.0)), false),
            (true, Rect::from_min_max(Pos2::ZERO, Pos2::new(300.0, 360.0)), false),
            (true, screen, true),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut focus = Focus::default();
                let id = row_id("recording-confirm");
                focus.current = Some(id);
                focus.begin(ui, None, true);
                assert_eq!(draw_recording_button(ui, &mut focus, button, clip, 1.0, Place::Page,
                    "recording-confirm", icons::PLAY, "Confirm", "", enabled), expect);
                assert_eq!(focus.exists(id), expect);
            });
            textures.finish(&mut out);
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
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let model = QuickSettingsModel {
                    do_not_disturb: enabled,
                };
                let mut action = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        focus.current = focused.then(|| Id::unique(("bp-qa", "quick-dnd")));
                        focus.begin(ui, None, pressed);
                        action = draw(ui, &mut focus, rect, screen, 1.0, active, &model);
                    },
                );
                textures.finish(&mut out);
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
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640., 360.));
        let target = QuickSettingsNavigation::OpenGeneralSettings;
        let mut f = Focus::default();
        let mut out = ctx.run_ui(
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
        );
        textures.finish(&mut out);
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
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut focus = Focus::default();
                let mut action = None;
                let mut out = ctx.run_ui(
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
                );
                textures.finish(&mut out);
                assert_eq!(focus.exists(id), active);
                assert_eq!(action, expect);
            }
        }
        // Actual native section, not the legacy draw_navigation shim above.
        for width in [280.0,460.0] {
            let mut h=RevealHarness::new(true,275.,width);
            h.availability.pad_order_token=Some(17);
            let pane=h.viewport;
            let layout=QuickRowsLayout::new(pane,egui::Rangef::new(pane.left(),pane.right()),
                pane.top(),h.scale,&h.model,h.availability);
            let scroll=(layout.rows[11].unwrap().rect.center().y-pane.center().y).max(0.)/h.scale;
            let id=row_id("reorder-controllers");
            h.focus.current=Some(id);
            assert_eq!(h.frame(scroll,None,false,false).2,None);
            h.focus.current=Some(id);
            assert_eq!(h.frame(scroll,None,true,false).2,Some(QuickSettingsSectionIntent::OpenInGamePadOrder(17)));
            h.availability.pad_order_token=Some(18);
            assert_eq!(h.frame(scroll,None,true,false).2,None); // old game or device release
            h.game=None;
            assert_eq!(h.frame(scroll,None,true,false).2,None);
            h.availability.pad_order_token=None;
            h.frame(scroll,None,false,false);
            assert!(!h.focus.exists(id));
        }
    }
}
