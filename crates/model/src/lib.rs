//! Plain data types shared by every crate. No I/O lives here, so extensions
//! can depend on it without pulling in networking.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type AppId = u32;
pub type SteamId = u64;
pub type GroupChatId = u64;
pub type ChatRoomId = u64;

/// Convert a 32-bit Steam account ID into a full 64-bit individual SteamID
/// (universe 1 = Public, type 1 = Individual, instance 1 = Desktop).
pub const fn account_to_steam_id(account_id: u32) -> SteamId {
    76561197960265728 + account_id as u64
}

/// Extract the 32-bit account ID from a 64-bit SteamID.
pub const fn steam_id_to_account(steam_id: SteamId) -> u32 {
    (steam_id & 0xFFFF_FFFF) as u32
}

/// A game installed in one of the local Steam library folders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledGame {
    pub app_id: AppId,
    pub name: String,
    pub install_dir: PathBuf,
    pub library: PathBuf,
    pub size_on_disk: u64,
    /// Unix seconds.
    pub last_updated: Option<u64>,
    /// Bytes downloaded by the last update (from Steam's appmanifest).
    #[serde(default)]
    pub last_update_bytes: Option<u64>,
    /// Unix seconds, from the account's localconfig.
    pub last_played: Option<u64>,
    /// Total minutes played, from the account's localconfig.
    pub playtime_minutes: Option<u64>,
    pub state: InstallState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallState {
    Installed,
    UpdateRequired,
    Downloading,
    Unknown,
}

impl InstallState {
    /// Decode the `StateFlags` bitfield from an app manifest.
    pub fn from_flags(flags: u64) -> Self {
        const FULLY_INSTALLED: u64 = 4;
        const UPDATE_REQUIRED: u64 = 2;
        const DOWNLOADING: u64 = 1 << 20;
        if flags & DOWNLOADING != 0 {
            Self::Downloading
        } else if flags & UPDATE_REQUIRED != 0 {
            Self::UpdateRequired
        } else if flags & FULLY_INSTALLED != 0 {
            Self::Installed
        } else {
            Self::Unknown
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Installed => "Installed",
            Self::UpdateRequired => "Update required",
            Self::Downloading => "Downloading",
            Self::Unknown => "Unknown state",
        }
    }
}

/// A Steam account that has logged in on this machine (from loginusers.vdf).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalAccount {
    pub steam_id: SteamId,
    pub account_name: String,
    pub persona_name: String,
    pub most_recent: bool,
    pub last_login: Option<u64>,
}

/// 32-bit account id used for `userdata/<id>` folders.
pub fn account_id(steam_id: SteamId) -> u32 {
    (steam_id & 0xFFFF_FFFF) as u32
}

/// Publisher-selected position for Steam library logo artwork.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LibraryLogoAnchor {
    BottomLeft,
    CenterTop,
    CenterCenter,
    CenterBottom,
}

/// An app the logged-in account owns, resolved through PICS.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OwnedApp {
    pub app_id: AppId,
    pub name: String,
    pub kind: String,
    pub launch: Vec<LaunchOption>,
    /// Icon hash for [`art::icon`].
    #[serde(default)]
    pub icon: Option<String>,
    /// For DLC: the game it belongs to.
    #[serde(default)]
    pub parent: Option<AppId>,
    /// Folder name under `steamapps/common`.
    #[serde(default)]
    pub install_dir: String,
    #[serde(default)]
    pub depots: Vec<DepotInfo>,
    /// Game language keys from PICS, including titles with no language-specific depots.
    #[serde(default)]
    pub supported_languages: Vec<String>,
    /// Explicit modern PICS refusals, not missing support metadata. Old cache
    /// rows without this field retain their previous unknown/depot fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_languages: Vec<String>,
    #[serde(default)]
    pub branches: Vec<Branch>,
    /// Steam Cloud settings, when the game uses it.
    #[serde(default)]
    pub cloud: Option<CloudConfig>,
    /// Has store art (a store page). Steam leaves DLC without it, like
    /// Dota 2's "Vulkan support", off the game's library page.
    #[serde(default)]
    pub store_assets: bool,
    /// Legacy single-path projection for older offline-cache readers.
    #[serde(default)]
    pub art: Vec<String>,
    /// App-info artwork paths tagged with their Steam language.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artwork: Vec<art::CatalogPath>,
    /// Steam's feature categories (1 multi-player, 2 single-player, 9 co-op,
    /// 22 achievements, 23 cloud, 28 full controller support, 30 workshop…).
    #[serde(default)]
    pub categories: Vec<u32>,
    /// Steam genre ids (1 Action, 2 Strategy, 3 RPG, 23 Indie…).
    #[serde(default)]
    pub genres: Vec<u32>,
    /// Steam Deck: 0 unknown, 1 unsupported, 2 playable, 3 verified.
    #[serde(default)]
    pub deck: u8,
    /// SteamOS compatibility (`common/steamos_compatibility/category`): 0 unknown, 1 unsupported, 2 compatible.
    #[serde(default)]
    pub steamos_compat: u8,
    /// The install script Steam runs on first launch, relative to the
    /// install folder (app info `extended/installscript`), when declared.
    #[serde(default)]
    pub install_script: Option<String>,
    /// Publisher artwork placement. Older caches retain the bottom-left fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo_anchor: Option<LibraryLogoAnchor>,
    /// Optional PICS metadata, plus account-specific package acquisition time.
    #[serde(default)]
    pub library_sort: LibrarySortMetadata,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct LibrarySortMetadata {
    pub release: Option<u64>,
    pub review_percent: Option<u8>,
    pub metacritic: Option<u8>,
    pub acquired: Option<u32>,
}

/// A game's Steam Cloud setup, from its app info (`ufs`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudConfig {
    /// Bytes allowed in the cloud.
    pub quota: u64,
    pub max_files: u32,
    /// Auto-Cloud: folders the game saves into by itself.
    pub save_files: Vec<SaveRule>,
    /// Cross-platform root remappings from `ufs.rootoverrides`.
    #[serde(default)]
    pub root_overrides: Vec<RootOverride>,
}

/// One Auto-Cloud rule: files matching `pattern` under `root`/`path`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveRule {
    /// Steam's root name, e.g. "WinMyDocuments" or "gameinstall".
    pub root: String,
    pub path: String,
    pub pattern: String,
    pub recursive: bool,
    /// Target OSes this rule applies to (lowercase, e.g. `["windows"]`, `["linux"]`, `["all"]`).
    /// Empty means all platforms.
    #[serde(default)]
    pub platforms: Vec<String>,
}

/// One path rewrite inside a Steam Cloud `ufs.rootoverrides` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathTransform {
    #[serde(default)]
    pub find: String,
    #[serde(default)]
    pub replace: String,
}

/// One cross-platform root remapping from `ufs.rootoverrides`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootOverride {
    /// Source root name (e.g. "WinMyDocuments").
    pub root: String,
    /// Target OS this override applies to (lowercase, e.g. "linux", "windows", "macos").
    pub os: String,
    /// Comparison operator (typically "="; empty treated as "=").
    #[serde(default)]
    pub os_compare: String,
    /// Replacement root name (e.g. "LinuxXdgDataHome").
    pub use_instead: String,
    /// Optional path prefix prepended after remapping the root.
    #[serde(default)]
    pub add_path: String,
    /// Ordered find/replace path transforms applied to the relative path.
    #[serde(default)]
    pub path_transforms: Vec<PathTransform>,
}

/// Local bytes for the tightest volume in the reviewed restore plan. This is
/// a point-in-time observation, never a reservation or the Steam Cloud quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreSpace {
    Unknown,
    Measured { required: u64, available: u64 },
}

impl RestoreSpace {
    pub fn insufficient(self) -> bool {
        matches!(self, Self::Measured { required, available } if required > available)
    }
}

/// Only the exact, live conflict report may display this observation.
#[derive(Debug, Clone)]
pub struct RestoreSpaceReceipt {
    app: AppId,
    review: std::sync::Weak<()>,
    value: RestoreSpace,
}

/// What a Steam Cloud sync did, or found.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudReport {
    pub app_id: AppId,
    pub downloaded: u32,
    pub uploaded: u32,
    pub up_to_date: u32,
    /// Files changed both here and in the cloud since the last sync.
    pub conflicts: Vec<CloudConflict>,
    /// Opaque live report identity. Cloning a displayed report retains this
    /// token; a serialized/cached report does not authorize a conflict choice.
    /// No hashes or paths in the receipt.
    #[serde(skip)]
    pub review: Option<std::sync::Arc<()>>,
    #[serde(skip)]
    pub restore_receipt: Option<RestoreSpaceReceipt>,
    #[serde(skip)]
    pub review_changed: bool,
    /// Files that couldn't be synced, with the reason.
    pub errors: Vec<(String, String)>,
    pub cloud_files: u32,
    pub cloud_bytes: u64,
    /// True when even one persisted entry in the provider listing lacked raw size.
    #[serde(default)]
    pub cloud_list_size_incomplete: bool,
    /// Whether the independent quota RPC supplied cloud_bytes, including zero.
    #[serde(default)]
    pub cloud_usage_reported_by_quota: bool,
    pub quota_bytes: u64,
    /// Unix seconds.
    pub finished: u64,
    /// Every file in the cloud, for the file list in Properties.
    #[serde(default)]
    pub files: Vec<CloudFile>,
}

impl CloudReport {
    pub fn bind_restore_space(&mut self, value: RestoreSpace) {
        self.restore_receipt = self.review.as_ref().map(|id| RestoreSpaceReceipt {
            app: self.app_id,
            review: std::sync::Arc::downgrade(id),
            value,
        });
    }

    pub fn restore_space(&self) -> Option<RestoreSpace> {
        let receipt = self.restore_receipt.as_ref()?;
        if receipt.app != self.app_id || self.app_id == 0
            || !std::sync::Arc::ptr_eq(&receipt.review.upgrade()?, self.review.as_ref()?)
        {
            return None;
        }
        Some(receipt.value)
    }
}

#[test]
fn cloud_restore_space_is_never_cached_or_transferred_between_reviews() {
    let mut report = CloudReport {
        app_id: 7,
        review: Some(std::sync::Arc::new(())),
        ..Default::default()
    };
    let full = RestoreSpace::Measured { required: 16, available: 0 };
    report.bind_restore_space(full);
    assert_eq!(report.restore_space(), Some(full));
    let serialized = serde_json::to_value(&report).unwrap();
    assert!(serialized.get("restore_receipt").is_none());
    let cached: CloudReport = serde_json::from_value(serialized).unwrap();
    assert!(cached.review.is_none() && cached.restore_space().is_none());
    let mut next = report.clone();
    next.review = Some(std::sync::Arc::new(()));
    assert_eq!(next.restore_space(), None);
    assert_eq!(report.restore_space(), Some(full));
}

/// One file in a game's Steam Cloud.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudFile {
    /// The name Steam stores it under (what a delete needs).
    pub raw: String,
    /// The same name, cleaned up for showing.
    pub name: String,
    /// Numeric metadata kept for existing comparisons and file actions.
    pub size: u64,
    /// Whether this exact remote object supplied a raw size, including zero.
    /// Older reports lack this proof and must not claim a complete total.
    #[serde(default)]
    pub size_reported: bool,
    /// Unix seconds.
    pub time: u64,
}

impl CloudFile {
    pub fn reported_size(&self) -> Option<u64> {
        self.size_reported.then_some(self.size)
    }

    /// Retain a legacy positive row value; a legacy zero might mean missing.
    /// Use reported_size() rather than this fallback to compute totals.
    pub fn size_for_display(&self) -> Option<u64> {
        (self.size_reported || self.size != 0).then_some(self.size)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloudConflict {
    /// The file's cloud name, e.g. "%WinMyDocuments%My Games/X/save1.sav".
    pub name: String,
    pub local_time: u64,
    pub cloud_time: u64,
    pub local_size: u64,
    pub cloud_size: u64,
}

/// One depot (content package) of an app, from PICS.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DepotInfo {
    pub id: u32,
    /// "windows", "macos", "linux" or empty for all.
    pub os: String,
    /// "64", "32" or empty.
    pub arch: String,
    /// Empty = all languages.
    pub language: String,
    /// Steam content realm (e.g. "steamglobal", "steamchina"), or empty for all.
    #[serde(default)]
    pub realm: String,
    pub low_violence: bool,
    pub dlc_app: Option<AppId>,
    /// Shared depot owned by another app (e.g. redistributables).
    pub shared_install: bool,
    /// (branch, manifest gid, size in bytes)
    pub manifests: Vec<(String, u64, u64)>,
}

impl DepotInfo {
    /// Whether this depot applies to the global Steam realm (not e.g. Steam China).
    pub fn is_global_realm(&self) -> bool {
        let realm = self.realm.trim();
        realm.is_empty() || realm.eq_ignore_ascii_case("steamglobal")
    }

    pub fn manifest(&self, branch: &str) -> Option<(u64, u64)> {
        self.manifests.iter().find(|m| m.0 == branch).or_else(|| self.manifests.iter().find(|m| m.0 == "public")).map(|m| (m.1, m.2))
    }
}

/// A version branch (Steam's "Betas").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Branch {
    pub name: String,
    pub description: String,
    pub build_id: u64,
    /// Unix seconds.
    pub updated: u64,
    pub password: bool,
}

/// A Steam Workshop item, as listed in the Workshop browser.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkshopEntry {
    pub id: u64,
    pub title: String,
    pub preview: Option<String>,
    pub description: String,
    pub size: u64,
    pub subscriptions: u64,
    pub favorited: u64,
    /// Unix seconds.
    pub updated: u64,
    pub votes_up: u32,
    pub votes_down: u32,
    pub tags: Vec<String>,
}

/// A game's own Workshop tag group, e.g. "Addon Type" or "Heroes".
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkshopTagCategory {
    pub name: String,
    /// Steam shows it as a dropdown: pick one.
    pub single: bool,
    /// (tag sent to Steam, name to show)
    pub tags: Vec<(String, String)>,
}

/// One line in the shopping cart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CartLine {
    pub line_item_id: u64,
    pub package_id: u32,
    /// Formatted price as Steam shows it.
    pub price: String,
    /// Friend's account id when bought as a gift.
    pub gift_to: Option<u32>,
    /// A gift (Steam's "This is a gift"), with or without a recipient yet.
    #[serde(default)]
    pub is_gift: bool,
}

/// Live state of one download, as shown on the Downloads page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadStatus {
    pub app_id: AppId,
    pub phase: DownloadPhase,
    pub downloaded: u64,
    pub download_total: u64,
    pub disk_done: u64,
    pub disk_total: u64,
    /// Bytes per second over the last few seconds.
    pub speed: u64,
    pub paused: bool,
    pub error: Option<String>,
    /// Bytes saved by reusing unchanged chunks.
    pub reused: u64,
    /// Not errors, but worth showing (e.g. skipped content).
    #[serde(default)]
    pub notes: Vec<String>,
    /// Where the game is going (exists as soon as files start arriving).
    #[serde(default)]
    pub install_dir: Option<PathBuf>,
    /// Bytes per second landing on disk (downloaded, reused or copied).
    #[serde(default)]
    pub disk_speed: u64,
}

impl DownloadStatus {
    /// (done, total) for the progress bar, like Steam: the bytes this
    /// download fetches (an update shows only the update, e.g. 0 / 6 GB).
    /// While existing files are checked or verified, the check's progress.
    pub fn shown(&self) -> (u64, u64) {
        if self.phase == DownloadPhase::Verifying || self.download_total == 0 {
            (self.disk_done.min(self.disk_total), self.disk_total)
        } else {
            (self.downloaded.min(self.download_total), self.download_total)
        }
    }

    pub fn fraction(&self) -> f32 {
        let (done, total) = self.shown();
        (done as f32 / total.max(1) as f32).clamp(0.0, 1.0)
    }

    pub fn verifying(&self) -> bool {
        self.phase == DownloadPhase::Verifying
    }

    /// What it's doing right now, in words (an English key for translation):
    /// downloading, writing to disk, checking files…, like Steam's status.
    pub fn activity(&self) -> &'static str {
        match self.phase {
            DownloadPhase::Done => "Done",
            DownloadPhase::Failed => "Failed",
            // Paused shows as paused whatever step it stopped at.
            _ if self.paused => "Paused",
            DownloadPhase::Queued | DownloadPhase::Preparing => "Preparing…",
            DownloadPhase::Checking => "Checking existing files…",
            DownloadPhase::Verifying => "Verifying files…",
            DownloadPhase::Finishing => "Finishing…",
            // More than ~50 KB/s over the network: downloading. Otherwise
            // data still landing on disk (reused chunks, buffered writes).
            _ if self.speed > 50_000 => "Downloading",
            _ if self.disk_speed > 0 => "Writing to disk",
            _ => "Waiting for content servers…",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DownloadPhase {
    #[default]
    Queued,
    Preparing,
    Checking,
    Downloading,
    Finishing,
    /// Checking an installed game's files (Verify integrity).
    Verifying,
    Done,
    Failed,
}

impl OwnedApp {
    pub fn is_dlc(&self) -> bool {
        self.kind == "dlc"
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchOption {
    pub executable: String,
    pub arguments: String,
    pub working_dir: String,
    pub description: String,
    /// Empty means any OS.
    pub os_list: String,
    /// Beta branch this launch option applies to (`config.betakey`). Empty means default/any branch.
    #[serde(default)]
    pub beta_key: String,
}

impl LaunchOption {
    pub fn runs_on_this_os(&self) -> bool {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        self.os_list.is_empty() || self.os_list.split(',').any(|o| o.trim() == os)
    }

    /// True if this launch option is valid for the installed beta branch.
    /// Unkeyed options match every branch; beta-keyed options only match that branch.
    pub fn matches_branch(&self, branch: &str) -> bool {
        self.beta_key.is_empty() || self.beta_key.eq_ignore_ascii_case(branch)
    }

    /// True if this launch option is specifically targeted at a non-public beta branch.
    pub fn is_beta_specific(&self, branch: &str) -> bool {
        !self.beta_key.is_empty() && !branch.eq_ignore_ascii_case("public") && self.beta_key.eq_ignore_ascii_case(branch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PersonaState {
    #[default]
    Offline,
    Online,
    Busy,
    Away,
    Snooze,
    LookingToTrade,
    LookingToPlay,
    Invisible,
}

impl PersonaState {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Online,
            2 => Self::Busy,
            3 => Self::Away,
            4 => Self::Snooze,
            5 => Self::LookingToTrade,
            6 => Self::LookingToPlay,
            7 => Self::Invisible,
            _ => Self::Offline,
        }
    }
    pub fn as_u32(self) -> u32 {
        self as u32
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Offline => "Offline",
            Self::Online => "Online",
            Self::Busy => "Busy",
            Self::Away => "Away",
            Self::Snooze => "Snooze",
            Self::LookingToTrade => "Looking to trade",
            Self::LookingToPlay => "Looking to play",
            Self::Invisible => "Invisible",
        }
    }
    /// States a user can pick for themselves.
    pub const SELECTABLE: [PersonaState; 4] =
        [Self::Online, Self::Away, Self::Busy, Self::Invisible];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Relationship {
    None,
    Blocked,
    RequestRecipient,
    Friend,
    RequestInitiator,
    Ignored,
    Other(u32),
}

impl Relationship {
    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::None,
            1 => Self::Blocked,
            2 => Self::RequestRecipient,
            3 => Self::Friend,
            4 => Self::RequestInitiator,
            5 => Self::Ignored,
            o => Self::Other(o),
        }
    }
}

/// Everything known about one user's public presence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Persona {
    pub steam_id: SteamId,
    pub name: String,
    pub state: PersonaState,
    pub game_app_id: Option<AppId>,
    pub game_name: Option<String>,
    /// The game's own status line, when it's plain text (e.g. "In a match").
    #[serde(default)]
    pub rich_status: Option<String>,
    /// Hex avatar hash; see [`art::avatar`].
    pub avatar_hash: Option<String>,
    pub last_logoff: Option<u64>,
    /// The game server they're on ("ip:port"), when the game reports one.
    #[serde(default)]
    pub server: Option<String>,
    /// The game lobby they're in.
    #[serde(default)]
    pub lobby: Option<u64>,
    /// How to join them: the game's own launch arguments (rich presence "connect").
    #[serde(default)]
    pub connect: Option<String>,
    /// They're broadcasting their game on Steam.
    #[serde(default)]
    pub broadcasting: bool,
    /// Your nickname for them (Steam syncs these).
    #[serde(default)]
    pub nickname: Option<String>,
}

impl Persona {
    /// Your nickname for them, else their name, else their SteamID.
    pub fn display_name(&self) -> String {
        match (&self.nickname, self.name.is_empty()) {
            (Some(n), _) if !n.is_empty() => n.clone(),
            (_, false) => self.name.clone(),
            _ => self.steam_id.to_string(),
        }
    }

    /// Launch arguments that join them in their game, if Steam says how.
    pub fn join_args(&self) -> Option<String> {
        if let Some(tokens) = self.connect.as_deref().and_then(|c| safe_connect_tokens(c).ok()).filter(|t| !t.is_empty()) {
            return Some(tokens.join(" "));
        }
        if let Some(s) = self.server.as_deref().map(str::trim).filter(|s| is_safe_host_port(s)) {
            return Some(format!("+connect {s}"));
        }
        self.lobby.map(|l| format!("+connect_lobby {l}"))
    }

    pub fn in_game(&self) -> bool {
        self.game_app_id.is_some() || self.game_name.is_some()
    }
}

/// Safe `host` / `host:port` / `[ipv6]:port` token for `+connect`.
pub fn is_safe_host_port(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && !s.starts_with(['-', '+'])
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'[' | b']' | b'-'))
}

fn is_u64_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u64>().is_ok()
}

fn is_safe_connect_password(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with(['-', '+'])
        && !s.to_ascii_lowercase().contains("%command%")
        && !s.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '\\'))
}

/// Validate an untrusted remote join/invite `connect` string into argv tokens.
/// Empty or whitespace-only strings return `Ok(Vec::new())`.
pub fn safe_connect_tokens(connect: &str) -> Result<Vec<String>, &'static str> {
    if connect.chars().any(char::is_control) {
        return Err("unsafe control characters in connect arguments");
    }
    let trimmed = connect.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    match tokens.as_slice() {
        ["+connect_lobby", id] if is_u64_digits(id) => Ok(vec!["+connect_lobby".into(), (*id).into()]),
        ["+invite", id] if is_u64_digits(id) => Ok(vec!["+invite".into(), (*id).into()]),
        ["+connect", addr] if is_safe_host_port(addr) => Ok(vec!["+connect".into(), (*addr).into()]),
        ["+connect", addr, "+password", pw] if is_safe_host_port(addr) && is_safe_connect_password(pw) => {
            Ok(vec!["+connect".into(), (*addr).into(), "+password".into(), (*pw).into()])
        }
        _ => Err("unsafe connect arguments"),
    }
}

/// Public profile details and equipped cosmetics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub steam_id: SteamId,
    /// Full URL of the profile background image.
    pub background: Option<String>,
    /// Full URL of the avatar frame (PNG).
    pub avatar_frame: Option<String>,
    pub real_name: String,
    pub summary: String,
    pub location: String,
    /// Unix seconds.
    pub member_since: Option<u64>,
    /// Who can see this profile's games, inventory and friends.
    pub visibility: Visibility,
    /// VAC bans on record (from the public profile).
    #[serde(default)]
    pub vac_banned: bool,
    /// Whether the background fills the window (Steam's "Full Screen")
    /// rather than showing at its own size.
    #[serde(default)]
    pub background_full: bool,
    /// An animated avatar from the Points Shop.
    #[serde(default)]
    pub animated_avatar: Option<String>,
    /// The mini profile's background image.
    #[serde(default)]
    pub mini_background: Option<String>,
    /// The profile's Steam theme ("Summer", "DarkMode"…; "" for the default).
    #[serde(default)]
    pub theme: String,
}

/// Steam community visibility of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Visibility {
    /// Not loaded yet.
    #[default]
    Unknown,
    Private,
    FriendsOnly,
    Public,
}

