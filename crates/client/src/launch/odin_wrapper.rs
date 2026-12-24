//! Saved wrapper policy for standalone ARM library games. This checks the
//! command Aurora assembles, not what a game or a third-party tool may do
//! after launch. Never edit the stored options or retry via official Steam.
use super::{UserOptions, is_env_name};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::process::Command;

const INVALID_TEXT: &str = "Launch Options contain a null character. Retype the options for this game and try again. Your settings were kept.";
const BAD_EDIT: &str = "Invalid Launch Options. Close unmatched quotes and remove line breaks or control characters before retrying. Your settings were kept.";
const DUPLICATE_HUD_FLAG: &str = "MangoHud --dlsym is repeated. Keep one --dlsym before %command%; leave game arguments after it. Your settings were kept.";
const STEAM: &str = "Steam cannot run as a launch wrapper. Review Launch Options. Your settings were kept.";
const UNKNOWN: &str =
    "Aurora cannot verify this launch wrapper. Check Launch Options for commands before %command%. Your settings were kept.";
const VARIABLE: &str =
    "A launch variable could redirect the game. Check Launch Options and the session environment. Your settings were kept.";
const UNAVAILABLE: &str = "A system launch wrapper is missing or untrusted. Check Launch Options. Your settings were kept.";
const TARGET: &str = "The env wrapper cannot safely pass this executable path. Check Launch Options. Your settings were kept.";
const CONFLICT: &str =
    "Conflicting frame-generation or launch wrappers were requested. Review Launch Options and plugin settings. Your settings were kept.";
const GAMESCOPE_WSI: &str = "ENABLE_GAMESCOPE_WSI";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WrapperKind {
    Armada,
    GameMode,
    Npu,
    LsfgVk,
    Vela,
    MangoHud,
}

/// Frame generation / upscaling plugin wrapper requested alongside a launch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameGenPlugin {
    #[default]
    None,
    LsfgVk,
    Vela,
}

/// Cross-plugin wrapper and default-environment requests (Armada Control,
/// GameMode, NPU, LSFG-VK/SGSR, Vela, MangoHud) merged with a game's Launch Options.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginLaunchSpec {
    pub armada_control: bool,
    pub gamemode: bool,
    pub npu_wrapper: bool,
    pub framegen: FrameGenPlugin,
    pub mangohud: bool,
    pub mangohud_dlsym: bool,
    /// Plugin-provided default variables. Explicit per-game user variables take precedence.
    pub env: Vec<(String, String)>,
}

/// Conflicting wrapper or frame-generation combination surfaced to callers
/// instead of silently overwriting user settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WrapperConflict {
    /// Both LSFG-VK/SGSR and Vela frame generation / upscaling were enabled.
    ConflictingFrameGen,
    /// A requested wrapper/plugin contradicts an explicit user environment override.
    ContradictsUserOverride(&'static str),
}

/// Failure when composing plugin wrappers with user Launch Options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WrapperComposeError {
    Policy(&'static str),
    Conflict(WrapperConflict),
}

impl fmt::Display for WrapperComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Policy(msg) => f.write_str(msg),
            Self::Conflict(WrapperConflict::ConflictingFrameGen) => {
                f.write_str("LSFG-VK/SGSR and Vela both request frame generation. Choose one in Launch Options or plugin settings and retry. Your settings were kept.")
            }
            Self::Conflict(WrapperConflict::ContradictsUserOverride(key)) => {
                write!(f, "Plugin wrapper conflicts with explicit {key} setting. Your settings were kept.")
            }
        }
    }
}

impl std::error::Error for WrapperComposeError {}

/// Canonical, idempotent launch options produced by combining cross-plugin
/// wrappers with a game's or non-Steam shortcut's saved Launch Options.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ComposedLaunch {
    pub env: Vec<(String, String)>,
    pub wrapper: Vec<String>,
    pub args: Vec<String>,
}

impl ComposedLaunch {
    /// Render back into a shell-quoted Launch Options string that round-trips
    /// losslessly through `UserOptions::parse`, preserving spaces and quotes.
    pub fn to_launch_options(&self) -> String {
        format_options(&self.env, &self.wrapper, &self.args)
    }

    /// Apply composed environment variables and canonical wrapper chain onto `cmd`.
    pub fn wrap(&self, cmd: Command) -> Command {
        UserOptions {
            env: self.env.clone(),
            wrapper: self.wrapper.clone(),
            args: self.args.clone(),
        }
        .wrap(cmd)
    }
}

impl From<ComposedLaunch> for UserOptions {
    fn from(value: ComposedLaunch) -> Self {
        Self { env: value.env, wrapper: value.wrapper, args: value.args }
    }
}

impl From<UserOptions> for ComposedLaunch {
    fn from(value: UserOptions) -> Self {
        Self { env: value.env, wrapper: value.wrapper, args: value.args }
    }
}

fn parse_game_key_app_id(game: &str) -> Option<u32> {
    let raw = game
        .strip_prefix("steam:")
        .or_else(|| game.strip_prefix("shortcut:"))?;
    raw.parse::<u32>().ok().filter(|&id| id != 0)
}

impl ComposedLaunch {
    /// Only this child receives the projection. No process-global env or last-
    /// game singleton is touched, so overlapping games and failed starts need
    /// no asynchronous cleanup and cannot overwrite a later game's choices.
    pub(super) fn wrap_child(&self, cmd: Command, game: &str, dedicated_wayland: bool) -> Command {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", not(test)))]
        {
            let tweaks = match super::armada_session::read_default_game_tweaks_layered() {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!(game, error = %err, "armada game-tweaks.json invalid; preserving launch TU_DEBUG");
                    None
                }
            };
            let inherited = std::env::var(super::armada_session::ENV_TU_DEBUG).ok();
            self.wrap_child_with_tweaks(cmd, game, dedicated_wayland, tweaks.as_ref(), inherited.as_deref())
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64", not(test))))]
        {
            self.wrap_child_with_tweaks(cmd, game, dedicated_wayland, None, None)
        }
    }

    /// Child-scoped launch projection with explicit `game-tweaks.json` Turnip
    /// `TU_DEBUG` injection (propagated through native, Wine, Proton, Lepton,
    /// and Armada wrappers regardless of `AURORA_ODIN_SESSION`).
    pub(super) fn wrap_child_with_tweaks(
        &self,
        mut cmd: Command,
        game: &str,
        dedicated_wayland: bool,
        tweaks: Option<&super::armada_session::ArmadaGameTweaksFile>,
        inherited_tu_debug: Option<&str>,
    ) -> Command {
        let mut scope = LaunchEnvState::new(BTreeMap::new());
        scope.enter_game(game, self, dedicated_wayland);
        scope.apply_to_command(&mut cmd);
        // Strip the login marker even if the input command (or parent process)
        // already supplied it. UserOptions::wrap preserves explicit removals.
        cmd.env_remove("AURORA_ODIN_SESSION");
        if (tweaks.is_some() || inherited_tu_debug.is_some())
            && !wrapper_declares_env(&self.wrapper, &[super::armada_session::ENV_TU_DEBUG])
            && let Some(app_id) = parse_game_key_app_id(game)
        {
            super::armada_session::apply_turnip_tu_debug_to_command(
                &mut cmd,
                app_id,
                tweaks,
                inherited_tu_debug,
            );
        }
        // The target already has its typed arguments. Wrapping a second time
        // with self.env would reintroduce entries intentionally scrubbed above.
        UserOptions { env: vec![], wrapper: self.wrapper.clone(), args: vec![] }.wrap(cmd)
    }
}

/// Tracks a clean baseline environment across game launches so per-game
/// overrides (display driver, Auto HDR, framegen, Armada Control, wrappers)
/// never leak between games or remain active after game exit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchEnvState {
    baseline: BTreeMap<String, String>,
    current: BTreeMap<String, String>,
    explicit_game_keys: BTreeSet<String>,
    active_game: Option<String>,
    active_wrappers: Vec<String>,
    dedicated_wayland: bool,
}

impl LaunchEnvState {
    pub fn new(baseline: BTreeMap<String, String>) -> Self {
        Self {
            current: baseline.clone(),
            baseline,
            explicit_game_keys: BTreeSet::new(),
            active_game: None,
            active_wrappers: Vec::new(),
            dedicated_wayland: false,
        }
    }

    pub fn active_game(&self) -> Option<&str> {
        self.active_game.as_deref()
    }

    pub fn active_wrappers(&self) -> &[String] {
        &self.active_wrappers
    }

    pub fn baseline_env(&self) -> &BTreeMap<String, String> {
        &self.baseline
    }

    pub fn current_env(&self) -> &BTreeMap<String, String> {
        &self.current
    }

    /// Enter a game (restoring the clean baseline first if switching from another game).
    pub fn enter_game(&mut self, game_key: impl Into<String>, composed: &ComposedLaunch, dedicated_wayland: bool) {
        self.current = self.baseline.clone();
        self.explicit_game_keys.clear();
        self.current.remove("AURORA_ODIN_SESSION");
        if dedicated_wayland
            && self
                .current
                .get(GAMESCOPE_WSI)
                .is_some_and(|value| value == "1")
        {
            self.current.remove(GAMESCOPE_WSI);
        }
        for (key, value) in &composed.env {
            if key == "AURORA_ODIN_SESSION" || (dedicated_wayland && key == GAMESCOPE_WSI && value == "1") {
                continue;
            }
            self.explicit_game_keys.insert(key.clone());
            self.current.insert(key.clone(), value.clone());
        }
        self.active_game = Some(game_key.into());
        self.active_wrappers = composed.wrapper.clone();
        self.dedicated_wayland = dedicated_wayland;
    }

    /// Apply resolved Armada `game-tweaks.json` Turnip `TU_DEBUG` settings for
    /// the active game without mutating the baseline environment.
    pub fn apply_turnip_tweaks(
        &mut self,
        app_id: u32,
        tweaks: &super::armada_session::ArmadaGameTweaksFile,
    ) -> Option<super::armada_session::TurnipTuDebugResolution> {
        if self.active_game.is_none() {
            return None;
        }
        if wrapper_declares_env(&self.active_wrappers, &[super::armada_session::ENV_TU_DEBUG]) {
            return Some(tweaks.resolve_turnip_tu_debug(app_id));
        }
        let tu_key = super::armada_session::ENV_TU_DEBUG;
        let explicit = self.explicit_game_keys.contains(tu_key);
        let inherited = if explicit {
            None
        } else {
            self.current.remove(tu_key)
        };
        let res = super::armada_session::apply_turnip_tu_debug_to_env_map(
            &mut self.current,
            app_id,
            Some(tweaks),
            inherited.as_deref(),
        );
        if !explicit
            && matches!(res.directive, super::armada_session::TurnipTuDebugDirective::Unchanged)
            && !self.current.contains_key(tu_key)
            && let Some(raw) = inherited
            && !super::armada_session::sanitize_tu_debug_for_scanout(&raw).1
        {
            self.current.insert(tu_key.to_string(), raw);
        }
        Some(res)
    }

    /// Apply a launch-scoped override (e.g. display routing) without mutating the baseline.
    pub fn apply_override(&mut self, key: impl Into<String>, value: Option<String>) {
        // Late teardown/graphics callbacks cannot change a restored baseline.
        if self.active_game.is_none() {
            return;
        }
        let key = key.into();
        if !is_env_name(&key) {
            return;
        }
        if key == "AURORA_ODIN_SESSION" {
            self.current.remove(&key);
            return;
        }
        self.explicit_game_keys.insert(key.clone());
        match value {
            Some(v) => {
                if v.chars().any(|c| c.is_control() && c != '\t') {
                    return;
                }
                if self.dedicated_wayland && key == GAMESCOPE_WSI && v == "1" {
                    self.current.remove(&key);
                    return;
                }
                self.current.insert(key, v);
            }
            None => {
                self.current.remove(&key);
            }
        }
    }

    /// Restore the exact clean default baseline environment and wrapper state on game exit.
    pub fn exit_game(&mut self) {
        self.current = self.baseline.clone();
        self.explicit_game_keys.clear();
        self.active_game = None;
        self.active_wrappers.clear();
        self.dedicated_wayland = false;
    }

    /// Apply the active game's environment delta relative to the baseline onto `cmd`.
    pub fn apply_to_command(&self, cmd: &mut Command) {
        for key in self.baseline.keys() {
            if !self.current.contains_key(key) {
                cmd.env_remove(key);
            }
        }
        for (key, value) in &self.current {
            if self.baseline.get(key) != Some(value) {
                cmd.env(key, value);
            }
        }
    }
}

// A single env invocation observes the last assignment for each key. Do
// not merge across invocations: an intervening wrapper might read its env.
fn keep_last_env_assignments(segment: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    segment.reverse();
    segment.retain(|word| {
        word.split_once('=').is_none_or(|(key, _)| seen.insert(key.to_owned()))
    });
    segment.reverse();
}

fn is_env_wrapper(word: &str) -> bool {
    matches!(word, "env" | "/usr/bin/env" | "/bin/env")
}

fn known_wrapper(word: &str) -> Option<(WrapperKind, &'static str)> {
    match word {
        // ArmadaOS installs this wrapper in libexec; never resolve its bare name via PATH.
        "/usr/libexec/armada/armada-game-launch" => Some((WrapperKind::Armada, "/usr/libexec/armada/armada-game-launch")),
        "armada-run" | "/usr/bin/armada-run" | "/bin/armada-run" => {
            Some((WrapperKind::Armada, "/usr/bin/armada-run"))
        }
        "gamemoderun" | "/usr/bin/gamemoderun" | "/bin/gamemoderun" => {
            Some((WrapperKind::GameMode, "/usr/bin/gamemoderun"))
        }
        "odin3-npu-run" | "/usr/bin/odin3-npu-run" | "/bin/odin3-npu-run" => {
            Some((WrapperKind::Npu, "/usr/bin/odin3-npu-run"))
        }
        "npu-run" | "/usr/bin/npu-run" | "/bin/npu-run" => {
            Some((WrapperKind::Npu, "/usr/bin/npu-run"))
        }
        "lsfg-vk" | "/usr/bin/lsfg-vk" | "/bin/lsfg-vk" => Some((WrapperKind::LsfgVk, "/usr/bin/lsfg-vk")),
        "vela" | "/usr/bin/vela" | "/bin/vela" => Some((WrapperKind::Vela, "/usr/bin/vela")),
        "vela-run" | "/usr/bin/vela-run" | "/bin/vela-run" => Some((WrapperKind::Vela, "/usr/bin/vela-run")),
        "vela-launch" | "/usr/bin/vela-launch" | "/bin/vela-launch" => {
            Some((WrapperKind::Vela, "/usr/bin/vela-launch"))
        }
        "mangohud" | "/usr/bin/mangohud" | "/bin/mangohud" => {
            Some((WrapperKind::MangoHud, "/usr/bin/mangohud"))
        }
        _ => None,
    }
}

/// Inspect only env operands in the launch prefix, not game arguments.
/// Keep this separate from wrapper validation: an observed option is not
/// permission to execute it. Known wrappers still run with the normal inherited
/// defaults and can make their own runtime environment changes.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn wrapper_declares_env(mut words: &[String], keys: &[&str]) -> bool {
    while let Some((program, args)) = words.split_first() {
        words = args;
        if is_env_wrapper(program) {
            // env interprets options before assignments and stops at --.
            while let Some((arg, rest)) = words.split_first() {
                match arg.as_str() {
                    "--" => {
                        words = rest;
                        break;
                    }
                    "-" | "-i" | "--ignore-environment" => return true,
                    "-u" | "--unset" => {
                        let Some((name, tail)) = rest.split_first() else { return false };
                        if keys.contains(&name.as_str()) {
                            return true;
                        }
                        words = tail;
                    }
                    arg => {
                        let Some(name) = arg.strip_prefix("--unset=").or_else(|| arg.strip_prefix("-u")) else { break };
                        if keys.contains(&name) {
                            return true;
                        }
                        words = rest;
                    }
                }
            }
            while let Some((arg, rest)) = words.split_first() {
                let Some((name, _)) = arg.split_once('=') else { break };
                if !is_env_name(name) {
                    break;
                }
                if keys.contains(&name) {
                    return true;
                }
                words = rest;
            }
        } else if let Some((kind, _)) = known_wrapper(program) {
            if kind == WrapperKind::MangoHud && words.first().is_some_and(|word| word == "--dlsym") {
                words = &words[1..];
            }
        } else {
            // No inferred choice in an opaque suffix. The real ARM guest
            // still has to pass its existing, independent wrapper policy.
            break;
        }
    }
    false
}

fn is_truthy(value: &str) -> bool {
    value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("on")
        || value.eq_ignore_ascii_case("yes")
}

