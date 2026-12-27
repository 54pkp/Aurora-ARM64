//! Sleep policy, activity keep-awake and charging settings.
use super::*;
use super::super::system::power as native_power;

use super::super::system::power::IdlePowerSource;

const CHARGE_LIMIT_FILENAME: &str = "charge_limit.json";
const CHARGE_LIMIT_STEPS_PCT: [u8; 9] = [60, 65, 70, 75, 80, 85, 90, 95, 100];

pub(crate) fn step_charge_limit_pct(current: u8, delta: i32) -> u8 {
    step_nearest_u8(
        &CHARGE_LIMIT_STEPS_PCT,
        armada_power::clamp_charge_limit_pct(current),
        delta,
    )
}

const BATTERY_TEXT_SAVE_ERROR: &str = "aurora_battery_percentage_display_save_error";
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
    out.push(toggle(
        "power-show-battery-percentage",
        t!("Show battery percentage"),
        t!("Show the measured battery level in the top bar."),
        native_power::show_battery_percentage(),
        act(|_, _, ctx| {
            let path = client::store::config_dir().join(native_power::BATTERY_TEXT_PREFERENCE);
            let saved = native_power::edit_battery_percentage(|next| {
                serde_json::to_string(&next).ok().is_some_and(|json| save_json_atomic(&path, &json).is_ok())
            });
            ctx.data_mut(|d| d.insert_temp(Id::unique(BATTERY_TEXT_SAVE_ERROR), !saved));
            ctx.request_repaint();
        }),
    ));
    if ctx.data(|d| d.get_temp::<bool>(Id::unique(BATTERY_TEXT_SAVE_ERROR))).unwrap_or(false) {
        out.push(Row::Info {
            label: t!("Show battery percentage").into(),
            value: t!("Preference was not saved").into(),
        });
    }
    // These rows are policy values, not completion receipts from the hardware.
    let sp = bp.settings.power_sleep_policy.sanitized();
    let settings = [
        (IdlePowerSource::Ac, IdleTimer::Sleep, "power-ac-sleep",
            t!("Auto-sleep on AC"), t!("Automatically sleep after inactivity while plugged in.")),
        (IdlePowerSource::Battery, IdleTimer::Sleep, "power-battery-sleep",
            t!("Auto-sleep on battery"), t!("Automatically sleep after inactivity while on battery.")),
        (IdlePowerSource::Ac, IdleTimer::Dim, "power-ac-dim",
            t!("Dim screen on AC"), t!("Dim display brightness after inactivity while plugged in.")),
        (IdlePowerSource::Battery, IdleTimer::Dim, "power-battery-dim",
            t!("Dim screen on battery"), t!("Dim display brightness after inactivity while on battery.")),
    ];
    for (source, timer, key, label, help) in settings {
        let mins = timer.mins(source, sp);
        let dim = matches!(timer, IdleTimer::Dim);
        out.push(choice(
            key,
            label,
            help,
            format_power_sleep_mins(mins, dim),
            mins == 0,
            mins >= POWER_SLEEP_PRESETS_MINS[POWER_SLEEP_PRESETS_MINS.len() - 1],
            menu_step(
                POWER_SLEEP_PRESETS_MINS.map(|m| format_power_sleep_mins(m, dim)),
                POWER_SLEEP_PRESETS_MINS.iter().position(|&m| m == mins),
                move |bp, _, ctx, change| {
                    let mut proposed = bp.settings.power_sleep_policy;
                    let current = timer.mins(source, proposed);
                    let next = match change {
                        ChoiceChange::Step(delta) => step_power_sleep_preset(current, delta),
                        ChoiceChange::Pick(i) => {
                            let Some(&mins) = POWER_SLEEP_PRESETS_MINS.get(i) else { return };
                            mins
                        }
                    };
                    *timer.field(source, &mut proposed) = next;
                    publish_sleep_preference(&mut bp.settings.power_sleep_policy, proposed, ctx);
                },
            ),
        ));
    }
    for (saver, blank) in [
        (t!("Screen saver on AC"), t!("Blank screen on AC")),
        (t!("Screen saver on battery"), t!("Blank screen on battery")),
    ] {
        out.push(Row::Info {
            label: saver.into(),
            value: t!("Unavailable: no verified Wayland screen saver").into(),
        });
        out.push(Row::Info {
            label: blank.into(),
            value: t!("Unavailable: no verified Wayland screen blanking").into(),
        });
    }
    out.push(toggle(
        "power-inhibit-activity",
        t!("Keep awake during downloads & games"),
        t!("Prevent automatic sleep while downloads or games are active."),
        sp.inhibit_during_activity,
        act(|bp, _, ctx| {
            let mut proposed = bp.settings.power_sleep_policy;
            proposed.inhibit_during_activity = !proposed.inhibit_during_activity;
            publish_sleep_preference(&mut bp.settings.power_sleep_policy, proposed, ctx);
        }),
    ));
    append_idle_policy_readback(&mut out, sp, f, ctx);
    if let Some(reason) = ctx.data(|d| d.get_temp::<String>(Id::unique(SLEEP_SAVE_ERROR))) {
        out.push(Row::Info {
            label: t!("Sleep preference was not saved").into(),
            value: reason,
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

#[derive(Clone, Copy)]
enum IdleTimer {
    Dim,
    Sleep,
}

impl IdleTimer {
    fn mins(self, source: IdlePowerSource, policy: PowerSleepPolicy) -> u16 {
        let (dim, sleep) = source.timers(policy);
        match self {
            Self::Dim => dim,
            Self::Sleep => sleep,
        }
    }

    fn field(self, source: IdlePowerSource, policy: &mut PowerSleepPolicy) -> &mut u16 {
        match (self, source) {
            (Self::Dim, IdlePowerSource::Ac) => &mut policy.ac_dim_mins,
            (Self::Dim, IdlePowerSource::Battery) => &mut policy.battery_dim_mins,
            (Self::Sleep, IdlePowerSource::Ac) => &mut policy.ac_sleep_mins,
            (Self::Sleep, IdlePowerSource::Battery) => &mut policy.battery_sleep_mins,
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn idle_policy_readback(f: &Frame, ctx: &egui::Context) -> Option<super::super::system::power::IdlePolicyReadback> {
    const PERIOD: Duration = Duration::from_secs(4);
    const MAX_AGE: Duration = Duration::from_secs(7);
    let requested = Id::unique("aurora_idle_policy_read_requested");
    let result = Id::unique("aurora_idle_policy_read_result");
    if f.app.demo
        || !client::odin_sway_direct_resolution()
        || std::env::var_os("WAYLAND_DISPLAY").is_none_or(|s| s.is_empty())
        || ["AURORA_ISOLATED_PROBE", "AURORA_MENU_PROBE", "AURORA_WAYLAND_PROBE"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
    {
        return None;
    }
    let now = Instant::now();
    let start = ctx.data_mut(|d| {
        let due = d.get_temp::<Instant>(requested)
            .is_none_or(|prev| now.saturating_duration_since(prev) >= PERIOD);
        if due {
            d.insert_temp(requested, now);
        }
        due
    });
    if start {
        let ctx = ctx.clone();
        f.app._rt.spawn(async move {
            let observed = super::super::system::power::read_idle_policy().await;
            ctx.data_mut(|d| {
                // A late worker cannot replace a newer read.
                if d.get_temp::<Instant>(requested) == Some(now) {
                    d.insert_temp(result, (now, observed));
                }
            });
            ctx.request_repaint();
        });
    }
    ctx.request_repaint_after(PERIOD);
    ctx.data(|d| {
        d.get_temp::<(Instant, super::super::system::power::IdlePolicyReadback)>(result)
            .filter(|(at, _)| now.saturating_duration_since(*at) < MAX_AGE)
            .map(|(_, observed)| observed)
    })
}

fn append_idle_policy_readback(out: &mut Vec<Row>, sp: PowerSleepPolicy, f: &Frame, ctx: &egui::Context) {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (source, lock) = {
        use super::super::system::power::{Blocked, Failure};
        match idle_policy_readback(f, ctx) {
            Some(observed) => {
                let source = match observed.source {
                    None => t!("Unknown: no confirmed AC sensor reading").into(),
                    Some(source) => {
                        let label = match source {
                            IdlePowerSource::Ac => t!("AC"),
                            IdlePowerSource::Battery => t!("Battery"),
                        };
                        let (dim, sleep) = source.timers(sp);
                        let dim = format_power_sleep_mins(dim, true);
                        let sleep = format_power_sleep_mins(sleep, false);
                        t!("{label} (configured dim: {dim}; sleep: {sleep})", label = label, dim = dim, sleep = sleep)
                    }
                };
                let lock = match observed.lock {
                    Ok(scope) if scope.idle && scope.sleep => t!("Idle and sleep locks held"),
                    Ok(scope) if scope.idle => t!("Idle lock held; no sleep lock"),
                    Ok(scope) if scope.sleep => t!("Sleep lock held; no idle lock"),
                    Ok(_) => t!("No Aurora keep-awake lock held"),
                    Err(Failure::Blocked(Blocked::Timeout)) => t!("Unknown: logind read timed out"),
                    Err(Failure::Blocked(Blocked::LoginUnavailable)) => t!("Unknown: logind unavailable"),
                    Err(Failure::Blocked(Blocked::NotPermitted) | Failure::NotAuthorized) =>
                        t!("Unknown: logind denied inhibitor readback"),
                    Err(_) => t!("Unknown: logind inhibitor readback failed"),
                };
                (source, lock)
            }
            None => (
                t!("No fresh AC sensor reading").into(),
                t!("No fresh logind inhibitor reading"),
            ),
        }
    };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (source, lock) = {
        let _ = (sp, f, ctx);
        (
            t!("Unavailable on this platform").to_string(),
            t!("Unavailable on this platform"),
        )
    };
    out.push(Row::Info { label: t!("Power source").into(), value: source });
    out.push(Row::Info { label: t!("Sleep inhibition").into(), value: lock.into() });
}

fn publish_sleep_preference(current: &mut PowerSleepPolicy, proposed: PowerSleepPolicy, ctx: &egui::Context) {
    let path = PowerSleepPolicy::default_path();
    publish_sleep_preference_with(current, proposed, ctx, |policy| policy.save_to_path(&path));
}

fn publish_sleep_preference_with(
    current: &mut PowerSleepPolicy,
    proposed: PowerSleepPolicy,
    ctx: &egui::Context,
    save: impl FnOnce(&PowerSleepPolicy) -> std::io::Result<()>,
) {
    let proposed = proposed.sanitized();
    if let Err(err) = save(&proposed) {
        let reason = match err.kind() {
            std::io::ErrorKind::PermissionDenied => t!("Permission denied; previous preference retained"),
            std::io::ErrorKind::InvalidData | std::io::ErrorKind::InvalidInput =>
                t!("Invalid preference file; previous preference retained"),
            _ => t!("Could not save the preference; previous preference retained"),
        };
        ctx.data_mut(|d| d.insert_temp(Id::unique(SLEEP_SAVE_ERROR), reason.to_string()));
        return;
    }
    *current = proposed;
    ctx.data_mut(|d| {
        d.remove::<String>(Id::unique(SLEEP_SAVE_ERROR));
        let key = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
        let next = d.get_temp::<u64>(key).unwrap_or(0).wrapping_add(1);
        d.insert_temp(key, next);
    });
}

#[cfg(test)]
mod a04_idle_preference_tests {
    use super::*;

    #[test]
    fn a04_idle_preference_updates_one_field_only_after_successful_save() {
        let ctx = egui::Context::default();
        let revision = Id::unique(display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY);
        let error = Id::unique(SLEEP_SAVE_ERROR);
        let mut current = PowerSleepPolicy::default();
        let before = current;
        let mut proposed = current;
        *IdleTimer::Dim.field(IdlePowerSource::Ac, &mut proposed) = 30;

        publish_sleep_preference_with(&mut current, proposed, &ctx, |candidate| {
            assert_eq!(candidate.ac_dim_mins, 30);
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(current, before);
        assert!(ctx.data(|d| d.get_temp::<String>(error)).is_some());
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), None);

        publish_sleep_preference_with(&mut current, proposed, &ctx, |candidate| {
            assert_eq!(*candidate, proposed);
            Ok(())
        });
        assert_eq!(current.ac_dim_mins, 30);
        assert_eq!(current.battery_dim_mins, before.battery_dim_mins);
        assert_eq!(current.ac_sleep_mins, before.ac_sleep_mins);
        assert_eq!(current.battery_sleep_mins, before.battery_sleep_mins);
        assert_eq!(ctx.data(|d| d.get_temp::<String>(error)), None);
        assert_eq!(ctx.data(|d| d.get_temp::<u64>(revision)), Some(1));
    }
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
