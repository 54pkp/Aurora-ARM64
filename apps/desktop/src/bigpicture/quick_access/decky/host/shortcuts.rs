//! Permission-gated Aurora-local shortcut store attributed to individual Decky
//! plugins (e.g. Armada Emulation / Armada Store).
//!
//! Plugin-attributed shortcuts live in a private per-owner store under
//! Aurora's config directory (`decky-shortcuts/`), strictly isolated from
//! user-created shortcuts and NEVER reading or writing Steam's `shortcuts.vdf`.
//! Each record is bound to the host-verified plugin manifest name and signed-in
//! account; cross-plugin listing, modification, and deletion are always
//! rejected under lock.

use super::super::context::title;
use super::super::grants::{ConsentMode, is_npu_plugin};
use super::super::inventory::{Plugin, Status, displayable};
use local::shortcuts::{
    ShortcutOrigin, plugin_shortcut_owner_tag as owner_hash, refresh_plugin_metadata,
    retain_after_plugin_removal, try_load_plugin_shortcuts_for_mode, validate_user_desktop_entry,
    MAX_PLUGIN_FILE_BYTES as MAX_FILE_BYTES,
};
use local::shortcuts::plugin_fields::{
    desktop_profile_key, has_invisible, validate_desktop_entry, validate_exe, validate_icon,
    validate_launch_options_for_mode, validate_start_dir,
};
#[cfg(test)]
use local::shortcuts::try_load_plugin_shortcuts;
#[cfg(test)]
use local::shortcuts::plugin_fields::{
    MAX_ARGS_BYTES, MAX_ARGS_TOKENS, MAX_PATH_BYTES, validate_launch_options,
    validate_launch_options_strict,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const FORMAT_VERSION: u32 = 1;
const SHORTCUT_ID_BIT: u32 = 0x8000_0000;
const MAX_SHORTCUTS_PER_PLUGIN: usize = 256;
const MAX_SHORTCUTS_TOTAL: usize = 1024;
const MAX_NAME_BYTES: usize = 256;
#[cfg(test)]
const NPU: &str = "Odin3 NPU Power";

const SHORTCUTS_DIR: &CStr = c"decky-shortcuts";
const APPID_DOMAIN: &[u8] = b"aurora.decky.shortcuts.appid.v1\0";

static STORE_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    Unavailable,
    Invalid,
    NotOwned,
    LimitReached,
    Storage,
}

impl Error {
    pub(super) fn client_message(self) -> &'static str {
        match self {
            Self::Unavailable => "Aurora service unavailable",
            Self::Invalid => "Invalid shortcut request",
            Self::NotOwned => "Shortcut not found or not owned by plugin",
            Self::LimitReached => "Plugin shortcut limit reached",
            Self::Storage => "Could not access local shortcut store",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PluginShortcut {
    pub appid: u32,
    pub plugin: String,
    #[serde(default)]
    pub source_plugin: String,
    pub name: String,
    pub exe: String,
    pub start_dir: String,
    pub launch_options: String,
    pub icon: String,
    #[serde(default)]
    pub desktop_entry: String,
}

impl PluginShortcut {
    pub(super) fn is_owned_by(&self, plugin: &str) -> bool {
        self.has_explicit_provenance() && self.source_plugin == plugin
    }

    pub(super) fn has_explicit_provenance(&self) -> bool {
        displayable(&self.plugin) && !is_npu_plugin(&self.plugin) && self.source_plugin == self.plugin
    }

    fn origin(&self) -> ShortcutOrigin {
        if self.has_explicit_provenance() {
            ShortcutOrigin::Plugin {
                source_plugin: self.source_plugin.clone(), desktop_entry: self.desktop_entry.clone(),
            }
        } else {
            ShortcutOrigin::Unattributed
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFile {
    format: u32,
    owner_tag: String,
    records: Vec<PluginShortcut>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    List,
    Reload,
    Add {
        name: String,
        exe: String,
        start_dir: String,
        launch_options: String,
        icon: String,
        desktop_entry: String,
    },
    Update {
        appid: u32,
        name: Option<String>,
        exe: Option<String>,
        start_dir: Option<String>,
        launch_options: Option<String>,
        icon: Option<String>,
        desktop_entry: Option<String>,
    },
    SetName {
        appid: u32,
        name: String,
    },
    SetExe {
        appid: u32,
        exe: String,
    },
    SetStartDir {
        appid: u32,
        start_dir: String,
    },
    SetIcon {
        appid: u32,
        icon: String,
    },
    SetLaunchOptions {
        appid: u32,
        launch_options: String,
    },
    Remove {
        appid: u32,
    },
}

impl Operation {
    pub(super) fn is_mutating(&self) -> bool {
        !matches!(self, Self::List | Self::Reload)
    }

    pub(super) fn grant_method(&self) -> &'static str {
        match self {
            Self::List => "aurora_shortcut_list",
            Self::Reload => "aurora_shortcut_reload",
            Self::Add { .. } => "aurora_shortcut_add",
            Self::Update { .. } => "aurora_shortcut_update",
            Self::SetName { .. } => "aurora_shortcut_set_name",
            Self::SetExe { .. } => "aurora_shortcut_set_exe",
            Self::SetStartDir { .. } => "aurora_shortcut_set_start_dir",
            Self::SetIcon { .. } => "aurora_shortcut_set_icon",
            Self::SetLaunchOptions { .. } => "aurora_shortcut_set_launch_options",
            Self::Remove { .. } => "aurora_shortcut_remove",
        }
    }

    pub(super) fn canonical_args(&self) -> Vec<Value> {
        match self {
            Self::List | Self::Reload => Vec::new(),
            Self::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            } => {
                let mut entries = vec![
                    ("name", json!(name)),
                    ("exe", json!(exe)),
                ];
                if !start_dir.is_empty() {
                    entries.push(("start_dir", json!(start_dir)));
                }
                if !launch_options.is_empty() {
                    entries.push(("launch_options", json!(launch_options)));
                }
                if !icon.is_empty() {
                    entries.push(("icon", json!(icon)));
                }
                if !desktop_entry.is_empty() {
                    entries.push(("desktop_entry", json!(desktop_entry)));
                }
                vec![canonical_object(entries)]
            }
            Self::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            } => {
                let mut entries = vec![("appid", json!(appid))];
                if let Some(name) = name {
                    entries.push(("name", json!(name)));
                }
                if let Some(exe) = exe {
                    entries.push(("exe", json!(exe)));
                }
                if let Some(start_dir) = start_dir {
                    entries.push(("start_dir", json!(start_dir)));
                }
                if let Some(launch_options) = launch_options {
                    entries.push(("launch_options", json!(launch_options)));
                }
                if let Some(icon) = icon {
                    entries.push(("icon", json!(icon)));
                }
                if let Some(desktop_entry) = desktop_entry {
                    entries.push(("desktop_entry", json!(desktop_entry)));
                }
                vec![canonical_object(entries)]
            }
            Self::SetName { appid, name } => {
                vec![canonical_object(vec![("appid", json!(appid)), ("name", json!(name))])]
            }
            Self::SetExe { appid, exe } => {
                vec![canonical_object(vec![("appid", json!(appid)), ("exe", json!(exe))])]
            }
            Self::SetStartDir { appid, start_dir } => {
                vec![canonical_object(vec![("appid", json!(appid)), ("start_dir", json!(start_dir))])]
            }
            Self::SetIcon { appid, icon } => {
                vec![canonical_object(vec![("appid", json!(appid)), ("icon", json!(icon))])]
            }
            Self::SetLaunchOptions { appid, launch_options } => {
                vec![canonical_object(vec![
                    ("appid", json!(appid)),
                    ("launch_options", json!(launch_options)),
                ])]
            }
            Self::Remove { appid } => vec![canonical_object(vec![("appid", json!(appid))])],
        }
    }
}

/// Build a JSON object with keys inserted in lexicographic order, independent
/// of the map implementation or the order operations were constructed in.
fn canonical_object(mut entries: Vec<(&str, Value)>) -> Value {
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

#[derive(Clone, Debug)]
pub(super) struct Context {
    config_root: PathBuf,
    user_home: Option<PathBuf>,
    check_preview: bool,
    strict_consent: bool,
    owner: u64,
    plugin_name: String,
}

impl Context {
    /// Build a host-verified attribution context for one open plugin view.
    /// Returns `None` for fixtures, demos, preview profiles, logged-out views,
    /// read-only plugins, NPU plugins, or unverified plugin identities.
    pub(super) fn for_view(
        owner: Option<u64>,
        plugin: &Plugin,
        fixture: bool,
        read_only: bool,
    ) -> Option<Self> {
        if fixture || read_only || client::store::preview_root().is_some() {
            return None;
        }
        let owner = owner.filter(|&id| id != 0)?;
        let version = plugin.version.as_deref().filter(|v| displayable(v))?;
        if !displayable(&plugin.name) || is_npu_plugin(&plugin.name) {
            return None;
        }
        if !matches!(plugin.api_version, Some(0 | 1 | 2 | 3)) || plugin.status != Status::Loaded {
            return None;
        }
        if plugin.loaded_version.as_deref() != Some(version) {
            return None;
        }
        Some(Self {
            config_root: client::store::config_dir(),
            user_home: directories::BaseDirs::new().map(|d| d.home_dir().to_owned()),
            check_preview: true,
            strict_consent: ConsentMode::native().strict_consent(),
            owner,
            plugin_name: plugin.name.clone(),
        })
    }

    fn preview_blocked(&self) -> bool {
        self.check_preview && client::store::preview_root().is_some()
    }

    pub(super) fn execute(&self, mut op: Operation) -> Result<Value, Error> {
        if self.preview_blocked() || self.owner == 0 || !displayable(&self.plugin_name) || is_npu_plugin(&self.plugin_name) {
            return Err(Error::Unavailable);
        }
        // Defense in depth: callers are expected to pass operations through
        // parse_request, but direct construction must never bypass validation.
        if !operation_is_valid_for_mode(&op, self.strict_consent) {
            return Err(Error::Invalid);
        }
        // Resolve metadata references at execution time, after any approval delay.
        // Persist one spelling for a desktop ID and its exact absolute equivalent.
        let entry = match &mut op {
            Operation::Add { desktop_entry, .. } => Some(desktop_entry),
            Operation::Update { desktop_entry, .. } => desktop_entry.as_mut(),
            _ => None,
        };
        if let Some(entry) = entry
            && !entry.is_empty()
        {
            let verified = validate_user_desktop_entry(self.user_home.as_deref().ok_or(Error::Invalid)?, entry)
                .ok_or(Error::Invalid)?;
            *entry = verified.file_name().and_then(|n| n.to_str()).ok_or(Error::Invalid)?.to_owned();
        }
        // Existing clients already call list_plugin_shortcuts after a refresh.
        let reviewed = matches!(self.plugin_name.as_str(), "Armada Emulation" | "Armada Store");
        if matches!(&op, Operation::Reload) || (reviewed && matches!(&op, Operation::List)) {
            return self.reload_owned();
        }
        // list_owned takes the same store lock. Never nest it under the writer lock.
        if matches!(&op, Operation::List) {
            return serde_json::to_value(self.list_owned()?).map_err(|_| Error::Storage);
        }
        let _guard = STORE_LOCK.lock().map_err(|_| Error::Storage)?;
        match op {
            Operation::List | Operation::Reload => unreachable!("read handled above"),
            Operation::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            } => {
                let locked = open_locked_dir(&self.config_root, true, true)
                    .map_err(|_| Error::Storage)?
                    .ok_or(Error::Storage)?;
                let mut file = match load_at_for_mode(&locked.dir, self.owner, self.strict_consent).map_err(|_| Error::Storage)? {
                    Some(file) => file,
                    None => StoredFile {
                        format: FORMAT_VERSION,
                        owner_tag: owner_hash(self.owner),
                        records: Vec::new(),
                    },
                };
                if let Some(existing) = find_idempotent_match_mut(
                    &mut file.records,
                    &self.plugin_name,
                    &exe,
                    &launch_options,
                    &desktop_entry,
                    self.user_home.as_deref(),
                )? {
                    let appid = existing.appid;
                    let changed = existing.name != name
                        || existing.exe != exe
                        || existing.start_dir != start_dir
                        || existing.launch_options != launch_options
                        || existing.icon != icon
                        || existing.desktop_entry != desktop_entry
                        || existing.source_plugin != self.plugin_name;
                    if changed {
                        existing.name = name;
                        existing.exe = exe;
                        existing.start_dir = start_dir;
                        existing.launch_options = launch_options;
                        existing.icon = icon;
                        existing.desktop_entry = desktop_entry;
                        existing.source_plugin = self.plugin_name.clone();
                        save_at_for_mode(&locked.dir, self.owner, &file, self.strict_consent).map_err(|_| Error::Storage)?;
                    }
                    return Ok(json!(appid));
                }
                let plugin_count = file
                    .records
                    .iter()
                    .filter(|r| r.is_owned_by(&self.plugin_name))
                    .count();
                if file.records.len() >= MAX_SHORTCUTS_TOTAL || plugin_count >= MAX_SHORTCUTS_PER_PLUGIN {
                    return Err(Error::LimitReached);
                }
                let appid = allocate_appid(self.owner, &self.plugin_name, &name, &exe, &file.records)
                    .ok_or(Error::LimitReached)?;
                file.records.push(PluginShortcut {
                    appid,
                    plugin: self.plugin_name.clone(),
                    source_plugin: self.plugin_name.clone(),
                    name,
                    exe,
                    start_dir,
                    launch_options,
                    icon,
                    desktop_entry,
                });
                save_at_for_mode(&locked.dir, self.owner, &file, self.strict_consent).map_err(|_| Error::Storage)?;
                Ok(json!(appid))
            }
            Operation::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            } => {
                self.mutate_owned(appid, move |record| {
                    if let Some(name) = name {
                        record.name = name;
                    }
                    if let Some(exe) = exe {
                        record.exe = exe;
                    }
                    if let Some(start_dir) = start_dir {
                        record.start_dir = start_dir;
                    }
                    if let Some(launch_options) = launch_options {
                        record.launch_options = launch_options;
                    }
                    if let Some(icon) = icon {
                        record.icon = icon;
                    }
                    if let Some(desktop_entry) = desktop_entry {
                        record.desktop_entry = desktop_entry;
                    }
                })
            }
            Operation::SetName { appid, name } => self.mutate_owned(appid, |record| record.name = name),
            Operation::SetExe { appid, exe } => self.mutate_owned(appid, |record| record.exe = exe),
            Operation::SetStartDir { appid, start_dir } => {
                self.mutate_owned(appid, |record| record.start_dir = start_dir)
            }
            Operation::SetIcon { appid, icon } => self.mutate_owned(appid, |record| record.icon = icon),
            Operation::SetLaunchOptions { appid, launch_options } => {
                self.mutate_owned(appid, |record| record.launch_options = launch_options)
            }
            Operation::Remove { appid } => {
                let Some(locked) = open_locked_dir(&self.config_root, false, true).map_err(|_| Error::Storage)?
                else {
                    return Err(Error::NotOwned);
                };
                let Some(mut file) = load_at_for_mode(&locked.dir, self.owner, self.strict_consent).map_err(|_| Error::Storage)? else {
                    return Err(Error::NotOwned);
                };
                let removed = retain_after_plugin_removal(&mut file.records, &self.plugin_name, |record| {
                    if record.appid == appid { record.origin() } else { ShortcutOrigin::Unattributed }
                });
                if removed == 0 {
                    return Err(Error::NotOwned);
                }
                save_at_for_mode(&locked.dir, self.owner, &file, self.strict_consent).map_err(|_| Error::Storage)?;
                // The persisted row's provenance proves only shortcut ownership.
                // Compatibility overrides live separately and may be deliberate
                // user choices, including the installation tool's exact name.
                // Do not infer pin ownership from appid, plugin, executable or
                // tool equality. A future restoration requires a durable automatic
                // write receipt (owner + row generation + previous/current value
                // and revision), conditional restoration and persistence receipt.
                Ok(Value::Bool(true))
            }
        }
    }

    // A reload is a replacement projection, not permission to launch, mutate, or
    // consume a client-provided set of rows. Never return the account-wide snapshot.
    fn reload_owned(&self) -> Result<Value, Error> {
        if !matches!(self.plugin_name.as_str(), "Armada Emulation" | "Armada Store") {
            return Err(Error::Unavailable);
        }
        // Serialize with the same atomic store writers. The shared reader pins
        // the owner file and rejects an unlinked inode; otherwise a concurrent
        // legitimate replacement could turn a reload into a storage error.
        let _store = STORE_LOCK.lock().map_err(|_| Error::Storage)?;
        let Some(_locked) = open_locked_dir(&self.config_root, false, false).map_err(|_| Error::Storage)? else {
            return Ok(json!([]));
        };
        let snapshot = try_load_plugin_shortcuts_for_mode(
            &self.config_root,
            self.owner,
            self.user_home.as_deref(),
            self.strict_consent,
        )
        .map_err(|_| Error::Storage)?;
        let mut owned = Vec::new();
        refresh_plugin_metadata(&mut owned, &self.plugin_name, snapshot);
        if owned.iter().any(|(row, _)| validate_name(&row.name).as_deref() != Some(row.name.as_str())) {
            return Err(Error::Storage);
        }
        owned.sort_by(|(a, _), (b, _)| a.name.to_lowercase().cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name)).then_with(|| a.app_id.cmp(&b.app_id)));
        Ok(Value::Array(owned.into_iter().filter_map(|(row, origin)| {
            let ShortcutOrigin::Plugin { source_plugin, desktop_entry } = origin else { return None };
            Some(json!({
                "appid": row.app_id, "name": row.name, "exe": row.exe, "start_dir": row.start_dir,
                "launch_options": row.launch_options, "icon": row.icon, "plugin": &source_plugin,
                "source_plugin": &source_plugin, "desktop_entry": desktop_entry
            }))
        }).collect()))
    }

    /// List all shortcuts owned by this plugin as typed records with verified
    /// provenance.
    pub(super) fn list_owned(&self) -> Result<Vec<PluginShortcut>, Error> {
        if self.preview_blocked() || self.owner == 0 || !displayable(&self.plugin_name) || is_npu_plugin(&self.plugin_name) {
            return Err(Error::Unavailable);
        }
        let _guard = STORE_LOCK.lock().map_err(|_| Error::Storage)?;
        let Some(locked) = open_locked_dir(&self.config_root, false, false).map_err(|_| Error::Storage)? else {
            return Ok(Vec::new());
        };
        let Some(file) = load_at_for_mode(&locked.dir, self.owner, self.strict_consent).map_err(|_| Error::Storage)? else {
            return Ok(Vec::new());
        };
        let mut view = Vec::new();
        refresh_plugin_metadata(&mut view, &self.plugin_name, file.records.into_iter().map(|rec| {
            let origin = rec.origin();
            (rec, origin)
        }));
        let mut owned: Vec<_> = view.into_iter().map(|(record, _)| record).collect();
        owned.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.appid.cmp(&b.appid))
        });
        Ok(owned)
    }

    /// Remove ONLY shortcuts owned by this plugin (e.g. during plugin
    /// uninstall/cleanup), strictly preserving other plugins' shortcuts and
    /// never touching user-created shortcuts or Steam's `shortcuts.vdf`.
    #[allow(dead_code)]
    pub(super) fn remove_all_owned(&self) -> Result<usize, Error> {
        if self.preview_blocked() || self.owner == 0 || !displayable(&self.plugin_name) || is_npu_plugin(&self.plugin_name) {
            return Err(Error::Unavailable);
        }
        let _guard = STORE_LOCK.lock().map_err(|_| Error::Storage)?;
        let Some(locked) = open_locked_dir(&self.config_root, false, true).map_err(|_| Error::Storage)? else {
            return Ok(0);
        };
        let Some(mut file) = load_at_for_mode(&locked.dir, self.owner, self.strict_consent).map_err(|_| Error::Storage)? else {
            return Ok(0);
        };
        let removed = retain_after_plugin_removal(&mut file.records, &self.plugin_name, PluginShortcut::origin);
        if removed > 0 {
            save_at_for_mode(&locked.dir, self.owner, &file, self.strict_consent).map_err(|_| Error::Storage)?;
        }
        Ok(removed)
    }

    fn mutate_owned(&self, appid: u32, apply: impl FnOnce(&mut PluginShortcut)) -> Result<Value, Error> {
        let Some(locked) = open_locked_dir(&self.config_root, false, true).map_err(|_| Error::Storage)? else {
            return Err(Error::NotOwned);
        };
        let Some(mut file) = load_at_for_mode(&locked.dir, self.owner, self.strict_consent).map_err(|_| Error::Storage)? else {
            return Err(Error::NotOwned);
        };
        let Some(idx) = file.records.iter().position(|r| r.appid == appid && r.is_owned_by(&self.plugin_name))
            else { return Err(Error::NotOwned) };
        let mut next = file.records[idx].clone();
        apply(&mut next);
        if !next.desktop_entry.is_empty() {
            // Individual setters do not carry a new desktop_entry. Revalidate the
            // retained reference, too, before changing one of its profiles.
            let path = validate_user_desktop_entry(self.user_home.as_deref().ok_or(Error::Invalid)?, &next.desktop_entry)
                .ok_or(Error::Invalid)?;
            next.desktop_entry = path.file_name().and_then(|name| name.to_str()).ok_or(Error::Invalid)?.to_owned();
        }
        if next == file.records[idx] { return Ok(Value::Bool(true)); }
        // The exact same rule applies to the bulk update and individual setters.
        // Sibling plugins and old/unattributed rows confer no ownership.
        if file.records.iter().any(|r| r.appid != appid
            && shortcut_identity_matches(r, &self.plugin_name, &next.exe, &next.launch_options,
                &next.desktop_entry, self.user_home.as_deref())) {
            return Err(Error::Invalid);
        }
        file.records[idx] = next;
        save_at_for_mode(&locked.dir, self.owner, &file, self.strict_consent).map_err(|_| Error::Storage)?;
        Ok(Value::Bool(true))
    }
}