fn is_falsy(value: &str) -> bool {
    value == "0"
        || value.eq_ignore_ascii_case("false")
        || value.eq_ignore_ascii_case("off")
        || value.eq_ignore_ascii_case("no")
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameGenSignals {
    armada_on: bool,
    armada_off: bool,
    npu_on: bool,
    npu_off: bool,
    lsfg_on: bool,
    lsfg_off: bool,
    vela_on: bool,
    vela_off: bool,
    mangohud_on: bool,
    mangohud_off: bool,
}

fn signals_from_env<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> FrameGenSignals {
    let mut effective = BTreeMap::new();
    for (key, value) in pairs {
        effective.insert(key, value);
    }
    let mut sig = FrameGenSignals::default();
    for (key, value) in effective {
        match key {
            "DISABLE_LSFG_SGSR" | "DISABLE_LSFG_VK" => {
                if value == "0" {
                    sig.lsfg_on = true;
                } else if value == "1" {
                    sig.lsfg_off = true;
                }
            }
            "ENABLE_LSFG_VK" | "ENABLE_LSFG" => {
                if is_truthy(value) {
                    sig.lsfg_on = true;
                } else if is_falsy(value) {
                    sig.lsfg_off = true;
                }
            }
            "LSFG_PROCESS" => {
                if !value.is_empty() {
                    sig.lsfg_on = true;
                }
            }
            "LSFG_MULTIPLIER" => {
                if !value.is_empty() && value != "0" && value != "1" {
                    sig.lsfg_on = true;
                }
            }
            "ENABLE_VELA" | "VELA_ENABLED" | "VELA_FRAMEGEN" => {
                if is_truthy(value) {
                    sig.vela_on = true;
                } else if is_falsy(value) {
                    sig.vela_off = true;
                }
            }
            // Real Vela 0.25.1/0.32.1 NPU frame generation (`VELA_NPUFG=1`) conflicts
            // with LSFG-VK frame generation; `VELA_NPUFG=0` leaves Vela SR unaffected.
            "VELA_NPUFG" => {
                if is_truthy(value) {
                    sig.vela_on = true;
                }
            }
            "DISABLE_VELA" => {
                if value == "0" {
                    sig.vela_on = true;
                } else if value == "1" {
                    sig.vela_off = true;
                }
            }
            "VELA_MODE" => {
                if value.is_empty() {
                    continue;
                }
                if is_falsy(value) || value.eq_ignore_ascii_case("none") || value.eq_ignore_ascii_case("disabled") {
                    sig.vela_off = true;
                } else {
                    sig.vela_on = true;
                }
            }
            "MANGOHUD" => {
                if is_truthy(value) {
                    sig.mangohud_on = true;
                } else if is_falsy(value) {
                    sig.mangohud_off = true;
                }
            }
            "ENABLE_ARMADA_CONTROL" => {
                if is_truthy(value) {
                    sig.armada_on = true;
                } else if is_falsy(value) {
                    sig.armada_off = true;
                }
            }
            "DISABLE_ARMADA_CONTROL" => {
                if value == "0" {
                    sig.armada_on = true;
                } else if value == "1" {
                    sig.armada_off = true;
                }
            }
            "ENABLE_NPU" | "ODIN_NPU_ENABLE" => {
                if is_truthy(value) {
                    sig.npu_on = true;
                } else if is_falsy(value) {
                    sig.npu_off = true;
                }
            }
            "DISABLE_NPU" | "ODIN_NPU_DISABLE" => {
                if value == "0" {
                    sig.npu_on = true;
                } else if value == "1" {
                    sig.npu_off = true;
                }
            }
            _ => {}
        }
    }
    sig
}

impl FrameGenSignals {
    fn from_plugins(p: &PluginLaunchSpec, explicit: &BTreeSet<&str>) -> Self {
        // A shadowed env default will not reach the child. Typed wrapper
        // requests below still count, regardless of explicit opt-outs.
        let mut signals = signals_from_env(p.env.iter().filter(|(k, _)| !explicit.contains(k.as_str()))
            .map(|(k, v)| (k.as_str(), v.as_str())));
        signals.armada_on |= p.armada_control;
        signals.npu_on |= p.npu_wrapper;
        signals.mangohud_on |= p.mangohud;
        signals.lsfg_on |= p.framegen == FrameGenPlugin::LsfgVk;
        signals.vela_on |= p.framegen == FrameGenPlugin::Vela;
        signals
    }

    fn combined(self, b: Self) -> Self {
        Self {
            armada_on: self.armada_on || b.armada_on, armada_off: self.armada_off || b.armada_off,
            npu_on: self.npu_on || b.npu_on, npu_off: self.npu_off || b.npu_off,
            lsfg_on: self.lsfg_on || b.lsfg_on, lsfg_off: self.lsfg_off || b.lsfg_off,
            vela_on: self.vela_on || b.vela_on, vela_off: self.vela_off || b.vela_off,
            mangohud_on: self.mangohud_on || b.mangohud_on, mangohud_off: self.mangohud_off || b.mangohud_off,
        }
    }
}

fn check_internal_signals(sig: FrameGenSignals) -> Result<(), WrapperConflict> {
    if sig.lsfg_on && sig.vela_on {
        return Err(WrapperConflict::ConflictingFrameGen);
    }
    if sig.lsfg_on && sig.lsfg_off {
        return Err(WrapperConflict::ContradictsUserOverride("DISABLE_LSFG_SGSR"));
    }
    if sig.vela_on && sig.vela_off {
        return Err(WrapperConflict::ContradictsUserOverride("ENABLE_VELA"));
    }
    if sig.armada_on && sig.armada_off {
        return Err(WrapperConflict::ContradictsUserOverride("ENABLE_ARMADA_CONTROL"));
    }
    if sig.npu_on && sig.npu_off {
        return Err(WrapperConflict::ContradictsUserOverride("ENABLE_NPU"));
    }
    if sig.mangohud_on && sig.mangohud_off {
        return Err(WrapperConflict::ContradictsUserOverride("MANGOHUD"));
    }
    Ok(())
}

fn user_prefix_signals(env: &[(String, String)], wrapper: &[String]) -> FrameGenSignals {
    let pairs = env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .chain(wrapper.iter().filter_map(|w| w.split_once('=')).filter(|(k, _)| is_env_name(k)));
    let mut sig = signals_from_env(pairs);
    for word in wrapper {
        if let Some((kind, _)) = known_wrapper(word) {
            match kind {
                WrapperKind::Armada => sig.armada_on = true,
                WrapperKind::Npu => sig.npu_on = true,
                WrapperKind::LsfgVk => sig.lsfg_on = true,
                WrapperKind::Vela => sig.vela_on = true,
                WrapperKind::MangoHud => sig.mangohud_on = true,
                WrapperKind::GameMode => {}
            }
        }
    }
    sig
}

pub(super) fn detect_user_conflict(env: &[(String, String)], wrapper: &[String]) -> Result<(), WrapperConflict> {
    check_internal_signals(user_prefix_signals(env, wrapper))
}

/// Default-mode frame-generation signals. Unlike `user_prefix_signals` this
/// also recognizes arbitrary plugin wrapper paths by their exact executable
/// name (e.g. `~/.local/share/vela/bin/vela-launch`), while properly tracking
/// `env` unsets (`-u`/`--unset`/`-i`) and ignoring non-command tokens such as
/// `KEY=VALUE` assignments or CLI flags (`--backup=/tmp/vela`).
fn permissive_user_signals(env: &[(String, String)], wrapper: &[String]) -> FrameGenSignals {
    let mut effective: BTreeMap<&str, &str> = BTreeMap::new();
    for (key, value) in env {
        effective.insert(key.as_str(), value.as_str());
    }
    let mut lsfg_wrapper = false;
    let mut vela_wrapper = false;
    let mut i = 0;
    while i < wrapper.len() {
        let word = &wrapper[i];
        if is_env_wrapper(word) {
            i += 1;
            while let Some(opt) = wrapper.get(i) {
                match opt.as_str() {
                    "--" => {
                        i += 1;
                        break;
                    }
                    "-" | "-i" | "--ignore-environment" => {
                        effective.clear();
                        i += 1;
                    }
                    "-u" | "--unset" => {
                        if let Some(name) = wrapper.get(i + 1) {
                            effective.remove(name.as_str());
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    "-C" | "--chdir" | "-S" | "--split-string" => {
                        i += if wrapper.get(i + 1).is_some() { 2 } else { 1 };
                    }
                    raw if raw.starts_with("--unset=") => {
                        effective.remove(&raw["--unset=".len()..]);
                        i += 1;
                    }
                    raw if raw.starts_with("-u") && raw.len() > 2 => {
                        effective.remove(&raw[2..]);
                        i += 1;
                    }
                    raw if raw.starts_with('-') => {
                        i += 1;
                    }
                    _ => break,
                }
            }
            while let Some((key, value)) = wrapper
                .get(i)
                .and_then(|w| w.split_once('='))
                .filter(|(k, _)| is_env_name(k))
            {
                effective.insert(key, value);
                i += 1;
            }
            continue;
        }
        if super::runtime_config::is_wrapper_command_word(word) {
            match wrapper_base_name(word).as_str() {
                "lsfg-vk" | "lsfg" => lsfg_wrapper = true,
                "vela" | "vela-run" | "vela-launch" => vela_wrapper = true,
                _ => {}
            }
        }
        i += 1;
    }
    let mut sig = signals_from_env(effective);
    sig.lsfg_on |= lsfg_wrapper;
    sig.vela_on |= vela_wrapper;
    sig
}

fn quote_word(word: &str) -> String {
    if word.is_empty() {
        return "\"\"".into();
    }
    // Quote literal shell-special characters as well as whitespace. A saved
    // argument must survive both the launcher's parser and a quoted round trip.
    if word.bytes().all(|c| c.is_ascii_alphanumeric() || b"_./-+:,@%=".contains(&c)) {
        return word.to_string();
    }
    if !word.contains('\'') {
        return format!("'{word}'");
    }
    let mut out = String::with_capacity(word.len() + 8);
    for (idx, part) in word.split('\'').enumerate() {
        if idx > 0 {
            out.push_str("\"'\"");
        }
        if !part.is_empty() {
            out.push('\'');
            out.push_str(part);
            out.push('\'');
        }
    }
    out
}

/// Format launch options back into a shell-quoted string compatible with
/// `UserOptions::parse`, preserving spaces and quotes in paths and arguments.
pub fn format_options(env: &[(String, String)], wrapper: &[String], args: &[String]) -> String {
    let mut parts = Vec::with_capacity(env.len() + wrapper.len() + args.len() + 1);
    for (key, value) in env {
        if value.is_empty() {
            parts.push(format!("{key}="));
        } else {
            parts.push(format!("{key}={}", quote_word(value)));
        }
    }
    for word in wrapper {
        if let Some((key, value)) = word.split_once('=').filter(|(k, _)| is_env_name(k)) {
            if value.is_empty() {
                parts.push(format!("{key}="));
            } else {
                parts.push(format!("{key}={}", quote_word(value)));
            }
        } else {
            parts.push(quote_word(word));
        }
    }
    if !env.is_empty() || !wrapper.is_empty() {
        parts.push("%command%".into());
    }
    for arg in args {
        parts.push(quote_word(arg));
    }
    parts.join(" ")
}

/// Combine cross-plugin wrappers (Armada Control, GameMode, LSFG-VK/SGSR,
/// Vela, MangoHud) with a Steam game's saved Launch Options.
pub fn compose_steam_launch(
    user_options: &str,
    plugins: &PluginLaunchSpec,
    dedicated_wayland: bool,
) -> Result<ComposedLaunch, WrapperComposeError> {
    compose_launch_inner(user_options, plugins, dedicated_wayland, true)
}

/// Combine cross-plugin wrappers with a non-Steam shortcut's Launch Options,
/// preserving custom wrapper paths and arguments containing spaces or quotes.
pub fn compose_shortcut_launch(
    user_options: &str,
    plugins: &PluginLaunchSpec,
    dedicated_wayland: bool,
) -> Result<ComposedLaunch, WrapperComposeError> {
    compose_launch_inner(user_options, plugins, dedicated_wayland, false)
}

// Validate the same quote grammar that UserOptions::parse uses. Do not reinterpret
// backslashes or an option without %command% as an environment assignment.
fn validated_user_options(raw: &str) -> Result<UserOptions, &'static str> {
    scan_option_text(raw)?;
    let options = UserOptions::parse(raw);
    let n = known_prefix(&options.wrapper);
    // Only a recognized MangoHud prefix can own this flag. The game and an
    // opaque shortcut wrapper are both entitled to use their own --dlsym.
    if n > 0 && options.wrapper[n - 1] == "--dlsym"
        && options.wrapper.get(n).is_some_and(|next| next == "--dlsym") {
        return Err(DUPLICATE_HUD_FLAG);
    }
    Ok(options)
}

fn scan_option_text(raw: &str) -> Result<(), &'static str> {
    let mut quote = None;
    for ch in raw.chars() {
        if ch == '\0' { return Err(INVALID_TEXT); }
        if ch.is_control() && ch != '\t' { return Err(BAD_EDIT); }
        if quote == Some(ch) { quote = None; }
        else if quote.is_none() && matches!(ch, '\'' | '"') { quote = Some(ch); }
    }
    if quote.is_some() { return Err(BAD_EDIT); }
    Ok(())
}

/// Default-mode parser: same quote/control grammar, but no legacy allowlist or
/// duplicate-HUD rejection. Only the three hard guards apply later.
fn permissive_options(raw: &str) -> Result<UserOptions, &'static str> {
    scan_option_text(raw)?;
    Ok(UserOptions::parse(raw))
}

