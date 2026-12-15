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

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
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

    fn transitional(&self, active: &str, current: &Self) -> bool {
        (current.yaml == active && current.path == self.path)
            || (current.yaml == self.yaml && current.path.is_empty())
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

// The reader in the GUI process keeps a bounded in-memory receipt. No
// additional bus, task or polling is needed unless the guard dies first.
// The worker may not alter anything until the reader has stored this receipt.
pub(super) const PREPARED: u8 = 204;
pub(super) const TAKING: u8 = 205;
pub(super) const RELEASED: u8 = 206;
pub(super) const PAUSE: u8 = 207;
pub(super) const RESYNC: u8 = 208;
pub(super) const INVALIDATED: u8 = 209;
// Logical close starts returning controls while EGL still owns the surface.
pub(super) const RETIRE: u8 = 210;
const MAX_RECEIPT: usize = 8192;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Receipt {
    unique: String,
    original: State,
    tag: String,
    #[serde(skip)]
    owns_mode: bool,
}

impl Receipt {
    pub(super) fn accept(socket: &mut (impl std::io::Read + std::io::Write)) -> Result<Self> {
        Self::read(socket, STOCK_MAP)
    }

    fn read(socket: &mut (impl std::io::Read + std::io::Write), stock: &str) -> Result<Self> {
        let mut header = [0; 2];
        socket.read_exact(&mut header)?;
        let len = usize::from(u16::from_be_bytes(header));
        if !(1..=MAX_RECEIPT).contains(&len) {
            return Err("bad controller receipt length".into());
        }
        let mut bytes = vec![0; len];
        socket.read_exact(&mut bytes)?;
        let receipt: Self = serde_json::from_slice(&bytes)?;
        receipt.validate(stock)?;
        socket.write_all(&[PREPARED])?;
        Ok(receipt)
    }

    fn validate(&self, stock: &str) -> Result<()> {
        if !self.unique.starts_with(':') || !self.original.eligible(stock) {
            return Err("bad controller receipt".into());
        }
        temporary(&self.original.yaml, &self.tag)?;
        Ok(())
    }

    pub(super) fn update(&mut self, code: u8) -> bool {
        match code {
            TAKING => self.owns_mode = true,
            RELEASED => self.owns_mode = false,
            _ => return false,
        }
        true
    }

    pub(super) fn rescue(self) -> Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async move {
                timeout(Duration::from_secs(4), async move {
                    self.recover(Connection::system().await?, STOCK_MAP).await
                })
                .await?
            })
    }

    async fn recover(self, bus: Connection, stock: &str) -> Result<()> {
        self.validate(stock)?;
        let active = temporary(&self.original.yaml, &self.tag)?;
        let mut lease = Lease {
            bus,
            active,
            unique: self.unique,
            original: self.original,
            attempted: true,
            owns_mode: self.owns_mode,
            #[cfg(test)]
            mock: stock != STOCK_MAP,
        };
        lease.restore().await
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
    fn receipt(&self, tag: &str) -> Result<Receipt> {
        if self.active != temporary(&self.original.yaml, tag)? {
            return Err("controller receipt mismatch".into());
        }
        Ok(Receipt {
            unique: self.unique.clone(),
            original: self.original.clone(),
            tag: tag.into(),
            owns_mode: false,
        })
    }
    pub(super) async fn handshake(&self, socket: &mut UnixStream, tag: &str) -> Result<()> {
        let bytes = serde_json::to_vec(&self.receipt(tag)?)?;
        if bytes.len() > MAX_RECEIPT {
            return Err("oversized controller receipt".into());
        }
        socket.write_u16(u16::try_from(bytes.len())?).await?;
        socket.write_all(&bytes).await?;
        if socket.read_u8().await? != PREPARED {
            return Err("reader not ready".into());
        }
        Ok(())
    }
    fn verified_file(&self) -> bool {
        #[cfg(test)]
        if self.mock {
            return true;
        }
        stock_disk()
    }
    async fn identified(&self) -> Result<State> {
        if self.unique != owner(&self.bus).await? {
            return Err("InputPlumber instance changed".into());
        }
        let state = State::read(&proxy(&self.bus, &self.unique).await?).await?;
        if self.original.name != state.name || self.original.dbus != state.dbus {
            return Err("controller identity changed".into());
        }
        Ok(state)
    }
    async fn current(&self) -> Result<State> {
        let state = self.identified().await?;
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
    async fn capture(&mut self, on: bool, channel: Option<&mut UnixStream>) -> Result<()> {
        let s = if on { self.current().await? } else { self.identified().await? };
        if !self.owns(&s) || s.mode != if on { 0 } else { ON } {
            return Err("input ownership changed".into());
        }
        let desired = if on { ON } else { 0 };
        // If killed during the property write the GUI must know which mode
        // we could have acquired. Announce only after checking the old mode.
        if on && let Some(socket) = channel {
            socket.write_u8(TAKING).await?;
        }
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
            // The session guard may have removed its xb360 target first.
            // Neither the stock profile nor our copy declares target_devices.
            // Never write a target list during recovery. Still pin the daemon,
            // composite device, D-Bus target and exact per-game profile.
            let s = self.identified().await?;
            if self.original_map(&s) {
                // The profile can settle before the interception mode. Our
                // tag is gone, so touching that mode would risk taking over
                // another frontend. Verify convergence without any write.
                if s.mode != self.original.mode {
                    if round < 11 {
                        continue;
                    }
                    return Err("original profile restored, input interception release unconfirmed".into());
                }
                if round < 2 && !requested {
                    continue;
                }
                self.owns_mode = false;
                self.attempted = false;
                return Ok(());
            }
            if !self.owns(&s) {
                // The service updates the two profile properties asynchronously.
                // Only a restore we requested can explain a split profile/path pair.
                // This grants another read inside the existing loop, never a write.
                if round < 3 || (requested && self.original.transitional(&self.active, &s) && round < 11) {
                    continue;
                }
                return Err("mapping replaced externally, skipping restore".into());
            }
            if self.owns_mode && s.mode == ON {
                self.capture(false, None).await?;
            } else if s.mode != 0 {
                return Err("another interceptor is active".into());
            }
            if requested {
                continue;
            }
            if !self.verified_file() {
                return Err("system profile changed during use".into());
            }
            let check = self.identified().await?;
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
        let mut paused = false;
        let mut retiring = false;
        let mut cutoff = None;
        loop {
            let next = gate.deadline();
            let step = tokio::select! {
                biased;
                _=changes.next()=>return Err("InputPlumber left".into()),
                result=channel.read_u8()=>match result{
                    Ok(command @ (PAUSE | RESYNC)) => {
                        // EGL teardown may finish before the closing button
                        // is up. Keep the original bounded release deadline.
                        let finishing = std::mem::take(&mut retiring);
                        if finishing && command == RESYNC && gate.draining() {
                            timeout(Duration::from_secs(1), channel.write_u8(INVALIDATED)).await??;
                            continue;
                        }
                        gate.invalidate();
                        paused = command == PAUSE;
                        // Use the existing lease exclusively. No write when
                        // idle, no re-arm, and never release another owner.
                        timeout(Duration::from_secs(2), async {
                            if self.owns_mode {
                                self.capture(false, None).await?;
                                channel.write_u8(RELEASED).await?;
                            }
                            if !paused {
                                let current = self.current().await?;
                                if !self.owns(&current) || current.mode != 0 {
                                    return Err("menu ownership changed during sleep".into());
                                }
                                // The reply and InputEvent share one bus
                                // sequence. Ignore signals queued before it.
                                let reply = d.call_method("GetNameOwner", &(BUS,)).await?;
                                if reply.header().sender().map(|s| s.as_str()) != Some("org.freedesktop.DBus")
                                    || reply.body().deserialize::<String>()? != self.unique {
                                    return Err("InputPlumber owner changed during sleep".into());
                                }
                                cutoff = Some(reply.recv_position());
                            }
                            channel.write_u8(INVALIDATED).await?;
                            Ok::<_, Box<dyn std::error::Error>>(())
                        }).await??;
                        continue;
                    }
                    Ok(MAPPED)=>{gate.mapped();continue;}
                    Ok(ACK)=>{gate.ack();continue;}
                    Ok(RETIRE)=>{
                        retiring = true;
                        gate.closed(Instant::now())
                    }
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
                    if paused || (retiring && !gate.draining()) || cutoff.is_some_and(|at| m.recv_position() <= at) {
                        gate.discard(action, value);
                        continue;
                    }
                    gate.event(action,value,Instant::now())
                },
            };
            match step {
                Step::Ignore => {}
                Step::Acquire => timeout(Duration::from_secs(1), self.capture(true, Some(&mut channel))).await??,
                Step::Release => {
                    timeout(Duration::from_secs(1), self.capture(false, None)).await??;
                    timeout(Duration::from_secs(1), channel.write_u8(RELEASED)).await??;
                }
                Step::Key(key) => timeout(Duration::from_secs(1), channel.write_u8(key as u8)).await??,
                Step::Abort => return Err("menu did not respond or emergency return requested".into()),
            }
        }
    }
}

#[test]
fn transitional_profile_requires_a_known_half_of_the_requested_restore() {
    let original = State {
        name: "fixture".into(), targets: vec![], dbus: vec![], mode: 0,
        path: "fixture".into(), yaml: "old".into(),
    };
    let mut current = original.clone();
    assert!(!original.transitional("tagged", &current));
    current.yaml = "tagged".into();
    assert!(original.transitional("tagged", &current));
    current.path.clear();
    assert!(!original.transitional("tagged", &current));
    current.yaml = original.yaml.clone();
    assert!(original.transitional("tagged", &current));
    current.path = "custom".into();
    assert!(!original.transitional("tagged", &current));
    current.path = original.path.clone();
    current.yaml = "external".into();
    assert!(!original.transitional("tagged", &current));
}

#[cfg(test)]
mod tests;
