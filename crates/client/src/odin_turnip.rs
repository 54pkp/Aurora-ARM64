//! The single Armada environment setting consumed by Aurora's Turnip controls.
//! Decode just TU_DEBUG. Never copy arbitrary fields, command lines or paths
//! out of the system configuration into the launcher environment or logs.
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;

const MAX: u64 = 512 * 1024;
const FACTORY: &str = "/usr/share/armada/game-tweaks.json";
const OVERRIDE: &str = "/etc/armada/game-tweaks.json";
const TU: &str = "TU_DEBUG";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Sysmem,
    Gmem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Invalid,
}

type Result<T> = std::result::Result<T, Error>;

// Do not derive Debug. Other TU_DEBUG flags are unrelated to our selector.
#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    id: u32,
    disabled: bool,
    inherited: Option<String>,
    own: Option<String>,
    mask: bool,
}

pub struct Change {
    id: u32,
    next: Option<String>,
    mode: Mode,
    before: Settings,
}

impl Change {
    /// The only possible path is games/<this numeric id>/env/TU_DEBUG.
    pub fn patch(&self) -> Value {
        let path = ["games", &self.id.to_string(), "env", TU];
        match &self.next {
            Some(v) => json!({"path":path,"value":v}),
            None => json!({"path":path,"remove":true}),
        }
    }
    pub fn confirmed(&self, s: &Settings) -> bool {
        self.id == s.id && !s.disabled && s.own == self.next && !s.mask
            && s.inherited == self.before.inherited && s.mode() == Some(self.mode)
            && flags(s.effective()).filter(|f| !matches!(*f, "sysmem" | "gmem"))
                .eq(flags(self.before.effective()).filter(|f| !matches!(*f, "sysmem" | "gmem")))
    }

    /// Restore the *original* selected key after a staged transition. Confirm
    /// the current value first, and preserve unrelated changes in both scopes.
    /// Does not write configuration or hardware.
    pub fn restore_in_memory(&self, current: &Value, original: &Value) -> Result<Value> {
        if Settings::from_tweaks(self.id, original)? != self.before {
            return Err(Error::Invalid);
        }
        let active = Settings::from_tweaks(self.id, current)?;
        let id = self.id.to_string();
        if active != self.before && !self.confirmed(&active) {
            return Err(Error::Invalid);
        }
        // If a previous restore already took effect, the same key-scoped
        // cleanup below is idempotent and also removes any empty scaffolding.
        // A conflicting per-game edit can never pass the equality/confirmation checks.
        let was_game = original.get("games").and_then(|g| g.get(&id));
        let was_env = was_game.and_then(|g| g.get("env"));
        let old_value = was_env.and_then(|env| env.get(TU));
        let mut restored = current.clone();
        let games = restored.get_mut("games").and_then(Value::as_object_mut).ok_or(Error::Invalid)?;
        if let Some(v) = old_value {
            let game = games.entry(id.clone()).or_insert_with(|| json!({}));
            let env = game.as_object_mut().ok_or(Error::Invalid)?.entry("env".to_owned()).or_insert_with(|| json!({}));
            env.as_object_mut().ok_or(Error::Invalid)?.insert(TU.into(), v.clone());
        } else if let Some(game) = games.get_mut(&id) {
            let game = game.as_object_mut().ok_or(Error::Invalid)?;
            if let Some(env) = game.get_mut("env") {
                let env = env.as_object_mut().ok_or(Error::Invalid)?;
                env.remove(TU);
                if was_env.is_none() && env.is_empty() { game.remove("env"); }
            }
            if was_game.is_none() && game.is_empty() { games.remove(&id); }
        }
        if Settings::from_tweaks(self.id, &restored)? != self.before { return Err(Error::Invalid); }
        Ok(restored)
    }

