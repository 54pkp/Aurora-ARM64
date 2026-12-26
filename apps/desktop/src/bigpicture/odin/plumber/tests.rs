//! No link to the login or system bus. This service is owned by an isolated
//! dbus-daemon started only by the ARM64 test binary.
use super::*;
use crate::bigpicture::odin::gate::Key;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};

const MOCK_MAP: &str = "version: 1\nkind: DeviceProfile\nname: Default\nmapping:\n- name: Mock\n  source_event:\n    gamepad:\n      button: LeftTop\n  target_events:\n  - gamepad:\n      button: LeftPaddle1\n";
const TARGET: &str = "/org/shadowblip/InputPlumber/devices/target/dbus0";
const PAD: &str = "/org/shadowblip/InputPlumber/devices/target/gamepad0";
const TAG: &str = "0abbccddeeff001122334455";

#[derive(Default)]
struct Memory {
    path: String,
    yaml: String,
    mode: u32,
    writes: Vec<String>,
}
#[derive(Clone)]
struct Device(Arc<Mutex<Memory>>);

#[zbus::interface(name = "org.shadowblip.Input.CompositeDevice")]
impl Device {
    #[zbus(property)]
    fn name(&self) -> &str {
        "AYN Odin 3"
    }
    #[zbus(property)]
    fn target_devices(&self) -> Vec<String> {
        vec![PAD.to_string()]
    }
    #[zbus(property)]
    fn dbus_devices(&self) -> Vec<String> {
        vec![TARGET.to_string()]
    }
    #[zbus(property)]
    fn profile_path(&self) -> String {
        self.0.lock().unwrap().path.clone()
    }
    #[zbus(property)]
    fn intercept_mode(&self) -> u32 {
        self.0.lock().unwrap().mode
    }
    #[zbus(property)]
    fn set_intercept_mode(&mut self, mode: u32) {
        let mut s = self.0.lock().unwrap();
        s.mode = mode;
        s.writes.push(format!("mode {mode}"));
    }
    fn get_profile_yaml(&self) -> String {
        self.0.lock().unwrap().yaml.clone()
    }
    fn load_profile_from_yaml(&self, yaml: String) {
        let mut s = self.0.lock().unwrap();
        s.path.clear();
        s.yaml = yaml;
        s.writes.push("temporary".into());
    }
    fn load_profile_path(&self, path: String) {
        assert_eq!(path, PATH);
        let mut s = self.0.lock().unwrap();
        s.path = path;
        s.yaml = MOCK_MAP.into();
        s.writes.push("original".into());
    }
}

struct PrivateBus(Child);
impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn setup() -> Result<(PrivateBus, Connection, Lease, Device)> {
    let mut daemon = PrivateBus(
        Command::new("/usr/bin/dbus-daemon")
            .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut addr = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap()).read_line(&mut addr)?;
    let device = Device(Arc::new(Mutex::new(Memory {
        path: PATH.into(),
        yaml: MOCK_MAP.into(),
        ..Default::default()
    })));
    let server = zbus::connection::Builder::address(addr.trim())?
        .name(BUS)?
        .serve_at(DEVICE, device.clone())?
        .build()
        .await?;
    let client = zbus::connection::Builder::address(addr.trim())?.build().await?;
    let lease = Lease::prepare(client, TAG, &digest(MOCK_MAP.as_bytes())).await?;
    Ok((daemon, server, lease, device))
}

#[test]
fn wave1a_preserve_stock_bindings_and_route_resolved_keyboard() {
    let map = temporary(MOCK_MAP, TAG).unwrap();
    assert!(map.contains(MOCK_MAP.split_once("mapping:\n").unwrap().1));
    assert!(map.contains("button: QuickAccess\n  target_events:\n  - dbus: ui_quick"));
    assert!(map.contains("button: Guide\n  target_events:\n  - dbus: ui_guide"));
    assert!(map.contains("button: Keyboard\n  target_events:\n  - dbus: ui_osk"));
    assert!(!map.contains("button: West"), "never steal an unmodified game button");
    assert!(!map.contains("target_devices"));
    assert!(!map.contains("button: South"));
    assert!(temporary(MOCK_MAP, "bad\ninput").is_err());
    assert!(temporary("nonstandard", TAG).is_err());
}

async fn signal(server: &Connection, action: &str, value: f64) {
    server
        .emit_signal(None::<&str>, TARGET, EVENT, "InputEvent", &(action, value))
        .await
        .unwrap();
}

