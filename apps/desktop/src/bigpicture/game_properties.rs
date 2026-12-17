//! Steam Game Mode 8-tab Game Properties state model.
//!
//! Covers full 8-tab parity for Game -> Properties:
//! 1. General
//! 2. Compatibility
//! 3. Updates
//! 4. Installed Files
//! 5. Betas
//! 6. Controller
//! 7. DLC
//! 8. Customization (strictly Aurora local metadata; never mutates Steam VDF)
//!
//! Provides D-pad tab cycling, strongly typed per-tab state structs, draft/revert
//! dirty tracking, signed DLC disk-delta calculations, and per-AppID isolation.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Ordered list of all 8 Steam Game Mode Game Properties tabs.
pub(crate) const ALL_TABS: [GamePropertyTab; 8] = [
    GamePropertyTab::General,
    GamePropertyTab::Compatibility,
    GamePropertyTab::Updates,
    GamePropertyTab::InstalledFiles,
    GamePropertyTab::Betas,
    GamePropertyTab::Controller,
    GamePropertyTab::Dlc,
    GamePropertyTab::Customization,
];

/// Tabs in the Steam Game Mode Game -> Properties sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum GamePropertyTab {
    #[default]
    General,
    Compatibility,
    Updates,
    InstalledFiles,
    Betas,
    Controller,
    Dlc,
    Customization,
}

impl GamePropertyTab {
    /// Ordered list of all 8 tabs.
    pub(crate) const ALL_TABS: [Self; 8] = ALL_TABS;

    /// Zero-based index within [`ALL_TABS`].
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Compatibility => 1,
            Self::Updates => 2,
            Self::InstalledFiles => 3,
            Self::Betas => 4,
            Self::Controller => 5,
            Self::Dlc => 6,
            Self::Customization => 7,
        }
    }

    /// Resolve a tab by its index within [`ALL_TABS`].
    pub(crate) const fn from_index(index: usize) -> Option<Self> {
        if index < ALL_TABS.len() {
            Some(ALL_TABS[index])
        } else {
            None
        }
    }

    /// D-pad / bumper forward navigation (wraps from `Customization` back to `General`).
    pub(crate) const fn next(self) -> Self {
        ALL_TABS[(self.index() + 1) % ALL_TABS.len()]
    }

    /// D-pad / bumper backward navigation (wraps from `General` back to `Customization`).
    pub(crate) const fn prev(self) -> Self {
        ALL_TABS[(self.index() + ALL_TABS.len() - 1) % ALL_TABS.len()]
    }

    /// Signed multi-step wrap-around navigation across all 8 tabs.
    /// Safe for any `delta`, including `isize::MIN` and `isize::MAX`.
    pub(crate) const fn step_by(self, delta: isize) -> Self {
        let len = ALL_TABS.len() as isize;
        let offset = delta.rem_euclid(len) as usize;
        ALL_TABS[(self.index() + offset) % ALL_TABS.len()]
    }

    /// Whether this tab is the first tab (`General`).
    pub(crate) const fn is_first(self) -> bool {
        self.index() == 0
    }

    /// Whether this tab is the last tab (`Customization`).
    pub(crate) const fn is_last(self) -> bool {
        self.index() + 1 == ALL_TABS.len()
    }

    /// English (`en`) tab title.
    pub(crate) const fn title_en(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Compatibility => "Compatibility",
            Self::Updates => "Updates",
            Self::InstalledFiles => "Installed Files",
            Self::Betas => "Betas",
            Self::Controller => "Controller",
            Self::Dlc => "DLC",
            Self::Customization => "Customization",
        }
    }

    /// Simplified Chinese (`zh-CN`) tab title.
    pub(crate) const fn title_zh_cn(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::Compatibility => "兼容性",
            Self::Updates => "更新",
            Self::InstalledFiles => "已安装文件",
            Self::Betas => "测试版",
            Self::Controller => "控制器",
            Self::Dlc => "DLC",
            Self::Customization => "自定义",
        }
    }

    /// Localized title selecting `zh-CN` when `zh_cn` is true, otherwise `en`.
    pub(crate) const fn title(self, zh_cn: bool) -> &'static str {
        if zh_cn {
            self.title_zh_cn()
        } else {
            self.title_en()
        }
    }
}

/// Per-game display resolution override in the General tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum ResolutionOverride {
    #[default]
    Default,
    Native,
    R720p,
    R800p,
    R1080p,
}

impl ResolutionOverride {
    pub(crate) const ALL: [Self; 5] = [
        Self::Default,
        Self::Native,
        Self::R720p,
        Self::R800p,
        Self::R1080p,
    ];

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Default => Self::Native,
            Self::Native => Self::R720p,
            Self::R720p => Self::R800p,
            Self::R800p => Self::R1080p,
            Self::R1080p => Self::Default,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::Default => Self::R1080p,
            Self::Native => Self::Default,
            Self::R720p => Self::Native,
            Self::R800p => Self::R720p,
            Self::R1080p => Self::R800p,
        }
    }

    pub(crate) const fn label_en(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Native => "Native",
            Self::R720p => "1280x720",
            Self::R800p => "1280x800",
            Self::R1080p => "1920x1080",
        }
    }

    pub(crate) const fn label_zh_cn(self) -> &'static str {
        match self {
            Self::Default => "默认",
            Self::Native => "原生分辨率",
            Self::R720p => "1280x720",
            Self::R800p => "1280x800",
            Self::R1080p => "1920x1080",
        }
    }
}

