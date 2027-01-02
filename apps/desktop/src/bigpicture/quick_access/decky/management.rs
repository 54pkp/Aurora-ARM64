//! Native Decky management. Only the confirmation page owns a Plan.
//! Plugin WebViews have no entry point into this state machine.

mod controls;
mod staging;

use super::grants;
use super::health_guard::{HealthGuard, PluginHealth};
use super::inventory::{Inventory, Status, apply_saved_order};
use super::loader::{
    Failure,
    manage::{self, Outcome, Plan},
};
use super::native_modal::{
    PickerEntry, list_scoped_entries_with_extra_root, qa_p09b_zip_root, resolve_home_root,
    validate_qa_p09b_zip_root, validate_scoped_dir_with_extra_root,
    validate_scoped_path_with_extra_root,
};
#[cfg(test)]
use super::native_modal::validate_scoped_path;
use super::services::FilePickerRequest;
use super::{DrawerRows, Frame, Navigation, SectionState, dedicated_session, qa_id};
use crate::bigpicture::paint as bp_paint;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::modals::zoo;
use controls::{Choice, Selection};
use egui::{Align2, Color32, CornerRadius, Id, Rect, Stroke, pos2, vec2};
use i18n::t;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use ui::{icons, widgets as w};

fn mgmt_is_steam(rows: &DrawerRows<'_>) -> bool {
    crate::bigpicture::quick_access::is_steam_skin(rows.ui.ctx())
}

/// Reuse the unified 48px sticky SteamOS Decky header across Management and all
/// its subpages in `SteamGameMode`, while retaining `mgmt_button` for `AuroraDefault`.
fn with_mgmt_header<T>(
    rows: &mut DrawerRows<'_>,
    ui_id_salt: &str,
    title: &str,
    aurora_back_label: &str,
    actions: &[super::SteamHeaderAction<'_>],
    body: impl FnOnce(&mut DrawerRows<'_>, bool, Option<usize>) -> T,
) -> T {
    if !mgmt_is_steam(rows) {
        let back = mgmt_button(rows, qa_id(BACK), icons::BACK, aurora_back_label, "", false);
        return body(rows, back, None);
    }
    super::with_steam_decky_header(
        rows,
        ui_id_salt,
        super::SteamDeckyHeaderSpec {
            back_id: Some(qa_id(BACK)),
            title,
            pill: "",
            actions,
        },
        |body_rows, outcome| body(body_rows, outcome.back_activated, outcome.action_activated),
    )
}

/// SteamOS `/zoo/*` flat white-inversion row for Decky management inside the QAM/drawer.
/// Preserves exact `rows.active` clip gating, `rows.place`, `qa_id(...)` identity, and
/// `AuroraDefault` 0-regression fallback.
fn mgmt_button(
    rows: &mut DrawerRows<'_>,
    id: Id,
    icon: &str,
    label: &str,
    value: &str,
    danger: bool,
) -> bool {
    if !mgmt_is_steam(rows) {
        return rows.button(id, icon, label, value, danger);
    }
    let s = rows.s;
    let row_h = (48.0 * s).max(bp_paint::MIN_HIT_TARGET_PX);
    let rect = Rect::from_min_size(pos2(rows.span.min, rows.y), vec2(rows.span.span(), row_h));
    rows.y = rect.bottom() + zoo::CARD_GAP_CSS * s;
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let hit = rows.focus.item(rows.ui, id, rect, clip, rows.place);
    if hit.focused {
        rows.focus.hide_ring();
    }
    if !label.is_empty() {
        let qa_rect = if rows.clip.is_positive() { rect.intersect(rows.clip) } else { rect };
        if qa_rect.is_positive() {
            crate::bigpicture::qa_state::record_focus_label(id, qa_rect, label);
        } else if hit.focused && rect.is_positive() {
            crate::bigpicture::qa_state::record_focus_label(id, rect, label);
        }
    }
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    if hit.focused {
        if danger {
            p.rect_filled(rect, CornerRadius::ZERO, SpPalette::DESTRUCTIVE_RED);
        } else {
            zoo::paint_zoo_focus_ring(&p, rect, zoo::ZooFocusStyle::WhiteInversionMenuRow, s);
        }
    } else {
        zoo::paint_field_card(&p, rect, false, s);
    }
    p.line_segment(
        [pos2(rect.left(), rect.bottom()), pos2(rect.right(), rect.bottom())],
        Stroke::new((1.0 * s).max(1.0), SpPalette::FIELD_SEPARATOR),
    );
    let (ink, sub_ink, icon_ink) = if hit.focused {
        if danger {
            (SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS, SpPalette::HIGH_EMPHASIS)
        } else {
            (zoo::CONTEXT_MENU_FOCUSED_INK, SpPalette::GREYNEUTRAL_6, zoo::CONTEXT_MENU_FOCUSED_INK)
        }
    } else if danger {
        (SpPalette::DESTRUCTIVE_RED, SpPalette::GREYNEUTRAL_11, SpPalette::DESTRUCTIVE_RED)
    } else {
        (SpPalette::FIELD_LABEL, zoo::CONTEXT_MENU_IDLE_INK, SpPalette::GREYNEUTRAL_11)
    };
    let pad_x = zoo::CONTEXT_MENU_PAD_CSS * s;
    let cy = rect.center().y;
    let mut text_x = rect.left() + pad_x;
    if !icon.is_empty() {
        p.text(pos2(text_x + 9.0 * s, cy), Align2::CENTER_CENTER, icon, w::font(16.0 * s), icon_ink);
        text_x += 28.0 * s;
    }
    let val_w = if value.is_empty() {
        0.0
    } else {
        let font = w::font(14.5 * s);
        let max_v = ((rect.width() - pad_x * 2.0) * 0.44).max(1.0);
        let w_px = p.layout_no_wrap(value.to_owned(), font.clone(), sub_ink).size().x.min(max_v);
        bp_paint::line(&p, pos2(rect.right() - pad_x, cy), Align2::RIGHT_CENTER, value, font, sub_ink, w_px);
        w_px + 10.0 * s
    };
    if !label.is_empty() {
        bp_paint::line(
            &p,
            pos2(text_x, cy),
            Align2::LEFT_CENTER,
            label,
            if hit.focused { w::font_medium(16.0 * s) } else { w::font(16.0 * s) },
            ink,
            (rect.right() - pad_x - val_w - text_x).max(1.0),
        );
    }
    hit.activated
}

fn mgmt_heading(rows: &mut DrawerRows<'_>, label: &str) {
    if !mgmt_is_steam(rows) {
        rows.heading(label);
        return;
    }
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    zoo::paint_zoo_section_heading(&p, rows.span.min, &mut rows.y, rows.span.span(), label, false, rows.s);
}

fn mgmt_note(rows: &mut DrawerRows<'_>, text: &str) {
    if !mgmt_is_steam(rows) {
        rows.note(text);
        return;
    }
    let s = rows.s;
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    let r = bp_paint::wrapped(
        &p,
        pos2(rows.span.min + 4.0 * s, rows.y),
        text,
        w::font(15.0 * s),
        SpPalette::GREYNEUTRAL_12,
        (rows.span.span() - 8.0 * s).max(40.0),
        4,
    );
    rows.y = r.bottom() + 10.0 * s;
}

fn mgmt_status_card(rows: &mut DrawerRows<'_>, text: &str, accent: Color32) {
    if !mgmt_is_steam(rows) {
        rows.note(text);
        return;
    }
    let s = rows.s;
    let pad_x = zoo::CARD_PAD_CSS * s;
    let pad_y = 10.0 * s;
    let inner_w = (rows.span.span() - pad_x * 2.0 - 6.0 * s).max(40.0);
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    let galley = p.layout(text.to_owned(), w::font(14.5 * s), SpPalette::FIELD_LABEL, inner_w);
    let card_h = (galley.size().y + pad_y * 2.0).max(38.0 * s);
    let card = Rect::from_min_size(pos2(rows.span.min, rows.y), vec2(rows.span.span(), card_h));
    zoo::paint_field_card(&p, card, false, s);
    p.rect_filled(
        Rect::from_min_size(card.min, vec2((3.0 * s).max(2.0), card.height())),
        CornerRadius::ZERO,
        accent,
    );
    p.galley(pos2(card.left() + pad_x + 4.0 * s, card.top() + pad_y), galley, SpPalette::FIELD_LABEL);
    rows.y = card.bottom() + 10.0 * s;
}

fn store_filter_id(updates_only: bool) -> Id {
    qa_id("decky-store-filter").with(updates_only)
}

fn store_filter_rects(rect: Rect, s: f32) -> [Rect; 2] {
    let pad = (6.0 * s).min(rect.width() * 0.1);
    let gap = (zoo::PILL_TAB_GAP_CSS * s).min(rect.width() * 0.1);
    let inner = rect.shrink2(vec2(pad, (4.0 * s).min(rect.height() * 0.1)));
    let width = (inner.width() - gap) * 0.5;
    [
        Rect::from_min_size(inner.min, vec2(width, inner.height())),
        Rect::from_min_size(pos2(inner.right() - width, inner.top()), vec2(width, inner.height())),
    ]
}

fn mgmt_store_filter_bar(rows: &mut DrawerRows<'_>, updates_only: bool) -> Option<bool> {
    let labels = [t!("All plugins"), t!("Updates only")];
    if !mgmt_is_steam(rows) {
        let mut target = None;
        for (label, option) in labels.into_iter().zip([false, true]) {
            if mgmt_button(rows, store_filter_id(option), icons::SORT, label, "", false)
                && rows.active && option != updates_only
            {
                target = Some(option);
            }
        }
        return target;
    }
    let s = rows.s;
    let rect = Rect::from_min_size(
        pos2(rows.span.min, rows.y),
        vec2(rows.span.span(), (48.0 * s).max(bp_paint::MIN_HIT_TARGET_PX)),
    );
    rows.y = rect.bottom() + 8.0 * s;
    let clip = if rows.active { rows.clip } else { Rect::NOTHING };
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    zoo::paint_field_card(&p, rect, false, s);
    let mut target = None;
    for ((pill, label), option) in store_filter_rects(rect, s).into_iter().zip(labels).zip([false, true]) {
        let id = store_filter_id(option);
        let hit = rows.focus.item(rows.ui, id, pill, clip, rows.place);
        zoo::paint_pill_tab(&p, pill, label, updates_only == option, s);
        if hit.focused {
            rows.focus.ring_around_clipped(pill, zoo::CARD_RADIUS_CSS * s, rows.clip);
        }
        if pill.intersect(rows.clip).is_positive() {
            crate::bigpicture::qa_state::record_focus_label(id, pill.intersect(rows.clip), label);
        }
        if rows.active && hit.activated && pill.intersect(clip).is_positive() && option != updates_only {
            target = Some(option);
        }
    }
    target
}

fn store_refresh_id() -> Id {
    qa_id("decky-store-refresh")
}

fn store_description_layout(s: f32, width: f32, description: &str) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple(
        description.to_owned(),
        w::font(15.0 * s),
        SpPalette::GREYNEUTRAL_12,
        width.max(1.0),
    );
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job
}

fn mgmt_store_description(rows: &mut DrawerRows<'_>, description: &str) {
    let s = rows.s;
    let p = rows.ui.painter().with_clip_rect(rows.clip);
    let job = store_description_layout(s, rows.span.span() - 8.0 * s, description);
    let galley = p.layout_job(job);
    let pos = pos2(rows.span.min + 4.0 * s, rows.y);
    let rect = Rect::from_min_size(pos, galley.size());
    p.galley(pos, galley, SpPalette::GREYNEUTRAL_12);
    rows.y = rect.bottom() + 10.0 * s;
}

const BACK: &str = "decky-manage-back";
const CANCEL: &str = "decky-manage-cancel";
const GRANTS_BTN: &str = "decky-manage-grants";
const REVIEW_LIMIT: Duration = Duration::from_secs(30);
const STAGE_ROLLBACK_PREPARE_TIMEOUT: Duration = Duration::from_secs(15);
const STAGE_ZIP_PREPARE_TIMEOUT: Duration = Duration::from_secs(30);
const STAGE_STORE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const STAGE_UNINSTALL_PREPARE_TIMEOUT: Duration = Duration::from_secs(15);
const STAGE_VERIFY_POLL_REPAINT: Duration = Duration::from_millis(250);

struct RepaintOnDrop(egui::Context);
impl Drop for RepaintOnDrop {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

struct Catalog {
    local: Inventory,
    state: manage::Snapshot,
    entries: Vec<manage::Entry>,
    staging: Option<staging::StagingState>,
}

impl Catalog {
    fn new(
        mut local: Inventory,
        state: manage::Snapshot,
        staging: Option<staging::StagingState>,
        saved_order: &[String],
    ) -> Self {
        let mut entries = state.plugins().to_vec();
        if !state.alphabetical() && !saved_order.is_empty() {
            apply_saved_order(&mut entries, saved_order, |e| e.name.as_str());
            local.apply_order(saved_order);
        }
        Self {
            local,
            state,
            entries,
            staging,
        }
    }

    pub(super) fn entries(&self) -> &[manage::Entry] {
        &self.entries
    }

    // An apparently valid Loader row can outlive a failed upgrade or a
    // changed local package. Require agreement with the current inventory
    // and stage ledger before publishing; this does not prove backend health.
    fn confirms_upgrade_catalog(&self, name: &str, require_stage_record: bool) -> bool {
        if !self.complete() {
            return false;
        }
        let Some(stage) = &self.staging else { return false };
        let mut local = self.local.plugins.iter().filter(|plugin| plugin.name == name);
        let Some(plugin) = local.next() else { return false };
        let Some(version) = plugin.version.as_deref() else { return false };
        let ledger_matches = match stage.plugins.get(name) {
            Some(record) => record.active.version == version
                && plugin.root == record.active.root
                && plugin.api_version == Some(record.active.api_version),
            // A pre-publication rejection can leave a legitimate external
            // package with no stage record; a disk receipt cannot.
            None => !require_stage_record,
        };
        local.next().is_none() && ledger_matches && self.state.lists_consistent_version(name, version)
    }

    fn apply_saved_order(&mut self, saved_order: &[String]) {
        if !self.state.alphabetical() && !saved_order.is_empty() {
            apply_saved_order(&mut self.entries, saved_order, |e| e.name.as_str());
            self.local.apply_order(saved_order);
        }
    }

    fn unique_plugin_name(&self, selected: Selection) -> bool {
        let Some(name) = (match selected {
            Selection::Loader(i) => self.entries.get(i).map(|e| e.name.as_str()),
            Selection::Local(i) => self.local.plugins.get(i).map(|p| p.name.as_str()),
        }) else {
            return false;
        };
        // The inventory scanner removes duplicate manifests from plugins;
        // a single Loader record is still ambiguous when that scan said so.
        !self.local.ambiguous_names.contains(name)
            && self.entries.iter().filter(|e| e.name == name).count() <= 1
            && self.local.plugins.iter().filter(|p| p.name == name).count() <= 1
    }
}

pub(super) enum PendingChange {
    Loader(Plan),
    /// User-reordered plugin order persisted in Aurora's config without
    /// overwriting Decky Loader's `settings.json`.
    AuroraOrder { expected: Vec<String>, next: Vec<String> },
    ClearQuarantine(QuarantineReview),
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum StageFailure {
    NoRollbackBackup,
    BackupMissing,
    DigestMismatch,
    PreconditionChanged,
    CorruptPackage,
    NoChange,
    StateCorrupt,
    Other,
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
enum Notice {
    #[default]
    Start,
    Ready,
    Expired,
    Verified,
    OrderChanged,
    ReadbackMismatch,
    Queued,
    Unknown,
    Failed(Failure),
    ReadOnlyLocked,
    StageApplied {
        operation: staging::Operation,
        grants: staging::GrantInvalidation,
    },
    StageFailed(StageFailure),
    #[cfg_attr(not(test), allow(dead_code))]
    ReloadWrittenHealthUnknown,
    RollbackDiskOnly { grants: staging::GrantInvalidation },
    #[cfg_attr(not(test), allow(dead_code))]
    UpgradeRecovery { disk: staging::DiskRecovery },
    QuarantineCleared,
    QuarantineReviewChanged,
}

// Keep the frozen disk receipt separate from transient refresh_error. The
// controls module also consumes Notice for ordinary (non-staging) operations.
#[derive(Debug, Default, Copy, Clone)]
struct StageReceipt {
    synced: bool,
}

impl StageReceipt {
    fn list_notice(self, notice: Notice) -> (Notice, Option<&'static str>) {
        if !self.synced && matches!(notice, Notice::StageApplied { .. }) {
            (Notice::Start, Some(t!("The plugin change was saved to disk, but the Loader state was not verified. Refresh the list or reload Decky Loader.")))
        } else {
            (notice, None)
        }
    }

    fn clears_isolation(self, operation: staging::Operation, plugin: &str) -> bool {
        self.synced && !is_npu_protected(plugin) && operation == staging::Operation::Install
    }
}

struct Review {
    plan: PendingChange,
    choice: Choice,
    confirm_id: Id,
    until: Instant,
    shown_at: Option<u64>,
}

struct StageReview {
    plan: staging::StagedPlan,
    confirm_id: Id,
    until: Instant,
    shown_at: Option<u64>,
}

pub(super) fn is_npu_protected(name: &str) -> bool {
    staging::is_npu_locked(name)
}

fn shared_health_guard() -> &'static Mutex<HealthGuard> {
    static GUARD: OnceLock<Mutex<HealthGuard>> = OnceLock::new();
    GUARD.get_or_init(|| Mutex::new(HealthGuard::new()))
}

fn lock_health_guard() -> MutexGuard<'static, HealthGuard> {
    shared_health_guard().lock().unwrap_or_else(|e| e.into_inner())
}

// One token per current quarantine. An old confirmation cannot release a new
// quarantine of an identically named package, even with the same crash count.
fn quarantine_tokens() -> MutexGuard<'static, std::collections::BTreeMap<String, Arc<()>>> {
    static TOKENS: OnceLock<Mutex<std::collections::BTreeMap<String, Arc<()>>>> = OnceLock::new();
    TOKENS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RetryIdentity { version: String, root: bool, api: Option<u32> }

pub(super) struct QuarantineReview {
    name: String,
    identity: Option<RetryIdentity>,
    token: Option<Arc<()>>,
}

impl QuarantineReview {
    fn capture(name: String, catalog: Option<&Catalog>) -> Self {
        let identity = catalog.and_then(|c| c.retry_identity(&name));
        let guard = lock_health_guard();
        let token = (!is_npu_protected(&name) && guard.is_quarantined(&name))
            .then(|| quarantine_tokens().entry(name.clone()).or_default().clone());
        Self { name, identity, token }
    }

    fn current(&self, catalog: &Catalog) -> bool {
        let guard = lock_health_guard();
        self.identity.is_some() && self.identity == catalog.retry_identity(&self.name)
            && guard.is_quarantined(&self.name)
            && self.token.as_ref().zip(quarantine_tokens().get(&self.name)).is_some_and(|(a, b)| Arc::ptr_eq(a, b))
    }

    fn clear(self, catalog: Option<&Catalog>) -> bool {
        let found = catalog.and_then(|c| c.retry_identity(&self.name));
        self.clear_identity(found)
    }

    fn clear_identity(self, found: Option<RetryIdentity>) -> bool {
        self.identity.is_some() && self.identity == found
            && self.token.as_ref().is_some_and(|token| clear_quarantine_if(&self.name, Some(token)))
    }
}

impl Catalog {
    fn retry_identity(&self, name: &str) -> Option<RetryIdentity> {
        if is_npu_protected(name) || self.local.unavailable || self.local.truncated || self.local.unreadable != 0 {
            return None;
        }
        let mut found = self.local.plugins.iter().filter(|p| p.name == name);
        let plugin = found.next()?;
        let version = plugin.version.as_ref().filter(|v| super::inventory::displayable(v))?;
        // Offline isolated packages may be absent from Loader, but conflicting
        // live identities and packages requiring root cannot be released here.
        let mut live = self.entries().iter().filter(|entry| entry.name == name);
        if plugin.root || found.next().is_some()
            || plugin.loaded_version.as_ref().is_some_and(|loaded| loaded != version)
            || live.next().is_some_and(|entry| entry.version.as_ref() != Some(version))
            || live.next().is_some()
        {
            return None;
        }
        Some(RetryIdentity { version: version.clone(), root: plugin.root, api: plugin.api_version })
    }
}

/// Query the current sliding-window health snapshot for `plugin`.
pub(super) fn plugin_health(plugin: &str) -> PluginHealth {
    lock_health_guard().health(plugin)
}

/// Returns `true` when `plugin` is currently quarantined by `HealthGuard`.
pub(super) fn plugin_is_quarantined(plugin: &str) -> bool {
    lock_health_guard().is_quarantined(plugin)
}

/// Returns `true` when `plugin` is permitted to load/spawn a WebView host.
pub(super) fn plugin_can_load(plugin: &str) -> bool {
    lock_health_guard().can_load(plugin)
}

/// Returns the localized actionable quarantine notice for `plugin`, if quarantined.
pub(super) fn plugin_quarantine_notice(plugin: &str) -> Option<&'static str> {
    let key = lock_health_guard().quarantine_notice(plugin)?;
    Some(i18n::tr(key))
}

/// Clear quarantine and fault history for `plugin` after an explicit manual
/// user retry (`Retry (un-quarantine)`).
pub(super) fn clear_plugin_quarantine(plugin: &str) -> bool {
    if is_npu_protected(plugin) { return false; }
    clear_quarantine_if(plugin, None)
}

fn clear_quarantine_if(plugin: &str, expected: Option<&Arc<()>>) -> bool {
    if is_npu_protected(plugin) { return false; }
    let mut guard = lock_health_guard();
    if !guard.is_quarantined(plugin) { return false; }
    let mut tokens = quarantine_tokens();
    if expected.is_some_and(|want| tokens.get(plugin).is_none_or(|live| !Arc::ptr_eq(want, live))) {
        return false;
    }
    if !guard.on_user_retry(plugin) { return false; }
    tokens.remove(plugin);
    drop(tokens);
    drop(guard);
    super::host::reset_verified_plugin_backoff(plugin);
    true
}

#[cfg(test)]
static TEST_BACKOFF_RESETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn clear_verified_plugin_isolation(plugin_name: &str) {
    lock_health_guard().on_plugin_reload(plugin_name);
    super::host::reset_verified_plugin_backoff(plugin_name);
    #[cfg(test)]
    TEST_BACKOFF_RESETS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(plugin_name.to_owned());
}

fn handle_verified_enable_outcome(
    choice: Choice,
    lifecycle_name: Option<&str>,
    outcome: &Outcome,
) -> bool {
    if !matches!(choice, Choice::Plugin(manage::Action::Enable)) {
        return false;
    }
    let (Some(name), Outcome::Verified(state)) = (lifecycle_name, outcome) else {
        return false;
    };
    if !state
        .plugins()
        .iter()
        .any(|entry| entry.name == name && !entry.disabled)
    {
        return false;
    }
    if plugin_is_quarantined(name) {
        return false;
    }
    super::host::reset_verified_plugin_backoff(name);
    true
}

fn quarantine_unreleasable_note(catalog: Option<&Catalog>, plugin_name: &str) -> &'static str {
    if catalog.is_some_and(|c| c.local.plugins.iter().any(|p| p.name == plugin_name && p.root)) {
        t!("This plugin requests root access.")
    } else {
        t!("Isolation was not cleared. Refresh the plugin list and review the current package before retrying.")
    }
}

/// Read-only scan of verified staged rollback backup versions keyed by plugin
/// name (strictly excluding `Odin3 NPU Power`). Called only on a blocking
/// worker thread, never on the UI thread.
pub(super) fn scan_rollback_versions() -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let Some(state) = staging::PluginLifecycle::default_local().and_then(|l| l.load_state().ok()) else {
        return out;
    };
    for (name, record) in state.plugins {
        if is_npu_protected(&name) {
            continue;
        }
        if let Some(backup) = record.backup
            && !is_npu_protected(&backup.identity.name)
            && !is_npu_protected(&backup.dir_name)
        {
            out.insert(name, backup.identity.version);
        }
    }
    out
}

fn record_isolation_episode(
    guard: &mut HealthGuard, plugin: &str, record: impl FnOnce(&mut HealthGuard) -> PluginHealth,
    on_start: impl FnOnce(),
) -> PluginHealth {
    let was = guard.is_quarantined(plugin);
    let health = record(guard);
    if !was && health.quarantined { on_start(); }
    health
}

fn record_runtime_fault(plugin: &str, record: impl FnOnce(&mut HealthGuard) -> PluginHealth) -> PluginHealth {
    if is_npu_protected(plugin) {
        return PluginHealth {
            crashes_in_window: 0,
            rpc_timeouts_in_window: 0,
            quarantined: false,
            notice: None,
        };
    }
    // A verified reload may have ended a crash quarantine. A later timeout
    // starts a distinct episode, even for the same plugin version and bytes.
    record_isolation_episode(&mut lock_health_guard(), plugin, record, || {
        quarantine_tokens().insert(plugin.to_owned(), Arc::new(()));
    })
}

pub(super) fn record_runtime_crash(plugin: &str) -> PluginHealth {
    record_runtime_fault(plugin, |guard| guard.record_crash(plugin))
}

pub(super) fn record_runtime_rpc_timeout(plugin: &str) -> PluginHealth {
    record_runtime_fault(plugin, |guard| guard.record_rpc_timeout(plugin))
}

fn selected_plugin_name(catalog: &Catalog, selected: Selection) -> Option<String> {
    match selected {
        Selection::Loader(i) => catalog.entries().get(i).map(|e| e.name.clone()),
        Selection::Local(i) => catalog.local.plugins.get(i).map(|p| p.name.clone()),
    }
}

pub(in crate::bigpicture) const QA_DECKY_MANAGEMENT_TELEMETRY_CTX_KEY: &str =
    "aurora_qa_decky_management_telemetry";

/// Bounded, zero-PII route stage for read-only QA state inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::bigpicture) enum ManagementRouteStage {
    Closed,
    CatalogList,
    PluginDetail,
    ZipPicker,
    StageVerifying,
    StageReview,
    StageApplying,
    ActionReview,
    ActionApplying,
    GrantsList,
    GrantsReview,
    StoreBrowser,
}

/// Read-only Loader catalog health summary for QA telemetry.
/// `backend_health_verified` is always `false` from Loader metadata alone.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(in crate::bigpicture) struct LoaderHealthSummary {
    pub connected: bool,
    pub loader_version: Option<String>,
    pub version_supported: bool,
    pub total_plugins: usize,
    pub enabled_plugins: usize,
    pub disabled_plugins: usize,
    pub hidden_plugins: usize,
    pub inconsistent_count: usize,
    pub quarantined_count: usize,
    pub backend_health_verified: bool,
}

/// Strictly read-only, zero-PII management page route and Loader health
/// telemetry snapshot owned by `Management`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(in crate::bigpicture) struct ManagementTelemetry {
    pub open: bool,
    pub route: ManagementRouteStage,
    pub notice: &'static str,
    pub stage_operation: Option<&'static str>,
    pub stage_synced: bool,
    pub pending_upgrade_reconcile: bool,
    pub refresh_error: Option<&'static str>,
    pub loader_health: LoaderHealthSummary,
}

fn notice_slug(notice: Notice) -> &'static str {
    match notice {
        Notice::Start => "start",
        Notice::Ready => "ready",
        Notice::Expired => "expired",
        Notice::Verified => "verified",
        Notice::OrderChanged => "order_changed",
        Notice::ReadbackMismatch => "readback_mismatch",
        Notice::Queued => "queued",
        Notice::Unknown => "unknown",
        Notice::Failed(_) => "failed",
        Notice::ReadOnlyLocked => "read_only_locked",
        Notice::StageApplied { .. } => "stage_applied",
        Notice::StageFailed(StageFailure::PreconditionChanged) => "precondition_changed",
        Notice::StageFailed(_) => "stage_failed",
        Notice::ReloadWrittenHealthUnknown => "backend_unknown",
        Notice::RollbackDiskOnly { .. } => "rollback_disk_only",
        Notice::UpgradeRecovery {
            disk: staging::DiskRecovery::Restored,
        } => "disk_restored",
        Notice::UpgradeRecovery {
            disk: staging::DiskRecovery::RestoredGrantsPending,
        } => "restored_grants_pending",
        Notice::UpgradeRecovery {
            disk: staging::DiskRecovery::Unconfirmed,
        } => "recovery_unconfirmed",
        Notice::QuarantineCleared => "quarantine_cleared",
        Notice::QuarantineReviewChanged => "quarantine_review_changed",
    }
}

fn failure_slug(failure: Failure) -> &'static str {
    match failure {
        Failure::Session => "session",
        Failure::Steam => "steam",
        Failure::NoLoader => "no_loader",
        Failure::Busy => "busy",
        Failure::Unreachable => "unreachable",
        Failure::Auth => "auth",
        Failure::NotDeckyService => "not_decky_service",
        Failure::Timeout => "timeout",
        Failure::Invalid => "invalid",
        Failure::Rejected => "rejected",
        Failure::Interrupted => "interrupted",
        Failure::Version => "version",
        Failure::Unavailable => "unavailable",
    }
}

fn stage_op_slug(op: staging::Operation) -> &'static str {
    match op {
        staging::Operation::Install => "install",
        staging::Operation::Upgrade => "upgrade",
        staging::Operation::Rollback => "rollback",
        staging::Operation::Uninstall => "uninstall",
    }
}

fn safe_loader_version(raw: &str) -> Option<String> {
    if super::inventory::displayable(raw)
        && raw.len() <= 64
        && !raw.contains(['/', '\\'])
        && !raw.contains("..")
    {
        Some(raw.to_owned())
    } else {
        None
    }
}

static STAGE_OP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

enum StageReply {
    Prepared(Result<staging::StagedPlan, staging::StageError>),
    /// Rejected before any disk write, grant revocation, or Loader call occurred.
    PreconditionRejected,
    /// Official `PluginLoader v3.3.1` lifecycle RPC failed before dispatch
    /// (zero live mutation occurred on Loader or disk).
    LoaderPreDispatchFailed(Failure),
    /// Official `PluginLoader v3.3.1` lifecycle RPC completed AND was
    /// corroborated by independent Loader snapshot + on-disk tree readback.
    LoaderLifecycleApplied {
        operation: staging::Operation,
        plugin_name: String,
        grants: staging::GrantInvalidation,
        catalog: Option<Catalog>,
        armada_tweaks_active: bool,
    },
    #[cfg(test)]
    ReloadWritten {
        receipt: manage::ReloadWriteReceipt,
        catalog: Option<Catalog>,
        armada_tweaks_active: bool,
    },
    #[cfg(test)]
    UpgradeRecovery {
        disk: staging::DiskRecovery,
        failure: Failure,
    },
    Committed {
        operation: staging::Operation,
        result: Result<staging::CommitOutcome, staging::StageError>,
        sync_error: Option<Failure>,
        catalog: Option<Catalog>,
        armada_tweaks_active: bool,
    },
    Unknown,
}

struct StagePending {
    task: JoinHandle<()>,
    rx: Receiver<StageReply>,
    writing: bool,
    downloading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ZipPickerMode {
    Install,
    Upgrade { plugin_name: String, expected_version: String },
}

struct ZipPicker {
    mode: ZipPickerMode,
    home_root: PathBuf,
    qa_root: Option<PathBuf>,
    current_dir: PathBuf,
    entries: Vec<PickerEntry>,
}

fn zip_picker_request() -> FilePickerRequest {
    FilePickerRequest {
        selection_type: 0,
        start_path: String::new(),
        include_files: true,
        include_folders: false,
        valid_file_extensions: vec!["zip".to_owned()],
        file_regex: Some(r"\.zip$".to_owned()),
        default_hidden: false,
        allow_all_files: false,
        max_depth: None,
    }
}

impl ZipPicker {
    fn open(mode: ZipPickerMode) -> Option<Self> {
        Some(Self::open_at_with_qa_root(mode, resolve_home_root()?, qa_p09b_zip_root()))
    }

    #[cfg(test)]
    fn open_at(mode: ZipPickerMode, home_root: PathBuf) -> Self {
        Self::open_at_with_qa_root(mode, home_root, None)
    }

    fn open_at_with_qa_root(mode: ZipPickerMode, home_root: PathBuf, qa_root: Option<PathBuf>) -> Self {
        let qa_root = qa_root.and_then(|root| validate_qa_p09b_zip_root(&root));
        let req = zip_picker_request();
        let entries = list_scoped_entries_with_extra_root(&home_root, &home_root, &req, qa_root.as_deref());
        Self {
            mode,
            current_dir: home_root.clone(),
            home_root,
            qa_root,
            entries,
        }
    }

    fn verified_qa_root(&self) -> Option<PathBuf> {
        self.qa_root.as_deref().and_then(validate_qa_p09b_zip_root)
    }

    fn active_root(&self) -> &Path {
        if let Some(qa_root) = self.qa_root.as_deref()
            && self.current_dir.starts_with(qa_root)
        {
            return qa_root;
        }
        self.home_root.as_path()
    }

    fn select_file(&self, entry: &PickerEntry) -> Option<(PathBuf, ZipPickerMode)> {
        if entry.is_dir {
            return None;
        }
        let qa_root = self.verified_qa_root();
        validate_scoped_path_with_extra_root(&self.home_root, &entry.path, qa_root.as_deref())
            .map(|path| (path, self.mode.clone()))
    }

    fn navigate_to(&mut self, dir: PathBuf) {
        let qa_root = self.verified_qa_root();
        if let Some(valid) = validate_scoped_dir_with_extra_root(&self.home_root, &dir, qa_root.as_deref()) {
            let req = zip_picker_request();
            self.entries = list_scoped_entries_with_extra_root(&self.home_root, &valid, &req, qa_root.as_deref());
            self.current_dir = valid;
        }
    }
}

// The orange dot is a bounded, read-only receipt, not a permission to
// install/update or to launch a catalogue request.
const UPDATE_DOT_FRESHNESS: Duration = Duration::from_secs(60);

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct UpdateDotScope { owner:u64, login:u64, actor:u64 }

impl UpdateDotScope {
    fn current(f:&Frame<'_>)->Option<Self>{
        let owner=owner_for(f)?;
        let login=f.app.state.launch_epoch;
        let actor=f.app.qam_identity_epochs().0;
        (!f.app.exiting&&login!=0).then_some(Self{owner,login,actor})
    }
}

#[derive(Clone,Copy)]
struct UpdateDotReceipt { scope:UpdateDotScope, expires:Instant }

impl UpdateDotReceipt {
    fn remaining(self,scope:UpdateDotScope,now:Instant)->Option<Duration>{
        (self.scope==scope&&now<self.expires).then(||self.expires.saturating_duration_since(now))
    }
}

struct StorePending {
    task: JoinHandle<()>,
    rx: Receiver<Result<Vec<staging::StorePluginEntry>, staging::StageError>>,
}

// The selected artifact is defined by the exact fresh entry, not by its
// ordinal in the fetched or locally filtered catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
struct StoreIdentity {
    name: String,
    version: String,
    download_url: String,
}

impl StoreIdentity {
    fn from_entry(entry: &staging::StorePluginEntry) -> Self {
        Self { name: entry.name.clone(), version: entry.version.clone(), download_url: entry.download_url.clone() }
    }

    fn matches(&self, entry: &staging::StorePluginEntry) -> bool {
        self.name == entry.name && self.version == entry.version && self.download_url == entry.download_url
    }

    fn row_id(entry: &staging::StorePluginEntry) -> Id {
        qa_id("decky-store-entry").with((&entry.name, &entry.version, &entry.download_url))
    }
}

fn store_update<'a>(
    updates: &'a [staging::StoreUpdateCandidate],
    entry: &staging::StorePluginEntry,
) -> Option<&'a staging::StoreUpdateCandidate> {
    updates.iter().find(|update| {
        let available = &update.available;
        available.name == entry.name && available.version == entry.version && available.download_url == entry.download_url
    })
}

fn store_row_detail(
    entry: &staging::StorePluginEntry,
    update: Option<&staging::StoreUpdateCandidate>,
    installed_versions: &[(String, String)],
    unique_name: bool,
) -> String {
    if let Some(update) = update {
        format!("{} -> {}", update.installed_version, entry.version)
    } else if unique_name
        && let Some((_, installed_version)) = installed_versions.iter().find(|(name, _)| name == &entry.name)
    {
        format!("{} · {}", installed_version, t!("Installed"))
    } else {
        format!("{} · {}", entry.version, entry.author)
    }
}

fn store_row_visible(
    entry: &staging::StorePluginEntry,
    filter: &controls::SearchTerms,
    updates_only: bool,
    is_update: bool,
) -> bool {
    (!updates_only || is_update)
        && filter.matches(
            [entry.name.as_str(), entry.author.as_str(), entry.version.as_str(), entry.description.as_str()]
                .into_iter()
                .chain(entry.tags.iter().map(String::as_str)),
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StoreWindowRow {
    index: usize,
    unique: bool,
    unique_name: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StoreWindow {
    page: usize,
    matched: usize,
    rows: Vec<StoreWindowRow>,
}

impl StoreWindow {
    fn pages(&self) -> usize {
        self.matched.div_ceil(staging::MAX_STORE_ENTRIES).max(1)
    }

    fn project(entries: &[staging::StorePluginEntry], filter: &controls::SearchTerms,
        updates_only: bool, updates: &[staging::StoreUpdateCandidate], requested_page: usize) -> Self
    {
        // Only the fetched finite source is searched. Keep at most one window
        // of actual row indices, never a second full list of display strings.
        let update_keys: std::collections::HashSet<_> = updates.iter().map(|update| {
            let entry = &update.available;
            (entry.name.as_str(), entry.version.as_str(), entry.download_url.as_str())
        }).collect();
        let visible = |entry: &&staging::StorePluginEntry| {
            store_row_visible(entry, filter, updates_only,
                updates_only && update_keys.contains(&(entry.name.as_str(), entry.version.as_str(), entry.download_url.as_str())))
        };
        let matched = entries.iter().filter(|entry| visible(entry)).count();
        let pages = matched.div_ceil(staging::MAX_STORE_ENTRIES).max(1);
        let page = requested_page.min(pages - 1);
        let indices: Vec<_> = entries.iter().enumerate().filter(|(_, entry)| visible(entry))
            .skip(page * staging::MAX_STORE_ENTRIES).take(staging::MAX_STORE_ENTRIES)
            .map(|(index, _)| index).collect();
        // Count the actual UI action identities against the *entire* source,
        // not only the page or current query. A hidden exact duplicate can
        // never acquire a second action from another page.
        let mut counts: std::collections::HashMap<_, usize> = indices.iter()
            .map(|&i| (StoreIdentity::row_id(&entries[i]), 0)).collect();
        let mut name_counts: std::collections::HashMap<_, usize> = indices.iter()
            .map(|&i| (entries[i].name.to_ascii_lowercase(), 0)).collect();
        for entry in entries {
            if let Some(count) = counts.get_mut(&StoreIdentity::row_id(entry)) {
                *count += 1;
            }
            if let Some(count) = name_counts.get_mut(&entry.name.to_ascii_lowercase()) {
                *count += 1;
            }
        }
        let rows = indices.into_iter().map(|index| StoreWindowRow {
            index,
            unique: counts.get(&StoreIdentity::row_id(&entries[index])) == Some(&1),
            unique_name: name_counts.get(&entries[index].name.to_ascii_lowercase()) == Some(&1),
        }).collect();
        Self { page, matched, rows }
    }
}

struct StoreWindowCache {
    filter: controls::SearchTerms,
    updates_only: bool,
    updates: Vec<staging::StoreUpdateCandidate>,
    window: StoreWindow,
}

struct StoreUpdatesCache {
    installed: Vec<(String, String)>,
    updates: Vec<staging::StoreUpdateCandidate>,
}

fn store_page_id(page: usize, forward: bool) -> Id {
    qa_id(if forward { "decky-store-next-page" } else { "decky-store-prev-page" }).with(page)
}

// Navigation-only receipt. No fetched package, permission, plan, or write
// confirmation survives leaving the Store. Back requires a fresh catalog.
struct StoreReturn {
    direct_entry: bool,
    updates_only_filter: bool,
    search: controls::PluginSearch,
    identity: StoreIdentity,
    checked_installed_version: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct CheckedUpdateReturn {
    identity: StoreIdentity,
    installed_version: String,
    owns_focus: bool,
}

fn checked_updates_id() -> Id {
    qa_id("decky-manage-check-updates")
}

#[derive(Default)]
struct StoreBrowser {
    open: bool,
    updates_checked: bool,
    // Only the actual explicit checked-update fetch may mint this receipt.
    dot_in_flight: Option<UpdateDotScope>,
    dot_checked: Option<(UpdateDotScope,Instant)>,
    updates_only_filter: bool,
    search: controls::PluginSearch,
    last_row: Option<StoreIdentity>,
    last_checked_update: Option<CheckedUpdateReturn>,
    entries: Option<Vec<staging::StorePluginEntry>>,
    window_page: usize,
    page_focus: Option<(usize, bool)>,
    window_cache: Option<StoreWindowCache>,
    updates_cache: Option<StoreUpdatesCache>,
    result_fence_pending: bool,
    result_fenced_frame: Option<u64>,
    failed: bool,
    pending: Option<StorePending>,
}

impl StoreBrowser {
    fn observe_checked_update_focus(&mut self, current: Option<Id>) {
        if let Some(origin) = &mut self.last_checked_update {
            // Navigation need not activate a row. Once the user leaves the
            // temporary landing, moving back cannot revive its ownership.
            origin.owns_focus &= current == Some(checked_updates_id());
        }
    }

    fn checked_update_focus_after_progress(&mut self, catalog: Option<&Catalog>) -> Option<Id> {
        let owns_focus = self.last_checked_update.as_ref()?.owns_focus;
        let mut focus = checked_updates_id();
        if let Some(entries) = self.entries.as_deref()
            && catalog.is_some_and(|catalog| catalog.complete())
            && let Some(origin) = self.last_checked_update.take()
        {
            let installed = installed_plugin_versions(catalog);
            let updates = store_update_candidates(&installed, entries);
            if let Some(candidate) = updates.iter().find(|candidate| {
                origin.identity.matches(&candidate.available)
                    && candidate.installed_version == origin.installed_version
            }) {
                focus = StoreIdentity::row_id(&candidate.available).with(&candidate.installed_version);
            }
        }
        owns_focus.then_some(focus)
    }

    fn invalidate_projection(&mut self) {
        self.page_focus = None;
        self.window_cache = None;
        self.updates_cache = None;
    }

    fn reset_window(&mut self) {
        self.window_page = 0;
        self.page_focus = None;
        self.window_cache = None;
        self.last_row = None;
    }

    fn take_page_focus(&mut self, window: &StoreWindow) -> Option<Id> {
        let (page, forward) = self.page_focus.take()?;
        let button_present = if forward { page + 1 < window.pages() } else { page > 0 };
        (window.page == page && button_present).then(|| store_page_id(page, forward))
    }

    // A search edit retires the old result input, not the text editor. Spend
    // this one real settled-paint fence only when the results can accept input,
    // so a covered/discarded pass or the next IME edit cannot consume it.
    fn result_input_blocked(&mut self, frame: u64, first_pass: bool, active: bool) -> bool {
        if active && first_pass && std::mem::take(&mut self.result_fence_pending) {
            self.result_fenced_frame = Some(frame);
        }
        !active || !first_pass || self.result_fenced_frame == Some(frame)
    }

    fn current_updates(&mut self, installed: &[(String, String)]) -> Option<Vec<staging::StoreUpdateCandidate>> {
        let entries = self.entries.as_deref()?;
        if self.updates_cache.as_ref().is_none_or(|cache| cache.installed.as_slice() != installed) {
            self.updates_cache = Some(StoreUpdatesCache {
                installed: installed.to_vec(), updates: store_update_candidates(installed, entries),
            });
        }
        self.updates_cache.as_ref().map(|cache| cache.updates.clone())
    }

    fn window_for(&mut self, filter: &controls::SearchTerms, updates_only: bool,
        updates: &[staging::StoreUpdateCandidate]) -> Option<StoreWindow>
    {
        let entries = self.entries.as_deref()?;
        if let Some(cache) = &self.window_cache
            && cache.filter == *filter && cache.updates_only == updates_only
            && (!updates_only || cache.updates.as_slice() == updates)
            && cache.window.page == self.window_page
        {
            return Some(cache.window.clone());
        }
        let window = StoreWindow::project(entries, filter, updates_only, updates, self.window_page);
        self.window_page = window.page;
        self.window_cache = Some(StoreWindowCache {
            filter: filter.clone(), updates_only, updates: if updates_only { updates.to_vec() } else { Vec::new() },
            window: window.clone(),
        });
        Some(window)
    }

    fn open_fresh(&mut self) {
        self.abort();
        self.open = true;
        self.updates_checked = false;
        self.entries = None;
        self.invalidate_projection();
        self.reset_window();
        self.result_fence_pending = false;
        self.result_fenced_frame = None;
        self.updates_only_filter = false;
        self.search.clear();
        self.last_row = None;
        self.last_checked_update = None;
        self.failed = false;
    }

    fn close(&mut self) {
        self.open = false;
        self.updates_checked = false;
        self.updates_only_filter = false;
        self.search.clear();
        self.last_row = None;
        self.last_checked_update = None;
        self.entries = None;
        self.invalidate_projection();
        self.reset_window();
        self.result_fence_pending = false;
        self.result_fenced_frame = None;
        self.failed = false;
        self.abort();
    }

    fn abort(&mut self) {
        self.dot_in_flight=None;
        self.dot_checked=None;
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
        }
    }

    fn launch_fetch(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        if self.pending.is_some() || (!self.open && !self.updates_checked) || !available() {
            return;
        }
        // Keep the previous geometry visible while checking. Its rows are
        // fenced inputs until a fresh result replaces it or fails.
        self.dot_checked=None;
        self.dot_in_flight=if self.updates_checked&&!self.open {UpdateDotScope::current(f)} else {None};
        self.failed = false;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let result = if available() {
                staging::fetch_decky_store_catalog().await
            } else {
                Err(staging::StageError::PreconditionChanged)
            };
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(StorePending { task, rx });
    }

    fn launch_update_check(&mut self, f: &Frame<'_>, ctx: egui::Context) {
        self.updates_checked = true;
        self.dot_checked=None;
        if self.pending.is_some() || !available() {
            return;
        }
        self.launch_fetch(f, ctx);
    }

    fn collect(&mut self) -> bool {
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(staging::StageError::PreconditionChanged),
            Ok(result) => result,
        };
        self.pending = None;
        let dot_scope=self.dot_in_flight.take();
        self.dot_checked=None;
        self.invalidate_projection();
        match result {
            Ok(entries) => {
                self.dot_checked=dot_scope.filter(|_|self.updates_checked&&!self.open)
                    .map(|scope|(scope,Instant::now()));
                self.entries = Some(entries);
                self.failed = false;
            }
            Err(_) => {
                self.entries = None;
                self.failed = true;
            }
        }
        true
    }

    fn focus_after_fetch(&mut self, updates: &[staging::StoreUpdateCandidate]) -> Id {
        // A failed read is not authoritative evidence that the selected artifact
        // vanished. Keep only its navigation identity for a later fresh retry.
        if self.entries.is_none() {
            return store_refresh_id();
        }
        self.window_cache = None;
        let target = (|| {
            let identity = self.last_row.as_ref()?;
            let entries = self.entries.as_ref()?;
            let mut matching = entries.iter().filter(|entry| identity.matches(entry));
            let entry = matching.next()?;
            let id = StoreIdentity::row_id(entry);
            if matching.next().is_some()
                || entries.iter().filter(|e| StoreIdentity::row_id(e) == id).count() != 1
            {
                return None;
            }
            let filter = self.search.filter();
            // Resolve the exact artifact against all matching rows. A former
            // page/ordinal is only navigation geometry, never identity.
            let rank = entries.iter().filter(|entry| store_row_visible(
                entry, &filter, self.updates_only_filter, store_update(updates, entry).is_some(),
            )).position(|entry| identity.matches(entry))?;
            Some((id, rank / staging::MAX_STORE_ENTRIES))
        })();
        if let Some((id, page)) = target {
            self.window_page = page;
            id
        } else {
            if self.last_row.is_some() { self.reset_window(); }
            store_refresh_id()
        }
    }
}

// The staging helper selects the first name match. For a UI suggestion, an
// ambiguous name is not enough evidence to select any one artifact.
fn store_update_candidates(
    installed: &[(String, String)],
    entries: &[staging::StorePluginEntry],
) -> Vec<staging::StoreUpdateCandidate> {
    let mut installed_counts = std::collections::HashMap::new();
    for (name, _) in installed {
        *installed_counts.entry(name.to_ascii_lowercase()).or_insert(0usize) += 1;
    }
    let mut store_counts = std::collections::HashMap::new();
    for entry in entries {
        let name = entry.name.to_ascii_lowercase();
        // Only installed-name counts are needed for update admission, but
        // they must include matching names anywhere in the complete source.
        if installed_counts.contains_key(&name) {
            *store_counts.entry(name).or_insert(0usize) += 1;
        }
    }
    staging::compute_available_updates(installed, entries)
        .into_iter()
        .filter(|candidate| {
            let name = candidate.plugin_name.to_ascii_lowercase();
            // The staging lookup uses the exact manifest name. A case-only
            // match must not route an update into the install fallback.
            candidate.plugin_name == candidate.available.name
                && installed_counts.get(&name) == Some(&1)
                && store_counts.get(&name) == Some(&1)
        })
        .collect()
}

// Keep the rail marker's narrower policy: only unambiguous numeric versions
// qualify, even when the Store comparison can order pre-release versions.
fn comparable_dot_version(raw:&str)->bool{
    let clean=raw.trim().strip_prefix(['v','V']).unwrap_or(raw.trim());
    let mut count=0;
    for part in clean.split('.') {
        count+=1;
        if count>3||part.is_empty()||!part.bytes().all(|c|c.is_ascii_digit())
            ||part.parse::<u64>().is_err(){return false;}
    }
    count>0
}

fn trusted_update_version(catalog:&Catalog,candidate:&staging::StoreUpdateCandidate)->bool{
    let name=&candidate.plugin_name;
    let version=&candidate.installed_version;
    let mut local=catalog.local.plugins.iter().filter(|p|p.name.eq_ignore_ascii_case(name));
    let mut reported=catalog.entries().iter().filter(|p|p.name.eq_ignore_ascii_case(name));
    let (Some(local_row),Some(loader_row))=(local.next(),reported.next()) else{return false;};
    local.next().is_none()&&reported.next().is_none()
        &&local_row.name==*name&&loader_row.name==*name
        &&comparable_dot_version(version)&&comparable_dot_version(&candidate.available.version)
        &&local_row.version.as_ref()==Some(version)
        &&loader_row.version.as_ref()==Some(version)
        &&catalog.state.lists_consistent_version(name,version)
}

fn installed_plugin_versions(catalog: Option<&Catalog>) -> Vec<(String, String)> {
    let Some(catalog) = catalog.filter(|catalog| catalog.complete()) else {
        return Vec::new();
    };
    // The package on disk establishes installation. A Loader row alone is
    // not positive disk evidence, and must never override the local version.
    let verified_local = |name: &str| {
        let mut local = catalog.local.plugins.iter().filter(|p| p.name.eq_ignore_ascii_case(name));
        let plugin = local.next()?;
        if plugin.name != name || local.next().is_some()
            || catalog.local.ambiguous_names.iter().any(|n| n.eq_ignore_ascii_case(name))
        {
            return None;
        }
        plugin.version.as_deref().filter(|v| super::inventory::displayable(v))
    };
    let mut out = Vec::new();
    for entry in catalog.entries() {
        // Check uniqueness even for records with no usable version. Keep the
        // Loader order for matched rows, followed by genuinely local-only rows.
        if catalog.entries().iter().filter(|e| e.name.eq_ignore_ascii_case(&entry.name)).count() == 1
            && let Some(version) = verified_local(&entry.name)
            && entry.version.as_deref() == Some(version)
        {
            out.push((entry.name.clone(), version.to_owned()));
        }
    }
    for plugin in &catalog.local.plugins {
        if !catalog.entries().iter().any(|entry| entry.name.eq_ignore_ascii_case(&plugin.name))
            && let Some(version) = verified_local(&plugin.name)
        {
            out.push((plugin.name.clone(), version.to_owned()));
        }
    }
    out
}

fn store_has_unverified_installations(
    catalog: &Catalog,
    entries: &[staging::StorePluginEntry],
    verified: &[(String, String)],
) -> bool {
    let reported: std::collections::HashSet<_> = catalog.local.plugins.iter().map(|p| p.name.as_str())
        .chain(catalog.entries().iter().map(|e| e.name.as_str()))
        .chain(catalog.local.ambiguous_names.iter().map(String::as_str))
        .map(str::to_ascii_lowercase).collect();
    let verified: std::collections::HashSet<_> = verified.iter().map(|(name, _)| name.as_str()).collect();
    let mut seen = std::collections::HashSet::new();
    entries.iter().any(|entry| {
        let name = entry.name.to_ascii_lowercase();
        reported.contains(&name) && (!verified.contains(entry.name.as_str()) || !seen.insert(name))
    })
}

#[cfg(test)]
mod lifecycle_display_receipt_tests {
    use super::*;

    #[tokio::test]
    async fn a_verified_target_replaces_stale_warning_while_mutations_remain_blocked() {
        let mut page = Management::default();
        page.notice = Notice::ReadbackMismatch;
        page.readback_mismatch = Some(manage::LiveMismatch {
            name: "Selected".into(), loader_version: "v3.3.1".into(),
            expected_disabled: true, observed_disabled: Some(false),
        });
        let (tx, rx) = mpsc::channel();
        page.pending = Some(Pending { task: tokio::spawn(async {}), rx, writing: true });
        tx.send(Ok(Reply::VerifiedEntry(manage::Entry {
            name: "Selected".into(), version: Some("1".into()), hidden: false, disabled: true,
        }))).unwrap_or_else(|_| panic!("pending UI disconnected"));
        assert!(!page.collect(), "final metadata has not arrived");
        assert!(page.pending.is_some() && page.catalog.is_none());
        assert!(page.verified_entry.as_ref().is_some_and(|p| p.name == "Selected" && p.disabled));
        assert!(page.readback_mismatch.is_none());
        assert_eq!(page.notice, Notice::Verified);
    }
}

enum Reply {
    // Display-only lifecycle receipt; fresh local metadata follows on the same job.
    VerifiedEntry(manage::Entry),
    ReadbackMismatch(manage::LiveMismatch),
    Read(Catalog, bool),
    Queued,
    Unknown,
}

struct Pending {
    task: JoinHandle<()>,
    rx: Receiver<Result<Reply, Failure>>,
    writing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GrantItem {
    name: String,
    version: String,
    method: String,
    root: bool,
    id: String,
}

impl From<grants::Entry> for GrantItem {
    fn from(entry: grants::Entry) -> Self {
        Self {
            name: entry.name,
            version: entry.version,
            method: entry.method,
            root: entry.root,
            id: entry.id,
        }
    }
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
enum GrantNotice {
    #[default]
    Start,
    Ready,
    Expired,
    Revoked,
    RevokedUnverified,
    RevokeFailed,
    ReadFailed,
    Unknown,
}

struct GrantReview {
    entry: GrantItem,
    confirm_id: Id,
    until: Instant,
    shown_at: Option<u64>,
}

enum GrantReply {
    Listed(Option<Vec<GrantItem>>),
    Revoked {
        outcome: grants::RevokeOutcome,
        entries: Option<Vec<GrantItem>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameAction {
    Proceed,
    Protected,
    Blur,
    Unavailable,
    FocusBack,
}

struct GrantPending {
    owner: u64,
    task: JoinHandle<()>,
    rx: Receiver<GrantReply>,
    writing: bool,
}

#[derive(Default)]
struct Grants {
    open: bool,
    owner: Option<u64>,
    entries: Option<Vec<GrantItem>>,
    saved_list: Option<SectionState>,
    review: Option<GrantReview>,
    pending: Option<GrantPending>,
    notice: GrantNotice,
    refresh_error: bool,
    revoking_id: Option<String>,
    post_revoke_focus: Option<Id>,
}

struct DetailRefresh {
    plugin: Option<controls::RefreshPlugin>,
    stay_in_detail: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum DetailRefreshLanding {
    Detail(Selection),
    Catalog(Id),
}

impl DetailRefresh {
    fn landing(self, catalog: Option<(&[manage::Entry], &Inventory)>) -> DetailRefreshLanding {
        let matched = catalog.and_then(|(entries, local)| {
            let selected = self.plugin.as_ref()?.resolve(entries, local)?;
            Some((selected, selected.row_id(entries, local)?))
        });
        match matched {
            Some((selected, _)) if self.stay_in_detail => DetailRefreshLanding::Detail(selected),
            Some((_, row)) => DetailRefreshLanding::Catalog(row),
            None => DetailRefreshLanding::Catalog(controls::list_refresh_id()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DetailStageScope {
    owner: u64,
    login: u64,
}

struct DetailStageOrigin {
    scope: DetailStageScope,
    visit: u64,
    plugin: controls::RefreshPlugin,
}

struct DetailStageError {
    origin: DetailStageOrigin,
    notice: Notice,
}

struct ReviewParent {
    section: SectionState,
    identity: Option<controls::RefreshPlugin>,
    had_plugin: bool,
}

const WINE_DEFAULT_TIMEOUT: Duration = Duration::from_secs(6);
const WINE_DEFAULT_FRESHNESS: Duration = Duration::from_secs(15);
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const WINE_DEFAULT_MAX_LIBRARIES: usize = 64;
static WINE_DEFAULT_WORKER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
struct WineCellarDefaultScope {
    owner: u64,
    login: u64,
    language: i18n::Lang,
    library_rev: u64,
    preferences_rev: u64,
}

impl WineCellarDefaultScope {
    fn current(f: &Frame<'_>) -> Option<Self> {
        Some(Self {
            owner: owner_for(f)?,
            login: f.app.state.launch_epoch,
            language: i18n::language(),
            library_rev: f.app.local_rev,
            preferences_rev: client::preferences_revision(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WineCellarDefaultView<'a> {
    Reading,
    Unavailable,
    Ready(&'a str),
}

enum WineCellarDefaultReply {
    Reading {
        until: Instant,
        rx: Receiver<Option<String>>,
        // Dropping the view retires even an already handed-off request.
        _lease: Arc<()>,
    },
    Ready { until: Instant, label: String },
    Unavailable,
}

impl WineCellarDefaultReply {
    fn accepts_refresh(&self) -> bool {
        !matches!(self, Self::Reading { .. })
    }

    fn view(&self) -> WineCellarDefaultView<'_> {
        match self {
            Self::Reading { .. } => WineCellarDefaultView::Reading,
            Self::Ready { label, .. } => WineCellarDefaultView::Ready(label),
            Self::Unavailable => WineCellarDefaultView::Unavailable,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Reading { until, .. } | Self::Ready { until, .. } => Some(*until),
            Self::Unavailable => None,
        }
    }

    fn poll(&mut self, now: Instant) {
        let next = match self {
            Self::Reading { until, .. } | Self::Ready { until, .. } if now >= *until =>
                Self::Unavailable,
            Self::Reading { rx, .. } => match rx.try_recv() {
                Ok(Some(label)) => Self::Ready { until: now + WINE_DEFAULT_FRESHNESS, label },
                Ok(None) | Err(TryRecvError::Disconnected) => Self::Unavailable,
                Err(TryRecvError::Empty) => return,
            },
            _ => return,
        };
        *self = next;
    }
}

struct WineCellarDefaultRead {
    scope: WineCellarDefaultScope,
    plugin: controls::RefreshPlugin,
    root: PathBuf,
    libraries: Vec<PathBuf>,
    reply: WineCellarDefaultReply,
}

struct CatalogOpener {
    plugin: Option<controls::RefreshPlugin>,
    neighbors: Vec<controls::RefreshPlugin>,
    previous_names: Vec<String>,
    position: usize,
}

fn catalog_navigation_rows<'a>(
    catalog: &'a Catalog,
    filter: &'a controls::SearchTerms,
) -> impl Iterator<Item = (Selection, Id)> + 'a {
    // Follow the renderer: Loader rows, then local-only rows. The shared
    // visibility check excludes ambiguous, duplicate-name, and filtered rows.
    (0..catalog.entries().len()).map(Selection::Loader)
        .chain((0..catalog.local.plugins.len()).map(Selection::Local))
        .filter_map(move |selection| catalog.visible_plugin_row(selection, filter).map(|id| (selection, id)))
}

impl CatalogOpener {
    fn capture(catalog: &Catalog, selected: Selection, filter: &controls::SearchTerms) -> Option<Self> {
        let mut rows: Vec<_> = catalog_navigation_rows(catalog, filter).enumerate().collect();
        let position = rows.iter().position(|(_, (selection, _))| *selection == selected)?;
        let previous_names = rows.iter().filter_map(|(_, (selection, _))| selected_plugin_name(catalog, *selection)).collect();
        let (_, (selected, _)) = rows.remove(position);
        let capture = |selection| controls::RefreshPlugin::capture(
            catalog.entries(), &catalog.local, selection,
        );
        // Prefer the next former neighbor in a tie, like closing a list item.
        rows.sort_by_key(|(index, _)| (index.abs_diff(position), *index < position));
        Some(Self {
            plugin: capture(selected),
            neighbors: rows.into_iter().filter_map(|(_, (selection, _))| capture(selection)).collect(),
            previous_names,
            position,
        })
    }

    fn target(&self, catalog: &Catalog, filter: &controls::SearchTerms) -> Option<Id> {
        let existing = self.plugin.iter().chain(&self.neighbors).find_map(|identity| {
            let selected = identity.resolve(catalog.entries(), &catalog.local)?;
            catalog.visible_plugin_row(selected, filter)
        });
        existing.or_else(|| {
            // New rows may be the only visible choices after a category or
            // search change. The old ordinal is a distance hint, not identity.
            catalog_navigation_rows(catalog, filter).enumerate()
                .filter(|(_, (selected, _))| {
                    controls::RefreshPlugin::capture(catalog.entries(), &catalog.local, *selected)
                        .is_some_and(|identity| !self.previous_names.iter().any(|name| name.as_str() == identity.name()))
                })
                .min_by_key(|(index, _)| (index.abs_diff(self.position), *index < self.position))
                .map(|(_, (_, id))| id)
        })
    }
}

#[derive(Default)]
pub(super) struct Management {
    parent: Option<SectionState>,
    catalog: Option<Catalog>,
    armada_tweaks_active: bool,
    selected: Option<Selection>,
    list: Option<SectionState>,
    catalog_search: controls::PluginSearch,
    // Captured on actual entry; no remembered row can authorize an action.
    catalog_opener: Option<CatalogOpener>,
    detail_refresh: Option<DetailRefresh>,
    detail_stage_scope: Option<DetailStageScope>,
    detail_stage_visit: u64,
    detail_stage_origin: Option<DetailStageOrigin>,
    detail_stage_error: Option<DetailStageError>,
    // The uninstall preparation's automatic return is not a user Back.
    detail_stage_restore_on_back: bool,
    wine_cellar_default: Option<WineCellarDefaultRead>,
    refresh_catalog_return: Option<Id>,
    main_blocked_frame: Option<u64>,
    review: Option<Review>,
    review_parent: Option<ReviewParent>,
    stage_review: Option<StageReview>,
    uninstall_return_pending: bool,
    uninstall_origin: Option<ReviewParent>,
    zip_picker: Option<ZipPicker>,
    store: StoreBrowser,
    dot_scope: Option<UpdateDotScope>,
    dot_catalog_pending: Option<UpdateDotScope>,
    dot_catalog_read: Option<(UpdateDotScope,Instant)>,
    update_dot: Option<UpdateDotReceipt>,
    store_direct_entry: bool,
    store_return: Option<StoreReturn>,
    pending: Option<Pending>,
    stage_pending: Option<StagePending>,
    stage_view: Option<Arc<AtomicBool>>,
    retiring_stage: Option<JoinHandle<()>>,
    grants: Grants,
    notice: Notice,
    stage_receipt: StageReceipt,
    // Reconcile a target after a write attempt; keep checking it on every
    // read-only refresh while a disk-only receipt is shown.
    upgrade_refresh_target: Option<String>,
    readback_mismatch: Option<manage::LiveMismatch>,
    verified_entry: Option<manage::Entry>,
    refresh_error: Option<Failure>,
    moved_row: Option<controls::RefreshPlugin>,
    suppress: bool,
    returned: bool,
}

// A timed-out blocking scan can outlive its caller. Keep the permit inside
// the worker so repeated Refresh presses cannot pile up more scans.
async fn scan_local() -> Result<Inventory, Failure> {
    static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = SCAN.try_acquire().map_err(|_| Failure::Busy)?;
    let scan = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Inventory::scan()
    });
    tokio::time::timeout(Duration::from_secs(5), scan)
        .await
        .map_err(|_| Failure::Interrupted)?
        .map_err(|_| Failure::Interrupted)
}

async fn scan_staging() -> Option<staging::StagingState> {
    let task = tokio::task::spawn_blocking(|| {
        staging::PluginLifecycle::default_local().and_then(|lifecycle| lifecycle.load_state().ok())
    });
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
}

async fn scan_armada_tweaks_active(active_app: Option<model::AppId>) -> bool {
    let task = tokio::task::spawn_blocking(move || client::perf_profile::read_armada_tweaks_active(active_app));
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
}

fn active_app_for(f: &mut Frame<'_>, ctx: &egui::Context) -> Option<model::AppId> {
    match super::context::live_playback(f) {
        crate::bigpicture::Playback::Steam(id) if id != 0 => Some(id),
        crate::bigpicture::Playback::Shortcut { profile: Some(id), .. } if id != 0 => Some(id),
        _ => ctx
            .data(|d| {
                d.get_temp::<(Option<model::AppId>, Option<String>)>(Id::unique(
                    super::super::perf_profile::ACTIVE_LAUNCH_OPTIONS_CTX_KEY,
                ))
            })
            .and_then(|(app, _)| app.filter(|&id| id != 0)),
    }
}

// Production callers can only construct Live; the isolated sources cannot
// reach a real Home, owner grant store, or Loader socket (even if misconfigured).
#[derive(Clone)]
enum StageBackend {
    Live,
    #[cfg(test)]
    Isolated(Option<Arc<tests::D0411Fixture>>),
    #[cfg(test)]
    LoaderLoopback(Arc<tests::LiveLoaderFixture>),
    #[cfg(test)]
    PreviewOnly(PathBuf),
}

impl StageBackend {
    fn uses_loader_lifecycle(&self) -> bool {
        match self {
            Self::Live => true,
            #[cfg(test)]
            Self::Isolated(_) | Self::PreviewOnly(_) => false,
            #[cfg(test)]
            Self::LoaderLoopback(_) => true,
        }
    }

    fn available(&self) -> bool {
        match self {
            Self::Live => available(),
            #[cfg(test)]
            Self::Isolated(fixture) => fixture.is_some(),
            #[cfg(test)]
            Self::LoaderLoopback(_) | Self::PreviewOnly(_) => true,
        }
    }

    fn zip_lifecycle(&self, _zip: &std::path::Path) -> Option<staging::PluginLifecycle> {
        match self {
            Self::Live => staging::PluginLifecycle::default_local(),
            #[cfg(test)]
            Self::Isolated(fixture) => {
                let fixture = fixture.as_ref()?;
                fixture.accepts_zip(_zip).then(|| fixture.lifecycle())
            }
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => fixture.accepts_zip(_zip).then(|| fixture.lifecycle()),
            #[cfg(test)]
            Self::PreviewOnly(homebrew) => Some(staging::PluginLifecycle::for_homebrew(homebrew)),
        }
    }

    fn rollback_lifecycle(&self) -> Option<staging::PluginLifecycle> {
        match self {
            Self::Live => staging::PluginLifecycle::default_local(),
            #[cfg(test)]
            Self::Isolated(fixture) => fixture.as_ref().map(|fixture| fixture.lifecycle()),
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => Some(fixture.lifecycle()),
            #[cfg(test)]
            Self::PreviewOnly(homebrew) => Some(staging::PluginLifecycle::for_homebrew(homebrew)),
        }
    }

    fn uninstall_lifecycle(&self) -> Option<staging::PluginLifecycle> {
        self.rollback_lifecycle()
    }

    async fn loader_install(
        &self,
        op_id: u64,
        artifact: &manage::VerifiedStageArtifact,
        view_active: impl Fn() -> bool,
    ) -> Result<manage::LoaderLifecycleReceipt, manage::LoaderDispatchError> {
        match self {
            Self::Live => manage::staged_loader_install(op_id, artifact, view_active).await,
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => fixture.loader_install(artifact, view_active).await,
            #[cfg(test)]
            Self::Isolated(_) | Self::PreviewOnly(_) => Err(manage::LoaderDispatchError {
                failure: Failure::Session,
                dispatched: false,
                loader_error_name: None,
            }),
        }
    }

    async fn loader_uninstall(
        &self,
        op_id: u64,
        plugin_name: &str,
        dir_name: &str,
        view_active: impl Fn() -> bool,
    ) -> Result<manage::LoaderLifecycleReceipt, manage::LoaderDispatchError> {
        match self {
            Self::Live => {
                manage::staged_loader_uninstall(op_id, plugin_name, dir_name, view_active).await
            }
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => {
                fixture
                    .loader_uninstall(plugin_name, dir_name, view_active)
                    .await
            }
            #[cfg(test)]
            Self::Isolated(_) | Self::PreviewOnly(_) => Err(manage::LoaderDispatchError {
                failure: Failure::Session,
                dispatched: false,
                loader_error_name: None,
            }),
        }
    }

    fn finalize_loader_tx(
        &self,
        prepared: staging::PreparedLoaderTx,
        owner: Option<u64>,
    ) -> Result<(staging::CommitOutcome, staging::DiskGeneration), staging::StageError> {
        match self {
            Self::Live => prepared.finalize_after_loader(owner, &staging::LiveGrantStore),
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => fixture.finalize_loader_tx(prepared, owner),
            #[cfg(test)]
            Self::Isolated(_) | Self::PreviewOnly(_) => Err(staging::StageError::PreconditionChanged),
        }
    }

    async fn catalog_from_loader_snapshot(
        &self,
        state: manage::Snapshot,
        active_app: Option<model::AppId>,
        saved_order: &[String],
    ) -> Result<(Catalog, bool), Failure> {
        if !self.available() {
            return Err(Failure::Session);
        }
        match self {
            Self::Live => {
                let local = scan_local().await?;
                let staging = scan_staging().await;
                Ok((
                    Catalog::new(local, state, staging, saved_order),
                    scan_armada_tweaks_active(active_app).await,
                ))
            }
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => Ok((fixture.catalog_with_snapshot(state, saved_order), false)),
            #[cfg(test)]
            Self::Isolated(_) | Self::PreviewOnly(_) => Err(Failure::Session),
        }
    }

    #[cfg(test)]
    fn commit(
        &self, plan: staging::StagedPlan, owner: Option<u64>,
    ) -> Result<(staging::CommitOutcome, staging::DiskGeneration), staging::StageError> {
        match self {
            Self::Isolated(fixture) => fixture.as_ref()
                .ok_or(staging::StageError::PreconditionChanged)?.commit(plan, owner),
            Self::Live | Self::LoaderLoopback(_) | Self::PreviewOnly(_) => {
                Err(staging::StageError::PreconditionChanged)
            }
        }
    }

    #[cfg(test)]
    async fn reload(
        &self, lifecycle: &staging::PluginLifecycle, receipt: &staging::CommitOutcome,
        generation: Option<staging::DiskGeneration>, view_active: impl FnOnce() -> bool,
    ) -> Result<manage::ReloadWriteReceipt, Failure> {
        // A published Upgrade carries the exact old package in its backup.
        // Never infer the source from a fresh candidate-only inventory.
        let source = match receipt.operation {
            staging::Operation::Upgrade => {
                let backup = receipt.backup.as_ref().ok_or(Failure::Unavailable)?;
                if backup.identity.name != receipt.plugin_name || backup.dir_name != receipt.dir_name {
                    return Err(Failure::Unavailable);
                }
                Some(backup.identity.version.as_str())
            }
            // Explicit rollback may restore a disk package after the candidate
            // has disappeared from Loader. Preserve its separate reviewed path.
            staging::Operation::Rollback => None,
            _ => return Err(Failure::Invalid),
        };
        let witness = generation.ok_or(Failure::Unavailable)?;
        let lifecycle = (*lifecycle).clone();
        let expected = (*receipt).clone();
        let verify_published = async move {
            // The outer socket gate bounds the wait; a detached blocking read
            // performs no writes and cannot authorize a later dispatch.
            tokio::task::spawn_blocking(move ||
                lifecycle.verify_published_reload(&expected, witness)
            ).await.map_err(|_| Failure::Unavailable)?
                .map_err(|_| Failure::Unavailable)
        };
        match self {
            Self::Isolated(fixture) => fixture.as_ref().ok_or(Failure::Session)?
                .reload(receipt, witness, source, verify_published, view_active).await,
            Self::Live | Self::LoaderLoopback(_) | Self::PreviewOnly(_) => Err(Failure::Session),
        }
    }

    #[cfg(test)]
    async fn sync_membership(
        &self, _op: manage::PostCommitSync, _receipt: &staging::CommitOutcome,
    ) -> Result<(), Failure> {
        Err(Failure::Session)
    }

    #[cfg(test)]
    fn restore(
        &self, lifecycle: &staging::PluginLifecycle, receipt: &staging::CommitOutcome,
        witness: staging::DiskGeneration, owner: Option<u64>,
    ) -> Result<staging::DiskRecovery, staging::StageError> {
        match self {
            Self::Isolated(fixture) => fixture.as_ref()
                .ok_or(staging::StageError::PreconditionChanged)?
                .restore(lifecycle, receipt, witness, owner),
            Self::Live | Self::LoaderLoopback(_) | Self::PreviewOnly(_) => {
                Err(staging::StageError::PreconditionChanged)
            }
        }
    }

    #[cfg(test)]
    async fn inspect_upgrade_source(&self) -> Result<manage::Snapshot, Failure> {
        match self {
            Self::Isolated(fixture) => fixture.as_ref().ok_or(Failure::Session)?.upgrade_source().await,
            Self::Live | Self::LoaderLoopback(_) | Self::PreviewOnly(_) => Err(Failure::Session),
        }
    }

    async fn refresh_catalog(
        &self, active_app: Option<model::AppId>, saved_order: &[String], target: Option<&str>,
    ) -> Result<(Catalog, bool), Failure> {
        let (catalog, tweaks) = self.catalog(active_app, saved_order).await?;
        let expected = target.and_then(|name| catalog.staging.as_ref()?.plugins.get(name));
        if let Some(record) = expected {
            let lifecycle = match self {
                Self::Live => staging::PluginLifecycle::default_local(),
                #[cfg(test)]
                Self::Isolated(fixture) => fixture.as_ref().map(|fixture| fixture.lifecycle()),
                #[cfg(test)]
                Self::LoaderLoopback(fixture) => Some(fixture.lifecycle()),
                #[cfg(test)]
                Self::PreviewOnly(homebrew) => Some(staging::PluginLifecycle::for_homebrew(homebrew)),
            }.ok_or(Failure::Unavailable)?;
            let record = record.clone();
            let check = tokio::task::spawn_blocking(move || lifecycle.verify_active_record(&record));
            if !matches!(tokio::time::timeout(Duration::from_secs(5), check).await, Ok(Ok(Ok(())))) {
                return Err(Failure::Unavailable);
            }
        }
        Ok((catalog, tweaks))
    }

    async fn catalog(
        &self, active_app: Option<model::AppId>, saved_order: &[String],
    ) -> Result<(Catalog, bool), Failure> {
        if !self.available() {
            return Err(Failure::Session);
        }
        match self {
            Self::Live => {
                let local = scan_local().await?;
                let state = manage::inspect().await?;
                let staging = scan_staging().await;
                Ok((Catalog::new(local, state, staging, saved_order),
                    scan_armada_tweaks_active(active_app).await))
            }
            #[cfg(test)]
            Self::Isolated(fixture) => fixture.as_ref().ok_or(Failure::Session)?
                .catalog(saved_order).await.map(|catalog| (catalog, false)).ok_or(Failure::Unavailable),
            #[cfg(test)]
            Self::LoaderLoopback(fixture) => fixture
                .catalog(saved_order)
                .await
                .map(|catalog| (catalog, false))
                .ok_or(Failure::Unavailable),
            #[cfg(test)]
            Self::PreviewOnly(_) => Err(Failure::Session),
        }
    }
}

async fn run_loader_backed_stage_commit(
    backend: StageBackend,
    plan: staging::StagedPlan,
    owner: Option<u64>,
    active_app: Option<model::AppId>,
    saved_order: Vec<String>,
    stage_view: Arc<AtomicBool>,
) -> StageReply {
    let op_id = STAGE_OP_SEQ.fetch_add(1, Ordering::Relaxed);
    let preview = plan.preview().clone();
    let operation = preview.operation;
    let plugin_name = preview.plugin_name.clone();
    let dir_name = preview.dir_name.clone();
    let from_version = preview.current.as_ref().map(|p| p.version.clone());
    let to_version = preview.target.version.clone();

    tracing::info!(
        target: "aurora::decky::management",
        op_id,
        operation = stage_op_slug(operation),
        plugin = %plugin_name,
        dir = %dir_name,
        from_version = ?from_version,
        to_version = %to_version,
        "decky stage commit starting via official loader lifecycle"
    );

    if !backend.available() || !stage_view.load(Ordering::Acquire) {
        return StageReply::PreconditionRejected;
    }
    if preview.touches_protected_package() {
        return StageReply::Committed {
            operation,
            result: Err(staging::StageError::ReadOnlyLocked),
            sync_error: None,
            catalog: None,
            armada_tweaks_active: false,
        };
    }
    if operation != staging::Operation::Uninstall
        && (preview.target.root || plugin_is_quarantined(&plugin_name))
    {
        tracing::warn!(
            target: "aurora::decky::management",
            op_id,
            operation = stage_op_slug(operation),
            plugin = %plugin_name,
            root_requested = preview.target.root,
            quarantined = plugin_is_quarantined(&plugin_name),
            "decky loader lifecycle blocked before dispatch by root or quarantine policy"
        );
        return StageReply::PreconditionRejected;
    }

    let mut prepared = match tokio::task::spawn_blocking(move || plan.prepare_loader_transaction()).await {
        Ok(Ok(tx)) => tx,
        Ok(Err(err)) => {
            tracing::warn!(
                target: "aurora::decky::management",
                op_id,
                operation = stage_op_slug(operation),
                plugin = %plugin_name,
                dir = %dir_name,
                error_kind = err.diagnostic_kind(),
                reason = err.safe_reason(),
                "decky stage preflight/packaging failed before loader rpc"
            );
            return StageReply::Committed {
                operation,
                result: Err(err),
                sync_error: None,
                catalog: None,
                armada_tweaks_active: false,
            };
        }
        Err(_) => return StageReply::PreconditionRejected,
    };

    if !backend.available() || !stage_view.load(Ordering::Acquire) {
        return StageReply::PreconditionRejected;
    }

    let loader_result = match prepared.operation() {
        staging::Operation::Install
        | staging::Operation::Upgrade
        | staging::Operation::Rollback => {
            let artifact = match prepared.to_verified_loader_artifact() {
                Ok(a) => a,
                Err(err) => {
                    tracing::warn!(
                        target: "aurora::decky::management",
                        op_id,
                        operation = stage_op_slug(operation),
                        plugin = %plugin_name,
                        error_kind = err.diagnostic_kind(),
                        reason = err.safe_reason(),
                        "decky verified artifact build failed before loader rpc"
                    );
                    return StageReply::Committed {
                        operation,
                        result: Err(err),
                        sync_error: None,
                        catalog: None,
                        armada_tweaks_active: false,
                    };
                }
            };
            backend
                .loader_install(op_id, &artifact, || {
                    backend.available() && stage_view.load(Ordering::Acquire)
                })
                .await
        }
        staging::Operation::Uninstall => {
            backend
                .loader_uninstall(op_id, prepared.plugin_name(), prepared.dir_name(), || {
                    backend.available() && stage_view.load(Ordering::Acquire)
                })
                .await
        }
    };

    let receipt = match loader_result {
        Ok(receipt) => {
            prepared.mark_loader_dispatched();
            receipt
        }
        Err(err) => {
            if err.dispatched {
                prepared.mark_loader_dispatched();
                tracing::warn!(
                    target: "aurora::decky::management",
                    op_id,
                    operation = stage_op_slug(operation),
                    plugin = %plugin_name,
                    dir = %dir_name,
                    failure = failure_slug(err.failure),
                    loader_error = ?err.loader_error_name,
                    "decky loader lifecycle uncertain after dispatch; refresh required"
                );
                return StageReply::Unknown;
            }
            tracing::warn!(
                target: "aurora::decky::management",
                op_id,
                operation = stage_op_slug(operation),
                plugin = %plugin_name,
                dir = %dir_name,
                failure = failure_slug(err.failure),
                loader_error = ?err.loader_error_name,
                "decky loader lifecycle rejected before dispatch"
            );
            return match err.failure {
                Failure::Unavailable | Failure::Session | Failure::Rejected => {
                    StageReply::PreconditionRejected
                }
                other => StageReply::LoaderPreDispatchFailed(other),
            };
        }
    };

    let expected_version = prepared.target().version.clone();
    let finalize_backend = backend.clone();
    let finalized = tokio::task::spawn_blocking(move || {
        finalize_backend.finalize_loader_tx(prepared, owner)
    })
    .await;
    let outcome = match finalized {
        Ok(Ok((outcome, _witness))) => outcome,
        Ok(Err(err)) => {
            tracing::warn!(
                target: "aurora::decky::management",
                op_id,
                operation = stage_op_slug(operation),
                plugin = %plugin_name,
                dir = %dir_name,
                error_kind = err.diagnostic_kind(),
                reason = err.safe_reason(),
                "decky post-loader disk readback or ledger commit failed"
            );
            return StageReply::Unknown;
        }
        Err(_) => return StageReply::Unknown,
    };

    let (catalog, armada_tweaks_active) =
        if stage_view.load(Ordering::Acquire) && backend.available() {
            backend
                .catalog_from_loader_snapshot(receipt.after, active_app, &saved_order)
                .await
                .map(|(catalog, tweaks)| (Some(catalog), tweaks))
                .unwrap_or((None, false))
        } else {
            (None, false)
        };

    let corroborated = catalog.as_ref().is_some_and(|current| match operation {
        staging::Operation::Uninstall => {
            !current.local.unavailable
                && !current.local.plugins.iter().any(|p| p.name == plugin_name)
                && !current.entries().iter().any(|e| e.name == plugin_name)
                && current
                    .staging
                    .as_ref()
                    .is_none_or(|s| !s.plugins.contains_key(&plugin_name))
        }
        staging::Operation::Install => {
            let mut local_matches = current.local.plugins.iter().filter(|p| p.name == plugin_name);
            let local_ok = !current.local.unavailable
                && local_matches
                    .next()
                    .is_some_and(|p| p.version.as_deref() == Some(expected_version.as_str()))
                && local_matches.next().is_none();
            let stage_ok = current
                .staging
                .as_ref()
                .and_then(|s| s.plugins.get(&plugin_name))
                .is_some_and(|r| r.active == outcome.active && r.dir_name == outcome.dir_name);
            local_ok
                && stage_ok
                && current
                    .state
                    .lists_enabled_version(&plugin_name, &expected_version)
        }
        staging::Operation::Upgrade | staging::Operation::Rollback => {
            current.confirms_upgrade_catalog(&plugin_name, true)
                && current
                    .state
                    .lists_enabled_version(&plugin_name, &expected_version)
        }
    });

    if !corroborated || !stage_view.load(Ordering::Acquire) {
        tracing::warn!(
            target: "aurora::decky::management",
            op_id,
            operation = stage_op_slug(operation),
            plugin = %plugin_name,
            dir = %dir_name,
            corroborated,
            "decky post-loader catalog corroboration failed; keeping state unknown"
        );
        return StageReply::Unknown;
    }

    tracing::info!(
        target: "aurora::decky::management",
        op_id,
        operation = stage_op_slug(operation),
        plugin = %plugin_name,
        dir = %dir_name,
        version = %outcome.active.version,
        grants = ?outcome.grants,
        backend_health_verified = receipt.backend_health_verified,
        "decky loader lifecycle applied and independently verified"
    );

    StageReply::LoaderLifecycleApplied {
        operation,
        plugin_name,
        grants: outcome.grants,
        catalog,
        armada_tweaks_active,
    }
}

fn notice_for_stage_error(err: &staging::StageError) -> Notice {
    // OS errors may include paths or proxy configuration. The UI and logs
    // need the error category, never a raw package URL or an OS error string.
    tracing::warn!(
        target: "aurora::decky::management",
        error_kind = err.diagnostic_kind(),
        reason = err.safe_reason(),
        "decky staged package operation failed"
    );
    match err {
        staging::StageError::ReadOnlyLocked => Notice::ReadOnlyLocked,
        staging::StageError::NoRollbackBackup => Notice::StageFailed(StageFailure::NoRollbackBackup),
        staging::StageError::BackupMissing => Notice::StageFailed(StageFailure::BackupMissing),
        staging::StageError::DigestMismatch => Notice::StageFailed(StageFailure::DigestMismatch),
        staging::StageError::PreconditionChanged => Notice::StageFailed(StageFailure::PreconditionChanged),
        staging::StageError::NoChange => Notice::StageFailed(StageFailure::NoChange),
        staging::StageError::StateCorrupt => Notice::StageFailed(StageFailure::StateCorrupt),
        staging::StageError::CorruptManifest(_)
        | staging::StageError::UnsafeFileType(_)
        | staging::StageError::LimitExceeded(_)
        | staging::StageError::InvalidDirName
        | staging::StageError::PluginIdentityMismatch
        | staging::StageError::DuplicatePluginName => Notice::StageFailed(StageFailure::CorruptPackage),
        staging::StageError::AlreadyInstalled | staging::StageError::NotInstalled | staging::StageError::Io(_) => {
            Notice::StageFailed(StageFailure::Other)
        }
    }
}

fn available() -> bool {
    dedicated_session() && super::loader::standard::HostSafetyPolicy::local_surface()
}

fn input_focused(i: &egui::InputState) -> bool {
    i.raw.focused
        && i.viewport().focused != Some(false)
        && i.viewport().minimized != Some(true)
        && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
}

fn window_focused(ui: &egui::Ui) -> bool {
    ui.input(input_focused)
}

fn owner_for(f: &Frame<'_>) -> Option<u64> {
    if f.app.demo || f.app.state.phase != client::state::Phase::LoggedIn || f.app.state.steam_id == 0 {
        return None;
    }
    Some(f.app.state.steam_id)
}

async fn run_grants<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    static IO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = tokio::time::timeout(Duration::from_secs(5), IO.acquire())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    });
    tokio::time::timeout(Duration::from_secs(5), task).await.ok()?.ok()
}

fn normalize_entries(entries: Vec<grants::Entry>) -> Vec<GrantItem> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.id.trim().is_empty() || out.iter().any(|existing: &GrantItem| existing.id == entry.id) {
            continue;
        }
        out.push(GrantItem::from(entry));
    }
    out
}

fn next_focus_after_revoke(entries: &[GrantItem], target_id: &str) -> Option<Id> {
    let pos = entries.iter().position(|e| e.id == target_id)?;
    if let Some(next) = entries.get(pos + 1) {
        Some(controls::grant_id(&next.id))
    } else if pos > 0 {
        entries.get(pos - 1).map(|prev| controls::grant_id(&prev.id))
    } else {
        None
    }
}

impl Grants {
    fn sync_owner(&mut self, owner: Option<u64>) -> bool {
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
        }
        self.entries = None;
        self.review = None;
        self.saved_list = None;
        self.refresh_error = false;
        self.revoking_id = None;
        self.post_revoke_focus = None;
        self.notice = GrantNotice::Start;
        true
    }

    fn enter(&mut self, owner: Option<u64>) {
        self.sync_owner(owner);
        self.open = true;
        self.entries = None;
        self.review = None;
        self.saved_list = None;
        self.refresh_error = false;
        self.revoking_id = None;
        self.post_revoke_focus = None;
        if self.notice != GrantNotice::Unknown {
            self.notice = GrantNotice::Start;
        }
    }

    fn blur(&mut self) {
        self.review = None;
        if self.pending.as_ref().is_some_and(|p| !p.writing) && self.notice != GrantNotice::Unknown {
            self.notice = GrantNotice::Expired;
        }
        self.abort();
        self.entries = None;
        self.saved_list = None;
        self.revoking_id = None;
        self.post_revoke_focus = None;
        if matches!(self.notice, GrantNotice::Ready | GrantNotice::Revoked) {
            self.notice = GrantNotice::Expired;
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.review = None;
        self.saved_list = None;
        self.entries = None;
        self.refresh_error = false;
        self.revoking_id = None;
        self.post_revoke_focus = None;
        self.abort();
    }

    fn abort(&mut self) {
        self.revoking_id = None;
        self.post_revoke_focus = None;
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
            if pending.writing {
                self.entries = None;
                self.notice = GrantNotice::Unknown;
            }
        }
    }

    fn prepare_revoke_focus(&mut self, id: &str) {
        self.post_revoke_focus = self
            .entries
            .as_deref()
            .and_then(|list| next_focus_after_revoke(list, id));
        self.revoking_id = Some(id.to_owned());
    }

    fn take_restored_focus(&mut self) -> Option<Id> {
        let id = self.post_revoke_focus.take()?;
        let exists = self
            .entries
            .as_ref()
            .is_some_and(|list| list.iter().any(|e| controls::grant_id(&e.id) == id));
        exists.then_some(id)
    }

    fn launch_list(&mut self, f: &Frame<'_>, ctx: egui::Context, owner: u64) {
        if self.pending.is_some() || !self.open || !available() {
            return;
        }
        self.review = None;
        self.entries = None;
        self.saved_list = None;
        self.refresh_error = false;
        self.revoking_id = None;
        self.post_revoke_focus = None;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let entries = if available() {
                run_grants(move || {
                    if let Some(lifecycle) = staging::PluginLifecycle::default_local() {
                        let _ = lifecycle.reconcile_pending_grants(owner, &staging::LiveGrantStore);
                    }
                    grants::list(owner).map(normalize_entries)
                })
                .await
                .flatten()
            } else {
                None
            };
            if tx.send(GrantReply::Listed(entries)).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(GrantPending {
            owner,
            task,
            rx,
            writing: false,
        });
    }

    fn launch_revoke(&mut self, f: &Frame<'_>, ctx: egui::Context, owner: u64, id: String) {
        if self.pending.is_some() || !self.open || !available() {
            return;
        }
        if id.trim().is_empty() {
            self.review = None;
            self.saved_list = None;
            self.revoking_id = None;
            self.post_revoke_focus = None;
            self.notice = GrantNotice::RevokeFailed;
            return;
        }
        self.prepare_revoke_focus(&id);
        self.review = None;
        self.entries = None;
        self.saved_list = None;
        self.refresh_error = false;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            if !available() {
                if tx
                    .send(GrantReply::Revoked {
                        outcome: grants::RevokeOutcome::Failed,
                        entries: None,
                    })
                    .is_ok()
                {
                    ctx.request_repaint();
                }
                return;
            }
            let reply = run_grants(move || {
                let outcome = grants::revoke_outcome(owner, &id);
                let entries = grants::list(owner).map(normalize_entries);
                GrantReply::Revoked { outcome, entries }
            })
            .await;
            if let Some(reply) = reply {
                if tx.send(reply).is_ok() {
                    ctx.request_repaint();
                }
            } else {
                drop(tx);
                ctx.request_repaint();
            }
        });
        self.pending = Some(GrantPending {
            owner,
            task,
            rx,
            writing: true,
        });
    }

    fn collect(&mut self, current_owner: Option<u64>) -> bool {
        let Some(pending) = &self.pending else { return false };
        let reply = match pending.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) if pending.writing => {
                let owner = pending.owner;
                self.pending = None;
                self.revoking_id = None;
                self.post_revoke_focus = None;
                if current_owner == Some(owner) {
                    self.entries = None;
                    self.notice = GrantNotice::Unknown;
                    return true;
                }
                return false;
            }
            Err(TryRecvError::Disconnected) => {
                let owner = pending.owner;
                self.pending = None;
                self.revoking_id = None;
                self.post_revoke_focus = None;
                if current_owner == Some(owner) {
                    self.entries = None;
                    if self.notice == GrantNotice::Unknown {
                        self.refresh_error = true;
                    } else {
                        self.notice = GrantNotice::ReadFailed;
                    }
                    return true;
                }
                return false;
            }
            Ok(reply) => reply,
        };
        let owner = pending.owner;
        let writing = pending.writing;
        self.pending = None;
        let revoked_id = self.revoking_id.take();
        if current_owner != Some(owner) {
            self.post_revoke_focus = None;
            return false;
        }
        match reply {
            GrantReply::Listed(Some(entries)) => {
                self.entries = Some(entries);
                self.refresh_error = false;
                self.post_revoke_focus = None;
                self.notice = GrantNotice::Ready;
            }
            GrantReply::Listed(None) => {
                self.entries = None;
                self.post_revoke_focus = None;
                if !writing && self.notice == GrantNotice::Unknown {
                    self.refresh_error = true;
                } else {
                    self.notice = GrantNotice::ReadFailed;
                }
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound,
                entries: Some(entries),
            } => {
                if revoked_id
                    .as_deref()
                    .is_some_and(|id| entries.iter().any(|entry| entry.id == id))
                {
                    // Fail closed if the revoked entry still appears in the refreshed list.
                    self.entries = Some(entries);
                    self.refresh_error = false;
                    self.post_revoke_focus = None;
                    self.notice = GrantNotice::RevokeFailed;
                } else {
                    if let Some(target) = self.post_revoke_focus
                        && !entries.iter().any(|entry| controls::grant_id(&entry.id) == target)
                    {
                        self.post_revoke_focus = None;
                    }
                    self.entries = Some(entries);
                    self.refresh_error = false;
                    self.notice = GrantNotice::Revoked;
                }
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound,
                entries: None,
            } => {
                self.entries = None;
                self.refresh_error = false;
                self.post_revoke_focus = None;
                self.notice = GrantNotice::RevokedUnverified;
            }
            GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Failed,
                entries,
            } => {
                self.entries = entries;
                self.refresh_error = false;
                self.post_revoke_focus = None;
                self.notice = GrantNotice::RevokeFailed;
            }
        }
        true
    }
}

/// Apply Loader preferences to the picker only. The management catalog must
/// retain hidden entries so they can always be restored. When Aurora has a
/// persisted manual order and alphabetical sort is off, apply Aurora's order
/// (merging newly installed plugins at the end) without clobbering Decky
/// Loader's `settings.json`.
pub(super) fn apply_to_picker(local: &mut Inventory, state: &manage::Snapshot, saved_order: &[String]) {
    let entries = state.plugins();
    local.version = Some(state.loader_version().to_owned());
    let mut local_counts = std::collections::HashMap::<String, usize>::new();
    for plugin in &local.plugins {
        *local_counts.entry(plugin.name.clone()).or_default() += 1;
    }
    let local_available = !local.unavailable;
    let mut hidden_count = 0usize;
    local.plugins.retain_mut(|plugin| {
        let local_unique = local_counts.get(&plugin.name).copied().unwrap_or(0) == 1;
        let mut matches = entries.iter().filter(|p| p.name == plugin.name);
        let entry = matches.next().filter(|_| local_unique && matches.next().is_none());
        plugin.loaded_version = entry.and_then(|p| p.version.clone());
        plugin.status = match entry {
            None => Status::Missing,
            Some(p) if p.disabled => Status::Disabled,
            Some(_) => Status::Loaded,
        };
        if local_available
            && plugin.status == Status::Loaded
            && plugin.version.is_some()
            && plugin.version == plugin.loaded_version
            && !plugin_is_quarantined(&plugin.name)
        {
            super::host::clear_verified_lifecycle_backoff(&plugin.name);
        }
        if entry.is_some_and(|p| p.hidden) {
            hidden_count += 1;
            false
        } else {
            true
        }
    });
    local.hidden_count = hidden_count;
    if !state.alphabetical() && !saved_order.is_empty() {
        local.apply_order(saved_order);
    } else {
        local.plugins.sort_by_cached_key(|p| {
            (
                entries.iter().position(|e| e.name == p.name).unwrap_or(usize::MAX),
                p.name.to_lowercase(),
                p.name.clone(),
            )
        });
    }
}

impl Management {
    pub(super) fn is_open(&self) -> bool {
        self.parent.is_some()
    }

    /// Read-only, zero-PII route and Loader health telemetry for QA observation.
    pub(in crate::bigpicture) fn qa_telemetry(&self) -> ManagementTelemetry {
        let open = self.is_open();
        let route = if !open {
            ManagementRouteStage::Closed
        } else if self.grants.open && self.grants.review.is_some() {
            ManagementRouteStage::GrantsReview
        } else if self.grants.open {
            ManagementRouteStage::GrantsList
        } else if self.stage_review.is_some() {
            ManagementRouteStage::StageReview
        } else if self.review.is_some() {
            ManagementRouteStage::ActionReview
        } else if self.stage_pending.as_ref().is_some_and(|job| job.writing) {
            ManagementRouteStage::StageApplying
        } else if self.stage_pending.is_some() {
            ManagementRouteStage::StageVerifying
        } else if self.pending.as_ref().is_some_and(|job| job.writing) {
            ManagementRouteStage::ActionApplying
        } else if self.zip_picker.is_some() {
            ManagementRouteStage::ZipPicker
        } else if self.store.open {
            ManagementRouteStage::StoreBrowser
        } else if self.selected.is_some() {
            ManagementRouteStage::PluginDetail
        } else {
            ManagementRouteStage::CatalogList
        };
        let stage_operation = self
            .stage_review
            .as_ref()
            .map(|r| stage_op_slug(r.plan.preview().operation))
            .or_else(|| {
                self.zip_picker.as_ref().map(|picker| match picker.mode {
                    ZipPickerMode::Install => "install",
                    ZipPickerMode::Upgrade { .. } => "upgrade",
                })
            });
        let quarantined_count = {
            let guard = lock_health_guard();
            guard
                .quarantined_plugins()
                .into_iter()
                .filter(|name| !is_npu_protected(name))
                .count()
        };
        let loader_health = if open
            && let Some(catalog) = &self.catalog
        {
            let h = catalog.state.loader_health();
            LoaderHealthSummary {
                connected: true,
                loader_version: safe_loader_version(&h.loader_version),
                version_supported: h.version_supported,
                total_plugins: h.total_plugins,
                enabled_plugins: h.enabled_plugins,
                disabled_plugins: h.disabled_plugins,
                hidden_plugins: h.hidden_plugins,
                inconsistent_count: h.inconsistent_plugins.len(),
                quarantined_count,
                backend_health_verified: h.backend_health_verified,
            }
        } else {
            LoaderHealthSummary {
                connected: false,
                loader_version: None,
                version_supported: false,
                total_plugins: 0,
                enabled_plugins: 0,
                disabled_plugins: 0,
                hidden_plugins: 0,
                inconsistent_count: 0,
                quarantined_count,
                backend_health_verified: false,
            }
        };
        ManagementTelemetry {
            open,
            route,
            notice: notice_slug(self.notice),
            stage_operation,
            stage_synced: self.stage_receipt.synced,
            pending_upgrade_reconcile: self.upgrade_refresh_target.is_some(),
            refresh_error: self.refresh_error.map(failure_slug),
            loader_health,
        }
    }

    fn publish_qa_telemetry(&self, ctx: &egui::Context) {
        if crate::bigpicture::qa_state::qa_state_target().is_none() {
            return;
        }
        let telemetry = self.qa_telemetry();
        let key = Id::unique(QA_DECKY_MANAGEMENT_TELEMETRY_CTX_KEY);
        ctx.data_mut(|d| {
            if d.get_temp::<ManagementTelemetry>(key).as_ref() != Some(&telemetry) {
                d.insert_temp(key, telemetry);
            }
        });
    }

    pub(super) fn default_focus(&self) -> Id {
        if self.review.is_some()
            || self.stage_review.is_some()
            || self.grants.review.is_some()
        {
            qa_id(CANCEL)
        } else {
            qa_id(BACK)
        }
    }

    #[cfg(test)]
    pub(crate) fn record_plugin_crash(&mut self, plugin: &str) -> PluginHealth {
        record_runtime_crash(plugin)
    }

    #[cfg(test)]
    pub(crate) fn record_plugin_rpc_timeout(&mut self, plugin: &str) -> PluginHealth {
        record_runtime_rpc_timeout(plugin)
    }

    #[cfg(test)]
    pub(crate) fn plugin_health(&mut self, plugin: &str) -> PluginHealth {
        lock_health_guard().health(plugin)
    }

    #[cfg(test)]
    pub(crate) fn is_plugin_quarantined(&self, plugin: &str) -> bool {
        lock_health_guard().is_quarantined(plugin)
    }

    #[cfg(test)]
    pub(crate) fn reset_plugin_quarantine(&mut self, plugin: &str) -> bool {
        clear_plugin_quarantine(plugin)
    }

    #[cfg(test)]
    pub(super) fn enter_grants_for_test(&mut self, owner: u64, section: &mut SectionState) {
        self.grants.enter(Some(owner));
        self.remember_list(section);
        *section = SectionState::default();
        section.focus.current = Some(qa_id(BACK));
        section.focus.by_pointer = false;
    }

    pub(super) fn open(&mut self, section: &mut SectionState) {
        if self.is_open() {
            return;
        }
        self.retire_update_dot();
        self.retire_detail_stage();
        self.wine_cellar_default = None;
        self.parent = Some(std::mem::take(section));
        section.focus.current = Some(qa_id(BACK));
        section.focus.by_pointer = false;
        self.returned = false;
        self.store_direct_entry = false;
        self.store_return = None;
        self.catalog = None;
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.suppress = true;
        if !matches!(self.notice, Notice::Unknown | Notice::Queued) && !self.has_upgrade_disk_receipt() {
            self.notice = Notice::Start;
        }
    }

    pub(super) fn open_store(&mut self, section: &mut SectionState) {
        if self.is_open() {
            return;
        }
        self.open(section);
        self.store.open_fresh();
        self.store_direct_entry = true;
    }

    fn remember_store_preview_origin(
        &mut self, entry: &staging::StorePluginEntry, checked_installed_version: Option<String>,
    ) {
        self.store_return = (self.store.open || checked_installed_version.is_some()).then(|| StoreReturn {
            direct_entry: self.store_direct_entry,
            updates_only_filter: self.store.updates_only_filter,
            search: std::mem::take(&mut self.store.search),
            identity: StoreIdentity::from_entry(entry),
            checked_installed_version,
        });
    }

    fn restore_store_preview_origin(&mut self, section: &mut SectionState) -> bool {
        if self.has_in_flight() {
            return false;
        }
        let Some(origin) = self.store_return.take() else {
            return false;
        };
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.store.close();
        *section = SectionState::default();
        if let Some(installed_version) = origin.checked_installed_version {
            // A checked-update card belongs to the management list, not the
            // Store browser. Await fresh, exact installed AND available versions.
            self.store.updates_checked = true;
            self.store.last_checked_update = Some(CheckedUpdateReturn {
                identity: origin.identity,
                installed_version,
                owns_focus: true,
            });
            section.focus.current = Some(checked_updates_id());
        } else {
            self.store.open_fresh();
            self.store_direct_entry = origin.direct_entry;
            self.store.updates_only_filter = origin.updates_only_filter;
            self.store.search = origin.search;
            self.store.last_row = Some(origin.identity);
            section.focus.current = Some(store_refresh_id());
        }
        section.focus.by_pointer = false;
        true
    }

    fn has_upgrade_disk_receipt(&self) -> bool {
        self.upgrade_refresh_target.is_some()
            && matches!(self.notice, Notice::UpgradeRecovery { .. }
                | Notice::ReloadWrittenHealthUnknown | Notice::RollbackDiskOnly { .. })
    }

    // Called by Panel::navigate before it resets the drawer for a detail.
    pub(super) fn remember_list(&mut self, section: &mut SectionState) {
        if self.uninstall_return_pending && self.uninstall_origin.is_none() {
            self.uninstall_return_pending = false;
            let identity = self.selected.and_then(|selected| self.catalog.as_ref()
                .and_then(|c| controls::RefreshPlugin::capture(c.entries(), &c.local, selected)));
            self.uninstall_origin = Some(ReviewParent {
                section: std::mem::take(section), identity, had_plugin: self.selected.is_some(),
            });
        } else if self.review.is_some() && self.review_parent.is_none() {
            let identity = self.selected.and_then(|selected| self.catalog.as_ref()
                .and_then(|c| controls::RefreshPlugin::capture(c.entries(), &c.local, selected)));
            self.review_parent = Some(ReviewParent {
                section: std::mem::take(section), identity, had_plugin: self.selected.is_some(),
            });
        } else if self.grants.open && self.grants.review.is_some() && self.grants.saved_list.is_none() {
            self.grants.saved_list = Some(std::mem::take(section));
        } else if (self.selected.is_some()
            || self.grants.open
            || self.store.open
            || self.zip_picker.is_some()
            || (self.has_unconfirmed_stage() && self.store_return.is_none()))
            && self.review.is_none()
            && self.stage_review.is_none()
            && self.grants.review.is_none()
            && self.list.is_none()
        {
            self.list = Some(std::mem::take(section));
        }
    }

    fn restore_catalog_list(&mut self, section: &mut SectionState, target: Id) {
        *section = self.list.take().unwrap_or_default();
        self.catalog_opener = None;
        Self::restore_landing(section, target);
    }

    fn restore_landing(section: &mut SectionState, target: Id) {
        // Keep only the previous position. Re-measure the row in today's
        // geometry; a stale drag, hover, press or manual-scroll lock is not an opener.
        section.focus = Default::default();
        section.focus.redirect_direction(target);
        section.steam_manual_row = None;
        section.scroll.target = section.scroll.pos;
        let _ = section.scroll.cancel_drawer_gesture();
    }

    fn detail_stage_origin_current(&self, origin: &DetailStageOrigin) -> bool {
        self.is_open()
            && self.detail_stage_scope == Some(origin.scope)
            && self.detail_stage_visit == origin.visit
            && self.catalog.as_ref().zip(self.selected).is_some_and(|(catalog, selected)| {
                origin.plugin.resolve(catalog.entries(), &catalog.local) == Some(selected)
            })
    }

    fn retire_detail_stage(&mut self) {
        self.detail_stage_visit = self.detail_stage_visit.wrapping_add(1);
        self.detail_stage_origin = None;
        self.detail_stage_restore_on_back = false;
        if let Some(error) = self.detail_stage_error.take()
            && self.notice == error.notice
        {
            // This was a pre-review error, not a write/Loader receipt. Do not
            // present it as an unrelated list or replacement card's result.
            self.notice = Notice::Start;
        }
    }

    // Called before the live frame can collect, paint, or accept a staged
    // review. A same-account login-generation change is a different view too.
    fn sync_detail_stage_scope(&mut self, scope: Option<DetailStageScope>) -> bool {
        if self.detail_stage_scope == scope {
            return false;
        }
        let retire_preview = self.detail_stage_scope.is_some()
            && self.detail_stage_origin.is_some()
            && (self.has_unconfirmed_stage() || self.zip_picker.is_some() || self.stage_review.is_some());
        self.retire_detail_stage();
        self.catalog_opener = None;
        self.detail_stage_scope = scope;
        if retire_preview {
            // Only the unconfirmed detail preview is retired; confirmed writes
            // still use the existing stage_view/disk compensation machinery.
            self.blur();
        }
        retire_preview
    }

    fn begin_detail_stage(&mut self) {
        self.retire_detail_stage();
        if let Some(scope) = self.detail_stage_scope
            && let Some((catalog, selected)) = self.catalog.as_ref().zip(self.selected)
            && let Some(plugin) = controls::RefreshPlugin::capture(catalog.entries(), &catalog.local, selected)
        {
            self.detail_stage_origin = Some(DetailStageOrigin {
                scope, visit: self.detail_stage_visit, plugin,
            });
        }
    }

    fn report_detail_stage_failure(&mut self, notice: Notice) {
        // Only called for pre-commit rejection/prepare failure, never for a
        // committed result. Retain the genuine existing Notice for telemetry.
        if let Some(origin) = self.detail_stage_origin.take() {
            if !self.detail_stage_origin_current(&origin) {
                return;
            }
            if matches!(notice, Notice::StageFailed(_)) {
                self.detail_stage_error = Some(DetailStageError { origin, notice });
            }
        }
        self.notice = notice;
    }

    fn detail_stage_message(&self) -> Option<&'static str> {
        let error = self.detail_stage_error.as_ref()?;
        (self.notice == error.notice && self.detail_stage_origin_current(&error.origin))
            .then(|| controls::message(error.notice)).flatten()
    }

    fn detail_owner(&self) -> Option<u64> {
        self.detail_stage_scope.map(|scope| scope.owner).or(self.grants.owner)
    }

    // This is the same content renderer for the live detail and synthetic
    // painter tests. The status card advances the actual rows.y; it cannot
    // obscure or replace the real Refresh/plugin actions.
    fn show_detail_content(
        &self, body: &mut DrawerRows<'_>, catalog: &Catalog, selected: Selection,
        diagnostic: Option<WineCellarDefaultView<'_>>,
    ) -> Option<controls::Intent> {
        if self.selected == Some(selected)
            && let Some(message) = self.detail_stage_message()
        {
            mgmt_status_card(body, message, SpPalette::DESTRUCTIVE_RED);
        }
        catalog.details_for(body, selected, diagnostic, self.detail_owner(), self.notice)
    }

    fn show_detail_health(
        &self,
        body: &mut DrawerRows<'_>,
        catalog: &Catalog,
        index: Selection,
        blocked: bool,
    ) -> Option<String> {
        let plugin_name = selected_plugin_name(catalog, index)?;
        if is_npu_protected(&plugin_name) {
            mgmt_status_card(body, t!("Odin3 NPU Power is read-only."), SpPalette::BLUE_8);
        }
        let health = lock_health_guard().health(&plugin_name);
        if health.quarantined && !is_npu_protected(&plugin_name) {
            mgmt_status_card(body, &controls::quarantine_reason(health), SpPalette::DESTRUCTIVE_RED);
            if let Some(notice) = health.notice {
                mgmt_note(body, i18n::tr(notice));
            }
            if catalog.retry_identity(&plugin_name).is_some() {
                let reset_label = t!("Reset quarantine & retry");
                if mgmt_button(
                    body,
                    qa_id("decky-health-reset-detail").with(&plugin_name),
                    icons::REFRESH,
                    reset_label,
                    "",
                    true,
                ) && !blocked
                {
                    return Some(plugin_name);
                }
            } else {
                mgmt_note(body, quarantine_unreleasable_note(Some(catalog), &plugin_name));
            }
        } else if health.crashes_in_window > 0 || health.rpc_timeouts_in_window > 0 {
            mgmt_status_card(
                body,
                &t!(
                    "Recent health faults: {crashes} crashes · {timeouts} RPC timeouts",
                    crashes = health.crashes_in_window,
                    timeouts = health.rpc_timeouts_in_window,
                ),
                SpPalette::DESTRUCTIVE_RED,
            );
        }
        None
    }

    fn show_list_quarantine(&self, body: &mut DrawerRows<'_>, blocked: bool) -> Option<String> {
        let quarantined: Vec<String> = {
            let guard = lock_health_guard();
            guard
                .quarantined_plugins()
                .into_iter()
                .filter(|name| !is_npu_protected(name))
                .map(str::to_owned)
                .collect()
        };
        if quarantined.is_empty() {
            return None;
        }
        mgmt_status_card(
            body,
            &t!(
                "Quarantined crash-loop plugins: {names}",
                names = quarantined.join(", "),
            ),
            SpPalette::DESTRUCTIVE_RED,
        );
        for plugin_name in quarantined {
            let health = plugin_health(&plugin_name);
            mgmt_note(body, &controls::quarantine_reason(health));
            if self
                .catalog
                .as_ref()
                .is_some_and(|c| c.retry_identity(&plugin_name).is_some())
            {
                let reset_label = t!("Reset quarantine: {name}", name = plugin_name);
                if mgmt_button(
                    body,
                    qa_id("decky-health-reset-list").with(&plugin_name),
                    icons::REFRESH,
                    &reset_label,
                    "",
                    true,
                ) && !blocked
                {
                    return Some(plugin_name);
                }
            } else {
                mgmt_note(
                    body,
                    quarantine_unreleasable_note(self.catalog.as_ref(), &plugin_name),
                );
            }
        }
        None
    }

    fn confirm_clear_quarantine(&mut self, ticket: QuarantineReview) -> Navigation {
        self.review_parent = None;
        self.notice = if ticket.clear(self.catalog.as_ref()) {
            Notice::QuarantineCleared
        } else {
            Notice::QuarantineReviewChanged
        };
        self.suppress = true;
        if self.selected.is_some() && self.catalog.is_some() {
            Navigation::Focus(controls::DETAIL_REFRESH_KEY)
        } else {
            Navigation::Focus(controls::LIST_REFRESH_KEY)
        }
    }

    fn review_origin_current(&self) -> bool {
        self.review_parent.as_ref().is_none_or(|origin| !origin.had_plugin ||
            self.catalog.as_ref().zip(origin.identity.as_ref()).is_some_and(|(catalog, identity)|
                identity.resolve(catalog.entries(), &catalog.local).is_some_and(|current| Some(current) == self.selected)))
    }

    fn restore_review_parent(&mut self, section: &mut SectionState) {
        let current = self.review_origin_current();
        let previous = self.review_parent.take();
        if !current {
            let identity = previous.as_ref().and_then(|p| p.identity.as_ref());
            // A live filter whose reviewed row disappeared is still editable.
            // Do not land on a peer or jump to the refresh header.
            let target = self.moved_catalog_row(identity).unwrap_or_else(|| {
                if self.catalog.is_some() && !self.catalog_search.filter().is_empty() {
                    controls::catalog_search_id()
                } else {
                    controls::list_refresh_id()
                }
            });
            self.selected = None;
            self.restore_catalog_list(section, target);
            return;
        }
        let previous = previous.map(|p| p.section).unwrap_or_default();
        let origin = if self.catalog.is_some() {
            if self.notice == Notice::QuarantineReviewChanged {
                if self.selected.is_some() {
                    controls::detail_refresh_id()
                } else {
                    controls::list_refresh_id()
                }
            } else {
                previous.focus.current.unwrap_or_else(|| qa_id(BACK))
            }
        } else {
            qa_id(BACK)
        };
        *section = previous;
        // Re-register the actual row on the return page. Never reuse review
        // focus rectangles, an old press, or pointer/scroll motion.
        section.focus = Default::default();
        section.focus.current = Some(origin);
        section.steam_manual_row = None;
        section.scroll.target = section.scroll.pos;
        let _ = section.scroll.cancel_drawer_gesture();
    }

    fn uninstall_origin_current(&self) -> bool {
        self.uninstall_origin.as_ref().is_none_or(|origin| origin.had_plugin &&
            self.catalog.as_ref().zip(origin.identity.as_ref()).is_some_and(|(catalog, identity)|
                identity.resolve(catalog.entries(), &catalog.local).is_some_and(|current| Some(current) == self.selected)))
    }

    fn restore_uninstall_origin(&mut self, section: &mut SectionState) {
        let current = self.uninstall_origin_current();
        let Some(origin) = self.uninstall_origin.take() else { return };
        if !current {
            let target = self.moved_catalog_target(origin.identity.as_ref());
            self.selected = None;
            self.restore_catalog_list(section, target);
            return;
        }
        *section = origin.section;
        let target = section.focus.current.unwrap_or_else(|| qa_id(BACK));
        Self::restore_landing(section, target);
    }

    fn catalog_opener_target(&self) -> Id {
        self.catalog_return_target(None)
    }

    fn catalog_return_target(&self, refreshed_row: Option<Id>) -> Id {
        let filter = self.catalog_search.filter();
        self.catalog.as_ref().and_then(|catalog| {
            refreshed_row.and_then(|row| {
                let mut rows = catalog_navigation_rows(catalog, &filter).filter(|(_, id)| *id == row);
                let (_, first) = rows.next()?;
                rows.next().is_none().then_some(first)
            })
                .or_else(|| self.catalog_opener.as_ref()?.target(catalog, &filter))
        }).unwrap_or_else(|| if self.catalog.is_some() && !filter.is_empty() {
            controls::catalog_search_id()
        } else { controls::list_refresh_id() })
    }

    fn settle_detail_refresh(&mut self, refresh: DetailRefresh) -> DetailRefreshLanding {
        let fresh = self.catalog.as_ref().map(|catalog| (catalog.entries(), &catalog.local));
        let landing = refresh.landing(fresh);
        match landing {
            DetailRefreshLanding::Detail(selected) => self.selected = Some(selected),
            DetailRefreshLanding::Catalog(row) => {
                self.refresh_catalog_return = Some(self.catalog_return_target(Some(row)));
            }
        }
        landing
    }

    fn moved_catalog_target(&self, identity: Option<&controls::RefreshPlugin>) -> Id {
        self.moved_catalog_row(identity).unwrap_or_else(controls::list_refresh_id)
    }

    fn moved_catalog_row(&self, identity: Option<&controls::RefreshPlugin>) -> Option<Id> {
        let catalog = self.catalog.as_ref()?;
        let selected = identity?.resolve(catalog.entries(), &catalog.local)?;
        catalog.visible_plugin_row(selected, &self.catalog_search.filter())
    }

    // The only write here is Aurora's already-authorized local ordering
    // preference, not a Loader change. Compare the full original saved order
    // and recompute against the exact presently selected installed manifest.
    fn confirm_local_order(&mut self, choice: Choice, expected: Vec<String>, next: Vec<String>,
        current_order: &mut Vec<String>) -> Navigation {
        let identity = self.selected.and_then(|selected| self.catalog.as_ref()
            .and_then(|catalog| controls::RefreshPlugin::capture(catalog.entries(), &catalog.local, selected)));
        let current_matches = identity.is_some() && *current_order == expected &&
            self.catalog.as_ref().is_some_and(|catalog| matches!(
                catalog.prepare(choice, self.selected.and_then(Selection::runtime), current_order),
                Ok(PendingChange::AuroraOrder { expected: shown, next: proposed })
                    if shown == expected && proposed == next));
        if current_matches {
            *current_order = next;
            if let Some(catalog) = &mut self.catalog { catalog.apply_saved_order(current_order); }
            self.notice = Notice::OrderChanged;
        } else {
            self.notice = Notice::Failed(Failure::Rejected);
        }
        self.selected = None;
        self.review_parent = None;
        self.moved_row = None;
        self.refresh_error = None;
        self.refresh_catalog_return = Some(self.moved_catalog_target(identity.as_ref()));
        self.suppress = true;
        Navigation::Back
    }

    fn qam_return_target(current: Option<Id>, default_key: &'static str) -> Id {
        match current {
            Some(id)
                if id == qa_id("decky-manage")
                    || id == qa_id("decky-store")
                    || id == qa_id("decky-refresh")
                    || id == qa_id("decky-empty-store")
                    || id == qa_id("decky-empty-manage")
                    || id == qa_id("decky-hidden-footer")
                    || id == qa_id("decky-disabled-footer") =>
            {
                id
            }
            // Returning from Management/Store to QAM must never land on a tab
            // rail, close button, or a potentially uninstalled/reordered plugin row.
            _ => qa_id(default_key),
        }
    }

    pub(super) fn back(&mut self, section: &mut SectionState) -> bool {
        if !self.is_open() {
            return false;
        }
        let preserve_failure = std::mem::take(&mut self.detail_stage_restore_on_back)
            && self.uninstall_origin.is_some()
            && self.uninstall_origin_current()
            && self.detail_stage_message().is_some();
        if !preserve_failure {
            self.retire_detail_stage();
        }
        self.wine_cellar_default = None;
        self.suppress = true;
        if let Some(target) = self.refresh_catalog_return.take() {
            self.restore_catalog_list(section, target);
            return true;
        }
        // Going Back from a ZIP's verification screen also cancels the
        // unconfirmed preview. In a selected detail, navigation below returns
        // to the catalog without calling leave()/abort(); otherwise its late
        // Prepared reply could open a review on the wrong page.
        let mut cancelled_unconfirmed_stage = false;
        if self.stage_pending.as_ref().is_some_and(|job| !job.writing)
            && let Some(pending) = self.stage_pending.take()
        {
            // No live transaction has begun. Drop the reply receiver even if
            // spawn_blocking has finished and queued a StagedPlan; its Drop
            // owns temporary staging cleanup. Never abandon a confirmed write.
            pending.task.abort();
            self.uninstall_return_pending = false;
            cancelled_unconfirmed_stage = true;
        }
        if self.restore_store_preview_origin(section) {
            return true;
        }
        if self.uninstall_origin.is_some() {
            self.stage_review = None;
            self.zip_picker = None;
            self.uninstall_return_pending = false;
            self.restore_uninstall_origin(section);
        } else if self.review.take().is_some() {
            self.restore_review_parent(section);
        } else if self.stage_review.take().is_some() {
            self.uninstall_return_pending = false;
            if self.list.is_some() {
                self.restore_catalog_list(section, qa_id("decky-manage-install-zip"));
            } else {
                *section = SectionState::default();
                section.focus.current = Some(qa_id(BACK));
                section.focus.by_pointer = false;
            }
        } else if self.zip_picker.take().is_some() {
            self.uninstall_return_pending = false;
            if self.list.is_some() {
                self.restore_catalog_list(section, qa_id("decky-manage-install-zip"));
            } else {
                *section = SectionState::default();
                section.focus.current = Some(qa_id(BACK));
                section.focus.by_pointer = false;
            }
        } else if self.store.open {
            self.store.close();
            if std::mem::take(&mut self.store_direct_entry) {
                *section = self.parent.take().unwrap_or_default();
                let target = Self::qam_return_target(section.focus.current, "decky-store");
                Self::restore_landing(section, target);
                self.leave();
            } else {
                self.restore_catalog_list(section, qa_id("decky-manage-install-store"));
            }
        } else if let Some(review) = self.grants.review.take() {
            *section = self.grants.saved_list.take().unwrap_or_default();
            let target = self.grants.entries.as_ref()
                .and_then(|list| list.iter().find(|entry| entry.id == review.entry.id))
                .map_or_else(|| qa_id(BACK), |entry| controls::grant_id(&entry.id));
            Self::restore_landing(section, target);
        } else if self.grants.open {
            self.grants.close();
            self.restore_catalog_list(section, qa_id(GRANTS_BTN));
        } else if let Some(refresh) = self.detail_refresh.as_mut().filter(|r| r.stay_in_detail) {
            // B or the header Back leaves the detail once. The still-running
            // read may restore a catalog row, but cannot reopen the detail.
            refresh.stay_in_detail = false;
            *section = SectionState::default();
            section.focus.current = Some(qa_id(BACK));
        } else if self.selected.take().is_some() {
            let target = self.catalog_opener_target();
            self.restore_catalog_list(section, target);
        } else if cancelled_unconfirmed_stage {
            if self.list.is_some() {
                self.restore_catalog_list(section, qa_id("decky-manage-install-zip"));
            } else {
                *section = SectionState::default();
                section.focus.current = Some(qa_id(BACK));
                section.focus.by_pointer = false;
            }
        } else {
            *section = self.parent.take().unwrap_or_default();
            let target = Self::qam_return_target(section.focus.current, "decky-manage");
            Self::restore_landing(section, target);
            self.leave();
        }
        true
    }

    pub(super) fn blur(&mut self) {
        self.retire_update_dot();
        self.review = None;
        self.review_parent = None;
        self.stage_review = None;
        self.zip_picker = None;
        self.store.close();
        self.store_direct_entry = false;
        self.catalog_search.clear();
        self.grants.blur();
        self.suppress = true;
        if (self.pending.as_ref().is_some_and(|p| !p.writing)
            || self.stage_pending.as_ref().is_some_and(|p| !p.writing))
            && !matches!(self.notice, Notice::Unknown | Notice::Queued)
            && !self.has_upgrade_disk_receipt()
        {
            self.notice = Notice::Expired;
        }
        self.abort();
        self.catalog = None;
        self.armada_tweaks_active = false;
        self.selected = None;
        self.list = None;
        if matches!(
            self.notice,
            Notice::Ready | Notice::Verified | Notice::OrderChanged | Notice::StageApplied { .. }
        ) {
            self.notice = Notice::Expired;
        }
    }

    pub(super) fn close(&mut self) {
        self.retire_update_dot();
        if self.parent.take().is_some() {
            self.leave();
        } else {
            self.grants.close();
        }
        // A page switch can occur between back() and the next sync_picker().
        self.catalog = None;
        self.armada_tweaks_active = false;
    }

    fn leave(&mut self) {
        self.retire_update_dot();
        self.review = None;
        self.review_parent = None;
        self.stage_review = None;
        self.zip_picker = None;
        self.store.close();
        self.store_direct_entry = false;
        self.catalog_search.clear();
        self.selected = None;
        self.list = None;
        self.grants.close();
        self.abort();
        self.returned = true;
    }

    fn abort(&mut self) {
        self.retire_update_dot();
        self.retire_detail_stage();
        self.wine_cellar_default = None;
        self.detail_refresh = None;
        self.refresh_catalog_return = None;
        self.catalog_opener = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.store_return = None;
        self.main_blocked_frame = None;
        self.review_parent = None;
        self.moved_row = None;
        self.store.abort();
        self.grants.abort();
        if let Some(pending) = self.pending.take() {
            pending.task.abort();
            if pending.writing {
                self.catalog = None;
                self.notice = Notice::Unknown;
            }
        }
        if let Some(pending) = self.stage_pending.take() {
            if let Some(view) = self.stage_view.take() {
                // A started blocking file transaction cannot be cancelled. Revoke
                // the view and let its disk-only compensation finish; never publish
                // this view's result or send a fresh Loader mutation after blur.
                view.store(false, Ordering::Release);
                self.retiring_stage = Some(pending.task);
            } else {
                pending.task.abort();
            }
            if pending.writing {
                self.catalog = None;
                self.notice = Notice::Unknown;
            }
        }
    }

    fn retire_update_dot(&mut self) {
        self.update_dot=None;
        self.dot_catalog_pending=None;
        self.dot_catalog_read=None;
        self.store.dot_in_flight=None;
        self.store.dot_checked=None;
    }

    fn sync_update_dot_scope(&mut self,scope:Option<UpdateDotScope>){
        if self.dot_scope!=scope{
            self.retire_update_dot();
            self.dot_scope=scope;
        }
    }

    fn dot_unblocked(&self)->bool{
        self.is_open()&&self.store.updates_checked&&!self.store.failed
            &&self.store.dot_checked.is_some()
            &&self.store.pending.is_none()&&!self.has_in_flight()
            &&self.catalog.is_some()&&matches!(self.notice,Notice::Ready|Notice::Verified)
            &&self.refresh_error.is_none()
    }

    // This is the only place that scans candidate rows for the rail marker,
    // called on a successful explicit store-check receipt, never from paint.
    fn publish_update_dot(&mut self,now:Instant){
        self.update_dot=None;
        if !self.dot_unblocked(){return;}
        let Some(scope)=self.dot_scope else{return;};
        let Some((catalog_scope,catalog_at))=self.dot_catalog_read else{return;};
        let Some((store_scope,store_at))=self.store.dot_checked else{return;};
        if scope!=catalog_scope||scope!=store_scope{return;}
        let expires=(catalog_at+UPDATE_DOT_FRESHNESS).min(store_at+UPDATE_DOT_FRESHNESS);
        if now>=expires{return;}
        let Some(catalog)=self.catalog.as_ref().filter(|c|c.complete()) else{return;};
        let Some(entries)=self.store.entries.as_deref() else{return;};
        let installed=installed_plugin_versions(Some(catalog));
        let candidates=store_update_candidates(&installed,entries);
        if candidates.iter().any(|candidate|trusted_update_version(catalog,candidate)){
            self.update_dot=Some(UpdateDotReceipt{scope,expires});
        }
    }

    pub(super) fn update_dot_remaining(&self,f:&Frame<'_>,now:Instant)->Option<Duration>{
        if !self.dot_unblocked()||!available(){return None;}
        let scope=UpdateDotScope::current(f)?;
        if self.dot_scope!=Some(scope){return None;}
        self.update_dot?.remaining(scope,now)
    }

    fn has_in_flight(&self) -> bool {
        self.pending.is_some() || self.stage_pending.is_some()
            || self.retiring_stage.as_ref().is_some_and(|task| !task.is_finished())
    }

    /// Called by the picker before processing input. On true still draw the
    /// list to preserve focus and scroll, but ignore activations. The layer
    /// may deliver B and A as separate batches in one frame.
    pub(super) fn sync_picker(&mut self, picker: &mut Option<super::Snapshot>, saved_order: &[String]) -> bool {
        if !std::mem::take(&mut self.returned) {
            return false;
        }
        if let Some(Catalog { mut local, state, .. }) = self.catalog.take() {
            apply_to_picker(&mut local, &state, saved_order);
            *picker = Some(super::Snapshot { local, runtime: Ok(()) });
        } else if self.notice != Notice::Start
            && let Some(picker) = picker
        {
            picker.runtime = Err(match self.notice {
                Notice::Failed(reason) => reason,
                _ => Failure::Interrupted,
            });
            picker.local = Inventory {
                unavailable: true,
                ..Default::default()
            };
        }
        true
    }

    fn review_quarantine(&mut self, name: String, frame: u64) -> Navigation {
        self.review = Some(Review {
            plan: PendingChange::ClearQuarantine(QuarantineReview::capture(name, self.catalog.as_ref())),
            choice: Choice::ClearQuarantine,
            confirm_id: qa_id("decky-clear-quarantine-confirm").with(frame),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        self.suppress = true;
        Navigation::Focus(CANCEL)
    }

    fn retire_store_preview_origin(&mut self) {
        self.store_return = None;
        self.store.last_checked_update = None;
    }

    fn accept_staged_plan(&mut self, plan: staging::StagedPlan, frame_nr: u64) -> &'static str {
        if plan.preview().touches_protected_package() {
            drop(plan);
            self.retire_store_preview_origin();
            if self.selected.is_none() {
                self.list = None;
            }
            self.notice = Notice::ReadOnlyLocked;
            return BACK;
        }
        self.stage_review = Some(StageReview {
            plan,
            confirm_id: qa_id("decky-manage-stage-confirm").with(frame_nr),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        CANCEL
    }

    fn sync_wine_cellar_default(&mut self, f: &Frame<'_>, ctx: &egui::Context) {
        let Some(job) = self.wine_cellar_default.as_mut() else { return };
        // The trusted app snapshot changes with the original library scan,
        // including same-path rescans. No disk or native resolver in paint.
        let same_view = Some(job.scope) == WineCellarDefaultScope::current(f)
            && job.root == f.app.local.steam_root
            && job.libraries == f.app.local.libraries
            && self.catalog.as_ref().zip(self.selected).is_some_and(|(catalog, selected)| {
                catalog.wine_cellar_default_plugin(selected).is_some()
                    && job.plugin.resolve(catalog.entries(), &catalog.local) == Some(selected)
            });
        if !same_view {
            self.wine_cellar_default = None;
            return;
        }
        let now = Instant::now();
        job.reply.poll(now);
        if let Some(deadline) = job.reply.deadline() {
            ctx.request_repaint_after(deadline.saturating_duration_since(now));
        }
    }

    fn launch_wine_cellar_default(&mut self, f: &Frame<'_>, ctx: &egui::Context) {
        if ctx.current_pass_index() != 0 || ctx.will_discard()
            || self.wine_cellar_default.as_ref().is_some_and(|job| !job.reply.accepts_refresh())
        {
            return;
        }
        let Some((catalog, selected)) = self.catalog.as_ref().zip(self.selected) else { return };
        let Some(plugin) = catalog.wine_cellar_default_plugin(selected) else { return };
        let Some(identity) =
            controls::RefreshPlugin::capture(catalog.entries(), &catalog.local, selected)
        else { return };
        let Some(scope) = WineCellarDefaultScope::current(f) else { return };
        let root = f.app.local.steam_root.clone();
        let libraries = f.app.local.libraries.clone();

        // Read the already-published mount identity book at admission. This
        // is in memory only; the worker rechecks those exact identities on
        // disk rather than discovering a substitute at the original path.
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let original_libraries = if libraries.len() <= WINE_DEFAULT_MAX_LIBRARIES {
            libraries.iter().map(|path| local::odin_storage::scanned_library(path))
                .collect::<Result<Vec<_>, _>>().ok()
        } else {
            None
        };
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let original_libraries: Option<Vec<local::odin_storage::LibraryId>> = None;

        let reply = match original_libraries.and_then(|ids| {
            WINE_DEFAULT_WORKER.try_acquire().ok().map(|permit| (ids, permit))
        }) {
            Some((original_libraries, permit)) => {
                let until = Instant::now() + WINE_DEFAULT_TIMEOUT;
                let (tx, rx) = mpsc::sync_channel(1);
                let lease = Arc::new(());
                let worker_lease = Arc::downgrade(&lease);
                let plugin = plugin.clone();
                let worker_root = root.clone();
                let ctx = ctx.clone();
                let _worker = f.app._rt.spawn_blocking(move || {
                    // The permit stays with the worker after Back, timeout or
                    // view replacement. Never queue another scan behind it.
                    let _permit = permit;
                    let still_current = || {
                        worker_lease.strong_count() > 0
                            && Instant::now() < until
                            && client::preferences_revision() == scope.preferences_rev
                            && i18n::language() == scope.language
                    };
                    let result = plugin.wine_cellar_default_diagnostic(
                        &worker_root, &original_libraries, still_current,
                    );
                    if tx.send(result).is_ok() {
                        ctx.request_repaint();
                    }
                });
                WineCellarDefaultReply::Reading { until, rx, _lease: lease }
            }
            None => WineCellarDefaultReply::Unavailable,
        };

        self.wine_cellar_default = Some(WineCellarDefaultRead {
            scope, plugin: identity, root, libraries, reply,
        });
        ctx.request_repaint();
    }

    fn launch_catalog_refresh(
        &mut self, ctx: egui::Context, backend: StageBackend,
        inputs: impl FnOnce(&egui::Context) -> (tokio::runtime::Handle, Option<model::AppId>, Vec<String>),
    ) -> Option<Navigation> {
        if self.has_in_flight() || !self.is_open() || !backend.available() {
            return None;
        }
        self.retire_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.wine_cellar_default = None;
        self.update_dot=None;
        self.dot_catalog_read=None;
        self.dot_catalog_pending=self.dot_scope;
        self.detail_refresh = self.selected.take().map(|selected| DetailRefresh {
            plugin: self.catalog.as_ref().and_then(|c| {
                controls::RefreshPlugin::capture(c.entries(), &c.local, selected)
            }),
            stay_in_detail: true,
        });
        self.verified_entry = None;
        self.refresh_error = None;
        self.suppress = true;
        self.catalog = None;
        self.armada_tweaks_active = false;
        if self.detail_refresh.is_none() {
            self.list = None;
        }
        let (rt, active_app, saved_order) = inputs(&ctx);
        let target = self.upgrade_refresh_target.clone();
        let (tx, rx) = mpsc::channel();
        let task = rt.spawn(async move {
            let reply = backend.refresh_catalog(active_app, &saved_order, target.as_deref()).await
                .map(|(catalog, tweaks)| Reply::Read(catalog, tweaks));
            if tx.send(reply).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(Pending { task, rx, writing: false });
        Some(Navigation::Focus(BACK))
    }

    fn launch_refresh(&mut self, f: &mut Frame<'_>, ctx: egui::Context) -> Option<Navigation> {
        self.launch_catalog_refresh(ctx, StageBackend::Live, |ctx| {
            let active_app = active_app_for(f, ctx);
            (f.app._rt.handle().clone(), active_app, f.app.prefs.decky_plugin_order.clone())
        })
    }

    fn launch(&mut self, f: &mut Frame<'_>, ctx: egui::Context, choice: Choice, plan: Plan) {
        if self.has_in_flight() || !self.is_open() || !available() {
            return;
        }
        self.retire_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.selected = None;
        self.verified_entry = None;
        self.refresh_error = None;
        // A second A press from the confirmation frame must not activate
        // the newly focused Back button and abort the in-flight change.
        self.suppress = true;
        // An aborted read or a write must not republish old local metadata.
        self.catalog = None;
        self.review_parent = None;
        if self.moved_row.is_none() {
            self.list = None;
            self.catalog_opener = None;
        }
        let active_app = active_app_for(f, &ctx);
        let saved_order = f.app.prefs.decky_plugin_order.clone();
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let result = async {
                if !available() {
                    return Err(Failure::Session);
                }
                let lifecycle_name = plan.lifecycle_name().map(str::to_owned);
                let reload_name = plan.reload_name().map(str::to_owned);
                let outcome = plan.apply_confirmed().await?;
                let _ = handle_verified_enable_outcome(choice, lifecycle_name.as_deref(), &outcome);
                let state = match outcome {
                    Outcome::Verified(state) => state,
                    Outcome::ReadbackMismatch(receipt) => return Ok(Reply::ReadbackMismatch(receipt)),
                    Outcome::Unknown => return Ok(Reply::Unknown),
                    Outcome::Queued => return Ok(Reply::Queued),
                };
                if let Some(name) = reload_name {
                    let mut guard = lock_health_guard();
                    if guard.is_quarantined(&name) { return Ok(Reply::Unknown); }
                    guard.on_plugin_reload(&name);
                    drop(guard);
                    super::host::reset_verified_plugin_backoff(&name);
                }
                // Show only the freshly verified target, not stale privileged local data.
                if let Some(name) = lifecycle_name
                    && let Some(entry) = state.plugins().iter().find(|entry| entry.name == name)
                {
                    if tx.send(Ok(Reply::VerifiedEntry(entry.clone()))).is_err() {
                        return Err(Failure::Interrupted);
                    }
                    ctx.request_repaint();
                }
                // Reuse the existing Loader readback. Refresh local metadata only.
                let local = scan_local().await.unwrap_or_else(|_| Inventory {
                    unavailable: true,
                    ..Default::default()
                });
                let staging = scan_staging().await;
                let armada_tweaks_active = scan_armada_tweaks_active(active_app).await;
                Ok(Reply::Read(
                    Catalog::new(local, state, staging, &saved_order),
                    armada_tweaks_active,
                ))
            }
            .await;
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        self.pending = Some(Pending { task, rx, writing: true });
    }

    fn launch_stage_rollback_with_backend(
        &mut self,
        rt: &tokio::runtime::Handle,
        ctx: egui::Context,
        plugin_name: String,
        backend: StageBackend,
    ) {
        if self.has_in_flight() || !self.is_open() || !backend.available() {
            return;
        }
        if is_npu_protected(&plugin_name) {
            self.notice = Notice::ReadOnlyLocked;
            return;
        }
        self.begin_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.zip_picker = None;
        self.refresh_error = None;
        self.suppress = true;
        let (tx, rx) = mpsc::channel();
        let task = rt.spawn(async move {
            let _repaint = RepaintOnDrop(ctx.clone());
            let reply = if !backend.available() {
                StageReply::Prepared(Err(staging::StageError::PreconditionChanged))
            } else {
                let res = tokio::task::spawn_blocking(move || {
                    let lifecycle = backend
                        .rollback_lifecycle()
                        .ok_or(staging::StageError::PreconditionChanged)?;
                    lifecycle.preview_rollback(&plugin_name)
                });
                match tokio::time::timeout(STAGE_ROLLBACK_PREPARE_TIMEOUT, res).await {
                    Ok(Ok(result)) => StageReply::Prepared(result),
                    Err(_) => StageReply::Prepared(Err(staging::StageError::Io("verification timed out".into()))),
                    Ok(Err(_)) => StageReply::Prepared(Err(staging::StageError::PreconditionChanged)),
                }
            };
            let _ = tx.send(reply);
        });
        self.stage_pending = Some(StagePending {
            task,
            rx,
            writing: false,
            downloading: false,
        });
        // Panel::navigate takes the just-painted detail section before resetting
        // to the verification screen. Its later review must not replace this origin.
        self.uninstall_origin = None;
        self.uninstall_return_pending = true;
    }

    fn trigger_stage_rollback(
        &mut self,
        rt: &tokio::runtime::Handle,
        ctx: egui::Context,
        backend: StageBackend,
    ) -> Option<Navigation> {
        self.retire_detail_stage();
        let catalog = self.catalog.as_ref()?;
        let runtime_index = self.selected.and_then(Selection::runtime);
        match catalog.rollback_target(runtime_index) {
            Ok(plugin_name) => {
                self.launch_stage_rollback_with_backend(rt, ctx, plugin_name, backend);
                Some(Navigation::Focus(BACK))
            }
            Err(err) => {
                self.notice = notice_for_stage_error(&err);
                self.selected = None;
                self.list = None;
                Some(Navigation::Focus(BACK))
            }
        }
    }

    fn launch_stage_zip(
        &mut self, rt: &tokio::runtime::Handle, ctx: egui::Context,
        zip_path: PathBuf, mode: ZipPickerMode, backend: StageBackend,
    ) {
        if self.has_in_flight() || !self.is_open() || !backend.available() {
            return;
        }
        if let ZipPickerMode::Upgrade { plugin_name, .. } = &mode
            && is_npu_protected(plugin_name)
        {
            self.notice = Notice::ReadOnlyLocked;
            return;
        }
        self.review = None;
        self.stage_review = None;
        self.zip_picker = None;
        self.retire_store_preview_origin();
        self.store.close();
        self.store_direct_entry = false;
        self.refresh_error = None;
        self.suppress = true;
        let (tx, rx) = mpsc::channel();
        let task = rt.spawn(async move {
            let _repaint = RepaintOnDrop(ctx.clone());
            let reply = if !backend.available() {
                StageReply::Prepared(Err(staging::StageError::PreconditionChanged))
            } else {
                let res = tokio::task::spawn_blocking(move || {
                    let lifecycle = backend.zip_lifecycle(&zip_path)
                        .ok_or(staging::StageError::PreconditionChanged)?;
                    match mode {
                        ZipPickerMode::Install => lifecycle.preview_install_zip(&zip_path),
                        ZipPickerMode::Upgrade { plugin_name, expected_version } => {
                            let dir_name = lifecycle.find_plugin_dir(&plugin_name)?;
                            let plan = lifecycle.preview_upgrade_zip(&zip_path, &dir_name)?;
                            if !plan.preview().current.as_ref().is_some_and(|current| {
                                current.name == plugin_name && current.version == expected_version
                            }) {
                                return Err(staging::StageError::PreconditionChanged);
                            }
                            Ok(plan)
                        }
                    }
                });
                match tokio::time::timeout(STAGE_ZIP_PREPARE_TIMEOUT, res).await {
                    Ok(Ok(result)) => StageReply::Prepared(result),
                    Err(_) => StageReply::Prepared(Err(staging::StageError::Io("verification timed out".into()))),
                    Ok(Err(_)) => StageReply::Prepared(Err(staging::StageError::PreconditionChanged)),
                }
            };
            let _ = tx.send(reply);
        });
        self.stage_pending = Some(StagePending {
            task,
            rx,
            writing: false,
            downloading: false,
        });
    }

    fn launch_stage_store_entry(
        &mut self, f: &Frame<'_>, ctx: egui::Context, entry: staging::StorePluginEntry,
        checked_installed_version: Option<String>,
    ) {
        if self.has_in_flight() || !self.is_open() || !available() {
            return;
        }
        if is_npu_protected(&entry.name) {
            self.notice = Notice::ReadOnlyLocked;
            return;
        }
        self.retire_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.zip_picker = None;
        self.remember_store_preview_origin(&entry, checked_installed_version);
        self.store.close();
        self.store_direct_entry = false;
        self.refresh_error = None;
        self.suppress = true;
        let (tx, rx) = mpsc::channel();
        let task = f.app._rt.spawn(async move {
            let _repaint = RepaintOnDrop(ctx.clone());
            let reply = if !available() {
                StageReply::Prepared(Err(staging::StageError::PreconditionChanged))
            } else {
                let prep = async move {
                    let (dl_path, existing_dir) = tokio::task::spawn_blocking({
                        let name = entry.name.clone();
                        move || {
                            let lifecycle = staging::PluginLifecycle::default_local()
                                .ok_or(staging::StageError::PreconditionChanged)?;
                            let path = lifecycle.allocate_download_zip_path()?;
                            let existing = lifecycle.find_plugin_dir(&name).ok();
                            Ok::<_, staging::StageError>((path, existing))
                        }
                    })
                    .await
                    .map_err(|_| staging::StageError::PreconditionChanged)??;

                    if let Err(err) = staging::download_zip_bounded(&entry.download_url, &dl_path).await {
                        let _ = std::fs::remove_file(&dl_path);
                        return Err(err);
                    }

                    tokio::task::spawn_blocking(move || {
                        let lifecycle = staging::PluginLifecycle::default_local()
                            .ok_or(staging::StageError::PreconditionChanged)?;
                        let res = if let Some(dir_name) = existing_dir {
                            lifecycle.preview_upgrade_zip(&dl_path, &dir_name)
                        } else {
                            lifecycle.preview_install_zip(&dl_path)
                        };
                        let _ = std::fs::remove_file(&dl_path);
                        res
                    })
                    .await
                    .map_err(|_| staging::StageError::PreconditionChanged)?
                };
                match tokio::time::timeout(STAGE_STORE_DOWNLOAD_TIMEOUT, prep).await {
                    Ok(result) => StageReply::Prepared(result),
                    Err(_) => StageReply::Prepared(Err(staging::StageError::Io("verification timed out".into()))),
                }
            };
            let _ = tx.send(reply);
        });
        self.stage_pending = Some(StagePending {
            task,
            rx,
            writing: false,
            downloading: true,
        });
    }

    fn launch_stage_uninstall_with_backend(
        &mut self,
        rt: &tokio::runtime::Handle,
        ctx: egui::Context,
        plugin_name: String,
        backend: StageBackend,
    ) {
        if self.has_in_flight() || !self.is_open() || !backend.available() {
            return;
        }
        if is_npu_protected(&plugin_name) {
            self.notice = Notice::ReadOnlyLocked;
            return;
        }
        self.begin_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.zip_picker = None;
        self.retire_store_preview_origin();
        self.store.close();
        self.store_direct_entry = false;
        self.refresh_error = None;
        self.suppress = true;
        let (tx, rx) = mpsc::channel();
        let task = rt.spawn(async move {
            let _repaint = RepaintOnDrop(ctx.clone());
            let reply = if !backend.available() {
                StageReply::Prepared(Err(staging::StageError::PreconditionChanged))
            } else {
                let res = tokio::task::spawn_blocking(move || {
                    let lifecycle = backend
                        .uninstall_lifecycle()
                        .ok_or(staging::StageError::PreconditionChanged)?;
                    lifecycle.preview_uninstall(&plugin_name)
                });
                match tokio::time::timeout(STAGE_UNINSTALL_PREPARE_TIMEOUT, res).await {
                    Ok(Ok(result)) => StageReply::Prepared(result),
                    Err(_) => StageReply::Prepared(Err(staging::StageError::Io("verification timed out".into()))),
                    Ok(Err(_)) => StageReply::Prepared(Err(staging::StageError::PreconditionChanged)),
                }
            };
            let _ = tx.send(reply);
        });
        self.stage_pending = Some(StagePending {
            task,
            rx,
            writing: false,
            downloading: false,
        });
        // Panel::navigate takes the just-painted detail section before resetting
        // to the verification screen. Its later review must not replace this origin.
        self.uninstall_origin = None;
        self.uninstall_return_pending = true;
    }

    fn launch_stage_uninstall(&mut self, f: &Frame<'_>, ctx: egui::Context, plugin_name: String) {
        self.launch_stage_uninstall_with_backend(f.app._rt.handle(), ctx, plugin_name, StageBackend::Live);
    }

    fn launch_stage_commit(
        &mut self,
        ctx: egui::Context,
        owner: Option<u64>,
        plan: staging::StagedPlan,
        backend: StageBackend,
        inputs: impl FnOnce(&egui::Context) -> (tokio::runtime::Handle, Option<model::AppId>, Vec<String>),
    ) {
        if self.has_in_flight() || !self.is_open() || !backend.available() {
            return;
        }
        let (locked, refresh_target) = {
            let preview = plan.preview();
            (
                preview.touches_protected_package(),
                matches!(preview.operation, staging::Operation::Upgrade | staging::Operation::Rollback)
                    .then(|| preview.plugin_name.clone()),
            )
        };
        if locked {
            drop(plan);
            self.uninstall_return_pending = false;
            self.uninstall_origin = None;
            self.retire_store_preview_origin();
            self.notice = Notice::ReadOnlyLocked;
            return;
        }
        self.retire_detail_stage();
        self.review = None;
        self.stage_review = None;
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.retire_store_preview_origin();
        self.selected = None;
        self.refresh_error = None;
        self.readback_mismatch = None;
        self.verified_entry = None;
        self.stage_receipt = StageReceipt::default();
        // Manual rollback starts a new transaction too. Bind subsequent
        // read-only reconciliation to its own name, not an earlier upgrade.
        self.upgrade_refresh_target = refresh_target;
        self.suppress = true;
        self.catalog = None;
        self.list = None;
        self.catalog_opener = None;
        let (rt, active_app, saved_order) = inputs(&ctx);
        let (tx, rx) = mpsc::channel();
        let stage_view = Arc::new(AtomicBool::new(true));
        self.stage_view = Some(stage_view.clone());
        let task = rt.spawn(async move {
            let reply = if backend.uses_loader_lifecycle() {
                run_loader_backed_stage_commit(
                    backend,
                    plan,
                    owner,
                    active_app,
                    saved_order,
                    stage_view,
                )
                .await
            } else {
                #[cfg(test)]
                {
                    let (operation, upgrade_source) = {
                        let preview = plan.preview();
                        (
                            preview.operation,
                            preview.current.as_ref().map(|p| (p.name.clone(), p.version.clone())),
                        )
                    };
                    // Recheck the reviewed source independently of disk before publishing
                    // an upgrade. The reviewed action reloads code, so a newly disabled
                    // source cannot authorize it. A catalog is not backend health.
                    let source_matches = operation != staging::Operation::Upgrade
                        || if backend.available() && stage_view.load(Ordering::Acquire) {
                            if let Some((name, version)) = upgrade_source {
                                backend.inspect_upgrade_source().await.is_ok_and(|state| {
                                    state.lists_enabled_version(&name, &version)
                                })
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                    if !source_matches || !backend.available() || !stage_view.load(Ordering::Acquire) {
                        StageReply::PreconditionRejected
                    } else {
                        let lifecycle = plan.lifecycle();
                        // Never detach a blocking rename on timeout: retain its receipt so
                        // failed activation can be compensated without replaying any RPC.
                        let commit_backend = backend.clone();
                        let commit = tokio::task::spawn_blocking(move || commit_backend.commit(plan, owner));
                        match commit.await {
                            Ok(committed) => {
                                let (result, generation) = match committed {
                                    Ok((outcome, witness)) => (Ok(outcome), Some(witness)),
                                    Err(err) => (Err(err), None),
                                };
                                let mut reload_receipt = None;
                                let sync_error = if let Ok(outcome) = &result {
                                    if !backend.available() || !stage_view.load(Ordering::Acquire) {
                                        Some(Failure::Session)
                                    } else if operation != staging::Operation::Uninstall
                                        && (outcome.active.root || plugin_is_quarantined(&outcome.plugin_name))
                                    {
                                        Some(Failure::Rejected)
                                    } else if matches!(outcome.grants, staging::GrantInvalidation::Incomplete { .. }
                                        | staging::GrantInvalidation::DeferredNoOwner) {
                                        // Never start replacement code with unresolved old grants.
                                        Some(Failure::Rejected)
                                    } else {
                                        let sync = match operation {
                                            staging::Operation::Upgrade | staging::Operation::Rollback =>
                                                backend.reload(&lifecycle, outcome, generation, ||
                                                    backend.available() && stage_view.load(Ordering::Acquire),
                                                ).await.map(|receipt| reload_receipt = Some(receipt)),
                                            staging::Operation::Install | staging::Operation::Uninstall => {
                                                let op = if operation == staging::Operation::Install {
                                                    manage::PostCommitSync::Import
                                                } else {
                                                    manage::PostCommitSync::Uninstall
                                                };
                                                backend.sync_membership(op, outcome).await
                                            }
                                        };
                                        sync.err()
                                    }
                                } else { None };
                                if let (staging::Operation::Upgrade, Ok(outcome), Some(witness), Some(failure)) =
                                    (operation, &result, generation, sync_error)
                                {
                                    let receipt = outcome.clone();
                                    // Preserve disk-only compensation on errors. A timeout or an
                                    // ambiguous readback is not evidence of a dead backend.
                                    let restore_backend = backend.clone();
                                    let disk = tokio::task::spawn_blocking(move ||
                                        restore_backend.restore(&lifecycle, &receipt, witness, owner)
                                    ).await.ok().and_then(Result::ok).unwrap_or(staging::DiskRecovery::Unconfirmed);
                                    // Do not feed a failed candidate's Loader entry back into
                                    // the management page or picker. Refresh is an explicit new read.
                                    StageReply::UpgradeRecovery { disk, failure }
                                } else {
                                    let (catalog, armada_tweaks_active) = if stage_view.load(Ordering::Acquire)
                                        && backend.available()
                                        && !(operation == staging::Operation::Upgrade && result.is_err())
                                        && !(operation == staging::Operation::Rollback && sync_error.is_some())
                                    {
                                        backend.catalog(active_app, &saved_order).await
                                            .map(|(catalog, tweaks)| (Some(catalog), tweaks))
                                            .unwrap_or((None, false))
                                    } else {
                                        (None, false)
                                    };
                                    if let (Some(receipt), Ok(outcome), Some(witness)) =
                                        (reload_receipt, &result, generation)
                                    {
                                        // The list is an independent read after the accepted write.
                                        // Publish no catalog if versions or on-disk code/generation
                                        // disagree. Even agreement is not backend readiness.
                                        let matches = catalog.as_ref().is_some_and(|current| {
                                            current.confirms_upgrade_catalog(&outcome.plugin_name, true)
                                                && current.state.lists_enabled_version(&outcome.plugin_name, &outcome.active.version)
                                                && current.staging.as_ref()
                                                    .is_some_and(|state| witness.matches_published(state, outcome))
                                        });
                                        let verified = if matches && stage_view.load(Ordering::Acquire) {
                                            let expected = (*outcome).clone();
                                            tokio::task::spawn_blocking(move ||
                                                lifecycle.verify_published_reload(&expected, witness)
                                            ).await.is_ok_and(|result| result.is_ok())
                                        } else {
                                            false
                                        };
                                        if verified && stage_view.load(Ordering::Acquire) {
                                            StageReply::ReloadWritten { receipt, catalog, armada_tweaks_active }
                                        } else {
                                            // No extra Loader call or rollback on ambiguous readback.
                                            StageReply::Unknown
                                        }
                                    } else if reload_receipt.is_some() {
                                        StageReply::Unknown
                                    } else {
                                        StageReply::Committed { operation, result, sync_error, catalog, armada_tweaks_active }
                                    }
                                }
                            }
                            _ => StageReply::Unknown,
                        }
                    }
                }
                #[cfg(not(test))]
                {
                    StageReply::PreconditionRejected
                }
            };
            if tx.send(reply).is_ok() {
                ctx.request_repaint();
            }
        });
        self.stage_pending = Some(StagePending {
            task,
            rx,
            writing: true,
            downloading: false,
        });
    }

    fn collect_stage(&mut self, frame_nr: u64) -> Option<&'static str> {
        let Some(pending) = &self.stage_pending else {
            return None;
        };
        let preparing = !pending.writing;
        let reply = match pending.rx.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) if pending.writing => StageReply::Unknown,
            Err(TryRecvError::Disconnected) => {
                self.stage_pending = None;
                self.retire_store_preview_origin();
                if self.selected.is_none() {
                    self.list = None;
                }
                self.report_detail_stage_failure(Notice::StageFailed(StageFailure::Other));
                return Some(BACK);
            }
            Ok(reply) => reply,
        };
        self.stage_pending = None;
        self.stage_view = None;
        match reply {
            StageReply::PreconditionRejected => {
                // Pre-commit rejection performed zero disk, grant, or Loader writes.
                // Discard the stale catalog while allowing a clean manual Refresh.
                self.catalog = None;
                self.armada_tweaks_active = false;
                self.selected = None;
                self.list = None;
                self.refresh_error = None;
                self.stage_receipt = StageReceipt::default();
                self.upgrade_refresh_target = None;
                self.notice = Notice::StageFailed(StageFailure::PreconditionChanged);
                Some(BACK)
            }
            StageReply::LoaderPreDispatchFailed(failure) => {
                self.catalog = None;
                self.armada_tweaks_active = false;
                self.selected = None;
                self.list = None;
                self.refresh_error = None;
                self.stage_receipt = StageReceipt::default();
                self.upgrade_refresh_target = None;
                self.notice = Notice::Failed(failure);
                Some(BACK)
            }
            StageReply::LoaderLifecycleApplied {
                operation,
                plugin_name,
                grants,
                catalog,
                armada_tweaks_active,
            } => {
                self.catalog = catalog;
                self.armada_tweaks_active = armada_tweaks_active;
                self.selected = None;
                self.list = None;
                self.catalog_opener = None;
                self.refresh_error = None;
                self.upgrade_refresh_target = None;
                self.stage_receipt = StageReceipt { synced: true };
                if self.stage_receipt.clears_isolation(operation, &plugin_name) {
                    clear_verified_plugin_isolation(&plugin_name);
                }
                self.notice = Notice::StageApplied { operation, grants };
                Some(BACK)
            }
            // A successful import/version readback can precede main.py exiting.
            // It is not a health proof, a reason to roll back a normal upgrade, or
            // a ticket to clear crash quarantine/backoff or issue a second write.
            #[cfg(test)]
            StageReply::ReloadWritten {
                receipt: manage::ReloadWriteReceipt::ConfirmedBackendUnknown, catalog, armada_tweaks_active,
            } => {
                self.catalog = catalog;
                self.armada_tweaks_active = armada_tweaks_active;
                self.selected = None;
                self.list = None;
                self.catalog_opener = None;
                self.refresh_error = None;
                self.stage_receipt = StageReceipt::default();
                self.notice = Notice::ReloadWrittenHealthUnknown;
                Some(BACK)
            }
            #[cfg(test)]
            StageReply::UpgradeRecovery { disk, failure } => {
                self.catalog = None;
                self.armada_tweaks_active = false;
                self.selected = None;
                self.list = None;
                self.refresh_error = Some(failure);
                self.stage_receipt = StageReceipt::default();
                self.notice = Notice::UpgradeRecovery { disk };
                Some(BACK)
            }
            StageReply::Prepared(Ok(plan)) => Some(self.accept_staged_plan(plan, frame_nr)),
            StageReply::Prepared(Err(err)) => {
                let notice = notice_for_stage_error(&err);
                self.retire_store_preview_origin();
                if self.selected.is_none() {
                    self.list = None;
                }
                if preparing {
                    self.report_detail_stage_failure(notice);
                } else {
                    self.notice = notice;
                }
                Some(BACK)
            }
            StageReply::Committed {
                operation: staging::Operation::Rollback,
                result: Ok(outcome),
                sync_error,
                ..
            } => {
                // An explicit rollback writes the reviewed backup to disk.
                // Without the separate accepted reload receipt and corroborated
                // catalog, never publish the old inventory, clear isolation,
                // reverse the disk change, or replay Loader.
                self.catalog = None;
                self.armada_tweaks_active = false;
                self.selected = None;
                self.list = None;
                self.refresh_error = Some(sync_error.unwrap_or(Failure::Unavailable));
                self.stage_receipt = StageReceipt::default();
                self.upgrade_refresh_target = Some(outcome.plugin_name);
                self.notice = Notice::RollbackDiskOnly { grants: outcome.grants };
                Some(BACK)
            }
            StageReply::Committed {
                operation,
                result,
                sync_error,
                catalog,
                armada_tweaks_active,
            } => {
                self.catalog = catalog;
                self.armada_tweaks_active = armada_tweaks_active;
                self.selected = None;
                self.list = None;
                match result {
                    Ok(outcome) => {
                        // The on-disk transaction and live Loader sync are separate
                        // outcomes. Keep isolation and show the second error on failure.
                        self.refresh_error = sync_error;
                        self.stage_receipt = StageReceipt { synced: sync_error.is_none() };
                        if self.stage_receipt.clears_isolation(operation, &outcome.plugin_name) {
                            clear_verified_plugin_isolation(&outcome.plugin_name);
                        }
                        self.notice = Notice::StageApplied {
                            operation,
                            grants: outcome.grants,
                        };
                    }
                    Err(err) => {
                        self.notice = notice_for_stage_error(&err);
                    }
                }
                Some(BACK)
            }
            StageReply::Unknown => {
                self.catalog = None;
                self.armada_tweaks_active = false;
                self.selected = None;
                self.list = None;
                self.stage_receipt = StageReceipt::default();
                self.notice = Notice::Unknown;
                Some(BACK)
            }
        }
    }

    fn collect(&mut self) -> bool {
        let Some(pending) = &self.pending else { return false };
        let result = loop {
            match pending.rx.try_recv() {
                Ok(Ok(Reply::VerifiedEntry(entry))) => {
                    self.verified_entry = Some(entry);
                    self.readback_mismatch = None;
                    self.notice = Notice::Verified;
                }
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) if pending.writing => break Ok(Reply::Unknown),
                Err(TryRecvError::Disconnected) => break Err(Failure::Interrupted),
                Ok(result) => break result,
            }
        };
        let writing = pending.writing;
        let dot_scope=self.dot_catalog_pending.take();
        self.update_dot=None;
        self.dot_catalog_read=None;
        self.pending = None;
        self.verified_entry = None;
        if !writing && let Some(name) = self.upgrade_refresh_target.as_deref() {
            let disk_receipt = self.has_upgrade_disk_receipt();
            match result {
                Ok(Reply::Read(catalog, tweaks)) if catalog.confirms_upgrade_catalog(name, disk_receipt) => {
                    self.catalog = Some(catalog);
                    self.armada_tweaks_active = tweaks;
                    self.readback_mismatch = None;
                    self.refresh_error = None;
                    if !disk_receipt {
                        self.upgrade_refresh_target = None;
                        self.notice = Notice::Ready;
                    }
                }
                other => {
                    self.catalog = None;
                    self.armada_tweaks_active = false;
                    self.refresh_error = Some(other.err().unwrap_or(Failure::Unavailable));
                    if !disk_receipt {
                        self.notice = Notice::Unknown;
                    }
                }
            }
            // Reconciliation only publishes this catalog. Keep checking its
            // target on subsequent reads while a disk-only receipt is shown.
            return true;
        }
        self.notice = match result {
            Ok(Reply::VerifiedEntry(_)) => unreachable!("handled while the job is still active"),
            Ok(Reply::Read(catalog, armada_tweaks_active)) => {
                self.readback_mismatch = None;
                self.catalog = Some(catalog);
                self.armada_tweaks_active = armada_tweaks_active;
                if writing { Notice::Verified } else { Notice::Ready }
            }
            Ok(Reply::ReadbackMismatch(receipt)) => {
                self.readback_mismatch = Some(receipt);
                Notice::ReadbackMismatch
            }
            Ok(Reply::Unknown) => Notice::Unknown,
            Ok(Reply::Queued) => Notice::Queued,
            // A failed manual refresh tells us nothing about a previous write.
            Err(error) if !writing && matches!(
                self.notice,
                Notice::Unknown | Notice::Queued | Notice::ReadbackMismatch
                    | Notice::UpgradeRecovery { .. } | Notice::ReloadWrittenHealthUnknown
                    | Notice::RollbackDiskOnly { .. }
            ) => {
                self.refresh_error = Some(error);
                self.notice
            }
            Err(error) => Notice::Failed(error),
        };
        if !matches!(self.notice, Notice::Ready | Notice::Verified) {
            self.catalog = None;
        }
        if !writing&&self.catalog.as_ref().is_some_and(|c|c.complete()) {
            self.dot_catalog_read=dot_scope.filter(|scope|Some(*scope)==self.dot_scope)
                .map(|scope|(scope,Instant::now()));
        }
        true
    }

    fn prepare_frame(
        &mut self,
        owner: Option<u64>,
        focused: bool,
        active: bool,
        is_available: bool,
    ) -> FrameAction {
        let previous_owner = self.grants.owner;
        if self.grants.sync_owner(owner) {
            super::inventory::Plugin::sync_wine_cellar_selection_owner(owner);
            self.catalog_search.clear();
            self.store.search.clear();
            self.store.invalidate_projection();
            self.store.reset_window();
            self.store.last_checked_update = None;
            self.store_return = None;
            // A staged plan is deliberately reviewed before the write and grant
            // invalidation. Never let a new account confirm an old ZIP preview.
            // Retire a published worker just like blur, even on an inactive
            // frame: it may compensate its own disk transaction but may not
            // dispatch a new reload or publish a result into the new view.
            if previous_owner.is_some() && (self.stage_review.is_some() || self.zip_picker.is_some()
                || self.stage_pending.is_some() || self.detail_refresh.is_some())
            {
                self.blur();
                return FrameAction::FocusBack;
            }
            if self.grants.open {
                self.suppress = true;
                if owner.is_none() {
                    self.grants.open = false;
                    self.list = None;
                }
                return FrameAction::FocusBack;
            }
        }
        if !focused {
            self.blur();
            return FrameAction::Blur;
        }
        if !is_available {
            self.blur();
            return FrameAction::Unavailable;
        }
        if !active {
            // Protected inactive frame after inner Back (protect_decky): ignore input
            // without blurring or discarding restored focus and cached state.
            return FrameAction::Protected;
        }
        FrameAction::Proceed
    }

    fn has_unconfirmed_stage(&self) -> bool {
        self.stage_pending.as_ref().is_some_and(|job| !job.writing)
    }

    fn main_input_blocked(&mut self, protected: bool, frame: u64, first_pass: bool) -> bool {
        // An inactive or discarded pass must not spend the input fence.
        if !protected && first_pass && std::mem::take(&mut self.suppress) {
            self.main_blocked_frame = Some(frame);
        }
        protected || !first_pass || self.main_blocked_frame == Some(frame)
    }

    fn management_header_title(&self) -> String {
        if let (Some(catalog), Some(selected)) = (&self.catalog, self.selected)
            && let Some(name) = selected_plugin_name(catalog, selected)
            && super::inventory::displayable(&name)
        {
            return name;
        }
        if let Some(refresh) = self.detail_refresh.as_ref().filter(|r| r.stay_in_detail)
            && let Some(plugin) = &refresh.plugin
        {
            return plugin.name().to_owned();
        }
        t!("Manage plugins").to_owned()
    }

    fn management_aurora_back_label(&self) -> &'static str {
        if self.selected.is_some() || self.detail_refresh.as_ref().is_some_and(|r| r.stay_in_detail) {
            t!("Manage plugins")
        } else {
            t!("Back to plugins")
        }
    }

    fn show_unconfirmed_stage(
        &mut self, rows: &mut DrawerRows<'_>, ctx: &egui::Context, protected: bool,
    ) -> Option<Navigation> {
        let first_active_pass = !protected && ctx.current_pass_index() == 0;
        let blocked = !first_active_pass || std::mem::take(&mut self.suppress);
        let title = self.management_header_title();
        let aurora_back = self.management_aurora_back_label();
        let (back_clicked, collected) = with_mgmt_header(
            rows,
            "decky-mgmt-stage-verify",
            &title,
            aurora_back,
            &[],
            |body, back, _| {
                // A prepared reply can arrive in the very frame the user activates
                // the visible Back row. Route that input before consuming the reply;
                // Panel::navigate then retires the preview through Management::back.
                if back && !blocked {
                    return (true, None);
                }
                if first_active_pass && let Some(target) = self.collect_stage(ctx.cumulative_frame_nr()) {
                    return (false, Some(target));
                }
                if let Some(job) = &self.stage_pending {
                    if !first_active_pass {
                        // If a worker completion wakeup arrived during a protected frame
                        // or secondary pass, schedule an immediate active follow-up frame.
                        ctx.request_repaint();
                    } else {
                        // Keep polling boundedly so coalesced wakeups can never stall
                        // on the verification screen before opening the review dialog.
                        ctx.request_repaint_after(STAGE_VERIFY_POLL_REPAINT);
                    }
                    mgmt_status_card(
                        body,
                        if job.downloading {
                            t!("Downloading and verifying plugin package…")
                        } else {
                            t!("Verifying staged plugin package…")
                        },
                        SpPalette::BLUE_8,
                    );
                }
                (false, None)
            },
        );
        if back_clicked {
            return Some(Navigation::Back);
        }
        if let Some(target) = collected {
            self.suppress = true;
            // Always schedule the next frame so the newly populated confirmation
            // review (or failure notice) paints immediately instead of stalling
            // on the verification screen until the next user input event.
            ctx.request_repaint();
            if self.uninstall_origin.is_some() && self.stage_review.is_none() {
                // Preparation failed or was rejected: return to the witnessed
                // origin, not a reset detail frame or the next plugin.
                self.detail_stage_restore_on_back = self.uninstall_origin_current()
                    && self.detail_stage_message().is_some();
                return Some(Navigation::Back);
            }
            return Some(Navigation::Focus(target));
        }
        None
    }

    // The management page owns the route; only its live callers choose Live.
    // Offline coverage substitutes the isolated backend, not the row decisions.
    fn show_stage_review(
        &mut self,
        rows: &mut DrawerRows<'_>,
        ctx: egui::Context,
        owner: Option<u64>,
        protected: bool,
        backend: StageBackend,
        inputs: impl FnOnce(&egui::Context) -> (tokio::runtime::Handle, Option<model::AppId>, Vec<String>),
    ) -> Option<Navigation> {
        if !self.uninstall_origin_current() {
            // Do not repaint the old destructive confirmation as a new row.
            return (!protected).then_some(Navigation::Back);
        }
        let outcome = self.stage_review.as_mut()?.show(rows);
        if protected {
            return None;
        }
        match outcome {
            controls::Decision::Wait => None,
            controls::Decision::Cancel => {
                self.retire_detail_stage();
                self.suppress = true;
                if self.uninstall_origin.is_some()
                    || self.store_return.is_some()
                    || (self.selected.is_none() && self.list.is_some())
                {
                    // Visible Cancel and B share the same one-shot origin.
                    Some(Navigation::Back)
                } else {
                    self.stage_review = None;
                    self.uninstall_return_pending = false;
                    Some(Navigation::Focus(BACK))
                }
            }
            controls::Decision::Confirm => {
                let review = self.stage_review.take()?;
                self.launch_stage_commit(ctx, owner, review.plan, backend, inputs);
                Some(Navigation::Focus(BACK))
            }
        }
    }

    fn show_stage_zip_picker(
        &mut self,
        rows: &mut DrawerRows<'_>,
        ctx: egui::Context,
        protected: bool,
        backend: StageBackend,
        rt: &tokio::runtime::Handle,
    ) -> Option<Navigation> {
        if !self.uninstall_origin_current() {
            return (!protected).then_some(Navigation::Back);
        }
        let blocked = protected || std::mem::take(&mut self.suppress) || ctx.current_pass_index() != 0;
        let mut next_dir: Option<PathBuf> = None;
        let mut picked: Option<(PathBuf, ZipPickerMode)> = None;
        let back_clicked = with_mgmt_header(
            rows,
            "decky-mgmt-zip-picker",
            t!("Select plugin ZIP package"),
            t!("Cancel"),
            &[],
            |body, back, _| {
                if back && !blocked {
                    return true;
                }
                if !mgmt_is_steam(body) {
                    mgmt_heading(body, t!("Select plugin ZIP package"));
                }
                if let Some(picker) = &self.zip_picker {
                    if let ZipPickerMode::Upgrade { plugin_name, .. } = &picker.mode {
                        mgmt_note(body, plugin_name);
                    }
                    mgmt_status_card(body, &picker.current_dir.display().to_string(), SpPalette::GREYNEUTRAL_11);
                    if let Some(qa_root) = &picker.qa_root {
                        if picker.current_dir != *qa_root
                            && mgmt_button(
                                body,
                                qa_id("decky-zip-picker-root-qa"),
                                icons::FOLDER,
                                "agy-qa-p09b",
                                &qa_root.display().to_string(),
                                false,
                            )
                            && !blocked
                        {
                            next_dir = Some(qa_root.clone());
                        }
                        if picker.current_dir != picker.home_root
                            && mgmt_button(
                                body,
                                qa_id("decky-zip-picker-root-home"),
                                icons::FOLDER,
                                t!("Home folder"),
                                "~",
                                false,
                            )
                            && !blocked
                        {
                            next_dir = Some(picker.home_root.clone());
                        }
                    }
                    let active_root = picker.active_root();
                    if picker.current_dir != active_root
                        && let Some(parent) = picker.current_dir.parent()
                        && parent.starts_with(active_root)
                        && mgmt_button(body, qa_id("decky-zip-picker-up"), icons::ARROW_LEFT, "..", "", false)
                        && !blocked
                    {
                        next_dir = Some(parent.to_path_buf());
                    }
                    if picker.entries.is_empty() {
                        mgmt_note(body, t!("No items here"));
                        mgmt_note(body, t!("Choose a different local folder and a matching file extension"));
                    } else {
                        for (idx, entry) in picker.entries.iter().enumerate() {
                            let icon = if entry.is_dir { icons::FOLDER } else { icons::PACKAGE };
                            if mgmt_button(body, qa_id("decky-zip-picker-entry").with(idx), icon, &entry.name, "", false)
                                && !blocked
                            {
                                if entry.is_dir {
                                    next_dir = Some(entry.path.clone());
                                } else if let Some(selection) = picker.select_file(entry) {
                                    picked = Some(selection);
                                }
                            }
                        }
                    }
                }
                false
            },
        );
        if back_clicked {
            return Some(Navigation::Back);
        }
        if let Some(dir) = next_dir
            && let Some(picker) = &mut self.zip_picker
        {
            picker.navigate_to(dir);
            self.uninstall_return_pending = false;
            self.suppress = true;
            ctx.request_repaint();
            return Some(Navigation::Focus(BACK));
        }
        if let Some((zip_path, mode)) = picked {
            self.uninstall_return_pending = false;
            self.launch_stage_zip(rt, ctx, zip_path, mode, backend);
            return Some(Navigation::Focus(BACK));
        }
        None
    }

    fn select_management_item(&mut self, selected: Selection) -> Navigation {
        self.retire_detail_stage();
        self.uninstall_return_pending = false;
        self.uninstall_origin = None;
        self.wine_cellar_default = None;
        if matches!(self.notice, Notice::QuarantineCleared | Notice::QuarantineReviewChanged) {
            self.notice = Notice::Ready;
        }
        self.catalog_opener = self.catalog.as_ref().and_then(|catalog| {
            CatalogOpener::capture(catalog, selected, &self.catalog_search.filter())
        });
        self.selected = Some(selected);
        self.suppress = true;
        Navigation::Focus(BACK)
    }

    fn open_upgrade_picker(
        &mut self, open: impl FnOnce(ZipPickerMode) -> Option<ZipPicker>,
    ) -> Option<Navigation> {
        self.begin_detail_stage();
        let catalog = self.catalog.as_ref()?;
        let runtime_index = self.selected.and_then(Selection::runtime);
        match catalog.update_target(runtime_index) {
            Ok((plugin_name, expected_version)) => {
                if let Some(picker) = open(ZipPickerMode::Upgrade { plugin_name, expected_version }) {
                    self.zip_picker = Some(picker);
                    self.uninstall_origin = None;
                    self.uninstall_return_pending = true;
                    self.suppress = true;
                } else {
                    self.report_detail_stage_failure(Notice::StageFailed(StageFailure::Other));
                }
            }
            Err(err) => {
                self.retire_detail_stage();
                self.notice = notice_for_stage_error(&err);
                self.selected = None;
                self.list = None;
            }
        }
        Some(Navigation::Focus(BACK))
    }

    pub(super) fn show(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>) -> Option<Navigation> {
        if !self.is_open() {
            return None;
        }
        let ctx = rows.ui.ctx().clone();
        self.sync_update_dot_scope(UpdateDotScope::current(f));
        let nav = self.show_inner(rows, f);
        // Requests, catalog replacement, failures, and all mutations retire
        // the receipt even if the previous row geometry remains visible.
        if self.stage_pending.is_some()||self.pending.as_ref().is_some_and(|p|p.writing){
            self.dot_catalog_read=None;
            self.dot_catalog_pending=None;
            self.store.dot_checked=None;
        }
        if !self.dot_unblocked(){
            if self.update_dot.take().is_some(){ctx.request_repaint();}
        }
        self.publish_qa_telemetry(&ctx);
        nav
    }

    fn show_inner(&mut self, rows: &mut DrawerRows<'_>, f: &mut Frame<'_>) -> Option<Navigation> {
        let ctx = rows.ui.ctx().clone();
        let owner = owner_for(f);
        let retired_preview = self.sync_detail_stage_scope(owner.map(|owner| DetailStageScope {
            owner, login: f.app.state.launch_epoch,
        }));
        let frame = self.prepare_frame(owner, window_focused(rows.ui), rows.active, owner.is_some() && available());
        if retired_preview && matches!(frame, FrameAction::Proceed | FrameAction::Protected) {
            return Some(Navigation::Focus(BACK));
        }
        if self.detail_stage_error.as_ref().is_some_and(|error| !self.detail_stage_origin_current(&error.origin)) {
            self.retire_detail_stage();
        }
        // A protected frame follows an inner Back (Quick Access sets
        // protect_decky so a same-batch A cannot activate a row). Keep drawing
        // the restored page with `rows.active == false` so the focus engine
        // still sees the restored item; otherwise it would reset focus before
        // the next active frame. No input, navigation or task launch is allowed.
        let protected = matches!(frame, FrameAction::Protected);
        match frame {
            FrameAction::FocusBack => return Some(Navigation::Focus(BACK)),
            FrameAction::Blur => {
                rows.focus.current = Some(qa_id(BACK));
                let active = rows.active;
                rows.active = false;
                let _ = with_mgmt_header(
                    rows,
                    "decky-mgmt-blur",
                    t!("Manage plugins"),
                    t!("Back to plugins"),
                    &[],
                    |_, _, _| {},
                );
                rows.active = active;
                return None;
            }
            FrameAction::Unavailable => {
                let active = rows.active;
                // blur retired selected/review/catalog. A previous row's
                // controller focus does not belong to this replacement page.
                if rows.focus.current != Some(qa_id(BACK)) {
                    rows.focus.current = Some(qa_id(BACK));
                    rows.focus.by_pointer = false;
                    rows.active = false;
                }
                let back = with_mgmt_header(
                    rows,
                    "decky-mgmt-unavail",
                    t!("Manage plugins"),
                    t!("Back to plugins"),
                    &[],
                    |body, back, _| {
                        if back {
                            return true;
                        }
                        mgmt_status_card(
                            body,
                            t!("Plugin management is unavailable in this session."),
                            SpPalette::GREYNEUTRAL_11,
                        );
                        false
                    },
                );
                rows.active = active;
                return back.then_some(Navigation::Back);
            }
            FrameAction::Protected | FrameAction::Proceed => {}
        }
        if self.has_unconfirmed_stage() {
            return self.show_unconfirmed_stage(rows, &ctx, protected);
        }
        if !protected {
            self.store.observe_checked_update_focus(rows.focus.current);
            if !self.store.open && self.catalog.is_some() && self.store.updates_checked
                && self.store.last_checked_update.is_some()
                && self.store.entries.is_none() && !self.store.failed && self.store.pending.is_none()
            {
                self.store.launch_fetch(f, ctx.clone());
            }
            let loader_done = self.collect();
            let stage_focus = self.collect_stage(ctx.cumulative_frame_nr());
            let grants_done = self.grants.collect(owner);
            let store_done = self.store.collect();
            if store_done {
                self.publish_update_dot(Instant::now());
            }
            if let Some(target) = stage_focus {
                self.suppress = true;
                ctx.request_repaint();
                return Some(Navigation::Focus(target));
            }
            if loader_done || grants_done || store_done {
                self.suppress = true;
                let mut focus = if grants_done && self.grants.open {
                    Some(qa_id(BACK))
                } else if loader_done && !self.store.open && !self.grants.open {
                    Some(controls::list_refresh_id())
                } else {
                    None
                };
                if loader_done && let Some(identity) = self.moved_row.take() {
                    let target = if self.notice == Notice::Verified {
                        self.moved_catalog_target(Some(&identity))
                    } else { controls::list_refresh_id() };
                    self.refresh_catalog_return = Some(target);
                    self.selected = None;
                    ctx.request_repaint();
                    return Some(Navigation::Back);
                }
                if loader_done && let Some(refresh) = self.detail_refresh.take() {
                    match self.settle_detail_refresh(refresh) {
                        DetailRefreshLanding::Detail(_) => {
                            focus = Some(controls::detail_refresh_id());
                        }
                        DetailRefreshLanding::Catalog(_) => {
                            // The owner of SectionState restores the saved list
                            // on this transition, with no newly activated row.
                            ctx.request_repaint();
                            return Some(Navigation::Back);
                        }
                    }
                }
                if store_done && self.store.open {
                    let installed = installed_plugin_versions(self.catalog.as_ref());
                    let updates = self.store.entries.as_deref()
                        .map(|entries| store_update_candidates(&installed, entries))
                        .unwrap_or_default();
                    focus = Some(self.store.focus_after_fetch(&updates));
                } else if (store_done || loader_done) && self.store.updates_checked
                    && self.store.last_checked_update.is_some()
                {
                    focus = self.store.checked_update_focus_after_progress(self.catalog.as_ref());
                }
                if let Some(id) = focus {
                    rows.focus.redirect_direction(id);
                }
                ctx.request_repaint();
            }
        } else if self.has_in_flight() || self.grants.pending.is_some() || self.store.pending.is_some() {
            // Preserve worker completion wakeups that arrive on a protected frame.
            ctx.request_repaint();
        }
        if self.grants.open {
            if !protected
                && self.grants.notice == GrantNotice::Start
                && self.grants.pending.is_none()
                && let Some(owner) = owner
            {
                self.grants.launch_list(f, ctx.clone(), owner);
            }
            if let Some(review) = &mut self.grants.review {
                let outcome = review.show(rows, self.catalog.as_ref());
                if protected {
                    return None;
                }
                return match outcome {
                    controls::Decision::Wait => None,
                    controls::Decision::Cancel => Some(Navigation::Back),
                    controls::Decision::Confirm => {
                        let review = self.grants.review.take()?;
                        self.grants.saved_list = None;
                        self.suppress = true;
                        if let Some(owner) = owner {
                            self.grants.launch_revoke(f, ctx, owner, review.entry.id);
                        } else {
                            self.grants.open = false;
                            self.list = None;
                        }
                        Some(Navigation::Focus(BACK))
                    }
                };
            }
            if !protected
                && self.grants.pending.is_none()
                && let Some(id) = self.grants.take_restored_focus()
            {
                rows.focus.current = Some(id);
            }
            let blocked = protected || std::mem::take(&mut self.suppress) || ctx.current_pass_index() != 0;
            enum GrantsOutcome {
                Back,
                Intent(controls::GrantIntent),
                None,
            }
            let outcome = with_mgmt_header(
                rows,
                "decky-mgmt-grants",
                t!("Saved permissions"),
                t!("Manage plugins"),
                &[],
                |body, back, _| {
                    if back && !blocked {
                        return GrantsOutcome::Back;
                    }
                    if let Some(job) = &self.grants.pending {
                        mgmt_status_card(
                            body,
                            if job.writing {
                                t!("Revoking saved permission…")
                            } else {
                                t!("Checking saved permissions…")
                            },
                            SpPalette::BLUE_8,
                        );
                        return GrantsOutcome::None;
                    }
                    match controls::grants_list(
                        body,
                        self.grants.notice,
                        self.grants.refresh_error,
                        self.grants.entries.as_deref(),
                    ) {
                        Some(intent) if !blocked => GrantsOutcome::Intent(intent),
                        _ => GrantsOutcome::None,
                    }
                },
            );
            return match outcome {
                GrantsOutcome::Back => Some(Navigation::Back),
                GrantsOutcome::None => None,
                GrantsOutcome::Intent(controls::GrantIntent::Refresh) => {
                    if let Some(owner) = owner {
                        self.grants.launch_list(f, ctx, owner);
                    }
                    self.suppress = true;
                    Some(Navigation::Focus(BACK))
                }
                GrantsOutcome::Intent(controls::GrantIntent::Review(index)) => {
                    let entry = self.grants.entries.as_ref()?.get(index)?.clone();
                    self.grants.review = Some(GrantReview {
                        entry,
                        confirm_id: qa_id("decky-manage-grant-confirm").with(ctx.cumulative_frame_nr()),
                        until: Instant::now() + REVIEW_LIMIT,
                        shown_at: None,
                    });
                    Some(Navigation::Focus(CANCEL))
                }
            };
        }
        if !protected && self.notice == Notice::Start && !self.has_in_flight() {
            let _ = self.launch_refresh(f, ctx.clone());
        }
        if self.stage_review.is_some() {
            return self.show_stage_review(rows, ctx, owner, protected, StageBackend::Live, |ctx| {
                let active_app = active_app_for(f, ctx);
                (f.app._rt.handle().clone(), active_app, f.app.prefs.decky_plugin_order.clone())
            });
        }
        if self.review.is_some() && !self.review_origin_current() {
            if protected { return None; }
            // The selected ordinal no longer denotes the manifest whose
            // operation was reviewed. Retire the plan, never repaint its
            // confirmation as a different plugin and accept the old press.
            self.suppress = true;
            return Some(Navigation::Back);
        }
        if let Some(review) = &mut self.review {
            let outcome = review.show(rows, self.catalog.as_ref(), self.selected.and_then(Selection::runtime));
            if protected {
                return None;
            }
            return match outcome {
                controls::Decision::Wait => None,
                controls::Decision::Cancel => {
                    if let PendingChange::ClearQuarantine(ticket) = &review.plan
                        && self.catalog.as_ref().is_none_or(|c| !ticket.current(c))
                    {
                        self.notice = Notice::QuarantineReviewChanged;
                    }
                    // B and the visible Cancel use the same saved origin.
                    self.suppress = true;
                    Some(Navigation::Back)
                }
                controls::Decision::Confirm => {
                    let review = self.review.take()?;
                    self.review_parent = None;
                    if matches!(review.choice, Choice::Plugin(manage::Action::Hide | manage::Action::Show)) {
                        self.moved_row = self.selected.and_then(|selected| self.catalog.as_ref()
                            .and_then(|c| controls::RefreshPlugin::capture(c.entries(), &c.local, selected)));
                    }
                    match review.plan {
                        PendingChange::ClearQuarantine(ticket) => {
                            let navigation = self.confirm_clear_quarantine(ticket);
                            ctx.request_repaint();
                            return Some(navigation);
                        }
                        PendingChange::Loader(plan) => {
                            self.launch(f, ctx, review.choice, plan);
                        }
                        PendingChange::AuroraOrder { expected, next } => {
                            let navigation = self.confirm_local_order(review.choice, expected, next,
                                &mut f.app.prefs.decky_plugin_order);
                            ctx.request_repaint();
                            return Some(navigation);
                        }
                    }
                    Some(Navigation::Focus(BACK))
                }
            };
        }
        if self.zip_picker.is_some() {
            return self.show_stage_zip_picker(rows, ctx, protected, StageBackend::Live, f.app._rt.handle());
        }
        if self.store.open {
            if !protected
                && self.store.entries.is_none()
                && !self.store.failed
                && self.store.pending.is_none()
            {
                self.store.launch_fetch(f, ctx.clone());
            }
            let blocked = self.main_input_blocked(protected, ctx.cumulative_frame_nr(), ctx.current_pass_index() == 0);
            let store_loading = self.store.pending.is_some();
            let store_actions = [super::SteamHeaderAction {
                id: store_refresh_id(),
                glyph: icons::REFRESH,
                tooltip: t!("Refresh"),
                dimmed: store_loading,
                warning_dot: false,
            }];
            enum StoreOutcome {
                Back,
                Refresh,
                Filter(bool),
                SearchChanged,
                Page { page: usize, pages: usize, forward: bool },
                Choose(staging::StorePluginEntry),
                None,
            }
            let mut focused_row = None;
            let store_active = rows.active;
            if blocked {
                rows.active = false;
            }
            let outcome = with_mgmt_header(
                rows,
                "decky-mgmt-store",
                if store_loading { t!("Loading Decky Store catalog…") } else { t!("Decky Store") },
                t!("Manage plugins"),
                &store_actions,
                |body, back, header_action| {
                    if back && !blocked {
                        return StoreOutcome::Back;
                    }
                    let header_refresh = header_action == Some(0) && !store_loading && !blocked;
                    let steam = mgmt_is_steam(body);
                    if !steam {
                        mgmt_heading(body, t!("Decky Store"));
                    }
                    let inline_refresh = !steam
                        && mgmt_button(
                            body,
                            store_refresh_id(),
                            icons::REFRESH,
                            t!("Refresh"),
                            if store_loading { t!("Checking…") } else { "" },
                            false,
                        )
                        && !store_loading && !blocked;
                    let refresh = header_refresh || inline_refresh;
                    if store_loading && self.store.entries.is_none() {
                        mgmt_status_card(body, t!("Loading Decky Store catalog…"), SpPalette::BLUE_8);
                        return StoreOutcome::None;
                    }
                    if self.store.failed {
                        mgmt_status_card(
                            body,
                            t!("Could not load Decky Store catalog. Refresh to try again."),
                            SpPalette::DESTRUCTIVE_RED,
                        );
                        return if refresh { StoreOutcome::Refresh } else { StoreOutcome::None };
                    }
                    let installed_versions = installed_plugin_versions(self.catalog.as_ref());
                    let available_updates = self.store.current_updates(&installed_versions).unwrap_or_default();
                    let body_active = body.active;
                    body.active &= !store_loading && !refresh;
                    let edited = self.store.search.show(body, qa_id("decky-store-search"));
                    let result_blocked = self.store.result_input_blocked(
                        ctx.cumulative_frame_nr(), ctx.current_pass_index() == 0, body.active && !edited);
                    body.active &= !result_blocked;
                    let filter_change = mgmt_store_filter_bar(body, self.store.updates_only_filter);
                    body.active &= filter_change.is_none();
                    let updates_only = filter_change.unwrap_or(self.store.updates_only_filter);
                    let search = self.store.search.filter();
                    if edited || filter_change.is_some() { self.store.reset_window(); }
                    let window = self.store.window_for(&search, updates_only, &available_updates);
                    // Apply this dynamic Id only on a paint of the destination window.
                    // The page-change suppression still fences A/touch for that paint.
                    if store_active && !protected && !store_loading && !refresh
                        && ctx.current_pass_index() == 0
                        && let Some(window) = &window
                        && let Some(id) = self.store.take_page_focus(window)
                    {
                        body.focus.redirect_direction(id);
                    }
                    if let (Some(entries), Some(window)) = (&self.store.entries, window) {
                        if entries.is_empty() {
                            mgmt_note(body, t!("No plugins available in Decky Store."));
                        } else {
                            let pages = window.pages();
                            if pages > 1 || !search.is_empty() || updates_only {
                                mgmt_note(body, &t!("Searched {count} fetched plugins", count = entries.len()));
                                mgmt_note(body, &t!("Page {page} of {pages}", page = window.page + 1, pages = pages));
                            }
                            if window.page > 0 && mgmt_button(body, store_page_id(window.page, false),
                                icons::ARROW_LEFT, t!("Previous page"), "", false) && body.active
                            {
                                return StoreOutcome::Page { page: window.page - 1, pages, forward: false };
                            }
                            if window.page + 1 < pages && mgmt_button(body, store_page_id(window.page, true),
                                icons::ARROW_RIGHT, t!("Next page"), "", false) && body.active
                            {
                                return StoreOutcome::Page { page: window.page + 1, pages, forward: true };
                            }
                            // The finite search scans the entire source, but
                            // only this bounded page registers action rows.
                            for selected in &window.rows {
                                let Some(entry) = entries.get(selected.index) else { continue; };
                                let update = store_update(&available_updates, entry);
                                let detail = store_row_detail(entry, update, &installed_versions, selected.unique_name);
                                let row = StoreIdentity::row_id(entry);
                                if selected.unique {
                                    if mgmt_button(body, row, icons::DOWNLOAD, &entry.name, &detail, false)
                                        && body.active
                                    {
                                        return StoreOutcome::Choose(entry.clone());
                                    }
                                    if body.active && body.focus.current == Some(row) {
                                        focused_row = Some(StoreIdentity::from_entry(entry));
                                    }
                                } else {
                                    // Two identical action IDs cannot be assigned separate hit targets.
                                    mgmt_note(body, &entry.name);
                                    mgmt_note(body, &detail);
                                }
                                if !entry.description.is_empty() {
                                    mgmt_store_description(body, &entry.description);
                                }
                            }
                            if window.matched == 0 {
                                mgmt_note(body, if updates_only
                                    && self.catalog.as_ref().is_none_or(|catalog| {
                                        !catalog.complete()
                                            || store_has_unverified_installations(catalog, entries, &installed_versions)
                                    })
                                {
                                    t!("Unknown")
                                } else {
                                    // The empty filtered result is not a receipt that every
                                    // installed artifact has an authoritative current version.
                                    t!("No results")
                                });
                            }
                        }
                    }
                    body.active = body_active;
                    if refresh {
                        StoreOutcome::Refresh
                    } else if let Some(value) = filter_change {
                        StoreOutcome::Filter(value)
                    } else if edited {
                        StoreOutcome::SearchChanged
                    } else {
                        StoreOutcome::None
                    }
                },
            );
            rows.active = store_active;
            if let Some(target) = focused_row {
                self.store.last_row = Some(target);
            }
            return match outcome {
                StoreOutcome::Back => Some(Navigation::Back),
                StoreOutcome::Refresh => {
                    self.store.launch_fetch(f, ctx);
                    self.suppress = true;
                    None
                }
                StoreOutcome::Filter(value) => {
                    self.store.updates_only_filter = value;
                    self.store.reset_window();
                    self.suppress = true;
                    rows.ui.ctx().request_repaint();
                    None
                }
                StoreOutcome::SearchChanged => {
                    self.store.reset_window();
                    self.store.result_fence_pending = true;
                    rows.ui.ctx().request_repaint();
                    None
                }
                StoreOutcome::Page { page, pages, forward } => {
                    self.store.window_page = page;
                    self.store.window_cache = None;
                    self.store.last_row = None;
                    self.suppress = true;
                    rows.ui.ctx().request_repaint();
                    // The next paint owns a new page-specific navigation ID;
                    // no old A/touch can activate an artifact on that page.
                    let next = if forward { page + 1 < pages } else { page == 0 };
                    self.store.page_focus = Some((page, next));
                    None
                }
                StoreOutcome::Choose(entry) => {
                    self.launch_stage_store_entry(f, ctx, entry, None);
                    Some(Navigation::Focus(BACK))
                }
                StoreOutcome::None => None,
            };
        }
        let blocked = self.main_input_blocked(protected, ctx.cumulative_frame_nr(), ctx.current_pass_index() == 0);
        self.sync_wine_cellar_default(f, &ctx);
        let header_title = self.management_header_title();
        let aurora_back = self.management_aurora_back_label();
        enum MainOutcome {
            Back,
            ReviewQuarantine(String),
            StageStoreEntry(staging::StoreUpdateCandidate),
            Intent(controls::Intent),
            None,
        }
        let main_active = rows.active;
        if blocked {
            // Still register focus geometry, but do not capture/hover pointer
            // input on the first paint of a refresh or Back destination.
            rows.active = false;
        }
        let main_outcome = with_mgmt_header(
            rows,
            "decky-mgmt-main",
            &header_title,
            aurora_back,
            &[],
            |body, back, _| {
                if back && !blocked {
                    return MainOutcome::Back;
                }
                if self.stage_pending.is_some() {
                    mgmt_status_card(body, t!("Applying staged package change…"), SpPalette::BLUE_8);
                    return MainOutcome::None;
                }
                if let Some(job) = &self.pending {
                    if let Some(entry) = &self.verified_entry {
                        controls::show_verified_entry(body, entry);
                        return MainOutcome::None; // Report the accepted state; keep all actions gated until scans finish.
                    }
                    mgmt_status_card(
                        body,
                        if job.writing {
                            t!("Applying the confirmed change…")
                        } else {
                            t!("Checking installed plugins and Decky Loader…")
                        },
                        SpPalette::BLUE_8,
                    );
                    return MainOutcome::None;
                }
                if let (Some(catalog), Some(index)) = (&self.catalog, self.selected) {
                    if let Some(plugin_name) = self.show_detail_health(body, catalog, index, blocked) {
                        return MainOutcome::ReviewQuarantine(plugin_name);
                    }
                    let diagnostic = self.wine_cellar_default.as_ref().map(|job| job.reply.view());
                    return match self.show_detail_content(body, catalog, index, diagnostic) {
                        Some(intent) if !blocked => MainOutcome::Intent(intent),
                        _ => MainOutcome::None,
                    };
                }
                if let Some(plugin_name) = self.show_list_quarantine(body, blocked) {
                    return MainOutcome::ReviewQuarantine(plugin_name);
                }
                let has_catalog = self.catalog.is_some();
                let installed_versions = installed_plugin_versions(self.catalog.as_ref());
                let mut computed_updates = if has_catalog && self.store.updates_checked {
                    self.store.current_updates(&installed_versions)
                } else {
                    None
                };
                if computed_updates.as_ref().is_some_and(Vec::is_empty)
                    && !self.store.failed && self.store.pending.is_none()
                    && let (Some(catalog), Some(entries)) = (&self.catalog, &self.store.entries)
                    && catalog.complete()
                    && store_has_unverified_installations(catalog, entries, &installed_versions)
                {
                    // No verified suggestion is not an "Up to date" receipt.
                    computed_updates = None;
                    mgmt_note(body, t!("Refresh to check the plugin list again."));
                }
                let update_view = controls::UpdateCheckView {
                    checking: has_catalog && self.store.updates_checked && self.store.pending.is_some(),
                    failed: has_catalog && self.store.updates_checked && self.store.failed,
                    candidates: computed_updates.as_deref(),
                };
                let active_app = active_app_for(f, &ctx);
                let launch_options = super::context::read_launch_options(f, active_app);
                let overlap = controls::OverlapContext {
                    launch_options: launch_options.as_deref(),
                    armada_tweaks_active: self.armada_tweaks_active,
                };
                if self.notice == Notice::ReadbackMismatch
                    && let Some(receipt) = &self.readback_mismatch
                {
                    controls::show_live_mismatch(body, receipt);
                }
                let (notice, disk_only) = self.stage_receipt.list_notice(self.notice);
                if let Some(message) = disk_only {
                    mgmt_status_card(body, message, SpPalette::DESTRUCTIVE_RED);
                    if matches!(
                        self.notice,
                        Notice::StageApplied {
                            grants: staging::GrantInvalidation::Incomplete { .. }
                                | staging::GrantInvalidation::DeferredNoOwner,
                            ..
                        }
                    ) {
                        mgmt_note(
                            body,
                            t!("Plugin package updated, but some saved permissions still need cleanup. Refresh Saved permissions."),
                        );
                    }
                }
                let list_intent = controls::list(
                    body,
                    notice,
                    self.refresh_error,
                    self.catalog.as_ref(),
                    owner.is_some(),
                    update_view,
                    overlap,
                    &mut self.catalog_search,
                );
                if blocked {
                    return MainOutcome::None;
                }
                match list_intent {
                    Some(controls::Intent::StageStoreUpdate(idx)) => computed_updates
                        .as_ref()
                        .and_then(|u| u.get(idx))
                        .map_or(MainOutcome::None, |c| MainOutcome::StageStoreEntry(c.clone())),
                    Some(intent) => MainOutcome::Intent(intent),
                    None => MainOutcome::None,
                }
            },
        );
        rows.active = main_active;
        let intent = match main_outcome {
            MainOutcome::Back => return Some(Navigation::Back),
            MainOutcome::ReviewQuarantine(name) => {
                self.retire_detail_stage();
                self.wine_cellar_default = None;
                self.store_return = None;
                self.store.last_checked_update = None;
                return Some(self.review_quarantine(name, ctx.cumulative_frame_nr()));
            }
            MainOutcome::StageStoreEntry(candidate) => {
                self.store.last_checked_update = None;
                self.launch_stage_store_entry(f, ctx, candidate.available, Some(candidate.installed_version));
                return Some(Navigation::Focus(BACK));
            }
            MainOutcome::Intent(intent) => intent,
            MainOutcome::None => return None,
        };
        if !matches!(&intent, controls::Intent::RefreshWineCellarDefault) {
            self.wine_cellar_default = None;
        }
        // A deliberate different route cannot inherit an old preview origin.
        if !matches!(&intent, controls::Intent::Refresh | controls::Intent::CheckUpdates
            | controls::Intent::RefreshWineCellarDefault)
        {
            self.store_return = None;
            self.store.last_checked_update = None;
        }
        match intent {
            controls::Intent::Refresh => self.launch_refresh(f, ctx),
            controls::Intent::RefreshWineCellarDefault => {
                self.launch_wine_cellar_default(f, &ctx);
                None
            }
            controls::Intent::SearchChanged => {
                ctx.request_repaint();
                None
            }
            controls::Intent::Grants => {
                if owner.is_some() {
                    self.grants.enter(owner);
                    self.suppress = true;
                    return Some(Navigation::Focus(BACK));
                }
                None
            }
            controls::Intent::InstallLocalZip => {
                if let Some(picker) = ZipPicker::open(ZipPickerMode::Install) {
                    self.zip_picker = Some(picker);
                    self.suppress = true;
                    Some(Navigation::Focus(BACK))
                } else {
                    self.notice = Notice::StageFailed(StageFailure::Other);
                    Some(Navigation::Focus(BACK))
                }
            }
            controls::Intent::InstallStore => {
                self.store.open_fresh();
                self.suppress = true;
                Some(Navigation::Focus(BACK))
            }
            controls::Intent::CheckUpdates => {
                if self.catalog.is_none() {
                    return None;
                }
                self.store.launch_update_check(f, ctx);
                self.suppress = true;
                Some(Navigation::Focus(BACK))
            }
            controls::Intent::StageStoreUpdate(_) => None,
            controls::Intent::Select(index) => Some(self.select_management_item(index)),
            controls::Intent::Review(choice) => {
                self.retire_detail_stage();
                let catalog = self.catalog.as_ref()?;
                let runtime_index = self.selected.and_then(Selection::runtime);
                if matches!(choice, Choice::Plugin(_))
                    && runtime_index
                        .and_then(|i| catalog.entries().get(i))
                        .is_some_and(|e| is_npu_protected(&e.name))
                {
                    self.notice = Notice::ReadOnlyLocked;
                    self.selected = None;
                    self.list = None;
                    return Some(Navigation::Focus(BACK));
                }
                match catalog.prepare(choice, runtime_index, &f.app.prefs.decky_plugin_order) {
                    Ok(plan) => {
                        self.review = Some(Review {
                            plan,
                            choice,
                            confirm_id: qa_id("decky-manage-confirm").with(ctx.cumulative_frame_nr()),
                            until: Instant::now() + REVIEW_LIMIT,
                            shown_at: None,
                        });
                        Some(Navigation::Focus(CANCEL))
                    }
                    Err(error) => {
                        self.notice = Notice::Failed(error);
                        self.catalog = None;
                        self.selected = None;
                        self.list = None;
                        Some(Navigation::Focus(BACK))
                    }
                }
            }
            controls::Intent::Update => self.open_upgrade_picker(ZipPicker::open),
            controls::Intent::Rollback => {
                self.trigger_stage_rollback(f.app._rt.handle(), ctx, StageBackend::Live)
            }
            controls::Intent::Uninstall => {
                self.retire_detail_stage();
                let catalog = self.catalog.as_ref()?;
                let selected = self.selected?;
                match catalog.uninstall_target(selected) {
                    Ok(plugin_name) => {
                        self.launch_stage_uninstall(f, ctx, plugin_name);
                        Some(Navigation::Focus(BACK))
                    }
                    Err(err) => {
                        self.notice = notice_for_stage_error(&err);
                        self.selected = None;
                        self.list = None;
                        Some(Navigation::Focus(BACK))
                    }
                }
            }
        }
    }
}

impl Drop for Management {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod wine_cellar_default_tests {
    use super::*;

    fn fake_read(now: Instant) -> (WineCellarDefaultReply, mpsc::SyncSender<Option<String>>) {
        let (tx, rx) = mpsc::sync_channel(1);
        (WineCellarDefaultReply::Reading {
            until: now + WINE_DEFAULT_TIMEOUT, rx, _lease: Arc::new(()),
        }, tx)
    }

    #[test]
    fn w52_diagnostic_coalesces_repeated_refresh_and_admits_only_timely_fake_output() {
        let now = Instant::now();
        let (mut read, tx) = fake_read(now);
        read.poll(now);
        assert_eq!(read.view(), WineCellarDefaultView::Reading);
        assert!(!read.accepts_refresh());
        tx.send(Some("Synthetic Runtime".to_owned())).unwrap();
        read.poll(now + Duration::from_secs(1));
        assert_eq!(read.view(), WineCellarDefaultView::Ready("Synthetic Runtime"));
        assert!(read.accepts_refresh());
        read.poll(now + Duration::from_secs(1) + WINE_DEFAULT_FRESHNESS);
        assert_eq!(read.view(), WineCellarDefaultView::Unavailable);

        let (mut late, tx) = fake_read(now);
        tx.send(Some("Late runtime".to_owned())).unwrap();
        late.poll(now + WINE_DEFAULT_TIMEOUT);
        assert_eq!(late.view(), WineCellarDefaultView::Unavailable);
    }

    #[test]
    fn w52_diagnostic_retired_and_unavailable_replies_never_become_default() {
        let now = Instant::now();
        let (departed, old_reply) = fake_read(now);
        drop(departed); // Back, plugin/version change or a retired snapshot.
        assert!(old_reply.send(Some("Previous visit".into())).is_err());
        let (mut current, result) = fake_read(now);
        result.send(None).unwrap();
        current.poll(now);
        assert_eq!(current.view(), WineCellarDefaultView::Unavailable);
        assert!(current.accepts_refresh());
        let (mut disconnected, tx) = fake_read(now);
        drop(tx);
        disconnected.poll(now);
        assert_eq!(disconnected.view(), WineCellarDefaultView::Unavailable);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod refresh_return_tests {
    use super::*;
    use super::super::inventory::Plugin;
    use controls::RefreshPlugin;

    fn plugin(name: &str, version: &str) -> Plugin {
        Plugin {
            name: name.to_owned(),
            version: Some(version.to_owned()),
            api_version: Some(2),
            root: false,
            status: Status::Unknown,
            loaded_version: None,
        }
    }

    fn entry(p: &Plugin) -> manage::Entry {
        manage::Entry {
            name: p.name.clone(),
            version: p.version.clone(),
            disabled: false,
            hidden: false,
        }
    }


    pub(super) fn catalog(names: &[&str]) -> Catalog {
        let plugins: Vec<_> = names.iter().map(|name| plugin(name, "1")).collect();
        let entries = plugins.iter().map(entry).collect();
        Catalog::new(Inventory { plugins, ..Default::default() },
            manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, &[])
    }

    fn srm_store_entry(version: &str) -> staging::StorePluginEntry {
        staging::StorePluginEntry {
            name: "Steam ROM Manager".into(),
            author: "Synthetic author".into(),
            description: String::new(),
            tags: Vec::new(),
            version: version.into(),
            download_url: format!("https://example.invalid/srm-{version}.zip"),
        }
    }

    fn srm_catalog(local_versions: &[Option<&str>], loader_versions: &[Option<&str>]) -> Catalog {
        let name = "Steam ROM Manager";
        let plugins = local_versions.iter().map(|version| Plugin {
            version: version.map(str::to_owned),
            ..plugin(name, "unused")
        }).collect();
        let entries = loader_versions.iter().map(|version| manage::Entry {
            name: name.into(), version: version.map(str::to_owned), hidden: false, disabled: false,
        }).collect();
        Catalog::new(Inventory { plugins, ..Default::default() },
            manage::Snapshot::test_snapshot("v3.3.1", entries, false), None, &[])
    }

    fn srm_store_projection(catalog: &Catalog, entry: &staging::StorePluginEntry) -> (String, bool) {
        let installed = installed_plugin_versions(Some(catalog));
        let updates = store_update_candidates(&installed, std::slice::from_ref(entry));
        let candidate = store_update(&updates, entry);
        (store_row_detail(entry, candidate, &installed, true), candidate.is_some())
    }

    #[test]
    fn w53_m47k_store_installed_label_uses_the_installed_srm_version() {
        let catalog = srm_catalog(&[Some("2.0.0")], &[Some("2.0.0")]);
        for offered in ["1.0.0", "2.0.0", "opaque"] {
            let (detail, update) = srm_store_projection(&catalog, &srm_store_entry(offered));
            assert_eq!(detail, format!("2.0.0 \u{00b7} {}", t!("Installed")));
            assert!(!update);
        }
        let local_only = srm_catalog(&[Some("2.0.0")], &[]);
        assert_eq!(srm_store_projection(&local_only, &srm_store_entry("1.0.0")),
            (format!("2.0.0 \u{00b7} {}", t!("Installed")), false));
    }

    #[test]
    fn w53_m47k_store_updates_keep_a_real_srm_transition() {
        let catalog = srm_catalog(&[Some("2.0.0")], &[Some("2.0.0")]);
        let installed = installed_plugin_versions(Some(&catalog));
        let offered = srm_store_entry("3.0.0");
        let updates = store_update_candidates(&installed, std::slice::from_ref(&offered));
        let update = store_update(&updates, &offered).expect("genuine newer SRM update");
        assert_eq!(update.installed_version, "2.0.0");
        assert!(trusted_update_version(&catalog, update));
        assert_eq!(srm_store_projection(&catalog, &offered), ("2.0.0 -> 3.0.0".into(), true));
    }

    #[test]
    fn w53_m47k_store_discards_unverified_install_versions() {
        let offered = srm_store_entry("9.0.0");
        for catalog in [
            srm_catalog(&[], &[Some("1.0.0")]),
            srm_catalog(&[None], &[Some("1.0.0")]),
            srm_catalog(&[Some("2.0.0")], &[None]),
            srm_catalog(&[Some("2.0.0")], &[Some("1.0.0")]),
            srm_catalog(&[Some("2.0.0"), None], &[Some("2.0.0")]),
            srm_catalog(&[Some("2.0.0")], &[Some("2.0.0"), None]),
        ] {
            assert!(installed_plugin_versions(Some(&catalog)).is_empty());
            assert_eq!(srm_store_projection(&catalog, &offered), ("9.0.0 \u{00b7} Synthetic author".into(), false));
            assert!(store_has_unverified_installations(&catalog, std::slice::from_ref(&offered), &[]));
        }

        let mut catalog = srm_catalog(&[Some("2.0.0")], &[Some("2.0.0")]);
        catalog.local.ambiguous_names.insert("steam rom manager".into());
        assert!(installed_plugin_versions(Some(&catalog)).is_empty());
        catalog.local.ambiguous_names.clear();
        catalog.local.truncated = true;
        assert!(installed_plugin_versions(Some(&catalog)).is_empty());
        assert!(!srm_store_projection(&catalog, &offered).1);
    }

    #[test]
    fn w53_m47k_store_ambiguity_is_visible_across_the_whole_store_source() {
        let catalog = srm_catalog(&[Some("2.0.0")], &[Some("2.0.0")]);
        let installed = installed_plugin_versions(Some(&catalog));
        let offered = srm_store_entry("1.0.0");
        let mut alias = srm_store_entry("3.0.0");
        alias.name = alias.name.to_ascii_lowercase();
        assert!(store_update_candidates(&installed, std::slice::from_ref(&alias)).is_empty());
        for entries in [vec![offered.clone(), alias.clone()], vec![alias.clone(), offered.clone()]] {
            let updates = store_update_candidates(&installed, &entries);
            assert!(updates.is_empty());
            let filter = controls::PluginSearch::fixture("1.0.0").filter();
            let window = StoreWindow::project(&entries, &filter, false, &updates, 0);
            assert_eq!(window.rows.len(), 1);
            let row = &window.rows[0];
            assert!(row.unique); // Distinct artifacts remain browsable.
            assert!(!row.unique_name); // A hidden alias cannot claim installation.
            assert_eq!(store_row_detail(&entries[row.index], None, &installed, row.unique_name),
                "1.0.0 \u{00b7} Synthetic author");
        }
    }

    #[tokio::test]
    async fn w53_m47k_store_failed_refresh_does_not_restore_stale_version() {
        let mut browser = StoreBrowser::default();
        browser.open_fresh();
        let stale = srm_store_entry("3.0.0");
        let catalog = srm_catalog(&[Some("2.0.0")], &[Some("2.0.0")]);
        let installed = installed_plugin_versions(Some(&catalog));
        browser.entries = Some(vec![stale.clone()]);
        assert_eq!(browser.current_updates(&installed).unwrap().len(), 1);

        let (old_tx, old_rx) = mpsc::channel();
        browser.pending = Some(StorePending { task: tokio::spawn(async {}), rx: old_rx });
        browser.abort();
        let (failure_tx, failure_rx) = mpsc::channel();
        browser.pending = Some(StorePending { task: tokio::spawn(async {}), rx: failure_rx });
        assert!(old_tx.send(Ok(vec![stale])).is_err());
        failure_tx.send(Err(staging::StageError::PreconditionChanged)).unwrap();
        assert!(browser.collect() && browser.failed && browser.current_updates(&installed).is_none());

        let (retry_tx, retry_rx) = mpsc::channel();
        browser.pending = Some(StorePending { task: tokio::spawn(async {}), rx: retry_rx });
        let fresh = srm_store_entry("4.0.0");
        retry_tx.send(Ok(vec![fresh.clone()])).unwrap();
        assert!(browser.collect() && !browser.failed);
        let conflicted = srm_catalog(&[Some("2.0.0")], &[Some("1.0.0")]);
        assert!(browser.current_updates(&installed_plugin_versions(Some(&conflicted))).unwrap().is_empty());
        let restored = srm_catalog(&[Some("3.0.0")], &[Some("3.0.0")]);
        let updates = browser.current_updates(&installed_plugin_versions(Some(&restored))).unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].installed_version, "3.0.0");
        assert_eq!(updates[0].available, fresh);
    }


    fn ordinary_review_fixture(filter: &str) -> Management {
        let mut page = Management::default();
        page.catalog = Some(catalog(&["Peer", "Reviewed", "Other"]));
        page.catalog_search = controls::PluginSearch::fixture(filter);
        let selected = Selection::Loader(1);
        page.selected = Some(selected);
        let catalog = page.catalog.as_ref().unwrap();
        let identity = RefreshPlugin::capture(catalog.entries(), &catalog.local, selected);
        assert!(identity.is_some());

        let mut list = SectionState::default();
        list.scroll.pos = 83.0;
        list.scroll.target = 190.0;
        list.steam_manual_row = selected.id(catalog);
        page.list = Some(list);
        let mut detail = SectionState::default();
        detail.focus.current = Some(qa_id("synthetic-original-detail-action"));
        detail.focus.by_pointer = true;
        detail.scroll.pos = 41.0;
        detail.scroll.target = 240.0;
        page.review_parent = Some(ReviewParent {
            section: detail,
            identity,
            had_plugin: true,
        });
        page
    }

    #[test]
    fn m55k_review_cancel_same_plugin_restores_only_saved_detail_landing() {
        let mut page = ordinary_review_fixture("reviewed");
        let mut section = SectionState::default();
        section.focus.current = Some(qa_id(CANCEL));
        assert!(page.review_origin_current());
        page.restore_review_parent(&mut section);
        assert_eq!(section.focus.current, Some(qa_id("synthetic-original-detail-action")));
        assert_eq!((section.scroll.pos, section.scroll.target), (41.0, 41.0));
        assert!(!section.focus.by_pointer);
        assert!(page.review_parent.is_none() && page.list.is_some());
        assert_eq!(page.selected, Some(Selection::Loader(1)));
    }

    #[test]
    fn m55k_review_cancel_reordered_plugin_lands_on_exact_original_row() {
        let mut page = ordinary_review_fixture("");
        let mut section = SectionState::default();
        page.catalog = Some(catalog(&["Reviewed", "Peer", "Other"]));
        let catalog = page.catalog.as_ref().unwrap();
        let original = Selection::Loader(0).id(catalog).unwrap();
        let recycled = Selection::Loader(1).id(catalog).unwrap();
        assert_ne!(original, recycled);
        assert!(!page.review_origin_current());
        page.restore_review_parent(&mut section);
        assert_eq!(section.focus.current, Some(original));
        assert_eq!((section.scroll.pos, section.scroll.target), (83.0, 83.0));
        assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
        assert!(page.review_parent.is_none() && page.selected.is_none());
    }

    #[test]
    fn m55k_review_cancel_missing_filtered_plugin_returns_to_live_search_not_refresh() {
        let mut page = ordinary_review_fixture("reviewed");
        page.catalog = Some(catalog(&["Other", "Peer"]));
        let mut section = SectionState::default();
        assert!(!page.review_origin_current());
        page.restore_review_parent(&mut section);
        assert_eq!(section.focus.current, Some(controls::catalog_search_id()));
        assert_eq!((section.scroll.pos, section.scroll.target), (83.0, 83.0));
        assert_eq!(page.catalog_search.query(), "reviewed");
        assert!(page.review_parent.is_none() && page.selected.is_none());
    }

    #[test]
    fn m55k_review_cancel_missing_source_or_unfiltered_retains_refresh() {
        for (filter, catalog_present) in [("", true), ("reviewed", false)] {
            let mut page = ordinary_review_fixture(filter);
            page.catalog = catalog_present.then(|| catalog(&["Other", "Peer"]));
            assert!(!page.review_origin_current());
            let mut section = SectionState::default();
            page.restore_review_parent(&mut section);
            assert_eq!(section.focus.current, Some(controls::list_refresh_id()));
            assert!(page.review_parent.is_none() && page.selected.is_none());
        }
    }

    #[test]
    fn plain_detail_back_uses_opener_even_if_its_ordinal_now_belongs_to_a_peer() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog(&["A", "B", "C"]));
        page.catalog_search = controls::PluginSearch::fixture("B");
        let chosen = Selection::Loader(1);
        let opener = chosen.id(page.catalog.as_ref().unwrap()).unwrap();
        section.focus.current = Some(opener);
        section.scroll.pos = 83.0;
        section.scroll.target = 253.0;
        section.steam_manual_row = Some(opener);
        page.select_management_item(chosen);
        page.remember_list(&mut section);
        page.catalog.as_mut().unwrap().entries.swap(0, 1);
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(opener));
        assert_eq!((section.scroll.pos, section.scroll.target), (83.0, 83.0));
        assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
        assert!(page.catalog_opener.is_none() && page.selected.is_none() && !page.has_in_flight());
    }

    #[test]
    fn filtered_detail_back_prefers_next_surviving_neighbor_after_reorder() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog(&["Visible left", "Opener", "Visible right"]));
        section.scroll.pos = 91.0;
        section.scroll.target = 280.0;
        page.select_management_item(Selection::Loader(1));
        page.remember_list(&mut section);

        page.catalog = Some(catalog(&["Visible right", "Visible left", "Opener"]));
        page.catalog_search = controls::PluginSearch::fixture("visible");
        let next = Selection::Loader(0).id(page.catalog.as_ref().unwrap());
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, next);
        assert_eq!((section.scroll.pos, section.scroll.target), (91.0, 91.0));
        assert!(page.selected.is_none() && page.review.is_none() && !page.has_in_flight());
    }

    #[test]
    fn pending_detail_refresh_uses_nearest_eligible_row_after_opener_disappears() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog(&["Left", "Opener", "Duplicate", "Right"]));
        section.scroll.pos = 120.0;
        section.scroll.target = 280.0;
        section.steam_manual_row = Selection::Loader(1).id(page.catalog.as_ref().unwrap());
        page.select_management_item(Selection::Loader(1));
        page.remember_list(&mut section);

        let selected = page.selected.take().unwrap();
        let before = page.catalog.take().unwrap();
        page.detail_refresh = Some(DetailRefresh {
            plugin: RefreshPlugin::capture(before.entries(), &before.local, selected),
            stay_in_detail: true,
        });
        assert!(page.back(&mut section));
        page.catalog = Some(catalog(&["Right", "Duplicate", "Left", "Duplicate"]));
        let nearest = Selection::Loader(2).id(page.catalog.as_ref().unwrap());
        let refresh = page.detail_refresh.take().unwrap();
        assert!(matches!(page.settle_detail_refresh(refresh), DetailRefreshLanding::Catalog(_)));
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, nearest);
        assert_eq!((section.scroll.pos, section.scroll.target), (120.0, 120.0));
        assert!(section.steam_manual_row.is_none());
        assert!(page.selected.is_none() && page.catalog_opener.is_none() && page.review.is_none());
    }

    #[test]
    fn detail_back_reaches_local_only_row_in_new_filtered_projection() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog(&["First", "Opener"]));
        page.select_management_item(Selection::Loader(1));
        page.remember_list(&mut section);

        page.catalog.as_mut().unwrap().local.plugins.push(plugin("Local tools", "1"));
        page.catalog_search = controls::PluginSearch::fixture("local tools");
        let local_row = Selection::Local(2).id(page.catalog.as_ref().unwrap());
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, local_row);
        assert!(page.selected.is_none() && page.grants.review.is_none());
    }

    #[test]
    fn missing_filtered_opener_returns_to_search_but_unavailable_catalog_to_refresh() {
        for absent in [false, true] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            page.open(&mut section);
            page.catalog = Some(catalog(&["A", "B"]));
            page.select_management_item(Selection::Loader(0));
            page.remember_list(&mut section);
            page.catalog_search = controls::PluginSearch::fixture("no matching plugin");
            if absent { page.catalog = None; }
            assert!(page.back(&mut section));
            assert_eq!(section.focus.current, Some(if absent {
                controls::list_refresh_id()
            } else { controls::catalog_search_id() }));
            assert!(!page.has_in_flight() && page.review.is_none() && page.stage_review.is_none());
        }
    }

    #[test]
    fn grants_back_and_panel_reopen_never_reuse_old_scroll_or_press() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        let parent = qa_id("decky-manage");
        section.focus.current = Some(parent);
        section.scroll.pos = 24.0;
        section.scroll.target = 240.0;
        section.steam_manual_row = Some(parent);
        page.open(&mut section);
        section.scroll.pos = 67.0;
        section.scroll.target = 200.0;
        section.steam_manual_row = Some(qa_id(GRANTS_BTN));
        section.focus.by_pointer = true;
        page.enter_grants_for_test(27, &mut section);
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!((section.scroll.pos, section.scroll.target), (67.0, 67.0));
        assert!(section.steam_manual_row.is_none() && !section.focus.by_pointer);
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(parent));
        assert_eq!((section.scroll.pos, section.scroll.target), (24.0, 24.0));
        assert!(section.steam_manual_row.is_none());
        page.open(&mut section);
        assert_eq!(section.focus.current, Some(qa_id(BACK)));
        assert_eq!((section.scroll.pos, section.scroll.target), (0.0, 0.0));
        assert!(page.catalog_opener.is_none() && !page.has_in_flight());
    }

    #[test]
    fn refresh_reindexes_exact_loader_plugin_without_reordering_the_new_list() {
        let mut target = plugin("Target", "1.0");
        target.root = true; // Identity, not a policy decision about root plugins.
        let other = plugin("Other", "2.0");
        let before = vec![entry(&other), entry(&target)];
        let mut local = Inventory {
            plugins: vec![other.clone(), target.clone()],
            ..Default::default()
        };
        let identity = RefreshPlugin::capture(&before, &local, Selection::Loader(1)).unwrap();
        let mut moved = entry(&target);
        moved.hidden = true; // Mutable state is not plugin identity.
        moved.disabled = true;
        let fresh = [moved, entry(&other)];
        local.plugins.reverse();
        assert_eq!(
            DetailRefresh { plugin: Some(identity), stay_in_detail: true }
                .landing(Some((&fresh, &local))),
            DetailRefreshLanding::Detail(Selection::Loader(0)),
        );
        assert_eq!(fresh[1].name, "Other");
        assert!(fresh[0].hidden && fresh[0].disabled);
    }

    #[test]
    fn refresh_reindexes_local_only_detail_and_returns_to_its_current_row() {
        let target = plugin("Local", "1.0");
        let peer = plugin("Peer", "3.0");
        let mut local = Inventory { plugins: vec![target, peer], ..Default::default() };
        let identity = RefreshPlugin::capture(&[], &local, Selection::Local(0)).unwrap();
        local.plugins.reverse();
        let current = Selection::Local(1);
        assert_eq!(identity.resolve(&[], &local), Some(current));
        assert_eq!(
            DetailRefresh { plugin: Some(identity), stay_in_detail: false }
                .landing(Some((&[], &local))),
            DetailRefreshLanding::Catalog(current.row_id(&[], &local).unwrap()),
        );
    }

    #[test]
    fn refresh_never_rebinds_removed_duplicate_replaced_or_incomplete_catalog() {
        let target = plugin("Same name", "1.0");
        let other = plugin("Different", "1.0");
        let mut local = Inventory { plugins: vec![target.clone(), other.clone()], ..Default::default() };
        let before = vec![entry(&target), entry(&other)];
        let identity = RefreshPlugin::capture(&before, &local, Selection::Loader(0)).unwrap();
        let duplicate = plugin("Same name", "9.0");
        assert_eq!(identity.resolve(&[entry(&duplicate), entry(&target)], &local), None);
        assert!(RefreshPlugin::capture(&[entry(&target), entry(&target)], &local, Selection::Loader(0)).is_none());
        assert_eq!(identity.resolve(&[entry(&other)], &local), None); // Same on disk, different source.
        local.plugins.push(duplicate);
        assert_eq!(identity.resolve(&before, &local), None);
        let _ = local.plugins.pop();
        local.plugins[0].root = true;
        assert_eq!(identity.resolve(&before, &local), None);
        local.plugins[0] = target.clone();
        local.plugins[0].api_version = Some(3);
        assert_eq!(identity.resolve(&before, &local), None);
        local.plugins[0] = plugin("Same name", "2.0");
        assert_eq!(identity.resolve(&[entry(&local.plugins[0])], &local), None);
        local.plugins[0] = target;
        local.truncated = true;
        assert_eq!(identity.resolve(&before, &local), None);
        local.truncated = false;
        local.plugins.remove(0);
        assert_eq!(
            DetailRefresh { plugin: Some(identity), stay_in_detail: true }
                .landing(Some((&[entry(&other)], &local))),
            DetailRefreshLanding::Catalog(controls::list_refresh_id()),
        );
    }

    #[test]
    fn pending_back_never_reopens_detail_and_restores_catalog_scroll_and_focus() {
        let local = Inventory { plugins: vec![plugin("Exact target", "1.0")], ..Default::default() };
        let entries = [entry(&local.plugins[0])];
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        let row_id = Selection::Loader(0).row_id(&entries, &local).unwrap();
        let mut original = SectionState::default();
        original.scroll.pos = 144.0;
        original.scroll.target = 220.0;
        original.steam_manual_row = Some(qa_id("other-card"));
        original.focus.by_pointer = true;
        page.list = Some(original);
        page.detail_refresh = Some(DetailRefresh {
            plugin: RefreshPlugin::capture(&entries, &local, Selection::Loader(0)),
            stay_in_detail: true,
        });

        // Both the handheld B and the header hit call this same Back path.
        assert!(page.back(&mut section));
        assert!(page.is_open());
        assert!(page.list.is_some());
        assert!(page.selected.is_none());
        assert_eq!(section.focus.current, Some(qa_id(BACK)));
        let landing = page.detail_refresh.take().unwrap().landing(Some((&entries, &local)));
        assert_eq!(landing, DetailRefreshLanding::Catalog(row_id));
        let DetailRefreshLanding::Catalog(id) = landing else { unreachable!() };
        page.refresh_catalog_return = Some(id);
        assert!(page.back(&mut section));
        assert!(page.is_open() && page.selected.is_none() && page.list.is_none());
        assert_eq!(section.focus.current, Some(row_id));
        assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
        assert_eq!(section.scroll.pos, 144.0);
        assert_eq!(section.scroll.target, 144.0);
        assert!(page.review.is_none() && page.stage_review.is_none() && page.zip_picker.is_none());
        assert!(!page.has_in_flight());
        // The protected/double paint may register geometry but cannot spend
        // the fence before either pointer or A can be accepted.
        assert!(page.main_input_blocked(true, 40, true));
        assert!(page.main_input_blocked(false, 40, false));
        assert!(page.main_input_blocked(false, 41, true));
        assert!(page.main_input_blocked(false, 41, true));
        assert!(page.main_input_blocked(false, 41, false));
        assert!(!page.main_input_blocked(false, 42, true));
    }

    #[test]
    fn refresh_failure_and_owner_change_retire_the_old_detail() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.sync_owner(Some(10));
        assert_eq!(
            DetailRefresh { plugin: None, stay_in_detail: true }.landing(None),
            DetailRefreshLanding::Catalog(controls::list_refresh_id()),
        );
        page.detail_refresh = Some(DetailRefresh { plugin: None, stay_in_detail: true });
        page.list = Some(SectionState::default());
        assert_eq!(page.prepare_frame(Some(20), true, true, true), FrameAction::FocusBack);
        assert!(page.detail_refresh.is_none() && page.list.is_none() && page.selected.is_none());
    }

    #[test]
    fn w53_decky_ambiguous_installed_cards_are_not_navigation_targets() {
        use crate::bigpicture::{focus::{Dir, Focus, Place}, steam_skin_switch::ActiveSkin};
        let same_v1 = plugin("Same synthetic plugin", "1.0");
        let same_v2 = plugin("Same synthetic plugin", "2.0");
        let clean = plugin("SyntheticLongPluginNameWithNoSpaceThen A Long Distinct Title", "1.0");
        let local_only = plugin("Local-only synthetic plugin", "1.0");
        let make_catalog = |entries| Catalog::new(
            Inventory {
                plugins: vec![same_v1.clone(), clean.clone(), local_only.clone()],
                ..Default::default()
            },
            manage::Snapshot::test_snapshot("v3.3.1", entries, false),
            None,
            &[],
        );
        let previous = make_catalog(vec![entry(&same_v1), entry(&clean)]);
        let duplicate_loader = make_catalog(vec![
            entry(&same_v1), entry(&same_v2), entry(&same_v1), entry(&clean),
        ]);
        // Inventory::scan_at with two valid same-name manifests records the
        // name and excludes both manifests, while Loader may still list one.
        let duplicate_install = Catalog::new(
            Inventory {
                plugins: vec![clean.clone(), local_only.clone()],
                ambiguous_names: [same_v1.name.clone()].into_iter().collect(),
                unreadable: 2,
                ..Default::default()
            },
            manage::Snapshot::test_snapshot("v3.3.1", vec![entry(&same_v1), entry(&clean)], false),
            None,
            &[],
        );
        let old_id = Selection::Loader(0).id(&previous).unwrap();
        for (refreshed, clean_index, local_index, query, scale) in
            [(&duplicate_loader, 3, 2, ""), (&duplicate_install, 1, 1, "synthetic")]
                .into_iter()
                .flat_map(|(catalog, clean, local, query)| [1.0, 1.42, 1.5]
                    .map(|scale| (catalog, clean, local, query, scale)))
        {
            let clean_id = Selection::Loader(clean_index).id(refreshed).unwrap();
            let local_id = Selection::Local(local_index).id(refreshed).unwrap();
            let ctx = egui::Context::default();
            ui::install_fonts(&ctx);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode));
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(1300., 2000.));
            let span = egui::Rangef::new(80., 80. + 270. * scale);
            let mut search = controls::PluginSearch::fixture(query);
            let mut focus = Focus::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            focus.current = Some(old_id);
            let mut draw = |focus: &mut Focus, catalog: &Catalog, direction, press, events| {
                let mut intent = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                    |ui| {
                        focus.begin_drawer(ui, direction, press, |_| false, false);
                        let theme = ui::Theme::daylight();
                        let mut rows = DrawerRows {
                            ui, theme: &theme, focus, clip: screen, span, y: 60., s: scale,
                            active: true, place: Place::Page, open_style: true,
                        };
                        intent = controls::list(
                            &mut rows, Notice::Ready, None, Some(catalog), false,
                            controls::UpdateCheckView { checking: false, failed: false, candidates: None },
                            controls::OverlapContext::default(), &mut search,
                        );
                    },
                );
                textures.finish(&mut out);
                focus.end(&[controls::catalog_search_id()], controls::list_refresh_id());
                intent
            };
            assert!(draw(&mut focus, &previous, None, false, vec![]).is_none());
            let pos = focus.focused().expect("unique card was registered").0.center();
            let pointer = |pressed| egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert!(draw(&mut focus, &previous, None, false,
                vec![egui::Event::PointerMoved(pos), pointer(true)]).is_none());
            assert!(draw(&mut focus, refreshed, None, true, vec![pointer(false)]).is_none());
            assert_eq!(focus.current, Some(controls::catalog_search_id()));
            assert!(!focus.exists(old_id));
            assert!(!focus.exists(controls::selected_id(&entry(&same_v2))));
            let clear_id = controls::catalog_search_id().with("clear");
            assert_eq!(focus.exists(clear_id), !query.is_empty());
            assert!(draw(&mut focus, refreshed, Some(Dir::Down), false, vec![]).is_none());
            // A nonempty search registers its real Clear action immediately
            // after Search. Navigate through it without activating or changing
            // the filter; it is not an installed plugin or a fallback alias.
            if !query.is_empty() {
                assert_eq!(focus.current, Some(clear_id));
                assert!(draw(&mut focus, refreshed, Some(Dir::Down), false, vec![]).is_none());
            }
            assert_eq!(focus.current, Some(clean_id));
            assert!(draw(&mut focus, refreshed, Some(Dir::Down), false, vec![]).is_none());
            assert_eq!(focus.current, Some(local_id));
            assert!(draw(&mut focus, refreshed, Some(Dir::Up), false, vec![]).is_none());
            assert!(matches!(draw(&mut focus, refreshed, None, true, vec![]),
                Some(controls::Intent::Select(Selection::Loader(index))) if index == clean_index));
        }
    }

    #[test]
    fn w52_m28e_same_name_different_version_duplicates_never_anchor_catalog_or_picker() {
        let same_v1 = plugin("Same", "1.0");
        let same_v2 = plugin("Same", "2.0");
        let clean = plugin("Clean", "1.0");
        let mut local = Inventory {
            plugins: vec![same_v1.clone(), clean.clone()],
            ..Default::default()
        };
        let dup_snapshot = manage::Snapshot::test_snapshot(
            "v3.3.1",
            vec![entry(&same_v1), entry(&same_v2), entry(&clean)],
            false,
        );
        let dup_catalog = Catalog::new(
            Inventory { plugins: vec![same_v1.clone(), clean.clone()], ..Default::default() },
            dup_snapshot.clone(),
            None,
            &[],
        );
        let filter = controls::PluginSearch::fixture("").filter();
        let nav_ids: Vec<Id> = catalog_navigation_rows(&dup_catalog, &filter).map(|(_, id)| id).collect();
        let clean_id = Selection::Loader(2).id(&dup_catalog).unwrap();
        let dup_v1_id = Selection::Loader(0).id(&dup_catalog).unwrap();
        let dup_v2_id = Selection::Loader(1).id(&dup_catalog).unwrap();
        assert_eq!(nav_ids, vec![clean_id]);
        assert!(!nav_ids.contains(&dup_v1_id) && !nav_ids.contains(&dup_v2_id));

        let mut page = Management::default();
        page.catalog = Some(dup_catalog);
        assert_eq!(page.catalog_return_target(Some(dup_v1_id)), controls::list_refresh_id());
        assert_eq!(page.catalog_return_target(Some(dup_v2_id)), controls::list_refresh_id());
        assert_eq!(page.catalog_return_target(Some(clean_id)), clean_id);

        // Picker projection must never mark a duplicate-name Loader entry as Loaded,
        // and unlisted local plugins must sort deterministically.
        local.plugins.push(plugin("unlisted", "1.0"));
        local.plugins.push(plugin("Unlisted", "1.0"));
        apply_to_picker(&mut local, &dup_snapshot, &[]);
        let same = local.plugins.iter().find(|p| p.name == "Same").unwrap();
        assert_eq!(same.status, Status::Missing);
        let clean_picker = local.plugins.iter().find(|p| p.name == "Clean").unwrap();
        assert_eq!(clean_picker.status, Status::Loaded);
        let names: Vec<&str> = local.plugins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Same", "Clean", "Unlisted", "unlisted"]);
    }

    #[test]
    fn w52_m28e_qam_back_from_loading_uninstalled_or_empty_list_never_lands_on_plugin_row() {
        let plugin_row = qa_id("decky-plugin").with("UninstalledPlugin");
        for direct_store in [false, true] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            section.focus.current = Some(plugin_row);
            section.focus.by_pointer = true;
            section.scroll.pos = 96.0;
            section.scroll.target = 210.0;
            section.steam_manual_row = Some(plugin_row);
            if direct_store {
                page.open_store(&mut section);
            } else {
                page.open(&mut section);
                // Simulate returning to QAM while catalog is empty (e.g. all plugins uninstalled).
                page.catalog = Some(catalog(&[]));
            }
            assert!(page.back(&mut section));
            assert!(!page.is_open());
            let expected = qa_id(if direct_store { "decky-store" } else { "decky-manage" });
            assert_eq!(section.focus.current, Some(expected));
            assert!(section.focus.moved && !section.focus.by_pointer);
            assert!(section.steam_manual_row.is_none());
            assert_eq!((section.scroll.pos, section.scroll.target), (96.0, 96.0));
            let mut picker = None;
            assert!(page.sync_picker(&mut picker, &[]));
            if !direct_store {
                let synced = picker.as_ref().expect("empty catalog synced back to picker");
                assert!(synced.runtime.is_ok() && synced.local.plugins.is_empty());
            }
            assert!(!page.sync_picker(&mut picker, &[]));
        }
    }

    #[test]
    fn m48b_qam_store_back_rechecks_current_shell() {
        let cases: [(&str, bool, bool, &[&str], &str); 7] = [
            ("decky-empty-store", false, true, &[], "decky-empty-store"),
            ("decky-empty-store", false, true, &["New"], "decky-refresh"),
            ("decky-empty-store", true, true, &["New"], "decky-store"),
            ("decky-empty-store", true, true, &[], "decky-empty-store"),
            ("decky-store", true, false, &[], "decky-refresh"),
            ("decky-manage", false, true, &["Peer"], "decky-manage"),
            ("decky-manage", true, false, &["Peer"], "decky-refresh"),
        ];
        for (opener, steam, can_manage, names, expected) in cases {
            let mut page = Management::default();
            let mut section = SectionState::default();
            section.focus.current = Some(qa_id(opener));
            section.focus.by_pointer = true;
            section.steam_manual_row = Some(qa_id(opener));
            section.scroll.pos = 43.0;
            section.scroll.target = 92.0;
            if opener.contains("store") {
                page.open_store(&mut section);
            } else {
                page.open(&mut section);
            }
            if can_manage {
                page.catalog = Some(catalog(names));
            } else {
                page.notice = Notice::Failed(Failure::Interrupted);
            }
            assert!(page.back(&mut section) && !page.is_open());
            assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
            assert_eq!((section.scroll.pos, section.scroll.target), (43.0, 43.0));

            let mut picker = Some(super::super::Snapshot {
                local: Inventory::default(),
                runtime: Ok(()),
            });
            assert!(page.sync_picker(&mut picker, &[]));
            assert!(!page.sync_picker(&mut picker, &[]));
            let picker = picker.as_ref().unwrap();
            let landing = super::super::picker_shell_return_target(
                section.focus.current.unwrap(), &picker.local, steam, picker.runtime.is_ok(),
            );
            assert_eq!(landing, qa_id(expected), "{opener}, {steam}, {can_manage}, {names:?}");
        }
    }

    #[test]
    fn w52_m28e_multiframe_refresh_reorder_uninstall_and_empty_list_keep_safe_anchor() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog(&["Alpha", "Target", "Gamma"]));
        page.select_management_item(Selection::Loader(1));
        page.remember_list(&mut section);

        // Frame 1: in-flight detail refresh while list reorders; Target moves from 1 -> 2.
        let selected = page.selected.take().unwrap();
        let before = page.catalog.take().unwrap();
        page.detail_refresh = Some(DetailRefresh {
            plugin: RefreshPlugin::capture(before.entries(), &before.local, selected),
            stay_in_detail: true,
        });
        page.catalog = Some(catalog(&["Gamma", "Alpha", "Target"]));
        let refresh = page.detail_refresh.take().unwrap();
        assert_eq!(page.settle_detail_refresh(refresh), DetailRefreshLanding::Detail(Selection::Loader(2)));
        assert_eq!(page.selected, Some(Selection::Loader(2)));

        // Frame 2: Target is uninstalled and the catalog becomes empty; refresh must
        // exit detail cleanly to list_refresh_id and fence same-frame secondary actions.
        let selected = page.selected.take().unwrap();
        let before = page.catalog.take().unwrap();
        page.detail_refresh = Some(DetailRefresh {
            plugin: RefreshPlugin::capture(before.entries(), &before.local, selected),
            stay_in_detail: true,
        });
        page.catalog = Some(catalog(&[]));
        let refresh = page.detail_refresh.take().unwrap();
        assert_eq!(
            page.settle_detail_refresh(refresh),
            DetailRefreshLanding::Catalog(controls::list_refresh_id()),
        );
        assert!(page.selected.is_none());
        assert!(page.back(&mut section));
        assert_eq!(section.focus.current, Some(controls::list_refresh_id()));
        assert!(section.focus.moved && !section.focus.by_pointer);
        assert!(page.catalog_opener.is_none());
        // Multi-frame fence: protected/secondary pass cannot fire a second action.
        assert!(page.main_input_blocked(true, 10, true));
        assert!(page.main_input_blocked(false, 10, false));
        assert!(page.main_input_blocked(false, 11, true));
        assert!(!page.main_input_blocked(false, 12, true));
    }

    #[test]
    fn m30zu_readonly_open_back_preserves_healthy_picker_and_keeps_fail_closed_notices() {
        let make_healthy_picker = || {
            Some(super::super::Snapshot {
                local: Inventory {
                    plugins: vec![plugin("Alpha", "1.0"), plugin("Beta", "2.0")],
                    ..Default::default()
                },
                runtime: Ok(()),
            })
        };

        for direct_store in [false, true] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            if direct_store {
                page.open_store(&mut section);
            } else {
                page.open(&mut section);
            }
            assert!(page.catalog.is_none());
            assert_eq!(page.notice, Notice::Start);
            assert!(page.back(&mut section));
            assert!(!page.is_open());

            let mut picker = make_healthy_picker();
            assert!(page.sync_picker(&mut picker, &[]));
            let preserved = picker.as_ref().expect("healthy picker must be preserved");
            assert!(preserved.runtime.is_ok());
            assert!(!preserved.local.unavailable);
            let names: Vec<&str> = preserved.local.plugins.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, ["Alpha", "Beta"]);
            assert!(!page.sync_picker(&mut picker, &[]));
        }

        // Non-Start notices (write unknown, refresh failure, upgrade recovery) stay fail-closed.
        for (notice, expected_err) in [
            (Notice::Unknown, Failure::Interrupted),
            (Notice::Failed(Failure::Unreachable), Failure::Unreachable),
            (
                Notice::UpgradeRecovery {
                    disk: staging::DiskRecovery::Restored,
                },
                Failure::Interrupted,
            ),
        ] {
            let mut page = Management::default();
            let mut section = SectionState::default();
            page.open(&mut section);
            page.notice = notice;
            page.catalog = None;
            assert!(page.back(&mut section));

            let mut picker = make_healthy_picker();
            assert!(page.sync_picker(&mut picker, &[]));
            let discarded = picker.as_ref().expect("picker snapshot slot remains present");
            assert_eq!(discarded.runtime, Err(expected_err));
            assert!(discarded.local.unavailable);
            assert!(discarded.local.plugins.is_empty());
        }
    }
}

#[cfg(test)]
mod stage_receipt_tests {
    use super::*;

    #[test]
    fn crash_then_spaced_rpc_quarantine_invalidates_old_retry_ticket_only_once_per_episode() {
        let mut guard = HealthGuard::with_limits(1, Duration::from_secs(100));
        let now = Instant::now();
        let mut token = Arc::new(());
        record_isolation_episode(&mut guard, "A", |g| g.record_crash_at("A", now), || token = Arc::new(()));
        let stale = token.clone();
        assert!(guard.on_plugin_reload("A"));
        for i in 0..6 {
            let at = now + Duration::from_secs(i * 10);
            record_isolation_episode(&mut guard, "A", |g| g.record_rpc_timeout_at("A", at), || token = Arc::new(()));
        }
        assert!(!Arc::ptr_eq(&stale, &token));
        assert!(guard.is_quarantined("A"));
        assert!(!guard.is_quarantined("B"));
        assert!(!guard.on_plugin_reload("A"));
        let current = token.clone();
        record_isolation_episode(&mut guard, "A", |g| g.record_rpc_timeout_at("A", now + Duration::from_secs(60)), || token = Arc::new(()));
        assert!(Arc::ptr_eq(&current, &token));
        assert!(guard.on_user_retry("A"));
        assert!(!guard.is_quarantined("A"));
    }

    #[tokio::test]
    async fn w42b_reload_write_readback_does_not_clear_quarantine_or_claim_readiness() {
        let plugin = "Wave42B receipt-only fixture";
        for _ in 0..super::super::health_guard::MAX_CRASHES { record_runtime_crash(plugin); }
        assert!(plugin_is_quarantined(plugin));
        let mut page = Management::default();
        let (tx, rx) = mpsc::channel();
        page.stage_pending = Some(StagePending {
            task: tokio::spawn(async {}), rx, writing: true, downloading: false,
        });
        assert!(tx.send(StageReply::ReloadWritten {
            receipt: manage::ReloadWriteReceipt::ConfirmedBackendUnknown,
            catalog: None, armada_tweaks_active: false,
        }).is_ok());
        assert_eq!(page.collect_stage(1), Some(BACK));
        assert_eq!(page.notice, Notice::ReloadWrittenHealthUnknown);
        assert!(!page.stage_receipt.synced);
        assert!(plugin_is_quarantined(plugin));
        assert!(clear_plugin_quarantine(plugin));
    }

    #[test]
    fn disk_only_notice_replaces_success_without_masking_other_notices() {
        for operation in [staging::Operation::Install, staging::Operation::Uninstall] {
            let applied = Notice::StageApplied { operation, grants: staging::GrantInvalidation::Cleared { revoked: 0 } };
            let unverified = StageReceipt { synced: false };
            let (notice, warning) = unverified.list_notice(applied);
            assert_eq!(notice, Notice::Start);
            assert_eq!(warning, Some(t!("The plugin change was saved to disk, but the Loader state was not verified. Refresh the list or reload Decky Loader.")));
            assert_eq!(StageReceipt { synced: true }.list_notice(applied), (applied, None));
            assert_eq!(unverified.list_notice(Notice::Unknown), (Notice::Unknown, None));
        }
    }

    #[test]
    fn only_a_verified_non_npu_install_may_clear_old_isolation() {
        let verified = StageReceipt { synced: true };
        let unverified = StageReceipt { synced: false };
        assert!(verified.clears_isolation(staging::Operation::Install, "Fixture"));
        assert!(!unverified.clears_isolation(staging::Operation::Install, "Fixture"));
        assert!(!verified.clears_isolation(staging::Operation::Uninstall, "Fixture"));
        assert!(!verified.clears_isolation(staging::Operation::Upgrade, "Fixture"));
        assert!(!verified.clears_isolation(staging::Operation::Rollback, "Fixture"));
        assert!(!verified.clears_isolation(staging::Operation::Install, "Odin3 NPU Power"));
    }
}

#[cfg(test)]
mod grants_tests {
    use super::*;

    fn sample_item(id: &str, root: bool) -> GrantItem {
        GrantItem::from(grants::Entry {
            name: "Uninstalled Plugin".into(),
            version: "1.2.3".into(),
            method: "apply_profile".into(),
            root,
            id: id.into(),
        })
    }

    fn grant_job(owner: u64, writing: bool) -> (GrantPending, mpsc::Sender<GrantReply>) {
        let (tx, rx) = mpsc::channel();
        let task = tokio::spawn(std::future::pending::<()>());
        (GrantPending { owner, task, rx, writing }, tx)
    }

    #[test]
    fn short_hash_distinguishes_variants_and_hides_raw_ids() {
        let a = controls::short_hash("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        let b = controls::short_hash("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210");
        assert_eq!(a, "01234567");
        assert_eq!(b, "fedcba98");
        let c = controls::short_hash("same-prefix:secret-arg-one");
        let d = controls::short_hash("same-prefix:secret-arg-two");
        assert_eq!(c.len(), 8);
        assert_eq!(d.len(), 8);
        assert_ne!(c, d);
        assert!(!c.contains("secret") && c.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!d.contains("secret") && d.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn grants_navigation_restores_manage_and_grant_focus() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        let parent = qa_id("decky-manage");
        section.focus.current = Some(parent);
        page.open(&mut section);

        section.focus.current = Some(qa_id(GRANTS_BTN));
        section.scroll.pos = 42.0;
        page.grants.enter(Some(7));
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(BACK));

        let item = sample_item("0123456789abcdef", true);
        let item_focus = controls::grant_id(&item.id);
        page.grants.entries = Some(vec![item.clone()]);
        section.focus.current = Some(item_focus);
        section.scroll.pos = 88.0;

        page.grants.review = Some(GrantReview {
            entry: item,
            confirm_id: qa_id("decky-manage-grant-confirm").with(1u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(CANCEL));

        assert!(page.back(&mut section));
        assert!(page.grants.open && page.grants.review.is_none());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 88.0);

        assert!(page.back(&mut section));
        assert!(!page.grants.open);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(section.scroll.pos, 42.0);

        assert!(page.back(&mut section));
        assert!(!page.is_open());
        assert_eq!(section.focus.current, Some(parent));
    }

    #[test]
    fn manage_open_and_back_never_leave_focus_on_qam_tab_bar() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        section.focus.current =
            Some(super::super::super::qa_tab_id(super::super::super::Section::Decky));
        section.focus.by_pointer = true;

        page.open(&mut section);
        assert!(page.is_open());
        assert_eq!(section.focus.current, Some(qa_id(BACK)));
        assert!(!section.focus.by_pointer);
        assert_eq!(page.default_focus(), qa_id(BACK));

        // Returning when parent focus had been on the top QAM tab bar restores Manage plugins button.
        assert!(page.back(&mut section));
        assert!(!page.is_open());
        assert_eq!(section.focus.current, Some(qa_id("decky-manage")));
        assert!(!section.focus.by_pointer);
    }

    #[tokio::test]
    async fn grants_blur_and_account_change_discard_stale_state() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.enter(Some(101));
        page.grants.entries = Some(vec![sample_item("aaaa1111bbbb2222", false)]);
        page.grants.review = Some(GrantReview {
            entry: sample_item("aaaa1111bbbb2222", false),
            confirm_id: qa_id("decky-manage-grant-confirm").with(2u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(101, true);
        page.grants.pending = Some(job);

        page.blur();
        assert!(page.grants.review.is_none());
        assert!(page.grants.entries.is_none());
        assert!(page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_err()
        );

        // Switching account resets notice/entries and ignores stale replies from the old owner.
        let (stale, tx) = grant_job(101, false);
        page.grants.pending = Some(stale);
        assert!(page.grants.sync_owner(Some(202)));
        assert_eq!(page.grants.notice, GrantNotice::Start);
        assert!(tx.send(GrantReply::Listed(Some(vec![]))).is_err());
        assert!(page.grants.sync_owner(None));
        assert_eq!(page.grants.owner, None);
    }

    #[tokio::test]
    async fn grants_collect_tracks_revoke_results_and_preserves_unknown_on_failed_refresh() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.enter(Some(55));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(0));

        // An already-absent grant (NotFound) still ran a clean barrier and must
        // refresh cleanly without showing a false failure banner.
        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::NotFound,
                entries: Some(vec![sample_item("aaaa1111bbbb2222", false)]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::NotFound,
                entries: None,
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::RevokedUnverified);
        assert!(page.grants.entries.is_none());

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Failed,
                entries: Some(vec![sample_item("1111222233334444", false)]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::RevokeFailed);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));

        let (job, tx) = grant_job(55, true);
        page.grants.pending = Some(job);
        drop(tx);
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(page.grants.entries.is_none());

        let (job, tx) = grant_job(55, false);
        page.grants.pending = Some(job);
        assert!(tx.send(GrantReply::Listed(None)).is_ok());
        assert!(page.grants.collect(Some(55)));
        assert_eq!(page.grants.notice, GrantNotice::Unknown);
        assert!(page.grants.refresh_error);
    }

    #[test]
    fn local_bridge_read_grant_renders_friendly_label() {
        let friendly = t!("Local read-only connection");
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        assert_eq!(controls::grant_method_label("local_bridge_read"), friendly);
        assert!(!controls::grant_method_label("local_bridge_read").contains("local_bridge_read"));
        assert_eq!(
            controls::grant_scope_detail("local_bridge_read", id),
            format!("{friendly} · #01234567")
        );

        assert_eq!(controls::grant_method_label("apply_profile"), "apply_profile");
        assert_eq!(
            controls::grant_scope_detail("apply_profile", id),
            t!("Method {method} · #{hash}", method = "apply_profile", hash = "01234567")
        );
        assert_eq!(controls::grant_method_label("bad\u{202e}x"), t!("Unknown"));
    }

    #[tokio::test]
    async fn back_protected_inactive_frame_preserves_state_and_focus_while_blur_and_owner_cancel() {
        let mut input = egui::InputState::default();
        input.raw.focused = true;
        assert!(input_focused(&input));
        input.events.push(egui::Event::WindowFocused(false));
        assert!(!input_focused(&input));
        input.events.clear();
        input.raw.focused = false;
        assert!(!input_focused(&input));

        let mut page = Management::default();
        let mut section = SectionState::default();
        let parent = qa_id("decky-manage");
        section.focus.current = Some(parent);
        page.open(&mut section);
        page.notice = Notice::Ready;

        // Enter Saved permissions from Manage plugins and open a revoke confirmation.
        section.focus.current = Some(qa_id(GRANTS_BTN));
        section.scroll.pos = 36.0;
        page.grants.enter(Some(7));
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(BACK));

        let item = sample_item("0123456789abcdef", true);
        let item_focus = controls::grant_id(&item.id);
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.notice = GrantNotice::Ready;
        section.focus.current = Some(item_focus);
        section.scroll.pos = 72.0;

        page.grants.review = Some(GrantReview {
            entry: item.clone(),
            confirm_id: qa_id("decky-manage-grant-confirm").with(1u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        page.remember_list(&mut section);
        section = SectionState::default();
        section.focus.current = Some(qa_id(CANCEL));

        // B -> protected inactive frame (same-batch B+A) -> next active frame.
        assert!(page.back(&mut section));
        assert!(page.grants.open && page.grants.review.is_none());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 72.0);
        assert!(page.suppress);

        // Protected inactive frame while raw window focused: early return, no input, state & focus preserved.
        assert_eq!(page.prepare_frame(Some(7), true, false, true), FrameAction::Protected);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));
        assert_eq!(page.grants.notice, GrantNotice::Ready);
        assert!(page.list.is_some());
        assert_eq!(section.focus.current, Some(item_focus));
        assert_eq!(section.scroll.pos, 72.0);
        // Same-batch A cannot slip through: suppress stays armed until the first active frame paints.
        assert!(page.suppress);

        // Next active frame proceeds with restored focus and cached entries intact.
        assert_eq!(page.prepare_frame(Some(7), true, true, true), FrameAction::Proceed);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(1));
        assert_eq!(section.focus.current, Some(item_focus));
        assert!(std::mem::take(&mut page.suppress));
        assert!(!page.suppress);

        // B out of Saved permissions -> protected inactive frame -> active frame keeps Manage focus.
        assert!(page.back(&mut section));
        assert!(!page.grants.open);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(section.scroll.pos, 36.0);
        assert_eq!(page.prepare_frame(Some(7), true, false, true), FrameAction::Protected);
        assert_eq!(page.notice, Notice::Ready);
        assert_eq!(section.focus.current, Some(qa_id(GRANTS_BTN)));
        assert_eq!(page.prepare_frame(Some(7), true, true, true), FrameAction::Proceed);
        assert_eq!(page.notice, Notice::Ready);

        // True window blur still cancels review, aborts pending task, and clears cached state.
        page.grants.enter(Some(7));
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.notice = GrantNotice::Ready;
        page.grants.review = Some(GrantReview {
            entry: item.clone(),
            confirm_id: qa_id("decky-manage-grant-confirm").with(2u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(7, false);
        page.grants.pending = Some(job);
        assert_eq!(page.prepare_frame(Some(7), false, false, true), FrameAction::Blur);
        assert!(page.grants.review.is_none());
        assert!(page.grants.entries.is_none());
        assert!(page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Expired);
        assert!(tx.send(GrantReply::Listed(Some(vec![]))).is_err());

        // Owner change cancels immediately even on an inactive frame, and logout closes Saved permissions.
        page.grants.entries = Some(vec![item.clone()]);
        page.grants.review = Some(GrantReview {
            entry: item,
            confirm_id: qa_id("decky-manage-grant-confirm").with(3u64),
            until: Instant::now() + REVIEW_LIMIT,
            shown_at: None,
        });
        let (job, tx) = grant_job(7, true);
        page.grants.pending = Some(job);
        assert_eq!(page.prepare_frame(Some(8), true, false, true), FrameAction::FocusBack);
        assert!(page.grants.open);
        assert_eq!(page.grants.owner, Some(8));
        assert!(page.grants.entries.is_none() && page.grants.review.is_none() && page.grants.pending.is_none());
        assert_eq!(page.grants.notice, GrantNotice::Start);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_err()
        );

        assert_eq!(page.prepare_frame(None, true, false, true), FrameAction::FocusBack);
        assert!(!page.grants.open);
        assert_eq!(page.grants.owner, None);
    }
}

#[cfg(test)]
mod management_test_fixtures {
    use super::super::inventory::Plugin;
    use super::{StagePending, StageReply, Status, manage, mpsc};
    use std::{fs, path::Path};

    pub(super) fn write_package(dir: &Path, name: &str, version: &str, code: &str, root: bool) {
        fs::create_dir_all(dir.join("dist")).unwrap();
        let flags = if root { r#"["root"]"# } else { "[]" };
        fs::write(
            dir.join("plugin.json"),
            format!(r#"{{"name":"{name}","api_version":1,"flags":{flags},"author":"Aurora QA"}}"#),
        )
        .unwrap();
        fs::write(dir.join("package.json"), format!(r#"{{"version":"{version}"}}"#)).unwrap();
        fs::write(dir.join("dist/index.js"), code).unwrap();
    }

    pub(super) fn local_plugin(name: &str, version: &str) -> Plugin {
        Plugin {
            name: name.into(),
            version: Some(version.into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some(version.into()),
        }
    }

    pub(super) fn loader_entry(name: &str, version: &str, hidden: bool, disabled: bool) -> manage::Entry {
        manage::Entry {
            name: name.into(),
            version: Some(version.into()),
            hidden,
            disabled,
        }
    }

    pub(super) fn stage_job(writing: bool) -> (StagePending, mpsc::Sender<StageReply>) {
        let (tx, rx) = mpsc::channel();
        let task = tokio::spawn(std::future::pending::<()>());
        (
            StagePending {
                task,
                rx,
                writing,
                downloading: false,
            },
            tx,
        )
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::management_test_fixtures::{loader_entry, local_plugin, stage_job, write_package};
    use super::*;
    use std::cell::RefCell;
    use std::fs;

    struct TestGrantStore {
        entries: RefCell<Vec<grants::Entry>>,
    }

    impl TestGrantStore {
        fn new(entries: Vec<grants::Entry>) -> Self {
            Self {
                entries: RefCell::new(entries),
            }
        }
    }

    impl staging::GrantStore for TestGrantStore {
        fn list(&self, _owner: u64) -> Option<Vec<grants::Entry>> {
            Some(self.entries.borrow().clone())
        }

        fn revoke_outcome(&self, _owner: u64, id: &str) -> grants::RevokeOutcome {
            let mut list = self.entries.borrow_mut();
            let before = list.len();
            list.retain(|entry| entry.id != id);
            if list.len() < before {
                grants::RevokeOutcome::Removed
            } else {
                grants::RevokeOutcome::NotFound
            }
        }
    }

    fn grant_item(id: &str, plugin: &str) -> GrantItem {
        GrantItem::from(grants::Entry {
            name: plugin.into(),
            version: "1.0.0".into(),
            method: "apply_profile".into(),
            root: false,
            id: id.into(),
        })
    }

    fn grant_job(owner: u64, writing: bool) -> (GrantPending, mpsc::Sender<GrantReply>) {
        let (tx, rx) = mpsc::channel();
        let task = tokio::spawn(std::future::pending::<()>());
        (GrantPending { owner, task, rx, writing }, tx)
    }

    #[test]
    fn odin3_npu_power_is_strictly_read_only_across_all_controls_and_validations() {
        let entries = vec![
            loader_entry("Alpha", "1.0.0", false, false),
            loader_entry("Odin3 NPU Power", "0.1.1", false, false),
            loader_entry("Beta", "2.0.0", true, false),
        ];
        let local = Inventory {
            plugins: vec![
                local_plugin("Alpha", "1.0.0"),
                local_plugin("Odin3 NPU Power", "0.1.1"),
                local_plugin("Beta", "2.0.0"),
            ],
            ..Default::default()
        };

        let npu_controls = controls::plugin_controls("v3.3.1", false, &entries, &local, None, 1).unwrap();
        assert!(npu_controls.read_only);
        assert!(npu_controls.actions.is_empty());
        assert!(npu_controls.rollback_version.is_none());

        for action in [
            manage::Action::MoveUp,
            manage::Action::MoveDown,
            manage::Action::Hide,
            manage::Action::Show,
            manage::Action::Enable,
            manage::Action::Disable,
            manage::Action::Reload,
        ] {
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &entries, &local, 1, action),
                Err(Failure::Rejected),
                "expected read-only rejection for {action:?}"
            );
        }

        assert_eq!(
            controls::validate_rollback_target("v3.3.1", &entries, &local, None, 1),
            Err(staging::StageError::ReadOnlyLocked)
        );

        let notice = controls::message(Notice::ReadOnlyLocked);
        assert_eq!(
            notice,
            Some(t!(
                "Odin3 NPU Power is strictly read-only. Write and lifecycle controls are disabled."
            ))
        );

        // Sibling plugins remain fully manageable with expected lifecycle/reorder/visibility controls.
        let alpha_controls = controls::plugin_controls("v3.3.1", false, &entries, &local, None, 0).unwrap();
        assert!(!alpha_controls.read_only);
        assert!(alpha_controls.staging_unverified);
        assert_eq!(
            alpha_controls.actions,
            vec![
                manage::Action::MoveDown,
                manage::Action::Hide,
                manage::Action::Disable,
                manage::Action::Reload,
            ]
        );
        let beta_controls = controls::plugin_controls("v3.3.1", false, &entries, &local, None, 2).unwrap();
        assert_eq!(
            beta_controls.actions,
            vec![
                manage::Action::MoveUp,
                manage::Action::Show,
                manage::Action::Disable,
                manage::Action::Reload,
            ]
        );
        // Alphabetical mode disables reorder while keeping visibility and lifecycle actions intact.
        let alpha_sorted = controls::plugin_controls("v3.3.1", true, &entries, &local, None, 0).unwrap();
        assert!(!alpha_sorted.actions.contains(&manage::Action::MoveDown));
        assert_eq!(
            controls::validate_plugin_action("v3.3.1", true, &entries, &local, 0, manage::Action::MoveDown),
            Err(Failure::Unavailable)
        );
    }

    #[test]
    fn root_plugins_expose_and_validate_loader_ws_reload_and_enable_while_preserving_npu_and_fail_closed_guards() {
        // (a) Non-NPU root plugins (`Armada Emulation` P03b.04 & `Armada Store` P04b.05)
        // expose and validate Reload (when enabled) and Enable (when disabled) cleanly
        // because lifecycle writes route exclusively via official PluginLoader v3.3.1 WS RPC.
        for (name, ver) in [("Armada Emulation", "0.1.2"), ("Armada Store", "0.1.5")] {
            let mut root_plugin = local_plugin(name, ver);
            root_plugin.root = true;
            let local = Inventory { plugins: vec![root_plugin], ..Default::default() };

            // Enabled: Disable + Reload exposed & valid; Enable rejected as Unavailable.
            let enabled_entries = vec![loader_entry(name, ver, false, false)];
            let enabled_ctrl = controls::plugin_controls("v3.3.1", false, &enabled_entries, &local, None, 0).unwrap();
            assert!(!enabled_ctrl.read_only);
            assert!(enabled_ctrl.actions.contains(&manage::Action::Reload));
            assert!(enabled_ctrl.actions.contains(&manage::Action::Disable));
            assert!(!enabled_ctrl.actions.contains(&manage::Action::Enable));
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, manage::Action::Reload),
                Ok(())
            );
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, manage::Action::Disable),
                Ok(())
            );
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &enabled_entries, &local, 0, manage::Action::Enable),
                Err(Failure::Unavailable)
            );

            // Disabled: Enable exposed & valid; Reload/Disable rejected as Unavailable.
            let disabled_entries = vec![loader_entry(name, ver, false, true)];
            let disabled_ctrl = controls::plugin_controls("v3.3.1", false, &disabled_entries, &local, None, 0).unwrap();
            assert!(!disabled_ctrl.read_only);
            assert!(disabled_ctrl.actions.contains(&manage::Action::Enable));
            assert!(!disabled_ctrl.actions.contains(&manage::Action::Reload));
            assert!(!disabled_ctrl.actions.contains(&manage::Action::Disable));
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 0, manage::Action::Enable),
                Ok(())
            );
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &disabled_entries, &local, 0, manage::Action::Reload),
                Err(Failure::Unavailable)
            );
        }

        // (b) `Odin3 NPU Power` (`is_npu_locked`) remains 100% locked read-only even when `root == true`.
        let mut npu_root = local_plugin("Odin3 NPU Power", "0.1.1");
        npu_root.root = true;
        let npu_local = Inventory { plugins: vec![npu_root], ..Default::default() };
        for disabled in [false, true] {
            let npu_entries = vec![loader_entry("Odin3 NPU Power", "0.1.1", false, disabled)];
            let npu_ctrl = controls::plugin_controls("v3.3.1", false, &npu_entries, &npu_local, None, 0).unwrap();
            assert!(npu_ctrl.read_only);
            assert!(npu_ctrl.actions.is_empty());
            assert!(npu_ctrl.rollback_version.is_none());
            for action in [
                manage::Action::MoveUp,
                manage::Action::MoveDown,
                manage::Action::Hide,
                manage::Action::Show,
                manage::Action::Enable,
                manage::Action::Disable,
                manage::Action::Reload,
            ] {
                assert_eq!(
                    controls::validate_plugin_action("v3.3.1", false, &npu_entries, &npu_local, 0, action),
                    Err(Failure::Rejected),
                    "Odin3 NPU Power (root=true, disabled={disabled}) must reject {action:?}"
                );
            }
        }

        // (c1) Quarantined root plugin STILL omits Enable/Reload and rejects them with Failure::Rejected.
        const QUARANTINED_ROOT: &str = "__test_quarantined_root_armada_emulation__";
        struct QuarantineGuard(&'static str);
        impl Drop for QuarantineGuard {
            fn drop(&mut self) {
                let _ = clear_plugin_quarantine(self.0);
            }
        }
        let _guard = QuarantineGuard(QUARANTINED_ROOT);
        for _ in 0..super::super::health_guard::MAX_CRASHES {
            let _ = record_runtime_crash(QUARANTINED_ROOT);
        }
        assert!(plugin_is_quarantined(QUARANTINED_ROOT));
        let mut quarantined_root = local_plugin(QUARANTINED_ROOT, "0.1.2");
        quarantined_root.root = true;
        let q_local = Inventory { plugins: vec![quarantined_root], ..Default::default() };
        for disabled in [false, true] {
            let q_entries = vec![loader_entry(QUARANTINED_ROOT, "0.1.2", false, disabled)];
            let actions = controls::plugin_controls("v3.3.1", false, &q_entries, &q_local, None, 0)
                .unwrap()
                .actions;
            assert_eq!(actions.contains(&manage::Action::Disable), !disabled);
            for activation in [manage::Action::Enable, manage::Action::Reload] {
                assert!(!actions.contains(&activation));
                assert_eq!(
                    controls::validate_plugin_action("v3.3.1", false, &q_entries, &q_local, 0, activation),
                    Err(Failure::Rejected)
                );
            }
        }

        // (c2) Unsupported API (`!(0..=3)`) on a root plugin STILL omits Enable/Reload and rejects with Failure::Version.
        for bad_api in [None, Some(4)] {
            let mut bad_root = local_plugin("Armada Emulation", "0.1.2");
            bad_root.root = true;
            bad_root.api_version = bad_api;
            let bad_local = Inventory { plugins: vec![bad_root], ..Default::default() };
            let enabled_entries = vec![loader_entry("Armada Emulation", "0.1.2", false, false)];
            let enabled_actions = controls::plugin_controls("v3.3.1", false, &enabled_entries, &bad_local, None, 0)
                .unwrap()
                .actions;
            assert!(enabled_actions.contains(&manage::Action::Disable));
            assert!(!enabled_actions.contains(&manage::Action::Reload));
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &enabled_entries, &bad_local, 0, manage::Action::Reload),
                Err(Failure::Version)
            );
            let disabled_entries = vec![loader_entry("Armada Emulation", "0.1.2", false, true)];
            let disabled_actions = controls::plugin_controls("v3.3.1", false, &disabled_entries, &bad_local, None, 0)
                .unwrap()
                .actions;
            assert!(!disabled_actions.contains(&manage::Action::Enable));
            assert_eq!(
                controls::validate_plugin_action("v3.3.1", false, &disabled_entries, &bad_local, 0, manage::Action::Enable),
                Err(Failure::Version)
            );
        }

        // (c3) Version mismatch and incomplete inventory on a root plugin STILL fail closed.
        let mut mismatch_root = local_plugin("Armada Store", "0.1.6");
        mismatch_root.root = true;
        let mismatch_local = Inventory { plugins: vec![mismatch_root], ..Default::default() };
        let store_entries = vec![loader_entry("Armada Store", "0.1.5", false, false)];
        assert!(controls::plugin_controls("v3.3.1", false, &store_entries, &mismatch_local, None, 0).is_none());
        assert!(controls::validate_plugin_action(
            "v3.3.1",
            false,
            &store_entries,
            &mismatch_local,
            0,
            manage::Action::Reload,
        )
        .is_err());

        let mut incomplete_root = local_plugin("Armada Store", "0.1.5");
        incomplete_root.root = true;
        let incomplete_local = Inventory {
            plugins: vec![incomplete_root],
            unreadable: 1,
            ..Default::default()
        };
        assert!(controls::plugin_controls("v3.3.1", false, &store_entries, &incomplete_local, None, 0).is_none());
        assert!(controls::validate_plugin_action(
            "v3.3.1",
            false,
            &store_entries,
            &incomplete_local,
            0,
            manage::Action::Reload,
        )
        .is_err());

        assert_ne!(controls::message(Notice::QuarantineReviewChanged), controls::message(Notice::QuarantineCleared));
    }

    #[test]
    fn version_mismatch_and_incomplete_inventory_fail_closed_without_enabling_mutations() {
        let entries = vec![loader_entry("Alpha", "1.0.0", false, false)];
        let mismatched = Inventory {
            plugins: vec![local_plugin("Alpha", "1.0.1")],
            ..Default::default()
        };
        assert!(controls::plugin_controls("v3.3.1", false, &entries, &mismatched, None, 0).is_none());
        assert!(controls::validate_plugin_action("v3.3.1", false, &entries, &mismatched, 0, manage::Action::Reload).is_err());

        let incomplete = Inventory {
            plugins: vec![local_plugin("Alpha", "1.0.0")],
            unreadable: 1,
            ..Default::default()
        };
        assert!(controls::plugin_controls("v3.3.1", false, &entries, &incomplete, None, 0).is_none());
        assert_eq!(
            controls::validate_rollback_target("v3.3.1", &entries, &incomplete, None, 0),
            Err(staging::StageError::PreconditionChanged)
        );

        let matching = Inventory {
            plugins: vec![local_plugin("Alpha", "1.0.0")],
            ..Default::default()
        };
        // Loader v3.4.0 (>= 3.3.1 && < 4.0.0) is supported; v3.3.0 and v4.0.0 are rejected.
        assert!(controls::plugin_controls("v3.4.0", false, &entries, &matching, None, 0).is_some());
        assert_eq!(
            controls::validate_plugin_action("v3.4.0", false, &entries, &matching, 0, manage::Action::Hide),
            Ok(())
        );
        for unsupported in ["v3.3.0", "v4.0.0"] {
            assert!(controls::plugin_controls(unsupported, false, &entries, &matching, None, 0).is_none());
            assert_eq!(
                controls::validate_plugin_action(unsupported, false, &entries, &matching, 0, manage::Action::Hide),
                Err(Failure::Version)
            );
        }
    }

    #[tokio::test]
    async fn staged_upgrade_rollback_default_cancel_and_sibling_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let homebrew = tmp.path().join("homebrew");
        let plugins_root = homebrew.join("plugins");
        let sources = tmp.path().join("sources");
        fs::create_dir_all(&plugins_root).unwrap();

        // Install sibling Beta and read-only Odin3 NPU Power 0.1.1 alongside Alpha.
        write_package(
            &plugins_root.join("alpha-plugin"),
            "Alpha",
            "1.0.0",
            "export default function alphaV1() { return 1; }",
            false,
        );
        write_package(
            &plugins_root.join("beta-plugin"),
            "Beta",
            "3.0.0",
            "export default function betaStable() { return 3; }",
            false,
        );
        write_package(
            &plugins_root.join("odin3-npu-power"),
            "Odin3 NPU Power",
            "0.1.1",
            "export default function npuReadOnly() { return 0; }",
            false,
        );
        let beta_before = staging::compute_package_digest(&plugins_root.join("beta-plugin")).unwrap();
        assert_eq!(
            staging::compute_package_digest(&plugins_root.join("odin3-npu-power")),
            Err(staging::StageError::ReadOnlyLocked)
        );
        let npu_snapshot = || {
            (
                fs::read(plugins_root.join("odin3-npu-power/plugin.json")).unwrap(),
                fs::read(plugins_root.join("odin3-npu-power/package.json")).unwrap(),
                fs::read(plugins_root.join("odin3-npu-power/dist/index.js")).unwrap(),
            )
        };
        let npu_before = npu_snapshot();

        let alpha_v2_src = sources.join("alpha-v2");
        write_package(
            &alpha_v2_src,
            "Alpha",
            "2.0.0",
            "export default function alphaV2() { return 2; }",
            true,
        );
        let alpha_v2_digest = staging::compute_package_digest(&alpha_v2_src).unwrap();

        let lifecycle = staging::PluginLifecycle::for_homebrew(&homebrew);

        // Odin3 NPU Power refuses staged upgrade and rollback at the lifecycle boundary too.
        let npu_v2_src = sources.join("npu-v2");
        write_package(
            &npu_v2_src,
            "Odin3 NPU Power",
            "0.1.2",
            "export default function npuV2() { return 9; }",
            false,
        );
        assert_eq!(
            lifecycle.preview_upgrade(&npu_v2_src, "odin3-npu-power", &"0".repeat(64)).err(),
            Some(staging::StageError::ReadOnlyLocked)
        );
        assert_eq!(
            lifecycle.preview_rollback("Odin3 NPU Power").err(),
            Some(staging::StageError::ReadOnlyLocked)
        );

        // 1. Staged upgrade preview enters default-Cancel review; Back cancels cleanly without mutating anything.
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);

        let upgrade_plan = lifecycle
            .preview_upgrade(&alpha_v2_src, "alpha-plugin", &alpha_v2_digest)
            .unwrap();
        assert_eq!(upgrade_plan.preview().operation, staging::Operation::Upgrade);
        assert!(upgrade_plan.preview().will_create_backup);
        assert!(upgrade_plan.preview().will_invalidate_grants);
        assert!(upgrade_plan.preview().root_escalated);

        let focus = page.accept_staged_plan(upgrade_plan, 10);
        assert_eq!(focus, CANCEL);
        assert!(page.stage_review.is_some());

        assert!(page.back(&mut section));
        assert!(page.stage_review.is_none());
        assert_eq!(section.focus.current, Some(qa_id(BACK)));
        // Live Alpha stayed at v1.0.0, sibling Beta and NPU stayed untouched.
        assert!(fs::read_to_string(plugins_root.join("alpha-plugin/package.json")).unwrap().contains("1.0.0"));
        assert_eq!(staging::compute_package_digest(&plugins_root.join("beta-plugin")).unwrap(), beta_before);
        assert_eq!(npu_snapshot(), npu_before);

        // 2. Commit staged upgrade and verify sibling grants/files remain isolated.
        let grant_store = TestGrantStore::new(vec![
            grants::Entry {
                name: "Alpha".into(),
                version: "1.0.0".into(),
                method: "apply".into(),
                root: false,
                id: "aaaa".repeat(16),
            },
            grants::Entry {
                name: "Beta".into(),
                version: "3.0.0".into(),
                method: "apply".into(),
                root: false,
                id: "bbbb".repeat(16),
            },
        ]);
        let upgrade_plan = lifecycle
            .preview_upgrade(&alpha_v2_src, "alpha-plugin", &alpha_v2_digest)
            .unwrap();
        let outcome = upgrade_plan.commit_with_grants(Some(42), &grant_store).unwrap();
        assert_eq!(outcome.active.version, "2.0.0");
        assert_eq!(outcome.grants, staging::GrantInvalidation::Cleared { revoked: 1 });
        // Beta's grant and files are completely unaffected.
        assert_eq!(grant_store.entries.borrow().len(), 1);
        assert_eq!(grant_store.entries.borrow()[0].name, "Beta");
        assert_eq!(staging::compute_package_digest(&plugins_root.join("beta-plugin")).unwrap(), beta_before);
        assert_eq!(npu_snapshot(), npu_before);

        // 3. Controls surface the verified rollback backup version for Alpha only.
        let stage_state = lifecycle.load_state().unwrap();
        let entries = vec![
            loader_entry("Alpha", "2.0.0", false, false),
            loader_entry("Beta", "3.0.0", false, false),
            loader_entry("Odin3 NPU Power", "0.1.1", false, false),
        ];
        let local = Inventory {
            plugins: vec![
                local_plugin("Alpha", "2.0.0"),
                local_plugin("Beta", "3.0.0"),
                local_plugin("Odin3 NPU Power", "0.1.1"),
            ],
            ..Default::default()
        };
        let alpha_after = controls::plugin_controls("v3.3.1", false, &entries, &local, Some(&stage_state), 0).unwrap();
        assert_eq!(alpha_after.rollback_version.as_deref(), Some("1.0.0"));
        assert_eq!(
            controls::validate_rollback_target("v3.3.1", &entries, &local, Some(&stage_state), 0),
            Ok("Alpha".into())
        );
        assert_eq!(
            controls::validate_rollback_target("v3.3.1", &entries, &local, Some(&stage_state), 1),
            Err(staging::StageError::NoRollbackBackup)
        );
        assert_eq!(
            controls::validate_rollback_target("v3.3.1", &entries, &local, Some(&stage_state), 2),
            Err(staging::StageError::ReadOnlyLocked)
        );

        // 4. Failed staged upgrade (digest mismatch) produces clear failure notice and corrupts nothing.
        let (job, tx) = stage_job(false);
        page.stage_pending = Some(job);
        let bad_err = lifecycle
            .preview_upgrade(&alpha_v2_src, "alpha-plugin", &"f".repeat(64))
            .err()
            .unwrap();
        assert!(tx.send(StageReply::Prepared(Err(bad_err))).is_ok());
        assert_eq!(page.collect_stage(11), Some(BACK));
        assert_eq!(page.notice, Notice::StageFailed(StageFailure::DigestMismatch));
        assert!(controls::message(page.notice).is_some());
        assert!(fs::read_to_string(plugins_root.join("alpha-plugin/package.json")).unwrap().contains("2.0.0"));
        assert_eq!(staging::compute_package_digest(&plugins_root.join("beta-plugin")).unwrap(), beta_before);

        // 5. Staged rollback enters default-Cancel review and restores Alpha v1.0.0 cleanly.
        let rollback_plan = lifecycle.preview_rollback("Alpha").unwrap();
        assert_eq!(rollback_plan.preview().operation, staging::Operation::Rollback);
        let (job, tx) = stage_job(false);
        page.stage_pending = Some(job);
        assert!(tx.send(StageReply::Prepared(Ok(rollback_plan))).is_ok());
        assert_eq!(page.collect_stage(12), Some(CANCEL));
        let staged_review = page.stage_review.take().unwrap();
        let rollback_outcome = staged_review.plan.commit_with_grants(Some(42), &grant_store).unwrap();
        assert_eq!(rollback_outcome.active.version, "1.0.0");
        assert!(fs::read_to_string(plugins_root.join("alpha-plugin/package.json")).unwrap().contains("1.0.0"));
        assert_eq!(staging::compute_package_digest(&plugins_root.join("beta-plugin")).unwrap(), beta_before);
        assert_eq!(npu_snapshot(), npu_before);

        // 6. Abandoning an in-flight staged write sets Notice::Unknown without auto-retry.
        let (job, tx) = stage_job(true);
        page.stage_pending = Some(job);
        page.blur();
        assert!(page.stage_pending.is_none());
        assert!(tx.send(StageReply::Unknown).is_err());
        assert_eq!(page.notice, Notice::Unknown);
    }

    #[tokio::test]
    async fn per_entry_grant_revocation_updates_immediately_and_keeps_gamepad_focus_safe() {
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.grants.enter(Some(77));

        let a = grant_item("aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111", "Alpha");
        let b = grant_item("bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222", "Beta");
        let c = grant_item("cccc3333cccc3333cccc3333cccc3333cccc3333cccc3333cccc3333cccc3333", "Gamma");

        // Revoking middle entry B focuses surviving neighbor C immediately.
        page.grants.entries = Some(vec![a.clone(), b.clone(), c.clone()]);
        page.grants.prepare_revoke_focus(&b.id);
        let (job, tx) = grant_job(77, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![a.clone(), c.clone()]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(77)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.entries.as_ref().map(Vec::len), Some(2));
        assert_eq!(page.grants.take_restored_focus(), Some(controls::grant_id(&c.id)));
        assert_eq!(page.grants.take_restored_focus(), None);

        // Revoking last entry C focuses previous surviving neighbor A.
        page.grants.prepare_revoke_focus(&c.id);
        let (job, tx) = grant_job(77, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![a.clone()]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(77)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.take_restored_focus(), Some(controls::grant_id(&a.id)));

        // Revoking the final entry A falls back safely to None (so focus remains on Back).
        page.grants.prepare_revoke_focus(&a.id);
        let (job, tx) = grant_job(77, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(77)));
        assert_eq!(page.grants.notice, GrantNotice::Revoked);
        assert_eq!(page.grants.take_restored_focus(), None);

        // Fail closed if a revoked entry unexpectedly reappears in the refreshed snapshot.
        page.grants.entries = Some(vec![a.clone(), b.clone()]);
        page.grants.prepare_revoke_focus(&a.id);
        let (job, tx) = grant_job(77, true);
        page.grants.pending = Some(job);
        assert!(
            tx.send(GrantReply::Revoked {
                outcome: grants::RevokeOutcome::Removed,
                entries: Some(vec![a.clone(), b.clone()]),
            })
            .is_ok()
        );
        assert!(page.grants.collect(Some(77)));
        assert_eq!(page.grants.notice, GrantNotice::RevokeFailed);
        assert_eq!(page.grants.take_restored_focus(), None);
    }
}

#[cfg(test)]
mod health_and_rollback_tests {
    use super::management_test_fixtures::{loader_entry, local_plugin, stage_job, write_package};
    use super::*;
    use std::fs;

    #[test]
    fn quarantine_reset_review_starts_on_cancel_and_does_not_clear_other_plugins() {
        let plugin = "Wave9B Quarantine Confirmation Fixture";
        let sibling = "Wave9B Other Fixture";
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        for _ in 0..super::super::health_guard::MAX_CRASHES {
            record_runtime_crash(plugin);
            record_runtime_crash(sibling);
        }
        assert!(matches!(page.review_quarantine(plugin.into(), 8), Navigation::Focus(CANCEL)));
        assert!(page.back(&mut section));
        assert!(plugin_is_quarantined(plugin));
        assert!(plugin_is_quarantined(sibling));
        assert!(clear_plugin_quarantine(plugin));
        assert!(plugin_is_quarantined(sibling));
        assert!(clear_plugin_quarantine(sibling));
    }

    #[test]
    fn manual_release_binds_package_identity_and_this_quarantine_without_starting_a_sibling() {
        let name = "Wave21 isolated synthetic";
        let other = "Wave21 sibling synthetic";
        let isolate = |name: &str| {
            for _ in 0..super::super::health_guard::MAX_CRASHES { record_runtime_crash(name); }
            record_runtime_rpc_timeout(name);
        };
        let id = RetryIdentity { version: "1".into(), root: false, api: Some(1) };
        let ticket = || { let mut t = QuarantineReview::capture(name.into(), None); t.identity = Some(id.clone()); t };
        isolate(name); isolate(other);
        let summary = plugin_health(name);
        assert!(summary.quarantined && summary.crashes_in_window > 0 && summary.rpc_timeouts_in_window == 1);
        assert!(!controls::quarantine_reason(summary).is_empty());
        assert!(!ticket().clear_identity(Some(RetryIdentity { version: "2".into(), ..id.clone() })));
        assert!(plugin_is_quarantined(name));
        let obsolete = ticket();
        assert!(ticket().clear_identity(Some(id.clone())));
        assert!(plugin_can_load(name) && plugin_is_quarantined(other)); // no Loader RPC or implicit start
        isolate(name);
        assert!(!obsolete.clear_identity(Some(id.clone())));
        assert!(plugin_is_quarantined(name) && plugin_is_quarantined(other));
        assert!(ticket().clear_identity(Some(id.clone())));
        assert!(clear_plugin_quarantine(other));
        assert!(!clear_plugin_quarantine(other));
    }

    #[test]
    fn health_guard_quarantine_isolates_crash_loop_and_resets_cleanly() {
        let mut page = Management::default();
        assert!(!page.is_plugin_quarantined("Crashy"));
        assert!(!page.is_plugin_quarantined("Healthy"));

        for i in 1..super::super::health_guard::MAX_CRASHES {
            let h = page.record_plugin_crash("Crashy");
            assert_eq!(h.crashes_in_window, i);
            assert!(!h.quarantined);
        }
        let quarantined = page.record_plugin_crash("Crashy");
        assert!(quarantined.quarantined);
        assert_eq!(
            quarantined.notice,
            Some(super::super::health_guard::QUARANTINE_NOTICE_KEY)
        );
        assert_eq!(
            plugin_quarantine_notice("Crashy"),
            Some(t!("This plugin exited abnormally multiple times and loading is paused to protect the UI. You can reset and retry manually."))
        );
        assert!(page.is_plugin_quarantined("Crashy"));
        // Runtime crashes recorded directly via `record_runtime_crash` are visible
        // through the unified process-wide `HealthGuard`.
        assert!(lock_health_guard().is_quarantined("Crashy"));
        // Sibling plugin remains completely unaffected.
        assert!(!page.is_plugin_quarantined("Healthy"));
        let rpc = page.record_plugin_rpc_timeout("Healthy");
        assert_eq!(rpc.rpc_timeouts_in_window, 1);
        assert!(!rpc.quarantined);

        // Manual user reset clears quarantine and fault history.
        assert!(page.reset_plugin_quarantine("Crashy"));
        assert!(!page.reset_plugin_quarantine("Crashy"));
        assert!(!page.is_plugin_quarantined("Crashy"));
        assert_eq!(page.plugin_health("Crashy").crashes_in_window, 0);
        // Clean up shared guard state for sibling plugin as well.
        lock_health_guard().on_plugin_reload("Healthy");
    }

    #[test]
    fn npu_protection_locks_odin3_npu_power_read_only() {
        assert!(is_npu_protected("Odin3 NPU Power"));
        assert!(is_npu_protected("odin3-npu-power"));
        assert!(is_npu_protected("Odin3 NPU Power 0.1.1"));
        assert!(!is_npu_protected("Alpha"));
    }

    fn store_origin_fixture(version: &str, artifact: &str) -> staging::StorePluginEntry {
        staging::StorePluginEntry {
            name: "Same name".into(),
            author: "Synthetic".into(),
            description: String::new(),
            tags: Vec::new(),
            version: version.into(),
            download_url: format!("https://example.invalid/{artifact}"),
        }
    }

    #[test]
    fn w52_store_preview_back_restores_only_fresh_exact_artifact() {
        let original = store_origin_fixture("2", "a");
        let changed = store_origin_fixture("3", "a");
        let other = store_origin_fixture("2", "b");
        let update = staging::StoreUpdateCandidate {
            plugin_name: original.name.clone(),
            installed_version: "1".into(),
            available: original.clone(),
        };
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open_store(&mut section);
        page.store.search = controls::PluginSearch::fixture("same name");
        page.store.updates_only_filter = true;
        page.store.entries = Some(vec![other.clone(), original.clone()]);
        // Fresh visits must not expose earlier checked catalog entries.
        page.store.open_fresh();
        assert!(page.store.entries.is_none());
        page.store.search = controls::PluginSearch::fixture("same name");
        page.store.updates_only_filter = true;
        page.store.entries = Some(vec![other.clone(), original.clone()]);
        // The activated row can differ from the previous pad-focused row.
        page.store.last_row = Some(StoreIdentity::from_entry(&other));
        page.remember_store_preview_origin(&original, None);
        page.store.close();
        page.store_direct_entry = false;
        assert!(page.back(&mut section));
        assert!(page.store.open && page.store_direct_entry && page.store.updates_only_filter);
        assert!(page.store.search.filter().matches(["Same name"]));
        assert!(page.store.entries.is_none() && page.stage_review.is_none());
        assert_eq!(section.focus.current, Some(store_refresh_id()));

        // Failure remains visibly unavailable, but a later explicit retry can
        // restore the exact selected artifact, not a same-name replacement.
        page.store.failed = true;
        assert_eq!(page.store.focus_after_fetch(std::slice::from_ref(&update)), store_refresh_id());
        assert_eq!(page.store.last_row, Some(StoreIdentity::from_entry(&original)));
        page.store.failed = false;
        page.store.entries = Some(vec![changed.clone(), other.clone(), original.clone()]);
        assert_eq!(page.store.focus_after_fetch(std::slice::from_ref(&update)), StoreIdentity::row_id(&original));

        page.store.entries = Some(vec![changed, other]);
        assert_eq!(page.store.focus_after_fetch(std::slice::from_ref(&update)), store_refresh_id());
        assert!(page.store.last_row.is_none());
        assert!(page.back(&mut section));
        assert!(!page.is_open());
    }

    #[test]
    fn w52_checked_update_origin_preserves_exact_versions_and_refuses_ambiguous_suggestions() {
        let original = store_origin_fixture("2.0.0", "a");
        let other = store_origin_fixture("3.0.0", "b");
        let installed = vec![(original.name.clone(), "1.0.0".to_owned())];
        let updates = store_update_candidates(&installed, std::slice::from_ref(&original));
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].available, original);
        assert!(store_update_candidates(&installed, &[original.clone(), other]).is_empty());

        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.store.updates_checked = true;
        page.remember_store_preview_origin(&original, Some("1.0.0".into()));
        page.store.close();
        assert!(page.back(&mut section));
        assert!(!page.store.open && page.store.updates_checked && page.store.entries.is_none());
        assert_eq!(section.focus.current, Some(qa_id("decky-manage-check-updates")));
        assert_eq!(page.store.last_checked_update, Some(CheckedUpdateReturn {
            identity: StoreIdentity::from_entry(&original),
            installed_version: "1.0.0".into(),
            owns_focus: true,
        }));
    }

    #[tokio::test]
    async fn w53_decky_late_checked_update_does_not_steal_new_navigation_focus() {
        let original = store_origin_fixture("2.0.0", "a");
        let installed = super::refresh_return_tests::catalog(&[&original.name]);
        let expected = StoreIdentity::row_id(&original).with("1");
        for succeeded in [false, true] {
            for movement in [0, 1, 2] {
                let mut page = Management::default();
                let mut section = SectionState::default();
                page.open(&mut section);
                page.remember_store_preview_origin(&original, Some("1".into()));
                assert!(page.back(&mut section));
                assert_eq!(section.focus.current, Some(checked_updates_id()));

                let (tx, rx) = mpsc::channel();
                page.store.pending = Some(StorePending { task: tokio::spawn(async {}), rx });
                assert!(!page.store.collect());
                let new_focus = controls::catalog_search_id();
                if movement != 0 {
                    section.focus.redirect_direction(new_focus);
                    page.store.observe_checked_update_focus(section.focus.current);
                }
                if movement == 2 {
                    section.focus.redirect_direction(checked_updates_id());
                }
                let outcome = if succeeded { Ok(vec![original.clone()]) }
                    else { Err(staging::StageError::PreconditionChanged) };
                tx.send(outcome).unwrap();
                assert!(page.store.collect());
                page.store.observe_checked_update_focus(section.focus.current);
                let landing = page.store.checked_update_focus_after_progress(Some(&installed));
                assert_eq!(landing, (movement == 0).then_some(
                    if succeeded { expected } else { checked_updates_id() },
                ));
                // Navigation relinquishes only automatic focus, not the data.
                assert_eq!(page.store.entries.is_some(), succeeded);
                assert_eq!(page.store.failed, !succeeded);
            }
        }
    }

    #[test]
    fn store_pagination_focus_uses_destination_id_once_and_discards_stale_targets() {
        let mut store = StoreBrowser::default();
        let matched = 2 * staging::MAX_STORE_ENTRIES + 1;
        let window = |page| StoreWindow { page, matched, rows: vec![] };
        store.page_focus = Some((1, true));
        assert_eq!(store.take_page_focus(&window(1)), Some(store_page_id(1, true)));
        assert_eq!(store.take_page_focus(&window(1)), None);
        store.page_focus = Some((2, false));
        assert_eq!(store.take_page_focus(&window(2)), Some(store_page_id(2, false)));
        store.page_focus = Some((2, true));
        assert_eq!(store.take_page_focus(&window(2)), None); // no Next on last page
        store.page_focus = Some((2, false));
        assert_eq!(store.take_page_focus(&window(0)), None); // clamped after shrink
        store.page_focus = Some((1, true));
        store.reset_window();
        assert_eq!(store.take_page_focus(&window(1)), None);
    }

    #[tokio::test]
    async fn w52_store_return_duplicate_and_owner_retirement_are_fail_closed() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let original = store_origin_fixture("2", "a");
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open_store(&mut section);
        page.store.last_row = Some(StoreIdentity::from_entry(&original));
        page.store.entries = Some(vec![original.clone(), original.clone()]);
        assert_eq!(page.store.focus_after_fetch(&[]), store_refresh_id());
        assert!(page.store.last_row.is_none());

        page.grants.sync_owner(Some(11));
        page.remember_store_preview_origin(&original, None);
        page.store.close();
        assert!(page.store_return.is_some());
        page.prepare_frame(Some(22), true, true, true);
        assert!(page.store_return.is_none());
        assert!(!page.restore_store_preview_origin(&mut section));

        page.store.open_fresh();
        page.remember_store_preview_origin(&original, None);
        page.blur();
        assert!(page.store_return.is_none());
        assert!(!page.restore_store_preview_origin(&mut section));

        // M31M: Store and CheckUpdates preview failures (Prepared(Err), Disconnected,
        // NPU ReadOnlyLocked rejection) and confirmed launch_stage_commit must all
        // retire store_return so a later Back from the management list exits management
        // instead of reopening the stale Store view or writing CheckedUpdateReturn.
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 760.0));
        let theme = ui::Theme::default();

        for checked_ver in [None, Some("1.0.0".to_owned())] {
            for mode in ["prepared_err", "disconnected", "npu_rejected"] {
                let mut p = Management::default();
                let mut sec = SectionState::default();
                sec.focus.current = Some(qa_id("decky-manage"));
                if checked_ver.is_none() {
                    p.open_store(&mut sec);
                } else {
                    p.open(&mut sec);
                    p.store.updates_checked = true;
                }
                p.remember_store_preview_origin(&original, checked_ver.clone());
                p.store.close();
                p.store_direct_entry = false;
                assert!(p.store_return.is_some(), "{mode} must start with store_return");

                let (job, tx) = stage_job(false);
                p.stage_pending = Some(job);
                match mode {
                    "prepared_err" => {
                        tx.send(StageReply::Prepared(Err(staging::StageError::DigestMismatch)))
                            .unwrap();
                    }
                    "disconnected" => {
                        drop(tx);
                    }
                    "npu_rejected" => {
                        tx.send(StageReply::Prepared(Err(staging::StageError::ReadOnlyLocked)))
                            .unwrap();
                    }
                    _ => unreachable!(),
                }

                // Collect through the real headless verification screen, consuming
                // textures on the persistent Context cache before asserting.
                let mut focus = Focus::default();
                focus.current = Some(qa_id(BACK));
                p.suppress = false;
                let mut nav = None;
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(viewport),
                        ..Default::default()
                    },
                    |ui| {
                        focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut rows = DrawerRows {
                            ui,
                            theme: &theme,
                            focus: &mut focus,
                            clip: viewport,
                            span: viewport.x_range().shrink(16.0),
                            y: 0.0,
                            s: 1.0,
                            active: true,
                            place: Place::Page,
                            open_style: true,
                        };
                        let res = p.show_unconfirmed_stage(&mut rows, &ctx, false);
                        if ui.ctx().current_pass_index() == 0 {
                            nav = res;
                        }
                    },
                );
                textures.finish(&mut out);

                assert!(
                    matches!(nav, Some(Navigation::Focus(target)) if target == BACK),
                    "{mode} ({checked_ver:?}): expected Focus(BACK)"
                );
                assert!(p.stage_pending.is_none() && p.stage_review.is_none());
                assert!(
                    p.store_return.is_none(),
                    "{mode} ({checked_ver:?}): store_return must be retired"
                );
                assert!(
                    p.store.last_checked_update.is_none(),
                    "{mode} ({checked_ver:?}): last_checked_update must remain cleared"
                );
                if mode == "npu_rejected" {
                    assert_eq!(p.notice, Notice::ReadOnlyLocked);
                }

                // Subsequent Back on the management list must exit management cleanly,
                // never resurrecting Store or CheckedUpdateReturn.
                assert!(p.back(&mut sec));
                assert!(!p.is_open(), "{mode} ({checked_ver:?}): Back must exit management");
                assert!(!p.store.open);
                assert!(p.store.last_checked_update.is_none());
            }

            // Confirmed launch_stage_commit also retires store_return immediately.
            let tmp = tempfile::tempdir().unwrap();
            let homebrew = tmp.path().join("homebrew");
            fs::create_dir_all(homebrew.join("plugins")).unwrap();
            fs::create_dir_all(homebrew.join("services")).unwrap();
            let src = tmp.path().join("commit-pkg");
            write_package(&src, "Store Commit Target", "2.0.0", "export default 2;", false);
            let sha = staging::compute_package_digest(&src).unwrap();
            let lifecycle = staging::PluginLifecycle::for_homebrew(&homebrew);
            let plan = lifecycle.preview_install(&src, "store-commit-target", &sha).unwrap();

            let mut p = Management::default();
            let mut sec = SectionState::default();
            if checked_ver.is_none() {
                p.open_store(&mut sec);
            } else {
                p.open(&mut sec);
                p.store.updates_checked = true;
            }
            p.remember_store_preview_origin(&original, checked_ver.clone());
            p.store.close();
            p.store_direct_entry = false;
            assert!(p.store_return.is_some());

            let rt = tokio::runtime::Handle::current();
            p.launch_stage_commit(
                ctx.clone(),
                Some(91),
                plan,
                StageBackend::PreviewOnly(homebrew.clone()),
                move |_| (rt, None, Vec::new()),
            );
            assert!(
                p.store_return.is_none(),
                "launch_stage_commit ({checked_ver:?}) must retire store_return immediately"
            );
            assert!(p.store.last_checked_update.is_none());
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(job) = p.stage_pending.as_ref() {
                    if job.task.is_finished() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("preview-only commit task finished");
            assert_eq!(p.collect_stage(30), Some(BACK));
            assert!(p.store_return.is_none() && p.store.last_checked_update.is_none());
            assert!(p.back(&mut sec));
            assert!(!p.is_open(), "Back after confirmed commit ({checked_ver:?}) must exit management");
            assert!(!p.store.open && p.store.last_checked_update.is_none());
        }
    }

    #[test]
    fn m31m_apply_to_picker_and_enable_clear_lifecycle_backoff_without_touching_source_quarantine_or_siblings() {
        use super::super::health_guard::MAX_CRASHES;
        use super::super::host::{
            RuntimeFault, check_plugin_attach_for_test, record_plugin_fault_for_test,
            reset_verified_plugin_backoff,
        };
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        let target_unavail = "M31mPickerUnavailable";
        let target_version = "M31mPickerVersion";
        let target_source = "M31mPickerSource";
        let target_mismatch = "M31mPickerMismatch";
        let target_quarantined = "M31mPickerQuarantined";
        let sibling_disabled = "M31mPickerSiblingDisabled";
        let enable_target = "M31mEnableTarget";
        let enable_quarantined = "M31mEnableQuarantined";
        let enable_sibling = "M31mEnableSibling";

        let all_names = [
            target_unavail,
            target_version,
            target_source,
            target_mismatch,
            target_quarantined,
            sibling_disabled,
            enable_target,
            enable_quarantined,
            enable_sibling,
        ];
        for name in all_names {
            reset_verified_plugin_backoff(name);
            let _ = clear_plugin_quarantine(name);
        }

        // Quarantine two synthetic plugins via the real HealthGuard path.
        for q in [target_quarantined, enable_quarantined] {
            for _ in 0..MAX_CRASHES {
                let _ = record_runtime_crash(q);
            }
            assert!(plugin_is_quarantined(q));
        }

        // 1. Inject stale lifecycle faults (Unavailable / Version), Fault::Source, and sibling faults.
        record_plugin_fault_for_test(target_unavail, RuntimeFault::Loader(Failure::Unavailable));
        record_plugin_fault_for_test(target_version, RuntimeFault::Loader(Failure::Version));
        record_plugin_fault_for_test(target_source, RuntimeFault::Source);
        record_plugin_fault_for_test(target_mismatch, RuntimeFault::Loader(Failure::Unavailable));
        record_plugin_fault_for_test(target_quarantined, RuntimeFault::Loader(Failure::Unavailable));
        record_plugin_fault_for_test(sibling_disabled, RuntimeFault::Loader(Failure::Unavailable));

        assert_eq!(
            check_plugin_attach_for_test(target_unavail),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );
        assert_eq!(
            check_plugin_attach_for_test(target_version),
            Err(RuntimeFault::Loader(Failure::Version))
        );

        let mut local = Inventory {
            loader_installed: true,
            plugins: vec![
                local_plugin(target_unavail, "1.0.0"),
                local_plugin(target_version, "1.2.0"),
                local_plugin(target_source, "1.0.0"),
                local_plugin(target_mismatch, "1.0.0"),
                local_plugin(target_quarantined, "1.0.0"),
                local_plugin(sibling_disabled, "1.0.0"),
            ],
            ..Default::default()
        };
        let state = manage::Snapshot::test_snapshot(
            "v3.3.1",
            vec![
                loader_entry(target_unavail, "1.0.0", false, false),
                loader_entry(target_version, "1.2.0", false, false),
                loader_entry(target_source, "1.0.0", false, false),
                loader_entry(target_mismatch, "2.0.0", false, false),
                loader_entry(target_quarantined, "1.0.0", false, false),
                loader_entry(sibling_disabled, "1.0.0", false, true),
            ],
            false,
        );

        apply_to_picker(&mut local, &state, &[]);

        // Verified Loaded + matching version + non-quarantined entries re-enter immediately.
        assert_eq!(check_plugin_attach_for_test(target_unavail), Ok(()));
        assert_eq!(check_plugin_attach_for_test(target_version), Ok(()));
        // Fault::Source, mismatched version, HealthGuard-quarantined, and sibling faults remain blocked.
        assert_eq!(check_plugin_attach_for_test(target_source), Err(RuntimeFault::Source));
        assert_eq!(
            check_plugin_attach_for_test(target_mismatch),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );
        assert_eq!(
            check_plugin_attach_for_test(target_quarantined),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );
        assert!(plugin_is_quarantined(target_quarantined));
        assert_eq!(
            check_plugin_attach_for_test(sibling_disabled),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );

        // 2. Action::Enable verified outcome clears only the unquarantined target backoff.
        record_plugin_fault_for_test(enable_target, RuntimeFault::Loader(Failure::Unavailable));
        record_plugin_fault_for_test(enable_quarantined, RuntimeFault::Loader(Failure::Unavailable));
        record_plugin_fault_for_test(enable_sibling, RuntimeFault::Loader(Failure::Unavailable));

        // Non-verified outcomes and non-Enable actions must not clear backoff.
        assert!(!handle_verified_enable_outcome(
            Choice::Plugin(manage::Action::Enable),
            Some(enable_target),
            &Outcome::Unknown
        ));
        assert!(!handle_verified_enable_outcome(
            Choice::Plugin(manage::Action::Enable),
            Some(enable_target),
            &Outcome::Queued
        ));
        assert!(!handle_verified_enable_outcome(
            Choice::Plugin(manage::Action::Disable),
            Some(enable_target),
            &Outcome::Verified(manage::Snapshot::test_snapshot(
                "v3.3.1",
                vec![loader_entry(enable_target, "1.0.0", false, false)],
                false,
            ))
        ));
        assert_eq!(
            check_plugin_attach_for_test(enable_target),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );

        let verified_enable_state = manage::Snapshot::test_snapshot(
            "v3.3.1",
            vec![
                loader_entry(enable_target, "1.0.0", false, false),
                loader_entry(enable_quarantined, "1.0.0", false, false),
                loader_entry(enable_sibling, "1.0.0", false, false),
            ],
            false,
        );
        assert!(handle_verified_enable_outcome(
            Choice::Plugin(manage::Action::Enable),
            Some(enable_target),
            &Outcome::Verified(verified_enable_state.clone())
        ));
        assert_eq!(check_plugin_attach_for_test(enable_target), Ok(()));
        assert_eq!(
            check_plugin_attach_for_test(enable_sibling),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );

        // Quarantined plugin is never cleared by Action::Enable.
        assert!(!handle_verified_enable_outcome(
            Choice::Plugin(manage::Action::Enable),
            Some(enable_quarantined),
            &Outcome::Verified(verified_enable_state)
        ));
        assert!(plugin_is_quarantined(enable_quarantined));
        assert_eq!(
            check_plugin_attach_for_test(enable_quarantined),
            Err(RuntimeFault::Loader(Failure::Unavailable))
        );

        // 3. Headless zh-CN / English @ 100% / 142% verification of the confirmed
        //    management list (showing Verified notice without eliding quarantine state).
        let render_catalog = Catalog::new(
            local,
            state,
            None,
            &[],
        );
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                ui::install_fonts(&ctx);
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                });
                let mut textures = crate::test_textures::FrameTextures::default();
                let theme = ui::Theme::default();
                for scale in [1.0_f32, 1.42_f32] {
                    let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0 * scale, 820.0 * scale));
                    let mut focus = Focus::default();
                    let mut search = controls::PluginSearch::default();
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(12.0 * scale),
                                y: 0.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let _ = controls::list(
                                &mut rows,
                                Notice::Verified,
                                None,
                                Some(&render_catalog),
                                true,
                                controls::UpdateCheckView {
                                    checking: false,
                                    failed: false,
                                    candidates: None,
                                },
                                controls::OverlapContext {
                                    launch_options: None,
                                    armada_tweaks_active: false,
                                },
                                &mut search,
                            );
                        },
                    );
                    textures.finish(&mut out);
                    let texts: Vec<String> = out
                        .shapes
                        .iter()
                        .filter_map(|clipped| match &clipped.shape {
                            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                    assert!(
                        texts.iter().any(|s| s == t!("Decky Loader confirmed the change.")),
                        "{lang:?} scale={scale}: missing Verified notice in {texts:?}"
                    );
                }
            });
        }

        for name in all_names {
            reset_verified_plugin_backoff(name);
            let _ = clear_plugin_quarantine(name);
        }
    }

    #[test]
    fn w94_re2_management_direct_store_roundtrip_and_sticky_48px_header() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };

        // 1. Direct Store entry from root Store icon opens StoreBrowser and Back pops
        //    directly back to root picker restoring focus on decky-store.
        let mut page = Management::default();
        let mut section = SectionState::default();
        section.focus.current = Some(qa_id("decky-store"));
        section.scroll.pos = 42.0;
        page.open_store(&mut section);
        assert!(page.is_open());
        assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StoreBrowser);
        assert_eq!(section.focus.current, Some(qa_id(BACK)));
        assert!(page.back(&mut section));
        assert!(!page.is_open());
        assert_eq!(section.focus.current, Some(qa_id("decky-store")));
        assert_eq!(section.scroll.pos, 42.0);

        // 2. Store opened from inside Manage plugins returns to Manage plugins list.
        let mut section2 = SectionState::default();
        section2.focus.current = Some(qa_id("decky-manage"));
        page.open(&mut section2);
        page.store.open_fresh();
        assert_eq!(page.qa_telemetry().route, ManagementRouteStage::StoreBrowser);
        assert!(page.back(&mut section2));
        assert!(page.is_open());
        assert_eq!(page.qa_telemetry().route, ManagementRouteStage::CatalogList);
        assert_eq!(section2.focus.current, Some(qa_id("decky-manage-install-store")));
        assert!(page.back(&mut section2));
        assert!(!page.is_open());

        // 3. Unified sticky 48px management header in SteamGameMode stays pinned at
        //    viewport.top() with compact 40px left back button and zero bottom hairline.
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for font in [w::font(16.0), w::font_medium(16.0), w::font_bold(20.0)] {
            fonts.families.insert(font.family, fallback.clone());
        }
        ctx.set_fonts(fonts);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0));
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(BACK));
        let mut body_clip_top = 0.0_f32;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
            focus.begin_drawer(ui, None, false, |_| false, false);
            let mut rows = DrawerRows {
                ui,
                theme: &theme,
                focus: &mut focus,
                clip: viewport,
                span: viewport.x_range().shrink(16.0),
                y: -96.0,
                s: 1.0,
                active: true,
                place: Place::Page,
                open_style: true,
            };
            with_mgmt_header(&mut rows, "w94-mgmt-test", t!("Manage plugins"), t!("Back to plugins"), &[], |body, _, _| {
                body_clip_top = body.clip.top();
            });
        });
        textures.finish(&mut out);
        let back_rect = ctx.read_response(qa_id(BACK)).expect("mgmt sticky back").interact_rect;
        assert!((back_rect.top() - viewport.top()).abs() < 0.5, "management header must stick at viewport.top()");
        assert!((back_rect.width() - 40.0).abs() < 0.5, "management back button must be compact 40px");
        assert!((body_clip_top - super::super::STEAM_DECKY_HEADER_TOTAL).abs() < 0.5);
        assert!(!out.shapes.iter().any(|s| matches!(
            &s.shape,
            egui::Shape::LineSegment { stroke, .. } if stroke.color == SpPalette::FIELD_SEPARATOR
        )));
    }

    #[test]
    fn w97_p09b_zip_picker_supports_isolated_qa_root_and_preserves_security_bounds() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("home");
        let qa = base.path().join("agy-qa-p09b");
        let outside = base.path().join("agy-qa-p09b-evil");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&qa).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&qa, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let zip_v1 = qa.join("agy-test-vela-iso-v1.zip");
        let outside_zip = outside.join("escape.zip");
        std::fs::write(&zip_v1, b"PK\x03\x04dummy").unwrap();
        std::fs::write(&outside_zip, b"PK\x03\x04escape").unwrap();
        #[cfg(unix)]
        {
            let link_zip = qa.join("symlink-escape.zip");
            std::os::unix::fs::symlink(&outside_zip, &link_zip).unwrap();
        }

        let home_canon = std::fs::canonicalize(&home).unwrap();
        let qa_canon = std::fs::canonicalize(&qa).unwrap();
        let outside_canon = std::fs::canonicalize(&outside).unwrap();

        let mut picker = ZipPicker::open_at_with_qa_root(
            ZipPickerMode::Install,
            home_canon.clone(),
            Some(qa_canon.clone()),
        );
        assert_eq!(picker.current_dir, home_canon);
        assert_eq!(picker.active_root(), home_canon.as_path());
        assert_eq!(picker.qa_root.as_deref(), Some(qa_canon.as_path()));

        // Navigate into isolated QA staging dir.
        picker.navigate_to(qa_canon.clone());
        assert_eq!(picker.current_dir, qa_canon);
        assert_eq!(picker.active_root(), qa_canon.as_path());
        assert_eq!(picker.entries.len(), 1);
        assert_eq!(picker.entries[0].name, "agy-test-vela-iso-v1.zip");

        let selected = picker.select_file(&picker.entries[0]).expect("valid QA ZIP selected");
        assert_eq!(selected.0, std::fs::canonicalize(&zip_v1).unwrap());
        assert_eq!(selected.1, ZipPickerMode::Install);

        // Parent escape (above qa_root) and sibling prefix dir are strictly rejected.
        picker.navigate_to(qa_canon.parent().unwrap().to_path_buf());
        assert_eq!(picker.current_dir, qa_canon);
        picker.navigate_to(outside_canon);
        assert_eq!(picker.current_dir, qa_canon);

        // Symlink inside qa_root pointing outside is rejected even if forged into a PickerEntry.
        #[cfg(unix)]
        {
            let forged_link = PickerEntry {
                name: "symlink-escape.zip".into(),
                path: qa_canon.join("symlink-escape.zip"),
                is_dir: false,
            };
            assert!(picker.select_file(&forged_link).is_none());

            // Post-open TOCTOU chmod o+w on qa_root fails closed.
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&qa_canon, std::fs::Permissions::from_mode(0o777)).unwrap();
            assert!(picker.select_file(&picker.entries[0]).is_none());
            std::fs::set_permissions(&qa_canon, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn w105_catalog_list_sticky_header_dpad_navigation_emits_exact_labels_and_reaches_root_plugins() {
        use crate::bigpicture::{
            focus::{Dir, Place},
            menu::scroll_body_with_follow,
            quick_access::{Section, SectionState, qa_tab_id, take_steam_sticky_header},
            steam_skin_switch::ActiveSkin,
            steam_ui::qam::rail,
        };

        let plugin_specs: [(&str, &str, bool, bool); 9] = [
            ("Tech Collections", "0.25.1", false, true),
            ("Odin3 NPU Power", "0.1.1", true, false),
            ("Vela", "0.2.5", false, false),
            ("LSFG-VK + SGSR", "1.0.4", false, false),
            ("Armada Emulation", "0.1.2", true, false),
            ("Armada Control", "0.1.0", true, false),
            ("Armada Store", "0.2.0", true, false),
            ("Decky Clash ARM64", "1.3.4", false, false),
            ("Wine Cellar", "0.1.7", false, false),
        ];

        let local_plugins: Vec<super::super::Plugin> = plugin_specs
            .iter()
            .map(|&(name, ver, root, _)| super::super::Plugin {
                name: name.to_owned(),
                version: Some(ver.to_owned()),
                api_version: Some(1),
                root,
                status: Status::Loaded,
                loaded_version: Some(ver.to_owned()),
            })
            .collect();
        let loader_entries: Vec<manage::Entry> = plugin_specs
            .iter()
            .map(|&(name, ver, _, hidden)| manage::Entry {
                name: name.to_owned(),
                version: Some(ver.to_owned()),
                hidden,
                disabled: false,
            })
            .collect();
        let snapshot = manage::Snapshot::test_snapshot("v3.3.1", loader_entries.clone(), false);
        let catalog = Catalog::new(
            Inventory {
                plugins: local_plugins,
                version: Some("v3.3.1".to_owned()),
                ..Default::default()
            },
            snapshot,
            None,
            &[],
        );

        let rail_ids = [
            qa_tab_id(Section::Notifications),
            qa_tab_id(Section::Friends),
            qa_tab_id(Section::System),
            qa_tab_id(Section::Performance),
            qa_tab_id(Section::Media),
            qa_tab_id(Section::Decky),
        ];

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut fonts = egui::FontDefinitions::default();
                let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
                for font in [
                    w::font(15.0),
                    w::font(16.0),
                    w::font(17.5),
                    w::font(19.0),
                    w::font(23.0),
                    w::font_medium(14.0),
                    w::font_medium(15.0),
                    w::font_medium(16.0),
                    w::font_medium(18.0),
                    w::font_semibold(20.5),
                    w::font_bold(20.0),
                ] {
                    fonts.families.insert(font.family, fallback.clone());
                }
                ctx.set_fonts(fonts);
                ctx.data_mut(|d| {
                    d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
                });

                let viewport = Rect::from_min_size(pos2(1495.0, 56.0), vec2(425.0, 964.0));
                let theme = ui::Theme::default();
                let s = 1.42_f32;
                let mut section = SectionState::default();
                let mut plugin_search = controls::PluginSearch::default();
                let mut time = 1.0_f64;

                let expected_back = if lang == i18n::Lang::SimplifiedChinese { "返回" } else { t!("Back") };
                let mut expected_stops: Vec<(Id, String)> = vec![
                    (qa_id(BACK), expected_back.to_owned()),
                    (qa_id("decky-manage-refresh"), t!("Refresh").to_owned()),
                    (qa_id(GRANTS_BTN), t!("Saved permissions").to_owned()),
                    (qa_id("decky-manage-install-zip"), t!("Install plugin (Local ZIP)").to_owned()),
                    (qa_id("decky-manage-install-store"), t!("Install plugin (Store)").to_owned()),
                    (qa_id("decky-manage-check-updates"), t!("Check updates").to_owned()),
                    (qa_id("decky-manage-sort"), t!("Plugin order").to_owned()),
                    // The installed list now includes a real focusable search
                    // editor. The empty persistent draft exposes every plugin.
                    (qa_id("decky-manage-search"), t!("Search").to_owned()),
                ];
                for entry in catalog.entries() {
                    expected_stops.push((controls::selected_id(entry), entry.name.clone()));
                }

                let mut run_catalog_frame = |section: &mut SectionState, time: &mut f64, dir: Option<Dir>| -> Option<String> {
                    *time += 0.05;
                    crate::bigpicture::qa_state::begin_explicit_labels(true);
                    bp_paint::qa_begin_frame(true);
                    let mut observed_label = None;
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
                            time: Some(*time),
                            ..Default::default()
                        },
                        |ui| {
                            let _ = rail::begin_focus(
                                ui,
                                &mut section.focus,
                                rail::RailInput {
                                    preferred_entry: &[],
                                    visible_tabs: &rail_ids,
                                    active_tab: qa_tab_id(Section::Decky),
                                    decky_subpage: true,
                                    dir,
                                    pressed: false,
                                    active: true,
                                },
                            );
                            for (idx, &tab_id) in rail_ids.iter().enumerate() {
                                let r = Rect::from_min_size(pos2(1428.0, 100.0 + idx as f32 * 91.0), vec2(67.0, 91.0));
                                let _ = section.focus.item(ui, tab_id, r, viewport, Place::Bar);
                            }
                            let top = viewport.top() - section.scroll.pos;
                            let mut body_ui = crate::bigpicture::menu::clipped_child(ui, viewport, viewport);
                            let mut rows = DrawerRows {
                                ui: &mut body_ui,
                                theme: &theme,
                                focus: &mut section.focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0 * s),
                                y: top,
                                s,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let _ = with_mgmt_header(
                                &mut rows,
                                "decky-mgmt-main",
                                t!("Manage plugins"),
                                t!("Back to plugins"),
                                &[],
                                |body, _, _| {
                                    controls::list(
                                        body,
                                        Notice::Ready,
                                        None,
                                        Some(&catalog),
                                        true,
                                        controls::UpdateCheckView {
                                            checking: false,
                                            failed: false,
                                            candidates: None,
                                        },
                                        controls::OverlapContext::default(),
                                        &mut plugin_search,
                                    )
                                },
                            );
                            let height = rows.y - top + 44.0 * s;
                            section.focus.end(&[qa_id(BACK)], qa_id(BACK));
                            let sticky = take_steam_sticky_header(ui.ctx());
                            section.reveal_steam_row_with_sticky_header(
                                viewport,
                                height,
                                s,
                                false,
                                None,
                                sticky.as_ref(),
                            );
                            scroll_body_with_follow(
                                ui,
                                &section.focus,
                                &mut section.scroll,
                                viewport,
                                height,
                                0.0,
                                true,
                                sticky.is_none(),
                            );
                            if let Some((rect, _)) = section.focus.focused() {
                                observed_label = crate::bigpicture::qa_state::lookup_explicit_label(
                                    section.focus.current,
                                    rect,
                                )
                                .or_else(|| bp_paint::qa_lookup_label(rect));
                            }
                        },
                    );
                    textures.finish(&mut out);
                    bp_paint::qa_begin_frame(false);
                    crate::bigpicture::qa_state::begin_explicit_labels(false);
                    observed_label
                };

                // First paint chooses the default through Focus::end. A
                // subsequent neutral paint actually registers the BACK label.
                run_catalog_frame(&mut section, &mut time, None);
                assert_eq!(section.focus.current, Some(expected_stops[0].0));
                let label0 = run_catalog_frame(&mut section, &mut time, None);
                assert_eq!(section.focus.current, Some(expected_stops[0].0));
                assert_eq!(label0.as_deref(), Some(expected_stops[0].1.as_str()));

                // DPAD_DOWN from sticky header BACK through every management button and all 9 installed plugins
                // (including Armada Emulation, Armada Store, Odin3 NPU Power, and Wine Cellar).
                for (expected_id, expected_label) in &expected_stops[1..] {
                    let lbl = run_catalog_frame(&mut section, &mut time, Some(Dir::Down));
                    assert_eq!(
                        section.focus.current,
                        Some(*expected_id),
                        "DPAD_DOWN ({lang:?}) must leave sticky header and reach {expected_label}"
                    );
                    assert_eq!(
                        lbl.as_deref(),
                        Some(expected_label.as_str()),
                        "QA focused_label ({lang:?}) mismatch on {expected_label}"
                    );
                }

                // Snap scroll to bottom target and walk DPAD_UP cleanly back through Refresh to sticky header BACK.
                section.scroll.pos = section.scroll.target;
                for (expected_id, expected_label) in expected_stops[..expected_stops.len() - 1].iter().rev() {
                    let lbl = run_catalog_frame(&mut section, &mut time, Some(Dir::Up));
                    assert_eq!(
                        section.focus.current,
                        Some(*expected_id),
                        "DPAD_UP ({lang:?}) must walk back to {expected_label}"
                    );
                    assert_eq!(
                        lbl.as_deref(),
                        Some(expected_label.as_str()),
                        "DPAD_UP QA focused_label ({lang:?}) mismatch on {expected_label}"
                    );
                    if *expected_id == qa_id("decky-manage-refresh") || *expected_id == qa_id(BACK) {
                        assert!(
                            section.scroll.target <= 0.5,
                            "{expected_label} ({lang:?}) must reveal cleanly without sticky-header clipping (target={})",
                            section.scroll.target
                        );
                    }
                }

                // Verify plugin_detail on Armada Emulation (root) exposes Reload plugin with exact label,
                // while Odin3 NPU Power remains strictly read-only with zero lifecycle actions.
                let armada_idx = catalog
                    .entries()
                    .iter()
                    .position(|e| e.name == "Armada Emulation")
                    .expect("Armada Emulation entry");
                let npu_idx = catalog
                    .entries()
                    .iter()
                    .position(|e| e.name == "Odin3 NPU Power")
                    .expect("Odin3 NPU Power entry");
                let reload_id = controls::selected_id(&catalog.entries()[armada_idx]).with("reload");
                let mut detail_section = SectionState::default();
                detail_section.focus.current = Some(reload_id);
                crate::bigpicture::qa_state::begin_explicit_labels(true);
                bp_paint::qa_begin_frame(true);
                let mut reload_label = None;
                let mut npu_items = Vec::new();
                let mut out_detail = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0, 1080.0))),
                        time: Some(time + 0.05),
                        ..Default::default()
                    },
                    |ui| {
                        detail_section.focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut rows = DrawerRows {
                            ui,
                            theme: &theme,
                            focus: &mut detail_section.focus,
                            clip: viewport,
                            span: viewport.x_range().shrink(16.0 * s),
                            y: viewport.top(),
                            s,
                            active: true,
                            place: Place::Page,
                            open_style: true,
                        };
                        let _ = catalog.details(&mut rows, Selection::Loader(armada_idx), None);
                        if let Some((rect, _)) = detail_section.focus.focused() {
                            reload_label = crate::bigpicture::qa_state::lookup_explicit_label(Some(reload_id), rect);
                        }

                        let mut npu_focus = crate::bigpicture::focus::Focus::default();
                        npu_focus.begin_drawer(ui, None, false, |_| false, false);
                        let mut npu_rows = DrawerRows {
                            ui,
                            theme: &theme,
                            focus: &mut npu_focus,
                            clip: viewport,
                            span: viewport.x_range().shrink(16.0 * s),
                            y: viewport.top(),
                            s,
                            active: true,
                            place: Place::Page,
                            open_style: true,
                        };
                        let _ = catalog.details(&mut npu_rows, Selection::Loader(npu_idx), None);
                        let npu_entry = &catalog.entries()[npu_idx];
                        for suffix in ["reload", "enable", "disable", "hide", "show", "update", "rollback", "uninstall"] {
                            if npu_focus.exists(controls::selected_id(npu_entry).with(suffix)) {
                                npu_items.push(suffix);
                            }
                        }
                    },
                );
                textures.finish(&mut out_detail);
                bp_paint::qa_begin_frame(false);
                crate::bigpicture::qa_state::begin_explicit_labels(false);
                assert_eq!(reload_label.as_deref(), Some(t!("Reload plugin")));
                assert!(npu_items.is_empty(), "Odin3 NPU Power must expose zero lifecycle controls: {npu_items:?}");

                // Pressing B on catalog_list pops cleanly back to Decky root on decky-manage.
                let mut page = Management::default();
                let mut root_section = SectionState::default();
                root_section.focus.current = Some(qa_id("decky-manage"));
                page.open(&mut root_section);
                assert!(page.is_open());
                assert_eq!(root_section.focus.current, Some(qa_id(BACK)));
                assert!(page.back(&mut root_section));
                assert!(!page.is_open());
                assert_eq!(root_section.focus.current, Some(qa_id("decky-manage")));
            });
        }
    }

    #[test]
    fn m30zu_unreleasable_quarantine_hides_fake_button_and_detail_clear_shows_receipt() {
        use crate::bigpicture::{
            focus::{Focus, Place},
            steam_skin_switch::ActiveSkin,
        };
        use super::super::inventory::Plugin;

        let releasable = "M30ZU Releasable Fixture";
        let root_plugin = "M30ZU Root Fixture";
        let sibling = "M30ZU Sibling Fixture";

        let isolate = |name: &str| {
            for _ in 0..super::super::health_guard::MAX_CRASHES {
                record_runtime_crash(name);
            }
            assert!(plugin_is_quarantined(name));
        };
        let make_plugin = |name: &str, root: bool| Plugin {
            name: name.to_owned(),
            version: Some("1.0.0".into()),
            api_version: Some(2),
            root,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let plugins = vec![
            make_plugin(releasable, false),
            make_plugin(root_plugin, true),
            make_plugin(sibling, false),
        ];
        let entries: Vec<manage::Entry> = plugins
            .iter()
            .map(|p| manage::Entry {
                name: p.name.clone(),
                version: p.version.clone(),
                disabled: false,
                hidden: false,
            })
            .collect();
        let make_catalog = || {
            Catalog::new(
                Inventory {
                    plugins: plugins.clone(),
                    version: Some("v3.3.1".into()),
                    ..Default::default()
                },
                manage::Snapshot::test_snapshot("v3.3.1", entries.clone(), false),
                None,
                &[],
            )
        };

        isolate(releasable);
        isolate(root_plugin);
        isolate(sibling);

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), ActiveSkin::SteamGameMode);
        });
        let mut textures = crate::test_textures::FrameTextures::default();
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(440.0, 960.0));
        let theme = ui::Theme::default();

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0_f32, 1.42_f32] {
                    // 1. List with catalog == None: never renders fake Reset quarantine buttons.
                    let mut page = Management::default();
                    let mut section = SectionState::default();
                    page.open(&mut section);
                    page.catalog = None;
                    let mut focus = Focus::default();
                    let mut has_releasable_btn = false;
                    let mut has_root_btn = false;
                    let mut out = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0),
                                y: 20.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            assert!(page.show_list_quarantine(&mut rows, false).is_none());
                            has_releasable_btn = rows.focus.exists(qa_id("decky-health-reset-list").with(releasable));
                            has_root_btn = rows.focus.exists(qa_id("decky-health-reset-list").with(root_plugin));
                        },
                    );
                    let no_catalog_texts: Vec<String> = out
                        .shapes
                        .iter()
                        .filter_map(|clipped| match &clipped.shape {
                            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                    textures.finish(&mut out);
                    assert!(!has_releasable_btn && !has_root_btn);
                    assert!(no_catalog_texts.iter().any(|s| {
                        s == t!("Isolation was not cleared. Refresh the plugin list and review the current package before retrying.")
                    }));

                    // 2. List with catalog == Some: releasable renders button, root does not.
                    page.catalog = Some(make_catalog());
                    let mut focus_list = Focus::default();
                    let mut list_has_releasable = false;
                    let mut list_has_root = false;
                    let mut out_list = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus_list.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus_list,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0),
                                y: 20.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            assert!(page.show_list_quarantine(&mut rows, false).is_none());
                            list_has_releasable = rows.focus.exists(qa_id("decky-health-reset-list").with(releasable));
                            list_has_root = rows.focus.exists(qa_id("decky-health-reset-list").with(root_plugin));
                        },
                    );
                    let list_texts: Vec<String> = out_list
                        .shapes
                        .iter()
                        .filter_map(|clipped| match &clipped.shape {
                            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                    textures.finish(&mut out_list);
                    assert!(list_has_releasable, "releasable plugin must render list reset button ({lang:?}@{scale})");
                    assert!(!list_has_root, "root plugin must not render fake list reset button ({lang:?}@{scale})");
                    assert!(list_texts.iter().any(|s| s == t!("This plugin requests root access.")));

                    // 3. Detail of root plugin: no fake reset button.
                    let root_idx = page
                        .catalog
                        .as_ref()
                        .unwrap()
                        .entries()
                        .iter()
                        .position(|e| e.name == root_plugin)
                        .unwrap();
                    page.selected = Some(Selection::Loader(root_idx));
                    let mut focus_root = Focus::default();
                    let mut detail_has_root_btn = false;
                    let mut out_root = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus_root.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus_root,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0),
                                y: 20.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let catalog = page.catalog.as_ref().unwrap();
                            assert!(page.show_detail_health(&mut rows, catalog, Selection::Loader(root_idx), false).is_none());
                            detail_has_root_btn = rows.focus.exists(qa_id("decky-health-reset-detail").with(root_plugin));
                        },
                    );
                    textures.finish(&mut out_root);
                    assert!(!detail_has_root_btn, "root plugin detail must not render fake reset button");

                    // 4. Detail of releasable plugin: confirm ClearQuarantine shows receipt, focuses stable refresh, keeps sibling quarantined.
                    let rel_idx = page
                        .catalog
                        .as_ref()
                        .unwrap()
                        .entries()
                        .iter()
                        .position(|e| e.name == releasable)
                        .unwrap();
                    page.selected = Some(Selection::Loader(rel_idx));
                    let ticket = QuarantineReview::capture(releasable.to_owned(), page.catalog.as_ref());
                    let nav = page.confirm_clear_quarantine(ticket);
                    assert!(matches!(nav, Navigation::Focus(key) if key == controls::DETAIL_REFRESH_KEY));
                    assert_eq!(page.notice, Notice::QuarantineCleared);
                    assert!(!plugin_is_quarantined(releasable));
                    assert!(plugin_is_quarantined(sibling));
                    assert!(plugin_is_quarantined(root_plugin));

                    let mut focus_detail = Focus::default();
                    let mut has_detail_refresh = false;
                    let mut has_rel_reset_after = false;
                    let mut out_detail = ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(viewport),
                            ..Default::default()
                        },
                        |ui| {
                            focus_detail.begin_drawer(ui, None, false, |_| false, false);
                            let mut rows = DrawerRows {
                                ui,
                                theme: &theme,
                                focus: &mut focus_detail,
                                clip: viewport,
                                span: viewport.x_range().shrink(16.0),
                                y: 20.0,
                                s: scale,
                                active: true,
                                place: Place::Page,
                                open_style: true,
                            };
                            let catalog = page.catalog.as_ref().unwrap();
                            let _ = page.show_detail_health(&mut rows, catalog, Selection::Loader(rel_idx), false);
                            let _ = page.show_detail_content(&mut rows, catalog, Selection::Loader(rel_idx), None);
                            has_detail_refresh = rows.focus.exists(controls::detail_refresh_id());
                            has_rel_reset_after = rows.focus.exists(qa_id("decky-health-reset-detail").with(releasable));
                        },
                    );
                    let detail_texts: Vec<String> = out_detail
                        .shapes
                        .iter()
                        .filter_map(|clipped| match &clipped.shape {
                            egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                            _ => None,
                        })
                        .collect();
                    textures.finish(&mut out_detail);
                    assert!(has_detail_refresh);
                    assert!(!has_rel_reset_after);
                    assert!(
                        detail_texts.iter().any(|s| s == controls::message(Notice::QuarantineCleared).unwrap()),
                        "detail page must display QuarantineCleared receipt ({lang:?}@{scale}): {detail_texts:?}"
                    );

                    // Re-isolate releasable for the next locale/scale pass.
                    isolate(releasable);
                }
            });
        }

        assert!(clear_plugin_quarantine(releasable));
        assert!(clear_plugin_quarantine(root_plugin));
        assert!(clear_plugin_quarantine(sibling));
    }

    #[tokio::test]
    async fn m30zu_stage_clears_isolation_resets_only_target_backoff_and_keeps_sibling() {
        let target = "M30ZU Stage Backoff Target";
        let sibling = "M30ZU Stage Backoff Sibling";
        let backoff_resets_for = |name: &str| {
            TEST_BACKOFF_RESETS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|entry| entry.as_str() == name)
                .count()
        };
        let make_outcome = |operation: staging::Operation, name: &str| staging::CommitOutcome {
            operation,
            plugin_name: name.to_owned(),
            dir_name: "m30zu-target".into(),
            active: staging::PackageIdentity {
                name: name.to_owned(),
                version: "1.0.0".into(),
                api_version: 2,
                root: false,
                author: Some("Synthetic".into()),
                sha256: "0".repeat(64),
                file_count: 1,
                total_bytes: 16,
            },
            backup: None,
            grants: staging::GrantInvalidation::Cleared { revoked: 0 },
        };

        for _ in 0..super::super::health_guard::MAX_CRASHES {
            record_runtime_crash(sibling);
        }
        assert!(plugin_is_quarantined(sibling));
        let before_target = backoff_resets_for(target);
        let before_sibling = backoff_resets_for(sibling);

        // 1. LoaderLifecycleApplied with synced Install clears isolation & resets target backoff only.
        record_runtime_crash(target);
        let mut page = Management::default();
        let (tx, rx) = mpsc::channel();
        page.stage_pending = Some(StagePending {
            task: tokio::spawn(async {}),
            rx,
            writing: true,
            downloading: false,
        });
        tx.send(StageReply::LoaderLifecycleApplied {
            operation: staging::Operation::Install,
            plugin_name: target.to_owned(),
            grants: staging::GrantInvalidation::Cleared { revoked: 0 },
            catalog: None,
            armada_tweaks_active: false,
        })
        .unwrap();
        assert_eq!(page.collect_stage(1), Some(BACK));
        assert_eq!(backoff_resets_for(target), before_target + 1);
        assert_eq!(backoff_resets_for(sibling), before_sibling);
        assert_eq!(plugin_health(target).crashes_in_window, 0);
        assert!(plugin_is_quarantined(sibling));

        // 2. Committed with synced Install also resets target backoff only.
        record_runtime_crash(target);
        let (tx2, rx2) = mpsc::channel();
        page.stage_pending = Some(StagePending {
            task: tokio::spawn(async {}),
            rx: rx2,
            writing: true,
            downloading: false,
        });
        tx2.send(StageReply::Committed {
            operation: staging::Operation::Install,
            result: Ok(make_outcome(staging::Operation::Install, target)),
            sync_error: None,
            catalog: None,
            armada_tweaks_active: false,
        })
        .unwrap();
        assert_eq!(page.collect_stage(2), Some(BACK));
        assert_eq!(backoff_resets_for(target), before_target + 2);
        assert_eq!(backoff_resets_for(sibling), before_sibling);
        assert_eq!(plugin_health(target).crashes_in_window, 0);
        assert!(plugin_is_quarantined(sibling));

        // 3. Upgrade or unsynced Install (clears_isolation == false) must NOT reset backoff.
        record_runtime_crash(target);
        for (operation, sync_error) in [
            (staging::Operation::Upgrade, None),
            (staging::Operation::Install, Some(Failure::Unavailable)),
        ] {
            let (tx3, rx3) = mpsc::channel();
            page.stage_pending = Some(StagePending {
                task: tokio::spawn(async {}),
                rx: rx3,
                writing: true,
                downloading: false,
            });
            tx3.send(StageReply::Committed {
                operation,
                result: Ok(make_outcome(operation, target)),
                sync_error,
                catalog: None,
                armada_tweaks_active: false,
            })
            .unwrap();
            assert_eq!(page.collect_stage(3), Some(BACK));
        }
        assert_eq!(backoff_resets_for(target), before_target + 2);
        assert_eq!(backoff_resets_for(sibling), before_sibling);
        assert!(plugin_health(target).crashes_in_window > 0);
        assert!(plugin_is_quarantined(sibling));

        // Cleanup global health guard state.
        lock_health_guard().on_plugin_reload(target);
        assert!(clear_plugin_quarantine(sibling));
    }
}

#[cfg(test)]
mod m29c_stage_cancel_and_gating_tests {
    use super::*;
    use crate::bigpicture::{
        focus::{Focus, Place},
        steam_skin_switch::ActiveSkin,
    };

    struct NoopGrantStore;

    impl staging::GrantStore for NoopGrantStore {
        fn list(&self, _owner: u64) -> Option<Vec<grants::Entry>> {
            Some(Vec::new())
        }

        fn revoke_outcome(&self, _owner: u64, _id: &str) -> grants::RevokeOutcome {
            grants::RevokeOutcome::NotFound
        }
    }

    fn test_ui_context(skin: ActiveSkin) -> egui::Context {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("aurora_active_skin"), skin);
        });
        ctx
    }

    fn write_synthetic_plugin(dir: &Path, name: &str, version: &str) {
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(
            dir.join("plugin.json"),
            serde_json::json!({
                "name": name,
                "api_version": 2,
                "flags": [],
                "author": "Synthetic"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("package.json"),
            serde_json::json!({ "version": version }).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("dist/index.js"),
            format!("export default \"{version}\";"),
        )
        .unwrap();
    }

    fn draw_stage_review_cancel(
        page: &mut Management,
        ctx: &egui::Context,
        backend: StageBackend,
    ) -> Option<Navigation> {
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 820.0));
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(CANCEL));
        let mut nav = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.0),
                    y: 20.0,
                    s: 1.0,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let rt = tokio::runtime::Handle::current();
                let result = page.show_stage_review(
                    &mut rows,
                    ctx.clone(),
                    Some(91),
                    false,
                    backend.clone(),
                    move |_| (rt, None, Vec::new()),
                );
                if ctx.current_pass_index() == 0 {
                    nav = result;
                }
            },
        );
        crate::test_textures::finish_frame(ctx, &mut out);
        nav
    }

    fn draw_zip_picker_frame(
        page: &mut Management,
        ctx: &egui::Context,
        backend: StageBackend,
        scale: f32,
        press_cancel: bool,
    ) -> (Option<Navigation>, Vec<String>) {
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 820.0));
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(BACK));
        let mut nav = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, press_cancel, |_| false, press_cancel);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.0),
                    y: 20.0,
                    s: scale,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let rt = tokio::runtime::Handle::current();
                let result = page.show_stage_zip_picker(
                    &mut rows,
                    ctx.clone(),
                    false,
                    backend.clone(),
                    &rt,
                );
                if ctx.current_pass_index() == 0 {
                    nav = result;
                }
            },
        );
        let texts = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        crate::test_textures::finish_frame(ctx, &mut out);
        (nav, texts)
    }

    fn draw_unconfirmed_stage_back(
        page: &mut Management,
        ctx: &egui::Context,
        scale: f32,
        press_back: bool,
    ) -> Option<Navigation> {
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0 * scale, 820.0 * scale));
        let theme = ui::Theme::default();
        let mut focus = Focus::default();
        focus.current = Some(qa_id(BACK));
        let mut nav = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(viewport),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, press_back, |_| false, press_back);
                let mut rows = DrawerRows {
                    ui,
                    theme: &theme,
                    focus: &mut focus,
                    clip: viewport,
                    span: viewport.x_range().shrink(16.0 * scale),
                    y: 20.0,
                    s: scale,
                    active: true,
                    place: Place::Page,
                    open_style: true,
                };
                let result = page.show_unconfirmed_stage(&mut rows, ctx, false);
                if ui.ctx().current_pass_index() == 0 {
                    nav = result;
                }
            },
        );
        crate::test_textures::finish_frame(ctx, &mut out);
        nav
    }

    async fn wait_stage_pending_done(page: &Management) {
        tokio::time::timeout(Duration::from_secs(12), async {
            while !page.stage_pending.as_ref().unwrap().task.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stage preview task did not finish");
    }

    #[tokio::test]
    async fn m29c_detail_stage_cancel_and_b_restore_scroll_and_redirect_focus_for_uninstall_rollback_and_upgrade() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let homebrew = home.join("homebrew");
        std::fs::create_dir_all(homebrew.join("plugins")).unwrap();
        std::fs::create_dir_all(homebrew.join("services")).unwrap();
        std::fs::write(homebrew.join("services/.loader.version"), "v3.3.1").unwrap();

        let src_v1 = home.join("src-v1");
        let src_v2 = home.join("src-v2");
        let src_v3 = home.join("src-v3");
        let src_peer = home.join("src-peer");
        write_synthetic_plugin(&src_v1, "Stage Target", "1.0.0");
        write_synthetic_plugin(&src_v2, "Stage Target", "2.0.0");
        write_synthetic_plugin(&src_v3, "Stage Target", "3.0.0");
        write_synthetic_plugin(&src_peer, "Peer Plugin", "1.0.0");

        let lifecycle = staging::PluginLifecycle::for_homebrew(&homebrew);
        let v1_sha = staging::compute_package_digest(&src_v1).unwrap();
        let v2_sha = staging::compute_package_digest(&src_v2).unwrap();
        let v3_sha = staging::compute_package_digest(&src_v3).unwrap();
        let peer_sha = staging::compute_package_digest(&src_peer).unwrap();

        lifecycle
            .preview_install(&src_v1, "stage-target", &v1_sha)
            .unwrap()
            .commit_with_grants(Some(91), &NoopGrantStore)
            .unwrap();
        lifecycle
            .preview_upgrade(&src_v2, "stage-target", &v2_sha)
            .unwrap()
            .commit_with_grants(Some(91), &NoopGrantStore)
            .unwrap();
        lifecycle
            .preview_install(&src_peer, "peer-plugin", &peer_sha)
            .unwrap()
            .commit_with_grants(Some(91), &NoopGrantStore)
            .unwrap();

        let picker_root = std::fs::canonicalize(home).unwrap();
        let picker_sub = picker_root.join("nested");
        std::fs::create_dir_all(&picker_sub).unwrap();
        std::fs::write(picker_sub.join("candidate.zip"), b"PK\x03\x04dummy").unwrap();

        let local = Inventory::scan_at(home);
        let entries: Vec<manage::Entry> = local
            .plugins
            .iter()
            .map(|p| manage::Entry {
                name: p.name.clone(),
                version: p.version.clone(),
                hidden: false,
                disabled: false,
            })
            .collect();
        let state = lifecycle.load_state().unwrap();
        let catalog = Catalog::new(
            local,
            manage::Snapshot::test_snapshot("v3.3.1", entries, false),
            Some(state),
            &[],
        );
        let target_idx = catalog
            .entries()
            .iter()
            .position(|e| e.name == "Stage Target")
            .unwrap();
        let selected = Selection::Loader(target_idx);
        let row = selected.id(&catalog).unwrap();
        let uninstall_btn = row.with("uninstall");
        let rollback_btn = row.with("rollback");
        let update_btn = row.with("update");

        let ctx = test_ui_context(ActiveSkin::SteamGameMode);
        let backend = StageBackend::PreviewOnly(homebrew.clone());
        let rt = tokio::runtime::Handle::current();

        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.catalog = Some(catalog);
        page.notice = Notice::Ready;
        section.focus.current = Some(row);
        section.scroll.pos = 110.0;
        assert!(matches!(page.select_management_item(selected), Navigation::Focus(BACK)));
        page.remember_list(&mut section);

        // 1. Uninstall: Cancel and B both restore detail scroll and redirect_direction(uninstall_btn).
        for use_visible_cancel in [false, true] {
            section.focus = Default::default();
            section.focus.current = Some(uninstall_btn);
            section.focus.by_pointer = true;
            section.scroll.pos = 188.0;
            section.scroll.target = 260.0;
            section.steam_manual_row = Some(uninstall_btn);

            page.launch_stage_uninstall_with_backend(&rt, ctx.clone(), "Stage Target".into(), backend.clone());
            assert!(page.uninstall_return_pending && page.has_unconfirmed_stage());
            page.remember_list(&mut section);
            assert!(page.uninstall_origin.is_some() && !page.uninstall_return_pending);
            wait_stage_pending_done(&page).await;
            assert_eq!(page.collect_stage(10), Some(CANCEL));
            assert!(page.stage_review.is_some());
            if use_visible_cancel {
                assert!(matches!(
                    draw_stage_review_cancel(&mut page, &ctx, backend.clone()),
                    Some(Navigation::Back)
                ));
            }
            assert!(page.back(&mut section));
            assert_eq!(page.selected, Some(selected));
            assert_eq!(section.focus.current, Some(uninstall_btn));
            assert!(section.focus.moved, "redirect_direction must re-anchor scroll and directional focus");
            assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
            assert_eq!((section.scroll.pos, section.scroll.target), (188.0, 188.0));
            assert!(page.stage_review.is_none() && page.uninstall_origin.is_none());
        }

        // 2. Rollback: B during verify, visible Cancel in StageReview, and B in StageReview all restore rollback_btn.
        for mode in ["verify_b", "review_cancel", "review_b"] {
            section.focus = Default::default();
            section.focus.current = Some(rollback_btn);
            section.focus.by_pointer = true;
            section.scroll.pos = 214.0;
            section.scroll.target = 300.0;
            section.steam_manual_row = Some(rollback_btn);

            assert!(matches!(
                page.trigger_stage_rollback(&rt, ctx.clone(), backend.clone()),
                Some(Navigation::Focus(BACK))
            ));
            assert!(page.uninstall_return_pending && page.has_unconfirmed_stage());
            page.remember_list(&mut section);
            assert!(page.uninstall_origin.is_some() && !page.uninstall_return_pending);
            if mode != "verify_b" {
                wait_stage_pending_done(&page).await;
                assert_eq!(page.collect_stage(11), Some(CANCEL));
                assert!(page.stage_review.is_some());
                if mode == "review_cancel" {
                    assert!(matches!(
                        draw_stage_review_cancel(&mut page, &ctx, backend.clone()),
                        Some(Navigation::Back)
                    ));
                }
            }
            assert!(page.back(&mut section));
            assert_eq!(page.selected, Some(selected));
            assert_eq!(section.focus.current, Some(rollback_btn));
            assert!(section.focus.moved, "rollback {mode} must re-anchor via redirect_direction");
            assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
            assert_eq!((section.scroll.pos, section.scroll.target), (214.0, 214.0));
            assert!(page.stage_pending.is_none() && page.stage_review.is_none() && page.uninstall_origin.is_none());
        }

        // 3. ZIP Upgrade: Cancel/B from zip_picker (even after subdir navigation) and from StageReview restore update_btn.
        for mode in ["picker_cancel", "picker_b", "review_cancel", "review_b"] {
            section.focus = Default::default();
            section.focus.current = Some(update_btn);
            section.focus.by_pointer = true;
            section.scroll.pos = 164.0;
            section.scroll.target = 250.0;
            section.steam_manual_row = Some(update_btn);

            assert!(matches!(
                page.open_upgrade_picker(|m| Some(ZipPicker::open_at(m, picker_root.clone()))),
                Some(Navigation::Focus(BACK))
            ));
            assert!(page.uninstall_return_pending && page.zip_picker.is_some());
            page.remember_list(&mut section);
            assert!(page.uninstall_origin.is_some() && !page.uninstall_return_pending);

            // Navigating into a subdirectory inside zip_picker must not overwrite detail origin.
            page.zip_picker.as_mut().unwrap().navigate_to(picker_sub.clone());
            section.focus.current = Some(qa_id(BACK));
            section.scroll.pos = 0.0;
            page.remember_list(&mut section);

            if mode == "picker_cancel" {
                page.suppress = false;
                let (nav, _) = draw_zip_picker_frame(&mut page, &ctx, backend.clone(), 1.0, true);
                assert!(matches!(nav, Some(Navigation::Back)));
            } else if mode == "review_cancel" || mode == "review_b" {
                let plan = lifecycle.preview_upgrade(&src_v3, "stage-target", &v3_sha).unwrap();
                page.zip_picker = None;
                assert_eq!(page.accept_staged_plan(plan, 12), CANCEL);
                assert!(page.stage_review.is_some());
                if mode == "review_cancel" {
                    assert!(matches!(
                        draw_stage_review_cancel(&mut page, &ctx, backend.clone()),
                        Some(Navigation::Back)
                    ));
                }
            }
            assert!(page.back(&mut section));
            assert_eq!(page.selected, Some(selected));
            assert_eq!(section.focus.current, Some(update_btn));
            assert!(section.focus.moved, "upgrade {mode} must re-anchor via redirect_direction");
            assert!(!section.focus.by_pointer && section.steam_manual_row.is_none());
            assert_eq!((section.scroll.pos, section.scroll.target), (164.0, 164.0));
            assert!(page.zip_picker.is_none() && page.stage_review.is_none() && page.uninstall_origin.is_none());
        }

        // 4. Plugin changed/reordered while in zip_picker falls back safely to moved catalog row, then list_refresh_id if catalog disappears.
        section.focus.current = Some(update_btn);
        section.scroll.pos = 164.0;
        assert!(matches!(
            page.open_upgrade_picker(|m| Some(ZipPicker::open_at(m, picker_root.clone()))),
            Some(Navigation::Focus(BACK))
        ));
        page.remember_list(&mut section);
        page.catalog.as_mut().unwrap().entries.swap(0, 1);
        page.suppress = false;
        let (stale_nav, _) = draw_zip_picker_frame(&mut page, &ctx, backend.clone(), 1.0, false);
        assert!(matches!(stale_nav, Some(Navigation::Back)));
        assert!(page.back(&mut section));
        assert!(page.selected.is_none() && page.zip_picker.is_none() && page.uninstall_origin.is_none());
        assert_eq!(section.focus.current, Some(row));
        assert!(section.focus.moved);
        assert_eq!((section.scroll.pos, section.scroll.target), (110.0, 110.0));

        // Re-select and lose catalog while staged -> falls back to list_refresh_id.
        let moved_idx = page
            .catalog
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .position(|e| e.name == "Stage Target")
            .unwrap();
        assert!(matches!(
            page.select_management_item(Selection::Loader(moved_idx)),
            Navigation::Focus(BACK)
        ));
        page.remember_list(&mut section);
        section.focus.current = Some(update_btn);
        assert!(matches!(
            page.open_upgrade_picker(|m| Some(ZipPicker::open_at(m, picker_root.clone()))),
            Some(Navigation::Focus(BACK))
        ));
        page.remember_list(&mut section);
        page.catalog = None;
        assert!(page.back(&mut section));
        assert!(page.selected.is_none() && page.zip_picker.is_none());
        assert_eq!(section.focus.current, Some(controls::list_refresh_id()));
        assert!(section.focus.moved);

        // 5. M31M: List InstallLocalZip saves list position, and pressing Back/B from
        //    zip_picker, show_unconfirmed_stage verification screen, or StageReview stays
        //    in the management list with catalog + scroll + focus preserved (never calling leave).
        let list_local = Inventory::scan_at(home);
        let list_entries: Vec<manage::Entry> = list_local
            .plugins
            .iter()
            .map(|p| manage::Entry {
                name: p.name.clone(),
                version: p.version.clone(),
                hidden: false,
                disabled: false,
            })
            .collect();
        let list_state = lifecycle.load_state().unwrap();
        let list_catalog = Catalog::new(
            list_local,
            manage::Snapshot::test_snapshot("v3.3.1", list_entries, false),
            Some(list_state),
            &[],
        );
        let install_zip_btn = qa_id("decky-manage-install-zip");
        let fresh_src = home.join("fresh-local-zip-src");
        write_synthetic_plugin(&fresh_src, "Fresh Local Zip", "1.0.0");
        let fresh_sha = staging::compute_package_digest(&fresh_src).unwrap();

        let mut list_page = Management::default();
        let mut list_section = SectionState::default();
        list_page.open(&mut list_section);
        list_page.catalog = Some(list_catalog);
        list_page.notice = Notice::Ready;

        for mode in ["picker_b", "verify_back_btn", "verify_b", "review_cancel", "review_b"] {
            list_section.focus = Default::default();
            list_section.focus.current = Some(install_zip_btn);
            list_section.focus.by_pointer = true;
            list_section.scroll.pos = 148.0;
            list_section.scroll.target = 210.0;
            list_section.steam_manual_row = Some(install_zip_btn);

            list_page.zip_picker = Some(ZipPicker::open_at(ZipPickerMode::Install, picker_root.clone()));
            list_page.remember_list(&mut list_section);
            assert!(list_page.list.is_some(), "InstallLocalZip ({mode}) must save self.list");

            // Navigating into a subdirectory in zip_picker must not overwrite saved list scroll.
            list_page.zip_picker.as_mut().unwrap().navigate_to(picker_sub.clone());
            list_section.focus.current = Some(qa_id(BACK));
            list_section.scroll.pos = 0.0;
            list_page.remember_list(&mut list_section);

            match mode {
                "picker_b" => {}
                "verify_back_btn" | "verify_b" => {
                    let (tx, rx) = mpsc::channel::<StageReply>();
                    let pending_task = rt.spawn(std::future::pending::<()>());
                    list_page.zip_picker = None;
                    list_page.stage_pending = Some(StagePending {
                        task: pending_task,
                        rx,
                        writing: false,
                        downloading: false,
                    });
                    list_page.remember_list(&mut list_section);
                    assert!(list_page.has_unconfirmed_stage());
                    if mode == "verify_back_btn" {
                        list_page.suppress = false;
                        assert!(matches!(
                            draw_unconfirmed_stage_back(&mut list_page, &ctx, 1.0, true),
                            Some(Navigation::Back)
                        ));
                    }
                    drop(tx);
                }
                "review_cancel" | "review_b" => {
                    let plan = lifecycle
                        .preview_install(&fresh_src, "fresh-local-zip", &fresh_sha)
                        .unwrap();
                    list_page.zip_picker = None;
                    assert_eq!(list_page.accept_staged_plan(plan, 24), CANCEL);
                    assert!(list_page.stage_review.is_some());
                    if mode == "review_cancel" {
                        assert!(matches!(
                            draw_stage_review_cancel(&mut list_page, &ctx, backend.clone()),
                            Some(Navigation::Back)
                        ));
                    }
                }
                _ => unreachable!(),
            }

            assert!(list_page.back(&mut list_section));
            assert!(list_page.is_open(), "InstallLocalZip {mode} must stay in management (never leave)");
            assert!(!list_page.returned, "InstallLocalZip {mode} must not mark management as returned");
            assert!(list_page.catalog.is_some(), "InstallLocalZip {mode} must preserve catalog");
            assert!(
                list_page.stage_pending.is_none()
                    && list_page.stage_review.is_none()
                    && list_page.zip_picker.is_none()
                    && list_page.list.is_none()
            );
            assert_eq!(list_section.focus.current, Some(install_zip_btn));
            assert!(list_section.focus.moved, "InstallLocalZip {mode} must re-anchor via redirect_direction");
            assert!(!list_section.focus.by_pointer && list_section.steam_manual_row.is_none());
            assert_eq!((list_section.scroll.pos, list_section.scroll.target), (148.0, 148.0));
        }
    }

    #[tokio::test]
    async fn m29c_empty_zip_picker_renders_explicit_empty_folder_hint_and_still_cancels_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_root = std::fs::canonicalize(tmp.path()).unwrap();
        let backend = StageBackend::Isolated(None);

        for (skin, scale) in [
            (ActiveSkin::SteamGameMode, 1.0_f32),
            (ActiveSkin::SteamGameMode, 1.42_f32),
            (ActiveSkin::AuroraDefault, 1.0_f32),
        ] {
            let ctx = test_ui_context(skin);
            let mut page = Management::default();
            let mut section = SectionState::default();
            page.open(&mut section);
            page.zip_picker = Some(ZipPicker::open_at(ZipPickerMode::Install, empty_root.clone()));
            assert!(page.zip_picker.as_ref().unwrap().entries.is_empty());
            page.suppress = false;

            let (nav, texts) = draw_zip_picker_frame(&mut page, &ctx, backend.clone(), scale, false);
            assert!(nav.is_none());
            assert!(
                texts.iter().any(|text| text == t!("No items here")),
                "empty ZIP folder must paint explicit empty-state note ({skin:?}@{scale}): {texts:?}"
            );
            assert!(
                texts.iter().any(|text| text == t!("Choose a different local folder and a matching file extension")),
                "empty ZIP folder must paint folder/extension guidance ({skin:?}@{scale}): {texts:?}"
            );

            // Pressing Cancel still returns Navigation::Back cleanly.
            let (cancel_nav, _) = draw_zip_picker_frame(&mut page, &ctx, backend.clone(), scale, true);
            assert!(matches!(cancel_nav, Some(Navigation::Back)));
        }

        // Once a .zip file exists in the folder, the empty-directory hint disappears.
        std::fs::write(empty_root.join("plugin.zip"), b"PK\x03\x04dummy").unwrap();
        let ctx = test_ui_context(ActiveSkin::SteamGameMode);
        let mut page = Management::default();
        let mut section = SectionState::default();
        page.open(&mut section);
        page.zip_picker = Some(ZipPicker::open_at(ZipPickerMode::Install, empty_root));
        assert_eq!(page.zip_picker.as_ref().unwrap().entries.len(), 1);
        page.suppress = false;
        let (_, texts) = draw_zip_picker_frame(&mut page, &ctx, backend, 1.0, false);
        assert!(texts.iter().any(|text| text == "plugin.zip"));
        assert!(!texts.iter().any(|text| text == t!("No items here")));
        assert!(!texts.iter().any(|text| text == t!("Choose a different local folder and a matching file extension")));
    }
}