async fn wait_for(device: &Device, check: impl Fn(&Memory) -> bool) {
    for _ in 0..150 {
        if check(&device.0.lock().unwrap()) {
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("mock device did not reach expected state")
}

#[tokio::test]
async fn session_routes_after_capture_and_restores_on_parent_disconnect() {
    let (_daemon, server, mut lease, device) = setup().await.unwrap();
    let (mut app, guard) = UnixStream::pair().unwrap();
    let client = async {
        wait_for(&device, |m| m.path.is_empty()).await;
        signal(&server, "ui_guide", 1.0).await;
        signal(&server, "ui_guide", 0.0).await;
        assert_eq!(app.read_u8().await.unwrap(), TAKING);
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        assert_eq!(app.read_u8().await.unwrap(), Key::Guide as u8);
        assert_eq!(device.0.lock().unwrap().mode, ON);
        app.write_u8(MAPPED).await.unwrap();
        signal(&server, "ui_guide", 1.0).await;
        signal(&server, "ui_action", 1.0).await;
        signal(&server, "ui_action", 0.0).await;
        signal(&server, "ui_guide", 0.0).await;
        assert_eq!(app.read_u8().await.unwrap(), Key::Keyboard as u8);
        app.write_u8(ACK).await.unwrap();
        signal(&server, "ui_back", 1.0).await;
        assert_eq!(app.read_u8().await.unwrap(), Key::East as u8);
        app.write_u8(CLOSED).await.unwrap();
        signal(&server, "ui_back", 0.0).await;
        wait_for(&device, |m| m.mode == 0).await;
        assert_eq!(app.read_u8().await.unwrap(), RELEASED);
        signal(&server, "ui_quick", 1.0).await;
        signal(&server, "ui_quick", 0.0).await;
        assert_eq!(app.read_u8().await.unwrap(), TAKING);
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        assert_eq!(app.read_u8().await.unwrap(), Key::Quick as u8);
        app.shutdown().await.unwrap();
    };
    let (status, _) = timeout(Duration::from_secs(8), async { tokio::join!(lease.run(guard), client) })
        .await
        .unwrap();
    status.unwrap();
    lease.restore().await.unwrap();
    lease.restore().await.unwrap();
    let final_state = device.0.lock().unwrap();
    assert_eq!(final_state.mode, 0);
    assert_eq!(final_state.yaml, MOCK_MAP);
    assert_eq!(final_state.path, PATH);
    assert_eq!(
        final_state.writes,
        ["temporary", "mode 3", "mode 0", "mode 3", "mode 0", "original"]
    );
}

#[tokio::test]
async fn reject_an_existing_owner_and_leave_replaced_profiles_alone() {
    let (_daemon, _server, mut lease, device) = setup().await.unwrap();
    device.0.lock().unwrap().mode = 1;
    assert!(lease.arm().await.is_err());
    assert!(device.0.lock().unwrap().writes.is_empty());
    device.0.lock().unwrap().mode = 0;
    lease.arm().await.unwrap();
    device.0.lock().unwrap().yaml = "replacement".into();
    assert!(lease.capture(true, None).await.is_err());
    assert!(lease.restore().await.is_err());
    let s = device.0.lock().unwrap();
    assert_eq!(s.yaml, "replacement");
    assert_eq!(s.writes, ["temporary"]);
}

#[tokio::test]
async fn refuse_to_write_when_the_service_loses_its_well_known_name() {
    let (_daemon, server, mut lease, device) = setup().await.unwrap();
    lease.arm().await.unwrap();
    server.release_name(BUS).await.unwrap();
    assert!(lease.capture(true, None).await.is_err());
    assert!(lease.restore().await.is_err());
    assert_eq!(device.0.lock().unwrap().writes, ["temporary"]);
}

#[tokio::test]
async fn standby_restores_a_killed_guard_only_after_the_receipt_handshake() {
    let (_daemon, _server, mut lease, device) = setup().await.unwrap();
    let stock = digest(MOCK_MAP.as_bytes());
    let (mut guard, reader) = UnixStream::pair().unwrap();
    let mut reader = reader.into_std().unwrap();
    reader.set_nonblocking(false).unwrap();
    reader.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let expected = stock.clone();
    let thread = tokio::task::spawn_blocking(move || {
        let mut receipt = Receipt::read(&mut reader, &expected).unwrap();
        let mut intent = [0; 1];
        std::io::Read::read_exact(&mut reader, &mut intent).unwrap();
        assert!(receipt.update(intent[0]));
        receipt
    });
    assert!(lease.receipt("ffffffffffffffffffffffff").is_err());
    lease.handshake(&mut guard, TAG).await.unwrap();
    assert!(device.0.lock().unwrap().writes.is_empty());
    lease.arm().await.unwrap();
    lease.capture(true, Some(&mut guard)).await.unwrap();
    let bus = lease.bus.clone();
    drop(lease);
    drop(guard);
    let receipt = thread.await.unwrap();
    receipt.recover(bus, &stock).await.unwrap();
    let s = device.0.lock().unwrap();
    assert_eq!(s.path, PATH);
    assert_eq!(s.mode, 0);
    assert_eq!(s.writes, ["temporary", "mode 3", "mode 0", "original"]);
}

#[tokio::test]
async fn another_interceptor_and_another_profile_are_never_claimed_by_rescue() {
    let (_daemon, _server, mut lease, device) = setup().await.unwrap();
    let stock = digest(MOCK_MAP.as_bytes());
    lease.arm().await.unwrap();
    let mut receipt = lease.receipt(TAG).unwrap();
    assert!(!receipt.update(CLOSED));
    assert!(receipt.update(TAKING));
    assert!(receipt.update(RELEASED));
    device.0.lock().unwrap().mode = ON;
    assert!(receipt.recover(lease.bus.clone(), &stock).await.is_err());
    let mut receipt = lease.receipt(TAG).unwrap();
    receipt.update(TAKING);
    device.0.lock().unwrap().yaml = temporary(MOCK_MAP, "ffffffffffffffffffffffff").unwrap();
    assert!(receipt.recover(lease.bus.clone(), &stock).await.is_err());
    let s = device.0.lock().unwrap();
    assert_eq!(s.mode, ON);
    assert_eq!(s.writes, ["temporary"]);
}

#[tokio::test]
async fn rescue_preserves_the_controllers_restored_by_the_session_guard() {
    let (_daemon, _server, mut lease, device) = setup().await.unwrap();
    lease.arm().await.unwrap();
    lease.capture(true, None).await.unwrap();
    let mut receipt = lease.receipt(TAG).unwrap();
    receipt.original.targets.push(format!("{PAD}_previous_xb360"));
    assert!(receipt.update(TAKING));
    receipt
        .recover(lease.bus.clone(), &digest(MOCK_MAP.as_bytes()))
        .await
        .unwrap();
    let s = device.0.lock().unwrap();
    assert_eq!(s.mode, 0);
    assert_eq!(s.writes, ["temporary", "mode 3", "mode 0", "original"]);
}

#[tokio::test]
async fn truncated_and_unacknowledged_receipts_do_not_arm_the_device() {
    let (_daemon, _server, lease, device) = setup().await.unwrap();
    let (mut guard, mut app) = UnixStream::pair().unwrap();
    app.write_u8(CLOSED).await.unwrap();
    assert!(lease.handshake(&mut guard, TAG).await.is_err());
    assert!(device.0.lock().unwrap().writes.is_empty());
    for bytes in [vec![0, 0], vec![255, 255], vec![0, 10, b'{']] {
        assert!(Receipt::accept(&mut std::io::Cursor::new(bytes)).is_err());
    }
}

struct TargetDevice(&'static str);

#[zbus::interface(name = "org.shadowblip.Input.Target")]
impl TargetDevice {
    #[zbus(property)]
    fn device_type(&self) -> &str {
        self.0
    }
}

#[test]
fn target_profile_classification_distinguishes_xbox360_from_motion_targets() {
    let xb_only = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["mouse".into(), "xb360".into(), "keyboard".into()],
    );
    assert_eq!(xb_only.motion, TargetMotion::Xbox360VirtualOnly);
    assert!(xb_only.has_xbox360_target());
    assert_eq!(xb_only.gamepad_summary(), "xb360");

    let mixed = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["deck-uhid".into(), "keyboard".into(), "mouse".into(), "xb360".into()],
    );
    assert_eq!(mixed.motion, TargetMotion::MixedWithXbox360);
    assert!(mixed.has_xbox360_target());
    assert_eq!(mixed.gamepad_summary(), "deck-uhid, xb360");

    let deck_only = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["deck-uhid".into(), "keyboard".into(), "mouse".into()],
    );
    assert_eq!(deck_only.motion, TargetMotion::Supported);
    assert!(!deck_only.has_xbox360_target());
    assert_eq!(deck_only.gamepad_summary(), "deck-uhid");

    let aux_only = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["mouse".into(), "keyboard".into()],
    );
    assert_eq!(aux_only.motion, TargetMotion::NoMotionTarget);
    assert!(!aux_only.has_xbox360_target());
    assert_eq!(aux_only.gamepad_summary(), "keyboard, mouse");
}

