//! Compatibility tool preflight validation (`G05.03 / G05.04`).
//!
//! Purely read-only preflight checks executed before spawning a Proton/Wine
//! compatibility tool. Never modifies Steam `config.vdf`, per-game settings,
//! or any other game's compatibility tool mapping.

use std::fmt;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};


/// Evidence from prefix preparation. These cases are populated from actual
/// I/O or an observed process status, never inferred from a wrapper code.
#[cfg(any(not(windows), test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PrepareFailure {
    StorageFull,
    OutOfMemory,
    AccessDenied,
    TimedOut,
    Unavailable,
    ScopeChanged,
    RegistrationUnverified,
    HelperExit(i32),
    HelperSignal(i32),
    CleanupUnverified,
    Unknown,
}

#[cfg(any(not(windows), test))]
impl PrepareFailure {
    pub(crate) fn from_io(error: &std::io::Error) -> Self {
        #[cfg(unix)]
        match error.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => return Self::StorageFull,
            Some(libc::ENOMEM) => return Self::OutOfMemory,
            Some(libc::EACCES | libc::EPERM | libc::EROFS) => return Self::AccessDenied,
            _ => {}
        }
        match error.kind() {
            std::io::ErrorKind::PermissionDenied => Self::AccessDenied,
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Self::Unavailable,
            std::io::ErrorKind::TimedOut => Self::TimedOut,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::StorageFull => "The prefix filesystem is full or its quota is exhausted. Free space on the game library and retry.",
            Self::OutOfMemory => "The system reported insufficient memory while preparing the game. Close other apps and retry.",
            Self::AccessDenied => "The system denied access to Proton preparation. Check the selected library or runtime permissions.",
            Self::TimedOut => "Proton preparation timed out. The game was not started.",
            Self::Unavailable => "The selected game copy or compatibility tool is unavailable. Reconnect its library or check Compatibility.",
            Self::ScopeChanged => "The game copy, compatibility tool or prefix changed during preparation. Press Play again.",
            Self::RegistrationUnverified => "Proton finished without a verified registration in this prefix. The game was not started.",
            Self::HelperExit(_) => "Proton preparation exited unsuccessfully. Check the compatibility tool and try again.",
            Self::HelperSignal(_) => "A system signal interrupted Proton preparation. The game was not started.",
            Self::CleanupUnverified => "Proton preparation stopped, but cleanup could not be verified. Check for remaining setup processes before retrying.",
            Self::Unknown => "Proton preparation failed for an unconfirmed reason. The game was not started.",
        }
    }
}

#[cfg(test)]
#[test]
fn w15_prepare_failures_use_errno_not_wrapper_exit_codes() {
    use std::io::{Error, ErrorKind};
    assert_eq!(PrepareFailure::from_io(&Error::from(ErrorKind::PermissionDenied)), PrepareFailure::AccessDenied);
    assert_eq!(PrepareFailure::from_io(&Error::from(ErrorKind::TimedOut)), PrepareFailure::TimedOut);
    assert_eq!(PrepareFailure::from_io(&Error::other("exit=137; not memory evidence")), PrepareFailure::Unknown);
    assert_ne!(PrepareFailure::HelperExit(137).message(), PrepareFailure::OutOfMemory.message());
    #[cfg(unix)] {
        assert_eq!(PrepareFailure::from_io(&Error::from_raw_os_error(libc::ENOSPC)), PrepareFailure::StorageFull);
        assert_eq!(PrepareFailure::from_io(&Error::from_raw_os_error(libc::ENOMEM)), PrepareFailure::OutOfMemory);
    }
}

/// Pre-contracted prefix for missing compatibility tool errors (`G05.04`).
pub const MISSING_COMPAT_TOOL_PREFIX: &str = "Selected compatibility tool '";
/// Pre-contracted suffix for missing compatibility tool errors (`G05.04`).
pub const MISSING_COMPAT_TOOL_SUFFIX: &str =
    "' is unavailable. Reset to Automatic or choose an installed tool.";

// Do not attach the reset action to an invalid identifier or display raw
// control characters, private paths or excessively long metadata.
fn unsafe_label_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn tool_label_zh(name: &str) -> &str {
    if displayable_missing_tool(name) { name } else { "当前所选工具" }
}

fn displayable_missing_tool(name: &str) -> bool {
    let trimmed = name.trim();
    // Reject Windows drive-relative paths even when running on Linux;
    // e.g. "D:private-tool" carries a path without a slash.
    let drive_relative = matches!(
        trimmed.as_bytes(),
        [drive, b':', ..] if drive.is_ascii_alphabetic()
    );
    !trimmed.is_empty()
        && !drive_relative
        && name.chars().take(257).count() <= 256
        && !name.chars().any(unsafe_label_char)
        && !name.contains(['/', '\\'])
}

/// Format a missing compatibility tool error using the pre-contracted `G05.04`
/// template so desktop UI can extract `{name}` via [`missing_compat_tool_name`]
/// and translate it via `t!()` in all locales.
pub fn format_missing_compat_tool(name: &str) -> String {
    if displayable_missing_tool(name) {
        format!("{MISSING_COMPAT_TOOL_PREFIX}{name}{MISSING_COMPAT_TOOL_SUFFIX}")
    } else {
        "The selected Proton version is unavailable. Reconnect its library drive or select another version in Compatibility.".into()
    }
}

/// Extract the missing compatibility tool name from a formatted `G05.04` error
/// message so desktop UI can localize it cleanly.
pub fn missing_compat_tool_name(err: &str) -> Option<&str> {
    let rest = err.strip_prefix(MISSING_COMPAT_TOOL_PREFIX)?;
    let name = rest.strip_suffix(MISSING_COMPAT_TOOL_SUFFIX)?;
    displayable_missing_tool(name).then_some(name)
}

/// Standard entry binary candidates searched relative to a compatibility tool
/// directory when no explicit `entry_binary` is provided.
const DEFAULT_ENTRY_CANDIDATES: &[&str] = &[
    "proton",
    "files/bin/wine",
    "files/bin-arm64/wine",
    "bin/wine",
    "wine",
];

/// Default host paths checked for a FEX user-mode translator binary on ARM64 Linux.
const DEFAULT_FEX_PATHS: &[&str] = &[
    "/usr/bin/FEXInterpreter",
    "/usr/bin/FEX",
    "/usr/local/bin/FEXInterpreter",
    "/usr/local/bin/FEX",
];

/// Default Linux kernel `binfmt_misc` mount point.
const DEFAULT_BINFMT_MISC_DIR: &str = "/proc/sys/fs/binfmt_misc";

/// Host CPU architecture relevant to compatibility tool preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostArch {
    Aarch64,
    X86_64,
    Other,
}

impl HostArch {
    /// Detect the compiled host architecture.
    pub fn current() -> Self {
        if cfg!(target_arch = "aarch64") {
            Self::Aarch64
        } else if cfg!(target_arch = "x86_64") {
            Self::X86_64
        } else {
            Self::Other
        }
    }
}

/// Target executable architecture (ELF or PE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryArch {
    Arm64,
    X86,
    X86_64,
    Unknown,
}

impl BinaryArch {
    /// Locale-neutral English label for architecture diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Arm64 => "ARM64 (aarch64)",
            Self::X86 => "x86 (32-bit)",
            Self::X86_64 => "x86-64 (64-bit)",
            Self::Unknown => "Unknown architecture",
        }
    }

    /// Human-readable Chinese label for diagnostics.
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Arm64 => self.label(),
            Self::X86 => "x86 (32 位)",
            Self::X86_64 => "x86-64 (64 位)",
            Self::Unknown => "未知架构",
        }
    }

    fn is_x86_family(self) -> bool {
        matches!(self, Self::X86 | Self::X86_64)
    }
}

/// Declared or inferred architecture of the selected Proton/Wine tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatToolArch {
    /// ARM64-native Proton / Wine (e.g. Proton ARM64 / ARM64EC).
    Arm64Native,
    /// x86 / x86-64 Proton / Wine requiring binary translation on ARM64 Linux.
    X86,
    /// Infer automatically from tool name, directory layout, and entry binary.
    Auto,
}

/// Environment probe configuration for ARM64 Linux FEX / `binfmt_misc` checks.
///
/// Defaults to real host paths via [`HostTranslationProbe::system`], and can
/// be overridden with temporary directories in unit tests without mutating
/// global process state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTranslationProbe {
    pub host_arch: HostArch,
    pub is_linux: bool,
    pub fex_binary_paths: Vec<PathBuf>,
    pub binfmt_misc_dir: PathBuf,
}

impl HostTranslationProbe {
    /// Probe the current host OS and standard Linux FEX / `binfmt_misc` locations.
    pub fn system() -> Self {
        Self {
            host_arch: HostArch::current(),
            is_linux: cfg!(target_os = "linux"),
            fex_binary_paths: DEFAULT_FEX_PATHS.iter().map(PathBuf::from).collect(),
            binfmt_misc_dir: PathBuf::from(DEFAULT_BINFMT_MISC_DIR),
        }
    }

