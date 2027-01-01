//! One native, read-only projection per authorized view. Never serialize a
//! Shelf, its owner, or a key used by Aurora's library UI.
use super::context::title;
#[cfg(any(test, target_arch = "aarch64"))]
use super::context::MAX_BYTES;
use serde_json::Value;
#[cfg(any(test, target_arch = "aarch64"))]
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::OnceLock;

const MAX_PREVIEW_CANDIDATES: usize = 64;
#[cfg(any(test, target_arch = "aarch64"))]
const MAX_PROJECTED_COLLECTIONS: usize = 256;
const MAX_COLLECTION_NAME_CHARS: usize = 128;
const MAX_CANDIDATE_APPS: usize = 4096;
const MAX_CATEGORY_LEN: usize = 64;
const CANDIDATE_ID_DOMAIN: &[u8] = b"aurora.decky.collection.preview.v1\0";

fn is_npu_plugin_name(name: &str) -> bool {
    if name.trim().eq_ignore_ascii_case("Odin3 NPU Power") {
        return true;
    }
    let bytes = name.as_bytes();
    if bytes.len() < 3 {
        return false;
    }
    for i in 0..=bytes.len() - 3 {
        if !bytes[i..i + 3].eq_ignore_ascii_case(b"npu") {
            continue;
        }
        let starts_token = i == 0
            || !bytes[i - 1].is_ascii_alphabetic()
            || (bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase())
            || (bytes[i] == b'N' && bytes[i + 1] == b'p' && bytes[i + 2] == b'u');
        let ends_token = i + 3 == bytes.len()
            || !bytes[i + 3].is_ascii_alphabetic()
            || (bytes[i + 3].is_ascii_uppercase() && bytes[i + 2].is_ascii_lowercase());
        if starts_token || ends_token {
            return true;
        }
    }
    false
}

/// Canonical case-folded, whitespace-collapsed key for duplicate collection detection.

pub(super) fn normalize_collection_name(name: &str) -> String {
    crate::bigpicture::collections::normalized_shelf_name(name)
}

fn candidate_id(normalized_name: &str) -> String {
    let mut h = Sha256::new();
    h.update(CANDIDATE_ID_DOMAIN);
    h.update((normalized_name.len() as u64).to_le_bytes());
    h.update(normalized_name.as_bytes());
    let digest = h.finalize();
    format!(
        "col-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]
    )
}

pub(super) struct Preview {
    owner: u64,
    scope: String,
}

impl Preview {
    /// approved_owner must come from a native decision for this exact view.
    /// A public method, manifest flag or dataset permission is insufficient.
    pub(super) fn for_view(owner: u64, approved_owner: Option<u64>, plugin: &str) -> Option<Self> {
        if owner == 0
            || approved_owner != Some(owner)
            || plugin.is_empty()
            || is_npu_plugin_name(plugin)
        {
            return None;
        }
        // Process-local pseudonym for a plugin's ephemeral WebView. It is
        // neither a persistent account identifier nor a permission token.
        static KEY: OnceLock<RandomState> = OnceLock::new();
        let tag = KEY.get_or_init(RandomState::new).hash_one((plugin, owner));
        Some(Self {
            owner,
            scope: format!("local-{tag:016x}"),
        })
    }

    pub(super) fn scope_for(&self, owner: u64) -> Option<&str> {
        (owner != 0 && self.owner == owner).then_some(self.scope.as_str())
    }

    /// Run only inside the existing blocking worker. No polling or writes.
    #[cfg(target_arch = "aarch64")]
    pub(super) fn extend(self, info: &mut Value) {
        if info["syntheticOnly"] == true || !info["apps"].is_array() {
            return;
        }
        let Ok(shelf) = client::collections::local::Shelf::load(self.owner) else {
            return;
        };
        let groups = shelf
            .groups()
            .iter()
            .enumerate()
            .map(|(i, entry)| (shelf.id(i), entry.name.as_str(), &entry.games));
        self.project(info, groups, MAX_BYTES);
    }

    #[cfg(not(target_arch = "aarch64"))]
    pub(super) fn extend(self, _info: &mut Value) {}

    #[cfg(any(test, target_arch = "aarch64"))]
    fn project<'a>(
        self,
        info: &mut Value,
        groups: impl Iterator<Item = (u64, &'a str, &'a BTreeSet<u32>)>,
        limit: usize,
    ) -> Option<()> {
        if info["syntheticOnly"] == true || info.get("accountScope").is_some() || info.get("collections").is_some() {
            return None;
        }
        let mut visible = BTreeSet::new();
        for app in info.get("apps")?.as_array()? {
            let Some(id) = app.get("appid").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()) else {
                continue;
            };
            if id == 0
                || app.get("hidden").is_some_and(|v| v != false)
                || app.get("private").is_some_and(|v| v != false)
                || app.get("display_name").and_then(Value::as_str).and_then(title).is_none()
            {
                continue;
            }
            visible.insert(id);
        }
        let mut rows = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut seen_names = BTreeSet::new();
        let owner = self.owner.to_string();
        let mut remaining = limit
            .min(MAX_BYTES)
            .checked_sub(serde_json::to_vec(&*info).ok()?.len())?;
        remaining = remaining.checked_sub(br#","accountScope":"","collections":[]"#.len() + self.scope.len())?;
        for (id, name, games) in groups {
            if rows.len() >= MAX_PROJECTED_COLLECTIONS {
                break;
            }
            // Skip invalid, private, oversized, or duplicate single rows rather
            // than dropping the entire collection projection.
            if name.chars().count() > MAX_COLLECTION_NAME_CHARS
                || title(name) != Some(name)
                || name.split(|c: char| !c.is_ascii_digit()).any(|s| s == owner)
                || seen_ids.contains(&id)
                || games.len() > remaining
                || !games.is_subset(&visible)
            {
                continue;
            }
            let normalized = normalize_collection_name(name);
            if normalized.is_empty() || seen_names.contains(&normalized) {
                continue;
            }
            let row = json!({"id":id.to_string(),"name":name,"appids":games});
            remaining = remaining.checked_sub(serde_json::to_vec(&row).ok()?.len() + usize::from(!rows.is_empty()))?;
            seen_ids.insert(id);
            seen_names.insert(normalized);
            rows.push(row);
        }
        info["accountScope"] = Value::String(self.scope);
        info["collections"] = Value::Array(rows);
        Some(())
    }
}

/// Raw tech-collection suggestion provided to the P08 manual preview before
/// validation, filtering, and duplicate checking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CandidateInput {
    pub name: String,
    pub category: Option<String>,
    pub appids: Vec<u32>,
}

/// Read-only snapshot of an existing Aurora local collection used for
/// duplicate-import protection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ExistingCollection {
    pub name: String,
    pub appids: BTreeSet<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DuplicateStatus {
    Unique,
    ExistingCollection,
    Unchanged,
    ModifyMembers,
    RemoveMembers,
    DeleteIssued,
}

/// The current native caller combines its own candidates and Source::proposals()
/// in one Vec. An invalid collection name carries only a native registry handle;
/// it is consumed before sorting and can never turn into a collection or a grant.
pub(super) const NATIVE_VIEW: &str = "\0aurora:tech-collection-review";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChangeKind { Replace, Remove, Delete }

#[derive(Clone, Debug)]
pub(super) struct ReviewChange {
    pub owner: u64,
    pub id: u64,
    pub before: ExistingCollection,
    pub kind: ChangeKind,
    pub after: BTreeSet<u32>,
}