/// One item (or stack) in a Steam inventory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InventoryItem {
    pub asset_id: u64,
    pub class_id: u64,
    pub amount: u64,
    pub name: String,
    /// The item's type line, e.g. "Mil-Spec Grade Rifle" or "Trading Card".
    pub kind: String,
    /// Hex colors without '#', as Steam sends them.
    pub name_color: Option<String>,
    pub background: Option<String>,
    /// Image hash; see [`art::econ`].
    pub icon: String,
    pub icon_large: Option<String>,
    pub tradable: bool,
    pub marketable: bool,
    pub market_hash_name: String,
    /// Description lines (may contain simple HTML) and their color.
    pub description: Vec<(String, Option<String>)>,
    /// (category, tag, color)
    pub tags: Vec<(String, String, Option<String>)>,
    /// Links Steam attaches, e.g. "Inspect in Game..." (name, url).
    pub actions: Vec<(String, String)>,
    pub context_id: u64,
    /// Notes only the owner sees, e.g. "Tradable After Nov 14, 2026".
    pub owner_notes: Vec<String>,
    /// Days of trade / market hold after getting the item (0 = none).
    pub trade_hold_days: u32,
    pub market_hold_days: u32,
    /// Interchangeable items (cards, cases) that the market sells by count.
    pub commodity: bool,
    /// The game's own market fee (e.g. 0.10); Steam's is separate.
    pub market_fee: Option<f64>,
    /// A trading card: its game, and whether it's foil (for its card set).
    #[serde(default)]
    pub card_set: Option<(AppId, bool)>,
}

/// What an item sells for on the Community Market, in the wallet currency.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MarketPrice {
    /// Cheapest listing, as Steam formats it.
    pub lowest: Option<String>,
    pub median: Option<String>,
    /// Sold in the last 24 hours.
    pub volume: Option<u64>,
    /// In cents (what the buyer pays). From the order book, when loaded.
    pub lowest_sell: Option<u64>,
    pub highest_buy: Option<u64>,
    pub sell_count: Option<u64>,
    pub buy_count: Option<u64>,
    /// Fee rules for your wallet currency, when Steam sent them.
    pub fee_rules: Option<fees::Rules>,
    /// Steam currency code the cent values are in.
    pub currency: i32,
    /// Cheapest listings and highest buy orders: (price in cents, count).
    pub sell_ladder: Vec<(u64, u64)>,
    pub buy_ladder: Vec<(u64, u64)>,
    /// Daily median sale price: (unix time, price in currency units, sold).
    pub history: Vec<(u64, f64, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ListingStatus {
    #[default]
    Active,
    /// Waiting for confirmation in the Steam Mobile app (or email).
    NeedsConfirmation,
    OnHold,
}

/// One of your Community Market listings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MyListing {
    pub listing_id: u64,
    pub app_id: AppId,
    pub name: String,
    pub game: String,
    pub icon: String,
    pub name_color: Option<String>,
    /// Cents the buyer pays and you receive.
    pub buyer_pays: u64,
    pub you_receive: u64,
    pub currency: i32,
    pub amount: u64,
    /// Unix seconds.
    pub created: u64,
    pub status: ListingStatus,
    pub market_hash_name: String,
}

/// One of your buy orders.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuyOrder {
    pub order_id: u64,
    pub app_id: AppId,
    pub name: String,
    pub icon: String,
    pub price: u64,
    pub currency: i32,
    pub quantity: u64,
    pub remaining: u64,
    pub market_hash_name: String,
}

/// A Steam notification (the bell): gifts, items, comments, trade offers...
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Notification {
    pub id: u64,
    /// Steam's ESteamNotificationType (2 gift, 3 comment, 4 item, 5 friend
    /// invite, 8 wishlist, 9 trade offer, 11 support reply, ...).
    pub kind: i32,
    /// Unix seconds.
    pub time: u64,
    pub read: bool,
    /// Details Steam attached, when present.
    pub app_id: Option<AppId>,
    pub from: Option<SteamId>,
    pub text: Option<String>,
    /// New items: where the item is, and the game that dropped it.
    pub context_id: Option<u64>,
    pub asset_id: Option<u64>,
    pub source_app: Option<AppId>,
    /// Support replies: the request's reference code.
    pub ticket: Option<String>,
    /// The raw JSON Steam sent, for plugins and future types.
    pub data: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Notifications {
    pub items: Vec<Notification>,
    pub unread: u32,
    pub pending_gifts: u32,
    pub pending_friends: u32,
    /// Things waiting for confirmation in the Steam Mobile app.
    pub confirmations: u32,
}

/// Who can see a part of your profile: 1 only you, 2 friends, 3 everyone.
/// Comments: 0 friends, 1 everyone, 2 nobody.
/// Adapted from upstream SteamInRust PR #74 by madonchik123.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProfilePrivacy {
    pub profile: u8,
    pub inventory: u8,
    pub gifts: u8,
    pub games: u8,
    pub playtime: u8,
    pub friends: u8,
    pub comments: u8,
}

/// A profile item you own (background, frame...).
/// Adapted from upstream SteamInRust PR #74 / #101 by madonchik123.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileItemChoice {
    pub id: u64,
    pub name: String,
    pub image: String,
    pub app_id: AppId,
    /// The full-size picture (backgrounds), when there's one.
    #[serde(default)]
    pub large: String,
    /// Its video (MP4) for animated items.
    #[serde(default)]
    pub movie: String,
    /// The game (or Steam collection) it comes from.
    #[serde(default)]
    pub app_name: String,
}

/// The identity witnessed in an owned startup-movie category is distinct from
/// its optional media. Neither a poster nor a valid URL is ownership proof.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupMovieEntry {
    choice: ProfileItemChoice,
    mp4: Option<String>,
    webm: Option<String>,
}

impl StartupMovieEntry {
    pub fn from_owned(mut choice: ProfileItemChoice, mp4: &str, webm: &str) -> Option<Self> {
        if choice.id == 0 || choice.app_id == 0 { return None; }
        let mp4 = art::startup_movie_url(choice.app_id, mp4).filter(|url| url.ends_with(".mp4"));
        let webm = art::startup_movie_url(choice.app_id, webm).filter(|url| url.ends_with(".webm"));
        choice.movie = mp4.as_ref().or(webm.as_ref()).cloned().unwrap_or_default();
        choice.large = art::startup_movie_art_url(choice.app_id, &choice.large).unwrap_or_default();
        choice.image = art::startup_movie_art_url(choice.app_id, &choice.image)
            .unwrap_or_else(|| choice.large.clone());
        Some(Self { choice, mp4, webm })
    }
    pub fn choice(&self) -> &ProfileItemChoice { &self.choice }
    pub fn mp4(&self) -> Option<&str> { self.mp4.as_deref() }
    pub fn webm(&self) -> Option<&str> { self.webm.as_deref() }
    pub fn media_available(&self) -> bool { self.mp4.is_some() || self.webm.is_some() }
}

/// Nonpersistent, CM-only result. Empty is authoritative only when the
/// original category was empty; rejecting every malformed row is not empty.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupMovieInventory {
    entries: Vec<StartupMovieEntry>,
    choices: Vec<ProfileItemChoice>,
}
impl StartupMovieInventory {
    pub fn from_entries(entries: Vec<StartupMovieEntry>, raw_count: usize) -> Result<Self, StartupMovieFailure> {
        let mut seen = std::collections::HashSet::new();
        if entries.len() > raw_count
            || (raw_count != 0 && entries.is_empty())
            || entries.iter().any(|entry| !seen.insert(entry.choice.id))
        {
            return Err(StartupMovieFailure::InvalidInventory);
        }
        let choices = entries.iter().map(|entry| entry.choice.clone()).collect();
        Ok(Self { entries, choices })
    }
    pub fn entries(&self) -> &[StartupMovieEntry] { &self.entries }
    pub fn choices(&self) -> &[ProfileItemChoice] { &self.choices }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupMovieFailure {
    TransportChanged,
    Timeout,
    RequestFailed,
    InvalidInventory,
}

/// Actor-issued receipt ticket, tied to the original authenticated transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupMovieTicket {
    pub owner: SteamId,
    pub epoch: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartupMovieStatus {
    Pending,
    Ready(StartupMovieInventory),
    Failed(StartupMovieFailure),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartupMovieReceipt {
    pub ticket: StartupMovieTicket,
    pub status: StartupMovieStatus,
}

/// Shared wire identity from the public reward definition and the account's
/// owned profile item. Neither the catalog defid nor the inventory instance
/// ID can be substituted for the app-scoped community item type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointRewardCommunityKey {
    app_id: AppId,
    item_class: u32,
    item_type: u32,
}

impl PointRewardCommunityKey {
    pub fn new(app_id: AppId, item_class: u32, item_type: u32) -> Option<Self> {
        (app_id != 0 && item_class != 0 && item_type != 0).then_some(Self {
            app_id,
            item_class,
            item_type,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PointRewardReadback {
    #[default]
    Unknown,
    Owned,
    /// Exact item was in use in the same verified profile read.
    Equipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointRewardInventoryEntry {
    pub key: PointRewardCommunityKey,
    pub equipped: bool,
}

/// Your profile as Steam's Edit Profile pages show it.
/// Adapted from upstream SteamInRust PR #74 / #101 by madonchik123.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileEdit {
    pub persona_name: String,
    pub real_name: String,
    pub custom_url: String,
    pub summary: String,
    /// Location codes as Steam stores them (country "KZ", state, city id).
    pub country: String,
    pub state: String,
    pub city: String,
    /// "City, State, Country" as Steam names them.
    pub location_text: String,
    pub privacy: ProfilePrivacy,
    pub hide_awards: bool,
    pub theme: String,
    /// (theme id, title)
    pub themes: Vec<(String, String)>,
    pub backgrounds: Vec<ProfileItemChoice>,
    pub mini_backgrounds: Vec<ProfileItemChoice>,
    pub frames: Vec<ProfileItemChoice>,
    pub animated_avatars: Vec<ProfileItemChoice>,
    /// Full, validated startup movies returned by the signed-in owner's
    /// GetProfileItemsOwned response, never a catalog or equipped item.
    #[serde(default)]
    pub startup_movies: Vec<ProfileItemChoice>,
    /// Zero means no owned-list receipt (old data, failed lookup or demo).
    /// A matching nonzero owner can have no usable validated movie choices.
    #[serde(default)]
    pub startup_movies_owner: u64,
    /// Captured by the actor at request dispatch, not inferred from the
    /// consumer's current generation. Zero means no authenticated receipt.
    #[serde(default)]
    pub startup_movies_epoch: u64,
    /// In-memory proof from the same authenticated owned-list receipt; it
    /// must not survive persistence, demo construction or session retirement.
    #[serde(skip)]
    pub point_reward_inventory: Vec<PointRewardInventoryEntry>,
    /// Equipped item ids: background, mini profile background, frame,
    /// animated avatar (0 = none).
    pub equipped: [u64; 4],
    /// The equipped background fills the window (Steam's "Full Screen").
    #[serde(default)]
    pub background_full: bool,
    /// The featured badge (a community badge's id; 0 = none).
    #[serde(default)]
    pub favorite_badge: u32,
}

impl ProfileEdit {
    /// The UI must additionally require its current login generation, and
    /// validate the selected movie's URL again before opening the media.
    pub fn owned_startup_movies(&self, owner: u64) -> Option<&[ProfileItemChoice]> {
        (owner != 0 && self.startup_movies_owner == owner && self.startup_movies_epoch != 0)
            .then_some(self.startup_movies.as_slice())
    }

    /// A positive readback only. Missing/unsupported definitions, incomplete
    /// snapshots and absence in the list cannot prove "not owned" or ineligible.
    /// Callers also must require the active authenticated receipt in State.
    pub fn point_reward_readback(&self, key: PointRewardCommunityKey) -> PointRewardReadback {
        let mut status = PointRewardReadback::Unknown;
        for entry in &self.point_reward_inventory {
            if entry.key == key {
                if entry.equipped {
                    return PointRewardReadback::Equipped;
                }
                status = PointRewardReadback::Owned;
            }
        }
        status
    }
}

/// Which part of the profile a save was for.
/// Adapted from upstream SteamInRust PR #74 / #101 by madonchik123.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileSave {
    Info,
    Privacy,
    Avatar,
    Item,
    BackgroundFlags,
    Theme,
    Badge,
}

/// Profile comments shown per page.
pub const COMMENTS_PER_PAGE: u32 = 6;

/// Exact authenticated request for one rich profile page read. Never persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProfilePageRead {
    pub owner: SteamId,
    pub epoch: u64,
    pub subject: SteamId,
    pub sequence: u64,
}
impl ProfilePageRead {
    pub fn current(self, owner: SteamId, epoch: u64) -> bool {
        self.owner == owner && self.epoch == epoch
            && owner != 0 && epoch != 0 && self.subject != 0 && self.sequence != 0
    }
}


/// What Steam's profile page shows besides the showcases: the right column
/// (level, featured badge, status, badges, counts, groups, top friends) and
/// recent activity. Texts are in the language the page was asked in.

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfilePage {
    pub level: Option<u32>,
    pub featured_badge: Option<PageBadge>,
    /// "online", "in-game" or "offline".
    pub status: String,
    /// e.g. "Currently Offline".
    pub status_header: String,
    /// e.g. the game, or "Last Online 5 days ago".
    pub status_detail: String,
    /// The few badges Steam shows (newest first).
    pub badges: Vec<PageBadge>,
    /// The count links ("Badges 32", "Games 124"…), in Steam's order.
    pub counts: Vec<PageCount>,
    pub groups: Vec<PageGroup>,
    /// Steam's top friends (by level).
    pub friends: Vec<PageFriend>,
    /// e.g. "47.8 hours past 2 weeks".
    pub recent_playtime: String,
    pub recent: Vec<RecentGame>,
    /// The profile theme as the page's body class has it, without "Theme":
    /// "Summer", "Cosmic", "GameProfile"… ("" = Steam's default).
    #[serde(default)]
    pub theme: String,
    /// A game profile's own colors (`--gradient-right` → value), from the
    /// page's `body.GameProfileTheme { … }` rule.
    #[serde(default)]
    pub theme_vars: Vec<(String, String)>,
    /// The country flag next to the location (Steam's `countryflags/xx.gif`).
    #[serde(default)]
    pub country_flag: String,
    /// Steam's "You have <a>1 group</a> in common" (HTML, in the page's
    /// language) under Groups, and the same for friends; "" when none.
    #[serde(default)]
    pub groups_in_common: String,
    #[serde(default)]
    pub common_groups: Option<Result<Vec<UserGroup>, String>>,
    #[serde(default)]
    pub friends_in_common: String,
    #[serde(default)]
    pub mutual_friends: Option<Result<Vec<PageFriend>, String>>,
    /// The "Join Game" link under an in-game status (e.g.
    /// `steam://joinlobby/381210/<lobby>/<owner>`); "" when there's none.
    #[serde(default)]
    pub join_link: String,
    /// Completionist showcases as the page draws them, in page order.
    #[serde(default)]
    pub completionist: Vec<PageCompletionist>,
    /// Workshop showcases as the page draws them, in page order.
    #[serde(default)]
    pub workshop: Vec<PageWorkshop>,
    #[serde(default)]
    pub awards: Vec<PageAwards>,
    #[serde(default)]
    pub collectors: Vec<PageCollector>,
    #[serde(default)]
    pub guides: Vec<PageGuide>,
    #[serde(default)]
    pub showcase_items: Vec<(u64, String)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageGuide {
    pub id: u64,
    pub image: String,
    pub title: String,
    pub creator: String,
    pub app: String,
    pub app_icon: String,
    pub rating_icon: String,
    pub ratings: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageCollector {
    pub stats: Vec<PageStat>,
    pub games: Vec<AppId>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageAwards {
    pub items: Vec<(String, String, String)>,
    pub stats: Vec<PageStat>,
}

/// Steam's Completionist Showcase: game headers with their achievement
/// counts, and the stats row under them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageCompletionist {
    pub games: Vec<PageCompletedGame>,
    /// ("10", "Completed Games"), ("38%", "Avg. Game Completion Rate")…
    pub stats: Vec<PageStat>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageCompletedGame {
    pub app_id: AppId,
    /// The game's header picture (460×215).
    pub image: String,
    /// e.g. "49 Achievements".
    pub achievements: String,
    /// e.g. "10 RARE"; "" when none.
    pub rare: String,
    /// The profile's achievements page for this game.
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageStat {
    pub value: String,
    pub label: String,
    /// Where the stat links to; "" when it doesn't.
    pub url: String,
    pub tooltip: String,
}

/// Steam's Workshop Showcase: the owner's workshop header, their newest
/// items and the stats row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageWorkshop {
    /// e.g. "Another Duck's Workshop".
    pub title: String,
    pub url: String,
    pub avatar: Option<String>,
    pub items: Vec<PageWorkshopItem>,
    pub stats: Vec<PageStat>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageWorkshopItem {
    pub id: u64,
    pub app_id: AppId,
    /// The item's preview at its own shape.
    pub image: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageBadge {
    pub name: String,
    /// e.g. "Level 3 Necesse Badge" or "100 XP".
    pub detail: String,
    pub icon: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageCount {
    /// Which list: "badges", "games", "inventory", "screenshots", "videos",
    /// "workshop", "reviews", "guides", "artwork", "groups", "friends"…
    pub key: String,
    pub label: String,
    pub count: Option<u32>,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageGroup {
    pub name: String,
    pub url: String,
    pub avatar: Option<String>,
    /// e.g. "2 Members".
    pub members: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PageFriend {
    pub steam_id: SteamId,
    pub name: String,
    pub avatar: Option<String>,
    /// "online", "in-game" or "offline".
    pub status: String,
    /// e.g. ["In-Game", "Counter-Strike 2"] or ["Last Online 6 days ago"].
    pub lines: Vec<String>,
    pub level: u32,
}

/// A game in a profile's Recent Activity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecentGame {
    pub app_id: AppId,
    pub name: String,
    pub capsule: Option<String>,
    /// e.g. ["1,234 hrs on record", "last played on 25 Nov"].
    pub details: Vec<String>,
    /// e.g. "203 / 318 Achievements" ("" for games without them).
    pub achievements: String,
    /// e.g. "93 Rare".
    pub rare: String,
    /// Unlocked share, 0..1.
    pub progress: f32,
    /// (name, icon)
    pub icons: Vec<(String, String)>,
    /// e.g. "+198".
    pub more: String,
    /// e.g. "Screenshots 5".
    pub screenshots: String,
    /// The game's badge this profile earned, if any (e.g. "Clawing", "200 XP").
    #[serde(default)]
    pub badge: Option<PageBadge>,
    /// e.g. "Review 1", if this profile reviewed the game.
    #[serde(default)]
    pub review: String,
    #[serde(default)]
    pub review_url: String,
}

/// A name a profile used before, and when it changed (Steam's wording).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Alias {
    pub name: String,
    pub changed: String,
}

/// A showcase on a Steam profile, in the order its owner arranged them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Showcase {
    /// Steam's `EProfileCustomizationType`; see [`showcase`].
    pub kind: i32,
    /// Steam's `EProfileCustomizationStyle` (layout variant).
    pub style: i32,
    pub slots: Vec<ShowcaseSlot>,
    /// The Favorite Group showcase's group.
    pub group: Option<ShowcaseGroup>,
    /// Achievement progress for the games this showcase shows.
    pub games: Vec<ShowcaseGame>,
}

/// One filled slot of a showcase.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowcaseSlot {
    pub app_id: AppId,
    /// A screenshot, artwork, workshop item or guide.
    pub file: Option<ShowcaseFile>,
    /// An inventory item: asset and context id (in `app_id`'s inventory).
    pub asset_id: u64,
    pub context_id: u64,
    /// Custom text box title, or an achievement's API name.
    pub title: String,
    /// Custom text box body (BBCode).
    pub notes: String,
    pub account_id: u32,
    pub badge_id: u32,
    pub border_color: u32,
    /// The achievement this slot features (achievement showcases).
    pub achievement: Option<ShowcaseAchievement>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowcaseFile {
    pub id: u64,
    pub title: String,
    /// Picture to show (preview, or the screenshot itself).
    pub image: Option<String>,
    pub app_id: AppId,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowcaseAchievement {
    pub name: String,
    pub description: String,
    pub icon: String,
    /// Share of players who have it, 0-100.
    pub percent: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowcaseGroup {
    pub name: String,
    #[serde(default)]
    pub headline: String,
    pub url: String,
    pub avatar: Option<String>,
    pub members: u32,
    pub in_game: u32,
    pub online: u32,
    pub in_chat: u32,
}

/// A game's achievements as a profile shows them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShowcaseGame {
    pub app_id: AppId,
    pub unlocked: u32,
    pub total: u32,
    /// Unlocked achievements fewer than 10% of players have.
    pub rare: u32,
    /// Unlocked achievements, rarest first.
    pub recent: Vec<ShowcaseAchievement>,
}

/// Steam's `EProfileCustomizationType` values.
pub mod showcase {
    pub const RARE_ACHIEVEMENTS: i32 = 1;
    pub const GAME_COLLECTOR: i32 = 2;
    pub const ITEMS: i32 = 3;
    pub const TRADE: i32 = 4;
    pub const BADGES: i32 = 5;
    pub const FAVORITE_GAME: i32 = 6;
    pub const SCREENSHOTS: i32 = 7;
    pub const CUSTOM_TEXT: i32 = 8;
    pub const FAVORITE_GROUP: i32 = 9;
    pub const REVIEW: i32 = 10;
    pub const WORKSHOP: i32 = 11;
    pub const MY_WORKSHOP: i32 = 12;
    pub const ARTWORK: i32 = 13;
    pub const VIDEO: i32 = 14;
    pub const GUIDES: i32 = 15;
    pub const MY_GUIDES: i32 = 16;
    pub const ACHIEVEMENTS: i32 = 17;
    pub const GREENLIGHT: i32 = 18;
    pub const MY_GREENLIGHT: i32 = 19;
    pub const SALIEN: i32 = 20;
    pub const REACTIONS: i32 = 21;
    pub const SINGLE_ARTWORK: i32 = 22;
    pub const COMPLETIONIST: i32 = 23;
    pub const REPLAY: i32 = 24;
}

/// A comment on a profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub author: SteamId,
    pub name: String,
    pub avatar: Option<String>,
    /// Unix seconds.
    pub time: u64,
    /// The comment as Steam's HTML.
    pub html: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Comments {
    pub items: Vec<Comment>,
    pub total: u32,
}

/// A review on a profile (its Reviews page).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserReview {
    pub app_id: AppId,
    /// The game's small capsule image.
    pub capsule: Option<String>,
    pub recommended: bool,
    /// e.g. "1,083.3 hrs on record (223.8 hrs at review time)".
    pub hours: String,
    /// e.g. "Posted 24 March, 2017."
    pub posted: String,
    pub text: String,
    /// e.g. "63 people found this review helpful".
    pub helpful: String,
    pub url: String,
}

/// One player's review of a game, from Steam's review feed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppReview {
    pub id: String,
    pub author: SteamId,
    pub minutes_played: u64,
    pub minutes_at_review: u64,
    pub recommended: bool,
    pub text: String,
    /// Unix seconds.
    pub created: u64,
    pub helpful: u32,
    pub funny: u32,
    pub early_access: bool,
    /// The player got the game for free.
    pub free: bool,
}

/// A game's reviews: the summary and one or more pages of reviews.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppReviews {
    /// e.g. "Very Positive".
    pub label: String,
    pub positive: u32,
    pub negative: u32,
    pub total: u32,
    pub items: Vec<AppReview>,
    /// Where the next page starts; `None` at the end.
    pub cursor: Option<String>,
}

/// Which review polarity to request from Steam's review feed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewKind {
    #[default]
    All,
    Positive,
    Negative,
}

/// Sort order for Steam's review feed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewOrder {
    #[default]
    Helpful,
    Recent,
    Funny,
}

/// Time window used when sorting by [`ReviewOrder::Helpful`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewWindow {
    AllTime,
    Day,
    Week,
    #[default]
    Month,
    ThreeMonths,
    SixMonths,
    Year,
}

/// Filters for [`AppReviews`] fetched via `IUserReviewsService/GetAppReviews`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewFilter {
    pub kind: ReviewKind,
    pub order: ReviewOrder,
    pub window: ReviewWindow,
    pub all_languages: bool,
}

impl Default for ReviewFilter {
    fn default() -> Self {
        Self { kind: ReviewKind::All, order: ReviewOrder::Helpful, window: ReviewWindow::Month, all_languages: false }
    }
}

/// The store's picks for you, from Steam's personal sources.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreRecommendations {
    /// Discovery queues by shelf id ("ml", "on_sale", "free", "coming_soon").
    pub queues: Vec<(String, Vec<AppId>)>,
    /// Games your friends play a lot lately: (game, how many friends).
    pub friends: Vec<(AppId, u32)>,
    /// Your favourite tags, best first: (tag id, name).
    pub tags: Vec<(u32, String)>,
}

/// One page (10) of a profile's reviews.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserReviews {
    pub items: Vec<UserReview>,
    /// All reviews on the profile.
    pub total: u32,
}