    /// Build and read back a candidate entirely in memory before publication.
    /// The original document is untouched on any failure. This is not a claim
    /// that a remote Armada backend provides an atomic compare-and-swap.
    pub fn stage(&self, original: &Value) -> Result<Value> {
        if Settings::from_tweaks(self.id, original)? != self.before { return Err(Error::Invalid); }
        let mut staged = original.clone();
        let games = staged.get_mut("games").and_then(Value::as_object_mut).ok_or(Error::Invalid)?;
        match &self.next {
            Some(next) => {
                let game = games.entry(self.id.to_string()).or_insert_with(|| json!({}));
                let env = game.as_object_mut().ok_or(Error::Invalid)?
                    .entry("env".to_string()).or_insert_with(|| json!({}));
                env.as_object_mut().ok_or(Error::Invalid)?.insert(TU.into(), json!(next));
            }
            None => {
                if let Some(env) = games.get_mut(&self.id.to_string())
                    .and_then(|g| g.get_mut("env")).and_then(Value::as_object_mut)
                { env.remove(TU); }
            }
        }
        let checked = Settings::from_tweaks(self.id, &staged)?;
        if !self.confirmed(&checked) { return Err(Error::Invalid); }
        Ok(staged)
    }
}

fn flags(value: Option<&str>) -> impl Iterator<Item = &str> {
    value
        .unwrap_or_default()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
}

/// Remove `noubwc` from an inherited/tweak `TU_DEBUG` string so Qualcomm UBWC
/// (`DRM_FORMAT_MOD_QCOM_COMPRESSED`, required for SM8750 `msm_dpu` inline
/// rotation direct scanout) is never silently disabled.
///
/// Returns `(sanitized_value, stripped_noubwc)`.
pub fn sanitize_tu_debug_for_scanout(value: &str) -> (String, bool) {
    let mut kept = Vec::new();
    let mut stripped = false;
    for flag in flags(Some(value)) {
        if flag.eq_ignore_ascii_case("noubwc") {
            stripped = true;
        } else {
            kept.push(flag);
        }
    }
    if stripped {
        (kept.join(","), true)
    } else {
        (value.to_owned(), false)
    }
}
type Object = Map<String, Value>;
fn section<'a>(parent: &'a Object, key: &str) -> Result<Option<&'a Object>> {
    parent.get(key).map(|v| v.as_object().ok_or(Error::Invalid)).transpose()
}
fn debug_value(env: Option<&Object>) -> Result<Option<String>> {
    match env.and_then(|e| e.get(TU)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.contains('\0') && s.len() <= 8192 => Ok(Some(s.clone())),
        _ => Err(Error::Invalid),
    }
}