    /// Construct a probe simulating an ARM64 Linux (`aarch64`) host with
    /// caller-supplied FEX binary paths and `binfmt_misc` directory.
    #[cfg(test)]
    pub fn for_arm64_linux(fex_binary_paths: Vec<PathBuf>, binfmt_misc_dir: PathBuf) -> Self {
        Self {
            host_arch: HostArch::Aarch64,
            is_linux: true,
            fex_binary_paths,
            binfmt_misc_dir,
        }
    }
}

impl Default for HostTranslationProbe {
    fn default() -> Self {
        Self::system()
    }
}

/// Result of checking whether x86/x86-64 translation is needed and ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationStatus {
    /// Translation is not required on this host/target combination.
    NotRequired,
    /// Selected compatibility tool is ARM64-native and does not need host x86 translation.
    Arm64NativeTool,
    /// ARM64 Linux FEX / `binfmt_misc` translation layer is available.
    FexBinfmtReady { handler: String },
}

/// Input parameters for [`validate_compat_tool_launch`].
#[derive(Debug, Clone)]
pub struct ToolPreflightInput {
    /// Display or internal name of the selected compatibility tool.
    pub tool_name: String,
    /// Root directory of the selected Proton/Wine tool.
    pub tool_dir: PathBuf,
    /// Optional explicit entry binary path (absolute or relative to `tool_dir`).
    /// When `None`, standard Proton/Wine entry candidates are searched in `tool_dir`.
    pub entry_binary: Option<PathBuf>,
    /// Compatibility tool architecture (`Auto` infers from name/layout/binary).
    pub tool_arch: CompatToolArch,
    /// Optional path to the game executable being launched (used for arch detection
    /// and `%command%` substitution).
    pub target_binary: Option<PathBuf>,
    /// Fallback target architecture if no target is supplied or an existing
    /// regular file has an unrecognized/undetectable architecture.
    pub target_arch: BinaryArch,
    /// User custom launch options string (supports `KEY=VALUE`, quotes, `%command%`).
    pub launch_options: String,
    /// Host probe for ARM64 FEX / `binfmt_misc` validation.
    pub host_probe: HostTranslationProbe,
}

impl ToolPreflightInput {
    /// Convenience constructor with sensible defaults for Proton/Wine launches.
    pub fn new(tool_name: impl Into<String>, tool_dir: impl Into<PathBuf>) -> Self {
        Self {
            tool_name: tool_name.into(),
            tool_dir: tool_dir.into(),
            entry_binary: None,
            tool_arch: CompatToolArch::Auto,
            target_binary: None,
            target_arch: BinaryArch::X86_64,
            launch_options: String::new(),
            host_probe: HostTranslationProbe::system(),
        }
    }
}

/// Safely parsed custom launch options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedLaunchOptions {
    /// Leading `KEY=VALUE` environment variable assignments.
    pub env: Vec<(String, String)>,
    /// Wrapper command tokens placed before `%command%` (e.g. `gamemoderun`, `mangohud`).
    pub wrapper: Vec<String>,
    /// Arguments passed after `%command%` (or all non-env arguments when `%command%` is omitted).
    pub game_args: Vec<String>,
    /// Whether the user's launch options explicitly contained `%command%`.
    pub has_command_placeholder: bool,
}

impl ParsedLaunchOptions {
    /// Substitute `base_command` into the `%command%` position (or prepend it
    /// when `%command%` was omitted), preserving wrapper tokens and game args.
    pub fn substitute_command(&self, base_command: &[String]) -> Vec<String> {
        let mut out = Vec::with_capacity(
            self.wrapper.len() + base_command.len() + self.game_args.len(),
        );
        out.extend(self.wrapper.iter().cloned());
        out.extend(base_command.iter().cloned());
        out.extend(self.game_args.iter().cloned());
        out
    }
}

/// Actionable preflight validation errors (`G05.03 / G05.04`).
///
/// None of these error paths ever mutate Steam `config.vdf` or other games'
/// compatibility settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolPreflightError {
    /// Selected Proton/Wine tool directory does not exist or is not a directory.
    MissingToolDir {
        tool_name: String,
        tool_dir: PathBuf,
    },
    /// Tool directory exists, but the expected entry binary (`proton` / `wine`) is missing.
    MissingEntryBinary {
        tool_name: String,
        tool_dir: PathBuf,
        expected_paths: Vec<PathBuf>,
    },
    /// Proton is selected, but its separate Linux Runtime entry is missing.
    MissingRuntimeEntry,
    /// Access failures do not establish that a tool or its runtime is absent.
    EntryAccess,
    /// The explicitly supplied game executable no longer names a regular file.
    TargetUnavailable,
    /// Access failures do not prove that the selected game copy is missing.
    TargetAccess,
    /// Entry binary exists, but is not executable (missing execute bits or invalid file).
    EntryNotExecutable {
        tool_name: String,
        entry_path: PathBuf,
    },
    /// On ARM64 Linux (`aarch64`), launching an x86/x86-64 binary or x86 Proton
    /// requires FEX / `binfmt_misc` or an ARM64-native Proton, none of which is ready.
    MissingArm64TranslationLayer {
        tool_name: String,
        target_arch: BinaryArch,
        binfmt_status: String,
        detail: String,
    },
    /// Detected ARM64 tool entry on an x86-64 Linux host; an x86 game
    /// binary does not make that host-side entry executable.
    ToolArchMismatch { entry_arch: BinaryArch },
    /// Custom launch options contain invalid syntax (e.g. unclosed quotes or NUL byte).
    InvalidLaunchOptions {
        raw: String,
        reason: String,
    },
}

impl ToolPreflightError {
    /// Machine-readable diagnostic code for logging or telemetry.
    pub fn code(&self) -> &'static str {
        match self {
            Self::MissingToolDir { .. } => "G05.03_TOOL_DIR_MISSING",
            Self::MissingEntryBinary { .. } => "G05.03_ENTRY_MISSING",
            Self::MissingRuntimeEntry => "G05.03_RUNTIME_ENTRY_MISSING",
            Self::EntryAccess => "G05.03_ENTRY_ACCESS",
            Self::TargetUnavailable => "G05.03_TARGET_UNAVAILABLE",
            Self::TargetAccess => "G05.03_TARGET_ACCESS",
            Self::EntryNotExecutable { .. } => "G05.03_ENTRY_NOT_EXECUTABLE",
            Self::MissingArm64TranslationLayer { .. } => "G05.04_ARM64_TRANSLATION_MISSING",
            Self::ToolArchMismatch { .. } => "G05.04_TOOL_ARCH_MISMATCH",
            Self::InvalidLaunchOptions { .. } => "G05.03_INVALID_LAUNCH_OPTIONS",
        }
    }

    /// Structured error string for UI propagation (`G05.04`).
    ///
    /// Missing tool directory / entry binary errors use the pre-contracted
    /// template so desktop UI can extract `{name}` via
    /// [`missing_compat_tool_name`] and localize it in all 5 locales.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn ui_message(&self) -> String {
        match self {
            Self::MissingToolDir { tool_name, .. }
            | Self::MissingEntryBinary { tool_name, .. } => format_missing_compat_tool(tool_name),
            Self::MissingRuntimeEntry =>
                "The selected Proton version requires a missing Steam Linux Runtime. Check the library drive and installed tools.".into(),
            Self::EntryAccess =>
                "Cannot read the compatibility tool or its runtime. Check library permissions and refresh.".into(),
            Self::TargetUnavailable =>
                "The selected game executable is unavailable. Reconnect its game library or verify the installation, then retry.".into(),
            Self::TargetAccess =>
                "Cannot check the selected game executable. Check game library permissions and retry.".into(),
            Self::EntryNotExecutable { .. } =>
                "The compatibility tool cannot be executed. Check the library mount and file permissions, or reinstall the selected tool.".into(),
            Self::MissingArm64TranslationLayer { .. } =>
                "This compatibility tool needs x86 translation on ARM64. Enable FEX/binfmt or select an installed ARM64-native tool.".into(),
            Self::ToolArchMismatch { .. } =>
                "This ARM64 compatibility tool cannot run on this x86-64 Linux host. Select an installed x86-64 tool in the game's Compatibility settings.".into(),
            Self::InvalidLaunchOptions { .. } =>
                "Invalid launch options. Remove control characters and check paired quotes, or clear the game's custom launch options and retry.".into(),
        }
    }

    /// Clear, actionable Chinese diagnostic message (`G05.04`).
    pub fn diagnostic_zh(&self) -> String {
        match self {
            Self::MissingToolDir { tool_name, .. } => format!(
                "兼容工具“{}”目录不存在或不是目录。\n\
                 建议操作：先确认存放工具的硬盘或 SD 卡已挂载；若工具已移除，请在当前游戏的“属性 -> 兼容性”中选回“自动”或已安装的版本。\n\
                 说明：本次预检未修改 Steam config.vdf 或其他游戏的兼容性配置。",
                tool_label_zh(tool_name)
            ),
            Self::MissingEntryBinary { tool_name, .. } => format!(
                "兼容工具“{}”缺少启动入口文件。\n\
                 建议操作：目录存在，但工具安装不完整。请验证或重新安装该版本，或在当前游戏的“属性 -> 兼容性”中选择已安装的版本。\n\
                 说明：本次预检未修改 Steam config.vdf 或其他游戏的兼容性配置。",
                tool_label_zh(tool_name)
            ),
            Self::MissingRuntimeEntry =>
                "所选 Proton 依赖的 Steam Linux Runtime 入口不可用。先挂载原游戏库；若该依赖未安装，请联网安装后重试。离线首次启动不能补齐缺失的依赖。".into(),
            Self::EntryAccess =>
                "无法检查兼容工具或其运行时的入口。请确认原游戏库已挂载并可读取，然后重试。".into(),
            Self::TargetUnavailable =>
                "当前游戏的启动文件不可用。请重新挂载原游戏库或验证游戏安装，然后重试。".into(),
            Self::TargetAccess =>
                "无法检查当前游戏的启动文件。请确认原游戏库已挂载且权限允许读取，然后重试。".into(),
            Self::EntryNotExecutable { tool_name, .. } => format!(
                "兼容工具“{}”的启动入口文件不可执行。\n\
                 建议操作：检查存储卷是否使用了 noexec 挂载，或重新安装该工具；在 Linux 上，确认入口可信且仅缺少执行位时才使用 chmod +x。\n\
                 说明：本次预检未修改 Steam config.vdf 或其他游戏的兼容性配置。",
                tool_label_zh(tool_name)
            ),
            Self::MissingArm64TranslationLayer {
                tool_name,
                target_arch,
                binfmt_status,
                ..
            } => {
                // Probe evidence can contain mount paths, interpreter paths, and
                // arbitrary file content. Keep it out of user-facing formatting.
                let status_hint = if binfmt_status == "disabled" {
                    "内核 binfmt_misc 已处于禁用状态。"
                } else {
                    "未检测到可用的 FEX 转译器或对应的 binfmt_misc 规则。"
                };
                format!(
                    "ARM64 Linux (aarch64) 缺少 x86 转译运行环境，无法通过“{}”启动 {} 目标程序。\n\
                     检测结果：{}\n\
                     建议操作：检查 FEX 与 binfmt_misc 注册，或在当前游戏的兼容性设置中选择已安装的 ARM64 原生 Proton。\n\
                     说明：本次预检不会自动修改 Steam config.vdf 或其他游戏的兼容工具设置。",
                    tool_label_zh(tool_name),
                    target_arch.label_zh(),
                    status_hint
                )
            }
            Self::ToolArchMismatch { entry_arch } => format!(
                "当前 x86-64 Linux 主机不能直接运行 {} 兼容工具。请在当前游戏的兼容性设置中选择已安装的 x86-64 工具。",
                entry_arch.label_zh()
            ),
            Self::InvalidLaunchOptions { reason, .. } => format!(
                "自定义启动选项语法无效：{}。\n\
                 建议操作：请检查启动选项中的单/双引号是否成对闭合，且不要包含非法控制字符。",
                reason
            ),
        }
    }
}

