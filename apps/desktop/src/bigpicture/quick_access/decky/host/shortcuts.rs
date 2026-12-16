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
use super::super::inventory::{Plugin, Status, displayable};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const FORMAT_VERSION: u32 = 1;
const SHORTCUT_ID_BIT: u32 = 0x8000_0000;
const MAX_SHORTCUTS_PER_PLUGIN: usize = 256;
const MAX_SHORTCUTS_TOTAL: usize = 1024;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_NAME_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 1024;
const MAX_ARGS_BYTES: usize = 1024;
const NPU: &str = "Odin3 NPU Power";

const SHORTCUTS_DIR: &CStr = c"decky-shortcuts";
const OWNER_DOMAIN: &[u8] = b"aurora.decky.shortcuts.owner.v1\0";
const APPID_DOMAIN: &[u8] = b"aurora.decky.shortcuts.appid.v1\0";

const FORBIDDEN_ROOTS: &[&str] = &["/proc", "/sys", "/dev", "/etc", "/boot", "/root"];
const FORBIDDEN_BINARIES: &[&str] = &[
    "/bin/su",
    "/usr/bin/su",
    "/usr/bin/sudo",
    "/usr/bin/pkexec",
    "/usr/bin/doas",
];
const ALLOWED_ICON_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "ico"];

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
    pub name: String,
    pub exe: String,
    pub start_dir: String,
    pub launch_options: String,
    pub icon: String,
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
    Add {
        name: String,
        exe: String,
        start_dir: String,
        launch_options: String,
        icon: String,
    },
    Update {
        appid: u32,
        name: Option<String>,
        exe: Option<String>,
        start_dir: Option<String>,
        launch_options: Option<String>,
        icon: Option<String>,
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
        !matches!(self, Self::List)
    }

    pub(super) fn grant_method(&self) -> &'static str {
        match self {
            Self::List => "aurora_shortcut_list",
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
            Self::List => Vec::new(),
            Self::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
            } => {
                let mut map = Map::new();
                map.insert("name".into(), json!(name));
                map.insert("exe".into(), json!(exe));
                if !start_dir.is_empty() {
                    map.insert("start_dir".into(), json!(start_dir));
                }
                if !launch_options.is_empty() {
                    map.insert("launch_options".into(), json!(launch_options));
                }
                if !icon.is_empty() {
                    map.insert("icon".into(), json!(icon));
                }
                vec![Value::Object(map)]
            }
            Self::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
            } => {
                let mut map = Map::new();
                map.insert("appid".into(), json!(appid));
                if let Some(name) = name {
                    map.insert("name".into(), json!(name));
                }
                if let Some(exe) = exe {
                    map.insert("exe".into(), json!(exe));
                }
                if let Some(start_dir) = start_dir {
                    map.insert("start_dir".into(), json!(start_dir));
                }
                if let Some(launch_options) = launch_options {
                    map.insert("launch_options".into(), json!(launch_options));
                }
                if let Some(icon) = icon {
                    map.insert("icon".into(), json!(icon));
                }
                vec![Value::Object(map)]
            }
            Self::SetName { appid, name } => vec![json!({"appid": appid, "name": name})],
            Self::SetExe { appid, exe } => vec![json!({"appid": appid, "exe": exe})],
            Self::SetStartDir { appid, start_dir } => vec![json!({"appid": appid, "start_dir": start_dir})],
            Self::SetIcon { appid, icon } => vec![json!({"appid": appid, "icon": icon})],
            Self::SetLaunchOptions { appid, launch_options } => {
                vec![json!({"appid": appid, "launch_options": launch_options})]
            }
            Self::Remove { appid } => vec![json!({"appid": appid})],
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Context {
    config_root: PathBuf,
    check_preview: bool,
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
        if !displayable(&plugin.name) || plugin.name == NPU {
            return None;
        }
        if plugin.api_version != Some(1) || plugin.status != Status::Loaded {
            return None;
        }
        if plugin.loaded_version.as_deref() != Some(version) {
            return None;
        }
        Some(Self {
            config_root: client::store::config_dir(),
            check_preview: true,
            owner,
            plugin_name: plugin.name.clone(),
        })
    }

    fn preview_blocked(&self) -> bool {
        self.check_preview && client::store::preview_root().is_some()
    }

    pub(super) fn execute(&self, op: Operation) -> Result<Value, Error> {
        if self.preview_blocked() || self.owner == 0 || !displayable(&self.plugin_name) || self.plugin_name == NPU {
            return Err(Error::Unavailable);
        }
        let _guard = STORE_LOCK.lock().map_err(|_| Error::Storage)?;
        match op {
            Operation::List => {
                let Some(locked) = open_locked_dir(&self.config_root, false, false).map_err(|_| Error::Storage)?
                else {
                    return Ok(Value::Array(Vec::new()));
                };
                let Some(file) = load_at(&locked.dir, self.owner).map_err(|_| Error::Storage)? else {
                    return Ok(Value::Array(Vec::new()));
                };
                let mut owned: Vec<PluginShortcut> = file
                    .records
                    .into_iter()
                    .filter(|r| r.plugin == self.plugin_name)
                    .collect();
                owned.sort_by(|a, b| {
                    a.name
                        .to_lowercase()
                        .cmp(&b.name.to_lowercase())
                        .then_with(|| a.name.cmp(&b.name))
                        .then_with(|| a.appid.cmp(&b.appid))
                });
                serde_json::to_value(owned).map_err(|_| Error::Storage)
            }
            Operation::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
            } => {
                let locked = open_locked_dir(&self.config_root, true, true)
                    .map_err(|_| Error::Storage)?
                    .ok_or(Error::Storage)?;
                let mut file = match load_at(&locked.dir, self.owner).map_err(|_| Error::Storage)? {
                    Some(file) => file,
                    None => StoredFile {
                        format: FORMAT_VERSION,
                        owner_tag: owner_hash(self.owner),
                        records: Vec::new(),
                    },
                };
                let plugin_count = file.records.iter().filter(|r| r.plugin == self.plugin_name).count();
                if file.records.len() >= MAX_SHORTCUTS_TOTAL || plugin_count >= MAX_SHORTCUTS_PER_PLUGIN {
                    return Err(Error::LimitReached);
                }
                let appid = allocate_appid(self.owner, &self.plugin_name, &name, &exe, &file.records)
                    .ok_or(Error::LimitReached)?;
                file.records.push(PluginShortcut {
                    appid,
                    plugin: self.plugin_name.clone(),
                    name,
                    exe,
                    start_dir,
                    launch_options,
                    icon,
                });
                save_at(&locked.dir, self.owner, &file).map_err(|_| Error::Storage)?;
                Ok(json!(appid))
            }
            Operation::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
            } => self.mutate_owned(appid, |record| {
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
            }),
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
                let Some(mut file) = load_at(&locked.dir, self.owner).map_err(|_| Error::Storage)? else {
                    return Err(Error::NotOwned);
                };
                let Some(index) = file
                    .records
                    .iter()
                    .position(|r| r.appid == appid && r.plugin == self.plugin_name)
                else {
                    return Err(Error::NotOwned);
                };
                file.records.remove(index);
                save_at(&locked.dir, self.owner, &file).map_err(|_| Error::Storage)?;
                Ok(Value::Bool(true))
            }
        }
    }

    fn mutate_owned(&self, appid: u32, apply: impl FnOnce(&mut PluginShortcut)) -> Result<Value, Error> {
        let Some(locked) = open_locked_dir(&self.config_root, false, true).map_err(|_| Error::Storage)? else {
            return Err(Error::NotOwned);
        };
        let Some(mut file) = load_at(&locked.dir, self.owner).map_err(|_| Error::Storage)? else {
            return Err(Error::NotOwned);
        };
        let Some(record) = file
            .records
            .iter_mut()
            .find(|r| r.appid == appid && r.plugin == self.plugin_name)
        else {
            return Err(Error::NotOwned);
        };
        apply(record);
        save_at(&locked.dir, self.owner, &file).map_err(|_| Error::Storage)?;
        Ok(Value::Bool(true))
    }
}