impl Settings {
    pub fn from_tweaks(id: u32, tweaks: &Value) -> Result<Self> {
        if id == 0 {
            return Err(Error::Invalid);
        }
        let raw = tweaks.as_object().ok_or(Error::Invalid)?;
        let global = section(raw, "global")?.ok_or(Error::Invalid)?;
        let games = section(raw, "games")?.ok_or(Error::Invalid)?;
        let empty = Object::new();
        let item = section(games, &id.to_string())?.unwrap_or(&empty);
        let disabled = match item.get("enabled") {
            Some(Value::Bool(v)) => !*v,
            None => false,
            _ => return Err(Error::Invalid),
        };
        let inherited = debug_value(section(global, "env")?)?;
        let own_env = section(item, "env")?;
        let own = debug_value(own_env)?;
        let mask = own_env.is_some_and(|env| env.get(TU) == Some(&Value::Null));
        Ok(Self {
            id,
            disabled,
            inherited,
            own,
            mask,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }
    pub fn disabled(&self) -> bool {
        self.disabled
    }
    pub fn overridden(&self) -> bool {
        !self.disabled && (self.own.is_some() || self.mask)
    }
    fn effective(&self) -> Option<&str> {
        if self.overridden() {
            self.own.as_deref()
        } else {
            self.inherited.as_deref()
        }
    }

    /// Config-only readback for the current game. Never expose arbitrary
    /// TU_DEBUG text or claim that a selected path / scanout is active.
    pub fn config_readout(&self) -> (Option<Mode>, bool) {
        (self.mode(), flags(self.effective()).any(|flag| flag.eq_ignore_ascii_case("noubwc")))
    }

    /// Don't guess which flag the driver will choose in a conflicting file.
    pub fn mode(&self) -> Option<Mode> {
        let mut mode = Mode::Auto;
        for f in flags(self.effective()) {
            match f {
                "sysmem" if mode != Mode::Gmem => mode = Mode::Sysmem,
                "gmem" if mode != Mode::Sysmem => mode = Mode::Gmem,
                "sysmem" | "gmem" => return None,
                _ => {}
            }
        }
        Some(mode)
    }

    /// Same merge rule as the handheld panel. An explicit empty string is
    /// needed when auto must mask a forced *global* sysmem or gmem.
    pub fn change(&self, mode: Mode) -> Option<Change> {
        if self.disabled {
            return None;
        }
        let mut value = flags(self.effective())
            // The selector owns only these two tokens; keep NOUBWC, its
            // spelling, and all unrelated flags. Scanout sanitization belongs
            // solely at the inherited child-command boundary in apply().
            .filter(|f| !matches!(*f, "sysmem" | "gmem"))
            .collect::<Vec<_>>();
        let next = match mode {
            Mode::Auto if value.iter().copied().eq(flags(self.inherited.as_deref())) => None,
            _ => {
                match mode {
                    Mode::Auto => {}
                    Mode::Sysmem => value.push("sysmem"),
                    Mode::Gmem => value.push("gmem"),
                }
                let next = value.join(",");
                if next.len() > 8192 {
                    return None;
                }
                Some(next)
            }
        };
        if next == self.own && !self.mask {
            return None;
        }
        Some(Change { id: self.id, next, mode, before: self.clone() })
    }

    fn apply(&self, cmd: &mut Command) {
        // Explicit game options (including an intentional removal or empty
        // value) have already been applied. Do not change them or the shell,
        // but warn in diagnostics if an explicit override disables UBWC.
        if let Some((_, existing)) = cmd.get_envs().find(|(key, _)| *key == TU) {
            if let Some(val) = existing.and_then(|v| v.to_str())
                && flags(Some(val)).any(|f| f.eq_ignore_ascii_case("noubwc"))
            {
                eprintln!(
                    "aurora-turnip: warning: explicit TU_DEBUG contains noubwc (disables UBWC direct scanout) for app {}",
                    self.id
                );
            }
            return;
        }
        if let Some(value) = self.effective() {
            let (mut sanitized, stripped) = sanitize_tu_debug_for_scanout(value);
            let ambiguous = self.mode().is_none();
            // Apply at most one rendering selector. Never pick a winner from
            // contradictory tokens and never rewrite unrelated debug flags.
            let selectors = flags(Some(&sanitized)).filter(|f| matches!(*f, "sysmem" | "gmem")).count();
            if selectors > 1 {
                let mut kept_selector = false;
                sanitized = flags(Some(&sanitized)).filter(|f| {
                    if !matches!(*f, "sysmem" | "gmem") { return true; }
                    if ambiguous || kept_selector { return false; }
                    kept_selector = true;
                    true
                }).collect::<Vec<_>>().join(",");
                if ambiguous {
                    eprintln!("aurora-turnip: conflicting inherited sysmem/gmem for app {}; choose one rendering mode", self.id);
                }
            }
            if stripped {
                eprintln!("aurora-turnip: stripped TU_DEBUG=noubwc to preserve UBWC direct scanout for app {}", self.id);
            }
            if sanitized.is_empty() && (stripped || ambiguous) {
                cmd.env_remove(TU);
            } else {
                cmd.env(TU, sanitized);
            }
        } else if self.mask && !self.disabled {
            cmd.env_remove(TU);
        }
    }
}

fn read(path: &Path) -> Result<Option<Value>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unavailable),
    };
    let meta = file.metadata().map_err(|_| Error::Unavailable)?;
    if !meta.is_file() || meta.len() > MAX {
        return Err(Error::Invalid);
    }
    let mut buf = Vec::new();
    file.take(MAX + 1).read_to_end(&mut buf).map_err(|_| Error::Unavailable)?;
    if buf.len() as u64 > MAX {
        return Err(Error::Invalid);
    }
    serde_json::from_slice(&buf).map(Some).map_err(|_| Error::Invalid)
}

