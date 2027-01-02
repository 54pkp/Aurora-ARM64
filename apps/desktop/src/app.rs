//! App root: owns the engine, the state snapshot, extensions, prefs and the overlay.

use client::{Client, Command, Event, SavedAccount, State, state::Phase};
use extensions::{Action, Env, Registry};
use local::LocalState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use ui::Theme;
use crate::bigpicture::handoff;

pub(crate) mod client_lifecycle;
pub(crate) mod chat_tab_restore;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_protocol;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_boot_net;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_boot_media;

// Calibration is not an eframe preference receipt. Keep a small, versioned
// authoritative file in Aurora's existing private configuration root; the
// legacy prefs record is used only if this file has never existed.
const CALIBRATION_FILE: &str = "controller-calibration-v1.json";
const CALIBRATION_FORMAT: u32 = 1;
const CALIBRATION_MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPadCalibration {
    left_deadzone: f32,
    right_deadzone: f32,
    trigger_threshold: f32,
    gyro_enabled: bool,
    gyro_sensitivity: f32,
    rumble_enabled: bool,
    nintendo_layout: bool,
}

impl From<client::PadCalibration> for SavedPadCalibration {
    fn from(c: client::PadCalibration) -> Self {
        Self { left_deadzone: c.left_deadzone, right_deadzone: c.right_deadzone,
            trigger_threshold: c.trigger_threshold, gyro_enabled: c.gyro_enabled,
            gyro_sensitivity: c.gyro_sensitivity, rumble_enabled: c.rumble_enabled,
            nintendo_layout: c.nintendo_layout }
    }
}

impl From<SavedPadCalibration> for client::PadCalibration {
    fn from(c: SavedPadCalibration) -> Self {
        Self { left_deadzone: c.left_deadzone, right_deadzone: c.right_deadzone,
            trigger_threshold: c.trigger_threshold, gyro_enabled: c.gyro_enabled,
            gyro_sensitivity: c.gyro_sensitivity, rumble_enabled: c.rumble_enabled,
            nintendo_layout: c.nintendo_layout }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CalibrationValues {
    global: SavedPadCalibration,
    devices: std::collections::BTreeMap<String, SavedPadCalibration>,
}

impl CalibrationValues {
    fn from_settings(s: &client::ControllerSettings) -> Self {
        Self { global: s.calibration.into(), devices: s.device_calibrations.iter()
            .map(|(key, cal)| (key.clone(), (*cal).into())).collect() }
    }

    fn legacy(s: &client::ControllerSettings) -> Self {
        Self { global: s.calibration.clamped().into(), devices: s.device_calibrations.iter()
            .filter_map(|(key, cal)| {
                let key = key.trim();
                (!key.is_empty()).then(|| (key.to_owned(), cal.clamped().into()))
            }).collect() }
    }

    fn apply(&self, s: &mut client::ControllerSettings) {
        s.calibration = self.global.into();
        s.device_calibrations = self.devices.iter().map(|(key, cal)| (key.clone(), (*cal).into())).collect();
    }

    fn valid(&self) -> bool {
        let valid = |c: SavedPadCalibration| {
            let cal = client::PadCalibration::from(c);
            cal == cal.clamped()
        };
        valid(self.global) && self.devices.len() <= 1024
            && self.devices.iter().all(|(key, cal)| !key.is_empty() && key.trim() == key
                && key.len() <= 512 && !key.chars().any(char::is_control) && valid(*cal))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CalibrationRecord {
    format: u32,
    revision: u64,
    values: CalibrationValues,
}

fn calibration_invalid() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "Controller calibration record is unavailable or invalid")
}

fn calibration_changed() -> std::io::Error {
    std::io::Error::other("Controller calibration settings or authorization changed")
}

fn calibration_private_root(root: &std::path::Path) -> std::io::Result<()> {
    if !root.is_absolute() { return Err(calibration_invalid()); }
    let meta = std::fs::symlink_metadata(root)?;
    if !meta.is_dir() || meta.file_type().is_symlink() { return Err(calibration_invalid()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 {
            return Err(calibration_invalid());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return Err(calibration_invalid()); } // reparse point
    }
    Ok(())
}

fn calibration_file_meta(meta: &std::fs::Metadata) -> bool {
    if !meta.file_type().is_file() || meta.len() > CALIBRATION_MAX_BYTES { return false; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return false; }
    }
    true
}

fn read_private_record<T: serde::de::DeserializeOwned>(root: &std::path::Path, filename: &str) -> std::io::Result<Option<T>> {
    use std::io::Read;
    calibration_private_root(root)?;
    let path = root.join(filename);
    let before = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !calibration_file_meta(&before) { return Err(calibration_invalid()); }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = opts.open(&path)?;
    let opened = file.metadata()?;
    if !calibration_file_meta(&opened) { return Err(calibration_invalid()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (opened.dev(), opened.ino()) != (before.dev(), before.ino()) { return Err(calibration_changed()); }
    }
    let mut bytes = Vec::new();
    (&mut file).take(CALIBRATION_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CALIBRATION_MAX_BYTES || bytes.len() as u64 != opened.len() {
        return Err(calibration_invalid());
    }
    let after = std::fs::symlink_metadata(path)?;
    if !calibration_file_meta(&after) || after.len() != opened.len() { return Err(calibration_changed()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (after.dev(), after.ino(), after.mtime(), after.mtime_nsec())
            != (opened.dev(), opened.ino(), opened.mtime(), opened.mtime_nsec()) {
            return Err(calibration_changed());
        }
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|_| calibration_invalid())
}

fn read_calibration_record(root: &std::path::Path) -> std::io::Result<Option<CalibrationRecord>> {
    let Some(record): Option<CalibrationRecord> = read_private_record(root,CALIBRATION_FILE)? else { return Ok(None); };
    if record.format != CALIBRATION_FORMAT || record.revision == 0 || !record.values.valid() {
        return Err(calibration_invalid());
    }
    Ok(Some(record))
}

// A versioned owner/app record is authoritative over the old global mirrors.
// A stored zero is a receipt for inherit, not the absence of a receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SteamInputRecord {
    version: u8, owner: model::SteamId, app: model::AppId, generation: u64, pub(crate) mode: u8,
}

fn input_dir(root: &std::path::Path, owner: model::SteamId) -> std::io::Result<PathBuf> {
    if owner == 0 { return Err(calibration_invalid()); }
    calibration_private_root(root)?;
    Ok(root.join(format!("steam-input-v1-{owner}")))
}

fn input_record(dir: &std::path::Path, owner: model::SteamId, app: model::AppId)
    -> std::io::Result<Option<SteamInputRecord>>
{
    if app == 0 { return Err(calibration_invalid()); }
    let value: Option<SteamInputRecord> = read_private_record(dir,&format!("{app}.json"))?;
    if value.is_some_and(|r| r.version != 1 || r.owner != owner || r.app != app
        || r.generation == 0 || r.mode > 2) { return Err(calibration_invalid()); }
    Ok(value)
}

pub(crate) fn load_steam_input_records(root: &std::path::Path, owner: model::SteamId)
    -> std::io::Result<std::collections::BTreeMap<model::AppId,SteamInputRecord>>
{
    let dir = input_dir(root,owner)?;
    let mut records = std::collections::BTreeMap::new();
    match calibration_private_root(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(records),
        other => other?,
    }
    // Background owner bind only. Never traverse another owner's files.
    for entry in std::fs::read_dir(&dir)? {
        let name = entry?.file_name();
        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else { continue; };
        let app: model::AppId = stem.parse().map_err(|_| calibration_invalid())?;
        if app == 0 || stem != app.to_string() || records.len() >= 65536 { return Err(calibration_invalid()); }
        records.insert(app,input_record(&dir,owner,app)?.ok_or_else(calibration_changed)?);
    }
    Ok(records)
}

pub(crate) struct SteamInputStage {
    dir: PathBuf, before: Option<SteamInputRecord>, next: SteamInputRecord, file: tempfile::NamedTempFile,
}

impl SteamInputStage {
    pub(crate) fn prepare(root: &std::path::Path, owner: model::SteamId, app: model::AppId,
        before: Option<SteamInputRecord>, mode: u8) -> std::io::Result<Self> {
        use std::io::Write as _;
        if app == 0 || mode > 2 { return Err(calibration_invalid()); }
        let dir = input_dir(root,owner)?;
        if !dir.try_exists()? {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt as _; builder.mode(0o700); }
            match builder.create(&dir) {
                Ok(()) => { #[cfg(unix)] std::fs::File::open(root)?.sync_all()?; }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        calibration_private_root(&dir)?;
        let observed = input_record(&dir,owner,app)?;
        let generation = before.map_or(0,|r| r.generation).checked_add(1).ok_or_else(calibration_invalid)?;
        let next = SteamInputRecord { version:1,owner,app,generation,mode };
        // A partial post-rename receipt may only be reverified for that exact
        // revision; never overwrite an intervening user choice on retry.
        if observed != before && observed != Some(next) { return Err(calibration_changed()); }
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(file.as_file_mut(),&next).map_err(std::io::Error::other)?;
        file.flush()?;
        file.as_file().sync_all()?;
        Ok(Self { dir,before,next,file })
    }

    pub(crate) fn finish(self) -> std::io::Result<SteamInputRecord> { self.finish_with(input_record) }

    fn finish_with(self, readback: impl FnOnce(&std::path::Path,model::SteamId,model::AppId)
        -> std::io::Result<Option<SteamInputRecord>>) -> std::io::Result<SteamInputRecord> {
        let Self { dir,before,next,file } = self;
        calibration_private_root(&dir)?;
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)] { use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC); }
        #[cfg(windows)] { use std::os::windows::fs::OpenOptionsExt as _; opts.custom_flags(0x00200000); }
        let lock = opts.open(dir.join(".policy-lock"))?;
        if !calibration_file_meta(&lock.metadata()?) { return Err(calibration_invalid()); }
        fs4::FileExt::try_lock(&lock).map_err(|_| calibration_changed())?;
        match input_record(&dir,next.owner,next.app)? {
            observed if observed == before => {
                file.persist(dir.join(format!("{}.json",next.app))).map_err(|err| err.error)?;
            }
            observed if observed == Some(next) => {} // retry only reads back; it does not rewrite
            _ => return Err(calibration_changed()),
        }
        #[cfg(unix)] {
            std::fs::File::open(&dir)?.sync_all()?;
            // A retry after an interrupted first mkdir must also cover its
            // entry in the existing private root.
            std::fs::File::open(dir.parent().ok_or_else(calibration_invalid)?)?.sync_all()?;
        }
        if readback(&dir,next.owner,next.app)? != Some(next) { return Err(calibration_changed()); }
        Ok(next)
    }
}

#[test]
fn m34f_steam_input_durable_enable_inherit_owner_restart_and_competing_write() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
    let load = |owner| load_steam_input_records(root.path(),owner).unwrap();
    assert!(load(9).is_empty() && !root.path().join("steam-input-v1-9").exists());
    let write = |owner,app,before,mode| SteamInputStage::prepare(root.path(),owner,app,before,mode).unwrap();
    let enabled = write(9,42,None,1);
    let stale = write(9,42,None,2);
    assert!(load(9).is_empty(),"staging cannot publish a value or imply saved");
    let yes = enabled.finish().unwrap();
    assert_eq!(load(9)[&42].mode,1);
    assert!(stale.finish().is_err());
    let separate = write(10,42,None,2).finish().unwrap();
    let other_app = write(9,77,None,2).finish().unwrap();
    let inherit = write(9,42,Some(yes),0).finish().unwrap();
    assert_eq!(load(9)[&42],inherit);
    assert_eq!(inherit.mode,0);
    assert_eq!(load(9)[&77],other_app);
    assert_eq!(load(10)[&42],separate);
}

#[test]
fn m34f_steam_input_rejects_failed_create_and_corrupt_readback_despite_agreeing_mirrors() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.path(),std::fs::Permissions::from_mode(0o700)).unwrap(); }
    let fake_root = root.path().join("not-a-directory");
    std::fs::write(&fake_root,b"original").unwrap();
    let equal_memory_modes = (1u8,1u8);
    assert_eq!(equal_memory_modes,(1,1));
    assert!(SteamInputStage::prepare(&fake_root,9,42,None,1).is_err());
    assert_eq!(std::fs::read(&fake_root).unwrap(),b"original");
    let stage = SteamInputStage::prepare(root.path(),9,42,None,1).unwrap();
    let dir = stage.dir.clone();
    assert!(stage.finish_with(|dir,owner,app| {
        std::fs::write(dir.join(format!("{app}.json")),b"corrupt synthetic readback")?;
        input_record(dir,owner,app)
    }).is_err());
    assert!(SteamInputStage::prepare(root.path(),9,42,None,1).is_err());
    assert_eq!(std::fs::read(dir.join("42.json")).unwrap(),b"corrupt synthetic readback");
    let stage = SteamInputStage::prepare(root.path(),9,77,None,1).unwrap();
    assert!(stage.finish_with(|_,_,_| Err(std::io::Error::other("injected read failure"))).is_err());
    let retried = SteamInputStage::prepare(root.path(),9,77,None,1).unwrap().finish().unwrap();
    assert_eq!((retried.generation,retried.mode),(1,1),"read-only retry of the exact candidate");
}

fn stage_calibration_record(root: &std::path::Path, record: &CalibrationRecord) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    calibration_private_root(root)?;
    if !record.values.valid() || record.revision == 0 || record.format != CALIBRATION_FORMAT {
        return Err(calibration_invalid());
    }
    let bytes = serde_json::to_vec_pretty(record).map_err(|_| calibration_invalid())?;
    if bytes.len() as u64 > CALIBRATION_MAX_BYTES { return Err(calibration_invalid()); }
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

fn replace_calibration_record(
    root: &std::path::Path, expected: &Option<CalibrationRecord>, next: &CalibrationRecord,
    mut permitted: impl FnMut() -> bool,
) -> std::io::Result<()> {
    let tmp = stage_calibration_record(root, next)?;
    // The expensive staging occurs with no input/watch lock; re-read and
    // compare before the atomic replacement, then verify the durable record.
    if read_calibration_record(root)? != *expected || !permitted() {
        return Err(calibration_changed());
    }
    tmp.persist(root.join(CALIBRATION_FILE)).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(root)?.sync_all()?;
    if read_calibration_record(root)?.as_ref() != Some(next) { return Err(calibration_changed()); }
    Ok(())
}

// eframe prefs flush asynchronously with no disk result. The Steam Play
// settings use a separate, versioned local receipt before publishing a change.
#[cfg(target_os = "linux")]
const COMPATIBILITY_PREFS_FILE: &str = "compatibility-ui-v1.json";

#[cfg(target_os = "linux")]
fn compatibility_ordinary_profile() -> bool {
    // Bind the already-supported ordinary scope without reading or changing
    // a tool selection. Demo and private Play may not inherit this receipt.
    client::store::preview_root().is_none()
        && client::compat::LocalSelectionReadback::bind(
            &client::compat::CompatWriteAction::SetGlobalDefault { tool: None },
        ).is_ok()
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CompatibilityReceipt {
    revision: u64,
    global_revision: u64,
    global: Option<String>,
    show_all: bool,
}

#[cfg(target_os = "linux")]
impl CompatibilityReceipt {
    fn valid(&self) -> bool {
        self.revision > 0 && self.global_revision <= self.revision
            && (self.global_revision != 0 || self.global.is_none())
            && self.global.as_deref().is_none_or(|name| {
                !name.is_empty() && name.len() <= 256 && name.trim() == name
                    && !name.chars().any(char::is_control)
            })
    }
}

#[cfg(target_os = "linux")]
struct CompatibilityPreferences {
    root: PathBuf,
    confirmed: Option<CompatibilityReceipt>,
    blocked: bool,
}

#[cfg(target_os = "linux")]
impl CompatibilityPreferences {
    fn failure() -> std::io::Error {
        std::io::Error::other("Compatibility preferences could not be verified")
    }

    fn read(root: &std::path::Path) -> std::io::Result<Option<CompatibilityReceipt>> {
        use std::io::Read as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        calibration_private_root(root)?;
        let path = root.join(COMPATIBILITY_PREFS_FILE);
        let file = match std::fs::OpenOptions::new()
            .read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let opened = file.metadata()?;
        if !calibration_file_meta(&opened) { return Err(Self::failure()); }
        let mut bytes = Vec::new();
        file.take(CALIBRATION_MAX_BYTES + 1).read_to_end(&mut bytes)?;
        let current = std::fs::symlink_metadata(&path)?;
        if !calibration_file_meta(&current) || bytes.len() as u64 != opened.len()
            || (opened.dev(), opened.ino(), opened.len(), opened.mtime(), opened.mtime_nsec())
                != (current.dev(), current.ino(), current.len(), current.mtime(), current.mtime_nsec())
        {
            return Err(Self::failure());
        }
        let out: CompatibilityReceipt = serde_json::from_slice(&bytes).map_err(|_| Self::failure())?;
        if !out.valid() { return Err(Self::failure()); }
        Ok(Some(out))
    }

    fn load(root: PathBuf, private: bool) -> Self {
        if private { return Self { root, confirmed: None, blocked: true }; }
        match Self::read(&root) {
            Ok(confirmed) => Self { root, confirmed, blocked: false },
            Err(_) => Self { root, confirmed: None, blocked: true },
        }
    }

    fn replace(&self, expected: &Option<CompatibilityReceipt>, after: &CompatibilityReceipt,
        permitted: impl Fn() -> bool) -> std::io::Result<()> {
        use std::io::Write as _;
        calibration_private_root(&self.root)?;
        if !after.valid() || !permitted() || Self::read(&self.root)? != *expected {
            return Err(Self::failure());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root)?;
        let bytes = serde_json::to_vec(after).map_err(|_| Self::failure())?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        if !permitted() || Self::read(&self.root)? != *expected { return Err(Self::failure()); }
        tmp.persist(self.root.join(COMPATIBILITY_PREFS_FILE)).map_err(|err| err.error)?;
        std::fs::File::open(&self.root)?.sync_all()?;
        if Self::read(&self.root)?.as_ref() != Some(after) || !permitted() {
            return Err(Self::failure());
        }
        Ok(())
    }

    fn commit(&mut self, global: Option<Option<String>>, show_all: Option<bool>,
        permitted: impl Fn() -> bool) -> std::io::Result<u64> {
        if self.blocked || !permitted() { return Err(Self::failure()); }
        let before = self.confirmed.clone().unwrap_or_default();
        let mut after = before.clone();
        after.revision = before.revision.checked_add(1).filter(|value| *value < u64::MAX)
            .ok_or_else(Self::failure)?;
        if let Some(global) = global {
            after.global = global;
            after.global_revision = after.revision;
        }
        if let Some(show_all) = show_all { after.show_all = show_all; }
        if let Err(err) = self.replace(&self.confirmed, &after, &permitted) {
            match Self::read(&self.root) {
                Ok(value) if value == self.confirmed => {}
                Ok(value) if value.as_ref() == Some(&after) && permitted() => {
                    // Only restore our own failed, verified revision; another
                    // writer's newer record is never a rollback target.
                    let mut rollback = before;
                    rollback.revision = after.revision + 1;
                    if self.replace(&value, &rollback, &permitted).is_ok() {
                        self.confirmed = Some(rollback);
                    } else { self.blocked = true; }
                }
                _ => self.blocked = true,
            }
            return Err(err);
        }
        self.confirmed = Some(after.clone());
        Ok(after.global_revision)
    }

    fn show_all(&self) -> Option<bool> {
        (!self.blocked).then(|| self.confirmed.as_ref().is_some_and(|entry| entry.show_all))
    }

    fn restore_global(&self, prefs: &mut Prefs) {
        if let Some(entry) = self.confirmed.as_ref()
            && entry.global_revision > prefs.compatibility_global_revision
        {
            prefs.proton_override = entry.global.clone();
            prefs.compatibility_global_revision = entry.global_revision;
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn w41_compatibility_receipt_keeps_global_and_filter_independent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut authority = CompatibilityPreferences::load(root.clone(), false);
    assert_eq!(authority.show_all(), Some(false));
    assert_eq!(CompatibilityPreferences::read(&root).unwrap(), None);
    assert!(authority.commit(None, Some(true), || false).is_err());
    assert_eq!(CompatibilityPreferences::read(&root).unwrap(), None);
    let global = Some("proton_11-arm64".to_string());
    let revision = authority.commit(Some(global.clone()), None, || true).unwrap();
    assert_eq!(authority.commit(None, Some(true), || true).unwrap(), revision);
    let reopened = CompatibilityPreferences::load(root.clone(), false);
    assert_eq!(reopened.show_all(), Some(true));
    let mut prefs = Prefs::default();
    reopened.restore_global(&mut prefs);
    assert_eq!(prefs.proton_override, global);
    prefs.proton_override = None; // a later independent change already saved by eframe
    reopened.restore_global(&mut prefs);
    assert_eq!(prefs.proton_override, None);
    assert!(authority.commit(None, Some(false), || true).is_ok());
    assert_eq!(CompatibilityPreferences::load(root.clone(), false).show_all(), Some(false));
    let before = CompatibilityPreferences::read(&root).unwrap();
    let mut stale = CompatibilityPreferences::load(root.clone(), false);
    let stages = std::cell::Cell::new(0);
    assert!(authority.commit(None, Some(true), || {
        let count = stages.get();
        stages.set(count + 1);
        count < 2 // refuse the exact second comparison after temporary staging
    }).is_err());
    assert_eq!(CompatibilityPreferences::read(&root).unwrap(), before);
    assert!(authority.commit(None, Some(true), || true).is_ok());
    assert!(stale.commit(Some(None), None, || true).is_err());
    assert_eq!(CompatibilityPreferences::load(root.clone(), false).show_all(), Some(true));
    assert_eq!(CompatibilityPreferences::load(root, true).show_all(), None);
}

struct CalibrationAuthority {
    root: PathBuf,
    confirmed: Option<CalibrationRecord>,
    values: CalibrationValues,
    blocked: bool,
}

impl CalibrationAuthority {
    fn load(root: PathBuf, legacy: &client::ControllerSettings) -> Self {
        let legacy = CalibrationValues::legacy(legacy);
        match read_calibration_record(&root) {
            Ok(confirmed) => {
                let values = confirmed.as_ref().map_or(legacy, |record| record.values.clone());
                Self { root, confirmed, values, blocked: false }
            }
            Err(_) => {
                // A malformed/unreadable file is not a missing file. Keep it
                // untouched, retain the legacy runtime fallback, refuse writes.
                tracing::warn!("Controller calibration readback unavailable; refusing new calibration writes");
                Self { root, confirmed: None, values: legacy, blocked: true }
            }
        }
    }

    fn recover_failed_write(&mut self, candidate: &CalibrationRecord) {
        match read_calibration_record(&self.root) {
            Ok(current) if current == self.confirmed => {}
            Ok(current) if current.as_ref() == Some(candidate) => {
                // Only roll back our own just-written revision; never replace
                // an independently changed record or delete a previous file.
                let Some(revision) = candidate.revision.checked_add(1) else {
                    self.blocked = true; return;
                };
                let restored = CalibrationRecord { format: CALIBRATION_FORMAT, revision, values: self.values.clone() };
                if replace_calibration_record(&self.root, &current, &restored, || true).is_ok() {
                    self.confirmed = Some(restored);
                } else {
                    self.blocked = true;
                }
            }
            _ => { self.blocked = true; }
        }
        if self.blocked {
            tracing::warn!("Controller calibration could not verify rollback; further edits are blocked");
        }
    }

    fn commit(
        &mut self, before: &CalibrationValues, after: &CalibrationValues,
        mut gate: impl FnMut() -> bool, mut publish: impl FnMut() -> bool,
    ) -> std::io::Result<()> {
        if self.blocked || before != &self.values || !after.valid() || !gate()
            || read_calibration_record(&self.root)? != self.confirmed
        { return Err(calibration_changed()); }
        if before == after {
            return if publish() { Ok(()) } else { Err(calibration_changed()) };
        }
        // Leave one revision reserved for rollback rather than wrapping.
        let revision = self.confirmed.as_ref().map_or(0, |record| record.revision).checked_add(1)
            .filter(|revision| *revision < u64::MAX).ok_or_else(calibration_invalid)?;
        let candidate = CalibrationRecord { format: CALIBRATION_FORMAT, revision, values: after.clone() };
        let stored = replace_calibration_record(&self.root, &self.confirmed, &candidate, &mut gate);
        if stored.is_ok() && gate() && publish() {
            self.values = after.clone();
            self.confirmed = Some(candidate);
            return Ok(());
        }
        self.recover_failed_write(&candidate);
        Err(stored.err().unwrap_or_else(calibration_changed))
    }
}

static CALIBRATION_AUTHORITY: std::sync::OnceLock<Mutex<CalibrationAuthority>> = std::sync::OnceLock::new();

fn load_controller_preferences(root: &std::path::Path, legacy: &client::ControllerSettings) -> client::ControllerSettings {
    let authority = CalibrationAuthority::load(root.to_path_buf(), legacy);
    let mut settings = legacy.clone();
    authority.values.apply(&mut settings);
    let _ = CALIBRATION_AUTHORITY.set(Mutex::new(authority));
    settings
}

fn controller_preferences_for_save() -> client::ControllerSettings {
    let mut current = client::controller_settings();
    if let Some(authority) = CALIBRATION_AUTHORITY.get() {
        let authority = authority.lock().unwrap_or_else(|poison| poison.into_inner());
        // eframe is only a compatibility mirror. It cannot replace a
        // separately verified calibration revision on the next startup.
        if authority.confirmed.is_some() { authority.values.apply(&mut current); }
    }
    current
}

/// Common transaction for calibration controls and resets; no producer or
/// input lock is held while reading, staging, replacing or syncing the file.
pub(crate) fn commit_controller_preferences(
    expected: &client::ControllerSettings, next: client::ControllerSettings, gate: impl FnMut() -> bool,
) -> std::io::Result<()> {
    commit_controller_preferences_guarded(expected, next, gate, |apply| apply())
}

/// A visit-bound caller may additionally serialize just the final nonblocking
/// memory publication with its input/wake lease. The guard cannot contain I/O.
pub(crate) fn commit_controller_preferences_guarded(
    expected: &client::ControllerSettings, next: client::ControllerSettings, mut gate: impl FnMut() -> bool,
    mut publish_guard: impl FnMut(&mut dyn FnMut() -> bool) -> bool,
) -> std::io::Result<()> {
    let before = CalibrationValues::from_settings(expected);
    let after = CalibrationValues::from_settings(&next);
    let published = std::cell::Cell::new(false);
    let mut apply = || {
        if client::controller_settings() != *expected { return false; }
        client::set_controller_settings(next.clone());
        published.set(true);
        client::controller_settings() == next
    };
    // Non-calibration settings retain their existing path and do not create
    // or overwrite a calibration record; serialize publication via the guard.
    if before == after {
        return if gate() && publish_guard(&mut apply) { Ok(()) } else { Err(calibration_changed()) };
    }
    let authority = CALIBRATION_AUTHORITY.get().ok_or_else(calibration_changed)?;
    let mut authority = authority.lock().unwrap_or_else(|p| p.into_inner());
    let result = authority.commit(&before, &after,
        || gate() && client::controller_settings() == *expected,
        || publish_guard(&mut apply));
    if result.is_err() && published.get() {
        // No stale whole-settings restore. If a publication raced with an
        // unrelated preference change, revert only the calibration we own.
        let mut current = client::controller_settings();
        if CalibrationValues::from_settings(&current) == after {
            before.apply(&mut current);
            client::set_controller_settings(current);
        }
    }
    result
}

/// Only notifications are coalesced; all payloads still use the normal FIFO.
#[derive(Default)]
struct PassiveDeadline(std::sync::atomic::AtomicU64);

#[derive(Debug, Eq, PartialEq)]
enum DeadlineAction { Wait(std::time::Duration), Wake, Quiet }

impl PassiveDeadline {
    const DIRTY: u64 = 1 << 63;
    const PERIOD: u64 = 2_000;

    // Exactly one producer starts a timer. An early FIFO drain can clear
    // DIRTY, but cannot disarm its absolute deadline or start a second timer.
    fn reserve(&self, now_ms: u64) -> Option<std::time::Duration> {
        use std::sync::atomic::Ordering::{Acquire, AcqRel};
        let due = now_ms.saturating_add(Self::PERIOD).min(Self::DIRTY - 1);
        let mut old = self.0.load(Acquire);
        loop {
            if old & Self::DIRTY != 0 { return None; }
            let next = if old == 0 { due } else { old };
            match self.0.compare_exchange_weak(old, next | Self::DIRTY, AcqRel, Acquire) {
                Ok(_) if old == 0 => return Some(std::time::Duration::from_millis(due.saturating_sub(now_ms))),
                Ok(_) => return None,
                Err(seen) => old = seen,
            }
        }
    }

    // Before try_recv: the FIFO will observe all packets that reserved before
    // this point. A producer racing after us may leave one harmless wake.
    fn starting_fifo_drain(&self) {
        self.0.fetch_and(!Self::DIRTY, std::sync::atomic::Ordering::AcqRel);
    }

    fn at_deadline(&self, now_ms: u64) -> DeadlineAction {
        use std::sync::atomic::Ordering::{Acquire, AcqRel};
        let mut old = self.0.load(Acquire);
        loop {
            if old == 0 { return DeadlineAction::Quiet; }
            let due = old & !Self::DIRTY;
            if now_ms < due {
                return DeadlineAction::Wait(std::time::Duration::from_millis(due - now_ms));
            }
            // Retain the reservation until the single timer owner has actually
            // issued the wake. Being preempted here must not release a second
            // timer that could deliver two repaints back-to-back.
            let dirty = old & Self::DIRTY != 0;
            match self.0.compare_exchange_weak(old, if dirty { due } else { 0 }, AcqRel, Acquire) {
                Ok(_) if dirty => return DeadlineAction::Wake,
                Ok(_) => return DeadlineAction::Quiet,
                Err(seen) => old = seen,
            }
        }
    }

    fn delivered(&self, now_ms: u64) -> Option<std::time::Duration> {
        use std::sync::atomic::Ordering::{Acquire, AcqRel};
        let due = now_ms.saturating_add(Self::PERIOD).min(Self::DIRTY - 1);
        let mut old = self.0.load(Acquire);
        loop {
            // New payload while waking? The same timer owns the next full
            // window. Clearing a clean reservation lets the next producer arm.
            let dirty = old & Self::DIRTY != 0;
            let next = if dirty { Self::DIRTY | due } else { 0 };
            match self.0.compare_exchange_weak(old, next, AcqRel, Acquire) {
                Ok(_) if dirty => return Some(std::time::Duration::from_millis(due.saturating_sub(now_ms))),
                Ok(_) => return None,
                Err(seen) => old = seen,
            }
        }
    }
}

// The actor still publishes every typed receipt. Only repeated wakeups are
// folded. A single-peer delta applied twice consecutively is idempotent;
// any other FIFO event invalidates that proof (particularly roster or login).
#[derive(Default)]
struct LibraryFrameWake(Option<(model::SteamId, u64, client::state::LibraryFriendPresenceDelta)>);

impl LibraryFrameWake {
    fn repeated(&mut self, e: &Event) -> bool {
        let key = match e {
            Event::LibraryFriendPresence { owner, epoch, deltas } => match deltas.as_slice() {
                [delta] => Some((*owner, *epoch, *delta)),
                _ => None,
            },
            _ => None,
        };
        let prior = std::mem::replace(&mut self.0, key);
        key.is_some() && key == prior
    }
}

// One outstanding immediate wake drains all already-queued CM batches.
// Clear before try_recv; after the drain starts a racing send can always wake.
#[derive(Default)]
struct LibraryFrameSignal(std::sync::atomic::AtomicBool);
impl LibraryFrameSignal {
    fn reserve(&self) -> bool { !self.0.swap(true, std::sync::atomic::Ordering::AcqRel) }
    fn starting_fifo_drain(&self) { self.0.store(false, std::sync::atomic::Ordering::Release); }
}

#[derive(Clone)]
struct ClientWakeRoutes {
    friends_open: Arc<std::sync::atomic::AtomicBool>,
    passive_root: Arc<std::sync::atomic::AtomicBool>,
    deadline: Arc<PassiveDeadline>,
    library_signal: Arc<LibraryFrameSignal>,
    since: std::time::Instant,
}
impl Default for ClientWakeRoutes {
    fn default() -> Self {
        Self { friends_open: Default::default(), passive_root: Default::default(),
            deadline: Default::default(), library_signal: Default::default(), since: std::time::Instant::now() }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClientWakeTier { Silent, Deferred, Immediate(crate::perf_trace::ClientCause) }

fn client_wake_tier(e: &Event, passive_root: bool) -> ClientWakeTier {
    use crate::perf_trace::ClientCause as C;
    use ClientWakeTier::*;
    // Never synthesize a packet, inspect user text or drop an event here.
    // Unhandled is diagnostic traffic, regardless of the visible route.
    if matches!(e, Event::Unhandled { .. }) { return Silent; }
    if passive_root {
        match e {
            Event::GroupMemberChanged { .. } | Event::GroupMembersUpdated { .. }
            | Event::GroupHeaderUpdated(_) | Event::GroupRoomsChanged { .. } | Event::GroupAck { .. }
            | Event::ChatGroups(_) | Event::ChatGroupUpdated(_) | Event::ChatGroupRemoved(_)
            | Event::GroupMessageDeleted { .. } | Event::GroupMessageReaction { .. }
            | Event::NotificationAccess { .. } | Event::InventoryAccess { .. } | Event::FeeRules(_)
            | Event::Regions(_) | Event::Email { .. } | Event::Level(_) | Event::Profile(_)
            | Event::OfflinePlaytime(_) | Event::OfflinePlayHistory { .. } => return Silent,
            Event::Personas(_) | Event::Friends(_) | Event::AppNames(_)
            | Event::AchievementProgress(_) | Event::Achievements { .. } | Event::AchievementUnlocks { .. }
            | Event::FamilyRunningApps { .. } | Event::Notifications(_) | Event::CloudPending(_)
            | Event::CloudPendingOwned { .. } | Event::Wallet { .. } | Event::AccountInfo { .. }
            | Event::Licenses { .. } | Event::Wishlist(_) | Event::Cart(_)
            | Event::FollowedApps(_) | Event::StoreRecsStarted(_) | Event::StoreRecommendations { .. }
            | Event::Apps(_) | Event::StoreOsCoverage(_) => return Deferred,
            _ => {}
        }
    }
    // New variants and solicited replies default to immediate: presence
    // snapshots may wait, but launch, chat, consent and transfer flows cannot.
    Immediate(match e {
        Event::Unhandled { .. } => C::Unhandled,
        Event::GroupMemberChanged { .. } | Event::GroupMembersUpdated { .. } | Event::GroupHeaderUpdated(_)
        | Event::GroupRoomsChanged { .. } | Event::GroupAck { .. } | Event::ChatGroups(_)
        | Event::ChatGroupUpdated(_) | Event::ChatGroupRemoved(_) | Event::GroupMessage(_)
        | Event::GroupMessageDeleted { .. } | Event::GroupMessageReaction { .. }
        | Event::GroupJoined(_) | Event::GroupHistory { .. } => C::Group,
        Event::Friends(_) | Event::Personas(_) | Event::LibraryFriendPresence { .. }
            | Event::FamilyRunningApps { .. } => C::Presence,
        Event::Apps(_) | Event::StoreOsCoverage(_) | Event::Licenses { .. } | Event::AppNames(_) | Event::Achievements { .. } | Event::AchievementProgress(_)
        | Event::AchievementUnlocks { .. } | Event::Wishlist(_) | Event::Cart(_) | Event::FollowedApps(_)
        | Event::StoreRecsStarted(_) | Event::StoreRecommendations { .. } => C::Catalog,
        Event::Wallet { .. } | Event::AccountInfo { .. } | Event::FeeRules(_) | Event::Regions(_)
        | Event::Email { .. } | Event::Level(_) | Event::Profile(_) | Event::OfflinePlaytime(_) | Event::OfflinePlayHistory { .. }
        | Event::InventoryAccess { .. } => C::Account,
        Event::NotificationAccess { .. } | Event::Notifications(_) | Event::NotificationsArrived(_)
        | Event::NotificationPopupOffer { .. } | Event::NotificationPopupRetired => C::Notif,
        Event::Download(_) | Event::DownloadQueue(_) | Event::DownloadFinished { .. }
        | Event::VerifyFinished { .. } | Event::MoveProgress { .. } | Event::MoveFinished { .. }
        | Event::BackupProgress { .. } | Event::BackupFinished { .. } | Event::RestoreProgress { .. }
        | Event::RestoreFinished { .. } => C::Download,
        Event::GameLaunching { .. } | Event::GameStarted { .. } | Event::GameStopped { .. }
        | Event::NativeLauncherExit { .. } | Event::RequestedGameExit { .. }
        | Event::GameAttached { .. } | Event::GameOverlay { .. } | Event::GameTextInputOpen { .. }
        | Event::GameTextInputDismiss { .. } | Event::GameAchievementsUnlocked { .. } | Event::LaunchMode { .. }
        | Event::AntiCheatWarning { .. } | Event::SteamHandoffRequested { .. } | Event::RelaunchForSteamDrm { .. }
        | Event::ShaderCompile { .. } | Event::ShaderCompileDone { .. } | Event::InstallScript { .. }
        | Event::CloudReport { .. } | Event::CloudSyncing { .. } | Event::CloudSkipped { .. }
        | Event::CloudInitialConflictCheck { .. }
        | Event::CloudPending(_) | Event::CloudPendingOwned { .. } | Event::GameLobby { .. }
        | Event::GameConnect { .. } => C::Game,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Event::LaunchCancelled { .. } | Event::SteamExitRequested { .. } => C::Game,
        Event::LaunchScoped { .. } => C::Game,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        Event::HeldDownloads { .. } => C::Download,
        Event::Link(_) | Event::ConnectionError { .. } | Event::Connecting | Event::LoggedIn { .. }
        | Event::ConnectionErrorScoped { .. } | Event::ConnectingScoped { .. }
        | Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::LoginCancelled | Event::Error(_)
        | Event::GuardRequired { .. } | Event::GuardCodeRejected(_) | Event::QrChallenge { .. }
        | Event::Typing { .. } | Event::Message(_) | Event::History { .. }
        | Event::DirectHistoryStarted(_) | Event::DirectHistoryPage { .. } => C::Interactive,
        _ => C::Other,
    })
}

#[cfg(test)]
mod w38a_client_wake_tests {
    use super::*;
    #[test]
    fn unrelated_frames_never_rearm_or_strand_the_timer() {
        let d = PassiveDeadline::default();
        assert_eq!(d.reserve(5).unwrap().as_millis(), 2000);
        for now in 6..2005 {
            d.starting_fifo_drain();
            assert!(d.reserve(now).is_none());
        }
        assert_eq!(d.at_deadline(2004), DeadlineAction::Wait(std::time::Duration::from_millis(1)));
        assert_eq!(d.at_deadline(2005), DeadlineAction::Wake);
        assert_eq!(d.delivered(2005), None);
        assert_eq!(d.reserve(2005).unwrap().as_millis(), 2000);
        d.starting_fifo_drain();
        assert_eq!(d.at_deadline(4005), DeadlineAction::Quiet); // all payloads drained
        assert_eq!(d.at_deadline(4006), DeadlineAction::Quiet); // no idle ticker
    }
    #[test]
    fn deferred_output_is_spaced_by_real_expiry_not_by_an_early_paint() {
        let d = PassiveDeadline::default();
        let mut starts = Vec::new();
        let mut wakes = Vec::new();
        for now in 0..=10_000 {
            if now % 7 == 0 { d.starting_fifo_drain(); }
            if d.reserve(now).is_some() { starts.push(now); }
            if d.at_deadline(now) == DeadlineAction::Wake {
                wakes.push(now);
                assert_eq!(d.delivered(now), None);
            }
        }
        assert_eq!(starts, [0, 2001, 4002, 6003, 8004]);
        assert_eq!(wakes, [2000, 4001, 6002, 8003]);
    }
    #[test]
    fn delayed_delivery_cannot_bunch_two_actual_wakes() {
        let d = PassiveDeadline::default();
        assert!(d.reserve(0).is_some());
        assert_eq!(d.at_deadline(2000), DeadlineAction::Wake);
        // The single timer owner is preempted before delivering its wake.
        assert!(d.reserve(6000).is_none());
        assert_eq!(d.delivered(8000).unwrap().as_millis(), 2000);
        assert_eq!(d.at_deadline(9999), DeadlineAction::Wait(std::time::Duration::from_millis(1)));
        assert_eq!(d.at_deadline(10000), DeadlineAction::Wake);
        assert_eq!(d.delivered(10000), None);
    }
    #[test]
    fn concurrent_producers_reserve_a_single_passive_timer() {
        let deadline = PassiveDeadline::default();
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..12).map(|_| s.spawn(|| deadline.reserve(100))).collect();
            assert_eq!(workers.into_iter().filter_map(|w| w.join().unwrap()).count(), 1);
        });
    }
    #[test]
    fn tier_is_contextual_and_does_not_classify_on_private_payloads() {
        use crate::perf_trace::ClientCause as C;
        use ClientWakeTier::*;
        for passive in [false, true] {
            assert_eq!(client_wake_tier(&Event::Unhandled { emsg: 7, name: String::new() }, passive), Silent);
            assert_eq!(client_wake_tier(&Event::Typing { from: 7 }, passive), Immediate(C::Interactive));
            assert_eq!(client_wake_tier(&Event::GameStarted { app_id: 7 }, passive), Immediate(C::Game));
            assert_eq!(client_wake_tier(&Event::NativeLauncherExit {
                owner: 8, epoch: 2, app_id: 7, reason: client::NativeLauncherReason::Code(137),
            }, passive), Immediate(C::Game));
            assert_eq!(client_wake_tier(&Event::RequestedGameExit { owner: 8, app_id: 7 }, passive), Immediate(C::Game));
            assert_eq!(client_wake_tier(&Event::NotificationsArrived(vec![]), passive), Immediate(C::Notif));
            assert_eq!(client_wake_tier(&Event::NotificationPopupRetired, passive), Immediate(C::Notif));
        }
        assert_eq!(client_wake_tier(&Event::ChatGroups(vec![]), true), Silent);
        assert_eq!(client_wake_tier(&Event::ChatGroups(vec![]), false), Immediate(C::Group));
        assert_eq!(client_wake_tier(&Event::Apps(vec![]), true), Deferred);
        assert_eq!(client_wake_tier(&Event::Licenses { count: 133 }, true), Deferred);
        assert_eq!(client_wake_tier(&Event::Licenses { count: 133 }, false), Immediate(C::Catalog));
        assert_eq!(
            client_wake_tier(&Event::AccountInfo { persona_name: String::new(), country: String::new() }, true),
            Deferred
        );
        assert_eq!(
            client_wake_tier(&Event::AccountInfo { persona_name: String::new(), country: String::new() }, false),
            Immediate(C::Account)
        );
        assert_eq!(client_wake_tier(&Event::Personas(vec![]), true), Deferred);
        assert_eq!(client_wake_tier(&Event::Personas(vec![]), false), Immediate(C::Presence));
        let typed = Event::LibraryFriendPresence { owner: 1, epoch: 3, deltas: Vec::new() };
        assert_eq!(client_wake_tier(&typed, true), Immediate(C::Presence));
        assert_eq!(client_wake_tier(&typed, false), Immediate(C::Presence));
    }

    #[test]
    fn w52_library_frame_wakes_keep_fifo_and_urgent_transitions() {
        use client::state::{LibraryFriendGameDelta as Game, LibraryFriendPresenceDelta as Delta};
        let packet = |epoch, game| Event::LibraryFriendPresence { owner: 1, epoch,
            deltas: vec![Delta { peer: 2, status: Some(Some(model::PersonaState::Online)), game }] };
        let at = packet(3, Game::Known(Some(7)));
        let switch = packet(3, Game::Known(Some(8)));
        let hide = Event::LibraryFriendPresence { owner: 1, epoch: 3,
            deltas: vec![Delta { peer: 2, status: Some(Some(model::PersonaState::Invisible)), game: Game::Unchanged }] };
        let mut seen = LibraryFrameWake::default();
        assert!(!seen.repeated(&at));
        for _ in 0..512 { assert!(seen.repeated(&at)); }
        assert!(!seen.repeated(&switch));
        assert!(!seen.repeated(&hide));
        assert!(!seen.repeated(&Event::Friends(vec![])));
        assert!(!seen.repeated(&hide));
        assert!(!seen.repeated(&packet(4, Game::Known(Some(8)))));
        let signal = LibraryFrameSignal::default();
        assert!(signal.reserve());
        for _ in 0..512 { assert!(!signal.reserve()); }
        signal.starting_fifo_drain();
        assert!(signal.reserve());
    }

    #[test]
    fn w33_store_recs_wakes_preserve_ticket_fifo_and_revoke() {
        use client::store_recs::{StoreRecsResult as R, StoreRecsTicket as T};
        use crate::perf_trace::ClientCause as C;
        use ClientWakeTier::*;

        let login = || Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let epoch = |epoch| Event::LaunchEpoch { owner: 7, epoch };
        let first = T { owner: 7, launch_epoch: 3, language: "english".into(), attempt: 91 };
        let newer = T { language: "schinese".into(), attempt: 92, ..first.clone() };
        let stale = T { attempt: 93, ..newer.clone() };
        let fresh = T { launch_epoch: 4, attempt: 94, ..newer.clone() };
        let result = |ticket: &T, failed| Event::StoreRecommendations {
            ticket: ticket.clone(), result: R { data: model::StoreRecommendations::default(), failed },
        };
        let mut state = State::default();
        for event in [login(), epoch(3), Event::Link(client::Link::Online)] {
            state.apply(&event);
        }

        // Like the app sink, keep every event in the FIFO; the passive timer
        // coalesces notifications only. Changing the visible language does not
        // discard these stamped admissions/results before State can order them.
        let (send, recv) = std::sync::mpsc::channel();
        let deadline = PassiveDeadline::default();
        for (i, event) in [
            Event::StoreRecsStarted(first.clone()),
            Event::StoreRecsStarted(newer.clone()),
            result(&first, 0),
            result(&newer, 1),
            Event::StoreRecsStarted(newer.clone()),
            result(&newer, 0),
        ].into_iter().enumerate() {
            assert_eq!(client_wake_tier(&event, true), Deferred);
            assert_eq!(client_wake_tier(&event, false), Immediate(C::Catalog));
            assert!(send.send(event).is_ok());
            assert_eq!(deadline.reserve(i as u64).is_some(), i == 0);
        }
        for event in [
            Event::Link(client::Link::Offline),
            Event::Link(client::Link::Online),
        ] {
            assert!(matches!(client_wake_tier(&event, true), Immediate(_)));
            assert!(send.send(event).is_ok());
        }
        for event in [Event::StoreRecsStarted(stale.clone()), result(&stale, 0)] {
            assert_eq!(client_wake_tier(&event, true), Deferred);
            assert!(send.send(event).is_ok());
        }
        for event in [login(), epoch(4)] {
            assert!(matches!(client_wake_tier(&event, true), Immediate(_)));
            assert!(send.send(event).is_ok());
        }
        for event in [Event::StoreRecsStarted(fresh.clone()), result(&fresh, 0)] {
            assert!(send.send(event).is_ok());
        }

        // Immediate revoke can trigger a drain before the deferred deadline.
        // It must not leapfrog the queued Started/result or strand a timer.
        deadline.starting_fifo_drain();
        let apply_next = |state: &mut State| {
            let event = recv.try_recv().expect("every queued payload is retained");
            assert!(content_reply_matches(&event, "english"));
            state.apply(&event);
        };
        apply_next(&mut state);
        assert!(state.store_recs_pending("english"));
        apply_next(&mut state);
        assert!(state.store_recs_pending("schinese") && !state.store_recs_pending("english"));
        apply_next(&mut state);
        assert!(state.store_recs_pending("schinese") && state.store_recs_for("english").is_none());
        apply_next(&mut state);
        assert_eq!(state.store_recs_failed("schinese"), 1);
        assert!(state.store_recs_for("schinese").is_some() && state.store_recs_for("english").is_none());
        apply_next(&mut state);
        apply_next(&mut state);
        assert_eq!(state.store_recs_failed("schinese"), 1, "duplicates cannot reopen or replace terminal");
        apply_next(&mut state); // Offline
        assert!(state.store_recs_for("schinese").is_none());
        apply_next(&mut state); // Online alone does not re-arm the old epoch
        apply_next(&mut state);
        apply_next(&mut state);
        assert!(!state.store_recs_pending("schinese") && state.store_recs_for("schinese").is_none());
        apply_next(&mut state); // same-account login
        apply_next(&mut state); // fresh epoch
        apply_next(&mut state);
        assert!(state.store_recs_pending("schinese"));
        apply_next(&mut state);
        assert!(state.store_recs_for("schinese").is_some() && state.store_recs_for("english").is_none());
        assert!(recv.try_recv().is_err());
        assert_eq!(deadline.at_deadline(2000), DeadlineAction::Quiet);
    }
}

/// Shared theme manager state between `SteamApp` and `Settings → Appearance`.
pub struct ThemeState {
    pub manager: themes::ThemeManager,
    pub hot_reload: bool,
    pub last_error: Option<String>,
    pub dirty: bool,
    pub revision: u64,
}

pub type SharedThemeManager = Arc<Mutex<ThemeState>>;
pub type SharedLibraryLayout = Arc<Mutex<Vec<themes::Node>>>;

fn lcd_subpixel_enabled() -> bool {
    cfg!(target_os = "linux") && std::env::var("STEAMRS_LCD").as_deref() != Ok("0")
}

/// Stored requests, not an enumeration of modes the currently attached screen supports.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) enum ResolutionPreset {
    #[serde(rename = "640x360")]
    Sd360,
    #[serde(rename = "800x450")]
    Sd450,
    #[serde(rename = "1024x576")]
    Sd576,
    #[serde(rename = "1280x720")]
    Hd,
    #[serde(rename = "1280x800")]
    Wxga,
    #[serde(rename = "1600x900")]
    HdPlus,
    #[serde(rename = "1920x1080")]
    FullHd,
    #[serde(rename = "2560x1440")]
    Qhd,
    #[serde(rename = "3840x2160")]
    Uhd,
    #[default]
    #[serde(rename = "default", other)]
    Default,
}

impl ResolutionPreset {
    pub(crate) const fn dimensions(self) -> Option<(u32,u32)> {
        use ResolutionPreset::*;
        match self {
            Default=>None, Sd360=>Some((640,360)), Sd450=>Some((800,450)),
            Sd576=>Some((1024,576)), Hd=>Some((1280,720)), Wxga=>Some((1280,800)),
            HdPlus=>Some((1600,900)), FullHd=>Some((1920,1080)), Qhd=>Some((2560,1440)),
            Uhd=>Some((3840,2160)),
        }
    }
    pub(crate) const fn wire(self) -> Option<&'static str> {
        use ResolutionPreset::*;
        match self {
            Default=>None, Sd360=>Some("640x360"), Sd450=>Some("800x450"),
            Sd576=>Some("1024x576"), Hd=>Some("1280x720"), Wxga=>Some("1280x800"),
            HdPlus=>Some("1600x900"), FullHd=>Some("1920x1080"), Qhd=>Some("2560x1440"),
            Uhd=>Some("3840x2160"),
        }
    }
    pub(crate) fn from_wire(value: &str) -> Option<Self> {
        use ResolutionPreset::*;
        match value {
            "640x360"=>Some(Sd360),"800x450"=>Some(Sd450),"1024x576"=>Some(Sd576),
            "1280x720"=>Some(Hd),"1280x800"=>Some(Wxga),"1600x900"=>Some(HdPlus),
            "1920x1080"=>Some(FullHd),"2560x1440"=>Some(Qhd),"3840x2160"=>Some(Uhd),
            _=>None,
        }
    }
}

/// The launcher's global cap record, not the cached UI preference or a physical
/// mode. Missing/invalid records cannot claim a finite saved cap.
pub(crate) fn read_game_resolution_cap(path:&std::path::Path) -> std::io::Result<Option<(ResolutionPreset,bool)>> {
    use std::io::{Error,ErrorKind,Read};
    let meta=match std::fs::symlink_metadata(path) {
        Err(e) if e.kind()==ErrorKind::NotFound=>return Ok(None),
        result=>result?,
    };
    if !meta.is_file() || meta.len()>4096 {return Err(Error::new(ErrorKind::InvalidData,"invalid game cap record"));}
    let file=std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {return Err(Error::new(ErrorKind::InvalidData,"invalid game cap record"));}
    let mut bytes=Vec::new();file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len()>4096 {return Err(Error::new(ErrorKind::InvalidData,"invalid game cap record"));}
    #[derive(Deserialize)]
    struct Cap {resolution_override:serde_json::Value,apply_resolution_to_internal:bool}
    let cap:Cap=serde_json::from_slice(&bytes).map_err(Error::other)?;
    let preset=match &cap.resolution_override {
        serde_json::Value::Null=>ResolutionPreset::Default,
        serde_json::Value::String(value)=>ResolutionPreset::from_wire(value).ok_or_else(||Error::new(ErrorKind::InvalidData,"unknown game cap"))?,
        _=>return Err(Error::new(ErrorKind::InvalidData,"invalid game cap")),
    };
    Ok(Some((preset,cap.apply_resolution_to_internal)))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DisplayResolutionPrefs {
    pub automatic: bool,
    pub manual: ResolutionPreset,
    pub game_max: ResolutionPreset,
}

impl Default for DisplayResolutionPrefs {
    fn default() -> Self {
        Self { automatic: true, manual: ResolutionPreset::Default, game_max: ResolutionPreset::Default }
    }
}

/// Stable, owner-local Library display preferences only. Unknown numeric
/// codes are treated as defaults by the native Library projection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LibrarySortReadback {
    pub(crate) steam: Option<u8>,
    pub(crate) nonsteam: Option<u8>,
    pub(crate) collections: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LibrarySortSnapshot {
    category: Option<LibrarySortReadback>,
    views: Option<std::collections::BTreeMap<String,u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LibrarySortUiView {
    Steam(String),
    NonSteam,
    Collections,
}

/// Only the actual Library projection may claim this local save notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LibrarySortUiScope {
    pub(crate) owner: model::SteamId,
    pub(crate) login: u64,
    pub(crate) connection: Option<u64>,
    pub(crate) visit: u64,
    pub(crate) epoch: u64,
    pub(crate) view: LibrarySortUiView,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LibrarySortIntent {
    scope: LibrarySortUiScope,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LibrarySortSaveFailure {
    Rejected,
    ReadUnavailable,
    RollbackUnavailable,
}

#[derive(Clone, Debug)]
enum LibrarySortUiReceipt {
    Pending(LibrarySortIntent),
    Failed(LibrarySortIntent, LibrarySortSaveFailure),
}

impl LibrarySortUiReceipt {
    fn intent(&self) -> &LibrarySortIntent {
        match self {
            Self::Pending(intent) | Self::Failed(intent, _) => intent,
        }
    }
}

/// Local native chat typography. Retain Steam's stable 1/2/3 values;
/// malformed, absent and future values keep the previous default density.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "serde_json::Value", into = "u8")]
#[repr(u8)]
pub(crate) enum ChatFontSize {
    Small = 1,
    #[default]
    Default = 2,
    Large = 3,
}
impl From<serde_json::Value> for ChatFontSize {
    fn from(value: serde_json::Value) -> Self {
        match value.as_u64() {
            Some(1) => Self::Small,
            Some(3) => Self::Large,
            _ => Self::Default,
        }
    }
}
impl From<ChatFontSize> for u8 {
    fn from(value: ChatFontSize) -> Self { value as u8 }
}
impl ChatFontSize {
    pub(crate) const ALL: [Self;3] = [Self::Small,Self::Default,Self::Large];
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Small => "friends-chat-font-small",
            Self::Default => "friends-chat-font-default",
            Self::Large => "friends-chat-font-large",
        }
    }
    pub(crate) const fn factor(self) -> f32 {
        match self { Self::Small => 0.82, Self::Default => 1.0, Self::Large => 1.18 }
    }
}

/// Local received-media layout preference; a revision invalidates old
/// reveal/lightbox receipts even in a viewport that missed intervening frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ChatInlinePolicy {
    pub(crate) enabled: bool,
    pub(crate) revision: u64,
}

/// Local account-scoped friend-list presentation choices. These are not
/// Steam friend/group mutations and never carry a roster or category name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FriendCategoryPrefs {
    pub(crate) hide_offline_in_categories: bool,
    pub(crate) hide_categorized_in_main: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: Theme,
    pub zoom: f32,
    pub disabled: Vec<String>,
    pub ext_data: HashMap<String, String>,
    pub page: String,
    pub friends_open: bool,
    /// Device-local social sign-in at client startup; independent of opening the Friends window.
    pub(crate) sign_in_to_friends_on_startup: bool,
    /// Local layout and label options shared by the native friends surfaces.
    pub friends_compact: bool,
    pub friends_sort_status: bool,
    /// Ignore away/busy rank within the existing native status buckets.
    /// Older preferences retain their original status ordering.
    pub friends_ignore_away_sort: bool,
    pub friends_group_by_game: bool,
    #[serde(default)]
    friend_category_prefs: std::collections::BTreeMap<u64, FriendCategoryPrefs>,
    pub friends_nickname_parens: bool,
    // Missing older fields keep the original static avatar behavior.
    friends_animated_avatars: bool,
    #[serde(skip)]
    friends_avatar_motion_pending: Option<bool>,
    #[serde(skip)]
    friends_avatar_motion_failed: bool,
    pub qam_friends_compact: bool,
    /// Local Home favorites density, scoped to its owner. Missing legacy preferences keep the original layout.
    #[serde(default)]
    favorite_friends_compact_by_account: std::collections::BTreeSet<u64>,
    pub(crate) chat_font_size: ChatFontSize,
    chat_disable_inline_media: bool,
    #[serde(skip)]
    chat_inline_policy_revision: u64,
    pub(crate) chat_tab_restore: chat_tab_restore::Saved,
    pub overlay_enabled: bool,
    #[serde(default)]
    pub fps_counter: crate::builtin::settings::FpsCorner,
    #[serde(default)]
    pub fps_high_contrast: bool,
    /// Show the "What's new" news shelf on the library home.
    #[serde(default = "yes")]
    pub show_whats_new: bool,
    #[serde(default)]
    pub steam_profile_ui: bool,
    /// Account to sign in automatically at startup (cleared on log out).
    pub auto_login: Option<String>,
    /// Interface language code; `None` follows the system.
    pub language: Option<String>,
    /// Explicit Steam runtime UI preference, distinct from Aurora-only locale overrides.
    pub steam_ui_language: Option<String>,
    /// The first-launch language question was answered.
    pub language_asked: bool,
    pub close_to_tray: bool,
    /// Show the account picker at startup instead of signing in automatically.
    pub ask_account: bool,
    #[serde(default = "yes")]
    pub auto_updates: bool,
    #[serde(default = "yes")]
    pub cloud: bool,
    #[serde(default = "yes")]
    pub toast_messages: bool,
    #[serde(default = "yes")]
    pub toast_notifications: bool,
    /// A master mute. Older settings retain both original category choices.
    #[serde(default)]
    pub do_not_disturb: bool,
    #[serde(default)]
    pub hide_chat_previews: bool,
    /// Offline mode was on at exit: start offline again, like Steam.
    pub wants_offline: bool,
    /// Start in offline mode by itself when Steam can't be reached.
    pub auto_offline: bool,
    /// Friends pinned to the top of the list ("Favorites"), like Steam (legacy global list, migrated per-account).
    #[serde(default)]
    pub favorite_friends: Vec<u64>,
    /// Per-account pinned favorite friends keyed by account `SteamId`.
    #[serde(default)]
    pub favorite_friends_by_account: std::collections::BTreeMap<u64, Vec<u64>>,
    /// Mouse wheel and touchpad scroll distance, as a multiple of egui's.
    pub scroll_speed: f32,
    /// Glide mouse-wheel steps over a few frames (egui's smoothing).
    pub smooth_scroll: bool,
    /// Draw the main window at most 60 times a second, even on faster
    /// monitors (Settings > Accessibility).
    #[serde(default)]
    pub cap_fps: bool,
    /// The player has seen the one-time notice for Steam-DRM games (how they
    /// start through a background Steam instance).
    #[serde(default)]
    pub drm_host_ack: bool,
    /// Linux: a Proton/compat tool (internal name) chosen to run Windows games
    /// with, instead of Steam's pick. `None` follows Steam's choice.
    #[serde(default)]
    pub proton_override: Option<String>,
    // Monotonic local sidecar receipt already represented by this eframe snapshot.
    #[serde(default)]
    compatibility_global_revision: u64,
    /// Linux: a Proton forced for single games (their Manage menu).
    #[serde(default)]
    pub proton_per_app: std::collections::BTreeMap<model::AppId, String>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[serde(default)]
    pub odin_display_per_app: std::collections::BTreeMap<model::AppId, client::odin_display::Choice>,
    /// Games whose first-launch anti-cheat warning was accepted.
    pub anti_cheat_acknowledged: BTreeSet<model::AppId>,
    /// Linux: compile a game's shaders before it starts (Settings > Downloads).
    #[serde(default = "yes")]
    pub precompile_shaders: bool,
    /// Steam's "Allow downloads during gameplay", set before every game.
    #[serde(default)]
    pub gameplay_downloads: bool,
    /// Global controller & Steam Input settings (Settings → Controller).
    #[serde(default)]
    pub controller: client::ControllerSettings,
    /// Per-game selected Steam Input configuration (Auto, LocalFile, Workshop).
    #[serde(default)]
    pub controller_bindings: std::collections::BTreeMap<model::AppId, client::BindingChoice>,
    /// The main window's last size, position and maximized state, restored on
    /// the next run (the sign-in and splash windows always center small).
    #[serde(default)]
    pub win_size: Option<[f32; 2]>,
    #[serde(default)]
    pub win_pos: Option<[f32; 2]>,
    #[serde(default)]
    pub win_maximized: bool,
    /// Active installed theme id (`None` = Default Aurora UI).
    #[serde(default)]
    pub active_theme_id: Option<String>,
    /// Watch active theme files on disk and hot-reload on change.
    #[serde(default)]
    pub hot_reload_themes: bool,
    /// Compact single-column library Small Mode (`View -> Small Mode`).
    #[serde(default)]
    pub small_mode: bool,
    /// Start in Big Picture after signing in (or from login on Steam Deck).
    pub bigpicture_start: bool,
    /// True once the user explicitly toggled `bigpicture_start` in Settings.
    /// Until then, Steam Deck hardware auto-starts in Big Picture even if an
    /// older release saved `bigpicture_start: false`.
    #[serde(default)]
    pub bigpicture_start_explicit: bool,
    /// Locally saved startup movie selection, bound to the account that chose it.
    pub bp_startup_movie_owner: u64,
    pub bp_startup_movie_id: u64,
    pub bp_startup_movie_shuffle: bool,
    pub bp_startup_movie_resume: bool,
    /// Big Picture interface scale relative to its screen size.
    pub bigpicture_scale: f32,
    pub bigpicture_library: u8,
    /// Local Home choice; owned Play Next titles are not store recommendations.
    #[serde(default = "yes")]
    pub bp_home_store_recommendations: bool,
    /// Local visual controls; older saves keep their existing hero and compatibility badges.
    #[serde(default = "yes")]
    pub bp_home_large_art: bool,
    #[serde(default = "yes")]
    pub bp_library_deck_badges: bool,
    #[serde(default)]
    pub bp_home_updates_only: bool,
    #[serde(default)]
    pub bp_library_copy_counts: bool,
    /// Local sort-only names, never display names or Steam userdata. No
    /// account can inherit another account's overrides.
    #[serde(default, deserialize_with = "deserialize_bp_library_sort_names")]
    bp_library_sort_names_by_owner: std::collections::BTreeMap<model::SteamId, std::collections::BTreeMap<model::AppId, String>>,
    // Runtime-only cache invalidation. Empty buckets may be removed but
    // their revision remains for this instance, including on the last clear.
    #[serde(skip)]
    bp_library_sort_revisions: std::collections::BTreeMap<model::SteamId, u64>,
    #[serde(skip)]
    bp_library_sort_demo: bool,
    #[serde(default)]
    bp_library_sort_readback_by_owner: std::collections::BTreeMap<model::SteamId, LibrarySortReadback>,
    /// Native Library display sort overrides by verified owner and stable view
    /// identity. Legacy owner-wide Steam mode is still the read-only default.
    #[serde(default)]
    bp_library_view_sorts: std::collections::BTreeMap<model::SteamId, std::collections::BTreeMap<String,u8>>,
    #[serde(skip)]
    bp_library_sort_pending: std::collections::BTreeMap<model::SteamId, LibrarySortSnapshot>,
    #[serde(skip)]
    bp_library_sort_intent_generation: u64,
    #[serde(skip)]
    bp_library_sort_ui_receipt: Option<LibrarySortUiReceipt>,
    /// Open an account- and session-scoped screenshot manager at game exit.
    #[serde(default)]
    pub bp_manage_screenshots_after_game: bool,
    /// Include only the current explicitly authorized game's eligible UI.
    /// The owner must also match the currently verified account; legacy
    /// absent/zero owner is never consent.
    #[serde(default)]
    pub bp_screenshot_include_ui: bool,
    #[serde(default)]
    pub bp_screenshot_include_ui_owner: u64,
    /// Owner-local launcher menu shortcuts; never inherit another account's edit.
    #[serde(default)]
    bp_menu_chords: std::collections::BTreeMap<u64, crate::bigpicture::input::menu_chords::MenuChords>,
    #[serde(skip)]
    menu_chord_pending: Option<MenuChordEdit>,
    #[serde(skip)]
    menu_chord_failed: std::collections::BTreeMap<u64, ScreenshotUiScope>,
    #[serde(skip)]
    screenshot_ui_pending: Option<ScreenshotUiEdit>,
    #[serde(skip)]
    screenshot_ui_failed: Option<ScreenshotUiEdit>,
    /// Local managed-game network sharing preference, never an IP address.
    #[serde(default, deserialize_with = "deserialize_network_share_modes")]
    bp_steam_networking_share_ip: std::collections::BTreeMap<u64, u8>,
    #[serde(skip)]
    network_share_pending: Option<NetworkShareEdit>,
    #[serde(skip)]
    network_share_failed: Option<NetworkShareEdit>,
    #[serde(skip)]
    network_share_guards: std::collections::BTreeMap<u64, u8>,
    #[serde(skip)]
    network_share_publication: Option<NetworkSharePublication>,
    /// Only the owner of a successful publication may be narrowed on revoke.
    /// Keep this independent of the display/retry receipt and never persist it.
    #[serde(skip)]
    network_share_revoke_owner: Option<u64>,
    pub bigpicture_swap_ab: bool,
    pub bigpicture_instant_menus: bool,
    pub(crate) display_resolution: DisplayResolutionPrefs,
    pub bigpicture_repeat: u8,
    pub bigpicture_stick: u8,
    /// Which button glyphs Big Picture shows in its hint bar (Auto / Controller / Keyboard).
    #[serde(default)]
    pub bigpicture_hints: crate::bigpicture::ButtonHintMode,
    /// Subtle haptic ticks on Steam Deck touchpads when crossing OSK keys (click feedback is always on).
    #[serde(default = "yes")]
    pub osk_touchpad_haptics: bool,
    /// Subtle UI navigation sound effects in Big Picture (focus move, confirm, back, tab switch).
    #[serde(default = "yes")]
    pub ui_nav_sounds: bool,
    /// User-reordered Decky plugin display order in Aurora (persisted in Aurora's config without overwriting Decky Loader's `settings.json`).
    #[serde(default)]
    pub decky_plugin_order: Vec<String>,
}

/// Current authenticated owner and login/connection generation. A saved
/// preference is not capture authorization; ROUTE independently checks all
/// current-game/overlay/privacy gates on every requested shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScreenshotUiScope {
    owner: u64,
    epoch: u64,
    connection: Option<u64>,
}
impl ScreenshotUiScope {
    #[cfg(test)]
    pub(crate) fn synthetic(owner: u64, epoch: u64, connection: Option<u64>) -> Self {
        Self { owner, epoch, connection }
    }
    pub(crate) fn current(state: &client::State) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(state)?;
        (owner != 0 && state.launch_epoch != 0).then_some(Self {
            owner, epoch: state.launch_epoch, connection: state.connection_attempt,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct MenuChordEdit {
    scope: ScreenshotUiScope,
    before: crate::bigpicture::input::menu_chords::MenuChords,
    desired: crate::bigpicture::input::menu_chords::MenuChords,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuChordView {
    pub(crate) pair: crate::bigpicture::input::menu_chords::MenuChords,
    pub(crate) pending: bool,
    pub(crate) failed: bool,
}
impl Prefs {
    pub(crate) fn menu_chord_view(&self, scope: Option<ScreenshotUiScope>) -> MenuChordView {
        let pair = scope.and_then(|s| self.bp_menu_chords.get(&s.owner))
            .filter(|p| p.valid()).cloned().unwrap_or_default();
        MenuChordView {
            pair,
            pending: scope.is_some_and(|s| self.menu_chord_pending.as_ref().is_some_and(|e| e.scope == s)),
            failed: scope.is_some_and(|s| self.menu_chord_failed.get(&s.owner) == Some(&s)),
        }
    }

    pub(crate) fn request_menu_chords(&mut self, scope: ScreenshotUiScope, shown: MenuChordView,
        desired: crate::bigpicture::input::menu_chords::MenuChords) -> bool {
        if scope.owner == 0 || scope.epoch == 0 || shown != self.menu_chord_view(Some(scope))
            || self.menu_chord_pending.is_some() || !desired.valid()
        { return false; }
        // Only a verified write clears the last failure. Merely reviewing or
        // retrying a binding does not establish a durable replacement.
        if desired == shown.pair { return true; }
        self.menu_chord_pending = Some(MenuChordEdit { scope, before: shown.pair, desired });
        true
    }

    fn save_menu_chords_transaction(&mut self, current: Option<ScreenshotUiScope>,
        mut write_read: impl FnMut(&mut Self, u64, bool) -> Option<crate::bigpicture::input::menu_chords::MenuChords>)
    {
        let Some(edit) = self.menu_chord_pending.take() else { return; };
        if current != Some(edit.scope) || self.menu_chord_view(current).pair != edit.before || !edit.desired.valid() {
            self.menu_chord_failed.insert(edit.scope.owner, edit.scope);
            return;
        }
        let owner = edit.scope.owner;
        let old = self.bp_menu_chords.insert(owner, edit.desired.clone());
        if write_read(self, owner, true) == Some(edit.desired) {
            self.menu_chord_failed.remove(&owner);
        } else {
            if let Some(old) = old { self.bp_menu_chords.insert(owner, old); }
            else { self.bp_menu_chords.remove(&owner); }
            self.menu_chord_failed.insert(edit.scope.owner, edit.scope);
            // Keep the actual previously effective pair; never claim that a
            // failed readback or rollback established durable storage.
            let _ = write_read(self, owner, false);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScreenshotUiEdit { scope: ScreenshotUiScope, desired: bool }
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScreenshotUiView {
    pub(crate) enabled: bool,
    pub(crate) pending: Option<bool>,
    pub(crate) failed: bool,
    pub(crate) retry: Option<bool>,
}
impl Prefs {
    pub(crate) fn screenshot_ui_view(&self, scope: Option<ScreenshotUiScope>) -> ScreenshotUiView {
        let Some(scope) = scope else { return ScreenshotUiView::default(); };
        ScreenshotUiView {
            enabled: self.bp_screenshot_include_ui && self.bp_screenshot_include_ui_owner == scope.owner
                && scope.owner != 0,
            pending: self.screenshot_ui_pending.filter(|p| p.scope == scope).map(|p| p.desired),
            failed: self.screenshot_ui_failed.is_some_and(|p| p.scope == scope),
            retry: self.screenshot_ui_failed.filter(|p| p.scope == scope).map(|p| p.desired),
        }
    }

    /// Called only after the actual root row's focused/visible input lease
    /// checks. A pending enable can be explicitly cancelled; disabling
    /// revokes live permission immediately even if saving later fails.
    pub(crate) fn request_screenshot_ui(&mut self, scope: ScreenshotUiScope,
        shown: ScreenshotUiView) -> bool {
        if scope.owner == 0 || scope.epoch == 0 || self.screenshot_ui_view(Some(scope)) != shown
            || shown.pending == Some(false)
        { return false; }
        let desired = if shown.pending == Some(true) { false }
            else { shown.retry.unwrap_or(!shown.enabled) };
        self.bp_screenshot_include_ui = false;
        self.bp_screenshot_include_ui_owner = 0;
        self.screenshot_ui_failed = None;
        self.screenshot_ui_pending = Some(ScreenshotUiEdit { scope, desired });
        true
    }

    /// The normal eframe saving path supplies the same storage object and
    /// exact serialize/get_value readback. It has no durable-flush receipt:
    /// do not treat this as proof of physical disk persistence. True is only
    /// exposed after exact current-scope owner + value readback. During this
    /// synchronous self-borrow the tentative candidate cannot reach ROUTE.
    fn save_screenshot_ui_transaction(
        &mut self, current: Option<ScreenshotUiScope>,
        mut write_read: impl FnMut(&mut Self, bool) -> Option<(bool, u64)>,
    ) {
        let request = self.screenshot_ui_pending.take();
        let valid = request.filter(|p| Some(p.scope) == current);
        if let Some(request) = request {
            // Stale edits cannot save an enable under a new login.
            self.bp_screenshot_include_ui = false;
            self.bp_screenshot_include_ui_owner = 0;
            self.screenshot_ui_failed = valid.is_none().then_some(request);
        }
        if let Some(edit) = valid {
            self.bp_screenshot_include_ui = edit.desired;
            self.bp_screenshot_include_ui_owner = if edit.desired { edit.scope.owner } else { 0 };
        }
        let expected = (self.bp_screenshot_include_ui, self.bp_screenshot_include_ui_owner);
        // A rejected OFF remains off. A later ordinary save can confirm this
        // safe value, but never retries a failed enable by itself.
        let verifying_safe_off = valid.is_none() && expected == (false, 0)
            && self.screenshot_ui_failed.is_some_and(|edit|
                !edit.desired && Some(edit.scope) == current);
        let observed = write_read(self, valid.is_some() || verifying_safe_off);
        if let Some(edit) = valid {
            if observed == Some(expected) {
                self.screenshot_ui_failed = None;
            } else {
                self.bp_screenshot_include_ui = false;
                self.bp_screenshot_include_ui_owner = 0;
                self.screenshot_ui_failed = Some(edit);
                // One ordinary safe rollback snapshot; not a success claim.
                let _ = write_read(self, true);
            }
        } else if verifying_safe_off && observed == Some((false, 0)) {
            self.screenshot_ui_failed = None;
        }
    }
}


impl Prefs {
    /// The effective saved intention and the real transaction feedback. Never
    /// expose a tentative enable as a successful preference or start motion.
    pub(crate) fn friend_avatar_motion(&self) -> (bool, bool, bool) {
        (self.friends_animated_avatars, self.friends_avatar_motion_pending.is_some(),
            self.friends_avatar_motion_failed)
    }

    pub(crate) fn queue_friend_avatar_motion(&mut self, before: bool) -> bool {
        if self.friends_avatar_motion_pending.is_some() || self.friends_animated_avatars != before {
            return false;
        }
        self.friends_avatar_motion_failed = false;
        self.friends_avatar_motion_pending = Some(!before);
        true
    }

    fn save_friend_avatar_motion_transaction(
        &mut self, mut write_read: impl FnMut(&mut Self) -> Option<bool>,
    ) {
        let Some(desired) = self.friends_avatar_motion_pending.take() else { return; };
        let before = self.friends_animated_avatars;
        self.friends_animated_avatars = desired;
        if write_read(self) == Some(desired) {
            self.friends_avatar_motion_failed = false;
        } else {
            self.friends_animated_avatars = before;
            self.friends_avatar_motion_failed = true;
            // One rollback to the previous value, not a durable persistence
            // claim when the storage readback itself is unavailable.
            let _ = write_read(self);
        }
    }
}

#[cfg(test)]
#[test]
fn w52_friend_avatar_motion_save_readback_keeps_previous_on_failure() {
    let mut prefs: Prefs = serde_json::from_str("{}").expect("legacy missing field");
    assert_eq!(prefs.friend_avatar_motion(), (false, false, false));
    assert!(prefs.queue_friend_avatar_motion(false));
    assert_eq!(prefs.friend_avatar_motion(), (false, true, false));
    assert!(!prefs.queue_friend_avatar_motion(false));
    let mut writes = Vec::new();
    prefs.save_friend_avatar_motion_transaction(|p| {
        writes.push(p.friends_animated_avatars);
        None
    });
    assert_eq!(writes, [true, false]);
    assert_eq!(prefs.friend_avatar_motion(), (false, false, true));
    assert!(prefs.queue_friend_avatar_motion(false));
    prefs.save_friend_avatar_motion_transaction(|p| Some(p.friends_animated_avatars));
    assert_eq!(prefs.friend_avatar_motion(), (true, false, false));
    assert!(!prefs.queue_friend_avatar_motion(false));
    assert!(prefs.queue_friend_avatar_motion(true));
    prefs.save_friend_avatar_motion_transaction(|_| Some(true));
    assert_eq!(prefs.friend_avatar_motion(), (true, false, true));
}

#[cfg(test)]
#[test]
fn w52_friend_avatar_motion_exact_eframe_storage_readback() {
    #[derive(Default)]
    struct MotionStorage(Option<String>, bool);
    impl eframe::Storage for MotionStorage {
        fn get_string(&self, _: &str) -> Option<String> { self.0.clone() }
        fn set_string(&mut self, _: &str, value: String) { if !self.1 { self.0=Some(value); } }
        fn remove_string(&mut self, _: &str) { self.0=None; }
        fn flush(&mut self) {}
    }
    let mut storage=MotionStorage::default();
    let mut prefs=Prefs::default();
    assert!(prefs.queue_friend_avatar_motion(false));
    let mut write=|p:&mut Prefs| {
        eframe::set_value(&mut storage,"prefs",p);
        eframe::get_value::<Prefs>(&storage,"prefs").map(|observed| observed.friends_animated_avatars)
    };
    prefs.save_friend_avatar_motion_transaction(&mut write);
    assert_eq!(prefs.friend_avatar_motion(),(true,false,false));
    drop(write);
    assert_eq!(eframe::get_value::<Prefs>(&storage,"prefs").unwrap().friend_avatar_motion(),(true,false,false));
    storage.1=true;
    assert!(prefs.queue_friend_avatar_motion(true));
    prefs.save_friend_avatar_motion_transaction(|p| {
        eframe::set_value(&mut storage,"prefs",p);
        eframe::get_value::<Prefs>(&storage,"prefs").map(|observed| observed.friends_animated_avatars)
    });
    assert_eq!(prefs.friend_avatar_motion(),(true,false,true));
    assert!(eframe::get_value::<Prefs>(&storage,"prefs").unwrap().friend_avatar_motion().0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NetworkShareEdit {
    scope: ScreenshotUiScope,
    before_saved: Option<u8>,
    desired: u8,
    tighten: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NetworkSharePublication {
    scope: Option<ScreenshotUiScope>,
    mode: u8,
    confirmed: bool,
    attempted_at: std::time::Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NetworkShareView {
    pub(crate) mode: u8,
    pub(crate) pending: Option<u8>,
    pub(crate) failed: Option<u8>,
    pub(crate) published: bool,
}

pub(crate) fn network_share_valid(mode: u8) -> bool { mode <= 3 }

/// Default inherits the existing policy; its relation to Friends is not
/// necessarily known. Only provably narrower choices skip extra confirmation.
pub(crate) fn network_share_requires_confirmation(before: u8, desired: u8) -> bool {
    before != desired && desired != 1 && !(before == 3 && matches!(desired, 0 | 2))
}

fn deserialize_network_share_modes<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<u64, u8>, D::Error> {
    use serde::Deserialize;
    let raw = std::collections::BTreeMap::<u64, serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.into_iter().filter_map(|(owner, value)| {
        let mode = value.as_u64().and_then(|n| u8::try_from(n).ok())?;
        (owner != 0 && network_share_valid(mode)).then_some((owner, mode))
    }).collect())
}

impl Prefs {
    fn network_share_mode(&self, owner: u64) -> u8 {
        self.network_share_guards.get(&owner)
            .or_else(|| self.bp_steam_networking_share_ip.get(&owner))
            .copied().filter(|mode| network_share_valid(*mode)).unwrap_or(0)
    }

    pub(crate) fn network_share_view(&self, scope: Option<ScreenshotUiScope>) -> NetworkShareView {
        let Some(scope) = scope else { return NetworkShareView::default() };
        let mode = self.network_share_mode(scope.owner);
        NetworkShareView {
            mode,
            pending: self.network_share_pending.filter(|edit| edit.scope == scope).map(|edit| edit.desired),
            failed: self.network_share_failed.filter(|edit| edit.scope == scope).map(|edit| edit.desired)
                .or_else(|| (!self.network_share_pending.is_some_and(|edit| edit.scope == scope))
                    .then(|| self.network_share_guards.get(&scope.owner).copied()).flatten()),
            published: self.network_share_publication.is_some_and(|p|
                p.scope == Some(scope) && p.mode == mode && p.confirmed),
        }
    }

    fn request_network_share(&mut self, scope: ScreenshotUiScope, shown: NetworkShareView,
        desired: u8, confirmed_relaxation: bool) -> bool {
        if scope.owner == 0 || scope.epoch == 0 || !network_share_valid(desired)
            || self.network_share_view(Some(scope)) != shown
            || (network_share_requires_confirmation(shown.mode, desired) && !confirmed_relaxation)
        { return false; }
        if let Some(pending) = self.network_share_pending {
            if pending.scope != scope { return false; }
            if desired == shown.mode && pending.desired != shown.mode {
                // Explicit cancellation of a not-yet-authorized relaxation.
                self.network_share_pending = None;
                return true;
            }
            // Narrowing may supersede any older pending edit; a broader
            // choice cannot jump ahead of a pending write.
            if desired == shown.mode || network_share_requires_confirmation(shown.mode, desired) {
                return false;
            }
        }
        // A cached mode is not a confirmed live baseline. Only Never may
        // recover an unpublished view; the cancellation above cannot apply
        // a new policy and intentionally remains available.
        if !shown.published && desired != 1 { return false; }
        if desired == shown.mode && shown.failed.is_none() && shown.published { return false; }
        let changed_tighten = desired != shown.mode && !network_share_requires_confirmation(shown.mode, desired);
        let retry_tighten = self.network_share_guards.get(&scope.owner) == Some(&desired);
        let tighten = changed_tighten || retry_tighten;
        if tighten {
            // A narrowing takes effect before any persistence attempt and
            // cannot revive a more permissive previous live value on failure.
            self.network_share_guards.insert(scope.owner, desired);
        }
        if desired == shown.mode && !shown.published {
            self.network_share_publication = None; // explicit retry only
        }
        self.network_share_failed = None;
        self.network_share_pending = Some(NetworkShareEdit {
            scope, before_saved: self.bp_steam_networking_share_ip.get(&scope.owner).copied(),
            desired, tighten,
        });
        true
    }

    fn reconcile_network_share(&mut self, current: Option<ScreenshotUiScope>,
        mut publish: impl FnMut(u64, Option<u64>, u8) -> bool)
    {
        if self.network_share_pending.is_some_and(|edit| Some(edit.scope) != current) {
            self.network_share_failed = self.network_share_pending.take();
        }
        let mode = current.map_or(0, |scope| self.network_share_mode(scope.owner));
        let now = std::time::Instant::now();
        if self.network_share_publication.is_some_and(|p| p.scope == current && p.mode == mode
            && (current.is_some() || p.confirmed
                || now.saturating_duration_since(p.attempted_at) < std::time::Duration::from_secs(2)))
        {
            return; // no per-frame republish; failed logout clear retries slowly
        }
        // The UI projection may lag the authenticated actor's rebind. Match
        // the actor epoch before committing any intent into the in-memory
        // launch policy. Only an owner-scoped Never may revoke without it.
        let confirmed = if let Some(scope) = current {
            if publish(scope.owner, Some(scope.epoch), mode) {
                // A successful current-owner publication supersedes an older
                // owner: the backend can have only one authenticated binding.
                self.network_share_revoke_owner = Some(scope.owner);
                true
            } else {
                // Only narrow an owner whose publication was actually
                // confirmed; never clear another owner's actor binding.
                let _ = self.revoke_network_share_publication(&mut publish);
                false
            }
        } else {
            self.revoke_network_share_publication(&mut publish)
        };
        self.network_share_publication = Some(NetworkSharePublication { scope: current, mode, confirmed, attempted_at: now });
    }

    fn revoke_network_share_publication(&mut self, publish: &mut impl FnMut(u64, Option<u64>, u8) -> bool) -> bool {
        let Some(owner) = self.network_share_revoke_owner else { return true };
        // Never is a restriction, even if a same-owner login has just rebound.
        // A different current owner refuses this request. The actor, not the
        // UI, owns actual retirement and rebind; a failed revoke stays pending.
        if publish(owner, None, 1) {
            self.network_share_revoke_owner = None;
            true
        } else {
            false
        }
    }

    fn save_network_share_transaction(&mut self, current: Option<ScreenshotUiScope>,
        mut write_read: impl FnMut(&mut Self, u64, bool) -> Option<u8>)
    {
        let Some(edit) = self.network_share_pending.take() else { return };
        let owner = edit.scope.owner;
        if current != Some(edit.scope) || !network_share_valid(edit.desired)
            || self.bp_steam_networking_share_ip.get(&owner).copied() != edit.before_saved
        {
            self.network_share_failed = Some(edit);
            return;
        }
        // The tentative relaxation is only in the synchronous serialize/get
        // callback; no call to the publication ABI occurs inside it.
        self.bp_steam_networking_share_ip.insert(owner, edit.desired);
        if write_read(self, owner, true) == Some(edit.desired) {
            self.network_share_guards.remove(&owner);
            self.network_share_failed = None;
            return;
        }
        if edit.tighten {
            self.network_share_guards.insert(owner, edit.desired);
            // Keep the narrower value even if readback fails. One safe
            // repeat writes the same explicit narrower choice, not the old
            // broader one. Never mark success without exact readback.
            if write_read(self, owner, true) == Some(edit.desired) {
                self.network_share_guards.remove(&owner);
                self.network_share_failed = None;
                return;
            }
        } else {
            if let Some(old) = edit.before_saved { self.bp_steam_networking_share_ip.insert(owner, old); }
            else { self.bp_steam_networking_share_ip.remove(&owner); }
            // A failed relaxation never publishes the speculative value.
            let _ = write_read(self, owner, false);
        }
        self.network_share_failed = Some(edit);
    }
}

fn publish_network_share_policy(owner: u64, epoch: Option<u64>, mode: u8) -> bool {
    #[cfg(not(test))]
    { client::publish_steam_networking_share_ip(owner, epoch, mode) }
    #[cfg(test)]
    { let _ = (owner, epoch, mode); false }
}


#[cfg(test)]
mod network_share_tests {
    use super::*;

    fn scope(owner: u64, epoch: u64) -> ScreenshotUiScope {
        ScreenshotUiScope::synthetic(owner, epoch, Some(13))
    }

    #[derive(Default)]
    struct MemoryStorage(std::collections::BTreeMap<String,String>);
    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> { self.0.get(key).cloned() }
        fn set_string(&mut self, key: &str, value: String) { self.0.insert(key.into(), value); }
        fn remove_string(&mut self, key: &str) { self.0.remove(key); }
        fn flush(&mut self) {}
    }

    #[test]
    fn w50_network_share_real_eframe_memory_serialization_and_readback() {
        let mut prefs = Prefs::default();
        let mut storage = MemoryStorage::default();
        let a = scope(7, 1);
        prefs.reconcile_network_share(Some(a), |_,_,_| true);
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 2, true));
        prefs.save_network_share_transaction(Some(a), |p,owner,verify| {
            eframe::set_value(&mut storage, "prefs", p);
            if verify {
                eframe::get_value::<Prefs>(&storage, "prefs")
                    .and_then(|observed| observed.bp_steam_networking_share_ip.get(&owner).copied())
            } else { None }
        });
        assert_eq!(prefs.network_share_view(Some(a)).mode, 2);
        let observed: Prefs = eframe::get_value(&storage, "prefs").unwrap();
        assert_eq!(observed.network_share_view(Some(a)).mode, 2);
        assert_eq!(observed.network_share_view(Some(scope(8, 1))).mode, 0);
        assert!(observed.network_share_pending.is_none());
        assert!(observed.network_share_revoke_owner.is_none());
        assert!(observed.network_share_publication.is_none());
    }

    #[test]
    fn w50_network_share_owner_bounds_and_conservative_confirmation_order() {
        let prefs: Prefs = serde_json::from_str(r#"{"bp_steam_networking_share_ip":{"0":3,"7":2,"8":9,"9":"invalid"}}"#).unwrap();
        assert_eq!(prefs.network_share_view(Some(scope(7,1))).mode, 2);
        assert_eq!(prefs.network_share_view(Some(scope(8,1))).mode, 0);
        assert_eq!(prefs.network_share_view(Some(scope(9,1))).mode, 0);
        assert_eq!(prefs.network_share_view(None).mode, 0);
        assert!(!prefs.bp_steam_networking_share_ip.contains_key(&0));
        for from in 0..=3 {
            assert!(!network_share_requires_confirmation(from, 1));
            assert!(!network_share_requires_confirmation(from, from));
        }
        for (before, after) in [(0,2),(2,0),(0,3),(1,0),(1,2),(1,3),(2,3)] {
            assert!(network_share_requires_confirmation(before, after));
        }
        assert!(!network_share_requires_confirmation(3,2));
        assert!(!network_share_requires_confirmation(3,0));
        assert!(!network_share_valid(4));
    }

    #[test]
    fn w50_network_share_only_verified_relaxation_publishes_narrowing_is_immediate() {
        let mut prefs = Prefs::default();
        let a = scope(7, 1);
        let b = scope(8, 1);
        let mut calls = Vec::new();
        prefs.reconcile_network_share(Some(a), |owner, _, mode| { calls.push((owner, mode)); true });
        assert_eq!(calls, vec![(7,0)]);
        prefs.reconcile_network_share(Some(a), |_,_,_| panic!("identical frame"));
        let shown = prefs.network_share_view(Some(a));
        assert!(!prefs.request_network_share(a, shown, 4, true));
        assert!(!prefs.request_network_share(a, shown, 3, false));
        assert!(prefs.request_network_share(a, shown, 3, true));
        assert_eq!(prefs.network_share_view(Some(a)).mode, 0);
        prefs.reconcile_network_share(Some(a), |_,_,_| panic!("unverified broader request"));
        prefs.save_network_share_transaction(Some(a), |_,_,_| Some(0));
        assert_eq!(prefs.network_share_view(Some(a)).mode, 0);
        assert_eq!(prefs.network_share_view(Some(a)).failed, Some(3));
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 3, true));
        prefs.save_network_share_transaction(Some(a), |p,owner,verify| {
            assert!(verify);
            p.bp_steam_networking_share_ip.get(&owner).copied()
        });
        assert_eq!(prefs.network_share_view(Some(a)).mode, 3);
        assert!(!prefs.network_share_view(Some(a)).published);
        prefs.reconcile_network_share(Some(a), |owner, _, mode| { calls.push((owner,mode)); true });
        assert_eq!(calls.last(), Some(&(7,3)));
        assert!(prefs.network_share_view(Some(a)).published);
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 1, false));
        assert_eq!(prefs.network_share_view(Some(a)).mode, 1);
        prefs.reconcile_network_share(Some(a), |owner,_,mode| { calls.push((owner,mode)); true });
        assert_eq!(calls.last(), Some(&(7,1)));
        prefs.save_network_share_transaction(Some(a), |_,_,_| None);
        assert_eq!(prefs.network_share_view(Some(a)).mode, 1);
        assert_eq!(prefs.network_share_view(Some(a)).failed, Some(1));
        let before_switch = calls.len();
        prefs.reconcile_network_share(Some(b), |owner,_,mode| { calls.push((owner,mode)); true });
        assert_eq!(&calls[before_switch..], &[(8,0)]);
        let reacquired = scope(7,2);
        let before_reacquire = calls.len();
        prefs.reconcile_network_share(Some(reacquired), |owner,_,mode| { calls.push((owner,mode)); true });
        assert_eq!(&calls[before_reacquire..], &[(7,1)]);
        assert_eq!(prefs.network_share_view(Some(reacquired)).failed, Some(1));
    }

    #[test]
    fn w50_network_share_cancel_supersede_and_old_generation_never_saves() {
        let mut prefs = Prefs::default();
        let a = scope(17, 9);
        prefs.reconcile_network_share(Some(a), |_,_,_| true);
        let shown = prefs.network_share_view(Some(a));
        assert!(prefs.request_network_share(a, shown, 3, true));
        let pending = prefs.network_share_view(Some(a));
        assert_eq!(pending.pending, Some(3));
        assert!(prefs.request_network_share(a, pending, 0, false)); // cancel broader
        assert!(prefs.network_share_view(Some(a)).pending.is_none());
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 3, true));
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 1, false));
        assert_eq!(prefs.network_share_view(Some(a)).mode, 1);
        let later = scope(17, 10);
        prefs.reconcile_network_share(Some(later), |_,_,_| true);
        prefs.save_network_share_transaction(Some(later), |_,_,_| panic!("stale edit"));
        assert_eq!(prefs.network_share_view(Some(later)).mode, 1);
        assert_eq!(prefs.network_share_view(Some(later)).failed, Some(1));
        assert!(!prefs.bp_steam_networking_share_ip.contains_key(&17));
    }

    #[test]
    fn w50_network_share_failed_publication_clears_and_does_not_spin() {
        let mut prefs = Prefs::default();
        let a = scope(17, 1);
        let mut calls = Vec::new();
        prefs.reconcile_network_share(Some(a), |owner,_,mode| { calls.push((owner,mode)); false });
        // No positive receipt exists: do not retire an unrelated actor.
        assert_eq!(calls, vec![(17,0)]);
        assert!(!prefs.network_share_view(Some(a)).published);
        prefs.reconcile_network_share(Some(a), |_,_,_| panic!("no per-frame retry"));
        let shown = prefs.network_share_view(Some(a));
        assert!(!prefs.request_network_share(a, shown, 0, false));
        assert!(!prefs.request_network_share(a, shown, 3, true));
        assert!(prefs.request_network_share(a, shown, 1, false));
        prefs.reconcile_network_share(Some(a), |owner,epoch,mode| {
            assert_eq!((owner,epoch,mode), (17,Some(1),1));
            true
        });
        assert!(prefs.network_share_view(Some(a)).published);
        prefs.reconcile_network_share(None, |owner,_,mode| { calls.push((owner,mode)); true });
        assert_eq!(calls.last(), Some(&(17,1)));
    }

    #[test]
    fn w50_network_share_publication_respects_actor_binding_and_scoped_revocation() {
        // Model the authenticated actor independently of its lagging UI
        // projection. The production client gate is also tested directly.
        #[derive(Default)]
        struct Actor {
            login: Option<(u64, u64)>,
            mode: u8,
            refuse_broader: bool,
            calls: Vec<(u64, Option<u64>, u8)>,
        }
        impl Actor {
            fn bind(&mut self, owner: u64, generation: u64) {
                self.login = Some((owner, generation));
                self.mode = 0;
            }
            fn publish(&mut self, owner: u64, epoch: Option<u64>, mode: u8) -> bool {
                self.calls.push((owner, epoch, mode));
                if mode > 3 || self.login.is_none_or(|key| key.0 != owner || match epoch {
                    Some(epoch) => key.1 != epoch,
                    None => mode != 1,
                }) || (self.refuse_broader && mode != 1) { return false; }
                self.mode = mode;
                true
            }
        }
        let a = scope(7, 1);
        let b = scope(8, 1);
        let a2 = scope(7, 2);
        let mut actor = Actor::default();
        actor.bind(7, 1);
        let mut prefs = Prefs::default();
        prefs.bp_steam_networking_share_ip.insert(7, 2);
        prefs.reconcile_network_share(Some(a), |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls, vec![(7,Some(1),2)]);
        assert_eq!(actor.login, Some((7,1)));
        assert!(prefs.network_share_view(Some(a)).published);
        assert_eq!(actor.mode, 2);

        // Explicitly confirmed relaxation must not publish until readback.
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 3, true));
        prefs.reconcile_network_share(Some(a), |_,_,_| panic!("unverified broader request"));
        prefs.save_network_share_transaction(Some(a), |_,_,_| Some(2));
        assert_eq!(actor.mode, 2);
        assert_eq!(prefs.network_share_view(Some(a)).failed, Some(3));
        assert!(prefs.request_network_share(a, prefs.network_share_view(Some(a)), 3, true));
        prefs.save_network_share_transaction(Some(a), |p,o,_| p.bp_steam_networking_share_ip.get(&o).copied());
        actor.refuse_broader = true;
        prefs.reconcile_network_share(Some(a), |o,e,m| actor.publish(o,e,m));
        assert_eq!(&actor.calls[actor.calls.len()-2..], &[(7,Some(1),3),(7,None,1)]);
        assert_eq!(actor.mode, 1);
        assert_eq!(actor.login, Some((7,1)));
        assert!(!prefs.network_share_view(Some(a)).published);
        actor.refuse_broader = false;

        // A same-owner rebind can precede the new scope reaching the UI.
        // A delayed publication of the old readback must not relax it.
        actor.bind(7, 2);
        prefs.network_share_publication = None;
        prefs.reconcile_network_share(Some(a), |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls.last(), Some(&(7,Some(1),3)));
        assert_eq!(actor.mode, 0);
        assert!(!prefs.network_share_view(Some(a)).published);

        // Restore only from the confirmed new scope's own saved preference.
        actor.bind(8, 1);
        prefs.reconcile_network_share(Some(b), |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls.last(), Some(&(8,Some(1),0)));
        assert_eq!(actor.login, Some((8,1)));
        assert_eq!(actor.mode, 0);
        assert!(prefs.network_share_view(Some(b)).published);

        // A late loss of the old UI scope cannot destroy the new actor's
        // binding. Only its previously confirmed owner is narrowed, rejected
        // here because the actor independently moved to the new owner/epoch.
        actor.bind(7, 2);
        prefs.reconcile_network_share(None, |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls.last(), Some(&(8,None,1)));
        assert_eq!(actor.login, Some((7,2)));
        assert_eq!(actor.mode, 0);
        prefs.reconcile_network_share(Some(a2), |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls.last(), Some(&(7,Some(2),3)));
        assert_eq!(actor.mode, 3);
        assert!(prefs.network_share_view(Some(a2)).published);

        // Final clear and explicit retry may discard display receipt, not the
        // last confirmed revoke owner. Never survives same-owner rebind safely.
        actor.bind(7, 3);
        prefs.network_share_publication = None;
        prefs.reconcile_network_share(None, |o,e,m| actor.publish(o,e,m));
        assert_eq!(actor.calls.last(), Some(&(7,None,1)));
        assert_eq!(actor.login, Some((7,3)));
        assert_eq!(actor.mode, 1);
        assert!(prefs.network_share_revoke_owner.is_none());
        assert!(actor.calls.iter().all(|(owner,_,_)| *owner != 0));
    }
}

fn yes() -> bool {
    true
}

// The user-visible limit counts Unicode scalar values rather than bytes.
// Reject controls before trimming: a control-only input is not a clear.
fn normalized_bp_library_sort_as(value: &str) -> Option<&str> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let value = value.trim();
    (value.chars().count() <= 127).then_some(value)
}

fn deserialize_bp_library_sort_names<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<model::SteamId, std::collections::BTreeMap<model::AppId, String>>, D::Error> {
    let mut names = std::collections::BTreeMap::<model::SteamId, std::collections::BTreeMap<model::AppId, String>>::deserialize(deserializer)?;
    // Old files default to an empty map. Loaded overrides follow the same
    // boundaries as a new edit; an invalid item never becomes a sort key.
    names.retain(|owner, apps| {
        if *owner == 0 {
            return false;
        }
        apps.retain(|app, value| {
            if *app == 0 {
                return false;
            }
            let Some(normal) = normalized_bp_library_sort_as(value) else { return false; };
            if normal.is_empty() {
                return false;
            }
            if normal != value.as_str() {
                *value = normal.to_owned();
            }
            true
        });
        !apps.is_empty()
    });
    Ok(names)
}

// A settings action can run after the frame's flag sync and just before
// autosave or exit. Serialize the latest values without consuming the
// cloud/download transitions the next update still needs to deliver.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl Prefs {
    fn with_save_snapshot<R>(
        &mut self,
        mut flags: crate::builtin::settings::AppFlags,
        mut precompile: bool,
        write: impl FnOnce(&Self) -> R,
    ) -> R {
        let swap = |prefs: &mut Self, snapshot: &mut crate::builtin::settings::AppFlags| {
            std::mem::swap(&mut prefs.close_to_tray, &mut snapshot.close_to_tray);
            std::mem::swap(&mut prefs.ask_account, &mut snapshot.ask_account);
            std::mem::swap(&mut prefs.auto_updates, &mut snapshot.auto_updates);
            std::mem::swap(&mut prefs.cloud, &mut snapshot.cloud);
            std::mem::swap(&mut prefs.scroll_speed, &mut snapshot.scroll_speed);
            std::mem::swap(&mut prefs.smooth_scroll, &mut snapshot.smooth_scroll);
            std::mem::swap(&mut prefs.cap_fps, &mut snapshot.cap_fps);
            std::mem::swap(&mut prefs.drm_host_ack, &mut snapshot.drm_host_ack);
            std::mem::swap(&mut prefs.overlay_enabled, &mut snapshot.overlay_enabled);
            std::mem::swap(&mut prefs.fps_counter, &mut snapshot.fps_counter);
            std::mem::swap(&mut prefs.fps_high_contrast, &mut snapshot.fps_high_contrast);
            std::mem::swap(&mut prefs.show_whats_new, &mut snapshot.show_whats_new);
            std::mem::swap(&mut prefs.do_not_disturb, &mut snapshot.do_not_disturb);
            std::mem::swap(&mut prefs.toast_messages, &mut snapshot.toast_messages);
            std::mem::swap(&mut prefs.toast_notifications, &mut snapshot.toast_notifications);
            std::mem::swap(&mut prefs.hide_chat_previews, &mut snapshot.hide_chat_previews);
        };
        swap(self, &mut flags);
        std::mem::swap(&mut self.precompile_shaders, &mut precompile);
        let result = write(self);
        std::mem::swap(&mut self.precompile_shaders, &mut precompile);
        swap(self, &mut flags);
        result
    }
}

impl Prefs {
    /// The caller supplies the current, authenticated library owner (not a
    /// cached dialog owner). A local alias changes sorting only.
    pub(crate) fn bp_library_sort_as(&self, owner: model::SteamId, app: model::AppId) -> Option<&str> {
        if app == 0 {
            return None;
        }
        self.bp_library_sort_names(owner)?.get(&app).map(String::as_str)
    }

    pub(crate) fn bp_library_sort_names(&self, owner: model::SteamId) -> Option<&std::collections::BTreeMap<model::AppId, String>> {
        if self.bp_library_sort_demo || owner == 0 {
            return None;
        }
        self.bp_library_sort_names_by_owner.get(&owner)
    }

    /// True means the validated local Prefs snapshot actually changed.
    /// The existing eframe save path persists that snapshot; this does not
    /// claim synchronous disk I/O and performs no Steam-side mutation.
    pub(crate) fn set_bp_library_sort_as(&mut self, owner: model::SteamId, app: model::AppId, value: &str) -> bool {
        if self.bp_library_sort_demo || owner == 0 || app == 0 {
            return false;
        }
        let Some(value) = normalized_bp_library_sort_as(value) else { return false; };
        let previous = self.bp_library_sort_as(owner, app);
        if previous == Some(value) || (previous.is_none() && value.is_empty()) {
            return false;
        }
        if value.is_empty() {
            if let Some(apps) = self.bp_library_sort_names_by_owner.get_mut(&owner) {
                apps.remove(&app);
                if apps.is_empty() {
                    self.bp_library_sort_names_by_owner.remove(&owner);
                }
            }
        } else {
            self.bp_library_sort_names_by_owner.entry(owner).or_default().insert(app, value.to_owned());
        }
        let revision = self.bp_library_sort_revisions.entry(owner).or_default();
        *revision = revision.wrapping_add(1);
        true
    }

    /// Only a verified caller may supply an owner. The existing Prefs save
    /// lifecycle persists this local preference, not Steam account settings.
    pub(crate) fn bp_library_sort_readback(&self, owner: model::SteamId) -> Option<LibrarySortReadback> {
        if self.bp_library_sort_demo || owner == 0 { return None; }
        self.bp_library_sort_readback_by_owner.get(&owner).copied()
    }

    pub(crate) fn set_bp_library_sort_readback(&mut self, owner: model::SteamId, next: LibrarySortReadback) -> bool {
        if self.bp_library_sort_demo || owner == 0 { return false; }
        if next.steam.is_some_and(|v|v>9) || next.nonsteam.is_some_and(|v|v>2)
            || next.collections.is_some_and(|v|v>3) { return false; }
        if self.bp_library_sort_readback(owner).unwrap_or_default() == next { return false; }
        self.remember_library_sort_before(owner);
        self.bp_library_sort_readback_by_owner.insert(owner,next);
        true
    }

    pub(crate) fn bp_library_view_sort(&self, owner: model::SteamId, view: &str) -> Option<u8> {
        if self.bp_library_sort_demo || owner == 0 || view.is_empty() { return None; }
        self.bp_library_view_sorts.get(&owner)?.get(view).copied().filter(|v| *v <= 9)
    }

    pub(crate) fn set_bp_library_view_sort(&mut self, owner: model::SteamId, view: String, mode: u8) -> bool {
        if self.bp_library_sort_demo || owner == 0 || view.is_empty() || mode > 9
            || self.bp_library_view_sort(owner,&view)==Some(mode) { return false; }
        self.remember_library_sort_before(owner);
        self.bp_library_view_sorts.entry(owner).or_default().insert(view,mode);
        true
    }

    fn library_sort_snapshot(&self, owner: model::SteamId) -> LibrarySortSnapshot {
        LibrarySortSnapshot {
            category: self.bp_library_sort_readback_by_owner.get(&owner).copied(),
            views: self.bp_library_view_sorts.get(&owner).cloned(),
        }
    }

    fn remember_library_sort_before(&mut self, owner: model::SteamId) {
        let before = self.library_sort_snapshot(owner);
        self.bp_library_sort_pending.entry(owner).or_insert(before);
    }

    fn restore_library_sort_snapshot(&mut self, owner: model::SteamId, before: LibrarySortSnapshot) {
        if let Some(category) = before.category {
            self.bp_library_sort_readback_by_owner.insert(owner, category);
        } else {
            self.bp_library_sort_readback_by_owner.remove(&owner);
        }
        if let Some(views) = before.views {
            self.bp_library_view_sorts.insert(owner, views);
        } else {
            self.bp_library_view_sorts.remove(&owner);
        }
    }

    pub(crate) fn admit_library_sort_intent(&mut self, scope: LibrarySortUiScope) {
        if !self.bp_library_sort_pending.contains_key(&scope.owner) {
            return;
        }
        self.bp_library_sort_intent_generation = self.bp_library_sort_intent_generation.wrapping_add(1);
        self.bp_library_sort_ui_receipt = Some(LibrarySortUiReceipt::Pending(LibrarySortIntent {
            scope,
            generation: self.bp_library_sort_intent_generation,
        }));
    }

    /// Observe every Library visit/view, even while a write is pending, so
    /// leaving and coming back cannot revive a failure from the earlier view.
    pub(crate) fn library_sort_save_feedback(
        &mut self,
        current: Option<&LibrarySortUiScope>,
        visible: bool,
    ) -> Option<LibrarySortSaveFailure> {
        let receipt = self.bp_library_sort_ui_receipt.as_ref()?;
        if current != Some(&receipt.intent().scope)
            || receipt.intent().generation != self.bp_library_sort_intent_generation
        {
            self.bp_library_sort_ui_receipt = None;
            return None;
        }
        if let LibrarySortUiReceipt::Failed(_, reason) = receipt {
            if visible {
                let reason = *reason;
                self.bp_library_sort_ui_receipt = None;
                return Some(reason);
            }
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn m34d_fixture_settle_sort_save(&mut self, owner: model::SteamId, readback_ok: bool) {
        let mut writes = 0;
        self.save_library_sort_transaction(Some(owner), |p, id| {
            writes += 1;
            (readback_ok || writes > 1).then(|| p.library_sort_snapshot(id))
        });
    }

    fn save_library_sort_transaction(
        &mut self,
        current: Option<model::SteamId>,
        mut write_read: impl FnMut(&mut Self, model::SteamId) -> Option<LibrarySortSnapshot>,
    ) {
        let mut pending = std::mem::take(&mut self.bp_library_sort_pending);
        let current = current.filter(|owner| *owner != 0 && !self.bp_library_sort_demo);
        let active = current.and_then(|owner| pending.remove(&owner).map(|before| (owner, before)));
        for (owner, before) in pending {
            self.restore_library_sort_snapshot(owner, before);
        }
        if self.bp_library_sort_ui_receipt.as_ref().is_some_and(|receipt| {
            Some(receipt.intent().scope.owner) != current
        }) {
            self.bp_library_sort_ui_receipt = None;
        }
        if let Some((owner, before)) = active {
            let intent = match self.bp_library_sort_ui_receipt.as_ref() {
                Some(LibrarySortUiReceipt::Pending(intent)) if intent.scope.owner == owner => Some(intent.clone()),
                _ => None,
            };
            let expected = self.library_sort_snapshot(owner);
            let observed = write_read(self, owner);
            let failure = if observed.as_ref() == Some(&expected) {
                None
            } else {
                self.restore_library_sort_snapshot(owner, before.clone());
                let rolled_back = write_read(self, owner).as_ref() == Some(&before);
                Some(if !rolled_back {
                    LibrarySortSaveFailure::RollbackUnavailable
                } else if observed.is_none() {
                    LibrarySortSaveFailure::ReadUnavailable
                } else {
                    LibrarySortSaveFailure::Rejected
                })
            };
            if let Some(intent) = intent.filter(|intent| {
                matches!(self.bp_library_sort_ui_receipt.as_ref(),
                    Some(LibrarySortUiReceipt::Pending(current)) if current == intent)
            }) {
                self.bp_library_sort_ui_receipt =
                    failure.map(|failure| LibrarySortUiReceipt::Failed(intent, failure));
            }
        }
    }

    /// Owner-local revision, paired with the caller's actual session identity.
    /// Runtime-only: a fresh Prefs instance and fresh projection start together.
    pub(crate) fn bp_library_sort_revision(&self, owner: model::SteamId) -> u64 {
        if self.bp_library_sort_demo || owner == 0 {
            return 0;
        }
        self.bp_library_sort_revisions.get(&owner).copied().unwrap_or(0)
    }

    /// No global migration/fallback: another or unknown account starts Off.
    pub(crate) fn friend_category_prefs(&self, owner: Option<u64>) -> FriendCategoryPrefs {
        owner.filter(|&id| id != 0).and_then(|id| self.friend_category_prefs.get(&id).copied())
            .unwrap_or_default()
    }

    /// Compare the displayed individual choice before updating just that field.
    /// The settings presenter separately revalidates owner/login/visit.
    pub(crate) fn set_friend_category_pref(&mut self, owner:u64, offline:bool, before:bool, next:bool) -> bool {
        if owner == 0 || before == next { return false; }
        let mut prefs = self.friend_category_prefs(Some(owner));
        let value = if offline { &mut prefs.hide_offline_in_categories } else { &mut prefs.hide_categorized_in_main };
        if *value != before { return false; }
        *value = next;
        if prefs == FriendCategoryPrefs::default() { self.friend_category_prefs.remove(&owner); }
        else { self.friend_category_prefs.insert(owner,prefs); }
        true
    }

    /// Only the exact current account's local presentation choice. Never
    /// consult or mutate the legacy favorites or another owner's list.
    pub(crate) fn favorite_friends_compact(&self, owner: Option<u64>) -> bool {
        owner.filter(|id| *id != 0).is_some_and(|id| self.favorite_friends_compact_by_account.contains(&id))
    }

    pub(crate) fn set_favorite_friends_compact(&mut self, owner:u64, before:bool, next:bool) -> bool {
        if owner==0 || before==next || self.favorite_friends_compact(Some(owner))!=before {
            return false;
        }
        if next {self.favorite_friends_compact_by_account.insert(owner);}
        else {self.favorite_friends_compact_by_account.remove(&owner);}
        true
    }

    /// Migrate any legacy global `favorite_friends` entries into the signed-in account's
    /// scoped bucket once so other accounts never inherit them.
    pub fn migrate_legacy_favorite_friends(&mut self, account: u64) {
        if account == 0 || self.favorite_friends.is_empty() {
            return;
        }
        let legacy = std::mem::take(&mut self.favorite_friends);
        let bucket = self.favorite_friends_by_account.entry(account).or_default();
        for friend in legacy {
            if !bucket.contains(&friend) {
                bucket.push(friend);
            }
        }
    }

    /// Returns `true` if `friend` is pinned as a favorite for `account`.
    pub fn is_favorite_friend(&self, account: u64, friend: u64) -> bool {
        if account != 0 {
            if let Some(list) = self.favorite_friends_by_account.get(&account) {
                return list.contains(&friend);
            }
            if !self.favorite_friends.is_empty() {
                return self.favorite_friends.contains(&friend);
            }
            false
        } else {
            self.favorite_friends.contains(&friend)
        }
    }

    /// Toggle `friend` in `account`'s favorite list, returning the new favorite state.
    pub fn toggle_favorite_friend(&mut self, account: u64, friend: u64) -> bool {
        if account != 0 {
            self.migrate_legacy_favorite_friends(account);
            let list = self.favorite_friends_by_account.entry(account).or_default();
            if list.contains(&friend) {
                list.retain(|f| *f != friend);
                false
            } else {
                list.push(friend);
                true
            }
        } else if self.favorite_friends.contains(&friend) {
            self.favorite_friends.retain(|f| *f != friend);
            false
        } else {
            self.favorite_friends.push(friend);
            true
        }
    }
}

impl Prefs {
    pub(crate) fn chat_inline_policy(&self) -> ChatInlinePolicy {
        ChatInlinePolicy { enabled: !self.chat_disable_inline_media, revision: self.chat_inline_policy_revision }
    }

    pub(crate) fn set_chat_inline_policy(&mut self, before: ChatInlinePolicy, enabled: bool) -> bool {
        if self.chat_inline_policy() != before || before.enabled == enabled { return false; }
        // Never wrap an authorization revision. At exhaustion, do not renew.
        let Some(revision) = before.revision.checked_add(1) else { return false };
        self.chat_disable_inline_media = !enabled;
        self.chat_inline_policy_revision = revision;
        true
    }
}

#[cfg(test)]
#[test]
fn friends_startup_legacy_and_device_preference_round_trip() {
    let mut prefs: Prefs = serde_json::from_str(r#"{"friends_open":false}"#).unwrap();
    assert!(prefs.sign_in_to_friends_on_startup);
    for on in [false, true] {
        prefs.sign_in_to_friends_on_startup = on;
        let restored: Prefs = serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        assert_eq!(restored.sign_in_to_friends_on_startup, on);
        assert!(!restored.friends_open);
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            zoom: 1.0,
            disabled: Vec::new(),
            ext_data: HashMap::new(),
            page: "library".into(),
            friends_open: true,
            sign_in_to_friends_on_startup: true,
            friends_compact: false,
            friends_sort_status: true,
            friends_ignore_away_sort: false,
            friends_group_by_game: false,
            friend_category_prefs: Default::default(),
            friends_nickname_parens: false,
            friends_animated_avatars: false,
            friends_avatar_motion_pending: None,
            friends_avatar_motion_failed: false,
            qam_friends_compact: false,
            favorite_friends_compact_by_account: Default::default(),
            chat_font_size: ChatFontSize::default(),
            chat_disable_inline_media: false,
            chat_inline_policy_revision: 0,
            chat_tab_restore: Default::default(),
            overlay_enabled: true,
            fps_counter: crate::builtin::settings::FpsCorner::Off,
            fps_high_contrast: false,
            show_whats_new: true,
            steam_profile_ui: false,
            auto_login: None,
            language: None,
            steam_ui_language: None,
            language_asked: false,
            close_to_tray: true,
            ask_account: false,
            auto_updates: true,
            cloud: true,
            toast_messages: true,
            toast_notifications: true,
            do_not_disturb: false,
            hide_chat_previews: false,
            wants_offline: false,
            auto_offline: false,
            favorite_friends: Vec::new(),
            favorite_friends_by_account: std::collections::BTreeMap::new(),
            scroll_speed: 2.0,
            smooth_scroll: true,
            cap_fps: false,
            drm_host_ack: false,
            proton_override: None,
            compatibility_global_revision: 0,
            proton_per_app: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            odin_display_per_app: Default::default(),
            anti_cheat_acknowledged: BTreeSet::new(),
            precompile_shaders: true,
            gameplay_downloads: false,
            controller: client::ControllerSettings::default(),
            controller_bindings: Default::default(),
            win_size: None,
            win_pos: None,
            win_maximized: false,
            active_theme_id: None,
            hot_reload_themes: false,
            small_mode: false,
            bigpicture_start: false,
            bigpicture_start_explicit: false,
            bp_startup_movie_owner: 0,
            bp_startup_movie_id: 0,
            bp_startup_movie_shuffle: false,
            bp_startup_movie_resume: false,
            bigpicture_scale: 1.0,
            bigpicture_library: 0,
            bp_home_store_recommendations: true,
            bp_home_large_art: true,
            bp_library_deck_badges: true,
            bp_home_updates_only: false,
            bp_library_copy_counts: false,
            bp_library_sort_names_by_owner: Default::default(),
            bp_library_sort_revisions: Default::default(),
            bp_library_sort_demo: false,
            bp_library_sort_readback_by_owner: Default::default(),
            bp_library_view_sorts: Default::default(),
            bp_library_sort_pending: Default::default(),
            bp_library_sort_intent_generation: 0,
            bp_library_sort_ui_receipt: None,
            bp_manage_screenshots_after_game: false,
            bp_screenshot_include_ui: false,
            bp_screenshot_include_ui_owner: 0,
            bp_menu_chords: Default::default(),
            menu_chord_pending: None,
            menu_chord_failed: Default::default(),
            screenshot_ui_pending: None,
            screenshot_ui_failed: None,
            bp_steam_networking_share_ip: Default::default(),
            network_share_pending: None,
            network_share_failed: None,
            network_share_guards: Default::default(),
            network_share_publication: None,
            network_share_revoke_owner: None,
            bigpicture_swap_ab: false,
            bigpicture_instant_menus: false,
            display_resolution: DisplayResolutionPrefs::default(),
            bigpicture_repeat: 1,
            bigpicture_stick: 1,
            bigpicture_hints: crate::bigpicture::ButtonHintMode::Auto,
            osk_touchpad_haptics: true,
            ui_nav_sounds: true,
            decky_plugin_order: Vec::new(),
        }
    }
}

#[derive(Default)]
pub struct Activate {
    pub key: String,
    pub busy: bool,
    pub result: Option<Result<Vec<String>, String>>,
}

use crate::bigpicture::system::notif_rules::{
    AppNotificationKey, ControllerNotice, ControllerNoticeKind, FriendPresenceFeed, FriendPresenceKind, FriendPresenceNotice,
    NotificationCategory, NotificationPolicy,
};

// In-memory identity for an admitted, verified replay publication only.
// No filename, receipt digest or display text is part of this key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ReplayFeedbackKey {
    account: u64,
    app_id: u32,
    session: u64,
    launch_epoch: u64,
    job_id: u64,
}

impl ReplayFeedbackKey {
    pub(crate) fn new(account: u64, app_id: u32, session: u64, launch_epoch: u64, job_id: u64) -> Self {
        Self { account, app_id, session, launch_epoch, job_id }
    }

    pub(crate) fn launcher_target(self, state: &client::State, covered: bool) -> bool {
        state.online() && state.playing.is_none() && self.still_visible(state, covered)
    }

    pub(crate) fn native_target(self, state: &client::State, covered: bool) -> bool {
        state.online() && state.playing == Some(self.app_id) && self.still_visible(state, covered)
    }

    fn already_delivered(self, latest: Option<Self>, queued: &[Toast]) -> bool {
        latest == Some(self) || queued.iter().any(|toast| toast.replay_feedback_key() == Some(self))
    }

    fn agrees_with(self, asset: &crate::bigpicture::system::recording::RecordingAssetReceipt) -> bool {
        self.account != 0 && self.app_id != 0 && self.session != 0
            && self.launch_epoch != 0 && self.job_id != 0
            && asset.scope.account == self.account && asset.scope.app_id == self.app_id
            && asset.scope.session == self.session && asset.job_id == self.job_id
            && !asset.scope.output.is_empty() && asset.duration_ms > 0
    }

    // The same immediate exit test serves both a queued card and a
    // terminal that has not yet been verified. No asset key is minted here.
    pub(crate) fn same_exit(state: &client::State, account: u64, epoch: u64, session: u64) -> bool {
        notification_owner(state) == Some(account) && epoch != 0 && epoch == state.launch_epoch
            && state.launching.is_none() && state.playing.is_none()
            && session != 0 && state.playing_revision == session.wrapping_add(1)
    }

    // A verified terminal toast from this exact admission can finish its original
    // lifetime in the launcher. It must not migrate to a different launch,
    // including a restart of the same AppID, or survive a login boundary.
    fn still_visible(self, state: &client::State, covered: bool) -> bool {
        !covered
            && self.launch_epoch != 0
            && self.app_id != 0
            && self.session != 0
            && self.job_id != 0
            && notification_owner(state) == Some(self.account)
            && state.launch_epoch == self.launch_epoch
            && state.launching.is_none()
            && match state.playing {
                Some(app_id) => app_id == self.app_id && state.playing_revision == self.session,
                None => Self::same_exit(state, self.account, self.launch_epoch, self.session),
            }
    }
}

// A single in-memory navigation witness of the actual admitted publication.
// It is not a notification record, new capture grant, or guessed filename.
#[derive(Clone)]
pub(crate) struct ReplayNavigationProof {
    pub(crate) key: ReplayFeedbackKey,
    pub(crate) asset: crate::bigpicture::system::recording::RecordingAssetReceipt,
    pub(crate) login: u64,
    pub(crate) until: f64,
    lease: ReplayNavigationLease,
}

#[derive(Clone)]
struct ReplayNavigationLease {
    born: std::time::Instant,
    revoked: Arc<std::sync::atomic::AtomicBool>,
}

impl ReplayNavigationLease {
    fn new(born: std::time::Instant) -> Self {
        Self { born, revoked: Arc::new(std::sync::atomic::AtomicBool::new(false)) }
    }

    fn live_at(&self, now: std::time::Instant) -> bool {
        !self.revoked.load(std::sync::atomic::Ordering::Acquire)
            && now.checked_duration_since(self.born).is_some_and(|age|
                age < std::time::Duration::from_millis(u64::from(Toast::DURATION_MS)))
    }

    fn revoke(&self) { self.revoked.store(true, std::sync::atomic::Ordering::Release); }
}

impl ReplayNavigationProof {
    pub(crate) fn live(&self) -> bool {
        self.lease.live_at(std::time::Instant::now())
    }

    pub(crate) fn current(&self, state: &client::State, login: u64, covered: bool, native: bool) -> bool {
        self.live() && login != 0 && self.login == login && self.key.agrees_with(&self.asset)
            && if native { self.key.native_target(state, covered) }
            else { self.key.launcher_target(state, covered) }
    }

    pub(crate) fn revoke(&self) { self.lease.revoke(); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NativeReplayView {
    pub(crate) instance: u64,
    pub(crate) input_epoch: u64,
    pub(crate) owner: u64,
    pub(crate) login: u64,
    pub(crate) launch_epoch: u64,
    pub(crate) app: u32,
    pub(crate) session: u64,
}

impl NativeReplayView {
    pub(crate) fn matches(&self, app: &SteamApp) -> bool {
        self.instance != 0 && self.input_epoch != 0 && self.owner != 0 && self.login != 0
            && self.launch_epoch != 0 && self.app != 0 && self.session != 0
            && !app.replay_feedback_covered() && app.overlay.ingame.is_none()
            && app.state.online() && app.state.steam_id == self.owner
            && app.qam_identity_epochs().0 == self.login
            && app.state.launch_epoch == self.launch_epoch
            && app.state.playing == Some(self.app) && app.state.playing_revision == self.session
            && app.state.launching.is_none()
    }
}

// A native request uses the producer's actual nonzero serial. Older named
// workers have already passed receipt-log deduplication; an anonymous renderer
// acknowledgement has no stable identity and retains the legacy coalescing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ScreenshotNoticeReceipt {
    Ticket(std::num::NonZeroU64),
    FailedTicket(std::num::NonZeroU64),
    AdmittedNamed,
    Anonymous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ScreenshotNoticeScope {
    owner: model::SteamId,
    app: model::AppId,
    epoch: u64,
    login_generation: u64,
    launch: std::time::Instant,
    receipt: ScreenshotNoticeReceipt,
}

impl ScreenshotNoticeScope {
    fn remains_current(self, state: &client::State, game: Option<(model::AppId, std::time::Instant)>,
        login_generation: u64) -> bool {
        notification_owner(state) == Some(self.owner) && state.launch_epoch == self.epoch
            && login_generation == self.login_generation
            && state.launching.is_none()
            && ((game == Some((self.app, self.launch)) && state.playing == Some(self.app))
                || (game.is_none() && state.playing.is_none()))
    }
}

// Unlike a saved receipt, an error has no post-game gallery lease. Bind it
// to the producer's exact session and physical ticket, then retire it before
// either surface reads the queue. Never recover a launch from an AppID alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScreenshotFailureScope {
    id: crate::overlay::shot_route::Identity,
    serial: std::num::NonZeroU64,
    launch: std::time::Instant,
}

impl ScreenshotFailureScope {
    pub(crate) fn from_ticket(id: crate::overlay::shot_route::Identity, serial: u64, launch: std::time::Instant,
        state: &client::State, game: Option<(model::AppId, std::time::Instant)>, epochs: (u64,u64),
    ) -> Option<Self> {
        let proof = Self { id, serial: std::num::NonZeroU64::new(serial)?, launch };
        proof.remains_current(state, game, epochs).then_some(proof)
    }

    fn remains_current(self, state: &client::State, game: Option<(model::AppId, std::time::Instant)>,
        epochs: (u64,u64)) -> bool {
        let id = self.id;
        notification_owner(state) == Some(id.owner) && id.app != 0 && id.login != 0
            && id.revision != 0 && id.game_instance != 0
            && state.launch_epoch == id.login && epochs == (id.login_generation,id.game_instance)
            && state.launching.is_none() && state.playing == Some(id.app)
            && state.playing_revision == id.revision && game == Some((id.app,self.launch))
    }
}

#[derive(Clone, Copy)]
enum ToastKind {
    Feedback,
    Screenshot { saved: bool },
    ScopedScreenshotSaved(ScreenshotNoticeScope, Option<u64>),
    ScopedScreenshotFailed(ScreenshotFailureScope),
    ReplayFeedback(ReplayFeedbackKey),
    Voice(crate::bigpicture::steam_ui::VoiceNoticeKey),
    DownloadComplete,
    Chat,
    DirectChat(DirectNoticeScope),
    GroupChat(GroupNotice),
    FriendPresence(FriendPresenceNotice),
    Controller(ControllerNotice),
    Steam(i32, u64), // notification type and stable inbox ID, or zero
}

impl ToastKind {
    fn is_chat_preview(self) -> bool {
        matches!(self, Self::Chat | Self::DirectChat(_) | Self::GroupChat(_) | Self::Steam(13, _))
    }
}

#[derive(Clone, Copy, Default)]
struct EventPresentation {
    popup: bool,
    sound: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct PopupPolicy {
    chat: bool,
    download_complete: bool,
    download_sound: bool,
    chat_sound: bool,
    room: EventPresentation,
    friend_online: EventPresentation,
    friend_ingame: EventPresentation,
    controller_connected: EventPresentation,
    controller_disconnected: EventPresentation,
    controller_low_battery: EventPresentation,
    pub(crate) steam: bool,
    sound: bool,
    pub(crate) achievements: bool,
    pub(crate) screenshots: bool,
    screenshot_sound: bool,
    replay: EventPresentation,
    pub(crate) hide_chat_previews: bool,
    pub(crate) corner: crate::bigpicture::system::notif_rules::ToastCorner,
}

impl PopupPolicy {
    #[cfg(test)]
    fn new(quiet: bool, chat: bool, steam: bool) -> Self {
        Self {
            chat: chat && !quiet,
            download_complete: steam && !quiet,
            download_sound: steam && !quiet,
            chat_sound: chat && steam && !quiet,
            room: EventPresentation { popup: chat && !quiet, sound: false },
            friend_online: EventPresentation::default(),
            friend_ingame: EventPresentation::default(),
            controller_connected: EventPresentation::default(),
            controller_disconnected: EventPresentation::default(),
            controller_low_battery: EventPresentation::default(),
            steam: steam && !quiet,
            sound: !quiet,
            achievements: steam && !quiet,
            screenshots: true,
            screenshot_sound: !quiet,
            replay: EventPresentation { popup: true, sound: steam && !quiet },
            hide_chat_previews: false,
            corner: crate::bigpicture::system::notif_rules::ToastCorner::BottomRight,
        }
    }

    pub(crate) fn from_flags_and_rules(
        quiet: bool,
        chat: bool,
        steam: bool,
        hide_chat_previews: bool,
        in_game: bool,
        rules: &NotificationPolicy,
    ) -> Self {
        Self::from_flags_and_app_rules(quiet, chat, steam, hide_chat_previews, in_game, rules, None)
    }

    pub(crate) fn from_flags_and_app_rules(
        quiet: bool,
        chat: bool,
        steam: bool,
        hide_chat_previews: bool,
        in_game: bool,
        rules: &NotificationPolicy,
        key: Option<AppNotificationKey>,
    ) -> Self {
        let effective_quiet = quiet || rules.effective_dnd(in_game);
        let chat_allowed = chat
            && !effective_quiet
            && rules.allows_category(NotificationCategory::ChatMessage, in_game);
        let steam_allowed = steam && !effective_quiet;
        let local_event = |category| EventPresentation {
            popup: steam_allowed && rules.allows_category_for(category, in_game, key),
            sound: steam_allowed && rules.allows_sound_for(category, in_game, key),
        };
        let achievements = steam
            && !quiet
            && rules.allows_category_for(NotificationCategory::AchievementUnlocked, in_game, key);
        let screenshots = rules.allows_category_for(NotificationCategory::ScreenshotSaved, in_game, key);
        let sound = !effective_quiet
            && (rules.allows_sound(NotificationCategory::ChatMessage, in_game)
                || rules.allows_sound(NotificationCategory::GameInvite, in_game)
                || rules.allows_sound(NotificationCategory::AchievementUnlocked, in_game));
        Self {
            chat: chat_allowed,
            download_complete: steam_allowed
                && rules.allows_category(NotificationCategory::DownloadComplete, in_game),
            download_sound: steam_allowed
                && rules.allows_sound(NotificationCategory::DownloadComplete, in_game),
            // Shared chat and Steam gates remain authoritative; the event's
            // own toast toggle is not an audio gate.
            chat_sound: chat && steam_allowed
                && rules.allows_sound(NotificationCategory::ChatMessage, in_game),
            room: EventPresentation {
                popup: chat && !effective_quiet
                    && rules.allows_category(NotificationCategory::ChatRoomMessage, in_game),
                sound: chat && steam_allowed
                    && rules.allows_sound(NotificationCategory::ChatRoomMessage, in_game),
            },
            friend_online: local_event(NotificationCategory::FriendOnline),
            friend_ingame: local_event(NotificationCategory::FriendInGame),
            controller_connected: local_event(ControllerNoticeKind::Connected.category()),
            controller_disconnected: local_event(ControllerNoticeKind::Disconnected.category()),
            controller_low_battery: local_event(ControllerNoticeKind::LowBattery.category()),
            steam: steam_allowed,
            sound,
            achievements,
            screenshots,
            screenshot_sound: !quiet && rules.allows_sound_for(NotificationCategory::ScreenshotSaved, in_game, key),
            // An explicit save keeps its existing quiet-mode visual exception.
            // Its cue still observes the shared sound gates independently.
            replay: EventPresentation {
                popup: rules.allows_category_for(NotificationCategory::RecordingSaved, in_game, key),
                sound: steam_allowed && rules.allows_sound_for(NotificationCategory::RecordingSaved, in_game, key),
            },
            hide_chat_previews: hide_chat_previews || rules.hide_chat_previews,
            corner: rules.corner,
        }
    }

    pub(crate) fn room_notification_channels(self) -> (bool, bool) {
        (self.room.popup, self.room.sound)
    }

    fn friend_presentation(self, kind: FriendPresenceKind) -> EventPresentation {
        match kind {
            FriendPresenceKind::Online => self.friend_online,
            FriendPresenceKind::InGame(_) => self.friend_ingame,
        }
    }

    fn controller_presentation(self, kind: ControllerNoticeKind) -> EventPresentation {
        match kind {
            ControllerNoticeKind::Connected => self.controller_connected,
            ControllerNoticeKind::Disconnected => self.controller_disconnected,
            ControllerNoticeKind::LowBattery => self.controller_low_battery,
        }
    }

    fn allows(self, kind: ToastKind) -> bool {
        match kind {
            ToastKind::Screenshot { saved: true } | ToastKind::ScopedScreenshotSaved(..) => self.screenshots,
            ToastKind::ReplayFeedback(_) => self.replay.popup,
            ToastKind::Screenshot { saved: false } | ToastKind::ScopedScreenshotFailed(_) | ToastKind::Feedback => true,
            ToastKind::Voice(_)=>self.chat,
            ToastKind::DownloadComplete => self.download_complete,
            ToastKind::Chat | ToastKind::DirectChat(_) => self.chat,
            ToastKind::GroupChat(_) => self.room.popup,
            ToastKind::FriendPresence(notice) => self.friend_presentation(notice.kind).popup,
            ToastKind::Controller(notice) => self.controller_presentation(notice.kind).popup,
            // The Steam inbox can also announce the sender of a new message.
            ToastKind::Steam(13, _) => self.steam && self.chat,
            ToastKind::Steam(..) => self.steam,
        }
    }

    fn allows_sound(self, kind: ToastKind) -> bool {
        match kind {
            ToastKind::Screenshot { saved } => saved && self.screenshot_sound,
            ToastKind::ScopedScreenshotSaved(..) => self.screenshot_sound,
            ToastKind::ReplayFeedback(_) => self.replay.sound,
            ToastKind::ScopedScreenshotFailed(_) | ToastKind::Feedback | ToastKind::Voice(_) => false,
            ToastKind::DownloadComplete => self.download_sound,
            ToastKind::Chat | ToastKind::DirectChat(_) => self.chat_sound,
            ToastKind::GroupChat(_) => self.room.sound,
            ToastKind::FriendPresence(notice) => self.friend_presentation(notice.kind).sound,
            ToastKind::Controller(notice) => self.controller_presentation(notice.kind).sound,
            // Only the live direct-message event owns its cue; inbox copies
            // (including late/replayed type 13) cannot sound it again.
            ToastKind::Steam(13, _) => false,
            _ => self.sound && self.allows(kind),
        }
    }

    fn dispatch_notification(
        self,
        kind: ToastKind,
        playback: crate::bigpicture::nav_sound::PlaybackPolicy,
        mut deliver: impl FnMut(NotificationEffect),
    ) {
        if self.allows(kind) {
            deliver(NotificationEffect::Popup);
        }
        if self.allows_sound(kind) && playback.allows_playback() {
            deliver(NotificationEffect::Sound);
        }
    }
    // Cover is a presentation boundary, not a friend/feed session reset.
    // The FIFO observer still accounts for every edge while covered.
    fn dispatch_friend_presence_notification(
        self, notice: FriendPresenceNotice, covered: bool,
        playback: crate::bigpicture::nav_sound::PlaybackPolicy,
        deliver: impl FnMut(NotificationEffect),
    ) {
        if !covered {
            self.dispatch_notification(ToastKind::FriendPresence(notice), playback, deliver);
        }
    }

    fn dispatch_controller_notification(
        self, notice: ControllerNotice, sampled_channels: Option<(bool, bool)>,
        playback: crate::bigpicture::nav_sound::PlaybackPolicy,
        mut deliver: impl FnMut(NotificationEffect),
    ) {
        self.dispatch_notification(ToastKind::Controller(notice), playback, |effect| {
            if sampled_channels.is_none_or(|(popup, sound)| match effect {
                NotificationEffect::Popup => popup,
                NotificationEffect::Sound => sound,
            }) {
                deliver(effect);
            }
        });
    }
}

// Use the state at this FIFO event's own notification boundary. In
// particular a prior GameStopped must also have retired its overlay, while
// a stop for the wrong game cannot disable its still-current DND.
fn notification_policy_for_state(
    state: &client::State, overlay_game_active: bool, quiet: bool, chat: bool, steam: bool,
    hide_chat_previews: bool, rules: &crate::bigpicture::system::notif_rules::NotificationPolicy,
) -> PopupPolicy {
    PopupPolicy::from_flags_and_rules(
        quiet, chat, steam, hide_chat_previews,
        state.playing.is_some() || overlay_game_active, rules,
    )
}

// The paint/overlay and FIFO paths use the same actual invitation witness.
// Removing one ticket must retire its own card even when a second is live.
fn retain_current_voice_toasts(
    toasts: &mut Vec<Toast>,
    voice: &crate::bigpicture::steam_ui::VoiceToastProjection,
) {
    toasts.retain(|toast| !matches!(toast.kind, ToastKind::Voice(key) if !voice.contains(key)));
}

fn new_voice_toasts<'a>(
    before: &'a crate::bigpicture::steam_ui::VoiceToastProjection,
    after: &'a crate::bigpicture::steam_ui::VoiceToastProjection,
    policy: PopupPolicy,
    permitted: bool,
    event: &Event,
) -> impl Iterator<Item = crate::bigpicture::steam_ui::VoiceNoticeKey> + use<'a> {
    use crate::bigpicture::steam_ui::VoiceNoticeKey;
    // A roster change can retire a notice, but cannot turn a cached ticket
    // into a NEW invitation. Only an accepted actor voice state may add it.
    let voice_update = matches!(event, Event::Voice(model::voice::VoiceEvent::State(_)));
    after.new_since(before).filter(move |key|
        permitted && policy.allows(ToastKind::Voice(*key))
            && (voice_update || !matches!(key, VoiceNoticeKey::IncomingTicket(_))))
}

fn notification_owner(state: &client::State) -> Option<model::SteamId> {
    (state.steam_id != 0 && state.phase == client::state::Phase::LoggedIn).then_some(state.steam_id)
}

fn friend_presence_card_current(
    owner: Option<model::SteamId>, state: &client::State, feed: &FriendPresenceFeed,
    notice: FriendPresenceNotice, covered: bool,
) -> bool {
    // Remove covered cards instead of hiding them until the lock/PIN lifts.
    // A signing-in/cancelling owner can also retire before the next event.
    !covered && owner == Some(state.steam_id) && feed.keeps_visible(state, notice)
}

fn notification_toast_app(kind: ToastKind) -> Option<model::AppId> {
    match kind {
        ToastKind::FriendPresence(notice) => match notice.kind {
            FriendPresenceKind::InGame(app) => Some(app),
            FriendPresenceKind::Online => None,
        },
        ToastKind::ReplayFeedback(proof) => Some(proof.app_id),
        ToastKind::ScopedScreenshotSaved(proof, _) => Some(proof.app),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotificationEffect {
    Popup,
    Sound,
}

fn friend_presence_toast_text(
    state: &client::State, notice: FriendPresenceNotice,
) -> (String, String) {
    let person = state.personas.get(&notice.friend);
    let display = person.and_then(|p| p.nickname.as_deref().filter(|name| !name.trim().is_empty())
        .or_else(|| Some(p.name.as_str()).filter(|name| !name.trim().is_empty())));
    let title = display.unwrap_or_else(|| i18n::tr("Friend")).to_owned();
    let body = match notice.kind {
        FriendPresenceKind::Online => i18n::tr("Online").to_owned(),
        FriendPresenceKind::InGame(app) => match state.app_name(app).filter(|name| !name.trim().is_empty()) {
            Some(game) => i18n::trf("Playing {game}", &[("game", game.to_owned())]),
            None => i18n::tr("In game").to_owned(),
        },
    };
    (title, body)
}

// Reuse the actual client state's accepted insertion, not a second chat
// payload cache/heuristic: an echo, history load or inbox notification is
// never a new direct-message delivery. No message contents retained here.
fn direct_message_count(state: &client::State, event: &Event) -> Option<(model::SteamId, usize)> {
    let owner = notification_owner(state)?;
    match event {
        Event::Message(m) => Some((owner, state.chats.get(&m.friend).map_or(0, |chat| chat.len()))),
        _ => None,
    }
}

fn new_direct_message(
    state: &client::State, event: &Event, before: Option<(model::SteamId, usize)>, open: bool,
) -> bool {
    if let Event::Message(m) = event {
        m.from != 0 && m.from != state.steam_id && !open
            && before.is_some_and(|(owner, n)| direct_message_count(state, event)
                .is_some_and(|(after_owner, after)| owner == after_owner && after > n))
    } else {
        false
    }
}

/// Retire both sound admission and previously queued DM visuals at the same
/// account/transport and private-cover boundary as live room delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectNoticeScope {
    owner: model::SteamId,
    epoch: u64,
    connection: Option<u64>,
    connection_floor: u64,
}

impl DirectNoticeScope {
    fn current(state: &client::State, covered: bool) -> Option<Self> {
        let owner = crate::offline_ui::session_owner(state)?;
        (state.online() && state.launch_epoch != 0 && state.connection_attempt != Some(0) && !covered)
            .then_some(Self { owner, epoch: state.launch_epoch, connection: state.connection_attempt,
                connection_floor: state.connection_attempt_floor })
    }
}

// State.apply owns the only accepted insertion/deduplication. Do not treat
// history, a replay or a raw event without a current room as a new arrival.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GroupRoomScope {
    owner: model::SteamId,
    epoch: u64,
    connection: Option<u64>,
    connection_floor: u64,
    joined: u32,
    group: model::GroupChatId,
    room: model::ChatRoomId,
}

fn group_room_receipt(
    state: &client::State, group: model::GroupChatId, room: model::ChatRoomId,
) -> Option<(GroupRoomScope, &model::ChatGroup, &model::ChatRoomChannel)> {
    let owner = notification_owner(state)?;
    if !state.online() || state.launch_epoch == 0 || room == 0
        || !state.group_text_roster.get(&group).is_some_and(|rooms| rooms.contains(&room))
    {
        return None;
    }
    let current = state.chat_groups.get(&group)?;
    let mut matching = current.rooms.iter().filter(|r| r.id == room);
    let channel = matching.next()?;
    if channel.voice_allowed || matching.next().is_some() {
        return None;
    }
    Some((GroupRoomScope {
        owner, epoch: state.launch_epoch, connection: state.connection_attempt,
        connection_floor: state.connection_attempt_floor, joined: current.time_joined, group, room,
    }, current, channel))
}

// Ephemeral UI receipt only. Neither a route seed nor a selected list item
// proves a transcript was painted. Keep message delivery and read marks separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisibleChatTarget {
    Friend(model::SteamId),
    Group(model::GroupChatId, model::ChatRoomId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VisibleChatScope {
    owner: model::SteamId,
    login: u64,
    connection: Option<u64>,
    connection_floor: u64,
    joined: Option<u32>,
    target: VisibleChatTarget,
}

impl VisibleChatScope {
    fn current(state: &client::State, target: VisibleChatTarget) -> Option<Self> {
        let owner = notification_owner(state)?;
        // Login completion intentionally clears connection_attempt; the
        // monotonic attempt floor and authenticated transport epoch survive.
        // Match both actual fields, and retire on explicit link transitions.
        if state.connection_attempt == Some(0) { return None; }
        if !state.online() || state.launch_epoch == 0
            || crate::offline_ui::session_owner(state) != Some(owner) { return None; }
        let joined = match target {
            VisibleChatTarget::Friend(peer) => {
                if peer == 0 || peer == owner || state.friends.get(&peer) != Some(&model::Relationship::Friend) {
                    return None;
                }
                None
            }
            VisibleChatTarget::Group(group, room) => {
                let (scope, _, _) = group_room_receipt(state, group, room)?;
                if !crate::builtin::group_chat::visible_text_history(state, group, room) { return None; }
                Some(scope.joined)
            }
        };
        Some(Self { owner, login: state.launch_epoch, connection: state.connection_attempt,
            connection_floor: state.connection_attempt_floor, joined, target })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct VisibleChatReceipt {
    scope: VisibleChatScope,
    viewport: egui::ViewportId,
    visit: u64,
    frame: u64,
    layer: egui::LayerId,
    point: egui::Pos2,
}

impl VisibleChatReceipt {
    pub(crate) fn painted(state: &client::State, target: VisibleChatTarget,
        ui: &egui::Ui, body: egui::Rect, visit: u64) -> Option<Self> {
        // A loading/unknown feed is not a confirmed empty transcript.
        let history_present = match target {
            VisibleChatTarget::Friend(peer) => state.chats.contains_key(&peer),
            VisibleChatTarget::Group(group, room) => state.group_messages.contains_key(&(group, room)),
        };
        if !history_present { return None; }
        let ctx = ui.ctx();
        let visible = body.intersect(ui.clip_rect()).intersect(ctx.content_rect());
        let viewport = ctx.viewport_id();
        if !visible.is_finite() || !visible.is_positive() || !ui.is_rect_visible(visible)
            || !ui.is_visible() || !ui.is_enabled() || ui.opacity() < 0.99
            || ctx.will_discard() || !Self::viewport_readable(ctx, viewport, None) {
            return None;
        }
        Some(Self { scope: VisibleChatScope::current(state, target)?, viewport, visit,
            frame: ctx.cumulative_frame_nr(), layer: ui.layer_id(), point: visible.center() })
    }

    // The current root input carries viewport info for secondary windows as
    // well. Only use raw.focused as a fallback for the *current* viewport.
    fn viewport_readable(ctx: &egui::Context, viewport: egui::ViewportId, painted_frame: Option<u64>) -> bool {
        let here = ctx.viewport_id() == viewport;
        let frame = ctx.cumulative_frame_nr();
        ctx.input(|i| {
            let Some(info) = i.raw.viewports.get(&viewport) else { return false; };
            let focused = if here { info.focused.unwrap_or(i.raw.focused) } else { info.focused == Some(true) };
            focused && info.minimized != Some(true) && !info.close_requested()
                && (!here || !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
                && (!here || painted_frame.is_none_or(|f| f == frame)
                    || !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))))
        })
    }

    pub(crate) fn current(self, state: &client::State, target: VisibleChatTarget,
        ctx: &egui::Context, viewport: egui::ViewportId, visit: u64) -> bool {
        self.viewport == viewport && self.visit == visit && self.scope.target == target
            && VisibleChatScope::current(state, target) == Some(self.scope)
            && Self::viewport_readable(ctx, viewport, Some(self.frame))
            && self.uncovered(ctx)
    }

    pub(crate) fn uncovered(self, ctx: &egui::Context) -> bool {
        // For a secondary viewport, the final paint owner checks the layer
        // in that viewport. Never borrow the root's coordinates or focus.
        ctx.viewport_id() != self.viewport || ctx.layer_id_at(self.point).is_none_or(|layer| layer == self.layer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GroupMessageCount {
    scope: GroupRoomScope,
    count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GroupNotice {
    scope: GroupRoomScope,
    from: model::SteamId,
    time: u64,
    ordinal: u32,
}

impl GroupNotice {
    // The existing sorted room cache is the authority, including deletions.
    // A card retains no message text in its receipt or new deduplication state.
    fn current(self, state: &client::State) -> bool {
        let Some((scope, group, room)) = group_room_receipt(state, self.scope.group, self.scope.room) else {
            return false;
        };
        if self.scope != scope || group.unread_muted || room.unread_muted
            || self.time < u64::from(scope.joined)
        {
            return false;
        }
        let Some(messages) = state.group_messages.get(&(scope.group, scope.room)) else {
            return false;
        };
        let key = (self.time, self.ordinal);
        let start = messages.partition_point(|m| (m.time, m.ordinal) < key);
        messages[start..].iter().take_while(|m| (m.time, m.ordinal) == key).any(|m|
            m.from == self.from && !m.deleted && m.server_msg.is_none()
                && (m.mentioned_me || !group.is_saved() || group.desktop_notification_level == 4))
    }
}

fn group_message_count(state: &client::State, event: &Event) -> Option<GroupMessageCount> {
    let Event::GroupMessage(m) = event else { return None; };
    let (scope, _, _) = group_room_receipt(state, m.group_id, m.chat_id)?;
    Some(GroupMessageCount {
        scope,
        count: state.group_messages.get(&(scope.group, scope.room)).map_or(0, |messages| messages.len()),
    })
}

fn new_group_message(
    state: &client::State, event: &Event, before: Option<GroupMessageCount>,
    open_main: bool, open_friends: bool, covered: bool,
) -> Option<GroupNotice> {
    if open_main || open_friends || covered { return None; }
    let Event::GroupMessage(m) = event else { return None; };
    let before = before?;
    let after = group_message_count(state, event)?;
    if before.scope != after.scope || after.count <= before.count || m.from == 0
        || m.from == after.scope.owner || m.deleted || m.server_msg.is_some()
    {
        return None;
    }
    let notice = GroupNotice { scope: after.scope, from: m.from, time: m.time, ordinal: m.ordinal };
    notice.current(state).then_some(notice)
}

/// ROOT-only, trusted terminal categories. The primary copy is safe even
/// without a subtitle and never accepts a game name, output path or error.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn root_shot_terminal_copy(feedback: crate::overlay::RootShotFeedback, lang: i18n::Lang) -> (ToastKind, &'static str) {
    use crate::overlay::RootShotFeedback::*;
    let key = match feedback {
        Unavailable => "Capture unavailable.",
        TimedOut => "Game screenshot timed out.",
        Cancelled => "Cancelled",
        // Lead with the retry warning because the launcher/HUD may present
        // only the title or abbreviate its trailing text. An after-dispatch
        // cancellation is not evidence that no screenshot was published.
        CancelledAfterDispatch => "Check result before retrying: capture cancelled after dispatch.",
    };
    (ToastKind::Screenshot { saved: false }, i18n::tr_for_language(lang,key))
}

pub struct Toast {
    kind: ToastKind,
    replay_output: Option<String>,
    account_popup: Option<client::NotificationPopupProof>,
    pub title: String,
    pub body: String,
    pub until: f64,
}

impl Toast {
    // Both live feedback and event previews use this same lifetime.
    pub(crate) const DURATION_MS: u32 = 5_000;

    fn deadline(now: f64) -> f64 { now + f64::from(Self::DURATION_MS) / 1000.0 }

    pub(crate) fn motion_elapsed_ms(&self, now: f64) -> u32 {
        let start = self.until - f64::from(Self::DURATION_MS) / 1000.0;
        ((now - start).max(0.0) * 1000.0) as u32
    }

    fn preview(kind: ToastKind, now: f64, private: bool, details: impl FnOnce() -> (String, String)) -> Self {
        let (title, body) = if private && kind.is_chat_preview() {
            (i18n::tr_dyn("New chat messages"), String::new())
        } else {
            details()
        };
        Self { replay_output: None, account_popup: None, kind, title, body, until: Self::deadline(now) }
    }

    pub(crate) fn display_parts(&self, hide_chat_previews: bool) -> (String, String) {
        if hide_chat_previews && self.kind.is_chat_preview() {
            (i18n::tr_dyn("New chat messages"), String::new())
        } else {
            (self.title.clone(), if hide_chat_previews && self.is_screenshot() { String::new() } else { self.body.clone() })
        }
    }

    pub(crate) fn is_screenshot(&self) -> bool {
        matches!(self.kind, ToastKind::Screenshot { .. } | ToastKind::ScopedScreenshotSaved(..) | ToastKind::ScopedScreenshotFailed(_))
    }

    pub(crate) fn is_feedback(&self) -> bool {
        self.is_screenshot() || matches!(self.kind, ToastKind::Feedback | ToastKind::ReplayFeedback(_))
    }

    pub(crate) fn is_scoped_shot_failure(&self) -> bool {
        matches!(self.kind, ToastKind::ScopedScreenshotFailed(_))
    }

    // This is a lease on an existing card, not a new receipt. Only the exact
    // admitted stop marks it, while both the actor and overlay still know the
    // original launch. Nested refreshes during renderer retirement see the
    // same lease; neither receipt identity nor the popup's deadline changes.
    fn mark_saved_shots_before_stop(queue: &mut [Self], state: &client::State,
        game: Option<(model::AppId, std::time::Instant)>, login: u64, event: &Event, now: f64) {
        let Event::GameStopped { app_id } = event else { return; };
        if *app_id == 0 || login == 0 || state.playing != Some(*app_id) || state.playing_revision == 0
            || game.map(|(id, _)| id) != Some(*app_id) { return; }
        for toast in queue {
            if let ToastKind::ScopedScreenshotSaved(scope, exit) = &mut toast.kind
                && exit.is_none() && toast.until > now && scope.remains_current(state, game, login) {
                *exit = Some(state.playing_revision);
            }
        }
    }

    pub(crate) fn screenshot_scope_current(&self, state: &client::State,
        game: Option<(model::AppId, std::time::Instant)>, epochs: (u64,u64)) -> bool {
        match self.kind {
            ToastKind::ScopedScreenshotSaved(proof, None) => proof.remains_current(state, game, epochs.0),
            ToastKind::ScopedScreenshotSaved(proof, Some(session)) =>
                epochs.0 == proof.login_generation && game.is_none_or(|g| g == (proof.app, proof.launch))
                    && ReplayFeedbackKey::same_exit(state, proof.owner, proof.epoch, session),
            ToastKind::ScopedScreenshotFailed(proof) => proof.remains_current(state, game, epochs),
            _ => true,
        }
    }

    pub(crate) fn screenshot_feedback_key(&self) -> Option<ScreenshotNoticeScope> {
        match self.kind {
            // The shared ROOT/HUD coalescer must not merge different failed
            // physical presses by translated text or extend a replay.
            ToastKind::ScopedScreenshotFailed(p) => Some(ScreenshotNoticeScope {
                owner: p.id.owner, app: p.id.app, epoch: p.id.login, login_generation: p.id.login_generation,
                launch: p.launch, receipt: ScreenshotNoticeReceipt::FailedTicket(p.serial),
            }),
            ToastKind::ScopedScreenshotSaved(scope, _)
                if matches!(scope.receipt, ScreenshotNoticeReceipt::Ticket(_)) => Some(scope),
            _ => None,
        }
    }

    pub(crate) fn is_admitted_named_screenshot(&self) -> bool {
        matches!(self.kind, ToastKind::ScopedScreenshotSaved(scope, _)
            if scope.receipt == ScreenshotNoticeReceipt::AdmittedNamed)
    }

    pub(crate) fn is_download_complete(&self) -> bool {
        matches!(self.kind, ToastKind::DownloadComplete)
    }

    pub(crate) fn is_friend_presence(&self) -> bool {
        matches!(self.kind, ToastKind::FriendPresence(_))
    }

    pub(crate) fn replay_feedback_key(&self) -> Option<ReplayFeedbackKey> {
        match self.kind {
            ToastKind::ReplayFeedback(key) => Some(key),
            _ => None,
        }
    }

    // The job key already binds owner, game, instance and login. The source
    // itself belongs to the verified asset, not the currently painted card.
    pub(crate) fn replay_source_matches(&self, scope: Option<&crate::bigpicture::system::recording::RecordingScope>) -> bool {
        self.replay_feedback_key().is_none_or(|key| scope.is_some_and(|scope|
            key.account == scope.account && key.app_id == scope.app_id && key.session == scope.session
                && !scope.output.is_empty() && self.replay_output.as_deref() == Some(scope.output.as_str())))
    }

    #[cfg(test)]
    fn refresh_visible(queue: &mut Vec<Self>, policy: PopupPolicy, newly_private: bool, screenshots_allowed: bool) {
        Self::refresh_visible_with(queue, &client::State::default(), |_| policy, newly_private, screenshots_allowed);
    }

    fn refresh_visible_with(
        queue: &mut Vec<Self>, state: &client::State, policy_for: impl Fn(ToastKind) -> PopupPolicy,
        newly_private: bool, screenshots_allowed: bool,
    ) {
        queue.retain_mut(|toast| {
            // Retire, rather than hide, the exact ID confirmed by the current raw
            // inbox snapshot. A pending action or a missing/ambiguous row isn't read.
            if let ToastKind::Steam(_, id) = toast.kind
                && id != 0
                && state.notification_read_status(Some(id)) == client::NotificationReadStatus::Read
            {
                return false;
            }
            let policy = policy_for(toast.kind);
            if toast.is_screenshot() {
                if !screenshots_allowed { return false; }
                // A hidden source or error detail must never reappear when
                // privacy is lifted during this card's original lifetime.
                if policy.hide_chat_previews { toast.body.clear(); }
            }
            toast.keep(policy, newly_private)
        });
    }

    fn keep(&self, policy: PopupPolicy, privacy_enabled_now: bool) -> bool {
        policy.allows(self.kind)
            && !(privacy_enabled_now && self.kind.is_chat_preview())
    }

    #[cfg(test)]
    pub(crate) fn chat_for_test(title: impl Into<String>, body: impl Into<String>, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::Chat, title: title.into(), body: body.into(), until }
    }

    #[cfg(test)]
    pub(crate) fn root_shot_for_test(feedback: crate::overlay::RootShotFeedback, lang: i18n::Lang, now: f64) -> Self {
        let (kind,title) = root_shot_terminal_copy(feedback,lang);
        Self::preview(kind,now,false,|| (title.into(),String::new()))
    }

    #[cfg(test)]
    pub(crate) fn scoped_root_shot_for_test(proof: ScreenshotFailureScope,
        feedback: crate::overlay::RootShotFeedback, lang: i18n::Lang, now: f64) -> Self {
        let (_,title) = root_shot_terminal_copy(feedback,lang);
        Self::preview(ToastKind::ScopedScreenshotFailed(proof), now, false, || (title.into(),String::new()))
    }

    #[cfg(test)]
    pub(crate) fn saved_screenshot_for_test(title: &str, body: &str, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::Screenshot { saved: true }, title: title.into(), body: body.into(), until }
    }

    #[cfg(test)]
    pub(crate) fn scoped_screenshot_for_test(owner: model::SteamId, epoch: u64,
        login_generation: u64, launch: std::time::Instant, receipt: ScreenshotNoticeReceipt,
        title: &str, body: &str, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::ScopedScreenshotSaved(ScreenshotNoticeScope {
            owner, app: 12, epoch, login_generation, launch, receipt,
        }, None), title: title.into(), body: body.into(), until }
    }

    #[cfg(test)]
    pub(crate) fn download_complete_for_test(title: &str, body: &str, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::DownloadComplete, title: title.into(), body: body.into(), until }
    }

    #[cfg(test)]
    pub(crate) fn feedback_for_test(title: impl Into<String>, body: impl Into<String>, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::Feedback, title: title.into(), body: body.into(), until }
    }

    #[cfg(test)]
    pub(crate) fn replay_feedback_for_test(key: ReplayFeedbackKey, title: impl Into<String>, body: impl Into<String>, until: f64) -> Self {
        Self { replay_output: None, account_popup: None, kind: ToastKind::ReplayFeedback(key), title: title.into(), body: body.into(), until }
    }
}

#[cfg(test)]
#[test]
fn w52_replay_queued_card_only_survives_its_verified_output() {
    use crate::bigpicture::system::recording::RecordingScope as Scope;
    let source = Scope { account: 11, app_id: 22, session: 33, output: "fixture-A".into() };
    let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
    let mut card = Toast::replay_feedback_for_test(key, "fixture", "", 10.0);
    assert!(!card.replay_source_matches(Some(&source))); // missing original proof
    card.replay_output = Some(source.output.clone());
    assert!(card.replay_source_matches(Some(&source)));
    assert!(!card.replay_source_matches(None));
    let next = Scope { output: "fixture-B".into(), ..source.clone() };
    for other in [&next, &Scope { session: 34, ..source.clone() },
        &Scope { app_id: 23, ..source.clone() }, &Scope { account: 12, ..source.clone() }] {
        assert!(!card.replay_source_matches(Some(other)));
    }
    let mut queue = vec![card, Toast::feedback_for_test("unrelated", "", 10.0)];
    queue.retain(|toast| toast.replay_source_matches(Some(&next)));
    queue.retain(|toast| toast.replay_source_matches(Some(&source)));
    assert_eq!(queue.len(), 1); // A -> B -> A cannot revive A's retired card
    assert_eq!(queue[0].title, "unrelated");
}

// The event FIFO may cross a login boundary before either renderer paints.
// Pending account actions and notices must not survive that boundary, even
// when the next authenticated account has the same numeric SteamId.
fn retire_account_actions(actions: &mut Vec<Action>) {
    actions.retain(|action| !matches!(action,
        Action::OpenChat(_) | Action::OpenGroupChat { .. } | Action::MarkRead(_)
        | Action::MarkGroupRead { .. } | Action::JoinGroupInvite { .. }
        | Action::JoinGame { .. } | Action::Navigate { .. } | Action::Toast(_)
        | Action::DownloadCompleteToast(_) | Action::LibraryLaunchSent(_)
    ));
}

// An authenticated handoff can happen in the event drain without any ROOT
// paint (including A -> B -> A in one batch). Invalidate speech immediately
// instead of relying on a future focus comparison to revoke the old offer.
fn reader_login_handoff(
    previous_owner: model::SteamId,
    previous_logged_in: bool,
    previous_epoch: u64,
    state: &client::State,
    admitted: &Event,
    retire: impl FnOnce(),
) -> bool {
    let login_changed = previous_owner != state.steam_id
        || previous_logged_in != (state.phase == client::state::Phase::LoggedIn)
        || matches!(admitted, Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::LoginCancelled | Event::LoginFailed(_));
    if login_changed || previous_epoch != state.launch_epoch {
        retire();
    }
    login_changed
}

fn retire_login_notices(toasts: &mut Vec<Toast>, actions: &mut Vec<Action>, event: &Event) {
    if matches!(event, Event::LoggedIn { .. } | Event::LoginCancelled) {
        toasts.clear();
        retire_account_actions(actions);
    } else if matches!(event, Event::Connecting)
        || matches!(event, Event::Link(link) if *link != client::Link::Online)
    {
        // Preserve local feedback (e.g. a recording save receipt) during
        // transport loss. Never resume a live chat or account popup.
        toasts.retain(|toast| !matches!(toast.kind,
            ToastKind::Steam(..) | ToastKind::DirectChat(_) | ToastKind::GroupChat(_)));
    }
}

// Deduplicate before spending the three available preview slots. Retain
// no inbox history after expiry, a privacy change or logout.
#[cfg(test)]
fn notification_previews<'a>(
    list: &'a [model::Notification], policy: PopupPolicy, active: &[Toast], now: f64,
) -> impl Iterator<Item = &'a model::Notification> + use<'a> {
    let mut seen = std::collections::HashSet::new();
    for toast in active {
        if let ToastKind::Steam(_, id) = toast.kind && id != 0 && toast.until > now {
            seen.insert(id);
        }
    }
    list.iter().filter(move |n| {
        !n.read && policy.allows(ToastKind::Steam(n.kind, n.id)) && (n.id == 0 || seen.insert(n.id))
    }).take(3)
}

// Skip notifications already present in the current account's inbox so
// reconnect replays never produce duplicate toast popups.
fn unseen_notification_previews<'a>(
    list: &'a [model::Notification],
    state: &'a client::State,
    policy: PopupPolicy,
    active: &[Toast],
    now: f64,
) -> impl Iterator<Item = &'a model::Notification> + use<'a> {
    // Budget live Steam previews, not this packet, and never spend the
    // same budget on local download, screenshot, or friend notifications.
    // Account/transport retire and ordinary toast deadlines free capacity.
    const PREVIEW_LIMIT: usize = 32;
    let mut seen = std::collections::HashSet::new();
    let mut live = 0;
    for toast in active {
        if let ToastKind::Steam(_, id) = toast.kind && toast.until.is_finite() && toast.until > now {
            live += 1;
            if id != 0 { seen.insert(id); }
        }
    }
    list.iter().filter(move |n| {
        !n.read
            && !state.has_notification(n.id)
            && policy.allows(ToastKind::Steam(n.kind, n.id))
            && (n.id == 0 || seen.insert(n.id))
    }).take(PREVIEW_LIMIT.saturating_sub(live))
}

// The ordinary/native notification can outlive this sample. Report only the
// measured level here; the cancellable BatteryGuard banner owns the deadline.
fn critical_battery_toast_reading(percent: Option<u8>) -> String {
    percent.map(|pct| format!("{pct}%")).unwrap_or_default()
}

/// Feed the existing guard only a percentage with a known discharge direction.
fn update_low_battery_guard(
    guard: &mut crate::bigpicture::system::display_ergonomics::BatteryGuard,
    now: std::time::Instant,
    percent: Option<u8>,
    discharging: Option<bool>,
) -> crate::bigpicture::system::display_ergonomics::BatteryAlertAction {
    match discharging {
        Some(known) => guard.update(now, percent, known),
        // Reuse evidence loss: retire an unconfirmed deadline without undoing
        // dismissed/triggered or already-shown alerts for the same discharge.
        None => guard.update(now, None, false),
    }
}

#[cfg(test)]
#[test]
fn critical_toast_reports_only_the_reading_before_any_countdown_is_owned() {
    use crate::bigpicture::system::display_ergonomics::{BatteryAlertAction, BatteryAlertLevel, BatteryGuard};
    use std::time::{Duration, Instant};

    let t = Instant::now();
    for pct in [5, 2, 0] {
        for lost in [(None, Some(true)), (Some(pct), Some(false)), (Some(pct), None)] {
            let mut guard = BatteryGuard::default();
            assert_eq!(update_low_battery_guard(&mut guard, t, Some(pct), Some(true)),
                BatteryAlertAction::Toast(BatteryAlertLevel::Critical5));
            assert_eq!(critical_battery_toast_reading(Some(pct)), format!("{pct}%"));
            assert_eq!(guard.countdown_remaining_secs(t), None);
            assert_eq!(update_low_battery_guard(&mut guard, t + Duration::from_secs(1), lost.0, lost.1),
                BatteryAlertAction::None);
            assert_eq!(guard.countdown_remaining_secs(t + Duration::from_secs(1)), None);
        }
    }
}

/// Consume only the cancel controls, and only when the countdown banner owns input.
fn consume_critical_cancel(
    guard: &mut crate::bigpicture::system::display_ergonomics::BatteryGuard,
    banner_secs: &mut Option<u8>,
    queue: &mut Vec<crate::bigpicture::input::Press>,
    take_escape: impl FnOnce() -> bool,
) -> bool {
    use crate::bigpicture::input::Press;
    if banner_secs.is_none() {
        return false;
    }
    let old_len = queue.len();
    queue.retain(|press| !matches!(press, Press::A | Press::B));
    let escape = take_escape(); // also consume Escape when pressed alongside A/B
    if (escape || queue.len() != old_len) && guard.cancel_countdown() {
        *banner_secs = None;
        return true;
    }
    false
}

#[cfg(test)]
mod popup_policy_tests {
    use super::{PopupPolicy, ReplayFeedbackKey, Toast, ToastKind, retire_login_notices};
    use client::Event;

    #[test]
    fn download_popup_and_sound_follow_the_download_rule_not_feedback_or_other_sounds() {
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, NotificationCategory::DownloadComplete, NotificationPolicy,
        };

        let toast = Toast::preview(ToastKind::DownloadComplete, 0.0, false, Default::default);
        let error = Toast::feedback_for_test("Download failed", "", 5.0);
        let policy = |rules: &NotificationPolicy, legacy_dnd, notifications, in_game| {
            PopupPolicy::from_flags_and_rules(legacy_dnd, true, notifications, false, in_game, rules)
        };
        let mut rules = NotificationPolicy::default();
        // A completion can have sound even if every other notification category is muted.
        for rule in rules.rules.values_mut() {
            rule.play_sound = false;
        }
        rules.rules.insert(DownloadComplete, CategoryNotifRule {
            show_toast: true, play_sound: true, show_in_game: false,
        });
        let allowed = policy(&rules, false, true, false);
        assert!(toast.keep(allowed, false));
        assert!(allowed.allows_sound(ToastKind::DownloadComplete));

        // Changing policy while the toast is displayed removes it, not user-facing errors.
        for suppressed in [policy(&rules, true, true, false), policy(&rules, false, false, false),
                           policy(&rules, false, true, true)] {
            assert!(!toast.keep(suppressed, false));
            assert!(!suppressed.allows_sound(ToastKind::DownloadComplete));
            assert!(error.keep(suppressed, false));
        }
        rules.rules.get_mut(&DownloadComplete).unwrap().show_in_game = true;
        assert!(toast.keep(policy(&rules, false, true, true), false));
        rules.auto_dnd_in_game = true;
        assert!(!toast.keep(policy(&rules, false, true, true), false));
        rules.do_not_disturb = true;
        assert!(!toast.keep(policy(&rules, false, true, false), false));
        rules.do_not_disturb = false;
        rules.rules.get_mut(&crate::bigpicture::system::notif_rules::NotificationCategory::ChatMessage)
            .unwrap().play_sound = true;
        rules.rules.get_mut(&DownloadComplete).unwrap().play_sound = false;
        let muted = policy(&rules, false, true, false);
        assert!(toast.keep(muted, false));
        assert!(!muted.allows_sound(ToastKind::DownloadComplete));
        rules.rules.get_mut(&DownloadComplete).unwrap().show_toast = false;
        let hidden = policy(&rules, false, true, false);
        assert!(!toast.keep(hidden, false));
        assert!(error.keep(hidden, false));
    }

    fn audible_notification() -> crate::bigpicture::nav_sound::PlaybackPolicy {
        crate::bigpicture::nav_sound::PlaybackPolicy {
            ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(50),
        }
    }

    fn notification_effects(
        policy: PopupPolicy, kind: ToastKind, playback: crate::bigpicture::nav_sound::PlaybackPolicy,
    ) -> Vec<super::NotificationEffect> {
        let mut effects = Vec::new();
        policy.dispatch_notification(kind, playback, |effect| effects.push(effect));
        effects
    }

    #[test]
    fn w53_friend_lock_retires_pending_cards_and_preserves_new_edges_and_channels() {
        use client::{Event, Link};
        use model::{Persona, PersonaState::{Offline, Online}, Relationship};
        use super::{FriendPresenceFeed, FriendPresenceKind::{self, InGame}, NotificationEffect::{Popup, Sound}};
        use crate::bigpicture::system::notif_rules::{CategoryNotifRule, NotificationPolicy};

        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        let receive = |state: &mut client::State, feed: &mut FriendPresenceFeed, event: Event| {
            state.apply(&event);
            feed.observe(state, &event, true)
        };
        let persona = |state, game_app_id, logoff| Event::Personas(vec![Persona {
            steam_id: 9, name: "Fixture".into(), state, game_app_id, last_logoff: Some(logoff),
            ..Default::default()
        }]);
        for event in [
            Event::LoggedIn { steam_id: 7, account: "synthetic".into() },
            Event::LaunchEpoch { owner: 7, epoch: 1 },
            Event::Link(Link::Online),
            Event::Friends(vec![(9, Relationship::Friend)]),
            persona(Offline, None, 50),
        ] {
            assert!(receive(&mut state, &mut feed, event).is_empty());
        }
        let online = FriendPresenceKind::Online.category();
        let in_game = InGame(10).category();
        let mut policy = NotificationPolicy::default();
        let both = CategoryNotifRule { show_toast: true, play_sound: true, show_in_game: true };
        policy.rules.insert(online, both);
        policy.rules.insert(in_game, both);
        let dispatch = |rules: &NotificationPolicy, covered, notice| {
            let policy = PopupPolicy::from_flags_and_rules(false, false, true, true, true, rules);
            let mut effects = Vec::new();
            policy.dispatch_friend_presence_notification(notice, covered, audible_notification(),
                |effect| effects.push(effect));
            effects
        };

        let mut pending = receive(&mut state, &mut feed, persona(Online, Some(10), 50));
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|&notice| dispatch(&policy, false, notice) == [Popup, Sound]));
        assert!(pending.iter().all(|&notice|
            super::friend_presence_card_current(Some(7), &state, &feed, notice, false)));

        // The lock/PIN cover alone retires cards, without a roster or persona
        // transition. A later unlock does not make the queue grow back.
        pending.retain(|&notice|
            super::friend_presence_card_current(Some(7), &state, &feed, notice, true));
        assert!(pending.is_empty());

        assert!(receive(&mut state, &mut feed, persona(Offline, None, 51)).is_empty());
        let suppressed = receive(&mut state, &mut feed, persona(Online, Some(11), 51));
        assert_eq!(suppressed.len(), 2, "identity and event tracking continue under cover");
        assert!(suppressed.iter().all(|&notice| dispatch(&policy, true, notice).is_empty()));
        assert!(receive(&mut state, &mut feed, persona(Online, Some(11), 51)).is_empty(),
            "unlock and a duplicate persona cannot replay the covered delivery");
        assert!(pending.is_empty());

        // No login or roster refresh after unlock: a fresh transition can
        // still notify, and the category popup/sound preferences stay separate.
        policy.rules.insert(online, CategoryNotifRule { play_sound: false, ..both });
        policy.rules.insert(in_game, CategoryNotifRule { show_toast: false, ..both });
        assert!(receive(&mut state, &mut feed, persona(Offline, None, 52)).is_empty());
        let fresh = receive(&mut state, &mut feed, persona(Online, Some(12), 52));
        assert_eq!(fresh.len(), 2);
        assert!(fresh.iter().all(|&notice|
            super::friend_presence_card_current(Some(7), &state, &feed, notice, false)));
        assert!(suppressed.iter().all(|&notice|
            !super::friend_presence_card_current(Some(7), &state, &feed, notice, false)));
        for notice in fresh {
            match notice.kind {
                FriendPresenceKind::Online => assert_eq!(dispatch(&policy, false, notice), [Popup]),
                InGame(app) => {
                    assert_eq!(app, 12);
                    assert_eq!(dispatch(&policy, false, notice), [Sound]);
                }
            }
        }
    }


    #[test]
    fn w41_friend_delivery_is_live_independent_and_preserves_critical_feedback() {
        use client::{Event, Link};
        use model::{Persona, PersonaState, Relationship};
        use super::{FriendPresenceFeed, FriendPresenceKind, NotificationEffect::{Popup, Sound}};
        use crate::bigpicture::system::notif_rules::{CategoryNotifRule, NotificationPolicy, PopupSchedule};

        let mut state = client::State::default();
        let mut feed = FriendPresenceFeed::default();
        let mut receive = |event: Event| {
            state.apply(&event);
            feed.observe(&state, &event, true)
        };
        for event in [
            Event::LoggedIn { steam_id: 7, account: "synthetic".into() },
            Event::LaunchEpoch { owner: 7, epoch: 1 },
            Event::Link(Link::Online),
            Event::Friends(vec![(9, Relationship::Friend)]),
            Event::Personas(vec![Persona {
                steam_id: 9, name: "Fixture".into(), last_logoff: Some(50), ..Default::default()
            }]),
        ] { assert!(receive(event).is_empty()); }
        let incoming = Event::Personas(vec![Persona {
            steam_id: 9, name: "Fixture".into(), state: PersonaState::Online,
            game_app_id: Some(10), last_logoff: Some(50), ..Default::default()
        }]);
        let notices = receive(incoming.clone());
        assert_eq!(notices.len(), 2);
        assert!(receive(incoming).is_empty());

        // Between frames, a switch/cancel can withdraw the live owner
        // without another persona event. Both queued categories retire.
        assert!(notices.iter().all(|&notice| feed.keeps_visible(&state, notice)));
        assert!(notices.iter().all(|&notice|
            !super::friend_presence_card_current(Some(8), &state, &feed, notice, false)));
        let mut queued = notices.clone();
        for (owner, remaining) in [(Some(7), 2), (None, 0), (Some(7), 0)] {
            queued.retain(|&notice| super::friend_presence_card_current(owner, &state, &feed, notice, false));
            assert_eq!(queued.len(), remaining);
        }

        for notice in notices {
            let kind = ToastKind::FriendPresence(notice);
            let mut policy = NotificationPolicy::default();
            let category = notice.kind.category();
            let other = match notice.kind {
                FriendPresenceKind::Online => FriendPresenceKind::InGame(10).category(),
                FriendPresenceKind::InGame(_) => FriendPresenceKind::Online.category(),
            };
            policy.rules.insert(other, CategoryNotifRule { show_toast: false, play_sound: false, show_in_game: false });
            let decision = |rules: &NotificationPolicy, quiet, steam, in_game| {
                let policy = PopupPolicy::from_flags_and_rules(quiet, false, steam, true, in_game, rules);
                notification_effects(policy, kind, audible_notification())
            };
            policy.rules.insert(category, CategoryNotifRule { show_toast: false, play_sound: true, show_in_game: true });
            assert_eq!(decision(&policy, false, true, true), [Sound]); // chat toggle independent
            let muted = crate::bigpicture::nav_sound::PlaybackPolicy { system_muted: true, ..audible_notification() };
            let rule = PopupPolicy::from_flags_and_rules(false, false, true, true, false, &policy);
            assert!(notification_effects(rule, kind, muted).is_empty());
            policy.play_popup_sounds = false;
            assert!(decision(&policy, false, true, true).is_empty());
            policy.play_popup_sounds = true;
            policy.rules.insert(category, CategoryNotifRule { show_toast: true, play_sound: false, show_in_game: false });
            assert_eq!(decision(&policy, false, true, false), [Popup]);
            assert!(decision(&policy, false, true, true).is_empty());
            assert!(decision(&policy, true, true, false).is_empty());
            assert!(decision(&policy, false, false, false).is_empty());
            policy.rules.insert(category, CategoryNotifRule { show_toast: true, play_sound: true, show_in_game: true });
            policy.set_popup_schedule(PopupSchedule::OutsideGames);
            assert!(decision(&policy, false, true, true).is_empty());
            assert_eq!(decision(&policy, false, true, false), [Popup, Sound]);
            let quiet = PopupPolicy::from_flags_and_rules(true, false, false, true, true, &policy);
            assert_eq!(notification_effects(quiet, ToastKind::Feedback, audible_notification()), [Popup]);
            assert!(quiet.screenshots);
        }
    }

    #[test]
    fn w24_download_and_chat_dispatch_independent_popup_and_sound_and_mute() {
        use super::NotificationEffect::{Popup, Sound};
        use crate::bigpicture::system::notif_rules::{CategoryNotifRule, NotificationCategory as Category, NotificationPolicy};
        for (category, kind) in [(Category::DownloadComplete, ToastKind::DownloadComplete),
                                  (Category::ChatMessage, ToastKind::Chat)] {
            for show_toast in [false, true] {
                for play_sound in [false, true] {
                    let mut rules = NotificationPolicy::default();
                    // Other categories may be audible; this event must not
                    // borrow their sound (especially achievement or invite).
                    for other in rules.rules.values_mut() { other.play_sound = true; }
                    rules.rules.insert(category, CategoryNotifRule { show_toast, play_sound, show_in_game: false });
                    let policy = |rules: &NotificationPolicy, quiet, chat, steam, game| {
                        PopupPolicy::from_flags_and_rules(quiet, chat, steam, false, game, rules)
                    };
                    let live = policy(&rules, false, true, true, false);
                    let expected: Vec<_> = [show_toast.then_some(Popup), play_sound.then_some(Sound)]
                        .into_iter().flatten().collect();
                    assert_eq!(notification_effects(live, kind, audible_notification()), expected);
                    // The unchanged failed-download route is a Feedback toast,
                    // never the successful DownloadComplete cue.
                    assert_eq!(notification_effects(live, ToastKind::Feedback, audible_notification()), [Popup]);
                    for blocked in [
                        crate::bigpicture::nav_sound::PlaybackPolicy { ui_nav_sounds: false, ..audible_notification() },
                        crate::bigpicture::nav_sound::PlaybackPolicy { do_not_disturb: true, ..audible_notification() },
                        crate::bigpicture::nav_sound::PlaybackPolicy { system_muted: true, ..audible_notification() },
                        crate::bigpicture::nav_sound::PlaybackPolicy { volume_percent: Some(0), ..audible_notification() },
                    ] {
                        assert_eq!(notification_effects(live, kind, blocked), show_toast.then_some(Popup).into_iter().collect::<Vec<_>>());
                    }
                    assert!(notification_effects(policy(&rules, true, true, true, false), kind, audible_notification()).is_empty());
                    assert!(notification_effects(policy(&rules, false, true, true, true), kind, audible_notification()).is_empty());
                    // The shared Steam master denies audio for both; direct
                    // chat keeps its existing popup permission independently.
                    assert!(!notification_effects(policy(&rules, false, true, false, false), kind, audible_notification()).contains(&Sound));
                    if matches!(kind, ToastKind::Chat) {
                        assert!(notification_effects(policy(&rules, false, false, true, false), kind, audible_notification()).is_empty());
                        assert!(!live.allows_sound(ToastKind::Steam(13, 7)));
                    }
                    rules.rules.get_mut(&category).unwrap().show_in_game = true;
                    assert_eq!(notification_effects(policy(&rules, false, true, true, true), kind, audible_notification()), expected);
                    rules.auto_dnd_in_game = true;
                    assert!(notification_effects(policy(&rules, false, true, true, true), kind, audible_notification()).is_empty());
                    rules.do_not_disturb = true;
                    assert!(notification_effects(policy(&rules, false, true, true, false), kind, audible_notification()).is_empty());
                    rules.do_not_disturb = false;
                    rules.play_popup_sounds = false;
                    assert_eq!(notification_effects(policy(&rules, false, true, true, false), kind, audible_notification()),
                               show_toast.then_some(Popup).into_iter().collect::<Vec<_>>());
                }
            }
        }
    }

    #[test]
    fn w24_direct_sound_requires_new_nonself_closed_chat_and_only_live_event() {
        use super::{direct_message_count, new_direct_message, NotificationEffect::Sound};
        use crate::bigpicture::system::notif_rules::{CategoryNotifRule, NotificationCategory::ChatMessage, NotificationPolicy};
        use client::Event;
        let mut rules = NotificationPolicy::default();
        rules.rules.insert(ChatMessage, CategoryNotifRule { show_toast: false, play_sound: true, show_in_game: true });
        let policy = PopupPolicy::from_flags_and_rules(false, true, true, true, false, &rules);
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 11, account: "synthetic".into() });
        let msg = |from, time, label: &str| model::ChatMessage {
            friend: 12, from, time, text: label.into(), invite: None, group_invite: None, media: vec![],
        };
        let direct = Event::Message(msg(12, 10, "one"));
        let mut consume = |event: &Event, open| {
            let before = direct_message_count(&state, event);
            state.apply(event);
            if new_direct_message(&state, event, before, open) {
                notification_effects(policy, ToastKind::Chat, audible_notification())
            } else {
                Vec::new()
            }
        };
        assert_eq!(consume(&direct, false), [Sound]);  // no toast/preview callback
        assert!(consume(&direct, false).is_empty());   // exact replay
        assert!(consume(&Event::Message(msg(12, 12, "one")), false).is_empty()); // client echo
        assert!(consume(&Event::Message(msg(11, 20, "self")), false).is_empty());
        let open = Event::Message(msg(12, 21, "open"));
        assert!(consume(&open, true).is_empty());
        assert!(consume(&open, false).is_empty()); // closing the conversation cannot replay it
        let group = Event::GroupMessage(model::GroupMessage {
            group_id: 3, chat_id: 4, from: 12, text: "group".into(), time: 22,
            ordinal: 1, invite: None, group_invite: None, deleted: false,
            server_msg: None, reactions: vec![], mentioned_me: true, media: vec![],
        });
        assert!(consume(&group, false).is_empty());
        let inbox = Event::NotificationsArrived(vec![model::Notification { id: 8, kind: 13, ..Default::default() }]);
        assert!(consume(&inbox, false).is_empty());
        assert!(!policy.allows_sound(ToastKind::Steam(13, 8)));
        assert!(consume(&Event::History { friend: 12, messages: vec![msg(12, 23, "history")] }, false).is_empty());
        assert_eq!(consume(&Event::Message(msg(12, 24, "new")), false), [Sound]);
    }


    fn w32_group_fixture(owner: model::SteamId) -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: owner, account: "synthetic".into() });
        // Publish the authenticated actor epoch through the real reducer:
        // merely assigning launch_epoch leaves the private inbox witness unarmed.
        state.apply(&client::Event::LaunchEpoch { owner, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        state.connection_attempt = Some(1);
        state.apply(&client::Event::ChatGroups(vec![model::ChatGroup {
            id: 100, name: "Synthetic group".into(), default_chat_id: 10,
            desktop_notification_level: 4,
            rooms: vec![
                model::ChatRoomChannel { id: 10, name: "first".into(), ..Default::default() },
                model::ChatRoomChannel { id: 11, name: "second".into(), ..Default::default() },
            ],
            ..Default::default()
        }]));
        state
    }

    fn w32_group_message(from: model::SteamId, room: model::ChatRoomId, time: u64, ordinal: u32) -> client::Event {
        client::Event::GroupMessage(model::GroupMessage {
            group_id: 100, chat_id: room, from, time, ordinal, text: "same synthetic payload".into(),
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        })
    }

    fn w32_consume_group(state: &mut client::State, event: &client::Event, policy: PopupPolicy,
        open_main: bool, open_friends: bool) -> bool {
        let before = super::group_message_count(state, event);
        state.apply(event);
        super::new_group_message(state, event, before, open_main, open_friends, false)
            .is_some_and(|notice| policy.allows(ToastKind::GroupChat(notice)))
    }


    #[test]
    fn w52_chat_notice_receipt_exact_room_and_accepted_post_state() {
        use super::{VisibleChatReceipt, VisibleChatTarget as Target};
        let owner = 76561197960265729;
        let peer = owner + 1;
        let mut state = w32_group_fixture(owner);
        state.connection_attempt = None; // normal authenticated reducer state
        state.connection_attempt_floor = 1;
        {
            let g = state.chat_groups.get_mut(&100).unwrap();
            g.my_rank = 20;
            g.my_role_ids = vec![1];
            g.role_actions = vec![model::ChatRoleActions {
                role_id: 1, can_chat: true, can_view_history: true, ..Default::default()
            }];
            g.time_joined = 7;
        }
        let a = Target::Group(100, 10);
        let b = Target::Group(100, 11);
        state.group_messages.insert((100, 10), Vec::new());
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = egui::ViewportId::ROOT;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
        let mut raw = egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() };
        raw.viewports.insert(viewport, egui::ViewportInfo { focused: Some(true), minimized: Some(false), ..Default::default() });
        let mut proof = None;
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(300.0, 160.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 0.0, egui::Color32::DARK_GRAY);
            proof = VisibleChatReceipt::painted(&state, a, ui, rect, 5);
            assert!(VisibleChatReceipt::painted(&state, a, ui, rect.translate(egui::vec2(9000.0, 0.0)), 5).is_none());
            // Room B's catalogue selection is not a painted, loaded feed.
            assert!(VisibleChatReceipt::painted(&state, b, ui, rect, 5).is_none());
        });
        textures.finish(&mut out);
        let proof = proof.expect("actual synthetic visible feed");
        assert!(proof.current(&state, a, &ctx, viewport, 5));
        assert!(!proof.current(&state, b, &ctx, viewport, 5));
        assert!(!proof.current(&state, a, &ctx, viewport, 6));
        let room_b = w32_group_message(peer, 11, 31, 1);
        let before = super::group_message_count(&state, &room_b);
        state.apply(&room_b);
        assert!(super::new_group_message(&state, &room_b, before,
            proof.current(&state, b, &ctx, viewport, 5), false, false).is_some());
        let room_a = w32_group_message(peer, 10, 32, 1);
        let before = super::group_message_count(&state, &room_a);
        state.apply(&room_a);
        assert!(super::new_group_message(&state, &room_a, before,
            proof.current(&state, a, &ctx, viewport, 5), false, false).is_none());
        // Exact role, join generation and connection are rechecked even
        // before the next draw; no stale notification suppression.
        state.chat_groups.get_mut(&100).unwrap().role_actions[0].can_view_history = false;
        assert!(!proof.current(&state, a, &ctx, viewport, 5));
        state.chat_groups.get_mut(&100).unwrap().role_actions[0].can_view_history = true;
        state.chat_groups.get_mut(&100).unwrap().time_joined = 8;
        assert!(!proof.current(&state, a, &ctx, viewport, 5));
        state.chat_groups.get_mut(&100).unwrap().time_joined = 7;
        state.connection_attempt = Some(2);
        assert!(!proof.current(&state, a, &ctx, viewport, 5));
        state.connection_attempt = None;
        state.connection_attempt_floor = 2;
        assert!(!proof.current(&state, a, &ctx, viewport, 5));
        state.connection_attempt_floor = 1;
        state.launch_epoch += 1;
        assert!(!proof.current(&state, a, &ctx, viewport, 5));
        state.launch_epoch -= 1;
        raw.viewports.insert(viewport, egui::ViewportInfo { focused: Some(true), minimized: Some(true), ..Default::default() });
        let mut out = ctx.run_ui(raw, |ui| {
            assert!(!proof.current(&state, a, ui.ctx(), viewport, 5));
            assert!(VisibleChatReceipt::painted(&state, a, ui, screen, 5).is_none());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_room_and_direct_channels_dispatch_independently() {
        use super::{group_message_count, new_group_message, NotificationEffect::{Popup, Sound}};
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, NotificationCategory::{ChatMessage, ChatRoomMessage}, NotificationPolicy,
        };
        let mut state = w32_group_fixture(7);
        let event = w32_group_message(8, 10, 30, 1);
        let before = group_message_count(&state, &event);
        state.apply(&event);
        let notice = new_group_message(&state, &event, before, false, false, false).unwrap();
        for mask in 0..(1u16 << 12) {
            let on = |n: u32| mask & (1u16 << n) != 0;
            let mut rules = NotificationPolicy {
                play_popup_sounds: on(7), auto_dnd_in_game: on(11), ..Default::default()
            };
            rules.rules.insert(ChatMessage, CategoryNotifRule {
                show_toast: on(0), play_sound: on(1), show_in_game: on(9),
            });
            rules.rules.insert(ChatRoomMessage, CategoryNotifRule {
                show_toast: on(2), play_sound: on(3), show_in_game: on(10),
            });
            let mut playback = audible_notification();
            playback.system_muted = on(8);
            for in_game in [false, true] {
                let policy = PopupPolicy::from_flags_and_rules(on(6), on(4), on(5), false, in_game, &rules);
                let chat = on(4) && !on(6) && !(on(11) && in_game);
                for (kind, row, gameplay) in [
                    (ToastKind::Chat, 0, 9), (ToastKind::GroupChat(notice), 2, 10),
                ] {
                    let eligible = chat && (!in_game || on(gameplay));
                    let popup = eligible && on(row);
                    let sound = eligible && on(row + 1) && on(5) && on(7);
                    let want: Vec<_> = [popup.then_some(Popup), (sound && !on(8)).then_some(Sound)]
                        .into_iter().flatten().collect();
                    assert_eq!(notification_effects(policy, kind, playback), want);
                }
                assert!(!policy.allows_sound(ToastKind::Steam(13, 8)));
            }
        }
    }

    #[test]
    fn w52_room_notice_does_not_replay_and_retires_on_privacy_or_authority_loss() {
        use super::{group_message_count, new_group_message, NotificationEffect::Sound};
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, NotificationCategory::ChatRoomMessage, NotificationPolicy,
        };
        let mut state = w32_group_fixture(7);
        let mut rules = NotificationPolicy::default();
        rules.rules.insert(ChatRoomMessage, CategoryNotifRule {
            show_toast: false, play_sound: true, show_in_game: true,
        });
        let sound_only = PopupPolicy::from_flags_and_rules(false, true, true, true, false, &rules);
        let event = w32_group_message(8, 10, 30, 1);
        let apply = |state: &mut client::State, event: &client::Event, covered| {
            let before = group_message_count(state, event);
            state.apply(event);
            new_group_message(state, event, before, false, false, covered)
        };
        let notice = apply(&mut state, &event, false).unwrap();
        let kind = ToastKind::GroupChat(notice);
        assert_eq!(notification_effects(sound_only, kind, audible_notification()), [Sound]);
        assert!(apply(&mut state, &event, false).is_none());
        let under_pin = w32_group_message(8, 10, 30, 2);
        assert!(apply(&mut state, &under_pin, true).is_none());
        assert!(apply(&mut state, &under_pin, false).is_none(), "uncovering cannot replay a cue");

        let redacted = Toast::preview(kind, 0.0, true, || panic!("private room contents must not be constructed"));
        assert_eq!(redacted.display_parts(false), (i18n::tr_dyn("New chat messages"), String::new()));
        let visible = Toast::preview(kind, 0.0, false, || ("synthetic room".into(), "synthetic text".into()));
        let audible_and_visible = PopupPolicy::new(false, true, true);
        assert!(visible.keep(audible_and_visible, false));
        assert!(!visible.keep(audible_and_visible, true));

        let next = w32_group_message(8, 10, 31, 1);
        let old = group_message_count(&state, &next);
        state.connection_attempt = Some(2);
        state.launch_epoch = 2;
        state.apply(&next);
        assert!(!notice.current(&state));
        assert!(new_group_message(&state, &next, old, false, false, false).is_none());
        let current = w32_group_message(8, 10, 31, 2);
        let fresh = apply(&mut state, &current, false).unwrap();
        assert!(fresh.current(&state));
        state.apply(&client::Event::GroupMessageDeleted { group_id: 100, chat_id: 10, messages: vec![(31, 2)] });
        assert!(!fresh.current(&state));

        let another = w32_group_message(8, 10, 32, 1);
        let fresh = apply(&mut state, &another, false).unwrap();
        state.chat_groups.get_mut(&100).unwrap().channel_mut(10).unwrap().unread_muted = true;
        assert!(!fresh.current(&state));
        state.chat_groups.get_mut(&100).unwrap().channel_mut(10).unwrap().unread_muted = false;
        state.group_text_roster.get_mut(&100).unwrap().remove(&10);
        assert!(!fresh.current(&state));
    }

    #[test]
    fn w32_group_toast_uses_only_applied_room_insertions_not_text_dedup_or_self_echo() {
        let mut state = w32_group_fixture(7);
        let policy = PopupPolicy::new(false, true, true);
        let a = w32_group_message(8, 10, 30, 1);
        let b = w32_group_message(8, 10, 30, 2);
        let late = w32_group_message(8, 10, 29, 1);
        // Two genuine same-second messages with identical text, separate room,
        // and an out-of-order genuine insertion must be State's decision.
        assert!(w32_consume_group(&mut state, &a, policy, false, false));
        assert!(w32_consume_group(&mut state, &b, policy, false, false));
        assert!(w32_consume_group(&mut state, &late, policy, false, false));
        for repeated in [&b, &a, &late] {
            assert!(!w32_consume_group(&mut state, repeated, policy, false, false));
        }
        let room_b = w32_group_message(8, 11, 30, 1);
        assert!(w32_consume_group(&mut state, &room_b, policy, false, false));
        let wrong_room_receipt = super::group_message_count(&state, &room_b);
        let next = w32_group_message(8, 10, 30, 3);
        state.apply(&next);
        assert!(super::new_group_message(&state, &next, wrong_room_receipt, false, false, false).is_none());
        // Echoes may have different zero/nonzero ordinals; neither self send
        // nor its later callback is a peer popup.
        assert!(!w32_consume_group(&mut state, &w32_group_message(7, 10, 32, 0), policy, false, false));
        assert!(!w32_consume_group(&mut state, &w32_group_message(7, 10, 34, 1), policy, false, false));
        let unknown = w32_group_message(8, 99, 35, 1);
        assert!(!w32_consume_group(&mut state, &unknown, policy, false, false));
        let mut system = w32_group_message(8, 10, 36, 1);
        if let client::Event::GroupMessage(m) = &mut system {
            m.server_msg = Some(model::GroupServerMessage { kind: 1, string_param: "fixture".into(), account_id_param: 8 });
        }
        assert!(!w32_consume_group(&mut state, &system, policy, false, false));
        let mut deleted = w32_group_message(8, 10, 37, 1);
        if let client::Event::GroupMessage(m) = &mut deleted { m.deleted = true; }
        assert!(!w32_consume_group(&mut state, &deleted, policy, false, false));
        let history = client::Event::GroupHistory { group_id: 100, chat_id: 10, prepend: false, more: false,
            messages: vec![match w32_group_message(8, 10, 38, 1) {
                client::Event::GroupMessage(m) => m, _ => unreachable!(),
            }] };
        assert!(!w32_consume_group(&mut state, &history, policy, false, false));
    }

    #[test]
    fn w32_group_toast_preserves_muted_rooms_mentions_open_windows_privacy_and_account_scope() {
        let mut state = w32_group_fixture(7);
        let policy = PopupPolicy::new(false, true, true);
        assert!(!w32_consume_group(&mut state, &w32_group_message(8, 10, 1, 1), policy, true, false));
        assert!(!w32_consume_group(&mut state, &w32_group_message(8, 10, 2, 1), policy, false, true));
        state.chat_groups.get_mut(&100).unwrap().unread_muted = true;
        assert!(!w32_consume_group(&mut state, &w32_group_message(8, 10, 3, 1), policy, false, false));
        let g = state.chat_groups.get_mut(&100).unwrap();
        g.unread_muted = false;
        g.channel_mut(10).unwrap().unread_muted = true;
        assert!(!w32_consume_group(&mut state, &w32_group_message(8, 10, 4, 1), policy, false, false));
        assert!(w32_consume_group(&mut state, &w32_group_message(8, 11, 4, 1), policy, false, false));
        let g = state.chat_groups.get_mut(&100).unwrap();
        g.channel_mut(10).unwrap().unread_muted = false;
        g.desktop_notification_level = 0; // named saved group, only mentions
        assert!(!w32_consume_group(&mut state, &w32_group_message(8, 10, 5, 1), policy, false, false));
        let mut mention = w32_group_message(8, 10, 6, 1);
        if let client::Event::GroupMessage(m) = &mut mention { m.mentioned_me = true; }
        let mut private = policy;
        private.hide_chat_previews = true;
        assert!(w32_consume_group(&mut state, &mention, private, false, false));
        let toast = Toast::preview(ToastKind::Chat, 0.0, private.hide_chat_previews, || {
            panic!("private policy must not even construct details")
        });
        assert!(toast.body.is_empty());
        assert!(!w32_consume_group(&mut state, &mention, policy, false, false),
            "closing or unmuting does not replay an already inserted message");
        // An old user's receipt never authorizes the same numeric group and
        // room of another account, and an unauthenticated state cannot toast.
        let next = w32_group_message(8, 10, 7, 1);
        let retired = super::group_message_count(&state, &next);
        let mut other = w32_group_fixture(9);
        other.apply(&next);
        assert!(super::new_group_message(&other, &next, retired, false, false, false).is_none());
        assert!(w32_consume_group(&mut other, &w32_group_message(8, 10, 8, 1), policy, false, false));
        other.apply(&client::Event::LoggedOut { reason: "fixture".into() });
        assert!(super::notification_owner(&other).is_none());
        assert!(!w32_consume_group(&mut other, &w32_group_message(8, 10, 9, 1), policy, false, false));
    }

    #[test]
    fn w46_controller_toast_and_cue_are_independent_under_live_local_policy() {
        use crate::bigpicture::system::notif_rules::{CategoryNotifRule, ControllerNoticeKind, NotificationCategory, NotificationPolicy};
        use super::{NotificationEffect::{Popup, Sound}, PopupPolicy, ToastKind};
        let base = std::time::Instant::now();
        let sample = |at, devices| client::pads::PadInventorySnapshot { valid: true, sampled_at: Some(at), devices };
        let pad = |generation| client::pads::PadInventoryEntry { instance_generation: generation,
            connection: client::pads::ConnectionKind::Wireless, battery_percent: Some(50) };
        let mut feed = crate::bigpicture::system::notif_rules::ControllerNoticeFeed::new(base);
        let first = base + std::time::Duration::from_millis(1);
        feed.observe(&sample(first, vec![]), first);
        let second = first + std::time::Duration::from_millis(1);
        feed.observe(&sample(second, vec![pad(7)]), second);
        let notice = feed.take_pending(second).pop().unwrap();
        assert_eq!(notice.kind, ControllerNoticeKind::Connected);
        let kind = ToastKind::Controller(notice);
        let mut rules = NotificationPolicy::default();
        for popup in [false, true] {
            for sound in [false, true] {
                rules.rules.insert(NotificationCategory::ControllerConnected,
                    CategoryNotifRule { show_toast: popup, play_sound: sound, show_in_game: true });
                let policy = PopupPolicy::from_flags_and_rules(false, false, true, false, false, &rules);
                let expected: Vec<_> = [popup.then_some(Popup), sound.then_some(Sound)].into_iter().flatten().collect();
                assert_eq!(notification_effects(policy, kind, audible_notification()), expected);
                let muted = crate::bigpicture::nav_sound::PlaybackPolicy { system_muted: true, ..audible_notification() };
                assert_eq!(notification_effects(policy, kind, muted), popup.then_some(Popup).into_iter().collect::<Vec<_>>());
                let master_off = PopupPolicy::from_flags_and_rules(false, true, false, false, false, &rules);
                let quiet = PopupPolicy::from_flags_and_rules(true, true, true, false, false, &rules);
                assert!(notification_effects(master_off, kind, audible_notification()).is_empty());
                assert!(notification_effects(quiet, kind, audible_notification()).is_empty());
            }
        }
    }

    #[test]
    fn m30m_native_controller_dispatch_intersects_sampled_and_live_policy() {
        use std::time::{Duration, Instant};
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, ControllerNoticeFeed, ControllerNoticeKind, NotificationCategory, NotificationPolicy,
        };
        use super::{NotificationEffect::{Popup, Sound}, PopupPolicy, ToastKind};
        let now = Instant::now();
        let mut feed = ControllerNoticeFeed::new(now);
        for (ms, pct) in [(1, 80), (2, 15)] {
            let at = now + Duration::from_millis(ms);
            feed.observe(&client::pads::PadInventorySnapshot {
                valid: true, sampled_at: Some(at), devices: vec![client::pads::PadInventoryEntry {
                    instance_generation: 7, connection: client::pads::ConnectionKind::Wireless,
                    battery_percent: Some(pct),
                }],
            }, at);
        }
        let notice = feed.take_pending(now + Duration::from_millis(2)).pop().unwrap();
        assert_eq!(notice.kind, ControllerNoticeKind::LowBattery);
        let kind = ToastKind::Controller(notice);
        let mut rules = NotificationPolicy::default();
        rules.play_popup_sounds = true;
        for (popup, sound, while_playing, quiet, sampled, expected) in [
            (true, true, true, false, (true, true), vec![Popup, Sound]),
            (true, false, true, false, (true, true), vec![Popup]),
            (false, true, true, false, (true, true), vec![Sound]),
            (true, true, false, false, (true, true), vec![]),
            (true, true, true, true, (true, true), vec![]),
            (true, true, true, false, (false, true), vec![Sound]),
            (true, true, true, false, (true, false), vec![Popup]),
            (true, true, true, false, (false, false), vec![]),
        ] {
            rules.rules.insert(NotificationCategory::ControllerLowBattery,
                CategoryNotifRule { show_toast: popup, play_sound: sound, show_in_game: while_playing });
            let policy = PopupPolicy::from_flags_and_rules(quiet, false, true, false, true, &rules);
            let mut observed = Vec::new();
            policy.dispatch_controller_notification(notice, Some(sampled), audible_notification(),
                |effect| observed.push(effect));
            assert_eq!(observed, expected);
            assert_eq!(policy.allows(kind), popup && while_playing && !quiet,
                "existing popup policy removes active cards, irrespective of their sampled channel");
        }
    }

    #[test]
    fn w52_voice_toast_fifo_deltas_follow_each_authorized_ticket_not_peer_or_session() {
        use crate::bigpicture::steam_ui::{voice_toast_projection, VoiceNoticeKey};
        use crate::bigpicture::system::notif_rules::NotificationPolicy;
        use model::voice::{VoiceEvent, VoiceInviteTicket, VoiceSessionScope, VoiceState};
        let mut state=client::State::default();
        let session=VoiceSessionScope {account:7,epoch:11};
        state.apply(&Event::LoggedIn {steam_id:session.account,account:"synthetic".into()});
        state.link=client::Link::Online;
        state.apply(&Event::VoiceSessionScope(Some(session)));
        let friends=|| Event::Friends(vec![(8,model::Relationship::Friend),(9,model::Relationship::Friend),
            (10,model::Relationship::Friend)]);
        state.apply(&friends());
        let ticket=|peer,voice_chat,generation| VoiceInviteTicket {session,peer,voice_chat,generation};
        let a=ticket(8,100,1);
        let b=ticket(9,101,2);
        let replacement=ticket(8,102,3);
        let key=VoiceNoticeKey::IncomingTicket;
        let update=|tickets:Vec<VoiceInviteTicket>| Event::Voice(VoiceEvent::State(VoiceState {
            incoming:vec![8,9,10], incoming_tickets:tickets, ..Default::default()
        }));
        let rules=NotificationPolicy::default();
        let allowed=PopupPolicy::from_flags_and_rules(false,true,true,false,false,&rules);
        let quiet=PopupPolicy::from_flags_and_rules(true,true,true,false,false,&rules);
        assert!(allowed.allows(ToastKind::Voice(key(a))));
        assert!(!allowed.allows_sound(ToastKind::Voice(key(a))));
        let mut cards=Vec::<Toast>::new();
        let step=|state:&mut client::State,cards:&mut Vec<Toast>,event:&Event,now:f64,policy:PopupPolicy| {
            let before=voice_toast_projection(state);
            state.apply(event);
            let after=voice_toast_projection(state);
            super::retain_current_voice_toasts(cards,&after);
            let keys=super::new_voice_toasts(&before,&after,policy,super::notification_owner(state).is_some(),event)
                .collect::<Vec<_>>();
            for &notice in &keys {
                cards.push(Toast::preview(ToastKind::Voice(notice),now,false,
                    || (i18n::tr_dyn(notice.label()),String::new())));
            }
            keys
        };
        let current=|cards:&[Toast]| cards.iter().filter_map(|card| match card.kind {
            ToastKind::Voice(notice)=>Some(notice), _=>None,
        }).collect::<Vec<_>>();
        let invalid=[
            VoiceInviteTicket {session:VoiceSessionScope {epoch:10,..session},..a},
            VoiceInviteTicket {peer:10,voice_chat:0,..a},
            VoiceInviteTicket {peer:10,generation:0,..a},
            VoiceInviteTicket {peer:12,..a},
        ];
        assert!(step(&mut state,&mut cards,&update(invalid.to_vec()),0.0,allowed).is_empty());
        assert!(cards.is_empty(),"roster peers or invalid actor tickets are not incoming notices");
        assert_eq!(step(&mut state,&mut cards,&update(vec![a,a]),1.0,allowed),[key(a)]);
        assert_eq!(step(&mut state,&mut cards,&update(vec![a,b,b]),2.0,allowed),[key(b)]);
        assert_eq!(current(&cards),[key(a),key(b)]);
        assert!(step(&mut state,&mut cards,&update(vec![b,a]),3.0,allowed).is_empty());
        assert_eq!(current(&cards),[key(a),key(b)],"reorder/repeat cannot create a card");
        assert_eq!(step(&mut state,&mut cards,&update(vec![b,replacement]),4.0,allowed),[key(replacement)]);
        assert_eq!(current(&cards),[key(b),key(replacement)],"same friend new ticket retires only the old invitation");
        assert!(cards.iter().all(|card| card.title==i18n::tr_dyn("Incoming voice call") && card.body.is_empty()));
        let revoke=Event::Friends(vec![(8,model::Relationship::Friend),(10,model::Relationship::Friend)]);
        assert!(step(&mut state,&mut cards,&revoke,4.1,allowed).is_empty());
        assert_eq!(current(&cards),[key(replacement)],"current relationship loss retires B before paint");
        assert!(step(&mut state,&mut cards,&friends(),4.2,allowed).is_empty(),
            "roster restoration alone cannot announce a cached invitation");
        assert!(step(&mut state,&mut cards,&update(vec![b,replacement]),4.3,allowed).is_empty());
        cards.retain(|card|card.until>9.0);
        assert!(cards.is_empty(),"real five-second display expiry");
        assert!(step(&mut state,&mut cards,&update(vec![b,replacement]),9.1,allowed).is_empty(),
            "an expired card cannot become a new invitation");
        let c=ticket(10,103,4);
        assert!(step(&mut state,&mut cards,&update(vec![c]),9.2,quiet).is_empty());
        assert!(step(&mut state,&mut cards,&update(vec![c]),9.3,allowed).is_empty(),
            "lifting the existing popup policy must not replay a suppressed invitation");

        let next=VoiceSessionScope {epoch:12,..session};
        assert!(step(&mut state,&mut cards,&Event::VoiceSessionScope(Some(next)),10.0,allowed).is_empty());
        assert!(step(&mut state,&mut cards,&update(vec![a,b,c]),10.1,allowed).is_empty(),"old login tickets cannot return");
        let next_a=VoiceInviteTicket {session:next,..a};
        assert_eq!(step(&mut state,&mut cards,&update(vec![next_a]),10.2,allowed),[key(next_a)]);
        assert_eq!(current(&cards),[key(next_a)]);
        assert!(step(&mut state,&mut cards,&Event::LoggedIn {steam_id:7,account:"synthetic".into()},11.0,allowed).is_empty());
        assert!(cards.is_empty(),"same-account relogin retires all prior ticket cards immediately");
        assert!(step(&mut state,&mut cards,&update(vec![next_a]),11.1,allowed).is_empty());
        assert!(cards.is_empty());
        state.apply(&Event::LoggedIn {steam_id:77,account:"synthetic-other".into()});
        state.link=client::Link::Online;
        state.apply(&Event::VoiceSessionScope(Some(VoiceSessionScope {account:77,epoch:3})));
        state.apply(&friends());
        assert!(step(&mut state,&mut cards,&update(vec![a,next_a]),12.0,allowed).is_empty());
        assert!(cards.is_empty(),"another account cannot borrow an old voice notice");
    }

    #[test]
    fn w32_fifo_notification_policy_follows_actual_playing_overlay_and_pre_inbox() {
        use crate::bigpicture::system::notif_rules::NotificationPolicy;
        use crate::bigpicture::steam_ui::VoiceNoticeKey;
        let mut rules = NotificationPolicy::default();
        rules.auto_dnd_in_game = true;
        let mut state = w32_group_fixture(7);
        let compute = |state: &client::State, overlay| super::notification_policy_for_state(
            state, overlay, false, true, true, false, &rules);
        let voice = ToastKind::Voice(VoiceNoticeKey::IncomingTicket(model::voice::VoiceInviteTicket {
            session: model::voice::VoiceSessionScope { account: 7, epoch: 1 },
            peer: 8, voice_chat: 9, generation: 1,
        }));
        let old = model::Notification { id: 21, kind: 5, ..Default::default() };
        let fresh = model::Notification { id: 22, kind: 5, ..Default::default() };
        // w32_group_fixture already owns a real online, nonzero login epoch.
        // The authenticated reducer now rejects legacy unstamped snapshots
        // for that scope. Use the actor's live-ticket, ordered snapshot form.
        let ticket = std::sync::Arc::new(());
        let snapshot = |owner, login_epoch, refresh, ticket: &std::sync::Arc<()>, items: Vec<model::Notification>| {
            client::Event::NotificationSnapshot {
                owner, login_epoch, refresh, ticket: std::sync::Arc::downgrade(ticket),
                data: model::Notifications { unread: items.len() as u32, items, ..Default::default() },
            }
        };
        state.apply(&client::Event::Notifications(model::Notifications {
            unread: 1, items: vec![old.clone()], ..Default::default()
        }));
        assert!(!state.has_notification(old.id), "legacy payload cannot replace the authenticated inbox");
        assert!(state.online() && state.launch_epoch == 1);
        let retired_before_first = {
            let stale_ticket = std::sync::Arc::new(());
            snapshot(7, 1, 1, &stale_ticket, vec![old.clone()])
        }; // The actor's last strong ticket has gone away.
        state.apply(&retired_before_first);
        assert!(!state.has_notification(old.id) && !state.notification_live());
        assert_eq!(state.notification_refresh, 0);
        state.apply(&snapshot(7, 1, 1, &ticket, vec![old.clone()]));
        assert!(state.has_notification(old.id), "first genuine inbox snapshot must be installed");
        assert!(state.notification_live());
        assert_eq!(state.notification_refresh, 1);
        assert!(!state.has_notification(fresh.id));
        let arrive = [old, fresh];
        let before_start = compute(&state, false);
        assert!(before_start.allows(voice) && before_start.achievements);
        assert!(before_start.steam);

        // One FIFO, no UI repaint between events. State transitions are real
        // reducers, and model the actual overlay ownership at each event.
        state.apply(&client::Event::GameStarted { app_id: 7 });
        let started = compute(&state, true);
        assert!(!started.steam && !started.allows(voice) && !started.achievements);
        let paused = w32_group_message(8, 10, 10, 1);
        let before_group = super::group_message_count(&state, &paused).expect("joined readable current room");
        assert!(!w32_consume_group(&mut state, &paused, started, false, false));
        let suppressed = super::group_message_count(&state, &paused).expect("same current room");
        assert_eq!(suppressed.scope, before_group.scope);
        assert_eq!(suppressed.count, before_group.count + 1, "DND suppresses the popup, not insertion");
        assert!(super::unseen_notification_previews(&arrive, &state, started, &[], 0.0).next().is_none());
        state.apply(&client::Event::GameStopped { app_id: 99 });
        assert!(state.playing.is_some());
        assert!(!compute(&state, true).steam);

        state.apply(&client::Event::GameStopped { app_id: 7 });
        assert!(state.playing.is_none());
        assert!(!compute(&state, true).steam, "a still-live overlay must keep DND");
        // The matching production overlay retirement precedes the next event.
        let stopped = compute(&state, false);
        assert!(stopped.steam && stopped.allows(voice) && stopped.achievements);
        assert!(!w32_consume_group(&mut state, &paused, stopped, false, false),
            "DND-suppressed insertion cannot be replayed on game exit");
        assert_eq!(super::group_message_count(&state, &paused), Some(suppressed));
        assert!(w32_consume_group(&mut state, &w32_group_message(8, 10, 11, 1), stopped, false, false));
        // A foreign owner, old epoch or repeated refresh is not new inbox
        // history and cannot prematurely make the new arrival look seen.
        for stale in [snapshot(8, 1, 2, &ticket, arrive.to_vec()), snapshot(7, 99, 2, &ticket, arrive.to_vec()),
            snapshot(7, 1, 1, &ticket, arrive.to_vec())] {
            state.apply(&stale);
            assert!(state.has_notification(21));
            assert!(!state.has_notification(22));
            assert_eq!(state.notification_refresh, 1);
        }
        // The actor replaces its capability on a new successful refresh.
        // Even the next sequence from a retired ticket cannot update history.
        let retired = snapshot(7, 1, 2, &ticket, arrive.to_vec());
        drop(ticket);
        assert!(!state.notification_live());
        state.apply(&retired);
        assert!(state.has_notification(21) && !state.has_notification(22));
        assert_eq!(state.notification_refresh, 1);
        assert_eq!(super::unseen_notification_previews(&arrive, &state, stopped, &[], 0.0)
            .map(|n| n.id).collect::<Vec<_>>(), [22]);
        state.apply(&client::Event::NotificationsArrived(arrive.to_vec()));
        assert!(state.has_notification(21) && !state.has_notification(22),
            "arrival is not an authoritative inbox refresh");
        // Once the inbox updates, the very same arrived record isn't unseen.
        let fresh_ticket = std::sync::Arc::new(());
        state.apply(&snapshot(7, 1, 2, &fresh_ticket, arrive.to_vec()));
        assert!(state.has_notification(21) && state.has_notification(22));
        assert!(state.notification_live());
        assert_eq!(state.notification_refresh, 2);
        assert!(super::unseen_notification_previews(&arrive, &state, stopped, &[], 0.0).next().is_none());
        state.apply(&client::Event::GameStarted { app_id: 8 });
        let restarted = compute(&state, false);
        assert!(!restarted.steam && !restarted.allows(voice) && !restarted.achievements);
    }

    #[test]
    fn critical_banner_consumes_only_cancel_and_never_rearms_in_the_same_cycle() {
        use crate::bigpicture::input::Press;
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction, BatteryAlertLevel, BatteryGuard,
        };
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let deadline = now + Duration::from_secs(15);

        for (presses, mut escape) in [(vec![Press::A], false), (vec![Press::B], false),
                                     (vec![], true), (vec![Press::B, Press::A], true)] {
            let mut guard = BatteryGuard::default();
            assert_eq!(guard.update(now, Some(5), true),
                       BatteryAlertAction::Toast(BatteryAlertLevel::Critical5));
            assert_eq!(guard.update(now, Some(5), true),
                       BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 });
            let mut banner = Some(1);
            let mut queue = vec![Press::X];
            queue.extend(presses);
            assert!(super::consume_critical_cancel(&mut guard, &mut banner, &mut queue,
                                                   || std::mem::take(&mut escape)));
            assert_eq!(queue, [Press::X]);
            assert!(!escape);
            assert_eq!(banner, None);
            assert_eq!(guard.countdown_remaining_secs(deadline), None);
            for t in [deadline, deadline + Duration::from_secs(30)] {
                assert_eq!(guard.update(t, Some(4), true), BatteryAlertAction::None);
            }
            // A dismissed banner must not swallow normal page keys.
            queue.push(Press::A);
            assert!(!super::consume_critical_cancel(&mut guard, &mut banner, &mut queue,
                                                    || panic!("hidden banner read Escape")));
            assert_eq!(queue, [Press::X, Press::A]);
        }
        let mut guard = BatteryGuard::default();
        guard.update(now, Some(5), true);
        guard.update(now, Some(5), true);
        let mut banner = Some(1);
        let mut queue = vec![Press::X];
        assert!(!super::consume_critical_cancel(&mut guard, &mut banner, &mut queue, || false));
        assert_eq!(queue, [Press::X]);
        assert_eq!(guard.update(deadline, Some(5), true), BatteryAlertAction::TriggerCriticalSleep);
        assert_eq!(guard.update(deadline, Some(5), true), BatteryAlertAction::None);
    }

    #[test]
    fn w52_unknown_battery_direction_keeps_manual_cancel_and_fired_edges() {
        use super::{consume_critical_cancel, update_low_battery_guard as update};
        use crate::bigpicture::input::Press;
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction as A, BatteryAlertLevel, BatteryGuard,
        };
        use std::time::{Duration, Instant};

        for cancel in [true, false] {
            let t0 = Instant::now();
            let start = t0 + Duration::from_secs(1);
            let deadline = start + Duration::from_secs(15);
            let mut guard = BatteryGuard::default();
            assert_eq!(
                update(&mut guard, t0, Some(5), Some(true)),
                A::Toast(BatteryAlertLevel::Critical5)
            );
            assert_eq!(
                update(&mut guard, start, Some(5), Some(true)),
                A::StartCriticalCountdown { secs_remaining: 15 }
            );
            if cancel {
                let mut banner = Some(15);
                let mut queue = vec![Press::X, Press::B];
                assert!(consume_critical_cancel(
                    &mut guard,
                    &mut banner,
                    &mut queue,
                    || false
                ));
                assert_eq!(banner, None);
                assert_eq!(queue, [Press::X]);
            } else {
                // Inspect the pure action, never dispatch it.
                assert_eq!(
                    update(&mut guard, deadline, Some(5), Some(true)),
                    A::TriggerCriticalSleep
                );
            }
            for percent in [Some(5), Some(20), None] {
                assert_eq!(update(&mut guard, deadline, percent, None), A::None);
                assert_eq!(update(&mut guard, deadline, Some(5), Some(true)), A::None);
                assert_eq!(guard.countdown_remaining_secs(deadline), None);
            }
        }
    }

    #[test]
    fn w52_unknown_battery_direction_revokes_old_deadline_and_restarts_full() {
        use super::update_low_battery_guard as update;
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction as A, BatteryAlertLevel, BatteryGuard,
        };
        use std::time::{Duration, Instant};

        for loss_s in [2, 16, 40] {
            let t0 = Instant::now();
            let lost = t0 + Duration::from_secs(loss_s);
            let recovered = lost + Duration::from_secs(1);
            let mut guard = BatteryGuard::default();
            assert_eq!(
                update(&mut guard, t0, Some(5), Some(true)),
                A::Toast(BatteryAlertLevel::Critical5)
            );
            assert_eq!(
                update(&mut guard, t0 + Duration::from_secs(1), Some(5), Some(true)),
                A::StartCriticalCountdown { secs_remaining: 15 }
            );
            assert_eq!(
                update(&mut guard, lost, Some(5), None),
                A::CancelCriticalCountdown
            );
            assert_eq!(guard.countdown_remaining_secs(lost), None);
            assert_eq!(
                update(&mut guard, lost + Duration::from_millis(1), Some(5), None),
                A::None
            );
            assert_eq!(
                update(&mut guard, recovered, Some(5), Some(true)),
                A::StartCriticalCountdown { secs_remaining: 15 }
            );
            let almost = recovered + Duration::from_millis(14_999);
            assert_eq!(update(&mut guard, almost, Some(5), Some(true)), A::None);
            assert_eq!(guard.countdown_remaining_secs(almost), Some(1));
            assert_eq!(
                update(
                    &mut guard,
                    recovered + Duration::from_secs(15),
                    Some(5),
                    Some(true)
                ),
                A::TriggerCriticalSleep
            );
        }
    }

    #[test]
    fn w52_known_charge_and_original_hysteresis_still_rearm_low_battery() {
        use super::update_low_battery_guard as update;
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction as A, BatteryAlertLevel as L, BatteryGuard,
        };
        use std::time::Instant;

        for (low, rebound, level) in [
            (15, 20, L::Low15),
            (10, 15, L::VeryLow10),
            (5, 10, L::Critical5),
        ] {
            let t0 = Instant::now();
            let mut guard = BatteryGuard::default();
            assert_eq!(
                update(&mut guard, t0, Some(low), Some(true)),
                A::Toast(level)
            );
            if low == 5 {
                assert_eq!(
                    update(&mut guard, t0, Some(low), Some(true)),
                    A::StartCriticalCountdown { secs_remaining: 15 }
                );
                assert!(guard.cancel_countdown());
            }
            assert_eq!(update(&mut guard, t0, Some(rebound), None), A::None);
            assert_eq!(
                update(&mut guard, t0, Some(rebound - 1), Some(true)),
                A::None
            );
            assert_eq!(update(&mut guard, t0, Some(low), Some(true)), A::None);
            assert_eq!(update(&mut guard, t0, Some(rebound), Some(true)), A::None);
            assert_eq!(
                update(&mut guard, t0, Some(low), Some(true)),
                A::Toast(level)
            );
            assert_eq!(update(&mut guard, t0, Some(low), Some(false)), A::None);
            assert_eq!(
                update(&mut guard, t0, Some(low), Some(true)),
                A::Toast(level)
            );
        }
    }

    #[test]
    fn live_notifications_do_not_repeat_or_consume_slots() {
        let policy = PopupPolicy::new(false, true, true);
        let row = |id| model::Notification { id, kind: 5, ..Default::default() };
        let list = [row(7), row(7), row(8), row(8), row(9), row(10)];
        let live = [Toast::preview(ToastKind::Steam(5, 7), 0.0, false, Default::default)];
        let pick = |time| super::notification_previews(&list, policy, &live, time).map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(pick(4.99), [8, 9, 10]);
        assert_eq!(pick(5.0), [7, 8, 9]);
        assert_eq!(super::notification_previews(&[row(0), row(0)], policy, &[], 1.0).count(), 2);
    }

    #[test]
    fn hidden_popups_never_build_chat_details_and_keep_category_rules() {
        for kind in [ToastKind::Chat, ToastKind::Steam(13, 1)] {
            let hidden = Toast::preview(kind, 1.0, true, || unreachable!("private preview"));
            assert!(hidden.body.is_empty() && !hidden.title.is_empty());
            assert!(hidden.keep(PopupPolicy::new(false, true, true), false));
            assert!(!hidden.keep(PopupPolicy::new(false, false, true), false));
            assert!(!hidden.keep(PopupPolicy::new(true, true, true), false));
            assert_eq!(hidden.keep(PopupPolicy::new(false, true, false), false), matches!(kind, ToastKind::Chat));
        }
    }

    #[test]
    fn w53_root_shot_terminal_copy_policy_privacy_and_repeat_are_safe() {
        use crate::overlay::RootShotFeedback::*;
        use super::{NotificationEffect::Popup, root_shot_terminal_copy};
        let warning_key = "Check result before retrying: capture cancelled after dispatch.";
        assert_eq!(i18n::tr_for_code("unknown-fixture-locale",warning_key),warning_key);
        for lang in i18n::Lang::ALL {
            if lang != i18n::Lang::English {
                assert_ne!(root_shot_terminal_copy(CancelledAfterDispatch,lang).1,warning_key);
            }
        }
        for lang in [i18n::Lang::English,i18n::Lang::French,i18n::Lang::SimplifiedChinese] {
            let mut queue = Vec::new();
            let mut titles = std::collections::HashSet::new();
            for feedback in [Unavailable,TimedOut,Cancelled,CancelledAfterDispatch] {
                let (kind,title) = root_shot_terminal_copy(feedback,lang);
                assert!(matches!(kind,ToastKind::Screenshot { saved:false }));
                assert!(titles.insert(title));
                assert_eq!(notification_effects(PopupPolicy::new(false,true,true),kind,audible_notification()),[Popup]);
                let muted = crate::bigpicture::nav_sound::PlaybackPolicy { system_muted:true,..audible_notification() };
                assert_eq!(notification_effects(PopupPolicy::new(true,true,true),kind,muted),[Popup]);
                let toast = Toast::root_shot_for_test(feedback,lang,1.0);
                assert_eq!(toast.display_parts(false),(title.to_owned(),String::new()));
                assert_eq!(toast.display_parts(true),(title.to_owned(),String::new()));
                // Same one-shot terminal category may not extend its existing
                // feedback deadline or coalesce another distinct stage away.
                queue.push(toast);
                queue.push(Toast::root_shot_for_test(feedback,lang,1.1));
            }
            crate::shell::coalesce_feedback(&mut queue,2.0);
            assert_eq!(queue.len(),4);
            assert!(queue.iter().all(|t| t.until == 6.0));
            let mut policy = PopupPolicy::new(false,true,true);
            policy.hide_chat_previews = true;
            Toast::refresh_visible(&mut queue,policy,true,true);
            assert_eq!(queue.len(),4);
            assert!(queue.iter().all(|t| titles.contains(t.title.as_str()) && t.body.is_empty()));
            Toast::refresh_visible(&mut queue,policy,false,false);
            assert!(queue.is_empty());
        }
    }

    #[test]
    fn w52_screenshot_feedback_withdraws_by_source_and_never_restores_detail() {
        let mut policy = PopupPolicy::new(false, true, true);
        let mut queue = vec![
            Toast::saved_screenshot_for_test("Result", "Fixture", 7.0),
            Toast::feedback_for_test("Result", "Fixture", 8.0),
            Toast::saved_screenshot_for_test("Result", "Fixture", 9.0),
            Toast::preview(ToastKind::Screenshot { saved: false }, 1.0, false,
                || ("Failure".into(), "Fixture error".into())),
        ];
        crate::shell::coalesce_feedback(&mut queue, 2.0);
        assert_eq!(queue.len(), 3);
        assert_eq!(queue[0].until, 7.0);
        assert!(queue[0].is_feedback() && queue[0].display_parts(true).1.is_empty());
        assert_eq!(queue[1].display_parts(true).1, "Fixture");
        policy.hide_chat_previews = true;
        Toast::refresh_visible(&mut queue, policy, false, true);
        policy.hide_chat_previews = false;
        Toast::refresh_visible(&mut queue, policy, false, true);
        assert!(queue[0].body.is_empty() && queue[2].body.is_empty());
        assert_eq!(queue[0].until, 7.0);
        policy.screenshots = false;
        Toast::refresh_visible(&mut queue, policy, false, true);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].body, "Fixture");
        assert_eq!(queue[1].title, "Failure");
        policy.screenshots = true;
        Toast::refresh_visible(&mut queue, policy, false, true);
        assert_eq!(queue.len(), 2);
        queue.push(Toast::saved_screenshot_for_test("New", "Source", 10.0));
        Toast::refresh_visible(&mut queue, policy, false, false);
        assert_eq!(queue.len(), 1);
        assert!(!queue[0].is_screenshot());
    }

    #[test]
    fn w52_verified_replay_uses_master_sound_without_inheriting_screenshot_switches() {
        use super::NotificationEffect::{Popup, Sound};
        use crate::bigpicture::system::notif_rules::{NotificationCategory::ScreenshotSaved, NotificationPolicy};
        let mut rules = NotificationPolicy::default();
        rules.play_popup_sounds = true;
        rules.do_not_disturb = false;
        rules.auto_dnd_in_game = false;
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        let replay = ToastKind::ReplayFeedback(key);
        let shot = ToastKind::Screenshot { saved: true };
        let policy = |rules: &NotificationPolicy| PopupPolicy::from_flags_and_rules(false, true, true, false, true, rules);
        let audible = audible_notification();
        rules.rules.get_mut(&ScreenshotSaved).unwrap().show_toast = false;
        assert_eq!(notification_effects(policy(&rules), shot, audible), [Sound]);
        rules.rules.get_mut(&ScreenshotSaved).unwrap().play_sound = false;
        assert!(notification_effects(policy(&rules), shot, audible).is_empty());
        assert_eq!(notification_effects(policy(&rules), replay, audible), [Popup, Sound]);
        for muted in [
            crate::bigpicture::nav_sound::PlaybackPolicy { system_muted: true, ..audible },
            crate::bigpicture::nav_sound::PlaybackPolicy { volume_percent: Some(0), ..audible },
            crate::bigpicture::nav_sound::PlaybackPolicy { ui_nav_sounds: false, ..audible },
        ] {
            assert_eq!(notification_effects(policy(&rules), replay, muted), [Popup]);
        }
        rules.play_popup_sounds = false;
        assert_eq!(notification_effects(policy(&rules), replay, audible), [Popup]);
        rules.play_popup_sounds = true;
        rules.auto_dnd_in_game = true;
        assert_eq!(notification_effects(policy(&rules), replay, audible), [Popup]);
        let queued = [Toast::replay_feedback_for_test(key, "Saved", "3000 ms", 5.0)];
        assert!(key.already_delivered(None, &queued));
        assert!(key.already_delivered(Some(key), &[]));
        assert!(!ReplayFeedbackKey::new(11, 22, 33, 44, 56).already_delivered(Some(key), &queued));
    }

    #[test]
    fn w52_recording_saved_dispatch_respects_independent_channels() {
        use super::NotificationEffect::{Popup, Sound};
        use crate::bigpicture::system::notif_rules::{
            NotificationCategory::RecordingSaved, NotificationPolicy, PresentationChannel,
        };

        let mut rules = NotificationPolicy::default();
        rules.play_popup_sounds = true;
        rules.do_not_disturb = false;
        rules.auto_dnd_in_game = false;
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        let saved = ToastKind::ReplayFeedback(key);
        let shot = ToastKind::Screenshot { saved: true };
        let failure = ToastKind::Feedback;
        let policy = |rules: &NotificationPolicy, in_game, quiet, steam| {
            PopupPolicy::from_flags_and_rules(quiet, true, steam, false, in_game, rules)
        };
        let audible = audible_notification();
        let queued = Toast::replay_feedback_for_test(key, "Saved", "3000 ms", 5.0);
        let current = policy(&rules, true, false, true);
        assert!(queued.keep(current, true));
        assert_eq!(notification_effects(current, saved, audible), [Popup, Sound]);

        assert!(rules.toggle_cell(RecordingSaved, PresentationChannel::Popup));
        let popup_off = policy(&rules, true, false, true);
        assert!(!queued.keep(popup_off, true));
        assert_eq!(notification_effects(popup_off, saved, audible), [Sound]);
        assert_eq!(notification_effects(popup_off, shot, audible), [Popup, Sound]);
        assert_eq!(notification_effects(popup_off, failure, audible), [Popup]);
        assert!(notification_effects(policy(&rules, true, true, true), saved, audible).is_empty());

        assert!(rules.toggle_cell(RecordingSaved, PresentationChannel::Popup));
        assert!(rules.toggle_cell(RecordingSaved, PresentationChannel::Sound));
        let sound_off = policy(&rules, true, false, true);
        assert_eq!(notification_effects(sound_off, saved, audible), [Popup]);
        assert_eq!(notification_effects(sound_off, shot, audible), [Popup, Sound]);
        assert!(rules.toggle_cell(RecordingSaved, PresentationChannel::Sound));
        assert!(rules.toggle_cell(RecordingSaved, PresentationChannel::WhilePlaying));
        let in_game = policy(&rules, true, false, true);
        assert!(notification_effects(in_game, saved, audible).is_empty());
        assert_eq!(notification_effects(in_game, failure, audible), [Popup]);
        assert_eq!(notification_effects(in_game, shot, audible), [Popup, Sound]);
        assert_eq!(notification_effects(policy(&rules, false, false, true), saved, audible), [Popup, Sound]);
        assert_eq!(notification_effects(policy(&rules, false, true, true), saved, audible), [Popup]);
        assert_eq!(notification_effects(policy(&rules, false, false, false), saved, audible), [Popup]);
    }

    #[test]
    fn w49_verified_replay_feedback_keeps_feedback_policy_and_retires_at_login() {
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        let kind = ToastKind::ReplayFeedback(key);
        let quiet = PopupPolicy::new(false, true, false);
        assert!(quiet.allows(kind));
        assert!(!quiet.allows_sound(kind));
        let mut cards = vec![Toast::preview(kind, 1.0, true, || ("fixture saved".into(), "30000 ms".into()))];
        assert!(cards[0].is_feedback());
        assert!(cards[0].replay_feedback_key() == Some(key));
        assert!(cards[0].keep(quiet, true));
        assert_eq!(cards[0].display_parts(true), ("fixture saved".to_owned(), "30000 ms".to_owned()));
        assert_eq!(cards[0].until, 6.0);
        retire_login_notices(&mut cards, &mut Vec::new(), &Event::LoginCancelled);
        assert!(cards.is_empty());
    }

    #[test]
    fn w52_game_rules_use_only_event_identity_and_retire_visible_cards() {
        use super::{AppNotificationKey, ScreenshotNoticeScope, notification_toast_app};
        use crate::bigpicture::system::notif_rules::NotificationPolicy;
        let rules: NotificationPolicy = serde_json::from_value(serde_json::json!({
            "app_rules": {
                "7:12": {
                    "ScreenshotSaved": {"show_toast": false, "play_sound": false},
                    "RecordingSaved": {"show_toast": false}
                }
            }
        })).unwrap();
        let make_policy = |key| PopupPolicy::from_flags_and_app_rules(false, true, true, false, true, &rules, key);
        let global = make_policy(None);
        let replay = ToastKind::ReplayFeedback(ReplayFeedbackKey::new(7, 12, 1, 1, 9));
        let launch = std::time::Instant::now();
        let scope = ScreenshotNoticeScope { owner: 7, app: 12, epoch: 1, login_generation: 4, launch,
            receipt: super::ScreenshotNoticeReceipt::Ticket(std::num::NonZeroU64::new(1).unwrap()) };
        let capture = ToastKind::ScopedScreenshotSaved(scope, None);
        for unscoped in [ToastKind::DownloadComplete, ToastKind::Chat,
            ToastKind::Screenshot { saved: true }, ToastKind::Steam(13, 1)]
        {
            assert_eq!(notification_toast_app(unscoped), None);
        }
        let account = |id: u64| move |kind| {
            notification_toast_app(kind).and_then(|app| AppNotificationKey::new(id, app))
        };
        assert!(!make_policy(account(7)(replay)).allows(replay));
        assert!(make_policy(account(7)(replay)).allows_sound(replay));
        assert!(!make_policy(account(7)(capture)).allows(capture));
        assert!(!make_policy(account(7)(capture)).allows_sound(capture));
        assert!(make_policy(account(8)(capture)).allows(capture));

        let toast = |kind| Toast { replay_output: None, account_popup: None, kind, title: String::new(), body: String::new(), until: 5.0 };
        let mut shown = vec![toast(replay), toast(capture), toast(ToastKind::Screenshot { saved: true })];
        Toast::refresh_visible_with(&mut shown, &client::State::default(), |kind| {
            account(7)(kind).map(|key| make_policy(Some(key))).unwrap_or(global)
        }, false, true);
        assert_eq!(shown.len(), 1);
        assert!(matches!(shown[0].kind, ToastKind::Screenshot { saved: true }));

        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 1 });
        state.playing = Some(12);
        assert!(scope.remains_current(&state, Some((12, launch)), 4));
        // A same-owner relogin can retire the receipt even before game/epoch changes.
        assert!(!scope.remains_current(&state, Some((12, launch)), 5));
        assert!(!scope.remains_current(&state, None, 4));
        assert!(!scope.remains_current(&state, Some((12, launch + std::time::Duration::from_millis(1))), 4));
        state.playing = Some(13);
        assert!(!scope.remains_current(&state, Some((12, launch)), 4));
        state.playing = None;
        assert!(!scope.remains_current(&state, Some((12, launch)), 4));
        assert!(scope.remains_current(&state, None, 4));
        state.launching = Some(12);
        assert!(!scope.remains_current(&state, None, 4));
        state.launching = None;
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "fixture".into() });
        assert!(!scope.remains_current(&state, None, 4));
    }

    #[test]
    fn w53_verified_shot_card_keeps_deadline_through_accepted_stop() {
        use super::{ScreenshotFailureScope, ScreenshotNoticeReceipt};
        use crate::overlay::{RootShotFeedback, shot_route::Identity};
        let start = std::time::Instant::now();
        let launch = Some((12, start));
        let epochs = (3, 4);
        let ticket = ScreenshotNoticeReceipt::Ticket(std::num::NonZeroU64::new(5).unwrap());
        let title_count = |shapes: &[egui::epaint::ClippedShape], expected: &str| {
            fn count(shape: &egui::Shape, expected: &str) -> usize {
                match shape {
                    egui::Shape::Text(t) => usize::from(t.galley.job.text == expected),
                    egui::Shape::Vec(v) => v.iter().map(|s| count(s, expected)).sum(),
                    _ => 0,
                }
            }
            shapes.iter().map(|s| count(&s.shape, expected)).sum::<usize>()
        };
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            for scale in [1.0, 1.5] {
                let mut state = client::State::default();
                state.phase = client::state::Phase::LoggedIn;
                state.link = client::Link::Online;
                state.steam_id = 7;
                state.launch_epoch = 1;
                state.apply(&Event::GameStarted { app_id: 12 });
                let id = Identity { owner: 7, login: 1, app: 12, revision: state.playing_revision,
                    login_generation: epochs.0, game_instance: epochs.1, include_ui: false };
                let fail = ScreenshotFailureScope::from_ticket(id, 6, start, &state, launch, epochs).unwrap();
                let saved = i18n::tr_for_language(lang, "Screenshot saved");
                let make = || Toast::scoped_screenshot_for_test(7, 1, epochs.0, start, ticket, saved, "source", 6.0);
                let mut cards = vec![make(), Toast::scoped_root_shot_for_test(fail, RootShotFeedback::Unavailable, lang, 1.0)];
                let failed = cards[1].title.clone();
                let original_key = cards[0].screenshot_feedback_key();
                let ctx = egui::Context::default();
                ui::theme::install_fonts(&ctx);
                ctx.set_zoom_factor(scale);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 840.0));
                let mut paint = |cards: &mut Vec<Toast>, now: f64, in_game: bool| {
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen),
                        time: Some(now), focused: true, ..Default::default() }, |ui| {
                        if in_game {
                            crate::overlay::render_game_shot_hud_for_test(cards, ui.ctx(), now);
                        } else {
                            crate::shell::render_controller_view_toasts_for_test(cards, ui.ctx(), 1.0, true, now);
                        }
                    });
                    textures.finish(&mut out);
                    (title_count(&out.shapes, saved), title_count(&out.shapes, &failed))
                };

                let stop = Event::GameStopped { app_id: 12 };
                // The production FIFO witnesses BOTH sides of the admitted event,
                // then prunes while the retiring overlay still holds the original launch.
                Toast::mark_saved_shots_before_stop(&mut cards, &state, launch, epochs.0,
                    &Event::GameStopped { app_id: 99 }, 2.0);
                assert!(matches!(cards[0].kind, ToastKind::ScopedScreenshotSaved(_, None)));
                let _ = paint(&mut cards, 2.0, false);
                assert_eq!(paint(&mut cards, 2.1, false), (1, 1));
                assert_eq!(paint(&mut cards, 2.15, true), (1, 1), "both live cards reach the game HUD");
                let mut blocked = vec![make()];
                let mut expired = vec![make()];
                expired[0].until = 2.2;
                for queue in [&mut cards, &mut blocked, &mut expired] {
                    Toast::mark_saved_shots_before_stop(queue, &state, launch, epochs.0, &stop, 2.2);
                }
                assert!(matches!(expired[0].kind, ToastKind::ScopedScreenshotSaved(_, None)));
                state.apply(&stop);
                assert!(!make().screenshot_scope_current(&state, launch, epochs),
                    "an ordinary mixed endpoint must not retain an unhanded card");
                cards.retain(|c| c.screenshot_scope_current(&state, launch, epochs));
                assert_eq!(cards.len(), 1, "failure retires before the overlay is cleared");
                assert_eq!(cards[0].screenshot_feedback_key(), original_key);
                assert_eq!(cards[0].until, 6.0);
                assert!(!cards[0].screenshot_scope_current(&state, Some((12, start + std::time::Duration::from_secs(1))), epochs));
                cards.retain(|c| c.screenshot_scope_current(&state, None, (epochs.0, epochs.1 + 1)));
                let mut policy = PopupPolicy::new(false, true, true);
                policy.hide_chat_previews = true;
                Toast::refresh_visible_with(&mut cards, &state, |_| policy, true, true);
                assert_eq!(cards.len(), 1);
                assert!(cards[0].body.is_empty());
                assert!(blocked[0].screenshot_scope_current(&state, None, epochs));
                let mut off = policy;
                off.screenshots = false;
                Toast::refresh_visible_with(&mut blocked, &state, |_| off, false, true);
                assert!(blocked.is_empty(), "an exact stop does not override the current notification rule");
                let _ = paint(&mut cards, 2.3, false);
                assert_eq!(paint(&mut cards, 2.4, false), (1, 0));
                assert!(!cards[0].screenshot_scope_current(&state, None, (epochs.0 + 1, epochs.1)));
                state.steam_id = 8;
                assert!(!cards[0].screenshot_scope_current(&state, None, epochs));
                state.steam_id = 7;
                // No old card can be adopted by either another app or the same AppID
                // launched again, even once its second stop also returns to ROOT.
                for app_id in [12, 13] {
                    state.apply(&Event::GameStarted { app_id });
                    assert!(!cards[0].screenshot_scope_current(&state, Some((app_id, start)), epochs));
                    state.apply(&Event::GameStopped { app_id });
                    assert!(!cards[0].screenshot_scope_current(&state, None, epochs));
                }
                assert_eq!(paint(&mut cards, 6.0, false), (0, 0), "original expiry, not stop time plus five");
                assert!(cards.is_empty());
            }
        }
    }

    #[test]
    fn w52_replay_feedback_only_follows_its_game_through_one_same_login_exit() {
        use client::state::Phase;

        let mut state = client::State::default();
        state.phase = Phase::LoggedIn;
        state.steam_id = 11;
        state.launch_epoch = 44;
        state.playing = Some(22);
        state.playing_revision = 33;
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        let card = Toast::replay_feedback_for_test(key, "Local clip saved", "", 6.0);
        let visible = |state: &client::State, covered| {
            card.replay_feedback_key().is_some_and(|key| key.still_visible(state, covered))
        };
        assert!(visible(&state, false));
        assert!(!visible(&state, true));

        state.apply(&Event::GameStopped { app_id: 22 });
        assert!(visible(&state, false));
        assert_eq!(card.until, 6.0);
        state.launching = Some(22);
        assert!(!visible(&state, false));
        state.apply(&Event::GameStarted { app_id: 22 });
        assert!(!visible(&state, false));
        state.apply(&Event::GameStopped { app_id: 22 });
        assert!(!visible(&state, false));

        state.playing = Some(23);
        state.playing_revision = 33;
        assert!(!visible(&state, false));
        state.playing = Some(22);
        state.launch_epoch = 45; // same numeric account, new login
        assert!(!visible(&state, false));
        state.launch_epoch = 44;
        state.steam_id = 12;
        assert!(!visible(&state, false));
        state.steam_id = 11;
        state.phase = Phase::LoggedOut;
        assert!(!visible(&state, false));
    }

    #[test]
    fn w52_replay_navigation_requires_the_one_exit_and_online_original_login() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 11;
        state.launch_epoch = 44;
        state.playing = Some(22);
        state.playing_revision = 33;
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        assert!(!key.launcher_target(&state, false));
        state.apply(&client::Event::GameStopped { app_id: 22 });
        assert!(key.launcher_target(&state, false));
        assert!(!key.launcher_target(&state, true));
        state.link = client::Link::Offline;
        assert!(!key.launcher_target(&state, false));
        state.link = client::Link::Online;
        state.launch_epoch = 45;
        assert!(!key.launcher_target(&state, false));
        state.launch_epoch = 44;
        state.launching = Some(22);
        assert!(!key.launcher_target(&state, false));
        state.launching = None;
        state.apply(&client::Event::GameStarted { app_id: 22 });
        state.apply(&client::Event::GameStopped { app_id: 22 });
        assert!(!key.launcher_target(&state, false));
    }

    #[test]
    fn w52_native_replay_target_and_worker_lease_expire_or_revoke_without_rebinding() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 11;
        state.launch_epoch = 44;
        state.playing = Some(22);
        state.playing_revision = 33;
        let key = ReplayFeedbackKey::new(11, 22, 33, 44, 55);
        assert!(key.native_target(&state, false));
        assert!(!key.native_target(&state, true));
        assert!(!key.launcher_target(&state, false));
        state.link = client::Link::Offline;
        assert!(!key.native_target(&state, false));
        state.link = client::Link::Online;
        state.launch_epoch = 45;
        assert!(!key.native_target(&state, false));
        state.launch_epoch = 44;
        state.apply(&client::Event::GameStopped { app_id: 22 });
        assert!(!key.native_target(&state, false));
        assert!(key.launcher_target(&state, false), "ordinary exact exit retains its existing route");
        state.apply(&client::Event::GameStarted { app_id: 22 });
        assert!(!key.native_target(&state, false), "same AppID new generation is not old receipt");

        let at = std::time::Instant::now();
        let lease = super::ReplayNavigationLease::new(at);
        let worker = lease.clone();
        let ttl = std::time::Duration::from_millis(u64::from(Toast::DURATION_MS));
        assert!(worker.live_at(at));
        assert!(worker.live_at(at + ttl - std::time::Duration::from_millis(1)));
        assert!(!worker.live_at(at + ttl));
        assert!(!worker.live_at(at - std::time::Duration::from_millis(1)));
        lease.revoke();
        assert!(!worker.live_at(at + std::time::Duration::from_millis(1)),
            "claimed worker cancellation is shared, no future re-arm");
        assert!(super::ReplayNavigationLease::new(at).live_at(at));
    }

    #[test]
    fn m29e_mixed_overflow_keeps_source_slots_order_and_unchanged_deadlines() {
        use client::{Event, Link};
        use model::{Persona, PersonaState, Relationship};

        let mut state = client::State::default();
        let mut feed = super::FriendPresenceFeed::default();
        let mut receive = |event: Event| {
            state.apply(&event);
            feed.observe(&state, &event, true)
        };
        for event in [
            Event::LoggedIn { steam_id: 7, account: "synthetic".into() },
            Event::LaunchEpoch { owner: 7, epoch: 1 },
            Event::Link(Link::Online),
            Event::Friends(vec![(9, Relationship::Friend)]),
            Event::Personas(vec![Persona {
                steam_id: 9, last_logoff: Some(50), ..Default::default()
            }]),
        ] { assert!(receive(event).is_empty()); }
        let friend = receive(Event::Personas(vec![Persona {
            steam_id: 9, state: PersonaState::Online, last_logoff: Some(50), ..Default::default()
        }])).pop().unwrap();
        let make = |kind, at, label: &str| {
            Toast::preview(kind, at, false, || (label.to_owned(), String::new()))
        };
        let mut queue = vec![
            make(ToastKind::DownloadComplete, 1.0, "download"),
            make(ToastKind::Screenshot { saved: true }, 1.25, "capture"),
            make(ToastKind::FriendPresence(friend), 1.5, "friend"),
        ];
        queue.extend((0..4).map(|id| make(ToastKind::Steam(5, id + 1), 2.0, "wire")));
        let pick = |queue: &[Toast], now, slots| crate::shell::select_visible_toasts(queue, now, slots, true)
            .iter().map(|toast| (toast.title.clone(), toast.until)).collect::<Vec<_>>();
        let names = |names: &[(&str, f64)]| names.iter().map(|(name, until)| (name.to_string(), *until)).collect::<Vec<_>>();
        assert_eq!(pick(&queue, 2.0, 4), names(&[("wire", 7.0), ("friend", 6.5), ("capture", 6.25), ("download", 6.0)]));
        assert_eq!(pick(&queue, 2.0, 3), names(&[("friend", 6.5), ("capture", 6.25), ("download", 6.0)]));
        assert_eq!(pick(&queue, 2.0, 1), names(&[("wire", 7.0)]));
        assert_eq!(pick(&queue, 6.0, 3), names(&[("wire", 7.0), ("friend", 6.5), ("capture", 6.25)]));
        assert_eq!(pick(&queue, 6.5, 3), names(&[("wire", 7.0), ("wire", 7.0), ("wire", 7.0)]));
        assert!(pick(&queue, 7.0, 4).is_empty());
        super::retire_login_notices(&mut queue, &mut Vec::new(), &Event::LoginCancelled);
        assert!(pick(&queue, 2.0, 4).is_empty());
    }

    #[test]
    fn w47_mixed_toast_burst_preserves_source_order_and_original_deadlines() {
        let make = |kind, at, title: &str| {
            Toast::preview(kind, at, false, || (title.to_owned(), String::new()))
        };
        let mut cards = vec![
            make(ToastKind::Steam(24, 41), 1.0, "Synthetic Steam inbox receipt"),
            make(ToastKind::DownloadComplete, 1.125, "Synthetic download receipt"),
            make(ToastKind::Feedback, 1.25, "Synthetic saved replay receipt"),
        ];
        crate::shell::coalesce_feedback(&mut cards, 2.0);
        let reverse: Vec<_> = cards.iter().rev().map(|receipt| receipt.title.as_str()).collect();
        assert_eq!(reverse, ["Synthetic saved replay receipt", "Synthetic download receipt", "Synthetic Steam inbox receipt"]);
        assert_eq!(cards.iter().map(|receipt| receipt.until).collect::<Vec<_>>(), [6.0, 6.125, 6.25]);

        // Concealing and later revealing a render slot cannot issue or renew a receipt.
        assert_eq!(crate::shell::steam_notice_elapsed_ms(&cards[2], 6.125), Some(4875));
        crate::shell::coalesce_feedback(&mut cards, 6.125);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].until, 6.25);
        retire_login_notices(&mut cards, &mut Vec::new(), &Event::LoginCancelled);
        assert!(cards.is_empty());
    }

    #[test]
    fn w52_reader_login_handoff_retires_each_fifo_identity_before_paint() {
        use client::{Event, Link, state::Phase};
        let mut state = client::State::default();
        state.phase = Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 3;
        let mut retirements = Vec::new();
        // No root frame, speech backend, account storage or connection.
        for (event, expected_change, expected_count) in [
            (Event::Link(Link::Online), false, 0),
            (Event::LaunchEpoch { owner: 9, epoch: 4 }, false, 0),
            (Event::LaunchEpoch { owner: 7, epoch: 4 }, false, 1),
            (Event::LaunchEpoch { owner: 7, epoch: 4 }, false, 1),
            (Event::LoggedIn { steam_id: 9, account: "fixture-b".into() }, true, 2),
            (Event::LoggedIn { steam_id: 7, account: "fixture-a".into() }, true, 3),
            (Event::LoggedIn { steam_id: 7, account: "fixture-a".into() }, true, 4),
            (Event::LoggedOut { reason: "fixture".into() }, true, 5),
        ] {
            let (owner, logged_in, epoch) =
                (state.steam_id, state.phase == Phase::LoggedIn, state.launch_epoch);
            state.apply(&event);
            assert_eq!(super::reader_login_handoff(owner, logged_in, epoch, &state, &event,
                || retirements.push(state.steam_id)), expected_change);
            assert_eq!(retirements.len(), expected_count);
        }
    }

    #[test]
    fn w37_login_epoch_retires_old_toasts_and_queued_notification_navigation() {
        use crate::bigpicture::steam_ui::VoiceNoticeKey;
        use extensions::Action;
        let kinds = [ToastKind::Feedback, ToastKind::Chat, ToastKind::Steam(13, 17),
            ToastKind::Voice(VoiceNoticeKey::IncomingTicket(model::voice::VoiceInviteTicket {
                session: model::voice::VoiceSessionScope { account: 7, epoch: 1 },
                peer: 8, voice_chat: 9, generation: 1,
            }))];
        let mut local_feedback = kinds.map(|kind| Toast::preview(kind, 0.0, false,
            || ("synthetic receipt".into(), String::new()))).into_iter().collect();
        super::retire_login_notices(&mut local_feedback, &mut Vec::new(),
            &client::Event::Link(client::Link::Offline));
        assert!(local_feedback.iter().any(Toast::is_feedback));
        assert!(!local_feedback.iter().any(|toast| matches!(toast.kind, ToastKind::Steam(..))));
        for event in [client::Event::LoggedIn { steam_id: 7, account: "synthetic".into() },
                      client::Event::LoginCancelled] {
            let mut toasts = kinds.map(|kind| Toast::preview(kind, 0.0, false,
                || ("old epoch".into(), "synthetic private detail".into()))).into_iter().collect();
            let mut actions = vec![Action::Toast("old receipt".into()),
                Action::Navigate { page: "notifications".into(), arg: None }, Action::OpenChat(7),
                Action::ReloadLocal];
            super::retire_login_notices(&mut toasts, &mut actions, &event);
            assert!(toasts.is_empty());
            assert_eq!(actions.len(), 1);
            assert!(matches!(actions.first(), Some(Action::ReloadLocal)));
        }
    }

    #[test]
    fn w37_direct_preview_needs_authenticated_matching_owner() {
        use client::Event;
        let mut state = client::State::default();
        state.steam_id = 7; // retained numeric ID alone is not authentication
        let msg = Event::Message(model::ChatMessage {
            friend: 12, from: 12, time: 1, text: "synthetic".into(),
            invite: None, group_invite: None, media: vec![],
        });
        assert!(super::direct_message_count(&state, &msg).is_none());
        state.apply(&Event::LoggedIn { steam_id: 7, account: "synthetic".into() });
        let before = super::direct_message_count(&state, &msg);
        state.apply(&Event::LoggedIn { steam_id: 8, account: "second synthetic".into() });
        state.apply(&msg);
        assert!(!super::new_direct_message(&state, &msg, before, false));
    }

    #[test]
    fn w52_live_chat_notice_stays_scoped_and_muted_arrivals_do_not_replay() {
        use super::{DirectNoticeScope, NotificationEffect::{Popup, Sound}};
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, NotificationCategory::ChatMessage, NotificationPolicy,
        };
        let mut state = w32_group_fixture(7);
        let initial = DirectNoticeScope::current(&state, false).unwrap();
        assert!(DirectNoticeScope::current(&state, true).is_none(), "private cover denies both local channels");
        let mut rules = NotificationPolicy::default();
        rules.rules.insert(ChatMessage, CategoryNotifRule {
            show_toast: false, play_sound: true, show_in_game: true,
        });
        let kind = ToastKind::DirectChat(initial);
        fn policy(rules: &NotificationPolicy, quiet: bool) -> PopupPolicy {
            PopupPolicy::from_flags_and_rules(quiet, true, true, false, false, rules)
        }
        assert_eq!(notification_effects(policy(&rules, false), kind, audible_notification()), [Sound]);
        rules.rules.get_mut(&ChatMessage).unwrap().show_toast = true;
        rules.rules.get_mut(&ChatMessage).unwrap().play_sound = false;
        assert_eq!(notification_effects(policy(&rules, false), kind, audible_notification()), [Popup]);
        let mut cards = vec![Toast::preview(kind, 0.0, false, || ("fixture".into(), String::new()))];
        Toast::refresh_visible(&mut cards, policy(&rules, true), false, true);
        assert!(cards.is_empty(), "a visible card is retired when muted, never re-queued");
        let msg = Event::Message(model::ChatMessage {
            friend: 8, from: 8, time: 10, text: "fixture".into(),
            invite: None, group_invite: None, media: vec![],
        });
        let before = super::direct_message_count(&state, &msg);
        state.apply(&msg);
        assert!(super::new_direct_message(&state, &msg, before, false));
        assert!(notification_effects(policy(&rules, true), kind, audible_notification()).is_empty());
        assert_eq!(state.chats.get(&8).map(Vec::len), Some(1), "muting does not hide Feed data");
        let repeat_before = super::direct_message_count(&state, &msg);
        state.apply(&msg);
        assert!(!super::new_direct_message(&state, &msg, repeat_before, false),
            "unlocking cannot replay an already accepted arrival");

        state.connection_attempt_floor += 1;
        assert_ne!(DirectNoticeScope::current(&state, false), Some(initial));
        state.apply(&Event::Link(client::Link::Offline));
        assert!(DirectNoticeScope::current(&state, false).is_none());
        let mut mixed = vec![
            Toast::preview(kind, 0.0, false, || ("old DM".into(), String::new())),
            Toast::preview(ToastKind::Feedback, 0.0, false, || ("local".into(), String::new())),
        ];
        retire_login_notices(&mut mixed, &mut Vec::new(), &Event::Link(client::Link::Offline));
        assert_eq!(mixed.len(), 1);
        assert!(matches!(mixed[0].kind, ToastKind::Feedback));
    }

    #[test]
    fn enabling_privacy_drops_existing_details_without_muting_other_categories() {
        let policy = PopupPolicy::new(false, true, true);
        let mut queue = [ToastKind::Chat, ToastKind::Steam(13, 1), ToastKind::Steam(5, 2), ToastKind::Feedback]
            .map(|kind| Toast::preview(kind, 0.0, false, || ("test".into(), "sample".into())))
            .into_iter().collect::<Vec<_>>();
        assert!(queue.iter().all(|t| t.body == "sample" && t.keep(policy, false)));
        queue.retain(|t| t.keep(policy, true));
        assert_eq!(queue.len(), 2);
        assert!(queue.iter().all(|t| matches!(t.kind, ToastKind::Steam(5, 2) | ToastKind::Feedback)));
        assert!(policy.steam);
        assert!(!PopupPolicy::new(true, true, true).steam);
    }

    #[test]
    fn do_not_disturb_keeps_feedback_and_does_not_override_categories() {
        for chat in [false, true] {
            for steam in [false, true] {
                for quiet in [false, true] {
                    let policy = PopupPolicy::new(quiet, chat, steam);
                    assert!(policy.allows(ToastKind::Feedback));
                    assert_eq!(policy.allows(ToastKind::Chat), !quiet && chat);
                    assert_eq!(policy.allows(ToastKind::Steam(13, 1)), !quiet && chat && steam);
                    assert_eq!(policy.allows(ToastKind::Steam(5, 2)), !quiet && steam);
                    assert_eq!(policy.allows_sound(ToastKind::Feedback), false);
                    assert_eq!(policy.allows_sound(ToastKind::Chat), !quiet && chat && steam);
                    assert!(!policy.allows_sound(ToastKind::Steam(13, 1)));
                    assert_eq!(policy.allows_sound(ToastKind::Steam(5, 2)), !quiet && steam);
                }
            }
        }
    }

    #[test]
    fn m29e_steam_preview_capacity_is_live_not_per_packet() {
        let state = client::State::default();
        let policy = PopupPolicy::new(false, true, true);
        let rows: Vec<_> = (1..=36).map(|id| model::Notification {
            id, kind: 5, ..Default::default()
        }).collect();
        let active = |id| Toast::preview(ToastKind::Steam(5, id), 1.0, false, Default::default);
        let local = Toast::preview(ToastKind::DownloadComplete, 1.0, false, Default::default);
        let mut queue: Vec<_> = (10..=36).map(active).collect();
        queue.push(local);
        let pick = |now| super::unseen_notification_previews(&rows, &state, policy, &queue, now)
            .map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(pick(2.0), [1, 2, 3, 4, 5]);
        assert_eq!(pick(6.0), (1..=32).collect::<Vec<_>>());
        assert!(rows.iter().all(|row| !row.read));
    }

    #[test]
    fn reconnect_already_known_notifications_do_not_retoast() {
        let policy = PopupPolicy::new(false, true, true);
        let mut state = client::State::default();
        state.apply(&client::Event::Notifications(model::Notifications {
            unread: 1,
            items: vec![model::Notification { id: 7, kind: 5, time: 100, read: false, ..Default::default() }],
            ..Default::default()
        }));
        let arrived = [
            model::Notification { id: 7, kind: 5, time: 100, read: false, ..Default::default() },
            model::Notification { id: 8, kind: 8, time: 101, read: false, ..Default::default() },
            model::Notification { id: 8, kind: 8, time: 101, read: false, ..Default::default() },
        ];
        let picked: Vec<u64> = super::unseen_notification_previews(&arrived, &state, policy, &[], 10.0)
            .map(|n| n.id)
            .collect();
        assert_eq!(picked, [8]);
    }

    #[test]
    fn w53_steam_popup_retires_only_on_exact_current_readback() {
        use crate::bigpicture::steam_skin_overlay::{SteamToastKind, SteamToastSpec, paint_steam_toast};
        use client::{Command, Link, NotificationReadStatus as Read};
        use std::sync::Arc;

        let allowed = PopupPolicy::new(false, true, true);
        let quiet = PopupPolicy::new(true, true, true);
        for (scale, name, award) in [
            (1.0, "\u{597d}\u{53cb}\u{9080}\u{8bf7}", "\u{672c}\u{5730}\u{6210}\u{5c31}"),
            (1.5, "Invitation d'ami", "Succ\u{e8}s local"),
        ] {
            let mut state = client::State::default();
            state.apply(&Event::Link(Link::Online));
            state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&Event::LaunchEpoch { owner: 7, epoch: 3 });
            state.playing = Some(900);
            let lease = Arc::new(());
            let snapshot = |state: &mut client::State, owner, login_epoch, refresh, rows: &[(u64, bool)]| {
                state.apply(&Event::NotificationSnapshot {
                    owner, login_epoch, refresh, ticket: Arc::downgrade(&lease),
                    data: model::Notifications {
                        unread: rows.iter().filter(|&&(_, read)| !read).count() as u32,
                        items: rows.iter().map(|&(id, read)| model::Notification {
                            id, read, kind: 5, ..Default::default()
                        }).collect(),
                        ..Default::default()
                    },
                });
            };
            snapshot(&mut state, 7, 3, 1, &[(41, false), (42, false)]);
            let mut queue: Vec<_> = [(0, 0.75), (41, 1.0), (42, 1.25)].into_iter().map(|(id, now)| {
                Toast::preview(ToastKind::Steam(5, id), now, false,
                    || (name.into(), format!("Fixture {id}")))
            }).collect();

            // The renderer consumes the real queue after its production
            // visibility/retention pass; local achievements use a separate painter.
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            let mut fonts = egui::FontDefinitions::default();
            let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
            for family in ["semibold", "bold"] {
                fonts.families.insert(egui::FontFamily::Name(family.into()), fallback.clone());
            }
            ctx.set_fonts(fonts);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut now = 2.0;
            let mut frame = |state: &client::State, queue: &mut Vec<Toast>, policy: PopupPolicy| {
                Toast::refresh_visible_with(queue, state, |_| policy, false, true);
                let visible: Vec<_> = crate::shell::select_visible_toasts(queue, now, 4, true)
                    .into_iter().map(|toast| {
                        let ToastKind::Steam(_, id) = toast.kind else { panic!("unexpected toast") };
                        (id, toast.until)
                    }).collect();
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, ..Default::default()
                }, |ui| {
                    crate::shell::render_controller_view_toasts_for_test(queue, ui.ctx(), scale, true, now);
                    if policy.achievements {
                        assert!(paint_steam_toast(ui.painter(), screen, &SteamToastSpec {
                            kind: SteamToastKind::AchievementUnlock {
                                title: award.into(), description: String::new(), rare_percent: 50.0,
                            },
                            elapsed_ms: 1000, duration_ms: 4000, hide_preview: false,
                        }).is_some(), "independent achievement still paints");
                    }
                });
                textures.finish(&mut out);
                now += 0.02;
                visible
            };
            let all = [(42, 6.25), (41, 6.0), (0, 5.75)];
            assert_eq!(frame(&state, &mut queue, allowed), all);
            assert!(state.notification_read(Some(99)).is_none());
            assert_eq!(frame(&state, &mut queue, allowed), all);

            let Some(Command::MarkNotificationsRead { read, .. }) = state.notification_read(Some(41))
                else { panic!("loaded 41 should allow the existing route") };
            // Accepted routing is not itself a write receipt or readback.
            assert_eq!(frame(&state, &mut queue, allowed), all);
            state.apply(&Event::NotificationReadPending(read.clone()));
            assert_eq!(state.notification_read_status(Some(41)), Read::Pending);
            assert_eq!(frame(&state, &mut queue, allowed), all);
            state.apply(&Event::NotificationReadReceipt { request: read, confirmed: false });
            assert_eq!(state.notification_read_status(Some(41)), Read::Failed);
            assert_eq!(frame(&state, &mut queue, allowed), all);

            for (owner, epoch, refresh) in [(8, 3, 6), (7, 2, 6), (7, 3, 1)] {
                snapshot(&mut state, owner, epoch, refresh, &[(41, true), (42, false)]);
                assert_eq!(frame(&state, &mut queue, allowed), all);
            }
            snapshot(&mut state, 7, 3, 2, &[(42, false)]);
            assert_eq!(state.notification_read_status(Some(41)), Read::Unknown);
            assert_eq!(frame(&state, &mut queue, allowed), all);
            snapshot(&mut state, 7, 3, 3, &[(41, true), (41, true), (42, false), (0, true)]);
            assert_eq!(state.notification_read_status(Some(41)), Read::Unknown);
            assert_eq!(frame(&state, &mut queue, allowed), all);

            snapshot(&mut state, 7, 3, 4, &[(41, true), (42, false), (0, true)]);
            assert_eq!(state.notification_read_status(Some(41)), Read::Read);
            assert_eq!(state.notification_read_status(Some(42)), Read::Unread);
            assert_eq!(state.notifications.as_ref().unwrap().unread, 1);
            let retained = [(42, 6.25), (0, 5.75)];
            assert_eq!(frame(&state, &mut queue, allowed), retained);

            let duplicate_offer = [model::Notification { kind: 5, id: 41, ..Default::default() }];
            assert_eq!(super::unseen_notification_previews(&duplicate_offer, &state, allowed, &queue, 2.4).count(), 0);
            snapshot(&mut state, 7, 3, 5, &[(42, false)]);
            assert_eq!(frame(&state, &mut queue, allowed), retained, "loss of proof cannot bring back a retired card");
            assert!(frame(&state, &mut queue, quiet).is_empty());
            assert!(frame(&state, &mut queue, allowed).is_empty(), "DND off cannot re-arm the queue");
            assert_eq!(state.playing, Some(900));
            assert_eq!(state.notifications.as_ref().unwrap().unread, 1);
        }
    }

    #[test]
    fn do_not_disturb_suppresses_popups_and_sounds_while_keeping_history() {
        let mut state = client::State::default();
        state.apply(&client::Event::Notifications(model::Notifications {
            unread: 1,
            items: vec![model::Notification { id: 42, kind: 5, time: 200, read: false, ..Default::default() }],
            ..Default::default()
        }));
        let quiet = PopupPolicy::new(true, true, true);
        assert!(!quiet.allows(ToastKind::Chat));
        assert!(!quiet.allows(ToastKind::Steam(5, 42)));
        assert!(!quiet.allows_sound(ToastKind::Chat));
        assert!(!quiet.allows_sound(ToastKind::Steam(5, 42)));
        // History remains accessible in state while DND is active.
        let history = state.notifications.as_ref().unwrap();
        assert_eq!(history.items.len(), 1);
        assert_eq!(history.items[0].id, 42);
    }

    #[test]
    fn privacy_mode_redacts_chat_and_dm_notification_previews() {
        let redacted_chat = Toast::preview(ToastKind::Chat, 1.0, true, || ("Alice".into(), "Secret message".into()));
        assert!(redacted_chat.body.is_empty());
        assert!(!redacted_chat.title.contains("Alice"));

        let redacted_dm = Toast::preview(ToastKind::Steam(13, 9), 1.0, true, || ("Notification".into(), "New message from Alice".into()));
        assert!(redacted_dm.body.is_empty());
        assert!(!redacted_dm.title.contains("Alice"));

        let visible_chat = Toast::preview(ToastKind::Chat, 1.0, false, || ("Alice".into(), "Hello".into()));
        assert_eq!(visible_chat.title, "Alice");
        assert_eq!(visible_chat.body, "Hello");
    }

    #[test]
    fn popup_policy_enforces_notif_rules_auto_dnd_corner_and_categories() {
        use crate::bigpicture::system::notif_rules::{
            CategoryNotifRule, NotificationCategory, NotificationPolicy, ToastCorner,
        };
        let mut rules = NotificationPolicy::default();
        rules.auto_dnd_in_game = true;
        rules.corner = ToastCorner::TopRight;
        rules.rules.insert(
            NotificationCategory::AchievementUnlocked,
            CategoryNotifRule {
                show_toast: false,
                play_sound: false,
                show_in_game: false,
            },
        );

        let out_of_game = PopupPolicy::from_flags_and_rules(false, true, true, false, false, &rules);
        assert!(out_of_game.allows(ToastKind::Chat));
        assert!(out_of_game.allows(ToastKind::Steam(5, 1)));
        assert!(!out_of_game.achievements);
        assert!(out_of_game.screenshots);
        assert_eq!(out_of_game.corner, ToastCorner::TopRight);

        let in_game = PopupPolicy::from_flags_and_rules(false, true, true, false, true, &rules);
        assert!(!in_game.allows(ToastKind::Chat));
        assert!(!in_game.allows(ToastKind::Steam(5, 1)));
        assert!(in_game.allows(ToastKind::Feedback));
        assert!(!in_game.achievements);
        assert!(in_game.screenshots);
        assert_eq!(in_game.corner, ToastCorner::TopRight);

        let fb = Toast::feedback_for_test("Screenshot saved", "", 10.0);
        let chat = Toast::chat_for_test("Alice", "Hi", 10.0);
        assert!(fb.is_feedback());
        assert!(!chat.is_feedback());
    }
}

struct SteamHandoffNotice {
    exit: bool,
    owner: model::SteamId,
    epoch: u64,
    consent: handoff::Consent,
    app_id: model::AppId,
    request_id: u64,
    reason: String,
    by_preference: bool,
}

struct DrawnSteamHandoff {
    exit: bool,
    owner: model::SteamId,
    app_id: model::AppId,
    request_id: u64,
    modal: egui::ModalResponse<(egui::Response, egui::Response)>,
    focus_accent: egui::Color32,
}

struct ActiveSteamHandoff {
    owner: model::SteamId,
    epoch: u64,
    app_id: model::AppId,
    reply: std::sync::mpsc::Receiver<client::SteamHandoffResult>,
}

#[derive(Default)]
struct SteamHandoffTracker {
    active: Option<ActiveSteamHandoff>,
}

impl SteamHandoffTracker {
    fn grant(&mut self, owner: model::SteamId, epoch: u64, app_id: model::AppId, request_id: u64,
        wake: impl Fn() + Send + Sync + 'static) -> client::SteamHandoffReply {
        let (feedback, reply) = client::SteamHandoffReply::channel(owner, epoch, app_id, request_id, wake);
        self.active = Some(ActiveSteamHandoff { owner, epoch, app_id, reply });
        feedback
    }

    fn clear(&mut self) { self.active = None; }

    fn clear_app(&mut self, app_id: model::AppId) {
        if self.active.as_ref().is_some_and(|h| h.app_id == app_id) { self.clear(); }
    }

    // An unscoped Error/GameStopped has no route into this receiver. Replacing
    // even a same-title request drops its old receiving endpoint.
    fn take_failure(&mut self, owner: model::SteamId, epoch: u64)
        -> Option<(model::AppId, client::HandoffFailureKind, Option<String>)>
    {
        let h = self.active.as_ref()?;
        if (h.owner, h.epoch) != (owner, epoch) { self.clear(); return None; }
        let app = h.app_id;
        let result = match h.reply.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
        };
        self.clear();
        result.map(|(kind, detail)| (app, kind, detail))
    }
}

struct AntiCheatNotice {
    app_id: model::AppId,
    install_dir: PathBuf,
    args: client::LaunchArgs,
    skip_cloud: bool,
}

/// Category of a web helper / WebKit / web request failure (`A06.05`, `A06.07`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WebFailureKind {
    HelperMissing,
    WebKitUnavailable,
    DisplayUnavailable,
    RendererCrashed,
    StartupFailed,
    RequestFailed(String),
}

/// Non-blocking banner surfaced when web helper / WebKit initialization or web
/// requests fail. Never blocks entering or browsing the local game library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WebFallbackBanner {
    pub kind: WebFailureKind,
    pub title: String,
    pub detail: String,
}

impl WebFallbackBanner {
    pub(crate) fn from_error(raw: &str) -> Option<Self> {
        let kind = classify_web_failure(raw)?;
        Some(Self::from_kind(kind))
    }

    pub(crate) fn from_kind(kind: WebFailureKind) -> Self {
        let (title, detail) = web_failure_banner_zh(&kind);
        Self { kind, title, detail }
    }

    /// Local pages that must always remain reachable even when web components fail.
    pub(crate) fn is_local_page(page: &str) -> bool {
        matches!(page, "library" | "downloads" | "settings" | "screenshots" | "servers")
    }

    /// When a web component fails while viewing a web-dependent page, fall back
    /// to the local game library (`"library"`). Never blocks local pages.
    pub(crate) fn fallback_page(current_page: &str) -> Option<&'static str> {
        (!Self::is_local_page(current_page)).then_some("library")
    }

    /// A web failure banner is strictly non-modal and must never block the local library.
    #[cfg(test)]
    pub(crate) const fn blocks_local_library(&self) -> bool {
        false
    }
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RootNoticeScope {
    owner: model::SteamId,
    login: u64,
    viewport: egui::ViewportId,
    frame: u64,
}

impl RootNoticeScope {
    fn immediately_follows(self, prior: Self) -> bool {
        self.owner == prior.owner
            && self.login == prior.login
            && self.viewport == prior.viewport
            && prior.frame.checked_add(1) == Some(self.frame)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootNotice {
    Critical(u8),
    Deferred,
    Web { armed: bool },
    Empty,
}

#[derive(Default)]
struct RootNoticeGate {
    critical_frame: Option<RootNoticeScope>,
    // The most recent real Web paint and whether it could accept input.
    web_frame: Option<(RootNoticeScope, bool)>,
}

impl RootNoticeGate {
    fn claim_critical(&mut self, scope: RootNoticeScope) {
        self.critical_frame = Some(scope);
        self.web_frame = None;
    }

    fn select(
        &mut self,
        scope: RootNoticeScope,
        critical: Option<u8>,
        web_pending: bool,
    ) -> RootNotice {
        if let Some(secs) = critical {
            self.claim_critical(scope);
            RootNotice::Critical(secs)
        } else if self.critical_frame == Some(scope) {
            RootNotice::Deferred
        } else if web_pending {
            let armed = self.web_frame.is_some_and(|(prior, was_armed)| {
                if prior == scope {
                    was_armed // Multiple layout passes are still the same input frame.
                } else {
                    scope.immediately_follows(prior)
                }
            });
            RootNotice::Web { armed }
        } else {
            self.web_frame = None;
            RootNotice::Empty
        }
    }
}

/// Return only the visible frame painted by this invocation. Shell uses it
/// directly, not an Area cached from a prior pass or a guessed battery rect.
fn show_root_notice<T>(
    ctx: &egui::Context,
    id: egui::Id,
    theme: &Theme,
    y_offset: f32,
    max_width: f32,
    border_width: f32,
    paint: impl FnOnce(&mut egui::Ui) -> T,
) -> (T, Option<egui::Rect>) {
    let safe = ctx.content_rect().shrink(4.0);
    let padding = 30.0 + 2.0 * border_width;
    let width = (safe.width() - padding).clamp(1.0, max_width);
    let xy = egui::pos2(
        (safe.center().x - (width + padding) / 2.0).max(safe.left()),
        (safe.top() + (y_offset - 4.0).min((safe.height() - 128.0).max(0.0))).max(safe.top()),
    );
    egui::Area::new(id)
        .fixed_pos(xy)
        .default_width(width + padding)
        .constrain(false)
        .order(egui::Order::Foreground)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(safe));
            let painted = ui.is_visible() && !ui.is_sizing_pass();
            let frame = egui::Frame::new()
                .fill(theme.raised)
                .stroke(egui::Stroke::new(border_width, theme.danger))
                .corner_radius(theme.corner())
                .inner_margin(egui::Margin { left: 16, right: 14, top: 10, bottom: 10 })
                .show(ui, |ui| {
                    ui.set_width(width);
                    paint(ui)
                });
            let rect = frame.response.rect.intersect(ui.clip_rect());
            let rect = (painted && rect.is_finite() && rect.is_positive()).then_some(rect);
            (frame.inner, rect)
        })
        .inner
}

fn root_notice_title(ui: &mut egui::Ui, theme: &Theme, title: &str) {
    ui.add(egui::Label::new(ui::widgets::text_semibold(
        format!("{}  {title}", ui::icons::WARNING),
        14.0,
        theme.text,
    )).wrap());
}

struct RootWebButtons {
    library: Option<egui::Response>,
    dismiss: egui::Response,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootWebAction {
    Dismiss,
    Library,
}

impl RootWebButtons {
    fn action(&self, armed: bool) -> Option<RootWebAction> {
        if !armed {
            None
        } else if self.dismiss.clicked() {
            Some(RootWebAction::Dismiss)
        } else if self.library.as_ref().is_some_and(|response| response.clicked()) {
            Some(RootWebAction::Library)
        } else {
            None
        }
    }
}

fn show_root_critical_notice(
    ctx: &egui::Context,
    theme: &Theme,
    secs: u8,
) -> (egui::Response, Option<egui::Rect>) {
    show_root_notice(
        ctx, egui::Id::unique("critical-battery-sleep-banner"), theme, 96.0, 520.0, 1.5,
        |ui| {
            root_notice_title(ui, theme, &i18n::t!("Critical battery — sleeping in {secs}s", secs = secs));
            let cancel = ui::widgets::button(ui, theme, None, i18n::t!("Cancel"),
                ui::widgets::Kind::Secondary, ui::widgets::Size::Sm);
            ui.add(egui::Label::new(i18n::t!("Press A, B or Esc to cancel sleep")).wrap());
            cancel
        },
    )
}

fn show_root_web_notice(
    ctx: &egui::Context,
    scope: RootNoticeScope,
    theme: &Theme,
    banner: &WebFallbackBanner,
    on_library: bool,
) -> (RootWebButtons, Option<egui::Rect>) {
    show_root_notice(
        ctx, egui::Id::new(("web-fallback-banner", scope.owner, scope.login)), theme, 48.0, 560.0, 1.0,
        |ui| {
            root_notice_title(ui, theme, &banner.title);
            let buttons = ui.horizontal_wrapped(|ui| {
                let library = (!on_library).then(|| ui.push_id("library", |ui|
                    ui::widgets::button(ui, theme, None, "进入本地游戏库",
                        ui::widgets::Kind::Primary, ui::widgets::Size::Sm)).inner);
                let dismiss = ui.push_id("dismiss", |ui|
                    ui::widgets::button(ui, theme, None, "关闭",
                        ui::widgets::Kind::Secondary, ui::widgets::Size::Sm)).inner;
                RootWebButtons { library, dismiss }
            }).inner;
            ui.add_space(4.0);
            ui.add(egui::Label::new(ui::widgets::text(&banner.detail, 12.5, theme.text_dim)).wrap());
            buttons
        },
    )
}

pub(crate) fn classify_web_failure(raw: &str) -> Option<WebFailureKind> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper == "ERROR SPAWN"
        || upper.contains("AURORA-HTML-HELPER")
        || upper.contains("LIBAURORA_HTMLSURFACE")
        || upper.contains("HTMLSURFACE")
    {
        return Some(WebFailureKind::HelperMissing);
    }
    if upper == "ERROR WEBKIT"
        || upper.contains("WEBKIT")
        || upper.contains("WEBVIEW2")
        || upper.contains("GTK 3")
    {
        return Some(WebFailureKind::WebKitUnavailable);
    }
    if upper == "ERROR DISPLAY" || upper.contains("GTK_INIT_CHECK") {
        return Some(WebFailureKind::DisplayUnavailable);
    }
    if upper == "ERROR RENDERER" || upper.contains("WEB PROCESS") {
        return Some(WebFailureKind::RendererCrashed);
    }
    if matches!(
        upper.as_str(),
        "ERROR STARTUP" | "ERROR PIPE" | "ERROR INPUT" | "ERROR WINDOW"
    ) {
        return Some(WebFailureKind::StartupFailed);
    }
    let sanitized = crate::login::sanitize_error_text(trimmed);
    let clean: String = sanitized
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(WebFailureKind::RequestFailed(clean))
    }
}

pub(crate) fn web_failure_banner_zh(kind: &WebFailureKind) -> (String, String) {
    match kind {
        WebFailureKind::HelperMissing => (
            "网页组件启动失败".into(),
            "未找到或无法启动网页辅助程序（aurora-html-helper）。已自动回退至本地游戏库，仍可正常浏览与启动已安装游戏。".into(),
        ),
        WebFailureKind::WebKitUnavailable => (
            "WebKit 网页组件不可用".into(),
            "当前环境缺少 WebKitGTK / GTK 3 运行库，网页视图未能加载。已回退至本地游戏库，不会阻塞本地游戏浏览与启动。".into(),
        ),
        WebFailureKind::DisplayUnavailable => (
            "网页组件无法连接显示服务".into(),
            "网页视图无法连接当前图形显示。已回退至本地游戏库，仍可正常管理与启动本地游戏。".into(),
        ),
        WebFailureKind::RendererCrashed => (
            "网页渲染进程已退出".into(),
            "网页子进程异常中止，已安全降级至本地游戏库。稍后可重新打开网页视图重试。".into(),
        ),
        WebFailureKind::StartupFailed => (
            "网页组件初始化失败".into(),
            "网页辅助进程未能完成初始化，已自动回退至本地游戏库，不影响本地游戏库访问。".into(),
        ),
        WebFailureKind::RequestFailed(reason) => (
            "网页请求失败，已回退本地库".into(),
            format!("无法加载在线网页内容（原因：{reason}）。您仍可不受阻碍地进入并浏览本地游戏库。"),
        ),
    }
}

// A real resume transition revokes the previous wake's consumer slots
// before the current edge can schedule a new display check or focus restore.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn retire_old_wake_targets<T>(focus: &mut bool, report: &mut Option<mpsc::Receiver<T>>) {
    *focus = false;
    *report = None;
}

/// Input-only clock settle belongs to an observed wake, not a real
/// prepare/settled action; retire only its stale targets and skip old drive.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn hold_wake_targets_for_clock_settle<T>(clock_settling: bool, focus: &mut bool,
    report: &mut Option<mpsc::Receiver<T>>) -> bool {
    if clock_settling {
        retire_old_wake_targets(focus, report);
    }
    clock_settling
}

#[cfg(test)]
#[test]
fn w52_clock_settle_holds_only_stale_wake_targets_until_settled() {
    let (old_tx, old_rx) = mpsc::channel::<u32>();
    let mut report = Some(old_rx);
    let mut focus = true;
    assert!(!hold_wake_targets_for_clock_settle(false, &mut focus, &mut report));
    assert!(focus && report.is_some());
    old_tx.send(10).unwrap();
    assert!(hold_wake_targets_for_clock_settle(true, &mut focus, &mut report));
    assert!(!focus && report.is_none());
    assert!(old_tx.send(11).is_err());
    assert!(hold_wake_targets_for_clock_settle(true, &mut focus, &mut report));
    // The existing actual settled action can publish a new current target;
    // normal drive immediately resumes, with no replay of the old one.
    let (new_tx, new_rx) = mpsc::channel();
    report = Some(new_rx);
    focus = true;
    assert!(!hold_wake_targets_for_clock_settle(false, &mut focus, &mut report));
    new_tx.send(12).unwrap();
    assert_eq!(report.as_ref().unwrap().try_recv(), Ok(12));
    assert!(focus);
}

#[cfg(test)]
#[test]
fn w52_resume_transition_retires_queued_health_and_one_shot_focus() {
    let (old_tx, old_rx) = mpsc::channel::<u32>();
    let mut report = Some(old_rx);
    let mut focus = true;
    old_tx.send(1).unwrap(); // response already queued before the next edge
    retire_old_wake_targets(&mut focus, &mut report);
    assert!(!focus && report.is_none());
    assert!(old_tx.send(2).is_err()); // a late health response has no consumer
    let (new_tx, new_rx) = mpsc::channel();
    report = Some(new_rx);
    focus = true; // current wake may publish its own fresh restoration
    new_tx.send(3).unwrap();
    assert!(focus);
    assert_eq!(report.as_ref().unwrap().try_recv(), Ok(3));
    retire_old_wake_targets(&mut focus, &mut report);
    assert!(!focus && report.is_none());
    assert!(new_tx.send(4).is_err());
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
struct WakeDisplayReport {
    input_stamp: Option<crate::odin_resume::InputStamp>,
    drm: crate::odin_sway::drm_probe::WakeDisplayStatus,
    sway: Option<crate::odin_sway::feedback::OutputSummary>,
    controller_health: Option<crate::odin_resume::recovery::ControllerDbusHealth>,
}

struct PendingThemeTexture {
    path: PathBuf,
    wrap_mode: egui::TextureWrapMode,
    rx: mpsc::Receiver<Result<egui::ColorImage, String>>,
}

#[cfg(any(target_os = "linux", test))]
mod voice_root_ptt {
    // App-side adapter for the PTT contract from SteamInRust
    // (0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8).
    // Copyright (c) 2026 SteamInRust contributors. MIT; see crates/voice/LICENSE.
    use egui::{Event, Key, Modifiers, PointerButton, RawInput, ViewportId};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Input {
        Key(Key),
        Mouse(PointerButton),
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) struct Binding {
        input: Input,
        name: &'static str,
    }

    impl Binding {
        pub(super) fn from_name(saved: &str) -> Option<Self> {
            if !client::voice::ptt::root_assignable(saved) {
                return None;
            }
            let name = client::voice::ptt::KEYS.iter().copied().find(|key| *key == saved)?;
            let input = match name {
                "MouseMiddle" => Input::Mouse(PointerButton::Middle),
                "Mouse4" => Input::Mouse(PointerButton::Extra1),
                "Mouse5" => Input::Mouse(PointerButton::Extra2),
                "Backquote" => Input::Key(Key::Backtick),
                // egui's key events cannot convey left/right modifier edges.
                "LeftCtrl" | "RightCtrl" | "LeftShift" | "RightShift" | "LeftAlt" | "RightAlt" => return None,
                _ => Input::Key(Key::from_name(name)?),
            };
            Some(Self { input, name })
        }

        fn edge(self, event: &Event) -> Option<(bool, bool)> {
            match (self.input, event) {
                (Input::Key(want), Event::Key { physical_key: Some(key), pressed, repeat, .. })
                    if want == *key => Some((*pressed, *repeat)),
                (Input::Mouse(want), Event::PointerButton { button, pressed, .. })
                    if want == *button => Some((*pressed, false)),
                _ => None,
            }
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) struct Scope {
        pub(super) call: model::voice::VoiceCallScope,
        pub(super) capture_revision: u64,
        pub(super) binding: Binding,
    }

    #[derive(Debug, Eq, PartialEq)]
    pub(super) enum Change {
        Reset,
        Key(&'static str, bool),
    }

    #[derive(Clone, Copy)]
    struct Press {
        binding: Binding,
        captured: bool,
    }

    #[derive(Default)]
    pub(super) struct RootPtt {
        scope: Option<Scope>,
        published: Option<Binding>,
        #[cfg(target_os = "linux")]
        generation: Option<u64>,
        // Retain only supported, actually delivered root input edges, including
        // unconsumed presses before PTT is enabled or rebound. Raw egui-winit
        // repeat is not populated yet; an observed down never re-arms a new scope.
        presses: Vec<Press>,
    }

    impl RootPtt {
        pub(super) fn scope(&self) -> Option<Scope> { self.scope }

        fn clear_scope(&mut self) {
            self.scope = None;
            self.published = None;
        }

        #[cfg(target_os = "linux")]
        pub(super) fn retire_native(&mut self) {
            self.clear_scope();
            self.generation = None;
            client::voice::ptt::retire_root();
        }

        #[cfg(target_os = "linux")]
        pub(super) fn before_native_navigation(
            &mut self,
            ctx: &egui::Context,
            raw: &mut RawInput,
            binding: Option<Binding>,
            scope: Option<Scope>,
            sampled_generation: u64,
        ) -> bool {
            use client::voice::ptt;
            if raw.viewport_id != ViewportId::ROOT {
                return false;
            }
            if self.generation != Some(sampled_generation) {
                // Never forget the physical level/consumed releases when an
                // actor cuts or regrants this same account and call.
                self.clear_scope();
            }
            // eframe calls the hook before egui applies the new batch. Only
            // the matching viewport can supply the previous held modifiers.
            let held_modifiers = crate::bigpicture::input::root_voice_held_modifiers(ctx, raw);
            let mut generation = Some(sampled_generation);
            let pressed = self.before_navigation(raw, held_modifiers, binding, scope, |change, next| {
                let Some(current) = generation else { return false };
                match change {
                    Change::Reset => {
                        // Compare-and-replace, never fetch a new generation after
                        // a concurrent actor reset and replay this old batch.
                        generation = ptt::replace_root_binding(current, next);
                        generation.is_some()
                    }
                    Change::Key(key, down) => {
                        let accepted = ptt::publish_root(current, key, down);
                        if !accepted {
                            generation = None;
                        }
                        accepted
                    }
                }
            });
            self.generation = generation;
            pressed
        }

        // The optional binding accompanies Reset only. The real adapter
        // commits the epoch transition and binding together before any edge.
        fn before_navigation(
            &mut self,
            raw: &mut RawInput,
            held_modifiers: Option<Modifiers>,
            binding: Option<Binding>,
            scope: Option<Scope>,
            mut emit: impl FnMut(Change, Option<&'static str>) -> bool,
        ) -> bool {
            if raw.viewport_id != ViewportId::ROOT {
                return false;
            }
            let closing = raw.viewports.get(&ViewportId::ROOT).is_some_and(|root| {
                root.close_requested() || root.focused == Some(false) || root.minimized == Some(true)
            });
            let blurred = raw.events.iter().any(|event| matches!(event, Event::WindowFocused(false)));
            let refocused = raw.events.iter().any(|event| matches!(event, Event::WindowFocused(true)));
            // A delivered native batch is the unit of authorization. PointerGone
            // defeats even the first mouse down, in either order, but is not
            // a keyboard focus change.
            let pointer_gone = raw.events.iter().any(|event| matches!(event, Event::PointerGone));
            let scope_mouse = scope.is_some_and(|s| matches!(s.binding.input, Input::Mouse(_)));
            let held_mouse = self.published.is_some_and(|b| matches!(b.input, Input::Mouse(_)));
            let focused = raw.focused && !closing && !blurred
                && !crate::bigpicture::BigPicture::root_voice_batch_blocked(raw, held_modifiers);
            let active = if focused && !(pointer_gone && scope_mouse) { scope } else { None };
            if self.scope != active || (pointer_gone && (scope_mouse || held_mouse)) {
                self.clear_scope();
                if emit(Change::Reset, active.map(|s| s.binding.name)) {
                    self.scope = active;
                }
            }
            let mut fresh_press = false;
            raw.events.retain(|event| {
                if let Some(i) = self.presses.iter().position(|press| press.binding.edge(event).is_some()) {
                    let press = self.presses[i];
                    if press.binding.edge(event).is_some_and(|(down, _)| !down) {
                        self.presses.remove(i);
                        if self.published == Some(press.binding) {
                            self.published = None;
                            if !emit(Change::Key(press.binding.name, false), None) {
                                self.clear_scope();
                            }
                        }
                    }
                    // Suppress both edges of the same consumed press; don't
                    // steal the release of an earlier press passed to egui.
                    return !press.captured;
                }
                // Observe only bounded canonical root edges; no global input
                // monitor. A press passed to navigation stays unconsumed until
                // its matching release even if PTT is enabled/rebound meanwhile.
                let Some(observed) = binding.filter(|b| b.edge(event).is_some()).or_else(||
                    client::voice::ptt::KEYS.iter().filter_map(|name| Binding::from_name(name))
                        .find(|b| b.edge(event).is_some())) else { return true };
                let Some((down, repeat)) = observed.edge(event) else { return true };
                if !down {
                    return true;
                }
                let eligible = focused && !refocused && !repeat && binding == Some(observed)
                    && self.scope.is_some_and(|scope| scope.binding == observed);
                let captured = eligible && emit(Change::Key(observed.name, true), None);
                self.presses.push(Press { binding: observed, captured });
                if captured {
                    fresh_press = true;
                    self.published = Some(observed);
                } else if eligible {
                    // The actor's newer reset wins: don't mark an edge held
                    // or consume it as an accepted PTT press.
                    self.clear_scope();
                }
                !captured
            });
            fresh_press
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn scope(name: &str, owner: model::SteamId) -> Scope {
            Scope { call: model::voice::VoiceCallScope {
                session: model::voice::VoiceSessionScope { account: owner, epoch: 1 },
                generation: 1, target: model::voice::CallTarget::Friend(42),
            }, capture_revision: 1, binding: Binding::from_name(name).unwrap() }
        }

        fn key(key: Key, physical_key: Option<Key>, pressed: bool, repeat: bool) -> Event {
            Event::Key { key, physical_key, pressed, repeat, modifiers: egui::Modifiers::NONE }
        }

        fn mouse(button: PointerButton, pressed: bool) -> Event {
            Event::PointerButton { button, pressed, pos: egui::Pos2::ZERO, modifiers: egui::Modifiers::NONE }
        }

        fn frame(ptt: &mut RootPtt, scope: Option<Scope>, binding: Binding, focused: bool, events: Vec<Event>)
            -> (Vec<Event>, Vec<Change>)
        {
            let mut raw = RawInput { focused, events, ..Default::default() };
            let mut out = Vec::new();
            ptt.before_navigation(&mut raw, Some(Modifiers::NONE), Some(binding), scope, |e, _| { out.push(e); true });
            (raw.events, out)
        }

        #[test]
        fn w28_root_regrant_requires_fresh_release_press_and_same_scope_holds() {
            let first = scope("V",7);
            let mut ptt = RootPtt::default();
            let down = key(Key::V,Some(Key::V),true,false);
            let up = key(Key::V,Some(Key::V),false,false);
            // Before an explicit grant a held root press passes through. The
            // fresh authority scope must not claim that old physical hold.
            let (_, out) = frame(&mut ptt,None,first.binding,true,vec![down.clone()]);
            assert!(out.is_empty());
            let (_, out) = frame(&mut ptt,Some(first),first.binding,true,vec![down.clone()]);
            assert_eq!(out,vec![Change::Reset]);
            let (_, out) = frame(&mut ptt,Some(first),first.binding,true,vec![up.clone(),down.clone()]);
            assert_eq!(out,vec![Change::Key("V",true)]);
            // Actual fault recovery leaves the authority scope identical, so
            // the hold is not reset; no extra down is published.
            let (_, out) = frame(&mut ptt,Some(first),first.binding,true,vec![down.clone()]);
            assert!(out.is_empty());
            // Same call and binding, but revoked/regranted capture generation.
            let new = Scope { capture_revision: first.capture_revision+1, ..first };
            let (_, out) = frame(&mut ptt,Some(new),new.binding,true,vec![down.clone()]);
            assert_eq!(out,vec![Change::Reset]);
            let (_, out) = frame(&mut ptt,Some(new),new.binding,true,vec![up,down]);
            assert_eq!(out,vec![Change::Key("V",true)]);
            let (_, out) = frame(&mut ptt,None,new.binding,false,vec![]);
            assert_eq!(out,vec![Change::Reset]);
        }

        #[test]
        fn w08_ptt_root_mouse_edges_are_exclusive_to_the_active_binding() {
            for (name, button) in [("Mouse4", PointerButton::Extra1), ("Mouse5", PointerButton::Extra2)] {
                let scope = scope(name, 7);
                let mut ptt = RootPtt::default();
                let other = mouse(PointerButton::Primary, true);
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true,
                    vec![mouse(button, true), mouse(button, true), other.clone(), mouse(button, false)]);
                assert_eq!(left, vec![other]);
                assert_eq!(out, vec![Change::Reset, Change::Key(name, true), Change::Key(name, false)]);
                let (left, out) = frame(&mut ptt, None, scope.binding, true,
                    vec![mouse(button, true), mouse(button, false)]);
                assert_eq!(left.len(), 2);
                assert_eq!(out, vec![Change::Reset]);
            }
        }

        #[test]
        fn w08_ptt_root_focus_loss_blocks_raw_repeat_until_release() {
            let scope = scope("V", 7);
            let mut ptt = RootPtt::default();
            let press = key(Key::V, Some(Key::V), true, false);
            let release = key(Key::V, Some(Key::V), false, false);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![press.clone()]);
            assert_eq!(out, vec![Change::Reset, Change::Key("V", true)]);
            // Loss and re-entry may be coalesced while RawInput::focused is true.
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true,
                vec![Event::WindowFocused(false), Event::WindowFocused(true), press.clone()]);
            assert_eq!(out, vec![Change::Reset]);
            let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![press.clone()]);
            assert!(left.is_empty());
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![release, press]);
            assert_eq!(out, vec![Change::Key("V", true)]);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, false, vec![]);
            assert_eq!(out, vec![Change::Reset]);
        }

        #[test]
        fn w08_ptt_secondary_cannot_open_or_clear_root_and_pointer_loss_closes_it() {
            let scope = scope("Mouse4", 7);
            let press = mouse(PointerButton::Extra1, true);
            let release = mouse(PointerButton::Extra1, false);
            let mut ptt = RootPtt::default();
            let mut secondary = RawInput {
                viewport_id: ViewportId::from_hash_of("w08-ptt-test"),
                focused: false,
                events: vec![press.clone(), Event::WindowFocused(false)],
                ..Default::default()
            };
            let mut out = Vec::new();
            assert!(!ptt.before_navigation(&mut secondary, Some(Modifiers::NONE), Some(scope.binding), Some(scope), |e, _| { out.push(e); true }));
            assert!(out.is_empty());
            assert_eq!(secondary.events.len(), 2);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![press.clone()]);
            assert_eq!(out, vec![Change::Reset, Change::Key("Mouse4", true)]);
            let mut out = Vec::new();
            ptt.before_navigation(&mut secondary, Some(Modifiers::NONE), Some(scope.binding), Some(scope), |e, _| { out.push(e); true });
            assert!(out.is_empty());
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![Event::PointerGone, press.clone()]);
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![release, press]);
            assert_eq!(out, vec![Change::Reset, Change::Key("Mouse4", true)]);
        }

        #[test]
        fn w08_ptt_root_rebinding_preserves_old_release_and_never_transmits_old_down() {
            let first = scope("V", 7);
            let other_owner = scope("V", 8);
            let mut ptt = RootPtt::default();
            let synthetic = key(Key::V, None, true, false);
            let press = key(Key::V, Some(Key::V), true, false);
            let release = key(Key::V, Some(Key::V), false, false);
            let (left, out) = frame(&mut ptt, None, first.binding, true, vec![press.clone()]);
            assert_eq!(left.len(), 1);
            assert!(out.is_empty());
            let (left, out) = frame(&mut ptt, Some(first), first.binding, true, vec![release.clone(), synthetic, press.clone()]);
            assert_eq!(left.len(), 2);
            assert_eq!(out, vec![Change::Reset, Change::Key("V", true)]);
            let (left, out) = frame(&mut ptt, Some(other_owner), other_owner.binding, true, vec![press.clone()]);
            assert!(left.is_empty());
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(other_owner), other_owner.binding, true, vec![release, press]);
            assert_eq!(out, vec![Change::Key("V", true)]);
            assert!(Binding::from_name("LeftCtrl").is_none());
            assert!(Binding::from_name("not-a-binding").is_none());
        }

        #[test]
        fn w08_ptt_same_account_target_new_generation_requires_new_edge() {
            let first = scope("V", 7);
            let mut next = first;
            next.call.generation += 1;
            let mut reauth = next;
            reauth.call.session.epoch += 1;
            let press = key(Key::V, Some(Key::V), true, false);
            let release = key(Key::V, Some(Key::V), false, false);
            let mut ptt = RootPtt::default();
            let (_, out) = frame(&mut ptt, Some(first), first.binding, true, vec![press.clone()]);
            assert_eq!(out, vec![Change::Reset, Change::Key("V", true)]);
            let (left, out) = frame(&mut ptt, Some(next), next.binding, true, vec![press.clone()]);
            assert!(left.is_empty());
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(reauth), reauth.binding, true, vec![press.clone()]);
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(reauth), reauth.binding, true, vec![release, press]);
            assert_eq!(out, vec![Change::Key("V", true)]);
        }

        #[test]
        fn w08_ptt_enable_or_rebind_does_not_steal_a_preexisting_held_key() {
            let scope = scope("V", 7);
            let mut ptt = RootPtt::default();
            let press = key(Key::V, Some(Key::V), true, false);
            let release = key(Key::V, Some(Key::V), false, false);
            let mut raw = RawInput { focused: true, events: vec![press.clone()], ..Default::default() };
            let mut out = Vec::new();
            assert!(!ptt.before_navigation(&mut raw, Some(Modifiers::NONE), None, None, |e, _| { out.push(e); true }));
            assert_eq!(raw.events, vec![press.clone()]);
            assert!(out.is_empty());
            let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![press.clone()]);
            assert_eq!(left, vec![press.clone()]);
            assert_eq!(out, vec![Change::Reset]);
            let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![release.clone(), press]);
            assert_eq!(left, vec![release]);
            assert_eq!(out, vec![Change::Key("V", true)]);
        }

        #[test]
        fn w22_first_mouse_down_and_pointer_departure_never_publish() {
            let scope = scope("Mouse4", 7);
            let press = mouse(PointerButton::Extra1, true);
            let release = mouse(PointerButton::Extra1, false);
            for first in [true, false] {
                let mut ptt = RootPtt::default();
                let events = if first { vec![Event::PointerGone, press.clone()] }
                    else { vec![press.clone(), Event::PointerGone] };
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, events.clone());
                assert_eq!(left, events);
                assert_eq!(out, vec![Change::Reset]);
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![press.clone()]);
                assert_eq!(left, vec![press.clone()]);
                assert_eq!(out, vec![Change::Reset]);
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![release.clone(), press.clone()]);
                assert_eq!(left, vec![release.clone()]);
                assert_eq!(out, vec![Change::Key("Mouse4", true)]);
            }
        }

        #[test]
        fn w22_pointer_departure_is_not_keyboard_blur_and_nav_batch_is_reserved() {
            let scope = scope("V", 7);
            let down = key(Key::V, Some(Key::V), true, false);
            let up = key(Key::V, Some(Key::V), false, false);
            let tab = key(Key::Tab, Some(Key::Tab), true, false);
            let mut ptt = RootPtt::default();
            let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![Event::PointerGone, down.clone()]);
            assert_eq!(left, vec![Event::PointerGone]);
            assert_eq!(out, vec![Change::Reset, Change::Key("V", true)]);
            let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![up, down.clone(), tab.clone()]);
            assert_eq!(left, vec![down, tab]);
            assert_eq!(out, vec![Change::Reset]);
        }

        #[test]
        fn w33_root_ptt_blocks_actual_modifier_batches_until_a_new_edge() {
            let scope = scope("V", 7);
            let down = key(Key::V, Some(Key::V), true, false);
            let up = key(Key::V, Some(Key::V), false, false);
            let alt = Event::ModifiersChanged(Modifiers::ALT);
            let neutral = Event::ModifiersChanged(Modifiers::NONE);
            let modified_key = Event::Key {
                key: Key::V,
                physical_key: Some(Key::V),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            };
            let modified_release = Event::PointerButton {
                button: PointerButton::Middle,
                pressed: false,
                pos: egui::Pos2::ZERO,
                modifiers: Modifiers::CTRL,
            };
            let modified_wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 1.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: Modifiers::CTRL,
            };
            for (held, events) in [
                (Some(Modifiers::CTRL), vec![down.clone()]),
                (None, vec![down.clone()]),
                (Some(Modifiers::NONE), vec![alt.clone(), neutral.clone(), down.clone()]),
                (Some(Modifiers::NONE), vec![down.clone(), alt, neutral]),
                (Some(Modifiers::NONE), vec![modified_key]),
                (Some(Modifiers::NONE), vec![down.clone(), modified_release]),
                (Some(Modifiers::NONE), vec![modified_wheel, down.clone()]),
            ] {
                let mut ptt = RootPtt::default();
                let mut raw = RawInput { focused: true, events: events.clone(), ..Default::default() };
                let mut out = Vec::new();
                assert!(!ptt.before_navigation(&mut raw, held, Some(scope.binding), Some(scope), |event, _| {
                    out.push(event);
                    true
                }));
                assert!(out.is_empty());
                assert_eq!(raw.events, events);
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![down.clone()]);
                assert_eq!(left, vec![down.clone()]);
                assert_eq!(out, vec![Change::Reset]);
                let (left, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![up.clone(), down.clone()]);
                assert_eq!(left, vec![up.clone()]);
                assert_eq!(out, vec![Change::Key("V", true)]);
            }
        }

        #[test]
        fn w22_rejected_actor_epoch_does_not_capture_or_rearm_held_repeat() {
            let scope = scope("Mouse4", 7);
            let down = mouse(PointerButton::Extra1, true);
            let up = mouse(PointerButton::Extra1, false);
            let mut ptt = RootPtt::default();
            let mut raw = RawInput { focused: true, events: vec![down.clone()], ..Default::default() };
            assert!(!ptt.before_navigation(&mut raw, Some(Modifiers::NONE), Some(scope.binding), Some(scope), |change, _| {
                !matches!(change, Change::Key(_, true))
            }));
            assert_eq!(raw.events, vec![down.clone()]);
            assert!(ptt.scope().is_none());
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![down.clone()]);
            assert_eq!(out, vec![Change::Reset]);
            let (_, out) = frame(&mut ptt, Some(scope), scope.binding, true, vec![up, down]);
            assert_eq!(out, vec![Change::Key("Mouse4", true)]);
        }

        #[test]
        fn w08_ptt_each_canonical_key_has_a_real_root_binding() {
            use client::voice::ptt;
            let roots: Vec<_> = ptt::root_keys().collect();
            assert!(!roots.is_empty());
            assert_eq!(ptt::PAD_KEYS, &["PadL3", "PadR3"]);
            for name in ptt::KEYS {
                if ptt::PAD_KEYS.contains(name) {
                    // The native controller adapter owns these real press/release
                    // inputs. They must never acquire a keyboard/mouse fallback.
                    assert!(Binding::from_name(name).is_none(), "pad routed through root keys: {name}");
                    assert!(!roots.contains(name), "pad exposed in the root key picker: {name}");
                } else {
                    assert_eq!(Binding::from_name(name).is_some(), ptt::root_assignable(name),
                        "root mapping and assignment policy disagree: {name}");
                    assert!(roots.contains(name), "saved root mapping omitted from compatibility set: {name}");
                }
            }
            assert_eq!(Binding::from_name("Backquote").unwrap().edge(
                &key(Key::Backtick, Some(Key::Backtick), true, false)), Some((true, false)));
        }
    }
}

// A typed native-launcher evidence marker is not a failure or stop. Only
// the very next FIFO event can claim it, across logic/paint boundaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeLauncherExitNotice {
    owner: model::SteamId,
    epoch: u64,
    login_generation: u64,
    app_id: model::AppId,
    playing_revision: u64,
    reason: client::NativeLauncherReason,
}

impl NativeLauncherExitNotice {
    fn same_login(self, state: &client::State, login_generation: u64) -> bool {
        state.phase == client::state::Phase::LoggedIn
            && self.owner != 0 && self.owner == state.steam_id
            && self.epoch != 0 && self.epoch == state.launch_epoch
            && self.login_generation != 0 && self.login_generation == login_generation
    }

    fn before_stop(self, state: &client::State, login_generation: u64, app_id: model::AppId) -> bool {
        self.same_login(state, login_generation) && self.app_id != 0 && self.app_id == app_id
            && state.playing == Some(app_id) && self.playing_revision != 0
            && self.playing_revision == state.playing_revision
    }

    fn committed_stop(self, state: &client::State, login_generation: u64, prior_play_revision: u64) -> bool {
        self.same_login(state, login_generation) && self.playing_revision == prior_play_revision
            && state.playing.is_none() && state.playing_revision == prior_play_revision.wrapping_add(1)
    }

    // Localized, factual launcher-only copy; never infer a game crash, OOM,
    // abnormal game exit or a preparation failure from a numeric code/signal.
    fn text(self, lang: i18n::Lang, game: &str) -> (String, String) {
        use client::NativeLauncherReason::{Code, Signal};
        let (title, code, signal) = match lang {
            i18n::Lang::SimplifiedChinese => ("游戏启动器已退出", "启动器退出码", "启动器终止信号"),
            i18n::Lang::French => ("Le lanceur du jeu s’est fermé", "Code de sortie du lanceur", "Signal d’arrêt du lanceur"),
            i18n::Lang::Spanish => ("El lanzador del juego se cerró", "Código de salida del lanzador", "Señal de terminación del lanzador"),
            i18n::Lang::Russian => ("Программа запуска игры завершилась", "Код выхода программы запуска", "Сигнал завершения программы запуска"),
            i18n::Lang::English => ("Game launcher exited", "Launcher exit code", "Launcher termination signal"),
        };
        let (label, value) = match self.reason { Code(n) => (code, n), Signal(n) => (signal, n) };
        (title.into(), format!("{game} — {label}: {value}"))
    }
}

#[derive(Default)]
struct NativeLauncherExitGate {
    pending: Option<NativeLauncherExitNotice>,
}

impl NativeLauncherExitGate {
    fn clear(&mut self) { self.pending = None; }

    fn observe(
        &mut self, state: &client::State, event: &Event, login_generation: u64, eligible: bool,
    ) -> Option<NativeLauncherExitNotice> {
        let prior = self.pending.take();
        if !eligible { return None; }
        match event {
            Event::NativeLauncherExit { owner, epoch, app_id, reason } => {
                let abnormal = match *reason {
                    client::NativeLauncherReason::Code(n) => n != 0,
                    client::NativeLauncherReason::Signal(n) => n > 0,
                };
                let notice = NativeLauncherExitNotice {
                    owner: *owner, epoch: *epoch, login_generation, app_id: *app_id,
                    playing_revision: state.playing_revision, reason: *reason,
                };
                if abnormal && notice.before_stop(state, login_generation, *app_id) {
                    self.pending = Some(notice);
                }
                None
            }
            Event::GameStopped { app_id } => prior.filter(|n| n.before_stop(state, login_generation, *app_id)),
            // Even an unrelated data or rejected local read between the
            // marker and stop breaks adjacency; no search of later events.
            _ => None,
        }
    }
}

/// Token-free lifecycle of a requested tray restore. While the tray exists,
/// at most five remap attempts belong to the same request, one second apart.
/// A genuinely lost tray keeps the old one-second self-recovery cadence:
/// otherwise a detached root would have no remaining way back.
#[derive(Default)]
struct TrayRestore {
    retry_at: Option<std::time::Instant>,
    attempts: u8,
    attention_claimed: bool,
    last_attached_gesture_frame: Option<u64>,
    // Time of the last observed gesture boundary, not an expiry / debounce timer.
    gestures_retired_at: Option<std::time::Instant>,
    // A Weak holds no native window alive; it does keep the allocation identity
    // unambiguous if the old surface disappears and another is already attached.
    #[cfg(any(target_os = "linux", test))]
    root: Option<std::sync::Weak<dyn std::any::Any + Send + Sync>>,
}

const TRAY_RESTORE_ATTEMPTS: u8 = 5;
const TRAY_RESTORE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Default, PartialEq, Eq)]
struct TrayRestoreTick {
    show: bool,
    repaint_after: Option<std::time::Duration>,
}

impl TrayRestore {
    fn clear_retry(&mut self) {
        self.retry_at = None;
        self.attempts = 0;
    }

    fn retire_gestures(&mut self, now: std::time::Instant) {
        if self.gestures_retired_at.is_none_or(|previous| now > previous) {
            self.gestures_retired_at = Some(now);
            // The old root's accepted frame must not suppress a new real gesture
            // on its replacement, even if hidden logic has not advanced egui.
            self.last_attached_gesture_frame = None;
        }
        // Do not replenish the remap budget or grant an attention fallback.
    }

    #[cfg(any(target_os = "linux", test))]
    fn root_witness<T: Send + Sync + 'static>(
        root: Option<&std::sync::Arc<T>>,
    ) -> Option<std::sync::Weak<dyn std::any::Any + Send + Sync>> {
        root.map(|window| -> std::sync::Weak<dyn std::any::Any + Send + Sync> {
            let witness = std::sync::Arc::downgrade(window);
            witness
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn observe_root<T: Send + Sync + 'static>(
        &mut self, root: Option<&std::sync::Arc<T>>, now: std::time::Instant,
    ) {
        let next = Self::root_witness(root);
        let changed = match (&self.root, &next) {
            (None, None) => false,
            (Some(old), Some(new)) => !old.ptr_eq(new),
            _ => true,
        };
        if changed {
            self.root = next;
            self.retire_gestures(now);
        }
    }

    fn hide(&mut self, now: std::time::Instant) {
        self.clear_retry();
        self.attention_claimed = false;
        self.last_attached_gesture_frame = None;
        self.retire_gestures(now);
    }

    fn note_attempt(&mut self, now: std::time::Instant) {
        self.attempts = self.attempts.saturating_add(1);
        self.retry_at = Some(now + TRAY_RESTORE_INTERVAL);
    }

    fn explicit(
        &mut self,
        wayland: bool,
        attached: bool,
        frame: u64,
        requested_at: std::time::Instant,
        now: std::time::Instant,
    ) -> bool {
        if !wayland {
            return true; // X11 / Windows behavior stays frozen.
        }
        if requested_at > now || self.gestures_retired_at.is_some_and(|cut| requested_at <= cut) {
            return false; // The user gesture belongs to a retired owner / root.
        }
        if attached {
            self.clear_retry();
            if self.last_attached_gesture_frame == Some(frame) {
                return false;
            }
            self.last_attached_gesture_frame = Some(frame);
        } else {
            self.last_attached_gesture_frame = None;
            // In-flight / duplicate click cannot restart the one-shot attempt
            // or replace the backend's pending token. After the budget and
            // final interval expire, a genuinely new click may try again.
            if self.attempts != 0
                && (self.attempts < TRAY_RESTORE_ATTEMPTS || self.retry_at.is_some_and(|at| requested_at < at || now < at))
            {
                return false;
            }
            self.clear_retry();
            self.note_attempt(now);
        }
        true
    }

    fn tick(
        &mut self,
        now: std::time::Instant,
        wayland: bool,
        attached: bool,
        hidden: bool,
        tray_available: bool,
        focused: bool,
    ) -> TrayRestoreTick {
        if attached {
            self.clear_retry();
            if hidden || focused {
                self.attention_claimed = false;
            }
            return TrayRestoreTick { show: hidden && !tray_available, repaint_after: None };
        }
        self.last_attached_gesture_frame = None;
        if hidden && tray_available || !wayland && tray_available {
            self.clear_retry();
            return TrayRestoreTick::default();
        }
        if tray_available && self.attempts >= TRAY_RESTORE_ATTEMPTS {
            return TrayRestoreTick::default();
        }
        let show = self.retry_at.is_none_or(|at| now >= at);
        if show {
            self.note_attempt(now);
        }
        let repaint_after = if tray_available && self.attempts >= TRAY_RESTORE_ATTEMPTS {
            None
        } else {
            self.retry_at.map(|at| at.saturating_duration_since(now))
        };
        TrayRestoreTick { show, repaint_after }
    }

    fn claim_attention(
        &mut self,
        wayland: bool,
        attached: bool,
        focused: bool,
        quiet: bool,
        activation: crate::tray::ActivationDispatch,
    ) -> bool {
        if !wayland || !attached {
            return false;
        }
        if focused {
            self.attention_claimed = false;
            return false;
        }
        if !activation.allows_attention_fallback() {
            // Already handed off/enqueued/uncertain: don't stack a second
            // request on top of that gesture, even on a duplicate click.
            self.attention_claimed = true;
            return false;
        }
        if quiet || self.attention_claimed {
            return false;
        }
        self.attention_claimed = true;
        true
    }
}

#[cfg(test)]
mod tray_restore_tests {
    use super::*;
    use crate::tray::ActivationDispatch::*;
    use std::time::{Duration, Instant};

    #[test]
    fn m47k_delayed_callback_cannot_cross_observed_root_or_owner_boundary() {
        use std::sync::Arc;
        let origin = Instant::now();
        let at = |n| origin + Duration::from_millis(n);
        let first = Arc::new(0);
        let second = Arc::new(0); // equal content; different attachment
        let mut r = TrayRestore {
            root: TrayRestore::root_witness(Some(&first)), ..Default::default()
        };
        r.observe_root(Some(&Arc::clone(&first)), at(2));
        assert!(r.explicit(true, true, 1, at(1), at(2))); // same window, even if delayed
        r.observe_root(Some(&second), at(4));
        assert!(!r.explicit(true, true, 1, at(3), at(5)));
        assert!(!r.explicit(true, true, 1, at(4), at(5))); // timestamp tie is unproven
        assert!(r.explicit(true, true, 1, at(5), at(5))); // new root in the same egui frame
        r.retire_gestures(at(3)); // late observation must not clear current dedup
        assert!(!r.explicit(true, true, 1, at(5), at(5)));
        r.observe_root::<i32>(None, at(6));
        assert!(!r.explicit(true, false, 3, at(5), at(7)));
        r.observe_root::<i32>(None, at(7));
        assert!(r.explicit(true, false, 3, at(7), at(7))); // real detached click can remap
        let retry_at = r.retry_at;
        r.retire_gestures(at(8));
        assert_eq!((r.attempts, r.retry_at), (1, retry_at)); // retirement is not a retry
        r.observe_root(Some(&first), at(9));
        r.retire_gestures(at(6)); // older observation cannot reopen the retired interval
        assert!(!r.explicit(true, true, 4, at(8), at(10)));
        assert!(r.explicit(true, true, 4, at(10), at(10)));
        assert!(!r.explicit(true, true, 4, at(10), at(10))); // same-frame dedup remains
        assert!(r.explicit(false, true, 4, at(1), at(10))); // unrelated backends unchanged
    }

    #[test]
    fn m40l_tray_attached_fallback_is_once_and_never_claims_focus() {
        let mut r = TrayRestore::default();
        let now = Instant::now();
        for receipt in [QueuedForReattach, Dispatched, DispatchUnconfirmed] {
            r.hide(now);
            assert!(!r.claim_attention(true, true, false, false, receipt));
            assert!(!r.claim_attention(true, true, false, false, NotDispatched));
        }
        r.hide(now);
        assert!(!r.claim_attention(false, true, false, false, NotDispatched));
        assert!(!r.claim_attention(true, false, false, false, NotDispatched));
        assert!(!r.claim_attention(true, true, true, false, NotDispatched));
        assert!(!r.claim_attention(true, true, false, true, InvalidToken));
        assert!(r.claim_attention(true, true, false, false, InvalidToken));
        assert!(!r.claim_attention(true, true, false, false, NotDispatched));
        assert!(!r.tick(now, true, true, false, true, false).show);
        assert!(!r.claim_attention(true, true, false, false, NotDispatched));
        assert!(!r.tick(now, true, true, false, true, true).show);
        assert!(r.claim_attention(true, true, false, false, NotDispatched));
    }

    #[test]
    fn m40l_tray_available_failed_reattach_has_bounded_one_second_attempts() {
        let mut r = TrayRestore::default();
        let now = Instant::now();
        let sec = Duration::from_secs(1);
        assert!(r.explicit(true, false, 0, now, now));
        assert!(!r.explicit(true, false, 0, now, now));
        assert_eq!(r.tick(now, true, false, false, true, false),
            TrayRestoreTick { show: false, repaint_after: Some(sec) });
        for attempt in 1..TRAY_RESTORE_ATTEMPTS {
            let t = now + sec * u32::from(attempt);
            assert!(!r.explicit(true, false, 0, t, t)); // duplicate click cannot reset the budget
            assert!(r.tick(t, true, false, false, true, false).show);
            assert!(!r.tick(t, true, false, false, true, false).show);
        }
        assert_eq!(r.attempts, TRAY_RESTORE_ATTEMPTS);
        assert_eq!(r.tick(now + sec * 100, true, false, false, true, false), TrayRestoreTick::default());
        assert!(!r.explicit(true, false, 0, now + sec * 2, now + sec * 100)); // delayed old click after exhaustion
        let fresh = now + sec * 101;
        assert!(r.explicit(true, false, 0, fresh, fresh)); // new gesture after exhaustion
        assert_eq!(r.attempts, 1);
    }

    #[test]
    fn m40l_tray_recovery_rehide_loss_and_stale_requests() {
        let mut r = TrayRestore::default();
        let now = Instant::now();
        let sec = Duration::from_secs(1);
        assert!(r.explicit(true, false, 0, now, now));
        assert_eq!(r.tick(now + sec, true, true, false, true, false), TrayRestoreTick::default());
        assert_eq!(r.attempts, 0); // actual attachment ends recovery
        assert!(r.explicit(true, true, 7, now + sec, now + sec));
        assert!(!r.explicit(true, true, 7, now + sec, now + sec));
        r.hide(now + sec * 2);
        assert!(!r.explicit(true, false, 8, now + sec, now + sec * 3));
        assert_eq!(r.tick(now + sec * 10, true, false, true, true, false), TrayRestoreTick::default());
        // A lost tray must still recover the hidden root, without any click.
        assert!(r.tick(now + sec * 10, true, false, true, false, false).show);
        assert!(!r.tick(now + sec * 10, true, false, false, false, false).show);
        for n in 11..30 {
            assert!(r.tick(now + sec * n, true, false, false, false, false).show);
        }
        // Returning tray bounds the failed recovery, actual attach clears it.
        assert_eq!(r.tick(now + sec * 30, true, false, false, true, false), TrayRestoreTick::default());
        assert_eq!(r.tick(now + sec * 31, true, true, false, true, true), TrayRestoreTick::default());
        let fresh = now + sec * 32;
        assert!(r.explicit(true, true, 8, fresh, fresh));
        assert!(r.claim_attention(true, true, false, false, NotDispatched));
        // X11 attached lost-tray and original non-Wayland gates unchanged.
        assert!(r.tick(fresh, false, true, true, false, false).show);
        assert_eq!(r.tick(fresh, false, false, false, true, false), TrayRestoreTick::default());
        assert!(r.explicit(false, true, 8, now, fresh));
    }
}

// Ordinary inventory refresh and an explicit Installed Files rescan use
// the same library worker, but only the exact latter receipt can discharge
// its UI wait. The inventory is global, not owned by a Properties visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum InstalledScanState { Idle, Requested, Unconfirmed }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalReloadStamp {
    sequence: u64,
    installed_owner: Option<(u64,u64)>,
}

#[derive(Clone, Copy, Debug)]
struct InstalledScanFlight<V> {
    stamp: LocalReloadStamp,
    viewport: V,
    frame: u64,
    requested_at: f64,
    dispatched: bool,
    failed: bool,
}

struct LocalReloadTracker<V> {
    next: u64,
    published: u64,
    installed: Option<InstalledScanFlight<V>>,
}
impl<V> Default for LocalReloadTracker<V> {
    fn default() -> Self { Self { next: 0, published: 0, installed: None } }
}
impl<V: Copy + Eq> LocalReloadTracker<V> {
    fn next_stamp(&mut self, installed_owner: Option<(u64,u64)>) -> Option<LocalReloadStamp> {
        self.next = self.next.checked_add(1)?;
        Some(LocalReloadStamp { sequence: self.next, installed_owner })
    }
    fn state(&self, owner: Option<(u64,u64)>, now: f64) -> InstalledScanState {
        let Some(flight) = self.installed.filter(|f| owner.is_some() && f.stamp.installed_owner == owner)
            else { return InstalledScanState::Idle; };
        if !flight.failed && now.is_finite() && now >= flight.requested_at
            && now < flight.requested_at + 15.0 {
            InstalledScanState::Requested
        } else { InstalledScanState::Unconfirmed }
    }
    fn reserve(&mut self, owner: (u64,u64), viewport: V, frame: u64, now: f64) -> bool {
        if owner.0 == 0 || owner.1 == 0 || !now.is_finite()
            || self.state(Some(owner),now) == InstalledScanState::Requested { return false; }
        let Some(stamp) = self.next_stamp(Some(owner)) else { return false; };
        self.installed=Some(InstalledScanFlight {
            stamp,viewport,frame,requested_at:now,dispatched:false,failed:false
        });
        true
    }
    fn take_reserved(&mut self, owner: Option<(u64,u64)>, viewport: V, frame: u64) -> Option<LocalReloadStamp> {
        let flight=self.installed.as_mut()?;
        if owner.is_none() || owner!=flight.stamp.installed_owner || viewport!=flight.viewport
            || frame!=flight.frame || flight.dispatched || flight.failed { return None; }
        flight.dispatched=true;
        Some(flight.stamp)
    }
    fn retire_installed(&mut self) { self.installed=None; }
    fn complete(&mut self, stamp: LocalReloadStamp, owner: Option<(u64,u64)>, success: bool) -> bool {
        // Generic results may publish, but never release Installed Files.
        // Reject any stale publication (even if it arrives in the same drain).
        let publish=success && stamp.sequence!=0 && stamp.sequence<=self.next
            && stamp.sequence>self.published;
        if stamp.installed_owner.is_some() {
            let Some(flight)=self.installed.as_mut() else{return false;};
            if flight.stamp!=stamp || owner!=stamp.installed_owner || !flight.dispatched
                || flight.failed {return false;}
            if !publish {flight.failed=true; return false;}
            self.installed=None;
        }
        if publish {self.published=stamp.sequence;}
        publish
    }
}

struct LocalReloadReceipt {
    stamp: LocalReloadStamp,
    snapshot: Option<LocalState>,
}

#[cfg(test)]
pub(crate) fn test_installed_scan_tracker_contract(){
    use InstalledScanState::*;
    let owner=(7,1);
    let mut tracker=LocalReloadTracker::<u8>::default();
    assert_eq!(tracker.state(Some(owner),10.0),Idle);
    assert!(tracker.reserve(owner,3,1,10.0));
    assert!(!tracker.reserve(owner,3,2,10.2));
    assert!(tracker.take_reserved(Some(owner),4,1).is_none());
    assert!(tracker.take_reserved(Some(owner),3,2).is_none());
    let r1=tracker.take_reserved(Some(owner),3,1).unwrap();
    assert!(tracker.take_reserved(Some(owner),3,1).is_none());
    assert_eq!(tracker.state(Some(owner),10.2),Requested);
    let generic=tracker.next_stamp(None).unwrap();
    assert!(tracker.complete(generic,Some(owner),true));
    assert_eq!(tracker.state(Some(owner),10.3),Requested);
    assert_eq!(tracker.state(Some(owner),25.0),Unconfirmed);
    assert!(tracker.reserve(owner,3,2,25.1));
    let r2=tracker.take_reserved(Some(owner),3,2).unwrap();
    assert_ne!(r1,r2);
    assert!(tracker.complete(r2,Some(owner),true));
    assert_eq!(tracker.state(Some(owner),25.2),Idle);
    assert!(!tracker.complete(r1,Some(owner),true));
    assert!(!tracker.complete(generic,Some(owner),true));
    assert!(tracker.reserve(owner,3,3,26.0));
    let failed=tracker.take_reserved(Some(owner),3,3).unwrap();
    assert!(!tracker.complete(failed,Some(owner),false));
    assert_eq!(tracker.state(Some(owner),26.1),Unconfirmed);
    assert!(!tracker.complete(failed,Some(owner),true));
    assert!(tracker.reserve(owner,3,4,26.2));
    let old=tracker.take_reserved(Some(owner),3,4).unwrap();
    tracker.retire_installed();
    assert!(!tracker.complete(old,Some((7,2)),true));
    assert_eq!(tracker.state(Some((7,2)),26.3),Idle);
    assert!(!tracker.complete(old,Some(owner),true));
    assert!(tracker.reserve((7,2),3,5,27.0));
    let r3=tracker.take_reserved(Some((7,2)),3,5).unwrap();
    let newer_generic=tracker.next_stamp(None).unwrap();
    assert!(tracker.complete(newer_generic,Some((7,2)),true));
    assert_eq!(tracker.state(Some((7,2)),27.1),Requested);
    assert!(!tracker.complete(r3,Some((7,2)),true));
    assert_eq!(tracker.state(Some((7,2)),27.2),Unconfirmed);
}

#[cfg(test)]
#[test]
fn m46i_local_reload_order_exact_receipts(){test_installed_scan_tracker_contract();}

pub struct SteamApp {
    native_launcher_exit: NativeLauncherExitGate,
    client_lifecycle: std::cell::RefCell<client_lifecycle::Controller>,
    client_lifecycle_ctx: egui::Context,
    client_lifecycle_session: u64,
    #[cfg(target_os = "linux")]
    voice_ptt: voice_root_ptt::RootPtt,
    power_backdrop: crate::bigpicture::steam_ui::modal_backdrop_gl::PowerBackdrop,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    drm_root_quiet: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    drm_root_return: crate::bigpicture::frame_pacer::RootReturnWake,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) resume: Option<crate::odin_resume::Monitor>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    resume_recovery: crate::odin_resume::recovery::Recovery,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    wake_display_rx: Option<mpsc::Receiver<WakeDisplayReport>>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pending_wake_focus_restore: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    discard_resume_input: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    recheck_viewport: bool,
    power_sleep_policy_cache: crate::bigpicture::system::display_ergonomics::PowerSleepPolicyCache,
    idle_power_state: crate::bigpicture::system::display_ergonomics::IdlePowerState,
    battery_guard: crate::bigpicture::system::display_ergonomics::BatteryGuard,
    last_power_policy_tick: Option<std::time::Instant>,
    last_policy_rev: u64,
    last_sleep_inhibit_status: String,
    critical_battery_banner_secs: Option<u8>,
    root_notice_gate: RootNoticeGate,
    pending_policy_sleep: PendingPolicySleep,
    last_manual_sleep_releasing: bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    last_download_mode_request: bool,
    pub(crate) _rt: tokio::runtime::Runtime,
    pub client: Client,
    events: mpsc::Receiver<(Event, Option<crate::bigpicture::FamilyReceiptStamp>)>,
    pub state: State,
    content_language: &'static str,
    pub local: LocalState,
    #[allow(dead_code)]
    pub(crate) local_rev: u64,
    #[allow(dead_code)]
    pub(crate) apps_rev: u64,
    #[allow(dead_code)]
    pub(crate) player_games_rev: u64,
    local_reload: std::cell::RefCell<LocalReloadTracker<egui::ViewportId>>,
    local_tx: mpsc::Sender<LocalReloadReceipt>,
    local_rx: mpsc::Receiver<LocalReloadReceipt>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    boot_net: Option<odin_boot_net::Wait>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    boot_media: Option<odin_boot_media::Watch>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    boot_media_started: bool,
    pub registry: Registry,
    pub prefs: Prefs,
    pub(crate) chat_tab_restore_session: chat_tab_restore::Session,
    #[cfg(target_os = "linux")]
    compatibility_preferences: CompatibilityPreferences,
    pub saved: Vec<SavedAccount>,
    saved_tx: mpsc::Sender<Vec<SavedAccount>>,
    saved_rx: mpsc::Receiver<Vec<SavedAccount>>,
    initial_saved_pending: bool,
    startup_offline_probe: Option<StartupOfflineProbe>,
    #[cfg(test)]
    startup_offline_test_inspect: Option<StartupOfflineTestInspect>,
    startup_boot: std::time::Instant,
    startup_scheduler: crate::bigpicture::startup_scheduler::StartupScheduler,
    theme_init_rx: Option<mpsc::Receiver<(themes::ThemeManager, Option<String>)>>,
    theme_init_spawned: bool,
    /// First launch: the language picker is showing, with this one picked.
    pub ask_language: Option<i18n::Lang>,
    pub login: crate::login::LoginForm,
    pub toasts: Vec<Toast>,
    pub(crate) replay_exit_notice: Option<crate::bigpicture::ReplayExitNotice>,
    replay_navigation: Option<ReplayNavigationProof>,
    // Keep the one consumed proof solely to revoke a worker on a later
    // privacy/account/expiry boundary. It can never arm a second action.
    replay_navigation_claim: Option<bool>, // true = native, false = launcher
    friend_presence: FriendPresenceFeed,
    pub friend_filter: String,
    /// An open friend dialog (nickname, server info, remove, block) and the
    /// window it belongs to.
    pub friend_dialog: Option<(egui::ViewportId, crate::shell::FriendDialog)>,
    /// Back/forward navigation stacks of (page, arg).
    pub back: Vec<(String, Option<String>)>,
    pub forward: Vec<(String, Option<String>)>,
    pub current_arg: Option<String>,
    pub overlay: crate::overlay::Overlay,
    pub demo: bool,
    pub activate: Option<Activate>,
    /// Set by "Exit" so closing really quits instead of hiding to the tray.
    pub exiting: bool,
    /// "A download is in progress, exit anyway?" is showing.
    confirm_exit: bool,
    exit_confirm_state: ExitConfirmState,
    /// True after login until the initial persisted download queue is observed.
    download_queue_restore_pending: bool,
    window_mode: Option<WindowMode>,
    pub(crate) bigpicture: crate::bigpicture::BigPicture,
    // One read-only inventory subscription for the ROOT badge and local notices.
    header_controller_observer: Option<crate::bigpicture::steam_ui::chrome::HeaderControllerObserver>,
    controller_notice_sound: crate::bigpicture::nav_sound::ControllerNoticeSound,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    controller_native_route: Option<(
        crate::bigpicture::steam_ui::chrome::ControllerNativeKey,
        Option<crate::odin_sway::game_input::ForegroundProof>,
        f64,
    )>,
    pub(crate) recording_ui: client_lifecycle::RecordingUiLifecycle,
    #[cfg(target_os = "linux")]
    pub(crate) recording_trim: crate::bigpicture::RecordingTrimJobs,
    /// Middle-click autoscroll, like a browser.
    autoscroll: crate::autoscroll::AutoScroll,
    /// When the last frame started (for the 60 fps cap).
    last_frame: Option<std::time::Instant>,
    /// A window size waiting to be centered once the monitor size is known.
    center_window: Option<[f32; 2]>,
    /// A window size asked for but not reached yet: (size, resizable, frames
    /// waited).
    pending_size: Option<([f32; 2], bool, u32)>,
    /// True once the current window mode has been clamped against `monitor_size`.
    monitor_clamped: bool,
    /// Last `ViewportCommand::IMEAllowed` state sent to suppress OS virtual keyboards while Aurora's OSK is active.
    last_ime_allowed: Option<bool>,
    pub tray: crate::tray::Tray,
    taskbar: crate::taskbar::Taskbar,
    flags: crate::builtin::settings::SharedFlags,
    pub friends_window: crate::friends_window::FriendsWindow,
    client_wakes: ClientWakeRoutes,
    links: std::sync::mpsc::Receiver<crate::links::LinkRequest>,
    pub(crate) launch_progress: crate::launch_popup::LaunchProgress,
    pub launch_popup: Option<crate::launch_popup::LaunchPopup>,
    anti_cheat_notices: VecDeque<AntiCheatNotice>,
    steam_handoffs: VecDeque<SteamHandoffNotice>,
    pub(crate) web_fallback: Option<WebFallbackBanner>,
    steam_handoff_tracker: SteamHandoffTracker,
    /// Links waiting for sign-in to finish.
    pending_links: Vec<String>,
    /// Main window is hidden in the tray.
    hidden: bool,
    tray_restore: TrayRestore,
    pending_memory_trim: u8,
    applied_theme: Option<Theme>,
    applied_zoom: f32,
    pub themes: SharedThemeManager,
    pub library_layout: SharedLibraryLayout,
    resolved_snapshot: Option<themes::ResolvedTheme>,
    synced_revision: u64,
    preferences_revision: Option<u64>,
    applied_fonts_key: Option<String>,
    bg_tex: Option<(PathBuf, egui::TextureWrapMode, egui::TextureHandle)>,
    bg_tex_pending: Option<PendingThemeTexture>,
    bg_tex_failed: Option<(PathBuf, egui::TextureWrapMode)>,
    logo_tex: Option<(PathBuf, egui::TextureWrapMode, egui::TextureHandle)>,
    logo_tex_pending: Option<PendingThemeTexture>,
    logo_tex_failed: Option<(PathBuf, egui::TextureWrapMode)>,
    last_hot_reload_check: f64,
    native_appearance: Option<themes::native::NativeAppearanceWatcher>,
    #[cfg(target_os = "linux")]
    native_appearance_probe_until: Option<f64>,
    applied_native_artwork: Option<Arc<ui::native_style::NativeControlArtwork>>,
    drained_in_logic: bool,
    last_synced_active_game_app_id: Option<model::AppId>,
    // Root event generations survive multiple logout/start events between draws.
    qam_login_generation: u64,
    qam_game_instance: u64,
    qam_report_draft: Option<(u64, u64, String)>,
}

#[cfg(test)]
mod w24_native_launcher_exit_tests {
    use super::*;
    use client::NativeLauncherReason::{Code, Signal};

    fn running() -> client::State {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 8;
        state.launch_epoch = 3;
        state.playing = Some(42);
        state.playing_revision = 7;
        state
    }

    fn marker(reason: client::NativeLauncherReason) -> Event {
        Event::NativeLauncherExit { owner: 8, epoch: 3, app_id: 42, reason }
    }

    #[test]
    fn w24_native_launcher_marker_only_adjacent_committed_stop_once() {
        for reason in [Code(137), Signal(9)] {
            let mut gate = NativeLauncherExitGate::default();
            let mut state = running();
            let event = marker(reason);
            assert!(gate.observe(&state, &event, 5, true).is_none());
            state.apply(&event);
            assert_eq!(state.playing, Some(42));
            assert_eq!(state.playing_revision, 7);
            // Between drains with no event there is no loss of FIFO adjacency.
            let stop = Event::GameStopped { app_id: 42 };
            let notice = gate.observe(&state, &stop, 5, true).unwrap();
            let prior = state.playing_revision;
            assert!(!notice.committed_stop(&state, 5, prior));
            state.apply(&stop);
            assert!(notice.committed_stop(&state, 5, prior));
            assert!(!notice.committed_stop(&state, 6, prior));
            assert!(!notice.committed_stop(&state, 5, prior + 1));
            assert!(gate.observe(&state, &stop, 5, true).is_none());
            assert!(gate.observe(&state, &event, 5, true).is_none());
            assert!(gate.observe(&state, &stop, 5, true).is_none());
            let (title, body) = notice.text(i18n::Lang::English, "Fixture");
            assert_eq!(title, "Game launcher exited");
            match reason {
                Code(137) => assert_eq!(body, "Fixture — Launcher exit code: 137"),
                Signal(9) => assert_eq!(body, "Fixture — Launcher termination signal: 9"),
                _ => unreachable!(),
            }
            let (_, zh) = notice.text(i18n::Lang::SimplifiedChinese, "测试");
            assert!(zh.contains("启动器") && !zh.contains("崩溃"));
        }
    }

    #[test]
    fn w24_native_launcher_marker_denies_stale_or_invalid_and_interrupted_receipts() {
        let stop = Event::GameStopped { app_id: 42 };
        let state = running();
        let mut gate = NativeLauncherExitGate::default();
        for event in [
            marker(Code(0)), marker(Signal(0)), marker(Signal(-1)),
            Event::NativeLauncherExit { owner: 9, epoch: 3, app_id: 42, reason: Code(137) },
            Event::NativeLauncherExit { owner: 8, epoch: 2, app_id: 42, reason: Code(137) },
            Event::NativeLauncherExit { owner: 8, epoch: 3, app_id: 43, reason: Code(137) },
        ] {
            assert!(gate.observe(&state, &event, 5, true).is_none());
            assert!(gate.observe(&state, &stop, 5, true).is_none());
        }
        assert!(gate.observe(&state, &marker(Code(137)), 5, false).is_none());
        assert!(gate.observe(&state, &stop, 5, true).is_none());
        assert!(gate.observe(&state, &marker(Code(137)), 0, true).is_none());
        assert!(gate.observe(&state, &stop, 5, true).is_none());

        for intervening in [
            Event::Unhandled { emsg: 7, name: "fixture".into() },
            Event::GameStarted { app_id: 42 }, // same AppId, new instance
            Event::GameStopped { app_id: 43 },
            Event::LaunchEpoch { owner: 8, epoch: 4 },
            Event::LoggedIn { steam_id: 8, account: "fixture".into() },
            Event::Link(client::Link::Offline),
        ] {
            let mut state = running();
            assert!(gate.observe(&state, &marker(Code(137)), 5, true).is_none());
            assert!(gate.observe(&state, &intervening, 5, true).is_none());
            state.apply(&intervening);
            assert!(gate.observe(&state, &stop, 5, true).is_none());
        }

        // Rejected event path clears the receipt even without State.apply.
        assert!(gate.observe(&state, &marker(Code(137)), 5, true).is_none());
        gate.clear();
        assert!(gate.observe(&state, &stop, 5, true).is_none());
        // A generation change outside the drain is checked independently.
        assert!(gate.observe(&state, &marker(Code(137)), 5, true).is_none());
        assert!(gate.observe(&state, &stop, 6, true).is_none());
        let mut changed = running();
        assert!(gate.observe(&changed, &marker(Code(137)), 5, true).is_none());
        changed.playing_revision += 1;
        assert!(gate.observe(&changed, &stop, 5, true).is_none());
        // An ordinary or intentionally stopped game has no marker and no notice.
        assert!(gate.observe(&state, &stop, 5, true).is_none());
    }
}

// Only localized read results are filtered. Never drop mutation receipts or unlock events.
fn content_reply_matches(event: &Event, current: &str) -> bool {
    use client::hub::Response;
    match event {
        Event::Achievements { language, .. }
        | Event::Hub(Response::Item { language, .. }
            | Response::Guide { language, .. }
            | Response::UserFileGames { language, .. }
            | Response::Achievements { language, .. }) => language == current,
        // Both stamped recommendation events must reach State in FIFO order,
        // even across a content-language change. Dropping a newer admission
        // for a different language could let an older result become current.
        // State checks owner/epoch/attempt and its view checks the language.
        Event::StoreRecsStarted(_) | Event::StoreRecommendations { .. } => true,
        _ => true,
    }
}

fn bump_state_revs(
    e: &Event,
    prev_steam_id: model::SteamId,
    apps_rev: &mut u64,
    player_games_rev: &mut u64,
) {
    match e {
        Event::Apps(_) => *apps_rev = apps_rev.wrapping_add(1),
        Event::PlayerGames { .. } => *player_games_rev = player_games_rev.wrapping_add(1),
        Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. } => {
            *apps_rev = apps_rev.wrapping_add(1);
            *player_games_rev = player_games_rev.wrapping_add(1);
        }
        Event::LoggedIn { steam_id, .. } if prev_steam_id != *steam_id => {
            *apps_rev = apps_rev.wrapping_add(1);
            *player_games_rev = player_games_rev.wrapping_add(1);
        }
        _ => {}
    }
}

fn is_odin_session() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && std::env::var_os("AURORA_ODIN_SESSION").as_deref() == Some(std::ffi::OsStr::new("1"))
}

fn skip_pending_size_spin(fullscreen: bool, viewport_fullscreen: bool, odin_session: bool) -> bool {
    fullscreen || viewport_fullscreen || odin_session
}

fn clear_localized_reads(state: &mut State) {
    state.achievement_list.clear();
    state.achievement_refresh_failed.clear();
    state.hub.items.clear();
    state.hub.guides.clear();
    state.hub.user_file_games.clear();
    state.hub.achievements.clear();
}

#[test]
fn content_language_filters_late_read_replies_only() {
    use client::hub::Response;
    let mut s = State::default();
    let list = |lang: &str| Event::Achievements {
        app_id: 7, language: lang.into(), result: Ok(Vec::new()),
    };
    let guide = |lang: &str| Event::Hub(Response::Guide {
        file_id: 9, language: lang.into(), result: Err(lang.into()),
    });
    s.apply(&list("french"));
    s.apply(&guide("french"));
    assert!(s.achievement_list.contains_key(&7) && s.hub.guides.contains_key(&9));
    clear_localized_reads(&mut s);
    assert!(!s.achievement_list.contains_key(&7) && !s.hub.guides.contains_key(&9));
    for e in [guide("schinese"), list("schinese"), guide("french"), list("french")] {
        if content_reply_matches(&e, "schinese") { s.apply(&e); }
    }
    assert!(matches!(s.hub.guides.get(&9), Some(Err(reason)) if reason == "schinese"));
    assert!(s.achievement_list.contains_key(&7));
    assert!(!content_reply_matches(&list("french"), "schinese"));
    assert!(content_reply_matches(&Event::Hub(Response::Voted { file_id: 9, up: true, result: Ok(()) }), "schinese"));
}

fn instance_link_receiver(
    preview_active: bool,
    isolated: bool,
    listen: impl FnOnce() -> std::sync::mpsc::Receiver<crate::links::LinkRequest>,
) -> std::sync::mpsc::Receiver<crate::links::LinkRequest> {
    if crate::instance_links_allowed(preview_active, isolated) {
        listen()
    } else {
        // A closed local receiver cannot bind the shared port or write the
        // production instance token. Do not invoke the listener at all.
        std::sync::mpsc::channel().1
    }
}

// A saved-account disk read is data, not a fresh login decision. Reconcile
// only the speculative splash installed by the constructor; never change a
// manual attempt's form, or a card/notice that now owns the screen.
fn initial_saved_splash_can_submit(
    login: &mut crate::login::LoginForm,
    state: &client::State,
    preferred: Option<&str>,
    wants_offline: bool,
    uninterrupted: bool,
) -> bool {
    let Some(preferred) = preferred else { return false };
    let speculative = login.signing_in.as_deref() == Some(preferred)
        && login.saved_focus.is_none()
        && !login.adding && !login.submitted && !login.cancelling
        && !login.manual_connection_retry
        && login.offline_once == crate::login::OfflineOnce::Normal
        && login.loading_offline == wants_offline;

    if !speculative {
        return false;
    }
    if uninterrupted && state.phase == Phase::LoggedOut && state.steam_id == 0
        && state.link == client::Link::Online
        && login.connection_error.is_none()
        && login.recovery_notice.is_none()
        && login.sign_in_notice.is_none()
    {
        // A default Online transport flag is not authentication. This only
        // admits the original startup attempt; the client decides the result.
        return true;
    }
    login.signing_in = None;
    login.loading_offline = false;
    login.splash_offline_ready = false;
    false
}

fn interrupts_initial_saved_splash(event: &Event) -> bool {
    matches!(event,
        Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
        | Event::QrChallenge { .. } | Event::ConnectionError { .. }
        | Event::LoginFailed(_) | Event::LoginCancelled
        | Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }))
}

// A startup-only readiness result is not authorization to open a cache. It
// belongs to one saved owner and either the originating splash or its exact
// admitted actor failure card. Looping, login dispatch and disk data stay out.
struct StartupOfflineProbe {
    owner: u64,
    account: String,
    visit: StartupOfflineVisit,
    result: tokio::sync::oneshot::Receiver<bool>,
}

#[derive(Clone, Copy)]
enum StartupOfflineVisit {
    Splash { visit: u64, attempt: Option<u64> },
    Failure(u64),
}

#[cfg(test)]
type StartupOfflineTestInspect = Arc<dyn Fn(u64, &str) -> bool + Send + Sync>;

fn spawn_startup_offline_probe(
    rt: &tokio::runtime::Runtime,
    ctx: &egui::Context,
    owner: u64,
    account: String,
    inspect: impl FnOnce(u64, &str) -> bool + Send + 'static,
) -> tokio::sync::oneshot::Receiver<bool> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let ctx = ctx.clone();
    rt.spawn(async move {
        if tx.is_closed() { return; }
        // A worker failure is also a negative answer and must wake the card.
        // Changing visits does not wait for an in-flight filesystem call.
        let ready = tokio::task::spawn_blocking(move || inspect(owner, &account))
            .await.unwrap_or(false);
        if tx.send(ready).is_ok() {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    });
    rx
}

// The two isolated child tests run with the platform's ordinary test stack.
// Store large fixtures across a ready await so the replay borrows heap storage.
// Allocate the unpolled future in a separate frame before invoking its constructor.
#[cfg(test)]
#[inline(never)]
fn with_desktop_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
    use std::future::Future;
    use std::task::{Context, Waker};

    #[inline(never)]
    fn storage<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    let mut fixture = storage(make, visit);
    assert!(fixture.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
}

#[cfg(test)]
mod initial_saved_splash_tests {
    use super::*;
    use crate::login::{LoginForm, OfflineOnce, RecoveryIntent};
    use crate::offline_ui::{ConnectionError, SignInNotice};

    fn cold(offline: bool) -> LoginForm {
        let mut login = LoginForm::default();
        login.signing_in = Some("fixture".into());
        login.loading_offline = offline;
        login
    }

    const BOOT_OFFLINE_CHILD: &str = "AURORA_TEST_W53_BOOT_OFFLINE_CHILD";
    const BOOT_OFFLINE_TEST: &str =
        "app::initial_saved_splash_tests::w53_boot_offline_readiness_never_blocks_root_or_borrows_old_splash";
    const BOOT_OFFLINE_OK: &str = "w53_boot_offline_fixture_complete";

    fn saved(owner: u64, name: &str) -> SavedAccount {
        SavedAccount {
            steam_id: owner, account_name: name.into(), persona_name: name.into(),
            avatar_hash: None, refresh_token: String::new(), guard_data: None,
        }
    }

    struct BootOfflineFixture<'a> {
        ctx: egui::Context,
        app: &'a mut SteamApp,
        feed: mpsc::Sender<(Event, Option<crate::bigpicture::FamilyReceiptStamp>)>,
        commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
        textures: crate::test_textures::FrameTextures,
    }

    fn with_boot_offline(
        lang: i18n::Lang,
        scale: f32,
        run: impl FnOnce(BootOfflineFixture<'_>),
    ) {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(scale);
        ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
        super::with_desktop_fixture(
            || SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| {
                assert!(app.demo, "fixture constructor did not isolate the actor");
                i18n::set_language(lang);
                let (tx, commands) = tokio::sync::mpsc::unbounded_channel();
                app.client = Client::from_sender(tx);
                app.demo = false; // Only after replacing the demo with a command recorder.
                app.registry = Registry::default();
                app.login = cold(false);
                app.prefs.auto_login = Some("fixture".into());
                app.prefs.ask_account = false;
                app.prefs.wants_offline = false;
                app.prefs.auto_offline = false;
                app.ask_language = None;
                let (tx, rx) = mpsc::channel();
                app.saved_tx = tx;
                app.saved_rx = rx; // Constructor's worker cannot replace the synthetic rows.
                let (feed, events) = mpsc::channel();
                app.events = events;
                run(BootOfflineFixture {
                    ctx: ctx.clone(), app, feed, commands, textures: Default::default(),
                });
            },
        );
    }

    impl BootOfflineFixture<'_> {

        fn block_inspection(&mut self) -> (mpsc::Receiver<(u64, String)>, mpsc::Sender<bool>, Arc<std::sync::atomic::AtomicUsize>) {
            let (entered, witness) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let gate = Mutex::new(gate);
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = Arc::clone(&calls);
            self.app.startup_offline_test_inspect = Some(Arc::new(move |owner, account| {
                assert_eq!(counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst), 0);
                entered.send((owner, account.to_owned())).unwrap();
                gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(false)
            }));
            (witness, release, calls)
        }

        fn frame(&mut self, escape: bool) -> Vec<String> {
            let mut events = Vec::new();
            if escape {
                events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None,
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            }
            let mut output = self.ctx.run_ui(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720.0, 450.0))),
                events, focused: true, ..Default::default()
            }, |ui| {
                let ctx = ui.ctx().clone();
                self.app.drain_events(&ctx, &mut Vec::new());
                crate::login::show(self.app, ui);
                self.app.finish_startup_root_frame(&ctx, true);
            });
            self.textures.finish(&mut output);
            fn collect(shape: &egui::Shape, labels: &mut Vec<String>) {
                match shape {
                    egui::Shape::Text(text) => labels.push(text.galley.job.text.clone()),
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, labels)),
                    _ => {}
                }
            }
            let mut labels = Vec::new();
            for shape in &output.shapes { collect(&shape.shape, &mut labels); }
            labels
        }

        fn take_commands(&mut self) -> Vec<Command> {
            let mut result = Vec::new();
            while let Ok(cmd) = self.commands.try_recv() {
                if matches!(&cmd, Command::LoginSaved { .. } | Command::CancelLogin | Command::StartOffline { .. }) {
                    result.push(cmd);
                }
            }
            result
        }

        fn start(&mut self) -> Vec<String> {
            self.app.saved_tx.send(vec![saved(7, "fixture")]).unwrap();
            self.frame(false)
        }

        fn finish_inspection(&mut self) -> Vec<String> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while self.app.startup_offline_probe.is_some() {
                assert!(std::time::Instant::now() < deadline, "readiness not consumed");
                self.frame(false);
                std::thread::yield_now();
            }
            self.frame(false) // Paint the result on the next ROOT frame.
        }
    }

    #[test]
    fn w53_boot_offline_readiness_never_blocks_root_or_borrows_old_splash() {
        if std::env::var_os(BOOT_OFFLINE_CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "--nocapture", BOOT_OFFLINE_TEST, "--", "--demo", "--no-local"])
                .env(BOOT_OFFLINE_CHILD, "1").env("AURORA_ISOLATED_PROBE", "1")
                .env_remove("AURORA_ODIN_SESSION").env_remove("AURORA_SWAY_PID").env_remove("SWAYSOCK");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT", "TMP", "TEMP", "TMPDIR"] {
                child.env(key, home.path());
            }
            let output = child.output().unwrap();
            assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains(BOOT_OFFLINE_OK),
                "{output:?}");
            return;
        }
        assert!(std::env::args().any(|arg| arg == "--demo"));
        assert!(std::env::args().any(|arg| arg == "--no-local"));
        let _profile = client::store::begin_demo_preview(["--demo", "--no-local", "--no-auto-login"]).unwrap().unwrap();
        store::disable_for_preview().unwrap();

        use i18n::Lang::{English, SimplifiedChinese};
        for (lang, scale, ready) in [
            (English, 1.0, true), (English, 1.5, false),
            (SimplifiedChinese, 1.0, false), (SimplifiedChinese, 1.5, true),
        ] {
            with_boot_offline(lang, scale, |mut f| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { f.app.boot_net = Some(odin_boot_net::Wait::expired_for_test("fixture", 7)); }
                let (entered, release, calls) = f.block_inspection();
                let labels = f.start();
                assert_eq!(entered.recv_timeout(std::time::Duration::from_secs(1)).unwrap(), (7, "fixture".to_owned()));
                assert!(f.app.startup_scheduler.is_first_frame_painted());
                assert!(f.app.startup_offline_probe.is_some(), "still waiting on worker after painted ROOT");
                let cancel = i18n::tr_for_language(lang, "Cancel");
                let offline = i18n::tr_for_language(lang, "Start in offline mode");
                assert!(labels.iter().any(|label| label == cancel), "{lang:?}/{scale}: {labels:?}");
                assert!(!labels.iter().any(|label| label == offline));
                // ARM obtains this exact command from its actual post-frame
                // route gate; other platforms submit directly in saved-load.
                assert!(matches!(f.take_commands().as_slice(), [Command::LoginSaved { account }] if account == "fixture"));
                f.app.saved_tx.send(vec![saved(7, "fixture")]).unwrap();
                f.frame(false);
                assert!(f.take_commands().is_empty(), "saved-list refresh must not reissue login");
                release.send(ready).unwrap();
                let labels = f.finish_inspection();
                assert_eq!(labels.iter().any(|label| label == offline), ready, "{lang:?}/{scale}: {labels:?}");
                assert!(f.take_commands().is_empty(), "readiness alone cannot authorize offline or login");
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
            });
        }

        for revocation in ["cancel", "replacement", "duplicate", "exit", "login"] {
            with_boot_offline(English, 1.0, |mut f| {
                let (entered, release, _) = f.block_inspection();
                f.start();
                entered.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
                f.take_commands();
                match revocation {
                    "cancel" => {
                        f.frame(true); // Real ROOT input executes the production Cancel handler.
                        assert!(matches!(f.take_commands().as_slice(), [Command::CancelLogin]));
                    }
                    "replacement" => {
                        f.app.saved_tx.send(vec![saved(8, "other")]).unwrap();
                        f.app.prefs.auto_login = Some("other".into());
                        f.app.login.signing_in = Some("other".into());
                        f.app.login.saved_focus = Some(8);
                    }
                    "duplicate" => {
                        f.app.saved_tx.send(vec![saved(7, "fixture"), saved(8, "FIXTURE")]).unwrap();
                    }
                    "exit" => f.app.confirm_exit = true,
                    "login" => f.feed.send((Event::LoggedIn { steam_id: 7, account: "fixture".into() }, None)).unwrap(),
                    _ => unreachable!(),
                }
                f.frame(false);
                release.send(true).unwrap();
                assert!(f.app.startup_offline_probe.is_none(), "{revocation}");
                assert!(!f.app.login.splash_offline_ready, "{revocation}");
                f.frame(false);
                assert!(!f.app.login.splash_offline_ready);
                assert!(f.take_commands().is_empty());
            });
        }

        // A terminal/challenge event rejected by the actual login reducer must
        // not revoke the still-current readiness inspection. Both outcomes
        // remain results of the original worker, not a new login authorization.
        for ready in [true, false] {
            with_boot_offline(English, 1.0, |mut f| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { f.app.boot_net = Some(odin_boot_net::Wait::expired_for_test("fixture", 7)); }
                let (entered, release, calls) = f.block_inspection();
                f.start();
                entered.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
                assert!(matches!(f.take_commands().as_slice(), [Command::LoginSaved { .. }]));
                f.feed.send((Event::ConnectingScoped { attempt: 17 }, None)).unwrap();
                f.frame(false);
                for stale in [
                    Event::LoggedIn { steam_id: 8, account: "other".into() },
                    Event::LoggedIn { steam_id: 8, account: "fixture".into() },
                    Event::QrChallenge { url: "synthetic-retired-challenge".into() },
                    Event::ConnectionErrorScoped { attempt: 16, account: "fixture".into(),
                        message: "retired".into(), offline_ready: true },
                ] {
                    f.feed.send((stale, None)).unwrap();
                    f.frame(false);
                    assert!(f.app.startup_offline_probe.is_some());
                    assert_eq!(f.app.login.signing_in.as_deref(), Some("fixture"));
                    assert!(matches!(f.app.state.phase, Phase::Connecting));
                    assert_eq!(f.app.state.steam_id, 0);
                    assert!(!f.app.login.splash_offline_ready);
                    assert!(f.take_commands().is_empty());
                }
                release.send(ready).unwrap();
                let labels = f.finish_inspection();
                assert_eq!(labels.iter().any(|label| label == i18n::tr_for_language(English, "Start in offline mode")), ready);
                assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert!(f.take_commands().is_empty());
            });
        }

        // Adjacent Back/Cancel, acknowledgement, and a selected next owner
        // are distinct visits even for the same numeric identity. Deliver the
        // old worker result before the next post-paint validation, without
        // exercising live account I/O.
        for (owner, account, ready) in [(7, "fixture", true), (8, "other", false)] {
            with_boot_offline(English, 1.0, |mut f| {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { f.app.boot_net = Some(odin_boot_net::Wait::expired_for_test("fixture", 7)); }
                let (entered, release, _) = f.block_inspection();
                f.start();
                entered.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
                f.take_commands();
                f.frame(true);
                assert!(matches!(f.take_commands().as_slice(), [Command::CancelLogin]));
                // Cancel's real FIFO boundary: late success/failure before
                // acknowledgement cannot publish authentication or a restart.
                f.feed.send((Event::LoggedIn { steam_id: 7, account: "fixture".into() }, None)).unwrap();
                f.feed.send((Event::LoginFailed("synthetic-old-failure".into()), None)).unwrap();
                f.frame(false);
                assert!(f.app.login.cancelling);
                assert_eq!(f.app.state.steam_id, 0);
                assert!(f.take_commands().is_empty());
                f.feed.send((Event::LoginCancelled, None)).unwrap();
                f.frame(false);
                assert!(!f.app.login.cancelling);
                assert!(f.app.login.enqueue_recovery(account.into(), owner, RecoveryIntent::Retry,
                    |cmd| matches!(cmd, Command::LoginSaved { account: ref a } if a == account)));
                // The old worker may have observed cancellation, or finish
                // concurrently; either result must leave the new attempt intact.
                let _ = release.send(ready);
                f.frame(false);
                assert!(f.app.startup_offline_probe.is_none());
                assert_eq!(f.app.login.signing_in.as_deref(), Some(account));
                assert_eq!(f.app.login.saved_focus, Some(owner));
                assert!(!f.app.login.splash_offline_ready);
                assert!(!f.app.login.loading_offline);
                assert_eq!(f.app.state.steam_id, 0);
                assert!(f.take_commands().is_empty());
            });
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        covers_early_startup_offline_actor_failure();
        println!("{BOOT_OFFLINE_OK}");
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn covers_early_startup_offline_actor_failure() {
        use crate::odin_resume::recovery::CurrentState;
        for case in ["ready", "corrupt", "back", "cancel", "owner", "retry", "replacement-actor",
            "stale-success-ready", "stale-failure-corrupt"] {
            with_boot_offline(i18n::Lang::English, 1.5, |mut f| {
                let (entered, release, _) = f.block_inspection();
                f.start();
                entered.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
                assert!(matches!(f.take_commands().as_slice(), [Command::LoginSaved { .. }]));
                // Use only the pure grace transition, never apply display, power
                // or input effects. Its real fallback can compete for this error.
                let grace = f.app.resume_recovery.on_wake(std::time::Instant::now(), CurrentState {
                    playing_app: None, playing_revision: 0, shortcut_running: false, shortcut_profile: None,
                    bigpicture_active: false, launcher_hidden: false,
                    is_online: false, is_reconnecting: true, wants_offline: false, demo: false,
                }, false);
                assert!(grace.reconnect_grace_started);
                f.feed.send((Event::ConnectingScoped { attempt: 17 }, None)).unwrap();
                f.feed.send((Event::ConnectionErrorScoped {
                    attempt: 16, account: "fixture".into(), message: "stale".into(), offline_ready: true,
                }, None)).unwrap();
                f.frame(false);
                assert!(f.app.login.connection_error.is_none());
                f.feed.send((Event::ConnectionErrorScoped {
                    attempt: 17, account: "fixture".into(), message: "DNS error".into(), offline_ready: true,
                }, None)).unwrap();
                f.frame(false);
                assert!(f.app.startup_offline_failure_pending());
                assert!(f.app.login.connection_error.as_ref().is_some_and(|card|
                    card.message == "DNS error" && !card.offline_ready));
                assert!(f.app.login.recovery_notice.is_none());
                assert!(f.app.resume_recovery.deferred_account().is_none());
                assert!(f.take_commands().is_empty());
                match case {
                    "back" => f.app.login.back_from_recovery(),
                    "cancel" => { let _ = f.app.login.cancel_login(); }
                    "owner" => {
                        f.app.saved_tx.send(vec![saved(8, "fixture")]).unwrap();
                        f.app.login.saved_focus = Some(8);
                    }
                    "retry" => {
                        assert!(f.app.login.enqueue_recovery("fixture".into(), 7, RecoveryIntent::Retry,
                            |command| matches!(command, Command::LoginSaved { .. })));
                    }
                    "replacement-actor" => {
                        f.feed.send((Event::ConnectingScoped { attempt: 18 }, None)).unwrap();
                    }
                    "stale-success-ready" | "stale-failure-corrupt" => {
                        let stale = if case == "stale-success-ready" {
                            Event::LoggedIn { steam_id: 8, account: "other".into() }
                        } else {
                            Event::LoginFailed("retired-actor-failure".into())
                        };
                        f.feed.send((stale, None)).unwrap();
                        f.frame(false);
                        assert!(f.app.startup_offline_failure_pending());
                        assert!(f.app.login.connection_error.as_ref().is_some_and(|card|
                            card.message == "DNS error" && !card.offline_ready));
                        assert_eq!(f.app.state.steam_id, 0);
                        assert!(f.take_commands().is_empty());
                    }
                    _ => {}
                }
                release.send(!matches!(case, "corrupt" | "stale-failure-corrupt")).unwrap();
                f.finish_inspection();
                assert!(f.take_commands().is_empty(), "{case}: worker must not replay LoginSaved");
                assert_eq!(f.app.resume_recovery.deferred_account(),
                    matches!(case, "corrupt" | "stale-failure-corrupt").then_some("fixture"));
                match case {
                    // The fixture's transport cannot admit a real offline command.
                    // QueueRejected proves the original guarded one-time path was
                    // considered, without pretending to have opened an offline library.
                    "ready" | "stale-success-ready" => assert_eq!(f.app.login.recovery_notice, Some(crate::login::RecoveryNotice::QueueRejected)),
                    "corrupt" | "stale-failure-corrupt" | "back" => assert!(f.app.login.connection_error.is_none()),
                    "replacement-actor" | "owner" => assert!(f.app.login.connection_error.as_ref()
                        .is_some_and(|card| !card.offline_ready)),
                    "cancel" => assert!(f.app.login.cancelling && f.app.login.connection_error.is_none()),
                    "retry" => assert!(f.app.login.manual_connection_retry && f.app.login.signing_in.is_some()),
                    _ => unreachable!(),
                }
                assert!(!f.app.login.loading_offline);
            });
        }
    }

    #[test]
    fn w52_saved_load_after_fifo_interruption_cannot_replace_warning_or_restart_login() {
        let mut state = client::State::default();
        let mut login = cold(false);
        assert!(initial_saved_splash_can_submit(&mut login, &state, Some("fixture"), false, true));

        // These events can be drained before a late saved-account disk read;
        // a LinkOnline event alone does not erase the prior interruption.
        let dropped = Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 2 });
        let online = Event::Link(client::Link::Online);
        let expired = Event::LoggedOut { reason: "The login session expired, try again".into() };
        let uninterrupted = [&dropped, &online, &expired].into_iter().all(|e| {
            !interrupts_initial_saved_splash(e)
        });
        assert!(interrupts_initial_saved_splash(&dropped));
        assert!(interrupts_initial_saved_splash(&expired));
        assert!(!interrupts_initial_saved_splash(&online));
        state.apply(&dropped);
        state.apply(&online);
        login.sign_in_notice = Some(SignInNotice::Expired);
        assert!(!initial_saved_splash_can_submit(&mut login, &state, Some("fixture"), false, uninterrupted));
        assert_eq!(login.sign_in_notice, Some(SignInNotice::Expired));
        assert!(login.signing_in.is_none());
        assert!(!initial_saved_splash_can_submit(&mut login, &state, Some("fixture"), false, true));
    }

    #[test]
    fn w52_saved_load_cannot_take_over_explicit_retry_back_or_offline_session() {
        let mut state = client::State::default();
        let mut recovery = cold(false);
        recovery.finish_failed_recovery(ConnectionError {
            account: "fixture".into(), message: "synthetic route failure".into(), offline_ready: true,
        });
        let visit = recovery.connection_visit().unwrap();
        assert!(!initial_saved_splash_can_submit(&mut recovery, &state, Some("fixture"), false, true));
        assert!(recovery.owns_connection_visit(visit));
        recovery.back_from_recovery();
        assert!(!initial_saved_splash_can_submit(&mut recovery, &state, Some("fixture"), false, true));

        let mut manual = cold(false);
        assert!(manual.enqueue_recovery("fixture".into(), 42, RecoveryIntent::Retry, |_| true));
        assert!(!initial_saved_splash_can_submit(&mut manual, &state, Some("fixture"), false, false));
        assert_eq!(manual.signing_in.as_deref(), Some("fixture"));
        assert!(manual.manual_connection_retry);

        let mut offline = cold(true);
        assert!(initial_saved_splash_can_submit(&mut offline, &state, Some("fixture"), true, true));
        state.apply(&Event::LoggedIn { steam_id: 42, account: "fixture".into() });
        state.apply(&Event::Link(client::Link::Offline));
        assert!(!initial_saved_splash_can_submit(&mut offline, &state, Some("fixture"), true, true));
        assert!(!offline.loading_offline);
        let mut picker = cold(false);
        picker.offline_once = OfflineOnce::Picker;
        assert!(!initial_saved_splash_can_submit(&mut picker, &state, Some("fixture"), false, true));
        assert_eq!(picker.offline_once, OfflineOnce::Picker);
    }
}

fn startup_pending_links(link: Option<String>, isolated: bool) -> Vec<String> {
    if isolated { Vec::new() } else { link.into_iter().collect() }
}

#[cfg(test)]
mod qa_uri_ingress_tests {
    use super::*;
    use std::sync::mpsc::{self, TryRecvError};

    #[test]
    fn w114_qa_and_preview_do_not_start_instance_listener_or_queue_startup_links() {
        for (preview,isolated) in [(false,true),(true,false),(true,true)] {
            let receiver=instance_link_receiver(preview,isolated,||panic!("must not start real listener"));
            assert!(matches!(receiver.try_recv(),Err(TryRecvError::Disconnected)));
        }
        assert!(startup_pending_links(Some("steam://rungameid/570".into()),true).is_empty());
        assert!(startup_pending_links(None,true).is_empty());
        // Normal behavior uses the supplied receiver and preserves startup
        // arguments without actually binding a socket or executing a URI.
        let (sender,receiver)=mpsc::channel();
        let receiver=instance_link_receiver(false,false,||receiver);
        assert!(sender.send(crate::links::LinkRequest {arg:"steam://open/downloads".into(),activation_token:None}).is_ok());
        let request=receiver.try_recv().unwrap();
        assert_eq!(request.arg,"steam://open/downloads");
        assert_eq!(startup_pending_links(Some(request.arg),false),vec!["steam://open/downloads".to_owned()]);
    }
}

impl SteamApp {
    #[cfg(target_os = "linux")]
    pub(crate) fn compatibility_controls_writable(&self) -> bool {
        !self.demo && !self.exiting && compatibility_ordinary_profile()
            && self.compatibility_preferences.show_all().is_some()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn compatibility_show_all(&self) -> Option<bool> {
        if !self.compatibility_controls_writable() { return None; }
        self.compatibility_preferences.show_all()
    }

    // Real provider receipt in the already isolated Properties test profile.
    // This is navigation evidence only; the production write gate still
    // rejects preview even after the visual fixture switches off demo paint.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn seed_properties_compatibility_fixture(&mut self, profile: &std::path::Path) {
        use std::os::unix::fs::DirBuilderExt as _;
        assert!(self.demo);
        let preview = client::store::preview_root().expect("isolated Properties profile");
        assert_eq!(preview, profile);
        let root = profile.join("fixture-compatibility-receipt");
        std::fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let mut provider = CompatibilityPreferences::load(root.clone(), false);
        assert_eq!(CompatibilityPreferences::read(&root).unwrap(), None);
        provider.commit(None, Some(false), || true).unwrap();
        let reopened = CompatibilityPreferences::load(root, false);
        assert_eq!(reopened.show_all(), Some(false));
        assert!(reopened.confirmed.as_ref().is_some_and(|receipt| receipt.valid()));
        self.compatibility_preferences = reopened;
        assert!(!self.compatibility_controls_writable());
        assert_eq!(self.compatibility_show_all(), None);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn properties_compatibility_fixture_show_all(&self) -> Option<bool> {
        let preview = client::store::preview_root()?;
        let fixture_root = preview.join("fixture-compatibility-receipt");
        let provider = &self.compatibility_preferences;
        if provider.root != fixture_root || provider.confirmed.is_none()
            || self.compatibility_controls_writable()
        {
            return None;
        }
        provider.show_all()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn commit_compatibility_show_all(&mut self, expected: bool) -> std::io::Result<()> {
        if self.compatibility_show_all() != Some(expected) { return Err(CompatibilityPreferences::failure()); }
        self.compatibility_preferences.commit(None, Some(!expected), || compatibility_ordinary_profile())?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn commit_compatibility_default(&mut self, expected: &Option<String>, choice: Option<String>)
        -> std::io::Result<()>
    {
        if !self.compatibility_controls_writable() || client::proton_override() != *expected {
            return Err(CompatibilityPreferences::failure());
        }
        if choice == *expected { return Ok(()); }
        let revision = self.compatibility_preferences.commit(Some(choice.clone()), None,
            || compatibility_ordinary_profile() && client::proton_override() == *expected)?;
        client::set_proton_override(choice.clone());
        if client::proton_override() != choice { return Err(CompatibilityPreferences::failure()); }
        self.prefs.proton_override = choice;
        self.prefs.compatibility_global_revision = revision;
        Ok(())
    }

    pub fn new(cc: &eframe::CreationContext<'_>, link: Option<String>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        // Subpixel text on Linux unless turned off (e.g. for a BGR or rotated
        // screen). Other systems keep grayscale text: only Linux gets the
        // per-channel blending (see vendor/egui_glow).
        ui::install_fonts_with(&cc.egui_ctx, lcd_subpixel_enabled());
        let startup_boot = std::time::Instant::now();
        let mut startup_scheduler = crate::bigpicture::startup_scheduler::StartupScheduler::new();
        let _ = startup_scheduler.poll_due_tasks(0);
        let mut prefs: Prefs = cc.storage.and_then(|s| eframe::get_value(s, "prefs")).unwrap_or_default();
        if !prefs.bp_screenshot_include_ui || prefs.bp_screenshot_include_ui_owner == 0 {
            prefs.bp_screenshot_include_ui = false;
            prefs.bp_screenshot_include_ui_owner = 0;
        }
        client::ipc::set_preferred_steam_ui_language(prefs.steam_ui_language.as_deref());
        let cfg_dir = client::store::config_dir();
        // Launch uses the separate bounded cap record, not eframe's old prefs.
        // Do not resurrect a stale cached finite selection after reopening.
        prefs.display_resolution.game_max=read_game_resolution_cap(&cfg_dir.join("display_max_resolution.json"))
            .ok().flatten().map_or(ResolutionPreset::Default, |(preset,_)|preset);
        prefs.controller = load_controller_preferences(&cfg_dir, &prefs.controller);
        #[cfg(target_os = "linux")]
        let compatibility_preferences = {
            let authority = CompatibilityPreferences::load(cfg_dir.clone(), !compatibility_ordinary_profile());
            authority.restore_global(&mut prefs);
            authority
        };
        // Defer synchronous bundled-theme sync and directory scanning to a background
        // task scheduled after first paint so frame 1 stays inside the 150ms boot budget.
        let theme_manager = themes::ThemeManager::new(cfg_dir.join("themes"), cfg_dir.join("theme-data"));
        let initial_lib_nodes = Vec::new();
        let initial_snapshot = None;
        let themes = Arc::new(Mutex::new(ThemeState {
            manager: theme_manager,
            hot_reload: prefs.hot_reload_themes,
            last_error: None,
            dirty: true,
            revision: 1,
        }));
        let library_layout = Arc::new(Mutex::new(initial_lib_nodes));
        let phase0_ms = startup_boot.elapsed().as_millis() as u64;
        startup_scheduler.complete_task(
            crate::bigpicture::startup_scheduler::StartupTaskId::LoadLocalConfigAndSkin,
            phase0_ms,
        );
        startup_scheduler.complete_task(
            crate::bigpicture::startup_scheduler::StartupTaskId::LoadCachedLibraryIndex,
            phase0_ms,
        );
        // `--lang=en` / `--lang=ru` overrides the saved choice (screenshots, testing).
        let lang_flag = std::env::args().find_map(|a| a.strip_prefix("--lang=").map(String::from));
        // The language picked in setup counts until one is chosen in the app.
        let from_setup = || std::fs::read_to_string(client::store::config_dir().join("language")).ok().map(|s| s.trim().to_string());
        // Only the packaged handheld entry point supplies this fallback.
        // Keep it out of prefs, just like a one-shot command-line override.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let lang_flag = if std::env::args_os().any(|a| a == "--odin-default-zh-cn") {
            let lang = lang_flag.as_deref().and_then(i18n::Lang::from_code)
                .or_else(|| prefs.language.as_deref().and_then(i18n::Lang::from_code))
                .or_else(|| from_setup().as_deref().and_then(i18n::Lang::from_code))
                .unwrap_or(i18n::Lang::SimplifiedChinese);
            Some(lang.code().to_owned())
        } else {
            lang_flag
        };
        // First launch (nothing chosen anywhere yet): ask before sign-in.
        let first_launch = lang_flag.is_none() && prefs.language.is_none() && !prefs.language_asked && from_setup().is_none();
        i18n::set_language(lang_flag.or_else(|| prefs.language.clone()).or_else(from_setup).as_deref().and_then(i18n::Lang::from_code).unwrap_or_else(i18n::Lang::detect));
        let ask_language = first_launch.then(i18n::language);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()
            .expect("tokio runtime");
        // Pictures come from the disk cache when possible (added after the
        // standard loaders, so it's asked first).
        crate::image_cache::ImageCache::install(&cc.egui_ctx, rt.handle().clone());
        // Store pages and game news, saved next to the pictures.
        store::disk::init(crate::image_cache::dir().with_file_name("pages"));
        // `--no-local`: don't read this PC's Steam library (clean demo screenshots).
        // Start with an empty local snapshot and load asynchronously so frame 1
        // never blocks on VDF / appmanifest disk scans.
        let no_local = std::env::args().any(|a| a == "--no-local");
        let local = LocalState::default();

        let demo = std::env::args().any(|a| a == "--demo");
        prefs.bp_library_sort_demo = demo;
        let (tx, events) = mpsc::channel();
        let repaint = cc.egui_ctx.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let drm_root_quiet = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let quiet_client = drm_root_quiet.clone();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let logic_wake = eframe::LogicWake::for_context(&repaint);
        let client_wakes = ClientWakeRoutes::default();
        let worker_wakes = client_wakes.clone();
        let timer_rt = rt.handle().clone();
        let wake_hidden = move || {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            { quiet_client.load(std::sync::atomic::Ordering::Acquire)
                && logic_wake.as_ref().is_some_and(eframe::LogicWake::request) }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            { false }
        };
        let wake_fifo = std::sync::Mutex::new((tx, LibraryFrameWake::default()));
        let sink: client::Sink = Arc::new(move |e| {
            use std::sync::atomic::Ordering::Acquire;
            let friends_open = worker_wakes.friends_open.load(Acquire);
            // An open secondary chat viewport is interactive even when ROOT is on Home.
            let tier = client_wake_tier(&e, !friends_open && worker_wakes.passive_root.load(Acquire));
            let family_received = matches!(&e, Event::Family { .. } | Event::SettingsFamilyReadback { .. }).then(crate::bigpicture::FamilyReceiptStamp::now);
            let library = matches!(&e, Event::LibraryFriendPresence { .. });
            let repeated = {
                // Multiple producers may call the sink. Observe exactly enqueue
                // order, then release the lock before any timer or UI call.
                let mut queue = wake_fifo.lock().unwrap_or_else(|p| p.into_inner());
                let repeated = queue.1.repeated(&e);
                if queue.0.send((e, family_received)).is_err() { return; }
                repeated
            };
            // Give duplicates a bounded drain even if no other frame arrives.
            // A new game/hide/scope or batch always requests the next frame.
            let tier = if repeated { ClientWakeTier::Deferred } else { tier };
            if library && matches!(tier, ClientWakeTier::Immediate(_))
                && !worker_wakes.library_signal.reserve() { return; }
            match tier {
                ClientWakeTier::Silent => return,
                ClientWakeTier::Deferred => {
                    let since = worker_wakes.since;
                    let Some(mut delay) = worker_wakes.deadline.reserve(since.elapsed().as_millis() as u64)
                        else { return; };
                    let deadline = Arc::clone(&worker_wakes.deadline);
                    let paint = repaint.clone();
                    let hidden = wake_hidden.clone();
                    // egui may consume a repaint-after on an unrelated frame. A
                    // single runtime timer owns this window regardless of frame count.
                    // It never wakes the UI if another frame already drained the FIFO.
                    timer_rt.spawn(async move {
                        loop {
                            tokio::time::sleep(delay).await;
                            match deadline.at_deadline(since.elapsed().as_millis() as u64) {
                                DeadlineAction::Wait(remaining) => delay = remaining,
                                DeadlineAction::Quiet => return,
                                DeadlineAction::Wake => {
                                    if !hidden() {
                                        crate::perf_trace::wake(crate::perf_trace::Wake::ClientDeferred);
                                        paint.request_repaint_of(egui::ViewportId::ROOT);
                                    }
                                    match deadline.delivered(since.elapsed().as_millis() as u64) {
                                        Some(remaining) => delay = remaining,
                                        None => return,
                                    }
                                }
                            }
                        }
                    });
                }
                ClientWakeTier::Immediate(cause) => {
                    if wake_hidden() { return; }
                    crate::perf_trace::client_now(cause);
                    repaint.request_repaint_of(egui::ViewportId::ROOT);
                    if friends_open {
                        crate::perf_trace::wake(crate::perf_trace::Wake::Friends);
                        repaint.request_repaint_of(egui::ViewportId::from_hash_of("friends-window"));
                    }
                }
            }
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            use raw_window_handle::{HasDisplayHandle as _, RawDisplayHandle};
            let wayland = cc.display_handle().is_ok_and(|d| matches!(d.as_raw(), RawDisplayHandle::Wayland(_)));
            // Seed the launch worker before it can consume a real request.
            publish_overlay_launch_preference(wayland, demo, None, prefs.overlay_enabled,
                client::set_overlay_enabled);
        }
        let client = if demo {
            crate::demo::spawn(rt.handle(), &local, sink)
        } else {
            let c = Client::spawn_with_friends_startup(rt.handle(), sink, prefs.sign_in_to_friends_on_startup);
            // Tell the session the setting before it signs in and would otherwise
            // resume saved downloads on its own.
            c.send(Command::SetAutoDownloads(prefs.auto_updates));
            c
        };

        let flags = std::sync::Arc::new(std::sync::Mutex::new(crate::builtin::settings::AppFlags {
            close_to_tray: prefs.close_to_tray,
            ask_account: prefs.ask_account,
            auto_updates: prefs.auto_updates,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            auto_window: None,
            cloud: prefs.cloud,
            toast_messages: prefs.toast_messages,
            toast_notifications: prefs.toast_notifications,
            do_not_disturb: prefs.do_not_disturb,
            hide_chat_previews: prefs.hide_chat_previews,
            scroll_speed: prefs.scroll_speed,
            smooth_scroll: prefs.smooth_scroll,
            cap_fps: prefs.cap_fps,
            drm_host_ack: prefs.drm_host_ack,
            overlay_enabled: prefs.overlay_enabled,
            fps_counter: prefs.fps_counter,
            fps_high_contrast: prefs.fps_high_contrast,
            show_whats_new: prefs.show_whats_new,
            steam_profile_ui: prefs.steam_profile_ui,
        }));
        client::set_proton_override(prefs.proton_override.clone());
        client::set_app_protons(prefs.proton_per_app.clone());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        client::odin_display::load(prefs.odin_display_per_app.clone());
        client::set_anti_cheat_acknowledged(prefs.anti_cheat_acknowledged.clone());
        client::set_gameplay_downloads(prefs.gameplay_downloads);
        client::set_controller_settings(prefs.controller.clone());
        client::set_app_bindings(prefs.controller_bindings.clone());
        #[cfg(not(windows))]
        client::shaders::set_precompile(prefs.precompile_shaders);
        let mut registry = crate::builtin::registry(rt.handle().clone(), cc.egui_ctx.clone(), flags.clone(), themes.clone(), library_layout.clone());
        for id in &prefs.disabled {
            registry.set_enabled(id, false);
        }
        for (id, data) in &prefs.ext_data {
            registry.load(id, data);
        }

        let (saved_tx, saved_rx) = mpsc::channel();
        let saved = Vec::new();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let boot_net = None;
        let speculative_auto_account = (!demo
            && !prefs.ask_account
            && !std::env::args().any(|a| a == "--no-auto-login"))
            .then(|| prefs.auto_login.clone())
            .flatten();

        let overlay = crate::overlay::Overlay::new(&cc.egui_ctx);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let resume = {
            let wake = crate::odin_layer::Wake::new(&cc.egui_ctx);
            let monitor = crate::odin_resume::start(rt.handle(), move |_| wake.request());
            // Share the generation with the single SDL reader on this egui
            // context. No global listener, second subscription or saved data.
            if let Some(m) = &monitor {
                crate::odin_resume::Input::install_output_gate(&cc.egui_ctx);
                cc.egui_ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, m.input()));
            }
            monitor
        };
        let mut bigpicture = crate::bigpicture::BigPicture::new(&cc.egui_ctx);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(m) = &resume {
            let release_tx = m.keepalive_release_handle();
            bigpicture.power.set_pre_sleep_hook(Arc::new(move || {
                let _ = release_tx.send(crate::odin_resume::KeepAliveRequest::default());
                // Brief settle so logind observes the closed block-inhibitor fd before Suspend.
                std::thread::sleep(std::time::Duration::from_millis(60));
            }));
        }
        #[cfg(target_os = "linux")]
        if !demo {
            rt.spawn(async {
                let _ = tokio::task::spawn_blocking(
                    crate::bigpicture::system::armada_power::apply_persisted_charge_limit_blocking,
                )
                .await;
            });
        }
        let desktop_flag = crate::links::desktop_requested(std::env::args().skip(1));
        let auto_deck_bp = bigpicture.system.is_steam_deck() && !prefs.bigpicture_start_explicit && !desktop_flag;
        if (prefs.bigpicture_start || auto_deck_bp) && !bigpicture.active && !desktop_flag {
            bigpicture.enter(&cc.egui_ctx);
        }
        let (local_tx, local_rx) = mpsc::channel();
        let isolated_links = client::store::qa_transfers_active();
        let mut app = Self {
            native_launcher_exit: NativeLauncherExitGate::default(),
            client_lifecycle: Default::default(),
            client_lifecycle_ctx: cc.egui_ctx.clone(),
            client_lifecycle_session: 1,
            #[cfg(target_os = "linux")]
            voice_ptt: voice_root_ptt::RootPtt::default(),
            power_backdrop: crate::bigpicture::steam_ui::modal_backdrop_gl::PowerBackdrop::new(
                &cc.egui_ctx,
                cc.gl.is_some(),
            ),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            drm_root_quiet,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            drm_root_return: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            resume,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            resume_recovery: crate::odin_resume::recovery::Recovery::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            wake_display_rx: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            pending_wake_focus_restore: false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            discard_resume_input: false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            recheck_viewport: false,
            power_sleep_policy_cache: crate::bigpicture::system::display_ergonomics::PowerSleepPolicyCache::default(),
            idle_power_state: crate::bigpicture::system::display_ergonomics::IdlePowerState::new(std::time::Instant::now()),
            battery_guard: crate::bigpicture::system::display_ergonomics::BatteryGuard::default(),
            last_power_policy_tick: None,
            last_policy_rev: 0,
            last_sleep_inhibit_status: String::new(),
            critical_battery_banner_secs: None,
            root_notice_gate: RootNoticeGate::default(),
            pending_policy_sleep: PendingPolicySleep::default(),
            last_manual_sleep_releasing: false,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            last_download_mode_request: false,
            _rt: rt,
            client,
            events,
            state: State::default(),
            content_language: i18n::language().steam_name(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            boot_net,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            boot_media: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            boot_media_started: false,
            local,
            local_rev: 0,
            apps_rev: 0,
            player_games_rev: 0,
            local_reload: Default::default(),
            local_tx,
            local_rx,
            registry,
            prefs,
            chat_tab_restore_session: Default::default(),
            #[cfg(target_os = "linux")]
            compatibility_preferences,
            saved,
            saved_tx,
            saved_rx,
            initial_saved_pending: true,
            startup_offline_probe: None,
            #[cfg(test)]
            startup_offline_test_inspect: None,
            startup_boot,
            startup_scheduler,
            theme_init_rx: None,
            theme_init_spawned: false,
            ask_language,
            login: Default::default(),
            toasts: Vec::new(),
            replay_exit_notice: None,
            replay_navigation: None,
            replay_navigation_claim: None,
            friend_presence: FriendPresenceFeed::default(),
            friend_filter: String::new(),
            friend_dialog: None,
            back: Vec::new(),
            forward: Vec::new(),
            current_arg: None,
            overlay,
            demo,
            activate: None,
            exiting: false,
            confirm_exit: false,
            exit_confirm_state: ExitConfirmState::default(),
            download_queue_restore_pending: false,
            window_mode: None,
            bigpicture,
            header_controller_observer: None,
            controller_notice_sound: Default::default(),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            controller_native_route: None,
            recording_ui: Default::default(),
            #[cfg(target_os = "linux")]
            recording_trim: Default::default(),
            autoscroll: Default::default(),
            last_frame: None,
            center_window: None,
            pending_size: None,
            monitor_clamped: false,
            last_ime_allowed: None,
            tray: crate::tray::Tray::new(cc),
            taskbar: crate::taskbar::Taskbar::new(cc),
            flags,
            friends_window: Default::default(),
            client_wakes,
            links: instance_link_receiver(client::store::preview_root().is_some(), isolated_links,
                || crate::links::listen(cc.egui_ctx.clone())),
            launch_progress: Default::default(),
            launch_popup: None,
            anti_cheat_notices: VecDeque::new(),
            steam_handoffs: VecDeque::new(),
            web_fallback: None,
            steam_handoff_tracker: SteamHandoffTracker::default(),
            pending_links: startup_pending_links(link, isolated_links),
            hidden: false,
            tray_restore: TrayRestore {
                #[cfg(target_os = "linux")]
                root: TrayRestore::root_witness(cc.winit_window()),
                ..Default::default()
            },
            pending_memory_trim: 0,
            applied_theme: None,
            applied_zoom: 0.0,
            themes,
            library_layout,
            resolved_snapshot: initial_snapshot,
            synced_revision: 0,
            preferences_revision: None,
            applied_fonts_key: Some(format!("{:?}", ui::theme::WeightPreset::Heavy)),
            bg_tex: None,
            bg_tex_pending: None,
            bg_tex_failed: None,
            logo_tex: None,
            logo_tex_pending: None,
            logo_tex_failed: None,
            last_hot_reload_check: 0.0,
            native_appearance: None,
            #[cfg(target_os = "linux")]
            native_appearance_probe_until: None,
            applied_native_artwork: None,
            drained_in_logic: false,
            last_synced_active_game_app_id: None,
            qam_login_generation: 1,
            qam_game_instance: 1,
            qam_report_draft: None,
        };
        // `--page=inventory --arg=listings`: open a page at startup (handy with --demo).
        let flag = |name: &str| std::env::args().find_map(|a| a.strip_prefix(&format!("--{name}=")).map(String::from));
        if let Some(page) = flag("page") {
            app.go(page, flag("arg"));
        }
        app.login.loading_offline = speculative_auto_account.is_some() && app.prefs.wants_offline;
        app.login.signing_in = speculative_auto_account;
        // `--overlay` opens the Shift+Tab overlay right away (for previews).
        // `--friends` opens the Friends & Chat window right away (for previews).
        if std::env::args().any(|a| a == "--friends") {
            app.friends_window.open = true;
        }
        // `--tray-menu` opens the tray menu near the screen corner (previews).
        if std::env::args().any(|a| a == "--tray-menu") {
            app.tray.open_menu(egui::pos2(900.0, 700.0));
        }
        if std::env::args().any(|a| a == "--overlay") {
            if demo {
                // A pretend running game, so the preview has an overview.
                app.overlay.game_started(1145360, false);
            }
            app.overlay.open = true;
        }
        app.sync_client_wake_routes();
        app.reload_saved_async(&cc.egui_ctx);
        if !no_local {
            app.reload_local_async(&cc.egui_ctx);
        }
        app
    }

    fn sync_client_wake_routes(&self) {
        use std::sync::atomic::Ordering::Release;
        self.client_wakes.friends_open.store(self.friends_window.open, Release);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.client_wakes.passive_root.store(self.bigpicture.passive_client_route(), Release);
    }

    fn publish_initial_cloud_conflicts(
        &mut self, ctx: &egui::Context, actions: &mut Vec<Action>, foreground_native: bool,
    ) {
        if ctx.will_discard() { return; }
        // The native modal has now consumed its current frame's actual
        // receipt. Hidden/covered roots cannot suppress a background notice.
        let covered = (foreground_native && !self.overlay.is_visible()
            && !self.confirm_exit && !self.bigpicture.is_lock_screen_active())
            .then(|| self.bigpicture.cloud_conflict.painted_initial_conflict(ctx).cloned())
            .flatten();
        let allowed = !self.demo && !self.exiting && !self.login.cancelling
            && self.login.signing_in.is_none();
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions,
        };
        self.registry.with_ext::<crate::builtin::library::Library, _>("library", env, |lib, cx|
            lib.publish_initial_cloud_conflicts(cx, covered.as_ref(), allowed));
    }

    pub fn toast(&mut self, now: f64, title: impl Into<String>, body: impl Into<String>) {
        self.push_toast(ToastKind::Feedback, now, title, body);
    }

    fn screenshot_feedback_allowed(&self) -> bool {
        !self.demo && !self.exiting && !self.login.cancelling && self.login.signing_in.is_none()
            && notification_owner(&self.state).is_some() && client::ingame::parent_screenshot_allowed()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn toast_root_shot_feedback(&mut self, now: f64, proof: ScreenshotFailureScope,
        feedback: crate::overlay::RootShotFeedback) {
        let (_,title) = root_shot_terminal_copy(feedback,i18n::language());
        self.toast_scoped_shot_failure(now, proof, title, "");
    }

    pub(crate) fn toast_scoped_shot_failure(&mut self, now: f64, proof: ScreenshotFailureScope,
        title: &str, detail: &str) {
        if !self.screenshot_feedback_allowed()
            || !proof.remains_current(&self.state, self.overlay.game, self.qam_identity_epochs()) { return; }
        let policy = self.refresh_popups();
        if self.toasts.iter().any(|t| matches!(t.kind, ToastKind::ScopedScreenshotFailed(p) if p == proof)) {
            return; // One terminal for this ticket; do not extend its original deadline.
        }
        let body = if policy.hide_chat_previews { "" } else { detail };
        self.deliver_media_feedback(policy, ToastKind::ScopedScreenshotFailed(proof), now, title, body);
    }

    pub(crate) fn toast_screenshot_result(&mut self, now: f64, saved: bool, detail: &str) {
        if !self.screenshot_feedback_allowed() { return; }
        let policy = self.refresh_popups();
        let title = if saved { i18n::t!("Screenshot saved") } else { i18n::t!("Couldn't save screenshot") };
        let body = if policy.hide_chat_previews { "" } else { detail };
        self.deliver_media_feedback(policy, ToastKind::Screenshot { saved }, now, title, body);
    }

    // The overlay already verified an exact owner, app, launch and active/ended receipt.
    // Launcher-only screenshots stay on the unscoped route.
    pub(crate) fn toast_verified_screenshot(
        &mut self, now: f64, app: model::AppId, launch: std::time::Instant,
        receipt: ScreenshotNoticeReceipt, detail: &str,
    ) {
        if !self.screenshot_feedback_allowed() { return; }
        let Some(owner) = notification_owner(&self.state) else { return; };
        if app == 0 || self.state.launch_epoch == 0 {
            self.toast_screenshot_result(now, true, detail);
            return;
        }
        let login_generation = self.qam_identity_epochs().0;
        let proof = ScreenshotNoticeScope { owner, app, epoch: self.state.launch_epoch,
            login_generation, launch, receipt };
        if !proof.remains_current(&self.state, self.overlay.game, login_generation) { return; }
        // A repeated admitted native ticket cannot extend a visible notice or
        // replay its sound. Upstream one-shot/receipt gates remain authoritative
        // for replays after expiry, including sound-only notices.
        if matches!(receipt, ScreenshotNoticeReceipt::Ticket(_)) && self.toasts.iter()
            .any(|toast| toast.screenshot_feedback_key() == Some(proof)) { return; }
        let global = self.refresh_popups();
        let policy = self.live_event_popup_policy(Some(app), global);
        let body = if policy.hide_chat_previews { "" } else { detail };
        self.deliver_media_feedback(policy, ToastKind::ScopedScreenshotSaved(proof, None), now,
            i18n::t!("Screenshot saved"), body);
    }

    fn deliver_media_feedback(&mut self, policy: PopupPolicy, kind: ToastKind, now: f64,
        title: &str, body: &str)
    {
        let playback = self.notification_playback_policy();
        policy.dispatch_notification(kind, playback, |effect| match effect {
            NotificationEffect::Popup => self.push_toast(kind, now, title, body),
            NotificationEffect::Sound => {
                use crate::bigpicture::nav_sound::{self, Cue};
                nav_sound::play_with_policy(Cue::Confirm, playback);
            }
        });
    }

    pub(crate) fn toast_verified_replay(&mut self, now: f64, key: ReplayFeedbackKey,
        asset: crate::bigpicture::system::recording::RecordingAssetReceipt,
        title: impl AsRef<str>, body: impl AsRef<str>) {
        if !now.is_finite() || !key.agrees_with(&asset) || !self.state.online()
            || !key.still_visible(&self.state, self.replay_feedback_covered()) { return; }
        // The terminal cursor owns delivery. Also reject an already queued
        // key here, before any sound or deadline can be repeated.
        if key.already_delivered(self.replay_navigation.as_ref().map(|proof| proof.key), &self.toasts) { return; }
        let global = self.refresh_popups();
        let policy = self.live_event_popup_policy(Some(key.app_id), global);
        // The passive toast keeps its independent original TTL. Only the
        // latest proven save can supply a dedicated local Media navigation row.
        self.clear_replay_navigation();
        self.replay_navigation = Some(ReplayNavigationProof { key, asset,
            login: self.qam_identity_epochs().0, until: Toast::deadline(now),
            lease: ReplayNavigationLease::new(std::time::Instant::now()) });
        self.deliver_media_feedback(policy, ToastKind::ReplayFeedback(key), now, title.as_ref(), body.as_ref());
    }

    // This is a pure in-memory read; the Gallery's existing worker must
    // revalidate the exact publication before selecting its real row.
    pub(crate) fn replay_navigation(&self) -> Option<&ReplayNavigationProof> {
        let covered = self.demo || self.exiting || self.hidden || self.login.cancelling
            || self.login.signing_in.is_some() || self.recording_private_surface();
        self.replay_navigation.as_ref().filter(|proof| self.replay_navigation_claim.is_none()
            && proof.current(&self.state, self.qam_identity_epochs().0, covered || self.replay_feedback_covered(), false))
    }

    // Status-only: using the existing verified in-memory publication avoids
    // opening or rehashing clip files from a menu paint.
    pub(crate) fn verified_hud_replay_ms(&self, scope: &crate::bigpicture::system::recording::RecordingScope, job: u64) -> Option<u64> {
        let proof = self.replay_navigation.as_ref()?;
        (proof.asset.job_id == job && &proof.asset.scope == scope
            && proof.current(&self.state, self.qam_identity_epochs().0, self.replay_feedback_covered(), true))
            .then_some(proof.asset.duration_ms)
    }

    fn replay_popup_allowed(&self, proof: &ReplayNavigationProof) -> bool {
        let Some(key) = self.notification_app_owner().and_then(|o| AppNotificationKey::new(o, proof.key.app_id))
            else { return false; };
        let flags = *self.flags.lock().unwrap();
        let rules = crate::bigpicture::system::notif_rules::live_policy();
        PopupPolicy::from_flags_and_app_rules(flags.do_not_disturb, flags.toast_messages,
            flags.toast_notifications, flags.hide_chat_previews, true, &rules, Some(key))
            .allows(ToastKind::ReplayFeedback(proof.key))
    }

    /// No action on the passive toast host. Only a separately owned native
    /// QAM can use this candidate, while its original popup is still live.
    pub(crate) fn native_replay_navigation(&self, notice_now: f64) -> Option<&ReplayNavigationProof> {
        self.replay_navigation.as_ref().filter(|proof| self.replay_navigation_claim.is_none()
            && proof.current(&self.state, self.qam_identity_epochs().0, self.replay_feedback_covered(), true)
            && self.overlay.ingame.is_none() && self.replay_popup_allowed(proof)
            && notice_now.is_finite() && notice_now >= proof.until - f64::from(Toast::DURATION_MS) / 1000.0
            && notice_now < proof.until
            && self.toasts.iter().any(|toast| toast.replay_feedback_key() == Some(proof.key)
                && toast.until.to_bits() == proof.until.to_bits()))
    }

    pub(crate) fn consume_replay_navigation(&mut self, key: ReplayFeedbackKey) {
        if self.replay_navigation_claim.is_none()
            && self.replay_navigation.as_ref().is_some_and(|proof| proof.key == key && proof.live()) {
            self.replay_navigation_claim = Some(false);
        }
    }

    pub(crate) fn consume_native_replay_navigation(&mut self, key: ReplayFeedbackKey, notice_now: f64) -> bool {
        if self.native_replay_navigation(notice_now).is_some_and(|proof| proof.key == key) {
            self.replay_navigation_claim = Some(true);
            true
        } else { false }
    }

    fn clear_replay_navigation(&mut self) {
        if let Some(proof) = self.replay_navigation.take() { proof.revoke(); }
        self.replay_navigation_claim = None;
    }

    fn push_toast(&mut self, kind: ToastKind, now: f64, title: impl Into<String>, body: impl Into<String>) {
        self.bigpicture
            .apply_focus_event(crate::bigpicture::focus_arbitrator::FocusEvent::ToastArrived);
        let replay_output = match kind {
            ToastKind::ReplayFeedback(key) => {
                let Some(proof) = self.replay_navigation.as_ref().filter(|proof| proof.key == key) else { return };
                Some(proof.asset.scope.output.clone())
            }
            _ => None,
        };
        self.toasts.push(Toast { kind, replay_output, account_popup: None, title: title.into(), body: body.into(), until: Toast::deadline(now) });
    }

    fn chat_notice_common_clear(&self) -> bool {
        !self.group_notification_covered()
    }

    fn root_chat_notice_clear(&self) -> bool {
        self.chat_notice_common_clear() && !self.hidden && !self.confirm_exit
            && !self.overlay.is_visible() && !self.bigpicture.launch_dialog
            && self.activate.is_none() && self.anti_cheat_notices.is_empty()
            && self.steam_handoffs.is_empty()
            && !self.friend_dialog.as_ref().is_some_and(|(vp, _)| *vp == egui::ViewportId::ROOT)
    }

    fn retire_root_chat_notice(&mut self) {
        self.bigpicture.retire_chat_notice();
        let mut ignored = Vec::new();
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut ignored,
        };
        self.registry.with_ext::<crate::builtin::community::Community, _>(
            "community", env, |community, _| community.retire_notice());
    }

    fn visible_chat_for_notice(&mut self, ctx: &egui::Context, target: VisibleChatTarget) -> (bool, bool) {
        let common = self.chat_notice_common_clear();
        let friends = egui::ViewportId::from_hash_of("friends-window");
        let root_clear = self.root_chat_notice_clear();
        let desktop_clear = root_clear && !self.bigpicture.active
            && !self.prefs.small_mode && self.prefs.page == "community";
        let native = self.bigpicture.chat_notice_visible(&self.state, ctx, target, root_clear);
        // This extension query is read-only apart from retiring an obsolete
        // receipt; no Action, state acknowledgement or message is produced.
        let mut ignored = Vec::new();
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut ignored,
        };
        let desktop = self.registry.with_ext::<crate::builtin::community::Community, _>(
            "community", env, |community, cx|
                community.notice_visible(cx.state, ctx, target, desktop_clear))
            .unwrap_or(false);
        let embedded = ctx.embed_viewports();
        // Root-only covers do not hide a genuinely focused standalone
        // Friends viewport; the embedded fallback shares the root cover.
        let fw_clear = common && (!embedded || root_clear)
            && !self.friend_dialog.as_ref().is_some_and(|(vp, _)| *vp == friends
                || (embedded && *vp == egui::ViewportId::ROOT));
        let fw = self.friends_window.notice_visible(&self.state, ctx, target, fw_clear);
        (native || desktop, fw)
    }

    fn group_notification_covered(&self) -> bool {
        self.demo || self.exiting || self.login.cancelling || self.login.signing_in.is_some()
            || self.bigpicture.is_lock_screen_active() || self.bigpicture.pin_modal_open()
    }

    fn notification_playback_policy(&self) -> crate::bigpicture::nav_sound::PlaybackPolicy {
        crate::bigpicture::nav_sound::PlaybackPolicy {
            ui_nav_sounds: self.prefs.ui_nav_sounds,
            do_not_disturb: self.prefs.do_not_disturb,
            system_muted: self.bigpicture.sys_status.volume_muted,
            volume_percent: self.bigpicture.sys_status.volume_percent,
        }
    }

    fn replay_feedback_covered(&self) -> bool {
        self.demo || self.exiting || self.login.cancelling
            || self.login.signing_in.is_some() || self.recording_private_surface()
            || self.bigpicture.is_lock_screen_active() || self.bigpicture.pin_modal_open()
            || self.bigpicture.osk_open() || self.bigpicture.cloud_conflict.is_open()
            || self.bigpicture.launch_dialog || self.bigpicture.activate_product.is_open()
    }

    fn retire_replay_feedback(&mut self) {
        let covered = self.replay_feedback_covered();
        let state = &self.state;
        crate::bigpicture::ReplayExitNotice::retire_if_blocked(&mut self.replay_exit_notice, state, covered);
        let launch = state.playing.map(|id| (state.steam_id, id, state.playing_revision));
        let target = self.recording_ui.target(launch);
        self.toasts.retain(|toast| {
            toast.replay_feedback_key().is_none_or(|key| key.still_visible(state, covered)
                && (state.playing.is_none() || toast.replay_source_matches(target)))
        });
        // Do not allow old proof to revive after a private cover, reconnect,
        // re-login or different launch, even when no toast remains visible.
        if self.replay_navigation.as_ref().is_some_and(|proof|
            !proof.live() || proof.login != self.qam_identity_epochs().0
            || !state.online() || !proof.key.still_visible(state, covered)
            || self.replay_navigation_claim == Some(true)
                && (!proof.key.native_target(state, covered) || !self.replay_popup_allowed(proof))) {
            self.clear_replay_navigation();
        }
    }

    pub(crate) fn chat_tab_restore_scope(&self) -> Option<chat_tab_restore::Scope> {
        let owner = self.notification_app_owner()?;
        self.chat_tab_restore_session.current(&self.state).filter(|scope| scope.owner == owner)
    }

    pub(crate) fn notification_app_owner(&self) -> Option<model::SteamId> {
        if self.demo || self.exiting || self.login.cancelling || self.login.signing_in.is_some()
            || self.state.launch_epoch == 0
        {
            return None;
        }
        notification_owner(&self.state)
    }

    fn live_event_popup_policy(&self, app: Option<model::AppId>, unscoped: PopupPolicy) -> PopupPolicy {
        let Some(key) = self.notification_app_owner()
            .and_then(|owner| AppNotificationKey::new(owner, app?)) else { return unscoped; };
        let flags = *self.flags.lock().unwrap();
        let rules = crate::bigpicture::system::notif_rules::live_policy();
        PopupPolicy::from_flags_and_app_rules(
            flags.do_not_disturb, flags.toast_messages, flags.toast_notifications,
            flags.hide_chat_previews, self.state.playing.is_some() || self.overlay.game.is_some(),
            &rules, Some(key),
        )
    }

    pub(crate) fn achievement_notification_sound(&self, event_app: model::AppId) -> bool {
        if self.state.playing != Some(event_app) || self.overlay.game.map(|(app, _)| app) != Some(event_app) {
            return false;
        }
        let Some(key) = self.notification_app_owner().and_then(|owner| AppNotificationKey::new(owner, event_app)) else {
            return false;
        };
        let flags = *self.flags.lock().unwrap();
        flags.toast_notifications && !flags.do_not_disturb
            && crate::bigpicture::system::notif_rules::live_policy()
                .allows_sound_for(NotificationCategory::AchievementUnlocked, true, Some(key))
    }

    // A controller may change the shared flags while the launcher is hidden.
    // Apply the same snapshot before previews, drawing and persistence.
    pub(crate) fn refresh_popups(&mut self) -> PopupPolicy {
        self.retire_replay_feedback();
        let flags = *self.flags.lock().unwrap();
        let rules = crate::bigpicture::system::notif_rules::live_policy();
        self.prefs.do_not_disturb = flags.do_not_disturb;
        self.prefs.toast_messages = flags.toast_messages;
        self.prefs.toast_notifications = flags.toast_notifications;
        let game = self.overlay.game;
        let in_game = self.state.playing.is_some() || game.is_some();
        let owner = self.notification_app_owner();
        let mut policy = notification_policy_for_state(
            &self.state, game.is_some(),
            flags.do_not_disturb, flags.toast_messages, flags.toast_notifications,
            flags.hide_chat_previews, &rules,
        );
        let event_policy = |app| {
            let key = owner.and_then(|owner| AppNotificationKey::new(owner, app))?;
            Some(PopupPolicy::from_flags_and_app_rules(
                flags.do_not_disturb, flags.toast_messages, flags.toast_notifications,
                flags.hide_chat_previews, in_game, &rules, Some(key),
            ))
        };
        // Achievement cards hold an exact AppId and launch instant in the overlay.
        // Do not project the current game's choices onto other categories.
        if let Some((app, _)) = game {
            policy.achievements = notification_owner(&self.state).is_some()
                && self.state.playing == Some(app)
                && event_policy(app).map_or(policy.achievements, |scoped| scoped.achievements);
        }
        // Retire old call generations (including same-account relogin) before
        // either renderer can copy a notice. No private caller/room names.
        let voice=crate::bigpicture::steam_ui::voice_toast_projection(&self.state);
        retain_current_voice_toasts(&mut self.toasts, &voice);
        // A removed friend or retired transport cannot expose an already
        // queued presence toast to either the launcher or game overlay.
        self.prune_controller_notice_cards(policy);
        let presence = &self.friend_presence;
        let state = &self.state;
        let room_covered = self.group_notification_covered();
        let epochs = self.qam_identity_epochs();
        let direct_scope = DirectNoticeScope::current(state, room_covered);
        let account_popup_owner = notification_owner(state).filter(|_| state.online() && !room_covered);
        self.toasts.retain(|toast| match toast.kind {
            ToastKind::FriendPresence(notice) =>
                friend_presence_card_current(owner, state, presence, notice, room_covered),
            ToastKind::DirectChat(scope) => direct_scope == Some(scope),
            ToastKind::GroupChat(notice) => !room_covered && notice.current(state),
            ToastKind::Steam(..) => account_popup_owner.is_some_and(|owner|
                toast.account_popup.as_ref().is_some_and(|proof| proof.is_current(owner, state.launch_epoch))),
            _ => toast.screenshot_scope_current(state, game, epochs),
        });
        // Remove already visible details before either renderer reads the queue.
        let newly_private = policy.hide_chat_previews && !self.prefs.hide_chat_previews;
        self.prefs.hide_chat_previews = policy.hide_chat_previews;
        let screenshots_allowed = self.screenshot_feedback_allowed();
        Toast::refresh_visible_with(&mut self.toasts, state, |kind| {
            notification_toast_app(kind).and_then(event_policy).unwrap_or(policy)
        }, newly_private, screenshots_allowed);
        self.overlay.set_achievement_quiet(!policy.achievements);
        policy
    }

    fn installed_scan_owner(&self) -> Option<(u64,u64)> {
        (!self.demo && !self.exiting && self.state.phase == Phase::LoggedIn
            && self.state.steam_id!=0 && self.state.launch_epoch!=0)
            .then_some((self.state.steam_id,self.state.launch_epoch))
    }

    pub(crate) fn installed_scan_state(&self, now: f64) -> InstalledScanState {
        self.local_reload.borrow().state(self.installed_scan_owner(),now)
    }

    // Reserve only from the existing authorized Properties input path.
    // The corresponding ReloadLocal action is taken once in this frame;
    // no generic reload entry can reserve or claim an installed receipt.
    pub(crate) fn reserve_installed_scan(&self, ctx: &egui::Context, now: f64) -> bool {
        let Some(owner)=self.installed_scan_owner() else {return false;};
        let viewport=ctx.viewport_id();
        let frame=ctx.cumulative_frame_nr();
        self.local_reload.borrow_mut().reserve(owner,viewport,frame,now)
    }

    fn take_installed_scan(&self, ctx: &egui::Context) -> Option<LocalReloadStamp> {
        let owner=self.installed_scan_owner();
        let viewport=ctx.viewport_id();
        let frame=ctx.cumulative_frame_nr();
        self.local_reload.borrow_mut().take_reserved(owner,viewport,frame)
    }

    fn reload_local_async(&self, ctx: &egui::Context) {
        if client::store::preview_root().is_some() {return;}
        let stamp=self.local_reload.borrow_mut().next_stamp(None);
        if let Some(stamp)=stamp {self.reload_local_stamped(ctx,stamp);}
    }

    fn reload_local_stamped(&self, ctx: &egui::Context, stamp: LocalReloadStamp) {
        if client::store::preview_root().is_some() {
            self.local_reload.borrow_mut().complete(stamp,self.installed_scan_owner(),false);
            return;
        }
        let root = (!self.local.steam_root.as_os_str().is_empty())
            .then(|| self.local.steam_root.clone());
        let tx = self.local_tx.clone();
        let ctx = ctx.clone();
        self._rt.spawn_blocking(move || {
            let snapshot=match local::load(root) {
                Ok(l) => Some(l),
                Err(e) => {tracing::warn!("local Steam library: {e}");None}
            };
            let _ = tx.send(LocalReloadReceipt { stamp,snapshot });
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }

    fn admit_local_reload(&mut self, receipt: LocalReloadReceipt) -> Option<LocalState> {
        let owner=self.installed_scan_owner();
        if !self.local_reload.borrow_mut().complete(receipt.stamp,owner,receipt.snapshot.is_some()){
            return None;
        }
        receipt.snapshot
    }

    fn accept_local_reload(&mut self, receipt: LocalReloadReceipt, ctx: &egui::Context) -> bool {
        let Some(l)=self.admit_local_reload(receipt) else{return false;};
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(watch)=&mut self.boot_media {
            watch.observe_snapshot(&l,ctx);
        } else if !self.boot_media_started {
            self.boot_media_started=true;
            self.boot_media=odin_boot_media::Watch::start(&l,ctx,self.demo);
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _=ctx;
        self.local=l;
        true
    }

    // Existing isolated Properties fixtures inject controlled completions
    // through the same reducer, never invoke local::load or production actor.
    #[cfg(test)]
    pub(crate) fn test_take_installed_scan(&self,ctx:&egui::Context)->Option<LocalReloadStamp>{
        assert!(client::store::preview_root().is_some());
        self.take_installed_scan(ctx)
    }
    #[cfg(test)]
    pub(crate) fn test_begin_generic_reload(&self)->LocalReloadStamp{
        assert!(client::store::preview_root().is_some());
        self.local_reload.borrow_mut().next_stamp(None).expect("fixture sequence")
    }
    #[cfg(test)]
    pub(crate) fn test_deliver_local_reload(&mut self,ctx:&egui::Context,
        stamp:LocalReloadStamp,snapshot:Option<LocalState>)->bool{
        assert!(client::store::preview_root().is_some());
        // Same ordering/owner/typed completion reducer; no real boot media
        // watcher or worker is involved in this synthetic fixture.
        let Some(l)=self.admit_local_reload(LocalReloadReceipt{stamp,snapshot}) else{return false;};
        let _=ctx;
        self.local=l;
        self.local_rev=self.local_rev.wrapping_add(1);
        true
    }

    fn reload_saved_async(&self, ctx: &egui::Context) {
        let tx = self.saved_tx.clone();
        let ctx = ctx.clone();
        self._rt.spawn_blocking(move || {
            let saved = client::store::load();
            let _ = tx.send(saved);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }

    fn finish_initial_saved_load(&mut self, can_submit: bool, ctx: &egui::Context) {
        if !self.saved.is_empty() {
            self.ask_language = None;
        }
        if !can_submit {
            return;
        }
        let no_auto = std::env::args().any(|a| a == "--no-auto-login");
        if !self.demo {
            if let Some(acc) = self
                .prefs
                .auto_login
                .clone()
                .filter(|_| !self.prefs.ask_account && !no_auto)
            {
                if let Some(saved_acc) = self.saved.iter().find(|s| s.account_name == acc) {
                    let saved_steam_id = saved_acc.steam_id;
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let defer = {
                        if !self.prefs.wants_offline
                            && !self.prefs.auto_offline
                            && client::store::preview_root().is_none()
                        {
                            self.boot_net = odin_boot_net::Wait::start(&acc, saved_steam_id);
                        }
                        self.boot_net.is_some()
                    };
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let defer = {
                        let _ = saved_steam_id;
                        false
                    };
                    // Offline mode sticks across restarts until "Go online".
                    if !defer {
                        if self.prefs.wants_offline {
                            self.client.send(Command::StartOffline { account: acc.clone() });
                        } else if client::store::preview_root().is_none() {
                            self.client.auto_login_saved(acc.clone());
                        } else {
                            self.client.send(Command::LoginSaved { account: acc.clone() });
                        }
                    }
                    let auto_owner = self
                        .saved
                        .iter()
                        .find(|a| a.account_name.eq_ignore_ascii_case(&acc))
                        .map(|a| a.steam_id);
                    self.login.saved_focus = auto_owner;
                    self.login.loading_offline = self.prefs.wants_offline;
                    self.login.splash_offline_ready = false;
                    self.login.signing_in = Some(acc.clone());
                    if !self.login.loading_offline
                        && crate::offline_ui::recovery_account(self, &acc)
                            .is_some_and(|row| row.steam_id == saved_steam_id)
                    {
                        #[cfg(test)]
                        let synthetic = self.startup_offline_test_inspect.clone();
                        let result = spawn_startup_offline_probe(
                            &self._rt, ctx, saved_steam_id, acc.clone(), move |owner, account| {
                                #[cfg(test)]
                                if let Some(inspect) = synthetic { return inspect(owner, account); }
                                client::offline::inspect_account_for(owner, account).is_ok()
                            },
                        );
                        self.startup_offline_probe = Some(StartupOfflineProbe {
                            owner: saved_steam_id,
                            account: acc,
                            visit: StartupOfflineVisit::Splash {
                                visit: self.login.splash_recovery_visit(),
                                attempt: None,
                            },
                            result,
                        });
                    }
                    return;
                }
            }
        }
        if self.login.signing_in == self.prefs.auto_login {
            self.login.signing_in = None;
            self.login.loading_offline = false;
        }
    }

    fn startup_offline_owner_current(&self, probe: &StartupOfflineProbe) -> bool {
        !self.demo && !self.hidden && !self.exiting && !self.confirm_exit
            && self.state.steam_id == 0
            && !self.prefs.ask_account && !self.prefs.wants_offline
            && self.prefs.auto_login.as_deref() == Some(probe.account.as_str())
            && !self.login.cancelling && !self.login.adding && !self.login.submitted
            && !self.login.loading_offline && !self.login.manual_connection_retry
            && self.login.recovery_notice.is_none()
            && self.login.offline_once == crate::login::OfflineOnce::Normal
            && self.login.saved_focus == Some(probe.owner)
            && crate::offline_ui::recovery_account(self, &probe.account)
                .is_some_and(|row| row.steam_id == probe.owner)
    }

    fn startup_offline_splash_current(&mut self, account: &str, visit: u64) -> bool {
        matches!(self.state.phase, Phase::LoggedOut | Phase::Connecting)
            && self.login.connection_error.is_none()
            && self.login.awaiting_saved(account)
            && self.login.splash_recovery_visit() == visit
    }

    fn observe_startup_offline_event(&mut self, actual: &Event, admitted: bool) {
        let Some(probe) = self.startup_offline_probe.as_mut() else { return; };
        let retire = match actual {
            Event::ConnectingScoped { attempt } => match &mut probe.visit {
                StartupOfflineVisit::Splash { attempt: current @ None, .. } if *attempt != 0 => {
                    *current = Some(*attempt);
                    false
                }
                _ => true,
            },
            Event::LoggedIn { .. } | Event::LoggedOut { .. } | Event::LoginCancelled
            | Event::LoginFailed(_) | Event::QrChallenge { .. } | Event::GuardRequired { .. } => admitted,
            _ => false,
        };
        if retire {
            self.startup_offline_probe = None;
        }
    }

    // Called before the admitted error creates its recovery card. A legacy or
    // replacement actor error must not borrow this startup attempt's worker.
    pub(crate) fn startup_offline_waits_for_error(&mut self, account: &str, attempt: u64) -> bool {
        let Some(probe) = self.startup_offline_probe.as_ref() else { return false; };
        let StartupOfflineVisit::Splash { visit, attempt: Some(current) } = probe.visit else {
            return false;
        };
        current == attempt && probe.account.eq_ignore_ascii_case(account)
            && self.startup_offline_owner_current(probe)
            && self.startup_offline_splash_current(account, visit)
    }

    pub(crate) fn bind_startup_offline_error(&mut self, visit: u64) {
        if let Some(probe) = self.startup_offline_probe.as_mut() {
            probe.visit = StartupOfflineVisit::Failure(visit);
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn startup_offline_failure_pending(&self) -> bool {
        self.startup_offline_probe.as_ref().is_some_and(|probe| {
            self.startup_offline_owner_current(probe)
                && matches!(probe.visit, StartupOfflineVisit::Failure(visit)
                    if self.login.owns_connection_visit(visit))
        })
    }

    fn finish_startup_offline_probe(&mut self, ctx: &egui::Context) {
        use tokio::sync::oneshot::error::TryRecvError;
        if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
        let Some(mut probe) = self.startup_offline_probe.take() else { return; };
        if ctx.input(|input| input.viewport().close_requested())
            || !self.startup_offline_owner_current(&probe)
        {
            return;
        }
        let current = match probe.visit {
            StartupOfflineVisit::Splash { visit, .. } =>
                self.startup_offline_splash_current(&probe.account, visit),
            StartupOfflineVisit::Failure(visit) =>
                self.state.phase == Phase::LoggedOut && self.login.signing_in.is_none()
                    && self.login.owns_connection_visit(visit)
                    && self.login.connection_error.as_ref()
                        .is_some_and(|card| card.account.eq_ignore_ascii_case(&probe.account)),
        };
        if !current { return; }
        let ready = match probe.result.try_recv() {
            Ok(ready) => ready,
            Err(TryRecvError::Closed) => false,
            Err(TryRecvError::Empty) => {
                self.startup_offline_probe = Some(probe);
                return;
            }
        };
        match probe.visit {
            StartupOfflineVisit::Splash { .. } => self.login.splash_offline_ready = ready,
            StartupOfflineVisit::Failure(_) =>
                crate::offline_ui::finish_startup_connection_error(self, probe.owner, ready),
        }
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    // Shared between attached post_frame and the headless ROOT fixture,
    // which supplies a synthetic first-paint flag, not an attached window.
    fn finish_startup_root_frame(&mut self, ctx: &egui::Context, visible_root: bool) {
        if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
        let now_ms = self.startup_boot.elapsed().as_millis() as u64;
        if self.startup_scheduler.observe_first_root_paint(now_ms, visible_root) {
            use crate::bigpicture::startup_scheduler::StartupTaskId;
            // Arm the existing local theme worker's exact deadline once.
            if let Some(delay) = self.startup_scheduler
                .background_due_in_ms(StartupTaskId::ConnectSteamSession, now_ms)
            {
                ctx.request_repaint_after_for(std::time::Duration::from_millis(delay), egui::ViewportId::ROOT);
            }
        }
        self.finish_startup_offline_probe(ctx);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.boot_net.is_some() {
            odin_boot_net::finish_frame(self, ctx);
        }
    }

    pub(crate) fn may_warm_startup_home_art(&self) -> bool {
        self.startup_scheduler.may_warm_home_art(
            self.state.online(),
            !self.demo && !self.hidden && !self.exiting,
        )
    }

    fn poll_startup_scheduler(&mut self, ctx: &egui::Context) {
        use crate::bigpicture::startup_scheduler::StartupTaskId;
        let now_ms = self.startup_boot.elapsed().as_millis() as u64;
        for task in self.startup_scheduler.poll_due_tasks(now_ms) {
            match task {
                StartupTaskId::ConnectSteamSession if !self.theme_init_spawned => {
                    self.theme_init_spawned = true;
                    let active_theme_id = self.prefs.active_theme_id.clone();
                    let (tx, rx) = mpsc::channel();
                    self.theme_init_rx = Some(rx);
                    let repaint = ctx.clone();
                    self._rt.spawn_blocking(move || {
                        let cfg_dir = client::store::config_dir();
                        let mut manager =
                            themes::ThemeManager::new(cfg_dir.join("themes"), cfg_dir.join("theme-data"));
                        match manager.sync_bundled_themes() {
                            Ok(report) => {
                                if !report.installed.is_empty() || !report.updated.is_empty() {
                                    tracing::info!(
                                        installed = ?report.installed,
                                        updated = ?report.updated,
                                        "synced bundled themes"
                                    );
                                }
                            }
                            Err(e) => tracing::warn!("sync bundled themes: {e}"),
                        }
                        manager.scan();
                        let mut last_error = None;
                        if let Some(id) = active_theme_id.as_deref() {
                            if let Err(e) = manager.activate(Some(id)) {
                                tracing::warn!("activate theme '{id}': {e}");
                                last_error = Some(e.to_string());
                            }
                        }
                        let _ = tx.send((manager, last_error));
                        repaint.request_repaint_of(egui::ViewportId::ROOT);
                    });
                }
                other => {
                    self.startup_scheduler.complete_task(other, now_ms);
                }
            }
        }
        let mut theme_done = false;
        if let Some(rx) = &self.theme_init_rx {
            match rx.try_recv() {
                Ok((mut manager, last_error)) => {
                    let mut st = self.themes.lock().unwrap();
                    if st.revision > 1 {
                        let _ = manager.activate(st.manager.active_id.as_deref());
                    } else {
                        st.last_error = last_error;
                    }
                    st.manager = manager;
                    st.revision = st.revision.wrapping_add(1);
                    st.dirty = true;
                    drop(st);
                    self.startup_scheduler.complete_task(StartupTaskId::ConnectSteamSession, now_ms);
                    theme_done = true;
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.startup_scheduler.fail_task(
                        StartupTaskId::ConnectSteamSession,
                        now_ms,
                        "theme init worker disconnected",
                    );
                    theme_done = true;
                }
            }
        }
        if theme_done {
            self.theme_init_rx = None;
        }
    }

    fn reset_account_ui(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.state.held.leave();
            self.resume_recovery.sleep_downloads = Default::default();
        }
        // Already queued UI actions may refer to the old account or its dialogs.
        retire_account_actions(actions);
        self.friends_window = Default::default();
        self.friend_filter.clear();
        self.friend_dialog = None;
        // Retire before state.apply and before clearing feedback from the old account.
        if let Some((id, _)) = self.overlay.game {
            crate::overlay::retire_game(self, ctx, id);
        }
        crate::overlay::retire_ingame(self, ctx);
        drop(client::ingame::take_new());
        self.toasts.clear();
        self.native_launcher_exit.clear();
        self.web_fallback = None;
        self.root_notice_gate = RootNoticeGate::default();
        self.activate = None;
        self.launch_popup = None;
        self.current_arg = None;
        self.back.clear();
        self.forward.clear();
        if self.state.steam_id != 0 {
            self.pending_links.clear();
        }
        crate::builtin::chat_render::clear_account_ui(ctx);
        self.overlay.clear_account_ui();
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }

    pub(crate) fn drain_events(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let language = i18n::language().steam_name();
        if self.content_language != language {
            self.content_language = language;
            clear_localized_reads(&mut self.state);
            self.bigpicture.on_language_changed(language);
        }
        self.poll_startup_scheduler(ctx);
        let mut saved_updated = false;
        while let Ok(saved) = self.saved_rx.try_recv() {
            self.saved = saved;
            saved_updated = true;
        }
        // Publish the disk inventory for the FIFO handlers, but don't let its
        // initial auto-login side effect jump ahead of current session events.
        let mut initial_saved_interrupted = false;
        let mut local_updated = false;
        while let Ok(receipt) = self.local_rx.try_recv() {
            // The watcher sees each admitted publication in delivery order,
            // never a stale completion that would roll back the inventory.
            local_updated |= self.accept_local_reload(receipt,ctx);
        }
        if local_updated {
            self.local_rev = self.local_rev.wrapping_add(1);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.exiting && self.state.launching.is_none() && self.state.playing.is_none()
            && self.boot_media.as_ref().is_some_and(|w| w.arrived(&self.local))
        {
            self.reload_local_async(ctx);
        }
        let now = ctx.input(|i| i.time);
        // Keep existing displayed-toast cleanup even if no events arrive.
        // Never reuse this pre-drain policy for later FIFO notifications.
        self.refresh_popups();
        if client::STANDALONE_ARM && self.bigpicture.active {
            // Retire stale progress before a generic Error can claim it,
            // even when Wayland has stopped painting the hidden root.
            crate::launch_popup::expire_progress(self, now);
        }
        self.toasts.retain(|t| t.until > now);
        self.client_wakes.library_signal.starting_fifo_drain();
        self.client_wakes.deadline.starting_fifo_drain();
        // Match the client observer's Probe::prepare session predicate. A
        // GameStarted event on another session/route is not a verified Sway
        // game-window receipt. Probe/fixture environments never use this path.
        let private_odin_launch_ui = client::STANDALONE_ARM && self.bigpicture.active
            && !self.demo && is_odin_session()
            && std::env::var_os("AURORA_SWAY_PID").is_some()
            && std::env::var_os("AURORA_ISOLATED_PROBE").is_none()
            && std::env::var_os("AURORA_WAYLAND_PROBE").is_none();
        while let Ok((incoming, family_received)) = self.events.try_recv() {
            // A retired login failure must not touch any of the following
            // pre-apply observers, modal/form state, notifications or focus.
            // Only the genuine, current actor attempt projects to the old
            // UI events; State still consumes the original typed receipt.
            let (e, login_source) = if matches!(&incoming,
                Event::ConnectingScoped { .. } | Event::ConnectionErrorScoped { .. })
            {
                let Some(projected) = self.state.project_login_event(&incoming).map(std::borrow::Cow::into_owned)
                    else { continue; };
                (projected, Some(incoming))
            } else {
                if self.state.project_login_event(&incoming).is_none() { continue; }
                (incoming, None)
            };
            if !content_reply_matches(&e, language) {
                self.native_launcher_exit.clear();
                continue;
            }
            let actual = login_source.as_ref().unwrap_or(&e);
            // A newer, reducer-admissible actor attempt revokes the old worker
            // even if the old card itself declines to display that new attempt.
            // Other receipts can retire it only if this login form admitted them:
            // a stale success or QR event must not steal the current cache check.
            let cancelling = self.login.cancelling;
            let admitted = self.login.admit_event(&e);
            self.observe_startup_offline_event(actual, admitted);
            if !admitted {
                self.native_launcher_exit.clear();
                continue;
            }
            if self.initial_saved_pending && interrupts_initial_saved_splash(&e) {
                initial_saved_interrupted = true;
            }
            // Every admitted raw event consumes or replaces the prior marker
            // before applying State. Never carry it past an intervening event.
            let native_exit = self.native_launcher_exit.observe(
                &self.state, &e, self.qam_login_generation,
                !self.demo && !self.exiting && !cancelling
                    && self.login.signing_in.is_none(),
            );
            #[cfg(target_os = "linux")]
            if matches!(&e, Event::LoggedIn { .. } | Event::LoggedOut { .. }
                | Event::LoginFailed(_) | Event::LoginCancelled | Event::ConnectionError { .. })
                || matches!(&e, Event::Link(link) if *link != client::Link::Online)
            {
                // Includes re-authentication of the same account.
                self.reset_voice_ptt();
            }
            if matches!(&e, Event::LoggedIn { .. } | Event::LoggedOut { .. }
                | Event::LoginFailed(_) | Event::LoginCancelled | Event::Connecting
                | Event::ConnectionError { .. } | Event::LaunchEpoch { .. })
            {
                // Retire old authority before any new login/generation can
                // become effective, including re-login to the same account.
                self.clear_network_share();
            }
            // Compare against the previous identity before applying the event.
            let switched = matches!(&e, Event::LoggedIn { steam_id, .. }
                if self.state.steam_id != 0 && self.state.steam_id != *steam_id);
            if switched || matches!(&e, Event::LoggedOut { .. } | Event::LoginFailed(_) | Event::ConnectionError { .. }) {
                self.reset_account_ui(ctx, actions);
            }
            // A fresh login/cancel retires the old visible notices and any
            // already queued account action, including a stale notification click.
            retire_login_notices(&mut self.toasts, actions, &e);
            if matches!(&e, Event::LoggedIn { .. } | Event::LoginCancelled | Event::LoggedOut { .. }
                | Event::LoginFailed(_) | Event::ConnectionError { .. })
                || matches!(&e, Event::Link(link) if *link != client::Link::Online) {
                self.clear_replay_navigation();
                self.replay_exit_notice = None;
                self.recording_ui.retire_pending_notice();
            }
            // Inbox's unseen check belongs to the pre-apply current
            // account. Recompute at this event, after earlier FIFO game/overlay
            // and account transitions, never against the pre-drain snapshot.
            if let Event::NotificationPopupOffer { proof, rows } = &e {
                let policy = self.refresh_popups();
                if self.state.online() && !self.group_notification_covered() && policy.steam
                    && notification_owner(&self.state).is_some_and(|owner|
                        proof.is_current(owner, self.state.launch_epoch))
                {
                    for n in unseen_notification_previews(rows, &self.state, policy, &self.toasts, now) {
                        let mut toast = Toast::preview(ToastKind::Steam(n.kind, n.id), now, policy.hide_chat_previews, || {
                            let (_, text) = crate::shell::notification_text(&self.state, n);
                            (i18n::tr_dyn("Notification"), text)
                        });
                        toast.account_popup = Some(proof.clone());
                        self.toasts.push(toast);
                    }
                }
            }
            let once = self.login.offline_once;
            if !cancelling {
                let startup_attempt = match actual {
                    Event::ConnectionErrorScoped { attempt, .. } => Some(*attempt),
                    _ => None,
                };
                crate::offline_ui::on_event(self, &e, now, startup_attempt);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.bigpicture.before_decky_event(&e, &self.state);
            let was_online = self.state.online();
            let prev_steam_id = self.state.steam_id;
            let prior_login = self.state.phase == client::state::Phase::LoggedIn;
            let prior_play_revision = self.state.playing_revision;
            let prior_tray_launching = self.state.launching;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let prior_playing = self.state.playing;
            let prior_launch_epoch = self.state.launch_epoch;
            if matches!(&e, Event::GameLaunching { .. }) {
                self.replay_exit_notice = None;
                self.recording_ui.retire_pending_notice();
                self.overlay.forget_ended_screenshot_launch();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if let Event::Download(d) = &e {
                let worker = self.state.held.worker().filter(|(id, _)| *id == d.app_id);
                self.resume_recovery.sleep_downloads.observe_progress(worker, d.paused);
            }
            let window_start = if private_odin_launch_ui {
                self.launch_progress.observe_window_start(&e, &self.state, self.launch_popup.as_ref())
            } else {
                crate::launch_popup::StartReceipt::Unmatched
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let resumed_play = window_start == crate::launch_popup::StartReceipt::TransportResumed;
            let voice_projection_before=crate::bigpicture::steam_ui::voice_toast_projection(&self.state);
            #[cfg(target_os="linux")]
            let voice_before = crate::bigpicture::input::VoicePttFence::observe(&self.state);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let confirmed_render_start = match &e {
                Event::GameStarted { app_id } => {
                    window_start == crate::launch_popup::StartReceipt::VerifiedGameWindow
                        || self.state.launch_scope.as_ref().is_some_and(|scope| {
                            scope.phase == client::LaunchPhase::Spawn && scope.app_id == *app_id && scope.owner == prev_steam_id
                                && scope.login_epoch == prior_launch_epoch
                                && self.state.matches_applied_launch_outcome(scope, &client::LaunchOutcome::Started)
                        })
                }
                _ => false,
            };
            let direct_before = direct_message_count(&self.state, &e);
            let group_before = group_message_count(&self.state, &e);
            let admitted = login_source.as_ref().unwrap_or(&e);
            // Only an actual matching stop may hand the pending notice to
            // the launcher. A missing launch in a later poll is ambiguous.
            let stop_notice = match admitted {
                Event::GameStopped { app_id } if native_exit.is_none() && self.state.playing == Some(*app_id) =>
                    crate::bigpicture::ReplayExitNotice::before_stop(self),
                _ => None,
            };
            Toast::mark_saved_shots_before_stop(&mut self.toasts, &self.state, self.overlay.game,
                self.qam_login_generation, admitted, now);
            self.state.apply(admitted);
            if prev_steam_id!=self.state.steam_id || prior_launch_epoch!=self.state.launch_epoch
                || prior_login!=(self.state.phase==Phase::LoggedIn)
                || matches!(admitted,Event::LoggedIn{..}|Event::LoggedOut{..}
                    |Event::LoginCancelled|Event::LoginFailed(_)) {
                self.local_reload.borrow_mut().retire_installed();
            }
            if !self.demo && !self.exiting && !cancelling {
                self.client.maybe_read_initial_family_running(&mut self.state, admitted);
            }
            // Local inactive chat bookmarks only: observe the admitted FIFO
            // event and actual post-state, never start a read or navigation.
            if !self.demo && !self.exiting {
                let retired = self.chat_tab_restore_session.observe(&self.state, admitted, &mut self.prefs.chat_tab_restore);
                for target in retired {
                    self.bigpicture.retire_chat_restore_target(self.state.steam_id, target.into());
                }
            }
            // Revoke a claimed pending worker in this very account/game event,
            // before the subsequent native layer or Gallery paint.
            if self.replay_navigation.as_ref().is_some_and(|proof|
                !proof.key.still_visible(&self.state, self.replay_feedback_covered())
                || !self.state.online()
                || self.replay_navigation_claim == Some(true)
                    && !proof.key.native_target(&self.state, self.replay_feedback_covered())) {
                self.clear_replay_navigation();
            }
            if matches!(&e, Event::Connecting | Event::ConnectionError { .. } | Event::LoggedIn { .. }
                | Event::LoggedOut { .. } | Event::LoginCancelled | Event::LoginFailed(_)
                | Event::LaunchEpoch { .. } | Event::Link(_))
            {
                // Legacy mode commands keep their UI-observed identity, not
                // whatever newer owner or connection the actor has started.
                self.client.observe_recovery_state(&self.state);
                // Even a same-account/same-epoch reconnect in one event drain
                // cannot resurrect a paint from the previous connection.
                self.friends_window.retire_notice();
                self.bigpicture.retire_chat_notice();
            }
            let friend_notices = self.friend_presence.observe(
                &self.state, &e, !self.demo && !self.exiting && !cancelling && self.login.signing_in.is_none(),
            );
            // Friend, group, voice and achievement deliveries below use this event's
            // accepted post-state; earlier FIFO overlay updates have committed.
            let post_popups = self.refresh_popups();
            if !friend_notices.is_empty() {
                let playback = self.notification_playback_policy();
                let covered = self.group_notification_covered();
                for notice in friend_notices {
                    let kind = ToastKind::FriendPresence(notice);
                    let policy = self.live_event_popup_policy(notification_toast_app(kind), post_popups);
                    policy.dispatch_friend_presence_notification(notice, covered, playback, |effect| match effect {
                        NotificationEffect::Popup => {
                            let (title, body) = friend_presence_toast_text(&self.state, notice);
                            self.push_toast(kind, now, title, body);
                        }
                        NotificationEffect::Sound => {
                            use crate::bigpicture::nav_sound::{self, Cue};
                            nav_sound::play_with_policy(Cue::Confirm, playback);
                        }
                    });
                }
            }
            if let Event::GroupMessage(m) = &e {
                let (open_main, open_fw) = self.visible_chat_for_notice(
                    ctx, VisibleChatTarget::Group(m.group_id, m.chat_id));
                if let Some(notice) = new_group_message(
                    &self.state, &e, group_before, open_main, open_fw, self.group_notification_covered(),
                ) && let Some(g) = self.state.chat_groups.get(&m.group_id)
                {
                    let kind = ToastKind::GroupChat(notice);
                    let playback = self.notification_playback_policy();
                    post_popups.dispatch_notification(kind, playback, |effect| match effect {
                        NotificationEffect::Popup => {
                            let toast = Toast::preview(kind, now, post_popups.hide_chat_previews, || {
                                let group_name = self.state.group_display_name(g);
                                let sender = self.state.persona(m.from).display_name();
                                let preview = crate::builtin::chat_render::toast_preview(&m.text, &m.media);
                                (group_name, format!("{sender}: {preview}"))
                            });
                            self.toasts.push(toast);
                        }
                        NotificationEffect::Sound => {
                            use crate::bigpicture::nav_sound::{self, Cue};
                            nav_sound::play_with_policy(Cue::Confirm, playback);
                        }
                    });
                }
            }
            if let Event::Message(m) = &e {
                let (open_main, open_fw) = self.visible_chat_for_notice(ctx, VisibleChatTarget::Friend(m.friend));
                let open = open_main || open_fw;
                if new_direct_message(&self.state, &e, direct_before, open)
                    && let Some(scope) = DirectNoticeScope::current(&self.state, self.group_notification_covered())
                {
                    let kind = ToastKind::DirectChat(scope);
                    // One current snapshot for both decisions, including game
                    // transitions already applied in this event drain.
                    let policy = self.refresh_popups();
                    let playback = self.notification_playback_policy();
                    policy.dispatch_notification(kind, playback, |effect| {
                        match effect {
                            NotificationEffect::Popup => {
                                let toast = Toast::preview(kind, now, policy.hide_chat_previews, || {
                                    let name = self.state.persona(m.from).name;
                                    (name, crate::builtin::chat_render::toast_preview(&m.text, &m.media))
                                });
                                self.toasts.push(toast);
                            }
                            NotificationEffect::Sound => {
                                use crate::bigpicture::nav_sound::{self, Cue};
                                nav_sound::play_with_policy(Cue::Confirm, playback);
                            }
                        }
                    });
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            client::observe_managed_render_launch(
                (prev_steam_id, prior_launch_epoch, prior_playing, prior_play_revision),
                &self.state, &e, confirmed_render_start, resumed_play,
            );
            // Even an account/reconnect round-trip within one event-drain
            // invalidates a queued or accepted request from an older epoch.
            if prev_steam_id != self.state.steam_id || prior_play_revision != self.state.playing_revision
                || was_online != self.state.online()
                || matches!(&e, Event::LoggedOut { .. } | Event::LoggedIn { .. }
                    | Event::ConnectionError { .. } | Event::LoginFailed(_) | Event::LoginCancelled
                    | Event::GameLaunching { .. } | Event::GameStarted { .. } | Event::GameStopped { .. })
            {
                self.client_lifecycle_session = self.client_lifecycle_session.saturating_add(1);
            }
            #[cfg(target_os = "linux")]
            if voice_before.retires(&crate::bigpicture::input::VoicePttFence::observe(&self.state)) {
                self.reset_voice_ptt();
                crate::bigpicture::input::revoke_voice_input(ctx);
            }
            let voice_projection = crate::bigpicture::steam_ui::voice_toast_projection(&self.state);
            retain_current_voice_toasts(&mut self.toasts, &voice_projection);
            let permitted = notification_owner(&self.state).is_some() && !self.demo;
            // Compare the exact accepted ticket set across THIS event's
            // same authenticated session. A repeat poll, a suppressed
            // notification or an expired display card cannot replay it.
            for key in new_voice_toasts(&voice_projection_before, &voice_projection, post_popups, permitted, admitted) {
                self.push_toast(ToastKind::Voice(key), now, i18n::tr_dyn(key.label()), "");
            }
            // QAM's account/login and game identities are independent of the
            // supervised client-lifecycle fence. A same-account LoggedIn is a
            // new authenticated login even if the numeric account is unchanged.
            let login_changed = reader_login_handoff(
                prev_steam_id, prior_login, prior_launch_epoch, &self.state, admitted,
                || crate::bigpicture::reader_resume_boundary(
                    ctx, crate::bigpicture::system::accessibility::reader::ResumeBoundary::Retire,
                ),
            );
            if self.tray.wayland() && (login_changed || prior_play_revision != self.state.playing_revision
                || prior_launch_epoch != self.state.launch_epoch || prior_tray_launching != self.state.launching)
            {
                self.tray_restore.retire_gestures(std::time::Instant::now());
            }
            if login_changed {
                self.qam_login_generation = self.qam_login_generation.wrapping_add(1).max(1);
                self.qam_report_draft = None;
            }
            // State increments playing_revision for every GameStarted, and
            // only matching GameStopped, including a relaunch of the same AppId.
            if prior_play_revision != self.state.playing_revision || prev_steam_id != self.state.steam_id {
                self.qam_game_instance = self.qam_game_instance.wrapping_add(1).max(1);
            }
            #[cfg(target_os = "linux")]
            if matches!(&e, Event::Voice(model::voice::VoiceEvent::State(_) | model::voice::VoiceEvent::Settings(_))
                | Event::VoiceScope(_) | Event::VoiceSessionScope(_)) {
                self.revoke_stale_voice_ptt();
            }
            #[cfg(target_os = "linux")]
            if login_changed {
                self.recording_trim.invalidate();
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if prev_steam_id != self.state.steam_id || !resumed_play && matches!(&e,
                Event::LaunchMode { .. } | Event::GameLaunching { .. } | Event::GameStarted { .. }
                | Event::LoggedOut { .. } | Event::LoggedIn { .. } | Event::ConnectionError { .. }
                | Event::LoginFailed(_) | Event::LoginCancelled)
            {
                crate::odin_sway::nested::invalidate(true);
            }
            if prior_play_revision != self.state.playing_revision || login_changed {
                if !self.demo { crate::bigpicture::revoke_recording_ui(self); }
                if !login_changed {
                    self.replay_exit_notice = stop_notice.filter(|notice| notice.current(&self.state, false));
                }
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let render_scope_changed = prior_launch_epoch != self.state.launch_epoch
                || resumed_play || matches!(&e, Event::Link(_) | Event::ConnectionError { .. }
                    | Event::LoginFailed(_) | Event::LoginCancelled | Event::LoggedOut { .. });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let render_scope_changed = false;
            if render_scope_changed || prior_play_revision != self.state.playing_revision || prev_steam_id != self.state.steam_id {
                self.client.observe_playing_revision(self.state.steam_id, self.state.playing_revision);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            self.client.observe_transfer_worker(self.state.steam_id, self.state.held.worker());
            self.bigpicture.observe_settings_family(&self.state, &e, family_received);
            bump_state_revs(&e, prev_steam_id, &mut self.apps_rev, &mut self.player_games_rev);
            if client::STANDALONE_ARM {
                self.launch_progress.observe(&e, &self.state, window_start);
            }
            match &e {
                Event::LoggedIn { account, .. } => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    self.resume_recovery.on_logged_in();
                    self.cancel_steam_handoffs();
                    self.download_queue_restore_pending = true;
                    // A late success can precede the queued switch. Preserve
                    // the new selection until its own result arrives.
                    if self.login.signing_in.is_none() || self.login.awaiting_saved(account) {
                        if !self.demo && !once.protected() {
                            self.prefs.auto_login = Some(account.clone());
                        }
                        self.login = Default::default();
                    }
                }
                Event::Link(link) if was_online && *link != client::Link::Online => {
                    self.cancel_steam_exits();
                }
                // A cancelled login crossed into the engine's session loop.
                // Its account was never shown, so keep the picker and defaults.
                Event::LoggedOut { .. } if cancelling => self.state.last_error = None,
                Event::LoggedOut { reason } => {
                    self.download_queue_restore_pending = false;
                    self.anti_cheat_notices.clear();
                    self.cancel_steam_handoffs();
                    // Retire a departing session, but a terminal notice while
                    // already on the picker must not close that picker or
                    // restart its window; there is no old UI session to keep.
                    if prior_login || reason == "Logged out" {
                        if !self.bigpicture.system.is_steam_deck() {
                            self.bigpicture.leave_for_account_change(ctx);
                        }
                        self.window_mode = None;
                        self.monitor_clamped = false;
                    }
                    if reason == "Logged out" && !once.protected() {
                        self.prefs.auto_login = None;
                        self.prefs.wants_offline = false;
                    }
                    self.reload_saved_async(ctx);
                }
                // Store actions that failed (they used to be silent).
                Event::StoreError(e) => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let suppress = self.suppress_resume_network_error(e);
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let suppress = false;
                    if !suppress {
                        self.toast(now, i18n::tr_dyn(e), "");
                        self.record_web_failure(e, true);
                    }
                }
                Event::WishlistStatus(client::WishlistStatus::Failed(_)) => {
                    self.toast(now, i18n::t!("Couldn't load your wishlist."), "");
                    self.record_web_failure("愿望单网页请求失败", false);
                }
                Event::WishlistStatus(client::WishlistStatus::Unconfirmed(_)) => {
                    self.toast(now, i18n::t!("Your wishlist change hasn't been confirmed. Reload to check it."), "");
                }
                Event::CartStatus(client::CartStatus::Failed(_)) => {
                    self.toast(now, i18n::t!("Couldn't load your cart."), "");
                    self.record_web_failure("购物车网页请求失败", false);
                }
                Event::CartStatus(client::CartStatus::Unconfirmed(_)) => {
                    self.toast(now, i18n::t!("Your cart change hasn't been confirmed. Reload to check it."), "");
                }
                Event::QrChallenge { url } => self.login.receive_qr(url),
                Event::LoginFailed(msg) => {
                    self.download_queue_restore_pending = false;
                    // A background QR refresh or a different account failing
                    // must not erase the saved offline account selection.
                    if !once.protected() && self.prefs.auto_login.as_deref().is_some_and(|last| self.login.awaiting_saved(last)) {
                        self.prefs.auto_login = None;
                    }
                    self.reload_saved_async(ctx);
                    self.login.on_failed(msg, !self.saved.is_empty());
                }
                Event::AccountInfo { .. } => self.reload_saved_async(ctx),
                Event::GroupJoined(gid) => {
                    if self.friends_window.open {
                        self.friends_window.retire_notice();
                        self.friends_window.chat = Some(crate::builtin::group_chat::ChatTarget::Group(*gid));
                        self.friends_window.group_ui.chat_id = None;
                    }
                }
                Event::ChatGroupRemoved(gid) => {
                    if self.friends_window.chat == Some(crate::builtin::group_chat::ChatTarget::Group(*gid)) {
                        self.friends_window.retire_notice();
                        self.friends_window.chat = None;
                        self.friends_window.group_ui.chat_id = None;
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Event::SteamExitRequested { app_id, request_id } => {
                    self.steam_handoffs.push_back(SteamHandoffNotice {
                        exit: true, owner: self.state.steam_id, epoch: self.state.launch_epoch, consent: Default::default(),
                        app_id: *app_id, request_id: *request_id, reason: String::new(), by_preference: false,
                    });
                }
                Event::SteamHandoffRequested { app_id, request_id, reason, by_preference } => {
                    self.steam_handoff_tracker.clear_app(*app_id);
                    self.steam_handoffs.push_back(SteamHandoffNotice {
                        exit: false,
                        owner: self.state.steam_id, epoch: self.state.launch_epoch, consent: Default::default(),
                        app_id: *app_id, request_id: *request_id, reason: reason.clone(), by_preference: *by_preference,
                    });
                }
                Event::AntiCheatWarning { app_id, install_dir, args, skip_cloud } => {
                    if !self.prefs.anti_cheat_acknowledged.contains(app_id)
                        && !self.anti_cheat_notices.iter().any(|notice| notice.app_id == *app_id)
                    {
                        self.anti_cheat_notices.push_back(AntiCheatNotice {
                            app_id: *app_id,
                            install_dir: install_dir.clone(),
                            args: args.clone(),
                            skip_cloud: *skip_cloud,
                        });
                    }
                }
                Event::DownloadQueue(q) => {
                    if self.download_queue_restore_pending {
                        self.download_queue_restore_pending = false;
                        if !q.is_empty() {
                            self.toast(
                                now,
                                i18n::t!("Download queue restored ({n})", n = q.len()),
                                i18n::t!("Active downloads will resume on next launch"),
                            );
                        }
                    }
                }
                Event::LaunchScoped { scope, outcome } => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let cancelled_ui = self.launch_progress.scoped_cancel_ui(
                        self.launch_popup.as_ref(), &self.state, scope,
                    );
                    if let Some(cancelled) = self.launch_progress.observe_scoped(
                        &mut self.launch_popup, &self.state, scope, outcome, now,
                    ) {
                        if cancelled {
                            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                            if let Some((notice, owned_modal)) = cancelled_ui {
                                if let Some(notice) = notice {
                                    self.toast(now, notice.title(), String::new());
                                }
                                if owned_modal && private_odin_launch_ui && self.launch_popup.is_none() {
                                    let env = Env {
                                        state: &self.state, local: &self.local, theme: &self.prefs.theme,
                                        zoom: self.prefs.zoom, client: &self.client, actions: &mut *actions,
                                    };
                                    let other_library_dialog = self.registry
                                        .with_ext::<crate::builtin::library::Library, _>("library", env, |lib, _| {
                                            lib.launch_dialog_pending_for(true) || lib.has_cloud_hold()
                                        }).unwrap_or(true);
                                    if self.bigpicture.launch_dialog && !other_library_dialog
                                        && !self.bigpicture.cloud_conflict.is_open()
                                        && !self.exiting && !self.confirm_exit
                                        && self.anti_cheat_notices.is_empty() && self.steam_handoffs.is_empty()
                                    {
                                        self.bigpicture.launch_dialog = false;
                                    }
                                }
                            }
                            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                            self.toast(now, i18n::t!("Game launch cancelled."), String::new());
                        }
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                Event::LaunchAbortStatus { app_id, status } => {
                    // Legacy AppID-only receipt remains informative for an
                    // actual running game, but never confirms/closes a new
                    // pre-start transaction. That requires LaunchScoped.
                    let pending_same_app = self.launch_popup.as_ref().is_some_and(|p| {
                        p.app_id == *app_id && matches!(p.stage, crate::launch_popup::Stage::Launching)
                    });
                    if !pending_same_app && (!matches!(status, client::LaunchAbortStatus::Stopped)
                        || self.state.playing == Some(*app_id))
                    {
                    let message = match status {
                        client::LaunchAbortStatus::Waiting => i18n::t!("Stop requested. Waiting to verify the game window."),
                        client::LaunchAbortStatus::Unavailable => i18n::t!("The game may still start. If it does, use Stop Game."),
                        client::LaunchAbortStatus::Stopped => i18n::t!("Stopped"),
                    };
                    self.toast(now, message, self.state.app_name(*app_id).unwrap_or_default().to_owned());
                    }
                    ctx.request_repaint();
                }
                Event::GameStarted { app_id } => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if private_odin_launch_ui && crate::launch_popup::retire_superseded_native_failure(
                        &mut self.launch_popup, &self.state, *app_id,
                    ) {
                        // Only retire the old Failed object, not a pending
                        // launch, Cloud/PIN or any higher modal's authority.
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    let progress_retired = if private_odin_launch_ui {
                        crate::launch_popup::retire_verified_start(
                            &mut self.launch_popup, &mut self.launch_progress, *app_id, window_start,
                        )
                    } else {
                        None
                    };
                    // Only the exact retired popup may own the persisted launch
                    // modal flag. Recheck live library/consent blockers too; a
                    // newly opened conflict or handoff must never be hidden.
                    if progress_retired == Some(true) {
                        let env = Env {
                            state: &self.state, local: &self.local, theme: &self.prefs.theme,
                            zoom: self.prefs.zoom, client: &self.client, actions: &mut *actions,
                        };
                        let other_library_dialog = self.registry
                            .with_ext::<crate::builtin::library::Library, _>("library", env, |lib, _| {
                                lib.launch_dialog_pending_for(true) || lib.has_cloud_hold()
                            }).unwrap_or(true);
                        if self.bigpicture.launch_dialog && !other_library_dialog
                            && !self.bigpicture.cloud_conflict.is_open()
                            && !self.exiting && !self.confirm_exit
                            && self.anti_cheat_notices.is_empty() && self.steam_handoffs.is_empty()
                        {
                            self.bigpicture.launch_dialog = false;
                            // Reconcile once after the complete FIFO; a Cloud
                            // review can become foreground later in this drain.
                        }
                    }
                    if progress_retired.is_some() {
                        // This event path works even when the game occludes
                        // ROOT. Request redraw, but do not wait for a paint.
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    crate::bigpicture::qa_state_sync_running_game(&self.state, ctx);
                    self.bigpicture.apply_focus_event(
                        crate::bigpicture::focus_arbitrator::FocusEvent::GameStarted { app_id: *app_id },
                    );
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if window_start == crate::launch_popup::StartReceipt::VerifiedGameWindow
                        && !self.bigpicture.is_windowed() && self.state.steam_id != 0
                        && self.state.playing == Some(*app_id)
                    {
                        crate::odin_sway::nested::start(self.state.steam_id, *app_id, self.state.playing_revision);
                    }
                    if let Some((previous, _)) = self.overlay.game.filter(|(id, _)| id != app_id) {
                        crate::overlay::retire_game(self, ctx, previous);
                    }
                    self.overlay.game_started(*app_id, client::app_overlay_enabled(*app_id));
                    // Preserve desktop and matched external-route feedback.
                    // An unmatched/duplicate Odin start must not turn a
                    // different or newly replaced progress popup into a timed
                    // Running popup (which would later disappear by paint).
                    if !private_odin_launch_ui
                        || window_start == crate::launch_popup::StartReceipt::MatchedExternalStart
                    {
                        if let Some(p) = self.launch_popup.as_mut().filter(|p| p.app_id == *app_id) {
                            p.stage = crate::launch_popup::Stage::Running(now);
                        }
                    }
                }
                Event::GameStopped { app_id } => {
                    crate::bigpicture::qa_state_sync_running_game(&self.state, ctx);
                    let _exit = self.bigpicture.apply_focus_event(
                        crate::bigpicture::focus_arbitrator::FocusEvent::GameExited { app_id: *app_id },
                    );
                    // A hidden Wayland root may not paint again until after
                    // the next Run link has already checked launch_popup.
                    if client::STANDALONE_ARM && self.bigpicture.active
                        && self.launch_popup.as_ref().is_some_and(|p| {
                            p.app_id == *app_id && matches!(p.stage, crate::launch_popup::Stage::Running(_))
                        })
                    {
                        self.launch_popup = None;
                    }
                    if crate::overlay::retire_stopped_game(self, ctx, *app_id) {
                        let permitted = self.prefs.bp_manage_screenshots_after_game && !self.demo
                            && self.state.phase == client::state::Phase::LoggedIn;
                        let show_gallery = self.overlay.finish_game_screenshots(
                            *app_id, model::account_id(self.state.steam_id), permitted);
                        self.overlay.game_stopped(ctx);
                        if show_gallery {
                            self.bigpicture.open_post_game_screenshots(*app_id, now);
                        }
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if prior_playing == Some(*app_id) {
                        if private_odin_launch_ui && _exit.refocus_launcher_window
                            && !self.bigpicture.is_windowed() && self.state.playing.is_none()
                            && self.state.launching.is_none() && !self.bigpicture.is_lock_screen_active()
                            && !self.bigpicture.pin_modal_open() && !self.bigpicture.osk_open()
                            && !self.bigpicture.cloud_conflict.is_open() && !self.bigpicture.launch_dialog
                            && !self.exiting && !self.confirm_exit
                        {
                            crate::odin_sway::nested::stopped(self.state.steam_id, *app_id, prior_play_revision);
                        } else {
                            crate::odin_sway::nested::invalidate(true);
                        }
                    }
                    // This notice does not own the stop. Only after its
                    // existing cleanup and exact State revision committed may
                    // the immediately preceding marker be rendered once.
                    if let Some(notice) = native_exit.filter(|n| {
                        n.committed_stop(&self.state, self.qam_login_generation, prior_play_revision)
                    }) {
                        let game = self.state.app_name(notice.app_id)
                            .filter(|s| !s.is_empty()).map(|s| s.to_string())
                            .unwrap_or_else(|| format!("App {}", notice.app_id));
                        let (title, body) = notice.text(i18n::language(), &game);
                        self.toast(now, title, body);
                        ctx.request_repaint_of(egui::ViewportId::ROOT);
                    }
                    self.reload_local_async(ctx);
                }
                Event::GameOverlay { app_id, dialog, target } => {
                    self.handle_game_overlay(ctx, *app_id, dialog, target, actions);
                }
                Event::GameTextInputOpen {
                    app_id,
                    token,
                    pid,
                    request_id,
                    floating,
                    password,
                    multiline,
                    description,
                    char_max,
                    existing_text,
                    rect,
                } => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let opened = crate::bigpicture::odin::open_game_keyboard_for_request(
                        self,
                        ctx,
                        crate::bigpicture::odin::SteamworksTextInputRequest {
                            app_id: *app_id,
                            token: token.clone(),
                            pid: *pid,
                            request_id: *request_id,
                            floating: *floating,
                            password: *password,
                            multiline: *multiline,
                            description: description.clone(),
                            char_max: *char_max,
                            existing_text: existing_text.clone(),
                            rect: *rect,
                        },
                    );
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let opened = {
                        let _ = (pid, password, multiline, description, char_max, rect);
                        false
                    };
                    if !opened {
                        self.client.send(Command::TextInputReply {
                            key: client::text_request::TextRequestKey {
                                app_id: *app_id, token: token.clone(), pid: *pid, request_id: *request_id,
                            },
                            floating: *floating,
                            submitted: false,
                            text: existing_text.clone(),
                        });
                    }
                }
                Event::GameTextInputDismiss { app_id, token, pid, request_id } => {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    crate::bigpicture::odin::dismiss_game_keyboard_request(
                        self,
                        &client::text_request::TextRequestKey {
                            app_id: *app_id, token: token.clone(), pid: *pid, request_id: *request_id,
                        },
                    );
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    let _ = (app_id, token, pid, request_id);
                }
                Event::AchievementUnlocks { app_id, since, achievements } => {
                    if notification_owner(&self.state).is_some() && post_popups.steam {
                        self.overlay.achievement_unlocked(*app_id, *since, achievements);
                    }
                }
                Event::GameAchievementsUnlocked { app_id, achievements } => {
                    if notification_owner(&self.state).is_some() && post_popups.steam
                        && client::app_overlay_enabled(*app_id) {
                        let cue_owner = self.notification_app_owner()
                            .filter(|_| self.achievement_notification_sound(*app_id))
                            .map(|owner| (owner, self.state.launch_epoch));
                        self.overlay.game_achievements_unlocked(*app_id, achievements, cue_owner);
                    }
                }
                Event::ControllerLayoutRoute { app_id, enabled } => {
                    self.overlay.set_controller_route(*app_id, *enabled);
                }
                Event::ControllerLayoutApplied { app_id, source } => {
                    self.overlay.set_controller_applied(*app_id, source.clone());
                }
                Event::MoveFinished { result: Ok(_), .. } | Event::RestoreFinished { result: Ok(_), .. } => {
                    self.reload_local_async(ctx);
                }
                Event::Error(msg) => {
                    if let Some(notice) = crate::launch_popup::dismiss_if_stale_or_cancelled(self, msg) {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        let duplicate_scoped_cancel = private_odin_launch_ui
                            && matches!(self.state.launch_outcome.as_ref(), Some(client::LaunchOutcome::Cancelled))
                            && msg.trim().eq_ignore_ascii_case("Game launch cancelled.");
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let duplicate_scoped_cancel = false;
                        if !duplicate_scoped_cancel {
                            self.toast(now, notice.title(), "");
                        }
                        ctx.request_repaint();
                    } else {
                        let online = self.state.online();
                        let legacy_unscoped = !private_odin_launch_ui
                            && !self.launch_progress.owns_scoped_popup(self.launch_popup.as_ref());
                        match self.launch_popup.as_mut().filter(|p| legacy_unscoped
                            && matches!(p.stage, crate::launch_popup::Stage::Launching)) {
                            Some(p) => {
                                let (failure_msg, preformatted) = if !online {
                                    let diag = client::diagnose_ordinary_launch_error(msg);
                                    if diag.fault == client::OrdinaryLaunchFault::OfflineUnavailable {
                                        let formatted = if i18n::language() == i18n::Lang::SimplifiedChinese {
                                            client::offline_launch_prompt(&p.name).full_message()
                                        } else {
                                            diag.full_message()
                                        };
                                        (formatted, true)
                                    } else {
                                        (msg.clone(), false)
                                    }
                                } else {
                                    (msg.clone(), false)
                                };
                                p.stage = crate::launch_popup::Stage::Failed {
                                    message: failure_msg,
                                    preformatted,
                                };
                            }
                            None => {
                                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                                let suppress = self.suppress_resume_network_error(msg);
                                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                                let suppress = false;
                                if !suppress {
                                    self.toast(now, i18n::t!("Something went wrong"), i18n::tr_dyn(msg));
                                    if classify_web_failure(msg)
                                        .is_some_and(|kind| !matches!(kind, WebFailureKind::RequestFailed(_)))
                                    {
                                        self.record_web_failure(msg, true);
                                    }
                                }
                            }
                        }
                    }
                }
                // The authenticated client owns the terminal receipt and its reason.
                Event::Voice(model::voice::VoiceEvent::Ended(why)) => {
                    #[cfg(target_os = "linux")]
                    self.reset_voice_ptt();
                    use model::voice::CallEnd;
                    match why {
                        CallEnd::Finished => {}
                        CallEnd::Declined => self.toast(now, i18n::t!("Call declined"), ""),
                        CallEnd::NoAnswer => self.toast(now, i18n::t!("No answer"), ""),
                        CallEnd::Failed(e) => {
                            let reason = match e.as_str() {
                                "The connection to Steam was lost" => i18n::t!("The connection to Steam was lost"),
                                "the connection to the voice server was lost" => i18n::t!("the connection to the voice server was lost"),
                                _ => i18n::t!("Voice chat failed. Try again."),
                            };
                            self.toast(now, i18n::t!("Voice chat ended"), reason);
                        }
                    }
                }
                Event::ChatTextUnconfirmed => {
                    self.toast(now, i18n::t!("Message unconfirmed"), i18n::t!("Check the conversation before sending again."));
                }
                Event::ChatAttachmentFailed(msg) => {
                    self.toast(now, i18n::t!("Attachment not sent"), i18n::tr_dyn(msg));
                }
                Event::KeyActivated(r) => {
                    if let Some(a) = &mut self.activate {
                        a.busy = false;
                        a.result = Some(r.clone());
                    }
                    if r.is_ok() {
                        self.client.send(Command::SetPersonaState(self.state.me().map(|m| m.state).unwrap_or(model::PersonaState::Online)));
                    }
                }
                _ => {}
            }
            if once.protected() {
                self.login.offline_once = once.after(&e);
            }
            let env = Env {
                state: &self.state,
                local: &self.local,
                theme: &self.prefs.theme,
                zoom: self.prefs.zoom,
                client: &self.client,
                actions: &mut *actions,
            };
            // The native catalog handles its own success, failure and retry. Do not
            // offer its request-local terminal (including error text) to unrelated panels.
            if !native_workshop_terminal(&e) {
                self.registry.broadcast(&e, env);
            }
            self.bigpicture.on_event(&e, &self.client, self.state.steam_id, actions);
        }
        // Drain the current request after the session FIFO so a logout, epoch
        // change or replacement in the same frame wins over a late reply.
        if let Some((app_id, kind, detail)) = self.steam_handoff_tracker.take_failure(self.state.steam_id, self.state.launch_epoch) {
            if !private_odin_launch_ui && !self.launch_progress.owns_scoped_popup(self.launch_popup.as_ref())
                && self.launch_popup.as_ref().is_some_and(|p| p.app_id == app_id) {
                self.launch_popup = None;
            }
            let game = self.state.app_name(app_id).filter(|s| !s.is_empty()).map(|s| s.to_string())
                .unwrap_or_else(|| format!("App {app_id}"));
            let (title, mut body) = client::handoff_failure_notice(&game, kind, detail.as_deref());
            let focus_note = i18n::t!("Official Steam handoff did not start. Returning focus to Aurora.");
            if !body.contains(focus_note) {
                if !body.is_empty() { body.push(' '); }
                body.push_str(focus_note);
            }
            self.toast(now, title, body);
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
        }
        if self.initial_saved_pending {
            let can_submit = initial_saved_splash_can_submit(
                &mut self.login, &self.state, self.prefs.auto_login.as_deref(),
                self.prefs.wants_offline,
                !initial_saved_interrupted && !self.confirm_exit && !self.exiting && !self.prefs.ask_account,
            );
            if saved_updated {
                self.initial_saved_pending = false;
                self.finish_initial_saved_load(can_submit, ctx);
            }
        }
        self.sync_active_game_app_id();
        if self.state.steam_id != 0 && !self.prefs.favorite_friends.is_empty() {
            self.prefs.migrate_legacy_favorite_friends(self.state.steam_id);
        }
    }

    fn sync_active_game_app_id(&mut self) {
        let active = self.state.playing.unwrap_or(0);
        if self.last_synced_active_game_app_id != Some(active) {
            client::pads::set_active_game_app_id(active);
            self.last_synced_active_game_app_id = Some(active);
            #[cfg(target_os = "linux")]
            if !self.demo && client::store::preview_root().is_none()
                && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
            {
                let target_app = (active != 0).then_some(active);
                use crate::bigpicture::system::{armada_power, panel_refresh};
                panel_refresh::reconcile_active_game_refresh_background(target_app);
                armada_power::queue_game_power_transition(target_app, self.state.playing_revision);
            }
        }
        // Unlike the AppID-only input mirror, this observation must see
        // every actual State revision, including a restart of the same AppID
        // with QAM closed. The writer retires its old GPU and CPU leases.
        #[cfg(target_os = "linux")]
        if !self.demo && client::store::preview_root().is_none()
            && std::env::var("AURORA_ISOLATED_PROBE").as_deref() != Ok("1")
        {
            // Retire only display evidence on a same-AppID restart, even when
            // both lifecycle events have been consumed before this frame.
            // The existing AppID-only worker queue/restoration remains untouched.
            crate::bigpicture::system::armada_power::observe_game_power_readback(
                self.state.playing, self.state.playing_revision,
            );
            let login = if self.state.phase == client::state::Phase::LoggedIn
                && !self.login.cancelling && self.login.signing_in.is_none() {
                self.state.launch_epoch
            } else { 0 };
            crate::bigpicture::system::armada_power::observe_tuning_context(
                self.state.steam_id, login, self.state.playing, self.state.playing_revision,
            );
        }
    }

    #[cfg(all(target_os="linux",target_arch="aarch64"))]
    pub(crate) fn ambient_root_foreground(&self,ctx:&egui::Context)->bool{
        !self.hidden && !self.demo && !self.exiting && !self.confirm_exit
            && ctx.viewport_id()==egui::ViewportId::ROOT
            && !ctx.input(|i|i.viewport().minimized==Some(true))
            && handoff::focused(ctx) && !self.login.cancelling && self.login.signing_in.is_none()
            && !self.resume.as_ref().is_some_and(|m|m.has_pending())
    }

    /// An explicit presented launcher action may consume only the actual
    /// current State offer; the session actor revalidates again before work.
    pub(crate) fn request_store_os_resume(&mut self,offer:client::StoreOsResumeOffer)->bool{
        if self.demo||self.exiting||!self.state.consume_store_os_resume_offer(offer){return false;}
        self.client.send(client::Command::ResumeStoreOsCoverage(offer));
        true
    }

    pub(crate) fn qam_identity_epochs(&self) -> (u64, u64) {
        (self.qam_login_generation, self.qam_game_instance)
    }

    // Local memory only. No reports, logs or attachments are persisted or
    // exported by the draft editor; same-account relogin retires its draft.
    pub(crate) fn qam_report_draft(&self, account: u64, login: u64) -> Option<&str> {
        self.qam_report_draft.as_ref().filter(|(a,l,_)| *a == account && *l == login
            && account != 0 && account == self.state.steam_id && login == self.qam_login_generation
            && self.state.phase == client::state::Phase::LoggedIn)
            .map(|(_,_,draft)| draft.as_str())
    }

    pub(crate) fn set_qam_report_draft(&mut self, account: u64, login: u64, draft: &str) {
        if account != 0 && account == self.state.steam_id && login == self.qam_login_generation
            && self.state.phase == client::state::Phase::LoggedIn && draft.chars().count() <= 1024
        {
            self.qam_report_draft = Some((account, login, draft.to_owned()));
        }
    }

    // The self-drawn launcher slideshow only observes the existing real
    // input clock; it never runs idle-power dim, sleep or restore actions.
    pub(crate) fn screensaver_idle_secs(&self, now: std::time::Instant) -> u64 {
        self.idle_power_state.idle_secs(now)
    }

    pub(crate) fn on_user_input_activity(&mut self) {
        self.pending_policy_sleep = PendingPolicySleep::default();
        use crate::bigpicture::system::display_ergonomics::IdlePowerAction;
        if let IdlePowerAction::RestoreBacklight { target_raw } =
            self.idle_power_state.on_user_activity(std::time::Instant::now())
        {
            self.spawn_zero_dpms_backlight(target_raw);
        }
    }

    fn spawn_zero_dpms_backlight(&self, target_raw: u32) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !self.demo {
            self._rt.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(cmd) = crate::odin_resume::recovery::build_logind_set_brightness_cmd(
                        crate::odin_resume::recovery::ODIN3_DSI_BACKLIGHT_DEVICE,
                        target_raw,
                    ) && let Ok(mut std_cmd) = cmd.to_std_command()
                    {
                        let _ = std_cmd.status();
                    }
                })
                .await;
            });
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = target_raw;
    }

    fn trigger_policy_sleep(&mut self, cause: PolicySleepCause) {
        if self.pending_policy_sleep.any() {
            // One cold probe may serve both independently authorized causes.
            self.pending_policy_sleep.arm(cause);
            return;
        }
        use crate::bigpicture::system::power::PowerAction;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(monitor) = &self.resume {
            monitor.set_keepalive(crate::odin_resume::KeepAliveRequest::default());
        }
        if !self.bigpicture.power.perform(PowerAction::Sleep) {
            let snap = self.bigpicture.power.snapshot();
            if should_arm_pending_policy_sleep(&snap) {
                self.pending_policy_sleep.arm(cause);
                self.bigpicture.power.probe();
            }
        }
    }

    fn tick_power_and_battery_policies(&mut self, ctx: &egui::Context) {
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction, BatteryAlertLevel, IdlePowerAction, KeepAliveInput, PowerSleepPolicy,
            POWER_SLEEP_POLICY_REV_CTX_KEY, SLEEP_INHIBIT_STATUS_CTX_KEY, evaluate_keepalive,
        };
        use crate::bigpicture::system::power::PowerAction;

        let now = std::time::Instant::now();
        let ctx_rev = ctx.data(|d| {
            d.get_temp::<u64>(egui::Id::unique(POWER_SLEEP_POLICY_REV_CTX_KEY))
                .unwrap_or(0)
        });
        let policy = self.power_sleep_policy_cache.get_or_reload(now, ctx_rev, false);

        let battery_percent = self.bigpicture.sys_status.battery_percent;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let discharging = self.bigpicture.sys_status.battery_discharge_direction();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let discharging =
            Some(battery_percent.is_some() && !self.bigpicture.sys_status.battery_charging);

        // Alert hysteresis needs stronger recovery evidence than the general
        // power-direction projection. Keep idle/deferred sleep policy unchanged.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let alert_discharging = self.bigpicture.sys_status.battery_alert_discharge_direction();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let alert_discharging = discharging;

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (trusted_source, deferred_discharge) = (self.bigpicture.sys_status.on_ac_power(), discharging);
        // The portable snapshot folds Unknown and Discharging into the same false bit.
        // Only an explicitly observed charge/full state proves AC on this path.
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (trusted_source, deferred_discharge) = if self.bigpicture.sys_status.battery_charging {
            (Some(true), Some(false))
        } else {
            (None, None)
        };
        // Keep-alive retains its legacy projection; on Odin it is not evidence for idle policy.
        let on_ac = trusted_source
            .unwrap_or(self.bigpicture.sys_status.battery_charging || battery_percent.is_none());
        let mut activity = None;
        let read_activity = |app: &Self| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let shortcut_running = app.bigpicture.is_shortcut_running();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let shortcut_running = false;
            let download = has_active_downloads(&app.state);
            let game = app.state.playing.is_some() || shortcut_running;
            let inhibited = (policy.inhibit_during_activity && (game || download))
                || app.bigpicture.watching_broadcast();
            (download, game, inhibited)
        };

        let mut power_snap = self.bigpicture.power.snapshot();
        let had_pending = self.pending_policy_sleep.any();
        if had_pending {
            let (_, _, inhibited) = *activity.insert(read_activity(self));
            let step = self.pending_policy_sleep.advance(
                &power_snap,
                &mut self.idle_power_state,
                PolicySleepFrame {
                    now, policy, source: trusted_source, inhibited,
                    critical: self.battery_guard.permits_pending_sleep(battery_percent, deferred_discharge),
                },
            );
            match step {
                PendingPolicySleepStep::ExecuteSleep => {
                    if !self.demo {
                        let _ = self.bigpicture.power.perform(PowerAction::Sleep);
                        power_snap = self.bigpicture.power.snapshot();
                    }
                }
                PendingPolicySleepStep::Wait => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                PendingPolicySleepStep::Clear => {}
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let preparing_for_sleep = self
            .resume
            .as_ref()
            .is_some_and(|m| m.preparing() || m.has_pending());
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let preparing_for_sleep = false;

        let manual_sleep_releasing = compute_manual_sleep_releasing(
            &power_snap,
            self.pending_policy_sleep.any(),
            preparing_for_sleep,
        );
        let sleep_release_started = manual_sleep_releasing && !self.last_manual_sleep_releasing;
        self.last_manual_sleep_releasing = manual_sleep_releasing;

        let rev_changed = ctx_rev != self.last_policy_rev;
        if rev_changed {
            self.last_policy_rev = ctx_rev;
        }
        let periodic_due = self
            .last_power_policy_tick
            .is_none_or(|prev| now.saturating_duration_since(prev) >= std::time::Duration::from_secs(1));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let live_transfer = !manual_sleep_releasing && self.state.downloads.iter().any(|(id, row)| {
            client::download::auto_guard::active_for_download_mode(row, self.state.download_held(*id))
        });
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let transfer_changed = std::mem::replace(&mut self.last_download_mode_request, live_transfer) != live_transfer;
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let transfer_changed = false;

        let pending_ended = had_pending && !self.pending_policy_sleep.any();
        // Re-establish any current inhibition immediately when a pending cause retires.
        if !periodic_due && !rev_changed && !sleep_release_started && !transfer_changed && !pending_ended {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if alert_discharging.is_none()
                && update_low_battery_guard(
                    &mut self.battery_guard,
                    now,
                    battery_percent,
                    alert_discharging,
                ) == BatteryAlertAction::CancelCriticalCountdown
            {
                // Do not keep a stale deadline visible until the next policy tick.
                self.critical_battery_banner_secs = None;
            }
            return;
        }
        self.last_power_policy_tick = Some(now);

        let (active_download, active_game, activity_inhibited) =
            activity.unwrap_or_else(|| read_activity(self));
        let idle_secs = self.idle_power_state.idle_secs(now);

        let decision = evaluate_keepalive(
            policy,
            KeepAliveInput {
                on_ac,
                active_download,
                active_game,
                idle_secs,
                manual_sleep_releasing,
            },
        );
        let summary = decision.status_summary(on_ac);
        if summary != self.last_sleep_inhibit_status {
            self.last_sleep_inhibit_status = summary.clone();
            ctx.data_mut(|d| {
                d.insert_temp(egui::Id::unique(SLEEP_INHIBIT_STATUS_CTX_KEY), summary);
            });
        }
        let reason_str = decision.logind_why();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(monitor) = &self.resume {
            monitor.set_keepalive(crate::odin_resume::KeepAliveRequest {
                active: decision.active,
                active_download: live_transfer,
                what: decision.what,
                reason: reason_str.to_owned(),
            });
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = reason_str;

        // Zero-DPMS idle screen dim & auto-sleep (inhibited during gameplay/downloads/broadcast).
        // Without a typed portable discharge reading, retain the pre-existing *hot*
        // behavior only. Never arm a cold probe or resurrect a revoked intent by fallback.
        let portable_hot = cfg!(not(all(target_os = "linux", target_arch = "aarch64")))
            && !power_snap.loading && power_snap.capabilities.is_some();
        let idle_policy = if self.idle_power_state.allows_sleep_source(trusted_source, portable_hot) {
            policy
        } else {
            PowerSleepPolicy { ac_sleep_mins: 0, battery_sleep_mins: 0, ..policy }
        };
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let (cur_raw, max_raw) = crate::odin_resume::recovery::read_odin3_dsi_backlight_snapshot()
            .map(|s| (Some(s.raw), s.max))
            .unwrap_or((None, 0));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let (cur_raw, max_raw) = (None, 0u32);

        // Odin must not select either idle profile until telemetry proves the source.
        // Portable targets retain their existing hot-only fallback and cold-probe gate.
        let idle_source = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            trusted_source
        } else {
            Some(on_ac)
        };
        match self.idle_power_state.tick(now, idle_policy, idle_source, activity_inhibited, cur_raw, max_raw) {
            IdlePowerAction::DimBacklight { target_raw }
            | IdlePowerAction::RestoreBacklight { target_raw } => {
                self.spawn_zero_dpms_backlight(target_raw);
            }
            IdlePowerAction::TriggerAutoSleep if !self.demo => {
                self.trigger_policy_sleep(PolicySleepCause::Idle);
            }
            IdlePowerAction::TriggerAutoSleep | IdlePowerAction::None => {}
        }

        // Low-battery hysteresis alerts & cancellable 15s critical-battery auto-sleep.
        let now_f64 = ctx.input(|i| i.time);
        match update_low_battery_guard(&mut self.battery_guard, now, battery_percent, alert_discharging) {
            BatteryAlertAction::Toast(BatteryAlertLevel::Low15) => {
                self.toast(now_f64, i18n::t!("Low battery"), i18n::t!("Battery at 15%"));
            }
            BatteryAlertAction::Toast(BatteryAlertLevel::VeryLow10) => {
                self.toast(
                    now_f64,
                    i18n::t!("Low battery"),
                    i18n::t!("Battery at 10% — plug in soon"),
                );
            }
            BatteryAlertAction::Toast(BatteryAlertLevel::Critical5) => {
                self.toast(
                    now_f64,
                    i18n::t!("Critical battery"),
                    critical_battery_toast_reading(battery_percent),
                );
            }
            BatteryAlertAction::StartCriticalCountdown { secs_remaining } => {
                self.critical_battery_banner_secs = Some(secs_remaining);
            }
            BatteryAlertAction::CancelCriticalCountdown => {
                self.critical_battery_banner_secs = None;
            }
            BatteryAlertAction::TriggerCriticalSleep => {
                self.critical_battery_banner_secs = None;
                if !self.demo {
                    self.trigger_policy_sleep(PolicySleepCause::CriticalBattery);
                }
            }
            BatteryAlertAction::None => {
                self.critical_battery_banner_secs = self.battery_guard.countdown_remaining_secs(now);
            }
        }
    }

    pub(crate) fn native_critical_battery_remaining(&self) -> Option<u8> {
        // The existing guard is the sole countdown owner. Do not invent a
        // second duration from a displayed percent or stale layer memory.
        self.critical_battery_banner_secs?;
        self.battery_guard.countdown_remaining_secs(std::time::Instant::now())
    }

    pub(crate) fn cancel_critical_battery_countdown(&mut self) -> bool {
        if self.critical_battery_banner_secs.is_some() && self.battery_guard.cancel_countdown() {
            self.critical_battery_banner_secs = None;
            true
        } else {
            false
        }
    }

    // Odin's actual Wayland layer uses the same authoritative guard. A passive
    // feedback layer paints only the current guard value, never accepts input.
    pub(crate) fn paint_critical_battery_banner(
        ctx: &egui::Context, t: &ui::Theme, secs: u8, interactive: bool,
    ) -> (bool, Option<egui::Rect>) {
        let mut cancel = false;
        let painted = egui::Area::new(egui::Id::unique("critical-battery-sleep-banner"))
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 96.0))
            .order(egui::Order::Foreground)
            .interactable(interactive)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(t.raised)
                    .stroke(egui::Stroke::new(1.5, t.danger))
                    .corner_radius(t.corner())
                    .inner_margin(egui::Margin { left: 16, right: 14, top: 10, bottom: 10 })
                    .show(ui, |ui| {
                        ui.set_max_width(520.0);
                        ui.horizontal(|ui| {
                            ui.label(ui::widgets::text_semibold(
                                format!(
                                    "{}  {}",
                                    ui::icons::WARNING,
                                    i18n::t!("Critical battery — sleeping in {secs}s", secs = secs)
                                ),
                                14.0,
                                t.text,
                            ));
                            if interactive {
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui::widgets::button(
                                        ui, t, None, i18n::t!("Cancel"),
                                        ui::widgets::Kind::Secondary, ui::widgets::Size::Sm,
                                    ).clicked() { cancel = true; }
                                });
                            }
                        });
                        if interactive { ui.label(i18n::t!("Press A, B or Esc to cancel sleep")); }
                    });
            });
        let rect = painted.response.rect.intersect(ctx.content_rect());
        (cancel && interactive, (rect.is_finite() && rect.is_positive()).then_some(rect))
    }

    fn root_notice_scope(&self, ctx: &egui::Context) -> Option<RootNoticeScope> {
        (ctx.viewport_id() == egui::ViewportId::ROOT && self.state.phase == Phase::LoggedIn
            && !self.hidden && !self.exiting).then(|| RootNoticeScope {
            owner: self.state.steam_id,
            login: self.state.launch_epoch,
            viewport: ctx.viewport_id(),
            frame: ctx.cumulative_frame_nr(),
        })
    }

    fn critical_battery_banner(&mut self, ctx: &egui::Context, secs: u8) -> Option<egui::Rect> {
        let (cancel, rect) = show_root_critical_notice(ctx, &self.prefs.theme, secs);
        if rect.is_some() && cancel.clicked() && self.cancel_critical_battery_countdown() {
            ctx.request_repaint();
        }
        rect
    }

    pub(crate) fn record_web_failure(&mut self, raw: &str, fallback_to_library: bool) {
        let Some(banner) = WebFallbackBanner::from_error(raw) else { return };
        let should_fallback = fallback_to_library
            || !matches!(banner.kind, WebFailureKind::RequestFailed(_));
        self.web_fallback = Some(banner);
        if should_fallback && let Some(target) = WebFallbackBanner::fallback_page(&self.prefs.page) {
            self.go(target.into(), None);
        }
    }

    fn web_fallback_banner(
        &mut self,
        ctx: &egui::Context,
        scope: RootNoticeScope,
        armed: bool,
    ) -> Option<egui::Rect> {
        let banner = self.web_fallback.as_ref()?;
        let (buttons, rect) = show_root_web_notice(
            ctx, scope, &self.prefs.theme, banner, self.prefs.page == "library",
        );
        if rect.is_some() {
            self.root_notice_gate.web_frame = Some((scope, armed));
            // On resumption, register fresh hit geometry before accepting an
            // action; a held pointer/release or old keyboard focus cannot use
            // the critical countdown's closing frame to act on this banner.
            if !armed {
                ctx.request_repaint();
            }
            match buttons.action(armed) {
                Some(RootWebAction::Dismiss) => self.web_fallback = None,
                Some(RootWebAction::Library) => self.navigate("library".into(), None),
                None => {}
            }
        }
        rect
    }

    fn root_notice(&mut self, ctx: &egui::Context) -> Option<egui::Rect> {
        let scope = self.root_notice_scope(ctx)?;
        let critical = self.native_critical_battery_remaining();
        match self.root_notice_gate.select(
            scope, critical, self.web_fallback.is_some(),
        ) {
            RootNotice::Critical(secs) => self.critical_battery_banner(ctx, secs),
            RootNotice::Deferred => {
                // The countdown was cancelled or invalidated earlier in this
                // frame. Re-evaluate the still-live notice on the next frame.
                if self.web_fallback.is_some() {
                    ctx.request_repaint();
                }
                None
            }
            RootNotice::Web { armed } => self.web_fallback_banner(ctx, scope, armed),
            RootNotice::Empty => None,
        }
    }

    pub fn navigate(&mut self, page: String, arg: Option<String>) {
        if page != self.prefs.page || arg != self.current_arg {
            self.back.push((self.prefs.page.clone(), self.current_arg.clone()));
            self.forward.clear();
        }
        self.go(page, arg);
    }

    fn close_community_broadcast(&mut self) {
        use crate::builtin::community_home::{CommunityHome, PAGE};
        let mut actions = Vec::new();
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut actions,
        };
        self.registry.with_ext::<CommunityHome, _>(PAGE, env, |home, _| home.close_broadcast());
    }

    fn go(&mut self, page: String, arg: Option<String>) {
        if self.prefs.page == crate::builtin::community_home::PAGE && page != self.prefs.page {
            self.close_community_broadcast();
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.prefs.page == "downloads" { self.state.held.leave(); }
        self.overlay.desktop_navigation_changed();
        self.registry.navigate(&page, arg.as_deref());
        self.prefs.page = page;
        self.current_arg = arg;
    }

    pub(crate) fn restore_desktop_page(&mut self) {
        self.registry.navigate(&self.prefs.page, self.current_arg.as_deref());
    }

    pub fn go_back(&mut self) {
        if let Some((p, a)) = self.back.pop() {
            self.forward.push((self.prefs.page.clone(), self.current_arg.clone()));
            self.go(p, a);
        }
    }

    pub fn go_forward(&mut self) {
        if let Some((p, a)) = self.forward.pop() {
            self.back.push((self.prefs.page.clone(), self.current_arg.clone()));
            self.go(p, a);
        }
    }

    pub fn apply_actions(&mut self, ctx: &egui::Context, actions: Vec<Action>) {
        if !actions.is_empty() {
            // A drawer can edit the flag and hand back actions in one pass.
            self.sync_overlay_launch_preference();
        }
        let now = ctx.input(|i| i.time);
        for a in actions {
            match a {
                Action::Navigate { page, arg } => {
                    if !self.bigpicture.navigate(ctx, &page, arg.as_deref()) {
                        // navigate can leave Big Picture. The compact library
                        // cannot display the requested desktop destination.
                        self.prefs.small_mode = false;
                        self.navigate(page, arg);
                    }
                }
                Action::LibraryLaunchSent(app_id) => {
                    if let Some(game) = self.local.games.iter().find(|g| g.app_id == app_id) {
                        crate::launch_popup::on_library_launch_sent(
                            &mut self.launch_popup, self.bigpicture.active, app_id, &game.name, now,
                        );
                    }
                }
                Action::Toast(text) => self.toast(now, text, ""),
                Action::DownloadCompleteToast(text) => {
                    let policy = self.refresh_popups();
                    let kind = ToastKind::DownloadComplete;
                    let playback = self.notification_playback_policy();
                    policy.dispatch_notification(kind, playback, |effect| {
                        match effect {
                            NotificationEffect::Popup => self.push_toast(kind, now, &text, ""),
                            NotificationEffect::Sound => {
                                use crate::bigpicture::nav_sound::{self, Cue};
                                nav_sound::play_with_policy(Cue::Confirm, playback);
                            }
                        }
                    });
                }
                Action::SetTheme(t) => self.prefs.theme = t,
                Action::SetZoom(z) => self.prefs.zoom = z.clamp(0.7, 2.0),
                Action::SetEnabled { id, enabled } => {
                    self.registry.set_enabled(&id, enabled);
                    self.prefs.disabled.retain(|d| d != &id);
                    if !enabled {
                        self.prefs.disabled.push(id);
                    }
                }
                Action::OpenChat(id) => self.navigate("community".into(), Some(id.to_string())),
                Action::OpenGroupChat { group_id, chat_id } => {
                    let arg = match chat_id {
                        Some(cid) => format!("group:{group_id}:{cid}"),
                        None => format!("group:{group_id}"),
                    };
                    if self.friends_window.open {
                        self.friends_window.retire_notice();
                        self.friends_window.chat = Some(crate::builtin::group_chat::ChatTarget::Group(group_id));
                        self.friends_window.group_ui.chat_id = chat_id;
                    }
                    self.navigate("community".into(), Some(arg));
                }
                Action::ReloadLocal => {
                    if let Some(stamp)=self.take_installed_scan(ctx) {
                        self.reload_local_stamped(ctx,stamp);
                    } else {
                        self.reload_local_async(ctx);
                    }
                }
                Action::MarkRead(id) => {
                    self.state.unread.remove(&id);
                    if !self.demo && self.state.online() && id != 0 {
                        let ts = self
                            .state
                            .chats
                            .get(&id)
                            .and_then(|msgs| msgs.last())
                            .map_or(0, |m| m.time as u32);
                        self.client.send(Command::AckFriendMessage { friend: id, timestamp: ts });
                    }
                }
                Action::MarkGroupRead { group_id, chat_id } => {
                    if let Some(ts) = self.state.mark_group_read(group_id, chat_id) {
                        self.client.send(Command::AckGroupMessage { group_id, chat_id, timestamp: ts });
                    }
                }
                Action::JoinGroupInvite { group_id, chat_id, code } => {
                    self.client.send(Command::JoinChatGroup { group_id, chat_id, invite_code: code });
                }
                Action::ToggleOverlay => {
                    use crate::overlay::ManualOverlayToggle;
                    use crate::bigpicture::focus_arbitrator::ForegroundLayer;

                    let owner = self.bigpicture.focus_arbitrator.active_game_app_id();
                    let plan = self.overlay.plan_action_toggle(owner, self.prefs.overlay_enabled);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if matches!(plan, ManualOverlayToggle::Opened(Some(_))) {
                        crate::bigpicture::fence_recording_cover(self, true);
                    }
                    let restore_game_focus = match plan {
                        ManualOverlayToggle::Closed(Some(app_id)) =>
                            self.bigpicture.focus_arbitrator.should_restore_after_game_overlay_close(app_id),
                        ManualOverlayToggle::Closed(None) => owner.is_none()
                            && self.overlay.game.is_none()
                            && self.overlay.ingame.is_none()
                            && self.bigpicture.focus_arbitrator.active_layer() == ForegroundLayer::LauncherBase,
                        _ => false,
                    };
                    let outcome = self.overlay.apply_action_toggle(plan, restore_game_focus);
                    if let Some((app_id, active, event)) = outcome.game_transition() {
                        self.bigpicture.apply_focus_event(event);
                        self.client.send(Command::OverlayActivated {
                            app_id,
                            active,
                            user_initiated: true,
                        });
                    }
                }
                Action::ToggleSmallMode => self.prefs.small_mode = !self.prefs.small_mode,
                Action::EnterBigPicture => self.bigpicture.enter(ctx),
                Action::JoinGame { app_id, connect } => {
                    let now = ctx.input(|i| i.time);
                    if let Err(msg) = client::safe_connect_args(&connect) {
                        self.toast(now, i18n::t!("Something went wrong"), msg);
                    } else if self.overlay.game.is_some_and(|(id, _)| id == app_id) {
                        // A second copy would just fight the first one.
                        self.toast(now, i18n::tr("The game is already running"), i18n::tr("Join from the game's own menu."));
                    } else if let Some(g) = self.local.games.iter().find(|g| g.app_id == app_id) {
                        self.launch_popup = Some(crate::launch_popup::LaunchPopup::new(app_id, g.name.clone(), now));
                        self.client.send(Command::Launch { app_id, install_dir: g.install_dir.clone(), args: client::LaunchArgs::connect(connect) });
                    } else {
                        self.navigate("library".into(), Some(format!("install:{app_id}")));
                    }
                }
                Action::SetLanguage(code) => {
                    if let Some(lang) = i18n::Lang::from_code(&code) {
                        i18n::set_language(lang);
                        self.prefs.language = Some(code);
                    }
                }
                Action::ActivateTheme(id) => {
                    let err_msg = if let Ok(mut st) = self.themes.lock() {
                        match st.manager.activate(id.as_deref()) {
                            Ok(()) => {
                                self.prefs.active_theme_id = id.clone();
                                st.last_error = None;
                                st.revision = st.revision.wrapping_add(1);
                                st.dirty = true;
                                None
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                st.last_error = Some(msg.clone());
                                st.dirty = true;
                                Some(msg)
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(msg) = err_msg {
                        self.toast(now, "Theme error", msg);
                    }
                }
                Action::ReloadThemes => {
                    if let Ok(mut st) = self.themes.lock() {
                        st.manager.scan();
                        st.last_error = None;
                        st.revision = st.revision.wrapping_add(1);
                        st.dirty = true;
                    }
                }
                Action::SetThemeOption { theme_id, key, value } => {
                    let err_msg = if let Ok(mut st) = self.themes.lock() {
                        match st.manager.set_option_str(&theme_id, &key, &value) {
                            Ok(()) => {
                                st.last_error = None;
                                st.revision = st.revision.wrapping_add(1);
                                st.dirty = true;
                                None
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                st.last_error = Some(msg.clone());
                                Some(msg)
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(msg) = err_msg {
                        self.toast(now, "Theme option error", msg);
                    }
                }
            }
        }
        let pages = self.registry.pages();
        if !pages.iter().any(|p| p.id == self.prefs.page) {
            self.prefs.page = "library".into();
        }
    }
}

impl SteamApp {
    pub(crate) fn network_share_scope(&self) -> Option<ScreenshotUiScope> {
        (!self.demo && !self.exiting && self.login.signing_in.is_none()
            && self.state.link == client::Link::Online)
            .then(|| ScreenshotUiScope::current(&self.state)).flatten()
    }

    fn sync_network_share(&mut self) {
        let current = self.network_share_scope();
        self.prefs.reconcile_network_share(current, publish_network_share_policy);
    }

    fn clear_network_share(&mut self) {
        self.prefs.reconcile_network_share(None, publish_network_share_policy);
    }

    pub(crate) fn network_privacy_view(&self) -> NetworkShareView {
        self.prefs.network_share_view(self.network_share_scope())
    }

    pub(crate) fn request_network_privacy(&mut self, scope: ScreenshotUiScope, shown: NetworkShareView,
        desired: u8, confirmed_relaxation: bool) -> bool {
        if self.network_share_scope() != Some(scope)
            || !self.prefs.request_network_share(scope, shown, desired, confirmed_relaxation)
        { return false; }
        self.sync_network_share(); // immediate narrow; a broader value is still pending
        true
    }

    fn apply_overlay_launch_preference(&mut self, enabled: bool) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        publish_overlay_launch_preference(self.tray.wayland(), self.demo,
            Some(self.prefs.overlay_enabled), enabled, client::set_overlay_enabled);
        self.prefs.overlay_enabled = enabled;
    }

    fn sync_overlay_launch_preference(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.tray.wayland() && !self.demo {
            let enabled = self.flags.lock().unwrap_or_else(|e| e.into_inner()).overlay_enabled;
            self.apply_overlay_launch_preference(enabled);
        }
    }

    fn sync_client_preferences(&mut self, force: bool) {
        let revision = client::preferences_revision();
        if !force && self.preferences_revision == Some(revision) {
            return;
        }
        self.prefs.proton_override = client::proton_override();
        self.prefs.proton_per_app = client::app_protons();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            self.prefs.odin_display_per_app = client::odin_display::save();
        }
        self.prefs.gameplay_downloads = client::gameplay_downloads();
        let mut controller = controller_preferences_for_save();
        let mut mirror_actions = Vec::new();
        let env = Env { state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut mirror_actions };
        self.registry.with_ext::<crate::builtin::library::Library,_>("library",env,|library,_| {
            library.mask_game_input_mirror(&mut controller);
        });
        self.prefs.controller = controller;
        self.prefs.controller_bindings = client::app_bindings();
        self.preferences_revision = Some(revision);
    }

    fn sync_theme_state(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let (active_theme, fonts_key, custom_fonts, bg_path, bg_wrap, logo_path, new_snapshot, new_lib_nodes, rev) = {
            let mut st = self.themes.lock().unwrap();
            let native = st.manager.uses_native_appearance();
            if !st.dirty && st.revision == self.synced_revision && !native && !st.hot_reload
                && !self.prefs.hot_reload_themes && self.applied_theme.as_ref() == Some(&self.prefs.theme)
                && self.bg_tex_pending.is_none() && self.logo_tex_pending.is_none()
                && st.manager.resolved.as_ref().is_none_or(|theme| {
                    let want_wrap = if theme.background_fit == themes::BackgroundFit::Tile {
                        egui::TextureWrapMode::Repeat
                    } else {
                        egui::TextureWrapMode::ClampToEdge
                    };
                    theme.background_path.as_ref().is_none_or(|p| {
                        self.bg_tex.as_ref().is_some_and(|(c, w, _)| c == p && *w == want_wrap)
                            || self.bg_tex_failed.as_ref().is_some_and(|(fp, fw)| fp == p && *fw == want_wrap)
                    }) && theme.logo_path.as_ref().is_none_or(|p| {
                        self.logo_tex.as_ref().is_some_and(|(c, _, _)| c == p)
                            || self.logo_tex_failed.as_ref().is_some_and(|(fp, _)| fp == p)
                    })
                })
            {
                return;
            }
            self.prefs.hot_reload_themes = st.hot_reload;
            self.prefs.active_theme_id = st.manager.active_id.clone();

            // The watcher reads desktop settings off the UI thread. Keep it
            // alive only for opted-in themes, independently of file hot reload.
            if native {
                let created = self.native_appearance.is_none();
                let watcher = self.native_appearance.get_or_insert_with(themes::native::NativeAppearanceWatcher::new);
                #[cfg(target_os = "linux")]
                if created {
                    self.native_appearance_probe_until = Some(now + 2.0);
                }
                #[cfg(not(target_os = "linux"))]
                let _ = created;
                if let Some(appearance) = watcher.latest() {
                    #[cfg(target_os = "linux")]
                    {
                        self.native_appearance_probe_until = None;
                    }
                    if st.manager.set_native_appearance(appearance) {
                        st.revision = st.revision.wrapping_add(1);
                        st.dirty = true;
                    }
                } else {
                    #[cfg(target_os = "linux")]
                    if let Some(until) = self.native_appearance_probe_until {
                        if now < until {
                            ctx.request_repaint_after(std::time::Duration::from_millis(250));
                        } else {
                            self.native_appearance_probe_until = None;
                        }
                    }
                }
                if let Some(artwork) = watcher.latest_artwork() {
                    if !self.applied_native_artwork.as_ref().is_some_and(|old| Arc::ptr_eq(old, &artwork))
                        && ui::native_style::install(ctx, &artwork)
                    {
                        self.applied_native_artwork = Some(artwork);
                    }
                }
            } else {
                self.native_appearance = None;
                #[cfg(target_os = "linux")]
                {
                    self.native_appearance_probe_until = None;
                }
                self.applied_native_artwork = None;
                ui::native_style::clear(ctx);
            }

            if st.hot_reload && st.manager.active_id.is_some() && (now - self.last_hot_reload_check).abs() >= 0.5 {
                self.last_hot_reload_check = now;
                if st.manager.check_hot_reload() {
                    st.revision = st.revision.wrapping_add(1);
                    st.dirty = true;
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }

            let changed = st.dirty || st.revision != self.synced_revision;
            st.dirty = false;
            let rev = st.revision;

            if let Some(res) = st.manager.resolved.as_ref() {
                let theme = res.theme.clone();
                let wp = theme.weight_preset;
                let fonts_key = Some(match res.custom_fonts.as_ref() {
                    Some(_) => format!("{wp:?}:{}:{rev}", res.meta.id),
                    None => format!("{wp:?}"),
                });
                let custom_fonts = if self.applied_fonts_key != fonts_key { res.custom_fonts.clone() } else { None };
                let snap = changed.then(|| Some(snapshot_resolved(res)));
                let lib_nodes = changed.then(|| res.layout.library.clone());
                let bg_wrap = if res.background_fit == themes::BackgroundFit::Tile {
                    egui::TextureWrapMode::Repeat
                } else {
                    egui::TextureWrapMode::ClampToEdge
                };
                (theme, fonts_key, custom_fonts, res.background_path.clone(), bg_wrap, res.logo_path.clone(), snap, lib_nodes, rev)
            } else {
                let theme = Theme::default();
                let fonts_key = Some(format!("{:?}", theme.weight_preset));
                let snap = changed.then_some(None);
                let lib_nodes = changed.then(Vec::new);
                (theme, fonts_key, None, None, egui::TextureWrapMode::ClampToEdge, None, snap, lib_nodes, rev)
            }
        };

        if let Some(snap) = new_snapshot {
            self.resolved_snapshot = snap;
        }
        if let Some(nodes) = new_lib_nodes {
            *self.library_layout.lock().unwrap() = nodes;
        }
        self.synced_revision = rev;
        self.prefs.theme = active_theme;

        if self.applied_theme.as_ref() != Some(&self.prefs.theme) {
            self.prefs.theme.apply(ctx);
            self.applied_theme = Some(self.prefs.theme.clone());
        }
        if self.applied_fonts_key != fonts_key {
            ui::install_fonts_for_theme(ctx, lcd_subpixel_enabled(), self.prefs.theme.weight_preset, custom_fonts.as_ref());
            if let Some(session) = &self.overlay.ingame {
                ui::install_fonts_for_theme(&session.ctx, false, self.prefs.theme.weight_preset, custom_fonts.as_ref());
            }
            self.applied_fonts_key = fonts_key;
        }
        sync_texture(
            self._rt.handle(),
            ctx,
            &mut self.bg_tex,
            &mut self.bg_tex_pending,
            &mut self.bg_tex_failed,
            bg_path.as_deref(),
            bg_wrap,
            "theme-bg",
        );
        sync_texture(
            self._rt.handle(),
            ctx,
            &mut self.logo_tex,
            &mut self.logo_tex_pending,
            &mut self.logo_tex_failed,
            logo_path.as_deref(),
            egui::TextureWrapMode::ClampToEdge,
            "theme-logo",
        );
    }

    fn cancel_steam_handoffs(&mut self) {
        self.steam_handoff_tracker.clear();
        while let Some(notice) = self.steam_handoffs.pop_front() {
            self.resolve_steam_handoff(notice, false);
        }
    }

    fn cancel_steam_exits(&mut self) {
        let mut keep = std::collections::VecDeque::new();
        while let Some(notice) = self.steam_handoffs.pop_front() {
            if notice.exit {
                self.resolve_steam_handoff(notice, false);
            } else {
                keep.push_back(notice);
            }
        }
        self.steam_handoffs = keep;
    }

    fn draw_steam_handoff_notice(
        &self, ctx: &egui::Context, input: &mut handoff::Input,
    ) -> Option<DrawnSteamHandoff> {
        use i18n::t;
        use ui::widgets as w;
        let steam_modal = use_steam_modal(self.bigpicture.active, ctx);
        let notice = self.steam_handoffs.front()?;
        let SteamHandoffNotice { app_id, request_id, owner, .. } = *notice;
        let title = self.state.app_name(app_id).filter(|s| !s.is_empty()).map(|s| s.to_string())
            .unwrap_or_else(|| t!("App {id}", id = app_id));
        let exit = notice.exit;
        let message = if exit {
            t!("Aurora cannot verify Steam Cloud sync for {game}. Check Steam for unsynced saves or conflicts before exiting.", game = title)
        } else if notice.by_preference {
            t!("Your launch preference selects the official Steam client for {game}.", game = title)
        } else if notice.reason == client::STEAM_DRM {
            t!("{game} requires Steam DRM and the windowless Steam host is unavailable.", game = title)
        } else if notice.reason == "Steam for Linux" {
            t!("Aurora could not find a compatible Linux or Proton launch method for {game}.", game = title)
        } else {
            t!("{game} uses {system}. Its current launch method requires the official Steam client.", game = title, system = notice.reason)
        };
        let modal_id = egui::Id::unique(("confirm-steam-handoff", exit, request_id));
        let (modal, focus_accent) = if steam_modal {
            use crate::bigpicture::steam_skin::SpPalette;
            use crate::bigpicture::steam_ui::modals::draw_handoff_modal;
            let heading = if exit { t!("Exit the official Steam client?") } else { t!("Open the official Steam client?") };
            let cancel = if exit { t!("Keep Steam open") } else { t!("Cancel") };
            let action = if exit { t!("Checked, exit Steam") } else { t!("Open Steam this time") };
            let detail = (!exit).then(|| t!("Steam may show its window and sync cloud saves. Approval applies only to this launch."));
            let modal = draw_handoff_modal(ctx, modal_id, heading, &message, detail, cancel, action, input);
            (modal, SpPalette::FOCUS_BG)
        } else {
            let theme = &self.prefs.theme;
            let viewport = ctx.content_rect();
            let modal = w::modal(ctx, modal_id).show(ctx, |ui| {
                // The themed desktop fallback uses the same bounded review
                // model while keeping its own styles and button sizing.
                let width = (viewport.width() - 72.0).clamp(1.0, 480.0);
                ui.set_width(width);
                let top = ui.cursor().top();
                let heading = if exit { t!("Exit the official Steam client?") } else { t!("Open the official Steam client?") };
                ui.add(egui::Label::new(w::text_bold(heading, 20.0, theme.text)).wrap());
                ui.add_space(10.0);
                let cancel = if exit { t!("Keep Steam open") } else { t!("Cancel") };
                let action = if exit { t!("Checked, exit Steam") } else { t!("Open Steam this time") };
                let pad = theme.native_metrics.map_or(16.0, |m| m.padding[1].max(m.padding[3]));
                let gap = ui.spacing().item_spacing;
                let width_of = |label: &str| {
                    ui.painter().layout_no_wrap(label.to_owned(), w::font_medium(13.5), theme.text).size().x + 2.0 * pad
                };
                let stacked = width_of(cancel) + width_of(action) + gap.x > width;
                let row_h = theme.native_metrics.map_or(34.0, |m| m.min_height.max(34.0));
                let footer_h = if stacked { 2.0 * row_h + gap.y } else { row_h };
                let body_h = viewport.height() - 72.0 - (ui.cursor().top() - top) - footer_h - 14.0 - 3.0 * gap.y;
                handoff::review_body(ui, body_h, input, |ui| {
                    ui.add(egui::Label::new(w::text(message, 16.0, theme.text_dim)).wrap());
                    if !exit {
                        ui.add_space(8.0);
                        ui.add(egui::Label::new(w::text(t!("Steam may show its window and sync cloud saves. Approval applies only to this launch."), 14.0, theme.text_dim)).wrap());
                    }
                });
                ui.add_space(14.0);
                let can_review = ui.is_visible() && ui.opacity() >= 0.99 && body_h >= 16.0;
                let buttons = |ui: &mut egui::Ui| {
                    let back = w::button(ui, theme, None, cancel, w::Kind::Secondary, w::Size::Md);
                    let open = ui.add_enabled_ui(can_review, |ui| {
                        w::button(ui, theme, None, action, w::Kind::Primary, w::Size::Md)
                    }).inner;
                    (back, open)
                };
                if stacked { ui.vertical(buttons).inner } else { ui.horizontal(buttons).inner }
            });
            (modal, theme.accent)
        };
        Some(DrawnSteamHandoff { exit, owner, app_id, request_id, modal, focus_accent })
    }

    fn decide_steam_handoff(
        &mut self, ctx: &egui::Context, input: handoff::Input, drawn: DrawnSteamHandoff,
    ) {
        // Later UI can overlay this modal, and later actions can retire the
        // notice. Resolve only after the root pass has registered its paint.
        let Some(notice) = self.steam_handoffs.front_mut().filter(|notice| {
            notice.exit == drawn.exit && notice.owner == drawn.owner
                && notice.app_id == drawn.app_id && notice.request_id == drawn.request_id
        }) else { return };
        if !handoff::launch_notices_uncovered(&self.bigpicture) {
            notice.consent = Default::default();
            return;
        }
        let Some(allow) = notice.consent.decide_for_request(
            drawn.request_id, input, &drawn.modal, drawn.focus_accent,
        ) else { return };
        let notice = self.steam_handoffs.pop_front().unwrap();
        self.resolve_steam_handoff(notice, allow);
        ctx.request_repaint();
    }

    fn resolve_steam_handoff(&mut self, notice: SteamHandoffNotice, allow: bool) {
        let allow = allow && !self.exiting && self.state.phase == Phase::LoggedIn && notice.owner == self.state.steam_id;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let allow = allow && !self.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending());
        let SteamHandoffNotice { app_id, request_id, owner, .. } = notice;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if notice.exit {
            self.client.send(Command::ResolveSteamExit { app_id, request_id, allow });
            return;
        }
        let feedback = if allow {
            let ctx = self.client_lifecycle_ctx.clone();
            Some(self.steam_handoff_tracker.grant(owner, notice.epoch, app_id, request_id,
                move || ctx.request_repaint_of(egui::ViewportId::ROOT)))
        } else {
            self.steam_handoff_tracker.clear_app(app_id);
            if self.launch_popup.as_ref().is_some_and(|popup| popup.app_id == app_id) {
                self.launch_popup = None;
            }
            None
        };
        self.client.send(Command::ResolveSteamHandoff { app_id, request_id, allow, feedback });
    }

    fn anti_cheat_notice(&mut self, ctx: &egui::Context) {
        use i18n::t;
        use ui::{icons, widgets as w};

        let steam_modal = use_steam_modal(self.bigpicture.active, ctx);
        let Some(notice) = self.anti_cheat_notices.front() else { return };
        let app_id = notice.app_id;
        let name = self.state.app_name(app_id).unwrap_or_default();
        let modal_id = egui::Id::unique(("anti-cheat-launch", app_id));
        let mut play = false;
        let mut cancel = false;
        let modal = if steam_modal {
            let pal = crate::bigpicture::steam_skin_modals::SteamModalPalette::steam_deck();
            let steam_theme = steam_modal_theme(&self.prefs.theme, &pal);
            steam_notice_modal(modal_id, &pal).show(ctx, |ui| {
                ui.set_width(480.0);
                ui.label(w::text(icons::WARNING, 28.0, pal.destructive_accent));
                ui.label(w::text_bold(t!("Play anti-cheat games at your own risk"), 20.0, pal.header_text));
                ui.add_space(6.0);
                for text in [
                    t!("{name} uses anti-cheat. Aurora will start it through the windowless Steam host.", name = name).to_string(),
                    t!("The anti-cheat may see this as an unsupported setup. That can mean a kick, a game ban or a Steam (VAC) ban on your account, and bans are usually permanent.").to_string(),
                    t!("Some games won't start, or can't go online, without the official client.").to_string(),
                ] {
                    ui.add(egui::Label::new(w::text(text, 14.0, pal.body_text)).wrap());
                    ui.add_space(6.0);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let button = w::button(ui, &steam_theme, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                    w::autofocus(&button, true);
                    cancel = button.clicked();
                    play = w::button(ui, &steam_theme, Some(icons::PLAY), t!("Continue"), w::Kind::Danger, w::Size::Md).clicked();
                });
            })
        } else {
            let theme = &self.prefs.theme;
            w::modal(ctx, modal_id).show(ctx, |ui| {
                ui.set_width(480.0);
                ui.label(w::text(icons::WARNING, 28.0, theme.danger));
                ui.label(w::text_bold(t!("Play anti-cheat games at your own risk"), 20.0, theme.text));
                ui.add_space(6.0);
                for text in [
                    t!("{name} uses anti-cheat. Aurora will start it through the windowless Steam host.", name = name).to_string(),
                    t!("The anti-cheat may see this as an unsupported setup. That can mean a kick, a game ban or a Steam (VAC) ban on your account, and bans are usually permanent.").to_string(),
                    t!("Some games won't start, or can't go online, without the official client.").to_string(),
                ] {
                    ui.add(egui::Label::new(w::text(text, 14.0, theme.text_dim)).wrap());
                    ui.add_space(6.0);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let button = w::button(ui, theme, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                    w::autofocus(&button, true);
                    cancel = button.clicked();
                    play = w::button(ui, theme, Some(icons::PLAY), t!("Continue"), w::Kind::Danger, w::Size::Md).clicked();
                });
            })
        };
        if !play && !cancel && !modal.should_close() {
            return;
        }
        let notice = self.anti_cheat_notices.pop_front().unwrap();
        if let Some(popup) = self.launch_popup.as_mut().filter(|popup| popup.app_id == app_id) {
            if play {
                popup.since = ctx.input(|i| i.time);
            } else {
                self.launch_popup = None;
            }
        }
        if play {
            self.prefs.anti_cheat_acknowledged.insert(app_id);
            client::acknowledge_anti_cheat(app_id);
            let AntiCheatNotice { app_id, install_dir, args, skip_cloud } = notice;
            self.client.send(if skip_cloud {
                Command::LaunchWithoutCloud { app_id, install_dir, args }
            } else {
                Command::Launch { app_id, install_dir, args }
            });
        }
    }

    fn show_window(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame, token: Option<String>) {
        self.show_window_with_token(ctx, frame, crate::tray::ActivationToken::classify(token));
    }

    fn show_window_with_token(
        &mut self, ctx: &egui::Context, frame: &mut eframe::Frame, token: crate::tray::ActivationToken,
    ) -> crate::tray::ActivationDispatch {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.hidden || ctx.input(|i| i.viewport().minimized == Some(true)) {
            self.bigpicture.discard_hidden_input();
        }
        let activation = self.tray.activate_window(frame, token);
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        activation
    }

    /// Only the tray restore path adds the informational Wayland fallback.
    /// Other show_window callers retain their existing attention policies.
    fn show_tray_window(
        &mut self, ctx: &egui::Context, frame: &mut eframe::Frame,
        token: crate::tray::ActivationToken, requested_at: std::time::Instant,
    ) {
        if self.tray_restore.explicit(
            self.tray.wayland(), frame.is_window_attached(), ctx.cumulative_frame_nr(),
            requested_at, std::time::Instant::now(),
        ) {
            self.show_tray_window_attempt(ctx, frame, token);
        }
    }

    fn show_tray_window_attempt(
        &mut self, ctx: &egui::Context, frame: &mut eframe::Frame, token: crate::tray::ActivationToken,
    ) {
        let attached = frame.is_window_attached();
        let focused = ctx.input(|i| i.raw.focused || i.viewport().focused == Some(true));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let quiet = self.quiet_game_root(ctx);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let quiet = false;
        let activation = self.show_window_with_token(ctx, frame, token);
        if self.tray_restore.claim_attention(
            self.tray.wayland() && ctx.viewport_id() == egui::ViewportId::ROOT,
            attached, focused, quiet, activation,
        ) {
            // Focus is a no-op in Wayland. This is only an attention request;
            // a compositor's decision remains its own.
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
    }

    /// Hide the main window while a tray host can bring it back.
    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        self.tray_restore.hide(std::time::Instant::now());
        #[cfg(target_os = "linux")]
        self.reset_voice_ptt();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.state.held.leave();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        self.bigpicture.discard_hidden_input();
        ctx.forget_all_images();
        self.pending_memory_trim = 1;
        if self.tray.available() {
            self.close_community_broadcast();
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.hidden = true;
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }


    fn handle_links(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame, actions: &mut Vec<Action>) {
        // Defense in depth: an isolated app must not dispatch a stale argv or
        // listener request after sign-in, even if one entered a local queue.
        if client::store::qa_transfers_active() {
            self.pending_links.clear();
            return;
        }
        while let Ok(request) = self.links.try_recv() {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if request.arg == client::odin_uri::NOTICE {
                let now = ctx.input(|i| i.time);
                let title = i18n::tr("Steam link requested");
                if !self.toasts.iter().any(|item| item.until > now && item.title == title) {
                    self.toast(now, title, i18n::tr("A game requested a Steam link. Aurora did not open it."));
                }
                continue;
            }
            let in_game = self.state.phase == Phase::LoggedIn
                && crate::links::is_aurora_link(&request.arg)
                && (self.overlay.is_visible() || self.overlay.game_has_focus(&self.local));
            if in_game {
                self.overlay.open_for_game_request(ctx);
            } else {
                self.show_window(ctx, frame, request.activation_token);
            }
            // A startup link can also arrive via forwarding before login.
            // Keep activation independent and allow the same link again after dispatch.
            if request.arg != "show" && self.pending_links.last() != Some(&request.arg) {
                self.pending_links.push(request.arg);
            }
        }
        // Allow Big Picture / Steam Deck launch requests even while on the login screen.
        let mut remaining = Vec::new();
        for raw in std::mem::take(&mut self.pending_links) {
            if let Some((deck_preview, windowed)) = crate::links::big_picture_mode(&raw) {
                self.bigpicture.enter_requested(ctx, deck_preview, windowed);
            } else {
                remaining.push(raw);
            }
        }
        self.pending_links = remaining;
        if self.state.phase != Phase::LoggedIn {
            return;
        }
        let mut routed = Vec::new();
        for raw in std::mem::take(&mut self.pending_links) {
            self.route_link(ctx, &raw, &mut routed);
        }
        if routed.is_empty() {
            return;
        }
        if self.overlay.is_visible() || self.overlay.game_has_focus(&self.local) {
            self.route_overlay_actions(routed, actions);
        } else {
            actions.extend(routed);
        }
    }

    fn handle_game_overlay(&mut self, ctx: &egui::Context, app_id: model::AppId, dialog: &str, target: &str, actions: &mut Vec<Action>) {
        use crate::builtin::hub::{HubTab, View};
        let accepts = self.overlay.accepts_game_request(app_id);
        if dialog == "url" {
            // Game-originated URI requests are another external ingress path.
            // In either explicit QA scope, never route them into launch/install
            // commands or hand them to the host's registered URL handler.
            if client::store::qa_transfers_active() { return; }
            if accepts && crate::links::is_aurora_link(target) {
                self.overlay.open_for_game_request(ctx);
                let mut routed = Vec::new();
                self.route_link(ctx, target, &mut routed);
                self.route_overlay_actions(routed, actions);
            } else {
                crate::links::open_http(target);
            }
            return;
        }
        if !accepts {
            return;
        }
        let (page, arg) = match dialog {
            "friends" | "invite" | "invite_connect" => ("community".into(), None),
            "players" => ("community".into(), Some("players".into())),
            "settings" => ("settings".into(), None),
            "community" | "officialgamegroup" => View::Hub { app: app_id, tab: HubTab::All }.to_page(),
            "stats" | "achievements" => View::Achievements { app: app_id, friend: None }.to_page(),
            "user:chat" => {
                let Ok(id) = target.parse::<u64>() else { return };
                ("community".into(), Some(id.to_string()))
            }
            name if name.starts_with("user:") => {
                let Ok(id) = target.parse::<u64>() else { return };
                ("profile".into(), Some(id.to_string()))
            }
            _ => return,
        };
        if dialog == "players" {
            self.overlay.desktop_navigation_changed();
        }
        self.overlay.open_for_game_request(ctx);
        self.overlay.show_page(page, arg);
    }

    pub(crate) fn route_link(&mut self, ctx: &egui::Context, raw: &str, actions: &mut Vec<Action>) -> bool {
        use crate::links::Link;
        let nav = |page: &str, arg: Option<String>| Action::Navigate { page: page.into(), arg };
        if let Some((deck_preview, windowed)) = crate::links::big_picture_mode(raw) {
            self.bigpicture.enter_requested(ctx, deck_preview, windowed);
            return true;
        }
        if let Some((page, arg)) = crate::links::in_app(raw) {
            actions.push(Action::Navigate { page, arg });
            return true;
        }
        match crate::links::parse(raw) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            Some(Link::Run(id)) => self.route_odin_run(ctx, id, actions),
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            Some(Link::Run(id)) => match self.local.games.iter().find(|g| g.app_id == id) {
                Some(g) => {
                    let now = ctx.input(|i| i.time);
                    self.launch_popup = Some(crate::launch_popup::LaunchPopup::new(id, g.name.clone(), now));
                    self.client.send(Command::Launch { app_id: id, install_dir: g.install_dir.clone(), args: client::LaunchArgs::default() });
                }
                None => actions.push(nav("library", Some(format!("install:{id}")))),
            },
            Some(Link::Install(id)) => actions.push(nav("library", Some(format!("install:{id}")))),
            Some(Link::Uninstall(id)) => actions.push(nav("library", Some(format!("uninstall:{id}")))),
            Some(Link::Validate(id)) => actions.push(nav("library", Some(format!("verify:{id}")))),
            Some(Link::Store(id)) => actions.push(nav("store", Some(format!("app:{id}")))),
            Some(Link::Connect { addr, password }) => {
                let target = match password {
                    Some(pw) => format!("connect:{addr}|{pw}"),
                    None => format!("connect:{addr}"),
                };
                actions.push(nav("servers", Some(target)));
            }
            Some(Link::Page(p)) => actions.push(nav(p, None)),
            Some(Link::Show) => {}
            None => return false,
        }
        true
    }

    pub(crate) fn route_overlay_actions(&mut self, routed: Vec<Action>, other: &mut Vec<Action>) {
        for action in routed {
            match action {
                Action::Navigate { page, arg } => self.overlay.show_page(page, arg),
                Action::OpenChat(id) => crate::overlay::open_chat(self, id, other),
                Action::OpenGroupChat { group_id, chat_id } => crate::overlay::open_group_channel(self, group_id, chat_id),
                action => other.push(action),
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn observe_tray_root(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.tray.wayland() && ctx.viewport_id() == egui::ViewportId::ROOT {
            self.tray_restore.observe_root(frame.winit_window(), std::time::Instant::now());
        }
    }

    fn handle_tray(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame, actions: &mut Vec<Action>) {
        use crate::tray::TrayCmd;
        #[cfg(target_os = "linux")]
        self.observe_tray_root(ctx, frame); // also covers the hidden logic-only remap
        for event in self.tray.poll(ctx) {
            match event.command {
                TrayCmd::Show => self.show_tray_window(ctx, frame, event.activation_token, event.requested_at),
                TrayCmd::Menu(..) => {}
                TrayCmd::Page(page) => {
                    self.show_tray_window(ctx, frame, event.activation_token, event.requested_at);
                    actions.push(Action::Navigate { page: page.into(), arg: None });
                }
                TrayCmd::Friends => self.friends_window.open = true,
                TrayCmd::Status(s) => self.client.send(Command::SetPersonaState(s)),
                TrayCmd::Exit => {
                    if self.downloading() {
                        self.show_tray_window(ctx, frame, event.activation_token, event.requested_at);
                    }
                    self.request_exit(ctx);
                }
            }
        }
    }
}

impl SteamApp {
    /// A download is running, paused or queued.
    pub(crate) fn shared_flags(&self) -> crate::builtin::settings::SharedFlags {
        self.flags.clone()
    }

    pub fn has_touchscreen(&self) -> bool {
        self.bigpicture.system.has_touchscreen()
    }

    pub fn downloading(&self) -> bool {
        has_active_downloads(&self.state)
    }

    fn open_exit_confirm(&mut self, dialog: ExitConfirmState) {
        self.confirm_exit = true;
        self.exit_confirm_state = dialog;
    }

    fn close_exit_confirm(&mut self) {
        if self.confirm_exit && self.tray.wayland() {
            self.tray_restore.retire_gestures(std::time::Instant::now());
        }
        self.confirm_exit = false;
        self.exit_confirm_state = ExitConfirmState::default();
    }

    pub(crate) fn install_client_lifecycle(&mut self, lifecycle: client_lifecycle::Controller) {
        self.client_lifecycle = std::cell::RefCell::new(lifecycle);
    }

    fn client_lifecycle_scope(&self) -> Option<client_lifecycle::Scope> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // No browsing identity, no synthetic demo, and no game/launch or
            // download teardown through the lifecycle operation. Existing
            // generic request_exit retains its own download confirmation.
            if self.demo || self.hidden || self.exiting || self.confirm_exit
                || self.login.cancelling || self.login.signing_in.is_some()
                || self.state.phase != Phase::LoggedIn || !self.state.online()
                || self.state.steam_id == 0 || self.state.playing.is_some()
                || self.state.launching.is_some() || self.bigpicture.is_game_running()
                || self.launch_popup.is_some() || self.download_queue_restore_pending
                || self.downloading() || !self.tray.wayland()
                || self.client_lifecycle_session == u64::MAX
            { return None; }
            Some(client_lifecycle::Scope {
                account: self.state.steam_id,
                session: self.client_lifecycle_session,
                playing_revision: self.state.playing_revision,
            })
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { None }
    }

    /// True only for an authenticated supervised client and current idle
    /// authorized scope. The confirmed power menu action calls request once.
    pub(crate) fn client_lifecycle_ready(&self, _restart: bool) -> bool {
        self.client_lifecycle.borrow().ready(self.client_lifecycle_scope())
    }

    /// A confirmation may outlive a reconnect or a game round-trip. Its UI
    /// captures this stamp when opened and compares it immediately before
    /// calling request_client_lifecycle; it is never a queued request itself.
    pub(crate) fn client_lifecycle_confirmation_stamp(&self) -> Option<(u64, u64, u64)> {
        let scope = self.client_lifecycle_scope()?;
        self.client_lifecycle.borrow().ready(Some(scope))
            .then_some((scope.account, scope.session, scope.playing_revision))
    }

    /// Returns the queue's request ID, *not* an exit/restart success receipt.
    /// Dispatch and ACK happen only from root logic after revalidating scope.
    pub(crate) fn request_client_lifecycle(&self, restart: bool) -> Result<u64, String> {
        let scope = self.client_lifecycle_scope();
        let id = self.client_lifecycle.borrow_mut().queue(restart, scope)?;
        self.client_lifecycle_ctx.request_repaint_of(egui::ViewportId::ROOT);
        Ok(id)
    }

    fn poll_client_lifecycle(&mut self, ctx: &egui::Context, attached: bool) {
        if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
        let scope = if attached { self.client_lifecycle_scope() } else { None };
        let (outcome, poll_needed) = {
            let mut lifecycle = self.client_lifecycle.borrow_mut();
            let result = lifecycle.tick(scope, std::time::Instant::now());
            (result, lifecycle.poll_needed())
        };
        if poll_needed {
            ctx.request_repaint_after_for(client_lifecycle::POLL_INTERVAL, egui::ViewportId::ROOT);
        }
        use client_lifecycle::Outcome;
        let notice = match outcome {
            Outcome::None => None,
            Outcome::GracefulExit => {
                // Same authoritative scope was checked just before consuming
                // the exact, fresh supervisor ACK. This is the existing
                // graceful eframe exit route, never a host action.
                self.request_exit(ctx);
                None
            }
            Outcome::Restarted => Some("Client restarted"),
            Outcome::Failed => Some("Client lifecycle unavailable"),
            Outcome::ScopeLost => Some("Client lifecycle not executed: session changed"),
            Outcome::Timeout => Some("Client lifecycle acknowledgement timed out"),
        };
        if let Some(notice) = notice {
            self.toast(ctx.input(|i| i.time), i18n::t!("Steam"), i18n::tr(notice));
        }
    }

    /// Exit the app, asking first if a download is in progress (like Steam).
    pub fn request_exit(&mut self, ctx: &egui::Context) {
        if self.client_lifecycle.borrow().busy_request() { return; }
        if self.bigpicture.chat_exit_blocked() {
            self.toast(ctx.input(|i| i.time), i18n::t!("Chat"),
                i18n::t!("Resolve unsaved drafts or unconfirmed sends before leaving.").to_owned());
            return;
        }
        #[cfg(target_os = "linux")]
        self.reset_voice_ptt();
        if let Some(dialog) = begin_exit_request(&self.state, ctx, &mut self.exiting) {
            self.open_exit_confirm(dialog);
        }
    }

    fn exit_dialog(&mut self, ctx: &egui::Context) {
        if !self.confirm_exit {
            return;
        }
        let frame = ctx.cumulative_frame_nr();
        let review_changed = self.exit_confirm_state.sync_review(ExitDownloadReview::capture(&self.state), frame);
        if review_changed {
            ctx.request_repaint();
        }
        let input = self.exit_confirm_state.read_frame(
            ctx,
            self.bigpicture.active.then_some(&mut self.bigpicture.queued),
        );

        let t = self.prefs.theme.clone();
        let primary_app = self
            .state
            .downloads
            .values()
            .find(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
            .map(|d| d.app_id)
            .or_else(|| self.state.download_queue.first().copied());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let primary_app = primary_app.or_else(|| self.state.held.worker().map(|(app, _)| app));
        let name = primary_app
            .and_then(|id| self.state.app_name(id).map(String::from))
            .unwrap_or_default();
        // No tray icon: the window minimizes instead.
        let keep = if self.tray.available() {
            i18n::t!("Keep downloading in the tray")
        } else {
            i18n::t!("Minimize and keep downloading")
        };
        let stay_label = i18n::t!("Stay in Aurora");
        let exit_label = i18n::t!("Exit anyway");
        let lang = i18n::language();
        let continuity = exit_download_continuity(&self.state);
        let (body, resume_note) = exit_download_copy(continuity, &name, lang);
        let re_review = self.exit_confirm_state.re_review_notice.then(|| exit_re_review_notice(lang));
        let steam_modal = self.bigpicture.active
            && (self.bigpicture.is_steam_skin() || crate::bigpicture::is_steam_skin_ctx(ctx));
        let (mut exit, mut tray, mut cancel) = (false, false, false);
        if steam_modal {
            let screen = ctx.content_rect();
            let raw_s = self.bigpicture.compute_scale(ctx, screen, self.prefs.bigpicture_scale);
            let s = if raw_s.is_finite() && raw_s > 0.0 { raw_s.clamp(0.75, 2.0) } else { 1.0 };
            let pal = crate::bigpicture::steam_skin_modals::SteamModalPalette::steam_deck();
            let card_w = (screen.width() - 64.0 * s).clamp(320.0, 520.0 * s);
            let btn_h = (48.0 * s).max(44.0);
            let focus = self.exit_confirm_state.focus;
            egui::Modal::new(egui::Id::unique("confirm-exit-steam"))
                .backdrop_color(pal.backdrop)
                .frame(
                    egui::Frame::new()
                        .fill(pal.card_surface)
                        .stroke(egui::Stroke::new(1.0, pal.card_border))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::same((24.0 * s).round().clamp(16.0, 36.0) as i8)),
                )
                .show(ctx, |ui| {
                    ui.set_width(card_w);
                    ui.label(ui::widgets::text_bold(
                        i18n::t!("A download is in progress"),
                        (21.0 * s).max(18.0),
                        pal.header_text,
                    ));
                    ui.add_space(10.0 * s);
                    ui.add(
                        egui::Label::new(ui::widgets::text(body, (15.5 * s).max(14.0), pal.body_text))
                            .wrap(),
                    );
                    ui.add_space(6.0 * s);
                    let note_color = if continuity == client::download::ExitDownloadContinuity::PersistedOrdinary {
                        pal.accent_blue
                    } else {
                        pal.destructive_accent
                    };
                    ui.add(
                        egui::Label::new(ui::widgets::text(resume_note, (14.0 * s).max(13.0), note_color))
                            .wrap(),
                    );
                    if let Some(changed_notice) = re_review {
                        ui.add_space(6.0 * s);
                        ui.add(
                            egui::Label::new(ui::widgets::text(
                                changed_notice,
                                (13.5 * s).max(12.5),
                                pal.destructive_accent,
                            ))
                            .wrap(),
                        );
                    }
                    ui.add_space(20.0 * s);
                    for (choice, label, destructive) in [
                        (ExitDialogFocus::Stay, stay_label, false),
                        (ExitDialogFocus::HideToTray, keep, false),
                        (ExitDialogFocus::ExitAnyway, exit_label, true),
                    ] {
                        let is_focused = focus == choice;
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(card_w, btn_h), egui::Sense::click());
                        if resp.hovered() && self.exit_confirm_state.focus != choice {
                            self.exit_confirm_state.focus = choice;
                        }
                        let p = ui.painter();
                        let rad = egui::CornerRadius::same(6);
                        let (fill, fg) = if is_focused {
                            (pal.button_focused_fill, pal.button_focused_text)
                        } else if destructive {
                            (pal.warning_surface, pal.destructive_accent)
                        } else {
                            (pal.button_fill, pal.button_text)
                        };
                        p.rect_filled(rect, rad, fill);
                        if is_focused {
                            let ring_col = if destructive { pal.destructive_accent } else { pal.accent_blue };
                            p.rect_stroke(
                                rect.expand(2.0),
                                egui::CornerRadius::same(8),
                                egui::Stroke::new(2.0, ring_col),
                                egui::StrokeKind::Outside,
                            );
                        } else {
                            p.rect_stroke(
                                rect,
                                rad,
                                egui::Stroke::new(1.0, pal.card_border),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let font = ui::widgets::font_bold((16.0 * s).max(14.0));
                        p.text(rect.center(), egui::Align2::CENTER_CENTER, label, font, fg);
                        if resp.clicked() {
                            match choice {
                                ExitDialogFocus::Stay => cancel = true,
                                ExitDialogFocus::HideToTray => tray = true,
                                ExitDialogFocus::ExitAnyway => exit = true,
                            }
                        }
                        ui.add_space(10.0 * s);
                    }
                    let _ = std::mem::take(&mut self.exit_confirm_state.needs_focus);
                });
        } else {
            ui::widgets::modal(ctx, egui::Id::unique("confirm-exit")).show(ctx, |ui| {
                ui.set_width(500.0);
                ui.label(ui::widgets::text_bold(i18n::t!("A download is in progress"), 19.0, t.text));
                ui.add_space(10.0);
                ui.add(egui::Label::new(ui::widgets::text(body, 14.0, t.text_dim)).wrap());
                ui.add_space(6.0);
                let note_color = if continuity == client::download::ExitDownloadContinuity::PersistedOrdinary {
                    t.accent
                } else {
                    t.danger
                };
                ui.add(egui::Label::new(ui::widgets::text(resume_note, 13.0, note_color)).wrap());
                if let Some(changed_notice) = re_review {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(ui::widgets::text(changed_notice, 12.5, t.danger)).wrap());
                }
                ui.add_space(22.0);
                let focus = self.exit_confirm_state.focus;
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let exit_resp = ui::widgets::button(ui, &t, Some(ui::icons::POWER), exit_label, ui::widgets::Kind::Danger, ui::widgets::Size::Md);
                    if self.bigpicture.active && focus == ExitDialogFocus::ExitAnyway {
                        ui.painter().rect_stroke(exit_resp.rect.expand(2.0), t.corner_small(), egui::Stroke::new(2.0, t.danger), egui::StrokeKind::Outside);
                    }
                    exit = exit_resp.clicked();
                    let tray_resp = ui::widgets::button(ui, &t, None, keep, ui::widgets::Kind::Secondary, ui::widgets::Size::Md);
                    if self.bigpicture.active && focus == ExitDialogFocus::HideToTray {
                        ui.painter().rect_stroke(tray_resp.rect.expand(2.0), t.corner_small(), egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Outside);
                    }
                    tray = tray_resp.clicked();
                    let cancel_resp = ui::widgets::button(ui, &t, None, stay_label, ui::widgets::Kind::Ghost, ui::widgets::Size::Md);
                    if self.bigpicture.active && focus == ExitDialogFocus::Stay {
                        ui.painter().rect_stroke(cancel_resp.rect.expand(2.0), t.corner_small(), egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Outside);
                    }
                    if std::mem::take(&mut self.exit_confirm_state.needs_focus) {
                        cancel_resp.request_focus();
                    }
                    cancel = cancel_resp.clicked();
                });
            });
        }
        match input.action(self.exit_confirm_state.focus, cancel, tray, exit && !review_changed) {
            ExitDialogAction::Cancel => {
                self.close_exit_confirm();
                ctx.request_repaint();
            }
            ExitDialogAction::HideToTray => {
                self.close_exit_confirm();
                self.hide_to_tray(&ctx);
            }
            ExitDialogAction::Exit => {
                let current = ExitDownloadReview::capture(&self.state);
                if review_changed || current != self.exit_confirm_state.reviewed {
                    self.exit_confirm_state.sync_review(current, frame);
                    ctx.request_repaint();
                } else if self.bigpicture.chat_exit_blocked() {
                    self.toast(ctx.input(|i| i.time), i18n::t!("Chat"),
                        i18n::t!("Resolve unsaved drafts or unconfirmed sends before leaving.").to_owned());
                } else {
                    self.close_exit_confirm();
                    self.exiting = true;
                    self.clear_network_share();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            ExitDialogAction::KeepOpen => {}
        }
    }
}

/// Typed continuity projection shared by desktop exit confirmation and Big
/// Picture quit confirmation. Only proven durable ordinary persistence may
/// promise resume on next launch.
pub(crate) fn exit_download_continuity(state: &client::State) -> client::download::ExitDownloadContinuity {
    use client::download::{ExitContinuityInput, project_exit_continuity};
    use model::DownloadPhase::{Done, Failed, Queued, Verifying};

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let worker = state.held.worker();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let worker: Option<(model::AppId, u64)> = None;

    let mut has_active_row = false;
    let mut has_verifying = false;
    let mut has_unmatched_active_row = false;
    for d in state.downloads.values() {
        if matches!(d.phase, Done | Failed) {
            continue;
        }
        has_active_row = true;
        if d.phase == Verifying {
            has_verifying = true;
        } else if d.phase == Queued {
            if !state.download_queue.contains(&d.app_id) {
                has_unmatched_active_row = true;
            }
        } else if !worker.is_some_and(|(id, job)| id == d.app_id && job != 0) {
            has_unmatched_active_row = true;
        }
    }
    let has_queued = !state.download_queue.is_empty();
    let has_active_or_queued = has_active_row || has_queued || worker.is_some();

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let (worker_frozen, worker_persisted, queue_persisted, persistence_unsaved, persistence_unreadable) = (
        state.held.worker_frozen(),
        state.held.worker_persisted(),
        state.held.queued_target().is_some(),
        state.held.unsaved,
        state.held.unreadable,
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let (worker_frozen, worker_persisted, queue_persisted, persistence_unsaved, persistence_unreadable) =
        (None, false, false, false, false);

    project_exit_continuity(ExitContinuityInput {
        authenticated: state.phase == Phase::LoggedIn && state.steam_id != 0 && state.launch_epoch != 0,
        has_active_or_queued,
        has_verifying,
        worker,
        worker_frozen,
        worker_persisted,
        has_unmatched_active_row,
        has_queued,
        queue_persisted,
        persistence_unsaved,
        persistence_unreadable,
    })
}

/// Truthful, localized exit body and continuity note for each typed
/// [`client::download::ExitDownloadContinuity`] state.
pub(crate) fn exit_download_copy(
    continuity: client::download::ExitDownloadContinuity,
    game: &str,
    lang: i18n::Lang,
) -> (String, String) {
    use client::download::ExitDownloadContinuity as C;
    match continuity {
        C::PersistedOrdinary => {
            let note = i18n::tr_for_language(lang, "Active downloads will resume on next launch").to_owned();
            let body = if game.is_empty() {
                note.clone()
            } else {
                i18n::trf_for_language(
                    lang,
                    "{game} is still downloading. If you exit, it continues the next time you open Aurora.",
                    &[("game", game.to_owned())],
                )
            };
            (body, note)
        }
        C::FrozenReviewPending => {
            let (with_game, no_game, note) = match lang {
                i18n::Lang::SimplifiedChinese => (
                    "{game} 正在准备仅限本次会话的 DLC 或语言更改（尚未接受）。若现在退出，任务将中止且下次打开 Aurora 时不会恢复。",
                    "有仅限本次会话的 DLC 或语言更改正在准备（尚未接受）。若现在退出，任务将中止且下次打开 Aurora 时不会恢复。",
                    "准备阶段到期或退出后不会自动恢复，需重新审查并发起；保持 Aurora 在后台运行可继续本次会话任务。",
                ),
                i18n::Lang::French => (
                    "{game} prépare une modification de DLC ou de langue propre à cette session (non encore acceptée). Si vous quittez, elle s’arrêtera et ne reprendra pas au prochain lancement.",
                    "Une modification de DLC ou de langue propre à cette session est en préparation (non encore acceptée). Si vous quittez, elle s’arrêtera et ne reprendra pas au prochain lancement.",
                    "Cette tâche expire si elle n’est pas terminée dans cette session et ne reprendra pas après la fermeture.",
                ),
                i18n::Lang::Spanish => (
                    "{game} está preparando un cambio de DLC o idioma solo para esta sesión (aún no aceptado). Si sales, se detendrá y no se reanudará al abrir Aurora de nuevo.",
                    "Un cambio de DLC o idioma solo para esta sesión está en preparación (aún no aceptado). Si sales, se detendrá y no se reanudará al abrir Aurora de nuevo.",
                    "Esta tarea caduca si no se completa en esta sesión y no se reanudará tras salir.",
                ),
                i18n::Lang::Russian => (
                    "{game} готовит изменение DLC или языка только для текущего сеанса (ещё не принято). При выходе задача остановится и не возобновится при следующем запуске Aurora.",
                    "Изменение DLC или языка только для текущего сеанса ещё готовится (не принято). При выходе задача остановится и не возобновится при следующем запуске.",
                    "Эта задача истекает в текущем сеансе и не возобновится после выхода.",
                ),
                i18n::Lang::English => (
                    "{game} is preparing a session-only DLC or language change that has not been accepted yet. If you exit, it will stop and will not resume on next launch.",
                    "A session-only DLC or language change is preparing and has not been accepted yet. If you exit, it will stop and will not resume on next launch.",
                    "This task expires if not completed in this session and will not resume after exiting; keep Aurora running to continue it.",
                ),
            };
            let body = if game.is_empty() {
                no_game.to_owned()
            } else {
                with_game.replace("{game}", game)
            };
            (body, note.to_owned())
        }
        C::FrozenAccepted => {
            let (with_game, no_game, note) = match lang {
                i18n::Lang::SimplifiedChinese => (
                    "{game} 正在执行已接受的本次会话 DLC 或语言更改。该任务不会保存到持久队列；若现在退出，任务将中止且下次打开 Aurora 时不会恢复。",
                    "已接受的本次会话 DLC 或语言更改正在执行。该任务不会保存到持久队列；若现在退出，任务将中止且下次打开 Aurora 时不会恢复。",
                    "保持 Aurora 运行（或最小化到后台）可继续完成；退出后下次启动不会自动恢复。",
                ),
                i18n::Lang::French => (
                    "{game} applique une modification de DLC ou de langue acceptée pour cette session. Elle n’est pas enregistrée dans la file persistante ; si vous quittez, elle ne reprendra pas au prochain lancement.",
                    "Une modification de DLC ou de langue acceptée pour cette session est en cours. Elle n’est pas enregistrée ; si vous quittez, elle ne reprendra pas au prochain lancement.",
                    "Laissez Aurora ouvert ou en arrière-plan pour la terminer ; quitter ne la reprendra pas au prochain lancement.",
                ),
                i18n::Lang::Spanish => (
                    "{game} está aplicando un cambio de DLC o idioma aceptado solo para esta sesión. No se guarda en la cola persistente; si sales, no se reanudará al abrir Aurora de nuevo.",
                    "Un cambio de DLC o idioma aceptado solo para esta sesión está en curso. No se guarda en la cola persistente; si sales, no se reanudará al abrir Aurora de nuevo.",
                    "Mantén Aurora abierto o en segundo plano para terminarlo; salir no reanudará esta tarea.",
                ),
                i18n::Lang::Russian => (
                    "{game} применяет принятое изменение DLC или языка только для текущего сеанса. Оно не сохраняется в очередь; при выходе задача не возобновится при следующем запуске Aurora.",
                    "Принятое изменение DLC или языка только для текущего сеанса выполняется и не сохраняется в очередь; при выходе оно не возобновится при следующем запуске.",
                    "Оставьте Aurora запущенной или сверните в фон для завершения; при выходе задача не возобновится.",
                ),
                i18n::Lang::English => (
                    "{game} is applying an accepted session-only DLC or language change. It is not saved to the resume queue; if you exit, it will stop and will not resume on next launch.",
                    "An accepted session-only DLC or language change is running. It is not saved to the resume queue; if you exit, it will stop and will not resume on next launch.",
                    "Keep Aurora running in the foreground or background to finish it; exiting will not resume this task on next launch.",
                ),
            };
            let body = if game.is_empty() {
                no_game.to_owned()
            } else {
                with_game.replace("{game}", game)
            };
            (body, note.to_owned())
        }
        C::Unknown => {
            let (with_game, no_game, note) = match lang {
                i18n::Lang::SimplifiedChinese => (
                    "{game} 仍在进行，且 Aurora 无法确认其是否已成功保存以便下次启动恢复。若现在退出，任务可能会中断并需要重新开始。",
                    "当前下载或校验仍在进行，且 Aurora 无法确认下次启动是否会恢复。若现在退出，任务可能会中断。",
                    "无法确认下次启动时是否会自动恢复；保持 Aurora 在后台运行可继续当前任务。",
                ),
                i18n::Lang::French => (
                    "{game} est toujours en cours et Aurora ne peut pas confirmer qu’il reprendra au prochain lancement. Si vous quittez, il pourrait être interrompu.",
                    "Un téléchargement ou une vérification est en cours et Aurora ne peut pas confirmer sa reprise au prochain lancement. Si vous quittez, il pourrait être interrompu.",
                    "La reprise au prochain lancement n’est pas confirmée.",
                ),
                i18n::Lang::Spanish => (
                    "{game} sigue en curso y Aurora no puede confirmar si se guardó para reanudarse al abrir de nuevo. Si sales, podría interrumpirse.",
                    "Hay una descarga o verificación en curso y Aurora no puede confirmar si se reanudará al abrir de nuevo. Si sales, podría interrumpirse.",
                    "No se confirma la reanudación en el próximo inicio.",
                ),
                i18n::Lang::Russian => (
                    "{game} ещё выполняется, и Aurora не может подтвердить, что задача сохранена для продолжения при следующем запуске. При выходе она может прерваться.",
                    "Загрузка или проверка ещё выполняется, и Aurora не может подтвердить её возобновление при следующем запуске. При выходе она может прерваться.",
                    "Возобновление при следующем запуске не подтверждено.",
                ),
                i18n::Lang::English => (
                    "{game} is still active, and Aurora cannot confirm whether it is saved to resume on next launch. If you exit, it may be interrupted and need to be started again.",
                    "A download or verification is active, and Aurora cannot confirm whether it will resume on next launch. If you exit, it may be interrupted.",
                    "Resume on next launch is not confirmed.",
                ),
            };
            let body = if game.is_empty() {
                no_game.to_owned()
            } else {
                with_game.replace("{game}", game)
            };
            (body, note.to_owned())
        }
    }
}

fn exit_re_review_notice(lang: i18n::Lang) -> &'static str {
    match lang {
        i18n::Lang::SimplifiedChinese => "当前下载任务或续传状态已变化，请重新查看说明后再确认退出。",
        i18n::Lang::French => "La tâche de téléchargement active a changé. Vérifiez les nouvelles informations avant de quitter.",
        i18n::Lang::Spanish => "La descarga activa ha cambiado. Revisa la información actualizada antes de salir.",
        i18n::Lang::Russian => "Активная задача загрузки изменилась. Проверьте обновлённое предупреждение перед выходом.",
        i18n::Lang::English => "The active download changed. Review the updated exit impact before confirming exit.",
    }
}

/// Returns a fresh confirmation for an active download; only the other path may close.
fn begin_exit_request(
    state: &client::State,
    ctx: &egui::Context,
    exiting: &mut bool,
) -> Option<ExitConfirmState> {
    if has_active_downloads(state) {
        Some(ExitConfirmState::opened(state))
    } else {
        *exiting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ExitDownloadReview {
    owner: model::SteamId,
    login_epoch: u64,
    worker: Option<(model::AppId, u64)>,
    rows: Vec<(model::AppId, bool, u8)>,
    queued: Vec<model::AppId>,
    continuity: Option<client::download::ExitDownloadContinuity>,
}

impl ExitDownloadReview {
    fn capture(state: &client::State) -> Self {
        use model::DownloadPhase::{Done, Failed};
        let mut rows: Vec<_> = state
            .downloads
            .values()
            .filter(|d| !matches!(d.phase, Done | Failed))
            .map(|d| (d.app_id, d.paused, d.phase as u8))
            .collect();
        rows.sort_unstable();
        let mut queued = state.download_queue.clone();
        queued.sort_unstable();
        queued.dedup();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let worker = state.held.worker();
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let worker = None;
        let continuity = has_active_downloads(state).then(|| exit_download_continuity(state));
        Self {
            owner: state.steam_id,
            login_epoch: state.launch_epoch,
            worker,
            rows,
            queued,
            continuity,
        }
    }
}

#[derive(Default)]
struct ExitConfirmState {
    needs_focus: bool,
    focus: ExitDialogFocus,
    opened_frame: Option<u64>,
    reviewed: ExitDownloadReview,
    re_review_notice: bool,
}

impl ExitConfirmState {
    fn opened(state: &client::State) -> Self {
        Self {
            needs_focus: true,
            focus: ExitDialogFocus::Stay,
            opened_frame: None,
            reviewed: ExitDownloadReview::capture(state),
            re_review_notice: false,
        }
    }

    fn sync_review(&mut self, live: ExitDownloadReview, frame: u64) -> bool {
        if self.reviewed == live {
            return false;
        }
        self.reviewed = live;
        self.focus = ExitDialogFocus::Stay;
        self.opened_frame = Some(frame);
        self.needs_focus = true;
        self.re_review_notice = true;
        true
    }

    fn read_frame(
        &mut self,
        ctx: &egui::Context,
        queue: Option<&mut Vec<crate::bigpicture::input::Press>>,
    ) -> ExitFrameInput {
        let frame = ctx.cumulative_frame_nr();
        let opened = *self.opened_frame.get_or_insert(frame);
        let armed = frame > opened;
        let mut pad_back = false;
        let mut pad_confirm = false;
        let mut pad_step: isize = 0;
        if let Some(queue) = queue {
            for press in queue.drain(..) {
                match press {
                    crate::bigpicture::input::Press::B => pad_back = true,
                    crate::bigpicture::input::Press::A => {
                        if armed {
                            pad_confirm = true;
                        }
                    }
                    crate::bigpicture::input::Press::Move(dir) => match dir {
                        crate::bigpicture::focus::Dir::Up | crate::bigpicture::focus::Dir::Left => {
                            pad_step = pad_step.saturating_sub(1);
                        }
                        crate::bigpicture::focus::Dir::Down | crate::bigpicture::focus::Dir::Right => {
                            pad_step = pad_step.saturating_add(1);
                        }
                    },
                    _ => {}
                }
            }
        }
        let (key_back, key_confirm, key_step) = ctx.input_mut(|i| {
            let back = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
            let confirm = armed
                && (i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                    || i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
            let mut step: isize = 0;
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
            {
                step -= 1;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)
                || i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
            {
                step += 1;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Tab) {
                step += 1;
            }
            (back, confirm, step)
        });
        let total_step = pad_step.saturating_add(key_step);
        if total_step != 0 {
            self.focus = self.focus.step(total_step);
            ctx.request_repaint();
        }
        ExitFrameInput { back: key_back || pad_back, confirm: key_confirm || pad_confirm }
    }
}

#[cfg_attr(test, derive(Clone))]
struct ExitFrameInput {
    back: bool,
    confirm: bool,
}

impl ExitFrameInput {
    fn action(self, focus: ExitDialogFocus, cancel: bool, tray: bool, exit: bool) -> ExitDialogAction {
        resolve_exit_dialog_with_focus(self.back, cancel, tray, exit, self.confirm.then(|| focus.to_action()))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ExitDialogFocus {
    /// Non-destructive default: stays in Aurora so accidental double-A/Enter
    /// never aborts active downloads.
    #[default]
    Stay,
    HideToTray,
    ExitAnyway,
}

impl ExitDialogFocus {
    const ORDER: [Self; 3] = [Self::Stay, Self::HideToTray, Self::ExitAnyway];

    fn step(self, delta: isize) -> Self {
        let idx = Self::ORDER.iter().position(|c| *c == self).unwrap_or(0) as isize;
        let next = (idx + delta).clamp(0, (Self::ORDER.len() - 1) as isize) as usize;
        Self::ORDER[next]
    }

    fn to_action(self) -> ExitDialogAction {
        match self {
            Self::Stay => ExitDialogAction::Cancel,
            Self::HideToTray => ExitDialogAction::HideToTray,
            Self::ExitAnyway => ExitDialogAction::Exit,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExitDialogAction {
    KeepOpen,
    Cancel,
    HideToTray,
    Exit,
}

fn has_active_downloads(state: &client::State) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if state.held.worker().is_some() {
        return true;
    }
    !state.download_queue.is_empty()
        || state
            .downloads
            .values()
            .any(|d| !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
}

fn should_arm_pending_policy_sleep(
    snap: &crate::bigpicture::system::power::PowerStatus,
) -> bool {
    snap.supported
        && snap.capabilities.is_none()
        && snap.in_flight.is_none()
        && snap.indeterminate.is_none()
}

#[derive(Clone, Copy)]
enum PolicySleepCause {
    Idle,
    CriticalBattery,
}

#[derive(Default)]
struct PendingPolicySleep {
    idle: bool,
    critical: bool,
}

struct PolicySleepFrame {
    now: std::time::Instant,
    policy: crate::bigpicture::system::display_ergonomics::PowerSleepPolicy,
    source: Option<bool>,
    inhibited: bool,
    critical: bool,
}

impl PendingPolicySleep {
    fn any(&self) -> bool {
        self.idle || self.critical
    }

    fn arm(&mut self, cause: PolicySleepCause) {
        match cause {
            PolicySleepCause::Idle => self.idle = true,
            PolicySleepCause::CriticalBattery => self.critical = true,
        }
    }

    fn advance(
        &mut self,
        snap: &crate::bigpicture::system::power::PowerStatus,
        idle: &mut crate::bigpicture::system::display_ergonomics::IdlePowerState,
        frame: PolicySleepFrame,
    ) -> PendingPolicySleepStep {
        // Revoke when evidence changes, including while the probe is still loading.
        self.idle = self.idle
            && idle.retain_pending_sleep(frame.now, frame.policy, frame.source, frame.inhibited);
        self.critical &= frame.critical;
        let step = if self.any() {
            step_pending_policy_sleep(snap)
        } else {
            PendingPolicySleepStep::Clear
        };
        if step != PendingPolicySleepStep::Wait {
            *self = Self::default();
        }
        step
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingPolicySleepStep {
    ExecuteSleep,
    Wait,
    Clear,
}

fn step_pending_policy_sleep(
    snap: &crate::bigpicture::system::power::PowerStatus,
) -> PendingPolicySleepStep {
    if !snap.supported || snap.indeterminate.is_some() {
        PendingPolicySleepStep::Clear
    } else if snap.loading || snap.in_flight.is_some() {
        PendingPolicySleepStep::Wait
    } else if snap.capabilities.is_some() {
        PendingPolicySleepStep::ExecuteSleep
    } else {
        PendingPolicySleepStep::Clear
    }
}

fn compute_manual_sleep_releasing(
    power_snap: &crate::bigpicture::system::power::PowerStatus,
    pending_policy_sleep: bool,
    preparing_for_sleep: bool,
) -> bool {
    power_snap.in_flight == Some(crate::bigpicture::system::power::PowerAction::Sleep)
        || pending_policy_sleep
        || preparing_for_sleep
}

#[cfg_attr(not(test), allow(dead_code))]
fn resolve_exit_dialog(escape: bool, cancel: bool, tray: bool, exit: bool) -> ExitDialogAction {
    resolve_exit_dialog_with_focus(escape, cancel, tray, exit, None)
}

fn resolve_exit_dialog_with_focus(
    escape: bool,
    cancel: bool,
    tray: bool,
    exit: bool,
    focused_confirm: Option<ExitDialogAction>,
) -> ExitDialogAction {
    // Cancel / Escape always wins over destructive exit if pressed in the same frame.
    if escape || cancel {
        ExitDialogAction::Cancel
    } else if tray {
        ExitDialogAction::HideToTray
    } else if exit {
        ExitDialogAction::Exit
    } else if let Some(action) = focused_confirm {
        action
    } else {
        ExitDialogAction::KeepOpen
    }
}

fn finish_memory_trim(ctx: &egui::Context, pending: &mut u8) -> bool {
    if crate::chrome::take_memory_trim_request(ctx) {
        *pending = 1;
    }
    if *pending == 0 {
        return false;
    }
    *pending -= 1;
    *pending == 0
}

/// Smooth scrolling off: egui glides any wheel step of 8 points or more over
/// a few frames, and applies smaller ones at once. So each mouse-wheel step
/// becomes small point steps, all on the same frame: the page moves the
/// whole step immediately. Zoom (Ctrl/Cmd + wheel) and trackpads are left alone.
fn instant_wheel(raw_input: &mut egui::RawInput, line_points: f32) {
    use egui::{Event, MouseWheelUnit, TouchPhase};
    const STEP: f32 = 7.5;
    let events = std::mem::take(&mut raw_input.events);
    for event in events {
        match event {
            Event::MouseWheel { unit: unit @ (MouseWheelUnit::Line | MouseWheelUnit::Point), delta, phase: TouchPhase::Move, source, modifiers } if !modifiers.command && source != egui::MouseWheelSource::Trackpad => {
                let points = if unit == MouseWheelUnit::Line { delta * line_points } else { delta };
                let n = (points.length() / STEP).ceil().max(1.0) as usize;
                for _ in 0..n.min(400) {
                    raw_input.events.push(Event::MouseWheel { unit: MouseWheelUnit::Point, delta: points / n as f32, phase: TouchPhase::Move, source, modifiers });
                }
            }
            other => raw_input.events.push(other),
        }
    }
}

// These helpers change only the transient login form after the real actor
// accepts an enqueue. A failed channel must not synthesize a waiting splash,
// consume another user's newer error, or turn a cached offline choice online.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn wake_login_idle(login: &crate::login::LoginForm, account: &str) -> bool {
    !account.is_empty() && !login.cancelling && !login.submitted
        && !login.manual_connection_retry
        && login.offline_once == crate::login::OfflineOnce::Normal
        && login.signing_in.is_none()
        && login.connection_error.as_ref().is_none_or(|err| err.account.eq_ignore_ascii_case(account))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn queue_wake_saved_login(
    login: &mut crate::login::LoginForm, account: &str, offline: bool,
    enqueue: impl FnOnce(Command) -> bool,
) -> bool {
    if !wake_login_idle(login, account) { return false; }
    let command = if offline { Command::StartOffline { account: account.to_owned() } }
        else { Command::LoginSaved { account: account.to_owned() } };
    if !enqueue(command) { return false; }
    login.connection_error = None;
    login.loading_offline = offline;
    login.signing_in = Some(account.to_owned());
    true
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn settle_wake_connection_error(
    login: &mut crate::login::LoginForm, err: crate::offline_ui::ConnectionError,
    auto_offline: bool, enqueue: impl FnOnce(Command) -> bool,
) -> bool {
    // A user-owned retry, cancellation, one-time offline flow, or new
    // connection error is not owned by the exhausted wake-grace attempt.
    if !wake_login_idle(login, &err.account)
        || login.connection_error.as_ref().is_some_and(|current|
            current.message != err.message || current.offline_ready != err.offline_ready)
    { return false; }
    if err.offline_ready && auto_offline
        && queue_wake_saved_login(login, &err.account, true, enqueue)
    {
        return true;
    }
    // The grace consumed this exact error. If no real command was accepted,
    // restore its original account, message and offline availability so the
    // existing Retry/Offline/Back dialog remains actionable, not waiting.
    login.signing_in = None;
    login.loading_offline = false;
    login.connection_error = Some(err);
    false
}

#[cfg(test)]
mod wake_login_recovery_tests {
    use super::{queue_wake_saved_login, settle_wake_connection_error};
    use crate::{login::{LoginForm, OfflineOnce}, offline_ui::ConnectionError};
    use client::Command;

    fn fixture() -> ConnectionError {
        ConnectionError { account: "synthetic".into(), message: "synthetic route error".into(), offline_ready: true }
    }

    #[test]
    fn w32_wake_login_waits_only_for_actual_actor_queue_acceptance() {
        let mut login = LoginForm::default();
        login.connection_error = Some(fixture());
        assert!(!queue_wake_saved_login(&mut login, "synthetic", false, |command| {
            assert!(matches!(command, Command::LoginSaved { account } if account == "synthetic"));
            false
        }));
        assert!(login.signing_in.is_none() && !login.loading_offline);
        let original = login.connection_error.as_ref().unwrap();
        assert_eq!((&original.account, &original.message, original.offline_ready),
            (&fixture().account, &fixture().message, true));
        assert!(queue_wake_saved_login(&mut login, "synthetic", false, |command| {
            matches!(command, Command::LoginSaved { account } if account == "synthetic")
        }));
        assert_eq!(login.signing_in.as_deref(), Some("synthetic"));
        assert!(!login.loading_offline && login.connection_error.is_none());
        assert!(!queue_wake_saved_login(&mut login, "synthetic", true, |_| panic!("already accepted")));
    }

    #[test]
    fn w32_wake_offline_exhaustion_rejection_restores_exact_retryable_error() {
        let mut login = LoginForm::default();
        let refused = fixture();
        assert!(!settle_wake_connection_error(&mut login, refused.clone(), true, |cmd| {
            assert!(matches!(cmd, Command::StartOffline { account } if account == "synthetic"));
            false
        }));
        assert!(login.signing_in.is_none() && !login.loading_offline);
        let restored = login.connection_error.as_ref().unwrap();
        assert_eq!(restored.account, refused.account);
        assert_eq!(restored.message, refused.message);
        assert_eq!(restored.offline_ready, refused.offline_ready);
        assert!(settle_wake_connection_error(&mut login, refused, true, |cmd|
            matches!(cmd, Command::StartOffline { account } if account == "synthetic")));
        assert!(login.loading_offline && login.connection_error.is_none());
        assert_eq!(login.signing_in.as_deref(), Some("synthetic"));

        let mut login = LoginForm::default();
        let unavailable = ConnectionError { offline_ready: false, ..fixture() };
        assert!(!settle_wake_connection_error(&mut login, unavailable, true, |_| panic!("no offline cache")));
        assert!(login.connection_error.is_some() && login.signing_in.is_none());
    }

    #[test]
    fn w32_wake_recovery_never_consumes_another_login_or_newer_error() {
        let mut login = LoginForm::default();
        login.signing_in = Some("other".into());
        assert!(!settle_wake_connection_error(&mut login, fixture(), true, |_| panic!("other login owns splash")));
        assert_eq!(login.signing_in.as_deref(), Some("other"));
        login.signing_in = None;
        login.connection_error = Some(ConnectionError { message: "newer".into(), ..fixture() });
        assert!(!settle_wake_connection_error(&mut login, fixture(), true, |_| panic!("newer error owns dialog")));
        assert_eq!(login.connection_error.as_ref().unwrap().message, "newer");
        login.connection_error = None;
        login.offline_once = OfflineOnce::Picker;
        assert!(!queue_wake_saved_login(&mut login, "synthetic", false, |_| panic!("picker owns dialog")));
        assert_eq!(login.offline_once, OfflineOnce::Picker);
        login.offline_once = OfflineOnce::Normal;
        login.cancelling = true;
        assert!(!queue_wake_saved_login(&mut login, "synthetic", false, |_| panic!("cancelling")));
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl SteamApp {
    pub(crate) fn defer_resume_connection_error(&mut self, account: &str, message: &str, offline_ready: bool) -> bool {
        self.resume_recovery
            .defer_connection_error(account.to_owned(), message.to_owned(), offline_ready)
    }

    pub(crate) fn note_resume_link_online(&mut self) -> bool {
        self.resume_recovery.on_link_online()
    }

    pub(crate) fn suppress_resume_reconnecting_toast(&mut self) -> bool {
        self.resume_recovery.should_suppress_reconnecting_toast()
    }

    fn suppress_resume_network_error(&mut self, message: &str) -> bool {
        self.resume_recovery.should_suppress_network_error(message)
    }

    /// Only the current transfer can accept PauseDownload/ResumeDownload. Its
    /// job ticket protects a replacement download of the same app after wake.
    fn sleep_download_candidate(&self) -> Option<((model::AppId, u64), bool)> {
        use model::DownloadPhase::{Checking, Downloading, Preparing};

        let worker = self.state.held.worker()?;
        let row = self.state.downloads.get(&worker.0)?;
        (matches!(row.phase, Preparing | Checking | Downloading)
            && row.error.is_none()
            && self.state.held.worker_pause_allowed(worker.0)
            && !self.state.held.paused_for_game(worker.0))
            .then_some((worker, row.paused))
    }

    fn current_resume_state(&self) -> crate::odin_resume::recovery::CurrentState {
        crate::odin_resume::recovery::CurrentState {
            playing_app: self.state.playing,
            playing_revision: self.state.playing_revision,
            shortcut_running: self.bigpicture.is_shortcut_running(),
            shortcut_profile: self.bigpicture.running_app_id(),
            bigpicture_active: self.bigpicture.active,
            launcher_hidden: self.hidden,
            is_online: self.state.phase == Phase::LoggedIn && self.state.link == client::Link::Online,
            is_reconnecting: matches!(self.state.link, client::Link::Reconnecting { .. }),
            wants_offline: self.prefs.wants_offline,
            demo: self.demo,
        }
    }

    fn spawn_readonly_wake_display_check(&mut self, ctx: &egui::Context, query_sway: bool,
        input_stamp: Option<crate::odin_resume::InputStamp>) {
        let (tx, rx) = mpsc::channel();
        self.wake_display_rx = Some(rx);
        let ctx = ctx.clone();
        let demo = self.demo;
        self._rt.spawn(async move {
            let drm = crate::odin_sway::drm_probe::read_system_wake_display_status();
            let sway = if query_sway {
                if let Some(req) = crate::odin_sway::feedback::Request::detect(demo) {
                    req.read_summary().await
                } else {
                    None
                }
            } else {
                None
            };
            let controller_health = if !demo {
                crate::odin_resume::recovery::check_inputplumber_wake_health().await
            } else {
                None
            };
            let _ = tx.send(WakeDisplayReport { input_stamp, drm, sway, controller_health });
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }

    fn connected_pad_snapshots() -> Vec<crate::odin_resume::recovery::PadDeviceSnapshot> {
        crate::odin_resume::recovery::pad_snapshots_from_identities(client::pads::connected_pad_identities())
    }

    fn apply_pad_refresh(&mut self, action: crate::odin_resume::recovery::PadRefreshAction) {
        use crate::odin_resume::recovery::PadRefreshAction;
        match action {
            PadRefreshAction::FullRescan => {
                // Safe only when no game is running (no active virtual pads to tear down).
                if !self.demo {
                    client::refresh_controllers();
                }
                self.bigpicture.invalidate_pad_inventory();
                self.bigpicture.pads = client::connected_pad_summary().total;
            }
            PadRefreshAction::LiveResyncOnly => {
                // Keep active virtual pads intact; run non-destructive SoftReprobe to
                // recover any stale evdev/hidraw fds without tearing down VirtualXboxPad.
                if !self.demo {
                    client::pads::soft_reprobe_controllers();
                }
                self.bigpicture.invalidate_pad_inventory();
                self.bigpicture.pads = client::connected_pad_summary().total;
            }
            PadRefreshAction::None => {}
        }
    }

    fn retire_exited_game_ui(&mut self, ctx: &egui::Context, app_id: Option<model::AppId>) {
        let Some(id) = app_id else { return };
        if self.launch_popup.as_ref().is_some_and(|p| {
            p.app_id == id && matches!(p.stage, crate::launch_popup::Stage::Running(_))
        }) {
            self.launch_popup = None;
        }
        if self.overlay.game.is_some_and(|(cur, _)| cur == id) {
            let current = self.overlay.game.map(|(cur, _)| cur);
            let renderer = self.overlay.ingame.as_ref().map(|s| s.conn.app_id);
            crate::overlay::retire_game(self, ctx, id);
            if crate::overlay::accepts_stop(current, renderer, id) {
                self.overlay.game_stopped(ctx);
            }
        }
    }

    fn apply_wake_effects(
        &mut self,
        ctx: &egui::Context,
        effects: crate::odin_resume::recovery::WakeEffects,
        input_stamp: Option<crate::odin_resume::InputStamp>,
    ) {
        use crate::odin_resume::recovery::{GameReconciliation, ROUTE_POLL_INTERVAL};
        debug_assert!(!effects.display.allow_dpms_toggle);
        if !self.demo && effects.needs_neutral_pad_flush {
            client::pads::flush_neutral_for_sleep();
        }
        self.apply_pad_refresh(effects.pad_refresh);
        if !self.exiting && effects.display.verify_drm_readonly {
            self.spawn_readonly_wake_display_check(ctx, effects.display.verify_sway_outputs_readonly, input_stamp);
        }
        match effects.reconciliation {
            GameReconciliation::GameExitedRestoreBigPicture { app_id }
            | GameReconciliation::GameExitedRestoreDesktop { app_id } => {
                self.retire_exited_game_ui(ctx, app_id);
                if effects.restore_bigpicture_focus {
                    if !self.bigpicture.active {
                        self.bigpicture.enter(ctx);
                    }
                    self.pending_wake_focus_restore = true;
                }
            }
            GameReconciliation::BigPictureActive if effects.restore_bigpicture_focus => {
                self.pending_wake_focus_restore = true;
            }
            _ => {}
        }
        let reset = self.resume_recovery.last_controller_reset();
        tracing::info!(
            pre_sleep = ?effects.snapshot.activity,
            reconciliation = ?effects.reconciliation,
            display_mode = ?effects.display.mode,
            pad_refresh = ?effects.pad_refresh,
            reconnect_grace = effects.reconnect_grace_started,
            overtook_prepare = effects.overtook_prepare,
            wake_epoch = self.resume_recovery.wake_epoch(),
            cleared_buttons = reset.cleared_buttons_mask,
            disarmed_chord = reset.disarmed_chord,
            awaiting_release = reset.awaiting_release_mask,
            dpms_toggles = self.resume_recovery.dpms_toggles(),
            "Odin post-wake recovery scheduled"
        );
        // Ask the existing Wayland viewport for a new frame, never activate,
        // reposition or remap a launcher hidden behind a surviving game.
        if !self.hidden || self.pending_wake_focus_restore {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
        if effects.reconnect_grace_started {
            ctx.request_repaint_after_for(ROUTE_POLL_INTERVAL, egui::ViewportId::ROOT);
        }
    }

    /// Called even if the launcher is hidden. A wake overtaking sleep still
    /// clears every local latch before any queued press can raise a window.
    fn consume_resume(&mut self, ctx: &egui::Context) -> bool {
        let Some(monitor) = &mut self.resume else { return false };
        let Some(transition) = monitor.take_transition() else {
            let paused = monitor.preparing();
            let clock_settling = monitor.clock_settling();
            return hold_wake_targets_for_clock_settle(clock_settling,
                &mut self.pending_wake_focus_restore, &mut self.wake_display_rx) || paused;
        };
        let action = transition.action;
        if self.tray.wayland() {
            self.tray_restore.retire_gestures(std::time::Instant::now());
        }
        // Capture the exact consumed transition, not a newer watch action
        // which may arrive before the UI completes its cleanup.
        let observed_stamp = monitor.input().stamp();
        let input_stamp = (!monitor.has_pending() && observed_stamp.is_action(action))
            .then_some(observed_stamp);
        // A secondary review presented before this transition cannot be reused
        // by a held key or a delayed offer, even if the AppId stayed the same.
        if let Some(ticket) = self.state.retire_force_exit_review() {
            self.client.send(Command::CancelForceExitReview { ticket });
        }
        retire_old_wake_targets(&mut self.pending_wake_focus_restore, &mut self.wake_display_rx);
        self.bigpicture.invalidate_input(ctx, action.preparing());
        use crate::bigpicture::system::accessibility::reader::ResumeBoundary;
        crate::bigpicture::reader_resume_boundary(ctx, match action {
            crate::odin_resume::Action::PrepareForSleep => ResumeBoundary::Suspend,
            crate::odin_resume::Action::Resume => ResumeBoundary::Resume,
            crate::odin_resume::Action::MonitorLost | crate::odin_resume::Action::Reconnected => ResumeBoundary::Retire,
        });
        if matches!(action, crate::odin_resume::Action::PrepareForSleep | crate::odin_resume::Action::Resume) {
            self.close_community_broadcast();
            if !self.demo { crate::bigpicture::revoke_recording_ui(self); }
        }
        self.state.held.leave();
        self.bigpicture.system.invalidate_status();
        self.cancel_steam_handoffs();
        self.autoscroll.stop();
        self.discard_resume_input = true;
        ctx.input_mut(|i| {
            i.keys_down.clear();
            i.modifiers = egui::Modifiers::NONE;
            i.pointer = Default::default();
            i.smooth_scroll_delta = egui::Vec2::ZERO;
            i.events.retain(|e| matches!(e, egui::Event::WindowFocused(_)));
            i.raw.events.retain(|e| matches!(e, egui::Event::WindowFocused(_)));
        });
        let current = self.current_resume_state();
        match action {
            crate::odin_resume::Action::PrepareForSleep => {
                self.pending_policy_sleep = PendingPolicySleep::default();
                if !self.demo {
                    client::pads::flush_neutral_for_sleep();
                }
                let pre_sleep_pads = Self::connected_pad_snapshots();
                self.resume_recovery.begin_sleep_pads(&pre_sleep_pads);
                let effects = self.resume_recovery.on_prepare_for_sleep(current.as_snapshot());
                if !self.demo {
                    let candidate = self.sleep_download_candidate();
                    if let Some(app_id) = self.resume_recovery.sleep_downloads.capture(candidate)
                        && let Some((worker, false)) = candidate && worker.0 == app_id {
                        self.client.send_sleep_download(Command::sleep_download(self.state.steam_id, worker, false));
                    }
                }
                let reset = self.resume_recovery.last_controller_reset();
                debug_assert!(!effects.display.allow_dpms_toggle);
                tracing::info!(
                    activity = ?effects.snapshot.activity,
                    bigpicture = effects.snapshot.bigpicture_active,
                    launcher_hidden = effects.snapshot.launcher_hidden,
                    pause_network_popups = effects.pause_network_popups,
                    display_mode = ?effects.display.mode,
                    pre_sleep_pads = pre_sleep_pads.len(),
                    cleared_buttons = reset.cleared_buttons_mask,
                    disarmed_chord = reset.disarmed_chord,
                    awaiting_release = reset.awaiting_release_mask,
                    dpms_toggles = self.resume_recovery.dpms_toggles(),
                    "Odin prepare-for-sleep snapshot captured; neutral pad flushed and PAUSE confirmed"
                );
                if let Some(monitor) = &self.resume {
                    monitor.complete_pre_sleep_quiesce();
                }
            }
            crate::odin_resume::Action::Resume => {
                self.bigpicture.on_system_wake_confirmed();
                self.pending_policy_sleep = PendingPolicySleep::default();
                // Deterministically enforce lock_on_wake on ALL Action::Resume paths
                // (normal, overtaken PrepareForSleep, and CLOCK_BOOTTIME jump wakes).
                self.bigpicture.on_wake_from_sleep(crate::bigpicture::pin_modal::current_unix_secs());
                self.idle_power_state.on_wake(std::time::Instant::now());
                let ctx_rev = ctx.data(|d| {
                    d.get_temp::<u64>(egui::Id::unique(
                        crate::bigpicture::system::display_ergonomics::POWER_SLEEP_POLICY_REV_CTX_KEY,
                    ))
                    .unwrap_or(0)
                });
                let _ = self.power_sleep_policy_cache.get_or_reload(std::time::Instant::now(), ctx_rev, true);
                self.bigpicture.apply_focus_event(
                    crate::bigpicture::focus_arbitrator::FocusEvent::SystemWakeFromSleep,
                );
                let effects = self.resume_recovery.on_wake(
                    std::time::Instant::now(),
                    current,
                    transition.overtook_prepare,
                );
                self.apply_wake_effects(ctx, effects, input_stamp);
            }
            crate::odin_resume::Action::Reconnected => {
                let effects = self.resume_recovery.on_reconnected(std::time::Instant::now(), current);
                self.apply_wake_effects(ctx, effects, input_stamp);
            }
            crate::odin_resume::Action::MonitorLost => {
                self.resume_recovery.on_monitor_lost();
            }
        }
        self.recheck_viewport = action.needs_recheck() && !self.exiting;
        if let Some(stamp) = input_stamp {
            crate::odin_resume::Input::output_cleanup(ctx, stamp);
        }
        true
    }

    fn drive_resume_recovery(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        use crate::odin_resume::recovery::ReconnectTick;

        let wake_report = if let Some(rx) = &self.wake_display_rx {
            match rx.try_recv() {
                Ok(report) => Some(Ok(report)),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(mpsc::TryRecvError::Empty) => None,
            }
        } else {
            None
        };
        if let Some(result) = wake_report {
            self.wake_display_rx = None;
            if let Ok(report) = result {
                debug_assert_eq!(report.drm.dpms_writes_performed, 0);
                let drm_warning = report.drm.advisory_warning();
                let output_ready = report.drm.has_ready_output() || report.sway.as_ref()
                    .is_some_and(|s| s.internal_active || s.external_active);
                let known_not_ready = drm_warning.is_some();
                if let Some(warning) = drm_warning {
                    tracing::warn!("{warning}");
                }
                tracing::info!(
                    drm_ready = report.drm.has_ready_output(),
                    connectors = report.drm.connectors_checked,
                    sway_connector = ?report.sway.as_ref().and_then(|s| s.active_connector.as_deref()),
                    sway_refresh_mhz = ?report.sway.as_ref().and_then(|s| s.refresh_mhz),
                    dpms_writes = report.drm.dpms_writes_performed,
                    ip_enabled = ?report.controller_health.as_ref().map(|h| h.enabled),
                    ip_intercept_mode = ?report.controller_health.as_ref().map(|h| h.intercept_mode),
                    ip_targets = ?report.controller_health.as_ref().map(|h| h.target_devices.len()),
                    ip_healthy = ?report.controller_health.as_ref().map(|h| h.is_healthy()),
                    "Odin post-wake read-only DRM/output and InputPlumber status verified"
                );
                if let Some(health) = report.controller_health
                    && !health.is_healthy()
                {
                    tracing::warn!(
                        enabled = health.enabled,
                        intercept_mode = health.intercept_mode,
                        targets = ?health.target_devices,
                        "Odin post-wake InputPlumber health check degraded; triggering non-destructive resync"
                    );
                    self.bigpicture.invalidate_input(ctx, false);
                    crate::bigpicture::reader_resume_boundary(
                        ctx, crate::bigpicture::system::accessibility::reader::ResumeBoundary::Retire,
                    );
                    if !self.demo {
                        client::pads::soft_reprobe_controllers();
                    }
                }
                if let Some(stamp) = report.input_stamp {
                    crate::odin_resume::Input::output_witness(ctx, stamp, output_ready, known_not_ready);
                }
            }
        }

        let now = std::time::Instant::now();
        let current = self.current_resume_state();
        // The wake boundary can precede drain_events: use the refreshed link
        // here, not a cached pre-sleep Online or a mere default-route probe.
        if self.resume_recovery.sleep_downloads.pending() {
            use crate::odin_resume::recovery::DownloadResumeTick;
            let candidate = self.sleep_download_candidate();
            match self.resume_recovery.sleep_downloads.tick(now, current, candidate) {
                Some(DownloadResumeTick::Resume(app_id)) => {
                    // The worker's pause event may arrive after wake. The serialized Client
                    // requires the exact successfully enqueued Sleep command, not a row bit.
                    if let Some((worker, _)) = candidate && worker.0 == app_id {
                        self.client.send_sleep_download(Command::sleep_download(self.state.steam_id, worker, true));
                    }
                }
                Some(DownloadResumeTick::Wait(until_expiry)) => {
                    ctx.request_repaint_after_for(until_expiry, egui::ViewportId::ROOT);
                }
                None => {}
            }
        }
        self.resume_recovery.observe_awake(current.as_snapshot());
        let pad_snapshots = Self::connected_pad_snapshots();
        self.resume_recovery.observe_connected_pads(&pad_snapshots);

        if let Some(pad_step) = self.resume_recovery.tick_pad_rebind(
            now,
            current.game_running(),
            self.demo,
            Self::connected_pad_snapshots,
        ) {
            match pad_step {
                crate::odin_resume::recovery::PadRebindStep::Wait(delay) => {
                    ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
                }
                crate::odin_resume::recovery::PadRebindStep::Rebind {
                    refresh,
                    bindings,
                    next_wait,
                } => {
                    tracing::info!(
                        ?refresh,
                        rebound = bindings.len(),
                        first_transport = ?bindings.first().map(|b| b.transport),
                        "Odin post-wake pad rebind triggering refresh"
                    );
                    self.apply_pad_refresh(refresh);
                    ctx.request_repaint_after_for(next_wait, egui::ViewportId::ROOT);
                }
                crate::odin_resume::recovery::PadRebindStep::Settled { bindings } => {
                    tracing::info!(
                        pads = bindings.len(),
                        first_transport = ?bindings.first().map(|b| b.transport),
                        "Odin post-wake pad rebind settled"
                    );
                }
                crate::odin_resume::recovery::PadRebindStep::Exhausted { bindings } => {
                    tracing::warn!(
                        pads = bindings.len(),
                        "Odin post-wake pad rebind budget exhausted"
                    );
                }
            }
        }

        if let Some(exited) = self
            .resume_recovery
            .tick_game_reconciliation(now, current)
        {
            tracing::info!(
                app_id = ?exited.app_id,
                restore_bigpicture = exited.restore_bigpicture_focus,
                "Odin post-wake reconciliation: pre-sleep game exited"
            );
            self.retire_exited_game_ui(ctx, exited.app_id);
            self.apply_pad_refresh(exited.pad_refresh);
            if exited.restore_bigpicture_focus {
                if !self.bigpicture.active {
                    self.bigpicture.enter(ctx);
                }
                self.pending_wake_focus_restore = true;
            }
        } else if let Some(delay) = self.resume_recovery.next_reconcile_wait(now) {
            ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
        }

        let tick = if self.startup_offline_failure_pending() {
            // Keep any pre-existing wake retry from overtaking the same
            // current actor failure. Its original deadline is not extended.
            None
        } else {
            self.resume_recovery.tick_reconnect(
                now,
                odin_boot_net::has_default_route,
                current.is_online,
                current.is_reconnecting,
                self.prefs.wants_offline,
            )
        };
        match tick {
            Some(ReconnectTick::Wait(delay)) => {
                ctx.request_repaint_after_for(delay, egui::ViewportId::ROOT);
            }
            Some(ReconnectTick::TriggerReconnect { attempt, next_wait }) => {
                if self.state.phase == Phase::LoggedIn
                    && matches!(self.state.link, client::Link::Reconnecting { .. })
                {
                    if self.client.try_login_recovery(Command::GoOnline) {
                        tracing::info!(attempt, "Odin post-wake reconnect grace: queued Steam GoOnline");
                    } else {
                        // Retain the actual reconnecting link and bounded grace,
                        // not a fabricated successful enqueue or ready session.
                        tracing::warn!(attempt, "Odin post-wake GoOnline was not queued");
                    }
                } else if self.state.phase == Phase::LoggedOut && self.login.signing_in.is_none() {
                    if let Some(account) = self.resume_recovery.deferred_account().map(str::to_owned) {
                        // The outer wake grace owns the bounded retry budget.
                        // Only the real actor's receipt arms the saved-account splash.
                        if queue_wake_saved_login(&mut self.login, &account, false,
                            |cmd| self.client.try_login_recovery(cmd))
                        {
                            tracing::info!(attempt, "Odin post-wake reconnect grace: queued saved auto-login");
                        } else {
                            tracing::warn!(attempt, "Odin post-wake saved login was not queued");
                        }
                    }
                }
                ctx.request_repaint_after_for(next_wait, egui::ViewportId::ROOT);
            }
            Some(ReconnectTick::Resolved) => {
                tracing::info!(
                    suppressed = self.resume_recovery.suppressed_network_popups(),
                    "Odin post-wake Steam reconnect grace resolved"
                );
            }
            Some(ReconnectTick::Exhausted { deferred_connection_error }) => {
                tracing::warn!(
                    suppressed = self.resume_recovery.suppressed_network_popups(),
                    "Odin post-wake Steam reconnect grace exhausted"
                );
                if let Some(err) = deferred_connection_error && self.state.phase == Phase::LoggedOut {
                    let auto_offline = self.prefs.auto_offline;
                    settle_wake_connection_error(&mut self.login, crate::offline_ui::ConnectionError {
                        account: err.account,
                        message: err.message,
                        offline_ready: err.offline_ready,
                    }, auto_offline, |cmd| self.client.try_login_recovery(cmd));
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            }
            None => {}
        }

        if std::mem::take(&mut self.pending_wake_focus_restore)
            && !self.exiting
            && !self.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending())
            && self.state.playing.is_none()
            && !self.bigpicture.is_game_running()
        {
            self.show_window(ctx, frame, None);
            if self.tray.wayland() && !ctx.input(|i| i.raw.focused) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        }
    }
}

impl SteamApp {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn quiet_game_root(&self, ctx: &egui::Context) -> bool {
        if self.exiting || self.confirm_exit || !self.anti_cheat_notices.is_empty()
            || !self.steam_handoffs.is_empty() || ctx.viewport_id() != egui::ViewportId::ROOT {
            return false;
        }
        let focus = &self.bigpicture.focus_arbitrator;
        let obscured = ctx.input(|i| crate::bigpicture::frame_pacer::root_obscured(
            i.raw.focused, i.viewport().focused, i.viewport().occluded,
            focus.active_game_for_focus_restore().is_some()));
        crate::bigpicture::frame_pacer::background_root_plan(
            is_odin_session() && crate::odin_session::is_drm_session(),
            self.bigpicture.is_game_running(),
            obscured, focus.active_layer().is_overlay(),
        ).is_some()
    }
}

#[cfg(test)]
mod independent_hud_launch_tests {
    use super::hud_generation;
    #[test]
    fn visible_hud_uses_the_actual_playing_generation_without_a_drawer() {
        assert_eq!(hud_generation(true, false, Some(11), 7), Some((11, 7)));
        assert_ne!(hud_generation(true, false, Some(11), 8), Some((11, 7)));
        assert_eq!(hud_generation(false, false, Some(11), 7), None);
        assert_eq!(hud_generation(true, true, Some(11), 7), None);
        assert_eq!(hud_generation(true, false, None, 7), None);
        assert_eq!(hud_generation(true, false, Some(0), 7), None);
    }
}

// Scope for the independent in-game overlay. Unlike QAM-local telemetry this is
// driven by the actual game lifecycle; obtaining it cannot probe or schedule I/O.
fn hud_generation(visible: bool, isolated: bool, playing: Option<model::AppId>, revision: u64) -> Option<(model::AppId, u64)> {
    if !visible || isolated { return None; }
    playing.filter(|id| *id != 0).map(|id| (id, revision))
}

impl SteamApp {
    pub(crate) fn standalone_hud_launch(&self) -> Option<(model::AppId, u64)> {
        hud_generation(self.prefs.fps_counter != crate::builtin::settings::FpsCorner::Off,
            self.demo, self.state.playing, self.state.playing_revision)
    }

    fn publish_standalone_hud_launch(&self, ctx: &egui::Context) {
        let Some(launch) = self.standalone_hud_launch() else { return };
        // A frame stamp makes a retired observation unusable without polling when Off.
        let stamp = (ctx.viewport_id(), ctx.cumulative_frame_nr(), launch);
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora-standalone-hud-launch"), stamp));
    }
}

#[cfg(target_os = "linux")]
impl SteamApp {
    fn voice_ptt_binding(&self) -> Option<voice_root_ptt::Binding> {
        let settings = &self.state.voice_settings;
        if !self.tray.wayland() || !self.bigpicture.active || self.demo || !settings.push_to_talk {
            return None;
        }
        voice_root_ptt::Binding::from_name(&settings.push_to_talk_key)
    }

    fn voice_ptt_scope(&self, binding: Option<voice_root_ptt::Binding>) -> Option<voice_root_ptt::Scope> {
        let binding = binding?;
        if self.hidden || self.exiting || self.confirm_exit || self.login.cancelling || self.login.signing_in.is_some()
            || self.state.phase != Phase::LoggedIn || self.state.link != client::Link::Online || self.state.steam_id == 0
            || self.state.account == "demo" || !self.anti_cheat_notices.is_empty()
            || !self.steam_handoffs.is_empty() || self.critical_battery_banner_secs.is_some()
        {
            return None;
        }
        let grant = crate::bigpicture::input::live_ptt_call(&self.state)?;
        // Recheck the caller's observed binding rather than reusing a stale
        // raw-key projection from a different preference/authorization.
        if voice_root_ptt::Binding::from_name(&self.state.voice_settings.push_to_talk_key) != Some(binding) {
            return None;
        }
        Some(voice_root_ptt::Scope { call: grant.call, capture_revision: grant.capture_revision, binding })
    }

    fn voice_root_context_open(&self, ctx: &egui::Context, attached: bool) -> bool {
        self.bigpicture.voice_context_open(ctx, attached && !self.demo && !self.hidden && !self.exiting)
            && self.anti_cheat_notices.is_empty() && self.steam_handoffs.is_empty()
            && self.critical_battery_banner_secs.is_none()
    }

    // Retire authority at the former logic-tick boundary even when the root
    // cannot paint. The raw hook remains the only producer of ROOT PTT edges.
    fn reconcile_root_voice_ptt(&mut self, ctx: &egui::Context, attached: bool) {
        if ctx.viewport_id() != egui::ViewportId::ROOT {
            return;
        }
        let open = self.voice_root_context_open(ctx, attached)
            && ctx.input(|input| {
                let root = input.viewport();
                input.raw.focused
                    && !root.close_requested()
                    && root.focused != Some(false)
                    && root.minimized != Some(true)
                    && !input.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false)))
            });
        if !open {
            if self.voice_ptt.scope().is_some() {
                self.reset_voice_ptt();
            }
            #[cfg(target_arch = "aarch64")]
            crate::bigpicture::input::retire_voice_pad_projection();
        } else {
            self.revoke_stale_voice_ptt();
        }
    }

    fn reset_voice_ptt(&mut self) {
        if self.tray.wayland() {
            self.voice_ptt.retire_native();
        }
    }

    fn revoke_stale_voice_ptt(&mut self) {
        if self.voice_ptt.scope().is_some()
            && self.voice_ptt.scope() != self.voice_ptt_scope(self.voice_ptt_binding())
        {
            self.reset_voice_ptt();
        }
    }
}

impl SteamApp {
    // Shared root and mapped-layer media permission. Hidden ROOT is checked
    // by its own callback; a focused Odin drawer may be the real foreground.
    pub(crate) fn soundtrack_media_unlocked(&self) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.discard_resume_input
            || self.resume.as_ref().is_some_and(|m| m.preparing() || m.has_pending())
            || crate::odin_resume::Input::output_blocked(&self.client_lifecycle_ctx)
        {
            return false;
        }
        !self.demo && !self.exiting && !self.confirm_exit && !self.login.cancelling
            && self.login.signing_in.is_none() && self.state.phase == Phase::LoggedIn
            && self.state.online() && self.state.steam_id != 0 && self.state.launch_epoch != 0
            && !self.bigpicture.is_lock_screen_active() && !self.bigpicture.pin_modal_open()
    }

    /// Synchronize the actual modal owner after the event drain before any
    /// input is polled. This is a projection, never a backend operation.
    fn reconcile_launch_foreground(&mut self, ctx: &egui::Context, attached: bool) {
        if !self.bigpicture.active {
            return;
        }
        let signed_in = self.state.phase == Phase::LoggedIn;
        let mut none = Vec::new();
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut none,
        };
        let (library_modal, cloud_hold) = if signed_in {
            self.registry.with_ext::<crate::builtin::library::Library, _>("library", env, |lib, _| {
                (lib.launch_dialog_pending_for(true), lib.has_cloud_hold())
            }).unwrap_or((false, false))
        } else { (false, false) };
        let consent = library_modal || !self.anti_cheat_notices.is_empty()
            || !self.steam_handoffs.is_empty() || self.confirm_exit;
        let candidate = !consent && !cloud_hold && !self.exiting && signed_in
            && self.launch_popup.as_ref().is_some_and(|p| {
                matches!(p.stage, crate::launch_popup::Stage::Failed { .. })
                    || (client::STANDALONE_ARM && attached && !self.hidden && self.state.playing.is_none()
                        && !self.overlay.is_visible() && handoff::focused(ctx)
                        && matches!(p.stage, crate::launch_popup::Stage::Launching))
            });
        self.bigpicture.launch_dialog = consent || candidate;
        self.bigpicture.sync_modal_focus_arbitration();
    }
}

impl SteamApp {
    /// Private dialogs are not ordinary covers. Never approve recording on
    /// the frame that is about to show a private/destructive dialog.
    pub(crate) fn recording_private_surface(&self) -> bool {
        self.confirm_exit || !self.anti_cheat_notices.is_empty() || !self.steam_handoffs.is_empty()
            || self.activate.is_some()
            || matches!(self.launch_popup.as_ref().map(|popup| &popup.stage),
                Some(crate::launch_popup::Stage::Failed { .. }))
            || {
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                { self.resume.as_ref().is_some_and(|monitor| monitor.preparing()) }
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                { false }
            }
    }
}

impl SteamApp {
    fn header_controller_scope(
        &self, ctx: &egui::Context, active: bool,
    ) -> Option<crate::bigpicture::steam_ui::chrome::HeaderControllerScope> {
        if ctx.viewport_id() != egui::ViewportId::ROOT || !active
            || self.demo || self.hidden || self.exiting
            || !ctx.input(|i| i.raw.focused && i.viewport().minimized != Some(true))
        {
            return None;
        }
        let (login, game) = self.qam_identity_epochs();
        Some((self.state.steam_id, login, game))
    }

    fn controller_native_key(&self) -> Option<crate::bigpicture::steam_ui::chrome::ControllerNativeKey> {
        let state = &self.state;
        let app = state.playing.filter(|&app| app != 0)?;
        (state.online() && state.steam_id != 0 && state.launch_epoch != 0
            && state.playing_revision != 0 && state.launching.is_none())
            .then_some((state.steam_id, state.launch_epoch, app, state.playing_revision))
    }

    fn controller_notices_covered(&self) -> bool {
        self.group_notification_covered() || self.recording_private_surface()
            || !self.bigpicture.active
    }

    fn controller_native_visit(&self) -> Option<(crate::bigpicture::steam_ui::chrome::ControllerNativeKey, bool)> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let (key, proof, _) = self.controller_native_route.as_ref()?;
            if self.controller_notices_covered() || self.controller_native_key() != Some(*key) {
                return None;
            }
            Some((*key, proof.as_ref().is_some_and(|proof| proof.matches(*key))))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { None }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn observe_controller_native_route(
        &mut self,
        key: Option<crate::bigpicture::steam_ui::chrome::ControllerNativeKey>,
        proof: Option<crate::odin_sway::game_input::ForegroundProof>,
        notice_time: f64,
    ) {
        use crate::bigpicture::steam_ui::chrome::ControllerInventoryRoute::Native;
        // If the compositor's original focus object no longer matches, even a
        // valid replacement for the same launch is a cold inventory boundary.
        let old_native_lost = self.header_controller_observer.as_ref()
            .and_then(|observer| observer.route()).is_some_and(|(route, _)| {
                let Native(old) = route else { return false; };
                key != Some(old) || !self.controller_native_visit().is_some_and(|(seen, live)| seen == old && live)
            });
        self.controller_native_route = key.map(|key| (key, proof, notice_time));
        if old_native_lost {
            drop(self.header_controller_observer.take());
            self.controller_notice_sound.revoke();
        }
        // Native layers read app.toasts before ROOT's sole pending-event poll.
        // An older card must not survive a DND/readback boundary into that draw.
        if old_native_lost || self.header_controller_observer.is_some() {
            let policy = self.controller_popup_policy();
            self.prune_controller_notice_cards(policy);
        }
    }

    fn controller_popup_policy(&self) -> PopupPolicy {
        let flags = *self.flags.lock().unwrap();
        let rules = crate::bigpicture::system::notif_rules::live_policy();
        notification_policy_for_state(
            &self.state, self.overlay.game.is_some(), flags.do_not_disturb,
            flags.toast_messages, flags.toast_notifications, flags.hide_chat_previews, &rules,
        )
    }

    fn controller_notice_owner_current(&self) -> bool {
        use crate::bigpicture::steam_ui::chrome::ControllerInventoryRoute::*;
        if self.controller_notices_covered() { return false; }
        let owner = (self.state.steam_id, self.qam_identity_epochs().0);
        let Some((route, _)) = self.header_controller_observer.as_ref()
            .filter(|observer| observer.belongs_to(owner)).and_then(|observer| observer.route())
        else { return false; };
        match route {
            Root { game, playing, notices } => notices && playing == self.controller_native_key()
                && self.header_controller_scope(&self.client_lifecycle_ctx, self.bigpicture.active)
                    .is_some_and(|scope| scope.2 == game),
            Native(key) => self.controller_native_visit() == Some((key, true)),
            AwaitNative(_) => false,
        }
    }

    fn prune_controller_notice_cards(&mut self, policy: PopupPolicy) {
        let current = self.controller_notice_owner_current();
        if !current || !policy.controller_presentation(ControllerNoticeKind::LowBattery).sound {
            self.controller_notice_sound.revoke();
        }
        if !self.toasts.iter().any(|toast| matches!(toast.kind, ToastKind::Controller(_))) {
            return;
        }
        let now = std::time::Instant::now();
        let observer = self.header_controller_observer.as_ref();
        self.toasts.retain(|toast| match toast.kind {
            ToastKind::Controller(notice) => current && policy.allows(toast.kind)
                && observer.is_some_and(|observer| observer.keeps_notice(notice, now)),
            _ => true,
        });
    }

    fn sync_header_controller_observer(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        use crate::bigpicture::steam_ui::chrome::{self, ControllerInventoryRoute, ControllerInventoryRoute::Root};
        if ctx.viewport_id() != egui::ViewportId::ROOT { return; }
        let now = std::time::Instant::now();
        let owner = (self.state.steam_id, self.qam_identity_epochs().0);
        let prior = self.header_controller_observer.as_ref()
            .filter(|observer| observer.belongs_to(owner)).and_then(|observer| observer.route());
        let route = if frame.is_window_attached()
            && let Some((_, _, game)) = self.header_controller_scope(ctx, self.bigpicture.active)
        {
            Some(Root { game, playing: self.controller_native_key(), notices: !self.controller_notices_covered() })
        } else if let Some((key, live)) = self.controller_native_visit() {
            ControllerInventoryRoute::native_transition(key, live, prior, now)
        } else {
            None
        };
        let had_observer = self.header_controller_observer.is_some();
        if route.is_none() && !had_observer { return; }
        if prior.is_none() || route.is_none() {
            drop(self.header_controller_observer.take());
        }
        let policy = self.controller_popup_policy();
        let low = policy.controller_presentation(ControllerNoticeKind::LowBattery);
        let channels = (low.popup, low.sound && self.notification_playback_policy().allows_playback());
        let mut changed = had_observer && self.header_controller_observer.is_none();
        if let Some(route) = route {
            if let Some(observer) = &self.header_controller_observer {
                changed |= observer.set_route(route, channels, now);
            } else {
                self.header_controller_observer = Some(chrome::observe_header_controller_alert(ctx, owner, route, channels));
            }
        }
        if changed {
            self.controller_notice_sound.revoke();
            self.toasts.retain(|toast| !matches!(toast.kind, ToastKind::Controller(_)));
        }
        self.prune_controller_notice_cards(policy);
    }

    // Consume the one inventory callback only from ROOT logic. A native
    // game owns local low-battery edges, not ROOT's header or its other toasts.
    fn poll_controller_notices(&mut self, ctx: &egui::Context) {
        if ctx.viewport_id() != egui::ViewportId::ROOT || !self.controller_notice_owner_current() { return; }
        let now = std::time::Instant::now();
        let notices = self.header_controller_observer.as_ref()
            .map_or_else(Vec::new, |observer| observer.take_notices(now));
        if notices.is_empty() { return; }
        let policy = self.controller_popup_policy();
        let playback = self.notification_playback_policy();
        let time = ctx.input(|i| i.time);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let time = {
            use crate::bigpicture::steam_ui::chrome::ControllerInventoryRoute::Native;
            let route = self.header_controller_observer.as_ref().and_then(|observer| observer.route());
            self.controller_native_route.as_ref()
                .filter(|(key, _, _)| route.is_some_and(|(route, _)| route == Native(*key)))
                .map_or(time, |(_, _, native_time)| *native_time)
        };
        for (notice, channels) in notices {
            if !self.controller_notice_owner_current()
                || !self.header_controller_observer.as_ref().is_some_and(|observer|
                    observer.keeps_notice(notice, std::time::Instant::now()))
            { continue; }
            let kind = ToastKind::Controller(notice);
            policy.dispatch_controller_notification(notice, channels, playback, |effect| match effect {
                NotificationEffect::Popup => {
                    let title = match notice.kind {
                        ControllerNoticeKind::Connected => i18n::t!("Controller connected"),
                        ControllerNoticeKind::Disconnected => i18n::t!("Controller disconnected"),
                        ControllerNoticeKind::LowBattery => i18n::t!("Controller battery low"),
                    };
                    self.push_toast(kind, time, title, "");
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                NotificationEffect::Sound => {
                    if notice.kind == ControllerNoticeKind::LowBattery {
                        self.controller_notice_sound.play(playback);
                    } else {
                        use crate::bigpicture::nav_sound::{self, Cue};
                        nav_sound::play_with_policy(Cue::Confirm, playback);
                    }
                }
            });
        }
    }

    pub(crate) fn header_controller_alert_remaining(&self, ctx: &egui::Context, active: bool) -> Option<std::time::Duration> {
        // bigpicture::show has moved the actual view into its stack frame.
        // Use that view, not the temporary placeholder in self.bigpicture.
        let scope = self.header_controller_scope(ctx, active)?;
        self.header_controller_observer.as_ref()?.remaining(scope, std::time::Instant::now())
    }
}

// Publish only the next-launch preference. Per-app opt-outs and a
// running game's already-created overlay are not changed here.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn publish_overlay_launch_preference(
    wayland: bool,
    demo: bool,
    previous: Option<bool>,
    enabled: bool,
    publish: impl FnOnce(bool),
) {
    if wayland && !demo && previous != Some(enabled) {
        publish(enabled);
    }
}

/// Called after the keyboard owner has painted and toast_metrics has marked
/// protected pages. A receipt belongs to this ROOT pass, not the last dock.
pub(crate) fn bigpicture_toast_insets(ctx: &egui::Context, base: f32, scale: f32,
    nominal_keyboard: Option<f32>, ordinary_launcher: bool) -> crate::shell::ToastInsets
{
    let live = nominal_keyboard.is_some() && ordinary_launcher && ctx.viewport_id() == egui::ViewportId::ROOT
        && crate::shell::toast_top_inset(ctx).is_none() && crate::shell::painted_keyboard_rect(ctx).is_some();
    crate::shell::ToastInsets {
        // The shell already accounts for the actual top/bottom dock and its
        // clearance. An unrelated height estimate must not remove the other edge.
        bottom: if live { base } else { nominal_keyboard.map_or(base, |h| base.max(h + 12.0 * scale)) },
        launcher_keyboard: live,
    }
}

impl eframe::App for SteamApp {
    /// Runs before every frame, and also while the window gets no frames
    /// (minimized or behind a fullscreen game on Wayland). This drives the
    /// in-game overlay and handles the window overlay's shortcut.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        // Retire previews even when ROOT is minimized and receives no paint.
        crate::builtin::chat_render::sync_inline_policy(ctx, self.prefs.chat_inline_policy());
        // Hidden ROOT still routes queued launches and Steam links.
        self.sync_overlay_launch_preference();
        if ctx.viewport_id() == egui::ViewportId::ROOT && !self.demo && !self.exiting {
            self.bigpicture.initialize_root_view_scale(&mut self.prefs);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.consume_resume(ctx) && self.voice_ptt.scope().is_some() {
            self.reset_voice_ptt();
        }
        let mut actions = Vec::new();
        self.drain_events(ctx, &mut actions);
        self.sync_network_share();
        {
            use crate::bigpicture::steam_ui::chrome;
            let (login, game)=self.qam_identity_epochs();
            chrome::sync_footer_session(ctx,&mut self.bigpicture,(self.state.steam_id,login,game));
        }
        self.handle_tray(ctx, frame, &mut actions);
        // Hidden/windowless ROOT may no longer paint. Revoke only the
        // ambient session at this lifecycle boundary; never issue writes here.
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if !frame.is_window_attached() || self.bigpicture.ambient_owner(self,ctx).is_none(){
            self.bigpicture.system.retire_ambient_session();
        }
        #[cfg(target_os = "linux")]
        self.reconcile_root_voice_ptt(ctx, frame.is_window_attached());
        // A minimized Wayland window may receive no further paints. A
        // temporary focus change alone says nothing about visibility.
        let watching = self.bigpicture.watching_broadcast();
        if (self.prefs.page == crate::builtin::community_home::PAGE || watching)
            && (self.exiting || self.hidden || !frame.is_window_attached()
                || (self.bigpicture.active && !watching)
                || crate::builtin::community_home::broadcast_hidden(ctx))
        {
            self.close_community_broadcast();
        }
        if self.exiting {
            #[cfg(target_os = "linux")]
            self.reset_voice_ptt();
            crate::bigpicture::input::revoke_voice_input(ctx);
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            crate::odin_sway::game_input::revoke();
            return;
        }
        self.handle_links(ctx, frame, &mut actions);
        if let Some(notice) = self.steam_handoffs.front_mut() {
            if self.state.phase != Phase::LoggedIn || notice.owner != self.state.steam_id {
                self.cancel_steam_handoffs();
            } else if self.hidden || !frame.is_window_attached() || !handoff::focused(ctx) {
                notice.consent = Default::default();
            }
        }
        if (!self.anti_cheat_notices.is_empty() || !self.steam_handoffs.is_empty())
            && (self.hidden || ctx.input(|i| i.viewport().minimized == Some(true))) {
            self.show_window(ctx, frame, None);
        }
        let tray_restore = self.tray_restore.tick(
            std::time::Instant::now(), self.tray.wayland(), frame.is_window_attached(),
            self.hidden, self.tray.available(),
            ctx.input(|i| i.raw.focused || i.viewport().focused == Some(true)),
        );
        if tray_restore.show {
            // A retry or a lost tray host carries no gesture token. Recheck
            // actual attachment and current foreground conditions, not old input.
            self.show_tray_window_attempt(ctx, frame, crate::tray::ActivationToken::Absent);
        }
        if let Some(wait) = tray_restore.repaint_after {
            ctx.request_repaint_after_for(wait, egui::ViewportId::ROOT);
        }
        self.apply_actions(ctx, actions);
        self.reconcile_launch_foreground(ctx, frame.is_window_attached());
        #[cfg(all(target_os="linux",target_arch="aarch64"))]
        if !frame.is_window_attached() || self.bigpicture.ambient_owner(self,ctx).is_none(){
            self.bigpicture.system.retire_ambient_session();
        }
        let visible = !self.hidden && frame.is_window_attached();
        let show = crate::bigpicture::poll(self, ctx, visible);
        // The poll above fills the controller queue. Give the visible countdown first
        // refusal before drawer/page input or the power-policy deadline in this frame.
        if visible {
            // Claim the frame before pad/Escape can clear the live countdown
            // and before the existing battery policy can invalidate it.
            if self.critical_battery_banner_secs.is_some()
                && let Some(scope) = self.root_notice_scope(ctx)
            {
                self.root_notice_gate.claim_critical(scope);
            }
            consume_critical_cancel(
                &mut self.battery_guard,
                &mut self.critical_battery_banner_secs,
                &mut self.bigpicture.queued,
                || ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)),
            );
        }
        // A boundary may have arrived while draining the channel.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let show = !self.consume_resume(ctx) && show;
        // Preserve explicit user navigation, but do not issue an urgency
        // request to the covered launcher during game-owned input.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let suppress_attention = self.quiet_game_root(ctx);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let suppress_attention = false;
        if show {
            self.show_window(ctx, frame, None);
            // Winit's Focus command has no implementation on Wayland.
            if !suppress_attention && self.tray.wayland() && !ctx.input(|i| i.raw.focused) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !hold_wake_targets_for_clock_settle(
            self.resume.as_ref().is_some_and(|monitor| monitor.clock_settling()),
            &mut self.pending_wake_focus_restore, &mut self.wake_display_rx,
        ) {
            self.drive_resume_recovery(ctx, frame);
        }
        // Sole recorder consumer after applying runtime events / queued cover.
        if ctx.viewport_id() == egui::ViewportId::ROOT && !self.demo {
            if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.recording_ui.cancel_unconfirmed();
            }
            if crate::bigpicture::poll_recording_receipts(self, ctx.input(|i| i.time)) {
                ctx.request_repaint_after_for(std::time::Duration::from_millis(200), egui::ViewportId::ROOT);
            }
            // The independent native toast host reads the queue before the
            // launcher paints; retire cards after this pass's actions too.
            if self.toasts.iter().any(Toast::is_screenshot) {
                self.refresh_popups();
            } else {
                self.retire_replay_feedback();
            }
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            // A full Pages UI here belongs to the independent layer host,
            // not to ROOT. It determines whether that host may park.
            crate::bigpicture::frame_pacer::with_drawer_pass(|| crate::bigpicture::odin::logic(self, ctx));
            // The independent QAM may edit settings without a ROOT UI frame.
            self.sync_overlay_launch_preference();
            crate::odin_sway::feedback::schedule_close_sample(&self._rt);
            let quiet = self.quiet_game_root(ctx);
            // Publish this pass's real callback policy even if the visible
            // ROOT return must wait for a later Wayland focus/occlusion event.
            self.drm_root_quiet.store(quiet, std::sync::atomic::Ordering::Release);
            let game_running = self.bigpicture.is_game_running();
            self.drm_root_return.publish(ctx, quiet, game_running);
        }
        // Single root poll, after drained events, input/actions and actual
        // game ownership update. Future recording/notification receipts
        // belong here, once concrete producer/consumer APIs land.
        self.poll_client_lifecycle(ctx, frame.is_window_attached());
        if self.exiting { return; }
        self.sync_header_controller_observer(ctx, frame);
        self.poll_controller_notices(ctx);
        self.tick_power_and_battery_policies(ctx);
        self.publish_standalone_hud_launch(ctx);
        crate::overlay::logic(self, ctx);
        self.sync_client_wake_routes();
        self.drained_in_logic = true;
    }

    fn post_frame(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        crate::perf_trace::end_swap();
        // The glow host has just completed (or declined) its root transition.
        #[cfg(target_os = "linux")]
        self.observe_tray_root(ctx, frame);
        #[cfg(target_os = "linux")]
        self.reconcile_root_voice_ptt(ctx, frame.is_window_attached());
        // Includes viewport close, shell/tray toggles, navigation and early UI returns.
        self.sync_header_controller_observer(ctx, frame);
        self.sync_client_wake_routes();
        if ctx.viewport_id() == egui::ViewportId::ROOT && frame.is_window_attached()
            && !self.demo && !self.exiting && self.client_lifecycle.borrow().managed()
        {
            // READY comes only after a real attached root post-frame.
            let mut lifecycle = self.client_lifecycle.borrow_mut();
            if lifecycle.mark_first_paint() {
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
        }
        let visible_root = ctx.viewport_id() == egui::ViewportId::ROOT
            && frame.is_window_attached()
            && !self.hidden
            && !self.exiting
            && ctx.input(|i| {
                i.viewport().minimized != Some(true) && i.viewport().occluded != Some(true)
            });
        self.finish_startup_root_frame(ctx, visible_root);
        if self.tray.wayland() && frame.is_window_attached() {
            // The EGL backend may have fallen back to minimizing.
            self.hidden = false;
        }
        if finish_memory_trim(ctx, &mut self.pending_memory_trim) {
            crate::release_memory();
        }
    }

    fn native_media_key(&mut self, key: eframe::NativeMediaKey) -> bool {
        if self.hidden || !self.soundtrack_media_unlocked() { return false; }
        let Some(ticket) = crate::bigpicture::soundtrack::capture_media_key(key) else { return false };
        crate::bigpicture::soundtrack::dispatch_media_key(self, ticket)
    }

    /// Scroll faster than egui's default (Settings → Accessibility → Scroll
    /// speed). Ctrl/Cmd + wheel zooms, so those events stay as they are.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.resume.is_some() {
            let paused = self.consume_resume(_ctx);
            // Use the next native viewport update, not egui's cached
            // pre-sleep geometry. A hidden launcher can defer this check.
            if self.recheck_viewport && raw_input.viewport_id == egui::ViewportId::ROOT
                && let Some(viewport) = raw_input.viewports.get(&egui::ViewportId::ROOT)
            {
                self.recheck_viewport = false;
                tracing::debug!(
                    monitor_size = ?viewport.monitor_size, scale = ?viewport.native_pixels_per_point,
                    pads = self.bigpicture.pads, "Odin viewport after wake or reconnect"
                );
            }
            // A new focused viewport sample with real geometry is positive
            // local output evidence, even if the advisory DRM read is absent.
            // Hidden game/launcher routes use the exact read-only display
            // receipt; an unavailable probe has only a bounded logical fallback.
            if raw_input.viewport_id == egui::ViewportId::ROOT && raw_input.focused
                && raw_input.viewports.get(&egui::ViewportId::ROOT).is_some_and(|v|
                    v.inner_rect.is_some_and(|r| r.is_finite() && r.is_positive())
                    && v.native_pixels_per_point.is_some_and(|x| x.is_finite() && x > 0.0))
                && let Some(stamp) = crate::odin_resume::Input::current_stamp(_ctx)
            {
                crate::odin_resume::Input::output_witness(_ctx, stamp, true, false);
            }
            let discard = std::mem::take(&mut self.discard_resume_input);
            let blocked = paused || discard || crate::odin_resume::Input::output_blocked(_ctx);
            crate::odin_resume::Input::filter_wake_touches(_ctx, raw_input, blocked);
            if blocked {
                if raw_input.viewport_id == egui::ViewportId::ROOT {
                    self.reset_voice_ptt();
                }
                crate::bigpicture::input::revoke_voice_input(_ctx);
                // Keep only focus and genuine cancellation of old native
                // contacts. Their pointer projections are never delivered.
                raw_input.events.retain(|e| matches!(e, egui::Event::WindowFocused(_)
                    | egui::Event::PointerGone
                    | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }));
                raw_input.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
                return;
            }
        }
        #[cfg(target_os = "linux")]
        let voice_press = if self.tray.wayland() && raw_input.viewport_id == egui::ViewportId::ROOT {
            // Snapshot before evaluating the app's authorization projection.
            let generation = client::voice::ptt::root_generation();
            let binding = self.voice_ptt_binding();
            let scope = self.voice_root_context_open(_ctx, true)
                .then(|| self.voice_ptt_scope(binding)).flatten();
            // Sole native ROOT consumer: runs before controller/nav synthesis.
            self.voice_ptt.before_native_navigation(_ctx, raw_input, binding, scope, generation)
        } else { false };
        #[cfg(not(target_os = "linux"))]
        let voice_press = false;
        self.bigpicture.feed_input(raw_input);
        let saw_action_input = voice_press || raw_input.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::Key { pressed: true, .. }
                    | egui::Event::PointerButton { pressed: true, .. }
                    | egui::Event::Touch { phase: egui::TouchPhase::Start, .. }
                    | egui::Event::MouseWheel { .. }
            )
        });
        if saw_action_input {
            crate::perf_trace::mark_input();
        }
        let saw_user_activity = saw_action_input
            || raw_input.events.iter().any(|e| {
                matches!(e, egui::Event::PointerMoved(_) | egui::Event::Touch { .. })
            });
        if saw_user_activity {
            self.on_user_input_activity();
        }
        let speed = self.prefs.scroll_speed;
        let scale_scroll = (speed - 1.0).abs() >= f32::EPSILON;
        for event in &mut raw_input.events {
            if matches!(event, egui::Event::Touch { .. }) {
                self.bigpicture.system.mark_touchscreen();
            } else if scale_scroll
                && let egui::Event::MouseWheel { delta, modifiers, .. } = event
                && !modifiers.command
            {
                *delta *= speed;
            }
        }
        // After the speed setting: autoscroll's speed follows the pointer.
        if self.bigpicture.active {
            self.autoscroll.stop();
        } else {
            self.autoscroll.feed(raw_input);
        }
        if !self.prefs.smooth_scroll {
            instant_wheel(raw_input, _ctx.options(|o| o.input_options.line_scroll_speed));
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // Transparent so the overlay window can see through; the main window
        // paints its own background.
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // The guard ends timing on normal exit and on early returns.
        let _perf_frame = crate::perf_trace::begin_frame(ui.ctx(), || {
            if self.bigpicture.active { "bigpicture" } else if self.hidden { "hidden" } else { "desktop" }
        });
        if self.exiting && (self.hidden || self.client_lifecycle.borrow().closing()) {
            return;
        }
        let ctx = ui.ctx().clone();
        crate::builtin::chat_render::sync_inline_policy(&ctx, self.prefs.chat_inline_policy());
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.quiet_game_root(&ctx) && !ctx.input(|i| i.viewport().close_requested()) {
            // Logic still drives lifecycle and independent overlay input. Do
            // not paint the root page or schedule its clock/animation timers.
            self.drained_in_logic = false;
            return;
        }
        // "Limit to 60 fps" (Settings > Accessibility): never sleep on the GUI
        // thread (which stalls Wayland/input dispatch), and never wake an idle
        // frame by calling request_repaint_after unconditionally. Scope the
        // budget so FramePacerState only delays ImmediateNextFrame repaints.
        let now = std::time::Instant::now();
        let _frame_cap = crate::bigpicture::frame_pacer::enter_frame_cap_wait(
            &ctx,
            crate::bigpicture::frame_pacer::cap_fps_wait(
                self.prefs.cap_fps,
                self.last_frame.map(|last| now.saturating_duration_since(last)),
            ),
        );
        self.last_frame = Some(now);
        self.sync_theme_state(&ctx);
        self.autoscroll.paint(&ctx, self.prefs.theme.accent);
        if self.applied_zoom != self.prefs.zoom {
            ctx.set_zoom_factor(self.prefs.zoom);
            self.applied_zoom = self.prefs.zoom;
        }
        // Update checks (not in demo/preview runs).
        if !self.demo {
            crate::updater::tick(self, &ctx);
        }

        let mut actions = Vec::new();
        {
            let f = *self.flags.lock().unwrap();
            self.prefs.close_to_tray = f.close_to_tray;
            self.prefs.ask_account = f.ask_account;
            if self.prefs.auto_updates != f.auto_updates {
                self.client.send(Command::SetAutoDownloads(f.auto_updates));
            }
            self.prefs.auto_updates = f.auto_updates;
            self.prefs.scroll_speed = f.scroll_speed;
            self.prefs.smooth_scroll = f.smooth_scroll;
            self.prefs.cap_fps = f.cap_fps;
            self.prefs.drm_host_ack = f.drm_host_ack;
            self.apply_overlay_launch_preference(f.overlay_enabled);
            self.prefs.fps_counter = f.fps_counter;
            self.prefs.fps_high_contrast = f.fps_high_contrast;
            self.prefs.show_whats_new = f.show_whats_new;
            self.prefs.steam_profile_ui = f.steam_profile_ui;
            #[cfg(not(windows))]
            {
                self.prefs.precompile_shaders = client::shaders::precompile();
            }
            if self.prefs.cloud != f.cloud {
                self.prefs.cloud = f.cloud;
                // The library owns the per-game switches. Re-enabling the
                // global option must not erase individual opt-outs.
                let env = Env {
                    state: &self.state, local: &self.local, theme: &self.prefs.theme,
                    zoom: self.prefs.zoom, client: &self.client, actions: &mut actions,
                };
                self.registry.with_ext::<crate::builtin::library::Library, _>(
                    "library", env, |lib, cx| lib.send_cloud_settings(cx),
                );
            }
        }
        self.sync_client_preferences(false);
        if !std::mem::take(&mut self.drained_in_logic) {
            self.drain_events(&ctx, &mut actions);
            self.sync_network_share();
            self.handle_tray(&ctx, frame, &mut actions);
            if self.exiting && self.hidden {
                crate::bigpicture::retire_saver_shots(&ctx);
                return;
            }
            self.handle_links(&ctx, frame, &mut actions);
        }
        self.taskbar.update(&self.state.downloads);

        // Closing the window hides it in the tray (like Steam) unless "Exit" was chosen.
        // With no tray icon (e.g. GNOME without the AppIndicator extension), closing quits.
        let signed_in_now = self.state.phase == Phase::LoggedIn;
        if ctx.viewport_id() == egui::ViewportId::ROOT && ctx.input(|i| i.viewport().close_requested())
            && self.client_lifecycle.borrow().busy_request() {
            // A second close must not race a pending managed operation.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        } else if self.tray.available() && ctx.input(|i| i.viewport().close_requested()) && self.prefs.close_to_tray && signed_in_now && !self.exiting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_to_tray(&ctx);
        } else if ctx.viewport_id() == egui::ViewportId::ROOT && ctx.input(|i| i.viewport().close_requested())
            && !self.exiting && self.bigpicture.chat_exit_blocked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.toast(ctx.input(|i| i.time), i18n::t!("Chat"),
                i18n::t!("Resolve unsaved drafts or unconfirmed sends before leaving.").to_owned());
        } else if ctx.input(|i| i.viewport().close_requested()) && !self.exiting && self.downloading() {
            // Closing for real while something downloads: ask first.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.open_exit_confirm(ExitConfirmState::opened(&self.state));
        }
        self.exit_dialog(&ctx);
        let visible = !self.hidden && frame.is_window_attached();
        if !visible {
            crate::bigpicture::retire_saver_shots(&ctx);
            self.retire_root_chat_notice();
            // Keep the friends window, overlay and notifications alive while hidden.
            if !self.tray.wayland() {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
            }
            crate::friends_window::show(self, &ctx, &mut actions);
            crate::overlay::show(self, &ctx, &mut actions);
            // A detached Big Picture root must not leave a separate
            // always-on-top launch window over the game.
            if !client::STANDALONE_ARM || !self.bigpicture.active {
                crate::launch_popup::show(self, &ctx);
            }
            crate::tray::show(self, &ctx);
            self.sync_overlay_launch_preference();
            let env = Env {
                state: &self.state,
                local: &self.local,
                theme: &self.prefs.theme,
                zoom: self.prefs.zoom,
                client: &self.client,
                actions: &mut actions,
            };
            self.registry.tick(env);
            self.publish_initial_cloud_conflicts(&ctx, &mut actions, false);
            self.apply_actions(&ctx, actions);
            return;
        }

        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut actions,
        };
        let big_picture_now = self.bigpicture.active;
        let (launch_dialog, cloud_hold_pending) = if signed_in_now {
            self.registry
                .with_ext::<crate::builtin::library::Library, _>("library", env, |lib, _| {
                    (lib.launch_dialog_pending_for(big_picture_now), lib.has_cloud_hold())
                })
                .unwrap_or((false, false))
        } else {
            (false, false)
        };
        let launch_notices_were_uncovered = handoff::launch_notices_uncovered(&self.bigpicture);
        let handoff = self.steam_handoffs.front_mut().and_then(|notice| {
            handoff::Input::take_for_notice(
                &mut self.bigpicture, &mut notice.consent,
                signed_in_now && !self.exiting && !self.confirm_exit && !launch_dialog
                    && !cloud_hold_pending && self.anti_cheat_notices.is_empty(),
            )
        });
        let launch_dialog = launch_dialog || !self.anti_cheat_notices.is_empty() || !self.steam_handoffs.is_empty() || self.confirm_exit;
        let bp_failure = self.bigpicture.active && signed_in_now && !launch_dialog && !cloud_hold_pending
            && !self.exiting && !self.confirm_exit
            && matches!(self.launch_popup.as_ref().map(|p| &p.stage), Some(crate::launch_popup::Stage::Failed { .. }));
        let launch_dialog = launch_dialog || bp_failure;
        let progress_menu_ticket = self.launch_progress.launch_menu_ticket(&self.state, self.launch_popup.as_ref());
        let progress_menu = self.bigpicture.reconcile_launch_menu(&ctx, progress_menu_ticket,
            self.launch_popup.as_ref().map(crate::launch_popup::LaunchPopup::menu_instance),
            launch_dialog || cloud_hold_pending || self.exiting || !signed_in_now || self.overlay.is_visible());
        // Only a foreground pre-launch card owns the pad. Once a game starts
        // or a consent/cloud dialog appears, leave input with its real owner.
        let progress_candidate = client::STANDALONE_ARM && self.bigpicture.active && signed_in_now
            && !progress_menu && !launch_dialog && !cloud_hold_pending && !self.exiting && self.state.playing.is_none()
            && !self.overlay.is_visible() && handoff::focused(&ctx)
            && self.launch_popup.as_ref().is_some_and(|p| matches!(p.stage, crate::launch_popup::Stage::Launching));
        self.bigpicture.launch_dialog = launch_dialog || progress_candidate;
        self.bigpicture.sync_modal_focus_arbitration();
        let launch_owner = self.bigpicture.launch_modal_owns_input()
            && !self.bigpicture.cloud_conflict.is_open() && !self.bigpicture.pin_modal_open();
        let bp_failure = bp_failure && launch_owner;
        let dismiss_failure = bp_failure && self.bigpicture.take_launch_failure(handoff::focused(&ctx));
        let progress_owns_pad = progress_candidate && launch_owner;
        let (progress_pad, progress_menu_request) = if progress_owns_pad {
            let allow_menu = self.bigpicture.launch_menu_can_transfer();
            let (pad, menu) = self.bigpicture.take_launch_progress_controls(&ctx, allow_menu);
            (Some(pad), menu)
        } else { (None, None) };
        self.launch_progress.record_progress_modal(self.launch_popup.as_ref(), progress_owns_pad);
        let big_picture = self.bigpicture.active;
        let fullscreen = big_picture && !self.bigpicture.is_windowed();

        // Mouse back/forward buttons.
        let (b, f) = ctx.input(|i| (i.pointer.button_pressed(egui::PointerButton::Extra1), i.pointer.button_pressed(egui::PointerButton::Extra2)));
        if !big_picture && self.activate.is_none() {
            if b {
                self.go_back();
            }
            if f {
                self.go_forward();
            }
        }

        let signed_in = self.state.phase == Phase::LoggedIn;
        let deck_window = big_picture && self.bigpicture.is_deck_preview() && self.bigpicture.is_windowed();
        let mode = if deck_window {
            WindowMode::DeckPreview
        } else if big_picture {
            WindowMode::Main
        } else if signed_in {
            if self.prefs.small_mode { WindowMode::Small } else { WindowMode::Main }
        } else if crate::login::wants_splash(self) {
            WindowMode::Splash
        } else if crate::login::wants_tall_window(self) {
            WindowMode::SignInTall
        } else {
            WindowMode::SignIn
        };
        let monitor_size = ctx.input(|i| i.viewport().monitor_size);
        if fullscreen {
            if self.window_mode.take().is_some() {
                // A fixed-size login window leaves size constraints behind on Wayland.
                ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(egui::vec2(16384.0, 16384.0)));
                ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(2.0, 1.0)));
                ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            }
            self.pending_size = None;
            self.center_window = None;
            self.monitor_clamped = false;
        } else if self.window_mode != Some(mode) {
            self.window_mode = Some(mode);
            let (base_size, base_min, resizable) = match mode {
                WindowMode::Main => ([1440.0, 900.0], [900.0, 580.0], true),
                // `--steam-deck=window` previews Steam Deck's native 1280×800 geometry.
                WindowMode::DeckPreview => ([1280.0, 800.0], [900.0, 580.0], true),
                WindowMode::Small => ([380.0, 620.0], [280.0, 420.0], true),
                // Small, compact sign-in and splash windows, like Steam's.
                WindowMode::SignIn => ([560.0, 400.0], [560.0, 400.0], false),
                // Expanded sign-in window when the built-in touch OSK is open.
                WindowMode::SignInTall => ([720.0, 690.0], [600.0, 600.0], false),
                WindowMode::Splash => ([380.0, 250.0], [380.0, 250.0], false),
            };
            let desired = if mode == WindowMode::Main { self.prefs.win_size.unwrap_or(base_size) } else { base_size };
            let (size, min) = match monitor_size {
                Some(mon) => {
                    self.monitor_clamped = true;
                    clamp_window_to_monitor(desired, base_min, [mon.x, mon.y])
                }
                None => {
                    self.monitor_clamped = false;
                    (desired, base_min)
                }
            };
            // winit (Wayland) pins max_size to the previous window size whenever
            // Resizable(false) was active: always unpin MaxInnerSize and
            // Resizable(true) BEFORE sending a new MinInnerSize / InnerSize (even
            // between two non-resizable modes like SignIn -> SignInTall), or
            // setting MinInnerSize > old max_size triggers Wayland protocol error 2.
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(egui::vec2(16384.0, 16384.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min.into()));
            // Main: restore the last size/position/maximized. Sign-in and
            // splash: always small and centered on the main display.
            if mode == WindowMode::Main && self.prefs.win_maximized {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                self.center_window = None;
                self.pending_size = None;
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
                self.pending_size = Some((size, resizable, 0));
                // Restore a saved main-window position, else center once the
                // monitor size is known (it can be unknown on this frame).
                match (mode, self.prefs.win_pos, monitor_size) {
                    (WindowMode::Main, Some(pos), Some(mon)) => {
                        let clamped = clamp_position_to_monitor(pos, size, [mon.x, mon.y]);
                        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(clamped.into()));
                    }
                    (WindowMode::Main, Some(pos), None) => ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.into())),
                    _ => self.center_window = Some(size),
                }
            }
        } else if !self.monitor_clamped
            && let Some(mon) = monitor_size
        {
            // Monitor dimensions arrived after the initial mode setup (common on X11/Wayland):
            // ensure the floating window fits inside the monitor's safe work area (e.g. 1280×800 + KDE panel).
            self.monitor_clamped = true;
            let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            if !maximized {
                let current = self
                    .pending_size
                    .map(|(s, _, _)| s)
                    .or_else(|| ctx.input(|i| i.viewport().inner_rect.map(|r| [r.width(), r.height()])))
                    .unwrap_or([1440.0, 900.0]);
                let (base_min, resizable) = match mode {
                    WindowMode::Main | WindowMode::DeckPreview => ([900.0, 580.0], true),
                    WindowMode::Small => ([280.0, 420.0], true),
                    WindowMode::SignIn => ([560.0, 400.0], false),
                    WindowMode::SignInTall => ([600.0, 600.0], false),
                    WindowMode::Splash => ([380.0, 250.0], false),
                };
                let (clamped_size, clamped_min) = clamp_window_to_monitor(current, base_min, [mon.x, mon.y]);
                if clamped_size != current {
                    ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(egui::vec2(16384.0, 16384.0)));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(clamped_min.into()));
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(clamped_size.into()));
                    self.pending_size = Some((clamped_size, resizable, 0));
                    self.center_window = Some(clamped_size);
                }
            }
        }
        // The compositor ignores a new size while the window is still
        // maximized (it starts that way when the last session ended
        // maximized): ask again until the window has it, then lock it.
        if let Some((size, resizable, tries)) = self.pending_size {
            let (now, maximized, vp_fullscreen) = ctx.input(|i| {
                let vp = i.viewport();
                (
                    vp.inner_rect.map(|r| r.size()),
                    vp.maximized.unwrap_or(false),
                    vp.fullscreen.unwrap_or(false),
                )
            });
            if skip_pending_size_spin(fullscreen, vp_fullscreen, is_odin_session()) {
                self.pending_size = None;
            } else {
                let done = now.is_some_and(|s| (s - egui::Vec2::from(size)).abs().max_elem() < 2.0);
                if done || tries >= 120 {
                    if !resizable {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
                    }
                    self.pending_size = None;
                } else {
                    if maximized {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(false));
                    } else if tries % 10 == 9 {
                        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size.into()));
                    }
                    self.pending_size = Some((size, resizable, tries + 1));
                    ctx.request_repaint_after(std::time::Duration::from_millis(16));
                }
            }
        }
        // Center when a size is pending and the monitor size has arrived.
        if let (Some(size), Some(monitor)) = (self.center_window, monitor_size) {
            let pos = center_in_work_area(size, [monitor.x, monitor.y]);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos.into()));
            self.center_window = None;
        }
        // Remember the main window's geometry for next time.
        if mode == WindowMode::Main && !big_picture && self.pending_size.is_none() {
            ctx.input(|i| {
                let vp = i.viewport();
                // Right after sign-in the window is still sign-in sized for a
                // few frames: don't take that for the main window's size.
                if vp.fullscreen == Some(true) || vp.inner_rect.is_none_or(|r| r.width() < 800.0 || r.height() < 500.0) {
                    return;
                }
                self.prefs.win_maximized = vp.maximized.unwrap_or(false);
                if !self.prefs.win_maximized && !vp.minimized.unwrap_or(false) {
                    if let Some(r) = vp.outer_rect {
                        self.prefs.win_pos = Some([r.min.x, r.min.y]);
                    }
                    if let Some(r) = vp.inner_rect {
                        self.prefs.win_size = Some([r.width(), r.height()]);
                    }
                }
            });
        }
        let root_chat_was_covered = !self.root_chat_notice_clear();
        if !big_picture||!signed_in||self.exiting||self.hidden{
            self.bigpicture.retire_group_visit();
            crate::bigpicture::retire_saver_shots(&ctx);
        }
        if big_picture && signed_in {
            crate::bigpicture::show(self, ui, &mut actions);
            crate::friends_window::show(self, &ctx, &mut actions);
            crate::overlay::show(self, &ctx, &mut actions);
            if !launch_dialog {
                if !client::STANDALONE_ARM {
                    crate::launch_popup::show(self, &ctx);
                } else if !self.exiting && !self.confirm_exit && !cloud_hold_pending {
                    crate::launch_popup::show_progress(self, &ctx, progress_pad, progress_menu_request);
                }
            }
            crate::tray::show(self, &ctx);
        } else if big_picture {
            crate::bigpicture::show_login(self, ui);
            crate::tray::show(self, &ctx);
        } else if signed_in {
            if self.prefs.small_mode {
                crate::shell::show_small_mode(self, ui, &mut actions);
            } else {
                let snapshot = self.resolved_snapshot.take();
                let bg_tex = self.bg_tex.as_ref().map(|(_, _, h)| h.clone());
                let logo_tex = self.logo_tex.as_ref().map(|(_, _, h)| h.clone());
                let now = ctx.input(|i| i.time);
                let (has_bg_script, has_chrome_script) = {
                    let st = self.themes.lock().unwrap();
                    match st.manager.resolved.as_ref().and_then(|r| r.script.as_ref()) {
                        Some(s) => (s.has_background(), s.has_chrome()),
                        None => (false, false),
                    }
                };
                let bg_script = has_bg_script.then(|| (self.themes.clone(), self.prefs.theme.clone()));
                let mut bg_hook = move |painter: &egui::Painter, rect: egui::Rect| {
                    let cmds = {
                        let Some((themes, theme)) = &bg_script else { return };
                        let mut st = themes.lock().unwrap();
                        if let Some(script) = st.manager.resolved.as_mut().and_then(|r| r.script.as_mut()) {
                            script.paint_background(rect.width(), rect.height(), now, theme)
                        } else {
                            Vec::new()
                        }
                    };
                    themes::paint_draw_cmds(painter, rect, &cmds);
                };
                let chrome_script = has_chrome_script.then(|| (self.themes.clone(), self.prefs.theme.clone()));
                let mut chrome_hook = move |painter: &egui::Painter, rect: egui::Rect| {
                    let cmds = {
                        let Some((themes, theme)) = &chrome_script else { return };
                        let mut st = themes.lock().unwrap();
                        if let Some(script) = st.manager.resolved.as_mut().and_then(|r| r.script.as_mut()) {
                            script.paint_chrome(rect.width(), rect.height(), now, theme)
                        } else {
                            Vec::new()
                        }
                    };
                    themes::paint_draw_cmds(painter, rect, &cmds);
                };
                crate::shell::show_with_theme(
                    self,
                    ui,
                    &mut actions,
                    snapshot.as_ref(),
                    bg_tex.as_ref(),
                    logo_tex.as_ref(),
                    has_bg_script.then_some(&mut bg_hook as &mut dyn FnMut(&egui::Painter, egui::Rect)),
                    has_chrome_script.then_some(&mut chrome_hook as &mut dyn FnMut(&egui::Painter, egui::Rect)),
                );
                self.resolved_snapshot = snapshot;
            }
            crate::shell::activate_dialog(self, &ctx);
            crate::shell::friend_dialogs(self, &ctx);
            crate::friends_window::show(self, &ctx, &mut actions);
            crate::overlay::show(self, &ctx, &mut actions);
            if !launch_dialog {
                crate::launch_popup::show(self, &ctx);
            }
            crate::tray::show(self, &ctx);
        } else {
            crate::login::show(self, ui);
            crate::tray::show(self, &ctx);
        }

        // A cover dismissed during this pass still covered that paint.
        // Only the following unobstructed actual transcript can re-admit it.
        if root_chat_was_covered || !self.root_chat_notice_clear() {
            self.retire_root_chat_notice();
        }

        // Settings/QAM run during the draw above; background launch reviews
        // below may dispatch immediately rather than enqueueing an Action.
        self.sync_overlay_launch_preference();
        let env = Env {
            state: &self.state,
            local: &self.local,
            theme: &self.prefs.theme,
            zoom: self.prefs.zoom,
            client: &self.client,
            actions: &mut actions,
        };
        let mut handoff = handoff;
        let mut drawn_handoff = None;
        if signed_in {
            self.registry.with_ext::<crate::builtin::library::Library, _>("library", env, |lib, cx| lib.background_dialogs_for(ui, cx, big_picture));
            // A higher owner can open or close during the main draw. Its
            // inputs still belong to that pass, not to a notice just exposed.
            let launch_notices_uncovered = launch_notices_were_uncovered
                && handoff::launch_notices_uncovered(&self.bigpicture);
            if let Some(input) = handoff.as_mut() {
                if launch_notices_uncovered {
                    drawn_handoff = self.draw_steam_handoff_notice(&ctx, input);
                } else if let Some(notice) = self.steam_handoffs.front_mut() {
                    notice.consent = Default::default();
                }
            } else if launch_notices_uncovered && !self.anti_cheat_notices.is_empty() {
                self.anti_cheat_notice(&ctx);
            } else if bp_failure {
                crate::launch_popup::show_failure(self, &ctx, dismiss_failure);
            }
        }
        let env = Env {
            state: &self.state, local: &self.local, theme: &self.prefs.theme,
            zoom: self.prefs.zoom, client: &self.client, actions: &mut actions,
        };
        self.registry.tick(env);
        self.publish_initial_cloud_conflicts(&ctx, &mut actions, big_picture && signed_in);
        self.apply_actions(&ctx, actions);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        crate::builtin::downloads::held_ui::finish(&ctx, &self.state);
        let keyboard_open = big_picture && if signed_in {
            !launch_dialog && self.bigpicture.osk_open()
        } else {
            self.login.bp_osk_open
        };
        let desktop_osk_open = !signed_in && !big_picture && crate::login::desktop_osk_visible(self);
        let want_ime = !(keyboard_open || desktop_osk_open);
        if self.last_ime_allowed != Some(want_ime) {
            ctx.send_viewport_cmd(egui::ViewportCommand::IMEAllowed(want_ime));
            self.last_ime_allowed = Some(want_ime);
        }
        let keyboard_inset = if keyboard_open {
            self.bigpicture.keyboard_inset(&ctx, ui.max_rect(), self.prefs.bigpicture_scale)
        } else {
            0.0
        };
        let (toast_scale, toast_bottom_inset, toast_steam_skin) = if big_picture {
            let (ts, bp_inset) = self.bigpicture.toast_metrics(&ctx, ui.max_rect(), self.prefs.bigpicture_scale);
            use crate::bigpicture::focus_arbitrator::ForegroundLayer;
            let steam = self.bigpicture.is_steam_skin();
            let focus = &self.bigpicture.focus_arbitrator;
            let ordinary = steam && signed_in && focus.active_game_app_id().is_none()
                && matches!(focus.active_layer(), ForegroundLayer::LauncherBase | ForegroundLayer::OnScreenKeyboard);
            let inset = bigpicture_toast_insets(&ctx, bp_inset, ts, keyboard_open.then_some(keyboard_inset), ordinary);
            (ts, inset, steam)
        } else {
            (1.0, crate::shell::ToastInsets::from(48.0_f32.max(keyboard_inset + 12.0)), false)
        };
        self.refresh_popups();
        let notice_rect = self.root_notice(&ctx);
        // Only the ordinary Steam launcher is eligible for the measured
        // overflow fallback; sign-in, the desktop, and ROOT banner collisions
        // retain the existing renderer and exclusion rules.
        let handled_launcher_toasts = toast_steam_skin && signed_in && notice_rect.is_none() && {
            if let Some(message) = crate::links::take_page_error(&ctx) {
                tracing::warn!(error = %message, "Page link error");
                self.toast(ctx.input(|i| i.time), crate::builtin::library::format_generic_io_error(&message), "");
            }
            crate::bigpicture::steam_skin_overlay::handle_launcher_toast_overflow(
                self, &ctx, toast_bottom_inset.bottom, toast_scale,
            )
        };
        if !handled_launcher_toasts {
            crate::shell::toasts(
                self, &ctx, toast_bottom_inset, toast_scale, toast_steam_skin, notice_rect,
            );
        }
        crate::builtin::chat_render::sync_inline_policy(&ctx, self.prefs.chat_inline_policy());
        crate::builtin::chat_render::show_lightbox(&ctx, &self.prefs.theme);
        if !big_picture || self.bigpicture.is_windowed() {
            if signed_in || self.bigpicture.is_windowed() {
                crate::chrome::resize_handles(&ctx);
                crate::chrome::resize_grip(&ctx, &self.prefs.theme);
            }
            crate::chrome::border(&ctx, &self.prefs.theme);
        }
        if let Some((input, drawn)) = handoff.zip(drawn_handoff) {
            self.decide_steam_handoff(&ctx, input, drawn);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.sync_overlay_launch_preference();
        self.sync_client_preferences(true);
        self.refresh_popups();
        self.prefs.steam_profile_ui = self.flags.lock().unwrap().steam_profile_ui;
        self.prefs.ext_data = self.registry.save_all().into_iter().collect();
        let screenshot_scope = (!self.demo && !self.exiting)
            .then(|| ScreenshotUiScope::current(&self.state)).flatten();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let flags = *self.flags.lock().unwrap();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let precompile = client::shaders::precompile();
        let sort_owner = (!self.demo).then(|| client::family::viewer(&self.state)).flatten();
        self.prefs.save_library_sort_transaction(sort_owner, |prefs, owner| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefs.with_save_snapshot(flags, precompile, |snapshot| {
                eframe::set_value(storage, "prefs", snapshot);
            });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            eframe::set_value(storage, "prefs", prefs);
            eframe::get_value::<Prefs>(storage, "prefs").map(|observed| observed.library_sort_snapshot(owner))
        });
        let screenshot_before = (self.prefs.bp_screenshot_include_ui, self.prefs.bp_screenshot_include_ui_owner);
        let screenshot_edit = self.prefs.screenshot_ui_pending.is_some();
        if screenshot_edit { crate::overlay::revoke_pending_screenshot(); }
        self.prefs.save_screenshot_ui_transaction(screenshot_scope, |prefs, verify| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefs.with_save_snapshot(flags, precompile, |snapshot| {
                eframe::set_value(storage, "prefs", snapshot);
            });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            eframe::set_value(storage, "prefs", prefs);
            if verify {
                eframe::get_value::<Prefs>(storage, "prefs")
                    .map(|observed| (observed.bp_screenshot_include_ui,
                        observed.bp_screenshot_include_ui_owner))
            } else { None }
        });
        if screenshot_before != (self.prefs.bp_screenshot_include_ui, self.prefs.bp_screenshot_include_ui_owner) {
            crate::overlay::revoke_pending_screenshot();
        }
        self.prefs.save_menu_chords_transaction(screenshot_scope, |prefs, owner, verify| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefs.with_save_snapshot(flags, precompile, |snapshot| {
                eframe::set_value(storage, "prefs", snapshot);
            });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            eframe::set_value(storage, "prefs", prefs);
            if verify {
                eframe::get_value::<Prefs>(storage, "prefs")
                    .and_then(|observed| observed.bp_menu_chords.get(&owner).cloned())
            } else { None }
        });
        let network_scope = self.network_share_scope();
        self.prefs.save_network_share_transaction(network_scope, |prefs, owner, verify| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefs.with_save_snapshot(flags, precompile, |snapshot| {
                eframe::set_value(storage, "prefs", snapshot);
            });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            eframe::set_value(storage, "prefs", prefs);
            if verify {
                eframe::get_value::<Prefs>(storage, "prefs")
                    .and_then(|observed| observed.bp_steam_networking_share_ip.get(&owner).copied())
            } else { None }
        });
        // Global native avatar motion intent uses the same eframe storage
        // serialize/readback; no separate config write, no network request.
        self.prefs.save_friend_avatar_motion_transaction(|prefs| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            prefs.with_save_snapshot(flags, precompile, |snapshot| {
                eframe::set_value(storage, "prefs", snapshot);
            });
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            eframe::set_value(storage, "prefs", prefs);
            eframe::get_value::<Prefs>(storage, "prefs").map(|observed| observed.friends_animated_avatars)
        });
        self.sync_network_share(); // only confirmed relaxation can change live publication
        // eframe restores its own "window" entry even with persist_window
        // off; an old maximized one reopened sign-in full screen. Blank it.
        storage.set_string("window", String::new());
    }

    /// Dropping a tokio runtime waits for every blocking task to return: a
    /// running game's wait, a verify, the headless Steam host. Closing then
    /// left an invisible process behind, and the next launch handed itself to
    /// that stuck copy. Give the tasks a moment and stop waiting for them.
    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        // Explicit final clear even if an earlier clear was unavailable.
        self.prefs.network_share_publication = None;
        self.clear_network_share();
        #[cfg(target_os = "linux")]
        self.reset_voice_ptt();
        drop(self.header_controller_observer.take());
        self.controller_notice_sound.revoke();
        if !self.demo { crate::bigpicture::revoke_recording_ui(self); }
        #[cfg(target_os = "linux")]
        self.recording_trim.invalidate();
        self.power_backdrop.on_exit(gl);
        self.close_community_broadcast();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        drop(self.resume.take());
        if let Some(mut watcher) = self.native_appearance.take() {
            watcher.shutdown();
        }
        let idle = tokio::runtime::Builder::new_current_thread().build().expect("tokio runtime");
        std::mem::replace(&mut self._rt, idle).shutdown_timeout(std::time::Duration::from_secs(2));
    }
}

/// Window size and style for each stage, like Steam's separate windows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WindowMode {
    /// Small "signing in" splash.
    Splash,
    SignIn,
    /// Sign-in window expanded vertically to hold the built-in touch OSK.
    SignInTall,
    /// Windowed Steam Deck preview (`--steam-deck=window`, 1280×800).
    DeckPreview,
    Main,
    Small,
}

/// Safe usable work-area bounds for a floating window on `monitor`, leaving
/// breathing room around all edges and room for desktop panels/taskbars (e.g.
/// KDE Plasma's ~48px panel on Steam Deck's 1280×800 screen).
fn safe_work_area(monitor: [f32; 2]) -> [f32; 2] {
    let margin_x = (monitor[0] * 0.05).max(48.0);
    let margin_y = (monitor[1] * 0.08).max(64.0);
    [
        (monitor[0] - margin_x).max(320.0).min(monitor[0]),
        (monitor[1] - margin_y).max(240.0).min(monitor[1]),
    ]
}

/// Clamp a desired window size and minimum size to fit comfortably inside `monitor`.
fn clamp_window_to_monitor(size: [f32; 2], min: [f32; 2], monitor: [f32; 2]) -> ([f32; 2], [f32; 2]) {
    let safe = safe_work_area(monitor);
    let clamped_size = [size[0].min(safe[0]).round(), size[1].min(safe[1]).round()];
    let clamped_min = [min[0].min(clamped_size[0]).round(), min[1].min(clamped_size[1]).round()];
    (clamped_size, clamped_min)
}

/// Center `size` inside the safe work area (leaving extra space at the bottom for a taskbar).
fn center_in_work_area(size: [f32; 2], monitor: [f32; 2]) -> [f32; 2] {
    let safe = safe_work_area(monitor);
    let x = ((monitor[0] - size[0]) * 0.5).max(0.0).round();
    let y = ((safe[1] - size[1]) * 0.5 + 12.0).clamp(0.0, (monitor[1] - size[1]).max(0.0)).round();
    [x, y]
}

/// Clamp a restored outer window position so the window stays visible inside `monitor`.
fn clamp_position_to_monitor(pos: [f32; 2], size: [f32; 2], monitor: [f32; 2]) -> [f32; 2] {
    let safe = safe_work_area(monitor);
    let max_x = (monitor[0] - size[0]).max(0.0);
    let max_y = (safe[1] - size[1]).max(0.0);
    [pos[0].clamp(0.0, max_x).round(), pos[1].clamp(0.0, max_y).round()]
}

fn snapshot_resolved(res: &themes::ResolvedTheme) -> themes::ResolvedTheme {
    themes::ResolvedTheme {
        meta: res.meta.clone(),
        dir: res.dir.clone(),
        theme: res.theme.clone(),
        layout: res.layout.clone(),
        custom_fonts: None,
        background_path: res.background_path.clone(),
        background_fit: res.background_fit,
        background_opacity: res.background_opacity,
        background_tint: res.background_tint,
        logo_path: res.logo_path.clone(),
        script: None,
        script_error: res.script_error.clone(),
    }
}

fn decode_theme_image_file(p: &std::path::Path) -> Result<egui::ColorImage, String> {
    const MAX_THEME_IMG_DIM: u32 = 8192;
    const MAX_THEME_IMG_ALLOC: u64 = 64 << 20;
    let meta = std::fs::symlink_metadata(p).map_err(|_| "refused non-regular file or symlink".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("refused non-regular file or symlink".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_THEME_IMG_DIM);
    limits.max_image_height = Some(MAX_THEME_IMG_DIM);
    limits.max_alloc = Some(MAX_THEME_IMG_ALLOC);
    let img = image::ImageReader::open(p)
        .map_err(|e| e.to_string())
        .and_then(|r| r.with_guessed_format().map_err(|e| e.to_string()))
        .and_then(|mut r| {
            r.limits(limits);
            r.decode().map_err(|e| e.to_string())
        })?;
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

fn sync_texture(
    rt: &tokio::runtime::Handle,
    ctx: &egui::Context,
    slot: &mut Option<(PathBuf, egui::TextureWrapMode, egui::TextureHandle)>,
    pending: &mut Option<PendingThemeTexture>,
    failed: &mut Option<(PathBuf, egui::TextureWrapMode)>,
    path: Option<&std::path::Path>,
    wrap_mode: egui::TextureWrapMode,
    name: &str,
) {
    match path {
        None => {
            *slot = None;
            *pending = None;
            *failed = None;
        }
        Some(p) => {
            if slot.as_ref().is_some_and(|(cached, w, _)| cached.as_path() == p && *w == wrap_mode) {
                *pending = None;
                *failed = None;
                return;
            }
            if let Some(in_flight) = pending.as_ref() {
                if in_flight.path.as_path() == p && in_flight.wrap_mode == wrap_mode {
                    let recv = in_flight.rx.try_recv();
                    match recv {
                        Ok(Ok(color_img)) => {
                            let opts = egui::TextureOptions {
                                wrap_mode,
                                ..egui::TextureOptions::LINEAR
                            };
                            let handle = ctx.load_texture(name, color_img, opts);
                            *slot = Some((p.to_path_buf(), wrap_mode, handle));
                            *pending = None;
                            *failed = None;
                        }
                        Ok(Err(e)) => {
                            tracing::warn!("theme image {}: {e}", p.display());
                            *slot = None;
                            *pending = None;
                            *failed = Some((p.to_path_buf(), wrap_mode));
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                        Err(mpsc::TryRecvError::Disconnected) => {
                            *slot = None;
                            *pending = None;
                            *failed = Some((p.to_path_buf(), wrap_mode));
                        }
                    }
                    return;
                }
                *pending = None;
            }
            if failed.as_ref().is_some_and(|(fp, fw)| fp.as_path() == p && *fw == wrap_mode) {
                return;
            }
            let path_buf = p.to_path_buf();
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            let decode_path = path_buf.clone();
            rt.spawn_blocking(move || {
                let decoded = decode_theme_image_file(&decode_path);
                let _ = tx.send(decoded);
                repaint.request_repaint_of(egui::ViewportId::ROOT);
            });
            *pending = Some(PendingThemeTexture {
                path: path_buf,
                wrap_mode,
                rx,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Prefs, ScreenshotUiScope, clamp_position_to_monitor, clamp_window_to_monitor, safe_work_area};

    #[test]
    fn launch_overlay_restores_saved_off_on_a_fresh_real_client() {
        use crate::builtin::settings::AppFlags;
        let mut prefs = Prefs::default();
        assert!(prefs.overlay_enabled);
        let flags = AppFlags { overlay_enabled: false, ..AppFlags::default() };
        let bytes = prefs.with_save_snapshot(flags, false, |snapshot| serde_json::to_vec(snapshot).unwrap());
        let restored: Prefs = serde_json::from_slice(&bytes).unwrap();
        let mut launch_value = true; // worker default before publishing
        super::publish_overlay_launch_preference(true, false, None, restored.overlay_enabled,
            |value| launch_value = value);
        assert!(!launch_value);
        assert!(prefs.overlay_enabled); // serialization alone did not consume the transition
    }

    #[test]
    fn launch_overlay_toggle_publishes_edges_without_changing_app_opt_outs() {
        use std::cell::Cell;
        let launch_value = Cell::new(true);
        let opted_out = Cell::new(false);
        let publish = |value| launch_value.set(value);
        let read_launch = || launch_value.get() && !opted_out.get();
        super::publish_overlay_launch_preference(true, false, Some(true), false, publish);
        assert!(!read_launch());
        opted_out.set(true); // independent app edit during global Off
        super::publish_overlay_launch_preference(true, false, Some(false), true, publish);
        assert!(!read_launch());
        opted_out.set(false);
        assert!(read_launch());
        super::publish_overlay_launch_preference(true, false, Some(true), true,
            |_| panic!("unchanged frame must not republish"));
        super::publish_overlay_launch_preference(true, false, Some(true), false, publish);
        assert!(!read_launch());
    }

    #[test]
    fn launch_overlay_demo_and_non_wayland_never_publish() {
        for (wayland, demo) in [(true, true), (false, false), (false, true)] {
            for prior in [None, Some(false), Some(true)] {
                for enabled in [false, true] {
                    super::publish_overlay_launch_preference(wayland, demo, prior, enabled,
                        |_| panic!("non-production startup or edit must not publish"));
                }
            }
        }
    }

    #[test]
    fn steam_deck_1280x800_window_clamping_clears_kde_taskbar() {
        let deck = [1280.0, 800.0];
        let safe = safe_work_area(deck);
        assert!(safe[0] <= 1232.0 && safe[0] >= 1200.0, "safe width {safe:?}");
        assert!(safe[1] <= 752.0 && safe[1] >= 720.0, "safe height {safe:?}");

        let (size, min) = clamp_window_to_monitor([1440.0, 900.0], [900.0, 580.0], deck);
        assert!(size[0] <= 1232.0 && size[1] <= 752.0, "clamped main size {size:?}");
        assert!(min[0] <= size[0] && min[1] <= size[1], "min {min:?} must fit size {size:?}");

        let (desktop_size, _) = clamp_window_to_monitor([1440.0, 900.0], [900.0, 580.0], [1920.0, 1080.0]);
        assert_eq!(desktop_size, [1440.0, 900.0]);

        let pos = clamp_position_to_monitor([500.0, 400.0], size, deck);
        assert!(pos[0] + size[0] <= deck[0]);
        assert!(pos[1] + size[1] <= safe[1]);
    }

    #[test]
    fn save_before_next_update_preserves_new_settings_and_runtime_edges() {
        use crate::builtin::settings::AppFlags;
        let mut prefs = Prefs {
            language: Some("fr".into()), ask_account: false, auto_updates: true, cloud: true,
            precompile_shaders: true, zoom: 1.45, bigpicture_scale: 1.3,
            bigpicture_start: false, bigpicture_start_explicit: true, bigpicture_instant_menus: true,
            scroll_speed: 1.0, smooth_scroll: true, cap_fps: false, fps_high_contrast: false, ..Prefs::default()
        };
        prefs.ext_data.insert("library".into(), "synthetic".into());
        let flags = AppFlags {
            ask_account: true, auto_updates: false, cloud: false, scroll_speed: 1.5, smooth_scroll: false,
            cap_fps: true, fps_high_contrast: true, ..AppFlags::default()
        };
        let saved = prefs.with_save_snapshot(flags, false, |p| serde_json::to_vec(p).unwrap());
        let restored: Prefs = serde_json::from_slice(&saved).unwrap();
        assert!(restored.ask_account && !restored.auto_updates && !restored.cloud && !restored.precompile_shaders);
        assert_eq!(restored.language.as_deref(), Some("fr"));
        assert_eq!(restored.ext_data.get("library").map(String::as_str), Some("synthetic"));
        assert!(prefs.auto_updates && prefs.cloud && prefs.precompile_shaders);
        assert_eq!((restored.zoom, restored.bigpicture_scale), (1.45, 1.3));
        assert!(restored.bigpicture_start_explicit && !restored.bigpicture_start && restored.bigpicture_instant_menus);
        assert_eq!(restored.scroll_speed, 1.5);
        assert!(restored.cap_fps && restored.fps_high_contrast && !restored.smooth_scroll);
        assert_eq!(prefs.scroll_speed, 1.0);
        assert!(prefs.smooth_scroll && !prefs.cap_fps && !prefs.fps_high_contrast);
        assert!(!prefs.ask_account);
    }

    // Model the private app configuration root, not the test runner's umask.
    // Production's ownership/mode checks still apply to every read and write.
    fn private_calibration_fixture() -> tempfile::TempDir {
        let mut builder = tempfile::Builder::new();
        builder.prefix("aurora-calibration-test-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().expect("isolated calibration directory");
        super::calibration_private_root(dir.path()).expect("private calibration fixture");
        dir
    }

    #[test]
    fn w30_calibration_cold_restart_reads_durable_revision_not_stale_prefs() {
        use super::{CalibrationAuthority, CalibrationValues};
        let temp = private_calibration_fixture();
        let root = temp.path().to_path_buf();
        let mut legacy = client::ControllerSettings::default();
        let key_a = "1234:0001";
        let key_b = "1234:0002";
        legacy.calibration.left_deadzone = 0.21;
        legacy.set_device_calibration(key_b, client::PadCalibration { left_deadzone: 0.31, ..legacy.calibration });
        let before = CalibrationValues::from_settings(&legacy);
        let mut first = CalibrationAuthority::load(root.clone(), &legacy);
        assert_eq!(first.values, before);
        assert_eq!(first.confirmed, None);
        let mut updated = legacy.clone();
        updated.set_device_calibration(key_a, client::PadCalibration { left_deadzone: 0.29, ..legacy.calibration });
        let after = CalibrationValues::from_settings(&updated);
        let published = std::cell::Cell::new(false);
        first.commit(&before, &after, || true, || { published.set(true); true }).unwrap();
        assert!(published.get());
        assert_eq!(first.confirmed.as_ref().unwrap().revision, 1);
        let mut stale = legacy.clone();
        stale.calibration.left_deadzone = 0.05;
        stale.device_calibrations.clear();
        stale.families.xbox = false;
        let mut cold = CalibrationAuthority::load(root.clone(), &stale);
        cold.values.apply(&mut stale);
        assert_eq!(CalibrationValues::from_settings(&stale), after);
        assert!(!stale.families.xbox); // unrelated preference survives
        let mut reset = stale.clone();
        reset.set_device_calibration(key_a, client::PadCalibration::default());
        let reset_values = CalibrationValues::from_settings(&reset);
        cold.commit(&after, &reset_values, || true, || true).unwrap();
        assert_eq!(cold.confirmed.as_ref().unwrap().revision, 2);
        assert_eq!(CalibrationAuthority::load(root, &legacy).values, reset_values);
        assert_eq!(reset.calibration_for(key_b), updated.calibration_for(key_b));
    }

    #[test]
    fn w30_calibration_write_denial_stale_revision_and_invalid_record_do_not_publish() {
        use super::{
            CALIBRATION_FILE, CALIBRATION_FORMAT, CalibrationAuthority, CalibrationRecord,
            CalibrationValues, read_calibration_record, replace_calibration_record,
        };
        let temp = private_calibration_fixture();
        let root = temp.path().to_path_buf();
        let legacy = client::ControllerSettings::default();
        let before = CalibrationValues::from_settings(&legacy);
        let mut changed = legacy.clone();
        changed.set_device_calibration("1234:0001", client::PadCalibration { left_deadzone: 0.27, ..legacy.calibration });
        let after = CalibrationValues::from_settings(&changed);
        let mut store = CalibrationAuthority::load(root.clone(), &legacy);
        let calls = std::cell::Cell::new(0);
        let denied = store.commit(&before, &after, || {
            calls.set(calls.get() + 1);
            calls.get() == 1 // deny after temp staging but before replacement
        }, || panic!("must not publish"));
        assert!(denied.is_err());
        assert_eq!(calls.get(), 2, "reach staging and deny before replacement");
        assert_eq!(store.values, before);
        assert!(read_calibration_record(&root).unwrap().is_none());
        // A real file-system refusal on the isolated root must never publish.
        let refused = private_calibration_fixture();
        let mut refused_store = CalibrationAuthority::load(refused.path().to_path_buf(), &legacy);
        std::fs::create_dir(refused.path().join(CALIBRATION_FILE)).unwrap();
        assert!(refused_store.commit(&before, &after, || true, || panic!("unwritable record")).is_err());
        assert_eq!(refused_store.values,before);
        // Invalid or unowned expected record is never reset/overwritten.
        let rival = CalibrationRecord { format: CALIBRATION_FORMAT, revision: 41, values: after.clone() };
        replace_calibration_record(&root, &None, &rival, || true).unwrap();
        assert!(store.commit(&before, &after, || true, || panic!("stale CAS")).is_err());
        assert_eq!(read_calibration_record(&root).unwrap(), Some(rival));
        let mut cold = CalibrationAuthority::load(root.clone(), &legacy);
        assert!(cold.commit(&before, &after, || true, || panic!("stale base")).is_err());
        drop(cold);
        // A separate private fixture with an incomplete schema is not absence.
        let bad = private_calibration_fixture();
        let mut file = tempfile::NamedTempFile::new_in(bad.path()).unwrap();
        use std::io::Write;
        file.write_all(b"{\"format\":1,\"revision\":1,\"values\":{}}").unwrap();
        file.persist(bad.path().join(CALIBRATION_FILE)).unwrap();
        let mut invalid = CalibrationAuthority::load(bad.path().to_path_buf(), &legacy);
        assert!(invalid.blocked);
        assert!(invalid.commit(&before, &after, || true, || panic!("invalid record")).is_err());
    }

    #[test]
    fn w30_calibration_loss_after_disk_readback_rolls_back_own_revision_before_cold_restart() {
        use super::{CalibrationAuthority, CalibrationValues};
        for revoke in [true, false] {
            let temp = private_calibration_fixture();
            let root = temp.path().to_path_buf();
            let legacy = client::ControllerSettings::default();
            let before = CalibrationValues::from_settings(&legacy);
            let mut changed = legacy.clone();
            changed.set_device_calibration("1234:0001", client::PadCalibration { left_deadzone: 0.32, ..legacy.calibration });
            let after = CalibrationValues::from_settings(&changed);
            let mut store = CalibrationAuthority::load(root.clone(), &legacy);
            let checks = std::cell::Cell::new(0);
            let commits = std::cell::Cell::new(0);
            assert!(store.commit(&before, &after, || {
                checks.set(checks.get() + 1);
                !revoke || checks.get() < 3
            }, || { commits.set(commits.get() + 1); false }).is_err());
            assert_eq!(checks.get(), 3, "reach the post-readback gate");
            assert_eq!(commits.get(), if revoke { 0 } else { 1 });
            assert_eq!(store.values, before);
            assert_eq!(store.confirmed.as_ref().unwrap().revision, 2);
            assert_eq!(CalibrationAuthority::load(root, &changed).values, before);
        }
    }

    #[cfg(unix)]
    #[test]
    fn w53_calibration_nonprivate_root_refuses_even_a_current_record() {
        use super::{CALIBRATION_FILE, CalibrationAuthority, CalibrationValues};
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        // Keep this deliberately over-permissive directory inside a private
        // parent so the counterexample is isolated even on a shared runner.
        let fixture = private_calibration_fixture();
        let root = fixture.path().join("profile");
        std::fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let settings = client::ControllerSettings::default();
        let before = CalibrationValues::from_settings(&settings);
        let mut changed = settings.clone();
        changed.calibration.left_deadzone = 0.32;
        let after = CalibrationValues::from_settings(&changed);
        assert_ne!(before, after);
        let mut warm = CalibrationAuthority::load(root.clone(), &settings);
        warm.commit(&before, &after, || true, || true).unwrap();
        let record = root.join(CALIBRATION_FILE);
        let bytes = std::fs::read(&record).unwrap();

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(warm.commit(&after, &before, || true, || panic!("revoked private root")).is_err());
        assert_eq!(warm.values, after);
        assert_eq!(warm.confirmed.as_ref().unwrap().revision, 1);
        let mut cold = CalibrationAuthority::load(root.clone(), &settings);
        assert!(cold.blocked && cold.confirmed.is_none());
        assert_eq!(cold.values, before);
        assert!(cold.commit(&before, &after, || true, || panic!("nonprivate cold root")).is_err());
        assert_eq!(std::fs::read(&record).unwrap(), bytes);

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let reopened = CalibrationAuthority::load(root, &settings);
        assert_eq!(reopened.confirmed.as_ref().unwrap().revision, 1);
        assert_eq!(reopened.values, after);
    }

    #[test]
    fn prefs_controller_defaults_and_roundtrip() {
        let legacy: Prefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.controller.families.xbox);
        assert!(legacy.controller.families.playstation);
        assert!(legacy.controller.families.switch_pro);
        assert!(legacy.controller.families.generic);
        assert_eq!(legacy.controller.calibration, client::PadCalibration::default());
        assert!(legacy.controller_bindings.is_empty());

        let mut prefs = Prefs::default();
        prefs.controller.families.xbox = false;
        prefs.controller.families.switch_pro = false;
        prefs.controller.calibration.left_deadzone = 0.24;
        prefs.controller.calibration.nintendo_layout = true;
        prefs.controller.calibration.rumble_enabled = false;
        prefs.controller_bindings.insert(620, client::BindingChoice::Workshop(987654));

        let json = serde_json::to_string(&prefs).unwrap();
        let restored: Prefs = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.controller, prefs.controller);
        assert_eq!(restored.controller_bindings, prefs.controller_bindings);
    }

    #[test]
    fn steam_profile_ui_defaults_to_classic_and_roundtrips() {
        let legacy: Prefs = serde_json::from_str("{}").unwrap();
        assert!(!legacy.steam_profile_ui);
        assert!(!Prefs::default().steam_profile_ui);

        let prefs = Prefs { steam_profile_ui: true, ..Prefs::default() };
        let json = serde_json::to_string(&prefs).unwrap();
        assert!(serde_json::from_str::<Prefs>(&json).unwrap().steam_profile_ui);
    }

    #[test]
    fn w195_gap7_presentation_preferences_preserve_old_saves() {
        let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
        assert!(prefs.bp_home_large_art && prefs.bp_library_deck_badges);
        assert!(!prefs.bp_home_updates_only && !prefs.bp_library_copy_counts);
        prefs.bp_home_large_art = false; prefs.bp_library_deck_badges = false;
        prefs.bp_home_updates_only = true; prefs.bp_library_copy_counts = true;
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(!back.bp_home_large_art && !back.bp_library_deck_badges);
        assert!(back.bp_home_updates_only && back.bp_library_copy_counts);
    }

    #[test]
    fn w50_library_sort_aliases_are_scoped_validated_and_clear_only_changed_values() {
        let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
        let owner = 1001;
        let other = 1002;
        assert_eq!(prefs.bp_library_sort_names(owner), None);
        assert!(!prefs.set_bp_library_sort_as(0, 12, "x"));
        assert!(!prefs.set_bp_library_sort_as(owner, 0, "x"));
        assert!(!prefs.set_bp_library_sort_as(owner, 12, "  "));
        assert_eq!(prefs.bp_library_sort_revision(owner), 0);
        assert!(prefs.set_bp_library_sort_as(owner, 12, "  Zed  "));
        assert_eq!(prefs.bp_library_sort_as(owner, 12), Some("Zed"));
        assert_eq!(prefs.bp_library_sort_revision(owner), 1);
        assert!(!prefs.set_bp_library_sort_as(owner, 12, "Zed"));
        assert!(prefs.set_bp_library_sort_as(owner, 12, "Red"));
        assert_eq!(prefs.bp_library_sort_revision(owner), 2); // equal length, actual change
        assert_eq!(prefs.bp_library_sort_names(other), None);
        assert_eq!(prefs.bp_library_sort_revision(other), 0);
        assert!(prefs.set_bp_library_sort_as(other, 12, "Other"));
        assert!(prefs.set_bp_library_sort_as(owner, 13, "Unrelated app"));
        assert_eq!(prefs.bp_library_sort_as(other, 12), Some("Other"));
        assert_eq!(prefs.bp_library_sort_as(owner, 12), Some("Red"));
        assert_eq!(prefs.bp_library_sort_revision(owner), 3);
        let max_name = "🚀".repeat(127);
        assert_eq!(max_name.chars().count(), 127);
        assert!(prefs.set_bp_library_sort_as(owner, 12, &max_name));
        assert!(!prefs.set_bp_library_sort_as(owner, 12, &"🚀".repeat(128)));
        for invalid in ["a\0b", "a\nb", "\t", "a\u{0085}b", "a\u{007f}b"] {
            assert!(!prefs.set_bp_library_sort_as(owner, 12, invalid));
        }
        assert_eq!(prefs.bp_library_sort_as(owner, 12), Some(max_name.as_str()));
        assert_eq!(prefs.bp_library_sort_revision(owner), 4);
        assert!(prefs.set_bp_library_sort_as(owner, 12, "　 "));
        assert!(prefs.set_bp_library_sort_as(owner, 13, ""));
        assert!(!prefs.set_bp_library_sort_as(owner, 13, ""));
        assert_eq!(prefs.bp_library_sort_names(owner), None);
        assert_eq!(prefs.bp_library_sort_revision(owner), 6);
        assert_eq!(prefs.bp_library_sort_revision(other), 1);
        assert_eq!(prefs.bp_library_sort_as(other, 12), Some("Other"));
        // The same runtime demo marker installed by SteamApp::new blocks
        // both reading and mutation even when a nonzero owner is passed.
        prefs.bp_library_sort_demo = true;
        assert_eq!(prefs.bp_library_sort_names(other), None);
        assert!(!prefs.set_bp_library_sort_as(other, 12, "demo"));
        assert!(!prefs.set_bp_library_sort_as(other, 12, ""));
        assert_eq!(prefs.bp_library_sort_revision(other), 0);
        prefs.bp_library_sort_demo = false;
        assert_eq!(prefs.bp_library_sort_as(other, 12), Some("Other"));
        assert_eq!(prefs.bp_library_sort_revision(other), 1);
    }

    #[test]
    fn w52_library_view_sort_demo_and_invalid_values_do_not_touch_saved_owner_view() {
        let mut prefs=Prefs::default();
        let (owner,other)=(1001,1002);
        let key="collection/account-dynamic/fixture";
        assert!(prefs.set_bp_library_view_sort(owner,key.into(),3));
        assert_eq!(prefs.bp_library_view_sort(other,key),None);
        prefs.bp_library_sort_demo=true;
        assert_eq!(prefs.bp_library_view_sort(owner,key),None);
        assert!(!prefs.set_bp_library_view_sort(owner,key.into(),0));
        prefs.bp_library_sort_demo=false;
        assert_eq!(prefs.bp_library_view_sort(owner,key),Some(3));
        prefs.bp_library_view_sorts.entry(other).or_default().insert(key.into(),255);
        assert_eq!(prefs.bp_library_view_sort(other,key),None);
        assert!(prefs.set_bp_library_view_sort(other,key.into(),2));
        assert_eq!(prefs.bp_library_view_sort(other,key),Some(2));
        assert_eq!(prefs.bp_library_view_sort(owner,key),Some(3));
    }

    #[test]
    fn m28g_library_sort_storage_readback_failure_restores_exact_owner_and_view() {
        use super::LibrarySortReadback;

        let mut prefs = Prefs::default();
        let (owner, other) = (1001, 1002);
        let key = "fixture/view";
        let original = LibrarySortReadback { nonsteam: Some(1), ..Default::default() };
        assert!(prefs.set_bp_library_sort_readback(owner, original));
        assert!(prefs.set_bp_library_view_sort(owner, key.into(), 3));
        prefs.save_library_sort_transaction(Some(owner), |p, id| {
            let saved: Prefs = serde_json::from_str(&serde_json::to_string(p).unwrap()).unwrap();
            Some(saved.library_sort_snapshot(id))
        });
        assert!(prefs.set_bp_library_view_sort(other, key.into(), 2));
        prefs.save_library_sort_transaction(Some(other), |p, id| Some(p.library_sort_snapshot(id)));
        let first = prefs.library_sort_snapshot(owner);
        let second = prefs.library_sort_snapshot(other);
        assert!(prefs.set_bp_library_sort_readback(owner, LibrarySortReadback { nonsteam: Some(2), ..Default::default() }));
        assert!(prefs.set_bp_library_view_sort(owner, key.into(), 8));
        assert!(prefs.set_bp_library_view_sort(owner, "fixture/another".into(), 1));
        assert!(prefs.set_bp_library_view_sort(other, key.into(), 6));
        let mut writes = 0;
        prefs.save_library_sort_transaction(Some(owner), |p, id| {
            assert_eq!(id, owner);
            assert_eq!(p.library_sort_snapshot(other), second);
            writes += 1;
            if writes == 1 {
                assert_ne!(p.library_sort_snapshot(id), first);
                None
            } else {
                assert_eq!(p.library_sort_snapshot(id), first);
                Some(p.library_sort_snapshot(id))
            }
        });
        assert_eq!(writes, 2);
        assert_eq!(prefs.library_sort_snapshot(owner), first);
        assert_eq!(prefs.library_sort_snapshot(other), second);
        assert!(prefs.bp_library_sort_pending.is_empty());
        assert!(prefs.set_bp_library_view_sort(owner, key.into(), 6));
        prefs.save_library_sort_transaction(Some(other), |_, _| panic!("stale owner must not write"));
        assert_eq!(prefs.library_sort_snapshot(owner), first);
    }

    fn m34d_library_sort_scope(owner: u64, view: super::LibrarySortUiView) -> super::LibrarySortUiScope {
        super::LibrarySortUiScope {
            owner,
            login: 8,
            connection: Some(12),
            visit: 16,
            epoch: 21,
            view,
        }
    }

    // In-memory eframe adapter exercises the serialization/storage boundary,
    // including a stale retained value and a missing rollback readback.
    #[test]
    fn m34d_library_sort_storage_outcomes_revert_and_report_once() {
        use super::{LibrarySortSaveFailure as Failure, LibrarySortUiView as View};
        use std::cell::Cell;

        #[derive(Clone, Copy)]
        enum Behavior {
            Accept,
            Retain,
            Unreadable,
        }
        struct FixtureStorage {
            actions: std::collections::VecDeque<Behavior>,
            stored: Option<String>,
            readable: Cell<bool>,
            writes: usize,
        }
        impl eframe::Storage for FixtureStorage {
            fn get_string(&self, key: &str) -> Option<String> {
                assert_eq!(key, "prefs");
                self.readable.get().then(|| self.stored.clone()).flatten()
            }
            fn set_string(&mut self, key: &str, value: String) {
                assert_eq!(key, "prefs");
                self.writes += 1;
                match self.actions.pop_front().expect("unexpected write") {
                    Behavior::Accept => {
                        self.stored = Some(value);
                        self.readable.set(true);
                    }
                    Behavior::Retain => self.readable.set(true),
                    Behavior::Unreadable => self.readable.set(false),
                }
            }
            fn remove_string(&mut self, _key: &str) {
                panic!("sort must not remove storage");
            }
            fn flush(&mut self) {
                panic!("sort does not own a disk flush");
            }
        }

        use Behavior::{Accept, Retain, Unreadable};
        let key = "fixture/view";
        let other_key = "fixture/other";
        let (who, other) = (1001, 1002);
        let scope = m34d_library_sort_scope(who, View::Steam(key.into()));
        for (script, failure, expected_mode) in [
            (vec![Accept], None, 8),
            (vec![Retain, Accept], Some(Failure::Rejected), 3),
            (vec![Unreadable, Accept], Some(Failure::ReadUnavailable), 3),
            (vec![Unreadable, Unreadable], Some(Failure::RollbackUnavailable), 3),
        ] {
            let mut prefs = Prefs::default();
            let mut storage = FixtureStorage {
                actions: [Accept, Accept].into(),
                stored: None,
                readable: Cell::new(true),
                writes: 0,
            };
            let save = |p: &mut Prefs, owner, storage: &mut FixtureStorage| {
                p.save_library_sort_transaction(Some(owner), |snapshot, id| {
                    eframe::set_value(storage, "prefs", snapshot);
                    eframe::get_value::<Prefs>(storage, "prefs").map(|saved| saved.library_sort_snapshot(id))
                });
            };
            assert!(prefs.set_bp_library_view_sort(other, key.into(), 2));
            save(&mut prefs, other, &mut storage);
            assert!(prefs.set_bp_library_view_sort(who, key.into(), 3));
            assert!(prefs.set_bp_library_view_sort(who, other_key.into(), 5));
            save(&mut prefs, who, &mut storage);

            let starting_writes = storage.writes;
            assert!(!prefs.set_bp_library_view_sort(who, key.into(), 3));
            save(&mut prefs, who, &mut storage);
            assert_eq!(storage.writes, starting_writes);
            assert_eq!(prefs.library_sort_save_feedback(Some(&scope), true), None);
            let expected_total = storage.writes + script.len();
            storage.actions = script.into();
            assert!(prefs.set_bp_library_view_sort(who, key.into(), 8));
            prefs.admit_library_sort_intent(scope.clone());
            assert_eq!(prefs.library_sort_save_feedback(Some(&scope), true), None);
            save(&mut prefs, who, &mut storage);
            assert_eq!(storage.writes, expected_total);
            assert_eq!(prefs.bp_library_view_sort(who, key), Some(expected_mode));
            assert_eq!(prefs.bp_library_view_sort(who, other_key), Some(5));
            assert_eq!(prefs.bp_library_view_sort(other, key), Some(2));
            assert_eq!(prefs.library_sort_save_feedback(Some(&scope), false), None);
            assert_eq!(prefs.library_sort_save_feedback(Some(&scope), true), failure);
            assert_eq!(prefs.library_sort_save_feedback(Some(&scope), true), None);
            save(&mut prefs, who, &mut storage);
            assert_eq!(storage.writes, expected_total);
        }
    }

    #[test]
    fn m34d_library_sort_feedback_rejects_changed_scope_and_replaced_intents() {
        use super::{LibrarySortSaveFailure as Failure, LibrarySortUiView as View};

        fn reject(prefs: &mut Prefs, owner: u64) {
            let mut writes = 0;
            prefs.save_library_sort_transaction(Some(owner), |p, id| {
                writes += 1;
                (writes == 2).then(|| p.library_sort_snapshot(id))
            });
            assert_eq!(writes, 2);
        }

        let key = "fixture/view";
        let who = 1001;
        let exact = m34d_library_sort_scope(who, View::Steam(key.into()));
        let changed = [
            None,
            Some(super::LibrarySortUiScope { owner: 1002, ..exact.clone() }),
            Some(super::LibrarySortUiScope { login: 9, ..exact.clone() }),
            Some(super::LibrarySortUiScope { connection: None, ..exact.clone() }),
            Some(super::LibrarySortUiScope { visit: 17, ..exact.clone() }),
            Some(super::LibrarySortUiScope { epoch: 22, ..exact.clone() }),
            Some(super::LibrarySortUiScope { view: View::Steam("fixture/another".into()), ..exact.clone() }),
            Some(super::LibrarySortUiScope { view: View::NonSteam, ..exact.clone() }),
            Some(super::LibrarySortUiScope { view: View::Collections, ..exact.clone() }),
        ];
        for current in &changed {
            for change_before_save in [true, false] {
                let mut prefs = Prefs::default();
                assert!(prefs.set_bp_library_view_sort(who, key.into(), 8));
                prefs.admit_library_sort_intent(exact.clone());
                if change_before_save {
                    assert_eq!(prefs.library_sort_save_feedback(current.as_ref(), false), None);
                }
                reject(&mut prefs, who);
                if !change_before_save {
                    assert_eq!(prefs.library_sort_save_feedback(current.as_ref(), true), None);
                }
                assert_eq!(prefs.library_sort_save_feedback(Some(&exact), true), None);
                assert_eq!(prefs.bp_library_view_sort(who, key), None);
            }
        }

        let mut prefs = Prefs::default();
        assert!(prefs.set_bp_library_view_sort(who, key.into(), 8));
        prefs.admit_library_sort_intent(exact.clone());
        reject(&mut prefs, who);
        let earlier = prefs.bp_library_sort_intent_generation;
        assert!(prefs.set_bp_library_view_sort(who, key.into(), 3));
        prefs.admit_library_sort_intent(exact.clone());
        assert_ne!(prefs.bp_library_sort_intent_generation, earlier);
        assert_eq!(prefs.library_sort_save_feedback(Some(&exact), true), None);
        reject(&mut prefs, who);
        assert_eq!(prefs.library_sort_save_feedback(Some(&exact), true), Some(Failure::ReadUnavailable));
        assert_eq!(prefs.library_sort_save_feedback(Some(&exact), true), None);
    }

    #[test]
    fn w50_library_sort_aliases_roundtrip_and_sanitize_old_or_invalid_preferences() {
        use crate::builtin::settings::AppFlags;
        let mut prefs = Prefs::default();
        assert!(prefs.set_bp_library_sort_as(1001, 12, "First"));
        assert!(prefs.set_bp_library_sort_as(1002, 12, "Second"));
        // Execute the actual ARM Prefs save-snapshot path against a pure
        // in-memory fixture; no real profile or storage is opened.
        #[derive(Default)]
        struct PrivateStorage(std::collections::BTreeMap<String, String>);
        impl eframe::Storage for PrivateStorage {
            fn get_string(&self, key: &str) -> Option<String> { self.0.get(key).cloned() }
            fn set_string(&mut self, key: &str, value: String) { self.0.insert(key.to_owned(), value); }
            fn remove_string(&mut self, key: &str) { self.0.remove(key); }
            fn flush(&mut self) {}
        }
        let mut storage = PrivateStorage::default();
        prefs.with_save_snapshot(AppFlags::default(), true, |p| eframe::set_value(&mut storage, "prefs", p));
        let saved = storage.0.get("prefs").unwrap();
        assert!(!saved.contains("bp_library_sort_revisions"));
        assert!(!saved.contains("bp_library_sort_demo"));
        let mut restored: Prefs = eframe::get_value(&storage, "prefs").unwrap();
        assert_eq!(restored.bp_library_sort_as(1001, 12), Some("First"));
        assert_eq!(restored.bp_library_sort_as(1002, 12), Some("Second"));
        assert_eq!(restored.bp_library_sort_revision(1001), 0);
        assert!(restored.set_bp_library_sort_as(1001, 12, "Third"));
        assert_eq!(restored.bp_library_sort_revision(1001), 1);
        let malformed = serde_json::json!({
            "bp_library_sort_names_by_owner": {
                "0": {"12": "zero owner"},
                "1001": {"0": "zero app", "12": "  Valid  ", "13": " ", "14": "a\nb", "15": "x".repeat(128)},
                "1002": {"1": ""}
            }
        });
        let sanitized: Prefs = serde_json::from_value(malformed).unwrap();
        assert_eq!(sanitized.bp_library_sort_names(0), None);
        assert_eq!(sanitized.bp_library_sort_names(1002), None);
        assert_eq!(sanitized.bp_library_sort_names(1001).unwrap().len(), 1);
        assert_eq!(sanitized.bp_library_sort_as(1001, 12), Some("Valid"));
        let old: Prefs = serde_json::from_str(r#"{"zoom":1.25}"#).unwrap();
        assert_eq!(old.zoom, 1.25);
        assert_eq!(old.bp_library_sort_names(1001), None);
    }

    #[derive(Default)]
    struct ShotPrefMemoryStorage {
        strings: std::collections::BTreeMap<String, String>,
        reject: bool,
    }
    impl eframe::Storage for ShotPrefMemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> { self.strings.get(key).cloned() }
        fn set_string(&mut self, key: &str, value: String) {
            if !self.reject { self.strings.insert(key.into(), value); }
        }
        fn remove_string(&mut self, key: &str) { self.strings.remove(key); }
        fn flush(&mut self) {}
    }
    #[test]
    fn w50_menu_chords_owner_local_readback_and_failure_rollback() {
        use crate::bigpicture::input::menu_chords::{MenuChords, Which};
        let mut prefs = Prefs::default();
        let a = ScreenshotUiScope::synthetic(101, 12, Some(13));
        let b = ScreenshotUiScope::synthetic(102, 12, Some(13));
        let later = ScreenshotUiScope::synthetic(101, 14, Some(15));
        let original = MenuChords::default();
        let unbound = original.replaced(Which::Guide, None).unwrap();
        assert!(prefs.request_menu_chords(a, prefs.menu_chord_view(Some(a)), unbound.clone()));
        assert_eq!(prefs.menu_chord_view(Some(a)).pair, original); // pending is not committed
        let mut storage = ShotPrefMemoryStorage::default();
        prefs.save_menu_chords_transaction(Some(a), |p, owner, verify| {
            eframe::set_value(&mut storage,"prefs",p);
            verify.then(|| eframe::get_value::<Prefs>(&storage,"prefs")).flatten()
                .and_then(|saved| saved.bp_menu_chords.get(&owner).cloned())
        });
        assert_eq!(prefs.menu_chord_view(Some(a)).pair, unbound);
        let restored = eframe::get_value::<Prefs>(&storage,"prefs").unwrap();
        assert_eq!(restored.menu_chord_view(Some(a)).pair,unbound);
        assert_eq!(restored.menu_chord_view(Some(b)).pair,original);
        assert_eq!(prefs.menu_chord_view(Some(b)).pair, original);
        assert!(prefs.request_menu_chords(a, prefs.menu_chord_view(Some(a)), original.clone()));
        prefs.save_menu_chords_transaction(Some(later), |_,_,_| panic!("stale write"));
        assert_eq!(prefs.menu_chord_view(Some(later)).pair,unbound);
        assert!(prefs.request_menu_chords(later,prefs.menu_chord_view(Some(later)),original.clone()));
        storage.reject=true;
        prefs.save_menu_chords_transaction(Some(later), |p,owner,verify| {
            eframe::set_value(&mut storage,"prefs",p);
            verify.then(|| eframe::get_value::<Prefs>(&storage,"prefs")).flatten()
                .and_then(|saved| saved.bp_menu_chords.get(&owner).cloned())
        });
        let failed=prefs.menu_chord_view(Some(later));
        assert_eq!(failed.pair,unbound);
        assert!(failed.failed && !failed.pending);
        assert_eq!(prefs.menu_chord_view(Some(b)).pair,original);
    }

    #[test]
    fn m45s_failed_binding_survives_same_pair_and_retry_until_verified() {
        use crate::bigpicture::input::menu_chords::{MenuChords, Which};
        let a = ScreenshotUiScope::synthetic(101, 4, Some(1));
        let b = ScreenshotUiScope::synthetic(202, 4, Some(2));
        let original = MenuChords::default();
        let next = original.replaced(Which::Guide, None).unwrap();
        let mut prefs = Prefs::default();
        let mut storage = ShotPrefMemoryStorage::default();
        // The callback is the actual snapshot/write/readback boundary; a
        // rejected edit may also write one rollback, but a no-op never calls it.
        let mut save = |prefs: &mut Prefs, scope: ScreenshotUiScope, reject, skew| {
            storage.reject = reject;
            let mut calls = 0;
            prefs.save_menu_chords_transaction(Some(scope), |p, owner, verify| {
                calls += 1;
                eframe::set_value(&mut storage, "prefs", p);
                let saved = verify.then(|| eframe::get_value::<Prefs>(&storage, "prefs")).flatten()
                    .and_then(|saved| saved.bp_menu_chords.get(&owner).cloned());
                if verify && skew { Some(original.clone()) } else { saved }
            });
            calls
        };
        for (scope, reject, skew) in [(a, true, false), (b, false, true)] {
            assert!(!prefs.menu_chord_view(Some(scope)).failed);
            assert!(prefs.request_menu_chords(scope, prefs.menu_chord_view(Some(scope)), next.clone()));
            assert_eq!(save(&mut prefs, scope, reject, skew), 2);
            let failed = prefs.menu_chord_view(Some(scope));
            assert!(failed.failed && !failed.pending);
            assert_eq!(failed.pair, original);
        }
        for scope in [b, a, a, b] {
            let view = prefs.menu_chord_view(Some(scope));
            assert!(prefs.request_menu_chords(scope, view.clone(), original.clone()));
            assert_eq!(prefs.menu_chord_view(Some(scope)), view);
            assert_eq!(save(&mut prefs, scope, false, false), 0);
        }
        let stale = ScreenshotUiScope::synthetic(a.owner, 5, Some(1));
        assert!(!prefs.menu_chord_view(Some(stale)).failed);
        let retry = |p: &mut Prefs| {
            assert!(p.request_menu_chords(a, p.menu_chord_view(Some(a)), next.clone()));
            let pending = p.menu_chord_view(Some(a));
            assert!(pending.pending && pending.failed);
        };
        retry(&mut prefs);
        assert_eq!(save(&mut prefs, a, false, true), 2);
        assert!(prefs.menu_chord_view(Some(a)).failed);
        retry(&mut prefs);
        assert_eq!(save(&mut prefs, a, false, false), 1);
        let good = prefs.menu_chord_view(Some(a));
        assert_eq!(good.pair, next);
        assert!(!good.failed && !good.pending);
        assert!(prefs.menu_chord_view(Some(b)).failed);
    }

    fn shot_pref_save(prefs: &mut Prefs, storage: &mut ShotPrefMemoryStorage,
        scope: Option<ScreenshotUiScope>) {
        prefs.save_screenshot_ui_transaction(scope, |snapshot, verify| {
            eframe::set_value(storage, "prefs", snapshot);
            if verify {
                eframe::get_value::<Prefs>(storage, "prefs").map(|saved|
                    (saved.bp_screenshot_include_ui, saved.bp_screenshot_include_ui_owner))
            } else { None }
        });
    }
    #[test]
    fn w50_shot_pref_legacy_default_owner_bound_real_save_and_safe_failure() {
        let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
        let a = ScreenshotUiScope::synthetic(1001, 7, Some(9));
        let b = ScreenshotUiScope::synthetic(1002, 8, Some(10));
        assert!(!prefs.bp_screenshot_include_ui);
        assert_eq!(prefs.bp_screenshot_include_ui_owner, 0);
        let invalid: Prefs = serde_json::from_str(r#"{"bp_screenshot_include_ui":true}"#).unwrap();
        assert!(!invalid.screenshot_ui_view(Some(a)).enabled);
        let visible_off = prefs.screenshot_ui_view(Some(a));
        assert!(prefs.request_screenshot_ui(a, visible_off));
        assert!(!prefs.bp_screenshot_include_ui); // never optimistic authorization
        assert_eq!(prefs.screenshot_ui_view(Some(a)).pending, Some(true));
        assert!(!prefs.request_screenshot_ui(a, visible_off)); // old A/receipt
        let mut storage = ShotPrefMemoryStorage::default();
        shot_pref_save(&mut prefs, &mut storage, Some(a));
        assert!(prefs.bp_screenshot_include_ui);
        assert_eq!(prefs.bp_screenshot_include_ui_owner, 1001);
        assert!(!prefs.screenshot_ui_view(Some(b)).enabled);
        let restored: Prefs = eframe::get_value(&storage, "prefs").unwrap();
        assert!(restored.screenshot_ui_view(Some(a)).enabled);
        assert!(!restored.screenshot_ui_view(Some(b)).enabled);
        assert_eq!(restored.screenshot_ui_view(Some(a)).pending, None);
        let visible_on = prefs.screenshot_ui_view(Some(a));
        assert!(prefs.request_screenshot_ui(a, visible_on));
        assert!(!prefs.bp_screenshot_include_ui); // revoke immediately
        assert_eq!(prefs.bp_screenshot_include_ui_owner, 0);
        storage.reject = true;
        shot_pref_save(&mut prefs, &mut storage, Some(a));
        assert!(!prefs.bp_screenshot_include_ui && prefs.screenshot_ui_view(Some(a)).failed);
        assert_eq!(prefs.screenshot_ui_view(Some(a)).retry, Some(false));
        assert_eq!(prefs.bp_screenshot_include_ui_owner, 0);
        // A failed save is not a durable disable claim; next ordinary save
        // persists live safe OFF once the backing storage accepts again.
        storage.reject = false;
        shot_pref_save(&mut prefs, &mut storage, Some(a));
        assert!(!prefs.screenshot_ui_view(Some(a)).failed);
        let restored: Prefs = eframe::get_value(&storage, "prefs").unwrap();
        assert!(!restored.screenshot_ui_view(Some(a)).enabled);
    }

    #[test]
    fn w50_shot_pref_pending_enable_rejects_stale_login_and_explicit_cancel() {
        let mut prefs = Prefs::default();
        let a = ScreenshotUiScope::synthetic(1001, 7, Some(9));
        let stale = ScreenshotUiScope::synthetic(1001, 8, Some(10));
        let mut storage=ShotPrefMemoryStorage::default();
        let off=prefs.screenshot_ui_view(Some(a));
        assert!(prefs.request_screenshot_ui(a,off));
        shot_pref_save(&mut prefs,&mut storage,Some(stale));
        assert!(!prefs.bp_screenshot_include_ui);
        assert_eq!(prefs.bp_screenshot_include_ui_owner,0);
        assert!(!prefs.screenshot_ui_view(Some(stale)).failed);
        let off=prefs.screenshot_ui_view(Some(stale));
        assert!(prefs.request_screenshot_ui(stale,off));
        let pending=prefs.screenshot_ui_view(Some(stale));
        assert_eq!(pending.pending,Some(true));
        assert!(prefs.request_screenshot_ui(stale,pending)); // cancel not enable
        assert_eq!(prefs.screenshot_ui_view(Some(stale)).pending,Some(false));
        shot_pref_save(&mut prefs,&mut storage,Some(stale));
        assert!(!prefs.bp_screenshot_include_ui);
        assert_eq!(prefs.bp_screenshot_include_ui_owner,0);
        let off=prefs.screenshot_ui_view(Some(stale));
        assert!(prefs.request_screenshot_ui(stale,off));
        storage.reject=true;
        shot_pref_save(&mut prefs,&mut storage,Some(stale));
        assert!(!prefs.bp_screenshot_include_ui && prefs.screenshot_ui_view(Some(stale)).failed);
    }

    #[test]
    fn w181_home_store_defaults_on_and_roundtrips_off() {
        let mut prefs: Prefs = serde_json::from_str("{}").unwrap();
        assert!(prefs.bp_home_store_recommendations && Prefs::default().bp_home_store_recommendations);
        assert!(!prefs.bp_manage_screenshots_after_game);
        prefs.bp_manage_screenshots_after_game = true;
        prefs.bp_home_store_recommendations = false;
        let restored: Prefs = serde_json::from_str(&serde_json::to_string(&prefs).unwrap()).unwrap();
        assert!(!restored.bp_home_store_recommendations);
        assert!(restored.bp_manage_screenshots_after_game);
    }

    #[test]
    fn prefs_show_whats_new_defaults_true_and_roundtrips() {
        let legacy: Prefs = serde_json::from_str("{}").unwrap();
        assert!(legacy.show_whats_new);
        assert!(Prefs::default().show_whats_new);

        let mut prefs = Prefs::default();
        prefs.show_whats_new = false;
        let json = serde_json::to_string(&prefs).unwrap();
        let restored: Prefs = serde_json::from_str(&json).unwrap();
        assert!(!restored.show_whats_new);
    }

    #[test]
    fn prefs_small_mode_defaults_false_and_roundtrips() {
        let legacy: Prefs = serde_json::from_str("{}").unwrap();
        assert!(!legacy.small_mode);
        assert!(!Prefs::default().small_mode);

        let mut prefs = Prefs::default();
        prefs.small_mode = true;
        let json = serde_json::to_string(&prefs).unwrap();
        let restored: Prefs = serde_json::from_str(&json).unwrap();
        assert!(restored.small_mode);
    }

    #[test]
    fn state_revision_counters_track_apps_and_player_games_mutations() {
        use client::Event;
        let (mut apps_rev, mut pg_rev) = (0u64, 0u64);

        super::bump_state_revs(&Event::Level(10), 42, &mut apps_rev, &mut pg_rev);
        assert_eq!((apps_rev, pg_rev), (0, 0));

        super::bump_state_revs(&Event::Apps(Vec::new()), 42, &mut apps_rev, &mut pg_rev);
        assert_eq!((apps_rev, pg_rev), (1, 0));
        let coverage=Event::StoreOsCoverage(client::StoreOsCoveragePublication{
            owner:42,epoch:7,generation:2,turn:1,status:client::StoreOsCoverage::Incomplete,resume:None});
        super::bump_state_revs(&coverage,42,&mut apps_rev,&mut pg_rev);
        assert_eq!((apps_rev,pg_rev),(1,0)); // only the Library coverage fingerprint changes


        super::bump_state_revs(
            &Event::PlayerGames { steam_id: 42, result: Ok(Vec::new()) },
            42,
            &mut apps_rev,
            &mut pg_rev,
        );
        assert_eq!((apps_rev, pg_rev), (1, 1));

        // Same-account reconnect preserves catalog; no bump.
        super::bump_state_revs(
            &Event::LoggedIn { steam_id: 42, account: "a".into() },
            42,
            &mut apps_rev,
            &mut pg_rev,
        );
        assert_eq!((apps_rev, pg_rev), (1, 1));

        // Switching accounts resets catalog; bumps both.
        super::bump_state_revs(
            &Event::LoggedIn { steam_id: 99, account: "b".into() },
            42,
            &mut apps_rev,
            &mut pg_rev,
        );
        assert_eq!((apps_rev, pg_rev), (2, 2));

        // Full state resets bump both counters.
        super::bump_state_revs(&Event::LoggedOut { reason: "bye".into() }, 99, &mut apps_rev, &mut pg_rev);
        assert_eq!((apps_rev, pg_rev), (3, 3));
        super::bump_state_revs(&Event::LoginFailed("err".into()), 0, &mut apps_rev, &mut pg_rev);
        assert_eq!((apps_rev, pg_rev), (4, 4));
        super::bump_state_revs(
            &Event::ConnectionError { account: "a".into(), message: "net".into(), offline_ready: false },
            0,
            &mut apps_rev,
            &mut pg_rev,
        );
        assert_eq!((apps_rev, pg_rev), (5, 5));
    }

    #[test]
    fn pending_size_spin_skips_fullscreen_and_odin_sessions() {
        assert!(!super::skip_pending_size_spin(false, false, false));
        assert!(super::skip_pending_size_spin(true, false, false));
        assert!(super::skip_pending_size_spin(false, true, false));
        assert!(super::skip_pending_size_spin(false, false, true));
    }
}

#[cfg(test)]
mod memory_trim_tests {
    use super::finish_memory_trim;

    #[test]
    fn trim_is_due_only_after_a_completed_frame() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut pending_memory_trim = 0;
        assert!(!finish_memory_trim(&ctx, &mut pending_memory_trim));

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            crate::chrome::minimize(ui.ctx());
            assert_eq!(pending_memory_trim, 0);
        });
        textures.finish(&mut output);
        assert!(finish_memory_trim(&ctx, &mut pending_memory_trim));
        assert!(!finish_memory_trim(&ctx, &mut pending_memory_trim));

        // Hide-to-tray queues the countdown directly on the app.
        pending_memory_trim = 1;
        assert!(finish_memory_trim(&ctx, &mut pending_memory_trim));
        assert!(!finish_memory_trim(&ctx, &mut pending_memory_trim));
    }

    #[test]
    fn exit_confirmation_detects_active_or_queued_downloads_and_prefers_cancel() {
        let mut state = client::State::default();
        assert!(!super::has_active_downloads(&state));

        state.downloads.insert(
            10,
            model::DownloadStatus {
                app_id: 10,
                phase: model::DownloadPhase::Done,
                ..Default::default()
            },
        );
        state.downloads.insert(
            11,
            model::DownloadStatus {
                app_id: 11,
                phase: model::DownloadPhase::Failed,
                ..Default::default()
            },
        );
        assert!(!super::has_active_downloads(&state));

        state.download_queue.push(20);
        assert!(super::has_active_downloads(&state));
        state.download_queue.clear();

        state.downloads.insert(
            30,
            model::DownloadStatus {
                app_id: 30,
                phase: model::DownloadPhase::Downloading,
                paused: true,
                ..Default::default()
            },
        );
        assert!(super::has_active_downloads(&state));

        assert_eq!(super::resolve_exit_dialog(true, false, false, true), super::ExitDialogAction::Cancel);
        assert_eq!(super::resolve_exit_dialog(false, true, false, true), super::ExitDialogAction::Cancel);
        assert_eq!(super::resolve_exit_dialog(false, false, true, false), super::ExitDialogAction::HideToTray);
        assert_eq!(super::resolve_exit_dialog(false, false, false, true), super::ExitDialogAction::Exit);
        assert_eq!(super::resolve_exit_dialog(false, false, false, false), super::ExitDialogAction::KeepOpen);
    }

    #[test]
    fn queued_download_exit_consumes_escape_or_b_over_armed_a_without_replay() {
        use super::{begin_exit_request, ExitDialogAction, ExitDialogFocus};
        use crate::bigpicture::{focus::Dir, input::Press};

        for (escape_key, target) in [
            (true, ExitDialogFocus::HideToTray),
            (true, ExitDialogFocus::ExitAnyway),
            (false, ExitDialogFocus::HideToTray),
            (false, ExitDialogFocus::ExitAnyway),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut state = client::State::default();
            state.download_queue.push(20);
            let mut exiting = false;
            let mut dialog = None;
            let mut queue = vec![Press::Move(Dir::Right), Press::A];
            if target == ExitDialogFocus::ExitAnyway {
                queue.push(Press::Move(Dir::Down));
            }

            let mut opening = ctx.run_ui(egui::RawInput::default(), |ui| {
                let d = dialog.insert(begin_exit_request(&state, ui.ctx(), &mut exiting).unwrap());
                assert_eq!(d.focus, ExitDialogFocus::Stay);
                let input = d.read_frame(ui.ctx(), Some(&mut queue));
                assert_eq!(d.focus, target);
                assert_eq!(input.action(d.focus, false, false, false), ExitDialogAction::KeepOpen);
                assert!(queue.is_empty());
            });
            textures.finish(&mut opening);
            let mut raw = egui::RawInput::default();
            queue.push(Press::A);
            if escape_key {
                raw.events.push(egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: true,
                    repeat: false, modifiers: egui::Modifiers::NONE,
                });
            } else {
                queue.push(Press::B);
            }
            let mut armed = ctx.run_ui(raw, |ui| {
                let d = dialog.as_mut().unwrap();
                let input = d.read_frame(ui.ctx(), Some(&mut queue));
                assert!(input.confirm, "A must be armed for this conflict");
                assert_eq!(input.action(d.focus, false, false, false), ExitDialogAction::Cancel);
                assert!(queue.is_empty());
                // A second consumer in this frame must see neither back nor confirm.
                let replay = d.read_frame(ui.ctx(), Some(&mut queue));
                assert_eq!(replay.action(d.focus, false, false, false), ExitDialogAction::KeepOpen);
            });
            textures.finish(&mut armed);
            assert!(!exiting);
            for output in [opening, armed] {
                assert!(!output.viewport_output.values().any(|v| v.commands.iter().any(|cmd|
                    matches!(cmd, egui::ViewportCommand::Close | egui::ViewportCommand::Visible(false)
                        | egui::ViewportCommand::Minimized(true))
                )));
            }
        }
    }

    #[test]
    fn exit_dialog_gamepad_focus_defaults_to_stay_and_cancel_always_wins() {
        let focus = super::ExitDialogFocus::default();
        assert_eq!(focus, super::ExitDialogFocus::Stay);
        assert_eq!(focus.to_action(), super::ExitDialogAction::Cancel);

        // Moving left/up clamps at Stay (non-destructive default).
        assert_eq!(focus.step(-1), super::ExitDialogFocus::Stay);
        // Stepping down/right moves Stay -> HideToTray -> ExitAnyway and clamps.
        let tray = focus.step(1);
        assert_eq!(tray, super::ExitDialogFocus::HideToTray);
        assert_eq!(tray.to_action(), super::ExitDialogAction::HideToTray);
        let exit = tray.step(1);
        assert_eq!(exit, super::ExitDialogFocus::ExitAnyway);
        assert_eq!(exit.to_action(), super::ExitDialogAction::Exit);
        assert_eq!(exit.step(1), super::ExitDialogFocus::ExitAnyway);
        assert_eq!(exit.step(-2), super::ExitDialogFocus::Stay);

        // B / Escape always cancels even if ExitAnyway was focused & confirmed on the same frame.
        assert_eq!(
            super::resolve_exit_dialog_with_focus(true, false, false, false, Some(super::ExitDialogAction::Exit)),
            super::ExitDialogAction::Cancel,
        );
        // Confirming default focus stays in Aurora (never aborts downloads).
        assert_eq!(
            super::resolve_exit_dialog_with_focus(false, false, false, false, Some(focus.to_action())),
            super::ExitDialogAction::Cancel,
        );
        // Explicit focused confirmation activates the focused action.
        assert_eq!(
            super::resolve_exit_dialog_with_focus(false, false, false, false, Some(exit.to_action())),
            super::ExitDialogAction::Exit,
        );
    }

    #[test]
    fn m29d_exit_continuity_copy_distinguishes_persisted_frozen_and_unknown() {
        use client::download::ExitDownloadContinuity as C;
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            let (ord_body, ord_note) = super::exit_download_copy(C::PersistedOrdinary, "Hades", lang);
            let (pend_body, pend_note) = super::exit_download_copy(C::FrozenReviewPending, "Hades", lang);
            let (acc_body, acc_note) = super::exit_download_copy(C::FrozenAccepted, "Hades", lang);
            let (unk_body, unk_note) = super::exit_download_copy(C::Unknown, "Hades", lang);

            assert!(ord_body.contains("Hades") && pend_body.contains("Hades")
                && acc_body.contains("Hades") && unk_body.contains("Hades"));
            // All four continuity projections must produce distinct explanations.
            let bodies = [&ord_body, &pend_body, &acc_body, &unk_body];
            for i in 0..bodies.len() {
                for j in (i + 1)..bodies.len() {
                    assert_ne!(bodies[i], bodies[j], "continuity copy collided for {lang:?}");
                }
            }
            // Only PersistedOrdinary may promise resume on next launch.
            for (body, note) in [(&pend_body, &pend_note), (&acc_body, &acc_note), (&unk_body, &unk_note)] {
                assert_ne!(body, &ord_body);
                assert_ne!(note, &ord_note);
            }
            if lang == i18n::Lang::English {
                assert!(ord_body.contains("continues the next time"));
                assert!(pend_body.contains("will not resume") && pend_body.contains("not been accepted"));
                assert!(acc_body.contains("not saved to the resume queue") && acc_body.contains("will not resume"));
                assert!(unk_body.contains("cannot confirm") && unk_note.contains("not confirmed"));
            } else {
                assert!(ord_body.contains("将继续下载"));
                assert!(pend_body.contains("尚未接受") && pend_body.contains("不会恢复"));
                assert!(acc_body.contains("已接受") && acc_body.contains("不会恢复"));
                assert!(unk_body.contains("无法确认"));
            }
        }
    }

    #[test]
    fn m29d_exit_dialog_job_swap_requires_re_review_while_background_keep_still_works() {
        use super::{ExitConfirmState, ExitDialogAction, ExitDialogFocus, ExitDownloadReview};
        use crate::bigpicture::{focus::Dir, input::Press};

        let ctx = egui::Context::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 77;
        state.launch_epoch = 3;
        state.downloads.insert(
            10,
            model::DownloadStatus {
                app_id: 10,
                phase: model::DownloadPhase::Downloading,
                ..Default::default()
            },
        );
        let mut dialog = ExitConfirmState::opened(&state);
        let mut queue = vec![Press::Move(Dir::Down), Press::Move(Dir::Down)];

        // Frame 0: open dialog and move focus onto ExitAnyway.
        let mut out0 = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(!dialog.sync_review(ExitDownloadReview::capture(&state), ui.ctx().cumulative_frame_nr()));
            let _ = dialog.read_frame(ui.ctx(), Some(&mut queue));
            assert_eq!(dialog.focus, ExitDialogFocus::ExitAnyway);
        });
        crate::test_textures::finish_frame(&ctx, &mut out0);

        // Between frames: job swaps to a different app/job!
        state.downloads.remove(&10);
        state.downloads.insert(
            20,
            model::DownloadStatus {
                app_id: 20,
                phase: model::DownloadPhase::Preparing,
                ..Default::default()
            },
        );

        // Frame 1: user attempts to confirm ExitAnyway (A or click) after job swap.
        // Must reset focus to Stay, disarm Exit on this frame, and flag re-review.
        queue.push(Press::A);
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            let changed = dialog.sync_review(ExitDownloadReview::capture(&state), frame);
            assert!(changed);
            assert_eq!(dialog.focus, ExitDialogFocus::Stay);
            assert!(dialog.re_review_notice);
            let input = dialog.read_frame(ui.ctx(), Some(&mut queue));
            assert!(!input.confirm, "re-review frame must disarm A/Enter");
            // Compare alternative actions for the same frame without rereading input.
            assert_eq!(
                input.clone().action(dialog.focus, false, false, !changed),
                ExitDialogAction::KeepOpen
            );
            // Keeping Aurora in background/tray still works without blocking.
            assert_eq!(
                input.clone().action(dialog.focus, false, true, false),
                ExitDialogAction::HideToTray
            );
            // Staying in Aurora also still works.
            assert_eq!(
                input.action(dialog.focus, true, false, false),
                ExitDialogAction::Cancel
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out1);

        // Frame 2: after seeing the updated copy for job 20, user explicitly re-selects ExitAnyway.
        queue.extend([Press::Move(Dir::Down), Press::Move(Dir::Down), Press::A]);
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            let changed = dialog.sync_review(ExitDownloadReview::capture(&state), frame);
            assert!(!changed);
            let input = dialog.read_frame(ui.ctx(), Some(&mut queue));
            assert_eq!(dialog.focus, ExitDialogFocus::ExitAnyway);
            assert!(input.confirm);
            assert_eq!(
                input.action(dialog.focus, false, false, false),
                ExitDialogAction::Exit
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out2);
    }
}

#[cfg(test)]
mod web_fallback_tests {
    use super::{WebFailureKind, WebFallbackBanner, classify_web_failure};

    #[test]
    fn a06_05_web_helper_and_request_failures_fall_back_to_local_library_without_blocking() {
        for raw in [
            "ERROR SPAWN",
            "ERROR WEBKIT",
            "ERROR DISPLAY",
            "ERROR RENDERER",
            "ERROR STARTUP",
            "aurora-html-helper: WebKit2GTK / GTK3 not available",
            "http: connection timed out",
        ] {
            let banner = WebFallbackBanner::from_error(raw).expect("expected web fallback banner");
            assert!(!banner.blocks_local_library(), "banner must never block local library");
            assert_eq!(WebFallbackBanner::fallback_page("store"), Some("library"));
            assert_eq!(WebFallbackBanner::fallback_page("community"), Some("library"));
            assert_eq!(WebFallbackBanner::fallback_page("profile"), Some("library"));
            assert_eq!(WebFallbackBanner::fallback_page("library"), None);
            assert_eq!(WebFallbackBanner::fallback_page("downloads"), None);
            assert_eq!(WebFallbackBanner::fallback_page("settings"), None);
        }
    }

    #[test]
    fn a06_07_web_component_failures_surface_clear_chinese_reason_prompts() {
        let cases = [
            ("ERROR SPAWN", WebFailureKind::HelperMissing, "aurora-html-helper"),
            ("ERROR WEBKIT", WebFailureKind::WebKitUnavailable, "WebKitGTK"),
            ("ERROR DISPLAY", WebFailureKind::DisplayUnavailable, "图形显示"),
            ("ERROR RENDERER", WebFailureKind::RendererCrashed, "网页子进程"),
            ("ERROR STARTUP", WebFailureKind::StartupFailed, "初始化"),
        ];
        for (code, expected_kind, expected_snippet) in cases {
            assert_eq!(classify_web_failure(code), Some(expected_kind.clone()));
            let banner = WebFallbackBanner::from_error(code).unwrap();
            assert_eq!(banner.kind, expected_kind);
            assert!(banner.title.contains("网页"), "title should be clear Chinese: {}", banner.title);
            assert!(
                banner.detail.contains(expected_snippet) && banner.detail.contains("本地游戏库"),
                "detail should explain reason and local library fallback: {}",
                banner.detail
            );
        }

        // Request failures include the sanitized reason without leaking tokens.
        let req = WebFallbackBanner::from_error("http: 503 Service Unavailable refresh_token=secretTok99").unwrap();
        assert!(matches!(req.kind, WebFailureKind::RequestFailed(_)));
        assert!(req.title.contains("网页请求失败"));
        assert!(req.detail.contains("503 Service Unavailable"));
        assert!(req.detail.contains("本地游戏库"));
        assert!(!req.detail.contains("secretTok99"));
        assert!(req.detail.contains("[REDACTED]"));
    }
}

#[cfg(test)]
mod w21_root_notice_tests {
    use super::*;

    fn scope(frame: u64) -> RootNoticeScope {
        RootNoticeScope { owner: 41, login: 7, viewport: egui::ViewportId::ROOT, frame }
    }

    #[test]
    fn w21_countdown_preempts_and_defers_both_pointer_and_pad_cancellation_frames() {
        use crate::bigpicture::input::Press;
        use crate::bigpicture::system::display_ergonomics::BatteryGuard;
        use std::time::{Duration, Instant};
        let t0 = Instant::now(); // An explicitly advanced fake clock only.
        let mut pending = WebFallbackBanner::from_error("ERROR DISPLAY");
        let original = pending.clone();
        for pads in [vec![Press::A], vec![Press::B], vec![], vec![Press::A, Press::B]] {
            let mut gate = RootNoticeGate::default();
            assert_eq!(gate.select(scope(9), None, pending.is_some()), RootNotice::Web { armed: false });
            gate.web_frame = Some((scope(9), false));
            assert_eq!(gate.select(scope(10), None, true), RootNotice::Web { armed: true });
            let mut guard = BatteryGuard::default();
            let _ = guard.update(t0, Some(5), true);
            let _ = guard.update(t0, Some(5), true);
            let mut secs = guard.countdown_remaining_secs(t0 + Duration::from_secs(3));
            assert_eq!(gate.select(scope(11), secs, true), RootNotice::Critical(12));
            // The logic-stage claim also protects a cancel before paint.
            gate.claim_critical(scope(12));
            let escape = pads.is_empty();
            let mut queue = pads;
            assert!(consume_critical_cancel(&mut guard, &mut secs, &mut queue, || escape));
            assert!(queue.is_empty());
            assert_eq!(gate.select(scope(12), secs, true), RootNotice::Deferred);
            assert_eq!(gate.select(scope(12), secs, true), RootNotice::Deferred);
            assert_eq!(gate.select(scope(13), secs, true), RootNotice::Web { armed: false });
            gate.web_frame = Some((scope(13), false));
            assert_eq!(gate.select(scope(13), secs, true), RootNotice::Web { armed: false });
            assert_eq!(gate.select(scope(14), secs, true), RootNotice::Web { armed: true });
            assert_eq!(pending, original);
        }

        let mut gate = RootNoticeGate::default();
        assert_eq!(gate.select(scope(20), Some(3), true), RootNotice::Critical(3));
        // Pointer cancel or telemetry invalidation after the frame claims input.
        assert_eq!(gate.select(scope(20), None, true), RootNotice::Deferred);
        pending = None; // Existing owner teardown or dismiss, not a deferred replay.
        assert_eq!(gate.select(scope(21), None, pending.is_some()), RootNotice::Empty);
    }

    #[test]
    fn w21_web_hit_arming_cannot_cross_lost_owner_viewport_or_paint() {
        let mut gate = RootNoticeGate::default();
        gate.web_frame = Some((scope(8), true));
        assert_eq!(gate.select(scope(9), None, true), RootNotice::Web { armed: true });
        for stale in [
            RootNoticeScope { owner: 42, ..scope(9) },
            RootNoticeScope { login: 8, ..scope(9) },
            RootNoticeScope { viewport: egui::ViewportId::from_hash_of("secondary"), ..scope(9) },
            scope(10),
        ] {
            assert_eq!(gate.select(stale, None, true), RootNotice::Web { armed: false });
        }
        assert_eq!(gate.select(scope(9), None, false), RootNotice::Empty);
        assert_eq!(gate.select(scope(10), None, true), RootNotice::Web { armed: false });
    }

    #[test]
    fn w21_real_web_panel_bounds_and_two_distinct_buttons_fit_short_and_long_text() {
        let theme = Theme::default();
        for scale in [1.0, 1.25, 1.5, 1.42] {
            for pixels in [340.0, 850.0] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let vp = egui::Rect::from_min_size(egui::pos2(18.0, 11.0), egui::vec2(pixels / scale, 620.0 / scale));
                let mut short = WebFallbackBanner::from_error("ERROR DISPLAY").unwrap();
                short.detail = "Offline".into();
                let mut long = short.clone();
                long.title = "Long translated network failure title on a narrow launcher".into();
                long.detail = "Temporary offline message. ".repeat(10);
                let mut sizes = Vec::new();
                for banner in [&short, &long] {
                    let mut measured = None;
                    for _ in 0..3 {
                        let mut input = egui::RawInput { screen_rect: Some(vp), ..Default::default() };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                        let mut out = ctx.run_ui(input, |ui| {
                            let (buttons, rect) = show_root_web_notice(ui.ctx(), scope(4), &theme, banner, false);
                            if let Some(rect) = rect {
                                let library = buttons.library.expect("not on library");
                                assert!(vp.contains_rect(rect));
                                assert!(rect.contains_rect(library.rect));
                                assert!(rect.contains_rect(buttons.dismiss.rect));
                                assert!(!library.rect.intersects(buttons.dismiss.rect));
                                assert_ne!(library.id, buttons.dismiss.id);
                                measured = Some(rect.height());
                            }
                        });
                        textures.finish(&mut out);
                    }
                    sizes.push(measured.expect("must report measured paint after sizing"));
                }
                assert!(sizes[1] > sizes[0]);
            }
        }
    }

    #[test]
    fn w21_release_after_countdown_does_not_replay_a_web_click() {
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let vp = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(720.0, 540.0));
        let web = WebFallbackBanner::from_error("ERROR WEBKIT").unwrap();
        let mut gate = RootNoticeGate::default();
        let mut step = |events, n, secs, cancelled| {
            let mut result = (None, None, None);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(vp), time: Some(n as f64 * 0.03), events, ..Default::default()
            }, |ui| {
                let scope = scope(n);
                if cancelled { gate.claim_critical(scope); }
                match gate.select(scope, secs, true) {
                    RootNotice::Web { armed } => {
                        let (buttons, rect) = show_root_web_notice(ui.ctx(), scope, &theme, &web, false);
                        let target = buttons.dismiss.rect.center();
                        if rect.is_some() {
                            gate.web_frame = Some((scope, armed));
                            result = (Some(target), buttons.action(armed), None);
                        }
                    }
                    RootNotice::Critical(secs) => {
                        let (_, rect) = show_root_critical_notice(ui.ctx(), &theme, secs);
                        result.2 = rect;
                    }
                    RootNotice::Deferred | RootNotice::Empty => {}
                }
            });
            textures.finish(&mut out);
            result
        };
        for n in 1..=3 { let _ = step(vec![], n, None, false); }
        let target = step(vec![], 4, None, false).0.unwrap();
        let click = |pressed| Event::PointerButton {
            pos: target, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        // A press is captured by the old Web button, then the critical owner wins.
        assert_eq!(step(vec![Event::PointerMoved(target), click(true)], 5, None, false).1, None);
        let _ = step(vec![], 6, Some(13), false);
        let (web_hit, web_action, critical_rect) = step(vec![], 7, Some(12), false);
        assert!(critical_rect.is_some());
        assert!(web_hit.is_none() && web_action.is_none());
        assert_eq!(step(vec![click(false)], 8, None, true), (None, None, None));
        assert_eq!(step(vec![], 9, None, false).1, None);
        assert_eq!(step(vec![Event::PointerMoved(target), click(true)], 10, None, false).1, None);
        assert_eq!(step(vec![click(false)], 11, None, false).1, Some(RootWebAction::Dismiss));
    }
}

fn use_steam_modal(bigpicture_active: bool, ctx: &egui::Context) -> bool {
    bigpicture_active && crate::bigpicture::is_steam_skin_ctx(ctx)
}

fn steam_modal_theme(
    base: &ui::Theme,
    pal: &crate::bigpicture::steam_skin_modals::SteamModalPalette,
) -> ui::Theme {
    let mut theme = crate::bigpicture::steam_skin_modals::steam_surface_theme(base);
    theme.surface = pal.button_fill;
    theme.raised = pal.button_fill;
    theme.chrome = pal.button_fill;
    theme
}

fn steam_notice_modal(
    id: egui::Id,
    pal: &crate::bigpicture::steam_skin_modals::SteamModalPalette,
) -> egui::Modal {
    egui::Modal::new(id).backdrop_color(pal.backdrop).frame(
        egui::Frame::new()
            .fill(pal.card_surface)
            .stroke(egui::Stroke::new(1.0, pal.card_border))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(24)),
    )
}

#[cfg(test)]
mod steam_handoff_fallback_tests {
    use super::{Prefs, SteamHandoffTracker};

    fn offline_handoff(tracker: &mut SteamHandoffTracker, owner: model::SteamId, epoch: u64,
        app_id: model::AppId) -> std::sync::mpsc::Sender<client::SteamHandoffResult> {
        let (tx, reply) = std::sync::mpsc::channel();
        tracker.active = Some(super::ActiveSteamHandoff { owner, epoch, app_id, reply });
        tx
    }

    #[test]
    fn handoff_launch_failure_clears_one_shot_grant_and_emits_chinese_notice() {
        let mut tracker = SteamHandoffTracker::default();
        let tx = offline_handoff(&mut tracker, 41, 9, 477160);
        assert!(tracker.active.is_some());
        let err = "Steam didn't start the game. Check the Steam window for a message.";
        tx.send(Some((client::HandoffFailureKind::LaunchFailed, Some(err.to_owned())))).unwrap();
        assert_eq!(tracker.take_failure(41, 9), Some((477160, client::HandoffFailureKind::LaunchFailed, Some(err.into()))));
        assert!(tracker.active.is_none());
        assert_eq!(tracker.take_failure(41, 9), None);

        // Chinese failure notice is actionable and confirms boundary restoration & re-prompt.
        let (title, body) = client::handoff_failure_notice_zh("Human Fall Flat", client::HandoffFailureKind::LaunchFailed, Some(err));
        assert!(title.contains("官方 Steam 启动失败"));
        assert!(body.contains("已清除本次单次授权"));
        assert!(body.contains("恢复 Aurora 默认独立运行边界"));
    }

    #[test]
    fn w52_m26s_handoff_requested_fast_exit_does_not_report_crash() {
        let mut tracker = SteamHandoffTracker::default();
        let stopped = offline_handoff(&mut tracker, 41, 9, 477160);
        // A requested exit retires the exact actor sender with no failure.
        drop(stopped);
        assert_eq!(tracker.take_failure(41, 9), None);
        assert!(tracker.active.is_none());
        let _fresh = offline_handoff(&mut tracker, 41, 9, 477160);
        tracker.clear_app(477161);
        assert!(tracker.active.is_some());
    }

    #[test]
    fn handoff_immediate_crash_clears_grant_while_normal_exit_stays_silent() {
        let mut tracker = SteamHandoffTracker::default();
        for (wire, expected) in [
            (Some((client::HandoffFailureKind::ImmediateCrash, None)), Some((477160, client::HandoffFailureKind::ImmediateCrash, None))),
            (None, None),
        ] {
            let tx = offline_handoff(&mut tracker, 41, 9, 477160);
            tx.send(wire).unwrap();
            assert_eq!(tracker.take_failure(41, 9), expected);
            assert!(tracker.active.is_none());
        }
        let tx = offline_handoff(&mut tracker, 41, 9, 477160);
        tracker.clear();
        assert!(tx.send(None).is_err());
    }

    #[test]
    fn w53_handoff_unrelated_online_error_then_once_only_not_signed_in() {
        let mut tracker = SteamHandoffTracker::default();
        let old = offline_handoff(&mut tracker, 41, 9, 477160);
        let current = offline_handoff(&mut tracker, 41, 9, 477160);
        assert!(old.send(Some((client::HandoffFailureKind::LaunchFailed, None))).is_err());
        let mut state = client::State::default();
        let online = "No saved sign-in is available. Sign out and sign in again to go online.";
        state.apply(&client::Event::Error(online.into()));
        assert_eq!(state.last_error.as_deref(), Some(online));
        assert_eq!(tracker.take_failure(41, 9), None);
        assert!(tracker.active.is_some());
        let detail = "Steam is running but not signed in. Sign in to the Steam window, then press Play again.";
        current.send(Some((client::HandoffFailureKind::NotSignedIn, Some(detail.into())))).unwrap();
        let (app, kind, message) = tracker.take_failure(41, 9).unwrap();
        assert_eq!((app, kind), (477160, client::HandoffFailureKind::NotSignedIn));
        assert!(client::handoff_failure_notice_zh("Game", kind, message.as_deref()).1.contains("请先在 Steam 窗口完成登录再重试"));
        assert_eq!(tracker.take_failure(41, 9), None);
        assert!(current.send(None).is_err());
        for (owner, epoch) in [(42, 9), (41, 10)] {
            let stale = offline_handoff(&mut tracker, 41, 9, 477160);
            stale.send(Some((client::HandoffFailureKind::NotSignedIn, None))).unwrap();
            assert_eq!(tracker.take_failure(owner, epoch), None);
            assert!(tracker.active.is_none());
        }
    }

    #[test]
    fn favorite_friends_migrates_legacy_and_isolates_per_account() {
        let mut prefs = Prefs::default();
        prefs.favorite_friends = vec![76561198000000001, 76561198000000002];

        // Legacy entries migrate cleanly to Account A on login/first touch.
        let acct_a = 76561198000000010;
        let acct_b = 76561198000000020;
        prefs.migrate_legacy_favorite_friends(acct_a);
        assert!(prefs.favorite_friends.is_empty());
        assert!(prefs.is_favorite_friend(acct_a, 76561198000000001));
        assert!(prefs.is_favorite_friend(acct_a, 76561198000000002));
        // Account B does NOT see Account A's favorites.
        assert!(!prefs.is_favorite_friend(acct_b, 76561198000000001));

        // Toggling a favorite for Account B leaves Account A untouched.
        assert!(prefs.toggle_favorite_friend(acct_b, 76561198000000003));
        assert!(prefs.is_favorite_friend(acct_b, 76561198000000003));
        assert!(!prefs.is_favorite_friend(acct_a, 76561198000000003));
        assert!(!prefs.toggle_favorite_friend(acct_b, 76561198000000003));
        assert!(!prefs.is_favorite_friend(acct_b, 76561198000000003));
    }

    #[test]
    fn p1_01_cold_power_probe_retry_and_manual_sleep_releasing_guards() {
        use crate::bigpicture::system::display_ergonomics::{
            KeepAliveInput, PowerSleepPolicy, evaluate_keepalive,
        };
        use crate::bigpicture::system::power::{
            Availability, Capabilities, PowerAction, PowerStatus,
        };

        let cold_supported = PowerStatus {
            supported: true,
            ..PowerStatus::default()
        };
        assert!(super::should_arm_pending_policy_sleep(&cold_supported));

        // Unsupported, already probed, in-flight, or indeterminate snapshots must never arm retry.
        assert!(!super::should_arm_pending_policy_sleep(&PowerStatus::default()));
        assert!(!super::should_arm_pending_policy_sleep(&PowerStatus {
            supported: true,
            capabilities: Some(Capabilities {
                actions: [Availability::Ready; 4],
            }),
            ..PowerStatus::default()
        }));
        assert!(!super::should_arm_pending_policy_sleep(&PowerStatus {
            supported: true,
            in_flight: Some(PowerAction::Sleep),
            ..PowerStatus::default()
        }));
        assert!(!super::should_arm_pending_policy_sleep(&PowerStatus {
            supported: true,
            indeterminate: Some(PowerAction::Sleep),
            ..PowerStatus::default()
        }));

        // manual_sleep_releasing must hold true for in-flight Sleep, pending_policy_sleep,
        // or preparing_for_sleep, and stay false for unrelated actions (e.g. Lock) or idle.
        assert!(!super::compute_manual_sleep_releasing(&cold_supported, false, false));
        assert!(!super::compute_manual_sleep_releasing(
            &PowerStatus {
                supported: true,
                in_flight: Some(PowerAction::Lock),
                ..PowerStatus::default()
            },
            false,
            false,
        ));
        assert!(super::compute_manual_sleep_releasing(
            &PowerStatus {
                supported: true,
                in_flight: Some(PowerAction::Sleep),
                ..PowerStatus::default()
            },
            false,
            false,
        ));
        assert!(super::compute_manual_sleep_releasing(&cold_supported, true, false));
        assert!(super::compute_manual_sleep_releasing(&cold_supported, false, true));

        // Passing manual_sleep_releasing = true into evaluate_keepalive must release keep-alive
        // even on AC with active downloads/games.
        let decision = evaluate_keepalive(
            PowerSleepPolicy::default(),
            KeepAliveInput {
                on_ac: true,
                active_download: true,
                active_game: true,
                idle_secs: 0,
                manual_sleep_releasing: super::compute_manual_sleep_releasing(
                    &PowerStatus {
                        supported: true,
                        in_flight: Some(PowerAction::Sleep),
                        ..PowerStatus::default()
                    },
                    false,
                    false,
                ),
            },
        );
        assert!(!decision.active);
    }

    #[test]
    fn p2_1_step_pending_policy_sleep_handles_all_probe_transitions() {
        use super::{PendingPolicySleepStep, step_pending_policy_sleep};
        use crate::bigpicture::system::power::{
            Availability, Capabilities, PowerAction, PowerStatus,
        };

        // 1. Capabilities ready (supported, not loading, no in-flight/indeterminate) -> ExecuteSleep.
        let ready = PowerStatus {
            supported: true,
            capabilities: Some(Capabilities {
                actions: [Availability::Ready; 4],
            }),
            ..PowerStatus::default()
        };
        assert_eq!(
            step_pending_policy_sleep(&ready),
            PendingPolicySleepStep::ExecuteSleep
        );

        // 2. Unsupported backend -> Clear pending_policy_sleep.
        assert_eq!(
            step_pending_policy_sleep(&PowerStatus::default()),
            PendingPolicySleepStep::Clear
        );

        // 3. Still loading, in_flight, or indeterminate -> Wait (keep pending_policy_sleep armed).
        assert_eq!(
            step_pending_policy_sleep(&PowerStatus {
                supported: true,
                loading: true,
                ..PowerStatus::default()
            }),
            PendingPolicySleepStep::Wait
        );
        assert_eq!(
            step_pending_policy_sleep(&PowerStatus {
                supported: true,
                in_flight: Some(PowerAction::Sleep),
                ..PowerStatus::default()
            }),
            PendingPolicySleepStep::Wait
        );
        assert_eq!(
            step_pending_policy_sleep(&PowerStatus {
                supported: true,
                indeterminate: Some(PowerAction::Sleep),
                ..PowerStatus::default()
            }),
            PendingPolicySleepStep::Clear
        );

        // 4. Stale-dropped probe (e.g., PowerMonitor::drop_stale() cancelled probe without sleep/resume):
        // supported && !loading && capabilities.is_none() && in_flight.is_none() && indeterminate.is_none()
        // -> Clear so manual_sleep_releasing never sticks.
        let stale_dropped = PowerStatus {
            supported: true,
            loading: false,
            capabilities: None,
            in_flight: None,
            indeterminate: None,
            ..PowerStatus::default()
        };
        assert_eq!(
            step_pending_policy_sleep(&stale_dropped),
            PendingPolicySleepStep::Clear
        );
        assert!(!super::compute_manual_sleep_releasing(&stale_dropped, false, false));

        use super::{PendingPolicySleep, PolicySleepCause, PolicySleepFrame};
        use crate::bigpicture::system::display_ergonomics::{
            BatteryAlertAction, BatteryAlertLevel, BatteryGuard, IdlePowerAction, IdlePowerState,
            PowerSleepPolicy,
        };
        use std::time::{Duration, Instant};

        let t = Instant::now();
        let at = t + Duration::from_secs(60);
        let cold = PowerStatus { supported: true, loading: true, ..Default::default() };
        let policy = |ac, bat| PowerSleepPolicy {
            ac_sleep_mins: ac, battery_sleep_mins: bat, ac_dim_mins: 0, battery_dim_mins: 0,
            ..Default::default()
        };
        let arm_idle = |idle: &mut IdlePowerState, pending: &mut PendingPolicySleep, now, p, ac| {
            assert_eq!(idle.tick(now, p, ac, false, None, 0), IdlePowerAction::TriggerAutoSleep);
            assert!(super::should_arm_pending_policy_sleep(&cold));
            pending.arm(PolicySleepCause::Idle);
        };
        // One counter stands in for perform(Sleep); no power backend or device is constructed.
        let step = |pending: &mut PendingPolicySleep, idle: &mut IdlePowerState, status: &PowerStatus,
                    now, p, src, inhibited, critical, sent: &mut usize| {
            let result = pending.advance(status, idle, PolicySleepFrame {
                now, policy: p, source: src, inhibited, critical,
            });
            if result == PendingPolicySleepStep::ExecuteSleep { *sent += 1; }
            result
        };

        for (was_ac, new_source, new_policy, inhibited) in [
            (true, Some(false), policy(1, 0), false),   // AC -> battery Never
            (false, Some(true), policy(0, 1), false),   // battery -> AC Never
            (true, Some(true), policy(0, 0), false),    // disabled
            (true, Some(true), policy(2, 0), false),    // extended, not yet due
            (true, None, policy(1, 0), false),          // unknown; no fallback AC
            (true, Some(true), policy(1, 0), true),     // new game/download/broadcast inhibition
            (true, Some(false), policy(1, 1), false),   // another valid source is a new intent
        ] {
            for invalid_during_load in [false, true] {
                let initial = if was_ac { policy(1, 0) } else { policy(0, 1) };
                let mut idle = IdlePowerState::new(t);
                let mut pending = PendingPolicySleep::default();
                let mut sent = 0;
                arm_idle(&mut idle, &mut pending, at, initial, was_ac);
                assert_eq!(step(&mut pending, &mut idle, &cold, at, initial, Some(was_ac), false, false, &mut sent),
                    PendingPolicySleepStep::Wait);
                let stale = if invalid_during_load { &cold } else { &ready };
                assert_eq!(step(&mut pending, &mut idle, stale, at, new_policy, new_source, inhibited, false, &mut sent),
                    PendingPolicySleepStep::Clear);
                // Even an ABA back to the original evidence cannot revive the abandoned probe.
                assert_eq!(step(&mut pending, &mut idle, &ready, at, initial, Some(was_ac), false, false, &mut sent),
                    PendingPolicySleepStep::Clear);
                assert_eq!(sent, 0);
                if new_source.is_none() {
                    assert!(!idle.allows_sleep_source(None, true)); // even a now-hot portable cache
                }
                assert!(idle.allows_sleep_source(Some(was_ac), false));
                // No input is needed to re-arm after a pure preference/source change.
                let boundary = if inhibited { at + Duration::from_secs(120) } else { t + Duration::from_secs(120) };
                let new_p = policy(2, 2);
                assert_eq!(idle.tick(boundary - Duration::from_secs(1), new_p, was_ac, false, None, 0), IdlePowerAction::None);
                arm_idle(&mut idle, &mut pending, boundary, new_p, was_ac);
                assert_eq!(step(&mut pending, &mut idle, &ready, boundary, new_p, Some(was_ac), false, false, &mut sent),
                    PendingPolicySleepStep::ExecuteSleep);
                assert_eq!(step(&mut pending, &mut idle, &ready, boundary, new_p, Some(was_ac), false, false, &mut sent),
                    PendingPolicySleepStep::Clear);
                assert_eq!(idle.tick(boundary, new_p, was_ac, false, None, 0), IdlePowerAction::None);
                assert_eq!(sent, 1);
            }
        }

        // Real completed 15 s critical countdown, not an idle timeout or a battery threshold alone.
        for (pct, direction, want_critical) in [
            (Some(5), Some(true), true), (Some(6), Some(true), false),
            (None, Some(true), false), (Some(5), None, false), (Some(5), Some(false), false),
        ] {
            let mut guard = BatteryGuard::default();
            assert!(!guard.permits_pending_sleep(Some(5), Some(true)));
            assert_eq!(super::update_low_battery_guard(&mut guard, t, Some(5), Some(true)),
                BatteryAlertAction::Toast(BatteryAlertLevel::Critical5));
            assert_eq!(super::update_low_battery_guard(&mut guard, t, Some(5), Some(true)),
                BatteryAlertAction::StartCriticalCountdown { secs_remaining: 15 });
            assert_eq!(super::update_low_battery_guard(&mut guard, at, Some(5), Some(true)),
                BatteryAlertAction::TriggerCriticalSleep);
            let mut idle = IdlePowerState::new(t);
            let mut pending = PendingPolicySleep::default();
            let mut sent = 0;
            // Both causes can join the same cold probe; revoking idle cannot erase critical.
            arm_idle(&mut idle, &mut pending, at, policy(1, 1), false);
            pending.arm(PolicySleepCause::CriticalBattery);
            let never = policy(0, 0);
            assert_eq!(step(&mut pending, &mut idle, &cold, at, never, Some(false), true,
                guard.permits_pending_sleep(Some(5), Some(true)), &mut sent), PendingPolicySleepStep::Wait);
            let qualifies = guard.permits_pending_sleep(pct, direction);
            assert_eq!(qualifies, want_critical);
            let expected = if want_critical { PendingPolicySleepStep::ExecuteSleep } else { PendingPolicySleepStep::Clear };
            assert_eq!(step(&mut pending, &mut idle, &ready, at, never, Some(false), true, qualifies, &mut sent), expected);
            assert_eq!(step(&mut pending, &mut idle, &ready, at, never, Some(false), true, true, &mut sent), PendingPolicySleepStep::Clear);
            assert_eq!(sent, usize::from(want_critical));
        }
    }

    #[test]
    fn steam_modal_gating_requires_bigpicture_and_steam_skin() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let ctx = egui::Context::default();
        let skin_key = egui::Id::unique("aurora_active_skin");

        // Fresh context (no active skin stored) defaults to SteamGameMode in Big Picture
        // (eliminating frame-0 fallback), while Desktop Mode (!bigpicture.active) stays native.
        assert!(super::use_steam_modal(true, &ctx));
        assert!(!super::use_steam_modal(false, &ctx));

        // Explicit AuroraDefault never activates SteamGameMode modal styling.
        ctx.data_mut(|d| d.insert_temp(skin_key, ActiveSkin::AuroraDefault));
        assert!(!super::use_steam_modal(true, &ctx));
        assert!(!super::use_steam_modal(false, &ctx));

        // SteamGameMode activates strictly while Big Picture is active; Desktop Mode
        // (!bigpicture.active) must never render SteamOS chrome even if temp key persists.
        ctx.data_mut(|d| d.insert_temp(skin_key, ActiveSkin::SteamGameMode));
        assert!(super::use_steam_modal(true, &ctx));
        assert!(!super::use_steam_modal(false, &ctx));
    }

    #[test]
    fn steam_modal_theme_uses_steam_palette_and_preserves_aurora_default() {
        use crate::bigpicture::steam_skin_modals::SteamModalPalette;

        let base = ui::Theme::daylight();
        let snapshot = base.clone();
        let pal = SteamModalPalette::steam_deck();
        let steam = super::steam_modal_theme(&base, &pal);

        // Base AuroraDefault theme is never mutated.
        assert_eq!(base, snapshot);
        assert!(!base.dark);

        // Steam modal theme uses SteamModalPalette tokens and distinguishes Secondary
        // button fill from the `#23262e` card surface.
        assert!(steam.dark);
        assert_eq!(steam.surface, pal.button_fill);
        assert_eq!(steam.raised, pal.button_fill);
        assert_eq!(steam.chrome, pal.button_fill);
        assert_ne!(steam.surface, pal.card_surface);
        assert_eq!(steam.text, pal.header_text);
        assert_eq!(steam.text_dim, pal.body_text);
        assert_eq!(steam.accent, pal.accent_blue);
        assert_eq!(steam.danger, pal.destructive_accent);

        // SteamOS notice modal shell builds and renders cleanly.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut out = ctx.run_ui(Default::default(), |_| {
            let _ = super::steam_notice_modal(egui::Id::unique("test-steam-notice-modal"), &pal)
                .show(&ctx, |ui| {
                    ui.label("notice");
                });
        });
        textures.finish(&mut out);
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn w53_overlay_players_dialog_selects_recent_players_only_after_admission() {
        const CHILD_ENV: &str = "AURORA_TEST_W53_OVERLAY_PLAYERS_CHILD";
        const DONE: &str = "w53_overlay_players_ok";
        if std::env::var_os(CHILD_ENV).is_none() {
            let home = tempfile::tempdir().unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .arg("--exact")
                .arg("app::steam_handoff_fallback_tests::w53_overlay_players_dialog_selects_recent_players_only_after_admission")
                .args(["--nocapture", "--", "--demo", "--no-local", "--no-auto-login"])
                .env(CHILD_ENV, "1")
                .env_remove("AURORA_ODIN_SESSION").env_remove("AURORA_SWAY_PID").env_remove("SWAYSOCK");
            for key in [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "STEAM_ROOT", "TMP", "TEMP", "TMPDIR",
            ] {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{out:?}"
            );
            return;
        }

        // Use the subprocess's real argv both for the preview store and SteamApp::new.
        // Injecting flags into only begin_demo_preview would still start the ordinary client.
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .expect("create isolated preview profile").expect("child requires all three preview flags");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(true);
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        super::with_desktop_fixture(
            || super::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| {
                assert!(app.demo, "never construct a live client for this fixture");
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
                app.client = client::Client::from_sender(tx);
                super::with_desktop_fixture(client::State::default, |fresh| {
                    std::mem::swap(&mut app.state, fresh);
                });
                app.state.apply(&client::Event::LoggedIn {
                    steam_id: 76561198000000001,
                    account: "fixture-owner".into(),
                });
                app.state.apply(&client::Event::Link(client::Link::Online));
                app.registry = extensions::Registry::default();
                app.registry.register(crate::builtin::community::Community::default());

                let active_app: model::AppId = 570;
                let foreign_app: model::AppId = 730;
                app.overlay.game_started(active_app, true);
                assert!(!app.overlay.open);

                let drain_loads = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<client::Command>| -> usize {
                    let mut count = 0;
                    while let Ok(cmd) = rx.try_recv() {
                        if matches!(cmd, client::Command::LoadRecentPlayers) {
                            count += 1;
                        }
                    }
                    count
                };
                let mut pump_overlay = |app: &mut super::SteamApp| {
                    let mut actions = Vec::new();
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            focused: true,
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::pos2(0.0, 0.0),
                                egui::vec2(1280.0, 720.0),
                            )),
                            ..Default::default()
                        },
                        |_| {
                            crate::overlay::show(app, &ctx, &mut actions);
                        },
                    );
                    textures.finish(&mut out);
                };

                // Case 1: Cold start (default Friends tab).
                // Non-target App B is rejected by accepts_game_request.
                let mut actions = Vec::new();
                app.handle_game_overlay(&ctx, foreign_app, "players", "", &mut actions);
                assert!(!app.overlay.open);
                assert_eq!(drain_loads(&mut rx), 0);

                // Active App A is admitted and routes directly to community/Some("players").
                app.handle_game_overlay(&ctx, active_app, "players", "", &mut actions);
                assert!(app.overlay.open);
                pump_overlay(app);
                assert_eq!(drain_loads(&mut rx), 1, "one load for the admitted Players visit");
                pump_overlay(app);
                assert_eq!(drain_loads(&mut rx), 0, "ordinary repaint must not re-enter Players");

                // B / close overlay returns to game.
                app.overlay.toggle();
                crate::overlay::logic(app, &ctx);
                assert!(!app.overlay.open);

                // Case 2: Initial Invites tab before GameOverlay("players").
                app.registry.navigate("community", Some("invites"));
                let _ = drain_loads(&mut rx);
                app.handle_game_overlay(&ctx, foreign_app, "players", "", &mut actions);
                assert!(!app.overlay.open);
                assert_eq!(drain_loads(&mut rx), 0);

                app.handle_game_overlay(&ctx, active_app, "players", "", &mut actions);
                assert!(app.overlay.open);
                pump_overlay(app);
                assert_eq!(drain_loads(&mut rx), 1, "fresh admission from Invites must re-enter Players");

                // B / close overlay returns to game again.
                app.overlay.toggle();
                crate::overlay::logic(app, &ctx);
                assert!(!app.overlay.open);

                // Case 3: friends/invite dialogs remain on community/None and do not trigger Players load.
                app.registry = extensions::Registry::default();
                app.registry.register(crate::builtin::community::Community::default());
                let _ = drain_loads(&mut rx);
                app.handle_game_overlay(&ctx, active_app, "friends", "", &mut actions);
                assert!(app.overlay.open);
                pump_overlay(app);
                assert_eq!(drain_loads(&mut rx), 0);
                app.overlay.toggle();
                crate::overlay::logic(app, &ctx);
                assert!(!app.overlay.open);
            },
        );

        println!("{DONE}");
    }
}

// Keep the native id space separate from the desktop Workshop's small monotonic
// ids even though both clients intentionally share the WorkshopResults variant.
pub(crate) const NATIVE_WORKSHOP_REQUEST_BASE: u64 = 1 << 63;

fn native_workshop_terminal(event: &Event) -> bool {
    match event {
        Event::WorkshopQueryFailed { .. } => true, // This event belongs only to QueryNativeWorkshop.
        Event::WorkshopResults { request_id, .. } => *request_id & NATIVE_WORKSHOP_REQUEST_BASE != 0,
        _ => false,
    }
}

// Independent of the renderer so the native catalog's terminal and page
// ownership contract can be tested by the Windows batch tester as well.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) mod native_workshop_catalog {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct QueryKey {
        pub(crate) owner: u64,
        pub(crate) app: u32,
        pub(crate) subscribed: bool,
        pub(crate) page: u32,
        pub(crate) query_type: u32,
        pub(crate) days: u32,
        pub(crate) search: String,
        pub(crate) language: &'static str,
    }

    #[derive(Default)]
    pub(crate) struct CatalogReceipt {
        pending: Option<(u64, QueryKey)>,
        shown: Option<QueryKey>,
        failed: Option<QueryKey>,
    }

    impl CatalogReceipt {
        pub(crate) fn begin(&mut self, id: u64, key: QueryKey) -> bool {
            if id == 0 || self.pending.as_ref().is_some_and(|(_, old)| old == &key) {
                return false;
            }
            self.pending = Some((id, key));
            self.failed = None;
            true
        }

        pub(crate) fn finish(&mut self, id: u64, success: bool) -> bool {
            if !self.pending.as_ref().is_some_and(|(live, _)| *live == id) { return false; }
            let Some((_, key)) = self.pending.take() else { return false; };
            if success { self.shown = Some(key); } else { self.failed = Some(key); }
            true
        }

        pub(crate) fn needs_initial_load(&self) -> bool {
            self.shown.is_none() && self.pending.is_none() && self.failed.is_none()
        }
        pub(crate) fn shown_page(&self) -> Option<u32> { self.shown.as_ref().map(|key| key.page) }
        pub(crate) fn loading(&self) -> bool { self.pending.is_some() }
        pub(crate) fn failed(&self) -> bool { self.failed.is_some() }
        pub(crate) fn retire_pending(&mut self) { self.pending = None; }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn key(page: u32) -> QueryKey {
            QueryKey { owner: 4, app: 620, subscribed: false, page, query_type: 3,
                days: 7, search: "maps".into(), language: "english" }
        }

        #[test]
        fn w05_workshop_native_terminal_not_broadcast_to_legacy_panel() {
            use crate::app::{native_workshop_terminal, NATIVE_WORKSHOP_REQUEST_BASE};
            use client::Event;
            let results = |id| Event::WorkshopResults { request_id: id, total: 0, items: vec![] };
            assert!(!native_workshop_terminal(&results(42)));
            assert!(native_workshop_terminal(&results(NATIVE_WORKSHOP_REQUEST_BASE + 1)));
            assert!(native_workshop_terminal(&Event::WorkshopQueryFailed { request_id: 7, error: "test".into() }));
        }

        #[test]
        fn w05_workshop_displayed_page_survives_pending_failure_and_retry() {
            let mut receipt = CatalogReceipt::default();
            assert!(receipt.needs_initial_load() && receipt.begin(1, key(1)));
            assert!(receipt.finish(1, true));
            assert!(receipt.begin(2, key(2)));
            assert!(!receipt.begin(3, key(2))); // Duplicate Refresh does not replace the producer.
            assert_eq!(receipt.shown_page(), Some(1));
            assert!(receipt.finish(2, false));
            assert!(receipt.failed() && !receipt.loading() && !receipt.needs_initial_load());
            assert_eq!(receipt.shown_page(), Some(1));
            assert!(!receipt.finish(2, true)); // A second terminal cannot override failure.
            assert!(receipt.begin(4, key(2)) && receipt.finish(4, true));
            assert_eq!(receipt.shown_page(), Some(2));
        }

        #[test]
        fn w05_workshop_superseded_failure_and_language_reset_stay_retired() {
            let mut receipt = CatalogReceipt::default();
            assert!(receipt.begin(11, key(1)));
            assert!(receipt.begin(12, QueryKey { search: "new".into(), ..key(1) }));
            assert!(!receipt.finish(11, false) && receipt.loading());
            receipt.retire_pending();
            assert!(!receipt.finish(12, true));
            assert!(receipt.begin(13, QueryKey { language: "schinese", ..key(1) }));
            assert!(receipt.finish(13, false));
            assert!(!receipt.needs_initial_load() && receipt.shown_page().is_none());
        }
    }
}
