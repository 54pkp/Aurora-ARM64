//! Controller settings and calibration actions.
use super::*;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use crate::bigpicture::Playback;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn controller_save_notice(result: std::io::Result<()>) -> Option<Action> {
    result.err().map(|_| Action::Toast(
        t!("Could not save the controller setting. The previous mapping is still active.").into(),
    ))
}

/// One observation per egui context, shared by both skins and the per-game
/// overview. Never infer an actual target from the user's launch preference.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn consume_target_generation(state: &mut SettingsState, ctx: &egui::Context, generation: u64) -> bool {
    let key = egui::Id::unique("bp_inputplumber_observed_generation");
    let previous = ctx.data_mut(|d| {
        let old = d.get_temp::<u64>(key);
        if old != Some(generation) { d.insert_temp(key, generation); }
        old
    });
    let changed = previous.map_or(state.controller_cache.is_some(), |old| old != generation);
    if changed { state.controller_cache = None; }
    changed
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn sync_controller_targets(state: &mut SettingsState, count: usize, ctx: &egui::Context, due: bool) {
    use crate::bigpicture::odin::controller_target::diagnostics;
    if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    if state.controller_count != Some(count) {
        diagnostics::invalidate();
    } else if due || state.controller_cache.is_none() {
        diagnostics::refresh_if_idle();
    }
    // The bus work is asynchronous. If the worker publishes after this
    // frame, its repaint will consume the advanced generation next frame.
    let _ = diagnostics::status(ctx);
    if consume_target_generation(state, ctx, diagnostics::target_generation()) {
        client::pads::soft_reprobe_controllers();
    }
}

fn refresh_controller_inventory(bp: &mut BigPicture, ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::bigpicture::odin::controller_target::diagnostics::invalidate();
    bp.settings.controller_cache = None;
    client::refresh_controllers();
    ctx.request_repaint();
}

fn take_qam_reorder_focus(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("bp_qam_reorder_focus"))).unwrap_or(false)
}

fn reorder_unavailable() -> Row {
    Row::Info {
        label: t!("Reorder controllers").into(),
        value: t!("Connect two or more controllers to reorder player slots.").into(),
    }
}

/// Keep physical source observations separate from a virtual target's HID contract.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn odin_diagnostic_rows(bp: &BigPicture, devices: &client::DetectionSnapshot, ctx: &egui::Context) -> Vec<Row> {
    use crate::bigpicture::odin::controller_target::{ArmadaControllerTarget as Target, diagnostics};
    if std::env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Vec::new();
    }
    let status = diagnostics::status(ctx);
    let info = |label: &str, value: String| Row::Info { label: label.into(), value };
    let unknown = t!("Not verified");
    let actual = status.targets.as_ref().map(|v| v.join(", ")).unwrap_or_else(|| unknown.into());
    let mut rows = vec![
        info(t!("Current InputPlumber targets"), actual),
        info("gpio-keys-paddles", status.sources[0].as_deref().unwrap_or(unknown).into()),
        info("qcom-hv-haptics", status.sources[1].as_deref().unwrap_or(unknown).into()),
        info("armada-ssc", match status.ssc { Some(true) => t!("Service active"), Some(false) => t!("Service not active"), None => unknown }.into()),
    ];
    let types = status.targets.as_deref().unwrap_or_default();
    if types.iter().any(|s| s == "xb360") && !types.iter().filter_map(|s| Target::from_armada_id(s)).any(|t| t.supports_gyro()) {
        rows.push(info(t!("Gyroscope"), t!("The xb360 target has no native gyro. This does not mean the handheld has no sensor.").into()));
        if !bp.in_game() && bp.playback == Playback::Idle && !diagnostics::active(bp) && diagnostics::can_try(&status) {
            for (key, label, target) in [
                ("odin-try-deck", t!("Try deck-uhid for 30 seconds (gyro and rear buttons)"), Target::DeckUhid),
                ("odin-try-ds5", t!("Try ds5 for 30 seconds (gyro)"), Target::Ds5),
            ] {
                rows.push(panel_button(key, icons::CONTROLLER, label, act(move |bp, f, ctx| {
                    if !diagnostics::begin(bp, target, ctx) {
                        f.actions.push(Action::Toast(t!("Target changed or was not verified. Refresh and try again.").into()));
                    }
                })));
            }
        }
    }
    if diagnostics::active(bp) {
        rows.push(panel_button("odin-finish-trial", icons::RESTORE, t!("Finish test and restore previous targets"),
            act(|bp, _, _| diagnostics::finish(bp))));
    }
    // An unrelated USB gamepad with identical VID/PID must never provide this feedback.
    let mut candidates = devices.controllers.iter().filter(|p| p.id.ends_with("#ip=odin-0")
        && pad_details::addressable(&devices.controllers, p));
    if let Some(pad) = candidates.next() && candidates.next().is_none() {
        let state = |pressed| if pressed { t!("Pressed") } else { t!("Released") };
        let p = pad.live.paddles;
        rows.push(info(t!("Rear buttons (live)"), format!("P1 {} / P2 {} / P3 {} / P4 {}", state(p[0]), state(p[1]), state(p[2]), state(p[3]))));
        if types.iter().any(|t| t == "ds5") {
            rows.push(info(t!("Rear button mapping"), t!("Plain ds5 has no native rear buttons. Source buttons can still be mapped by Aurora.").into()));
        }
        rows.push(info(t!("Gyro sample (deg/s)"), if pad.has_gyro && pad.live.has_motion {
            let [x, y, z] = pad.live.raw_gyro; format!("X {x:+.2} / Y {y:+.2} / Z {z:+.2}")
        } else { t!("No live gyro sample").into() }));

    }
    rows
}

// The controller child/back lifecycle already owns the Steam settings pane.
// A temporary visit binds that lifecycle to one endpoint, not the first
// controller in the current list or the desktop Controller settings page.
#[derive(Clone, PartialEq, Eq)]
struct DeviceDetailVisit {
    endpoint: pad_details::DetailEndpoint,
    name: String,
    lost: bool,
}

fn device_detail_visit_id() -> Id {
    Id::unique("bp-controller-device-detail-visit")
}

fn device_detail_visit(ctx: &egui::Context) -> Option<DeviceDetailVisit> {
    ctx.data(|data| data.get_temp(device_detail_visit_id()))
}

fn focus_device_detail(bp: &mut BigPicture, key: &str, index: Option<usize>) {
    let row = controller_calibration_row_id(key);
    bp.settings.controller_calibration_transition = Some((row, index));
    bp.settings.rows_paused = Some(row);
    apply_controller_calibration_transition(bp);
}

fn detail_return_key(visit: &DeviceDetailVisit, pads: &[client::DetectedController]) -> String {
    if !visit.lost && visit.endpoint.resolve(pads).is_some() {
        visit.endpoint.card_key()
    } else {
        "ctrl-refresh".into()
    }
}

fn open_device_detail(bp: &mut BigPicture, ctx: &egui::Context, endpoint: &pad_details::DetailEndpoint) {
    if !controller_calibration_scope(bp) || bp.settings.gap18_advanced_parent.is_some()
        || bp.settings.controller_calibration_parent.is_some() || bp.settings.controller_hub.is_some()
        || bp.settings.input_test.is_some()
    {
        return;
    }
    let snapshot = client::poll_controllers();
    let Some(pad) = endpoint.resolve(&snapshot.controllers) else {
        bp.settings.controller_cache = None;
        focus_device_detail(bp, "ctrl-refresh", None);
        ctx.request_repaint();
        return;
    };
    if open_controller_panel(bp, ControllerPanel::Tests) {
        let visit = DeviceDetailVisit {
            endpoint: endpoint.clone(),
            name: pad_details::controller_label(pad),
            lost: false,
        };
        ctx.data_mut(|data| data.insert_temp(device_detail_visit_id(), visit));
        ctx.request_repaint();
    }
}

fn device_detail_is_live(bp: &BigPicture, ctx: &egui::Context, owner: &DeviceDetailVisit) -> bool {
    current_controller_panel(bp) == Some(ControllerPanel::Tests)
        && bp.settings.input_test.is_none()
        && device_detail_visit(ctx).as_ref() == Some(owner)
        && owner.endpoint.resolve(&client::poll_controllers().controllers).is_some()
}

