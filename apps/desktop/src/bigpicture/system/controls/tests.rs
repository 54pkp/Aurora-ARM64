use super::*;
fn execute(host: &mut impl Backend, job: &Job) -> Report {
    super::execute(host, job, || true)
}
fn adjust_audio(host: &mut impl Backend, req: &Request) -> (Option<Audio>, bool) {
    super::adjust_audio(host, req, false, &|| true)
}
use std::collections::VecDeque;

#[derive(Default)]
struct Script(VecDeque<(String, Option<String>)>);
impl Script {
    fn push(&mut self, cmd: &str, out: Option<&str>) {
        self.0.push_back((cmd.into(), out.map(str::to_owned)));
    }
    fn pulse(&mut self, name: &str) {
        self.push("pactl get-default-sink", Some(name));
        self.push("pactl --format=json list sinks", Some(SINKS));
        self.push("pactl get-default-sink", Some(name));
    }
    fn radios(
        &mut self,
        rfkill: Option<&str>,
        nmcli: Option<&str>,
        bt: Option<&str>,
        tcp: Option<&str>,
        tcp6: Option<&str>,
    ) {
        self.push("rfkill -n -o TYPE,SOFT,HARD", rfkill);
        self.push("/usr/bin/nmcli --wait 1 --colors no radio wifi", nmcli);
        self.push("bluetoothctl show", bt);
        self.push("/usr/bin/cat /proc/net/tcp", tcp);
        if !tcp.is_some_and(host::proc_net_has_established_ssh) {
            self.push("/usr/bin/cat /proc/net/tcp6", tcp6);
        }
    }
    fn host(self) -> host::Host<Self> {
        host::Host { exec: self }
    }
}
impl host::Executor for Script {
    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        let actual = format!("{} {}", tool, args.join(" "));
        let (expected, out) = self.0.pop_front().unwrap_or_else(|| panic!("unexpected command {actual}"));
        assert_eq!(expected, actual);
        out
    }
    fn sleep_settle(&mut self, _duration: Duration) {}
}

const SINKS: &str = r#"[
 {"name":"speakers","index":7,"description":"Built-in","mute":true,
  "volume":{"left":{"value_percent":"97%"},"right":{"value_percent":"95%"}}},
 {"name":"phones","index":9,"description":"Headphones","mute":false,
  "volume":{"mono":{"value_percent":"12%"}}}
]"#;
const NODE: &str = "id 38, type PipeWire:Interface:Node\n * node.name = \"usb\"\n * media.class = \"Audio/Sink\"\n * object.serial = \"591\"";

fn speaker() -> Target {
    Target::Pulse { name: "speakers".into(), index: 7 }
}
fn phones() -> Target {
    Target::Pulse { name: "phones".into(), index: 9 }
}

#[test]
fn volume_failure_never_retries_a_write_or_unmutes() {
    let mut script = Script::default();
    script.pulse("speakers");
    script.push("pactl set-sink-volume speakers 10%", None);
    script.pulse("speakers");
    let mut host = script.host();
    let mut job = Job::default();
    job.levels(&speaker(), Some(10), false);

    let report = execute(&mut host, &job);
    assert!(report.audio_error);
    let read = report.audio.unwrap();
    assert!(read.muted);
    assert_eq!(read.volume, 97);
    assert!(host.exec.0.is_empty());
}

#[test]
fn rapid_volume_steps_coalesce_and_never_implicitly_unmute() {
    let mut script = Script::default();
    script.pulse("speakers");
    script.push("pactl set-sink-volume speakers 65%", Some(""));
    script.push("pactl get-default-sink", Some("speakers"));
    script.push("pactl --format=json list sinks", Some(&SINKS.replace("97%", "65%").replace("95%", "65%")));
    script.push("pactl get-default-sink", Some("speakers"));
    let mut job = Job::default();
    for v in [50, 55, 60, 65] {
        job.levels(&speaker(), Some(v), false);
    }
    let report = execute(&mut script.host(), &job);
    assert!(!report.audio_error);
    let audio = report.audio.unwrap();
    assert_eq!(audio.volume, 65);
    assert!(audio.muted);
}

#[test]
fn output_switch_reads_new_levels_and_mute_or_reports_unconfirmed() {
    for actual in ["phones", "speakers"] {
        let mut script = Script::default();
        script.pulse("speakers");
        script.push("pactl set-default-sink phones", Some(""));
        script.pulse(actual);
        let (after, ok) = adjust_audio(&mut script.host(), &Request::Switch { from: speaker(), to: phones() });
        let a = after.unwrap();
        assert_eq!(ok, actual == "phones");
        assert_eq!((a.volume, a.muted), if ok { (12, false) } else { (97, true) });
    }
}

#[test]
fn plug_change_between_snapshot_and_write_never_touches_new_default() {
    let mut script = Script::default();
    script.pulse("phones");
    let (a, ok) =
        adjust_audio(&mut script.host(), &Request::Levels { target: speaker(), volume: Some(99), mute: false });
    assert!(!ok);
    assert_eq!(a.unwrap().current.target, phones());
    let mut script = Script::default();
    script.pulse("speakers");
    let (_, ok) = adjust_audio(
        &mut script.host(),
        &Request::Switch { from: speaker(), to: Target::Pulse { name: "phones".into(), index: 17 } },
    );
    assert!(!ok);
}

#[test]
fn inconsistent_or_incomplete_audio_snapshot_cannot_leave_a_stale_write_target() {
    for (name, data) in
        [("phones", SINKS.to_owned()), ("speakers", SINKS.replace("true", "null")), ("speakers", "[]".into())]
    {
        let mut script = Script::default();
        script.pulse("speakers");
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("pactl --format=json list sinks", Some(&data));
        script.push("pactl get-default-sink", Some(name));
        script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", None);
        let mut host = script.host();
        let mut s = State::default();
        s.report.audio = host.audio();
        assert!(s.cached().can_set_volume);
        s.queued.read_audio = true;
        let result = execute(&mut host, &s.next());
        s.complete(result);
        let cached = s.cached();
        assert!(!cached.can_set_volume);
        assert_eq!(cached.volume_percent, None);
        assert_eq!(cached.controls.current, None);
    }
}

#[test]
fn mute_exit_success_does_not_override_readback() {
    let mut script = Script::default();
    script.pulse("speakers");
    script.push("pactl set-sink-mute speakers 0", Some(""));
    script.pulse("speakers");
    let (read, ok) = adjust_audio(&mut script.host(), &Request::Unmute { target: speaker(), seen: 97 });
    assert!(!ok && read.unwrap().muted);
}

#[test]
fn wire_fallback_pins_serial_and_rejects_ambiguous_mute() {
    for (value, second, valid) in [
        ("Volume: 0.75 [MUTED]", NODE, true),
        ("Volume: 0.75", &NODE.replace("591", "592"), false),
        ("Volume: NaN", NODE, false),
        ("Volume: 0.75 [UNKNOWN]", NODE, false),
    ] {
        let mut script = Script::default();
        script.push("pactl get-default-sink", None);
        script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(NODE));
        script.push("wpctl get-volume 38", Some(value));
        script.push("wpctl status -n", None);
        script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(second));
        let result = script.host().audio();
        assert_eq!(result.is_some(), valid);
        if let Some(a) = result {
            assert_eq!((a.volume, a.muted), (75, true));
            assert!(a.outputs.is_empty());
        }
    }
}

fn panel() -> Backlight {
    Backlight { path: "display".into(), max: 7 }
}
struct Screen {
    raw: u32,
    deny: bool,
    changed: bool,
    writes: usize,
}
impl Backend for Screen {
    fn audio(&mut self) -> Option<Audio> {
        unreachable!()
    }
    fn set_volume(&mut self, _: &Target, _: u8) -> bool {
        unreachable!()
    }
    fn set_mute(&mut self, _: &Target, _: bool) -> bool {
        unreachable!()
    }
    fn select(&mut self, _: &Target) -> bool {
        unreachable!()
    }
    fn light(&mut self) -> Option<Light> {
        host::choose_panel(vec!["bad".into(), "display".into()], |p| {
            if p != std::path::Path::new("display") {
                return None;
            }
            let mut id = panel();
            if self.changed {
                id.path = "new".into();
            }
            Some(Light { id, raw: self.raw, writable: true })
        })
    }
    fn set_light(&mut self, _: &Backlight, raw: u32) -> bool {
        self.writes += 1;
        if self.deny {
            return false;
        }
        self.raw = raw;
        true
    }
    fn telemetry(&mut self) -> Health {
        unreachable!()
    }
}

#[test]
fn w51_brightness_internal_readback_never_retargets_to_cached_writable_fallback() {
    let seen = std::sync::OnceLock::new();
    let fixture = |name: &str, raw, writable| Light {
        id: Backlight { path: name.into(), max: 100 }, raw, writable,
    };
    let fallback = || Some(fixture("synthetic-generic", 80, true));
    let initial = host::prefer_internal_panel(|| Some(false), &seen, || unreachable!(), fallback)
        .expect("generic backend before the known panel is observed");
    assert_eq!(initial.id.path, PathBuf::from("synthetic-generic"));
    assert_eq!(initial.percent(), 80);
    assert!(seen.get().is_none());
    let readonly = host::prefer_internal_panel(|| Some(true), &seen,
        || Some(fixture("synthetic-internal", 23, false)), || panic!("must not retarget"))
        .expect("a real read-only internal observation is still useful");
    assert_eq!(readonly.id.path, PathBuf::from("synthetic-internal"));
    assert_eq!(readonly.percent(), 23);
    assert!(!readonly.writable);
    assert!(host::prefer_internal_panel(|| Some(true), &seen, || None,
        || panic!("invalid known readback must remain unavailable")).is_none());
    assert!(host::prefer_internal_panel(|| Some(false), &seen, || unreachable!(),
        || panic!("detach must not retarget")).is_none());
    assert!(host::prefer_internal_panel(|| None, &seen, || unreachable!(),
        || panic!("unknown identity must not retarget")).is_none());
    let restored = host::prefer_internal_panel(|| Some(true), &seen,
        || Some(fixture("synthetic-internal", 41, true)), || panic!("must not retarget"))
        .unwrap();
    assert_eq!(restored.id.path, readonly.id.path);
    assert_eq!(restored.percent(), 41);
    assert!(restored.writable);

    // If an independently running internal probe identifies the panel while
    // the fallback is sampled, its result must not publish as the panel.
    let race = std::sync::OnceLock::new();
    let racing = host::prefer_internal_panel(|| Some(false), &race, || unreachable!(), || {
        assert!(race.set(()).is_ok());
        fallback()
    });
    assert!(racing.is_none());
    let discovered = std::sync::OnceLock::new();
    let presence = std::cell::Cell::new(false);
    let arrived = host::prefer_internal_panel(|| Some(presence.get()), &discovered,
        || Some(fixture("synthetic-internal", 52, false)),
        || { presence.set(true); fallback() }).unwrap();
    assert_eq!(arrived.id.path, PathBuf::from("synthetic-internal"));
    assert_eq!(arrived.percent(), 52);
    assert!(!arrived.writable);
    assert!(discovered.get().is_some());

    let unknown = std::sync::OnceLock::new();
    assert!(host::prefer_internal_panel(|| None, &unknown, || unreachable!(),
        || panic!("indeterminate panel presence is not absence")).is_none());
}

#[test]
fn brightness_rejects_stale_path_and_renders_real_quantized_percent() {
    for (deny, changed, writes, result) in [(true, false, 1, 14), (false, true, 0, 14), (false, false, 1, 57)] {
        let mut host = Screen { raw: 1, deny, changed, writes: 0 };
        let report = execute(&mut host, &Job { light: Some((panel(), 50)), ..Default::default() });
        assert_eq!(host.writes, writes);
        assert_eq!(report.light.unwrap().percent(), result);
        assert_eq!(report.light_error, deny || changed);
    }
}

#[test]
fn queued_steps_survive_completion_of_older_write() {
    let mut script = Script::default();
    script.pulse("speakers");
    let mut state = State::default();
    state.report.audio = script.host().audio();
    state.queued.levels(&speaker(), Some(50), false);
    state.next();
    state.queued.levels(&speaker(), Some(55), false);
    let mut previous = state.report.audio.clone().unwrap();
    previous.volume = 50;
    state.complete(Report { audio: Some(previous), ..Default::default() });
    let status = state.cached();
    assert_eq!(status.volume_percent, Some(55));
    assert!(status.controls.pending_audio);
    assert_eq!(state.report.audio.unwrap().volume, 50);
}
#[test]
fn pulse_text_requires_a_stable_named_target_and_recognized_mute() {
    for (mute, expected) in
        [(Some("Mute: yes"), Some(true)), (Some("Mute: no\n"), Some(false)), (None, None), (Some("Mute: ?"), None)]
    {
        let mut script = Script::default();
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("pactl --format=json list sinks", None);
        script.push("pactl list short sinks", Some("7\tspeakers\tPipeWire\n9\tphones\tPipeWire\n"));
        script.push("pactl get-sink-volume speakers", Some("Volume: front-left: 50% front-right: 52%"));
        script.push("pactl get-sink-mute speakers", mute);
        if expected.is_some() {
            script.push("pactl list short sinks", Some("7\tspeakers\tPipeWire\n9\tphones\tPipeWire\n"));
        }
        script.push("pactl get-default-sink", Some("speakers"));
        if expected.is_none() {
            script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", None);
        }
        let read = script.host().audio();
        assert_eq!(read.as_ref().map(|a| a.muted), expected);
        if let Some(a) = read {
            assert_eq!((a.volume, a.outputs.len()), (52, 2));
        }
    }
}

#[test]
fn unmute_needs_the_level_the_user_saw() {
    let mut script = Script::default();
    script.pulse("speakers");
    let (a, ok) = adjust_audio(&mut script.host(), &Request::Unmute { target: speaker(), seen: 10 });
    assert!(!ok && a.unwrap().muted);
}

#[test]
fn high_gain_is_not_verified_as_one_hundred_percent() {
    let mut script = Script::default();
    script.pulse("speakers");
    script.push("pactl set-sink-volume speakers 100%", Some(""));
    script.push("pactl get-default-sink", Some("speakers"));
    script.push("pactl --format=json list sinks", Some(&SINKS.replace("97%", "125%")));
    script.push("pactl get-default-sink", Some("speakers"));
    let (a, ok) =
        adjust_audio(&mut script.host(), &Request::Levels { target: speaker(), volume: Some(100), mute: false });
    assert!(!ok);
    assert_eq!(a.unwrap().volume, 125);
}

#[test]
fn explicit_mute_survives_volume_failure_in_the_same_batch() {
    let mut script = Script::default();
    script.pulse("phones");
    script.push("pactl set-sink-mute phones 1", Some(""));
    script.push("pactl get-default-sink", Some("phones"));
    let muted = SINKS.replace("false", "true");
    script.push("pactl --format=json list sinks", Some(&muted));
    script.push("pactl get-default-sink", Some("phones"));
    script.push("pactl set-sink-volume phones 50%", None);
    script.push("pactl get-default-sink", Some("phones"));
    script.push("pactl --format=json list sinks", Some(&muted));
    script.push("pactl get-default-sink", Some("phones"));
    let (a, ok) = adjust_audio(&mut script.host(), &Request::Levels { target: phones(), volume: Some(50), mute: true });
    assert!(!ok && a.unwrap().muted);
}

#[test]
fn shutdown_or_expired_queue_blocks_writes_after_preflight() {
    for quitting in [true, false] {
        let mut script = Script::default();
        script.pulse("speakers");
        script.pulse("speakers");
        let mut job = Job { audio: Some(Request::Unmute { target: speaker(), seen: 97 }), ..Default::default() };
        if !quitting {
            job.queued_at = Some(Instant::now() - Duration::from_secs(3));
        }
        let out = super::execute(&mut script.host(), &job, || !quitting);
        assert!(out.audio_error && out.audio.unwrap().muted);
    }
}

#[test]
fn readback_checks_both_volume_and_mute_without_corrective_writes() {
    for unmute in [true, false] {
        let mut script = Script::default();
        script.pulse("speakers");
        let req = if unmute {
            script.push("pactl set-sink-mute speakers 0", Some(""));
            Request::Unmute { target: speaker(), seen: 97 }
        } else {
            script.push("pactl set-sink-volume speakers 99%", Some(""));
            Request::Levels { target: speaker(), volume: Some(99), mute: false }
        };
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("pactl --format=json list sinks", Some(&SINKS.replace("97%", "99%").replace("true", "false")));
        script.push("pactl get-default-sink", Some("speakers"));
        let (a, ok) = adjust_audio(&mut script.host(), &req);
        assert!(!ok && !a.unwrap().muted);
    }
}

const ALT: &str = "id 39, type PipeWire:Interface:Node\n * node.name = \"hdmi\"\n * media.class = \"Audio/Sink\"\n * object.serial = \"599\"";
fn wire_script(script: &mut Script, hdmi: bool) {
    let (id, current, other, other_id, expected) =
        if hdmi { (39, ALT, NODE, 38, "Volume: 0.10 [MUTED]") } else { (38, NODE, ALT, 39, "Volume: 0.33") };
    script.push("pactl get-default-sink", None);
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(current));
    script.push(&format!("wpctl get-volume {id}"), Some(expected));
    let list = format!(
        "Audio\n ├─ Sinks:\n │ {} 38. usb [vol: 0.33]\n │ {} 39. hdmi\n ├─ Sources:\n │ * 42. mic",
        if hdmi { "" } else { "*" },
        if hdmi { "*" } else { "" }
    );
    script.push("wpctl status -n", Some(&list));
    script.push(&format!("wpctl inspect {other_id}"), Some(other));
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(current));
}
#[test]
fn wire_switch_inspects_only_audio_sinks_and_reads_destination() {
    let mut script = Script::default();
    wire_script(&mut script, false);
    script.push("wpctl set-default 39", Some(""));
    wire_script(&mut script, true);
    let from = Target::Wire { id: 38, serial: 591, name: "usb".into() };
    let to = Target::Wire { id: 39, serial: 599, name: "hdmi".into() };
    let (a, ok) = adjust_audio(&mut script.host(), &Request::Switch { from, to });
    assert!(ok);
    let a = a.unwrap();
    assert_eq!(a.outputs.len(), 2);
    assert_eq!((a.volume, a.muted), (10, true));
}