#[tokio::test]
async fn read_only_target_inspection_reports_active_profile_without_mutating_device() {
    let (_daemon, server, lease, device) = setup().await.unwrap();
    server.object_server().at(PAD, TargetDevice("xb360")).await.unwrap();

    let profile = TargetProfile::inspect(&lease.bus).await.unwrap();
    assert_eq!(profile.device_name, "AYN Odin 3");
    assert_eq!(profile.profile_path, PATH);
    assert_eq!(profile.target_types, ["xb360"]);
    assert_eq!(profile.motion, TargetMotion::Xbox360VirtualOnly);
    assert!(profile.has_xbox360_target());
    assert_eq!(profile.gamepad_summary(), "xb360");
    assert!(device.0.lock().unwrap().writes.is_empty());

    server.release_name(BUS).await.unwrap();
    assert!(TargetProfile::inspect(&lease.bus).await.is_err());
    assert!(device.0.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn abnormal_menu_crash_resync_immediately_restores_intercept_mode_zero() {
    let (_daemon, server, mut lease, device) = setup().await.unwrap();
    let (mut app, guard) = UnixStream::pair().unwrap();
    let client = async {
        wait_for(&device, |m| m.path.is_empty()).await;
        // Open menu and hold a navigation key as the menu worker crashes.
        signal(&server, "ui_guide", 1.0).await;
        signal(&server, "ui_guide", 0.0).await;
        assert_eq!(app.read_u8().await.unwrap(), TAKING);
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        assert_eq!(app.read_u8().await.unwrap(), Key::Guide as u8);
        assert_eq!(device.0.lock().unwrap().mode, ON);
        app.write_u8(MAPPED).await.unwrap();
        signal(&server, "ui_down", 1.0).await;
        assert_eq!(app.read_u8().await.unwrap(), Key::Down as u8);

        // Abnormal crash path sends RESYNC directly (without RETIRE),
        // immediately restoring InterceptMode = 0 even while ui_down is still held.
        app.write_u8(RESYNC).await.unwrap();
        assert_eq!(app.read_u8().await.unwrap(), RELEASED);
        assert_eq!(app.read_u8().await.unwrap(), INVALIDATED);
        assert_eq!(device.0.lock().unwrap().mode, 0);

        // Delayed release of ui_down must not re-acquire capture.
        signal(&server, "ui_down", 0.0).await;
        assert_eq!(device.0.lock().unwrap().mode, 0);
        app.shutdown().await.unwrap();
    };
    let (status, _) = timeout(Duration::from_secs(8), async { tokio::join!(lease.run(guard), client) })
        .await
        .unwrap();
    status.unwrap();
    lease.restore().await.unwrap();
    let final_state = device.0.lock().unwrap();
    assert_eq!(final_state.mode, 0);
    assert_eq!(final_state.yaml, MOCK_MAP);
    assert_eq!(final_state.path, PATH);
    assert_eq!(final_state.writes, ["temporary", "mode 3", "mode 0", "original"]);
}

#[tokio::test]
async fn wave1a_profile_osk_acquires_before_sending_only_keyboard() {
    let (_daemon, server, mut lease, device) = setup().await.unwrap();
    let (mut app, guard) = UnixStream::pair().unwrap();
    let client = async {
        wait_for(&device, |m| m.path.is_empty()).await;
        signal(&server, "ui_osk", 1.0).await;
        assert_eq!(app.read_u8().await.unwrap(), TAKING);
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        assert_eq!(app.read_u8().await.unwrap(), Key::Keyboard as u8);
        signal(&server, "ui_osk", 1.0).await;
        signal(&server, "ui_osk", 0.0).await;
        app.write_u8(MAPPED).await.unwrap();
        app.write_u8(CLOSED).await.unwrap();
        assert_eq!(app.read_u8().await.unwrap(), RELEASED);
        app.shutdown().await.unwrap();
    };
    let (status, _) = timeout(Duration::from_secs(8), async { tokio::join!(lease.run(guard), client) })
        .await.unwrap();
    status.unwrap();
    lease.restore().await.unwrap();
    assert_eq!(device.0.lock().unwrap().mode, 0);
}

#[test]
fn wave1a_hot_target_must_have_a_real_virtual_gamepad_endpoint() {
    let mut s = State { name: "AYN Odin 3".into(), targets: vec![PAD.into()], dbus: vec![TARGET.into()],
        mode: 0, path: PATH.into(), yaml: MOCK_MAP.into() };
    assert!(s.usable_targets());
    s.targets = vec![TARGET.into()];
    assert!(!s.usable_targets());
    s.targets = vec![PAD.into(), "/other/device".into()];
    assert!(!s.usable_targets());
}

#[test]
fn w2a_x_before_guide_is_buffered_but_a_stale_press_is_not() {
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.target_x_shadow(true, t), Step::Ignore);
    assert_eq!(gate.target_x_shadow(false, t + Duration::from_millis(8)), Step::Ignore);
    let guide = t + Duration::from_millis(45);
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, guide, Some(false)), Step::Acquire);
    assert_eq!(gate.captured_keyboard(guide + Duration::from_millis(15)), Some(Key::Keyboard));
    assert_eq!(gate.profile_event("ui_guide", 0.0, guide + Duration::from_millis(20)), Step::Ignore);
    assert_eq!(gate.due(guide + Duration::from_millis(140)), Step::Ignore);

    let mut stale = Gate::default();
    assert_eq!(stale.target_x_shadow(true, t), Step::Ignore);
    let late = t + Duration::from_millis(121);
    assert_eq!(stale.profile_event_with_target_x("ui_guide", 1.0, late, Some(true)), Step::Acquire);
    assert_eq!(stale.captured_keyboard(late + Duration::from_millis(5)), None);
}

