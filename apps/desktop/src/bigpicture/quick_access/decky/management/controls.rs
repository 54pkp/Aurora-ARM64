use super::super::{
    PickerPluginIdentity, error_text,
    inventory::{Inventory, Plugin, displayable, reorder_saved_order},
    paint,
};
use super::{
    CANCEL, Catalog, DrawerRows, Failure, GRANTS_BTN, GrantItem, GrantNotice, GrantReview, Notice,
    PendingChange, Review, StageFailure, StageReview, manage, qa_id, staging,
};
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::modals::zoo;
use egui::{Align2, Color32, Id, Rect, pos2};
use i18n::t;
use manage::{Action, Entry};
use sha2::{Digest, Sha256};
use std::time::Instant;
use ui::{icons, widgets as w};

#[derive(Clone, Copy)]
pub(super) enum Choice {
    Sort(bool),
    Plugin(Action),
    ClearQuarantine,
}

pub(super) enum Intent {
    Select(Selection),
    SearchChanged,
    Refresh,
    Grants,
    InstallLocalZip,
    InstallStore,
    CheckUpdates,
    StageStoreUpdate(usize),
    Review(Choice),
    Update,
    Rollback,
    Uninstall,
}

pub(super) struct UpdateCheckView<'a> {
    pub checking: bool,
    pub failed: bool,
    pub candidates: Option<&'a [staging::StoreUpdateCandidate]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct OverlapContext<'a> {
    pub launch_options: Option<&'a str>,
    pub armada_tweaks_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PluginControls {
    pub read_only: bool,
    pub actions: Vec<Action>,
    pub rollback_version: Option<String>,
    pub staging_unverified: bool,
}

pub(super) enum GrantIntent {
    Refresh,
    Review(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Wait,
    Cancel,
    Confirm,
}

pub(super) fn selected_id(entry: &Entry) -> Id {
    qa_id("decky-manage-item").with((&entry.name, &entry.version))
}

// Visibility toggles and manual moves change row state/order, not its identity.
pub(super) fn unique_row(entries: &[Entry], id: Id) -> bool {
    let mut matching = entries.iter().filter(|e| selected_id(e) == id);
    matching.next().is_some() && matching.next().is_none()
}

pub(super) fn grant_id(id: &str) -> Id {
    qa_id("decky-manage-grant").with(id)
}

const LOCAL_BRIDGE_READ: &str = "local_bridge_read";

pub(super) fn grant_method_label(method: &str) -> &str {
    if method == LOCAL_BRIDGE_READ {
        t!("Local read-only connection")
    } else if displayable(method) {
        method
    } else {
        t!("Unknown")
    }
}

pub(super) fn grant_scope_detail(method: &str, id: &str) -> String {
    let label = grant_method_label(method);
    let hash = short_hash(id);
    if method == LOCAL_BRIDGE_READ {
        format!("{label} · #{hash}")
    } else {
        t!("Method {method} · #{hash}", method = label, hash = hash)
    }
}

pub(super) fn short_hash(id: &str) -> String {
    if id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return id[..8].to_ascii_lowercase();
    }
    let digest = Sha256::digest(id.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Selection {
    Loader(usize),
    Local(usize),
}

impl Selection {
    pub(super) fn runtime(self) -> Option<usize> {
        match self {
            Self::Loader(i) => Some(i),
            Self::Local(_) => None,
        }
    }

    pub(super) fn id(self, catalog: &Catalog) -> Option<Id> {
        self.row_id(catalog.entries(), &catalog.local)
    }

    pub(super) fn row_id(self, entries: &[Entry], local: &Inventory) -> Option<Id> {
        match self {
            Self::Loader(i) => entries.get(i).map(selected_id),
            Self::Local(i) => local.plugins.get(i).map(local_id),
        }
    }
}

// The installed manifest, not the row position or an egui hash, survives a
// refresh. Keep the original native source (Loader or local-only) as well.
pub(super) struct RefreshPlugin {
    manifest: PickerPluginIdentity,
    loader: bool,
}

impl RefreshPlugin {
    pub(super) fn capture(entries: &[Entry], local: &Inventory, selected: Selection) -> Option<Self> {
        let name = match selected {
            Selection::Loader(i) => &entries.get(i)?.name,
            Selection::Local(i) => &local.plugins.get(i)?.name,
        };
        let (current, plugin) = Self::unique_row(entries, local, name)?;
        (selected == current).then(|| Self {
            manifest: PickerPluginIdentity::from(plugin),
            loader: selected.runtime().is_some(),
        })
    }

    pub(super) fn resolve(&self, entries: &[Entry], local: &Inventory) -> Option<Selection> {
        let (current, _) = Self::unique_row(entries, local, &self.manifest.name)?;
        self.manifest.resolve(local)?;
        (self.loader == current.runtime().is_some()).then_some(current)
    }

    pub(super) fn name(&self) -> &str {
        &self.manifest.name
    }

    fn unique_row<'a>(
        entries: &[Entry], local: &'a Inventory, name: &str,
    ) -> Option<(Selection, &'a Plugin)> {
        if !inventory_complete(local) || !displayable(name) {
            return None;
        }
        let mut installed = local.plugins.iter().enumerate().filter(|(_, p)| p.name == name);
        let (index, plugin) = installed.next()?;
        let version = plugin.version.as_deref().filter(|v| displayable(v))?;
        if installed.next().is_some() {
            return None;
        }
        let mut loader = entries.iter().enumerate().filter(|(_, e)| e.name == name);
        let selection = match loader.next() {
            None => Selection::Local(index),
            Some((i, entry)) if loader.next().is_none() && entry.version.as_deref() == Some(version) => {
                Selection::Loader(i)
            }
            Some(_) => return None,
        };
        Some((selection, plugin))
    }
}

pub(super) fn list_refresh_id() -> Id {
    qa_id("decky-manage-refresh")
}

pub(super) fn detail_refresh_id() -> Id {
    qa_id("decky-manage-detail-refresh")
}

fn local_id(p: &Plugin) -> Id {
    qa_id("decky-manage-local").with((&p.name, &p.version))
}

fn status(entry: &Entry) -> &'static str {
    match (entry.disabled, entry.hidden) {
        (true, true) => t!("Disabled and hidden"),
        (true, false) => t!("Disabled by Decky"),
        (false, true) => t!("Enabled and hidden"),
        (false, false) => t!("Enabled"),
    }
}

pub(super) fn show_verified_entry(rows: &mut DrawerRows<'_>, entry: &Entry) {
    rows.note(t!("Decky Loader confirmed the change."));
    rows.note(&format!("{}: {}", entry.name, status(entry)));
}

pub(super) fn show_live_mismatch(rows: &mut DrawerRows<'_>, receipt: &manage::LiveMismatch) {
    let label = |disabled| if disabled { t!("Disabled") } else { t!("Enabled") };
    rows.note(&format!("{} · {}", receipt.name, t!("Decky Loader {version}", version = &receipt.loader_version)));
    if receipt.observed_disabled != Some(receipt.expected_disabled) {
        let actual = receipt.observed_disabled.map(label).unwrap_or_else(|| t!("Unknown"));
        rows.note(&format!("{} ≠ {}: {}", label(receipt.expected_disabled), t!("Current"), actual));
    }
}

pub(super) fn quarantine_reason(health: super::PluginHealth) -> String {
    use super::super::health_guard::{QUARANTINE_NOTICE_KEY, RPC_QUARANTINE_NOTICE_KEY};
    if health.notice == Some(RPC_QUARANTINE_NOTICE_KEY) {
        return t!("Repeated RPC timeouts paused this plugin. Review the failure before retrying.").into();
    }
    if health.quarantined && health.crashes_in_window == 0 {
        return i18n::tr(QUARANTINE_NOTICE_KEY).into();
    }
    t!("This plugin exited abnormally {crashes} times recently ({timeouts} RPC timeouts) and was quarantined to protect the handheld UI.",
        crashes = health.crashes_in_window, timeouts = health.rpc_timeouts_in_window)
}

fn loader_version_supported(version: &str) -> bool {
    super::super::loader::manage::is_supported_loader_version(version)
}

fn loader_supported(state: &manage::Snapshot) -> bool {
    loader_version_supported(state.loader_version())
}

fn stage_failure_message(failure: StageFailure) -> &'static str {
    match failure {
        StageFailure::NoRollbackBackup => t!("No verified rollback backup is available for this plugin."),
        StageFailure::BackupMissing => {
            t!("The rollback backup is missing or could not be verified. Other plugins were not changed.")
        }
        StageFailure::DigestMismatch => t!("Package digest verification failed. No plugins were changed."),
        StageFailure::PreconditionChanged => {
            t!("The plugin changed before confirmation completed. Refresh and try again.")
        }
        StageFailure::CorruptPackage => t!("The staged package is invalid or unsafe. No plugins were changed."),
        StageFailure::NoChange => t!("The staged package matches the installed version. No changes were made."),
        StageFailure::StateCorrupt => {
            t!("Staged package state could not be verified. Upgrade and rollback are unavailable.")
        }
        StageFailure::Other => {
            t!("The staged package change could not be completed. Other plugins were not changed.")
        }
    }
}