#[test]
fn blocked_host_releases_the_ui_lock_and_shutdown_cancels_before_write() {
    use std::sync::mpsc;
    struct Slow {
        start: mpsc::Sender<()>,
        resume: mpsc::Receiver<()>,
        first: bool,
        script: Script,
    }
    impl host::Executor for Slow {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            if std::mem::take(&mut self.first) {
                self.start.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            self.script.command(tool, args)
        }
    }
    let mut script = Script::default();
    script.pulse("speakers");
    script.pulse("speakers");
    let (start, entered) = mpsc::channel();
    let (allow, resume) = mpsc::channel();
    let shared = Shared::default();
    shared.0.lock().unwrap().queued.audio = Some(Request::Unmute { target: speaker(), seen: 97 });
    let worker = shared.clone();
    let thread =
        std::thread::spawn(move || run(worker, host::Host { exec: Slow { start, resume, first: true, script } }));
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    {
        let mut state = shared.0.try_lock().expect("I/O must never hold the cache lock");
        let _ = state.cached();
        state.shutdown = true;
    }
    allow.send(()).unwrap();
    thread.join().unwrap();
}

#[test]
fn brightness_fallback_never_targets_an_unrelated_or_wildcard_device() {
    let mut script = Script::default();
    script.push("brightnessctl --class=backlight --device panel-1 set 4", Some(""));
    let mut host = script.host();
    assert!(!host.set_named_light(std::path::Path::new("backlight/panel*"), 4));
    assert!(!host.set_named_light(std::path::Path::new("backlight/-all"), 4));
    assert!(host.set_named_light(std::path::Path::new("backlight/panel-1"), 4));
    assert!(host.exec.0.is_empty());
}

#[test]
fn simulated_inventory_survives_failure_then_recovers_without_state_leak() {
    let mut script = Script::default();
    let list = "/usr/bin/ls -1 -- /sys/class/power_supply";
    let wifi = "/usr/bin/nmcli --wait 1 --colors no -t -f TYPE,STATE device status";
    let wifi_active = "/usr/bin/nmcli --wait 1 --colors no -t -f ACTIVE,SSID,SIGNAL dev wifi list --rescan no";
    let rfkill = "rfkill -n -o TYPE,SOFT,HARD";
    let bt_show = "bluetoothctl show";
    let first = "/usr/bin/cat /sys/class/power_supply/BAT0/uevent";
    let second = "/usr/bin/cat /sys/class/power_supply/battery/uevent";
    let data = "POWER_SUPPLY_TYPE=Battery\nPOWER_SUPPLY_CAPACITY=12\nPOWER_SUPPLY_STATUS=Not charging\n";
    script.push(list, Some("BAT0\nbattery\n"));
    script.push(first, None);
    script.push("/usr/bin/cat /sys/class/power_supply/BAT0/type", None);
    script.push(second, Some(data));
    script.push(wifi, Some("wifi:connected"));
    script.push(wifi_active, Some("yes:OdinNet:80\n"));
    script.push(bt_show, None);
    script.push(list, None);
    script.push(wifi, None);
    script.push(rfkill, None);
    script.push(bt_show, None);
    script.push(list, Some("battery\n"));
    script.push(second, Some(&data.replace("12", "70").replace("Not charging", "Charging")));
    script.push(wifi, Some("wifi:disconnected"));
    script.push(rfkill, Some("wlan unblocked unblocked\nbluetooth unblocked unblocked\n"));
    script.push(bt_show, Some("\tPowered: no\n"));
    use super::super::telemetry::{BluetoothPower, Wifi, WifiDetails};
    let mut state = State::default();
    // The production completion path remains under test. Also feed the same
    // raw fixture observations into the actual merge function on a fixed
    // clock so the early failure and original expiry assertions cannot depend
    // on how quickly the CI test process is scheduled.
    let mut timed = State::default();
    let origin = Instant::now();
    let mut worker = script.host();
    assert_eq!(state.cached().health.wifi, Wifi::Unknown);
    for (step, (pct, charging, raw_link, shown_link, bt)) in [
        (Some(12), false, Wifi::Connected, Wifi::Connected, BluetoothPower::Unknown),
        (None, false, Wifi::Unknown, Wifi::Connected, BluetoothPower::Unknown),
        (Some(70), true, Wifi::Disconnected, Wifi::Disconnected, BluetoothPower::Off),
    ].into_iter().enumerate() {
        state.queued.read_sysfs = true;
        let job = state.next();
        assert!(job.read_sysfs && !job.independent_health);
        let sample = worker.telemetry();
        let mut raw = SystemStatus::default();
        sample.apply(&mut raw);
        assert_eq!((raw.battery_percent, raw.battery_charging, raw.health.wifi), (pct, charging, raw_link));
        assert_eq!(raw.health.bluetooth.power, bt);
        assert!(raw.health.bluetooth.connected_devices.is_empty());
        if raw_link == Wifi::Connected {
            assert_eq!(raw.health.wifi_details.ssid.as_deref(), Some("OdinNet"));
            assert_eq!(raw.health.wifi_details.signal, Some(80));
        } else {
            assert_eq!(raw.health.wifi_details, WifiDetails::default());
        }

        // An Unknown sample is not an explicit disconnected receipt. It must
        // not manufacture or renew a connection; the existing successful
        // link can remain visible only until its own original 4s deadline.
        let at = origin + Duration::from_secs(step as u64);
        let prior = timed.wifi_observation;
        let mut fixed_report = Report {
            health: sample.clone(), network_generation: job.network_generation,
            health_sampled_at: Some(at), ..Default::default()
        };
        timed.merge_network(&job, &mut fixed_report, at);
        let status = timed.cached_at(at);
        assert_eq!((status.battery_percent, status.battery_charging, status.health.wifi), (pct, charging, shown_link));
        assert_eq!(status.health.bluetooth.power, bt);
        assert!(!status.controls.loading);
        let seen = timed.wifi_seen.expect("each actual attempt is timestamped");
        assert_eq!((seen.generation, seen.at), (job.network_generation, at));
        if raw_link == Wifi::Unknown {
            let original = prior.expect("first successful link observation");
            assert_eq!(original.at, origin);
            assert_ne!(seen, original);
            assert_eq!(timed.wifi_observation, Some(original), "failure does not renew the lease");
            assert_eq!(status.health.wifi_details.ssid.as_deref(), Some("OdinNet"));
            assert_eq!(status.health.wifi_details.signal, Some(80));
            let expiry = original.at + WIFI_LINK_VALID;
            let before = timed.cached_at(expiry - Duration::from_millis(1));
            assert_eq!(before.health.wifi, Wifi::Connected);
            assert_eq!(before.header_wifi_readback(), (Some(80), false));
            let expired = timed.cached_at(expiry);
            assert_eq!(expired.health.wifi, Wifi::Unknown);
            assert_eq!(expired.health.wifi_details, WifiDetails::default());
            assert_eq!(expired.header_wifi_readback(), (None, false));
            assert_eq!(expired.header_wifi_association(), (None, false));
            assert!(expired.controls.scoped_wifi_readback().is_none());
            assert!(expired.controls.wifi_toggle_target().is_none());
        } else {
            assert_eq!(timed.wifi_observation, Some(seen));
            if raw_link == Wifi::Disconnected {
                // Even within the original success lease, a real disconnect
                // immediately supersedes that old link and all AP details.
                assert!(at < origin + WIFI_LINK_VALID);
                assert_eq!(status.health.wifi_details, WifiDetails::default());
                assert_eq!(status.header_wifi_readback(), (None, true));
                assert_eq!(status.header_wifi_association(), (Some(false), false));
                assert!(status.controls.scoped_wifi_readback().is_none());
            }
        }

        let live_prior = state.wifi_observation;
        let live_at = Instant::now();
        state.complete(Report {
            health: sample, network_generation: job.network_generation,
            health_sampled_at: Some(live_at), ..Default::default()
        });
        let frame = Instant::now();
        let status = state.cached_at(frame);
        let expected_link = if raw_link == Wifi::Unknown {
            if live_prior.is_some_and(|old| old.wifi_fresh(frame)) { Wifi::Connected } else { Wifi::Unknown }
        } else if frame.checked_duration_since(live_at).is_some_and(|age| age < WIFI_LINK_VALID) {
            raw_link
        } else { Wifi::Unknown };
        assert_eq!((status.battery_percent, status.battery_charging, status.health.wifi), (pct, charging, expected_link));
        if raw_link == Wifi::Unknown {
            assert!(state.wifi_observation.is_none() || state.wifi_observation == live_prior,
                "the full completion path must never extend the failed observation");
        }
        if expected_link != Wifi::Connected {
            assert_eq!(status.health.wifi_details, WifiDetails::default());
        }
        assert!(!status.controls.loading);
    }
    assert!(worker.exec.0.is_empty());
}

#[test]
fn wake_rechecks_a_plausible_first_read_once_without_replaying_writes() {
    use super::super::telemetry::{Battery, Wifi};
    let monitor = SystemMonitor::default();
    for wifi in [Wifi::Disconnected, Wifi::Connecting, Wifi::Blocked, Wifi::Unavailable, Wifi::Unknown] {
        monitor.invalidate_status();
        let mut state = std::mem::take(&mut *monitor.shared.0.lock().unwrap());
        state.complete(Report::default()); // revoked worker
        assert_eq!(state.refresh.retry_after(Instant::now()), None);
        state.queued.read_sysfs = true;
        state.next();
        let mut report = Report::default();
        report.health.battery = Battery::Absent;
        report.health.wifi = wifi;
        state.complete(report);
        let start = state.refresh.last.unwrap();
        assert_eq!(state.refresh.retry_after(start), Some(Duration::from_secs(3)));
        state.refresh.finish(start + Duration::from_secs(1), false);
        assert_eq!(state.refresh.retry_after(start + Duration::from_secs(2)), Some(Duration::from_secs(1)));
        let due = start + Duration::from_secs(3);
        assert!(state.refresh.due(due));
        state.refresh.finish(due, true);
        assert_eq!(state.refresh.retry_after(due), None);
        assert!(!state.refresh.due(due + Duration::from_secs(14)));
        assert!(state.queued.empty() && state.active.empty());
    }
}

#[test]
fn status_invalidation_drops_sleep_time_snapshot_even_when_it_completes_late() {
    let monitor = SystemMonitor::default();
    {
        let mut state = monitor.shared.0.lock().unwrap();
        state.queued.read_sysfs = true;
        state.queued.read_clock = true;
        state.next();
    }
    monitor.invalidate_status();
    let mut state = monitor.shared.0.lock().unwrap();
    let mut report = Report::default();
    report.clock = Some((0, "23:59".into()));
    report.health.wifi = super::super::telemetry::Wifi::Connected;
    state.complete(report);
    assert_eq!(state.cached().health, Health::default());
    assert!(state.refresh.due(Instant::now()));
    assert!(state.report.clock.is_none());
}

#[test]
fn fallback_uses_only_fixed_files_and_discards_unusable_paths() {
    let mut script = Script::default();
    // A complete valid inventory is sorted before reading the bounded
    // fixed attributes; the controller battery remains excluded.
    script.push("/usr/bin/ls -1 -- /sys/class/power_supply", Some("pad\nBAT0\n"));
    for (name, field, value) in [
        ("BAT0", "uevent", Some("")),
        ("BAT0", "type", Some("Battery\n")),
        ("BAT0", "scope", Some("System")),
        ("BAT0", "present", Some("1")),
        ("BAT0", "capacity", Some("64")),
        ("BAT0", "status", Some("Not charging\n")),
        ("pad", "uevent", None),
        ("pad", "type", Some("Battery")),
        ("pad", "scope", Some("Device")),
    ] {
        script.push(&format!("/usr/bin/cat /sys/class/power_supply/{name}/{field}"), value);
    }
    script.push("/usr/bin/nmcli --wait 1 --colors no -t -f TYPE,STATE device status", None);
    script.push("rfkill -n -o TYPE,SOFT,HARD", None);
    script.push("bluetoothctl show", None);
    let mut worker = script.host();
    let mut status = SystemStatus::default();
    worker.telemetry().apply(&mut status);
    assert_eq!(status.battery_percent, Some(64));
    assert!(!status.battery_charging);
    assert_eq!(status.health.wifi, super::super::telemetry::Wifi::Unknown);
    assert!(worker.exec.0.is_empty());
}

#[test]
fn fallback_rejects_incomplete_or_unsafe_inventory_before_any_attribute_read() {
    use super::super::telemetry::{Battery, Wifi};

    // The original mixed listing is still tested. An unusable entry means
    // this is not a complete observation, even when other names are valid.
    for names in [
        "../bad\n..\n.\npad\nBAT0\n",
        "BAT0\n../bad\n",
        "pad\n.\n",
        "pad\n..\n",
        "BAT0\nBAT0\n",
    ] {
        let mut script = Script::default();
        script.push("/usr/bin/ls -1 -- /sys/class/power_supply", Some(names));
        // No cat of any entry, including BAT0 or pad. Script::command
        // requires the exact next command, and rejects every unexpected one.
        script.push("/usr/bin/nmcli --wait 1 --colors no -t -f TYPE,STATE device status", None);
        script.push("rfkill -n -o TYPE,SOFT,HARD", None);
        script.push("bluetoothctl show", None);
        let mut worker = script.host();
        let mut status = SystemStatus::default();
        status.battery_percent = Some(64);
        status.battery_charging = true;
        worker.telemetry().apply(&mut status);
        assert!(matches!(status.health.battery, Battery::Unknown));
        assert_eq!(status.battery_percent, None);
        assert!(!status.battery_charging);
        assert_eq!(status.health.wifi, Wifi::Unknown);
        assert!(worker.exec.0.is_empty());
    }
}

#[test]
fn clock_precedes_refresh_without_consuming_or_renewing_device_requests() {
    let mut state = State::default();
    let queued_at = Instant::now();
    state.queued = Job {
        read_clock: true,
        read_audio: true,
        read_sysfs: true,
        light: Some((panel(), 45)),
        queued_at: Some(queued_at),
        ..Default::default()
    };
    state.queued.levels(&speaker(), Some(55), false);
    let first = state.next();
    assert!(first.read_clock && !first.read_audio && !first.read_sysfs);
    assert!(first.audio.is_none() && first.light.is_none());
    assert!(!state.queued.empty() && !state.queued.read_clock);
    state.complete(Report { clock: Some((1440, "00:00".into())), ..Default::default() });
    assert_eq!(state.report.clock.as_ref().map(|c| c.1.as_str()), Some("00:00"));
    assert!(state.audio_at.is_none() && state.refresh.last.is_none());

    state.queued.levels(&speaker(), Some(60), true);
    let second = state.next();
    assert!(!second.read_clock && second.read_audio && second.read_sysfs);
    assert_eq!(second.queued_at, Some(queued_at));
    assert_eq!(second.light, Some((panel(), 45)));
    assert!(matches!(second.audio,
        Some(Request::Levels { target, volume: Some(60), mute: true }) if target == speaker()));
    state.complete(Report::default());
    assert!(state.audio_at.is_some() && state.refresh.last.is_some());
    assert_eq!(state.report.clock.as_ref().map(|c| c.0), Some(1440));
    assert!(state.active.empty() && state.queued.empty());
}

#[test]
fn suspend_revokes_both_write_slots_and_rejects_late_background_results() {
    use super::super::telemetry::Wifi;
    let old_report = || {
        let mut script = Script::default();
        script.pulse("speakers");
        Report {
            audio: script.host().audio(),
            audio_error: true,
            light: Some(Light { id: panel(), raw: 3, writable: true }),
            light_error: true,
            health: Health { wifi: Wifi::Connected, ..Default::default() },
            clock: Some((1439, "23:59".into())),
            ..Default::default()
        }
    };
    let monitor = SystemMonitor::default();
    {
        let mut state = monitor.shared.0.lock().unwrap();
        state.report = old_report();
        state.audio_at = Some(Instant::now());
        state.refresh.finish(Instant::now(), true);
        state.queued = Job {
            read_sysfs: true,
            read_audio: true,
            audio: Some(Request::Unmute { target: speaker(), seen: 97 }),
            light: Some((panel(), 35)),
            ..Default::default()
        };
        state.next();
        state.queued.read_clock = true;
        state.queued.audio = Some(Request::Switch { from: speaker(), to: phones() });
        state.queued.light = Some((panel(), 50));
    }
    monitor.invalidate_status();
    let mut state = std::mem::take(&mut *monitor.shared.0.lock().unwrap());
    assert!(state.active.empty() && state.queued.empty());
    // A fresh request may be queued before the old worker returns.
    state.queued = Job { read_audio: true, read_sysfs: true, ..Default::default() };
    state.complete(old_report());
    assert!(state.report.clock.is_none() && state.audio_at.is_none());
    assert!(state.refresh.last.is_none() && state.refresh.retry_after(Instant::now()).is_none());
    let cached = state.cached();
    assert!(cached.controls.loading && !cached.controls.switching);
    assert!(!cached.controls.audio_error && !cached.controls.light_error);
    assert!(!cached.controls.pending_audio && !cached.controls.pending_light);
    assert!(cached.controls.current.is_none() && cached.controls.light.is_none());
    assert!(!cached.can_set_volume && !cached.can_set_brightness);
    assert_eq!(cached.health, Health::default());

    let new = state.next();
    assert!(new.read_audio && new.read_sysfs && !new.read_clock);
    assert!(new.audio.is_none() && new.light.is_none());
    let mut script = Script::default();
    script.pulse("phones");
    state.complete(Report {
        audio: script.host().audio(),
        health: Health { wifi: Wifi::Disconnected, ..Default::default() },
        ..Default::default()
    });
    let cached = state.cached();
    assert_eq!(cached.controls.current.unwrap().target, phones());
    assert_eq!(cached.volume_percent, Some(12));
    assert_eq!(cached.health.wifi, Wifi::Disconnected);
    assert!(!cached.controls.loading);
}