#[test]
fn w2a_simultaneous_guide_first_uses_snapshot_and_emits_only_after_ack() {
    let mut gate = Gate::default();
    let t = Instant::now();
    // The Guide message wins the select; the X down event is not yet read.
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, Some(true)), Step::Acquire);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(10)), Some(Key::Keyboard));
    assert_eq!(gate.target_x_shadow(true, t + Duration::from_millis(11)), Step::Ignore);
    assert_eq!(gate.profile_event("ui_osk", 1.0, t + Duration::from_millis(12)), Step::Ignore);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(13)), None);
}

#[test]
fn w2a_guide_then_rtt_x_from_the_virtual_queue_beats_the_plain_menu() {
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, Some(false)), Step::Acquire);
    // X landed on the virtual pad during the RTT; Lease polls it after ACK.
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(22)), None);
    assert_eq!(gate.target_x_shadow(true, t + Duration::from_millis(23)), Step::Key(Key::Keyboard));
    assert_eq!(gate.profile_event("ui_action", 1.0, t + Duration::from_millis(24)), Step::Ignore);
    assert_eq!(gate.profile_event("ui_guide", 0.0, t + Duration::from_millis(25)), Step::Ignore);
    assert_eq!(gate.due(t + Duration::from_millis(160)), Step::Ignore);
}

