//! Display, resolution, and color settings.
use super::*;
use color_pass::DISPLAY_VIBRANCY_STEPS;
use super::system::{report_settings_save, save_settings_json};
use display_ergonomics::{NightControl, NightTint, NightWallTime};

#[path = "reader.rs"]
mod reader_panel;
pub(super) use reader_panel::{language_picker_reader_known, rail_readback_scope as reader_rail_scope};
#[cfg(test)]
pub(super) use reader_panel::seed_test_rail_readback;
pub(in crate::bigpicture) use reader_panel::{apply_reader_view,reader_view_snapshot,reader_view_hint_allowed,layout_reader_view_hint,paint_reader_view_hint};
mod color_editor;
#[cfg(all(target_os="linux",target_arch="aarch64"))]
mod internal_mode;

fn color_preset_label(preset: color_pass::ColorPreset) -> &'static str {
    use color_pass::ColorPreset;
    match preset {
        ColorPreset::Native => t!("Native|color preset"),
        ColorPreset::Srgb => t!("sRGB|color preset"),
        ColorPreset::Boosted => t!("Boosted|color preset"),
        ColorPreset::Custom => t!("Custom"),
    }
}

fn hdr_guard_notice(guard: color_pass::HdrColorGuard) -> Option<&'static str> {
    if guard.hdr_active {
        Some(t!("HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."))
    } else if guard.auto_hdr_active {
        Some(t!("Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix)."))
    } else {
        None
    }
}

// Calibration register counts are diagnostic values, not refresh-rate choices.
fn refresh_calibration_subtitle(status: Option<&panel_refresh::PanelCalibrationStatus>) -> &'static str {
    match status {
        Some(st) if st.supported && st.has_saved_overrides() => t!("Calibrated"),
        Some(st) if st.supported => t!("Factory default"),
        _ => t!("Read-only · Standard panel timing"),
    }
}

fn hdr_readout(_guard: color_pass::HdrColorGuard, sampled: RuntimeOutputFeedback) -> Row {
    // Neither a protective latch nor an independent preference can label a
    // physical mapping. Use exactly the same pair of labels as QAM.
    let value = format!("{}\n{}", sampled.signaling_readout(), sampled.mapping_readout());
    Row::Info { label: t!("HDR Color Guard").into(), value }
}

type RuntimeOutputFeedback = color_pass::ColorOutputObservation;

fn scoped_output_feedback() -> RuntimeOutputFeedback { scoped_output_feedback_for_wake(current_wake_epoch()) }

fn scoped_output_feedback_for_wake(wake: u64) -> RuntimeOutputFeedback {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        color_pass::scoped_color_feedback_for_wake(wake).map(|sample| sample.color_observation())
            .unwrap_or(RuntimeOutputFeedback { managed: true, mapping: color_pass::OutputColorMapping::Unconfirmed,
                ..Default::default() })
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = wake; RuntimeOutputFeedback::default() }
}

fn refresh_display_feedback(ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        let wake = current_wake_epoch();
        crate::odin_sway::feedback::schedule_display_feedback(ctx, wake);
        if current_wake_epoch() == wake {
            // The broker serializes a guard release with native OUTPUT
            // revocation. Pending/expired/legacy unknown protects both stages
            // but is not evidence of HDR or direct scanout in the readout.
            crate::odin_sway::feedback::publish_live_display_protection(wake);
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let _ = ctx;
}

/// Current scope/TTL only. Unknown isn't evidence of either HDR or SDR.
pub(in crate::bigpicture) fn display_hdr_output_sample(_ctx: &egui::Context) -> Option<bool> {
    scoped_output_feedback().hdr
}

fn direct_scanout_protected(feedback: RuntimeOutputFeedback, legacy: bool) -> bool {
    if feedback.managed { feedback.direct_scanout.unwrap_or(true) } else { legacy }
}

fn hdr_feedback_protected(feedback: RuntimeOutputFeedback, independent: bool, legacy: bool) -> bool {
    feedback.hdr_protected(independent, legacy)
}

#[derive(Clone, Copy)]
struct NightClockSample {
    viewport: egui::ViewportId,
    pass: u64,
    wake: u64,
    time: Option<NightWallTime>,
}

fn night_wall_time(ctx: &egui::Context, wake: u64) -> Option<NightWallTime> {
    let key = Id::unique("night-mode-local-wall-clock");
    let viewport = ctx.viewport_id();
    let pass = ctx.cumulative_pass_nr();
    if let Some(cached) = ctx.data(|d| d.get_temp::<NightClockSample>(key))
        .filter(|s| s.viewport == viewport && s.pass == pass && s.wake == wake)
    {
        return cached.time;
    }
    // Absolute and civil time come from the same read. A new wake or pass
    // must never reuse a pre-suspend timestamp or the HUD's HH:MM text.
    let time = NightWallTime::now();
    ctx.data_mut(|d| d.insert_temp(key, NightClockSample { viewport, pass, wake, time }));
    ctx.request_repaint_after(Duration::from_secs(time.map_or(5, NightWallTime::seconds_until_minute)));
    time
}

#[cfg(test)]
fn test_night_sample(minute: u16) -> Option<NightWallTime> {
    NightWallTime::from_parts(i64::from(minute) * 60, minute)
}

// Below 24 is the hour-navigation stage; only an explicit minute pick commits.
pub(super) const NIGHT_MINUTE_PICK: usize = 24;
pub(super) const fn night_minute_key(hour: u8, minute: u8) -> Option<usize> {
    if hour < 24 && minute < 60 { Some(NIGHT_MINUTE_PICK + hour as usize * 60 + minute as usize) } else { None }
}
const fn decode_night_minute(index: usize) -> Option<u16> {
    if index >= NIGHT_MINUTE_PICK && index < NIGHT_MINUTE_PICK + 1440 { Some((index - NIGHT_MINUTE_PICK) as u16) } else { None }
}
fn night_window_pick(change: ChoiceChange, shown: u16) -> Option<u16> {
    let next = match change {
        ChoiceChange::Pick(i) => decode_night_minute(i)?,
        ChoiceChange::Step(delta) => i32::from(shown).saturating_add(delta.signum()).clamp(0, 1439) as u16,
    };
    (next < 1440 && next != shown).then_some(next)
}

fn night_window_note(sdr_editable: bool, cfg: display_ergonomics::NightModeConfig) -> Option<&'static str> {
    let window = cfg.schedule;
    if !sdr_editable {
        Some(night_feedback_text("Schedule locked: confirmed SDR and readable preferences required", "Horaire verrouillé : SDR non confirmé", "Horario bloqueado: SDR sin confirmar", "Расписание заблокировано: SDR не подтверждён", "定时不可编辑：需要确认 SDR 输出并读取已保存设置"))
    } else if !cfg.schedule_enabled() {
        Some(night_feedback_text("Turn on the schedule to edit times", "Activez l’horaire pour modifier les heures", "Activa el horario para editar las horas", "Включите расписание для изменения времени", "开启定时后可编辑起止时间"))
    } else if window.start_minute() == window.end_minute() {
        Some(night_feedback_text("Equal times: Night Mode will not turn on automatically", "Heures identiques : activation automatique désactivée", "Horas iguales: no se activará automáticamente", "При одинаковом времени автоматического включения не будет", "起止时间相同：夜间模式不会自动启用"))
    } else { None }
}

fn night_window_candidate(painted: ColorEditWitness, live: ColorEditWitness, visit: (u64, u64),
    wake: (u64, u64), enabled: bool, is_start: bool, change: ChoiceChange) -> Option<display_ergonomics::NightModeSchedule> {
    if !enabled || visit.0 != visit.1 || wake.0 != wake.1 || painted != live || !live.night_mode.schedule_enabled() {
        return None;
    }
    let window = live.night_mode.schedule;
    let shown = if is_start { window.start_minute() } else { window.end_minute() };
    window.with_exact_endpoint(is_start, night_window_pick(change, shown)?)
}

pub(super) fn night_picker_title(title: &str, minutes: bool) -> String {
    night_picker_title_for(i18n::language(), title, minutes)
}

pub(super) fn night_picker_title_for(lang: i18n::Lang, title: &str, minutes: bool) -> String {
    let units = match lang {
        i18n::Lang::English => ["Hour","Minute"], i18n::Lang::French => ["Heure","Minute"],
        i18n::Lang::Spanish => ["Hora","Minuto"], i18n::Lang::Russian => ["Час","Минута"],
        i18n::Lang::SimplifiedChinese => ["小时","分钟"],
    };
    format!("{title}: {}", units[usize::from(minutes)])
}

pub(super) fn night_hour_label(hour_of_day: u8, minute: u8) -> String {
    if minute == 0 {
        hour(hour_of_day)
    } else {
        format!("{hour_of_day:02}:{minute:02}")
    }
}

fn refresh_rate_label(rate: panel_refresh::OdinRefreshRate) -> String {
    t!("{hz} Hz", hz = rate.as_hz())
}

// The worker also returns a diagnostic when no external display exists.
// Its detail remains available for troubleshooting, never as ordinary status.
#[cfg(any(test, target_os = "linux"))]
fn external_apply_notice(external: bool, expanded: bool, detail: &str, confirmed: bool) -> Option<String> {
    if !external || detail.is_empty() { return None; }
    let message = if saved_display::dock_save_failed(detail) {
        Some(t!("Could not save the dock display profile."))
    } else if !confirmed {
        Some(t!("External display scale not confirmed"))
    } else {
        None
    };
    match (message, expanded) {
        (Some(note), true) => Some(format!("{note}\n{detail}")),
        (None, true) => Some(detail.to_owned()),
        (Some(note), false) => Some(note.to_owned()),
        (None, false) => None,
    }
}

#[cfg(any(test, target_os = "linux"))]
fn dock_plan_summary(
    handheld: Option<&dock_profile::ActiveOutputPlan>,
    receipt: Option<&dock_profile::DockReceipt>,
    source: Option<(&OutputCache, &dock_profile::ModeSnapshot)>,
    now: Instant,
    wake: u64,
    readback_after: Option<Instant>,
) -> (String, Option<String>) {
    let witness = (|| {
        let (cache, snapshot) = source?;
        cache.observation(now, wake, readback_after)?;
        let (scope, external_matches) =
            classify_launcher_output(Some(cache), Some(snapshot), now, wake, readback_after);
        let (mode, connector) = match scope {
            LauncherOutputScope::InternalOnly => (t!("Handheld"), dock_profile::HANDHELD_CONNECTOR),
            LauncherOutputScope::External if external_matches && managed_mode_ready(snapshot) => {
                (t!("Docked External"), snapshot.connector.as_str())
            }
            _ => return None,
        };
        // Confirmation comes from the raw, same-reply mode roster, before
        // inactive duplicates have been discarded by the output parser.
        let output = cache.outputs.iter().find(|out|
            out.id.0 == connector && cache.confirmed_modes.contains(&out.id))?;
        let (width, height, mhz) = output.mode?;
        Some((scope, mode, connector, output, snapshot, dock_profile::OutputMode { width, height, mhz }))
    })();
    let Some((scope, mode, connector, output, snapshot, exact)) = witness else {
        return (t!("Unknown").to_owned(), None);
    };
    if scope == LauncherOutputScope::External {
        // The observed mode and numeric scale belong to this output. A matching
        // saved policy can describe several displays on the same connector;
        // neither its enum nor its sink name is a live device readback.
        if !output.id.stable_external() || output.power != Some(true) {
            return (t!("Unknown").to_owned(), None);
        }
        let timing = exact_output_mode_label(exact);
        let current = match output.scale {
            Some(scale) => format!("{mode} · {connector} ({timing}) · {scale:.2}×"),
            None => format!("{mode} · {connector} ({timing})"),
        };
        let saved = receipt.and_then(|r| {
            let p = r.requested.as_ref()?;
            (r.image_output_generation(output) == Some(snapshot.generation)
                && image_route_confirmed(p, r)
                && output.image_scale_for(p).is_some()).then(|| {
                    let sink = if p.audio_sink.trim().is_empty() { t!("Unknown") } else { p.audio_sink.as_str() };
                    format!("{connector}: {} · {}: {sink}", dock_scaling_label(p.scaling), t!("Audio"))
                })
        });
        return (current, saved);
    }

    let panel = handheld.filter(|p| p.connector_id == connector
        && matches!(&p.mode_state, dock_profile::DockMode::Handheld));
    (t!(
        "{mode} · {connector} ({display}) · {scaling} · {output}",
        mode = mode,
        connector = connector,
        display = exact_output_mode_label(exact),
        scaling = panel.map_or(t!("Unknown"), |p| dock_scaling_label(p.scaling)),
        output = panel.map_or(t!("Unknown"), |p| p.audio_sink.as_str())
    ), None)
}

/// A live observation and an optional saved connector policy are separate,
/// non-interactive rows even when the panel is too narrow for two columns.
fn dock_summary_rows((current, saved): (String, Option<String>)) -> impl Iterator<Item = Row> {
    std::iter::once(Row::Info { label: t!("Dock & External Display Profile").into(), value: current })
        .chain(saved.map(|value| Row::Info { label: t!("Saved settings").into(), value }))
}

// Both stores update the object before persisting it. Publish the candidate
// only after the writer succeeds; the UI must not advertise a failed change.
mod saved_display {
    pub(super) fn commit<T: Clone>(
        live: &mut T,
        write: impl FnOnce(&mut T) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut next = live.clone();
        write(&mut next)?;
        *live = next;
        Ok(())
    }
    // The current dock worker exposes a diagnostic string, not a typed save
    // result. Recognize only its own persistence marker, not generic errors.
    #[cfg(any(test, target_os = "linux"))]
    pub(super) fn dock_save_failed(receipt: &str) -> bool {
        receipt.contains("; profile not saved: ")
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn dock_save_failure_is_not_inferred_from_route_or_device_errors() {
            assert!(!dock_save_failed(
                "DP-1 unavailable; fallback: DSI-1 confirmed"
            ));
            assert!(dock_save_failed(
                "DSI-1 confirmed; profile not saved: disk full"
            ));
        }
        #[test]
        fn only_successful_saves_replace_live_display_state() {
            let mut actual = String::from("baseline");
            let err = commit(&mut actual, |p| {
                *p = "rejected".into();
                Err(std::io::ErrorKind::PermissionDenied.into())
            })
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(actual, "baseline");
            commit(&mut actual, |p| {
                *p = "confirmed".into();
                Ok(())
            })
            .unwrap();
            assert_eq!(actual, "confirmed");
        }
    }
}

fn display_save_error(actions: &mut Vec<Action>, message: &'static str, error: std::io::Error) {
    tracing::warn!(kind=?error.kind(),"display settings save failed");
    actions.push(Action::Toast(message.into()));
}

pub(super) fn display_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, steam_skin: bool) -> Vec<Row> {
    ensure_display_color_loaded(&mut bp.settings, ctx);
    let text_pct = bp.settings.ensure_accessibility_loaded().ui_text_scale_pct;
    super::super::steam_ui::settings_paint::publish_native_text_scale(ctx, text_pct);
    let current_mode = (!bp.in_game()).then(|| if f.app.demo {
        unavailable_display_modes()
    } else { dock_profile::mode_snapshot() });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && let Some(mode) = current_mode.as_ref() {
        crate::odin_sway::feedback::observe_display_mode_hint(current_wake_epoch(), mode.generation,
            &mode.connector, mode.current.map(|m| (m.width,m.height,m.mhz)), managed_mode_ready(mode));
    }
    if !f.app.demo { refresh_display_feedback(ctx); }
    if let Some(rx) = &bp.settings.panel_cal_rx {
        match rx.try_recv() {
            Ok(cal) => {
                bp.settings.panel_cal_cache = Some((Instant::now(), cal));
                bp.settings.panel_cal_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                bp.settings.panel_cal_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    if bp.settings.panel_cal_rx.is_none()
        && bp.settings.panel_cal_cache.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(30))
    {
        bp.settings.panel_cal_rx = Some(start_panel_cal_probe(f, ctx.clone()));
    }
    if let Some(message) = panel_change_notice(ctx) {
        f.actions.push(Action::Toast(message));
    }
    #[cfg(target_os="linux")]
    if let Some(message)=ctx.data_mut(|d|d.remove_temp::<String>(Id::unique("display-route-notice"))) {
        f.actions.push(Action::Toast(message));
    }
    let color_paint = bp.settings.color_edit_witness();
    let color_settings = color_paint.settings.for_controls();
    let output_feedback = scoped_output_feedback();
    let independent = bp.settings.independent_display_hdr_protection();
    let legacy = color_pass::live_output_hdr_active();
    let hdr_protected = hdr_feedback_protected(output_feedback, independent, legacy);
    let hdr_notice = current_color_guard_notice(output_feedback, independent, legacy);
    let preset_idx = color_pass::ColorPreset::ALL
        .iter()
        .position(|p| *p == color_settings.preset)
        .unwrap_or(0);
    let preset_label = color_preset_label(color_settings.preset);
    let vib_idx = color_settings.vibrancy_index();
    let temp_k = color_settings.temperature_k;
    let temp_idx = color_pass::DISPLAY_TEMP_STEPS_K
        .iter()
        .enumerate()
        .min_by_key(|&(_, &t)| t.abs_diff(temp_k))
        .map(|(i, _)| i)
        .unwrap_or(7);
    let night_cfg = color_paint.night_mode;
    let night_kelvin = night_cfg.clamped_kelvin();
    let night_wake = current_wake_epoch();
    let night_time = night_cfg.requires_wall_clock().then(|| night_wall_time(ctx, night_wake)).flatten();
    let manual_active = night_cfg.manual_active_at(night_time);
    let schedule_enabled = night_cfg.schedule_enabled();
    let preview_params = confirmed_night_inputs(&bp.settings.color_engine, night_cfg, night_time,
        &bp.settings.accessibility_cfg).basic;
    if let Some(rx) = &bp.settings.dock_rx {
        match rx.try_recv() {
            Ok((revision, persisted, _probes)) => {
                if revision == bp.settings.dock_revision {
                    bp.settings.dock_machine = Some(persisted);
                    #[cfg(target_os="linux")]
                    {
                        let pending=Id::unique("display-edit-awaiting-save");
                        let requested=ctx.data_mut(|d| {
                            if d.get_temp::<u64>(pending)==Some(revision) {
                                d.remove::<u64>(pending); true
                            } else { false }
                        });
                        if requested && saved_display::dock_save_failed(&dock_profile::dock_receipt().detail) {
                            f.actions.push(Action::Toast(t!("Could not save the dock display profile.").into()));
                        }
                    }
                }
                bp.settings.dock_probe_at = Some(Instant::now());
                bp.settings.dock_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                bp.settings.dock_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    if bp.settings.dock_rx.is_none()
        && bp
            .settings
            .dock_probe_at
            .is_none_or(|at| at.elapsed() > Duration::from_secs(5))
    {
        bp.settings.dock_rx = Some(start_dock_probe(f, ctx.clone(), bp.settings.dock_revision));
    }
    let dock = bp
        .settings
        .dock_machine
        .get_or_insert_with(dock_profile::DockStateMachine::load_from_disk);
    let plan = dock.active_plan().clone();
    #[cfg(target_os="linux")]
    let receipt = dock_profile::dock_receipt();
    #[cfg(target_os = "linux")]
    panel_refresh::reconcile_active_game_refresh_background(f.app.state.playing);
    let saved_rate = panel_refresh::PanelRefreshStore::global().lock().ok().map(|s| s.baseline());
    bp.settings.panel_refresh_rate = saved_rate;
    let selected_rate = saved_rate.map(|rate| if rate == panel_refresh::OdinRefreshRate::Hz120 { 1 } else { 0 });
    let (request, readback_after) = panel_change_snapshot();
    // Mark a due read pending before building Current, not later in the same
    // frame after Current has already consumed the previous observation.
    #[cfg(target_os = "linux")]
    if !f.app.demo && !bp.in_game() && dock_profile::live_dock_session() {
        if let Some(mode) = current_mode.as_ref() {
            let key = Id::unique("display-live-output-snapshot");
            ctx.data_mut(|d| d.get_temp_mut_or_default::<OutputCache>(key).observe_route(mode, Instant::now(), current_wake_epoch(), readback_after));
        }
        sample_outputs(f,ctx,None);
    }
    #[cfg(target_os = "linux")]
    let dock_summary = {
        let cache = if !f.app.demo && request.is_none() && current_mode.is_some() && dock_profile::live_dock_session() {
            ctx.data(|d| {
                if d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY)) == Some(true) {
                    return None;
                }
                d.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot"))
            })
        } else { None };
        dock_plan_summary(Some(&plan), Some(&receipt), cache.as_ref().zip(current_mode.as_ref()),
            Instant::now(), current_wake_epoch(), readback_after)
    };
    #[cfg(not(target_os = "linux"))]
    let dock_summary = (t!("Unknown").to_owned(), None::<String>);
    let (live_mhz, reviewed_panel, refresh_lock_reason) = panel_mode_review(ctx, request.is_none(), readback_after);
    let live_mode = live_mhz.map(|mhz| format!("{:.3} Hz", f64::from(mhz) / 1000.0));
    let cal_status_text = refresh_calibration_subtitle(
        bp.settings.panel_cal_cache.as_ref().and_then(|(_, status)| status.as_ref()),
    );
    let refresh_managed = panel_refresh_readback_managed();
    // Legacy/ambiguous samples may label Current, but do not authorize a managed write.
    let refresh_ready = panel_refresh_edit_ready(request, refresh_managed, live_mode.as_deref())
        && (!refresh_managed || reviewed_panel.is_some());
    let refresh_playing = f.app.state.playing.is_some();
    let same_tier_retry = refresh_ready
        && reviewed_panel.as_ref().is_none_or(|r| saved_rate.is_some_and(|rate| r.ticket.allows(rate)))
        && panel_refresh_same_tier_retry_available(saved_rate, live_mhz, refresh_playing, refresh_managed);
    let mut refresh_note = if same_tier_retry && let Some(saved) = saved_rate {
        panel_refresh_mismatch_note(cal_status_text, saved, live_mode.as_deref())
    } else {
        panel_refresh_note(cal_status_text, request, live_mode.as_deref())
    };
    if !refresh_ready {
        append_panel_refresh_lock_reason(&mut refresh_note, refresh_lock_reason);
    }
    let refresh_wake = current_wake_epoch();
    let refresh_visit = refresh_gesture_visit(ctx, bp.page_focus_epoch, bp.page_since.to_bits());
    let rates: Vec<_> = [panel_refresh::OdinRefreshRate::Hz60, panel_refresh::OdinRefreshRate::Hz120]
        .into_iter().filter(|&rate| reviewed_panel.as_ref().is_none_or(|r| r.ticket.allows(rate))).collect();
    let menu_selected = if same_tier_retry { None } else { rates.iter().position(|r| Some(*r) == saved_rate) };
    let options: Vec<_> = rates.iter().map(|&rate| (
        refresh_option_key(rate, refresh_visit, refresh_wake, readback_after, live_mhz, reviewed_panel.as_ref()),
        panel_refresh_option_label(rate, saved_rate, same_tier_retry),
    )).collect();
    let mut out = vec![
        Row::ColorPreview {
            params: preview_params,
            hdr_bypass: hdr_protected,
        },
        choice(
            "disp-refresh-rate",
            t!("Refresh rate"),
            &refresh_note,
            saved_rate.map(refresh_rate_label).unwrap_or_else(|| t!("Unknown").to_owned()),
            !refresh_ready || selected_rate == Some(0),
            !refresh_ready || selected_rate == Some(1),
            if !refresh_ready {
                step_act(|_, _, _, _| {})
            } else {
                // A new wake/transaction or live readback change invalidates an
                // open review even if the visible saved value is unchanged.
                keyed_menu_step(options, menu_selected, move |bp, f, ctx, change| {
                if bp.settings.section != DISPLAY || !matches!(bp.page(), Page::Settings)
                    || refresh_gesture_visit(ctx, bp.page_focus_epoch, bp.page_since.to_bits()) != refresh_visit
                    || f.app.state.playing.is_some() != refresh_playing { return; }
                let (pending, latest_after) = panel_change_snapshot();
                let managed = panel_refresh_readback_managed();
                let (latest_mhz, latest_panel, _) = panel_mode_review(ctx, pending.is_none(), latest_after);
                let latest_mode = latest_mhz.map(|mhz| format!("{:.3} Hz", f64::from(mhz) / 1000.0));
                if current_wake_epoch() != refresh_wake || latest_after != readback_after
                    || managed != refresh_managed || latest_panel != reviewed_panel || latest_mhz != live_mhz
                    || !panel_refresh_edit_ready(pending, managed, latest_mode.as_deref()) {
                    f.actions.push(Action::Toast(t!("Display update in progress; try again.").into()));
                    return;
                }
                let cur = panel_refresh::PanelRefreshStore::global()
                    .lock()
                    .map(|s| s.baseline())
                    .unwrap_or_else(|_| {
                        bp.settings
                            .panel_refresh_rate
                            .unwrap_or(panel_refresh::ODIN3_LAUNCHER_BASELINE_RATE)
                    });
                if saved_rate != Some(cur) { return; }
                let next = match change {
                    ChoiceChange::Pick(i) => rates.get(i).copied(),
                    ChoiceChange::Step(_) => rates.iter().position(|&r| r == cur)
                        .and_then(|idx| rates.get(change.index(rates.len(), idx)).copied()),
                };
                let Some(next) = next else { return; };
                if f.app.demo { return; }
                let Some(target) = panel_refresh_resolve_target(
                    cur, next, latest_mhz, f.app.state.playing.is_some(), managed, change,
                ) else { return; };
                spawn_panel_refresh(f, target, reviewed_panel, refresh_managed, refresh_wake, readback_after);
            })
            },
        ),
        choice(
            "disp-color-preset",
            t!("Color Gamut Preset"),
            t!("Switch between Native panel gamut, calibrated sRGB, Boosted, or Custom."),
            preset_label.to_string(),
            preset_idx == 0,
            preset_idx + 1 >= color_pass::ColorPreset::ALL.len(),
            menu_step(color_pass::ColorPreset::ALL.map(color_preset_label), Some(preset_idx), move |bp, f, ctx, change| {
                let next = color_pass::ColorPreset::ALL
                    [change.index(color_pass::ColorPreset::ALL.len(), preset_idx)];
                edit_color_from_settings(bp, f, ctx, color_paint, |color| color.apply_preset(next));
            }),
        ),
        choice(
            "disp-vibrancy",
            t!("Color vibrancy"),
            t!("Adjust Rec.709 luma-preserving saturation (0.50× to 2.00×)."),
            format!("{:.2}×", color_settings.vibrancy),
            vib_idx == 0,
            vib_idx + 1 >= DISPLAY_VIBRANCY_STEPS.len(),
            step_act(move |bp, f, ctx, delta| {
                let next = DISPLAY_VIBRANCY_STEPS[step_index(DISPLAY_VIBRANCY_STEPS.len(), vib_idx, delta, delta > 1)];
                edit_color_from_settings(bp, f, ctx, color_paint, |color| color.set_vibrancy(next));
            }),
        ),
        choice(
            "disp-color-temp",
            t!("Color temperature"),
            t!("Adjust white-point warmth from 2700K (warm) to 9300K (cool)."),
            format!("{temp_k}K"),
            temp_idx == 0,
            temp_idx + 1 >= color_pass::DISPLAY_TEMP_STEPS_K.len(),
            step_act(move |bp, f, ctx, delta| {
                let next = color_pass::DISPLAY_TEMP_STEPS_K
                    [step_index(color_pass::DISPLAY_TEMP_STEPS_K.len(), temp_idx, delta, delta > 1)];
                edit_color_from_settings(bp, f, ctx, color_paint, |color| color.set_temperature_k(next));
            }),
        ),
        match manual_active {
            Some(shown_active) => toggle(
                "disp-night-mode",
                t!("Enable Night Mode Until Morning"),
                &format!("{} ({}K)", t!("Reduce blue light with a warm tint"), night_cfg.clamped_kelvin()),
                shown_active,
                act(move |bp, f, ctx| {
                    edit_night_from_settings(bp, f, ctx, color_paint, night_wake,
                        NightControl::ManualUntilMorning { shown_active });
                }),
            ),
            None => Row::Info {
                label: t!("Enable Night Mode Until Morning").into(),
                value: t!("Unknown").into(),
            },
        },
        toggle(
            "disp-night-use-schedule",
            t!("Use schedule"),
            &format!("{}: {}", t!("Night Mode Schedule"), night_cfg.schedule.format_window()),
            schedule_enabled,
            act(move |bp, f, ctx| {
                edit_night_from_settings(bp, f, ctx, color_paint, night_wake, NightControl::Schedule);
            }),
        ),
    ];
    if schedule_enabled || (steam_skin && !bp.in_game()) {
        let (start, end) = (night_cfg.schedule.start_minute(), night_cfg.schedule.end_minute());
        let visit = bp.page_focus_epoch;
        let paired = steam_skin && !bp.in_game();
        for (is_start, key, label, shown) in [
            (true, "disp-night-from", t!("From"), start),
            (false, "disp-night-to", t!("To"), end),
        ] {
            let hour = (shown / 60) as u8;
            let minute = (shown % 60) as u8;
            let enabled = schedule_enabled && !hdr_protected && !color_read_unavailable();
            // Include BOTH endpoints and all edit generations. Identical visible
            // labels on another profile/wake must not adopt a stale minute dialog.
            let options = (0u8..24).map(|h| if paired {
                (format!("night-window:{visit}:{night_wake}:{}:{start}:{end}:{h}", color_paint.revision()), night_hour_label(h, 0))
            } else { (h.to_string(),night_hour_label(h,minute)) });
            out.push(choice(key, label, t!("Night Mode Schedule"), night_hour_label(hour, minute),
                !enabled || if paired { shown == 0 } else { hour == 0 },
                !enabled || if paired { shown == 1439 } else { hour == 23 },
                keyed_menu_step(options, Some(usize::from(hour)), move |bp, f, ctx, change| {
                    if bp.settings.section != DISPLAY { return; }
                    let change = if paired { change } else {
                        // The pre-existing non-launcher controls step by hours.
                        let h = change.index(24,usize::from(hour)) as u8;
                        let Some(key) = night_minute_key(h,minute) else { return; };
                        ChoiceChange::Pick(key)
                    };
                    refresh_display_feedback(ctx);
                    if let Some(window) = night_window_candidate(color_paint, bp.settings.color_edit_witness(),
                        (visit, bp.page_focus_epoch), (night_wake, current_wake_epoch()), enabled && !bp.settings.display_hdr_protected(),
                        is_start, change) {
                        edit_display_from_settings(bp, f, ctx, color_paint, Some(night_wake),
                            |_, night| night.schedule = window);
                    }
                })));
        }
    }
    if manual_active != Some(false) || schedule_enabled || (steam_skin && !bp.in_game()) {
        out.push(choice(
            "disp-night-temp",
            t!("Night Mode Warmth"),
            t!("Target Night Mode color temperature (2700K–6500K)."),
            format!("{night_kelvin}K"),
            night_kelvin == display_ergonomics::MIN_COLOR_TEMP_KELVIN,
            night_kelvin == display_ergonomics::MAX_COLOR_TEMP_KELVIN,
            step_act(move |bp, f, ctx, delta| {
                let Some(next) = step_night_kelvin(night_kelvin, delta, false, delta > 1) else { return; };
                edit_display_from_settings(bp, f, ctx, color_paint, Some(night_wake), |_, night| night.color_temp_kelvin = next);
            }),
        ));
    }
    if !steam_skin {
        out.extend(accessibility_rows(bp, f.app.prefs.bigpicture_instant_menus, false, None));
    }
    out.push(match (hdr_readout(bp.settings.color_engine.hdr_guard, output_feedback), hdr_notice) {
        (Row::Info { label, value }, Some(note)) => Row::Info { label, value: format!("{value}\n{note}") },
        (row, _) => row,
    });
    out.extend(dock_summary_rows(dock_summary));
    out.push(dock_scaling_row(&plan, bp.page_focus_epoch, f, ctx));
    #[cfg(target_os = "linux")]
    if !f.app.demo && !bp.in_game() && dock_profile::live_dock_session()
        && let Some(restore) = dock_scale_restore_row(&plan, bp.page_focus_epoch, f, ctx)
    {
        out.push(restore);
    }
    out.push(Row::Button {
        key: "disp-color-reset".into(),
        icon: icons::RESTORE,
        label: t!("Reset Display Colors to Default").into(),
        danger: false,
        checked: false,
        act: act(move |bp, f, ctx| {
            let saved = edit_display_from_settings(bp, f, ctx, color_paint, None, |engine, _| engine.reset_to_default());
            if saved {
                f.actions.push(Action::Toast(t!("Display colors reset to Native (6500K).").into()));
            }
        }),
    });
    let color_known = !color_read_unavailable();
    if !color_known || hdr_protected || f.app.demo || f.app.exiting {
        let reason = hdr_notice.unwrap_or_else(|| if color_known { t!("Unavailable") } else { t!("Readback unavailable") });
        lock_inline_color_rows(&mut out, reason, vib_idx, temp_idx);
        let launcher_color = steam_skin && !bp.in_game();
        retire_inline_color_input(bp, ctx, launcher_color);
    }
    #[cfg(target_os = "linux")]
    if !f.app.demo && !bp.in_game() && dock_profile::live_dock_session() {
        live_output_rows(&mut out, f, ctx);
        if steam_skin {
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            out.push(ambient_brightness_row(bp,f,ctx));
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            out.push(toggle_enabled("disp-adaptive-brightness", t!("Enable Adaptive Brightness"),
                t!("Ambient light sensor not verified"), false, false, act(|_, _, _| {})));
            out.push(automatic_image_row(&plan, f, ctx));
        }
    }
    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    if !f.app.demo && !bp.in_game() && steam_skin && !dock_profile::live_dock_session() {
        // The existing QA marker is positive test-session evidence only;
        // never infer device support from a deliberately isolated session.
        let note=if crate::bigpicture::qa_state::ui_enabled(ctx){
            ambient_session_note(display_ergonomics::AmbientOwnerIssue::TestSession)
        }else{t!("No managed display control")};
        out.push(ambient_toggle(false,false,note,act(|_,_,_|{})));
    }
    // The launcher projection must use actual active outputs, not the saved
    // dock plan or an unavailable external-mode placeholder.
    let (launcher_scope, mode_visible) = if steam_skin && !bp.in_game() {
        current_launcher_output_scope(ctx, current_mode.as_ref(), f.app.demo)
    } else {
        (LauncherOutputScope::Unknown, true)
    };
    let mode_scope = current_mode.as_ref().and_then(|mode| current_external_mode_scope(ctx, mode, f.app.demo));
    let dock_visible = launcher_scope == LauncherOutputScope::External && mode_visible
        && current_mode.as_ref().is_some_and(|mode| mode.connector == plan.connector_id)
        && matches!(&plan.mode_state, dock_profile::DockMode::Docked { connector_id }
            if connector_id == &plan.connector_id && dock_profile::is_external_connector_name(connector_id));
    #[cfg(target_os = "linux")]
    if !f.app.demo && dock_profile::live_dock_session() {
        let external = if steam_skin && !bp.in_game() {
            launcher_scope == LauncherOutputScope::External
        } else {
            plan.managed_image_connector().is_some()
        };
        let notice = if steam_skin && !bp.in_game() && mode_scope.is_none() {
            // A historic diagnostic may describe a successful apply on a
            // different route. Do not present it as the current readback.
            external.then(|| t!("External display scale not confirmed").to_owned())
        } else {
            external_apply_notice(external, bp.settings.display_color_expanded,
                &receipt.detail, image_route_confirmed(&plan, &receipt))
        };
        if let Some(value) = notice {
            out.push(Row::Info { label: t!("External display apply status").into(), value });
        }
    }
    // Reuse the existing same-scope observation for the game cap and the
    // passive internal timing label. Neither grants managed output control.
    let cap_context = (steam_skin && !bp.in_game()).then(|| {
        let actual = current_launcher_game_cap_context(ctx, current_mode.as_ref(), f.app.demo);
        if actual.scope == launcher_scope { actual }
        else { GameCapContext { scope: LauncherOutputScope::Unknown, witness: None, ..actual } }
    });
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let passive_panel_mode = cap_context.as_ref().and_then(internal_mode::passive_mode);
    if let Some(mode) = current_mode {
        let editable = steam_skin && mode_visible && !f.app.demo && !f.app.exiting && listed_dropdown_root(bp)
            && crate::bigpicture::handoff::focused(ctx) && !display_mode_preview_pending(bp);
        let mut saved_view = display_mode_saved_snapshot(bp,&mode);
        if !mode_visible || mode_scope.is_none() {
            // A retained guardian result is not a current mode readout.
            saved_view.current = None;
            saved_view.automatic = false; // inert sentinel; missing current paints Unknown, never Off
        }
        out.splice(0..0, display_resolution_rows_scoped(
            f.app.prefs.display_resolution, &saved_view, editable && mode_scope.is_some(), cap_context, mode_scope));
    }
    if steam_skin {
        if !bp.in_game() {
            restore_retired_display_scale_focus(bp, f, ctx);
        }
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if !bp.in_game() {
            out.splice(0..0, internal_mode::rows(bp,f,ctx,launcher_scope,passive_panel_mode));
        }
        let overview = steam_display_rows(out, settings_brightness_row(bp, ctx, f.app.demo));
        if bp.in_game() {
            // In-game settings keep their pre-existing controls and order.
            overview
        } else {
            // This slider owns text/accessibility, not the host's Interface
            // size or automatic layout scale. It also works while auto is on.
            let mut overview = overview;
            overview.push(responsive_ui_row(bp, f, ctx));
            let mut text_rows = accessibility_rows(bp, f.app.prefs.bigpicture_instant_menus, true, Some(ctx));
            let scale = text_rows.remove(0);
            publish_launcher_output_scope(ctx, launcher_scope);
            let mut rows = steam_launcher_display_rows(overview, scale, bp.settings.display_color_expanded,
                color_known && !bp.settings.display_hdr_protected(), color_paint, night_wake, vib_idx, temp_idx,
                launcher_scope, dock_visible);
            insert_night_advanced(&mut rows, bp.page_focus_epoch, ctx, color_paint, night_wake,
                color_known && !bp.settings.display_hdr_protected() && !f.app.demo && !f.app.exiting,
                || supports_night_tint(ctx));
            let lens_at = rows.iter().position(|row| matches!(row, Row::Button {key, ..} if key == ADVANCED_VIEW));
            let lens_scope = lens_at.filter(|_| !settings_dropdown_open(bp))
                .and_then(|_| DisplayScaleAnchorScope::live(bp, f, ctx));
            let lens_pending = poll_magnifier_row(bp, f, ctx, lens_scope);
            let lens = observe_magnifier_row(ctx, lens_scope, &mut bp.settings.accessibility_cfg, lens_pending);
            if let Some(index) = lens_at {
                if let Some(reason) = lens.reason() {
                    rows.insert(index + 1, unconfirmed_magnifier_row(lens));
                    rows.insert(index + 2, Row::Info { label: reason.into(), value: String::new() });
                } else {
                    rows.insert(index + 1, magnifier_scale_row(&bp.settings.accessibility_cfg,
                        bp.page_focus_epoch, lens_scope.is_some() && !lens_pending, lens_scope, night_wake));
                }
            }
            if let Some(index) = rows.iter().position(|row| matches!(row, Row::Choice {key, ..} if key == "disp-acc-text-scale")) {
                rows.insert(index + 1, super::account::view_scale_row(bp, f, Some(ctx)));
                rows.splice(index + 2..index + 2, scale_preview_actions(bp, ctx));
            }
            color_editor::add_hdr_preview(&mut rows, bp, f, ctx);
            reader_panel::publish_display_scale_labels(bp, ctx, &rows, f.app.prefs.bigpicture_scale);
            rows
        }
    } else {
        out
    }
}

fn unavailable_brightness_row(reason: &str) -> Row {
    // Keep the native track and row ID, but never invent a position or percentage.
    Row::Choice {
        key: "disp-brightness".into(),
        label: t!("Brightness").into(),
        note: reason.into(),
        value: String::new(),
        at_start: true,
        at_end: true,
        slider_fraction: None,
        wide_slider: Some(WideSlider {
            kind: WideSliderKind::Brightness, steps: display_ergonomics::BACKLIGHT_TRACK_POINTS, enabled: false,
        }),
        step: step_act(|_, _, _, _| {}),
    }
}

fn settings_brightness_intent(rendered: u8, latest: Option<u8>, change: ChoiceChange) -> Option<(u8, bool)> {
    // A late readback on the same physical target can also invalidate the
    // rendered slider. Do not replay either a relative or an absolute pick.
    if latest != Some(rendered) { return None; }
    if matches!(change, ChoiceChange::Step(_)) && rendered >= SETTINGS_LIGHT_MIN {
        return settings_light_request(latest, change);
    }
    // Paint and touch both share QAM's 0..=100 rail. The 5% floor
    // is a constraint on requests, not a clamp on physical readback.
    let requested = match change {
        ChoiceChange::Step(direction) if direction > 0 || (direction < 0 && rendered > SETTINGS_LIGHT_MIN) => {
            (i32::from(rendered) + 5 * direction.signum())
                .clamp(i32::from(SETTINGS_LIGHT_MIN), i32::from(SETTINGS_LIGHT_MAX)) as u8
        }
        ChoiceChange::Pick(i) if i < display_ergonomics::BACKLIGHT_TRACK_POINTS => {
            (i as u8).max(SETTINGS_LIGHT_MIN)
        }
        _ => return None,
    };
    (requested != rendered).then_some((requested, matches!(change, ChoiceChange::Pick(_))))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettingsBacklightStamp {
    observation: u64,
    page: u64,
    wake: u64,
    scale: u32,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Default)]
struct SettingsBacklightInput {
    frame: Option<u64>,
    prior: Option<SettingsBacklightStamp>,
    shown: Option<SettingsBacklightStamp>,
    pointer_origin: Option<SettingsBacklightStamp>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl SettingsBacklightInput {
    fn observe(&mut self, frame: u64, shown: Option<SettingsBacklightStamp>,
        pressed: bool, down: bool, released: bool) -> (bool, bool)
    {
        if self.frame != Some(frame) {
            let adjacent = self.frame.and_then(|old| old.checked_add(1)) == Some(frame);
            self.prior = if adjacent { self.shown } else { None };
            if !adjacent { self.pointer_origin = None; }
            self.frame = Some(frame);
        }
        if self.shown != shown { self.pointer_origin = None; }
        self.shown = shown;
        let stable = shown.is_some() && self.prior == shown;
        if pressed {
            self.pointer_origin = shown.filter(|_| stable);
        }
        let pick = stable && released && self.pointer_origin == shown;
        if !down && !released { self.pointer_origin = None; }
        (stable, pick)
    }
}

/// Same reported backlight and platform receiver as QAM; no implicit writes.
#[cfg(all(target_os="linux",target_arch="aarch64"))]
impl BigPicture {
    pub(in crate::bigpicture) fn ambient_output_generation(&self,ctx:&egui::Context)->Option<u64>{
        self.ambient_output_status(ctx).0
    }
    pub(in crate::bigpicture) fn ambient_output_status(&self,ctx:&egui::Context)->(Option<u64>,bool){
        let (view,refreshing)=self.ambient_output_view(ctx);
        (view.generation(),refreshing)
    }

    pub(in crate::bigpicture) fn ambient_output_view(&self,_ctx:&egui::Context)->(display_ergonomics::AmbientOutputView,bool){
        use display_ergonomics::AmbientOutputView;
        let wake=current_wake_epoch();
        if self.settings.independent_display_hdr_protection(){
            return (AmbientOutputView::Incompatible,false);
        }
        // Preserve the existing protection latch exactly. Its conservative
        // veto is not, on its own, proof that HDR is active.
        crate::odin_sway::feedback::publish_live_display_protection(wake);
        let (view,refreshing)=crate::odin_sway::feedback::ambient_sdr_view(wake,None);
        if color_pass::live_output_hdr_active(){
            if view.generation().is_some(){(AmbientOutputView::Unconfirmed,false)}
            else{(view,refreshing)}
        }else{(view,refreshing)}
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl BigPicture {
    /// One presentation policy for the Display row and QAM. This does not
    /// grant the ability to turn adaptation on or attest a hardware capability.
    pub(in crate::bigpicture) fn ambient_brightness_reason(
        sample: display_ergonomics::AmbientLightView,
        output: display_ergonomics::AmbientOutputView,
        pending: bool,
        unconfirmed: bool,
        panel_proven: bool,
        panel_observed: bool,
        enabled: bool,
    ) -> Option<std::borrow::Cow<'static, str>> {
        use std::borrow::Cow::{Borrowed, Owned};
        use display_ergonomics::{AmbientIssue, AmbientLightView, AmbientOutputView};

        // Definite sensor failures are useful independently of output.
        // Pending and stale are not definite failures and must not mask
        // an incompatible or unconfirmed output.
        if let AmbientLightView::Unavailable(issue) = sample {
            match issue {
                AmbientIssue::NoSensor => return Some(Borrowed(t!("Ambient light sensor not found"))),
                AmbientIssue::ServiceNotReady =>
                    return Some(Owned(t!("Unavailable: {reason}", reason = "iio-sensor-proxy"))),
                AmbientIssue::Ambiguous => return Some(Borrowed(t!("Multiple ambient light sensors"))),
                AmbientIssue::PermissionDenied => return Some(Borrowed(t!("Ambient light sensor access denied"))),
                AmbientIssue::ReadFailed => return Some(Borrowed(t!("Ambient light reading failed"))),
                AmbientIssue::Stale => {}
            }
        }
        let reason = match output {
            AmbientOutputView::Checking => t!("Waiting for verified output"),
            AmbientOutputView::NoManagedChannel => t!("No managed display control"),
            AmbientOutputView::Incompatible => t!("Verified internal SDR display required"),
            AmbientOutputView::Unconfirmed => t!("Display readback not confirmed"),
            AmbientOutputView::Ready(_) => {
                if pending {
                    t!("Brightness change pending.")
                } else if unconfirmed {
                    t!("Brightness change not confirmed")
                } else {
                    match sample {
                        AmbientLightView::Pending => t!("Checking ambient light…"),
                        AmbientLightView::Unavailable(_) => t!("Ambient light reading unavailable"),
                        AmbientLightView::Observed(_) if !panel_proven && panel_observed =>
                            t!("Waiting for fresh backlight readback"),
                        AmbientLightView::Observed(_) if !panel_proven =>
                            t!("Direct backlight control unavailable"),
                        AmbientLightView::Observed(_) if !enabled =>
                            t!("Waiting for verified backlight control"),
                        AmbientLightView::Observed(_) => return None,
                    }
                }
            }
        };
        Some(Borrowed(reason))
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn ambient_brightness_note(
    sample: display_ergonomics::AmbientLightView,
    output: display_ergonomics::AmbientOutputView,
    pending: bool,
    unconfirmed: bool,
    panel_proven: bool,
    panel_observed: bool,
    on: bool,
    enabled: bool,
) -> String {
    use display_ergonomics::AmbientLightView;
    let reason = BigPicture::ambient_brightness_reason(
        sample, output, pending, unconfirmed, panel_proven, panel_observed, enabled,
    );
    if let AmbientLightView::Observed(sample) = sample {
        let lux = format!("{:.1} lx", sample.lux);
        if let Some(reason) = reason {
            format!("{lux} · {reason}")
        } else if on {
            format!("{lux} · {}", t!("Current launcher session only"))
        } else {
            lux
        }
    } else {
        reason.map_or_else(String::new, std::borrow::Cow::into_owned)
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn apply_display_ambient_toggle(
    painted: (u64, bool),
    current: (u64, bool),
    painted_output: Option<u64>,
    live_output: Option<u64>,
    checked: impl FnOnce(Option<u64>, (u64, bool)) -> bool,
) -> bool {
    // Turning off does not require an output to remain available. It still
    // cannot touch another mode generation, even when that generation is On.
    painted == current
        && (painted.1 || live_output.is_some() && live_output == painted_output)
        && checked(live_output, painted)
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn ambient_session_note(issue:display_ergonomics::AmbientOwnerIssue)->&'static str {
    use display_ergonomics::AmbientOwnerIssue::*;
    match issue {
        OnlineSessionRequired=>t!("Online Steam session required"),
        ForegroundRequired=>t!("Available only in the active launcher"),
        Resuming=>t!("Checking…"),
        TestSession=>t!("Display control unavailable in this test session"),
    }
}

#[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
fn ambient_toggle(on:bool,enabled:bool,note:&str,action:Act)->Row{
    toggle_enabled("disp-adaptive-brightness",t!("Enable Adaptive Brightness"),note,on,enabled,action)
}

#[cfg(all(target_os="linux",target_arch="aarch64"))]
fn ambient_brightness_row(bp:&mut BigPicture,f:&mut Frame,ctx:&egui::Context)->Row {
    let session=bp.ambient_owner_view(f.app,ctx);
    let owner=session.ok();
    let evidence=owner.map(|_|bp.ambient_output_view(ctx).0);
    let output=evidence.and_then(|v|v.generation());
    let view=owner.map(|owner|bp.system.ambient_view(owner,output));
    let on=view.is_some_and(|v|v.on);
    let enabled=view.is_some_and(|v|v.enabled);
    let painted_mode=view.map(|v|v.mode_token);
    let note=match (session,evidence,view) {
        (Err(issue),_,_)=>{
            let issue=if crate::bigpicture::qa_state::ui_enabled(ctx){
                display_ergonomics::AmbientOwnerIssue::TestSession
            }else{issue};
            ambient_session_note(issue).to_owned()
        },
        (Ok(_),Some(output_view),Some(view))=>ambient_brightness_note(
            view.sample,output_view,view.pending,view.unconfirmed,view.panel_proven,
            view.panel_observed,on,enabled),
        _=>t!("Checking ambient light…").to_owned(),
    };
    ambient_toggle(on,enabled,&note,
        act(move |bp,f,ctx| {
            if !enabled || ctx.will_discard() || ctx.current_pass_index()!=0
                || !matches!(bp.page(),Page::Settings) || !bp.settings.is_section(DISPLAY)
                || bp.ambient_owner(f.app,ctx)!=owner {return;}
            let (Some(owner), Some(painted_mode)) = (owner, painted_mode) else { return; };
            let live_output = bp.ambient_output_generation(ctx);
            let current_mode = bp.system.ambient_view(owner, live_output).mode_token;
            if !apply_display_ambient_toggle(painted_mode, current_mode, output, live_output,
                |output, token| bp.system.set_qam_ambient_session(owner, output, token, ctx))
            {
                ctx.request_repaint();
            }
        }))
}

#[cfg(test)]
#[test]
fn w52_ambient_native_row_uses_real_lux_pending_and_disabled_cause() {
    use display_ergonomics::{AmbientIssue,AmbientLightView,AmbientSnapshot,AmbientOutputView};
    use AmbientOutputView::{Ready,Incompatible,Checking,NoManagedChannel,Unconfirmed};
    let lux=AmbientLightView::Observed(AmbientSnapshot{lux:0.0,sampled_at:std::time::Instant::now(),
        source_generation:1,suggested_percent:None});
    for (sample,output,pending,failed,panel,observed,on,enabled,expected) in [
        (AmbientLightView::Pending,Ready(1),false,false,false,false,false,false,t!("Checking ambient light…")),
        (AmbientLightView::Unavailable(AmbientIssue::NoSensor),Ready(1),false,false,false,false,false,false,t!("Ambient light sensor not found")),
        (AmbientLightView::Unavailable(AmbientIssue::ServiceNotReady),Ready(1),false,false,false,false,false,false,"iio-sensor-proxy"),
        (AmbientLightView::Unavailable(AmbientIssue::Ambiguous),Ready(1),false,false,false,false,false,false,t!("Multiple ambient light sensors")),
        (AmbientLightView::Unavailable(AmbientIssue::ReadFailed),Ready(1),false,false,false,false,false,false,t!("Ambient light reading failed")),
        (AmbientLightView::Unavailable(AmbientIssue::Stale),Incompatible,false,false,false,false,false,false,t!("Verified internal SDR display required")),
        (lux,Ready(1),false,false,false,false,false,false,t!("Direct backlight control unavailable")),
        (lux,Ready(1),false,false,false,true,false,false,t!("Waiting for fresh backlight readback")),
        (lux,Ready(1),false,false,true,true,false,true,"0.0 lx"),
        (lux,Ready(1),true,false,true,true,true,true,t!("Brightness change pending.")),
        (lux,Ready(1),false,true,true,true,true,true,t!("Brightness change not confirmed")),
        (lux,Ready(1),false,false,true,true,true,true,t!("Current launcher session only")),
        (AmbientLightView::Unavailable(AmbientIssue::PermissionDenied),Checking,false,false,false,false,false,false,t!("Ambient light sensor access denied")),
        (AmbientLightView::Pending,Checking,false,false,false,false,false,false,t!("Waiting for verified output")),
        (lux,NoManagedChannel,false,false,false,false,false,false,t!("No managed display control")),
        (lux,Unconfirmed,false,false,false,false,false,false,t!("Display readback not confirmed")),
        (lux,Ready(1),false,false,true,true,false,false,t!("Waiting for verified backlight control")),
    ] {
        let note=ambient_brightness_note(sample,output,pending,failed,panel,observed,on,enabled);
        assert!(note.contains(expected));
        let Row::Toggle{key,note:actual,on:shown,enabled:editable,act,..}=
            ambient_toggle(on,enabled,&note,act(|_,_,_|panic!("synthetic must never invoke a real effect")))
        else{panic!("missing native ambient toggle")};
        assert_eq!(key,"disp-adaptive-brightness");
        assert_eq!(actual,note);
        assert_eq!((shown,editable),(on,enabled));
        let mut picked=None;let mut actions=Vec::new();
        route_settings_action(&mut picked,&mut actions,true,(!editable).then_some(actual.as_str()),act);
        assert_eq!(picked.is_some(),editable);
        if !editable {assert!(matches!(&actions[..],[Action::Toast(text)] if text==&actual));}
        else{assert!(actions.is_empty());}
    }
}

#[cfg(test)]
#[test]
fn m30zw_qam_and_display_share_adaptive_disabled_reason_matrix() {
    use display_ergonomics::{AmbientIssue as Issue, AmbientLightView as Light, AmbientOutputView as Out, AmbientSnapshot};
    let lux = Light::Observed(AmbientSnapshot { lux: 3.5, sampled_at: std::time::Instant::now(),
        source_generation: 1, suggested_percent: None });
    let service = t!("Unavailable: {reason}", reason = "iio-sensor-proxy");
    for (sample, output, pending, unconfirmed, panel_proven, panel_observed, expected) in [
        (Light::Unavailable(Issue::NoSensor), Out::Ready(7), false, false, false, false,
            t!("Ambient light sensor not found")),
        (Light::Unavailable(Issue::PermissionDenied), Out::Incompatible, false, false, false, false,
            t!("Ambient light sensor access denied")),
        (Light::Unavailable(Issue::ServiceNotReady), Out::Ready(7), false, false, false, false,
            service.as_str()),
        (Light::Unavailable(Issue::Ambiguous), Out::Ready(7), false, false, false, false,
            t!("Multiple ambient light sensors")),
        (Light::Unavailable(Issue::ReadFailed), Out::Ready(7), false, false, false, false,
            t!("Ambient light reading failed")),
        (lux, Out::Incompatible, false, false, true, true, t!("Verified internal SDR display required")),
        (lux, Out::NoManagedChannel, false, false, true, true, t!("No managed display control")),
        (lux, Out::Unconfirmed, false, false, true, true, t!("Display readback not confirmed")),
        (Light::Pending, Out::Incompatible, true, false, false, false, t!("Verified internal SDR display required")),
        (Light::Pending, Out::NoManagedChannel, false, true, false, false, t!("No managed display control")),
        (Light::Pending, Out::Ready(7), false, false, true, true, t!("Checking ambient light…")),
        (lux, Out::Ready(7), false, false, false, false, t!("Direct backlight control unavailable")),
        (lux, Out::Ready(7), false, false, false, true, t!("Waiting for fresh backlight readback")),
        (lux, Out::Ready(7), true, true, true, true, t!("Brightness change pending.")),
        (lux, Out::Ready(7), false, true, true, true, t!("Brightness change not confirmed")),
    ] {
        let qam_reason = BigPicture::ambient_brightness_reason(
            sample, output, pending, unconfirmed, panel_proven, panel_observed, false,
        ).expect("concrete cause for disabled row");
        assert_eq!(qam_reason.as_ref(), expected);
        let display_note = ambient_brightness_note(
            sample, output, pending, unconfirmed, panel_proven, panel_observed, false, false,
        );
        assert_eq!(display_note.strip_prefix("3.5 lx · ").unwrap_or(&display_note), expected);
    }
    assert!(BigPicture::ambient_brightness_reason(lux, Out::Ready(7), false, false, true, true, true).is_none());
}

#[cfg(test)]
#[test]
fn m30zw_display_rejects_stale_adaptive_mode_token_even_when_both_generations_are_on() {
    let stale_on = (8, true);
    let new_on = (10, true);
    let never = |_, _| panic!("a stale paint or changed enable output must never reach the setter");
    assert!(!apply_display_ambient_toggle(stale_on, new_on, Some(7), Some(7), never));
    assert!(!apply_display_ambient_toggle((8, false), (10, false), Some(7), Some(7), never));
    assert!(!apply_display_ambient_toggle((10, false), (10, false), Some(7), Some(9), never));
    assert!(!apply_display_ambient_toggle((10, false), (10, false), None, None, never));
    assert!(apply_display_ambient_toggle(new_on, new_on, Some(7), None, |output, token| {
        assert_eq!((output, token), (None, new_on));
        true
    }));
    assert!(apply_display_ambient_toggle((10, false), (10, false), Some(7), Some(7), |output, token| {
        assert_eq!((output, token), (Some(7), (10, false)));
        true
    }));
    assert!(!apply_display_ambient_toggle(new_on, new_on, Some(7), Some(7), |_, _| false),
        "the final checked setter can still reject a race after the Display witness");
}

#[cfg(test)]
#[test]
fn w52_ambient_session_gate_has_distinct_localized_disabled_reasons() {
    use display_ergonomics::AmbientOwnerIssue::*;
    assert_eq!(ambient_session_note(TestSession),t!("Display control unavailable in this test session"));
    assert_eq!(ambient_session_note(OnlineSessionRequired),t!("Online Steam session required"));
    assert_eq!(ambient_session_note(ForegroundRequired),t!("Available only in the active launcher"));
    assert_eq!(ambient_session_note(Resuming),t!("Checking…"));
    for issue in [TestSession,OnlineSessionRequired,ForegroundRequired,Resuming] {
        let note=ambient_session_note(issue);
        let Row::Toggle{enabled,on,act,note:actual,..}=
            ambient_toggle(false,false,note,act(|_,_,_|panic!("disabled must not invoke any action")))
        else{panic!("native toggle")};
        assert!(!enabled && !on);
        assert_eq!(actual,note);
        let mut picked=None;let mut actions=Vec::new();
        route_settings_action(&mut picked,&mut actions,true,Some(&actual),act);
        assert!(picked.is_none());
        assert!(matches!(&actions[..],[Action::Toast(text)] if text==&actual));
    }
}

#[cfg(test)]
#[test]
fn w52_ambient_localized_reasons_wrap_in_native_toggle_without_overlap() {
    let ctx=egui::Context::default();
    let mut textures=crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let mut frame=ctx.run_ui(egui::RawInput{
        screen_rect:Some(Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,1080.0))),
        ..Default::default()
    },|ui|{
        for lang in i18n::Lang::ALL {
            for scale in [1.0,1.25,1.5] {
                for width in [340.0,660.0,1007.0] {
                    let geometry=steam_skin_settings::settings_toggle_geometry(
                        Rect::from_min_size(pos2(0.0,0.0),vec2(width,44.0)),scale,true);
                    let room=geometry.label.width();
                    assert!(room>0.0 && geometry.label.right()<geometry.track.left());
                    for key in ["Ambient light sensor access denied","Display readback not confirmed",
                        "Waiting for verified backlight control","Online Steam session required",
                        "Available only in the active launcher","Display control unavailable in this test session"] {
                        let text=i18n::tr_for_language(lang,key);
                        if lang!=i18n::Lang::English { assert_ne!(text,key); }
                        let note=layout_wrapped(ui.painter(),text,w::font(14.0*scale),Color32::WHITE,
                            room,usize::MAX);
                        assert!(!note.elided && note.job.text==text);
                        assert!(note.size().x<=room+0.5);
                    }
                }
            }
        }
    });
    textures.finish(&mut frame);
}

pub(super) fn settings_brightness_row(bp: &BigPicture, ctx: &egui::Context, demo: bool) -> Row {
    let snapshot = &bp.sys_status;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let target = display_ergonomics::handheld_backlight(snapshot, demo).map(|seen| seen.owned());
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (observed, input) = {
        let stamp = target.as_ref().filter(|_| snapshot.can_set_brightness && !ctx.will_discard()
            && crate::bigpicture::handoff::focused(ctx)).map(|seen| SettingsBacklightStamp {
                observation: seen.revision, page: bp.page_focus_epoch, wake: current_wake_epoch(),
                scale: ctx.pixels_per_point().to_bits(),
            });
        let frame = ctx.cumulative_frame_nr();
        let (pressed, down, released) = ctx.input(|i|
            (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.primary_released()));
        let key = Id::new(("settings-backlight-input", ctx.viewport_id()));
        let edges = ctx.data_mut(|d| d.get_temp_mut_or_default::<SettingsBacklightInput>(key)
            .observe(frame, stamp, pressed, down, released));
        if stamp.is_some() && !edges.0 { ctx.request_repaint(); }
        (target.as_ref().map(|seen| seen.percent), edges)
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let observed = { let _ = ctx; snapshot.brightness_percent.filter(|v| *v <= 100) };
    let Some(rendered) = observed else {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !demo && !snapshot.controls.unavailable && snapshot.controls.pending_light {
            return unavailable_brightness_row(t!("Brightness change pending."));
        }
        return unavailable_brightness_row(if demo || snapshot.can_set_brightness {
            t!("Not adjustable now")
        } else {
            t!("Backlight unavailable")
        });
    };
    let enabled = !demo && snapshot.can_set_brightness;
    let fraction = display_ergonomics::backlight_track_fraction(rendered);
    let step = StepAct {
        menu: None,
        run: Box::new(move |bp, f, ctx, change| {
            if !enabled || !bp.sys_status.can_set_brightness
                || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx))
            {
                return;
            }
            let latest = bp.sys_status.brightness_percent;
            let Some((desired, absolute)) = settings_brightness_intent(rendered, latest, change) else { return; };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let live = display_ergonomics::handheld_backlight(&bp.sys_status, f.app.demo);
                if input.0 && (!absolute || input.1)
                    && let Some(live) = live
                    && target.as_ref().map(|seen| seen.borrowed()) == Some(live)
                    && let Some(value) = live.key.level_target(latest, desired, absolute)
                    && Some(value) != latest
                    && bp.system.set_light_from_readback(live, value, ctx)
                {
                    ctx.request_repaint();
                }
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            {
                let _ = absolute;
                bp.system.set_brightness(desired, Some(ctx.clone()));
                ctx.request_repaint();
            }
        }),
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let change_unconfirmed = snapshot.controls.light_error;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let change_unconfirmed = false;
    let note = if change_unconfirmed { t!("Brightness change not confirmed.") }
        else if enabled { "" } else { t!("Not adjustable now") };
    use_wide_slider(
        choice("disp-brightness", t!("Brightness"), note, format!("{rendered}%"),
            rendered <= SETTINGS_LIGHT_MIN, rendered == SETTINGS_LIGHT_MAX, step),
        WideSlider { kind: WideSliderKind::Brightness,
            steps: display_ergonomics::BACKLIGHT_TRACK_POINTS, enabled }, fraction,
    )
}

#[test]
fn w52_handheld_brightness_settings_input_retires_observation_and_visit() {
    let previous = SettingsBacklightStamp { observation: 4, page: 6, wake: 2, scale: 1.5_f32.to_bits() };
    let mut input = SettingsBacklightInput::default();
    assert_eq!(input.observe(10, Some(previous), false, false, false), (false, false));
    assert_eq!(input.observe(11, Some(previous), true, true, false), (true, false));
    assert_eq!(input.observe(12, Some(previous), false, false, true), (true, true));
    let boundaries = [
        SettingsBacklightStamp { observation: 5, ..previous },
        SettingsBacklightStamp { page: 7, ..previous },
        SettingsBacklightStamp { wake: 3, ..previous },
        SettingsBacklightStamp { scale: 1.25_f32.to_bits(), ..previous },
    ];
    for newer in boundaries {
        let mut input = SettingsBacklightInput::default();
        input.observe(20, Some(previous), false, false, false);
        input.observe(21, Some(previous), true, true, false);
        assert_eq!(input.observe(22, Some(newer), false, true, false), (false, false));
        assert_eq!(input.observe(23, Some(newer), false, false, true), (true, false));
    }
    assert_eq!(input.observe(18, Some(previous), false, false, true), (false, false));
}

#[test]
fn w52_handheld_brightness_painted_settings_track_uses_qam_percent_at_scale() {
    use super::dropdowns::{paint_settings_wide_slider, settings_wide_slider_pick};
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    ui::install_fonts(&ctx);
    let slider = WideSlider { kind: WideSliderKind::Brightness,
        steps: display_ergonomics::BACKLIGHT_TRACK_POINTS, enabled: true };
    let value = 43;
    let fraction = display_ergonomics::backlight_track_fraction(value);
    let screen = Rect::from_min_size(pos2(10.0, 20.0), vec2(920.0, 560.0));
    for (index, scale) in [1.0_f32, 1.25, 1.5].into_iter().enumerate() {
        let card = Rect::from_min_size(pos2(30.0, 40.0), vec2(520.0, 74.0 * scale));
        let mut field = Rect::NOTHING;
        let mut output = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), time: Some(index as f64), ..Default::default()
        }, |ui| {
            field = paint_settings_wide_slider(ui.painter(), card, slider, fraction,
                "Brightness", "43%", "", false, scale, true);
        });
        textures.finish(&mut output);
        let travel = primitives::compute_sp_slider_geometry(field, fraction, scale).track;
        let x = |fraction| travel.left() + travel.width() * fraction;
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(c)
            if (c.center.x - x(0.43)).abs() < 0.01 && c.center.y == travel.center().y
                && c.radius > 0.0 && c.fill != egui::Color32::TRANSPARENT)));
        let pick = |at| settings_wide_slider_pick(slider, Some(fraction), field, scale, x(at));
        assert_eq!(pick(0.43), None);
        assert_eq!(settings_brightness_intent(value, Some(value), ChoiceChange::Pick(pick(0.72).unwrap())),
            Some((72, true)));
        assert_eq!(settings_brightness_intent(value, Some(value), ChoiceChange::Pick(pick(0.0).unwrap())),
            Some((5, true)));
        assert_eq!(settings_wide_slider_pick(WideSlider { enabled: false, ..slider },
            None, field, scale, x(0.72)), None);
    }
    assert_eq!(settings_brightness_intent(2, Some(2), ChoiceChange::Step(-1)), None);
    assert_eq!(settings_brightness_intent(2, Some(2), ChoiceChange::Step(1)), Some((7, false)));
}

/// Available in the existing display resolution picker.
pub(super) const RESOLUTION_PRESETS: [crate::app::ResolutionPreset; 10] = {
    use crate::app::ResolutionPreset::*;
    [Default, FullHd, HdPlus, Hd, Sd576, Sd450, Sd360, Wxga, Qhd, Uhd]
};

pub(super) fn resolution_label(preset: crate::app::ResolutionPreset, game: bool) -> &'static str {
    use crate::app::ResolutionPreset::*;
    match preset {
        Default if game => t!("Default"),
        Default => t!("Native"),
        Sd360 => "640 × 360",
        Sd450 => "800 × 450",
        Sd576 => "1024 × 576",
        HdPlus => "1600 × 900",
        Hd => t!("1280 × 720"),
        Wxga => t!("1280 × 800"),
        FullHd => t!("1920 × 1080"),
        Qhd => t!("2560 × 1440"),
        Uhd => t!("3840 × 2160"),
    }
}

/// The launcher reads this record only in the absence of a per-game override.
/// Serialize the same curated desktop preset that the settings UI displays;
/// a JSON null explicitly restores game defaults, never an arbitrary command.
fn save_game_resolution_cap(path: &std::path::Path, preset: crate::app::ResolutionPreset) -> std::io::Result<()> {
    #[derive(serde::Serialize)]
    struct GameDisplayCap { resolution_override: Option<crate::app::ResolutionPreset>, apply_resolution_to_internal: bool }
    let cap = GameDisplayCap { resolution_override: (preset != crate::app::ResolutionPreset::Default).then_some(preset),
        apply_resolution_to_internal: false };
    let json = serde_json::to_string_pretty(&cap)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    display_ergonomics::save_json_atomic_private(path, &json)?;
    if crate::app::read_game_resolution_cap(path)?!=Some((preset,false)) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData,"game cap readback mismatch"));
    }
    Ok(())
}

fn saved_game_resolution_cap_note(preset: crate::app::ResolutionPreset) -> &'static str {
    if preset == crate::app::ResolutionPreset::Default {
        t!("No global game resolution cap. Per-game settings take priority.")
    } else {
        t!("Saved external-display cap. Per-game overrides and internal-display permission take priority.")
    }
}

pub(super) fn resolution_choice(prefs: crate::app::DisplayResolutionPrefs, game: bool) -> Row {
    resolution_choice_with_output(prefs,game,None)
}

/// Compatibility for the original external-mode selector/fixture. The real
/// Steam launcher supplies its stricter, same-scope live witness below.
fn game_cap_choices(snap:Option<&dock_profile::ModeSnapshot>) -> Vec<(crate::app::ResolutionPreset,String,String)> {
    let pixels = snap.filter(|s|managed_mode_ready(s)).and_then(|s|s.current)
        .map(|m| (m.width,m.height));
    game_cap_choices_for_pixels(pixels)
}

// The sample reports physical output pixels after orientation, not the
// display's preferred mode or the game's rendering buffer.
fn display_mode_readout(label: &str, (w,h): (u32,u32)) -> String {
    format!("{label}: {w} × {h}")
}

fn game_cap_face_note(saved: &str, display: &str, observed_default: Option<(u32,u32)>) -> String {
    match observed_default {
        Some(size) => format!("{} · {saved}", display_mode_readout(display, size)),
        None => saved.to_owned(),
    }
}


fn game_cap_choices_for_pixels(pixels: Option<(u32,u32)>) -> Vec<(crate::app::ResolutionPreset,String,String)> {
    use crate::app::ResolutionPreset::*;
    let recommended=pixels.and_then(|size|RESOLUTION_PRESETS.iter().copied()
        .find(|p|p.dimensions()==Some(size)));
    let mut order=RESOLUTION_PRESETS.to_vec();
    if let Some(p)=recommended {
        order.retain(|x|*x!=p);
        order.insert(1,p);
    }
    order.into_iter().map(|preset|{
        // Classify only the launcher-supported presets using the current,
        // verified output pixels. A missing witness keeps the compact legacy
        // catalogue, never inventing a recommendation or mode.
        let extra = match (preset.dimensions(), pixels.filter(|&(w,h)| w > 0 && h > 0)) {
            (None, _) => false,
            (Some((w,h)), Some((nw,nh))) => !(Some(preset) == recommended
                || (w <= nw && h <= nh
                    && (w as f64 / h as f64 - nw as f64 / nh as f64).abs() < 0.001)),
            (Some(_), None) => matches!(preset,Wxga|Qhd|Uhd),
        };
        let key=format!("game-cap:{}{}",if extra{"extra:"}else{""},preset.wire().unwrap_or("default"));
        let label=match (preset,pixels) {
            // Default remains no global cap. The output mode is readback only.
            (Default,Some(size))=>format!("{} ({})", t!("Default"),
                display_mode_readout(t!("Display mode"), size)),
            _ if Some(preset)==recommended=>format!("{} ({})",resolution_label(preset,true),t!("Recommended")),
            _=>resolution_label(preset,true).to_owned(),
        };
        (preset,key,label)
    }).collect()
}

fn resolution_choice_with_output(prefs: crate::app::DisplayResolutionPrefs, game: bool,
    snap:Option<&dock_profile::ModeSnapshot>) -> Row {
    resolution_choice_with_context(prefs,game,snap,None)
}

fn resolution_choice_with_context(prefs: crate::app::DisplayResolutionPrefs, game: bool,
    snap:Option<&dock_profile::ModeSnapshot>, context: Option<GameCapContext>) -> Row {
    // Physical mode selection remains a separate exact-output enumerator.
    if !game {return choice("disp-resolution",t!("Resolution"),t!("Managed external output is unavailable or read-only."),
        t!("Unavailable").to_owned(),true,true,step_act(|_,_,_,_| {}));}
    let current=prefs.game_max;
    let entries = match &context {
        Some(context) => game_cap_choices_for_pixels(context.pixels()),
        None => game_cap_choices(snap),
    };
    let options:Vec<_>=entries.iter().map(|(p,_,_)|*p).collect();
    let idx=options.iter().position(|p|*p==current).unwrap_or(0);
    let value = if context.is_some() && current != crate::app::ResolutionPreset::Default {
        entries[idx].2.clone()
    } else { resolution_label(current,true).to_owned() };
    // The face preserves the saved Default value; oriented verified physical
    // pixels are explanatory and never become the game's resolution setting.
    let cap_note = saved_game_resolution_cap_note(current);
    let default_pixels = context.as_ref()
        .filter(|_| current == crate::app::ResolutionPreset::Default)
        .and_then(GameCapContext::pixels);
    let note = game_cap_face_note(cap_note, t!("Display mode"), default_pixels);
    choice("disp-max-game-resolution",t!("Maximum Game Resolution"),&note,
        value,idx==0,idx+1==options.len(),
        keyed_menu_step(entries.into_iter().map(|(_,key,label)|(key,label)),Some(idx),move |bp,f,ctx,change| {
            if f.app.demo || f.app.exiting || f.app.prefs.display_resolution.game_max!=current
                || (bp.is_steam_skin() && (!listed_dropdown_root(bp)||!crate::bigpicture::handoff::focused(ctx))) {return;}
            if let Some(expected) = &context {
                let latest = dock_profile::mode_snapshot();
                if &current_launcher_game_cap_context(ctx, Some(&latest), f.app.demo) != expected {
                    // A stale output-scoped choice cannot apply after wake,
                    // reattach, or a new physical mode/rotation observation.
                    return;
                }
            }
            let next=change.item(&options,current);
            if next==current {return;} // same selection, Cancel and out-of-range never write
            let path=client::store::config_dir().join("display_max_resolution.json");
            match save_game_resolution_cap(&path,next) {
                Ok(())=>f.app.prefs.display_resolution.game_max=next,
                Err(_)=>f.actions.push(Action::Toast(t!("Could not save the game resolution limit.").into())),
            }
        }))
}

pub(super) fn unavailable_display_modes() -> dock_profile::ModeSnapshot {
    dock_profile::ModeSnapshot { generation:0, connector:String::new(), current:None, modes:Vec::new(),
        automatic:false, ticket:None, phase:dock_profile::ModePhase::Unavailable, remaining_ms:0,
        detail:t!("Managed external output modes are unavailable.").into() }
}

fn valid_exact_output_mode(mode: dock_profile::OutputMode) -> bool {
    mode.width > 0 && mode.width <= 32768 && mode.height > 0 && mode.height <= 32768
        && mode.mhz > 0 && mode.mhz <= 1_000_000
}

pub(super) fn exact_output_mode_label(mode: dock_profile::OutputMode) -> String {
    format!("{} \u{00d7} {} @ {}.{:03} Hz", mode.width, mode.height, mode.mhz / 1000, mode.mhz % 1000)
}

pub(super) fn managed_mode_ready(snap: &dock_profile::ModeSnapshot) -> bool {
    use dock_profile::ModePhase::*;
    snap.generation != 0 && dock_profile::is_external_connector_name(&snap.connector)
        && matches!(snap.phase, Idle | Confirmed | Reverted | Failed)
        && (snap.phase != Confirmed || snap.remaining_ms == 0)
        && snap.current.is_some_and(|m| valid_exact_output_mode(m) && snap.modes.contains(&m))
}

pub(super) fn exact_mode_choices(snap: &dock_profile::ModeSnapshot) -> Vec<Option<dock_profile::OutputMode>> {
    if !managed_mode_ready(snap) { return Vec::new(); }
    let mut modes:Vec<_> = snap.modes.iter().copied().filter(|m| valid_exact_output_mode(*m)).collect();
    modes.sort_by_key(|m| (m.width,m.height,m.mhz)); modes.dedup();
    std::iter::once(None).chain(modes.into_iter().map(Some)).collect()
}

pub(super) fn exact_mode_option_key(snap: &dock_profile::ModeSnapshot, target: Option<dock_profile::OutputMode>) -> String {
    let turn = format!("{}:{}:{:?}:{:?}:{}:{:?}", snap.generation, snap.connector,
        snap.current, snap.ticket, snap.automatic, snap.phase);
    match target {
        None => format!("{turn}:auto"),
        Some(m) => format!("{turn}:{}:{}:{}", m.width, m.height, m.mhz),
    }
}

fn physical_resolution_value(snap: &dock_profile::ModeSnapshot) -> String {
    let Some(current) = snap.current.filter(|_| observed_external_mode(snap)) else { return t!("Unavailable").to_owned(); };
    let mode = exact_output_mode_label(current);
    if snap.automatic { format!("{} | {mode}",t!("Automatic")) } else { mode }
}

fn physical_mode_step(snap: &dock_profile::ModeSnapshot, mode_scope: Option<Id>) -> StepAct {
    let choices = exact_mode_choices(snap);
    let selected = if snap.automatic { Some(0).filter(|_| !choices.is_empty()) }
        else { choices.iter().position(|mode| *mode == snap.current) };
    let entries = choices.iter().map(|target| (format!("{}:{mode_scope:?}", exact_mode_option_key(snap,*target)),
        target.map(exact_output_mode_label).unwrap_or_else(|| t!("Automatic (preferred mode)").into())));
    let reviewed = snap.clone(); let captured = choices.clone();
    keyed_menu_step(entries, selected, move |bp, f, ctx, change| {
        let ChoiceChange::Pick(index) = change else { return; };
        if let Some(&target) = captured.get(index) {
            let current = dock_profile::mode_snapshot();
            if !same_external_mode_scope(ctx, &current, f.app.demo, mode_scope) {
                f.actions.push(Action::Toast(t!("External display changed. Reopen resolution settings.").into()));
                return;
            }
            begin_display_mode_preview(bp, f, ctx, &reviewed, target);
        }
    })
}

pub(super) fn display_resolution_rows(prefs: crate::app::DisplayResolutionPrefs,
    snap: &dock_profile::ModeSnapshot, editable: bool) -> [Row; 3] {
    display_resolution_rows_scoped(prefs,snap,editable,None,None)
}

fn display_resolution_rows_scoped(prefs: crate::app::DisplayResolutionPrefs,
    snap: &dock_profile::ModeSnapshot, editable: bool, cap_context: Option<GameCapContext>, mode_scope: Option<Id>) -> [Row; 3] {
    let available = editable && managed_mode_ready(snap);
    let source = snap.clone();
    let note = if available { t!("Choose an advertised external mode and keep or restore it after preview.") }
        else if matches!(snap.phase,dock_profile::ModePhase::Applying | dock_profile::ModePhase::Preview) { t!("External display preview in progress.") }
        else { t!("Managed external output is unavailable or read-only.") };
    // A stale or missing current mode is not evidence that Automatic is
    // Off. Keep the same keyed row in the same group, but represent it as an
    // inert Unknown readout rather than any binary switch thumb.
    let auto = if !observed_external_mode(snap) {
        choice("disp-auto-resolution", t!("Automatically Set Resolution"), note,
            t!("Unknown").into(), true, true, step_act(|_,_,_,_| {}))
    } else {
        toggle_enabled("disp-auto-resolution", t!("Automatically Set Resolution"), note, snap.automatic,
        available, act(move |bp, f, ctx| {
            if !eligible_for_display_mode_action(bp, f, ctx) { return; }
            let current = dock_profile::mode_snapshot();
            if !same_mode_selector_source(&source, &current)
                || !same_external_mode_scope(ctx, &current, f.app.demo, mode_scope)
            {
                f.actions.push(Action::Toast(t!("External display changed. Reopen resolution settings.").into())); return;
            }
            if source.automatic {
                // Turning Automatic off opens the same exact native selector;
                // do not change the saved automatic flag until a real preview is kept.
                let id = Id::unique(("bp-set-row", DISPLAY, "disp-resolution"));
                let step = physical_mode_step(&current, mode_scope);
                route_listed_setting_row(bp, ctx, id, t!("Resolution"), &physical_resolution_value(&current), true, true, step);
            } else {
                begin_display_mode_preview(bp, f, ctx, &source, None);
            }
        }))
    };
    let step = if available { physical_mode_step(snap, mode_scope) } else { step_act(|_,_,_,_| {}) };
    let mode = choice("disp-resolution", t!("Resolution"), note, physical_resolution_value(snap),
        !available, !available, step);
    [auto, mode, resolution_choice_with_context(prefs, true, Some(snap), cap_context)]
}


pub(super) fn steam_display_rows(mut rows: Vec<Row>, brightness: Row) -> Vec<Row> {
    // The swatches are a color tool, not the first/top-level display setting.
    // Keep them reachable after refresh/color controls, before Night Mode.
    if let Some(preview) = rows.iter().position(|r| matches!(r, Row::ColorPreview { .. })) {
        let preview = rows.remove(preview);
        let position = rows.iter().position(|r| {
            matches!(r, Row::Toggle { key, .. } if key == "disp-night-mode")
        }).unwrap_or(rows.len());
        rows.insert(position, preview);
    }
    rows.insert(0, brightness);
    rows
}

fn responsive_ui_row(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Row {
    let observed = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
    let paint = ScaleRowPaint::capture(bp, ctx);
    let draft = paint.preview.and_then(|p| p.view());
    let visible = draft.map(|(_, next)| next).or(observed);
    let active = visible.is_some_and(|value| value.is_auto());
    let note = match visible {
        Some(ViewScalePreference::Auto { restore }) => {
            let actual = rendered_settings_scale(ctx);
            auto_view_scale_status(actual, restore)
        }
        Some(_) => t!("Use the launcher's responsive scale for the current display.").to_owned(),
        None => t!("Could not read interface scale settings.").to_owned(),
    };
    toggle_enabled(ScaleFocusOwner::Auto.row_key(), t!("Automatically Scale User Interface"), &note,
        active, observed.is_some() && !f.app.demo && !f.app.exiting, act(move |bp, f, ctx| {
            let Some(expected) = observed else { return; };
            let Some(current) = visible else { return; };
            if let Some(next) = current.request_auto(!current.is_auto()) {
                stage_view_scale_from(bp, f, ctx, expected, next, ScaleFocusOwner::Auto, paint);
            }
        }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LauncherOutputScope {
    InternalOnly,
    External,
    Unknown,
}

fn launcher_output_scope_key(ctx: &egui::Context) -> Id {
    Id::unique(("launcher-display-output-scope", ctx.viewport_id()))
}

fn publish_launcher_output_scope(ctx: &egui::Context, scope: LauncherOutputScope) {
    let key = launcher_output_scope_key(ctx);
    let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    ctx.data_mut(|data| data.insert_temp(key, (stamp, scope)));
}

pub(super) fn launcher_output_scope(ctx: &egui::Context) -> LauncherOutputScope {
    let key = launcher_output_scope_key(ctx);
    let stamp = (ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr());
    ctx.data(|data| data.get_temp::<((u64, u64), LauncherOutputScope)>(key))
        .filter(|(observed, _)| *observed == stamp)
        .map(|(_, scope)| scope)
        .unwrap_or(LauncherOutputScope::Unknown)
}

fn observed_external_mode(mode: &dock_profile::ModeSnapshot) -> bool {
    mode.generation != 0 && dock_profile::is_external_connector_name(&mode.connector)
        && mode.phase != dock_profile::ModePhase::Unavailable
        && mode.current.is_some_and(|m| valid_exact_output_mode(m) && mode.modes.contains(&m))
}

/// Visibility proof only: no new settings backend, authorization, or writes.
/// A managed snapshot can outlive its output. It is never sufficient without
/// a fresh, same-route output scan. Absence/ambiguity is not "internal only".
#[cfg(any(test, target_os = "linux"))]
fn classify_launcher_output(cache: Option<&OutputCache>, mode: Option<&dock_profile::ModeSnapshot>,
    now: Instant, wake: u64, readback_after: Option<Instant>) -> (LauncherOutputScope, bool) {
    let native = mode.filter(|mode| observed_external_mode(mode));
    if let Some(cache) = cache.filter(|cache| cache.last_completed_observation(now, wake, readback_after).is_some()
        && !cache.outputs.is_empty())
    {
        let mut external = cache.outputs.iter().filter(|out| dock_profile::is_external_connector_name(&out.id.0));
        if external.next().is_some() {
            let matches_mode = native.is_some_and(|native|
                cache.external_mode_scope(native, now, wake, readback_after).is_some());
            return (LauncherOutputScope::External, matches_mode);
        }
        let mut internal = cache.outputs.iter().filter(|out| out.id.0 == dock_profile::HANDHELD_CONNECTOR);
        if internal.next().is_some_and(|out| out.mode.is_some()) && internal.next().is_none()
            && native.is_none()
        {
            return (LauncherOutputScope::InternalOnly, false);
        }
        return (LauncherOutputScope::Unknown, false);
    }
    (LauncherOutputScope::Unknown, false)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GameCapWitness {
    Internal { mode: (u32,u32,u32), rotation: &'static str, pixels: (u32,u32) },
    External { connector: String, generation: u64, mode: (u32,u32,u32),
        route: Id, rotation: &'static str, pixels: (u32,u32) },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GameCapContext {
    scope: LauncherOutputScope,
    wake: u64,
    // Explicit mode/readback retirement even if returned timing is identical.
    readback_after: Option<Instant>,
    witness: Option<GameCapWitness>,
}

impl GameCapContext {
    fn pixels(&self) -> Option<(u32,u32)> {
        match &self.witness {
            Some(GameCapWitness::Internal { pixels, .. }) | Some(GameCapWitness::External { pixels, .. }) => Some(*pixels),
            None => None,
        }
    }
}

/// Consume only the existing current output observation. A pending/stale
/// sample can still help topology presentation, but is never a recommendation.
/// Actual supported active output topology, power bool, mode and transform are
/// all from the same completed GET_OUTPUTS. The managed external snapshot
/// is independently required to agree; no DSI value may leak into dock scope.
#[cfg(any(test, target_os="linux"))]
fn launcher_game_cap_context(cache: Option<&OutputCache>, mode: Option<&dock_profile::ModeSnapshot>,
    now: Instant, wake: u64, after: Option<Instant>, busy: bool) -> GameCapContext {
    let (scope, external_matches) = classify_launcher_output(cache, mode, now, wake, after);
    let witness = (!busy).then_some(cache)
        .flatten().filter(|cache| cache.observation(now,wake,after).is_some())
        .and_then(|cache| match scope {
            LauncherOutputScope::InternalOnly => {
                if cache.outputs.len() != 1 { return None; }
                let out = cache.outputs.first()?;
                if out.id.0 != dock_profile::HANDHELD_CONNECTOR || out.power != Some(true) { return None; }
                let physical = out.mode?;
                let rotation = out.rotation?;
                let pixels = panel_refresh::native_panel_oriented_pixels(physical,Some(rotation))?;
                Some(GameCapWitness::Internal { mode: physical,rotation,pixels })
            }
            LauncherOutputScope::External if external_matches => {
                let snap = mode.filter(|snap| managed_mode_ready(snap))?;
                let current = snap.current?;
                let physical = (current.width,current.height,current.mhz);
                let mut matching = cache.outputs.iter().filter(|out| out.id.0 == snap.connector);
                let out = matching.next()?;
                if matching.next().is_some() || out.power != Some(true) || out.mode != Some(physical) {
                    return None;
                }
                let rotation = out.rotation?;
                let pixels = match rotation {
                    "normal" | "180" => (current.width,current.height),
                    "90" | "270" => (current.height,current.width),
                    _ => return None,
                };
                let route = cache.external_mode_scope(snap, now, wake, after)?;
                Some(GameCapWitness::External { connector:snap.connector.clone(),
                    generation:snap.generation,mode:physical,route,rotation,pixels })
            }
            _ => None,
        });
    GameCapContext { scope,wake,readback_after:after,witness }
}

fn current_launcher_game_cap_context(ctx: &egui::Context, mode: Option<&dock_profile::ModeSnapshot>,
    demo: bool) -> GameCapContext {
    let wake = current_wake_epoch();
    #[cfg(target_os="linux")]
    if !demo && dock_profile::live_dock_session() {
        let cache = ctx.data(|data| data.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot")));
        let (request, after) = panel_change_snapshot();
        let busy = request.is_some() || ctx.data(|d| d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY))) == Some(true);
        return launcher_game_cap_context(cache.as_ref(),mode,Instant::now(),wake,after,busy);
    }
    let _ = (ctx,mode,demo);
    GameCapContext { scope:LauncherOutputScope::Unknown,wake,readback_after:None,witness:None }
}

fn current_external_mode_scope(ctx: &egui::Context, mode: &dock_profile::ModeSnapshot, demo: bool) -> Option<Id> {
    #[cfg(target_os = "linux")]
    if !demo && dock_profile::live_dock_session() {
        let (request, after) = panel_change_snapshot();
        if request.is_some() { return None; }
        return ctx.data(|data| {
            if data.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY)) == Some(true) { return None; }
            let cache = data.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot"))?;
            cache.external_mode_scope(mode, Instant::now(), current_wake_epoch(), after)
        });
    }
    let _ = (ctx, mode, demo);
    None
}

fn same_external_mode_scope(ctx: &egui::Context, mode: &dock_profile::ModeSnapshot,
    demo: bool, reviewed: Option<Id>) -> bool {
    reviewed.is_some() && current_external_mode_scope(ctx, mode, demo) == reviewed
}

fn current_launcher_output_scope(ctx: &egui::Context, mode: Option<&dock_profile::ModeSnapshot>, demo: bool)
    -> (LauncherOutputScope, bool)
{
    if demo { return (LauncherOutputScope::Unknown, false); }
    #[cfg(target_os = "linux")]
    {
        if dock_profile::live_dock_session() {
            let cache = ctx.data(|data| data.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot")));
            let (_, readback_after) = panel_change_snapshot();
            return classify_launcher_output(cache.as_ref(), mode, Instant::now(), current_wake_epoch(), readback_after);
        }
    }
    let _ = (ctx, mode);
    (LauncherOutputScope::Unknown, false)
}

/// Project the launcher-only Display inventory. Real external controls are
/// conditional on actual active output evidence; the common view preferences
/// and game cap stay reachable regardless of physical mode availability.
fn steam_launcher_display_rows(rows: Vec<Row>, scale: Row, expanded: bool, sdr_editable: bool,
    painted: ColorEditWitness, night_wake: u64, vib_idx: usize, temp_idx: usize,
    scope: LauncherOutputScope, dock_visible: bool) -> Vec<Row> {
    let mut brightness = Vec::new();
    let mut resolution = Vec::new();
    let mut night = Vec::new();
    let mut colors = Vec::new();
    let mut advanced = Vec::new();
    let mut adaptive_brightness = None;
    let mut auto_ui = None;
    let mut auto_image = None;
    for mut row in rows {
        if let Row::Choice { key, label, note, step, at_start, at_end, .. } = &mut row {
            if matches!(key.as_str(), "disp-night-from" | "disp-night-to") {
                note.clear();
                if !sdr_editable || (*at_start && *at_end) {
                    *at_start = true;
                    *at_end = true;
                    step.menu = None;
                }
            }
            if key == "disp-night-temp" {
                // The current K owns both endpoints and the actual continuous
                // thumb. The basic/advanced controls use the same 100K grid,
                // while a restored off-grid value stays exact until edited.
                let current = painted.night_mode.clamped_kelvin();
                *at_start = current == display_ergonomics::MAX_COLOR_TEMP_KELVIN;
                *at_end = current == display_ergonomics::MIN_COLOR_TEMP_KELVIN;
                *label = t!("Night Mode Tint").into();
                *note = String::new();
                step.run = Box::new(move |bp, f, ctx, change| {
                    if !sdr_editable { return; }
                    let Some(next) = night_warmth_target(current, change) else { return; };
                    edit_display_from_settings(bp, f, ctx, painted, Some(night_wake),
                        |_, night| night.color_temp_kelvin = next);
                });
                row = use_wide_slider(row, WideSlider { kind: WideSliderKind::NightWarmth,
                    steps: NIGHT_KELVIN_STEPS, enabled: sdr_editable }, night_warmth_fraction(current));
            } else {
                let range = match key.as_str() {
                    "disp-vibrancy" => Some((WideSliderKind::ColorVibrance, vib_idx, DISPLAY_VIBRANCY_STEPS.len())),
                    "disp-color-temp" => Some((WideSliderKind::ColorTemperature, temp_idx, color_pass::DISPLAY_TEMP_STEPS_K.len())),
                    _ => None,
                };
                if let Some((kind, index, steps)) = range {
                    *at_start = index == 0;
                    *at_end = index + 1 == steps;
                    // Preserve the existing non-night control setters.
                    step.run = Box::new(move |bp, f, ctx, change| {
                        if !sdr_editable { return; }
                        let idx = change.index(steps, index);
                        if idx == index { return; }
                        edit_display_from_settings(bp, f, ctx, painted, None, |engine, _| {
                            match kind {
                                WideSliderKind::ColorVibrance => engine.settings.set_vibrancy(DISPLAY_VIBRANCY_STEPS[idx]),
                                WideSliderKind::ColorTemperature => engine.settings.set_temperature_k(color_pass::DISPLAY_TEMP_STEPS_K[idx]),
                                _ => {},
                            }
                        });
                    });
                    *note = String::new();
                    let fraction = index as f32 / (steps - 1) as f32;
                    row = use_wide_slider(row, WideSlider { kind, steps, enabled: sdr_editable }, fraction);
                }
            }
        }
        let color_group_member = display_color_group_member(&row);
        match &mut row {
            Row::Choice { key, .. } if key == "disp-brightness" => brightness.push(row),
            Row::Toggle { key, .. } if key == "disp-adaptive-brightness" => adaptive_brightness = Some(row),
            Row::Toggle { key, .. } if key == "disp-auto-ui-scale" => auto_ui = Some(row),
            Row::Toggle { key, .. } if key == "disp-auto-image-scale" => auto_image = Some(row),
            Row::Toggle { key, .. } | Row::Choice { key, .. } if key == "disp-auto-resolution" => {
                if scope == LauncherOutputScope::External { resolution.push(row); }
            }
            Row::Choice { key, .. } if key == "disp-resolution" => {
                if scope == LauncherOutputScope::External { resolution.push(row); }
            }
            Row::Toggle { key, .. } | Row::Choice { key, .. } if key == "disp-internal-auto-resolution"
                || key == "disp-internal-resolution" => {
                if scope == LauncherOutputScope::InternalOnly { resolution.push(row); }
            }
            Row::Button { key, .. } if key == "disp-internal-resolution-confirm"
                || key == "disp-internal-resolution-cancel" => {
                if scope == LauncherOutputScope::InternalOnly { resolution.push(row); }
            }
            Row::Info { label, .. } if scope == LauncherOutputScope::InternalOnly
                && label == t!("Automatically Set Resolution") => resolution.push(row),
            Row::Choice { key, .. } if key == "disp-max-game-resolution" => resolution.push(row),
            Row::Choice { key, .. } if key == "disp-dock-scaling" => {
                if dock_visible { advanced.push(row); }
            }
            #[cfg(any(test, target_os = "linux"))]
            Row::Button { key, .. } if key == DOCK_SCALE_RESTORE_KEY => {
                if dock_visible { advanced.push(row); }
            }
            // The managed physical readback is a separate selector even while automatic is active.
            Row::Info { label, value } if label == t!("Resolution") && value == t!("Automatic") => {},
            Row::Toggle { key, note, enabled, .. } if key.starts_with("disp-night-") => {
                note.clear();
                *enabled &= sdr_editable;
                night.push(row);
            }
            Row::Choice { key, .. } if key.starts_with("disp-night-") => night.push(row),
            Row::Info { label, .. } if label == t!("Enable Night Mode Until Morning") => night.push(row),
            Row::Info { label, .. } if label == t!("External display apply status") => {
                if scope == LauncherOutputScope::External { advanced.push(row); }
            }
            Row::Info { label, .. } if label == t!("Dock & External Display Profile") || label == t!("Saved settings") => {
                if expanded && dock_visible { advanced.push(row); }
            }
            Row::Info { label, .. } if label == t!("HDR Color Guard") => {
                // Keep these diagnostic readouts available, but only in the
                // expanded detail area, not ordinary Display's main content.
                if expanded { advanced.push(row); }
            }
            _ if color_group_member => colors.push(row),
            _ => advanced.push(row),
        }
    }
    // Keep native locked controls in place, with an explanation visible without hover.
    let unsupported = t!("Not supported on this device");
    brightness.push(adaptive_brightness.unwrap_or_else(|| toggle_enabled(
        "disp-adaptive-brightness", t!("Enable Adaptive Brightness"),
        unsupported, false, false, act(|_, _, _| {}),
    )));
    // The actual color editor remains reachable. Its additional read-only
    // route is inserted by settings_pages.rs and should move to Advanced.
    brightness.push(action_row(DISPLAY_COLOR_DISCLOSURE, "",
        t!("Adjust Display Colors"),
        act(toggle_display_color_disclosure)));
    if expanded {
        // Show the local preview first, then genuine value sliders and reset.
        colors.sort_by_key(|r| match r { Row::ColorPreview { .. } => 0, Row::Choice { key, .. } if key == "disp-vibrancy" => 1,
            Row::Choice { key, .. } if key == "disp-color-temp" => 2, _ => 3 });
        brightness.extend(colors);
    }
    brightness.extend(resolution);
    brightness.push(auto_ui.unwrap_or_else(|| toggle_enabled(
        "disp-auto-ui-scale", t!("Automatically Scale User Interface"),
        unsupported, false, false, act(|_, _, _| {}),
    )));
    // A disconnected external control is not a built-in image operation.
    // When an external output is positively active, retain the exact existing
    // image row/action (or its scoped, genuinely unavailable readback).
    if scope == LauncherOutputScope::External {
        brightness.push(auto_image.unwrap_or_else(|| unavailable_image_scale_row(
            t!("External display scale not confirmed"),
        )));
    }
    brightness.push(scale);
    night.sort_by_key(|row| match row {
        Row::Toggle { key, .. } if key == "disp-night-use-schedule" => 0,
        Row::Choice { key, .. } if key == "disp-night-from" => 1,
        Row::Choice { key, .. } if key == "disp-night-to" => 2,
        Row::Toggle { key, .. } if key == "disp-night-mode" => 3,
        Row::Info { label, .. } if label == t!("Enable Night Mode Until Morning") => 3,
        _ => 4,
    });
    let window_note = night_window_note(sdr_editable, painted.night_mode);
    if let Some(reason) = window_note {
        let at = night.iter().rposition(|r| matches!(r, Row::Choice { key, .. } if key == "disp-night-to")).map_or(night.len(), |n| n + 1);
        night.insert(at, Row::Info { label: t!("Night Mode Schedule").into(), value: reason.into() });
    }
    brightness.extend(night);
    brightness.extend(advanced);
    brightness
}

const MAGNIFIER_SCALE: &str = "disp-magnifier-scale";

fn magnifier_pct(cfg: &accessibility::AccessibilityConfig) -> u16 {
    (accessibility::effective_magnifier_zoom(cfg) * 100.0).round() as u16
}

fn save_magnifier_scale(
    live: &mut accessibility::AccessibilityConfig, shown: u16, next: u16,
    persist: impl FnOnce(&accessibility::AccessibilityConfig, &accessibility::AccessibilityConfig)
        -> std::io::Result<accessibility::AccessibilityConfig>,
) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind};
    if magnifier_pct(live) != shown {
        return Err(Error::new(ErrorKind::WouldBlock, "magnifier scale changed"));
    }
    if shown == next { return Ok(false); }
    let expected = live.clone().sanitized();
    let mut desired = expected.clone();
    if !desired.set_magnifier_zoom_pct(next) {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid magnifier scale"));
    }
    let observed = persist(&expected, &desired)?;
    if magnifier_pct(&observed) != next || observed.ui_view_scale != expected.ui_view_scale
        || observed.ui_text_scale_pct != expected.ui_text_scale_pct || observed.magnifier_zoom != expected.magnifier_zoom {
        return Err(Error::new(ErrorKind::WouldBlock, "magnifier scale not confirmed"));
    }
    *live = observed;
    Ok(true)
}

#[derive(Clone)]
struct LensWrite {
    scope: DisplayScaleAnchorScope,
    wake: u64,
    expected: accessibility::AccessibilityConfig,
    shown: u16,
    result: std::sync::Arc<std::sync::OnceLock<Result<u16, std::io::ErrorKind>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl LensWrite {
    fn current(&self, scope: Option<DisplayScaleAnchorScope>, wake: u64,
        live: &accessibility::AccessibilityConfig) -> bool {
        Some(self.scope) == scope && self.wake == wake && magnifier_pct(live) == self.shown
            && self.expected.magnifier_zoom == live.magnifier_zoom
            && self.expected.ui_view_scale == live.ui_view_scale && self.expected.ui_text_scale_pct == live.ui_text_scale_pct
    }

    fn start(scope: DisplayScaleAnchorScope, wake: u64, cfg: &accessibility::AccessibilityConfig,
        shown: u16, next: u16, notify: impl FnOnce() + Send + 'static,
        persist: impl FnOnce(&accessibility::AccessibilityConfig, &accessibility::AccessibilityConfig,
            &std::sync::atomic::AtomicBool) -> std::io::Result<accessibility::AccessibilityConfig> + Send + 'static
    ) -> std::io::Result<Self> {
        let request = Self { scope, wake, expected: cfg.clone(), shown, result: Default::default(), cancelled: Default::default() };
        let job = request.clone();
        std::thread::Builder::new().name("magnifier-preference".into()).spawn(move || {
            let mut confirmed = job.expected;
            let result = save_magnifier_scale(&mut confirmed, shown, next, |from, to|
                persist(from, to, &job.cancelled)).and_then(|changed| if changed { Ok(next) }
                    else { Err(std::io::ErrorKind::InvalidInput.into()) }).map_err(|e| e.kind());
            let _ = job.result.set(result);
            notify();
        })?;
        Ok(request)
    }

    // None means pending, never success. A stale completion cannot mutate any field.
    fn poll(&self, scope: Option<DisplayScaleAnchorScope>, wake: u64, live: &mut accessibility::AccessibilityConfig)
        -> Option<std::io::Result<bool>> {
        if self.cancelled.load(std::sync::atomic::Ordering::Acquire) || !self.current(scope, wake, live) {
            self.cancelled.store(true, std::sync::atomic::Ordering::Release);
            return Some(Ok(false));
        }
        let outcome = *self.result.get()?;
        Some(outcome.map(|confirmed| confirmed != self.shown && live.set_magnifier_zoom_pct(confirmed)).map_err(std::io::Error::from))
    }
}

fn lens_write_key() -> Id { Id::unique(("settings-display-lens-write", MAGNIFIER_SCALE)) }

fn poll_magnifier_row(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, scope: Option<DisplayScaleAnchorScope>) -> bool {
    let Some(job) = ctx.data(|d| d.get_temp::<LensWrite>(lens_write_key())) else { return false; };
    let wake = current_wake_epoch();
    let current = !job.cancelled.load(std::sync::atomic::Ordering::Acquire) && job.current(scope,wake,&bp.settings.accessibility_cfg);
    if !current {
        job.cancelled.store(true,std::sync::atomic::Ordering::Release);
        // A job waiting for the shared storage lock will now fail its guard.
        // Keep its slot until completion so re-entry cannot start an overlapping write.
        if job.result.get().is_none() { return true; }
    }
    match job.poll(scope, wake, &mut bp.settings.accessibility_cfg) {
        None => true, // navigate normally, but keep the confirmed lens and do not queue another write.
        Some(result) => {
            ctx.data_mut(|d| d.remove::<LensWrite>(lens_write_key()));
            let needs_readback = result.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
                || (!current && job.result.get().is_some_and(Result::is_ok));
            if let Err(error) = result {
                display_save_error(f.actions, t!("Could not save accessibility settings."), error);
            }
            if needs_readback {
                // A raced write can have reached durable storage just before
                // departure. A fresh read, not the old write result, owns it.
                let id = lens_readback_key(ctx);
                ctx.data_mut(|data| {
                    if let Some(mut readback) = data.get_temp::<LensReadback>(id) {
                        readback.retire();
                        data.insert_temp(id, readback);
                    }
                });
            }
            ctx.request_repaint();
            false
        }
    }
}

// The synchronous compatibility snapshot still keeps general layout usable.
// Only this independent, visit-bound read can authorize the lens slider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LensReadout {
    Checking,
    Unavailable,
    Missing,
    Stored,
}

impl LensReadout {
    fn confirmed(self) -> bool {
        matches!(self, Self::Missing | Self::Stored)
    }

    fn reason(self) -> Option<&'static str> {
        match self {
            Self::Checking => Some(t!("Checking…")),
            Self::Unavailable => Some(t!("Readback unavailable")),
            _ => None,
        }
    }
}

type LensReadResult = Result<Option<accessibility::AccessibilityConfig>, std::io::ErrorKind>;
type LensReadReply = std::sync::Arc<std::sync::OnceLock<LensReadResult>>;
const LENS_READ_RETRY: Duration = Duration::from_secs(2);

fn read_magnifier_preferences_at(path: &std::path::Path, qa: bool)
    -> std::io::Result<Option<accessibility::AccessibilityConfig>> {
    match display_ergonomics::read_accessibility_preferences_at(path, false, qa) {
        Ok(cfg) => Ok(Some(cfg)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_magnifier_preferences() -> LensReadResult {
    display_ergonomics::with_accessibility_root(|dir, qa|
        read_magnifier_preferences_at(&dir.join(ACCESSIBILITY_FILENAME), qa))
        .map_err(|error| error.kind())
}

fn same_lens_fields(a: &accessibility::AccessibilityConfig, b: &accessibility::AccessibilityConfig) -> bool {
    a.magnifier_zoom == b.magnifier_zoom && magnifier_pct(a) == magnifier_pct(b)
        && a.ui_view_scale == b.ui_view_scale && a.ui_text_scale_pct == b.ui_text_scale_pct
}

#[derive(Clone)]
struct LensReadVisit {
    scope: DisplayScaleAnchorScope,
    frame: u64,
    expected: accessibility::AccessibilityConfig,
    paint: LensReadout,
    retry: Option<Instant>,
}

#[derive(Clone)]
struct LensReadWorker {
    reply: LensReadReply,
    retired: bool,
}

#[derive(Clone, Default)]
struct LensReadback {
    visit: Option<LensReadVisit>,
    worker: Option<LensReadWorker>,
}

impl LensReadback {
    fn retire(&mut self) {
        self.visit = None;
        if let Some(worker) = &mut self.worker {
            // Keep the slot until the abandoned read finishes. Resizing or
            // a lost foreground cannot pile up storage workers.
            worker.retired = true;
        }
    }

    fn confirmed(&self, scope: DisplayScaleAnchorScope, frame: u64,
        live: &accessibility::AccessibilityConfig) -> bool {
        self.visit.as_ref().is_some_and(|visit| visit.scope == scope && visit.frame == frame
            && visit.paint.confirmed() && same_lens_fields(&visit.expected, live))
    }

    fn advance(&mut self, scope: Option<DisplayScaleAnchorScope>, frame: u64, now: Instant,
        live: &mut accessibility::AccessibilityConfig, writing: bool,
        start: impl FnOnce() -> std::io::Result<LensReadReply>,
    ) -> (LensReadout, Option<Duration>) {
        if self.visit.as_ref().is_some_and(|visit|
            scope != Some(visit.scope) || frame.saturating_sub(visit.frame) > 1
                || !same_lens_fields(&visit.expected, live)) {
            self.retire();
        }
        if scope.is_none() {
            if self.worker.as_ref().is_some_and(|worker| worker.reply.get().is_some()) {
                self.worker = None;
            }
            return (LensReadout::Unavailable, None);
        }
        let scope = scope.unwrap();
        let visit = self.visit.get_or_insert_with(|| LensReadVisit {
            scope, frame, expected: live.clone(), paint: LensReadout::Checking, retry: None,
        });
        visit.frame = frame;
        if let Some(worker) = &self.worker
            && let Some(result) = worker.reply.get() {
            if !worker.retired && !writing {
                match result {
                    Ok(observed) => {
                        let fallback = accessibility::AccessibilityConfig::default();
                        let cfg = observed.as_ref().unwrap_or(&fallback);
                        // Only publish the lens. View mode, text size, input
                        // and opaque settings owned by other controls stay put.
                        live.magnifier_zoom = cfg.magnifier_zoom;
                        if magnifier_pct(live) != magnifier_pct(cfg) {
                            live.set_magnifier_zoom_pct(magnifier_pct(cfg));
                        }
                        visit.expected = live.clone();
                        visit.paint = if observed.is_some() { LensReadout::Stored } else { LensReadout::Missing };
                        visit.retry = None;
                    }
                    Err(_) => {
                        visit.paint = LensReadout::Unavailable;
                        visit.retry = Some(now + LENS_READ_RETRY);
                    }
                }
            }
            self.worker = None;
        }
        if !writing && !visit.paint.confirmed() && self.worker.is_none() {
            if let Some(retry) = visit.retry && now < retry {
                return (visit.paint, Some(retry.saturating_duration_since(now)));
            }
            visit.retry = None;
            match start() {
                Ok(reply) => self.worker = Some(LensReadWorker { reply, retired: false }),
                Err(_) => {
                    visit.paint = LensReadout::Unavailable;
                    visit.retry = Some(now + LENS_READ_RETRY);
                    return (visit.paint, Some(LENS_READ_RETRY));
                }
            }
        }
        (visit.paint, None)
    }
}

fn lens_readback_key(ctx: &egui::Context) -> Id {
    Id::unique(("settings-display-lens-readback", ctx.viewport_id()))
}

fn observe_magnifier_row(ctx: &egui::Context, scope: Option<DisplayScaleAnchorScope>,
    live: &mut accessibility::AccessibilityConfig, writing: bool) -> LensReadout {
    // Compute all context-owned identifiers and frame information before
    // accessing the data lock. The worker only notifies after completing.
    let id = lens_readback_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let mut readback = ctx.data(|data| data.get_temp::<LensReadback>(id)).unwrap_or_default();
    let (paint, retry) = readback.advance(scope, frame, Instant::now(), live, writing, || {
        let reply = LensReadReply::default();
        let worker = reply.clone();
        let notify = ctx.clone();
        std::thread::Builder::new().name("magnifier-readback".into()).spawn(move || {
            let _ = worker.set(read_magnifier_preferences());
            notify.request_repaint();
        })?;
        Ok(reply)
    });
    ctx.data_mut(|data| data.insert_temp(id, readback));
    if let Some(delay) = retry {
        ctx.request_repaint_after(delay);
    }
    paint
}

fn unconfirmed_magnifier_row(readout: LensReadout) -> Row {
    let title = i18n::steam_loc_or("#Settings_Display_Mangifier_Scale", t!("Magnifier Scale"));
    let mut row = choice(MAGNIFIER_SCALE, &title, "", t!("Unknown").into(), true, true,
        step_act(|_, _, _, _| {}));
    if let Row::Choice { wide_slider, .. } = &mut row {
        // The actual inline painter draws an empty track for None. In
        // particular don't use the shared range setter, which inserts 0.0.
        *wide_slider = Some(WideSlider { kind: WideSliderKind::Magnifier,
            steps: accessibility::MAGNIFIER_ZOOM_STEPS.len(), enabled: false });
    }
    debug_assert!(!readout.confirmed());
    row
}

fn magnifier_scale_row(cfg: &accessibility::AccessibilityConfig, visit: u64, enabled: bool,
    painted_scope: Option<DisplayScaleAnchorScope>, painted_wake: u64) -> Row {
    let (painted_view, painted_text, painted_lens) = (cfg.ui_view_scale, cfg.ui_text_scale_pct, cfg.magnifier_zoom);
    let levels = accessibility::MAGNIFIER_ZOOM_STEPS;
    let shown = magnifier_pct(cfg);
    let selected = levels.iter().position(|&level| level == shown);
    let enabled = enabled && selected.is_some();
    let index = selected.unwrap_or_default();
    let title = i18n::steam_loc_or("#Settings_Display_Mangifier_Scale", t!("Magnifier Scale"));
    let step = StepAct { menu: None, run: Box::new(move |bp, f, ctx, change| {
        if !enabled || bp.page_focus_epoch != visit || bp.settings.section != DISPLAY || bp.in_game()
            || !listed_dropdown_root(bp) || settings_dropdown_open(bp) || settings_dropdown_closed_this_frame(bp, ctx)
            || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx))
        { return; }
        let next = levels[change.index(levels.len(), index)];
        let Some(scope) = DisplayScaleAnchorScope::live(bp, f, ctx) else { return; };
        let live = &bp.settings.accessibility_cfg;
        let id = lens_readback_key(ctx);
        let frame = ctx.cumulative_frame_nr();
        let witnessed = ctx.data(|data| data.get_temp::<LensReadback>(id)
            .is_some_and(|readback| readback.confirmed(scope, frame, live)));
        if !witnessed || Some(scope) != painted_scope || painted_wake != current_wake_epoch() || live.ui_view_scale != painted_view
            || live.ui_text_scale_pct != painted_text || live.magnifier_zoom != painted_lens
            || next == shown || magnifier_pct(live) != shown
            || ctx.data(|d| d.get_temp::<LensWrite>(lens_write_key()).is_some()) { return; }
        let notify = ctx.clone();
        match LensWrite::start(scope, current_wake_epoch(), &bp.settings.accessibility_cfg, shown, next,
            move || notify.request_repaint(), display_ergonomics::commit_magnifier_appearance) {
            Ok(job) => { ctx.data_mut(|d| d.insert_temp(lens_write_key(), job)); }
            Err(error) => display_save_error(f.actions, t!("Could not save accessibility settings."), error),
        }
        ctx.request_repaint();
    }) };
    use_wide_slider(choice(MAGNIFIER_SCALE, &title, "", format!("{shown}%"),
        !enabled || index == 0, !enabled || index + 1 == levels.len(), step),
        WideSlider { kind: WideSliderKind::Magnifier, steps: levels.len(), enabled },
        index as f32 / (levels.len() - 1) as f32)
}

const ADVANCED_VIEW: &str = "disp-night-advanced-view";
pub(super) const NIGHT_KELVIN: &str = "disp-night-kelvin";
const NIGHT_RESET: &str = "disp-night-reset-tint";

fn advanced_view_key(ctx: &egui::Context) -> Id {
    Id::unique(("launcher-display-advanced", ctx.viewport_id()))
}

fn advanced_open(ctx: &egui::Context, visit: u64) -> bool {
    let key = advanced_view_key(ctx);
    ctx.data(|data| data.get_temp::<u64>(key)) == Some(visit)
}

fn advanced_action_current(bp: &BigPicture, ctx: &egui::Context, visit: u64, shown: bool) -> bool {
    bp.page_focus_epoch == visit && bp.settings.section == DISPLAY && !bp.in_game()
        && listed_dropdown_root(bp) && !settings_dropdown_open(bp)
        && !settings_dropdown_closed_this_frame(bp, ctx) && !ctx.will_discard()
        && crate::bigpicture::handoff::focused(ctx) && advanced_open(ctx, visit) == shown
}

fn set_advanced_open(ctx: &egui::Context, visit: u64, open: bool) {
    let key = advanced_view_key(ctx);
    ctx.data_mut(|data| {
        if open { data.insert_temp(key, visit); } else { data.remove::<u64>(key); }
    });
}

fn focus_night_action(bp: &mut BigPicture, key: &str) {
    let id = Id::unique(("bp-set-row", DISPLAY, key));
    bp.focus.redirect_direction(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
}

fn supports_night_tint(ctx: &egui::Context) -> bool {
    !color_pass::live_compositor_supports_ctm()
        && !direct_scanout_protected(scoped_output_feedback(), color_pass::live_direct_scanout_active())
        && color_pass::advanced_night_available(ctx)
}

fn reset_night_tint(cfg: &mut display_ergonomics::NightModeConfig) {
    cfg.color_temp_kelvin = display_ergonomics::DEFAULT_COLOR_TEMP_KELVIN;
    cfg.advanced = None;
}

#[derive(Clone, Copy)]
enum TintAxis { Hue, Peak, Shadow }

impl TintAxis {
    fn rail(self, tint: NightTint) -> (usize, usize) {
        match self {
            Self::Hue => (usize::from(tint.hue_deg), 61),
            Self::Peak => (usize::from(tint.peak_pct) - 50, 51),
            Self::Shadow => ((i16::from(tint.shadow_pct) + 100) as usize, 201),
        }
    }

    fn update(self, mut tint: NightTint, change: ChoiceChange) -> NightTint {
        let (current, steps) = self.rail(tint);
        let index = change.index(steps, current);
        match self {
            Self::Hue => tint.hue_deg = index as u8,
            Self::Peak => tint.peak_pct = 50 + index as u8,
            Self::Shadow => tint.shadow_pct = (index as i16 - 100) as i8,
        }
        tint
    }

    fn row(self, painted: ColorEditWitness, visit: u64, wake: u64, enabled: bool) -> Row {
        let tint = painted.night_mode.advanced.unwrap_or_default();
        let (key, title, value) = match self {
            Self::Hue => ("disp-night-hue", i18n::steam_loc_or("#Settings_Display_NightModeDominantHue",
                t!("Dominant Hue")), format!("{}°", tint.hue_deg)),
            Self::Peak => ("disp-night-peak", i18n::steam_loc_or("#Settings_Display_NightModePeakSaturation",
                t!("Peak Saturation")), format!("{}%", tint.peak_pct)),
            Self::Shadow => ("disp-night-shadow", i18n::steam_loc_or("#Settings_Display_NightModeShadowSaturation",
                t!("Shadow Saturation")), format!("{:+}%", tint.shadow_pct)),
        };
        let (index, steps) = self.rail(tint);
        let step = StepAct { menu: None, run: Box::new(move |bp, f, ctx, change| {
            if !enabled || !advanced_action_current(bp, ctx, visit, true) { return; }
            refresh_display_feedback(ctx);
            if !supports_night_tint(ctx) || bp.settings.display_hdr_protected() { return; }
            let next = self.update(tint, change);
            if next != tint && edit_display_from_settings(bp, f, ctx, painted, Some(wake),
                |_, cfg| cfg.advanced = Some(next)) {
                ctx.request_repaint();
            }
        }) };
        use_wide_slider(choice(key, &title, "", value, !enabled || index == 0,
            !enabled || index + 1 == steps, step), WideSlider {
                kind: WideSliderKind::NightTint(painted.revision(), wake), steps, enabled,
            }, index as f32 / (steps - 1) as f32)
    }
}

/// The live pass already covers the preview. Only model the saved
/// target locally while the scheduled effect is off.
pub(super) fn night_ramp(ctx: &egui::Context, cfg: display_ergonomics::NightModeConfig) -> [[u8; 3]; 16] {
    let time = cfg.requires_wall_clock().then(|| night_wall_time(ctx, current_wake_epoch())).flatten();
    // A timer says when the effect is wanted, not whether it reached the
    // screen. A neutral ramp is used both for confirmed output (no second
    // tint) and a paused, explicitly unconfirmed preview.
    let preview = night_preview_state(cfg, time,
        |tint, strength| color_pass::advanced_night_applied(ctx, tint, strength));
    let matrix = color_pass::compute_ctm_3x3(&color_pass::DisplayColorParams {
        temperature_k: u32::from(cfg.clamped_kelvin()), ..Default::default()
    });
    std::array::from_fn(|i| {
        let pixel = [i as u8 * 17; 3];
        if preview != NightPreview::Modelled { return pixel; }
        if let Some(tint) = cfg.advanced {
            return color_pass::advanced_night_sample(pixel, tint, night_kelvin_strength(cfg));
        }
        color_pass::apply_ctm_to_srgb(&matrix, pixel)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NightPreview { Modelled, Paused, Applied }

fn night_preview_state(cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    applied: impl FnOnce(NightTint, f32) -> bool) -> NightPreview {
    match cfg.configured_state_at(time) {
        Some(false) => NightPreview::Modelled,
        Some(true) if cfg.advanced.is_some_and(|tint| applied(tint, night_kelvin_strength(cfg))) => NightPreview::Applied,
        _ => NightPreview::Paused,
    }
}

fn night_preview_label(state: NightPreview) -> &'static str {
    match state {
        NightPreview::Modelled => night_feedback_text("Modelled target", "Cible modélisée", "Objetivo simulado", "Модель цели", "目标效果模拟"),
        NightPreview::Paused => night_feedback_text("Preview paused: output unconfirmed", "Aperçu en pause : sortie non confirmée", "Vista previa en pausa: salida sin confirmar", "Предпросмотр приостановлен: вывод не подтверждён", "预览暂停：尚未确认实际输出"),
        NightPreview::Applied => t!("Applied in this window"),
    }
}

fn night_feedback_text(en: &'static str, fr: &'static str, es: &'static str,
    ru: &'static str, zh: &'static str) -> &'static str {
    match i18n::language() {
        i18n::Lang::English => en,
        i18n::Lang::French => fr,
        i18n::Lang::Spanish => es,
        i18n::Lang::Russian => ru,
        i18n::Lang::SimplifiedChinese => zh,
    }
}

fn night_waiting_for_clock_label() -> &'static str {
    night_feedback_text("Saved · waiting for clock", "Enregistré · heure inconnue",
        "Guardado · esperando la hora", "Сохранено · ожидание времени", "已保存 · 等待时钟")
}

fn night_tint_status_from(cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    available: bool, applied: impl FnOnce(NightTint, f32) -> bool) -> &'static str {
    if !available { return t!("Unavailable"); }
    let Some(tint) = cfg.advanced else { return t!("Default"); };
    if cfg.configured_state_at(time).is_none() { return night_waiting_for_clock_label(); }
    let Some(strength) = night_mode_strength_at(cfg, time).filter(|s| *s > 0.0) else {
        return t!("Saved · inactive");
    };
    if applied(tint, strength) { t!("Applied in this window") }
    else { t!("Saved · effect unconfirmed") }
}

fn night_tint_status(ctx: &egui::Context, cfg: display_ergonomics::NightModeConfig,
    wake: u64, available: bool) -> &'static str {
    let time = (available && cfg.advanced.is_some() && cfg.requires_wall_clock() && current_wake_epoch() == wake)
        .then(|| night_wall_time(ctx, wake)).flatten().filter(|_| current_wake_epoch() == wake);
    night_tint_status_from(cfg, time, available,
        |tint, strength| current_wake_epoch() == wake && color_pass::advanced_night_applied(ctx, tint, strength))
}

fn insert_night_advanced(rows: &mut Vec<Row>, visit: u64, ctx: &egui::Context,
    painted: ColorEditWitness, wake: u64, editable: bool, tint_available: impl FnOnce() -> bool) {
    let Some(index) = rows.iter().rposition(|row| matches!(row,
        Row::Toggle { key, .. } | Row::Choice { key, .. } if key.starts_with("disp-night-"))) else { return };
    let open = advanced_open(ctx, visit);
    let caption = if open { t!("Basic View") } else { t!("Advanced View") };
    rows.insert(index + 1, action_row(ADVANCED_VIEW, "", caption, act(move |bp, _, ctx| {
        if !advanced_action_current(bp, ctx, visit, open) { return; }
        set_advanced_open(ctx, visit, !open);
        focus_night_action(bp, if !open && editable { NIGHT_KELVIN } else { ADVANCED_VIEW });
        ctx.request_repaint();
    })));
    if !open { return; }
    let current = painted.night_mode.clamped_kelvin();
    if !editable {
        rows.insert(index + 1, Row::Info { label: t!("Night Mode Warmth").into(),
            value: format!("{current}K · {}", t!("Unavailable")) });
        return;
    }
    let (levels, selected) = night_kelvin_levels(current);
    let options = levels.iter().map(|k| (format!("night:{wake}:{}:{k}", painted.revision()),
        format!("{k}K"))).collect::<Vec<_>>();
    rows.insert(index + 1, choice(NIGHT_KELVIN, t!("Night Mode Warmth"),
        t!("Target Night Mode color temperature (2700K–6500K)."), format!("{current}K"),
        selected == 0, selected + 1 == levels.len(), keyed_menu_step(options, Some(selected),
            move |bp, f, ctx, change| {
                if bp.page_focus_epoch != visit || !advanced_open(ctx, visit)
                    || bp.settings.section != DISPLAY || !listed_dropdown_root(bp) { return; }
                let next = levels[change.index(levels.len(), selected)];
                if next != current {
                    edit_display_from_settings(bp, f, ctx, painted, Some(wake),
                        |_, night| night.color_temp_kelvin = next);
                }
            })));
    // Read the live capability only when building an editable, open detail.
    let available = tint_available();
    let cfg = painted.night_mode;
    let time = cfg.requires_wall_clock().then(|| night_wall_time(ctx, wake)).flatten();
    let preview = night_preview_state(cfg, time, |tint, strength|
        wake == current_wake_epoch() && color_pass::advanced_night_applied(ctx, tint, strength));
    rows.insert(index + 2, Row::Info { label: t!("Night Mode Tint").into(),
        value: night_preview_label(preview).into() });
    let mut at = index + 3;
    if available || painted.night_mode.advanced.is_some() {
        for axis in [TintAxis::Hue, TintAxis::Peak, TintAxis::Shadow] {
            rows.insert(at, axis.row(painted, visit, wake, available));
            at += 1;
        }
        rows.insert(at, Row::Info {
            label: t!("Launcher night tint").into(),
            value: night_tint_status(ctx, painted.night_mode, wake, available).into(),
        });
        at += 1;
    }
    if current != display_ergonomics::DEFAULT_COLOR_TEMP_KELVIN || painted.night_mode.advanced.is_some() {
        rows.insert(at, action_row(NIGHT_RESET, "", t!("Reset to default"), act(move |bp, f, ctx| {
            if !advanced_action_current(bp, ctx, visit, true) { return; }
            if edit_display_from_settings(bp, f, ctx, painted, Some(wake),
                |_, night| reset_night_tint(night))
            {
                focus_night_action(bp, NIGHT_KELVIN);
                ctx.request_repaint();
            }
        })));
    }
}

pub(super) const DISPLAY_COLOR_DISCLOSURE: &str = "disp-open-color-controls";
pub(super) const LOCKED_COLOR_PRESET: &str = "disp-color-preset-locked";
pub(super) const LOCKED_COLOR_RESET: &str = "disp-color-reset-locked";
pub(super) const LOCKED_COLOR_VIBRANCE: &str = "disp-vibrancy-locked";
pub(super) const LOCKED_COLOR_TEMPERATURE: &str = "disp-color-temp-locked";

pub(super) fn locked_color_choice(key: &str) -> bool {
    matches!(key, LOCKED_COLOR_PRESET | LOCKED_COLOR_VIBRANCE | LOCKED_COLOR_TEMPERATURE)
}

fn retire_inline_color_input(bp: &mut BigPicture, ctx: &egui::Context, launcher: bool) {
    let preset = Id::unique(("bp-set-row", DISPLAY, "disp-color-preset"));
    let color_row = |id| ["disp-color-preset", "disp-vibrancy", "disp-color-temp", "disp-color-reset"]
        .into_iter().any(|key| id == Id::unique(("bp-set-row", DISPLAY, key)));
    let dropdown = bp.settings.listed_dropdown.opened.as_ref().is_some_and(|(origin, _)|
        origin.section == DISPLAY && origin.row == preset);
    if dropdown { let _ = bp.settings.listed_dropdown.close(ctx); }
    if dropdown || bp.focus.current.is_some_and(color_row) || bp.settings.last_focus.is_some_and(color_row)
        || bp.settings.pending_step.is_some_and(|(id, _)| color_row(id))
    {
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.settings.pending_step = None;
        let id = if launcher { Id::unique(("bp-set-row", DISPLAY, DISPLAY_COLOR_DISCLOSURE)) }
            else { nav_id(DISPLAY) };
        bp.focus.redirect_direction(id);
        bp.settings.last_focus = Some(id);
        bp.settings.last_row_index = None;
        bp.settings.rows_paused = None;
    }
}

fn lock_inline_color_rows(rows: &mut [Row], reason: &str, vib_idx: usize, temp_idx: usize) {
    // In-game/legacy inline pages still preserve the exact displayed values,
    // shape and reason, but locked controls carry no registered action.
    for row in rows {
        match row {
            Row::Choice { key, note, at_start, at_end, slider_fraction, wide_slider, step, .. } => {
                let (locked, rail) = match key.as_str() {
                    "disp-color-preset" => (LOCKED_COLOR_PRESET, None),
                    "disp-vibrancy" => (LOCKED_COLOR_VIBRANCE, Some((WideSliderKind::ColorVibrance, vib_idx, DISPLAY_VIBRANCY_STEPS.len()))),
                    "disp-color-temp" => (LOCKED_COLOR_TEMPERATURE, Some((WideSliderKind::ColorTemperature, temp_idx, color_pass::DISPLAY_TEMP_STEPS_K.len()))),
                    _ => continue,
                };
                *key = locked.into();
                *note = reason.into();
                *at_start = true;
                *at_end = true;
                *step = step_act(|_, _, _, _| {});
                if let Some((kind, index, count)) = rail {
                    *slider_fraction = Some(index as f32 / (count - 1) as f32);
                    *wide_slider = Some(WideSlider { kind, steps: count, enabled: false });
                }
            }
            Row::Button { key, label, act: action, .. } if key == "disp-color-reset" => {
                *key = LOCKED_COLOR_RESET.into();
                label.push_str("\n");
                label.push_str(reason);
                *action = act(|_, _, _| {});
            }
            _ => {}
        }
    }
}

pub(super) fn display_color_group_member(row: &Row) -> bool {
    match row {
        Row::ColorPreview { .. } => true,
        Row::Choice { key, .. } => matches!(key.as_str(),
            "disp-color-preset" | "disp-vibrancy" | "disp-color-temp") || locked_color_choice(key),
        Row::Button { key, .. } => matches!(key.as_str(), "disp-color-reset" | LOCKED_COLOR_RESET),
        _ => false,
    }
}

pub(super) fn toggle_display_color_disclosure(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    color_editor::open(bp, f, ctx);
}

pub(in crate::bigpicture) fn draw_color_editor(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame) {
    color_editor::draw(bp, ui, f);
}

pub(super) fn steam_display_with_color_disclosure(rows: Vec<Row>, expanded: bool) -> Vec<Row> {
    if !rows.iter().any(display_color_group_member) {
        return rows;
    }
    let (colors, mut overview): (Vec<_>, Vec<_>) = rows.into_iter().partition(display_color_group_member);
    let location = overview.iter().position(|r| {
        matches!(r, Row::Choice { key, .. } if key == "disp-refresh-rate")
    }).map_or(overview.len().min(1), |i| i + 1);
    let label = t!("Adjust Display Colors");
    let entry = Row::Button {
        key: DISPLAY_COLOR_DISCLOSURE.into(),
        icon: icons::PAINT,
        label: label.into(),
        danger: false,
        checked: false,
        act: act(toggle_display_color_disclosure),
    };
    overview.splice(location..location, std::iter::once(entry).chain(colors.into_iter().filter(|_| expanded)));
    overview
}

#[cfg(test)]
mod w06_display_controls_tests {
    use super::*;

    fn fixture_choice(key: &str) -> Row {
        choice(key, key, "", "value".into(), false, false, step_act(|_,_,_,_| {}))
    }

    #[test]
    fn w52_magnifier_rail_uses_confirmed_lens_levels_without_changing_view_scale() {
        let mut cfg = accessibility::AccessibilityConfig::default();
        cfg.set_ui_text_scale_pct(125);
        let original = cfg.clone();
        let mut raw = serde_json::to_value(&cfg).unwrap();
        raw["future"] = serde_json::json!(19);
        for (before, next, position) in [(150, 200, 0.5), (200, 300, 1.0), (300, 150, 0.0)] {
            assert!(save_magnifier_scale(&mut cfg, before, next, |from, to| {
                display_ergonomics::merge_preference_fields(from, to, from, &mut raw)
            }).unwrap());
            assert_eq!(raw["future"], 19);
            assert_eq!(cfg.ui_text_scale_pct, 125);
            assert_eq!(cfg.ui_view_scale, original.ui_view_scale);
            assert_eq!(cfg.magnifier_zoom, original.magnifier_zoom);
            assert_eq!(magnifier_pct(&cfg), next);
            let Row::Choice { key, value, wide_slider: Some(slider), slider_fraction, .. }
                = magnifier_scale_row(&cfg, 3, true, None, 0) else { panic!() };
            assert_eq!(key, MAGNIFIER_SCALE);
            assert_eq!(value, format!("{next}%"));
            assert_eq!(slider.kind, WideSliderKind::Magnifier);
            assert_eq!(slider.steps, 3);
            assert_eq!(slider_fraction, Some(position));
        }
        let prior = cfg.clone();
        assert!(save_magnifier_scale(&mut cfg, 200, 300, |_, _| panic!("stale paint")).is_err());
        assert!(save_magnifier_scale(&mut cfg, 150, 175, |_, _| panic!("unsupported zoom")).is_err());
        assert!(save_magnifier_scale(&mut cfg, 150, 200, |from, _| Ok(from.clone())).is_err());
        assert!(save_magnifier_scale(&mut cfg, 150, 200, |_, _| Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert_eq!(cfg, prior);
    }

    #[test]
    fn w52_night_kelvin_basic_uses_exact_current_advanced_grid_and_both_directions() {
        use display_ergonomics::{MIN_COLOR_TEMP_KELVIN as MIN, MAX_COLOR_TEMP_KELVIN as MAX};
        let mut previous = 1.0;
        for current in MIN..=MAX {
            let (levels, selected) = night_kelvin_levels(current);
            assert_eq!(levels[selected], current);
            assert_eq!(levels.first(), Some(&MIN));
            assert_eq!(levels.last(), Some(&MAX));
            assert!(levels.windows(2).all(|pair| pair[0] < pair[1]));
            let fraction = night_warmth_fraction(current);
            assert_eq!(fraction, f32::from(MAX - current) / f32::from(MAX - MIN));
            if current > MIN { assert!(fraction < previous); }
            previous = fraction;
            assert_eq!(night_warmth_target(current, ChoiceChange::Pick(0)), (current != MAX).then_some(MAX));
            assert_eq!(night_warmth_target(current, ChoiceChange::Pick(NIGHT_KELVIN_STEPS - 1)), (current != MIN).then_some(MIN));
            assert_eq!(night_warmth_target(current, ChoiceChange::Step(-1)), levels.get(selected + 1).copied());
            assert_eq!(night_warmth_target(current, ChoiceChange::Step(1)),
                selected.checked_sub(1).map(|i| levels[i]));
            assert_eq!(step_night_kelvin(current, -1, false, false), selected.checked_sub(1).map(|i| levels[i]));
            assert_eq!(step_night_kelvin(current, 1, false, false), levels.get(selected + 1).copied());
            assert_eq!(night_warmth_target(current, ChoiceChange::Pick(NIGHT_KELVIN_STEPS)), None);
        }
        for (from, delta, to) in [(6400, -1, 6500), (2800, 1, 2700), (2801, 1, 2800), (6499, -1, 6500),
            (2900, -1, 3000)] {
            assert_eq!(night_warmth_target(from, ChoiceChange::Step(delta)), Some(to));
        }
        assert_eq!(night_warmth_target(6500, ChoiceChange::Step(-1)), None);
        assert_eq!(night_warmth_target(2700, ChoiceChange::Step(1)), None);
        assert_eq!(night_warmth_target(3400, ChoiceChange::Step(0)), None);
        for index in 0..NIGHT_KELVIN_STEPS {
            let k = MAX - index as u16 * NIGHT_KELVIN_STEP_K;
            assert_eq!(night_warmth_target(k, ChoiceChange::Pick(index)), None);
        }
    }

    #[test]
    fn w52_night_tint_missing_clock_is_not_inactive_or_old_applied() {
        use display_ergonomics::{NightModeConfig, NightModeSchedule};
        let mut cfg = NightModeConfig { enabled: true, use_schedule: true,
            schedule: NightModeSchedule::new(22 * 60, 6 * 60), color_temp_kelvin: 3400,
            advanced: Some(NightTint::default()) };
        let reject_receipt = |_, _| panic!("inactive/unknown may not consume an earlier applied witness");
        assert_eq!(night_tint_status_from(cfg, None, true, reject_receipt), night_waiting_for_clock_label());
        assert_eq!(night_tint_status_from(cfg, None, false, reject_receipt), t!("Unavailable"));
        assert_eq!(night_tint_status_from(cfg, test_night_sample(360), true, reject_receipt), t!("Saved · inactive"));
        assert_eq!(night_tint_status_from(cfg, test_night_sample(0), true, |_, _| false), t!("Saved · effect unconfirmed"));
        assert_eq!(night_tint_status_from(cfg, test_night_sample(0), true, |_, _| true), t!("Applied in this window"));
        cfg.color_temp_kelvin = 6500;
        assert_eq!(night_tint_status_from(cfg, None, true, reject_receipt), night_waiting_for_clock_label());
        assert_eq!(night_tint_status_from(cfg, test_night_sample(0), true, reject_receipt), t!("Saved · inactive"));
        cfg.advanced = None;
        assert_eq!(night_tint_status_from(cfg, None, true, reject_receipt), t!("Default"));
    }

    #[test]
    fn w52_night_output_protection_and_qam_note_use_current_evidence_not_a_guard_claim() {
        use NightOutputProtection::*;
        use display_ergonomics::{NightModeConfig, NightModeSchedule};
        let cfg = NightModeConfig { enabled: true, use_schedule: true,
            schedule: NightModeSchedule::new(1320, 360), color_temp_kelvin: 3400,
            advanced: Some(NightTint::default()) };
        let sample = |hdr| RuntimeOutputFeedback { managed: true, hdr, direct_scanout: Some(false), ..Default::default() };
        let time = test_night_sample(0);
        for (feedback, independent, legacy, auto, want) in [
            (sample(Some(false)), false, true, false, Clear), // fresh SDR overrides old legacy latch
            (sample(None), false, false, false, UnknownOutput),
            (sample(None), true, true, true, UnknownOutput), // fresh wake lacks current output proof
            (sample(Some(true)), false, false, false, ConfirmedHdr),
            (sample(Some(false)), true, false, true, ProtectionOnly), // requested Auto HDR isn't applied mapping
            (RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Auto, ..sample(Some(false)) },
                false, false, false, ConfirmedHdr),
            (RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::NativePq, ..sample(Some(false)) },
                false, false, false, ConfirmedHdr),
            (RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::StandardPq, ..sample(Some(true)) },
                false, false, false, ConfirmedHdr),
            (RuntimeOutputFeedback { mapping: color_pass::OutputColorMapping::Unconfirmed, ..sample(Some(false)) },
                false, false, false, UnknownOutput),
            (sample(Some(false)), true, false, false, ProtectionOnly),
            (RuntimeOutputFeedback::default(), false, true, false, ProtectionOnly),
            (RuntimeOutputFeedback::default(), true, false, true, ProtectionOnly),
            (RuntimeOutputFeedback::default(), false, false, false, Clear),
        ] {
            let protection = night_output_protection(feedback, independent, legacy, auto);
            assert_eq!(protection, want);
            assert_eq!(protection != Clear, hdr_feedback_protected(feedback, independent, legacy));
            for launcher in [false, true] {
                let (block, note) = qam_night_feedback_from(cfg, time, true, feedback, protection, false, false, launcher);
                assert_eq!(block, protection.reason());
                if let Some(reason) = block { assert_eq!(note.as_deref(), Some(reason)); }
                if want == UnknownOutput || want == ProtectionOnly {
                    assert_ne!(block, ConfirmedHdr.reason());
                }
            }
        }
        assert_eq!(Clear.at_wake(10, 11), UnknownOutput);
        assert_eq!(ConfirmedHdr.at_wake(10, 11), UnknownOutput);
        assert_eq!(ConfirmedHdr.at_wake(11, 11), ConfirmedHdr);
        let old_hdr = sample(Some(true));
        let (block, note) = qam_night_feedback_from(cfg, time, true, old_hdr,
            ConfirmedHdr.at_wake(10, 11), false, false, false);
        assert_eq!(block, UnknownOutput.reason());
        assert_eq!(note.as_deref(), block);
        let feedback = sample(Some(false));
        let (block, no_clock) = qam_night_feedback_from(cfg, None, true, feedback, Clear, false, false, true);
        assert_eq!(block, None);
        let (_, outside) = qam_night_feedback_from(cfg, test_night_sample(360), true, feedback, Clear, false, false, true);
        assert!(no_clock.is_some() && outside.is_some() && no_clock != outside);
        assert_eq!(qam_night_feedback_from(cfg, time, false, feedback, ConfirmedHdr, false, false, true).0,
            Some(t!("Unavailable")));
    }

    #[test]
    fn w52_tint_controls_keep_exact_endpoints_and_reset_only_night_color() {
        let mut tint = NightTint::default();
        for axis in [TintAxis::Hue, TintAxis::Peak, TintAxis::Shadow] {
            let (i, count) = axis.rail(tint);
            assert_eq!(axis.rail(axis.update(tint, ChoiceChange::Step(-1))).0, i - 1);
            assert_eq!(axis.rail(axis.update(tint, ChoiceChange::Step(1))).0, i + 1);
            assert_eq!(axis.update(tint, ChoiceChange::Pick(count)), tint);
            tint = axis.update(tint, ChoiceChange::Pick(count - 1));
        }
        assert_eq!(<[i16; 3]>::from(tint), [60, 100, 100]);
        let ctx = egui::Context::default();
        let mut cfg = display_ergonomics::NightModeConfig {
            enabled: true, use_schedule: false, color_temp_kelvin: 2700,
            advanced: Some(tint), ..Default::default()
        };
        assert_eq!(night_tint_status(&ctx, cfg, 0, false), t!("Unavailable"));
        assert_eq!(night_tint_status(&ctx, cfg, 0, true), t!("Saved · effect unconfirmed"));
        assert_eq!(night_preview_state(cfg, None, |_, _| false), NightPreview::Paused);
        assert_eq!(night_preview_state(cfg, None, |t, s| t == tint && s == 1.0), NightPreview::Applied);
        assert_eq!(night_ramp(&ctx, cfg)[8], [136; 3], "unconfirmed active output stays paused, not labelled applied");
        cfg.enabled = false;
        assert_eq!(night_tint_status(&ctx, cfg, 0, true), t!("Saved · inactive"));
        assert_eq!(night_ramp(&ctx, cfg)[8], color_pass::advanced_night_sample([136; 3], tint, 1.0));
        let before = cfg;
        reset_night_tint(&mut cfg);
        assert_eq!(cfg, display_ergonomics::NightModeConfig {
            advanced: None, color_temp_kelvin: display_ergonomics::DEFAULT_COLOR_TEMP_KELVIN, ..before
        });
    }

    fn synthetic_night_witness(night_mode: display_ergonomics::NightModeConfig) -> ColorEditWitness {
        ColorEditWitness { settings: Default::default(), night_mode, profile: None, revision: 0 }
    }

    #[test]
    fn w52_saved_tint_is_read_only_without_output_and_hidden_when_folded() {
        let ctx = egui::Context::default();
        let painted = synthetic_night_witness(display_ergonomics::NightModeConfig {
            enabled: false,
            advanced: Some(NightTint { hue_deg: 4, peak_pct: 93, shadow_pct: -75 }),
            ..Default::default()
        });
        let rows = |editable| {
            let mut rows = vec![fixture_choice("disp-night-temp")];
            insert_night_advanced(&mut rows, 11, &ctx, painted, 8, editable, || false);
            rows
        };
        let assert_folded = |rows: &[Row]| {
            assert!(matches!(rows, [Row::Choice { key: warmth, .. }, Row::Button { key, label, .. }]
                if warmth == "disp-night-temp" && key == ADVANCED_VIEW && label == t!("Advanced View")));
        };
        assert_folded(&rows(true));
        set_advanced_open(&ctx, 11, true);
        let expanded = rows(true);
        assert_eq!(expanded.len(), 9);
        assert!(matches!(&expanded[2], Row::Info { label, value }
            if label == t!("Night Mode Tint") && value == night_preview_label(NightPreview::Modelled)));
        for (at, axis, caption, count) in [
            (3, "disp-night-hue", "4°", 61),
            (4, "disp-night-peak", "93%", 51),
            (5, "disp-night-shadow", "-75%", 201),
        ] {
            let Row::Choice { key, value, at_start, at_end, wide_slider: Some(slider), .. } = &expanded[at]
                else { panic!("missing saved {axis} slider") };
            assert_eq!(key, axis);
            assert_eq!(value, caption);
            assert_eq!(slider.steps, count);
            assert!(!slider.enabled && *at_start && *at_end);
        }
        assert!(matches!(&expanded[6], Row::Info { label, value }
            if label == t!("Launcher night tint") && value == t!("Unavailable")));
        assert!(matches!(&expanded[7], Row::Button { key, .. } if key == NIGHT_RESET));
        assert!(matches!(&expanded[8], Row::Button { key, label, .. }
            if key == ADVANCED_VIEW && label == t!("Basic View")));
        assert!(!rows(false).iter().any(|row| matches!(row, Row::Button { key, .. } if key == NIGHT_RESET)));
        set_advanced_open(&ctx, 11, false);
        assert_folded(&rows(true));
    }

    #[test]
    fn w52_failed_night_tint_readback_cannot_drive_a_live_window() {
        COLOR_PREFERENCE_RECEIPT.set(None);
        let ctx = egui::Context::default();
        let mut settings = SettingsState::default();
        let before = settings.color_edit_witness();
        let tint = NightTint { hue_deg: 40, ..Default::default() };
        let set = |_: &mut color_pass::DisplayColorEngine, cfg: &mut display_ergonomics::NightModeConfig|
            cfg.advanced = Some(tint);
        assert!(commit_confirmed_display(&mut settings, &ctx, before, set, |old, _| Ok(*old)).is_err());
        assert_eq!(settings.color_edit_witness(), before);
        assert!(commit_confirmed_display(&mut settings, &ctx, before, set, |_, desired| Ok(*desired)).unwrap());
        let current = settings.color_edit_witness();
        assert_eq!(current.night_mode.advanced, Some(tint));
        assert_eq!(current.settings, before.settings);
        assert!(commit_confirmed_display(&mut settings, &ctx, before, set, |_, _| panic!("stale edit")).is_err());
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w52_night_detail_is_visit_local_and_keeps_the_ordinary_display_rows() {
        let ctx = egui::Context::default();
        let painted = synthetic_night_witness(display_ergonomics::NightModeConfig {
            enabled: false, color_temp_kelvin: 3625, advanced: None, ..Default::default()
        });
        let rows = |visit, editable| {
            let mut rows = vec![fixture_choice("disp-night-temp"), fixture_choice("disp-refresh-rate")];
            insert_night_advanced(&mut rows, visit, &ctx, painted, 9, editable, || false);
            rows
        };
        assert!(matches!(&rows(7, true)[1], Row::Button { key, label, .. }
            if key == ADVANCED_VIEW && label == t!("Advanced View")));
        set_advanced_open(&ctx, 7, true);
        let expanded = rows(7, true);
        let Row::Choice { key, step, value, .. } = &expanded[1] else { panic!() };
        assert_eq!(key, NIGHT_KELVIN);
        assert_eq!(value, "3625K");
        let options = step.menu.as_ref().unwrap();
        assert_eq!(options.entries[options.selected.unwrap()].1, "3625K");
        assert_eq!(options.entries.first().unwrap().1, "2700K");
        assert_eq!(options.entries.last().unwrap().1, "6500K");
        assert_eq!(expanded.len(), 6);
        assert!(matches!(&expanded[0], Row::Choice { key, .. } if key == "disp-night-temp"));
        assert!(matches!(&expanded[2], Row::Info { label, value }
            if label == t!("Night Mode Tint") && value == night_preview_label(NightPreview::Modelled)));
        assert!(matches!(&expanded[3], Row::Button { key, .. } if key == NIGHT_RESET));
        assert!(matches!(&expanded[4], Row::Button { key, label, .. }
            if key == ADVANCED_VIEW && label == t!("Basic View")));
        assert!(matches!(&expanded[5], Row::Choice { key, .. } if key == "disp-refresh-rate"));
        assert!(matches!(rows(7, false).as_slice(), [Row::Choice { .. }, Row::Info { .. },
            Row::Button { key, .. }, Row::Choice { .. }] if key == ADVANCED_VIEW));
        assert_eq!(rows(8, true).len(), 3);
        set_advanced_open(&ctx, 7, false);
        assert_eq!(rows(7, true).len(), 3);
        let mut bp = BigPicture::default();
        let opener = Id::unique(("bp-set-row", DISPLAY, ADVANCED_VIEW));
        bp.settings.pending_step = Some((opener, 1));
        focus_night_action(&mut bp, ADVANCED_VIEW);
        assert_eq!(bp.focus.current, Some(opener));
        assert_eq!(bp.settings.last_focus, Some(opener));
        assert!(bp.settings.pending_step.is_none());
    }

    #[test]
    fn w52_external_status_requires_an_active_external_output_and_scopes_diagnostics() {
        let detail = "Synthetic unverified output";
        for scope in [LauncherOutputScope::InternalOnly, LauncherOutputScope::Unknown, LauncherOutputScope::External] {
            let status = Row::Info { label: t!("External display apply status").into(), value: detail.into() };
            let rows = steam_launcher_display_rows(vec![status], fixture_choice("disp-acc-text-scale"), true,
                true, SettingsState::default().color_edit_witness(), current_wake_epoch(), 5, 7, scope, false);
            assert_eq!(rows.iter().any(|r| matches!(r, Row::Info { value, .. } if value == detail)),
                scope == LauncherOutputScope::External);
        }
        for expanded in [true, false] {
            assert_eq!(external_apply_notice(false, expanded, detail, false), None);
            assert_eq!(external_apply_notice(false, expanded, "Synthetic; profile not saved: error", false), None);
        }
        assert_eq!(external_apply_notice(true, false, detail, true), None);
        assert_eq!(external_apply_notice(true, false, detail, false).as_deref(),
            Some(t!("External display scale not confirmed")));
        assert_eq!(external_apply_notice(true, false, "Synthetic; profile not saved: error", false).as_deref(),
            Some(t!("Could not save the dock display profile.")));
        assert!(external_apply_notice(true, true, detail, false).unwrap().ends_with(detail));
    }

    #[test]
    fn w52_schedule_pair_keeps_its_order_minutes_and_enabled_menu_only() {
        for (schedule, editable) in [(false, true), (true, true), (true, false)] {
            let time = |key: &str, hour: u8| choice(key, key, "help", night_hour_label(hour, 15),
                !schedule || hour == 0, !schedule || hour == 23,
                menu_step((0u8..24).map(|h| night_hour_label(h, 15)), Some(usize::from(hour)), |_,_,_,_| {}));
            let rows = steam_launcher_display_rows(vec![time("disp-night-to", 0), time("disp-night-from", 23)],
                fixture_choice("disp-acc-text-scale"), false, editable, SettingsState::default().color_edit_witness(),
                current_wake_epoch(), 5, 7, LauncherOutputScope::InternalOnly, false);
            let start = rows.iter().position(|r| matches!(r, Row::Choice { key, .. } if key == "disp-night-from")).unwrap();
            for (offset, name, hour) in [(0, "disp-night-from", 23), (1, "disp-night-to", 0)] {
                let Row::Choice { key, value, step, at_start, at_end, .. } = &rows[start + offset] else { panic!() };
                assert_eq!(key, name);
                assert_eq!(value, &night_hour_label(hour, 15));
                assert_eq!(*at_start && *at_end, !(schedule && editable));
                assert_eq!(step.menu.is_some(), schedule && editable);
                if let Some(menu) = &step.menu {
                    assert_eq!(menu.entries.len(), 24);
                    assert_eq!(menu.selected, Some(usize::from(hour)));
                    assert_eq!(menu.entries[8].1, "08:15");
                }
            }
        }
    }

    #[test]
    fn w06_display_controls_order_and_disabled_capabilities() {
        let rows = vec![
            unavailable_brightness_row(t!("Backlight unavailable")),
            fixture_choice("disp-refresh-rate"),
            fixture_choice("disp-vibrancy"),
            fixture_choice("disp-color-temp"),
            toggle("disp-auto-resolution", "resolution", "help", true, act(|_,_,_| {})),
            Row::Info { label: t!("Resolution").into(), value: t!("Automatic").into() },
            fixture_choice("disp-max-game-resolution"),
            toggle("disp-night-mode", "Night", "", false, act(|_,_,_| {})),
            fixture_choice("disp-night-temp"),
            hdr_readout(color_pass::HdrColorGuard::HDR_ACTIVE, RuntimeOutputFeedback { hdr: Some(true), ..Default::default() }),
        ];
        let painted = synthetic_night_witness(Default::default());
        let rows = steam_launcher_display_rows(rows, fixture_choice("disp-acc-text-scale"), false, false,
            painted, current_wake_epoch(), 5, 7, LauncherOutputScope::External, true);
        assert!(matches!(&rows[0], Row::Choice {
            key, label, value, note, at_start: true, at_end: true, slider_fraction: None,
            wide_slider: Some(WideSlider { kind: WideSliderKind::Brightness, enabled: false, .. }), ..
        } if key == "disp-brightness" && label == t!("Brightness")
            && value.is_empty() && note == t!("Backlight unavailable")));
        assert!(matches!(&rows[1], Row::Toggle { key, on: false, enabled: false, note, .. }
            if key == "disp-adaptive-brightness" && note == t!("Not supported on this device")));
        assert!(matches!(&rows[2], Row::Button { key, .. } if key == DISPLAY_COLOR_DISCLOSURE));
        assert!(matches!(&rows[3], Row::Toggle { key, .. } if key == "disp-auto-resolution"));
        assert!(matches!(&rows[4], Row::Choice { key, .. } if key == "disp-max-game-resolution"));
        assert!(matches!(&rows[5], Row::Toggle { key, on: false, enabled: false, note, .. }
            if key == "disp-auto-ui-scale" && note == t!("Not supported on this device")));
        assert!(matches!(&rows[6], Row::Toggle { key, label, on: false, enabled: false, note, .. }
            if key == "disp-auto-image-scale" && label == t!("Automatically Scale Image (external display)")
                && note == t!("External display scale not confirmed")));
        assert!(matches!(&rows[7], Row::Choice { key, .. } if key == "disp-acc-text-scale"));
        assert!(matches!(&rows[8], Row::Toggle { key, enabled: false, .. } if key == "disp-night-mode"));
        assert!(matches!(&rows[9], Row::Choice { key, wide_slider: Some(WideSlider { kind: WideSliderKind::NightWarmth, enabled: false, .. }), .. } if key == "disp-night-temp"));
        let locked = night_window_note(false, painted.night_mode).unwrap();
        assert!(matches!(&rows[10], Row::Info { label, value }
            if label == t!("Night Mode Schedule") && value == locked));
        assert!(matches!(&rows[11], Row::Choice { key, .. } if key == "disp-refresh-rate"));
        assert!(!rows.iter().any(display_color_group_member));
    }

    #[test]
    fn w50_launcher_display_hides_only_disconnected_external_controls() {
        for scope in [LauncherOutputScope::InternalOnly, LauncherOutputScope::Unknown, LauncherOutputScope::External] {
            let rows = vec![
                unavailable_brightness_row(t!("Backlight unavailable")),
                fixture_choice("disp-refresh-rate"),
                toggle("disp-auto-resolution", "resolution", "help", true, act(|_,_,_| {})),
                fixture_choice("disp-resolution"),
                fixture_choice("disp-max-game-resolution"),
                toggle("disp-auto-ui-scale", "ui scale", "", true, act(|_,_,_| {})),
                unavailable_image_scale_row(t!("External display scale not confirmed")),
                fixture_choice("disp-dock-scaling"),
                toggle("disp-night-mode", "Night", "", false, act(|_,_,_| {})),
            ];
            let external = scope == LauncherOutputScope::External;
            let rows = steam_launcher_display_rows(rows, fixture_choice("disp-acc-text-scale"), false, true,
                SettingsState::default().color_edit_witness(), current_wake_epoch(), 5, 7, scope, external);
            let keys: Vec<_> = rows.iter().filter_map(|row| match row {
                Row::Choice { key, .. } | Row::Toggle { key, .. } | Row::Button { key, .. } => Some(key.as_str()),
                _ => None,
            }).collect();
            let cap = keys.iter().position(|key| *key == "disp-max-game-resolution").unwrap();
            assert_eq!(keys[cap + 1], "disp-auto-ui-scale");
            assert_eq!(keys[cap + if external {3} else {2}], "disp-acc-text-scale");
            for key in ["disp-auto-resolution", "disp-resolution", "disp-auto-image-scale", "disp-dock-scaling"] {
                assert_eq!(keys.iter().filter(|value| **value == key).count(), usize::from(external));
            }
            assert!(rows.iter().any(|row| matches!(row, Row::Toggle { key, on: true, enabled: true, .. } if key == "disp-auto-ui-scale")));
        }
    }

    #[test]
    fn w52_legacy_color_lock_preserves_values_and_removes_every_edit_action() {
        let mut rows = vec![
            choice("disp-color-preset", "Preset", "", "Native".into(), false, false,
                menu_step(color_pass::ColorPreset::ALL.map(color_preset_label), Some(0), |_, _, _, _| {})),
            choice("disp-vibrancy", "Vibrance", "", "1.00×".into(), false, false, step_act(|_,_,_,_| {})),
            choice("disp-color-temp", "Temperature", "", "6500K".into(), false, false, step_act(|_,_,_,_| {})),
            action_row("disp-color-reset", "", "Reset", act(|_,_,_| {})),
        ];
        lock_inline_color_rows(&mut rows, "synthetic HDR lock", 5, 7);
        assert!(matches!(&rows[0], Row::Choice { key, value, note, at_start:true, at_end:true, step, .. }
            if key==LOCKED_COLOR_PRESET && value=="Native" && note=="synthetic HDR lock" && step.menu.is_none()));
        for (row, key, value, n) in [(&rows[1], LOCKED_COLOR_VIBRANCE, "1.00×", DISPLAY_VIBRANCY_STEPS.len()),
            (&rows[2], LOCKED_COLOR_TEMPERATURE, "6500K", color_pass::DISPLAY_TEMP_STEPS_K.len())] {
            assert!(matches!(row, Row::Choice { key:k, value:v, note, at_start:true, at_end:true,
                wide_slider:Some(WideSlider { enabled:false,steps,.. }), step, .. }
                if k==key && v==value && note=="synthetic HDR lock" && *steps==n && step.menu.is_none()));
        }
        assert!(matches!(&rows[3], Row::Button { key,label,.. }
            if key==LOCKED_COLOR_RESET && label.contains("synthetic HDR lock")));
        assert!(rows.iter().all(display_color_group_member));
    }

    #[test]
    fn w06_display_controls_color_and_temperature_are_real_ranges() {
        let rows = steam_launcher_display_rows(vec![fixture_choice("disp-vibrancy"), fixture_choice("disp-color-temp")],
            fixture_choice("disp-acc-text-scale"), true, true, SettingsState::default().color_edit_witness(), current_wake_epoch(), 5, 7,
            LauncherOutputScope::Unknown, false);
        for (key_expected, expected_steps) in [("disp-vibrancy", DISPLAY_VIBRANCY_STEPS.len()),
                ("disp-color-temp", color_pass::DISPLAY_TEMP_STEPS_K.len())] {
            assert!(rows.iter().any(|r| matches!(r, Row::Choice { key, wide_slider: Some(WideSlider { steps, enabled: true, .. }), .. }
                if key == key_expected && *steps == expected_steps)));
        }
    }
}

#[cfg(test)]
mod resolution_contract_tests {
    use super::*;
    #[test]
    fn w23_global_resolution_cap_is_saved_scope_not_live_buffer() {
        use crate::app::ResolutionPreset::*;
        assert_eq!(saved_game_resolution_cap_note(Default), t!("No global game resolution cap. Per-game settings take priority."));
        for preset in [Sd360,Sd450,Sd576,Hd,Wxga,HdPlus,FullHd,Qhd,Uhd] {
            assert_eq!(saved_game_resolution_cap_note(preset), t!("Saved external-display cap. Per-game overrides and internal-display permission take priority."));
        }
        assert_eq!(resolution_label(Default, true), t!("Default"));
        assert_eq!(resolution_label(Default, false), t!("Native"));
    }
    #[test]
    fn m27u_default_face_uses_only_verified_oriented_output_pixels() {
        use crate::app::{DisplayResolutionPrefs, ResolutionPreset};
        let create = |scope,witness| GameCapContext { scope,wake:19,readback_after:None,witness };
        let landscape = create(LauncherOutputScope::InternalOnly, Some(GameCapWitness::Internal {
            mode:(1080,1920,60090), rotation:"90", pixels:(1920,1080),
        }));
        let portrait = create(LauncherOutputScope::InternalOnly, Some(GameCapWitness::Internal {
            mode:(1080,1920,60090), rotation:"normal", pixels:(1080,1920),
        }));
        let external = create(LauncherOutputScope::External, Some(GameCapWitness::External {
            connector:"DP-1".into(),generation:8,mode:(1280,720,59940),route:Id::new("confirmed-route"),
            rotation:"normal",pixels:(1280,720),
        }));
        let lost = create(LauncherOutputScope::Unknown, None);
        for (context, pixels, recommends) in [
            (&landscape,Some((1920,1080)),1),(&portrait,Some((1080,1920)),0),
            (&external,Some((1280,720)),1),(&lost,None,0),(&landscape,Some((1920,1080)),1),
        ] {
            let prefs=DisplayResolutionPrefs { game_max:ResolutionPreset::Default,
                ..Default::default() };
            let Row::Choice { value,note,step,.. } =
                resolution_choice_with_context(prefs,true,None,Some(context.clone()))
                else { panic!("expected game cap choice"); };
            let menu=step.menu.expect("global preference remains accessible");
            let default=t!("Default");
            assert_eq!(value,default);
            assert_eq!(menu.selected,Some(0));
            assert_eq!(menu.entries[0].0,"game-cap:default");
            let saved=saved_game_resolution_cap_note(ResolutionPreset::Default);
            if let Some((w,h))=pixels {
                let display=format!("{}: {w} × {h}",t!("Display mode"));
                assert_eq!(note,format!("{display} · {saved}"));
                assert_eq!(menu.entries[0].1,format!("{default} ({display})"));
            } else {
                assert_eq!(note,saved);
                assert_eq!(menu.entries[0].1,default);
            }
            assert_eq!(menu.entries.iter().filter(|(_,v)|v.contains(t!("Recommended"))).count(),recommends);
            let explicit=DisplayResolutionPrefs { game_max:ResolutionPreset::Hd,..prefs };
            let Row::Choice { note,.. } =
                resolution_choice_with_context(explicit,true,None,Some(context.clone()))
                else { panic!("expected explicit cap"); };
            assert_eq!(note,saved_game_resolution_cap_note(ResolutionPreset::Hd));
        }
    }

    #[test]
    fn m35g_external_auto_unknown_is_not_confirmed_manual_off() {
        use dock_profile::{ModePhase, OutputMode};
        let mode = OutputMode { width: 1920, height: 1080, mhz: 60000 };
        let mut snap = dock_profile::ModeSnapshot { generation: 8, connector: "DP-1".into(),
            current: Some(mode), modes: vec![mode], automatic: true, ticket: None,
            phase: ModePhase::Idle, remaining_ms: 0, detail: String::new() };
        for automatic in [true, false] {
            snap.automatic = automatic;
            let [read_only, _, _] = display_resolution_rows(Default::default(), &snap, false);
            assert!(matches!(read_only, Row::Toggle { on, enabled: false, .. } if on == automatic));
            let mut replaced = snap.clone();
            replaced.current = None; // A's guardian mode cannot match B's new output scan
            let [unknown, resolution, _] = display_resolution_rows(Default::default(), &replaced, false);
            assert!(matches!(unknown, Row::Choice { key, value, at_start: true, at_end: true, step, .. }
                if key == "disp-auto-resolution" && value == t!("Unknown") && step.menu.is_none()));
            assert!(matches!(resolution, Row::Choice { value, step, .. }
                if value == t!("Unavailable") && step.menu.is_none()));
        }
    }

    #[test]
    fn m27u_display_mode_readout_rejects_retired_or_unadvertised_snapshot() {
        use dock_profile::{ModePhase,OutputMode};
        let current=OutputMode { width:1280,height:720,mhz:59940 };
        let valid=dock_profile::ModeSnapshot { generation:7,connector:"DP-1".into(),current:Some(current),
            modes:vec![current],automatic:true,ticket:None,phase:ModePhase::Reverted,remaining_ms:0,detail:String::new() };
        let mut unadvertised=valid.clone(); unadvertised.modes.clear();
        let mut stale=valid.clone(); stale.phase=ModePhase::Unavailable;
        let mut unknown=valid.clone(); unknown.generation=0;
        let mut internal=valid.clone(); internal.connector="DSI-1".into();
        for (snap,confirmed) in [(&valid,true),(&unadvertised,false),(&stale,false),
            (&unknown,false),(&internal,false),(&valid,true)] {
            let [auto,row,_]=display_resolution_rows(Default::default(),snap,true);
            if confirmed {
                assert!(matches!(auto, Row::Toggle { on: true, enabled: true, .. }));
            } else {
                // A locked False toggle is not an acceptable unknown value.
                assert!(matches!(auto, Row::Choice { key, value, at_start: true, at_end: true, step, .. }
                    if key == "disp-auto-resolution" && value == t!("Unknown") && step.menu.is_none()));
            }
            let Row::Choice { value,step,.. }=row else { panic!("expected mode row"); };
            assert_eq!(step.menu.is_some(),confirmed);
            if confirmed { assert!(value.contains("1280 × 720 @ 59.940 Hz")); }
            else { assert_eq!(value,t!("Unavailable")); }
        }
    }

    #[test]
    fn m27u_localized_output_note_fits_launcher_layout_scales() {
        use super::super::dropdowns::{settings_dropdown_layout,settings_dropdown_preferred_width};
        let ctx=egui::Context::default();
        let mut textures=crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opt| opt.max_passes=1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut measurements=Vec::new();
        let mut output=ctx.run_ui(egui::RawInput::default(), |ui| {
            for lang in i18n::Lang::ALL {
                let saved=i18n::tr_for_language(lang,"No global game resolution cap. Per-game settings take priority.");
                let display=i18n::tr_for_language(lang,"Display mode");
                let note=game_cap_face_note(saved,display,Some((1920,1080)));
                for scale in [1.0_f32,1.15,1.25,1.30,1.42,1.50] {
                    for width in [960.0_f32,1430.0] {
                        let field=settings_dropdown_layout(width,scale,
                            settings_dropdown_preferred_width("disp-max-game-resolution",0.0,scale));
                        let room=field.columns.label_right-field.columns.label_left;
                        let text=layout_wrapped(ui.painter(),&note,w::font(12.0*scale),
                            Color32::WHITE,room,3);
                        measurements.push((lang,width,scale,room,text.size().x,text.elided));
                    }
                }
            }
        });
        textures.finish(&mut output);
        assert_eq!(measurements.len(),i18n::Lang::ALL.len()*6*2);
        for (lang,width,scale,room,ink,elided) in measurements {
            assert!(room>0.0 && ink<=room+1.0 && !elided,
                "unreadable physical mode or saved cap: {lang:?} {width} {scale}");
        }
    }


    #[test]
    fn w40_game_cap_catalog_uses_verified_output_only_and_all_curated_values() {
        use crate::app::ResolutionPreset::*;
        let native=dock_profile::OutputMode{width:1920,height:1080,mhz:60000};
        let mut snap=dock_profile::ModeSnapshot{generation:1,connector:"DP-1".into(),current:Some(native),
            modes:vec![native],automatic:true,ticket:None,phase:dock_profile::ModePhase::Idle,remaining_ms:0,detail:String::new()};
        let choices=game_cap_choices(Some(&snap));
        assert_eq!(choices.len(),10);
        assert_eq!(choices[0].0,Default);
        assert!(choices[0].2.contains("1920 × 1080"));
        assert_eq!(choices[1].0,FullHd);
        assert!(choices[1].2.contains(t!("Recommended")));
        assert_eq!(choices.iter().map(|e|e.0).collect::<Vec<_>>(),RESOLUTION_PRESETS);
        snap.connector="DSI-1".into(); // no verified managed native output proof
        let choices=game_cap_choices(Some(&snap));
        assert_eq!(choices[0].2,t!("Default"));
        assert!(!choices.iter().any(|e|e.2.contains(t!("Recommended"))));
        assert!(choices.iter().any(|e|e.0==Sd360 && e.1=="game-cap:640x360"));
    }

    #[test]
    fn w52_game_cap_groups_only_supported_values_using_verified_output_pixels() {
        use crate::app::ResolutionPreset::*;
        for (pixels, primary) in [
            (None, vec![Default,FullHd,HdPlus,Hd,Sd576,Sd450,Sd360]),
            (Some((1920,1080)), vec![Default,FullHd,HdPlus,Hd,Sd576,Sd450,Sd360]),
            (Some((1280,720)), vec![Default,Hd,Sd576,Sd450,Sd360]),
            (Some((1280,800)), vec![Default,Wxga]),
            (Some((1080,1920)), vec![Default]),
            (Some((3840,2160)), vec![Default,Uhd,FullHd,HdPlus,Hd,Sd576,Sd450,Sd360,Qhd]),
        ] {
            let choices = game_cap_choices_for_pixels(pixels);
            assert_eq!(choices.len(), RESOLUTION_PRESETS.len());
            for preset in RESOLUTION_PRESETS {
                assert_eq!(choices.iter().filter(|(p,_,_)| *p==preset).count(),1);
            }
            assert_eq!(choices.iter().filter(|(_,key,_)| !key.starts_with("game-cap:extra:"))
                .map(|(p,_,_)| *p).collect::<Vec<_>>(), primary);
        }
    }

    #[test]
    fn launch_contract_keeps_default_absent_and_never_overrides_internal_panel() {
        use crate::app::ResolutionPreset::*;
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("display_max_resolution.json");
        let expected=[(Default,None),(FullHd,Some("1920x1080")),(HdPlus,Some("1600x900")),
            (Hd,Some("1280x720")),(Sd576,Some("1024x576")),(Sd450,Some("800x450")),
            (Sd360,Some("640x360")),(Wxga,Some("1280x800")),(Qhd,Some("2560x1440")),(Uhd,Some("3840x2160"))];
        assert_eq!(RESOLUTION_PRESETS,expected.map(|(preset,_)|preset));
        assert_eq!(crate::app::read_game_resolution_cap(&path).unwrap(),None);
        for (preset,value) in expected {
            assert_eq!(preset.wire(),value);
            if let Some(wire)=value {assert_eq!(crate::app::ResolutionPreset::from_wire(wire),Some(preset));}
            save_game_resolution_cap(&path,preset).unwrap();
            let doc:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(doc,serde_json::json!({"resolution_override":value,"apply_resolution_to_internal":false}));
            assert_eq!(crate::app::read_game_resolution_cap(&path).unwrap(),Some((preset,false)));
        }
        // Restoring Default does not preserve a stale finite backing value.
        save_game_resolution_cap(&path,Default).unwrap();
        assert_eq!(crate::app::read_game_resolution_cap(&path).unwrap(),Some((Default,false)));
    }
}

#[cfg(test)]
pub(super) fn load_display_color_from_path(path: &std::path::Path) -> DisplayColorPersist {
    read_display_color_from_path(path).unwrap_or_default()
}

fn read_display_color_from_path(path: &std::path::Path) -> std::io::Result<DisplayColorPersist> {
    use std::io::{Error, ErrorKind, Read};
    const LIMIT: u64 = 64 * 1024;
    let meta = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(DisplayColorPersist::default()),
        result => result?,
    };
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "invalid display color preference file"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "display color preference exceeds limit"));
    }
    let mut observed: DisplayColorPersist = serde_json::from_slice(&bytes).map_err(|e| Error::new(ErrorKind::InvalidData, e))?;
    observed.color_settings = observed.color_settings.sanitized();
    observed.night_mode.color_temp_kelvin = observed.night_mode.clamped_kelvin();
    Ok(observed)
}

pub(super) fn save_display_color_to_path(
    path: &std::path::Path,
    data: &DisplayColorPersist,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let clean = DisplayColorPersist {
        color_settings: data.color_settings.sanitized(),
        night_mode: display_ergonomics::NightModeConfig {
            color_temp_kelvin: display_ergonomics::clamp_color_temp_kelvin(
                data.night_mode.color_temp_kelvin,
            ),
            ..data.night_mode
        },
    };
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    display_ergonomics::save_json_atomic_private(path, &json)
}

fn read_accessibility_from_path(path: &std::path::Path) -> std::io::Result<accessibility::AccessibilityConfig> {
    accessibility::AccessibilityConfig::from_json(&std::fs::read_to_string(path)?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

// Compatibility snapshot for existing layout. Its fallback is not evidence that
// native Accessibility appearance preferences were read successfully.
pub(super) fn load_accessibility_from_disk() -> accessibility::AccessibilityConfig {
    display_ergonomics::with_accessibility_root(|root, qa| {
        let path = root.join(ACCESSIBILITY_FILENAME);
        if qa {
            display_ergonomics::read_accessibility_preferences_at(&path, true, true)
        } else {
            read_accessibility_from_path(&path)
        }
    }).unwrap_or_default()
}

fn save_accessibility_to_path(
    path: &std::path::Path, cfg: &accessibility::AccessibilityConfig,
) -> std::io::Result<()> {
    save_settings_json(path, cfg.to_json_pretty())
}

pub(super) fn save_accessibility_to_disk(cfg: &accessibility::AccessibilityConfig) -> std::io::Result<()> {
    display_ergonomics::with_accessibility_root(|root, qa| {
        let path = root.join(ACCESSIBILITY_FILENAME);
        if qa {
            display_ergonomics::save_qa_accessibility_preferences(&path, cfg)
        } else {
            save_accessibility_to_path(&path, cfg)
        }
    })
}

#[cfg(test)]
mod w09_st04_scale_tests {
    use super::*;

    fn sc_scale_01_seed_preview(
        ctx: &egui::Context, section: usize, owner: ScaleFocusOwner, edit: ScaleEdit,
    ) -> SettingsScalePreview {
        let draft = SettingsScalePreview { section, frame: ctx.cumulative_frame_nr(), visit: 7, owner, edit, deadline: None };
        let id = scale_preview_id(ctx);
        ctx.data_mut(|data| data.insert_temp(id, draft));
        draft
    }

    #[test]
    fn m47f_scale_adjacent_paint_uses_the_refreshed_draft_until_visit_changes() {
        let manual = ViewScalePreference::Manual(1.42);
        let auto = manual.request_auto(true).unwrap();
        for (section, owner, edit) in [
            (DISPLAY, ScaleFocusOwner::Text, ScaleEdit::Text { expected: 100, next: 150 }),
            (ACCESSIBILITY, ScaleFocusOwner::Text, ScaleEdit::Text { expected: 100, next: 150 }),
            (DISPLAY, ScaleFocusOwner::ManualView, ScaleEdit::View { expected: auto, next: manual }),
        ] {
            for dpr in [1.0, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut start = 0;
                for age in 0..4 {
                    let mut input = egui::RawInput::default();
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                        .native_pixels_per_point = Some(dpr);
                    let mut out = ctx.run_ui(input, |ui| {
                        let ctx = ui.ctx();
                        assert!((ctx.pixels_per_point() - dpr).abs() < 0.001);
                        if age == 0 {
                            start = sc_scale_01_seed_preview(ctx, section, owner, edit).frame;
                            return;
                        }
                        assert_eq!(ctx.cumulative_frame_nr(), start + age);
                        if age == 3 {
                            assert!(refresh_scale_preview(ctx, section, 8, true).is_none());
                            assert!(scale_preview(ctx, section).is_none());
                            return;
                        }
                        let draft = refresh_scale_preview(ctx, section, 7, true).unwrap();
                        assert_eq!(draft.edit, edit);
                        assert_eq!(draft.owner, owner);
                        // Settings' post-paint check compares the exact published draft.
                        assert_eq!(scale_preview(ctx, section), Some(draft));
                        assert_eq!(draft.frame, ctx.cumulative_frame_nr());
                    });
                    textures.finish(&mut out);
                }
            }
        }
    }

    #[test]
    fn m49u_auto_manual_cancel_repaints_saved_view_without_changing_text() {
        use crate::bigpicture::picture_scale;
        use crate::bigpicture::steam_ui::settings_paint as paint;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let label = "Display";
        for (ppi, expected_auto) in [(None, 1.0), (Some(180.0), 1.0 + 0.38 * (55.0 / 90.0))] {
            for saved_text in [100, 150] {
                let ctx = egui::Context::default();
                ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
                let mut textures = crate::test_textures::FrameTextures::default();
                let saved = ViewScalePreference::Manual(1.37).request_auto(true).unwrap();
                let scope = w52_display_anchor_scope(7);
                paint::publish_native_text_scale(&ctx, saved_text);

                let mut manual_review = None;
                let mut text_review = None;
                for (pass, wanted_view, wanted_text) in [
                    (0, expected_auto, saved_text),
                    (1, 1.0, saved_text),
                    (2, 1.5, saved_text),
                    (3, expected_auto, saved_text),
                    (4, expected_auto, 250 - saved_text),
                    (5, expected_auto, saved_text),
                ] {
                    let mut out = ctx.run_ui(egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    }, |ui| {
                        let ctx = ui.ctx();
                        let section = if pass >= 4 { ACCESSIBILITY } else { DISPLAY };
                        if (1..=2).contains(&pass) {
                            let owner = if pass == 1 { ScaleFocusOwner::Auto } else { ScaleFocusOwner::ManualView };
                            let next = if pass == 1 { 1.0 } else { 1.5 };
                            let prior = scale_preview(ctx, DISPLAY);
                            let existing = display_scale_anchor(ctx);
                            let review = sc_scale_01_seed_preview(ctx, DISPLAY, owner,
                                ScaleEdit::View { expected: saved, next: ViewScalePreference::Manual(next) });
                            let scroll = if pass == 1 { (77.0, 81.0) } else { (333.0, 352.0) };
                            let anchor = DisplayScaleAnchor::advance(prior, existing, Some(scope), scroll, review).unwrap();
                            let anchor_id = display_scale_anchor_id(ctx);
                            ctx.data_mut(|d| d.insert_temp(anchor_id, anchor));
                            manual_review = Some(review);
                        }
                        if pass == 3 {
                            let shown = manual_review.unwrap();
                            assert!(take_cancelled_scale_preview(ctx, DISPLAY, 8, shown, Some(scope), Some(saved)).is_none());
                            let (_, anchor) = take_cancelled_scale_preview(ctx, DISPLAY, 7, shown, Some(scope), Some(saved)).unwrap();
                            let anchor = anchor.unwrap();
                            assert_eq!(anchor.first_owner, ScaleFocusOwner::Auto);
                            assert_eq!(anchor.scroll, (77.0, 81.0));
                            assert!(take_cancelled_scale_preview(ctx, DISPLAY, 7, shown, Some(scope), Some(saved)).is_none());
                        }
                        if pass == 4 {
                            text_review = Some(SettingsScalePreview { section, frame: ctx.cumulative_frame_nr(), visit: 8,
                                owner: ScaleFocusOwner::Text,
                                edit: ScaleEdit::Text { expected: saved_text, next: 250 - saved_text }, deadline: None });
                            let id = scale_preview_id(ctx);
                            ctx.data_mut(|d| d.insert_temp(id, text_review.unwrap()));
                        }
                        if pass == 5 {
                            let (_, anchor) = take_cancelled_scale_preview(ctx, section, 8, text_review.unwrap(), None, Some(saved)).unwrap();
                            assert!(anchor.is_none(), "a text draft must not acquire a view-scale anchor");
                        }
                        let visit = if section == ACCESSIBILITY { 8 } else { 7 };
                        let draft = refresh_scale_preview(ctx, section, visit, true)
                            .filter(|p| p.matches_saved(saved_text, Some(saved)));
                        let view = draft.and_then(SettingsScalePreview::view).map_or(saved, |(_, next)| next);
                        let prospective_text = current_accessibility_text_value(draft, visit, saved_text);
                        paint::publish_settings_text_preview(ctx, (prospective_text != saved_text).then_some(prospective_text));
                        let scale = picture_scale(screen, 1.0, 1.0, if view.is_auto() { ppi } else { None },
                            view.effective_multiplier(), true);
                        record_settings_page_scale(ctx, Some((scale, Some(scale))));
                        assert!((rendered_settings_scale(ctx).unwrap() - wanted_view).abs() < 0.001);
                        assert_eq!(paint::native_text_scale_pct(ctx), saved_text);
                        assert_eq!(paint::settings_text_scale_pct(ctx), wanted_text);
                        assert_eq!(saved.manual_restore_value().to_bits(), 1.37_f32.to_bits());
                        let bounds = Rect::from_min_size(pos2(12.0, 20.0), vec2(340.0, 80.0));
                        let painter = ui.painter().with_clip_rect(bounds);
                        let galley = paint::launcher_category_galley(&painter, label,
                            egui::FontId::proportional(16.0), egui::Color32::WHITE, bounds.width(), scale);
                        painter.galley(bounds.min, galley, egui::Color32::WHITE);
                        paint::publish_settings_scale_readback(ctx, Some((paint::settings_text_scale_pct(ctx), scale, scale, draft.is_some())));
                        let sample = paint::settings_scale_readback(ctx).unwrap();
                        assert_eq!(sample.0, wanted_text);
                        assert_eq!(sample.3, matches!(pass, 1 | 2 | 4));
                    });
                    textures.finish(&mut out);
                    let fonts: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == label =>
                            Some(text.galley.job.sections[0].format.font_id.size),
                        _ => None,
                    }).collect();
                    assert_eq!(fonts.len(), 1);
                    let wanted_font = 16.0 * wanted_view * (f32::from(wanted_text) / 100.0);
                    assert!((fonts[0] - wanted_font).abs() < 0.01, "frame {pass}: {fonts:?}");
                }
            }
        }
    }

    #[test]
    fn m54j_manual_to_auto_cancel_under_logical_resize_keeps_saved_value_and_text() {
        use crate::bigpicture::{picture_scale, steam_ui::settings_paint as paint};

        let manual = ViewScalePreference::Manual(1.37);
        let auto = manual.request_auto(true).unwrap();
        let full_hd = vec2(1920.0, 1080.0);
        let temporary = vec2(1280.0, 720.0);
        let label = "Display";
        let text_pct = 150;
        let ctx = egui::Context::default();
        ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
        paint::publish_native_text_scale(&ctx, text_pct);

        let mut shown = None;
        let mut saved = manual;
        // Distinct logical sizes and native DPR, without setting real display state.
        // An Auto candidate never writes the 137% baseline. After cancelling and
        // re-entering, the new visit must not accept the old review callback.
        for (step, size, dpr, layout, draft_visible) in [
            (0, full_hd, 1.0, 1.37, false),
            (1, full_hd, 1.0, 1.0, true),
            (2, temporary, 1.25, 0.92, true),
            (3, temporary, 1.25, 0.92 * 1.37, false),
            (4, full_hd, 1.0, 1.0, true),
            (5, temporary, 1.25, 0.92, false),
            (6, full_hd, 1.0, 1.0, false),
        ] {
            let mut raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), size)),
                ..Default::default() };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                let ctx = ui.ctx();
                let visit = if step < 4 { 7 } else { 8 };
                let bounds = ctx.content_rect();
                assert_eq!(bounds.size(), size);
                assert_eq!(ctx.pixels_per_point(), dpr);
                let scope = DisplayScaleAnchorScope {
                    bounds, pixels_per_point: ctx.pixels_per_point(), ..w52_display_anchor_scope(visit)
                };
                assert!(rendered_settings_scale(ctx).is_none(), "previous layout is not live");

                if matches!(step, 1 | 4) {
                    let old = shown;
                    let next = SettingsScalePreview {
                        section: DISPLAY, frame: ctx.cumulative_frame_nr(), visit, owner: ScaleFocusOwner::Auto,
                        edit: ScaleEdit::View { expected: saved, next: saved.request_auto(true).unwrap() },
                        deadline: None,
                    };
                    let anchor = DisplayScaleAnchor::advance(None, None, Some(scope), (47.0, 51.0), next).unwrap();
                    let preview_id = scale_preview_id(ctx);
                    let anchor_id = display_scale_anchor_id(ctx);
                    ctx.data_mut(|d| { d.insert_temp(preview_id, next); d.insert_temp(anchor_id, anchor); });
                    if let Some(old) = old {
                        assert!(take_cancelled_scale_preview(ctx, DISPLAY, visit, old, Some(scope), Some(saved)).is_none());
                    }
                    shown = Some(next);
                } else if step == 3 {
                    let (_, anchor) = take_cancelled_scale_preview(ctx, DISPLAY, visit, shown.unwrap(),
                        Some(scope), Some(saved)).expect("Cancel may consume the current review");
                    assert!(anchor.is_none(), "old scroll cannot be restored at temporary geometry");
                } else if step == 5 {
                    // Exercise the same one-use review consumer as Save,
                    // without calling the host's persistence or output APIs.
                    let (_, accepted) = take_scale_preview(ctx, DISPLAY, visit, shown.unwrap()).unwrap().view().unwrap();
                    saved = accepted;
                }

                let preview = refresh_scale_preview(ctx, DISPLAY, visit, true)
                    .filter(|p| p.matches_saved(text_pct, Some(saved)));
                assert_eq!(preview.is_some(), draft_visible);
                let visible = preview.and_then(SettingsScalePreview::view).map_or(saved, |(_, next)| next);
                assert_eq!(saved, if step < 5 { manual } else { auto });
                assert_eq!(visible.manual_restore_value().to_bits(), 1.37_f32.to_bits());
                if visible.is_auto() {
                    assert_eq!(visible.request_auto(false), Some(manual));
                }
                let page = picture_scale(bounds, ctx.pixels_per_point(), 1.0, None, visible.effective_multiplier(), true);
                record_settings_page_scale(ctx, Some((page, Some(page * dpr))));
                assert!((rendered_settings_scale(ctx).unwrap() - layout * dpr).abs() < 0.001);
                assert_eq!(paint::native_text_scale_pct(ctx), text_pct);
                assert_eq!(paint::settings_text_scale_pct(ctx), text_pct);
                let painter = ui.painter().with_clip_rect(bounds);
                let galley = paint::launcher_category_galley(&painter, label,
                    egui::FontId::proportional(16.0), egui::Color32::WHITE, 340.0, page);
                assert!(!galley.elided);
                painter.galley(bounds.min + vec2(12.0, 20.0), galley, egui::Color32::WHITE);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mut inks = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label =>
                    Some(text.galley.job.sections[0].format.font_id.size),
                _ => None,
            });
            assert!((inks.next().unwrap() - 16.0 * layout * 1.5).abs() < 0.01, "frame {step}");
            assert!(inks.next().is_none());
        }
    }

    #[test]
    fn sc_scale_01_save_and_cancel_consume_the_initiating_row_once() {
        let ctx = egui::Context::default();
        let manual = ViewScalePreference::Manual(1.25);
        let auto = manual.request_auto(true).expect("enable Auto");
        let restored = auto.request_auto(false).expect("restore manual");
        assert_eq!(restored, manual);
        for (section, owner, key, edit) in [
            (DISPLAY, ScaleFocusOwner::Auto, "disp-auto-ui-scale", ScaleEdit::View { expected: manual, next: auto }),
            (DISPLAY, ScaleFocusOwner::Auto, "disp-auto-ui-scale", ScaleEdit::View { expected: auto, next: restored }),
            (DISPLAY, ScaleFocusOwner::ManualView, "gen-scale", ScaleEdit::View { expected: auto, next: restored }),
            (INTERFACE, ScaleFocusOwner::ManualView, "gen-scale", ScaleEdit::View { expected: auto, next: restored }),
            (DISPLAY, ScaleFocusOwner::Text, "disp-acc-text-scale", ScaleEdit::Text { expected: 125, next: 130 }),
            (ACCESSIBILITY, ScaleFocusOwner::ManualView, "gen-scale", ScaleEdit::View { expected: auto, next: restored }),
            (ACCESSIBILITY, ScaleFocusOwner::Text, "disp-acc-text-scale", ScaleEdit::Text { expected: 125, next: 130 }),
        ] {
            // Save and Cancel share the same scoped draft consumption.
            let draft = sc_scale_01_seed_preview(&ctx, section, owner, edit);
            assert_eq!(refresh_scale_preview(&ctx, section, 7, true), Some(draft));
            assert!(take_scale_preview(&ctx, section, 8, draft).is_none());
            let other_owner = if owner == ScaleFocusOwner::Auto {
                ScaleFocusOwner::ManualView
            } else {
                ScaleFocusOwner::Auto
            };
            let other = SettingsScalePreview { owner: other_owner, ..draft };
            assert!(take_scale_preview(&ctx, section, 7, other).is_none());
            let closed = take_scale_preview(&ctx, section, 7, draft).expect("one current draft");
            assert_eq!(closed.edit, edit);
            assert_eq!(closed.owner.row(closed.section), Id::unique(("bp-set-row", section, key)));
            assert!(take_scale_preview(&ctx, section, 7, draft).is_none());
            assert!(take_retired_display_scale_focus(&ctx).is_none());
        }
    }

    #[test]
    fn w51_adjacent_settings_visit_drops_preview_before_layout_and_cancel() {
        let manual = ViewScalePreference::Manual(1.25);
        let auto = manual.request_auto(true).unwrap();
        for (section, owner, edit) in [
            (DISPLAY, ScaleFocusOwner::Auto, ScaleEdit::View { expected: manual, next: auto }),
            (INTERFACE, ScaleFocusOwner::ManualView, ScaleEdit::View { expected: auto, next: manual }),
            (ACCESSIBILITY, ScaleFocusOwner::ManualView, ScaleEdit::View { expected: auto, next: manual }),
            (ACCESSIBILITY, ScaleFocusOwner::Text, ScaleEdit::Text { expected: 125, next: 130 }),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let draft = sc_scale_01_seed_preview(&ctx, section, owner, edit);
            let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
            textures.finish(&mut output);
            // Frame continuity alone cannot prove this is the original visit.
            assert_eq!(scale_preview(&ctx, section), Some(draft));
            assert!(refresh_scale_preview(&ctx, section, 8, true).is_none());
            assert!(scale_preview(&ctx, section).is_none());
            assert!(take_retired_display_scale_focus(&ctx).is_none());
            assert!(take_scale_preview(&ctx, section, 7, draft).is_none());
            assert!(refresh_scale_preview(&ctx, section, 7, true).is_none());
        }
    }

    #[test]
    fn w47_display_view_back_and_expiry_restore_only_the_same_initiator() {
        let ctx = egui::Context::default();
        let manual = ViewScalePreference::Manual(1.25);
        let auto = manual.request_auto(true).expect("enable Auto");
        let unrelated = Some(Id::unique(("bp-set-row", DISPLAY, "disp-night-mode")));
        let rail = Some(nav_id(DISPLAY));
        let save = Some(Id::unique(("bp-set-row", DISPLAY, "disp-scale-save")));
        for (owner, next) in [(ScaleFocusOwner::Auto, auto), (ScaleFocusOwner::ManualView, ViewScalePreference::Manual(1.50))] {
            let edit = ScaleEdit::View { expected: manual, next };
            let draft = sc_scale_01_seed_preview(&ctx, DISPLAY, owner, edit);
            assert_eq!(scale_preview(&ctx, DISPLAY), Some(draft));
            assert!(refresh_scale_preview(&ctx, DISPLAY, 7, false).is_none());
            let back = take_retired_display_scale_focus(&ctx).expect("same-section rail handoff");
            let frame = ctx.cumulative_frame_nr();
            assert_eq!(back.target(7, frame, rail, true), Some(owner));
            assert_eq!(back.target(7, frame, rail, false), None);
            assert_eq!(back.target(8, frame, rail, true), None); // new visit
            assert_eq!(back.target(7, frame+1, rail, true), None); // stale handoff
            assert!(take_retired_display_scale_focus(&ctx).is_none());

            let draft = sc_scale_01_seed_preview(&ctx, DISPLAY, owner, edit);
            let expired = SettingsScalePreview { deadline: Some(Instant::now()), ..draft };
            let draft_id = scale_preview_id(&ctx);
            ctx.data_mut(|data| data.insert_temp(draft_id, expired));
            assert!(scale_preview(&ctx, DISPLAY).is_none());
            assert!(take_scale_preview(&ctx, DISPLAY, 7, expired).is_none());
            assert!(refresh_scale_preview(&ctx, DISPLAY, 7, true).is_none());
            let timed_out = take_retired_display_scale_focus(&ctx).expect("timeout in body");
            assert_eq!(timed_out.target(7, frame, Some(owner.row(DISPLAY)), false), Some(owner));
            assert_eq!(timed_out.target(7, frame, save, false), Some(owner));
            assert_eq!(timed_out.target(7, frame, unrelated, false), None);
            assert_eq!(timed_out.target(7, frame, rail, true), None);
            assert!(take_retired_display_scale_focus(&ctx).is_none());

            sc_scale_01_seed_preview(&ctx, DISPLAY, owner, edit);
            assert!(refresh_scale_preview(&ctx, INTERFACE, 7, false).is_none());
            assert!(take_retired_display_scale_focus(&ctx).is_none());
        }
        let edit = ScaleEdit::Text { expected: 125, next: 130 };
        sc_scale_01_seed_preview(&ctx, DISPLAY, ScaleFocusOwner::Text, edit);
        assert!(refresh_scale_preview(&ctx, DISPLAY, 7, false).is_none());
        assert!(take_retired_display_scale_focus(&ctx).is_none());
    }

    #[test]
    fn w52_display_first_left_preserves_auto_to_manual_draft_before_column_routing() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opts| opts.max_passes = 1.try_into().unwrap());
        let mut bp = BigPicture::default();
        bp.settings.section = DISPLAY;
        bp.page_focus_epoch = 7;
        let slider = ScaleFocusOwner::ManualView.row(DISPLAY);
        let rail = nav_id(DISPLAY);
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        let manual = auto.request_auto(false).unwrap();
        bp.focus.current = Some(slider);
        bp.settings.last_focus = Some(slider);
        bp.settings.choice_ids.insert(slider);
        bp.settings.choice_can_step_left.insert(slider);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        for dir in [None, Some(Dir::Left)] {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, dir, false);
                if dir.is_none() {
                    for (id, x, w) in [(rail, 0.0, 384.0), (slider, 438.0, 1428.0)] {
                        let rect = egui::Rect::from_min_size(egui::pos2(x, 854.0), egui::vec2(w, 132.0));
                        let _ = bp.focus.item(ui, id, rect, screen, Place::Page);
                    }
                    sc_scale_01_seed_preview(&ctx, DISPLAY, ScaleFocusOwner::Auto,
                        ScaleEdit::View { expected: auto, next: manual });
                    return;
                }
                assert_eq!(bp.focus.current, Some(rail), "tentative geometry precedes column routing");
                let draft = refresh_scale_preview(&ctx, DISPLAY, 7, scale_preview_in_body(&bp))
                    .expect("Left must not restore Auto and hide the manual slider");
                assert_eq!(draft.view(), Some((auto, ViewScalePreference::Manual(1.0))));
                assert_eq!(manual.request_manual(0.85), Some(ViewScalePreference::Manual(0.85)));
                bp.settings.choice_can_step_left.remove(&slider);
                assert!(!scale_preview_in_body(&bp), "at 85% Left belongs to the rail");
                bp.settings.choice_can_step_left.insert(slider);
                focus_current_section_rail(&mut bp);
                assert!(!scale_preview_in_body(&bp), "explicit Back overrides the direction source");
                assert!(refresh_scale_preview(&ctx, DISPLAY, 7, scale_preview_in_body(&bp)).is_none());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_expiry_consumes_old_slider_step_and_recovers_disappearing_review_focus() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.settings.section = DISPLAY;
        bp.page_focus_epoch = 7;
        let manual = ScaleFocusOwner::ManualView;
        let slider = manual.row(DISPLAY);
        let edit = ScaleEdit::View {
            expected: ViewScalePreference::Manual(1.0), next: ViewScalePreference::Manual(1.25),
        };
        let expire = || {
            let draft = sc_scale_01_seed_preview(&ctx, DISPLAY, manual, edit);
            let id = scale_preview_id(&ctx);
            ctx.data_mut(|d| d.insert_temp(id, SettingsScalePreview { deadline: Some(Instant::now()), ..draft }));
            assert!(refresh_scale_preview(&ctx, DISPLAY, 7, true).is_none());
            take_retired_display_scale_focus(&ctx).unwrap()
        };
        for (dir, delta) in [(Dir::Left, -1), (Dir::Right, 1)] {
            bp.focus.current = Some(slider);
            bp.focus.last_dir = Some(dir);
            bp.settings.pending_step = Some((slider, delta));
            apply_retired_scale_focus(&mut bp, &ctx, expire());
            assert_eq!(bp.focus.current, Some(slider));
            assert_eq!(bp.settings.pending_step, None);
            assert!(scale_preview(&ctx, DISPLAY).is_none());
        }
        bp.focus.last_dir = None;
        for key in ["disp-scale-save", "disp-scale-cancel"] {
            bp.focus.current = Some(Id::unique(("bp-set-row", DISPLAY, key)));
            bp.focus.by_pointer = true;
            bp.settings.last_row_index = Some(8);
            apply_retired_scale_focus(&mut bp, &ctx, expire());
            assert_eq!(bp.focus.current, Some(slider));
            assert_eq!(bp.settings.last_focus, Some(slider));
            assert!(!bp.focus.by_pointer);
            assert_eq!(bp.settings.last_row_index, None);
        }
        let unrelated = ScaleFocusOwner::Text.row(DISPLAY);
        bp.focus.current = Some(unrelated);
        bp.focus.last_dir = Some(Dir::Right);
        bp.settings.pending_step = Some((unrelated, 1));
        apply_retired_scale_focus(&mut bp, &ctx, expire());
        assert_eq!(bp.focus.current, Some(unrelated));
        assert_eq!(bp.settings.pending_step, Some((unrelated, 1)));
    }

    #[test]
    fn w52_display_step_cannot_reopen_a_retired_or_replaced_preview() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.settings.section = DISPLAY;
        bp.page_focus_epoch = 7;
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        let edit = ScaleEdit::View { expected: auto, next: ViewScalePreference::Manual(1.25) };
        let plain = ScaleRowPaint::capture(&bp, &ctx);
        assert!(plain.current(&bp, &ctx));
        let draft = sc_scale_01_seed_preview(&ctx, DISPLAY, ScaleFocusOwner::ManualView, edit);
        let held = ScaleRowPaint::capture(&bp, &ctx);
        assert!(!plain.current(&bp, &ctx));
        assert!(held.current(&bp, &ctx));
        bp.page_focus_epoch += 1;
        assert!(!held.current(&bp, &ctx));
        bp.page_focus_epoch -= 1;
        bp.settings.section = INTERFACE;
        assert!(!held.current(&bp, &ctx));
        bp.settings.section = DISPLAY;
        assert_eq!(take_scale_preview(&ctx, DISPLAY, 7, draft), Some(draft));
        assert!(!held.current(&bp, &ctx));
        let id = scale_preview_id(&ctx);
        let expired = SettingsScalePreview { deadline: Some(Instant::now()), ..draft };
        ctx.data_mut(|d| d.insert_temp(id, expired));
        assert!(!ScaleRowPaint { preview: Some(expired), ..held }.current(&bp, &ctx));
        assert!(!ScaleRowPaint::capture(&bp, &ctx).current(&bp, &ctx));
        assert!(refresh_scale_preview(&ctx, DISPLAY, 7, true).is_none());
        assert!(ScaleRowPaint::capture(&bp, &ctx).current(&bp, &ctx));
    }

    #[test]
    fn m34p_display_magnifier_file_readback_distinguishes_missing_and_bad_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(ACCESSIBILITY_FILENAME);
        assert!(read_magnifier_preferences_at(&path, false).unwrap().is_none());
        assert!(!path.exists(), "observing a first-run default must not create a file");
        std::fs::write(&path, "{broken").unwrap();
        let error = read_magnifier_preferences_at(&path, false).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
        let mut expected = accessibility::AccessibilityConfig::default();
        expected.set_magnifier_zoom_pct(300);
        expected.set_ui_text_scale_pct(150);
        expected.ui_view_scale = Some(ViewScalePreference::Auto { restore: 1.25 });
        std::fs::write(&path, expected.to_json_pretty().unwrap()).unwrap();
        assert_eq!(read_magnifier_preferences_at(&path, false).unwrap(), Some(expected));
    }

    #[test]
    fn m34p_display_magnifier_owns_readback_before_paint_and_retires_old_replies() {
        use std::io::ErrorKind;
        let scope = w52_display_anchor_scope(7);
        let now = Instant::now();
        let mut live = accessibility::AccessibilityConfig::default();
        live.ui_view_scale = Some(ViewScalePreference::Manual(1.25));
        live.set_ui_text_scale_pct(150);
        let before = live.clone();
        let mut readback = LensReadback::default();
        let first = LensReadReply::default();
        let (paint, retry) = readback.advance(Some(scope), 1, now, &mut live, false,
            || Ok(first.clone()));
        assert_eq!((paint, retry), (LensReadout::Checking, None));
        assert_eq!(live, before);
        assert!(!readback.confirmed(scope, 1, &live));
        first.set(Err(ErrorKind::InvalidData)).unwrap();
        let (paint, retry) = readback.advance(Some(scope), 2, now, &mut live, false,
            || panic!("invalid JSON must not busy-loop"));
        assert_eq!((paint, retry), (LensReadout::Unavailable, Some(LENS_READ_RETRY)));
        assert_eq!(live, before);
        let Row::Choice {key, value, slider_fraction, wide_slider: Some(wide), at_start, at_end, ..}
            = unconfirmed_magnifier_row(paint) else { panic!("unknown lens is a passive rail"); };
        assert_eq!(key, MAGNIFIER_SCALE);
        assert_eq!(value, t!("Unknown"));
        assert_eq!(slider_fraction, None);
        assert!(!wide.enabled && at_start && at_end);
        assert!(paint.reason().is_some());
        assert!(!readback.confirmed(scope, 2, &live));

        let earlier = LensReadReply::default();
        let retry_time = now + LENS_READ_RETRY;
        assert_eq!(readback.advance(Some(scope), 3, retry_time, &mut live, false,
            || Ok(earlier.clone())).0, LensReadout::Unavailable);
        assert_eq!(readback.advance(None, 4, retry_time, &mut live, false,
            || panic!("no read or write without the row's live foreground scope")).0, LensReadout::Unavailable);
        let mut stale = accessibility::AccessibilityConfig::default();
        assert!(stale.set_magnifier_zoom_pct(300));
        earlier.set(Ok(Some(stale.clone()))).unwrap();
        let fresh = LensReadReply::default();
        assert_eq!(readback.advance(Some(scope), 5, retry_time, &mut live, false,
            || Ok(fresh.clone())).0, LensReadout::Checking);
        assert_eq!(live, before, "focus loss invalidates even a completion for the same geometry");
        fresh.set(Err(ErrorKind::PermissionDenied)).unwrap();
        assert_eq!(readback.advance(Some(scope), 6, retry_time, &mut live, false,
            || panic!("permission failure backoff")).0, LensReadout::Unavailable);
        assert_eq!(live, before);

        let ready = LensReadReply::default();
        let next = retry_time + LENS_READ_RETRY;
        readback.advance(Some(scope), 7, next, &mut live, false, || Ok(ready.clone()));
        assert!(stale.set_magnifier_zoom_pct(200));
        ready.set(Ok(Some(stale.clone()))).unwrap();
        let paint = readback.advance(Some(scope), 8, next, &mut live, false,
            || panic!("no new read after current success")).0;
        assert_eq!(paint, LensReadout::Stored);
        assert!(readback.confirmed(scope, 8, &live));
        let Row::Choice { value, slider_fraction, wide_slider: Some(wide), .. }
            = magnifier_scale_row(&live, scope.visit, true, Some(scope), scope.wake)
            else { panic!("confirmed lens retains its normal control"); };
        assert_eq!((value.as_str(), slider_fraction, wide.enabled), ("200%", Some(0.5), true));
        assert_eq!(live.ui_view_scale, before.ui_view_scale);
        assert_eq!(live.ui_text_scale_pct, before.ui_text_scale_pct);
        assert!(!readback.confirmed(scope, 9, &live), "a stale action has no current paint");

        let missing = LensReadReply::default();
        let new = DisplayScaleAnchorScope { visit: scope.visit + 1, ..scope };
        assert_eq!(readback.advance(Some(new), 10, next, &mut live, false,
            || Ok(missing.clone())).0, LensReadout::Checking);
        missing.set(Ok(None)).unwrap();
        assert_eq!(readback.advance(Some(new), 11, next, &mut live, false,
            || panic!("verified absent file uses documented default")).0, LensReadout::Missing);
        assert_eq!(magnifier_pct(&live), 150);
        assert!(readback.confirmed(new, 11, &live));
        assert!(!readback.confirmed(scope, 11, &live));
        assert_eq!(live.ui_view_scale, before.ui_view_scale);
        assert_eq!(live.ui_text_scale_pct, before.ui_text_scale_pct);
    }

    #[test]
    fn m29ye_magnifier_slider_does_not_block_paint_and_routes_only_current_receipt() {
        use crate::bigpicture::focus::{Focus, Place};
        use std::sync::mpsc::{channel, sync_channel};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accessibility.json");
        let wait = Duration::from_secs(5);
        let scope = w52_display_anchor_scope(7);
        let mut live = accessibility::AccessibilityConfig::default();
        live.ui_view_scale = Some(ViewScalePreference::Manual(1.25));
        live.set_ui_text_scale_pct(140);
        std::fs::write(&path, live.to_json_pretty().unwrap()).unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut focus = Focus::default();
        let lens = Id::unique(MAGNIFIER_SCALE);
        let other = Id::unique("next-real-display-row");
        for (shown,next) in [(150,200),(200,300)] {
            let (entered, entered_rx) = channel();
            let (release, latch) = sync_channel(1);
            let (done, done_rx) = channel();
            let file = path.clone();
            let job = LensWrite::start(scope,9,&live,shown,next,move || { let _ = done.send(()); },
                move |from,to,cancel| {
                    entered.send(()).unwrap();
                    latch.recv_timeout(wait).map_err(|_| std::io::ErrorKind::TimedOut)?;
                    display_ergonomics::test_magnifier_write_at(&file,from,to,cancel)
                }).unwrap();
            entered_rx.recv_timeout(wait).expect("worker reached storage; latch still closed");
            focus.current = Some(lens);
            for direction in [None, Some(crate::bigpicture::focus::Dir::Down)] {
                let mut output = ctx.run_ui(egui::RawInput { focused:true, screen_rect:Some(scope.bounds), ..Default::default() }, |ui| {
                    assert!(job.poll(Some(scope),9,&mut live).is_none(), "paint did not wait for the store");
                    assert_eq!(magnifier_pct(&live),shown);
                    focus.begin_drawer(ui,direction,false,|_| false,false);
                    for (id,y) in [(lens,30.0),(other,100.0)] {
                        focus.item(ui,id,Rect::from_min_size(pos2(20.0,y),vec2(220.0,48.0)),scope.bounds,Place::Page);
                    }
                    focus.end(&[lens],lens);
                });
                crate::test_textures::finish_frame(&ctx,&mut output);
            }
            assert_eq!(focus.current,Some(other),"the next frame can navigate before storage is released");
            release.send(()).unwrap(); done_rx.recv_timeout(wait).unwrap();
            assert_eq!(magnifier_pct(&live),shown,"worker cannot mutate the UI lens");
            let new_visit = DisplayScaleAnchorScope { visit:scope.visit + 1, ..scope };
            // A genuinely completed write still needs the correct row owner, visit,
            // wake, current thumb and independent appearance state to be published.
            assert!(!job.current(Some(new_visit),9,&live));
            assert!(!job.current(Some(DisplayScaleAnchorScope { owner:scope.owner+1,..scope }),9,&live));
            assert!(!job.current(Some(scope),10,&live));
            let mut changed = live.clone(); changed.set_ui_text_scale_pct(125);
            assert!(!job.current(Some(scope),9,&changed));
            changed = live.clone(); changed.ui_view_scale = None;
            assert!(!job.current(Some(scope),9,&changed));
            assert!(job.poll(Some(scope),9,&mut live).unwrap().unwrap());
            assert_eq!(magnifier_pct(&live),next);
            assert_eq!(live.ui_view_scale,Some(ViewScalePreference::Manual(1.25)));
            assert_eq!(live.ui_text_scale_pct,140);
            assert_eq!(display_ergonomics::read_accessibility_preferences_at(&path,false,false).unwrap(),live);
        }
        let not_saved = live.clone();
        let (notify, done) = channel();
        let failure = LensWrite::start(scope,9,&live,300,150,move || {let _=notify.send(());},
            |_,_,_| Err(std::io::ErrorKind::PermissionDenied.into())).unwrap();
        done.recv_timeout(wait).unwrap();
        assert_eq!(failure.poll(Some(scope),9,&mut live).unwrap().unwrap_err().kind(),std::io::ErrorKind::PermissionDenied);
        // A receipt from the old visit is discarded even if its disk write succeeded.
        let (notify,done)=channel();
        let file=path.clone();
        let retired = LensWrite::start(scope,9,&live,300,150,move || {let _=notify.send(());},
            move |from,to,cancel| display_ergonomics::test_magnifier_write_at(&file,from,to,cancel)).unwrap();
        done.recv_timeout(wait).unwrap();
        assert!(!retired.poll(Some(DisplayScaleAnchorScope {visit:8,..scope}),9,&mut live).unwrap().unwrap());
        assert!(!retired.poll(Some(scope),9,&mut live).unwrap().unwrap());
        assert_eq!(live,not_saved);
    }

    fn w52_display_anchor_scope(visit: u64) -> DisplayScaleAnchorScope {
        DisplayScaleAnchorScope {
            owner: 42, login: 3, connection: Some(4), visit, opened: 5, wake: 6,
            viewport: egui::ViewportId::ROOT,
            bounds: Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0)),
            pixels_per_point: 1.0,
        }
    }

    #[test]
    fn w52_display_cancel_anchor_keeps_first_scroll_and_owner_across_tiers() {
        let ctx = egui::Context::default();
        let scope = w52_display_anchor_scope(7);
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        for initial in [(0.0, 0.0), (47.0, 51.0), (413.0, 427.0), (970.0, 990.0)] {
            let draft = sc_scale_01_seed_preview(&ctx, DISPLAY, ScaleFocusOwner::Auto,
                ScaleEdit::View { expected: auto, next: ViewScalePreference::Manual(1.0) });
            let mut preview = draft;
            let mut anchor = DisplayScaleAnchor::advance(None, None, Some(scope), initial, preview).unwrap();
            for (i, tier) in [0.85, 1.0, 1.15, 1.25, 1.5].into_iter().enumerate() {
                let next = SettingsScalePreview { frame: preview.frame + 1,
                    owner: ScaleFocusOwner::ManualView,
                    edit: ScaleEdit::View { expected: auto, next: ViewScalePreference::Manual(tier) },
                    ..preview };
                // Reflow can completely change the parent's scroll ruler.
                anchor = DisplayScaleAnchor::advance(Some(preview), Some(anchor), Some(scope),
                    (600.0 + 70.0 * i as f32, 800.0), next).unwrap();
                assert_eq!(anchor.scroll, initial);
                assert_eq!(anchor.first_owner, ScaleFocusOwner::Auto);
                preview = next;
            }
            assert!(anchor.matches(preview));
            assert!(anchor.restore_if_current(Some(scope), Some(auto)).is_some());
            // Once retired for a real pointer/directional departure, a fresh
            // tier cannot regenerate the old origin from the preview viewport.
            assert!(DisplayScaleAnchor::advance(Some(preview), None, Some(scope),
                (27.0, 53.0), preview).is_none());
            for changed in [
                DisplayScaleAnchorScope { owner: 43, ..scope },
                DisplayScaleAnchorScope { login: 4, ..scope },
                DisplayScaleAnchorScope { connection: Some(5), ..scope },
                DisplayScaleAnchorScope { visit: 8, ..scope },
                DisplayScaleAnchorScope { opened: 99, ..scope },
                DisplayScaleAnchorScope { wake: 7, ..scope },
                DisplayScaleAnchorScope { bounds: Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0)), ..scope },
                DisplayScaleAnchorScope { pixels_per_point: 1.5, ..scope },
            ] {
                assert!(anchor.restore_if_current(Some(changed), Some(auto)).is_none());
                let retired = DisplayScaleAnchor::advance(Some(preview), Some(anchor), Some(changed),
                    (27.0, 53.0), preview).unwrap();
                assert!(retired.retired && retired.restore_if_current(Some(scope), Some(auto)).is_none());
            }
            assert!(anchor.restore_if_current(None, Some(auto)).is_none());
            assert!(anchor.restore_if_current(Some(scope), Some(ViewScalePreference::Manual(1.25))).is_none());
            let mut bp = BigPicture::default();
            bp.settings.section = DISPLAY;
            bp.scroller("rows").pos = 730.0;
            bp.scroller("rows").target = 740.0;
            let owner = anchor.restore(&mut bp);
            assert_eq!(owner, ScaleFocusOwner::Auto);
            assert_eq!((bp.scroller("rows").pos, bp.scroller("rows").target), initial);
            // Use the genuine parent scroller's legal clamp and reveal on the
            // restored row geometry, rather than a new preview/estimated ruler.
            for (content, view, row_a, row_b) in [
                (1600.0, 800.0, 500.0, 590.0),
                (950.0, 500.0, 310.0, 400.0),
                (600.0, 330.0, 230.0, 300.0),
            ] {
                anchor.restore(&mut bp);
                let scroller = bp.scroller("rows");
                scroller.reveal(row_a, row_b, view, 20.0);
                scroller.clamp(content, view);
                assert!((0.0..=(content - view)).contains(&scroller.pos));
                assert!((0.0..=(content - view)).contains(&scroller.target));
                assert!(row_a >= scroller.target && row_b <= scroller.target + view);
            }
        }
    }

    #[test]
    fn w52_display_cancel_anchor_is_one_use_and_never_replays_on_save_or_departure() {
        let ctx = egui::Context::default();
        let scope = w52_display_anchor_scope(7);
        let auto = ViewScalePreference::Auto { restore: 1.0 };
        let edit = ScaleEdit::View { expected: auto, next: ViewScalePreference::Manual(1.25) };
        let seed = |deadline| {
            let preview = SettingsScalePreview { deadline, ..sc_scale_01_seed_preview(
                &ctx, DISPLAY, ScaleFocusOwner::Auto, edit) };
            let anchor = DisplayScaleAnchor::advance(None, None, Some(scope), (41.0, 51.0), preview).unwrap();
            let preview_id = scale_preview_id(&ctx);
            let anchor_id = display_scale_anchor_id(&ctx);
            ctx.data_mut(|d| { d.insert_temp(preview_id, preview); d.insert_temp(anchor_id, anchor); });
            preview
        };
        for expiry in [false, true] {
            let draft = seed(expiry.then(|| Instant::now()));
            assert!(refresh_scale_preview(&ctx, DISPLAY, 7, expiry).is_none());
            let retired = take_retired_display_scale_focus(&ctx).unwrap();
            assert!(retired.anchor.is_some());
            assert!(display_scale_anchor(&ctx).is_none());
            assert!(take_retired_display_scale_focus(&ctx).is_none());
            assert!(take_scale_preview(&ctx, DISPLAY, 7, draft).is_none());
            let mut bp = BigPicture::default();
            bp.settings.section = DISPLAY;
            bp.page_focus_epoch = 7;
            let focus = if expiry { ScaleFocusOwner::Auto.row(DISPLAY) } else { nav_id(DISPLAY) };
            bp.focus.current = Some(focus);
            bp.settings.last_focus = Some(focus);
            bp.settings.last_row_index = None;
            bp.scroller("rows").pos = 730.0;
            bp.scroller("rows").target = 740.0;
            apply_retired_scale_focus(&mut bp, &ctx, retired);
            assert_eq!(bp.focus.current, Some(ScaleFocusOwner::Auto.row(DISPLAY)));
            assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target), (41.0,51.0));
        }
        for pointer in [false, true] {
            seed(None);
            assert!(refresh_scale_preview(&ctx, DISPLAY, 7, false).is_none());
            let retired = take_retired_display_scale_focus(&ctx).unwrap();
            let mut bp = BigPicture::default();
            bp.settings.section = DISPLAY;
            bp.page_focus_epoch = 7;
            bp.focus.current = Some(nav_id(DISPLAY));
            bp.settings.last_focus = bp.focus.current;
            bp.focus.by_pointer = pointer;
            bp.focus.last_dir = (!pointer).then_some(Dir::Left);
            bp.scroller("rows").pos = 211.0;
            bp.scroller("rows").target = 223.0;
            apply_retired_scale_focus(&mut bp, &ctx, retired);
            assert_eq!(bp.focus.current, Some(nav_id(DISPLAY)));
            assert_eq!((bp.scroller("rows").pos,bp.scroller("rows").target), (211.0,223.0));
        }
        // Explicit Cancel shares the actual one-use consumer with its row
        // callback, including rejection of stale visit/other shown draft.
        let draft = seed(None);
        assert!(take_cancelled_scale_preview(&ctx, DISPLAY, 8, draft, Some(scope), Some(auto)).is_none());
        assert!(display_scale_anchor(&ctx).is_some());
        let (_, origin) = take_cancelled_scale_preview(&ctx, DISPLAY, 7, draft, Some(scope), Some(auto)).unwrap();
        assert_eq!(origin.unwrap().scroll, (41.0, 51.0));
        assert!(take_cancelled_scale_preview(&ctx, DISPLAY, 7, draft, Some(scope), Some(auto)).is_none());
        assert!(display_scale_anchor(&ctx).is_none());
        // Explicit Save takes the same exact ticket, but never restores scroll;
        // stale callbacks and a second B can't recreate the retired anchor.
        let draft = seed(None);
        assert!(take_scale_preview(&ctx, DISPLAY, 7, draft).is_some());
        assert!(display_scale_anchor(&ctx).is_none());
        assert!(take_scale_preview(&ctx, DISPLAY, 7, draft).is_none());
        assert!(refresh_scale_preview(&ctx, DISPLAY, 7, false).is_none());
        assert!(take_retired_display_scale_focus(&ctx).is_none());
        let draft = seed(None);
        retire_display_scale_anchor(&ctx);
        let retired = display_scale_anchor(&ctx).unwrap();
        assert!(retired.retired);
        assert!(DisplayScaleAnchor::advance(Some(draft), Some(retired), Some(scope),
            (730.0, 740.0), draft).unwrap().retired);
        assert!(refresh_scale_preview(&ctx, DISPLAY, 7, false).is_none());
        assert!(take_retired_display_scale_focus(&ctx).unwrap().anchor.unwrap().retired);
        seed(None);
        assert!(refresh_scale_preview(&ctx, DISPLAY, 8, true).is_none());
        assert!(display_scale_anchor(&ctx).is_none());
        assert!(take_retired_display_scale_focus(&ctx).is_none());
    }

    #[test]
    fn w47_display_manual_picker_bounds_at_100_to_150_and_calibrated_auto() {
        use super::super::dropdowns::settings_compat_picker_surface;
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        let compact = Rect::from_min_max(pos2(20.0, 38.0), pos2(550.0, 210.0));
        let auto = crate::bigpicture::steam_ui::settings_paint::launcher_shell_metrics(
            full, full, 1.765, 1.0, 1.0, 1.06).expect("Auto layout");
        assert!((auto.rail_scale - 1.42).abs() < 0.001);
        for clip in [full, compact] {
            let options = super::super::account::SIZES.into_iter()
                .filter(|scale| *scale >= 1.0)
                .chain([auto.rail_scale, 1.5 * auto.rail_scale]);
            for requested in options {
                let (view, scale) = settings_compat_picker_surface(full, clip, requested)
                    .expect("at least one complete picker target fits");
                let card = Rect::from_center_size(view.center(), vec2(420.0 * scale,
                    64.0 * scale + 20.0 * paint::row_height(48.0, scale))
                    .min(vec2(view.width() * 0.90, view.height() * 0.85)));
                assert_eq!(view, clip);
                assert!(scale <= requested && view.contains_rect(card));
                assert!(view.contains_rect(card.translate(vec2(0.0, -8.0 * scale))));
                assert!(card.height() - 64.0 * scale >= paint::row_height(48.0, scale));
                if clip == full { assert_eq!(scale, requested); }
            }
        }
        let tiny = Rect::from_min_size(full.min, vec2(50.0, 55.0));
        assert!(settings_compat_picker_surface(full, tiny, 1.5).is_none());
    }

    #[test]
    fn w47_returned_zoom_row_refollows_current_geometry_without_old_scroll() {
        use super::super::follow_row;
        for owner in [ScaleFocusOwner::ManualView, ScaleFocusOwner::Auto] {
            let focus = owner.row(DISPLAY);
            let mut pause = Some(focus);
            assert_eq!(follow_row(&mut pause, Some((focus, 391.0, 449.0)), true, false), None);
            // The accepted semantic redirect clears the old manual-follow pause;
            // the native layout is then free to reveal the new rect.
            pause = None;
            assert_eq!(follow_row(&mut pause, Some((focus, 610.0, 695.0)), false, false),
                Some((610.0, 695.0)));
            assert_eq!(follow_row(&mut pause, Some((focus, 610.0, 695.0)), true, false), None);
        }
    }

    #[test]
    fn w14_scale_preview_expires_on_route_or_frame_loss_without_committing() {
        let preview = SettingsScalePreview {
            section: ACCESSIBILITY, frame: 8, visit: 0, owner: ScaleFocusOwner::Text,
            edit: ScaleEdit::Text { expected: 125, next: 130 }, deadline: None,
        };
        assert_eq!(preview.text(), Some((125, 130)));
        let now = Instant::now();
        assert!(preview.is_current(ACCESSIBILITY, 8, now));
        assert!(preview.is_current(ACCESSIBILITY, 9, now));
        assert!(!preview.is_current(DISPLAY, 8, now));
        assert!(!preview.is_current(ACCESSIBILITY, 10, now));
        assert!(!preview.is_current(ACCESSIBILITY, 7, now));
        let deadline = now + DISPLAY_VIEW_SCALE_PREVIEW_TTL;
        let bounded = SettingsScalePreview { deadline: Some(deadline), ..preview };
        assert!(bounded.is_current(ACCESSIBILITY, 9, deadline - Duration::from_millis(1)));
        assert!(!bounded.is_current(ACCESSIBILITY, 9, deadline));
        assert!(ScaleEdit::Text { expected: 125, next: 125 }.unchanged());
    }

    #[test]
    fn w19_settings_preview_never_reuses_an_edit_after_its_saved_baseline_changes() {
        let original = ViewScalePreference::Manual(1.3);
        let draft = SettingsScalePreview {
            section: INTERFACE,
            frame: 11,
            visit: 0,
            owner: ScaleFocusOwner::ManualView,
            edit: ScaleEdit::View { expected: original, next: ViewScalePreference::Manual(1.0) },
            deadline: None,
        };
        assert!(draft.matches_saved(125, Some(original)));
        assert!(!draft.matches_saved(125, Some(ViewScalePreference::Auto { restore: 1.3 })));
        assert!(!draft.matches_saved(125, None));

        let text = SettingsScalePreview {
            section: ACCESSIBILITY,
            frame: 11,
            visit: 0,
            owner: ScaleFocusOwner::Text,
            edit: ScaleEdit::Text { expected: 125, next: 150 },
            deadline: None,
        };
        assert!(text.matches_saved(125, Some(original)));
        assert!(!text.matches_saved(130, Some(original)));
    }

    #[test]
    fn w14_text_scale_real_choices_do_not_include_the_legacy_readback() {
        for (i, expected) in [100, 110, 120, 130, 140, 150].into_iter().enumerate() {
            assert_eq!(next_text_scale_pct(125, ChoiceChange::Pick(i)), Some(expected));
        }
        assert_eq!(next_text_scale_pct(125, ChoiceChange::Pick(6)), None);
    }

    #[test]
    fn text_save_reopen_does_not_rewrite_the_exact_host_preference() {
        use ViewScalePreference::{Auto, Manual};

        let mut prefs = crate::app::Prefs::default();
        prefs.bigpicture_scale = 0.85;
        prefs.zoom = 1.35;
        let saved_host = serde_json::to_vec(&prefs).unwrap();

        for (stored_view, effective_view) in [
            (None, Manual(0.85)),
            (Some(Manual(1.25)), Manual(1.25)),
            (Some(Auto { restore: 1.42 }), Auto { restore: 1.42 }),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(ACCESSIBILITY_FILENAME);
            let mut cfg = accessibility::AccessibilityConfig::default();
            cfg.ui_view_scale = stored_view;
            cfg.set_ui_text_scale_pct(125);
            save_accessibility_to_path(&path, &cfg).unwrap();
            cfg = read_accessibility_from_path(&path).unwrap();
            assert_eq!(cfg.ui_text_scale_pct, 125);
            assert_eq!(cfg.ui_view_scale, stored_view);

            assert!(
                update_text_scale(&mut cfg, ChoiceChange::Pick(2), |desired| {
                    save_accessibility_to_path(&path, desired)?;
                    read_accessibility_from_path(&path)
                })
                .unwrap()
            );
            let reopened = read_accessibility_from_path(&path).unwrap();
            assert_eq!(reopened, cfg);
            assert_eq!(reopened.ui_text_scale_pct, 120);
            assert_eq!(reopened.ui_view_scale, stored_view);

            assert_eq!(serde_json::to_vec(&prefs).unwrap(), saved_host);
            let mut host: crate::app::Prefs = serde_json::from_slice(&saved_host).unwrap();
            assert_eq!(host.bigpicture_scale, 0.85);
            assert_eq!(host.zoom, 1.35);
            assert_eq!(SIZES.iter().position(|v| *v == host.bigpicture_scale), Some(0));
            assert_eq!(
                display_ergonomics::view_scale_preference(&reopened, host.bigpicture_scale),
                Some(effective_view),
            );
            if effective_view.is_auto() {
                assert_eq!(effective_view.request_auto(false), Some(Manual(1.42)));
            }

            // Exercise the 150% interface detent by stepping, not by its array offset.
            host.bigpicture_scale = step_bp_scale(1.3, 1);
            assert_eq!(host.bigpicture_scale, 1.5);
            assert_eq!(host.zoom, 1.35);
            assert_eq!(read_accessibility_from_path(&path).unwrap(), reopened);
        }
    }

    #[test]
    fn text_scale_clamps_on_read_and_write_without_quantizing_view_restore() {
        let view = ViewScalePreference::Auto { restore: 1.42 };
        for (input, expected) in [(99_u8, 100), (100, 100), (125, 125), (150, 150), (151, 150), (255, 150)] {
            let json = format!(r#"{{"ui_text_scale_pct":{input}}}"#);
            let mut cfg = accessibility::AccessibilityConfig::from_json(&json).unwrap();
            assert_eq!(cfg.ui_text_scale_pct, expected);

            cfg.ui_view_scale = Some(view);
            cfg.set_ui_text_scale_pct(input);
            assert_eq!(cfg.ui_text_scale_pct, expected);
            let reopened = accessibility::AccessibilityConfig::from_json(&cfg.to_json_pretty().unwrap())
                .unwrap();
            assert_eq!(reopened.ui_text_scale_pct, expected);
            assert_eq!(reopened.ui_view_scale, Some(view));
            assert_eq!(reopened.ui_view_scale.unwrap().manual_restore_value(), 1.42);
        }
    }

    #[test]
    fn failed_or_mismatched_readback_is_not_published() {
        let mut cfg = accessibility::AccessibilityConfig::default();
        let before = cfg.clone();
        assert!(update_text_scale(&mut cfg, ChoiceChange::Pick(2), |_| {
            Err(std::io::Error::other("fixture write failed"))
        }).is_err());
        assert_eq!(cfg, before);
        assert!(update_text_scale(&mut cfg, ChoiceChange::Pick(2), |_| Ok(before.clone())).is_err());
        assert_eq!(cfg, before);
        assert!(!update_text_scale(&mut cfg, ChoiceChange::Pick(0), |_| panic!("unchanged value wrote")).unwrap());
    }

    #[test]
    fn custom_text_readback_does_not_snap_or_skip_the_adjacent_step() {
        assert_eq!(next_text_scale_pct(125, ChoiceChange::Step(-1)), Some(120));
        assert_eq!(next_text_scale_pct(125, ChoiceChange::Step(1)), Some(130));
        assert_eq!(next_text_scale_pct(125, ChoiceChange::Pick(4)), Some(140));
        assert_eq!(next_text_scale_pct(125, ChoiceChange::Pick(6)), None);
        assert_eq!(next_text_scale_pct(100, ChoiceChange::Step(-1)), None);
        assert_eq!(next_text_scale_pct(150, ChoiceChange::Step(1)), None);
    }
}

#[test]
fn accessibility_save_failure_warns_without_rolling_back_scale() {
    let mut cfg = accessibility::AccessibilityConfig::default();
    cfg.set_ui_text_scale_pct(125);
    super::system::check_settings_save_receipt("accessibility", |p| save_accessibility_to_path(p, &cfg), |json| {
        assert_eq!(accessibility::AccessibilityConfig::from_json(json).unwrap().ui_text_scale_pct, 125);
    });
    assert_eq!(cfg.ui_text_scale_pct, 125);
}

pub(super) fn ensure_display_color_loaded(settings: &mut SettingsState, ctx: &egui::Context) {
    ensure_display_color_loaded_at(settings, ctx, Instant::now(), || {
        read_display_color_from_path(&client::store::config_dir_for_read().join(DISPLAY_COLOR_FILENAME))
    });
}

// Both drawer contexts share the same observation and bounded retry. A missing
// preference file is a confirmed first-run default; a failed/invalid read is not.
const COLOR_READ_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

fn color_read_unavailable() -> bool {
    COLOR_READ_RETRY_AT.get().is_some_and(|(profile, _)| profile == client::store::preview_root())
}

fn ensure_display_color_loaded_at(settings: &mut SettingsState, ctx: &egui::Context, now: Instant,
    read: impl FnOnce() -> std::io::Result<DisplayColorPersist>) {
    if color_editor::retired_save_requires_read(ctx) && !color_read_unavailable() {
        // Preserve the old monotonic revision, but do not serve its values or
        // authorize a gesture until this surface reads the settled file itself.
        COLOR_READ_RETRY_AT.set(Some((client::store::preview_root(), now)));
    }
    if let Some(receipt) = current_color_receipt() {
        settings.color_loaded = true;
        settings.color_engine.settings = receipt.settings;
    } else if !settings.color_loaded || COLOR_PREFERENCE_RECEIPT.get().is_some() || color_read_unavailable() {
        let profile = client::store::preview_root();
        let due = COLOR_READ_RETRY_AT.get().filter(|(p, _)| *p == profile).map(|(_, due)| due);
        if due.is_none_or(|due| now >= due) {
            if let Ok(observed) = read() {
                settings.color_loaded = true;
                publish_display_readback(settings, ctx, observed);
                return;
            }
            COLOR_READ_RETRY_AT.set(Some((profile, now + COLOR_READ_RETRY)));
        }
        if let Some((_, retry)) = COLOR_READ_RETRY_AT.get() {
            ctx.request_repaint_after(retry.saturating_duration_since(now));
        }
        // Do not apply a previous profile's tint or publish neutral fallback as
        // a confirmed setting. Only the ordinary visible frame retries the read.
        settings.color_loaded = false;
        settings.color_engine.settings = Default::default();
        settings.night_mode = Default::default();
        ctx.data_mut(|d| d.remove::<display_ergonomics::NightModeConfig>(Id::unique("aurora_night_mode_config")));
        return;
    }
    settings.night_mode = settings.night_mode_config();
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), settings.night_mode));
}

#[cfg(test)]
fn commit_sdr_edit<T>(protected: bool, mut candidate: T, edit: impl FnOnce(&mut T),
    save: impl FnOnce(&T) -> std::io::Result<()>, publish: impl FnOnce(T)) -> std::io::Result<bool> {
    if protected { return Ok(false); }
    edit(&mut candidate);
    save(&candidate)?;
    publish(candidate);
    Ok(true)
}

// Native drawer and launcher have separate SettingsState/egui contexts.
// The entire confirmed display preference shares ONE profile and revision;
// neither a night-only change nor a color-only change can reuse an old paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::bigpicture) struct ColorEditWitness {
    pub(in crate::bigpicture) settings: color_pass::DisplayColorSettings,
    pub(in crate::bigpicture) night_mode: display_ergonomics::NightModeConfig,
    profile: Option<&'static std::path::Path>,
    revision: u64,
}

impl ColorEditWitness {
    pub(in crate::bigpicture) fn revision(self) -> u64 { self.revision }

    // The exact preference profile also owns a Basic night gesture.
    pub(super) fn night_warmth_scope(self) -> (Option<&'static std::path::Path>, u64) {
        (self.profile, self.revision)
    }

    fn matches_night(self, displayed: display_ergonomics::NightModeConfig, revision: u64) -> bool {
        self.night_mode == displayed && self.revision == revision
    }
}

thread_local! {
    static COLOR_READ_RETRY_AT: std::cell::Cell<Option<(Option<&'static std::path::Path>, Instant)>>
        = const { std::cell::Cell::new(None) };
    static COLOR_PREFERENCE_RECEIPT: std::cell::Cell<Option<ColorEditWitness>>
        = const { std::cell::Cell::new(None) };
}

fn current_color_receipt() -> Option<ColorEditWitness> {
    COLOR_PREFERENCE_RECEIPT.get().filter(|p| p.profile == client::store::preview_root() && !color_read_unavailable())
}

fn publish_color_receipt(observed: DisplayColorPersist) {
    let invalidated = color_read_unavailable();
    COLOR_READ_RETRY_AT.set(None);
    let settings = observed.color_settings.sanitized();
    let night_mode = observed.night_mode;
    let profile = client::store::preview_root();
    let old = COLOR_PREFERENCE_RECEIPT.get();
    if !invalidated && old.is_some_and(|p| p.profile == profile && p.settings == settings && p.night_mode == night_mode) { return; }
    color_editor::revoke_sdr_receipt_lease();
    let revision = old.map_or(1, |p| p.revision.wrapping_add(1));
    COLOR_PREFERENCE_RECEIPT.set(Some(ColorEditWitness { settings, night_mode, profile, revision }));
}

#[cfg(test)]
fn commit_display_color_readback(
    settings: &mut SettingsState,
    ctx: &egui::Context,
    edit: impl FnOnce(&mut color_pass::DisplayColorEngine, &mut display_ergonomics::NightModeConfig),
    persist: impl FnOnce(&DisplayColorPersist, &DisplayColorPersist) -> std::io::Result<DisplayColorPersist>,
) -> std::io::Result<bool> {
    let expected = settings.committed_display_snapshot();
    commit_display_color_from_snapshot(settings, ctx, expected, edit, persist)
}

fn commit_display_color_from_snapshot(
    settings: &mut SettingsState,
    ctx: &egui::Context,
    expected: DisplayColorPersist,
    edit: impl FnOnce(&mut color_pass::DisplayColorEngine, &mut display_ergonomics::NightModeConfig),
    persist: impl FnOnce(&DisplayColorPersist, &DisplayColorPersist) -> std::io::Result<DisplayColorPersist>,
) -> std::io::Result<bool> {
    if settings.display_hdr_protected() { return Ok(false); }
    let mut engine = settings.color_engine;
    engine.settings = expected.color_settings;
    let mut night = expected.night_mode;
    edit(&mut engine, &mut night);
    let desired = DisplayColorPersist {
        color_settings: engine.settings.sanitized(),
        night_mode: display_ergonomics::NightModeConfig { color_temp_kelvin: night.clamped_kelvin(), ..night },
    };
    if desired == expected { return Ok(false); }
    // The production writer serializes field deltas, replaces atomically
    // and re-reads the exact bytes. Do not publish even a plausible draft.
    let observed = persist(&expected, &desired)?;
    // Accept unrelated confirmed changes but never publish a readback that
    // still has an old value (or a third value) for a field we just edited.
    let observed = confirmed_color_fields(&expected, &desired, observed)?;
    publish_display_readback(settings, ctx, observed);
    Ok(true)
}

fn confirmed_color_fields(expected: &DisplayColorPersist, desired: &DisplayColorPersist, observed: DisplayColorPersist)
    -> std::io::Result<DisplayColorPersist>
{
    let mut raw = serde_json::to_value(observed).map_err(std::io::Error::other)?;
    if display_ergonomics::merge_preference_fields(expected, desired, &observed, &mut raw)? != observed {
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "display edit not confirmed"));
    }
    Ok(observed)
}

fn publish_display_readback(settings: &mut SettingsState, ctx: &egui::Context, observed: DisplayColorPersist) {
    settings.color_engine.settings = observed.color_settings.sanitized();
    settings.night_mode = observed.night_mode;
    publish_color_receipt(observed);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_night_mode_config"), observed.night_mode));
}

fn commit_confirmed_color(
    settings: &mut SettingsState,
    ctx: &egui::Context,
    painted: ColorEditWitness,
    edit: impl FnOnce(&mut color_pass::DisplayColorSettings),
    persist: impl FnOnce(&DisplayColorPersist, &DisplayColorPersist) -> std::io::Result<DisplayColorPersist>,
) -> std::io::Result<bool> {
    commit_confirmed_display(settings, ctx, painted, |engine, _| edit(&mut engine.settings), persist)
}

fn commit_confirmed_display(
    settings: &mut SettingsState,
    ctx: &egui::Context,
    painted: ColorEditWitness,
    edit: impl FnOnce(&mut color_pass::DisplayColorEngine, &mut display_ergonomics::NightModeConfig),
    persist: impl FnOnce(&DisplayColorPersist, &DisplayColorPersist) -> std::io::Result<DisplayColorPersist>,
) -> std::io::Result<bool> {
    // Both surfaces can outlive the scope that painted a control. A value
    // comparison alone would admit an old operation after A → B → A.
    if color_read_unavailable() { return Ok(false); }
    if settings.color_edit_witness() != painted {
        return Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "display color changed since paint"));
    }
    let expected = settings.committed_display_snapshot();
    commit_display_color_from_snapshot(settings, ctx, expected, edit, persist)
}

fn display_inputs_admitted(demo: bool, exiting: bool, discarded: bool, focused: bool) -> bool {
    !demo && !exiting && !discarded && focused
}

fn edit_display_from_settings(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    painted: ColorEditWitness, wake: Option<u64>,
    edit: impl FnOnce(&mut color_pass::DisplayColorEngine, &mut display_ergonomics::NightModeConfig),
) -> bool {
    if wake.is_some_and(|wake| current_wake_epoch() != wake) || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx)) {
        return false;
    }
    edit_display_color(&mut bp.settings, ctx, f.actions, painted, wake, edit)
}

fn edit_night_from_settings(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, painted: ColorEditWitness,
    wake: u64, control: NightControl,
) {
    if display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx)) {
        bp.settings.edit_night_control(ctx, f.actions, painted.night_mode, painted.revision(), true, wake, control);
    }
}

fn edit_color_from_settings(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context,
    painted: ColorEditWitness, edit: impl FnOnce(&mut color_pass::DisplayColorSettings)) {
    if display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), crate::bigpicture::handoff::focused(ctx)) {
        bp.settings.edit_confirmed_color(ctx, f.actions, painted, edit);
    }
}

fn edit_display_color(settings: &mut SettingsState, ctx: &egui::Context, actions: &mut Vec<Action>,
    painted: ColorEditWitness, wake: Option<u64>,
    edit: impl FnOnce(&mut color_pass::DisplayColorEngine, &mut display_ergonomics::NightModeConfig)) -> bool {
    refresh_display_feedback(ctx);
    if wake.is_some_and(|wake| current_wake_epoch() != wake) { return false; }
    let result = commit_confirmed_display(settings, ctx, painted, edit, super::persist_display_color_parts);
    refresh_conflicted_display_receipt(settings, ctx, painted, &result);
    super::report_display_color_save(result, actions)
}

fn refresh_conflicted_display_receipt(settings: &mut SettingsState, ctx: &egui::Context,
    painted: ColorEditWitness, result: &std::io::Result<bool>) {
    if result.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
        && settings.color_edit_witness() == painted
        && let Ok(observed) = read_display_color_from_path(&client::store::config_dir().join(DISPLAY_COLOR_FILENAME))
    {
        // Refresh confirmed input for future paint, never retry the stale gesture.
        publish_display_readback(settings, ctx, observed);
        ctx.request_repaint();
    }
}

// The same schedule/strength calculation feeds the launcher paint plan and
// the QAM explanation; no estimated hardware or presentation success.
fn night_mode_strength_at(cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>) -> Option<f32> {
    if cfg.configured_state_at(time) != Some(true) {
        return None;
    }
    Some(night_kelvin_strength(cfg))
}

struct ConfirmedNightInputs {
    basic: color_pass::DisplayColorParams,
    curve: color_pass::DisplayColorParams,
    strength: Option<f32>,
}
fn confirmed_night_inputs(engine: &color_pass::DisplayColorEngine, cfg: display_ergonomics::NightModeConfig,
    time: Option<NightWallTime>, appearance: &accessibility::AccessibilityConfig) -> ConfirmedNightInputs {
    let strength = night_mode_strength_at(cfg, time);
    let curve = engine.to_pass_params(strength.is_some(), strength.unwrap_or_default())
        .with_colorblind(appearance.colorblind_mode, appearance.colorblind_strength);
    ConfirmedNightInputs { basic: curve.with_confirmed_night_target(cfg.clamped_kelvin()), curve, strength }
}

fn night_kelvin_strength(cfg: display_ergonomics::NightModeConfig) -> f32 {
    let k = f32::from(cfg.clamped_kelvin());
    let span = (color_pass::TEMPERATURE_DEFAULT_K - color_pass::TEMPERATURE_MIN_K) as f32;
    ((color_pass::TEMPERATURE_DEFAULT_K as f32 - k) / span).clamp(0.0, 1.0)
}

// A fail-closed HDR gate is not a positive physical output observation.
// This projection uses exactly that gate but separates unknown/protection
// from a genuinely confirmed HDR/Auto-HDR output. It never prepares a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NightOutputProtection { Clear, ConfirmedHdr, UnknownOutput, ProtectionOnly }

fn night_output_protection(feedback: RuntimeOutputFeedback, independent: bool, legacy: bool,
    _auto_hdr: bool) -> NightOutputProtection {
    use NightOutputProtection::*;
    if !hdr_feedback_protected(feedback, independent, legacy) { return Clear; }
    if feedback.mapping_unconfirmed() { return UnknownOutput; }
    // A requested/independent Auto-HDR guard protects the screen but cannot
    // establish an applied category from SDR signaling.
    if feedback.mapping.confirmed_hdr() || feedback.hdr == Some(true) {
        ConfirmedHdr
    } else { ProtectionOnly }
}

fn current_color_guard_notice(feedback: RuntimeOutputFeedback, independent: bool, legacy: bool) -> Option<&'static str> {
    use color_pass::{HdrColorGuard, OutputColorMapping};
    match night_output_protection(feedback, independent, legacy, false) {
        NightOutputProtection::Clear => None,
        NightOutputProtection::UnknownOutput => Some(t!("Unavailable")),
        NightOutputProtection::ProtectionOnly => Some(t!("Display color adjustment is paused to preserve HDR color.")),
        NightOutputProtection::ConfirmedHdr => {
            if !feedback.mapping.confirmed_hdr() {
                // A true HDR signal can veto SDR adjustments but does not
                // describe which mapping the panel has actually applied.
                return Some(t!("Display color adjustment is paused to preserve HDR color."));
            }
            let guard = if feedback.mapping == OutputColorMapping::Auto { HdrColorGuard::AUTO_HDR_ACTIVE }
                else { HdrColorGuard::HDR_ACTIVE };
            hdr_guard_notice(guard)
        }
    }
}

/// Read-only explanation of the saved accessibility filter, not permission
/// to change it and not a receipt proving that color-adjusted pixels appeared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterOutputFeedback {
    HdrPaused,
    ProtectionOnly,
    Unconfirmed,
    DirectScanoutPaused,
    Approximate,
}

impl FilterOutputFeedback {
    fn reason(self) -> &'static str {
        match self {
            Self::HdrPaused => t!("Filter paused while HDR is active."),
            Self::ProtectionOnly => t!("Filter paused by HDR color protection."),
            Self::Unconfirmed => t!("Filter output not confirmed."),
            Self::DirectScanoutPaused => t!("Filter paused during direct scanout."),
            Self::Approximate => t!("Only approximate color tint is available."),
        }
    }
}

#[derive(Clone, Copy)]
struct FilterOutputFacts {
    observed: RuntimeOutputFeedback,
    independent: bool,
    hdr_latched: bool,
    ctm: bool,
    direct_latched: bool,
    wake: u64,
    current_wake: u64,
}

fn filter_output_feedback(mode: accessibility::ColorblindFilterMode, strength: f32,
    facts: FilterOutputFacts) -> Option<FilterOutputFeedback>
{
    use FilterOutputFeedback::*;
    if mode == accessibility::ColorblindFilterMode::None
        || accessibility::clamp_colorblind_strength(strength) <= 1e-4 {
        return None;
    }
    if facts.wake != facts.current_wake {
        return Some(Unconfirmed);
    }
    // Use the same typed guard underlying current_color_guard_notice. Neither
    // an independent protective request nor a serialized veto is HDR evidence.
    let feedback = facts.observed;
    match night_output_protection(feedback, facts.independent, facts.hdr_latched, false) {
        NightOutputProtection::ConfirmedHdr => return Some(HdrPaused),
        NightOutputProtection::ProtectionOnly => return Some(ProtectionOnly),
        NightOutputProtection::UnknownOutput => return Some(Unconfirmed),
        NightOutputProtection::Clear => {}
    }
    // Tier2 also consults the final, independent HDR/direct veto at paint.
    // Do not name a direct-scanout state from that veto alone, or call a
    // theoretical CTM an applied filter in the absence of a receipt.
    if !facts.ctm && facts.hdr_latched {
        return Some(ProtectionOnly);
    }
    if !feedback.managed || feedback.hdr != Some(false) || facts.ctm {
        return Some(Unconfirmed);
    }
    match feedback.direct_scanout {
        Some(true) => Some(DirectScanoutPaused),
        Some(false) if !facts.direct_latched => Some(Approximate),
        _ => Some(Unconfirmed),
    }
}

fn current_filter_output_feedback(settings: &SettingsState) -> Option<FilterOutputFeedback> {
    let cfg = &settings.accessibility_cfg;
    if cfg.colorblind_mode == accessibility::ColorblindFilterMode::None
        || accessibility::clamp_colorblind_strength(cfg.colorblind_strength) <= 1e-4 {
        return None;
    }
    // Do not cache this status across passes, wake changes or output switches.
    // The existing broker owns the scope, current output and TTL validation.
    let wake = current_wake_epoch();
    let observed = scoped_output_feedback_for_wake(wake);
    filter_output_feedback(cfg.colorblind_mode, cfg.colorblind_strength, FilterOutputFacts {
        observed,
        independent: settings.independent_display_hdr_protection(),
        hdr_latched: color_pass::live_output_hdr_active(),
        ctm: color_pass::live_compositor_supports_ctm(),
        direct_latched: color_pass::live_direct_scanout_active(),
        wake,
        current_wake: current_wake_epoch(),
    })
}

fn filter_row_note(feedback: Option<FilterOutputFeedback>) -> &'static str {
    feedback.map_or_else(|| t!("Changes how the display separates colors."), FilterOutputFeedback::reason)
}

const RESTORE_FILTER_STRENGTH_ROW: &str = "disp-acc-colorblind-restore-strength";

fn filter_strength_is_zero(cfg: &accessibility::AccessibilityConfig) -> bool {
    cfg.colorblind_mode != accessibility::ColorblindFilterMode::None && cfg.colorblind_strength == 0.0
}

fn filter_zero_strength_note() -> &'static str {
    t!("No effect at 0% filter strength.")
}

fn restore_filter_strength_label() -> &'static str {
    t!("Restore Default Filter Strength")
}

fn accessibility_filter_note(cfg: &accessibility::AccessibilityConfig, feedback: Option<FilterOutputFeedback>) -> &'static str {
    // This describes the saved preference, never a hardware output receipt.
    if filter_strength_is_zero(cfg) { filter_zero_strength_note() } else { filter_row_note(feedback) }
}

fn restore_filter_strength(
    live: &mut accessibility::AccessibilityConfig,
    painted_mode: accessibility::ColorblindFilterMode,
    persist: impl FnOnce(&accessibility::AccessibilityConfig, &accessibility::AccessibilityConfig)
        -> std::io::Result<accessibility::AccessibilityConfig>,
) -> std::io::Result<bool> {
    if live.colorblind_mode != painted_mode || !filter_strength_is_zero(live) {
        return Ok(false);
    }
    let expected = live.clone().sanitized();
    let mut desired = expected.clone();
    desired.colorblind_strength = accessibility::DEFAULT_COLORBLIND_STRENGTH;
    let confirmed = persist(&expected, &desired)?;
    if confirmed.colorblind_strength != desired.colorblind_strength {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "filter strength readback differed"));
    }
    *live = confirmed;
    Ok(true)
}

impl NightOutputProtection {
    fn at_wake(self, painted: u64, current: u64) -> Self {
        if painted == current { self } else { Self::UnknownOutput }
    }

    fn reason(self) -> Option<&'static str> {
        Some(match self {
            Self::Clear => return None,
            Self::ConfirmedHdr => t!("Night Mode paused while HDR is active."),
            Self::UnknownOutput => night_feedback_text("Paused · output state unconfirmed",
                "En pause · état de la sortie inconnu", "En pausa · estado de salida sin confirmar",
                "Приостановлено · состояние экрана неизвестно", "已暂停 · 输出状态未确认"),
            Self::ProtectionOnly => t!("Display color adjustment is paused to preserve HDR color."),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum QamNightRuntime {
    Unavailable,
    Off,
    Hdr,
    AwaitingClock,
    OutsideSchedule,
    DirectScanout,
    NotProjected,
    Neutral,
    ViewportTint,
}

fn qam_night_runtime_from(day: u32, cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    supported: bool, hdr: bool, ctm: bool, direct_scanout: bool, viewport_tint: bool) -> QamNightRuntime {
    use color_pass::ColorPassPlan;
    use QamNightRuntime::*;
    if !supported { return Unavailable; }
    let configured = cfg.configured_state_at(time);
    if configured == Some(false) && !cfg.schedule_enabled() { return Off; }
    let strength = night_mode_strength_at(cfg, time);
    let night_only = color_pass::DisplayColorParams {
        night_mode_enabled: strength.is_some(),
        night_mode_strength: strength.unwrap_or_default(),
        ..Default::default()
    };
    if hdr { return Hdr; }
    if configured.is_none() { return AwaitingClock; }
    if strength.is_none() { return OutsideSchedule; }
    let params = if cfg.advanced.is_none() {
        // Night feedback is about the *increment*, not the independent daytime
        // tint. Use the renderer's absolute-target rule before considering CTM
        // or direct scanout, neither of which is an applied-color receipt.
        let basic = color_pass::DisplayColorParams { temperature_k: day, ..night_only }
            .with_confirmed_night_target(cfg.clamped_kelvin());
        if basic.temperature_k == day { return Neutral; }
        basic
    } else {
        // Advanced curves have their own applied receipt; preserve the
        // existing QAM projection without preparing the root's curve pass.
        night_only
    };
    match color_pass::evaluate_color_pipeline_for_scanout(&params, false, ctm, direct_scanout) {
        ColorPassPlan::BypassedForDirectScanout => DirectScanout,
        ColorPassPlan::Identity => Neutral,
        ColorPassPlan::Tier2ViewportOverlay { tint_rgba: [_, _, _, a], .. } if viewport_tint && a > 0 => ViewportTint,
        // CTM capability/plan is not a CTM receipt. The native game drawer
        // also does not run the launcher's viewport tint pass.
        _ => NotProjected,
    }
}

#[cfg(test)]
fn qam_night_runtime(cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    supported: bool, hdr: bool, ctm: bool, direct_scanout: bool, viewport_tint: bool) -> QamNightRuntime {
    qam_night_runtime_from(color_pass::TEMPERATURE_DEFAULT_K, cfg, time, supported, hdr, ctm, direct_scanout, viewport_tint)
}

fn qam_night_feedback_at_day(day: u32, cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    supported: bool, feedback: RuntimeOutputFeedback, protection: NightOutputProtection,
    ctm: bool, legacy_direct_scanout: bool, viewport_tint: bool) -> (Option<&'static str>, Option<String>) {
    let label = t!("Night mode");
    let paused = t!("Paused");
    if !supported { return (Some(t!("Unavailable")), Some(format!("{label} · {}", t!("Unavailable")))); }
    if let Some(reason) = protection.reason() { return (Some(reason), Some(reason.into())); }
    let runtime = qam_night_runtime_from(day, cfg, time, supported, false, ctm,
        direct_scanout_protected(feedback, legacy_direct_scanout), viewport_tint);
    let notice = match runtime {
        QamNightRuntime::Unavailable | QamNightRuntime::Hdr => Some(format!("{label} · {}", t!("Unavailable"))),
        QamNightRuntime::AwaitingClock => Some(night_feedback_text("Night mode paused · clock unavailable",
            "Mode nuit en pause · heure inconnue", "Modo nocturno en pausa · hora desconocida",
            "Ночной режим приостановлен · время неизвестно", "夜间模式已暂停 · 时钟不可用").into()),
        QamNightRuntime::OutsideSchedule => Some(format!("{} · {paused} · {}",
            t!("Night Mode Schedule"), cfg.schedule.format_window())),
        QamNightRuntime::DirectScanout if feedback.managed && feedback.direct_scanout.is_none() =>
            Some(format!("{label} / {paused} / {}", t!("Unknown"))),
        QamNightRuntime::DirectScanout => Some(format!("{label} · {paused} · {}", t!("Hardware direct scanout"))),
        QamNightRuntime::NotProjected => Some(t!("Night Mode has no confirmed effect on this screen.").into()),
        QamNightRuntime::Off | QamNightRuntime::Neutral | QamNightRuntime::ViewportTint => None,
    };
    (None, notice)
}

fn confirmed_qam_night_feedback(painted: ColorEditWitness, cfg: display_ergonomics::NightModeConfig,
    time: Option<NightWallTime>, supported: bool, feedback: RuntimeOutputFeedback,
    protection: NightOutputProtection, ctm: bool, legacy_direct_scanout: bool, viewport_tint: bool,
) -> (Option<&'static str>, Option<String>) {
    let Some(receipt) = current_color_receipt().filter(|r| *r == painted && r.night_mode == cfg) else {
        if !supported {
            return (Some(t!("Unavailable")), Some(format!("{} · {}", t!("Night mode"), t!("Unavailable"))));
        }
        let reason = protection.reason().unwrap_or(t!("Readback unavailable"));
        return (Some(reason), Some(reason.to_owned()));
    };
    qam_night_feedback_at_day(receipt.settings.temperature_k, receipt.night_mode, time, supported,
        feedback, protection, ctm, legacy_direct_scanout, viewport_tint)
}

#[cfg(test)]
fn qam_night_feedback_from(cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
    supported: bool, feedback: RuntimeOutputFeedback, protection: NightOutputProtection,
    ctm: bool, legacy_direct_scanout: bool, viewport_tint: bool) -> (Option<&'static str>, Option<String>) {
    qam_night_feedback_at_day(color_pass::TEMPERATURE_DEFAULT_K, cfg, time, supported, feedback, protection,
        ctm, legacy_direct_scanout, viewport_tint)
}

pub(super) fn dock_scaling_label(scaling: dock_profile::ScalingMode) -> &'static str {
    match scaling {
        dock_profile::ScalingMode::Auto => t!("Auto"),
        dock_profile::ScalingMode::Integer => t!("Integer"),
        dock_profile::ScalingMode::Fit => t!("Fit"),
        dock_profile::ScalingMode::Fill => t!("Fill"),
        dock_profile::ScalingMode::Stretch => t!("Stretch"),
        dock_profile::ScalingMode::Native => t!("Native"),
    }
}

pub(super) fn start_panel_cal_probe(
    f: &Frame,
    ctx: egui::Context,
) -> std::sync::mpsc::Receiver<Option<panel_refresh::PanelCalibrationStatus>> {
    let (tx, rx) = std::sync::mpsc::channel();
    f.app._rt.spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let status = panel_refresh::query_panel_calibration_status().ok();
        #[cfg(not(target_os = "linux"))]
        let status = None;
        let _ = tx.send(status);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

struct PanelChange {
    requested: Option<panel_refresh::OdinRefreshRate>,
    readback_after: Option<Instant>,
    notice: Option<String>,
}
static PANEL_CHANGE: std::sync::Mutex<PanelChange> =
    std::sync::Mutex::new(PanelChange { requested: None, readback_after: None, notice: None });

fn panel_change_notice(ctx: &egui::Context) -> Option<String> {
    let mut change = PANEL_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(target_os = "linux")]
    let auto_running = panel_refresh::auto_refresh_running();
    #[cfg(not(target_os = "linux"))]
    let auto_running = false;
    if change.requested.is_some() || auto_running {
        ctx.request_repaint_after(Duration::from_millis(100));
    }
    change.notice.take()
}

fn panel_change_snapshot() -> (Option<panel_refresh::OdinRefreshRate>, Option<Instant>) {
    let change = PANEL_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(target_os = "linux")]
    let readback_after = match (change.readback_after, panel_refresh::last_auto_refresh_at()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    #[cfg(not(target_os = "linux"))]
    let readback_after = change.readback_after;
    (change.requested, readback_after)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanelRefreshLockReason {
    Pending,
    Unavailable,
    Unverified,
}

fn append_panel_refresh_lock_reason(note: &mut String, reason: PanelRefreshLockReason) {
    // This row is the DSI panel setting. An external mode has its own row
    // and neither its timing nor the saved baseline proves panel Current.
    let panel = match i18n::language() {
        i18n::Lang::English => "Built-in panel",
        i18n::Lang::SimplifiedChinese => "\u{5185}\u{7f6e}\u{5c4f}\u{5e55}",
        i18n::Lang::French => "\u{00c9}cran int\u{00e9}gr\u{00e9}",
        i18n::Lang::Spanish => "Pantalla integrada",
        i18n::Lang::Russian => "\u{0412}\u{0441}\u{0442}\u{0440}\u{043e}\u{0435}\u{043d}\u{043d}\u{044b}\u{0439} \u{044d}\u{043a}\u{0440}\u{0430}\u{043d}",
    };
    let status = match reason {
        PanelRefreshLockReason::Pending => t!("Display update in progress; try again."),
        PanelRefreshLockReason::Unavailable => t!("Unavailable"),
        PanelRefreshLockReason::Unverified => t!("Not verified"),
    };
    note.push_str(&format!("\n{panel}: {status}"));
}

fn panel_refresh_note(calibration: &str, request: Option<panel_refresh::OdinRefreshRate>, live: Option<&str>) -> String {
    let saved = t!("Saved settings");
    let current = t!("Current");
    let live = live.unwrap_or_else(|| t!("Unknown"));
    if let Some(rate) = request {
        format!("{saved} · {calibration}\n{}: {} · {current}: {live}",
            t!("Requested refresh rate"), refresh_rate_label(rate))
    } else {
        format!("{saved} · {calibration}\n{current}: {live}")
    }
}

fn panel_refresh_mismatch_note(
    calibration: &str,
    saved: panel_refresh::OdinRefreshRate,
    live: Option<&str>,
) -> String {
    format!(
        "{}: {} · {calibration}\n{}: {}",
        t!("Saved settings"),
        refresh_rate_label(saved),
        t!("Current"),
        live.unwrap_or_else(|| t!("Unknown")),
    )
}

fn panel_refresh_same_tier_retry_available(
    saved: Option<panel_refresh::OdinRefreshRate>,
    live_mhz: Option<u32>,
    playing: bool,
    managed: bool,
) -> bool {
    let Some(saved) = saved else { return false; };
    let Some(live) = live_mhz.and_then(panel_refresh::OdinRefreshRate::from_mhz) else {
        return false;
    };
    !playing && managed && live != saved
}

fn panel_refresh_resolve_target(
    cur: panel_refresh::OdinRefreshRate,
    next: panel_refresh::OdinRefreshRate,
    live_mhz: Option<u32>,
    playing: bool,
    managed: bool,
    change: ChoiceChange,
) -> Option<panel_refresh::OdinRefreshRate> {
    if next != cur {
        return Some(next);
    }
    (matches!(change, ChoiceChange::Pick(_))
        && panel_refresh_same_tier_retry_available(Some(cur), live_mhz, playing, managed))
        .then_some(next)
}

fn panel_refresh_option_label(
    rate: panel_refresh::OdinRefreshRate,
    saved: Option<panel_refresh::OdinRefreshRate>,
    same_tier_retry: bool,
) -> String {
    let base = refresh_rate_label(rate);
    if same_tier_retry && saved == Some(rate) {
        format!("{base} ({})", t!("Retry"))
    } else {
        base
    }
}

fn panel_refresh_readback_managed() -> bool {
    #[cfg(target_os = "linux")]
    { dock_profile::live_dock_session() }
    #[cfg(not(target_os = "linux"))]
    { false }
}

fn panel_refresh_edit_ready(request: Option<panel_refresh::OdinRefreshRate>, managed: bool, live: Option<&str>) -> bool {
    request.is_none() && (!managed || live.is_some())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PanelRateReview {
    ticket: panel_refresh::SettingsPanelTicket,
    guardian_generation: u64,
    route: (Id, Instant),
}

// Continuous frames of this Display view own unconsumed input. Do not
// carry this presentation lifetime into the already-confirmed async edit.
type RefreshGestureVisit = (egui::ViewportId, u64, u64, u64);
fn refresh_gesture_visit(ctx: &egui::Context, page: u64, since: u64) -> RefreshGestureVisit {
    let frame = ctx.cumulative_frame_nr();
    let viewport = ctx.viewport_id();
    let key = Id::new(("settings-panel-rate-visit", viewport));
    ctx.data_mut(|data| {
        let (old_page, old_since, last, visit) = data.get_temp::<(u64,u64,u64,u64)>(key)
            .unwrap_or((page, since, frame, 1));
        let visit = if old_page == page && old_since == since && frame.saturating_sub(last) <= 1 {
            visit
        } else { visit.wrapping_add(1) };
        data.insert_temp(key, (page, since, frame, visit));
        (viewport, page, since, visit)
    })
}

fn refresh_option_key(rate: panel_refresh::OdinRefreshRate, visit: RefreshGestureVisit, wake: u64, after: Option<Instant>,
    live_mhz: Option<u32>, reviewed: Option<&PanelRateReview>) -> String {
    // Equality of the full ticket is rechecked on activation and by the worker;
    // compact menu identity is never itself a hardware grant.
    format!("panel-refresh:{rate:?}:{visit:?}:{wake}:{after:?}:{live_mhz:?}:{:?}", reviewed.map(Id::new))
}

fn panel_mode_review(ctx: &egui::Context, no_request: bool, readback_after: Option<Instant>)
    -> (Option<u32>, Option<PanelRateReview>, PanelRefreshLockReason) {
    if !no_request { return (None, None, PanelRefreshLockReason::Pending); }
    #[cfg(target_os = "linux")]
    if dock_profile::live_dock_session() {
        let key = Id::unique("display-live-output-snapshot");
        let now = Instant::now();
        let wake = current_wake_epoch();
        let (mhz, review, reason) = ctx.data(|d| {
            if d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY)) == Some(true) {
                return (None, None, PanelRefreshLockReason::Pending);
            }
            let Some(cache) = d.get_temp::<OutputCache>(key) else {
                return (None, None, PanelRefreshLockReason::Unverified);
            };
            let reason = cache.panel_lock_reason(now, wake, readback_after);
            let Some(mhz) = cache.panel_mhz(now, wake, readback_after) else {
                return (None, None, reason);
            };
            let review = cache.panel_ticket.clone().filter(|ticket| ticket.mhz() == mhz)
                .zip(cache.route).map(|(ticket, route)| PanelRateReview {
                    ticket, route, guardian_generation: cache.guardian_generation,
                });
            (Some(mhz), review, reason)
        });
        return (mhz, review.filter(|r| r.ticket.generation_current()), reason);
    }
    let _ = (ctx, no_request, readback_after);
    (None, None, PanelRefreshLockReason::Unverified)
}

// Applying and then saving is a transaction. Do not change the saved baseline
// on an IPC refusal, an unverified readback, or while a game owns the output.
fn spawn_panel_refresh(f: &Frame, rate: panel_refresh::OdinRefreshRate, reviewed: Option<PanelRateReview>,
    managed: bool, wake: u64, after: Option<Instant>) {
    let mut state = PANEL_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    if state.requested.is_some() || f.app.demo { return; }
    let playing = f.app.state.playing.is_some();
    state.requested = Some(rate);
    drop(state);
    f.app._rt.spawn_blocking(move || {
        let result = (|| -> Result<(), String> {
            #[cfg(target_os = "linux")]
            let hardware = !playing && (managed
                || (std::env::var_os("SWAYSOCK").is_none() && std::env::var_os("KDE_FULL_SESSION").is_some()
                    && panel_refresh::probe_live_odin3_refresh_rate().is_some()));
            #[cfg(not(target_os = "linux"))]
            let hardware = false;
            panel_refresh::apply_and_persist_settings_refresh(
                panel_refresh::PanelRefreshScope::Global,
                panel_refresh::PanelRefreshRequest::Explicit(rate), hardware,
                reviewed.as_ref().map(|r| &r.ticket),
                || {
                    if current_wake_epoch() != wake || panel_change_snapshot().1 != after
                        || panel_refresh_readback_managed() != managed { return false; }
                    #[cfg(target_os = "linux")]
                    if (managed && reviewed.as_ref().is_none_or(|r| !r.ticket.generation_current()
                        || dock_profile::mode_snapshot().generation != r.guardian_generation))
                        || (hardware && client::pads::active_game_app_id() != 0) { return false; }
                    true
                },
            ).map(|_| ()).map_err(|err| err.to_string())
        })();
        let mut state = PANEL_CHANGE.lock().unwrap_or_else(|e| e.into_inner());
        state.requested = None;
        state.readback_after = Some(Instant::now());
        state.notice = result.err();
    });
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Default)]
struct OutputCache {
    route: Option<(Id, Instant)>,
    guardian_generation: u64,
    panel_ticket: Option<panel_refresh::SettingsPanelTicket>,
    // A successful reply can positively exclude an active built-in panel.
    // Missing/failed/malformed evidence must never count as absence.
    panel_absent: bool,
    // The first confirmed scan binds the guardian generation to the actual
    // compositor identity. Missing scans revoke availability, not that binding.
    external_identity: Option<(u64, display_ergonomics::live_output::Identity)>,
    external_verified: bool,
    external_epoch: u64,
    pending: bool,
    at: Option<Instant>,
    began: Option<Instant>,
    wake_epoch: u64,
    outputs: Vec<display_ergonomics::live_output::Output>,
    confirmed_modes: Vec<display_ergonomics::live_output::Identity>,
    notice: Option<String>,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct OutputObservation {
    at: Instant,
    began: Instant,
    wake_epoch: u64,
}

#[cfg(any(test, target_os = "linux"))]
fn output_route_key(generation: u64, connector: &str, unavailable: bool, mode: Option<(u32, u32, u32)>) -> Id {
    Id::new((generation, connector, unavailable, mode))
}

#[cfg(any(test, target_os = "linux"))]
fn raw_panel_absent(raw: Option<&serde_json::Value>) -> bool {
    let Some(rows) = raw.and_then(|raw| raw.as_array()).filter(|rows| !rows.is_empty()) else {
        return false;
    };
    if rows.iter().any(|row| row.get("name").and_then(|v| v.as_str()).is_none_or(str::is_empty)) {
        return false;
    }
    let mut panels = rows.iter().filter(|row| row.get("name").and_then(|v| v.as_str()) == Some("DSI-1"));
    let Some(panel) = panels.next() else { return true; };
    panels.next().is_none() && (panel.get("active").and_then(|v| v.as_bool()) == Some(false)
        || panel.get("power").and_then(|v| v.as_bool()) == Some(false))
}

#[cfg(any(test, target_os = "linux"))]
impl OutputCache {
    fn observe_route(&mut self, mode: &dock_profile::ModeSnapshot, now: Instant, wake: u64, after: Option<Instant>) {
        // Ignore countdown and detail text. A replacement can have exactly
        // the same connector and timing, but belongs to another generation.
        let route = output_route_key(mode.generation, &mode.connector,
            mode.phase == dock_profile::ModePhase::Unavailable,
            mode.current.map(|m| (m.width, m.height, m.mhz)));
        if !self.route.is_some_and(|(prior, _)| prior == route) {
            self.route = Some((route, now));
            self.guardian_generation = mode.generation;
            self.panel_ticket = None;
            self.panel_absent = false;
            self.at = None;
            self.outputs.clear();
            self.confirmed_modes.clear();
        }
        if mode.generation != 0
            && self.external_identity.as_ref().is_some_and(|(old, _)| *old != mode.generation)
        {
            self.external_identity = None;
        }
        let seen = self.last_completed_observation(now, wake, after)
            .and_then(|_| self.exact_external_output(mode))
            .map(|output| output.id.clone());
        if let Some(identity) = seen.as_ref()
            && self.external_identity.is_none()
        {
            self.external_identity = Some((mode.generation, identity.clone()));
        }
        let verified = seen.is_some_and(|id| self.external_identity.as_ref()
            .is_some_and(|(generation, expected)| *generation == mode.generation && id == *expected));
        if self.external_verified != verified {
            self.external_verified = verified;
            self.external_epoch = self.external_epoch.wrapping_add(1);
        }
    }

    fn exact_external_output(&self, mode: &dock_profile::ModeSnapshot)
        -> Option<&display_ergonomics::live_output::Output>
    {
        if !observed_external_mode(mode) { return None; }
        let current = mode.current?;
        let physical = Some((current.width, current.height, current.mhz));
        let expected = output_route_key(mode.generation, &mode.connector, false, physical);
        let (route, changed) = self.route?;
        if route != expected || self.began? < changed { return None; }
        let mut outputs = self.outputs.iter()
            .filter(|output| dock_profile::is_external_connector_name(&output.id.0));
        let output = outputs.next()?;
        (outputs.next().is_none() && output.id.0 == mode.connector && output.mode == physical
            && self.confirmed_modes.contains(&output.id)).then_some(output)
    }

    fn external_mode_scope(&self, mode: &dock_profile::ModeSnapshot, now: Instant,
        wake: u64, after: Option<Instant>) -> Option<Id>
    {
        self.last_completed_observation(now, wake, after)?;
        let output = self.exact_external_output(mode)?;
        let (generation, id) = self.external_identity.as_ref()?;
        (self.external_verified && *generation == mode.generation && id == &output.id)
            .then(|| Id::new(("external-mode", self.external_epoch, wake, after, generation,
                &id.0, &id.1, output.mode)))
    }

    fn panel_lock_reason(&self, now: Instant, wake: u64, after: Option<Instant>) -> PanelRefreshLockReason {
        if self.pending { PanelRefreshLockReason::Pending }
        else if self.panel_absent && self.observation(now, wake, after).is_some() {
            PanelRefreshLockReason::Unavailable
        } else {
            PanelRefreshLockReason::Unverified
        }
    }

    fn panel_mhz(&self, now: Instant, wake: u64, after: Option<Instant>) -> Option<u32> {
        if self.panel_absent { return None; }
        self.observation(now, wake, after)?;
        let panel = self.confirmed_modes.iter().find(|id| id.0 == "DSI-1")?;
        let (_, _, mhz) = self.matching_output(panel)?.mode?;
        Some(mhz)
    }

    #[cfg(test)]
    fn panel_label(&self, now: Instant, wake: u64, after: Option<Instant>) -> Option<String> {
        self.panel_mhz(now, wake, after)
            .map(|mhz| format!("{:.3} Hz", f64::from(mhz) / 1000.0))
    }

    fn observation(&self, now: Instant, wake_epoch: u64, readback_after: Option<Instant>) -> Option<OutputObservation> {
        if self.pending { return None; }
        self.last_completed_observation(now, wake_epoch, readback_after)
    }

    fn last_completed_observation(&self, now: Instant, wake_epoch: u64,
        readback_after: Option<Instant>) -> Option<OutputObservation> {
        let (at, began) = (self.at?, self.began?);
        (self.wake_epoch == wake_epoch && began <= at
            && now.checked_duration_since(at).is_some_and(|age| age <= Duration::from_secs(6))
            && readback_after.is_none_or(|after| began >= after))
            .then_some(OutputObservation { at, began, wake_epoch })
    }

    fn matching_output(&self, id: &display_ergonomics::live_output::Identity)
        -> Option<&display_ergonomics::live_output::Output>
    {
        // A name alone is not a persistent external target. Do not accept a
        // duplicate connector, even if one entry matched the old receipt.
        if id.0 != "DSI-1" && !id.stable_external() { return None; }
        let mut matching = self.outputs.iter().filter(|output| output.id.0 == id.0);
        let output = matching.next()?;
        (&output.id == id && matching.next().is_none() && output.mode.is_some()).then_some(output)
    }

    fn accepts(&self, change: &OutputPropertyEdit, now: Instant, wake_epoch: u64, readback_after: Option<Instant>) -> bool {
        use display_ergonomics::live_output::{Property, ROTATIONS};
        if self.observation(now, wake_epoch, readback_after) != Some(change.observation) { return false; }
        let Some(output) = self.matching_output(&change.id) else { return false; };
        if output.mode != Some(change.mode) || change.old.read(output) != Some(change.old) { return false; }
        match (change.old, change.new) {
            (Property::Rotation(_), Property::Rotation(next)) => ROTATIONS.contains(&next),
            (Property::Vrr(_), Property::Vrr(_)) => output.vrr_capable,
            _ => false,
        }
    }
}

#[cfg(any(test, target_os = "linux"))]
struct OutputPropertyEdit {
    observation: OutputObservation,
    id: display_ergonomics::live_output::Identity,
    mode: (u32, u32, u32),
    old: display_ergonomics::live_output::Property,
    new: display_ergonomics::live_output::Property,
}

#[cfg(target_os = "linux")]
fn sample_outputs(f: &Frame, ctx: &egui::Context, change: Option<OutputPropertyEdit>) {
    use display_ergonomics::live_output;
    let key = Id::unique("display-live-output-snapshot");
    let began = Instant::now();
    let wake_epoch = current_wake_epoch();
    let (panel_request, readback_after) = panel_change_snapshot();
    let start = ctx.data_mut(|d| {
        // Keep output snapshots and explicit VRR/rotation changes outside the
        // image policy's apply/readback window.
        if d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY)) == Some(true) {
            return false;
        }
        let cache = d.get_temp_mut_or_default::<OutputCache>(key);
        if change.as_ref().is_some_and(|edit| panel_request.is_some()
            || !cache.accepts(edit, began, wake_epoch, readback_after)) { return false; }
        if cache.pending || (change.is_none() && cache.wake_epoch == wake_epoch
            && cache.at.is_some_and(|t| t.elapsed() < Duration::from_secs(5))
            && readback_after.is_none_or(|after| cache.began.is_some_and(|sample| sample >= after)))
        {
            return false;
        }
        cache.pending = true;
        true
    });
    if !start {
        if change.is_some() { f_busy_notice(ctx); }
        return;
    }
    let ctx = ctx.clone();
    f.app._rt.spawn_blocking(move || {
        let notice = change.and_then(|edit| {
            // The worker may have been queued before a wake or panel request.
            // Keep the original backend identity/property CAS and rollback.
            if current_wake_epoch() != edit.observation.wake_epoch
                || panel_change_snapshot() != (None, readback_after)
                || !dock_profile::live_dock_session() {
                return Some(t!("Display update in progress; try again.").to_owned());
            }
            live_output::apply(&edit.id,edit.old,edit.new).err().map(str::to_owned)
        });
        let socket = panel_refresh::settings_panel_sample_start();
        let raw = dock_profile::sway_outputs().ok();
        panel_refresh::observe_panel_outputs_background(raw.as_ref());
        let panel_ticket = raw.as_ref().and_then(|rows| panel_refresh::capture_settings_panel(rows, socket));
        let panel_absent = raw_panel_absent(raw.as_ref());
        let (outputs, confirmed_modes) = raw.as_ref().map(live_output::settings_outputs).unwrap_or_default();
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<OutputCache>(key);
            cache.pending = false;
            cache.notice = notice;
            // Never publish an in-flight sample across a route change.
            if cache.route.is_some_and(|(_, changed)| began < changed) { return; }
            cache.at = Some(Instant::now());
            cache.began = Some(began);
            cache.wake_epoch = wake_epoch;
            cache.panel_ticket = panel_ticket;
            cache.panel_absent = panel_absent;
            cache.outputs = outputs;
            cache.confirmed_modes = confirmed_modes;
        });
        ctx.request_repaint();
    });
}

#[cfg(target_os = "linux")]
fn f_busy_notice(ctx: &egui::Context) {
    ctx.data_mut(|d|d.insert_temp(Id::unique("display-live-busy-notice"),true));
    ctx.request_repaint();
}

#[cfg(target_os = "linux")]
fn live_output_rows(rows: &mut Vec<Row>, f: &mut Frame, ctx: &egui::Context) {
    use display_ergonomics::live_output::{Property,ROTATIONS};
    if ctx.data_mut(|d| d.remove_temp::<bool>(Id::unique("display-live-busy-notice"))).unwrap_or(false) {
        f.actions.push(Action::Toast(t!("Display update in progress; try again.").into()));
    }
    let key=Id::unique("display-live-output-snapshot");
    let now=Instant::now();
    let wake_epoch=current_wake_epoch();
    let (panel_request, readback_after)=panel_change_snapshot();
    let cache=ctx.data_mut(|d| {
        let cache=d.get_temp_mut_or_default::<OutputCache>(key);
        if let Some(notice)=cache.notice.take() { f.actions.push(Action::Toast(notice)); }
        cache.clone()
    });
    let policy_busy=ctx.data(|d|d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY)))==Some(true);
    let observation=(!policy_busy && panel_request.is_none()).then(||
        cache.observation(now,wake_epoch,readback_after)).flatten();
    for output in cache.outputs.iter().cloned() {
        let id=output.id;
        let name=&id.0;
        let mode=output.mode.map(|(w,h,r)|format!("{w} × {h} @ {:.3} Hz",f64::from(r)/1000.0))
            .unwrap_or_else(||t!("Unknown").to_owned());
        let scale=output.scale.map(|s|format!("{s:.2}×")).unwrap_or_else(||t!("Unknown").to_owned());
        let receipt=observation.zip(cache.matching_output(&id).and_then(|out|out.mode));
        let verified=receipt.is_some();
        let note=if verified { "" } else if cache.pending || policy_busy || panel_request.is_some() {
            t!("Display update in progress; try again.")
        } else { t!("Not verified") };
        let info=if verified && cache.confirmed_modes.contains(&id) {
            format!("{mode} · {scale}")
        } else {
            format!("{} ({})", t!("Unknown"), t!("Not verified"))
        };
        rows.push(Row::Info{label:format!("{name} · {}",t!("Display")),value:info});
        if let Some(old)=output.rotation {
            let at=ROTATIONS.iter().position(|v|*v==old).unwrap_or(0);
            let step=if let Some((observation,mode))=receipt {
                let target=id.clone();
                let options=ROTATIONS.map(|label|(
                    format!("output-rotation:{target:?}:{observation:?}:{mode:?}:{label}"),
                    label.to_owned(),
                ));
                keyed_menu_step(options, Some(at), move |_,f,ctx,change| {
                    let new=change.item(&ROTATIONS,old);
                    sample_outputs(f,ctx,Some(OutputPropertyEdit{observation,id:target,mode,
                        old:Property::Rotation(old),new:Property::Rotation(new)}));
                })
            } else { step_act(|_,_,_,_|{}) };
            rows.push(choice(format!("disp-rotation-{name}"), &format!("{name} · {}",t!("Rotation")), note, old.to_owned(),
                !verified || at==0, !verified || at+1==ROTATIONS.len(), step));
        }
        if let Some(old)=output.vrr.filter(|_|output.vrr_capable) {
            let apply=if let Some((observation,mode))=receipt {
                let target=id.clone();
                act(move |_,f,ctx|sample_outputs(f,ctx,Some(OutputPropertyEdit{observation,id:target,mode,
                    old:Property::Vrr(old),new:Property::Vrr(!old)})))
            } else { act(|_,_,_|{}) };
            rows.push(toggle_enabled(format!("disp-vrr-{name}"), &format!("{name} · VRR"), note, old, verified, apply));
        } else {
            let value=match output.vrr { Some(false)=>t!("Off"), Some(true)=>t!("On"), None=>t!("Unknown") };
            rows.push(Row::Info{label:format!("{name} · VRR"),value:if verified {value.into()} else {
                format!("{value} ({})",t!("Not verified"))
            }});
        }
    }
}

#[cfg(target_os = "linux")]
const IMAGE_POLICY_BUSY: &str = "w08-image-policy-busy";

#[cfg(target_os = "linux")]
const IMAGE_MANUAL_BASELINES: &str = "w08-image-policy-manual-baselines";

#[cfg(any(test, target_os = "linux"))]
const DOCK_SCALE_RESTORE_KEY: &str = "disp-dock-scale-restore";

#[cfg(target_os = "linux")]
type ImageManualBaselines = Vec<(
    display_ergonomics::live_output::Identity,
    dock_profile::DockReceipt,
    dock_profile::ScalingMode,
)>;

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone)]
struct ImageModeEdit {
    previous: dock_profile::ActiveOutputPlan,
    observed: display_ergonomics::live_output::Output,
    observation: OutputObservation,
    readback_after: Option<Instant>,
    receipt: dock_profile::DockReceipt,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone)]
struct ImageDriftEdit {
    drift: dock_profile::ObservedScaleDrift,
    observed: display_ergonomics::live_output::Output,
    observation: OutputObservation,
    readback_after: Option<Instant>,
    receipt: dock_profile::DockReceipt,
    external_scope: Id,
    viewport: egui::ViewportId,
    visit: u64,
    rendered_frame: u64,
}

#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy)]
struct DriftInputCheck<'a> {
    demo: bool,
    exiting: bool,
    will_discard: bool,
    focused: bool,
    in_settings_display: bool,
    in_game: bool,
    live_session: bool,
    mode_preview_pending: bool,
    viewport: egui::ViewportId,
    visit: u64,
    frame: u64,
    panel_change: (Option<panel_refresh::OdinRefreshRate>, Option<Instant>),
    now: Instant,
    wake: u64,
    mode_snapshot: &'a dock_profile::ModeSnapshot,
    receipt: &'a dock_profile::DockReceipt,
    cache: Option<&'a OutputCache>,
}

fn image_scale_label() -> &'static str {
    t!("Automatically Scale Image (external display)")
}

fn unavailable_image_scale_row(reason: &str) -> Row {
    toggle_enabled("disp-auto-image-scale", image_scale_label(),
        reason, false, false, act(|_, _, _| {}))
}

#[cfg(any(test, target_os = "linux"))]
fn image_route_confirmed(plan: &dock_profile::ActiveOutputPlan, receipt: &dock_profile::DockReceipt) -> bool {
    plan.managed_image_connector().is_some()
        && receipt.requested.as_ref() == Some(plan)
        && receipt.detail.strip_prefix(plan.connector_id.as_str()).is_some_and(|tail| tail.starts_with(':'))
        && !saved_display::dock_save_failed(&receipt.detail)
}

#[cfg(any(test, target_os = "linux"))]
fn verified_image_scale<'a>(
    plan: &dock_profile::ActiveOutputPlan, receipt: &dock_profile::DockReceipt,
    cache: &'a OutputCache, now: Instant, wake: u64, readback_after: Option<Instant>,
    paint_last_completed: bool,
) -> Option<(OutputObservation, &'a display_ergonomics::live_output::Output, f64)> {
    if !image_route_confirmed(plan, receipt) || !receipt.same_image_scope(receipt) { return None; }
    let connector = plan.managed_image_connector()?;
    // A periodic read may retain the last verified paint value (disabled).
    // Only the nonpending observation can admit an edit.
    let observation = if paint_last_completed {
        cache.last_completed_observation(now, wake, readback_after)?
    } else {
        cache.observation(now, wake, readback_after)?
    };
    let id = &cache.outputs.iter().find(|out| out.id.0 == connector)?.id;
    let output = cache.matching_output(id)?;
    let generation = receipt.image_output_generation(output)?;
    // A fresh timestamp alone cannot join the prior route's sample to a
    // new receipt in the frame that observes a same-label reconnect.
    if !cache.route.is_some_and(|(route, changed)| {
        route == output_route_key(generation, connector, false, output.mode) && observation.began >= changed
    }) { return None; }
    Some((observation, output, output.image_scale_for(plan)?))
}

/// Separate verified readback for a drifted external display scale. Strictly
/// disjoint from `verified_image_scale`: requires `receipt.requested.is_none()`,
/// a known filter, an exact 24.8-representable observed scale, a unique
/// authenticated powered external head in the current generation, and at least
/// one reachable same-filter choice.
#[cfg(any(test, target_os = "linux"))]
fn verified_image_scale_drift<'a>(
    plan: &dock_profile::ActiveOutputPlan,
    receipt: &dock_profile::DockReceipt,
    cache: &'a OutputCache,
    now: Instant,
    wake: u64,
    readback_after: Option<Instant>,
    paint_last_completed: bool,
) -> Option<(
    OutputObservation,
    &'a display_ergonomics::live_output::Output,
    dock_profile::ObservedScaleDrift,
)> {
    if receipt.requested.is_some() || !receipt.same_image_scope(receipt) {
        return None;
    }
    let drift = receipt.observed_scale_drift()?;
    if &drift.saved_plan != plan {
        return None;
    }
    let connector = plan.managed_image_connector()?;
    let observation = if paint_last_completed {
        cache.last_completed_observation(now, wake, readback_after)?
    } else {
        cache.observation(now, wake, readback_after)?
    };
    let id = &cache.outputs.iter().find(|out| out.id.0 == connector)?.id;
    let output = cache.matching_output(id)?;
    if !cache.confirmed_modes.contains(&output.id) {
        return None;
    }
    let generation = receipt.image_output_generation(output)?;
    if !cache.route.is_some_and(|(route, changed)| {
        route == output_route_key(generation, connector, false, output.mode)
            && observation.began >= changed
    }) {
        return None;
    }
    let observed_scale = output.scale?;
    if dock_profile::exact_representable_scale_256(observed_scale)
        != dock_profile::exact_representable_scale_256(drift.observed_scale)
        || output.scale_filter != Some(drift.observed_filter)
        || output.image_scale_for(plan).is_some()
    {
        return None;
    }
    if dock_profile::managed_drift_scale_choices(drift).is_empty() {
        return None;
    }
    Some((observation, output, drift.clone()))
}

#[cfg(any(test, target_os = "linux"))]
fn admit_drift_image_edit(
    edit: &ImageDriftEdit,
    next: dock_profile::ScalingMode,
    live: DriftInputCheck<'_>,
) -> bool {
    if !display_inputs_admitted(live.demo, live.exiting, live.will_discard, live.focused)
        || !live.in_settings_display
        || live.in_game
        || !live.live_session
        || live.mode_preview_pending
        || live.viewport != edit.viewport
        || live.visit != edit.visit
        || live.frame != edit.rendered_frame
        || live.panel_change != (None, edit.readback_after)
        || !edit.receipt.same_image_scope(live.receipt)
        || live.receipt.requested.is_some()
        || live.receipt.observed_scale_drift() != Some(&edit.drift)
        || !dock_profile::managed_drift_scale_choices(&edit.drift).contains(&next)
    {
        return false;
    }
    let Some(cache) = live.cache else { return false; };
    if cache.external_mode_scope(live.mode_snapshot, live.now, live.wake, edit.readback_after)
        != Some(edit.external_scope)
    {
        return false;
    }
    verified_image_scale_drift(
        &edit.drift.saved_plan,
        live.receipt,
        cache,
        live.now,
        live.wake,
        edit.readback_after,
        false,
    )
    .is_some_and(|(sample, output, _)| {
        sample == edit.observation && output.same_image_as(&edit.observed)
    })
}

#[cfg(any(test, target_os = "linux"))]
fn drift_scale_note(drift: &dock_profile::ObservedScaleDrift, busy: bool) -> String {
    if busy {
        format!(
            "{} · {}: {:.2}× · {}: {}",
            t!("Pending"),
            t!("Current"),
            drift.observed_scale,
            t!("Saved settings"),
            dock_scaling_label(drift.saved_plan.scaling),
        )
    } else {
        format!(
            "{}: {:.2}× · {}: {}",
            t!("Current"),
            drift.observed_scale,
            t!("Saved settings"),
            dock_scaling_label(drift.saved_plan.scaling),
        )
    }
}

#[cfg(any(test, target_os = "linux"))]
fn drift_restore_button_label(saved: dock_profile::ScalingMode, wanted_scale: f64) -> String {
    format!("{} · {} ({:.2}×)", t!("Restore"), dock_scaling_label(saved), wanted_scale)
}

#[cfg(any(test, target_os = "linux"))]
fn image_scale_unavailable_reason(
    plan: &dock_profile::ActiveOutputPlan, cache: Option<&OutputCache>,
    now: Instant, wake: u64, readback_after: Option<Instant>, busy: bool,
) -> &'static str {
    // A positively fresh active-output observation is needed before telling
    // an undocked user to connect an external display. A cached dock plan
    // or a failed/empty read is not proof that no monitor is connected.
    if matches!(plan.mode_state, dock_profile::DockMode::Handheld)
        && cache.is_some_and(|cache| cache.last_completed_observation(now, wake, readback_after).is_some()
            && cache.outputs.iter().any(|o| o.id.0 == dock_profile::HANDHELD_CONNECTOR && o.mode.is_some())
            && !cache.outputs.iter().any(|o| dock_profile::is_external_connector_name(&o.id.0)))
    {
        return t!("Connect or activate an external display.");
    }
    if busy { return t!("Display update in progress; try again."); }
    t!("External display scale not confirmed")
}

fn dock_scaling_row(plan: &dock_profile::ActiveOutputPlan, visit: u64, f: &Frame, ctx: &egui::Context) -> Row {
    use dock_profile::ScalingMode;
    #[cfg(target_os = "linux")]
    if !f.app.demo && dock_profile::live_dock_session() {
        return managed_scaling_row(plan, visit, ctx);
    }
    let _ = (visit, f, ctx);
    let current = plan.scaling;
    let index = ScalingMode::ALL.iter().position(|&mode| mode == current).unwrap_or(0);
    choice("disp-dock-scaling", t!("Display Scaling Mode"),
        &format!("{} ({})", t!("Saved settings"), plan.connector_id),
        dock_scaling_label(current).to_owned(), index == 0, index + 1 == ScalingMode::ALL.len(),
        menu_step(ScalingMode::ALL.iter().copied().map(dock_scaling_label), Some(index), move |bp, f, _, change| {
            if f.app.demo || display_mode_preview_pending(bp) { return; }
            #[cfg(target_os = "linux")]
            if dock_profile::live_dock_session() { return; } // no cached-profile fallback
            let next = change.item(&ScalingMode::ALL, current);
            if next == current { return; }
            let dock = bp.settings.dock_machine.get_or_insert_with(dock_profile::DockStateMachine::load_from_disk);
            match saved_display::commit(dock, |candidate| {
                candidate.set_active_scaling(next);
                candidate.save_to_disk()
            }) {
                Ok(()) => bp.settings.dock_revision = bp.settings.dock_revision.wrapping_add(1),
                Err(error) => display_save_error(f.actions, t!("Could not save the dock display profile."), error),
            }
        }))
}

#[cfg(any(test, target_os = "linux"))]
enum ImageScalePaint {
    Confirmed {
        image: ImageModeEdit,
        scale: f64,
    },
    Drift {
        edit: ImageDriftEdit,
        choices: Vec<dock_profile::ScalingMode>,
    },
}

#[cfg(any(test, target_os = "linux"))]
struct ImageScaleRowState {
    cache: Option<OutputCache>,
    readback_after: Option<Instant>,
    busy: bool,
    paint: Option<ImageScalePaint>,
}

#[cfg(any(test, target_os = "linux"))]
fn image_scale_row_state_from(
    plan: &dock_profile::ActiveOutputPlan,
    cache: Option<OutputCache>,
    mode: &dock_profile::ModeSnapshot,
    receipt: &dock_profile::DockReceipt,
    readback_after: Option<Instant>,
    busy: bool,
    now: Instant,
    wake: u64,
    viewport: egui::ViewportId,
    visit: u64,
    rendered_frame: u64,
) -> ImageScaleRowState {
    let paint = cache.as_ref().and_then(|cache| {
        let external_scope = cache.external_mode_scope(mode, now, wake, readback_after)?;
        if let Some((observation, observed, scale)) =
            verified_image_scale(plan, receipt, cache, now, wake, readback_after, busy)
        {
            return Some(ImageScalePaint::Confirmed {
                image: ImageModeEdit {
                    previous: plan.clone(),
                    observed: observed.clone(),
                    observation,
                    readback_after,
                    receipt: receipt.clone(),
                },
                scale,
            });
        }
        let (observation, observed, drift) =
            verified_image_scale_drift(plan, receipt, cache, now, wake, readback_after, busy)?;
        let choices = dock_profile::managed_drift_scale_choices(&drift);
        (!choices.is_empty()).then(|| ImageScalePaint::Drift {
            edit: ImageDriftEdit {
                drift,
                observed: observed.clone(),
                observation,
                readback_after,
                receipt: receipt.clone(),
                external_scope,
                viewport,
                visit,
                rendered_frame,
            },
            choices,
        })
    });
    ImageScaleRowState { cache, readback_after, busy, paint }
}

#[cfg(target_os = "linux")]
fn image_scale_row_state(plan: &dock_profile::ActiveOutputPlan, visit: u64, ctx: &egui::Context) -> ImageScaleRowState {
    let cache = ctx.data(|d| d.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot")));
    let (panel_request, readback_after) = panel_change_snapshot();
    let busy = panel_request.is_some()
        || ctx.data(|d| d.get_temp::<bool>(Id::unique(IMAGE_POLICY_BUSY))) == Some(true)
        || cache.as_ref().is_some_and(|cache| cache.pending);
    let receipt = dock_profile::dock_receipt();
    let mode = dock_profile::mode_snapshot();
    image_scale_row_state_from(
        plan,
        cache,
        &mode,
        &receipt,
        readback_after,
        busy,
        Instant::now(),
        current_wake_epoch(),
        ctx.viewport_id(),
        visit,
        ctx.cumulative_frame_nr(),
    )
}

#[cfg(any(test, target_os = "linux"))]
fn managed_scaling_row_from_state(
    plan: &dock_profile::ActiveOutputPlan,
    state: ImageScaleRowState,
    now: Instant,
    wake: u64,
    on_confirmed: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, &ImageModeEdit, dock_profile::ScalingMode) + 'static,
    on_drift: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, &ImageDriftEdit, dock_profile::ScalingMode) + 'static,
) -> Row {
    match state.paint {
        Some(ImageScalePaint::Confirmed { image, .. }) if !state.busy => {
            let current = image.previous.scaling;
            let choices = dock_profile::managed_scale_choices(&image.previous);
            let index = choices.iter().position(|&mode| mode == current).unwrap_or(0);
            let generation = image.receipt.image_output_generation(&image.observed);
            // Stable labels are not stable option identities across a hot reconnect.
            let scope = Id::new((generation, &image.observed.id.0, &image.observed.id.1, image.observed.mode,
                image.observed.scale.map(f64::to_bits), format!("{:?}", image.observed.scale_filter), current));
            let options: Vec<_> = choices.iter().copied().map(|mode|
                (format!("dock-scale:{scope:?}:{mode:?}"), dock_scaling_label(mode).to_owned())).collect();
            choice("disp-dock-scaling", t!("Display Scaling Mode"),
                &format!("{} ({})", t!("Saved settings"), image.previous.connector_id),
                dock_scaling_label(current).to_owned(), index == 0, index + 1 == choices.len(),
                keyed_menu_step(options, Some(index), move |bp, f, ctx, change| {
                    let next = change.item(&choices, current);
                    on_confirmed(bp, f, ctx, &image, next);
                }))
        }
        Some(ImageScalePaint::Drift { edit, choices }) => {
            let note = drift_scale_note(&edit.drift, state.busy);
            let value = format!("{:.2}×", edit.drift.observed_scale);
            if state.busy {
                return choice("disp-dock-scaling", t!("Display Scaling Mode"),
                    &note, value, true, true, step_act(|_, _, _, _| {}));
            }
            let saved = edit.drift.saved_plan.scaling;
            let generation = edit.receipt.image_output_generation(&edit.observed);
            let scope = Id::new((
                ("drift", edit.external_scope, generation, &edit.observed.id.0, &edit.observed.id.1),
                (
                    edit.observed.mode,
                    edit.observed.scale.map(f64::to_bits),
                    format!("{:?}", edit.observed.scale_filter),
                    saved,
                    edit.drift.saved_plan.display_mode,
                    &edit.drift.saved_plan.audio_sink,
                    edit.drift.saved_plan.auto_hdr_preserved,
                    edit.viewport,
                    edit.visit,
                    // Stable across paints of this reviewed display; route_row
                    // installs a fresh action with its own rendered_frame.
                    // Including the frame here invalidates every open menu.
                ),
            ));
            let options: Vec<_> = choices.iter().copied().map(|mode| {
                let label = if mode == saved {
                    format!("{} ({})", t!("Restore"), dock_scaling_label(mode))
                } else {
                    dock_scaling_label(mode).to_owned()
                };
                (format!("dock-scale-drift:{scope:?}:{mode:?}"), label)
            }).collect();
            // No choice currently matches the live drifted scale (`selected = None`),
            // so both restoring the saved tier and picking another same-filter option remain selectable.
            choice("disp-dock-scaling", t!("Display Scaling Mode"),
                &note, value, false, false,
                keyed_menu_step(options, None, move |bp, f, ctx, change| {
                    let ChoiceChange::Pick(idx) = change else { return; };
                    let Some(&next) = choices.get(idx) else { return; };
                    on_drift(bp, f, ctx, &edit, next);
                }))
        }
        _ => choice("disp-dock-scaling", t!("Display Scaling Mode"),
            image_scale_unavailable_reason(plan, state.cache.as_ref(), now, wake, state.readback_after, state.busy),
            t!("Unknown").to_owned(), true, true, step_act(|_, _, _, _| {})),
    }
}

#[cfg(any(test, target_os = "linux"))]
fn dock_scale_restore_row_from_state(
    state: ImageScaleRowState,
    on_drift: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, &ImageDriftEdit, dock_profile::ScalingMode) + 'static,
) -> Option<Row> {
    if state.busy { return None; }
    let Some(ImageScalePaint::Drift { edit, choices }) = state.paint else { return None; };
    let saved = edit.drift.saved_plan.scaling;
    if !choices.contains(&saved) { return None; }
    let wanted_scale = dock_profile::planned_scale_factor(&edit.drift.saved_plan)?;
    let label = drift_restore_button_label(saved, wanted_scale);
    Some(action_row(
        DOCK_SCALE_RESTORE_KEY,
        icons::RESTORE,
        &label,
        act(move |bp, f, ctx| on_drift(bp, f, ctx, &edit, saved)),
    ))
}

#[cfg(target_os = "linux")]
fn managed_scaling_row(plan: &dock_profile::ActiveOutputPlan, visit: u64, ctx: &egui::Context) -> Row {
    let state = image_scale_row_state(plan, visit, ctx);
    managed_scaling_row_from_state(
        plan,
        state,
        Instant::now(),
        current_wake_epoch(),
        |bp, f, ctx, image, next| queue_scoped_image_edit(bp, f, ctx, image, next),
        |bp, f, ctx, edit, next| queue_scoped_drift_image_edit(bp, f, ctx, edit, next),
    )
}

#[cfg(target_os = "linux")]
fn dock_scale_restore_row(
    plan: &dock_profile::ActiveOutputPlan,
    visit: u64,
    f: &Frame,
    ctx: &egui::Context,
) -> Option<Row> {
    if f.app.demo { return None; }
    let state = image_scale_row_state(plan, visit, ctx);
    dock_scale_restore_row_from_state(state, |bp, f, ctx, edit, next| {
        queue_scoped_drift_image_edit(bp, f, ctx, edit, next)
    })
}

#[cfg(any(test, target_os = "linux"))]
fn automatic_image_row_from_state(
    plan: &dock_profile::ActiveOutputPlan,
    state: ImageScaleRowState,
    saved_manual: Option<dock_profile::ScalingMode>,
    demo: bool,
    now: Instant,
    wake: u64,
    on_confirmed: impl FnOnce(&mut BigPicture, &mut Frame, &egui::Context, &ImageModeEdit, dock_profile::ScalingMode) + 'static,
) -> Row {
    use dock_profile::ScalingMode;
    match state.paint {
        Some(ImageScalePaint::Confirmed { image, scale }) => {
            let busy = state.busy;
            let automatic = plan.scaling == ScalingMode::Auto;
            let next = if automatic { saved_manual.unwrap_or(ScalingMode::Native) } else { ScalingMode::Auto };
            let note = if busy {
                t!("Display update in progress; try again.").to_owned()
            } else {
                let mut note = t!("Sway scale: {scale}×.", scale = format!("{scale:.2}"));
                if image.observed.scale_filter.is_none() {
                    note.push(' ');
                    note.push_str(t!("Filter readback unavailable."));
                }
                if automatic {
                    note.push(' ');
                    note.push_str(&t!("Turning off selects {mode}.", mode = dock_scaling_label(next)));
                }
                note
            };
            toggle_enabled("disp-auto-image-scale", image_scale_label(), &note, automatic, !busy && !demo,
                act(move |bp, f, ctx| on_confirmed(bp, f, ctx, &image, next)))
        }
        Some(ImageScalePaint::Drift { edit, .. }) => {
            // Do not falsely toggle Auto across a drifted/mismatched external scale.
            // Keep Current vs Saved vs Pending explicit here while recovery runs via
            // Display Scaling Mode / Restore.
            let note = drift_scale_note(&edit.drift, state.busy);
            toggle_enabled("disp-auto-image-scale", image_scale_label(), &note, false, false, act(|_, _, _| {}))
        }
        None => unavailable_image_scale_row(image_scale_unavailable_reason(
            plan, state.cache.as_ref(), now, wake, state.readback_after, state.busy)),
    }
}

#[cfg(target_os = "linux")]
fn automatic_image_row(plan: &dock_profile::ActiveOutputPlan, f: &Frame, ctx: &egui::Context) -> Row {
    let state = image_scale_row_state(plan, 0, ctx);
    let saved_manual = match &state.paint {
        Some(ImageScalePaint::Confirmed { image, .. }) => {
            ctx.data(|d| d.get_temp::<ImageManualBaselines>(Id::unique(IMAGE_MANUAL_BASELINES)))
                .and_then(|entries| entries.into_iter().find(|(id, scope, _)|
                    id == &image.observed.id && scope.same_image_scope(&image.receipt)))
                .map(|(_, _, mode)| mode)
        }
        _ => None,
    };
    automatic_image_row_from_state(
        plan,
        state,
        saved_manual,
        f.app.demo,
        Instant::now(),
        current_wake_epoch(),
        |bp, f, ctx, image, next| queue_scoped_image_edit(bp, f, ctx, image, next),
    )
}

#[cfg(test)]
mod w43_image_scale_scope_tests {
    use super::*;
    use dock_profile::{ActiveOutputPlan, DockMode, DisplayMode, ScalingMode, DockReceipt, ModeSnapshot, ModePhase, OutputMode};

    fn fixture_plan(connector: &str, docked: bool) -> ActiveOutputPlan {
        ActiveOutputPlan {
            mode_state: if docked { DockMode::Docked { connector_id: connector.into() } } else { DockMode::Handheld },
            connector_id: connector.into(), display_mode: DisplayMode::new(3840, 2160, 60),
            scaling: ScalingMode::Auto, audio_sink: String::new(), auto_hdr_preserved: true,
        }
    }

    fn fixture_cache(now: Instant, name: &str) -> OutputCache {
        let (outputs, confirmed_modes) = display_ergonomics::live_output::settings_outputs(&serde_json::json!([{
            "name": name, "active": true, "power": true, "serial": "synthetic-display-123",
            "current_mode": {"width":3840,"height":2160,"refresh":60000},
            "scale":2.0, "scale_filter":"nearest"
        }]));
        let route = Some((output_route_key(8, name, false, Some((3840, 2160, 60_000))), now));
        OutputCache { route, at: Some(now), began: Some(now), wake_epoch: 12, outputs, confirmed_modes, ..Default::default() }
    }

    fn fixture_observed_receipt(source: &ModeSnapshot) -> DockReceipt {
        let row = |mode: OutputMode| serde_json::json!({
            "width": mode.width, "height": mode.height, "refresh": mode.mhz
        });
        let raw = serde_json::json!([{
            "name": source.connector, "active": true, "power": true,
            "serial": "synthetic-display-123",
            "current_mode": source.current.map(row),
            "modes": source.modes.iter().copied().map(row).collect::<Vec<_>>()
        }]);
        DockReceipt::for_source(source).with_observed_output(&raw)
    }

    fn fixture_receipt(plan: &ActiveOutputPlan) -> DockReceipt {
        let mode = OutputMode { width: 3840, height: 2160, mhz: 60000 };
        let source = ModeSnapshot {
            generation: 8, connector: plan.connector_id.clone(), current: Some(mode),
            modes: vec![mode], automatic: false, ticket: None, phase: ModePhase::Idle,
            remaining_ms: 0, detail: String::new(),
        };
        let mut receipt = fixture_observed_receipt(&source);
        receipt.requested = Some(plan.clone());
        receipt.detail = format!("{}: confirmed", plan.connector_id);
        receipt
    }

    #[test]
    fn w50_active_output_projection_requires_actual_fresh_output_evidence() {
        use LauncherOutputScope::*;
        let now = Instant::now();
        let internal = fixture_cache(now, "DSI-1");
        let mut external = fixture_cache(now, "DP-1");
        let snap = ModeSnapshot { generation: 8, connector: "DP-1".into(),
            current: Some(OutputMode {width:3840,height:2160,mhz:60000}),
            modes: vec![OutputMode {width:3840,height:2160,mhz:60000}],
            automatic: true, ticket: None, phase: ModePhase::Idle, remaining_ms: 0, detail: String::new() };
        external.observe_route(&snap, now, 12, None);
        assert_eq!(classify_launcher_output(Some(&internal),None,now,12,None), (InternalOnly,false));
        assert_eq!(classify_launcher_output(Some(&internal),Some(&snap),now,12,None), (Unknown,false));
        assert_eq!(classify_launcher_output(Some(&external),Some(&snap),now,12,None), (External,true));
        assert_eq!(classify_launcher_output(Some(&external),None,now,12,None), (External,false));
        let mut wrong = snap.clone(); wrong.connector = "HDMI-A-1".into();
        assert_eq!(classify_launcher_output(Some(&external),Some(&wrong),now,12,None), (External,false));
        let mut old_mode = external.clone(); old_mode.outputs[0].mode = Some((1920,1080,60000));
        assert_eq!(classify_launcher_output(Some(&old_mode),Some(&snap),now,12,None), (External,false));
        assert_eq!(classify_launcher_output(Some(&internal),None,now,13,None), (Unknown,false));
        assert_eq!(classify_launcher_output(Some(&internal),None,now + Duration::from_secs(7),12,None), (Unknown,false));
        assert_eq!(classify_launcher_output(None,Some(&snap),now,12,None), (Unknown,false));
        let mut duplicate = external.clone(); duplicate.outputs.extend(external.outputs.clone());
        assert_eq!(classify_launcher_output(Some(&duplicate),Some(&snap),now,12,None), (External,false));
    }

    #[test]
    fn w50_game_cap_uses_only_powered_fresh_current_scope_oriented_pixels_and_preserves_default() {
        use crate::app::ResolutionPreset::*;
        use LauncherOutputScope::*;
        let now = Instant::now();
        let panel = serde_json::json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":60090},
            "transform":"90","scale":1.5});
        let ext = serde_json::json!({"name":"DP-1","active":true,"power":true,
            "current_mode":{"width":3840,"height":2160,"refresh":60000},
            "transform":"normal","scale":2.0});
        let cache = |rows: serde_json::Value| OutputCache {
            at:Some(now),began:Some(now),wake_epoch:12,
            outputs:display_ergonomics::live_output::parse(&rows),..std::default::Default::default()
        };
        let internal = cache(serde_json::json!([panel.clone()]));
        let expected = launcher_game_cap_context(Some(&internal),None,now,12,None,false);
        assert_eq!(expected.scope,InternalOnly);
        assert_eq!(expected.pixels(),Some((1920,1080))); // not 1080x1920 or 1280x720 from UI scale
        let entries = game_cap_choices_for_pixels(expected.pixels());
        assert_eq!(entries[0].0,Default);
        assert!(entries[0].2.starts_with(t!("Default")));
        assert_eq!(entries[0].2, format!("{} ({}: 1920 × 1080)", t!("Default"), t!("Display mode")));
        assert_eq!(entries[1].0,FullHd);
        assert!(entries[1].2.contains(t!("Recommended")));
        assert_eq!(entries.len(),RESOLUTION_PRESETS.len());
        let mut fast = panel.clone(); fast["current_mode"]["refresh"] = serde_json::json!(120088);
        let fast = cache(serde_json::json!([fast]));
        let fast = launcher_game_cap_context(Some(&fast),None,now,12,None,false);
        assert_eq!(fast.pixels(),expected.pixels());
        assert_ne!(fast,expected);

        let mut portrait = panel.clone(); portrait["transform"] = serde_json::json!("normal");
        let portrait = cache(serde_json::json!([portrait]));
        let portrait = launcher_game_cap_context(Some(&portrait),None,now,12,None,false);
        assert_eq!(portrait.pixels(),Some((1080,1920)));
        assert!(!game_cap_choices_for_pixels(portrait.pixels()).iter().any(|e| e.2.contains(t!("Recommended"))));
        for power in [serde_json::json!(false),serde_json::json!(null),serde_json::json!("true")] {
            let mut bad = panel.clone(); bad["power"] = power;
            let observed = cache(serde_json::json!([bad]));
            assert_eq!(launcher_game_cap_context(Some(&observed),None,now,12,None,false).pixels(),None);
        }
        let mut missing = panel.clone(); missing.as_object_mut().unwrap().remove("power");
        let missing = cache(serde_json::json!([missing]));
        assert_eq!(launcher_game_cap_context(Some(&missing),None,now,12,None,false).pixels(),None);
        let mut wrong = panel.clone(); wrong["transform"] = serde_json::json!("unknown");
        let wrong = cache(serde_json::json!([wrong]));
        assert_eq!(launcher_game_cap_context(Some(&wrong),None,now,12,None,false).pixels(),None);
        let mut timing = panel.clone(); timing["current_mode"]["refresh"] = serde_json::json!(90000);
        let timing = cache(serde_json::json!([timing]));
        assert_eq!(launcher_game_cap_context(Some(&timing),None,now,12,None,false).pixels(),None);
        let mut replaced = panel.clone(); replaced["current_mode"]["width"] = serde_json::json!(720);
        let replaced = cache(serde_json::json!([replaced]));
        assert_eq!(launcher_game_cap_context(Some(&replaced),None,now,12,None,false).pixels(),None);
        let duplicate = cache(serde_json::json!([panel.clone(),panel.clone()]));
        assert_eq!(launcher_game_cap_context(Some(&duplicate),None,now,12,None,false).pixels(),None);
        let mut pending = internal.clone(); pending.pending=true;
        assert_eq!(launcher_game_cap_context(Some(&pending),None,now,12,None,false).pixels(),None);
        assert_eq!(launcher_game_cap_context(Some(&internal),None,now,13,None,false).pixels(),None);
        assert_eq!(launcher_game_cap_context(Some(&internal),None,now+Duration::from_secs(7),12,None,false).pixels(),None);
        assert_eq!(launcher_game_cap_context(Some(&internal),None,now,12,Some(now+Duration::from_millis(1)),false).pixels(),None);
        assert_eq!(launcher_game_cap_context(Some(&internal),None,now,12,None,true).pixels(),None);
        let later = now + Duration::from_millis(1);
        let mut after = internal.clone(); after.at=Some(later); after.began=Some(later);
        let fresh = launcher_game_cap_context(Some(&after),None,later,12,Some(later),false);
        assert_eq!(fresh.pixels(),expected.pixels());
        assert_ne!(fresh,expected); // same dimensions do not reuse a retired selection

        let native = OutputMode{width:3840,height:2160,mhz:60000};
        let snap = ModeSnapshot{generation:9,connector:"DP-1".into(),current:Some(native),
            modes:vec![native],automatic:true,ticket:None,phase:ModePhase::Idle,remaining_ms:0,detail:String::new()};
        let mut external = OutputCache::default();
        external.observe_route(&snap, now, 12, None);
        let (outputs, confirmed_modes) = display_ergonomics::live_output::settings_outputs(
            &serde_json::json!([panel.clone(),ext.clone()]));
        external.at = Some(now);
        external.began = Some(now);
        external.wake_epoch = 12;
        external.outputs = outputs;
        external.confirmed_modes = confirmed_modes;
        external.observe_route(&snap, now, 12, None);
        let dock = launcher_game_cap_context(Some(&external),Some(&snap),now,12,None,false);
        assert_eq!(dock.scope,External);
        assert_eq!(dock.pixels(),Some((3840,2160)));
        assert_ne!(expected,dock);
        let choices = game_cap_choices_for_pixels(dock.pixels());
        assert_eq!(choices[1].0,Uhd);
        assert!(choices[1].2.contains(t!("Recommended")));
        assert!(!choices[1].1.starts_with("game-cap:extra:"));
        assert_eq!(launcher_game_cap_context(Some(&internal),Some(&snap),now,12,None,false).pixels(),None);
        assert_eq!(launcher_game_cap_context(None,Some(&snap),now,12,None,false).pixels(),None);
        let mut off=ext; off["power"]=serde_json::json!(false);
        let off=cache(serde_json::json!([panel,off]));
        assert_eq!(launcher_game_cap_context(Some(&off),Some(&snap),now,12,None,false).pixels(),None);
        let mut stale = snap.clone(); stale.generation+=1;
        assert_ne!(dock,launcher_game_cap_context(Some(&external),Some(&stale),now,12,None,false));
        assert_eq!(saved_game_resolution_cap_note(Default), t!("No global game resolution cap. Per-game settings take priority."));
        assert_eq!(saved_game_resolution_cap_note(FullHd), t!("Saved external-display cap. Per-game overrides and internal-display permission take priority."));
    }

    #[test]
    fn w43_image_scale_handheld_scope_has_a_truthful_external_only_reason() {
        let now = Instant::now();
        let plan = fixture_plan("DSI-1", false);
        let cache = fixture_cache(now, "DSI-1");
        let reason = image_scale_unavailable_reason(&plan, Some(&cache), now, 12, None, false);
        assert_eq!(reason, t!("Connect or activate an external display."));
        let mut refreshing = cache.clone();
        refreshing.pending = true;
        assert_eq!(image_scale_unavailable_reason(&plan,Some(&refreshing),now,12,None,true),reason);
        assert!(matches!(unavailable_image_scale_row(reason), Row::Toggle {
            key, label, note, enabled: false, on: false, ..
        } if key == "disp-auto-image-scale" && label == image_scale_label() && note == reason));
        let mut stale = cache.clone();
        stale.at = None;
        let unknown = t!("External display scale not confirmed");
        assert_eq!(image_scale_unavailable_reason(&plan, Some(&stale), now, 12, None, false), unknown);
        let mut external_present = cache.clone();
        external_present.outputs.extend(fixture_cache(now, "DP-1").outputs);
        assert_eq!(image_scale_unavailable_reason(&plan, Some(&external_present), now, 12, None, false), unknown);
        assert_ne!(image_scale_unavailable_reason(&plan, None, now, 12, None, false),
            t!("Not supported on this device"));
        // Even a forged matching-looking internal plan cannot acquire the
        // external control. Its logical scale is not image-margin readback.
        assert!(verified_image_scale(&plan, &fixture_receipt(&plan), &cache, now, 12, None, false).is_none());
    }

    #[test]
    fn w52_image_scale_requires_same_generation_exact_mode_and_scale() {
        let plan = fixture_plan("DP-1", true);
        let now = Instant::now();
        let cache = fixture_cache(now, "DP-1");
        let receipt = fixture_receipt(&plan);
        let read = |cache: &OutputCache, receipt: &DockReceipt| {
            verified_image_scale(&plan, receipt, cache, now, 12, None, false)
                .map(|(_, _, scale)| scale)
        };
        assert_eq!(read(&cache, &receipt), Some(2.0));
        let mut early_replacement = cache.clone();
        early_replacement.outputs[0].id.1[2] = "same-model-new-serial".into();
        assert_eq!(read(&early_replacement, &receipt), None,
            "same-generation Settings read must not inherit an old receipt through identical port/timing");
        let mode = OutputMode { width: 3840, height: 2160, mhz: 60_000 };
        let mut replug = fixture_observed_receipt(&ModeSnapshot {
            generation: 9, connector: "DP-1".into(), current: Some(mode), modes: vec![mode],
            automatic: false, ticket: None, phase: ModePhase::Idle, remaining_ms: 0, detail: String::new(),
        });
        replug.requested = Some(plan.clone());
        replug.detail = receipt.detail.clone();
        assert_eq!(read(&cache, &replug), None, "same label and identical timings do not identify the generation");
        let mut current = cache.clone();
        current.route = Some((output_route_key(9, "DP-1", false, Some((3840, 2160, 60_000))), now));
        assert_eq!(read(&current, &replug), Some(2.0));
        for wrong_mode in [Some((3840, 2160, 59_940)), Some((1920, 1080, 60_000)), None] {
            let mut stale = current.clone();
            stale.outputs[0].mode = wrong_mode;
            assert_eq!(read(&stale, &replug), None);
        }
        current.outputs[0].scale = Some(1.5);
        assert_eq!(read(&current, &replug), None, "a third scale is not the confirmed policy");

        // Separate drift readback verifies DP-1 3840x2160@59.940 Integer (2.00x/nearest)
        // drifting to stable 1.50x/nearest on a new generation without minting an applied receipt.
        let mut integer_plan = fixture_plan("DP-1", true);
        integer_plan.scaling = ScalingMode::Integer;
        let uhd_59940 = OutputMode { width: 3840, height: 2160, mhz: 59_940 };
        let replug_snap = ModeSnapshot {
            generation: 9,
            connector: "DP-1".into(),
            current: Some(uhd_59940),
            modes: vec![uhd_59940],
            automatic: false,
            ticket: None,
            phase: ModePhase::Idle,
            remaining_ms: 0,
            detail: String::new(),
        };
        let drift_raw = serde_json::json!([{
            "name": "DP-1", "active": true, "power": true, "serial": "synthetic-display-123",
            "current_mode": {"width": 3840, "height": 2160, "refresh": 59940},
            "modes": [{"width": 3840, "height": 2160, "refresh": 59940}],
            "scale": 1.5, "scale_filter": "nearest"
        }]);
        let (drift_outputs, drift_confirmed) =
            display_ergonomics::live_output::settings_outputs(&drift_raw);
        let drift = dock_profile::classify_observed_scale_drift(&integer_plan, &replug_snap, &drift_raw)
            .expect("valid same-filter drift");
        let drift_receipt = DockReceipt::for_source(&replug_snap)
            .with_observed_output(&drift_raw).with_observed_drift(drift.clone());
        let mut drift_cache = OutputCache {
            route: Some((output_route_key(9, "DP-1", false, Some((3840, 2160, 59_940))), now)),
            at: Some(now),
            began: Some(now),
            wake_epoch: 12,
            outputs: drift_outputs,
            confirmed_modes: drift_confirmed,
            ..Default::default()
        };
        assert!(verified_image_scale(&integer_plan, &drift_receipt, &drift_cache, now, 12, None, false).is_none());
        let (_, observed_out, observed_drift) =
            verified_image_scale_drift(&integer_plan, &drift_receipt, &drift_cache, now, 12, None, false)
                .expect("verified drift readback must succeed on same generation and exact mode");
        assert_eq!(observed_out.scale, Some(1.5));
        assert_eq!(observed_drift, drift);

        // Old generation, wrong mode, unknown/mismatched filter, unrepresentable scale,
        // applied receipt, or internal return must all fail drift verification.
        let mut old_gen_cache = drift_cache.clone();
        old_gen_cache.route = Some((output_route_key(8, "DP-1", false, Some((3840, 2160, 59_940))), now));
        assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &old_gen_cache, now, 12, None, false).is_none());
        for wrong_mode in [Some((3840, 2160, 60_000)), Some((1920, 1080, 59_940)), None] {
            let mut wrong = drift_cache.clone();
            wrong.outputs[0].mode = wrong_mode;
            assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &wrong, now, 12, None, false).is_none());
        }
        let mut unknown_filter = drift_cache.clone();
        unknown_filter.outputs[0].scale_filter = None;
        assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &unknown_filter, now, 12, None, false).is_none());
        let mut wrong_filter = drift_cache.clone();
        wrong_filter.outputs[0].scale_filter = Some(display_ergonomics::live_output::ImageFilter::Linear);
        assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &wrong_filter, now, 12, None, false).is_none());
        let mut unrepresentable = drift_cache.clone();
        unrepresentable.outputs[0].scale = Some(1.333333);
        assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &unrepresentable, now, 12, None, false).is_none());
        let mut forged_applied = drift_receipt.clone();
        forged_applied.requested = Some(integer_plan.clone());
        assert!(verified_image_scale_drift(&integer_plan, &forged_applied, &drift_cache, now, 12, None, false).is_none());
        drift_cache.outputs = fixture_cache(now, "DSI-1").outputs;
        assert!(verified_image_scale_drift(&integer_plan, &drift_receipt, &drift_cache, now, 12, None, false).is_none());

        current.outputs = fixture_cache(now, "DSI-1").outputs;
        assert_eq!(read(&current, &replug), None, "internal return retires external data");
    }

    #[test]
    fn w53_settings_frame_synthesizes_same_filter_drift_reverify_restore_rollback_and_locks() {
        use super::super::dropdowns::{settings_dropdown_layout, settings_dropdown_preferred_width};
        use display_ergonomics::live_output::{ImageFilter, settings_outputs};
        use std::cell::{Cell, RefCell};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);

        let now = Instant::now();
        let wake = 21u64;
        let visit = 7u64;
        let uhd = OutputMode { width: 3840, height: 2160, mhz: 59_940 };
        let mut saved_plan = fixture_plan("DP-1", true);
        saved_plan.scaling = ScalingMode::Integer;

        let make_snap = |generation: u64, ticket: Option<u64>| ModeSnapshot {
            generation,
            connector: "DP-1".into(),
            current: Some(uhd),
            modes: vec![uhd],
            automatic: false,
            ticket,
            phase: ModePhase::Idle,
            remaining_ms: 0,
            detail: String::new(),
        };
        let make_raw = |serial: &str, scale: f64, filter: Option<&str>, power: bool| {
            let mut obj = serde_json::json!({
                "name": "DP-1", "make": "Synthetic", "model": "Dock4K", "serial": serial,
                "active": true, "power": power,
                "current_mode": {"width": 3840, "height": 2160, "refresh": 59940},
                "modes": [{"width": 3840, "height": 2160, "refresh": 59940}],
                "scale": scale
            });
            if let Some(f) = filter {
                obj["scale_filter"] = serde_json::json!(f);
            }
            serde_json::json!([obj])
        };

        // 1. Initial confirmed DP-1 3840x2160@59.940 Integer 2.00x/nearest (gen 8).
        let snap_initial = make_snap(8, None);
        let raw_initial = make_raw("synthetic-dp1-001", 2.0, Some("nearest"), true);
        let mut cache = OutputCache::default();
        cache.observe_route(&snap_initial, now, wake, None);
        (cache.outputs, cache.confirmed_modes) = settings_outputs(&raw_initial);
        cache.at = Some(now);
        cache.began = Some(now);
        cache.wake_epoch = wake;
        cache.observe_route(&snap_initial, now, wake, None);

        // 2. Unplug and replug same identity (gen 9) -> live 1.50x/nearest, saved Integer unchanged.
        let replug_at = now + Duration::from_millis(20);
        let snap_replug = make_snap(9, None);
        cache.observe_route(&snap_replug, replug_at, wake, None);
        // Frame 1 (before fresh scan completes): controls stay locked and no restore button exists.
        let raw_drift = make_raw("synthetic-dp1-001", 1.5, Some("nearest"), true);
        let drift = dock_profile::classify_observed_scale_drift(&saved_plan, &snap_replug, &raw_drift)
            .expect("drift must classify cleanly");
        let drift_receipt = DockReceipt::for_source(&snap_replug)
            .with_observed_output(&raw_drift).with_observed_drift(drift.clone());
        let mut frame1_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let state = image_scale_row_state_from(
                &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                replug_at, wake, ui.ctx().viewport_id(), visit, ui.ctx().cumulative_frame_nr(),
            );
            assert!(state.paint.is_none(), "pre-reverify transition frame must stay locked");
            assert!(dock_scale_restore_row_from_state(state, |_, _, _, _, _| panic!("no restore before scan")).is_none());
        });
        textures.finish(&mut frame1_out);

        // Frame 2: Fresh scan re-verifies 1.50x/nearest on gen 9 -> explicit drift recovery offered.
        (cache.outputs, cache.confirmed_modes) = settings_outputs(&raw_drift);
        cache.at = Some(replug_at);
        cache.began = Some(replug_at);
        cache.wake_epoch = wake;
        cache.observe_route(&snap_replug, replug_at, wake, None);

        let captured_edit: RefCell<Option<ImageDriftEdit>> = RefCell::new(None);
        let captured_frame = Cell::new(0u64);
        let mut localized_checks = Vec::new();
        let mut frame2_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let c = ui.ctx();
            let frame_nr = c.cumulative_frame_nr();
            captured_frame.set(frame_nr);
            let state = image_scale_row_state_from(
                &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                replug_at, wake, c.viewport_id(), visit, frame_nr,
            );
            match &state.paint {
                Some(ImageScalePaint::Drift { edit, choices }) => {
                    assert_eq!(*choices, vec![ScalingMode::Integer, ScalingMode::Native]);
                    *captured_edit.borrow_mut() = Some(edit.clone());
                }
                _ => panic!("expected verified Drift paint state"),
            }
            let scaling_row = managed_scaling_row_from_state(
                &saved_plan,
                image_scale_row_state_from(
                    &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                    replug_at, wake, c.viewport_id(), visit, frame_nr,
                ),
                replug_at, wake,
                |_, _, _, _, _| panic!("must not dispatch Confirmed handler during drift"),
                |_, _, _, _, _| {},
            );
            let restore_row = dock_scale_restore_row_from_state(
                image_scale_row_state_from(
                    &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                    replug_at, wake, c.viewport_id(), visit, frame_nr,
                ),
                |_, _, _, _, _| {},
            ).expect("explicit Restore button must appear for same-filter saved Integer");
            let auto_row = automatic_image_row_from_state(
                &saved_plan,
                image_scale_row_state_from(
                    &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                    replug_at, wake, c.viewport_id(), visit, frame_nr,
                ),
                None, false, replug_at, wake,
                |_, _, _, _, _| panic!("auto toggle must stay disabled during drift"),
            );

            // Check separated Current / Saved wording and dropdown options (selected = None).
            let Row::Choice { key, value, note, step, .. } = &scaling_row else { panic!() };
            assert_eq!(key, "disp-dock-scaling");
            assert_eq!(value, "1.50×");
            assert!(note.contains(t!("Current")) && note.contains("1.50×"));
            assert!(note.contains(t!("Saved settings")) && note.contains(dock_scaling_label(ScalingMode::Integer)));
            let menu = step.menu.as_ref().expect("drift dropdown options");
            assert_eq!(menu.selected, None, "drifted live scale must not lock saved option as already selected");
            assert_eq!(menu.entries.len(), 2);
            assert!(menu.entries[0].0.starts_with("dock-scale-drift:"));
            assert!(menu.entries[0].1.contains(t!("Restore")) && menu.entries[0].1.contains(dock_scaling_label(ScalingMode::Integer)));
            assert_eq!(menu.entries[1].1, dock_scaling_label(ScalingMode::Native));
            assert!(matches!(&restore_row, Row::Button { key, label, .. }
                if key == DOCK_SCALE_RESTORE_KEY && label.contains(t!("Restore"))
                    && label.contains(dock_scaling_label(ScalingMode::Integer)) && label.contains("2.00×")));
            assert!(matches!(&auto_row, Row::Toggle { key, on: false, enabled: false, note, .. }
                if key == "disp-auto-image-scale" && note.contains("1.50×")));

            // Launcher projection includes both scaling + restore only in External scope.
            let text_scale_row = || {
                choice("disp-acc-text-scale", "text", "", "100%".into(), false, false, step_act(|_, _, _, _| {}))
            };
            let projected_ext = steam_launcher_display_rows(
                vec![scaling_row, restore_row, auto_row],
                text_scale_row(),
                false, true, SettingsState::default().color_edit_witness(), wake, 5, 7,
                LauncherOutputScope::External, true,
            );
            assert!(projected_ext.iter().any(|r| matches!(r, Row::Choice { key, .. } if key == "disp-dock-scaling")));
            assert!(projected_ext.iter().any(|r| matches!(r, Row::Button { key, .. } if key == DOCK_SCALE_RESTORE_KEY)));

            let hidden_int = steam_launcher_display_rows(
                vec![
                    dock_scale_restore_row_from_state(
                        image_scale_row_state_from(
                            &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, false,
                            replug_at, wake, c.viewport_id(), visit, frame_nr,
                        ),
                        |_, _, _, _, _| {},
                    ).unwrap(),
                ],
                text_scale_row(),
                false, true, SettingsState::default().color_edit_witness(), wake, 5, 7,
                LauncherOutputScope::InternalOnly, false,
            );
            assert!(!hidden_int.iter().any(|r| matches!(r, Row::Button { key, .. } if key == DOCK_SCALE_RESTORE_KEY)));

            // Verify Simplified Chinese and French text wrapping at 100% and 150% scales.
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
                let current_lbl = i18n::tr_for_language(lang, "Current");
                let saved_lbl = i18n::tr_for_language(lang, "Saved settings");
                let pending_lbl = i18n::tr_for_language(lang, "Pending");
                let restore_lbl = i18n::tr_for_language(lang, "Restore");
                let integer_lbl = i18n::tr_for_language(lang, "Integer");
                let drift_text = format!("{current_lbl}: 1.50× · {saved_lbl}: {integer_lbl}");
                let pending_text = format!("{pending_lbl} · {drift_text}");
                let button_text = format!("{restore_lbl} · {integer_lbl} (2.00×)");
                for scale in [1.0_f32, 1.5_f32] {
                    let field = settings_dropdown_layout(
                        960.0, scale, settings_dropdown_preferred_width("disp-dock-scaling", 0.0, scale),
                    );
                    let room = field.columns.label_right - field.columns.label_left;
                    for sample_text in [&drift_text, &pending_text, &button_text] {
                        let laid = layout_wrapped(ui.painter(), sample_text, w::font(12.0 * scale), Color32::WHITE, room, 3);
                        localized_checks.push((lang, scale, room, laid.size().x, laid.elided));
                    }
                }
            }
        });
        textures.finish(&mut frame2_out);
        assert_eq!(localized_checks.len(), 2 * 2 * 3);
        for (lang, scale, room, ink, elided) in localized_checks {
            assert!(room > 0.0 && ink <= room + 1.0 && !elided,
                "drift UI text elided: {lang:?} scale={scale} ink={ink} room={room}");
        }

        // 3. Pending state separates Pending vs Current vs Saved and removes restore button.
        let mut frame3_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let pending_state = image_scale_row_state_from(
                &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, true,
                replug_at, wake, ui.ctx().viewport_id(), visit, ui.ctx().cumulative_frame_nr(),
            );
            assert!(dock_scale_restore_row_from_state(pending_state, |_, _, _, _, _| panic!("no restore while pending")).is_none());
            let pending_row = managed_scaling_row_from_state(
                &saved_plan,
                image_scale_row_state_from(
                    &saved_plan, Some(cache.clone()), &snap_replug, &drift_receipt, None, true,
                    replug_at, wake, ui.ctx().viewport_id(), visit, ui.ctx().cumulative_frame_nr(),
                ),
                replug_at, wake, |_, _, _, _, _| {}, |_, _, _, _, _| {},
            );
            assert!(matches!(pending_row, Row::Choice { note, at_start: true, at_end: true, step, .. }
                if note.contains(t!("Pending")) && note.contains("1.50×")
                    && note.contains(dock_scaling_label(ScalingMode::Integer)) && step.menu.is_none()));
        });
        textures.finish(&mut frame3_out);

        // 4. Same-frame manual confirmation admits ONCE; guardian applies 384->512 (nearest)
        //    and settles to Confirmed; failed apply rolls back to exact observed 1.50x/nearest;
        //    monitor swap / stale frame / unfocused / old-category clicks do ZERO writes.
        let edit = captured_edit.borrow().clone().expect("captured drift edit");
        fn base_check<'a>(
            snap: &'a ModeSnapshot, rec: &'a DockReceipt, c: Option<&'a OutputCache>,
            (visit, frame_nr, replug_at, wake): (u64, u64, Instant, u64),
        ) -> DriftInputCheck<'a> {
            DriftInputCheck {
                demo: false,
                exiting: false,
                will_discard: false,
                focused: true,
                in_settings_display: true,
                in_game: false,
                live_session: true,
                mode_preview_pending: false,
                viewport: egui::ViewportId::ROOT,
                visit,
                frame: frame_nr,
                panel_change: (None, None),
                now: replug_at,
                wake,
                mode_snapshot: snap,
                receipt: rec,
                cache: c,
            }
        }
        let paint_pass = (visit, captured_frame.get(), replug_at, wake);
        let mut guardian_writes = 0usize;
        let mut observed_live_scale = 1.5_f64;
        if admit_drift_image_edit(&edit, ScalingMode::Integer, base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass)) {
            guardian_writes += 1;
            observed_live_scale = 2.0;
        }
        assert_eq!(guardian_writes, 1);
        assert_eq!(observed_live_scale, 2.0);

        // After settling to Confirmed (gen 10, 2.00x/nearest), old drift button does ZERO writes.
        let snap_applied = make_snap(10, Some(1));
        let mut applied_receipt = DockReceipt::for_source(&snap_applied).with_observed_output(&raw_initial);
        applied_receipt.requested = Some(saved_plan.clone());
        applied_receipt.detail = "DP-1: native scale confirmed and saved (ticket 1)".into();
        let mut applied_cache = cache.clone();
        applied_cache.observe_route(&snap_applied, replug_at, wake, None);
        (applied_cache.outputs, applied_cache.confirmed_modes) = settings_outputs(&raw_initial);
        applied_cache.at = Some(replug_at);
        applied_cache.began = Some(replug_at);
        applied_cache.wake_epoch = wake;
        applied_cache.observe_route(&snap_applied, replug_at, wake, None);
        assert!(!admit_drift_image_edit(&edit, ScalingMode::Integer, base_check(&snap_applied, &applied_receipt, Some(&applied_cache), paint_pass)));

        // Failure rollback verification: if a post-apply check fails after 2.00x landed,
        // the output qualifies for rollback back to the exact previously observed 1.50x/nearest
        // while keeping the saved Integer preference intact.
        assert!(applied_cache.outputs[0].may_restore_image(&edit.observed, &saved_plan));
        assert_eq!(dock_profile::exact_representable_scale_256(edit.observed.scale.unwrap()), Some(384));
        let snap_rolled_back = make_snap(11, Some(2));
        let rb_drift = dock_profile::classify_observed_scale_drift(&saved_plan, &snap_rolled_back, &raw_drift)
            .expect("rollback to 1.50x/nearest re-establishes exact drift witness");
        let rb_receipt = DockReceipt::for_source(&snap_rolled_back)
            .with_observed_output(&raw_drift).with_observed_drift(rb_drift.clone());
        let mut rb_cache = applied_cache.clone();
        rb_cache.observe_route(&snap_rolled_back, replug_at, wake, None);
        (rb_cache.outputs, rb_cache.confirmed_modes) = settings_outputs(&raw_drift);
        rb_cache.at = Some(replug_at);
        rb_cache.began = Some(replug_at);
        rb_cache.wake_epoch = wake;
        rb_cache.observe_route(&snap_rolled_back, replug_at, wake, None);
        let (_, rb_out, rb_seen) =
            verified_image_scale_drift(&saved_plan, &rb_receipt, &rb_cache, replug_at, wake, None, false)
                .expect("rolled-back 1.50x/nearest observation must verify cleanly");
        assert!(rb_out.same_image_as(&edit.observed));
        assert_eq!(rb_seen.saved_plan.scaling, ScalingMode::Integer);
        assert_eq!(rb_seen.observed_scale, 1.5);

        // Monitor swap (new serial / new generation) retires the old captured button -> ZERO writes.
        let snap_swapped = make_snap(10, None);
        let raw_swapped = make_raw("synthetic-dp1-002", 1.5, Some("nearest"), true);
        let swapped_drift = dock_profile::classify_observed_scale_drift(&saved_plan, &snap_swapped, &raw_swapped).unwrap();
        let swapped_receipt = DockReceipt::for_source(&snap_swapped)
            .with_observed_output(&raw_swapped).with_observed_drift(swapped_drift);
        let mut swapped_cache = cache.clone();
        swapped_cache.observe_route(&snap_swapped, replug_at, wake, None);
        (swapped_cache.outputs, swapped_cache.confirmed_modes) = settings_outputs(&raw_swapped);
        swapped_cache.at = Some(replug_at);
        swapped_cache.began = Some(replug_at);
        swapped_cache.wake_epoch = wake;
        swapped_cache.observe_route(&snap_swapped, replug_at, wake, None);
        assert!(!admit_drift_image_edit(&edit, ScalingMode::Integer, base_check(&snap_swapped, &swapped_receipt, Some(&swapped_cache), paint_pass)),
            "swapped monitor must reject old restore button");

        // Stale frame, stale visit, unfocused, discarded pass, unmanaged session, or cross-filter target all reject.
        for bad in [
            DriftInputCheck { frame: captured_frame.get() + 1, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
            DriftInputCheck { visit: visit + 1, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
            DriftInputCheck { focused: false, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
            DriftInputCheck { will_discard: true, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
            DriftInputCheck { live_session: false, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
            DriftInputCheck { mode_preview_pending: true, ..base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass) },
        ] {
            assert!(!admit_drift_image_edit(&edit, ScalingMode::Integer, bad));
        }
        assert!(!admit_drift_image_edit(&edit, ScalingMode::Auto, base_check(&snap_replug, &drift_receipt, Some(&cache), paint_pass)));

        // 5. Unknown filter, unrepresentable scale, unstable identity, or unpowered display stay locked.
        let mut frame4_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (serial, scale, filter, power) in [
                ("synthetic-dp1-001", 1.5, None, true),
                ("synthetic-dp1-001", 1.5, Some("cubic"), true),
                ("synthetic-dp1-001", 1.333333, Some("nearest"), true),
                ("unknown", 1.5, Some("nearest"), true),
                ("synthetic-dp1-001", 1.5, Some("nearest"), false),
            ] {
                let raw_bad = make_raw(serial, scale, filter, power);
                assert!(dock_profile::classify_observed_scale_drift(&saved_plan, &snap_replug, &raw_bad).is_none());
                let mut bad_cache = OutputCache::default();
                bad_cache.observe_route(&snap_replug, replug_at, wake, None);
                (bad_cache.outputs, bad_cache.confirmed_modes) = settings_outputs(&raw_bad);
                bad_cache.at = Some(replug_at);
                bad_cache.began = Some(replug_at);
                bad_cache.wake_epoch = wake;
                bad_cache.observe_route(&snap_replug, replug_at, wake, None);
                let bad_receipt = DockReceipt::for_source(&snap_replug);
                let state = image_scale_row_state_from(
                    &saved_plan, Some(bad_cache), &snap_replug, &bad_receipt, None, false,
                    replug_at, wake, ui.ctx().viewport_id(), visit, ui.ctx().cumulative_frame_nr(),
                );
                assert!(state.paint.is_none());
                assert!(dock_scale_restore_row_from_state(state, |_, _, _, _, _| panic!("locked")).is_none());
            }
        });
        textures.finish(&mut frame4_out);
        // Route the real listed picker across independent paints. The same
        // target gets a fresh action, never a replay of the opening closure;
        // identical timing/scale on a replaced monitor cannot inherit it.
        use super::super::dropdowns::{ListedChoiceOrigin, ListedDropdown};
        let mut picker = ListedDropdown::default();
        for (n, (snap, rec, sample)) in [
            (&snap_replug, &drift_receipt, &cache),
            (&snap_replug, &drift_receipt, &cache),
            (&snap_swapped, &swapped_receipt, &swapped_cache),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let c = ui.ctx();
                let row = managed_scaling_row_from_state(&saved_plan, image_scale_row_state_from(
                    &saved_plan, Some(sample.clone()), snap, rec, None, false,
                    replug_at, wake, c.viewport_id(), visit, c.cumulative_frame_nr()),
                    replug_at, wake, |_,_,_,_,_| panic!("unexpected write"),
                    |_,_,_,_,_| panic!("navigation cannot write"));
                let Row::Choice { key, label, value, step, .. } = row else { panic!("missing dock picker") };
                let origin = ListedChoiceOrigin { section: DISPLAY, row: Id::unique(("bp-set-row", DISPLAY, key.as_str())),
                    title: label, value, options: step.menu.clone().expect("verified drift choices") };
                picker.route_row(c, origin, step, n == 0);
                assert_eq!(picker.fresh.as_ref().map(|(frame, _)| *frame),
                    (n != 2).then_some(c.cumulative_frame_nr()), "fresh only on original return");
            });
            textures.finish(&mut out);
        }
        assert_eq!(guardian_writes, 1, "no rejected/locked path may ever write");
        assert_eq!(drift.observed_filter, ImageFilter::Nearest);
    }

    #[test]
    fn w52_mode_selector_key_and_gate_retire_same_rate_changed_turn() {
        let a = OutputMode { width: 1920, height: 1080, mhz: 60_000 };
        let b = OutputMode { width: 3840, height: 2160, mhz: 60_000 };
        let source = ModeSnapshot {
            generation: 8, connector: "DP-1".into(), current: Some(a), modes: vec![a, b],
            automatic: false, ticket: None, phase: ModePhase::Idle, remaining_ms: 0, detail: String::new(),
        };
        let changed_mode = ModeSnapshot { current: Some(b), ..source.clone() };
        let changed_turn = ModeSnapshot { ticket: Some(4), ..source.clone() };
        let replug = ModeSnapshot { generation: 9, ..source.clone() };
        let no_mode = ModeSnapshot { current: None, ..source.clone() };
        assert!(same_mode_selector_source(&source, &source));
        for current in [changed_mode, changed_turn, replug, no_mode] {
            assert!(!same_mode_selector_source(&source, &current));
            assert_ne!(exact_mode_option_key(&source, Some(b)), exact_mode_option_key(&current, Some(b)));
        }
    }

    #[test]
    fn w43_image_scale_requires_live_dock_receipt_and_fresh_same_wake_sample() {
        let now = Instant::now();
        let plan = fixture_plan("DP-1", true);
        let receipt = fixture_receipt(&plan);
        let cache = fixture_cache(now, "DP-1");
        let read = |cache: &OutputCache, wake, after, allow_pending| {
            verified_image_scale(&plan,&receipt,cache,now,wake,after,allow_pending).map(|(_,_,scale)|scale)
        };
        assert_eq!(read(&cache,12,None,false), Some(2.0));
        assert_eq!(read(&cache,13,None,false), None);
        assert_eq!(read(&cache,12,Some(now + Duration::from_secs(1)),false), None);
        let mut busy = cache.clone();
        busy.pending = true;
        assert_eq!(read(&busy,12,None,false), None);
        assert_eq!(read(&busy,12,None,true), Some(2.0)); // paint only, disabled
        let mut old = cache.clone();
        old.at = now.checked_sub(Duration::from_secs(7));
        old.began = old.at;
        assert_eq!(read(&old,12,None,true), None);
        let mut duplicate = cache.clone();
        duplicate.outputs.extend(cache.outputs.clone());
        assert_eq!(read(&duplicate,12,None,false), None);
        let mut missing_source = DockReceipt::default();
        missing_source.requested = Some(plan.clone());
        missing_source.detail = receipt.detail.clone(); // text alone is not a scope
        assert!(verified_image_scale(&plan,&missing_source,&cache,now,12,None,false).is_none());
    }
}

// One owner of apply/readback/rollback across toggle, selector, and drift recovery.
#[cfg(target_os = "linux")]
static IMAGE_SCALE_APPLYING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
fn queue_scoped_image_edit(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context,
    image: &ImageModeEdit, next: dock_profile::ScalingMode,
) {
    if next == image.previous.scaling
        || !display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(),
            crate::bigpicture::handoff::focused(ctx))
        || bp.page() != Page::Settings || bp.settings.section != DISPLAY
        || !dock_profile::live_dock_session() || display_mode_preview_pending(bp)
    {
        return;
    }
    let receipt = dock_profile::dock_receipt();
    let cache = ctx.data(|d| d.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot")));
    if panel_change_snapshot() != (None, image.readback_after)
        || current_external_mode_scope(ctx, &dock_profile::mode_snapshot(), f.app.demo).is_none()
        || !image.receipt.same_image_scope(&receipt)
        || cache.as_ref().and_then(|cache| verified_image_scale(
            &image.previous, &receipt, cache, Instant::now(), current_wake_epoch(), image.readback_after, false))
            .is_none_or(|(sample, output, _)| sample != image.observation || !output.same_image_as(&image.observed))
    {
        f_busy_notice(ctx);
        return;
    }
    use std::sync::atomic::Ordering;
    if IMAGE_SCALE_APPLYING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        f_busy_notice(ctx);
        return;
    }
    ctx.data_mut(|d| d.insert_temp(Id::unique(IMAGE_POLICY_BUSY), true));
    let (tx, rx) = std::sync::mpsc::channel();
    bp.settings.dock_revision = bp.settings.dock_revision.wrapping_add(1);
    let rev = bp.settings.dock_revision;
    ctx.data_mut(|d| d.insert_temp(Id::unique("display-edit-awaiting-save"), rev));
    bp.settings.dock_rx = Some(rx);
    let ctx = ctx.clone();
    let image = image.clone();
    f.app._rt.spawn_blocking(move || {
        use display_ergonomics::live_output::{snapshot, unique_image_output};
        let persisted = dock_profile::DockStateMachine::load_from_disk();
        let previous = persisted.active_plan().clone();
        let outputs = snapshot();
        let mut result = (persisted, Vec::new());
        let old = unique_image_output(&outputs, &image.observed.id)
            .filter(|out| out.same_image_as(&image.observed) && out.image_scale_for(&previous).is_some());
        let before_receipt = dock_profile::dock_receipt();
        let mut notice = None;
        if let Some(old) = old.filter(|out| {
            previous == image.previous
                && current_wake_epoch() == image.observation.wake_epoch
                && panel_change_snapshot() == (None, image.readback_after)
                && image.receipt.same_image_scope(&before_receipt)
                && before_receipt.image_output_generation(out).is_some()
                && image_route_confirmed(&previous, &before_receipt)
        }) {
            let mut expected = previous.clone();
            expected.scaling = next;
            if let Err(error) = dock_profile::enqueue_image_scale(&image.receipt, old, next) {
                notice = Some(error);
            } else {
                result = dock_profile::refresh_dock_linux();
                let receipt = dock_profile::dock_receipt();
                let after = snapshot();
                let seen = unique_image_output(&after, &old.id);
                let same_turn = current_wake_epoch() == image.observation.wake_epoch
                    && panel_change_snapshot() == (None, image.readback_after)
                    && image.receipt.same_image_scope(&receipt);
                if result.0.active_plan() == &expected && image_route_confirmed(&expected, &receipt)
                    && same_turn
                    && seen.is_some_and(|out| receipt.image_output_generation(out).is_some()
                        && out.image_scale_for(&expected).is_some())
                {
                    if next == dock_profile::ScalingMode::Auto {
                        ctx.data_mut(|d| {
                            let manual = d.get_temp_mut_or_default::<ImageManualBaselines>(Id::unique(IMAGE_MANUAL_BASELINES));
                            manual.retain(|(id, _, _)| id != &old.id);
                            if manual.len() >= 8 { manual.remove(0); }
                            manual.push((old.id.clone(), receipt, previous.scaling));
                        });
                    }
                } else {
                    // Do not restore onto a changed monitor, mode or scale.
                    let mut restored = false;
                    if let Some(applied) = seen.filter(|out| {
                        same_turn && receipt.requested.as_ref() == Some(&expected)
                            && receipt.image_output_generation(out).is_some()
                            && out.may_restore_image(old, &expected)
                    }) && dock_profile::enqueue_image_scale(&receipt, applied, previous.scaling).is_ok() {
                        result = dock_profile::refresh_dock_linux();
                        let rollback_outputs = snapshot();
                        let rollback_receipt = dock_profile::dock_receipt();
                        restored = result.0.active_plan() == &previous
                            && receipt.same_image_scope(&rollback_receipt)
                            && image_route_confirmed(&previous, &rollback_receipt)
                            && unique_image_output(&rollback_outputs, &old.id)
                                .is_some_and(|out| rollback_receipt.image_output_generation(out).is_some()
                                    && out.same_image_as(old));
                    }
                    notice = Some(format!("{} ({})", if restored {
                        t!("Image scaling failed; previous setting restored.")
                    } else {
                        t!("Image scale change was not confirmed. Check the current display.")
                    }, receipt.detail));
                }
            }
        } else {
            notice = Some(t!("External display changed; no image scaling setting was applied.").to_owned());
        }
        let _ = tx.send((rev, result.0, result.1));
        ctx.data_mut(|d| {
            d.remove::<bool>(Id::unique(IMAGE_POLICY_BUSY));
            // Let the normal poll obtain a fresh image observation.
            let cache = d.get_temp_mut_or_default::<OutputCache>(Id::unique("display-live-output-snapshot"));
            cache.at = None;
            if let Some(notice) = notice {
                d.insert_temp(Id::unique("display-route-notice"), notice);
            }
        });
        IMAGE_SCALE_APPLYING.store(false, Ordering::Release);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
}

#[cfg(target_os = "linux")]
fn queue_scoped_drift_image_edit(
    bp: &mut BigPicture,
    f: &Frame,
    ctx: &egui::Context,
    edit: &ImageDriftEdit,
    next: dock_profile::ScalingMode,
) {
    let receipt = dock_profile::dock_receipt();
    let mode_snapshot = dock_profile::mode_snapshot();
    let cache = ctx.data(|d| d.get_temp::<OutputCache>(Id::unique("display-live-output-snapshot")));
    let check = DriftInputCheck {
        demo: f.app.demo,
        exiting: f.app.exiting,
        will_discard: ctx.will_discard(),
        focused: crate::bigpicture::handoff::focused(ctx),
        in_settings_display: bp.page() == Page::Settings && bp.settings.section == DISPLAY,
        in_game: bp.in_game(),
        live_session: dock_profile::live_dock_session(),
        mode_preview_pending: display_mode_preview_pending(bp),
        viewport: ctx.viewport_id(),
        visit: bp.page_focus_epoch,
        frame: ctx.cumulative_frame_nr(),
        panel_change: panel_change_snapshot(),
        now: Instant::now(),
        wake: current_wake_epoch(),
        mode_snapshot: &mode_snapshot,
        receipt: &receipt,
        cache: cache.as_ref(),
    };
    if !admit_drift_image_edit(edit, next, check) {
        if display_inputs_admitted(f.app.demo, f.app.exiting, ctx.will_discard(), check.focused)
            && check.in_settings_display && !check.in_game && check.live_session
        {
            f_busy_notice(ctx);
        }
        return;
    }
    use std::sync::atomic::Ordering;
    if IMAGE_SCALE_APPLYING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        f_busy_notice(ctx);
        return;
    }
    ctx.data_mut(|d| d.insert_temp(Id::unique(IMAGE_POLICY_BUSY), true));
    let (tx, rx) = std::sync::mpsc::channel();
    bp.settings.dock_revision = bp.settings.dock_revision.wrapping_add(1);
    let rev = bp.settings.dock_revision;
    ctx.data_mut(|d| d.insert_temp(Id::unique("display-edit-awaiting-save"), rev));
    bp.settings.dock_rx = Some(rx);
    let ctx = ctx.clone();
    let edit = edit.clone();
    f.app._rt.spawn_blocking(move || {
        use display_ergonomics::live_output::{snapshot, unique_image_output};
        let persisted = dock_profile::DockStateMachine::load_from_disk();
        let outputs = snapshot();
        let mut result = (persisted, Vec::new());
        let old = unique_image_output(&outputs, &edit.observed.id).filter(|out| {
            out.same_image_as(&edit.observed)
                && out.image_scale_for(&edit.drift.saved_plan).is_none()
        });
        let before_receipt = dock_profile::dock_receipt();
        let mut notice = None;
        if let Some(old) = old.filter(|out| {
            current_wake_epoch() == edit.observation.wake_epoch
                && panel_change_snapshot() == (None, edit.readback_after)
                && edit.receipt.same_image_scope(&before_receipt)
                && before_receipt.requested.is_none()
                && before_receipt.observed_scale_drift() == Some(&edit.drift)
                && before_receipt.image_output_generation(out).is_some()
        }) {
            let mut expected = edit.drift.saved_plan.clone();
            expected.scaling = next;
            if let Err(error) = dock_profile::enqueue_drift_image_scale(&edit.receipt, old, next) {
                notice = Some(error);
            } else {
                result = dock_profile::refresh_dock_linux();
                let receipt = dock_profile::dock_receipt();
                let after = snapshot();
                let seen = unique_image_output(&after, &old.id);
                let same_turn = current_wake_epoch() == edit.observation.wake_epoch
                    && panel_change_snapshot() == (None, edit.readback_after)
                    && edit.receipt.same_image_scope(&receipt);
                if result.0.active_plan() == &expected
                    && image_route_confirmed(&expected, &receipt)
                    && same_turn
                    && seen.is_some_and(|out| {
                        receipt.image_output_generation(out).is_some()
                            && out.image_scale_for(&expected).is_some()
                    })
                {
                    if next == dock_profile::ScalingMode::Auto {
                        ctx.data_mut(|d| {
                            let manual = d.get_temp_mut_or_default::<ImageManualBaselines>(
                                Id::unique(IMAGE_MANUAL_BASELINES),
                            );
                            manual.retain(|(id, _, _)| id != &old.id);
                            if manual.len() >= 8 { manual.remove(0); }
                            manual.push((old.id.clone(), receipt, edit.drift.saved_plan.scaling));
                        });
                    }
                } else {
                    // Roll back only if our new ticket actually landed on the same head,
                    // restoring the exact observed drifted scale (never a guessed value).
                    let mut restored = false;
                    if let Some(applied) = seen.filter(|out| {
                        same_turn
                            && receipt.requested.as_ref() == Some(&expected)
                            && receipt.image_output_generation(out).is_some()
                            && out.may_restore_image(old, &expected)
                    }) && dock_profile::enqueue_observed_scale_rollback(
                        &receipt,
                        applied,
                        old,
                        &edit.drift.saved_plan,
                    )
                    .is_ok()
                    {
                        result = dock_profile::refresh_dock_linux();
                        let rollback_outputs = snapshot();
                        let rollback_receipt = dock_profile::dock_receipt();
                        restored = result.0.active_plan().scaling == edit.drift.saved_plan.scaling
                            && receipt.same_image_scope(&rollback_receipt)
                            && rollback_receipt.requested.is_none()
                            && rollback_receipt.observed_scale_drift() == Some(&edit.drift)
                            && unique_image_output(&rollback_outputs, &old.id).is_some_and(|out| {
                                rollback_receipt.image_output_generation(out).is_some()
                                    && out.same_image_as(old)
                            });
                    }
                    notice = Some(format!(
                        "{} ({})",
                        if restored {
                            t!("Image scaling failed; previous setting restored.")
                        } else {
                            t!("Image scale change was not confirmed. Check the current display.")
                        },
                        receipt.detail
                    ));
                }
            }
        } else {
            notice = Some(t!("External display changed; no image scaling setting was applied.").to_owned());
        }
        let _ = tx.send((rev, result.0, result.1));
        ctx.data_mut(|d| {
            d.remove::<bool>(Id::unique(IMAGE_POLICY_BUSY));
            let cache = d.get_temp_mut_or_default::<OutputCache>(Id::unique("display-live-output-snapshot"));
            cache.at = None;
            if let Some(notice) = notice {
                d.insert_temp(Id::unique("display-route-notice"), notice);
            }
        });
        IMAGE_SCALE_APPLYING.store(false, Ordering::Release);
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
}

/// Sample the serialized external DP/HDMI reconciliation worker (`#[cfg(target_os = "linux")]`).
pub(super) fn start_dock_probe(
    f: &Frame,
    ctx: egui::Context,
    revision: u64,
) -> std::sync::mpsc::Receiver<(u64, dock_profile::DockStateMachine, Vec<dock_profile::ExternalDisplayProbe>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let demo = f.app.demo;
    f.app._rt.spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        let (machine,probes) = if !demo && dock_profile::live_dock_session() {
            dock_profile::refresh_dock_linux()
        } else { (dock_profile::DockStateMachine::load_from_disk(),Vec::new()) };
        #[cfg(not(target_os = "linux"))]
        let (machine,probes) = { let _=demo; (dock_profile::DockStateMachine::load_from_disk(),Vec::new()) };
        let _ = tx.send((revision,machine,probes));
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    });
    rx
}

use display_ergonomics::ViewScalePreference;
use std::time::{Duration, Instant};

const DISPLAY_VIEW_SCALE_PREVIEW_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq)]
enum ScaleEdit {
    Text { expected: u8, next: u8 },
    View { expected: ViewScalePreference, next: ViewScalePreference },
}

impl ScaleEdit {
    fn unchanged(self) -> bool {
        match self {
            Self::Text { expected, next } => expected == next,
            Self::View { expected, next } => expected == next,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScaleFocusOwner {
    Auto,
    ManualView,
    Text,
}

impl ScaleFocusOwner {
    const fn row_key(self) -> &'static str {
        match self {
            Self::Auto => "disp-auto-ui-scale",
            Self::ManualView => "gen-scale",
            Self::Text => "disp-acc-text-scale",
        }
    }

    fn row(self, section: usize) -> Id {
        Id::unique(("bp-set-row", section, self.row_key()))
    }

    fn returns_to_display(self, section: usize) -> bool {
        section == DISPLAY && matches!(self, Self::Auto | Self::ManualView)
    }

    fn owns_display_preview_focus(self, current: Option<Id>) -> bool {
        [self.row(DISPLAY),
            Id::unique(("bp-set-row", DISPLAY, "disp-scale-save")),
            Id::unique(("bp-set-row", DISPLAY, "disp-scale-cancel"))]
            .into_iter().any(|id| current == Some(id))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SettingsScalePreview {
    section: usize,
    frame: u64,
    visit: u64,
    owner: ScaleFocusOwner,
    edit: ScaleEdit,
    deadline: Option<Instant>,
}

impl SettingsScalePreview {
    pub(super) fn text(self) -> Option<(u8, u8)> {
        match self.edit {
            ScaleEdit::Text { expected, next } => Some((expected, next)),
            _ => None,
        }
    }

    pub(super) fn view(self) -> Option<(ViewScalePreference, ViewScalePreference)> {
        match self.edit {
            ScaleEdit::View { expected, next } => Some((expected, next)),
            _ => None,
        }
    }

    pub(super) fn matches_saved(self, text: u8, view: Option<ViewScalePreference>) -> bool {
        match self.edit {
            ScaleEdit::Text { expected, .. } => expected == text,
            ScaleEdit::View { expected, .. } => Some(expected) == view,
        }
    }

    fn is_current(self, section: usize, frame: u64, now: Instant) -> bool {
        self.section == section && frame.saturating_sub(self.frame) <= 1 && self.frame <= frame
            && self.deadline.is_none_or(|deadline| now < deadline)
    }

    fn matches_review(self, visit: u64, shown: Self) -> bool {
        self.visit == visit && Self { frame: shown.frame, ..self } == shown
    }
}

fn scale_preview_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-settings-scale-local-preview", ctx.viewport_id()))
}

/// Supply the saved state through the same visit and frame checks as a real
/// appearance read. A first read *after* staging a draft would retire it.
#[cfg(test)]
pub(super) fn prime_scale_appearance_for_test(bp: &BigPicture, ctx: &egui::Context) {
    let visit = AppearanceVisit::capture(bp, ctx).expect("active Accessibility visit");
    let frame = ctx.cumulative_frame_nr();
    let (sample, config) = sample_accessibility_appearance(
        appearance_readback(ctx), visit, frame, AppearanceRead::Paint,
        || Ok(bp.settings.accessibility_cfg.clone()),
    ).expect("synthetic appearance read");
    if let Some(config) = config {
        assert_eq!(config, bp.settings.accessibility_cfg);
    }
    assert!(sample.current(visit, frame) && sample.can_edit(frame));
    let id = appearance_readback_id(ctx);
    ctx.data_mut(|d| d.insert_temp(id, sample));
}

#[cfg(test)]
pub(super) fn seed_text_scale_preview_for_test(
    ctx: &egui::Context, section: usize, visit: u64, expected: u8, next: u8,
) {
    let id = scale_preview_id(ctx);
    let draft = SettingsScalePreview {
        section,
        frame: ctx.cumulative_frame_nr(),
        visit,
        owner: ScaleFocusOwner::Text,
        edit: ScaleEdit::Text { expected, next },
        deadline: None,
    };
    ctx.data_mut(|d| d.insert_temp(id, draft));
}



fn accessibility_scale_preview_revision_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-accessibility-scale-preview-revision", ctx.viewport_id()))
}

pub(super) fn scale_preview(ctx: &egui::Context, section: usize) -> Option<SettingsScalePreview> {
    let frame = ctx.cumulative_frame_nr();
    let id = scale_preview_id(ctx);
    let now = Instant::now();
    ctx.data(|d| d.get_temp::<SettingsScalePreview>(id))
        .filter(|p| p.is_current(section, frame, now))
}

// Row actions run after layout. The saved preference alone cannot tell
// whether the temporary value used to calculate a step is still current.
#[derive(Clone, Copy)]
pub(super) struct ScaleRowPaint {
    section: usize,
    visit: u64,
    viewport: egui::ViewportId,
    appearance: Option<AppearanceTicket>,
    pub(super) preview: Option<SettingsScalePreview>,
}

impl ScaleRowPaint {
    pub(super) fn capture(bp: &BigPicture, ctx: &egui::Context) -> Self {
        let section = bp.settings.section;
        let appearance = (section == ACCESSIBILITY && bp.is_steam_skin())
            .then(|| appearance_readback(ctx).map(|a| a.ticket)).flatten();
        Self { section, visit: bp.page_focus_epoch, viewport: ctx.viewport_id(), appearance, preview: scale_preview(ctx, section) }
    }

    fn current(self, bp: &BigPicture, ctx: &egui::Context) -> bool {
        if self.section != bp.settings.section || self.visit != bp.page_focus_epoch
            || self.viewport != ctx.viewport_id() { return false; }
        let id = scale_preview_id(ctx);
        let stored = ctx.data(|d| d.get_temp::<SettingsScalePreview>(id));
        match (self.preview, stored) {
            (None, None) => true,
            (Some(shown), Some(live)) => live.matches_review(self.visit, shown)
                && live.is_current(self.section, ctx.cumulative_frame_nr(), Instant::now()),
            _ => false,
        }
    }
}

/// First entry into a native Display view-scale review, independent of the
/// temporary tier. A new window, login, wake or viewport geometry cannot
/// inherit the old scroll coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayScaleAnchorScope {
    owner: model::SteamId,
    login: u64,
    connection: Option<u64>,
    visit: u64,
    opened: u64,
    wake: u64,
    viewport: egui::ViewportId,
    bounds: Rect,
    pixels_per_point: f32,
}

impl DisplayScaleAnchorScope {
    fn live(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(&f.app.state)?;
        let bounds = ctx.content_rect();
        let pixels_per_point = ctx.pixels_per_point();
        (bp.active && !bp.in_game() && bp.settings.section == DISPLAY
            && scale_changes_allowed(bp, f, ctx) && listed_dropdown_root(bp)
            && !bp.is_surface_pin_restricted(crate::bigpicture::system::family_pin::RestrictedSurface::Settings)
            && f.app.state.launch_epoch != 0 && !f.app.login.cancelling
            && f.app.login.signing_in.is_none()
            && ctx.viewport_id() == egui::ViewportId::ROOT && !ctx.will_discard()
            && bounds.is_finite() && bounds.is_positive()
            && pixels_per_point.is_finite() && pixels_per_point > 0.0)
            .then_some(Self {
                owner, login: f.app.state.launch_epoch, connection: f.app.state.connection_attempt,
                visit: bp.page_focus_epoch, opened: bp.page_since.to_bits(),
                wake: crate::bigpicture::screen_saver::saver_wake_epoch(),
                viewport: ctx.viewport_id(), bounds, pixels_per_point,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayScaleAnchor {
    scope: DisplayScaleAnchorScope,
    first_owner: ScaleFocusOwner,
    scroll: (f32, f32),
    preview: SettingsScalePreview,
    retired: bool,
}

impl DisplayScaleAnchor {
    fn matches(self, preview: SettingsScalePreview) -> bool {
        self.preview.matches_review(self.scope.visit, preview)
    }

    fn advance(
        prior: Option<SettingsScalePreview>, stored: Option<Self>,
        scope: Option<DisplayScaleAnchorScope>, scroll: (f32, f32),
        next: SettingsScalePreview,
    ) -> Option<Self> {
        let (expected, _) = next.view()?;
        if !next.owner.returns_to_display(next.section) { return None; }
        if let Some(prior) = prior {
            // The original anchor, not a preview-tier viewport, owns Back.
            // A retired anchor cannot be recaptured midway through a review.
            let origin = stored.filter(|a| a.matches(prior)
                && prior.view().is_some_and(|(old, _)| old == expected))?;
            let retired = origin.retired || scope != Some(origin.scope) || next.visit != origin.scope.visit;
            return Some(Self { preview: next, retired, ..origin });
        }
        let scope = scope.filter(|scope| next.visit == scope.visit)?;
        (scroll.0.is_finite() && scroll.1.is_finite() && scroll.0 >= 0.0 && scroll.1 >= 0.0)
            .then_some(Self { scope, first_owner: next.owner, scroll, preview: next, retired: false })
    }

    fn restore_if_current(
        self, scope: Option<DisplayScaleAnchorScope>, saved: Option<ViewScalePreference>,
    ) -> Option<Self> {
        (!self.retired && scope == Some(self.scope) && self.preview.view().is_some_and(|(expected, _)|
            saved == Some(expected))).then_some(self)
    }

    fn restore(self, bp: &mut BigPicture) -> ScaleFocusOwner {
        if self.retired { return self.preview.owner; }
        let scroller = bp.scroller("rows");
        // Do not substitute the preview's geometry or clamp against its
        // height. The real restored rows subsequently reveal this owner and
        // Scroller::clamp(height, view) applies the current legal endpoints.
        scroller.pos = self.scroll.0;
        scroller.target = self.scroll.1;
        self.first_owner
    }
}

fn display_scale_anchor_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-display-scale-origin-anchor", ctx.viewport_id()))
}

fn display_scale_anchor(ctx: &egui::Context) -> Option<DisplayScaleAnchor> {
    let id = display_scale_anchor_id(ctx);
    ctx.data(|d| d.get_temp::<DisplayScaleAnchor>(id))
}

fn retire_display_scale_anchor(ctx: &egui::Context) {
    let id = display_scale_anchor_id(ctx);
    ctx.data_mut(|d| {
        // Keep a tombstone only until this draft ends. A later tier or B
        // cannot reinterpret a real navigation departure as a fresh origin.
        if let Some(anchor) = d.get_temp::<DisplayScaleAnchor>(id) {
            d.insert_temp(id, DisplayScaleAnchor { retired: true, ..anchor });
        }
    });
}

#[derive(Clone, Copy)]
struct RetiredDisplayScaleFocus {
    visit: u64,
    frame: u64,
    owner: ScaleFocusOwner,
    // On expiration redirect only a control that belonged to that preview.
    // When Back went to the rail, the existing rail handoff is the witness.
    expired_in_body: bool,
    anchor: Option<DisplayScaleAnchor>,
}

impl RetiredDisplayScaleFocus {
    fn target(self, visit: u64, frame: u64, current: Option<Id>, returned_to_rail: bool) -> Option<ScaleFocusOwner> {
        (self.visit == visit && self.frame == frame
            && if self.expired_in_body { self.owner.owns_display_preview_focus(current)
                || self.anchor.is_some_and(|anchor| !anchor.retired
                    && anchor.first_owner.owns_display_preview_focus(current)) }
                else { returned_to_rail })
            .then_some(self.owner)
    }
}

fn retired_display_scale_focus_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-display-retired-scale-preview-focus", ctx.viewport_id()))
}

#[derive(Clone, Copy)]
struct RetiredAccessibilityScaleFocus {
    visit: u64,
    frame: u64,
    owner: ScaleFocusOwner,
}

impl RetiredAccessibilityScaleFocus {
    fn target(self, visit: u64, frame: u64, current: Option<Id>, returned_to_rail: bool,
        navigated: bool) -> Option<ScaleFocusOwner>
    {
        let retired_action = ["disp-scale-save", "disp-scale-cancel"].into_iter()
            .any(|key| current == Some(Id::unique(("bp-set-row", ACCESSIBILITY, key))));
        (self.visit == visit && self.frame == frame && !navigated
            && (returned_to_rail || retired_action)).then_some(self.owner)
    }
}

fn retired_accessibility_scale_focus_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-accessibility-retired-scale-focus", ctx.viewport_id()))
}

fn clear_scale_preview(ctx: &egui::Context) {
    let preview_id = scale_preview_id(ctx);
    let return_id = retired_display_scale_focus_id(ctx);
    let access_return_id = retired_accessibility_scale_focus_id(ctx);
    let anchor_id = display_scale_anchor_id(ctx);
    ctx.data_mut(|d| {
        d.remove::<SettingsScalePreview>(preview_id);
        d.remove::<RetiredDisplayScaleFocus>(return_id);
        d.remove::<RetiredAccessibilityScaleFocus>(access_return_id);
        d.remove::<DisplayScaleAnchor>(anchor_id);
    });
}

fn take_scale_preview(
    ctx: &egui::Context, section: usize, visit: u64, shown: SettingsScalePreview,
) -> Option<SettingsScalePreview> {
    let preview = scale_preview(ctx, section)?;
    if !preview.matches_review(visit, shown) { return None; }
    clear_scale_preview(ctx);
    Some(preview)
}

fn take_cancelled_scale_preview(
    ctx: &egui::Context, section: usize, visit: u64, shown: SettingsScalePreview,
    scope: Option<DisplayScaleAnchorScope>, saved: Option<ViewScalePreference>,
) -> Option<(SettingsScalePreview, Option<DisplayScaleAnchor>)> {
    let anchor = display_scale_anchor(ctx).filter(|a| a.matches(shown))
        .and_then(|a| a.restore_if_current(scope, saved));
    let preview = take_scale_preview(ctx, section, visit, shown)?;
    Some((preview, anchor))
}

fn take_retired_display_scale_focus(ctx: &egui::Context) -> Option<RetiredDisplayScaleFocus> {
    let id = retired_display_scale_focus_id(ctx);
    ctx.data_mut(|d| {
        let retired = d.get_temp::<RetiredDisplayScaleFocus>(id);
        d.remove::<RetiredDisplayScaleFocus>(id);
        retired
    })
}

pub(super) fn scale_preview_in_body(bp: &BigPicture) -> bool {
    let Some(current) = bp.focus.current.or(bp.settings.last_focus) else { return false; };
    if !crate::bigpicture::is_bar_id(current) && !(0..=VOICE_READOUT).any(|i| current == nav_id(i)) {
        return true;
    }
    // Focus::begin already moved geometrically to the rail. The column
    // router will return this Left to the registered slider, but only after
    // layout. Retiring Auto's manual draft here would remove that very row.
    let section = bp.settings.section;
    if !matches!(section, DISPLAY | ACCESSIBILITY) || bp.focus.last_dir != Some(Dir::Left)
        || bp.focus.by_pointer || settings_dropdown_open(bp)
    {
        return false;
    }
    bp.focus.direction_source().is_some_and(|(source, _)| {
        bp.settings.last_focus == Some(source)
            && [ScaleFocusOwner::ManualView, ScaleFocusOwner::Text].into_iter()
                .any(|owner| owner.row(section) == source)
            && bp.settings.choice_ids.contains(&source)
            && bp.settings.choice_can_step_left.contains(&source)
    })
}

pub(super) fn refresh_scale_preview(
    ctx: &egui::Context, section: usize, visit: u64, keep: bool,
) -> Option<SettingsScalePreview> {
    let frame = ctx.cumulative_frame_nr();
    let id = scale_preview_id(ctx);
    let return_id = retired_display_scale_focus_id(ctx);
    let access_return_id = retired_accessibility_scale_focus_id(ctx);
    let anchor_id = display_scale_anchor_id(ctx);
    let now = Instant::now();
    let live = ctx.data_mut(|d| {
        // Navigation can restore the same section and row on the next frame.
        // Retire the old visit before layout or focus restoration can reuse it.
        let prior = d.get_temp::<SettingsScalePreview>(id);
        if prior.is_some_and(|p| p.visit != visit) {
            d.remove::<SettingsScalePreview>(id);
            d.remove::<RetiredDisplayScaleFocus>(return_id);
            d.remove::<RetiredAccessibilityScaleFocus>(access_return_id);
            d.remove::<DisplayScaleAnchor>(anchor_id);
            return None;
        }
        if let Some(p) = prior.filter(|p| keep && p.is_current(section, frame, now)) {
            let refreshed = SettingsScalePreview { frame, ..p };
            d.insert_temp(id, refreshed);
            d.remove::<RetiredDisplayScaleFocus>(return_id);
            d.remove::<RetiredAccessibilityScaleFocus>(access_return_id);
            return Some(refreshed);
        }
        d.remove::<SettingsScalePreview>(id);
        let anchor = d.get_temp::<DisplayScaleAnchor>(anchor_id);
        d.remove::<DisplayScaleAnchor>(anchor_id);
        if let Some(p) = prior {
            d.remove::<RetiredDisplayScaleFocus>(return_id);
            d.remove::<RetiredAccessibilityScaleFocus>(access_return_id);
            if p.section == ACCESSIBILITY && section == ACCESSIBILITY
                && frame.checked_sub(p.frame).is_some_and(|age| age <= 1)
            {
                d.insert_temp(access_return_id, RetiredAccessibilityScaleFocus {
                    visit: p.visit, frame, owner: p.owner,
                });
            }
            if p.section == section && p.owner.returns_to_display(section) && p.frame <= frame
            {
                d.insert_temp(return_id, RetiredDisplayScaleFocus {
                    visit: p.visit,
                    frame,
                    owner: p.owner,
                    expired_in_body: keep,
                    anchor: anchor.filter(|a| a.matches(p)).map(|a| DisplayScaleAnchor {
                        retired: a.retired || !frame.checked_sub(p.frame).is_some_and(|age| age <= 1),
                        ..a
                    }),
                });
            }
        } else if section != DISPLAY {
            d.remove::<RetiredDisplayScaleFocus>(return_id);
        }
        // Keep an exact same-frame receipt across a second layout pass only.
        if section != ACCESSIBILITY || d.get_temp::<RetiredAccessibilityScaleFocus>(access_return_id)
            .is_some_and(|r| r.visit != visit || r.frame != frame)
        {
            d.remove::<RetiredAccessibilityScaleFocus>(access_return_id);
        }
        None
    });
    if let Some(deadline) = live.and_then(|p| p.deadline) {
        ctx.request_repaint_after(deadline.saturating_duration_since(now));
    }
    live
}

fn focus_scale_row(bp: &mut BigPicture, section: usize, owner: ScaleFocusOwner) {
    let row = owner.row(section);
    if bp.focus.current != Some(row) {
        bp.settings.last_row_index = None;
    }
    bp.focus.redirect_direction(row);
    bp.settings.last_focus = Some(row);
    // The caller may restore the first preview's scroll; native row-follow
    // then uses the actual current layout to reveal this semantic row.
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
}

fn restore_retired_accessibility_scale_focus(
    bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, rows: &[Row], ticket: Option<AppearanceTicket>,
) {
    if ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let id = retired_accessibility_scale_focus_id(ctx);
    let receipt = ctx.data_mut(|d| {
        let value = d.get_temp::<RetiredAccessibilityScaleFocus>(id);
        d.remove::<RetiredAccessibilityScaleFocus>(id);
        value
    });
    let Some(receipt) = receipt else { return; };
    if !appearance_edit_allowed(bp, f, ctx, ticket) || !bp.is_steam_skin()
        || bp.page() != Page::Settings || bp.settings.section != ACCESSIBILITY
        || !listed_dropdown_root(bp) || settings_dropdown_open(bp)
        || settings_dropdown_closed_this_frame(bp, ctx)
    { return; }
    let rail = nav_id(ACCESSIBILITY);
    let current = bp.focus.current.or(bp.settings.last_focus);
    let returned_to_rail = bp.focus.current == Some(rail) && bp.settings.last_focus == Some(rail)
        && bp.settings.last_row_index.is_none();
    if let Some(owner) = receipt.target(bp.page_focus_epoch, ctx.cumulative_frame_nr(), current,
        returned_to_rail, bp.focus.last_dir.is_some() || bp.focus.by_pointer)
        && rows.iter().any(|row| matches!(row,
            Row::Choice { key, .. } | Row::Toggle { key, .. } if key == owner.row_key()))
    {
        bp.focus.take_press();
        focus_scale_row(bp, ACCESSIBILITY, owner);
        ctx.request_repaint();
    }
}

#[test]
fn w52_accessibility_retired_scale_returns_only_same_visit_and_actual_owner() {
    let rail = nav_id(ACCESSIBILITY);
    let cancel = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-scale-cancel"));
    let save = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-scale-save"));
    for owner in [ScaleFocusOwner::ManualView, ScaleFocusOwner::Auto, ScaleFocusOwner::Text] {
        let p = RetiredAccessibilityScaleFocus { visit: 12, frame: 31, owner };
        assert_eq!(p.target(12, 31, Some(rail), true, false), Some(owner));
        assert_eq!(p.target(12, 31, Some(cancel), false, false), Some(owner));
        assert_eq!(p.target(12, 31, Some(save), false, false), Some(owner));
        assert_eq!(p.target(13, 31, Some(rail), true, false), None);
        assert_eq!(p.target(12, 32, Some(rail), true, false), None);
        assert_eq!(p.target(12, 31, Some(rail), true, true), None);
        assert_eq!(p.target(12, 31, Some(rail), false, false), None);
        assert_eq!(p.target(12, 31, Some(Id::new("other")), false, false), None);
    }
}

#[test]
fn w52_accessibility_actual_preview_retirement_is_visit_scoped_and_preserves_text() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let saved = ViewScalePreference::Manual(1.42);
    let auto = saved.request_auto(true).unwrap();
    let key = scale_preview_id(&ctx);
    let retirement = retired_accessibility_scale_focus_id(&ctx);
    let text = 135;
    for (owner, edit, baseline) in [
        (ScaleFocusOwner::ManualView, ScaleEdit::View { expected: saved, next: ViewScalePreference::Manual(1.25) }, saved),
        (ScaleFocusOwner::Auto, ScaleEdit::View { expected: saved, next: auto }, saved),
        (ScaleFocusOwner::ManualView, ScaleEdit::View { expected: auto, next: ViewScalePreference::Manual(1.25) }, auto),
        (ScaleFocusOwner::Text, ScaleEdit::Text { expected: text, next: 145 }, saved),
    ] {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let frame = ctx.cumulative_frame_nr();
            let p = SettingsScalePreview { section: ACCESSIBILITY, frame, visit: 12, owner, edit, deadline: None };
            assert!(p.matches_saved(text, Some(baseline)));
            if matches!(edit, ScaleEdit::View { .. }) {
                assert!(p.text().is_none());
                assert!(!p.matches_saved(text, Some(ViewScalePreference::Manual(1.0))));
            } else {
                assert!(p.view().is_none());
                assert!(!p.matches_saved(100, Some(saved)));
            }
            ctx.data_mut(|d| d.insert_temp(key, p));
            assert_eq!(refresh_scale_preview(ctx, ACCESSIBILITY, 12, true), Some(p));
            assert!(ctx.data(|d| d.get_temp::<RetiredAccessibilityScaleFocus>(retirement)).is_none());
            assert!(refresh_scale_preview(ctx, ACCESSIBILITY, 12, false).is_none());
            assert!(ctx.data(|d| d.get_temp::<SettingsScalePreview>(key)).is_none());
            let retired = ctx.data(|d| d.get_temp::<RetiredAccessibilityScaleFocus>(retirement)).unwrap();
            assert_eq!(retired.target(12, frame, Some(nav_id(ACCESSIBILITY)), true, false), Some(owner));
            assert!(refresh_scale_preview(ctx, ACCESSIBILITY, 13, false).is_none());
            assert!(ctx.data(|d| d.get_temp::<RetiredAccessibilityScaleFocus>(retirement)).is_none());
            assert!(take_scale_preview(ctx, ACCESSIBILITY, 12, p).is_none());
        });
        textures.finish(&mut out);
    }
    assert_eq!(auto.request_auto(false), Some(saved));
    assert_eq!(text, 135);
}

fn restore_retired_display_scale_focus(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    let rail = nav_id(DISPLAY);
    let current = bp.focus.current.or(bp.settings.last_focus);
    let directional_or_pointer = bp.focus.last_dir.is_some() || bp.focus.by_pointer;
    // A directional/pointer departure can occur after the layout's refresh.
    // Retire it now so a quiet next frame cannot mistake it for Back.
    if current == Some(rail) && directional_or_pointer && !scale_preview_in_body(bp)
        && scale_preview(ctx, DISPLAY).is_some_and(|p| p.owner.returns_to_display(DISPLAY))
    {
        clear_scale_preview(ctx);
        ctx.request_repaint();
        return;
    }
    if ctx.will_discard() { return; }
    let scope = DisplayScaleAnchorScope::live(bp, f, ctx);
    let saved = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
    if let Some(anchor) = display_scale_anchor(ctx) {
        let related = [ScaleFocusOwner::Auto, ScaleFocusOwner::ManualView].into_iter()
            .any(|owner| owner.owns_display_preview_focus(current))
            || (current == Some(rail) && scale_preview_in_body(bp));
        // Genuine navigation to another row or another scope invalidates only
        // this origin. Another tier must not manufacture a fresh origin.
        if anchor.restore_if_current(scope, saved).is_none() || !related {
            retire_display_scale_anchor(ctx);
        }
    }
    let Some(mut return_focus) = take_retired_display_scale_focus(ctx) else { return; };
    if !scale_changes_allowed(bp, f, ctx) || bp.settings.section != DISPLAY
        || !listed_dropdown_root(bp) || settings_dropdown_open(bp)
        || settings_dropdown_closed_this_frame(bp, ctx)
        || bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale).is_none()
    {
        return;
    }
    if let Some(anchor) = return_focus.anchor {
        // A real origin was once present, but a different owner, page,
        // geometry, saved baseline or departure must not restore even focus.
        return_focus.anchor = anchor.restore_if_current(scope, saved);
        if return_focus.anchor.is_none() { return; }
    }
    apply_retired_scale_focus(bp, ctx, return_focus);
}

fn apply_retired_scale_focus(bp: &mut BigPicture, ctx: &egui::Context, return_focus: RetiredDisplayScaleFocus) {
    if return_focus.anchor.is_some_and(|a| a.retired) { return; }
    let rail = nav_id(DISPLAY);
    let current = bp.focus.current.or(bp.settings.last_focus);
    let owner_row = return_focus.owner.row(DISPLAY);
    // Left/right came from the old slider before its preview expired.
    // A hovered Save/Cancel is also about to disappear. Do not allow an
    // old numeric row index to select an unrelated control in its place.
    let queued_step = bp.settings.pending_step.is_some_and(|(id, _)| id == owner_row && current == Some(id));
    let retired_action = current != Some(owner_row) && return_focus.owner.owns_display_preview_focus(current);
    if (bp.focus.last_dir.is_some() || bp.focus.by_pointer)
        && !(return_focus.expired_in_body && (queued_step || retired_action)) {
        return;
    }
    // Settings Back redirects both focus fields to this rail and clears the
    // row index. Do not take over a real pointer/directional rail move.
    let returned_to_rail = bp.focus.current == Some(rail)
        && bp.settings.last_focus == Some(rail) && bp.settings.last_row_index.is_none();
    if let Some(owner) = return_focus.target(bp.page_focus_epoch, ctx.cumulative_frame_nr(), current, returned_to_rail) {
        // Back/expiry can never also trigger Save or another control.
        bp.focus.take_press();
        let owner = return_focus.anchor.map_or(owner, |anchor| anchor.restore(bp));
        focus_scale_row(bp, DISPLAY, owner);
        ctx.request_repaint();
    }
}

fn scale_changes_allowed(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
    matches!(bp.page(), Page::Settings) && !f.app.demo && !f.app.exiting
        && crate::bigpicture::handoff::focused(ctx)
}

fn stage_scale(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, edit: ScaleEdit, owner: ScaleFocusOwner) {
    if !scale_changes_allowed(bp, f, ctx) { return; }
    let section = bp.settings.section;
    let prior = scale_preview(ctx, section);
    let stored = display_scale_anchor(ctx);
    let scope = DisplayScaleAnchorScope::live(bp, f, ctx);
    let scroll = {
        let scroller = bp.scroller("rows");
        (scroller.pos, scroller.target)
    };
    clear_scale_preview(ctx);
    if !edit.unchanged() {
        let deadline = owner.returns_to_display(section)
            .then(|| Instant::now() + DISPLAY_VIEW_SCALE_PREVIEW_TTL);
        let preview = SettingsScalePreview {
            section, frame: ctx.cumulative_frame_nr(), visit: bp.page_focus_epoch, owner, edit, deadline,
        };
        let id = scale_preview_id(ctx);
        let anchor_id = display_scale_anchor_id(ctx);
        let anchor = DisplayScaleAnchor::advance(prior, stored, scope, scroll, preview);
        let access_revision = (section == ACCESSIBILITY).then(|| accessibility_scale_preview_revision_id(ctx));
        if deadline.is_some() { ctx.request_repaint_after(DISPLAY_VIEW_SCALE_PREVIEW_TTL); }
        ctx.data_mut(|d| {
            if let Some(revision_id) = access_revision {
                let next = d.get_temp::<u64>(revision_id).map_or(1, |old| old.wrapping_add(1));
                d.insert_temp(revision_id, next);
            }
            d.insert_temp(id, preview);
            if let Some(anchor) = anchor { d.insert_temp(anchor_id, anchor); }
        });
    }
    focus_scale_row(bp, section, owner);
    ctx.request_repaint();
}

fn stage_view_scale_from(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, expected: ViewScalePreference,
    next: ViewScalePreference, owner: ScaleFocusOwner, paint: ScaleRowPaint,
) {
    if !paint.current(bp, ctx) || (bp.settings.section == ACCESSIBILITY && bp.is_steam_skin()
        && !appearance_edit_allowed(bp, f, ctx, paint.appearance)) {
        ctx.request_repaint();
        return;
    }
    if bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale) != Some(expected) { return; }
    stage_scale(bp, f, ctx, ScaleEdit::View { expected, next }, owner);
}

pub(super) fn stage_view_scale(
    bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, expected: ViewScalePreference, next: ViewScalePreference,
    paint: ScaleRowPaint,
) {
    stage_view_scale_from(bp, f, ctx, expected, next, ScaleFocusOwner::ManualView, paint);
}

use super::super::steam_ui::settings_paint::SettingsPaintPass;

type SettingsLayoutScale = (SettingsPaintPass, f32, Option<f32>);

fn settings_layout_scale_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-settings-layout-scale", ctx.viewport_id()))
}

/// The prospective numbers used by the row layout and Auto explanation are
/// separate from the public readback, which is emitted only after painting.
pub(super) fn record_settings_page_scale(ctx: &egui::Context, scale: Option<(f32, Option<f32>)>) {
    let stamp = SettingsPaintPass::current(ctx);
    let id = settings_layout_scale_id(ctx);
    ctx.data_mut(|d| {
        if let Some((page, css)) = scale {
            d.insert_temp(id, (stamp, page, css));
        } else {
            d.remove::<SettingsLayoutScale>(id);
        }
    });
}

fn same_pass_settings_scale(ctx: &egui::Context) -> Option<SettingsLayoutScale> {
    let stamp = SettingsPaintPass::current(ctx);
    // viewport_id takes Context state: acquire the id before entering data.
    let id = settings_layout_scale_id(ctx);
    ctx.data(|d| d.get_temp::<SettingsLayoutScale>(id))
        .filter(|(at, _, _)| *at == stamp)
}

pub(super) fn rendered_settings_scale(ctx: &egui::Context) -> Option<f32> {
    same_pass_settings_scale(ctx).and_then(|(_, _, css_physical)| css_physical)
        .filter(|scale| scale.is_finite() && *scale > 0.0)
}

pub(super) fn recorded_settings_page_scale(ctx: &egui::Context) -> Option<f32> {
    same_pass_settings_scale(ctx).map(|(_, page, _)| page).filter(|scale| scale.is_finite() && *scale > 0.0)
}

pub(super) fn auto_view_scale_status(effective: Option<f32>, restore: f32) -> String {
    let previous = format!("{}%", (restore * 100.0).round() as u32);
    match effective {
        Some(current) => t!("Automatic: {current}×; turning it off restores {previous}.",
            current = format!("{current:.2}"), previous = previous),
        None => t!("Automatic; turning it off restores {previous}.", previous = previous),
    }
}

pub(super) fn scale_preview_actions(bp: &BigPicture, ctx: &egui::Context) -> Vec<Row> {
    let Some(preview) = scale_preview(ctx, bp.settings.section) else { return Vec::new(); };
    let native_appearance = bp.settings.section == ACCESSIBILITY && bp.is_steam_skin() && bp.page() == Page::Settings;
    let native_text = native_appearance && preview.text().is_some();
    let appearance = native_appearance.then(|| {
        let visit = AppearanceVisit::capture(bp, ctx)?;
        let frame = ctx.cumulative_frame_nr();
        appearance_readback(ctx).filter(|p| p.current(visit, frame) && p.can_edit(frame))
            .map(|p| p.ticket)
    }).flatten();
    if native_appearance && appearance.is_none() { return Vec::new(); }
    let preview_label = if preview.text().is_some() { t!("Previewing text size") } else { t!("Previewing interface size") };
    vec![
        Row::Info { label: preview_label.into(), value: t!("Not saved").into() },
        action_row("disp-scale-save", icons::CHECK, t!("Save scale"), act(move |bp, f, ctx| {
            if !scale_changes_allowed(bp, f, ctx)
                || (native_appearance && !appearance_edit_allowed(bp, f, ctx, appearance)) { return; }
            let Some(preview) = take_scale_preview(ctx, bp.settings.section, bp.page_focus_epoch, preview) else { return; };
            match preview.edit {
                ScaleEdit::Text { expected, next } => {
                    let cfg = &mut bp.settings.accessibility_cfg;
                    let expected_config = cfg.clone().sanitized();
                    let result = match TEXT_SCALE_STEPS.iter().position(|&p| p == next) {
                        Some(index) if cfg.ui_text_scale_pct == expected =>
                            update_text_scale(cfg, ChoiceChange::Pick(index), |desired| {
                                display_ergonomics::commit_accessibility_appearance(&expected_config, desired)
                            }),
                        _ => Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "text scale preference changed")),
                    };
                    match result {
                        Ok(_) => {
                            super::super::steam_ui::settings_paint::publish_native_text_scale(ctx, cfg.ui_text_scale_pct);
                            let _ = crate::bigpicture::publish_decky_live_accessibility_keys(ctx, &f.app.prefs, cfg);
                        }
                        Err(error) => {
                            if native_text {
                                recheck_appearance_after_failed_save(bp, f, ctx, appearance);
                            } else {
                                reload_scale_after_failed_save(bp, f, ctx);
                            }
                            display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                        }
                    }
                }
                ScaleEdit::View { expected, next } => {
                    if bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale) == Some(expected) {
                        if !crate::bigpicture::quick_access::apply_view_scale_preference(bp, f, ctx, expected, next) {
                            reload_scale_after_failed_save(bp, f, ctx);
                        }
                    } else {
                        reload_scale_after_failed_save(bp, f, ctx);
                        f.actions.push(Action::Toast(t!("Could not save accessibility settings.").into()));
                    }
                }
            }
            focus_scale_row(bp, preview.section, preview.owner);
            ctx.request_repaint();
        })),
        action_row("disp-scale-cancel", icons::X, t!("Cancel preview"), act(move |bp, f, ctx| {
            if !scale_changes_allowed(bp, f, ctx) { return; }
            let scope = DisplayScaleAnchorScope::live(bp, f, ctx);
            let saved = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
            if let Some((preview, anchor)) = take_cancelled_scale_preview(
                ctx, bp.settings.section, bp.page_focus_epoch, preview, scope, saved)
            {
                bp.focus.take_press();
                let owner = anchor.map_or(preview.owner, |a| a.restore(bp));
                focus_scale_row(bp, preview.section, owner);
            }
            ctx.request_repaint();
        })),
    ]
}

fn reload_scale_after_failed_save(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) {
    if let Ok(observed) = display_ergonomics::read_live_scale_preferences(ctx, false) {
        // Persisted V is authoritative on the next layout. Do not turn Auto's
        // neutral calculation input into an overwrite of the legacy manual scale.
        super::super::steam_ui::settings_paint::publish_native_text_scale(ctx, observed.ui_text_scale_pct);
        let _ = crate::bigpicture::publish_decky_live_accessibility_keys(ctx, &f.app.prefs, &observed);
        bp.settings.publish_view_scale_config(observed);
    }
}


// Keep an exact readback for previously stored off-grid values. Relative
// movement first enters the next legal step in the requested direction,
// while touch and dropdown picks address exact rungs.
fn next_text_scale_pct(current: u8, change: ChoiceChange) -> Option<u8> {
    let steps = &TEXT_SCALE_STEPS;
    let index = match change {
        ChoiceChange::Pick(i) => i,
        ChoiceChange::Step(0) => return None,
        ChoiceChange::Step(delta) if delta > 0 => steps.partition_point(|&s| s <= current)
            .saturating_add(delta as usize - 1)
            .min(steps.len() - 1),
        ChoiceChange::Step(delta) => steps.partition_point(|&s| s < current)
            .saturating_sub(delta.unsigned_abs() as usize),
    };
    steps.get(index).copied().filter(|&next| next != current)
}

fn update_text_scale(
    live: &mut accessibility::AccessibilityConfig,
    change: ChoiceChange,
    write_and_read: impl FnOnce(&accessibility::AccessibilityConfig) -> std::io::Result<accessibility::AccessibilityConfig>,
) -> std::io::Result<bool> {
    let Some(next) = next_text_scale_pct(live.ui_text_scale_pct, change) else {
        return Ok(false);
    };
    let mut desired = live.clone().sanitized();
    desired.set_ui_text_scale_pct(next);
    let observed = write_and_read(&desired)?;
    if observed != desired {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "accessibility readback differed"));
    }
    *live = observed;
    Ok(true)
}

fn edit_accessibility_appearance(
    live: &mut accessibility::AccessibilityConfig,
    edit: impl FnOnce(&mut accessibility::AccessibilityConfig),
) -> std::io::Result<()> {
    let expected = live.clone().sanitized();
    let mut desired = expected.clone();
    edit(&mut desired);
    *live = display_ergonomics::commit_accessibility_appearance(&expected, &desired)?;
    Ok(())
}

// Both the native menus and the ROOT motion policy consume this action.
// Do not overwrite a newer independent edit or publish a failed readback.
fn toggle_accessibility_motion(
    live: &mut accessibility::AccessibilityConfig,
    instant: &mut bool,
    shown: (bool, bool),
    persist: impl FnOnce(&accessibility::AccessibilityConfig, &accessibility::AccessibilityConfig)
        -> std::io::Result<accessibility::AccessibilityConfig>,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    if (*instant, live.reduced_motion) != shown {
        return Err(Error::new(ErrorKind::WouldBlock, "motion settings changed"));
    }
    let expected = live.clone().sanitized();
    let mut desired = expected.clone();
    desired.reduced_motion = !(shown.0 || shown.1);
    let actual = persist(&expected, &desired)?;
    if actual.reduced_motion != desired.reduced_motion {
        return Err(Error::new(ErrorKind::WouldBlock, "motion readback differed"));
    }
    *instant = actual.reduced_motion;
    *live = actual;
    Ok(())
}


/// Publish both consumers in the same settings action, after confirmed readback.
fn apply_accessibility_motion_toggle(
    ctx: &egui::Context,
    prefs: &mut crate::app::Prefs,
    live: &mut accessibility::AccessibilityConfig,
    shown: (bool, bool),
    persist: impl FnOnce(&accessibility::AccessibilityConfig, &accessibility::AccessibilityConfig)
        -> std::io::Result<accessibility::AccessibilityConfig>,
) -> std::io::Result<()> {
    toggle_accessibility_motion(live, &mut prefs.bigpicture_instant_menus, shown, persist)?;
    let (motion, _, _) = crate::bigpicture::publish_decky_live_accessibility_keys(ctx, prefs, live);
    crate::bigpicture::paint::set_reduced_motion_ctx(ctx, motion);
    ctx.request_repaint();
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AppearanceVisit {
    viewport: egui::ViewportId,
    epoch: u64,
    since: u64,
    in_game: bool,
    wake: u64,
}

impl AppearanceVisit {
    fn capture(bp: &BigPicture, ctx: &egui::Context) -> Option<Self> {
        let viewport = ctx.viewport_id();
        (viewport == egui::ViewportId::ROOT && bp.active && bp.settings.section == ACCESSIBILITY
            && listed_dropdown_root(bp) && !bp.is_lock_screen_active() && !bp.launch_modal_owns_input()
            && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings))
            .then(|| Self { viewport, epoch: bp.page_focus_epoch, since: bp.page_since.to_bits(),
                in_game: bp.in_game(), wake: accessibility::reader::live_wake_epoch() })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AppearanceTicket { visit: AppearanceVisit, sequence: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppearancePhase { Confirmed, Unavailable, Restored }

#[derive(Clone, Copy)]
struct AppearanceReadback {
    ticket: AppearanceTicket,
    frame: u64,
    sampled_at: u64,
    phase: AppearancePhase,
}

#[derive(Clone, Copy)]
enum AppearanceRead { Paint, Retry(AppearanceTicket), Recheck(AppearanceTicket) }

impl AppearanceReadback {
    fn current(self, visit: AppearanceVisit, frame: u64) -> bool {
        self.ticket.visit == visit && frame.checked_sub(self.frame).is_some_and(|gap| gap <= 1)
    }

    fn can_edit(self, frame: u64) -> bool {
        self.phase != AppearancePhase::Unavailable
            && (self.phase != AppearancePhase::Restored || frame > self.sampled_at)
    }
}

fn sample_accessibility_appearance(
    prior: Option<AppearanceReadback>, visit: AppearanceVisit, frame: u64, intent: AppearanceRead,
    read: impl FnOnce() -> std::io::Result<accessibility::AccessibilityConfig>,
) -> Option<(AppearanceReadback, Option<accessibility::AccessibilityConfig>)> {
    let current = prior.filter(|p| p.current(visit, frame));
    match intent {
        AppearanceRead::Paint => {
            if let Some(old) = current {
                return Some((AppearanceReadback { frame, ..old }, None));
            }
        }
        AppearanceRead::Retry(ticket) => {
            current.filter(|p| p.ticket == ticket && p.phase == AppearancePhase::Unavailable)?;
        }
        AppearanceRead::Recheck(ticket) => {
            current.filter(|p| p.ticket == ticket && p.can_edit(frame))?;
        }
    }
    // Only NotFound handled by the established provider can be a real
    // first-run default. Parse, permission and other failures lack a value.
    let config = read().ok();
    let phase = match (&config, intent) {
        (None, _) => AppearancePhase::Unavailable,
        (Some(_), AppearanceRead::Retry(_)) => AppearancePhase::Restored,
        (Some(_), _) => AppearancePhase::Confirmed,
    };
    let sequence = prior.map_or(1, |p| p.ticket.sequence.wrapping_add(1).max(1));
    Some((AppearanceReadback { ticket: AppearanceTicket { visit, sequence },
        frame, sampled_at: frame, phase }, config))
}

fn appearance_readback_id(ctx: &egui::Context) -> Id {
    Id::new(("aurora-accessibility-appearance-readback", ctx.viewport_id()))
}

fn appearance_readback(ctx: &egui::Context) -> Option<AppearanceReadback> {
    let id = appearance_readback_id(ctx);
    ctx.data(|data| data.get_temp::<AppearanceReadback>(id))
}

fn refresh_appearance(
    bp: &mut BigPicture, ctx: &egui::Context, visit: AppearanceVisit, intent: AppearanceRead,
) -> Option<AppearanceReadback> {
    // First paint may expose the legitimate factory settings. A retry or
    // failed-write recheck must obtain a document, not mint a default receipt.
    let allow_first_use = matches!(intent, AppearanceRead::Paint)
        && bp.settings.accessibility_cfg == accessibility::AccessibilityConfig::default();
    let (current, config) = sample_accessibility_appearance(
        appearance_readback(ctx), visit, ctx.cumulative_frame_nr(), intent,
        || display_ergonomics::read_live_scale_preferences(ctx, allow_first_use),
    )?;
    if let Some(confirmed) = config {
        let changed = bp.settings.accessibility_cfg != confirmed;
        bp.settings.publish_view_scale_config(confirmed);
        if changed { ctx.request_repaint(); }
    }
    let id = appearance_readback_id(ctx);
    ctx.data_mut(|data| data.insert_temp(id, current));
    Some(current)
}

fn appearance_input_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<AppearanceVisit> {
    AppearanceVisit::capture(bp, ctx).filter(|_| {
        !ctx.will_discard() && ctx.current_pass_index() == 0 && !f.app.demo && !f.app.exiting
            && !f.app.overlay.is_visible() && f.app.launch_popup.is_none()
            && crate::bigpicture::handoff::focused(ctx)
    })
}

fn appearance_edit_allowed(
    bp: &BigPicture, f: &Frame, ctx: &egui::Context, ticket: Option<AppearanceTicket>,
) -> bool {
    let Some(ticket) = ticket else {
        // Legacy Display and the independent Display text control retain their
        // existing path; an unconfirmed native Accessibility row cannot edit.
        return bp.settings.section != ACCESSIBILITY || !bp.is_steam_skin();
    };
    let frame = ctx.cumulative_frame_nr();
    appearance_input_scope(bp, f, ctx) == Some(ticket.visit)
        && appearance_readback(ctx).is_some_and(|p| p.ticket == ticket
            && p.current(ticket.visit, frame) && p.can_edit(frame))
}

/// Issue an input witness for the Accessibility rail's retained paint.
pub(super) fn accessibility_text_rail_scope(bp: &BigPicture, ctx: &egui::Context) -> Option<Id> {
    let visit = AppearanceVisit::capture(bp, ctx)?;
    let frame = ctx.cumulative_frame_nr();
    let receipt = appearance_readback(ctx).filter(|p| p.current(visit, frame) && p.can_edit(frame))?;
    let preview_id = accessibility_scale_preview_revision_id(ctx);
    let draft = scale_preview(ctx, ACCESSIBILITY).map(|p| {
        (ctx.data(|d| d.get_temp::<u64>(preview_id)), p.text())
    });
    Some(Id::unique(("accessibility-text-rail", receipt.ticket.sequence,
        bp.settings.accessibility_cfg.ui_text_scale_pct, draft)))
}

#[cfg(test)]
pub(super) fn seed_test_text_rail_readback(bp: &BigPicture, ctx: &egui::Context, revision: u64) {
    let visit = AppearanceVisit::capture(bp, ctx).expect("synthetic retained appearance scope");
    let frame = ctx.cumulative_frame_nr();
    let id = appearance_readback_id(ctx);
    let current = AppearanceReadback { ticket: AppearanceTicket { visit, sequence: revision },
        frame, sampled_at: frame, phase: AppearancePhase::Confirmed };
    ctx.data_mut(|d| d.insert_temp(id, current));
}

fn recheck_appearance_after_failed_save(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context, ticket: Option<AppearanceTicket>) {
    if let Some(ticket) = ticket && appearance_input_scope(bp, f, ctx) == Some(ticket.visit) {
        refresh_appearance(bp, ctx, ticket.visit, AppearanceRead::Recheck(ticket));
        ctx.request_repaint();
    }
}


fn unavailable_appearance_rows(rows: &mut [Row]) {
    for row in rows {
        match row {
            Row::Toggle { key, note, enabled, act: action, .. }
                if matches!(key.as_str(), "disp-acc-high-contrast" | "disp-acc-reduced-motion") =>
            {
                *note = t!("Unavailable").into();
                *enabled = false;
                *action = act(|_, _, _| {});
            }
            Row::Choice { key, note, value, at_start, at_end, slider_fraction, wide_slider, step, .. }
                if matches!(key.as_str(), "disp-acc-text-scale" | "disp-acc-colorblind") =>
            {
                *note = t!("Unavailable").into();
                *value = t!("Unknown").into();
                *at_start = true;
                *at_end = true;
                *slider_fraction = None;
                if let Some(slider) = wide_slider { slider.enabled = false; }
                *step = step_act(|_, _, _, _| {});
            }
            _ => {}
        }
    }
}

fn retire_accessibility_scale_preview(bp: &mut BigPicture, ctx: &egui::Context) {
    let Some(preview) = scale_preview(ctx, ACCESSIBILITY) else { return; };
    clear_scale_preview(ctx);
    super::super::steam_ui::settings_paint::publish_settings_text_preview(ctx, None);
    // Move only the controls from the vanished preview, never the category
    // rail or an unrelated editor. A retained click cannot choose another row.
    let focus = bp.focus.current.or(bp.settings.last_focus);
    if preview.visit == bp.page_focus_epoch
        && ["disp-scale-save", "disp-scale-cancel"].into_iter()
            .any(|key| focus == Some(Id::unique(("bp-set-row", ACCESSIBILITY, key))))
    {
        bp.focus.take_press();
        focus_scale_row(bp, ACCESSIBILITY, preview.owner);
    }
}

pub(super) fn accessibility_view_label() -> String {
    i18n::steam_loc_or("#Settings_Display_DisplayScaling_Slider_Label", "UI Scale")
}

pub(super) fn accessibility_settings_rows(bp: &mut BigPicture, f: &Frame, steam_ui: bool, ctx: &egui::Context) -> Vec<Row> {
    accessibility_rows_with_view(bp, f.app.prefs.bigpicture_instant_menus, steam_ui, steam_ui.then_some(ctx), Some(f))
}

pub(super) fn accessibility_rows(bp: &mut BigPicture, instant_menus: bool, steam_ui: bool, ctx: Option<&egui::Context>) -> Vec<Row> {
    accessibility_rows_with_view(bp, instant_menus, steam_ui, ctx, None)
}

// The layout rail belongs to the native Accessibility visit. The independent
// text enhancement stays reachable after the reader, while Display and
// legacy callers keep their original text-first projection.
fn arrange_accessibility_rows(rows: &mut Vec<Row>, layout: Option<Row>, companions: Vec<Row>)
    -> std::ops::Range<usize>
{
    let secondary_text = layout.map(|layout| {
        let text = rows.remove(0);
        rows.insert(0, layout);
        text
    });
    let start = rows.len();
    rows.extend(companions);
    let end = rows.len();
    rows.extend(secondary_text);
    start..end
}

fn accessibility_preview_row_index(rows: &[Row], owner: ScaleFocusOwner) -> Option<usize> {
    // The Auto switch belongs exclusively to Display, never the native
    // Accessibility review. A retired or absent owner cannot expose Save.
    if owner == ScaleFocusOwner::Auto { return None; }
    rows.iter().position(|row| matches!(row,
        Row::Choice { key, .. } if key == owner.row_key()))
}

#[test]
fn m27e_accessibility_native_order_keeps_reader_and_text_reachable() {
    let mut bp = BigPicture::default();
    let mut cfg = accessibility::AccessibilityConfig::default();
    cfg.set_ui_text_scale_pct(125);
    bp.settings.set_accessibility_for_test(cfg);
    let key = |key: &str| choice(key, "", "", "100%".into(), false, false, step_act(|_,_,_,_| {}));
    let names = |rows: &[Row]| -> Vec<String> {
        rows.iter().map(|row| match row {
            Row::Choice { key, .. } | Row::Toggle { key, .. } => key.clone(),
            Row::Info { label, .. } => label.clone(),
            _ => panic!("unexpected fixture row"),
        }).collect()
    };
    let companions = || vec![toggle("disp-acc-mono-audio", "", "", false, act(|_,_,_| {})),
        Row::Info { label: "reader".into(), value: String::new() },
        toggle("disp-reader-enabled", "", "", false, act(|_,_,_| {})),
        key("disp-reader-volume"), key("disp-reader-rate"), key("disp-reader-pitch"), key("disp-reader-language")];
    for value in [1.0, 1.25, 1.5] {
        let manual = ViewScalePreference::Manual(value);
        for view in [manual, manual.request_auto(true).unwrap()] {
            let mut rows = accessibility_rows(&mut bp, false, true, None);
            let layout = super::account::accessibility_view_slider(view, step_act(|_,_,_,_| {}));
            let readers = arrange_accessibility_rows(&mut rows, Some(layout), companions());
            assert_eq!(names(&rows), ["gen-scale", "disp-acc-high-contrast", "disp-acc-reduced-motion",
                "disp-acc-colorblind", "disp-acc-mono-audio", "reader", "disp-reader-enabled",
                "disp-reader-volume", "disp-reader-rate", "disp-reader-pitch", "disp-reader-language", "disp-acc-text-scale"]);
            assert_eq!(names(&rows[readers]), ["disp-acc-mono-audio", "reader", "disp-reader-enabled",
                "disp-reader-volume", "disp-reader-rate", "disp-reader-pitch", "disp-reader-language"]);
            assert_eq!(accessibility_preview_row_index(&rows, ScaleFocusOwner::ManualView), Some(0));
            assert_eq!(accessibility_preview_row_index(&rows, ScaleFocusOwner::Text), Some(rows.len()-1));
            assert_eq!(accessibility_preview_row_index(&rows, ScaleFocusOwner::Auto), None);

            // The unavailable projection still preserves independently valid
            // companions and does not invent a manual slider or Auto switch.
            let mut unavailable = accessibility_rows(&mut bp, false, true, None);
            unavailable_appearance_rows(&mut unavailable);
            let range = arrange_accessibility_rows(&mut unavailable,
                Some(Row::Info { label: "layout unavailable".into(), value: String::new() }), companions());
            assert_eq!(names(&unavailable[range]), names(&rows[4..11]));
            assert_eq!(accessibility_preview_row_index(&unavailable, ScaleFocusOwner::ManualView), None);
        }
    }
    let mut legacy = accessibility_rows(&mut bp, false, true, None);
    arrange_accessibility_rows(&mut legacy, None, Vec::new());
    assert_eq!(names(&legacy)[0], "disp-acc-text-scale");
}

fn current_accessibility_text_value(preview: Option<SettingsScalePreview>, visit: u64, observed: u8) -> u8 {
    preview.filter(|p| p.visit == visit).and_then(|p| p.text())
        .filter(|(expected, next)| *expected == observed && (100..=150).contains(next))
        .map_or(observed, |(_, next)| next)
}

#[test]
fn m28g_accessibility_text_preview_rejects_other_visit_and_changed_saved_value() {
    let draft=SettingsScalePreview { section:ACCESSIBILITY, frame:7, visit:12,
        owner:ScaleFocusOwner::Text, edit:ScaleEdit::Text{expected:120,next:130}, deadline:None };
    assert_eq!(current_accessibility_text_value(Some(draft),12,120),130);
    assert_eq!(current_accessibility_text_value(Some(draft),13,120),120);
    assert_eq!(current_accessibility_text_value(Some(draft),12,140),140);
    let invalid=SettingsScalePreview{edit:ScaleEdit::Text{expected:120,next:151},..draft};
    assert_eq!(current_accessibility_text_value(Some(invalid),12,120),120);
    assert_eq!(current_accessibility_text_value(None,12,120),120);
}

fn accessibility_rows_with_view(bp: &mut BigPicture, instant_menus: bool, steam_ui: bool,
    ctx: Option<&egui::Context>, frame: Option<&Frame>) -> Vec<Row> {
    let _ = bp.settings.ensure_accessibility_loaded();
    let native_appearance = steam_ui && bp.page() == Page::Settings && bp.settings.section == ACCESSIBILITY;
    if steam_ui && bp.settings.section == ACCESSIBILITY && let Some(ctx) = ctx {
        reader_panel::prepare(bp, frame, ctx);
    }
    let appearance = ctx.filter(|_| native_appearance).and_then(|ctx| {
        let visit = AppearanceVisit::capture(bp, ctx)?;
        let before = appearance_readback(ctx).map(|p| p.ticket);
        let sampled = refresh_appearance(bp, ctx, visit, AppearanceRead::Paint)?;
        if before != Some(sampled.ticket) {
            retire_accessibility_scale_preview(bp, ctx);
        }
        Some(sampled)
    });
    let ticket = appearance.map(|p| p.ticket);
    let unavailable = native_appearance && appearance.is_none_or(|p| p.phase == AppearancePhase::Unavailable);
    let high_contrast = bp.settings.accessibility_cfg.high_contrast;
    // Match the ROOT motion policy after any panel refresh. A restored
    // accessibility preference can still be active with instant menus off.
    let motion_sources = (instant_menus, bp.settings.accessibility_cfg.reduced_motion);
    let reduced_motion = motion_sources.0 || motion_sources.1;
    let cb_mode = bp.settings.accessibility_cfg.colorblind_mode;
    let filter_feedback = if native_appearance && !unavailable {
        current_filter_output_feedback(&bp.settings)
    } else { None };
    let cb_idx = accessibility::ColorblindFilterMode::ALL
        .iter()
        .position(|m| *m == cb_mode)
        .unwrap_or(0);
    let observed = bp.settings.accessibility_cfg.ui_text_scale_pct;
    let txt_pct = current_accessibility_text_value(
        ctx.and_then(|ctx| scale_preview(ctx, bp.settings.section)), bp.page_focus_epoch, observed);
    let scoped = ctx.is_some() && steam_ui;
    let min = TEXT_SCALE_STEPS[0];
    let max = TEXT_SCALE_STEPS[TEXT_SCALE_STEPS.len() - 1];
    let scale_choice = choice(
        "disp-acc-text-scale",
        t!("UI Text Scale"),
        if steam_ui { "" } else { t!("Accessibility") },
        format!("{txt_pct}%"),
        txt_pct <= min,
        txt_pct >= max,
        menu_step(
            TEXT_SCALE_STEPS.map(|pct| format!("{pct}%")),
            TEXT_SCALE_STEPS.iter().position(|pct| *pct == txt_pct),
            move |bp, f, ctx, change| {
                if !appearance_edit_allowed(bp, f, ctx, ticket)
                    || (ticket.is_some() && bp.settings.accessibility_cfg.ui_text_scale_pct != observed) { return; }
                if scoped {
                    if let Some(next) = next_text_scale_pct(txt_pct, change) {
                        stage_scale(bp, f, ctx, ScaleEdit::Text { expected: observed, next }, ScaleFocusOwner::Text);
                    }
                    return;
                }
                let expected = bp.settings.accessibility_cfg.clone().sanitized();
                match update_text_scale(&mut bp.settings.accessibility_cfg, change, |desired| {
                    display_ergonomics::commit_accessibility_appearance(&expected, desired)
                }) {
                    Ok(true) => {
                        // The separately persisted Interface size and the
                        // current responsive-mode lease are both untouched.
                        super::super::steam_ui::settings_paint::publish_native_text_scale(
                            ctx, bp.settings.accessibility_cfg.ui_text_scale_pct,
                        );
                        let _ = crate::bigpicture::publish_decky_live_accessibility_keys(
                            ctx, &f.app.prefs, &bp.settings.accessibility_cfg,
                        );
                        ctx.request_repaint();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        recheck_appearance_after_failed_save(bp, f, ctx, ticket);
                        display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                    }
                }
            },
        ),
    );
    let scale_choice = if steam_ui {
        use_wide_slider(
            scale_choice,
            WideSlider { kind: WideSliderKind::TextScale, steps: TEXT_SCALE_STEPS.len(), enabled: true },
            f32::from(txt_pct - min) / f32::from(max - min),
        )
    } else {
        scale_choice
    };
    let mut rows = vec![
        scale_choice,
        toggle(
            "disp-acc-high-contrast",
            t!("High Contrast"),
            if steam_ui { t!("Makes text and controls easier to distinguish.") }
            else { t!("Accessibility") },
            high_contrast,
            act(move |bp, f, ctx| {
                if !appearance_edit_allowed(bp, f, ctx, ticket)
                    || (ticket.is_some() && bp.settings.accessibility_cfg.high_contrast != high_contrast) { return; }
                if let Err(error) = edit_accessibility_appearance(&mut bp.settings.accessibility_cfg, |candidate| {
                    candidate.high_contrast = !candidate.high_contrast;
                }) {
                    recheck_appearance_after_failed_save(bp, f, ctx, ticket);
                    display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                    return;
                }
                let _ = crate::bigpicture::publish_decky_live_accessibility_keys(
                    ctx,
                    &f.app.prefs,
                    &bp.settings.accessibility_cfg,
                );
            }),
        ),
        toggle(
            "disp-acc-reduced-motion",
            t!("Reduce Motion"),
            if steam_ui { t!("Reduces interface animations and transitions.") }
            else { t!("Accessibility") },
            reduced_motion,
            act(move |bp, f, ctx| {
                if !appearance_edit_allowed(bp, f, ctx, ticket) { return; }
                if let Err(error) = apply_accessibility_motion_toggle(
                    ctx, &mut f.app.prefs, &mut bp.settings.accessibility_cfg,
                    motion_sources, display_ergonomics::commit_accessibility_appearance,
                ) {
                    recheck_appearance_after_failed_save(bp, f, ctx, ticket);
                    display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                }
            }),
        ),
        choice(
            "disp-acc-colorblind",
            t!("Colorblind Filter"),
            if steam_ui && !unavailable { accessibility_filter_note(&bp.settings.accessibility_cfg, filter_feedback) }
            else if steam_ui { filter_row_note(filter_feedback) }
            else { t!("Accessibility") },
            cb_mode.label(i18n::language()).to_string(),
            cb_idx == 0,
            cb_idx + 1 >= accessibility::ColorblindFilterMode::ALL.len(),
            menu_step(accessibility::ColorblindFilterMode::ALL.map(|mode| mode.label(i18n::language())), Some(cb_idx), move |bp, f, ctx, change| {
                if !appearance_edit_allowed(bp, f, ctx, ticket)
                    || (ticket.is_some() && bp.settings.accessibility_cfg.colorblind_mode != cb_mode) { return; }
                let cur = bp.settings.accessibility_cfg.colorblind_mode;
                let idx = accessibility::ColorblindFilterMode::ALL
                    .iter()
                    .position(|m| *m == cur)
                    .unwrap_or(0);
                let next = accessibility::ColorblindFilterMode::ALL
                    [change.index(accessibility::ColorblindFilterMode::ALL.len(), idx)];
                if let Err(error) = edit_accessibility_appearance(&mut bp.settings.accessibility_cfg, |candidate| {
                    candidate.colorblind_mode = next;
                }) {
                    recheck_appearance_after_failed_save(bp, f, ctx, ticket);
                    display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                    return;
                }
                let _ = crate::bigpicture::publish_decky_live_accessibility_keys(
                    ctx,
                    &f.app.prefs,
                    &bp.settings.accessibility_cfg,
                );
            }),
        ),
    ];
    if native_appearance && !unavailable && ticket.is_some() && filter_strength_is_zero(&bp.settings.accessibility_cfg) {
        rows.push(action_row(RESTORE_FILTER_STRENGTH_ROW, icons::REFRESH, restore_filter_strength_label(),
            act(move |bp, f, ctx| {
                if settings_dropdown_open(bp) || !appearance_edit_allowed(bp, f, ctx, ticket) { return; }
                match restore_filter_strength(&mut bp.settings.accessibility_cfg, cb_mode,
                    display_ergonomics::commit_accessibility_appearance)
                {
                    Ok(true) => {
                        let _ = crate::bigpicture::publish_decky_live_accessibility_keys(
                            ctx, &f.app.prefs, &bp.settings.accessibility_cfg,
                        );
                        let restore = Id::unique(("bp-set-row", ACCESSIBILITY, RESTORE_FILTER_STRENGTH_ROW));
                        if bp.focus.current.or(bp.settings.last_focus) == Some(restore) {
                            let filter = Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-colorblind"));
                            bp.focus.take_press();
                            bp.focus.redirect_direction(filter);
                            bp.settings.last_focus = Some(filter);
                            bp.settings.last_row_index = None;
                            bp.settings.rows_paused = None;
                            bp.settings.pending_step = None;
                        }
                        ctx.request_repaint();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        recheck_appearance_after_failed_save(bp, f, ctx, ticket);
                        display_save_error(f.actions, t!("Could not save accessibility settings."), error);
                    }
                }
            })));
    }
    if let Some(ctx) = ctx && bp.settings.section == ACCESSIBILITY {
        if unavailable {
            retire_accessibility_scale_preview(bp, ctx);
            bp.settings.listed_dropdown.retire_row(ACCESSIBILITY, Id::unique(("bp-set-row", ACCESSIBILITY, "disp-acc-colorblind")));
            unavailable_appearance_rows(&mut rows);
            if let Some(ticket) = ticket {
                rows.push(action_row("disp-acc-appearance-retry", icons::REFRESH, t!("Retry"), act(move |bp, f, ctx| {
                    if appearance_input_scope(bp, f, ctx) != Some(ticket.visit)
                        || settings_dropdown_open(bp) { return; }
                    if refresh_appearance(bp, ctx, ticket.visit, AppearanceRead::Retry(ticket))
                        .is_some_and(|p| p.phase == AppearancePhase::Restored) {
                        bp.focus.take_press();
                        focus_scale_row(bp, ACCESSIBILITY, ScaleFocusOwner::ManualView);
                    }
                    ctx.request_repaint();
                })));
            }
        } else if appearance.is_some_and(|p| p.phase == AppearancePhase::Restored) {
            rows.push(Row::Info { label: t!("Accessibility").into(), value: t!("Ready").into() });
        }
        let mut saved_view = None;
        let layout = if native_appearance && let Some(f) = frame {
            if unavailable || f.app.demo || f.app.exiting
                || bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale).is_none() {
                Some(Row::Info { label: accessibility_view_label(), value: t!("Unavailable").into() })
            } else {
                saved_view = bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale);
                Some(super::account::view_scale_row(bp, f, Some(ctx)))
            }
        } else { None };
        let mut companions = Vec::new();
        if steam_ui {
            companions.push(mono_audio::row(bp, ctx));
            companions.extend(reader_panel::rows(bp,ctx));
        }
        let companions = arrange_accessibility_rows(&mut rows, layout, companions);
        if native_appearance && let Some(f) = frame {
            restore_retired_accessibility_scale_focus(bp, f, ctx, &rows, ticket);
        }
        if !unavailable && let Some(preview) = scale_preview(ctx, ACCESSIBILITY)
            .filter(|p| p.visit == bp.page_focus_epoch && p.matches_saved(observed, saved_view)) {
            if let Some(index) = accessibility_preview_row_index(&rows, preview.owner) {
                rows.splice(index + 1..index + 1, scale_preview_actions(bp, ctx));
            }
        }
        if steam_ui {
            // Only available appearance rows can add a review; these bounds
            // therefore still select exactly the independent rows on failure.
            let labels = if unavailable { &rows[companions] } else { &rows[..] };
            reader_panel::publish_public_labels(bp, ctx, labels, reduced_motion, txt_pct, filter_feedback, saved_view);
        }
    }
    rows
}


#[cfg(test)]
mod w52_filter_output_feedback_tests {
    use super::*;
    use accessibility::ColorblindFilterMode as Mode;
    use color_pass::OutputColorMapping as Mapping;
    use FilterOutputFeedback as Status;

    fn sdr() -> FilterOutputFacts {
        FilterOutputFacts {
            observed: RuntimeOutputFeedback { managed: true, hdr: Some(false),
                direct_scanout: Some(false), mapping: Mapping::Legacy },
            independent: false, hdr_latched: false, ctm: false, direct_latched: false,
            wake: 4, current_wake: 4,
        }
    }

    #[test]
    fn w52_filter_output_feedback_distinguishes_guard_unknown_and_approximation() {
        let sdr = sdr();
        let project = |facts| filter_output_feedback(Mode::Deuteranopia, 1.0, facts);
        for mode in Mode::ALL {
            if mode == Mode::None {
                assert_eq!(filter_output_feedback(mode, 1.0, sdr), None);
                let unknown = FilterOutputFacts { current_wake: 5, ..sdr };
                assert_eq!(filter_output_feedback(mode, 1.0, unknown), None);
            } else {
                assert_eq!(filter_output_feedback(mode, 1.0, sdr), Some(Status::Approximate));
            }
        }
        assert_eq!(filter_output_feedback(Mode::Tritanopia, 0.0, sdr), None);
        assert_eq!(filter_output_feedback(Mode::Tritanopia, f32::NAN, sdr), None);
        assert_eq!(project(FilterOutputFacts { ctm: true, ..sdr }), Some(Status::Unconfirmed));
        for mapping in [Mapping::NativePq, Mapping::StandardPq, Mapping::Auto] {
            let hdr = FilterOutputFacts { observed: RuntimeOutputFeedback { mapping, ..sdr.observed }, ..sdr };
            assert_eq!(project(hdr), Some(Status::HdrPaused));
            assert_eq!(project(FilterOutputFacts { ctm: true, ..hdr }), Some(Status::HdrPaused));
        }
        assert_eq!(project(FilterOutputFacts {
            observed: RuntimeOutputFeedback { hdr: Some(true), ..sdr.observed }, ..sdr
        }), Some(Status::HdrPaused));
        for guarded in [
            FilterOutputFacts { independent: true, ..sdr },
            FilterOutputFacts { hdr_latched: true, ..sdr },
        ] {
            assert_eq!(project(guarded), Some(Status::ProtectionOnly));
        }
        for unknown in [
            FilterOutputFacts { observed: RuntimeOutputFeedback { hdr: None, ..sdr.observed }, ..sdr },
            FilterOutputFacts { observed: RuntimeOutputFeedback { mapping: Mapping::Unconfirmed,
                ..sdr.observed }, ..sdr },
            FilterOutputFacts { observed: RuntimeOutputFeedback { direct_scanout: None, ..sdr.observed }, ..sdr },
            FilterOutputFacts { observed: RuntimeOutputFeedback::default(), ..sdr },
            FilterOutputFacts { direct_latched: true, ..sdr },
            FilterOutputFacts { current_wake: 5, ..sdr },
        ] {
            assert_eq!(project(unknown), Some(Status::Unconfirmed));
        }
        let direct = FilterOutputFacts { observed: RuntimeOutputFeedback { direct_scanout: Some(true),
            ..sdr.observed }, ..sdr };
        assert_eq!(project(direct), Some(Status::DirectScanoutPaused));
        assert_eq!(project(FilterOutputFacts { ctm: true, ..direct }), Some(Status::Unconfirmed));
        // Another output in the same wake and a subsequent resume cannot
        // inherit a previous HDR/direct label from this stateless projection.
        assert_eq!(project(sdr), Some(Status::Approximate));
        assert_eq!(project(FilterOutputFacts { wake: 5, current_wake: 5, ..sdr }), Some(Status::Approximate));
        assert_eq!(filter_row_note(None), t!("Changes how the display separates colors."));
    }

    #[test]
    fn m44z_zero_filter_preference_is_local_and_explicitly_restored_after_readback() {
        let mut cfg = accessibility::AccessibilityConfig::default();
        cfg.colorblind_mode = Mode::Tritanopia;
        cfg.colorblind_strength = 0.0;
        cfg.set_ui_text_scale_pct(125);
        let zero = cfg.clone();
        assert_eq!(filter_output_feedback(cfg.colorblind_mode, cfg.colorblind_strength, sdr()), None);
        assert_eq!(accessibility_filter_note(&cfg, None), filter_zero_strength_note());
        assert!(!restore_filter_strength(&mut cfg, Mode::Protanopia, |_, _| panic!("stale filter edit")).unwrap());
        assert_eq!(cfg, zero);
        assert!(restore_filter_strength(&mut cfg, Mode::Tritanopia, |_, _|
            Err(std::io::ErrorKind::WouldBlock.into())).is_err());
        assert!(restore_filter_strength(&mut cfg, Mode::Tritanopia, |expected, _|
            Ok(expected.clone())).is_err());
        assert_eq!(cfg, zero);
        assert!(restore_filter_strength(&mut cfg, Mode::Tritanopia, |expected, desired| {
            assert_eq!(*expected, zero);
            let mut only_strength = zero.clone();
            only_strength.colorblind_strength = accessibility::DEFAULT_COLORBLIND_STRENGTH;
            assert_eq!(*desired, only_strength);
            Ok(only_strength)
        }).unwrap());
        assert_eq!(accessibility_filter_note(&cfg, Some(Status::Approximate)), Status::Approximate.reason());
        assert!(!restore_filter_strength(&mut cfg, Mode::Tritanopia, |_, _| panic!("duplicate restore")).unwrap());
        cfg.colorblind_mode = Mode::None;
        cfg.colorblind_strength = 0.0;
        assert_eq!(accessibility_filter_note(&cfg, None), filter_row_note(None));
        assert!(!restore_filter_strength(&mut cfg, Mode::None, |_, _| panic!("disabled filter")).unwrap());
    }

    #[test]
    fn w52_filter_output_reasons_fit_native_dropdown_note_at_each_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut frame = ctx.run_ui(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(2400.0, 1200.0))),
            ..Default::default()
        }, |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5, 1.42 * 1.5] {
                for width in [680.0 * scale, 1007.0 * scale] {
                    let cols = dropdowns::settings_dropdown_layout(width, scale,
                        dropdowns::settings_dropdown_preferred_width("disp-acc-colorblind", 0.0, scale)).columns;
                    let room = cols.label_right - cols.label_left;
                    assert!(room > 0.0 && cols.label_right < cols.selector_left);
                    for reason in [
                        filter_row_note(None), filter_zero_strength_note(), Status::HdrPaused.reason(), Status::ProtectionOnly.reason(),
                        Status::Unconfirmed.reason(), Status::DirectScanoutPaused.reason(), Status::Approximate.reason(),
                        "Seule une teinte approximative des couleurs de l'écran est disponible.",
                    ] {
                        for text_scale in [1.0, 1.5] {
                            let note = layout_wrapped(ui.painter(), reason, w::font(12.0 * scale * text_scale),
                                Color32::WHITE, room, 3);
                            assert!(!note.elided && note.job.text == reason, "{reason} at {scale}/{text_scale}");
                            assert!(note.size().x <= room + 0.01 && note.rows.len() <= 3);
                        }
                    }
                }
            }
        });
        textures.finish(&mut frame);
    }
}

#[cfg(test)]
pub(super) fn appearance_ink_rows_fixture(
    bp: &mut BigPicture, supplied: accessibility::AccessibilityConfig,
    after_save: bool, restored: bool,
) -> Vec<Row> {
    use std::io::ErrorKind;
    let visit = AppearanceVisit { viewport: egui::ViewportId::ROOT, epoch: 5, since: 9,
        in_game: false, wake: 4 };
    // Exercise the real sampling entry in both missing-value cases. No
    // preference file, system provider or write callback is contacted.
    let failed = if after_save {
        let (good, config) = sample_accessibility_appearance(None, visit, 10,
            AppearanceRead::Paint, || Ok(supplied.clone())).unwrap();
        assert_eq!(config, Some(supplied.clone()));
        let (failed, config) = sample_accessibility_appearance(Some(good), visit, 10,
            AppearanceRead::Recheck(good.ticket), || Err(ErrorKind::InvalidData.into())).unwrap();
        assert!(config.is_none());
        failed
    } else {
        let (failed, config) = sample_accessibility_appearance(None, visit, 10,
            AppearanceRead::Paint, || Err(ErrorKind::PermissionDenied.into())).unwrap();
        assert!(config.is_none());
        failed
    };
    assert_eq!(failed.phase, AppearancePhase::Unavailable);
    assert!(!failed.can_edit(10));
    let (settled, data) = if restored {
        sample_accessibility_appearance(Some(failed), visit, 11, AppearanceRead::Retry(failed.ticket),
            || Ok(supplied.clone())).unwrap()
    } else {
        sample_accessibility_appearance(Some(failed), visit, 11, AppearanceRead::Paint,
            || panic!("contiguous unavailable paint must not retry")).unwrap()
    };
    assert_eq!(settled.phase, if restored { AppearancePhase::Restored } else { AppearancePhase::Unavailable });
    assert_eq!(data, restored.then(|| supplied.clone()));
    bp.settings.set_accessibility_for_test(supplied);
    let mut rows = accessibility_rows(bp, false, true, None);
    if !restored { unavailable_appearance_rows(&mut rows); }
    rows.retain(|row| matches!(row, Row::Toggle{key,..}
        if matches!(key.as_str(), "disp-acc-high-contrast" | "disp-acc-reduced-motion")));
    assert_eq!(rows.len(), 2);
    rows
}

#[cfg(test)]
mod w52_accessibility_appearance_readback_tests {
    use super::*;
    use std::io::ErrorKind;

    fn visit(epoch: u64) -> AppearanceVisit {
        AppearanceVisit { viewport: egui::ViewportId::ROOT, epoch, since: 9, in_game: false, wake: 4 }
    }

    #[test]
    fn faults_do_not_create_a_value_or_retry_on_every_paint() {
        for kind in [ErrorKind::InvalidData, ErrorKind::PermissionDenied, ErrorKind::TimedOut] {
            let (failed, cfg) = sample_accessibility_appearance(None, visit(5), 10,
                AppearanceRead::Paint, || Err(kind.into())).unwrap();
            assert!(cfg.is_none());
            assert_eq!(failed.phase, AppearancePhase::Unavailable);
            assert!(!failed.can_edit(10));
            let (cached, cfg) = sample_accessibility_appearance(Some(failed), visit(5), 11,
                AppearanceRead::Paint, || panic!("contiguous paint must not read again")).unwrap();
            assert_eq!(cached.ticket, failed.ticket);
            assert_eq!(cached.frame, 11);
            assert!(cfg.is_none());
        }
    }

    #[test]
    fn explicit_retry_is_single_use_and_retires_old_visit_wake_and_stale_inputs() {
        let (failed, _) = sample_accessibility_appearance(None, visit(5), 10,
            AppearanceRead::Paint, || Err(ErrorKind::PermissionDenied.into())).unwrap();
        let mut wrong = visit(5);
        wrong.wake += 1;
        for (scope, frame) in [(visit(6), 10), (wrong, 10), (visit(5), 13), (visit(5), 9)] {
            assert!(sample_accessibility_appearance(Some(failed), scope, frame,
                AppearanceRead::Retry(failed.ticket), || panic!("retired Retry reached provider")).is_none());
        }
        let mut expected = accessibility::AccessibilityConfig::default();
        expected.set_ui_text_scale_pct(135);
        expected.high_contrast = true;
        let (recovered, cfg) = sample_accessibility_appearance(Some(failed), visit(5), 11,
            AppearanceRead::Retry(failed.ticket), || Ok(expected.clone())).unwrap();
        assert_eq!(recovered.phase, AppearancePhase::Restored);
        assert_ne!(recovered.ticket, failed.ticket);
        assert_eq!(cfg, Some(expected));
        assert!(!recovered.can_edit(11), "the recovery gesture is not an edit");
        assert!(recovered.can_edit(12));
        assert!(sample_accessibility_appearance(Some(recovered), visit(5), 12,
            AppearanceRead::Retry(failed.ticket), || panic!("one Retry consumed twice")).is_none());
        let (new, _) = sample_accessibility_appearance(Some(recovered), visit(6), 12,
            AppearanceRead::Paint, || Ok(Default::default())).unwrap();
        assert_eq!(new.phase, AppearancePhase::Confirmed);
        assert!(!new.current(visit(5), 12));
    }

    #[test]
    fn isolated_invalid_bytes_are_left_intact_and_missing_is_a_real_first_run_value() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("accessibility.json");
        let read = || display_ergonomics::read_accessibility_preferences_at(&p, true, false);
        let (absent, defaults) = sample_accessibility_appearance(None, visit(1), 2, AppearanceRead::Paint, read).unwrap();
        assert_eq!(absent.phase, AppearancePhase::Confirmed);
        assert_eq!(defaults, Some(Default::default()));
        assert!(!p.exists(), "a successful missing-file read must not create anything");
        let invalid = b"{not valid JSON";
        std::fs::write(&p, invalid).unwrap();
        let (failed, cfg) = sample_accessibility_appearance(Some(absent), visit(2), 3, AppearanceRead::Paint, read).unwrap();
        assert!(cfg.is_none());
        assert_eq!(failed.phase, AppearancePhase::Unavailable);
        assert_eq!(std::fs::read(&p).unwrap().as_slice(), &invalid[..]);
        let (still_failed, cfg) = sample_accessibility_appearance(Some(failed), visit(2), 4,
            AppearanceRead::Retry(failed.ticket), read).unwrap();
        assert_eq!(still_failed.phase, AppearancePhase::Unavailable);
        assert!(cfg.is_none());
        assert_eq!(std::fs::read(&p).unwrap().as_slice(), &invalid[..]);
        let mut supplied = accessibility::AccessibilityConfig::default();
        supplied.set_ui_text_scale_pct(145);
        std::fs::write(&p, supplied.to_json_pretty().unwrap()).unwrap();
        let fixed_bytes = std::fs::read(&p).unwrap();
        let (ok, cfg) = sample_accessibility_appearance(Some(still_failed), visit(2), 5,
            AppearanceRead::Retry(still_failed.ticket), read).unwrap();
        assert_eq!(ok.phase, AppearancePhase::Restored);
        assert_eq!(cfg, Some(supplied));
        assert_eq!(std::fs::read(&p).unwrap(), fixed_bytes);
    }

    #[test]
    fn unavailable_controls_preserve_four_cards_without_edit_metadata() {
        let mut bp = BigPicture::default();
        let mut real = accessibility::AccessibilityConfig::default();
        real.set_ui_text_scale_pct(125);
        real.high_contrast = true;
        bp.settings.set_accessibility_for_test(real.clone());
        let mut rows = accessibility_rows(&mut bp, false, true, None);
        unavailable_appearance_rows(&mut rows);
        assert!(matches!(rows.as_slice(), [
            Row::Choice { key:a, note:sn, value:sv, at_start:true, at_end:true, slider_fraction:None,
                wide_slider:Some(WideSlider { kind:WideSliderKind::TextScale, enabled:false, .. }), step:ss, .. },
            Row::Toggle { key:b, enabled:false, note:bn, .. },
            Row::Toggle { key:c, enabled:false, note:cn, .. },
            Row::Choice { key:d, note:dn, value:dv, at_start:true, at_end:true, step:ds, .. },
        ] if a=="disp-acc-text-scale" && b=="disp-acc-high-contrast" && c=="disp-acc-reduced-motion"
          && d=="disp-acc-colorblind" && sn==t!("Unavailable") && bn==sn && cn==sn && dn==sn
          && sv==t!("Unknown") && dv==sv && ss.menu.is_none() && ds.menu.is_none()));
        assert_eq!(bp.settings.accessibility_cfg, real);
    }

    #[test]
    fn failed_cas_recheck_revokes_the_old_lease_without_a_second_write() {
        let (good, _) = sample_accessibility_appearance(None, visit(5), 10,
            AppearanceRead::Paint, || Ok(Default::default())).unwrap();
        let (failed, cfg) = sample_accessibility_appearance(Some(good), visit(5), 10,
            AppearanceRead::Recheck(good.ticket), || Err(ErrorKind::InvalidData.into())).unwrap();
        assert!(cfg.is_none());
        assert_eq!(failed.phase, AppearancePhase::Unavailable);
        assert_ne!(good.ticket, failed.ticket);
        assert!(!failed.can_edit(10));
        assert!(sample_accessibility_appearance(Some(failed), visit(5), 10,
            AppearanceRead::Recheck(good.ticket), || panic!("old CAS lease must not retry")).is_none());
    }
}

#[cfg(test)]
#[test]
fn w52_accessibility_motion_row_matches_root_after_restoring_preferences() {
    let mut bp = BigPicture::default();
    let mut prefs = crate::app::Prefs::default();
    for instant in [false, true] {
        for saved in [false, true] {
            prefs.bigpicture_instant_menus = instant;
            let mut cfg = accessibility::AccessibilityConfig::default();
            cfg.reduced_motion = saved;
            cfg.high_contrast = true;
            cfg.ui_text_scale_pct = 125;
            cfg.ui_view_scale = Some(ViewScalePreference::Auto { restore: 1.42 });
            cfg.set_reader_settings(accessibility::ReaderSettings { pitch: 63, ..Default::default() });
            bp.settings.set_accessibility_for_test(cfg.clone());
            let (effective, _, _) = crate::bigpicture::merged_decky_live_accessibility(&prefs, &cfg);
            let rows = accessibility_rows(&mut bp, instant, true, None);
            let shown = rows.iter().find_map(|row| match row {
                Row::Toggle { key, on, .. } if key == "disp-acc-reduced-motion" => Some(*on),
                _ => None,
            });
            assert_eq!(shown, Some(effective), "instant={instant} saved={saved}");
            assert_eq!(bp.settings.accessibility_cfg, cfg);

            let live = &mut bp.settings.accessibility_cfg;
            let source = (instant, saved);
            let menu = &mut prefs.bigpicture_instant_menus;
            assert!(toggle_accessibility_motion(live, menu, (instant, !saved),
                |_, _| panic!("stale accessibility setting")).is_err());
            assert!(toggle_accessibility_motion(live, menu, (!instant, saved),
                |_, _| panic!("stale menu setting")).is_err());
            assert!(toggle_accessibility_motion(live, menu, source,
                |_, _| Err(std::io::Error::other("synthetic rejection"))).is_err());
            assert!(toggle_accessibility_motion(live, menu, source, |_, desired| {
                let mut wrong = desired.clone();
                wrong.reduced_motion = !desired.reduced_motion;
                Ok(wrong)
            }).is_err());
            assert_eq!(*menu, instant);
            assert_eq!(*live, cfg);
            toggle_accessibility_motion(live, menu, source, |_, desired| Ok(desired.clone())).unwrap();
            cfg.reduced_motion = !effective;
            assert_eq!(*live, cfg);
            assert_eq!(*menu, !effective);
            assert_eq!(crate::bigpicture::merged_decky_live_accessibility(&prefs, live).0, !effective);
        }
    }
}

#[cfg(test)]
#[test]
fn w53_disabling_reduced_motion_updates_paint_ctx_and_invalidates_decky_css_same_frame() {
    use crate::bigpicture::paint;

    let motion_key = Id::unique("aurora_decky_live_reduced_motion");
    let scale_key = Id::unique("aurora_decky_live_scale_pct");
    let css_key = Id::unique("aurora_decky_live_theme_css");
    for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
        crate::builtin::with_language(lang, || {
            for (scale, scale_pct) in [(1.0, 100_u8), (1.5, 150_u8)] {
                let ctx = egui::Context::default();
                ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
                ctx.set_zoom_factor(scale);
                ui::install_fonts(&ctx);
                let mut bp = BigPicture::default();
                let mut prefs = crate::app::Prefs::default();
                prefs.bigpicture_instant_menus = true;
                prefs.bigpicture_scale = scale;
                let mut cfg = accessibility::AccessibilityConfig::default();
                cfg.reduced_motion = true;
                cfg.high_contrast = true;
                bp.settings.set_accessibility_for_test(cfg);
                paint::set_reduced_motion_ctx(&ctx, true);
                let _ = crate::bigpicture::publish_decky_live_accessibility_keys(
                    &ctx, &prefs, &bp.settings.accessibility_cfg,
                );
                ctx.data_mut(|d| d.insert_temp(css_key, "cached reduced motion".to_owned()));

                let row = |bp: &mut BigPicture, prefs: &crate::app::Prefs| {
                    accessibility_rows(bp, prefs.bigpicture_instant_menus, true, None)
                        .into_iter()
                        .find_map(|row| match row {
                            Row::Toggle { key, label, on, .. } if key == "disp-acc-reduced-motion" => {
                                Some((label, on))
                            }
                            _ => None,
                        })
                };
                let mut before = None;
                let mut after = None;
                let mut rejection = None;
                let mut restored = None;
                let mut confirmed = false;
                let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                    before = row(&mut bp, &prefs);
                    let result = apply_accessibility_motion_toggle(
                        ui.ctx(), &mut prefs, &mut bp.settings.accessibility_cfg,
                        (true, true), |_, _| Err(std::io::ErrorKind::PermissionDenied.into()),
                    );
                    rejection = Some((
                        result.err().map(|e| e.kind()),
                        paint::is_reduced_motion_ctx(ui.ctx()),
                        ui.ctx().data(|d| d.get_temp::<String>(css_key)),
                    ));

                    confirmed = apply_accessibility_motion_toggle(
                        ui.ctx(), &mut prefs, &mut bp.settings.accessibility_cfg,
                        (true, true), |_, desired| Ok(desired.clone()),
                    ).is_ok();
                    restored = Some((
                        paint::is_reduced_motion_ctx(ui.ctx()),
                        ui.ctx().data(|d| (
                            d.get_temp::<bool>(motion_key),
                            d.get_temp::<u8>(scale_key),
                            d.get_temp::<String>(css_key),
                        )),
                    ));
                    after = row(&mut bp, &prefs);
                    if let Some((label, _)) = &after {
                        ui.label(label.as_str());
                    }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);

                let label = t!("Reduce Motion").to_owned();
                assert_eq!(before, Some((label.clone(), true)));
                assert_eq!(rejection, Some((
                    Some(std::io::ErrorKind::PermissionDenied),
                    true,
                    Some("cached reduced motion".to_owned()),
                )));
                assert!(confirmed);
                assert_eq!(restored, Some((false, (Some(false), Some(scale_pct), None))));
                assert_eq!(after, Some((label, false)));
                assert!(!prefs.bigpicture_instant_menus);
                assert!(!bp.settings.accessibility_cfg.reduced_motion);
                assert!(bp.settings.accessibility_cfg.high_contrast);
            }
        });
    }
}

#[cfg(test)]
mod refresh_subtitle_tests {
    use super::*;

    #[test]
    fn translated_color_presets_and_hdr_notice_follow_engine_state() {
        use color_pass::{ColorPreset, HdrColorGuard};
        assert_eq!(ColorPreset::ALL.map(color_preset_label), [
            t!("Native|color preset"), t!("sRGB|color preset"), t!("Boosted|color preset"), t!("Custom"),
        ]);
        assert_eq!(hdr_guard_notice(HdrColorGuard::SDR), None);
        let hdr = t!("HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).");
        let auto = t!("Auto-HDR is active; display color adjustment is paused to preserve hardware HDR LUTs (using identity matrix).");
        assert_eq!(hdr_guard_notice(HdrColorGuard::HDR_ACTIVE), Some(hdr));
        assert_eq!(hdr_guard_notice(HdrColorGuard::AUTO_HDR_ACTIVE), Some(auto));
        assert_eq!(hdr_guard_notice(HdrColorGuard { hdr_active: true, auto_hdr_active: true }), Some(hdr));
    }

    #[test]
    fn w30_unknown_scoped_feedback_bypasses_without_claiming_hdr_or_direct() {
        let unknown = RuntimeOutputFeedback { managed:true, hdr:None, direct_scanout:None, ..Default::default() };
        assert!(hdr_feedback_protected(unknown, false, false));
        assert!(direct_scanout_protected(unknown, false));
        assert!(matches!(hdr_readout(color_pass::HdrColorGuard::SDR, unknown),
            Row::Info { value,.. } if value == format!("{} · {}\n{} · {}", t!("HDR signaling"), t!("Unknown"), t!("Applied color mapping"), t!("Unknown"))));
        let sdr = RuntimeOutputFeedback { managed:true, hdr:Some(false), direct_scanout:None, ..Default::default() };
        assert!(!hdr_feedback_protected(sdr, false, true), "current actual SDR supersedes old feedback latch");
        assert!(hdr_feedback_protected(sdr, true, false), "independent HDR guard remains");
        assert!(direct_scanout_protected(sdr, false), "unknown direct cannot release protection");
        let native_composited = RuntimeOutputFeedback { direct_scanout: Some(false), ..sdr };
        assert!(!direct_scanout_protected(native_composited, true), "fresh native composed receipt releases stale direct latch");
        assert!(hdr_feedback_protected(native_composited, true, false), "independent HDR is never released by composed receipt");
        let native_direct = RuntimeOutputFeedback { direct_scanout: Some(true), ..sdr };
        assert!(direct_scanout_protected(native_direct, false), "fresh native direct receipt protects viewport");
        let hdr = RuntimeOutputFeedback { managed:true, hdr:Some(true), direct_scanout:None, ..Default::default() };
        assert!(hdr_feedback_protected(hdr, false, false));
        assert_eq!(color_pass::evaluate_color_pipeline_for_scanout(
            &color_pass::DisplayColorParams::default(), hdr_feedback_protected(unknown, false, false),
            false, direct_scanout_protected(unknown, false)), color_pass::ColorPassPlan::BypassedForHdr);
        assert!(!hdr_feedback_protected(RuntimeOutputFeedback::default(), false, false));
    }

    #[test]
    fn w15_output_hdr_unknown_is_not_a_guard_assertion() {
        for (sample, expected) in [(None, t!("Unknown")), (Some(false), t!("SDR")), (Some(true), t!("HDR on"))] {
            for guard in [color_pass::HdrColorGuard::HDR_ACTIVE, color_pass::HdrColorGuard::SDR] {
                let feedback = RuntimeOutputFeedback { hdr: sample, ..Default::default() };
                assert_eq!(feedback.signaling_label(), expected);
                assert!(matches!(hdr_readout(guard, feedback), Row::Info { value, .. }
                    if value == format!("{} · {expected}\n{} · {}", t!("HDR signaling"), t!("Applied color mapping"), t!("Unknown"))));
            }
        }
    }

    #[test]
    fn preview_respects_midnight_window_and_missing_clock() {
        let mut cfg = display_ergonomics::NightModeConfig {
            enabled: true, use_schedule: true,
            schedule: display_ergonomics::NightModeSchedule::new(22 * 60, 6 * 60),
            ..Default::default()
        };
        for (minute, active) in [(None, false), (Some(21 * 60), false), (Some(22 * 60), true),
            (Some(0), true), (Some(6 * 60), false)] {
            assert_eq!(night_mode_strength_at(cfg, minute.and_then(test_night_sample)).is_some(), active);
        }
        cfg.use_schedule = false;
        assert!(night_mode_strength_at(cfg, None).is_some(), "legacy unscheduled preference stays active");
    }

    #[test]
    fn w52_settings_mapping_readout_and_plan_match_applied_not_requested_hdr() {
        use color_pass::{ColorPassPlan, DisplayColorParams, HdrColorGuard, OutputColorMapping};
        let legacy = RuntimeOutputFeedback { managed:true, hdr:Some(false), direct_scanout:Some(false),
            ..Default::default() };
        let params = DisplayColorParams { temperature_k: 4000, ..Default::default() };
        for (mapping, raw, expected_label) in [
            (OutputColorMapping::NativePq, false, format!("{} PQ", t!("Native"))),
            (OutputColorMapping::Auto, false, format!("{} HDR", t!("Auto"))),
            (OutputColorMapping::StandardPq, true, "HDR10 (PQ)".to_owned()),
            (OutputColorMapping::Unconfirmed, false, t!("Unknown").to_owned()),
        ] {
            let actual = RuntimeOutputFeedback { hdr: Some(raw), mapping, ..legacy };
            let expected = format!("{} · {}\n{} · {expected_label}",
                t!("HDR signaling"), if raw { t!("HDR on") } else { t!("SDR") }, t!("Applied color mapping"));
            for guard in [HdrColorGuard::SDR, HdrColorGuard::AUTO_HDR_ACTIVE, HdrColorGuard::HDR_ACTIVE] {
                assert!(matches!(hdr_readout(guard, actual), Row::Info { value, .. } if value == expected));
            }
            assert_eq!(color_pass::evaluate_color_pipeline_for_scanout(&params,
                hdr_feedback_protected(actual, false, false), true, false), ColorPassPlan::BypassedForHdr);
            assert_eq!(color_pass::evaluate_color_pipeline_for_scanout(&params,
                hdr_feedback_protected(actual, false, false), false, false), ColorPassPlan::BypassedForHdr);
            assert!(current_color_guard_notice(actual, false, false).is_some());
        }
        assert!(!hdr_feedback_protected(legacy, false, true));
        assert!(hdr_feedback_protected(legacy, true, false));
        assert_eq!(night_output_protection(legacy, true, false, true), NightOutputProtection::ProtectionOnly);
        assert!(current_color_guard_notice(legacy, false, false).is_none());
        assert!(matches!(color_pass::evaluate_color_pipeline_for_scanout(&params,
            hdr_feedback_protected(legacy, false, false), false, false), ColorPassPlan::Tier2ViewportOverlay { .. }));
    }

    #[test]
    fn both_skin_overviews_keep_unknown_and_confirmed_output_read_only() {
        for sampled in [None, Some(false), Some(true)] {
            let expected = match sampled { None => t!("Unknown"), Some(false) => t!("SDR"), Some(true) => t!("HDR on") };
            let feedback = RuntimeOutputFeedback { hdr: sampled, ..Default::default() };
            assert_eq!(feedback.signaling_label(), expected);
            let make = || hdr_readout(color_pass::HdrColorGuard::SDR, feedback);
            let default = vec![make()];
            let steam = steam_display_rows(vec![make()], Row::Info { label: String::new(), value: String::new() });
            for rows in [default, steam_display_with_color_disclosure(steam, false)] {
                assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value }
                    if label == t!("HDR Color Guard") && value == &format!("{} · {expected}\n{} · {}", t!("HDR signaling"), t!("Applied color mapping"), t!("Unknown")))));
            }
        }
    }

    #[test]
    fn w52_current_panel_needs_unique_powered_fresh_same_reply_timing() {
        use display_ergonomics::live_output::settings_outputs;
        let now = Instant::now();
        let panel = serde_json::json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":60090},
            "modes":[{"width":1080,"height":1920,"refresh":60090}]});
        let cache = |raw| {
            let (outputs, confirmed_modes) = settings_outputs(&raw);
            OutputCache { outputs, confirmed_modes, at:Some(now), began:Some(now), wake_epoch:3, ..Default::default() }
        };
        let mut good = cache(serde_json::json!([panel]));
        assert_eq!(good.panel_label(now,3,None).as_deref(),Some("60.090 Hz"));
        assert!(good.panel_label(now,4,None).is_none());
        assert!(good.panel_label(now,3,Some(now + Duration::from_millis(1))).is_none());
        assert!(good.panel_label(now + Duration::from_secs(7),3,None).is_none());
        let mut route = unavailable_display_modes();
        let mut moving = OutputCache::default();
        moving.observe_route(&route, now, 3, None);
        moving = OutputCache { route: moving.route, ..good.clone() };
        moving.observe_route(&route, now + Duration::from_millis(1), 3, None);
        assert!(moving.panel_label(now,3,None).is_some());
        route.generation += 1;
        moving.observe_route(&route, now + Duration::from_millis(2), 3, None);
        assert!(moving.panel_label(now,3,None).is_none());
        assert!(moving.outputs.is_empty());
        good.pending = true;
        assert!(good.panel_label(now,3,None).is_none());
        let twin = serde_json::json!({"name":"DSI-1","active":false});
        let mut off = panel.clone(); off["power"] = false.into();
        let mut unknown = panel.clone(); unknown.as_object_mut().unwrap().remove("power");
        let mut stale = panel.clone(); stale["modes"][0]["refresh"] = 60000.into();
        let mut wrong = panel.clone(); wrong["current_mode"]["width"] = 720.into();
        let mut missing = panel.clone(); missing.as_object_mut().unwrap().remove("current_mode");
        let mut unsupported = panel.clone();
        unsupported["current_mode"]["refresh"] = 90000.into();
        unsupported.as_object_mut().unwrap().remove("modes");
        for raw in [serde_json::json!([]),serde_json::json!([panel,twin]),serde_json::json!([off]),
            serde_json::json!([unknown]),serde_json::json!([stale]),serde_json::json!([wrong]),
            serde_json::json!([missing]),serde_json::json!([unsupported])]
        {
            assert!(cache(raw).panel_label(now,3,None).is_none());
        }
    }

    #[test]
    fn w52_dock_summary_retires_saved_profile_and_follows_fresh_exact_route() {
        use display_ergonomics::live_output::settings_outputs;
        use serde_json::json;

        let now = Instant::now();
        let wake = 4;
        let mut guardian = unavailable_display_modes();
        guardian.generation = 7;
        guardian.connector = "DP-1".into();
        guardian.phase = dock_profile::ModePhase::Idle;
        guardian.current = Some(dock_profile::OutputMode { width: 1920, height: 1080, mhz: 59_940 });
        guardian.modes = guardian.current.into_iter().collect();

        let mut old_profile = dock_profile::DockStateMachine::with_defaults().active_plan().clone();
        old_profile.mode_state = dock_profile::DockMode::Docked { connector_id: "DP-1".into() };
        old_profile.connector_id = "DP-1".into();
        old_profile.audio_sink = "old-dock-audio".into();
        old_profile.scaling = dock_profile::ScalingMode::Integer;
        old_profile.display_mode = dock_profile::DisplayMode::new(1920, 1080, 60);
        // Real shape of a successful passive probe: the new generation's
        // receipt can contain the *same connector's* persisted A plan.
        let for_route = |snap: &dock_profile::ModeSnapshot, out: &serde_json::Value| {
            let mut r = dock_profile::DockReceipt::for_source(snap).with_observed_output(&json!([out]));
            r.requested = Some(old_profile.clone());
            r.detail = "DP-1: 1920x1080@59.940Hz, Integer".to_owned();
            r
        };
        let old = json!({"name": "DP-1", "model": "Same Name", "serial": "OLD", "active": true, "power": true,
            "scale": 1.0, "scale_filter": "nearest",
            "current_mode": {"width": 1920, "height": 1080, "refresh": 59_940},
            "modes": [{"width": 1920, "height": 1080, "refresh": 59_940}]});
        let panel = json!({"name": "DSI-1", "model": "Same Name", "active": true, "power": true,
            "current_mode": {"width": 1080, "height": 1920, "refresh": 115_486},
            "modes": [{"width": 1080, "height": 1920, "refresh": 115_486}]});
        let fill = |cache: &mut OutputCache, raw, at| {
            (cache.outputs, cache.confirmed_modes) = settings_outputs(&raw);
            cache.at = Some(at);
            cache.began = Some(at);
            cache.wake_epoch = wake;
        };

        let mut cache = OutputCache::default();
        cache.observe_route(&guardian, now, wake, None);
        fill(&mut cache, json!([panel, old]), now);
        cache.observe_route(&guardian, now, wake, None);
        let draw = |cache: &OutputCache, snap: &dock_profile::ModeSnapshot, at, profile| {
            dock_plan_summary(profile, None, Some((cache, snap)), at, wake, None).0
        };
        let initial = draw(&cache, &guardian, now, Some(&old_profile));
        assert!(initial.contains("DP-1") && initial.contains("59.940 Hz"));
        assert!(!initial.contains("115.486 Hz") && !initial.contains("120.000 Hz"));

        let receipt_a = for_route(&guardian, &old);
        let observed = |cache: &OutputCache, mode: &dock_profile::ModeSnapshot, at, r: &dock_profile::DockReceipt| {
            dock_plan_summary(Some(&old_profile), Some(r), Some((cache, mode)), at, wake, None)
        };
        let (current_a, prefs_a) = observed(&cache, &guardian, now, &receipt_a);
        assert!(current_a.contains("1.00×") && !current_a.contains("old-dock-audio"));
        assert!(prefs_a.as_deref().is_some_and(|s| s.starts_with("DP-1: ") && s.contains("old-dock-audio")));

        let mut replaced = guardian.clone();
        replaced.generation += 1;
        let replug = now + Duration::from_millis(1);
        cache.observe_route(&replaced, replug, wake, None);
        assert_eq!(draw(&cache, &replaced, replug, Some(&old_profile)), t!("Unknown"));
        let mut same_name = old;
        same_name["serial"] = json!("REPLACEMENT");
        let mut stale = same_name.clone();
        stale["modes"] = json!([{"width":1920,"height":1080,"refresh":60_000}]);
        fill(&mut cache, json!([panel, stale]), replug);
        assert_eq!(draw(&cache, &replaced, replug, None), t!("Unknown"));
        fill(&mut cache, json!([same_name]), replug);
        cache.observe_route(&replaced, replug, wake, None);
        let replacement = draw(&cache, &replaced, replug, None);
        assert!(replacement.contains("59.940 Hz") && !replacement.contains("old-dock-audio"));
        let receipt_b = for_route(&replaced, &same_name);
        let (current_b, prefs_b) = observed(&cache, &replaced, replug, &receipt_b);
        assert!(current_b.contains("DP-1") && current_b.contains("59.940 Hz") && current_b.contains("1.00×"));
        assert!(!current_b.contains(dock_scaling_label(dock_profile::ScalingMode::Integer)));
        assert!(!current_b.contains("old-dock-audio"));
        assert_eq!(prefs_b, prefs_a); // port preference, not B's current scaling enum or audio route
        assert_eq!(observed(&cache, &replaced, replug, &receipt_a), (current_b, None));

        // A nearest-neighbour 1:1 observation can satisfy both Auto and
        // Integer. Neither policy can be inferred from that observed value.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut checks = Vec::new();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
                crate::builtin::with_language(lang, || {
                    for mode in [dock_profile::ScalingMode::Auto, dock_profile::ScalingMode::Integer] {
                        let mut receipt = for_route(&replaced, &same_name);
                        receipt.requested.as_mut().unwrap().scaling = mode;
                        receipt.detail = format!("DP-1: 1920x1080@59.940Hz, {mode:?}");
                        for expanded in [true, false, true] {
                            let summary = observed(&cache, &replaced, replug, &receipt);
                            let scale = Row::Info { label: String::new(), value: String::new() };
                            let page = steam_launcher_display_rows(dock_summary_rows(summary).collect(), scale,
                                expanded, true, SettingsState::default().color_edit_witness(), wake, 5, 7,
                                LauncherOutputScope::External, true);
                            let info: Vec<_> = page.iter().filter_map(|r| match r {
                                Row::Info { label, value } if label == t!("Dock & External Display Profile")
                                    || label == t!("Saved settings") => Some((label, value)),
                                _ => None,
                            }).collect();
                            checks.push(info.len() == if expanded { 2 } else { 0 });
                            if let [(_, live), (origin, port)] = info.as_slice() {
                                checks.push(live.contains("59.940 Hz") && live.contains("1.00×")
                                    && !live.contains("old-dock-audio") && !live.contains(dock_scaling_label(mode)));
                                checks.push(origin.as_str() == t!("Saved settings") && port.starts_with("DP-1: ")
                                    && port.contains(dock_scaling_label(mode)) && port.contains("old-dock-audio"));
                                for (label, value) in &info {
                                    for text in [label.as_str(), value.as_str()] {
                                        // Same wrapping primitive as the narrow native settings Info row.
                                        let galley = layout_wrapped(ui.painter(), text, w::font(22.5), Color32::WHITE,
                                            170.0, usize::MAX);
                                        checks.push(!galley.elided && galley.job.text == text && galley.size().x <= 170.5);
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
        textures.finish(&mut frame);
        assert!(!checks.is_empty() && checks.into_iter().all(|holds| holds));
        let mut no_id = cache.clone();
        no_id.outputs[0].id.1[2].clear();
        assert_eq!(observed(&no_id, &replaced, replug, &receipt_b), (t!("Unknown").to_owned(), None));
        assert_eq!(observed(&cache, &replaced, replug + Duration::from_secs(7), &receipt_b),
            (t!("Unknown").to_owned(), None));

        let returned = now + Duration::from_millis(2);
        let detached = unavailable_display_modes();
        cache.observe_route(&detached, returned, wake, None);
        fill(&mut cache, json!([]), returned);
        assert_eq!(draw(&cache, &detached, returned, Some(&old_profile)), t!("Unknown"));
        fill(&mut cache, json!([panel]), returned);
        let internal = draw(&cache, &detached, returned, Some(&old_profile));
        assert!(internal.contains("DSI-1") && internal.contains("115.486 Hz"));
        assert!(!internal.contains("DP-1") && !internal.contains("old-dock-audio"));
        assert_eq!(draw(&cache, &detached, returned + Duration::from_secs(7), None), t!("Unknown"));
    }

    #[test]
    fn m25g_external_rejoin_retires_cached_scope_until_current_scan_agrees() {
        use display_ergonomics::live_output::settings_outputs;
        use LauncherOutputScope::*;
        use serde_json::json;
        let start = Instant::now();
        let timing = dock_profile::OutputMode { width:1920, height:1080, mhz:59_940 };
        let mut native = dock_profile::ModeSnapshot { generation:9, connector:"DP-1".into(),
            current:Some(timing), modes:vec![timing], automatic:false, ticket:None,
            phase:dock_profile::ModePhase::Idle, remaining_ms:0, detail:String::new() };
        let display = |serial| json!({"name":"DP-1", "model":"Same model", "serial":serial,
            "active":true, "power":true, "current_mode":{"width":1920,"height":1080,"refresh":59940},
            "modes":[{"width":1920,"height":1080,"refresh":59940}]});
        let scan = |cache: &mut OutputCache, snap: &dock_profile::ModeSnapshot, raw, at, wake| {
            (cache.outputs, cache.confirmed_modes) = settings_outputs(&raw);
            cache.at = Some(at);
            cache.began = Some(at);
            cache.wake_epoch = wake;
            cache.pending = false;
            cache.observe_route(snap, at, wake, None);
        };
        let mut cache = OutputCache::default();
        cache.observe_route(&native, start, 1, None);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),start,1,None),(Unknown,false));
        scan(&mut cache,&native,json!([display("old")]),start,1);
        let initial = cache.external_mode_scope(&native,start,1,None).unwrap();
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),start,1,None),(External,true));

        let wake_at = start + Duration::from_secs(1);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),wake_at,2,None),(Unknown,false));
        assert!(cache.external_mode_scope(&native,wake_at,1,Some(wake_at)).is_none());
        scan(&mut cache,&native,json!([]),wake_at,2);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),wake_at,2,None),(Unknown,false));
        scan(&mut cache,&native,json!([display("old"),{"name":"DP-1","active":false}]),wake_at,2);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),wake_at,2,None),(External,false));
        scan(&mut cache,&native,json!([display("old")]),wake_at,2);
        let recovered = cache.external_mode_scope(&native,wake_at,2,None).unwrap();
        assert_ne!(initial,recovered);
        scan(&mut cache,&native,json!([]),wake_at,2);
        scan(&mut cache,&native,json!([display("old")]),wake_at,2);
        let after_empty = cache.external_mode_scope(&native,wake_at,2,None).unwrap();
        assert_ne!(recovered,after_empty); // the same mode and wake do not revive an old menu
        scan(&mut cache,&native,json!([display("different")]),wake_at,2);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),wake_at,2,None),(External,false));
        native.generation += 1;
        let replace_at = wake_at + Duration::from_millis(1);
        cache.observe_route(&native, replace_at, 2, None);
        assert!(cache.external_mode_scope(&native,replace_at,2,None).is_none());
        scan(&mut cache,&native,json!([display("different")]),replace_at,2);
        let replacement = cache.external_mode_scope(&native,replace_at,2,None).unwrap();
        assert_ne!(after_empty,replacement);
        assert_eq!(classify_launcher_output(Some(&cache),Some(&native),replace_at,2,None),(External,true));

        // Replugging the same identity with drifted 1.50x/nearest retires the
        // previous generation's scope until the new generation's scan agrees.
        native.generation += 1;
        let drift_at = replace_at + Duration::from_millis(1);
        cache.observe_route(&native, drift_at, 2, None);
        assert!(cache.external_mode_scope(&native, drift_at, 2, None).is_none());
        let mut drifted = display("different");
        drifted["scale"] = json!(1.5);
        drifted["scale_filter"] = json!("nearest");
        scan(&mut cache, &native, json!([drifted]), drift_at, 2);
        let drifted_scope = cache.external_mode_scope(&native, drift_at, 2, None).unwrap();
        assert_ne!(replacement, drifted_scope);
        assert_eq!(classify_launcher_output(Some(&cache), Some(&native), drift_at, 2, None), (External, true));
    }

    #[test]
    fn w40_wake_output_edit_requires_exact_fresh_identity_observation_and_property() {
        use display_ergonomics::live_output::{Identity,Output,Property};
        let start=Instant::now();
        let id=|serial:&str| Identity("HDMI-A-1".into(),["maker".into(),"model".into(),serial.into()]);
        let output=|serial:&str,mode| Output{id:id(serial),mode:Some(mode),power:Some(true),scale:Some(1.0),scale_filter:None,
            rotation:Some("normal"),vrr:Some(false),vrr_capable:true};
        let mode=(1920,1080,60000);
        let mut cache=OutputCache{route:None,pending:false,at:Some(start),began:Some(start),wake_epoch:1,
            outputs:vec![output("A123",mode)],confirmed_modes:vec![],notice:None,..Default::default()};
        let first=cache.observation(start,1,None).unwrap();
        let old=OutputPropertyEdit{observation:first,id:id("A123"),mode,old:Property::Vrr(false),new:Property::Vrr(true)};
        assert!(cache.accepts(&old,start,1,None));
        assert!(!cache.accepts(&old,start,2,None));
        assert!(!cache.accepts(&old,start+Duration::from_secs(7),1,None));
        cache.pending=true;
        assert!(cache.observation(start,1,None).is_none());
        assert!(!cache.accepts(&old,start,1,None));
        cache.pending=false;
        let fresh=start+Duration::from_secs(1);
        cache.wake_epoch=2;cache.at=Some(fresh);cache.began=Some(fresh);
        cache.outputs.clear();
        assert!(!cache.accepts(&old,fresh,2,None));
        cache.outputs.push(output("B456",(2560,1440,120000)));
        assert!(!cache.accepts(&old,fresh,2,None));
        let second=cache.observation(fresh,2,Some(fresh)).unwrap();
        let new=OutputPropertyEdit{observation:second,id:id("B456"),mode:(2560,1440,120000),
            old:Property::Rotation("normal"),new:Property::Rotation("90")};
        assert!(cache.accepts(&new,fresh,2,Some(fresh)));
        assert!(!cache.accepts(&new,fresh,2,Some(fresh+Duration::from_millis(1))));
        cache.outputs[0].rotation=Some("180");
        assert!(!cache.accepts(&new,fresh,2,None));
        cache.outputs[0].rotation=Some("normal");
        cache.outputs.push(output("A123",mode));
        assert!(!cache.accepts(&new,fresh,2,None),"duplicate connector is not a unique target");
    }

    #[test]
    fn m35g_panel_refresh_reason_tracks_existing_probe_without_external_hz() {
        use display_ergonomics::live_output::settings_outputs;
        use PanelRefreshLockReason::*;
        use serde_json::json;
        let now = Instant::now();
        let external = json!({"name":"DP-1","active":true,"power":true,
            "current_mode":{"width":3840,"height":2160,"refresh":144000}});
        let panel = json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":60090},
            "modes":[{"width":1080,"height":1920,"refresh":60090}]});
        let inactive = json!({"name":"DSI-1","active":false,"power":false});
        let malformed = json!({"name":"DSI-1","active":true,"power":true,
            "current_mode":{"width":1080,"height":1920,"refresh":0}});
        let cache = |raw: Option<&serde_json::Value>| {
            let (outputs, confirmed_modes) = raw.map(settings_outputs).unwrap_or_default();
            OutputCache { outputs, confirmed_modes, panel_absent: raw_panel_absent(raw),
                at: Some(now), began: Some(now), wake_epoch: 3, ..Default::default() }
        };
        let ext_only = json!([external.clone()]);
        let inactive_panel = json!([external.clone(), inactive]);
        let bad_panel = json!([external.clone(), malformed]);
        let duplicate = json!([external.clone(), panel.clone(), panel.clone()]);
        let good = json!([external, panel]);
        for (raw, reason) in [(None, Unverified), (Some(&ext_only), Unavailable),
            (Some(&inactive_panel), Unavailable), (Some(&bad_panel), Unverified),
            (Some(&duplicate), Unverified)] {
            let mut state = cache(raw);
            assert_eq!(state.panel_lock_reason(now, 3, None), reason);
            assert_eq!(state.panel_mhz(now, 3, None), None);
            assert_eq!(state.panel_lock_reason(now, 4, None), Unverified);
            assert_eq!(state.panel_lock_reason(now + Duration::from_secs(7), 3, None), Unverified);
            state.pending = true;
            assert_eq!(state.panel_lock_reason(now, 3, None), Pending);
            assert_eq!(state.panel_mhz(now, 3, None), None);
        }
        assert!(!raw_panel_absent(Some(&json!([]))));
        assert!(!raw_panel_absent(Some(&json!([{"name":null}]))));
        let current = cache(Some(&good));
        assert_eq!(current.panel_mhz(now, 3, None), Some(60090), "never external 144000");
        assert!(current.panel_mhz(now, 3, Some(now + Duration::from_millis(1))).is_none());
        for reason in [Pending, Unavailable, Unverified] {
            let mut text = panel_refresh_note(t!("Factory default"), None, None);
            append_panel_refresh_lock_reason(&mut text, reason);
            assert!(text.contains(t!("Saved settings")) && text.contains(t!("Current")) && text.contains(t!("Unknown")));
            assert_eq!(text.contains(t!("Display update in progress; try again.")), reason == Pending);
            assert_eq!(text.contains(t!("Not verified")), reason == Unverified);
            assert_eq!(text.contains(t!("Unavailable")), reason == Unavailable);
            assert!(!text.contains("144") && !text.contains("60.090"));
        }
    }

    #[test]
    fn w40_refresh_waits_for_actual_current_readback() {
        let request = panel_refresh::OdinRefreshRate::Hz120;
        assert!(!panel_refresh_edit_ready(Some(request), true, Some("60.000 Hz")));
        assert!(!panel_refresh_edit_ready(Some(request), false, None));
        assert!(!panel_refresh_edit_ready(None, true, None));
        assert!(panel_refresh_edit_ready(None, true, Some("120.000 Hz")));
        // Unmanaged previews can still edit the saved preference without a
        // fictitious live mode; no hardware is involved.
        assert!(panel_refresh_edit_ready(None, false, None));
    }

    #[test]
    fn w11_refresh_note_does_not_render_a_request_as_current_or_saved() {
        let request = panel_refresh::OdinRefreshRate::Hz120;
        let note = panel_refresh_note("calibration", Some(request), Some("59.940 Hz"));
        assert!(note.contains("59.940 Hz"));
        assert!(note.contains(&refresh_rate_label(request)));
        assert!(note.contains(t!("Requested refresh rate")));
        let unknown = panel_refresh_note("calibration", None, None);
        assert!(unknown.contains(t!("Unknown")));
        assert!(!unknown.contains(&refresh_rate_label(request)));
    }

    #[test]
    fn w53_settings_refresh_picker_retires_old_gesture_and_reopens_on_new_owner() {
        use super::super::dropdowns::{ListedChoiceOrigin, ListedDropdown, SettingsDropdownFrame};
        use panel_refresh::OdinRefreshRate::{Hz60, Hz120};
        use serde_json::json;

        let panel = |id: u64, w: u32, h: u32, rotation: &str| json!([{
            "id":id,"name":"DSI-1","active":true,"power":true,"non_desktop":false,
            "transform":rotation, "current_mode":{"width":w,"height":h,"refresh":60000},
            "modes":[{"width":w,"height":h,"refresh":60000},{"width":w,"height":h,"refresh":120000}]
        }]);
        let now = Instant::now();
        let route = (Id::new("synthetic DSI"), now);
        let review = |raw, epoch, op| panel_refresh::SettingsPanelTicket::fixture(&raw, epoch, op)
            .map(|ticket| PanelRateReview { ticket, route, guardian_generation: 9 });
        let a = review(panel(1,1080,1920,"90"), 11, 7).unwrap();
        let b = review(panel(2,720,1280,"90"), 11, 7).unwrap();
        let rotated = review(panel(1,1080,1920,"normal"), 11, 7).unwrap();
        let epoch = review(panel(1,1080,1920,"90"), 12, 7).unwrap();
        let op = review(panel(1,1080,1920,"90"), 11, 8).unwrap();
        let hdmi = review(json!([{"id":2,"name":"HDMI-A-1","active":true}]),12,7);
        assert!(hdmi.is_none());
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1060.0, 720.0));
        let row = Id::unique(("bp-set-row", DISPLAY, "disp-refresh-rate"));

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::French] {
            for scale in [1.0, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut sheet = ListedDropdown::default();
                let mut frame = |origin: Option<&PanelRateReview>, visit: u64, open: bool, down: bool,
                    confirm: bool| {
                    let mut selection = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen), focused:true,
                        ..Default::default() }, |ui| {
                        let visit = refresh_gesture_visit(&ctx, visit, 0);
                        let Some(origin) = origin else {
                            sheet.retire_row(DISPLAY, row);
                            selection = sheet.draw(ui,screen,scale,&SettingsDropdownFrame {
                                confirm, ..Default::default() },None).map(|(_,_,pick)| pick.map(|(_,i)| i));
                            return;
                        };
                        let label = i18n::tr_for_language(lang, "Refresh rate");
                        let step = keyed_menu_step([Hz60,Hz120].map(|rate|
                            (refresh_option_key(rate,visit,1,None,Some(60000),Some(origin)), refresh_rate_label(rate))),
                            Some(0), |_,_,_,_| panic!("synthetic picker must not operate hardware"));
                        let presented = ListedChoiceOrigin { section: DISPLAY, row, title:label.to_owned(),
                            value: refresh_rate_label(Hz60), options: step.menu.clone().unwrap() };
                        sheet.route_row(&ctx, presented, step, open);
                        let input = SettingsDropdownFrame { dir: down.then_some(Dir::Down),
                            confirm, ..Default::default() };
                        selection = sheet.draw(ui,screen,scale,&input,None)
                            .map(|(_,_,pick)| pick.map(|(_,i)| i));
                    });
                    textures.finish(&mut out);
                    selection
                };
                for (replaced, visit) in [(Some(&b),1),(Some(&rotated),1), (Some(&epoch),1),
                    (Some(&op),1),(None,1), (Some(&a),2)] {
                    assert_eq!(frame(Some(&a),1,true,false,true), None);
                    assert_eq!(frame(Some(&a),1,false,false,false), None);
                    assert_eq!(frame(Some(&a),1,false,true,false), None);
                    // Stale confirmation retires, returning no StepAct (therefore
                    // no request, writer or save), even with identical 60 Hz text.
                    assert_eq!(frame(replaced,visit,false,false,true), Some(None));
                }
                assert_eq!(frame(Some(&b),3,true,false,true), None);
                assert_eq!(frame(Some(&b),3,false,false,false), None);
                assert_eq!(frame(Some(&b),3,false,true,false), None);
                assert_eq!(frame(Some(&b),3,false,false,true), Some(Some(1)));
                assert_eq!(frame(Some(&b),3,false,false,true), None);
            }
        }
    }

    #[test]
    fn w53_panel_refresh_settings_separates_saved_current_and_allows_same_tier_retry() {
        use super::super::dropdowns::{settings_dropdown_layout, settings_dropdown_preferred_width};
        use panel_refresh::OdinRefreshRate::{Hz60, Hz120};

        // Idle undock return: saved baseline is 120 Hz while live DSI-1 still reads 60.090 Hz.
        assert!(panel_refresh_same_tier_retry_available(Some(Hz120), Some(60_090), false, true));
        assert!(!panel_refresh_same_tier_retry_available(Some(Hz120), Some(120_088), false, true));
        assert!(!panel_refresh_same_tier_retry_available(Some(Hz120), Some(60_090), true, true));
        assert!(!panel_refresh_same_tier_retry_available(Some(Hz120), Some(60_090), false, false));
        assert!(!panel_refresh_same_tier_retry_available(Some(Hz120), None, false, true));

        // Explicit menu Pick on already-saved tier retries hardware only when mismatched & idle.
        assert_eq!(panel_refresh_resolve_target(Hz120, Hz120, Some(60_090), false, true, ChoiceChange::Pick(1)), Some(Hz120));
        assert_eq!(panel_refresh_resolve_target(Hz120, Hz120, Some(60_090), false, true, ChoiceChange::Step(1)), None);
        assert_eq!(panel_refresh_resolve_target(Hz120, Hz120, Some(120_088), false, true, ChoiceChange::Pick(1)), None);
        assert_eq!(panel_refresh_resolve_target(Hz120, Hz120, Some(60_090), true, true, ChoiceChange::Pick(1)), None);
        assert_eq!(panel_refresh_resolve_target(Hz120, Hz60, Some(60_090), false, true, ChoiceChange::Pick(0)), Some(Hz60));

        // Option labels distinguish Retry for the saved mismatched tier vs normal labels.
        let retry_label = panel_refresh_option_label(Hz120, Some(Hz120), true);
        assert!(retry_label.contains(&refresh_rate_label(Hz120)) && retry_label.contains(t!("Retry")));
        assert_eq!(panel_refresh_option_label(Hz60, Some(Hz120), true), refresh_rate_label(Hz60));
        assert_eq!(panel_refresh_option_label(Hz120, Some(Hz120), false), refresh_rate_label(Hz120));

        // Mismatch note clearly separates Saved and Current and wraps cleanly in zh-CN at 100%/150%.
        let mismatch = panel_refresh_mismatch_note(t!("Factory default"), Hz120, Some("60.090 Hz"));
        assert!(mismatch.contains(t!("Saved settings")) && mismatch.contains(&refresh_rate_label(Hz120)));
        assert!(mismatch.contains(t!("Current")) && mismatch.contains("60.090 Hz"));

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|opt| opt.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut layout_checks = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let lang = i18n::Lang::SimplifiedChinese;
            let saved = i18n::tr_for_language(lang, "Saved settings");
            let current = i18n::tr_for_language(lang, "Current");
            let cal = i18n::tr_for_language(lang, "Factory default");
            let zh_note = format!("{saved}: 120 Hz · {cal}\n{current}: 60.090 Hz");
            for scale in [1.0_f32, 1.5_f32] {
                let field = settings_dropdown_layout(
                    960.0, scale, settings_dropdown_preferred_width("disp-refresh-rate", 0.0, scale),
                );
                let room = field.columns.label_right - field.columns.label_left;
                let laid = layout_wrapped(ui.painter(), &zh_note, w::font(12.0 * scale), Color32::WHITE, room, 3);
                layout_checks.push((scale, room, laid.size().x, laid.elided));
            }
        });
        textures.finish(&mut out);
        assert_eq!(layout_checks.len(), 2);
        for (scale, room, ink, elided) in layout_checks {
            assert!(room > 0.0 && ink <= room + 1.0 && !elided,
                "zh-CN refresh mismatch note elided at scale {scale}: ink={ink} room={room}");
        }
    }

    #[test]
    fn live_register_counts_are_not_refresh_rate_choices() {
        let factory = panel_refresh::PanelCalibrationStatus {
            supported: true, live_120: Some(56), live_60: Some(2006), ..Default::default()
        };
        assert_eq!(refresh_calibration_subtitle(Some(&factory)), t!("Factory default"));
        let calibrated = panel_refresh::PanelCalibrationStatus { saved_120: Some(57), ..factory };
        assert_eq!(refresh_calibration_subtitle(Some(&calibrated)), t!("Calibrated"));
        let unsupported = panel_refresh::PanelCalibrationStatus { supported: false, ..calibrated };
        assert_eq!(refresh_calibration_subtitle(Some(&unsupported)), refresh_calibration_subtitle(None));
        assert_eq!(refresh_calibration_subtitle(None), t!("Read-only · Standard panel timing"));
    }
}

// Display settings schema, atomic-writer bridge and color disclosure labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(in crate::bigpicture) struct DisplayColorPersist {
    pub(super) color_settings: color_pass::DisplayColorSettings,
    pub(super) night_mode: display_ergonomics::NightModeConfig,
}

pub(super) const DISPLAY_COLOR_FILENAME: &str = "display-color.json";

pub(in crate::bigpicture) fn persist_display_color_parts(
    expected: &DisplayColorPersist,
    desired: &DisplayColorPersist,
) -> std::io::Result<DisplayColorPersist> {
    persist_display_color_parts_if(expected, desired, || true)
}

fn persist_display_color_parts_if(
    expected: &DisplayColorPersist,
    desired: &DisplayColorPersist,
    current: impl Fn() -> bool,
) -> std::io::Result<DisplayColorPersist> {
    let path = client::store::config_dir().join(DISPLAY_COLOR_FILENAME);
    persist_display_color_at(&path, expected, desired, current)
}

// The standalone editor captures its path on admission. Its blocking worker
// and native QAM both pass a revocable check; ordinary Settings is unchanged.
fn persist_display_color_at(path: &std::path::Path, expected: &DisplayColorPersist,
    desired: &DisplayColorPersist, current: impl Fn() -> bool,
) -> std::io::Result<DisplayColorPersist> {
    use std::io::{Error, ErrorKind};
    if !current() { return Err(ErrorKind::WouldBlock.into()); }
    let color_changed = expected.color_settings != desired.color_settings;
    if color_changed {
        // A slider or preset derives its meaning from the full color choice,
        // not just from the numeric leaf that the field writer would change.
        let current = read_display_color_from_path(&path)?.color_settings;
        if current != expected.color_settings && current != desired.color_settings {
            return Err(Error::new(ErrorKind::WouldBlock, "display color basis changed"));
        }
    }
    let observed = display_ergonomics::persist_preference_fields_checked(path, expected, desired, DisplayColorPersist::default(), current)?;
    if color_changed && observed.color_settings.sanitized() != desired.color_settings {
        return Err(Error::new(ErrorKind::WouldBlock, "display color basis not confirmed"));
    }
    Ok(observed)
}

pub(in crate::bigpicture) fn report_display_color_save(result: std::io::Result<bool>, actions: &mut Vec<Action>) -> bool {
    match result {
        Ok(changed) => changed,
        Err(error) => {
            display_save_error(actions, t!("Could not save display settings."), error);
            false
        }
    }
}

#[test]
fn display_color_parts_returns_io_failure_and_emits_one_toast() {
    COLOR_PREFERENCE_RECEIPT.set(None);
    let ctx = egui::Context::default();
    let mut settings = SettingsState::default();
    let mut actions = Vec::new();
    let painted = settings.color_edit_witness();
    let failure = commit_confirmed_color(&mut settings, &ctx, painted, |color| color.set_temperature_k(4200),
        |_, _| Err(std::io::ErrorKind::PermissionDenied.into()));
    assert_eq!(failure.as_ref().unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!report_display_color_save(failure, &mut actions));
    assert!(matches!(actions.as_slice(), [Action::Toast(message)]
        if message == t!("Could not save display settings.")));
    assert_eq!(settings.color_edit_witness(), painted);
}

#[test]
fn w52_builtin_vibrancy_notches_take_the_first_step_in_both_directions() {
    use color_pass::{ColorPreset, DisplayColorSettings};
    let steps = &DISPLAY_VIBRANCY_STEPS;
    for (preset, value, left, right) in [
        (ColorPreset::Srgb, 0.85, 0.80, 0.90),
        (ColorPreset::Boosted, 1.15, 1.10, 1.20),
        (ColorPreset::Native, 1.00, 0.95, 1.05),
    ] {
        let mut selected = DisplayColorSettings::default();
        selected.apply_preset(preset);
        let index = selected.vibrancy_index();
        assert_eq!(selected.vibrancy, value);
        assert_eq!(steps[index], value);
        for (delta, expected) in [(-1, left), (1, right)] {
            let next = ChoiceChange::Step(delta).index(steps.len(), index);
            let mut edited = selected;
            edited.set_vibrancy(steps[next]);
            assert_eq!(edited.preset, ColorPreset::Custom);
            assert_eq!(edited.vibrancy, expected);
            assert_eq!(edited.vibrancy_index(), next);
            assert_eq!(ChoiceChange::Pick(next).index(steps.len(), index), next);
        }
    }
    for (index, &value) in steps.iter().enumerate() {
        let mut custom = DisplayColorSettings::default();
        custom.set_vibrancy(value);
        assert_eq!(custom.vibrancy_index(), index);
        let fraction = (value - 0.5) / 1.5;
        assert_eq!((fraction * (steps.len() - 1) as f32).round() as usize, index);
    }
}

#[test]
fn w52_legacy_boosted_readout_preserves_storage_and_custom_across_drawer_reentry() {
    use color_pass::ColorPreset;
    COLOR_PREFERENCE_RECEIPT.set(None);
    let mut legacy = DisplayColorPersist::default();
    legacy.color_settings = serde_json::from_str(
        r#"{"preset":"boosted","vibrancy":1.25,"temperature_k":6500,"custom_vibrancy":1.37,"custom_temperature_k":4150}"#,
    ).unwrap();
    publish_color_receipt(legacy);
    let launcher = SettingsState::default();
    let drawer = SettingsState::default();
    assert_eq!(launcher.color_settings().vibrancy, 1.15);
    let painted = drawer.color_edit_witness();
    assert_eq!(painted.settings.for_controls(), launcher.color_settings());
    assert_eq!(painted.settings.vibrancy, 1.25);
    assert_eq!(launcher.committed_display_snapshot(), legacy);
    let mut custom = painted.settings;
    custom.apply_preset(ColorPreset::Custom);
    assert_eq!((custom.vibrancy, custom.temperature_k), (1.37, 4150));
    assert_eq!(drawer.committed_display_snapshot(), legacy);
    COLOR_PREFERENCE_RECEIPT.set(None);
}

#[test]
fn w40_two_color_surfaces_share_confirmed_result_and_refuse_old_replays() {
    use color_pass::ColorPreset;
    COLOR_PREFERENCE_RECEIPT.set(None);
    let launcher_ctx = egui::Context::default();
    let drawer_ctx = egui::Context::default();
    let mut launcher = SettingsState::default();
    let mut drawer = SettingsState::default();
    let old = launcher.color_edit_witness();
    let mut disk = launcher.committed_display_snapshot();
    disk.night_mode.color_temp_kelvin = 4600;
    let mut raw = serde_json::to_value(disk).unwrap();
    raw["future_field"] = serde_json::json!(7);
    let mut persist = |from: &DisplayColorPersist, to: &DisplayColorPersist| {
        disk = display_ergonomics::merge_preference_fields(from, to, &disk, &mut raw)?;
        Ok(disk)
    };
    assert!(commit_confirmed_color(&mut drawer, &drawer_ctx, old, |c| c.apply_preset(ColorPreset::Boosted),
        &mut persist).unwrap());
    let boosted = launcher.color_edit_witness();
    assert_eq!(boosted.settings.preset, ColorPreset::Boosted);
    assert_eq!(launcher.night_mode_config().color_temp_kelvin, 4600);
    assert!(commit_confirmed_color(&mut launcher, &launcher_ctx, boosted, |c| c.apply_preset(ColorPreset::Native),
        &mut persist).unwrap());
    let confirmed = drawer.color_edit_witness();
    assert_eq!(confirmed.settings, old.settings);
    assert_ne!(confirmed.revision, old.revision);
    let stale = commit_confirmed_color(&mut drawer, &drawer_ctx, old, |c| c.set_vibrancy(1.4),
        |_, _| panic!("ABA must not reach persistence"));
    assert_eq!(stale.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    let mismatched = commit_confirmed_color(&mut drawer, &drawer_ctx, confirmed, |c| c.set_temperature_k(4100),
        |from, _| Ok(*from));
    assert_eq!(mismatched.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(launcher.color_edit_witness(), confirmed);
    assert_eq!(raw["future_field"], 7);
    assert_eq!(disk.night_mode.color_temp_kelvin, 4600);
    COLOR_PREFERENCE_RECEIPT.set(None);
}

#[test]
fn w51_night_only_aba_retires_settings_and_qam_paint_on_the_same_global_revision() {
    COLOR_PREFERENCE_RECEIPT.set(None);
    let launcher_ctx = egui::Context::default();
    let drawer_ctx = egui::Context::default();
    let mut launcher = SettingsState::default();
    let mut drawer = SettingsState::default();
    let a = launcher.committed_display_snapshot();
    publish_display_readback(&mut launcher, &launcher_ctx, a);
    let old = launcher.color_edit_witness();
    let different_kelvin = if a.night_mode.color_temp_kelvin == 3400 { 4800 } else { 3400 };
    assert!(commit_confirmed_display(&mut drawer, &drawer_ctx, old,
        |_, night| night.color_temp_kelvin = different_kelvin,
        |_, desired| Ok(*desired)).unwrap());
    let b = launcher.color_edit_witness();
    assert_ne!(old.revision(), b.revision());
    assert_eq!(old.settings, b.settings);
    assert_eq!(b.night_mode.color_temp_kelvin, different_kelvin);
    assert!(commit_confirmed_display(&mut launcher, &launcher_ctx, b,
        |_, night| *night = a.night_mode, |_, desired| Ok(*desired)).unwrap());
    let fresh = drawer.color_edit_witness();
    assert_eq!(fresh.settings, old.settings);
    assert_eq!(fresh.night_mode, old.night_mode);
    assert_ne!(fresh.revision(), old.revision());
    // This is the same matching gate used before the QAM manual/schedule edit.
    assert!(!fresh.matches_night(old.night_mode, old.revision()));
    assert!(fresh.matches_night(fresh.night_mode, fresh.revision()));
    // The same delayed Settings schedule/tint or color gesture may not reach disk.
    assert_eq!(commit_confirmed_display(&mut drawer, &drawer_ctx, old,
        |_, _| panic!("obsolete night gesture"),
        |_, _| panic!("obsolete night persistence")).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(commit_confirmed_color(&mut launcher, &launcher_ctx, old,
        |_| panic!("obsolete color gesture"),
        |_, _| panic!("obsolete color persistence")).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    // A no-op, failed write and unconfirmed readback must not advance the generation.
    assert!(!commit_confirmed_display(&mut drawer, &drawer_ctx, fresh,
        |_, _| {}, |_, _| panic!("no-op")).unwrap());
    assert_eq!(commit_confirmed_display(&mut drawer, &drawer_ctx, fresh,
        |_, night| night.color_temp_kelvin = different_kelvin,
        |_, _| Err(std::io::ErrorKind::PermissionDenied.into())).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(commit_confirmed_display(&mut drawer, &drawer_ctx, fresh,
        |_, night| night.color_temp_kelvin = different_kelvin,
        |from, _| Ok(*from)).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(launcher.color_edit_witness(), fresh);
    assert!(commit_confirmed_display(&mut drawer, &drawer_ctx, fresh,
        |_, night| night.color_temp_kelvin = different_kelvin,
        |_, desired| Ok(*desired)).unwrap());
    assert_ne!(launcher.color_edit_witness().revision(), fresh.revision());
    COLOR_PREFERENCE_RECEIPT.set(None);
}

const NIGHT_KELVIN_STEP_K: u16 = 100;
const NIGHT_KELVIN_STEPS: usize = ((display_ergonomics::MAX_COLOR_TEMP_KELVIN
    - display_ergonomics::MIN_COLOR_TEMP_KELVIN) / NIGHT_KELVIN_STEP_K) as usize + 1;

fn night_kelvin_levels(current: u16) -> (Vec<u16>, usize) {
    let current = display_ergonomics::clamp_color_temp_kelvin(current);
    let mut levels: Vec<_> = (display_ergonomics::MIN_COLOR_TEMP_KELVIN..=display_ergonomics::MAX_COLOR_TEMP_KELVIN)
        .step_by(usize::from(NIGHT_KELVIN_STEP_K)).collect();
    let selected = levels.binary_search(&current).unwrap_or_else(|at| {
        levels.insert(at, current);
        at
    });
    (levels, selected)
}

// All directional steps start at the real saved K, not a rounded index.
// The ordinary legacy choice retains ascending Kelvin; Steam warmth faces
// the opposite direction and cannot wrap a press across either endpoint.
fn step_night_kelvin(current: u16, delta: i32, warmth: bool, wrap: bool) -> Option<u16> {
    if delta == 0 { return None; }
    let current = display_ergonomics::clamp_color_temp_kelvin(current);
    let (levels, selected) = night_kelvin_levels(current);
    let direction = if warmth { -delta.signum() } else { delta.signum() };
    let next = levels[step_index(levels.len(), selected, direction, wrap && !warmth)];
    (next != current).then_some(next)
}

fn night_warmth_fraction(current: u16) -> f32 {
    let max = display_ergonomics::MAX_COLOR_TEMP_KELVIN;
    let min = display_ergonomics::MIN_COLOR_TEMP_KELVIN;
    f32::from(max - display_ergonomics::clamp_color_temp_kelvin(current)) / f32::from(max - min)
}

fn night_warmth_target(current: u16, change: ChoiceChange) -> Option<u16> {
    let current = display_ergonomics::clamp_color_temp_kelvin(current);
    match change {
        ChoiceChange::Step(delta) => step_night_kelvin(current, delta, true, false),
        ChoiceChange::Pick(index) if index < NIGHT_KELVIN_STEPS => {
            let target = display_ergonomics::MAX_COLOR_TEMP_KELVIN - index as u16 * NIGHT_KELVIN_STEP_K;
            (target != current).then_some(target)
        }
        ChoiceChange::Pick(_) => None,
    }
}


pub(super) fn display_color_labels<'a>(key: &str, label: &'a str) -> Option<(&'static str, &'a str)> {
    if key == ADVANCED_VIEW { return Some(("", label)); }
    if key == NIGHT_RESET { return Some((t!("Night Mode Tint"), label)); }
    display_color_action_field(key, label).map(|button| (t!("Display colors"), button))
}

pub(super) fn display_color_action_field<'a>(key: &str, label: &'a str) -> Option<&'a str> {
    (key == DISPLAY_COLOR_DISCLOSURE).then_some(label)
}

#[cfg(test)]
#[test]
fn display_boundary_keeps_disclosure_identity_and_returns_the_same_live_values() {
    let caption = String::from("fixture button");
    let (title, button) = display_color_labels(DISPLAY_COLOR_DISCLOSURE, &caption).unwrap();
    assert_eq!(title, t!("Display colors"));
    assert!(std::ptr::eq(button, caption.as_str()));
    assert!(display_color_labels("disp-color-reset", &caption).is_none());
    let mut stored = DisplayColorPersist::default();
    stored.color_settings.set_temperature_k(4200);
    stored.night_mode.enabled = true;
    let encoded = serde_json::to_vec(&stored).unwrap();
    let restored: DisplayColorPersist = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(restored, stored);
}

// Runtime display state is owned by the same module as its persisted preferences.
impl SettingsState {
    fn independent_display_hdr_protection(&self) -> bool {
        let env_hdr_on = |key: &str| {
            std::env::var(key).ok().is_some_and(|v| {
                let s = v.trim();
                !s.is_empty()
                    && s != "0"
                    && !s.eq_ignore_ascii_case("false")
                    && !s.eq_ignore_ascii_case("off")
            })
        };
        let env_hdr = env_hdr_on("ENABLE_HDR_WSI")
            || env_hdr_on("DXVK_HDR")
            || env_hdr_on("PROTON_ENABLE_HDR");
        let dock_hdr = self.dock_machine.as_ref().is_some_and(|d| {
            matches!(d.active_plan().mode_state, dock_profile::DockMode::Docked { .. })
                && d.active_plan().auto_hdr_preserved
        });
        self.color_engine.hdr_guard.is_hdr_protected()
            || env_hdr
            || dock_hdr
    }

    pub(super) fn display_hdr_protected(&self) -> bool {
        hdr_feedback_protected(scoped_output_feedback(), self.independent_display_hdr_protection(),
            color_pass::live_output_hdr_active())
    }

     fn committed_display_snapshot(&self) -> DisplayColorPersist {
        // Persist against the actual confirmed fields, never a display-only
        // projection of an older built-in preset.
        let receipt = self.color_edit_witness();
        DisplayColorPersist {
            color_settings: receipt.settings,
            night_mode: receipt.night_mode,
        }
    }

    pub(in crate::bigpicture) fn color_settings(&self) -> color_pass::DisplayColorSettings {
        self.color_edit_witness().settings.for_controls()
    }

    pub(in crate::bigpicture) fn color_edit_witness(&self) -> ColorEditWitness {
        current_color_receipt().unwrap_or(ColorEditWitness {
            settings: self.color_engine.settings.sanitized(),
            night_mode: self.night_mode,
            profile: client::store::preview_root(),
            revision: 0,
        })
    }

    pub(in crate::bigpicture) fn qam_color_preference(&mut self, ctx: &egui::Context)
        -> (Option<ColorEditWitness>, Option<&'static str>)
    {
        ensure_display_color_loaded(self, ctx);
        refresh_display_feedback(ctx);
        let feedback = scoped_output_feedback();
        let notice = current_color_guard_notice(feedback, self.independent_display_hdr_protection(),
            color_pass::live_output_hdr_active());
        let observed = current_color_receipt();
        (observed, notice.or_else(|| observed.is_none().then(|| t!("Readback unavailable"))))
    }

    pub(in crate::bigpicture) fn edit_confirmed_color(
        &mut self, ctx: &egui::Context, actions: &mut Vec<Action>, painted: ColorEditWitness,
        edit: impl FnOnce(&mut color_pass::DisplayColorSettings),
    ) -> bool {
        self.edit_confirmed_color_if(ctx, actions, painted, || true, edit)
    }

    pub(in crate::bigpicture) fn edit_confirmed_color_if(
        &mut self, ctx: &egui::Context, actions: &mut Vec<Action>, painted: ColorEditWitness,
        current: impl Fn() -> bool, edit: impl FnOnce(&mut color_pass::DisplayColorSettings),
    ) -> bool {
        // HDR and the exact preference CAS remain independent vetoes. The
        // painted output must also survive the refresh and the actual write.
        refresh_display_feedback(ctx);
        if !current() { return false; }
        let result = commit_confirmed_color(self, ctx, painted, edit,
            |expected, desired| persist_display_color_parts_if(expected, desired, &current));
        refresh_conflicted_display_receipt(self, ctx, painted, &result);
        super::report_display_color_save(result, actions)
    }

    pub(in crate::bigpicture) fn night_mode_config(&self) -> display_ergonomics::NightModeConfig {
        current_color_receipt().map_or(self.night_mode, |receipt| receipt.night_mode)
    }

    pub(in crate::bigpicture) fn qam_display_readback_known(&mut self, ctx: &egui::Context) -> bool {
        ensure_display_color_loaded(self, ctx);
        !color_read_unavailable()
    }

    pub(in crate::bigpicture) fn qam_night_mode_preference(&mut self, ctx: &egui::Context)
        -> display_ergonomics::NightModeConfig
    {
        ensure_display_color_loaded(self, ctx);
        refresh_display_feedback(ctx);
        self.night_mode_config()
    }

    pub(in crate::bigpicture) fn edit_night_control(
        &mut self, ctx: &egui::Context, actions: &mut Vec<Action>,
        displayed: display_ergonomics::NightModeConfig, revision: u64, supported: bool, wake: u64, control: NightControl,
    ) -> bool {
        self.edit_night_control_if(ctx, actions, displayed, revision, supported, wake, control, || true)
    }

    pub(in crate::bigpicture) fn edit_night_control_if(
        &mut self, ctx: &egui::Context, actions: &mut Vec<Action>,
        displayed: display_ergonomics::NightModeConfig, revision: u64, supported: bool, wake: u64, control: NightControl,
        current: impl Fn() -> bool,
    ) -> bool {
        if !supported {
            actions.push(Action::Toast(format!("{} · {}", t!("Night mode"), t!("Unavailable"))));
            return false;
        }
        ensure_display_color_loaded(self, ctx);
        refresh_display_feedback(ctx);
        if !current() { return false; }
        if let Some(reason) = self.night_mode_protection(scoped_output_feedback()).reason() {
            actions.push(Action::Toast(reason.into()));
            return false;
        }
        let painted = self.color_edit_witness();
        if current_wake_epoch() != wake || !painted.matches_night(displayed, revision) {
            actions.push(Action::Toast(t!("Could not save display settings.").into()));
            return false;
        }
        let expected = self.committed_display_snapshot();
        let mut draft = expected.night_mode;
        match draft.apply_control(control) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(_) => {
                actions.push(Action::Toast(format!("{} · {}", t!("Night mode"), t!("Unknown"))));
                return false;
            }
        }
        if current_wake_epoch() != wake {
            return false;
        }
        let result = commit_confirmed_display(self, ctx, painted, |_, night| *night = draft,
            |expected, desired| persist_display_color_parts_if(expected, desired, &current));
        refresh_conflicted_display_receipt(self, ctx, painted, &result);
        super::report_display_color_save(result, actions)
    }

    pub(in crate::bigpicture) fn qam_night_wall_time(&self, ctx: &egui::Context,
        cfg: display_ergonomics::NightModeConfig, wake: u64,
    ) -> Option<NightWallTime> {
        (cfg.requires_wall_clock() && current_wake_epoch() == wake).then(|| night_wall_time(ctx, wake))
            .flatten().filter(|_| current_wake_epoch() == wake)
    }

    fn night_mode_protection(&self, feedback: RuntimeOutputFeedback) -> NightOutputProtection {
        night_output_protection(feedback, self.independent_display_hdr_protection(),
            color_pass::live_output_hdr_active(), self.color_engine.hdr_guard.auto_hdr_active)
    }

    // Return the edit-block short reason and the independent runtime note from
    // one current feedback sample. The renderer needs no active color plan
    // preparation, and the edit API rechecks the original guard on dispatch.
    pub(in crate::bigpicture) fn qam_night_mode_feedback(&self,
        cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
        supported: bool, viewport_tint: bool, wake: u64,
    ) -> (Option<&'static str>, Option<String>) {
        let feedback = scoped_output_feedback_for_wake(wake);
        let protection = self.night_mode_protection(feedback).at_wake(wake, current_wake_epoch());
        // Take both halves from ONE confirmed profile/revision. A receipt-less
        // local SettingsState or a stale caller's draft is not a daytime basis.
        confirmed_qam_night_feedback(self.color_edit_witness(), cfg, time, supported, feedback, protection,
            color_pass::live_compositor_supports_ctm(), color_pass::live_direct_scanout_active(), viewport_tint)
    }

    pub(in crate::bigpicture) fn qam_night_mode_notice(&self,
        cfg: display_ergonomics::NightModeConfig, time: Option<NightWallTime>,
        supported: bool, viewport_tint: bool, wake: u64,
    ) -> Option<String> {
        self.qam_night_mode_feedback(cfg, time, supported, viewport_tint, wake).1
    }

    /// Lazily loads `accessibility.json` once without mutating `aurora_decky_live_*`
    /// temp keys (which are published by a single SSoT writer in `BigPicture::frame()`).
    pub(in crate::bigpicture) fn ensure_accessibility_loaded(&mut self) -> &accessibility::AccessibilityConfig {
        if !self.accessibility_loaded {
            self.accessibility_loaded = true;
            self.accessibility_cfg = load_accessibility_from_disk();
        }
        &self.accessibility_cfg
    }

    /// Interface and QAM use the same cached read and confirmed preference snapshot.
    /// The write helper revalidates the cache before any storage mutation.
    pub(in crate::bigpicture) fn cached_view_scale_preference(
        &self, legacy_manual: f32,
    ) -> Option<display_ergonomics::ViewScalePreference> {
        display_ergonomics::view_scale_preference(&self.accessibility_cfg, legacy_manual)
    }

    /// Layout consumers should use the persisted V mode on cold open.
    /// Auto deliberately returns a neutral input to the real DPI algorithm.
    pub(in crate::bigpicture) fn loaded_view_scale_multiplier(&mut self, legacy_manual: f32) -> f32 {
        let saved = self.ensure_accessibility_loaded();
        display_ergonomics::view_scale_preference(saved, legacy_manual)
            .map_or(legacy_manual, ViewScalePreference::effective_multiplier)
    }

    pub(in crate::bigpicture) fn publish_view_scale_config(
        &mut self, observed: accessibility::AccessibilityConfig,
    ) {
        self.accessibility_loaded = true;
        self.accessibility_cfg = observed;
    }

    #[cfg(test)]
    pub(in crate::bigpicture) fn set_accessibility_for_test(&mut self, cfg: accessibility::AccessibilityConfig) {
        self.accessibility_loaded = true;
        self.accessibility_cfg = cfg;
    }

    /// Use verified Night Mode preferences, not raw `egui::Context` temp storage
    /// Night Mode values, when evaluating the 2-Tier SDR color pipeline plan.
    ///
    /// Strictly bypasses whenever native HDR or Auto-HDR is active (`BypassedForHdr`).
    pub(in crate::bigpicture) fn active_color_pass_plan(
        &mut self,
        ctx: &egui::Context,
        _clock_hm: &str,
    ) -> color_pass::ColorPassPlan {
        self.confirmed_color_pass_plan(ctx, true)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(in crate::bigpicture) fn native_drawer_color_pass_plan(
        &mut self,
        main: &egui::Context,
        drawer: &egui::Context,
    ) -> color_pass::ColorPassPlan {
        // This painter owns only the bounded Tier 2 tint. Wake ROOT for the
        // confirmed schedule without preparing an advanced root pass here.
        let plan = self.confirmed_color_pass_plan(main, false);
        // Keep the drawer's existing text-scale projection independent of tint.
        super::super::steam_ui::settings_paint::publish_native_text_scale(drawer, self.accessibility_cfg.ui_text_scale_pct);
        plan
    }

    fn confirmed_color_pass_plan(
        &mut self,
        ctx: &egui::Context,
        prepare_advanced: bool,
    ) -> color_pass::ColorPassPlan {
        ensure_display_color_loaded(self, ctx);
        refresh_display_feedback(ctx);
        let pct = self.ensure_accessibility_loaded().ui_text_scale_pct;
        if prepare_advanced {
            super::super::steam_ui::settings_paint::publish_native_text_scale(ctx, pct);
        }
        // No viewport-local draft or stale runtime guard may replace the
        // confirmed global preference.
        let wake_epoch = current_wake_epoch();
        let feedback = scoped_output_feedback_for_wake(wake_epoch);
        let hdr_or_auto_hdr_active = hdr_feedback_protected(feedback, self.independent_display_hdr_protection(),
            color_pass::live_output_hdr_active());
        let cfg = self.night_mode_config();
        let time = cfg.requires_wall_clock().then(|| night_wall_time(ctx, wake_epoch)).flatten();
        self.last_wake_epoch = wake_epoch;
        let ConfirmedNightInputs { basic, curve, strength } = confirmed_night_inputs(&self.color_engine,
            cfg, time, &self.accessibility_cfg);
        let plan = color_pass::evaluate_color_pipeline_for_scanout(
            &basic,
            hdr_or_auto_hdr_active || current_wake_epoch() != wake_epoch,
            color_pass::live_compositor_supports_ctm(),
            direct_scanout_protected(feedback, color_pass::live_direct_scanout_active()),
        );
        if prepare_advanced {
            color_pass::with_advanced_night(ctx, plan, cfg.advanced, strength, &curve)
        } else {
            plan
        }
    }
}


#[cfg(test)]
mod w36_night_clock_tests {
    use super::{ChoiceChange, DisplayColorPersist, COLOR_PREFERENCE_RECEIPT, QamNightRuntime,
        SettingsState, commit_display_color_from_snapshot, display_inputs_admitted,
        night_mode_strength_at, qam_night_runtime, settings_brightness_intent, test_night_sample};
    use crate::bigpicture::system::{display_ergonomics, parse_hm_to_minute_of_day};

    #[test]
    fn brightness_pick_needs_unchanged_observation_and_committable_physical_focus() {
        assert!(display_inputs_admitted(false, false, false, true));
        assert!(!display_inputs_admitted(false, false, false, false));
        assert!(!display_inputs_admitted(false, false, true, true));
        assert!(!display_inputs_admitted(false, true, false, true));
        assert!(!display_inputs_admitted(true, false, false, true));
        assert!(settings_brightness_intent(40, Some(40), ChoiceChange::Pick(5)).is_some());
        assert_eq!(settings_brightness_intent(40, Some(65), ChoiceChange::Pick(5)), None);
        assert_eq!(settings_brightness_intent(40, None, ChoiceChange::Pick(5)), None);
    }

    #[test]
    fn captured_settings_edit_merges_untouched_fields_and_rejects_late_readback() {
        use std::cell::Cell;
        COLOR_PREFERENCE_RECEIPT.set(None);
        let mut settings = SettingsState::default();
        let ctx = egui::Context::default();
        let painted = settings.committed_display_snapshot();
        let mut newer = painted;
        newer.night_mode.color_temp_kelvin = 3600;
        let disk = Cell::new(newer);
        let persist = |from: &DisplayColorPersist, to: &DisplayColorPersist| {
            let existing = disk.get();
            let mut raw = serde_json::to_value(existing).unwrap();
            let committed = display_ergonomics::merge_preference_fields(from, to, &existing, &mut raw)?;
            disk.set(committed);
            Ok(committed)
        };
        assert!(commit_display_color_from_snapshot(&mut settings, &ctx, painted,
            |_, night| night.enabled = true, persist).unwrap());
        assert!(disk.get().night_mode.enabled);
        assert_eq!(settings.night_mode_config().color_temp_kelvin, 3600);
        let confirmed = settings.committed_display_snapshot();
        let err = commit_display_color_from_snapshot(&mut settings, &ctx, painted,
            |_, night| night.color_temp_kelvin = 5000, persist).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(settings.committed_display_snapshot(), confirmed);
        let err = commit_display_color_from_snapshot(&mut settings, &ctx, confirmed,
            |_, night| night.use_schedule = false, |_, _| Ok(confirmed)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(settings.committed_display_snapshot(), confirmed);
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn skipped_ticks_and_forward_backward_clock_changes_use_current_local_time() {
        let cfg = display_ergonomics::NightModeConfig {
            enabled: true,
            schedule: display_ergonomics::NightModeSchedule::from_hm(22, 0, 6, 0),
            color_temp_kelvin: 3200,
            ..Default::default()
        };
        for (hm, active) in [
            ("21:59", false), ("22:00", true), ("23:59", true), ("00:00", true),
            ("05:59", true), ("06:00", false), ("23:05", true), ("19:05", false),
        ] {
            let minute = parse_hm_to_minute_of_day(hm).and_then(test_night_sample);
            assert_eq!(night_mode_strength_at(cfg, minute).is_some(), active, "{hm}");
        }
        for minute in [parse_hm_to_minute_of_day("--:--").and_then(test_night_sample), test_night_sample(24 * 60)] {
            assert_eq!(night_mode_strength_at(cfg, minute), None);
            assert_eq!(qam_night_runtime(cfg, minute, true, false, false, false, true),
                QamNightRuntime::AwaitingClock);
        }
        assert_eq!(qam_night_runtime(cfg, test_night_sample(0), true, true, false, false, true),
            QamNightRuntime::Hdr);
        let neutral = display_ergonomics::NightModeConfig { color_temp_kelvin: 6500, ..cfg };
        assert_eq!(qam_night_runtime(neutral, test_night_sample(0), true, false, false, false, true),
            QamNightRuntime::Neutral);
    }
}

#[cfg(test)]
mod wave32_sdr_tests {
    use super::commit_sdr_edit;
    #[test]
    fn failed_save_never_publishes_candidate() {
        let mut published = 6500;
        assert!(commit_sdr_edit(false, published, |k| *k=4200, |_| Err(std::io::ErrorKind::PermissionDenied.into()), |k| published=k).is_err());
        assert_eq!(published, 6500);
        assert!(commit_sdr_edit(false, published, |k| *k=4200, |_| Ok(()), |k| published=k).unwrap());
        assert_eq!(published, 4200);
    }
    #[test]
    fn hdr_bypass_does_not_edit_persist_or_publish_sdr_override() {
        assert!(!commit_sdr_edit(true, 6500, |_| panic!("edit"), |_| panic!("save"), |_| panic!("publish")).unwrap());
    }
}


#[cfg(test)]
mod w27_night_mode_tests {
    use super::*;
    use QamNightRuntime::*;

    #[test]
    fn w53_failed_shared_color_read_cannot_publish_or_edit_and_recovers_on_both_surfaces() {
        COLOR_PREFERENCE_RECEIPT.set(None);
        COLOR_READ_RETRY_AT.set(None);
        let now = Instant::now();
        let (left_ctx, right_ctx) = (egui::Context::default(), egui::Context::default());
        let (mut left, mut right) = (SettingsState::default(), SettingsState::default());
        let key = Id::unique("aurora_night_mode_config");
        let mut restored = DisplayColorPersist::default();
        restored.color_settings.set_temperature_k(4500);
        restored.night_mode.enabled = true;
        restored.night_mode.color_temp_kelvin = 3400;
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().join(DISPLAY_COLOR_FILENAME);
        assert_eq!(read_display_color_from_path(&path).unwrap(), DisplayColorPersist::default());
        let mut first = SettingsState::default();
        ensure_display_color_loaded_at(&mut first, &left_ctx, now, || read_display_color_from_path(&path));
        assert_eq!(current_color_receipt().map(|receipt| receipt.settings), Some(DisplayColorPersist::default().color_settings),
            "missing file is a confirmed first-run QAM default, unlike an unreadable file");
        COLOR_PREFERENCE_RECEIPT.set(None);
        let first_key = Id::unique("aurora_night_mode_config");
        left_ctx.data_mut(|data| data.remove::<display_ergonomics::NightModeConfig>(first_key));
        std::fs::write(&path, b"{").unwrap();
        ensure_display_color_loaded_at(&mut left, &left_ctx, now, || read_display_color_from_path(&path));
        let stale = left.color_edit_witness();
        assert!(color_read_unavailable());
        assert!(current_color_receipt().is_none(), "QAM presentation cannot use the neutral engine fallback");
        assert!(left_ctx.data(|d| d.get_temp::<display_ergonomics::NightModeConfig>(key)).is_none());
        ensure_display_color_loaded_at(&mut right, &right_ctx, now, || panic!("the other surface must not re-read in the same frame"));
        assert!(!commit_confirmed_display(&mut right, &right_ctx, stale, |_, _| panic!("failed read admitted edit"),
            |_, _| panic!("failed read wrote")).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"{", "never replace the failed file with defaults");
        std::fs::write(&path, serde_json::to_vec(&restored).unwrap()).unwrap();
        ensure_display_color_loaded_at(&mut right, &right_ctx, now + COLOR_READ_RETRY, || read_display_color_from_path(&path));
        ensure_display_color_loaded_at(&mut left, &left_ctx, now + COLOR_READ_RETRY, || panic!("use the recovered receipt"));
        assert!(!color_read_unavailable());
        assert_eq!(left.color_edit_witness(), right.color_edit_witness());
        assert_eq!(left.color_edit_witness().settings, restored.color_settings);
        assert_eq!(current_color_receipt().map(|receipt| receipt.settings), Some(restored.color_settings),
            "QAM presentation resumes with the recovered shared receipt");
        assert_eq!(left.night_mode_config(), restored.night_mode);
        assert_eq!(left_ctx.data(|d| d.get_temp::<display_ergonomics::NightModeConfig>(key)), Some(restored.night_mode));
        assert!(commit_confirmed_display(&mut left, &left_ctx, stale, |_, _| panic!("stale paint after recovery"),
            |_, _| panic!("old gesture wrote after recovery")).is_err());
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn night_target_kelvin_does_not_drift_with_daytime_white_point() {
        use color_pass::{ColorPassPlan, DisplayColorParams, evaluate_color_pipeline_for_scanout as evaluate};
        COLOR_PREFERENCE_RECEIPT.set(None);
        let ctx = egui::Context::default();
        let mut state = SettingsState::default();
        for (day, target, expected) in [(8000,4000,4000),(5000,4000,4000),(3500,4000,3500),(8000,6500,8000)] {
            let mut disk = DisplayColorPersist::default();
            disk.color_settings.set_temperature_k(day);
            disk.night_mode.enabled = true;
            disk.night_mode.use_schedule = true;
            disk.night_mode.schedule = display_ergonomics::NightModeSchedule::from_hm(22,30,6,45);
            disk.night_mode.color_temp_kelvin = target;
            publish_display_readback(&mut state, &ctx, disk);
            let cfg = state.night_mode_config();
            for (minute, white) in [(1439,expected), (405,day), (1350,expected)] {
                let input = confirmed_night_inputs(&state.color_engine, cfg, test_night_sample(minute), &state.accessibility_cfg);
                assert_eq!(input.curve.temperature_k, day, "custom curves retain their daytime base");
                assert_eq!(input.basic.temperature_k, white);
                let reference = DisplayColorParams { temperature_k: white, ..DisplayColorParams::default() };
                assert_eq!(color_pass::compute_ctm_3x3(&input.basic), color_pass::compute_ctm_3x3(&reference));
                assert_eq!(evaluate(&input.basic,false,true,false),evaluate(&reference,false,true,false));
                assert_eq!(evaluate(&input.basic,false,false,false),evaluate(&reference,false,false,false), "Tier2 is an approximation");
                let unknown = RuntimeOutputFeedback { managed: true, mapping: color_pass::OutputColorMapping::Unconfirmed, ..Default::default() };
                assert_eq!(evaluate(&input.basic,hdr_feedback_protected(unknown,false,false),true,false),ColorPassPlan::BypassedForHdr);
                assert_eq!(evaluate(&input.basic,false,false,true),ColorPassPlan::BypassedForDirectScanout);
            }
        }
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w53_qam_basic_night_compares_the_current_confirmed_daytime_receipt() {
        COLOR_PREFERENCE_RECEIPT.set(None);
        COLOR_READ_RETRY_AT.set(None);
        let ctx = egui::Context::default();
        let mut state = SettingsState::default();
        let time = test_night_sample(23 * 60);
        let sample = RuntimeOutputFeedback { managed: true, hdr: Some(false),
            direct_scanout: Some(true), ..Default::default() };
        let label = |painted: ColorEditWitness, cfg, ctm, direct: bool, protection| {
            confirmed_qam_night_feedback(painted, cfg, time, true,
                RuntimeOutputFeedback { direct_scanout: Some(direct), ..sample },
                protection, ctm, false, false)
        };
        let clear = NightOutputProtection::Clear;
        let mut disk = DisplayColorPersist::default();
        disk.night_mode.enabled = true;
        disk.night_mode.use_schedule = true;
        disk.night_mode.schedule = display_ergonomics::NightModeSchedule::from_hm(22,0,6,0);
        disk.night_mode.color_temp_kelvin = 4000;
        disk.night_mode.advanced = None;
        disk.color_settings.set_temperature_k(3500);
        publish_display_readback(&mut state, &ctx, disk);
        let warm = state.color_edit_witness();
        // A cancelled draft is never an observation.
        state.color_engine.settings.set_temperature_k(8000);
        for direct in [false, true] { for ctm in [false, true] {
            assert_eq!(label(warm, disk.night_mode, ctm, direct, clear), (None, None));
        }}
        disk.color_settings.set_temperature_k(8000);
        publish_display_readback(&mut state, &ctx, disk);
        let cool = state.color_edit_witness();
        assert_ne!(warm.revision(), cool.revision());
        assert_eq!(label(warm, disk.night_mode, true, true, clear).0, Some(t!("Readback unavailable")));
        assert_eq!(label(cool, disk.night_mode, true, true, clear).1,
            Some(t!("Night Mode has no confirmed effect on this screen.").into()));
        assert_eq!(label(cool, disk.night_mode, false, true, clear).1.unwrap(),
            format!("{} · {} · {}", t!("Night mode"), t!("Paused"), t!("Hardware direct scanout")));
        let mut uncommitted = disk.night_mode;
        uncommitted.color_temp_kelvin = 3200;
        assert_eq!(label(cool, uncommitted, false, false, clear).0, Some(t!("Readback unavailable")));
        let stale_wake = clear.at_wake(2, 3);
        assert_eq!(label(cool, disk.night_mode, true, false, stale_wake).0, stale_wake.reason());
        let other = ColorEditWitness { profile: Some(std::path::Path::new("other-synthetic-profile")), ..cool };
        assert_eq!(label(other, disk.night_mode, false, false, clear).0, Some(t!("Readback unavailable")));
        COLOR_READ_RETRY_AT.set(Some((client::store::preview_root(), Instant::now() + COLOR_READ_RETRY)));
        assert_eq!(label(cool, disk.night_mode, false, true, clear).0, Some(t!("Readback unavailable")));
        publish_display_readback(&mut state, &ctx, disk);
        let recovered = state.color_edit_witness();
        assert_ne!(cool.revision(), recovered.revision());
        assert!(label(recovered, disk.night_mode, false, true, clear).0.is_none());
        // Advanced curves are not the basic white-point delta; do not infer a
        // neutral or applied advanced pass just because the daytime base is warm.
        let advanced = display_ergonomics::NightModeConfig { advanced: Some(NightTint::default()), ..disk.night_mode };
        assert_eq!(qam_night_runtime_from(3500, advanced, time, true, false, false, true, false), DirectScanout);
        COLOR_PREFERENCE_RECEIPT.set(None);
        COLOR_READ_RETRY_AT.set(None);
    }

    #[test]
    fn night_window_exact_minutes_commit_and_cancel() {
        use display_ergonomics::NightModeSchedule;
        COLOR_PREFERENCE_RECEIPT.set(None);
        let ctx = egui::Context::default();
        let mut state = SettingsState::default();
        let mut disk = DisplayColorPersist::default();
        disk.night_mode.enabled = true; disk.night_mode.use_schedule = true;
        disk.night_mode.schedule = NightModeSchedule::from_hm(21,0,6,0);
        publish_display_readback(&mut state, &ctx, disk);
        let mut writes = 0;
        for (start,h,m) in [(true,22,30),(false,6,45)] {
            let old = state.color_edit_witness();
            let change = ChoiceChange::Pick(night_minute_key(h,m).unwrap());
            let select = |visit, wake, enabled, c| night_window_candidate(old,old,visit,wake,enabled,start,c);
            assert!(select((7,7),(1,1),true,ChoiceChange::Pick(usize::from(h))).is_none(), "opening an hour cannot save");
            assert!(select((7,8),(1,1),true,change).is_none());
            assert!(select((7,7),(1,2),true,change).is_none());
            assert!(select((7,7),(1,1),false,change).is_none());
            let next = select((7,7),(1,1),true,change).unwrap();
            assert!(commit_confirmed_display(&mut state,&ctx,old,|_,n| n.schedule = next,|from,to| {
                assert_eq!(*from,disk); writes += 1; disk = *to; Ok(disk)
            }).unwrap());
            assert!(night_window_candidate(old,state.color_edit_witness(),(7,7),(1,1),true,start,change).is_none());
        }
        assert_eq!(writes,2);
        let reopened: DisplayColorPersist = serde_json::from_slice(&serde_json::to_vec(&disk).unwrap()).unwrap();
        let window = reopened.night_mode.schedule;
        assert_eq!((window.start_minute(),window.end_minute()),(1350,405));
        assert_eq!(window.format_window(), "22:30 - 06:45");
        for (m,active) in [(1349,false),(1350,true),(404,true),(405,false)] { assert_eq!(window.is_active_at(m),active); }
        let equal = window.with_exact_endpoint(false,1350).unwrap();
        assert!(!(0..1440).any(|m| equal.is_active_at(m)));
        let mut cfg = reopened.night_mode; cfg.schedule = equal;
        assert!(night_window_note(true,cfg).is_some());
        assert!(night_window_note(true,reopened.night_mode).is_none());
        assert!(night_window_note(false,reopened.night_mode).is_some());
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w52_night_kelvin_confirmed_profile_roundtrip_rejects_old_paint_and_exact_noop() {
        COLOR_PREFERENCE_RECEIPT.set(None);
        let ctx = egui::Context::default();
        let mut settings = SettingsState::default();
        let mut companion = SettingsState::default();
        let mut actual = settings.committed_display_snapshot();
        actual.night_mode.color_temp_kelvin = 6400;
        actual.night_mode.advanced = Some(NightTint::default());
        publish_display_readback(&mut settings, &ctx, actual);
        let old = settings.color_edit_witness();
        let mut writes = 0;
        let target = night_warmth_target(old.night_mode.clamped_kelvin(), ChoiceChange::Pick(0)).unwrap();
        assert!(commit_confirmed_display(&mut settings, &ctx, old, |_, night| night.color_temp_kelvin = target,
            |from, to| {
                writes += 1;
                assert_eq!(from.night_mode.color_temp_kelvin, 6400);
                assert_eq!(to.night_mode, display_ergonomics::NightModeConfig { color_temp_kelvin: 6500, ..from.night_mode });
                assert_eq!(to.color_settings, from.color_settings);
                Ok(*to)
            }).unwrap());
        assert_eq!(writes, 1);
        let fresh = companion.color_edit_witness();
        assert_eq!(fresh.night_mode.color_temp_kelvin, 6500);
        let neutral = confirmed_night_inputs(&companion.color_engine, fresh.night_mode, test_night_sample(0),
            &companion.accessibility_cfg);
        assert_eq!(neutral.basic.temperature_k, companion.color_engine.settings.sanitized().temperature_k);
        assert_eq!(night_warmth_target(fresh.night_mode.clamped_kelvin(), ChoiceChange::Pick(0)), None);
        assert!(commit_confirmed_display(&mut companion, &ctx, old,
            |_, night| night.color_temp_kelvin = 2800, |_, _| panic!("old paint may not write")).is_err());
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w27_night_mode_rejected_save_cannot_publish_or_drive_the_next_frame() {
        let ctx = egui::Context::default();
        let launcher_ctx = egui::Context::default();
        let mut qam = SettingsState::default();
        let mut launcher = SettingsState::default();
        qam.color_loaded = true;
        launcher.color_loaded = true;
        let old = qam.night_mode;
        assert!(!old.enabled);
        let key = Id::unique("aurora_night_mode_config");
        ctx.data_mut(|d| d.insert_temp(key, old));
        for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::WouldBlock] {
            let saved = commit_display_color_readback(&mut qam, &ctx, |_, cfg| cfg.enabled = true,
                |expected, desired| {
                    assert_eq!(expected.night_mode, old);
                    assert!(desired.night_mode.enabled);
                    Err(kind.into())
                });
            assert_eq!(saved.unwrap_err().kind(), kind);
            assert_eq!(qam.night_mode_config(), old);
            assert_eq!(ctx.data(|d| d.get_temp(key)), Some(old));
            ensure_display_color_loaded(&mut launcher, &launcher_ctx);
            assert_eq!(night_mode_strength_at(launcher.night_mode_config(), test_night_sample(0)), None);
        }

        // Untrusted viewport drafts can be observed by UI tests but are not
        // persisted input for the runtime. A verified receipt is different.
        let mut draft = old;
        draft.enabled = true;
        launcher_ctx.data_mut(|d| d.insert_temp(key, draft));
        ensure_display_color_loaded(&mut launcher, &launcher_ctx);
        assert_eq!(launcher.night_mode_config(), old);

        let confirmed = commit_display_color_readback(&mut qam, &ctx, |_, cfg| cfg.enabled = true,
            |expected, desired| {
                assert_eq!(desired.color_settings, expected.color_settings);
                assert_eq!(desired.night_mode.schedule, expected.night_mode.schedule);
                assert_eq!(desired.night_mode.use_schedule, expected.night_mode.use_schedule);
                let mut on_disk = *desired;
                // A readback may contain an unrelated newer field. Publish
                // that observed value, not the painted/requested candidate.
                on_disk.night_mode.color_temp_kelvin = 4550;
                Ok(on_disk)
            }).unwrap();
        assert!(confirmed);
        assert_eq!(qam.night_mode_config().clamped_kelvin(), 4550);
        assert_eq!(ctx.data(|d| d.get_temp(key)), Some(qam.night_mode_config()));
        ensure_display_color_loaded(&mut launcher, &launcher_ctx);
        assert_eq!(launcher.night_mode, qam.night_mode_config());
    }

    #[test]
    fn w27_night_mode_requires_support_and_keeps_hdr_edits_read_only() {
        let ctx = egui::Context::default();
        let mut s = SettingsState::default();
        s.color_loaded = true;
        let mut actions = Vec::new();
        let old = s.night_mode;
        let revision = s.color_edit_witness().revision();
        let wake = current_wake_epoch();
        assert!(!s.edit_night_control(&ctx, &mut actions, old, revision, false, wake, NightControl::Schedule));
        assert_eq!(actions.len(), 1);
        s.color_engine.hdr_guard = color_pass::HdrColorGuard::AUTO_HDR_ACTIVE;
        assert!(!s.edit_night_control(&ctx, &mut actions, old, revision, true, wake, NightControl::Schedule));
        assert_eq!(actions.len(), 2);
        assert!(!commit_display_color_readback(&mut s, &ctx, |_, _| panic!("HDR edit"),
            |_, _| panic!("HDR disk mutation")).unwrap());
        assert_eq!(s.night_mode_config(), old);
    }

    #[test]
    fn manual_lease_does_not_render_until_a_real_write_readback_confirms_it() {
        COLOR_PREFERENCE_RECEIPT.set(None);
        let ctx = egui::Context::default();
        let mut s = SettingsState::default();
        s.color_loaded = true;
        let old = s.night_mode_config();
        let start = NightWallTime::from_parts(23 * 3600, 23 * 60).unwrap();
        let midnight = NightWallTime::from_parts(24 * 3600, 0).unwrap();
        let dawn = NightWallTime::from_parts(30 * 3600, 6 * 60).unwrap();
        let mut draft = old;
        draft.color_temp_kelvin = 3200;
        assert!(draft.set_manual_until_morning_at(true, Some((start, 30 * 3600))).unwrap());
        let result = commit_display_color_readback(&mut s, &ctx, |_, night| *night = draft,
            |expected, _| Ok(*expected));
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
        assert_eq!(s.night_mode_config(), old);
        assert_eq!(night_mode_strength_at(s.night_mode_config(), Some(midnight)), None);
        assert!(commit_display_color_readback(&mut s, &ctx, |_, night| *night = draft,
            |_, desired| Ok(*desired)).unwrap());
        let confirmed = s.night_mode_config();
        assert!(!confirmed.schedule_enabled());
        assert_eq!(qam_night_runtime(confirmed, None, true, false, false, false, true), AwaitingClock);
        assert_eq!(qam_night_runtime(confirmed, Some(midnight), true, true, false, false, true), Hdr);
        assert_eq!(qam_night_runtime(confirmed, Some(midnight), true, false, false, false, true), ViewportTint);
        assert_eq!(qam_night_runtime(confirmed, Some(dawn), true, false, false, false, true), Off);
        let rolled_back = NightWallTime::from_parts(30 * 3600 - 600, 350).unwrap();
        // Real Settings preview and QAM runtime share the same expiry proof,
        // including a stale pre-wake copy of the last confirmed preference.
        assert_eq!(night_mode_strength_at(s.night_mode_config(), Some(rolled_back)), None);
        assert_eq!(confirmed.manual_active_at(Some(rolled_back)), Some(false));
        assert_eq!(qam_night_runtime(confirmed, Some(rolled_back), true, false, false, false, true), Off);
        assert_eq!(qam_night_runtime(confirmed, None, true, false, false, false, true), Off);
        // A genuinely new explicit activation still needs the same actual
        // preference write/readback; the retired configuration remains off.
        let mut next = confirmed;
        assert!(next.set_manual_until_morning_at(true, Some((start, 30 * 3600))).unwrap());
        assert_eq!(night_mode_strength_at(s.night_mode_config(), Some(rolled_back)), None);
        assert!(commit_display_color_readback(&mut s, &ctx, |_, night| *night = next,
            |_, desired| Ok(*desired)).unwrap());
        assert!(night_mode_strength_at(s.night_mode_config(), Some(rolled_back)).is_some());
        assert_eq!(qam_night_runtime(confirmed, Some(rolled_back), true, false, false, false, true), Off);
        COLOR_PREFERENCE_RECEIPT.set(None);
    }

    #[test]
    fn w27_night_mode_uses_real_hdr_schedule_and_scanout_bypass_precedence() {
        let mut cfg = display_ergonomics::NightModeConfig {
            enabled: true, use_schedule: true,
            schedule: display_ergonomics::NightModeSchedule::new(22 * 60, 6 * 60),
            color_temp_kelvin: 3400,
            advanced: None,
        };
        let at_midnight = test_night_sample(0);
        for (minute, supported, hdr, ctm, direct, viewport, want) in [
            (at_midnight, false, false, false, false, false, Unavailable),
            (test_night_sample(6 * 60), true, true, false, true, false, Hdr),
            (None, true, false, false, false, true, AwaitingClock),
            (test_night_sample(6 * 60), true, false, false, true, true, OutsideSchedule),
            (at_midnight, true, false, false, true, true, DirectScanout),
            (at_midnight, true, false, true, true, true, NotProjected),
            (at_midnight, true, false, false, false, false, NotProjected),
            (at_midnight, true, false, false, false, true, ViewportTint),
        ] {
            assert_eq!(qam_night_runtime(cfg, minute, supported, hdr, ctm, direct, viewport), want);
        }
        cfg.use_schedule = false;
        assert_eq!(qam_night_runtime(cfg, None, true, false, false, false, true), ViewportTint);
        cfg.color_temp_kelvin = 6500;
        assert_eq!(qam_night_runtime(cfg, None, true, false, false, true, true), Neutral);
        cfg.enabled = false;
        assert_eq!(qam_night_runtime(cfg, None, true, false, false, false, true), Off);
    }
}