/// Tab 1: General properties.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GeneralProps {
    pub(crate) language_code: String,
    pub(crate) launch_options: String,
    pub(crate) enable_overlay: bool,
    pub(crate) resolution_override: ResolutionOverride,
    pub(crate) internal_display_only_res: bool,
}

impl Default for GeneralProps {
    fn default() -> Self {
        Self {
            language_code: String::new(),
            launch_options: String::new(),
            enable_overlay: true,
            resolution_override: ResolutionOverride::Default,
            internal_display_only_res: false,
        }
    }
}

/// Tab 2: Compatibility properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CompatProps {
    pub(crate) force_tool: Option<String>,
    pub(crate) enable_wayland: bool,
    pub(crate) enable_fex_logging: bool,
    pub(crate) read_only_runtime_label: String,
}

/// Automatic update policy in the Updates tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum AutoUpdatePolicy {
    #[default]
    Immediate,
    OnlyOnLaunch,
    HighPriority,
}

impl AutoUpdatePolicy {
    pub(crate) const ALL: [Self; 3] = [
        Self::Immediate,
        Self::OnlyOnLaunch,
        Self::HighPriority,
    ];

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Immediate => Self::OnlyOnLaunch,
            Self::OnlyOnLaunch => Self::HighPriority,
            Self::HighPriority => Self::Immediate,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::Immediate => Self::HighPriority,
            Self::OnlyOnLaunch => Self::Immediate,
            Self::HighPriority => Self::OnlyOnLaunch,
        }
    }
}

/// Background downloads policy in the Updates tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum BackgroundDownloadPolicy {
    #[default]
    GlobalDefault,
    AlwaysAllow,
    NeverAllow,
}

impl BackgroundDownloadPolicy {
    pub(crate) const ALL: [Self; 3] = [
        Self::GlobalDefault,
        Self::AlwaysAllow,
        Self::NeverAllow,
    ];

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::GlobalDefault => Self::AlwaysAllow,
            Self::AlwaysAllow => Self::NeverAllow,
            Self::NeverAllow => Self::GlobalDefault,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::GlobalDefault => Self::NeverAllow,
            Self::AlwaysAllow => Self::GlobalDefault,
            Self::NeverAllow => Self::AlwaysAllow,
        }
    }
}

/// Tab 3: Updates properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UpdatesProps {
    pub(crate) auto_update: AutoUpdatePolicy,
    pub(crate) background_downloads: BackgroundDownloadPolicy,
}

/// Tab 4: Installed Files properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct InstalledFilesProps {
    pub(crate) install_dir_display: String,
    pub(crate) total_bytes: u64,
    pub(crate) build_id: u64,
    pub(crate) can_verify: bool,
    pub(crate) can_move: bool,
}

/// Metadata for a single available beta branch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct BetaBranchInfo {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) build_id: u64,
    pub(crate) password_required: bool,
}

/// Minimum length of a Steam private beta access code.
const MIN_PRIVATE_BETA_CODE_LEN: usize = 8;
/// Maximum length of a Steam private beta access code.
const MAX_PRIVATE_BETA_CODE_LEN: usize = 64;

/// Tab 5: Betas properties.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct BetasProps {
    pub(crate) active_branch: String,
    pub(crate) available_branches: Vec<BetaBranchInfo>,
    pub(crate) private_access_code: String,
}

impl Default for BetasProps {
    fn default() -> Self {
        Self {
            active_branch: String::from("public"),
            available_branches: Vec::new(),
            private_access_code: String::new(),
        }
    }
}

impl BetasProps {
    /// Validate the syntax of a private beta access code before network submission.
    ///
    /// Rules:
    /// - Leading/trailing ASCII whitespace is trimmed before checking.
    /// - Length must be between 8 and 64 ASCII bytes inclusive.
    /// - Characters must be ASCII alphanumeric, `-`, or `_` (no spaces or control chars).
    pub(crate) fn private_code_valid_format(code: &str) -> bool {
        let trimmed = code.trim();
        (MIN_PRIVATE_BETA_CODE_LEN..=MAX_PRIVATE_BETA_CODE_LEN).contains(&trimmed.len())
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    /// Whether the currently staged `private_access_code` satisfies [`Self::private_code_valid_format`].
    pub(crate) fn has_valid_private_code_format(&self) -> bool {
        Self::private_code_valid_format(&self.private_access_code)
    }
}

/// Per-game Steam Input override in the Controller tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum SteamInputOverride {
    #[default]
    UseDefault,
    Enable,
    Disable,
}

impl SteamInputOverride {
    pub(crate) const ALL: [Self; 3] = [Self::UseDefault, Self::Enable, Self::Disable];

    pub(crate) const fn next(self) -> Self {
        match self {
            Self::UseDefault => Self::Enable,
            Self::Enable => Self::Disable,
            Self::Disable => Self::UseDefault,
        }
    }

    pub(crate) const fn prev(self) -> Self {
        match self {
            Self::UseDefault => Self::Disable,
            Self::Enable => Self::UseDefault,
            Self::Disable => Self::Enable,
        }
    }
}

/// Tab 6: Controller properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ControllerProps {
    pub(crate) steam_input_override: SteamInputOverride,
    pub(crate) active_template_name: String,
}