#[test]
fn w2a_guide_then_dbus_x_after_intercept_keeps_existing_route() {
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, None), Step::Acquire);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(5)), None);
    assert_eq!(gate.profile_event("ui_action", 1.0, t + Duration::from_millis(15)), Step::Key(Key::Keyboard));
    assert_eq!(gate.target_x_shadow(true, t + Duration::from_millis(17)), Step::Ignore);
    assert_eq!(gate.profile_event("ui_action", 1.0, t + Duration::from_millis(19)), Step::Ignore);
}

#[test]
fn w2a_plain_guide_still_opens_at_the_existing_menu_deadline() {
    use crate::bigpicture::quick_access::chord_bridge::GUIDE_CHORD_WINDOW;
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, Some(false)), Step::Acquire);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(5)), None);
    let release = t + Duration::from_millis(40);
    assert_eq!(gate.profile_event("ui_guide", 0.0, release), Step::Ignore);
    assert_eq!(gate.due(release + GUIDE_CHORD_WINDOW - Duration::from_millis(1)), Step::Ignore);
    assert_eq!(gate.due(release + GUIDE_CHORD_WINDOW), Step::Key(Key::Guide));
}

#[test]
fn w2a_plain_x_does_not_capture_or_arm_a_timer() {
    let mut gate = Gate::default();
    let t = Instant::now();
    for down in [true, true, false] {
        assert_eq!(gate.target_x_shadow(down, t), Step::Ignore);
        assert!(!gate.is_captured());
        assert_eq!(gate.held_mask(), 0);
        assert_eq!(gate.deadline(), None);
    }
    assert_eq!(gate.profile_event("ui_action", 1.0, t), Step::Ignore);
    assert_eq!(gate.captured_keyboard(t), None);
}