pub(super) fn message(notice: Notice) -> Option<&'static str> {
    Some(match notice {
        Notice::Expired => t!("Refresh to check the plugin list again."),
        Notice::Verified => t!("Decky Loader confirmed the change."),
        Notice::ReadbackMismatch => t!("The plugin or its settings could not be verified. Refresh the list."),
        Notice::Queued => t!("Reload queued. Refresh manually to check the result."),
        Notice::Unknown => t!("The change may have taken effect. Refresh before trying again."),
        Notice::QuarantineReviewChanged => t!("Isolation was not cleared. Refresh the plugin list and review the current package before retrying."),
        Notice::QuarantineCleared => t!("Quarantine cleared for this plugin only. No plugin was started."),
        Notice::ReloadWrittenHealthUnknown => t!("Loader confirmed the package write. Plugin backend startup is unverified; crash isolation is unchanged."),
        Notice::RollbackDiskOnly { grants } => match grants {
            staging::GrantInvalidation::Incomplete { .. } | staging::GrantInvalidation::DeferredNoOwner =>
                t!("Rollback files were written to disk. Saved permissions still need cleanup; Loader and backend startup are unverified."),
            _ => t!("Rollback files were written to disk. Loader and backend startup are unverified. Refresh the list; no reload was replayed."),
        },
        Notice::UpgradeRecovery { disk: staging::DiskRecovery::RestoredGrantsPending } => t!("The previous package was restored on disk. Permission cleanup is incomplete; the backend was not restarted."),
        Notice::UpgradeRecovery { disk: staging::DiskRecovery::Restored } => t!("Upgrade activation was not verified. The previous package was restored on disk. Refresh to check Loader; no reload was replayed."),
        Notice::UpgradeRecovery { disk: staging::DiskRecovery::Unconfirmed } => t!("Upgrade activation and recovery could not be verified. Refresh the plugin before attempting another change."),
        Notice::ReadOnlyLocked => {
            t!("Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled.")
        }
        Notice::StageApplied { operation, grants } => match grants {
            staging::GrantInvalidation::Incomplete { .. } => {
                t!("Plugin package updated, but some saved permissions still need cleanup. Refresh Saved permissions.")
            }
            _ => match operation {
                staging::Operation::Install => t!("Plugin installed. Refresh to verify Loader state."),
                staging::Operation::Upgrade => t!("Plugin upgraded. Previous version backed up for rollback."),
                staging::Operation::Rollback => t!("Plugin rolled back to the verified backup."),
                staging::Operation::Uninstall => t!("Plugin uninstalled. Saved permissions cleared."),
            },
        },
        Notice::StageFailed(failure) => stage_failure_message(failure),
        Notice::Failed(Failure::Rejected | Failure::Unavailable | Failure::Invalid | Failure::Version) => {
            t!("The plugin or its settings could not be verified. Refresh the list.")
        }
        // The management page discards local entries on a failed read.
        Notice::Failed(Failure::NoLoader | Failure::Unreachable) => t!("Decky Loader is unavailable. Refresh to reconnect."),
        Notice::Failed(error) => error_text(error),
        Notice::Start | Notice::Ready => return None,
    })
}

#[derive(Default)]
pub(super) struct PluginSearch {
    query: String,
}

impl PluginSearch {
    pub(super) fn clear(&mut self) {
        self.query.clear();
    }

    #[cfg(test)]
    pub(super) fn fixture(query: &str) -> Self {
        Self { query: query.to_owned() }
    }

    pub(super) fn filter(&self) -> SearchTerms {
        SearchTerms(self.query.split_whitespace().map(str::to_lowercase).collect())
    }

    // Same draft and same focus IDs, regardless of which result rows exist.
    // The text widget owns pointer/IME input; the drawer row owns pad focus.
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, id: Id) -> bool {
        let rect = rows.next_rect(44.0);
        let clip = rows.clip.intersect(rows.ui.clip_rect());
        let visible = rect.intersect(clip).is_positive();
        let editable = rows.active && visible;
        let hit = rows.focus.item(rows.ui, id, rect, Rect::NOTHING, rows.place);
        let text_id = id.with("query");
        if editable && hit.activated {
            rows.ui.memory_mut(|m| m.request_focus(text_id));
        }
        let mut field = egui::Ui::new(
            rows.ui.ctx().clone(),
            id.with("field"),
            egui::UiBuilder::new().max_rect(rect).layer_id(rows.ui.layer_id()),
        );
        field.set_clip_rect(clip);
        let response = field
            .add_enabled_ui(editable, |ui| {
                ui.add_sized(
                    rect.size(),
                    egui::TextEdit::singleline(&mut self.query)
                        .id(text_id)
                        .font(w::font(16.0 * rows.s))
                        .hint_text(t!("Search"))
                        .char_limit(128),
                )
            })
            .inner;
        if editable && (response.gained_focus() || response.clicked()) {
            rows.focus.current = Some(id);
            rows.focus.by_pointer = false;
        }
        if rows.active && response.has_focus() && (!visible || rows.focus.current != Some(id)) {
            rows.ui.memory_mut(|m| m.surrender_focus(text_id));
        }
        if rows.focus.current == Some(id) {
            rows.focus.ring_around_clipped(rect, 4.0 * rows.s, clip);
        }
        record_qa_focus_label(rows, id, rect, rows.focus.current == Some(id), t!("Search"));

        let editing = editable && response.changed();
        let clear = !self.query.is_empty()
            && action_button(rows, id.with("clear"), icons::X, t!("Clear"), "", false);
        if clear {
            self.clear();
            rows.focus.current = Some(id);
            rows.focus.by_pointer = false;
        }
        editing || clear
    }
}

pub(super) struct SearchTerms(Vec<String>);

impl SearchTerms {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn matches<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        if self.is_empty() {
            return true;
        }
        let folded: Vec<_> = fields.into_iter().map(str::to_lowercase).collect();
        self.0.iter().all(|term| folded.iter().any(|field| field.contains(term.as_str())))
    }
}