/// Metadata for a single DLC entry belonging to an app.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DlcEntryInfo {
    pub(crate) dlc_app_id: u32,
    pub(crate) name: String,
    pub(crate) installed: bool,
    pub(crate) size_bytes: u64,
}

/// Tab 7: DLC properties and pending install/uninstall toggles.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DlcProps {
    pub(crate) entries: Vec<DlcEntryInfo>,
    /// Map from `dlc_app_id` to desired installed state.
    pub(crate) pending_toggles: BTreeMap<u32, bool>,
}

impl DlcProps {
    /// Effective installed state for `dlc_app_id`, applying any pending toggle.
    pub(crate) fn effective_installed(&self, dlc_app_id: u32) -> Option<bool> {
        let entry = self.entries.iter().find(|e| e.dlc_app_id == dlc_app_id)?;
        Some(
            self.pending_toggles
                .get(&dlc_app_id)
                .copied()
                .unwrap_or(entry.installed),
        )
    }

    /// Stage a desired installed state for `dlc_app_id`.
    ///
    /// If `want_installed` matches the entry's current `installed` state, any
    /// pending toggle for that DLC is removed so no-op edits do not stay dirty.
    /// Unknown DLC IDs are ignored.
    pub(crate) fn set_toggle(&mut self, dlc_app_id: u32, want_installed: bool) {
        let Some(entry) = self.entries.iter().find(|e| e.dlc_app_id == dlc_app_id) else {
            return;
        };
        if want_installed == entry.installed {
            self.pending_toggles.remove(&dlc_app_id);
        } else {
            self.pending_toggles.insert(dlc_app_id, want_installed);
        }
    }

    /// Flip the effective installed state for `dlc_app_id`.
    pub(crate) fn toggle(&mut self, dlc_app_id: u32) {
        if let Some(current) = self.effective_installed(dlc_app_id) {
            self.set_toggle(dlc_app_id, !current);
        }
    }

    /// Clear all staged DLC toggles.
    pub(crate) fn clear_pending_toggles(&mut self) {
        self.pending_toggles.clear();
    }

    /// Signed net disk-space delta in bytes for all pending DLC toggles.
    ///
    /// Positive values indicate additional bytes to download/install; negative
    /// values indicate bytes freed by uninstalling DLC. Uses saturating `i64`
    /// arithmetic so pathological sizes cannot overflow.
    pub(crate) fn pending_delta_bytes(&self) -> i64 {
        let mut delta: i64 = 0;
        for entry in &self.entries {
            let Some(&want_installed) = self.pending_toggles.get(&entry.dlc_app_id) else {
                continue;
            };
            if want_installed == entry.installed {
                continue;
            }
            let size = i64::try_from(entry.size_bytes).unwrap_or(i64::MAX);
            if want_installed {
                delta = delta.saturating_add(size);
            } else {
                delta = delta.saturating_sub(size);
            }
        }
        delta
    }
}

/// Tab 8: Customization properties.
///
/// Strictly Aurora local metadata (custom artwork overrides stored in Aurora's
/// own local store). This state MUST NEVER mutate Steam VDF files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct CustomizationProps {
    pub(crate) custom_cover_path: Option<String>,
    pub(crate) custom_hero_path: Option<String>,
    pub(crate) custom_logo_path: Option<String>,
    pub(crate) custom_icon_path: Option<String>,
}

impl CustomizationProps {
    /// Whether any local custom artwork override path is configured.
    pub(crate) fn has_any_custom_art(&self) -> bool {
        self.custom_cover_path.is_some()
            || self.custom_hero_path.is_some()
            || self.custom_logo_path.is_some()
            || self.custom_icon_path.is_some()
    }

    /// Clear all local custom artwork overrides.
    pub(crate) fn clear_all(&mut self) {
        self.custom_cover_path = None;
        self.custom_hero_path = None;
        self.custom_logo_path = None;
        self.custom_icon_path = None;
    }
}

/// Complete 8-tab snapshot of a game's properties.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GamePropertiesData {
    pub(crate) general: GeneralProps,
    pub(crate) compatibility: CompatProps,
    pub(crate) updates: UpdatesProps,
    pub(crate) installed_files: InstalledFilesProps,
    pub(crate) betas: BetasProps,
    pub(crate) controller: ControllerProps,
    pub(crate) dlc: DlcProps,
    pub(crate) customization: CustomizationProps,
}

/// Per-game Properties draft state with committed baseline and dirty/revert tracking.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GamePropertiesDraft {
    pub(crate) app_id: u32,
    pub(crate) active_tab: GamePropertyTab,
    committed: GamePropertiesData,
    draft: GamePropertiesData,
    #[serde(default)]
    previous_tab: Option<GamePropertyTab>,
    #[serde(default)]
    tab_focus_rows: [usize; 8],
}

impl Default for GamePropertiesDraft {
    fn default() -> Self {
        Self::for_app(0)
    }
}

impl GamePropertiesDraft {
    /// Create a clean draft for `app_id` initialized from `committed`.
    pub(crate) fn new(app_id: u32, committed: GamePropertiesData) -> Self {
        Self {
            app_id,
            active_tab: GamePropertyTab::General,
            draft: committed.clone(),
            committed,
            previous_tab: None,
            tab_focus_rows: [0; 8],
        }
    }