/// A Steam group a profile belongs to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserGroup {
    pub name: String,
    pub url: String,
    pub avatar: Option<String>,
    /// e.g. "14 Members".
    pub members: String,
    /// e.g. "4 Online".
    pub online: String,
}

/// A game's trading-card collection on a profile (its badge's page).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardSet {
    /// e.g. "The Witcher 2 Badge".
    pub title: String,
    /// The badge reached so far (`None` before the first craft).
    pub badge: Option<CardBadge>,
    /// e.g. "29 hrs on record".
    pub playtime: String,
    /// e.g. "No card drops remaining" (only on your own profile).
    pub drops: String,
    pub cards: Vec<Card>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardBadge {
    pub name: String,
    pub icon: Option<String>,
    /// e.g. "Level 1, 100 XP".
    pub level: String,
    pub unlocked: String,
}

/// One card of a set.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub name: String,
    pub image: String,
    /// How many the profile has (0 = missing).
    pub count: u32,
    /// e.g. "1 of 8, Series 1".
    pub series: String,
}

/// A badge on a profile.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Badge {
    pub title: String,
    pub icon: Option<String>,
    /// e.g. "340 XP" or "Level 2, 200 XP".
    pub detail: String,
    /// e.g. "Unlocked Oct 14 @ 10:06am".
    pub unlocked: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Badges {
    pub level: u32,
    pub xp: String,
    /// e.g. "85 XP to reach Level 19".
    pub next: String,
    /// 0..1 progress to the next level.
    pub progress: f32,
    pub items: Vec<Badge>,
}

/// A library collection from the official Steam client (synced by Steam).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SteamCollection {
    /// "favorite", "hidden", or Steam's id for one you made ("uc-…").
    pub id: String,
    pub name: String,
    pub games: Vec<AppId>,
    /// Built from filters in Steam (its games aren't listed).
    pub dynamic: bool,
}

/// Lossless raw setting and ordering from CloudConfigStore; dynamic rules are
/// not reconstructed from the visible static member list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionRuleReceipt {
    pub id: String,
    pub version: Option<u64>,
    pub raw_value: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionRules {
    pub namespace_version: Option<u64>,
    pub rules: Vec<CollectionRuleReceipt>,
}

/// A Steam download region with the download speed (and connection time)
/// measured from this PC.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadRegion {
    /// 0 for a partner CDN (pick it by `host`).
    pub cell_id: u32,
    pub name: String,
    pub code: String,
    pub host: String,
    /// Server load, 0-100.
    pub load: u32,
    /// Best TCP connect time; `None` if unreachable.
    pub ping_ms: Option<u32>,
    /// Measured download speed in KB/s (one real game chunk); 0 if that
    /// download failed, `None` when it wasn't measured.
    #[serde(default)]
    pub speed_kbps: Option<u32>,
}

impl DownloadRegion {
    /// Download speed, 0 slow .. 3 fastest: measured when possible, else
    /// guessed from ping and load.
    pub fn speed_tier(&self) -> u8 {
        if let Some(kbps) = self.speed_kbps {
            return match kbps {
                k if k >= 30_000 => 3,
                k if k >= 10_000 => 2,
                k if k >= 3_000 => 1,
                _ => 0,
            };
        }
        let base: u8 = match self.ping_ms {
            Some(p) if p < 30 => 3,
            Some(p) if p < 80 => 2,
            Some(p) if p < 160 => 1,
            _ => 0,
        };
        if self.load > 85 { base.saturating_sub(1) } else { base }
    }
}

/// One of your Steam Support requests.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SupportTicket {
    pub id: String,
    pub title: String,
    /// What it's about, usually a game's name.
    pub area: String,
    pub icon: Option<String>,
    pub status: String,
    pub open: bool,
    /// As Steam shows it, e.g. "Oct 7".
    pub updated: String,
    pub url: String,
}

/// One message in a support request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SupportMessage {
    pub from_steam: bool,
    /// "Message from Steam Support on Oct 9 @ 2:43pm | 4 weeks ago"
    pub header: String,
    /// The message body as Steam's HTML.
    pub html: String,
}

/// Your account's security details (Steam's "Account details" page).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccountSecurity {
    pub steam_guard: bool,
    /// Unix time Steam Guard was turned on.
    pub steam_guard_since: Option<u64>,
    /// The Steam Mobile authenticator.
    pub authenticator: bool,
    pub authenticator_since: Option<u64>,
    pub phone_verified: bool,
    pub password_changed: Option<u64>,
    pub email_changed: Option<u64>,
    pub password_reset: Option<u64>,
    /// Computers that Steam Guard remembers for this account.
    pub devices: Vec<GuardDevice>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardDevice {
    pub name: String,
    /// Unix time it was authorized.
    pub since: Option<u64>,
    pub ip: String,
}

/// One row of your purchase history (store purchases, gifts, wallet and
/// Market transactions).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Purchase {
    /// As Steam writes it ("8 Nov, 2026").
    pub date: String,
    pub items: Vec<String>,
    /// "Purchase", "Gift Purchase", "Refund", "Market Transaction", ...
    pub kind: String,
    /// Payment method under the type, when shown.
    pub payment: String,
    pub total: String,
    pub wallet_change: String,
    pub wallet_balance: String,
    /// Refunded or otherwise struck through.
    pub refunded: bool,
}

/// A page of purchase history; `more` continues it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PurchasePage {
    pub rows: Vec<Purchase>,
    /// Opaque cursor for the next page (None at the end).
    pub more: Option<String>,
}

/// A license on your account (Steam's "Licenses and product key activations").
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct License {
    pub date: String,
    pub name: String,
    /// "Steam Store", "Retail", "Complimentary", "Gift/Guest Pass", ...
    pub method: String,
    /// Package id, when Steam shows a remove link for it.
    pub package_id: Option<u32>,
}

/// Whether [`Family::preferred`] came from a verified `GetPreferredLenders` read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreferredLendersStatus {
    /// `GetPreferredLenders` succeeded; entries in `preferred` are authoritative.
    #[default]
    Verified,
    /// `GetPreferredLenders` failed; saved preferences are unknown and must not
    /// be treated as absent.
    Unverified,
}

/// Verified preferred-copy state for one shareable app in a [`Family`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreferredCopyState {
    /// `GetPreferredLenders` succeeded and reported no saved preference for this app.
    Absent,
    /// `GetPreferredLenders` succeeded and uniquely named a current shareable owner.
    Owner(SteamId),
    /// Preference could not be verified (RPC failed, app not shareable, or
    /// duplicate/conflicting/non-owner records were returned for this app).
    Unverified,
}

/// Your Steam Family.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Family {
    pub id: u64,
    pub name: String,
    pub members: Vec<FamilyMember>,
    /// People invited but not in yet: (steam id, role).
    pub invites: Vec<(SteamId, FamilyRole)>,
    pub free_spots: u32,
    pub country: String,
    /// Seconds until a new member can join after someone left.
    pub slot_cooldown: u32,
    /// Games shared in the family, with who owns them.
    pub shared: Vec<SharedApp>,
    /// Whether Steam returned its shared library successfully.
    #[serde(default)]
    pub shared_available: bool,
    /// DLC owned in the family, with the game each belongs to.
    #[serde(default)]
    pub shared_dlc: Vec<SharedDlc>,
    /// Whether the DLC list includes all entries returned by Steam.
    #[serde(default)]
    pub shared_dlc_complete: bool,
    /// Your preferred copy per game: (app, lender).
    #[serde(default)]
    pub preferred: Vec<(AppId, SteamId)>,
    /// Whether `preferred` came from a verified `GetPreferredLenders` response.
    #[serde(default)]
    pub preferred_status: PreferredLendersStatus,
}

impl Family {
    fn shareable_app(&self, app_id: AppId) -> Option<&SharedApp> {
        let mut rows = self.shared.iter().filter(|a| a.app_id == app_id);
        let app = rows.next()?;
        (rows.next().is_none() && !app.excluded).then_some(app)
    }

    /// Whether `GetPreferredLenders` succeeded for this snapshot.
    pub fn preferred_lenders_verified(&self) -> bool {
        self.preferred_status == PreferredLendersStatus::Verified
    }

    /// Typed preferred-copy result for `app_id`, separating verified-absent,
    /// verified unique current owner, and unknown/contradictory states.
    pub fn preferred_copy_state(&self, app_id: AppId) -> PreferredCopyState {
        if app_id == 0 || !self.preferred_lenders_verified() {
            return PreferredCopyState::Unverified;
        }
        let Some(app) = self.shareable_app(app_id) else {
            return PreferredCopyState::Unverified;
        };
        if !app.owners.iter().enumerate().all(|(i, id)| *id != 0 && !app.owners[..i].contains(id)) {
            return PreferredCopyState::Unverified;
        }
        let mut matching = self
            .preferred
            .iter()
            .filter(|(a, _)| *a == app_id)
            .map(|(_, owner)| *owner);
        match (matching.next(), matching.next()) {
            (None, _) => PreferredCopyState::Absent,
            (Some(owner), None) if owner != 0 && app.owners.contains(&owner) => {
                PreferredCopyState::Owner(owner)
            }
            _ => PreferredCopyState::Unverified,
        }
    }

    /// The copy Steam has saved as preferred, only when uniquely verified and still shareable.
    pub fn preferred_copy(&self, app_id: AppId) -> Option<SteamId> {
        match self.preferred_copy_state(app_id) {
            PreferredCopyState::Owner(owner) => Some(owner),
            PreferredCopyState::Absent | PreferredCopyState::Unverified => None,
        }
    }

    /// The saved preference, or the sole owner when there is no choice.
    pub fn active_copy(&self, app_id: AppId) -> Option<SteamId> {
        self.preferred_copy(app_id).or_else(|| {
            let [owner] = self.shareable_app(app_id)?.owners.as_slice() else { return None };
            Some(*owner)
        })
    }

    /// Record an accepted change without reloading unrelated family metadata.
    pub fn set_preferred_copy(&mut self, app_id: AppId, owner: SteamId) {
        self.preferred.retain(|(id, _)| *id != app_id);
        self.preferred.push((app_id, owner));
    }

    /// Every selectable copy of the game in the family, yours first.
    pub fn copies(&self, app_id: AppId, me: SteamId) -> Vec<SteamId> {
        let Some(app) = self.shareable_app(app_id) else { return Vec::new() };
        let mut v = app.owners.clone();
        v.sort_by_key(|o| *o != me);
        v
    }

    /// DLC for `app_id` that `owner` has, sorted by name.
    pub fn dlc_of(&self, app_id: AppId, owner: SteamId) -> Vec<&SharedDlc> {
        let mut v: Vec<&SharedDlc> = self.shared_dlc.iter().filter(|d| d.parent == app_id && d.owners.contains(&owner)).collect();
        v.sort_by_key(|d| d.name.to_lowercase());
        v
    }
}

/// A DLC owned by one or more family members.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SharedDlc {
    pub app_id: AppId,
    pub parent: AppId,
    pub name: String,
    pub owners: Vec<SteamId>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FamilyRole {
    Adult,
    Child,
    #[default]
    Unknown,
}

impl FamilyRole {
    /// Steam's `EFamilyGroupRole`: 1 adult, 2 child.
    pub fn from_steam(v: i32) -> Self {
        match v {
            1 => FamilyRole::Adult,
            2 => FamilyRole::Child,
            _ => FamilyRole::Unknown,
        }
    }

    pub fn to_steam(self) -> i32 {
        match self {
            FamilyRole::Adult => 1,
            FamilyRole::Child => 2,
            FamilyRole::Unknown => 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FamilyMember {
    pub steam_id: SteamId,
    pub role: FamilyRole,
    pub joined: u64,
    /// Seconds until they can join another family after leaving.
    pub cooldown: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SharedApp {
    pub app_id: AppId,
    pub name: String,
    pub owners: Vec<SteamId>,
    /// Can't be shared (Steam's exclude reason is not 0).
    pub excluded: bool,
}

/// An incoming invitation to join another user's Steam Family.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyInvite {
    pub family_id: u64,
    pub inviter: SteamId,
    pub role: FamilyRole,
    pub awaiting_2fa: bool,
}

/// Outcome of a Steam Family management action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FamilyActionDone {
    Created,
    Renamed,
    Invited { needs_2fa: bool },
    InviteCancelled,
    InviteResent,
    Joined { needs_2fa: bool },
    Removed,
    Left,
    Deleted,
}

/// Whether you're in a family, and which.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FamilyStatus {
    pub family: Option<Family>,
    /// Your own role in it.
    pub role: FamilyRole,
    /// Seconds before you can join a family again.
    pub cooldown: u32,
    /// Families that invited you.
    pub invites: Vec<FamilyInvite>,
}

/// One family member currently playing a shared copy of an app (from
/// `FamilyGroupsClient.NotifyRunningApps`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FamilyPlayingMember {
    /// The member who is currently playing the game.
    pub member: SteamId,
    /// The member whose copy/license is being used (`0` if omitted by Steam).
    pub owner: SteamId,
}

/// Active play sessions for one app inside a Steam Family.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FamilyRunningApp {
    pub app_id: AppId,
    pub playing_members: Vec<FamilyPlayingMember>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MyListings {
    pub listings: Vec<MyListing>,
    pub buy_orders: Vec<BuyOrder>,
}

/// Kind of Community Market transaction history event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarketHistoryKind {
    #[default]
    Listed,
    Cancelled,
    Sold,
    Purchased,
    Other(u32),
}

/// One read-only Community Market transaction history entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketHistoryEntry {
    pub event_id: String,
    pub kind: MarketHistoryKind,
    pub app_id: AppId,
    pub name: String,
    pub icon: String,
    pub price: u64,
    pub currency: i32,
    pub amount: u64,
    /// Unix seconds.
    pub time: u64,
    pub market_hash_name: String,
}

/// Read-only Community Market transaction history snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketHistory {
    pub entries: Vec<MarketHistoryEntry>,
    pub total: u64,
}

/// Community Market fee math, matching Steam's own: a Steam fee (5%) plus the
/// game's fee (usually 10%), each rounded down and at least the wallet
/// currency's minimum fee (1 cent in USD, more in some currencies).
pub mod fees {
    use serde::{Deserialize, Serialize};

    pub const DEFAULT_GAME: f64 = 0.10;

    /// Steam's fee rules for one wallet currency (`g_rgWalletInfo`).
    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    pub struct Rules {
        pub minimum: u64,
        pub percent: f64,
        pub base: u64,
        pub game_default: f64,
    }

    impl Default for Rules {
        fn default() -> Self {
            Self { minimum: 1, percent: 0.05, base: 0, game_default: DEFAULT_GAME }
        }
    }

    /// (Steam fee, game fee) when you receive `receive`.
    pub fn split(receive: u64, game_fee: f64, r: &Rules) -> (u64, u64) {
        let steam = (receive as f64 * r.percent).floor().max(r.minimum as f64) as u64 + r.base;
        let game = if game_fee > 0.0 { (receive as f64 * game_fee).floor().max(r.minimum as f64) as u64 } else { 0 };
        (steam, game)
    }

    /// What the buyer pays when you ask to receive `receive`.
    pub fn buyer_pays(receive: u64, game_fee: f64, r: &Rules) -> u64 {
        if receive == 0 {
            return 0;
        }
        let (a, b) = split(receive, game_fee, r);
        receive + a + b
    }

    /// The most you receive while the buyer pays at most `pays`.
    pub fn you_receive(pays: u64, game_fee: f64, r: &Rules) -> u64 {
        if pays <= buyer_pays(1, game_fee, r) {
            return if pays == buyer_pays(1, game_fee, r) { 1 } else { 0 };
        }
        let mut x = ((pays.saturating_sub(r.base)) as f64 / (1.0 + r.percent + game_fee)).floor() as u64;
        while x > 0 && buyer_pays(x, game_fee, r) > pays {
            x -= 1;
        }
        while buyer_pays(x + 1, game_fee, r) <= pays {
            x += 1;
        }
        x
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn matches_steam_usd() {
            let r = Rules::default();
            assert_eq!(buyer_pays(1, DEFAULT_GAME, &r), 3);
            assert_eq!(you_receive(3, DEFAULT_GAME, &r), 1);
            assert_eq!(buyer_pays(100, DEFAULT_GAME, &r), 115);
            assert_eq!(you_receive(115, DEFAULT_GAME, &r), 100);
            for pays in 3..5000 {
                assert!(buyer_pays(you_receive(pays, DEFAULT_GAME, &r), DEFAULT_GAME, &r) <= pays);
            }
        }
        #[test]
        fn matches_steam_with_a_currency_minimum() {
            // Real tenge listings: receive 5.00 -> buyer pays 13.00; 21.00 -> 29.00.
            let r = Rules { minimum: 400, ..Rules::default() };
            assert_eq!(buyer_pays(500, 0.1, &r), 1300);
            assert_eq!(buyer_pays(2100, 0.1, &r), 2900);
            assert_eq!(you_receive(2900, 0.1, &r), 2100);
        }
    }
}

/// "$1,234.56", "1 234,56€", "¥ 120" -> cents (for currencies with cents).
pub fn parse_money(s: &str) -> Option<u64> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
    let digits = digits.trim_matches(|c| c == '.' || c == ',');
    if digits.is_empty() {
        return None;
    }
    // A separator followed by exactly two digits at the end is the decimal point.
    let bytes = digits.as_bytes();
    let n = bytes.len();
    let has_cents = n > 3 && (bytes[n - 3] == b'.' || bytes[n - 3] == b',');
    let whole: String = digits.chars().filter(|c| c.is_ascii_digit()).collect();
    let v: u64 = whole.parse().ok()?;
    Some(if has_cents { v } else { v * 100 })
}

/// A game that has an inventory on someone's account, as Steam lists it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InventoryApp {
    pub app_id: AppId,
    pub name: String,
    pub icon: Option<String>,
    /// Sections of the inventory: (context id, name, item count).
    pub contexts: Vec<(u64, String, u32)>,
}

/// One game's inventory for one account.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Inventory {
    pub steam_id: SteamId,
    pub app_id: AppId,
    pub context_id: u64,
    pub items: Vec<InventoryItem>,
    pub total: u32,
    /// Set when the inventory couldn't be read ("private" for hidden ones).
    pub error: Option<String>,
}

/// An item in a trade offer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeAsset {
    pub app_id: AppId,
    pub context_id: u64,
    pub asset_id: u64,
    pub amount: u64,
}

/// A trade offer Steam accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeOfferSent {
    pub id: u64,
    /// Steam waits for you to confirm it in the Steam Mobile app (or email).
    pub needs_confirmation: bool,
}

/// A trade URL (`…/tradeoffer/new/?partner=<account>&token=<token>`):
/// the partner's SteamID and the token that lets non-friends send offers.
pub fn parse_trade_url(url: &str) -> Option<(SteamId, Option<String>)> {
    let query = url.trim().split_once('?')?.1;
    let mut partner = None;
    let mut token = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("partner", v)) => partner = v.parse::<u64>().ok(),
            Some(("token", v)) if !v.is_empty() => token = Some(v.to_string()),
            _ => {}
        }
    }
    let account = partner?;
    let steam_id = if account > u32::MAX as u64 { account } else { 76561197960265728 + account };
    Some((steam_id, token))
}

/// One of a game's achievements, with whether you have it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Achievement {
    pub name: String,
    pub description: String,
    pub icon: String,
    pub icon_gray: String,
    pub hidden: bool,
    pub unlocked: bool,
    /// Unix seconds, 0 if locked.
    pub unlock_time: u64,
    /// Share of players who have it, 0..100.
    pub global_percent: f32,
}

/// A game on someone's profile, with their playtime.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerGame {
    pub app_id: AppId,
    pub name: String,
    pub playtime_minutes: u64,
    pub playtime_2weeks: u64,
    pub last_played: Option<u64>,
    pub icon: Option<String>,
}

/// Steam currency code -> (ISO code, symbol, symbol goes after the number).
pub fn currency(code: i32) -> (&'static str, &'static str, bool) {
    match code {
        1 => ("USD", "$", false),
        2 => ("GBP", "£", false),
        3 => ("EUR", "€", true),
        4 => ("CHF", "CHF ", false),
        5 => ("RUB", " ₽", true),
        6 => ("PLN", "zł", true),
        7 => ("BRL", "R$ ", false),
        8 => ("JPY", "¥ ", false),
        17 => ("TRY", "₺", false),
        18 => ("UAH", "₴", true),
        20 => ("CAD", "CDN$ ", false),
        21 => ("AUD", "A$ ", false),
        23 => ("CNY", "¥ ", false),
        24 => ("INR", "₹ ", false),
        37 => ("KZT", "₸", true),
        _ => ("", "", false),
    }
}

/// A country whose store prices are in this Steam currency (lowercase
/// two-letter code), so the store can price like your wallet.
pub fn currency_country(code: i32) -> Option<&'static str> {
    Some(match code {
        1 => "us",
        2 => "gb",
        3 => "de",
        4 => "ch",
        5 => "ru",
        6 => "pl",
        7 => "br",
        8 => "jp",
        9 => "no",
        10 => "id",
        11 => "my",
        12 => "ph",
        13 => "sg",
        14 => "th",
        15 => "vn",
        16 => "kr",
        17 => "tr",
        18 => "ua",
        19 => "mx",
        20 => "ca",
        21 => "au",
        22 => "nz",
        23 => "cn",
        24 => "in",
        25 => "cl",
        26 => "pe",
        27 => "co",
        28 => "za",
        29 => "hk",
        30 => "tw",
        31 => "sa",
        32 => "ae",
        33 => "se",
        34 => "ar",
        35 => "il",
        36 => "by",
        37 => "kz",
        38 => "kw",
        39 => "qa",
        40 => "cr",
        41 => "uy",
        42 => "bg",
        43 => "hr",
        44 => "cz",
        45 => "dk",
        46 => "hu",
        47 => "ro",
        _ => return None,
    })
}

/// The `cc` to load the store with: your wallet's country, like Steam's own
/// client, so a VPN doesn't change the currency. The IP country (from
/// sign-in) is only a fallback for accounts without a wallet. `None` = not
/// known yet.
pub fn store_country(wallet_currency: Option<i32>, ip_country: &str) -> Option<String> {
    let wallet = wallet_currency.and_then(currency_country).map(str::to_string);
    wallet.or_else(|| Some(ip_country.to_lowercase()).filter(|c| !c.is_empty()))
}

#[cfg(test)]
mod store_country_tests {
    use super::*;

    #[test]
    fn wallet_currency_picks_the_country() {
        assert_eq!(currency_country(37), Some("kz"));
        assert_eq!(currency_country(5), Some("ru"));
        assert_eq!(currency_country(1), Some("us"));
        assert_eq!(currency_country(18), Some("ua"));
        assert_eq!(currency_country(3), Some("de"));
        assert_eq!(currency_country(0), None);
        assert_eq!(currency_country(999), None);
    }