pub(super) fn list(
    rows: &mut DrawerRows<'_>,
    notice: Notice,
    refresh_error: Option<Failure>,
    catalog: Option<&Catalog>,
    show_grants: bool,
    updates: UpdateCheckView<'_>,
    overlap: OverlapContext<'_>,
    search: &mut PluginSearch,
) -> Option<Intent> {
    // The Steam management page already has the sticky Decky header.
    if !super::mgmt_is_steam(rows) {
        rows.heading(t!("Manage plugins"));
    }
    if let Some(text) = message(notice) {
        rows.note(text);
    }
    if let Some(text) = refresh_error.and_then(|error| message(Notice::Failed(error))) {
        rows.note(text);
    }
    let version = catalog
        .map(|c| {
            let reported = c.state.loader_version();
            let version = if displayable(reported) { reported } else { t!("Unknown") };
            t!("Decky Loader {version}", version = version)
        })
        .unwrap_or_default();
    let id = list_refresh_id();
    let label = t!("Refresh");
    let refresh = if crate::bigpicture::quick_access::is_steam_skin(rows.ui.ctx()) {
        let y0 = rows.y;
        let activated = crate::bigpicture::quick_access::qa_button(rows, id, icons::REFRESH, label, &version, false);
        let row_rect = Rect::from_min_max(pos2(rows.span.min, y0), pos2(rows.span.max, rows.y));
        let focused = rows.focus.current == Some(id);
        record_qa_focus_label(rows, id, row_rect, focused, label);
        activated
    } else {
        let rect = rows.next_rect(if rows.open_style { 56.0 } else { 50.0 });
        let hit = rows.tile(id, rect);
        record_qa_focus_label(rows, id, rect, hit.focused, label);
        crate::bigpicture::steam_skin_panels::paint_action_contents(
            rows.ui.painter(), rect, icons::REFRESH, label, &version, rows.s,
            rows.theme.text, rows.theme.text_dim,
        );
        hit.activated
    };
    if rows.active && refresh {
        return Some(Intent::Refresh);
    }
    if show_grants && action_button(rows, qa_id(GRANTS_BTN), icons::GEAR, t!("Saved permissions"), "", false) {
        return Some(Intent::Grants);
    }
    if action_button(
        rows,
        qa_id("decky-manage-install-zip"),
        icons::PACKAGE,
        t!("Install plugin (Local ZIP)"),
        "",
        false,
    ) {
        return Some(Intent::InstallLocalZip);
    }
    if action_button(
        rows,
        qa_id("decky-manage-install-store"),
        icons::STORE,
        t!("Install plugin (Store)"),
        "",
        false,
    ) {
        return Some(Intent::InstallStore);
    }
    let update_badge = if updates.checking {
        t!("Checking…").to_owned()
    } else if let Some(list) = updates.candidates {
        if list.is_empty() {
            t!("Up to date").to_owned()
        } else {
            format!("{}", list.len())
        }
    } else {
        String::new()
    };
    if action_button(
        rows,
        qa_id("decky-manage-check-updates"),
        icons::DOWNLOAD,
        t!("Check updates"),
        &update_badge,
        false,
    ) {
        return Some(Intent::CheckUpdates);
    }
    if updates.checking {
        rows.note(t!("Checking Decky Store for plugin updates…"));
    } else if updates.failed {
        rows.note(t!("Could not check Decky Store for updates."));
    } else if let Some(candidates) = updates.candidates {
        if candidates.is_empty() {
            rows.note(t!("All installed plugins are up to date."));
        } else {
            for (idx, candidate) in candidates.iter().enumerate() {
                let transition = format!(
                    "{} -> {}",
                    candidate.installed_version, candidate.available.version
                );
                let cand_label = if displayable(&candidate.plugin_name) {
                    candidate.plugin_name.as_str()
                } else {
                    t!("Unknown")
                };
                if action_button(
                    rows,
                    super::StoreIdentity::row_id(&candidate.available).with(&candidate.installed_version),
                    icons::DOWNLOAD,
                    cand_label,
                    &transition,
                    false,
                ) {
                    return Some(Intent::StageStoreUpdate(idx));
                }
            }
        }
    }
    let catalog = catalog?;
    if let Some(record) = catalog.local.version.as_deref().filter(|v| displayable(v)) {
        rows.note(&t!("Local Loader record {version}", version = record));
    }
    rows.note(t!("Details reflect the last refresh. Refresh to check for changes."));
    let state = &catalog.state;
    if !loader_supported(state) {
        rows.note(t!("This Loader version supports viewing only."));
    } else {
        let value = if state.alphabetical() {
            t!("Alphabetical")
        } else {
            t!("Manual order")
        };
        if action_button(rows, qa_id("decky-manage-sort"), icons::SORT, t!("Plugin order"), value, false) {
            return Some(Intent::Review(Choice::Sort(!state.alphabetical())));
        }
    }
    let loader_health = state.loader_health();
    if !loader_health.inconsistent_plugins.is_empty() {
        rows.note(t!("The plugin or its settings could not be verified. Refresh the list."));
    }
    if catalog.entries().is_empty() {
        rows.note(t!("Decky Loader lists no plugins."));
    }
    if catalog.local.unavailable || catalog.local.truncated || catalog.local.unreadable > 0 {
        rows.note(t!("The local plugin list is incomplete. Some actions are unavailable."));
    }
    let active_profile = rows
        .ui
        .ctx()
        .data(|d| {
            d.get_temp::<client::perf_profile::PerformanceProfile>(Id::unique(
                super::super::super::perf_profile::ACTIVE_PERF_PROFILE_CTX_KEY,
            ))
        })
        .unwrap_or_default();
    let notices = evaluate_overlap_notices(catalog.entries(), &catalog.local.plugins, active_profile, overlap);
    super::super::super::perf_profile::render_conflict_banners(rows, &notices);
    super::mgmt_heading(rows, t!("Installed plugins"));
    let edited = search.show(rows, qa_id("decky-manage-search"));
    let was_active = rows.active;
    rows.active &= !edited;
    let next = plugin_list(rows, catalog, &search.filter());
    rows.active = was_active;
    if edited { Some(Intent::SearchChanged) } else { next }
}

fn plugin_list(rows: &mut DrawerRows<'_>, catalog: &Catalog, filter: &SearchTerms) -> Option<Intent> {
    let mut shown = false;
    for (index, entry) in catalog.entries().iter().enumerate() {
        let data = catalog.facts(entry);
        if !filter.matches([entry.name.as_str()].into_iter().chain(entry.version.as_deref()).chain(data.author)) {
            continue;
        }
        shown = true;
        let read_only = staging::is_npu_locked(&entry.name);
        let quarantined = !read_only && super::plugin_is_quarantined(&entry.name);
        let icon = if read_only {
            icons::LOCK
        } else if quarantined {
            icons::WARNING
        } else if entry.disabled {
            icons::STOP
        } else if entry.hidden {
            icons::EYE_SLASH
        } else {
            icons::PUZZLE
        };
        let row_status = if read_only && !entry.disabled && !entry.hidden {
            t!("Read-only")
        } else if quarantined {
            t!("Quarantined")
        } else {
            status(entry)
        };
        if summary(rows, selected_id(entry), icon, &entry.name, row_status, &data.summary(), true) {
            return Some(Intent::Select(Selection::Loader(index)));
        }
    }
    for (i, plugin) in catalog.local.plugins.iter().enumerate() {
        if catalog.entries().iter().any(|entry| entry.name == plugin.name) {
            continue;
        }
        let data = catalog.local_facts(plugin);
        if !filter.matches([plugin.name.as_str()].into_iter().chain(plugin.version.as_deref()).chain(data.author)) {
            continue;
        }
        shown = true;
        let read_only = staging::is_npu_locked(&plugin.name);
        if summary(
            rows,
            local_id(plugin),
            if read_only { icons::LOCK } else { icons::PUZZLE },
            &plugin.name,
            if read_only { t!("Read-only") } else { t!("Not listed by Loader") },
            &data.summary(),
            true,
        ) {
            return Some(Intent::Select(Selection::Local(i)));
        }
    }
    if !shown && !filter.is_empty() {
        rows.note(t!("No results"));
    }
    None
}

fn evaluate_overlap_notices(
    entries: &[Entry],
    local_plugins: &[Plugin],
    active_profile: client::perf_profile::PerformanceProfile,
    overlap: OverlapContext<'_>,
) -> Vec<client::perf_profile::PluginConflictNotice> {
    let active_plugins: Vec<String> = if !entries.is_empty() {
        entries
            .iter()
            .filter(|e| !e.disabled)
            .map(|e| e.name.clone())
            .collect()
    } else {
        local_plugins.iter().map(|p| p.name.clone()).collect()
    };
    client::perf_profile::evaluate_plugin_overlaps(&client::perf_profile::PluginOverlapInput {
        active_plugins: &active_plugins,
        launch_options: overlap.launch_options,
        env: None,
        profile: active_profile,
        armada_tweaks_active: overlap.armada_tweaks_active,
    })
}

fn record_qa_focus_label(rows: &DrawerRows<'_>, id: Id, rect: Rect, focused: bool, label: &str) {
    if label.is_empty() {
        return;
    }
    let qa_rect = if rows.clip.is_positive() {
        rect.intersect(rows.clip)
    } else {
        rect
    };
    if qa_rect.is_positive() {
        crate::bigpicture::qa_state::record_focus_label(id, qa_rect, label);
    } else if focused && rect.is_positive() {
        crate::bigpicture::qa_state::record_focus_label(id, rect, label);
    }
}

fn paint_button_text_with_colors(
    rows: &DrawerRows<'_>,
    r: Rect,
    icon: &str,
    label: &str,
    value: &str,
    color: Color32,
    value_color: Color32,
) {
    let s = rows.s;
    let p = rows.ui.painter();
    let pad_x = if rows.open_style { 18.0 * s } else { 16.0 * s };
    p.text(pos2(r.left() + pad_x, r.center().y), Align2::LEFT_CENTER, icon, w::font(23.0 * s), color);
    let value_width = paint::text_width(p, value, w::font_medium(18.0 * s)).min(r.width() * 0.36);
    let x = r.left() + pad_x + 36.0 * s;
    paint::line(
        p,
        pos2(x, r.center().y),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(20.5 * s),
        color,
        (r.width() - (pad_x * 2.0 + 48.0 * s) - value_width).max(0.0),
    );
    if !value.is_empty() {
        paint::line(
            p,
            pos2(r.right() - pad_x, r.center().y),
            Align2::RIGHT_CENTER,
            value,
            w::font_medium(18.0 * s),
            value_color,
            value_width,
        );
    }
}