#[test]
fn sleep_published_inside_preflight_revokes_writes_before_ui_consumption() {
    use crate::odin_resume::{Action, Input};

    struct Probe<F> {
        publish: F,
        writes: usize,
    }
    impl<F: Fn(Action)> Backend for Probe<F> {
        fn audio(&mut self) -> Option<Audio> {
            (self.publish)(Action::PrepareForSleep);
            Some(Audio {
                current: Output { target: speaker(), label: String::new() },
                outputs: Vec::new(),
                volume: 60,
                muted: true,
            })
        }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool {
            self.writes += 1;
            true
        }
        fn set_volume(&mut self, _: &Target, _: u8) -> bool { unreachable!() }
        fn select(&mut self, _: &Target) -> bool { unreachable!() }
        fn light(&mut self) -> Option<Light> { unreachable!() }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool { unreachable!() }
        fn telemetry(&mut self) -> Health { unreachable!() }
    }

    let mut monitor = SystemMonitor::default();
    monitor.started = true;
    let (input, publish) = Input::test_pair();
    monitor.bind_resume(input);
    let mut probe = Probe { publish, writes: 0 };
    let job = {
        let mut state = monitor.shared.0.lock().unwrap();
        state.queued.audio = Some(Request::Unmute { target: speaker(), seen: 60 });
        state.next()
    };
    let result = super::execute(&mut probe, &job, || monitor.shared.0.lock().unwrap().running());
    monitor.shared.0.lock().unwrap().complete(result);
    assert_eq!(probe.writes, 0);
    assert!(monitor.shared.0.lock().unwrap().report.audio.is_none());
    monitor.invalidate_status();
    monitor.refresh_now(None);
    assert!(monitor.shared.0.lock().unwrap().queued.empty());
    (probe.publish)(Action::Resume);
    monitor.invalidate_status();
    monitor.refresh_now(None);
    let mut state = monitor.shared.0.lock().unwrap();
    let job = state.next();
    assert!(job.read_audio && job.read_sysfs && job.audio.is_none() && job.light.is_none());
}

#[test]
fn invalidation_during_audio_preflight_cancels_the_detached_write() {
    use std::sync::mpsc;
    // The script accepts exactly two read-only probes. Any write fails the worker.
    struct PausedProbe {
        script: Script,
        pause: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
        finished: mpsc::Sender<()>,
    }
    impl host::Executor for PausedProbe {
        fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
            if let Some((entered, resume)) = self.pause.take() {
                entered.send(()).unwrap();
                resume.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            let result = self.script.command(tool, args);
            if self.script.0.is_empty() {
                self.finished.send(()).unwrap();
            }
            result
        }
    }
    let mut script = Script::default();
    script.pulse("speakers");
    script.pulse("phones");
    let (entered, blocked) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (finished, reads) = mpsc::channel();
    let exec = PausedProbe { script, pause: Some((entered, resume)), finished };
    let monitor = SystemMonitor::default();
    monitor.shared.0.lock().unwrap().queued.audio = Some(Request::Unmute { target: speaker(), seen: 97 });
    let shared = monitor.shared.clone();
    let worker = std::thread::spawn(move || run(shared, host::Host { exec }));
    blocked.recv_timeout(Duration::from_secs(2)).unwrap();
    monitor.invalidate_status();
    monitor.shared.0.lock().unwrap().queued.read_audio = true;
    release.send(()).unwrap();
    let done = reads.recv_timeout(Duration::from_secs(2));
    drop(monitor);
    worker.join().unwrap();
    done.expect("worker must continue with a fresh read after invalidation");
}

#[test]
fn observed_change_revokes_only_stale_audio_even_if_the_old_route_returns() {
    for failure in [false, true] {
        let mut script = Script::default();
        script.pulse("speakers");
        script.pulse("phones");
        script.pulse("speakers");
        let mut host = script.host();
        let mut s = State::default();
        s.report.audio = host.audio();
        s.queued.read_audio = true;
        s.next();
        s.queued.levels(&speaker(), Some(85), false);
        s.queued.light = Some((panel(), 40));
        let other = host.audio();
        s.complete(Report { audio: if failure { None } else { other }, ..Default::default() });
        assert!(s.report.audio_error);
        assert!(s.queued.audio.is_none());
        assert_eq!(s.queued.light.take(), Some((panel(), 40)));
        s.queued.read_audio = true;
        let report = execute(&mut host, &s.next());
        s.complete(report);
        assert_eq!(s.cached().volume_percent, Some(97));
        assert!(host.exec.0.is_empty());
    }
}

#[test]
fn disappearing_destination_cancels_switch_during_refresh() {
    let mut script = Script::default();
    script.pulse("speakers");
    let mut audio = script.host().audio().unwrap();
    audio.outputs.retain(|o| o.target != phones());
    let mut s = State::default();
    s.queued.read_audio = true;
    s.next();
    s.queued.audio = Some(Request::Switch { from: speaker(), to: phones() });
    s.complete(Report { audio: Some(audio), ..Default::default() });
    assert!(s.queued.audio.is_none());
    assert!(s.cached().controls.audio_error);
    assert!(!s.cached().controls.switching);
}

#[test]
fn failed_mute_cannot_turn_a_queued_volume_step_into_a_loud_write() {
    let mut script = Script::default();
    script.pulse("phones");
    script.pulse("phones");
    script.push("pactl set-sink-mute phones 1", None);
    script.pulse("phones");
    let mut host = script.host();
    let mut monitor = SystemMonitor::default();
    monitor.started = true; // Test owns the queue. Never start the live adapter.
    let audio = host.audio().unwrap();
    let current = audio.current.clone();
    monitor.shared.0.lock().unwrap().report.audio = Some(audio);
    let ctx = egui::Context::default();
    monitor.set_levels(&current, None, true, &ctx);
    let job = monitor.shared.0.lock().unwrap().next();
    monitor.set_levels(&current, Some(95), false, &ctx);
    let mut s = std::mem::take(&mut *monitor.shared.0.lock().unwrap());
    assert!(s.queued.audio.is_some());
    s.complete(execute(&mut host, &job));
    assert!(s.queued.audio.is_none());
    assert_eq!(s.cached().volume_percent, Some(12));
    assert!(s.cached().controls.audio_error);
    assert!(host.exec.0.is_empty());
}

#[test]
fn external_unmute_between_ui_and_preflight_must_not_raise_volume() {
    for changed_before_enqueue in [false, true] {
        let mut script = Script::default();
        script.pulse("speakers");
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("pactl --format=json list sinks", Some(&SINKS.replace("true", "false")));
        script.push("pactl get-default-sink", Some("speakers"));
        let mut host = script.host();
        let mut monitor = SystemMonitor::default();
        monitor.started = true;
        monitor.shared.0.lock().unwrap().report.audio = host.audio();
        let shown = monitor.snapshot(false, None);
        assert!(shown.volume_muted);
        {
            let mut s = monitor.shared.0.lock().unwrap();
            s.queued = Job::default();
            if changed_before_enqueue {
                s.report.audio.as_mut().unwrap().muted = false;
            }
        }
        monitor.set_levels(shown.controls.current.as_ref().unwrap(), Some(100), false, &egui::Context::default());
        let job = monitor.shared.0.lock().unwrap().next();
        let report = execute(&mut host, &job);
        assert!(report.audio_error);
        assert!(!report.audio.unwrap().muted);
        assert!(host.exec.0.is_empty());
    }
}

#[test]
fn same_sink_different_port_rejects_old_volume_and_unmute() {
    for volume in [false, true] {
        let mut script = Script::default();
        for port in ["analog-output-speaker", "analog-output-headphones"] {
            let json = SINKS.replace("\"index\":7", &format!("\"index\":7,\"active_port\":\"{port}\""));
            script.push("pactl get-default-sink", Some("speakers"));
            script.push("pactl --format=json list sinks", Some(&json));
            script.push("pactl get-default-sink", Some("speakers"));
        }
        let mut host = script.host();
        let target = host.audio().unwrap().current.target;
        let request = if volume {
            Request::Levels { target, volume: Some(100), mute: false }
        } else {
            Request::Unmute { target, seen: 97 }
        };
        let (read, ok) = adjust_audio(&mut host, &request);
        assert!(!ok);
        assert!(read.unwrap().muted);
        assert!(host.exec.0.is_empty());
    }
}

#[test]
fn text_pulse_does_not_mix_old_index_with_reconnected_device() {
    let mut script = Script::default();
    script.push("pactl get-default-sink", Some("phones"));
    script.push("pactl --format=json list sinks", None);
    script.push("pactl list short sinks", Some("7 phones"));
    script.push("pactl get-sink-volume phones", Some("Volume: mono: 12%"));
    script.push("pactl get-sink-mute phones", Some("Mute: no"));
    script.push("pactl list short sinks", Some("23 phones"));
    script.push("pactl get-default-sink", Some("phones"));
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", None);
    assert!(script.host().audio().is_none());
}

#[test]
fn ambiguous_non_default_sink_cannot_be_selected() {
    for entry in [r#"{"name":"phones","index":99}"#, r#"{"name":"other","index":9}"#] {
        let mut script = Script::default();
        let data = format!("{},{}]", SINKS.trim_end_matches(']'), entry);
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("pactl --format=json list sinks", Some(&data));
        script.push("pactl get-default-sink", Some("speakers"));
        script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", None);
        assert!(script.host().audio().is_none());
    }
    let mut script = Script::default();
    script.push("pactl get-default-sink", None);
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(NODE));
    script.push("wpctl get-volume 38", Some("Volume: 0.33"));
    script.push("wpctl status -n", Some("Audio\n Sinks:\n * 38. usb\n 38. hdmi\n Sources:"));
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(NODE));
    assert!(script.host().audio().unwrap().outputs.is_empty());
}
#[test]
fn new_output_switch_does_not_inherit_an_expired_read_timestamp() {
    let mut script = Script::default();
    script.pulse("speakers");
    script.pulse("speakers");
    script.push("pactl set-default-sink phones", Some(""));
    script.pulse("phones");
    let mut host = script.host();
    let audio = host.audio().unwrap();
    let mut monitor = SystemMonitor::default();
    monitor.started = true;
    {
        let mut s = monitor.shared.0.lock().unwrap();
        s.report.audio = Some(audio.clone());
        s.queued.read_audio = true;
        s.queued.queued_at = Some(Instant::now() - Duration::from_secs(3));
    }
    monitor.switch_output(&audio.current, &audio.outputs[1], &egui::Context::default());
    let job = monitor.shared.0.lock().unwrap().next();
    let report = execute(&mut host, &job);
    assert!(!report.audio_error);
    assert_eq!(report.audio.unwrap().current.target, phones());
    assert!(host.exec.0.is_empty());
}

#[test]
fn quantized_brightness_is_actual_even_while_another_value_is_pending() {
    let mut state = State::default();
    state.report.light = Some(Light { id: panel(), raw: 1, writable: true });
    state.queued.light = Some((panel(), 50));
    // Coarse requested 50% would quantize to 57%; only the sampled 14% is known.
    assert_eq!(state.cached().brightness_percent, Some(14));
    assert!(state.cached().controls.pending_light);
    assert!(!state.cached().can_set_brightness);
    state.next_fast();
    state.complete_fast(Report {
        light: Some(Light { id: panel(), raw: 1, writable: true }),
        light_error: true,
        ..Default::default()
    });
    assert_eq!(state.cached().brightness_percent, Some(14));
    assert!(state.cached().controls.light_error);
    assert!(!state.cached().controls.pending_light);

    // A passive probe cannot certify the failed request afterward.
    state.queued.read_levels = true;
    state.next_fast();
    state.complete_fast(Report {
        light: Some(Light { id: panel(), raw: 4, writable: true }),
        ..Default::default()
    });
    assert_eq!(state.cached().brightness_percent, Some(57));
    assert!(state.cached().controls.light_error);

    state.queued.light = Some((panel(), 30));
    state.next_fast();
    state.complete_fast(Report {
        light: Some(Light { id: panel(), raw: 2, writable: true }),
        ..Default::default()
    });
    assert_eq!(state.cached().brightness_percent, Some(29));
    assert!(!state.cached().controls.light_error);

    let mut script = Script::default();
    script.pulse("speakers");
    let audio = script.host().audio().unwrap();
    let mut monitor = SystemMonitor::default();
    monitor.started = true;
    {
        let mut s = monitor.shared.0.lock().unwrap();
        s.report.audio = Some(audio.clone());
        s.report.light = Some(Light { id: panel(), raw: 1, writable: true });
    }
    let ctx = egui::Context::default();
    let wrong_panel = Backlight { path: "other".into(), max: 7 };
    monitor.set_light(&wrong_panel, 50, &ctx);
    assert!(monitor.shared.0.lock().unwrap().report.light_error);

    let wrong_output = Output { target: phones(), label: "Headphones".into() };
    monitor.set_levels(&wrong_output, Some(40), false, &ctx);
    assert!(monitor.shared.0.lock().unwrap().report.audio_error);

    monitor.shared.0.lock().unwrap().report.audio_error = false;
    monitor.unmute(&audio.current, 10, &ctx);
    assert!(monitor.shared.0.lock().unwrap().report.audio_error);

    monitor.shared.0.lock().unwrap().report.audio_error = false;
    monitor.switch_output(&wrong_output, &audio.current, &ctx);
    assert!(monitor.shared.0.lock().unwrap().report.audio_error);
}

#[test]
fn audio_write_error_or_hotplug_drop_resyncs_and_schedules_bounded_recovery() {
    let mut script = Script::default();
    script.pulse("speakers");
    let audio = script.host().audio().unwrap();

    // A failed write (e.g. external mute flip) must discard stale queued volume steps.
    let mut s = State::default();
    s.report.audio = Some(audio.clone());
    s.queued.levels(&speaker(), Some(50), false);
    s.next();
    s.queued.levels(&speaker(), Some(55), false);
    let mut flipped = audio.clone();
    flipped.volume = 50;
    flipped.muted = false;
    s.complete(Report { audio: Some(flipped), audio_error: true, ..Default::default() });
    assert!(s.queued.audio.is_none());
    assert!(s.cached().controls.audio_error);
    assert_eq!(s.cached().volume_percent, Some(50));

    // Dropping from Some -> None (mid-hotplug) arms exactly one bounded fast recovery read.
    let mut monitor = SystemMonitor::default();
    monitor.started = true;
    {
        let mut st = monitor.shared.0.lock().unwrap();
        st.report.audio = Some(audio);
        st.queued.read_audio = true;
        st.next();
        st.complete(Report { audio: None, ..Default::default() });
        assert!(st.audio_retry.is_some());
        st.audio_retry = Some(Instant::now() - Duration::from_millis(1));
    }
    let _ = monitor.snapshot(true, None);
    {
        let mut st = monitor.shared.0.lock().unwrap();
        assert!(st.queued.read_audio);
        assert!(st.audio_retry.is_none());
        st.next();
        st.complete(Report { audio: None, ..Default::default() });
        // Second consecutive None must not create an idle retry loop.
        assert!(st.audio_retry.is_none());
    }
}

#[test]
fn pulse_multi_port_headphone_plug_unplug_and_wire_vanished_sink_fallback() {
    let plugged = r#"[{
        "name":"card0","index":4,"description":"Built-in Audio","mute":false,
        "volume":{"left":{"value_percent":"40%"}},
        "active_port":"[Out] Speaker",
        "ports":[
            {"name":"[Out] Speaker","description":"Speaker","availability":"unknown"},
            {"name":"[Out] Headphones","description":"Headphones","availability":"available"}
        ]
    }]"#;
    let switched = plugged
        .replace("\"active_port\":\"[Out] Speaker\"", "\"active_port\":\"[Out] Headphones\"")
        .replace("40%", "25%");
    let unplugged = plugged.replace("\"availability\":\"available\"", "\"availability\":\"not available\"");

    let mut script = Script::default();
    for data in [plugged, switched.as_str(), unplugged.as_str()] {
        script.push("pactl get-default-sink", Some("card0"));
        script.push("pactl --format=json list sinks", Some(data));
        script.push("pactl get-default-sink", Some("card0"));
        if data == plugged {
            script.push("pactl set-default-sink card0", Some(""));
            script.push("pactl set-sink-port card0 [Out] Headphones", Some(""));
        }
    }
    let mut host = script.host();
    let spk = Target::PulsePort { name: "card0".into(), index: 4, port: "[Out] Speaker".into() };
    let jack = Target::PulsePort { name: "card0".into(), index: 4, port: "[Out] Headphones".into() };
    let (after, ok) = adjust_audio(&mut host, &Request::Switch { from: spk.clone(), to: jack.clone() });
    assert!(ok);
    let after = after.unwrap();
    assert_eq!(after.current.target, jack);
    assert_eq!(after.outputs.len(), 2);
    assert_eq!(after.volume, 25);

    let fallback = host.audio().unwrap();
    assert_eq!(fallback.current.target, spk);
    assert_eq!(fallback.outputs.len(), 1);
    assert!(host.exec.0.is_empty());

    // Empty active_port falls back to Target::Pulse instead of dropping the audio snapshot.
    let mut script = Script::default();
    let empty_port = SINKS.replace("\"index\":7", "\"index\":7,\"active_port\":\"\"");
    script.push("pactl get-default-sink", Some("speakers"));
    script.push("pactl --format=json list sinks", Some(&empty_port));
    script.push("pactl get-default-sink", Some("speakers"));
    assert_eq!(script.host().audio().unwrap().current.target, speaker());

    // PipeWire skips a vanished non-default sink instead of discarding all verified choices.
    let mut script = Script::default();
    script.push("pactl get-default-sink", None);
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(NODE));
    script.push("wpctl get-volume 38", Some("Volume: 0.45"));
    script.push(
        "wpctl status -n",
        Some("Audio\n ├─ Sinks:\n │ * 38. usb\n │ 39. hdmi\n │ 40. jack\n ├─ Sources:"),
    );
    script.push("wpctl inspect 39", Some(ALT));
    script.push("wpctl inspect 40", None);
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(NODE));
    let audio = script.host().audio().unwrap();
    assert_eq!(audio.outputs.len(), 2);
    assert_eq!(audio.volume, 45);
}