    /// Create a clean draft for `app_id` using default property values.
    pub(crate) fn for_app(app_id: u32) -> Self {
        Self::new(app_id, GamePropertiesData::default())
    }

    /// Read the committed (saved) properties baseline.
    pub(crate) fn committed(&self) -> &GamePropertiesData {
        &self.committed
    }

    /// Read the current working draft.
    pub(crate) fn draft(&self) -> &GamePropertiesData {
        &self.draft
    }

    /// Mutably edit the current working draft.
    pub(crate) fn draft_mut(&mut self) -> &mut GamePropertiesData {
        &mut self.draft
    }

    /// Returns `true` if any property in the draft differs from the committed baseline.
    pub(crate) fn has_unsaved_changes(&self) -> bool {
        self.draft != self.committed
    }

    /// Returns `true` if the specified tab has unsaved changes compared to `committed`.
    pub(crate) fn has_unsaved_changes_in_tab(&self, tab: GamePropertyTab) -> bool {
        match tab {
            GamePropertyTab::General => self.draft.general != self.committed.general,
            GamePropertyTab::Compatibility => {
                self.draft.compatibility != self.committed.compatibility
            }
            GamePropertyTab::Updates => self.draft.updates != self.committed.updates,
            GamePropertyTab::InstalledFiles => {
                self.draft.installed_files != self.committed.installed_files
            }
            GamePropertyTab::Betas => self.draft.betas != self.committed.betas,
            GamePropertyTab::Controller => self.draft.controller != self.committed.controller,
            GamePropertyTab::Dlc => self.draft.dlc != self.committed.dlc,
            GamePropertyTab::Customization => {
                self.draft.customization != self.committed.customization
            }
        }
    }

    /// Discard all unsaved edits and restore the working draft to the committed baseline.
    pub(crate) fn revert_draft(&mut self) {
        self.draft = self.committed.clone();
    }

    /// Discard unsaved edits for a single tab only.
    pub(crate) fn revert_tab(&mut self, tab: GamePropertyTab) {
        match tab {
            GamePropertyTab::General => self.draft.general = self.committed.general.clone(),
            GamePropertyTab::Compatibility => {
                self.draft.compatibility = self.committed.compatibility.clone();
            }
            GamePropertyTab::Updates => self.draft.updates = self.committed.updates.clone(),
            GamePropertyTab::InstalledFiles => {
                self.draft.installed_files = self.committed.installed_files.clone();
            }
            GamePropertyTab::Betas => self.draft.betas = self.committed.betas.clone(),
            GamePropertyTab::Controller => {
                self.draft.controller = self.committed.controller.clone();
            }
            GamePropertyTab::Dlc => self.draft.dlc = self.committed.dlc.clone(),
            GamePropertyTab::Customization => {
                self.draft.customization = self.committed.customization.clone();
            }
        }
    }

    /// Promote the current draft to be the new committed baseline.
    pub(crate) fn commit_draft(&mut self) {
        self.committed = self.draft.clone();
    }

    /// Advance active tab forward (wraps around).
    pub(crate) fn next_tab(&mut self) {
        self.select_tab(self.active_tab.next());
    }

    /// Move active tab backward (wraps around).
    pub(crate) fn prev_tab(&mut self) {
        self.select_tab(self.active_tab.prev());
    }

    /// Move active tab by a signed step count (wraps around).
    pub(crate) fn step_tab(&mut self, delta: isize) -> GamePropertyTab {
        let target = self.active_tab.step_by(delta);
        self.select_tab(target);
        self.active_tab
    }

    /// Select a specific tab directly, recording the previously active tab for quick return.
    pub(crate) fn select_tab(&mut self, tab: GamePropertyTab) {
        if tab != self.active_tab {
            self.previous_tab = Some(self.active_tab);
            self.active_tab = tab;
        }
    }

    /// Select a tab by zero-based index. Out-of-bounds indices leave `active_tab` unchanged.
    pub(crate) fn select_tab_index(&mut self, index: usize) -> bool {
        let Some(tab) = GamePropertyTab::from_index(index) else {
            return false;
        };
        self.select_tab(tab);
        true
    }

    /// Select a tab by signed index, wrapping cleanly modulo `ALL_TABS.len()`.
    pub(crate) fn select_tab_wrapping(&mut self, index: isize) -> GamePropertyTab {
        let tab = GamePropertyTab::General.step_by(index);
        self.select_tab(tab);
        self.active_tab
    }

    /// Previously visited tab, if the user has switched tabs at least once.
    pub(crate) fn previous_tab(&self) -> Option<GamePropertyTab> {
        self.previous_tab
    }

    /// Switch back to [`Self::previous_tab`] if present, swapping current and previous.
    pub(crate) fn return_to_previous_tab(&mut self) -> bool {
        let Some(prev) = self.previous_tab else {
            return false;
        };
        self.select_tab(prev);
        true
    }

    /// Preserved focused row index for `tab`.
    pub(crate) fn focus_row(&self, tab: GamePropertyTab) -> usize {
        self.tab_focus_rows[tab.index()]
    }

    /// Preserved focused row index for the currently active tab.
    pub(crate) fn active_focus_row(&self) -> usize {
        self.focus_row(self.active_tab)
    }

    /// Record the focused row index for `tab`.
    pub(crate) fn set_focus_row(&mut self, tab: GamePropertyTab, row: usize) {
        self.tab_focus_rows[tab.index()] = row;
    }

