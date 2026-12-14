//! InputPlumber v0.83.0. Only enter from the dedicated game child. Never
//! edit a profile file, start the service or replace a custom controller map.
use super::gate::{Gate, Step};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{sleep, timeout},
};
use zbus::{Connection, Proxy, proxy::CacheProperties};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BUS: &str = "org.shadowblip.InputPlumber";
const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
const COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";
const EVENT: &str = "org.shadowblip.Input.DBusDevice";
const PATH: &str = "/usr/share/inputplumber/profiles/default.yaml";
// The distro file and InputPlumber's normalized copy are two different
// objects. Pin both. An upgrade or customization needs fresh verification.
const STOCK_FILE: &str = "f73795f5292f21ea183add122d88dbdf02dfd2f3f7df8227f5b72fc5da92df40";
const STOCK_MAP: &str = "600cf1092f475ed9155b3868bd5f1c72f6431d29a2ede98ea60fcf2478ea7efb";
const ON: u32 = 3; // GamepadOnly, never intercept the keyboard or mouse.
pub(super) const MAPPED: u8 = 201;
pub(super) const ACK: u8 = 202;
pub(super) const CLOSED: u8 = 203;
const EXTRA: &str = "- name: AuroraGuide\n  source_event:\n    gamepad:\n      button: Guide\n  target_events:\n  - dbus: ui_guide\n- name: AuroraQuick\n  source_event:\n    gamepad:\n      button: QuickAccess\n  target_events:\n  - dbus: ui_quick\n";

fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}

fn stock_disk() -> bool {
    let Ok(m) = std::fs::symlink_metadata(PATH) else {
        return false;
    };
    m.file_type().is_file() && m.len() == 1888 && std::fs::read(PATH).is_ok_and(|b| digest(&b) == STOCK_FILE)
}

fn temporary(original: &str, tag: &str) -> Result<String> {
    const HEADER: &str = "version: 1\nkind: DeviceProfile\nname: Default\nmapping:\n";
    if !original.starts_with(HEADER)
        || !original.ends_with('\n')
        || tag.len() != 24
        || !tag.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("unexpected profile schema".into());
    }
    Ok(format!(
        "{}{EXTRA}",
        original.replacen("name: Default\n", &format!("name: AuroraMenu-{tag}\n"), 1)
    ))
}

async fn dbus(bus: &Connection) -> Result<Proxy<'_>> {
    Ok(Proxy::new(bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus").await?)
}

async fn owner(bus: &Connection) -> Result<String> {
    Ok(dbus(bus).await?.call("GetNameOwner", &(BUS,)).await?)
}

async fn proxy<'a>(bus: &Connection, unique: &'a str) -> Result<Proxy<'a>> {
    Ok(zbus::proxy::Builder::<Proxy>::new(bus)
        .destination(unique)?
        .path(DEVICE)?
        .interface(COMPOSITE)?
        .cache_properties(CacheProperties::No)
        .build()
        .await?)
}

#[derive(Debug)]
struct State {
    name: String,
    targets: Vec<String>,
    dbus: Vec<String>,
    mode: u32,
    path: String,
    yaml: String,
}

impl State {
    async fn read(p: &Proxy<'_>) -> Result<Self> {
        let mut targets: Vec<String> = p.get_property("TargetDevices").await?;
        targets.sort_unstable();
        Ok(Self {
            name: p.get_property("Name").await?,
            targets,
            dbus: p.get_property("DbusDevices").await?,
            mode: p.get_property("InterceptMode").await?,
            path: p.get_property("ProfilePath").await?,
            yaml: p.call("GetProfileYaml", &()).await?,
        })
    }

    fn same_device(&self, current: &Self) -> bool {
        self.name == current.name && self.dbus == current.dbus && self.targets == current.targets
    }

    fn eligible(&self, stock: &str) -> bool {
        self.name == "AYN Odin 3"
            && self.mode == 0
            && self.path == PATH
            && self.dbus.len() == 1
            && self.dbus[0].starts_with("/org/shadowblip/InputPlumber/devices/target/dbus")
            && self
                .targets
                .iter()
                .any(|d| d.starts_with("/org/shadowblip/InputPlumber/devices/target/gamepad"))
            && digest(self.yaml.as_bytes()) == stock
    }
}

pub(super) struct Lease {
    bus: Connection,
    unique: String,
    original: State,
    active: String,
    owns_mode: bool,
    attempted: bool,
    #[cfg(test)]
    mock: bool,
}