#[test]
fn radio_readback_and_toggles_never_report_fake_success_on_failure_or_hard_block() {
    const TCP_IDLE: &str = "  sl  local_address rem_address   st\n   0: 00000000:0016 00000000:0000 0A\n";
    let rf_on = "wlan unblocked unblocked\nbluetooth unblocked unblocked\n";
    let rf_bt_off = "wlan unblocked unblocked\nbluetooth blocked unblocked\n";
    let rf_hard = "wlan unblocked blocked\nbluetooth unblocked unblocked\n";

    // Verified Bluetooth power off updates state; while pending, cached() never fakes the toggle.
    let mut script = Script::default();
    script.radios(Some(rf_on), Some("enabled\n"), Some("Controller AA\n\tPowered: yes\n"), Some(TCP_IDLE), Some(TCP_IDLE));
    script.push("bluetoothctl power off", Some(""));
    script.radios(Some(rf_bt_off), Some("enabled\n"), Some("Controller AA\n\tPowered: no\n"), Some(TCP_IDLE), Some(TCP_IDLE));
    let mut host = script.host();
    let mut state = State::default();
    state.report.radios = Some(Radios {
        wifi: RadioState::On,
        bluetooth: RadioState::On,
        airplane_mode: RadioState::Off,
        ssh_active: false,
    });
    state.queued.radio = Some(RadioRequest::Bluetooth(false));
    let pending = state.cached();
    assert!(pending.controls.pending_radio);
    assert_eq!(pending.controls.radios.bluetooth, RadioState::On);
    let report = execute(&mut host, &state.next());
    state.complete(report);
    let done = state.cached();
    assert!(!done.controls.pending_radio);
    assert_eq!(done.controls.radio_error, RadioError::None);
    assert_eq!(done.controls.radios.bluetooth, RadioState::Off);
    assert_eq!(done.controls.radios.airplane_mode, RadioState::Off);
    assert!(host.exec.0.is_empty());

    // Exit code 0 with unchanged readback must report Unconfirmed and keep real state.
    let mut script = Script::default();
    script.radios(Some(rf_on), Some("enabled\n"), Some("\tPowered: yes\n"), Some(TCP_IDLE), Some(TCP_IDLE));
    script.push("/usr/bin/nmcli --wait 2 --colors no radio wifi off", Some(""));
    script.radios(Some(rf_on), Some("enabled\n"), Some("\tPowered: yes\n"), Some(TCP_IDLE), Some(TCP_IDLE));
    let report = execute(&mut script.host(), &Job { radio: Some(RadioRequest::Wifi(false)), ..Default::default() });
    assert_eq!(report.radio_error, RadioError::Unconfirmed);
    assert_eq!(report.radios.unwrap().wifi, RadioState::On);

    // Hard-blocked Wi-Fi refuses software toggle with Unavailable without running commands.
    let mut script = Script::default();
    script.radios(Some(rf_hard), Some("disabled\n"), Some("\tPowered: yes\n"), Some(TCP_IDLE), Some(TCP_IDLE));
    let mut host = script.host();
    let report = execute(&mut host, &Job { radio: Some(RadioRequest::Wifi(true)), ..Default::default() });
    assert_eq!(report.radio_error, RadioError::Unavailable);
    assert_eq!(report.radios.unwrap().wifi, RadioState::Unavailable);
    assert!(host.exec.0.is_empty());

    // Missing tools report Unknown instead of fabricating Off/On.
    let mut script = Script::default();
    script.radios(None, None, None, None, None);
    let radios = script.host().radios();
    assert_eq!(radios, Radios::default());
}

#[test]
fn ssh_session_guard_blocks_wifi_off_and_airplane_on_without_disconnecting() {
    const TCP_LISTEN: &str = "  sl  local_address rem_address   st\n   0: 00000000:0016 00000000:0000 0A\n";
    const TCP_SSH: &str = "  sl  local_address rem_address   st\n   0: 0A000005:0016 0A000001:C350 01\n";
    const TCP6_SSH: &str =
        "  sl  local_address rem_address   st\n   0: 0000000000000000FFFF00000A000005:0016 0000000000000000FFFF00000A000001:C350 01\n";
    assert!(!host::proc_net_has_established_ssh(TCP_LISTEN));
    assert!(host::proc_net_has_established_ssh(TCP_SSH));
    assert!(host::proc_net_has_established_ssh(TCP6_SSH));
    assert!(!host::ssh_env_present(None, None, Some(std::ffi::OsStr::new(""))));
    assert!(host::ssh_env_present(Some(std::ffi::OsStr::new("10.0.0.1 50000 10.0.0.5 22")), None, None));

    let rf_on = "wlan unblocked unblocked\nbluetooth unblocked unblocked\n";
    for blocked_req in [RadioRequest::Wifi(false), RadioRequest::Airplane(true)] {
        let mut script = Script::default();
        script.radios(Some(rf_on), Some("enabled\n"), Some("\tPowered: yes\n"), Some(TCP_SSH), None);
        let mut host = script.host();
        let report = execute(&mut host, &Job { radio: Some(blocked_req), ..Default::default() });
        assert_eq!(report.radio_error, RadioError::SshSessionActive);
        let radios = report.radios.unwrap();
        assert!(radios.ssh_active);
        assert_eq!(radios.wifi, RadioState::On);
        assert_eq!(radios.airplane_mode, RadioState::Off);
        // No nmcli/rfkill/bluetoothctl disable command may be executed.
        assert!(host.exec.0.is_empty());
    }

    // Bluetooth off remains allowed while SSH is active over IPv6.
    let rf_bt_off = "wlan unblocked unblocked\nbluetooth blocked unblocked\n";
    let mut script = Script::default();
    script.radios(Some(rf_on), Some("enabled\n"), Some("\tPowered: yes\n"), Some(TCP_LISTEN), Some(TCP6_SSH));
    script.push("bluetoothctl power off", Some(""));
    script.radios(Some(rf_bt_off), Some("enabled\n"), Some("\tPowered: no\n"), Some(TCP_LISTEN), Some(TCP6_SSH));
    let mut host = script.host();
    let report = execute(&mut host, &Job { radio: Some(RadioRequest::Bluetooth(false)), ..Default::default() });
    assert_eq!(report.radio_error, RadioError::None);
    assert_eq!(report.radios.unwrap().bluetooth, RadioState::Off);
    assert!(host.exec.0.is_empty());

    // UI queue rejects Wi-Fi off / Airplane on immediately when ssh_active is cached.
    let mut monitor = SystemMonitor::default();
    monitor.started = true;
    monitor.shared.0.lock().unwrap().report.radios = Some(Radios {
        wifi: RadioState::On,
        bluetooth: RadioState::On,
        airplane_mode: RadioState::Off,
        ssh_active: true,
    });
    let ctx = egui::Context::default();
    monitor.set_wifi(false, &ctx);
    assert!(monitor.shared.0.lock().unwrap().queued.radio.is_none());
    assert_eq!(monitor.shared.0.lock().unwrap().report.radio_error, RadioError::SshSessionActive);

    monitor.shared.0.lock().unwrap().report.radio_error = RadioError::None;
    monitor.set_airplane_mode(true, &ctx);
    assert!(monitor.shared.0.lock().unwrap().queued.radio.is_none());
    assert_eq!(monitor.shared.0.lock().unwrap().report.radio_error, RadioError::SshSessionActive);
}

#[test]
fn telemetry_polling_handles_wifi_rfkill_bluetooth_qcom_and_reconnect_safely() {
    use super::super::telemetry::{BluetoothPower, Wifi};

    let list = "/usr/bin/ls -1 -- /sys/class/power_supply";
    let qcom_uevent = "/usr/bin/cat /sys/class/power_supply/qcom-battmgr-bat/uevent";
    let wifi_status = "/usr/bin/nmcli --wait 1 --colors no -t -f TYPE,STATE device status";
    let wifi_active = "/usr/bin/nmcli --wait 1 --colors no -t -f ACTIVE,SSID,SIGNAL dev wifi list --rescan no";
    let rfkill = "rfkill -n -o TYPE,SOFT,HARD";
    let bt_show = "bluetoothctl show";
    let bt_connected = "bluetoothctl devices Connected";

    let mut script = Script::default();

    // Poll 1: Connected Wi-Fi with SSID/signal, Bluetooth On with 2 peripherals,
    // and Qualcomm qcom-battmgr-bat Full with bogus wrapped POWER_NOW.
    script.push(list, Some("qcom-battmgr-bat\n"));
    script.push(
        qcom_uevent,
        Some(concat!(
            "POWER_SUPPLY_TYPE=Battery\n",
            "POWER_SUPPLY_PRESENT=1\n",
            "POWER_SUPPLY_STATUS=Full\n",
            "POWER_SUPPLY_CAPACITY=100\n",
            "POWER_SUPPLY_POWER_NOW=4294967295\n",
        )),
    );
    script.push(wifi_status, Some("wifi:connected\n"));
    script.push(wifi_active, Some("yes:Lab\\:5G:91\n"));
    script.push(bt_show, Some("Controller AA:BB:CC:DD:EE:FF\n\tPowered: yes\n"));
    script.push(
        bt_connected,
        Some("Device 11:22:33:44:55:66 DualSense\nDevice 22:33:44:55:66:77 AirPods\n"),
    );

    // Poll 2: Airplane mode (rfkill soft-blocked all) + bluetoothctl timeout (None).
    script.push(list, Some("qcom-battmgr-bat\n"));
    script.push(
        qcom_uevent,
        Some(concat!(
            "POWER_SUPPLY_TYPE=Battery\n",
            "POWER_SUPPLY_PRESENT=1\n",
            "POWER_SUPPLY_STATUS=Discharging\n",
            "POWER_SUPPLY_CAPACITY=97\n",
            "POWER_SUPPLY_POWER_NOW=9500000\n",
        )),
    );
    script.push(wifi_status, Some("wifi:unavailable\n"));
    script.push(rfkill, Some("wlan blocked unblocked\nbluetooth blocked unblocked\n"));
    script.push(bt_show, None);

    // Poll 3: Reconnect recovery (Wi-Fi reconnected, Bluetooth On, devices Connected timed out).
    script.push(list, Some("qcom-battmgr-bat\n"));
    script.push(
        qcom_uevent,
        Some(concat!(
            "POWER_SUPPLY_TYPE=Battery\n",
            "POWER_SUPPLY_PRESENT=1\n",
            "POWER_SUPPLY_STATUS=Charging\n",
            "POWER_SUPPLY_CAPACITY=98\n",
            "POWER_SUPPLY_POWER_NOW=14200000\n",
        )),
    );
    script.push(wifi_status, Some("wifi:connected\n"));
    script.push(wifi_active, Some("yes:Lab\\:5G:88\n"));
    script.push(bt_show, Some("Controller AA:BB:CC:DD:EE:FF\n\tPowered: yes\n"));
    script.push(bt_connected, None);

    let mut worker = script.host();
    let mut state = State::default();

    // Verify Poll 1: Full battery reports plugged green charging state while rejecting bogus wrapped POWER_NOW.
    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report { health: worker.telemetry(), ..Default::default() });
    let s1 = state.cached();
    assert_eq!(s1.battery_percent, Some(100));
    assert!(s1.battery_charging);
    assert!(!s1.battery_detail().contains(" W"));
    assert_eq!(s1.health.wifi, Wifi::Connected);
    assert_eq!(s1.health.wifi_details.ssid.as_deref(), Some("Lab:5G"));
    assert_eq!(s1.health.wifi_details.signal, Some(91));
    assert_eq!(s1.health.bluetooth.power, BluetoothPower::On);
    assert_eq!(s1.health.bluetooth.connected_devices, vec!["DualSense", "AirPods"]);

    // Verify Poll 2: airplane mode clears stale SSID/BT devices, rfkill fallback reports BT Off.
    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report { health: worker.telemetry(), ..Default::default() });
    let s2 = state.cached();
    assert_eq!(s2.battery_percent, Some(97));
    assert!(s2.battery_detail().contains("9.5 W"));
    assert_eq!(s2.health.wifi, Wifi::Blocked);
    assert!(s2.health.wifi_details.airplane_mode);
    assert!(s2.health.wifi_details.rfkill_blocked);
    assert_eq!(s2.health.wifi_details.ssid, None);
    assert_eq!(s2.health.bluetooth.power, BluetoothPower::Off);
    assert!(s2.health.bluetooth.connected_devices.is_empty());

    // Verify Poll 3: reconnect recovery restores Wi-Fi + charging; BT devices timeout degrades cleanly.
    state.queued.read_sysfs = true;
    state.next();
    state.complete(Report { health: worker.telemetry(), ..Default::default() });
    let s3 = state.cached();
    assert_eq!(s3.battery_percent, Some(98));
    assert!(s3.battery_charging);
    assert!(s3.battery_detail().contains("14.2 W"));
    assert_eq!(s3.health.wifi, Wifi::Connected);
    assert_eq!(s3.health.wifi_details.ssid.as_deref(), Some("Lab:5G"));
    assert_eq!(s3.health.wifi_details.signal, Some(88));
    assert!(!s3.health.wifi_details.airplane_mode);
    assert_eq!(s3.health.bluetooth.power, BluetoothPower::On);
    assert!(s3.health.bluetooth.connected_devices.is_empty());

    assert!(worker.exec.0.is_empty());
}

#[test]
fn pipewire_raw_sink_names_map_to_friendly_labels_and_mute_preserves_volume() {
    const SPK: &str = "id 41, type PipeWire:Interface:Node\n\
        * media.class = \"Audio/Sink\"\n\
        * node.name = \"alsa_output.platform-sound.HiFi__Speaker__sink\"\n\
        * node.description = \"alsa_output.platform-sound.HiFi__Speaker__sink\"\n\
        * object.serial = \"410\"\n";
    const HDMI: &str = "id 42, type PipeWire:Interface:Node\n\
        * media.class = \"Audio/Sink\"\n\
        * node.name = \"alsa_output.pci-0000_04_00.1.hdmi-stereo\"\n\
        * object.serial = \"420\"\n";

    let mut script = Script::default();
    script.push("pactl get-default-sink", None);
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));
    script.push("wpctl get-volume 41", Some("Volume: 0.68\n"));
    script.push(
        "wpctl status -n",
        Some("Audio\n ├─ Sinks:\n │ * 41. alsa_output.platform-sound.HiFi__Speaker__sink\n │ 42. alsa_output.pci-0000_04_00.1.hdmi-stereo\n ├─ Sources:"),
    );
    script.push("wpctl inspect 42", Some(HDMI));
    script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));

    let audio = script.host().audio().unwrap();
    assert!(matches!(audio.current.label.as_str(), "Built-in Speakers" | "内置扬声器"));
    assert_eq!(audio.outputs.len(), 2);
    assert_eq!(audio.outputs[1].label, "HDMI / DisplayPort");
    assert_eq!(audio.volume, 68);
    assert!(!audio.muted);

    // Mute and unmute preserve the exact prior 68% volume.
    let target = audio.current.target.clone();
    let mut mute_script = Script::default();
    for (vol_out, cmd, after_vol) in [
        ("Volume: 0.68\n", "wpctl set-mute 41 1", "Volume: 0.68 [MUTED]\n"),
        ("Volume: 0.68 [MUTED]\n", "wpctl set-mute 41 0", "Volume: 0.68\n"),
    ] {
        mute_script.push("pactl get-default-sink", None);
        mute_script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));
        mute_script.push("wpctl get-volume 41", Some(vol_out));
        mute_script.push("wpctl status -n", None);
        mute_script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));
        mute_script.push(cmd, Some(""));
        mute_script.push("pactl get-default-sink", None);
        mute_script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));
        mute_script.push("wpctl get-volume 41", Some(after_vol));
        mute_script.push("wpctl status -n", None);
        mute_script.push("wpctl inspect @DEFAULT_AUDIO_SINK@", Some(SPK));
    }
    let mut host = mute_script.host();
    let (muted_after, ok_mute) = adjust_audio(&mut host, &Request::Levels { target: target.clone(), volume: None, mute: true });
    assert!(ok_mute);
    let muted_after = muted_after.unwrap();
    assert!(muted_after.muted);
    assert_eq!(muted_after.volume, 68);

    let (unmuted_after, ok_unmute) = adjust_audio(&mut host, &Request::Unmute { target, seen: 68 });
    assert!(ok_unmute);
    let unmuted_after = unmuted_after.unwrap();
    assert!(!unmuted_after.muted);
    assert_eq!(unmuted_after.volume, 68);
    assert!(host.exec.0.is_empty());
}

