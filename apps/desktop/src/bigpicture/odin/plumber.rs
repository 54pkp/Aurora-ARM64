//! InputPlumber v0.83.0. Only enter from the dedicated game child. Never
//! edit a profile file, start the service or replace a custom controller map.
use super::{
    controller_target::{
        ARMADA_CONTROLLER_CONF_PATH, ArmadaControllerTarget, DEFAULT_COMPOSITE_DEVICE_PATH,
        TargetSwitchGuard, build_set_target_devices_argv_from_slice,
        build_set_target_devices_argv_preserving_xb360, read_previous_target_or_default,
    },
    gate::{Gate, Key, Step},
    target_evdev::{Sample, TargetEvdev, TargetKind},
};
use futures_util::{
    StreamExt,
    future::{try_join, try_join_all},
};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{sleep, timeout},
};
use zbus::{
    Connection, Proxy,
    proxy::{CacheProperties, MethodFlags},
    zvariant::OwnedValue,
};

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const BUS: &str = "org.shadowblip.InputPlumber";
const DEVICE: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";
const COMPOSITE: &str = "org.shadowblip.Input.CompositeDevice";
const TARGET: &str = "org.shadowblip.Input.Target";
const EVENT: &str = "org.shadowblip.Input.DBusDevice";
const MAX_TARGETS: usize = 16;
const PATH: &str = "/usr/share/inputplumber/profiles/default.yaml";
// The distro file and InputPlumber's normalized copy are two different
// objects. Pin both. An upgrade or customization needs fresh verification.
const STOCK_FILE: &str = "f73795f5292f21ea183add122d88dbdf02dfd2f3f7df8227f5b72fc5da92df40";
const STOCK_MAP: &str = "600cf1092f475ed9155b3868bd5f1c72f6431d29a2ede98ea60fcf2478ea7efb";
const ON: u32 = 3; // GamepadOnly, never intercept the keyboard or mouse.
const TARGET_PAD_PREFIX: &str = "/org/shadowblip/InputPlumber/devices/target/gamepad";
const SHADOW_RETRY_DELAY: Duration = Duration::from_millis(100);
const SHADOW_RETRY_COUNT: u8 = 3;

// A D-Bus target may be announced before its virtual evdev node exists.
// Retry a bounded number of times off the active capture path. A later
// drawer close or RESYNC can retry after a longer unplug, without idle polling.
fn shadow_retry_after(present: bool, remaining: u8, now: Instant) -> Option<(Instant, u8)> {
    (!present && remaining > 0).then_some((now + SHADOW_RETRY_DELAY, remaining))
}
pub(super) const MAPPED: u8 = 201;
pub(super) const ACK: u8 = 202;
pub(super) const CLOSED: u8 = 203;
// v0.83.0 DeviceProfile has one source_event per mapping (multi-source
// chords belong to the device capability map). Forward a resolved Keyboard
// capability even in pass mode. Do NOT map plain West away from the game.
const EXTRA: &str = "- name: AuroraGuide\n  source_event:\n    gamepad:\n      button: Guide\n  target_events:\n  - dbus: ui_guide\n- name: AuroraQuick\n  source_event:\n    gamepad:\n      button: QuickAccess\n  target_events:\n  - dbus: ui_quick\n- name: AuroraKeyboard\n  source_event:\n    gamepad:\n      button: Keyboard\n  target_events:\n  - dbus: ui_osk\n";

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

/// Motion sensor capability inferred read-only from InputPlumber's active target devices.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TargetMotion {
    /// Active virtual gamepad target(s) support HID motion (gyro/accelerometer).
    Supported,
    /// Both a motion-capable target and an Xbox 360 virtual target are exposed.
    MixedWithXbox360,
    /// Only an Xbox 360 virtual gamepad target is exposed (no HID motion report).
    Xbox360VirtualOnly,
    /// No recognized motion-capable or Xbox 360 virtual gamepad target is active.
    NoMotionTarget,
}

#[cfg(test)]
impl TargetMotion {
    /// Returns `true` when at least one active virtual gamepad target exposes
    /// HID motion (gyro/accelerometer) reports.
    pub(super) fn is_motion_capable(self) -> bool {
        matches!(self, Self::Supported | Self::MixedWithXbox360)
    }
}

/// Read-only snapshot of InputPlumber's active composite target profile.
/// Never auto-starts InputPlumber, subscribes to signals, or mutates profiles/targets.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TargetProfile {
    pub(super) device_name: String,
    pub(super) profile_path: String,
    pub(super) target_types: Vec<String>,
    pub(super) motion: TargetMotion,
}

#[cfg(test)]
pub(super) fn is_xbox360_target(kind: &str) -> bool {
    let kind = kind.trim();
    kind.eq_ignore_ascii_case("xb360") || kind.eq_ignore_ascii_case("xbox-360")
}

#[cfg(test)]
pub(super) fn is_motion_capable_target(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "deck-uhid" | "deck" | "ds5" | "ds5-edge" | "ds4" | "switch-pro" | "hori-steam"
    )
}

#[cfg(test)]
fn is_auxiliary_target(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "keyboard" | "mouse" | "dbus" | "touchpad" | "touchscreen"
    )
}

async fn read_property(
    bus: &Connection,
    unique: &str,
    path: &str,
    interface: &str,
    key: &str,
) -> Result<OwnedValue> {
    let p = zbus::proxy::Builder::<Proxy>::new(bus)
        .destination(unique)?
        .path(path)?
        .interface("org.freedesktop.DBus.Properties")?
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    Ok(p.call_with_flags::<_, _, OwnedValue>(
        "Get",
        MethodFlags::NoAutoStart.into(),
        &(interface, key),
    )
    .await?
    .ok_or("missing property reply")?)
}

#[cfg(test)]
impl TargetProfile {
    pub(super) fn from_snapshot(device_name: String, profile_path: String, mut target_types: Vec<String>) -> Self {
        target_types.sort_unstable();
        let has_xb360 = target_types.iter().any(|t| is_xbox360_target(t));
        let has_motion = target_types.iter().any(|t| is_motion_capable_target(t));
        let motion = match (has_motion, has_xb360) {
            (true, false) => TargetMotion::Supported,
            (true, true) => TargetMotion::MixedWithXbox360,
            (false, true) => TargetMotion::Xbox360VirtualOnly,
            (false, false) => TargetMotion::NoMotionTarget,
        };
        Self {
            device_name,
            profile_path,
            target_types,
            motion,
        }
    }

    pub(super) fn has_xbox360_target(&self) -> bool {
        self.target_types.iter().any(|t| is_xbox360_target(t))
    }

    /// Returns `true` when at least one active InputPlumber virtual gamepad
    /// target supports HID motion reports (`deck-uhid`, `ds5`, `ds5-edge`, etc.),
    /// and `false` for non-motion targets (`xb360`, `xbox-series`, `xbox-elite`)
    /// or auxiliary-only profiles.
    pub(super) fn is_motion_capable_target(&self) -> bool {
        self.motion.is_motion_capable()
    }

    /// Concise summary of active gamepad target device types (excluding keyboard/mouse/dbus).
    pub(super) fn gamepad_summary(&self) -> String {
        let mut pads: Vec<&str> = self
            .target_types
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !is_auxiliary_target(s))
            .collect();
        pads.dedup();
        if pads.is_empty() {
            let mut all: Vec<&str> = self
                .target_types
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            all.dedup();
            all.join(", ")
        } else {
            pads.join(", ")
        }
    }

    /// Read the active InputPlumber target profile strictly read-only on `bus`.
    /// Uses `NoAutoStart` and `CacheProperties::No` so it never starts the service,
    /// installs subscriptions, or modifies controller configuration.
    pub(super) async fn inspect(bus: &Connection) -> Result<Self> {
        let d = zbus::proxy::Builder::<Proxy>::new(bus)
            .destination("org.freedesktop.DBus")?
            .path("/org/freedesktop/DBus")?
            .interface("org.freedesktop.DBus")?
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        let unique = d
            .call_with_flags::<_, _, String>("GetNameOwner", MethodFlags::NoAutoStart.into(), &(BUS,))
            .await?
            .ok_or("missing InputPlumber owner reply")?;
        if !unique.starts_with(':') {
            return Err("expected a unique InputPlumber owner".into());
        }
        let ((name, profile_path), paths) = try_join(
            try_join(
                read_property(bus, &unique, DEVICE, COMPOSITE, "Name"),
                read_property(bus, &unique, DEVICE, COMPOSITE, "ProfilePath"),
            ),
            read_property(bus, &unique, DEVICE, COMPOSITE, "TargetDevices"),
        )
        .await?;
        let device_name = String::try_from(name)?;
        let profile_path = String::try_from(profile_path)?;
        let paths = Vec::<String>::try_from(paths)?;
        if paths.len() > MAX_TARGETS
            || !paths.iter().enumerate().all(|(i, p)| !p.is_empty() && !paths[..i].contains(p))
        {
            return Err("invalid InputPlumber target device list".into());
        }
        let types = try_join_all(
            paths
                .iter()
                .map(|path| read_property(bus, &unique, path, TARGET, "DeviceType")),
        )
        .await?;
        let target_types = types
            .into_iter()
            .map(String::try_from)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(Self::from_snapshot(device_name, profile_path, target_types))
    }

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