impl Lease {
    pub(super) async fn new(bus: Connection, tag: &str) -> Result<Self> {
        if !stock_disk() {
            return Err("unverified system profile".into());
        }
        Self::prepare(bus, tag, STOCK_MAP).await
    }
    async fn prepare(bus: Connection, tag: &str, stock: &str) -> Result<Self> {
        let unique = owner(&bus).await?;
        let original = State::read(&proxy(&bus, &unique).await?).await?;
        if !original.eligible(stock) {
            return Err("controller or active map not eligible".into());
        }
        let active = temporary(&original.yaml, tag)?;
        Ok(Self {
            bus,
            unique,
            original,
            active,
            owns_mode: false,
            attempted: false,
            #[cfg(test)]
            mock: stock != STOCK_MAP,
        })
    }
    fn verified_file(&self) -> bool {
        #[cfg(test)]
        if self.mock {
            return true;
        }
        stock_disk()
    }
    async fn current(&self) -> Result<State> {
        if self.unique != owner(&self.bus).await? {
            return Err("InputPlumber instance changed".into());
        }
        let state = State::read(&proxy(&self.bus, &self.unique).await?).await?;
        if !self.original.same_device(&state) {
            return Err("controller targets changed".into());
        }
        Ok(state)
    }
    fn original_map(&self, s: &State) -> bool {
        s.yaml == self.original.yaml && s.path == self.original.path
    }
    fn owns(&self, s: &State) -> bool {
        s.yaml == self.active && s.path.is_empty()
    }
    async fn arm(&mut self) -> Result<()> {
        let before = self.current().await?;
        if !self.original_map(&before) || before.mode != 0 || !self.verified_file() {
            return Err("profile changed before setup".into());
        }
        self.attempted = true;
        let p = proxy(&self.bus, &self.unique).await?;
        p.call::<_, _, ()>("LoadProfileFromYaml", &(self.active.as_str(),)).await?;
        for _ in 0..12 {
            let now = self.current().await?;
            if self.owns(&now) && now.mode == 0 {
                return Ok(());
            }
            sleep(Duration::from_millis(35)).await;
        }
        Err("temporary button mapping not confirmed".into())
    }
    async fn capture(&mut self, on: bool) -> Result<()> {
        let s = self.current().await?;
        if !self.owns(&s) || s.mode != if on { 0 } else { ON } {
            return Err("input ownership changed".into());
        }
        let desired = if on { ON } else { 0 };
        self.owns_mode = true; // A timed-out write can still have taken effect.
        let p = proxy(&self.bus, &self.unique).await?;
        p.set_property("InterceptMode", desired).await?;
        if p.get_property::<u32>("InterceptMode").await? != desired {
            return Err("interception was not confirmed".into());
        }
        self.owns_mode = on;
        Ok(())
    }

    pub(super) async fn restore(&mut self) -> Result<()> {
        if !self.attempted {
            return Ok(());
        }
        let mut requested = false;
        for round in 0..12 {
            if round != 0 {
                sleep(Duration::from_millis(60)).await;
            }
            let s = self.current().await?;
            if self.original_map(&s) {
                if round < 2 && !requested {
                    continue;
                }
                self.attempted = false;
                return Ok(());
            }
            if !self.owns(&s) {
                // The service updates the two profile properties asynchronously.
                if round < 3 {
                    continue;
                }
                return Err("mapping replaced externally, skipping restore".into());
            }
            if self.owns_mode && s.mode == ON {
                self.capture(false).await?;
            } else if s.mode != 0 {
                return Err("another interceptor is active".into());
            }
            if requested {
                continue;
            }
            if !self.verified_file() {
                return Err("system profile changed during use".into());
            }
            let check = self.current().await?;
            if !self.owns(&check) || check.mode != 0 {
                continue;
            }
            requested = true;
            proxy(&self.bus, &self.unique)
                .await?
                .call::<_, _, ()>("LoadProfilePath", &(PATH,))
                .await?;
        }
        Err("profile restoration not confirmed".into())
    }

    pub(super) async fn run(&mut self, mut channel: UnixStream) -> Result<()> {
        let bus = self.bus.clone();
        let device = Proxy::new(&bus, self.unique.clone(), self.original.dbus[0].clone(), EVENT).await?;
        // Install the listener before either key is routed away from games.
        let mut events = device.receive_signal("InputEvent").await?;
        let d = dbus(&bus).await?;
        let mut changes = d.receive_signal_with_args("NameOwnerChanged", &[(0, BUS)]).await?;
        timeout(Duration::from_secs(3), self.arm()).await??;
        let mut gate = Gate::default();
        loop {
            let next = gate.deadline();
            let step = tokio::select! {
                _=changes.next()=>return Err("InputPlumber left".into()),
                result=channel.read_u8()=>match result{
                    Ok(MAPPED)=>{gate.mapped();continue;}
                    Ok(ACK)=>{gate.ack();continue;}
                    Ok(CLOSED)=>gate.closed(Instant::now()),
                    _=>return Ok(()),
                },
                _=async{
                    match next{
                        Some(at)=>tokio::time::sleep_until(at.into()).await,
                        None=>std::future::pending::<()>().await,
                    }
                }=>gate.due(Instant::now()),
                m=events.next()=>{
                    let m=m.ok_or("event stream ended")?;
                    let body=m.body();
                    let (action,value):(&str,f64)=body.deserialize()?;
                    gate.event(action,value,Instant::now())
                },
            };
            match step {
                Step::Ignore => {}
                Step::Acquire => timeout(Duration::from_secs(1), self.capture(true)).await??,
                Step::Release => timeout(Duration::from_secs(1), self.capture(false)).await??,
                Step::Key(key) => timeout(Duration::from_secs(1), channel.write_u8(key as u8)).await??,
                Step::Abort => return Err("menu did not respond or emergency return requested".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests;
