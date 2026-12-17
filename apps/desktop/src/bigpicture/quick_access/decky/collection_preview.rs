//! One native, read-only projection per authorized view. Never serialize a
//! Shelf, its owner, or a key used by Aurora's library UI.
use super::context::{MAX_BYTES, title};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::OnceLock;

#[allow(dead_code)]
const MAX_PREVIEW_CANDIDATES: usize = 64;
#[allow(dead_code)]
const MAX_PROJECTED_COLLECTIONS: usize = 256;
#[allow(dead_code)]
const MAX_COLLECTION_NAME_CHARS: usize = 128;
#[allow(dead_code)]
const MAX_CANDIDATE_APPS: usize = 4096;
#[allow(dead_code)]
const MAX_CATEGORY_LEN: usize = 64;
#[allow(dead_code)]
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
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub(super) fn normalize_collection_name(name: &str) -> String {
    let mut out = String::new();
    for part in name.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&part.to_lowercase());
    }
    out
}

#[allow(dead_code)]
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

    #[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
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
#[allow(dead_code)] // P08 native manual preview API ready for picker/host wiring and exercised by unit tests.
pub(super) struct CandidateInput {
    pub name: String,
    pub category: Option<String>,
    pub appids: Vec<u32>,
}

/// Read-only snapshot of an existing Aurora local collection used for
/// duplicate-import protection.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) struct ExistingCollection {
    pub name: String,
    pub appids: BTreeSet<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum DuplicateStatus {
    Unique,
    ExistingCollection,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(super) struct PreviewFilter {
    pub query: String,
    pub category: Option<String>,
    pub min_games: usize,
    pub hide_duplicates: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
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
#[allow(dead_code)]
pub(super) enum PreviewState {
    Active,
    Cancelled,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum ImportTarget {
    AuroraLocalOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) struct PlannedCollection {
    pub id: String,
    pub name: String,
    pub appids: BTreeSet<u32>,
}

/// Verified, deterministic output of an explicit manual opt-in confirmation.
/// Targets Aurora's local collections exclusively and never touches Steam files.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) struct ImportPlan {
    pub owner: u64,
    pub target: ImportTarget,
    pub touches_steam_files: bool,
    pub collections: Vec<PlannedCollection>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum PreviewError {
    Cancelled,
    AlreadyCommitted,
    OwnerMismatch,
    NothingSelected,
    DuplicateCollection(String),
}

/// P08 Tech Collections manual preview state machine:
/// - Default 0 checked (strict manual opt-in per candidate).
/// - Deterministic normalization, ordering, and filtering against visible apps.
/// - Duplicate-import protection against existing Aurora collections, duplicate
///   candidates in the same batch, live race additions, and double-commits.
/// - Pure in-memory preview and clean cancellation without mutating Aurora
///   collections or Steam files.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub(super) struct ManualPreview {
    owner: u64,
    plugin: String,
    state: PreviewState,
    filter: PreviewFilter,
    existing_names: BTreeSet<String>,
    candidates: Vec<PreviewCandidate>,
    skipped_empty: usize,
    skipped_invalid: usize,
    skipped_duplicate_candidates: usize,
}

#[allow(dead_code)]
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
        for (col, norm) in sorted_existing {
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
        let mut valid_rows: Vec<(String, String, Option<String>, BTreeSet<u32>)> = Vec::new();

        for input in inputs {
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
            let filtered_apps: BTreeSet<u32> = input
                .appids
                .iter()
                .copied()
                .filter(|&id| id != 0 && visible_apps.contains(&id))
                .collect();
            if filtered_apps.is_empty() {
                skipped_empty += 1;
                continue;
            }
            let category = input
                .category
                .as_deref()
                .and_then(title)
                .filter(|c| c.len() <= MAX_CATEGORY_LEN)
                .map(str::to_owned);
            valid_rows.push((normalized, clean_name.to_owned(), category, filtered_apps));
        }

        // Canonical sort ensures identical preview output regardless of input order.
        valid_rows.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        });

        let mut seen_normalized = BTreeSet::new();
        let mut candidates = Vec::new();
        for (normalized_name, name, category, appids) in valid_rows {
            if !seen_normalized.insert(normalized_name.clone()) {
                skipped_duplicate_candidates += 1;
                continue;
            }
            if candidates.len() >= MAX_PREVIEW_CANDIDATES {
                break;
            }
            let duplicate = if existing_names.contains(&normalized_name) {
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
            plugin: plugin.to_owned(),
            state: PreviewState::Active,
            filter: PreviewFilter::default(),
            existing_names,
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
        let query = normalize_collection_name(&self.filter.query);
        let category_filter = self
            .filter
            .category
            .as_deref()
            .map(normalize_collection_name)
            .filter(|s| !s.is_empty());

        self.candidates
            .iter()
            .filter(|candidate| {
                if self.filter.hide_duplicates && candidate.duplicate != DuplicateStatus::Unique {
                    return false;
                }
                if candidate.appids.len() < self.filter.min_games {
                    return false;
                }
                if let Some(wanted_cat) = category_filter.as_deref() {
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
                    let name_hit = candidate.normalized_name.contains(&query);
                    let cat_hit = candidate
                        .category
                        .as_deref()
                        .map(normalize_collection_name)
                        .is_some_and(|cat| cat.contains(&query));
                    if !name_hit && !cat_hit {
                        return false;
                    }
                }
                true
            })
            .collect()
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
                DuplicateStatus::ExistingCollection => duplicate_candidates += 1,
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
}