#[test]
fn bluetooth_power_on_unblocks_rfkill_first_and_settles_with_bounded_retries() {
    const TCP_SSH: &str = "  sl  local_address rem_address   st\n   0: 0A000005:0016 0A000001:C350 01\n";
    let rf_bt_blocked = "wlan unblocked unblocked\nbluetooth blocked unblocked\n";
    let rf_unblocked = "wlan unblocked unblocked\nbluetooth unblocked unblocked\n";
    let bt_off = "Controller AA:BB:CC:DD:EE:FF (public)\n\tPowered: no\n";
    let bt_on_ansi = "\x1b[0;94mController AA:BB:CC:DD:EE:FF (public)\x1b[0m\n\t\x1b[1mPowered:\x1b[0m yes\n";

    // S02.07: Turning Bluetooth ON while soft-blocked & SSH-active must run
    // `rfkill unblock bluetooth` BEFORE `bluetoothctl power on` (strictly BT-only,
    // never touching wifi/all), then settle across transient `Powered: no` with up
    // to 2 `bluetoothctl power on` retries.
    let mut script = Script::default();
    script.radios(Some(rf_bt_blocked), Some("enabled\n"), Some(bt_off), Some(TCP_SSH), None);
    script.push("rfkill unblock bluetooth", Some(""));
    script.push("bluetoothctl power on", None);
    // Initial post-write readback still sees transient Powered: no.
    script.radios(Some(rf_unblocked), Some("enabled\n"), Some(bt_off), Some(TCP_SSH), None);
    // Settle poll 1: still Powered: no -> retry #1 fails -> readback still Powered: no.
    script.radios(Some(rf_unblocked), Some("enabled\n"), Some(bt_off), Some(TCP_SSH), None);
    script.push("bluetoothctl power on", None);
    script.radios(Some(rf_unblocked), Some("enabled\n"), Some(bt_off), Some(TCP_SSH), None);
    // Settle poll 2: still Powered: no -> retry #2 succeeds -> readback confirms Powered: yes (ANSI).
    script.radios(Some(rf_unblocked), Some("enabled\n"), Some(bt_off), Some(TCP_SSH), None);
    script.push("bluetoothctl power on", Some(""));
    script.radios(Some(rf_unblocked), Some("enabled\n"), Some(bt_on_ansi), Some(TCP_SSH), None);

    let mut host = script.host();
    let report = execute(&mut host, &Job { radio: Some(RadioRequest::Bluetooth(true)), ..Default::default() });
    assert_eq!(report.radio_error, RadioError::None);
    let radios = report.radios.unwrap();
    assert_eq!(radios.bluetooth, RadioState::On);
    assert_eq!(radios.wifi, RadioState::On);
    assert!(radios.ssh_active);
    assert!(host.exec.0.is_empty());
}

#[test]
fn bluetooth_write_timeout_ansi_strip_and_complete_job_health_mirror() {
    use super::super::telemetry::{Bluetooth, BluetoothPower};

    // BT write commands get 2500ms timeout; read-only probes and non-BT commands stay 900ms.
    assert_eq!(host::command_timeout("bluetoothctl", &["power", "on"]), Duration::from_millis(2500));
    assert_eq!(host::command_timeout("bluetoothctl", &["power", "off"]), Duration::from_millis(2500));
    assert_eq!(host::command_timeout("rfkill", &["unblock", "bluetooth"]), Duration::from_millis(2500));
    assert_eq!(host::command_timeout("rfkill", &["block", "bluetooth"]), Duration::from_millis(2500));
    assert_eq!(host::command_timeout("bluetoothctl", &["show"]), Duration::from_millis(900));
    assert_eq!(host::command_timeout("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"]), Duration::from_millis(900));
    assert_eq!(host::command_timeout("rfkill", &["block", "all"]), Duration::from_millis(900));
    assert_eq!(RADIO_FRESH_WINDOW, Duration::from_secs(4));
    assert_eq!(RADIO_JOB_DEADLINE, Duration::from_secs(5));

    // ANSI CSI stripping in parse_bluetoothctl_show.
    assert_eq!(
        host::parse_bluetoothctl_show("\x1b[0;94mController AA:BB\x1b[0m\n\t\x1b[1mPowered:\x1b[0m yes\n"),
        RadioState::On
    );
    assert_eq!(
        host::parse_bluetoothctl_show("\x1b[0;94mController AA:BB\x1b[0m\n\tPowered: \x1b[31mno\x1b[0m\n"),
        RadioState::Off
    );
    assert_eq!(
        host::parse_bluetoothctl_show("\x1b[0;91mNo default controller available\x1b[0m\n"),
        RadioState::Unavailable
    );

    // complete_job immediately mirrors radios.bluetooth into health.bluetooth so QAM never
    // stays stuck on stale 15s sysfs health.
    let mut state = State::default();
    state.report.health.bluetooth = Bluetooth {
        power: BluetoothPower::Off,
        connected_devices: Vec::new(),
    };
    state.queued.radio = Some(RadioRequest::Bluetooth(true));
    let _ = state.next();
    state.complete(Report {
        radios: Some(Radios {
            wifi: RadioState::On,
            bluetooth: RadioState::On,
            airplane_mode: RadioState::Off,
            ssh_active: true,
        }),
        radio_error: RadioError::None,
        ..Default::default()
    });
    let on_status = state.cached();
    assert_eq!(on_status.health.bluetooth.power, BluetoothPower::On);
    assert!(on_status.bluetooth_active());
    assert_eq!(on_status.bluetooth_toggle_target(), Some(false));

    // Turning Bluetooth off also clears stale connected_devices immediately.
    state.report.health.bluetooth.connected_devices = vec!["DualSense".into()];
    state.queued.radio = Some(RadioRequest::Bluetooth(false));
    let _ = state.next();
    state.complete(Report {
        radios: Some(Radios {
            wifi: RadioState::On,
            bluetooth: RadioState::Off,
            airplane_mode: RadioState::Off,
            ssh_active: true,
        }),
        radio_error: RadioError::None,
        ..Default::default()
    });
    let off_status = state.cached();
    assert_eq!(off_status.health.bluetooth.power, BluetoothPower::Off);
    assert!(off_status.health.bluetooth.connected_devices.is_empty());
    assert!(!off_status.bluetooth_active());
    assert_eq!(off_status.bluetooth_toggle_target(), Some(true));
}

#[test]
fn wifi_ssh_guard_blocks_switching_disconnecting_or_forgetting_active_wifi() {
    struct MockWifiBackend {
        ssh_active: bool,
        connects: usize,
        disconnects: usize,
        forgets: usize,
        scans: usize,
    }
    impl Backend for MockWifiBackend {
        fn audio(&mut self) -> Option<Audio> {
            None
        }
        fn set_volume(&mut self, _: &Target, _: u8) -> bool {
            false
        }
        fn set_mute(&mut self, _: &Target, _: bool) -> bool {
            false
        }
        fn select(&mut self, _: &Target) -> bool {
            false
        }
        fn light(&mut self) -> Option<Light> {
            None
        }
        fn set_light(&mut self, _: &Backlight, _: u32) -> bool {
            false
        }
        fn telemetry(&mut self) -> Health {
            Health::default()
        }
        fn radios(&mut self) -> Radios {
            Radios {
                wifi: RadioState::On,
                bluetooth: RadioState::On,
                airplane_mode: RadioState::Off,
                ssh_active: self.ssh_active,
            }
        }
        fn wifi_snapshot(&mut self, rescan: bool) -> WifiSnapshot {
            if rescan {
                self.scans += 1;
            }
            WifiSnapshot {
                networks: vec![],
                saved: vec![
                    super::super::net_diag::SavedWifiNetwork {
                        name: "ActiveNet".into(),
                        uuid: "550e8400-e29b-41d4-a716-446655440000".into(),
                        active: true,
                    },
                    super::super::net_diag::SavedWifiNetwork {
                        name: "InactiveNet".into(),
                        uuid: "6ba7b810-9dad-11d1-80b4-00c04fd430c8".into(),
                        active: false,
                    },
                ],
                detail: Some(super::super::net_diag::WifiConnectionDetail {
                    device: "wlan0".into(),
                    ssid: "ActiveNet".into(),
                    ip4_address: "192.168.1.50/24".into(),
                    gateway: "192.168.1.1".into(),
                    dns: vec!["1.1.1.1".into()],
                    ..Default::default()
                }),
                scan_device: None,
                scoped_details: None,
            }
        }
        fn wifi_connect(
            &mut self,
            _: &str,
            _: Option<&str>,
            _: super::super::net_diag::WifiSecurity,
            _: bool,
        ) -> Result<(), &'static str> {
            self.connects += 1;
            Ok(())
        }
        fn wifi_reconnect_saved(&mut self, _: &str) -> Result<(), &'static str> {
            self.connects += 1;
            Ok(())
        }
        fn wifi_forget_saved(&mut self, _: &str) -> Result<(), &'static str> {
            self.forgets += 1;
            Ok(())
        }
        fn wifi_disconnect(&mut self, _: &str) -> Result<(), &'static str> {
            self.disconnects += 1;
            Ok(())
        }
    }

    let mut host = MockWifiBackend {
        ssh_active: true,
        connects: 0,
        disconnects: 0,
        forgets: 0,
        scans: 0,
    };

    // Read-only scan is allowed under active SSH.
    let (_, _, err, _) = execute_wifi(&mut host, &WifiRequest::Scan, &|| true);
    assert_eq!(err, RadioError::None);
    assert_eq!(host.scans, 1);

    // Switching away, disconnecting, or forgetting the active profile is blocked.
    let (_, _, err, _) = execute_wifi(
        &mut host,
        &WifiRequest::Connect {
            ssid: "OtherNet".into(),
            psk: Some("Password123".into()),
            security: super::super::net_diag::WifiSecurity::Wpa2,
            hidden: false,
        },
        &|| true,
    );
    assert_eq!(err, RadioError::SshSessionActive);

    let (_, _, err, _) = execute_wifi(
        &mut host,
        &WifiRequest::ReconnectSaved {
            uuid: "6ba7b810-9dad-11d1-80b4-00c04fd430c8".into(),
        },
        &|| true,
    );
    assert_eq!(err, RadioError::SshSessionActive);

    let (_, _, err, _) = execute_wifi(&mut host, &WifiRequest::DisconnectActive, &|| true);
    assert_eq!(err, RadioError::SshSessionActive);

    let (_, _, err, _) = execute_wifi(
        &mut host,
        &WifiRequest::ForgetSaved {
            uuid: "550e8400-e29b-41d4-a716-446655440000".into(),
        },
        &|| true,
    );
    assert_eq!(err, RadioError::SshSessionActive);
    assert_eq!((host.connects, host.disconnects, host.forgets), (0, 0, 0));

    // Forgetting an inactive saved profile is safe even with SSH active.
    let (_, _, err, _) = execute_wifi(
        &mut host,
        &WifiRequest::ForgetSaved {
            uuid: "6ba7b810-9dad-11d1-80b4-00c04fd430c8".into(),
        },
        &|| true,
    );
    assert_eq!(err, RadioError::None);
    assert_eq!(host.forgets, 1);
}

#[test]
fn a_removed_source_cannot_be_retried_as_a_pulse_index() {
    let mut script = Script::default();
    script.push("wpctl status", Some("Audio\n  Sources:\n"));
    let mut host = script.host();
    assert!(!Backend::set_default_source(&mut host, "17"));
}

#[test]
fn a_named_source_write_is_not_a_confirmed_switch() {
    let mut script = Script::default();
    script.push("pactl set-default-source usb_mic", Some(""));
    script.push("pactl get-default-source", Some("internal_mic"));
    assert!(!Backend::set_default_source(&mut script.host(), "usb_mic"));
}

#[test]
fn w09_a1_mixer_snapshot_exposes_a_concrete_generation_for_writes() {
    let mut script = Script::default();
    script.push(
        "wpctl status",
        Some("Audio\n ├─ Sources:\n │  * 55. Built-in Mic [vol: 0.64]\n"),
    );
    script.push("wpctl inspect @DEFAULT_AUDIO_SOURCE@", Some(W09_SOURCE));
    script.push("wpctl get-volume 55", Some("Volume: 0.64\n"));
    script.push("wpctl inspect @DEFAULT_AUDIO_SOURCE@", Some(W09_SOURCE));
    script.push("pactl info", None);
    script.push("pactl list sink-inputs", Some(""));
    script.push("pactl list cards", Some(""));
    let mut host = script.host();
    let snap = Backend::mixer_snapshot(&mut host);
    assert_eq!(snap.mic_source_id.as_deref(), Some("wire:55:590:fixture_mic"));
    assert_eq!(snap.mic_target, Some(w09_target()));
    assert_eq!(snap.mic_volume_pct, Some(64));
    assert_eq!(snap.mic_muted, Some(false));
    assert!(host.exec.0.is_empty());
}

#[test]
fn w50_mic_concrete_read_precedes_optional_alias_and_rejects_ambiguous_or_monitor_sources() {
    // A synthetic source uses the same quoted decimal property/tree syntax as
    // the controller's redacted positive observation. No real source or samples.
    let source = "id 55, type PipeWire:Interface:Node\n * media.class = \"Audio/Source\"\n * object.serial = \"590\"\n * node.name = \"alsa_input.synthetic\"\n * node.description = \"Built-in Fixture\"\n * api.alsa.pcm.stream = \"capture\"\n device.id = \"8\"\n audio.channels = \"2\"";
    let mut script = Script::default();
    script.push("wpctl status", Some("Audio\n ├─ Sources:\n │  * 55. Fixture input\n"));
    script.push(W09_INSPECT, Some(source));
    script.push("wpctl get-volume 55", Some("Volume: 0.68 [MUTED]\n"));
    script.push(W09_INSPECT, Some(source));
    script.push("pactl info", None);
    script.push("pactl list sink-inputs", Some(""));
    script.push("pactl list cards", Some(""));
    let mut host = script.host();
    let snap = Backend::mixer_snapshot(&mut host);
    assert_eq!(snap.mic_source_id.as_deref(), Some("wire:55:590:alsa_input.synthetic"));
    assert_eq!((snap.mic_volume_pct, snap.mic_muted), (Some(68), Some(true)));
    assert!(snap.verified_mic_target().is_some());
    assert!(host.exec.0.is_empty(), "missing vol in the graph does not duplicate the concrete read");

    for status in [
        "Audio\n Sources:\n * 55. Fixture [vol: 0.64]\n * 56. Other [vol: 0.31]\n",
        "Audio\n Sinks:\n 55. Output [vol: 0.64]\n Sources:\n * 55. Fixture [vol: 0.64]\n",
    ] {
        let mut script = Script::default();
        script.push("wpctl status", Some(status));
        script.push(W09_INSPECT, Some(source));
        script.push("pactl info", None);
        script.push("pactl list sink-inputs", Some(""));
        script.push("pactl list cards", Some(""));
        let mut host = script.host();
        let snap = Backend::mixer_snapshot(&mut host);
        assert!(snap.verified_mic_target().is_none() && snap.mic_source_id.is_none());
        assert!(host.exec.0.is_empty(), "ambiguous graph cannot select a numeric target");
    }

    for invalid in [
        source.replace("alsa_input.synthetic", "alsa_input.synthetic.monitor"),
        source.replace("590", "0"),
        format!("{source}\n * object.serial = \"591\""),
        format!("{source}\n * stream.monitor = \"true\""),
        source.replace("capture", "playback"),
    ] {
        // Actual pre-write path: invalid identity must consume only inspect.
        let mut script = Script::default();
        script.push(W09_INSPECT, Some(&invalid));
        let mut host = script.host();
        let original = Target::Wire { id: 55, serial: 590, name: "alsa_input.synthetic".into() };
        assert!(!Backend::set_mic_gain(&mut host, &original, 40, &|| true));
        assert!(host.exec.0.is_empty(), "monitor/zero/ambiguous source cannot write");
    }
}

#[test]
fn mixer_snapshot_falls_back_to_wpctl_get_volume_and_pactl_or_none() {
    // 1. Default source in wpctl status without [vol:] falls back to `wpctl get-volume <id>`.
    let mut script = Script::default();
    script.push(
        "wpctl status",
        Some("Audio\n ├─ Sources:\n │  * 55. Built-in Mic\n"),
    );
    script.push("wpctl inspect @DEFAULT_AUDIO_SOURCE@", None);
    script.push("wpctl get-volume 55", Some("Volume: 0.82 [MUTED]\n"));
    script.push("pactl info", None);
    script.push("pactl list sink-inputs", Some(""));
    script.push("pactl list cards", Some(""));
    let mut host = script.host();
    let snap = Backend::mixer_snapshot(&mut host);
    assert_eq!(snap.mic_source_id.as_deref(), Some("55"));
    assert_eq!(snap.mic_volume_pct, Some(82));
    assert_eq!(snap.mic_muted, Some(true));
    assert!(host.exec.0.is_empty());

    // 2. No wpctl status/get-volume falls back to pactl @DEFAULT_SOURCE@.
    let mut pulse = Script::default();
    pulse.push("wpctl status", None);
    pulse.push("wpctl inspect @DEFAULT_AUDIO_SOURCE@", None);
    pulse.push("wpctl get-volume @DEFAULT_AUDIO_SOURCE@", None);
    pulse.push(
        "pactl get-source-volume @DEFAULT_SOURCE@",
        Some("Volume: mono: 32768 /  50% / -18.06 dB\n"),
    );
    pulse.push("pactl get-source-mute @DEFAULT_SOURCE@", Some("Mute: no\n"));
    pulse.push("pactl info", None);
    pulse.push("pactl list sink-inputs", Some(""));
    pulse.push("pactl list cards", Some(""));
    let mut host = pulse.host();
    let snap = Backend::mixer_snapshot(&mut host);
    assert_eq!(snap.mic_source_id.as_deref(), Some("@DEFAULT_SOURCE@"));
    assert_eq!(snap.mic_volume_pct, Some(50));
    assert_eq!(snap.mic_muted, Some(false));
    assert!(host.exec.0.is_empty());

    // 3. Unavailable hardware returns None (never invents 77).
    let mut none = Script::default();
    none.push("wpctl status", None);
    none.push("wpctl inspect @DEFAULT_AUDIO_SOURCE@", None);
    none.push("wpctl get-volume @DEFAULT_AUDIO_SOURCE@", None);
    none.push("pactl get-source-volume @DEFAULT_SOURCE@", None);
    none.push("pactl info", None);
    none.push("pactl list sink-inputs", None);
    none.push("pactl list cards", None);
    let mut host = none.host();
    let snap = Backend::mixer_snapshot(&mut host);
    assert_eq!(snap.mic_source_id, None);
    assert_eq!(snap.mic_volume_pct, None);
    assert_eq!(snap.mic_muted, None);
    assert!(host.exec.0.is_empty());
}


