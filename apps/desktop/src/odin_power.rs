//! Armada Power on the Odin 3. Use the daemon's effective settings rather
//! than invoking the plugin's repair-on-read configuration code.
use serde::Serialize;
use std::{collections::HashMap, time::Duration};
use zbus::{
    Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

const POWER: &str = "org.armada.Power";
const OBJECT: &str = "/org/armada/Power";
const IFACE: &str = "org.armada.Power1";
const PPD: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const LOGIN: &str = "org.freedesktop.login1";
const DBUS: &str = "org.freedesktop.DBus";
const PROPS: &str = "org.freedesktop.DBus.Properties";
const POWERD_SHA: &str = "33ee6754a34859e2093b68ec3a5680fc548435bed26cc670f1dfc9713ba51340";
const SOCKET: &str = "/run/dbus/system_bus_socket";
type Dict = HashMap<String, OwnedValue>;
type Result<T> = std::result::Result<T, Issue>;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum Issue {
    Offline,
    Changed,
    Invalid,
    Denied,
    Unconfirmed,
}
impl From<zbus::Error> for Issue {
    fn from(_: zbus::Error) -> Self {
        Self::Offline
    }
}

#[derive(Debug, Clone, Copy, Serialize, Eq, PartialEq)]
pub(crate) enum Profile {
    Eco,
    Balanced,
    Performance,
}
impl Profile {
    pub(crate) const ALL: [Self; 3] = [Self::Eco, Self::Balanced, Self::Performance];
    fn ppd(self) -> &'static str {
        match self {
            Self::Eco => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        Self::ALL.into_iter().find(|p| p.ppd() == s).ok_or(Issue::Invalid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) enum Domain {
    Game,
    Desktop,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Screen {
    domain: Domain,
    path: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub(crate) struct Snapshot {
    pub active: Profile,
    pub default: Profile,
    pub domain: Option<Domain>,
    pub suspended: bool,
    pub held: bool,
    pub verified: bool,
    pub cpu_khz: [u32; 2],
    pub governor: String,
    pub gpu_mhz: [u32; 2],
    pub manual: bool,
    pub fan: Option<(u32, u32)>,
    pub temperature: u32,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    screen: Option<Screen>,
}

impl Snapshot {
    pub(crate) fn editable(&self) -> bool {
        self.verified && self.domain.is_some() && !self.suspended && !self.held
    }
}

async fn owner(bus: &Connection, name: &str) -> Result<String> {
    Ok(bus
        .call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "GetNameOwner", &(name,))
        .await?
        .body()
        .deserialize()?)
}
async fn prop(bus: &Connection, name: &str, path: &str, iface: &str, key: &str) -> Result<OwnedValue> {
    Ok(bus
        .call_method(Some(name), path, Some(PROPS), "Get", &(iface, key))
        .await?
        .body()
        .deserialize()?)
}
async fn props(bus: &Connection, name: &str, path: &str, iface: &str) -> Result<Dict> {
    Ok(bus
        .call_method(Some(name), path, Some(PROPS), "GetAll", &(iface,))
        .await?
        .body()
        .deserialize()?)
}
fn take<T: TryFrom<OwnedValue>>(dict: &mut Dict, key: &str) -> Result<T> {
    T::try_from(dict.remove(key).ok_or(Issue::Invalid)?).map_err(|_| Issue::Invalid)
}
fn word(dict: &mut Dict, key: &str) -> Result<String> {
    let text: String = take(dict, key)?;
    if text.is_empty() || text.len() > 80 || text.chars().any(char::is_control) {
        return Err(Issue::Invalid);
    }
    Ok(text)
}
async fn seat(bus: &Connection) -> Result<Screen> {
    let session = prop(
        bus,
        LOGIN,
        "/org/freedesktop/login1/seat/seat0",
        "org.freedesktop.login1.Seat",
        "ActiveSession",
    )
    .await?;
    let (_, path): (String, OwnedObjectPath) = session.try_into().map_err(|_| Issue::Invalid)?;
    if !path.as_str().starts_with("/org/freedesktop/login1/session/") {
        return Err(Issue::Invalid);
    }
    let iface = "org.freedesktop.login1.Session";
    let mut session = props(bus, LOGIN, path.as_str(), iface).await?;
    if !take::<bool>(&mut session, "Active")?
        || word(&mut session, "Class")? != "user"
        || !matches!(word(&mut session, "Type")?.as_str(), "wayland" | "x11")
    {
        return Err(Issue::Invalid);
    }
    let (uid, _): (u32, OwnedObjectPath) = take(&mut session, "User")?;
    if uid != unsafe { libc::geteuid() } {
        return Err(Issue::Invalid);
    }
    // armada-powerd's session_mode keys on logind's Desktop string.
    // The compositor name, XDG_CURRENT_DESKTOP and argv are not equivalent.
    let domain = match take::<String>(&mut session, "Desktop")?.as_str() {
        "gamescope" => Domain::Game,
        _ => Domain::Desktop,
    };
    Ok(Screen {
        domain,
        path: path.to_string(),
    })
}
fn decode(
    mut power: Dict,
    mut state: Dict,
    mut ppd: Dict,
    unique: String,
    screen: Option<Screen>,
    verified: bool,
) -> Result<Snapshot> {
    let labels: Vec<String> = take(&mut power, "AvailableProfiles")?;
    let identify = |label: String| {
        labels
            .iter()
            .position(|s| *s == label)
            .and_then(|i| Profile::ALL.get(i))
            .copied()
            .ok_or(Issue::Invalid)
    };
    if labels.len() != 3
        || labels
            .iter()
            .any(|s| s.is_empty() || s.len() > 80 || labels.iter().filter(|v| *v == s).count() != 1)
        || word(&mut ppd, "Version")? != "armada-powerd"
    {
        return Err(Issue::Invalid);
    }
    let active = Profile::parse(&word(&mut ppd, "ActiveProfile")?)?;
    if identify(word(&mut state, "profile")?)? != active || identify(word(&mut power, "Profile")?)? != active {
        return Err(Issue::Changed);
    }
    let default = identify(word(&mut state, "default_profile")?)?;
    let held = !take::<Vec<Dict>>(&mut ppd, "ActiveProfileHolds")?.is_empty();
    let mut caps: HashMap<String, u32> = take(&mut state, "cpu_caps")?;
    let cpu_khz = [
        caps.remove("policy0").ok_or(Issue::Invalid)?,
        caps.remove("policy6").ok_or(Issue::Invalid)?,
    ];
    let governor = word(&mut power, "CpuScalingGovernor")?;
    let manual = match word(&mut state, "gpu_level")?.as_str() {
        "auto" => false,
        "manual" => true,
        _ => return Err(Issue::Invalid),
    };
    let gpu_mhz: [u32; 2] = if manual {
        [take(&mut state, "manual_gpu_clock")?; 2]
    } else {
        [take(&mut state, "gpu_auto_min")?, take(&mut state, "gpu_auto_max")?]
    };
    let fan = match word(&mut state, "fan_mode")?.as_str() {
        "managed" => Some((take(&mut state, "fan_rpm")?, take(&mut state, "fan_pwm")?)),
        "unavailable" => None,
        _ => return Err(Issue::Invalid),
    };
    let temperature = take(&mut state, "temperature")?;
    if !caps.is_empty()
        || cpu_khz.iter().any(|n| *n > 10_000_000)
        || gpu_mhz[1] > 5000
        || gpu_mhz[0] > gpu_mhz[1]
        || fan.is_some_and(|(rpm, pwm)| rpm > 100_000 || pwm > 255)
        || temperature > 200
    {
        return Err(Issue::Invalid);
    }
    Ok(Snapshot {
        active,
        default,
        domain: screen.as_ref().map(|s| s.domain),
        held,
        suspended: take(&mut state, "suspended")?,
        verified,
        cpu_khz,
        governor,
        manual,
        gpu_mhz,
        fan,
        temperature,
        owner: unique,
        screen,
    })
}
fn known_daemon() -> bool {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open("/usr/libexec/armada/armada-powerd")
    else {
        return false;
    };
    if !file
        .metadata()
        .is_ok_and(|s| s.is_file() && s.uid() == 0 && s.mode() & 0o022 == 0 && s.len() <= 256 * 1024)
    {
        return false;
    }
    let mut raw = vec![];
    file.take(256 * 1024 + 1).read_to_end(&mut raw).is_ok() && format!("{:x}", Sha256::digest(raw)) == POWERD_SHA
}

async fn sample(bus: &Connection, screen: Option<Screen>, verified: bool, service_uid: u32) -> Result<Snapshot> {
    // Resolve both aliases first. Address the existing unique peer directly.
    // Do not auto-start a missing service or follow a replacement on a write.
    let unique = owner(bus, POWER).await?;
    if !unique.starts_with(':') || owner(bus, PPD).await? != unique {
        return Err(Issue::Changed);
    }
    let uid: u32 = bus
        .call_method(
            Some(DBUS),
            "/org/freedesktop/DBus",
            Some(DBUS),
            "GetConnectionUnixUser",
            &(&unique,),
        )
        .await?
        .body()
        .deserialize()?;
    if uid != service_uid {
        return Err(Issue::Invalid);
    }
    let status: Dict = bus
        .call_method(Some(unique.as_str()), OBJECT, Some(IFACE), "GetStatus", &())
        .await?
        .body()
        .deserialize()?;
    let power = props(bus, &unique, OBJECT, IFACE).await?;
    let ppd = props(bus, &unique, PPD_PATH, PPD).await?;
    decode(power, status, ppd, unique, screen, verified)
}

async fn observe(bus: &Connection) -> Result<Snapshot> {
    let verified = tokio::task::spawn_blocking(known_daemon).await.unwrap_or(false);
    let screen = seat(bus).await.ok();
    sample(bus, screen, verified, 0).await
}

async fn connect() -> Result<Connection> {
    // No environment-supplied bus for hardware services. A rehearsal without
    // the physical system bus cannot reach the device.
    Ok(zbus::connection::Builder::address(format!("unix:path={SOCKET}").as_str())?
        .build()
        .await?)
}

pub(crate) async fn read() -> Result<Snapshot> {
    tokio::time::timeout(Duration::from_secs(2), async { observe(&connect().await?).await })
        .await
        .map_err(|_| Issue::Offline)?
}

/// Stable parts of the read used to confirm a change. Temperature, fan RPM
/// and PWM may move while the user is deciding.
fn same_context(a: &Snapshot, b: &Snapshot) -> bool {
    a.editable() && b.editable() && a.owner == b.owner && a.screen == b.screen
}
async fn change(bus: &Connection, expected: &Snapshot, target: Profile, now: &Snapshot) -> Result<()> {
    if !same_context(expected, now)
        || now.active != expected.active
        || now.active == target
        || now.default != expected.default
        || now.manual != expected.manual
        || now.cpu_khz != expected.cpu_khz
        || now.gpu_mhz != expected.gpu_mhz
        || now.governor != expected.governor
    {
        return Err(Issue::Changed);
    }
    // The daemon releases holds when changing the saved profile. Re-check
    // them immediately before Set, even if GetAll returned no holds.
    let peer = now.owner.as_str();
    let holds: Vec<Dict> = prop(bus, peer, PPD_PATH, PPD, "ActiveProfileHolds")
        .await?
        .try_into()
        .map_err(|_| Issue::Invalid)?;
    if !holds.is_empty() {
        return Err(Issue::Changed);
    }
    let value = zbus::zvariant::Value::from(target.ppd());
    match bus
        .call_method(Some(peer), PPD_PATH, Some(PROPS), "Set", &(PPD, "ActiveProfile", value))
        .await
    {
        Ok(_) => Ok(()),
        Err(zbus::Error::MethodError(_, _, _)) => Err(Issue::Denied),
        Err(_) => Err(Issue::Unconfirmed),
    }
}
fn confirm(expected: &Snapshot, target: Profile, after: Snapshot) -> Result<Snapshot> {
    if after.active != target || !same_context(expected, &after) {
        return Err(Issue::Unconfirmed);
    }
    Ok(after)
}

pub(crate) async fn apply(expected: Snapshot, target: Profile) -> Result<Snapshot> {
    let (bus, now) = tokio::time::timeout(Duration::from_secs(2), async {
        let bus = connect().await?;
        let now = observe(&bus).await?;
        Ok::<_, Issue>((bus, now))
    })
    .await
    .map_err(|_| Issue::Offline)??;
    tokio::time::timeout(Duration::from_secs(3), async {
        change(&bus, &expected, target, &now).await?;
        let after = observe(&bus).await.map_err(|_| Issue::Unconfirmed)?;
        confirm(&expected, target, after)
    })
    .await
    .map_err(|_| Issue::Unconfirmed)?
}

/// Diagnostic mode has no mutating operation or profile argument.
#[cfg(target_arch = "aarch64")]
pub(crate) fn report() -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    let Ok(snapshot) = rt.block_on(read()) else { return false };
    let Ok(text) = serde_json::to_string(&snapshot) else {
        return false;
    };
    println!("{text}");
    true
}

pub(crate) fn demo() -> Result<Snapshot> {
    use std::{env, path::Path};
    if ![
        "AURORA_ISOLATED_PROBE",
        "AURORA_MENU_PROBE",
        "AURORA_WAYLAND_PROBE",
        "AURORA_POWER_FIXTURE",
    ]
    .iter()
    .all(|name| env::var(name).as_deref() == Ok("1"))
        || env::var("HOME").as_deref() != Ok("/tmp/home")
        || env::var("XDG_RUNTIME_DIR").as_deref() != Ok("/tmp/run")
        || [SOCKET, "/dev/input", "/dev/dri/card1"]
            .iter()
            .any(|path| Path::new(path).exists())
    {
        return Err(Issue::Offline);
    }
    Ok(Snapshot {
        active: Profile::Balanced,
        default: Profile::Balanced,
        domain: Some(Domain::Desktop),
        suspended: false,
        held: false,
        verified: true,
        cpu_khz: [2745600, 3072000],
        governor: "performance".into(),
        gpu_mhz: [160, 1100],
        manual: false,
        fan: Some((0, 0)),
        temperature: 43,
        owner: String::new(),
        screen: None,
    })
}

#[cfg(test)]
mod tests;