fn legacy_device_detail_rows(bp: &mut BigPicture, ctx: &egui::Context, mut visit: DeviceDetailVisit) -> Vec<Row> {
    // The client returns its live reader's snapshot. Do not use the settings
    // inventory's settled cache: an unplug plus add can keep the same count.
    let snapshot = client::poll_controllers();
    let mut rows = vec![panel_button(CONTROLLER_CALIBRATION_BACK, icons::CARET_LEFT,
        t!("Back to Controller"), Act::BackControllerCalibration)];
    if let Some(pad) = (!visit.lost).then(|| visit.endpoint.resolve(&snapshot.controllers)).flatten() {
        rows.splice(..0, pad_details::detail_readout(pad));
        pad_test::ProbeAddress::reconcile(ctx, &snapshot.controllers);
        if pad.has_rumble && client::controller_settings().calibration.rumble_enabled {
            let address = pad_test::ProbeAddress::from(pad);
            let label = address.annotate(ctx, t!("Vibration test").into());
            let owner = visit.clone();
            rows.push(panel_button("ctrl-detail-identify", icons::CONTROLLER, &label, act(move |bp, _, ctx| {
                if device_detail_is_live(bp, ctx, &owner) {
                    // ProbeAddress repeats the exact live lookup and applies
                    // the backend's existing pulse/capability/rate guards.
                    address.request(ctx);
                }
            })));
        }
        let input = visit.endpoint.input_key();
        // Build from the full snapshot so duplicate input IDs never become
        // writable/testable just because this is a single-device page.
        if let Some(Row::Button { act: Act::TestController(request), .. }) =
            pad_test::device_rows(bp, &snapshot, pad_test::TestOrigin::CalibrationReadOnly)
                .into_iter().find(|row| matches!(row, Row::Button { key, .. } if key == &input))
        {
            let owner = visit;
            rows.push(panel_button(&input, icons::CONTROLLER, t!("Test Device Inputs"), act(move |bp, f, ctx| {
                if device_detail_is_live(bp, ctx, &owner) {
                    pad_test::activate(bp, request, ctx, f.app.prefs.bigpicture_swap_ab, f.app._rt.handle());
                }
            })));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    } else {
        rows.insert(0, Row::Info { label: visit.name.clone(), value: t!("Input unavailable").into() });
        if !visit.lost {
            // Do not attach an open page to a replacement, even if its old ID
            // shows up after the loss. The user must open a new device card.
            visit.lost = true;
            ctx.data_mut(|data| data.insert_temp(device_detail_visit_id(), visit));
            bp.settings.controller_cache = None;
            focus_device_detail(bp, CONTROLLER_CALIBRATION_BACK, Some(0));
        }
    }
    rows
}

pub(super) fn controller_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool) -> Vec<Row> {
    if steam_skin && let Some(hub) = &bp.settings.controller_hub {
        if hub.pane == HubPane::Details {
            return device_detail_rows(bp, ctx);
        }
        return hub_rows(hub.profile, hub.pane, hub.template, &client::controller_settings());
    }
    let panel = current_controller_panel(bp);
    if steam_skin && let Some(visit) = device_detail_visit(ctx) {
        if panel == Some(ControllerPanel::Tests) {
            return legacy_device_detail_rows(bp, ctx, visit);
        }
        if bp.settings.controller_calibration_parent.is_none() {
            // Only the child Back path sets this owner marker. A skin/category
            // reset discards the old visit instead of overriding its focus.
            ctx.data_mut(|data| data.remove::<DeviceDetailVisit>(device_detail_visit_id()));
            if controller_calibration_scope(bp)
                && bp.settings.rows_paused == Some(controller_calibration_row_id(CONTROLLER_CALIBRATION_ENTRY))
            {
                let snapshot = client::poll_controllers();
                bp.settings.controller_cache = None;
                focus_device_detail(bp, &detail_return_key(&visit, &snapshot.controllers), None);
            }
        }
    }
    if let Some(panel) = panel {
        return controller_panel_rows(bp, ctx, panel);
    }
    let devices = bp.settings.observe_controllers(bp.pads, ctx).0.clone();
    controller_root_rows(bp, ctx, steam_skin, &f.app.prefs, &client::controller_settings(), &devices)
}