fn action_button(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    label: &str,
    value: &str,
    danger: bool,
) -> bool {
    let h = if rows.open_style { 56.0 } else { 50.0 };
    let rect = rows.next_rect(h);
    let steam = super::mgmt_is_steam(rows);
    let hit = if steam {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        let radius = if rows.open_style { 12.0 * rows.s } else { 10.0 * rows.s };
        if hit.focused {
            rows.focus.hide_ring();
            let fill = if danger { SpPalette::DESTRUCTIVE_RED } else { SpPalette::FOCUS_BG };
            rows.ui.painter().rect_filled(rect, paint::radius(radius), fill);
        } else {
            let idle = if rows.open_style {
                Color32::from_white_alpha(9)
            } else {
                rows.theme.surface
            };
            rows.ui.painter().rect_filled(rect, paint::radius(radius), idle);
        }
        hit
    } else {
        rows.tile(id, rect)
    };
    record_qa_focus_label(rows, id, rect, hit.focused, label);
    let (ink, val_ink) = if steam && hit.focused {
        if danger {
            (SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS)
        } else {
            (zoo::CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6)
        }
    } else if danger {
        (rows.theme.danger, rows.theme.text_dim)
    } else {
        (rows.theme.text, rows.theme.text_dim)
    };
    paint_button_text_with_colors(rows, rect, icon, label, value, ink, val_ink);
    // The input fence must still lay out every row, even if Focus consumed A.
    rows.active && hit.activated
}

fn summary(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    name: &str,
    state: &str,
    text: &str,
    record_label: bool,
) -> bool {
    let rect = rows.next_rect(82.);
    let steam = super::mgmt_is_steam(rows);
    let hit = if steam {
        let clip = if rows.active { rows.clip } else { Rect::NOTHING };
        let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
        let radius = if rows.open_style { 12.0 * rows.s } else { 10.0 * rows.s };
        if hit.focused {
            rows.focus.hide_ring();
            rows.ui.painter().rect_filled(rect, paint::radius(radius), SpPalette::FOCUS_BG);
        } else {
            let idle = if rows.open_style {
                Color32::from_white_alpha(9)
            } else {
                rows.theme.surface
            };
            rows.ui.painter().rect_filled(rect, paint::radius(radius), idle);
        }
        hit
    } else {
        rows.tile(id, rect)
    };
    let mut top = rect;
    top.max.y = rect.top() + 44. * rows.s;
    let label = if displayable(name) { name } else { t!("Unknown") };
    if record_label {
        record_qa_focus_label(rows, id, rect, hit.focused, label);
    }
    let (ink, dim_ink) = if steam && hit.focused {
        (zoo::CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6)
    } else {
        (rows.theme.text, rows.theme.text_dim)
    };
    paint_button_text_with_colors(rows, top, icon, label, state, ink, dim_ink);
    paint::line(
        rows.ui.painter(),
        pos2(rect.left() + 54. * rows.s, rect.top() + 59. * rows.s),
        Align2::LEFT_CENTER,
        text,
        w::font_medium(16. * rows.s),
        dim_ink,
        (rect.width() - 70. * rows.s).max(0.),
    );
    rows.active && hit.activated
}

// The tile may elide long strings. Preserve all bounded manifest text in details.
fn detail_text(rows: &mut DrawerRows<'_>, text: &str) {
    let label = paint::wrapped(
        rows.ui.painter(),
        pos2(rows.span.min + 4. * rows.s, rows.y),
        text,
        w::font_medium(18. * rows.s),
        rows.theme.text,
        (rows.span.span() - 8. * rows.s).max(40.),
        usize::MAX,
    );
    rows.y = label.bottom() + 10. * rows.s;
}

struct Facts<'a> {
    local: Option<&'a str>,
    author: Option<&'a str>,
    problem: Option<&'static str>,
}

impl Facts<'_> {
    fn summary(&self) -> String {
        if let Some(problem) = self.problem {
            return problem.to_owned();
        }
        let version = self.local.unwrap_or_else(|| t!("Unknown"));
        let author = self.author.unwrap_or_else(|| t!("Unknown"));
        t!("{version} · Author {author}", version = version, author = author)
    }

    fn show(&self, rows: &mut DrawerRows<'_>) {
        let version = self.local.unwrap_or_else(|| t!("Unknown"));
        let author = self.author.unwrap_or_else(|| t!("Unknown"));
        detail_text(rows, &t!("Installed version {version}", version = version));
        detail_text(rows, &t!("Manifest author · {author}", author = author));
        rows.note(t!("Installation source unverified. Update availability unknown."));
        if let Some(problem) = self.problem {
            rows.note(problem);
        }
    }
}

fn inventory_complete(local: &Inventory) -> bool {
    !local.unavailable && !local.truncated && local.unreadable == 0
}

fn local_plugin_facts<'a>(local: &'a Inventory, plugin: &'a Plugin) -> Facts<'a> {
    let version = plugin.version.as_deref().filter(|v| displayable(v));
    if !inventory_complete(local) || !displayable(&plugin.name) {
        return Facts {
            local: None,
            author: None,
            problem: Some(t!("Local metadata could not be verified.")),
        };
    }
    if version.is_none() {
        return Facts {
            local: None,
            author: None,
            problem: Some(t!("Installed version unknown.")),
        };
    }
    Facts {
        local: version,
        author: local.authors.get(&plugin.name).map(String::as_str),
        problem: None,
    }
}

fn entry_facts<'a>(local: &'a Inventory, entry: &Entry) -> Facts<'a> {
    let mut matches = local.plugins.iter().filter(|p| p.name == entry.name);
    let Some(p) = matches.next() else {
        let problem = if inventory_complete(local) {
            t!("No matching local installation.")
        } else {
            t!("Local metadata could not be verified.")
        };
        return Facts {
            local: None,
            author: None,
            problem: Some(problem),
        };
    };
    if matches.next().is_some() {
        return Facts {
            local: None,
            author: None,
            problem: Some(t!("Local metadata could not be verified.")),
        };
    }
    let mut facts = local_plugin_facts(local, p);
    if facts.problem.is_none() {
        facts.problem = match entry.version.as_deref().filter(|v| displayable(v)) {
            None => Some(t!("Loader did not report a usable version.")),
            Some(v) if Some(v) != facts.local => Some(t!("Installed and Loader versions differ.")),
            _ => None,
        };
    }
    if facts.problem.is_some() {
        facts.author = None;
    }
    facts
}

fn verified_plugin<'a>(entries: &'a [Entry], local: &'a Inventory, index: usize) -> Result<(&'a Entry, &'a Plugin), Failure> {
    let entry = entries.get(index).ok_or(Failure::Unavailable)?;
    if entry_facts(local, entry).problem.is_some() {
        return Err(Failure::Unavailable);
    }
    let plugin = local
        .plugins
        .iter()
        .find(|p| p.name == entry.name)
        .ok_or(Failure::Unavailable)?;
    if plugin.version.is_none() || plugin.version != entry.version {
        return Err(Failure::Version);
    }
    Ok((entry, plugin))
}

fn rollback_backup_for<'a>(
    staging_state: Option<&'a staging::StagingState>,
    name: &str,
) -> Option<&'a staging::BackupRecord> {
    if staging::is_npu_locked(name) {
        return None;
    }
    let record = staging_state?.plugins.get(name)?;
    let backup = record.backup.as_ref()?;
    if staging::is_npu_locked(&backup.identity.name) || staging::is_npu_locked(&backup.dir_name) {
        return None;
    }
    Some(backup)
}

pub(super) fn plugin_controls(
    loader_version: &str,
    alphabetical: bool,
    entries: &[Entry],
    local: &Inventory,
    staging_state: Option<&staging::StagingState>,
    index: usize,
) -> Option<PluginControls> {
    let entry = entries.get(index)?;
    if staging::is_npu_locked(&entry.name) {
        return Some(PluginControls {
            read_only: true,
            actions: Vec::new(),
            rollback_version: None,
            staging_unverified: false,
        });
    }
    if !loader_version_supported(loader_version) { return None; }
    let (_, plugin) = verified_plugin(entries, local, index).ok()?;
    let complete = inventory_complete(local);
    let supported_api = matches!(plugin.api_version, Some(0..=3));
    let mut actions = Vec::new();
    for (action, show) in [
        (Action::MoveUp, !alphabetical && index > 0),
        (Action::MoveDown, !alphabetical && index + 1 < entries.len()),
        (Action::Hide, !entry.disabled && !entry.hidden),
        (Action::Show, !entry.disabled && entry.hidden),
        (Action::Enable, entry.disabled),
        (Action::Disable, !entry.disabled),
        (Action::Reload, !entry.disabled),
    ] {
        let choice = Choice::Plugin(action);
        if show && (!choice.lifecycle() || complete)
            && !(matches!(action, Action::Enable | Action::Reload)
                && (!supported_api || super::plugin_is_quarantined(&entry.name)))
        {
            actions.push(action);
        }
    }
    let staging_unverified = complete && staging_state.is_none();
    let rollback_version = if complete {
        rollback_backup_for(staging_state, &entry.name).map(|b| {
            if displayable(&b.identity.version) {
                b.identity.version.clone()
            } else {
                t!("Unknown").to_owned()
            }
        })
    } else {
        None
    };
    Some(PluginControls {
        read_only: false,
        actions,
        rollback_version,
        staging_unverified,
    })
}