const W09_SOURCE: &str = "id 55, type PipeWire:Interface:Node\n * node.name = \"fixture_mic\"\n * media.class = \"Audio/Source\"\n * object.serial = \"590\"";
const W09_DEVICE_PATH: &str = "/org/freedesktop/NetworkManager/Devices/7";
const W09_BSSID: &str = "02:00:00:00:00:01";
const W09_OTHER_BSSID: &str = "02:00:00:00:00:02";
const W09_INSPECT: &str = "wpctl inspect @DEFAULT_AUDIO_SOURCE@";
const W09_WIFI_OBJECT: &str = "/usr/bin/nmcli --wait 2 --colors no -g GENERAL.DBUS-PATH device show wlan0";

fn w09_target() -> Target {
    Target::Wire { id: 55, serial: 590, name: "fixture_mic".into() }
}

#[test]
fn w09_a1_gain_never_unmutes_even_from_zero() {
    for (pct, before, after) in [(45, "0.00", "0.45"), (0, "0.45", "0.00")] {
        let mut script = Script::default();
        script.push(W09_INSPECT, Some(W09_SOURCE));
        script.push("wpctl get-volume 55", Some(&format!("Volume: {before} [MUTED]\n")));
        script.push(W09_INSPECT, Some(W09_SOURCE));
        script.push(&format!("wpctl set-volume 55 {pct}%"), Some(""));
        script.push("wpctl get-volume 55", Some(&format!("Volume: {after} [MUTED]\n")));
        script.push(W09_INSPECT, Some(W09_SOURCE));
        let mut h = script.host();
        assert!(Backend::set_mic_gain(&mut h, &w09_target(), pct, &|| true));
        assert!(h.exec.0.is_empty(), "gain issued an extra command");
    }
}

#[test]
fn w09_a1_explicit_unmute_checks_identity_before_and_after() {
    let mut script = Script::default();
    script.push(W09_INSPECT, Some(W09_SOURCE));
    script.push("wpctl get-volume 55", Some("Volume: 0.55 [MUTED]\n"));
    script.push(W09_INSPECT, Some(W09_SOURCE));
    script.push("wpctl set-mute 55 0", Some(""));
    script.push("wpctl get-volume 55", Some("Volume: 0.55\n"));
    script.push(W09_INSPECT, Some(W09_SOURCE));
    let mut h = script.host();
    assert!(Backend::set_mic_mute(&mut h, &w09_target(), false, &|| true));
    assert!(h.exec.0.is_empty());

    let mut script = Script::default();
    script.push(W09_INSPECT, Some(W09_SOURCE));
    script.push("wpctl get-volume 55", Some("Volume: 0.55 [MUTED]\n"));
    script.push(W09_INSPECT, Some(&W09_SOURCE.replace("590", "591")));
    let mut h = script.host();
    assert!(!Backend::set_mic_mute(&mut h, &w09_target(), false, &|| true));
    assert!(h.exec.0.is_empty(), "an identity change must not write");
}

fn w09_dev() -> WifiScanDevice { WifiScanDevice { name: "wlan0".into(), object: W09_DEVICE_PATH.into() } }
fn w09_ap(bssid: &str, in_use: bool) -> WifiNetwork {
    WifiNetwork { ssid: "fixture".into(), bssid: bssid.into(), signal: Some(70),
        band: super::super::net_diag::WifiBand::Ghz5, security: WifiSecurity::Open,
        in_use, saved: false, saved_uuid: None }
}

#[test]
fn w09_a1_wifi_exact_ap_rejects_changed_device_duplicate_and_wrong_active_bssid() {
    let ap = WifiAp { device: w09_dev(), bssid: W09_BSSID.into(), ssid: "fixture".into(),
        security: WifiSecurity::Open, saved_uuid: None };
    let mut scan = WifiSnapshot { scan_device: Some(w09_dev()),
        networks: vec![w09_ap(W09_BSSID, false), w09_ap(W09_OTHER_BSSID, true)], ..Default::default() };
    assert_eq!(ap.matches(&scan), Some(false), "equal SSID is not the requested active BSSID");
    scan.networks[1].in_use = false;
    scan.networks[0].in_use = true;
    assert_eq!(ap.matches(&scan), Some(true));
    assert!(!ap.readback_confirmed(&scan));
    scan.detail = Some(WifiConnectionDetail { device: "wlan0".into(), ..Default::default() });
    assert!(ap.readback_confirmed(&scan));
    let mut reordered = scan.clone();
    reordered.networks.reverse();
    reordered.networks[0].signal = Some(25);
    assert!(scan.same_scan(&reordered));
    scan.scan_device.as_mut().unwrap().object.push('8');
    assert_eq!(ap.matches(&scan), None);
    assert!(!scan.same_scan(&reordered));
    scan.scan_device = Some(w09_dev());
    scan.networks.push(w09_ap(W09_BSSID, false));
    assert_eq!(ap.matches(&scan), None);
}

#[test]
fn w09_a1_open_wifi_argv_targets_bssid_and_never_names_the_ssid() {
    let ap = WifiAp { device: w09_dev(), bssid: W09_BSSID.into(), ssid: "fixture".into(),
        security: WifiSecurity::Open, saved_uuid: None };
    let mut script = Script::default();
    script.push(W09_WIFI_OBJECT, Some(W09_DEVICE_PATH));
    script.push("/usr/bin/nmcli --wait 15 --colors no device wifi connect 02:00:00:00:00:01 ifname wlan0", Some(""));
    let mut h = script.host();
    assert_eq!(Backend::wifi_connect_ap(&mut h, &ap, None, &|| true), Ok(()));
    assert!(h.exec.0.is_empty());
    let mut other_generation = Script::default();
    other_generation.push(W09_WIFI_OBJECT, Some("/org/freedesktop/NetworkManager/Devices/8"));
    let mut h = other_generation.host();
    assert!(Backend::wifi_connect_ap(&mut h, &ap, None, &|| true).is_err());
    assert!(h.exec.0.is_empty());
}

#[test]
fn w09_a1_saved_wifi_profile_label_cannot_substitute_for_real_ssid() {
    let ap = WifiAp { device: w09_dev(), bssid: W09_BSSID.into(), ssid: "fixture".into(),
        security: WifiSecurity::Open, saved_uuid: Some("550e8400-e29b-41d4-a716-446655440000".into()) };
    let mut script = Script::default();
    script.push(W09_WIFI_OBJECT, Some(W09_DEVICE_PATH));
    script.push("/usr/bin/nmcli --wait 2 --colors no --escape no -g 802-11-wireless.ssid connection show uuid 550e8400-e29b-41d4-a716-446655440000", Some("different\n"));
    let mut h = script.host();
    assert!(Backend::wifi_connect_ap(&mut h, &ap, None, &|| true).is_err());
    assert!(h.exec.0.is_empty());
}

const W11_NM_OWNER_QUERY: &str = "/usr/bin/busctl --system --no-pager call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus GetNameOwner s org.freedesktop.NetworkManager";
const W11_DETAIL_QUERY: &str = "/usr/bin/nmcli --wait 2 --colors no -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH,GENERAL.CONNECTION,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS,IP6.DNS device show";
const W11_IDENTITY_QUERY: &str = "/usr/bin/nmcli --wait 2 --colors no -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.DBUS-PATH,GENERAL.CON-PATH device show";
const W11_IDENTITY: &str = concat!(
    "GENERAL.DEVICE:wlan0\n", "GENERAL.TYPE:wifi\n", "GENERAL.STATE:100 (connected)\n",
    "GENERAL.DBUS-PATH:/org/freedesktop/NetworkManager/Devices/6\n",
    "GENERAL.CON-PATH:/org/freedesktop/NetworkManager/ActiveConnection/9\n",
);

fn w11_network_script(after: &str, final_owner: Option<&str>, mode: Option<&str>) -> Script {
    let mut script = Script::default();
    let details = format!("{W11_IDENTITY}GENERAL.CONNECTION:Example Profile\nIP4.ADDRESS[1]:192.0.2.17/24\nIP4.GATEWAY:192.0.2.1\nIP4.DNS[1]:192.0.2.53\n");
    script.push(W11_NM_OWNER_QUERY, Some("s \":1.31\"\n"));
    script.push(W11_DETAIL_QUERY, Some(&details));
    script.push(
        "/usr/bin/busctl --system --no-pager get-property :1.31 /org/freedesktop/NetworkManager/ActiveConnection/9 org.freedesktop.NetworkManager.Connection.Active Uuid",
        Some("s \"550e8400-e29b-41d4-a716-446655440000\"\n"),
    );
    script.push("/usr/bin/nmcli --wait 2 --colors no -g proxy.method connection show uuid 550e8400-e29b-41d4-a716-446655440000", mode);
    script.push(W11_IDENTITY_QUERY, Some(after));
    if after == W11_IDENTITY { script.push(W11_NM_OWNER_QUERY, final_owner); }
    script
}

#[test]
fn w11_network_detail_and_proxy_only_use_same_live_activation() {
    use super::super::net_diag::HttpProxyState;
    for (read, expected) in [
        (Some("0 (none)"), HttpProxyState::NotConfigured),
        (Some("1 (auto)"), HttpProxyState::Automatic),
        (None, HttpProxyState::Unknown),
        (Some("http://fixture:secret@example.invalid"), HttpProxyState::Unknown),
    ] {
        let mut host = w11_network_script(W11_IDENTITY, Some("s \":1.31\"\n"), read).host();
        let (_, scoped) = host.read_scoped_wifi_details();
        let (receipt, _) = scoped.expect("fresh identity");
        assert_eq!(receipt.proxy, expected);
        assert_eq!(receipt.detail.ip4_address, "192.0.2.17/24");
        assert_eq!(receipt.detail.gateway, "192.0.2.1");
        assert!(receipt.detail.ssid.is_empty(), "never project the profile name");
        assert!(host.exec.0.is_empty());
    }
}

#[test]
fn w11_network_service_restart_reconnect_and_duplicate_retire_previous_readback() {
    for (identity, owner) in [
        (W11_IDENTITY.to_owned(), Some("s \":1.32\"\n")),
        (W11_IDENTITY.replace("ActiveConnection/9", "ActiveConnection/10"), None),
        (W11_IDENTITY.replace("Devices/6", "Devices/12"), None),
        (W11_IDENTITY.replace("GENERAL.STATE:100 (connected)", "GENERAL.STATE:30 (disconnected)"), None),
        (format!("{W11_IDENTITY}{}", W11_IDENTITY.replace("wlan0", "wlan1")), None),
    ] {
        let mut host = w11_network_script(&identity, owner, Some("1 (auto)")).host();
        let (_, scoped) = host.read_scoped_wifi_details();
        assert!(scoped.is_none());
        assert!(host.exec.0.is_empty());
    }
}

#[test]
fn w11_network_control_retains_only_fresh_connected_non_busy_receipt() {
    use super::super::net_diag::HttpProxyState;
    use super::super::telemetry::Wifi;
    let mut s = State::default();
    s.report.health.wifi = Wifi::Connected;
    let proven = WifiNetworkDetails {
        detail: WifiConnectionDetail { device: "wlan0".into(), ip4_address: "192.0.2.17/24".into(), ..Default::default() },
        proxy: HttpProxyState::Automatic,
    };
    s.report.wifi = Some(WifiSnapshot { scoped_details: Some((proven, Instant::now())), ..Default::default() });
    assert!(s.cached().controls.wifi_network_details().is_some());
    s.queued.wifi = Some(WifiRequest::DisconnectActive);
    assert!(s.cached().controls.wifi_network_details().is_none());
    s.queued.wifi = None;
    s.report.wifi.as_mut().unwrap().scoped_details.as_mut().unwrap().1 -= WIFI_DETAIL_VALID;
    assert!(s.cached().controls.wifi_network_details().is_none());
    s.report.wifi.as_mut().unwrap().scoped_details.as_mut().unwrap().1 = Instant::now();
    s.queued.read_sysfs = true;
    s.next_slow();
    s.complete(Report { health: Health { wifi: Wifi::Disconnected, ..Default::default() }, ..Default::default() });
    assert!(s.report.wifi.as_ref().unwrap().scoped_details.is_none());
    assert!(!s.queued.read_wifi && s.queued.wifi.is_none());
}

#[test]
fn w15_qam_endpoint_accessors_require_concrete_current_publications() {
    let target = w09_target();
    let mut published = super::Controls {
        current: Some(super::Output { target: target.clone(), label: "fixture".into() }),
        mic_source_id: Some("@DEFAULT_SOURCE@".into()),
        ..Default::default()
    };
    assert_eq!(published.qam_audio_endpoint(), Some(&target));
    assert_eq!(published.qam_microphone_target(), None);
    published.mic_endpoint = Some(target.clone());
    assert_eq!(published.qam_microphone_target(), None, "the alias itself never attests a concrete source");
    published.mic_source_id = Some("wire:55:590:fixture_mic".into());
    assert_eq!(published.qam_microphone_target(), Some(&target));
    published.switching = true;
    assert_eq!(published.qam_audio_endpoint(), None);
    assert_eq!(published.qam_microphone_target(), None);
}


fn w16_mic(serial: u64, gain: Option<u8>, muted: Option<bool>) -> MixerSnapshot {
    MixerSnapshot {
        mic_target: Some(Target::Wire { id: 17, serial, name: "synthetic-mic".into() }),
        mic_source_id: Some(format!("wire:17:{serial}:synthetic-mic")),
        mic_volume_pct: gain,
        mic_muted: muted,
        ..Default::default()
    }
}

fn w16_owner(login: u64) -> AudioScope {
    AudioScope { account: 1, login, playing: None, playing_revision: 0 }
}

fn w16_monitor(now: Instant, mic: MixerSnapshot) -> SystemMonitor {
    let mut monitor = SystemMonitor::default();
    monitor.started = true; // no workers; the test drives the reducer and fake backend.
    monitor.publish_qam_audio_scope(Some(w16_owner(1)));
    {
        let mut state = monitor.shared.0.lock().unwrap();
        state.mixer_at = Some(now);
        state.refresh.last = Some(now);
        state.report.mixer = Some(mic);
    }
    monitor
}

#[test]
fn w52_qam_mic_absence_requires_fresh_complete_same_route_observation() {
    let now = Instant::now();
    let mut state = State::default();
    state.refresh.last = Some(now);
    state.queued.read_mixer = true;
    let pending = state.cached_at(now);
    assert!(pending.controls.qam_microphone_read_pending());
    assert!(!pending.controls.qam_microphone_confirmed_absent() && !pending.can_set_mic);
    assert!(pending.controls.qam_microphone_readback().is_none());

    state.queued.read_mixer = false;
    state.mixer_at = Some(now);
    state.report.mixer = Some(MixerSnapshot::default());
    let unknown = state.cached_at(now);
    assert!(!unknown.controls.qam_microphone_read_pending());
    assert!(!unknown.controls.qam_microphone_confirmed_absent() && !unknown.can_set_mic);

    let absent = MixerSnapshot { observed_no_mic_source: true, ..Default::default() };
    state.report.mixer = Some(absent.clone());
    assert!(state.cached_at(now).controls.qam_microphone_confirmed_absent());
    state.queued.read_mixer = true; // a still-fresh proof survives passive refresh
    assert!(state.cached_at(now).controls.qam_microphone_confirmed_absent());
    assert!(!state.cached_at(now + MIXER_SAMPLE_VALID).controls.qam_microphone_confirmed_absent());
    state.queued.read_mixer = false;

    let later = now + Duration::from_millis(1);
    state.qam_mic_absence_floor = Some(later);
    assert!(!state.cached_at(later).controls.qam_microphone_confirmed_absent());
    state.mixer_at = Some(later);
    assert!(state.cached_at(later).controls.qam_microphone_confirmed_absent());
    state.mixer_publish_floor = Some(later + Duration::from_millis(1));
    assert!(!state.cached_at(later).controls.qam_microphone_confirmed_absent());

    let newer = later + Duration::from_millis(2);
    state.mixer_at = Some(newer);
    let mut contradictory = w16_mic(42, Some(0), Some(false));
    contradictory.observed_no_mic_source = true;
    state.report.mixer = Some(contradictory);
    let actual = state.cached_at(newer);
    assert!(!actual.controls.qam_microphone_confirmed_absent());
    assert_eq!(actual.controls.qam_observed_microphone_gain(), Some(0));
    assert!(actual.can_set_mic);
    let alias = MixerSnapshot { observed_no_mic_source: true,
        mic_source_id: Some("@DEFAULT_SOURCE@".into()), ..Default::default() };
    state.report.mixer = Some(alias);
    let unknown = state.cached_at(newer);
    assert!(!unknown.controls.qam_microphone_confirmed_absent());
    assert!(unknown.controls.qam_microphone_readback().is_none() && !unknown.can_set_mic);
    state.report.mixer = Some(absent);
    assert!(!state.cached_at(later).controls.qam_microphone_confirmed_absent(),
        "future observation cannot prove absence");
    state.unavailable = true;
    assert!(!state.cached_at(newer).controls.qam_microphone_confirmed_absent());
}