fn same_desktop_reference(stored: &str, requested: &str, home: Option<&Path>) -> bool {
    stored == requested || (!stored.is_empty() && !requested.is_empty()
        && home.and_then(|h| validate_user_desktop_entry(h, stored))
            .and_then(|path| path.file_name()?.to_str().map(str::to_owned))
            .as_deref() == Some(requested))
}

fn shortcut_identity_matches(
    row: &PluginShortcut, plugin: &str, exe: &str, args: &str, entry: &str, home: Option<&Path>,
) -> bool {
    row.is_owned_by(plugin) && row.launch_options == args &&
        if entry.is_empty() { row.desktop_entry.is_empty() && row.exe == exe }
        else { same_desktop_reference(&row.desktop_entry, entry, home) }
}

fn find_idempotent_match_mut<'a>(
    records: &'a mut [PluginShortcut], plugin: &str, exe: &str, args: &str, entry: &str, home: Option<&Path>,
) -> Result<Option<&'a mut PluginShortcut>, Error> {
    // Old stores may contain duplicate launcher identities. An Add must not
    // silently pick a sibling by row order and overwrite the wrong metadata.
    let mut matches = records.iter_mut().filter(|row| shortcut_identity_matches(row, plugin, exe, args, entry, home));
    let first = matches.next();
    if matches.next().is_some() { return Err(Error::Invalid); }
    Ok(first)
}

pub(super) fn is_shortcut_method(method: &str, args: &Value) -> bool {
    match method {
        "list_plugin_shortcuts"
        | "reload_plugin_shortcuts"
        | "add_shortcut"
        | "update_shortcut"
        | "set_shortcut_name"
        | "set_shortcut_exe"
        | "set_shortcut_start_dir"
        | "set_shortcut_icon"
        | "remove_shortcut" => true,
        "set_launch_options" => args.get("shortcut") == Some(&Value::Bool(true)),
        _ => false,
    }
}

pub(super) fn parse_request(method: &str, args: &Value) -> Result<Operation, Error> {
    parse_request_for_mode(method, args, ConsentMode::native().strict_consent())
}