    /// Record the focused row index for the currently active tab.
    pub(crate) fn set_active_focus_row(&mut self, row: usize) {
        self.set_focus_row(self.active_tab, row);
    }

    /// Clamp the preserved focus row for `tab` into `0..row_count` (or `0` if empty).
    pub(crate) fn clamp_focus_row(&mut self, tab: GamePropertyTab, row_count: usize) -> usize {
        let clamped = if row_count == 0 {
            0
        } else {
            self.tab_focus_rows[tab.index()].min(row_count - 1)
        };
        self.tab_focus_rows[tab.index()] = clamped;
        clamped
    }

    /// Step the preserved focus row for `tab` by `delta` with wrap-around across `row_count`.
    pub(crate) fn step_focus_row(
        &mut self,
        tab: GamePropertyTab,
        delta: isize,
        row_count: usize,
    ) -> usize {
        if row_count == 0 {
            self.tab_focus_rows[tab.index()] = 0;
            return 0;
        }
        let cur = self.clamp_focus_row(tab, row_count) as i128;
        let len = row_count as i128;
        let next = (cur + i128::from(delta)).rem_euclid(len) as usize;
        self.tab_focus_rows[tab.index()] = next;
        next
    }

    /// Ordered list of tabs that currently have unsaved changes.
    pub(crate) fn dirty_tabs(&self) -> Vec<GamePropertyTab> {
        ALL_TABS
            .into_iter()
            .filter(|&tab| self.has_unsaved_changes_in_tab(tab))
            .collect()
    }

    /// Jump to the next tab (wrapping around) that has unsaved changes.
    /// Returns `None` if no tab has unsaved changes.
    pub(crate) fn next_dirty_tab(&mut self) -> Option<GamePropertyTab> {
        for offset in 1..=ALL_TABS.len() {
            let candidate = self.active_tab.step_by(offset as isize);
            if self.has_unsaved_changes_in_tab(candidate) {
                self.select_tab(candidate);
                return Some(candidate);
            }
        }
        None
    }
}

/// Per-AppID isolated store for Game Properties drafts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GamePropertiesStore {
    entries: BTreeMap<u32, GamePropertiesDraft>,
}

impl GamePropertiesStore {
    /// Create an empty store.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Look up an existing draft by Steam AppID.
    pub(crate) fn get(&self, app_id: u32) -> Option<&GamePropertiesDraft> {
        self.entries.get(&app_id)
    }

    /// Mutably look up an existing draft by Steam AppID.
    pub(crate) fn get_mut(&mut self, app_id: u32) -> Option<&mut GamePropertiesDraft> {
        self.entries.get_mut(&app_id)
    }

    /// Return the draft for `app_id`, inserting a clean default entry if absent.
    pub(crate) fn entry_or_default(&mut self, app_id: u32) -> &mut GamePropertiesDraft {
        self.entries
            .entry(app_id)
            .or_insert_with(|| GamePropertiesDraft::for_app(app_id))
    }

    /// Open properties for `app_id` while preserving its last active tab, focus
    /// rows, and any unsaved draft edits. When the existing entry is clean, its
    /// baseline and draft are refreshed from `committed` without losing UI state.
    pub(crate) fn open_or_preserve(
        &mut self,
        app_id: u32,
        committed: GamePropertiesData,
    ) -> &mut GamePropertiesDraft {
        let entry = self
            .entries
            .entry(app_id)
            .or_insert_with(|| GamePropertiesDraft::new(app_id, committed.clone()));
        if !entry.has_unsaved_changes() {
            entry.committed = committed.clone();
            entry.draft = committed;
        }
        entry
    }

    /// Insert or replace a game's draft, keyed by `draft.app_id`.
    pub(crate) fn insert(&mut self, draft: GamePropertiesDraft) -> Option<GamePropertiesDraft> {
        self.entries.insert(draft.app_id, draft)
    }

    /// Remove a game's draft from the store.
    pub(crate) fn remove(&mut self, app_id: u32) -> Option<GamePropertiesDraft> {
        self.entries.remove(&app_id)
    }

    /// Number of tracked games in the store.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the store has no tracked games.
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether any tracked game currently has unsaved draft changes.
    pub(crate) fn has_any_unsaved_changes(&self) -> bool {
        self.entries.values().any(GamePropertiesDraft::has_unsaved_changes)
    }

    /// Sorted list of AppIDs that currently have unsaved draft changes.
    pub(crate) fn dirty_app_ids(&self) -> Vec<u32> {
        self.entries
            .iter()
            .filter_map(|(&app_id, draft)| draft.has_unsaved_changes().then_some(app_id))
            .collect()
    }

    /// Revert unsaved draft edits for every tracked game.
    pub(crate) fn revert_all(&mut self) {
        for draft in self.entries.values_mut() {
            draft.revert_draft();
        }
    }