impl fmt::Display for ToolPreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.diagnostic_zh())
    }
}

impl std::error::Error for ToolPreflightError {}

/// Successful preflight validation report returned by [`validate_compat_tool_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPreflightReport {
    pub tool_name: String,
    pub tool_dir: PathBuf,
    pub entry_binary: PathBuf,
    pub tool_arch: CompatToolArch,
    pub target_arch: BinaryArch,
    pub translation: TranslationStatus,
    pub parsed_options: ParsedLaunchOptions,
    pub resolved_command: Vec<String>,
    pub warnings: Vec<String>,
}

/// Validate a Proton/Wine compatibility tool launch before spawning (`G05.03 / G05.04`).
///
/// This function is strictly read-only: it never writes to `config.vdf` or any
/// other game's settings.
pub fn validate_compat_tool_launch(
    input: &ToolPreflightInput,
) -> Result<ToolPreflightReport, ToolPreflightError> {
    let parsed_options = parse_launch_options(&input.launch_options)?;

    use std::io::ErrorKind::{NotADirectory, NotFound};
    match input.tool_dir.metadata() {
        Ok(metadata) if metadata.is_dir() => {}
        // An unreadable directory is not proof that the selected tool is gone.
        Err(error) if !matches!(error.kind(), NotFound | NotADirectory) => {
            return Err(ToolPreflightError::EntryAccess);
        }
        _ => {
            return Err(ToolPreflightError::MissingToolDir {
                tool_name: input.tool_name.clone(),
                tool_dir: input.tool_dir.clone(),
            });
        }
    }

    let entry_binary = resolve_entry_binary(input)?;
    if !is_executable_file(&entry_binary) {
        return Err(ToolPreflightError::EntryNotExecutable {
            tool_name: input.tool_name.clone(),
            entry_path: entry_binary,
        });
    }

    if input.host_probe.is_linux && input.host_probe.host_arch == HostArch::X86_64
        && detect_binary_arch(&entry_binary) == BinaryArch::Arm64 {
        return Err(ToolPreflightError::ToolArchMismatch { entry_arch: BinaryArch::Arm64 });
    }
    let tool_arch = resolve_tool_arch(
        input.tool_arch,
        &input.tool_name,
        &input.tool_dir,
        &entry_binary,
    );

    // A failed header probe may select the default architecture for an
    // existing file, but a vanished game copy must not become a successful
    // preflight merely because the separately mounted runtime survives.
    if let Some(target) = &input.target_binary {
        match target.metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Err(error) if !matches!(error.kind(), NotFound | NotADirectory) => {
                return Err(ToolPreflightError::TargetAccess);
            }
            _ => return Err(ToolPreflightError::TargetUnavailable),
        }
    }

    let target_arch = input
        .target_binary
        .as_deref()
        .map(detect_binary_arch)
        .filter(|arch| *arch != BinaryArch::Unknown)
        .unwrap_or(input.target_arch);

    let mut warnings = Vec::new();
    let translation = check_translation_layer(
        &input.host_probe,
        &input.tool_name,
        tool_arch,
        target_arch,
        &mut warnings,
    )?;

    let mut base_command = vec![entry_binary.to_string_lossy().into_owned()];
    if let Some(target) = &input.target_binary {
        base_command.push(target.to_string_lossy().into_owned());
    }
    let resolved_command = parsed_options.substitute_command(&base_command);

    Ok(ToolPreflightReport {
        tool_name: input.tool_name.clone(),
        tool_dir: input.tool_dir.clone(),
        entry_binary,
        tool_arch,
        target_arch,
        translation,
        parsed_options,
        resolved_command,
        warnings,
    })
}

/// Safely parse user custom launch options:
/// - Preserves single-quoted and double-quoted paths/arguments (including spaces
///   and Windows backslashes inside double quotes).
/// - Extracts leading `KEY=VALUE` environment variable tokens (supporting quoted
///   values such as `WINEDLLOVERRIDES="dinput8=n,b"`).
/// - Splits wrapper tokens before `%command%` and game arguments after `%command%`.
/// - Rejects unclosed quotes and NUL bytes with actionable Chinese diagnostics.
pub fn parse_launch_options(raw: &str) -> Result<ParsedLaunchOptions, ToolPreflightError> {
    if raw.contains('\0') {
        return Err(ToolPreflightError::InvalidLaunchOptions {
            raw: raw.to_string(),
            reason: "启动选项包含非法的 NUL (\\0) 字符".to_string(),
        });
    }

    if raw.chars().any(|c| c.is_control() && c != '\t') {
        return Err(ToolPreflightError::InvalidLaunchOptions {
            raw: raw.to_string(),
            reason: "启动选项包含控制字符，请删除换行或其他不可见字符后重试".into(),
        });
    }
    let tokens = tokenize_launch_options(raw)?;
    if tokens.is_empty() {
        return Ok(ParsedLaunchOptions::default());
    }

    let cmd_pos = tokens
        .iter()
        .position(|t| !t.was_quoted && t.value.eq_ignore_ascii_case("%command%"));

    let mut env = Vec::new();
    let mut wrapper = Vec::new();
    let mut game_args = Vec::new();

    match cmd_pos {
        Some(pos) => {
            let mut idx = 0;
            while idx < pos {
                if let Some((k, v)) = tokens[idx].as_env_assignment() {
                    env.push((k, v));
                    idx += 1;
                } else {
                    break;
                }
            }
            for tok in &tokens[idx..pos] {
                wrapper.push(tok.value.clone());
            }
            for tok in &tokens[pos + 1..] {
                // Drop redundant unquoted %command% placeholders rather than forwarding them.
                if !tok.was_quoted && tok.value.eq_ignore_ascii_case("%command%") {
                    continue;
                }
                game_args.push(tok.value.clone());
            }
            Ok(ParsedLaunchOptions {
                env,
                wrapper,
                game_args,
                has_command_placeholder: true,
            })
        }
        None => {
            let mut idx = 0;
            while idx < tokens.len() {
                if let Some((k, v)) = tokens[idx].as_env_assignment() {
                    env.push((k, v));
                    idx += 1;
                } else {
                    break;
                }
            }
            for tok in &tokens[idx..] {
                game_args.push(tok.value.clone());
            }
            Ok(ParsedLaunchOptions {
                env,
                wrapper,
                game_args,
                has_command_placeholder: false,
            })
        }
    }
}