pub(super) fn is_shortcut_method(method: &str, args: &Value) -> bool {
    match method {
        "list_plugin_shortcuts"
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
    let obj = args.as_object().ok_or(Error::Invalid)?;
    match method {
        "list_plugin_shortcuts" => {
            if !obj.is_empty() {
                return Err(Error::Invalid);
            }
            Ok(Operation::List)
        }
        "add_shortcut" => {
            if !keys_allowed(obj, &["name", "exe", "start_dir", "launch_options", "icon"]) {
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
                Some(v) => validate_launch_options(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?,
            };
            let icon = match obj.get("icon") {
                None => String::new(),
                Some(v) => validate_icon(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?,
            };
            Ok(Operation::Add {
                name,
                exe,
                start_dir,
                launch_options,
                icon,
            })
        }
        "update_shortcut" => {
            if !keys_allowed(obj, &["appid", "name", "exe", "start_dir", "launch_options", "icon"]) {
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
                Some(v) => Some(validate_launch_options(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            let icon = match obj.get("icon") {
                None => None,
                Some(v) => Some(validate_icon(v.as_str().ok_or(Error::Invalid)?).ok_or(Error::Invalid)?),
            };
            if name.is_none() && exe.is_none() && start_dir.is_none() && launch_options.is_none() && icon.is_none() {
                return Err(Error::Invalid);
            }
            Ok(Operation::Update {
                appid,
                name,
                exe,
                start_dir,
                launch_options,
                icon,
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
            let launch_options = validate_launch_options(
                obj.get("launch_options").and_then(Value::as_str).ok_or(Error::Invalid)?,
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
    (id > SHORTCUT_ID_BIT).then_some(id)
}

fn has_invisible(s: &str) -> bool {
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
    })
}

fn validate_name(raw: &str) -> Option<String> {
    if raw.len() > MAX_NAME_BYTES || has_invisible(raw) {
        return None;
    }
    let clean = title(raw)?;
    if clean.len() > MAX_NAME_BYTES || clean.contains("..") {
        return None;
    }
    Some(clean.to_owned())
}

fn validate_posix_path(raw: &str, allow_trailing_slash: bool) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES || raw.trim() != raw || has_invisible(raw) {
        return None;
    }
    if raw
        .chars()
        .any(|c| matches!(c, '\\' | '"' | '\'' | '`' | ';' | '|' | '&' | '$' | '<' | '>' | '*' | '?'))
    {
        return None;
    }
    if !raw.starts_with('/') {
        return None;
    }
    let path = if allow_trailing_slash && raw.len() > 1 && raw.ends_with('/') {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    if path == "/" || path.ends_with('/') {
        return None;
    }
    let mut segments = path[1..].split('/');
    let first = segments.next()?;
    if first.is_empty() || matches!(first, "." | "..") {
        return None;
    }
    for seg in segments {
        if seg.is_empty() || matches!(seg, "." | "..") {
            return None;
        }
    }
    if FORBIDDEN_ROOTS
        .iter()
        .any(|root| path == *root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/')))
    {
        return None;
    }
    Some(path.to_owned())
}

fn validate_exe(raw: &str) -> Option<String> {
    let path = validate_posix_path(raw, false)?;
    if FORBIDDEN_BINARIES.contains(&path.as_str()) {
        return None;
    }
    Some(path)
}

fn validate_start_dir(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    validate_posix_path(raw, true)
}

fn validate_icon(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    let path = validate_posix_path(raw, false)?;
    let file_name = path.rsplit('/').next()?;
    let (stem, ext) = file_name.rsplit_once('.')?;
    if stem.is_empty() || !ALLOWED_ICON_EXTS.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)) {
        return None;
    }
    Some(path)
}

fn has_traversal_segment(s: &str) -> bool {
    s.split(['/', '\\']).any(|seg| seg == "..")
}

fn valid_launch_token(token: &str) -> bool {
    if token.eq_ignore_ascii_case("%command%") || has_traversal_segment(token) {
        return false;
    }
    if let Some((_, val)) = token.split_once('=')
        && has_traversal_segment(val)
    {
        return false;
    }
    true
}

fn validate_launch_options(raw: &str) -> Option<String> {
    if raw.len() > MAX_ARGS_BYTES || has_invisible(raw) {
        return None;
    }
    if raw.is_empty() {
        return Some(String::new());
    }
    if raw.contains('`') || raw.contains("$(") || raw.contains("${") {
        return None;
    }
    let mut quote: Option<char> = None;
    let mut token = String::new();
    let mut has_token = false;
    for c in raw.chars().chain(std::iter::once(' ')) {
        match quote {
            Some(q) if c == q => {
                quote = None;
                has_token = true;
            }
            Some(_) => {
                token.push(c);
                has_token = true;
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                has_token = true;
            }
            None if matches!(c, ';' | '|' | '&' | '<' | '>') => return None,
            None if c.is_whitespace() => {
                if has_token {
                    if !valid_launch_token(&token) {
                        return None;
                    }
                    token.clear();
                    has_token = false;
                }
            }
            None => {
                token.push(c);
                has_token = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    Some(raw.trim().to_owned())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn owner_hash(owner: u64) -> String {
    let mut h = Sha256::new();
    h.update(OWNER_DOMAIN);
    h.update(owner.to_le_bytes());
    hex_lower(&h.finalize())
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

fn validate_file(file: &StoredFile, owner: u64) -> Result<(), ()> {
    if file.format != FORMAT_VERSION
        || file.owner_tag != owner_hash(owner)
        || file.records.len() > MAX_SHORTCUTS_TOTAL
    {
        return Err(());
    }
    let mut ids = HashSet::with_capacity(file.records.len());
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for r in &file.records {
        if r.appid <= SHORTCUT_ID_BIT
            || !ids.insert(r.appid)
            || !displayable(&r.plugin)
            || r.plugin == NPU
            || validate_name(&r.name).as_deref() != Some(r.name.as_str())
            || validate_exe(&r.exe).as_deref() != Some(r.exe.as_str())
            || validate_start_dir(&r.start_dir).as_deref() != Some(r.start_dir.as_str())
            || validate_launch_options(&r.launch_options).as_deref() != Some(r.launch_options.as_str())
            || validate_icon(&r.icon).as_deref() != Some(r.icon.as_str())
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

fn open_private_dir(path: &Path) -> Result<Option<OwnedFd>, ()> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| ())?;
    let raw = unsafe {
        libc::open(
            cpath.as_ptr(),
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
    Ok(Some(fd))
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
    if let Some(fd) = open_private_dir(root)? {
        return Ok(fd);
    }
    if let Some(parent) = root.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|_| ())?;
    }
    match DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return Err(()),
    }
    open_private_dir(root)?.ok_or(())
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

fn load_at(dir: &OwnedFd, owner: u64) -> Result<Option<StoredFile>, ()> {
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
    validate_file(&parsed, owner)?;
    Ok(Some(parsed))
}

fn unlink_at(dir: &OwnedFd, name: &CStr) {
    unsafe {
        libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0);
    }
}

fn save_at(dir: &OwnedFd, owner: u64, file: &StoredFile) -> Result<(), ()> {
    validate_file(file, owner)?;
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
            check_preview: false,
            owner,
            plugin_name: plugin.to_owned(),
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
        dir
    }

    #[test]
    fn context_gates_fixtures_read_only_npu_and_unverified_plugins() {
        let ok = loaded_plugin("Armada Emulation");
        assert!(Context::for_view(Some(42), &ok, false, false).is_some());
        assert!(Context::for_view(None, &ok, false, false).is_none());
        assert!(Context::for_view(Some(0), &ok, false, false).is_none());
        assert!(Context::for_view(Some(42), &ok, true, false).is_none());
        assert!(Context::for_view(Some(42), &ok, false, true).is_none());

        let npu = loaded_plugin(NPU);
        assert!(Context::for_view(Some(42), &npu, false, false).is_none());

        let mut mismatch = loaded_plugin("Armada Store");
        mismatch.loaded_version = Some("2.0.0".into());
        assert!(Context::for_view(Some(42), &mismatch, false, false).is_none());

        let mut disabled = loaded_plugin("Armada Store");
        disabled.status = Status::Disabled;
        assert!(Context::for_view(Some(42), &disabled, false, false).is_none());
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
        for bad_args in [
            "PROTON_LOG=1 %command%",
            "%COMMAND%",
            "\"%command%\"",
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
            }),
            Err(Error::Storage)
        );

        // Replace symlink with a world-readable regular file -> must also fail closed.
        fs::remove_file(&target).unwrap();
        fs::write(&target, b"{}").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ctx.execute(Operation::List), Err(Error::Storage));
    }
}