// Keep presentation independent of hardware discovery. Both skins build the
// same actionable rows from one observed snapshot, including when no pad is attached.
fn controller_root_rows(bp: &mut BigPicture, ctx: &egui::Context, steam_skin: bool,
    p: &crate::app::Prefs, cfg: &client::ControllerSettings, devices: &client::DetectionSnapshot,
) -> Vec<Row> {
    let (swap, repeat, stick) = (p.bigpicture_swap_ab, p.bigpicture_repeat.min(2), p.bigpicture_stick.min(2));
    let hints = p.bigpicture_hints;
    let cal = cfg.calibration.clamped();
    let mut out = vec![
        Row::Info {
            label: t!("Controllers connected").to_string(),
            value: if steam_skin {
                pad_details::inventory_devices(&devices.controllers).count()
            } else {
                bp.pads.max(devices.controllers.len())
            }.to_string(),
        },
        controller_refresh_row(),
        choice(
            "ctrl-hints",
            t!("Button hints"),
            "",
            hints.label().into(),
            hints == ButtonHintMode::Auto,
            hints == ButtonHintMode::Keyboard,
            menu_step(ButtonHintMode::ALL.map(ButtonHintMode::label), ButtonHintMode::ALL.iter().position(|m| *m == hints), |_, f, _, change| {
                f.app.prefs.bigpicture_hints = match change {
                    ChoiceChange::Step(delta) => step_button_hints(f.app.prefs.bigpicture_hints, delta),
                    ChoiceChange::Pick(i) => ButtonHintMode::ALL[i],
                };
            }),
        ),
        toggle(
            "ctrl-swap-ab",
            t!("Swap A and B"),
            t!("For controllers that have A and B the other way round."),
            swap,
            act(|_, f, _| f.app.prefs.bigpicture_swap_ab = !f.app.prefs.bigpicture_swap_ab),
        ),
        choice(
            "ctrl-repeat",
            t!("Held button repeat"),
            t!("How fast the selection moves while you hold a direction."),
            speed_name(repeat).to_string(),
            repeat == 0,
            repeat == 2,
            menu_step((0u8..3).map(speed_name), Some(repeat as usize), |_, f, _, change| {
                let cur = f.app.prefs.bigpicture_repeat.min(2) as usize;
                f.app.prefs.bigpicture_repeat = change.index(3, cur) as u8;
            }),
        ),
        choice(
            "ctrl-stick",
            t!("Stick sensitivity"),
            t!("How little you need to push the stick to move the selection."),
            level_name(stick).to_string(),
            stick == 0,
            stick == 2,
            menu_step((0u8..3).map(level_name), Some(stick as usize), |_, f, _, change| {
                let cur = f.app.prefs.bigpicture_stick.min(2) as usize;
                f.app.prefs.bigpicture_stick = change.index(3, cur) as u8;
            }),
        ),
        controller_toggle("ctrl-fam-xbox", t!("Enable Steam Input for Xbox controllers"), cfg.families.xbox, |c| &mut c.families.xbox),
        controller_toggle("ctrl-fam-ps", t!("Enable Steam Input for PlayStation controllers"), cfg.families.playstation, |c| &mut c.families.playstation),
        controller_toggle("ctrl-fam-switch", t!("Enable Steam Input for Switch Pro controllers"), cfg.families.switch_pro, |c| &mut c.families.switch_pro),
        controller_toggle("ctrl-fam-generic", t!("Enable Steam Input for generic controllers"), cfg.families.generic, |c| &mut c.families.generic),
        controller_toggle("ctrl-rumble", t!("Controller vibration (rumble)"), cal.rumble_enabled, |c| &mut c.calibration.rumble_enabled),
        toggle(
            "ctrl-osk-haptics",
            t!("Keyboard touchpad haptics"),
            t!("Subtle vibration when moving across on-screen keyboard keys with touchpads."),
            p.osk_touchpad_haptics,
            act(|_, f, _| f.app.prefs.osk_touchpad_haptics = !f.app.prefs.osk_touchpad_haptics),
        ),
        controller_toggle("ctrl-gyro", t!("Enable gyroscope & motion sensors"), cal.gyro_enabled, |c| &mut c.calibration.gyro_enabled),
    ];
    if !bp.in_game() {
        out.insert(2, pad_details::shortcuts(ctx, swap));
    }
    pad_test::ProbeAddress::reconcile(ctx, &devices.controllers);
    if !steam_skin {
        // Keep the legacy skin's real input tools. Steam uses the selected
        // controller's single calibration/test route instead of a second list.
        let mut tests = pad_test::rows(bp, devices);
        pad_test::annotate_test_rows(ctx, &mut tests);
        out.splice(2..2, tests);
    }

    if cal.gyro_enabled {
        let g_step = (cal.gyro_sensitivity * 4.0).round().clamp(1.0, 16.0) as usize;
        out.push(choice(
            "ctrl-gyro-sens",
            t!("Gyro sensitivity"),
            "",
            format!("{:.2}×", cal.gyro_sensitivity),
            g_step <= 1,
            g_step >= 16,
            step_act(|_, _, _, delta| {
                let mut c = client::controller_settings();
                let cur = (c.calibration.clamped().gyro_sensitivity * 4.0)
                    .round().clamp(1.0, 16.0) as usize - 1;
                let next = step_index(16, cur, delta, delta > 1) + 1;
                c.calibration.gyro_sensitivity = next as f32 / 4.0;
                client::set_controller_settings(c);
            }),
        ));
    }
    out.extend([
        controller_toggle("ctrl-nintendo", t!("Use Nintendo button layout"), cal.nintendo_layout, |c| &mut c.calibration.nintendo_layout),
        deadzone("ctrl-ldz", t!("Left stick deadzone"), cal.left_deadzone, |c| &mut c.left_deadzone),
        deadzone("ctrl-rdz", t!("Right stick deadzone"), cal.right_deadzone, |c| &mut c.right_deadzone),
        deadzone("ctrl-trig", t!("Trigger threshold"), cal.trigger_threshold, |c| &mut c.trigger_threshold),
        pad_details::stick_curve_row(true),
        pad_details::stick_curve_row(false),
        pad_details::trigger_threshold_row(false),
        pad_details::trigger_threshold_row(true),
        pad_details::rumble_intensity_row(),
        controller_cloud_row(),
    ]);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let global_target = game_input::effective_global_target();
        let targets = client::pads::emulation::EmulatedDevice::ARMADA_IP_TARGETS;
        let target_idx = targets.iter().position(|d| *d == global_target).unwrap_or(0);
        let target_note = game_input::target_capability_summary(global_target);
        out.push(choice(
            "ctrl-global-virtual-target",
            t!("Default virtual controller target"),
            &target_note,
            global_target.label().to_string(),
            target_idx == 0,
            target_idx + 1 >= targets.len(),
            menu_step(targets.map(client::pads::emulation::EmulatedDevice::label), Some(target_idx), |bp, f, ctx, change| {
                let cur = game_input::effective_global_target();
                let targets = client::pads::emulation::EmulatedDevice::ARMADA_IP_TARGETS;
                let idx = targets.iter().position(|d| *d == cur).unwrap_or(0);
                let next = targets[change.index(targets.len(), idx)];
                let result = game_input::set_global_target(next);
                if next != cur && result.is_ok() { refresh_controller_inventory(bp, ctx); }
                f.actions.extend(controller_save_notice(result));
            }),
        ));
        let face_layout = game_input::global_face_layout();
        let is_nintendo = face_layout == client::pads::emulation::FaceButtonLayout::NintendoABXY;
        out.push(choice(
            "ctrl-global-face-layout",
            t!("Global face button layout"),
            t!("Default virtual controller face button labels (Xbox ABXY vs Nintendo BAYX)."),
            game_input::face_layout_label(face_layout).to_string(),
            !is_nintendo,
            is_nintendo,
            menu_step([
                game_input::face_layout_label(client::pads::emulation::FaceButtonLayout::XboxABXY),
                game_input::face_layout_label(client::pads::emulation::FaceButtonLayout::NintendoABXY),
            ], Some(is_nintendo as usize), |_, f, _, change| {
                let cur = game_input::global_face_layout();
                let layouts = [
                    client::pads::emulation::FaceButtonLayout::XboxABXY,
                    client::pads::emulation::FaceButtonLayout::NintendoABXY,
                ];
                let idx = layouts.iter().position(|l| *l == cur).unwrap_or(0);
                let next = layouts[change.index(layouts.len(), idx)];
                f.actions.extend(controller_save_notice(game_input::set_global_face_layout(next)));
            }),
        ));
    }
    let slots = pad_details::reconcile_controller_slots(&devices.controllers);
    if take_qam_reorder_focus(ctx) {
        if steam_skin {
            // QAM targets the retained reorder control, now in the native
            // Advanced page rather than turning it into an inventory device.
            gap18_inventory::enter(bp);
        }
        let key = pad_details::first_reorder_row_key(&devices.controllers);
        // A read-only explanation is not a selectable control. Keep the real
        // refresh control reachable beside it when there is nothing to reorder.
        let id = controller_calibration_row_id(key.as_deref().unwrap_or("ctrl-refresh"));
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.rows_paused = None;
    }
    let mut order_rows = (0..slots.len())
        .filter_map(|index| pad_details::controller_order_row(&slots, index))
        .collect::<Vec<_>>();
    if order_rows.is_empty() { order_rows.push(reorder_unavailable()); }
    if !steam_skin && slots.len() < 2 {
        out.splice(2..2, order_rows);
    } else {
        out.extend(order_rows);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !steam_skin || bp.settings.gap18_advanced_parent.is_some() {
        let diagnostics = odin_diagnostic_rows(bp, devices, ctx);
        if !diagnostics.is_empty() {
            out.push(Row::Info { label: t!("Controller diagnostics").into(), value: String::new() });
            out.extend(diagnostics);
        }
    }
    out.extend(pad_details::back_paddle_rows());
    out.extend([
        Row::Button {
            key: "ctrl-reset".into(),
            icon: icons::RESTORE,
            label: t!("Reset calibration").into(),
            danger: false,
            checked: false,
            act: controller_change(|c| c.calibration = client::PadCalibration::default()),
        },
    ]);
    // A detected controller belongs to the connected inventory, not below the
    // global reset/desktop rows. Preserve the original capability-bound action.
    if steam_skin {
        let cards = pad_details::inventory_devices(&devices.controllers)
            .map(|pad| pad_details::inventory_card(pad, &devices.controllers))
            .chain(gap18_inventory::root_actions());
        out.splice(2..2, cards);
        return out;
    }

    let mut device_cards = Vec::new();
    for (index, pad) in devices.controllers.iter().enumerate() {
        if steam_skin && controller_calibration_scope(bp) {
            let label = format!("#{} · {}", index + 1, pad_details::controller_label(pad));
            device_cards.push(match pad_details::DetailEndpoint::select(&devices.controllers, pad) {
                Some(endpoint) => panel_button(&endpoint.card_key(), icons::CONTROLLER, &label,
                    act(move |bp, _, ctx| open_device_detail(bp, ctx, &endpoint))),
                None => Row::Info {
                    label,
                    value: if pad_details::indexed_detail_backend(pad) {
                        t!("Read only")
                    } else {
                        t!("Input unavailable")
                    }.into(),
                },
            });
            continue;
        }
        device_cards.push(pad_details::device(ctx, index, &devices.controllers, &cfg.families));
        if pad.has_rumble && cal.rumble_enabled && pad_details::addressable(&devices.controllers, pad) {
            let address = pad_test::ProbeAddress::from(pad);
            device_cards.push(Row::Button {
                key: format!("ctrl-rumble-{}", pad.id),
                icon: icons::CONTROLLER,
                label: address.annotate(ctx, t!("Test vibration: {controller}", controller = format!("#{} · {}", index + 1, pad_details::controller_label(pad)))),
                danger: false,
                checked: false,
                act: act(move |_, _, ctx| { address.request(ctx); }),
            });
        }
    }
    out.extend(device_cards);
    out
}

const DEVICE_BACK: &str = "ctrl-w13-device-back";
const DEVICE_CALIBRATION: &str = "ctrl-w13-device-calibration";