impl ReviewChange {
    /// A missing, changed or ambiguous live target is not an import candidate.
    fn candidate(&self, owner: u64, visible: &BTreeSet<u32>, live: &[ExistingCollection]) -> Option<PreviewCandidate> {
        let norm = normalize_collection_name(&self.before.name);
        let mut matching = live.iter().filter(|row| normalize_collection_name(&row.name) == norm);
        if owner != self.owner || owner == 0 || matching.next() != Some(&self.before) || matching.next().is_some()
            || !self.before.appids.is_subset(visible) || !self.after.is_subset(visible) { return None; }
        // The evidence shown to the user must agree with the requested operation.
        match self.kind {
            // A native grant is independently checked by the staging service;
            // never describe an ordinary shelf as a deletable test fixture.
            ChangeKind::Delete if !self.after.is_empty()
                || !norm.strip_prefix("agy-test-").is_some_and(|suffix| !suffix.trim().is_empty()) => return None,
            ChangeKind::Remove if !self.after.is_subset(&self.before.appids) => return None,
            _ => {}
        }
        let added: Vec<_> = self.after.difference(&self.before.appids).copied().collect();
        let removed: Vec<_> = self.before.appids.difference(&self.after).copied().collect();
        let state = match self.kind {
            ChangeKind::Delete => DuplicateStatus::DeleteIssued,
            _ if added.is_empty() && removed.is_empty() => DuplicateStatus::Unchanged,
            ChangeKind::Remove => DuplicateStatus::RemoveMembers,
            ChangeKind::Replace => DuplicateStatus::ModifyMembers,
        };
        // The existing native renderer shows the name of non-selectable rows.
        // Keep its actual collection key and the review-only summary separate.
        fn ids(list: &[u32]) -> String {
            let mut text = list.iter().take(8).map(u32::to_string).collect::<Vec<_>>().join(", ");
            if list.len() > 8 { text.push_str(", …"); }
            format!("{} [{}]", list.len(), text)
        }
        let action = match state {
            DuplicateStatus::DeleteIssued => i18n::t!("Delete local test shelf"),
            DuplicateStatus::RemoveMembers => i18n::t!("Remove from local shelf"),
            DuplicateStatus::Unchanged => i18n::t!("Already exists"),
            _ => i18n::t!("Edit local test shelf"),
        };
        Some(PreviewCandidate {
            id: candidate_id(&norm), name: format!("{}: {} (+{} / −{})", self.before.name, action, ids(&added), ids(&removed)),
            normalized_name: norm, category: None, appids: self.after.clone(),
            duplicate: state, same_members_as: None, selected: false,
        })
    }
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) struct NativeMembersPage {
    pub index: usize,
    pub before: String,
    pub after: String,
    pub pages: usize,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NativePageDirection {
    Previous,
    Next,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl NativeMembersPage {
    pub(super) fn step(&self, direction: NativePageDirection) -> Option<usize> {
        use NativePageDirection::{Next, Previous};
        match direction {
            Previous => self.index.checked_sub(1),
            Next if self.index + 1 < self.pages => Some(self.index + 1),
            Next => None,
        }
    }

    pub(super) fn focus_arrow(&self, preferred: NativePageDirection) -> Option<NativePageDirection> {
        use NativePageDirection::{Next, Previous};
        let alternate = match preferred { Next => Previous, Previous => Next };
        [preferred, alternate].into_iter().find(|&arrow| self.step(arrow).is_some())
    }
}

/// Native-only bounded display pages; all reviewed members are available,
/// including removed and added IDs. Nothing here grants or projects a mutation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn native_members_page(
    before: Option<&BTreeSet<u32>>, after: Option<&BTreeSet<u32>>, page: usize,
) -> NativeMembersPage {
    const PAGE: usize = 12;
    let pages = before.map_or(0, BTreeSet::len).max(after.map_or(0, BTreeSet::len)).div_ceil(PAGE).max(1);
    let index = page.min(pages - 1);
    let show = |ids: Option<&BTreeSet<u32>>| ids.into_iter().flatten()
        .skip(index * PAGE).take(PAGE)
        .map(u32::to_string).collect::<Vec<_>>().join(", ");
    NativeMembersPage { index, before: show(before), after: show(after), pages }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreviewCandidate {
    pub id: String,
    pub name: String,
    pub normalized_name: String,
    pub category: Option<String>,
    pub appids: BTreeSet<u32>,
    pub duplicate: DuplicateStatus,
    pub same_members_as: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PreviewFilter {
    pub query: String,
    pub category: Option<String>,
    pub min_games: usize,
    pub hide_duplicates: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreviewSummary {
    pub total_candidates: usize,
    pub visible_candidates: usize,
    pub eligible_candidates: usize,
    pub duplicate_candidates: usize,
    pub selected_candidates: usize,
    pub selected_unique_apps: usize,
    pub skipped_empty: usize,
    pub skipped_invalid: usize,
    pub skipped_duplicate_candidates: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PreviewState {
    Active,
    Cancelled,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImportTarget {
    AuroraLocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlannedCollection {
    pub id: String,
    pub name: String,
    pub appids: BTreeSet<u32>,
}

/// Verified, deterministic output of an explicit manual opt-in confirmation.
/// Targets Aurora's local collections exclusively and never touches Steam files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ImportPlan {
    pub owner: u64,
    pub target: ImportTarget,
    pub touches_steam_files: bool,
    pub collections: Vec<PlannedCollection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewError {
    Cancelled,
    AlreadyCommitted,
    OwnerMismatch,
    NothingSelected,
    DuplicateCollection(String),
}

/// Native input presentation only. Candidate names are stable model ids, not
/// interaction identities. Each replacement gets a distinct generation and
/// the first retained paint (or a paint gap) is never an activation witness.
#[derive(Default)]
pub(super) struct ReviewInput {
    generation: u64,
    replaced_on: Option<u64>,
    painted: Option<u64>,
    drain_contact: bool,
    // Some(None) is an explicit fallback to Refresh, not an absent request.
    return_focus: Option<Option<String>>,
}

impl ReviewInput {
    pub(super) fn queue_return_focus(&mut self, candidate: Option<&PreviewCandidate>) {
        self.return_focus = Some(candidate.map(|row| row.id.clone()));
    }

    pub(super) fn take_return_focus(&mut self) -> Option<Option<String>> {
        self.return_focus.take()
    }

    pub(super) fn generation(&self) -> u64 { self.generation }

    pub(super) fn replace(&mut self, frame: u64, down: bool) {
        self.generation = self.generation.wrapping_add(1);
        self.replaced_on = Some(frame);
        self.painted = None;
        self.drain_contact = down;
        self.return_focus = None;
    }

    pub(super) fn replaced_this_frame(&self, frame: u64) -> bool {
        self.replaced_on == Some(frame)
    }

    pub(super) fn retire(&mut self) {
        self.painted = None;
        // Keep the generation; reopening this view still replaces it.
        self.drain_contact = true;
        self.return_focus = None;
    }

    pub(super) fn presented(
        &mut self, frame: u64, live_pass: bool, down: bool, pointer_edge: bool,
    ) -> bool {
        if !live_pass || self.replaced_this_frame(frame) || self.painted == Some(frame) {
            return false;
        }
        let continuous = self.painted.is_some_and(|p| p.checked_add(1) == Some(frame));
        let retiring = !continuous || self.drain_contact;
        self.painted = Some(frame);
        self.drain_contact = retiring && down;
        continuous && !(retiring && (down || pointer_edge))
    }
}

/// P08 Tech Collections manual preview state machine:
/// - Default 0 checked (strict manual opt-in per candidate).
/// - Deterministic normalization, ordering, and filtering against visible apps.
/// - Duplicate-import protection against existing Aurora collections, duplicate
///   candidates in the same batch, live race additions, and double-commits.
/// - Pure in-memory preview and clean cancellation without mutating Aurora
///   collections or Steam files.
#[derive(Clone, Debug)]
pub(super) struct ManualPreview {
    owner: u64,
    plugin: String,
    pub(super) native_view: Option<u64>,
    state: PreviewState,
    filter: PreviewFilter,
    existing_names: BTreeSet<String>,
    installed: Option<BTreeSet<u32>>,
    candidates: Vec<PreviewCandidate>,
    skipped_empty: usize,
    skipped_invalid: usize,
    skipped_duplicate_candidates: usize,
}

impl ManualPreview {
    pub(super) fn new(
        owner: u64,
        approved_owner: Option<u64>,
        plugin: &str,
        visible_apps: &BTreeSet<u32>,
        existing: &[ExistingCollection],
        inputs: &[CandidateInput],
    ) -> Option<Self> {
        if owner == 0
            || approved_owner != Some(owner)
            || title(plugin).is_none()
            || is_npu_plugin_name(plugin)
        {
            return None;
        }
        let owner_str = owner.to_string();
        let mut carriers = inputs.iter().filter(|r| r.name == NATIVE_VIEW);
        let mut native_view = None;
        let mut installed = None;
        let (mut suggested, changes) = if let Some(marker) = carriers.next() {
            if carriers.next().is_some() || !marker.appids.is_empty() { return None; }
            let token = marker.category.as_deref()?.parse::<u64>().ok()?;
            let source = super::services::tech::review_source(owner, plugin, token)?;
            native_view = Some(token);
            installed = source.installed_for(visible_apps);
            source.review_snapshot()?
        } else {
            (Vec::new(), Vec::new())
        };

        // Surface the existing category picker without changing the native
        // selection/commit protocol. This suggestion is never pre-selected.
        if let Some(ids) = installed.as_ref().filter(|ids| !ids.is_empty()) {
            suggested.push(CandidateInput { name: i18n::t!("Installed games").into(),
                category: Some(i18n::t!("Installed").into()), appids: ids.iter().copied().collect() });
        }

        // Build deterministic lookup tables for existing Aurora collections.
        let mut sorted_existing: Vec<(&ExistingCollection, String)> = existing
            .iter()
            .filter_map(|col| {
                let norm = normalize_collection_name(&col.name);
                (!norm.is_empty()).then_some((col, norm))
            })
            .collect();
        sorted_existing.sort_by(|(a_col, a_norm), (b_col, b_norm)| {
            a_norm.cmp(b_norm).then_with(|| a_col.name.cmp(&b_col.name))
        });

        let mut existing_names = BTreeSet::new();
        let mut existing_members: BTreeMap<BTreeSet<u32>, String> = BTreeMap::new();
        let mut exact_members = BTreeMap::new();
        for (col, norm) in sorted_existing {
            // Normalized-name aliases are ambiguous, even if one shares members.
            exact_members.entry(norm.clone()).and_modify(|old| *old = None).or_insert(Some(&col.appids));
            existing_names.insert(norm);
            if !col.appids.is_empty() {
                existing_members
                    .entry(col.appids.clone())
                    .or_insert_with(|| col.name.clone());
            }
        }

        let mut skipped_empty = 0usize;
        let mut skipped_invalid = 0usize;
        let mut skipped_duplicate_candidates = 0usize;
        let mut valid_rows: Vec<(String, String, Option<String>, BTreeSet<u32>, bool)> = Vec::new();

        let catalog = inputs.iter().filter(|i| i.name != NATIVE_VIEW).map(|i| (i, false));
        let scoped = suggested.iter().map(|i| (i, true));
        for (input, require_all_visible) in catalog.chain(scoped) {
            let Some(clean_name) = title(&input.name) else {
                skipped_invalid += 1;
                continue;
            };
            if clean_name.chars().count() > MAX_COLLECTION_NAME_CHARS {
                skipped_invalid += 1;
                continue;
            }
            if clean_name
                .split(|c: char| !c.is_ascii_digit())
                .any(|part| part == owner_str)
            {
                skipped_invalid += 1;
                continue;
            }
            let normalized = normalize_collection_name(clean_name);
            if normalized.is_empty() {
                skipped_invalid += 1;
                continue;
            }
            if input.appids.len() > MAX_CANDIDATE_APPS {
                skipped_invalid += 1;
                continue;
            }
            let exact_input = input.appids.iter().all(|id| *id != 0 && visible_apps.contains(id));
            // A scoped proposal describes one exact group of games. If the
            // live catalog has changed, don't turn it into a smaller suggestion.
            if require_all_visible && !exact_input {
                skipped_invalid += 1;
                continue;
            }
            let filtered_apps: BTreeSet<u32> = input
                .appids
                .iter()
                .copied()
                .filter(|&id| id != 0 && visible_apps.contains(&id))
                .collect();
            let existing_empty_replay = input.appids.is_empty()
                && exact_members.get(&normalized).copied().flatten().is_some_and(BTreeSet::is_empty);
            if filtered_apps.is_empty() && !existing_empty_replay {
                skipped_empty += 1;
                continue;
            }
            let category = input
                .category
                .as_deref()
                .and_then(title)
                .filter(|c| c.len() <= MAX_CATEGORY_LEN)
                .map(str::to_owned);
            // A filtered hidden/invalid extra ID must not certify an exact replay.
            valid_rows.push((normalized, clean_name.to_owned(), category, filtered_apps, exact_input));
        }

        // Canonical sort ensures identical preview output regardless of input order.
        valid_rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| b.4.cmp(&a.4))
        });

        // Review notes get precedence over import suggestions of the same name.
        let mut candidates: Vec<_> = changes.into_iter().filter_map(|change| change.candidate(owner, visible_apps, existing))
            .take(MAX_PREVIEW_CANDIDATES).collect();
        let mut seen_normalized: BTreeSet<_> = candidates.iter().map(|c| c.normalized_name.clone()).collect();
        for (normalized_name, name, category, appids, exact_input) in valid_rows {
            if !seen_normalized.insert(normalized_name.clone()) {
                skipped_duplicate_candidates += 1;
                continue;
            }
            if candidates.len() >= MAX_PREVIEW_CANDIDATES {
                break;
            }
            let duplicate = if exact_input && exact_members.get(&normalized_name).copied().flatten() == Some(&appids) {
                DuplicateStatus::Unchanged
            } else if existing_names.contains(&normalized_name) {
                DuplicateStatus::ExistingCollection
            } else {
                DuplicateStatus::Unique
            };
            let same_members_as = existing_members.get(&appids).cloned();
            candidates.push(PreviewCandidate {
                id: candidate_id(&normalized_name),
                name,
                normalized_name,
                category,
                appids,
                duplicate,
                same_members_as,
                // Strict P08 invariant: default 0 checked on every preview.
                selected: false,
            });
        }

        Some(Self {
            owner,
            native_view,
            plugin: plugin.to_owned(),
            state: PreviewState::Active,
            filter: PreviewFilter::default(),
            existing_names,
            installed,
            candidates,
            skipped_empty,
            skipped_invalid,
            skipped_duplicate_candidates,
        })
    }

    pub(super) fn owner(&self) -> u64 {
        self.owner
    }

    pub(super) fn plugin(&self) -> &str {
        &self.plugin
    }

    pub(super) fn state(&self) -> PreviewState {
        self.state
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.state == PreviewState::Cancelled
    }

    pub(super) fn candidates(&self) -> &[PreviewCandidate] {
        &self.candidates
    }

    /// Use the displayed, actionable row, not an index or a name alone.
    pub(super) fn focused_candidate(
        &self, is_focused: impl Fn(&PreviewCandidate) -> bool,
    ) -> Option<&PreviewCandidate> {
        if self.state != PreviewState::Active {
            return None;
        }
        let mut matches = self.filtered_candidates().into_iter().filter(|row| is_focused(row));
        let row = matches.next()?;
        (row.duplicate == DuplicateStatus::Unique && matches.next().is_none()).then_some(row)
    }

    /// Rebind only presentation focus. A refresh never transfers a checkmark
    /// or treats a same-name candidate with changed members as the old card.
    pub(super) fn return_candidate(&self, old: &PreviewCandidate) -> Option<&PreviewCandidate> {
        let row = self.focused_candidate(|row| row.id == old.id)?;
        (old.duplicate == DuplicateStatus::Unique
            && row.normalized_name == old.normalized_name
            && row.name == old.name
            && row.category == old.category
            && row.appids == old.appids
            && row.same_members_as == old.same_members_as)
            .then_some(row)
    }

    pub(super) fn selected_count(&self) -> usize {
        self.candidates.iter().filter(|c| c.selected).count()
    }

    pub(super) fn set_filter(&mut self, filter: PreviewFilter) {
        self.filter = filter;
    }

    pub(super) fn filter(&self) -> &PreviewFilter {
        &self.filter
    }

    pub(super) fn filtered_candidates(&self) -> Vec<&PreviewCandidate> {
        self.filtered_candidates_for(&self.filter)
    }

    pub(super) fn filtered_candidates_for(&self, filter: &PreviewFilter) -> Vec<&PreviewCandidate> {
        let query = normalize_collection_name(&filter.query);
        let category_filter = filter
            .category
            .as_deref()
            .map(normalize_collection_name)
            .filter(|s| !s.is_empty());

        // Only a native installed snapshot with games reserves this label.
        // A source-supplied category with the same name remains an ordinary
        // category when there is no such suggestion. The explicit query prefix
        // still requires installed-app evidence in every view.
        let by_category = self.installed.as_ref().is_some_and(|ids| !ids.is_empty())
            && category_filter.as_deref()
                == Some(normalize_collection_name(i18n::t!("Installed")).as_str());
        let stripped = query.strip_prefix("installed:");
        let only_installed = by_category || stripped.is_some();
        let query = stripped.unwrap_or(&query).trim();
        self.candidates
            .iter()
            .filter(|candidate| {
                if only_installed && !self.installed.as_ref().is_some_and(|ids| !ids.is_disjoint(&candidate.appids)) {
                    return false;
                }
                if filter.hide_duplicates && candidate.duplicate != DuplicateStatus::Unique {
                    return false;
                }
                if candidate.appids.len() < filter.min_games {
                    return false;
                }
                if !by_category && let Some(wanted_cat) = category_filter.as_deref() {
                    let matches_cat = candidate
                        .category
                        .as_deref()
                        .map(normalize_collection_name)
                        .is_some_and(|cat| cat == wanted_cat);
                    if !matches_cat {
                        return false;
                    }
                }
                if !query.is_empty() {
                    let name_hit = candidate.normalized_name.contains(query);
                    let cat_hit = candidate
                        .category
                        .as_deref()
                        .map(normalize_collection_name)
                        .is_some_and(|cat| cat.contains(query));
                    if !name_hit && !cat_hit {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    fn normalized_categories(&self) -> BTreeMap<String, &str> {
        let mut by_norm: BTreeMap<String, &str> = BTreeMap::new();
        for row in &self.candidates {
            if let Some(cat) = row.category.as_deref() {
                let norm = normalize_collection_name(cat);
                if !norm.is_empty() {
                    by_norm
                        .entry(norm)
                        .and_modify(|existing| {
                            if cat.len().cmp(&existing.len()).then_with(|| cat.cmp(existing)).is_lt() {
                                *existing = cat;
                            }
                        })
                        .or_insert(cat);
                }
            }
        }
        by_norm
    }

    /// Deterministic, case/whitespace-deduplicated category list ordered by
    /// normalized category key across all preview candidates.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn categories(&self) -> Vec<&str> {
        self.normalized_categories().into_values().collect()
    }

    /// Advance the category picker deterministically using normalized category
    /// keys so case/whitespace variants never produce duplicate steps and
    /// manually typed categories still step cleanly through remaining categories.
    pub(super) fn next_category(&self, current: Option<&str>) -> Option<String> {
        let by_norm = self.normalized_categories();
        let current_norm = current
            .map(normalize_collection_name)
            .filter(|s| !s.is_empty());
        match current_norm.as_deref() {
            None => by_norm.values().next().copied(),
            Some(old) => by_norm
                .iter()
                .find(|(norm, _)| norm.as_str() > old)
                .map(|(_, label)| *label),
        }
        .map(str::to_owned)
    }

    /// Member counts of candidates matching all active filters other than
    /// `min_games`, preventing dead threshold breakpoints from excluded
    /// categories or hidden duplicate groups.
    pub(super) fn min_games_candidate_counts_for(&self, filter: &PreviewFilter) -> Vec<usize> {
        let without_min = PreviewFilter {
            min_games: 0,
            ..filter.clone()
        };
        self.filtered_candidates_for(&without_min)
            .into_iter()
            .map(|candidate| candidate.appids.len())
            .collect()
    }

    /// Number of existing/duplicate candidate groups matching the current
    /// query/category/min-games filters that are suppressed by `hide_duplicates`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn hidden_duplicate_count(&self) -> usize {
        if !self.filter.hide_duplicates {
            return 0;
        }
        let with_duplicates = PreviewFilter {
            hide_duplicates: false,
            ..self.filter.clone()
        };
        self.filtered_candidates_for(&with_duplicates)
            .into_iter()
            .filter(|candidate| candidate.duplicate != DuplicateStatus::Unique)
            .count()
    }

    pub(super) fn summary(&self) -> PreviewSummary {
        let visible_candidates = self.filtered_candidates().len();
        let mut eligible_candidates = 0usize;
        let mut duplicate_candidates = 0usize;
        let mut selected_candidates = 0usize;
        let mut selected_apps = BTreeSet::new();
        for c in &self.candidates {
            match c.duplicate {
                DuplicateStatus::Unique => eligible_candidates += 1,
                _ => duplicate_candidates += 1,
            }
            if c.selected {
                selected_candidates += 1;
                selected_apps.extend(c.appids.iter().copied());
            }
        }
        PreviewSummary {
            total_candidates: self.candidates.len(),
            visible_candidates,
            eligible_candidates,
            duplicate_candidates,
            selected_candidates,
            selected_unique_apps: selected_apps.len(),
            skipped_empty: self.skipped_empty,
            skipped_invalid: self.skipped_invalid,
            skipped_duplicate_candidates: self.skipped_duplicate_candidates,
        }
    }

    pub(super) fn set_selected(&mut self, id: &str, checked: bool) -> bool {
        if self.state != PreviewState::Active {
            return false;
        }
        // Ignore stale activation events after a filter change. Preserve the
        // explicit selection of other rows; unchecking remains possible.
        if checked && !self.filtered_candidates().iter().any(|row| row.id == id) {
            return false;
        }
        let Some(candidate) = self.candidates.iter_mut().find(|c| c.id == id) else {
            return false;
        };
        if checked && (candidate.duplicate != DuplicateStatus::Unique || candidate.appids.is_empty()) {
            return false;
        }
        candidate.selected = checked;
        true
    }

    pub(super) fn toggle(&mut self, id: &str) -> bool {
        let Some(current) = self
            .candidates
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.selected)
        else {
            return false;
        };
        self.set_selected(id, !current)
    }

    pub(super) fn clear_selection(&mut self) {
        for candidate in &mut self.candidates {
            candidate.selected = false;
        }
    }

    /// Clean cancellation: clears all selections and marks the preview cancelled
    /// without mutating Aurora collections or Steam files.
    pub(super) fn cancel(&mut self) {
        self.clear_selection();
        self.state = PreviewState::Cancelled;
    }

    /// Build a one-shot, duplicate-checked Aurora-local import plan from the
    /// user's explicit manual selections. Never touches Steam files.
    pub(super) fn commit_plan(
        &mut self,
        current_owner: u64,
        live_existing_names: &[&str],
    ) -> Result<ImportPlan, PreviewError> {
        match self.state {
            PreviewState::Cancelled => return Err(PreviewError::Cancelled),
            PreviewState::Committed => return Err(PreviewError::AlreadyCommitted),
            PreviewState::Active => {}
        }
        if current_owner == 0 || current_owner != self.owner {
            self.cancel();
            return Err(PreviewError::OwnerMismatch);
        }
        if self.native_view.is_some_and(|token|
            super::services::tech::review_source(current_owner, &self.plugin, token).is_none())
        {
            self.cancel();
            return Err(PreviewError::Cancelled);
        }
        let mut live_names = self.existing_names.clone();
        for name in live_existing_names {
            let norm = normalize_collection_name(name);
            if !norm.is_empty() {
                live_names.insert(norm);
            }
        }
        let mut planned = Vec::new();
        let mut planned_names = BTreeSet::new();
        for candidate in &self.candidates {
            if !candidate.selected {
                continue;
            }
            if candidate.duplicate != DuplicateStatus::Unique
                || live_names.contains(&candidate.normalized_name)
                || !planned_names.insert(candidate.normalized_name.clone())
            {
                return Err(PreviewError::DuplicateCollection(candidate.name.clone()));
            }
            planned.push(PlannedCollection {
                id: candidate.id.clone(),
                name: candidate.name.clone(),
                appids: candidate.appids.clone(),
            });
        }
        if planned.is_empty() {
            return Err(PreviewError::NothingSelected);
        }
        self.clear_selection();
        self.state = PreviewState::Committed;
        Ok(ImportPlan {
            owner: self.owner,
            target: ImportTarget::AuroraLocalOnly,
            touches_steam_files: false,
            collections: planned,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_replay_requires_both_a_single_normalized_name_and_the_complete_member_set() {
        let visible = BTreeSet::from([10,20,30]);
        let row = ExistingCollection { name: "Agy-Test  Shelf".into(), appids: BTreeSet::from([10,20]) };
        for (ids, copies, expected) in [
            (vec![20,10,20], 1, DuplicateStatus::Unchanged),
            (vec![10], 1, DuplicateStatus::ExistingCollection),
            (vec![10,20,999], 1, DuplicateStatus::ExistingCollection),
            (vec![10,20], 2, DuplicateStatus::ExistingCollection),
        ] {
            let input = CandidateInput { name: " agy-test shelf ".into(), category: None, appids: ids };
            let mut preview = ManualPreview::new(718,Some(718),"Tech Collections",&visible,&vec![row.clone();copies],&[input]).unwrap();
            let candidate = &preview.candidates()[0];
            assert_eq!(candidate.duplicate,expected);
            let id = candidate.id.clone();
            assert!(!preview.toggle(&id));
            assert_eq!(preview.commit_plan(718,&[]), Err(PreviewError::NothingSelected));
        }
    }

    #[test]
    fn m26h_collection_input_requires_new_generation_paint_and_fresh_contact() {
        let mut gate = ReviewInput::default();
        gate.replace(10, false);
        let old = gate.generation();
        assert!(!gate.presented(10, true, false, true)); // refresh frame A/touch
        assert!(!gate.presented(11, true, false, false)); // first live paint
        assert!(!gate.presented(11, true, false, false)); // same-frame pass
        assert!(gate.presented(12, true, true, true)); // fresh down
        assert!(gate.presented(13, true, false, true)); // matching release
        gate.replace(14, true); // same-name replacement while press held
        assert_ne!(old,gate.generation());
        assert!(!gate.presented(14, true, true, true));
        assert!(!gate.presented(15, true, true, false));
        assert!(!gate.presented(16, false, false, true)); // discarded paint
        assert!(!gate.presented(17, true, false, true)); // retired release/paint gap
        assert!(gate.presented(18, true, false, false)); // fresh pad or neutral
        gate.replace(19, false);
        assert!(!gate.presented(20, true, true, true));
        assert!(!gate.presented(21, true, false, true));
        assert!(gate.presented(22, true, false, false));
        let generation = gate.generation();
        gate.retire();
        assert!(!gate.presented(23, true, false, false));
        gate.replace(24, false);
        assert_ne!(generation,gate.generation());
        assert!(!gate.presented(25, true, false, false));
        assert!(gate.presented(26, true, false, false));
    }

    #[test]
    fn p08_collection_preview_filter_edit_and_repeat_import_are_idempotent_without_vdf_write() {
        let visible = BTreeSet::from([10, 20, 30]);
        let name = "agy-test-lab";
        let input = CandidateInput { name: name.into(), category: Some("GPU".into()), appids: vec![20,10,10] };
        let make = |live: &[ExistingCollection]| ManualPreview::new(718, Some(718), "Tech Collections",
            &visible, live, std::slice::from_ref(&input)).unwrap();
        let mut first = make(&[]);
        let id = first.candidates()[0].id.clone();
        first.set_filter(PreviewFilter { category: Some("Other".into()), ..Default::default() });
        assert!(!first.toggle(&id));
        first.set_filter(PreviewFilter { category: Some("gpu".into()), ..Default::default() });
        assert!(first.toggle(&id));
        let plan = first.commit_plan(718, &[]).unwrap();
        assert_eq!(plan.target, ImportTarget::AuroraLocalOnly);
        assert!(!plan.touches_steam_files);
        let before = ExistingCollection { name: name.into(), appids: plan.collections[0].appids.clone() };
        let live = std::slice::from_ref(&before);
        let mut replay = make(live);
        assert_eq!(replay.candidates()[0].duplicate, DuplicateStatus::Unchanged);
        assert!(!replay.toggle(&id));
        assert_eq!(replay.commit_plan(718, &[name]), Err(PreviewError::NothingSelected));
        let mut edit = ReviewChange { owner:718, id:7, before:before.clone(), kind:ChangeKind::Replace,
            after:BTreeSet::from([20,30]) };
        let row = edit.candidate(718,&visible,live).unwrap();
        assert_eq!((row.duplicate, row.selected), (DuplicateStatus::ModifyMembers, false));
        assert_eq!(row.id, id);
        assert_eq!(before.appids, BTreeSet::from([10,20]));
        edit.kind = ChangeKind::Delete;
        edit.after.clear();
        assert_eq!(edit.candidate(718,&visible,live).unwrap().duplicate, DuplicateStatus::DeleteIssued);
        edit.before.name = "My games".into();
        assert!(edit.candidate(718,&visible,std::slice::from_ref(&edit.before)).is_none());
    }

    #[test]
    fn existing_empty_shelf_is_unchanged_but_a_new_empty_suggestion_is_still_skipped() {
        let empty = ExistingCollection { name: "Empty".into(), appids: BTreeSet::new() };
        let rows = ["Empty","New"].map(|s| CandidateInput { name:s.into(), category:None, appids:vec![] });
        let p = ManualPreview::new(718,Some(718),"Tech Collections",&BTreeSet::new(),&[empty],&rows).unwrap();
        assert_eq!(p.candidates().len(),1);
        assert_eq!(p.candidates()[0].duplicate,DuplicateStatus::Unchanged);
        assert_eq!(p.summary().skipped_empty,1);
    }

    fn view() -> Preview {
        Preview::for_view(718, Some(718), "Fixture").unwrap()
    }

    #[test]
    fn requires_same_account_and_separates_plugins() {
        assert!(Preview::for_view(0, Some(0), "Fixture").is_none());
        assert!(Preview::for_view(718, None, "Fixture").is_none());
        assert!(Preview::for_view(718, Some(719), "Fixture").is_none());
        assert_eq!(view().scope, view().scope);
        assert_ne!(
            view().scope,
            Preview::for_view(719, Some(719), "Fixture").unwrap().scope
        );
        assert_ne!(view().scope, Preview::for_view(718, Some(718), "Other").unwrap().scope);
    }

    #[test]
    fn full_projection_or_nothing_at_exact_json_budget() {
        let base = json!({"apps":[{"appid":1,"display_name":"Example"}]});
        let mut info = base.clone();
        let games = BTreeSet::from([1]);
        let groups = [(0, "收藏", &games), (9007199254740993, "A \"B\"", &games)];
        view().project(&mut info, groups.into_iter(), MAX_BYTES).unwrap();
        assert_eq!(info["collections"][1]["id"], "9007199254740993");
        let len = serde_json::to_vec(&info).unwrap().len();
        let mut exact = base.clone();
        view().project(&mut exact, groups.into_iter(), len).unwrap();
        assert_eq!(exact, info);
        let mut short = base.clone();
        assert!(view().project(&mut short, groups.into_iter(), len - 1).is_none());
        assert_eq!(short, base);
    }

    #[test]
    fn skips_invalid_single_entries_while_preserving_valid_collections_and_rejecting_bad_envelopes() {
        let public = BTreeSet::from([1]);
        let hidden = BTreeSet::from([2]);
        let name_128 = "C".repeat(128);
        let name_129 = "X".repeat(129);

        // Single malformed, private, owner-leaking, or >128-char rows are skipped
        // without failing the entire projection.
        for (bad_name, members) in [
            ("Private", &hidden),
            ("user@example", &public),
            ("Shelf 718", &public),
            (name_129.as_str(), &public),
        ] {
            let mut info = json!({
                "apps": [
                    {"appid": 1, "display_name": "Example"},
                    {"appid": 2, "display_name": "Secret", "hidden": true},
                    {"appid": 3, "display_name": ""}
                ]
            });
            let rows = [(0, "OK", &public), (1, bad_name, members), (2, name_128.as_str(), &public)];
            assert!(view().project(&mut info, rows.into_iter(), MAX_BYTES).is_some());
            let projected = info["collections"].as_array().unwrap();
            assert_eq!(projected.len(), 2);
            assert_eq!(projected[0]["name"], "OK");
            assert_eq!(projected[1]["name"], name_128);
        }

        // Invalid envelopes still fail closed without mutating `info`.
        for mut info in [
            json!({}),
            json!({"apps":[],"syntheticOnly":true}),
            json!({"apps":[],"accountScope":"old"}),
            json!({"apps":[],"collections":[]}),
        ] {
            let before = info.clone();
            assert!(view().project(&mut info, std::iter::empty(), MAX_BYTES).is_none());
            assert_eq!(info, before);
        }

        // Duplicate collection IDs or duplicate normalized names skip only the duplicate entry.
        let mut dup_id = json!({"apps":[{"appid":1,"display_name":"Example"}]});
        assert!(
            view()
                .project(&mut dup_id, [(7, "Alpha", &public), (7, "Beta", &public)].into_iter(), MAX_BYTES)
                .is_some()
        );
        assert_eq!(dup_id["collections"].as_array().unwrap().len(), 1);
        assert_eq!(dup_id["collections"][0]["name"], "Alpha");

        let mut dup_name = json!({"apps":[{"appid":1,"display_name":"Example"}]});
        assert!(
            view()
                .project(&mut dup_name, [(1, "Vulkan", &public), (2, "vulkan", &public)].into_iter(), MAX_BYTES)
                .is_some()
        );
        assert_eq!(dup_name["collections"].as_array().unwrap().len(), 1);
        assert_eq!(dup_name["collections"][0]["name"], "Vulkan");
    }

    #[test]
    fn manual_preview_enforces_default_zero_checked_and_deterministic_filtering() {
        let visible = BTreeSet::from([10, 20, 30]);
        let existing = vec![ExistingCollection {
            name: "Favorites".into(),
            appids: BTreeSet::from([10]),
        }];
        let inputs_a = vec![
            CandidateInput {
                name: "Unreal Engine".into(),
                category: Some("Engine".into()),
                appids: vec![30, 10, 999, 0, 10], // 999 (hidden/unknown) & 0 filtered out, 10 deduped
            },
            CandidateInput {
                name: "DX12".into(),
                category: Some("Graphics API".into()),
                appids: vec![20],
            },
            CandidateInput {
                name: "  unreal   engine ".into(), // duplicate candidate in same batch
                category: Some("Engine".into()),
                appids: vec![10],
            },
            CandidateInput {
                name: "Empty Hidden".into(),
                category: Some("Engine".into()),
                appids: vec![999],
            },
            CandidateInput {
                name: "Account 718 Leak".into(), // contains owner id -> rejected
                category: None,
                appids: vec![10],
            },
        ];
        let mut inputs_b = inputs_a.clone();
        inputs_b.reverse();

        let mut preview_a = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs_a).unwrap();
        let preview_b = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs_b).unwrap();

        // Identical deterministic order, IDs, and app lists regardless of input permutation.
        assert_eq!(preview_a.candidates(), preview_b.candidates());
        assert_eq!(preview_a.candidates().len(), 2);
        assert_eq!(preview_a.candidates()[0].name, "DX12");
        assert_eq!(preview_a.candidates()[0].appids, BTreeSet::from([20]));
        assert_eq!(preview_a.candidates()[1].name, "Unreal Engine");
        assert_eq!(preview_a.candidates()[1].appids, BTreeSet::from([10, 30]));

        // Strict default 0 checked.
        assert_eq!(preview_a.selected_count(), 0);
        assert!(preview_a.candidates().iter().all(|c| !c.selected));
        assert_eq!(preview_a.commit_plan(718, &[]), Err(PreviewError::NothingSelected));

        let summary = preview_a.summary();
        assert_eq!(summary.total_candidates, 2);
        assert_eq!(summary.eligible_candidates, 2);
        assert_eq!(summary.selected_candidates, 0);
        assert_eq!(summary.skipped_empty, 1);
        assert_eq!(summary.skipped_invalid, 1);
        assert_eq!(summary.skipped_duplicate_candidates, 1);

        // Deterministic query, category, and min_games filtering.
        preview_a.set_filter(PreviewFilter {
            query: "  engine ".into(),
            category: Some("ENGINE".into()),
            min_games: 2,
            hide_duplicates: false,
        });
        let filtered = preview_a.filtered_candidates();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "Unreal Engine");
        assert_eq!(preview_a.summary().visible_candidates, 1);
    }

    #[test]
    fn p08_category_only_filter_preserves_members_selection_and_import_plan() {
        let visible = BTreeSet::from([10, 20, 30, 40]);
        let inputs = [
            CandidateInput {
                name: "DX12".into(),
                category: Some("API".into()),
                appids: vec![10, 20],
            },
            CandidateInput {
                name: "Proton".into(),
                category: Some("Runtime".into()),
                appids: vec![30, 40],
            },
        ];
        let mut preview =
            ManualPreview::new(718, Some(718), "Tech Collections", &visible, &[], &inputs).unwrap();
        assert_eq!(preview.clone().commit_plan(718, &[]), Err(PreviewError::NothingSelected));

        // A manual selection must survive even when its row is hidden.
        let selected_id = preview.candidates()[0].id.clone();
        assert!(preview.set_selected(&selected_id, true));
        let original_rows = preview.candidates().to_vec();
        let original_summary = preview.summary();
        assert_eq!(original_summary.total_candidates, 2);
        assert_eq!(original_summary.selected_candidates, 1);
        let original_plan = preview.clone().commit_plan(718, &[]).unwrap();
        assert_eq!(original_plan.collections.len(), 1);
        assert_eq!(original_plan.collections[0].name, "DX12");
        assert_eq!(original_plan.collections[0].appids, BTreeSet::from([10, 20]));

        let cases: [(Option<&str>, &[&str]); 4] = [
            (None, &["DX12", "Proton"]),
            (Some("api"), &["DX12"]),
            (Some("Runtime"), &["Proton"]),
            (None, &["DX12", "Proton"]),
        ];
        for (category, expected_names) in cases {
            preview.set_filter(PreviewFilter {
                category: category.map(str::to_owned),
                ..Default::default() // Empty query, no member threshold or duplicate filter.
            });
            let visible_names: Vec<_> =
                preview.filtered_candidates().iter().map(|row| row.name.as_str()).collect();
            assert_eq!(visible_names.as_slice(), expected_names, "{category:?}");
            assert_eq!(
                preview.summary(),
                PreviewSummary { visible_candidates: expected_names.len(), ..original_summary },
                "{category:?}",
            );
            assert_eq!(preview.candidates(), original_rows.as_slice(), "{category:?}");
            assert_eq!(preview.clone().commit_plan(718, &[]).unwrap(), original_plan, "{category:?}");
        }
    }

    #[test]
    fn manual_preview_enforces_duplicate_import_protection_and_double_commit_guard() {
        let visible = BTreeSet::from([10, 20, 30]);
        let existing = vec![ExistingCollection {
            name: "Vulkan".into(),
            appids: BTreeSet::from([10, 20]),
        }];
        let inputs = vec![
            CandidateInput {
                name: "  vulkan  ".into(), // collides with existing Aurora collection
                category: Some("API".into()),
                appids: vec![10],
            },
            CandidateInput {
                name: "Proton Experimental".into(),
                category: Some("Runtime".into()),
                appids: vec![10, 20], // same members as Vulkan, distinct name
            },
            CandidateInput {
                name: "Linux Native".into(),
                category: Some("Runtime".into()),
                appids: vec![30],
            },
        ];

        let mut preview = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs).unwrap();
        let vulkan_id = preview
            .candidates()
            .iter()
            .find(|c| c.normalized_name == "vulkan")
            .unwrap()
            .id
            .clone();
        let proton_entry = preview
            .candidates()
            .iter()
            .find(|c| c.name == "Proton Experimental")
            .unwrap()
            .clone();
        let native_id = preview
            .candidates()
            .iter()
            .find(|c| c.name == "Linux Native")
            .unwrap()
            .id
            .clone();

        // Duplicate existing Aurora collection cannot be checked.
        assert!(!preview.toggle(&vulkan_id));
        assert!(!preview.set_selected(&vulkan_id, true));
        assert_eq!(preview.selected_count(), 0);
        // Member overlap is surfaced as informational metadata only.
        assert_eq!(proton_entry.same_members_as.as_deref(), Some("Vulkan"));

        // hide_duplicates hides Vulkan deterministically.
        preview.set_filter(PreviewFilter {
            hide_duplicates: true,
            ..Default::default()
        });
        assert_eq!(preview.filtered_candidates().len(), 2);

        // Select two unique candidates manually.
        assert!(preview.toggle(&proton_entry.id));
        assert!(preview.toggle(&native_id));
        assert_eq!(preview.selected_count(), 2);

        // Live race duplicate protection: if "Linux Native" was created in Aurora while preview was open,
        // commit_plan refuses the batch cleanly without committing partial changes.
        assert_eq!(
            preview.commit_plan(718, &["  linux  native "]),
            Err(PreviewError::DuplicateCollection("Linux Native".into()))
        );
        assert_eq!(preview.state(), PreviewState::Active);

        // Unchecking the conflicting item lets the remaining manual selection commit cleanly.
        assert!(preview.set_selected(&native_id, false));
        let plan = preview.commit_plan(718, &["linux native"]).unwrap();
        assert_eq!(plan.owner, 718);
        assert_eq!(plan.target, ImportTarget::AuroraLocalOnly);
        assert!(!plan.touches_steam_files);
        assert_eq!(plan.collections.len(), 1);
        assert_eq!(plan.collections[0].name, "Proton Experimental");
        assert_eq!(plan.collections[0].appids, BTreeSet::from([10, 20]));

        // Double-commit and post-commit toggles are blocked.
        assert_eq!(preview.state(), PreviewState::Committed);
        assert_eq!(preview.selected_count(), 0);
        assert!(!preview.toggle(&proton_entry.id));
        assert_eq!(preview.commit_plan(718, &[]), Err(PreviewError::AlreadyCommitted));
    }

    #[test]
    fn installed_filter_intersects_category_without_mutating_members_or_selection() {
        let visible = BTreeSet::from([11, 22, 33]);
        let input = |name: &str, category: &str, ids: &[u32]| CandidateInput {
            name:name.into(), category:Some(category.into()), appids:ids.to_vec(),
        };
        let mut view = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &[],
            &[input("Local DX", "API", &[11,22]),input("Remote DX","API",&[33]),input("Local GPU","GPU",&[11])]).unwrap();
        view.installed = Some(BTreeSet::from([11]));
        view.set_filter(PreviewFilter {query:"installed:".into(), category:Some("api".into()), ..Default::default()});
        let rows = view.filtered_candidates();
        assert_eq!(rows.len(),1);
        assert_eq!(rows[0].appids, BTreeSet::from([11,22]));
        assert_eq!(rows[0].id, candidate_id("local dx"));
        assert_eq!(view.selected_count(),0);
        view.installed = None;
        assert!(view.filtered_candidates().is_empty());
    }

    #[test]
    fn m26h_replacement_keeps_installed_filter_but_not_old_selection_or_identity() {
        let visible = BTreeSet::from([11,22,33]);
        let candidate = |ids:&[u32]| CandidateInput {
            name:"Synthetic API".into(), category:Some("API".into()), appids:ids.to_vec(),
        };
        let mut old = ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],
            &[candidate(&[11])]).unwrap();
        old.installed = Some(BTreeSet::from([11]));
        let filter = PreviewFilter {query:"installed:".into(), category:Some("api".into()), ..Default::default()};
        old.set_filter(filter.clone());
        let stable = old.filtered_candidates()[0].id.clone();
        let mut gate = ReviewInput::default();
        gate.replace(1,false);
        assert!(!gate.presented(2,true,false,false));
        assert!(gate.presented(3,true,false,false));
        assert!(old.toggle(&stable));
        let old_generation = gate.generation();
        let saved_filter = old.filter().clone();
        old.cancel();
        let mut next = ManualPreview::new(718,Some(718),"Tech Collections",&visible,&[],
            &[candidate(&[22,33])]).unwrap();
        next.installed = Some(BTreeSet::from([22]));
        next.set_filter(saved_filter);
        gate.replace(4,true);
        assert_eq!(next.filtered_candidates()[0].id,stable);
        assert_eq!(next.filtered_candidates()[0].appids,BTreeSet::from([22,33]));
        assert_ne!(old_generation,gate.generation());
        assert_eq!(next.filter(),&filter);
        assert_eq!(old.selected_count(),0);
        assert!(old.is_cancelled() && !old.toggle(&stable));
        assert!(!gate.presented(4,true,true,false));
        assert!(!gate.presented(5,true,false,true));
        assert_eq!(next.selected_count(),0);
        assert!(gate.presented(6,true,false,false));
        assert!(next.toggle(&stable));
        assert_eq!(next.selected_count(),1);
        // Missing native installed evidence fails closed rather than acting on
        // the prior authorized owner's installed set or selected member.
        next.installed = None;
        assert!(next.filtered_candidates().is_empty());
    }

    #[test]
    fn installed_category_without_native_suggestion_shows_catalog_cards() {
        let label = i18n::t!("Installed");
        let inputs = [
            CandidateInput {
                name: "Catalog card".into(),
                category: Some(label.into()),
                appids: vec![11],
            },
            CandidateInput {
                name: "Other card".into(),
                category: Some("Graphics API".into()),
                appids: vec![22],
            },
        ];
        let visible = BTreeSet::from([11, 22]);
        let mut view =
            ManualPreview::new(718, Some(718), "Tech", &visible, &[], &inputs).unwrap();
        assert!(view.categories().contains(&label));
        view.set_filter(PreviewFilter {
            category: Some(label.into()),
            ..Default::default()
        });

        for installed in [None, Some(BTreeSet::new())] {
            view.installed = installed;
            let rows = view.filtered_candidates();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].name, "Catalog card");
            assert_eq!(view.selected_count(), 0);
            let mut explicit = view.filter().clone();
            explicit.query = "installed:".into();
            assert!(view.filtered_candidates_for(&explicit).is_empty());
        }

        view.installed = Some(BTreeSet::from([22]));
        let rows = view.filtered_candidates();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Other card");
    }

    #[test]
    fn hidden_stale_activation_does_not_select_or_commit() {
        let row = CandidateInput { name: "Vulkan".into(), category: None, appids: vec![7] };
        let mut view = ManualPreview::new(41, Some(41), "Tech", &BTreeSet::from([7]), &[], &[row]).unwrap();
        let id = view.candidates()[0].id.clone();
        view.set_filter(PreviewFilter { query: "other".into(), ..Default::default() });
        assert!(!view.toggle(&id));
        assert_eq!(view.commit_plan(41, &[]), Err(PreviewError::NothingSelected));
        view.set_filter(PreviewFilter::default());
        assert!(view.toggle(&id));
        assert_eq!(view.commit_plan(41, &[]).unwrap().target, ImportTarget::AuroraLocalOnly);
    }

    #[test]
    fn inconsistent_delete_or_remove_review_is_not_shown() {
        let before = ExistingCollection { name: "Test".into(), appids: BTreeSet::from([7]) };
        let visible = BTreeSet::from([7, 8]);
        for kind in [ChangeKind::Delete, ChangeKind::Remove] {
            let review = ReviewChange { owner: 41, id: 3, before: before.clone(), kind, after: BTreeSet::from([8]) };
            assert!(review.candidate(41, &visible, std::slice::from_ref(&before)).is_none());
        }
    }

    #[test]
    fn normalized_candidate_id_does_not_change_between_import_and_member_review() {
        let before = ExistingCollection {name:"  Test   Shelf ".trim().into(), appids:BTreeSet::from([1,2])};
        let edit = ReviewChange {owner:718,id:7,before:before.clone(),kind:ChangeKind::Replace,after:BTreeSet::from([2,3])};
        let row = edit.candidate(718,&BTreeSet::from([1,2,3]),&[before]).unwrap();
        assert_eq!(row.id, candidate_id(&normalize_collection_name("TEST shelf")));
        assert_eq!(row.appids,BTreeSet::from([2,3]));
        assert!(!row.selected);
    }

    #[test]
    fn manual_preview_cancellation_and_cross_plugin_guards_never_mutate_collections_or_steam_files() {
        let visible = BTreeSet::from([10, 20]);
        let existing = vec![ExistingCollection {
            name: "Existing Shelf".into(),
            appids: BTreeSet::from([10]),
        }];
        let inputs = vec![CandidateInput {
            name: "DX12".into(),
            category: Some("API".into()),
            appids: vec![10, 20],
        }];

        // Cross-plugin safety: reject unapproved owner, zero owner, and read-only NPU plugin.
        assert!(Preview::for_view(718, Some(718), "Odin3 NPU Power").is_none());
        assert!(ManualPreview::new(0, Some(0), "Tech Collections", &visible, &existing, &inputs).is_none());
        assert!(ManualPreview::new(718, None, "Tech Collections", &visible, &existing, &inputs).is_none());
        assert!(ManualPreview::new(718, Some(719), "Tech Collections", &visible, &existing, &inputs).is_none());
        assert!(ManualPreview::new(718, Some(718), "Odin3 NPU Power", &visible, &existing, &inputs).is_none());

        // Simulate local Aurora collections and Steam files on disk to verify cancellation leaves both untouched.
        let tmp = tempfile::tempdir().unwrap();
        let aurora_file = tmp.path().join("aurora-collections.json");
        let steam_vdf = tmp.path().join("sharedconfig.vdf");
        let aurora_before = br#"{"collections":[{"name":"Existing Shelf","games":[10]}]}"#;
        let steam_before = br#""UserRoamingConfigStore" { "Software" {} }"#;
        std::fs::write(&aurora_file, aurora_before).unwrap();
        std::fs::write(&steam_vdf, steam_before).unwrap();

        let mut preview = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs).unwrap();
        let dx12_id = preview.candidates()[0].id.clone();
        assert!(preview.toggle(&dx12_id));
        assert_eq!(preview.selected_count(), 1);

        preview.cancel();
        assert!(preview.is_cancelled());
        assert_eq!(preview.selected_count(), 0);
        assert!(!preview.toggle(&dx12_id));
        assert_eq!(preview.commit_plan(718, &[]), Err(PreviewError::Cancelled));
        assert_eq!(std::fs::read(&aurora_file).unwrap(), aurora_before);
        assert_eq!(std::fs::read(&steam_vdf).unwrap(), steam_before);

        // Account switch during commit fails closed and cancels the preview.
        let mut preview2 = ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs).unwrap();
        assert!(preview2.toggle(&dx12_id));
        assert_eq!(preview2.commit_plan(719, &[]), Err(PreviewError::OwnerMismatch));
        assert!(preview2.is_cancelled());
        assert_eq!(preview2.selected_count(), 0);
        assert_eq!(std::fs::read(&aurora_file).unwrap(), aurora_before);
        assert_eq!(std::fs::read(&steam_vdf).unwrap(), steam_before);
    }

    #[test]
    fn p08_multi_category_cycling_deduplicates_case_and_whitespace_and_handles_manual_input() {
        let visible: BTreeSet<u32> = (1..=20).collect();
        let inputs = [
            CandidateInput {
                name: "DX12".into(),
                category: Some("graphics  api".into()),
                appids: vec![1, 2, 3],
            },
            CandidateInput {
                name: "Vulkan".into(),
                category: Some("Graphics API".into()),
                appids: vec![4, 5],
            },
            CandidateInput {
                name: "Deck Verified".into(),
                category: Some("Steam Deck".into()),
                appids: vec![6, 7, 8, 9],
            },
            CandidateInput {
                name: "DLSS".into(),
                category: Some("api".into()),
                appids: vec![10],
            },
            CandidateInput {
                name: "FSR".into(),
                category: Some("API".into()),
                appids: vec![11, 12],
            },
            CandidateInput {
                name: "Proton".into(),
                category: Some("runtime  core".into()),
                appids: vec![14],
            },
            CandidateInput {
                name: "Wine".into(),
                category: Some("runtime core".into()),
                appids: vec![15],
            },
            CandidateInput {
                name: "Uncategorized".into(),
                category: None,
                appids: vec![13],
            },
        ];
        let preview =
            ManualPreview::new(718, Some(718), "Tech Collections", &visible, &[], &inputs).unwrap();

        // Case/whitespace variants collapse to one canonical category each, sorted by normalized key.
        assert_eq!(preview.categories(), vec!["API", "Graphics API", "runtime core", "Steam Deck"]);

        // Full cycle from All -> API -> Graphics API -> runtime core -> Steam Deck -> All without duplicate steps.
        let mut cur: Option<String> = None;
        let mut visited = Vec::new();
        for _ in 0..5 {
            cur = preview.next_category(cur.as_deref());
            visited.push(cur.clone());
        }
        assert_eq!(
            visited,
            vec![
                Some("API".to_owned()),
                Some("Graphics API".to_owned()),
                Some("runtime core".to_owned()),
                Some("Steam Deck".to_owned()),
                None,
            ]
        );

        // Manually typed lowercase or padded categories still advance to the next distinct category.
        assert_eq!(preview.next_category(Some("  api ")), Some("Graphics API".to_owned()));
        assert_eq!(preview.next_category(Some("graphics   api")), Some("runtime core".to_owned()));
        assert_eq!(preview.next_category(Some("RUNTIME  CORE")), Some("Steam Deck".to_owned()));
        assert_eq!(preview.next_category(Some("STEAM DECK")), None);
        assert_eq!(preview.next_category(Some("fps")), Some("Graphics API".to_owned()));
        assert_eq!(preview.next_category(Some("   ")), Some("API".to_owned()));
    }

    #[test]
    fn p08_multi_category_hidden_duplicates_and_threshold_sweep_keep_unfiltered_footer_invariant() {
        let visible: BTreeSet<u32> = (1..=200).collect();
        let existing = vec![
            ExistingCollection {
                name: "Deck Verified".into(),
                appids: (1..=60).collect(),
            },
            ExistingCollection {
                name: "Vulkan".into(),
                appids: (1..=40).collect(),
            },
            ExistingCollection {
                name: "Proton GE".into(),
                appids: (101..=110).collect(),
            },
        ];
        let inputs = vec![
            // Steam Deck: 1 existing (Unchanged, 60) + 1 unique (120)
            CandidateInput {
                name: "Deck Verified".into(),
                category: Some("Steam Deck".into()),
                appids: (1..=60).collect(),
            },
            CandidateInput {
                name: "Deck Playable".into(),
                category: Some("Steam Deck".into()),
                appids: (1..=120).collect(),
            },
            // Graphics API: 1 existing (ExistingCollection with different members, 30) + 1 unique (80)
            CandidateInput {
                name: "  vulkan  ".into(),
                category: Some("Graphics API".into()),
                appids: (1..=30).collect(),
            },
            CandidateInput {
                name: "DX12".into(),
                category: Some("graphics  api".into()),
                appids: (1..=80).collect(),
            },
            // Runtime: 1 unique with same_members_as existing "Proton GE" (10) -> still eligible!
            CandidateInput {
                name: "Proton Mirror".into(),
                category: Some("Runtime".into()),
                appids: (101..=110).collect(),
            },
            // Skipped rows: 1 duplicate candidate in batch, 1 empty/hidden, 1 invalid (owner leak)
            CandidateInput {
                name: "  dx12 ".into(),
                category: Some("Graphics API".into()),
                appids: vec![1, 2],
            },
            CandidateInput {
                name: "Hidden Only".into(),
                category: Some("Runtime".into()),
                appids: vec![9999],
            },
            CandidateInput {
                name: "Owner 718 Leak".into(),
                category: Some("Runtime".into()),
                appids: vec![1],
            },
        ];

        let mut preview =
            ManualPreview::new(718, Some(718), "Tech Collections", &visible, &existing, &inputs).unwrap();

        let base = preview.summary();
        assert_eq!(base.total_candidates, 5);
        assert_eq!(base.eligible_candidates, 3);
        assert_eq!(base.duplicate_candidates, 2);
        assert_eq!(base.eligible_candidates + base.duplicate_candidates, base.total_candidates);
        assert_eq!(base.skipped_empty, 1);
        assert_eq!(base.skipped_invalid, 1);
        assert_eq!(base.skipped_duplicate_candidates, 1);
        assert_eq!(base.skipped_empty + base.skipped_invalid + base.skipped_duplicate_candidates, 3);
        assert_eq!(base.visible_candidates, 5);
        assert_eq!(preview.hidden_duplicate_count(), 0);

        // Select one unique candidate ("Proton Mirror", 10 games) to verify selection survives filtering.
        let mirror_id = preview
            .candidates()
            .iter()
            .find(|c| c.name == "Proton Mirror")
            .unwrap()
            .id
            .clone();
        assert_eq!(
            preview
                .candidates()
                .iter()
                .find(|c| c.id == mirror_id)
                .unwrap()
                .same_members_as
                .as_deref(),
            Some("Proton GE")
        );
        assert!(preview.set_selected(&mirror_id, true));

        let expected_selected_summary = PreviewSummary {
            selected_candidates: 1,
            selected_unique_apps: 10,
            ..base
        };

        // Sweep heterogeneous categories, queries, hide_duplicates, and min_games thresholds.
        let matrix: [(&str, Option<&str>, usize, bool, usize, usize, &[&str]); 13] = [
            // (query, category, min_games, hide_dups, expected_visible, expected_hidden_dups, expected_names)
            ("", None, 0, false, 5, 0, &["Deck Playable", "Deck Verified", "DX12", "Proton Mirror", "vulkan"]),
            ("", None, 0, true, 3, 2, &["Deck Playable", "DX12", "Proton Mirror"]),
            ("", Some("Graphics API"), 0, false, 2, 0, &["DX12", "vulkan"]),
            ("", Some("Graphics API"), 0, true, 1, 1, &["DX12"]),
            ("", Some("Graphics API"), 31, false, 1, 0, &["DX12"]),
            ("", Some("Graphics API"), 31, true, 1, 0, &["DX12"]),
            ("", Some("Graphics API"), 81, false, 0, 0, &[]),
            ("", Some("Steam Deck"), 0, true, 1, 1, &["Deck Playable"]),
            ("", Some("Steam Deck"), 61, true, 1, 0, &["Deck Playable"]),
            ("", Some("Runtime"), 0, true, 1, 0, &["Proton Mirror"]),
            ("vulkan", None, 0, true, 0, 1, &[]),
            ("deck", Some("Steam Deck"), 0, true, 1, 1, &["Deck Playable"]),
            ("", Some("Unknown Category"), 0, true, 0, 0, &[]),
        ];

        for (query, category, min_games, hide_duplicates, expected_visible, expected_hidden_dups, expected_names) in matrix {
            let filter = PreviewFilter {
                query: query.to_owned(),
                category: category.map(str::to_owned),
                min_games,
                hide_duplicates,
            };
            preview.set_filter(filter.clone());
            let names: Vec<_> = preview
                .filtered_candidates()
                .iter()
                .map(|c| c.name.as_str())
                .collect();
            assert_eq!(names.as_slice(), expected_names, "{filter:?}");
            assert_eq!(preview.hidden_duplicate_count(), expected_hidden_dups, "{filter:?}");

            // Exact accounting identity: visible(hide=true) + hidden_dups == visible(hide=false).
            if hide_duplicates {
                let with_dups = PreviewFilter {
                    hide_duplicates: false,
                    ..filter.clone()
                };
                assert_eq!(
                    names.len() + expected_hidden_dups,
                    preview.filtered_candidates_for(&with_dups).len(),
                    "{filter:?}",
                );
            }

            // Unfiltered footer counts (eligible / existing / skipped / total / selected) never drift!
            assert_eq!(
                preview.summary(),
                PreviewSummary {
                    visible_candidates: expected_visible,
                    ..expected_selected_summary
                },
                "{filter:?}",
            );
        }

        // min_games_candidate_counts_for excludes hidden categories and hidden duplicates.
        let api_hide_dups = PreviewFilter {
            category: Some("Graphics API".into()),
            min_games: 50,
            hide_duplicates: true,
            query: String::new(),
        };
        assert_eq!(preview.min_games_candidate_counts_for(&api_hide_dups), vec![80]);
        let api_show_dups = PreviewFilter {
            hide_duplicates: false,
            ..api_hide_dups.clone()
        };
        assert_eq!(preview.min_games_candidate_counts_for(&api_show_dups), vec![80, 30]);
        let all_hide_dups = PreviewFilter {
            category: None,
            min_games: 100,
            hide_duplicates: true,
            query: String::new(),
        };
        assert_eq!(preview.min_games_candidate_counts_for(&all_hide_dups), vec![120, 80, 10]);

        // Selection survived every filter sweep and commits cleanly to AuroraLocalOnly.
        let plan = preview.commit_plan(718, &[]).unwrap();
        assert_eq!(plan.target, ImportTarget::AuroraLocalOnly);
        assert!(!plan.touches_steam_files);
        assert_eq!(plan.collections.len(), 1);
        assert_eq!(plan.collections[0].name, "Proton Mirror");
    }

    #[test]
    fn m44i_member_pager_uses_one_painted_offset_and_keeps_a_live_endpoint_arrow() {
        use NativePageDirection::{Next, Previous};
        let before: BTreeSet<_> = (1..=25).collect();
        let after: BTreeSet<_> = (101..=113).collect();
        let first = native_members_page(Some(&before), Some(&after), 0);
        assert_eq!((first.index, first.pages), (0, 3));
        assert_eq!(first.step(Previous), None);
        assert_eq!(first.step(Next), Some(1));
        assert_eq!(first.focus_arrow(Previous), Some(Next));

        let second = native_members_page(Some(&before), Some(&after), 1);
        assert_eq!(second.after, "113");
        assert_eq!(second.step(Previous), Some(0));
        assert_eq!(second.step(Next), Some(2));
        assert_eq!(second.focus_arrow(Previous), Some(Previous));
        assert_eq!(second.focus_arrow(Next), Some(Next));

        let tail = native_members_page(Some(&before), Some(&after), usize::MAX);
        assert_eq!((tail.index, tail.pages), (2, 3));
        assert_eq!((&*tail.before, &*tail.after), ("25", ""));
        assert_eq!(tail.step(Next), None);
        assert_eq!(tail.step(Previous), Some(1));
        assert_eq!(tail.focus_arrow(Next), Some(Previous));

        let empty = native_members_page(None, None, usize::MAX);
        assert_eq!((empty.index, empty.pages), (0, 1));
        assert!(empty.before.is_empty() && empty.after.is_empty());
        assert_eq!((empty.step(Previous), empty.step(Next)), (None, None));
        assert_eq!(empty.focus_arrow(Next), None);
    }

    #[test]
    fn m44i_candidate_focus_requires_original_visible_face_and_never_rechecks() {
        let owner = 718;
        let visible = BTreeSet::from([11, 22, 33]);
        let candidate = |name: &str, appids| CandidateInput {
            name: name.into(),
            category: Some("Rendering".into()),
            appids,
        };
        let old_input = candidate("Middle collection", vec![22]);
        let neighbor = candidate("Nearby collection", vec![11]);
        let earlier = candidate("Earlier collection", vec![33]);
        let make = |inputs: &[CandidateInput]| {
            ManualPreview::new(owner, Some(owner), "Tech Collections", &visible, &[], inputs).unwrap()
        };
        let mut old_view = make(&[old_input.clone(), neighbor.clone()]);
        let id = old_view.candidates()[0].id.clone();
        assert!(old_view.toggle(&id));
        let old = old_view.focused_candidate(|row| row.id == id).unwrap();
        assert!(old.selected);

        let mut refreshed = make(&[earlier, old_input.clone(), neighbor.clone()]);
        let exact = refreshed.return_candidate(old).unwrap();
        assert_eq!(refreshed.candidates()[1].id, exact.id);
        assert!(!exact.selected && refreshed.selected_count() == 0);

        let mut input = ReviewInput::default();
        input.replace(1, false);
        assert!(!input.presented(2, true, false, false));
        assert!(input.presented(3, true, true, true));
        input.queue_return_focus(Some(exact));
        let generation = input.generation();
        input.replace(4, true);
        assert_ne!(input.generation(), generation);
        assert_eq!(input.take_return_focus(), None);
        input.queue_return_focus(Some(exact));
        assert!(!input.presented(4, true, true, false));
        assert!(!input.presented(5, false, false, true)); // a covered pass is not a witness
        assert_eq!(input.take_return_focus(), Some(Some(id.clone())));
        assert_eq!(input.take_return_focus(), None);
        assert!(!input.presented(6, true, false, true)); // old up is consumed
        assert!(input.presented(7, true, true, true)); // fresh down
        assert!(input.presented(8, true, false, true)); // fresh up
        input.queue_return_focus(None);
        assert_eq!(input.take_return_focus(), Some(None));
        input.queue_return_focus(Some(exact));
        input.retire();
        assert_eq!(input.take_return_focus(), None);

        let alias = candidate("Middle collection", vec![11]);
        let replaced = make(&[alias, old_input, neighbor.clone()]);
        assert_eq!(replaced.candidates()[0].id, old.id);
        assert!(replaced.return_candidate(old).is_none());
        assert!(make(&[neighbor]).return_candidate(old).is_none());

        refreshed.set_filter(PreviewFilter { query: "nearby".into(), ..Default::default() });
        assert!(refreshed.return_candidate(old).is_none());
        refreshed.set_filter(PreviewFilter::default());
        refreshed.cancel();
        assert!(refreshed.return_candidate(old).is_none());
    }

    #[test]
    fn m46q_empty_reload_requires_fresh_selection_and_cancel_does_not_make_a_plan() {
        let owner = 718;
        let visible = BTreeSet::from([11, 22, 33]);
        let shelf = ExistingCollection {
            name: "Synthetic existing shelf".into(),
            appids: BTreeSet::from([33]),
        };
        let existing = [shelf.clone()];
        let row = |category: &str, appids| CandidateInput {
            name: "Synthetic collection".into(),
            category: Some(category.into()),
            appids,
        };
        let make = |inputs: &[CandidateInput]| {
            ManualPreview::new(owner, Some(owner), "Tech Collections", &visible, &existing, inputs)
                .unwrap()
        };
        let mut before = make(&[row("Rendering", vec![11])]);
        before.set_filter(PreviewFilter { query: "synthetic".into(), ..Default::default() });
        let id = before.candidates()[0].id.clone();
        assert!(before.toggle(&id));
        let prior = before.focused_candidate(|c| c.id == id).unwrap().clone();
        assert!(prior.selected);
        let mut input = ReviewInput::default();
        input.replace(1, false);
        assert!(!input.presented(2, true, false, false));
        assert!(input.presented(3, true, true, true));

        let mut empty = make(&[]);
        empty.set_filter(before.filter().clone());
        before.cancel();
        input.replace(4, true);
        input.queue_return_focus(empty.return_candidate(&prior));
        assert_eq!(input.take_return_focus(), Some(None)); // Refresh, never an index
        assert_eq!((empty.owner(), empty.plugin()), (owner, "Tech Collections"));
        assert!(empty.candidates().is_empty()); // not just hidden by a filter
        let summary = empty.summary();
        assert_eq!((summary.total_candidates, summary.visible_candidates, summary.selected_candidates),
            (0, 0, 0));
        assert!(!empty.toggle(&id));
        assert_eq!(empty.commit_plan(owner, &[]), Err(PreviewError::NothingSelected));
        assert!(!input.presented(4, true, true, false));
        assert!(!input.presented(5, true, true, false));
        assert!(!input.presented(6, true, true, false)); // even after a continuous paint

        // Same key and members, but a changed category changes the caption.
        // An old row's identity/description must not become the recovered row's.
        let mut recovered = make(&[row("Compatibility", vec![11])]);
        recovered.set_filter(empty.filter().clone());
        empty.cancel();
        input.replace(7, true);
        assert_eq!(recovered.candidates()[0].id, id);
        assert!(recovered.return_candidate(&prior).is_none());
        assert!(!input.presented(7, true, true, false));
        assert!(!input.presented(8, true, true, false));
        assert!(!input.presented(9, true, false, true)); // retired release
        assert_eq!(recovered.selected_count(), 0);
        let shown = recovered.focused_candidate(|c| c.id == id).unwrap();
        assert_eq!((shown.name.as_str(), shown.category.as_deref(), shown.appids.len()),
            ("Synthetic collection", Some("Compatibility"), 1));
        assert_eq!((recovered.owner(), recovered.plugin()), (owner, "Tech Collections"));
        assert!(input.presented(10, true, true, true));
        assert!(input.presented(11, true, false, true));
        assert!(recovered.toggle(&id)); // only after a fresh contact
        recovered.cancel();
        input.retire();
        assert!(!recovered.toggle(&id));
        assert_eq!(recovered.selected_count(), 0);
        assert_eq!(recovered.commit_plan(owner, &[]), Err(PreviewError::Cancelled));
        assert_eq!(before.commit_plan(owner, &[]), Err(PreviewError::Cancelled));
        assert_eq!(empty.commit_plan(owner, &[]), Err(PreviewError::Cancelled));
        assert_eq!(existing, [shelf]);
    }

    #[test]
    fn m42k_preview_source_switch_then_clear_retires_old_focus_and_contact() {
        use super::super::{DrawerRows, TechPanel, icons, qa_id};
        use crate::bigpicture::focus::{Focus, Place};
        use egui::{Event, Modifiers, PointerButton};

        let candidate = |name: &str, category: Option<&str>, ids: &[u32]| CandidateInput {
            name: name.into(),
            category: category.map(str::to_owned),
            appids: ids.to_vec(),
        };
        let mut old = ManualPreview::new(
            718, Some(718), "Tech Collections", &BTreeSet::from([11, 44]), &[],
            &[
                candidate("Shared name", Some("GPU"), &[11]),
                candidate("Old uncategorized", None, &[44]),
            ],
        ).unwrap();
        old.set_filter(PreviewFilter { category: Some(" gpu ".into()), ..Default::default() });
        let logical_id = old.filtered_candidates()[0].id.clone();

        let mut next = ManualPreview::new(
            718, Some(718), "Tech Collections", &BTreeSet::from([22, 33, 44]), &[],
            &[
                candidate("shared   name", Some("Render"), &[44]),
                candidate("Shared name", Some("Render"), &[22, 33]),
                candidate("Uncategorized", None, &[44]),
            ],
        ).unwrap();

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 460.0));
        let theme = ui::Theme::default();
        let refresh = qa_id("p08-refresh");
        let old_view = 42;
        let new_view = 43;
        let mut input = ReviewInput::default();
        let mut focus = Focus::default();
        let mut time = 0.0;
        let mut draw = |preview: &mut ManualPreview, input: &mut ReviewInput, focus: &mut Focus,
                        view, replace, press, events: Vec<Event>| {
            time += 0.1;
            let mut once = true;
            let mut armed = false;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            }, |ui| {
                if !std::mem::take(&mut once) { return; }
                focus.begin_drawer(ui, None, press, |_| false, false);
                let mut rows = DrawerRows {
                    ui, theme: &theme, focus, clip: screen, span: screen.x_range(),
                    y: 8.0, s: 1.0, active: true, place: Place::Page, open_style: true,
                };
                rows.button(refresh, icons::LIST, "Refresh", "", false);
                if replace {
                    TechPanel::replace_review_input(input, &mut rows);
                }
                armed = TechPanel::paint_candidate_choices(&mut rows, preview, input, view).0;
                TechPanel::preview_summary(&mut rows, preview);
                rows.focus.end(&[], refresh);
            });
            textures.finish(&mut output);
            armed
        };

        assert!(!draw(&mut old, &mut input, &mut focus, old_view, true, false, vec![]));
        assert!(!draw(&mut old, &mut input, &mut focus, old_view, false, false, vec![]));
        assert!(draw(&mut old, &mut input, &mut focus, old_view, false, false, vec![]));
        let old_row = TechPanel::candidate_row_id(old_view, input.generation(), &logical_id);
        let old_pos = ctx.read_response(old_row).expect("old candidate").interact_rect.center();
        focus.current = Some(old_row);
        let button = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        draw(&mut old, &mut input, &mut focus, old_view, false, false,
            vec![Event::PointerMoved(old_pos), button(old_pos, true)]);
        assert_eq!(old.selected_count(), 0);

        // The source's old category no longer exists. Match the production
        // refresh order: retain the query, cancel the old model, retire input.
        next.set_filter(old.filter().clone());
        old.cancel();
        assert!(!draw(&mut next, &mut input, &mut focus, new_view, true, true, vec![]));
        assert_eq!(next.summary().visible_candidates, 0);
        assert_eq!(next.summary().total_candidates, 2);
        assert_eq!(focus.current, Some(refresh));
        assert!(focus.exists(refresh) && !focus.exists(old_row));

        // Clearing that category while the old pointer releases must register
        // the new cards without applying the old input to either of them.
        next.set_filter(PreviewFilter::default());
        assert!(!draw(&mut next, &mut input, &mut focus, new_view, true, true,
            vec![button(old_pos, false)]));
        let refreshed_row = TechPanel::candidate_row_id(new_view, input.generation(), &logical_id);
        assert_ne!(old_row, refreshed_row);
        assert!(focus.exists(refreshed_row) && !focus.exists(old_row));
        assert!(focus.current.is_some_and(|id| focus.exists(id)));
        let visible = next.filtered_candidates();
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().any(|row| row.category.is_none() && row.appids == BTreeSet::from([44])));
        assert!(visible.iter().any(|row| row.id == logical_id && row.appids == BTreeSet::from([22, 33])));
        let summary = next.summary();
        assert_eq!((summary.visible_candidates, summary.total_candidates, summary.selected_candidates,
            summary.skipped_duplicate_candidates), (2, 2, 0, 1));

        assert!(!draw(&mut next, &mut input, &mut focus, new_view, false, false, vec![]));
        let pos = ctx.read_response(refreshed_row).expect("new candidate").interact_rect.center();
        assert!(draw(&mut next, &mut input, &mut focus, new_view, false, false,
            vec![Event::PointerMoved(pos), button(pos, true)]));
        assert!(draw(&mut next, &mut input, &mut focus, new_view, false, false,
            vec![button(pos, false)]));
        let summary = next.summary();
        assert_eq!((summary.selected_candidates, summary.selected_unique_apps), (1, 2));
        assert!(old.is_cancelled() && !old.toggle(&logical_id));

        // A same-view refresh reorders the exact visible card, not its identity.
        // Rebind only focus; the old held pointer and checkmark do not transfer.
        let anchor = next.focused_candidate(|row| row.id == logical_id).unwrap().clone();
        assert!(anchor.selected);
        let old_pos = ctx.read_response(refreshed_row).unwrap().interact_rect.center();
        draw(&mut next, &mut input, &mut focus, new_view, false, false,
            vec![Event::PointerMoved(old_pos), button(old_pos, true)]);
        let mut reordered = ManualPreview::new(
            718, Some(718), "Tech Collections", &BTreeSet::from([22, 33, 44]), &[],
            &[
                candidate("Earlier card", None, &[44]),
                candidate("Shared name", Some("Render"), &[22, 33]),
            ],
        ).unwrap();
        assert!(!draw(&mut reordered, &mut input, &mut focus, new_view, true, false, vec![]));
        input.queue_return_focus(reordered.return_candidate(&anchor));
        let rebound = TechPanel::candidate_row_id(new_view, input.generation(), &logical_id);
        assert!(!draw(&mut reordered, &mut input, &mut focus, new_view, false, true,
            vec![button(old_pos, false)]));
        assert_ne!(rebound, refreshed_row);
        assert_eq!(focus.current, Some(rebound));
        assert!(focus.exists(rebound) && !focus.exists(refreshed_row));
        assert_eq!(reordered.selected_count(), 0);
        assert!(draw(&mut reordered, &mut input, &mut focus, new_view, false, true, vec![]));
        assert_eq!(reordered.selected_count(), 1);

        // Removing that candidate must not transfer focus to the new card at
        // the old offset, even with a controller confirm in the first repaint.
        let mut removed = ManualPreview::new(
            718, Some(718), "Tech Collections", &BTreeSet::from([44]), &[],
            &[candidate("Different card", None, &[44])],
        ).unwrap();
        assert!(!draw(&mut removed, &mut input, &mut focus, new_view, true, false, vec![]));
        input.queue_return_focus(removed.return_candidate(&anchor));
        assert!(!draw(&mut removed, &mut input, &mut focus, new_view, false, true, vec![]));
        assert_eq!(focus.current, Some(refresh));
        assert_eq!(removed.selected_count(), 0);
    }

    #[test]
    fn m28w_card_status_transition_retires_input_and_blocks_non_unique_buttons() {
        let visible = BTreeSet::from([10, 20, 30]);
        let emu_input = CandidateInput {
            name: "Armada Emulators".into(),
            category: Some("Emulation".into()),
            appids: vec![10, 20],
        };
        let store_input = CandidateInput {
            name: "Armada Store Packs".into(),
            category: Some("Store".into()),
            appids: vec![30],
        };

        let mut first = ManualPreview::new(
            718,
            Some(718),
            "Armada Store",
            &visible,
            &[],
            std::slice::from_ref(&emu_input),
        )
        .unwrap();
        let emu_id = first.candidates()[0].id.clone();
        assert_eq!(emu_id, candidate_id("armada emulators"));

        let mut gate = ReviewInput::default();
        gate.replace(1, false);
        assert!(!gate.presented(2, true, false, false)); // first live paint never arms
        assert!(gate.presented(3, true, false, false)); // continuous live paint arms
        assert!(first.toggle(&emu_id));
        assert_eq!(first.selected_count(), 1);

        // Status refresh arrives while contact is held; "Armada Emulators" is now
        // an existing shelf and must not remain a selectable button.
        let prev_gen = gate.generation();
        first.cancel();
        let existing = vec![ExistingCollection {
            name: "Armada Emulators".into(),
            appids: BTreeSet::from([10, 20]),
        }];
        let mut refreshed = ManualPreview::new(
            718,
            Some(718),
            "Armada Store",
            &visible,
            &existing,
            &[emu_input, store_input],
        )
        .unwrap();
        gate.replace(4, true);
        assert_ne!(gate.generation(), prev_gen);
        assert!(!gate.presented(4, true, true, true));
        assert!(!gate.presented(5, true, false, true)); // release from held press drains
        assert!(gate.presented(6, true, false, false)); // fresh frame arms

        let emu_row = refreshed
            .candidates()
            .iter()
            .find(|c| c.id == emu_id)
            .expect("card identity remains deterministic");
        assert_eq!(emu_row.duplicate, DuplicateStatus::Unchanged);
        assert!(!refreshed.toggle(&emu_id));
        assert!(!refreshed.set_selected(&emu_id, true));

        let store_id = refreshed
            .candidates()
            .iter()
            .find(|c| c.name == "Armada Store Packs")
            .unwrap()
            .id
            .clone();
        assert!(refreshed.toggle(&store_id));
        assert_eq!(refreshed.selected_count(), 1);

        // Clean cancellation drops selection and prevents post-cancel activation.
        refreshed.cancel();
        assert!(refreshed.is_cancelled());
        assert_eq!(refreshed.selected_count(), 0);
        assert!(!refreshed.toggle(&store_id));
        assert_eq!(refreshed.commit_plan(718, &[]), Err(PreviewError::Cancelled));
    }
}
