//! Sleep policy, activity keep-awake and charging settings.
use super::*;

const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";
const CHARGE_LIMIT_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];

pub(crate) fn step_charge_limit_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &CHARGE_LIMIT_STEPS_PCT,
        armada_power::clamp_charge_limit_pct(current),
        delta,
    )
}

const SLEEP_SAVE_ERROR: &str = "aurora_power_sleep_save_error";
#[cfg(target_os = "linux")]
const POWER_SENSOR_KEY: &str = "aurora_power_sensor_readback";
static CHARGE_PREFERENCE_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
#[cfg(target_os = "linux")]
static CHARGE_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(target_os = "linux")]
static CHARGE_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(target_os = "linux")]
static CHARGE_REPLY: std::sync::Mutex<Option<(u64, bool)>> = std::sync::Mutex::new(None);


pub(super) fn power_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    if !bp.settings.charge_limit_loaded {
        bp.settings.charge_limit_loaded = true;
        bp.settings.charge_limit_policy = load_charge_limit_policy_from_disk();
    }
    if !bp.settings.power_sleep_loaded {
        bp.settings.power_sleep_loaded = true;
        bp.settings.power_sleep_policy =
            PowerSleepPolicy::load_from_path(&PowerSleepPolicy::default_path());
    }
    if let Some(rx) = &bp.settings.hw_rx {
        match rx.try_recv() {
            Ok(snap) => {
                bp.settings.hw_probe = Some((Instant::now(), snap));
                bp.settings.hw_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                bp.settings.hw_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }
    if bp.settings.hw_rx.is_none()
        && bp.settings.hw_probe.as_ref().is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(15))
    {
        bp.settings.hw_rx = Some(start_hardware_probe(f, ctx.clone()));
        #[cfg(target_os = "linux")]
        {
            let ctx = ctx.clone();
            f.app._rt.spawn_blocking(move || {
                let measured = hardware_info::power_sensor_readback();
                ctx.data_mut(|d| d.insert_temp(Id::unique(POWER_SENSOR_KEY), measured));
                ctx.request_repaint();
            });
        }
    }
    let locale = hardware_info::DisplayLocale::current();
    let mut out = Vec::new();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    out.push(Row::Info {
        label: t!("Battery").into(),
        value: bp.sys_status.battery_detail(),
    });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    if let Some(pct) = bp.sys_status.battery_percent {
        out.push(Row::Info {
            label: t!("Battery").into(),
            value: format!("{pct}%"),
        });
    }
    // Wave 26 Contract 1 (A1): AC/Battery Auto-Sleep & Idle-Dim policy UI.
    {
        let sp = bp.settings.power_sleep_policy.sanitized();
        out.push(choice(
            "power-ac-sleep",
            t!("Auto-sleep on AC"),
            t!("Automatically sleep after inactivity while plugged in."),
            format_power_sleep_mins(sp.ac_sleep_mins, false),
            sp.ac_sleep_mins == 0,
            sp.ac_sleep_mins >= *POWER_SLEEP_PRESETS_MINS.last().unwrap_or(&60),
            menu_step(POWER_SLEEP_PRESETS_MINS.map(|mins| format_power_sleep_mins(mins, false)),
                POWER_SLEEP_PRESETS_MINS.iter().position(|mins| *mins == sp.ac_sleep_mins), |bp, _, ctx, change| {
                let next = match change {
                    ChoiceChange::Step(delta) => step_power_sleep_preset(bp.settings.power_sleep_policy.ac_sleep_mins, delta),
                    ChoiceChange::Pick(i) => POWER_SLEEP_PRESETS_MINS[i],
                };
                bp.settings.power_sleep_policy.ac_sleep_mins = next;
                bp.settings.power_sleep_policy =
                    bp.settings.power_sleep_policy.sanitized();
                save_power_sleep_policy_and_signal(&bp.settings.power_sleep_policy, ctx);
            }),
        ));
        out.push(choice(
            "power-battery-sleep",
            t!("Auto-sleep on battery"),
            t!("Automatically sleep after inactivity while on battery."),
            format_power_sleep_mins(sp.battery_sleep_mins, false),
            sp.battery_sleep_mins == 0,
            sp.battery_sleep_mins >= *POWER_SLEEP_PRESETS_MINS.last().unwrap_or(&60),
            menu_step(POWER_SLEEP_PRESETS_MINS.map(|mins| format_power_sleep_mins(mins, false)),
                POWER_SLEEP_PRESETS_MINS.iter().position(|mins| *mins == sp.battery_sleep_mins), |bp, _, ctx, change| {
                let next = match change {
                    ChoiceChange::Step(delta) => step_power_sleep_preset(bp.settings.power_sleep_policy.battery_sleep_mins, delta),
                    ChoiceChange::Pick(i) => POWER_SLEEP_PRESETS_MINS[i],
                };
                bp.settings.power_sleep_policy.battery_sleep_mins = next;
                bp.settings.power_sleep_policy =
                    bp.settings.power_sleep_policy.sanitized();
                save_power_sleep_policy_and_signal(&bp.settings.power_sleep_policy, ctx);
            }),
        ));
        out.push(choice(
            "power-ac-dim",
            t!("Dim screen on AC"),
            t!("Dim display brightness after inactivity while plugged in."),
            format_power_sleep_mins(sp.ac_dim_mins, true),
            sp.ac_dim_mins == 0,
            sp.ac_dim_mins >= *POWER_SLEEP_PRESETS_MINS.last().unwrap_or(&60),
            menu_step(POWER_SLEEP_PRESETS_MINS.map(|mins| format_power_sleep_mins(mins, true)),
                POWER_SLEEP_PRESETS_MINS.iter().position(|mins| *mins == sp.ac_dim_mins), |bp, _, ctx, change| {
                let next = match change {
                    ChoiceChange::Step(delta) => step_power_sleep_preset(bp.settings.power_sleep_policy.ac_dim_mins, delta),
                    ChoiceChange::Pick(i) => POWER_SLEEP_PRESETS_MINS[i],
                };
                bp.settings.power_sleep_policy.ac_dim_mins = next;
                bp.settings.power_sleep_policy =
                    bp.settings.power_sleep_policy.sanitized();
                save_power_sleep_policy_and_signal(&bp.settings.power_sleep_policy, ctx);
            }),
        ));
        out.push(choice(
            "power-battery-dim",
            t!("Dim screen on battery"),
            t!("Dim display brightness after inactivity while on battery."),
            format_power_sleep_mins(sp.battery_dim_mins, true),
            sp.battery_dim_mins == 0,
            sp.battery_dim_mins >= *POWER_SLEEP_PRESETS_MINS.last().unwrap_or(&60),
            menu_step(POWER_SLEEP_PRESETS_MINS.map(|mins| format_power_sleep_mins(mins, true)),
                POWER_SLEEP_PRESETS_MINS.iter().position(|mins| *mins == sp.battery_dim_mins), |bp, _, ctx, change| {
                let next = match change {
                    ChoiceChange::Step(delta) => step_power_sleep_preset(bp.settings.power_sleep_policy.battery_dim_mins, delta),
                    ChoiceChange::Pick(i) => POWER_SLEEP_PRESETS_MINS[i],
                };
                bp.settings.power_sleep_policy.battery_dim_mins = next;
                bp.settings.power_sleep_policy =
                    bp.settings.power_sleep_policy.sanitized();
                save_power_sleep_policy_and_signal(&bp.settings.power_sleep_policy, ctx);
            }),
        ));
        out.push(toggle(
            "power-inhibit-activity",
            t!("Keep awake during downloads & games"),
            t!("Prevent automatic sleep while downloads or games are active."),
            sp.inhibit_during_activity,
            act(|bp, _, ctx| {
                bp.settings.power_sleep_policy.inhibit_during_activity =
                    !bp.settings.power_sleep_policy.inhibit_during_activity;
                bp.settings.power_sleep_policy =
                    bp.settings.power_sleep_policy.sanitized();
                save_power_sleep_policy_and_signal(&bp.settings.power_sleep_policy, ctx);
            }),
        ));
        let live_inhibit = ctx
            .data(|d| d.get_temp::<String>(Id::unique(display_ergonomics::SLEEP_INHIBIT_STATUS_CTX_KEY)))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if sp.ac_sleep_mins == 0 && sp.inhibit_during_activity {
                    t!("Policy active (AC never sleep + activity keep-awake)").to_string()
                } else if sp.inhibit_during_activity {
                    t!("Policy active (keep-awake during downloads & games)").to_string()
                } else {
                    t!("Idle timer policy active").to_string()
                }
            });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let live_inhibit = {
            use crate::odin_resume::KeepAliveReceipt;
            let receipt = match f.app.resume.as_ref().map(|m| m.keepalive_receipt()) {
                Some(KeepAliveReceipt::IdleOnlyFallback) => t!("Idle lock held; system sleep was not granted"),
                Some(KeepAliveReceipt::RequestedScope) => t!("Requested logind lock held"),
                Some(KeepAliveReceipt::Inactive) => t!("No logind lock held"),
                Some(KeepAliveReceipt::Unavailable) | None => t!("Logind lock not confirmed"),
            };
            format!("{live_inhibit} · {receipt}")
        };
        let live_inhibit = if ctx.data(|d| d.get_temp::<bool>(Id::unique(SLEEP_SAVE_ERROR))).unwrap_or(false) {
            format!("{live_inhibit} · {}", t!("Sleep preference was not saved"))
        } else {
            live_inhibit
        };
        out.push(Row::Info {
            label: t!("Sleep inhibition").into(),
            value: live_inhibit,
        });
    }
    let charge_limit_supported = bp
        .settings
        .hw_probe
        .as_ref()
        .is_some_and(|(_, hw)| hw.charge_limit.supported);
    if charge_limit_supported {
        let pol = bp.settings.charge_limit_policy.sanitized();
        let pct = pol.threshold_pct;
        let thresh_label = t!("Charge limit threshold ({pct}%)", pct = pct);
        let frac = f32::from(pct.saturating_sub(armada_power::CHARGE_LIMIT_MIN_PCT))
            / f32::from(armada_power::CHARGE_LIMIT_MAX_PCT - armada_power::CHARGE_LIMIT_MIN_PCT);
        out.push(toggle(
            "power-charge-limit-enable",
            t!("Battery charge limit"),
            t!("Cap maximum battery charge to extend long-term battery health (default 80%)."),
            pol.enabled,
            act(|bp, f, _| {
                bp.settings.charge_limit_policy.enabled =
                    !bp.settings.charge_limit_policy.enabled;
                let updated = bp.settings.charge_limit_policy.sanitized();
                bp.settings.charge_limit_policy = updated;
                save_charge_limit_policy_to_disk(updated);
                spawn_hardware_charge_limit(f, updated);
            }),
        ));
        #[cfg(target_os = "linux")]
        {
            use std::sync::atomic::Ordering;
            let seq = CHARGE_REQUEST.load(Ordering::Acquire);
            let reply = *CHARGE_REPLY.lock().unwrap_or_else(|p| p.into_inner());
            if seq != 0 {
                let message = match reply {
                    Some((n, true)) if n == seq => t!("Charge limit command accepted; see last sensor reading"),
                    Some((n, false)) if n == seq => t!("Charge limit command failed"),
                    _ => t!("Charge limit request pending"),
                };
                out.push(Row::Info { label: t!("Charge limit request").into(), value: message.into() });
            }
        }
        if !CHARGE_PREFERENCE_SAVED.load(std::sync::atomic::Ordering::Acquire) {
            out.push(Row::Info { label: t!("Battery charge limit").into(), value: t!("Charge limit preference was not saved").into() });
        }
        out.push(slider_choice(
            "power-charge-limit-pct",
            &thresh_label,
            t!("Stop charging once battery reaches this percentage (60%–100%)."),
            format!("{pct}%"),
            pct <= armada_power::CHARGE_LIMIT_MIN_PCT,
            pct >= armada_power::CHARGE_LIMIT_MAX_PCT,
            frac,
            step_act(|bp, f, _, delta| {
                let cur = bp.settings.charge_limit_policy.threshold_pct;
                let next = super::step_charge_limit_pct(cur, delta);
                bp.settings.charge_limit_policy.set_threshold_pct(next);
                let updated = bp.settings.charge_limit_policy.sanitized();
                bp.settings.charge_limit_policy = updated;
                save_charge_limit_policy_to_disk(updated);
                if updated.enabled {
                    spawn_hardware_charge_limit(f, updated);
                }
            }),
        ));
    } else {
        out.push(Row::Info {
            label: t!("Battery charge limit").into(),
            value: t!("Charge limit unsupported on this kernel").into(),
        });
    }
    #[cfg(target_os = "linux")]
    if let Some(readback) = ctx.data(|d| d.get_temp::<hardware_info::PowerSensorReadback>(Id::unique(POWER_SENSOR_KEY))) {
        let limit = readback.charge_limit_pct.map(|v| format!("{v}%")).unwrap_or_else(|| t!("Unknown").to_owned());
        let fans = if readback.fan_rpms.is_empty() { t!("Unknown").to_owned() }
            else { readback.fan_rpms.iter().map(u32::to_string).collect::<Vec<_>>().join(" / ") };
        out.push(Row::Info { label: t!("Charge limit (last sensor reading)").into(), value: limit });
        out.push(Row::Info { label: t!("Cooling fans (RPM, read-only)").into(), value: fans });
    }
    if let Some((_, hw)) = &bp.settings.hw_probe {
        out.push(Row::Info {
            label: t!("Battery health").into(),
            value: hw.battery.format_summary(locale),
        });
        debug_assert!(hw.npu.is_read_only());
        out.push(Row::Info {
            label: t!("Hardware / NPU Telemetry (Read-Only)").into(),
            value: hw.npu.format_summary(locale),
        });
    }
    out.push(Row::Button {
        key: "power-open-menu".into(),
        icon: icons::POWER,
        label: t!("Power").into(),
        danger: false,
        checked: false,
        act: act(|bp, f, _| bp.open_menu(f.now)),
    });
    out
}