fn numbered_target(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix).is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

// RESYNC can already have adopted a replacement before its queued owner signal
// arrives. Replaying that notification would discard the live capture receipt.
fn redundant_owner_change(unique: &str, old: &str, new: &str, waiting: bool) -> bool {
    if new.is_empty() { old != unique || waiting } else { new == unique && !waiting }
}

async fn verified_event_fence(d: &Proxy<'_>, unique: &str) -> Result<zbus::Message> {
    let reply = d.call_method("GetNameOwner", &(BUS,)).await?;
    if reply.header().sender().map(|s| s.as_str()) != Some("org.freedesktop.DBus")
        || reply.body().deserialize::<String>()? != unique {
        return Err("InputPlumber owner changed during event resync".into());
    }
    Ok(reply)
}

impl State {
    async fn read(p: &Proxy<'_>) -> Result<Self> {
        let (((mut targets, name), (dbus, mode)), (path, yaml)) = try_join(
            try_join(
                try_join(
                    p.get_property::<Vec<String>>("TargetDevices"),
                    p.get_property::<String>("Name"),
                ),
                try_join(
                    p.get_property::<Vec<String>>("DbusDevices"),
                    p.get_property::<u32>("InterceptMode"),
                ),
            ),
            try_join(
                p.get_property::<String>("ProfilePath"),
                p.call::<_, _, String>("GetProfileYaml", &()),
            ),
        )
        .await?;
        targets.sort_unstable();
        Ok(Self {
            name,
            targets,
            dbus,
            mode,
            path,
            yaml,
        })
    }

    fn same_device(&self, current: &Self) -> bool {
        self.name == current.name && self.dbus == current.dbus && self.targets == current.targets
    }