    #[test]
    fn every_known_currency_has_a_country() {
        for code in 1..=47 {
            if !currency(code).0.is_empty() {
                assert!(currency_country(code).is_some(), "currency {code}");
            }
        }
    }

    #[test]
    fn wallet_beats_the_vpn_country() {
        // KZT wallet, signed in through a Dutch VPN.
        assert_eq!(store_country(Some(37), "NL").as_deref(), Some("kz"));
        // No wallet: the IP country.
        assert_eq!(store_country(None, "NL").as_deref(), Some("nl"));
        // Unknown currency code: the IP country.
        assert_eq!(store_country(Some(0), "DE").as_deref(), Some("de"));
        // Nothing yet: wait.
        assert_eq!(store_country(None, ""), None);
    }
}

pub fn format_money(cents: i64, code: i32) -> String {
    let (iso, _, _) = currency(code);
    format_price(cents, iso)
}

/// A price the way Steam's store writes it in that currency: "$19.99",
/// "19,99€", "4 480₸", "1 999 ₽", "R$ 19,99", "¥ 1,980"…
pub fn format_price(cents: i64, iso: &str) -> String {
    // (before, after, decimal mark, thousands mark, whole numbers only)
    let (pre, post, dec, th, whole) = match iso {
        "USD" | "" => ("$", "", '.', ",", false),
        "EUR" => ("", "€", ',', " ", false),
        "GBP" => ("£", "", '.', ",", false),
        "RUB" => ("", " ₽", ',', " ", true),
        "KZT" => ("", "₸", ',', " ", true),
        "UAH" => ("", "₴", ',', " ", true),
        "PLN" => ("", "zł", ',', " ", false),
        "BRL" => ("R$ ", "", ',', ".", false),
        "TRY" => ("₺", "", ',', ".", false),
        "JPY" => ("¥ ", "", '.', ",", true),
        "CNY" => ("¥ ", "", '.', ",", false),
        "KRW" => ("₩ ", "", '.', ",", true),
        "INR" => ("₹ ", "", '.', ",", true),
        "CAD" => ("CDN$ ", "", '.', ",", false),
        "AUD" => ("A$ ", "", '.', ",", false),
        "NZD" => ("NZ$ ", "", '.', ",", false),
        "CHF" => ("CHF ", "", '.', "'", false),
        "NOK" => ("", " kr", ',', " ", false),
        "MXN" => ("Mex$ ", "", '.', ",", false),
        "IDR" => ("Rp ", "", ',', " ", true),
        "VND" => ("", "₫", ',', ".", true),
        "SGD" => ("S$", "", '.', ",", false),
        "HKD" => ("HK$ ", "", '.', ",", false),
        "ILS" => ("₪", "", '.', ",", false),
        "ZAR" => ("R ", "", '.', " ", false),
        other => return format!("{:.2} {other}", cents as f64 / 100.0),
    };
    let negative = cents < 0;
    let cents = cents.unsigned_abs();
    let (units, minor) = (cents / 100, cents % 100);
    // Group the whole part in threes.
    let digits = units.to_string();
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push_str(th);
        }
        grouped.push(ch);
    }
    // Whole-number currencies still show kopecks/tiyn if a price has them.
    let frac = if whole && minor == 0 { String::new() } else { format!("{dec}{minor:02}") };
    format!("{}{pre}{grouped}{frac}{post}", if negative { "-" } else { "" })
}

#[cfg(test)]
mod family_tests {
    use super::*;

    fn family() -> Family {
        let dlc = |app_id, name: &str, owners: Vec<SteamId>| SharedDlc { app_id, parent: 10, name: name.into(), owners };
        Family {
            shared: vec![SharedApp { app_id: 10, name: "Game".into(), owners: vec![1, 2, 3], excluded: false }],
            shared_dlc: vec![dlc(12, "b pack", vec![2]), dlc(11, "A pack", vec![2, 3]), dlc(13, "Other", vec![1])],
            ..Default::default()
        }
    }

    #[test]
    fn saved_copy_must_still_be_owned_and_shareable() {
        let mut f = family();
        f.preferred = vec![(10, 3)];
        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Owner(3));
        assert_eq!(f.preferred_copy(10), Some(3));
        assert_eq!(f.active_copy(10), Some(3));

        f.set_preferred_copy(10, 2);
        assert_eq!(f.preferred, [(10, 2)]);
        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Owner(2));
        assert_eq!(f.preferred_copy(10), Some(2));

        f.shared[0].owners = vec![3];
        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Unverified);
        assert_eq!(f.preferred_copy(10), None);
        assert_eq!(f.active_copy(10), Some(3));
        assert_eq!(f.active_copy(99), None);
    }

    #[test]
    fn preferred_copy_state_separates_absent_unique_owner_and_unverified() {
        let mut f = family();
        f.shared.push(SharedApp { app_id: 20, name: "Other".into(), owners: vec![1, 2], excluded: false });
        f.shared.push(SharedApp { app_id: 30, name: "Third".into(), owners: vec![2, 3], excluded: false });

        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Absent);
        assert_eq!(f.preferred_copy(10), None);

        f.preferred_status = PreferredLendersStatus::Unverified;
        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Unverified);
        assert_eq!(f.preferred_copy(10), None);
        f.preferred = vec![(10, 3)];
        assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Unverified);
        assert_eq!(f.preferred_copy(10), None);

        f.preferred_status = PreferredLendersStatus::Verified;
        for invalid in [
            vec![(10, 3), (10, 3)],
            vec![(10, 2), (10, 3)],
            vec![(10, 7)],
            vec![(10, 0)],
            vec![(10, 7), (10, 3)],
            vec![(10, 3), (10, 7)],
        ] {
            f.preferred = invalid;
            f.preferred.push((20, 2));
            assert_eq!(f.preferred_copy_state(10), PreferredCopyState::Unverified);
            assert_eq!(f.preferred_copy(10), None);
            assert_eq!(f.active_copy(10), None);
            assert_eq!(f.preferred_copy_state(20), PreferredCopyState::Owner(2));
            assert_eq!(f.preferred_copy_state(30), PreferredCopyState::Absent);
        }
    }

    #[test]
    fn several_owners_do_not_imply_an_active_or_preferred_copy() {
        let f = family();
        assert_eq!(f.active_copy(10), None);
        assert_eq!(f.preferred_copy(10), None);
    }

    #[test]
    fn excluded_games_offer_no_shared_copies() {
        let mut f = family();
        f.shared[0].excluded = true;
        f.preferred = vec![(10, 2)];
        assert_eq!(f.preferred_copy(10), None);
        assert_eq!(f.active_copy(10), None);
        assert!(f.copies(10, 2).is_empty());
    }

    #[test]
    fn copies_list_yours_first() {
        let f = family();
        assert_eq!(f.copies(10, 2), [2, 1, 3]);
        assert_eq!(f.copies(10, 9), [1, 2, 3]);
        assert!(f.copies(99, 2).is_empty());
    }

    #[test]
    fn dlc_of_filters_by_owner_and_sorts_by_name() {
        let f = family();
        let names: Vec<&str> = f.dlc_of(10, 2).iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["A pack", "b pack"]);
        assert!(f.dlc_of(10, 4).is_empty());
    }
}

#[cfg(test)]
mod price_tests {
    use super::format_price;

    #[test]
    fn prices_look_like_steams() {
        assert_eq!(format_price(448_000, "KZT"), "4 480₸");
        assert_eq!(format_price(640_000, "KZT"), "6 400₸");
        assert_eq!(format_price(1999, "USD"), "$19.99");
        assert_eq!(format_price(1999, "EUR"), "19,99€");
        assert_eq!(format_price(199_900, "RUB"), "1 999 ₽");
        assert_eq!(format_price(1_234_567, "USD"), "$12,345.67");
        assert_eq!(format_price(199_850, "KZT"), "1 998,50₸");
        assert_eq!(format_price(198_000, "JPY"), "¥ 1,980");
    }
}

/// Media item extracted from chat BBCode (`[img]`, `[url]`) or message URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatMediaKind {
    Image,
    Video,
    Link,
    /// Appended for old serialized histories. Never inferred from a URL or label.
    Sticker,
}

/// Extracted link or media preview attached to a chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMedia {
    pub kind: ChatMediaKind,
    pub url: String,
    #[serde(default)]
    pub label: Option<String>,
    /// True for trusted Steam CDN / YouTube thumbnail hosts that can auto-load.
    #[serde(default)]
    pub trusted: bool,
}

/// One chat message in a 1:1 conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// The other person in the conversation.
    pub friend: SteamId,
    /// Who wrote it (the friend, or you).
    pub from: SteamId,
    pub text: String,
    /// Unix seconds.
    pub time: u64,
    /// A game invite (Steam's `[gameinvite]`, or an older Aurora
    /// "steam://run" link), shown as a card with a Join button.
    #[serde(default)]
    pub invite: Option<GameInvite>,
    /// A group chat invite (`[invite]`, `[inviteurl]`, or `s.team/chat/…`),
    /// shown as a card with a Join button.
    #[serde(default)]
    pub group_invite: Option<GroupInviteRef>,
    /// Embedded media/link previews parsed from BBCode and URLs.
    #[serde(default)]
    pub media: Vec<ChatMedia>,
}

/// Reference to a group chat invitation embedded in a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupInviteRef {
    Direct { group_id: GroupChatId, chat_id: ChatRoomId },
    Link { code: String },
}

impl GroupInviteRef {
    pub fn key(&self) -> String {
        match self {
            Self::Direct { group_id, chat_id } => format!("direct:{group_id}:{chat_id}"),
            Self::Link { code } => format!("link:{code}"),
        }
    }

    pub fn link_url(code: &str) -> String {
        format!("https://s.team/chat/{code}")
    }
}

/// Summary information about a group chat invite fetched from Steam.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupInviteInfo {
    pub key: String,
    pub group_id: GroupChatId,
    pub chat_id: ChatRoomId,
    pub name: String,
    pub avatar_url: Option<String>,
    pub member_count: u32,
    pub banned: bool,
    pub kick_expires: u32,
    pub expires: u32,
    pub already_member: bool,
}

/// A role within a group chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRole {
    pub role_id: u64,
    pub name: String,
    pub ordinal: u32,
}

/// Permissions granted to a group chat role.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRoleActions {
    pub role_id: u64,
    pub can_create_rename_delete_channel: bool,
    pub can_kick: bool,
    pub can_ban: bool,
    pub can_invite: bool,
    pub can_change_tagline_avatar_name: bool,
    pub can_chat: bool,
    pub can_view_history: bool,
    pub can_change_group_roles: bool,
    pub can_change_user_roles: bool,
    pub can_mention_all: bool,
    pub can_set_watching_broadcast: bool,
}

impl ChatRoleActions {
    pub fn all() -> Self {
        Self {
            role_id: 0,
            can_create_rename_delete_channel: true,
            can_kick: true,
            can_ban: true,
            can_invite: true,
            can_change_tagline_avatar_name: true,
            can_chat: true,
            can_view_history: true,
            can_change_group_roles: true,
            can_change_user_roles: true,
            can_mention_all: true,
            can_set_watching_broadcast: true,
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.can_create_rename_delete_channel |= other.can_create_rename_delete_channel;
        self.can_kick |= other.can_kick;
        self.can_ban |= other.can_ban;
        self.can_invite |= other.can_invite;
        self.can_change_tagline_avatar_name |= other.can_change_tagline_avatar_name;
        self.can_chat |= other.can_chat;
        self.can_view_history |= other.can_view_history;
        self.can_change_group_roles |= other.can_change_group_roles;
        self.can_change_user_roles |= other.can_change_user_roles;
        self.can_mention_all |= other.can_mention_all;
        self.can_set_watching_broadcast |= other.can_set_watching_broadcast;
    }
}

/// One text or voice channel inside a group chat.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatRoomChannel {
    pub id: ChatRoomId,
    pub name: String,
    pub voice_allowed: bool,
    pub members_in_voice: Vec<u32>,
    /// In-memory actor receipt for this exact roster, separate from the room lease.
    /// Zero is unknown; cached/deserialized snapshots can never acquire authority.
    #[serde(skip)]
    pub voice_roster_version: u64,
    pub sort_order: u32,
    pub time_last_message: u32,
    pub last_message: String,
    pub accountid_last_message: u32,
    pub time_last_ack: u32,
    pub time_first_unread: u32,
    pub time_last_mention: u32,
    pub unread_muted: bool,
    /// Locally tracked unread messages arriving while this channel isn't open.
    pub unread: usize,
}

impl ChatRoomChannel {
    pub fn has_unread(&self) -> bool {
        !self.unread_muted && (self.unread > 0 || (self.time_last_message > self.time_last_ack && self.time_last_message > 0))
    }

    pub fn unread_badge(&self) -> usize {
        if self.unread_muted {
            0
        } else if self.unread > 0 {
            self.unread
        } else if self.time_last_message > self.time_last_ack && self.time_last_message > 0 {
            1
        } else {
            0
        }
    }
}

/// One member inside a group chat.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatGroupMember {
    pub steam_id: SteamId,
    pub account_id: u32,
    /// `EChatRoomGroupRank`: 50 Owner, 40 Officer, 30 Moderator, 20 Member, 15 Guest, 10 Viewer.
    pub rank: i32,
    /// `EChatRoomJoinState`: 2 Joined, 1 None.
    pub state: i32,
    pub time_kick_expire: u32,
    pub role_ids: Vec<u64>,
}

/// A Steam group chat (ad-hoc multi-friend chat, saved group, or Steam clan chat).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChatGroup {
    pub id: GroupChatId,
    pub name: String,
    pub tagline: String,
    pub avatar_url: Option<String>,
    pub owner_id: SteamId,
    pub clan_id: u32,
    pub app_id: AppId,
    pub default_chat_id: ChatRoomId,
    pub rooms: Vec<ChatRoomChannel>,
    pub members: Vec<ChatGroupMember>,
    pub top_members: Vec<SteamId>,
    pub active_member_count: u32,
    pub active_voice_member_count: u32,
    pub my_rank: i32,
    pub my_role_ids: Vec<u64>,
    pub roles: Vec<ChatRole>,
    pub role_actions: Vec<ChatRoleActions>,
    pub default_role_id: u64,
    pub time_joined: u32,
    pub time_last_group_ack: u32,
    pub unread_muted: bool,
    pub desktop_notification_level: i32,
    pub full_loaded: bool,
    pub virtualized_members: bool,
}

impl ChatGroup {
    pub fn is_saved(&self) -> bool {
        !self.name.trim().is_empty() || self.clan_id != 0
    }

    pub fn sort_rooms(&mut self) {
        self.rooms.sort_by_key(|r| (r.sort_order, r.id));
    }

    pub fn text_channels(&self) -> impl Iterator<Item = &ChatRoomChannel> {
        self.rooms.iter().filter(|r| !r.voice_allowed)
    }

    pub fn voice_channels(&self) -> impl Iterator<Item = &ChatRoomChannel> {
        self.rooms.iter().filter(|r| r.voice_allowed)
    }

    pub fn channel(&self, chat_id: ChatRoomId) -> Option<&ChatRoomChannel> {
        self.rooms.iter().find(|r| r.id == chat_id)
    }

    pub fn channel_mut(&mut self, chat_id: ChatRoomId) -> Option<&mut ChatRoomChannel> {
        self.rooms.iter_mut().find(|r| r.id == chat_id)
    }

    pub fn default_text_channel_id(&self) -> Option<ChatRoomId> {
        if self.rooms.iter().any(|r| r.id == self.default_chat_id && !r.voice_allowed) {
            return Some(self.default_chat_id);
        }
        self.rooms
            .iter()
            .find(|r| !r.voice_allowed)
            .or_else(|| self.rooms.first())
            .map(|r| r.id)
    }

    pub fn unread_count(&self) -> usize {
        if self.unread_muted {
            return 0;
        }
        self.rooms.iter().map(ChatRoomChannel::unread_badge).sum()
    }

    pub fn effective_permissions(&self, me_account: u32) -> ChatRoleActions {
        if self.my_rank >= 50 || (me_account != 0 && self.owner_id == account_to_steam_id(me_account)) {
            return ChatRoleActions::all();
        }
        let mut perms = ChatRoleActions::default();
        let mut matched = false;
        let ids: Vec<u64> = if !self.my_role_ids.is_empty() {
            self.my_role_ids.clone()
        } else if let Some(m) = self.members.iter().find(|m| m.account_id == me_account) {
            m.role_ids.clone()
        } else {
            Vec::new()
        };
        for act in &self.role_actions {
            if ids.contains(&act.role_id) || (ids.is_empty() && act.role_id == self.default_role_id) {
                perms.merge(act);
                matched = true;
            }
        }
        if !matched && self.role_actions.is_empty() {
            // Summary before full role actions load: allow chatting & inviting for ordinary members.
            perms.can_chat = self.my_rank >= 15 || self.my_rank == 0;
            perms.can_view_history = true;
            perms.can_invite = self.my_rank >= 20 || !self.is_saved();
            perms.can_create_rename_delete_channel = self.my_rank >= 40;
            perms.can_change_tagline_avatar_name = self.my_rank >= 40;
            perms.can_kick = self.my_rank >= 30;
            perms.can_ban = self.my_rank >= 40;
            perms.can_mention_all = self.my_rank >= 30;
        }
        perms
    }

    pub fn display_name(&self, resolve: impl Fn(SteamId) -> Option<String>, me: SteamId) -> String {
        if !self.name.trim().is_empty() {
            return self.name.clone();
        }
        let mut seen = Vec::new();
        for id in self.top_members.iter().copied().chain(self.members.iter().map(|m| m.steam_id)) {
            if id == 0 || id == me || seen.contains(&id) {
                continue;
            }
            seen.push(id);
        }
        let names: Vec<String> = seen
            .iter()
            .take(3)
            .filter_map(|id| resolve(*id).filter(|s| !s.trim().is_empty()))
            .collect();
        if names.is_empty() {
            return format!("Group #{}", self.id);
        }
        let extra = self.active_member_count.saturating_sub(1 + names.len() as u32);
        if extra > 0 && names.len() >= 2 {
            format!("{} + {extra}", names[..2].join(", "))
        } else {
            names.join(", ")
        }
    }
}

/// System/server notice recorded in group chat history (`EChatRoomServerMessage`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupServerMessage {
    pub kind: i32,
    pub string_param: String,
    pub account_id_param: u32,
}

/// One emoji/sticker reaction summary on a group chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageReaction {
    pub reaction_type: i32,
    pub reaction: String,
    pub count: u32,
    pub reacted: bool,
}

/// One message in a group chat channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMessage {
    pub group_id: GroupChatId,
    pub chat_id: ChatRoomId,
    pub from: SteamId,
    pub text: String,
    pub time: u64,
    pub ordinal: u32,
    #[serde(default)]
    pub invite: Option<GameInvite>,
    #[serde(default)]
    pub group_invite: Option<GroupInviteRef>,
    #[serde(default)]
    pub deleted: bool,
    #[serde(default)]
    pub server_msg: Option<GroupServerMessage>,
    #[serde(default)]
    pub reactions: Vec<MessageReaction>,
    #[serde(default)]
    pub mentioned_me: bool,
    #[serde(default)]
    pub media: Vec<ChatMedia>,
}

/// An active invite link for a group chat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupInviteLink {
    pub code: String,
    pub creator: SteamId,
    pub expires: u32,
    pub chat_id: ChatRoomId,
}

/// A banned user in a group chat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupBanInfo {
    pub steam_id: SteamId,
    pub actor: SteamId,
    pub time_banned: u32,
    pub reason: String,
}

/// "Come play with me": which game, and how to join the inviter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameInvite {
    pub app_id: AppId,
    /// Launch arguments that join the inviter (`+connect_lobby 123`,
    /// `+invite 456 …`); empty to just start the game.
    pub connect: String,
}

impl GameInvite {
    /// A link that starts the game with the join arguments, for invites in
    /// chat. (Steam strips `[gameinvite]` markup that doesn't come from its
    /// own client, so we can't send that; lobby invites go through the
    /// lobby itself and Steam writes their chat message.) Any Steam client
    /// opens it; ours shows it as an invite card.
    pub fn link(&self) -> String {
        if self.connect.is_empty() {
            return format!("steam://run/{}", self.app_id);
        }
        let mut args = String::new();
        for b in self.connect.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'+' | b':' => args.push(b as char),
                _ => args.push_str(&format!("%{b:02X}")),
            }
        }
        format!("steam://run/{}//{args}", self.app_id)
    }
}

/// Steam chat markup ("BBCode") to plain text plus any embedded game or
/// group-chat invite.
pub mod chat {
    use super::{ChatMedia, ChatMediaKind, GameInvite, GroupInviteRef};

    const MAX_CHAT_MEDIA: usize = 8;

    const STICKER_SOURCE: &str = "https://community.fastly.steamstatic.com/economy/sticker/";