pub(super) fn validate_plugin_action(
    loader_version: &str,
    alphabetical: bool,
    entries: &[Entry],
    local: &Inventory,
    index: usize,
    action: Action,
) -> Result<(), Failure> {
    let entry = entries.get(index).ok_or(Failure::Unavailable)?;
    if staging::is_npu_locked(&entry.name)
        || (matches!(action, Action::Enable | Action::Reload) && super::plugin_is_quarantined(&entry.name))
    {
        return Err(Failure::Rejected);
    }
    if !loader_version_supported(loader_version) {
        return Err(Failure::Version);
    }
    let (_, plugin) = verified_plugin(entries, local, index)?;
    if staging::is_npu_locked(&plugin.name) {
        return Err(Failure::Rejected);
    }
    if Choice::Plugin(action).lifecycle() && !inventory_complete(local) {
        return Err(Failure::Unavailable);
    }
    if matches!(action, Action::Enable | Action::Reload) && !matches!(plugin.api_version, Some(0..=3)) {
        return Err(Failure::Version);
    }
    match action {
        Action::MoveUp if alphabetical || index == 0 => return Err(Failure::Unavailable),
        Action::MoveDown if alphabetical || index + 1 >= entries.len() => return Err(Failure::Unavailable),
        Action::Hide if entry.disabled || entry.hidden => return Err(Failure::Unavailable),
        Action::Show if entry.disabled || !entry.hidden => return Err(Failure::Unavailable),
        Action::Enable if !entry.disabled => return Err(Failure::Unavailable),
        Action::Disable | Action::Reload if entry.disabled => return Err(Failure::Unavailable),
        _ => {}
    }
    Ok(())
}

pub(super) fn validate_rollback_target(
    loader_version: &str,
    entries: &[Entry],
    local: &Inventory,
    staging_state: Option<&staging::StagingState>,
    index: usize,
) -> Result<String, staging::StageError> {
    let entry = entries.get(index).ok_or(staging::StageError::NotInstalled)?;
    if staging::is_npu_locked(&entry.name) {
        return Err(staging::StageError::ReadOnlyLocked);
    }
    if !inventory_complete(local) || !loader_version_supported(loader_version) {
        return Err(staging::StageError::PreconditionChanged);
    }
    let (_, plugin) =
        verified_plugin(entries, local, index).map_err(|_| staging::StageError::PreconditionChanged)?;
    if staging::is_npu_locked(&plugin.name) {
        return Err(staging::StageError::ReadOnlyLocked);
    }
    let state = staging_state.ok_or(staging::StageError::StateCorrupt)?;
    if rollback_backup_for(Some(state), &entry.name).is_none() {
        return Err(staging::StageError::NoRollbackBackup);
    }
    Ok(entry.name.clone())
}

impl Catalog {
    pub(super) fn complete(&self) -> bool {
        inventory_complete(&self.local)
    }

    fn local_facts<'a>(&'a self, plugin: &'a Plugin) -> Facts<'a> {
        local_plugin_facts(&self.local, plugin)
    }