    fn usable_targets(&self) -> bool {
        !self.targets.is_empty() && self.targets.len() <= MAX_TARGETS
            && self.targets.iter().enumerate().all(|(i, path)| !self.targets[..i].contains(path)
                && path.strip_prefix("/org/shadowblip/InputPlumber/devices/target/")
                    .is_some_and(|leaf| !leaf.is_empty() && leaf.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')))
            && self.targets.iter().any(|p| numbered_target(p, TARGET_PAD_PREFIX))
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
            && numbered_target(&self.dbus[0], "/org/shadowblip/InputPlumber/devices/target/dbus")
            && self.usable_targets()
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
// Programmatic drawer open (e.g. Steamworks OSK) requests gamepad interception.
pub(super) const ACQUIRE: u8 = 211;
// Separate from TAKING (crash recovery intent), MAPPED and ACK (drawing).
pub(super) const CAPTURED: u8 = 212;
const MAX_RECEIPT: usize = 8192;

#[cfg(test)]
type DropRecoveryHook = Box<dyn FnOnce(String, State, String, bool) + Send>;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Receipt {
    unique: String,
    original: State,
    tag: String,
    #[serde(skip)]
    owns_mode: bool,
    #[serde(skip)]
    disarmed: bool,
    #[cfg(test)]
    #[serde(skip)]
    drop_recovery: Option<DropRecoveryHook>,
}

fn run_sync_recovery(unique: String, original: State, tag: String, owns_mode: bool) -> Result<()> {
    let work = move || -> std::result::Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        rt.block_on(async move {
            let receipt = Receipt {
                unique,
                original,
                tag,
                owns_mode,
                disarmed: true,
                #[cfg(test)]
                drop_recovery: None,
            };
            timeout(Duration::from_secs(4), async move {
                let bus = Connection::system().await.map_err(|e| e.to_string())?;
                receipt.recover(bus, STOCK_MAP).await.map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        })
    };
    let outcome = if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::Builder::new()
            .name("odin-receipt-drop".into())
            .spawn(work)
            .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?
            .join()
            .map_err(|_| -> Box<dyn std::error::Error> { "receipt recovery thread panicked".into() })?
    } else {
        work()
    };
    outcome.map_err(|e| -> Box<dyn std::error::Error> { e.into() })
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if self.disarmed || !self.owns_mode {
            return;
        }
        self.disarmed = true;
        self.owns_mode = false;
        #[cfg(test)]
        if let Some(hook) = self.drop_recovery.take() {
            hook(self.unique.clone(), self.original.clone(), self.tag.clone(), true);
            return;
        }
        if let Err(e) = run_sync_recovery(
            self.unique.clone(),
            self.original.clone(),
            self.tag.clone(),
            true,
        ) {
            eprintln!("aurora-menu-input: drop emergency restore: {e}");
        }
    }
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

    pub(super) fn owns_mode(&self) -> bool {
        self.owns_mode
    }

    pub(super) fn update(&mut self, code: u8) -> bool {
        match code {
            TAKING => self.owns_mode = true,
            RELEASED => self.owns_mode = false,
            _ => return false,
        }
        true
    }

    pub(super) fn rescue(mut self) -> Result<()> {
        self.disarmed = true;
        run_sync_recovery(
            self.unique.clone(),
            self.original.clone(),
            self.tag.clone(),
            self.owns_mode,
        )
    }

    async fn recover(mut self, bus: Connection, stock: &str) -> Result<()> {
        self.disarmed = true;
        self.validate(stock)?;
        let active = temporary(&self.original.yaml, &self.tag)?;
        let mut lease = Lease {
            bus,
            active,
            unique: self.unique.clone(),
            tag: self.tag.clone(),
            stock: stock.into(),
            original: self.original.clone(),
            attempted: true,
            owns_mode: self.owns_mode,
            #[cfg(test)]
            mock: stock != STOCK_MAP,
        };
        lease.restore().await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterceptAction {
    /// Device is already in the desired mode under our ownership; skip redundant D-Bus write.
    NoOp,
    /// Transition device to the desired `InterceptMode` via D-Bus.
    Write(u32),
}

fn plan_intercept_transition(
    owns_profile: bool,
    owns_mode: bool,
    current_mode: u32,
    want_on: bool,
) -> Result<InterceptAction> {
    if !owns_profile {
        return Err("input ownership changed".into());
    }
    let desired = if want_on { ON } else { 0 };
    if current_mode == desired {
        if !want_on || owns_mode {
            return Ok(InterceptAction::NoOp);
        }
        return Err("input ownership changed".into());
    }
    let expected_prev = if want_on { 0 } else { ON };
    if current_mode != expected_prev || (!want_on && !owns_mode) {
        return Err("input ownership changed".into());
    }
    Ok(InterceptAction::Write(desired))
}

const RESTORE_MAX_ROUNDS: usize = 12;
const RESTORE_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestorePollDecision {
    Converged,
    RetryAfterPoll,
    ModeUnconfirmed,
}

fn evaluate_original_map_convergence(
    current_mode: u32,
    original_mode: u32,
    round: usize,
    max_rounds: usize,
) -> RestorePollDecision {
    if current_mode == original_mode {
        RestorePollDecision::Converged
    } else if round + 1 < max_rounds {
        RestorePollDecision::RetryAfterPoll
    } else {
        RestorePollDecision::ModeUnconfirmed
    }
}

type TargetJob = Box<dyn FnOnce() + Send>;
static TARGET_WORKER: std::sync::OnceLock<Option<std::sync::mpsc::Sender<TargetJob>>> = std::sync::OnceLock::new();

// Only a successful apply/restore invalidates the reader's target inventory.
fn finish_target_change(result: std::io::Result<std::process::ExitStatus>, reprobe: impl FnOnce()) {
    match result {
        Ok(status) if status.success() => reprobe(),
        Ok(status) => eprintln!("aurora-menu-input: SetTargetDevices exited with {status}"),
        Err(err) => eprintln!("aurora-menu-input: SetTargetDevices failed: {err}"),
    }
}

// Restore the observed pre-switch targets, never a guessed configuration.
// The post-switch endpoint receipt still gates every restore across restarts.
#[derive(Debug)]
struct ObservedSwitch {
    applied_endpoints: Vec<String>,
    original_types: Vec<String>,
    changed_by_game: bool,
}

type TargetReceipt = std::sync::Arc<std::sync::Mutex<Option<ObservedSwitch>>>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetOp { Apply, Restore, Wake }

/// Each game guard owns its own receipt and wake generation. A queued job from
/// a retired owner (or an earlier suspend) cannot reconcile the next game.
pub(super) struct GameTargetWake {
    argv: Vec<String>,
    receipt: TargetReceipt,
    generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl GameTargetWake {
    pub(super) fn cancel(&self) {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    #[cfg(test)]
    pub(super) fn synthetic() -> Self {
        Self { argv: Vec::new(), receipt: Default::default(), generation: Default::default() }
    }

    pub(super) fn queue(&self) {
        let epoch = self.generation.load(std::sync::atomic::Ordering::Acquire);
        spawn_busctl_argv(self.argv.clone(), TargetOp::Wake, self.receipt.clone(),
            Some((self.generation.clone(), epoch)));
    }
}

struct TargetChange {
    wanted: Vec<String>,
    // None for restore. A wake write retains the initial pre-game inventory.
    original: Option<Vec<String>>,
}

fn plan_target_change(op: TargetOp, owned: &mut Option<ObservedSwitch>, live: &super::controller_target::diagnostics::TargetSnapshot,
    desired: &[String]) -> Option<TargetChange> {
    use crate::odin_resume::recovery::{TargetWrite, target_write_plan};
    let equal = |a: &[String], b: &[String]| {
        target_write_plan(true, None, &live.endpoints, a, b) == TargetWrite::Unchanged
    };
    match op {
        TargetOp::Apply if !equal(&live.types, desired) => Some(TargetChange {
            wanted: desired.to_vec(), original: Some(live.types.clone()),
        }),
        TargetOp::Apply => {
            // The target was already right. Capture the original for a future
            // managed wake reset, but an untouched game may never restore.
            *owned = Some(ObservedSwitch { applied_endpoints: live.endpoints.clone(),
                original_types: live.types.clone(), changed_by_game: false });
            None
        }
        TargetOp::Restore => {
            let r = owned.take()?;
            if !r.changed_by_game { return None; }
            (target_write_plan(false, Some(&r.applied_endpoints), &live.endpoints,
                &live.types, &r.original_types) == TargetWrite::Write)
                .then_some(TargetChange { wanted: r.original_types, original: None })
        }
        TargetOp::Wake => {
            let r = owned.as_mut()?; // Only reconcile a verified switch for this game.
            if equal(&live.types, desired) {
                // New D-Bus owner or node paths, but healthy controls. A read-only
                // receipt refresh restores ownership without tearing down input.
                r.applied_endpoints.clone_from(&live.endpoints);
                return None;
            }
            // A different custom composite layout is not a stock sleep reset.
            // Leave it alone unless it is the exact initial observed layout.
            let managed = live.types.iter().any(|id| ArmadaControllerTarget::from_armada_id(id).is_some())
                && live.types.iter().all(|id| ArmadaControllerTarget::from_armada_id(id).is_some()
                    || matches!(id.as_str(), "keyboard" | "mouse" | "touchpad"));
            if !managed && !equal(&live.types, &r.original_types) { return None; }
            Some(TargetChange { wanted: desired.to_vec(), original: Some(r.original_types.clone()) })
        }
    }
}

fn confirm_target_change(before_owner: &str, after: &super::controller_target::diagnostics::TargetSnapshot,
    change: &TargetChange) -> Option<ObservedSwitch> {
    use crate::odin_resume::recovery::{TargetWrite, target_write_plan};
    let original = change.original.as_ref()?;
    (after.owner == before_owner && target_write_plan(true, None, &after.endpoints, &after.types,
        &change.wanted) == TargetWrite::Unchanged).then(|| ObservedSwitch {
            applied_endpoints: after.endpoints.clone(), original_types: original.clone(), changed_by_game: true,
        })
}

// Production FIFO and the offline regression both drive this same transaction.
// Only the inventory, command transport and bounded poll wait are injected.
fn run_target_job(op: TargetOp, receipt: &TargetReceipt, desired: &[String],
    current: impl Fn() -> bool,
    mut snapshot: impl FnMut() -> Option<super::controller_target::diagnostics::TargetSnapshot>,
    mut write: impl FnMut(&str, &[String]) -> bool, mut wait: impl FnMut(Duration)) -> bool {
    if !current() { return false; }
    let Some(live) = snapshot() else { return false; };
    if !current() { return false; }
    let Some(change) = plan_target_change(op, &mut receipt.lock().unwrap_or_else(|e| e.into_inner()),
        &live, desired) else { return false; };
    if !current() || !write(&live.owner, &change.wanted) { return false; }
    if change.original.is_some() {
        // Even if the guard is now retired, finish verifying an accepted write:
        // its FIFO successor is that same guard's restore, not the next game.
        for delay in [0, 35, 90] {
            if delay != 0 { wait(Duration::from_millis(delay)); }
            let Some(after) = snapshot() else { continue; };
            if after.owner != live.owner { break; }
            if let Some(confirmed) = confirm_target_change(&live.owner, &after, &change) {
                *receipt.lock().unwrap_or_else(|e| e.into_inner()) = Some(confirmed);
                break;
            }
        }
    }
    true
}

fn spawn_busctl_argv(argv: Vec<String>, op: TargetOp, receipt: TargetReceipt,
    wake: Option<(std::sync::Arc<std::sync::atomic::AtomicU64>, u64)>) {
    use super::controller_target::diagnostics;
    let Some((program, args)) = argv.split_first() else { return; };
    if program != "busctl" || args.len() < 9 || args[0] != "--system" || args[1] != "call"
        || args[2] != BUS || args[3] != DEVICE || args[4] != COMPOSITE
        || args[5] != "SetTargetDevices" || args[6] != "as"
        || args[7].parse::<usize>().ok() != Some(args.len() - 8) { return; }
    let worker = TARGET_WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<TargetJob>();
        std::thread::Builder::new().name("odin-ip-target".into()).spawn(move || {
            for job in rx { job(); }
        }).ok().map(|_| tx)
    });
    let Some(worker) = worker else {
        eprintln!("aurora-menu-input: target worker unavailable");
        return;
    };
    let mut args = args.to_vec();
    // Apply and restore use the same FIFO. A rejected, unchanged, or externally
    // superseded apply must never give its late Drop permission to replace a pad.
    if worker.send(Box::new(move || {
        let current = || wake.as_ref().is_none_or(|(owner, epoch)|
            owner.load(std::sync::atomic::Ordering::Acquire) == *epoch);
        let desired = args[8..].to_vec();
        let changed = run_target_job(op, &receipt, &desired, current, diagnostics::live_targets,
            |owner, wanted| {
                args.truncate(8);
                args[7] = wanted.len().to_string();
                args.extend(wanted.iter().cloned());
                args[2] = owner.to_owned();
                let result = std::process::Command::new("/usr/bin/busctl")
                    .args(["--timeout=2s", "--auto-start=no", "--allow-interactive-authorization=no"]).args(&args)
                    .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null()).status();
                let mut ok = false;
                finish_target_change(result, || ok = true);
                ok
            }, std::thread::sleep);
        if changed {
            client::pads::soft_reprobe_controllers();
            diagnostics::invalidate();
        }
    })).is_err() {
        eprintln!("aurora-menu-input: target worker stopped");
    }
}

/// A FIFO fence for all previous target switches/restores. No blocking in the
/// UI thread and no fixed sleep; launch against the actual stock state even
/// when busctl failed. Request a frame only once the job has completed.
pub(super) fn target_fence(ctx: &egui::Context) -> Option<std::sync::mpsc::Receiver<()>> {
    let tx = TARGET_WORKER.get()?.as_ref()?;
    let ctx = ctx.clone();
    let (ready, rx) = std::sync::mpsc::channel();
    tx.send(Box::new(move || {
        if ready.send(()).is_ok() { ctx.request_repaint_of(egui::ViewportId::ROOT); }
    })).ok()?;
    Some(rx)
}

/// Apply an InputPlumber v0.83.0 virtual controller target via a custom
/// dispatcher and return an RAII [`TargetSwitchGuard`] that restores the
/// previous target (read strictly read-only from `conf_path`) on drop.
///
/// When `AURORA_ODIN_SESSION=1` (`--odin-controller-guard` active), `"xb360"`
/// is preserved in both the switched and restored target lists so `"xb360"` is
/// never silently dropped from `["deck-uhid", "keyboard", "mouse", "xb360"]`.
pub(crate) fn apply_virtual_controller_target_with<F>(
    composite_path: &str,
    conf_path: &std::path::Path,
    target: ArmadaControllerTarget,
    dispatch: F,
) -> TargetSwitchGuard
where F: FnMut(Vec<String>) + Send + 'static {
    apply_with_recipe(composite_path, conf_path, target, dispatch).0
}

fn apply_with_recipe<F>(composite_path: &str, conf_path: &std::path::Path,
    target: ArmadaControllerTarget, mut dispatch: F) -> (TargetSwitchGuard, Vec<String>)
where F: FnMut(Vec<String>) + Send + 'static {
    let preserve_xb360 = std::env::var("AURORA_ODIN_SESSION").as_deref() == Ok("1");
    let previous = read_previous_target_or_default(conf_path);
    let switch_argv =
        build_set_target_devices_argv_preserving_xb360(composite_path, target, preserve_xb360);
    if !switch_argv.is_empty() { dispatch(switch_argv.clone()); }
    let guard = TargetSwitchGuard::from_previous_target_preserving_xb360(
        composite_path,
        previous,
        target,
        preserve_xb360,
        move |path, prev_targets| {
            let restore_argv = build_set_target_devices_argv_from_slice(path, prev_targets);
            if !restore_argv.is_empty() { dispatch(restore_argv); }
        },
    );
    (guard, switch_argv)
}

/// Apply an InputPlumber v0.83.0 virtual controller target via background
/// `busctl` without blocking UI threads, returning an RAII [`TargetSwitchGuard`]
/// that restores the previous `/etc/armada/controller.conf` target on drop.
pub(crate) fn apply_virtual_controller_target(
    target: ArmadaControllerTarget,
) -> TargetSwitchGuard {
    let receipt = TargetReceipt::default();
    let job = receipt.clone();
    let mut first = true;
    let (mut guard, argv) = apply_with_recipe(
        DEFAULT_COMPOSITE_DEVICE_PATH,
        std::path::Path::new(ARMADA_CONTROLLER_CONF_PATH),
        target,
        move |args| {
            let op = if std::mem::take(&mut first) { TargetOp::Apply } else { TargetOp::Restore };
            spawn_busctl_argv(args, op, job.clone(), None);
        },
    );
    guard.wake = Some(GameTargetWake { argv, receipt, generation: Default::default() });
    guard
}

pub(super) struct Lease {
    bus: Connection,
    unique: String,
    tag: String,
    stock: String,
    original: State,
    active: String,
    owns_mode: bool,
    attempted: bool,
    #[cfg(test)]
    mock: bool,
}

fn apply_acquire_command(
    gate: &mut Gate,
    paused: bool,
    needs_rebind: bool,
    retiring: &mut bool,
    now: Instant,
) -> Step {
    if paused || needs_rebind {
        return Step::Ignore;
    }
    *retiring = false;
    gate.acquire(now)
}

async fn send_key(channel: &mut UnixStream, key: Key) -> Result<()> {
    timeout(Duration::from_secs(1), channel.write_u8(key as u8)).await??;
    if matches!(key, Key::Guide | Key::Quick | Key::Keyboard | Key::Screenshot) {
        eprintln!("aurora-menu-input: emitted Key::{key:?}");
    }
    Ok(())
}

async fn next_shadow(pad: &mut Option<TargetEvdev>) -> std::io::Result<Sample> {
    match pad {
        Some(pad) => pad.next().await,
        None => std::future::pending().await,
    }
}

fn apply_shadow_sample(
    sample: std::io::Result<Sample>, enabled: bool, gate: &mut Gate,
    pad: &mut Option<TargetEvdev>, retry: &mut Option<(Instant, u8)>, now: Instant,
) -> Step {
    match sample {
        Ok(Sample::X(down)) if enabled => gate.target_x_shadow(down, now),
        Ok(Sample::South(down)) if enabled => gate.target_south_shadow(down, now),
        Ok(Sample::Tr(down)) if enabled => gate.target_tr_shadow(down, now),
        Ok(Sample::Baseline(levels)) => {
            gate.reset_target_chords(levels);
            Step::Ignore
        }
        Ok(_) => Step::Ignore,
        Err(_) => {
            // The shadow is optional: ENODEV never invalidates the dbus0 lease.
            *pad = None;
            gate.reset_target_chords((false, false, false));
            *retry = Some((now + SHADOW_RETRY_DELAY, SHADOW_RETRY_COUNT));
            Step::Ignore
        }
    }
}

async fn confirm_capture(
    capture: impl std::future::Future<Output = Result<()>>,
    enabled: bool, gate: &mut Gate, pad: &mut Option<TargetEvdev>,
    retry: &mut Option<(Instant, u8)>,
) -> Result<Step> {
    // Monitor only the verified virtual pad during the D-Bus round trip.
    // A failed/timed-out acquire returns without emitting a pending chord.
    let confirm = timeout(Duration::from_secs(1), capture);
    tokio::pin!(confirm);
    loop {
        tokio::select! {
            biased;
            result = &mut confirm => { result??; break; }
            sample = next_shadow(pad) => {
                let pending = apply_shadow_sample(sample, enabled, gate, pad, retry, Instant::now());
                debug_assert_eq!(pending, Step::Ignore);
            }
        }
    }
    // An ACK can win the biased select over a simultaneously retired
    // optional fd. Retire its levels before that ACK can emit a latched
    // shadow chord. Leave the confirmed D-Bus lease and direct keys alone.
    if let Some(error) = pad.as_ref().and_then(|pad| pad.verify_current().err()) {
        let pending = apply_shadow_sample(Err(error), enabled, gate, pad, retry, Instant::now());
        debug_assert_eq!(pending, Step::Ignore);
    }
    eprintln!("aurora-menu-input: InterceptMode=3 confirmed");
    Ok(gate.captured_chord(Instant::now()))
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
            tag: tag.into(),
            stock: stock.into(),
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
            disarmed: false,
            #[cfg(test)]
            drop_recovery: None,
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
        let p = proxy(&self.bus, &self.unique).await?;
        let (current_owner, state) = try_join(owner(&self.bus), State::read(&p)).await?;
        if self.unique != current_owner {
            return Err("InputPlumber instance changed".into());
        }
        if self.original.name != state.name || self.original.dbus != state.dbus {
            return Err("controller identity changed".into());
        }
        Ok(state)
    }
    async fn current(&self) -> Result<State> {
        let state = self.identified().await?;
        // identified() still pins the service owner, composite name and D-Bus
        // endpoint. Only virtual output nodes may be replaced during startup;
        // the exact stock/tagged map and mode checks still precede writes.
        if !self.original.same_device(&state)
            && !(state.usable_targets() && (self.original_map(&state) || self.owns(&state)))
        {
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
                eprintln!("aurora-menu-input: armed AuroraMenu-{}", self.tag);
                return Ok(());
            }
            sleep(Duration::from_millis(35)).await;
        }
        Err("temporary button mapping not confirmed".into())
    }
    async fn capture(&mut self, on: bool, channel: Option<&mut UnixStream>) -> Result<()> {
        let s = if on { self.current().await? } else { self.identified().await? };
        let desired = match plan_intercept_transition(self.owns(&s), self.owns_mode, s.mode, on)? {
            InterceptAction::NoOp => {
                self.owns_mode = on;
                return Ok(());
            }
            InterceptAction::Write(desired) => desired,
        };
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
        for round in 0..RESTORE_MAX_ROUNDS {
            if round != 0 {
                sleep(RESTORE_POLL_INTERVAL).await;
            }
            // The session guard may have removed its xb360 target first.
            // Neither the stock profile nor our copy declares target_devices.
            // Never write a target list during recovery. Still pin the daemon,
            // composite device, D-Bus target and exact per-game profile.
            let s = self.identified().await?;
            if self.original_map(&s) {
                // The profile can settle before the interception mode. Our
                // tag is gone, so touching that mode would risk taking over
                // another frontend. Verify convergence without any write, and
                // return immediately on round 0 once mode has already converged.
                match evaluate_original_map_convergence(
                    s.mode,
                    self.original.mode,
                    round,
                    RESTORE_MAX_ROUNDS,
                ) {
                    RestorePollDecision::Converged => {
                        self.owns_mode = false;
                        self.attempted = false;
                        return Ok(());
                    }
                    RestorePollDecision::RetryAfterPoll => continue,
                    RestorePollDecision::ModeUnconfirmed => {
                        return Err(
                            "original profile restored, input interception release unconfirmed"
                                .into(),
                        );
                    }
                }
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
            } else if s.mode == 0 {
                self.owns_mode = false;
            } else {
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

    /// Re-bind `CompositeDevice0` cleanly after an InputPlumber D-Bus restart or
    /// target-list refresh across suspend/resume, instead of permanently latching
    /// failure on `RESYNC`.
    async fn rebind_after_restart(&mut self) -> Result<()> {
        let new_owner = owner(&self.bus).await?;
        let p = proxy(&self.bus, &new_owner).await?;
        let mut fresh = State::read(&p).await?;
        // SetTargetDevices can briefly withdraw the old virtual targets before
        // publishing the new ones. Poll read-only inside the outer 3s budget.
        for _ in 0..8 {
            if fresh.name != self.original.name || (!fresh.dbus.is_empty() && fresh.usable_targets()) { break; }
            sleep(Duration::from_millis(35)).await;
            fresh = State::read(&p).await?;
        }
        drop(p);
        if fresh.name != self.original.name
            || fresh.dbus.len() != 1
            || !numbered_target(&fresh.dbus[0], "/org/shadowblip/InputPlumber/devices/target/dbus")
        {
            return Err("controller identity changed after InputPlumber restart".into());
        }
        if fresh.eligible(&self.stock) {
            self.unique = new_owner;
            self.original = fresh;
            self.active = temporary(&self.original.yaml, &self.tag)?;
            self.owns_mode = false;
            self.attempted = false;
            self.arm().await?;
        } else if new_owner == self.unique && self.owns(&fresh) && fresh.mode == 0 && fresh.usable_targets() {
            self.unique = new_owner;
            self.original.targets = fresh.targets;
            self.original.dbus = fresh.dbus;
            self.owns_mode = false;
        } else {
            return Err("menu ownership changed during sleep or InputPlumber restart".into());
        }
        Ok(())
    }

    async fn find_target_evdev(&self) -> Option<TargetEvdev> {
        // The private-bus mocks must not inspect the host's input devices.
        #[cfg(test)]
        if self.mock {
            return None;
        }
        let state = self.current().await.ok()?;
        if !self.owns(&state) || !state.usable_targets() || (state.mode != 0 && !(self.owns_mode && state.mode == ON)) {
            return None;
        }
        let pad_paths = state.targets.iter().filter(|path| {
            path.strip_prefix(TARGET_PAD_PREFIX)
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        });
        let types = try_join_all(
            pad_paths.map(|path| read_property(&self.bus, &self.unique, path, TARGET, "DeviceType")),
        )
        .await
        .ok()?;
        // Make sure neither the owner nor its target list changed while
        // collecting the per-target types. Never use a stale cached path.
        let mut current_paths = Vec::<String>::try_from(
            read_property(&self.bus, &self.unique, DEVICE, COMPOSITE, "TargetDevices")
                .await
                .ok()?,
        )
        .ok()?;
        current_paths.sort_unstable();
        if current_paths != state.targets || owner(&self.bus).await.ok()? != self.unique {
            return None;
        }
        let kinds: Vec<_> = types
            .into_iter()
            .filter_map(|value| String::try_from(value).ok())
            .filter_map(|kind| TargetKind::from_dbus_type(&kind))
            .collect();
        TargetEvdev::discover(&kinds)
    }

    async fn reopen_target_evdev(&self, gate: &mut Gate) -> Option<TargetEvdev> {
        gate.reset_target_chords((false, false, false));
        let pad = timeout(Duration::from_millis(250), self.find_target_evdev()).await.ok()??;
        gate.reset_target_chords(pad.chord_snapshot().ok()?);
        Some(pad)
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
        let mut target_pad = self.reopen_target_evdev(&mut gate).await;
        let mut shadow_retry = shadow_retry_after(target_pad.is_some(), SHADOW_RETRY_COUNT, Instant::now());
        let mut guide_logged_down = false;
        let mut paused = false;
        let mut retiring = false;
        let mut needs_rebind = false;
        let mut cutoff = None;
        // A service restart is signalled, but another owner can also drop
        // interception without replacing the service. Check only during a
        // live capture, on the guard's existing private D-Bus connection.
        let mut next_check = Instant::now();
        loop {
            let next = gate.deadline();
            let step = tokio::select! {
                biased;
                change = changes.next() => {
                    let Some(sig) = change else {
                        return Err("InputPlumber owner watch ended".into());
                    };
                    let body = sig.body();
                    let (_name, old_owner, new_owner): (&str, &str, &str) = body.deserialize()?;
                    if redundant_owner_change(&self.unique, old_owner, new_owner, needs_rebind) {
                        continue;
                    }
                    if !new_owner.is_empty() && old_owner != self.unique && !needs_rebind {
                        // Ignore a stale acquisition already superseded by RESYNC.
                        if !matches!(timeout(Duration::from_secs(1), owner(&self.bus)).await,
                            Ok(Ok(live)) if live == new_owner) { continue; }
                    }
                    crate::bigpicture::quick_access::chord_bridge::interrupt_session(
                        &mut retiring, &mut guide_logged_down, || gate.invalidate());
                    target_pad = None;
                    shadow_retry = None;
                    if self.owns_mode {
                        timeout(Duration::from_secs(1), channel.write_u8(RELEASED)).await??;
                    }
                    self.owns_mode = false;
                    if new_owner.is_empty() {
                        // Service stopped (e.g. systemctl restart or sleep bounce);
                        // wait for new owner or RESYNC to rebind cleanly.
                        needs_rebind = true;
                        continue;
                    }
                    if new_owner != self.unique || needs_rebind {
                        let rebind_res = timeout(Duration::from_secs(3), async {
                            self.rebind_after_restart().await?;
                            let fresh_device = Proxy::new(
                                &self.bus,
                                self.unique.clone(),
                                self.original.dbus[0].clone(),
                                EVENT,
                            )
                            .await?;
                            let stream = fresh_device.receive_signal("InputEvent").await?;
                            let fence = verified_event_fence(&d, &self.unique).await?.recv_position();
                            Ok::<_, Box<dyn std::error::Error>>((stream, fence))
                        })
                        .await;
                        match rebind_res {
                            Ok(Ok((fresh_events, fence))) => {
                                events = fresh_events;
                                cutoff = Some(fence);
                                needs_rebind = false;
                                if !paused {
                                    target_pad = self.reopen_target_evdev(&mut gate).await;
                                    shadow_retry = shadow_retry_after(target_pad.is_some(), SHADOW_RETRY_COUNT, Instant::now());
                                }
                                eprintln!("aurora-menu-input: rebound to restarted InputPlumber ({new_owner})");
                            }
                            Ok(Err(e)) => {
                                eprintln!("aurora-menu-input: rebind after InputPlumber restart failed: {e}");
                                needs_rebind = true;
                            }
                            Err(_) => {
                                eprintln!("aurora-menu-input: rebind after InputPlumber restart timed out");
                                needs_rebind = true;
                            }
                        }
                    }
                    continue;
                }
                result=channel.read_u8()=>match result{
                    Ok(command @ (PAUSE | RESYNC)) => {
                        // EGL teardown may finish before the closing button
                        // is up. Keep the original bounded release deadline.
                        let finishing = std::mem::take(&mut retiring);
                        if finishing && command == RESYNC && gate.draining() {
                            timeout(Duration::from_secs(1), channel.write_u8(INVALIDATED)).await??;
                            continue;
                        }
                        crate::bigpicture::quick_access::chord_bridge::interrupt_session(
                            &mut retiring, &mut guide_logged_down, || gate.invalidate());
                        target_pad = None;
                        shadow_retry = None;
                        paused = command == PAUSE;
                        // Use the existing lease exclusively when healthy; on RESYNC
                        // after an InputPlumber restart or target refresh, cleanly rebind
                        // CompositeDevice0 + dbus0 instead of latching permanent failure.
                        timeout(Duration::from_secs(3), async {
                            if self.owns_mode && !needs_rebind {
                                self.capture(false, None).await?;
                                channel.write_u8(RELEASED).await?;
                            }
                            if !paused {
                                let healthy = if needs_rebind {
                                    false
                                } else {
                                    match self.current().await {
                                        Ok(current) => self.owns(&current) && current.mode == 0,
                                        Err(_) => false,
                                    }
                                };
                                if !healthy {
                                    self.rebind_after_restart().await?;
                                    let fresh_device = Proxy::new(
                                        &self.bus,
                                        self.unique.clone(),
                                        self.original.dbus[0].clone(),
                                        EVENT,
                                    )
                                    .await?;
                                    events = fresh_device.receive_signal("InputEvent").await?;
                                    needs_rebind = false;
                                }
                                // The reply and InputEvent share one bus
                                // sequence. Ignore signals queued before it.
                                cutoff = Some(verified_event_fence(&d, &self.unique).await?.recv_position());
                            }
                            channel.write_u8(INVALIDATED).await?;
                            Ok::<_, Box<dyn std::error::Error>>(())
                        }).await??;
                        if !paused {
                            target_pad = self.reopen_target_evdev(&mut gate).await;
                            shadow_retry = shadow_retry_after(target_pad.is_some(), SHADOW_RETRY_COUNT, Instant::now());
                        }
                        continue;
                    }
                    Ok(MAPPED)=>{gate.mapped();continue;}
                    Ok(ACK)=>{gate.ack();continue;}
                    Ok(RETIRE)=>{
                        retiring = true;
                        gate.closed(Instant::now())
                    }
                    Ok(CLOSED)=>gate.closed(Instant::now()),
                    Ok(ACQUIRE) => {
                        let step = apply_acquire_command(&mut gate, paused, needs_rebind, &mut retiring, Instant::now());
                        // A concurrent direct Guide may have acquired the guard
                        // already. Reconfirm ownership without a second write.
                        if step == Step::Ignore && !paused && !needs_rebind && self.owns_mode && gate.is_captured() {
                            let state = timeout(Duration::from_millis(350), self.current()).await??;
                            if !self.owns(&state) || state.mode != ON || !state.usable_targets() {
                                return Err("menu capture lost".into());
                            }
                            timeout(Duration::from_secs(1), channel.write_u8(CAPTURED)).await??;
                        }
                        step
                    }
                    _=>return Ok(()),
                },
                _ = tokio::time::sleep_until(next_check.into()), if self.owns_mode && !retiring && gate.is_captured() => {
                    let state = timeout(Duration::from_millis(350), self.current()).await??;
                    if !self.owns(&state) || state.mode != ON || !state.usable_targets() {
                        return Err("menu capture lost".into());
                    }
                    next_check = Instant::now() + Duration::from_millis(500);
                    continue;
                }
                _=async{
                    match next{
                        Some(at)=>tokio::time::sleep_until(at.into()).await,
                        None=>std::future::pending::<()>().await,
                    }
                }=>gate.due(Instant::now()),
                _ = async {
                    match shadow_retry {
                        Some((at, _)) => tokio::time::sleep_until(at.into()).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if !paused && !needs_rebind && !retiring && !gate.is_captured() => {
                    let remaining = shadow_retry.take().map_or(0, |(_, n)| n.saturating_sub(1));
                    target_pad = self.reopen_target_evdev(&mut gate).await;
                    shadow_retry = shadow_retry_after(target_pad.is_some(), remaining, Instant::now());
                    continue;
                }
                sample = next_shadow(&mut target_pad) => apply_shadow_sample(
                    sample, !paused && !needs_rebind && !retiring, &mut gate,
                    &mut target_pad, &mut shadow_retry, Instant::now(),
                ),
                m=events.next()=>{
                    let m=m.ok_or("event stream ended")?;
                    let header = m.header();
                    if header.sender().map(|s| s.as_str()) != Some(self.unique.as_str())
                        || header.path().map(|s| s.as_str()) != self.original.dbus.first().map(String::as_str)
                    {
                        continue;
                    }
                    let body=m.body();
                    let (action,value):(&str,f64)=body.deserialize()?;
                    if paused || needs_rebind || (retiring && !gate.draining()) || cutoff.is_some_and(|at| m.recv_position() <= at) {
                        gate.discard(action, value);
                        continue;
                    }
                    let now = Instant::now();
                    let mut snapshot = None;
                    if action == "ui_guide" && (0.0..=1.0).contains(&value) {
                        let down = value >= 0.5;
                        if down != guide_logged_down {
                            guide_logged_down = down;
                            eprintln!("aurora-menu-input: ui_guide {}", if down { "down" } else { "up" });
                        }
                        if down && let Some(pad) = target_pad.as_ref() {
                            match pad.synced_chord_snapshot() {
                                Ok(held) => snapshot = held,
                                Err(_) => {
                                    target_pad = None;
                                    gate.reset_target_chords((false, false, false));
                                    shadow_retry = Some((now + SHADOW_RETRY_DELAY, SHADOW_RETRY_COUNT));
                                }
                            }
                        }
                    }
                    gate.profile_event_with_target_chords(action, value, now, snapshot)
                },
            };
            let step = if step == Step::Acquire {
                let confirmed = confirm_capture(
                    self.capture(true, Some(&mut channel)), !paused && !needs_rebind && !retiring,
                    &mut gate, &mut target_pad, &mut shadow_retry,
                ).await?;
                // On this ordered channel only a successful interception
                // readback can authorize the menu, including ACQUIRE opens.
                timeout(Duration::from_secs(1), channel.write_u8(CAPTURED)).await??;
                next_check = Instant::now() + Duration::from_millis(500);
                confirmed
            } else {
                step
            };
            match step {
                Step::Ignore | Step::Acquire => {}
                Step::Release => {
                    timeout(Duration::from_secs(1), self.capture(false, None)).await??;
                    timeout(Duration::from_secs(1), channel.write_u8(RELEASED)).await??;
                    if shadow_retry.is_none() {
                        shadow_retry = shadow_retry_after(target_pad.is_some(), SHADOW_RETRY_COUNT, Instant::now());
                    }
                }
                Step::Key(key) => send_key(&mut channel, key).await?,
            }
        }
    }
}

#[test]
fn w52_fake_retired_shadow_before_capture_publish_drops_only_shadow() {
    let now = Instant::now();
    let make_pending = || {
        let mut gate = Gate::default();
        assert_eq!(
            gate.profile_event_with_target_chords("ui_guide", 1.0, now, None),
            Step::Acquire
        );
        assert_eq!(gate.target_south_shadow(true, now), Step::Ignore);
        gate
    };
    assert_eq!(make_pending().captured_chord(now), Step::Key(Key::Quick));

    let mut gate = make_pending();
    let mut pad = None; // fake retirement, no devices are opened
    let mut retry = None;
    assert_eq!(
        apply_shadow_sample(
            Err(std::io::Error::from(std::io::ErrorKind::NotConnected)),
            true, &mut gate, &mut pad, &mut retry, now,
        ),
        Step::Ignore
    );
    assert!(pad.is_none());
    assert_eq!(retry, Some((now + SHADOW_RETRY_DELAY, SHADOW_RETRY_COUNT)));
    assert_eq!(gate.captured_chord(now), Step::Ignore);
    assert!(gate.is_captured());
}

#[test]
fn w27_replayed_owner_notifications_do_not_drop_a_newly_acquired_gate() {
    let active = ":1.2";
    assert!(redundant_owner_change(active, ":1.1", active, false));
    assert!(redundant_owner_change(active, ":1.1", "", false));
    assert!(redundant_owner_change(active, active, "", true));
    assert!(!redundant_owner_change(active, active, "", false));
    assert!(!redundant_owner_change(active, "", active, true));
    assert!(!redundant_owner_change(active, active, ":1.3", false));
}

#[test]
fn w27_rebind_rejects_duplicate_and_incomplete_gamepad_paths() {
    let mut s = State { name: String::new(), targets: vec![format!("{TARGET_PAD_PREFIX}1")],
        dbus: vec![], mode: 0, path: String::new(), yaml: String::new() };
    assert!(s.usable_targets());
    s.targets.push(s.targets[0].clone());
    assert!(!s.usable_targets());
    for suffix in ["", "stale", "1/old"] {
        s.targets = vec![format!("{TARGET_PAD_PREFIX}{suffix}")];
        assert!(!s.usable_targets());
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

#[test]
fn intercept_transition_deduplicates_identical_writes_and_rejects_foreign_owners() {
    assert_eq!(
        plan_intercept_transition(true, false, 0, true).unwrap(),
        InterceptAction::Write(ON)
    );
    // Redundant acquire while we already hold ON skips D-Bus write.
    assert_eq!(
        plan_intercept_transition(true, true, ON, true).unwrap(),
        InterceptAction::NoOp
    );
    // Never claim another interceptor's active ON mode.
    assert!(plan_intercept_transition(true, false, ON, true).is_err());
    assert!(plan_intercept_transition(true, false, ON, false).is_err());

    // Normal release writes 0; redundant releases when already 0 are NoOp.
    assert_eq!(
        plan_intercept_transition(true, true, ON, false).unwrap(),
        InterceptAction::Write(0)
    );
    assert_eq!(
        plan_intercept_transition(true, true, 0, false).unwrap(),
        InterceptAction::NoOp
    );
    assert_eq!(
        plan_intercept_transition(true, false, 0, false).unwrap(),
        InterceptAction::NoOp
    );

    // Foreign modes (e.g. 1 = Pass, 2 = All) and replaced profiles are rejected.
    assert!(plan_intercept_transition(true, false, 1, true).is_err());
    assert!(plan_intercept_transition(true, true, 2, false).is_err());
    assert!(plan_intercept_transition(false, true, ON, false).is_err());
}

#[test]
fn receipt_raii_drop_restores_only_when_holding_intercept_mode() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let sample_state = || State {
        name: "AYN Odin 3".into(),
        targets: vec!["/org/shadowblip/InputPlumber/devices/target/gamepad0".into()],
        dbus: vec!["/org/shadowblip/InputPlumber/devices/target/dbus0".into()],
        mode: 0,
        path: PATH.into(),
        yaml: "fixture".into(),
    };

    // 1. Dropping while owns_mode == true triggers emergency restore once.
    let restored = Arc::new(AtomicUsize::new(0));
    {
        let counter = Arc::clone(&restored);
        let mut receipt = Receipt {
            unique: ":1.42".into(),
            original: sample_state(),
            tag: "0123456789abcdef01234567".into(),
            owns_mode: false,
            disarmed: false,
            drop_recovery: Some(Box::new(move |unique, _orig, _tag, owns_mode| {
                assert_eq!(unique, ":1.42");
                assert!(owns_mode);
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        };
        assert!(receipt.update(TAKING));
        assert!(receipt.owns_mode());
    }
    assert_eq!(restored.load(Ordering::SeqCst), 1);

    // 2. Dropping after RELEASED (owns_mode == false) does not touch D-Bus.
    let skipped = Arc::new(AtomicUsize::new(0));
    {
        let counter = Arc::clone(&skipped);
        let mut receipt = Receipt {
            unique: ":1.42".into(),
            original: sample_state(),
            tag: "0123456789abcdef01234567".into(),
            owns_mode: false,
            disarmed: false,
            drop_recovery: Some(Box::new(move |_, _, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        };
        assert!(receipt.update(TAKING));
        assert!(receipt.update(RELEASED));
        assert!(!receipt.owns_mode());
    }
    assert_eq!(skipped.load(Ordering::SeqCst), 0);

    // 3. Disarmed receipt (already consumed by rescue/recover) never double-restores.
    let disarmed_calls = Arc::new(AtomicUsize::new(0));
    {
        let counter = Arc::clone(&disarmed_calls);
        let receipt = Receipt {
            unique: ":1.42".into(),
            original: sample_state(),
            tag: "0123456789abcdef01234567".into(),
            owns_mode: true,
            disarmed: true,
            drop_recovery: Some(Box::new(move |_, _, _, _| {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
        };
        assert!(receipt.owns_mode());
    }
    assert_eq!(disarmed_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn motion_capable_target_helper_matches_odin3_inputplumber_targets() {
    for target in ["deck-uhid", "deck", "ds5", "ds5-edge", "ds4", "switch-pro", "hori-steam", " DS5-Edge "] {
        assert!(
            is_motion_capable_target(target),
            "expected motion-capable target: {target}"
        );
    }
    for target in ["xb360", "xbox-360", "xbox-series", "xbox-elite", "keyboard", "mouse", "dbus", ""] {
        assert!(
            !is_motion_capable_target(target),
            "expected non-motion target: {target}"
        );
    }

    let deck = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["deck-uhid".into(), "keyboard".into(), "mouse".into()],
    );
    assert!(deck.is_motion_capable_target());
    assert!(deck.motion.is_motion_capable());

    let ds5_edge = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["ds5-edge".into(), "dbus".into()],
    );
    assert!(ds5_edge.is_motion_capable_target());

    let mixed = TargetProfile::from_snapshot(
        "AYN Odin 3".into(),
        PATH.into(),
        vec!["ds5".into(), "xb360".into()],
    );
    assert!(mixed.is_motion_capable_target());
    assert_eq!(mixed.motion, TargetMotion::MixedWithXbox360);

    for non_motion in ["xb360", "xbox-series", "xbox-elite"] {
        let profile = TargetProfile::from_snapshot(
            "AYN Odin 3".into(),
            PATH.into(),
            vec![non_motion.into(), "keyboard".into(), "mouse".into()],
        );
        assert!(
            !profile.is_motion_capable_target(),
            "expected snapshot with {non_motion} to report non-motion"
        );
        assert!(!profile.motion.is_motion_capable());
    }
}

#[test]
fn restore_round_zero_converged_intercept_mode_performs_zero_sleeps() {
    // Round 0 already converged: must complete immediately with 0 sleeps.
    assert_eq!(
        evaluate_original_map_convergence(0, 0, 0, RESTORE_MAX_ROUNDS),
        RestorePollDecision::Converged
    );
    // Unconverged on early rounds: polls briefly until converged.
    assert_eq!(
        evaluate_original_map_convergence(ON, 0, 0, RESTORE_MAX_ROUNDS),
        RestorePollDecision::RetryAfterPoll
    );
    assert_eq!(
        evaluate_original_map_convergence(ON, 0, RESTORE_MAX_ROUNDS - 2, RESTORE_MAX_ROUNDS),
        RestorePollDecision::RetryAfterPoll
    );
    // Still unconverged on final round: reports unconfirmed error.
    assert_eq!(
        evaluate_original_map_convergence(ON, 0, RESTORE_MAX_ROUNDS - 1, RESTORE_MAX_ROUNDS),
        RestorePollDecision::ModeUnconfirmed
    );
}

#[test]
fn target_apply_or_restore_reprobes_only_after_a_successful_reply() {
    use std::cell::Cell;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;
    let scans = Cell::new(0);
    let rescan = || scans.set(scans.get() + 1);
    finish_target_change(Ok(ExitStatus::from_raw(256)), rescan);
    finish_target_change(Err(std::io::Error::other("owner unavailable")), rescan);
    assert_eq!(scans.get(), 0);
    finish_target_change(Ok(ExitStatus::from_raw(0)), rescan);
    assert_eq!(scans.get(), 1);
}

#[test]
fn set_target_devices_raii_restore_emits_original_target_on_drop() {
    use std::sync::{Arc, Mutex};

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let conf_path = std::env::temp_dir().join(format!(
        "aurora-armada-controller-{}-{unique}.conf",
        std::process::id()
    ));
    std::fs::write(&conf_path, "# Armada controller config\ncontroller_type=xb360\n").unwrap();

    let calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let calls_ref = Arc::clone(&calls);
        let guard = apply_virtual_controller_target_with(
            DEFAULT_COMPOSITE_DEVICE_PATH,
            &conf_path,
            ArmadaControllerTarget::Ds5,
            move |argv| {
                calls_ref.lock().unwrap().push(argv);
            },
        );
        assert_eq!(guard.game_target(), ArmadaControllerTarget::Ds5);
        assert_eq!(
            guard.previous_targets(),
            &["xb360", "keyboard", "mouse", "touchpad"]
        );
        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0],
            vec![
                "busctl",
                "--system",
                "call",
                "org.shadowblip.InputPlumber",
                DEFAULT_COMPOSITE_DEVICE_PATH,
                "org.shadowblip.Input.CompositeDevice",
                "SetTargetDevices",
                "as",
                "3",
                "ds5",
                "keyboard",
                "mouse",
            ]
        );
    }

    // Dropping the RAII guard must emit the original target read from controller.conf.
    let recorded = calls.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[1],
        vec![
            "busctl",
            "--system",
            "call",
            "org.shadowblip.InputPlumber",
            DEFAULT_COMPOSITE_DEVICE_PATH,
            "org.shadowblip.Input.CompositeDevice",
            "SetTargetDevices",
            "as",
            "4",
            "xb360",
            "keyboard",
            "mouse",
            "touchpad",
        ]
    );

    let _ = std::fs::remove_file(&conf_path);
}

#[test]
fn apply_acquire_command_respects_pause_rebind_and_retire_release() {
    let t0 = Instant::now();
    let mut gate = Gate::default();
    let mut retiring = true;

    // Paused or awaiting InputPlumber rebind must ignore programmatic ACQUIRE.
    assert_eq!(apply_acquire_command(&mut gate, true, false, &mut retiring, t0), Step::Ignore);
    assert!(!gate.is_captured());
    assert!(retiring);
    assert_eq!(apply_acquire_command(&mut gate, false, true, &mut retiring, t0), Step::Ignore);
    assert!(!gate.is_captured());
    assert!(retiring);

    // Healthy guard acquires cleanly and clears retiring; duplicate ACQUIRE is a NoOp.
    assert_eq!(apply_acquire_command(&mut gate, false, false, &mut retiring, t0), Step::Acquire);
    assert!(gate.is_captured());
    assert!(!retiring);
    assert_eq!(apply_acquire_command(&mut gate, false, false, &mut retiring, t0), Step::Ignore);

    // MAPPED enables key forwarding, RETIRE releases cleanly.
    gate.mapped();
    assert_eq!(gate.event("ui_accept", 1.0, t0), Step::Key(super::gate::Key::South));
    assert_eq!(gate.event("ui_accept", 0.0, t0), Step::Ignore);
    retiring = true;
    assert_eq!(gate.closed(t0), Step::Release);
    assert!(!gate.is_captured());

    // PAUSE invalidation clears an active programmatic acquire cleanly.
    assert_eq!(apply_acquire_command(&mut gate, false, false, &mut retiring, t0), Step::Acquire);
    assert!(gate.is_captured());
    gate.invalidate();
    assert!(!gate.is_captured());
    assert_eq!(gate.deadline(), None);
}

#[cfg(test)]
#[test]
fn w9a_shadow_retry_handles_late_nodes_and_stops_at_budget() {
    let now = Instant::now();
    assert_eq!(shadow_retry_after(false, 3, now), Some((now + SHADOW_RETRY_DELAY, 3)));
    assert_eq!(shadow_retry_after(false, 0, now), None);
    assert_eq!(shadow_retry_after(true, 3, now), None);
}

#[cfg(test)]
mod wake_tests {
    use super::*;
    use super::super::controller_target::diagnostics::TargetSnapshot;
    use std::cell::{Cell, RefCell};

    struct Wire { owner: String, node: usize, types: Vec<String>, writes: usize }
    impl Wire {
        fn snapshot(&self) -> TargetSnapshot {
            let mut endpoints: Vec<_> = self.types.iter().enumerate()
                .map(|(i, t)| format!("{} /target/n{}-{} {}", self.owner, self.node, i, t)).collect();
            endpoints.sort();
            TargetSnapshot { owner: self.owner.clone(), endpoints, types: self.types.clone() }
        }
    }

    fn run(op: TargetOp, receipt: &TargetReceipt, wanted: &[String], bus: &RefCell<Wire>) -> bool {
        run_target_job(op, receipt, wanted, || true, || Some(bus.borrow().snapshot()), |owner, types| {
            let mut wire = bus.borrow_mut();
            assert_eq!(owner, wire.owner);
            wire.node += 1;
            wire.writes += 1;
            wire.types = types.to_vec();
            true
        }, |_| panic!("synthetic inventory is immediately visible"))
    }

    #[test]
    fn w53_m31a_wake_reconcile_reapplies_drifted_game_target_and_refreshes_restarted_endpoints() {
        let original = vec!["xb360".into(), "keyboard".into(), "mouse".into(), "touchpad".into()];
        let desired = vec!["ds5".into(), "keyboard".into(), "mouse".into()];
        for drift in [false, true] {
            let receipt = TargetReceipt::default();
            let bus = RefCell::new(Wire { owner: ":1.2".into(), node: 1, types: original.clone(), writes: 0 });
            assert!(run(TargetOp::Apply, &receipt, &desired, &bus));
            {
                let mut wire = bus.borrow_mut();
                wire.owner = ":1.8".into();
                wire.node += 1;
                if drift { wire.types = vec!["deck-uhid".into(), "xb360".into()]; }
            }
            assert_eq!(run(TargetOp::Wake, &receipt, &desired, &bus), drift);
            assert!(!run(TargetOp::Wake, &receipt, &desired, &bus)); // duplicate is read-only
            assert_eq!(bus.borrow().writes, 1 + usize::from(drift));
            let snapshot = bus.borrow().snapshot();
            {
                let guard = receipt.lock().unwrap();
                let r = guard.as_ref().unwrap();
                assert_eq!(r.original_types, original);
                assert_eq!(r.applied_endpoints, snapshot.endpoints);
            }
            assert!(run(TargetOp::Restore, &receipt, &[], &bus));
            assert_eq!(bus.borrow().types, original);
            assert!(!run(TargetOp::Restore, &receipt, &[], &bus));
        }
    }

    #[test]
    fn w53_target_wake_is_fail_closed_for_missing_unowned_or_late_evidence() {
        let desired = vec!["ds5".into(), "mouse".into()];
        let stock = vec!["xb360".into()];
        let bus = RefCell::new(Wire { owner: ":1.3".into(), node: 1, types: desired.clone(), writes: 0 });
        let receipt = TargetReceipt::default();
        assert!(!run(TargetOp::Wake, &receipt, &desired, &bus)); // never applied
        assert!(!run(TargetOp::Apply, &receipt, &desired, &bus)); // matched, read-only baseline
        assert!(!run(TargetOp::Restore, &receipt, &[], &bus));
        bus.borrow_mut().types = stock;
        assert!(run(TargetOp::Apply, &receipt, &desired, &bus));
        bus.borrow_mut().types = vec!["custom-layout".into()];
        assert!(!run(TargetOp::Wake, &receipt, &desired, &bus)); // no custom remapping
        let current = Cell::new(true);
        let before = receipt.lock().unwrap().as_ref().unwrap().applied_endpoints.clone();
        assert!(!run_target_job(TargetOp::Wake, &receipt, &desired, || current.get(), || {
            current.set(false); Some(bus.borrow().snapshot())
        }, |_, _| panic!("game retired during inventory"), |_| unreachable!()));
        assert_eq!(receipt.lock().unwrap().as_ref().unwrap().applied_endpoints, before);
        assert!(!run(TargetOp::Restore, &receipt, &[], &bus)); // externally superseded
        assert_eq!(bus.borrow().writes, 1);
    }
}

#[cfg(test)]
mod tests;