fn begin_device_details(
    bp: &mut BigPicture,
    instance: pad_details::ControllerInstance,
    snapshot: &client::DetectionSnapshot,
) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.controller_hub.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.gap18_advanced_parent.is_some() || bp.settings.input_test.is_some()
        || instance.index(&snapshot.controllers).is_none()
    {
        return false;
    }
    let root = hub_bookmark(bp);
    bp.settings.controller_hub = Some(ControllerHub {
        profile: HubProfile::default(), pane: HubPane::Details, template: Default::default(),
        root, overview: None, device: Some(instance),
    });
    hub_focus(bp, DEVICE_BACK, None);
    true
}

pub(super) fn open_device_details(bp: &mut BigPicture, ctx: &egui::Context, instance: pad_details::ControllerInstance) {
    if !controller_calibration_scope(bp) || bp.settings.controller_hub.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.gap18_advanced_parent.is_some() || bp.settings.input_test.is_some()
    {
        return;
    }
    let snapshot = client::poll_controllers();
    if !begin_device_details(bp, instance, &snapshot) {
        bp.settings.controller_cache = None;
        hub_focus(bp, gap18_inventory::ADD, None);
    }
    ctx.request_repaint();
}

fn open_device_calibration(bp: &mut BigPicture) -> bool {
    let Some(hub) = bp.settings.controller_hub.as_ref() else { return false; };
    let present = hub.device.as_ref().is_some_and(|device| {
        bp.settings.controller_cache.as_ref().is_some_and(|(_, snapshot)| {
            device.index(&snapshot.controllers).is_some()
        })
    });
    if hub.pane != HubPane::Details || !present { return false; }
    let Some(hub) = bp.settings.controller_hub.take() else { return false; };
    if open_controller_panel(bp, ControllerPanel::Tests) {
        bp.settings.controller_calibration_parent.as_mut().unwrap().return_hub = Some(hub);
        true
    } else {
        bp.settings.controller_hub = Some(hub);
        false
    }
}

fn restore_device_card(bp: &mut BigPicture, hub: ControllerHub) {
    let key = hub.device.as_ref().and_then(|device| {
        let (_, snapshot) = bp.settings.controller_cache.as_ref()?;
        device.index(&snapshot.controllers)?;
        Some(device.row_key())
    });
    if let Some(key) = key {
        // Snapshot order may change without changing the selected device. The
        // exact controller row ID, not the old index, owns focus restoration.
        hub_focus(bp, &key, Some(HubBookmark { row_index: None, ..hub.root }));
    } else {
        hub_focus(bp, gap18_inventory::ADD, None);
    }
}

fn device_detail_rows(bp: &mut BigPicture, ctx: &egui::Context) -> Vec<Row> {
    // The open card is tied to a live full inventory, not the settled count/cache.
    let snapshot = client::poll_controllers();
    bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
    ctx.request_repaint_after(std::time::Duration::from_millis(250));
    let mut rows = vec![panel_button(DEVICE_BACK, icons::CARET_LEFT, t!("Back to Controller"),
        act(|bp, _, _| { back_hub(bp); }))];
    let Some(index) = bp.settings.controller_hub.as_mut()
        .and_then(|hub| hub.device.as_mut())
        .and_then(|device| device.observe(&snapshot.controllers))
    else {
        rows.push(Row::Info {
            label: t!("Controller").into(), value: t!("Input unavailable").into(),
        });
        if bp.focus.current != Some(controller_calibration_row_id(DEVICE_BACK)) {
            hub_focus(bp, DEVICE_BACK, None);
        }
        return rows;
    };
    pad_test::ProbeAddress::reconcile(ctx, &snapshot.controllers);
    let pad = &snapshot.controllers[index];
    let cfg = client::controller_settings();
    rows.extend(pad_details::steam_device_summary(pad, &cfg.families));
    if pad.has_rumble && cfg.calibration.rumble_enabled {
        let address = pad_test::ProbeAddress::from(pad);
        let label = address.annotate(ctx, t!("Test a short vibration pulse").into());
        let owner = bp.settings.controller_hub.as_ref().and_then(|hub| hub.device.clone());
        rows.push(panel_button("ctrl-w13-device-pulse", icons::CONTROLLER, &label,
            act(move |bp, _, ctx| {
                let live = client::poll_controllers();
                if controller_calibration_scope(bp) && bp.settings.input_test.is_none()
                    && bp.settings.controller_hub.as_ref().is_some_and(|hub| {
                        hub.pane == HubPane::Details && hub.device.as_ref().zip(owner.as_ref())
                            .is_some_and(|(current, owner)| current.index(&live.controllers)
                                .is_some_and(|i| owner.index(&live.controllers) == Some(i)))
                    })
                {
                    address.request(ctx);
                }
            })));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(result) = client::pads::diagnostic_pulse_feedback(&pad.id) {
            use client::pads::haptics::PulseFeedback;
            rows.push(Row::Info {
                label: t!("Vibration test").into(),
                value: match result {
                    PulseFeedback::Requested => t!("Pulse requested"),
                    PulseFeedback::DriverAccepted => t!("Driver accepted the pulse; confirm vibration by touch."),
                    PulseFeedback::NotDelivered => t!("Pulse not delivered"),
                }.into(),
            });
        }
    } else {
        rows.push(Row::Info {
            label: t!("Vibration test").into(),
            value: if pad.has_rumble { t!("Game rumble is disabled") }
                else { pad_test::ProbeReceipt::NoEndpoint.label() }.into(),
        });
    }
    rows.push(controller_toggle("ctrl-rumble", t!("Game rumble"), cfg.calibration.rumble_enabled,
        |c| &mut c.calibration.rumble_enabled));
    rows.push(pad_details::rumble_intensity_row());
    rows.push(panel_button(DEVICE_CALIBRATION, icons::CONTROLLER, controller_calibration_title(),
        act(|bp, _, ctx| {
            let live = client::poll_controllers();
            if let Some(device) = bp.settings.controller_hub.as_mut()
                .and_then(|hub| hub.device.as_mut())
            {
                device.observe(&live.controllers);
            }
            bp.settings.controller_cache = Some((Instant::now(), live));
            open_device_calibration(bp);
            ctx.request_repaint();
        })));
    rows
}

pub(super) fn controller_change(change: impl FnOnce(&mut client::ControllerSettings) + 'static) -> Act {
    act(move |_, _, _| {
        let mut settings = client::controller_settings();
        change(&mut settings);
        client::set_controller_settings(settings);
    })
}

pub(super) fn controller_toggle(key: &str, label: &str, value: bool, field: fn(&mut client::ControllerSettings) -> &mut bool) -> Row {
    toggle(
        key,
        label,
        "",
        value,
        controller_change(move |settings| {
            let current = field(settings);
            *current = !*current;
        }),
    )
}

pub(super) fn deadzone(key: &str, label: &str, value: f32, field: fn(&mut client::PadCalibration) -> &mut f32) -> Row {
    let cur = (value * 20.0).round().clamp(0.0, 10.0) as usize;
    choice(
        key,
        label,
        t!("Left/Right adjusts by 5% (0%–50%)."),
        format!("{}%", cur * 5),
        cur == 0,
        cur == 10,
        step_act(move |_, _, _, delta| {
            let mut settings = client::controller_settings();
            let v = field(&mut settings.calibration);
            let now = (*v * 20.0).round().clamp(0.0, 10.0) as usize;
            let next = step_index(11, now, delta, delta > 1);
            *v = next as f32 / 20.0;
            client::set_controller_settings(settings);
        }),
    )
}

pub(super) fn controller_cloud_row() -> Row {
    Row::Info {
        label: t!("Controller layout cloud sync").into(),
        value: t!("Local layouts only; upload and restore are not supported.").into(),
    }
}