pub(super) fn save_power_sleep_policy_and_signal(policy: &PowerSleepPolicy, ctx: &egui::Context) {
    let path = client::store::config_dir().join(POWER_SLEEP_POLICY_FILENAME);
    let failed = policy.save_to_path(&path).is_err();
    ctx.data_mut(|d| d.insert_temp(Id::unique(SLEEP_SAVE_ERROR), failed));
    if failed { return; }
    ctx.data_mut(|d| {
        let key = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
        let next = d.get_temp::<u64>(key).unwrap_or(0).wrapping_add(1);
        d.insert_temp(key, next);
    });
}

pub(super) fn step_power_sleep_preset(current: u16, delta: i32) -> u16 {
    let idx = POWER_SLEEP_PRESETS_MINS
        .iter()
        .enumerate()
        .min_by_key(|&(_, &v)| v.abs_diff(current))
        .map(|(i, _)| i)
        .unwrap_or(0);
    let next_idx = step_index(POWER_SLEEP_PRESETS_MINS.len(), idx, delta, delta > 1);
    POWER_SLEEP_PRESETS_MINS[next_idx]
}

pub(super) fn format_power_sleep_mins(mins: u16, is_dim: bool) -> String {
    if mins == 0 {
        if is_dim {
            t!("Never dim").to_string()
        } else {
            t!("Never sleep").to_string()
        }
    } else {
        t!("{mins} min", mins = mins)
    }
}