/// Inspect an ELF or PE binary header to determine its architecture.
pub fn detect_binary_arch(path: &Path) -> BinaryArch {
    // A probe reads metadata/headers only; do not open directories or devices.
    if !fs::metadata(path).is_ok_and(|meta| meta.is_file()) {
        return BinaryArch::Unknown;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return BinaryArch::Unknown;
    };

    let mut header = [0u8; 64];
    let Ok(n) = file.read(&mut header) else {
        return BinaryArch::Unknown;
    };

    // ELF binary: \x7fELF, e_machine at bytes 18..20 (little-endian on x86/arm64).
    if n >= 20 && &header[..4] == b"\x7fELF" {
        let (class, endian) = (header[4], header[5]);
        if !matches!(class, 1 | 2) || !matches!(endian, 1 | 2) {
            return BinaryArch::Unknown;
        }
        let is_big_endian = endian == 2;
        let machine = if is_big_endian {
            u16::from_be_bytes([header[18], header[19]])
        } else {
            u16::from_le_bytes([header[18], header[19]])
        };
        return match (class, machine) {
            (2, 0x00B7) => BinaryArch::Arm64,  // EM_AARCH64
            (2, 0x003E) => BinaryArch::X86_64, // EM_X86_64
            (1, 0x0003) => BinaryArch::X86,    // EM_386
            _ => BinaryArch::Unknown,
        };
    }

    // PE binary: MZ header -> e_lfanew at 60..64 -> PE\0\0 + COFF Machine at +4..+6.
    if n >= 64 && &header[..2] == b"MZ" {
        let pe_offset = u32::from_le_bytes([header[60], header[61], header[62], header[63]]) as u64;
        if pe_offset >= 64 && file.seek(SeekFrom::Start(pe_offset)).is_ok() {
            let mut pe_hdr = [0u8; 6];
            if file.read_exact(&mut pe_hdr).is_ok() && &pe_hdr[..4] == b"PE\0\0" {
                let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
                return match machine {
                    0x8664 => BinaryArch::X86_64, // IMAGE_FILE_MACHINE_AMD64
                    0x014c => BinaryArch::X86,    // IMAGE_FILE_MACHINE_I386
                    0xAA64 => BinaryArch::Arm64,  // IMAGE_FILE_MACHINE_ARM64
                    _ => BinaryArch::Unknown,
                };
            }
        }
    }

    BinaryArch::Unknown
}

fn explicit_entry(
    input: &ToolPreflightInput, candidate: PathBuf, file: std::io::Result<bool>,
) -> Result<PathBuf, ToolPreflightError> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match file {
        Ok(true) => Ok(candidate),
        Err(e) if !matches!(e.kind(), NotFound | NotADirectory) => Err(ToolPreflightError::EntryAccess),
        _ if candidate.file_name().is_some_and(|name| name == "_v2-entry-point") =>
            Err(ToolPreflightError::MissingRuntimeEntry),
        _ => Err(ToolPreflightError::MissingEntryBinary {
            tool_name: input.tool_name.clone(), tool_dir: input.tool_dir.clone(),
            expected_paths: vec![candidate],
        }),
    }
}

fn resolve_entry_binary(input: &ToolPreflightInput) -> Result<PathBuf, ToolPreflightError> {
    if let Some(explicit) = &input.entry_binary {
        let candidate = if explicit.is_absolute() {
            explicit.clone()
        } else {
            input.tool_dir.join(explicit)
        };
        let file = candidate.metadata().map(|metadata| metadata.is_file());
        return explicit_entry(input, candidate, file);
    }

    let mut checked = Vec::with_capacity(DEFAULT_ENTRY_CANDIDATES.len());
    for rel in DEFAULT_ENTRY_CANDIDATES {
        let candidate = input.tool_dir.join(rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        checked.push(candidate);
    }

    Err(ToolPreflightError::MissingEntryBinary {
        tool_name: input.tool_name.clone(),
        tool_dir: input.tool_dir.clone(),
        expected_paths: checked,
    })
}

fn resolve_tool_arch(
    declared: CompatToolArch,
    tool_name: &str,
    tool_dir: &Path,
    entry_binary: &Path,
) -> CompatToolArch {
    // A concrete machine header is stronger evidence than a marketing
    // name or a broad install-directory hint. Scripts still use layout hints.
    match detect_binary_arch(entry_binary) {
        BinaryArch::Arm64 => return CompatToolArch::Arm64Native,
        BinaryArch::X86 | BinaryArch::X86_64 => return CompatToolArch::X86,
        BinaryArch::Unknown => {}
    }
    if declared != CompatToolArch::Auto {
        return declared;
    }

    let lower = tool_name.to_ascii_lowercase();
    let looks_arm64 = lower.contains("arm64")
        || lower.contains("aarch64")
        || tool_dir.join("files/bin-arm64/wine").is_file()
        || tool_dir.join("files/lib/wine/aarch64-unix").is_dir();

    if looks_arm64 {
        CompatToolArch::Arm64Native
    } else {
        CompatToolArch::X86
    }
}

fn check_translation_layer(
    probe: &HostTranslationProbe,
    tool_name: &str,
    tool_arch: CompatToolArch,
    target_arch: BinaryArch,
    warnings: &mut Vec<String>,
) -> Result<TranslationStatus, ToolPreflightError> {
    if !(probe.is_linux && probe.host_arch == HostArch::Aarch64) {
        return Ok(TranslationStatus::NotRequired);
    }

    if tool_arch == CompatToolArch::Arm64Native {
        return Ok(TranslationStatus::Arm64NativeTool);
    }

    let needs_x86_translation = tool_arch == CompatToolArch::X86 || target_arch.is_x86_family();
    if !needs_x86_translation {
        return Ok(TranslationStatus::NotRequired);
    }

    let binfmt_check = inspect_binfmt_misc(&probe.binfmt_misc_dir, target_arch);
    let fex_binary = probe
        .fex_binary_paths
        .iter()
        .find(|p| is_executable_file(p))
        .cloned();

    match binfmt_check {
        BinfmtProbeResult::Ready { handler } => Ok(TranslationStatus::FexBinfmtReady { handler }),
        BinfmtProbeResult::Disabled => Err(ToolPreflightError::MissingArm64TranslationLayer {
            tool_name: tool_name.to_string(),
            target_arch,
            binfmt_status: "disabled".to_string(),
            detail: "内核 binfmt_misc 已处于禁用状态，无法自动调用 FEX 转译 x86/x86-64 程序"
                .to_string(),
        }),
        BinfmtProbeResult::MissingOrNoHandler {
            status_label,
            reason,
        } => {
            if let Some(fex_path) = fex_binary {
                warnings.push(format!(
                    "已检测到 FEX 可执行文件（{}），但 binfmt_misc 未注册或不可用（{}），\
                     若直接运行 x86 Proton 可能需要先启用 binfmt_misc。",
                    fex_path.display(),
                    reason
                ));
                return Ok(TranslationStatus::FexBinfmtReady {
                    handler: fex_path.to_string_lossy().into_owned(),
                });
            }

            Err(ToolPreflightError::MissingArm64TranslationLayer {
                tool_name: tool_name.to_string(),
                target_arch,
                binfmt_status: status_label,
                detail: format!("未找到可执行的 FEX 转译器，且 {}", reason),
            })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BinfmtProbeResult {
    Ready {
        handler: String,
    },
    Disabled,
    MissingOrNoHandler {
        status_label: String,
        reason: String,
    },
}

fn inspect_binfmt_misc(dir: &Path, target_arch: BinaryArch) -> BinfmtProbeResult {
    if !dir.is_dir() {
        return BinfmtProbeResult::MissingOrNoHandler {
            status_label: "未挂载".to_string(),
            reason: format!("binfmt_misc 目录不存在（{}）", dir.display()),
        };
    }

    let status_text = fs::read_to_string(dir.join("status"))
        .ok()
        .map(|s| s.trim().to_string());
    if status_text.as_deref() == Some("disabled") {
        return BinfmtProbeResult::Disabled;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return BinfmtProbeResult::MissingOrNoHandler {
            status_label: status_text.unwrap_or_else(|| "不可读".to_string()),
            reason: format!("无法读取 binfmt_misc 目录（{}）", dir.display()),
        };
    };

    let mut broken_handler: Option<String> = None;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "status" || name == "register" {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(parsed) = parse_binfmt_entry(&name, &content, target_arch) {
            if parsed.pinned || is_executable_file(Path::new(&parsed.interpreter)) {
                return BinfmtProbeResult::Ready {
                    handler: format!("binfmt_misc:{} ({})", name, parsed.interpreter),
                };
            }
            broken_handler = Some(format!(
                "已注册的 binfmt_misc 规则“{}”指向的转译器不可执行或不存在（{}）",
                name, parsed.interpreter
            ));
        }
    }

    let status_label = status_text.unwrap_or_else(|| "未知".to_string());
    let reason = broken_handler
        .unwrap_or_else(|| "binfmt_misc 中未找到已启用的 FEX/x86 转译规则".to_string());

    BinfmtProbeResult::MissingOrNoHandler {
        status_label,
        reason,
    }
}

struct ParsedBinfmtEntry {
    interpreter: String,
    pinned: bool,
}

fn parse_binfmt_entry(
    entry_name: &str,
    content: &str,
    target_arch: BinaryArch,
) -> Option<ParsedBinfmtEntry> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "enabled" {
        return None;
    }

    let mut interpreter: Option<&str> = None;
    let mut flags = "";
    let mut magic = "";

    for line in lines {
        if let Some(val) = line.strip_prefix("interpreter ") {
            interpreter = Some(val.trim());
        } else if let Some(val) = line.strip_prefix("flags:") {
            flags = val.trim();
        } else if let Some(val) = line.strip_prefix("magic ") {
            magic = val.trim();
        }
    }

    let interpreter = interpreter?.to_string();
    if interpreter.is_empty() {
        return None;
    }

    let name_lower = entry_name.to_ascii_lowercase();
    let interp_lower = interpreter.to_ascii_lowercase();
    let magic_lower = magic.to_ascii_lowercase();

    let matches_x86_64 = magic_lower.starts_with("7f454c4602") && magic_lower.contains("3e00");
    let matches_x86 = magic_lower.starts_with("7f454c4601") && magic_lower.contains("0300");

    let is_fex_or_translator = interp_lower.contains("fex")
        || name_lower.contains("fex")
        || interp_lower.contains("box64")
        || interp_lower.contains("box86")
        || interp_lower.contains("qemu-x86_64")
        || interp_lower.contains("qemu-i386");

    let is_64bit_only = matches_x86_64
        || name_lower.contains("x86_64")
        || name_lower.contains("x86-64")
        || name_lower.contains("x64")
        || interp_lower.contains("x86_64")
        || interp_lower.contains("box64");
    let is_32bit_only = matches_x86
        || name_lower.contains("i386")
        || name_lower.contains("i686")
        || interp_lower.contains("i386")
        || interp_lower.contains("box86");

    let arch_compatible = match target_arch {
        BinaryArch::X86_64 => is_64bit_only || (is_fex_or_translator && !is_32bit_only),
        BinaryArch::X86 => {
            !is_64bit_only && (is_32bit_only || name_lower.contains("x86") || is_fex_or_translator)
        }
        BinaryArch::Arm64 | BinaryArch::Unknown => {
            is_64bit_only || is_32bit_only || is_fex_or_translator
        }
    };

    if !arch_compatible {
        return None;
    }

    Some(ParsedBinfmtEntry {
        interpreter,
        pinned: flags.contains('F'),
    })
}

/// Check whether `path` is a regular file with execute permission.
///
/// On Unix, inspects POSIX execute bits (`mode & 0o111 != 0`).
/// On non-Unix (Windows), verifies the file is a regular non-empty file with an
/// executable extension or recognized executable magic (`#!`, `\x7fELF`, `MZ`).
fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }

    #[cfg(not(unix))]
    {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext = ext.to_ascii_lowercase();
            if matches!(ext.as_str(), "exe" | "bat" | "cmd" | "com" | "sh" | "py") {
                return true;
            }
        }
        let Ok(mut f) = fs::File::open(path) else {
            return false;
        };
        let mut magic = [0u8; 4];
        let Ok(n) = f.read(&mut magic) else {
            return false;
        };
        (n >= 2 && (&magic[..2] == b"#!" || &magic[..2] == b"MZ"))
            || (n >= 4 && &magic[..4] == b"\x7fELF")
    }
}