pub(super) fn steam_controller_inventory_first(mut rows: Vec<Row>, calibration: Row) -> Vec<Row> {
    // Controller root starts with the detected-count status and refresh.
    // A connected device can also own a choice. Split at the first actual
    // global setting, never at an arbitrary device row based on widget type.
    if matches!(rows.first(), Some(Row::Info { .. }))
        && matches!(rows.get(1), Some(Row::Button { key, .. }) if key == "ctrl-refresh")
        && let Some(first_global) = rows.iter().position(|r|
            matches!(r, Row::Choice { key, .. } if key == "ctrl-shortcuts" || key == "ctrl-hints"))
    {
        let refresh = rows.remove(1);
        // Before Refresh are inventory devices and its native entry actions.
        // Functional tuning (including paddle mappings) belongs behind Advanced.
        let tail = rows.split_off(first_global - 1);
        rows.extend([refresh, calibration]);
        rows.extend(tail);
    } else {
        rows.insert(0, calibration);
    }
    rows
}

pub(super) fn controller_calibration_row_id(key: &str) -> Id {
    Id::unique(("bp-set-row", CONTROLLER, key))
}

pub(super) fn controller_calibration_title() -> &'static str {
    t!("Calibration & Test")
}

pub(super) fn controller_calibration_scope(bp: &BigPicture) -> bool {
    bp.is_steam_skin() && bp.page() == Page::Settings && bp.settings.section == CONTROLLER
        && !bp.in_game() && bp.playback == crate::bigpicture::Playback::Idle
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.launch_dialog
        && !bp.osk_open()
        && bp.settings.eject_confirm.is_none() && bp.settings.signout_guard.is_none()
}

pub(super) fn controller_calibration_active(bp: &BigPicture) -> bool {
    controller_calibration_scope(bp) && bp.settings.controller_calibration_parent.is_some()
}

// Guide cards and wizard steps already resolve the UI language. The Steam-skin
// painter and the standard row builder both consume the same display value.
pub(super) fn panel_text(text: controller_wizard::Text) -> &'static str { text }

pub(super) fn panel_title(panel: ControllerPanel) -> &'static str {
    match panel {
        ControllerPanel::Tests => controller_calibration_title(),
        ControllerPanel::Guide(_) => t!("Steam Input guide"),
        ControllerPanel::Calibration(_) => t!("Calibration and advanced settings"),
    }
}

pub(super) fn panel_entry(panel: ControllerPanel) -> &'static str {
    match panel {
        ControllerPanel::Tests => CONTROLLER_CALIBRATION_ENTRY,
        ControllerPanel::Guide(_) => "ctrl-guide-entry",
        ControllerPanel::Calibration(_) => "ctrl-wizard-entry",
    }
}

pub(super) fn panel_button(key: &str, icon: &'static str, label: &str, act: Act) -> Row {
    Row::Button { key: key.into(), icon, label: label.into(), danger: false, checked: false, act }
}

pub(super) fn current_controller_panel(bp: &BigPicture) -> Option<ControllerPanel> {
    if !controller_calibration_scope(bp) { return None; }
    bp.settings.controller_calibration_parent.as_ref().map(|p| p.panel)
}

pub(super) fn controller_panel_rows(bp: &mut BigPicture, ctx: &egui::Context, panel: ControllerPanel) -> Vec<Row> {
    use controller_wizard::Step;
    let mut out = Vec::new();
    match panel {
        ControllerPanel::Tests => {
            let has_selected = bp.settings.controller_calibration_parent.as_ref()
                .and_then(|parent| parent.return_hub.as_ref())
                .and_then(|hub| hub.device.as_ref()).is_some();
            let mut devices = if has_selected {
                let live = client::poll_controllers();
                bp.settings.controller_cache = Some((Instant::now(), live.clone()));
                live
            } else {
                bp.settings.observe_controllers(bp.pads, ctx).0.clone()
            };
            let selected = bp.settings.controller_calibration_parent.as_mut()
                .and_then(|parent| parent.return_hub.as_mut())
                .and_then(|hub| hub.device.as_mut());
            if let Some(device) = selected {
                let index = device.observe(&devices.controllers);
                // Keep the snapshot's real selected instance; the existing
                // TestRequest revalidates its full live address at activation.
                devices.controllers = index.map(|i| vec![devices.controllers[i].clone()])
                    .unwrap_or_default();
            }
            return controller_calibration_rows(bp, &devices);
        }
        ControllerPanel::Guide(page) => {
            let card = page.card();
            out.push(Row::Info { label: format!("{}/5 · {}", page.number(), panel_text(card.title)),
                value: panel_text(card.body).into() });
            out.push(Row::Info { label: t!("Example binding").into(), value: panel_text(card.example).into() });
        }
        ControllerPanel::Calibration(step) => {
            let tip = match step {
                Step::LeftStick | Step::RightStick => t!("Release this stick and check for drift in the live input test. Increase its deadzone only until drift stops. Adjustments change the global default immediately."),
                Step::Gyro => t!("Set the motion-capable controller on a stable surface. Open its input test and select Calibrate. No samples are taken just by opening this step."),
                Step::Haptics => t!("Game rumble and interface haptics have separate global settings. Adjustments apply immediately; opening this page does not test the motors."),
            };
            out.push(Row::Info { label: format!("{}/4 · {}", step.number(), panel_text(step.title())), value: tip.into() });
            match step {
                Step::LeftStick | Step::RightStick => {
                    let cfg = client::controller_settings().calibration;
                    out.push(if step == Step::LeftStick {
                        deadzone("ctrl-ldz", panel_text(step.title()), cfg.left_deadzone, |c| &mut c.left_deadzone)
                    } else {
                        deadzone("ctrl-rdz", panel_text(step.title()), cfg.right_deadzone, |c| &mut c.right_deadzone)
                    });
                    let devices = bp.settings.observe_controllers(bp.pads, ctx).0.clone();
                    out.extend(input_selector_rows(pad_test::device_rows(
                        bp, &devices, pad_test::TestOrigin::WizardObserve,
                    )));
                    out.push(controller_refresh_row());
                }
                Step::Gyro => {
                    let devices = bp.settings.observe_controllers(bp.pads, ctx).0.clone();
                    out.extend(pad_test::wizard_gyro_rows(bp, &devices));
                    out.push(controller_refresh_row());
                }
                Step::Haptics => {
                    let cal = client::controller_settings().calibration;
                    out.push(controller_toggle("ctrl-rumble", t!("Game rumble"), cal.rumble_enabled, |c| &mut c.calibration.rumble_enabled));
                    out.push(pad_details::rumble_intensity_row());
                    out.push(pad_details::ui_haptics_row());
                }
            }
        }
    }
    out.push(panel_button("ctrl-wizard-next", icons::CARET_RIGHT,
        if panel.next().is_some() { t!("Next") } else { t!("Finish") }, Act::ControllerPanelNext));
    out.push(panel_button("ctrl-wizard-prev", icons::CARET_LEFT, t!("Back"), Act::BackControllerCalibration));
    out
}

pub(super) fn focus_controller_panel(bp: &mut BigPicture, panel: ControllerPanel) {
    use controller_wizard::Step;
    // Row indices count focusable rows, not leading information cards.
    let key = match panel {
        ControllerPanel::Tests => CONTROLLER_CALIBRATION_BACK,
        ControllerPanel::Guide(_) => "ctrl-wizard-next",
        ControllerPanel::Calibration(Step::LeftStick) => "ctrl-ldz",
        ControllerPanel::Calibration(Step::RightStick) => "ctrl-rdz",
        ControllerPanel::Calibration(Step::Gyro) => "ctrl-refresh",
        ControllerPanel::Calibration(Step::Haptics) => "ctrl-rumble",
    };
    let sc = bp.scroller("rows");
    sc.pos = 0.0;
    sc.target = 0.0;
    bp.settings.controller_calibration_transition = Some((controller_calibration_row_id(key),
        if matches!(panel, ControllerPanel::Calibration(Step::Gyro)) { None } else { Some(0) }));
    bp.settings.rows_paused = None;
}

pub(super) fn navigate_controller_panel(bp: &mut BigPicture, forward: bool) -> bool {
    let Some(panel) = current_controller_panel(bp) else { return false };
    if bp.settings.input_test.is_some() { return false; }
    let dest = if forward { panel.next() } else { panel.previous() };
    if let Some(dest) = dest {
        bp.settings.controller_calibration_parent.as_mut().unwrap().panel = dest;
        focus_controller_panel(bp, dest);
        true
    } else {
        close_controller_calibration(bp)
    }
}

pub(super) fn open_controller_calibration(bp: &mut BigPicture) -> bool {
    open_controller_panel(bp, ControllerPanel::Tests)
}