#[test]
fn w2a_evdev_btn_y_and_repeats_are_not_an_x_edge() {
    use crate::bigpicture::odin::target_evdev::{BTN_X, x_edge};
    assert_eq!(BTN_X, 0x133);
    assert_eq!(x_edge(1, 0x133, 1), Some(true));
    assert_eq!(x_edge(1, 0x133, 0), Some(false));
    assert_eq!(x_edge(1, 0x133, 2), None);
    assert_eq!(x_edge(3, 0x133, 1), None);
    let mut gate = Gate::default();
    let t = Instant::now();
    if let Some(down) = x_edge(1, 0x134, 1) {
        gate.target_x_shadow(down, t);
    }
    assert_eq!(x_edge(1, 0x134, 1), None);
    assert_eq!(x_edge(1, 0x134, 0), None);
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, Some(false)), Step::Acquire);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(5)), None);
}

#[test]
fn w2a_reopened_shadow_does_not_replay_a_previous_generation() {
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.target_x_shadow(true, t), Step::Ignore);
    gate.invalidate();
    gate.reset_target_x(true); // The replacement is already held on open.
    let guide = t + Duration::from_millis(20);
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, guide, Some(true)), Step::Acquire);
    assert_eq!(gate.captured_keyboard(guide + Duration::from_millis(5)), None);
}

#[test]
fn w2a_shadow_x_inside_the_guide_release_window_beats_the_menu_once() {
    use crate::bigpicture::quick_access::chord_bridge::GUIDE_CHORD_WINDOW;
    let mut gate = Gate::default();
    let t = Instant::now();
    assert_eq!(gate.profile_event_with_target_x("ui_guide", 1.0, t, None), Step::Acquire);
    assert_eq!(gate.captured_keyboard(t + Duration::from_millis(8)), None);
    let release = t + Duration::from_millis(20);
    assert_eq!(gate.profile_event("ui_guide", 0.0, release), Step::Ignore);
    let x = release + Duration::from_millis(10);
    assert_eq!(gate.target_x_shadow(true, x), Step::Key(Key::Keyboard));
    assert_eq!(gate.profile_event("ui_osk", 1.0, x + Duration::from_millis(2)), Step::Ignore);
    assert_eq!(gate.due(release + GUIDE_CHORD_WINDOW), Step::Ignore);
}

#[tokio::test]
async fn menu_navigation_programmatic_acquire_readback_and_loss() {
    let (_daemon, _server, mut lease, device) = setup().await.unwrap();
    let (mut app, guard) = UnixStream::pair().unwrap();
    let client = async {
        wait_for(&device, |m| m.path.is_empty()).await;
        app.write_u8(ACQUIRE).await.unwrap();
        assert_eq!(app.read_u8().await.unwrap(), TAKING);
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        assert_eq!(device.0.lock().unwrap().mode, ON);
        // Host activation overlapping a direct chord reconfirms without
        // starting another epoch or writing the mode a second time.
        app.write_u8(ACQUIRE).await.unwrap();
        assert_eq!(app.read_u8().await.unwrap(), CAPTURED);
        app.write_u8(MAPPED).await.unwrap();
        device.0.lock().unwrap().mode = 0;
        assert!(app.read_u8().await.is_err());
    };
    let (result, _) = timeout(Duration::from_secs(8), async { tokio::join!(lease.run(guard), client) })
        .await.unwrap();
    assert_eq!(result.unwrap_err().to_string(), "menu capture lost");
    lease.restore().await.unwrap();
    let state = device.0.lock().unwrap();
    assert_eq!(state.mode, 0);
    assert_eq!(state.writes, ["temporary", "mode 3", "original"]);
}