    /// Serialize the store to JSON.
    pub(crate) fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Deserialize the store from JSON.
    pub(crate) fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_cycling_and_localization() {
        assert_eq!(ALL_TABS.len(), 8);
        assert_eq!(GamePropertyTab::ALL_TABS, ALL_TABS);

        let mut tab = GamePropertyTab::General;
        for (idx, &expected) in ALL_TABS.iter().enumerate() {
            assert_eq!(tab, expected);
            assert_eq!(tab.index(), idx);
            assert_eq!(GamePropertyTab::from_index(idx), Some(expected));
            assert!(!tab.title_en().is_empty());
            assert!(!tab.title_zh_cn().is_empty());
            assert_eq!(tab.title(false), tab.title_en());
            assert_eq!(tab.title(true), tab.title_zh_cn());
            assert_eq!(tab.next().prev(), tab);
            assert_eq!(tab.prev().next(), tab);
            tab = tab.next();
        }
        // Full 8-step forward cycle wraps back to General.
        assert_eq!(tab, GamePropertyTab::General);
        assert_eq!(GamePropertyTab::General.prev(), GamePropertyTab::Customization);
        assert_eq!(GamePropertyTab::Customization.next(), GamePropertyTab::General);
        assert_eq!(GamePropertyTab::from_index(8), None);
    }

    #[test]
    fn dirty_and_revert_tracking_across_tabs() {
        let mut draft = GamePropertiesDraft::for_app(1091500);
        assert!(!draft.has_unsaved_changes());
        for tab in ALL_TABS {
            assert!(!draft.has_unsaved_changes_in_tab(tab));
        }

        // Edit General and Compatibility tabs.
        draft.draft_mut().general.launch_options = String::from("MANGOHUD=1 %command%");
        draft.draft_mut().general.resolution_override = ResolutionOverride::R800p;
        draft.draft_mut().compatibility.force_tool = Some(String::from("proton_experimental"));
        draft.draft_mut().compatibility.enable_wayland = true;

        assert!(draft.has_unsaved_changes());
        assert!(draft.has_unsaved_changes_in_tab(GamePropertyTab::General));
        assert!(draft.has_unsaved_changes_in_tab(GamePropertyTab::Compatibility));
        assert!(!draft.has_unsaved_changes_in_tab(GamePropertyTab::Updates));

        // Reverting only Compatibility keeps General dirty.
        draft.revert_tab(GamePropertyTab::Compatibility);
        assert!(draft.has_unsaved_changes());
        assert!(draft.has_unsaved_changes_in_tab(GamePropertyTab::General));
        assert!(!draft.has_unsaved_changes_in_tab(GamePropertyTab::Compatibility));

        // Reverting the entire draft restores clean state.
        draft.revert_draft();
        assert!(!draft.has_unsaved_changes());
        assert_eq!(draft.draft().general.launch_options, "");
        assert_eq!(draft.draft().general.resolution_override, ResolutionOverride::Default);

        // Committing makes the new values the baseline for future reverts.
        draft.draft_mut().updates.auto_update = AutoUpdatePolicy::HighPriority;
        draft.commit_draft();
        assert!(!draft.has_unsaved_changes());
        draft.draft_mut().updates.auto_update = AutoUpdatePolicy::OnlyOnLaunch;
        assert!(draft.has_unsaved_changes());
        draft.revert_draft();
        assert!(!draft.has_unsaved_changes());
        assert_eq!(draft.draft().updates.auto_update, AutoUpdatePolicy::HighPriority);
    }

    #[test]
    fn dlc_delta_math_and_noop_toggle_cleanup() {
        let mut dlc = DlcProps {
            entries: vec![
                DlcEntryInfo {
                    dlc_app_id: 1001,
                    name: String::from("Expansion A"),
                    installed: false,
                    size_bytes: 5_000_000_000,
                },
                DlcEntryInfo {
                    dlc_app_id: 1002,
                    name: String::from("Soundtrack"),
                    installed: true,
                    size_bytes: 1_200_000_000,
                },
                DlcEntryInfo {
                    dlc_app_id: 1003,
                    name: String::from("HD Textures"),
                    installed: true,
                    size_bytes: 8_000_000_000,
                },
            ],
            pending_toggles: BTreeMap::new(),
        };

        assert_eq!(dlc.pending_delta_bytes(), 0);
        assert_eq!(dlc.effective_installed(1001), Some(false));
        assert_eq!(dlc.effective_installed(9999), None);

        // Queue install of Expansion A (+5 GB).
        dlc.toggle(1001);
        assert_eq!(dlc.effective_installed(1001), Some(true));
        assert_eq!(dlc.pending_delta_bytes(), 5_000_000_000);

        // Queue uninstall of Soundtrack (-1.2 GB) => net +3.8 GB.
        dlc.toggle(1002);
        assert_eq!(dlc.effective_installed(1002), Some(false));
        assert_eq!(dlc.pending_delta_bytes(), 3_800_000_000);

        // Queue uninstall of HD Textures (-8 GB) => net -4.2 GB.
        dlc.set_toggle(1003, false);
        assert_eq!(dlc.pending_delta_bytes(), -4_200_000_000);

        // Toggling Expansion A back to original (uninstalled) clears its pending entry.
        dlc.toggle(1001);
        assert!(!dlc.pending_toggles.contains_key(&1001));
        assert_eq!(dlc.pending_delta_bytes(), -9_200_000_000);

        // Unknown DLC ID is ignored safely.
        dlc.set_toggle(9999, true);
        assert!(!dlc.pending_toggles.contains_key(&9999));
        assert_eq!(dlc.pending_delta_bytes(), -9_200_000_000);

        // Huge size saturates instead of overflowing.
        dlc.entries.push(DlcEntryInfo {
            dlc_app_id: 1004,
            name: String::from("Huge"),
            installed: false,
            size_bytes: u64::MAX,
        });
        dlc.clear_pending_toggles();
        dlc.set_toggle(1004, true);
        assert_eq!(dlc.pending_delta_bytes(), i64::MAX);
    }