#[derive(Debug, Clone)]
struct ParsedToken {
    value: String,
    /// True if any quote character appeared in this token.
    was_quoted: bool,
    /// Byte index in `value` of the first `=` that appeared outside quotes.
    unquoted_eq_pos: Option<usize>,
}

impl ParsedToken {
    fn as_env_assignment(&self) -> Option<(String, String)> {
        let eq = self.unquoted_eq_pos?;
        let key = &self.value[..eq];
        if !is_valid_env_key(key) {
            return None;
        }
        let val = &self.value[eq + 1..];
        Some((key.to_string(), val.to_string()))
    }
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn tokenize_launch_options(raw: &str) -> Result<Vec<ParsedToken>, ToolPreflightError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut was_quoted = false;
    let mut unquoted_eq_pos: Option<usize> = None;
    let mut quote: Option<char> = None;

    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    // Only escape `\"` and `\\` inside double quotes so Windows paths
                    // like `"C:\Program Files\Game"` remain intact.
                    match chars.peek().copied() {
                        Some('"') => {
                            chars.next();
                            cur.push('"');
                        }
                        Some('\\') => {
                            chars.next();
                            cur.push('\\');
                        }
                        _ => cur.push('\\'),
                    }
                } else {
                    cur.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_token = true;
                    was_quoted = true;
                }
                ch if ch.is_whitespace() => {
                    if in_token {
                        tokens.push(ParsedToken {
                            value: std::mem::take(&mut cur),
                            was_quoted,
                            unquoted_eq_pos,
                        });
                        in_token = false;
                        was_quoted = false;
                        unquoted_eq_pos = None;
                    }
                }
                '\\' => {
                    in_token = true;
                    if let Some(next) = chars.peek().copied() {
                        if next.is_whitespace() || next == '"' || next == '\'' || next == '\\' {
                            chars.next();
                            cur.push(next);
                        } else {
                            cur.push('\\');
                        }
                    } else {
                        cur.push('\\');
                    }
                }
                '=' => {
                    if unquoted_eq_pos.is_none() {
                        unquoted_eq_pos = Some(cur.len());
                    }
                    cur.push('=');
                    in_token = true;
                }
                other => {
                    cur.push(other);
                    in_token = true;
                }
            },
        }
    }

    if let Some(q) = quote {
        return Err(ToolPreflightError::InvalidLaunchOptions {
            raw: raw.to_string(),
            reason: format!("存在未闭合的引号（{}）", q),
        });
    }

    if in_token {
        tokens.push(ParsedToken {
            value: cur,
            was_quoted,
            unquoted_eq_pos,
        });
    }

    Ok(tokens)
}