pub(super) fn open_controller_panel(bp: &mut BigPicture, panel: ControllerPanel) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.controller_hub.is_some() || bp.settings.input_test.is_some()
    {
        return false;
    }
    let row_index = bp.settings.last_row_index;
    let sc = bp.scroller("rows");
    let (scroll, scroll_target) = (sc.pos, sc.target);
    bp.settings.controller_calibration_parent = Some(ControllerCalibrationParent { return_hub: None, panel, row_index, scroll, scroll_target });
    focus_controller_panel(bp, panel);
    true
}

pub(super) fn close_controller_calibration(bp: &mut BigPicture) -> bool {
    if !controller_calibration_active(bp) || bp.settings.input_test.is_some() {
        return false;
    }
    let Some(parent) = bp.settings.controller_calibration_parent.take() else { return false };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    crate::bigpicture::odin::controller_target::diagnostics::finish(bp);
    let row = if let Some(hub) = parent.return_hub {
        if hub.pane == HubPane::Details {
            restore_device_card(bp, hub);
            return true;
        }
        bp.settings.controller_hub = Some(hub);
        controller_calibration_row_id(gap3::HUB_GUIDE)
    } else {
        controller_calibration_row_id(panel_entry(parent.panel))
    };
    bp.settings.controller_calibration_transition = Some((row, parent.row_index));
    bp.settings.rows_paused = Some(row);
    let sc = bp.scroller("rows");
    sc.pos = parent.scroll;
    sc.target = parent.scroll_target;
    true
}

pub(super) fn open_hub_guide(bp: &mut BigPicture) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.input_test.is_some()
        || bp.settings.controller_calibration_parent.is_some()
        || !bp.settings.controller_hub.as_ref().is_some_and(|h| h.pane == HubPane::Overview) {
        return false;
    }
    let hub = bp.settings.controller_hub.take();
    if open_controller_panel(bp, ControllerPanel::GUIDE) {
        bp.settings.controller_calibration_parent.as_mut().expect("opened guide").return_hub = hub;
        true
    } else {
        bp.settings.controller_hub = hub;
        false
    }
}

pub(super) fn apply_controller_calibration_transition(bp: &mut BigPicture) {
    if let Some((id, index)) = bp.settings.controller_calibration_transition.take() {
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = index;
    }
}

pub(super) fn hub_title(pane: HubPane) -> &'static str {
    match pane {
        HubPane::Overview => t!("Controller settings"),
        HubPane::Layout => t!("Button layout"),
        HubPane::Quick => t!("Quick settings"),
        HubPane::Help => t!("Layout help"),
        HubPane::Details => t!("Controller details"),
    }
}

pub(super) fn hub_button(key: &str, label: &str, action: Act) -> Row {
    Row::Button { key: key.into(), icon: icons::CONTROLLER, label: label.into(),
        danger: false, checked: false, act: action }
}

pub(super) fn hub_bookmark(bp: &mut BigPicture) -> HubBookmark {
    let row_index = bp.settings.last_row_index;
    let sc = bp.scroller("rows");
    HubBookmark { row_index, scroll: sc.pos, scroll_target: sc.target }
}

pub(super) fn hub_focus(bp: &mut BigPicture, key: &str, parent: Option<HubBookmark>) {
    let id = controller_calibration_row_id(key);
    let (index, pos, target) = parent.map(|p| (p.row_index, p.scroll, p.scroll_target))
        .unwrap_or((Some(0), 0.0, 0.0));
    bp.settings.controller_calibration_transition = Some((id, index));
    bp.settings.rows_paused = Some(id);
    let sc = bp.scroller("rows");
    sc.pos = pos;
    sc.target = target;
}

pub(super) fn open_hub(bp: &mut BigPicture) {
    if !controller_calibration_scope(bp) || bp.settings.controller_calibration_parent.is_some()
        || bp.settings.input_test.is_some() || bp.settings.controller_hub.is_some() {
        return;
    }
    let root = hub_bookmark(bp);
    bp.settings.controller_hub = Some(ControllerHub { profile: HubProfile::default(),
        pane: HubPane::Overview, template: Default::default(), root, overview: None, device: None });
    hub_focus(bp, HUB_BACK, None);
}

pub(super) fn enter_hub_pane(bp: &mut BigPicture, pane: HubPane) {
    if !matches!(bp.settings.controller_hub.as_ref().map(|h| h.pane), Some(HubPane::Overview))
        || matches!(pane, HubPane::Overview | HubPane::Details) { return; }
    let parent = hub_bookmark(bp);
    let hub = bp.settings.controller_hub.as_mut().expect("open overview");
    hub.overview = Some(parent);
    hub.pane = pane;
    hub_focus(bp, HUB_BACK, None);
}

pub(super) fn back_hub(bp: &mut BigPicture) -> bool {
    if !controller_calibration_scope(bp) || bp.settings.input_test.is_some() { return false; }
    let Some(mut hub) = bp.settings.controller_hub.take() else { return false };
    let pane = hub.pane;
    if pane == HubPane::Details {
        restore_device_card(bp, hub);
    } else if pane == HubPane::Overview {
        hub_focus(bp, HUB_ENTRY, Some(hub.root));
    } else {
        let parent = hub.overview.take();
        hub.pane = HubPane::Overview;
        bp.settings.controller_hub = Some(hub);
        let source = match pane {
            HubPane::Layout => HUB_LAYOUT, HubPane::Help => GAP2_HUB_HELP, _ => HUB_QUICK,
        };
        hub_focus(bp, source, parent);
    }
    true
}

pub(super) fn hub_family_toggle(profile: HubProfile, cfg: &client::ControllerSettings) -> Row {
    match profile {
        HubProfile::SteamOs => controller_toggle("ctrl-hub-gyro", t!("Gyroscope (global)"),
            cfg.calibration.gyro_enabled, |c| &mut c.calibration.gyro_enabled),
        HubProfile::Xbox => controller_toggle("ctrl-hub-xbox", t!("Steam Input for Xbox controllers"),
            cfg.families.xbox, |c| &mut c.families.xbox),
    }
}