#[test]
fn w50_settings_mic_read_recheck_uses_original_age_and_never_overlaps_active_mixer() {
    let now = Instant::now();
    let mut state = State::default();
    assert_eq!(state.queue_settings_mixer(now, None), SETTINGS_MIXER_RECHECK);
    assert!(state.queued.read_mixer);
    assert_eq!(state.queue_settings_mixer(now, None), SETTINGS_MIXER_RECHECK);
    assert!(state.mixer_at.is_none());
    state.queued.read_mixer = false;
    state.active.read_mixer = true;
    assert_eq!(state.queue_settings_mixer(now, None), SETTINGS_MIXER_RECHECK);
    assert!(!state.queued.read_mixer);
    state.active.read_mixer = false;
    let job = Job { read_mixer: true, ..Default::default() };
    state.complete_mixer(&job, None, Some(MixerSnapshot::default()), Some(now), None);
    assert_eq!(state.queue_settings_mixer(now + Duration::from_millis(500), None), Duration::from_millis(1500));
    assert!(!state.queued.read_mixer);
    assert_eq!(state.queue_settings_mixer(now + SETTINGS_MIXER_RECHECK, None), SETTINGS_MIXER_RECHECK);
    assert!(state.queued.read_mixer);
    assert_eq!(state.mixer_at, Some(now), "requesting repaint never renews an observation");
    assert!(state.fresh_mixer_sample(now + MIXER_SAMPLE_VALID).is_none());
}

#[test]
fn w52_new_default_input_rechecks_once_without_promoting_the_settings_graph() {
    use super::audio_mixer::{SettingsAudioKind, SettingsAudioNode, SettingsAudioServer, SettingsAudioTarget};
    let start = Instant::now();
    let graph_at = start + Duration::from_millis(30);
    let now = graph_at + Duration::from_millis(10);
    let mut state = State::default();
    state.refresh.last = Some(start);
    let job = Job { read_mixer: true, ..Default::default() };
    state.complete_mixer(&job, None, Some(w16_mic(40, Some(35), Some(true))), Some(start), None);
    let mut input = SettingsAudioNode {
        target: SettingsAudioTarget { server: SettingsAudioServer { cookie: 7, socket_device: 1, socket_inode: 2 },
            kind: SettingsAudioKind::Input, index: 999, serial: 40, name: "synthetic-mic".into() },
        label: "Fixture".into(), volume: Some(73), mute: Some(false), is_default: true,
        active_profile: None, profiles: Vec::new(),
    };
    // Same identity, even with a different Pulse index and levels, stays on cadence.
    state.queue_settings_mixer(now, Some((graph_at, &input)));
    assert!(!state.queued.read_mixer);
    input.target.serial = 41;
    for at in [start, now + Duration::from_millis(1)] {
        state.queue_settings_mixer(now, Some((at, &input)));
        assert!(!state.queued.read_mixer);
    }
    for case in 0..4 {
        let mut invalid = input.clone();
        match case {
            0 => invalid.target.kind = SettingsAudioKind::Output,
            1 => invalid.target.serial = 0,
            2 => invalid.target.name.push_str(".monitor"),
            _ => invalid.is_default = false,
        }
        state.queue_settings_mixer(now, Some((graph_at, &invalid)));
        assert!(!state.queued.read_mixer);
    }
    state.queue_settings_mixer(now, Some((graph_at, &input)));
    assert!(state.queued.read_mixer && state.queued.passive_read());
    assert_eq!(state.mixer_at, Some(start));
    let before = state.cached_at(now).controls;
    assert!(!before.settings_mic_source_matches(&input));
    assert_eq!((before.mic_volume_pct, before.mic_muted), (Some(35), Some(true)));
    let (_, audio, light) = state.next_slow();
    state.queue_settings_mixer(now, Some((graph_at, &input)));
    assert!(!state.queued.read_mixer);
    state.complete_slow(Report { mixer: Some(MixerSnapshot::default()), mixer_sampled_at: Some(now),
        ..Default::default() }, audio, light);
    state.queue_settings_mixer(now, Some((graph_at, &input)));
    assert!(!state.queued.read_mixer, "a failed read cannot loop on the same graph");
    assert!(!state.cached_at(now).can_set_mic);
    let newer = now + Duration::from_millis(20);
    state.queue_settings_mixer(newer, Some((newer, &input)));
    assert!(state.queued.read_mixer);
    let (_, audio, light) = state.next_slow();
    state.complete_slow(Report { mixer: Some(w16_mic(41, Some(61), Some(true))),
        mixer_sampled_at: Some(newer), ..Default::default() }, audio, light);
    let after = state.cached_at(newer).controls;
    assert!(after.settings_mic_source_matches(&input));
    assert_eq!((after.mic_volume_pct, after.mic_muted), (Some(61), Some(true)));
    state.active.read_mixer = true;
    let remaining = Duration::from_millis(25);
    assert_eq!(state.queue_settings_mixer(newer + MIXER_SAMPLE_VALID - remaining, None), remaining);
    assert!(!state.cached_at(newer + MIXER_SAMPLE_VALID).can_set_mic);
}

#[test]
fn w50_settings_mic_graph_join_rejects_alias_stale_serial_and_name_without_matching_indices() {
    use super::audio_mixer::{SettingsAudioKind, SettingsAudioNode, SettingsAudioServer, SettingsAudioTarget};
    let now = Instant::now();
    let monitor = w16_monitor(now, w16_mic(40, Some(0), Some(false)));
    let mut state = monitor.shared.0.lock().unwrap();
    let mut row = SettingsAudioNode {
        target: SettingsAudioTarget { server: SettingsAudioServer { cookie: 7, socket_device: 1, socket_inode: 2 },
            kind: SettingsAudioKind::Input, index: 999, serial: 40, name: "synthetic-mic".into() },
        label: "Fixture".into(), volume: Some(0), mute: Some(false), is_default: true,
        active_profile: None, profiles: Vec::new(),
    };
    let mut published = state.cached_at(now).controls;
    assert!(published.settings_mic_source_matches(&row), "Pulse index is not the Wire id");
    row.target.serial = 41;
    assert!(!published.settings_mic_source_matches(&row));
    row.target.serial = 40;
    row.target.name = "different".into();
    assert!(!published.settings_mic_source_matches(&row));
    row.target.name = "synthetic-mic".into();
    row.is_default = false;
    assert!(!published.settings_mic_source_matches(&row));
    row.is_default = true;
    published.pending_mixer = true;
    assert!(!published.settings_mic_source_matches(&row));
    published.pending_mixer = false;
    published.mic_source_id = Some("@DEFAULT_AUDIO_SOURCE@".into());
    assert!(!published.settings_mic_source_matches(&row));
    assert!(published.qam_microphone_readback().is_none());

    let job = Job { read_mixer: true, ..Default::default() };
    let later = now + Duration::from_millis(25);
    // A new alias-only observation revokes the old exact publication, and a
    // late earlier exact sample may not overwrite that newer failure.
    let alias = MixerSnapshot { mic_source_id: Some("17".into()), mic_volume_pct: Some(50),
        mic_muted: Some(false), ..Default::default() };
    state.complete_mixer(&job, None, Some(alias), Some(later), None);
    assert!(!state.cached_at(later).controls.settings_mic_source_matches(&row));
    state.complete_mixer(&job, None, Some(w16_mic(40, Some(0), Some(false))), Some(now), None);
    assert!(!state.cached_at(later).controls.settings_mic_source_matches(&row));
    assert!(state.cached_at(later).controls.qam_microphone_target().is_none());
}

#[test]
fn w16_mixer_exact_six_second_sample_boundary_and_loss_clear_both_mic_columns() {
    let now = Instant::now();
    let mic = w16_mic(40, Some(0), Some(false));
    let monitor = w16_monitor(now, mic.clone());
    let mut state = monitor.shared.0.lock().unwrap();
    let (endpoint, id, gain, muted) = state.cached().controls.qam_microphone_readback()
        .map(|(endpoint, id, gain, muted)| (endpoint.clone(), id.to_owned(), gain, muted)).unwrap();
    assert_eq!(endpoint, mic.mic_target.unwrap());
    assert_eq!(Some(id), mic.mic_source_id);
    assert_eq!((gain, muted), (Some(0), Some(false)));
    assert!(state.fresh_mixer_sample(now + MIXER_SAMPLE_VALID - Duration::from_millis(1)).is_some());
    assert!(state.fresh_mixer_sample(now + MIXER_SAMPLE_VALID).is_none());

    state.mixer_at = Some(now - MIXER_SAMPLE_VALID);
    let stale = state.cached();
    assert!(stale.controls.qam_microphone_readback().is_none());
    assert_eq!(stale.controls.mic_volume_pct, None);
    assert_eq!(stale.controls.mic_muted, None);
    assert!(!stale.can_set_mic);

    state.mixer_at = Some(now);
    state.report.mixer = Some(MixerSnapshot::default());
    assert!(state.cached().controls.qam_microphone_readback().is_none());
}

struct W16MicIo {
    after: MixerSnapshot,
    ok: bool,
    gain_writes: Vec<(Target, u8)>,
    reads: usize,
}

impl Backend for W16MicIo {
    fn audio(&mut self) -> Option<Audio> { unreachable!() }
    fn set_volume(&mut self, _: &Target, _: u8) -> bool { unreachable!() }
    fn set_mute(&mut self, _: &Target, _: bool) -> bool { unreachable!() }
    fn select(&mut self, _: &Target) -> bool { unreachable!() }
    fn light(&mut self) -> Option<Light> { unreachable!() }
    fn set_light(&mut self, _: &Backlight, _: u32) -> bool { unreachable!() }
    fn telemetry(&mut self) -> Health { unreachable!() }
    fn mixer_snapshot(&mut self) -> MixerSnapshot {
        self.reads += 1;
        self.after.clone()
    }
    fn set_mic_gain(&mut self, target: &Target, gain: u8, fresh: &dyn Fn() -> bool) -> bool {
        assert!(fresh());
        self.gain_writes.push((target.clone(), gain));
        self.ok
    }
    fn set_mic_mute(&mut self, _: &Target, _: bool, _: &dyn Fn() -> bool) -> bool {
        panic!("a gain intent must not send a mute/unmute write");
    }
}

#[test]
fn w16_mic_gain_admission_is_not_success_and_zero_preserves_mute() {
    let now = Instant::now();
    let mic = w16_mic(40, Some(60), Some(true));
    let mut monitor = w16_monitor(now, mic.clone());
    let ctx = egui::Context::default();
    let target = mic.mic_target.as_ref().unwrap();
    let source = mic.mic_source_id.as_deref().unwrap();
    assert_eq!(monitor.set_qam_mic_gain_receipted(target, "reused-alias", 0, &ctx), QamMixerSubmit::RejectedStale);
    let result = monitor.set_qam_mic_gain_receipted(target, source, 0, &ctx);
    let request_id = result.accepted_request_id().unwrap();
    assert!(monitor.set_qam_mic_mute_receipted(target, source, false, &ctx).is_busy());

    let mut state = monitor.shared.0.lock().unwrap();
    let snapshot = state.cached();
    let receipt = snapshot.controls.qam_mixer_receipt().unwrap();
    assert!(receipt.is_pending());
    assert_eq!(receipt.request_id(), request_id);
    assert_eq!(receipt.confirmed_levels(), None);
    assert_eq!(snapshot.controls.mic_volume_pct, Some(60));
    let job = state.next_fast();
    let mut io = W16MicIo { after: w16_mic(40, Some(0), Some(true)), ok: true, gain_writes: Vec::new(), reads: 0 };
    let result = execute(&mut io, &job);
    state.complete_fast(result);
    assert_eq!(io.gain_writes, [(target.clone(), 0)]);
    assert_eq!(io.reads, 1);
    assert!(state.queued.mixer.is_none());
    let actual = state.cached();
    let receipt = actual.controls.qam_mixer_receipt().unwrap();
    assert_eq!(receipt.request_id(), request_id);
    assert_eq!(receipt.confirmed_levels(), Some((Some(0), Some(true))));
    assert_eq!(actual.controls.mic_volume_pct, Some(0));
    assert_eq!(actual.controls.mic_muted, Some(true));
}

#[test]
fn w16_timeout_and_replaced_invocation_never_publish_or_retry_a_late_result() {
    let now = Instant::now();
    let mic = w16_mic(40, Some(12), Some(true));
    let mut monitor = w16_monitor(now, mic.clone());
    let ctx = egui::Context::default();
    let target = mic.mic_target.as_ref().unwrap();
    let source = mic.mic_source_id.as_deref().unwrap();
    let first = monitor.set_qam_mic_gain_receipted(target, source, 3, &ctx).accepted_request_id().unwrap();
    let old = {
        let mut state = monitor.shared.0.lock().unwrap();
        state.next_fast()
    };
    let late = old.qam_mixer_ticket.as_ref().unwrap();
    let old_actual = w16_mic(40, Some(3), Some(true));
    let old_reply = late.report(now, true, Some(&old_actual));
    assert_eq!(old_reply.confirmed_levels(), Some((Some(3), Some(true))));
    assert!(late.report(late.deadline(), true, Some(&old_actual)).is_timed_out());

    let mut expired = old.clone();
    let timeout = expired.qam_mixer_ticket.as_mut().unwrap();
    timeout.admitted = now - MIXER_WRITE_WINDOW;
    let mut io = W16MicIo { after: old_actual.clone(), ok: true, gain_writes: Vec::new(), reads: 0 };
    let elapsed = execute(&mut io, &expired);
    assert!(elapsed.qam_mixer_receipt.unwrap().is_timed_out());
    assert!(elapsed.mixer.is_none());
    assert_eq!(io.reads, 0);
    assert!(io.gain_writes.is_empty());

    monitor.invalidate_status();
    monitor.publish_qam_audio_scope(Some(w16_owner(2)));
    let fresh_mic = w16_mic(41, Some(35), Some(false));
    {
        let mut state = monitor.shared.0.lock().unwrap();
        state.report.mixer = Some(fresh_mic.clone());
        state.mixer_at = Some(Instant::now());
    }
    assert!(late.report(now, true, Some(&old_actual)).is_rejected_stale());
    let second = monitor.set_qam_mic_gain_receipted(
        fresh_mic.mic_target.as_ref().unwrap(), fresh_mic.mic_source_id.as_deref().unwrap(), 5, &ctx,
    ).accepted_request_id().unwrap();
    assert_ne!(first, second);
    let mut state = monitor.shared.0.lock().unwrap();
    state.complete_mixer(&old, Some(old_reply), Some(old_actual), Some(now), None);
    assert_eq!(state.qam_mixer_receipt.as_ref().unwrap().request_id(), second);
    assert_eq!(state.report.mixer.as_ref(), Some(&fresh_mic));
    assert!(state.qam_mixer_receipt.as_ref().unwrap().is_pending());
}

