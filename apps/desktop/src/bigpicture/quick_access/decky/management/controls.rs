use super::super::{
    PickerPluginIdentity, error_text,
    inventory::{Inventory, Plugin, displayable, reorder_saved_order},
    paint,
};
use super::{
    CANCEL, Catalog, DrawerRows, Failure, GRANTS_BTN, GrantItem, GrantNotice, GrantReview, Notice,
    PendingChange, Review, StageFailure, StageReview, WineCellarDefaultView, manage, qa_id, staging,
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
    RefreshWineCellarDefault,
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

#[derive(Clone, Copy)]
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

pub(super) const LIST_REFRESH_KEY: &str = "decky-manage-refresh";
pub(super) const DETAIL_REFRESH_KEY: &str = "decky-manage-detail-refresh";

pub(super) fn list_refresh_id() -> Id {
    qa_id(LIST_REFRESH_KEY)
}

pub(super) fn detail_refresh_id() -> Id {
    qa_id(DETAIL_REFRESH_KEY)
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
        Notice::OrderChanged => t!("Plugin order updated in Aurora."),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SearchEditSession {
    route_id: Id,
    entered_frame: u64,
    last_frame: u64,
}

#[derive(Default)]
pub(super) struct PluginSearch {
    query: String,
    session: Option<SearchEditSession>,
}

impl PluginSearch {
    pub(super) fn clear(&mut self) {
        self.query.clear();
        self.session = None;
    }

    #[cfg(test)]
    pub(super) fn fixture(query: &str) -> Self {
        Self { query: query.to_owned(), session: None }
    }

    #[cfg(test)]
    pub(super) fn query(&self) -> &str {
        &self.query
    }

    pub(super) fn filter(&self) -> SearchTerms {
        SearchTerms(self.query.split_whitespace().map(str::to_lowercase).collect())
    }

    // Same draft and same focus IDs, regardless of which result rows exist.
    // The text widget owns pointer/IME input; the drawer row owns pad focus.
    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, id: Id) -> bool {
        let rect = rows.next_rect(44.0);
        let clip = rows.clip.intersect(rows.ui.clip_rect());
        let active = rows.active && rows.ui.is_enabled() && rows.ui.is_visible();
        let full_visible = rect.is_positive()
            && rect.is_finite()
            && clip.is_positive()
            && clip.is_finite()
            && clip.contains_rect(rect);
        let hit = rows.focus.item(rows.ui, id, rect, Rect::NOTHING, rows.place);
        let text_id = id.with("query");
        let frame = rows.ui.ctx().cumulative_frame_nr();
        let discarding = rows.ui.ctx().will_discard();

        // Only a continuing, same-route, same-visit edit session on a fully
        // visible active row may keep egui text/IME focus across frames.
        // Any deactivation, clipping, focus departure, or visit gap revokes
        // stale text focus BEFORE TextEdit runs so queued IME/Text cannot
        // mutate an unseen or covered query.
        let same_visit = self.session.is_some_and(|s| {
            s.route_id == id
                && frame >= s.last_frame
                && frame.saturating_sub(s.last_frame) <= 1
        });
        let had_text_focus = rows.ui.memory(|m| m.has_focus(text_id));
        let session_can_keep_focus = active
            && full_visible
            && rows.focus.current == Some(id)
            && same_visit
            && had_text_focus;
        let can_edit_now = session_can_keep_focus
            && self.session.is_some_and(|s| frame > s.entered_frame);

        if !can_edit_now && had_text_focus {
            rows.ui.memory_mut(|m| m.surrender_focus(text_id));
        }
        if !session_can_keep_focus {
            self.session = None;
        }

        // Clipped pad-A only scrolls to reveal the row; it never requests text
        // focus or edits the query.
        if active && hit.activated && !full_visible {
            rows.focus.moved = true;
        }

        // Pointer click on a fully visible active row can still enter focus,
        // while a clipped or inactive row disables the TextEdit completely.
        // When pad-A activates a newly focused row, defer request_focus until
        // after TextEdit runs so same-frame A+Text cannot mutate the query.
        let pad_enter = active && full_visible && hit.activated && !can_edit_now;
        let field_enabled = active && full_visible;
        let mut field = egui::Ui::new(
            rows.ui.ctx().clone(),
            id.with("field"),
            egui::UiBuilder::new().max_rect(rect).layer_id(rows.ui.layer_id()),
        );
        field.set_clip_rect(clip);
        let prev_query = if !can_edit_now { Some(self.query.clone()) } else { None };
        let response = field
            .add_enabled_ui(field_enabled, |ui| {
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

        let mut pointer_entered = false;
        if field_enabled && (response.gained_focus() || response.clicked()) {
            rows.focus.current = Some(id);
            rows.focus.by_pointer = false;
            pointer_entered = !can_edit_now;
        }

        if let Some(prev) = prev_query {
            if self.query != prev {
                self.query = prev;
            }
        }

        if pad_enter {
            if !discarding {
                rows.ui.memory_mut(|m| m.request_focus(text_id));
                self.session = Some(SearchEditSession {
                    route_id: id,
                    entered_frame: frame,
                    last_frame: frame,
                });
            }
        } else if pointer_entered {
            if !discarding {
                if !response.has_focus() {
                    rows.ui.memory_mut(|m| m.request_focus(text_id));
                }
                self.session = Some(SearchEditSession {
                    route_id: id,
                    entered_frame: frame,
                    last_frame: frame,
                });
            }
        } else if session_can_keep_focus && (response.has_focus() || !can_edit_now) {
            if !can_edit_now && !discarding {
                rows.ui.memory_mut(|m| m.request_focus(text_id));
            }
            if !discarding {
                if let Some(s) = &mut self.session {
                    s.last_frame = frame;
                }
            }
        } else {
            self.session = None;
            if response.has_focus() {
                rows.ui.memory_mut(|m| m.surrender_focus(text_id));
            }
        }

        if rows.focus.current == Some(id) {
            rows.focus.ring_around_clipped(rect, 4.0 * rows.s, clip);
        }
        record_qa_focus_label(rows, id, rect, rows.focus.current == Some(id), t!("Search"));

        let editing = can_edit_now && !discarding && response.changed();
        let clear = !self.query.is_empty()
            && action_button(rows, id.with("clear"), icons::X, t!("Clear"), "", false);
        if clear {
            self.clear();
            if rows.ui.memory(|m| m.has_focus(text_id)) {
                rows.ui.memory_mut(|m| m.surrender_focus(text_id));
            }
            rows.focus.current = Some(id);
            rows.focus.by_pointer = false;
        }
        editing || clear
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

pub(super) fn catalog_search_id() -> Id {
    qa_id("decky-manage-search")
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
    let Some(catalog) = catalog else {
        if notice != Notice::Expired {
            rows.note(t!("Refresh to check the plugin list again."));
        }
        return None;
    };
    let update_badge = if updates.checking {
        t!("Checking…").to_owned()
    } else if let Some(list) = updates.candidates {
        if list.is_empty() {
            if catalog.complete() {
                t!("Up to date").to_owned()
            } else {
                t!("Unknown").to_owned()
            }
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
            rows.note(if catalog.complete() {
                t!("All installed plugins are up to date.")
            } else {
                t!("Refresh to check the plugin list again.")
            });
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
    catalog_results(rows, catalog, search)
}

// Same search-and-result path serves the installed list and replay tests.
fn catalog_results(rows: &mut DrawerRows<'_>, catalog: &Catalog, search: &mut PluginSearch) -> Option<Intent> {
    // A previously actionable row can become ambiguous between paints.
    // Retire its old press before redirecting to a still available control.
    if rows.focus.current.is_some_and(|id| catalog.ambiguous_plugin_focus(id)) {
        rows.focus.take_press();
        rows.focus.redirect_direction(catalog_search_id());
    }
    let edited = search.show(rows, catalog_search_id());
    if edited {
        // The previous frame may still point at a result which no longer
        // exists. Keep the editable entry in view, even on an empty result.
        rows.focus.redirect_direction(catalog_search_id());
    }
    let was_active = rows.active;
    rows.active &= !edited;
    let next = plugin_list(rows, catalog, &search.filter());
    rows.active = was_active;
    if edited { Some(Intent::SearchChanged) } else { next }
}

fn plugin_list(rows: &mut DrawerRows<'_>, catalog: &Catalog, filter: &SearchTerms) -> Option<Intent> {
    let mut shown = false;
    let mut ambiguous = false;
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
        let id = selected_id(entry);
        let selection = Selection::Loader(index);
        let actionable = catalog.actionable_plugin_row(selection).is_some();
        ambiguous |= !actionable;
        if summary(rows, id, icon, &entry.name, row_status, &data.summary(), true, actionable) {
            return Some(Intent::Select(selection));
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
        let id = local_id(plugin);
        let selection = Selection::Local(i);
        let actionable = catalog.actionable_plugin_row(selection).is_some();
        ambiguous |= !actionable;
        let activated = summary(
            rows,
            id,
            if read_only { icons::LOCK } else { icons::PUZZLE },
            &plugin.name,
            if read_only { t!("Read-only") } else { t!("Not listed by Loader") },
            &data.summary(),
            true,
            actionable,
        );
        if activated {
            return Some(Intent::Select(selection));
        }
    }
    if !shown && !filter.is_empty() {
        rows.note(t!("No results"));
    }
    if ambiguous {
        rows.note(t!("The plugin or its settings could not be verified. Refresh the list."));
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

// Measure complete bounded plugin text before the drawer allocates its
// focus/reveal row. A wide row keeps the native one-line label/value;
// narrow rows move the value beneath the title instead of obscuring it.
struct MeasuredDeckyText {
    galley: std::sync::Arc<egui::Galley>,
    bounds: Rect,
}

impl MeasuredDeckyText {
    fn new(galley: std::sync::Arc<egui::Galley>) -> Self {
        let ink = galley.mesh_bounds;
        let bounds = if ink.is_positive() && ink.min.is_finite() && ink.max.is_finite() {
            galley.rect.union(ink)
        } else {
            galley.rect
        };
        Self { galley, bounds }
    }

    fn size(&self) -> egui::Vec2 { self.bounds.size() }

    fn wrapped(p: &egui::Painter, text: &str, font: egui::FontId, width: f32) -> Self {
        let width = width.max(1.0);
        let mut result = Self::new(decky_wrap(p, text, font, width));
        // Wrapping uses advances; the actual rounded glyph ink can exceed
        // its logical allocation. Reflow complete text within the same
        // content cell, allowing glyph breaks, rather than clip or elide it.
        // Retain a bounded loop for widths narrower than one glyph.
        for _ in 0..4 {
            let overflow = result.size().x - width;
            if overflow <= 0.0 { break; }
            let mut job = (*result.galley.job).clone();
            let next_width = (job.wrap.max_width - overflow.max(1.0) - 1.0).max(1.0);
            if job.wrap.break_anywhere && next_width >= job.wrap.max_width { break; }
            job.wrap.break_anywhere = true;
            job.wrap.max_width = next_width;
            result = Self::new(p.layout_job(job));
        }
        result
    }

    fn paint(&self, p: &egui::Painter, pos: egui::Pos2, ink: Color32) {
        // Anchor the union of logical bounds and real ink, not just advance.
        p.galley(pos - self.bounds.min.to_vec2(), self.galley.clone(), ink);
    }
}

struct MeasuredDeckyPair {
    label: MeasuredDeckyText,
    value: MeasuredDeckyText,
    stacked: bool,
    pad: f32,
    left: f32,
    height: f32,
    value_y: f32,
}

fn decky_wrap(p: &egui::Painter, text: &str, font: egui::FontId, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = width.max(1.0);
    job.wrap.break_anywhere = text.split_whitespace().any(|part|
        paint::text_width(p, part, font.clone()) > job.wrap.max_width);
    job.append(text, 0.0, egui::text::TextFormat { font_id: font,
        color: Color32::PLACEHOLDER, ..Default::default() });
    p.layout_job(job)
}

impl MeasuredDeckyPair {
    fn measure(p: &egui::Painter, width: f32, s: f32, open: bool,
        label: &str, value: &str, minimum_css: f32) -> Self {
        let pad = ((if open { 18.0 } else { 16.0 }) * s).min(width * 0.10);
        let left = (pad + 36.0 * s).min(width * 0.39);
        let avail = (width - left - pad).max(1.0);
        let label_font = w::font_semibold(20.5 * s);
        let value_font = w::font_medium(18.0 * s);
        let l = MeasuredDeckyText::new(p.layout_no_wrap(label.to_owned(), label_font.clone(), Color32::PLACEHOLDER));
        let v = MeasuredDeckyText::new(p.layout_no_wrap(value.to_owned(), value_font.clone(), Color32::PLACEHOLDER));
        let gap = if value.is_empty() { 0.0 } else { 12.0 * s };
        let stacked = label.contains('\n') || value.contains('\n')
            || l.size().x + v.size().x + gap > avail;
        let (label, value) = if stacked {
            (MeasuredDeckyText::wrapped(p, label, label_font, avail),
             MeasuredDeckyText::wrapped(p, value, value_font, avail))
        } else { (l, v) };
        let value_y = 6.0 * s + label.size().y + 4.0 * s;
        let content_h = if stacked {
            if value.galley.text().is_empty() { 12.0 * s + label.size().y }
            else { value_y + value.size().y + 6.0 * s }
        } else { label.size().y.max(value.size().y) + 12.0 * s };
        Self { label, value, stacked, pad, left, height: (minimum_css*s).max(content_h).ceil(), value_y }
    }

    fn paint(&self, p: &egui::Painter, row: Rect, icon: &str, s: f32, ink: Color32, dim: Color32) {
        let p = p.with_clip_rect(row.intersect(p.clip_rect()));
        let top = row.top() + 6.0 * s;
        let icon_y = if self.stacked {
            top + p.fonts_mut(|fonts| fonts.row_height(&w::font_semibold(20.5 * s))) * 0.5
        } else { row.center().y };
        let icon_span = (self.left - self.pad).max(1.0);
        p.text(pos2(row.left() + self.pad, icon_y), Align2::LEFT_CENTER,
            icon, w::font((23.0 * s).min(icon_span * 0.8)), ink);
        let x = row.left() + self.left;
        let label_y = if self.stacked { top } else { row.center().y - self.label.size().y * 0.5 };
        self.label.paint(&p, pos2(x, label_y), ink);
        if !self.value.galley.text().is_empty() {
            let (vx, vy) = if self.stacked { (x, row.top() + self.value_y) }
                else { (row.right() - self.pad - self.value.size().x, row.center().y - self.value.size().y * 0.5) };
            self.value.paint(&p, pos2(vx, vy), dim);
        }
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
    let steam = super::mgmt_is_steam(rows);
    let measured = steam.then(|| MeasuredDeckyPair::measure(
        rows.ui.painter(), rows.span.span(), rows.s, rows.open_style, label, value, h));
    let rect = rows.next_rect(measured.as_ref().map_or(h, |m| m.height / rows.s));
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
    if let Some(measured) = measured {
        measured.paint(&rows.ui.painter().with_clip_rect(rows.clip), rect, icon, rows.s, ink, val_ink);
    } else {
        paint_button_text_with_colors(rows, rect, icon, label, value, ink, val_ink);
    }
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
    actionable: bool,
) -> bool {
    let steam = super::mgmt_is_steam(rows);
    let label = if displayable(name) { name } else { t!("Unknown") };
    // Plugin catalog cards need their distinct full name and status, even
    // when the same name has a long version/author. Existing grant summary
    // remains unchanged.
    let measured = (steam && record_label).then(|| {
        let pair = MeasuredDeckyPair::measure(rows.ui.painter(), rows.span.span(), rows.s,
            rows.open_style, label, state, 44.);
        let x = (54.0 * rows.s).min(rows.span.span() * 0.39);
        let detail = MeasuredDeckyText::wrapped(rows.ui.painter(), text, w::font_medium(16.0 * rows.s),
            (rows.span.span() - x - 16.0 * rows.s).max(1.0));
        let detail_y = (pair.height + 6.0 * rows.s).max(49.0 * rows.s);
        let height = (82.0 * rows.s).max(detail_y + detail.size().y + 8.0 * rows.s).ceil();
        (pair, x, detail, detail_y, height)
    });
    let rect = rows.next_rect(measured.as_ref().map_or(82., |(_, _, _, _, h)| *h / rows.s));
    if actionable && rows.active {
        // egui can classify a small movement beyond the hit edge as a click
        // on the widget that owned the down. A physical release must end in
        // this row's actual hit region. Leave non-pointer activation alone.
        let visible = rect.intersect(rows.clip).intersect(rows.ui.clip_rect());
        let terminal = rows.ui.input(|input| {
            let mut ups = input.raw.events.iter().filter_map(|event| match event {
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed: false, ..
                } => Some(*pos),
                _ => None,
            });
            let up = ups.next()?;
            Some((ups.next().is_none() && visible.is_positive() && visible.is_finite()
                && visible.contains(up)).then_some(visible))
        });
        if let Some(released_rect) = terminal {
            rows.focus.witness_next_pointer_click(id, released_rect);
        }
    }
    let hit = if !actionable {
        // A diagnostic card retains its layout, but never registers a
        // directional item or pointer target (even with an empty clip).
        let idle = if rows.open_style { Color32::from_white_alpha(9) } else { rows.theme.surface };
        let radius = if rows.open_style { 12.0 * rows.s } else { 10.0 * rows.s };
        rows.ui.painter().rect_filled(rect, paint::radius(radius), idle);
        crate::bigpicture::focus::Hit { focused: false, activated: false, glow: 0.0, response: None }
    } else if steam {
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
    if record_label && actionable {
        record_qa_focus_label(rows, id, rect, hit.focused, label);
    }
    let (ink, dim_ink) = if steam && hit.focused {
        (zoo::CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6)
    } else {
        (rows.theme.text, rows.theme.text_dim)
    };
    if let Some((pair, x, detail, detail_y, _)) = measured {
        top.max.y = rect.top() + pair.height;
        let p = rows.ui.painter().with_clip_rect(rect.intersect(rows.clip));
        pair.paint(&p, top, icon, rows.s, ink, dim_ink);
        detail.paint(&p, pos2(rect.left() + x, rect.top() + detail_y), dim_ink);
    } else {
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
    }
    rows.active && hit.activated
}

// Use the same measured wrapping as the native Decky detail rows, including
// long identifiers without spaces. The note does not become a second action.
fn wine_default_note(rows: &mut DrawerRows<'_>, text: &str) {
    let s = rows.s;
    let painter = rows.ui.painter().with_clip_rect(rows.clip);
    let width = rows.span.span() - 8.0 * s;
    let galley = decky_wrap(&painter, text, w::font_medium(16.0 * s), width);
    let pos = pos2(rows.span.min + 4.0 * s, rows.y);
    let height = galley.size().y;
    painter.galley(pos, galley, rows.theme.text);
    rows.y += height + 10.0 * s;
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
    #[cfg(test)]
    pub(super) fn visible_row_id(&self, id: Id, filter: &SearchTerms) -> Option<Id> {
        // A refresh may retain the manifest but replace author/filter fields.
        // Verify the actually visible current row, not yesterday's focus ID.
        let mut rows = (0..self.entries().len()).map(Selection::Loader)
            .chain((0..self.local.plugins.len()).map(Selection::Local))
            .filter(|selected| selected.id(self) == Some(id))
            .filter_map(|selected| self.visible_plugin_row(selected, filter));
        let first = rows.next()?;
        rows.next().is_none().then_some(first)
    }

    fn actionable_plugin_row(&self, selected: Selection) -> Option<Id> {
        if !self.unique_plugin_name(selected) {
            return None;
        }
        match selected {
            Selection::Loader(i) => {
                let id = selected_id(self.entries().get(i)?);
                unique_row(self.entries(), id).then_some(id)
            }
            Selection::Local(i) => {
                let plugin = self.local.plugins.get(i)?;
                let id = local_id(plugin);
                (!self.entries().iter().any(|entry| entry.name == plugin.name)
                    && self.local.plugins.iter().filter(|p| local_id(p) == id).count() == 1)
                    .then_some(id)
            }
        }
    }

    fn ambiguous_plugin_focus(&self, id: Id) -> bool {
        (0..self.entries().len()).map(Selection::Loader)
            .chain((0..self.local.plugins.len()).map(Selection::Local))
            .any(|selected| selected.id(self) == Some(id) && self.actionable_plugin_row(selected).is_none())
    }

    pub(super) fn visible_plugin_row(&self, selected: Selection, filter: &SearchTerms) -> Option<Id> {
        let id = self.actionable_plugin_row(selected)?;
        match selected {
            Selection::Loader(i) => {
                let entry = self.entries().get(i)?;
                let data = self.facts(entry);
                filter.matches([entry.name.as_str()].into_iter().chain(entry.version.as_deref()).chain(data.author))
                    .then_some(id)
            }
            Selection::Local(i) => {
                let plugin = self.local.plugins.get(i)?;
                let data = self.local_facts(plugin);
                filter.matches([plugin.name.as_str()].into_iter().chain(plugin.version.as_deref()).chain(data.author))
                    .then_some(id)
            }
        }
    }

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
                    return Ok(PendingChange::AuroraOrder { expected: saved_order.to_vec(), next: next_order });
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

    pub(super) fn wine_cellar_default_plugin(&self, selected: Selection) -> Option<&Plugin> {
        if !loader_supported(&self.state) {
            return None;
        }
        let (_, plugin) = self.plugin(selected.runtime()?).ok()?;
        super::super::local_bridge::is_declared_plugin(plugin).then_some(plugin)
    }

    pub(super) fn details(
        &self, rows: &mut DrawerRows<'_>, selected: Selection,
        diagnostic: Option<WineCellarDefaultView<'_>>,
    ) -> Option<Intent> {
        self.details_for(rows, selected, diagnostic, None, Notice::Ready)
    }

    pub(super) fn details_for(
        &self, rows: &mut DrawerRows<'_>, selected: Selection,
        diagnostic: Option<WineCellarDefaultView<'_>>, owner: Option<u64>,
        notice: Notice,
    ) -> Option<Intent> {
        if matches!(notice, Notice::QuarantineCleared | Notice::QuarantineReviewChanged)
            && let Some(text) = message(notice)
        {
            rows.note(text);
        }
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
        if let Some(hint) = plugin.wine_cellar_retry_hint_for(owner) {
            rows.note(&hint);
            let id = selected_id(entry).with("wine-cellar-default-diagnostic");
            if action_button(rows, id, icons::REFRESH, t!("Default Proton"), t!("Refresh"), false)
                && diagnostic != Some(WineCellarDefaultView::Reading)
            {
                // The accepted native intent owns the read; drawing or showing
                // the existing retry hint never starts default detection.
                return Some(Intent::RefreshWineCellarDefault);
            }
            match diagnostic {
                Some(WineCellarDefaultView::Reading) => wine_default_note(rows, t!("Loading…")),
                Some(WineCellarDefaultView::Unavailable) => wine_default_note(rows, t!("Unavailable")),
                Some(WineCellarDefaultView::Ready(label)) => wine_default_note(rows, label),
                None => {}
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
    use crate::test_textures::FrameTextures;

    let ctx = egui::Context::default();
    let mut textures = FrameTextures::default();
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
        textures.finish(&mut out);
        (activated, crate::test_textures::last_pass_widget(&ctx, target).is_some())
    };
    // No clickable/touch rect is registered on the transition despite focus;
    // A is discarded. A deliberate new A works on the active destination.
    assert_eq!(paint(false), (false, false));
    assert_eq!(paint(true), (true, true));
    // Re-enter the transition immediately after the same id was clickable.
    // Neither the old hit box nor a repeated A may leak through the fence.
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
        if summary(rows, grant_id(&entry.id), icon, &entry.name, scope, &detail, false, true) {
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
    use crate::test_textures::FrameTextures;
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
    fn w52_default_proton_receipt_keeps_long_name_within_steam_detail_at_100_to_150_percent() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(1600.0, 1200.0));
        let theme = ui::Theme::daylight();
        let text = "ProtonExperimentalVeryLongSyntheticLabel".repeat(4);
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            let span = egui::Rangef::new(80.0, 80.0 + 240.0 * scale);
            let clip = Rect::from_min_max(pos2(span.min, 60.0), pos2(span.max, 900.0));
            let mut focus = Focus::default();
            let mut bottom = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip, span,
                        y: 80.0, s: scale, active: true, place: Place::Page, open_style: true };
                    wine_default_note(&mut rows, &text);
                    bottom = rows.y;
                },
            );
            textures.finish(&mut out);
            let (shape, rendered) = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == text => Some((shape, t)),
                _ => None,
            }).expect("the complete native note was painted");
            let bounds = rendered.galley.rect.translate(rendered.pos.to_vec2());
            assert!(!rendered.galley.elided && rendered.galley.rows.len() > 1);
            assert!(shape.clip_rect.expand(0.01).contains_rect(bounds));
            assert!(bottom > bounds.bottom());
        }
    }

    #[test]
    fn w52_decky_plugin_long_name_state_and_action_use_measured_real_focus_row() {
        use crate::bigpicture::{focus::{Focus, Place}, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
        let screen = Rect::from_min_size(pos2(0., 0.), egui::vec2(1600., 1200.));
        let theme = ui::Theme::daylight();
        let name = "SyntheticLongPluginNameWithNoSpaceForSeveralCharacters and continued package name";
        let status = "Disabled and hidden";
        let detail = "1.2.3 · Author Synthetic test author with a long metadata identity";
        let action = "Review a long operation description for the same package";
        let value = "LongRollbackVersionIdentifier12345678901234567890";
        for (scale, body_width) in [(1.0_f32, 240.0), (1.25, 240.0), (1.42, 240.0 * 1.42),
                                    (1.5, 240.0), (1.5, 240.0 * 1.5)] {
            // Zoom can increase while the real drawer stays the same width.
            let span = egui::Rangef::new(80.0, 80.0 + body_width);
            let mut plugin_content_bottom = None;
            for focus_action in [false, true] {
                let plugin_id = qa_id("fixture-plugin");
                let action_id = qa_id("fixture-action");
                let target = if focus_action { action_id } else { plugin_id };
                let paint_rows = |textures: &mut FrameTextures, offset: f32| {
                    let mut focus = Focus::default();
                    focus.current = Some(target);
                    let mut focused_row = Rect::NOTHING;
                    let mut plugin_row = Rect::NOTHING;
                    let mut action_row = Rect::NOTHING;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus, clip: screen, span,
                            y: 80. - offset, s: scale, active: true, place: Place::Page, open_style: true };
                        let top = rows.y;
                        assert!(!summary(&mut rows, plugin_id, icons::PUZZLE, name, status, detail, true, true));
                        plugin_row = Rect::from_min_max(pos2(span.min, top), pos2(span.max, rows.y - 10.0 * scale));
                        if !focus_action { focused_row = rows.focus.focused().unwrap().0; }
                        let top = rows.y;
                        assert!(!action_button(&mut rows, action_id, icons::RESTORE, action, value, false));
                        action_row = Rect::from_min_max(pos2(span.min, top), pos2(span.max, rows.y - 10.0 * scale));
                        if focus_action { focused_row = rows.focus.focused().map_or(Rect::NOTHING, |row| row.0); }
                    });
                    textures.finish(&mut out);
                    (out, focused_row, plugin_row, action_row)
                };
                let (_, measured_focus, measured_plugin, measured_action) = paint_rows(&mut textures, 0.0);
                assert!(measured_plugin.bottom() < measured_action.top());
                let measured = if focus_action { measured_action } else { measured_plugin };
                assert!(measured_focus.expand(0.01).contains_rect(measured)
                    && measured.expand(0.01).contains_rect(measured_focus), "measure the real focus row");
                assert!(measured_focus.height() < screen.height(), "the complete selected row must fit in the actual viewport");
                // A 150% narrow drawer can have both tall rows exceed one
                // viewport. Do not demand text beyond the visible scroll clip.
                // Instead reveal this exact measured row, then verify every
                // character and actual focus geometry without widening the drawer.
                let offset = (measured_focus.bottom() - screen.bottom() + 1.0).max(0.0);
                let (out, focused_row, plugin_row, action_row) = paint_rows(&mut textures, offset);
                let expected_row = if focus_action { action_row } else { plugin_row };
                assert!(screen.contains_rect(expected_row));
                assert!(focused_row.expand(0.01).contains_rect(expected_row)
                    && expected_row.expand(0.01).contains_rect(focused_row), "actual measured focus row");
                let bounds = |expected: &str| {
                    out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text == expected => {
                            let logical = t.galley.rect.translate(t.pos.to_vec2());
                            let mesh = t.galley.mesh_bounds.translate(t.pos.to_vec2());
                            let bounds = if mesh.is_positive() { logical.union(mesh) } else { logical };
                            assert!(!t.galley.elided, "complete actual manifest/operation text");
                            assert!(shape.clip_rect.expand(0.01).contains_rect(bounds),
                                "scale={scale} width={body_width} text={expected:?} clip={:?} bounds={bounds:?}", shape.clip_rect);
                            Some(bounds)
                        }
                        _ => None,
                    }).expect("complete drawn text")
                };
                if focus_action {
                    let (d,e) = (bounds(action), bounds(value));
                    assert!(d.bottom() <= e.top());
                    assert!(plugin_content_bottom.unwrap() < d.top() + offset);
                    assert!(focused_row.height() > 56.0 * scale);
                    assert!(focused_row.expand(0.01).contains_rect(d) && focused_row.expand(0.01).contains_rect(e));
                } else {
                    let (a,b,c) = (bounds(name), bounds(status), bounds(detail));
                    assert!(a.bottom() <= b.top() && b.bottom() <= c.top());
                    assert!(focused_row.height() > 82.0 * scale);
                    assert!(focused_row.expand(0.01).contains_rect(a) && focused_row.expand(0.01).contains_rect(b)
                        && focused_row.expand(0.01).contains_rect(c));
                    plugin_content_bottom = Some(c.bottom() + offset);
                    if screen.contains_rect(measured_action) && offset == 0.0 {
                        // When both rows do fit, retain the original same-frame
                        // complete text and cross-row separation contract too.
                        let (d,e) = (bounds(action), bounds(value));
                        assert!(c.bottom() < d.top() && d.bottom() <= e.top());
                        assert!(measured_action.expand(0.01).contains_rect(d)
                            && measured_action.expand(0.01).contains_rect(e));
                    }
                }
            }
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

    use crate::bigpicture::steam_skin_switch::ActiveSkin;

    #[test]
    fn m46q_steam_bottom_catalog_row_pointer_bounds() {
        check_bottom_catalog_row(ActiveSkin::SteamGameMode);
    }

    #[test]
    fn m46q_aurora_bottom_catalog_row_pointer_bounds() {
        check_bottom_catalog_row(ActiveSkin::AuroraDefault);
    }

    fn check_bottom_catalog_row(skin: ActiveSkin) {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, Modifiers, PointerButton};

        let size = egui::vec2(440., 440.);
        let screen = Rect::from_min_size(pos2(0., 0.), size);
        let clip = Rect::from_min_max(pos2(20., 40.), pos2(420., 360.));
        let theme = ui::Theme::default();
        let names = (0..12).map(|i| format!("Synthetic Plugin {i:02}")).collect::<Vec<_>>();
        let make_catalog = |swapped: bool| {
            let mut entries = names.iter().map(|name| entry(name, false)).collect::<Vec<_>>();
            if swapped { entries.swap(10, 11); }
            Catalog::new(Inventory::default(),
                manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, &[])
        };
        let original = make_catalog(false);
        let reordered = make_catalog(true);
        let last = selected_id(&original.entries()[11]);
        let neighbor = selected_id(&original.entries()[10]);
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        let mut focus = Focus::default();
        focus.current = Some(last);
        let mut paint = |catalog: &Catalog, y: f32, active: bool, a: bool, events: Vec<Event>| {
            let mut result = None;
            let mut row = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.begin_drawer(ui, None, a && active, |_| false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus: &mut focus, clip, span: clip.x_range().shrink(8.),
                    y, s: 1., active, place: Place::Page, open_style: true,
                };
                result = plugin_list(&mut rows, catalog, &SearchTerms(Vec::new()));
                row = rows.focus.focused().map(|(rect, _)| rect);
                rows.focus.end(&[last], last);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let index = match result {
                Some(Intent::Select(Selection::Loader(i))) => Some(i),
                None => None,
                _ => panic!("unexpected management intent"),
            };
            let target = crate::test_textures::last_pass_widget(&ctx, last).map(|w| w.interact_rect);
            (index, row, target, focus.current)
        };

        let (_, row, _, _) = paint(&original, clip.top(), true, false, vec![]);
        let last_rect = row.expect("bottom row must register its logical reveal geometry");
        assert!(last_rect.top() >= clip.bottom(), "fixture must exceed the viewport");
        let y = clip.top() + clip.bottom() - 24. - last_rect.top();
        let (_, measured, hit, _) = paint(&original, y, true, false, vec![]);
        let measured = measured.expect("last row keeps focus while partially revealed");
        assert!(measured.bottom() > clip.bottom());
        let hit = hit.expect("visible fragment must remain a pointer target");
        assert_eq!(hit, measured.intersect(clip));

        // egui remembers the widget from down. The release two points
        // farther out is still within its click slop, not the drawer.
        let inside = pos2(hit.center().x, clip.bottom() - 1.);
        let outside = pos2(inside.x, clip.bottom() + 1.);
        assert_eq!(paint(&original, y, true, false, vec![Event::PointerMoved(inside), button(inside, true)]).0, None);
        assert_eq!(
            paint(&original, y, true, false, vec![Event::PointerMoved(outside), button(outside, false)]).0,
            None, "{skin:?}: bottom row must reject a release beyond its actual drawer clip"
        );
        assert_eq!(paint(&original, y, true, false, vec![Event::PointerMoved(inside), button(inside, true)]).0, None);
        assert_eq!(paint(&original, y, true, false, vec![button(inside, false)]).0, Some(11));

        // A release cannot select a replacement at the old coordinates
        // after a reorder, or activate on an inactive page transition.
        paint(&original, y, true, false, vec![Event::PointerMoved(inside), button(inside, true)]);
        assert_eq!(paint(&reordered, y, true, false, vec![button(inside, false)]).0, None);
        let (_, _, _, current) = paint(&reordered, y, true, false, vec![]);
        assert_eq!(current, Some(last));
        assert_ne!(last, neighbor);

        let (_, _, visible, _) = paint(&reordered, y, true, false, vec![]);
        let center = visible.expect("reordered focused row should be visible").center();
        assert!(clip.contains(center));
        paint(&reordered, y, true, false, vec![Event::PointerMoved(center), button(center, true)]);
        assert_eq!(paint(&reordered, y, false, false, vec![button(center, false)]).0, None);
        assert_eq!(paint(&reordered, y, true, false, vec![]).0, None);
        assert_eq!(paint(&reordered, y, true, true, vec![]).0, Some(10));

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

    #[test]
    fn m29c_controls_list_gates_check_updates_when_catalog_none_and_uses_up_to_date_copy_for_zero_updates() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let make_catalog = |truncated: bool| {
            let plugin = Plugin {
                name: "Sample Plugin".into(),
                version: Some("1.0.0".into()),
                api_version: Some(2),
                root: false,
                status: super::super::Status::Loaded,
                loaded_version: Some("1.0.0".into()),
            };
            let entry = Entry {
                name: plugin.name.clone(),
                version: plugin.version.clone(),
                hidden: false,
                disabled: false,
            };
            Catalog::new(
                Inventory {
                    plugins: vec![plugin],
                    version: Some("v3.3.1".into()),
                    truncated,
                    ..Default::default()
                },
                manage::Snapshot::test_snapshot("v3.3.1", vec![entry], false),
                None,
                &[],
            )
        };

        let run_list = |skin: ActiveSkin,
                        notice: Notice,
                        catalog: Option<&Catalog>,
                        updates: UpdateCheckView<'_>,
                        focus_target: Id,
                        press: bool| {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| {
                d.insert_temp(Id::unique("aurora_active_skin"), skin);
            });
            let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(440.0, 960.0));
            let theme = ui::Theme::default();
            let mut focus = Focus::default();
            focus.current = Some(focus_target);
            let mut search = PluginSearch::default();
            let mut intent = None;
            let mut check_exists = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, press);
                    let mut rows = DrawerRows {
                        ui,
                        theme: &theme,
                        focus: &mut focus,
                        clip: screen,
                        span: screen.x_range().shrink(16.0),
                        y: 20.0,
                        s: 1.0,
                        active: true,
                        place: Place::Page,
                        open_style: true,
                    };
                    intent = list(
                        &mut rows,
                        notice,
                        None,
                        catalog,
                        true,
                        updates,
                        OverlapContext::default(),
                        &mut search,
                    );
                    check_exists = rows.focus.exists(qa_id("decky-manage-check-updates"));
                },
            );
            let texts: Vec<String> = out
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            crate::test_textures::finish_frame(&ctx, &mut out);
            (intent, check_exists, texts)
        };

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
                    // 1. catalog == None: Check updates is gated/disabled, never emits Intent::CheckUpdates or "No results", and shows refresh hint.
                    let (intent, check_exists, texts) = run_list(
                        skin,
                        Notice::Failed(Failure::Unreachable),
                        None,
                        UpdateCheckView {
                            checking: false,
                            failed: false,
                            candidates: Some(&[]),
                        },
                        qa_id("decky-manage-check-updates"),
                        true,
                    );
                    assert!(intent.is_none(), "catalog=None must not emit CheckUpdates intent");
                    assert!(!check_exists, "catalog=None must gate Check updates button");
                    assert!(
                        texts.iter().any(|s| s == t!("Refresh to check the plugin list again.")),
                        "catalog=None must render refresh hint ({lang:?}/{skin:?}): {texts:?}"
                    );
                    assert!(
                        !texts.iter().any(|s| s == t!("No results")),
                        "catalog=None must never show false 'No results' ({lang:?}/{skin:?}): {texts:?}"
                    );
                    assert!(
                        !texts.iter().any(|s| s == t!("All installed plugins are up to date.")),
                        "catalog=None must never claim plugins are up to date ({lang:?}/{skin:?}): {texts:?}"
                    );

                    // Notice::Expired + catalog == None renders refresh hint once without duplication.
                    let (_, expired_check_exists, expired_texts) = run_list(
                        skin,
                        Notice::Expired,
                        None,
                        UpdateCheckView {
                            checking: false,
                            failed: false,
                            candidates: None,
                        },
                        list_refresh_id(),
                        false,
                    );
                    assert!(!expired_check_exists);
                    assert_eq!(
                        expired_texts
                            .iter()
                            .filter(|s| s.as_str() == t!("Refresh to check the plugin list again."))
                            .count(),
                        1,
                        "Expired notice must not duplicate refresh hint"
                    );

                    // 2. Valid complete catalog with 0 updates shows explicit up-to-date badge & note, not "No results".
                    let complete = make_catalog(false);
                    let (_, has_check, zero_texts) = run_list(
                        skin,
                        Notice::Ready,
                        Some(&complete),
                        UpdateCheckView {
                            checking: false,
                            failed: false,
                            candidates: Some(&[]),
                        },
                        qa_id("decky-manage-check-updates"),
                        false,
                    );
                    assert!(has_check, "valid catalog must expose Check updates");
                    assert!(
                        zero_texts.iter().any(|s| s == t!("Up to date")),
                        "0 updates must show Up to date badge ({lang:?}/{skin:?}): {zero_texts:?}"
                    );
                    assert!(
                        zero_texts.iter().any(|s| s == t!("All installed plugins are up to date.")),
                        "0 updates must show explicit up-to-date note ({lang:?}/{skin:?}): {zero_texts:?}"
                    );
                    assert!(
                        !zero_texts.iter().any(|s| s == t!("No results")),
                        "0 updates must not reuse search empty copy 'No results' ({lang:?}/{skin:?}): {zero_texts:?}"
                    );

                    // 3. Incomplete local catalog with 0 updates refuses to claim up-to-date or "No results".
                    let incomplete = make_catalog(true);
                    let (_, incomplete_has_check, incomplete_texts) = run_list(
                        skin,
                        Notice::Ready,
                        Some(&incomplete),
                        UpdateCheckView {
                            checking: false,
                            failed: false,
                            candidates: Some(&[]),
                        },
                        qa_id("decky-manage-check-updates"),
                        false,
                    );
                    assert!(incomplete_has_check);
                    assert!(incomplete_texts.iter().any(|s| s == t!("Unknown")));
                    assert!(incomplete_texts.iter().any(|s| s == t!("Refresh to check the plugin list again.")));
                    assert!(!incomplete_texts.iter().any(|s| s == t!("All installed plugins are up to date.")));
                    assert!(!incomplete_texts.iter().any(|s| s == t!("No results")));
                }
            });
        }
    }

    #[test]
    fn m30zu_details_for_renders_quarantine_receipt_notices_across_locales_and_scales() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let plugin = Plugin {
            name: "Synthetic Detail".into(),
            version: Some("1.0.0".into()),
            api_version: Some(2),
            root: false,
            status: super::super::Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let entry = Entry {
            name: plugin.name.clone(),
            version: plugin.version.clone(),
            hidden: false,
            disabled: false,
        };
        let catalog = Catalog::new(
            Inventory {
                plugins: vec![plugin],
                version: Some("v3.3.1".into()),
                ..Default::default()
            },
            manage::Snapshot::test_snapshot("v3.3.1", vec![entry], false),
            None,
            &[],
        );

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(440.0, 960.0));
        let theme = ui::Theme::default();

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42_f32] {
                    for notice in [
                        Notice::QuarantineCleared,
                        Notice::QuarantineReviewChanged,
                        Notice::Ready,
                    ] {
                        let mut focus = Focus::default();
                        let mut has_refresh = false;
                        let mut out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(screen),
                                ..Default::default()
                            },
                            |ui| {
                                focus.begin_drawer(ui, None, false, |_| false, false);
                                let mut rows = DrawerRows {
                                    ui,
                                    theme: &theme,
                                    focus: &mut focus,
                                    clip: screen,
                                    span: screen.x_range().shrink(16.0),
                                    y: 20.0,
                                    s: scale,
                                    active: true,
                                    place: Place::Page,
                                    open_style: true,
                                };
                                let _ = catalog.details_for(&mut rows, Selection::Loader(0), None, None, notice);
                                has_refresh = rows.focus.exists(detail_refresh_id());
                            },
                        );
                        let texts: Vec<String> = out
                            .shapes
                            .iter()
                            .filter_map(|clipped| match &clipped.shape {
                                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                                _ => None,
                            })
                            .collect();
                        textures.finish(&mut out);

                        assert!(has_refresh, "detail refresh button must stay focusable ({lang:?}@{scale})");
                        let cleared = message(Notice::QuarantineCleared).unwrap();
                        let changed = message(Notice::QuarantineReviewChanged).unwrap();
                        match notice {
                            Notice::QuarantineCleared => {
                                assert!(texts.iter().any(|s| s == cleared), "missing QuarantineCleared ({lang:?}@{scale}): {texts:?}");
                                assert!(!texts.iter().any(|s| s == changed));
                            }
                            Notice::QuarantineReviewChanged => {
                                assert!(texts.iter().any(|s| s == changed), "missing QuarantineReviewChanged ({lang:?}@{scale}): {texts:?}");
                                assert!(!texts.iter().any(|s| s == cleared));
                            }
                            Notice::Ready => {
                                assert!(!texts.iter().any(|s| s == cleared));
                                assert!(!texts.iter().any(|s| s == changed));
                            }
                            _ => unreachable!(),
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn m54d_discarded_search_input_does_not_rewrite_returned_catalog() {
        use crate::bigpicture::focus::{Focus, Place};
        for press_a in [false, true] {
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            let bounds = Rect::from_min_size(pos2(0., 0.), egui::vec2(420., 520.));
            let theme = ui::Theme::default();
            let catalog = Catalog::new(Inventory::default(),
                manage::Snapshot::test_snapshot("v3.3.1", vec![entry("Alpha", false), entry("Beta", false)], false), None, &[]);
            let id = catalog_search_id();
            let alpha = selected_id(&catalog.entries()[0]);
            let mut search = PluginSearch::fixture("Alpha");
            let mut focus = Focus::default();
            focus.current = Some(id);
            let mut step = |active, press, events, discard| {
                let mut result = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(bounds), events, ..Default::default()
                }, |ui| {
                    focus.begin_drawer(ui, None, press, |_| false, false);
                    if discard && ui.ctx().current_pass_index() == 0 {
                        ui.ctx().request_discard("returning/reordered Decky list");
                        assert!(ui.ctx().will_discard());
                    }
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus,
                        clip: bounds, span: bounds.x_range().shrink(8.), y: 20., s: 1.,
                        active, place: Place::Page, open_style: true };
                    let intent = catalog_results(&mut rows, &catalog, &mut search);
                    result.push((matches!(intent, Some(Intent::SearchChanged)),
                        matches!(intent, Some(Intent::Select(_)))));
                    rows.focus.end(&[id], id);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (result, search.query().to_owned(), focus.current, ctx.memory(|m| m.has_focus(id.with("query"))),
                    crate::test_textures::last_pass_widget(&ctx, alpha).is_some())
            };
            assert_eq!(step(true, true, vec![], false).1, "Alpha");
            assert!(step(true, false, vec![], false).3);
            let retired = step(true, press_a, vec![
                egui::Event::Text(" ghost".into()),
                egui::Event::Ime(egui::ImeEvent::Commit("stale".into())),
            ], true);
            assert_eq!(retired.0, vec![(false, false), (false, false)]);
            assert_eq!(retired.1, "Alpha", "discarded old search input is not a committed edit");
            assert_eq!(retired.2, Some(id));
            assert!(!retired.3);
            assert!(retired.4, "the final painted result must register for the next fresh contact");
            let late = step(true, false, vec![egui::Event::Text("late".into())], false);
            assert_eq!(late.1, "Alpha");
            let reenter = step(true, true, vec![egui::Event::Text("same-frame".into())], false);
            assert_eq!(reenter.1, "Alpha");
            assert!(reenter.3);
            let fresh = step(true, false, vec![egui::Event::Text("!".into())], false);
            assert_eq!(fresh.0, vec![(true, false)]);
            assert!(fresh.1.contains('!'));
            let saved = fresh.1;
            let covered = step(false, true, vec![egui::Event::Text("hidden".into())], false);
            assert_eq!(covered.1, saved);
            assert!(!covered.3);
            let returned = step(true, false, vec![egui::Event::Text("late".into())], false);
            assert_eq!(returned.1, saved);
            assert!(returned.0.iter().all(|r| *r == (false, false)));
        }
    }

    #[test]
    fn m54d_catalog_mixed_contact_removal_reveals_live_focus_not_recycled_ordinal() {
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            let bounds = Rect::from_min_size(pos2(0., 0.), egui::vec2(440., 440.));
            let clip = Rect::from_min_max(pos2(12., 40.), pos2(428., 380.));
            let theme = ui::Theme::default();
            let names = (0..12).map(|i| format!("Synthetic {i:02}")).collect::<Vec<_>>();
            let make = |replace| {
                let mut entries = names.iter().map(|n| entry(n, false)).collect::<Vec<_>>();
                if replace { entries.pop(); entries.swap(9, 10); entries.push(entry("Synthetic Replacement", false)); }
                Catalog::new(Inventory::default(), manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, &[])
            };
            let before = make(false);
            let after = make(true);
            let last = selected_id(&before.entries()[11]);
            let replacement = selected_id(&after.entries()[11]);
            let search_id = catalog_search_id();
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
            let mut focus = Focus::default();
            focus.current = Some(last);
            let mut search = PluginSearch::fixture("Synthetic");
            let touch = |finger, pressed, pos| vec![
                Event::PointerMoved(pos),
                Event::Touch { device_id: TouchDeviceId(1), id: TouchId(finger), pos, force: None,
                    phase: if pressed { TouchPhase::Start } else { TouchPhase::End } },
                Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
            ];
            let mut step = |c: &Catalog, y, active, a, events| {
                let mut selected = None;
                let mut geometry = None;
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(bounds), events, ..Default::default()
                }, |ui| {
                    focus.begin_drawer(ui, None, a && active, |_| false, false);
                    let mut rows = DrawerRows { ui, theme: &theme, focus: &mut focus,
                        clip, span: clip.x_range().shrink(8.), y, s: 1., active,
                        place: Place::Page, open_style: true };
                    selected = match catalog_results(&mut rows, c, &mut search) {
                        Some(Intent::Select(s)) => s.id(c),
                        _ => None,
                    };
                    geometry = rows.focus.focused().map(|(rect, _)| rect);
                    rows.focus.end(&[search_id], search_id);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (selected, geometry, focus.current, crate::test_textures::last_pass_widget(&ctx, replacement)
                    .map(|w| w.interact_rect))
            };
            let initial = step(&before, clip.top(), true, false, vec![]);
            assert!(initial.0.is_none());
            let initial_rect = initial.1.expect("last logical row measured");
            assert!(initial_rect.top() > clip.bottom());
            let y = clip.top() + clip.bottom() - 35. - initial_rect.top();
            let ready = step(&before, y, true, false, vec![]);
            let hit = ready.1.unwrap().intersect(clip);
            assert!(hit.is_positive());
            let pos = hit.center();
            assert!(step(&before, y, true, true, touch(1, true, pos)).0.is_none());
            // Back is starting while the list refresh removes the original row.
            assert!(step(&after, y, false, true, touch(1, false, pos)).0.is_none());
            let returned = step(&after, y, true, false, vec![]);
            assert!(returned.0.is_none());
            assert_ne!(returned.2, Some(last));
            let current = returned.2.expect("must recover a logical row");
            assert!(current == search_id || after.visible_row_id(current, &PluginSearch::fixture("Synthetic").filter()).is_some());
            let target = returned.3.expect("replacement row has current actual hit bounds");
            assert!(clip.contains(target.center()));
            assert!(step(&after, y, true, false, touch(2, true, target.center())).0.is_none());
            assert_eq!(step(&after, y, true, false, touch(2, false, target.center())).0, Some(replacement));
        }
    }

    #[test]
    fn w53_m57l_saved_permission_release_stays_on_its_visible_grant_after_refresh() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };
        use egui::{Event, Modifiers, PointerButton};

        let grant = |id: &str, root| GrantItem {
            name: "Synthetic same-name plugin".into(),
            version: "1.0.0".into(),
            method: LOCAL_BRIDGE_READ.into(),
            root,
            id: id.into(),
        };
        let original = [
            grant("aaaaaaaa11111111", false),
            grant("bbbbbbbb22222222", true),
        ];
        let reordered = [original[1].clone(), original[0].clone()];
        let removed = [original[0].clone()];
        let target = grant_id(&original[1].id);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for skin in [ActiveSkin::SteamGameMode, ActiveSkin::AuroraDefault] {
            for scale in [1.0, 1.5] {
                let screen = Rect::from_min_size(pos2(0., 0.), egui::vec2(460., 650.));
                let clip = Rect::from_min_max(pos2(20., 34.), pos2(440., 440.));
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
                let mut textures = FrameTextures::default();
                let theme = ui::Theme::default();
                let mut focus = Focus::default();
                focus.current = Some(target);
                let back = qa_id("fixture-grants-back");
                let mut frame = |entries: &[GrantItem], y, events, press| {
                    let mut result = None;
                    let mut geometry = None;
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            focused: true,
                            events,
                            screen_rect: Some(screen),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, press, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip,
                                span: clip.x_range().shrink(8.),
                                y,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            result =
                                grants_list(&mut rows, GrantNotice::Ready, false, Some(entries));
                            geometry = rows.focus.focused().map(|(rect, _)| rect);
                            rows.focus.end(&[back], back);
                        },
                    );
                    textures.finish(&mut out);
                    let selected = match result {
                        Some(GrantIntent::Review(index)) => {
                            Some(entries[index].id.as_str().to_owned())
                        }
                        None => None,
                        Some(GrantIntent::Refresh) => panic!("unexpected refresh"),
                    };
                    (selected, geometry, focus.current)
                };

                let rect = frame(&original, clip.top(), vec![], false)
                    .1
                    .expect("logical grant row");
                // Reveal only part of the last row: a down inside followed by a
                // two-point release outside the clip still matches egui click slop.
                let y = clip.top() + clip.bottom() - 26. - rect.top();
                let rect = frame(&original, y, vec![], false)
                    .1
                    .expect("revealed grant row");
                assert!(rect.top() < clip.bottom() && rect.bottom() > clip.bottom());
                let inside = pos2(rect.center().x, clip.bottom() - 1.);
                let outside = pos2(inside.x, clip.bottom() + 1.);
                assert!(
                    frame(
                        &original,
                        y,
                        vec![Event::PointerMoved(inside), button(inside, true)],
                        false
                    )
                    .0
                    .is_none()
                );
                assert_eq!(
                    frame(
                        &original,
                        y,
                        vec![Event::PointerMoved(outside), button(outside, false)],
                        false
                    )
                    .0,
                    None,
                    "a clipped release must not open a saved permission review ({skin:?}@{scale})"
                );
                assert!(
                    frame(
                        &original,
                        y,
                        vec![Event::PointerMoved(inside), button(inside, true)],
                        false
                    )
                    .0
                    .is_none()
                );
                assert_eq!(
                    frame(&original, y, vec![button(inside, false)], false)
                        .0
                        .as_deref(),
                    Some(original[1].id.as_str())
                );

                // A late release doesn't follow the recycled ordinal after
                // reorder; fresh controller input follows the distinct ID.
                assert!(
                    frame(&original, y, vec![button(inside, true)], false)
                        .0
                        .is_none()
                );
                assert!(
                    frame(&reordered, y, vec![button(inside, false)], false)
                        .0
                        .is_none()
                );
                assert_eq!(frame(&reordered, y, vec![], false).2, Some(target));
                assert_eq!(
                    frame(&reordered, y, vec![], true).0.as_deref(),
                    Some(original[1].id.as_str())
                );
                assert!(frame(&removed, y, vec![], true).0.is_none());
            }
        }
    }
}