    fn facts(&self, entry: &Entry) -> Facts<'_> {
        entry_facts(&self.local, entry)
    }

    fn plugin(&self, index: usize) -> Result<(&Entry, &Plugin), Failure> {
        verified_plugin(self.entries(), &self.local, index)
    }

    fn staging_record(&self, name: &str) -> Option<&staging::PluginRecord> {
        if staging::is_npu_locked(name) {
            return None;
        }
        self.staging.as_ref()?.plugins.get(name)
    }

    pub(super) fn prepare(
        &self,
        choice: Choice,
        selected: Option<usize>,
        saved_order: &[String],
    ) -> Result<PendingChange, Failure> {
        match (choice, selected) {
            (Choice::Sort(value), None) => self.state.set_alphabetical(value).map(PendingChange::Loader),
            (Choice::Plugin(action), Some(index)) => {
                validate_plugin_action(
                    self.state.loader_version(),
                    self.state.alphabetical(),
                    self.entries(),
                    &self.local,
                    index,
                    action,
                )?;
                if matches!(action, Action::MoveUp | Action::MoveDown) {
                    let current_names: Vec<&str> = self.entries().iter().map(|e| e.name.as_str()).collect();
                    let next_order = reorder_saved_order(
                        saved_order,
                        &current_names,
                        index,
                        action == Action::MoveUp,
                    )
                    .ok_or(Failure::Unavailable)?;
                    return Ok(PendingChange::AuroraOrder(next_order));
                }
                let (_, plugin) = self.plugin(index)?;
                self.state.prepare(plugin, action).map(PendingChange::Loader)
            }
            _ => Err(Failure::Invalid),
        }
    }

    pub(super) fn rollback_target(&self, selected: Option<usize>) -> Result<String, staging::StageError> {
        let index = selected.ok_or(staging::StageError::NotInstalled)?;
        validate_rollback_target(
            self.state.loader_version(),
            self.entries(),
            &self.local,
            self.staging.as_ref(),
            index,
        )
    }

    pub(super) fn uninstall_target(&self, selected: Selection) -> Result<String, staging::StageError> {
        if !self.complete() {
            return Err(staging::StageError::PreconditionChanged);
        }
        let name = match selected {
            Selection::Loader(index) => self
                .entries()
                .get(index)
                .map(|e| e.name.as_str())
                .ok_or(staging::StageError::NotInstalled)?,
            Selection::Local(index) => self
                .local
                .plugins
                .get(index)
                .map(|p| p.name.as_str())
                .ok_or(staging::StageError::NotInstalled)?,
        };
        if staging::is_npu_locked(name) {
            return Err(staging::StageError::ReadOnlyLocked);
        }
        if !displayable(name) {
            return Err(staging::StageError::CorruptManifest("invalid plugin name"));
        }
        Ok(name.to_owned())
    }

    pub(super) fn update_target(&self, selected: Option<usize>) -> Result<(String, String), staging::StageError> {
        let index = selected.ok_or(staging::StageError::NotInstalled)?;
        let entry = self
            .entries()
            .get(index)
            .ok_or(staging::StageError::NotInstalled)?;
        if staging::is_npu_locked(&entry.name) {
            return Err(staging::StageError::ReadOnlyLocked);
        }
        if !self.complete() || !loader_supported(&self.state) {
            return Err(staging::StageError::PreconditionChanged);
        }
        let (entry, plugin) = self
            .plugin(index)
            .map_err(|_| staging::StageError::PreconditionChanged)?;
        if staging::is_npu_locked(&plugin.name) {
            return Err(staging::StageError::ReadOnlyLocked);
        }
        let version = entry.version.clone().ok_or(staging::StageError::PreconditionChanged)?;
        if !self.state.lists_enabled_version(&entry.name, &version) {
            return Err(staging::StageError::PreconditionChanged);
        }
        Ok((entry.name.clone(), version))
    }

    pub(super) fn details(&self, rows: &mut DrawerRows<'_>, selected: Selection) -> Option<Intent> {
        rows.note(t!("Details reflect the last refresh. Refresh to check for changes."));
        if action_button(
            rows,
            detail_refresh_id(),
            icons::REFRESH,
            t!("Refresh plugin list"),
            "",
            false,
        ) {
            return Some(Intent::Refresh);
        }
        let index = match selected {
            Selection::Loader(index) => index,
            Selection::Local(index) => {
                let p = self.local.plugins.get(index)?;
                detail_text(rows, if displayable(&p.name) { &p.name } else { t!("Unknown") });
                rows.note(t!("Not listed by Loader"));
                self.local_facts(p).show(rows);
                if staging::is_npu_locked(&p.name) {
                    rows.note(t!(
                        "Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled."
                    ));
                } else if self.complete()
                    && displayable(&p.name)
                    && action_button(
                        rows,
                        local_id(p).with("uninstall"),
                        icons::TRASH,
                        t!("Uninstall plugin"),
                        "",
                        true,
                    )
                {
                    return Some(Intent::Uninstall);
                }
                return None;
            }
        };
        let entry = self.entries().get(index)?;
        detail_text(
            rows,
            if displayable(&entry.name) {
                &entry.name
            } else {
                t!("Unknown")
            },
        );
        detail_text(
            rows,
            &t!(
                "Loader reports version {version}",
                version = entry
                    .version
                    .as_deref()
                    .filter(|v| displayable(v))
                    .unwrap_or_else(|| t!("Unknown"))
            ),
        );
        rows.note(&t!("Decky status: {status}", status = status(entry)));
        rows.note(t!("Running state unknown."));
        if let manage::PluginLoaderState::StateInconsistent {
            memory_disabled,
            saved_disabled,
        } = self.state.plugin_loader_state(&entry.name, entry.version.as_deref())
        {
            let label = |disabled| if disabled { t!("Disabled") } else { t!("Enabled") };
            rows.note(t!("The plugin or its settings could not be verified. Refresh the list."));
            rows.note(&format!("{} ≠ {}: {}", label(saved_disabled), t!("Current"), label(memory_disabled)));
        }
        let data = self.facts(entry);
        data.show(rows);
        if staging::is_npu_locked(&entry.name) {
            rows.note(t!(
                "Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled."
            ));
            return None;
        }
        if data.problem.is_some() {
            return None;
        }
        if !loader_supported(&self.state) {
            rows.note(t!("This Loader version supports viewing only."));
            return None;
        }
        let Ok((_, plugin)) = self.plugin(index) else {
            rows.note(t!("The plugin or its settings could not be verified. Refresh the list."));
            return None;
        };
        if let Some(hint) = plugin.wine_cellar_retry_hint() {
            rows.note(&hint);
            let id = selected_id(entry).with("wine-cellar-default-diagnostic");
            // Read the host filesystem only on explicit activation, not every UI frame.
            if action_button(rows, id, icons::REFRESH, t!("Default Proton"), t!("Refresh"), false)
                && let Some(message) = plugin.wine_cellar_default_diagnostic()
            {
                rows.ui.ctx().data_mut(|d| d.insert_temp(id, (Instant::now(), message)));
            }
            if let Some((at, message)) = rows.ui.ctx().data(|d| d.get_temp::<(Instant, String)>(id))
                && at.elapsed().as_secs() < 15
            {
                rows.note(&message);
            }
        }
        if plugin.root {
            rows.note(t!("This plugin requests root access."));
        }
        if self.state.alphabetical() {
            rows.note(t!("Select manual order to move plugins."));
        }
        let controls = plugin_controls(
            self.state.loader_version(),
            self.state.alphabetical(),
            self.entries(),
            &self.local,
            self.staging.as_ref(),
            index,
        )?;
        if controls.read_only {
            rows.note(t!(
                "Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled."
            ));
            return None;
        }
        for action in controls.actions {
            let choice = Choice::Plugin(action);
            let (icon, key) = match action {
                Action::MoveUp => (icons::CARET_UP, "move-up"),
                Action::MoveDown => (icons::CARET_DOWN, "move-down"),
                Action::Hide => (icons::EYE_SLASH, "hide"),
                Action::Show => (icons::EYE, "show"),
                Action::Enable => (icons::POWER, "enable"),
                Action::Disable => (icons::STOP, "disable"),
                Action::Reload => (icons::REFRESH, "reload"),
            };
            if action_button(rows, selected_id(entry).with(key), icon, choice.label(), "", false) {
                return Some(Intent::Review(choice));
            }
        }
        if self.complete() {
            if controls.staging_unverified {
                rows.note(t!(
                    "Staged package state could not be verified. Upgrade and rollback are unavailable."
                ));
            } else {
                if let Some(record) = self.staging_record(&entry.name)
                    && entry.version.as_deref() == Some(record.active.version.as_str())
                {
                    rows.note(&t!("Verified package #{hash}", hash = short_hash(&record.active.sha256)));
                }
                // ZIP upgrade includes a Loader reload; enabling is a separate native action.
                if !entry.disabled && action_button(
                    rows,
                    selected_id(entry).with("update"),
                    icons::DOWNLOAD,
                    t!("Update plugin"),
                    "",
                    false,
                ) {
                    return Some(Intent::Update);
                }
                if let Some(backup_ver) = controls.rollback_version.as_deref() {
                    rows.note(&t!("Rollback backup available: {version}", version = backup_ver));
                    if action_button(
                        rows,
                        selected_id(entry).with("rollback"),
                        icons::RESTORE,
                        t!("Roll back plugin"),
                        backup_ver,
                        false,
                    ) {
                        return Some(Intent::Rollback);
                    }
                } else if self.staging_record(&entry.name).is_some() {
                    rows.note(t!("No rollback backup saved yet."));
                }
                if action_button(
                    rows,
                    selected_id(entry).with("uninstall"),
                    icons::TRASH,
                    t!("Uninstall plugin"),
                    "",
                    true,
                ) {
                    return Some(Intent::Uninstall);
                }
            }
        }
        None
    }
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::ClearQuarantine => t!("Clear quarantine"),
            Self::Sort(true) => t!("Sort alphabetically"),
            Self::Sort(false) => t!("Use manual order"),
            Self::Plugin(action) => match action {
                Action::MoveUp => t!("Move up"),
                Action::MoveDown => t!("Move down"),
                Action::Show => t!("Show in plugin list"),
                Action::Hide => t!("Hide from plugin list"),
                Action::Enable => t!("Enable plugin"),
                Action::Disable => t!("Disable plugin"),
                Action::Reload => t!("Reload plugin"),
            },
        }
    }

    fn lifecycle(self) -> bool {
        matches!(self, Self::ClearQuarantine | Self::Plugin(Action::Enable | Action::Disable | Action::Reload))
    }
}

fn review_focus_live(now: Instant, until: Instant, focus: Option<Id>, cancel: Id, confirm: Id) -> bool {
    now < until && (focus == Some(cancel) || focus == Some(confirm))
}

#[cfg(test)]
#[test]
fn refresh_landing_registers_focus_geometry_without_pointer_or_pad_activation() {
    use crate::bigpicture::focus::{Focus, Place};
    use crate::bigpicture::steam_skin_switch::ActiveSkin;

    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
    for font in [w::font(16.0), w::font_medium(16.0), w::font_semibold(16.0)] {
        fonts.families.insert(font.family, fallback.clone());
    }
    ctx.set_fonts(fonts);
    ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
    let viewport = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(420.0, 720.0));
    let theme = ui::Theme::default();
    let target = detail_refresh_id();
    let mut focus = Focus::default();
    focus.current = Some(target);
    let mut paint = |active: bool| {
        let mut activated = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, true, |_| false, false);
            let mut rows = DrawerRows {
                ui,
                theme: &theme,
                focus: &mut focus,
                clip: viewport,
                span: viewport.x_range().shrink(16.0),
                y: 20.0,
                s: 1.0,
                active,
                place: Place::Page,
                open_style: true,
            };
            activated = action_button(&mut rows, target, icons::REFRESH, "Refresh", "", false);
            assert!(rows.focus.focused().is_some());
        });
        out.textures_delta.clear();
        (activated, ctx.read_response(target).is_some())
    };
    // No clickable/touch rect is registered on the transition despite focus;
    // A is discarded. A deliberate new A works on the active destination.
    assert_eq!(paint(false), (false, false));
    assert_eq!(paint(true), (true, true));
}

#[cfg(test)]
#[test]
fn dangerous_review_defaults_to_cancel_and_expires_at_the_boundary_or_on_focus_loss() {
    let start = Instant::now();
    let until = start + super::REVIEW_LIMIT;
    let cancel = qa_id(CANCEL);
    let yes = qa_id("synthetic-confirm");
    assert_eq!(super::REVIEW_LIMIT, std::time::Duration::from_secs(30));
    assert!(review_focus_live(start, until, Some(cancel), cancel, yes));
    assert!(review_focus_live(start, until, Some(yes), cancel, yes));
    assert!(!review_focus_live(until, until, Some(yes), cancel, yes));
    assert!(!review_focus_live(start, until, None, cancel, yes));
    assert!(!review_focus_live(start, until, Some(qa_id("outside")), cancel, yes));
}