fn load_at(id: u32, defaults: &Path, overrides: &Path) -> Result<Settings> {
    let base = read(defaults)?;
    let custom = read(overrides)?;
    if base.is_none() && custom.is_none() {
        return Err(Error::Unavailable);
    }
    // Armada overlays global at one level and replaces the *entire* games
    // map if it is present. The per-game env is merged with global later.
    let mut root = json!({"global":{},"games":{}});
    for raw in [base, custom].into_iter().flatten() {
        let map = raw.as_object().ok_or(Error::Invalid)?;
        if let Some(global) = section(map, "global")?
            && let Some(env) = global.get("env")
        {
            root["global"]["env"] = env.clone();
        }
        if let Some(games) = section(map, "games")? {
            root["games"] = json!({});
            let key = id.to_string();
            if let Some(game) = games.get(&key) {
                root["games"][key] = game.clone();
            }
        }
    }
    Settings::from_tweaks(id, &root)
}

pub fn load(id: u32) -> Result<Settings> {
    load_at(id, Path::new(FACTORY), Path::new(OVERRIDE))
}

// Diagnose an explicit selection only. Default loader discovery, directory
// entries, mixed ICDs and container-specific paths are deliberately unknown.
#[cfg(any(target_arch = "aarch64", test))]
fn missing_selected_turnip(value: &std::ffi::OsStr, mut missing: impl FnMut(&Path) -> bool) -> bool {
    use std::os::unix::ffi::OsStrExt;
    if value.is_empty() || value.as_bytes().len() > 4096 {
        return false;
    }
    let mut count = 0;
    for path in std::env::split_paths(value) {
        count += 1;
        let known_dir = path.parent().is_some_and(|p| p == Path::new("/usr/share/vulkan/icd.d") || p == Path::new("/etc/vulkan/icd.d"));
        let known_icd = path.file_name().and_then(|s| s.to_str()).is_some_and(|s|
            (s.starts_with("freedreno_icd.") || s.starts_with("turnip_icd.")) && s.ends_with(".json"));
        if count > 16 || !known_dir || !known_icd || !missing(&path) {
            return false;
        }
    }
    count != 0
}

/// Sanitize only a parent-process fallback that the child would otherwise
/// inherit. An explicit value, empty string or removal is always authoritative.
#[cfg(any(test, target_arch = "aarch64"))]
fn sanitize_process_fallback(cmd: &mut Command, id: u32, inherited: Option<&std::ffi::OsStr>) -> bool {
    if cmd.get_envs().any(|(k, _)| k == TU) { return false; }
    let Some(raw) = inherited.and_then(|v| v.to_str()) else { return false };
    let (filtered, removed) = sanitize_tu_debug_for_scanout(raw);
    if removed {
        if filtered.is_empty() { cmd.env_remove(TU); } else { cmd.env(TU, filtered); }
        eprintln!("aurora-turnip: stripped inherited process TU_DEBUG=noubwc for app {id}");
    }
    removed
}

