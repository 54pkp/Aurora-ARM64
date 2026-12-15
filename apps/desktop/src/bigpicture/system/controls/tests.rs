use super::*;
fn execute(host: &mut impl Backend, job: &Job) -> Report {
    super::execute(host, job, || true)
}
fn adjust_audio(host: &mut impl Backend, req: &Request) -> (Option<Audio>, bool) {
    super::adjust_audio(host, req, &|| true)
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
    fn battery(&mut self) -> Option<(u8, bool)> {
        unreachable!()
    }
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
