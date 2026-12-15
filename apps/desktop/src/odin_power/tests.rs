//! Real wire types on a private daemon, no system bus or real power settings.
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
use zbus::zvariant::Value;
struct Bus(Child);
impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Settings {
    active: Profile,
    writes: Vec<String>,
    hold: bool,
    suspended: bool,
    manual: bool,
    ignore: bool,
}
type Shared = Arc<Mutex<Settings>>;
struct Ppd(Shared);
struct Native(Shared);
fn text(s: &str) -> OwnedValue {
    Value::from(s).try_to_owned().unwrap()
}
fn label(p: Profile) -> &'static str {
    // A user can rename a profile. Do not pass translated labels to Set.
    match p {
        Profile::Eco => "安静",
        Profile::Balanced => "日常",
        Profile::Performance => "全速",
    }
}
#[zbus::interface(name = "org.freedesktop.UPower.PowerProfiles")]
impl Ppd {
    #[zbus(property)]
    fn active_profile(&self) -> String {
        self.0.lock().unwrap().active.ppd().into()
    }
    #[zbus(property)]
    fn set_active_profile(&mut self, p: String) {
        let mut s = self.0.lock().unwrap();
        s.writes.push(p.clone());
        if !s.ignore {
            s.active = Profile::parse(&p).unwrap()
        }
    }
    #[zbus(property)]
    fn active_profile_holds(&self) -> Vec<Dict> {
        if self.0.lock().unwrap().hold {
            vec![Dict::from([("Profile".into(), text("power-saver"))])]
        } else {
            vec![]
        }
    }
    #[zbus(property)]
    fn version(&self) -> &str {
        "armada-powerd"
    }
}
#[zbus::interface(name = "org.armada.Power1")]
impl Native {
    #[zbus(property)]
    fn profile(&self) -> String {
        label(self.0.lock().unwrap().active).into()
    }
    #[zbus(property)]
    fn available_profiles(&self) -> Vec<String> {
        Profile::ALL.into_iter().map(|p| label(p).into()).collect()
    }
    #[zbus(property)]
    fn cpu_scaling_governor(&self) -> &str {
        "performance"
    }
    fn get_status(&self) -> Dict {
        let s = self.0.lock().unwrap();
        let caps = HashMap::from([("policy0".to_string(), 2745600u32), ("policy6".to_string(), 3072000u32)]);
        Dict::from([
            ("profile".into(), text(label(s.active))),
            ("default_profile".into(), text(label(Profile::Balanced))),
            ("cpu_caps".into(), caps.into()),
            ("suspended".into(), s.suspended.into()),
            ("gpu_level".into(), text(if s.manual { "manual" } else { "auto" })),
            ("gpu_auto_min".into(), 160u32.into()),
            ("gpu_auto_max".into(), 1100u32.into()),
            ("manual_gpu_clock".into(), 660u32.into()),
            ("fan_mode".into(), text("managed")),
            ("fan_rpm".into(), 0u32.into()),
            ("fan_pwm".into(), 0u32.into()),
            ("temperature".into(), 43u32.into()),
        ])
    }
}
async fn service() -> (Bus, Connection, Connection, Shared) {
    let mut daemon = Bus(Command::new("/usr/bin/dbus-daemon")
        .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap());
    let mut address = String::new();
    BufReader::new(daemon.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let state = Arc::new(Mutex::new(Settings {
        active: Profile::Balanced,
        writes: vec![],
        hold: false,
        suspended: false,
        manual: false,
        ignore: false,
    }));
    let server = zbus::connection::Builder::address(address.trim())
        .unwrap()
        .name(POWER)
        .unwrap()
        .name(PPD)
        .unwrap()
        .serve_at(OBJECT, Native(state.clone()))
        .unwrap()
        .serve_at(PPD_PATH, Ppd(state.clone()))
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = zbus::connection::Builder::address(address.trim())
        .unwrap()
        .build()
        .await
        .unwrap();
    (daemon, server, client, state)
}
async fn observe_mock(bus: &Connection) -> Snapshot {
    sample(
        bus,
        Some(Screen {
            domain: Domain::Desktop,
            path: "test".into(),
        }),
        true,
        unsafe { libc::geteuid() },
    )
    .await
    .unwrap()
}
#[tokio::test]
async fn successful_read_explicit_switch_and_restore_never_use_labels() {
    let (_d, _s, bus, state) = service().await;
    let initial = observe_mock(&bus).await;
    assert_eq!(initial.active, Profile::Balanced);
    assert_eq!(initial.domain, Some(Domain::Desktop));
    assert_eq!(initial.gpu_mhz, [160, 1100]);
    assert_eq!(initial.cpu_khz, [2745600, 3072000]);
    assert_eq!(initial.fan, Some((0, 0)));
    assert!(state.lock().unwrap().writes.is_empty());
    let mut old = initial.clone();
    for p in [Profile::Performance, Profile::Eco, Profile::Balanced] {
        change(&bus, &old, p, &observe_mock(&bus).await).await.unwrap();
        old = confirm(&old, p, observe_mock(&bus).await).unwrap();
    }
    assert_eq!(old, initial);
    assert_eq!(state.lock().unwrap().writes, ["performance", "power-saver", "balanced"]);
    state.lock().unwrap().manual = true;
    let manual = observe_mock(&bus).await;
    assert_eq!(manual.gpu_mhz, [660, 660]);
    assert!(manual.manual);
}

#[tokio::test]
async fn stale_session_new_peer_hold_suspend_and_ignored_write() {
    let (_d, _s, bus, state) = service().await;
    let before = observe_mock(&bus).await;
    let high = Profile::Performance;
    for n in 0..8 {
        let mut now = before.clone();
        match n {
            0 => now.owner = ":1.99".into(),
            1 => now.screen.as_mut().unwrap().path = "switched".into(),
            2 => now.verified = false,
            3 => now.active = Profile::Eco,
            4 => now.suspended = true,
            5 => now.held = true,
            6 => now.cpu_khz[1] = 1000000,
            _ => now.manual = true,
        }
        assert_eq!(change(&bus, &before, high, &now).await, Err(Issue::Changed));
    }
    state.lock().unwrap().hold = true;
    assert!(!observe_mock(&bus).await.editable());
    assert_eq!(change(&bus, &before, high, &before).await, Err(Issue::Changed));
    {
        let mut s = state.lock().unwrap();
        assert!(s.writes.is_empty());
        s.hold = false;
        s.ignore = true;
    }
    change(&bus, &before, high, &before).await.unwrap();
    assert_eq!(confirm(&before, high, observe_mock(&bus).await), Err(Issue::Unconfirmed));
    assert_eq!(state.lock().unwrap().writes, ["performance"]);
    assert_eq!(
        sample(&bus, None, true, unsafe { libc::geteuid() } ^ 1).await,
        Err(Issue::Invalid)
    );
}