    #[test]
    fn private_beta_code_format_validation() {
        assert!(BetasProps::private_code_valid_format("myBetaCode123"));
        assert!(BetasProps::private_code_valid_format("  alpha_2026-rc1  "));
        assert!(BetasProps::private_code_valid_format("12345678"));

        assert!(!BetasProps::private_code_valid_format(""));
        assert!(!BetasProps::private_code_valid_format("short77"));
        assert!(!BetasProps::private_code_valid_format("has space 123"));
        assert!(!BetasProps::private_code_valid_format("bad/code;123"));
        assert!(!BetasProps::private_code_valid_format("测试代码123456"));
        let too_long = "a".repeat(MAX_PRIVATE_BETA_CODE_LEN + 1);
        assert!(!BetasProps::private_code_valid_format(&too_long));
    }

    #[test]
    fn per_game_isolation_in_store() {
        let mut store = GamePropertiesStore::new();
        assert!(store.is_empty());

        {
            let game_a = store.entry_or_default(440);
            game_a.select_tab(GamePropertyTab::Customization);
            game_a.draft_mut().general.language_code = String::from("schinese");
            game_a.draft_mut().customization.custom_cover_path =
                Some(String::from("/local/aurora/art/440_cover.png"));
        }
        {
            let game_b = store.entry_or_default(730);
            assert_eq!(game_b.active_tab, GamePropertyTab::General);
            assert!(!game_b.has_unsaved_changes());
            assert_eq!(game_b.draft().general.language_code, "");
            assert!(!game_b.draft().customization.has_any_custom_art());
        }

        assert_eq!(store.len(), 2);
        assert!(store.has_any_unsaved_changes());
        assert_eq!(store.dirty_app_ids(), vec![440]);

        store.revert_all();
        assert!(!store.has_any_unsaved_changes());
        assert!(store.dirty_app_ids().is_empty());
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn serde_json_round_trip() {
        let mut store = GamePropertiesStore::new();

        let committed = GamePropertiesData {
            general: GeneralProps {
                language_code: String::from("english"),
                launch_options: String::from("-novid"),
                enable_overlay: true,
                resolution_override: ResolutionOverride::R1080p,
                internal_display_only_res: true,
            },
            compatibility: CompatProps {
                force_tool: Some(String::from("proton_9")),
                enable_wayland: true,
                enable_fex_logging: false,
                read_only_runtime_label: String::from("Proton 9.0 + FEX-Emu"),
            },
            updates: UpdatesProps {
                auto_update: AutoUpdatePolicy::OnlyOnLaunch,
                background_downloads: BackgroundDownloadPolicy::AlwaysAllow,
            },
            installed_files: InstalledFilesProps {
                install_dir_display: String::from("/games/steamapps/common/Portal2"),
                total_bytes: 12_345_678_900,
                build_id: 9876543,
                can_verify: true,
                can_move: true,
            },
            betas: BetasProps {
                active_branch: String::from("public"),
                available_branches: vec![
                    BetaBranchInfo {
                        name: String::from("public"),
                        description: String::from("Default branch"),
                        build_id: 9876543,
                        password_required: false,
                    },
                    BetaBranchInfo {
                        name: String::from("staging"),
                        description: String::from("QA staging"),
                        build_id: 9876999,
                        password_required: true,
                    },
                ],
                private_access_code: String::from("staging_code_2026"),
            },
            controller: ControllerProps {
                steam_input_override: SteamInputOverride::Enable,
                active_template_name: String::from("Gamepad With Gyro"),
            },
            dlc: DlcProps {
                entries: vec![DlcEntryInfo {
                    dlc_app_id: 6201,
                    name: String::from("Co-op Pack"),
                    installed: false,
                    size_bytes: 512_000_000,
                }],
                pending_toggles: BTreeMap::new(),
            },
            customization: CustomizationProps {
                custom_cover_path: Some(String::from("local/covers/620.jpg")),
                custom_hero_path: Some(String::from("local/heroes/620.jpg")),
                custom_logo_path: None,
                custom_icon_path: Some(String::from("local/icons/620.png")),
            },
        };

        let mut draft = GamePropertiesDraft::new(620, committed);
        draft.next_tab();
        draft.draft_mut().compatibility.enable_fex_logging = true;
        draft.draft_mut().dlc.toggle(6201);
        store.insert(draft);

        let json = store.to_json().expect("serialize GamePropertiesStore");
        let decoded = GamePropertiesStore::from_json(&json).expect("deserialize GamePropertiesStore");
        assert_eq!(decoded, store);

        let decoded_draft = decoded.get(620).expect("app 620 present");
        assert_eq!(decoded_draft.active_tab, GamePropertyTab::Compatibility);
        assert!(decoded_draft.has_unsaved_changes());
        assert_eq!(decoded_draft.draft().dlc.pending_delta_bytes(), 512_000_000);
        assert!(decoded_draft.draft().betas.has_valid_private_code_format());

        // Empty JSON object deserializes cleanly via #[serde(default)].
        let empty = GamePropertiesStore::from_json("{}").expect("deserialize empty store");
        assert!(empty.is_empty());
    }

    #[test]
    fn tab_wrap_around_step_by_and_previous_tab_history() {
        assert!(GamePropertyTab::General.is_first());
        assert!(!GamePropertyTab::General.is_last());
        assert!(GamePropertyTab::Customization.is_last());
        assert!(!GamePropertyTab::Customization.is_first());

        assert_eq!(GamePropertyTab::General.step_by(0), GamePropertyTab::General);
        assert_eq!(GamePropertyTab::General.step_by(1), GamePropertyTab::Compatibility);
        assert_eq!(GamePropertyTab::General.step_by(-1), GamePropertyTab::Customization);
        assert_eq!(GamePropertyTab::General.step_by(8), GamePropertyTab::General);
        assert_eq!(GamePropertyTab::General.step_by(-8), GamePropertyTab::General);
        assert_eq!(GamePropertyTab::Betas.step_by(10), GamePropertyTab::Dlc);
        assert_eq!(GamePropertyTab::Betas.step_by(-10), GamePropertyTab::Updates);
        // Extreme signed steps must wrap safely without overflow.
        let _ = GamePropertyTab::General.step_by(isize::MIN);
        let _ = GamePropertyTab::Customization.step_by(isize::MAX);

        let mut draft = GamePropertiesDraft::for_app(570);
        assert_eq!(draft.previous_tab(), None);
        assert!(!draft.return_to_previous_tab());

        // Selecting the already-active tab does not overwrite previous_tab.
        draft.select_tab(GamePropertyTab::General);
        assert_eq!(draft.previous_tab(), None);

        assert!(draft.select_tab_index(5));
        assert_eq!(draft.active_tab, GamePropertyTab::Controller);
        assert_eq!(draft.previous_tab(), Some(GamePropertyTab::General));

        // Out-of-bounds index leaves state untouched.
        assert!(!draft.select_tab_index(99));
        assert_eq!(draft.active_tab, GamePropertyTab::Controller);

        assert_eq!(draft.select_tab_wrapping(-1), GamePropertyTab::Customization);
        assert_eq!(draft.previous_tab(), Some(GamePropertyTab::Controller));
        assert!(draft.return_to_previous_tab());
        assert_eq!(draft.active_tab, GamePropertyTab::Controller);
        assert_eq!(draft.previous_tab(), Some(GamePropertyTab::Customization));

        assert_eq!(draft.step_tab(3), GamePropertyTab::General);
    }

    #[test]
    fn per_tab_focus_row_and_state_preservation_across_reopen() {
        let mut store = GamePropertiesStore::new();
        let initial = GamePropertiesData {
            general: GeneralProps {
                launch_options: String::from("-vulkan"),
                ..Default::default()
            },
            ..Default::default()
        };

        {
            let draft = store.open_or_preserve(730, initial.clone());
            draft.set_active_focus_row(2);
            draft.select_tab(GamePropertyTab::Dlc);
            assert_eq!(draft.step_focus_row(GamePropertyTab::Dlc, -1, 5), 4);
            assert_eq!(draft.step_focus_row(GamePropertyTab::Dlc, 1, 5), 0);
            assert_eq!(draft.step_focus_row(GamePropertyTab::Dlc, 3, 5), 3);
            let extreme = draft.step_focus_row(GamePropertyTab::Dlc, isize::MIN, 5);
            assert!(extreme < 5);
            draft.set_focus_row(GamePropertyTab::Dlc, 3);
            assert_eq!(draft.clamp_focus_row(GamePropertyTab::Dlc, 2), 1);
            assert_eq!(draft.step_focus_row(GamePropertyTab::Betas, 1, 0), 0);
        }

        // Reopening a clean draft refreshes committed data while preserving active_tab & focus rows.
        let updated = GamePropertiesData {
            general: GeneralProps {
                launch_options: String::from("-dx11"),
                ..Default::default()
            },
            ..Default::default()
        };
        {
            let draft = store.open_or_preserve(730, updated.clone());
            assert_eq!(draft.active_tab, GamePropertyTab::Dlc);
            assert_eq!(draft.focus_row(GamePropertyTab::General), 2);
            assert_eq!(draft.focus_row(GamePropertyTab::Dlc), 1);
            assert_eq!(draft.committed().general.launch_options, "-dx11");
            assert_eq!(draft.draft().general.launch_options, "-dx11");

            // Make unsaved edits on General and Controller, then verify dirty tab navigation.
            draft.draft_mut().general.enable_overlay = false;
            draft.draft_mut().controller.steam_input_override = SteamInputOverride::Disable;
            assert_eq!(
                draft.dirty_tabs(),
                vec![GamePropertyTab::General, GamePropertyTab::Controller]
            );
            assert_eq!(draft.next_dirty_tab(), Some(GamePropertyTab::General));
            assert_eq!(draft.next_dirty_tab(), Some(GamePropertyTab::Controller));
            assert_eq!(draft.next_dirty_tab(), Some(GamePropertyTab::General));
        }

        // Reopening a dirty draft preserves both unsaved edits and UI navigation state.
        let stale_refresh = GamePropertiesData::default();
        let draft = store.open_or_preserve(730, stale_refresh);
        assert!(draft.has_unsaved_changes());
        assert_eq!(draft.active_tab, GamePropertyTab::General);
        assert!(!draft.draft().general.enable_overlay);
        assert_eq!(draft.focus_row(GamePropertyTab::General), 2);
        assert_eq!(draft.focus_row(GamePropertyTab::Dlc), 1);
    }
}