#[cfg(test)]
#[test]
fn m46z_tool_root_metadata_error_does_not_offer_missing_tool_reset() {
    let path = std::env::temp_dir().join("unreadable\0tool");
    let error = fs::metadata(&path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let input = ToolPreflightInput::new("Compatibility tool", path);
    let denied = validate_compat_tool_launch(&input).unwrap_err();
    assert_eq!(denied, ToolPreflightError::EntryAccess);
    assert!(missing_compat_tool_name(&denied.ui_message()).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_file(path: &Path, content: &[u8], executable: bool) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, content).expect("write test file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode))
                .expect("set test file permissions");
        }
        #[cfg(not(unix))]
        let _ = executable;
    }

    fn x86_64_host_probe() -> HostTranslationProbe {
        HostTranslationProbe {
            host_arch: HostArch::X86_64,
            is_linux: true,
            fex_binary_paths: Vec::new(),
            binfmt_misc_dir: PathBuf::from("/nonexistent/binfmt_misc"),
        }
    }

    fn fake_elf(machine: u16) -> Vec<u8> {
        let mut buf = vec![0u8; 64];
        buf[..4].copy_from_slice(b"\x7fELF");
        buf[4] = if machine == 0x0003 { 1 } else { 2 }; // 32/64-bit class
        buf[5] = 1; // little-endian
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf
    }

    fn fake_pe(machine: u16) -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        buf[..2].copy_from_slice(b"MZ");
        buf[60..64].copy_from_slice(&64u32.to_le_bytes());
        buf[64..68].copy_from_slice(b"PE\0\0");
        buf[68..70].copy_from_slice(&machine.to_le_bytes());
        buf
    }

    #[test]
    fn valid_proton_tool_passes_preflight() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton - Experimental");
        let proton_script = tool_dir.join("proton");
        create_file(&proton_script, b"#!/usr/bin/env python3\n", true);

        let game_exe = tmp.path().join("game.exe");
        create_file(&game_exe, &fake_pe(0x8664), false);

        let mut input = ToolPreflightInput::new("Proton - Experimental", &tool_dir);
        input.target_binary = Some(game_exe.clone());
        input.launch_options =
            r#"PROTON_LOG=1 WINEDLLOVERRIDES="dinput8=n,b" %command% -windowed"#.to_string();
        input.host_probe = x86_64_host_probe();

        let report = validate_compat_tool_launch(&input).expect("preflight should pass");
        assert_eq!(report.entry_binary, proton_script);
        assert_eq!(report.tool_arch, CompatToolArch::X86);
        assert_eq!(report.target_arch, BinaryArch::X86_64);
        assert_eq!(report.translation, TranslationStatus::NotRequired);
        assert_eq!(
            report.parsed_options.env,
            vec![
                ("PROTON_LOG".to_string(), "1".to_string()),
                ("WINEDLLOVERRIDES".to_string(), "dinput8=n,b".to_string()),
            ]
        );
        assert_eq!(
            report.resolved_command,
            vec![
                proton_script.to_string_lossy().into_owned(),
                game_exe.to_string_lossy().into_owned(),
                "-windowed".to_string(),
            ]
        );
    }

    #[test]
    fn valid_wine_tool_resolves_nested_entry_binary() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Wine-Custom");
        let wine_bin = tool_dir.join("files/bin/wine");
        create_file(&wine_bin, &fake_elf(0x003E), true);

        let mut input = ToolPreflightInput::new("Wine-Custom", &tool_dir);
        input.host_probe = x86_64_host_probe();

        let report = validate_compat_tool_launch(&input).expect("nested wine should pass");
        assert_eq!(report.entry_binary, wine_bin);
        assert_eq!(report.tool_arch, CompatToolArch::X86);
    }

    #[test]
    fn missing_tool_dir_returns_actionable_zh_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_dir = tmp.path().join("DoesNotExist");

        let mut input = ToolPreflightInput::new("GE-Proton10-34", &missing_dir);
        input.host_probe = x86_64_host_probe();

        let err = validate_compat_tool_launch(&input).expect_err("missing dir must fail");
        assert_eq!(err.code(), "G05.03_TOOL_DIR_MISSING");
        assert!(matches!(err, ToolPreflightError::MissingToolDir { .. }));
        let msg = err.diagnostic_zh();
        assert!(msg.contains("GE-Proton10-34"));
        assert!(msg.contains("目录不存在"));
        assert!(msg.contains("config.vdf"));
    }

    #[test]
    fn explicit_runtime_absence_does_not_blame_proton_or_guess_offline_status() {
        use std::io::{Error, ErrorKind};
        let input = ToolPreflightInput::new("GE", "fixture");
        let runtime = PathBuf::from("fixtures/runtime/_v2-entry-point");
        let missing = explicit_entry(&input, runtime.clone(), Err(Error::from(ErrorKind::NotFound))).unwrap_err();
        assert_eq!(missing.code(), "G05.03_RUNTIME_ENTRY_MISSING");
        assert!(missing.ui_message().contains("Steam Linux Runtime"));
        assert!(missing.diagnostic_zh().contains("离线首次启动"));
        assert!(missing_compat_tool_name(&missing.ui_message()).is_none());
        assert_eq!(explicit_entry(&input, runtime.clone(), Ok(false)).unwrap_err(), missing);
        assert_eq!(explicit_entry(&input, runtime.clone(), Ok(true)).unwrap(), runtime);
        let access = explicit_entry(&input, runtime, Err(Error::from(ErrorKind::PermissionDenied))).unwrap_err();
        assert_eq!(access, ToolPreflightError::EntryAccess);
        assert!(!access.ui_message().contains("missing"));
        let script = explicit_entry(&input, "proton".into(), Ok(false)).unwrap_err();
        assert_eq!(missing_compat_tool_name(&script.ui_message()), Some("GE"));
    }

    #[test]
    fn missing_entry_binary_returns_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("EmptyProton");
        fs::create_dir_all(&tool_dir).expect("create empty tool dir");

        let mut input = ToolPreflightInput::new("EmptyProton", &tool_dir);
        input.host_probe = x86_64_host_probe();

        let err = validate_compat_tool_launch(&input).expect_err("missing entry must fail");
        assert_eq!(err.code(), "G05.03_ENTRY_MISSING");
        assert!(matches!(err, ToolPreflightError::MissingEntryBinary { .. }));
        assert!(err.diagnostic_zh().contains("缺少启动入口文件"));
    }

    #[test]
    fn non_executable_entry_returns_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("BrokenPermsProton");
        let proton_script = tool_dir.join("proton");
        // Plain text without shebang and mode 0o644 on Unix -> non-executable on all platforms.
        create_file(&proton_script, b"not executable content", false);

        let mut input = ToolPreflightInput::new("BrokenPermsProton", &tool_dir);
        input.host_probe = x86_64_host_probe();

        let err = validate_compat_tool_launch(&input).expect_err("non-executable must fail");
        assert_eq!(err.code(), "G05.03_ENTRY_NOT_EXECUTABLE");
        assert!(matches!(err, ToolPreflightError::EntryNotExecutable { .. }));
        let msg = err.diagnostic_zh();
        assert!(msg.contains("不可执行"));
        assert!(msg.contains("chmod +x"));
    }

    #[test]
    fn parse_launch_options_handles_env_wrapper_command_and_quoted_paths() {
        let raw = r#"MANGOHUD=1 WINEDLLOVERRIDES="dinput8=n,b" DXVK_HUD='fps,frametimes' gamemoderun --nice %command% --config "C:\Program Files\My Game\cfg.ini" '--save-dir=/home/deck/My Saves'"#;
        let parsed = parse_launch_options(raw).expect("valid launch options");

        assert!(parsed.has_command_placeholder);
        assert_eq!(
            parsed.env,
            vec![
                ("MANGOHUD".to_string(), "1".to_string()),
                ("WINEDLLOVERRIDES".to_string(), "dinput8=n,b".to_string()),
                ("DXVK_HUD".to_string(), "fps,frametimes".to_string()),
            ]
        );
        assert_eq!(
            parsed.wrapper,
            vec!["gamemoderun".to_string(), "--nice".to_string()]
        );
        assert_eq!(
            parsed.game_args,
            vec![
                "--config".to_string(),
                r"C:\Program Files\My Game\cfg.ini".to_string(),
                "--save-dir=/home/deck/My Saves".to_string(),
            ]
        );

        let base = vec!["/opt/proton/proton".to_string(), "run".to_string()];
        let argv = parsed.substitute_command(&base);
        assert_eq!(
            argv,
            vec![
                "gamemoderun",
                "--nice",
                "/opt/proton/proton",
                "run",
                "--config",
                r"C:\Program Files\My Game\cfg.ini",
                "--save-dir=/home/deck/My Saves",
            ]
        );
    }

    #[test]
    fn parse_launch_options_without_command_placeholder_extracts_leading_env() {
        let raw = r#"PROTON_NO_ESYNC=1 -fullscreen "Quoted Path/Arg" "LITERAL=NOT_ENV""#;
        let parsed = parse_launch_options(raw).expect("valid options without %command%");

        assert!(!parsed.has_command_placeholder);
        assert_eq!(
            parsed.env,
            vec![("PROTON_NO_ESYNC".to_string(), "1".to_string())]
        );
        assert!(parsed.wrapper.is_empty());
        assert_eq!(
            parsed.game_args,
            vec![
                "-fullscreen".to_string(),
                "Quoted Path/Arg".to_string(),
                "LITERAL=NOT_ENV".to_string(),
            ]
        );
    }

    #[test]
    fn parse_launch_options_rejects_unclosed_quote_and_nul() {
        let err = parse_launch_options(r#"PROTON_LOG=1 %command% "unclosed path"#)
            .expect_err("unclosed quote must fail");
        assert_eq!(err.code(), "G05.03_INVALID_LAUNCH_OPTIONS");
        assert!(err.diagnostic_zh().contains("未闭合的引号"));

        let err = parse_launch_options("PROTON_LOG=1\0%command%")
            .expect_err("NUL byte must fail");
        assert_eq!(err.code(), "G05.03_INVALID_LAUNCH_OPTIONS");
        assert!(err.diagnostic_zh().contains("NUL"));
    }

    #[test]
    fn arm64_fex_preflight_fails_when_fex_and_binfmt_missing() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton-x86");
        create_file(&tool_dir.join("proton"), b"#!/usr/bin/env python3\n", true);

        let missing_binfmt = tmp.path().join("no_binfmt");
        let missing_fex = tmp.path().join("no_fex");

        let mut input = ToolPreflightInput::new("Proton 10.0", &tool_dir);
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = HostTranslationProbe::for_arm64_linux(vec![missing_fex], missing_binfmt);

        let err = validate_compat_tool_launch(&input)
            .expect_err("ARM64 without FEX/binfmt must fail");
        assert_eq!(err.code(), "G05.04_ARM64_TRANSLATION_MISSING");
        assert!(matches!(
            err,
            ToolPreflightError::MissingArm64TranslationLayer { .. }
        ));
        let msg = err.diagnostic_zh();
        assert!(msg.contains("ARM64 Linux"));
        assert!(msg.contains("FEX"));
        assert!(msg.contains("binfmt_misc"));
        assert!(msg.contains("config.vdf"));
    }

    #[test]
    fn arm64_fex_preflight_fails_when_binfmt_disabled() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton-x86");
        create_file(&tool_dir.join("proton"), b"#!/usr/bin/env python3\n", true);

        let binfmt_dir = tmp.path().join("binfmt_misc");
        create_file(&binfmt_dir.join("status"), b"disabled\n", false);

        let fex_bin = tmp.path().join("FEXInterpreter");
        create_file(&fex_bin, &fake_elf(0x00B7), true);

        let mut input = ToolPreflightInput::new("Proton 10.0", &tool_dir);
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = HostTranslationProbe::for_arm64_linux(vec![fex_bin], binfmt_dir);

        let err = validate_compat_tool_launch(&input)
            .expect_err("disabled binfmt_misc must fail");
        assert!(matches!(
            err,
            ToolPreflightError::MissingArm64TranslationLayer {
                ref binfmt_status,
                ..
            } if binfmt_status == "disabled"
        ));
        assert!(err.diagnostic_zh().contains("禁用状态"));
    }

    #[test]
    fn arm64_fex_preflight_passes_with_enabled_binfmt_fex_handler() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton-x86");
        create_file(&tool_dir.join("proton"), b"#!/usr/bin/env python3\n", true);

        let binfmt_dir = tmp.path().join("binfmt_misc");
        create_file(&binfmt_dir.join("status"), b"enabled\n", false);
        create_file(
            &binfmt_dir.join("FEX-x86_64"),
            b"enabled\ninterpreter /usr/bin/FEXInterpreter\nflags: OCF\noffset 0\nmagic 7f454c4602010100000000000000000002003e00\n",
            false,
        );

        let mut input = ToolPreflightInput::new("Proton 10.0", &tool_dir);
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = HostTranslationProbe::for_arm64_linux(Vec::new(), binfmt_dir);

        let report = validate_compat_tool_launch(&input)
            .expect("pinned FEX binfmt_misc handler should pass");
        assert!(matches!(
            report.translation,
            TranslationStatus::FexBinfmtReady { ref handler }
                if handler.contains("FEX-x86_64")
        ));
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn arm64_fex_preflight_passes_with_fex_binary_when_binfmt_unregistered() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton-x86");
        create_file(&tool_dir.join("proton"), b"#!/usr/bin/env python3\n", true);

        let binfmt_dir = tmp.path().join("binfmt_misc");
        create_file(&binfmt_dir.join("status"), b"enabled\n", false);

        let fex_bin = tmp.path().join("FEXInterpreter");
        create_file(&fex_bin, &fake_elf(0x00B7), true);

        let mut input = ToolPreflightInput::new("Proton 10.0", &tool_dir);
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = HostTranslationProbe::for_arm64_linux(vec![fex_bin.clone()], binfmt_dir);

        let report = validate_compat_tool_launch(&input)
            .expect("executable FEX binary fallback should pass");
        assert_eq!(
            report.translation,
            TranslationStatus::FexBinfmtReady {
                handler: fex_bin.to_string_lossy().into_owned(),
            }
        );
        assert!(!report.warnings.is_empty());
    }

    #[test]
    fn arm64_native_proton_passes_without_fex() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let tool_dir = tmp.path().join("Proton-11-ARM64");
        create_file(&tool_dir.join("proton"), b"#!/usr/bin/env python3\n", true);
        create_file(
            &tool_dir.join("files/bin-arm64/wine"),
            &fake_elf(0x00B7),
            true,
        );

        let mut input = ToolPreflightInput::new("Proton 11.0 (ARM64)", &tool_dir);
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = HostTranslationProbe::for_arm64_linux(
            Vec::new(),
            tmp.path().join("missing_binfmt"),
        );

        let report = validate_compat_tool_launch(&input)
            .expect("ARM64-native Proton should not require host FEX");
        assert_eq!(report.tool_arch, CompatToolArch::Arm64Native);
        assert_eq!(report.translation, TranslationStatus::Arm64NativeTool);
    }

    #[test]
    fn concrete_tool_arch_beats_label_and_produces_local_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let tool_dir = tmp.path().join("ARM64 Custom");
        let entry = tool_dir.join("proton");
        create_file(&entry, &fake_elf(0x003e), true);
        assert_eq!(resolve_tool_arch(CompatToolArch::Auto, "ARM64", &tool_dir, &entry), CompatToolArch::X86);
        create_file(&entry, &fake_elf(0x00b7), true);
        let mut input = ToolPreflightInput::new("x86 Custom", &tool_dir);
        input.host_probe = x86_64_host_probe();
        let err = validate_compat_tool_launch(&input).unwrap_err();
        assert_eq!(err.code(), "G05.04_TOOL_ARCH_MISMATCH");
        assert!(err.ui_message().contains("x86-64"));
        assert!(missing_compat_tool_name(&err.ui_message()).is_none());
        assert!(!err.ui_message().contains("Steam"));
    }

    #[test]
    fn invalid_labels_do_not_turn_into_paths_or_commands_in_chinese_diagnostics() {
        let name = "Proton\u{202e}fake";
        assert!(missing_compat_tool_name(&format_missing_compat_tool(name)).is_none());
        let err = ToolPreflightError::EntryNotExecutable {
            tool_name: name.into(),
            entry_path: PathBuf::from("tool\nname/proton"),
        };
        let msg = err.diagnostic_zh();
        assert!(msg.contains("不可执行") && msg.contains("noexec"));
        assert!(!msg.contains(name) && !msg.contains("tool\nname") && !msg.contains("chmod +x \""));
        let missing = ToolPreflightError::MissingToolDir {
            tool_name: "GE".into(), tool_dir: PathBuf::from("card/GE"),
        };
        assert_eq!(missing_compat_tool_name(&missing.ui_message()), Some("GE"));
        assert!(missing.diagnostic_zh().contains("SD 卡") && missing.diagnostic_zh().contains("自动"));
    }

    #[test]
    fn preflight_options_and_unicode_labels_keep_distinct_actions() {
        let name = "測".repeat(120);
        assert_eq!(missing_compat_tool_name(&format_missing_compat_tool(&name)), Some(name.as_str()));
        for raw in ["TOKEN=private\n--arg", "--one\u{7f}two", "--key='private"] {
            let err = parse_launch_options(raw).unwrap_err();
            let diagnostic = err.ui_message();
            assert!(diagnostic.contains("launch options"));
            assert!(!diagnostic.contains("private"));
            assert!(missing_compat_tool_name(&diagnostic).is_none());
            assert!(!diagnostic.contains("Steam"));
        }
        assert!(parse_launch_options("--foo\tbar").is_ok());
    }

    #[test]
    fn contradictory_or_invalid_elf_ident_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image");
        for (class, data) in [(1, 1), (0, 1), (2, 0), (2, 3)] {
            let mut image = fake_elf(0x003e);
            image[4] = class;
            image[5] = data;
            create_file(&path, &image, false);
            assert_eq!(detect_binary_arch(&path), BinaryArch::Unknown);
        }
        assert_eq!(detect_binary_arch(dir.path()), BinaryArch::Unknown);
    }

    #[test]
    fn detect_binary_arch_identifies_elf_and_pe_architectures() {
        let tmp = tempfile::tempdir().expect("tempdir");

        let elf_arm64 = tmp.path().join("arm64.elf");
        create_file(&elf_arm64, &fake_elf(0x00B7), false);
        assert_eq!(detect_binary_arch(&elf_arm64), BinaryArch::Arm64);

        let elf_x64 = tmp.path().join("x64.elf");
        create_file(&elf_x64, &fake_elf(0x003E), false);
        assert_eq!(detect_binary_arch(&elf_x64), BinaryArch::X86_64);

        let elf_x86 = tmp.path().join("x86.elf");
        create_file(&elf_x86, &fake_elf(0x0003), false);
        assert_eq!(detect_binary_arch(&elf_x86), BinaryArch::X86);

        let pe_x64 = tmp.path().join("x64.exe");
        create_file(&pe_x64, &fake_pe(0x8664), false);
        assert_eq!(detect_binary_arch(&pe_x64), BinaryArch::X86_64);

        let pe_x86 = tmp.path().join("x86.exe");
        create_file(&pe_x86, &fake_pe(0x014c), false);
        assert_eq!(detect_binary_arch(&pe_x86), BinaryArch::X86);
    }

    #[test]
    fn missing_compat_tool_message_formats_and_parses_exact_name() {
        let err = ToolPreflightError::MissingToolDir {
            tool_name: "GE-Proton9-25".to_string(),
            tool_dir: PathBuf::from("/nonexistent/GE-Proton9-25"),
        };
        let msg = err.ui_message();
        assert_eq!(
            msg,
            "Selected compatibility tool 'GE-Proton9-25' is unavailable. Reset to Automatic or choose an installed tool."
        );
        assert_eq!(missing_compat_tool_name(&msg), Some("GE-Proton9-25"));

        let missing_entry = ToolPreflightError::MissingEntryBinary {
            tool_name: "Proton Experimental".to_string(),
            tool_dir: PathBuf::from("/tmp/proton"),
            expected_paths: vec![PathBuf::from("/tmp/proton/proton")],
        };
        assert_eq!(
            missing_compat_tool_name(&missing_entry.ui_message()),
            Some("Proton Experimental")
        );

        for bad in ["", "  ", "\u{2003}", "\t", "GE\nProton", "A\0B", "A\u{85}B"] {
            assert_eq!(missing_compat_tool_name(&format_missing_compat_tool(bad)), None);
        }
        for bad in ["/private/account/tool", "A\u{85}B", "nested\\tool", &"x".repeat(257)] {
            let safe = format_missing_compat_tool(bad);
            assert!(!safe.contains(bad));
            let forged = format!("{MISSING_COMPAT_TOOL_PREFIX}{bad}{MISSING_COMPAT_TOOL_SUFFIX}");
            assert_eq!(missing_compat_tool_name(&forged), None);
            assert_eq!(missing_compat_tool_name(&safe), None);
        }
        for good in ["GE-Proton", "Pi's 工具", " Experimental "] {
            assert_eq!(missing_compat_tool_name(&format_missing_compat_tool(good)), Some(good));
        }
        assert_eq!(missing_compat_tool_name("Unrelated error"), None);
        assert_eq!(missing_compat_tool_name(&format!("{msg} extra")), None);
    }


    #[test]
    fn m48j_failed_preflight_formats_useful_copy_without_private_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("m48-private-library");
        fs::create_dir_all(&root).unwrap();
        let probe = HostTranslationProbe::for_arm64_linux(
            Vec::new(),
            root.join("m48-private-binfmt"),
        );

        let mut input = ToolPreflightInput::new("Proton Fixture", root.join("m48-private-tool"));
        input.host_probe = probe.clone();
        let missing_dir = validate_compat_tool_launch(&input).unwrap_err();
        create_file(&input.tool_dir, b"not a directory", false);
        let wrong_type_dir = validate_compat_tool_launch(&input).unwrap_err();

        input.tool_dir = root.join("m48-private-installed");
        fs::create_dir_all(&input.tool_dir).unwrap();
        input.entry_binary = Some("m48-private-entry".into());
        let missing_file = validate_compat_tool_launch(&input).unwrap_err();
        let entry = input.tool_dir.join("m48-private-entry");
        create_file(&entry, b"not an executable", false);
        let non_executable = validate_compat_tool_launch(&input).unwrap_err();
        create_file(&entry, &fake_elf(0x003e), true);
        // Use actual failed probe text, including distinct values from each source.
        fs::create_dir_all(&probe.binfmt_misc_dir).unwrap();
        fs::write(probe.binfmt_misc_dir.join("status"), "m48-private-state").unwrap();
        fs::write(
            probe.binfmt_misc_dir.join("FEX-x86_64"),
            "enabled\ninterpreter /m48-private-interpreter/FEXInterpreter\n",
        ).unwrap();
        let translation = validate_compat_tool_launch(&input).unwrap_err();
        assert!(matches!(
            &translation, ToolPreflightError::MissingArm64TranslationLayer {
                binfmt_status, detail, ..
            } if binfmt_status.contains("m48-private-state")
                && detail.contains("m48-private-interpreter")
        ));

        create_file(&entry, &fake_elf(0x00b7), true);
        input.host_probe = x86_64_host_probe();
        let arch_mismatch = validate_compat_tool_launch(&input).unwrap_err();

        for (error, code, chinese, reset) in [
            (missing_dir, "G05.03_TOOL_DIR_MISSING", "目录不存在", Some("Proton Fixture")),
            (wrong_type_dir, "G05.03_TOOL_DIR_MISSING", "目录不存在", Some("Proton Fixture")),
            (missing_file, "G05.03_ENTRY_MISSING", "缺少启动入口文件", Some("Proton Fixture")),
            (non_executable, "G05.03_ENTRY_NOT_EXECUTABLE", "不可执行", None),
            (translation, "G05.04_ARM64_TRANSLATION_MISSING", "缺少 x86 转译", None),
            (arch_mismatch, "G05.04_TOOL_ARCH_MISMATCH", "x86-64 Linux", None),
        ] {
            assert_eq!(error.code(), code);
            assert!(error.diagnostic_zh().contains(chinese), "{code}");
            assert_eq!(missing_compat_tool_name(&error.ui_message()), reset);
            for rendered in [error.ui_message(), error.diagnostic_zh(), error.to_string()] {
                assert!(!rendered.contains("m48-private-"), "{code} exposed fixture data");
            }
        }
    }

    #[test]
    fn m48j_drive_relative_selector_never_becomes_a_rendered_label_or_reset() {
        for name in ["D:m48-private-drive", " q:m48-private-drive "] {
            let error = ToolPreflightError::MissingToolDir {
                tool_name: name.into(),
                tool_dir: "fixture".into(),
            };
            assert!(!error.ui_message().contains("m48-private-drive"));
            assert!(!error.to_string().contains("m48-private-drive"));
            let forged = format!("{MISSING_COMPAT_TOOL_PREFIX}{name}{MISSING_COMPAT_TOOL_SUFFIX}");
            assert_eq!(missing_compat_tool_name(&forged), None);
            assert_eq!(missing_compat_tool_name(&error.ui_message()), None);
        }

        let label = "Proton: 实验版";
        assert_eq!(missing_compat_tool_name(&format_missing_compat_tool(label)), Some(label));
    }

    #[test]
    fn architecture_labels_cover_all_variants_without_changing_chinese_diagnostics() {
        for (arch, en, zh) in [
            (BinaryArch::Arm64, "ARM64 (aarch64)", "ARM64 (aarch64)"),
            (BinaryArch::X86, "x86 (32-bit)", "x86 (32 位)"),
            (BinaryArch::X86_64, "x86-64 (64-bit)", "x86-64 (64 位)"),
            (BinaryArch::Unknown, "Unknown architecture", "未知架构"),
        ] {
            assert_eq!(arch.label(), en);
            assert_eq!(arch.label_zh(), zh);
        }
    }

    #[test]
    fn m54s_same_game_remount_rechecks_runtime_and_target_without_switching_tool() {
        let tmp = tempfile::tempdir().unwrap();
        let card = tmp.path().join("fixture-card");
        let unmounted = tmp.path().join("fixture-card-offline");
        let shared = tmp.path().join("fixture-runtime");
        let shared_offline = tmp.path().join("fixture-runtime-offline");
        let tool_dir = card.join("compat/GE");
        let script = tool_dir.join("proton");
        let runtime = shared.join("_v2-entry-point");
        let target = card.join("game/Game.exe");
        let vdf = tmp.path().join("config.vdf");
        create_file(&script, b"#!/bin/sh\n", true);
        create_file(&runtime, b"#!/bin/sh\n", true);
        create_file(&target, &fake_pe(0x8664), false);
        create_file(&vdf, b"fixture pinned GE, other game unchanged", false);

        // Same game, same explicitly selected tool/entry/launch options throughout.
        let mut input = ToolPreflightInput::new("GE Fixture", &tool_dir);
        input.entry_binary = Some(runtime.clone());
        input.target_binary = Some(target.clone());
        input.target_arch = BinaryArch::X86_64;
        input.host_probe = x86_64_host_probe();
        input.launch_options = "%command% --fixture".into();
        let check = || validate_compat_tool_launch(&input);
        let original = check().unwrap();
        assert_eq!(original.entry_binary, runtime);
        assert_eq!(original.target_arch, BinaryArch::X86_64);

        fs::rename(&card, &unmounted).unwrap();
        let missing_tool = check().unwrap_err();
        assert_eq!(missing_tool.code(), "G05.03_TOOL_DIR_MISSING");
        assert_eq!(missing_compat_tool_name(&missing_tool.ui_message()), Some("GE Fixture"));
        fs::rename(&unmounted, &card).unwrap();

        fs::rename(&shared, &shared_offline).unwrap();
        let missing_runtime = check().unwrap_err();
        assert_eq!(missing_runtime.code(), "G05.03_RUNTIME_ENTRY_MISSING");
        assert!(missing_runtime.ui_message().contains("Steam Linux Runtime"));
        assert_eq!(missing_compat_tool_name(&missing_runtime.ui_message()), None);
        fs::rename(&shared_offline, &shared).unwrap();

        // Tool and shared runtime survive; the game's directory did not remount.
        let game_offline = card.join("game-offline");
        fs::rename(target.parent().unwrap(), &game_offline).unwrap();
        let lost_target = check().expect_err("present runtime but removed target must not report successful preflight");
        assert_eq!(lost_target.code(), "G05.03_TARGET_UNAVAILABLE");
        assert!(lost_target.ui_message().contains("game executable"));
        assert!(lost_target.diagnostic_zh().contains("游戏库"));
        assert_eq!(missing_compat_tool_name(&lost_target.ui_message()), None);
        for msg in [lost_target.ui_message(), lost_target.diagnostic_zh(), lost_target.to_string()] {
            assert!(!msg.contains("fixture-card"), "private fixture path leaked");
        }

        // Reappearance as a directory is not evidence of a valid executable.
        fs::create_dir_all(&target).unwrap();
        assert_eq!(check().unwrap_err().code(), "G05.03_TARGET_UNAVAILABLE");
        fs::remove_dir(&target).unwrap();
        fs::remove_dir(target.parent().unwrap()).unwrap();
        fs::rename(&game_offline, target.parent().unwrap()).unwrap();

        let restored = check().unwrap();
        assert_eq!(restored, original);
        assert_eq!(fs::read(vdf).unwrap(), b"fixture pinned GE, other game unchanged");
    }

    #[test]
    fn m54s_target_access_and_unknown_arch_have_distinct_outcomes() {
        let tmp = tempfile::tempdir().unwrap();
        let tool_dir = tmp.path().join("GE");
        create_file(&tool_dir.join("proton"), b"#!/bin/sh\n", true);
        let target = tmp.path().join("game.opaque");
        create_file(&target, b"opaque existing file", false);
        let mut input = ToolPreflightInput::new("GE Fixture", &tool_dir);
        input.host_probe = x86_64_host_probe();
        input.target_arch = BinaryArch::X86;
        input.target_binary = Some(target);
        assert_eq!(validate_compat_tool_launch(&input).unwrap().target_arch, BinaryArch::X86);
        input.target_binary = None;
        assert_eq!(validate_compat_tool_launch(&input).unwrap().target_arch, BinaryArch::X86);

        let inaccessible = tmp.path().join("fixture-private\0game");
        assert_eq!(fs::metadata(&inaccessible).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        input.target_binary = Some(inaccessible);
        let err = validate_compat_tool_launch(&input)
            .expect_err("failed metadata probe cannot be a successful game executable");
        assert_eq!(err.code(), "G05.03_TARGET_ACCESS");
        assert!(err.ui_message().contains("permissions"));
        assert_eq!(missing_compat_tool_name(&err.ui_message()), None);
        assert!(!err.ui_message().contains("fixture-private"));
        assert!(!err.diagnostic_zh().contains("fixture-private"));
    }
}