#[cfg(target_arch = "aarch64")]
pub(crate) fn apply(cmd: &mut Command, id: Option<u32>) {
    let Some(id) = id.filter(|id| *id != 0) else { return };
    let effective = |key: &str| {
        match cmd.get_envs().find(|(k, _)| *k == key) {
            Some((_, value)) => value.map(|s| s.to_owned()),
            None => std::env::var_os(key),
        }
    };
    if let Some(value) = effective("VK_DRIVER_FILES").or_else(|| effective("VK_ICD_FILENAMES"))
        && missing_selected_turnip(&value, |p| matches!(p.metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound))
    {
        eprintln!("aurora-turnip: selected Turnip ICD manifest not found on the host for app {id}; check the selected driver or remove the override to use default discovery");
    }
    match load(id) {
        Ok(settings) => settings.apply(cmd),
        Err(Error::Invalid) => {
            eprintln!("aurora-turnip: invalid Armada tweaks for app {id}; keeping the launch environment unchanged");
            return;
        }
        Err(Error::Unavailable) => {}
    }
    sanitize_process_fallback(cmd, id, std::env::var_os(TU).as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sample(global: &str, own: Value) -> Settings {
        Settings::from_tweaks(
            999901,
            &json!({
                "global":{"env":{"TU_DEBUG":global,"OTHER":"private"}},
                "games":{"999901":own,"999902":{"env":{"TU_DEBUG":"other"}}}
            }),
        )
        .unwrap()
    }

    #[test]
    fn wave5_turnip_alert_requires_positive_absence_of_every_selected_system_icd() {
        let a = "/usr/share/vulkan/icd.d/freedreno_icd.aarch64.json";
        let b = "/etc/vulkan/icd.d/turnip_icd.json";
        let paths = std::env::join_paths([a, b]).unwrap();
        assert!(missing_selected_turnip(&paths, |_| true));
        assert!(!missing_selected_turnip(&paths, |p| p == Path::new(a)));
        for unknown in ["", "/usr/share/vulkan/icd.d", "/tmp/turnip_icd.json", "/etc/vulkan/icd.d/unrelated.json"] {
            assert!(!missing_selected_turnip(unknown.as_ref(), |_| panic!("do not probe unknown paths")));
        }
    }

    #[test]
    fn process_fallback_is_child_only_and_cannot_override_an_explicit_removal() {
        let raw = std::ffi::OsStr::new("gmem,NOUBWC");
        let mut cmd = Command::new("unused");
        assert!(sanitize_process_fallback(&mut cmd, 0x8000_0001, Some(raw)));
        assert!(!sanitize_process_fallback(&mut cmd, 0x8000_0001, Some(raw)));
        assert_eq!(cmd.get_envs().find(|(k,_)| *k == TU).and_then(|(_,v)|v).and_then(|v|v.to_str()),Some("gmem"));
        cmd.env_remove(TU);
        assert!(!sanitize_process_fallback(&mut cmd, 2, Some(raw)));
        assert_eq!(cmd.get_envs().find(|(k,_)| *k == TU).unwrap().1,None);
        assert_eq!(raw.to_str(), Some("gmem,NOUBWC"));
    }

    #[test]
    fn config_readback_reports_sanitizer_warning_without_mutating_the_source() {
        let a = sample("sysmem,NOUBWC", json!({}));
        let b = sample("sysmem,NOUBWC", json!({"env":{"TU_DEBUG":"gmem"}}));
        let mixed = sample("sysmem,gmem", json!({}));
        assert_eq!(a.config_readout(), (Some(Mode::Sysmem), true));
        assert_eq!(b.config_readout(), (Some(Mode::Gmem), false));
        assert_eq!(mixed.config_readout(), (None, false));
        let mut cmd = Command::new("unused");
        a.apply(&mut cmd);
        a.apply(&mut cmd);
        assert_eq!(cmd.get_envs().find(|(k,_)| *k == TU).and_then(|(_,v)|v).and_then(|v|v.to_str()),Some("sysmem"));
        assert_eq!(a.config_readout(), (Some(Mode::Sysmem), true));
    }

    #[test]
    fn stage_preserves_noubwc_and_other_fields_without_changing_a_stale_document() {
        let original = json!({"global":{"env":{"TU_DEBUG":"noubwc,gmem"}},"games":{
            "7":{"env":{"TU_DEBUG":"NOUBWC,gmem","KEEP":"unchanged"}},
            "8":{"env":{"OTHER":true}}
        }});
        let base = Settings::from_tweaks(7, &original).unwrap();
        let change = base.change(Mode::Sysmem).unwrap();
        let next = change.stage(&original).unwrap();
        assert_eq!(next["games"]["7"]["env"],json!({"TU_DEBUG":"NOUBWC,sysmem","KEEP":"unchanged"}));
        assert_eq!(original["games"]["7"]["env"]["TU_DEBUG"], "NOUBWC,gmem");
        assert_eq!(next["games"]["8"], original["games"]["8"]);
        let mut concurrent = original.clone();
        concurrent["games"]["7"]["env"]["TU_DEBUG"] = json!("other");
        let before_failure = concurrent.clone();
        assert!(change.stage(&concurrent).is_err());
        assert_eq!(concurrent, before_failure);
        let auto = base.change(Mode::Auto).unwrap().stage(&original).unwrap();
        assert_eq!(auto["games"]["7"]["env"]["TU_DEBUG"], "NOUBWC");
    }

    #[test]
    fn three_modes_keep_noubwc_and_restore_the_exact_original_key_without_touching_other_games() {
        let original = json!({"global":{"env":{"TU_DEBUG":"global,noubwc"}},"games":{
            "7":{"env":{"TU_DEBUG":"NOubwc  keep,gmem","OTHER":"old"}},
            "8":{"env":{"TU_DEBUG":"noubwc,sysmem"}}
        }});
        let mut cur = original.clone();
        for (mode, expected) in [(Mode::Sysmem,"NOubwc,keep,sysmem"), (Mode::Gmem,"NOubwc,keep,gmem"),
                (Mode::Auto,"NOubwc,keep")] {
            let settings = Settings::from_tweaks(7, &cur).unwrap();
            let step = settings.change(mode).unwrap();
            let next = step.stage(&cur).unwrap();
            assert_eq!(next["games"]["7"]["env"][TU], expected);
            assert_eq!(next["games"]["8"], original["games"]["8"]);
            assert_eq!(step.restore_in_memory(&next, &cur).unwrap(), cur);
            let mut stale = next.clone();
            stale["games"]["7"]["env"][TU] = json!("newer-selection");
            assert!(step.restore_in_memory(&stale, &cur).is_err());
            cur = next;
        }
        for (game, raw) in [(json!({}), false), (json!({"7":{"env":{"TU_DEBUG":null}}}), true)] {
            let orig = json!({"global":{"env":{"TU_DEBUG":"noubwc"}},"games":game});
            let step = Settings::from_tweaks(7, &orig).unwrap().change(Mode::Sysmem).unwrap();
            let staged = step.stage(&orig).unwrap();
            let mut changed = staged.clone();
            changed["games"]["8"] = json!({"other":"keep"});
            let restored = step.restore_in_memory(&changed, &orig).unwrap();
            assert_eq!(restored["games"].get("7").is_some(), raw);
            assert_eq!(restored["games"].get("7"), orig["games"].get("7"));
            assert_eq!(restored["games"]["8"], json!({"other":"keep"}));
        }
    }

    #[test]
    fn mode_changes_only_rewrite_current_render_path_flags() {
        let s = sample(
            "perf,nobin",
            json!({"env":{"TU_DEBUG":"nobin sysmem,perf,gmem","LD_PRELOAD":"private"}}),
        );
        assert_eq!(s.mode(), None);
        assert_eq!(
            s.change(Mode::Sysmem).unwrap().patch(),
            json!({"path":["games","999901","env","TU_DEBUG"],"value":"nobin,perf,sysmem"})
        );
        assert_eq!(s.change(Mode::Gmem).unwrap().patch()["value"], "nobin,perf,gmem");
        assert_eq!(s.change(Mode::Auto).unwrap().patch()["value"], "nobin,perf");
        let same = sample("perf", json!({"env":{"TU_DEBUG":"perf,gmem"}}));
        assert_eq!(
            same.change(Mode::Auto).unwrap().patch(),
            json!({"path":["games","999901","env","TU_DEBUG"],"remove":true})
        );
        assert!(same.change(Mode::Gmem).is_none());
        let change = same.change(Mode::Auto).unwrap();
        assert!(!change.confirmed(&same));
        assert!(change.confirmed(&sample("perf", json!({}))));
        assert!(sample("perf", json!({})).change(Mode::Auto).is_none());
    }

    #[test]
    fn explicit_auto_can_override_forced_global_and_disabled_games_never_write() {
        let s = sample("sysmem", json!({}));
        assert_eq!(s.mode(), Some(Mode::Sysmem));
        assert!(!s.overridden());
        let change = s.change(Mode::Auto).unwrap();
        assert_eq!(change.patch()["value"], "");
        let forced_auto = sample("sysmem", json!({"env":{"TU_DEBUG":""}}));
        assert!(forced_auto.overridden());
        assert_eq!(forced_auto.mode(), Some(Mode::Auto));
        assert!(change.confirmed(&forced_auto));
        assert!(forced_auto.change(Mode::Auto).is_none());
        let blocked = sample("gmem", json!({"enabled":false,"env":{"TU_DEBUG":"sysmem"}}));
        assert_eq!(blocked.mode(), Some(Mode::Gmem));
        assert!(blocked.change(Mode::Auto).is_none());
        assert!(!blocked.overridden());
        let unset = sample("gmem", json!({"env":{"TU_DEBUG":null}}));
        assert_eq!(unset.effective(), None);
        assert_eq!(unset.change(Mode::Auto).unwrap().patch()["value"], "");
    }

    #[test]
    fn game_environment_obeys_explicit_options_and_excludes_every_other_key() {
        let s = sample("noprefetch,gmem", json!({"env":{"SHELL":"no"}}));
        let mut cmd = Command::new("private-test");
        s.apply(&mut cmd);
        let mut actual = cmd.get_envs();
        assert_eq!(actual.next(), Some((TU.as_ref(), Some("noprefetch,gmem".as_ref()))));
        assert_eq!(actual.next(), None);
        for val in [Some(""), None, Some("sysmem")] {
            if let Some(v) = val {
                cmd.env(TU, v);
            } else {
                cmd.env_remove(TU);
            }
            s.apply(&mut cmd);
            assert_eq!(cmd.get_envs().next().unwrap().1, val.map(AsRef::as_ref));
        }
    }

    #[test]
    fn alternating_game_modes_leave_neither_duplicate_selectors_nor_rollback_residue() {
        let original = json!({"global":{"env":{"TU_DEBUG":"perf,sysmem,sysmem"}},"games":{}});
        let s = Settings::from_tweaks(42, &original).unwrap();
        let to_gmem = s.change(Mode::Gmem).unwrap();
        let staged = to_gmem.stage(&original).unwrap();
        for (config, expected) in [(&original, "perf,sysmem"), (&staged, "perf,gmem"), (&original, "perf,sysmem")] {
            let mut cmd = Command::new("not-run");
            Settings::from_tweaks(42, config).unwrap().apply(&mut cmd);
            assert_eq!(cmd.get_envs().collect::<Vec<_>>(), vec![(TU.as_ref(), Some(expected.as_ref()))]);
        }
        let restored = to_gmem.restore_in_memory(&staged, &original).unwrap();
        assert_eq!(restored, original);
        assert_eq!(to_gmem.restore_in_memory(&restored, &original).unwrap(), original);
        let mut unrelated = restored.clone();
        unrelated["games"]["99"] = json!({"note":"keep"});
        assert_eq!(to_gmem.restore_in_memory(&unrelated, &original).unwrap(), unrelated);
    }

    #[test]
    fn merge_matches_system_across_missing_override_and_replaced_game_map() {
        let dir = std::env::temp_dir().join(format!(
            "aurora-turnip-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        let base = dir.join("defaults.json");
        let custom = dir.join("user.json");
        assert!(matches!(load_at(7, &base, &custom), Err(Error::Unavailable)));
        fs::write(
            &base,
            br#"{"global":{"env":{"TU_DEBUG":"sysmem"}},"games":{"7":{"env":{"TU_DEBUG":"gmem"}}}}"#,
        )
        .unwrap();
        assert_eq!(load_at(7, &base, &custom).unwrap().mode(), Some(Mode::Gmem));
        fs::write(&custom, br#"{"global":{"hdr":"auto"},"games":{"8":{}}}"#).unwrap();
        assert_eq!(load_at(7, &base, &custom).unwrap().mode(), Some(Mode::Sysmem));
        fs::write(&custom, br#"{"global":{"env":{"OTHER":true}},"games":{}}"#).unwrap();
        assert_eq!(load_at(7, &base, &custom).unwrap().effective(), None);
        fs::write(&custom, br#"{"games":{"7":{"env":{"TU_DEBUG":12}}}}"#).unwrap();
        assert!(matches!(load_at(7, &base, &custom), Err(Error::Invalid)));
        fs::remove_file(&custom).unwrap();
        std::os::unix::fs::symlink(&base, &custom).unwrap();
        assert!(matches!(load_at(7, &base, &custom), Err(Error::Unavailable)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ambiguous_inherited_render_modes_do_not_override_explicit_child_options() {
        for (raw, expected) in [("sysmem,gmem", None), ("noubwc,gmem,perf,sysmem", Some("perf"))] {
            let s = sample(raw, json!({}));
            let mut cmd = Command::new("fixture"); s.apply(&mut cmd);
            assert_eq!(cmd.get_envs().next().unwrap().1, expected.map(AsRef::as_ref));
            cmd.env(TU, "sysmem"); s.apply(&mut cmd);
            assert_eq!(cmd.get_envs().next().unwrap().1, Some("sysmem".as_ref()));
        }
    }

    #[test]
    fn noubwc_is_stripped_from_tweaks_but_explicit_cmd_override_is_preserved() {
        assert_eq!(sanitize_tu_debug_for_scanout("noubwc,gmem"), ("gmem".to_owned(), true));
        assert_eq!(sanitize_tu_debug_for_scanout("NOUBWC"), (String::new(), true));
        assert_eq!(sanitize_tu_debug_for_scanout("noprefetch,gmem"), ("noprefetch,gmem".to_owned(), false));

        // Inherited tweak with noubwc + gmem strips noubwc and keeps gmem.
        let mixed = sample("noubwc,gmem", json!({}));
        let mut cmd = Command::new("private-test");
        mixed.apply(&mut cmd);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert_eq!(envs, vec![(TU.as_ref(), Some("gmem".as_ref()))]);

        // Remove TU_DEBUG explicitly so the child cannot inherit a stale host setting.
        let only_noubwc = sample("noubwc", json!({}));
        let mut cmd_only = Command::new("private-test");
        only_noubwc.apply(&mut cmd_only);
        assert_eq!(cmd_only.get_envs().next(), Some((TU.as_ref(), None)));
        let masked = sample("gmem", json!({"env":{"TU_DEBUG":null}}));
        let mut masked_cmd = Command::new("private-test");
        masked.apply(&mut masked_cmd);
        assert_eq!(masked_cmd.get_envs().next(), Some((TU.as_ref(), None)));

        // Explicit user launch option TU_DEBUG=noubwc on cmd is never overwritten.
        let mut explicit = Command::new("private-test");
        explicit.env(TU, "noubwc");
        mixed.apply(&mut explicit);
        let envs_exp: Vec<_> = explicit.get_envs().collect();
        assert_eq!(envs_exp, vec![(TU.as_ref(), Some("noubwc".as_ref()))]);
    }
}