impl Review {
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, catalog: Option<&Catalog>, selected: Option<usize>) -> Decision {
        let now = Instant::now();
        let cancel = qa_id(CANCEL);
        let current = rows.focus.current;
        if !review_focus_live(now, self.until, current, cancel, self.confirm_id) {
            return Decision::Cancel;
        }
        let Some(catalog) = catalog else { return Decision::Cancel };
        super::mgmt_heading(rows, t!("Confirm change"));
        match (self.choice, selected) {
            (Choice::ClearQuarantine, _) => {
                let PendingChange::ClearQuarantine(ticket) = &self.plan else { return Decision::Cancel };
                if !ticket.current(catalog) || staging::is_npu_locked(&ticket.name)
                    || !super::plugin_is_quarantined(&ticket.name) { return Decision::Cancel; }
                detail_text(rows, &ticket.name);
                rows.note(&quarantine_reason(super::plugin_health(&ticket.name)));
                rows.note(t!("Clear fault history for this plugin and allow it to load again? No other plugin is affected."));
            }
            (Choice::Plugin(action), Some(index)) => {
                let Ok((entry, plugin)) = catalog.plugin(index) else {
                    return Decision::Cancel;
                };
                if staging::is_npu_locked(&entry.name) || staging::is_npu_locked(&plugin.name)
                    || (matches!(action, Action::Enable | Action::Reload)
                        && (!matches!(plugin.api_version, Some(0..=3))
                            || super::plugin_is_quarantined(&entry.name)))
                {
                    return Decision::Cancel;
                }
                // Show the full approved identity even if the list tile was clipped.
                let text = t!(
                    "{name} · {version}",
                    name = &entry.name,
                    version = entry.version.as_deref().unwrap_or("")
                );
                let label = paint::wrapped(
                    rows.ui.painter(),
                    pos2(rows.span.min + 4.0 * rows.s, rows.y),
                    &text,
                    w::font_medium(19.0 * rows.s),
                    rows.theme.text,
                    (rows.span.span() - 8.0 * rows.s).max(40.0),
                    usize::MAX,
                );
                rows.y = label.bottom() + 12.0 * rows.s;
                if self.choice.lifecycle() && plugin.root {
                    rows.note(t!("This plugin requests root access."));
                }
                match action {
                    Action::Reload | Action::Enable => rows.note(t!(
                        "Starting the plugin can run its setup code, change system settings or access the network."
                    )),
                    Action::Disable => rows.note(t!("Stopping the plugin may interrupt its active tasks.")),
                    Action::Hide | Action::Show => rows.note(t!("This changes list visibility only.")),
                    Action::MoveUp | Action::MoveDown => {
                        let position = if action == Action::MoveUp { index } else { index + 2 };
                        rows.note(&t!(
                            "Move to position {position} of {total}",
                            position = position,
                            total = catalog.entries().len()
                        ));
                    }
                }
            }
            (Choice::Sort(_), None) => {
                rows.note(&t!("Decky Loader {version}", version = catalog.state.loader_version()));
                rows.note(t!("The saved manual order is preserved."));
            }
            _ => return Decision::Cancel,
        }
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let first = *self.shown_at.get_or_insert(frame);
        let declined = action_button(rows, cancel, icons::BACK, t!("Cancel"), "", false);
        let confirmed = action_button(
            rows,
            self.confirm_id,
            icons::CHECK,
            self.choice.label(),
            "",
            self.choice.lifecycle(),
        );
        if declined {
            return Decision::Cancel;
        }
        if confirmed
            && first < frame
            && ctx.current_pass_index() == 0
            && !rows.focus.moved
            && !rows.focus.by_pointer
            && rows.focus.current == Some(self.confirm_id)
            && Instant::now() < self.until
        {
            return Decision::Confirm;
        }
        ctx.request_repaint_after(self.until.saturating_duration_since(now));
        Decision::Wait
    }
}

impl StageReview {
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>) -> Decision {
        let now = Instant::now();
        let cancel = qa_id(CANCEL);
        let current = rows.focus.current;
        let preview = self.plan.preview();
        if !review_focus_live(now, self.until, current, cancel, self.confirm_id)
            || preview.touches_protected_package()
        {
            return Decision::Cancel;
        }
        let (heading, confirm_label, confirm_icon) = match preview.operation {
            staging::Operation::Install => (t!("Confirm install"), t!("Install plugin"), icons::DOWNLOAD),
            staging::Operation::Upgrade => (t!("Confirm upgrade"), t!("Upgrade plugin"), icons::DOWNLOAD),
            staging::Operation::Rollback => (t!("Confirm rollback"), t!("Roll back plugin"), icons::RESTORE),
            staging::Operation::Uninstall => (t!("Confirm uninstall"), t!("Uninstall plugin"), icons::TRASH),
        };
        rows.heading(heading);
        let name = if displayable(&preview.plugin_name) {
            preview.plugin_name.as_str()
        } else {
            t!("Unknown")
        };
        let target_ver = if displayable(&preview.target.version) {
            preview.target.version.as_str()
        } else {
            t!("Unknown")
        };
        let identity = if preview.operation == staging::Operation::Uninstall {
            t!("{name} · {version}", name = name, version = target_ver)
        } else if let Some(current_pkg) = &preview.current {
            let from_ver = if displayable(&current_pkg.version) {
                current_pkg.version.as_str()
            } else {
                t!("Unknown")
            };
            t!("{name} · {from} -> {to}", name = name, from = from_ver, to = target_ver)
        } else {
            t!("{name} · {version}", name = name, version = target_ver)
        };
        detail_text(rows, &identity);
        rows.note(&t!(
            "Verified package #{hash}",
            hash = short_hash(&preview.target.sha256)
        ));
        if preview.root_escalated {
            rows.note(t!("This version newly requests root access."));
        } else if preview.requests_root {
            rows.note(t!("This plugin requests root access."));
        }
        if preview.will_create_backup {
            rows.note(t!("The current version will be backed up for rollback."));
            rows.note(t!("If Loader cannot confirm the upgrade write, Aurora will try to restore the previous files without starting them. Write confirmation alone does not verify backend startup."));
        }
        if preview.will_invalidate_grants {
            rows.note(t!("Saved permissions for this plugin will be cleared."));
        }
        rows.note(t!("Only this plugin is modified. Other plugins are untouched."));
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let first = *self.shown_at.get_or_insert(frame);
        let declined = action_button(rows, cancel, icons::BACK, t!("Cancel"), "", false);
        let confirmed = action_button(rows, self.confirm_id, confirm_icon, confirm_label, "", true);
        if declined {
            return Decision::Cancel;
        }
        if confirmed
            && first < frame
            && ctx.current_pass_index() == 0
            && !rows.focus.moved
            && !rows.focus.by_pointer
            && rows.focus.current == Some(self.confirm_id)
            && Instant::now() < self.until
        {
            return Decision::Confirm;
        }
        ctx.request_repaint_after(self.until.saturating_duration_since(now));
        Decision::Wait
    }
}

fn grant_message(notice: GrantNotice) -> Option<&'static str> {
    Some(match notice {
        GrantNotice::Expired => t!("Refresh to check saved permissions again."),
        GrantNotice::Revoked => t!("Saved permission revoked."),
        GrantNotice::RevokedUnverified => t!("Saved permission revoked. Refresh to check the list."),
        GrantNotice::RevokeFailed => t!("Could not revoke the saved permission. Refresh and try again."),
        GrantNotice::ReadFailed => t!("Could not load saved permissions. Refresh to try again."),
        GrantNotice::Unknown => t!("The permission change may have taken effect. Refresh before trying again."),
        GrantNotice::Start | GrantNotice::Ready => return None,
    })
}

pub(super) fn grants_list(
    rows: &mut DrawerRows<'_>,
    notice: GrantNotice,
    refresh_error: bool,
    entries: Option<&[GrantItem]>,
) -> Option<GrantIntent> {
    rows.heading(t!("Saved permissions"));
    if let Some(text) = grant_message(notice) {
        rows.note(text);
    }
    if refresh_error {
        rows.note(t!("Could not load saved permissions. Refresh to try again."));
    }
    let count = entries
        .map(|list| t!("{n} saved", n = list.len()))
        .unwrap_or_default();
    if action_button(
        rows,
        qa_id("decky-manage-grants-refresh"),
        icons::REFRESH,
        t!("Refresh"),
        &count,
        false,
    ) {
        return Some(GrantIntent::Refresh);
    }
    let entries = entries?;
    rows.note(t!(
        "Revoking removes a saved permission only. Plugin files are not deleted."
    ));
    if entries.is_empty() {
        rows.note(t!("No saved permissions for this account."));
        return None;
    }
    for (index, entry) in entries.iter().enumerate() {
        let icon = if entry.root { icons::POWER } else { icons::CHECK };
        let version = if displayable(&entry.version) {
            entry.version.as_str()
        } else {
            t!("Unknown")
        };
        let method = grant_method_label(&entry.method);
        let hash = short_hash(&entry.id);
        let scope = if entry.root { t!("Root access") } else { t!("Standard") };
        let detail = t!(
            "{version} · {method} · #{hash}",
            version = version,
            method = method,
            hash = hash
        );
        if summary(rows, grant_id(&entry.id), icon, &entry.name, scope, &detail, false) {
            return Some(GrantIntent::Review(index));
        }
    }
    None
}