pub(super) fn load_charge_limit_policy_from_disk() -> armada_power::ChargeLimitPolicy {
    let path = client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<armada_power::ChargeLimitPolicy>(&raw).ok())
        .map(armada_power::ChargeLimitPolicy::sanitized)
        .unwrap_or_default()
}

pub(super) fn save_charge_limit_policy_to_disk(policy: armada_power::ChargeLimitPolicy) {
    let path = client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    let saved = serde_json::to_string_pretty(&policy.sanitized()).ok()
        .is_some_and(|json| save_json_atomic(&path, &json).is_ok());
    CHARGE_PREFERENCE_SAVED.store(saved, std::sync::atomic::Ordering::Release);
}

pub(super) fn spawn_hardware_charge_limit(f: &Frame, policy: armada_power::ChargeLimitPolicy) {
    let clean = policy.sanitized();
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        let seq = CHARGE_REQUEST.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        f.app._rt.spawn_blocking(move || {
            let _guard = CHARGE_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
            if CHARGE_REQUEST.load(Ordering::Acquire) != seq { return; }
            let accepted = armada_power::cmd_set_hardware_charge_limit(clean.enabled, clean.threshold_pct)
                .ok().and_then(|cmd| cmd.to_std_command().ok())
                .and_then(|mut cmd| cmd.status().ok()).is_some_and(|s| s.success());
            *CHARGE_REPLY.lock().unwrap_or_else(|p| p.into_inner()) = Some((seq, accepted));
        });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (f, clean);
    }
}

pub(crate) use display_ergonomics::PowerSleepPolicy;
pub(crate) use display_ergonomics::{POWER_SLEEP_POLICY_FILENAME, POWER_SLEEP_MAX_MINS};
pub(crate) const POWER_SLEEP_PRESETS_MINS: [u16; 6] = [0, 5, 10, 15, 30, 60];
const _: () = assert!(POWER_SLEEP_PRESETS_MINS[5] <= POWER_SLEEP_MAX_MINS);