pub(super) fn hub_rows(profile: HubProfile, pane: HubPane, preview: client::pads::templates::ControllerTemplateId,
    cfg: &client::ControllerSettings) -> Vec<Row> {
    use client::pads::templates::ControllerTemplateId;
    let locale = i18n::language().code();
    let back_label = if pane == HubPane::Overview { t!("Back to Controller")
        } else { t!("Back to controller settings") };
    let mut rows = vec![hub_button(HUB_BACK, back_label, act(|bp, _, _| { back_hub(bp); }))];
    match pane {
        HubPane::Details => unreachable!("device details use their live inventory renderer"),
        HubPane::Overview => {
            let profiles = [HubProfile::SteamOs, HubProfile::Xbox];
            let i = usize::from(profile == HubProfile::Xbox);
            rows.push(choice("ctrl-hub-profile", t!("Settings view"),
                t!("Browsing a view does not switch hardware."),
                ["SteamOS", "Xbox"][i].into(), i == 0, i == 1,
                menu_step(["SteamOS", "Xbox"], Some(i), move |bp, _, _, change| {
                    if let Some(h) = &mut bp.settings.controller_hub {
                        h.profile = change.item(&profiles, h.profile);
                    }
                })));
            rows.push(hub_button(HUB_LAYOUT, hub_title(HubPane::Layout),
                act(|bp, _, _| enter_hub_pane(bp, HubPane::Layout))));
            rows.push(hub_button(HUB_QUICK, hub_title(HubPane::Quick),
                act(|bp, _, _| enter_hub_pane(bp, HubPane::Quick))));
            // Keep the same help target if zoom or contrast changes mid-guide.
            rows.push(hub_button(gap3::HUB_GUIDE, panel_title(ControllerPanel::GUIDE),
                act(|bp, _, _| { open_hub_guide(bp); })));
        }
        HubPane::Layout => {
            // Preview only: a global Settings page has no app ID, so never write a per-game template.
            let templates = ControllerTemplateId::ALL;
            let i = templates.iter().position(|t| *t == preview).unwrap_or(0);
            rows.push(choice("ctrl-hub-template", t!("Preview button layout"),
                t!("Read-only. Apply a game-specific template on the game's controller page."),
                preview.name(locale).into(), i == 0, i + 1 == templates.len(),
                menu_step(templates.map(|t| t.name(locale)), Some(i), move |bp, _, _, change| {
                    if let Some(h) = &mut bp.settings.controller_hub {
                        h.template = change.item(&templates, h.template);
                    }
                })));
            let template = preview.template();
            rows.push(Row::Info { label: t!("Layout description").into(),
                value: template.description(locale).into() });
            for binding in &template.bindings {
                rows.push(Row::Info { label: binding.source.label(locale).into(),
                    value: match &binding.click_action {
                        Some(action) => format!("{:?} · {}", binding.mode, action),
                        None => format!("{:?}", binding.mode),
                    } });
            }
            rows.push(controller_toggle("ctrl-hub-face-layout", t!("Nintendo face-button layout (global)"),
                cfg.calibration.nintendo_layout, |c| &mut c.calibration.nintendo_layout));
        }
        HubPane::Help => {
            rows.push(Row::Info { label: t!("Current button layout").into(),
                value: t!("Button layout previews the bindings. Open a game's controller page to apply a per-game layout.").into() });
            rows.push(Row::Info { label: hub_title(HubPane::Quick).into(),
                value: t!("Quick settings change the global controller configuration, not an individual game's layout.").into() });
        }
        HubPane::Quick => {
            rows.push(hub_family_toggle(profile, cfg));
            rows.push(controller_toggle("ctrl-hub-rumble", t!("Vibration (global)"),
                cfg.calibration.rumble_enabled, |c| &mut c.calibration.rumble_enabled));
            rows.push(deadzone("ctrl-hub-deadzone", t!("Left stick deadzone (global)"),
                cfg.calibration.left_deadzone, |c| &mut c.left_deadzone));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                // Separate from the view selector: this explicitly edits the real launch default.
                use client::pads::emulation::EmulatedDevice;
                let targets = EmulatedDevice::ARMADA_IP_TARGETS;
                let current = game_input::effective_global_target();
                let i = targets.iter().position(|target| *target == current).unwrap_or(0);
                rows.push(choice("ctrl-hub-launch-target", t!("Default virtual controller"),
                    t!("Used by games without an override."),
                    current.label().into(), i == 0, i + 1 == targets.len(),
                    menu_step(targets.map(EmulatedDevice::label), Some(i), move |bp, f, ctx, change| {
                        let current = game_input::effective_global_target();
                        let next = change.item(&targets, current);
                        let result = game_input::set_global_target(next);
                        if next != current && result.is_ok() { refresh_controller_inventory(bp, ctx); }
                        f.actions.extend(controller_save_notice(result));
                    })));
            }
        }
    }
    rows
}

pub(super) fn controller_refresh_row() -> Row {
    Row::Button {
        key: "ctrl-refresh".into(),
        icon: icons::REFRESH,
        label: t!("Refresh controllers").into(),
        danger: false,
        checked: false,
        act: act(|bp, _, ctx| refresh_controller_inventory(bp, ctx)),
    }
}

// Base the empty state on the real selector, not on the number of detected
// devices: a present device need not expose an addressable input endpoint.
fn input_selector_rows(tests: Vec<Row>) -> Vec<Row> {
    if tests.is_empty() {
        vec![Row::Info {
            label: t!("Test Device Inputs").into(),
            value: t!("Input unavailable").into(),
        }]
    } else {
        tests
    }
}

pub(super) fn controller_calibration_rows(bp: &BigPicture, snapshot: &client::DetectionSnapshot) -> Vec<Row> {
    let mut rows = vec![
        Row::Button {
            key: CONTROLLER_CALIBRATION_BACK.into(),
            icon: icons::CARET_LEFT,
            label: t!("Controller").into(),
            danger: false,
            checked: false,
            act: Act::BackControllerCalibration,
        },
    ];
    rows.extend(input_selector_rows(pad_test::device_rows(
        bp, snapshot, pad_test::TestOrigin::CalibrationReadOnly,
    )));
    rows.push(controller_refresh_row());
    rows
}

#[cfg(test)]
mod ui_w06_settings_controller {
    use super::*;

    fn fixture_pad(id: &str) -> client::DetectedController {
        client::DetectedController {
            id: id.into(), name: "Twin".into(), backend: "SDL3",
            family: client::ControllerFamily::Xbox, vendor_id: 0, product_id: 0,
            connection: client::ConnectionKind::Wired, slot: None, battery_percent: None,
            has_rumble: false, has_gyro: false, live: Default::default(),
        }
    }

    fn fixture_page() -> BigPicture {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        bp
    }

    #[test]
    fn ui_w13_details_calibration_back_targets_instance_not_same_name_or_old_index() {
        let mut bp = fixture_page();
        let mut snapshot = client::DetectionSnapshot::default();
        snapshot.controllers = vec![fixture_pad("twin-a"), fixture_pad("twin-b")];
        let instance = pad_details::ControllerInstance::current(&snapshot.controllers, &snapshot.controllers[1]).unwrap();
        let target = controller_calibration_row_id(&instance.row_key());
        bp.settings.last_row_index = Some(1);
        bp.settings.controller_cache = Some((Instant::now(), snapshot.clone()));
        assert!(begin_device_details(&mut bp, instance, &snapshot));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(DEVICE_BACK)));
        assert!(open_device_calibration(&mut bp));
        assert_eq!(current_controller_panel(&bp), Some(ControllerPanel::Tests));
        snapshot.controllers.swap(0, 1);
        bp.settings.controller_cache = Some((Instant::now(), snapshot));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert!(bp.settings.controller_hub.is_none());
        assert_eq!(current_controller_panel(&bp), None);
        assert_eq!(bp.focus.current, Some(target));
        assert_eq!(bp.settings.last_row_index, None);
    }

    #[test]
    fn ui_w13_disappearing_controller_never_returns_focus_to_the_remaining_twin() {
        let mut bp = fixture_page();
        let mut snapshot = client::DetectionSnapshot::default();
        snapshot.controllers = vec![fixture_pad("twin-a"), fixture_pad("twin-b")];
        let instance = pad_details::ControllerInstance::current(&snapshot.controllers, &snapshot.controllers[1]).unwrap();
        assert!(begin_device_details(&mut bp, instance, &snapshot));
        snapshot.controllers.pop();
        bp.settings.controller_cache = Some((Instant::now(), snapshot));
        assert!(!open_device_calibration(&mut bp));
        assert!(consume_active_settings_back(&mut bp));
        apply_controller_calibration_transition(&mut bp);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(gap18_inventory::ADD)));
    }

    #[test]
    fn connected_device_choice_does_not_start_advanced_settings() {
        let picker = |key| choice(key, "Selector", "", "1".into(), true, false,
            menu_step(["1", "2"], Some(0), |_, _, _, _| {}));
        let rows = vec![Row::Info { label: "Controllers".into(), value: "1".into() },
            controller_refresh_row(), picker("fixture-connected-device"),
            picker("ctrl-order-pad-a"), picker("ctrl-hints")];
        let rows = steam_controller_inventory_first(rows, hub_button("fixture-calibration", "",
            Act::BackControllerCalibration));
        let refresh = rows.iter().position(|r| matches!(r, Row::Button { key, .. } if key == "ctrl-refresh")).unwrap();
        let pos = |name: &str| rows.iter().position(|r| matches!(r, Row::Choice { key, .. } if key == name)).unwrap();
        assert!(pos("fixture-connected-device") < refresh);
        assert!(pos("ctrl-order-pad-a") < refresh);
        assert!(pos("ctrl-hints") > refresh);
    }

    #[test]
    fn device_detail_back_uses_the_opening_id_not_the_old_row_number() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open_settings_at(CONTROLLER, 0.0);
        apply_live_skin_with_path(&ctx, &mut bp.settings, ActiveSkin::SteamGameMode, None);
        bp.sync_skin_with_ctx(&ctx);
        let pad = client::DetectedController {
            id: "sdl-41".into(), name: "Pad".into(), family: client::ControllerFamily::Xbox,
            vendor_id: 0x45e, product_id: 0x28e, connection: client::ConnectionKind::Wireless,
            slot: Some(0), battery_percent: None, backend: "SDL3", has_rumble: true,
            has_gyro: false, live: Default::default(),
        };
        let mut visit = DeviceDetailVisit {
            endpoint: pad_details::DetailEndpoint::select(std::slice::from_ref(&pad), &pad).unwrap(),
            name: pad.name.clone(),
            lost: false,
        };
        let mut twin = pad.clone();
        twin.id = "sdl-42".into();
        let mut reordered = pad.clone();
        reordered.slot = Some(1);
        bp.settings.last_row_index = Some(4);
        bp.scroller("rows").pos = 79.0;
        assert!(open_controller_panel(&mut bp, ControllerPanel::Tests));
        assert!(consume_active_settings_back(&mut bp));
        let key = detail_return_key(&visit, &[twin.clone(), reordered]);
        assert_eq!(key, visit.endpoint.card_key());
        focus_device_detail(&mut bp, &key, None);
        assert_eq!(bp.focus.current, Some(controller_calibration_row_id(&key)));
        assert_eq!(bp.settings.last_row_index, None);
        assert_eq!(bp.scroller("rows").pos, 79.0);
        assert_eq!(detail_return_key(&visit, &[twin]), "ctrl-refresh");
        visit.lost = true;
        assert_eq!(detail_return_key(&visit, &[pad]), "ctrl-refresh");
    }

    #[test]
    fn input_selector_has_no_action_without_a_real_target() {
        let rows = input_selector_rows(Vec::new());
        assert!(matches!(rows.as_slice(), [Row::Info { label, value }]
            if label == t!("Test Device Inputs") && value == t!("Input unavailable")));
        let rows = input_selector_rows(vec![controller_refresh_row()]);
        assert!(matches!(rows.as_slice(), [Row::Button { key, .. }] if key == "ctrl-refresh"));
    }
}