impl GrantReview {
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, catalog: Option<&Catalog>) -> Decision {
        let now = Instant::now();
        let cancel = qa_id(CANCEL);
        let current = rows.focus.current;
        if now >= self.until || (current != Some(cancel) && current != Some(self.confirm_id)) {
            return Decision::Cancel;
        }
        rows.heading(t!("Revoke saved permission"));
        let name = if displayable(&self.entry.name) {
            self.entry.name.as_str()
        } else {
            t!("Unknown")
        };
        let version = if displayable(&self.entry.version) {
            self.entry.version.as_str()
        } else {
            t!("Unknown")
        };
        let identity = t!("{name} · {version}", name = name, version = version);
        detail_text(rows, &identity);
        let scope = grant_scope_detail(&self.entry.method, &self.entry.id);
        detail_text(rows, &scope);
        if self.entry.root {
            rows.note(t!("This plugin requests root access."));
        }
        if catalog.is_some_and(|c| c.complete() && !c.local.plugins.iter().any(|p| p.name == self.entry.name)) {
            rows.note(t!("This plugin is not currently installed."));
        }
        rows.note(t!(
            "Revoking removes a saved permission only. Plugin files are not deleted."
        ));
        let ctx = rows.ui.ctx().clone();
        let frame = ctx.cumulative_frame_nr();
        let first = *self.shown_at.get_or_insert(frame);
        let declined = action_button(rows, cancel, icons::BACK, t!("Cancel"), "", false);
        let confirmed = action_button(rows, self.confirm_id, icons::STOP, t!("Revoke permission"), "", true);
        if declined {
            return Decision::Cancel;
        }
        if confirmed
            && first < frame
            && ctx.current_pass_index() == 0
            && !rows.focus.moved
            && !rows.focus.by_pointer
            && rows.focus.current == Some(self.confirm_id)
            && Instant::now() < self.until
        {
            return Decision::Confirm;
        }
        ctx.request_repaint_after(self.until.saturating_duration_since(now));
        Decision::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::perf_profile::{FpsLimit, PerformanceProfile, PluginConflictKind};

    fn entry(name: &str, disabled: bool) -> Entry {
        Entry {
            name: name.into(),
            version: Some("1.0.0".into()),
            hidden: false,
            disabled,
        }
    }

    #[test]
    fn focus_survives_hide_show_and_reorder_but_not_version_drift_or_ambiguity() {
        let mut item = entry("Moved", false);
        let id = selected_id(&item);
        let other = entry("Neighbor", false);
        assert!(unique_row(&[item.clone(), other.clone()], id));
        item.hidden = true;
        assert!(unique_row(&[other.clone(), item.clone()], id));
        item.hidden = false;
        assert!(unique_row(&[other, item.clone()], id));
        assert!(!unique_row(&[item.clone(), item.clone()], id));
        item.version = Some("2.0.0".to_owned());
        assert!(!unique_row(&[item], id));
        assert!(!unique_row(&[], id));
    }

    #[test]
    fn overlap_context_forwards_launch_options_and_armada_tweaks_active() {
        let profile = PerformanceProfile {
            fps_limit: FpsLimit::Fps60,
            ..Default::default()
        };
        let entries = vec![entry("Vela", false)];

        // Without live OverlapContext, neither launch_options nor armada_tweaks_active fire.
        let baseline = evaluate_overlap_notices(&entries, &[], profile, OverlapContext::default());
        assert!(!baseline.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen));
        assert!(!baseline.iter().any(|n| n.kind == PluginConflictKind::MangoHudContradiction));
        assert!(!baseline.iter().any(|n| n.kind == PluginConflictKind::PowerProfileOverlap));

        // With live OverlapContext forwarding launch_options and armada_tweaks_active,
        // all corresponding overlap notices are produced.
        let live = evaluate_overlap_notices(
            &entries,
            &[],
            profile,
            OverlapContext {
                launch_options: Some("MANGOHUD=0 lsfg %command%"),
                armada_tweaks_active: true,
            },
        );
        assert!(live.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen));
        assert!(live.iter().any(|n| n.kind == PluginConflictKind::MangoHudContradiction));
        let power = live
            .iter()
            .find(|n| n.kind == PluginConflictKind::PowerProfileOverlap)
            .expect("expected PowerProfileOverlap when armada_tweaks_active is true");
        assert!(power.armada_tweaks_active);
    }

    #[test]
    fn overlap_context_skips_disabled_loader_entries_and_preserves_npu_read_only_badge() {
        let profile = PerformanceProfile::default();
        let entries = vec![
            entry("Vela", true),
            entry("Odin3 NPU Power", false),
        ];
        let notices = evaluate_overlap_notices(
            &entries,
            &[],
            profile,
            OverlapContext {
                launch_options: Some("lsfg %command%"),
                armada_tweaks_active: false,
            },
        );
        assert!(
            !notices.iter().any(|n| n.kind == PluginConflictKind::DualFrameGen),
            "disabled Vela entry must not trigger DualFrameGen"
        );
        assert!(
            notices.iter().any(|n| n.kind == PluginConflictKind::NpuReadOnlyInvariant),
            "Odin3 NPU Power read-only coexistence badge must remain active"
        );
    }

    #[test]
    fn w92_a5_disable_enable_and_reload_control_transitions_fail_closed() {
        let mut local = Inventory {
            plugins: vec![
                Plugin {
                    name: "Alpha".into(),
                    version: Some("1.0.0".into()),
                    api_version: Some(1),
                    root: false,
                    status: super::super::Status::Loaded,
                    loaded_version: Some("1.0.0".into()),
                },
                Plugin {
                    name: "LegacyFuture".into(),
                    version: Some("1.0.0".into()),
                    api_version: Some(4),
                    root: false,
                    status: super::super::Status::Loaded,
                    loaded_version: Some("1.0.0".into()),
                },
            ],
            ..Default::default()
        };

        // 1. Enabled plugin: Disable/Reload allowed; redundant Enable, Show, and out-of-bounds MoveUp rejected.
        let enabled_entries = vec![entry("Alpha", false), entry("LegacyFuture", false)];
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, Action::Disable),
            Ok(())
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, Action::Reload),
            Ok(())
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, Action::Enable),
            Err(Failure::Unavailable)
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, Action::Show),
            Err(Failure::Unavailable)
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, Action::MoveUp),
            Err(Failure::Unavailable)
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 1, Action::MoveDown),
            Err(Failure::Unavailable)
        );

        // 2. Disabled plugin: Enable allowed; Disable/Reload/Hide/Show rejected cleanly.
        let disabled_entries = vec![entry("Alpha", true), entry("LegacyFuture", true)];
        let disabled_controls =
            plugin_controls("v3.3.1", false, &disabled_entries, &local, None, 0).unwrap();
        assert!(disabled_controls.actions.contains(&Action::Enable));
        assert!(!disabled_controls.actions.contains(&Action::Disable));
        assert!(!disabled_controls.actions.contains(&Action::Reload));
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 0, Action::Enable),
            Ok(())
        );
        for invalid in [Action::Disable, Action::Reload, Action::Hide, Action::Show] {
            assert_eq!(
                validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 0, invalid),
                Err(Failure::Unavailable),
                "disabled plugin must reject {invalid:?}"
            );
        }

        // 3. Unsupported api_version (4): Disable stays available, Enable/Reload omitted & rejected with Version.
        let unsupported_enabled =
            plugin_controls("v3.3.1", false, &enabled_entries, &local, None, 1).unwrap();
        assert!(unsupported_enabled.actions.contains(&Action::Disable));
        assert!(!unsupported_enabled.actions.contains(&Action::Reload));
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 1, Action::Disable),
            Ok(())
        );
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 1, Action::Reload),
            Err(Failure::Version)
        );
        let unsupported_disabled =
            plugin_controls("v3.3.1", false, &disabled_entries, &local, None, 1).unwrap();
        assert!(!unsupported_disabled.actions.contains(&Action::Enable));
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 1, Action::Enable),
            Err(Failure::Version)
        );

        // 4. Missing api_version (None) also rejects Enable/Reload with Failure::Version.
        local.plugins[1].api_version = None;
        assert_eq!(
            validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 1, Action::Enable),
            Err(Failure::Version)
        );
    }
}
