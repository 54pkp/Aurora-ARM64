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
static CHARGE_PREFERENCE_SAVED: std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(true);
static CHARGE_REQUEST:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
static CHARGE_PREF_SERIAL:std::sync::Mutex<()>=std::sync::Mutex::new(());
const CHARGE_CAP_TTL:Duration=Duration::from_secs(15);
#[derive(Clone)]
struct ChargeProbeMemo {
    request:Instant, running:bool, observed:Option<(Instant,armada_power::ChargeProbe)>,
}
#[derive(Clone)]
struct ChargeJournal {
    request:armada_power::ChargeRequest, result:Option<armada_power::ChargeResult>,
}
fn cap_key()->Id{Id::unique("w16-charge-capability")}
fn journal_key()->Id{Id::unique("w16-charge-request")}
fn charge_journal(ctx:&egui::Context)->Option<ChargeJournal>{
    let seq=CHARGE_REQUEST.load(std::sync::atomic::Ordering::Acquire);
    ctx.data(|d|d.get_temp::<ChargeJournal>(journal_key())).filter(|j|j.request.ticket==seq)
}
fn charge_pending(ctx:&egui::Context)->bool{charge_journal(ctx).is_some_and(|j|j.result.is_none())}
#[derive(Clone)]
enum ChargeView { Waiting, Stale, Probe(armada_power::ChargeProbe) }
impl ChargeView {
    fn writable(&self)->Option<&armada_power::ChargeCapability>{
        match self{Self::Probe(armada_power::ChargeProbe::Writable(c))=>Some(c),_=>None}
    }
    fn message(&self)->&'static str{
        use armada_power::ChargeProbe::*;
        match self{
            Self::Waiting=>t!("Checking charge limit capability…"),
            Self::Stale=>t!("Charge limit observation expired"),
            Self::Probe(Unknown)=>t!("Charge limit capability unknown"),
            Self::Probe(Unsupported)=>t!("Charge limit unsupported on this kernel"),
            Self::Probe(ReadOnly(_))=>t!("Charge limit read-only; control unavailable"),
            Self::Probe(Writable(_))=>t!("Charge limit control available"),
        }
    }
}
fn current_charge_view(ctx:&egui::Context)->ChargeView{
    #[cfg(not(target_os="linux"))]
    {let _=ctx;ChargeView::Probe(armada_power::ChargeProbe::Unsupported)}
    #[cfg(target_os="linux")]
    {
        let Some(m)=ctx.data(|d|d.get_temp::<ChargeProbeMemo>(cap_key()))else{return ChargeView::Waiting;};
        match m.observed{
            None=>ChargeView::Waiting,
            Some((at,value)) if !m.running && at.elapsed()<CHARGE_CAP_TTL=>ChargeView::Probe(value),
            Some(_)=>ChargeView::Stale,
        }
    }
}
fn refresh_charge_probe(f:&Frame,ctx:&egui::Context)->ChargeView{
    #[cfg(target_os="linux")]
    if !f.app.demo&&!charge_pending(ctx){
        let now=Instant::now();
        let launch=ctx.data_mut(|d|{
            let old=d.get_temp::<ChargeProbeMemo>(cap_key());
            let due=old.as_ref().is_none_or(|m|if m.running{
                now.saturating_duration_since(m.request)>=Duration::from_secs(30)
            }else{m.observed.as_ref().is_none_or(|(at,_)|now.saturating_duration_since(*at)>=CHARGE_CAP_TTL)});
            if due{d.insert_temp(cap_key(),ChargeProbeMemo{request:now,running:true,observed:old.and_then(|m|m.observed)});}
            due
        });
        if launch{
            let ctx=ctx.clone();
            f.app._rt.spawn_blocking(move||{
                let value=armada_power::probe_charge_capability();
                ctx.data_mut(|d|{
                    if d.get_temp::<ChargeProbeMemo>(cap_key()).is_some_and(|m|m.request==now&&m.running){
                        d.insert_temp(cap_key(),ChargeProbeMemo{request:now,running:false,observed:Some((Instant::now(),value))});
                    }
                });
                ctx.request_repaint();
            });
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
    let _=f;
    current_charge_view(ctx)
}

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
    // Keep the actual Toggle/Slider even while probing, unavailable or stale.
    // The value is the saved preference; only a matching request readback
    // below it may say that this attempt was applied.
    let charge=refresh_charge_probe(f,ctx);
    let pending=charge_pending(ctx);
    let cap=charge.writable().cloned();
    let enabled=cap.is_some()&&!pending;
    let pol=bp.settings.charge_limit_policy.sanitized();
    let pct=pol.threshold_pct;
    let note=if pending{t!("Charge limit request pending")}else{charge.message()};
    let toggle_cap=cap.clone();
    let visit=bp.page_focus_epoch;
    out.push(toggle_enabled("power-charge-limit-enable",t!("Battery charge limit"),note,pol.enabled,enabled,
        act(move|bp,f,ctx|{
            let mut next=pol;next.enabled=!pol.enabled;
            charge_edit(bp,f,ctx,visit,toggle_cap,pol,next,true);
        })));
    let step_cap=cap.clone();
    let thresh_label=t!("Charge limit threshold ({pct}%)",pct=pct);
    let frac=f32::from(pct.saturating_sub(armada_power::CHARGE_LIMIT_MIN_PCT))
        /f32::from(armada_power::CHARGE_LIMIT_MAX_PCT-armada_power::CHARGE_LIMIT_MIN_PCT);
    out.push(slider_choice("power-charge-limit-pct",&thresh_label,note,format!("{pct}%"),
        !enabled||pct<=armada_power::CHARGE_LIMIT_MIN_PCT,!enabled||pct>=armada_power::CHARGE_LIMIT_MAX_PCT,frac,
        step_act(move|bp,f,ctx,delta|{
            let mut next=pol;next.set_threshold_pct(super::step_charge_limit_pct(pol.threshold_pct,delta));
            charge_edit(bp,f,ctx,visit,step_cap,pol,next,next.enabled);
        })));
    out.push(Row::Info{label:t!("Battery charge limit").into(),value:note.into()});
    if let ChargeView::Probe(sample)=&charge{
        let value=match sample{
            armada_power::ChargeProbe::Writable(cap)=>Some(cap.threshold_pct),
            armada_power::ChargeProbe::ReadOnly(pct)=>Some(*pct),
            _=>None,
        };
        if let Some(value)=value{out.push(Row::Info{label:t!("Charge limit (current hardware reading)").into(),value:format!("{value}%")});}
    }
    if let Some(j)=charge_journal(ctx){
        use armada_power::ChargeResult::*;
        let same=j.request.policy==pol&&cap.as_ref().is_some_and(|c|c.generation==j.request.before.generation);
        let message=match j.result{
            None=>t!("Charge limit request pending").into(),
            Some(Applied(v)|AlreadyObserved(v)) if same&&cap.as_ref().is_some_and(|c|c.threshold_pct==v)=>
                format!("{}: {v}%",if matches!(j.result,Some(Applied(_))){t!("Charge limit applied")}else{t!("Charge limit already observed")}),
            Some(Applied(_)|AlreadyObserved(_))=>t!("Charge limit confirmation expired").into(),
            Some(Stale)=>t!("Charge limit review expired; effect not confirmed").into(),
            Some(Unconfirmed(Some(v)))=>format!("{}: {v}%",t!("Charge limit not confirmed; observed")),
            Some(Unconfirmed(None))=>t!("Charge limit not confirmed").into(),
        };
        out.push(Row::Info{label:t!("Charge limit request").into(),value:message});
        if enabled&&j.result.is_some_and(|r|matches!(r,Stale|Unconfirmed(_))){
            let retry_cap=cap.clone();
            out.push(Row::Button{key:"power-charge-limit-retry".into(),icon:icons::POWER,label:t!("Retry").into(),danger:false,checked:false,
                act:act(move|bp,f,ctx|charge_edit(bp,f,ctx,visit,retry_cap,pol,pol,true))});
        }
    }
    if !CHARGE_PREFERENCE_SAVED.load(std::sync::atomic::Ordering::Acquire){
        out.push(Row::Info{label:t!("Battery charge limit").into(),value:t!("Charge limit preference was not saved").into()});
    }
    #[cfg(target_os = "linux")]
    if let Some(readback) = ctx.data(|d| d.get_temp::<hardware_info::PowerSensorReadback>(Id::unique(POWER_SENSOR_KEY))) {
        let fans = if readback.fan_rpms.is_empty() { t!("Unknown").to_owned() }
            else { readback.fan_rpms.iter().map(u32::to_string).collect::<Vec<_>>().join(" / ") };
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
        act: act(|bp,f,ctx|{
            // Coder-08 consumes this exact source once on the freshly opened
            // menu, refreshes Power capabilities, and returns B to this row.
            let source=(bp.page_focus_epoch,ctx.cumulative_frame_nr(),bp.focus.current,f.app.state.steam_id,f.now.to_bits());
            ctx.data_mut(|d|d.insert_temp(Id::unique("w16-power-menu-from-settings"),source));
            bp.open_menu(f.now);
        }),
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

fn read_charge_pref(path:&std::path::Path)->std::io::Result<Option<armada_power::ChargeLimitPolicy>>{
    use std::io::{Read,Error,ErrorKind};
    let meta=match std::fs::symlink_metadata(path){Ok(m)=>m,Err(e)if e.kind()==ErrorKind::NotFound=>return Ok(None),Err(e)=>return Err(e)};
    if !meta.is_file()||meta.len()>16*1024{return Err(Error::new(ErrorKind::InvalidData,"charge preference is not a small regular file"));}
    let mut opts=std::fs::OpenOptions::new();opts.read(true);
    #[cfg(unix)]{use std::os::unix::fs::OpenOptionsExt;opts.custom_flags(libc::O_NOFOLLOW);}
    let file=opts.open(path)?;let mut buf=Vec::new();file.take(16*1024+1).read_to_end(&mut buf)?;
    if buf.len()>16*1024{return Err(Error::new(ErrorKind::InvalidData,"charge preference oversized"));}
    serde_json::from_slice::<armada_power::ChargeLimitPolicy>(&buf).map(|p|Some(p.sanitized()))
        .map_err(|_|Error::new(ErrorKind::InvalidData,"charge preference invalid"))
}
pub(super) fn load_charge_limit_policy_from_disk()->armada_power::ChargeLimitPolicy{
    read_charge_pref(&client::store::config_dir().join(CHARGE_LIMIT_FILENAME)).ok().flatten().unwrap_or_default()
}
fn persist_charge_policy_with(previous:armada_power::ChargeLimitPolicy,next:armada_power::ChargeLimitPolicy,
    mut read:impl FnMut()->std::io::Result<Option<armada_power::ChargeLimitPolicy>>,
    write:impl FnOnce()->std::io::Result<()>)->std::io::Result<()>{
    use std::io::{Error,ErrorKind};
    let snapshot=read()?;
    if snapshot.unwrap_or_default()!=previous||read()?!=snapshot{
        return Err(Error::new(ErrorKind::WouldBlock,"charge preference changed"));
    }
    write()?;
    if read()?!=Some(next){return Err(Error::new(ErrorKind::InvalidData,"charge preference readback differs"));}
    Ok(())
}
pub(super) fn save_charge_limit_policy_to_disk(previous:armada_power::ChargeLimitPolicy,policy:armada_power::ChargeLimitPolicy)->std::io::Result<()>{
    use std::io::{Error,ErrorKind};
    let _serial=CHARGE_PREF_SERIAL.lock().unwrap_or_else(|p|p.into_inner());
    let path=client::store::config_dir().join(CHARGE_LIMIT_FILENAME);
    let policy=policy.sanitized();
    let result=(||{
        // Cooperating Aurora processes serialize the compare/save/readback on a
        // stable sidecar rather than locking the inode replaced by atomic rename.
        #[cfg(unix)]
        let _file={
            use std::os::unix::{fs::OpenOptionsExt,io::AsRawFd};
            if let Some(parent)=path.parent(){std::fs::create_dir_all(parent)?;}
            let file=std::fs::OpenOptions::new().read(true).write(true).create(true).mode(0o600)
                .custom_flags(libc::O_NOFOLLOW|libc::O_NONBLOCK).open(path.with_extension("lock"))?;
            if !file.metadata()?.is_file(){return Err(Error::new(ErrorKind::InvalidInput,"invalid charge lock"));}
            if unsafe{libc::flock(file.as_raw_fd(),libc::LOCK_EX|libc::LOCK_NB)}!=0{return Err(Error::last_os_error());}
            file
        };
        let json=serde_json::to_string_pretty(&policy).map_err(|_|Error::new(ErrorKind::InvalidData,"charge preference serialization"))?;
        persist_charge_policy_with(previous,policy,||read_charge_pref(&path),||display_ergonomics::save_json_atomic_private(&path,&json))
    })();
    CHARGE_PREFERENCE_SAVED.store(result.is_ok(),std::sync::atomic::Ordering::Release);
    result
}
fn charge_edit(bp:&mut BigPicture,f:&Frame,ctx:&egui::Context,visit:u64,captured:Option<armada_power::ChargeCapability>,
    before:armada_power::ChargeLimitPolicy,next:armada_power::ChargeLimitPolicy,apply:bool){
    let Some(cap)=captured else{return;};
    // Revalidate the exact row's current observation before even saving a new
    // hardware-affecting preference. Background result/visit cannot retarget it.
    if bp.page_focus_epoch!=visit||bp.page()!=Page::Settings||bp.settings.section!=super::POWER
        ||charge_pending(ctx)||bp.settings.charge_limit_policy.sanitized()!=before
        ||current_charge_view(ctx).writable()!=Some(&cap)||f.app.demo{return;}
    let next=next.sanitized();
    if save_charge_limit_policy_to_disk(before,next).is_err(){
        // Reload an actual competing saved preference if present; never send.
        if let Ok(Some(p))=read_charge_pref(&client::store::config_dir().join(CHARGE_LIMIT_FILENAME)){
            bp.settings.charge_limit_policy=p;
        }
        CHARGE_REQUEST.fetch_add(1,std::sync::atomic::Ordering::AcqRel);
        ctx.data_mut(|d|d.remove::<ChargeJournal>(journal_key()));
        ctx.request_repaint();return;
    }
    bp.settings.charge_limit_policy=next;
    let ticket=CHARGE_REQUEST.fetch_add(1,std::sync::atomic::Ordering::AcqRel).wrapping_add(1);
    if !apply||ticket==0{
        ctx.data_mut(|d|d.remove::<ChargeJournal>(journal_key()));
        ctx.request_repaint();return;
    }
    spawn_hardware_charge_limit(f,ctx,armada_power::ChargeRequest{ticket,before:cap,policy:next});
}
pub(super) fn spawn_hardware_charge_limit(f:&Frame,ctx:&egui::Context,request:armada_power::ChargeRequest){
    #[cfg(target_os="linux")]
    {
        use armada_power::{ChargeCapability,ChargeProbe,ChargeResult};
        use std::sync::atomic::Ordering;
        ctx.data_mut(|d|d.insert_temp(journal_key(),ChargeJournal{request:request.clone(),result:None}));
        let ctx=ctx.clone();
        f.app._rt.spawn_blocking(move||{
            let current=||CHARGE_REQUEST.load(Ordering::Acquire)==request.ticket
                &&read_charge_pref(&client::store::config_dir().join(CHARGE_LIMIT_FILENAME)).ok().flatten()==Some(request.policy);
            let result=armada_power::apply_charge_request_blocking(&request,current);
            if CHARGE_REQUEST.load(Ordering::Acquire)!=request.ticket{return;}
            ctx.data_mut(|d|{
                if d.get_temp::<ChargeJournal>(journal_key()).is_none_or(|j|j.request!=request||j.result.is_some()){return;}
                d.insert_temp(journal_key(),ChargeJournal{request:request.clone(),result:Some(result)});
                let now=Instant::now();
                match result{
                    ChargeResult::Applied(v)|ChargeResult::AlreadyObserved(v)=>{
                        d.insert_temp(cap_key(),ChargeProbeMemo{request:now,running:false,observed:Some((now,ChargeProbe::Writable(ChargeCapability{generation:request.before.generation.clone(),threshold_pct:v})))});
                    }
                    _=>d.remove::<ChargeProbeMemo>(cap_key()),
                }
            });
            ctx.request_repaint();
        });
    }
    #[cfg(not(target_os="linux"))]
    {let _=(f,ctx,request);}
}

#[cfg(test)]
mod w16_charge_pref_tests{
    use super::*;
    use std::{cell::Cell,io::{Error,ErrorKind}};
    #[test]
    fn w16_charge_save_conflict_and_failure_cannot_be_success(){
        let old=armada_power::ChargeLimitPolicy::default();
        let mut next=old;next.enabled=true;
        let wrote=Cell::new(false);
        assert!(persist_charge_policy_with(old,next,||Ok(Some(next)),||{wrote.set(true);Ok(())}).is_err());
        assert!(!wrote.get());
        assert!(persist_charge_policy_with(old,next,||Ok(Some(old)),||Err(Error::new(ErrorKind::PermissionDenied,"fixture"))).is_err());
        assert!(persist_charge_policy_with(old,next,||Ok(Some(old)),||Ok(())).is_err());
        let disk=Cell::new(Some(old));
        assert!(persist_charge_policy_with(old,next,||Ok(disk.get()),||{disk.set(Some(next));Ok(())}).is_ok());
    }
    #[test]
    fn w16_charge_conflict_between_reads_zero_save(){
        let old=armada_power::ChargeLimitPolicy::default();let mut next=old;next.enabled=true;
        let n=Cell::new(0);
        assert!(persist_charge_policy_with(old,next,||{n.set(n.get()+1);Ok(Some(if n.get()==1{old}else{next}))},||panic!("stale save")).is_err());
    }
}

pub(crate) use display_ergonomics::PowerSleepPolicy;
pub(crate) use display_ergonomics::{POWER_SLEEP_POLICY_FILENAME, POWER_SLEEP_MAX_MINS};
pub(crate) const POWER_SLEEP_PRESETS_MINS: [u16; 6] = [0, 5, 10, 15, 30, 60];
const _: () = assert!(POWER_SLEEP_PRESETS_MINS[5] <= POWER_SLEEP_MAX_MINS);