#[cfg(test)]
mod persist_feedback_tests {
    use super::*;

    #[test]
    fn new_target_generation_invalidates_even_at_fixed_controller_count() {
        let ctx = egui::Context::default();
        let mut state = SettingsState::default();
        assert!(!consume_target_generation(&mut state, &ctx, 3));
        state.controller_cache = Some((Instant::now(), Default::default()));
        state.controller_count = Some(2);
        assert!(!consume_target_generation(&mut state, &ctx, 3));
        assert!(state.controller_cache.is_some());
        assert!(consume_target_generation(&mut state, &ctx, 4));
        assert!(state.controller_cache.is_none());
        assert_eq!(state.controller_count, Some(2));
        assert!(!consume_target_generation(&mut state, &ctx, 4));
    }

    #[test]
    fn controller_write_failure_emits_a_toast_and_success_is_quiet() {
        let err = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(controller_save_notice(Err(err)), Some(Action::Toast(text)) if !text.is_empty()));
        assert!(controller_save_notice(Ok(())).is_none());
    }
}

#[cfg(test)]
mod qam_reorder_tests {
    use super::*;

    #[test]
    fn reorder_choice_is_retained_in_steam_advanced_not_the_device_inventory() {
        let picker = |key| choice(key, "P1", "", "P1".into(), true, false,
            menu_step(["P1", "P2"], Some(0), |_, _, _, _| {}));
        let grouped = |advanced| {
            let rows = vec![
                Row::Info { label: "Controllers".into(), value: "2".into() },
                controller_refresh_row(), picker("ctrl-order-pad-a"), picker("ctrl-shortcuts"), picker("ctrl-hints"),
            ];
            gap18_inventory::project(steam_controller_inventory_first(rows,
                hub_button("fixture-calibration", "", act(|_, _, _| {}))), advanced)
        };
        let has_order = |rows: &[Row]| rows.iter().any(|r|
            matches!(r, Row::Choice { key, .. } if key == "ctrl-order-pad-a"));
        assert!(!has_order(&grouped(false)));
        assert!(has_order(&grouped(true)));
        assert!(!grouped(false).iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "ctrl-hints")));
    }

    #[test]
    fn both_skins_expose_all_paddles_and_atomic_edits_preserve_game_overrides() {
        use client::pads::reorder::{Paddle, PaddleAction, PaddleConfig, PaddleMapping};
        // Isolate the client's process-wide snapshot and profile, as on the real
        // path; don't replace files in a developer's own config or poll devices.
        const CHILD: &str = "AURORA_W24A_PADDLE_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = concat!(module_path!(), "::both_skins_expose_all_paddles_and_atomic_edits_preserve_game_overrides");
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name.split_once("::").unwrap().1, "--test-threads=1"])
                .env(CHILD, "1").env_remove("AURORA_ODIN_SESSION").output().unwrap();
            let out = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success() && out.contains("1 passed"), "{out} {}", String::from_utf8_lossy(&child.stderr));
            return;
        }
        let profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"])
            .unwrap().expect("isolated private config");
        assert_eq!(client::store::config_dir(), profile.path());
        let path = profile.path().join("paddle_config.json");
        let binding = PaddleMapping::new(PaddleAction::R3, PaddleAction::L3, PaddleAction::Rb, PaddleAction::Lb);
        let mut initial = PaddleConfig::default();
        initial.set_app_override(570, binding).unwrap();
        client::pads::reload_paddle_config(initial.clone()).unwrap();
        let original = std::fs::read(&path).unwrap();

        for skin in [ActiveSkin::AuroraDefault, ActiveSkin::SteamGameMode] {
            let steam = skin.is_steam_game_mode();
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.open_settings_at(CONTROLLER, 0.0);
            bp.skin.set_skin(skin);
            bp.sync_skin_with_ctx(&ctx);
            let rows = controller_root_rows(&mut bp, &ctx, steam, &Default::default(),
                &Default::default(), &Default::default());
            let pos = |needle: &str| rows.iter().position(|r| matches!(r,
                Row::Choice { key, .. } | Row::Button { key, .. } if key == needle)).unwrap();
            let (curve, trigger, first, last, reset) = (pos("ctrl-curve-left"), pos("ctrl-trig-soft"),
                pos("ctrl-paddle-1"), pos("ctrl-paddle-4"), pos("ctrl-reset"));
            assert!(curve < first && trigger < first && first + 3 == last && last < reset);
            let rows = settings_rows_for_skin(&bp, rows, steam);
            let rows = if steam { gap18_inventory::project(rows, true) } else { rows };
            let keys: Vec<_> = rows.iter().filter_map(|r| match r {
                Row::Choice { key, step, .. } if key.starts_with("ctrl-paddle-") => {
                    assert_eq!(step.menu.as_ref().unwrap().entries.len(), PaddleAction::ALL.len());
                    Some(key.as_str())
                }
                _ => None,
            }).collect();
            assert_eq!(keys, ["ctrl-paddle-1", "ctrl-paddle-2", "ctrl-paddle-3", "ctrl-paddle-4"]);
        }
        assert_eq!(std::fs::read(&path).unwrap(), original, "rendering alone must not persist");
        for (i, paddle) in Paddle::ALL.into_iter().enumerate() {
            pad_details::save_global_paddle(paddle, ChoiceChange::Pick(i + 1)).unwrap();
            let disk = PaddleConfig::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(disk.global.get(paddle), PaddleAction::ALL[i + 1]);
            assert_eq!(disk.per_game, initial.per_game);
            assert_eq!(disk, client::pads::paddle_config());
        }
        // Atomic writer rejects invalid profiles without replacing the last good file
        // or publishing a different binding to an active client.
        let before = std::fs::read(&path).unwrap();
        let active = client::pads::paddle_config();
        let mut invalid = active.clone();
        invalid.version += 1;
        assert!(client::pads::reload_paddle_config(invalid).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
        assert_eq!(client::pads::paddle_config(), active);
    }

    #[test]
    fn qam_reorder_request_is_one_shot_and_unavailable_message_is_read_only() {
        let ctx = egui::Context::default();
        assert!(!take_qam_reorder_focus(&ctx));
        ctx.data_mut(|data| data.insert_temp(egui::Id::unique("bp_qam_reorder_focus"), true));
        assert!(take_qam_reorder_focus(&ctx));
        assert!(!take_qam_reorder_focus(&ctx));
        assert!(matches!(reorder_unavailable(), Row::Info { value, .. }
            if value == t!("Connect two or more controllers to reorder player slots.")));
    }
}