    /// A user-provided URL to an official sticker resource is still a link,
    /// not trusted preview evidence. Also applies when reading legacy Image rows.
    pub fn is_sticker_resource_url(url: &str) -> bool {
        const STATIC: &str = "https://community.fastly.steamstatic.com/economy/stickerstatic/";
        [STICKER_SOURCE, STATIC].iter().any(|prefix|
            url.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix)))
    }

    fn sticker_segment(s: &str) -> bool {
        (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }

    /// Validate typed evidence again on the way out of persistent message history.
    pub fn received_sticker_key(m: &ChatMedia) -> Option<&str> {
        let key = m.url.strip_prefix(STICKER_SOURCE)?;
        (m.kind == ChatMediaKind::Sticker && m.trusted && sticker_segment(key)
            && m.label.as_deref() == Some(key)).then_some(key)
    }

    // Steam's explicit [sticker type="key" limit="0"][/sticker]. Never take a
    // URL, a nested attribute, duplicate type, unclosed quote or a JSON payload.
    fn sticker_type<'a>(args: &'a str) -> Option<&'a str> {
        if args.len() > 256 || args.chars().any(char::is_control) { return None; }
        let mut key = None;
        let mut limit = false;
        for field in args.split_ascii_whitespace() {
            let (name, raw) = field.split_once('=')?;
            let value = if raw.starts_with('"') {
                raw.strip_prefix('"')?.strip_suffix('"')?
            } else { raw };
            match name {
                "type" if key.is_none() && sticker_segment(value) => key = Some(value),
                "limit" if !limit && (1..=10).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()) => limit = true,
                _ => return None,
            }
        }
        key
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ParsedChat {
        pub text: String,
        pub invite: Option<GameInvite>,
        pub group_invite: Option<GroupInviteRef>,
        pub media: Vec<ChatMedia>,
    }

    const TRUSTED_MEDIA_HOSTS: &[&str] = &[
        "steamusercontent.com",
        "steamusercontent-a.akamaihd.net",
        "steamuserimages-a.akamaihd.net",
        "steamstatic.com",
        "steamcdn-a.akamaihd.net",
        "steamcommunity.com",
        "media.steampowered.com",
        "i.ytimg.com",
        "img.youtube.com",
    ];

    /// Return true when `host` is an allowed Steam CDN or YouTube thumbnail host.
    pub fn is_trusted_media_host(host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return false;
        }
        TRUSTED_MEDIA_HOSTS.iter().any(|allowed| {
            host == *allowed
                || (host.len() > allowed.len()
                    && host.ends_with(allowed)
                    && host.as_bytes()[host.len() - allowed.len() - 1] == b'.')
        })
    }

    fn http_rest(raw: &str) -> Option<&str> {
        let s = raw.trim();
        if s.chars().any(char::is_control) {
            return None;
        }
        if s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
            Some(&s[8..])
        } else if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://")) {
            Some(&s[7..])
        } else {
            None
        }
    }

    /// Extract the host portion of an `http://` or `https://` URL.
    pub fn url_host(raw: &str) -> Option<&str> {
        let rest = http_rest(raw)?;
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains('\\') || authority.chars().any(char::is_whitespace) {
            return None;
        }
        let host_port = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
        if host_port.is_empty() {
            return None;
        }
        let host = if let Some(bracketed) = host_port.strip_prefix('[') {
            bracketed.split(']').next()?
        } else {
            host_port.split(':').next()?
        };
        (!host.is_empty()).then_some(host)
    }

    fn is_safe_http_url(raw: &str) -> bool {
        url_host(raw).is_some()
    }

    fn has_image_extension(url: &str) -> bool {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let lower = path.to_ascii_lowercase();
        [".png", ".jpg", ".jpeg", ".gif", ".webp"]
            .iter()
            .any(|ext| lower.ends_with(ext))
    }

    /// Steam screenshots and uploaded chat images use a UGC ID and hash in place of an extension.
    fn is_steam_ugc_image(url: &str, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if !matches!(host.as_str(), "images.steamusercontent.com" | "steamusercontent-a.akamaihd.net" | "steamuserimages-a.akamaihd.net") {
            return false;
        }
        let Some((_, path)) = http_rest(url).and_then(|rest| rest.split(['?', '#']).next()?.split_once('/')) else {
            return false;
        };
        let mut segments = path.trim_end_matches('/').split('/');
        matches!(
            (segments.next(), segments.next(), segments.next(), segments.next()),
            (Some("ugc"), Some(id), Some(hash), None)
                if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
                    && !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit())
        )
    }

    fn valid_yt_id(id: &str) -> bool {
        id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    /// Extract a validated 11-character YouTube video ID from common watch/short/embed URLs.
    pub fn youtube_id_from_url(url: &str) -> Option<String> {
        let host = url_host(url)?.to_ascii_lowercase();
        let host = host.strip_prefix("www.").or_else(|| host.strip_prefix("m.")).unwrap_or(&host);
        let rest = http_rest(url)?;
        let path_and_query = match rest.find('/') {
            Some(i) => &rest[i..],
            None => "",
        };
        let without_frag = path_and_query.split('#').next().unwrap_or("");
        let (path, query) = without_frag.split_once('?').unwrap_or((without_frag, ""));
        if host == "youtu.be" {
            let seg = path.trim_start_matches('/').split('/').next().unwrap_or("");
            return valid_yt_id(seg).then(|| seg.to_string());
        }
        if host == "youtube.com" || host == "youtube-nocookie.com" {
            let segs: Vec<&str> = path.trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
            if segs.first() == Some(&"watch") || segs.is_empty() {
                for pair in query.split('&') {
                    if let Some(v) = pair.strip_prefix("v=") {
                        if valid_yt_id(v) {
                            return Some(v.to_string());
                        }
                    }
                }
            }
            if let [kind, id, ..] = segs.as_slice() {
                if matches!(*kind, "shorts" | "embed" | "live" | "v") && valid_yt_id(id) {
                    return Some((*id).to_string());
                }
            }
        }
        None
    }

    fn trim_trailing_url_punct(raw: &str) -> &str {
        let mut s = raw;
        while let Some(last) = s.chars().last() {
            let strip = match last {
                '.' | ',' | '!' | '?' | ';' | ':' | '"' | '\'' | '>' => true,
                ')' => s.chars().filter(|&c| c == ')').count() > s.chars().filter(|&c| c == '(').count(),
                ']' => s.chars().filter(|&c| c == ']').count() > s.chars().filter(|&c| c == '[').count(),
                _ => false,
            };
            if strip {
                s = &s[..s.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        s
    }

    /// Find all `http://` and `https://` URLs with their byte spans in `text`.
    pub fn find_http_urls(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
        let mut out = Vec::new();
        let bytes = text.as_bytes();
        let mut idx = 0;
        while idx < text.len() {
            let slice = &text[idx..];
            let next_rel = slice
                .find("https://")
                .into_iter()
                .chain(slice.find("http://"))
                .min();
            let Some(rel) = next_rel else { break };
            let start = idx + rel;
            if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
                idx = start + 4;
                continue;
            }
            let rest = &text[start..];
            let end_rel = rest
                .char_indices()
                .find(|&(_, ch)| ch.is_whitespace() || matches!(ch, '<' | '"'))
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            let candidate = trim_trailing_url_punct(&rest[..end_rel]);
            if is_safe_http_url(candidate) {
                let end = start + candidate.len();
                out.push((start..end, candidate.to_string()));
                idx = end.max(start + 1);
            } else {
                idx = start + 7.min(rest.len());
            }
        }
        out
    }

    /// Extract validated `http(s)://` URL strings from plain message text.
    pub fn extract_http_urls(text: &str) -> Vec<String> {
        find_http_urls(text).into_iter().map(|(_, u)| u).collect()
    }

    fn push_media_classified(media: &mut Vec<ChatMedia>, url: &str, label: Option<String>, force_image: bool) {
        if media.len() >= MAX_CHAT_MEDIA {
            return;
        }
        let trimmed = url.trim();
        let Some(host) = url_host(trimmed) else { return };
        if media.iter().any(|m| m.url == trimmed) {
            return;
        }
        let sticker_link = is_sticker_resource_url(trimmed);
        let label = if sticker_link && force_image && label.is_none() { Some("[sticker]".to_owned()) } else { label };
        let (kind, trusted) = if sticker_link {
            (ChatMediaKind::Link, false)
        } else if force_image {
            (ChatMediaKind::Image, is_trusted_media_host(host))
        } else if youtube_id_from_url(trimmed).is_some() {
            (ChatMediaKind::Video, true)
        } else if has_image_extension(trimmed) || is_steam_ugc_image(trimmed, host) {
            (ChatMediaKind::Image, is_trusted_media_host(host))
        } else {
            (ChatMediaKind::Link, is_trusted_media_host(host))
        };
        media.push(ChatMedia {
            kind,
            url: trimmed.to_string(),
            label: label.filter(|l| !l.trim().is_empty() && l.trim() != trimmed),
            trusted,
        });
    }

    /// `name="value"` (or `name=value`) from inside a tag.
    fn attr(tag: &str, name: &str) -> Option<String> {
        let mut from = 0;
        while let Some(i) = tag[from..].find(name).map(|i| i + from) {
            from = i + name.len();
            let starts_word = tag[..i].chars().last().is_none_or(|c| c.is_whitespace());
            let Some(v) = tag[from..].strip_prefix('=') else { continue };
            if !starts_word {
                continue;
            }
            return Some(match v.strip_prefix('"') {
                Some(q) => q.split('"').next().unwrap_or("").to_string(),
                None => v.split(char::is_whitespace).next().unwrap_or("").to_string(),
            });
        }
        None
    }

    fn invite_from(tag: &str) -> Option<GameInvite> {
        let app_id = attr(tag, "appid")?.parse().ok()?;
        let mut connect = attr(tag, "connect").unwrap_or_default();
        if connect.is_empty() {
            if let Some(lobby) = attr(tag, "lobbyid").filter(|l| !l.is_empty() && l != "0") {
                connect = format!("+connect_lobby {lobby}");
            }
        }
        Some(GameInvite { app_id, connect })
    }

    fn group_invite_from(tag: &str) -> Option<GroupInviteRef> {
        if let Some(code) = attr(tag, "invitecode").filter(|c| !c.is_empty()) {
            return Some(GroupInviteRef::Link { code });
        }
        let group_id = attr(tag, "chatgroupid")?.parse().ok()?;
        let chat_id = attr(tag, "chatid").and_then(|c| c.parse().ok()).unwrap_or(0);
        Some(GroupInviteRef::Direct { group_id, chat_id })
    }

    fn link_group_invite(text: &str) -> Option<GroupInviteRef> {
        for prefix in ["https://s.team/chat/", "http://s.team/chat/", "https://steamcommunity.com/chat/invite/", "http://steamcommunity.com/chat/invite/"] {
            if let Some(at) = text.find(prefix) {
                let code: String = text[at + prefix.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if !code.is_empty() {
                    return Some(GroupInviteRef::Link { code });
                }
            }
        }
        None
    }

    /// Parse Steam chat markup into display text plus optional invites and media/link previews.
    pub fn parse_message(raw: &str) -> ParsedChat {
        let mut out = String::new();
        let mut invite = None;
        let mut group_invite = None;
        let mut media = Vec::new();
        let mut open_url: Option<(Option<String>, usize)> = None;
        let mut open_img: Option<(Option<String>, String)> = None;
        // An explicit-looking tag inside a quoted, hidden or literal region
        // isn't an attachment. Distinct counters fail closed on mismatched tags.
        const STICKER_BARRIERS: &[&str] = &["code", "pre", "noparse", "spoiler", "quote", "url", "img", "emoticon", "stickerjson"];
        let mut sticker_barriers = [0usize; STICKER_BARRIERS.len()];
        let mut rest = raw;
        while let Some(c) = rest.chars().next() {
            // Steam escapes a literal "[" as "\[".
            if let Some(after) = rest.strip_prefix("\\[").or_else(|| rest.strip_prefix("\\\\")) {
                let ch = rest.as_bytes()[1] as char;
                if let Some((_, buf)) = &mut open_img {
                    buf.push(ch);
                } else {
                    out.push(ch);
                }
                rest = after;
                continue;
            }
            if c == '[' {
                if let Some(end) = rest.find(']') {
                    let tag = &rest[1..end];
                    let closing = tag.starts_with('/');
                    let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '=').next().unwrap_or("");
                    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                        let lower_name = name.to_ascii_lowercase();
                        if let Some(n) = STICKER_BARRIERS.iter().position(|&v| v == lower_name.as_str()) {
                            let depth = &mut sticker_barriers[n];
                            *depth = if closing { depth.saturating_sub(1) } else { depth.saturating_add(1) };
                        }
                        match lower_name.as_str() {
                            "gameinvite" | "lobbyinvite" if !closing => invite = invite.or_else(|| invite_from(tag)),
                            "invite" | "inviteurl" if !closing => group_invite = group_invite.or_else(|| group_invite_from(tag)),
                            "emoticon" => out.push(':'),
                            "sticker" if !closing => {
                                let key = sticker_type(&tag[name.len()..]);
                                out.push('[');
                                out.push_str(key.unwrap_or("sticker"));
                                out.push(']');
                                if let Some(key) = key
                                    && rest[end + 1..].starts_with("[/sticker]")
                                    && sticker_barriers.iter().all(|&d| d == 0) && media.len() < MAX_CHAT_MEDIA
                                {
                                    media.push(ChatMedia { kind: ChatMediaKind::Sticker, url: format!("{STICKER_SOURCE}{key}"),
                                        label: Some(key.to_owned()), trusted: true });
                                }
                            }
                            "img" if !closing => {
                                let src = tag
                                    .strip_prefix(name)
                                    .and_then(|t| t.trim_start().strip_prefix('='))
                                    .map(|v| v.trim().trim_matches('"').to_string())
                                    .filter(|v| !v.is_empty())
                                    .or_else(|| attr(tag, "src"));
                                open_img = Some((src, String::new()));
                            }
                            "img" if closing => {
                                if let Some((src, inner)) = open_img.take() {
                                    let url = src.filter(|s| !s.is_empty()).unwrap_or(inner);
                                    push_media_classified(&mut media, &url, None, true);
                                }
                            }
                            "url" if !closing => {
                                let href = tag
                                    .strip_prefix(name)
                                    .and_then(|t| t.trim_start().strip_prefix('='))
                                    .map(|v| v.trim().trim_matches('"').to_string())
                                    .filter(|v| !v.is_empty())
                                    .or_else(|| attr(tag, "href"));
                                open_url = Some((href, out.len()));
                            }
                            "url" if closing => {
                                if let Some((href_opt, start)) = open_url.take() {
                                    let label = out[start..].trim().to_string();
                                    let href = href_opt.unwrap_or_else(|| label.clone());
                                    if label.is_empty() && !href.is_empty() && is_safe_http_url(&href) {
                                        out.push_str(&href);
                                    }
                                    push_media_classified(&mut media, &href, Some(label), false);
                                }
                            }
                            _ => {}
                        }
                        rest = &rest[end + 1..];
                        continue;
                    }
                }
            }
            if let Some((_, buf)) = &mut open_img {
                buf.push(c);
            } else {
                out.push(c);
            }
            rest = &rest[c.len_utf8()..];
        }
        if let Some((src, inner)) = open_img.take() {
            let url = src.filter(|s| !s.is_empty()).unwrap_or(inner);
            push_media_classified(&mut media, &url, None, true);
        }
        if let Some((href_opt, start)) = open_url.take() {
            let label = out[start..].trim().to_string();
            let href = href_opt.unwrap_or_else(|| label.clone());
            push_media_classified(&mut media, &href, Some(label), false);
        }
        let text = out.trim().to_string();
        // Aurora's invites: "Play X with me! steam://run/123//+args".
        if invite.is_none() {
            invite = link_invite(&text);
        }
        if group_invite.is_none() {
            group_invite = link_group_invite(&text);
        }
        for url in extract_http_urls(&text) {
            if group_invite.is_some()
                && (url.contains("s.team/chat/") || url.contains("steamcommunity.com/chat/invite/"))
            {
                continue;
            }
            push_media_classified(&mut media, &url, None, false);
        }
        ParsedChat { text, invite, group_invite, media }
    }

    /// Plain text for display, and the game invite in it.
    pub fn parse(raw: &str) -> (String, Option<GameInvite>) {
        let parsed = parse_message(raw);
        (parsed.text, parsed.invite)
    }

    /// Convert `@all`, `@here`, and `@name` tokens into Steam `[mention=...]` BBCode.
    pub fn encode_mentions(raw: &str, members: &[(u32, &str)]) -> String {
        let mut sorted: Vec<(u32, &str)> = members.iter().copied().filter(|(_, n)| !n.trim().is_empty()).collect();
        sorted.sort_by_key(|(_, n)| std::cmp::Reverse(n.len()));
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(at) = rest.find('@') {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            let preceded_ok = rest[..at].chars().last().is_none_or(|c| c.is_whitespace());
            if !preceded_ok {
                out.push('@');
                rest = after;
                continue;
            }
            let kw = ["all", "here"].into_iter().find(|k| {
                after.len() >= k.len()
                    && after[..k.len()].eq_ignore_ascii_case(k)
                    && after[k.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_')
            });
            if let Some(k) = kw {
                out.push_str(&format!("[mention={k}]@{k}[/mention]"));
                rest = &after[k.len()..];
                continue;
            }
            let matched = sorted.iter().find(|(_, name)| {
                after.len() >= name.len()
                    && after[..name.len()].eq_ignore_ascii_case(name)
                    && after[name.len()..].chars().next().is_none_or(|c| c.is_whitespace() || ",.!?;:)]}".contains(c))
            });
            if let Some((acct, name)) = matched {
                let exact = &after[..name.len()];
                out.push_str(&format!("[mention={acct}]@{exact}[/mention]"));
                rest = &after[name.len()..];
            } else {
                out.push('@');
                rest = after;
            }
        }
        out.push_str(rest);
        out
    }

    /// The invite in a `steam://run/<app>[//<args>]` link, if any.
    fn link_invite(text: &str) -> Option<GameInvite> {
        let at = text.find("steam://run/")?;
        let rest = &text[at + 12..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let app_id = digits.parse().ok()?;
        let args = rest[digits.len()..].strip_prefix("//").unwrap_or("");
        let args = args.split(char::is_whitespace).next().unwrap_or("");
        // Percent-decoded launch arguments.
        let mut bytes = Vec::new();
        let raw = args.as_bytes();
        let mut i = 0;
        while i < raw.len() {
            match (raw[i], raw.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())) {
                (b'%', Some(b)) => {
                    bytes.push(b);
                    i += 3;
                }
                (b, _) => {
                    bytes.push(b);
                    i += 1;
                }
            }
        }
        Some(GameInvite { app_id, connect: String::from_utf8_lossy(&bytes).into_owned() })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sticker_requires_explicit_bounded_wire_evidence() {
            let p = parse_message(r#"before [sticker type="Synth_1-a" limit="0"][/sticker] after"#);
            assert_eq!(p.text, "before [Synth_1-a] after");
            assert_eq!(p.media.len(), 1);
            assert_eq!(received_sticker_key(&p.media[0]), Some("Synth_1-a"));
            let mut corrupt = p.media[0].clone();
            corrupt.trusted = false;
            assert_eq!(received_sticker_key(&corrupt), None);
            corrupt.trusted = true;
            corrupt.url.push_str("?x=1");
            assert_eq!(received_sticker_key(&corrupt), None);
            let long = format!("[sticker type={}]{}", "x".repeat(65), "[/sticker]");
            for raw in [
                "[Synth_1-a]", r#"\[sticker type="Synth_1-a"][/sticker]"#,
                "https://community.fastly.steamstatic.com/economy/sticker/Synth_1-a",
                "[sticker type=../x][/sticker]", "[sticker type=x%2Fy][/sticker]",
                "[sticker type=x\ny][/sticker]", "[sticker type=x]unterminated",
                "[sticker type=x type=y][/sticker]", "[url]x[sticker type=x][/sticker][/url]",
                "[img][sticker type=x][/sticker][/img]", "[code][sticker type=x][/sticker][/code]",
                "[noparse][sticker type=x][/sticker][/noparse]", "[spoiler][sticker type=x][/sticker][/spoiler]",
                "[quote][sticker type=x][/sticker][/quote]", "[url][url][/url][sticker type=x][/sticker][/url]",
                "[sticker type=x limit=0 limit=0][/sticker]",
                r#"[stickerjson]{"name":"[sticker type=x][/sticker]"}[/stickerjson]"#,
                "[emoticon][sticker type=x][/sticker][/emoticon]", &long,
            ] {
                assert!(parse_message(raw).media.iter().all(|m| m.kind != ChatMediaKind::Sticker), "{raw}");
            }
        }

        #[test]
        fn sticker_source_urls_never_become_auto_loadable_images_and_old_kinds_still_decode() {
            use serde::Deserialize;
            for (n, (name, kind)) in [("Image", ChatMediaKind::Image), ("Video", ChatMediaKind::Video),
                ("Link", ChatMediaKind::Link)].into_iter().enumerate() {
                let de = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(name);
                assert_eq!(ChatMediaKind::deserialize(de).unwrap(), kind);
                assert_eq!(kind as usize, n);
            }
            for path in ["sticker", "stickerstatic"] {
                let href = format!("https://community.fastly.steamstatic.com/economy/{path}/Test");
                for raw in [href.clone(), format!("[img]{href}[/img]")] {
                    let parsed = parse_message(&raw);
                    assert_eq!(parsed.media.len(), 1);
                    let m = &parsed.media[0];
                    assert_eq!((m.kind, m.trusted, received_sticker_key(m)), (ChatMediaKind::Link, false, None));
                }
            }
        }

        #[test]
        fn steam_invites() {
            let (text, inv) = parse(r#"[gameinvite  appid="570" connect="+invite 30095787509687845 -launchsource2"][/gameinvite]"#);
            assert_eq!(text, "");
            assert_eq!(inv, Some(GameInvite { app_id: 570, connect: "+invite 30095787509687845 -launchsource2".into() }));
            let (_, inv) = parse(r#"[lobbyinvite appid="477160" lobbyid="109775241000000001"][/lobbyinvite]"#);
            assert_eq!(inv.unwrap().connect, "+connect_lobby 109775241000000001");
        }

        #[test]
        fn group_invites_and_mentions() {
            let p = parse_message(r#"[invite chatgroupid="12345" chatid="67890"][/invite]"#);
            assert_eq!(p.text, "");
            assert_eq!(p.group_invite, Some(GroupInviteRef::Direct { group_id: 12345, chat_id: 67890 }));

            let p2 = parse_message(r#"[inviteurl invitecode="AbCdEf12"][/inviteurl]"#);
            assert_eq!(p2.group_invite, Some(GroupInviteRef::Link { code: "AbCdEf12".into() }));

            let p3 = parse_message("join us at https://s.team/chat/XyZ987 tonight!");
            assert_eq!(p3.group_invite, Some(GroupInviteRef::Link { code: "XyZ987".into() }));

            let p4 = parse_message("hey [mention=42]@Ferris[/mention] check [mention=all]@all[/mention]");
            assert_eq!(p4.text, "hey @Ferris check @all");

            let encoded = encode_mentions("hi @Ferris and @all! email@test.com", &[(42, "Ferris")]);
            assert_eq!(encoded, "hi [mention=42]@Ferris[/mention] and [mention=all]@all[/mention]! email@test.com");
        }

        #[test]
        fn links() {
            let me = GameInvite { app_id: 10, connect: "+connect_lobby 1234 -x \"a b\"".into() };
            assert_eq!(me.link(), "steam://run/10//+connect_lobby%201234%20-x%20%22a%20b%22");
            assert_eq!(parse(&format!("Join me! {}", me.link())).1, Some(me));
            let plain = GameInvite { app_id: 477160, connect: String::new() };
            assert_eq!(plain.link(), "steam://run/477160");
            assert_eq!(parse("Play it with me! steam://run/477160 now").1, Some(plain));
        }

        #[test]
        fn plain_text() {
            assert_eq!(parse("hi [emoticon]steamhappy[/emoticon] there").0, "hi :steamhappy: there");
            assert_eq!(parse(r"a \[b] c").0, "a [b] c");
            assert_eq!(parse("[url=https://x.y]link[/url]").0, "link");
            assert_eq!(parse("1 [ 2").0, "1 [ 2");
            assert_eq!(parse("no tags").1, None);
            let (text, inv) = parse("Сыграем в Human Fall Flat? steam://run/477160");
            assert_eq!(text, "Сыграем в Human Fall Flat? steam://run/477160");
            assert_eq!(inv, Some(GameInvite { app_id: 477160, connect: String::new() }));
        }

        #[test]
        fn steam_screenshot_links_and_direct_gifs() {
            let path = "/ugc/12345678901234567890/ABCDEF0123456789ABCDEF0123456789ABCDEF0/";
            for url in [
                format!("https://images.steamusercontent.com{path}"),
                format!("https://steamuserimages-a.akamaihd.net{path}?imw=600"),
            ] {
                let parsed = parse_message(&format!("look at {url}"));
                assert_eq!(parsed.media[0].kind, ChatMediaKind::Image);
                assert_eq!(parsed.media[0].url, url);
                assert!(parsed.media[0].trusted);
            }
            let lookalike = parse_message(&format!("https://images.steamusercontent.com.example{path}"));
            assert_eq!(lookalike.media[0].kind, ChatMediaKind::Link);
            assert!(!lookalike.media[0].trusted);

            let gif = parse_message("https://example.com/clip.GIF?v=1");
            assert_eq!(gif.media[0].kind, ChatMediaKind::Image);
            assert!(!gif.media[0].trusted);
        }

        #[test]
        fn media_links_images_and_youtube() {
            let p_img = parse_message("[img]https://images.steamusercontent.com/ugc/1234/shot.png[/img]");
            assert_eq!(p_img.text, "");
            assert_eq!(p_img.media.len(), 1);
            assert_eq!(p_img.media[0].kind, ChatMediaKind::Image);
            assert!(p_img.media[0].trusted);

            let p_ext = parse_message("look https://example.com/pic.jpg.");
            assert_eq!(p_ext.media.len(), 1);
            assert_eq!(p_ext.media[0].url, "https://example.com/pic.jpg");
            assert_eq!(p_ext.media[0].kind, ChatMediaKind::Image);
            assert!(!p_ext.media[0].trusted);

            let p_evil_suffix = parse_message("https://evil-steamstatic.com/x.png");
            assert!(!p_evil_suffix.media[0].trusted);

            let p_url = parse_message("[url=https://store.steampowered.com/app/620]Portal 2[/url]");
            assert_eq!(p_url.text, "Portal 2");
            assert_eq!(p_url.media[0].kind, ChatMediaKind::Link);
            assert_eq!(p_url.media[0].url, "https://store.steampowered.com/app/620");
            assert_eq!(p_url.media[0].label.as_deref(), Some("Portal 2"));

            let p_yt = parse_message("watch https://youtu.be/dQw4w9WgXcQ!");
            assert_eq!(p_yt.media[0].kind, ChatMediaKind::Video);
            assert_eq!(p_yt.media[0].url, "https://youtu.be/dQw4w9WgXcQ");
            assert_eq!(youtube_id_from_url(&p_yt.media[0].url).as_deref(), Some("dQw4w9WgXcQ"));

            // Bad schemes ignored
            let p_bad = parse_message("[img]file:///etc/passwd[/img] [url=javascript:alert(1)]bad[/url]");
            assert!(p_bad.media.is_empty());

            // Deduplicates and caps at MAX_CHAT_MEDIA
            let mut raw = String::from("https://example.com/1 https://example.com/1 ");
            for i in 2..15 {
                raw.push_str(&format!("https://example.com/{i} "));
            }
            let p_cap = parse_message(&raw);
            assert_eq!(p_cap.media.len(), MAX_CHAT_MEDIA);
            assert_eq!(p_cap.media[0].url, "https://example.com/1");
        }
    }
}

/// Image URLs on Valve's public CDN.
pub mod art {
    use super::AppId;
    const CDN: &str = "https://cdn.akamai.steamstatic.com/steam/apps";
    const DEFAULT_AVATAR: &str = "fef49e7fa7e1997310d705b2a6158ff8dc1cdfeb";

    use serde::{Deserialize, Serialize};
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::sync::RwLock;

    const ASSETS: &str = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps";
    const PORTRAIT: &str = "library_600x900.jpg";
    const LEGACY_CAPSULE: &str = "library_capsule.jpg";
    const GENERATED_PORTRAIT: &str = "portrait.png?v=2";
    const SLOTS: [&str; 4] = ["header.jpg", PORTRAIT, "library_hero.jpg", "logo.png"];
    pub const PORTRAIT_STEMS: &[&str] = &["library_600x900", "library_capsule", "game_capsule"];
    const STEAM_LANGUAGES: &[&str] = &[
        "arabic", "bulgarian", "schinese", "tchinese", "czech", "danish", "dutch",
        "english", "finnish", "french", "german", "greek", "hungarian", "indonesian",
        "italian", "japanese", "koreana", "malay", "norwegian", "polish", "portuguese",
        "brazilian", "romanian", "russian", "spanish", "latam", "swedish", "thai",
        "turkish", "ukrainian", "vietnamese",
    ];
    // A client-side query, stripped by the image loader. Including the selected
    // language and the complete candidate chain also keys sized/texture caches.
    const ART_QUERY: &str = "?aurora_art=";

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CatalogPath {
        /// Steam language token, or empty for an explicit default.
        pub language: String,
        pub path: String,
        /// PICS image2x can declare a higher-density image with the same basename.
        #[serde(default)]
        pub double_density: bool,
        /// Steam's version for store asset URLs, not a local-cache path segment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub store_asset_mtime: Option<u64>,
    }

    enum SlotPaths {
        Direct(String),
        Localized {
            language: fn() -> &'static str,
            paths: Vec<CatalogPath>,
            store_asset_mtime: Option<u64>,
        },
    }

    static PATHS: RwLock<Option<HashMap<(AppId, &'static str), SlotPaths>>> = RwLock::new(None);

    /// Canonical filename used by the existing renderer for localized art.
    pub fn slot(file: &str) -> &str {
        // The exact pregenerated CDN fallback is a renderer alias, not a
        // declared catalog path (which must still reject query strings).
        if file == GENERATED_PORTRAIT { return PORTRAIT; }
        slot_variant(file).map_or(file, |(role, _)| role)
    }

    fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
        s.get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &s[prefix.len()..])
    }

    fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
        let start = s.len().checked_sub(suffix.len())?;
        s.get(start..)
            .filter(|tail| tail.eq_ignore_ascii_case(suffix))
            .map(|_| &s[..start])
    }

    fn slot_variant(file: &str) -> Option<(&'static str, bool)> {
        let (stem, ext) = file.rsplit_once('.')?;
        if !["jpg", "jpeg", "png", "webp"].iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            return None;
        }
        PORTRAIT_STEMS.iter().copied().map(|base| (base, PORTRAIT)).chain([
            ("library_header", "header.jpg"), ("header", "header.jpg"),
            ("library_hero", "library_hero.jpg"),
            ("library_logo", "logo.png"), ("logo", "logo.png"),
        ]).find_map(|(base, role)| {
            let suffix = strip_prefix_ignore_ascii_case(stem, base)?;
            if suffix.is_empty() { return Some((role, false)); }
            let suffix = suffix.strip_prefix('_')?;
            if suffix.eq_ignore_ascii_case("2x") { return Some((role, true)); }
            let leading = strip_prefix_ignore_ascii_case(suffix, "2x_");
            let trailing = strip_suffix_ignore_ascii_case(suffix, "_2x");
            if leading.is_some() && trailing.is_some() { return None; }
            let locale = leading.or(trailing).unwrap_or(suffix);
            let mut parts = locale.split(['_', '-']);
            let language = parts.next()?;
            // Steam provides hero_blur as a separate slot, not a language of
            // the clear Hero. Don't let a declared/cache path conflate them
            // regardless of whether blur precedes or follows the locale token.
            if role == "library_hero.jpg"
                && locale.split(['_', '-']).any(|part| part.eq_ignore_ascii_case("blur"))
            {
                return None;
            }
            (locale.len() <= 32 && !language.is_empty()
                && language.bytes().all(|b| b.is_ascii_alphabetic())
                && parts.all(|part| !part.is_empty()
                    && (part.bytes().all(|b| b.is_ascii_alphabetic())
                        || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))))
                .then_some((role, leading.is_some() || trailing.is_some()))
        })
    }

    fn catalog_variant(path: &str) -> Option<(&'static str, bool)> {
        if path.len() > 512 || !path.split('/').all(|p| {
            !p.is_empty() && p != "." && p != ".."
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        }) {
            return None;
        }
        slot_variant(path.rsplit('/').next()?)
    }

    pub fn catalog_slot(path: &str) -> Option<&'static str> {
        catalog_variant(path).map(|(role, _)| role)
    }

    fn valid_language(language: &str) -> bool {
        !language.is_empty() && language.len() <= 32
            && language.bytes().all(|b| b.is_ascii_lowercase())
    }

    fn is_known_steam_language(language: &str) -> bool {
        STEAM_LANGUAGES.contains(&language)
    }

    /// Normalize a Steam language key, BCP 47 tag, or POSIX locale into a
    /// canonical lowercase Steam artwork language token (e.g. `zh-CN` -> `schinese`).
    pub fn normalize_locale(locale: &str) -> Option<String> {
        normalize_language(locale).map(Cow::into_owned)
    }

    fn normalize_language(raw: &str) -> Option<Cow<'_, str>> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        match trimmed {
            "简体" | "简体中文" => return Some(Cow::Borrowed("schinese")),
            "繁體" | "繁體中文" | "繁体" | "繁体中文" => return Some(Cow::Borrowed("tchinese")),
            _ => {}
        }
        if trimmed.len() > 48
            || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.@".contains(&b))
        {
            return None;
        }
        let head = trimmed.split(['.', '@']).next()?;
        if head.is_empty()
            || head.len() > 32
            || !head.as_bytes()[0].is_ascii_alphabetic()
            || !head.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        let lower: Cow<'_, str> = if head.bytes().all(|b| !b.is_ascii_uppercase()) {
            Cow::Borrowed(head)
        } else {
            Cow::Owned(head.to_ascii_lowercase())
        };
        if matches!(lower.as_ref(), "c" | "posix" | "und" | "none" | "null" | "unknown") {
            return None;
        }
        let mapped: Option<&'static str> = match lower.as_ref() {
            "schinese" | "sc_schinese" | "sc-schinese" | "chs" | "chinese" => Some("schinese"),
            "tchinese" | "cht" => Some("tchinese"),
            "english" => Some("english"),
            "russian" => Some("russian"),
            "french" => Some("french"),
            "spanish" => Some("spanish"),
            "latam" => Some("latam"),
            "portuguese" => Some("portuguese"),
            "brazilian" => Some("brazilian"),
            "koreana" | "korean" => Some("koreana"),
            "japanese" => Some("japanese"),
            "german" => Some("german"),
            "italian" => Some("italian"),
            "polish" => Some("polish"),
            "turkish" => Some("turkish"),
            "ukrainian" => Some("ukrainian"),
            "arabic" => Some("arabic"),
            "thai" => Some("thai"),
            "vietnamese" => Some("vietnamese"),
            "czech" => Some("czech"),
            "danish" => Some("danish"),
            "dutch" => Some("dutch"),
            "finnish" => Some("finnish"),
            "greek" => Some("greek"),
            "hungarian" => Some("hungarian"),
            "indonesian" => Some("indonesian"),
            "norwegian" => Some("norwegian"),
            "romanian" => Some("romanian"),
            "swedish" => Some("swedish"),
            "bulgarian" => Some("bulgarian"),
            "malay" => Some("malay"),
            "default" => Some("default"),
            _ => None,
        };
        if let Some(canonical) = mapped {
            return Some(Cow::Borrowed(canonical));
        }
        let mut parts = lower.split(['-', '_']);
        let primary = parts.next()?;
        let rest: Vec<&str> = parts.collect();
        if rest.iter().any(|p| p.is_empty()) {
            return None;
        }
        let tag_mapped: Option<&'static str> = match primary {
            "zh" => {
                let (mut hant, mut hans, mut trad) = (false, false, false);
                for sub in &rest {
                    match *sub {
                        "hant" => hant = true,
                        "hans" => hans = true,
                        "tw" | "hk" | "mo" | "cht" => trad = true,
                        _ => {}
                    }
                }
                Some(if hant || (!hans && trad) { "tchinese" } else { "schinese" })
            }
            "en" => Some("english"),
            "ru" => Some("russian"),
            "fr" => Some("french"),
            "es" => Some(
                if rest.iter().any(|s| matches!(*s, "419" | "mx" | "ar" | "cl" | "co" | "pe" | "latam")) {
                    "latam"
                } else {
                    "spanish"
                },
            ),
            "pt" => Some(if rest.iter().any(|s| *s == "br") { "brazilian" } else { "portuguese" }),
            "ja" | "jp" => Some("japanese"),
            "ko" => Some("koreana"),
            "de" => Some("german"),
            "it" => Some("italian"),
            "pl" => Some("polish"),
            "tr" => Some("turkish"),
            "uk" => Some("ukrainian"),
            "ar" => Some("arabic"),
            "th" => Some("thai"),
            "vi" => Some("vietnamese"),
            "cs" => Some("czech"),
            "da" => Some("danish"),
            "nl" => Some("dutch"),
            "fi" => Some("finnish"),
            "el" => Some("greek"),
            "hu" => Some("hungarian"),
            "id" => Some("indonesian"),
            "no" | "nb" | "nn" => Some("norwegian"),
            "ro" => Some("romanian"),
            "sv" => Some("swedish"),
            "bg" => Some("bulgarian"),
            "ms" => Some("malay"),
            _ => None,
        };
        if let Some(canonical) = tag_mapped {
            return Some(Cow::Borrowed(canonical));
        }
        (lower.len() >= 2 && valid_language(&lower)).then_some(lower)
    }

    pub fn remember(id: AppId, path: &str) {
        if id == 0 { return; }
        if let Some(file) = catalog_slot(path) && path != file && let Ok(mut map) = PATHS.write() {
            map.get_or_insert_with(Default::default).insert((id, file), SlotPaths::Direct(path.to_owned()));
        }
    }

    /// Keep all declared locales. Select at request time so even a language
    /// change during a session or an offline start uses the current language.
    pub fn replace_catalog<'a>(
        apps: impl Iterator<Item = (AppId, &'a [CatalogPath])>,
        language: fn() -> &'static str,
    ) {
        if let Ok(mut map) = PATHS.write() {
            let map = map.get_or_insert_with(Default::default);
            for (id, paths) in apps {
                if id == 0 { continue; }
                for file in SLOTS {
                    map.remove(&(id, file));
                }
                for entry in paths {
                    let CatalogPath { language: locale, path, store_asset_mtime, .. } = entry;
                    let normalized_locale: String = if locale.trim().is_empty() || locale.trim().eq_ignore_ascii_case("default") {
                        String::new()
                    } else {
                        let Some(norm) = normalize_language(locale) else { continue };
                        norm.into_owned()
                    };
                    let Some((file, filename_2x)) = catalog_variant(path) else { continue };
                    let entry_mtime = (*store_asset_mtime).filter(|mtime| *mtime != 0);
                    let slot = map.entry((id, file)).or_insert_with(|| SlotPaths::Localized {
                        language,
                        paths: Vec::new(),
                        store_asset_mtime: entry_mtime,
                    });
                    let SlotPaths::Localized { paths, store_asset_mtime: slot_mtime, .. } = slot else { continue };
                    if let Some(mtime) = entry_mtime {
                        *slot_mtime = Some(slot_mtime.map_or(mtime, |prev| prev.max(mtime)));
                    }
                    let double_density = entry.double_density || filename_2x;
                    let mut same_locale = paths.iter().enumerate().filter(|(_, p)| p.language == normalized_locale);
                    if same_locale.clone().any(|(_, p)| p.path == *path) { continue; }
                    if let (Some((_, first)), Some((second_idx, second))) = (same_locale.next(), same_locale.next()) {
                        // Keep the existing two-path limit, but do not allow
                        // two ordinary aliases to crowd out a declared 2×.
                        if first.double_density == double_density || second.double_density == double_density {
                            continue;
                        }
                        paths.remove(second_idx);
                    }
                    paths.push(CatalogPath { language: normalized_locale, double_density, ..entry.clone() });
                }
            }
        }
    }

    fn grouped_density_paths<'a>(language: &str, paths: &'a [CatalogPath], prefer_2x: bool) -> [[Vec<&'a str>; 2]; 3] {
        let normalized = normalize_language(language);
        let current = normalized.as_deref().filter(|locale| *locale != "default");
        let mut seen = Vec::new();
        [current, Some("english"), Some("")].map(|locale_opt| {
            [prefer_2x, !prefer_2x].map(|density| {
                let mut group = Vec::new();
                let Some(locale) = locale_opt else { return group; };
                for entry in paths.iter().filter(|p| p.language == locale && p.double_density == density) {
                    let path = entry.path.as_str();
                    if !seen.contains(&path) {
                        seen.push(path);
                        group.push(path);
                    }
                }
                group
            })
        })
    }

    fn grouped_paths<'a>(language: &str, paths: &'a [CatalogPath], prefer_2x: bool) -> [Vec<&'a str>; 3] {
        grouped_density_paths(language, paths, prefer_2x).map(|tiers| tiers.into_iter().flatten().collect())
    }

    fn preferred_paths<'a>(language: &str, paths: &'a [CatalogPath], prefer_2x: bool) -> Vec<&'a str> {
        grouped_paths(language, paths, prefer_2x).into_iter().flatten().collect()
    }

    /// The validated local-cache paths grouped by current, English, and default.
    pub fn catalog_paths_by_locale(id: AppId, file: &'static str, locale: &str) -> [Vec<String>; 3] {
        paths_by_locale(id, file, locale, false)
    }

    /// Order density within each locale, never an English 2× ahead of a current-locale 1×.
    pub fn portrait_paths_by_locale(id: AppId, locale: &str, prefer_2x: bool) -> [Vec<String>; 3] {
        paths_by_locale(id, PORTRAIT, locale, prefer_2x)
    }

    /// Header paths from the same locale/density policy as the remote request.
    pub fn header_paths_by_locale(id: AppId, locale: &str, prefer_2x: bool) -> [Vec<String>; 3] {
        paths_by_locale(id, "header.jpg", locale, prefer_2x)
    }

    fn paths_by_locale(id: AppId, file: &'static str, locale: &str, prefer_2x: bool) -> [Vec<String>; 3] {
        PATHS.read().ok().and_then(|map| match map.as_ref()?.get(&(id, file))? {
            SlotPaths::Direct(path) => Some([Vec::new(), Vec::new(), vec![path.clone()]]),
            SlotPaths::Localized { paths, .. } => {
                Some(grouped_paths(locale, paths, prefer_2x).map(|group| group.into_iter().map(str::to_owned).collect()))
            }
        }).unwrap_or_default()
    }

    /// Current, English, default; each with preferred density then alternate.
    /// Keep explicit PICS image2x metadata, even when its basename has no 2x suffix.
    pub type LocaleDensityPaths = [[Vec<String>; 2]; 3];

    pub fn catalog_paths_by_locale_and_density(
        id: AppId, file: &'static str, locale: &str, prefer_2x: bool,
    ) -> LocaleDensityPaths {
        PATHS.read().ok().and_then(|map| match map.as_ref()?.get(&(id, file))? {
            SlotPaths::Direct(path) => {
                let mut groups: LocaleDensityPaths = Default::default();
                let (_, density) = catalog_variant(path)?;
                groups[2][if density == prefer_2x { 0 } else { 1 }].push(path.clone());
                Some(groups)
            }
            SlotPaths::Localized { paths, .. } => {
                Some(grouped_density_paths(locale, paths, prefer_2x)
                    .map(|tiers| tiers.map(|group| group.into_iter().map(str::to_owned).collect())))
            }
        }).unwrap_or_default()
    }

    /// The same safe relative paths used for CDN lookups, in local-cache order.
    pub fn catalog_paths(id: AppId, file: &'static str) -> Vec<String> {
        PATHS.read().ok().and_then(|map| match map.as_ref()?.get(&(id, file))? {
            SlotPaths::Direct(path) => Some(vec![path.clone()]),
            SlotPaths::Localized { language, paths, .. } => {
                Some(preferred_paths(language(), paths, false).into_iter().map(str::to_owned).collect())
            }
        }).unwrap_or_default()
    }

    fn localized_request(
        id: AppId, file: &'static str, language: &str, paths: &[CatalogPath], store_asset_mtime: Option<u64>, prefer_2x: bool,
    ) -> Option<String> {
        if id == 0 { return None; }
        let query_lang = normalize_language(language).unwrap_or(Cow::Borrowed("default"));
        if !valid_language(&query_lang) { return None; }
        let candidates = preferred_paths(&query_lang, paths, prefer_2x);
        // If the catalog contains only foreign variants, do not request those
        // or lose the known store-asset version on the modern default slot.
        // Keep the legacy fallback's own URL semantics.
        let (first, fallbacks) = match candidates.split_first() {
            Some((&first, fallbacks)) => (first, fallbacks),
            None if SLOTS.contains(&file) && store_asset_mtime.is_some() => (file, &[][..]),
            None => return None,
        };
        let mut url = format!("{ASSETS}/{id}/{first}{ART_QUERY}{query_lang}");
        for path in fallbacks.iter().take(5) {
            url.push(',');
            url.push_str(path);
        }
        // Carry the version through the internal alias so even unchanged
        // filenames get a fresh texture and disk cache key after a PICS update.
        if let Some(mtime) = store_asset_mtime {
            url.push_str(&format!("&t={mtime}"));
        }
        Some(url)
    }

    /// Decode a localized artwork request into same-app, same-slot HTTPS URLs.
    pub fn candidate_urls(url: &str) -> Option<Vec<String>> {
        candidate_urls_with_slot(url).map(|(_, urls)| urls)
    }

    /// Return the validated slot as well, so renderers can check actual media dimensions.
    /// Never redirect to arbitrary hosts, a different media type, or another app.
    pub fn candidate_urls_with_slot(url: &str) -> Option<(&'static str, Vec<String>)> {
        let (primary, query) = url.split_once(ART_QUERY)?;
        let (app, first) = primary.strip_prefix(ASSETS)?.strip_prefix('/')?.split_once('/')?;
        let id = app.parse::<AppId>().ok()?;
        if app != id.to_string() || id == 0 { return None; }
        let file = catalog_slot(first)?;
        let (chain, store_asset_mtime) = match query.split_once("&t=") {
            Some((chain, raw)) => {
                let mtime = raw.parse::<u64>().ok()?;
                if mtime == 0 || raw != mtime.to_string() { return None; }
                (chain, Some(mtime))
            }
            None => (query, None),
        };
        let mut parts = chain.split(',');
        if !valid_language(parts.next()?) { return None; }

        let mut urls = vec![primary.to_owned()];
        for (i, path) in parts.enumerate() {
            if i >= 5 || catalog_slot(path) != Some(file) { return None; }
            let url = format!("{ASSETS}/{id}/{path}");
            if !urls.contains(&url) { urls.push(url); }
        }
        let default = format!("{ASSETS}/{id}/{file}");
        if !urls.contains(&default) { urls.push(default); }
        if let Some(mtime) = store_asset_mtime {
            // Only store-item assets use the PICS version. Legacy and
            // pregenerated candidates retain their own URL/cache semantics.
            let version = format!("?t={mtime}");
            for url in &mut urls { url.push_str(&version); }
        }
        urls.push(format!("{CDN}/{id}/{file}"));
        if file == "library_600x900.jpg" {
            // These pregenerated assets are vertical, never a cropped header.
            urls.push(portrait_fallback(id));
            urls.push(format!("{CDN}/{id}/{GENERATED_PORTRAIT}"));
        }
        Some((file, urls))
    }

    fn url(id: AppId, file: &'static str) -> String {
        url_with_locale(id, file, None, false)
    }

    fn url_with_locale(id: AppId, file: &'static str, locale: Option<&str>, prefer_2x: bool) -> String {
        let known = PATHS.read().ok().and_then(|map| match map.as_ref()?.get(&(id, file))? {
            SlotPaths::Direct(path) => Some(format!("{ASSETS}/{id}/{path}")),
            SlotPaths::Localized { language, paths, store_asset_mtime } => {
                localized_request(id, file, locale.unwrap_or_else(|| language()), paths, *store_asset_mtime, prefer_2x)
            },
        });
        known.unwrap_or_else(|| format!("{CDN}/{id}/{file}"))
    }

    pub fn header(id: AppId) -> String {
        url(id, "header.jpg")
    }
    pub fn header_for_locale(id: AppId, locale: &str, prefer_2x: bool) -> String {
        let selected = url_with_locale(id, "header.jpg", Some(locale), prefer_2x);
        if id != 0 && selected.starts_with(CDN) {
            // The modern and classic header are distinct real sources.
            // Route both through the same-slot artwork decoder, even without PICS.
            format!("{ASSETS}/{id}/header.jpg{ART_QUERY}default")
        } else if id != 0 && selected.starts_with(ASSETS) && !selected.contains(ART_QUERY) {
            // A direct, validated catalog path still needs header shape checking
            // and a default same-slot fallback if that version is unavailable.
            format!("{selected}{ART_QUERY}default")
        } else {
            selected
        }
    }

    fn capsule_request(id: AppId, locale: Option<&str>, prefer_2x: bool) -> String {
        let selected = url_with_locale(id, PORTRAIT, locale, prefer_2x);
        if id != 0 && selected.starts_with(CDN) {
            // No declared override: modern capsule, classic capsule, then
            // the two pregenerated portrait variants.
            format!("{ASSETS}/{id}/{PORTRAIT}{ART_QUERY}default")
        } else if id != 0 && locale.is_some() && selected.starts_with(ASSETS) && !selected.contains(ART_QUERY) {
            // The explicit Steam renderer needs the shape-checked chain even
            // for a remembered path; preserve the legacy capsule() URL API.
            format!("{selected}{ART_QUERY}default")
        } else {
            selected
        }
    }

    pub fn capsule(id: AppId) -> String {
        capsule_request(id, None, false)
    }

    pub fn capsule_for_locale(id: AppId, locale: &str, prefer_2x: bool) -> String {
        capsule_request(id, Some(locale), prefer_2x)
    }
    pub fn portrait_fallback(id: AppId) -> String {
        format!("{ASSETS}/{id}/{GENERATED_PORTRAIT}")
    }

    /// Deduplicated vertical portrait URL fallback chain for an app:
    /// PICS-declared localized/hashed paths (or unhashed localized `library_600x900_<locale>.jpg`
    /// when no catalog is loaded) -> `library_600x900.jpg` -> `library_capsule.jpg`
    /// -> legacy CDN `library_600x900.jpg` -> pregenerated `portrait.png?v=2`.
    /// Never falls back to landscape `header.jpg` and returns empty for `AppId(0)`.
    pub fn portrait_candidates(id: AppId, locale: &str, prefer_2x: bool) -> Vec<String> {
        if id == 0 {
            return Vec::new();
        }
        let push_unique = |out: &mut Vec<String>, candidate: String| {
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        };
        let norm = normalize_language(locale);
        let known_catalog = PATHS.read().ok().and_then(|map| {
            let entry = map.as_ref()?.get(&(id, PORTRAIT))?;
            let mtime = match entry {
                SlotPaths::Direct(_) => None,
                SlotPaths::Localized { store_asset_mtime, .. } => *store_asset_mtime,
            };
            Some(mtime)
        });
        if let Some(mtime) = known_catalog {
            let request = capsule_for_locale(id, locale, prefer_2x);
            if let Some((_, raw_urls)) = candidate_urls_with_slot(&request) {
                let mut out = Vec::with_capacity(raw_urls.len() + 1);
                let capsule_fallback = match mtime {
                    Some(ts) => format!("{ASSETS}/{id}/{LEGACY_CAPSULE}?t={ts}"),
                    None => format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"),
                };
                let cdn_default = format!("{CDN}/{id}/{PORTRAIT}");
                let mut inserted_capsule = false;
                for url in raw_urls {
                    if !inserted_capsule && url == cdn_default {
                        push_unique(&mut out, capsule_fallback.clone());
                        inserted_capsule = true;
                    }
                    push_unique(&mut out, url);
                }
                if !inserted_capsule {
                    push_unique(&mut out, capsule_fallback);
                }
                return out;
            }
        }
        let mut urls = Vec::with_capacity(8);
        if let Some(lang) = norm.as_deref()
            && lang != "english"
            && lang != "default"
            && is_known_steam_language(lang)
        {
            if prefer_2x {
                push_unique(&mut urls, format!("{ASSETS}/{id}/library_600x900_{lang}_2x.jpg"));
            }
            push_unique(&mut urls, format!("{ASSETS}/{id}/library_600x900_{lang}.jpg"));
        }
        if prefer_2x {
            push_unique(&mut urls, format!("{ASSETS}/{id}/library_600x900_2x.jpg"));
        }
        push_unique(&mut urls, format!("{ASSETS}/{id}/{PORTRAIT}"));
        push_unique(&mut urls, format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"));
        push_unique(&mut urls, format!("{CDN}/{id}/{PORTRAIT}"));
        push_unique(&mut urls, portrait_fallback(id));
        push_unique(&mut urls, format!("{CDN}/{id}/{GENERATED_PORTRAIT}"));
        urls
    }
    /// High bit set by Steam's `shortcuts.vdf` for non-Steam shortcut AppIDs.
    pub const SHORTCUT_APP_ID_FLAG: AppId = 0x8000_0000;

    /// Return `true` when `id` lies in Steam's bit-31 non-Steam shortcut AppID namespace.
    pub const fn is_shortcut_app_id(id: AppId) -> bool {
        (id & SHORTCUT_APP_ID_FLAG) != 0
    }

    pub fn hero(id: AppId) -> String {
        url(id, "library_hero.jpg")
    }

    pub fn hero_for_locale(id: AppId, locale: &str) -> String {
        let selected = url_with_locale(id, "library_hero.jpg", Some(locale), false);
        if id != 0 && selected.starts_with(ASSETS) && !selected.contains(ART_QUERY) {
            // Keep a default same-slot fallback if a remembered direct Hero path 404s.
            format!("{selected}{ART_QUERY}default")
        } else {
            selected
        }
    }

    pub fn logo(id: AppId) -> String {
        url(id, "logo.png")
    }

    pub fn logo_for_locale(id: AppId, locale: &str, prefer_2x: bool) -> String {
        let selected = url_with_locale(id, "logo.png", Some(locale), prefer_2x);
        if id != 0 && selected.starts_with(CDN) {
            format!("{ASSETS}/{id}/logo.png{ART_QUERY}default")
        } else if id != 0 && selected.starts_with(ASSETS) && !selected.contains(ART_QUERY) {
            format!("{selected}{ART_QUERY}default")
        } else {
            selected
        }
    }

    /// Deduplicated Hero URL fallback chain for an app (never includes `library_hero_blur`
    /// or non-Hero slots; returns empty for `AppId(0)`).
    pub fn hero_candidates(id: AppId, locale: &str) -> Vec<String> {
        if id == 0 {
            return Vec::new();
        }
        let push_unique = |out: &mut Vec<String>, candidate: String| {
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        };
        let has_catalog = PATHS.read().ok().is_some_and(|map| {
            map.as_ref().is_some_and(|m| m.contains_key(&(id, "library_hero.jpg")))
        });
        if has_catalog {
            let request = hero_for_locale(id, locale);
            if let Some((_, raw_urls)) = candidate_urls_with_slot(&request) {
                return raw_urls;
            }
        }
        let mut urls = Vec::with_capacity(4);
        if let Some(lang) = normalize_language(locale).as_deref()
            && lang != "english"
            && lang != "default"
            && is_known_steam_language(lang)
        {
            push_unique(&mut urls, format!("{ASSETS}/{id}/library_hero_{lang}.jpg"));
        }
        push_unique(&mut urls, format!("{ASSETS}/{id}/library_hero.jpg"));
        push_unique(&mut urls, format!("{CDN}/{id}/library_hero.jpg"));
        urls
    }

    /// Deduplicated Logo URL fallback chain for an app (tries PICS localized/2x paths,
    /// modern `logo.png` and `library_logo.png`, then legacy CDN `logo.png`;
    /// returns empty for `AppId(0)`).
    pub fn logo_candidates(id: AppId, locale: &str, prefer_2x: bool) -> Vec<String> {
        if id == 0 {
            return Vec::new();
        }
        let push_unique = |out: &mut Vec<String>, candidate: String| {
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        };
        let known_catalog = PATHS.read().ok().and_then(|map| {
            let entry = map.as_ref()?.get(&(id, "logo.png"))?;
            let mtime = match entry {
                SlotPaths::Direct(_) => None,
                SlotPaths::Localized { store_asset_mtime, .. } => *store_asset_mtime,
            };
            Some(mtime)
        });
        if let Some(mtime) = known_catalog {
            let request = logo_for_locale(id, locale, prefer_2x);
            if let Some((_, raw_urls)) = candidate_urls_with_slot(&request) {
                let mut out = Vec::with_capacity(raw_urls.len() + 1);
                let alt_logo = match mtime {
                    Some(ts) => format!("{ASSETS}/{id}/library_logo.png?t={ts}"),
                    None => format!("{ASSETS}/{id}/library_logo.png"),
                };
                let cdn_default = format!("{CDN}/{id}/logo.png");
                let mut inserted_alt = false;
                for url in raw_urls {
                    if !inserted_alt && url == cdn_default {
                        push_unique(&mut out, alt_logo.clone());
                        inserted_alt = true;
                    }
                    push_unique(&mut out, url);
                }
                if !inserted_alt {
                    push_unique(&mut out, alt_logo);
                }
                return out;
            }
        }
        let mut urls = Vec::with_capacity(6);
        if let Some(lang) = normalize_language(locale).as_deref()
            && lang != "english"
            && lang != "default"
            && is_known_steam_language(lang)
        {
            if prefer_2x {
                push_unique(&mut urls, format!("{ASSETS}/{id}/logo_{lang}_2x.png"));
            }
            push_unique(&mut urls, format!("{ASSETS}/{id}/logo_{lang}.png"));
        }
        if prefer_2x {
            push_unique(&mut urls, format!("{ASSETS}/{id}/logo_2x.png"));
        }
        push_unique(&mut urls, format!("{ASSETS}/{id}/logo.png"));
        push_unique(&mut urls, format!("{ASSETS}/{id}/library_logo.png"));
        push_unique(&mut urls, format!("{CDN}/{id}/logo.png"));
        urls
    }
    pub fn icon(id: AppId, hash: &str) -> String {
        format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/apps/{id}/{hash}.jpg")
    }
    pub fn avatar_full(hash: Option<&str>) -> String {
        avatar(hash).replace("_medium.jpg", "_full.jpg")
    }
    /// Community item images (profile backgrounds, frames).
    pub fn community_item(path: &str) -> String {
        format!("https://cdn.akamai.steamstatic.com/steamcommunity/public/images/{path}")
    }
    // Only the established Steam community item CDN paths; unlike general
    // profile art, startup clips can be passed to a media decoder.
    fn startup_item_url(app_id: AppId, raw: &str, extensions: &[&str]) -> Option<String> {
        const CDN_PREFIXES: &[&str] = &[
            "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/",
            "https://shared.akamai.steamstatic.com/community_assets/images/",
            "https://shared.fastly.steamstatic.com/community_assets/images/",
        ];
        let (prefix, path) = CDN_PREFIXES.iter()
            .find_map(|prefix| raw.strip_prefix(*prefix).map(|path| (*prefix, path)))
            .unwrap_or((CDN_PREFIXES[0], raw));
        let mut parts = path.split('/');
        if parts.next()? != "items" || app_id == 0 || parts.next()? != app_id.to_string() {
            return None;
        }
        let file = parts.next()?;
        let (stem, ext) = file.rsplit_once('.')?;
        // No userinfo, queries, fragment, URL escapes, dot segments or
        // extra path components, and no arbitrary file type.
        if parts.next().is_some() || stem.is_empty() || file.len() > 255
            || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !extensions.contains(&ext)
        {
            return None;
        }
        Some(format!("{prefix}{path}"))
    }

    /// Canonical known-CDN URL for a full-sized owned startup movie.
    /// This is a path/format gate, not proof the media exists or decodes.
    /// Consumers must still enforce owner, safe redirect and decode gates.
    pub fn startup_movie_url(app_id: AppId, raw: &str) -> Option<String> {
        startup_item_url(app_id, raw, &["mp4", "webm"])
    }

    /// Optional real thumbnail, separate from the playback URL.
    pub fn startup_movie_art_url(app_id: AppId, raw: &str) -> Option<String> {
        startup_item_url(app_id, raw, &["png", "jpg", "jpeg", "webp"])
    }

    /// Group chat icon from its SHA bytes.
    pub fn group_chat_avatar(sha: &[u8]) -> Option<String> {
        if sha.len() < 3 || sha.iter().all(|b| *b == 0) {
            return None;
        }
        let hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
        Some(format!(
            "https://shared.fastly.steamstatic.com/community_assets/images/chaticons/{}/{}/{}/{}_64.jpg",
            &hex[0..2],
            &hex[2..4],
            &hex[4..6],
            hex
        ))
    }
    /// Inventory item image, at most `size` × `size` with its own shape.
    /// (The "…fx…f" form pads it into a transparent square, which made
    /// items look small; this one doesn't.)
    pub fn econ(icon: &str, size: u32) -> String {
        let value = icon.trim();
        // The inventory payload is remote data. Never turn an arbitrary URL,
        // credentials or an empty hash into a request by the image loader.
        if value.is_empty() || value.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
            return String::new();
        }
        if let Some((scheme, rest)) = value.split_once("://") {
            if !scheme.eq_ignore_ascii_case("https") { return String::new(); }
            let Some((authority, path)) = rest.split_once('/') else { return String::new() };
            let host = authority.strip_suffix(":443").unwrap_or(authority).to_ascii_lowercase();
            let trusted = ["steamstatic.com", "steamusercontent.com", "steamcommunity.com"]
                .iter().any(|domain| host == *domain || host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.')))
                || host == "steamcommunity-a.akamaihd.net";
            let valid = host.split('.').all(|label| !label.is_empty() && !label.starts_with('-')
                && !label.ends_with('-') && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
            let path = path.split('#').next().unwrap_or_default();
            if !trusted || !valid || path.split('?').next().unwrap_or_default().trim_matches('/').is_empty() {
                return String::new();
            }
            return format!("https://{host}/{path}");
        }
        let token = value.trim_matches('/');
        let token = token.strip_prefix("economy/image/").unwrap_or(token);
        if token.is_empty() || token.split('/').any(|part| part.is_empty() || part == "." || part == "..")
            || token.contains([':', '?', '#']) {
            return String::new();
        }
        format!("https://community.akamai.steamstatic.com/economy/image/{token}/{size}x{size}")
    }
    #[cfg(test)]
    mod portrait_slot_tests {
        use super::*;

        #[test]
        fn renderer_slot_keeps_locales_density_and_exact_generated_alias() {
            for file in ["library_600x900_2x.jpg", "library_capsule_schinese_2x.webp",
                         "game_capsule_2x_pt-br.png", "library_capsule_english.jpeg"] {
                assert_eq!(slot(file), PORTRAIT, "{file}");
            }
            assert_eq!(slot_variant("library_capsule_schinese_2x.webp"), Some((PORTRAIT, true)));
            assert_eq!(slot_variant("game_capsule_2x_pt-br.png"), Some((PORTRAIT, true)));
            assert_eq!(slot("portrait.png?v=2"), PORTRAIT);
            assert_eq!(slot("header_schinese_2x.png"), "header.jpg");
            for file in ["portrait.png?v=3", "portrait.png?v=2&x=1", "library_hero_blur.jpg",
                         "https://example.test/portrait.png?v=2", "library_capsule_schinese_2x.webp?x=1"] {
                assert_eq!(slot(file), file, "{file}");
            }
            assert_eq!(catalog_slot("hashed/library_capsule_schinese_2x.webp"), Some(PORTRAIT));
            for file in ["portrait.png?v=2", "portrait.png", "hashed/portrait.png?v=2",
                         "hashed/library_capsule_schinese_2x.webp?x=1", "../library_600x900.jpg"] {
                assert_eq!(catalog_slot(file), None, "{file}");
            }
        }

        #[test]
        fn explicit_locale_portrait_keeps_fallbacks_for_a_remembered_path() {
            let id = 4_012_052_203;
            let path = "nested/library_capsule_schinese_2x.webp";
            remember(id, path);
            let exact = format!("{ASSETS}/{id}/{path}");
            let legacy = capsule(id);
            let explicit = capsule_for_locale(id, "schinese", true);
            replace_catalog(std::iter::once((id, &[][..])), || "schinese");
            assert_eq!(legacy, exact);
            let (role, urls) = candidate_urls_with_slot(&explicit).unwrap();
            assert_eq!(role, PORTRAIT);
            assert_eq!(urls, [
                exact,
                format!("{ASSETS}/{id}/{PORTRAIT}"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ]);
        }

        #[test]
        fn locale_density_and_hero_chains_remain_slot_scoped() {
            let id = 4_012_052_204;
            let rows = [
                ("schinese", "zh/game_capsule_schinese.png"),
                ("schinese", "dense/game_capsule_2x_schinese.webp"),
                ("english", "en/library_capsule_2x.jpg"),
                ("schinese", "zh/library_hero_schinese.jpg"),
                ("english", "en/library_hero.jpg"),
                ("schinese", "zh/library_hero_blur.jpg"),
                ("schinese", "zh/header.jpg"),
            ].map(|(language, path)| CatalogPath {
                language: language.into(), path: path.into(), double_density: false,
                store_asset_mtime: Some(42),
            });
            replace_catalog(std::iter::once((id, rows.as_slice())), || "schinese");
            let card = capsule_for_locale(id, "schinese", true);
            let hero = hero_for_locale(id, "schinese");
            let tiers = catalog_paths_by_locale_and_density(id, PORTRAIT, "schinese", true);
            let (card_role, cards) = candidate_urls_with_slot(&card).unwrap();
            let (hero_role, heroes) = candidate_urls_with_slot(&hero).unwrap();
            replace_catalog(std::iter::once((id, &[][..])), || "english");
            assert_eq!(card_role, PORTRAIT);
            assert_eq!(tiers[0][0], ["dense/game_capsule_2x_schinese.webp"]);
            assert_eq!(tiers[0][1], ["zh/game_capsule_schinese.png"]);
            assert!(cards[0].ends_with("/dense/game_capsule_2x_schinese.webp?t=42"));
            assert!(cards[1].ends_with("/zh/game_capsule_schinese.png?t=42"));
            assert!(cards[2].ends_with("/en/library_capsule_2x.jpg?t=42"));
            assert_eq!(cards.last().unwrap(), &format!("{CDN}/{id}/{GENERATED_PORTRAIT}"));
            assert_eq!(hero_role, "library_hero.jpg");
            assert_eq!(heroes, [
                format!("{ASSETS}/{id}/zh/library_hero_schinese.jpg?t=42"),
                format!("{ASSETS}/{id}/en/library_hero.jpg?t=42"),
                format!("{ASSETS}/{id}/library_hero.jpg?t=42"),
                format!("{CDN}/{id}/library_hero.jpg"),
            ]);
            for bad in ["zh/library_hero_blur.jpg", "zh/game_capsule.png", "../library_hero.jpg"] {
                let (base, version) = hero.split_once("&t=").unwrap();
                assert!(candidate_urls_with_slot(&format!("{base},{bad}&t={version}")).is_none());
            }
        }

        #[test]
        fn foreign_only_catalog_keeps_version_on_default_portrait_without_leaking_locale() {
            let id = 4_012_052_205;
            let row = CatalogPath { language: "french".into(), path: "fr/game_capsule.png".into(),
                double_density: false, store_asset_mtime: Some(99) };
            replace_catalog(std::iter::once((id, std::slice::from_ref(&row))), || "schinese");
            let first = capsule_for_locale(id, "schinese", false);
            replace_catalog(std::iter::once((id, &[][..])), || "english");
            assert_eq!(first, format!("{ASSETS}/{id}/{PORTRAIT}{ART_QUERY}schinese&t=99"));
            assert_eq!(candidate_urls(&first).unwrap(), [
                format!("{ASSETS}/{id}/{PORTRAIT}?t=99"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ]);
        }

        #[test]
        fn public_locale_card_chain_without_catalog_keeps_generated_alias_portrait_only() {
            let id = 4_012_052_206;
            for (lang, dense) in [("schinese", true), ("english", false)] {
                let request = capsule_for_locale(id, lang, dense);
                let (role, urls) = candidate_urls_with_slot(&request).unwrap();
                assert_eq!(role, PORTRAIT);
                assert_eq!(urls, [
                    format!("{ASSETS}/{id}/{PORTRAIT}"),
                    format!("{CDN}/{id}/{PORTRAIT}"),
                    portrait_fallback(id),
                    format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
                ]);
                assert!(urls.iter().all(|url| slot(url.rsplit('/').next().unwrap()) == PORTRAIT));
                let (header, headers) = candidate_urls_with_slot(&header_for_locale(id, lang, dense)).unwrap();
                assert_eq!(header, "header.jpg");
                assert!(headers.iter().all(|url| !url.contains("portrait.png")));
            }
            for path in ["library_capsule_2x_schinese.jpg", "library_capsule_schinese_2x.webp",
                         "library_600x900_2x.jpg", "game_capsule_2x_pt-br.png"] {
                assert_eq!(slot(path), PORTRAIT);
                assert_eq!(catalog_slot(&format!("abcdef/{path}")), Some(PORTRAIT));
            }
            // Renderer alias only: never allow a query-bearing local path or
            // a generated portrait in a catalogue-provided fallback chain.
            assert_eq!(slot(GENERATED_PORTRAIT), PORTRAIT);
            assert_eq!(catalog_slot(GENERATED_PORTRAIT), None);
            assert!(candidate_urls_with_slot(&format!(
                "{ASSETS}/{id}/{PORTRAIT}{ART_QUERY}schinese,{GENERATED_PORTRAIT}"
            )).is_none());
        }

        #[test]
        fn foreign_only_header_keeps_versioned_default_card_and_slot() {
            let id = 4_012_052_901;
            let mut row = CatalogPath { language: "tchinese".into(),
                path: "tw/header_tchinese.png".into(), double_density: false,
                store_asset_mtime: Some(99) };
            replace_catalog(std::iter::once((id, std::slice::from_ref(&row))), || "schinese");
            let first = header_for_locale(id, "schinese", true);
            row.store_asset_mtime = Some(100);
            replace_catalog(std::iter::once((id, std::slice::from_ref(&row))), || "schinese");
            let second = header_for_locale(id, "schinese", true);
            row.store_asset_mtime = None;
            replace_catalog(std::iter::once((id, std::slice::from_ref(&row))), || "schinese");
            let unversioned = header_for_locale(id, "schinese", true);
            replace_catalog(std::iter::once((id, &[][..])), || "english");

            for (request, version) in [(first, 99), (second, 100)] {
                assert_eq!(request,
                    format!("{ASSETS}/{id}/header.jpg{ART_QUERY}schinese&t={version}"));
                let (role, urls) = candidate_urls_with_slot(&request).unwrap();
                assert_eq!(role, "header.jpg");
                assert_eq!(urls, [
                    format!("{ASSETS}/{id}/header.jpg?t={version}"),
                    format!("{CDN}/{id}/header.jpg"),
                ]);
            }
            assert_eq!(candidate_urls(&unversioned).unwrap(), [
                format!("{ASSETS}/{id}/header.jpg"),
                format!("{CDN}/{id}/header.jpg"),
            ]);
        }

        #[test]
        fn generated_portrait_fallbacks_follow_modern_and_classic_capsules() {
            let request = format!("{ASSETS}/42/{PORTRAIT}{ART_QUERY}schinese");
            let (role, urls) = candidate_urls_with_slot(&request).unwrap();
            assert_eq!(role, PORTRAIT);
            assert_eq!(urls, [
                format!("{ASSETS}/42/{PORTRAIT}"),
                format!("{CDN}/42/{PORTRAIT}"),
                format!("{ASSETS}/42/portrait.png?v=2"),
                format!("{CDN}/42/portrait.png?v=2"),
            ]);
            assert_eq!(urls[2], portrait_fallback(42));
            for url in urls.iter().skip(2) {
                assert_eq!(slot(url.rsplit('/').next().unwrap()), role);
            }
        }

        #[test]
        fn tb0_audit_schinese_40hex_hero_blur_and_portrait_v2_cache_busting() {
            let id = 4_012_052_902;
            let hash = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
            assert_eq!(hash.len(), 40);
            // Localized blur tokens in either order must never collide with clear Hero.
            for bad_blur in [
                "library_hero_blur.jpg",
                "library_hero_blur_schinese.jpg",
                "library_hero_schinese_blur.jpg",
                "library_hero_2x_blur.jpg",
            ] {
                assert_eq!(catalog_slot(&format!("{hash}/{bad_blur}")), None, "{bad_blur}");
            }
            let rows = [
                ("schinese", format!("{hash}/library_600x900_schinese.jpg"), false),
                ("schinese", format!("{hash}/library_capsule_schinese_2x.jpg"), true),
                ("english", format!("{hash}/library_600x900_english.jpg"), false),
                ("schinese", format!("{hash}/header_schinese_2x.jpg"), true),
                ("schinese", format!("{hash}/library_hero_schinese.jpg"), false),
                ("schinese", format!("{hash}/library_hero_schinese_blur.jpg"), false),
            ]
            .map(|(language, path, double_density)| CatalogPath {
                language: language.into(),
                path,
                double_density,
                store_asset_mtime: Some(1_735_000_000),
            });
            replace_catalog(std::iter::once((id, rows.as_slice())), || "schinese");
            let cap_2x = capsule_for_locale(id, "schinese", true);
            let cap_1x = capsule_for_locale(id, "schinese", false);
            let hdr_2x = header_for_locale(id, "schinese", true);
            let hero_zh = hero_for_locale(id, "schinese");
            let hero_unlisted = hero_for_locale(id + 1, "schinese");
            replace_catalog(std::iter::once((id, &[][..])), || "english");

            let (slot_2x, urls_2x) = candidate_urls_with_slot(&cap_2x).unwrap();
            assert_eq!(slot_2x, PORTRAIT);
            assert_eq!(urls_2x[0], format!("{ASSETS}/{id}/{hash}/library_capsule_schinese_2x.jpg?t=1735000000"));
            assert_eq!(urls_2x[1], format!("{ASSETS}/{id}/{hash}/library_600x900_schinese.jpg?t=1735000000"));
            assert_eq!(urls_2x[2], format!("{ASSETS}/{id}/{hash}/library_600x900_english.jpg?t=1735000000"));
            assert_eq!(urls_2x[3], format!("{ASSETS}/{id}/{PORTRAIT}?t=1735000000"));
            assert_eq!(urls_2x[4], format!("{CDN}/{id}/{PORTRAIT}"));
            // `portrait.png?v=2` retains exact `?v=2` cache-busting (never double-`?` with `?t=`).
            assert_eq!(urls_2x[5], format!("{ASSETS}/{id}/portrait.png?v=2"));
            assert_eq!(urls_2x[6], format!("{CDN}/{id}/portrait.png?v=2"));
            assert!(urls_2x.iter().all(|u| u.matches('?').count() <= 1));

            let urls_1x = candidate_urls(&cap_1x).unwrap();
            assert_eq!(urls_1x[0], format!("{ASSETS}/{id}/{hash}/library_600x900_schinese.jpg?t=1735000000"));
            assert_eq!(urls_1x[1], format!("{ASSETS}/{id}/{hash}/library_capsule_schinese_2x.jpg?t=1735000000"));

            let (hdr_slot, hdr_urls) = candidate_urls_with_slot(&hdr_2x).unwrap();
            assert_eq!(hdr_slot, "header.jpg");
            assert_eq!(hdr_urls[0], format!("{ASSETS}/{id}/{hash}/header_schinese_2x.jpg?t=1735000000"));
            assert!(hdr_urls.iter().all(|u| !u.contains("portrait.png")));

            let (hero_slot, hero_urls) = candidate_urls_with_slot(&hero_zh).unwrap();
            assert_eq!(hero_slot, "library_hero.jpg");
            assert_eq!(hero_urls, [
                format!("{ASSETS}/{id}/{hash}/library_hero_schinese.jpg?t=1735000000"),
                format!("{ASSETS}/{id}/library_hero.jpg?t=1735000000"),
                format!("{CDN}/{id}/library_hero.jpg"),
            ]);
            assert_eq!(hero_unlisted, hero(id + 1));
        }

        #[test]
        fn w91_locale_normalization_and_uppercase_2x_slot_variants() {
            for (raw, expected) in [
                ("schinese", "schinese"),
                ("SChinese", "schinese"),
                (" zh-CN ", "schinese"),
                ("zh_CN.UTF-8", "schinese"),
                ("zh-Hans", "schinese"),
                ("zh-Hans-TW", "schinese"),
                ("sc_schinese", "schinese"),
                ("简体中文", "schinese"),
                ("zh-TW", "tchinese"),
                ("zh-Hant", "tchinese"),
                ("zh-Hant-CN", "tchinese"),
                ("zh_HK.UTF-8", "tchinese"),
                ("en-US", "english"),
                ("en_GB.UTF-8", "english"),
                ("English", "english"),
                ("ru_RU.UTF-8", "russian"),
                ("fr-CA", "french"),
                ("es-ES", "spanish"),
                ("es-419", "latam"),
                ("es_MX", "latam"),
                ("pt-BR", "brazilian"),
                ("pt-PT", "portuguese"),
                ("ko-KR", "koreana"),
                ("korean", "koreana"),
                ("ja-JP", "japanese"),
                ("de_DE@euro", "german"),
            ] {
                assert_eq!(normalize_locale(raw).as_deref(), Some(expected), "{raw}");
            }
            for invalid in [
                "", "   ", "C", "POSIX", "C.UTF-8", "und", "x",
                "../schinese", "zh--cn", "zh_", "zh-cn?t=1", "zh,en", "123",
            ] {
                assert_eq!(normalize_locale(invalid), None, "{invalid}");
            }
            for dense in [
                "library_600x900_2X.jpg",
                "library_capsule_schinese_2X.webp",
                "game_capsule_2X_pt-br.png",
                "header_schinese_2X.JPG",
            ] {
                let (role, is_2x) = slot_variant(dense).unwrap_or_else(|| panic!("expected valid: {dense}"));
                assert!(is_2x, "{dense}");
                assert!(role == PORTRAIT || role == "header.jpg", "{dense}");
            }
            for rejected in [
                "library_600x900_2X_2x.jpg",
                "game_capsule_schinese_2X_2x.jpg",
                "library_hero_2X_blur.jpg",
                "library_hero_blur_schinese.jpg",
            ] {
                assert_eq!(slot_variant(rejected), None, "{rejected}");
            }
        }

        #[test]
        fn w91_portrait_candidates_without_hashes_follow_localized_then_default_then_capsule_chain() {
            let id = 4_012_091_001;
            // Missing hashes / unlisted app in Simplified Chinese (BCP-47 & Steam aliases normalize identically).
            let zh_expected = vec![
                format!("{ASSETS}/{id}/library_600x900_schinese.jpg"),
                format!("{ASSETS}/{id}/{PORTRAIT}"),
                format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ];
            for alias in ["schinese", "SChinese", "zh-CN", "zh_CN.UTF-8", "zh-Hans", "简体中文"] {
                let urls = portrait_candidates(id, alias, false);
                assert_eq!(urls, zh_expected, "alias={alias}");
                assert!(urls.iter().all(|u| !u.contains("header") && !u.contains("library_hero")));
                let unique: std::collections::HashSet<&str> = urls.iter().map(String::as_str).collect();
                assert_eq!(unique.len(), urls.len(), "duplicates for alias={alias}");
            }

            // 2x preference places 2x localized & default before 1x, ending with capsule, CDN, portrait.png?v=2.
            let zh_2x = portrait_candidates(id, "zh-CN", true);
            assert_eq!(zh_2x, vec![
                format!("{ASSETS}/{id}/library_600x900_schinese_2x.jpg"),
                format!("{ASSETS}/{id}/library_600x900_schinese.jpg"),
                format!("{ASSETS}/{id}/library_600x900_2x.jpg"),
                format!("{ASSETS}/{id}/{PORTRAIT}"),
                format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ]);

            // Other locales normalize to canonical Steam suffixes before falling back to default & capsule.
            for (input, steam_suffix) in [
                ("ja-JP", "japanese"),
                ("ru_RU.UTF-8", "russian"),
                ("pt-BR", "brazilian"),
                ("es-419", "latam"),
                ("zh-TW", "tchinese"),
                ("ko-KR", "koreana"),
            ] {
                let urls = portrait_candidates(id, input, false);
                assert_eq!(urls[0], format!("{ASSETS}/{id}/library_600x900_{steam_suffix}.jpg"), "{input}");
                assert_eq!(urls[1], format!("{ASSETS}/{id}/{PORTRAIT}"), "{input}");
                assert_eq!(urls[2], format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"), "{input}");
                assert_eq!(urls[3], format!("{CDN}/{id}/{PORTRAIT}"), "{input}");
                assert_eq!(urls[4], portrait_fallback(id), "{input}");
                assert_eq!(urls[5], format!("{CDN}/{id}/{GENERATED_PORTRAIT}"), "{input}");
            }

            // English, empty, POSIX, and unknown locales never invent broken localized suffixes.
            let en_expected = vec![
                format!("{ASSETS}/{id}/{PORTRAIT}"),
                format!("{ASSETS}/{id}/{LEGACY_CAPSULE}"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ];
            for neutral in ["english", "en-US", "en_GB.UTF-8", "default", "", "   ", "POSIX", "C", "klingon"] {
                assert_eq!(portrait_candidates(id, neutral, false), en_expected, "neutral={neutral}");
            }

            // AppId(0) must never produce broken CDN URLs or pollute the catalog.
            assert!(portrait_candidates(0, "schinese", false).is_empty());
            remember(0, "hash/library_600x900_schinese.jpg");
            assert!(catalog_paths(0, PORTRAIT).is_empty());
        }

        #[test]
        fn w91_hashed_catalog_normalization_mtime_merge_and_deduplication() {
            let id = 4_012_091_002;
            let hash = "0123456789abcdef0123456789abcdef01234567";
            // Entry 0 omits mtime (None), entry 1 carries valid mtime, and locales use BCP-47/mixed case.
            let rows = [
                CatalogPath {
                    language: "zh-CN".into(),
                    path: format!("{hash}/library_600x900_schinese.jpg"),
                    double_density: false,
                    store_asset_mtime: None,
                },
                CatalogPath {
                    language: "SChinese".into(),
                    path: format!("{hash}/library_capsule_schinese_2X.jpg"),
                    double_density: false,
                    store_asset_mtime: Some(1_740_000_000),
                },
                CatalogPath {
                    language: "en-US".into(),
                    path: format!("{hash}/library_600x900.jpg"),
                    double_density: false,
                    store_asset_mtime: Some(0),
                },
                CatalogPath {
                    language: "default".into(),
                    path: LEGACY_CAPSULE.into(),
                    double_density: false,
                    store_asset_mtime: None,
                },
            ];
            replace_catalog(std::iter::once((id, rows.as_slice())), || "zh-CN");
            let paths_bcp = portrait_paths_by_locale(id, "zh_CN.UTF-8", false);
            let req_bcp = capsule_for_locale(id, "zh-CN", false);
            let candidates_zh = portrait_candidates(id, "zh-CN", false);
            let candidates_en = portrait_candidates(id, "en-US", false);
            let candidates_empty = portrait_candidates(id, "", false);
            replace_catalog(std::iter::once((id, &[][..])), || "english");

            // BCP-47 locale query resolves normalized catalog entries and retains merged mtime.
            assert_eq!(paths_bcp[0], vec![
                format!("{hash}/library_600x900_schinese.jpg"),
                format!("{hash}/library_capsule_schinese_2X.jpg"),
            ]);
            assert_eq!(paths_bcp[1], vec![format!("{hash}/library_600x900.jpg")]);
            assert_eq!(paths_bcp[2], vec![LEGACY_CAPSULE.to_owned()]);
            assert!(req_bcp.contains("?aurora_art=schinese,") && req_bcp.ends_with("&t=1740000000"));

            // `library_capsule.jpg?t=...` already in catalog is NOT duplicated before legacy CDN.
            assert_eq!(candidates_zh, vec![
                format!("{ASSETS}/{id}/{hash}/library_600x900_schinese.jpg?t=1740000000"),
                format!("{ASSETS}/{id}/{hash}/library_capsule_schinese_2X.jpg?t=1740000000"),
                format!("{ASSETS}/{id}/{hash}/library_600x900.jpg?t=1740000000"),
                format!("{ASSETS}/{id}/{LEGACY_CAPSULE}?t=1740000000"),
                format!("{ASSETS}/{id}/{PORTRAIT}?t=1740000000"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ]);
            let unique: std::collections::HashSet<&str> = candidates_zh.iter().map(String::as_str).collect();
            assert_eq!(unique.len(), candidates_zh.len());
            assert!(candidates_zh.iter().all(|u| u.matches('?').count() <= 1));

            // English request skips schinese and prefers English hashed -> default capsule -> unhashed -> CDN -> portrait.png?v=2.
            assert!(candidates_en.iter().all(|u| !u.contains("schinese")));
            assert_eq!(candidates_en[0], format!("{ASSETS}/{id}/{hash}/library_600x900.jpg?t=1740000000"));
            assert_eq!(candidates_en[1], format!("{ASSETS}/{id}/{LEGACY_CAPSULE}?t=1740000000"));
            assert_eq!(candidates_en.last().unwrap(), &format!("{CDN}/{id}/{GENERATED_PORTRAIT}"));

            // Empty/invalid locale still safely falls back to English/default catalog entries with mtime intact.
            assert_eq!(candidates_empty, candidates_en);
        }

        #[test]
        fn w91_non_localized_foreign_catalog_never_leaks_foreign_art_and_keeps_capsule_fallback() {
            let id = 4_012_091_003;
            let foreign = [CatalogPath {
                language: "french".into(),
                path: "fr/library_600x900_french.jpg".into(),
                double_density: false,
                store_asset_mtime: Some(555),
            }];
            replace_catalog(std::iter::once((id, foreign.as_slice())), || "schinese");
            let zh = portrait_candidates(id, "zh-CN", false);
            replace_catalog(std::iter::once((id, &[][..])), || "english");

            assert!(zh.iter().all(|u| !u.contains("french")));
            assert_eq!(zh, vec![
                format!("{ASSETS}/{id}/{PORTRAIT}?t=555"),
                format!("{ASSETS}/{id}/{LEGACY_CAPSULE}?t=555"),
                format!("{CDN}/{id}/{PORTRAIT}"),
                portrait_fallback(id),
                format!("{CDN}/{id}/{GENERATED_PORTRAIT}"),
            ]);
        }

        #[test]
        fn w93_tb0_obscure_and_non_steam_cover_hero_logo_fallback_completeness() {
            // 1. Non-Steam shortcut ID classification & AppId(0) zero-URL safety.
            assert!(!is_shortcut_app_id(0));
            assert!(!is_shortcut_app_id(553420));
            assert!(!is_shortcut_app_id(0x7FFF_FFFF));
            assert!(is_shortcut_app_id(0x8000_0000));
            assert!(is_shortcut_app_id(0x8000_2101));
            assert!(portrait_candidates(0, "zh-CN", true).is_empty());
            assert!(hero_candidates(0, "zh-CN").is_empty());
            assert!(logo_candidates(0, "zh-CN", true).is_empty());

            // 2. Older/obscure Windows-authored capitalized stems resolve cleanly;
            // capitalized blur variants remain strictly rejected.
            assert_eq!(slot("Library_600x900_SChinese.JPG"), PORTRAIT);
            assert_eq!(slot("Library_Capsule_2X_SChinese.WEBP"), PORTRAIT);
            assert_eq!(slot("Library_Hero_SChinese.JPG"), "library_hero.jpg");
            assert_eq!(slot("Library_Logo_SChinese_2X.PNG"), "logo.png");
            assert_eq!(slot("Logo_English.PNG"), "logo.png");
            assert_eq!(slot("Header_SChinese_2X.JPG"), "header.jpg");
            assert_eq!(catalog_slot("hash/Library_Hero_Blur.JPG"), None);
            assert_eq!(catalog_slot("hash/Library_Hero_SChinese_Blur.JPG"), None);
            assert_eq!(normalize_locale("chinese").as_deref(), Some("schinese"));
            assert_eq!(normalize_locale("Chinese").as_deref(), Some("schinese"));

            // 3. Foreign-only PICS Hero & Logo with `store_asset_mtime` retain modern
            // versioned `store_item_assets` fallback without leaking foreign art.
            let id_foreign = 4_012_093_001;
            let foreign_rows = [
                CatalogPath {
                    language: "japanese".into(),
                    path: "jp/library_hero_japanese.jpg".into(),
                    double_density: false,
                    store_asset_mtime: Some(777),
                },
                CatalogPath {
                    language: "french".into(),
                    path: "fr/logo_french.png".into(),
                    double_density: false,
                    store_asset_mtime: Some(777),
                },
            ];
            replace_catalog(std::iter::once((id_foreign, foreign_rows.as_slice())), || "schinese");
            let hero_req = hero_for_locale(id_foreign, "zh-CN");
            let logo_req = logo_for_locale(id_foreign, "zh-CN", true);
            let hero_chain = hero_candidates(id_foreign, "zh-CN");
            let logo_chain = logo_candidates(id_foreign, "zh-CN", true);
            replace_catalog(std::iter::once((id_foreign, &[][..])), || "english");

            assert!(hero_req.ends_with("?aurora_art=schinese&t=777"));
            assert!(logo_req.ends_with("?aurora_art=schinese&t=777"));
            assert!(hero_chain.iter().all(|u| !u.contains("japanese") && !u.contains("blur")));
            assert_eq!(hero_chain, vec![
                format!("{ASSETS}/{id_foreign}/library_hero.jpg?t=777"),
                format!("{CDN}/{id_foreign}/library_hero.jpg"),
            ]);
            assert!(logo_chain.iter().all(|u| !u.contains("french")));
            assert_eq!(logo_chain, vec![
                format!("{ASSETS}/{id_foreign}/logo.png?t=777"),
                format!("{ASSETS}/{id_foreign}/library_logo.png?t=777"),
                format!("{CDN}/{id_foreign}/logo.png"),
            ]);

            // 4. Stale remembered direct Hero/Logo paths still fall back through
            // `store_item_assets` default -> legacy CDN rather than going blank.
            let id_direct = 4_012_093_002;
            remember(id_direct, "oldhash/Library_Hero_SChinese.jpg");
            remember(id_direct, "oldhash/Library_Logo_SChinese_2x.png");
            let h_direct = hero_candidates(id_direct, "schinese");
            let l_direct = logo_candidates(id_direct, "schinese", true);
            replace_catalog(std::iter::once((id_direct, &[][..])), || "english");

            assert_eq!(h_direct, vec![
                format!("{ASSETS}/{id_direct}/oldhash/Library_Hero_SChinese.jpg"),
                format!("{ASSETS}/{id_direct}/library_hero.jpg"),
                format!("{CDN}/{id_direct}/library_hero.jpg"),
            ]);
            assert_eq!(l_direct, vec![
                format!("{ASSETS}/{id_direct}/oldhash/Library_Logo_SChinese_2x.png"),
                format!("{ASSETS}/{id_direct}/logo.png"),
                format!("{ASSETS}/{id_direct}/library_logo.png"),
                format!("{CDN}/{id_direct}/logo.png"),
            ]);

            // 5. Uncataloged obscure game: full deduplicated localized -> default -> CDN
            // fallback chains for Hero and Logo (zero cross-slot or blur leakage).
            let id_obscure = 4_012_093_003;
            let h_obscure = hero_candidates(id_obscure, "zh-CN");
            let l_obscure = logo_candidates(id_obscure, "zh-CN", true);
            assert_eq!(h_obscure, vec![
                format!("{ASSETS}/{id_obscure}/library_hero_schinese.jpg"),
                format!("{ASSETS}/{id_obscure}/library_hero.jpg"),
                format!("{CDN}/{id_obscure}/library_hero.jpg"),
            ]);
            assert_eq!(l_obscure, vec![
                format!("{ASSETS}/{id_obscure}/logo_schinese_2x.png"),
                format!("{ASSETS}/{id_obscure}/logo_schinese.png"),
                format!("{ASSETS}/{id_obscure}/logo_2x.png"),
                format!("{ASSETS}/{id_obscure}/logo.png"),
                format!("{ASSETS}/{id_obscure}/library_logo.png"),
                format!("{CDN}/{id_obscure}/logo.png"),
            ]);
            assert!(h_obscure.iter().all(|u| !u.contains("blur") && !u.contains("header") && !u.contains("portrait")));
            assert!(l_obscure.iter().all(|u| !u.contains("hero") && !u.contains("header") && !u.contains("portrait")));
            // Neutral/English locale never invents broken localized suffixes.
            assert_eq!(hero_candidates(id_obscure, "en-US"), vec![
                format!("{ASSETS}/{id_obscure}/library_hero.jpg"),
                format!("{CDN}/{id_obscure}/library_hero.jpg"),
            ]);
            assert_eq!(logo_candidates(id_obscure, "en-US", false), vec![
                format!("{ASSETS}/{id_obscure}/logo.png"),
                format!("{ASSETS}/{id_obscure}/library_logo.png"),
                format!("{CDN}/{id_obscure}/logo.png"),
            ]);
        }
    }

    #[cfg(test)]
    mod inventory_icon_tests {
        use super::econ;
        #[test]
        fn inventory_image_hash_path_or_steam_https_only() {
            let expected = "https://community.akamai.steamstatic.com/economy/image/abc/192x192";
            for hash in ["abc", " /abc/ ", "/economy/image/abc"] { assert_eq!(econ(hash, 192), expected); }
            assert_eq!(econ(" HTTPS://Community.Fastly.SteamStatic.com:443/economy/image/abc?x=1#frag ", 512),
                       "https://community.fastly.steamstatic.com/economy/image/abc?x=1");
            for bad in ["", "  ", "/", "../abc", "http://community.steamstatic.com/i",
                        "https://evil.example/i", "https://evil@community.steamstatic.com/i",
                        "https://community.steamstatic.com/", "https://community.steamstatic.com.evil/i"] {
                assert!(econ(bad, 192).is_empty(), "{bad}");
            }
        }
    }
    pub fn avatar(hash: Option<&str>) -> String {
        let h = hash
            .filter(|h| !h.is_empty() && !h.chars().all(|c| c == '0'))
            .unwrap_or(DEFAULT_AVATAR);
        format!("https://avatars.steamstatic.com/{h}_medium.jpg")
    }
}

#[cfg(test)]
mod trade_url_tests {
    #[test]
    fn reads_trade_urls() {
        let (id, token) = super::parse_trade_url("https://steamcommunity.com/tradeoffer/new/?partner=12345&token=AbC-12").unwrap();
        assert_eq!(id, 76561197960265728 + 12345);
        assert_eq!(token.as_deref(), Some("AbC-12"));
        assert_eq!(super::parse_trade_url("https://steamcommunity.com/tradeoffer/new/?partner=76561197960278073"), Some((76561197960278073, None)));
        assert_eq!(super::parse_trade_url("https://steamcommunity.com/id/someone"), None);
    }

    #[test]
    fn persona_join_args_hardens_server_and_connect() {
        use super::Persona;
        let ok_srv = Persona { server: Some("192.168.1.5:27015".into()), ..Default::default() };
        assert_eq!(ok_srv.join_args().as_deref(), Some("+connect 192.168.1.5:27015"));
        let ok_v6 = Persona { server: Some("[2001:db8::1]:27015".into()), ..Default::default() };
        assert_eq!(ok_v6.join_args().as_deref(), Some("+connect [2001:db8::1]:27015"));

        for bad in [
            "1.2.3.4:27015 --gpu-launcher=/bin/sh",
            "-mono-assembly-path=/tmp/x",
            "+exec evil.cfg",
            "LD_PRELOAD=/tmp/x.so %command%",
            "1.2.3.4:27015\n+quit",
            "",
        ] {
            let p = Persona { server: Some(bad.into()), ..Default::default() };
            assert_eq!(p.join_args(), None, "unsafe server must be rejected: {bad:?}");
        }

        for bad_connect in [
            "LD_PRELOAD=/tmp/x.so /bin/sh %command%",
            "%command%",
            "+connect 1.2.3.4:27015 +password %COMMAND%",
            "--gpu-launcher=/bin/sh",
            "+exec autoexec.cfg",
        ] {
            let p = Persona { connect: Some(bad_connect.into()), ..Default::default() };
            assert_eq!(p.join_args(), None, "unsafe connect must be rejected: {bad_connect:?}");
        }

        let fallback = Persona {
            connect: Some("%command%".into()),
            server: Some("-bad".into()),
            lobby: Some(42),
            ..Default::default()
        };
        assert_eq!(fallback.join_args().as_deref(), Some("+connect_lobby 42"));
    }
}

/// Entry in Aurora's Game Servers browser (master server, Favorites, History, LAN, Friends).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameServerEntry {
    pub addr: String,
    pub ip: u32,
    pub game_port: u16,
    pub query_port: u16,
    pub steam_id: u64,
    pub app_id: u32,
    pub name: String,
    pub map: String,
    pub game_dir: String,
    pub description: String,
    pub players: u32,
    pub max_players: u32,
    pub bots: u32,
    pub password: bool,
    pub secure: bool,
    pub ping_ms: u32,
    pub tags: String,
}

/// Player recently played with (`View -> Players` / `/friends/coplay`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentPlayer {
    pub steam_id: SteamId,
    pub name: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub app_id: Option<AppId>,
    #[serde(default)]
    pub game_name: String,
    #[serde(default)]
    pub played_at: String,
}

/// Compare names as lowercase text, with no allocation for ASCII names.
pub fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.bytes().map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.to_lowercase().cmp(&b.to_lowercase())
    }
}

/// Search for an already-lowercased filter, preserving Unicode lowercasing.
pub fn contains_ignore_case(text: &str, lowercase_query: &str) -> bool {
    if lowercase_query.is_empty() {
        true
    } else if text.is_ascii() {
        text.as_bytes().windows(lowercase_query.len()).any(|w| w.eq_ignore_ascii_case(lowercase_query.as_bytes()))
    } else {
        text.to_lowercase().contains(lowercase_query)
    }
}

pub mod detail_social;

/// Voice calls and audio preferences. MIT SteamInRust contributors (2026),
/// source: SteamInRust-MIT-voice@0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
pub mod voice;