fn parse_request_for_mode(method: &str, args: &Value, strict_consent: bool) -> Result<Operation, Error> {
    let obj = args.as_object().ok_or(Error::Invalid)?;
    match method {
        "reload_plugin_shortcuts" if obj.is_empty() => Ok(Operation::Reload),
        "list_plugin_shortcuts" => {
            if !obj.is_empty() {
                return Err(Error::Invalid);
            }
            Ok(Operation::List)
        }
        "add_shortcut" => {
            if !keys_allowed(
                obj,
                &["name", "exe", "start_dir", "launch_options", "icon", "desktop_entry"],
            ) {
                return Err(Error::Invalid);
            }
            let name = validate_name(obj.get("name").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            let exe = validate_exe(obj.get("exe").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            let start_dir = match obj.get("start_dir") {
                None => String::new(),
                Some(v) => validate_start_dir(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?,
            };
            let launch_options = match obj.get("launch_options") {
                None => String::new(),
                Some(v) => validate_launch_options_for_mode(
                    v.as_str().ok_or(Error::Invalid)?,
                    strict_consent,
                )
                .ok_or(Error::Invalid)?,
            };
            let icon = match obj.get("icon") {
                None => String::new(),
                Some(v) => validate_icon(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?,
            };
            let desktop_entry = match obj.get("desktop_entry") {
                None => String::new(),
                Some(v) => validate_desktop_entry(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?,
            };
            Ok(Operation::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            })
        }
        "update_shortcut" => {
            if !keys_allowed(
                obj,
                &[
                    "appid",
                    "name",
                    "exe",
                    "start_dir",
                    "launch_options",
                    "icon",
                    "desktop_entry",
                ],
            ) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let name = match obj.get("name") {
                None => None,
                Some(v) => Some(validate_name(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            let exe = match obj.get("exe") {
                None => None,
                Some(v) => Some(validate_exe(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            let start_dir = match obj.get("start_dir") {
                None => None,
                Some(v) => Some(validate_start_dir(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            let launch_options = match obj.get("launch_options") {
                None => None,
                Some(v) => Some(
                    validate_launch_options_for_mode(
                        v.as_str().ok_or(Error::Invalid)?,
                        strict_consent,
                    )
                    .ok_or(Error::Invalid)?,
                ),
            };
            let icon = match obj.get("icon") {
                None => None,
                Some(v) => Some(validate_icon(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            let desktop_entry = match obj.get("desktop_entry") {
                None => None,
                Some(v) => Some(validate_desktop_entry(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            if name.is_none()
                && exe.is_none()
                && start_dir.is_none()
                && launch_options.is_none()
                && icon.is_none()
                && desktop_entry.is_none()
            {
                return Err(Error::Invalid);
            }
            Ok(Operation::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
                desktop_entry,
            })
        }
        "set_shortcut_name" => {
            if obj.len() != 2 || !keys_allowed(obj, &["appid", "name"]) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let name = validate_name(obj.get("name").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            Ok(Operation::SetName { appid, name })
        }
        "set_shortcut_exe" => {
            if obj.len() != 2 || !keys_allowed(obj, &["appid", "exe"]) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let exe = validate_exe(obj.get("exe").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            Ok(Operation::SetExe { appid, exe })
        }
        "set_shortcut_start_dir" => {
            if obj.len() != 2 || !keys_allowed(obj, &["appid", "start_dir"]) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let start_dir = validate_start_dir(obj.get("start_dir").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            Ok(Operation::SetStartDir { appid, start_dir })
        }
        "set_shortcut_icon" => {
            if obj.len() != 2 || !keys_allowed(obj, &["appid", "icon"]) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let icon = validate_icon(obj.get("icon").and_then(Value::as_str).ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            Ok(Operation::SetIcon { appid, icon })
        }
        "set_launch_options" => {
            if obj.len() != 3 || !keys_allowed(obj, &["appid", "launch_options", "shortcut"]) {
                return Err(Error::Invalid);
            }
            if obj.get("shortcut") != Some(&Value::Bool(true)) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            let launch_options = validate_launch_options_for_mode(
                obj.get("launch_options").and_then(Value::as_str).ok_or(Error::Invalid)?,
                strict_consent,
            )
            .ok_or(Error::Invalid)?;
            Ok(Operation::SetLaunchOptions { appid, launch_options })
        }
        "remove_shortcut" => {
            if obj.len() != 1 || !keys_allowed(obj, &["appid"]) {
                return Err(Error::Invalid);
            }
            let appid = parse_shortcut_appid(obj.get("appid").ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            Ok(Operation::Remove { appid })
        }
        _ => Err(Error::Unavailable),
    }
}

fn keys_allowed(obj: &Map<String, Value>, allowed: &[&str]) -> bool {
    obj.keys().all(|k| allowed.contains(&k.as_str()))
}

fn parse_shortcut_appid(value: &Value) -> Option<u32> {
    let id = u32::try_from(value.as_u64()?).ok()?;
    valid_shortcut_id(id).then_some(id)
}

fn valid_shortcut_id(appid: u32) -> bool {
    appid > SHORTCUT_ID_BIT
}

fn canonical_matches(value: &str, validate: fn(&str) -> Option<String>) -> bool {
    validate(value).as_deref() == Some(value)
}

fn optional_canonical(value: &Option<String>, validate: fn(&str) -> Option<String>) -> bool {
    match value {
        None => true,
        Some(value) => canonical_matches(value, validate),
    }
}

fn canonical_launch_options(value: &str, strict_consent: bool) -> bool {
    validate_launch_options_for_mode(value, strict_consent).as_deref() == Some(value)
}

fn optional_canonical_launch_options(value: &Option<String>, strict_consent: bool) -> bool {
    match value {
        None => true,
        Some(value) => canonical_launch_options(value, strict_consent),
    }
}

fn operation_is_valid_for_mode(op: &Operation, strict_consent: bool) -> bool {
    match op {
        Operation::List | Operation::Reload => true,
        Operation::Add {
            name,
            exe,
            start_dir,
            launch_options,
            icon,
            desktop_entry,
        } => {
            canonical_matches(name, validate_name)
                && canonical_matches(exe, validate_exe)
                && canonical_matches(start_dir, validate_start_dir)
                && canonical_launch_options(launch_options, strict_consent)
                && canonical_matches(icon, validate_icon)
                && canonical_matches(desktop_entry, validate_desktop_entry)
        }
        Operation::Update {
            appid,
            name,
            exe,
            start_dir,
            launch_options,
            icon,
            desktop_entry,
        } => {
            valid_shortcut_id(*appid)
                && (name.is_some()
                    || exe.is_some()
                    || start_dir.is_some()
                    || launch_options.is_some()
                    || icon.is_some()
                    || desktop_entry.is_some())
                && optional_canonical(name, validate_name)
                && optional_canonical(exe, validate_exe)
                && optional_canonical(start_dir, validate_start_dir)
                && optional_canonical_launch_options(launch_options, strict_consent)
                && optional_canonical(icon, validate_icon)
                && optional_canonical(desktop_entry, validate_desktop_entry)
        }
        Operation::SetName { appid, name } => {
            valid_shortcut_id(*appid) && canonical_matches(name, validate_name)
        }
        Operation::SetExe { appid, exe } => {
            valid_shortcut_id(*appid) && canonical_matches(exe, validate_exe)
        }
        Operation::SetStartDir { appid, start_dir } => {
            valid_shortcut_id(*appid) && canonical_matches(start_dir, validate_start_dir)
        }
        Operation::SetIcon { appid, icon } => {
            valid_shortcut_id(*appid) && canonical_matches(icon, validate_icon)
        }
        Operation::SetLaunchOptions { appid, launch_options } => {
            valid_shortcut_id(*appid) && canonical_launch_options(launch_options, strict_consent)
        }
        Operation::Remove { appid } => valid_shortcut_id(*appid),
    }
}

fn validate_name(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_NAME_BYTES || raw.contains('\0') || has_invisible(raw) {
        return None;
    }
    let clean = title(raw)?;
    if clean.len() > MAX_NAME_BYTES
        || clean.contains("..")
        || clean.contains("&&")
        || clean.chars().any(|c| matches!(c, ';' | '|' | '`' | '$'))
    {
        return None;
    }
    Some(clean.to_owned())
}

fn owner_file_cstr(owner: u64) -> Result<CString, ()> {
    CString::new(format!("{}.json", owner_hash(owner))).map_err(|_| ())
}

fn hash_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

fn allocate_appid(owner: u64, plugin: &str, name: &str, exe: &str, existing: &[PluginShortcut]) -> Option<u32> {
    for attempt in 0u64..1024 {
        let mut h = Sha256::new();
        h.update(APPID_DOMAIN);
        h.update(owner.to_le_bytes());
        hash_str(&mut h, plugin);
        hash_str(&mut h, name);
        hash_str(&mut h, exe);
        h.update(attempt.to_le_bytes());
        let digest = h.finalize();
        let raw = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let candidate = (raw | SHORTCUT_ID_BIT).max(SHORTCUT_ID_BIT + 1);
        if !existing.iter().any(|r| r.appid == candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
fn validate_file(file: &StoredFile, owner: u64) -> Result<(), ()> {
    validate_file_for_mode(file, owner, ConsentMode::native().strict_consent())
}

fn validate_file_for_mode(file: &StoredFile, owner: u64, strict_consent: bool) -> Result<(), ()> {
    if owner == 0 || file.format != FORMAT_VERSION
        || file.owner_tag != owner_hash(owner)
        || file.records.len() > MAX_SHORTCUTS_TOTAL
    {
        return Err(());
    }
    let mut ids = HashSet::with_capacity(file.records.len());
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut desktop_entries = HashSet::new();
    for r in &file.records {
        // Preserve legacy rows in the private file, but never turn a missing
        // source tag into authority to list, overwrite or delete that row.
        let source_ok = r.source_plugin.is_empty() || r.source_plugin == r.plugin;
        if !valid_shortcut_id(r.appid)
            || !ids.insert(r.appid)
            || !displayable(&r.plugin)
            || is_npu_plugin(&r.plugin)
            || !source_ok
            || validate_name(&r.name).as_deref() != Some(r.name.as_str())
            || validate_exe(&r.exe).as_deref() != Some(r.exe.as_str())
            || validate_start_dir(&r.start_dir).as_deref() != Some(r.start_dir.as_str())
            || validate_launch_options_for_mode(&r.launch_options, strict_consent).as_deref()
                != Some(r.launch_options.as_str())
            || validate_icon(&r.icon).as_deref() != Some(r.icon.as_str())
            || validate_desktop_entry(&r.desktop_entry).as_deref() != Some(r.desktop_entry.as_str())
        {
            return Err(());
        }
        if let Some(key) = desktop_profile_key(&r.plugin, &r.desktop_entry, &r.launch_options)
            && !desktop_entries.insert(key)
        {
            return Err(());
        }
        let count = counts.entry(r.plugin.as_str()).or_insert(0);
        *count += 1;
        if *count > MAX_SHORTCUTS_PER_PLUGIN {
            return Err(());
        }
    }
    Ok(())
}

struct LockedDir {
    _root: OwnedFd,
    dir: OwnedFd,
}

impl Drop for LockedDir {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.dir.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn current_uid() -> libc::uid_t {
    unsafe { libc::geteuid() }
}

fn last_errno() -> Option<i32> {
    io::Error::last_os_error().raw_os_error()
}

fn fstat_fd(fd: &OwnedFd) -> Result<libc::stat, ()> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) } != 0 {
        return Err(());
    }
    Ok(unsafe { st.assume_init() })
}

fn fstatat_nofollow(dir: &OwnedFd, name: &CStr) -> Result<libc::stat, Option<i32>> {
    let mut st = MaybeUninit::<libc::stat>::uninit();
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(last_errno());
    }
    Ok(unsafe { st.assume_init() })
}

fn is_private_dir(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFDIR && st.st_uid == current_uid() && (st.st_mode & 0o077) == 0
}

fn is_private_file(st: &libc::stat) -> bool {
    (st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && st.st_uid == current_uid()
        && (st.st_mode & 0o077) == 0
        && st.st_nlink == 1
        && st.st_size >= 0
        && (st.st_size as u64) <= MAX_FILE_BYTES
}

/// The trusted root name comes from Aurora, but no path component is a grant
/// to follow a redirect. Create a missing directory only below a safe, owned
/// parent and always reopen it relative to the same pinned descriptor.
fn private_root_fd(path: &Path, create: bool) -> Result<Option<OwnedFd>, ()> {
    use std::path::Component;
    if !path.is_absolute() || path.parent().is_none() { return Err(()); }
    let mut parent: OwnedFd = fs::File::open("/").map_err(|_| ())?.into();
    for component in path.components() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(n) => CString::new(n.as_bytes()).map_err(|_| ())?,
            _ => return Err(()),
        };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let open = || unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        let mut raw = open();
        if raw < 0 && last_errno() == Some(libc::ENOENT) {
            if !create { return Ok(None); }
            let anchor = fstat_fd(&parent)?;
            if anchor.st_uid != current_uid() || anchor.st_mode & 0o022 != 0 { return Err(()); }
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0
                && last_errno() != Some(libc::EEXIST) { return Err(()); }
            raw = open();
        }
        if raw < 0 { return Err(()); }
        parent = unsafe { OwnedFd::from_raw_fd(raw) };
    }
    if !is_private_dir(&fstat_fd(&parent)?) { return Err(()); }
    Ok(Some(parent))
}

fn open_private_dir(path: &Path) -> Result<Option<OwnedFd>, ()> {
    private_root_fd(path, false)
}

fn open_private_subdir(parent: &OwnedFd, name: &CStr) -> Result<Option<(OwnedFd, libc::stat)>, ()> {
    let raw = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return if last_errno() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(())
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_dir(&st) {
        return Err(());
    }
    Ok(Some((fd, st)))
}

fn ensure_private_root(root: &Path) -> Result<OwnedFd, ()> {
    private_root_fd(root, true)?.ok_or(())
}

fn flock_fd(fd: &OwnedFd, exclusive: bool) -> Result<(), ()> {
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    loop {
        if unsafe { libc::flock(fd.as_raw_fd(), op) } == 0 {
            return Ok(());
        }
        if last_errno() != Some(libc::EINTR) {
            return Err(());
        }
    }
}

fn open_locked_dir(config_root: &Path, create: bool, exclusive: bool) -> Result<Option<LockedDir>, ()> {
    let root_fd = if create {
        ensure_private_root(config_root)?
    } else {
        let Some(fd) = open_private_dir(config_root)? else {
            return Ok(None);
        };
        fd
    };
    if create {
        let rc = unsafe { libc::mkdirat(root_fd.as_raw_fd(), SHORTCUTS_DIR.as_ptr(), 0o700) };
        if rc != 0 && last_errno() != Some(libc::EEXIST) {
            return Err(());
        }
    }
    let Some((dir_fd, opened)) = open_private_subdir(&root_fd, SHORTCUTS_DIR)? else {
        return Ok(None);
    };
    flock_fd(&dir_fd, exclusive)?;
    let locked = LockedDir {
        _root: root_fd,
        dir: dir_fd,
    };
    let root_st = fstat_fd(&locked._root)?;
    let live_st = fstat_fd(&locked.dir)?;
    let entry_st = fstatat_nofollow(&locked._root, SHORTCUTS_DIR).map_err(|_| ())?;
    if !is_private_dir(&root_st)
        || !is_private_dir(&live_st)
        || !is_private_dir(&entry_st)
        || live_st.st_nlink == 0
        || live_st.st_dev != opened.st_dev
        || live_st.st_ino != opened.st_ino
        || live_st.st_dev != entry_st.st_dev
        || live_st.st_ino != entry_st.st_ino
    {
        return Err(());
    }
    Ok(Some(locked))
}

fn load_at_for_mode(dir: &OwnedFd, owner: u64, strict_consent: bool) -> Result<Option<StoredFile>, ()> {
    let name = owner_file_cstr(owner)?;
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return if last_errno() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(())
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(&fd)?;
    if !is_private_file(&st) {
        return Err(());
    }
    let file = fs::File::from(fd);
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut data).map_err(|_| ())?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err(());
    }
    let parsed: StoredFile = serde_json::from_slice(&data).map_err(|_| ())?;
    validate_file_for_mode(&parsed, owner, strict_consent)?;
    Ok(Some(parsed))
}

fn unlink_at(dir: &OwnedFd, name: &CStr) {
    unsafe {
        libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
    }
}

fn save_at_for_mode(dir: &OwnedFd, owner: u64, file: &StoredFile, strict_consent: bool) -> Result<(), ()> {
    validate_file_for_mode(file, owner, strict_consent)?;
    let bytes = serde_json::to_vec(file).map_err(|_| ())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(());
    }
    let target = owner_file_cstr(owner)?;
    match fstatat_nofollow(dir, &target) {
        Ok(st) if is_private_file(&st) => {}
        Err(Some(libc::ENOENT)) => {}
        _ => return Err(()),
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = CString::new(format!(".tmp-{}-{seq}.json", std::process::id())).map_err(|_| ())?;
    let raw = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if raw < 0 {
        return Err(());
    }
    let mut handle = fs::File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    if handle.write_all(&bytes).is_err() || handle.sync_all().is_err() {
        drop(handle);
        unlink_at(dir, &tmp);
        return Err(());
    }
    drop(handle);
    if unsafe { libc::renameat(dir.as_raw_fd(), tmp.as_ptr(), dir.as_raw_fd(), target.as_ptr()) } != 0 {
        unlink_at(dir, &tmp);
        return Err(());
    }
    let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn test_ctx(root: &Path, owner: u64, plugin: &str) -> Context {
        Context {
            config_root: root.to_path_buf(),
            user_home: Some(root.to_path_buf()),
            check_preview: false,
            strict_consent: false,
            owner,
            plugin_name: plugin.to_owned(),
        }
    }

    fn test_ctx_strict(root: &Path, owner: u64, plugin: &str) -> Context {
        Context {
            strict_consent: true,
            ..test_ctx(root, owner, plugin)
        }
    }

    fn loaded_plugin(name: &str) -> Plugin {
        Plugin {
            name: name.into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        }
    }

    fn private_root() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let entries = dir.path().join(".local/share/applications");
        fs::create_dir_all(&entries).unwrap();
        for name in ["org.libretro.RetroArch.desktop", "armada-indie.desktop", "armada-app.desktop",
            "armada-emu-1.desktop", "armada-emu-2.desktop", "armada-store-1.desktop"] {
            fs::write(entries.join(name), b"[Desktop Entry]\nName=fixture\n").unwrap();
        }
        dir
    }

    #[test]
    fn idempotent_add_never_picks_an_ambiguous_or_foreign_launcher() {
        let row = |id, plugin: &str, source: &str| PluginShortcut {
            appid: SHORTCUT_ID_BIT | id, plugin: plugin.into(), source_plugin: source.into(),
            name: "Example".into(), exe: "/usr/bin/example".into(), start_dir: String::new(),
            launch_options: String::new(), icon: String::new(), desktop_entry: String::new(),
        };
        let mut records = vec![row(1, "A", ""), row(2, "B", "B"), row(3, "A", "A")];
        let find = |rs: &mut [PluginShortcut]| {
            find_idempotent_match_mut(rs, "A", "/usr/bin/example", "", "", None)
                .map(|r| r.map(|r| r.appid))
        };
        assert_eq!(find(&mut records[..2]), Ok(None));
        assert_eq!(find(&mut records), Ok(Some(SHORTCUT_ID_BIT | 3)));
        records.push(row(4, "A", "A"));
        assert_eq!(find(&mut records), Err(Error::Invalid));
        let empty = StoredFile { format: FORMAT_VERSION, owner_tag: owner_hash(0), records: vec![] };
        assert!(validate_file(&empty, 0).is_err());
        assert!(validate_file(&empty, 7).is_err());
    }

    #[test]
    fn context_gates_fixtures_read_only_npu_and_unverified_plugins() {
        let ok = loaded_plugin("Armada Emulation");
        assert!(Context::for_view(Some(42), &ok, false, false).is_some());
        assert!(Context::for_view(None, &ok, false, false).is_none());
        assert!(Context::for_view(Some(0), &ok, false, false).is_none());
        assert!(Context::for_view(Some(42), &ok, true, false).is_none());
        assert!(Context::for_view(Some(42), &ok, false, true).is_none());

        for name in [NPU, "odin3 npu power", "Odin3-NPU-Monitor"] {
            let npu = loaded_plugin(name);
            assert!(Context::for_view(Some(42), &npu, false, false).is_none());
        }

        let mut mismatch = loaded_plugin("Armada Store");
        mismatch.loaded_version = Some("2.0.0".into());
        assert!(Context::for_view(Some(42), &mismatch, false, false).is_none());

        let mut disabled = loaded_plugin("Armada Store");
        disabled.status = Status::Disabled;
        assert!(Context::for_view(Some(42), &disabled, false, false).is_none());
    }

    #[test]
    fn context_accepts_api_versions_0_1_2_3_and_rejects_v4_none_and_npu() {
        for version in [0u32, 1, 2, 3] {
            let mut plugin = loaded_plugin("Armada Emulation");
            plugin.api_version = Some(version);
            assert!(
                Context::for_view(Some(42), &plugin, false, false).is_some(),
                "expected api_version Some({version}) to be accepted"
            );

            let mut npu = loaded_plugin(NPU);
            npu.api_version = Some(version);
            assert!(
                Context::for_view(Some(42), &npu, false, false).is_none(),
                "Odin3 NPU Power must remain denied for api_version Some({version})"
            );
        }

        for rejected in [Some(4), None] {
            let mut plugin = loaded_plugin("Armada Emulation");
            plugin.api_version = rejected;
            assert!(
                Context::for_view(Some(42), &plugin, false, false).is_none(),
                "expected api_version {rejected:?} to be rejected"
            );
        }
    }

    #[test]
    fn validation_rejects_empty_names_path_traversal_bad_icons_and_shell_injection() {
        // Names
        for bad_name in [
            "",
            "   ",
            "../evil",
            "foo/bar",
            "foo\\bar",
            "game..name",
            "Name\nInject",
            "Name\u{202e}Spoof",
            "-flag",
            "https://example.invalid",
            "%command%",
        ] {
            assert!(validate_name(bad_name).is_none(), "expected reject name: {bad_name:?}");
        }
        assert_eq!(
            validate_name("  Super Mario World (USA)  ").as_deref(),
            Some("Super Mario World (USA)")
        );
        assert_eq!(validate_name("超级马里奥").as_deref(), Some("超级马里奥"));

        // Executables
        for bad_exe in [
            "",
            "retroarch",
            "./retroarch",
            "../bin/retroarch",
            "/home/deck/../etc/passwd",
            "/home/deck/./emu",
            "/home/deck//emu",
            "/home/deck/emu/",
            "/",
            "/etc/passwd",
            "/proc/self/exe",
            "/sys/kernel",
            "/dev/null",
            "/boot/vmlinuz",
            "/root/secret",
            "/usr/bin/sudo",
            "/usr/bin/pkexec",
            "/bin/su",
            "/home/deck/emu;rm -rf /",
            "/home/deck/emu\0bad",
            " /usr/bin/flatpak",
            "/home/deck\\emu",
        ] {
            assert!(validate_exe(bad_exe).is_none(), "expected reject exe: {bad_exe:?}");
        }
        assert_eq!(validate_exe("/usr/bin/flatpak").as_deref(), Some("/usr/bin/flatpak"));
        assert_eq!(
            validate_exe("/home/deck/Emulation/My Emulator (ARM64).AppImage").as_deref(),
            Some("/home/deck/Emulation/My Emulator (ARM64).AppImage")
        );

        // Start directories
        assert_eq!(validate_start_dir("").as_deref(), Some(""));
        assert_eq!(
            validate_start_dir("/home/deck/Emulation/").as_deref(),
            Some("/home/deck/Emulation")
        );
        for bad_dir in ["/", "//", "relative/dir", "/home/deck/../etc", "/etc/config", "/home/deck//roms/"] {
            assert!(validate_start_dir(bad_dir).is_none(), "expected reject dir: {bad_dir:?}");
        }

        // Icons
        assert_eq!(validate_icon("").as_deref(), Some(""));
        for good_icon in [
            "/home/deck/icons/snes.png",
            "/home/deck/icons/cover.JPG",
            "/home/deck/icons/art.webp",
            "/home/deck/icons/badge.ico",
        ] {
            assert_eq!(validate_icon(good_icon).as_deref(), Some(good_icon));
        }
        for bad_icon in [
            "snes.png",
            "/home/deck/../etc/icon.png",
            "/home/deck/.png",
            "/home/deck/icon.svg",
            "/home/deck/icon.sh",
            "/home/deck/icon",
            "/etc/icon.png",
            "https://example.invalid/icon.png",
            "data:image/png;base64,AAAA",
        ] {
            assert!(validate_icon(bad_icon).is_none(), "expected reject icon: {bad_icon:?}");
        }

        // Launch options
        assert_eq!(validate_launch_options("").as_deref(), Some(""));
        assert_eq!(
            validate_launch_options(
                r#"run org.libretro.RetroArch -L /home/deck/cores/snes.so "/home/deck/roms/Sonic & Knuckles.md""#
            )
            .as_deref(),
            Some(r#"run org.libretro.RetroArch -L /home/deck/cores/snes.so "/home/deck/roms/Sonic & Knuckles.md""#)
        );
        // Standalone Steam %command% tokens remain rejected in strict-consent mode
        // and accepted in default Steam-parity mode.
        for strict_only_command_args in [
            "PROTON_LOG=1 %command%",
            "%COMMAND%",
            "\"%command%\"",
        ] {
            assert!(
                validate_launch_options_strict(strict_only_command_args).is_none(),
                "expected strict mode to reject args: {strict_only_command_args:?}"
            );
            assert_eq!(
                validate_launch_options_for_mode(strict_only_command_args, false).as_deref(),
                Some(strict_only_command_args),
                "expected default Steam-parity mode to accept args: {strict_only_command_args:?}"
            );
        }
        for bad_args in [
            "--rom ../../etc/passwd",
            "--rom=../../../secret",
            "/home/deck/roms/../evil.sfc",
            "--flag; rm -rf /",
            "--flag && evil",
            "--flag | cat",
            "--flag > /tmp/out",
            "--flag $(id)",
            "--flag ${HOME}",
            "--flag `id`",
            "\"unterminated",
            "--flag\n--next",
            "--flag\u{202e}evil",
            "steam %command%",
            "/usr/bin/steamwebhelper %command%",
            "%command% %command%",
        ] {
            assert!(
                validate_launch_options(bad_args).is_none(),
                "expected reject args: {bad_args:?}"
            );
        }
    }

    #[test]
    fn parse_request_enforces_exact_shapes_and_shortcut_flag() {
        assert_eq!(parse_request("list_plugin_shortcuts", &json!({})), Ok(Operation::List));
        assert_eq!(
            parse_request("list_plugin_shortcuts", &json!({"extra": 1})),
            Err(Error::Invalid)
        );
        assert!(is_shortcut_method(
            "set_launch_options",
            &json!({"appid": 0x8000_0001u32, "launch_options": "--fullscreen", "shortcut": true})
        ));
        assert!(!is_shortcut_method(
            "set_launch_options",
            &json!({"appid": 10, "launch_options": "--fullscreen", "shortcut": false})
        ));
        // Real Steam AppIDs (< 0x8000_0000) are always rejected for shortcut mutations.
        assert_eq!(
            parse_request("remove_shortcut", &json!({"appid": 730})),
            Err(Error::Invalid)
        );
        // Empty no-op update is rejected.
        assert_eq!(
            parse_request("update_shortcut", &json!({"appid": 0x8000_0001u32})),
            Err(Error::Invalid)
        );
        // Unknown fields on add_shortcut are rejected.
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/retroarch", "plugin": "Spoofed"})
            ),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn plugin_shortcuts_are_strictly_isolated_by_plugin_and_owner_and_never_touch_vdf() {
        let tmp = private_root();
        let emu = test_ctx(tmp.path(), 76561198000000001, "Armada Emulation");
        let store = test_ctx(tmp.path(), 76561198000000001, "Armada Store");
        let other_owner = test_ctx(tmp.path(), 76561198000000002, "Armada Emulation");

        // Initially empty without creating any files.
        assert_eq!(emu.execute(Operation::List), Ok(json!([])));
        assert!(!tmp.path().join("decky-shortcuts").exists());

        // Armada Emulation adds a shortcut.
        let add_emu = parse_request(
            "add_shortcut",
            &json!({
                "name": "Super Mario World",
                "exe": "/usr/bin/flatpak",
                "start_dir": "/home/deck/Emulation/",
                "launch_options": r#"run org.libretro.RetroArch "/home/deck/Emulation/roms/smw.sfc""#,
                "icon": "/home/deck/Emulation/icons/smw.png"
            }),
        )
        .unwrap();
        let emu_id = emu.execute(add_emu).unwrap().as_u64().unwrap() as u32;
        assert!(emu_id > SHORTCUT_ID_BIT);

        // Armada Store adds its own shortcut.
        let add_store = parse_request(
            "add_shortcut",
            &json!({
                "name": "Open Source RPG",
                "exe": "/home/deck/Games/rpg/launch.sh"
            }),
        )
        .unwrap();
        let store_id = store.execute(add_store).unwrap().as_u64().unwrap() as u32;
        assert!(store_id > SHORTCUT_ID_BIT);
        assert_ne!(emu_id, store_id);

        // Each plugin lists ONLY its own attributed shortcuts; other owners see nothing.
        let emu_list = emu.execute(Operation::List).unwrap();
        assert_eq!(emu_list.as_array().unwrap().len(), 1);
        assert_eq!(emu_list[0]["appid"], emu_id);
        assert_eq!(emu_list[0]["plugin"], "Armada Emulation");
        assert_eq!(emu_list[0]["start_dir"], "/home/deck/Emulation");

        let store_list = store.execute(Operation::List).unwrap();
        assert_eq!(store_list.as_array().unwrap().len(), 1);
        assert_eq!(store_list[0]["appid"], store_id);
        assert_eq!(store_list[0]["plugin"], "Armada Store");

        assert_eq!(other_owner.execute(Operation::List), Ok(json!([])));

        // Cross-plugin update, rename, launch-option change, and deletion are ALL rejected!
        assert_eq!(
            store.execute(Operation::Remove { appid: emu_id }),
            Err(Error::NotOwned)
        );
        assert_eq!(
            store.execute(Operation::SetName {
                appid: emu_id,
                name: "Hijacked".into(),
            }),
            Err(Error::NotOwned)
        );
        assert_eq!(
            store.execute(Operation::SetLaunchOptions {
                appid: emu_id,
                launch_options: "--evil".into(),
            }),
            Err(Error::NotOwned)
        );
        assert_eq!(
            other_owner.execute(Operation::Remove { appid: emu_id }),
            Err(Error::NotOwned)
        );

        // Owner plugin can update its own shortcut cleanly.
        let upd = parse_request(
            "update_shortcut",
            &json!({
                "appid": emu_id,
                "name": "Super Mario World (Rev 1)",
                "icon": "/home/deck/Emulation/icons/smw_hd.webp"
            }),
        )
        .unwrap();
        assert_eq!(emu.execute(upd), Ok(Value::Bool(true)));
        assert_eq!(
            emu.execute(Operation::SetLaunchOptions {
                appid: emu_id,
                launch_options: "--fullscreen".into(),
            }),
            Ok(Value::Bool(true))
        );
        let updated = emu.execute(Operation::List).unwrap();
        assert_eq!(updated[0]["name"], "Super Mario World (Rev 1)");
        assert_eq!(updated[0]["icon"], "/home/deck/Emulation/icons/smw_hd.webp");
        assert_eq!(updated[0]["launch_options"], "--fullscreen");

        // Owner plugin removes ONLY its own shortcut; Armada Store's shortcut remains intact.
        assert_eq!(emu.execute(Operation::Remove { appid: emu_id }), Ok(Value::Bool(true)));
        assert_eq!(emu.execute(Operation::List), Ok(json!([])));
        assert_eq!(emu.execute(Operation::Remove { appid: emu_id }), Err(Error::NotOwned));
        assert_eq!(store.execute(Operation::List).unwrap().as_array().unwrap().len(), 1);

        // No shortcuts.vdf is ever created anywhere in the config root.
        assert!(!tmp.path().join("shortcuts.vdf").exists());
    }

    #[test]
    fn store_refuses_symlinks_and_world_readable_files() {
        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 77, "Armada Emulation");
        let outside = tmp.path().join("outside.json");
        fs::write(&outside, b"{}").unwrap();
        let store_dir = tmp.path().join("decky-shortcuts");
        fs::create_dir(&store_dir).unwrap();
        fs::set_permissions(&store_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let target = store_dir.join(format!("{}.json", owner_hash(77)));
        symlink(&outside, &target).unwrap();

        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));
        assert_eq!(
            ctx.execute(Operation::Add {
                name: "Test".into(),
                exe: "/usr/bin/retroarch".into(),
                start_dir: String::new(),
                launch_options: String::new(),
                icon: String::new(),
                desktop_entry: String::new(),
            }),
            Err(Error::Storage)
        );

        // Replace symlink with a world-readable regular file -> must also fail closed.
        fs::remove_file(&target).unwrap();
        fs::write(&target, b"{}").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));
    }

    #[test]
    fn canonical_args_are_deterministic_sorted_and_stable_for_permission_matching() {
        let add = parse_request(
            "add_shortcut",
            &json!({
                "icon": "/home/deck/icons/game.png",
                "launch_options": "--fullscreen --rom /home/deck/roms/game.sfc",
                "exe": "/usr/bin/flatpak",
                "name": "Game",
                "start_dir": "/home/deck/Emulation/"
            }),
        )
        .unwrap();
        assert_eq!(add.canonical_args(), add.canonical_args());
        assert_eq!(
            serde_json::to_string(&add.canonical_args()).unwrap(),
            r#"[{"exe":"/usr/bin/flatpak","icon":"/home/deck/icons/game.png","launch_options":"--fullscreen --rom /home/deck/roms/game.sfc","name":"Game","start_dir":"/home/deck/Emulation"}]"#
        );

        let minimal = parse_request(
            "add_shortcut",
            &json!({"name": "Game", "exe": "/usr/bin/flatpak", "start_dir": "", "icon": ""}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&minimal.canonical_args()).unwrap(),
            r#"[{"exe":"/usr/bin/flatpak","name":"Game"}]"#
        );
        let equivalent = parse_request(
            "add_shortcut",
            &json!({
                "name": "Game",
                "exe": "/usr/bin/flatpak",
                "start_dir": "",
                "launch_options": "",
                "icon": ""
            }),
        )
        .unwrap();
        assert_eq!(minimal.canonical_args(), equivalent.canonical_args());
        assert!(Operation::List.canonical_args().is_empty());

        let update = parse_request(
            "update_shortcut",
            &json!({
                "name": "Renamed",
                "exe": "/usr/bin/retroarch",
                "appid": 0x8000_0001u32,
                "icon": ""
            }),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&update.canonical_args()).unwrap(),
            r#"[{"appid":2147483649,"exe":"/usr/bin/retroarch","icon":"","name":"Renamed"}]"#
        );

        let ops = [
            parse_request("set_shortcut_name", &json!({"appid": 0x8000_0001u32, "name": "N"}))
                .unwrap(),
            parse_request(
                "set_shortcut_exe",
                &json!({"appid": 0x8000_0001u32, "exe": "/usr/bin/flatpak"}),
            )
            .unwrap(),
            parse_request(
                "set_shortcut_start_dir",
                &json!({"appid": 0x8000_0001u32, "start_dir": "/home/deck"}),
            )
            .unwrap(),
            parse_request(
                "set_shortcut_icon",
                &json!({"appid": 0x8000_0001u32, "icon": "/home/deck/i.png"}),
            )
            .unwrap(),
            parse_request(
                "set_launch_options",
                &json!({
                    "appid": 0x8000_0001u32,
                    "launch_options": "--fullscreen",
                    "shortcut": true
                }),
            )
            .unwrap(),
            parse_request("remove_shortcut", &json!({"appid": 0x8000_0001u32})).unwrap(),
        ];
        for op in &ops {
            let first = serde_json::to_string(&op.canonical_args()).unwrap();
            assert_eq!(first, serde_json::to_string(&op.canonical_args()).unwrap());
            let args = op.canonical_args();
            let Value::Object(map) = &args[0] else {
                panic!("canonical args must be one object");
            };
            let keys: Vec<&String> = map.keys().collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(keys, sorted);
        }
    }

    #[test]
    fn validation_rejects_controls_nul_metacharacters_command_injection_and_oversized_inputs() {
        let long_name = "A".repeat(MAX_NAME_BYTES + 1);
        let bad_names = [
            "Evil\0Name".to_owned(),
            "Evil\tName".to_owned(),
            "Evil\rName".to_owned(),
            "Evil\u{0007}Name".to_owned(),
            "Evil;id".to_owned(),
            "Evil|cat".to_owned(),
            "Evil`id`".to_owned(),
            "Evil$(id)".to_owned(),
            "Evil && id".to_owned(),
            "Evil\u{00a0}Name".to_owned(),
            long_name,
        ];
        for bad in &bad_names {
            assert!(validate_name(bad).is_none(), "expected reject name: {bad:?}");
        }
        assert_eq!(validate_name("Sonic & Knuckles").as_deref(), Some("Sonic & Knuckles"));

        let mut bad_exes: Vec<String> = [
            "relative/exe",
            "~//evil",
            "/home/deck/exe\0",
            "/home/deck/exe\n",
            "/home/deck/exe\t",
            "/home/deck/%command%",
            "/home/deck/{a,b}",
            "/home/deck/exe!id",
            "/home/deck/exe#comment",
            "/home/deck/$(id)",
            "/bin/sh",
            "/usr/bin/bash",
            "/usr/bin/env",
            "/home/deck/exe ",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        bad_exes.push(format!("/home/deck/{}", "a".repeat(MAX_PATH_BYTES + 1)));
        for bad in &bad_exes {
            assert!(validate_exe(bad).is_none(), "expected reject exe: {bad:?}");
        }
        for good in [
            "/usr/bin/flatpak",
            "/home/deck/Emulation/My Emulator (ARM64).AppImage",
            "/home/deck/Games/ゲーム/launch.sh",
        ] {
            assert_eq!(validate_exe(good).as_deref(), Some(good));
        }

        for bad_dir in [
            "relative/dir",
            "/home/deck/dir\0",
            "/home/deck/dir\n",
            "/home/deck/%command%",
            "/home/deck/dir#x",
            "/home/deck/../etc",
        ] {
            assert!(validate_start_dir(bad_dir).is_none(), "expected reject dir: {bad_dir:?}");
        }
        let long_dir = format!("/home/deck/{}", "a".repeat(MAX_PATH_BYTES + 1));
        assert!(validate_start_dir(&long_dir).is_none());
        assert_eq!(
            validate_start_dir("/home/deck/Emulation/").as_deref(),
            Some("/home/deck/Emulation")
        );

        for bad_icon in [
            "icon.png",
            "/home/deck/icon.png\0",
            "/home/deck/%command%.png",
            "/home/deck/../icon.png",
            "/home/deck/icon.svg",
            "/home/deck/icon.png ",
        ] {
            assert!(validate_icon(bad_icon).is_none(), "expected reject icon: {bad_icon:?}");
        }
        assert_eq!(
            validate_icon("/home/deck/icons/Cover.JPEG").as_deref(),
            Some("/home/deck/icons/Cover.JPEG")
        );

        for bad_args in [
            "flag\0value",
            "flag\tvalue",
            "flag\rvalue",
            "$HOME",
            "${HOME}",
            "--flag $1",
            "--flag \\; id",
            "--flag *",
            "--flag ?",
            "--flag ~/secret",
            "--flag (id)",
            "--flag {a,b}",
            "--flag [a]",
            "--flag !",
            "--flag #comment",
            "--opt=%command%",
            "foo%COMMAND%bar",
            "\"pre%command%post\"",
            "--rom=..",
            "..=value",
            "unterminated \"quote",
        ] {
            assert!(
                validate_launch_options(bad_args).is_none(),
                "expected reject args: {bad_args:?}"
            );
        }
        assert_eq!(
            validate_launch_options("--fullscreen -L /home/deck/cores/snes.so").as_deref(),
            Some("--fullscreen -L /home/deck/cores/snes.so")
        );
        assert_eq!(
            validate_launch_options("'single quoted ; | &'").as_deref(),
            Some("'single quoted ; | &'")
        );

        let at_limit = "a".repeat(MAX_ARGS_BYTES);
        assert_eq!(validate_launch_options(&at_limit).as_deref(), Some(at_limit.as_str()));
        let over_limit = "a".repeat(MAX_ARGS_BYTES + 1);
        assert!(validate_launch_options(&over_limit).is_none());

        let max_tokens = (0..MAX_ARGS_TOKENS)
            .map(|i| format!("-a{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(validate_launch_options(&max_tokens).is_some());
        let over_tokens = (0..=MAX_ARGS_TOKENS)
            .map(|i| format!("-a{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(validate_launch_options(&over_tokens).is_none());
    }

    #[test]
    fn parse_request_and_execute_fail_closed_on_invalid_inputs() {
        assert_eq!(parse_request("list_plugin_shortcuts", &json!([])), Err(Error::Invalid));
        assert_eq!(
            parse_request("remove_shortcut", &json!({"appid": 0x8000_0000u32})),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request("remove_shortcut", &json!({"appid": 0x8000_0001u32})),
            Ok(Operation::Remove { appid: 0x8000_0001 })
        );
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "relative/bin"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game\0", "exe": "/usr/bin/flatpak"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request_for_mode(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/flatpak", "launch_options": "%command%"}),
                true
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/flatpak", "launch_options": "--opt=%command%"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/flatpak", "launch_options": "steam %command%"})
            ),
            Err(Error::Invalid)
        );
        let oversized = format!("--flag {}", "x".repeat(MAX_ARGS_BYTES + 1));
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/flatpak", "launch_options": oversized})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "update_shortcut",
                &json!({"appid": 0x8000_0001u32, "exe": "/bin/sh"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "set_launch_options",
                &json!({"appid": 0x8000_0001u32, "launch_options": "--fullscreen"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "set_shortcut_icon",
                &json!({"appid": 0x8000_0001u32, "icon": "/home/deck/icon.svg"})
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({"name": "Game", "exe": "/usr/bin/flatpak", "start_dir": 5})
            ),
            Err(Error::Invalid)
        );

        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 42, "Armada Emulation");
        assert_eq!(
            ctx.execute(Operation::Add {
                name: "Game".into(),
                exe: "../relative".into(),
                start_dir: String::new(),
                launch_options: String::new(),
                icon: String::new(),
                desktop_entry: String::new(),
            }),
            Err(Error::Invalid)
        );
        assert!(!tmp.path().join("decky-shortcuts").exists());
        assert_eq!(
            ctx.execute(Operation::SetName { appid: 1, name: "X".into() }),
            Err(Error::Invalid)
        );
        let strict_ctx = test_ctx_strict(tmp.path(), 42, "Armada Emulation");
        assert_eq!(
            strict_ctx.execute(Operation::SetLaunchOptions {
                appid: 0x8000_0001,
                launch_options: "%command%".into(),
            }),
            Err(Error::Invalid)
        );
        assert_eq!(
            ctx.execute(Operation::SetLaunchOptions {
                appid: 0x8000_0001,
                launch_options: "--opt=%command%".into(),
            }),
            Err(Error::Invalid)
        );
        assert_eq!(
            ctx.execute(Operation::SetLaunchOptions {
                appid: 0x8000_0001,
                launch_options: "steam %command%".into(),
            }),
            Err(Error::Invalid)
        );
        assert_eq!(
            ctx.execute(Operation::Add {
                name: "Game".into(),
                exe: "/usr/bin/flatpak".into(),
                start_dir: "/home/deck/Emulation/".into(),
                launch_options: " --fullscreen".into(),
                icon: String::new(),
                desktop_entry: String::new(),
            }),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn steam_shortcuts_vdf_is_never_read_modified_or_created() {
        let tmp = private_root();
        let root_vdf = tmp.path().join("shortcuts.vdf");
        let root_bytes = b"\x00shortcuts-root-sentinel\xff";
        fs::write(&root_vdf, root_bytes).unwrap();

        let userdata = tmp.path().join("userdata/123/config");
        fs::create_dir_all(&userdata).unwrap();
        let steam_vdf = userdata.join("shortcuts.vdf");
        let steam_bytes = b"steam-userdata-shortcuts-sentinel";
        fs::write(&steam_vdf, steam_bytes).unwrap();

        let ctx = test_ctx(tmp.path(), 42, "Armada Emulation");
        assert_eq!(ctx.execute(Operation::List), Ok(json!([])));
        let add = parse_request(
            "add_shortcut",
            &json!({
                "name": "Game",
                "exe": "/usr/bin/flatpak",
                "launch_options": "run org.libretro.RetroArch"
            }),
        )
        .unwrap();
        let id = ctx.execute(add).unwrap().as_u64().unwrap() as u32;
        assert_eq!(
            ctx.execute(Operation::SetName { appid: id, name: "Renamed".into() }),
            Ok(Value::Bool(true))
        );
        assert_eq!(
            ctx.execute(Operation::SetLaunchOptions {
                appid: id,
                launch_options: "--fullscreen".into(),
            }),
            Ok(Value::Bool(true))
        );
        assert_eq!(ctx.execute(Operation::List).unwrap().as_array().unwrap().len(), 1);
        assert_eq!(ctx.execute(Operation::Remove { appid: id }), Ok(Value::Bool(true)));
        assert_eq!(ctx.execute(Operation::List), Ok(json!([])));

        assert_eq!(fs::read(&root_vdf).unwrap(), root_bytes.to_vec());
        assert_eq!(fs::read(&steam_vdf).unwrap(), steam_bytes.to_vec());
        assert!(!tmp.path().join("decky-shortcuts/shortcuts.vdf").exists());
        let entries: Vec<_> = fs::read_dir(tmp.path().join("decky-shortcuts"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].to_str().unwrap(),
            format!("{}.json", owner_hash(42))
        );
    }

    #[test]
    fn stored_store_rejects_tampered_or_noncanonical_records() {
        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 99, "Armada Emulation");
        let add = parse_request(
            "add_shortcut",
            &json!({"name": "Game", "exe": "/usr/bin/flatpak"}),
        )
        .unwrap();
        let id = ctx.execute(add).unwrap().as_u64().unwrap() as u32;
        let store_file = tmp
            .path()
            .join("decky-shortcuts")
            .join(format!("{}.json", owner_hash(99)));
        let mut value: Value = serde_json::from_slice(&fs::read(&store_file).unwrap()).unwrap();

        let strict_ctx = test_ctx_strict(tmp.path(), 99, "Armada Emulation");
        value["records"][0]["launch_options"] = json!("%command%");
        fs::write(&store_file, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(strict_ctx.execute(Operation::List), Err(Error::Storage));
        assert_eq!(ctx.execute(Operation::List).unwrap()[0]["launch_options"], json!("%command%"));

        value["records"][0]["launch_options"] = json!("--opt=%command%");
        fs::write(&store_file, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));

        value["records"][0]["launch_options"] = json!("steam %command%");
        fs::write(&store_file, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));

        value["records"][0]["launch_options"] = json!("");
        value["records"][0]["exe"] = json!("relative/bin");
        fs::write(&store_file, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));

        value["records"][0]["exe"] = json!("/usr/bin/flatpak");
        fs::write(&store_file, serde_json::to_vec(&value).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        let listed = ctx.execute(Operation::List).unwrap();
        assert_eq!(listed[0]["appid"], id);
        assert_eq!(listed[0]["source_plugin"], "Armada Emulation");
    }

    #[test]
    fn plugin_shortcut_provenance_and_desktop_entry_validation() {
        // Spoofing source_plugin or plugin in client args is always rejected.
        assert_eq!(
            parse_request(
                "add_shortcut",
                &json!({
                    "name": "Game",
                    "exe": "/usr/bin/flatpak",
                    "source_plugin": "Spoofed"
                })
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            parse_request(
                "update_shortcut",
                &json!({
                    "appid": 0x8000_0001u32,
                    "source_plugin": "Spoofed"
                })
            ),
            Err(Error::Invalid)
        );

        // Valid desktop_entry values (freedesktop ID or absolute .desktop path).
        assert_eq!(validate_desktop_entry("").as_deref(), Some(""));
        assert_eq!(
            validate_desktop_entry("org.libretro.RetroArch.desktop").as_deref(),
            Some("org.libretro.RetroArch.desktop")
        );
        assert_eq!(
            validate_desktop_entry("/home/deck/.local/share/applications/armada-rpg.desktop").as_deref(),
            Some("/home/deck/.local/share/applications/armada-rpg.desktop")
        );
        for bad_de in [
            ".desktop",
            "game.sh",
            "../evil.desktop",
            "/etc/evil.desktop",
            "/home/deck/../etc/evil.desktop",
            "evil;rm.desktop",
            "https://example.invalid/game.desktop",
            "/home/deck/game.desktop ",
        ] {
            assert!(
                validate_desktop_entry(bad_de).is_none(),
                "expected reject desktop_entry: {bad_de:?}"
            );
        }

        let tmp = private_root();
        let emu = test_ctx(tmp.path(), 76561198000000010, "Armada Emulation");
        let store = test_ctx(tmp.path(), 76561198000000010, "Armada Store");

        let add_emu = parse_request(
            "add_shortcut",
            &json!({
                "name": "Chrono Trigger",
                "exe": "/usr/bin/flatpak",
                "launch_options": r#"run org.libretro.RetroArch "/home/deck/roms/ct.sfc""#,
                "desktop_entry": "org.libretro.RetroArch.desktop"
            }),
        )
        .unwrap();
        let emu_id = emu.execute(add_emu).unwrap().as_u64().unwrap() as u32;

        let add_store = parse_request(
            "add_shortcut",
            &json!({
                "name": "Armada Indie",
                "exe": "/home/deck/Games/indie/run.sh",
                "desktop_entry": tmp.path().join(".local/share/applications/armada-indie.desktop")
            }),
        )
        .unwrap();
        let store_id = store.execute(add_store).unwrap().as_u64().unwrap() as u32;

        let emu_owned = emu.list_owned().unwrap();
        assert_eq!(emu_owned.len(), 1);
        assert_eq!(emu_owned[0].appid, emu_id);
        assert_eq!(emu_owned[0].plugin, "Armada Emulation");
        assert_eq!(emu_owned[0].source_plugin, "Armada Emulation");
        assert_eq!(emu_owned[0].desktop_entry, "org.libretro.RetroArch.desktop");
        assert!(emu_owned[0].has_explicit_provenance());

        let store_owned = store.list_owned().unwrap();
        assert_eq!(store_owned.len(), 1);
        assert_eq!(store_owned[0].appid, store_id);
        assert_eq!(store_owned[0].source_plugin, "Armada Store");
        assert_eq!(
            store_owned[0].desktop_entry,
            "armada-indie.desktop"
        );

        // Tampering source_plugin on disk to disagree with plugin must fail closed.
        let store_file = tmp
            .path()
            .join("decky-shortcuts")
            .join(format!("{}.json", owner_hash(76561198000000010)));
        let mut raw: Value = serde_json::from_slice(&fs::read(&store_file).unwrap()).unwrap();
        raw["records"][0]["source_plugin"] = json!("Different Plugin");
        fs::write(&store_file, serde_json::to_vec(&raw).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(emu.execute(Operation::List), Err(Error::Storage));

        // Missing source remains unattributed; a reload does not grant ownership.
        raw["records"][0].as_object_mut().unwrap().remove("source_plugin");
        fs::write(&store_file, serde_json::to_vec(&raw).unwrap()).unwrap();
        fs::set_permissions(&store_file, fs::Permissions::from_mode(0o600)).unwrap();
        let before = fs::read(&store_file).unwrap();
        assert!(emu.list_owned().unwrap().is_empty());
        assert_eq!(emu.remove_all_owned(), Ok(0));
        assert_eq!(fs::read(&store_file).unwrap(), before);
        assert_eq!(store.list_owned().unwrap().len(), 1);
    }

    #[test]
    fn identical_owned_metadata_retry_does_not_replace_the_private_store() {
        use std::os::unix::fs::MetadataExt;
        let tmp = private_root();
        let owner = 42;
        let store = test_ctx(tmp.path(), owner, "Armada Store");
        let emu = test_ctx(tmp.path(), owner, "Armada Emulation");
        let add = parse_request("add_shortcut", &json!({"name": "Fixture", "exe": "/usr/bin/retroarch"})).unwrap();
        let appid = store.execute(add).unwrap().as_u64().unwrap() as u32;
        let path = tmp.path().join("decky-shortcuts").join(format!("{}.json", owner_hash(owner)));
        let before = fs::metadata(&path).unwrap().ino();
        for method in ["update_shortcut", "set_shortcut_name"] {
            let op = parse_request(method, &json!({"appid": appid, "name": "Fixture"})).unwrap();
            assert_eq!(emu.execute(op.clone()), Err(Error::NotOwned));
            assert_eq!(store.execute(op), Ok(Value::Bool(true)));
            assert_eq!(fs::metadata(&path).unwrap().ino(), before);
        }
        let rows = store.list_owned().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_owned_by("Armada Store"));
        assert!(emu.list_owned().unwrap().is_empty());
    }

    #[test]
    fn idempotent_reload_and_failed_retry_never_create_duplicate_shortcuts() {
        let tmp = private_root();
        let emu = test_ctx(tmp.path(), 76561198000000020, "Armada Emulation");
        let store = test_ctx(tmp.path(), 76561198000000020, "Armada Store");

        // Exact retry without desktop_entry returns the same appid and creates 0 duplicates.
        let rom_a = parse_request(
            "add_shortcut",
            &json!({
                "name": "Super Metroid",
                "exe": "/usr/bin/flatpak",
                "start_dir": "/home/deck/Emulation/",
                "launch_options": r#"run org.libretro.RetroArch "/home/deck/roms/sm.sfc""#,
                "icon": "/home/deck/icons/sm.png"
            }),
        )
        .unwrap();
        let id_first = emu.execute(rom_a.clone()).unwrap().as_u64().unwrap() as u32;
        let id_retry_1 = emu.execute(rom_a.clone()).unwrap().as_u64().unwrap() as u32;
        let id_retry_2 = emu.execute(rom_a).unwrap().as_u64().unwrap() as u32;
        assert_eq!(id_first, id_retry_1);
        assert_eq!(id_first, id_retry_2);
        assert_eq!(emu.list_owned().unwrap().len(), 1);

        // Distinct ROM sharing the same emulator binary creates a second distinct entry.
        let rom_b = parse_request(
            "add_shortcut",
            &json!({
                "name": "Link to the Past",
                "exe": "/usr/bin/flatpak",
                "start_dir": "/home/deck/Emulation/",
                "launch_options": r#"run org.libretro.RetroArch "/home/deck/roms/alttp.sfc""#
            }),
        )
        .unwrap();
        let id_b = emu.execute(rom_b).unwrap().as_u64().unwrap() as u32;
        assert_ne!(id_first, id_b);
        assert_eq!(emu.list_owned().unwrap().len(), 2);

        // Retry with desktop_entry after a simulated failed reload updates in place with 0 duplicates.
        let store_initial = parse_request(
            "add_shortcut",
            &json!({
                "name": "Store App",
                "exe": "/home/deck/Games/app/start.sh",
                "desktop_entry": tmp.path().join(".local/share/applications/armada-app.desktop"),
                "icon": "/home/deck/icons/v1.png"
            }),
        )
        .unwrap();
        let store_id_1 = store.execute(store_initial).unwrap().as_u64().unwrap() as u32;

        // Simulated reload/retry with refreshed icon/name for the same desktop_entry.
        let store_retry = parse_request(
            "add_shortcut",
            &json!({
                "name": "Store App (Updated)",
                "exe": "/home/deck/Games/app/start.sh",
                "desktop_entry": tmp.path().join(".local/share/applications/armada-app.desktop"),
                "icon": "/home/deck/icons/v2.png"
            }),
        )
        .unwrap();
        let store_id_2 = store.execute(store_retry).unwrap().as_u64().unwrap() as u32;
        assert_eq!(store_id_1, store_id_2);
        let store_list = store.list_owned().unwrap();
        assert_eq!(store_list.len(), 1);
        assert_eq!(store_list[0].name, "Store App (Updated)");
        assert_eq!(store_list[0].icon, "/home/deck/icons/v2.png");
        assert_eq!(store_list[0].source_plugin, "Armada Store");
    }

    #[test]
    fn removing_plugin_shortcuts_preserves_user_shortcuts_other_plugins_and_steam_vdf() {
        let tmp = private_root();
        let steam_root = tmp.path().join("steam");
        let vdf_dir = steam_root.join("userdata/101/config");
        fs::create_dir_all(&vdf_dir).unwrap();
        let vdf_path = vdf_dir.join("shortcuts.vdf");

        // Build a real binary KeyValues shortcuts.vdf with a user-created shortcut.
        let mut vdf_bytes = Vec::new();
        vdf_bytes.push(0x00);
        vdf_bytes.extend_from_slice(b"shortcuts\0");
        vdf_bytes.push(0x00);
        vdf_bytes.extend_from_slice(b"0\0");
        vdf_bytes.push(0x02);
        vdf_bytes.extend_from_slice(b"appid\0");
        vdf_bytes.extend_from_slice(&(0x8000_1234u32 as i32).to_le_bytes());
        vdf_bytes.push(0x01);
        vdf_bytes.extend_from_slice(b"AppName\0User Custom Game\0");
        vdf_bytes.push(0x01);
        vdf_bytes.extend_from_slice(b"Exe\0\"/home/deck/UserGames/custom.sh\"\0");
        vdf_bytes.extend_from_slice(&[0x08, 0x08, 0x08]);
        fs::write(&vdf_path, &vdf_bytes).unwrap();
        let vdf_hash_before = Sha256::digest(&vdf_bytes).to_vec();

        let emu = test_ctx(tmp.path(), 76561198000000030, "Armada Emulation");
        let store = test_ctx(tmp.path(), 76561198000000030, "Armada Store");
        let npu = test_ctx(tmp.path(), 76561198000000030, NPU);

        // NPU plugin remains strictly read-only / blocked.
        assert_eq!(npu.remove_all_owned(), Err(Error::Unavailable));
        assert_eq!(npu.list_owned(), Err(Error::Unavailable));

        let emu_1 = emu
            .execute(
                parse_request(
                    "add_shortcut",
                    &json!({
                        "name": "Emu Game 1",
                        "exe": "/usr/bin/flatpak",
                        "launch_options": "run org.libretro.RetroArch /home/deck/roms/1.sfc",
                        "desktop_entry": "armada-emu-1.desktop"
                    }),
                )
                .unwrap(),
            )
            .unwrap()
            .as_u64()
            .unwrap() as u32;
        let _emu_2 = emu
            .execute(
                parse_request(
                    "add_shortcut",
                    &json!({
                        "name": "Emu Game 2",
                        "exe": "/usr/bin/flatpak",
                        "launch_options": "run org.libretro.RetroArch /home/deck/roms/2.sfc",
                        "desktop_entry": "armada-emu-2.desktop"
                    }),
                )
                .unwrap(),
            )
            .unwrap()
            .as_u64()
            .unwrap() as u32;
        let store_1 = store
            .execute(
                parse_request(
                    "add_shortcut",
                    &json!({
                        "name": "Store Game 1",
                        "exe": "/home/deck/Games/store1/run.sh",
                        "desktop_entry": "armada-store-1.desktop"
                    }),
                )
                .unwrap(),
            )
            .unwrap()
            .as_u64()
            .unwrap() as u32;

        // Combined library view with user-created shortcuts + plugin-created shortcuts.
        let user_shortcuts = local::shortcuts::load(&steam_root, Some(101));
        assert_eq!(user_shortcuts.len(), 1);
        assert_eq!(user_shortcuts[0].name, "User Custom Game");

        let mut combined: Vec<(String, ShortcutOrigin)> = vec![(
            user_shortcuts[0].name.clone(),
            ShortcutOrigin::UserCreated,
        )];
        for rec in emu.list_owned().unwrap().into_iter().chain(store.list_owned().unwrap()) {
            combined.push((
                rec.name,
                ShortcutOrigin::Plugin {
                    source_plugin: rec.source_plugin,
                    desktop_entry: rec.desktop_entry,
                },
            ));
        }
        assert_eq!(combined.len(), 4);

        // Removing Armada Emulation removes ONLY Armada Emulation entries in both store and combined view.
        assert_eq!(emu.remove_all_owned(), Ok(2));
        assert_eq!(emu.remove_all_owned(), Ok(0));
        assert!(emu.list_owned().unwrap().is_empty());
        assert_eq!(emu.execute(Operation::Remove { appid: emu_1 }), Err(Error::NotOwned));

        // Armada Store shortcut is strictly preserved.
        let store_remaining = store.list_owned().unwrap();
        assert_eq!(store_remaining.len(), 1);
        assert_eq!(store_remaining[0].appid, store_1);

        let removed_from_combined =
            retain_after_plugin_removal(&mut combined, "Armada Emulation", |(_, origin)| origin.clone());
        assert_eq!(removed_from_combined, 2);
        assert_eq!(combined.len(), 2);
        assert_eq!(combined[0].0, "User Custom Game");
        assert_eq!(combined[0].1, ShortcutOrigin::UserCreated);
        assert_eq!(combined[1].0, "Store Game 1");

        // Steam's shortcuts.vdf is strictly untouched (byte-for-byte & SHA-256 identical).
        let vdf_after = fs::read(&vdf_path).unwrap();
        assert_eq!(vdf_after, vdf_bytes);
        assert_eq!(Sha256::digest(&vdf_after).as_slice(), vdf_hash_before.as_slice());
        assert_eq!(local::shortcuts::load(&steam_root, Some(101)), user_shortcuts);
    }

    #[test]
    fn owner_executable_and_original_argv_survive_renames_and_owned_updates() {
        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 42, "Armada Emulation");
        let peer = test_ctx(tmp.path(), 42, "Armada Store");
        let add = |ctx: &Context, name: &str, dir: &str, options: &str| ctx.execute(
            parse_request("add_shortcut", &json!({"name":name,"exe":"/usr/bin/flatpak",
                "start_dir":dir,"launch_options":options})).unwrap());
        let first = add(&ctx, "Old label", "/tmp/a", r#"run "a b""#).unwrap();
        assert_eq!(add(&ctx, "New label", "/tmp/b", r#"run "a b""#).unwrap(), first);
        let other = add(&ctx, "New label", "/tmp/b", "run a b").unwrap();
        assert_ne!(other, first);
        let sibling = add(&peer, "New label", "/tmp/b", r#"run "a b""#).unwrap();
        assert_eq!(ctx.execute(parse_request("update_shortcut", &json!({"appid":first,
            "launch_options":"run a b"})).unwrap()), Err(Error::Invalid));
        let reloaded = ctx.execute(Operation::Reload).unwrap();
        assert_eq!(reloaded.as_array().unwrap().len(), 2);
        assert_eq!(ctx.execute(Operation::Reload).unwrap(), reloaded);
        let id = first.as_u64().unwrap() as u32;
        assert_eq!(peer.execute(Operation::Remove { appid:id }), Err(Error::NotOwned));
        assert_eq!(ctx.execute(Operation::Remove { appid:id }), Ok(json!(true)));
        assert_eq!(ctx.execute(Operation::Remove { appid:id }), Err(Error::NotOwned));
        assert_eq!(peer.execute(Operation::Reload).unwrap()[0]["appid"], sibling);
    }

    #[test]
    fn desktop_profiles_roundtrip_without_collapsing_argv_or_expanding_ownership() {
        let tmp = private_root();
        let host = test_ctx(tmp.path(), 42, "Armada Emulation");
        let peer = test_ctx(tmp.path(), 42, "Armada Store");
        let other = test_ctx(tmp.path(), 43, "Armada Emulation");
        let entry = "armada-emu-1.desktop";
        let absolute = tmp.path().join(".local/share/applications").join(entry);
        let add = |ctx: &Context, entry: &str, args: &str| ctx.execute(parse_request("add_shortcut",
            &json!({"name":"Profile", "exe":"/usr/bin/flatpak", "desktop_entry":entry, "launch_options":args})).unwrap());
        let a = r#"--title "中文 游戏""#;
        let b = "--title 中文 游戏";
        let first = add(&host, entry, a).unwrap();
        let second = add(&host, entry, b).unwrap();
        assert_ne!(first, second);
        assert_eq!(add(&host, absolute.to_str().unwrap(), a), Ok(first.clone()));
        assert_eq!(add(&host, entry, b), Ok(second.clone()));
        // The two launch profiles survive the shared reader with their exact
        // argument strings and provenance. Reload is metadata-only.
        let store = tmp.path().join("decky-shortcuts").join(format!("{}.json", owner_hash(42)));
        let before = fs::read(&store).unwrap();
        let listed = host.execute(Operation::Reload).unwrap();
        let rows = listed.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for (id, argv) in [(&first, a), (&second, b)] {
            let row = rows.iter().find(|row| &row["appid"] == id).unwrap();
            assert_eq!(row["launch_options"], argv);
            assert_eq!(row["desktop_entry"], entry);
            assert_eq!(row["source_plugin"], "Armada Emulation");
        }
        assert_eq!(fs::read(&store).unwrap(), before);
        let sibling = add(&peer, entry, a).unwrap();
        let second_id = second.as_u64().unwrap() as u32;
        assert_eq!(host.execute(Operation::SetLaunchOptions { appid: second_id, launch_options:a.into() }), Err(Error::Invalid));
        let duplicate = parse_request("update_shortcut", &json!({"appid":second, "desktop_entry":entry,
            "launch_options":a})).unwrap();
        let before = fs::read(&store).unwrap();
        assert_eq!(host.execute(duplicate), Err(Error::Invalid));
        assert_eq!(fs::read(&store).unwrap(), before);
        let update = parse_request("update_shortcut", &json!({"appid":second, "desktop_entry":entry,
            "name":"Adjusted", "launch_options":"--alt"})).unwrap();
        assert_eq!(host.execute(update.clone()), Ok(json!(true)));
        assert_eq!(host.execute(update), Ok(json!(true)));
        assert_eq!(add(&host, entry, "--alt"), Ok(second));
        assert_eq!(host.execute(Operation::Reload).unwrap().as_array().unwrap().len(), 2);
        assert_eq!(peer.execute(Operation::Reload).unwrap()[0]["appid"], sibling);
        assert_eq!(other.execute(Operation::Reload), Ok(json!([])));
        for ctx in [&other, &peer] {
            assert_eq!(ctx.execute(Operation::Remove { appid:second_id }), Err(Error::NotOwned));
        }
        // Uninstalling one desktop entry filters every profile tied to it,
        // not the whole account. The read does not purge or rewrite the store.
        let kept = add(&host, "armada-emu-2.desktop", "--keep").unwrap();
        let stored = fs::read(&store).unwrap();
        fs::remove_file(&absolute).unwrap();
        let listed = host.execute(Operation::Reload).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["appid"], kept);
        assert_eq!(fs::read(&store).unwrap(), stored);
        assert_eq!(host.execute(Operation::SetLaunchOptions { appid:second_id, launch_options:"--changed".into() }), Err(Error::Invalid));
    }

    #[test]
    fn private_store_rejects_duplicate_verified_entry_and_exact_argv_on_both_read_paths() {
        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 42, "Armada Emulation");
        let entry = "armada-emu-1.desktop";
        let op = parse_request("add_shortcut", &json!({"name":"Profile", "exe":"/usr/bin/flatpak",
            "desktop_entry":entry, "launch_options":"--one"})).unwrap();
        ctx.execute(op).unwrap();
        let path = tmp.path().join("decky-shortcuts").join(format!("{}.json", owner_hash(42)));
        let mut file: StoredFile = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut duplicate = file.records[0].clone();
        duplicate.appid = if duplicate.appid == 0x8000_0001 { 0x8000_0002 } else { 0x8000_0001 };
        // Different spelling, same pinned .desktop reference.
        duplicate.desktop_entry = tmp.path().join(".local/share/applications").join(entry)
            .to_str().unwrap().to_owned();
        file.records.push(duplicate);
        let bytes = serde_json::to_vec(&file).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(ctx.list_owned(), Err(Error::Storage)));
        assert_eq!(ctx.execute(Operation::Reload), Err(Error::Storage));
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn reload_projects_only_owned_rows_after_add_retry_update_and_remove() {
        let tmp = private_root();
        let emu = test_ctx(tmp.path(), 42, "Armada Emulation");
        let store = test_ctx(tmp.path(), 42, "Armada Store");
        let other = test_ctx(tmp.path(), 43, "Armada Emulation");
        let npu = test_ctx(tmp.path(), 42, NPU);
        assert_eq!(parse_request("reload_plugin_shortcuts", &json!({})), Ok(Operation::Reload));
        assert!(parse_request("reload_plugin_shortcuts", &json!({"plugin":"Armada Store"})).is_err());
        assert_eq!(npu.execute(Operation::Reload), Err(Error::Unavailable));
        let args = r#"run org.libretro.RetroArch "/games/a b.rom""#;
        let add = |ctx: &Context, name: &str, entry: &str| {
            ctx.execute(parse_request("add_shortcut", &json!({"name":name, "exe":"/usr/bin/flatpak",
                "desktop_entry": entry, "launch_options":args})).unwrap())
        };
        let id = add(&emu, "A", "armada-emu-1.desktop").unwrap();
        let abs = tmp.path().join(".local/share/applications/armada-emu-1.desktop");
        assert_eq!(add(&emu, "A", abs.to_str().unwrap()).unwrap(), id);
        let peer = add(&store, "B", "armada-store-1.desktop").unwrap();
        let before = store.execute(Operation::Reload).unwrap();
        assert_eq!(before[0]["appid"], peer);
        let listed = emu.execute(Operation::Reload).unwrap();
        assert_eq!(listed, emu.execute(Operation::List).unwrap());
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["launch_options"], args);
        assert_eq!(other.execute(Operation::Reload), Ok(json!([])));
        let snapshot = try_load_plugin_shortcuts(tmp.path(), 42, Some(tmp.path())).unwrap();
        let user = (local::shortcuts::Shortcut { name:"User A".into(), ..Default::default() }, ShortcutOrigin::UserCreated);
        let sibling = snapshot.iter().find(|(_, tag)| tag.owned_by("Armada Store")).unwrap().clone();
        let mut mixed = vec![user.clone(), sibling.clone()];
        for _ in 0..2 { refresh_plugin_metadata(&mut mixed, "Armada Emulation", snapshot.clone()); }
        assert_eq!(mixed.len(), 3);
        assert_eq!(&mixed[..2], &[user.clone(), sibling.clone()]);
        let op = parse_request("update_shortcut", &json!({"appid":id, "desktop_entry":"missing.desktop"})).unwrap();
        assert_eq!(emu.execute(op), Err(Error::Invalid));
        assert_eq!(emu.remove_all_owned(), Ok(1));
        assert_eq!(emu.execute(Operation::Reload), Ok(json!([])));
        assert_eq!(store.execute(Operation::Reload).unwrap(), before);
        refresh_plugin_metadata(&mut mixed, "Armada Emulation", std::iter::empty());
        assert_eq!(mixed, vec![user, sibling]);
    }

    #[test]
    fn w121_p04b_remove_preserves_unattributed_runtime_pins() {
        use client::runtime_config::{AppRuntimeConfig, config_path_in, load_from, save_to};
        // Every file in this regression is created beneath a fresh private test
        // root. Never call the live compatibility setter (it may load the real
        // config and update process-global preferences/cache).
        let tmp = private_root();
        let home = tmp.path();
        let store = test_ctx(home, 42, "Armada Store");
        let peer = test_ctx(home, 42, "Armada Emulation");
        let foreign = test_ctx(home, 43, "Armada Store");
        let rpc = |ctx: &Context, method, args: Value| {
            parse_request_for_mode(method, &args, ctx.strict_consent).and_then(|op| ctx.execute(op))
        };
        let add = |ctx: &Context, name, exe| {
            rpc(ctx, "add_shortcut", json!({"name": name, "exe": exe})).unwrap().as_u64().unwrap() as u32
        };
        let same_tool = add(&store, "Fixture same-name choice", "/home/deck/Games/TestA/base.apk");
        let explicit_tool = add(&store, "Fixture other choice", "/home/deck/Games/TestB/base.apk");
        let peer_id = add(&peer, "Fixture peer", "/usr/bin/flatpak");
        let foreign_id = add(&foreign, "Fixture same-name choice", "/home/deck/Games/TestA/base.apk");
        let pins = [
            // Same as the installer's usual tool: no provenance to distinguish
            // a prior or later explicit choice from an automatic pin.
            (same_tool, "lepton_armada"),
            (explicit_tool, "GE-Proton-fixture"),
            (peer_id, "lepton_armada"), (foreign_id, "lepton_armada"),
            (730, "@native"), // synthetic non-shortcut entry, never live app data
        ];
        let mut fixtures = Vec::new();
        for (appid, tool) in pins {
            let cfg = AppRuntimeConfig { compat_tool: Some(tool.into()), resolution_override: Some("1280x720".into()), ..Default::default() };
            save_to(home, appid, &cfg).unwrap();
            assert_eq!(load_from(home, appid).compat_tool.as_deref(), Some(tool));
            let path = config_path_in(home, appid);
            fixtures.push((appid, cfg, fs::read(&path).unwrap(), fs::metadata(&path).unwrap().modified().unwrap(), path));
        }
        let unchanged = || {
            for (appid, cfg, bytes, mtime, path) in &fixtures {
                assert_eq!(&load_from(home, *appid), cfg);
                assert_eq!(&fs::read(path).unwrap(), bytes);
                assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), *mtime);
            }
        };
        let store_before = store.list_owned().unwrap();
        let peer_before = peer.list_owned().unwrap();
        let foreign_before = foreign.list_owned().unwrap();
        let owner_file = home.join("decky-shortcuts").join(format!("{}.json", owner_hash(42)));
        let owner_before = fs::read(&owner_file).unwrap();
        let remove = |ctx: &Context, appid| rpc(ctx, "remove_shortcut", json!({"appid": appid}));
        assert_eq!(remove(&peer, same_tool), Err(Error::NotOwned));
        assert_eq!(remove(&foreign, same_tool), Err(Error::NotOwned));
        assert_eq!(remove(&store, 730), Err(Error::Invalid));
        assert_eq!(fs::read(&owner_file).unwrap(), owner_before);
        assert_eq!(store.list_owned().unwrap(), store_before);
        unchanged();

        assert_eq!(remove(&store, same_tool), Ok(json!(true)));
        // Fresh store readback, not the RPC's success boolean alone.
        assert_eq!(store.list_owned().unwrap().iter().map(|r| r.appid).collect::<Vec<_>>(), vec![explicit_tool]);
        assert_eq!(remove(&store, same_tool), Err(Error::NotOwned));
        unchanged();
        assert_eq!(remove(&store, explicit_tool), Ok(json!(true)));
        assert!(store.list_owned().unwrap().is_empty());
        assert_eq!(peer.list_owned().unwrap(), peer_before);
        assert_eq!(foreign.list_owned().unwrap(), foreign_before);
        unchanged();

        // IDs are derived from shortcut identity and can be reused. A newly
        // allocated row still cannot prove ownership of an existing pin.
        let reused = add(&store, "Fixture same-name choice", "/home/deck/Games/TestA/base.apk");
        assert_eq!(reused, same_tool);
        unchanged();
        // A failed store read cannot justify resetting a compatibility choice.
        let invalid = b"synthetic malformed shortcut store";
        fs::write(&owner_file, invalid).unwrap();
        assert_eq!(remove(&store, reused), Err(Error::Storage));
        assert_eq!(fs::read(&owner_file).unwrap(), invalid);
        unchanged();
    }

    #[test]
    fn w98_armada_rpc_roundtrip_removes_only_selected_rows_and_never_writes_steam() {
        let tmp = private_root();
        let home = tmp.path();
        let steam = home.join("steam");
        let steam_cfg = steam.join("userdata/42/config");
        fs::create_dir_all(&steam_cfg).unwrap();
        let vdf = steam_cfg.join("shortcuts.vdf");
        let vdf_bytes = b"\x00shortcuts\x00\x000\x00\x02appid\x004\x12\x00\x80\x01AppName\x00User game\x00\x01Exe\x00/usr/bin/user-game\x00\x08\x08\x08";
        fs::write(&vdf, vdf_bytes).unwrap();
        let vdf_mtime = fs::metadata(&vdf).unwrap().modified().unwrap();
        let emu = test_ctx(home, 42, "Armada Emulation");
        let apk = test_ctx(home, 42, "Armada Store");
        let other = test_ctx(home, 43, "Armada Store");
        let rpc = |ctx: &Context, method, args: Value| {
            parse_request_for_mode(method, &args, ctx.strict_consent).and_then(|op| ctx.execute(op))
        };
        let reload = |ctx: &Context| rpc(ctx, "reload_plugin_shortcuts", json!({}));
        assert_eq!(reload(&emu), Ok(json!([])));
        assert!(!home.join("decky-shortcuts").exists());

        let emu_options = r#"MANGOHUD=1 %command% --title "Sandbox ROM""#;
        let apk_options = r#"LEPTON_RES=1080p %command% --profile "two words""#;
        let emu_request = json!({
            "name": "Emulator fixture", "exe": "/usr/bin/flatpak",
            "start_dir": "/home/deck/roms", "launch_options": emu_options,
        });
        let apk_request = json!({
            "name": "APK fixture", "exe": "/home/deck/Games/Example/base.apk",
            "start_dir": "/home/deck/Games/Example", "launch_options": apk_options,
        });
        let emu_id = rpc(&emu, "add_shortcut", emu_request.clone()).unwrap();
        let apk_id = rpc(&apk, "add_shortcut", apk_request.clone()).unwrap();
        let foreign_id = rpc(&other, "add_shortcut", apk_request.clone()).unwrap();
        assert_ne!(emu_id, apk_id);
        let owner_file = home.join("decky-shortcuts").join(format!("{}.json", owner_hash(42)));
        let foreign_file = home.join("decky-shortcuts").join(format!("{}.json", owner_hash(43)));
        let owner_before = fs::read(&owner_file).unwrap();
        let foreign_before = fs::read(&foreign_file).unwrap();
        assert_eq!(rpc(&emu, "add_shortcut", emu_request), Ok(emu_id.clone()));
        assert_eq!(rpc(&apk, "add_shortcut", apk_request), Ok(apk_id.clone()));
        let user = local::shortcuts::load(&steam, Some(42));
        assert_eq!(user.len(), 1);
        assert_eq!(user[0].name, "User game");
        let projection = || local::shortcuts::filter_plugin_shortcuts_against_vdf(
            &user, try_load_plugin_shortcuts_for_mode(home, 42, Some(home), false).unwrap(),
        );
        assert_eq!(projection().len(), 2);

        for (ctx, id, expected, env, args) in [
            (&emu, &emu_id, emu_options, ("MANGOHUD", "1"), ["--title", "Sandbox ROM"]),
            (&apk, &apk_id, apk_options, ("LEPTON_RES", "1080p"), ["--profile", "two words"]),
        ] {
            let listed = reload(ctx).unwrap();
            assert_eq!(listed, rpc(ctx, "list_plugin_shortcuts", json!({})).unwrap());
            assert_eq!(listed.as_array().unwrap().len(), 1);
            assert_eq!(&listed[0]["appid"], id);
            assert_eq!(listed[0]["launch_options"], expected);
            assert_eq!(listed[0]["source_plugin"], ctx.plugin_name.as_str());
            let parsed = local::compat::LaunchOptions::parse(expected).unwrap();
            assert_eq!(parsed.env, vec![(env.0.to_owned(), env.1.to_owned())]);
            assert_eq!(parsed.args, args);
            assert!(parsed.wrapper.is_empty());
        }
        assert_eq!(fs::read(&owner_file).unwrap(), owner_before);
        assert_eq!(rpc(&other, "remove_shortcut", json!({"appid": apk_id})), Err(Error::NotOwned));
        assert_eq!(rpc(&emu, "remove_shortcut", json!({"appid": apk_id})), Err(Error::NotOwned));
        assert_eq!(fs::read(&owner_file).unwrap(), owner_before);

        assert_eq!(rpc(&emu, "remove_shortcut", json!({"appid": emu_id})), Ok(json!(true)));
        assert_eq!(reload(&emu), Ok(json!([])));
        let remaining = projection();
        assert_eq!(remaining.len(), 1);
        assert_eq!(json!(remaining[0].0.app_id), apk_id);
        assert_eq!(rpc(&apk, "remove_shortcut", json!({"appid": apk_id})), Ok(json!(true)));
        assert_eq!(rpc(&apk, "remove_shortcut", json!({"appid": apk_id})), Err(Error::NotOwned));
        assert_eq!(reload(&apk), Ok(json!([])));
        assert!(projection().is_empty());
        assert_eq!(reload(&other).unwrap()[0]["appid"], foreign_id);
        assert_eq!(fs::read(&foreign_file).unwrap(), foreign_before);
        assert_eq!(fs::read(&vdf).unwrap(), vdf_bytes);
        assert_eq!(fs::metadata(&vdf).unwrap().modified().unwrap(), vdf_mtime);
        assert_eq!(local::shortcuts::load(&steam, Some(42)), user);
    }

    #[test]
    fn desktop_and_projection_do_not_follow_redirects_or_read_sibling_accounts() {
        let tmp = private_root();
        let home = tmp.path();
        let apps = home.join(".local/share/applications");
        let regular = apps.join("armada-store-1.desktop");
        assert_eq!(validate_user_desktop_entry(home, "armada-store-1.desktop"), Some(regular.clone()));
        for bad in ["../elsewhere.desktop", "/etc/example.desktop", "missing.desktop", "other/file.desktop"] {
            assert!(validate_user_desktop_entry(home, bad).is_none());
        }
        let outside = home.join("outside.desktop");
        fs::write(&outside, b"[Desktop Entry]").unwrap();
        symlink(&outside, apps.join("redirect.desktop")).unwrap();
        assert!(validate_user_desktop_entry(home, "redirect.desktop").is_none());
        fs::hard_link(&outside, apps.join("alias.desktop")).unwrap();
        assert!(validate_user_desktop_entry(home, "alias.desktop").is_none());
        let dir_alias = home.join("alias-home");
        symlink(home, &dir_alias).unwrap();
        assert!(validate_user_desktop_entry(&dir_alias, "armada-store-1.desktop").is_none());
        let ctx = test_ctx(home, 7, "Armada Store");
        let add = parse_request("add_shortcut", &json!({"name":"safe", "exe":"/usr/bin/flatpak"})).unwrap();
        ctx.execute(add).unwrap();
        let source = home.join("decky-shortcuts").join(format!("{}.json", owner_hash(7)));
        let mistaken = home.join("decky-shortcuts").join(format!("{}.json", owner_hash(8)));
        symlink(&source, &mistaken).unwrap();
        assert!(try_load_plugin_shortcuts(home, 8, Some(home)).is_err());
        assert!(try_load_plugin_shortcuts(&dir_alias, 7, Some(home)).is_err());
    }

    #[test]
    fn steam_parity_default_mode_accepts_command_launch_options_across_write_and_reload() {
        let tmp = private_root();
        let ctx = test_ctx(tmp.path(), 42, "Armada Emulation");
        let strict_ctx = test_ctx_strict(tmp.path(), 42, "Armada Emulation");

        let cases = [
            ("Proton Log Game", "PROTON_LOG=1 %command%"),
            ("Fullscreen Game", "%command% --fullscreen"),
            ("Wrapped ROM", r#"wrapper %command% "/path/to/rom""#),
            ("Quoted Placeholder", "\"%command%\""),
            (
                "Armada Wrapper ROM",
                r#"/usr/libexec/armada/armada-game-launch %command% -L /home/deck/cores/snes.so "/home/deck/roms/Sonic & Knuckles.md""#,
            ),
        ];

        let mut ids = Vec::new();
        for (name, opts) in cases {
            let op = parse_request_for_mode(
                "add_shortcut",
                &json!({
                    "name": name,
                    "exe": "/usr/bin/flatpak",
                    "launch_options": opts
                }),
                false,
            )
            .unwrap();
            let appid = ctx.execute(op).unwrap().as_u64().unwrap() as u32;
            assert!(appid > SHORTCUT_ID_BIT);
            ids.push((appid, opts));

            // Strict mode continues to reject standalone %command% on parse.
            assert_eq!(
                parse_request_for_mode(
                    "add_shortcut",
                    &json!({
                        "name": name,
                        "exe": "/usr/bin/flatpak",
                        "launch_options": opts
                    }),
                    true,
                ),
                Err(Error::Invalid)
            );
        }

        // update_shortcut and set_launch_options also accept standalone %command% in default mode.
        let updated_opts = r#"MANGOHUD=1 wrapper %command% "/path/to/updated rom.sfc""#;
        let update = parse_request_for_mode(
            "update_shortcut",
            &json!({"appid": ids[0].0, "launch_options": updated_opts}),
            false,
        )
        .unwrap();
        assert_eq!(ctx.execute(update), Ok(Value::Bool(true)));
        ids[0].1 = updated_opts;

        let set_opts = "PROTON_LOG=1 %COMMAND% --windowed";
        let set_op = parse_request_for_mode(
            "set_launch_options",
            &json!({"appid": ids[1].0, "launch_options": set_opts, "shortcut": true}),
            false,
        )
        .unwrap();
        assert_eq!(ctx.execute(set_op), Ok(Value::Bool(true)));
        ids[1].1 = set_opts;

        // Reload via both Context::execute(Operation::Reload) and local::shortcuts::try_load_plugin_shortcuts_for_mode
        // preserves every %command% shortcut verbatim in default Steam-parity mode.
        let listed = ctx.execute(Operation::Reload).unwrap();
        let rows = listed.as_array().unwrap();
        assert_eq!(rows.len(), ids.len());
        for (appid, expected_opts) in &ids {
            let row = rows.iter().find(|r| r["appid"] == json!(appid)).unwrap();
            assert_eq!(row["launch_options"], json!(expected_opts));
            assert_eq!(row["source_plugin"], json!("Armada Emulation"));
        }

        let snapshot = try_load_plugin_shortcuts_for_mode(tmp.path(), 42, Some(tmp.path()), false).unwrap();
        assert_eq!(snapshot.len(), ids.len());
        for (appid, expected_opts) in &ids {
            let (shortcut, origin) = snapshot.iter().find(|(s, _)| s.app_id == *appid).unwrap();
            assert_eq!(shortcut.launch_options, *expected_opts);
            assert!(origin.owned_by("Armada Emulation"));
        }

        // Strict-consent reload and list still fail closed on %command% records.
        assert_eq!(strict_ctx.execute(Operation::List), Err(Error::Storage));
        assert_eq!(strict_ctx.execute(Operation::Reload), Err(Error::Storage));
        assert!(try_load_plugin_shortcuts_for_mode(tmp.path(), 42, Some(tmp.path()), true).is_err());

        // Real safety guards remain rejected in default mode.
        for bad in [
            "--opt=%command%",
            "foo%COMMAND%bar",
            "\"pre%command%post\"",
            "steam %command%",
            "/usr/bin/steamwebhelper %command%",
            "%command% %command%",
            "PROTON_LOG=1 %command%; id",
            "wrapper %command% ../secret",
            "wrapper %command% \"unclosed",
        ] {
            assert_eq!(
                parse_request_for_mode(
                    "add_shortcut",
                    &json!({"name": "Bad", "exe": "/usr/bin/flatpak", "launch_options": bad}),
                    false,
                ),
                Err(Error::Invalid),
                "expected default mode to reject unsafe launch options: {bad:?}"
            );
            assert_eq!(
                ctx.execute(Operation::SetLaunchOptions {
                    appid: ids[0].0,
                    launch_options: bad.into(),
                }),
                Err(Error::Invalid),
                "expected default mode execute to reject unsafe launch options: {bad:?}"
            );
        }
    }
}