fn wrapper_base_name(word: &str) -> String {
    word.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn scrub_session_env_in_options(options: &mut UserOptions, dedicated_wayland: bool) {
    options.env.retain(|(key, value)| {
        key != "AURORA_ODIN_SESSION"
            && !(dedicated_wayland && key == GAMESCOPE_WSI && value == "1")
    });
    super::runtime_config::scrub_session_env_in_wrapper(&mut options.wrapper, dedicated_wayland);
}

fn compose_launch_inner(
    user_options: &str,
    plugins: &PluginLaunchSpec,
    dedicated_wayland: bool,
    strict_steam: bool,
) -> Result<ComposedLaunch, WrapperComposeError> {
    let parsed = validated_user_options(user_options).map_err(WrapperComposeError::Policy)?;
    if plugins.env.iter().any(|(key, value)| key.contains('\0') || value.contains('\0'))
    {
        return Err(WrapperComposeError::Policy(INVALID_TEXT));
    }
    if plugins.env.iter().any(|(key, value)| {
        key.chars().any(|c| c.is_control() && c != '\t')
            || value.chars().any(|c| c.is_control() && c != '\t')
    }) {
        return Err(WrapperComposeError::Policy(BAD_EDIT));
    }
    for (key, value) in &plugins.env {
        if !is_env_name(key) {
            return Err(WrapperComposeError::Policy(UNKNOWN));
        }
        if strict_steam {
            variable(key, value).map_err(WrapperComposeError::Policy)?;
        }
    }
    if strict_steam {
        for (key, value) in &parsed.env {
            variable(key, value).map_err(WrapperComposeError::Policy)?;
        }
    }

    let mut env_segments: Vec<Vec<String>> = Vec::new();
    let mut inline_env_pairs: Vec<(String, String)> = Vec::new();
    let mut armada_path: Option<&'static str> = None;
    let mut has_gamemode = false;
    let mut npu_path: Option<&'static str> = None;
    let mut has_lsfg = false;
    let mut vela_path: Option<&'static str> = None;
    let mut has_mangohud = false;
    let mut has_mangohud_dlsym = false;
    let mut custom_tail: Vec<String> = Vec::new();

    let mut i = 0;
    while i < parsed.wrapper.len() {
        let word = &parsed.wrapper[i];
        if is_env_wrapper(word) {
            // In non-strict/shortcut composition, an `env` invocation carrying
            // flags such as `-u`, `--unset=...`, `-i`, `-C`, or `-S` cannot be
            // rewritten into a bare assignment segment without dropping `env`
            // and stranding its flags as an executable name. Keep it intact in
            // the custom tail instead.
            if !strict_steam
                && parsed
                    .wrapper
                    .get(i + 1)
                    .is_some_and(|next| next.starts_with('-') && next != "--")
            {
                custom_tail.extend_from_slice(&parsed.wrapper[i..]);
                break;
            }
            i += 1;
            let mut seg = vec!["/usr/bin/env".to_string()];
            let has_dash = parsed.wrapper.get(i).is_some_and(|s| s == "--");
            if has_dash {
                seg.push("--".into());
                i += 1;
            }
            let mut kept_assignments = 0usize;
            while let Some((key, value)) = parsed.wrapper.get(i).and_then(|s| s.split_once('=')) {
                if !is_env_name(key) {
                    if strict_steam {
                        return Err(WrapperComposeError::Policy(UNKNOWN));
                    }
                    break;
                }
                if strict_steam {
                    variable(key, value).map_err(WrapperComposeError::Policy)?;
                }
                let strip = key == "AURORA_ODIN_SESSION" || (dedicated_wayland && key == GAMESCOPE_WSI && value == "1");
                if !strip {
                    seg.push(parsed.wrapper[i].clone());
                    inline_env_pairs.push((key.to_string(), value.to_string()));
                    kept_assignments += 1;
                }
                i += 1;
            }
            if kept_assignments > 0 {
                keep_last_env_assignments(&mut seg);
                env_segments.push(seg);
            }
            continue;
        }
        if let Some((kind, path)) = known_wrapper(word) {
            i += 1;
            match kind {
                WrapperKind::Armada => {
                    armada_path.get_or_insert(path);
                }
                WrapperKind::GameMode => has_gamemode = true,
                WrapperKind::Npu => {
                    npu_path.get_or_insert(path);
                }
                WrapperKind::LsfgVk => has_lsfg = true,
                WrapperKind::Vela => {
                    vela_path.get_or_insert(path);
                }
                WrapperKind::MangoHud => {
                    has_mangohud = true;
                    if parsed.wrapper.get(i).is_some_and(|s| s == "--dlsym") {
                        has_mangohud_dlsym = true;
                        i += 1;
                    }
                }
            }
            continue;
        }
        if strict_steam {
            let name = word
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            return Err(WrapperComposeError::Policy(match name.as_str() {
                "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost" => STEAM,
                _ => UNKNOWN,
            }));
        }
        custom_tail.extend_from_slice(&parsed.wrapper[i..]);
        break;
    }

    let user_env_pairs = parsed
        .env
        .iter()
        .chain(inline_env_pairs.iter())
        .map(|(k, v)| (k.as_str(), v.as_str()));
    let mut user_sig = signals_from_env(user_env_pairs);
    if armada_path.is_some() {
        user_sig.armada_on = true;
    }
    if npu_path.is_some() {
        user_sig.npu_on = true;
    }
    if has_lsfg {
        user_sig.lsfg_on = true;
    }
    if vela_path.is_some() {
        user_sig.vela_on = true;
    }
    if has_mangohud {
        user_sig.mangohud_on = true;
    }
    check_internal_signals(user_sig).map_err(WrapperComposeError::Conflict)?;

    let user_keys: BTreeSet<&str> = parsed
        .env
        .iter()
        .chain(inline_env_pairs.iter())
        .map(|(k, _)| k.as_str())
        .collect();

    // Include plugin-supplied environment selections as well as typed wrapper
    // choices; the same union is checked before availability probes below.
    let plugin_sig = FrameGenSignals::from_plugins(plugins, &user_keys);
    check_internal_signals(plugin_sig).map_err(WrapperComposeError::Conflict)?;
    check_internal_signals(user_sig.combined(plugin_sig)).map_err(WrapperComposeError::Conflict)?;

    // Keep the final value for each plugin-supplied default variable while preserving
    // declaration order and never overwriting explicit user per-game settings.
    // For TU_DEBUG specifically, when a user provides only non-selector flags
    // (e.g. `TU_DEBUG=perf`) and a plugin supplies a render-path selector
    // (`sysmem`/`gmem`), merge without losing or duplicating tokens.
    let plugin_tu_debug = plugins
        .env
        .iter()
        .rev()
        .find(|(k, _)| k == super::armada_session::ENV_TU_DEBUG)
        .map(|(_, v)| v.as_str());
    let inline_sets_tu_debug = inline_env_pairs
        .iter()
        .any(|(k, _)| k == super::armada_session::ENV_TU_DEBUG);

    let mut merged_env: Vec<(String, String)> = Vec::new();
    for (idx, (key, value)) in plugins.env.iter().enumerate() {
        if plugins.env[idx + 1..].iter().any(|(later, _)| later == key) {
            continue;
        }
        if key == "AURORA_ODIN_SESSION"
            || user_keys.contains(key.as_str())
            || (dedicated_wayland && key == GAMESCOPE_WSI && value == "1")
        {
            continue;
        }
        merged_env.push((key.clone(), value.clone()));
    }
    for (idx, (key, value)) in parsed.env.iter().enumerate() {
        if parsed.env[idx + 1..].iter().any(|(later, _)| later == key) {
            continue;
        }
        if key == "AURORA_ODIN_SESSION" || (dedicated_wayland && key == GAMESCOPE_WSI && value == "1") {
            continue;
        }
        if key == super::armada_session::ENV_TU_DEBUG
            && !inline_sets_tu_debug
            && !value.trim().is_empty()
            && !super::armada_session::tu_debug_has_render_selector(value)
            && let Some(plug_val) = plugin_tu_debug
            && !plug_val.trim().is_empty()
        {
            let combined = super::armada_session::merge_tu_debug_values(
                Some(value),
                plug_val,
                true,
                false,
            );
            merged_env.push((key.clone(), combined));
            continue;
        }
        merged_env.push((key.clone(), value.clone()));
    }

    let mut wrapper = Vec::new();
    for seg in env_segments {
        wrapper.extend(seg);
    }
    if plugins.armada_control || armada_path.is_some() {
        wrapper.push(armada_path.unwrap_or("/usr/bin/armada-run").into());
    }
    if plugins.gamemode || has_gamemode {
        wrapper.push("/usr/bin/gamemoderun".into());
    }
    if plugins.npu_wrapper || npu_path.is_some() {
        wrapper.push(npu_path.unwrap_or("/usr/bin/odin3-npu-run").into());
    }
    if plugins.framegen == FrameGenPlugin::LsfgVk || has_lsfg {
        wrapper.push("/usr/bin/lsfg-vk".into());
    } else if plugins.framegen == FrameGenPlugin::Vela || vela_path.is_some() {
        wrapper.push(vela_path.unwrap_or("/usr/bin/vela").into());
    }
    if plugins.mangohud || has_mangohud {
        wrapper.push("/usr/bin/mangohud".into());
        if plugins.mangohud_dlsym || has_mangohud_dlsym {
            wrapper.push("--dlsym".into());
        }
    }
    if !custom_tail.is_empty() {
        super::runtime_config::scrub_session_env_in_wrapper(&mut custom_tail, dedicated_wayland);
    }
    wrapper.extend(custom_tail);

    Ok(ComposedLaunch {
        env: merged_env,
        wrapper,
        args: parsed.args,
    })
}

/// Count only the leading, recognized wrapper grammar. An operand belonging
/// to an opaque, player-saved shortcut wrapper is not a plugin setting.
fn known_prefix(words: &[String]) -> usize {
    let mut i = 0;
    while let Some(word) = words.get(i) {
        if is_env_wrapper(word) {
            i += 1;
            if words.get(i).is_some_and(|s| s == "--") { i += 1; }
            while let Some((k, _)) = words.get(i).and_then(|s| s.split_once('=')) {
                if !is_env_name(k) { break; }
                i += 1;
            }
        } else if let Some((kind, _)) = known_wrapper(word) {
            i += 1;
            if kind == WrapperKind::MangoHud && words.get(i).is_some_and(|s| s == "--dlsym") {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

/// Production preflight and mock-backed regression tests share this path.
/// The existing UI persists its approved plugin choices in per-game Launch
/// Options. No installed plugin is enabled just because it is present.
pub(super) fn checked_composition(
    user: &str, plugins: &PluginLaunchSpec, player_shortcut: bool, dedicated: bool,
    trusted: impl Fn(&str) -> bool, gamemode_delegates: impl Fn() -> bool,
) -> Result<UserOptions, String> {
    let parsed = validated_user_options(user)?;
    let n = known_prefix(&parsed.wrapper);
    // Report a concrete conflict before checking local wrapper availability.
    // Never consider game argv or an opaque player's program as plugin policy.
    let user_signals = user_prefix_signals(&parsed.env, &parsed.wrapper[..n]);
    let explicit = parsed.env.iter().map(|(key, _)| key.as_str()).chain(
        parsed.wrapper[..n].iter().filter_map(|word| word.split_once('='))
            .filter(|(key, _)| is_env_name(key)).map(|(key, _)| key)
    ).collect();
    let plugin_signals = FrameGenSignals::from_plugins(plugins, &explicit);
    check_internal_signals(user_signals.combined(plugin_signals))
        .map_err(|c| WrapperComposeError::Conflict(c).to_string())?;
    if player_shortcut && n < parsed.wrapper.len() {
        // Player-saved opaque targets are not plugin requests. Never append
        // new requests to them, and never treat their arguments as wrappers.
        if plugins != &PluginLaunchSpec::default() { return Err(UNKNOWN.into()); }
        if n == 0 { return Ok(parsed); }
        let mut prefix = check_for_session(UserOptions {
            env: parsed.env, wrapper: parsed.wrapper[..n].to_vec(), args: parsed.args,
        }, trusted, gamemode_delegates, dedicated)?;
        check_target(&prefix, std::ffi::OsStr::new(&parsed.wrapper[n]))?;
        prefix.wrapper.extend_from_slice(&parsed.wrapper[n..]);
        return Ok(prefix);
    }

    // Do not hoist an explicit nested env across an earlier program: that
    // program could read a different value. Existing wrappers keep their order;
    // composing an additional selection across this boundary needs user input.
    let mut seen_program = false;
    for word in &parsed.wrapper {
        if known_wrapper(word).is_some() { seen_program = true; }
        if seen_program && is_env_wrapper(word) {
            if plugins != &PluginLaunchSpec::default() {
                return Err("Review the nested env wrapper before combining plugin choices. Your settings were kept.".into());
            }
            return check_for_session(parsed, trusted, gamemode_delegates, dedicated).map_err(String::from);
        }
    }

    // Check the ORIGINAL prefix as well: canonical composition can discard
    // a redundant env command. It must not mask a failed trust check.
    check_for_session(parsed, &trusted, &gamemode_delegates, dedicated)?;
    let composed = if player_shortcut {
        compose_shortcut_launch(user, plugins, dedicated)
    } else {
        compose_steam_launch(user, plugins, dedicated)
    }.map_err(|e| e.to_string())?;
    check_for_session(composed.into(), trusted, gamemode_delegates, dedicated).map_err(String::from)
}

/// Only collapse repeated, identical canonical P10 launch programs when the
/// entire chain is understood. Preserve ordering and spelling, and leave mixed
/// implementations, aliases, nested env, flags and opaque user wrappers alone:
/// their execution semantics cannot be inferred from a flat argument vector.
fn dedup_plain_p10_wrappers(words: &mut Vec<String>) {
    let mut implementations = Vec::new();
    for word in words.iter() {
        let Some((kind, path)) = known_wrapper(word) else { return };
        if word != path || !matches!(kind, WrapperKind::Armada | WrapperKind::Npu
            | WrapperKind::LsfgVk | WrapperKind::Vela) {
            return;
        }
        if implementations.iter().any(|&(k, p)| k == kind && p != path) {
            return;
        }
        implementations.push((kind, path));
    }
    let mut kept = BTreeSet::new();
    words.retain(|word| kept.insert(known_wrapper(word).expect("validated canonical chain").1));
}

/// Return only explicit assignments that the default composer can safely
/// recognize as preceding every executable. Nested env or an opaque tail is
/// not a basis for shadowing a conflicting plugin default at preflight.
fn leading_composed_env_keys(words: &[String]) -> BTreeSet<&str> {
    let mut keys = BTreeSet::new();
    let mut tail = words;
    while tail.first().is_some_and(|word| is_env_wrapper(word)) {
        tail = &tail[1..];
        if tail.first().is_some_and(|word| word == "--") {
            tail = &tail[1..];
        }
        while let Some((word, rest)) = tail.split_first() {
            let Some((key, _)) = word.split_once('=').filter(|(key, _)| is_env_name(key)) else {
                break;
            };
            keys.insert(key);
            tail = rest;
        }
    }
    if known_prefix(tail) != tail.len() || tail.iter().any(|word| is_env_wrapper(word)) {
        keys.clear();
    }
    keys
}

/// Product-default (`AURORA_DECKY_STRICT_CONSENT` unset/`0`/`false`) launch
/// wrapper policy, matching official Steam: accept arbitrary user and plugin
/// `%command%` wrappers and arguments. Keep only three hard guards: NUL/control
/// characters, Steam recursion, and the LSFG + Vela conflict.
fn permissive_prepare_with_home(
    user: &str,
    plugins: &PluginLaunchSpec,
    dedicated: bool,
    home: Option<&str>,
) -> Result<UserOptions, String> {
    let mut parsed = permissive_options(user).map_err(String::from)?;
    if super::runtime_config::wrapper_invokes_steam(&parsed.wrapper) {
        return Err(STEAM.into());
    }
    let user_sig = permissive_user_signals(&parsed.env, &parsed.wrapper);
    let explicit: BTreeSet<&str> = parsed.env.iter().map(|(key, _)| key.as_str())
        .chain(leading_composed_env_keys(&parsed.wrapper)).collect();
    let plugin_sig = FrameGenSignals::from_plugins(plugins, &explicit);
    let combined = user_sig.combined(plugin_sig);
    if combined.lsfg_on && combined.vela_on {
        return Err(CONFLICT.into());
    }

    for word in &mut parsed.wrapper {
        *word = super::runtime_config::expand_default_wrapper_home(word, home);
    }

    // An existing engine wrapper (including a third-party vela-launch path)
    // satisfies the same typed request. An env setting alone, however, is not
    // a program: a typed selection must still add its requested wrapper.
    // Check only command words (not KEY=VALUE or CLI flags).
    let mut effective_plugins = plugins.clone();
    let has_requested_wrapper = parsed.wrapper.iter().any(|word| {
        if !super::runtime_config::is_wrapper_command_word(word) {
            return false;
        }
        let base = wrapper_base_name(word);
        match effective_plugins.framegen {
            FrameGenPlugin::Vela => matches!(base.as_str(), "vela" | "vela-run" | "vela-launch"),
            FrameGenPlugin::LsfgVk => matches!(base.as_str(), "lsfg-vk" | "lsfg"),
            FrameGenPlugin::None => false,
        }
    });
    if has_requested_wrapper {
        effective_plugins.framegen = FrameGenPlugin::None;
    }
    // When a custom prefix (e.g. `~/.local/share/vela/bin/vela-launch`) precedes
    // a known P10 wrapper (e.g. `/usr/libexec/armada/armada-game-launch`),
    // `compose_launch_inner` preserves the tail verbatim; suppress already-present
    // typed requests in that custom tail so wrappers are never injected twice.
    let prefix_len = known_prefix(&parsed.wrapper);
    if prefix_len < parsed.wrapper.len() {
        let tail = &parsed.wrapper[prefix_len..];
        for (idx, word) in tail.iter().enumerate() {
            if !super::runtime_config::is_wrapper_command_word(word) {
                continue;
            }
            match wrapper_base_name(word).as_str() {
                "armada-run" | "armada-game-launch" => effective_plugins.armada_control = false,
                "gamemoderun" => effective_plugins.gamemode = false,
                "odin3-npu-run" | "npu-run" => effective_plugins.npu_wrapper = false,
                "mangohud" => {
                    if tail.get(idx + 1).is_some_and(|next| next == "--dlsym") {
                        effective_plugins.mangohud = false;
                        effective_plugins.mangohud_dlsym = false;
                    } else if !effective_plugins.mangohud_dlsym {
                        effective_plugins.mangohud = false;
                    }
                }
                _ => {}
            }
        }
    }
    if effective_plugins == PluginLaunchSpec::default() {
        // Stored plugin Launch Options may already contain the complete chain.
        // A same-engine request is also satisfied above; neither case should
        // silently retain a second copy of an identical canonical P10 program.
        scrub_session_env_in_options(&mut parsed, dedicated);
        dedup_plain_p10_wrappers(&mut parsed.wrapper);
        return Ok(parsed);
    }

    // Compose plugin choices with the saved options in the existing permissive
    // (non-Steam-strict) form: unknown wrapper commands become a custom tail
    // that is preserved verbatim instead of being rejected by the allowlist.
    let composed = compose_launch_inner(user, &effective_plugins, dedicated, false)
        .map_err(|error| error.to_string())?;
    let mut out: UserOptions = composed.into();
    for word in &mut out.wrapper {
        *word = super::runtime_config::expand_default_wrapper_home(word, home);
    }
    Ok(out)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn permissive_prepare(
    user: &str,
    plugins: &PluginLaunchSpec,
    dedicated: bool,
) -> Result<UserOptions, String> {
    let home = std::env::var("HOME").ok();
    permissive_prepare_with_home(user, plugins, dedicated, home.as_deref())
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn prepare(user: &str, plugins: &PluginLaunchSpec, player_shortcut: bool) -> Result<UserOptions, String> {
    use std::{os::unix::fs::MetadataExt, path::Path};
    let dedicated = super::odin_display::is_dedicated_wayland_session();
    if !super::runtime_config::strict_consent() {
        return permissive_prepare(user, plugins, dedicated);
    }
    checked_composition(
        user, plugins, player_shortcut, dedicated,
        |program| {
            let path = Path::new(program);
            path.canonicalize().is_ok_and(|p| p == path)
                && path.metadata().is_ok_and(|m| {
                    m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0 && m.mode() & 0o001 != 0
                })
        },
        || std::env::var_os("GAMEMODERUNEXEC").is_some_and(|v| !v.is_empty()),
    )
}

#[cfg(test)]
pub(super) fn check(
    options: UserOptions,
    trusted: impl Fn(&str) -> bool,
    gamemode_delegates: impl Fn() -> bool,
) -> Result<UserOptions, &'static str> {
    check_for_session(options, trusted, gamemode_delegates, false)
}

// Keep arguments after %command% opaque. Only pre-command tokens are
// executable wrappers. Neither shell quoting nor a leading env makes an
// unchecked second command safe.
fn check_for_session(
    mut options: UserOptions,
    trusted: impl Fn(&str) -> bool,
    gamemode_delegates: impl Fn() -> bool,
    dedicated_wayland: bool,
) -> Result<UserOptions, &'static str> {
    // Reject an unrepresentable argv or environment before preparing
    // the prefix. Never include the player's option values in the error.
    if options.args.iter().chain(&options.wrapper).any(|word| word.contains('\0'))
        || options.env.iter().any(|(_, value)| value.contains('\0'))
    {
        return Err(INVALID_TEXT);
    }
    for (key, value) in &options.env {
        variable(key, value)?;
    }
    let words = &options.wrapper;
    let mut out = Vec::with_capacity(words.len());
    let mut seen_armada = false;
    let mut seen_gamemode = false;
    let mut seen_npu = false;
    let mut seen_lsfg = false;
    let mut seen_vela = false;
    let mut mangohud_idx: Option<usize> = None;
    let mut i = 0;
    while i < words.len() {
        if is_env_wrapper(&words[i]) {
            let path = "/usr/bin/env";
            i += 1;
            let mut seg = vec![path.to_string()];
            if words.get(i).is_some_and(|s| s == "--") {
                seg.push("--".into());
                i += 1;
            }
            while let Some((key, value)) = words.get(i).and_then(|s| s.split_once('=')) {
                if !is_env_name(key) {
                    return Err(UNKNOWN);
                }
                variable(key, value)?;
                seg.push(words[i].clone());
                i += 1;
            }
            if !trusted(path) {
                return Err(UNAVAILABLE);
            }
            keep_last_env_assignments(&mut seg);
            out.extend(seg);
            continue;
        }
        let Some((kind, path)) = known_wrapper(&words[i]) else {
            let name = words[i]
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            return Err(match name.as_str() {
                "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost" => STEAM,
                _ => UNKNOWN,
            });
        };
        i += 1;
        let mut has_dlsym = false;
        match kind {
            WrapperKind::MangoHud => {
                if words.get(i).is_some_and(|s| s == "--dlsym") {
                    has_dlsym = true;
                    i += 1;
                }
            }
            // GameMode can prepend an arbitrary executable via this variable.
            WrapperKind::GameMode if gamemode_delegates() => return Err(VARIABLE),
            _ => {}
        }
        if !trusted(path) {
            return Err(UNAVAILABLE);
        }
        match kind {
            WrapperKind::Armada => {
                if !seen_armada {
                    seen_armada = true;
                    out.push(path.into());
                }
            }
            WrapperKind::GameMode => {
                if !seen_gamemode {
                    seen_gamemode = true;
                    out.push(path.into());
                }
            }
            WrapperKind::Npu => {
                if !seen_npu {
                    seen_npu = true;
                    out.push(path.into());
                }
            }
            WrapperKind::LsfgVk => {
                if !seen_lsfg {
                    seen_lsfg = true;
                    out.push(path.into());
                }
            }
            WrapperKind::Vela => {
                if !seen_vela {
                    seen_vela = true;
                    out.push(path.into());
                }
            }
            WrapperKind::MangoHud => {
                if let Some(idx) = mangohud_idx {
                    if has_dlsym && out.get(idx + 1).map(String::as_str) != Some("--dlsym") {
                        out.insert(idx + 1, "--dlsym".into());
                    }
                } else {
                    let idx = out.len();
                    out.push(path.into());
                    if has_dlsym {
                        out.push("--dlsym".into());
                    }
                    mangohud_idx = Some(idx);
                }
            }
        }
    }
    // odin_scope removes the login marker from Command after wrapping.
    // A nested env would otherwise put it back in the game. At this point
    // only validated env operands can be assignments. Keep game args intact.
    options.env.retain(|(key, _)| key != "AURORA_ODIN_SESSION");
    out.retain(|arg| !arg.starts_with("AURORA_ODIN_SESSION="));
    if dedicated_wayland {
        options.env.retain(|(key, value)| !(key == GAMESCOPE_WSI && value == "1"));
        out.retain(|arg| arg != "ENABLE_GAMESCOPE_WSI=1");
    }
    options.wrapper = out;
    detect_user_conflict(&options.env, &options.wrapper).map_err(|_| CONFLICT)?;
    Ok(options)
}

fn variable(key: &str, value: &str) -> Result<(), &'static str> {
    // Check both leading assignments and env's own operands. Keep graphics,
    // display, locale and ordinary game variables in their original order.
    let redirects = match key {
        "GAMEMODERUNEXEC" | "BASH_ENV" | "ENV" | "LD_PRELOAD" | "LD_AUDIT" => !value.is_empty(),
        // A saved option or env wrapper cannot attest an Aurora guest library.
        "STEAMINRUST_STEAMCLIENT32" | "STEAMINRUST_STEAMCLIENT64" | "AURORA_ARM_GUEST_STEAMCLIENT" => !value.is_empty(),
        "PATH" | "STEAM_COMPAT_DATA_PATH" | "STEAM_COMPAT_CLIENT_INSTALL_PATH" | "STEAM_COMPAT_INSTALL_PATH" => true,
        "MANGOHUD_CONFIG" => value.split([',', ';', ':', '\n']).any(|item| {
            item.split_once('=')
                .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("exec"))
        }),
        _ => false,
    };
    if redirects { Err(VARIABLE) } else { Ok(()) }
}

/// An env invocation keeps interpreting NAME=VALUE operands even after --.
/// If the program itself were consumed, a game argument could become the
/// executable. Only the innermost wrapper sees the actual program path.
pub(super) fn check_target(options: &UserOptions, target: &std::ffi::OsStr) -> Result<(), &'static str> {
    let last = options.wrapper.iter().rev().find(|word| word.starts_with('/'));
    let path = target.as_encoded_bytes();
    if last.is_some_and(|word| word == "/usr/bin/env") && (path.contains(&b'=') || !path.starts_with(b"/")) {
        return Err(TARGET);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::{LaunchArgs, LaunchMode, STANDALONE_ARM};

    fn checked(text: &str) -> Result<UserOptions, &'static str> {
        check(UserOptions::parse(text), |_| true, || false)
    }

    #[test]
    fn duplicate_framegen_and_hud_requests_are_idempotent_without_leaking_to_next_child() {
        for (engine, command) in [(FrameGenPlugin::LsfgVk, "lsfg-vk"), (FrameGenPlugin::Vela, "vela")] {
            let p = PluginLaunchSpec { framegen: engine, mangohud: true, ..Default::default() };
            let raw = format!("AURORA_ODIN_SESSION=1 env MANGOHUD=0 MANGOHUD=1 {command} {command} mangohud mangohud --dlsym %command% --keep");
            for shortcut in [false, true] {
                let compose = |s: &str| if shortcut { compose_shortcut_launch(s, &p, false) }
                    else { compose_steam_launch(s, &p, false) };
                let plan = compose(&raw).unwrap();
                assert_eq!(compose(&plan.to_launch_options()).unwrap(), plan);
                assert!(plan.env.iter().all(|(k, _)| k != "AURORA_ODIN_SESSION"));
                assert_eq!(plan.wrapper.iter().filter(|v| v.starts_with("MANGOHUD=")).count(), 1);
                assert_eq!(plan.wrapper.iter().filter(|v| v.ends_with(command)).count(), 1);
                assert_eq!(plan.wrapper.iter().filter(|v| *v == "/usr/bin/mangohud").count(), 1);
                assert_eq!(plan.args, ["--keep"]);
                let mut base = Command::new("synthetic-game");
                base.env("AURORA_ODIN_SESSION", "1");
                let child = plan.wrap_child(base, "one", false);
                assert!(child.get_envs().any(|(k, v)| k == "AURORA_ODIN_SESSION" && v.is_none()));
                let next = ComposedLaunch::default().wrap_child(Command::new("synthetic-game"), "two", false);
                assert!(!next.get_envs().any(|(k, _)| k == "MANGOHUD"));
                assert!(next.get_args().next().is_none());
            }
        }
    }

    #[test]
    fn env_cannot_restore_the_login_marker_after_scope_cleanup() {
        let text = "env -- AURORA_ODIN_SESSION=1 gamemoderun env AURORA_ODIN_SESSION= DISPLAY=:1 %command% AURORA_ODIN_SESSION=1";
        let original = UserOptions::parse(text);
        let prepared = checked(text).unwrap();
        assert_eq!(
            prepared.wrapper,
            ["/usr/bin/env", "--", "/usr/bin/gamemoderun", "/usr/bin/env", "DISPLAY=:1"]
        );
        assert_eq!(prepared.args, ["AURORA_ODIN_SESSION=1"]);
        assert_eq!(original.wrapper[2], "AURORA_ODIN_SESSION=1");
    }

    #[test]
    fn launch_host_policy_wrappers_check_every_executable() {
        for text in [
            "steam %command%",
            r#""/a folder/steam.sh" -silent %COMMAND%"#,
            "env FLAG=one /usr/bin/steam -applaunch 42 %command%",
            "/usr/bin/gamemoderun mangohud --dlsym env -- A=1 steam %command%",
            "mangohud steamwebhelper %command%",
            r#"env "C:\Program Files\Steam\Steam.exe" %command%"#,
        ] {
            assert_eq!(checked(text), Err(STEAM), "{text}");
        }
        for text in [
            "/tmp/mangohud %command%",
            "/usr/bin/../local/bin/gamemoderun %command%",
            "env sh -c somewhere %command%",
            "env -S 'steam -silent' %command%",
            "env --split-string=steam %command%",
            "env -- --chdir=/tmp mangohud %command%",
            "xdg-open steam://open %command%",
            "mangohud --unknown %command%",
            r#"gamemoderun "custom launcher" %command%"#,
            "unverified --private-value %command%",
        ] {
            assert_eq!(checked(text), Err(UNKNOWN), "{text}");
        }
    }

    #[test]
    fn launch_host_policy_wrappers_pin_the_whole_graphics_chain() {
        let options = checked(
            r#"MANGOHUD=1 DISABLE_LSFG_SGSR=0 DXVK_HDR=1 /bin/env -- "LABEL=a b" gamemoderun /usr/bin/mangohud --dlsym %command% -novid "slot two""#,
        )
        .unwrap();
        let mut fixture = Command::new("/fixture/proton");
        fixture.args(["waitforexitandrun", "/fixture/game.exe"]).args(&options.args);
        fixture.env("SteamAppId", "42").current_dir("/fixture");
        let cmd = options.wrap(fixture);
        assert_eq!(cmd.get_program(), "/usr/bin/env");
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "--",
                "LABEL=a b",
                "/usr/bin/gamemoderun",
                "/usr/bin/mangohud",
                "--dlsym",
                "/fixture/proton",
                "waitforexitandrun",
                "/fixture/game.exe",
                "-novid",
                "slot two"
            ]
        );
        assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new("/fixture")));
        for (key, value) in [
            ("MANGOHUD", "1"),
            ("DISABLE_LSFG_SGSR", "0"),
            ("DXVK_HDR", "1"),
            ("SteamAppId", "42"),
        ] {
            assert!(cmd.get_envs().any(|(k, v)| k == key && v == Some(value.as_ref())));
        }
    }

    #[test]
    fn launch_host_policy_wrappers_reject_delegation_and_missing_inner_tools() {
        for text in [
            "GAMEMODERUNEXEC=steam gamemoderun %command%",
            "env GAMEMODERUNEXEC=steam gamemoderun %command%",
            "env PATH=/tmp mangohud %command%",
            "BASH_ENV=/tmp/script gamemoderun %command%",
            "env LD_PRELOAD=/tmp/lib.so %command%",
            "STEAM_COMPAT_CLIENT_INSTALL_PATH=/tmp %command%",
            "STEAMINRUST_STEAMCLIENT32=/fixture/steamclient.dll %command%",
            "env -- STEAMINRUST_STEAMCLIENT64=/fixture/steamclient64.dll %command%",
            "AURORA_ARM_GUEST_STEAMCLIENT=1 %command%",
            "env -- AURORA_ARM_GUEST_STEAMCLIENT=1 %command%",
            "MANGOHUD_CONFIG=fps,exec=steam mangohud %command%",
            r#"MANGOHUD_CONFIG="fps, exec = steam" mangohud %command%"#,
        ] {
            assert_eq!(checked(text), Err(VARIABLE), "{text}");
        }
        let options = UserOptions::parse("env gamemoderun mangohud %command%");
        assert_eq!(check(options, |_| true, || true), Err(VARIABLE));
        let options = UserOptions::parse("env gamemoderun mangohud %command%");
        assert_eq!(check(options, |path| path != "/usr/bin/mangohud", || false), Err(UNAVAILABLE));
    }

    #[test]
    fn launch_host_policy_wrappers_keep_env_from_consuming_the_executable() {
        let options = checked("gamemoderun env -- KEY=value %command% steam").unwrap();
        assert_eq!(check_target(&options, "/fixture/native".as_ref()), Ok(()));
        assert_eq!(check_target(&options, "/fixture/a=b/native".as_ref()), Err(TARGET));
        assert_eq!(check_target(&options, "-S".as_ref()), Err(TARGET));
        let options = checked("env KEY=value mangohud %command% steam").unwrap();
        assert_eq!(check_target(&options, "/fixture/a=b/native".as_ref()), Ok(()));
    }

    #[test]
    fn edits_validate_before_probing_and_preserve_opaque_values_on_round_trip() {
        let plugins = PluginLaunchSpec::default();
        for (raw, expected) in [
            ("LABEL='private %command%", BAD_EDIT),
            ("LABEL=private\nmangohud %command%", BAD_EDIT),
            ("env MODE=1 mangohud --dlsym --dlsym %command%", DUPLICATE_HUD_FLAG),
        ] {
            for shortcut in [true, false] {
                let err = checked_composition(raw, &plugins, shortcut, false, |_| panic!(), || panic!()).unwrap_err();
                assert_eq!(err, expected);
                assert!(!err.contains("private"));
            }
        }
        let raw = r#"EMPTY= TITLE='O'"'"'Brien 试' mangohud --dlsym %command% "" --dlsym --dlsym 'save slot'"#;
        let expected = validated_user_options(raw).unwrap();
        let edited = compose_steam_launch(raw, &plugins, false).unwrap();
        let roundtrip = compose_steam_launch(&edited.to_launch_options(), &plugins, false).unwrap();
        assert_eq!(roundtrip, edited);
        assert_eq!(roundtrip.env, expected.env);
        assert_eq!(roundtrip.args, ["", "--dlsym", "--dlsym", "save slot"]);
        let custom = validated_user_options("my-wrapper --dlsym --dlsym %command%").unwrap();
        assert_eq!(custom.wrapper, ["my-wrapper", "--dlsym", "--dlsym"]);
        assert_eq!(validated_user_options("MODE=1").unwrap().args, ["MODE=1"]);
    }

    #[test]
    fn invalid_text_stops_preparation_without_echoing_private_values() {
        for text in [
            "LABEL=private\0value %command%",
            "env LABEL=private\0value %command%",
            "%command% --slot private\0value",
            "private\0value",
        ] {
            let result = check(UserOptions::parse(text), |_| panic!(), || panic!());
            assert_eq!(result, Err(INVALID_TEXT));
            assert!(!result.unwrap_err().contains("private"));
        }
        assert!(checked(r#"env LABEL="测试 游戏" %command% "" --slot 0"#).is_ok());
    }

    #[test]
    fn launch_host_policy_wrappers_preserve_ordinary_options() {
        for text in [
            "",
            "-novid -fullscreen",
            "steam -silent",
            r#"%COMMAND% -label "env steam" --name=steam"#,
            r#"MANGOHUD=1 WINEDLLOVERRIDES="dinput8=n,b" PROTON_ENABLE_WAYLAND=1 %command% -dx11"#,
            "TU_DEBUG=sysmem FEX_APP_CONFIG=/fixture/profile.json %command%",
        ] {
            assert_eq!(checked(text), Ok(UserOptions::parse(text)), "{text}");
        }
    }

    #[test]
    fn launch_host_policy_wrappers_guard_both_installed_game_routes_only_on_arm() {
        let args = LaunchArgs::user("steam %command% -novid");
        let original = args.clone();
        let no_steam = LaunchMode::NoSteam {
            reason: "fixture".into(),
        };
        for mode in [no_steam, LaunchMode::Aurora] {
            assert_eq!(mode.validate_saved_options(&args).is_err(), STANDALONE_ARM);
        }
        let explicit = LaunchMode::OfficialSteam {
            anti_cheat: "fixture".into(),
        };
        assert_eq!(explicit.validate_saved_options(&args), Ok(()));
        assert_eq!(args, original);
        assert_eq!(UserOptions::for_game(&args.user).is_err(), STANDALONE_ARM);
        // The existing parser is still used unchanged for shortcuts.
        assert_eq!(UserOptions::parse(&args.user).wrapper, ["steam"]);
    }

    #[test]
    fn armada_libexec_is_checked_by_exact_path_and_round_trips_with_either_engine() {
        const SYSTEM: &str = "/usr/libexec/armada/armada-game-launch";
        let spec = PluginLaunchSpec { armada_control: true, ..Default::default() };
        for (name, canonical) in [("lsfg-vk", "/usr/bin/lsfg-vk"), ("vela", "/usr/bin/vela")] {
            let raw = format!(r#"MANGOHUD=1 {SYSTEM} armada-run {name} %command% -novid "slot two""#);
            let first = compose_steam_launch(&raw, &spec, true).unwrap();
            assert_eq!(first.wrapper, [SYSTEM, canonical]);
            assert!(first.env.contains(&("MANGOHUD".into(), "1".into())));
            assert_eq!(first.args, ["-novid", "slot two"]);
            let rendered = first.to_launch_options();
            assert_eq!(compose_steam_launch(&rendered, &spec, true).unwrap(), first);
            let prepared = checked_composition(&raw, &spec, false, true, |_| true, || false).unwrap();
            assert_eq!(prepared.wrapper, first.wrapper);
            assert_eq!(checked(&rendered).unwrap(), prepared);
            // A later duplicate must not hide failure of an original prefix trust check.
            assert_eq!(check(UserOptions::parse(&raw), |p| p != SYSTEM, || false), Err(UNAVAILABLE));
        }
        assert_eq!(checked(&format!("armada-run {SYSTEM} %command%")).unwrap().wrapper,
                   ["/usr/bin/armada-run"]);
        assert_eq!(compose_steam_launch("%command%", &spec, true).unwrap().wrapper,
                   ["/usr/bin/armada-run"]);
        for bad in ["armada-game-launch", "/tmp/armada-game-launch",
                    "/usr/libexec/armada/../armada/armada-game-launch"] {
            let raw = format!("{bad} %command%");
            assert_eq!(checked(&raw), Err(UNKNOWN));
            assert_eq!(compose_steam_launch(&raw, &spec, true), Err(WrapperComposeError::Policy(UNKNOWN)));
        }
    }

    #[test]
    fn cross_plugin_wrappers_are_canonically_ordered_and_idempotent() {
        let plugins = PluginLaunchSpec {
            armada_control: true,
            gamemode: true,
            npu_wrapper: false,
            framegen: FrameGenPlugin::LsfgVk,
            mangohud: true,
            mangohud_dlsym: true,
            env: vec![
                ("TU_DEBUG".into(), "sysmem".into()),
                ("DISABLE_LSFG_SGSR".into(), "0".into()),
                ("DXVK_HDR".into(), "1".into()),
            ],
        };
        let input = r#"TU_DEBUG=gmem mangohud armada-run gamemoderun lsfg-vk /bin/mangohud --dlsym /usr/bin/armada-run %command% -novid --profile "slot two""#;
        let first = compose_steam_launch(input, &plugins, true).unwrap();
        assert_eq!(
            first.wrapper,
            [
                "/usr/bin/armada-run",
                "/usr/bin/gamemoderun",
                "/usr/bin/lsfg-vk",
                "/usr/bin/mangohud",
                "--dlsym",
            ]
        );
        // Explicit user TU_DEBUG=gmem wins over Armada plugin default TU_DEBUG=sysmem.
        assert!(first.env.contains(&("TU_DEBUG".into(), "gmem".into())));
        assert!(!first.env.contains(&("TU_DEBUG".into(), "sysmem".into())));
        assert!(first.env.contains(&("DISABLE_LSFG_SGSR".into(), "0".into())));
        assert!(first.env.contains(&("DXVK_HDR".into(), "1".into())));
        assert_eq!(first.args, ["-novid", "--profile", "slot two"]);

        // Re-applying the same cross-plugin spec to the serialized options is strictly idempotent.
        let rendered = first.to_launch_options();
        let second = compose_steam_launch(&rendered, &plugins, true).unwrap();
        assert_eq!(second, first);
        assert_eq!(second.to_launch_options(), rendered);

        // Standalone check() also deduplicates repeated wrappers and preserves --dlsym.
        let deduped = checked("armada-run gamemoderun /usr/bin/gamemoderun mangohud /bin/mangohud --dlsym armada-run %command% -dx12").unwrap();
        assert_eq!(
            deduped.wrapper,
            ["/usr/bin/armada-run", "/usr/bin/gamemoderun", "/usr/bin/mangohud", "--dlsym"]
        );
        assert_eq!(deduped.args, ["-dx12"]);
    }

    #[test]
    fn non_steam_shortcuts_preserve_spaces_quotes_and_custom_wrappers() {
        let plugins = PluginLaunchSpec {
            armada_control: true,
            gamemode: false,
            npu_wrapper: false,
            framegen: FrameGenPlugin::Vela,
            mangohud: true,
            mangohud_dlsym: false,
            env: vec![
                ("ENABLE_VELA".into(), "1".into()),
                ("TU_DEBUG".into(), "sysmem".into()),
            ],
        };
        let user = concat!(
            r#"DXVK_HDR=1 TU_DEBUG=gmem "/mnt/SD Card/My Tools/custom wrap.sh" --label 'Hero'"'"'s "Quest"' "#,
            r#"%command% --save "/mnt/SD Card/My Games/Hero's Quest/save 1.dat" 'arg with "quotes"'"#,
        );
        let first = compose_shortcut_launch(user, &plugins, true).unwrap();
        assert_eq!(
            first.wrapper,
            [
                "/usr/bin/armada-run",
                "/usr/bin/vela",
                "/usr/bin/mangohud",
                "/mnt/SD Card/My Tools/custom wrap.sh",
                "--label",
                r#"Hero's "Quest""#,
            ]
        );
        assert_eq!(
            first.args,
            [
                "--save",
                "/mnt/SD Card/My Games/Hero's Quest/save 1.dat",
                r#"arg with "quotes""#,
            ]
        );

        // Lossless round-trip through launch-options quoting + idempotent re-composition.
        let rendered = first.to_launch_options();
        let second = compose_shortcut_launch(&rendered, &plugins, true).unwrap();
        assert_eq!(second, first);

        // Wrapping a shortcut executable path with spaces/quotes keeps exact argv boundaries.
        let mut base = Command::new(r#"/mnt/SD Card/My Games/Hero's Quest/Play "Game".exe"#);
        base.args(&first.args).current_dir("/mnt/SD Card/My Games/Hero's Quest");
        let wrapped = first.wrap(base);
        assert_eq!(wrapped.get_program(), "/usr/bin/armada-run");
        assert_eq!(
            wrapped.get_args().collect::<Vec<_>>(),
            [
                "/usr/bin/vela",
                "/usr/bin/mangohud",
                "/mnt/SD Card/My Tools/custom wrap.sh",
                "--label",
                r#"Hero's "Quest""#,
                r#"/mnt/SD Card/My Games/Hero's Quest/Play "Game".exe"#,
                "--save",
                "/mnt/SD Card/My Games/Hero's Quest/save 1.dat",
                r#"arg with "quotes""#,
            ]
        );
    }

    #[test]
    fn p10_checked_composition_isolates_steam_shortcut_and_plain_child_commands() {
        let trusted = |program: &str| {
            matches!(
                program,
                "/usr/bin/armada-run" | "/usr/bin/odin3-npu-run" | "/usr/bin/lsfg-vk" | "/usr/bin/vela"
            )
        };
        let prepare = |raw: &str, spec: &PluginLaunchSpec, shortcut: bool| {
            checked_composition(raw, spec, shortcut, true, trusted, || false).map(ComposedLaunch::from)
        };
        let child = |plan: &ComposedLaunch, game: &str, exe: &str, cwd: &str| {
            let mut cmd = Command::new(exe);
            cmd.current_dir(cwd)
                .env("AURORA_ODIN_SESSION", "fixture-host")
                .env("FIXTURE_BASE", "unchanged")
                .args(&plan.args);
            plan.wrap_child(cmd, game, true)
        };

        let steam_spec = PluginLaunchSpec {
            armada_control: true,
            npu_wrapper: true,
            framegen: FrameGenPlugin::LsfgVk,
            env: vec![("DXVK_HDR".into(), "0".into()), ("TU_DEBUG".into(), "sysmem".into())],
            ..Default::default()
        };
        let steam_raw = r#"DXVK_HDR=1 TU_DEBUG=gmem LSFG_MULTIPLIER=2 armada-run /bin/armada-run lsfg-vk %command% --save "Steam Slot 1" """#;
        let steam = prepare(steam_raw, &steam_spec, false).unwrap();
        assert_eq!(prepare(&steam.to_launch_options(), &steam_spec, false).unwrap(), steam);
        let steam_child = child(&steam, "steam:4242", "/fixture/Steam Game/run", "/fixture/Steam Game");

        let shortcut_spec = PluginLaunchSpec {
            framegen: FrameGenPlugin::Vela,
            env: vec![("ENABLE_VELA".into(), "1".into())],
            ..steam_spec.clone()
        };
        let blocked = checked_composition(
            "LSFG_MULTIPLIER=2 %command%",
            &shortcut_spec,
            true,
            true,
            |_| panic!("conflict must stop before looking up any executable"),
            || panic!("conflict must stop before checking GameMode"),
        );
        assert_eq!(
            blocked.unwrap_err(),
            WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen).to_string()
        );
        let shortcut_raw = r#"TU_DEBUG=sysmem PROTON_ENABLE_HDR=1 vela /bin/vela odin3-npu-run %command% --profile 'Shortcut "Slot 2"' LSFG_MULTIPLIER=2"#;
        let shortcut = prepare(shortcut_raw, &shortcut_spec, true).unwrap();
        assert_eq!(prepare(&shortcut.to_launch_options(), &shortcut_spec, true).unwrap(), shortcut);
        let shortcut_child =
            child(&shortcut, "shortcut:fixture", "/fixture/Shortcut Game/run", "/fixture/Shortcut Game");

        let plain = prepare("--safe", &PluginLaunchSpec::default(), false).unwrap();
        let plain_child = child(&plain, "steam:4243", "/fixture/Plain Game/run", "/fixture/Plain Game");

        // Inspect the original Steam child only after preparing both later
        // children. Nothing starts or modifies the process environment.
        for (cmd, cwd) in [
            (&steam_child, "/fixture/Steam Game"),
            (&shortcut_child, "/fixture/Shortcut Game"),
            (&plain_child, "/fixture/Plain Game"),
        ] {
            assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new(cwd)));
            assert!(cmd.get_envs().any(|(k, v)| k == "FIXTURE_BASE" && v == Some("unchanged".as_ref())));
            assert!(cmd.get_envs().any(|(k, v)| k == "AURORA_ODIN_SESSION" && v.is_none()));
        }
        assert_eq!(steam_child.get_program(), "/usr/bin/armada-run");
        assert_eq!(
            steam_child.get_args().collect::<Vec<_>>(),
            ["/usr/bin/odin3-npu-run", "/usr/bin/lsfg-vk", "/fixture/Steam Game/run", "--save", "Steam Slot 1", ""]
        );
        assert!(steam_child.get_envs().any(|(k, v)| k == "DXVK_HDR" && v == Some("1".as_ref())));
        assert!(steam_child.get_envs().any(|(k, v)| k == "TU_DEBUG" && v == Some("gmem".as_ref())));
        assert!(steam_child.get_envs().any(|(k, v)| k == "LSFG_MULTIPLIER" && v == Some("2".as_ref())));
        assert!(!steam_child.get_envs().any(|(k, _)| k == "ENABLE_VELA" || k == "PROTON_ENABLE_HDR"));

        assert_eq!(shortcut_child.get_program(), "/usr/bin/armada-run");
        assert_eq!(
            shortcut_child.get_args().collect::<Vec<_>>(),
            ["/usr/bin/odin3-npu-run", "/usr/bin/vela", "/fixture/Shortcut Game/run", "--profile", r#"Shortcut "Slot 2""#, "LSFG_MULTIPLIER=2"]
        );
        assert!(shortcut_child.get_envs().any(|(k, v)| k == "TU_DEBUG" && v == Some("sysmem".as_ref())));
        assert!(shortcut_child.get_envs().any(|(k, v)| k == "ENABLE_VELA" && v == Some("1".as_ref())));
        assert!(shortcut_child.get_envs().any(|(k, v)| k == "PROTON_ENABLE_HDR" && v == Some("1".as_ref())));
        assert!(!shortcut_child.get_envs().any(|(k, _)| k == "LSFG_MULTIPLIER"));

        assert_eq!(plain_child.get_program(), "/fixture/Plain Game/run");
        assert_eq!(plain_child.get_args().collect::<Vec<_>>(), ["--safe"]);
        assert_eq!(plain_child.get_envs().count(), 2);
    }

    #[test]
    fn steam_and_shortcut_matrix_is_lossless_and_conflicts_precede_any_program_probe() {
        let user = r#"DXVK_HDR=1 TU_DEBUG='noubwc,gmem' armada-run %command% '/data/Games/My Game' 'shader $cache' "player's save""#;
        for shortcut in [false, true] {
            let compose = |raw: &str, spec: &PluginLaunchSpec| if shortcut {
                compose_shortcut_launch(raw, spec, true)
            } else { compose_steam_launch(raw, spec, true) };
            for (plugin, name) in [(FrameGenPlugin::LsfgVk, "/usr/bin/lsfg-vk"),
                (FrameGenPlugin::Vela, "/usr/bin/vela")] {
                let spec = PluginLaunchSpec { armada_control: true, framegen: plugin,
                    env: vec![("DXVK_HDR".into(), "0".into()), ("TU_DEBUG".into(), "sysmem".into())],
                    ..Default::default() };
                let first = compose(user, &spec).unwrap();
                assert_eq!(first.wrapper, ["/usr/bin/armada-run", name]);
                assert_eq!(first.args, ["/data/Games/My Game", "shader $cache", "player's save"]);
                assert!(first.env.contains(&("DXVK_HDR".into(), "1".into())));
                assert!(first.env.contains(&("TU_DEBUG".into(), "noubwc,gmem".into())));
                assert_eq!(compose(&first.to_launch_options(), &spec).unwrap(), first);
            }
            for (word, key) in [("lsfg-vk", "ENABLE_VELA"), ("vela-run", "ENABLE_LSFG_VK")] {
                let spec = PluginLaunchSpec { env: vec![(key.into(), "1".into())], ..Default::default() };
                let user = format!("armada-run {word} %command%");
                let conflict = WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen);
                assert_eq!(compose(&user, &spec), Err(conflict));
                let result = checked_composition(&user, &spec, shortcut, true,
                    |_| panic!("conflict must precede validation probes"), || false);
                assert_eq!(result.err().unwrap(), conflict.to_string());
            }
        }
    }

    #[test]
    fn framegen_conflict_precedes_probe_and_never_rewrites_options() {
        for shortcut in [false, true] {
            for (text, framegen) in [
                ("ENABLE_LSFG_VK=1 %command% -x", FrameGenPlugin::Vela),
                ("/usr/bin/env ENABLE_VELA=1 %command%", FrameGenPlugin::LsfgVk),
                ("lsfg-vk %command%", FrameGenPlugin::Vela),
                ("vela-launch %command%", FrameGenPlugin::LsfgVk),
            ] {
                let saved = text.to_owned();
                let spec = PluginLaunchSpec { framegen, ..Default::default() };
                let err = checked_composition(&saved, &spec, shortcut, false,
                    |_| panic!("detect conflict before system probe"), || false).unwrap_err();
                assert_eq!(err, WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen).to_string());
                assert_eq!(saved, text);
            }
            let keep = checked_composition("%command% ENABLE_LSFG_VK=1", &PluginLaunchSpec {
                framegen: FrameGenPlugin::Vela, ..Default::default()
            }, shortcut, false, |_| true, || false).unwrap();
            assert_eq!(keep.args, ["ENABLE_LSFG_VK=1"]); // a game operand is not an environment variable
        }
    }

    #[test]
    fn framegen_child_scopes_clear_all_plugin_keys_and_restore_baseline() {
        let base = BTreeMap::from([("DXVK_HDR".to_owned(), "0".to_owned()), ("ARMADA_BASE".into(), "keep".into())]);
        let mut scope = LaunchEnvState::new(base.clone());
        let a = compose_steam_launch("LSFG_MULTIPLIER=2 ARMADA_PROFILE=A DXVK_HDR=1 %command%",
            &PluginLaunchSpec { framegen: FrameGenPlugin::LsfgVk, ..Default::default() }, false).unwrap();
        let b = compose_shortcut_launch("VELA_FRAMEGEN=1 ARMADA_PROFILE=B %command%",
            &PluginLaunchSpec { framegen: FrameGenPlugin::Vela, ..Default::default() }, false).unwrap();
        scope.enter_game("steam:A", &a, false);
        assert_eq!(scope.current_env()["LSFG_MULTIPLIER"], "2");
        assert_eq!(scope.current_env()["DXVK_HDR"], "1");
        scope.enter_game("shortcut:B", &b, false);
        assert!(!scope.current_env().contains_key("LSFG_MULTIPLIER"));
        assert_eq!(scope.current_env()["ARMADA_PROFILE"], "B");
        assert_eq!(scope.current_env()["DXVK_HDR"], "0");
        assert_eq!(scope.current_env()["VELA_FRAMEGEN"], "1");
        scope.exit_game();
        assert_eq!(scope.current_env(), &base);
        assert!(scope.active_wrappers().is_empty());
    }

    #[test]
    fn shadowed_plugin_defaults_preserve_one_engine_arguments_and_child_mode() {
        for shortcut in [false, true] {
            for mode in ["", "sysmem", "gmem"] {
                let p = PluginLaunchSpec {armada_control: true, framegen: FrameGenPlugin::LsfgVk,
                    env: vec![("ENABLE_VELA".into(), "1".into()), ("TU_DEBUG".into(), "sysmem".into())],
                    ..Default::default()};
                let raw = format!(r#"TU_DEBUG='{mode}' env ENABLE_VELA=0 armada-run %command% "a b" 'a"b'"#);
                let compose = |raw: &str| if shortcut { compose_shortcut_launch(raw, &p, true) }
                    else { compose_steam_launch(raw, &p, true) };
                let plan = compose(&raw).unwrap();
                assert_eq!(compose(&plan.to_launch_options()).unwrap(), plan);
                let prepared = checked_composition(&raw, &p, shortcut, true, |_| true, || false).unwrap();
                assert_eq!(prepared.args, ["a b", "a\"b"]);
                assert_eq!(prepared.wrapper.iter().filter(|x| *x == "/usr/bin/armada-run").count(), 1);
                let first = plan.wrap_child(Command::new("/synthetic/game"), "a", true);
                assert_eq!(first.get_envs().find(|(k, _)| *k == "TU_DEBUG").unwrap().1, Some(mode.as_ref()));
                let next = ComposedLaunch::default().wrap_child(Command::new("/synthetic/game2"), "b", true);
                assert!(!next.get_envs().any(|(k, _)| k == "TU_DEBUG"));
                assert!(checked_composition(&raw.replace("ENABLE_VELA=0", "ENABLE_VELA=1"), &p,
                    shortcut, true, |_| panic!("no program probes for conflicts"), || false)
                    .unwrap_err().contains("Choose one"));
            }
        }
    }

    #[test]
    fn conflicting_framegen_and_user_overrides_are_surfaced_cleanly() {
        let vela_spec = PluginLaunchSpec {
            armada_control: true,
            framegen: FrameGenPlugin::Vela,
            env: vec![("ENABLE_VELA".into(), "1".into())],
            ..Default::default()
        };
        let lsfg_spec = PluginLaunchSpec {
            armada_control: true,
            framegen: FrameGenPlugin::LsfgVk,
            env: vec![("DISABLE_LSFG_SGSR".into(), "0".into())],
            ..Default::default()
        };

        // LSFG-VK/SGSR + Vela conflict across wrapper and env combinations.
        assert_eq!(
            compose_steam_launch("DISABLE_LSFG_SGSR=0 %command%", &vela_spec, true),
            Err(WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen))
        );
        assert_eq!(
            compose_shortcut_launch("lsfg-vk %command%", &vela_spec, true),
            Err(WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen))
        );
        assert_eq!(
            compose_steam_launch("ENABLE_VELA=1 %command%", &lsfg_spec, true),
            Err(WrapperComposeError::Conflict(WrapperConflict::ConflictingFrameGen))
        );

        // Plugins never silently overwrite explicit user opt-outs.
        assert_eq!(
            compose_steam_launch("DISABLE_LSFG_SGSR=1 %command%", &lsfg_spec, true),
            Err(WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("DISABLE_LSFG_SGSR")))
        );
        assert_eq!(
            compose_steam_launch("ENABLE_VELA=0 %command%", &vela_spec, true),
            Err(WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("ENABLE_VELA")))
        );
        let mh_spec = PluginLaunchSpec {
            mangohud: true,
            ..Default::default()
        };
        let mh_err = compose_steam_launch("MANGOHUD=0 %command%", &mh_spec, true).unwrap_err();
        assert_eq!(mh_err, WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("MANGOHUD")));
        assert!(mh_err.to_string().contains("MANGOHUD"));

        // Explicitly disabling one framegen while enabling the other is valid.
        assert!(compose_steam_launch("DISABLE_LSFG_SGSR=1 %command%", &vela_spec, true).is_ok());
        assert!(compose_steam_launch("ENABLE_VELA=0 %command%", &lsfg_spec, true).is_ok());

        // Standalone check() also rejects contradictory wrapper/framegen combinations.
        assert_eq!(checked("lsfg-vk vela %command%"), Err(CONFLICT));
        assert_eq!(checked("DISABLE_LSFG_SGSR=1 lsfg-vk %command%"), Err(CONFLICT));
        assert_eq!(checked("DISABLE_LSFG_SGSR=0 ENABLE_VELA=1 %command%"), Err(CONFLICT));
    }

    #[test]
    fn dedicated_wayland_strips_gamescope_wsi_while_preserving_auto_hdr() {
        let plugins = PluginLaunchSpec {
            armada_control: true,
            env: vec![
                ("ENABLE_GAMESCOPE_WSI".into(), "1".into()),
                ("ENABLE_HDR_WSI".into(), "1".into()),
                ("MESA_VK_WSI_PRESENT_MODE".into(), "mailbox".into()),
            ],
            ..Default::default()
        };
        let input = "DXVK_HDR=1 PROTON_ENABLE_HDR=1 ENABLE_GAMESCOPE_WSI=1 WAYLANDDRV_PRIMARY_MONITOR=HDMI-A-1 env -- ENABLE_GAMESCOPE_WSI=1 DISPLAY=:0 %command% -fullscreen";

        // Dedicated Wayland strips ENABLE_GAMESCOPE_WSI=1 while preserving Auto HDR & docked vars.
        let wayland = compose_steam_launch(input, &plugins, true).unwrap();
        assert!(!wayland.env.iter().any(|(k, v)| k == GAMESCOPE_WSI && v == "1"));
        assert!(!wayland.wrapper.iter().any(|w| w == "ENABLE_GAMESCOPE_WSI=1"));
        for (k, v) in [
            ("DXVK_HDR", "1"),
            ("PROTON_ENABLE_HDR", "1"),
            ("ENABLE_HDR_WSI", "1"),
            ("WAYLANDDRV_PRIMARY_MONITOR", "HDMI-A-1"),
            ("MESA_VK_WSI_PRESENT_MODE", "mailbox"),
        ] {
            assert!(wayland.env.contains(&(k.into(), v.into())), "missing {k}={v}");
        }
        assert!(wayland.wrapper.contains(&"DISPLAY=:0".into()));

        // Gamescope session preserves ENABLE_GAMESCOPE_WSI=1 alongside HDR vars.
        let gamescope = compose_steam_launch(input, &plugins, false).unwrap();
        assert!(gamescope.env.contains(&(GAMESCOPE_WSI.into(), "1".into())));
        assert!(gamescope.wrapper.contains(&"ENABLE_GAMESCOPE_WSI=1".into()));

        // check_for_session also enforces the same rule on saved Steam options.
        let prepared = check_for_session(
            UserOptions::parse("ENABLE_GAMESCOPE_WSI=1 DXVK_HDR=1 env ENABLE_GAMESCOPE_WSI=1 %command%"),
            |_| true,
            || false,
            true,
        )
        .unwrap();
        assert_eq!(prepared.env, [("DXVK_HDR".into(), "1".into())]);
        assert!(!prepared.wrapper.iter().any(|w| w == "ENABLE_GAMESCOPE_WSI=1"));
    }

    #[test]
    fn wave5_late_game_override_after_crash_cannot_mutate_next_command() {
        let baseline = BTreeMap::from([("TU_DEBUG".to_owned(), "gmem".to_owned())]);
        let mut state = LaunchEnvState::new(baseline.clone());
        state.enter_game("first", &ComposedLaunch::default(), false);
        state.apply_override("TU_DEBUG", None);
        state.exit_game();
        state.apply_override("TU_DEBUG", Some("sysmem".into()));
        assert_eq!(state.current_env(), &baseline);
        let mut cmd = Command::new("never-launched");
        state.apply_to_command(&mut cmd);
        assert_eq!(cmd.get_envs().count(), 0);
    }

    #[test]
    fn launch_env_state_restores_clean_defaults_on_switch_and_exit() {
        let baseline = BTreeMap::from([
            ("WAYLAND_DISPLAY".into(), "wayland-1".into()),
            ("DXVK_HDR".into(), "1".into()),
            ("PROTON_ENABLE_HDR".into(), "1".into()),
            ("ENABLE_HDR_WSI".into(), "1".into()),
            ("WAYLANDDRV_PRIMARY_MONITOR".into(), "HDMI-A-1".into()),
            ("ENABLE_GAMESCOPE_WSI".into(), "1".into()),
            ("TU_DEBUG".into(), "perf".into()),
        ]);
        let mut state = LaunchEnvState::new(baseline.clone());
        assert_eq!(state.baseline_env(), &baseline);

        let game_a = compose_steam_launch(
            "TU_DEBUG=sysmem DISABLE_LSFG_SGSR=0 PROTON_ENABLE_WAYLAND=1 %command%",
            &PluginLaunchSpec {
                armada_control: true,
                framegen: FrameGenPlugin::LsfgVk,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        state.enter_game("steam:570", &game_a, true);
        state.apply_override("SDL_VIDEODRIVER", Some("wayland".into()));
        assert_eq!(state.active_game(), Some("steam:570"));
        assert!(!state.current_env().contains_key("ENABLE_GAMESCOPE_WSI"));
        assert_eq!(state.current_env().get("DXVK_HDR").map(String::as_str), Some("1"));
        assert_eq!(state.current_env().get("TU_DEBUG").map(String::as_str), Some("sysmem"));
        assert_eq!(state.current_env().get("DISABLE_LSFG_SGSR").map(String::as_str), Some("0"));
        assert_eq!(state.current_env().get("SDL_VIDEODRIVER").map(String::as_str), Some("wayland"));

        let mut cmd_a = Command::new("/fixture/game_a");
        state.apply_to_command(&mut cmd_a);
        assert!(cmd_a.get_envs().any(|(k, v)| k == "ENABLE_GAMESCOPE_WSI" && v.is_none()));
        assert!(cmd_a.get_envs().any(|(k, v)| k == "TU_DEBUG" && v == Some("sysmem".as_ref())));

        // Switching directly to Game B clears Game A's overrides and restores baseline TU_DEBUG.
        let game_b = compose_shortcut_launch(
            r#"ENABLE_VELA=1 "/mnt/SD Card/My Tools/wrap.sh" %command%"#,
            &PluginLaunchSpec {
                framegen: FrameGenPlugin::Vela,
                ..Default::default()
            },
            true,
        )
        .unwrap();
        state.enter_game("shortcut:hero", &game_b, true);
        assert_eq!(state.active_game(), Some("shortcut:hero"));
        assert!(!state.current_env().contains_key("DISABLE_LSFG_SGSR"));
        assert!(!state.current_env().contains_key("PROTON_ENABLE_WAYLAND"));
        assert_eq!(state.current_env().get("TU_DEBUG").map(String::as_str), Some("perf"));
        assert_eq!(state.current_env().get("ENABLE_VELA").map(String::as_str), Some("1"));
        assert_eq!(state.current_env().get("WAYLANDDRV_PRIMARY_MONITOR").map(String::as_str), Some("HDMI-A-1"));
        assert!(!state.current_env().contains_key("ENABLE_GAMESCOPE_WSI"));

        // Exiting Game B restores the exact clean baseline environment.
        state.exit_game();
        assert_eq!(state.active_game(), None);
        assert!(state.active_wrappers().is_empty());
        assert!(!state.current_env().contains_key("SDL_VIDEODRIVER"));
        assert_eq!(state.current_env(), state.baseline_env());
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn armada_npu_vela_lsfg_wrappers_are_idempotent_and_preserve_user_hdr_and_quoted_args() {
        let plugins = PluginLaunchSpec {
            armada_control: true,
            gamemode: false,
            npu_wrapper: true,
            framegen: FrameGenPlugin::Vela,
            mangohud: false,
            mangohud_dlsym: false,
            env: vec![
                // Plugin defaults must never overwrite user HDR or custom env vars.
                ("DXVK_HDR".into(), "0".into()),
                ("PROTON_ENABLE_HDR".into(), "0".into()),
                ("ENABLE_HDR_WSI".into(), "0".into()),
                ("ENABLE_VELA".into(), "1".into()),
            ],
        };
        let input = concat!(
            r#"DXVK_HDR=1 DXVK_HDR=1 PROTON_ENABLE_HDR=1 ENABLE_HDR_WSI=1 "#,
            r#"armada-run /usr/bin/odin3-npu-run npu-run vela /bin/armada-run /usr/bin/vela "#,
            r#"%command% --save "/mnt/SD Card/My Games/Save 1.dat" --tag 'Odin "3"'"#,
        );
        let first = compose_steam_launch(input, &plugins, true).unwrap();
        assert_eq!(
            first.wrapper,
            [
                "/usr/bin/armada-run",
                "/usr/bin/odin3-npu-run",
                "/usr/bin/vela",
            ]
        );
        // Duplicate DXVK_HDR=1 is deduplicated and user HDR values win over plugin 0 defaults.
        assert_eq!(
            first.env.iter().filter(|(k, _)| k == "DXVK_HDR").count(),
            1
        );
        for (k, v) in [
            ("DXVK_HDR", "1"),
            ("PROTON_ENABLE_HDR", "1"),
            ("ENABLE_HDR_WSI", "1"),
            ("ENABLE_VELA", "1"),
        ] {
            assert!(first.env.contains(&(k.into(), v.into())), "missing {k}={v}");
        }
        assert_eq!(
            first.args,
            ["--save", "/mnt/SD Card/My Games/Save 1.dat", "--tag", r#"Odin "3""#]
        );

        // Strictly idempotent when re-composed on the rendered launch options.
        let rendered = first.to_launch_options();
        let second = compose_steam_launch(&rendered, &plugins, true).unwrap();
        assert_eq!(second, first);
        assert_eq!(second.to_launch_options(), rendered);

        // Standalone check() also deduplicates NPU wrappers.
        let deduped = checked("odin3-npu-run /usr/bin/npu-run armada-run armada-run %command% -novid").unwrap();
        assert_eq!(deduped.wrapper, ["/usr/bin/odin3-npu-run", "/usr/bin/armada-run"]);
        assert_eq!(deduped.args, ["-novid"]);
    }

    #[test]
    fn armada_and_npu_conflicts_are_reported_explicitly_and_exit_restores_clean_state() {
        let npu_spec = PluginLaunchSpec {
            armada_control: true,
            npu_wrapper: true,
            ..Default::default()
        };
        let npu_err = compose_steam_launch("DISABLE_NPU=1 %command%", &npu_spec, true).unwrap_err();
        assert_eq!(
            npu_err,
            WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("ENABLE_NPU"))
        );
        assert!(npu_err.to_string().contains("ENABLE_NPU"));

        let armada_err =
            compose_steam_launch("ENABLE_ARMADA_CONTROL=0 %command%", &npu_spec, true).unwrap_err();
        assert_eq!(
            armada_err,
            WrapperComposeError::Conflict(WrapperConflict::ContradictsUserOverride("ENABLE_ARMADA_CONTROL"))
        );
        assert!(armada_err.to_string().contains("ENABLE_ARMADA_CONTROL"));

        // Standalone check() rejects contradictory NPU/Armada wrapper + disable env.
        assert_eq!(checked("DISABLE_NPU=1 odin3-npu-run %command%"), Err(CONFLICT));
        assert_eq!(checked("ENABLE_ARMADA_CONTROL=0 armada-run %command%"), Err(CONFLICT));

        // Clean state restoration tracks both active wrappers and env vars on enter/exit.
        let baseline = BTreeMap::from([("DXVK_HDR".into(), "1".into())]);
        let mut state = LaunchEnvState::new(baseline.clone());
        assert!(state.active_wrappers().is_empty());
        let composed = compose_steam_launch("TU_DEBUG=gmem %command%", &npu_spec, true).unwrap();
        state.enter_game("steam:999", &composed, true);
        assert_eq!(
            state.active_wrappers(),
            ["/usr/bin/armada-run", "/usr/bin/odin3-npu-run"]
        );
        assert_eq!(state.current_env().get("TU_DEBUG").map(String::as_str), Some("gmem"));
        state.exit_game();
        assert!(state.active_wrappers().is_empty());
        assert_eq!(state.active_game(), None);
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn vela_launch_wrapper_is_recognized_and_surfaces_conflicts() {
        for word in ["vela-launch", "/usr/bin/vela-launch", "/bin/vela-launch"] {
            let prepared = checked(&format!("{word} %command% -novid")).unwrap();
            assert_eq!(prepared.wrapper, ["/usr/bin/vela-launch"]);
            assert_eq!(prepared.args, ["-novid"]);
        }

        let composed = compose_steam_launch(
            "vela-launch %command% -fullscreen",
            &PluginLaunchSpec::default(),
            true,
        )
        .unwrap();
        assert_eq!(composed.wrapper, ["/usr/bin/vela-launch"]);

        // Dual framegen: lsfg-vk + vela-launch must be flagged cleanly.
        assert_eq!(checked("lsfg-vk vela-launch %command%"), Err(CONFLICT));
        let dual = UserOptions::parse("lsfg-vk vela-launch %command%");
        assert_eq!(
            detect_user_conflict(&dual.env, &dual.wrapper),
            Err(WrapperConflict::ConflictingFrameGen)
        );

        // Contradictory explicit Vela opt-out + vela-launch wrapper.
        let contradict = UserOptions::parse("ENABLE_VELA=0 /usr/bin/vela-launch %command%");
        assert_eq!(
            detect_user_conflict(&contradict.env, &contradict.wrapper),
            Err(WrapperConflict::ContradictsUserOverride("ENABLE_VELA"))
        );

        // Standalone vela-launch without conflicting env/wrappers is conflict-free.
        let clean = UserOptions::parse("vela-launch %command%");
        assert_eq!(detect_user_conflict(&clean.env, &clean.wrapper), Ok(()));
    }

    #[test]
    fn default_mode_accepts_vela_launch_tilde_path_and_arbitrary_wrappers() {
        let home = Some("/home/fixture");
        let sora = "~/.local/share/vela/bin/vela-launch /usr/libexec/armada/armada-game-launch %command% -novid";
        let prepared = permissive_prepare_with_home(sora, &PluginLaunchSpec::default(), false, home).unwrap();
        assert_eq!(
            prepared.wrapper,
            [
                "/home/fixture/.local/share/vela/bin/vela-launch",
                "/usr/libexec/armada/armada-game-launch",
            ]
        );
        assert_eq!(prepared.args, ["-novid"]);

        let gamescope = permissive_prepare_with_home(
            "gamescope -W 1920 -H 1080 -- %command% --fullscreen",
            &PluginLaunchSpec::default(),
            false,
            home,
        )
        .unwrap();
        assert_eq!(gamescope.wrapper, ["gamescope", "-W", "1920", "-H", "1080", "--"]);
        assert_eq!(gamescope.args, ["--fullscreen"]);

        let custom = permissive_prepare_with_home(
            "/home/fixture/.local/share/mods/wrapper.sh --fast %command%",
            &PluginLaunchSpec::default(),
            false,
            home,
        )
        .unwrap();
        assert_eq!(custom.wrapper, ["/home/fixture/.local/share/mods/wrapper.sh", "--fast"]);

        let env = permissive_prepare_with_home(
            "LD_PRELOAD=/tmp/hook.so PATH=/tmp/bin ENABLE_VELA=1 %command%",
            &PluginLaunchSpec::default(),
            false,
            home,
        )
        .unwrap();
        assert!(env.env.contains(&("LD_PRELOAD".into(), "/tmp/hook.so".into())));
        assert!(env.env.contains(&("PATH".into(), "/tmp/bin".into())));

        // The opt-in strict policy is unchanged and still rejects this input.
        assert!(check(UserOptions::parse(sora), |_| true, || false).is_err());
        assert!(check(UserOptions::parse("gamescope %command%"), |_| true, || false).is_err());
    }

    #[test]
    fn default_mode_keeps_only_the_three_hard_guards() {
        let home = Some("/home/fixture");
        for raw in ["foo\0bar %command%", "foo\u{1}bar %command%", "ENABLE_VELA=1\n%command%"] {
            assert!(
                permissive_prepare_with_home(raw, &PluginLaunchSpec::default(), false, home).is_err(),
                "{raw:?}",
            );
        }
        for raw in [
            "steam %command%",
            "/usr/bin/steamwebhelper %command%",
            "env steam %command%",
            "/usr/bin/steam.sh %command%",
        ] {
            assert!(
                permissive_prepare_with_home(raw, &PluginLaunchSpec::default(), false, home).is_err(),
                "{raw}",
            );
        }
        for raw in [
            "ENABLE_LSFG_VK=1 ENABLE_VELA=1 %command%",
            "lsfg-vk vela %command%",
            "lsfg-vk ~/.local/share/vela/bin/vela-launch %command%",
            "lsfg-vk /usr/bin/vela-run %command%",
        ] {
            assert!(
                permissive_prepare_with_home(raw, &PluginLaunchSpec::default(), false, home).is_err(),
                "{raw}",
            );
        }
        assert!(
            permissive_prepare_with_home(
                "~/.local/share/vela/bin/vela-launch %command%",
                &PluginLaunchSpec::default(),
                false,
                home,
            )
            .is_ok()
        );
        assert!(
            permissive_prepare_with_home("lsfg-vk %command%", &PluginLaunchSpec::default(), false, home).is_ok()
        );
    }

    // F3/P10 command projection only: no wrapper, game, or plugin executes.
    #[test]
    fn p10_default_saved_profiles_reapply_and_switch_a_b_a_without_duplicate_programs() {
        let a = r#"DXVK_HDR=1 KEEP=original LSFG_MULTIPLIER=2 /usr/bin/armada-run /usr/bin/armada-run /usr/bin/odin3-npu-run /usr/bin/odin3-npu-run /usr/bin/lsfg-vk /usr/bin/lsfg-vk %command% --save "slot one" "" 'tag "A"'"#;
        let b = r#"DXVK_HDR=0 KEEP=original ENABLE_VELA=1 /usr/bin/armada-run /usr/bin/odin3-npu-run /usr/bin/vela /usr/bin/vela %command% --profile "/fixture/My Game" """#;
        let framegen = PluginLaunchSpec { framegen: FrameGenPlugin::Vela, ..Default::default() };
        let default = PluginLaunchSpec::default();
        let build = |raw: &str, spec: &PluginLaunchSpec, game: &str, exe: &str| {
            let plan = ComposedLaunch::from(permissive_prepare_with_home(raw, spec, true, None).unwrap());
            let repeated = ComposedLaunch::from(permissive_prepare_with_home(
                &plan.to_launch_options(), spec, true, None,
            ).unwrap());
            assert_eq!(repeated, plan);
            let mut cmd = Command::new(exe);
            cmd.args(&plan.args).env("KEEP", "original").env("DXVK_HDR", "0");
            plan.wrap_child(cmd, game, true)
        };
        // Distinct Commands; inspecting the earlier child after preparing both
        // later children checks isolation, not a live retire/restore receipt.
        let first = build(a, &default, "steam:A", "/fixture/Steam Game/run");
        let middle = build(b, &framegen, "shortcut:B", "/fixture/My Game/run");
        let last = build(a, &default, "steam:A", "/fixture/Steam Game/run");
        for cmd in [&first, &last] {
            assert_eq!(cmd.get_program(), "/usr/bin/armada-run");
            assert_eq!(cmd.get_args().collect::<Vec<_>>(),
                ["/usr/bin/odin3-npu-run", "/usr/bin/lsfg-vk", "/fixture/Steam Game/run",
                 "--save", "slot one", "", r#"tag "A""#]);
            assert!(cmd.get_envs().any(|(k, v)| k == "LSFG_MULTIPLIER" && v == Some("2".as_ref())));
            assert!(cmd.get_envs().any(|(k, v)| k == "DXVK_HDR" && v == Some("1".as_ref())));
            assert!(!cmd.get_envs().any(|(k, _)| k == "ENABLE_VELA"));
        }
        assert_eq!(middle.get_program(), "/usr/bin/armada-run");
        assert_eq!(middle.get_args().collect::<Vec<_>>(),
            ["/usr/bin/odin3-npu-run", "/usr/bin/vela", "/fixture/My Game/run",
             "--profile", "/fixture/My Game", ""]);
        assert!(middle.get_envs().any(|(k, v)| k == "ENABLE_VELA" && v == Some("1".as_ref())));
        assert!(middle.get_envs().any(|(k, v)| k == "DXVK_HDR" && v == Some("0".as_ref())));
        assert!(!middle.get_envs().any(|(k, _)| k == "LSFG_MULTIPLIER"));
        for cmd in [&first, &middle, &last] {
            assert!(cmd.get_envs().any(|(k, v)| k == "KEEP" && v == Some("original".as_ref())));
        }
        assert!(permissive_prepare_with_home(
            "/usr/bin/armada-run /usr/bin/lsfg-vk /usr/bin/vela %command%", &default, true, None,
        ).is_err());
    }

    #[test]
    fn p10_default_does_not_infer_semantics_for_opaque_or_mixed_implementations() {
        let default = PluginLaunchSpec::default();
        for raw in [
            "/usr/bin/armada-run /usr/bin/armada-run /fixture/custom --flag %command%",
            "/usr/bin/armada-run env FLAG=1 /usr/bin/armada-run %command%",
            "/usr/bin/armada-run /bin/armada-run %command%",
            "/usr/bin/armada-run /usr/libexec/armada/armada-game-launch /usr/bin/armada-run %command%",
            "/usr/bin/vela /usr/bin/vela-run /usr/bin/vela %command%",
            "armada-run armada-run %command%",
        ] {
            let opts = permissive_prepare_with_home(raw, &default, true, None).unwrap();
            assert_eq!(opts, UserOptions::parse(raw), "{raw}");
        }
    }

    #[test]
    fn p10_default_typed_engine_env_is_not_an_existing_wrapper() {
        for (engine, flag, expected) in [
            (FrameGenPlugin::LsfgVk, "LSFG_MULTIPLIER=2", "/usr/bin/lsfg-vk"),
            (FrameGenPlugin::Vela, "ENABLE_VELA=1", "/usr/bin/vela"),
        ] {
            let spec = PluginLaunchSpec { framegen: engine, ..Default::default() };
            for raw in [
                format!(r#"{flag} %command% --label "a b" """#),
                format!(r#"env -- {flag} %command% --label "a b" """#),
            ] {
                let plan = ComposedLaunch::from(permissive_prepare_with_home(&raw, &spec, true, None).unwrap());
                assert_eq!(plan.wrapper.iter().filter(|word| word.as_str() == expected).count(), 1);
                assert_eq!(plan.args, ["--label", "a b", ""]);
                assert_eq!(*plan.wrapper.last().unwrap(), expected);
                assert_eq!(ComposedLaunch::from(permissive_prepare_with_home(
                    &plan.to_launch_options(), &spec, true, None).unwrap()), plan);
                assert_eq!(UserOptions::parse(&raw).args, plan.args);
            }
        }
    }

    #[test]
    fn p10_default_leading_env_shadows_only_proven_composed_defaults() {
        for (engine, opposing, expected) in [
            (FrameGenPlugin::LsfgVk, "ENABLE_VELA", "/usr/bin/lsfg-vk"),
            (FrameGenPlugin::Vela, "ENABLE_LSFG_VK", "/usr/bin/vela"),
        ] {
            let spec = PluginLaunchSpec {
                armada_control: true, npu_wrapper: true, framegen: engine,
                env: vec![(opposing.into(), "1".into()), ("TU_DEBUG".into(), "sysmem".into())],
                ..Default::default()
            };
            let raw = format!(r#"TU_DEBUG=gmem env -- {opposing}=0 /usr/bin/armada-run /usr/bin/armada-run %command% --profile "slot one" """#);
            let plan = ComposedLaunch::from(permissive_prepare_with_home(&raw, &spec, true, None).unwrap());
            assert_eq!(plan.env, [("TU_DEBUG".into(), "gmem".into())]);
            assert_eq!(plan.wrapper, ["/usr/bin/env", "--", &format!("{opposing}=0"),
                "/usr/bin/armada-run", "/usr/bin/odin3-npu-run", expected]);
            assert_eq!(plan.args, ["--profile", "slot one", ""]);
            assert_eq!(ComposedLaunch::from(permissive_prepare_with_home(
                &plan.to_launch_options(), &spec, true, None).unwrap()), plan);

            // Neither an assignment in opaque argv nor a nested env can be
            // inferred to shadow a plugin default. Actual dual-on, recursion,
            // and invalid control text still fail before composition.
            for bad in [
                format!("%command% {opposing}=0"),
                format!("env {opposing}=0 /fixture/custom %command%"),
                format!("env {opposing}=0 armada-run env {opposing}=0 %command%"),
                format!("env {opposing}=1 armada-run %command%"),
                format!("env {opposing}=0 steam %command%"),
                format!("env {opposing}=0 armada-run\0 %command%"),
                format!("env {opposing}=0 armada-run\n %command%"),
            ] {
                assert!(permissive_prepare_with_home(&bad, &spec, true, None).is_err(), "{bad:?}");
            }
        }
    }

    #[test]
    fn p10_default_typed_engine_switch_and_plain_restore_are_child_local() {
        let baseline = BTreeMap::from([("DXVK_HDR".into(), "0".into()), ("KEEP".into(), "base".into())]);
        let mut state = LaunchEnvState::new(baseline.clone());
        let lsfg = PluginLaunchSpec { framegen: FrameGenPlugin::LsfgVk, ..Default::default() };
        let vela = PluginLaunchSpec { framegen: FrameGenPlugin::Vela, ..Default::default() };
        let a = ComposedLaunch::from(permissive_prepare_with_home(
            "DXVK_HDR=1 LSFG_MULTIPLIER=2 %command% --slot", &lsfg, true, None).unwrap());
        let b = ComposedLaunch::from(permissive_prepare_with_home(
            "DXVK_HDR=0 ENABLE_VELA=1 %command% --slot", &vela, true, None).unwrap());
        let plain = ComposedLaunch::from(permissive_prepare_with_home(
            "%command% --slot", &PluginLaunchSpec::default(), true, None).unwrap());
        let child = |plan: &ComposedLaunch, key: &str| {
            let mut cmd = Command::new("/fixture/game");
            cmd.args(&plan.args).env("KEEP", "base").env("AURORA_ODIN_SESSION", "fixture");
            plan.wrap_child(cmd, key, true)
        };
        let a_child = child(&a, "steam:A");
        state.enter_game("steam:A", &a, true);
        assert_eq!(state.active_wrappers(), ["/usr/bin/lsfg-vk"]);
        state.enter_game("shortcut:B", &b, true);
        assert_eq!(state.active_wrappers(), ["/usr/bin/vela"]);
        assert!(!state.current_env().contains_key("LSFG_MULTIPLIER"));
        let b_child = child(&b, "shortcut:B");
        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
        state.enter_game("steam:plain", &plain, true);
        assert!(state.active_wrappers().is_empty());
        assert_eq!(state.current_env(), &baseline);
        let plain_child = child(&plain, "steam:plain");
        assert_eq!(plain_child.get_program(), "/fixture/game");
        assert_eq!(a_child.get_program(), "/usr/bin/lsfg-vk");
        assert_eq!(b_child.get_program(), "/usr/bin/vela");
        assert!(!a_child.get_envs().any(|(key, _)| key == "ENABLE_VELA"));
        assert!(!b_child.get_envs().any(|(key, _)| key == "LSFG_MULTIPLIER"));
        assert!(!plain_child.get_envs().any(|(key, _)| key == "LSFG_MULTIPLIER" || key == "ENABLE_VELA"));
        for cmd in [&a_child, &b_child, &plain_child] {
            assert!(cmd.get_envs().any(|(k, v)| k == "KEEP" && v == Some("base".as_ref())));
            assert!(cmd.get_envs().any(|(k, v)| k == "AURORA_ODIN_SESSION" && v.is_none()));
        }
        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn default_mode_composes_plugin_choices_and_keeps_custom_wrapper_tail() {
        let home = Some("/home/fixture");
        let hud = PluginLaunchSpec { mangohud: true, ..Default::default() };
        let prepared = permissive_prepare_with_home("gamescope -- %command%", &hud, false, home).unwrap();
        assert_eq!(prepared.wrapper, ["/usr/bin/mangohud", "gamescope", "--"]);

        let vela = PluginLaunchSpec { framegen: FrameGenPlugin::Vela, ..Default::default() };
        let prepared = permissive_prepare_with_home(
            "~/.local/share/vela/bin/vela-launch %command%",
            &vela,
            false,
            home,
        )
        .unwrap();
        assert_eq!(prepared.wrapper, ["/home/fixture/.local/share/vela/bin/vela-launch"]);

        let lsfg = PluginLaunchSpec { framegen: FrameGenPlugin::LsfgVk, ..Default::default() };
        assert!(
            permissive_prepare_with_home(
                "~/.local/share/vela/bin/vela-launch %command%",
                &lsfg,
                false,
                home,
            )
            .is_err()
        );
    }

    #[test]
    fn default_mode_allows_env_values_and_flags_ending_in_steam_or_vela_and_blocks_env_split_string_steam() {
        let home = Some("/home/fixture");
        let default = PluginLaunchSpec::default();

        // KEY=VALUE assignments and CLI flags whose paths end in `/Steam` or `/vela`
        // are not executable command words and must not trigger false recursion/conflicts.
        let steam_env = permissive_prepare_with_home(
            "env STEAM_DIR=/home/armada/.local/share/Steam ~/.local/share/vela/bin/vela-launch %command% -novid",
            &default,
            false,
            home,
        )
        .unwrap();
        assert_eq!(
            steam_env.wrapper,
            [
                "env",
                "STEAM_DIR=/home/armada/.local/share/Steam",
                "/home/fixture/.local/share/vela/bin/vela-launch",
            ]
        );
        assert!(permissive_prepare_with_home(
            "gamescope --dir=/home/armada/.local/share/Steam -- %command%",
            &default,
            false,
            home,
        )
        .is_ok());
        assert!(permissive_prepare_with_home(
            "env VELA_BACKUP=/tmp/vela lsfg-vk %command%",
            &default,
            false,
            home,
        )
        .is_ok());
        assert!(permissive_prepare_with_home(
            "lsfg-vk --backup=/tmp/vela %command%",
            &default,
            false,
            home,
        )
        .is_ok());

        // An env assignment whose value ends in `/vela` must not satisfy a typed Vela request.
        let vela = PluginLaunchSpec { framegen: FrameGenPlugin::Vela, ..Default::default() };
        let with_backup = permissive_prepare_with_home(
            "env VELA_BACKUP=/tmp/vela %command%",
            &vela,
            false,
            home,
        )
        .unwrap();
        assert!(with_backup.wrapper.iter().any(|w| w == "/usr/bin/vela"));

        // `env -S` / `--split-string` cannot smuggle Steam recursion past the guard,
        // while legitimate `env -S` plugin wrappers remain allowed.
        for bad in [
            r#"env -S "FOO=1 steam -silent" %command%"#,
            "env --split-string=/usr/bin/steam %command%",
            "env -Ssteam %command%",
        ] {
            assert_eq!(
                permissive_prepare_with_home(bad, &default, false, home),
                Err(STEAM.into()),
                "{bad}"
            );
        }
        assert!(permissive_prepare_with_home(
            r#"env -S "FOO=1 /home/armada/.local/share/vela/bin/vela-launch" %command%"#,
            &default,
            false,
            home,
        )
        .is_ok());
    }

    #[test]
    fn vela_npufg_conflicts_with_lsfg_while_vela_npusr_with_npufg_zero_coexists() {
        let home = Some("/home/fixture");
        let default = PluginLaunchSpec::default();
        let lsfg = PluginLaunchSpec { framegen: FrameGenPlugin::LsfgVk, ..Default::default() };
        let vela_armada = PluginLaunchSpec {
            armada_control: true,
            framegen: FrameGenPlugin::Vela,
            ..Default::default()
        };

        // Live Vela NPU framegen (`VELA_NPUFG=1`) conflicts with LSFG-VK across env/wrappers.
        for bad in [
            "VELA_NPUFG=1 lsfg-vk %command%",
            "VELA_NPUFG=1 ENABLE_LSFG_VK=1 %command%",
            "env VELA_NPUFG=1 DISABLE_LSFG_SGSR=0 %command%",
        ] {
            assert_eq!(
                permissive_prepare_with_home(bad, &default, false, home),
                Err(CONFLICT.into()),
                "{bad}"
            );
        }
        assert_eq!(
            permissive_prepare_with_home("VELA_NPUFG=1 %command%", &lsfg, false, home),
            Err(CONFLICT.into())
        );

        // Vela NPU super-resolution with framegen explicitly off (`VELA_NPUFG=0`) coexists with LSFG,
        // and does not contradict Vela wrapper launches.
        assert!(permissive_prepare_with_home(
            "VELA_NPUSR=1 VELA_NPUFG=0 lsfg-vk %command%",
            &default,
            false,
            home,
        )
        .is_ok());
        let sr_only = permissive_prepare_with_home(
            "VELA_NPUSR=1 VELA_NPUFG=0 ~/.local/share/vela/bin/vela-launch %command%",
            &vela_armada,
            true,
            home,
        )
        .unwrap();
        assert_eq!(
            sr_only.wrapper,
            ["/usr/bin/armada-run", "/home/fixture/.local/share/vela/bin/vela-launch"]
        );

        // `env -u` / `--unset=` clears an earlier framegen flag so switching engines works cleanly.
        for cleared in [
            "ENABLE_VELA=1 env -u ENABLE_VELA lsfg-vk %command%",
            "ENABLE_VELA=1 env --unset=ENABLE_VELA lsfg-vk %command%",
            "VELA_NPUFG=1 env -i lsfg-vk %command%",
        ] {
            assert!(
                permissive_prepare_with_home(cleared, &default, false, home).is_ok(),
                "{cleared}"
            );
        }
    }

    #[test]
    fn default_mode_scrubs_session_marker_and_wsi_and_avoids_double_armada_after_vela() {
        let home = Some("/home/fixture/");
        let default = PluginLaunchSpec::default();

        // Default mode scrubs AURORA_ODIN_SESSION and dedicated-Wayland ENABLE_GAMESCOPE_WSI=1
        // from top-level env, leading `env`, and nested `env` inside custom tails.
        let scrubbed = permissive_prepare_with_home(
            "AURORA_ODIN_SESSION=1 ENABLE_GAMESCOPE_WSI=1 DXVK_HDR=1 env -- AURORA_ODIN_SESSION=1 ENABLE_GAMESCOPE_WSI=1 ~/.local/share/vela/bin/vela-launch env AURORA_ODIN_SESSION=1 FOO=2 %command% AURORA_ODIN_SESSION=1",
            &default,
            true,
            home,
        )
        .unwrap();
        assert_eq!(scrubbed.env, [("DXVK_HDR".into(), "1".into())]);
        assert_eq!(
            scrubbed.wrapper,
            [
                "/home/fixture/.local/share/vela/bin/vela-launch",
                "env",
                "FOO=2",
            ]
        );
        assert_eq!(scrubbed.args, ["AURORA_ODIN_SESSION=1"]);

        // Real Sora-style Vela + Armada libexec chain must never get a second Armada or Vela wrapper.
        let spec = PluginLaunchSpec {
            armada_control: true,
            framegen: FrameGenPlugin::Vela,
            ..Default::default()
        };
        let sora = permissive_prepare_with_home(
            "~/.local/share/vela/bin/vela-launch /usr/libexec/armada/armada-game-launch %command% -novid",
            &spec,
            true,
            home,
        )
        .unwrap();
        assert_eq!(
            sora.wrapper,
            [
                "/home/fixture/.local/share/vela/bin/vela-launch",
                "/usr/libexec/armada/armada-game-launch",
            ]
        );
        assert_eq!(sora.args, ["-novid"]);
    }

    #[test]
    fn shortcut_and_default_composition_preserves_env_flags_and_blocks_control_or_session_overrides() {
        // Non-strict/shortcut composition must NEVER delete `env` and strand `-u`/`--unset` as argv[0].
        let armada = PluginLaunchSpec { armada_control: true, ..Default::default() };
        let shortcut = compose_shortcut_launch(
            r#"env -u SteamDeck "/mnt/SD Card/wrap.sh" %command% --keep"#,
            &armada,
            true,
        )
        .unwrap();
        assert_eq!(
            shortcut.wrapper,
            ["/usr/bin/armada-run", "env", "-u", "SteamDeck", "/mnt/SD Card/wrap.sh"]
        );
        assert_eq!(
            compose_shortcut_launch(&shortcut.to_launch_options(), &armada, true).unwrap(),
            shortcut
        );

        let unset_only = compose_shortcut_launch(
            "env --unset=SteamOS AURORA_ODIN_SESSION=1 /my/wrap %command%",
            &PluginLaunchSpec::default(),
            true,
        )
        .unwrap();
        assert_eq!(unset_only.wrapper, ["env", "--unset=SteamOS", "/my/wrap"]);

        // Plugin env with control characters is rejected so serialized options always round-trip.
        let bad_plugin = PluginLaunchSpec {
            env: vec![("DXVK_HUD".into(), "fps\ninjected".into())],
            ..Default::default()
        };
        assert_eq!(
            compose_shortcut_launch("%command%", &bad_plugin, true),
            Err(WrapperComposeError::Policy(BAD_EDIT))
        );

        // LaunchEnvState blocks AURORA_ODIN_SESSION (even from baseline or apply_override),
        // control chars, invalid keys, and dedicated-Wayland ENABLE_GAMESCOPE_WSI=1.
        let baseline = BTreeMap::from([
            ("AURORA_ODIN_SESSION".into(), "1".into()),
            ("KEEP".into(), "ok".into()),
        ]);
        let mut state = LaunchEnvState::new(baseline.clone());
        state.enter_game("steam:3447040", &ComposedLaunch::default(), true);
        assert!(!state.current_env().contains_key("AURORA_ODIN_SESSION"));
        state.apply_override("AURORA_ODIN_SESSION", Some("1".into()));
        state.apply_override(GAMESCOPE_WSI, Some("1".into()));
        state.apply_override("BAD-KEY", Some("1".into()));
        state.apply_override("GOOD_KEY", Some("bad\nval".into()));
        state.apply_override("GOOD_KEY", Some("safe".into()));
        assert!(!state.current_env().contains_key("AURORA_ODIN_SESSION"));
        assert!(!state.current_env().contains_key(GAMESCOPE_WSI));
        assert!(!state.current_env().contains_key("BAD-KEY"));
        assert_eq!(state.current_env().get("GOOD_KEY").map(String::as_str), Some("safe"));
        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }

    #[test]
    fn p06b_turnip_tu_debug_propagates_across_native_wine_proton_lepton_armada_and_shortcuts() {
        use super::super::armada_session::{
            ENV_TU_DEBUG, read_game_tweaks_layered,
        };

        let tmp = tempfile::tempdir().unwrap();
        let factory = tmp.path().join("usr-game-tweaks.json");
        let custom = tmp.path().join("etc-game-tweaks.json");
        std::fs::write(
            &factory,
            r#"{
                "global": { "env": { "TU_DEBUG": "gmem" } },
                "games": {
                    "553420": { "env": { "TU_DEBUG": "sysmem" } }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            &custom,
            r#"{
                "games": {
                    "553420": { "env": { "TU_DEBUG": "sysmem" } },
                    "70300": { "env": { "TU_DEBUG": "gmem" } },
                    "3000000555": { "env": { "TU_DEBUG": "perf,sysmem" } }
                }
            }"#,
        )
        .unwrap();

        let tweaks = read_game_tweaks_layered(&factory, &custom).unwrap().unwrap();
        let tu_of = |cmd: &Command| {
            cmd.get_envs()
                .find(|(k, _)| *k == ENV_TU_DEBUG)
                .map(|(_, v)| v.map(|os| os.to_string_lossy().into_owned()))
        };

        // 1. Native ARM64 game launch (TUNIC 553420 -> sysmem).
        let native_cmd = ComposedLaunch::default().wrap_child_with_tweaks(
            Command::new("/games/tunic/Tunic.aarch64"),
            "steam:553420",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(native_cmd.get_program(), "/games/tunic/Tunic.aarch64");
        assert_eq!(tu_of(&native_cmd), Some(Some("sysmem".into())));

        // 2. Wine launch (TUNIC 553420 -> sysmem, switches cleanly over host gmem).
        let mut wine_base = Command::new("/usr/bin/wine64");
        wine_base.arg("/games/tunic/Tunic.exe").env("WINEPREFIX", "/pfx/553420");
        let wine_cmd = ComposedLaunch::default().wrap_child_with_tweaks(
            wine_base,
            "steam:553420",
            true,
            Some(&tweaks),
            Some("nobin,gmem,noubwc"),
        );
        assert_eq!(wine_cmd.get_program(), "/usr/bin/wine64");
        assert_eq!(tu_of(&wine_cmd), Some(Some("nobin,sysmem".into())));

        // 3. Proton launch (TUNIC 553420 -> sysmem).
        let mut proton_base = Command::new("/steam/compatibilitytools.d/Proton-ARM64/proton");
        proton_base
            .args(["run", "/games/tunic/Tunic.exe"])
            .env("STEAM_COMPAT_DATA_PATH", "/steam/compatdata/553420")
            .env("STEAM_COMPAT_APP_ID", "553420");
        let proton_cmd = ComposedLaunch::default().wrap_child_with_tweaks(
            proton_base,
            "steam:553420",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(tu_of(&proton_cmd), Some(Some("sysmem".into())));

        // 4. Lepton / Steam Linux Runtime launch (70300 -> gmem).
        let mut lepton_base = Command::new("/steam/SteamLinuxRuntime_4-arm64/_v2-entry-point");
        lepton_base.args(["--", "/steam/Lepton/proton", "run", "/games/vvvvvv/VVVVVV.exe"]);
        let lepton_cmd = ComposedLaunch::default().wrap_child_with_tweaks(
            lepton_base,
            "steam:70300",
            true,
            Some(&tweaks),
            Some("sysmem"),
        );
        assert_eq!(tu_of(&lepton_cmd), Some(Some("gmem".into())));

        // 5. Armada wrapper launch (/usr/libexec/armada/armada-game-launch + lsfg-vk).
        let armada_plan = ComposedLaunch::from(
            permissive_prepare_with_home(
                "/usr/libexec/armada/armada-game-launch /usr/bin/lsfg-vk %command% --windowed",
                &PluginLaunchSpec::default(),
                true,
                None,
            )
            .unwrap(),
        );
        let mut armada_base = Command::new("/steam/Proton-ARM64/proton");
        armada_base.args(["run", "/games/tunic/Tunic.exe"]);
        let armada_cmd = armada_plan.wrap_child_with_tweaks(
            armada_base,
            "steam:553420",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(armada_cmd.get_program(), "/usr/libexec/armada/armada-game-launch");
        assert_eq!(tu_of(&armada_cmd), Some(Some("sysmem".into())));

        // 6. Non-Steam shortcut launch (`shortcut:<id>`).
        let shortcut_cmd = ComposedLaunch::default().wrap_child_with_tweaks(
            Command::new("/games/non-steam/run.sh"),
            "shortcut:3000000555",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(tu_of(&shortcut_cmd), Some(Some("perf,sysmem".into())));

        // 7. User non-selector TU_DEBUG=nobin merges cleanly with game-tweaks.json sysmem AND plugin defaults.
        let non_selector_plan = compose_steam_launch(
            "TU_DEBUG=nobin %command%",
            &PluginLaunchSpec::default(),
            true,
        )
        .unwrap();
        let merged_cmd = non_selector_plan.wrap_child_with_tweaks(
            Command::new("/games/tunic/Tunic.aarch64"),
            "steam:553420",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(tu_of(&merged_cmd), Some(Some("nobin,sysmem".into())));

        let plugin_sysmem = PluginLaunchSpec {
            env: vec![(ENV_TU_DEBUG.into(), "sysmem".into())],
            ..Default::default()
        };
        let composed_merge = compose_steam_launch("TU_DEBUG=nobin,perf %command%", &plugin_sysmem, true).unwrap();
        assert_eq!(
            composed_merge.env,
            vec![(ENV_TU_DEBUG.into(), "nobin,perf,sysmem".into())]
        );
        // Round-trip composition is strictly idempotent with zero duplicate flags.
        assert_eq!(
            compose_steam_launch(&composed_merge.to_launch_options(), &plugin_sysmem, true).unwrap(),
            composed_merge
        );

        // 8. Explicit `env -u TU_DEBUG` in wrapper is respected (does not re-inject).
        let unset_plan = compose_shortcut_launch(
            "env -u TU_DEBUG /my/wrap %command%",
            &PluginLaunchSpec::default(),
            true,
        )
        .unwrap();
        let unset_cmd = unset_plan.wrap_child_with_tweaks(
            Command::new("/games/tunic/Tunic.aarch64"),
            "steam:553420",
            true,
            Some(&tweaks),
            None,
        );
        assert_eq!(tu_of(&unset_cmd), None);

        // 9. Switching 553420 -> 70300 -> exit via LaunchEnvState switches sysmem <-> gmem cleanly with zero bleed.
        let baseline = BTreeMap::from([(ENV_TU_DEBUG.into(), "perf,gmem".into())]);
        let mut state = LaunchEnvState::new(baseline.clone());
        state.enter_game("steam:553420", &ComposedLaunch::default(), true);
        state.apply_turnip_tweaks(553420, &tweaks);
        assert_eq!(state.current_env().get(ENV_TU_DEBUG).map(String::as_str), Some("perf,sysmem"));

        state.enter_game("steam:70300", &ComposedLaunch::default(), true);
        state.apply_turnip_tweaks(70300, &tweaks);
        assert_eq!(state.current_env().get(ENV_TU_DEBUG).map(String::as_str), Some("perf,gmem"));

        state.exit_game();
        assert_eq!(state.current_env(), &baseline);
    }
}