#[test]
fn w16_same_numeric_track_after_reopen_cannot_confirm_or_inherit_the_previous_ticket() {
    let orig = PulseStreamReceipt {
        sink: 3, serial: 80, game: Some(8), process_pid: Some(21), secure_pid: None,
        observed_gain: true, observed_mute: Some(false),
        track_owner: Some(audio_mixer::PulseTrackOwner { daemon_cookie: 5, process_start: 30, sink_serial: 75 }),
    };
    let now = Instant::now();
    let ticket = QamMixerTicket {
        receipt: QamMixerReceipt {
            request_id: 21, invocation_generation: 1,
            endpoint: QamMixerEndpoint::Track { id: "11".into(), original: orig, app_identity: Default::default() },
            outcome: QamMixerOutcome::Accepted,
        },
        lease: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        admitted: now, sample: now, before: (Some(10), Some(false)), change: TrackChange::Volume(0),
    };
    let after = |r, id: &str, pct| MixerSnapshot {
        streams: vec![AppAudioStream {
            app_identity: Default::default(),
            stream_id: id.into(), app_name: "Synthetic".into(), binary_name: "synthetic".into(),
            app_id: Some(8), secure_pid: None, pulse_receipt: Some(r), volume_pct: pct, muted: false,
        }],
        stream_backend: Some(StreamBackend::ObservedPulseSinkInput),
        ..Default::default()
    };
    assert_eq!(ticket.report(now, true, Some(&after(orig, "11", 0))).confirmed_levels(), Some((Some(0), Some(false))));
    assert!(ticket.report(now, true, Some(&after(orig, "11", 1))).is_unconfirmed());
    assert!(ticket.report(now, false, Some(&after(orig, "11", 0))).is_unconfirmed());
    // The levels and every numeric native field still match. A new
    // container claimant cannot complete the old track's receipt.
    let mut changed = after(orig, "11", 0);
    let tagged = audio_mixer::parse_pactl_list_sink_inputs(
        "Sink Input #11\nSink: 3\nProperties:\n\t\tapplication.id = \"org.fixture.Other\"\n");
    changed.streams[0].app_identity = tagged[0].app_identity.clone();
    assert!(ticket.report(now, true, Some(&changed)).is_rejected_stale());
    assert!(ticket.report(now, true, Some(&after(PulseStreamReceipt { serial: 81, ..orig }, "11", 0))).is_rejected_stale());
    assert!(ticket.report(now, true, Some(&after(PulseStreamReceipt { track_owner: None, ..orig }, "11", 0))).is_rejected_stale());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QamPortEdge {
    None,
    RejectPort,
    NoPortReadback,
    ExternalDefault,
    ReplaceTarget,
    ReplaceSource,
    ReplacePeer,
    RejectDefault,
    LoseFinalReadback,
    CloseAfterPort,
}

struct QamPortFixture {
    default: &'static str,
    port: &'static str,
    serial_a: u64,
    serial_b: u64,
    inode: u64,
    cookie: u32,
    edge: QamPortEdge,
    writes: Vec<&'static str>,
    live: std::rc::Rc<std::cell::Cell<bool>>,
}

impl Default for QamPortFixture {
    fn default() -> Self {
        Self {
            default: "bt", port: "speaker", serial_a: 31, serial_b: 41, inode: 12, cookie: 13,
            edge: QamPortEdge::None, writes: Vec::new(), live: Default::default(),
        }
    }
}

impl host::Executor for QamPortFixture {
    fn qam_pulse_peer(&self) -> Option<(String, u64, u64)> {
        Some(("unix:/fixture/pulse/native".into(), 11, self.inode))
    }

    fn command(&mut self, tool: &str, args: &[&str]) -> Option<String> {
        assert_eq!(tool, "pactl");
        let json = || serde_json::json!([
            {
                "name": "bt", "index": 1, "description": "Bluetooth",
                "properties": {"object.serial": self.serial_a},
                "active_port": "bt_link", "ports": [{"name": "bt_link", "availability": "available"}],
                "mute": false, "volume": {"mono": {"value_percent": "19%"}},
            },
            {
                "name": "card", "index": 2, "description": "Built-in",
                "properties": {"object.serial": self.serial_b.to_string()},
                "active_port": {"name": self.port},
                "ports": [{"name": "speaker", "availability": "available"},
                    {"name": "jack", "availability": "unknown"}],
                "mute": true, "volume": {"mono": {"value_percent": "72%"}},
            },
        ]).to_string();
        match args {
            ["info"] | ["--server", "unix:/fixture/pulse/native", "info"] =>
                Some(format!("Server Name: PulseAudio (on PipeWire)\nCookie: {:08x}\nDefault Sink: {}\nDefault Source: fixture_mic\n", self.cookie, self.default)),
            ["--server", "unix:/fixture/pulse/native", "--format=json", "list", "sinks"] => {
                if (self.edge == QamPortEdge::NoPortReadback && !self.writes.is_empty())
                    || (self.edge == QamPortEdge::LoseFinalReadback && self.writes.contains(&"default"))
                {
                    return None;
                }
                Some(json())
            }
            ["get-default-sink"] => Some(self.default.into()), // informational fallback only
            ["--format=json", "list", "sinks"] => Some(json()),
            ["--server", "unix:/fixture/pulse/native", "set-sink-port", "card", "jack"] => {
                self.writes.push("port");
                if self.edge == QamPortEdge::RejectPort {
                    return None;
                }
                self.port = "jack";
                match self.edge {
                    QamPortEdge::ExternalDefault => self.default = "card",
                    QamPortEdge::ReplaceTarget => self.serial_b += 1,
                    QamPortEdge::ReplaceSource => self.serial_a += 1,
                    QamPortEdge::ReplacePeer => self.inode += 1,
                    QamPortEdge::CloseAfterPort => self.live.set(false),
                    _ => {}
                }
                Some(String::new())
            }
            ["--server", "unix:/fixture/pulse/native", "set-default-sink", "card"] => {
                self.writes.push("default");
                if self.edge == QamPortEdge::RejectDefault {
                    return None;
                }
                assert_eq!(self.port, "jack", "selector must never precede exact port readback");
                self.default = "card";
                Some(String::new())
            }
            _ => panic!("unrecognized fixture command {args:?}; no actual backend"),
        }
    }
}

fn qam_test_jack() -> Target {
    Target::PulsePort { name: "card".into(), index: 2, port: "jack".into() }
}

fn qam_port_observe(host: &mut host::Host<QamPortFixture>) -> (Audio, QamPulseRoute, QamPulseSwitch) {
    let (audio, route) = host.qam_pulse_read();
    let (audio, route) = (audio.unwrap(), route.unwrap());
    let intent = route.switch(&audio.current.target, &qam_test_jack(), Instant::now()).unwrap();
    (audio, route, intent)
}

#[test]
fn w52_qam_port_switch_orders_same_sink_and_cross_sink() {
    for (default, port, expected_writes) in [
        ("card", "speaker", &["port"][..]),
        ("bt", "speaker", &["port", "default"][..]),
        ("bt", "jack", &["default"][..]),
    ] {
        let mut host = host::Host { exec: QamPortFixture { default, port, ..Default::default() } };
        let (_, _, intent) = qam_port_observe(&mut host);
        let (actual, ok) = host.commit_qam_pulse_switch(&intent, &|| true);
        assert!(ok);
        assert_eq!(host.exec.writes.as_slice(), expected_writes);
        let actual = actual.unwrap();
        assert_eq!(actual.current.target, qam_test_jack());
        assert_eq!((actual.volume, actual.muted), (72, true));
    }
}

#[test]
fn w52_qam_port_failure_and_revocation_do_not_select_or_retry() {
    for (edge, expected_writes, final_default) in [
        (QamPortEdge::RejectPort, &["port"][..], "bt"),
        (QamPortEdge::NoPortReadback, &["port"][..], "bt"),
        (QamPortEdge::ExternalDefault, &["port"][..], "card"),
        (QamPortEdge::ReplaceTarget, &["port"][..], "bt"),
        (QamPortEdge::ReplaceSource, &["port"][..], "bt"),
        (QamPortEdge::ReplacePeer, &["port"][..], "bt"),
        (QamPortEdge::CloseAfterPort, &["port"][..], "bt"),
        (QamPortEdge::RejectDefault, &["port", "default"][..], "bt"),
        (QamPortEdge::LoseFinalReadback, &["port", "default"][..], "card"),
    ] {
        let mut host = host::Host { exec: QamPortFixture { edge, ..Default::default() } };
        let live = host.exec.live.clone();
        live.set(true);
        let (_, _, intent) = qam_port_observe(&mut host);
        let (actual, ok) = host.commit_qam_pulse_switch(&intent, &|| live.get());
        assert!(!ok, "{edge:?}");
        assert_eq!(host.exec.writes.as_slice(), expected_writes, "{edge:?}");
        assert_eq!(host.exec.default, final_default, "{edge:?}");
        let actual = actual.unwrap();
        assert_eq!((actual.volume, actual.muted), if final_default == "bt" { (19, false) } else { (72, true) });
    }
}

#[test]
fn w52_qam_port_preflight_rejects_peer_cookie_serial_port_and_expiry() {
    for drift in 0..9 {
        let mut host = host::Host { exec: QamPortFixture::default() };
        let (_, _, mut intent) = qam_port_observe(&mut host);
        match drift {
            0 => host.exec.serial_a += 1,
            1 => host.exec.serial_b += 1,
            2 => host.exec.inode += 1,
            3 => host.exec.cookie += 1,
            4 => host.exec.port = "jack",
            5 => host.exec.default = "card",
            6 => intent.sampled_at = intent.sampled_at - QAM_PULSE_ROUTE_VALID,
            7 => host.exec.serial_b = host.exec.serial_a,
            8 => intent.epoch += 1,
            _ => unreachable!(),
        }
        let (actual, ok) = host.commit_qam_pulse_switch(&intent, &|| true);
        assert!(!ok && host.exec.writes.is_empty(), "drift {drift}");
        assert!(actual.is_some(), "readback retained on drift {drift}");
    }
}

#[test]
fn w52_qam_apply_admission_does_not_rebind_a_cached_preview() {
    let mut host = host::Host { exec: QamPortFixture::default() };
    let (audio, mut proof, _) = qam_port_observe(&mut host);
    let mut state = State::default();
    state.replace_qam_audio_invocation(Some((
        AudioScope { account: 1, login: 2, playing: Some(3), playing_revision: 4 },
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    )));
    let from = audio.current.clone();
    let to = audio.outputs.iter().find(|it| it.target == qam_test_jack()).unwrap().clone();
    state.report.audio = Some(audio.clone());
    let preview = state.qam_route_generation;
    assert_eq!(state.admit_qam_switch(preview, &from, &to, Instant::now()), Err(QamOutputOutcome::Stale));
    proof.epoch = host::settings_output_epoch();
    let publication = Job { read_audio: true, qam_pulse_invocation: Some(state.qam_invocation_generation), ..Default::default() };
    state.complete_job(publication.clone(), Report { audio: Some(audio.clone()), qam_pulse: Some(proof.clone()), ..Default::default() }, None);
    let generation = state.qam_route_generation;
    assert_ne!(preview, generation);
    assert_eq!(state.admit_qam_switch(preview, &from, &to, Instant::now()), Err(QamOutputOutcome::Stale));
    let key = state.admit_qam_switch(generation, &from, &to, Instant::now()).unwrap();
    let Some(Request::QamOutput { ticket, .. }) = state.queued.audio.as_ref() else { panic!("scoped apply") };
    assert_eq!(ticket.pulse_switch.as_ref().unwrap().destination.serial, 41);
    assert_eq!(state.cached().controls.qam_output_outcome(&key), Some(QamOutputOutcome::Pending));
    proof.sinks.iter_mut().find(|s| s.identity.name == "card").unwrap().identity.serial += 1;
    state.complete_job(publication, Report { audio: Some(audio), qam_pulse: Some(proof), ..Default::default() }, None);
    assert_eq!(state.cached().controls.qam_output_outcome(&key), Some(QamOutputOutcome::Stale));
    let report = super::execute(&mut host, &state.next_fast(), || true);
    assert!(report.audio_error);
    assert!(host.exec.writes.is_empty());
}

#[test]
fn m28c_late_slow_light_sample_during_drag_never_jumps_or_revokes_manual_write() {
    use super::super::display_ergonomics::BacklightReadback;
    use super::super::telemetry::Wifi;

    let key = Backlight { path: "synthetic-dsi".into(), max: 100 };
    let mut state = State::default();
    state.publish_light(Some(Light { id: key.clone(), raw: 50, writable: true }));
    let initial_rev = state.light_observation_revision;

    // Slow telemetry/sysfs poll starts before the user begins dragging.
    state.queued.read_sysfs = true;
    let (slow_job, slow_ag, slow_lg) = state.next_slow();
    assert!(slow_job.read_sysfs);

    // User drags brightness to 80%: manual write is queued on the fast lane.
    let seen = BacklightReadback { key: &key, raw: 50, percent: 50, revision: initial_rev };
    assert!(state.admit_manual_light_readback(seen, 80));
    assert!(state.queued.light.is_some());

    // Case 1: Late slow readback with an older raw level (35) arrives while
    // the manual drag write is still queued. It must NOT overwrite the shown
    // measured backlight, revoke the queued write, or set light_error, while
    // unrelated health telemetry still merges.
    state.complete_slow(
        Report {
            light: Some(Light { id: key.clone(), raw: 35, writable: true }),
            health: Health { wifi: Wifi::Connected, ..Default::default() },
            ..Default::default()
        },
        slow_ag,
        slow_lg,
    );
    let mid = state.cached();
    assert_eq!(mid.brightness_percent, Some(50));
    assert_eq!(mid.controls.light_raw, Some(50));
    assert_eq!(mid.controls.light_observation_revision, initial_rev);
    assert!(mid.controls.pending_light);
    assert!(!mid.controls.light_error);
    assert_eq!(state.queued.light, Some((key.clone(), 80)));

    // Case 2: Another slow poll starts, then fast worker dispatches the drag
    // write (active_fast.light = Some), and the slow poll finishes before
    // complete_fast with stale pre-drag raw (40). Still ignored!
    state.queued.read_sysfs = true;
    let (_slow_job2, slow_ag2, slow_lg2) = state.next_slow();
    let fast_job = state.next_fast();
    assert_eq!(fast_job.light, Some((key.clone(), 80)));
    assert!(state.active_fast.light.is_some());
    state.complete_slow(
        Report {
            light: Some(Light { id: key.clone(), raw: 40, writable: true }),
            ..Default::default()
        },
        slow_ag2,
        slow_lg2,
    );
    assert_eq!(state.cached().brightness_percent, Some(50));
    assert!(!state.cached().controls.light_error);

    // Fast lane completes with the confirmed 80% hardware readback.
    state.complete_fast(Report {
        light: Some(Light { id: key, raw: 80, writable: true }),
        ..Default::default()
    });
    let done = state.cached();
    assert_eq!(done.brightness_percent, Some(80));
    assert!(!done.controls.pending_light);
    assert!(!done.controls.light_error);
}

#[test]
fn m28c_late_ambient_probe_during_manual_drag_does_not_install_stale_panel() {
    use super::super::display_ergonomics::BacklightReadback;

    let key = Backlight { path: "synthetic-dsi".into(), max: 100 };
    let source = ambient_light::Source { directory: (2, 3), attribute: (2, 4), calibration: None };
    let panel = adaptive::Panel {
        key: key.clone(),
        raw: 50,
        identity: adaptive::PanelIdentity([(1, 2), (1, 3), (1, 4), (1, 5)]),
        native: None,
    };
    let now = Instant::now();
    let mut state = State::default();
    state.publish_light(Some(Light { id: key.clone(), raw: 50, writable: true }));

    // An ambient probe starts on the slow lane before the manual drag.
    let ticket = state.ambient.request(now).unwrap();
    state.queued.read_ambient = Some(ticket);
    let (_slow_job, slow_ag, slow_lg) = state.next_slow();

    // User starts dragging brightness to 75%.
    let seen = BacklightReadback {
        key: &key,
        raw: 50,
        percent: 50,
        revision: state.light_observation_revision,
    };
    assert!(state.admit_manual_light_readback(seen, 75));
    assert!(state.manual_light_blocked());

    // The pre-drag ambient probe completes while the manual write is pending.
    // Lux observation completes, but stale pre-drag panel probe is not installed.
    state.complete_slow(
        Report {
            ambient: Some((ticket, now, Ok(ambient_light::Sample { source, lux: 120.0 }))),
            adaptive_panel: Some(panel),
            ..Default::default()
        },
        slow_ag,
        slow_lg,
    );
    assert!(state.adaptive.probe.is_none());
    assert_eq!(state.cached().brightness_percent, Some(50));
    assert_eq!(state.queued.light, Some((key, 75)));
}

#[test]
fn m28c_low_power_saver_suppresses_light_poll_and_retires_dimmed_sample_on_return() {
    use super::super::telemetry::{Battery, Charge};

    let key = Backlight { path: "synthetic-dsi".into(), max: 100 };
    let now = Instant::now();
    let mut state = State {
        health_live_enabled: true,
        wifi_live_enabled: true,
        ..Default::default()
    };
    state.refresh.finish(now, true);
    state.publish_light(Some(Light { id: key.clone(), raw: 72, writable: true }));
    state.report.health.battery = Battery::Present {
        percent: Some(70),
        charge: Charge::Discharging,
        details: Default::default(),
    };
    state.battery_observation = Some(NetworkObservation { generation: 1, at: now });

    // Enter low-power saver mode and advance past the normal 15s refresh window:
    // periodic sysfs backlight polling is suppressed while covered.
    let later = now + Duration::from_secs(20);
    state.battery_observation = Some(NetworkObservation { generation: 2, at: later });
    let was_saver = state.saver_link_cached;
    let actual = state.queue_snapshot_wifi(SnapshotDemand::PaintedSaver, later);
    assert_eq!(actual, SnapshotDemand::PaintedSaver);
    state.queue_snapshot_sysfs(false, was_saver, actual, later);
    assert!(!state.queued.read_sysfs, "no meaningless periodic light poll during low-power saver");

    // Suppose a slow sysfs read was already in flight during low-power and
    // captured a dimmed level (15%).
    state.queued.read_sysfs = true;
    let (_dim_job, dim_ag, dim_lg) = state.next_slow();

    // Switch back from low-power saver to normal visible mode.
    let wake = later + Duration::from_secs(1);
    let was_saver = state.saver_link_cached;
    assert!(was_saver);
    let actual = state.queue_snapshot_wifi(SnapshotDemand::Visible, wake);
    assert_eq!(actual, SnapshotDemand::Visible);
    state.queue_snapshot_sysfs(false, was_saver, actual, wake);
    assert!(state.queued.read_sysfs, "one fresh post-saver light readback is scheduled");

    // The late dimmed sample from low-power completes after switch-back:
    // it must be rejected as stale so the displayed value does not jump to 15%.
    state.complete_slow(
        Report {
            light: Some(Light { id: key.clone(), raw: 15, writable: true }),
            ..Default::default()
        },
        dim_ag,
        dim_lg,
    );
    assert_eq!(state.cached_at(wake).brightness_percent, Some(72));

    // The fresh post-saver readback completes and publishes the real restored level.
    let (fresh_job, fresh_ag, fresh_lg) = state.next_slow();
    assert!(fresh_job.read_sysfs);
    state.complete_slow(
        Report {
            light: Some(Light { id: key, raw: 68, writable: true }),
            ..Default::default()
        },
        fresh_ag,
        fresh_lg,
    );
    assert_eq!(state.cached_at(wake).brightness_percent, Some(68));
    assert!(!state.cached_at(wake).controls.light_error);
}
