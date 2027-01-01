//! Resolving owned licenses into named apps via PICS (Steam's product info service).
//!
//! licenses -> package info (binary KV, lists app ids) -> app access tokens
//! -> app info (text KV with name, type, launch options).

use crate::Error;
use model::{AppId, LaunchOption, OwnedApp};
use net::{Connection, emsg};
use proto::*;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

type Result<T> = std::result::Result<T, Error>;

/// App types shown in the library.
const LIBRARY_TYPES: &[&str] = &["game", "demo", "application", "tool", "music", "video", "dlc"];

/// Bump when [`classify_app_with_policy`] reads something new, so saved libraries are
/// fetched again in full instead of missing the new field.
// Preserve the Linux/Windows split when migrating the old negative cache.
const PREVIOUS_PARSE_VERSION: u32 = if cfg!(target_os = "linux") { 5 } else { 4 };
const PRE_STEAMOS_PROJECTION_VERSION: u32 = PREVIOUS_PARSE_VERSION + 16;
const PRE_BETA_MANIFEST_VERSION: u32 = PREVIOUS_PARSE_VERSION + 18;
const PRE_DLC_PARENT_VERSION: u32 = PREVIOUS_PARSE_VERSION + 20;
const PARSE_VERSION: u32 = PREVIOUS_PARSE_VERSION + 22;
/// A full refresh at least this often, whatever the change numbers say.
const FULL_EVERY: u64 = 7 * 24 * 60 * 60;

/// Explicit permanent server-side PICS rejections observed for requested AppIDs.
///
/// Kept separate from ordinary non-library `others` and from transient missing
/// gaps so permanent CM denials/unusable inline rows are surfaced clearly in
/// structured logs and do not block `complete=true` or checkpoint persistence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct TerminalRejections {
    pub(super) denied_missing_token: BTreeSet<AppId>,
    pub(super) inline_rejected: BTreeSet<AppId>,
    // A public body accompanying a missing-token response is not evidence
    // of ownership withdrawal. Remember its stricter NO-WIPE provenance.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    public_stub_denied: BTreeSet<AppId>,
    // This is provenance, NOT a terminal coverage result. Even an unconfirmed
    // public body must survive the next credential/product-info request.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    public_stub_observed: BTreeSet<AppId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) denied_or_unknown_packages: BTreeSet<u32>,
    // Wire-batch evidence only. Never deserialize, or accumulate in extend().
    #[serde(skip)]
    fresh_explicit_public_denied: BTreeSet<AppId>,
}

impl TerminalRejections {
    pub(super) fn is_empty(&self) -> bool {
        self.denied_missing_token.is_empty()
            && self.inline_rejected.is_empty()
            && self.denied_or_unknown_packages.is_empty()
    }

    fn is_serializable_empty(&self) -> bool {
        self.is_empty() && self.public_stub_denied.is_empty() && self.public_stub_observed.is_empty()
    }

    fn public_stub_provenance(&self) -> BTreeSet<AppId> {
        self.public_stub_observed.union(&self.public_stub_denied).copied().collect()
    }

    fn has_public_stub(&self, id: &AppId) -> bool {
        self.public_stub_observed.contains(id) || self.public_stub_denied.contains(id)
    }

    fn remember_public_stub_provenance(&mut self) {
        self.public_stub_observed.extend(self.public_stub_denied.iter().copied());
    }

    // Only a usable positive library row or independently verified withdrawal
    // clears the protection. Re-fetching or another negative result does not.
    fn clear_public_stub(&mut self, id: &AppId) {
        self.fresh_explicit_public_denied.remove(id);
        self.public_stub_denied.remove(id);
        self.public_stub_observed.remove(id);
    }

    fn clear_withdrawn_public_stubs(&mut self, withdrawn: &HashSet<AppId>) {
        self.public_stub_denied.retain(|id| !withdrawn.contains(id));
        self.public_stub_observed.retain(|id| !withdrawn.contains(id));
    }

    pub(super) fn contains(&self, id: &AppId) -> bool {
        self.denied_missing_token.contains(id) || self.inline_rejected.contains(id)
    }

    pub(super) fn contains_package(&self, pkg_id: &u32) -> bool {
        self.denied_or_unknown_packages.contains(pkg_id)
    }

    fn insert_denied_missing_token(&mut self, id: AppId) {
        self.inline_rejected.remove(&id);
        self.denied_missing_token.insert(id);
    }

    fn insert_inline_rejected(&mut self, id: AppId) {
        if !self.denied_missing_token.contains(&id) {
            self.inline_rejected.insert(id);
        }
    }

    fn insert_denied_or_unknown_package(&mut self, pkg_id: u32) {
        self.denied_or_unknown_packages.insert(pkg_id);
    }

    fn remove_package(&mut self, pkg_id: &u32) {
        self.denied_or_unknown_packages.remove(pkg_id);
    }

    fn remove(&mut self, id: &AppId) {
        self.fresh_explicit_public_denied.remove(id);
        self.denied_missing_token.remove(id);
        self.inline_rejected.remove(id);
        if self.public_stub_denied.remove(id) {
            self.public_stub_observed.insert(*id);
        }
    }

    fn remove_for_positive(&mut self, id: &AppId) {
        self.remove(id);
        self.clear_public_stub(id);
    }

    fn extend(&mut self, other: &Self) {
        self.public_stub_observed.extend(other.public_stub_provenance());
        for &id in &other.denied_missing_token {
            self.insert_denied_missing_token(id);
        }
        for &id in &other.inline_rejected {
            self.insert_inline_rejected(id);
        }
        // An ordinary denial in a later batch inherits earlier observed
        // public-body provenance without certifying that body as an app.
        self.public_stub_denied.extend(self.public_stub_observed.iter().copied()
            .filter(|id| self.denied_missing_token.contains(id) || self.inline_rejected.contains(id)));
        self.denied_or_unknown_packages.extend(other.denied_or_unknown_packages.iter().copied());
    }

    fn retain(&mut self, mut keep: impl FnMut(&AppId) -> bool) {
        self.remember_public_stub_provenance();
        self.denied_missing_token.retain(|id| keep(id));
        self.inline_rejected.retain(|id| keep(id));
        self.public_stub_denied.retain(|id| self.denied_missing_token.contains(id) || self.inline_rejected.contains(id));
        self.fresh_explicit_public_denied.retain(|id| self.public_stub_denied.contains(id)
            && self.denied_missing_token.contains(id));
    }

    fn retain_packages(&mut self, mut keep: impl FnMut(&u32) -> bool) {
        self.denied_or_unknown_packages.retain(|id| keep(id));
    }

    pub(super) fn counts(&self) -> TerminalRejectionCounts {
        TerminalRejectionCounts {
            denied_missing_token: self.denied_missing_token.len(),
            inline_rejected: self.inline_rejected.len(),
        }
    }

    fn counts_excluding(&self, excluded: &HashSet<AppId>) -> TerminalRejectionCounts {
        TerminalRejectionCounts {
            denied_missing_token: self.denied_missing_token.iter().filter(|id| !excluded.contains(id)).count(),
            inline_rejected: self.inline_rejected.iter().filter(|id| !excluded.contains(id)).count(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct TerminalRejectionCounts {
    pub(super) denied_missing_token: usize,
    pub(super) inline_rejected: usize,
}

impl TerminalRejectionCounts {
    pub(super) fn total(self) -> usize {
        self.denied_missing_token + self.inline_rejected
    }
}

/// What the last library refresh found, so the next sign-in only asks
/// Steam for what changed since (PICS change numbers, like Steam's own
/// appinfo cache) instead of every app the account owns.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Cache {
    // The directory key is only the low 32 bits of the Steam ID.
    owner: model::SteamId,
    parse_version: u32,
    /// Menu language used for names and artwork, not depot language.
    language: String,
    app_version: String,
    /// Unix seconds of the last full refresh.
    full_at: u64,
    change_number: u32,
    /// Each owned package's app ids.
    packages: BTreeMap<u32, Vec<AppId>>,
    /// Per-package PICS `change_number` for Phase A `meta_data_only=true` sweeps.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    package_changes: BTreeMap<u32, u32>,
    /// Library apps, as resolved.
    apps: Vec<OwnedApp>,
    /// Per-app `(change_number, sha1)` for Phase A `meta_data_only=true` sweeps.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    app_meta: BTreeMap<AppId, (u32, [u8; 20])>,
    /// Other app ids already looked at (not shown in the library).
    others: BTreeSet<AppId>,
    /// Explicit server-side terminal rejections (denied_missing_token / inline_rejected / denied_or_unknown_packages).
    #[serde(default, skip_serializing_if = "TerminalRejections::is_serializable_empty")]
    terminal_rejections: TerminalRejections,
    // This authenticated refresh only. Never persisted or reused across attempts.
    #[serde(skip)]
    public_confirmation: Option<PublicConfirmation>,
}

#[derive(Default)]
struct PublicConfirmation {
    main: HashSet<AppId>,
    reconfirmed: HashSet<AppId>,
    poisoned: HashSet<AppId>,
    pending: HashSet<AppId>,
}

impl PublicConfirmation {
    fn new(prior: &BTreeSet<AppId>) -> Self {
        // Legacy persisted provenance conflates clean and dirty denials.
        // It cannot be counted or laundered as a fresh witness.
        Self { poisoned: prior.iter().copied().collect(), ..Default::default() }
    }

    fn begin(&mut self, ids: &[AppId], previous: &HashSet<AppId>) {
        // Dropped futures/deadlines leave outstanding requests; a later
        // batch must never launder such an incomplete receipt.
        self.poisoned.extend(self.pending.drain());
        for &id in ids {
            if previous.contains(&id) {
                self.reconfirmed.remove(&id);
                self.pending.insert(id);
            }
        }
    }

    fn observe(&mut self, expected: &[AppId], terminal: &TerminalRejections, adaptive: bool) {
        for id in expected {
            if !self.pending.remove(id) { continue; }
            if !terminal.fresh_explicit_public_denied.contains(id) {
                self.poisoned.insert(*id);
                self.main.remove(id);
                self.reconfirmed.remove(id);
            } else if !self.poisoned.contains(id) {
                if adaptive {
                    if self.main.contains(id) { self.reconfirmed.insert(*id); }
                } else {
                    self.main.insert(*id);
                }
            }
        }
    }

    fn permits(&self, id: &AppId) -> bool {
        self.main.contains(id) && self.reconfirmed.contains(id)
            && !self.poisoned.contains(id) && !self.pending.contains(id)
    }
}

impl Cache {
    fn blocks_previous_settlement(&self, id: &AppId) -> bool {
        self.terminal_rejections.has_public_stub(id)
            && !(self.terminal_rejections.denied_missing_token.contains(id)
                && self.public_confirmation.as_ref().is_some_and(|proof| proof.permits(id)))
    }

    fn matches_language(&self, language: &str) -> bool {
        // Empty on pre-localization caches. Do not reuse untranslated names.
        !self.language.is_empty() && self.language == language
    }
}

// Transport gaps are properties of this refresh, never ownership grants.
// They do not belong in account.json or pics.json.
pub(super) struct Catalog {
    pub(super) apps: Vec<OwnedApp>,
    pub(super) gaps: Gaps,
    pub(super) checkpoint: Option<Checkpoint>,
    pub(super) withdrawn: HashSet<AppId>,
}

#[cfg(test)]
impl Catalog {
    pub(super) fn fixture(expected: &[AppId], resolved: &[AppId], withdrawn: &[AppId]) -> Self {
        let cache = Cache {
            packages: BTreeMap::from([(1, expected.to_vec())]),
            apps: resolved.iter().map(|&app_id| OwnedApp { app_id, ..Default::default() }).collect(),
            ..Default::default()
        };
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        Self { apps: cache.apps.clone(), gaps, checkpoint: Some(Checkpoint(cache)), withdrawn: withdrawn.iter().copied().collect() }
    }

    // Self-consistent current reply: every requested ID has a row, but the
    // previous visible library may be larger than its verified package map.
    pub(super) fn fixture_with_previous(previous: &[AppId], prior_package: Option<&[AppId]>, current: &[AppId]) -> Self {
        let cache = Cache {
            packages: BTreeMap::from([(1, current.to_vec())]),
            apps: current.iter().map(|&app_id| OwnedApp { app_id, kind: "game".into(), ..Default::default() }).collect(),
            ..Default::default()
        };
        let prior = prior_package.map(|ids| BTreeMap::from([(1, ids.to_vec())])).unwrap_or_default();
        let withdrawn = withdrawn_apps(&prior, &cache.packages, &[(1, 0)]);
        assert!(Gaps::from_cache(&cache, &[(1, 0)]).is_empty());
        let gaps = Gaps::for_refresh(&cache, &[(1, 0)], &previous.iter().copied().collect(), &withdrawn);
        // Deliberately present even for incomplete data: the receipt gate
        // must reject it without trusting the presence of a checkpoint.
        Self { apps: cache.apps.clone(), gaps, checkpoint: Some(Checkpoint(cache)), withdrawn }
    }

    pub(super) fn fixture_with_terminal(
        expected: &[AppId],
        resolved: &[AppId],
        denied_missing_token: &[AppId],
        inline_rejected: &[AppId],
        previous: &[AppId],
    ) -> Self {
        let mut terminal_rejections = TerminalRejections::default();
        for &id in denied_missing_token {
            terminal_rejections.insert_denied_missing_token(id);
        }
        for &id in inline_rejected {
            terminal_rejections.insert_inline_rejected(id);
        }
        let cache = Cache {
            owner: 17,
            change_number: 100,
            full_at: 100,
            packages: BTreeMap::from([(1, expected.to_vec())]),
            apps: resolved.iter().map(|&app_id| OwnedApp { app_id, kind: "game".into(), ..Default::default() }).collect(),
            terminal_rejections,
            ..Default::default()
        };
        let gaps = Gaps::for_refresh(&cache, &[(1, 0)], &previous.iter().copied().collect(), &HashSet::new());
        let checkpoint = gaps.is_empty().then_some(Checkpoint(cache));
        let apps = resolved.iter().map(|&app_id| OwnedApp { app_id, kind: "game".into(), ..Default::default() }).collect();
        Self { apps, gaps, checkpoint, withdrawn: HashSet::new() }
    }

    pub(super) fn fixture_full_persistable(
        owner: model::SteamId,
        language: &str,
        full_at: u64,
        change_number: u32,
        licenses: &[(u32, u64)],
        packages: BTreeMap<u32, Vec<AppId>>,
        resolved_apps: Vec<OwnedApp>,
        denied_missing_token: &[AppId],
        inline_rejected: &[AppId],
        previous: &[AppId],
    ) -> Self {
        let mut terminal_rejections = TerminalRejections::default();
        for &id in denied_missing_token {
            terminal_rejections.insert_denied_missing_token(id);
        }
        for &id in inline_rejected {
            terminal_rejections.insert_inline_rejected(id);
        }
        let cache = Cache {
            owner,
            parse_version: PARSE_VERSION,
            language: language.into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            full_at,
            change_number,
            packages,
            package_changes: BTreeMap::new(),
            apps: resolved_apps.clone(),
            app_meta: BTreeMap::new(),
            others: BTreeSet::new(),
            terminal_rejections,
            public_confirmation: None,
        };
        let gaps = Gaps::for_refresh(&cache, licenses, &previous.iter().copied().collect(), &HashSet::new());
        let checkpoint = (change_number != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
        Self { apps: resolved_apps, gaps, checkpoint, withdrawn: HashSet::new() }
    }

    pub(super) fn reload_cold_restart_from_disk(
        path: &std::path::Path,
        owner: model::SteamId,
        language: &str,
        now: u64,
        licenses: &[(u32, u64)],
        mut previous: HashSet<AppId>,
    ) -> Option<(Self, usize)> {
        let prior = load_prior_cache(path, owner)?;
        let previous_packages = prior.packages.clone();
        previous.extend(prior.apps.iter().map(|app| app.app_id));
        let mut cache = reusable_cache(Some(prior), language, now)?;
        let stale = stale_packages(&mut cache, licenses, &HashSet::new());
        if !stale.is_empty() {
            return None;
        }
        let refetch = prepare_incremental_app_fetch(&mut cache, &HashSet::new(), &previous);
        let withdrawn = withdrawn_apps(&previous_packages, &cache.packages, licenses);
        let gaps = Gaps::for_refresh(&cache, licenses, &previous, &withdrawn);
        let apps = cache.apps.clone();
        let checkpoint = (cache.change_number != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
        Some((Self { apps, gaps, checkpoint, withdrawn }, refetch.len()))
    }
}

pub(super) struct Checkpoint(Cache);

impl Checkpoint {
    /// Map only the actor's exact current eligible personal package set using
    /// this accepted complete account checkpoint. Never read a saved checkpoint
    /// here or grant an AppID from mixed family/package membership.
    pub(super) fn personal_license_apps(
        &self, owner: model::SteamId, eligible: &BTreeSet<u32>, resolved: &[OwnedApp],
    ) -> Option<BTreeSet<AppId>> {
        if owner == 0 || self.0.owner != owner || self.0.change_number == 0 { return None; }
        let resolved: BTreeSet<_> = resolved.iter().map(|a| a.app_id).collect();
        let checkpoint_apps: BTreeSet<_> = self.0.apps.iter().map(|a| a.app_id).collect();
        let mut apps = BTreeSet::new();
        for package in eligible {
            if self.0.terminal_rejections.contains_package(package) { continue; }
            let ids = self.0.packages.get(package)?;
            apps.extend(ids.iter().copied().filter(|id| *id != 0 && resolved.contains(id)
                && checkpoint_apps.contains(id)
                && !self.0.terminal_rejections.contains(id)
                && !self.0.terminal_rejections.has_public_stub(id)));
        }
        Some(apps)
    }

    #[cfg(test)]
    pub(super) fn persist_to(&self, path: &std::path::Path) -> std::io::Result<bool> {
        let bytes = serde_json::to_vec(&self.0).expect("serialize pics checkpoint");
        let owner = self.0.owner;
        write_checkpoint(path, &self.0, &bytes, || Some(owner))
    }

    pub(super) fn publish(self) {
        static WRITES: std::sync::Mutex<BTreeMap<model::SteamId, u64>> =
            std::sync::Mutex::new(BTreeMap::new());
        let owner = self.0.owner;
        let order = crate::offline::snapshot_number();
        tokio::task::spawn_blocking(move || {
            let Ok(bytes) = serde_json::to_vec(&self.0) else { return };
            let Ok(mut writes) = WRITES.lock() else { return };
            crate::offline::publish_in_order(&mut writes, owner, order, || {
                if crate::offline::is_ephemeral(owner) { return false; }
                match write_checkpoint(&cache_path(owner), &self.0, &bytes, || {
                    crate::offline::load_account(owner).map(|account| account.steam_id)
                }) {
                    Ok(true) => true,
                    Ok(false) => {
                        tracing::warn!("PICS checkpoint kept: owner or persisted watermark not verified");
                        false
                    }
                    Err(e) => {
                        tracing::warn!("PICS checkpoint could not be saved ({:?})", e.kind());
                        false
                    }
                }
            });
        });
    }
}

#[cfg(test)]
#[test]
fn w16_personal_license_checkpoint_maps_only_current_owner_eligible_positive_apps() {
    let apps: Vec<_> = [101, 102, 103, 104, 105].into_iter()
        .map(|app_id| OwnedApp { app_id, ..Default::default() }).collect();
    let mut cache = Cache {
        owner: 7, change_number: 1, apps: apps.clone(),
        packages: BTreeMap::from([(1, vec![101, 103, 104]), (2, vec![102]), (3, vec![105])]),
        ..Default::default()
    };
    cache.terminal_rejections.insert_denied_missing_token(103);
    cache.terminal_rejections.public_stub_observed.insert(104);
    cache.terminal_rejections.insert_denied_or_unknown_package(3);
    let checkpoint = Checkpoint(cache);
    let eligible = BTreeSet::from([1, 3]);
    assert_eq!(checkpoint.personal_license_apps(7, &eligible, &apps), Some(BTreeSet::from([101])));
    assert_eq!(checkpoint.personal_license_apps(8, &eligible, &apps), None);
    assert_eq!(checkpoint.personal_license_apps(7, &BTreeSet::from([1, 9]), &apps), None);
    assert_eq!(checkpoint.personal_license_apps(7, &eligible, &apps[1..]), Some(BTreeSet::new()));
}

#[derive(Deserialize)]
struct CheckpointWatermark {
    #[serde(default)]
    owner: model::SteamId,
    change_number: u32,
    full_at: u64,
}

// Recheck on disk under the publication lock, rather than trusting the
// snapshot read before a slow refresh. A legacy file without an owner is
// replaceable only with a verified account snapshot for this directory.
fn write_checkpoint(
    path: &std::path::Path, next: &Cache, bytes: &[u8],
    legacy_owner: impl FnOnce() -> Option<model::SteamId>,
) -> std::io::Result<bool> {
    if next.owner == 0 || next.change_number == 0 || next.full_at == 0 { return Ok(false); }
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            let text = std::fs::read_to_string(path)?;
            if !text.trim_start().starts_with('{') { return Ok(false); }
            let Ok(old) = serde_json::from_str::<CheckpointWatermark>(&text) else { return Ok(false); };
            let owner = if old.owner == 0 { legacy_owner() } else { Some(old.owner) };
            if owner != Some(next.owner) || old.change_number > next.change_number || old.full_at > next.full_at {
                return Ok(false);
            }
        }
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    crate::store::write_private(path, bytes)?;
    Ok(true)
}

fn cache_for_owner(owner: model::SteamId, cache: Cache) -> Option<Cache> {
    (owner != 0 && cache.owner == owner).then_some(cache)
}

/// Remove known revoked memberships even when another package is incomplete.
/// An unreturned still-licensed package remains uncertain, not revoked.
fn withdrawn_apps(
    prior: &BTreeMap<u32, Vec<AppId>>, observed: &BTreeMap<u32, Vec<AppId>>,
    licenses: &[(u32, u64)],
) -> HashSet<AppId> {
    let owned: HashSet<_> = licenses.iter().map(|(id, _)| *id).collect();
    let remaining: HashSet<_> = observed.values().flatten().copied().chain(
        prior.iter().filter(|(id, _)| owned.contains(*id) && !observed.contains_key(*id))
            .flat_map(|(_, ids)| ids.iter().copied())
    ).collect();
    prior.values().flatten().copied().filter(|id| !remaining.contains(id)).collect()
}

/// Maximum share of previously-visible apps that explicit server-side terminal
/// rejections (`denied_missing_token` / `inline_rejected`) may settle without
/// triggering the NO-WIPE guard.
///
/// Small libraries (where 5% <= 64) stay bounded by both the 5% ratio and the
/// 64-app floor; large libraries (e.g. 21k apps where Steam CM legitimately
/// denies 386 tokens) are governed by the `<= 5%` ratio (`visible > 0`) without
/// being hard-truncated at 64.
const SMALL_LIBRARY_TERMINAL_CAP: usize = 64;
const MAX_TERMINAL_PREVIOUS_PERCENT: usize = 5;

fn terminal_previous_within_no_wipe_bound(
    terminal_previous: usize,
    total_previous: usize,
    visible: usize,
) -> bool {
    if terminal_previous == 0 {
        return true;
    }
    if total_previous == 0 || visible == 0 || terminal_previous >= total_previous {
        return false;
    }
    let pct_cap = total_previous.saturating_mul(MAX_TERMINAL_PREVIOUS_PERCENT) / 100;
    let allowed = if total_previous <= SMALL_LIBRARY_TERMINAL_CAP * 100 / MAX_TERMINAL_PREVIOUS_PERCENT {
        pct_cap.min(SMALL_LIBRARY_TERMINAL_CAP)
    } else {
        pct_cap
    };
    terminal_previous <= allowed
}

#[derive(Default)]
pub(super) struct Gaps {
    packages: bool,
    apps: HashSet<AppId>,
    // An older visible app may be absent from even an apparently complete
    // sparse package reply. Without its verified prior membership there is
    // no proof that the user lost that app.
    unexplained_previous: HashSet<AppId>,
    // Explicit permanent server-side rejections tracked separately from
    // transient missing gaps so they remain visible in logs/tests without
    // preventing completion or checkpoint persistence.
    terminal_rejections: TerminalRejectionCounts,
    terminal_rejected_packages: usize,
    certified_empty: bool,
}

impl Gaps {
    fn from_cache(cache: &Cache, licenses: &[(u32, u64)]) -> Self {
        let known: HashSet<_> = cache.apps.iter().map(|a| a.app_id)
            .chain(cache.others.iter().copied())
            .chain(cache.terminal_rejections.denied_missing_token.iter().copied())
            .chain(cache.terminal_rejections.inline_rejected.iter().copied())
            .collect();
        let packages = licenses.iter().any(|(id, _)| {
            !cache.packages.contains_key(id) && !cache.terminal_rejections.contains_package(id)
        });
        let terminal_rejected_packages = licenses.iter().filter(|(id, _)| {
            !cache.packages.contains_key(id) && cache.terminal_rejections.contains_package(id)
        }).count();
        let apps: HashSet<_> = cache.packages.values().flatten().copied()
            .filter(|id| !known.contains(id)).collect();
        let terminal_rejections = cache.terminal_rejections.counts();
        let certified_empty = !packages && apps.is_empty() && cache.apps.is_empty()
            && cache.terminal_rejections.is_empty();
        Self {
            packages,
            apps,
            unexplained_previous: HashSet::new(),
            terminal_rejections,
            terminal_rejected_packages,
            certified_empty,
        }
    }

    fn for_refresh(
        cache: &Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
        withdrawn: &HashSet<AppId>,
    ) -> Self {
        let mut gaps = Self::from_cache(cache, licenses);
        let visible: HashSet<_> = cache.apps.iter().map(|a| a.app_id).collect();
        // The preview can be larger than pics.json (especially legacy
        // checkpoints without a verified owner). Do not equate an absent
        // app with a certified refund just because every returned package
        // and app-info row was accounted for.
        let mut unexplained = HashSet::new();
        let mut terminal_previous = HashSet::new();
        let mut public_stub_previous = HashSet::new();
        for &id in previous {
            if visible.contains(&id) || withdrawn.contains(&id) {
                continue;
            }
            if cache.blocks_previous_settlement(&id) {
                // Previously visible public stubs need independent current
                // confirmation before entering the unchanged NO-WIPE gate.
                public_stub_previous.insert(id);
                unexplained.insert(id);
                gaps.apps.insert(id);
            } else if cache.terminal_rejections.contains(&id) {
                terminal_previous.insert(id);
            } else {
                unexplained.insert(id);
            }
        }
        // NO-WIPE redline: allow explicit server-side terminal rejections to
        // settle a bounded share of previously visible apps ONLY when zero
        // transient package/app gaps remain, zero non-terminal unexplained
        // losses exist, the catalog still has visible apps, and the settled
        // share stays strictly within the NO-WIPE bound.
        let allow_terminal_previous = !terminal_previous.is_empty()
            && !gaps.packages
            && gaps.apps.is_empty()
            && unexplained.is_empty()
            && !visible.is_empty()
            && terminal_previous_within_no_wipe_bound(terminal_previous.len(), previous.len(), visible.len());
        if !allow_terminal_previous && !terminal_previous.is_empty() {
            public_stub_previous.extend(terminal_previous.iter().copied());
            for id in terminal_previous {
                unexplained.insert(id);
                gaps.apps.insert(id);
            }
        }
        gaps.terminal_rejections = cache.terminal_rejections.counts_excluding(&public_stub_previous);
        gaps.unexplained_previous = unexplained;
        gaps.certified_empty &= gaps.unexplained_previous.is_empty()
            && cache.terminal_rejections.is_empty();
        gaps
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.packages && self.apps.is_empty() && self.unexplained_previous.is_empty()
    }

    pub(super) fn certified_empty(&self) -> bool { self.certified_empty }

    pub(super) fn has_package_gaps(&self) -> bool { self.packages }

    pub(super) fn terminal_rejections(&self) -> TerminalRejectionCounts {
        self.terminal_rejections
    }

    pub(super) fn terminal_rejected_packages(&self) -> usize {
        self.terminal_rejected_packages
    }

    pub(super) fn transient_missing_apps(&self) -> usize {
        self.apps.len()
    }

    pub(super) fn preserves(&self, previous: &[OwnedApp], fresh: &[OwnedApp]) -> bool {
        let visible: HashSet<_> = fresh.iter().map(|a| a.app_id).collect();
        previous.iter().all(|a| visible.contains(&a.app_id)
            || (!self.packages && !self.apps.contains(&a.app_id) && !self.unexplained_previous.contains(&a.app_id)))
    }
}

// Older clients cached a missing reply as either a non-game or an
// empty package. Replay only that uncertain subset once. Keep the
// platform-specific entries and the PICS change number for incrementals.
fn compatible_cache(mut cache: Cache) -> Option<Cache> {
    if [PREVIOUS_PARSE_VERSION, PREVIOUS_PARSE_VERSION + 2, PREVIOUS_PARSE_VERSION + 4,
        PREVIOUS_PARSE_VERSION + 6, PREVIOUS_PARSE_VERSION + 8, PREVIOUS_PARSE_VERSION + 10,
        PREVIOUS_PARSE_VERSION + 12, PREVIOUS_PARSE_VERSION + 14]
        .contains(&cache.parse_version) {
        // Reuse known packages, but refresh older app-info projections (such
        // as single-language artwork) once for this account.
        cache.apps.clear();
        cache.app_meta.clear();
        cache.others.clear();
        cache.terminal_rejections = TerminalRejections {
            public_stub_observed: cache.terminal_rejections.public_stub_provenance(),
            ..Default::default()
        };
        cache.packages.retain(|_, ids| !ids.is_empty());
        cache.package_changes.retain(|id, _| cache.packages.contains_key(id));
        cache.parse_version = PARSE_VERSION;
    }
    matches!(
        cache.parse_version,
        PARSE_VERSION | PRE_STEAMOS_PROJECTION_VERSION | PRE_BETA_MANIFEST_VERSION | PRE_DLC_PARENT_VERSION
    )
    .then_some(cache)
}

// The previous versions can contain projections written before SteamOS was
// read, before its category was validated before narrowing, or before zero
// beta-branch manifests / non-"1" pwdrequired flags were preserved. Those rows
// cannot be recovered from their cached projection alone.
// Keep memberships, other classifications and the watermark. Re-read the
// affected app bodies once; an incomplete result still cannot publish a new
// checkpoint over the saved library. For the prior parser only projected
// parents may contain a narrowed or ambiguous ID.
fn take_legacy_app_projections(cache: &mut Cache) -> HashSet<AppId> {
    let parent_only = cache.parse_version == PRE_DLC_PARENT_VERSION;
    if !parent_only && !matches!(cache.parse_version, PRE_STEAMOS_PROJECTION_VERSION | PRE_BETA_MANIFEST_VERSION) {
        return HashSet::new();
    }
    cache.parse_version = PARSE_VERSION;
    cache.apps.iter().filter(|app| !parent_only || app.parent.is_some())
        .map(|app| app.app_id).collect()
}

fn cache_path(steam_id: model::SteamId) -> std::path::PathBuf {
    crate::offline::dir(steam_id).join("pics.json")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Use an explicit Steam UI preference before Aurora's current client locale.
pub(super) fn artwork_language() -> &'static str {
    crate::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name())
}

fn load_prior_cache(path: &std::path::Path, steam_id: model::SteamId) -> Option<Cache> {
    if crate::offline::is_ephemeral(steam_id) {
        return None;
    }
    crate::offline::read(path).and_then(|c| cache_for_owner(steam_id, c))
}

/// Cache eligible for Phase A `meta_data_only=true` sweep or incremental reuse:
/// gated strictly on `language` + `PARSE_VERSION` (decoupled from `CARGO_PKG_VERSION`).
fn sweepable_cache(prior: Option<Cache>, language: &str) -> Option<Cache> {
    prior
        .filter(|c: &Cache| c.matches_language(language))
        .and_then(compatible_cache)
}

fn is_incremental_window(cache: &Cache, now: u64) -> bool {
    cache.change_number != 0 && now.saturating_sub(cache.full_at) < FULL_EVERY
}

#[cfg(test)]
fn reusable_cache(prior: Option<Cache>, language: &str, now: u64) -> Option<Cache> {
    sweepable_cache(prior, language).filter(|c| is_incremental_window(c, now))
}

// Only positively resolved memberships of packages in this exact accepted
// license list. Every element in `licenses` already passed `session.rs`
// (`eresult == OK && licenses.iter().all(|l| l.package_id.is_some())`), so
// `id == 0` is an explicit Steam Comp Sub (SubID 0) from CM, never a missing
// protobuf field. Still require positive PICS decoding (`cache.packages.get`)
// and nonzero AppIDs (`*id != 0`). An unknown/denied/missing package is *not*
// negative evidence for any app or DLC, even when a catalog gap classifier
// treats it terminal.
fn manual_membership(cache:&Cache,licenses:&[(u32,u64)]) -> (HashSet<AppId>,bool) {
    let owned=licenses.iter()
        .filter_map(|(id,_)|cache.packages.get(id)).flatten().copied()
        .filter(|id|*id!=0).collect();
    let complete=licenses.iter().all(|(id,_)|cache.packages.contains_key(id));
    (owned,complete)
}

fn deliver_manual_membership(cache:&Cache,licenses:&[(u32,u64)],callback:&(impl Fn(HashSet<AppId>,bool)+Sync)) {
    let (owned,complete)=manual_membership(cache,licenses);
    callback(owned,complete);
}

/// The library for these licenses. With a saved library, only the packages
/// and apps that changed since are fetched (falling back to a 2-phase
/// `meta_data_only=true` sweep when a valid local cache exists, or a full
/// refresh on a brand-new cache).
pub(super) async fn resolve(
    conn: &Connection, licenses: &[(u32, u64)], created: &[(u32, u32)],
    steam_id: model::SteamId, mut previous: HashSet<AppId>,
    before_retry: impl FnOnce(HashSet<AppId>),
    manual_membership_ready: impl Fn(HashSet<AppId>,bool)+Send+Sync,
) -> Result<Catalog> {
    let started = std::time::Instant::now();
    let language = artwork_language();
    let now = unix_now();
    let prior = load_prior_cache(&cache_path(steam_id), steam_id);
    let previous_packages = prior.as_ref().map(|c| c.packages.clone()).unwrap_or_default();
    let prior_public_stubs = prior.as_ref()
        .map(|c| c.terminal_rejections.public_stub_provenance()).unwrap_or_default();
    if let Some(c) = &prior {
        previous.extend(c.apps.iter().map(|app| app.app_id));
    }
    let authenticated = steam_id != 0 && conn.steam_id() == steam_id
        && conn.is_logged_on() && !conn.is_closed();
    let mut base_cache = sweepable_cache(prior, language);
    if let Some(cache) = &mut base_cache {
        cache.public_confirmation = authenticated.then(|| PublicConfirmation::new(&prior_public_stubs));
    }
    let can_incremental = base_cache.as_ref().is_some_and(|c| is_incremental_window(c, now));
    let since = if can_incremental { base_cache.as_ref().map_or(0, |c| c.change_number) } else { 0 };
    let changes = changes_since(conn, since).await;
    let mut current = changes.as_ref().map(|c| c.current_change_number()).unwrap_or(0);
    let (cache, how) = match (base_cache, changes) {
        (Some(c), Ok(ch)) if can_incremental && incremental_from(&ch, c.change_number) => {
            let (c, fetched) = update(conn, licenses, c, &ch, language, &previous, &manual_membership_ready).await?;
            (c, format!("{fetched} changed (change {})", ch.current_change_number()))
        }
        (Some(c), _) if !c.apps.is_empty() && !c.app_meta.is_empty() => {
            let (c, dirty_apps, kept_apps) = full_with_metadata_sweep(conn, licenses, c, language, &previous, &manual_membership_ready).await?;
            (c, format!("meta_data_only sweep ({dirty_apps} dirty, {kept_apps} unchanged)"))
        }
        _ => (full(conn, licenses, language, &previous, prior_public_stubs, authenticated, &manual_membership_ready).await?, "full refresh".to_string()),
    };
    let mut cache = cache;
    let withdrawn_before_retry = withdrawn_apps(&previous_packages, &cache.packages, licenses);
    let pre_retry_gaps = Gaps::for_refresh(&cache, licenses, &previous, &withdrawn_before_retry);
    if pre_retry_gaps.packages || !pre_retry_gaps.apps.is_empty() {
        // Do not defer an already proven withdrawal while the retry is on
        // the wire. This update carries no new apps or checkpoint.
        before_retry(withdrawn_before_retry);
        // If NO-WIPE refused a large terminal-rejected subset of `previous`,
        // clear those IDs from `terminal_rejections` so adaptive retry gives
        // Steam CM another chance to resolve them cleanly.
        // Retaining only current terminal rows must not discard the stronger
        // public-body provenance. It also applies while a retry is in flight.
        cache.terminal_rejections.retain(|id| !pre_retry_gaps.apps.contains(id));
        let terminal = pre_retry_gaps.terminal_rejections();
        tracing::info!(
            missing_packages = pre_retry_gaps.packages,
            missing_apps = pre_retry_gaps.apps.len(),
            terminal_denied_missing_token = terminal.denied_missing_token,
            terminal_inline_rejected = terminal.inline_rejected,
            terminal_denied_or_unknown_packages = pre_retry_gaps.terminal_rejected_packages(),
            "PICS catalog has gaps; retrying unresolved rows in adaptive waves"
        );
        let retry = retry_catalog_gaps_adaptive_detailed(
            &mut cache, licenses, &previous, Duration::from_millis(250),
            || conn.is_closed(),
            |missing| async move { package_apps_detailed(conn, &missing).await },
            |missing| async move { catalog_app_info_counted(conn, &missing, language).await },
        );
        let retry_budget = catalog_budget(pre_retry_gaps.apps.len(), 30, 300);
        match tokio::time::timeout(retry_budget, retry).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::warn!("PICS gap retry failed"),
            Err(_) => tracing::warn!("PICS gap retry deadline elapsed"),
        }
    }
    // Retry can resolve previously missing package memberships. This separate
    // receipt never certifies the overall catalog or a cache checkpoint.
    deliver_manual_membership(&cache,licenses,&manual_membership_ready);
    // If the initial changes_since probe failed transiently, query once more
    // so a completed full refresh can still persist a valid watermark.
    if current == 0 && !conn.is_closed() {
        if let Ok(ch) = changes_since(conn, 0).await {
            current = ch.current_change_number();
        }
    }
    // Evidence belongs to this live authenticated connection only.
    if conn.steam_id() != steam_id || !conn.is_logged_on() || conn.is_closed() {
        cache.public_confirmation = None;
    }
    cache.owner = steam_id;
    cache.change_number = current;
    cache.parse_version = PARSE_VERSION;
    cache.language = language.into();
    cache.app_version = env!("CARGO_PKG_VERSION").to_string();
    let mut apps = cache.apps.clone();
    let added = first_acquisition(&cache.packages, created);
    for app in &mut apps {
        app.library_sort.acquired = added.get(&app.app_id).copied();
    }
    let withdrawn = withdrawn_apps(&previous_packages, &cache.packages, licenses);
    cache.terminal_rejections.clear_withdrawn_public_stubs(&withdrawn);
    let gaps = Gaps::for_refresh(&cache, licenses, &previous, &withdrawn);
    let terminal = gaps.terminal_rejections();
    if !gaps.unexplained_previous.is_empty() {
        tracing::warn!(
            unexplained_previous = gaps.unexplained_previous.len(),
            missing_packages = gaps.packages,
            missing_apps = gaps.apps.len(),
            terminal_denied_missing_token = terminal.denied_missing_token,
            terminal_inline_rejected = terminal.inline_rejected,
            terminal_denied_or_unknown_packages = gaps.terminal_rejected_packages(),
            "PICS refresh does not account for the previous visible library"
        );
    }
    if terminal.total() > 0 || gaps.terminal_rejected_packages() > 0 {
        tracing::info!(
            terminal_denied_missing_token = terminal.denied_missing_token,
            terminal_inline_rejected = terminal.inline_rejected,
            terminal_denied_or_unknown_packages = gaps.terminal_rejected_packages(),
            transient_missing_apps = gaps.apps.len(),
            complete = gaps.is_empty(),
            "PICS refresh recorded explicit server-side terminal rejections"
        );
    }
    // Ending the packet stream is not proof of per-ID coverage. Let only
    // the session that accepts this generation publish a complete checkpoint.
    let checkpoint = (current != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
    apps.sort_by_key(|a| a.name.to_lowercase());
    tracing::info!(
        terminal_denied_missing_token = terminal.denied_missing_token,
        terminal_inline_rejected = terminal.inline_rejected,
        terminal_denied_or_unknown_packages = gaps.terminal_rejected_packages(),
        transient_missing_apps = gaps.apps.len(),
        "library: {} apps in {:.1} s ({how}), complete={}",
        apps.len(), started.elapsed().as_secs_f32(), gaps.is_empty()
    );
    Ok(Catalog { apps, gaps, checkpoint, withdrawn })
}

// Only an incremental for this exact nonzero base may reuse cached rows.
fn incremental_from(reply: &CMsgClientPicsChangesSinceResponse, since: u32) -> bool {
    since != 0 && reply.since_change_number == Some(since) && reply.current_change_number() >= since
        && !(reply.force_full_update() || reply.force_full_app_update() || reply.force_full_package_update())
}

async fn changes_since(conn: &Connection, since: u32) -> Result<CMsgClientPicsChangesSinceResponse> {
    let req = CMsgClientPicsChangesSinceRequest { since_change_number: Some(since), send_app_info_changes: Some(true), send_package_info_changes: Some(true), ..Default::default() };
    pics_single_reply(conn, emsg::CLIENT_PICS_CHANGES_SINCE_REQUEST,
        emsg::CLIENT_PICS_CHANGES_SINCE_RESPONSE, &req).await
}

/// Everything, from scratch.
async fn full(conn: &Connection, licenses: &[(u32, u64)], language: &str, previous: &HashSet<AppId>,
    prior_public_stubs: BTreeSet<AppId>, authenticated: bool,
    membership:&(impl Fn(HashSet<AppId>,bool)+Sync)) -> Result<Cache> {
    let pkg_reply = package_apps_detailed(conn, licenses).await?;
    let ids: BTreeSet<AppId> = pkg_reply.packages.values().flatten().copied().collect();
    tracing::info!(
        licenses = licenses.len(),
        app_ids = ids.len(),
        denied_or_unknown_packages = pkg_reply.denied_or_unknown.len(),
        "PICS full refresh package inventory"
    );
    let mut cache = Cache {
        full_at: unix_now(),
        public_confirmation: authenticated.then(|| PublicConfirmation::new(&prior_public_stubs)),
        terminal_rejections: TerminalRejections {
            public_stub_observed: prior_public_stubs,
            ..Default::default()
        },
        ..Default::default()
    };
    record_packages_detailed(&mut cache, licenses, pkg_reply);
    deliver_manual_membership(&cache,licenses,membership);
    fetch_apps(conn, &mut cache, ids.into_iter().collect(), language, previous).await?;
    Ok(cache)
}

const META_SWEEP_PACKAGE_BATCH: usize = 3000;
const META_SWEEP_APP_BATCH: usize = 2500;
const META_SWEEP_PARALLEL: usize = 2;

#[derive(Debug, Default)]
struct AppMetadataSweep {
    observed: HashMap<AppId, (u32, [u8; 20])>,
    missing_token_count: usize,
    unknown_count: usize,
}

fn diff_package_metadata_sweep(
    cache: &mut Cache,
    licenses: &[(u32, u64)],
    batches: Vec<(HashSet<u32>, Vec<CMsgClientPicsProductInfoResponse>)>,
) -> Vec<(u32, u64)> {
    let owned: HashSet<u32> = licenses.iter().map(|(id, _)| *id).collect();
    cache.packages.retain(|p, _| owned.contains(p));
    cache.package_changes.retain(|p, _| owned.contains(p));
    cache.terminal_rejections.retain_packages(|p| owned.contains(p));

    let mut observed: HashMap<u32, u32> = HashMap::new();
    let mut conflicts = HashSet::new();
    for (expected, replies) in batches {
        for resp in replies {
            for pkg in resp.packages {
                let Some(id) = pkg.packageid else { continue };
                if !expected.contains(&id) || pkg.missing_token() || conflicts.contains(&id) {
                    continue;
                }
                let cn = pkg.change_number();
                if cn == 0 {
                    continue;
                }
                if observed.get(&id).is_some_and(|&prior| prior != cn) {
                    observed.remove(&id);
                    conflicts.insert(id);
                } else {
                    observed.insert(id, cn);
                }
            }
        }
    }

    licenses
        .iter()
        .copied()
        .filter(|(pkg_id, _)| {
            let unchanged = cache.packages.contains_key(pkg_id)
                && cache.package_changes.get(pkg_id).is_some_and(|&local| observed.get(pkg_id) == Some(&local));
            !unchanged
        })
        .collect()
}

fn collect_app_metadata_sweep(
    batches: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
) -> AppMetadataSweep {
    let mut sweep = AppMetadataSweep::default();
    let mut conflicts = HashSet::new();
    for (expected, replies) in batches {
        for resp in replies {
            sweep.unknown_count += resp.unknown_appids.iter().filter(|id| expected.contains(id)).count();
            for app in resp.apps {
                let id = app.appid();
                if !expected.contains(&id) || conflicts.contains(&id) {
                    continue;
                }
                if app.missing_token() {
                    sweep.missing_token_count += 1;
                    continue;
                }
                let cn = app.change_number();
                let Some(sha_vec) = app.sha else { continue };
                let Ok(sha) = <[u8; 20]>::try_from(sha_vec.as_slice()) else { continue };
                if cn == 0 {
                    continue;
                }
                let entry = (cn, sha);
                if sweep.observed.get(&id).is_some_and(|prior| *prior != entry) {
                    sweep.observed.remove(&id);
                    conflicts.insert(id);
                } else {
                    sweep.observed.insert(id, entry);
                }
            }
        }
    }
    sweep
}

/// Apply a Phase A `meta_data_only=true` app sweep against `cache` WITHOUT
/// wiping unchanged apps. Returns `(dirty_to_fetch, kept_unchanged_apps)`.
fn apply_app_metadata_sweep(
    cache: &mut Cache,
    sweep: &AppMetadataSweep,
    previous: &HashSet<AppId>,
) -> (Vec<AppId>, usize) {
    // Never treat a cached negative as conclusive for a previously visible app.
    cache.others.retain(|id| !previous.contains(id));
    cache.terminal_rejections.retain(|id| !previous.contains(id));

    let legacy_projections = take_legacy_app_projections(cache);
    let all_ids: BTreeSet<AppId> = cache.packages.values().flatten().copied().collect();
    let cached_visible: HashSet<AppId> = cache.apps.iter().map(|a| a.app_id).collect();
    let mut dirty = Vec::new();
    for &id in &all_ids {
        let covered = cached_visible.contains(&id) || cache.others.contains(&id);
        let unchanged = covered && !legacy_projections.contains(&id)
            && cache.app_meta.get(&id).is_some_and(|local| sweep.observed.get(&id) == Some(local));
        if !unchanged {
            dirty.push(id);
        }
    }
    let dirty_set: HashSet<AppId> = dirty.iter().copied().collect();
    cache.apps.retain(|a| all_ids.contains(&a.app_id) && !dirty_set.contains(&a.app_id));
    cache.others.retain(|id| all_ids.contains(id) && !dirty_set.contains(id));
    cache.app_meta.retain(|id, _| all_ids.contains(id) && !dirty_set.contains(id));
    cache.terminal_rejections.retain(|id| all_ids.contains(id) && !dirty_set.contains(id));
    let kept_apps = cache.apps.len();
    (dirty, kept_apps)
}

async fn sweep_packages_metadata(
    conn: &Connection,
    licenses: &[(u32, u64)],
) -> Vec<(HashSet<u32>, Vec<CMsgClientPicsProductInfoResponse>)> {
    use futures_util::stream::{self, StreamExt};
    if licenses.is_empty() {
        return Vec::new();
    }
    let chunks: Vec<Vec<(u32, u64)>> = licenses.chunks(META_SWEEP_PACKAGE_BATCH).map(|c| c.to_vec()).collect();
    stream::iter(chunks.into_iter().map(|chunk| {
        let conn = conn.clone();
        async move {
            let expected: HashSet<u32> = chunk.iter().map(|(id, _)| *id).collect();
            let req = CMsgClientPicsProductInfoRequest {
                packages: chunk
                    .iter()
                    .map(|&(id, token)| c_msg_client_pics_product_info_request::PackageInfo {
                        packageid: Some(id),
                        access_token: Some(token),
                    })
                    .collect(),
                meta_data_only: Some(true),
                ..Default::default()
            };
            match tokio::time::timeout(Duration::from_secs(30), product_info(&conn, &req)).await {
                Ok(Ok(replies)) => Some((expected, replies)),
                _ => None,
            }
        }
    }))
    .buffer_unordered(META_SWEEP_PARALLEL)
    .filter_map(|opt| async move { opt })
    .collect()
    .await
}

async fn sweep_apps_metadata(
    conn: &Connection,
    ids: &[AppId],
) -> Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)> {
    use futures_util::stream::{self, StreamExt};
    if ids.is_empty() {
        return Vec::new();
    }
    let make_req = |slice: &[AppId]| CMsgClientPicsProductInfoRequest {
        apps: slice
            .iter()
            .map(|&id| c_msg_client_pics_product_info_request::AppInfo {
                appid: Some(id),
                access_token: None,
                only_public_obsolete: None,
            })
            .collect(),
        meta_data_only: Some(true),
        ..Default::default()
    };
    let chunks: Vec<Vec<AppId>> = ids.chunks(META_SWEEP_APP_BATCH).map(|c| c.to_vec()).collect();
    let results: Vec<Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>> =
        stream::iter(chunks.into_iter().map(|chunk| {
            let conn = conn.clone();
            async move {
                let expected: HashSet<AppId> = chunk.iter().copied().collect();
                match tokio::time::timeout(Duration::from_secs(30), product_info(&conn, &make_req(&chunk))).await {
                    Ok(Ok(replies)) => vec![(expected, replies)],
                    _ if chunk.len() <= 1 || conn.is_closed() => Vec::new(),
                    _ => {
                        let mid = chunk.len() / 2;
                        let mut partial = Vec::new();
                        for half in [&chunk[..mid], &chunk[mid..]] {
                            let half_expected: HashSet<AppId> = half.iter().copied().collect();
                            if let Ok(Ok(replies)) =
                                tokio::time::timeout(Duration::from_secs(30), product_info(&conn, &make_req(half))).await
                            {
                                partial.push((half_expected, replies));
                            }
                        }
                        partial
                    }
                }
            }
        }))
        .buffer_unordered(META_SWEEP_PARALLEL)
        .collect()
        .await;
    results.into_iter().flatten().collect()
}

/// Official 2-phase full refresh when a valid local cache exists:
/// Phase A sweeps `meta_data_only=true` in large batches without wiping
/// `cache.apps`, then Phase B fetches tokens + full/HTTP VDF only for
/// dirty or missing packages/apps.
async fn full_with_metadata_sweep(
    conn: &Connection,
    licenses: &[(u32, u64)],
    mut cache: Cache,
    language: &str,
    previous: &HashSet<AppId>,
    membership:&(impl Fn(HashSet<AppId>,bool)+Sync),
) -> Result<(Cache, usize, usize)> {
    let sweep_started = std::time::Instant::now();
    // Phase A1: sweep owned packages that have cached change_numbers.
    let pkg_sweep_candidates: Vec<(u32, u64)> = licenses
        .iter()
        .copied()
        .filter(|(id, _)| cache.packages.contains_key(id) && cache.package_changes.contains_key(id))
        .collect();
    let pkg_sweep_replies = sweep_packages_metadata(conn, &pkg_sweep_candidates).await;
    let dirty_packages = diff_package_metadata_sweep(&mut cache, licenses, pkg_sweep_replies);
    if !dirty_packages.is_empty() {
        let fresh = package_apps_detailed(conn, &dirty_packages).await?;
        record_packages_detailed(&mut cache, &dirty_packages, fresh);
    }

    deliver_manual_membership(&cache,licenses,membership);
    // Phase A2: sweep all owned apps with `meta_data_only=true` without wiping `cache.apps`.
    let all_ids: Vec<AppId> = cache.packages.values().flatten().copied().collect::<BTreeSet<_>>().into_iter().collect();
    let app_sweep_replies = sweep_apps_metadata(conn, &all_ids).await;
    let sweep = collect_app_metadata_sweep(app_sweep_replies);
    let (dirty_apps, kept_apps) = apply_app_metadata_sweep(&mut cache, &sweep, previous);
    let dirty_count = dirty_apps.len();
    tracing::info!(
        licenses = licenses.len(),
        dirty_packages = dirty_packages.len(),
        total_apps = all_ids.len(),
        dirty_apps = dirty_count,
        kept_apps,
        sweep_missing_token = sweep.missing_token_count,
        sweep_secs = sweep_started.elapsed().as_secs_f32(),
        "PICS Phase A meta_data_only=true sweep finished"
    );

    // Phase B: fetch tokens + full/HTTP VDF only for dirty/missing apps.
    if !dirty_apps.is_empty() {
        fetch_apps(conn, &mut cache, dirty_apps, language, previous).await?;
    }
    cache.full_at = unix_now();
    Ok((cache, dirty_count, kept_apps))
}

fn prepare_incremental_app_fetch(
    cache: &mut Cache,
    changed_apps: &HashSet<AppId>,
    previous: &HashSet<AppId>,
) -> Vec<AppId> {
    // Never treat a cached negative as conclusive for a previously visible app.
    cache.others.retain(|id| !previous.contains(id));
    cache.terminal_rejections.retain(|id| !previous.contains(id));
    apps_to_fetch(cache, changed_apps)
}

/// Only what changed: new or changed packages, then new or changed apps.
async fn update(conn: &Connection, licenses: &[(u32, u64)], mut cache: Cache, ch: &CMsgClientPicsChangesSinceResponse, language: &str, previous: &HashSet<AppId>,
    membership:&(impl Fn(HashSet<AppId>,bool)+Sync)) -> Result<(Cache, usize)> {
    let changed_packages: HashSet<u32> = ch.package_changes.iter().map(|p| p.packageid()).collect();
    let stale = stale_packages(&mut cache, licenses, &changed_packages);
    if !stale.is_empty() {
        let fresh = package_apps_detailed(conn, &stale).await?;
        record_packages_detailed(&mut cache, &stale, fresh);
    }
    deliver_manual_membership(&cache,licenses,membership);
    let changed_apps: HashSet<AppId> = ch.app_changes.iter().map(|a| a.appid()).collect();
    let fetch = prepare_incremental_app_fetch(&mut cache, &changed_apps, previous);
    let n = fetch.len();
    if n > 0 {
        fetch_apps(conn, &mut cache, fetch, language, previous).await?;
    }
    Ok((cache, n))
}

/// Forget packages no longer owned; the owned ones that are new or changed.
fn stale_packages(cache: &mut Cache, licenses: &[(u32, u64)], changed: &HashSet<u32>) -> Vec<(u32, u64)> {
    let owned: HashSet<u32> = licenses.iter().map(|l| l.0).collect();
    cache.packages.retain(|p, _| owned.contains(p));
    cache.package_changes.retain(|p, _| owned.contains(p));
    cache.terminal_rejections.retain_packages(|p| owned.contains(p) && !changed.contains(p));
    licenses
        .iter()
        .copied()
        .filter(|(p, _)| {
            (!cache.packages.contains_key(p) && !cache.terminal_rejections.contains_package(p))
                || changed.contains(p)
        })
        .collect()
}

/// Forget apps no longer owned and changed ones; the apps to fetch (new or changed).
fn apps_to_fetch(cache: &mut Cache, changed: &HashSet<AppId>) -> Vec<AppId> {
    let legacy_projections = take_legacy_app_projections(cache);
    let ids: BTreeSet<AppId> = cache.packages.values().flatten().copied().collect();
    let known: HashSet<AppId> = cache.apps.iter().map(|a| a.app_id)
        .chain(cache.others.iter().copied())
        .chain(cache.terminal_rejections.denied_missing_token.iter().copied())
        .chain(cache.terminal_rejections.inline_rejected.iter().copied())
        .collect();
    let fetch: Vec<AppId> = ids.iter().copied()
        .filter(|id| !known.contains(id) || changed.contains(id) || legacy_projections.contains(id))
        .collect();
    let refetch: HashSet<AppId> = fetch.iter().copied().collect();
    cache.apps.retain(|a| ids.contains(&a.app_id) && !refetch.contains(&a.app_id));
    cache.others.retain(|id| ids.contains(id) && !refetch.contains(id));
    cache.app_meta.retain(|id, _| ids.contains(id) && !refetch.contains(id));
    cache.terminal_rejections.retain(|id| ids.contains(id) && !refetch.contains(id));
    fetch
}

// Only a positive non-library classification or an explicit unknown id
// can enter the negative cache. Failed downloads and malformed metadata
// must remain eligible for the very next incremental refresh.
fn record_apps(cache: &mut Cache, apps: Vec<OwnedApp>, unknown: BTreeSet<AppId>) {
    for &id in &unknown {
        cache.terminal_rejections.remove(&id);
    }
    cache.others.extend(unknown);
    if apps.is_empty() { return; }
    let mut positions: HashMap<AppId, usize> = cache.apps.iter().enumerate()
        .map(|(idx, app)| (app.app_id, idx)).collect();
    for a in apps {
        if LIBRARY_TYPES.contains(&a.kind.as_str()) {
            cache.others.remove(&a.app_id);
            cache.terminal_rejections.remove_for_positive(&a.app_id);
            if let Some(&idx) = positions.get(&a.app_id) {
                cache.apps[idx] = a;
            } else {
                positions.insert(a.app_id, cache.apps.len());
                cache.apps.push(a);
            }
        } else if !a.kind.trim().is_empty() {
            cache.terminal_rejections.remove(&a.app_id);
            cache.others.insert(a.app_id);
        }
    }
}

#[derive(Default)]
struct PackageAppsReply {
    packages: BTreeMap<u32, Vec<AppId>>,
    package_changes: BTreeMap<u32, u32>,
    denied_or_unknown: BTreeSet<u32>,
}

fn record_packages_detailed(cache: &mut Cache, stale: &[(u32, u64)], fresh: PackageAppsReply) {
    // Missing is different from an explicit, successfully decoded empty package
    // or a CM-confirmed unknown/denied package.
    for (id, _) in stale {
        if let Some(ids) = fresh.packages.get(id) {
            cache.packages.insert(*id, ids.clone());
            cache.terminal_rejections.remove_package(id);
            if let Some(&cn) = fresh.package_changes.get(id) {
                cache.package_changes.insert(*id, cn);
            }
        } else if fresh.denied_or_unknown.contains(id) {
            cache.packages.remove(id);
            cache.package_changes.remove(id);
            cache.terminal_rejections.insert_denied_or_unknown_package(*id);
        } else {
            cache.packages.remove(id);
            cache.package_changes.remove(id);
            cache.terminal_rejections.remove_package(id);
        }
    }
}

#[cfg(test)]
fn record_packages(cache: &mut Cache, stale: &[(u32, u64)], fresh: BTreeMap<u32, Vec<AppId>>) {
    record_packages_detailed(
        cache,
        stale,
        PackageAppsReply {
            packages: fresh,
            ..Default::default()
        },
    );
}

#[cfg(test)]
fn record_catalog_apps(
    cache: &mut Cache, apps: Vec<OwnedApp>, unknown: BTreeSet<AppId>,
    previous: &HashSet<AppId>,
) {
    record_catalog_apps_with_terminal(cache, apps, unknown, TerminalRejections::default(), previous);
}

fn record_catalog_apps_with_meta(
    cache: &mut Cache,
    mut apps: Vec<OwnedApp>,
    mut unknown: BTreeSet<AppId>,
    mut terminal: TerminalRejections,
    meta: BTreeMap<AppId, (u32, [u8; 20])>,
    previous: &HashSet<AppId>,
) {
    // Neither an unknown marker nor a non-library projection is evidence
    // that a previously visible licensed app was withdrawn. Leave the ID
    // unresolved until a usable row or verified membership removal.
    unknown.retain(|id| !previous.contains(id));
    apps.retain(|a| !previous.contains(&a.app_id) || LIBRARY_TYPES.contains(&a.kind.as_str()));
    let positive: HashSet<_> = apps.iter().filter(|a| LIBRARY_TYPES.contains(&a.kind.as_str()))
        .map(|a| a.app_id).collect();
    record_apps(cache, apps, unknown);
    let covered: HashSet<AppId> = cache.apps.iter().map(|a| a.app_id)
        .chain(cache.others.iter().copied()).collect();
    for (id, entry) in meta {
        if covered.contains(&id) {
            cache.app_meta.insert(id, entry);
        }
    }
    if !terminal.is_serializable_empty() {
        terminal.retain(|id| !covered.contains(id));
        // Discard evidence for a fresh usable positive, not for an unknown
        // or rejected previous app (or a previously certified nonlibrary row).
        terminal.public_stub_observed.retain(|id| !positive.contains(id));
        cache.terminal_rejections.extend(&terminal);
    }
}

#[cfg(test)]
fn record_catalog_apps_with_terminal(
    cache: &mut Cache, apps: Vec<OwnedApp>, unknown: BTreeSet<AppId>,
    terminal: TerminalRejections, previous: &HashSet<AppId>,
) {
    record_catalog_apps_with_meta(cache, apps, unknown, terminal, BTreeMap::new(), previous);
}

// The cache is still private to this refresh. Only unresolved memberships
// and metadata are requested; no preview record supplies a missing answer.
#[cfg(test)]
async fn retry_catalog_gaps<F, Fut>(
    cache: &mut Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
    packages: impl AsyncFnOnce(&[(u32, u64)]) -> Result<BTreeMap<u32, Vec<AppId>>>,
    apps: F,
) -> Result<()>
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(Vec<OwnedApp>, BTreeSet<AppId>)>> + Send,
{
    let missing: Vec<_> = licenses.iter().copied()
        .filter(|(id, _)| !cache.packages.contains_key(id) && !cache.terminal_rejections.contains_package(id))
        .collect();
    if !missing.is_empty() {
        let fresh = packages(&missing).await?;
        record_packages(cache, &missing, fresh);
    }
    let missing = apps_to_fetch(cache, &HashSet::new());
    fetch_catalog_batches(cache, &missing, previous, apps).await;
    Ok(())
}

// Step down batch size and concurrency across bounded retry waves so CM
// throttling or large multi-packet responses recover without spinning on
// permanently unresolvable gaps.
const RETRY_WAVES: &[(usize, usize)] = &[
    (100, 2),
    (50, 2),
    (25, 1),
    (25, 1),
    (25, 1),
    (25, 1),
];

#[cfg(test)]
async fn retry_catalog_gaps_adaptive<P, PFut, F, Fut>(
    cache: &mut Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
    pause: Duration, disconnected: impl Fn() -> bool, packages: P, apps: F,
) -> Result<()>
where
    P: Fn(Vec<(u32, u64)>) -> PFut + Send + Sync,
    PFut: std::future::Future<Output = Result<BTreeMap<u32, Vec<AppId>>>> + Send,
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<CatalogBatchReply>> + Send,
{
    retry_catalog_gaps_adaptive_detailed(
        cache, licenses, previous, pause, disconnected,
        |missing| {
            let fut = packages(missing);
            async move {
                Ok(PackageAppsReply {
                    packages: fut.await?,
                    ..Default::default()
                })
            }
        },
        apps,
    ).await
}

// A previously visible app with public-body provenance still needs usable
// metadata even if the last batch produced an ordinary terminal rejection.
// Only current positive package membership permits a new metadata request.
fn protected_licensed_previous(cache: &Cache, previous: &HashSet<AppId>) -> HashSet<AppId> {
    let visible: HashSet<_> = cache.apps.iter().map(|app| app.app_id).collect();
    cache.packages.values().flatten().copied()
        .filter(|id| previous.contains(id) && !visible.contains(id)
            && cache.blocks_previous_settlement(id))
        .collect()
}

async fn retry_catalog_gaps_adaptive_detailed<P, PFut, F, Fut>(
    cache: &mut Cache, licenses: &[(u32, u64)], previous: &HashSet<AppId>,
    pause: Duration, disconnected: impl Fn() -> bool, packages: P, apps: F,
) -> Result<()>
where
    P: Fn(Vec<(u32, u64)>) -> PFut + Send + Sync,
    PFut: std::future::Future<Output = Result<PackageAppsReply>> + Send,
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<CatalogBatchReply>> + Send,
{
    for (wave_idx, &(batch_size, parallel)) in RETRY_WAVES.iter().enumerate() {
        if disconnected() { break; }
        let missing_pkgs: Vec<_> = licenses.iter().copied()
            .filter(|(id, _)| !cache.packages.contains_key(id) && !cache.terminal_rejections.contains_package(id))
            .collect();
        let before_pkgs = missing_pkgs.len();
        if !missing_pkgs.is_empty() {
            match packages(missing_pkgs.clone()).await {
                Ok(fresh) => record_packages_detailed(cache, &missing_pkgs, fresh),
                Err(_) if disconnected() => return Err(Error::Net(net::Error::Disconnected)),
                Err(_) => tracing::warn!(wave = wave_idx + 1, missing_packages = before_pkgs,
                    "PICS gap retry package wave failed; preserving prior progress"),
            }
        }
        let protected = protected_licensed_previous(cache, previous);
        let missing_apps = apps_to_fetch(cache, &protected);
        let after_pkgs = licenses.iter()
            .filter(|(id, _)| !cache.packages.contains_key(id) && !cache.terminal_rejections.contains_package(id))
            .count();
        let pass = if !missing_apps.is_empty() {
            fetch_catalog_batches_counted_policy(cache, &missing_apps, previous, batch_size, parallel,
                (after_pkgs >= before_pkgs).then_some(1), true, &apps).await
        } else { CatalogPassStats::default() };
        let mut remaining = Gaps::from_cache(cache, licenses).apps;
        remaining.extend(protected_licensed_previous(cache, previous));
        let after_apps = remaining.len();
        if after_pkgs == 0 && after_apps == 0 {
            break;
        }
        let progressed = after_pkgs < before_pkgs || pass.made_progress;
        if pass.stopped_for_no_host || stalled_no_host(pass.requested, pass.no_host, progressed) {
            tracing::warn!(wave=wave_idx+1, requested=pass.requested, distinct_no_host=pass.no_host,
                remaining_apps=after_apps, remaining_packages=after_pkgs,
                "PICS adaptive retry stopped: high no_host without progress; retaining private gaps");
            break;
        }
        if !progressed && parallel == 1 {
            let terminal = cache.terminal_rejections.counts();
            tracing::info!(
                wave = wave_idx + 1,
                remaining_packages = after_pkgs,
                remaining_apps = after_apps,
                terminal_denied_missing_token = terminal.denied_missing_token,
                terminal_inline_rejected = terminal.inline_rejected,
                terminal_denied_or_unknown_packages = cache.terminal_rejections.denied_or_unknown_packages.len(),
                "PICS adaptive retry made no further progress; stopping"
            );
            break;
        }
        if !pause.is_zero() && wave_idx + 1 < RETRY_WAVES.len() {
            tokio::time::sleep(pause).await;
        }
    }
    Ok(())
}

const CATALOG_BATCH: usize = 200;
const CATALOG_CM_CHUNK: usize = 100;
const CATALOG_PARALLEL: usize = 4;
const CATALOG_BATCH_TIMEOUT: Duration = Duration::from_secs(120);
const CATALOG_HTTP_PER_BATCH: usize = 8;

// Small retries retain the old 30s budget. Large catalogs need a finite
// number of concurrent waves, not a single deadline for 100+ CM jobs.
fn catalog_budget(ids: usize, base: u64, cap: u64) -> Duration {
    let waves = ids.div_ceil(CATALOG_BATCH * CATALOG_PARALLEL) as u64;
    Duration::from_secs(base.saturating_add(waves.saturating_sub(1).saturating_mul(10)).min(cap))
}

#[derive(Debug, Default)]
struct TokenCounts {
    requested: usize,
    present: usize,
    zero_tokens: usize,
    denied: usize,
    conflicts: usize,
}

impl TokenCounts {
    fn merge(&mut self, other: &Self) {
        self.requested += other.requested;
        self.present += other.present;
        self.zero_tokens += other.zero_tokens;
        self.denied += other.denied;
        self.conflicts += other.conflicts;
    }
}

#[derive(Default)]
struct CatalogBatchReply {
    apps: Vec<OwnedApp>,
    unknown: BTreeSet<AppId>,
    terminal: TerminalRejections,
    meta: BTreeMap<AppId, (u32, [u8; 20])>,
    tokens: TokenCounts,
    counts: AppInfoCounts,
}

// Each completed request writes only into this refresh's private cache.
// Cancellation or an individual failure must not discard other completed
// batches. Gaps::from_cache still decides coverage for the exact licenses.
#[cfg(test)]
async fn fetch_catalog_batches<F, Fut>(
    cache: &mut Cache, ids: &[AppId], previous: &HashSet<AppId>, apps: F,
)
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<(Vec<OwnedApp>, BTreeSet<AppId>)>> + Send,
{
    fetch_catalog_batches_counted(cache, ids, previous, CATALOG_BATCH, CATALOG_PARALLEL, |chunk| {
        let fut = apps(chunk);
        async move {
            let (apps, unknown) = fut.await?;
            Ok(CatalogBatchReply {
                apps, unknown, ..Default::default()
            })
        }
    }).await;
}

#[derive(Default)]
struct CatalogPassStats {
    requested: usize,
    no_host: usize,
    stopped_for_no_host: bool,
    made_progress: bool,
}

fn stalled_no_host(requested: usize, distinct_no_host: usize, progressed: bool) -> bool {
    requested != 0 && !progressed && distinct_no_host >= requested.div_ceil(2)
}

async fn fetch_catalog_batches_counted<F, Fut>(
    cache: &mut Cache, ids: &[AppId], previous: &HashSet<AppId>,
    batch_size: usize, parallel: usize, apps: F,
)
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<CatalogBatchReply>> + Send,
{
    // The main pass stops after two consecutive complete stalled windows,
    // not a single fluctuation. Normal and isolated sessions share this path.
    fetch_catalog_batches_counted_policy(cache,ids,previous,batch_size,parallel,Some(2),false,apps).await;
}

async fn fetch_catalog_batches_counted_policy<F, Fut>(
    cache: &mut Cache, ids: &[AppId], previous: &HashSet<AppId>,
    batch_size: usize, parallel: usize, stall_window_limit: Option<usize>, adaptive: bool, apps: F,
) -> CatalogPassStats
where
    F: Fn(Vec<AppId>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Result<CatalogBatchReply>> + Send,
{
    use futures_util::stream::{self, StreamExt};
    let batch_size = batch_size.max(1);
    let parallel = parallel.max(1);
    if let Some(proof) = &mut cache.public_confirmation {
        proof.begin(ids, previous);
    }
    let chunks: Vec<_> = ids.chunks(batch_size).map(|chunk| chunk.to_vec()).collect();
    let total_batches = chunks.len();
    let batches = stream::iter(chunks.into_iter().map(move |chunk| {
        let request = apps(chunk.clone());
        async move {
            let result = tokio::time::timeout(CATALOG_BATCH_TIMEOUT, request).await;
            (chunk, result)
        }
    })).buffer_unordered(parallel);
    futures_util::pin_mut!(batches);
    let mut failures = 0usize;
    let mut timeouts = 0usize;
    let mut response_rows = 0usize;
    let mut terminal_totals = TerminalRejectionCounts::default();
    let mut token_totals = TokenCounts::default();
    let mut info_totals = AppInfoCounts::default();
    let mut pass = CatalogPassStats::default();
    let mut completed_batches = 0usize;
    let mut window_batches = 0usize;
    let mut window_requested = 0usize;
    let mut window_no_host = 0usize;
    let mut window_progress = false;
    let mut consecutive_stalled_windows = 0usize;
    while let Some((chunk, result)) = batches.next().await {
        completed_batches += 1;
        window_batches += 1;
        pass.requested += chunk.len();
        window_requested += chunk.len();
        match result {
            Ok(Ok(CatalogBatchReply { mut apps, mut unknown, mut terminal, mut meta, tokens, counts })) => {
                token_totals.merge(&tokens);
                info_totals.merge(&counts);
                let no_host = counts.distinct_no_host.min(chunk.len());
                pass.no_host += no_host;
                window_no_host += no_host;
                // A response for a different batch cannot satisfy this one.
                let expected: HashSet<_> = chunk.iter().copied().collect();
                let mut seen = HashSet::new();
                apps.retain(|app| expected.contains(&app.app_id) && seen.insert(app.app_id));
                unknown.retain(|id| expected.contains(id) && !seen.contains(id));
                terminal.retain(|id| expected.contains(id) && !seen.contains(id) && !unknown.contains(id));
                terminal.public_stub_observed.retain(|id| expected.contains(id));
                if let Some(proof) = &mut cache.public_confirmation {
                    proof.observe(&chunk, &terminal, adaptive);
                }
                meta.retain(|id, _| expected.contains(id) && (seen.contains(id) || unknown.contains(id)));
                let terminal_counts = terminal.counts();
                terminal_totals.denied_missing_token += terminal_counts.denied_missing_token;
                terminal_totals.inline_rejected += terminal_counts.inline_rejected;
                response_rows += apps.len() + unknown.len() + terminal_counts.total();
                // Only real coverage counts as progress. A rejection of a
                // previously visible ID cannot establish coverage while gaps
                // remain; the final NO-WIPE gate evaluates ordinary terminal
                // evidence only after all other gaps are settled.
                let progressed = apps.iter().any(|a| !previous.contains(&a.app_id) || LIBRARY_TYPES.contains(&a.kind.as_str()))
                    || unknown.iter().any(|id| !previous.contains(id))
                    || terminal.denied_missing_token.iter().chain(terminal.inline_rejected.iter())
                        .any(|id| !previous.contains(id));
                pass.made_progress |= progressed;
                window_progress |= progressed;
                record_catalog_apps_with_meta(cache, apps, unknown, terminal, meta, previous);
            }
            Ok(Err(_)) => {
                if let Some(proof) = &mut cache.public_confirmation {
                    proof.observe(&chunk, &TerminalRejections::default(), adaptive);
                }
                failures += 1;
            }
            Err(_) => {
                if let Some(proof) = &mut cache.public_confirmation {
                    proof.observe(&chunk, &TerminalRejections::default(), adaptive);
                }
                failures += 1;
                timeouts += 1;
            }
        }
        // Evaluate complete parallel windows, not the entire pass's latched
        // progress boolean: an early positive must not hide a later stall.
        if window_batches >= parallel || completed_batches == total_batches {
            if stalled_no_host(window_requested, window_no_host, window_progress)
                && (adaptive || window_batches == parallel) {
                consecutive_stalled_windows += 1;
            } else {
                consecutive_stalled_windows = 0;
            }
            if stall_window_limit.is_some_and(|limit| consecutive_stalled_windows >= limit) {
                pass.stopped_for_no_host = true;
                break;
            }
            window_batches = 0;
            window_requested = 0;
            window_no_host = 0;
            window_progress = false;
        }
    }
    tracing::info!(
        requested = ids.len(), batches = total_batches, batch_size, parallel,
        completed_requested=pass.requested, distinct_no_host=pass.no_host, stopped_for_no_host=pass.stopped_for_no_host,
        response_rows, failed_batches = failures, timed_out_batches = timeouts,
        terminal_denied_missing_token = terminal_totals.denied_missing_token,
        terminal_inline_rejected = terminal_totals.inline_rejected,
        tokens = ?token_totals, info = ?info_totals,
        "PICS catalog batch pass ended (coverage verified separately)"
    );
    pass
}

async fn catalog_app_info_counted(conn: &Connection, ids: &[AppId], language: &str) -> Result<CatalogBatchReply> {
    let owner = conn.steam_id();
    let authenticated = owner != 0 && conn.is_logged_on() && !conn.is_closed();
    let (tokens, denied, mut token_counts, clean_denied) = app_tokens_with_denied_evidence(conn, ids).await?;
    tracing::debug!(requested = ids.len(), ?token_counts,
        "PICS catalog access token coverage (no token values)");
    let replies = fetch_catalog_app_info_chunks(conn, ids, &tokens).await?;
    let http = pics_http();
    let (apps, unknown, mut terminal, meta, retry_tokens, counts) = resolve_app_info_with_zero_token_retry(
        replies,
        &tokens,
        &denied,
        language,
        true,
        |retry_ids| async move { app_tokens_with_denied(conn, &retry_ids).await },
        |retry_ids, retry_toks| async move { fetch_catalog_app_info_chunks(conn, &retry_ids, &retry_toks).await },
        |id, host, sha| {
            let http = http.clone();
            async move { fetch_http_classified(&http, &host, id, &sha).await }
        },
    )
    .await;
    // Any credential row for this explicit denial (zero, incomplete,
    // contradictory) disqualifies it. Inner retry merges cannot add witnesses.
    if authenticated && conn.steam_id() == owner && conn.is_logged_on() && !conn.is_closed() {
        terminal.fresh_explicit_public_denied.retain(|id| clean_denied.contains(id));
    } else {
        terminal.fresh_explicit_public_denied.clear();
    }
    token_counts.merge(&retry_tokens);
    Ok(CatalogBatchReply { apps, unknown, terminal, meta, tokens: token_counts, counts })
}

/// Public Game Info read, kept separate from user news and catalog mutations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailGameInfoRequest {
    pub owner: model::SteamId,
    pub app_id: AppId,
    pub language: String,
    pub login_generation: u64,
    pub visit_generation: u64,
    /// Opaque request generation, advanced on a fresh retry.
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailGameInfoData {
    pub category_ids: Vec<u32>,
    pub release_unix: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailGameInfoResult {
    Ready(DetailGameInfoData),
    Empty,
    Failed,
}

/// Once out of Loading, further results from the old request are ignored.
pub fn take_detail_game_info_receipt(
    active: &mut Option<DetailGameInfoRequest>,
    (request, result): (DetailGameInfoRequest, DetailGameInfoResult),
) -> Option<DetailGameInfoResult> {
    if active.as_ref() != Some(&request) {
        return None;
    }
    active.take();
    Some(result)
}

fn exact_detail_game_info(batch: CatalogBatchReply, app_id: AppId) -> DetailGameInfoResult {
    // Missing/filtered/ambiguous replies are not an explicit empty Game Info.
    let Some(app) = exact_manual_metadata(batch, app_id) else {
        return DetailGameInfoResult::Failed;
    };
    let mut category_ids: Vec<u32> = app.categories.into_iter().filter_map(|id| u32::try_from(id).ok()).collect();
    category_ids.sort_unstable();
    category_ids.dedup();
    let release_unix = app.library_sort.release.filter(|&time| time != 0);
    if category_ids.is_empty() && release_unix.is_none() {
        DetailGameInfoResult::Empty
    } else {
        DetailGameInfoResult::Ready(DetailGameInfoData { category_ids, release_unix })
    }
}

/// The session owner must check the opaque login and visit generations before
/// dispatching and again before publishing this result. This read never fills
/// an owned catalog, makes a user news request or grants family entitlement.
pub async fn read_detail_game_info(
    conn: &Connection,
    request: DetailGameInfoRequest,
) -> (DetailGameInfoRequest, DetailGameInfoResult) {
    let same_connection = || request.owner != 0 && conn.steam_id() == request.owner
        && conn.is_logged_on() && !conn.is_closed();
    let locale_ok = !request.language.is_empty() && request.language.len() <= 32
        && request.language.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    let result = if request.app_id == 0 || request.generation == 0
        || request.login_generation == 0 || request.visit_generation == 0
        || !locale_ok || !same_connection()
    {
        DetailGameInfoResult::Failed
    } else {
        let ids = [request.app_id];
        match tokio::time::timeout(
            std::time::Duration::from_secs(12),
            catalog_app_info_counted(conn, &ids, &request.language),
        ).await {
            Ok(Ok(batch)) if same_connection() => exact_detail_game_info(batch, request.app_id),
            _ => DetailGameInfoResult::Failed,
        }
    };
    (request, result)
}

#[cfg(test)]
#[test]
fn w14_game_info_distinguishes_verified_empty_from_missing_and_foreign() {
    let batch = |apps| CatalogBatchReply {
        apps,
        unknown: Default::default(), terminal: Default::default(),
        meta: Default::default(), tokens: Default::default(), counts: Default::default(),
    };
    let fixture = || OwnedApp { app_id: 123, kind: "game".into(), ..Default::default() };
    assert_eq!(exact_detail_game_info(batch(Vec::new()), 123), DetailGameInfoResult::Failed);
    assert_eq!(exact_detail_game_info(batch(vec![fixture()]), 124), DetailGameInfoResult::Failed);
    assert_eq!(exact_detail_game_info(batch(vec![fixture(), fixture()]), 123), DetailGameInfoResult::Failed);
    assert_eq!(exact_detail_game_info(batch(vec![fixture()]), 123), DetailGameInfoResult::Empty);
    let mut app = fixture();
    app.categories = vec![29, 2, 2];
    app.library_sort.release = Some(1234);
    assert_eq!(exact_detail_game_info(batch(vec![app]), 123), DetailGameInfoResult::Ready(DetailGameInfoData {
        category_ids: vec![2, 29], release_unix: Some(1234)
    }));
}

#[cfg(test)]
#[test]
fn w14_game_info_rejects_old_locale_app_login_visit_and_retry_receipts() {
    let current = DetailGameInfoRequest {
        owner: 7, app_id: 123, language: "schinese".into(),
        login_generation: 2, visit_generation: 3, generation: 4,
    };
    let mut active = Some(current.clone());
    for candidate in [
        DetailGameInfoRequest { owner: 8, ..current.clone() },
        DetailGameInfoRequest { app_id: 124, ..current.clone() },
        DetailGameInfoRequest { language: "english".into(), ..current.clone() },
        DetailGameInfoRequest { login_generation: 1, ..current.clone() },
        DetailGameInfoRequest { visit_generation: 2, ..current.clone() },
        DetailGameInfoRequest { generation: 3, ..current.clone() },
    ] {
        assert_eq!(take_detail_game_info_receipt(&mut active, (candidate, DetailGameInfoResult::Empty)), None);
    }
    assert_eq!(take_detail_game_info_receipt(&mut active, (current.clone(), DetailGameInfoResult::Failed)),
        Some(DetailGameInfoResult::Failed));
    assert_eq!(take_detail_game_info_receipt(&mut active, (current, DetailGameInfoResult::Empty)), None);
}

// The targeted result is read from the same strict CM/HTTP PICS path as
// the catalog but has no cache/publication authority. Entitlement is checked
// independently using the current accepted package-membership receipt.
fn exact_manual_metadata(mut batch:CatalogBatchReply,id:AppId)->Option<OwnedApp> {
    if id==0 || batch.apps.len()!=1 || batch.unknown.contains(&id) || batch.terminal.contains(&id)
        || batch.counts.appid_mismatch!=0 || batch.counts.foreign_rows!=0
        || batch.counts.conflicting_missing_token!=0 {return None;}
    batch.apps.pop().filter(|a|a.app_id==id && LIBRARY_TYPES.contains(&a.kind.as_str()))
}

pub(super) async fn targeted_download_app(conn:&Connection,owner:model::SteamId,id:AppId)->Option<OwnedApp> {
    let current=||owner!=0 && conn.steam_id()==owner && conn.is_logged_on() && !conn.is_closed();
    if id==0 || !current(){
        tracing::warn!(app_id=id, outcome="identity_or_session", "PICS targeted metadata unavailable");
        return None;
    }
    let batch=match catalog_app_info_counted(conn,&[id],artwork_language()).await {
        Ok(batch)=>batch,
        Err(error)=>{
            let timeout=matches!(&error,Error::Net(e) if e.classify()==net::ErrorClass::Timeout);
            tracing::warn!(app_id=id, timeout, outcome="request_failed", "PICS targeted metadata unavailable");
            return None;
        }
    };
    let (no_host,missing_token,inline_rejected,conflicts,foreign_rows,http_failed,http_parse_rejected)=(batch.counts.no_host,
        batch.counts.missing_token,batch.counts.inline_rejected,batch.counts.conflicting_missing_token,batch.counts.foreign_rows,
        batch.counts.http_failed,batch.counts.http_parse_rejected);
    // Neither the owner, raw errors, body, host, nor access tokens are logged.
    if !current(){
        tracing::warn!(app_id=id, no_host, missing_token, inline_rejected, outcome="identity_changed", "PICS targeted metadata unavailable");
        return None;
    }
    let result=exact_manual_metadata(batch,id);
    if result.is_none(){
        tracing::warn!(app_id=id,no_host,missing_token,inline_rejected,conflicts,foreign_rows,http_failed,http_parse_rejected,timeout=false,
            outcome="no_exact_metadata", "PICS targeted metadata unavailable");
    }
    result
}

async fn fetch_apps(conn: &Connection, cache: &mut Cache, ids: Vec<AppId>, language: &str, previous: &HashSet<AppId>) -> Result<()> {
    let budget = catalog_budget(ids.len(), 60, 360);
    if tokio::time::timeout(budget, fetch_catalog_batches_counted(
        cache, &ids, previous, CATALOG_BATCH, CATALOG_PARALLEL,
        |chunk| async move { catalog_app_info_counted(conn, &chunk, language).await },
    )).await.is_err()
    {
        tracing::warn!("PICS catalog request deadline elapsed; retaining completed private batches");
    }
    Ok(())
}

// A CM job can also receive JobHeartbeat (123) or DestJobFailed (113 in
// enums_clientserver.proto). Their empty protobuf would decode as a terminal
// empty PICS response. Admit only the expected EMsg; an explicit non-OK
// header or DestJobFailed is a failed batch.
const PICS_DEST_JOB_FAILED: u32 = 113;
const PICS_JOB_HEARTBEAT: u32 = 123;

fn pics_reply_valid(p: &net::Packet, expected: u32) -> bool {
    p.emsg == expected && p.header.eresult.is_none_or(|code| code == net::eresult::OK)
}

// Probe only the terminal field (tag 6 in the response schema): skip large
// repeated buffers without allocating them twice. Full decoding still takes
// place once before any response reaches the private catalog.
#[derive(Clone, PartialEq, prost::Message)]
struct PicsTerminal {
    #[prost(bool, optional, tag = "6")]
    response_pending: Option<bool>,
}

fn pics_product_done(p: &net::Packet) -> bool {
    if p.emsg == PICS_JOB_HEARTBEAT { return false; }
    !pics_reply_valid(p, emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE)
        || p.body::<PicsTerminal>().map_or(true, |r| !r.response_pending.unwrap_or(false))
}

fn decode_pics_product_packets(packets: Vec<net::Packet>) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    let mut replies = Vec::new();
    for p in packets {
        if p.emsg == PICS_JOB_HEARTBEAT { continue; }
        if !pics_reply_valid(&p, emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE) {
            tracing::warn!(
                emsg = p.emsg, expected = emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE,
                eresult = ?p.header.eresult, dest_job_failed = (p.emsg == PICS_DEST_JOB_FAILED),
                "unexpected PICS product job response"
            );
            return Err(Error::Other("unexpected PICS product job response".into()));
        }
        if replies.last().is_some_and(|r: &CMsgClientPicsProductInfoResponse| !r.response_pending()) {
            return Err(Error::Other("PICS response after terminal packet".into()));
        }
        replies.push(p.body()?);
    }
    if replies.last().is_none_or(|r| r.response_pending()) {
        return Err(Error::Other("PICS terminal response missing".into()));
    }
    Ok(replies)
}

fn decode_pics_single_packet<M: prost::Message + Default>(packets: Vec<net::Packet>, expected: u32) -> Result<M> {
    let mut reply: Option<net::Packet> = None;
    for p in packets {
        if p.emsg == PICS_JOB_HEARTBEAT { continue; }
        if reply.is_some() {
            return Err(Error::Other("unexpected extra PICS job response".into()));
        }
        if !pics_reply_valid(&p, expected) {
            tracing::warn!(
                emsg = p.emsg, expected, eresult = ?p.header.eresult,
                dest_job_failed = (p.emsg == PICS_DEST_JOB_FAILED),
                "unexpected PICS single job response"
            );
            return Err(Error::Other("unexpected PICS job response".into()));
        }
        reply = Some(p);
    }
    let p = reply.ok_or_else(|| Error::Other("PICS single job response missing".into()))?;
    Ok(p.body()?)
}

async fn pics_single_reply<M: prost::Message + Default>(
    conn: &Connection, request: u32, expected: u32, req: &impl prost::Message,
) -> Result<M> {
    let packets = conn.request_many(request, req, |p| p.emsg != PICS_JOB_HEARTBEAT).await?;
    decode_pics_single_packet(packets, expected)
}

async fn product_info(
    conn: &Connection,
    req: &CMsgClientPicsProductInfoRequest,
) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    decode_pics_product_packets(conn.request_many(emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST,
        req, pics_product_done).await?)
}

// Only an explicit, parseable appids object (which can be empty) is
// authoritative; unknown packages, missing tokens and bad KV are gaps.
fn decode_package_apps(buf: &[u8]) -> Option<Vec<AppId>> {
    let kv = vdf::binary::parse(buf.get(4..)?).ok()?;
    let mut tables = kv.iter().filter_map(|(_, v)| v.get("appids"));
    let apps = tables.next()?.as_obj()?;
    if tables.next().is_some() { return None; }
    let ids: Option<BTreeSet<AppId>> = apps.iter()
        .map(|(_, a)| a.as_str()?.parse::<AppId>().ok().filter(|id| *id != 0)).collect();
    Some(ids?.into_iter().collect())
}

async fn fetch_package_chunk(conn: &Connection, chunk: &[(u32, u64)]) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    let make_req = |slice: &[(u32, u64)]| CMsgClientPicsProductInfoRequest {
        packages: slice
            .iter()
            .map(|&(id, token)| c_msg_client_pics_product_info_request::PackageInfo {
                packageid: Some(id),
                access_token: Some(token),
            })
            .collect(),
        meta_data_only: Some(false),
        ..Default::default()
    };
    match product_info(conn, &make_req(chunk)).await {
        Ok(replies) => Ok(replies),
        Err(err) if chunk.len() <= 1 || conn.is_closed() => Err(err),
        Err(_) => {
            let mid = chunk.len() / 2;
            let mut combined = Vec::new();
            let mut any_ok = false;
            for part in [&chunk[..mid], &chunk[mid..]] {
                if let Ok(replies) = product_info(conn, &make_req(part)).await {
                    any_ok = true;
                    combined.extend(replies);
                }
            }
            if any_ok { Ok(combined) } else { Err(Error::Other("PICS package chunk failed".into())) }
        }
    }
}

/// Classify package product-info responses into:
/// `(decoded_packages, package_changes, unknown_or_denied_packages, unconfirmed_missing_token_packages)`.
fn classify_package_info_replies(
    batches: Vec<(HashSet<u32>, Vec<CMsgClientPicsProductInfoResponse>)>,
    denied_package_tokens: &HashSet<u32>,
) -> (BTreeMap<u32, Vec<AppId>>, BTreeMap<u32, u32>, BTreeSet<u32>, BTreeSet<u32>) {
    let mut out: BTreeMap<u32, Vec<AppId>> = BTreeMap::new();
    let mut changes: BTreeMap<u32, u32> = BTreeMap::new();
    let mut unknown_pkgs: BTreeSet<u32> = BTreeSet::new();
    let mut denied_pkgs: BTreeSet<u32> = BTreeSet::new();
    let mut missing_token_pkgs: BTreeSet<u32> = BTreeSet::new();
    let mut has_record: HashSet<u32> = HashSet::new();
    let mut conflicts: HashSet<u32> = HashSet::new();
    for (expected, replies) in batches {
        for resp in replies {
            if resp.meta_data_only() { continue; }
            for id in resp.unknown_packageids {
                if expected.contains(&id) {
                    unknown_pkgs.insert(id);
                }
            }
            for pkg in resp.packages {
                let Some(id) = pkg.packageid else { continue };
                if !expected.contains(&id) || conflicts.contains(&id) {
                    continue;
                }
                has_record.insert(id);
                if pkg.missing_token() {
                    if denied_package_tokens.contains(&id) {
                        denied_pkgs.insert(id);
                    } else {
                        missing_token_pkgs.insert(id);
                    }
                    continue;
                }
                let Some(ids) = pkg.buffer.as_deref().and_then(decode_package_apps) else { continue };
                if out.get(&id).is_some_and(|prior| prior != &ids) {
                    out.remove(&id);
                    changes.remove(&id);
                    conflicts.insert(id);
                } else {
                    out.insert(id, ids);
                    let cn = pkg.change_number();
                    if cn != 0 {
                        changes.insert(id, cn);
                    }
                }
            }
        }
    }
    unknown_pkgs.retain(|id| !has_record.contains(id) && !out.contains_key(id) && !conflicts.contains(id));
    denied_pkgs.retain(|id| !out.contains_key(id) && !conflicts.contains(id));
    missing_token_pkgs.retain(|id| !out.contains_key(id) && !conflicts.contains(id) && !denied_pkgs.contains(id));
    let mut terminal_pkgs = unknown_pkgs;
    terminal_pkgs.extend(denied_pkgs);
    (out, changes, terminal_pkgs, missing_token_pkgs)
}

async fn package_tokens_with_denied(
    conn: &Connection,
    package_ids: &[u32],
) -> Result<(HashMap<u32, u64>, HashSet<u32>)> {
    let mut out = HashMap::new();
    let mut all_denied = HashSet::new();
    for chunk in package_ids.chunks(500) {
        let resp: CMsgClientPicsAccessTokenResponse = pics_single_reply(
            conn,
            emsg::CLIENT_PICS_ACCESS_TOKEN_REQUEST,
            emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
            &CMsgClientPicsAccessTokenRequest { appids: vec![], packageids: chunk.to_vec() },
        ).await?;
        let expected: HashSet<_> = chunk.iter().copied().collect();
        let denied: HashSet<_> = resp.package_denied_tokens.into_iter().filter(|id| expected.contains(id)).collect();
        let mut conflicting = HashSet::new();
        for token in resp.package_access_tokens {
            let Some(id) = token.packageid.filter(|id| expected.contains(id) && !denied.contains(id)) else { continue };
            let Some(value) = token.access_token else { continue };
            if out.get(&id).is_some_and(|prior| *prior != value) { conflicting.insert(id); }
            out.insert(id, value);
        }
        out.retain(|id, _| !conflicting.contains(id));
        all_denied.extend(denied);
    }
    Ok((out, all_denied))
}

/// Each package's app ids, change numbers, and CM-confirmed unknown/denied packages.
async fn package_apps_detailed(conn: &Connection, licenses: &[(u32, u64)]) -> Result<PackageAppsReply> {
    use futures_util::stream::{self, StreamExt};
    if licenses.is_empty() { return Ok(PackageAppsReply::default()); }
    let chunks: Vec<Vec<(u32, u64)>> = licenses.chunks(500).map(|c| c.to_vec()).collect();
    let results: Vec<_> = stream::iter(chunks.into_iter().map(|chunk| {
        let conn = conn.clone();
        async move {
            let res = fetch_package_chunk(&conn, &chunk).await;
            (chunk, res)
        }
    }))
    .buffer_unordered(2)
    .collect()
    .await;
    let mut any_ok = false;
    let mut last_err = None;
    let mut batches = Vec::new();
    for (chunk, res) in results {
        match res {
            Ok(replies) => {
                any_ok = true;
                let expected: HashSet<u32> = chunk.iter().map(|(id, _)| *id).collect();
                batches.push((expected, replies));
            }
            Err(e) => { last_err = Some(e); }
        }
    }
    if !any_ok {
        return Err(last_err.unwrap_or_else(|| Error::Other("PICS package info failed".into())));
    }
    let (mut packages, mut package_changes, mut denied_or_unknown, missing_token_pkgs) =
        classify_package_info_replies(batches, &HashSet::new());

    // Confirm missing_token packages via `CMsgClientPICSAccessTokenRequest`:
    // retry any package that receives a fresh token, and record `package_denied_tokens`
    // (or confirmed zero-token retry still returning `missing_token=true`) as terminal.
    if !missing_token_pkgs.is_empty() && !conn.is_closed() {
        let ids: Vec<u32> = missing_token_pkgs.iter().copied().collect();
        if let Ok((pkg_tokens, pkg_denied)) = package_tokens_with_denied(conn, &ids).await {
            for id in &pkg_denied {
                denied_or_unknown.insert(*id);
            }
            let retry_licenses: Vec<(u32, u64)> = ids
                .iter()
                .copied()
                .filter(|id| !pkg_denied.contains(id))
                .map(|id| (id, pkg_tokens.get(&id).copied().unwrap_or(0)))
                .collect();
            if !retry_licenses.is_empty() {
                let mut retry_batches = Vec::new();
                for chunk in retry_licenses.chunks(500) {
                    if let Ok(replies) = fetch_package_chunk(conn, chunk).await {
                        let expected: HashSet<u32> = chunk.iter().map(|(id, _)| *id).collect();
                        retry_batches.push((expected, replies));
                    }
                }
                if !retry_batches.is_empty() {
                    let mut confirmed_denied = pkg_denied;
                    for &(id, tok) in &retry_licenses {
                        if tok == 0 {
                            confirmed_denied.insert(id);
                        }
                    }
                    let (retry_pkgs, retry_changes, retry_terminal, _) =
                        classify_package_info_replies(retry_batches, &confirmed_denied);
                    for (id, app_ids) in retry_pkgs {
                        denied_or_unknown.remove(&id);
                        packages.insert(id, app_ids);
                    }
                    package_changes.extend(retry_changes);
                    for id in retry_terminal {
                        if !packages.contains_key(&id) {
                            denied_or_unknown.insert(id);
                        }
                    }
                }
            }
        }
    }
    if !denied_or_unknown.is_empty() {
        tracing::info!(
            denied_or_unknown_packages = denied_or_unknown.len(),
            "PICS package query recorded CM-confirmed unknown or token-denied packages"
        );
    }
    Ok(PackageAppsReply { packages, package_changes, denied_or_unknown })
}

async fn app_tokens_with_denied(
    conn: &Connection, ids: &[AppId],
) -> Result<(HashMap<AppId, u64>, HashSet<AppId>, TokenCounts)> {
    let (tokens, denied, counts, _) = app_tokens_with_denied_evidence(conn, ids).await?;
    Ok((tokens, denied, counts))
}

// Credential rows of any value (including missing or zero values) conflict
// with an explicit denial receipt. An unidentifiable row taints the chunk.
fn clean_explicit_token_denials(
    denied: &HashSet<AppId>, credential_ids: impl IntoIterator<Item = Option<AppId>>,
) -> HashSet<AppId> {
    let mut clean = denied.clone();
    for id in credential_ids {
        match id {
            Some(id) if id != 0 => { clean.remove(&id); }
            _ => return HashSet::new(),
        }
    }
    clean
}

async fn app_tokens_with_denied_evidence(
    conn: &Connection, ids: &[AppId],
) -> Result<(HashMap<AppId, u64>, HashSet<AppId>, TokenCounts, HashSet<AppId>)> {
    let mut out = HashMap::new();
    let mut all_denied = HashSet::new();
    let mut clean_denied = HashSet::new();
    let mut counts = TokenCounts::default();
    for chunk in ids.chunks(500) {
        let resp: CMsgClientPicsAccessTokenResponse = pics_single_reply(conn,
            emsg::CLIENT_PICS_ACCESS_TOKEN_REQUEST, emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
            &CMsgClientPicsAccessTokenRequest { appids: chunk.to_vec(), packageids: vec![] }).await?;
        let expected: HashSet<_> = chunk.iter().copied().collect();
        let mut denied: HashSet<_> = resp.app_denied_tokens.into_iter().filter(|id| expected.contains(id)).collect();
        let clean_for_chunk = clean_explicit_token_denials(&denied, resp.app_access_tokens.iter().map(|token| token.appid));
        let mut conflicting = HashSet::new();
        for token in resp.app_access_tokens {
            let Some(id) = token.appid.filter(|id| expected.contains(id)) else { continue };
            let Some(value) = token.access_token else { continue };
            if denied.contains(&id) {
                if value != 0 { conflicting.insert(id); }
                continue;
            }
            if out.get(&id).is_some_and(|prior| *prior != value) { conflicting.insert(id); }
            out.insert(id, value);
        }
        out.retain(|id, _| !conflicting.contains(id));
        denied.retain(|id| !conflicting.contains(id));
        counts.requested += expected.len();
        counts.denied += denied.len();
        counts.conflicts += conflicting.len();
        clean_denied.extend(clean_for_chunk.intersection(&denied).copied());
        all_denied.extend(denied);
        tracing::debug!(requested = expected.len(), denied = all_denied.len(), conflicts = conflicting.len(),
            "PICS token reply classification");
    }
    counts.present = out.len();
    counts.zero_tokens = out.values().filter(|&&v| v == 0).count();
    Ok((out, all_denied, counts, clean_denied))
}

async fn app_tokens(conn: &Connection, ids: &[AppId]) -> Result<HashMap<AppId, u64>> {
    app_tokens_with_denied(conn, ids).await.map(|(tokens, _, _)| tokens)
}

async fn app_info(
    conn: &Connection,
    ids: &[AppId],
    tokens: &HashMap<AppId, u64>,
) -> Result<Vec<OwnedApp>> {
    app_info_status_counted(conn, ids, tokens, &HashSet::new(), artwork_language(), false)
        .await
        .map(|(apps, _, _, _)| apps)
}

fn build_app_info_request(chunk: &[AppId], tokens: &HashMap<AppId, u64>) -> CMsgClientPicsProductInfoRequest {
    CMsgClientPicsProductInfoRequest {
        apps: chunk
            .iter()
            .map(|&id| c_msg_client_pics_product_info_request::AppInfo {
                appid: Some(id),
                access_token: tokens.get(&id).copied(),
                only_public_obsolete: None,
            })
            .collect(),
        meta_data_only: Some(false),
        ..Default::default()
    }
}

async fn fetch_catalog_app_info_chunks(
    conn: &Connection,
    ids: &[AppId],
    tokens: &HashMap<AppId, u64>,
) -> Result<Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>> {
    // Keep each CM request well below MAX_MULTI_PACKETS (256) and avoid
    // multiplying CM job concurrency inside already-parallel catalog batches.
    // If one sub-chunk fails, retry it split in half and keep completed peers.
    let mut collected = Vec::new();
    let mut any_ok = false;
    let mut last_err = None;
    for chunk in ids.chunks(CATALOG_CM_CHUNK) {
        let expected: HashSet<_> = chunk.iter().copied().collect();
        match product_info(conn, &build_app_info_request(chunk, tokens)).await {
            Ok(resp) => {
                any_ok = true;
                collected.push((expected, resp));
            }
            Err(err) if chunk.len() <= 1 || conn.is_closed() => {
                last_err = Some(err);
                if conn.is_closed() { break; }
            }
            Err(err) => {
                last_err = Some(err);
                let mid = chunk.len() / 2;
                for half in [&chunk[..mid], &chunk[mid..]] {
                    let half_expected: HashSet<_> = half.iter().copied().collect();
                    if let Ok(resp) = product_info(conn, &build_app_info_request(half, tokens)).await {
                        any_ok = true;
                        collected.push((half_expected, resp));
                    }
                }
            }
        }
    }
    if !ids.is_empty() && !any_ok {
        return Err(last_err.unwrap_or_else(|| Error::Other("PICS app info request failed".into())));
    }
    Ok(collected)
}

async fn app_info_status_counted(
    conn: &Connection,
    ids: &[AppId],
    tokens: &HashMap<AppId, u64>,
    denied_tokens: &HashSet<AppId>,
    language: &str,
    for_catalog: bool,
) -> Result<(Vec<OwnedApp>, BTreeSet<AppId>, TerminalRejections, AppInfoCounts)> {
    use futures_util::stream::{self, StreamExt, TryStreamExt};
    let http = pics_http();
    let replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)> = if for_catalog {
        fetch_catalog_app_info_chunks(conn, ids, tokens).await?
    } else {
        // A few batches at once instead of one after another for non-catalog callers.
        let requests: Vec<CMsgClientPicsProductInfoRequest> = ids
            .chunks(200)
            .map(|chunk| build_app_info_request(chunk, tokens))
            .collect();
        stream::iter(requests.into_iter().map(|req| {
            let conn = conn.clone();
            async move {
                let expected: HashSet<_> = req.apps.iter().map(|app| app.appid()).collect();
                Ok::<_, Error>((expected, product_info(&conn, &req).await?))
            }
        }))
        .buffer_unordered(4)
        .try_collect()
        .await?
    };
    Ok(resolve_app_info_rows_classified(replies, language, for_catalog, denied_tokens, |id, host, sha| {
        let http = http.clone();
        async move { fetch_http_classified(&http, &host, id, &sha).await }
    }).await)
}

enum FetchHttpResult {
    Ok(String),
    TransportErr,
    StatusErr,
    ShaMismatch,
    InvalidInput,
}

#[cfg(test)]
async fn resolve_app_info_rows<F, Fut>(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool, fetch: F,
) -> (Vec<OwnedApp>, BTreeSet<AppId>)
where
    F: Fn(AppId, String, Vec<u8>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = Option<String>> + Send,
{
    let (apps, unknown, _, _) = resolve_app_info_rows_classified(
        replies, language, for_catalog, &HashSet::new(), |id, host, sha| {
            let body = fetch(id, host, sha);
            async move {
                match body.await {
                    Some(text) => FetchHttpResult::Ok(text),
                    None => FetchHttpResult::TransportErr,
                }
            }
        },
    ).await;
    (apps, unknown)
}

async fn resolve_app_info_rows_classified<F, Fut>(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool, denied_tokens: &HashSet<AppId>, fetch: F,
) -> (Vec<OwnedApp>, BTreeSet<AppId>, TerminalRejections, AppInfoCounts)
where
    F: Fn(AppId, String, Vec<u8>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = FetchHttpResult> + Send,
{
    let (apps, unknown, terminal, _meta, _unconfirmed, counts) =
        resolve_app_info_rows_detailed(replies, language, for_catalog, denied_tokens, &HashSet::new(), fetch).await;
    (apps, unknown, terminal, counts)
}

// Inline and verified HTTP bodies use the same refresh-local UI language.
// No secondary lookup can fall back to a different current locale halfway
// through a catalog refresh (e.g. schinese becoming english in sparse rows).
async fn resolve_app_info_rows_detailed<F, Fut>(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str,
    for_catalog: bool,
    denied_tokens: &HashSet<AppId>,
    confirmed_zero_tokens: &HashSet<AppId>,
    fetch: F,
) -> (
    Vec<OwnedApp>,
    BTreeSet<AppId>,
    TerminalRejections,
    BTreeMap<AppId, (u32, [u8; 20])>,
    MissingTokenEvidence,
    AppInfoCounts,
)
where
    F: Fn(AppId, String, Vec<u8>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = FetchHttpResult> + Send,
{
    use futures_util::stream::{self, StreamExt};
    let requested: usize = replies.iter().map(|(ids, _)| ids.len()).sum();
    let (mut out, remote, mut unknown, mut terminal, mut meta, unconfirmed_missing, mut counts) =
        app_info_rows_with_policy(replies, language, for_catalog, denied_tokens, confirmed_zero_tokens);
    let (inline, locators) = (out.len(), remote.len());
    counts.inline += inline;
    counts.locators += locators;
    let fetched: Vec<(AppId, Vec<u8>, u32, FetchHttpResult, ParsedApp)> =
        stream::iter(remote.into_iter().map(|(id, host, sha, change_number)| {
            let body = fetch(id, host, sha.clone());
            async move {
                let outcome = body.await;
                let parsed = match &outcome {
                    FetchHttpResult::Ok(text) => {
                        classify_app_with_policy(id, text.trim_end_matches('\0'), language, for_catalog)
                    }
                    _ => ParsedApp::Rejected,
                };
                (id, sha, change_number, outcome, parsed)
            }
        }))
        .buffer_unordered(if for_catalog { CATALOG_HTTP_PER_BATCH } else { 16 })
        .collect()
        .await;
    for (id, sha, change_number, outcome, parsed) in fetched {
        match outcome {
            FetchHttpResult::Ok(_) => match parsed {
                ParsedApp::App(app) => {
                    counts.verified_http += 1;
                    if LIBRARY_TYPES.contains(&app.kind.as_str()) {
                        terminal.remove_for_positive(&app.app_id);
                    } else {
                        terminal.remove(&app.app_id);
                    }
                    if let Ok(sha_arr) = <[u8; 20]>::try_from(sha.as_slice()) {
                        if change_number != 0 {
                            meta.insert(app.app_id, (change_number, sha_arr));
                        }
                    }
                    out.push(app);
                }
                ParsedApp::NonLibraryStub => {
                    counts.non_library_stubs += 1;
                    // A contrary missing-token row must not become a negative
                    // coverage proof merely because its HTTP peer is a stub.
                    if unconfirmed_missing.conflict.contains(&id) { continue; }
                    terminal.remove(&id);
                    if let Ok(sha_arr) = <[u8; 20]>::try_from(sha.as_slice()) {
                        if change_number != 0 {
                            meta.insert(id, (change_number, sha_arr));
                        }
                    }
                    unknown.insert(id);
                }
                ParsedApp::Rejected => {
                    // SHA-1-verified HTTP VDF returned an unusable/incomplete row:
                    // record as terminal (consistent with inline_rejected) so it
                    // never locks the catalog into transient retries.
                    counts.http_parse_rejected += 1;
                    if for_catalog && !unconfirmed_missing.conflict.contains(&id) {
                        terminal.insert_inline_rejected(id);
                    }
                }
                ParsedApp::AppIdMismatch => {
                    // Only AppIdMismatch remains non-terminal.
                    counts.appid_mismatch += 1;
                    counts.http_parse_rejected += 1;
                }
            },
            FetchHttpResult::TransportErr => {
                counts.http_failed += 1;
                counts.http_transport_err += 1;
            }
            FetchHttpResult::StatusErr => {
                counts.http_failed += 1;
                counts.http_status_err += 1;
            }
            FetchHttpResult::ShaMismatch => {
                counts.http_failed += 1;
                counts.http_sha_err += 1;
            }
            FetchHttpResult::InvalidInput => {
                counts.http_failed += 1;
            }
        }
    }
    counts.unknown += unknown.len();
    if for_catalog {
        let terminal_counts = terminal.counts();
        // Per-batch breakdown stays at debug; aggregate totals are logged once per pass.
        tracing::debug!(
            requested, inline, locators, verified_http = counts.verified_http,
            unknown = unknown.len(),
            terminal_denied_missing_token = terminal_counts.denied_missing_token,
            terminal_inline_rejected = terminal_counts.inline_rejected,
            ?counts, "PICS catalog batch response classification"
        );
    }
    (out, unknown, terminal, meta, unconfirmed_missing, counts)
}

/// Resolve app info and perform a targeted second retry for apps where CM
/// returned `access_token == 0` (`zero_tokens`) AND `missing_token == true`
/// with or without a public body. If the retry explicitly confirms a zero
/// token (or denial) and a matching `missing_token == true` row, classify into
/// `denied_missing_token` with structured diagnostics.
async fn resolve_app_info_with_zero_token_retry<RT, RTFut, RP, RPFut, F, Fut>(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    tokens: &HashMap<AppId, u64>,
    denied_tokens: &HashSet<AppId>,
    language: &str,
    for_catalog: bool,
    retry_tokens: RT,
    retry_product_info: RP,
    fetch: F,
) -> (
    Vec<OwnedApp>,
    BTreeSet<AppId>,
    TerminalRejections,
    BTreeMap<AppId, (u32, [u8; 20])>,
    TokenCounts,
    AppInfoCounts,
)
where
    RT: FnOnce(Vec<AppId>) -> RTFut + Send,
    RTFut: std::future::Future<Output = Result<(HashMap<AppId, u64>, HashSet<AppId>, TokenCounts)>> + Send,
    RP: FnOnce(Vec<AppId>, HashMap<AppId, u64>) -> RPFut + Send,
    RPFut: std::future::Future<Output = Result<Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>>> + Send,
    F: Fn(AppId, String, Vec<u8>) -> Fut + Send + Sync,
    Fut: std::future::Future<Output = FetchHttpResult> + Send,
{
    let (mut out, mut unknown, mut terminal, mut meta, unconfirmed_missing, mut counts) =
        resolve_app_info_rows_detailed(replies, language, for_catalog, denied_tokens, &HashSet::new(), &fetch).await;
    let mut extra_token_counts = TokenCounts::default();

    let mut zero_token_retry_ids: Vec<AppId> = unconfirmed_missing.unconfirmed
        .into_iter()
        .filter(|id| tokens.get(id) == Some(&0))
        .collect();
    zero_token_retry_ids.sort_unstable();

    if for_catalog && !zero_token_retry_ids.is_empty() {
        let retry_requested = zero_token_retry_ids.len();
        if let Ok((retry_toks, retry_denied, tok_counts)) = retry_tokens(zero_token_retry_ids.clone()).await {
            extra_token_counts.merge(&tok_counts);
            let confirmed_zero: HashSet<AppId> = zero_token_retry_ids
                .iter()
                .copied()
                .filter(|id| retry_toks.get(id) == Some(&0))
                .collect();
            if let Ok(retry_replies) = retry_product_info(zero_token_retry_ids, retry_toks).await {
                let (r_apps, r_unknown, mut r_terminal, r_meta, _, r_counts) = resolve_app_info_rows_detailed(
                    retry_replies,
                    language,
                    true,
                    &retry_denied,
                    &confirmed_zero,
                    &fetch,
                )
                .await;
                // First-pass public stubs retain their stronger NO-WIPE
                // provenance even if a subsequent explicit denial has no body.
                for id in &unconfirmed_missing.public_body {
                    if r_terminal.contains(id) { r_terminal.public_stub_denied.insert(*id); }
                }
                let zero_confirmed = r_counts.zero_token_denied_missing_token;
                counts.merge(&r_counts);
                let mut existing: HashSet<AppId> = out.iter().map(|a| a.app_id).collect();
                for app in r_apps {
                    if existing.insert(app.app_id) {
                        if LIBRARY_TYPES.contains(&app.kind.as_str()) {
                            terminal.remove_for_positive(&app.app_id);
                        } else {
                            terminal.remove(&app.app_id);
                        }
                        unknown.remove(&app.app_id);
                        out.push(app);
                    }
                }
                for id in r_unknown {
                    if !existing.contains(&id) {
                        terminal.remove(&id);
                        unknown.insert(id);
                    }
                }
                for (id, entry) in r_meta {
                    if existing.contains(&id) || unknown.contains(&id) {
                        meta.insert(id, entry);
                    }
                }
                let mut filtered_terminal = r_terminal;
                filtered_terminal.retain(|id| !existing.contains(id) && !unknown.contains(id));
                // Rejection filtering is separate from provenance. Only
                // positive library metadata can discharge it.
                for app in &out {
                    if LIBRARY_TYPES.contains(&app.kind.as_str()) {
                        filtered_terminal.clear_public_stub(&app.app_id);
                    }
                }
                terminal.extend(&filtered_terminal);
                if zero_confirmed > 0 {
                    tracing::info!(
                        retry_requested,
                        zero_token_denied_missing_token = zero_confirmed,
                        "PICS zero-token missing_token retry confirmed permanent CM token denial"
                    );
                }
            }
        }
    }

    (out, unknown, terminal, meta, extra_token_counts, counts)
}

#[cfg(test)]
type AppInfoLocator = (AppId, String, Vec<u8>);
type AppInfoLocatorWithChange = (AppId, String, Vec<u8>, u32);

#[derive(Debug, Default)]
struct AppInfoCounts {
    packets: usize, metadata_packets: usize, raw_rows: usize, foreign_rows: usize,
    distinct_matched_rows: usize, missing_token: usize, denied_missing_token: usize,
    zero_token_denied_missing_token: usize, conflicting_missing_token: usize,
    only_public: usize, inline: usize, locators: usize, verified_http: usize,
    unknown: usize, non_library_stubs: usize, inline_rejected: usize,
    appid_mismatch: usize,
    invalid_host: usize, no_host: usize, distinct_no_host: usize, invalid_sha: usize,
    request_host_reused: usize, http_failed: usize, http_transport_err: usize,
    http_status_err: usize, http_sha_err: usize, http_parse_rejected: usize,
}

impl AppInfoCounts {
    fn merge(&mut self, other: &Self) {
        self.packets += other.packets;
        self.metadata_packets += other.metadata_packets;
        self.raw_rows += other.raw_rows;
        self.foreign_rows += other.foreign_rows;
        self.distinct_matched_rows += other.distinct_matched_rows;
        self.missing_token += other.missing_token;
        self.denied_missing_token += other.denied_missing_token;
        self.zero_token_denied_missing_token += other.zero_token_denied_missing_token;
        self.conflicting_missing_token += other.conflicting_missing_token;
        self.only_public += other.only_public;
        self.inline += other.inline;
        self.locators += other.locators;
        self.verified_http += other.verified_http;
        self.unknown += other.unknown;
        self.non_library_stubs += other.non_library_stubs;
        self.inline_rejected += other.inline_rejected;
        self.appid_mismatch += other.appid_mismatch;
        self.invalid_host += other.invalid_host;
        self.no_host += other.no_host;
        self.distinct_no_host += other.distinct_no_host;
        self.invalid_sha += other.invalid_sha;
        self.request_host_reused += other.request_host_reused;
        self.http_failed += other.http_failed;
        self.http_transport_err += other.http_transport_err;
        self.http_status_err += other.http_status_err;
        self.http_sha_err += other.http_sha_err;
        self.http_parse_rejected += other.http_parse_rejected;
    }
}

// A host may be carried by another packet in the same CM job. Only reuse a
// single unambiguous, valid explicitly advertised host with the row's exact
// SHA; treat empty proto strings as omitted, and never inherit across
// requests, from an invalid non-empty host, or across mixed hosts.
fn shared_request_host(replies: &[CMsgClientPicsProductInfoResponse]) -> Option<String> {
    let mut host: Option<&str> = None;
    for value in replies.iter().filter_map(|r| r.http_host.as_deref()).filter(|h| !h.is_empty()) {
        if !is_valid_http_host(value) || host.is_some_and(|old| old != value) { return None; }
        host = Some(value);
    }
    host.map(str::to_owned)
}

#[cfg(test)]
fn app_info_rows(replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool) -> (Vec<OwnedApp>, Vec<AppInfoLocator>, BTreeSet<AppId>) {
    let (rows, locators, unknown, _, _) = app_info_rows_with_denied(replies, language, for_catalog, &HashSet::new());
    (rows, locators, unknown)
}

#[cfg(test)]
fn app_info_rows_counted(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool,
) -> (Vec<OwnedApp>, Vec<AppInfoLocator>, BTreeSet<AppId>, AppInfoCounts) {
    let (rows, locators, unknown, _, counts) = app_info_rows_with_denied(replies, language, for_catalog, &HashSet::new());
    (rows, locators, unknown, counts)
}

#[cfg(test)]
fn app_info_rows_with_denied(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str, for_catalog: bool, denied_tokens: &HashSet<AppId>,
) -> (Vec<OwnedApp>, Vec<AppInfoLocator>, BTreeSet<AppId>, TerminalRejections, AppInfoCounts) {
    let (out, remote, unknown, terminal, _meta, _unconfirmed, counts) =
        app_info_rows_with_policy(replies, language, for_catalog, denied_tokens, &HashSet::new());
    let locators = remote.into_iter().map(|(id, host, sha, _)| (id, host, sha)).collect();
    (out, locators, unknown, terminal, counts)
}

// A denial with a body is eligible only for an explicitly public, syntactically
// valid, uniquely appid-matching stub. Do not classify its body as OwnedApp.
fn public_denial_body_matches(id: AppId, buf: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(buf) else { return false };
    let Ok(kv) = vdf::parse(text.trim_end_matches('\0')) else { return false };
    let mut roots = kv.iter().filter(|(k, _)| k.eq_ignore_ascii_case("appinfo"));
    let Some(info) = roots.next().and_then(|(_, value)| value.as_obj()) else { return false };
    if roots.next().is_some() { return false; }
    let mut ids = info.iter().filter(|(k, _)| k.eq_ignore_ascii_case("appid"));
    ids.next().and_then(|(_, value)| value.as_str()).and_then(|v| v.parse::<AppId>().ok()) == Some(id)
        && id != 0 && ids.next().is_none()
}

#[derive(Default)]
struct MissingTokenEvidence {
    unconfirmed: HashSet<AppId>,
    public_body: HashSet<AppId>,
    conflict: HashSet<AppId>,
}

// Metadata-only responses confer no classification, but an authenticated
// same-request host+SHA locator can be fetched and verified like any other
// large PICS body. Never accept a metadata-only unknown marker as coverage.
fn app_info_rows_with_policy(
    replies: Vec<(HashSet<AppId>, Vec<CMsgClientPicsProductInfoResponse>)>,
    language: &str,
    for_catalog: bool,
    denied_tokens: &HashSet<AppId>,
    confirmed_zero_tokens: &HashSet<AppId>,
) -> (
    Vec<OwnedApp>,
    Vec<AppInfoLocatorWithChange>,
    BTreeSet<AppId>,
    TerminalRejections,
    BTreeMap<AppId, (u32, [u8; 20])>,
    MissingTokenEvidence,
    AppInfoCounts,
) {
    let mut out = Vec::new();
    let mut remote = Vec::new();
    let mut unknown = BTreeSet::new();
    let mut denied_missing = BTreeSet::new();
    let mut unconfirmed_missing = HashSet::new();
    let mut public_body = HashSet::new();
    let mut empty_missing = HashSet::new();
    let mut metadata_rows = HashSet::new();
    let mut public_body_hashes = HashMap::new();
    let mut differing_public_bodies = HashSet::new();
    let mut full_missing = HashSet::new();
    let mut full_not_missing = HashSet::new();
    let mut malformed_missing = HashSet::new();
    let mut zero_denied = HashSet::new();
    let mut no_host_ids = HashSet::new();
    let mut inline_rejected = BTreeSet::new();
    let mut non_library_stubs = BTreeSet::new();
    let mut meta: BTreeMap<AppId, (u32, [u8; 20])> = BTreeMap::new();
    let mut has_record = HashSet::new();
    let mut counts = AppInfoCounts::default();
    for (expected, replies) in replies {
        let shared = shared_request_host(&replies);
        for resp in replies {
            counts.packets += 1;
            let metadata = for_catalog && resp.meta_data_only();
            counts.metadata_packets += usize::from(metadata);
            if !metadata {
                unknown.extend(resp.unknown_appids.into_iter().filter(|id| expected.contains(id)));
            } else {
                metadata_rows.extend(resp.unknown_appids.into_iter().filter(|id| expected.contains(id)));
            }
            let packet_host = resp.http_host.as_deref().filter(|h| !h.is_empty());
            let omitted = packet_host.is_none();
            let host = match packet_host {
                Some(h) if is_valid_http_host(h) => Some(h.to_owned()),
                Some(_) => { counts.invalid_host += 1; None }
                None => shared.clone(),
            };
            for app in resp.apps {
                counts.raw_rows += 1;
                let id = app.appid();
                if id == 0 || !expected.contains(&id) { counts.foreign_rows += 1; continue; }
                has_record.insert(id);
                if metadata { metadata_rows.insert(id); }
                counts.only_public += usize::from(app.only_public());
                if for_catalog && app.only_public() { public_body.insert(id); }
                let change_number = app.change_number();
                if for_catalog && app.missing_token() {
                    counts.missing_token += 1;
                    if !metadata {
                        full_missing.insert(id);
                        if let Some(buf) = app.buffer.as_deref().filter(|b| !b.is_empty()) {
                            // Even malformed/public-body evidence stays out of normal
                            // ownership parsing and cannot be settled by a duplicate.
                            public_body.insert(id);
                            let digest: [u8; 20] = Sha1::digest(buf).into();
                            if public_body_hashes.insert(id, digest).is_some_and(|old| old != digest) {
                                differing_public_bodies.insert(id);
                            }
                            if !app.only_public() || !public_denial_body_matches(id, buf) {
                                malformed_missing.insert(id);
                                unconfirmed_missing.insert(id);
                                continue;
                            }
                        } else {
                            empty_missing.insert(id);
                            if app.only_public() { public_body.insert(id); }
                        }
                        if denied_tokens.contains(&id) {
                            denied_missing.insert(id);
                        } else if confirmed_zero_tokens.contains(&id) {
                            denied_missing.insert(id);
                            zero_denied.insert(id);
                        } else {
                            unconfirmed_missing.insert(id);
                        }
                    }
                    continue;
                }
                if !metadata { full_not_missing.insert(id); }
                // A public-only row is not owned catalog metadata even when
                // the server omitted or contradicted the missing bit.
                if for_catalog && app.only_public() {
                    public_body.insert(id);
                    unconfirmed_missing.insert(id);
                    continue;
                }
                let sha_opt = app.sha.filter(|sha| sha.len() == 20);
                let body = (!metadata).then_some(app.buffer.as_deref()).flatten().filter(|b| !b.is_empty());
                if let Some(buf) = body {
                    match classify_app_with_policy(id, String::from_utf8_lossy(buf).trim_end_matches('\0'), language, for_catalog) {
                        ParsedApp::App(a) => {
                            if change_number != 0 {
                                if let Some(ref sha_vec) = sha_opt {
                                    if let Ok(sha_arr) = <[u8; 20]>::try_from(sha_vec.as_slice()) {
                                        meta.insert(a.app_id, (change_number, sha_arr));
                                    }
                                }
                            }
                            out.push(a);
                        }
                        ParsedApp::NonLibraryStub => {
                            counts.non_library_stubs += 1;
                            if change_number != 0 {
                                if let Some(ref sha_vec) = sha_opt {
                                    if let Ok(sha_arr) = <[u8; 20]>::try_from(sha_vec.as_slice()) {
                                        meta.insert(id, (change_number, sha_arr));
                                    }
                                }
                            }
                            non_library_stubs.insert(id);
                        }
                        ParsedApp::Rejected => {
                            counts.inline_rejected += 1;
                            if for_catalog {
                                inline_rejected.insert(id);
                            }
                        }
                        ParsedApp::AppIdMismatch => {
                            counts.appid_mismatch += 1;
                        }
                    }
                } else if let Some(sha) = sha_opt {
                    if let Some(h) = host.clone() {
                        counts.request_host_reused += usize::from(omitted);
                        remote.push((id, h, sha, change_number));
                    } else { counts.no_host += 1; no_host_ids.insert(id); }
                } else { counts.invalid_sha += 1; }
            }
        }
    }
    counts.distinct_matched_rows = has_record.len();
    // Do not waste HTTP slots on an already decoded inline record or an
    // identical locator repeated in multiple packets.
    let inline: HashSet<_> = out.iter().map(|app| app.app_id).collect();
    let mut seen = HashSet::new();
    remote.retain(|locator| {
        !inline.contains(&locator.0) && seen.insert((locator.0, locator.1.clone(), locator.2.clone()))
    });
    let has_remote: HashSet<_> = remote.iter().map(|locator| locator.0).collect();
    let conflict: HashSet<_> = full_missing.iter().copied().filter(|id|
        malformed_missing.contains(id) || full_not_missing.contains(id) || unknown.contains(id)).collect();
    counts.conflicting_missing_token = conflict.len();
    unknown.retain(|id| !has_record.contains(id));
    unknown.extend(non_library_stubs.into_iter().filter(|id| !inline.contains(id) && !has_remote.contains(id) && !conflict.contains(id)));
    let mut terminal = TerminalRejections::default();
    // Carry even unconfirmed evidence out of this batch; it never enters the
    // known/terminal sets merely because a public body was present.
    terminal.public_stub_observed.extend(public_body.iter().copied());
    for id in denied_missing {
        if !inline.contains(&id) && !has_remote.contains(&id) && !unknown.contains(&id) && !conflict.contains(&id) {
            terminal.insert_denied_missing_token(id);
            if public_body.contains(&id) { terminal.public_stub_denied.insert(id); }
            // Only this final wire classification can emit evidence.
            if denied_tokens.contains(&id) && public_body_hashes.contains_key(&id)
                && !confirmed_zero_tokens.contains(&id) && !empty_missing.contains(&id)
                && !metadata_rows.contains(&id) && !differing_public_bodies.contains(&id)
                && !unconfirmed_missing.contains(&id) {
                terminal.fresh_explicit_public_denied.insert(id);
            }
            if zero_denied.contains(&id) { counts.zero_token_denied_missing_token += 1; }
        } else if !inline.contains(&id) && !has_remote.contains(&id) {
            unconfirmed_missing.insert(id);
        }
    }
    counts.denied_missing_token = terminal.denied_missing_token.len();
    for id in inline_rejected {
        if !inline.contains(&id) && !has_remote.contains(&id) && !unknown.contains(&id) && !conflict.contains(&id) {
            terminal.insert_inline_rejected(id);
        }
    }
    unconfirmed_missing.retain(|id| !inline.contains(id) && !has_remote.contains(id) && !unknown.contains(id) && !terminal.contains(id));
    // Distinct IDs, not packet/duplicate counts, are the throttle signal.
    counts.distinct_no_host = no_host_ids.iter().filter(|id| !inline.contains(id) && !has_remote.contains(id)
        && !full_missing.contains(id) && !unknown.contains(id) && !terminal.contains(id)).count();
    (out, remote, unknown, terminal, meta, MissingTokenEvidence { unconfirmed: unconfirmed_missing, public_body, conflict }, counts)
}

/// One app's whole PICS app info (the `appinfo` object), with its access token.
pub async fn raw_app_info(conn: &Connection, id: AppId) -> Option<vdf::Obj> {
    let tokens = app_tokens(conn, &[id]).await.unwrap_or_default();
    let req = CMsgClientPicsProductInfoRequest {
        apps: vec![c_msg_client_pics_product_info_request::AppInfo { appid: Some(id), access_token: tokens.get(&id).copied(), only_public_obsolete: None }],
        meta_data_only: Some(false),
        ..Default::default()
    };
    let http = pics_http();
    let replies = product_info(conn, &req).await.ok()?;
    let shared = shared_request_host(&replies);
    for resp in replies {
        let host = resp.http_host.clone().filter(|h| !h.is_empty()).or_else(|| shared.clone());
        if let Some(app) = resp.apps.into_iter().find(|a| a.appid() == id) {
            let text = match app.buffer.as_deref().filter(|b| !b.is_empty()) {
                Some(buf) => String::from_utf8_lossy(buf).into_owned(),
                None => fetch_http(&http, host.as_deref()?, id, app.sha.as_deref()?).await?,
            };
            return vdf::parse(text.trim_end_matches('\0')).ok()?.obj("appinfo").cloned();
        }
    }
    None
}

/// Names of any apps, from their public info (no ownership needed).
pub async fn names(conn: &Connection, ids: &[AppId]) -> Result<Vec<(AppId, String)>> {
    let apps = app_info(conn, ids, &HashMap::new()).await?;
    Ok(apps.into_iter().filter(|a| a.name != "Unknown").map(|a| (a.app_id, a.name)).collect())
}

/// `(dlc, parent game, name)` for the DLC among `ids`, from their public info.
pub async fn dlc_parents(conn: &Connection, ids: &[AppId]) -> Result<Vec<(AppId, AppId, String)>> {
    let apps = app_info(conn, ids, &HashMap::new()).await?;
    Ok(apps.into_iter().filter_map(|a| a.parent.map(|p| (a.app_id, p, a.name))).collect())
}

const MAX_PICS_COMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const MAX_PICS_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

fn pics_http() -> reqwest::Client {
    static HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        let mut builder = reqwest::Client::builder()
            .user_agent("Valve/Steam HTTP Client 1.0")
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(32);
        builder = match net::connection::resolve_steam_proxy() {
            net::connection::ProxyResolution::Direct => builder.no_proxy(),
            net::connection::ProxyResolution::Url(url) => match reqwest::Proxy::all(&url) {
                Ok(p) => builder.no_proxy().proxy(p),
                Err(_) => builder.no_proxy(),
            },
        };
        builder.build().unwrap_or_else(|_| crate::http())
    });
    HTTP.clone()
}

fn is_valid_http_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-')) {
        return false;
    }
    let name = match host.split_once(':') {
        Some((h, port)) => {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            if port.parse::<u16>().ok().is_none_or(|p| p == 0) {
                return false;
            }
            h
        }
        None => host,
    };
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return false;
    }
    name.split('.').all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

fn decode_and_verify_pics(bytes: &[u8], expected_sha: &[u8]) -> Option<String> {
    if expected_sha.len() != 20 {
        return None;
    }
    let mut decoded = Vec::new();
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut gz = flate2::read::GzDecoder::new(bytes).take((MAX_PICS_DECOMPRESSED_BYTES + 1) as u64);
        gz.read_to_end(&mut decoded).ok()?;
        if decoded.len() > MAX_PICS_DECOMPRESSED_BYTES {
            return None;
        }
    } else {
        if bytes.len() > MAX_PICS_DECOMPRESSED_BYTES {
            return None;
        }
        decoded.extend_from_slice(bytes);
    }

    // Valve's PICS `app.sha` is the 20-byte SHA-1 of the uncompressed VDF
    // payload without its trailing NUL byte (`decoded[..len-1]`), matching
    // inline `app.buffer`; also accept an exact SHA-1 match on the raw
    // `.txt.gz` stream or uncompressed bytes without a NUL terminator.
    let without_nul = decoded.strip_suffix(b"\0").unwrap_or(&decoded);
    let matches_sha = Sha1::digest(without_nul).as_slice() == expected_sha
        || Sha1::digest(&decoded).as_slice() == expected_sha
        || Sha1::digest(bytes).as_slice() == expected_sha;
    if !matches_sha {
        return None;
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

async fn fetch_http_once(http: &reqwest::Client, parsed: reqwest::Url, sha: &[u8]) -> (FetchHttpResult, bool) {
    let resp = match tokio::time::timeout(Duration::from_secs(20), http.get(parsed).send()).await {
        Ok(Ok(resp)) => resp,
        _ => return (FetchHttpResult::TransportErr, true),
    };
    if resp.url().scheme() != "https" {
        return (FetchHttpResult::InvalidInput, false);
    }
    let status = resp.status();
    if !status.is_success() {
        let retryable = status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error();
        return (FetchHttpResult::StatusErr, retryable);
    }
    if resp.content_length().is_some_and(|len| len > MAX_PICS_COMPRESSED_BYTES as u64) {
        return (FetchHttpResult::InvalidInput, false);
    }
    let mut resp = resp;
    let mut bytes = Vec::with_capacity(resp.content_length().unwrap_or(0).min(256 * 1024) as usize);
    loop {
        match tokio::time::timeout(Duration::from_secs(20), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if bytes.len().checked_add(chunk.len()).is_none_or(|n| n > MAX_PICS_COMPRESSED_BYTES) {
                    return (FetchHttpResult::InvalidInput, false);
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => break,
            _ => return (FetchHttpResult::TransportErr, true),
        }
    }
    match decode_and_verify_pics(&bytes, sha) {
        Some(text) => (FetchHttpResult::Ok(text), false),
        None => (FetchHttpResult::ShaMismatch, false),
    }
}

async fn fetch_http_classified(http: &reqwest::Client, host: &str, id: AppId, sha: &[u8]) -> FetchHttpResult {
    if sha.len() != 20 || !is_valid_http_host(host) {
        return FetchHttpResult::InvalidInput;
    }
    let sha_hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    let url = format!("https://{host}/appinfo/{id}/sha/{sha_hex}.txt.gz");
    let Ok(parsed) = reqwest::Url::parse(&url) else {
        return FetchHttpResult::InvalidInput;
    };
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return FetchHttpResult::InvalidInput;
    }
    let (outcome, retryable) = fetch_http_once(http, parsed.clone(), sha).await;
    if !retryable {
        return outcome;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    fetch_http_once(http, parsed, sha).await.0
}

async fn fetch_http(http: &reqwest::Client, host: &str, id: AppId, sha: &[u8]) -> Option<String> {
    match fetch_http_classified(http, host, id, sha).await {
        FetchHttpResult::Ok(text) => Some(text),
        _ => None,
    }
}

fn first_acquisition(packages: &BTreeMap<u32, Vec<AppId>>, created: &[(u32, u32)]) -> HashMap<AppId, u32> {
    let mut dates = HashMap::<AppId, u32>::new();
    for &(package, stamp) in created {
        if stamp == 0 { continue; }
        for &id in packages.get(&package).into_iter().flatten() {
            dates.entry(id).and_modify(|d| *d = (*d).min(stamp)).or_insert(stamp);
        }
    }
    dates
}

#[cfg(test)]
fn parse_app(id: AppId, text: &str) -> Option<OwnedApp> {
    parse_localized_app(id, text, "english")
}

#[cfg(test)]
fn parse_localized_app(id: AppId, text: &str, language: &str) -> Option<OwnedApp> {
    parse_app_with_policy(id, text, language, false)
}

enum ParsedApp {
    App(OwnedApp),
    NonLibraryStub,
    Rejected,
    AppIdMismatch,
}

#[cfg(test)]
fn parse_app_with_policy(id: AppId, text: &str, language: &str, for_catalog: bool) -> Option<OwnedApp> {
    match classify_app_with_policy(id, text, language, for_catalog) {
        ParsedApp::App(app) => Some(app),
        ParsedApp::NonLibraryStub | ParsedApp::Rejected | ParsedApp::AppIdMismatch => None,
    }
}

fn classify_app_with_policy(id: AppId, text: &str, language: &str, for_catalog: bool) -> ParsedApp {
    let Ok(kv) = vdf::parse(text) else { return ParsedApp::Rejected };
    classify_app_kv_with_policy(id, &kv, language, for_catalog)
}

fn classify_app_kv_with_policy(id: AppId, kv: &vdf::Obj, language: &str, for_catalog: bool) -> ParsedApp {
    let Some(info) = kv.obj("appinfo") else { return ParsedApp::Rejected };
    // Never relabel a verified body for a different app as the requested ID.
    if info.str("appid").is_some_and(|raw| raw.parse::<AppId>().ok() != Some(id)) {
        return ParsedApp::AppIdMismatch;
    }
    let Some(common) = info.obj("common") else {
        // Real Steam PICS contains depot-only and public_only stub entries
        // without a `common` block. Admit only well-formed entries that
        // explicitly match `appid` and carry another section; `record_catalog_apps`
        // still refuses to hide any previously visible library app.
        if for_catalog
            && info.str("appid").and_then(|raw| raw.parse::<AppId>().ok()) == Some(id)
            && info.0.len() >= 2
        {
            return ParsedApp::NonLibraryStub;
        }
        return ParsedApp::Rejected;
    };
    let name = common.obj("name_localized").and_then(|n| n.str(language))
        .filter(|n| !n.trim().is_empty()).or_else(|| common.str("name").filter(|n| !n.trim().is_empty()))
        .or_else(|| common.obj("name_localized").and_then(|n| n.str("english")).filter(|n| !n.trim().is_empty()));
    let kind = common.str("type").unwrap_or_default().to_lowercase();
    // A missing type or missing visible title is not complete metadata.
    // Literal names (including "Unknown") are still accepted if supplied.
    if for_catalog && kind.trim().is_empty() {
        // Valid appid-matching stubs whose `common` block has neither `type`
        // nor `name` (e.g. disabled/prerelease/depot-only stubs) are non-library
        // stubs rather than rejected rows.
        if name.is_none()
            && info.str("appid").and_then(|raw| raw.parse::<AppId>().ok()) == Some(id)
        {
            return ParsedApp::NonLibraryStub;
        }
        return ParsedApp::Rejected;
    }
    if for_catalog && LIBRARY_TYPES.contains(&kind.as_str()) && name.is_none() {
        return ParsedApp::Rejected;
    }
    let launch = info
        .path(&["config", "launch"])
        .map(|l| {
            l.iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    Some(LaunchOption {
                        executable: o.str("executable").unwrap_or_default().into(),
                        arguments: o.str("arguments").unwrap_or_default().into(),
                        working_dir: o.str("workingdir").unwrap_or_default().into(),
                        description: o.str("description").unwrap_or_default().into(),
                        os_list: o
                            .obj("config")
                            .and_then(|c| c.str("oslist"))
                            .unwrap_or_default()
                            .into(),
                        beta_key: o
                            .obj("config")
                            .and_then(|c| c.str("betakey"))
                            .unwrap_or_default()
                            .into(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let artwork = art_paths(common);
    let mut legacy_art = Vec::new();
    let mut seen_slots = HashSet::new();
    for locale in [language, "english", ""] {
        for item in artwork.iter().filter(|item| item.language == locale) {
            if let Some(file) = model::art::catalog_slot(&item.path)
                && seen_slots.insert(file) && item.path != file
            {
                legacy_art.push(item.path.clone());
            }
        }
    }
    let (supported_languages, denied_languages) = crate::game_language::declared(common);
    ParsedApp::App(OwnedApp {
        app_id: id,
        name: name.unwrap_or("Unknown").to_owned(),
        kind,
        launch,
        icon: common.str("icon").or(common.str("clienticon")).filter(|s| !s.is_empty()).map(String::from),
        parent: parse_parent_app(common),
        install_dir: info.path(&["config"]).and_then(|c| c.str("installdir")).unwrap_or_default().to_string(),
        install_script: info.path(&["extended"]).and_then(|e| e.str("installscript")).filter(|s| !s.is_empty()).map(String::from),
        depots: parse_depots(info),
        supported_languages,
        denied_languages,
        branches: parse_branches(info),
        cloud: parse_cloud(info),
        store_assets: !artwork.is_empty() || common.obj("header_image").is_some()
            || common.str("store_asset_mtime").is_some() || common.obj("library_assets").is_some(),
        art: legacy_art,
        artwork,
        logo_anchor: parse_library_logo_anchor(common),
        library_sort: model::LibrarySortMetadata {
            release: common.u64("steam_release_date").filter(|t| *t != 0),
            review_percent: common.u64("review_percentage").filter(|v| *v <= 100).map(|v| v as u8),
            metacritic: common.u64("metacritic_score").filter(|v| (1..=100).contains(v)).map(|v| v as u8),
            acquired: None,
        },
        categories: common.obj("category").map(|c| c.iter().filter_map(|(k, _)| k.strip_prefix("category_")?.parse().ok()).collect()).unwrap_or_default(),
        genres: common.obj("genres").map(|g| g.iter().filter_map(|(_, v)| v.as_str()?.parse().ok()).collect()).unwrap_or_default(),
        // Validate the independent category enums at their original u64 width.
        // Narrowing first would turn e.g. Deck 259 into Verified or SteamOS
        // 258 into Compatible; unknown values must remain Unknown.
        deck: common.obj("steam_deck_compatibility").and_then(|d| d.u64("category"))
            .filter(|v| *v <= 3).map(|v| v as u8).unwrap_or_default(),
        steamos_compat: common.obj("steamos_compatibility").and_then(|d| d.u64("category"))
            .filter(|v| *v <= 2).map(|v| v as u8).unwrap_or_default(),
    })
}

/// A missing or ambiguous parent cannot associate a DLC with a game. Check
/// the original width before publishing the ID; this is metadata, not ownership.
fn parse_parent_app(common: &vdf::Obj) -> Option<AppId> {
    let mut parents = common.iter().filter(|(key, _)| key.eq_ignore_ascii_case("parent"));
    let (_, value) = parents.next()?;
    let parent = value.as_str()?.trim().parse::<AppId>().ok()?;
    (parent != 0 && parents.next().is_none()).then_some(parent)
}

fn parse_library_logo_anchor(common: &vdf::Obj) -> Option<model::LibraryLogoAnchor> {
    use model::LibraryLogoAnchor::*;
    // Full app info nests this with the actual asset. Older compact metadata
    // sometimes only exposes library_assets/logo_position.
    [
        &["library_assets_full", "library_logo", "logo_position"][..],
        &["library_assets", "logo_position"][..],
    ].into_iter().find_map(|path| {
        let value = common.path(path)?.str("pinned_position")?.trim();
        match value.to_ascii_lowercase().as_str() {
            "bottomleft" => Some(BottomLeft),
            "centertop" | "topcenter" => Some(CenterTop),
            "centercenter" => Some(CenterCenter),
            "centerbottom" | "bottomcenter" => Some(CenterBottom),
            _ => None,
        }
    })
}

// Scalar artwork has no locale key. A recognized filename suffix carries its
// locale; an unknown suffix must never be mistaken for language-neutral art.
fn scalar_art_locale(path: &str, file: &str) -> Option<String> {
    let stem = path.rsplit('/').next()?.rsplit_once('.')?.0;
    let names: &[&str] = match file {
        "library_600x900.jpg" => model::art::PORTRAIT_STEMS,
        "header.jpg" => &["library_header", "header"],
        "library_hero.jpg" => &["library_hero"],
        "logo.png" => &["library_logo", "logo"],
        _ => return None,
    };
    let suffix = names.iter().copied().find_map(|name| {
        let rest = stem.strip_prefix(name)?;
        if rest.is_empty() { Some("") } else { rest.strip_prefix('_') }
    })?;
    if suffix.is_empty() || suffix == "2x" { return Some(String::new()); }
    let locale = suffix.strip_prefix("2x_").or_else(|| suffix.strip_suffix("_2x")).unwrap_or(suffix);
    let token = crate::game_language::canonical_token(locale)?;
    crate::game_language::platform_key(&token).then_some(token)
}

/// Keep the declared paths per slot and locale. Do not infer a default from
/// whichever translation happened to appear first in PICS.
fn art_paths(common: &vdf::Obj) -> Vec<model::art::CatalogPath> {
    use model::art::{CatalogPath, catalog_slot};
    fn collect(
        image: &vdf::Value, file: &str, store_asset_mtime: Option<u64>, double_density: bool,
        out: &mut Vec<CatalogPath>,
    ) {
        let mut add = |language: &str, path: &str| {
            if catalog_slot(path) == Some(file) {
                out.push(CatalogPath { language: language.into(), path: path.into(), double_density, store_asset_mtime });
            }
        };
        if let Some(path) = image.as_str() {
            if let Some(locale) = scalar_art_locale(path, file) { add(&locale, path); }
        } else if let Some(locales) = image.as_obj() {
            // Prefer a platform key over an alternate spelling in the same source.
            let mut aliases = Vec::new();
            for (key, value) in locales.iter() {
                let Some(path) = value.as_str() else { continue };
                let locale = key.to_ascii_lowercase();
                if locale == "default" {
                    add("", path);
                } else if crate::game_language::platform_key(&locale) {
                    add(&locale, path);
                } else if let Some(token) = crate::game_language::canonical_token(&locale)
                    && crate::game_language::platform_key(&token)
                {
                    aliases.push((token, path));
                }
            }
            for (token, path) in aliases { add(&token, path); }
        }
    }
    let mut paths = Vec::new();
    let store_asset_mtime = common.u64("store_asset_mtime").filter(|mtime| *mtime != 0);
    if let Some(header) = common.get("header_image") {
        collect(header, "header.jpg", store_asset_mtime, false, &mut paths);
    }
    for key in ["library_assets_full", "library_assets"] {
        let Some(assets) = common.obj(key) else { continue };
        for (asset, file) in [
            ("library_header", "header.jpg"),
            ("library_capsule", "library_600x900.jpg"),
            ("game_capsule", "library_600x900.jpg"),
            ("library_hero", "library_hero.jpg"),
            ("library_logo", "logo.png"),
        ] {
            if let Some(value) = assets.get(asset) {
                let low = value.get("image");
                let high = value.get("image2x");
                let high_alias = value.get("image_2x");
                if low.is_none() && high.is_none() && high_alias.is_none() {
                    collect(value, file, store_asset_mtime, false, &mut paths);
                } else {
                    if let Some(image) = low {
                        collect(image, file, store_asset_mtime, false, &mut paths);
                    }
                    let preferred_start = paths.len();
                    if let Some(image) = high {
                        collect(image, file, store_asset_mtime, true, &mut paths);
                    }
                    if let Some(image) = high_alias {
                        // A sparse image2x table wins only where it supplies a
                        // valid path for this slot and locale.
                        let mut fallback = Vec::new();
                        collect(image, file, store_asset_mtime, true, &mut fallback);
                        let preferred = &paths[preferred_start..];
                        fallback.retain(|entry| !preferred.iter().any(|p| p.language == entry.language));
                        paths.extend(fallback);
                    }
                }
            }
        }
    }
    paths
}

/// The `ufs` section: Steam Cloud quota, Auto-Cloud save folders, and
/// cross-platform `rootoverrides`.
///
/// Both Windows and Linux rules are preserved with their `platforms` tags so
/// `cloud::Target` can select the rule set matching the actual installed/launched
/// build (Proton vs native Linux) at sync time.
fn parse_cloud(info: &vdf::Obj) -> Option<model::CloudConfig> {
    let ufs = info.obj("ufs")?;
    let quota = ufs.u64("quota").unwrap_or(0);
    let save_files: Vec<model::SaveRule> = ufs
        .obj("savefiles")
        .map(|s| {
            s.iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    let platforms: Vec<String> = o
                        .obj("platforms")
                        .map(|p| {
                            p.iter()
                                .filter_map(|(_, v)| v.as_str().map(|s| s.trim().to_lowercase()))
                                .filter(|s| !s.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    let keep = platforms.is_empty()
                        || platforms.iter().any(|p| {
                            matches!(p.as_str(), "windows" | "linux" | "all")
                                || (cfg!(target_os = "macos") && p == "macos")
                        });
                    if !keep {
                        return None;
                    }
                    Some(model::SaveRule {
                        root: o.str("root").unwrap_or_default().to_string(),
                        path: o.str("path").unwrap_or_default().to_string(),
                        pattern: o.str("pattern").unwrap_or("*").to_string(),
                        recursive: o.str("recursive") == Some("1"),
                        platforms,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let root_overrides: Vec<model::RootOverride> = ufs
        .obj("rootoverrides")
        .map(|overrides| {
            overrides
                .iter()
                .filter_map(|(_, v)| {
                    let o = v.as_obj()?;
                    let root = o.str("root").unwrap_or_default().trim().to_string();
                    let os = o.str("os").unwrap_or_default().trim().to_lowercase();
                    let use_instead = o.str("useinstead").unwrap_or_default().trim().to_string();
                    if root.is_empty() || os.is_empty() || use_instead.is_empty() {
                        return None;
                    }
                    let os_compare = o.str("oscompare").unwrap_or("=").trim().to_string();
                    let add_path = o.str("addpath").unwrap_or_default().to_string();
                    let path_transforms = o
                        .obj("pathtransforms")
                        .map(|pts| {
                            pts.iter()
                                .filter_map(|(_, tv)| {
                                    let to = tv.as_obj()?;
                                    Some(model::PathTransform {
                                        find: to.str("find").unwrap_or_default().to_string(),
                                        replace: to.str("replace").unwrap_or_default().to_string(),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(model::RootOverride {
                        root,
                        os,
                        os_compare,
                        use_instead,
                        add_path,
                        path_transforms,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (quota > 0 || !save_files.is_empty() || !root_overrides.is_empty()).then_some(model::CloudConfig {
        quota,
        max_files: ufs.u64("maxnumfiles").unwrap_or(0) as u32,
        save_files,
        root_overrides,
    })
}

#[cfg(test)]
mod cloud_platform_tests {
    use super::parse_cloud;

    fn parse_rules(launch: &str) -> Vec<(String, Vec<String>)> {
        let data = r#""config" { "launch" { LAUNCH } }
            "ufs" { "savefiles" {
                "1" { "root" "LinuxHome" "platforms" { "1" "Linux" } }
                "2" { "root" "GameInstall" "platforms" { "1" "windows" } }
                "3" { "root" "SteamCloudDocuments" "platforms" { "1" "all" } }
                "4" { "root" "LinuxXdgDataHome" }
                "5" { "root" "MacHome" "platforms" { "1" "macos" } }
            } }"#.replace("LAUNCH", launch);
        parse_cloud(&vdf::parse(&data).unwrap())
            .unwrap()
            .save_files
            .into_iter()
            .map(|r| (r.root, r.platforms))
            .collect()
    }

    #[test]
    fn preserves_both_windows_and_linux_rules_with_platforms() {
        for launch in [
            r#""0" { "executable" "game" "config" { "oslist" "linux" } }"#,
            r#""0" { "executable" "game" "config" { "oslist" "linux" } }
               "1" { "executable" "game.exe" "config" { "oslist" "windows" } }"#,
            r#""0" { "executable" "game.exe" "config" { "oslist" "windows" } }"#,
        ] {
            let rows = parse_rules(launch);
            assert!(rows.iter().any(|(r, p)| r == "LinuxHome" && p == &vec!["linux".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "GameInstall" && p == &vec!["windows".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "SteamCloudDocuments" && p == &vec!["all".to_string()]));
            assert!(rows.iter().any(|(r, p)| r == "LinuxXdgDataHome" && p.is_empty()));
            if !cfg!(target_os = "macos") {
                assert!(!rows.iter().any(|(r, _)| r == "MacHome"));
            }
        }
    }

    #[test]
    fn parses_ufs_rootoverrides_with_addpath_and_pathtransforms() {
        let data = r#""ufs" {
            "quota" "10485760"
            "rootoverrides" {
                "0" {
                    "root" "WinMyDocuments"
                    "os" "Linux"
                    "oscompare" "="
                    "useinstead" "LinuxXdgDataHome"
                    "addpath" "VVVVVV/saves"
                    "pathtransforms" {
                        "0" {
                            "find" "My Games/VVVVVV"
                            "replace" ""
                        }
                    }
                }
            }
        }"#;
        let cfg = parse_cloud(&vdf::parse(data).unwrap()).unwrap();
        assert_eq!(cfg.root_overrides.len(), 1);
        let ov = &cfg.root_overrides[0];
        assert_eq!(ov.root, "WinMyDocuments");
        assert_eq!(ov.os, "linux");
        assert_eq!(ov.os_compare, "=");
        assert_eq!(ov.use_instead, "LinuxXdgDataHome");
        assert_eq!(ov.add_path, "VVVVVV/saves");
        assert_eq!(ov.path_transforms.len(), 1);
        assert_eq!(ov.path_transforms[0].find, "My Games/VVVVVV");
        assert_eq!(ov.path_transforms[0].replace, "");
    }
}

fn parse_depots(info: &vdf::Obj) -> Vec<model::DepotInfo> {
    let Some(depots) = info.obj("depots") else { return Vec::new() };
    depots
        .iter()
        .filter_map(|(id, v)| {
            let id: u32 = id.parse().ok()?;
            if id == 0 { return None; }
            let o = v.as_obj()?;
            // A malformed DLC reference must not become base content or a
            // different owned product via truncation. Keep shared references
            // out of the ordinary depot pool even if the source ID is broken.
            let mut refs = o.iter().filter(|(k, _)| k.eq_ignore_ascii_case("dlcappid"));
            let dlc_app = match refs.next() {
                None => None,
                Some((_, value)) => {
                    let dlc = value.as_str()?.trim().parse::<AppId>().ok()?;
                    if dlc == 0 || refs.next().is_some() { return None; }
                    Some(dlc)
                }
            };
            let config = o.obj("config");
            let c = |k: &str| config.and_then(|c| c.str(k)).unwrap_or_default().to_string();
            let mut manifests = Vec::new();
            if let Some(m) = o.obj("manifests") {
                for (branch, val) in m.iter() {
                    // New format: { "gid": .., "size": .. }; old: plain gid.
                    // Preserve declared branch entries even when gid is 0 or
                    // malformed so exact-branch beta checks distinguish a
                    // zero/invalid manifest from a missing branch entry.
                    let (gid, size) = match val {
                        vdf::Value::Obj(x) => (x.u64("gid").unwrap_or(0), x.u64("size").unwrap_or(0)),
                        vdf::Value::Str(s) => (s.trim().parse().unwrap_or(0), 0),
                    };
                    manifests.push((branch.to_string(), gid, size));
                }
            }
            Some(model::DepotInfo {
                id,
                os: c("oslist"),
                arch: c("osarch"),
                language: c("language"),
                realm: c("realm"),
                low_violence: c("lowviolence") == "1",
                dlc_app,
                shared_install: o.get("depotfromapp").is_some() || o.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("sharedinstall") && v.as_str().map(str::trim) != Some("0")
                }),
                manifests,
            })
        })
        .collect()
}

/// A branch name may be presented but never used as a path, shell input or
/// authorization by itself. The private-beta response is metadata only.
pub(crate) fn valid_private_beta_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 127 && name != "." && name != ".."
        && !name.eq_ignore_ascii_case("public")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn branch_pwd_required(o: &vdf::Obj) -> bool {
    o.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("pwdrequired")
            && v.as_str().is_some_and(|raw| {
                let trimmed = raw.trim();
                trimmed.eq_ignore_ascii_case("true")
                    || trimmed.parse::<i128>().is_ok_and(|n| n != 0)
            })
    })
}

fn parse_branches(info: &vdf::Obj) -> Vec<model::Branch> {
    let Some(branches) = info.path(&["depots", "branches"]) else { return Vec::new() };
    let mut out: Vec<model::Branch> = branches
        .iter()
        .filter_map(|(name, v)| {
            let o = v.as_obj()?;
            Some(model::Branch {
                name: name.to_string(),
                description: o.str("description").unwrap_or_default().to_string(),
                build_id: o.u64("buildid").unwrap_or(0),
                updated: o.u64("timeupdated").unwrap_or(0),
                password: branch_pwd_required(o),
            })
        })
        .collect();
    out.sort_by_key(|b| (b.name != "public", std::cmp::Reverse(b.updated)));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn w53_m48o_dlc_parent_projection_stays_unknown_until_valid_metadata() {
        const BASE: u32 = 5101;
        const DLC: u32 = 5202;
        let parse = |language: &str, parent: &str, catalog| {
            let text = format!(r#""appinfo" {{ "appid" "{DLC}" "common" {{
                "name" "Default DLC" "type" "DLC" {parent}
                "name_localized" {{ "english" "DLC in English" "schinese" "DLC in Chinese" }}
            }} }}"#);
            super::parse_app_with_policy(DLC, &text, language, catalog).unwrap()
        };
        // Both streaming PICS and the owned-catalog parser share the same projection.
        for catalog in [true, false] {
            for language in ["english", "schinese"] {
                for bad in ["", r#""parent" "0""#, r#""parent" "invalid""#,
                    r#""parent" { "appid" "5101" }"#,
                    r#""parent" "4294972397""#,
                    r#""parent" "5101" "PARENT" "5102""#,
                ] {
                    let row = parse(language, bad, catalog);
                    assert!(row.is_dlc());
                    assert_eq!(row.parent, None, "{language}: {bad}");
                }
                let row = parse(language, r#""parent" " 5101 ""#, catalog);
                assert_eq!((row.app_id, row.parent), (DLC, Some(BASE)));
                assert_eq!(row.name, if language == "english" { "DLC in English" } else { "DLC in Chinese" });
                assert_eq!(parse(language, r#""parent" "4294967295""#, catalog).parent, Some(u32::MAX));
            }
        }
    }

    #[test]
    fn w53_m48o_previous_parent_projection_refetches_without_touching_membership() {
        use super::*;
        let mut cache = Cache {
            parse_version: PREVIOUS_PARSE_VERSION + 20,
            change_number: 72,
            packages: BTreeMap::from([(90, vec![5101, 5202])]),
            apps: vec![
                parse_app(5101, r#""appinfo" {"appid" "5101" "common" {"name" "Base" "type" "Game"}}"#).unwrap(),
                parse_app(5202, r#""appinfo" {"appid" "5202" "common" {"name" "DLC" "type" "DLC" "parent" "5101"}}"#).unwrap(),
            ],
            ..Default::default()
        };
        cache = compatible_cache(cache).unwrap();
        assert_eq!(take_legacy_app_projections(&mut cache), HashSet::from([5202]));
        assert_eq!(cache.change_number, 72);
        assert_eq!(cache.packages.get(&90), Some(&vec![5101, 5202]));
        assert_eq!(cache.apps.len(), 2);
        assert!(take_legacy_app_projections(&mut cache).is_empty());
    }

    #[test]
    fn w112_public_denial_is_explicit_unique_matching_not_ownership_or_unknown() {
        use super::*;
        use c_msg_client_pics_product_info_response::AppInfo;
        let stub = |id, body: &str| AppInfo { appid: Some(id), missing_token: Some(true), only_public: Some(true), buffer: Some(body.as_bytes().to_vec()), ..Default::default() };
        let same = r#""appinfo" { "appid" "7101" "common" { "name" "Public fixture" "type" "Game" } }"#;
        let rows = vec![
            stub(7101,same), stub(7101,same), // duplicate counts once
            stub(7102,r#""appinfo" { "appid" "7102" "common" {} }"#), // unconfirmed
            stub(7103,r#""appinfo" { "appid" "7103" "common" {} }"#), // explicit retry zero
            stub(7104,r#""appinfo" { "appid" "9999" "common" {} }"#),
            stub(7105,r#""appinfo" { "appid" "7105" "appid" "7105" "common" {} }"#),
            stub(7106,r#""appinfo" { "appid" "7106" "common" {} }"#), // contrary unknown marker
            stub(7107,r#""appinfo" { "appid" "7107" "common" {} }"#),
            AppInfo { appid:Some(7107), sha:Some(vec![1;20]), ..Default::default() }, // contrary non-missing row
            AppInfo { appid:Some(7104), missing_token:Some(true), ..Default::default() }, // malformed duplicate cannot settle
            stub(7110,r#""appinfo" { "appid" "7110" "common" {} }"#), // unrequested
        ];
        let req= (7101..=7107).collect();
        let resp=CMsgClientPicsProductInfoResponse {apps:rows,unknown_appids:vec![7106],..Default::default()};
        let (apps,remote,unknown,terminal,meta,missing,counts)=app_info_rows_with_policy(
            vec![(req,vec![resp])], "english", true, &HashSet::from([7101,7104,7105,7106,7107,7110]), &HashSet::from([7103]));
        assert!(apps.is_empty() && remote.is_empty() && unknown.is_empty() && meta.is_empty());
        assert_eq!(terminal.denied_missing_token,BTreeSet::from([7101,7103]));
        assert_eq!(terminal.public_stub_denied,BTreeSet::from([7101,7103]));
        assert_eq!(counts.denied_missing_token,2);
        assert_eq!(counts.zero_token_denied_missing_token,1);
        assert_eq!(missing.unconfirmed,HashSet::from([7102,7104,7105,7106,7107]));
        assert_eq!(counts.foreign_rows,1);
        assert_eq!(counts.distinct_no_host,0,"contrary missing-token row is not throttle evidence");
    }

    #[test]
    fn w112_public_denial_cannot_certify_previous_visible_app_even_under_no_wipe_bound() {
        use super::*;
        use super::cache_tests::app;
        let previous: HashSet<AppId>=(1..=200).collect();
        let licenses=[(1,0)];
        let mut terminal=TerminalRejections::default();
        terminal.insert_denied_missing_token(200);
        terminal.public_stub_denied.insert(200);
        let mut cache=Cache { packages:BTreeMap::from([(1,(1..=200).collect())]), apps:(1..200).map(app).collect(),..Default::default() };
        record_catalog_apps_with_terminal(&mut cache,vec![],BTreeSet::new(),terminal,&previous);
        let gaps=Gaps::for_refresh(&cache,&licenses,&previous,&HashSet::new());
        assert!(!gaps.is_empty() && gaps.apps.contains(&200) && gaps.unexplained_previous.contains(&200));
        assert_eq!(gaps.terminal_rejections().denied_missing_token,0);
        assert!(!gaps.preserves(&[app(200)],&cache.apps));
        let encoded=serde_json::to_string(&cache).unwrap();
        let decoded:Cache=serde_json::from_str(&encoded).unwrap();
        assert!(!Gaps::for_refresh(&decoded,&licenses,&previous,&HashSet::new()).is_empty());
        let unseen_previous:HashSet<_>=(1..200).collect();
        assert!(Gaps::for_refresh(&decoded,&licenses,&unseen_previous,&HashSet::new()).is_empty());
        record_catalog_apps_with_terminal(&mut cache,vec![app(200)],BTreeSet::new(),TerminalRejections::default(),&previous);
        assert!(Gaps::for_refresh(&cache,&licenses,&previous,&HashSet::new()).is_empty());
        assert!(cache.terminal_rejections.public_stub_denied.is_empty());
    }

    #[tokio::test]
    async fn w112_missing_retry_token_is_not_zero_and_public_provenance_survives_empty_denial() {
        use super::*;
        use c_msg_client_pics_product_info_response::AppInfo;
        let stub=|id| AppInfo {appid:Some(id),missing_token:Some(true),only_public:Some(true),
            buffer:Some(format!(r#""appinfo" {{ "appid" "{id}" "common" {{}} }}"#).into_bytes()),..Default::default()};
        let first=CMsgClientPicsProductInfoResponse {apps:vec![stub(7201),stub(7202)],..Default::default()};
        let (apps,unknown,terminal,_,_,_)=resolve_app_info_with_zero_token_retry(
            vec![(HashSet::from([7201,7202]),vec![first])],&HashMap::from([(7201,0),(7202,0)]),&HashSet::new(),"english",true,
            |_|async {Ok((HashMap::from([(7202,0)]),HashSet::new(),TokenCounts::default()))},
            |_,_|async {Ok(vec![(HashSet::from([7201,7202]),vec![CMsgClientPicsProductInfoResponse {
                apps:vec![AppInfo {appid:Some(7201),missing_token:Some(true),..Default::default()},
                    AppInfo {appid:Some(7202),missing_token:Some(true),..Default::default()}],..Default::default()}])])},
            |_,_,_|async {FetchHttpResult::TransportErr}).await;
        assert!(apps.is_empty() && unknown.is_empty());
        assert_eq!(terminal.denied_missing_token,BTreeSet::from([7202]));
        assert_eq!(terminal.public_stub_denied,BTreeSet::from([7202]));
    }

    #[tokio::test]
    async fn w112_adaptive_stalled_high_no_host_stops_before_full_wave_and_preserves_gaps() {
        use super::*;
        use super::cache_tests::app;
        use std::sync::atomic::{AtomicUsize,Ordering};
        let ids:Vec<AppId>=(1..=1000).collect();
        let mut cache=Cache {packages:BTreeMap::from([(1,ids.clone())]),apps:vec![app(1)],..Default::default()};
        let calls=AtomicUsize::new(0);
        retry_catalog_gaps_adaptive_detailed(&mut cache,&[(1,0)],&HashSet::from([1]),Duration::ZERO,||false,
            |_|async {panic!("package already available")},
            |chunk| {calls.fetch_add(1,Ordering::SeqCst); async move {
                Ok(CatalogBatchReply {counts:AppInfoCounts {no_host:chunk.len()*3,distinct_no_host:chunk.len(),..Default::default()},..Default::default()})
            }}).await.unwrap();
        assert!(calls.load(Ordering::SeqCst)<=3,"must stop after first completed parallel window");
        let gaps=Gaps::for_refresh(&cache,&[(1,0)],&HashSet::from([1]),&HashSet::new());
        assert_eq!(gaps.transient_missing_apps(),999);
        assert_eq!(cache.apps.len(),1);
        assert!(!stalled_no_host(100,49,false));
        assert!(!stalled_no_host(100,99,true));
        assert!(stalled_no_host(100,50,false));
    }


    #[tokio::test]
    async fn w113_unconfirmed_public_stub_survives_adaptive_empty_denial_and_no_wipe() {
        use super::*;
        use super::cache_tests::app;
        use c_msg_client_pics_product_info_response::AppInfo;
        let previous: HashSet<AppId> = (1..=200).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, (1..=200).collect())]),
            apps: (1..200).map(app).collect(),
            ..Default::default()
        };
        let stub = AppInfo { appid: Some(200), missing_token: Some(true), only_public: Some(true),
            buffer: Some(br#""appinfo" { "appid" "200" "common" {} }"#.to_vec()), ..Default::default() };
        let first = CMsgClientPicsProductInfoResponse { apps: vec![stub], ..Default::default() };
        let (apps, unknown, terminal, meta, _, _) = resolve_app_info_with_zero_token_retry(
            vec![(HashSet::from([200]), vec![first])], &HashMap::from([(200, 0)]),
            &HashSet::new(), "english", true,
            |_| async { Ok((HashMap::new(), HashSet::new(), TokenCounts::default())) },
            |_, _| async { Ok(vec![(HashSet::from([200]), vec![CMsgClientPicsProductInfoResponse {
                apps: vec![AppInfo { appid: Some(200), missing_token: Some(true), ..Default::default() }],
                ..Default::default()
            }])]) },
            |_, _, _| async { FetchHttpResult::TransportErr },
        ).await;
        assert!(apps.is_empty() && unknown.is_empty() && terminal.is_empty());
        assert!(terminal.has_public_stub(&200));
        record_catalog_apps_with_meta(&mut cache, apps, unknown, terminal, meta, &previous);
        // No terminal coverage, but the independently observed provenance is
        // serialized (in-memory here, never a real incomplete checkpoint).
        assert!(Gaps::from_cache(&cache, &licenses).apps.contains(&200));
        let mut cache: Cache = serde_json::from_str(&serde_json::to_string(&cache).unwrap()).unwrap();
        assert!(cache.terminal_rejections.has_public_stub(&200));
        assert!(!cache.terminal_rejections.contains(&200));

        retry_catalog_gaps_adaptive_detailed(&mut cache, &licenses, &previous, Duration::ZERO,
            || false, |_| async { panic!("package is already available") },
            |chunk| async move {
                assert_eq!(chunk, vec![200]);
                let resp = CMsgClientPicsProductInfoResponse {
                    apps: vec![AppInfo { appid: Some(200), missing_token: Some(true), ..Default::default() }],
                    ..Default::default()
                };
                let (apps, _, unknown, terminal, meta, _, counts) = app_info_rows_with_policy(
                    vec![(HashSet::from([200]), vec![resp])], "english", true,
                    &HashSet::from([200]), &HashSet::new());
                assert_eq!(terminal.counts().denied_missing_token, 1);
                assert!(!terminal.has_public_stub(&200), "the later wire reply alone has no body");
                Ok(CatalogBatchReply { apps, unknown, terminal, meta, counts, ..Default::default() })
            }).await.unwrap();
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert_eq!(cache.apps.len(), 199);
        assert!(!gaps.is_empty() && gaps.apps.contains(&200) && gaps.unexplained_previous.contains(&200));
        assert!(!gaps.preserves(&[app(200)], &cache.apps), "cannot publish a complete replacement or checkpoint");
        assert!(cache.terminal_rejections.has_public_stub(&200));
        assert!(cache.terminal_rejections.public_stub_denied.contains(&200));

        // A genuinely usable positive row discharges the protection and
        // completes the same membership without relaxing access-token rules.
        record_catalog_apps_with_meta(&mut cache, vec![app(200)], BTreeSet::new(),
            TerminalRejections::default(), BTreeMap::new(), &previous);
        assert!(!cache.terminal_rejections.has_public_stub(&200));
        assert!(Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new()).is_empty());
    }

    #[test]
    fn w113_public_stub_provenance_survives_refetch_migration_and_verified_revoke_only() {
        use super::*;
        use super::cache_tests::app;
        let legacy: Cache = serde_json::from_str(r#"{"terminal_rejections":{"denied_missing_token":[6],"public_stub_denied":[6]}}"#).unwrap();
        assert!(legacy.terminal_rejections.public_stub_observed.is_empty());
        assert!(legacy.terminal_rejections.has_public_stub(&6));
        let old_unmarked: Cache = serde_json::from_str(r#"{"terminal_rejections":{"denied_missing_token":[7]}}"#).unwrap();
        assert!(!old_unmarked.terminal_rejections.has_public_stub(&7));

        let mut cache = Cache { parse_version: PREVIOUS_PARSE_VERSION,
            packages: BTreeMap::from([(1, vec![5, 6, 7])]), apps: vec![app(5)],
            terminal_rejections: legacy.terminal_rejections, ..Default::default() };
        cache.terminal_rejections.public_stub_observed.insert(7);
        let mut cache = compatible_cache(cache).unwrap();
        assert!(cache.terminal_rejections.is_empty(), "provenance alone is not terminal coverage");
        assert!(cache.terminal_rejections.has_public_stub(&6) && cache.terminal_rejections.has_public_stub(&7));
        let previous = HashSet::from([5, 6, 7]);
        let _ = prepare_incremental_app_fetch(&mut cache, &HashSet::from([6,7]), &previous);
        assert!(cache.terminal_rejections.has_public_stub(&6) && cache.terminal_rejections.has_public_stub(&7));
        let before = BTreeMap::from([(1,vec![5,6,7])]);
        let uncertain = withdrawn_apps(&before, &BTreeMap::new(), &[(1,0)]);
        assert!(uncertain.is_empty());
        cache.terminal_rejections.clear_withdrawn_public_stubs(&uncertain);
        assert!(cache.terminal_rejections.has_public_stub(&6) && cache.terminal_rejections.has_public_stub(&7));
        let proven = withdrawn_apps(&before, &BTreeMap::from([(1,vec![5,7])]), &[(1,0)]);
        assert_eq!(proven, HashSet::from([6]));
        cache.terminal_rejections.clear_withdrawn_public_stubs(&proven);
        assert!(!cache.terminal_rejections.has_public_stub(&6) && cache.terminal_rejections.has_public_stub(&7));
        let encoded = serde_json::to_string(&cache).unwrap();
        assert!(encoded.contains("public_stub_observed"));
        let decoded: Cache = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.terminal_rejections.has_public_stub(&7));
    }

    #[tokio::test]
    async fn w113_protected_empty_denial_cannot_mask_no_host_backoff() {
        use super::*;
        use super::cache_tests::app;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut cache = Cache { packages: BTreeMap::from([(1, (1..=1000).collect())]),
            apps: vec![app(1)], ..Default::default() };
        cache.terminal_rejections.public_stub_observed.insert(2);
        let previous = HashSet::from([1,2]);
        let calls = AtomicUsize::new(0);
        retry_catalog_gaps_adaptive_detailed(&mut cache, &[(1,0)], &previous, Duration::ZERO,
            || false, |_| async { panic!("package is already available") },
            |chunk| {
                calls.fetch_add(1,Ordering::SeqCst);
                async move {
                    let mut terminal = TerminalRejections::default();
                    if chunk.contains(&2) { terminal.insert_denied_missing_token(2); }
                    let no_host = chunk.len() - terminal.counts().total();
                    Ok(CatalogBatchReply { terminal, counts: AppInfoCounts { no_host, distinct_no_host: no_host,
                        ..Default::default() }, ..Default::default() })
                }
            }).await.unwrap();
        assert!(calls.load(Ordering::SeqCst) <= 3, "protected negative is not progress");
        let gaps = Gaps::for_refresh(&cache, &[(1,0)], &previous, &HashSet::new());
        assert_eq!(gaps.transient_missing_apps(),999);
        assert!(gaps.unexplained_previous.contains(&2));
        assert!(cache.terminal_rejections.has_public_stub(&2));
        assert_eq!(cache.apps.len(), 1);
    }

    #[tokio::test]
    async fn w113_no_host_backoff_uses_recent_windows_after_real_progress() {
        use super::*;
        use super::cache_tests::app;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut cache = Cache { packages: BTreeMap::from([(1, (1..=1000).collect())]),
            apps: vec![app(1)], ..Default::default() };
        let ids: Vec<_> = (2..=1000).collect();
        let calls = AtomicUsize::new(0);
        let pass = fetch_catalog_batches_counted_policy(&mut cache,&ids,&HashSet::from([1]),
            100,2,Some(1),true, |chunk| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    let apps: Vec<_> = chunk.iter().copied().filter(|id| *id == 2).map(app).collect();
                    let no_host = chunk.len() - apps.len();
                    Ok(CatalogBatchReply {apps, counts: AppInfoCounts { no_host, distinct_no_host:no_host,
                        ..Default::default() }, ..Default::default() })
                }
            }).await;
        assert!(pass.made_progress && pass.stopped_for_no_host);
        assert!(calls.load(Ordering::SeqCst) <= 5, "early success must not mask the next blocked window");
        assert_eq!(cache.apps.len(),2);
        assert_eq!(Gaps::from_cache(&cache,&[(1,0)]).transient_missing_apps(),998);
    }


    fn w115_public_reply(
        id: super::AppId, missing: Option<bool>, only_public: bool, body: Option<Vec<u8>>,
        explicit: bool, zero: bool,
    ) -> super::CatalogBatchReply {
        use super::*;
        use c_msg_client_pics_product_info_response::AppInfo;
        let response = CMsgClientPicsProductInfoResponse { apps: vec![AppInfo {
            appid: Some(id), missing_token: missing, only_public: Some(only_public),
            buffer: body, ..Default::default()
        }], ..Default::default() };
        let denied = if explicit { HashSet::from([id]) } else { HashSet::new() };
        let zeros = if zero { HashSet::from([id]) } else { HashSet::new() };
        let (apps, locators, unknown, terminal, meta, _, counts) = app_info_rows_with_policy(
            vec![(HashSet::from([id]), vec![response])], "english", true, &denied, &zeros);
        assert!(locators.is_empty());
        CatalogBatchReply { apps, unknown, terminal, meta, counts, ..Default::default() }
    }

    fn w115_body(id: super::AppId) -> Vec<u8> {
        format!(r#""appinfo" {{ "appid" "{id}" "common" {{ "name" "Public fixture" "type" "Game" }} "depots" {{ "branches" {{ "public" {{ "buildid" "1" }} }} }} }}"#).into_bytes()
    }

    fn w115_clean(id: super::AppId) -> super::CatalogBatchReply {
        w115_public_reply(id, Some(true), true, Some(w115_body(id)), true, false)
    }

    fn w115_cache(total: super::AppId) -> super::Cache {
        use super::*;
        Cache { packages: BTreeMap::from([(1, (1..=total).collect())]),
            public_confirmation: Some(PublicConfirmation::new(&BTreeSet::new())),
            ..Default::default() }
    }

    #[tokio::test]
    async fn w115_21074_previous_two_public_three_inline_reconfirm_once() {
        use super::*;
        use super::cache_tests::app;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let previous: HashSet<AppId> = (1..=21_074).collect();
        let ids: Vec<AppId> = (1..=21_468).collect();
        let licenses = [(1, 0)];
        let mut cache = w115_cache(21_468);
        let reply = |chunk: Vec<AppId>| async move {
            let mut rows = CatalogBatchReply::default();
            for id in chunk {
                match id {
                    1..=21_069 => rows.apps.push(app(id)),
                    21_070..=21_071 | 21_075..=21_276 => {
                        let mut clean = w115_clean(id).terminal;
                        rows.terminal.denied_missing_token.append(&mut clean.denied_missing_token);
                        rows.terminal.public_stub_denied.append(&mut clean.public_stub_denied);
                        rows.terminal.public_stub_observed.append(&mut clean.public_stub_observed);
                        rows.terminal.fresh_explicit_public_denied.append(&mut clean.fresh_explicit_public_denied);
                    }
                    21_072..=21_074 => rows.terminal.insert_inline_rejected(id),
                    _ => { rows.unknown.insert(id); }
                }
            }
            Ok(rows)
        };
        fetch_catalog_batches_counted(&mut cache, &ids, &previous, 200, 4, &reply).await;
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert_eq!(gaps.apps, (21_070..=21_074).collect::<HashSet<_>>());
        assert_eq!(gaps.unexplained_previous.len(), 5);
        assert_eq!(gaps.terminal_rejections().denied_missing_token, 202);
        assert_eq!(gaps.terminal_rejections().inline_rejected, 0);
        cache.terminal_rejections.retain(|id| !gaps.apps.contains(id));
        let calls = AtomicUsize::new(0);
        retry_catalog_gaps_adaptive_detailed(&mut cache, &licenses, &previous, Duration::ZERO,
            || false, |_| async { panic!("package already verified") }, |chunk| {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(chunk, (21_070..=21_074).collect::<Vec<_>>());
                reply(chunk)
            }).await.unwrap();
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(gaps.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(cache.apps.len(), 21_069);
        assert_eq!(gaps.terminal_rejections().denied_missing_token, 204);
        assert_eq!(gaps.terminal_rejections().inline_rejected, 3);
        assert!(cache.apps.iter().all(|a| a.app_id <= 21_069));
        let encoded = serde_json::to_string(&cache).unwrap();
        assert!(!encoded.contains("public_confirmation") && !encoded.contains("fresh_explicit_public_denied"));
        let decoded: Cache = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.public_confirmation.is_none());
        assert!(!Gaps::for_refresh(&decoded, &licenses, &previous, &HashSet::new()).is_empty(),
            "complete proof is not transferable into a new refresh");
    }

    #[tokio::test]
    async fn w115_same_batch_and_legacy_cache_do_not_supply_second_witness() {
        use super::*;
        use super::cache_tests::app;
        use c_msg_client_pics_product_info_response::AppInfo;
        let previous: HashSet<AppId> = (1..=100).collect();
        let mut cache = w115_cache(100);
        cache.apps = (1..100).map(app).collect();
        let reply = |_| async {
            let row = AppInfo { appid: Some(100), missing_token: Some(true), only_public: Some(true),
                buffer: Some(w115_body(100)), ..Default::default() };
            let (apps, _, unknown, terminal, meta, _, counts) = app_info_rows_with_policy(
                vec![(HashSet::from([100]), vec![CMsgClientPicsProductInfoResponse {
                    apps: vec![row.clone(), row], ..Default::default()
                }])], "english", true, &HashSet::from([100]), &HashSet::new());
            assert_eq!(terminal.fresh_explicit_public_denied.len(), 1);
            Ok(CatalogBatchReply { apps, unknown, terminal, meta, counts, ..Default::default() })
        };
        fetch_catalog_batches_counted(&mut cache, &[100], &previous, 1, 1, &reply).await;
        assert!(cache.blocks_previous_settlement(&100));
        assert!(!Gaps::for_refresh(&cache, &[(1,0)], &previous, &HashSet::new()).is_empty());
        let encoded = serde_json::to_string(&cache).unwrap();
        let mut decoded: Cache = serde_json::from_str(&encoded).unwrap();
        let prior = decoded.terminal_rejections.public_stub_provenance();
        decoded.public_confirmation = Some(PublicConfirmation::new(&prior));
        decoded.terminal_rejections.retain(|id| *id != 100);
        // Only a retry on a new refresh: even valid duplicated current rows cannot settle.
        fetch_catalog_batches_counted_policy(&mut decoded, &[100], &previous, 1, 1, Some(1), true, &reply).await;
        assert!(decoded.blocks_previous_settlement(&100));
        assert!(!Gaps::for_refresh(&decoded, &[(1,0)], &previous, &HashSet::new()).is_empty());
        // No authenticated refresh proof: equal wire batches still cannot retire the row.
        cache.public_confirmation = None;
        fetch_catalog_batches_counted_policy(&mut cache, &[100], &previous, 1, 1, Some(1), true, &reply).await;
        assert!(cache.blocks_previous_settlement(&100));
    }

    #[tokio::test]
    async fn w115_poisoned_or_missing_retry_cannot_be_laundered_by_clean_denials() {
        use super::*;
        use super::cache_tests::app;
        let previous: HashSet<AppId> = (1..=100).collect();
        // Cases: explicit empty, malformed, absent explicit denial, zero token,
        // only_public without missing, and transport failure.
        for variant in 0..7 {
            let mut cache = w115_cache(100);
            cache.apps = (1..100).map(app).collect();
            fetch_catalog_batches_counted(&mut cache, &[100], &previous, 1, 1,
                |_| async { Ok(w115_clean(100)) }).await;
            cache.terminal_rejections.retain(|id| *id != 100);
            fetch_catalog_batches_counted_policy(&mut cache, &[100], &previous, 1, 1, Some(1), true,
                |_| async move {
                    if variant == 6 { return Err(Error::Other("fixture transport failure".into())); }
                    let reply = match variant {
                        0 => w115_public_reply(100, Some(true), false, None, true, false),
                        1 => w115_public_reply(100, Some(true), true, Some(w115_body(999)), true, false),
                        2 => w115_public_reply(100, Some(true), true, Some(w115_body(100)), false, false),
                        3 => w115_public_reply(100, Some(true), true, Some(w115_body(100)), false, true),
                        4 => w115_public_reply(100, Some(false), true, Some(w115_body(100)), true, false),
                        _ => w115_public_reply(100, None, true, Some(w115_body(100)), true, false),
                    };
                    assert!(reply.apps.is_empty() && reply.terminal.fresh_explicit_public_denied.is_empty());
                    Ok(reply)
                }).await;
            for _ in 0..2 {
                cache.terminal_rejections.retain(|id| *id != 100);
                fetch_catalog_batches_counted_policy(&mut cache, &[100], &previous, 1, 1, Some(1), true,
                    |_| async { Ok(w115_clean(100)) }).await;
            }
            assert!(cache.blocks_previous_settlement(&100), "variant {variant}");
            let gaps = Gaps::for_refresh(&cache, &[(1,0)], &previous, &HashSet::new());
            assert!(gaps.unexplained_previous.contains(&100) && !gaps.is_empty());
        }
        // A dirty first receipt cannot be replaced by two clean retries:
        // a current clean MAIN receipt is a necessary condition.
        let mut proof = PublicConfirmation::new(&BTreeSet::new());
        proof.begin(&[100], &previous);
        proof.observe(&[100], &w115_public_reply(100, Some(true), true, Some(w115_body(999)), true, false).terminal, false);
        for _ in 0..2 {
            proof.begin(&[100], &previous);
            proof.observe(&[100], &w115_clean(100).terminal, true);
        }
        assert!(!proof.permits(&100));
        // An unfinished network batch also poisons this refresh; no proof
        // from an unobserved/cancelled future can be transferred.
        let mut proof = PublicConfirmation::new(&BTreeSet::new());
        proof.begin(&[100], &previous);
        proof.observe(&[100], &w115_clean(100).terminal, false);
        proof.begin(&[100], &previous);
        proof.begin(&[100], &previous);
        proof.observe(&[100], &w115_clean(100).terminal, true);
        assert!(!proof.permits(&100));
    }

    #[test]
    fn w115_contrary_duplicate_or_zero_token_does_not_emit_clean_wire_proof() {
        use super::*;
        use c_msg_client_pics_product_info_response::AppInfo;
        let row = AppInfo { appid: Some(100), missing_token: Some(true), only_public: Some(true),
            buffer: Some(w115_body(100)), ..Default::default() };
        for other in [
            AppInfo { appid: Some(100), missing_token: Some(true), ..Default::default() },
            AppInfo { appid: Some(100), missing_token: Some(false), sha: Some(vec![1;20]), ..Default::default() },
            AppInfo { appid: Some(100), missing_token: Some(true), only_public: Some(true),
                buffer: Some(w115_body(999)), ..Default::default() },
        ] {
            let (_, _, _, terminal, _, _, _) = app_info_rows_with_policy(
                vec![(HashSet::from([100]), vec![CMsgClientPicsProductInfoResponse {
                    apps: vec![row.clone(), other], ..Default::default()
                }])], "english", true, &HashSet::from([100]), &HashSet::new());
            assert!(terminal.fresh_explicit_public_denied.is_empty());
        }
        assert!(w115_public_reply(100, Some(true), true, Some(w115_body(100)), true, true)
            .terminal.fresh_explicit_public_denied.is_empty());
        let mut accumulated = TerminalRejections::default();
        accumulated.extend(&w115_clean(100).terminal);
        accumulated.retain(|_| true);
        assert!(accumulated.has_public_stub(&100) && accumulated.fresh_explicit_public_denied.is_empty());
    }

    #[test]
    fn w115_explicit_credential_denial_rejects_zero_incomplete_or_conflicting_token_rows() {
        use super::*;
        let denied = HashSet::from([100, 101, 102, 103]);
        assert_eq!(clean_explicit_token_denials(&denied, []), denied);
        // A token row for each ID is sufficient to disqualify it regardless
        // of whether its token field is zero, absent, or a contrary nonzero.
        assert_eq!(clean_explicit_token_denials(&denied, [Some(100), Some(101), Some(102)]),
            HashSet::from([103]));
        assert!(clean_explicit_token_denials(&denied, [None]).is_empty());
        assert!(clean_explicit_token_denials(&denied, [Some(0)]).is_empty());
        assert_eq!(clean_explicit_token_denials(&denied, [Some(100), Some(100)]),
            HashSet::from([101, 102, 103]));
    }

    #[tokio::test]
    async fn w115_reconfirmed_rows_still_share_no_wipe_bound_and_nonempty_gate() {
        use super::*;
        use super::cache_tests::app;
        for (total, lost, allowed) in [(100, 5, true), (100, 6, false), (5, 5, false)] {
            let previous: HashSet<AppId> = (1..=total).collect();
            let ids: Vec<AppId> = ((total-lost+1)..=total).collect();
            let mut cache = w115_cache(total);
            cache.apps = (1..=(total-lost)).map(app).collect();
            let batch = |chunk: Vec<AppId>| async move {
                let mut terminal = TerminalRejections::default();
                for id in chunk {
                    if id == total {
                        terminal.insert_inline_rejected(id);
                        continue;
                    }
                    let mut clean = w115_clean(id).terminal;
                    terminal.denied_missing_token.append(&mut clean.denied_missing_token);
                    terminal.public_stub_denied.append(&mut clean.public_stub_denied);
                    terminal.public_stub_observed.append(&mut clean.public_stub_observed);
                    terminal.fresh_explicit_public_denied.append(&mut clean.fresh_explicit_public_denied);
                }
                Ok(CatalogBatchReply { terminal, ..Default::default() })
            };
            fetch_catalog_batches_counted(&mut cache, &ids, &previous, 100, 2, &batch).await;
            cache.terminal_rejections.retain(|id| !ids.contains(id));
            fetch_catalog_batches_counted_policy(&mut cache, &ids, &previous, 100, 2, Some(1), true, &batch).await;
            assert!(ids.iter().all(|id| !cache.blocks_previous_settlement(id)));
            assert_eq!(Gaps::for_refresh(&cache, &[(1,0)], &previous, &HashSet::new()).is_empty(), allowed);
        }
    }

    #[tokio::test]
    async fn w115_main_two_complete_stalled_windows_reset_on_progress() {
        use super::*;
        use super::cache_tests::app;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut cache = w115_cache(12);
        let ids: Vec<AppId> = (1..=12).collect();
        let calls = AtomicUsize::new(0);
        let pass = fetch_catalog_batches_counted_policy(&mut cache, &ids, &HashSet::new(),
            1, 2, Some(2), false, |chunk| {
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    let apps: Vec<_> = chunk.iter().copied().filter(|id| *id == 3).map(app).collect();
                    let n = chunk.len() - apps.len();
                    Ok(CatalogBatchReply { apps, counts: AppInfoCounts {
                        no_host: n, distinct_no_host: n, ..Default::default()
                    }, ..Default::default() })
                }
            }).await;
        assert!(pass.made_progress && pass.stopped_for_no_host);
        assert_eq!(pass.requested, 8, "stall, progress reset, stall, stall");
        assert!(calls.load(Ordering::SeqCst) <= 10);
        assert_eq!(cache.apps.len(), 1);
        assert_eq!(Gaps::from_cache(&cache, &[(1,0)]).transient_missing_apps(), 11);
    }

    #[test]
    fn game_language_shared_content_uses_pics_and_old_cache_can_load() {
        let text = r#""appinfo" { "common" {
            "name" "Shared content"
            "languages" { "english" "1" "stale" "1" }
            "supported_languages" { "schinese" { "supported" "true" } "japanese" { "supported" "true" } }
        } "depots" { "43" { "manifests" { "public" "1234" } } } }"#;
        let app = super::parse_app(42, text).unwrap();
        assert_eq!(app.depots.len(), 1);
        assert!(app.depots[0].language.is_empty());
        assert_eq!(app.supported_languages, ["schinese", "japanese"]);
        let selected = crate::game_language::resolve(Some(&app), "", None, Some("english"));
        assert_eq!(selected.current, "schinese");
        assert_eq!(selected.available, app.supported_languages);
        let mut old = serde_json::to_value(&app).unwrap();
        old.as_object_mut().unwrap().remove("supported_languages");
        let old: model::OwnedApp = serde_json::from_value(old).unwrap();
        assert!(old.supported_languages.is_empty());
        assert_eq!(crate::game_language::resolve(Some(&old), "", Some("japanese"), None).current, "japanese");
    }

    #[test]
    fn m33j_game_language_explicit_denial_survives_pics_depots_and_cache() {
        use crate::game_language::{choices, content_target, mounted_content_proven, resolve, for_runtime};
        let fixture = r#""appinfo" {
            "appid" "42"
            "common" {
                "name" "Synthetic game"
                "type" "Game"
                "languages" { "french" "0" }
                "supported_languages" { MODERN }
            }
            "depots" {
                "43" { "config" { "oslist" "linux" } "manifests" { "public" "101" } }
                "44" { "config" { "oslist" "linux" "language" "french" } "manifests" { "public" "102" } }
                "45" { "config" { "oslist" "linux" "language" "german" } "manifests" { "public" "103" } }
            }
        }"#;
        for modern in [
            r#""french" { "supported" "0" "full_audio" "true" }"#,
            r#""FrEnCh" "FaLsE""#,
            r#""FRENCH" { "supported" "1" } "french" { "supported" "0" }"#,
            r#""french" { "supported" "0" } "FRENCH" { "supported" "1" }"#,
        ] {
            let app = super::parse_app(42, &fixture.replace("MODERN", modern)).unwrap();
            assert!(app.supported_languages.is_empty());
            assert_eq!(app.denied_languages, ["french"]);
            assert_eq!(app.depots.len(), 3);
            assert_eq!(choices(&app), ["german"]);
            assert_eq!(content_target(&app, "linux", "public", "French"), None);
            assert_eq!(content_target(&app, "linux", "public", "german"), Some(vec![(43,101),(45,103)]));
            assert_eq!(resolve(Some(&app), "", None, Some("fr-FR")).current, "german");
            // An old saved preference or a recorded mount is a readback,
            // never an admission to choose this denied language anew.
            assert_eq!(resolve(Some(&app), "french", Some("german"), None).current, "french");
            assert_eq!(resolve(Some(&app), "", Some("french"), None).current, "french");
            assert_eq!(for_runtime(Some(&app), Some("french"), None).current, "french");
            let mounted = [(43,101),(44,102)];
            assert!(mounted_content_proven(&app, "linux", "public", "french", &mounted));
            assert!(!mounted_content_proven(&app, "windows", "public", "french", &mounted));
            assert!(!mounted_content_proven(&app, "linux", "public", "french", &[(43,101),(44,999)]));
            assert!(!mounted_content_proven(&app, "linux", "public", "french", &[(43,101),(44,102),(44,102)]));
            assert!(!mounted_content_proven(&app, "linux", "public", "french", &[(43,101),(45,103)]));

            let mut old = serde_json::to_value(&app).unwrap();
            let cached: model::OwnedApp = serde_json::from_value(old.clone()).unwrap();
            assert_eq!(cached.denied_languages, ["french"]);
            assert_eq!(choices(&cached), ["german"]);
            assert!(content_target(&cached, "linux", "public", "french").is_none());
            let mut conflicting = cached;
            conflicting.supported_languages.push("FRENCH".into());
            assert_eq!(choices(&conflicting), ["german"]);
            assert!(content_target(&conflicting, "linux", "public", "french").is_none());
            // Already-shipped JSON never stored negatives; absent means
            // unknown, not an inferred denial based on depot or legacy data.
            old.as_object_mut().unwrap().remove("denied_languages");
            let old: model::OwnedApp = serde_json::from_value(old).unwrap();
            assert!(old.denied_languages.is_empty());
            assert_eq!(choices(&old), ["french", "german"]);
            assert_eq!(content_target(&old, "linux", "public", "french"), Some(vec![(43,101),(44,102)]));
            assert_eq!(resolve(Some(&old), "french", None, None).current, "french");
            assert!(serde_json::to_value(&old).unwrap().get("denied_languages").is_none());
        }
        for modern in ["", r#""french" { "full_audio" "true" }"#, r#""french" { "supported" "unknown" }"#] {
            let app = super::parse_app(42, &fixture.replace("MODERN", modern)).unwrap();
            assert!(app.denied_languages.is_empty());
            assert_eq!(choices(&app), ["french", "german"]);
            assert_eq!(content_target(&app, "linux", "public", "french"), Some(vec![(43,101),(44,102)]));
        }
        // Modern negative must also win when a stale legacy positive exists.
        let contradictory = fixture.replace(r#""french" "0""#, r#""french" "1""#)
            .replace("MODERN", r#""french" { "supported" "false" }"#);
        let app = super::parse_app(42, &contradictory).unwrap();
        assert!(app.supported_languages.is_empty());
        assert_eq!(choices(&app), ["german"]);
        let mut only_denied = app;
        only_denied.depots.retain(|d| d.language != "german");
        assert!(choices(&only_denied).is_empty());
        // Catalog with only a rejected language is not an unknown cache.
        // UI-locale inference must not bring back the denied token when the
        // depot fallback has no other candidate. Existing selections stay.
        let selection = resolve(Some(&only_denied), "", None, Some("french"));
        assert!(selection.current.is_empty());
        assert!(selection.available.is_empty());
        assert_eq!(for_runtime(Some(&only_denied), None, Some("french")), selection);
        assert_eq!(resolve(Some(&only_denied), "french", None, None).current, "french");
        assert_eq!(for_runtime(Some(&only_denied), Some("french"), None).current, "french");
    }

    #[test]
    fn game_language_update_keeps_installed_language_depots_without_rewriting() {
        use crate::download::{InstallRequest, pick_depots};
        use std::collections::HashSet;
        let app = super::parse_app(42, r#""appinfo" {
            "common" { "languages" { "english" "1" "schinese" "1" "japanese" "1" } }
            "depots" {
                "43" { "config" { "oslist" "linux" } "manifests" { "public" "22" } }
                "44" { "config" { "language" "japanese" } "manifests" { "public" "23" } }
                "45" { "config" { "language" "schinese" } "manifests" { "public" "24" } }
                "46" { "config" { "language" "english" } "manifests" { "public" "25" } }
            } }"#).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("steamapps/common/game");
        std::fs::create_dir_all(&dir).unwrap();
        let file = tmp.path().join("steamapps/appmanifest_42.acf");
        let original = r#""AppState" { "UserConfig" { "language" "japanese" } "MountedConfig" { "language" "german" } }"#;
        std::fs::write(&file, original).unwrap();
        let (installed, _, _) = crate::ipc::manifest_info(42, &dir);
        let current = crate::game_language::resolve(Some(&app), "", installed.as_deref(), Some("schinese")).current;
        let mut req = InstallRequest {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            target: None,
            app_id: 42, library: tmp.path().into(), steam_root: tmp.path().into(), branch: "public".into(),
            language: current, skip_dlc: vec![], add_dlc: vec![], platform: "linux".into(),
        };
        let ids = |req: &InstallRequest, existing| pick_depots(&app, &HashSet::new(), req, &existing).iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(&req, HashSet::from([43, 44])), [43, 44]);
        req.language = crate::game_language::resolve(Some(&app), "schinese", None, Some("english")).current;
        assert_eq!(ids(&req, HashSet::new()), [43, 45]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }

    const W177_PICS: &str = r#""appinfo" { "common" {
        "name" "Might & Mushroom" "type" "Game"
        "name_localized" { "schinese" "红伞伞之战-肉鸽自走棋-" "french" "   " }
        "header_image" { "english" "aa/header.jpg" "schinese" "bb/header.jpg" }
        "library_assets_full" {
            "library_logo" { "image" { "english" "aa/logo.png" "schinese" "bb/logo_schinese.png" } }
            "library_hero" { "image" { "english" "aa/library_hero.jpg" "schinese" "library_hero_schinese.jpg" } }
            "library_capsule" { "image" { "english" "aa/library_600x900.jpg" "schinese" "bb/library_capsule_schinese.jpg" } }
        }
    } }"#;

    #[test]
    fn scalar_artwork_filename_preserves_locale_and_density() {
        let id = 4_001_770_010;
        let body = r#""appinfo" { "common" {
            "name" "Synthetic artwork" "type" "Game" "store_asset_mtime" "42"
            "header_image" "h/header_schinese.jpg"
            "library_assets_full" {
                "library_capsule" { "image" "zh/library_capsule_schinese.jpg"
                    "image2x" "dense/library_capsule_2x_schinese.webp"
                    "image_2x" { "schinese" "ignored/library_capsule_schinese_2x.jpg"
                        "english" "en/library_capsule_2x.jpg" } }
                "library_hero" { "image" "h/library_hero_zh-cn.jpg" }
                "library_logo" { "image" "unknown/logo_notareallanguage.png" }
            }
            "library_assets" { "game_capsule" { "image" "default/game_capsule.jpg" } }
        } }"#;
        let app = super::parse_localized_app(id, body, "schinese").unwrap();
        assert!(app.artwork.iter().any(|p| p.path == "h/header_schinese.jpg" && p.language == "schinese"));
        assert!(app.artwork.iter().any(|p| p.path == "h/library_hero_zh-cn.jpg" && p.language == "schinese"));
        assert!(!app.artwork.iter().any(|p| p.path.starts_with("unknown/") || p.path.starts_with("ignored/")));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths_by_locale_and_density(id, "library_600x900.jpg", "schinese", true);
        assert_eq!(paths[0][0], ["dense/library_capsule_2x_schinese.webp"]);
        assert_eq!(paths[0][1], ["zh/library_capsule_schinese.jpg"]);
        assert_eq!(paths[1][0], ["en/library_capsule_2x.jpg"]);
        assert_eq!(paths[2][1], ["default/game_capsule.jpg"]);
        let foreign = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "japanese");
        assert!(foreign[0].is_empty() && foreign[1] == ["en/library_capsule_2x.jpg"]
            && foreign[2] == ["default/game_capsule.jpg"]);
        assert!(model::art::catalog_paths_by_locale(id, "header.jpg", "japanese").iter().all(Vec::is_empty));
    }

    #[test]
    fn w177_localized_catalog_reaches_renderer_art_urls() {
        let lang = i18n::Lang::from_code("zh-CN").unwrap().steam_name();
        assert_eq!(lang, "schinese");
        let id = 4231860;
        let app = super::parse_localized_app(id, W177_PICS, lang).unwrap();
        assert_eq!(app.name, "红伞伞之战-肉鸽自走棋-");
        assert_eq!(app.art.len(), 4);
        assert_eq!(app.artwork.len(), 8);
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        for (url, first, english, default) in [
            (model::art::header(id), "bb/header.jpg", "aa/header.jpg", "header.jpg"),
            (model::art::logo(id), "bb/logo_schinese.png", "aa/logo.png", "logo.png"),
            (model::art::hero(id), "library_hero_schinese.jpg", "aa/library_hero.jpg", "library_hero.jpg"),
            (model::art::capsule(id), "bb/library_capsule_schinese.jpg", "aa/library_600x900.jpg", "library_600x900.jpg"),
        ] {
            assert!(url.contains("?aurora_art=schinese,"));
            let chain = model::art::candidate_urls(&url).unwrap();
            assert_eq!(chain.len(), if default == "library_600x900.jpg" { 6 } else { 4 });
            assert!(chain[0].ends_with(&format!("/{id}/{first}")));
            assert!(chain[1].ends_with(&format!("/{id}/{english}")));
            assert!(chain[2].ends_with(&format!("/store_item_assets/steam/apps/{id}/{default}")));
            assert!(chain[3].ends_with(&format!("/steam/apps/{id}/{default}")));
        }
    }

    #[test]
    fn w177_locale_cache_rejects_previous_language_and_unversioned_data() {
        let old: super::Cache = serde_json::from_str("{}").unwrap();
        assert!(!old.matches_language("schinese"));
        let zh = super::Cache { language: "schinese".into(), ..Default::default() };
        assert!(!zh.matches_language("english"));
        assert!(zh.matches_language("schinese"));
    }

    #[test]
    fn w177_classic_english_asset_beats_unrelated_translation() {
        let id = 4_001_770_008;
        let app = super::parse_localized_app(id, &W177_PICS.replace("aa/logo.png", "logo.png"), "japanese").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "japanese");
        let chain = model::art::candidate_urls(&model::art::logo(id)).unwrap();
        assert_eq!(chain.len(), 2);
        assert!(chain[0].ends_with("/store_item_assets/steam/apps/4001770008/logo.png"));
        assert!(chain[1].ends_with("/steam/apps/4001770008/logo.png"));
    }

    #[test]
    fn w177_untranslated_catalog_falls_back_to_english_per_slot() {
        let id = 4_001_770_007;
        let app = super::parse_localized_app(id, W177_PICS, "french").unwrap();
        assert_eq!(app.name, "Might & Mushroom");
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "french");
        let chain = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert_eq!(chain.len(), 3);
        assert!(chain[0].ends_with("/aa/header.jpg"));
        assert!(chain[2].ends_with("/steam/apps/4001770007/header.jpg"));
    }

    #[test]
    fn artwork_language_changes_reuse_catalog_without_cross_locale_cache_keys() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static ENGLISH: AtomicBool = AtomicBool::new(false);
        let id = 4_001_770_009;
        let app = super::parse_localized_app(id, W177_PICS, "english").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || {
            if ENGLISH.load(Ordering::Relaxed) { "english" } else { "schinese" }
        });
        let chinese = model::art::header(id);
        ENGLISH.store(true, Ordering::Relaxed);
        let english = model::art::header(id);
        assert_ne!(chinese, english);
        assert!(chinese.ends_with("?aurora_art=schinese,aa/header.jpg"));
        assert!(english.ends_with("?aurora_art=english"));
        assert_eq!(model::art::candidate_urls(&english).unwrap().len(), 3);
    }

    #[test]
    fn artwork_image2x_stays_with_its_locale_and_slot() {
        let text = r#""appinfo" { "common" { "name" "Pack" "type" "Game"
            "library_assets_full" { "library_capsule" {
                "image2x" { "english" "en/library_600x900_2x.jpg" "schinese" "zh/library_capsule_schinese_2x.jpg" }
                "image" { "schinese" "zh/library_capsule_schinese.jpg" "russian" "ru/library_600x900.jpg" }
            } }
        } }"#;
        let id = 4_001_770_010;
        let app = super::parse_app(id, text).unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths(id, "library_600x900.jpg");
        assert_eq!(paths, ["zh/library_capsule_schinese.jpg", "zh/library_capsule_schinese_2x.jpg", "en/library_600x900_2x.jpg"]);
        let local = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "schinese");
        assert_eq!(local[0], paths[..2]);
        assert_eq!(local[1], paths[2..]);
        assert!(local[2].is_empty());
        assert!(model::art::catalog_paths_by_locale(id, "header.jpg", "schinese").iter().all(Vec::is_empty));
        let chain = model::art::candidate_urls(&model::art::capsule(id)).unwrap();
        assert_eq!(chain.len(), 7);
        assert!(chain.iter().all(|url| !url.ends_with("/header.jpg")));
        assert_eq!(chain[5], model::art::portrait_fallback(id));
        assert!(chain[6].ends_with("/steam/apps/4001770010/portrait.png?v=2"));

        let no_catalog = model::art::candidate_urls(&model::art::capsule(4_001_770_012)).unwrap();
        assert_eq!(no_catalog.len(), 4);
        assert!(no_catalog[0].ends_with("/store_item_assets/steam/apps/4001770012/library_600x900.jpg"));
        assert_eq!(no_catalog[2], model::art::portrait_fallback(4_001_770_012));
    }

    #[test]
    fn header_card_without_pics_uses_same_app_modern_then_classic_header() {
        let id = 4_012_052_101;
        let request = model::art::header_for_locale(id, "schinese", true);
        let (slot, urls) = model::art::candidate_urls_with_slot(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert_eq!(urls.len(), 2);
        assert!(urls[0].contains("/store_item_assets/steam/apps/"));
        assert!(urls[1].contains("/steam/apps/"));
        assert!(urls.iter().all(|url| url.ends_with(&format!("/{id}/header.jpg"))));

        model::art::remember(id, "exact-source/header_schinese_2x.png");
        let direct = model::art::header_for_locale(id, "schinese", true);
        let (slot, urls) = model::art::candidate_urls_with_slot(&direct).unwrap();
        model::art::replace_catalog(std::iter::once((id, &[][..])), || "schinese");
        assert_eq!(slot, "header.jpg");
        assert!(urls[0].ends_with(&format!("/{id}/exact-source/header_schinese_2x.png")));
        assert!(urls.iter().all(|url| !url.contains("library_hero") && !url.contains("library_capsule")));
    }

    #[test]
    fn artwork_raster_variants_preserve_locale_slot_and_migrate_the_old_projection() {
        let text = r#""appinfo" { "common" { "name" "Raster fixture" "type" "Game"
            "header_image" { "schinese" "zh/header_schinese_2x.png" "english" "en/header.jpeg" }
            "library_assets_full" { "library_capsule" {
                "image" {
                    "schinese" "zh/library_capsule_schinese.png" "english" "en/library_600x900.jpg"
                    "default" "wrong/header.png"
                }
                "image2x" { "schinese" "zh/library_capsule_schinese_2x.webp"
                    "english" "en/library_capsule_english.svg" }
            } }
        } }"#;
        let id = 4_001_770_013;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let paths = model::art::catalog_paths_by_locale(id, "library_600x900.jpg", "schinese");
        assert_eq!(paths[0], ["zh/library_capsule_schinese.png", "zh/library_capsule_schinese_2x.webp"]);
        assert_eq!(paths[1], ["en/library_600x900.jpg"]);
        assert!(paths[2].is_empty());
        let chain = model::art::candidate_urls(&model::art::capsule(id)).unwrap();
        assert!(chain[0].ends_with("/zh/library_capsule_schinese.png"));
        assert!(chain[1].ends_with("/zh/library_capsule_schinese_2x.webp"));
        assert!(chain[2].ends_with("/en/library_600x900.jpg"));
        assert_eq!(chain[5], model::art::portrait_fallback(id));
        assert_eq!(model::art::catalog_slot("hashed/library_capsule_pt_br_2x.webp"), Some("library_600x900.jpg"));
        let header = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert!(header[0].ends_with("/zh/header_schinese_2x.png"));
        assert!(header[1].ends_with("/en/header.jpeg"));

        let old = super::Cache {
            parse_version: super::PREVIOUS_PARSE_VERSION + 8,
            language: "english".into(),
            apps: vec![app],
            packages: [(9, vec![id])].into(),
            change_number: 42,
            ..Default::default()
        };
        let migrated = super::compatible_cache(old).unwrap();
        assert!(migrated.apps.is_empty());
        assert_eq!(migrated.packages[&9], [id]);
        assert_eq!(migrated.change_number, 42);
        assert!(migrated.matches_language("english"));
        assert!(!migrated.matches_language("schinese"));
    }

    #[test]
    fn artwork_foreign_only_header_preserves_pics_version_for_schinese() {
        let id = 4_001_770_201;
        let text = r#""appinfo" { "common" { "name" "Synthetic header" "type" "Game"
            "store_asset_mtime" "42"
            "header_image" { "tchinese" "tw/header_tchinese.png" "french" "fr/header_french.jpg" }
        } }"#;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert_eq!(app.artwork.len(), 2);
        assert!(app.artwork.iter().all(|p| p.store_asset_mtime == Some(42)
            && p.language != "schinese" && p.language != "english"));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let chains = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "schinese", true);
        let request = model::art::header_for_locale(id, "schinese", true);
        model::art::replace_catalog(std::iter::once((id, &[][..])), || "english");
        assert!(chains.iter().flatten().all(Vec::is_empty));
        let (slot, urls) = model::art::candidate_urls_with_slot(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert!(request.ends_with("?aurora_art=schinese&t=42"));
        assert_eq!(urls, [
            format!("https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg?t=42"),
            format!("https://cdn.akamai.steamstatic.com/steam/apps/{id}/header.jpg"),
        ]);
    }

    #[test]
    fn artwork_dense_alias_fills_only_missing_valid_locales() {
        let text = r#""appinfo" { "common" { "name" "Mixed density tables" "type" "Game"
            "library_assets_full" { "library_header" {
                "image" { "schinese" "zh/library_header_schinese.png" }
                "image2x" {
                    "english" "en/library_header_english_2x.png"
                    "schinese" "wrong/library_capsule_2x_schinese.png"
                }
                "image_2x" {
                    "zh-CN" "zh/library_header_2x_schinese.webp"
                    "english" "duplicate/library_header_2x_english.png"
                    "tchinese" "tw/library_header_tchinese_2x.png"
                }
            } }
        } }"#;
        let id = 4_001_770_016;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert_eq!(model::art::slot("library_header_2x_schinese.webp"), "header.jpg");
        assert_eq!(model::art::slot("library_header_schinese_2x.png"), "header.jpg");
        assert_eq!(model::art::slot("library_capsule_2x_schinese.png"), "library_600x900.jpg");
        assert!(app.artwork.iter().all(|p| !p.path.starts_with("wrong/") && !p.path.starts_with("duplicate/")));
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "schinese");
        let tiers = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "schinese", true);
        assert_eq!(tiers[0][0], ["zh/library_header_2x_schinese.webp"]);
        assert_eq!(tiers[0][1], ["zh/library_header_schinese.png"]);
        assert_eq!(tiers[1][0], ["en/library_header_english_2x.png"]);
        assert!(tiers[2].iter().all(Vec::is_empty));
        let traditional = model::art::catalog_paths_by_locale_and_density(id, "header.jpg", "tchinese", true);
        assert_eq!(traditional[0][0], ["tw/library_header_tchinese_2x.png"]);
        let other =
            model::art::catalog_paths_by_locale_and_density(id, "library_600x900.jpg", "schinese", true);
        assert!(other.iter().flatten().all(Vec::is_empty));
        let url = model::art::header_for_locale(id, "schinese", true);
        let chain = model::art::candidate_urls(&url).unwrap();
        assert!(chain[0].ends_with("/zh/library_header_2x_schinese.webp"));
        assert!(chain[1].ends_with("/zh/library_header_schinese.png"));
        assert!(chain[2].ends_with("/en/library_header_english_2x.png"));
    }

    #[test]
    fn artwork_density_keeps_pics_metadata_and_rejects_clear_hero_blur_aliasing() {
        // Metadata fixture: names reflect the recorded slot shapes, not claims
        // that this account possesses these game images at a given density.
        let text = r#""appinfo" { "common" { "name" "Density fixture" "type" "Game"
            "store_asset_mtime" "1234567"
            "library_assets_full" {
                "library_capsule" {
                    "image" {
                        "zh-CN" "alias/library_capsule_zh-cn.jpg"
                        "schinese" "zh/library_capsule_schinese.jpg"
                        "english" "en/library_capsule.jpg"
                        "tchinese" "tw/library_capsule.jpg"
                    }
                    "image_2x" {
                        "zh-Hans" "dense/library_capsule.jpg"
                        "english" "en/library_capsule_2x.jpg"
                    }
                }
                "library_hero" { "image" {
                    "schinese" "wrong/library_hero_blur.jpg"
                    "english" "en/library_hero.jpg"
                } }
            }
        } }"#;
        let id = 4_001_770_015;
        let app = super::parse_localized_app(id, text, "schinese").unwrap();
        assert!(app.store_assets);
        assert!(app.artwork.iter().all(|p| !p.path.contains("hero_blur")));
        let round_trip: model::OwnedApp =
            serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
        assert!(round_trip.artwork.iter().any(|p| p.language == "schinese"
            && p.double_density && p.path == "dense/library_capsule.jpg"));
        let art = &round_trip.artwork;
        let contract = model::art::catalog_slot;
        assert_eq!(contract("hash/game_capsule_2x_schinese.PNG"), Some("library_600x900.jpg"));
        assert_eq!(contract("hash/game_capsule_schinese_2x_2x.jpg"), None);
        assert_eq!(contract("hash/library_hero_blur_schinese.jpg"), None);
        assert_eq!(contract("hash/library_hero_schinese.jpg"), Some("library_hero.jpg"));
        model::art::replace_catalog(std::iter::once((id, art.as_slice())), || "english");
        // A PICS image_2x declaration with an ordinary basename stays in
        // the high-density local-cache tier rather than being inferred from its name.
        let tiers = model::art::catalog_paths_by_locale_and_density(
            id, "library_600x900.jpg", "schinese", true,
        );
        assert_eq!(tiers[0][0], vec!["dense/library_capsule.jpg".to_owned()]);
        assert_eq!(tiers[0][1], vec!["zh/library_capsule_schinese.jpg".to_owned()]);
        assert_eq!(tiers[1][0], vec!["en/library_capsule_2x.jpg".to_owned()]);
        let normal = model::art::capsule_for_locale(id, "schinese", false);
        let hi = model::art::capsule_for_locale(id, "schinese", true);
        assert_ne!(normal, hi);
        assert!(model::art::candidate_urls(&normal).unwrap()[0]
            .ends_with("/zh/library_capsule_schinese.jpg?t=1234567"));
        let sources = model::art::candidate_urls(&hi).unwrap();
        assert!(sources[0].ends_with("/dense/library_capsule.jpg?t=1234567"));
        assert!(sources[1].ends_with("/zh/library_capsule_schinese.jpg?t=1234567"));
        assert!(sources[2].ends_with("/en/library_capsule_2x.jpg?t=1234567"));
        assert!(sources.iter().all(|u| !u.contains("/tw/") && !u.contains("/alias/")));
        assert_eq!(model::art::portrait_paths_by_locale(id, "schinese", true)[0],
            ["dense/library_capsule.jpg", "zh/library_capsule_schinese.jpg"]);
        let hero = model::art::hero_for_locale(id, "schinese");
        let (slot, candidates) = model::art::candidate_urls_with_slot(&hero).unwrap();
        assert_eq!(slot, "library_hero.jpg");
        assert!(candidates[0].ends_with("/en/library_hero.jpg?t=1234567"));
        assert!(candidates.iter().all(|u| !u.contains("blur") && !u.contains("capsule")));
        let previous = super::Cache { parse_version: super::PREVIOUS_PARSE_VERSION + 14,
            apps: vec![app], packages: [(1, vec![id])].into(), ..Default::default() };
        let migrated = super::compatible_cache(previous).unwrap();
        assert!(migrated.apps.is_empty());
        assert_eq!(migrated.packages[&1], [id]);
    }

    #[test]
    fn artwork_version_changes_cache_keys_without_changing_locale_or_fallback_order() {
        let id = 4_001_770_014;
        let base = W177_PICS.replace("\"name\" \"Might", "\"store_asset_mtime\" \"1700000000\" \"name\" \"Might");
        let request = |text: &str| {
            let app = super::parse_localized_app(id, text, "schinese").unwrap();
            let round_trip: model::OwnedApp =
                serde_json::from_str(&serde_json::to_string(&app).unwrap()).unwrap();
            model::art::replace_catalog(std::iter::once((id, round_trip.artwork.as_slice())), || "schinese");
            model::art::capsule(id)
        };
        let old = request(&base);
        let new = request(&base.replace("1700000000", "1700000001"));
        assert_ne!(old, new);
        let old_urls = model::art::candidate_urls(&old).unwrap();
        let new_urls = model::art::candidate_urls(&new).unwrap();
        assert_eq!(old_urls.len(), 6);
        assert!(old_urls[0].ends_with("/bb/library_capsule_schinese.jpg?t=1700000000"));
        assert!(old_urls[1].ends_with("/aa/library_600x900.jpg?t=1700000000"));
        assert!(old_urls[2].ends_with("/library_600x900.jpg?t=1700000000"));
        assert_eq!(old_urls, new_urls.iter().map(|url| url.replace("1700000001", "1700000000")).collect::<Vec<_>>());
        assert_eq!(old_urls[3..], new_urls[3..]);
        assert!(new_urls[4..].iter().all(|url| url.ends_with("/portrait.png?v=2")));
        for invalid in ["0", "01700000001", "-1", "1700000001&t=2"] {
            assert!(model::art::candidate_urls(&new.replace("1700000001", invalid)).is_none());
        }
        let legacy = request(W177_PICS);
        assert_eq!(model::art::candidate_urls(&legacy).unwrap()[0],
            old_urls[0].trim_end_matches("?t=1700000000"));
    }

    #[test]
    fn legacy_art_without_language_uses_the_default() {
        let id = 4_001_770_011;
        let legacy: model::OwnedApp = serde_json::from_str(
            r#"{"app_id":4001770011,"name":"Old","kind":"game","launch":[],"art":["aa/header.jpg"]}"#,
        ).unwrap();
        assert_eq!(legacy.art, ["aa/header.jpg"]);
        assert!(legacy.artwork.is_empty());
        model::art::replace_catalog(std::iter::once((id, legacy.artwork.as_slice())), || "schinese");
        assert!(model::art::header(id).ends_with("/steam/apps/4001770011/header.jpg"));
    }

    #[test]
    fn finds_new_style_art() {
        let text = r#""appinfo" { "common" { "name" "Pack" "type" "DLC"
            "header_image" { "english" "3833/header.jpg" "russian" "77aa/header.jpg" "default" "def/header.jpg" }
            "library_assets_full" { "library_capsule" { "image" { "english" "ac2f/library_600x900.jpg" } }
                "library_logo" { "image" { "english" "logo.png" } } } } }"#;
        let id = 3891560;
        let app = super::parse_app(id, text).unwrap();
        model::art::replace_catalog(std::iter::once((id, app.artwork.as_slice())), || "english");
        let chain = model::art::candidate_urls(&model::art::header(id)).unwrap();
        assert_eq!(chain.len(), 4);
        assert!(chain[0].ends_with("/store_item_assets/steam/apps/3891560/3833/header.jpg"));
        assert!(chain[1].ends_with("/def/header.jpg"));
        assert!(chain[3].ends_with("/steam/apps/3891560/header.jpg"));
        let logo = model::art::candidate_urls(&model::art::logo(id)).unwrap();
        assert_eq!(logo.len(), 2);
        assert!(logo[1].ends_with("/steam/apps/3891560/logo.png"));
    }

    #[test]
    fn w11_appinfo_logo_position_is_per_app_and_legacy_cache_is_compatible() {
        use model::LibraryLogoAnchor::*;
        let data = |full: &str, compact: &str| format!(
            r#""appinfo" {{ "common" {{ "name" "Logo Fixture" "type" "Game"
                "library_assets_full" {{ "library_logo" {{ "logo_position" {{ "pinned_position" "{full}" }} }} }}
                "library_assets" {{ "logo_position" {{ "pinned_position" "{compact}" }} }}
            }} }}"#,
        );
        for (full, compact, expected) in [
            ("CenterCenter", "BottomLeft", Some(CenterCenter)),
            ("BottomLeft", "CenterCenter", Some(BottomLeft)),
            ("CenterTop", "", Some(CenterTop)),
            ("centerbottom", "", Some(CenterBottom)),
            ("bad value", " BottomLeft ", Some(BottomLeft)),
            (" CenterRight ", "", None),
        ] {
            let app = super::parse_app(42, &data(full, compact)).unwrap();
            assert_eq!(app.logo_anchor, expected);
            let encoded = serde_json::to_string(&app).unwrap();
            let restored: model::OwnedApp = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored.logo_anchor, expected);
        }
        let pre_w11: model::OwnedApp = serde_json::from_str(
            r#"{"app_id":42,"name":"Previous cache","kind":"game","launch":[]}"#,
        ).unwrap();
        assert_eq!(pre_w11.logo_anchor, None);
        assert!(!serde_json::to_string(&pre_w11).unwrap().contains("logo_anchor"));
    }

    #[test]
    fn parses_appinfo_text() {
        let text = r#""appinfo" { "appid" "440" "common" { "name" "Team Fortress 2" "type" "Game" }
            "config" { "launch" { "0" { "executable" "tf_win64.exe" "arguments" "-game tf"
            "config" { "oslist" "windows" } } } } }"#;
        let app = super::parse_app(440, text).unwrap();
        assert_eq!(app.name, "Team Fortress 2");
        assert_eq!(app.kind, "game");
        assert_eq!(app.launch[0].executable, "tf_win64.exe");
        assert_eq!(app.launch[0].beta_key, "");
    }

    #[test]
    fn w05_pics_compat_categories_validate_before_narrowing() {
        let field = |name: &str, value: Option<&str>| match value {
            Some(value) => format!(r#""{name}" {{ "category" "{value}" }}"#),
            None => format!(r#""{name}" {{}}"#),
        };
        let parse = |deck: Option<&str>, os: Option<&str>, expected: (u8, u8)| {
            let deck_field = field("steam_deck_compatibility", deck);
            let os_field = field("steamos_compatibility", os);
            let text = format!(
                r#""appinfo" {{ "appid" "42" "common" {{ "name" "Fixture" "type" "Game"
                    {deck_field} {os_field} }} }}"#
            );
            // The actual VDF -> OwnedApp path, in library and catalog policy
            // and independently of the requested display language.
            for language in ["english", "schinese"] {
                for for_catalog in [false, true] {
                    let app = super::parse_app_with_policy(42, &text, language, for_catalog).unwrap();
                    assert_eq!((app.deck, app.steamos_compat), expected,
                        "deck={deck:?}, steamos={os:?}, language={language}, catalog={for_catalog}");
                    assert_eq!(app.app_id, 42);
                    assert_eq!(app.name, "Fixture");
                }
            }
        };

        for (deck, d) in [("0", 0), ("1", 1), ("2", 2), ("3", 3)] {
            for (os, s) in [("0", 0), ("1", 1), ("2", 2)] {
                parse(Some(deck), Some(os), (d, s));
            }
        }
        // SteamOS category 3 is not the distinct display-type value.
        parse(Some("3"), Some("3"), (3, 0));
        for raw in ["4", "255", "256", "257", "258", "259", "260",
            "18446744073709551615", "18446744073709551616", "-1", "not-a-number", ""]
        {
            parse(Some(raw), Some("2"), (0, 2));
            parse(Some("3"), Some(raw), (3, 0));
            parse(Some(raw), Some(raw), (0, 0));
        }
        parse(None, Some("2"), (0, 2));
        parse(Some("3"), None, (3, 0));
        parse(None, None, (0, 0));

        let absent = r#""appinfo" { "appid" "42" "common" { "name" "Fixture" "type" "Game" } }"#;
        let app = super::parse_app(42, absent).unwrap();
        assert_eq!((app.deck, app.steamos_compat), (0, 0));
    }

    #[test]
    fn w49_steamos_binary_appinfo_fixture_and_text_project_identically() {
        use super::{ParsedApp, classify_app_kv_with_policy};
        // Local appinfo uses binary KeyValues. This is a decoder fixture, not
        // a claim that the PICS inline/HTTP text transport sends binary bodies.
        fn key(buf: &mut Vec<u8>, kind: u8, name: &str) {
            buf.push(kind);
            buf.extend_from_slice(name.as_bytes());
            buf.push(0);
        }
        fn string(buf: &mut Vec<u8>, name: &str, value: &str) {
            key(buf, 1, name);
            buf.extend_from_slice(value.as_bytes());
            buf.push(0);
        }
        fn fixture(category: Option<(u8, &str)>) -> Vec<u8> {
            let mut buf = Vec::new();
            key(&mut buf, 0, "appinfo");
            key(&mut buf, 2, "appid");
            buf.extend_from_slice(&42i32.to_le_bytes());
            key(&mut buf, 0, "common");
            string(&mut buf, "name", "Fixture");
            string(&mut buf, "type", "Game");
            key(&mut buf, 0, "steam_deck_compatibility");
            key(&mut buf, 2, "category");
            buf.extend_from_slice(&3i32.to_le_bytes());
            buf.push(8);
            if let Some((kind, raw)) = category {
                key(&mut buf, 0, "steamos_compatibility");
                match kind {
                    1 => string(&mut buf, "category", raw),
                    2 => {
                        key(&mut buf, 2, "category");
                        buf.extend_from_slice(&raw.parse::<i32>().unwrap().to_le_bytes());
                    }
                    7 => {
                        key(&mut buf, 7, "category");
                        buf.extend_from_slice(&raw.parse::<u64>().unwrap().to_le_bytes());
                    }
                    _ => unreachable!(),
                }
                buf.push(8);
            }
            buf.extend_from_slice(&[8, 8, 8]);
            buf
        }
        for (category, expected) in [
            (Some((2, "2")), 2), (Some((1, "2")), 2), (Some((7, "2")), 2),
            (Some((2, "1")), 1), (Some((2, "0")), 0), (Some((2, "3")), 0),
            (Some((1, "258")), 0), (Some((7, "258")), 0), (Some((2, "-1")), 0),
            (Some((1, "n/a")), 0), (None, 0),
        ] {
            let kv = vdf::binary::parse(&fixture(category)).unwrap();
            for for_catalog in [false, true] {
                let ParsedApp::App(app) = classify_app_kv_with_policy(42, &kv, "english", for_catalog) else {
                    panic!("expected the matching synthetic app");
                };
                let os = category.map_or_else(String::new, |(_, raw)| {
                    format!(r#""steamos_compatibility" {{ "category" "{raw}" }}"#)
                });
                let text = format!(r#""appinfo" {{ "appid" "42" "common" {{ "name" "Fixture" "type" "Game"
                    "steam_deck_compatibility" {{ "category" "3" }} {os} }} }}"#);
                let from_text = super::parse_app_with_policy(42, &text, "english", for_catalog).unwrap();
                assert_eq!((app.deck, app.steamos_compat), (3, expected));
                assert_eq!((from_text.deck, from_text.steamos_compat), (3, expected));
                assert!(matches!(classify_app_kv_with_policy(43, &kv, "english", for_catalog), ParsedApp::AppIdMismatch));
            }
        }
    }

    #[test]
    fn parses_launch_betakey() {
        let text = r#""appinfo" { "appid" "1281930" "common" { "name" "tModLoader" "type" "Game" }
            "config" { "launch" {
                "0" { "executable" "tModLoader.exe" "config" { "betakey" "1.3-legacy" "oslist" "windows" } }
                "3" { "executable" "start-tModLoader.bat" "config" { "oslist" "windows" } }
                "5" { "executable" "start-tModLoader.sh" "config" { "oslist" "linux" } }
            } } }"#;
        let app = super::parse_app(1281930, text).unwrap();
        assert_eq!(app.launch.len(), 3);
        assert_eq!(app.launch[0].executable, "tModLoader.exe");
        assert_eq!(app.launch[0].beta_key, "1.3-legacy");
        assert_eq!(app.launch[1].executable, "start-tModLoader.bat");
        assert_eq!(app.launch[1].beta_key, "");
        assert_eq!(app.launch[2].executable, "start-tModLoader.sh");
        assert_eq!(app.launch[2].beta_key, "");
    }

    #[test]
    fn invalid_depot_references_never_become_base_content() {
        let info = vdf::parse(r#""depots" {
            "0" { "manifests" { "public" "1" } }
            "1" { "dlcappid" "bad" }
            "2" { "dlcappid" "4294967395" }
            "3" { "dlcappid" "99" "DLCAppID" "100" }
            "4" { "depotfromapp" "bad" }
            "5" { "dlcappid" "99" "sharedinstall" "0" }
            "6" { "sharedinstall" "1" }
            "7" { "dlcappid" "0" }
        }"#).unwrap();
        let depots = super::parse_depots(&info);
        assert_eq!(depots.iter().map(|d| (d.id, d.dlc_app, d.shared_install)).collect::<Vec<_>>(),
            [(4, None, true), (5, Some(99), false), (6, None, true)]);
    }

    #[test]
    fn parses_depot_realm() {
        let text = r#""appinfo" { "appid" "431960" "common" { "name" "Wallpaper Engine" "type" "Application" }
            "depots" {
                "431961" { "config" { "oslist" "windows" } "manifests" { "public" { "gid" "5060075082323178717" "size" "826555680" } } }
                "431966" { "config" { "realm" "steamchina" } "manifests" { "public" { "gid" "5369633619945201395" "size" "8190813" } } }
                "431967" { "config" { "realm" "steamglobal" } "manifests" { "public" { "gid" "12345" "size" "100" } } }
            } }"#;
        let app = super::parse_app(431960, text).unwrap();
        let d = |id: u32| app.depots.iter().find(|d| d.id == id).unwrap();
        assert_eq!(d(431961).realm, "");
        assert!(d(431961).is_global_realm());
        assert_eq!(d(431966).realm, "steamchina");
        assert!(!d(431966).is_global_realm());
        assert_eq!(d(431967).realm, "steamglobal");
        assert!(d(431967).is_global_realm());
    }

    #[test]
    fn parse_depots_preserves_zero_and_malformed_branch_manifests() {
        #[derive(Debug, PartialEq, Eq)]
        enum BetaManifestCheck {
            Ok(Vec<(u32, u64, u64)>),
            ManifestMissing,
            ManifestZero,
        }
        // Mirrors properties_betas::public_beta_manifest / download_builds::public_beta_manifests.
        let check_exact_branch = |app: &model::OwnedApp, branch: &str| -> BetaManifestCheck {
            let mut exact = Vec::new();
            let mut zero = false;
            for depot in app.depots.iter().filter(|d| {
                d.dlc_app.is_none() && !d.shared_install && !d.low_violence && d.is_global_realm()
            }) {
                let mut entries = depot.manifests.iter().filter(|m| m.0 == branch);
                if let Some((_, gid, bytes)) = entries.next() {
                    if *gid == 0 {
                        zero = true;
                    } else {
                        exact.push((depot.id, *gid, *bytes));
                    }
                }
            }
            if zero {
                BetaManifestCheck::ManifestZero
            } else if exact.is_empty() {
                BetaManifestCheck::ManifestMissing
            } else {
                exact.sort_unstable();
                BetaManifestCheck::Ok(exact)
            }
        };

        // Single-depot: gid=0, non-numeric gid, missing gid, and legacy string forms stay as (branch, 0, size).
        let single_text = r#""appinfo" { "appid" "7001" "common" { "name" "Single Depot Beta" "type" "Game" }
            "depots" {
                "101" {
                    "manifests" {
                        "public" { "gid" "555" "size" "4096" }
                        "beta_zero" { "gid" "0" "size" "2048" }
                        "beta_bad" { "gid" "not_a_number" "size" "1024" }
                        "beta_missing_gid" { "size" "512" }
                        "beta_legacy_zero" "0"
                        "beta_legacy_bad" "abc"
                        "beta_legacy_trimmed" " 777 "
                    }
                }
            } }"#;
        let single = super::parse_app(7001, single_text).unwrap();
        assert_eq!(single.depots.len(), 1);
        assert_eq!(
            single.depots[0].manifests,
            vec![
                ("public".to_string(), 555, 4096),
                ("beta_zero".to_string(), 0, 2048),
                ("beta_bad".to_string(), 0, 1024),
                ("beta_missing_gid".to_string(), 0, 512),
                ("beta_legacy_zero".to_string(), 0, 0),
                ("beta_legacy_bad".to_string(), 0, 0),
                ("beta_legacy_trimmed".to_string(), 777, 0),
            ]
        );
        // Declared zero/malformed branch entries must not silently fall back to public.
        assert_eq!(single.depots[0].manifest("beta_zero"), Some((0, 2048)));
        assert_eq!(single.depots[0].manifest("beta_bad"), Some((0, 1024)));
        assert_eq!(single.depots[0].manifest("unlisted"), Some((555, 4096)));
        assert_eq!(check_exact_branch(&single, "beta_zero"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&single, "beta_bad"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&single, "beta_missing_gid"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&single, "beta_legacy_zero"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&single, "beta_legacy_bad"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&single, "unlisted"), BetaManifestCheck::ManifestMissing);
        assert_eq!(check_exact_branch(&single, "beta_legacy_trimmed"), BetaManifestCheck::Ok(vec![(101, 777, 0)]));

        // Multi-depot: depot 11 has valid beta gid while depot 12 has gid=0 / non-numeric gid.
        // Preserving depot 12's zero placeholder ensures exact-branch validation hits ManifestZero
        // instead of approving a partial depot set.
        let multi_text = r#""appinfo" { "appid" "7002" "common" { "name" "Multi Depot Beta" "type" "Game" }
            "depots" {
                "11" {
                    "manifests" {
                        "public" { "gid" "100" "size" "1024" }
                        "preview" { "gid" "200" "size" "2048" }
                    }
                }
                "12" {
                    "manifests" {
                        "public" { "gid" "101" "size" "1024" }
                        "preview" { "gid" "0" "size" "512" }
                        "broken" { "gid" "xyz" "size" "64" }
                    }
                }
                "13" {
                    "manifests" {
                        "public" { "gid" "102" "size" "1024" }
                        "broken" { "gid" "300" "size" "64" }
                    }
                }
            } }"#;
        let multi = super::parse_app(7002, multi_text).unwrap();
        assert_eq!(check_exact_branch(&multi, "preview"), BetaManifestCheck::ManifestZero);
        assert_eq!(check_exact_branch(&multi, "broken"), BetaManifestCheck::ManifestZero);
        assert_eq!(
            check_exact_branch(&multi, "public"),
            BetaManifestCheck::Ok(vec![(11, 100, 1024), (12, 101, 1024), (13, 102, 1024)])
        );
    }

    #[test]
    fn parse_branches_handles_pwdrequired_variants() {
        let info = vdf::parse(r#""depots" {
            "branches" {
                "public" { "buildid" "100" "timeupdated" "10" }
                "open_zero" { "buildid" "101" "timeupdated" "9" "pwdrequired" "0" }
                "open_spaced_zero" { "buildid" "102" "timeupdated" "8" "pwdrequired" " 0 " }
                "open_false" { "buildid" "103" "timeupdated" "7" "pwdrequired" " FALSE " }
                "open_empty" { "buildid" "104" "timeupdated" "6" "pwdrequired" "   " }
                "locked_one" { "buildid" "105" "timeupdated" "5" "pwdrequired" "1" }
                "locked_spaced_one" { "buildid" "106" "timeupdated" "4" "pwdrequired" "  1\t" }
                "locked_nonzero" { "buildid" "107" "timeupdated" "3" "pwdrequired" "2" }
                "locked_neg" { "buildid" "108" "timeupdated" "2" "pwdrequired" "-1" }
                "locked_true_lower" { "buildid" "109" "timeupdated" "1" "pwdrequired" "true" }
                "locked_true_mixed" { "buildid" "110" "timeupdated" "1" "pwdrequired" " True " }
                "locked_duplicate" { "buildid" "111" "timeupdated" "1" "pwdrequired" "0" "pwdrequired" "true" }
            }
        }"#).unwrap();
        let branches = super::parse_branches(&info);
        let pwd = |name: &str| branches.iter().find(|b| b.name == name).unwrap().password;
        assert!(!pwd("public"));
        assert!(!pwd("open_zero"));
        assert!(!pwd("open_spaced_zero"));
        assert!(!pwd("open_false"));
        assert!(!pwd("open_empty"));
        assert!(pwd("locked_one"));
        assert!(pwd("locked_spaced_one"));
        assert!(pwd("locked_nonzero"));
        assert!(pwd("locked_neg"));
        assert!(pwd("locked_true_lower"));
        assert!(pwd("locked_true_mixed"));
        assert!(pwd("locked_duplicate"));
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    pub(super) fn app(id: AppId) -> OwnedApp {
        OwnedApp { app_id: id, kind: "game".into(), ..Default::default() }
    }

    #[test]
    fn incremental_requires_the_expected_generation_and_forward_watermark() {
        let mut reply = CMsgClientPicsChangesSinceResponse {
            since_change_number: Some(100), current_change_number: Some(100), ..Default::default()
        };
        assert!(incremental_from(&reply, 100));
        assert!(!incremental_from(&reply, 0));
        assert!(!incremental_from(&reply, 99));
        reply.current_change_number = Some(99);
        assert!(!incremental_from(&reply, 100));
        reply.current_change_number = None;
        assert!(!incremental_from(&reply, 100));
        reply.current_change_number = Some(101);
        assert!(incremental_from(&reply, 100));
        reply.force_full_package_update = Some(true);
        assert!(!incremental_from(&reply, 100));
        reply.force_full_package_update = None;
        reply.since_change_number = None;
        assert!(!incremental_from(&reply, 100));
    }

    #[test]
    fn checkpoint_preserves_other_owners_and_newer_disk_watermarks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pics.json");
        let next = Cache { owner: (1 << 32) | 17, change_number: 101, full_at: 50, ..Default::default() };
        let bytes = serde_json::to_vec(&next).unwrap();
        for (owner, change_number, full_at) in [(17, 100, 49), (next.owner, 102, 49), (next.owner, 100, 51)] {
            let prior = serde_json::to_vec(&Cache { owner, change_number, full_at, ..Default::default() }).unwrap();
            std::fs::write(&path, &prior).unwrap();
            assert!(!write_checkpoint(&path, &next, &bytes, || panic!("owner already present")).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), prior);
        }
        std::fs::write(&path, b"damaged").unwrap();
        assert!(!write_checkpoint(&path, &next, &bytes, || None).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), b"damaged");
        let old = b"{\"change_number\":100,\"full_at\":49}";
        std::fs::write(&path, old).unwrap();
        for owner in [None, Some(17)] {
            assert!(!write_checkpoint(&path, &next, &bytes, || owner).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), old);
        }
        assert!(write_checkpoint(&path, &next, &bytes, || Some(next.owner)).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(write_checkpoint(&path, &next, &bytes, || panic!("owner already present")).unwrap());
    }

    #[test]
    fn migrate_only_old_negative_cache_entries_on_this_platform() {
        let mut c = compatible_cache(Cache {
            owner: 1,
            parse_version: PREVIOUS_PARSE_VERSION,
            app_version: "fixture".into(), language: "english".into(), full_at: 42, change_number: 100,
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![])]),
            apps: vec![app(10)], others: BTreeSet::from([11]),
            ..Default::default()
        }).unwrap();
        assert_eq!(c.parse_version, PARSE_VERSION);
        assert_eq!((c.change_number, c.full_at), (100, 42));
        assert_eq!(c.app_version, "fixture");
        assert_eq!(stale_packages(&mut c, &[(1, 0), (2, 0)], &HashSet::new()), vec![(2, 0)]);
        assert_eq!(apps_to_fetch(&mut c, &HashSet::new()), vec![10,11]);
        assert!(c.apps.is_empty());
        c.others.insert(11);
        c.packages.insert(2, vec![]);
        let second = compatible_cache(c).unwrap();
        assert!(second.others.contains(&11));
        assert!(second.packages.contains_key(&2));
        // Base and single-lane caches must refetch app metadata after the schema merge.
        for version in [PREVIOUS_PARSE_VERSION + 2, PREVIOUS_PARSE_VERSION + 4, PREVIOUS_PARSE_VERSION + 6] {
            let migrated = compatible_cache(Cache { parse_version: version, apps: vec![app(10)],
                packages: BTreeMap::from([(1, vec![10])]), change_number: 100, ..Default::default() }).unwrap();
            assert!(migrated.apps.is_empty());
            assert_eq!(migrated.packages.get(&1), Some(&vec![10]));
            assert_eq!(migrated.change_number, 100);
        }
        // Old Linux-only rules and Windows-only rules must never be mixed.
        for version in [0, PREVIOUS_PARSE_VERSION - 1, PREVIOUS_PARSE_VERSION + 1, PARSE_VERSION + 1] {
            assert!(compatible_cache(Cache { parse_version: version, ..Default::default() }).is_none());
        }
    }

    #[test]
    fn w49_steamos_pics_old_projection_refetched_once_without_losing_library_scope() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let owner = (1u64 << 32) | 17;
        let licenses = [(1, 0)];
        let previous = HashSet::from([10, 11, 12, 13]);
        let mut old = Cache {
            owner, parse_version: PRE_STEAMOS_PROJECTION_VERSION, language: "english".into(),
            full_at: 42, change_number: 100,
            packages: BTreeMap::from([(1, vec![10, 11, 12, 14]), (2, vec![13])]),
            package_changes: BTreeMap::from([(1, 141), (2, 152)]),
            apps: vec![app(10), app(11), app(12), app(13)],
            app_meta: [10, 11, 12, 13, 14].map(|id| (id, (70 + id, [id as u8; 20]))).into(),
            others: BTreeSet::from([14]),
            ..Default::default()
        };
        old.apps[0].deck = 3;
        // Old code could have narrowed malformed 258 to 2. Re-prove even prior positives.
        old.apps[1].steamos_compat = 2;
        let mut wire = serde_json::to_value(&old).unwrap();
        wire["apps"][0].as_object_mut().unwrap().remove("steamos_compat");
        let prior = || serde_json::from_value::<Cache>(wire.clone()).unwrap();
        assert_eq!((prior().apps[0].deck, prior().apps[0].steamos_compat), (3, 0));
        assert!(cache_for_owner(owner ^ (1 << 32), prior()).is_none());

        for incremental in [true, false] {
            let mut cache = sweepable_cache(cache_for_owner(owner, prior()), "english").unwrap();
            assert_eq!(cache.parse_version, PRE_STEAMOS_PROJECTION_VERSION);
            assert!(stale_packages(&mut cache, &licenses, &HashSet::new()).is_empty());
            // Meta-only responses have the same change numbers and hashes
            // that would have suppressed rereading the old projection.
            let same_meta = AppMetadataSweep {
                observed: old.app_meta.iter().map(|(&id, &meta)| (id, meta)).collect(),
                ..Default::default()
            };
            assert_eq!(same_meta.observed.len(), old.app_meta.len());
            assert!(old.app_meta.iter().all(|(id, meta)| same_meta.observed.get(id) == Some(meta)));
            let dirty = if incremental {
                prepare_incremental_app_fetch(&mut cache, &HashSet::new(), &previous)
            } else {
                apply_app_metadata_sweep(&mut cache, &same_meta, &previous).0
            };
            assert_eq!(dirty, vec![10, 11, 12]);
            assert_eq!((cache.change_number, cache.full_at), (100, 42));
            assert_eq!(cache.package_changes.get(&1), Some(&141));
            assert_eq!(cache.others, BTreeSet::from([14]));
            assert!(!Gaps::from_cache(&cache, &licenses).is_empty());

            let rows = [(10, Some("2")), (11, None), (12, Some("1"))].map(|(id, os)| {
                let section = os.map_or_else(String::new, |n| format!(r#""steamos_compatibility" {{ "category" "{n}" }}"#));
                let body = format!(r#""appinfo" {{ "appid" "{id}" "common" {{ "name" "Fixture" "type" "Game"
                    "steam_deck_compatibility" {{ "category" "3" }} {section} }} }}"#);
                AppInfo { appid: Some(id), change_number: Some(70 + id), sha: Some(vec![id as u8; 20]),
                    buffer: Some(body.into_bytes()), ..Default::default() }
            });
            let (apps, remote, unknown, terminal, meta, _, _) = app_info_rows_with_policy(
                vec![(dirty.iter().copied().collect(), vec![CMsgClientPicsProductInfoResponse {
                    apps: rows.into(), ..Default::default()
                }])], "english", true, &HashSet::new(), &HashSet::new(),
            );
            assert!(remote.is_empty());
            record_catalog_apps_with_meta(&mut cache, apps, unknown, terminal, meta, &previous);
            let withdrawn = withdrawn_apps(&old.packages, &cache.packages, &licenses);
            assert_eq!(withdrawn, HashSet::from([13]));
            assert!(Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn).is_empty());
            assert_eq!(cache.parse_version, PARSE_VERSION);
            let saved = serde_json::to_vec(&cache).unwrap();
            let mut reloaded = sweepable_cache(
                cache_for_owner(owner, serde_json::from_slice(&saved).unwrap()), "english"
            ).unwrap();
            assert_eq!(reloaded.apps.iter().map(|a| (a.app_id, a.deck, a.steamos_compat))
                .collect::<BTreeSet<_>>(), BTreeSet::from([(10, 3, 2), (11, 3, 0), (12, 3, 1)]));
            assert!(prepare_incremental_app_fetch(&mut reloaded, &HashSet::new(), &previous).is_empty());
            assert!(apply_app_metadata_sweep(&mut reloaded, &same_meta, &previous).0.is_empty());
        }
    }

    #[test]
    fn w53_pre_beta_manifest_cache_refetched_once_without_losing_library_scope() {
        let owner = (1u64 << 32) | 19;
        let previous = HashSet::from([10, 11]);
        let old = Cache {
            owner,
            parse_version: PRE_BETA_MANIFEST_VERSION,
            language: "english".into(),
            full_at: 42,
            change_number: 100,
            packages: BTreeMap::from([(1, vec![10, 11, 14])]),
            package_changes: BTreeMap::from([(1, 141)]),
            apps: vec![app(10), app(11)],
            app_meta: [10, 11, 14].map(|id| (id, (70 + id, [id as u8; 20]))).into(),
            others: BTreeSet::from([14]),
            ..Default::default()
        };
        let mut cache = sweepable_cache(cache_for_owner(owner, old), "english").unwrap();
        assert_eq!(cache.parse_version, PRE_BETA_MANIFEST_VERSION);
        let dirty = prepare_incremental_app_fetch(&mut cache, &HashSet::new(), &previous);
        assert_eq!(dirty, vec![10, 11]);
        assert_eq!(cache.parse_version, PARSE_VERSION);
        assert_eq!(cache.others, BTreeSet::from([14]));
        assert_eq!(cache.change_number, 100);
    }

    #[test]
    fn gaps_retry_without_turning_a_partial_library_into_an_offline_replacement() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11, 12, 13, 14])]),
            ..Default::default()
        };
        let mut non_game = app(12);
        non_game.kind = "config".into();
        let mut no_type = app(14);
        no_type.kind.clear();
        record_apps(&mut cache, vec![app(10), non_game, no_type], BTreeSet::from([13]));
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(!gaps.is_empty());
        // 11 had a transient HTTP failure. 14 had no usable type.
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()), vec![11, 14]);
        assert_eq!(cache.others, BTreeSet::from([12, 13]));
        assert!(!gaps.preserves(&[app(10), app(11)], &cache.apps));
        // A change in count alone is not an error. 20 was refunded.
        assert!(gaps.preserves(&[app(10), app(20)], &cache.apps));
        // A new successful title cannot disguise a missing older title.
        assert!(!gaps.preserves(&[app(10), app(11)], &[app(10), app(30)]));
        record_apps(&mut cache, vec![app(11), app(14)], BTreeSet::new());
        let recovered = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(recovered.is_empty());
        assert!(recovered.preserves(&[app(10), app(11)], &cache.apps));
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
    }

    #[tokio::test]
    async fn catalog_retry_uses_only_actual_gaps_and_never_fills_from_preview() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![])]),
            apps: vec![app(10)],
            ..Default::default()
        };
        let licenses = [(1, 0), (2, 0), (3, 42)];
        let previous = HashSet::from([10, 11, 12]);
        assert!(!Gaps::from_cache(&cache, &licenses).is_empty());
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |missing| {
                assert_eq!(missing, &[(3, 42)]);
                Ok(BTreeMap::from([(3, vec![12])]))
            },
            |missing: Vec<AppId>| async move {
                assert_eq!(missing, [11, 12]);
                Ok((vec![app(11)], BTreeSet::from([12])))
            },
        ).await.unwrap();
        assert!(!Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.iter().map(|app| app.app_id).collect::<Vec<_>>(), [10, 11]);
        // An explicit unknown app-info response did not turn a formerly
        // visible licensed app into a revocation. Only its ID is retried.
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already verified packages, including the empty one"),
            |missing: Vec<AppId>| async move {
                assert_eq!(missing, [12]);
                Ok((vec![app(12)], BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
    }

    #[tokio::test]
    async fn catalog_private_batches_survive_timeout_and_retry_only_remaining_coverage() {
        let ids: Vec<AppId> = (1..=600).collect();
        let licenses = [(1, 0)];
        let previous: HashSet<_> = ids.iter().copied().collect();
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        let timed = tokio::time::timeout(Duration::from_millis(50), fetch_catalog_batches(
            &mut cache, &ids, &previous, |chunk: Vec<AppId>| async move {
                if chunk[0] == 201 { std::future::pending::<()>().await; }
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        )).await;
        assert!(timed.is_err());
        let gaps = Gaps::from_cache(&cache, &licenses);
        assert!(!gaps.is_empty());
        assert_eq!(cache.apps.len(), 400);
        assert_eq!(gaps.apps, (201..=400).collect());
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("known packages must not be refetched"),
            |chunk: Vec<AppId>| async move {
                assert_eq!(chunk, (201..=400).collect::<Vec<_>>());
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.len(), 600);
        assert_eq!(catalog_budget(200, 30, 240), Duration::from_secs(30));
        assert_eq!(catalog_budget(21_427, 30, 240), Duration::from_secs(240));
    }

    #[tokio::test]
    async fn qa101_sized_catalog_completes_after_one_failed_batch_is_retried() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<_> = (1..=21_073).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let (active_ref, peak_ref) = (&active, &peak);
        fetch_catalog_batches(&mut cache, &ids, &previous, move |chunk: Vec<AppId>| async move {
            peak_ref.fetch_max(active_ref.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            active_ref.fetch_sub(1, Ordering::SeqCst);
            if chunk[0] == 401 { return Err(Error::Other("synthetic CM failure".into())); }
            let mut rows: Vec<_> = chunk.iter().copied().map(app).collect();
            rows.push(app(30_000)); // unrequested response cannot satisfy any gap
            Ok((rows, BTreeSet::new()))
        }).await;
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!((2..=CATALOG_PARALLEL).contains(&peak.load(Ordering::SeqCst)));
        let gaps = Gaps::from_cache(&cache, &licenses);
        assert!(!gaps.is_empty());
        assert_eq!(gaps.apps, (401..=600).collect());
        assert_eq!(cache.apps.len(), 21_267);
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already covered packages"),
            |chunk: Vec<AppId>| async move {
                assert_eq!(chunk, (401..=600).collect::<Vec<_>>());
                Ok((chunk.iter().copied().map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        assert_eq!(cache.apps.len(), 21_467);
    }

    #[test]
    fn job_heartbeat_cannot_end_product_response_and_unexpected_emsg_is_rejected() {
        use prost::Message;
        fn packet(emsg: u32, reply: CMsgClientPicsProductInfoResponse) -> net::Packet {
            net::Packet { emsg, header: Default::default(), body: reply.encode_to_vec() }
        }
        let heartbeat = packet(PICS_JOB_HEARTBEAT, Default::default());
        let partial = packet(emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE, CMsgClientPicsProductInfoResponse {
            response_pending: Some(true), unknown_appids: vec![1], ..Default::default()
        });
        let terminal = packet(emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE, CMsgClientPicsProductInfoResponse {
            response_pending: Some(false), unknown_appids: vec![2], ..Default::default()
        });
        assert!(!pics_product_done(&heartbeat));
        assert!(!pics_product_done(&partial));
        assert!(pics_product_done(&terminal));
        let decoded = decode_pics_product_packets(vec![heartbeat.clone(), partial.clone(), heartbeat, terminal.clone()]).unwrap();
        assert_eq!(decoded.iter().flat_map(|p| p.unknown_appids.clone()).collect::<Vec<_>>(), [1, 2]);
        assert!(decode_pics_product_packets(vec![partial.clone()]).is_err());
        let wrong = packet(emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE, Default::default());
        assert!(pics_product_done(&wrong));
        assert!(decode_pics_product_packets(vec![partial.clone(), wrong]).is_err());
        let mut rejected = terminal.clone(); rejected.header.eresult = Some(2);
        assert!(pics_product_done(&rejected));
        assert!(decode_pics_product_packets(vec![partial, rejected]).is_err());
        assert!(decode_pics_product_packets(vec![terminal.clone(), terminal]).is_err());
    }

    #[tokio::test]
    async fn split_job_locator_reuses_only_unique_same_request_host_and_real_sha_body() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let text = r#""appinfo" { "appid" "1" "common" { "name" "Synthetic" "type" "Game" } }"#;
        let sha = Sha1::digest(text.as_bytes()).to_vec();
        let host = "clientconfig.akamai.steamstatic.com";
        let announce = CMsgClientPicsProductInfoResponse { response_pending: Some(true), http_host: Some(host.into()), ..Default::default() };
        let row = AppInfo { appid: Some(1), sha: Some(sha.clone()), ..Default::default() };
        let terminal = CMsgClientPicsProductInfoResponse { apps: vec![row.clone()], ..Default::default() };
        // This was the exact lost-row pattern: valid row has no packet-local host.
        let (rows, remote, unknown, counts) = app_info_rows_counted(
            vec![(HashSet::from([1]), vec![announce.clone(), terminal.clone()])], "english", true);
        assert!(rows.is_empty() && unknown.is_empty());
        assert_eq!(remote, vec![(1, host.to_owned(), sha.clone())]);
        assert_eq!(counts.request_host_reused, 1);
        let (apps, _) = resolve_app_info_rows(
            vec![(HashSet::from([1]), vec![announce.clone(), terminal.clone()])], "english", true,
            |id, actual, hash| async move {
                assert_eq!((id, actual.as_str()), (1, host));
                decode_and_verify_pics(text.as_bytes(), &hash)
            }).await;
        let mut cache = Cache { packages: BTreeMap::from([(7, vec![1])]), ..Default::default() };
        assert!(!Gaps::from_cache(&cache, &[(7, 0)]).is_empty());
        record_catalog_apps(&mut cache, apps, BTreeSet::new(), &HashSet::from([1]));
        assert!(Gaps::for_refresh(&cache, &[(7, 0)], &HashSet::from([1]), &HashSet::new()).is_empty());

        for conflict in ["other.example", "https://not-a-host.example"] {
            let bad_announcement = CMsgClientPicsProductInfoResponse { http_host: Some(conflict.into()), ..Default::default() };
            let (_, locs, _) = app_info_rows(vec![(HashSet::from([1]),
                vec![announce.clone(), bad_announcement, terminal.clone()])], "english", true);
            assert!(locs.is_empty(), "ambiguous job host is not an authority");
        }
        // A host announced for a different batch must never be borrowed.
        let (_, locs, _) = app_info_rows(vec![(HashSet::from([2]), vec![announce.clone()]),
            (HashSet::from([1]), vec![terminal.clone()])], "english", true);
        assert!(locs.is_empty());
        let missing_token = CMsgClientPicsProductInfoResponse {
            apps: vec![AppInfo { missing_token: Some(true), ..row }], ..Default::default()
        };
        let (_, locs, _) = app_info_rows(vec![(HashSet::from([1]), vec![announce, missing_token])], "english", true);
        assert!(locs.is_empty(), "missing token does not prove coverage");
    }

    #[test]
    fn visible_catalog_requires_real_name_and_type_not_placeholder() {
        let nameless = r#""appinfo" { "common" { "type" "Game" } }"#;
        let typeless = r#""appinfo" { "common" { "name" "Synthetic" } }"#;
        let literal = r#""appinfo" { "common" { "name" "Unknown" "type" "Game" } }"#;
        assert!(parse_localized_app(1, nameless, "english").is_some(), "public reader compatibility");
        assert!(parse_app_with_policy(1, nameless, "english", true).is_none());
        assert!(parse_app_with_policy(1, typeless, "english", true).is_none());
        assert_eq!(parse_app_with_policy(1, literal, "english", true).unwrap().name, "Unknown");
        let cache = Cache { packages: BTreeMap::from([(1, vec![1])]), ..Default::default() };
        assert!(!Gaps::from_cache(&cache, &[(1, 0)]).is_empty());
    }

    #[test]
    fn metadata_only_locators_are_not_coverage_and_need_verified_same_app_body() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let payload = b"\"appinfo\" { \"appid\" \"1\" \"common\" { \"name\" \"one\" \"type\" \"Game\" } }";
        let sha = Sha1::digest(payload).to_vec();
        let host = "clientconfig.akamai.steamstatic.com".to_owned();
        let meta = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true), http_host: Some(host.clone()), unknown_appids: vec![2],
            apps: vec![
                AppInfo { appid: Some(1), sha: Some(sha.clone()), ..Default::default() },
                AppInfo { appid: Some(3), sha: Some(sha.clone()), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(4), sha: Some(vec![1]), ..Default::default() },
                AppInfo { appid: Some(5), buffer: Some(payload.to_vec()), ..Default::default() },
                AppInfo { appid: Some(99), sha: Some(sha.clone()), ..Default::default() },
            ], ..Default::default()
        };
        let terminal = CMsgClientPicsProductInfoResponse { unknown_appids: vec![1, 6], ..Default::default() };
        let (rows, remote, unknown) = app_info_rows(vec![(HashSet::from([1, 2, 3, 4, 5, 6]), vec![meta.clone(), meta, terminal])], "english", true);
        assert!(rows.is_empty());
        assert_eq!(remote, vec![(1, host, sha.clone())]);
        assert_eq!(unknown, BTreeSet::from([6]));
        let text = decode_and_verify_pics(payload, &sha).unwrap();
        assert_eq!(parse_localized_app(1, &text, "english").unwrap().app_id, 1);
        assert!(parse_localized_app(2, &text, "english").is_none());
        assert!(decode_and_verify_pics(b"wrong body", &sha).is_none());
    }

    #[test]
    fn a_missing_package_is_retried_but_an_explicit_empty_one_is_not() {
        let owned = [(1, 0), (2, 0), (3, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10]), (2, vec![20])]),
            apps: vec![app(10), app(20)], ..Default::default()
        };
        record_packages(&mut cache, &owned[1..], BTreeMap::from([(3, vec![])]));
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
        assert_eq!(stale_packages(&mut cache, &owned, &HashSet::new()), vec![(2, 0)]);
        assert_eq!(cache.apps.len(), 1);
        let gaps = Gaps::from_cache(&cache, &owned);
        assert!(!gaps.preserves(&[app(10), app(20)], &cache.apps));
        assert!(gaps.preserves(&[app(10)], &cache.apps));
        record_packages(&mut cache, &owned[1..2], BTreeMap::from([(2, vec![20])]));
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()), vec![20]);
    }

    #[test]
    fn only_new_or_changed_things_are_fetched() {
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10, 11]), (2, vec![20]), (3, vec![30])]),
            apps: vec![app(10), app(11), app(20), app(30)],
            others: BTreeSet::from([12]),
            ..Default::default()
        };
        cache.packages.get_mut(&1).unwrap().push(12);
        // Package 3 refunded, package 4 new, package 2 changed.
        let licenses = [(1, 0), (2, 0), (4, 0)];
        let stale = stale_packages(&mut cache, &licenses, &HashSet::from([2]));
        assert_eq!(stale, vec![(2, 0), (4, 0)]);
        assert!(!cache.packages.contains_key(&3));
        // Package 2 now also has 21; package 4 brings 40.
        cache.packages.insert(2, vec![20, 21]);
        cache.packages.insert(4, vec![40]);
        // App 11 changed upstream; app 99 changed but isn't ours.
        let fetch = apps_to_fetch(&mut cache, &HashSet::from([11, 99]));
        assert_eq!(fetch, vec![11, 21, 40]);
        let kept: Vec<AppId> = cache.apps.iter().map(|a| a.app_id).collect();
        assert_eq!(kept, vec![10, 20], "30 is gone with its package, 11 is fetched again");
        assert_eq!(cache.others, BTreeSet::from([12]));
    }

    #[test]
    fn sparse_success_and_unknown_old_titles_are_not_complete() {
        let ids: Vec<AppId> = (1..=21_073).collect();
        let previous = ids.iter().copied().collect();
        let mut cache = Cache {
            packages: BTreeMap::from([(1, ids.clone())]),
            apps: ids.iter().copied().map(app).collect(),
            ..Default::default()
        };
        assert_eq!(apps_to_fetch(&mut cache, &previous), ids);
        record_catalog_apps(&mut cache, (1..=35).map(app).collect(), BTreeSet::from([36]), &previous);
        assert_eq!(cache.apps.len(), 35);
        let gaps = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(!gaps.is_empty());
        assert!(gaps.apps.contains(&36) && gaps.apps.contains(&21_073));
        assert!(!gaps.certified_empty());
        assert!(!gaps.preserves(&[app(1), app(36)], &[app(1), app(35)]));
        assert_eq!(apps_to_fetch(&mut cache, &HashSet::new()).len(), 21_073 - 35);
        record_catalog_apps(&mut cache, (36..=21_073).map(app).collect(), BTreeSet::new(), &previous);
        assert!(Gaps::from_cache(&cache, &[(1, 0)]).is_empty());
    }

    #[tokio::test]
    async fn qa104_sparse_successful_batches_do_not_replace_saved_catalog() {
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<_> = (1..=21_073).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache { packages: BTreeMap::from([(1, ids.clone())]), ..Default::default() };
        // Both passes succeed at the transport level, but return only 44
        // then 23 additional rows. Neither a terminal reply nor a successful
        // retry may turn the 67-row projection into a replacement.
        fetch_catalog_batches(&mut cache, &ids, &previous, |chunk: Vec<AppId>| async move {
            Ok((chunk.into_iter().filter(|id| *id <= 44).map(app).collect(), BTreeSet::new()))
        }).await;
        assert_eq!(cache.apps.len(), 44);
        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("already verified package"),
            |chunk: Vec<AppId>| async move {
                Ok((chunk.into_iter().filter(|id| *id <= 67).map(app).collect(), BTreeSet::new()))
            },
        ).await.unwrap();
        assert_eq!(cache.apps.len(), 67);
        let withdrawn = HashSet::new();
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert_eq!(gaps.apps.len(), 21_400);
        assert_eq!(gaps.unexplained_previous.len(), 21_006);
        assert!(!gaps.is_empty() && !gaps.certified_empty());
        assert!(!gaps.preserves(&[app(1), app(21_073)], &cache.apps));
    }

    #[tokio::test]
    async fn qa112_successful_partial_passes_preserve_prior_catalog() {
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<AppId> = (1..=21_073).collect();
        let licenses = [(1, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, ids.clone())]),
            ..Default::default()
        };

        // Match the observed counts, not assumed wire data. Here the nine
        // covered but non-visible IDs are synthetic unknown non-preview apps.
        fetch_catalog_batches(&mut cache, &ids, &previous, |chunk: Vec<AppId>| async move {
            let rows = chunk.iter().copied().filter(|&id| id <= 45).map(app).collect();
            let non_preview = chunk.into_iter().filter(|&id| (21_074..=21_078).contains(&id)).collect();
            Ok((rows, non_preview))
        }).await;
        assert_eq!(Gaps::from_cache(&cache, &licenses).apps.len(), 21_417);

        retry_catalog_gaps(&mut cache, &licenses, &previous,
            async |_| panic!("no package gap"),
            |chunk: Vec<AppId>| async move {
                assert!(chunk.iter().all(|&id| id > 45 && !(21_074..=21_078).contains(&id)));
                let rows = chunk.iter().copied().filter(|&id| id <= 80).map(app).collect();
                let non_preview = chunk.into_iter().filter(|&id| (21_079..=21_082).contains(&id)).collect();
                Ok((rows, non_preview))
            },
        ).await.unwrap();
        let withdrawn = withdrawn_apps(&BTreeMap::new(), &cache.packages, &licenses);
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert_eq!((cache.apps.len(), cache.others.len()), (80, 9));
        assert_eq!((gaps.apps.len(), gaps.unexplained_previous.len()), (21_378, 20_993));
        assert!(!gaps.packages && withdrawn.is_empty());
        assert!(!gaps.is_empty() && !gaps.certified_empty());
        assert!(!gaps.preserves(&[app(1), app(21_073)], &cache.apps));

        // Full same-owner coverage clears the fence; a bigger old preview by
        // itself does not lock out later proven catalog updates.
        record_catalog_apps(
            &mut cache,
            (81..=21_467).filter(|id| !(21_074..=21_082).contains(id)).map(app).collect(),
            BTreeSet::new(),
            &previous,
        );
        assert!(Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn).is_empty());
    }

    #[test]
    fn sparse_membership_without_verified_previous_packages_cannot_certify_removal() {
        let licenses = [(1, 0)];
        let previous = HashSet::from([10, 11, 12]);
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![10])]),
            apps: vec![app(10)], ..Default::default()
        };
        // A legacy/ownerless PICS checkpoint supplied no verified old
        // package mapping. Even a self-consistent small reply is not enough.
        let withdrawn = withdrawn_apps(&BTreeMap::new(), &cache.packages, &licenses);
        assert!(Gaps::from_cache(&cache, &licenses).is_empty());
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert_eq!(gaps.unexplained_previous, HashSet::from([11, 12]));
        assert!(!gaps.is_empty() && !gaps.certified_empty());
        assert!(!gaps.preserves(&[app(11)], &cache.apps));

        // The same shrink is legitimate when the prior memberships are
        // proven and the currently licensed package explicitly removed IDs.
        let prior = BTreeMap::from([(1, vec![10, 11, 12])]);
        let withdrawn = withdrawn_apps(&prior, &cache.packages, &licenses);
        assert_eq!(withdrawn, HashSet::from([11, 12]));
        assert!(Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn).is_empty());

        cache.apps.clear();
        cache.packages.insert(1, vec![]);
        assert!(!Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new()).certified_empty());
        let withdrawn = withdrawn_apps(&prior, &cache.packages, &licenses);
        let empty = Gaps::for_refresh(&cache, &licenses, &previous, &withdrawn);
        assert!(empty.is_empty() && empty.certified_empty());
    }

    #[test]
    fn prior_library_app_non_library_projection_remains_an_unresolved_gap() {
        let previous = HashSet::from([10]);
        let mut cache = Cache { packages: BTreeMap::from([(1, vec![10, 11])]), ..Default::default() };
        let mut stale_type = app(10);
        stale_type.kind = "config".into();
        let mut non_library = app(11);
        non_library.kind = "config".into();
        record_catalog_apps(&mut cache, vec![stale_type, non_library], BTreeSet::from([10]), &previous);
        assert_eq!(cache.others, BTreeSet::from([11]));
        let gaps = Gaps::for_refresh(&cache, &[(1, 0)], &previous, &HashSet::new());
        assert_eq!(gaps.apps, HashSet::from([10]));
        assert!(!gaps.is_empty());
        record_catalog_apps(&mut cache, vec![app(10)], BTreeSet::new(), &previous);
        assert!(Gaps::for_refresh(&cache, &[(1, 0)], &previous, &HashSet::new()).is_empty());
    }

    #[tokio::test]
    async fn localized_schinese_inline_and_verified_http_use_same_refresh_locale() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let text = |id| format!(r#""appinfo" {{
            "appid" "{id}" "common" {{ "name" "English" "type" "Game"
            "name_localized" {{ "schinese" "合成中文名" "english" "English" }}
            "header_image" {{ "english" "en/header.jpg" "schinese" "zh/header.jpg" }} }}
        }}"#);
        let inline = text(101);
        let remote = text(102);
        let hash = Sha1::digest(remote.as_bytes()).to_vec();
        let wrong_body = text(999);
        let wrong_hash = Sha1::digest(wrong_body.as_bytes()).to_vec();
        let reply = CMsgClientPicsProductInfoResponse {
            http_host: Some("fixture.example".into()),
            apps: vec![
                AppInfo { appid: Some(101), buffer: Some(inline.into_bytes()), ..Default::default() },
                AppInfo { appid: Some(102), sha: Some(hash), ..Default::default() },
                AppInfo { appid: Some(103), sha: Some(wrong_hash), ..Default::default() },
                AppInfo { appid: Some(104), sha: Some(vec![1; 20]), ..Default::default() },
            ], ..Default::default()
        };
        let (rows, unknown) = resolve_app_info_rows(
            vec![(HashSet::from([101, 102, 103, 104]), vec![reply])],
            "schinese", true, |id, host, sha| {
                assert_eq!(host, "fixture.example");
                let bytes = if id == 103 { wrong_body.clone() } else { remote.clone() };
                async move { decode_and_verify_pics(bytes.as_bytes(), &sha) }
            },
        ).await;
        assert!(unknown.is_empty());
        assert_eq!(rows.iter().map(|a| a.app_id).collect::<BTreeSet<_>>(), BTreeSet::from([101, 102]));
        assert!(rows.iter().all(|a| a.name == "合成中文名" && a.art == ["zh/header.jpg"]));
        assert!(rows.iter().all(|a| a.artwork.iter().any(|p| p.language == "schinese" && p.path == "zh/header.jpg")));
    }

    #[test]
    fn verified_memberships_can_shrink_or_empty_without_revoking_a_missing_package() {
        let prior = BTreeMap::from([(1, vec![10, 11]), (2, vec![20]), (3, vec![30, 11])]);
        let licenses = [(1, 0), (2, 0)];
        let observed = BTreeMap::from([(1, vec![11])]); // package 2 did not answer.
        assert_eq!(withdrawn_apps(&prior, &observed, &licenses), HashSet::from([10, 30]));
        let empty = BTreeMap::from([(1, vec![]), (2, vec![])]);
        assert_eq!(withdrawn_apps(&prior, &empty, &licenses), HashSet::from([10, 11, 20, 30]));
        assert!(Gaps::from_cache(&Cache { packages: empty, ..Default::default() }, &licenses).certified_empty());
        assert!(Gaps::from_cache(&Cache::default(), &[]).certified_empty());
        assert!(!Gaps::from_cache(&Cache::default(), &licenses).certified_empty());
        assert!(cache_for_owner(17, Cache { owner: (1 << 32) | 17, ..Default::default() }).is_none());
        assert!(cache_for_owner(17, Cache::default()).is_none());
        assert!(cache_for_owner(17, Cache { owner: 17, ..Default::default() }).is_some());
    }

    #[test]
    fn package_rows_need_explicit_valid_appids() {
        let mut body = vec![1, 0, 0, 0];
        body.extend_from_slice(b"\x001\x00\x00appids\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&body), Some(vec![]));
        let mut body = vec![1, 0, 0, 0];
        body.extend_from_slice(b"\x001\x00\x00appids\x00\x010\x00440\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&body), Some(vec![440]));
        let mut invalid = vec![1, 0, 0, 0];
        invalid.extend_from_slice(b"\x001\x00\x00appids\x00\x010\x00bad\x00\x08\x08\x08");
        assert_eq!(decode_package_apps(&invalid), None);
        assert_eq!(decode_package_apps(&body[..body.len()-3]), None);
        assert_eq!(decode_package_apps(b"\x01\x00\x00\x00\x001\x00\x08\x08"), None);
        assert_eq!(decode_package_apps(b"\x01\x00\x00\x00\x08"), None);
    }

    #[test]
    fn nothing_changed_fetches_nothing() {
        let mut cache = Cache { packages: BTreeMap::from([(1, vec![10])]), apps: vec![app(10)], ..Default::default() };
        assert!(stale_packages(&mut cache, &[(1, 0)], &HashSet::new()).is_empty());
        assert!(apps_to_fetch(&mut cache, &HashSet::new()).is_empty());
        assert_eq!(cache.apps.len(), 1);
    }

    #[test]
    fn validates_pics_http_host_and_verifies_appinfo_sha1() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;

        assert!(is_valid_http_host("clientconfig.akamai.steamstatic.com"));
        assert!(is_valid_http_host("steamcache.local:8443"));
        assert!(is_valid_http_host("127.0.0.1:443"));
        assert!(!is_valid_http_host(""));
        assert!(!is_valid_http_host("evil.com/../../etc"));
        assert!(!is_valid_http_host("user:pass@evil.com"));
        assert!(!is_valid_http_host("evil.com?query=1"));
        assert!(!is_valid_http_host("evil.com#frag"));
        assert!(!is_valid_http_host("evil..com"));
        assert!(!is_valid_http_host("evil.com:0"));
        assert!(!is_valid_http_host("evil.com:99999"));
        assert!(!is_valid_http_host("evil.com:80:80"));

        let vdf_body = b"\"appinfo\"\n{\n\t\"appid\"\t\"440\"\n}\n";
        let mut with_nul = vdf_body.to_vec();
        with_nul.push(0);

        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&with_nul).unwrap();
        let gz_bytes = enc.finish().unwrap();

        // Valve PICS sha = 20-byte SHA-1 of uncompressed VDF without trailing NUL.
        let pics_sha: [u8; 20] = Sha1::digest(vdf_body).into();
        let gz_sha: [u8; 20] = Sha1::digest(&gz_bytes).into();

        let decoded = decode_and_verify_pics(&gz_bytes, &pics_sha).expect("valid Valve PICS .txt.gz should verify");
        assert_eq!(decoded.trim_end_matches('\0').as_bytes(), vdf_body);

        let decoded_gz_sha = decode_and_verify_pics(&gz_bytes, &gz_sha).expect("direct .txt.gz SHA-1 should also verify");
        assert_eq!(decoded_gz_sha.trim_end_matches('\0').as_bytes(), vdf_body);

        // Empty, short, or mismatched SHA-1 MUST be rejected.
        assert!(decode_and_verify_pics(&gz_bytes, &[]).is_none());
        assert!(decode_and_verify_pics(&gz_bytes, &pics_sha[..19]).is_none());
        let mut wrong_sha = pics_sha;
        wrong_sha[0] ^= 0x55;
        assert!(decode_and_verify_pics(&gz_bytes, &wrong_sha).is_none());

        // Tampered .txt.gz MUST be rejected.
        let mut tampered_enc = GzEncoder::new(Vec::new(), Compression::default());
        tampered_enc.write_all(b"\"appinfo\"\n{\n\t\"appid\"\t\"666\"\n}\n\0").unwrap();
        let tampered_gz = tampered_enc.finish().unwrap();
        assert!(decode_and_verify_pics(&tampered_gz, &pics_sha).is_none());

        // `fetch_http` rejects invalid host or non-20-byte sha before touching the network.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let client = reqwest::Client::new();
            assert!(fetch_http(&client, "evil.com/escape", 440, &pics_sha).await.is_none());
            assert!(fetch_http(&client, "127.0.0.1:1", 440, &[]).await.is_none());
        });
    }

    #[test]
    fn pics_single_reply_ignores_heartbeats_and_rejects_dest_job_failed() {
        use prost::Message;
        let heartbeat = net::Packet { emsg: PICS_JOB_HEARTBEAT, header: Default::default(), body: Vec::new() };
        let dest_failed = net::Packet { emsg: PICS_DEST_JOB_FAILED, header: Default::default(), body: Vec::new() };
        let token_body = CMsgClientPicsAccessTokenResponse {
            app_access_tokens: vec![c_msg_client_pics_access_token_response::AppToken {
                appid: Some(440), access_token: Some(99),
            }],
            ..Default::default()
        };
        let ok_pkt = net::Packet {
            emsg: emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
            header: Default::default(),
            body: token_body.encode_to_vec(),
        };
        let decoded: CMsgClientPicsAccessTokenResponse = decode_pics_single_packet(
            vec![heartbeat.clone(), heartbeat.clone(), ok_pkt.clone()],
            emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
        ).unwrap();
        assert_eq!(decoded.app_access_tokens.len(), 1);
        assert_eq!((decoded.app_access_tokens[0].appid(), decoded.app_access_tokens[0].access_token()), (440, 99));

        assert!(decode_pics_single_packet::<CMsgClientPicsAccessTokenResponse>(
            vec![heartbeat.clone(), dest_failed], emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
        ).is_err());
        assert!(decode_pics_single_packet::<CMsgClientPicsAccessTokenResponse>(
            vec![heartbeat], emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
        ).is_err());
        let mut bad_eresult = ok_pkt.clone();
        bad_eresult.header.eresult = Some(2);
        assert!(decode_pics_single_packet::<CMsgClientPicsAccessTokenResponse>(
            vec![bad_eresult], emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
        ).is_err());
        assert!(decode_pics_single_packet::<CMsgClientPicsAccessTokenResponse>(
            vec![ok_pkt.clone(), ok_pkt], emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
        ).is_err());
    }

    #[test]
    fn split_job_empty_http_host_reuses_shared_host_while_conflicting_host_is_rejected() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let text = r#""appinfo" { "appid" "7" "common" { "name" "Split Host" "type" "Game" } }"#;
        let sha = Sha1::digest(text.as_bytes()).to_vec();
        let host = "clientconfig.akamai.steamstatic.com";
        let announce = CMsgClientPicsProductInfoResponse {
            response_pending: Some(true), http_host: Some(host.into()), ..Default::default()
        };
        let empty_host_packet = CMsgClientPicsProductInfoResponse {
            http_host: Some(String::new()),
            apps: vec![AppInfo { appid: Some(7), sha: Some(sha.clone()), ..Default::default() }],
            ..Default::default()
        };
        let (rows, remote, unknown, counts) = app_info_rows_counted(
            vec![(HashSet::from([7]), vec![announce.clone(), empty_host_packet.clone()])], "english", true,
        );
        assert!(rows.is_empty() && unknown.is_empty());
        assert_eq!(remote, vec![(7, host.to_owned(), sha.clone())]);
        assert_eq!(counts.request_host_reused, 1);
        assert_eq!(counts.invalid_host, 0);

        let conflict = CMsgClientPicsProductInfoResponse {
            http_host: Some("other.steamstatic.com".into()), ..Default::default()
        };
        let (_, remote_conflict, _, _) = app_info_rows_counted(
            vec![(HashSet::from([7]), vec![announce, conflict, empty_host_packet])], "english", true,
        );
        assert!(remote_conflict.is_empty());
    }

    #[tokio::test]
    async fn denied_token_and_non_common_stub_resolve_non_previous_without_hiding_prior_library() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let stub_vdf = |id: AppId| format!(r#""appinfo" {{ "appid" "{id}" "public_only" "1" }}"#);
        let typeless_vdf = r#""appinfo" { "appid" "506" "common" { "name" "Missing Type" } }"#;
        let reply = CMsgClientPicsProductInfoResponse {
            apps: vec![
                AppInfo { appid: Some(501), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(502), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(503), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(504), buffer: Some(stub_vdf(504).into_bytes()), ..Default::default() },
                AppInfo { appid: Some(505), buffer: Some(stub_vdf(505).into_bytes()), ..Default::default() },
                AppInfo { appid: Some(506), buffer: Some(typeless_vdf.as_bytes().to_vec()), ..Default::default() },
            ],
            ..Default::default()
        };
        let expected: HashSet<AppId> = (501..=506).collect();
        let denied_tokens = HashSet::from([501, 503]);
        let (rows, unknown, terminal, counts) = resolve_app_info_rows_classified(
            vec![(expected, vec![reply])], "english", true, &denied_tokens,
            |_, _, _| async { FetchHttpResult::TransportErr },
        ).await;
        assert!(rows.is_empty());
        assert_eq!(counts.denied_missing_token, 2);
        assert_eq!(counts.non_library_stubs, 2);
        assert_eq!(counts.inline_rejected, 1);
        assert_eq!(unknown, BTreeSet::from([504, 505]));
        assert_eq!(terminal.denied_missing_token, BTreeSet::from([501, 503]));
        assert_eq!(terminal.inline_rejected, BTreeSet::from([506]));

        // 503 and 505 were previously visible library apps and `rows` is empty:
        // NO-WIPE keeps them as unresolved gaps even when Steam denies tokens or sends stubs.
        // Non-previous permanent rejections (501 denied_missing_token, 506 inline_rejected)
        // are recorded separately as terminal rejections instead of transient missing apps.
        let previous = HashSet::from([503, 505]);
        let licenses = [(1, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, (501..=506).collect())]),
            ..Default::default()
        };
        record_catalog_apps_with_terminal(&mut cache, rows, unknown, terminal, &previous);
        assert_eq!(cache.others, BTreeSet::from([504]));
        assert_eq!(cache.terminal_rejections.denied_missing_token, BTreeSet::from([501, 503]));
        assert_eq!(cache.terminal_rejections.inline_rejected, BTreeSet::from([506]));
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert_eq!(gaps.apps, HashSet::from([502, 503, 505]));
        assert_eq!(gaps.unexplained_previous, HashSet::from([503, 505]));
        assert_eq!(gaps.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 1,
            inline_rejected: 1,
        });
        assert!(!gaps.is_empty());
        assert!(!gaps.certified_empty());
    }

    #[tokio::test]
    async fn adaptive_retry_completes_multi_shard_catalog_after_throttled_large_batches_and_stops_on_stall() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ids: Vec<AppId> = (1..=21_467).collect();
        let previous: HashSet<AppId> = (1..=21_073).collect();
        let licenses = [(1, 0), (2, 0)];
        let mut cache = Cache {
            packages: BTreeMap::from([(1, (1..=10_000).collect())]),
            ..Default::default()
        };

        // Pass 1: large 200-app batches are throttled like QA112, yielding only 80 apps.
        fetch_catalog_batches(&mut cache, &(1..=10_000).collect::<Vec<_>>(), &previous, |chunk: Vec<AppId>| async move {
            Ok((chunk.into_iter().filter(|&id| id <= 80).map(app).collect(), BTreeSet::new()))
        }).await;
        assert_eq!(cache.apps.len(), 80);

        // Adaptive retry recovers missing package 2, steps down 100 -> 50 -> 25,
        // and finishes all 21,467 IDs with zero duplicates.
        let seen_sizes = std::sync::Mutex::new(Vec::<usize>::new());
        retry_catalog_gaps_adaptive(
            &mut cache, &licenses, &previous, Duration::ZERO, || false,
            |missing| async move {
                assert_eq!(missing, vec![(2, 0)]);
                Ok(BTreeMap::from([(2, (10_001..=21_467).collect())]))
            },
            |chunk| {
                seen_sizes.lock().unwrap().push(chunk.len());
                async move {
                    if chunk.len() > 50 {
                        // Simulate CM rejecting 100-app batches on Wave 1 except first 1,000 IDs.
                        let rows = chunk.into_iter().filter(|&id| id <= 1_000).map(app).collect();
                        return Ok(CatalogBatchReply {
                            apps: rows, unknown: BTreeSet::new(), ..Default::default()
                        });
                    }
                    if chunk.len() > 25 {
                        // Wave 2 (50-app) recovers up to 12,000.
                        let rows = chunk.into_iter().filter(|&id| id <= 12_000).map(app).collect();
                        return Ok(CatalogBatchReply {
                            apps: rows, unknown: BTreeSet::new(), ..Default::default()
                        });
                    }
                    // Wave 3 (25-app serial) completes everything: 1..=21_073 games + 21_074..=21_467 non-library.
                    let mut rows = Vec::new();
                    let mut non_lib = BTreeSet::new();
                    for id in chunk {
                        if id <= 21_073 { rows.push(app(id)); } else { non_lib.insert(id); }
                    }
                    Ok(CatalogBatchReply {
                        apps: rows, unknown: non_lib, ..Default::default()
                    })
                }
            },
        ).await.unwrap();

        let sizes = seen_sizes.into_inner().unwrap();
        assert!(sizes.iter().any(|&n| n == 100));
        assert!(sizes.iter().any(|&n| n == 50));
        assert!(sizes.iter().any(|&n| n <= 25));
        let unique_apps: HashSet<AppId> = cache.apps.iter().map(|a| a.app_id).collect();
        assert_eq!(cache.apps.len(), 21_073);
        assert_eq!(unique_apps.len(), 21_073);
        assert_eq!(cache.others.len(), 394);
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(gaps.is_empty(), "complete multi-shard adaptive retry must clear all gaps");
        assert_eq!(ids.len(), cache.apps.len() + cache.others.len());

        // Verify early stop when gentle 25x1 wave makes zero progress (no spinning).
        let mut stalled = Cache { packages: BTreeMap::from([(1, vec![1, 2, 3])]), ..Default::default() };
        let calls = AtomicUsize::new(0);
        let calls_ref = &calls;
        retry_catalog_gaps_adaptive(
            &mut stalled, &[(1, 0)], &HashSet::from([1, 2, 3]), Duration::ZERO, || false,
            |_| async { panic!("package already present") },
            move |_| async move {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(CatalogBatchReply::default())
            },
        ).await.unwrap();
        // Waves: (100,2) -> (50,2) -> (25,1) -> stops immediately after first 0-progress parallel=1 wave.
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(!Gaps::for_refresh(&stalled, &[(1, 0)], &HashSet::from([1, 2, 3]), &HashSet::new()).is_empty());
    }

    #[tokio::test]
    async fn complete_multi_shard_checkpoint_roundtrips_and_partial_refresh_preserves_disk_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pics.json");
        let owner: model::SteamId = (1u64 << 32) | 42;
        let licenses = [(10, 1), (20, 2), (30, 3)];
        let previous: HashSet<AppId> = (1..=500).collect();

        // Seed a legacy ownerless checkpoint on disk (matching wave42g's pics.json).
        let legacy = serde_json::to_vec(&Cache {
            owner: 0, parse_version: PREVIOUS_PARSE_VERSION, language: "schinese".into(),
            full_at: 100, change_number: 42_629_227,
            packages: BTreeMap::from([(10, vec![1, 2])]), apps: vec![app(1), app(2)], ..Default::default()
        }).unwrap();
        std::fs::write(&path, &legacy).unwrap();

        // Assemble a complete 3-package, 512-ID catalog via multi-shard batches + adaptive retry.
        let mut cache = Cache {
            owner,
            parse_version: PARSE_VERSION,
            language: "schinese".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            full_at: 200,
            change_number: 42_630_000,
            packages: BTreeMap::from([
                (10, (1..=200).collect()),
                (20, (201..=400).collect()),
                (30, (401..=512).collect()),
            ]),
            ..Default::default()
        };
        let all_ids: Vec<AppId> = (1..=512).collect();
        fetch_catalog_batches(&mut cache, &all_ids, &previous, |chunk| async move {
            let rows = chunk.into_iter().filter(|&id| id <= 250).map(app).collect();
            Ok((rows, BTreeSet::new()))
        }).await;
        retry_catalog_gaps_adaptive(
            &mut cache, &licenses, &previous, Duration::ZERO, || false,
            |_| async { panic!("packages already loaded") },
            |chunk| async move {
                let mut rows = Vec::new();
                let mut others = BTreeSet::new();
                for id in chunk {
                    if id <= 500 { rows.push(app(id)); } else { others.insert(id); }
                }
                Ok(CatalogBatchReply {
                    apps: rows, unknown: others, ..Default::default()
                })
            },
        ).await.unwrap();

        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(gaps.is_empty());
        let encoded = serde_json::to_vec(&cache).unwrap();
        assert!(write_checkpoint(&path, &cache, &encoded, || Some(owner)).unwrap());
        let saved_bytes = std::fs::read(&path).unwrap();
        assert_eq!(saved_bytes, encoded);

        // Read back from disk and verify owner, compatibility, and zero gaps.
        let reloaded: Cache = crate::offline::read(&path).unwrap();
        let owned = cache_for_owner(owner, reloaded).unwrap();
        let compat = compatible_cache(owned).unwrap();
        assert_eq!((compat.owner, compat.change_number, compat.full_at), (owner, 42_630_000, 200));
        assert!(compat.matches_language("schinese"));
        assert_eq!((compat.apps.len(), compat.others.len(), compat.packages.len()), (500, 12, 3));
        assert!(Gaps::from_cache(&compat, &licenses).is_empty());

        // A later interrupted partial refresh (80/500) must NOT publish a checkpoint
        // and leaves the persisted checkpoint bytes untouched.
        let mut partial = Cache {
            owner, parse_version: PARSE_VERSION, language: "schinese".into(),
            full_at: 300, change_number: 42_630_500,
            packages: compat.packages.clone(), ..Default::default()
        };
        record_catalog_apps(&mut partial, (1..=80).map(app).collect(), BTreeSet::new(), &previous);
        let partial_gaps = Gaps::for_refresh(&partial, &licenses, &previous, &HashSet::new());
        assert!(!partial_gaps.is_empty());
        assert_eq!(partial_gaps.unexplained_previous.len(), 420);
        let checkpoint = (partial.change_number != 0 && partial_gaps.is_empty()).then_some(Checkpoint(partial));
        assert!(checkpoint.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
    }

    #[tokio::test]
    async fn w91_a3_qa_agy009_terminal_rejections_complete_and_persist_checkpoint() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pics.json");
        let owner: model::SteamId = (1u64 << 32) | 91;
        let licenses = [(10, 1), (20, 2)];

        // Reproduce QA-AGY009 scale & exact failure shape:
        // 21,467 total licensed AppIDs, 21,073 previously visible apps in account.json.
        // Last 5 apps are permanent server-side rejections:
        //   - 2 denied_missing_token (21_072, 21_073 — previously visible, now token-denied by Steam)
        //   - 3 inline_rejected (21_465 typeless, 21_466 nameless game, 21_467 bare stub)
        let denied_ids = [21_072, 21_073];
        let inline_rejected_ids = [21_465, 21_466, 21_467];
        let previous: HashSet<AppId> = (1..=21_073).collect();
        let all_ids: Vec<AppId> = (1..=21_467).collect();

        let mut cache = Cache {
            owner,
            parse_version: PARSE_VERSION,
            language: "schinese".into(),
            app_version: env!("CARGO_PKG_VERSION").into(),
            full_at: 1_700_000_000,
            change_number: 42_635_000,
            packages: BTreeMap::from([
                (10, (1..=10_000).collect()),
                (20, (10_001..=21_467).collect()),
            ]),
            ..Default::default()
        };

        // Run through the real PICS row classifier for the tail batch containing all 5 rejections.
        let tail_ids: HashSet<AppId> = (21_070..=21_467).collect();
        let denied_tokens: HashSet<AppId> = denied_ids.iter().copied().collect();
        let mut tail_rows = Vec::new();
        for id in 21_070..=21_467 {
            if denied_ids.contains(&id) {
                tail_rows.push(AppInfo { appid: Some(id), missing_token: Some(true), ..Default::default() });
            } else if id == 21_465 {
                let vdf = r#""appinfo" { "appid" "21465" "common" { "name" "Typeless App" } }"#;
                tail_rows.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
            } else if id == 21_466 {
                let vdf = r#""appinfo" { "appid" "21466" "common" { "type" "Game" } }"#;
                tail_rows.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
            } else if id == 21_467 {
                let vdf = r#""appinfo" { "appid" "21467" }"#;
                tail_rows.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
            } else if id <= 21_071 {
                let vdf = format!(r#""appinfo" {{ "appid" "{id}" "common" {{ "name" "Game {id}" "type" "Game" }} }}"#);
                tail_rows.push(AppInfo { appid: Some(id), buffer: Some(vdf.into_bytes()), ..Default::default() });
            } else {
                let vdf = format!(r#""appinfo" {{ "appid" "{id}" "public_only" "1" }}"#);
                tail_rows.push(AppInfo { appid: Some(id), buffer: Some(vdf.into_bytes()), ..Default::default() });
            }
        }
        let tail_reply = CMsgClientPicsProductInfoResponse { apps: tail_rows, ..Default::default() };
        let (tail_apps, tail_unknown, tail_terminal, tail_counts) = resolve_app_info_rows_classified(
            vec![(tail_ids, vec![tail_reply])], "schinese", true, &denied_tokens,
            |_, _, _| async { FetchHttpResult::TransportErr },
        ).await;
        assert_eq!(tail_counts.denied_missing_token, 2);
        assert_eq!(tail_counts.inline_rejected, 3);
        assert_eq!(tail_terminal.denied_missing_token, BTreeSet::from(denied_ids));
        assert_eq!(tail_terminal.inline_rejected, BTreeSet::from(inline_rejected_ids));

        // Feed the remaining 21,069 apps + classified tail batch through fetch_catalog_batches_counted.
        let tail_apps_arc = std::sync::Arc::new(tail_apps);
        let tail_unknown_arc = std::sync::Arc::new(tail_unknown);
        let tail_terminal_arc = std::sync::Arc::new(tail_terminal);
        fetch_catalog_batches_counted(&mut cache, &all_ids, &previous, CATALOG_BATCH, CATALOG_PARALLEL, |chunk| {
            let tail_apps = tail_apps_arc.clone();
            let tail_unknown = tail_unknown_arc.clone();
            let tail_terminal = tail_terminal_arc.clone();
            async move {
                let set: HashSet<AppId> = chunk.iter().copied().collect();
                let mut rows: Vec<OwnedApp> = chunk.iter().copied().filter(|&id| id < 21_070).map(app).collect();
                rows.extend(tail_apps.iter().filter(|a| set.contains(&a.app_id)).cloned());
                let unknown: BTreeSet<AppId> = tail_unknown.iter().copied().filter(|id| set.contains(id)).collect();
                let mut terminal = TerminalRejections::default();
                for &id in &tail_terminal.denied_missing_token {
                    if set.contains(&id) { terminal.insert_denied_missing_token(id); }
                }
                for &id in &tail_terminal.inline_rejected {
                    if set.contains(&id) { terminal.insert_inline_rejected(id); }
                }
                Ok(CatalogBatchReply { apps: rows, unknown, terminal, ..Default::default() })
            }
        }).await;

        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(gaps.is_empty(), "permanent server-side rejections must allow complete=true");
        assert_eq!(gaps.transient_missing_apps(), 0);
        assert!(gaps.unexplained_previous.is_empty());
        assert!(!gaps.certified_empty());
        assert_eq!(gaps.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });
        assert_eq!(cache.apps.len(), 21_071);
        assert_eq!(cache.others.len(), 391);
        assert_eq!(
            cache.apps.len() + cache.others.len() + gaps.terminal_rejections().total(),
            all_ids.len()
        );

        // Checkpoint is created and persisted to disk cleanly.
        let encoded = serde_json::to_vec(&cache).unwrap();
        let checkpoint = (cache.change_number != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
        assert!(checkpoint.is_some());
        assert!(write_checkpoint(&path, &checkpoint.unwrap().0, &encoded, || Some(owner)).unwrap());

        // Reload checkpoint from disk: terminal rejections round-trip, zero gaps, and
        // incremental updates skip those 5 apps unless Steam reports a PICS change for them.
        let mut reloaded: Cache = crate::offline::read(&path).unwrap();
        assert_eq!(reloaded.terminal_rejections.denied_missing_token, BTreeSet::from(denied_ids));
        assert_eq!(reloaded.terminal_rejections.inline_rejected, BTreeSet::from(inline_rejected_ids));
        assert!(Gaps::from_cache(&reloaded, &licenses).is_empty());
        assert!(apps_to_fetch(&mut reloaded, &HashSet::new()).is_empty());
        assert_eq!(apps_to_fetch(&mut reloaded, &HashSet::from([21_465])), vec![21_465]);
        assert!(!reloaded.terminal_rejections.contains(&21_465));
    }

    #[tokio::test]
    async fn w91_a3_transient_missing_apps_keep_incomplete_and_preserve_no_wipe() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pics.json");
        let owner: model::SteamId = (1u64 << 32) | 92;
        let licenses = [(1, 0)];
        let previous: HashSet<AppId> = (1..=200).collect();

        // Persist an existing good checkpoint so we can prove NO-WIPE keeps disk bytes intact.
        let good = Cache {
            owner, parse_version: PARSE_VERSION, language: "english".into(),
            full_at: 100, change_number: 500,
            packages: BTreeMap::from([(1, (1..=205).collect())]),
            apps: (1..=200).map(app).collect(), ..Default::default()
        };
        let good_bytes = serde_json::to_vec(&good).unwrap();
        std::fs::write(&path, &good_bytes).unwrap();

        // 2 denied_missing_token + 3 inline_rejected PLUS 4 distinct non-terminal faults:
        //   - 196: missing_token=true WITHOUT app_denied_tokens (transient!)
        //   - 197: metadata_only missing_token even WITH app_denied_tokens (non-authoritative!)
        //   - 198: inline buffer carrying wrong appid=999 (AppIdMismatch, never terminal!)
        //   - 199: completely omitted by CM / timed out (transient!)
        let denied_tokens = HashSet::from([197, 201, 202]);
        let normal_reply = CMsgClientPicsProductInfoResponse {
            apps: vec![
                AppInfo { appid: Some(196), missing_token: Some(true), ..Default::default() },
                AppInfo {
                    appid: Some(198),
                    buffer: Some(r#""appinfo" { "appid" "999" "common" { "name" "Wrong" "type" "Game" } }"#.as_bytes().to_vec()),
                    ..Default::default()
                },
                AppInfo { appid: Some(201), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(202), missing_token: Some(true), ..Default::default() },
                AppInfo {
                    appid: Some(203),
                    buffer: Some(r#""appinfo" { "appid" "203" "common" { "name" "No Type" } }"#.as_bytes().to_vec()),
                    ..Default::default()
                },
                AppInfo {
                    appid: Some(204),
                    buffer: Some(r#""appinfo" { "appid" "204" "common" { "type" "Game" } }"#.as_bytes().to_vec()),
                    ..Default::default()
                },
                AppInfo {
                    appid: Some(205),
                    buffer: Some(r#""appinfo" { "appid" "205" }"#.as_bytes().to_vec()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let meta_reply = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true),
            apps: vec![AppInfo { appid: Some(197), missing_token: Some(true), ..Default::default() }],
            ..Default::default()
        };
        let expected: HashSet<AppId> = (196..=205).collect();
        let (rows, unknown, terminal, counts) = resolve_app_info_rows_classified(
            vec![(expected, vec![meta_reply, normal_reply])], "english", true, &denied_tokens,
            |_, _, _| async { FetchHttpResult::TransportErr },
        ).await;
        assert_eq!(counts.denied_missing_token, 2);
        assert_eq!(counts.inline_rejected, 3);
        assert_eq!(counts.appid_mismatch, 1);
        assert_eq!(terminal.denied_missing_token, BTreeSet::from([201, 202]));
        assert_eq!(terminal.inline_rejected, BTreeSet::from([203, 204, 205]));

        let mut cache = Cache {
            owner, parse_version: PARSE_VERSION, language: "english".into(),
            full_at: 200, change_number: 501,
            packages: BTreeMap::from([(1, (1..=205).collect())]),
            apps: (1..=195).chain(std::iter::once(200)).map(app).collect(),
            ..Default::default()
        };
        record_catalog_apps_with_terminal(&mut cache, rows, unknown, terminal, &previous);

        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(!gaps.is_empty(), "transient/non-terminal gaps must keep complete=false");
        assert_eq!(gaps.apps, HashSet::from([196, 197, 198, 199]));
        assert_eq!(gaps.unexplained_previous, HashSet::from([196, 197, 198, 199]));
        assert_eq!(gaps.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });
        assert!(!gaps.preserves(&(1..=200).map(app).collect::<Vec<_>>(), &cache.apps));
        let checkpoint = (cache.change_number != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
        assert!(checkpoint.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), good_bytes);
    }

    #[test]
    fn w91_a3_mass_terminal_rejection_triggers_no_wipe_and_never_certifies_empty() {
        let licenses = [(1, 0)];
        // Mass CM denial: 100 out of 500 previously visible apps denied (20% > 5% and > 64).
        let previous: HashSet<AppId> = (1..=500).collect();
        let mut terminal = TerminalRejections::default();
        for id in 401..=500 {
            terminal.insert_denied_missing_token(id);
        }
        let cache = Cache {
            owner: 17, change_number: 100, full_at: 100,
            packages: BTreeMap::from([(1, (1..=500).collect())]),
            apps: (1..=400).map(app).collect(),
            terminal_rejections: terminal,
            ..Default::default()
        };
        let gaps = Gaps::for_refresh(&cache, &licenses, &previous, &HashSet::new());
        assert!(!gaps.is_empty(), "mass terminal rejection of previous apps must trip NO-WIPE");
        assert_eq!(gaps.unexplained_previous.len(), 100);
        assert_eq!(gaps.apps.len(), 100);
        assert!(!gaps.preserves(&(1..=500).map(app).collect::<Vec<_>>(), &cache.apps));

        // Total wipe to empty library via terminal rejections must NEVER certify empty.
        let small_prev: HashSet<AppId> = (1..=5).collect();
        let mut all_denied = TerminalRejections::default();
        for id in 1..=5 {
            all_denied.insert_denied_missing_token(id);
        }
        let empty_cache = Cache {
            owner: 17, change_number: 100, full_at: 100,
            packages: BTreeMap::from([(1, (1..=5).collect())]),
            apps: Vec::new(),
            terminal_rejections: all_denied,
            ..Default::default()
        };
        let empty_gaps = Gaps::for_refresh(&empty_cache, &licenses, &small_prev, &HashSet::new());
        assert!(!empty_gaps.is_empty());
        assert!(!empty_gaps.certified_empty());
        assert!(!Gaps::from_cache(&empty_cache, &licenses).certified_empty());
    }

    #[tokio::test]
    async fn s0_pics_full_cold_restart_readback_preserves_metadata_accounting_and_zero_wipe() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let dir = tempfile::tempdir().unwrap();
        let pics_path = dir.path().join("pics.json");
        let account_path = dir.path().join("account.json");
        let owner: model::SteamId = (1u64 << 32) | 9201;
        let licenses = [(10, 1), (20, 2)];
        let language = "schinese";
        let full_at = unix_now().max(1_700_000_000);
        let change_number = 42_640_000;

        // 205 total licensed AppIDs:
        //   - 1..=198: valid library games with rich metadata (localized names, artwork, launch, cloud, depots, sort)
        //   - 199..=200: 2 denied_missing_token (previously visible in prior library, within NO-WIPE bound: 2/200 = 1% <= 5%)
        //   - 201..=203: 3 inline_rejected (typeless, nameless game, bare stub)
        //   - 204..=205: 2 non-library stubs (`public_only` -> `others`)
        let denied_ids = [199, 200];
        let inline_rejected_ids = [201, 202, 203];
        let stub_ids = [204, 205];
        let all_ids: Vec<AppId> = (1..=205).collect();
        let initial_previous: HashSet<AppId> = (1..=200).collect();

        // Phase 1: Run a full PICS refresh through the real row classifier, persist pics.json & account.json,
        // capture expected metadata, and drop ALL in-memory PICS/cache state at scope exit.
        let (expected_by_id, persisted_pics_bytes, persisted_account_bytes) = {
            let mut rows_proto = Vec::with_capacity(all_ids.len());
            for &id in &all_ids {
                if denied_ids.contains(&id) {
                    rows_proto.push(AppInfo {
                        appid: Some(id),
                        missing_token: Some(true),
                        ..Default::default()
                    });
                } else if id == 201 {
                    let vdf = r#""appinfo" { "appid" "201" "common" { "name" "Typeless App" } }"#;
                    rows_proto.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
                } else if id == 202 {
                    let vdf = r#""appinfo" { "appid" "202" "common" { "type" "Game" } }"#;
                    rows_proto.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
                } else if id == 203 {
                    let vdf = r#""appinfo" { "appid" "203" }"#;
                    rows_proto.push(AppInfo { appid: Some(id), buffer: Some(vdf.as_bytes().to_vec()), ..Default::default() });
                } else if stub_ids.contains(&id) {
                    let vdf = format!(r#""appinfo" {{ "appid" "{id}" "public_only" "1" }}"#);
                    rows_proto.push(AppInfo { appid: Some(id), buffer: Some(vdf.into_bytes()), ..Default::default() });
                } else {
                    let vdf = format!(
                        r#""appinfo" {{
                            "appid" "{id}"
                            "common" {{
                                "name" "English Game {id}"
                                "type" "Game"
                                "name_localized" {{ "schinese" "中文游戏 {id}" "english" "English Game {id}" }}
                                "header_image" {{ "english" "en/{id}/header.jpg" "schinese" "zh/{id}/header.jpg" }}
                                "steam_release_date" "{}"
                                "review_percentage" "91"
                                "metacritic_score" "84"
                                "steam_deck_compatibility" {{ "category" "3" }}
                                "category" {{ "category_2" "1" "category_28" "1" }}
                                "genres" {{ "1" "1" "2" "25" }}
                            }}
                            "config" {{
                                "installdir" "GameDir_{id}"
                                "launch" {{
                                    "0" {{ "executable" "game_{id}.exe" "arguments" "--fast" "config" {{ "oslist" "windows" }} }}
                                }}
                            }}
                            "depots" {{
                                "{}" {{ "config" {{ "oslist" "windows" }} "manifests" {{ "public" {{ "gid" "{}" "size" "4096" }} }} }}
                            }}
                            "ufs" {{
                                "quota" "1048576"
                                "maxnumfiles" "16"
                                "savefiles" {{
                                    "0" {{ "root" "GameInstall" "path" "saves" "pattern" "*.sav" }}
                                }}
                            }}
                        }}"#,
                        1_600_000_000u64 + u64::from(id),
                        10_000 + id,
                        900_000u64 + u64::from(id),
                    );
                    rows_proto.push(AppInfo { appid: Some(id), buffer: Some(vdf.into_bytes()), ..Default::default() });
                }
            }

            let expected_set: HashSet<AppId> = all_ids.iter().copied().collect();
            let denied_tokens: HashSet<AppId> = denied_ids.iter().copied().collect();
            let reply = CMsgClientPicsProductInfoResponse { apps: rows_proto, ..Default::default() };
            let (classified_apps, classified_unknown, classified_terminal, counts) =
                resolve_app_info_rows_classified(
                    vec![(expected_set, vec![reply])],
                    language,
                    true,
                    &denied_tokens,
                    |_, _, _| async { FetchHttpResult::TransportErr },
                )
                .await;

            assert_eq!(classified_apps.len(), 198);
            assert_eq!(classified_unknown, BTreeSet::from(stub_ids));
            assert_eq!(counts.denied_missing_token, 2);
            assert_eq!(counts.inline_rejected, 3);
            assert_eq!(classified_terminal.denied_missing_token, BTreeSet::from(denied_ids));
            assert_eq!(classified_terminal.inline_rejected, BTreeSet::from(inline_rejected_ids));

            let mut cache = Cache {
                owner,
                parse_version: PARSE_VERSION,
                language: language.into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                full_at,
                change_number,
                packages: BTreeMap::from([
                    (10, (1..=100).collect()),
                    (20, (101..=205).collect()),
                ]),
                ..Default::default()
            };

            let apps_arc = std::sync::Arc::new(classified_apps);
            let unknown_arc = std::sync::Arc::new(classified_unknown);
            let terminal_arc = std::sync::Arc::new(classified_terminal);
            fetch_catalog_batches_counted(
                &mut cache,
                &all_ids,
                &initial_previous,
                CATALOG_BATCH,
                CATALOG_PARALLEL,
                |chunk| {
                    let apps_arc = apps_arc.clone();
                    let unknown_arc = unknown_arc.clone();
                    let terminal_arc = terminal_arc.clone();
                    async move {
                        let set: HashSet<AppId> = chunk.iter().copied().collect();
                        let rows = apps_arc.iter().filter(|a| set.contains(&a.app_id)).cloned().collect();
                        let unknown = unknown_arc.iter().copied().filter(|id| set.contains(id)).collect();
                        let mut terminal = TerminalRejections::default();
                        for &id in &terminal_arc.denied_missing_token {
                            if set.contains(&id) { terminal.insert_denied_missing_token(id); }
                        }
                        for &id in &terminal_arc.inline_rejected {
                            if set.contains(&id) { terminal.insert_inline_rejected(id); }
                        }
                        Ok(CatalogBatchReply { apps: rows, unknown, terminal, ..Default::default() })
                    }
                },
            )
            .await;

            let gaps = Gaps::for_refresh(&cache, &licenses, &initial_previous, &HashSet::new());
            assert!(gaps.is_empty(), "S0-PICS-FULL must complete with denied_missing_token=2 & inline_rejected=3");
            assert_eq!(gaps.transient_missing_apps(), 0);
            assert!(gaps.unexplained_previous.is_empty());
            assert!(!gaps.certified_empty());
            assert_eq!(gaps.terminal_rejections(), TerminalRejectionCounts {
                denied_missing_token: 2,
                inline_rejected: 3,
            });

            let expected_by_id: BTreeMap<AppId, OwnedApp> = cache
                .apps
                .iter()
                .map(|a| (a.app_id, a.clone()))
                .collect();
            let account_snapshot = crate::offline::AccountCache {
                steam_id: owner,
                account: "cold_restart_tester".into(),
                apps: cache.apps.clone(),
                saved: full_at,
                ..Default::default()
            };
            let account_bytes = serde_json::to_vec(&account_snapshot).unwrap();
            crate::store::write_private(&account_path, &account_bytes).unwrap();

            let checkpoint = (cache.change_number != 0 && gaps.is_empty()).then_some(Checkpoint(cache));
            let checkpoint = checkpoint.expect("completed full refresh must emit checkpoint");
            assert!(checkpoint.persist_to(&pics_path).unwrap());

            let pics_bytes = std::fs::read(&pics_path).unwrap();
            (expected_by_id, pics_bytes, account_bytes)
        };
        // All Phase 1 in-memory Cache / Gaps / Checkpoint values are now dropped.

        // Phase 2: Simulate cold restart strictly from disk.
        let reloaded_account: crate::offline::AccountCache = crate::offline::read(&account_path)
            .expect("account.json must reload cleanly after cold restart");
        assert_eq!(reloaded_account.steam_id, owner);
        assert_eq!(reloaded_account.apps.len(), 198, "cold restart must preserve all 198 apps with ZERO wipe");
        let cold_previous: HashSet<AppId> = reloaded_account.apps.iter().map(|a| a.app_id).collect();

        let prior = load_prior_cache(&pics_path, owner)
            .expect("pics.json must reload for verified 64-bit owner");
        let previous_packages = prior.packages.clone();
        let mut reloaded = reusable_cache(Some(prior), language, full_at + 120)
            .expect("cold restart must reuse current-version pics.json without destructive reset");

        // Verify metadata, accounting, and complete==true strictly from disk state.
        assert_eq!(reloaded.owner, owner);
        assert_eq!(reloaded.parse_version, PARSE_VERSION);
        assert_eq!(reloaded.change_number, change_number);
        assert_eq!(reloaded.full_at, full_at);
        assert!(reloaded.matches_language(language));
        assert_eq!(reloaded.apps.len(), 198, "ZERO database wipe on cold restart");
        assert_eq!(reloaded.others, BTreeSet::from(stub_ids));
        assert_eq!(reloaded.terminal_rejections.denied_missing_token, BTreeSet::from(denied_ids));
        assert_eq!(reloaded.terminal_rejections.inline_rejected, BTreeSet::from(inline_rejected_ids));
        assert_eq!(reloaded.terminal_rejections.counts(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });

        // Field-by-field metadata preservation check across every persisted valid app.
        let reloaded_by_id: BTreeMap<AppId, OwnedApp> = reloaded
            .apps
            .iter()
            .map(|a| (a.app_id, a.clone()))
            .collect();
        assert_eq!(reloaded_by_id.len(), expected_by_id.len());
        for (&id, expected) in &expected_by_id {
            let actual = reloaded_by_id.get(&id).expect("missing persisted app after cold restart");
            assert_eq!(actual.name, format!("中文游戏 {id}"));
            assert_eq!(actual.name, expected.name);
            assert_eq!(actual.kind, expected.kind);
            assert_eq!(actual.install_dir, expected.install_dir);
            assert_eq!(actual.launch.len(), expected.launch.len());
            assert_eq!(actual.launch[0].executable, expected.launch[0].executable);
            assert_eq!(actual.launch[0].arguments, expected.launch[0].arguments);
            assert_eq!(actual.art, expected.art);
            assert_eq!(actual.artwork.len(), expected.artwork.len());
            assert_eq!(actual.depots.len(), expected.depots.len());
            assert_eq!(actual.depots[0].id, expected.depots[0].id);
            assert_eq!(actual.cloud.as_ref().map(|c| c.quota), Some(1_048_576));
            assert_eq!(actual.library_sort.release, expected.library_sort.release);
            assert_eq!(actual.library_sort.review_percent, Some(91));
            assert_eq!(actual.library_sort.metacritic, Some(84));
            assert_eq!(actual.categories, expected.categories);
            assert_eq!(actual.genres, expected.genres);
            assert_eq!(actual.deck, 3);
        }

        let cold_gaps_cache = Gaps::from_cache(&reloaded, &licenses);
        assert!(cold_gaps_cache.is_empty(), "reloaded cache must report complete == true");
        assert_eq!(cold_gaps_cache.transient_missing_apps(), 0);
        assert!(!cold_gaps_cache.certified_empty());
        assert_eq!(cold_gaps_cache.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });

        let withdrawn = withdrawn_apps(&previous_packages, &reloaded.packages, &licenses);
        assert!(withdrawn.is_empty());
        let cold_gaps_refresh = Gaps::for_refresh(&reloaded, &licenses, &cold_previous, &withdrawn);
        assert!(cold_gaps_refresh.is_empty(), "cold-restart refresh gate must report complete == true");
        assert_eq!(cold_gaps_refresh.transient_missing_apps(), 0);
        assert!(cold_gaps_refresh.unexplained_previous.is_empty());
        assert_eq!(cold_gaps_refresh.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });

        // Phase 3: Zero-change incremental check after cold restart triggers ZERO re-fetch & ZERO cache reset.
        let no_change_reply = CMsgClientPicsChangesSinceResponse {
            since_change_number: Some(change_number),
            current_change_number: Some(change_number),
            ..Default::default()
        };
        assert!(incremental_from(&no_change_reply, reloaded.change_number));
        assert!(stale_packages(&mut reloaded, &licenses, &HashSet::new()).is_empty());
        let to_fetch = prepare_incremental_app_fetch(&mut reloaded, &HashSet::new(), &cold_previous);
        assert!(to_fetch.is_empty(), "cold-restart incremental with 0 changes must not re-fetch or wipe");
        assert_eq!(reloaded.apps.len(), 198);
        assert_eq!(reloaded.terminal_rejections.counts(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });
        assert!(Checkpoint(reloaded).persist_to(&pics_path).unwrap());

        // Phase 4: A post-restart interrupted incremental update (app 42 changed, fetch fails transiently)
        // must NOT publish a checkpoint or wipe persisted pics.json / account.json on disk.
        let mut interrupted = reusable_cache(load_prior_cache(&pics_path, owner), language, full_at + 240).unwrap();
        let refetch_one = prepare_incremental_app_fetch(&mut interrupted, &HashSet::from([42]), &cold_previous);
        assert_eq!(refetch_one, vec![42]);
        assert_eq!(interrupted.apps.len(), 197);
        let interrupted_gaps = Gaps::for_refresh(&interrupted, &licenses, &cold_previous, &HashSet::new());
        assert!(!interrupted_gaps.is_empty());
        assert_eq!(interrupted_gaps.apps, HashSet::from([42]));
        assert_eq!(interrupted_gaps.unexplained_previous, HashSet::from([42]));
        let blocked_checkpoint = (interrupted.change_number != 0 && interrupted_gaps.is_empty())
            .then_some(Checkpoint(interrupted));
        assert!(blocked_checkpoint.is_none());
        assert_eq!(std::fs::read(&pics_path).unwrap(), persisted_pics_bytes);
        assert_eq!(std::fs::read(&account_path).unwrap(), persisted_account_bytes);
    }

    #[test]
    fn s0_pics_full_cold_restart_with_stale_account_refetches_only_previous_denied_without_wipe() {
        let dir = tempfile::tempdir().unwrap();
        let pics_path = dir.path().join("pics.json");
        let owner: model::SteamId = (1u64 << 32) | 9202;
        let licenses = [(10, 1)];
        let full_at = unix_now().max(1_700_000_000);
        let change_number = 42_640_100;

        // Persist a completed PICS checkpoint (1..=198 valid, 199..=200 denied_missing_token,
        // 201..=203 inline_rejected).
        let catalog = Catalog::fixture_full_persistable(
            owner,
            "schinese",
            full_at,
            change_number,
            &licenses,
            BTreeMap::from([(10, (1..=203).collect())]),
            (1..=198).map(app).collect(),
            &[199, 200],
            &[201, 202, 203],
            &(1..=200).collect::<Vec<_>>(),
        );
        assert!(catalog.gaps.is_empty());
        assert!(catalog.checkpoint.as_ref().unwrap().persist_to(&pics_path).unwrap());
        drop(catalog);

        // Simulate crash where pics.json flushed, but stale account.json still contained 199..=200.
        let stale_previous: HashSet<AppId> = (1..=200).collect();
        let mut reloaded = reusable_cache(load_prior_cache(&pics_path, owner), "schinese", full_at + 30)
            .expect("cold restart must still reuse pics.json");
        let refetch = prepare_incremental_app_fetch(&mut reloaded, &HashSet::new(), &stale_previous);
        // Only the 2 previously-visible denied apps are re-verified; all 198 valid apps and
        // 3 non-previous inline_rejected apps stay intact without triggering a full reset.
        assert_eq!(refetch, vec![199, 200]);
        assert_eq!(reloaded.apps.len(), 198);
        assert_eq!(reloaded.terminal_rejections.inline_rejected, BTreeSet::from([201, 202, 203]));

        // When Steam re-confirms denied_missing_token for 199..=200, completion & accounting hold.
        let mut confirmed = TerminalRejections::default();
        confirmed.insert_denied_missing_token(199);
        confirmed.insert_denied_missing_token(200);
        record_catalog_apps_with_terminal(&mut reloaded, Vec::new(), BTreeSet::new(), confirmed, &stale_previous);
        let gaps = Gaps::for_refresh(&reloaded, &licenses, &stale_previous, &HashSet::new());
        assert!(gaps.is_empty());
        assert_eq!(gaps.terminal_rejections(), TerminalRejectionCounts {
            denied_missing_token: 2,
            inline_rejected: 3,
        });
        assert_eq!(reloaded.apps.len(), 198);
    }

    #[tokio::test]
    async fn re4_p1_http_sha1_verified_rejected_becomes_terminal_and_common_stub_becomes_non_library() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let valid_game = r#""appinfo" { "appid" "701" "common" { "name" "HTTP Game" "type" "Game" } }"#;
        let http_typeless_named = r#""appinfo" { "appid" "702" "common" { "name" "No Type HTTP" } }"#;
        let http_common_stub = r#""appinfo" { "appid" "703" "common" { "releasestate" "disabled" } }"#;
        let http_mismatch = r#""appinfo" { "appid" "999" "common" { "name" "Wrong App" "type" "Game" } }"#;
        let inline_common_stub = r#""appinfo" { "appid" "705" "common" { } }"#;

        let sha_701 = Sha1::digest(valid_game.as_bytes()).to_vec();
        let sha_702 = Sha1::digest(http_typeless_named.as_bytes()).to_vec();
        let sha_703 = Sha1::digest(http_common_stub.as_bytes()).to_vec();
        let sha_704 = Sha1::digest(http_mismatch.as_bytes()).to_vec();

        let reply = CMsgClientPicsProductInfoResponse {
            http_host: Some("clientconfig.akamai.steamstatic.com".into()),
            apps: vec![
                AppInfo { appid: Some(701), change_number: Some(11), sha: Some(sha_701.clone()), ..Default::default() },
                AppInfo { appid: Some(702), change_number: Some(12), sha: Some(sha_702.clone()), ..Default::default() },
                AppInfo { appid: Some(703), change_number: Some(13), sha: Some(sha_703.clone()), ..Default::default() },
                AppInfo { appid: Some(704), change_number: Some(14), sha: Some(sha_704.clone()), ..Default::default() },
                AppInfo {
                    appid: Some(705),
                    change_number: Some(15),
                    sha: Some(Sha1::digest(inline_common_stub.as_bytes()).to_vec()),
                    buffer: Some(inline_common_stub.as_bytes().to_vec()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let expected: HashSet<AppId> = (701..=705).collect();
        let (rows, unknown, terminal, meta, _, counts) = resolve_app_info_rows_detailed(
            vec![(expected, vec![reply])],
            "english",
            true,
            &HashSet::new(),
            &HashSet::new(),
            |id, _, sha| async move {
                let body = match id {
                    701 => valid_game,
                    702 => http_typeless_named,
                    703 => http_common_stub,
                    704 => http_mismatch,
                    _ => return FetchHttpResult::TransportErr,
                };
                match decode_and_verify_pics(body.as_bytes(), &sha) {
                    Some(text) => FetchHttpResult::Ok(text),
                    None => FetchHttpResult::ShaMismatch,
                }
            },
        )
        .await;

        assert_eq!(rows.iter().map(|a| a.app_id).collect::<Vec<_>>(), vec![701]);
        // 703 (HTTP) and 705 (inline) have `appid`-matching `common` stubs without `type`/`name` -> NonLibraryStub (`unknown`).
        assert_eq!(unknown, BTreeSet::from([703, 705]));
        // 702 (HTTP SHA-1 verified, ParsedApp::Rejected) -> recorded in `terminal.inline_rejected`.
        assert_eq!(terminal.inline_rejected, BTreeSet::from([702]));
        // 704 (AppIdMismatch) MUST remain non-terminal (neither in `unknown` nor `terminal`).
        assert!(!terminal.contains(&704) && !unknown.contains(&704));
        assert_eq!(counts.http_parse_rejected, 2);
        assert_eq!(counts.appid_mismatch, 1);
        assert_eq!(counts.non_library_stubs, 2);
        assert!(meta.contains_key(&701) && meta.contains_key(&703) && meta.contains_key(&705));
        assert!(!meta.contains_key(&702) && !meta.contains_key(&704));

        // Catalog with 701, 702, 703, 705 completes (`gaps.is_empty()`); including 704 stays incomplete!
        let mut cache = Cache {
            packages: BTreeMap::from([(1, vec![701, 702, 703, 705])]),
            ..Default::default()
        };
        record_catalog_apps_with_meta(&mut cache, rows.clone(), unknown.clone(), terminal.clone(), meta.clone(), &HashSet::new());
        assert!(Gaps::from_cache(&cache, &[(1, 0)]).is_empty());

        cache.packages.insert(1, vec![701, 702, 703, 704, 705]);
        let gaps_with_mismatch = Gaps::from_cache(&cache, &[(1, 0)]);
        assert!(!gaps_with_mismatch.is_empty());
        assert_eq!(gaps_with_mismatch.apps, HashSet::from([704]));
    }

    #[test]
    fn re4_p2_unknown_and_denied_packages_are_terminal_without_locking_gaps_or_wiping_previous() {
        use c_msg_client_pics_product_info_response::PackageInfo;
        let mut valid_pkg_buf = vec![1, 0, 0, 0];
        valid_pkg_buf.extend_from_slice(b"\x0010\x00\x00appids\x00\x010\x00440\x00\x08\x08\x08");

        let resp = CMsgClientPicsProductInfoResponse {
            unknown_packageids: vec![20, 999], // 999 is foreign and must be ignored
            packages: vec![
                PackageInfo {
                    packageid: Some(10),
                    change_number: Some(5001),
                    buffer: Some(valid_pkg_buf),
                    ..Default::default()
                },
                PackageInfo {
                    packageid: Some(30),
                    missing_token: Some(true),
                    ..Default::default()
                },
                PackageInfo {
                    packageid: Some(40),
                    missing_token: Some(true),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let meta_resp = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true),
            unknown_packageids: vec![40],
            ..Default::default()
        };

        let expected = HashSet::from([10, 20, 30, 40]);
        let denied_tokens = HashSet::from([30]);
        let (pkgs, changes, terminal_pkgs, unconfirmed_missing) =
            classify_package_info_replies(vec![(expected, vec![meta_resp, resp])], &denied_tokens);
        assert_eq!(pkgs, BTreeMap::from([(10, vec![440])]));
        assert_eq!(changes, BTreeMap::from([(10, 5001)]));
        // 20 from unknown_packageids, 30 from denied_tokens + missing_token; 40 remains unconfirmed transient!
        assert_eq!(terminal_pkgs, BTreeSet::from([20, 30]));
        assert_eq!(unconfirmed_missing, BTreeSet::from([40]));

        let licenses = [(10, 1), (20, 2), (30, 3)];
        let mut cache = Cache {
            owner: 17,
            change_number: 100,
            full_at: 100,
            ..Default::default()
        };
        record_packages_detailed(
            &mut cache,
            &licenses,
            PackageAppsReply {
                packages: pkgs,
                package_changes: changes,
                denied_or_unknown: terminal_pkgs,
            },
        );
        record_apps(&mut cache, vec![app(440)], BTreeSet::new());

        // Obsolete/revoked packages 20 & 30 MUST NOT permanently lock `gaps.packages = true`!
        let gaps = Gaps::for_refresh(&cache, &licenses, &HashSet::from([440]), &HashSet::new());
        assert!(gaps.is_empty());
        assert!(!gaps.has_package_gaps());
        assert_eq!(gaps.terminal_rejected_packages(), 2);
        assert!(!gaps.certified_empty());

        // `stale_packages` skips confirmed denied/unknown packages unless reported changed.
        assert!(stale_packages(&mut cache, &licenses, &HashSet::new()).is_empty());
        assert_eq!(stale_packages(&mut cache, &licenses, &HashSet::from([20])), vec![(20, 2)]);
        assert!(!cache.terminal_rejections.contains_package(&20));

        // NO-WIPE redline: if a now-unknown package previously uniquely owned a visible app (555),
        // `withdrawn_apps` keeps it unwithdrawn and `Gaps::for_refresh` blocks completion!
        cache.terminal_rejections.insert_denied_or_unknown_package(20);
        let prior_packages = BTreeMap::from([(10, vec![440]), (20, vec![555])]);
        let withdrawn = withdrawn_apps(&prior_packages, &cache.packages, &licenses);
        assert!(withdrawn.is_empty());
        let no_wipe_gaps = Gaps::for_refresh(&cache, &licenses, &HashSet::from([440, 555]), &withdrawn);
        assert!(!no_wipe_gaps.is_empty());
        assert_eq!(no_wipe_gaps.unexplained_previous, HashSet::from([555]));

        // Serialization round-trip & backwards compatibility with legacy JSON without the field.
        let roundtrip: Cache = serde_json::from_str(&serde_json::to_string(&cache).unwrap()).unwrap();
        assert_eq!(roundtrip.terminal_rejections.denied_or_unknown_packages, BTreeSet::from([20, 30]));
        assert_eq!(roundtrip.package_changes.get(&10), Some(&5001));
    }

    #[tokio::test]
    async fn re4_p3_zero_token_missing_token_retry_confirms_terminal_denial_and_preserves_transient_errors() {
        use c_msg_client_pics_product_info_response::AppInfo;
        let pass1 = CMsgClientPicsProductInfoResponse {
            apps: vec![
                AppInfo { appid: Some(601), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(602), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(603), missing_token: Some(true), ..Default::default() },
                AppInfo { appid: Some(604), missing_token: Some(true), ..Default::default() },
                // 605 had NO token entry in `tokens` at all -> must NOT be auto-confirmed as zero-token denial.
                AppInfo { appid: Some(605), missing_token: Some(true), ..Default::default() },
            ],
            ..Default::default()
        };
        let initial_tokens = HashMap::from([(601, 0u64), (602, 0u64), (603, 0u64), (604, 0u64)]);
        let expected: HashSet<AppId> = (601..=605).collect();

        let (apps, unknown, terminal, _meta, extra_toks, counts) = resolve_app_info_with_zero_token_retry(
            vec![(expected, vec![pass1])],
            &initial_tokens,
            &HashSet::new(),
            "english",
            true,
            |retry_ids| async move {
                assert_eq!(retry_ids, vec![601, 602, 603, 604]);
                Ok((
                    HashMap::from([(601, 0u64), (603, 99_887_766u64), (604, 0u64)]),
                    HashSet::from([602]),
                    TokenCounts { requested: 4, present: 3, zero_tokens: 2, denied: 1, conflicts: 0 },
                ))
            },
            |retry_ids, retry_toks| async move {
                assert_eq!(retry_ids, vec![601, 602, 603, 604]);
                assert_eq!(retry_toks.get(&603), Some(&99_887_766));
                let ok_603 = r#""appinfo" { "appid" "603" "common" { "name" "Recovered 603" "type" "Game" } }"#;
                let normal_retry = CMsgClientPicsProductInfoResponse {
                    apps: vec![
                        // 601: still token=0 AND missing_token=true without buffer -> terminal denied_missing_token!
                        AppInfo { appid: Some(601), missing_token: Some(true), ..Default::default() },
                        // 602: in app_denied_tokens AND missing_token=true -> terminal denied_missing_token!
                        AppInfo { appid: Some(602), missing_token: Some(true), ..Default::default() },
                        // 603: recovered with fresh non-zero token!
                        AppInfo { appid: Some(603), buffer: Some(ok_603.as_bytes().to_vec()), ..Default::default() },
                    ],
                    ..Default::default()
                };
                // 604: metadata_only response MUST NOT confirm terminal denial!
                let meta_retry = CMsgClientPicsProductInfoResponse {
                    meta_data_only: Some(true),
                    apps: vec![AppInfo { appid: Some(604), missing_token: Some(true), ..Default::default() }],
                    ..Default::default()
                };
                Ok(vec![(HashSet::from([601, 602, 603, 604]), vec![meta_retry, normal_retry])])
            },
            |_, _, _| async { FetchHttpResult::TransportErr },
        )
        .await;

        assert_eq!(apps.iter().map(|a| a.app_id).collect::<Vec<_>>(), vec![603]);
        assert!(unknown.is_empty());
        assert_eq!(terminal.denied_missing_token, BTreeSet::from([601, 602]));
        assert_eq!(counts.zero_token_denied_missing_token, 1);
        assert_eq!(counts.denied_missing_token, 2);
        assert_eq!(extra_toks.requested, 4);
        assert!(!terminal.contains(&604) && !terminal.contains(&605));
    }

    #[test]
    fn re4_p4_cache_decoupled_from_pkg_version_and_meta_data_only_sweep_preserves_unchanged_apps() {
        use c_msg_client_pics_product_info_response::{AppInfo, PackageInfo};

        // 1. Legacy pics.json without `app_meta` or `package_changes` loads cleanly (`#[serde(default)]`).
        let legacy_json = r#"{
            "owner": 17,
            "parse_version": 21,
            "language": "english",
            "app_version": "0.0.1-legacy",
            "full_at": 1700000000,
            "change_number": 42000,
            "packages": {"1": [10]},
            "apps": [],
            "others": []
        }"#;
        let legacy_loaded: Cache = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy_loaded.app_meta.is_empty());
        assert!(legacy_loaded.package_changes.is_empty());

        // 2. `reusable_cache()` is decoupled from `env!("CARGO_PKG_VERSION")`:
        //    a cache written by an older Aurora release with the same PARSE_VERSION + language is reused!
        let sha_a = [0xAAu8; 20];
        let sha_b = [0xBBu8; 20];
        let sha_c = [0xCCu8; 20];
        let sha_d = [0xDDu8; 20];
        let mut cached = Cache {
            owner: 17,
            public_confirmation: None,
            parse_version: PARSE_VERSION,
            language: "schinese".into(),
            app_version: "0.0.1-previous-release".into(),
            full_at: 1_700_000_000,
            change_number: 42_500_000,
            packages: BTreeMap::from([(1, vec![10, 11, 12, 13]), (2, vec![20])]),
            package_changes: BTreeMap::from([(1, 1001), (2, 2001)]),
            apps: vec![app(10), app(11), app(12), app(20)],
            app_meta: BTreeMap::from([
                (10, (500, sha_a)),
                (11, (501, sha_b)),
                (12, (502, sha_c)),
                (20, (520, sha_d)),
            ]),
            others: BTreeSet::from([13]),
            terminal_rejections: TerminalRejections::default(),
        };
        let encoded = serde_json::to_string(&cached).unwrap();
        let decoded: Cache = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.app_meta.len(), 4);
        assert_eq!(decoded.package_changes.get(&1), Some(&1001));

        let reused = reusable_cache(Some(decoded), "schinese", 1_700_000_100)
            .expect("different CARGO_PKG_VERSION with matching PARSE_VERSION must reuse cache");
        assert_eq!(reused.apps.len(), 4);

        // Even past `FULL_EVERY`, `sweepable_cache()` preserves local cache for Phase A sweep!
        assert!(reusable_cache(Some(Cache {
            owner: 17, parse_version: PARSE_VERSION, language: "schinese".into(),
            app_version: "0.0.1".into(), full_at: 1_700_000_000, change_number: 42_500_000,
            ..Default::default()
        }), "schinese", 1_700_000_000 + FULL_EVERY + 1).is_none());
        assert!(sweepable_cache(Some(Cache {
            owner: 17, parse_version: PARSE_VERSION, language: "schinese".into(),
            app_version: "0.0.1".into(), full_at: 1_700_000_000, change_number: 42_500_000,
            ..Default::default()
        }), "schinese").is_some());

        // 3. Phase A1 Package metadata sweep: pkg 1 unchanged (1001), pkg 2 changed (2001 -> 2002), pkg 3 new.
        let licenses = [(1, 0), (2, 0), (3, 0)];
        let pkg_sweep_reply = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true),
            packages: vec![
                PackageInfo { packageid: Some(1), change_number: Some(1001), ..Default::default() },
                PackageInfo { packageid: Some(2), change_number: Some(2002), ..Default::default() },
            ],
            ..Default::default()
        };
        let dirty_pkgs = diff_package_metadata_sweep(
            &mut cached,
            &licenses,
            vec![(HashSet::from([1, 2]), vec![pkg_sweep_reply])],
        );
        assert_eq!(dirty_pkgs, vec![(2, 0), (3, 0)]);
        assert_eq!(cached.packages.get(&1), Some(&vec![10, 11, 12, 13]));
        // Simulate Phase B package update for dirty pkg 2 & new pkg 3 (adds app 30).
        cached.packages.insert(2, vec![20]);
        cached.package_changes.insert(2, 2002);
        cached.packages.insert(3, vec![30]);
        cached.package_changes.insert(3, 3001);

        // 4. Phase A2 App metadata sweep (`meta_data_only=true`):
        //    - 10 & 20: unchanged `(change_number, sha)` -> KEPT in `cache.apps` without wiping!
        //    - 11: `change_number` bumped (501 -> 599) -> dirty!
        //    - 12: `sha` changed (`sha_c` -> `[0xEE; 20]`) -> dirty!
        //    - 13: no `app_meta` entry -> dirty!
        //    - 30: new app, `missing_token=true` in sweep -> dirty!
        let app_sweep_reply = CMsgClientPicsProductInfoResponse {
            meta_data_only: Some(true),
            apps: vec![
                AppInfo { appid: Some(10), change_number: Some(500), sha: Some(sha_a.to_vec()), ..Default::default() },
                AppInfo { appid: Some(11), change_number: Some(599), sha: Some(sha_b.to_vec()), ..Default::default() },
                AppInfo { appid: Some(12), change_number: Some(502), sha: Some(vec![0xEE; 20]), ..Default::default() },
                AppInfo { appid: Some(20), change_number: Some(520), sha: Some(sha_d.to_vec()), ..Default::default() },
                AppInfo { appid: Some(30), missing_token: Some(true), ..Default::default() },
            ],
            ..Default::default()
        };
        let sweep = collect_app_metadata_sweep(vec![(HashSet::from([10, 11, 12, 13, 20, 30]), vec![app_sweep_reply])]);
        assert_eq!(sweep.missing_token_count, 1);
        let (dirty_apps, kept_apps) =
            apply_app_metadata_sweep(&mut cached, &sweep, &HashSet::from([10, 11, 12, 20]));
        assert_eq!(kept_apps, 2, "unchanged apps 10 and 20 must stay in cache.apps without wipe");
        assert_eq!(cached.apps.iter().map(|a| a.app_id).collect::<Vec<_>>(), vec![10, 20]);
        assert_eq!(dirty_apps, vec![11, 12, 13, 30]);
    }

    #[test]
    fn re4_p5_no_wipe_bound_allows_386_denied_on_21k_library_and_blocks_over_5_percent() {
        let licenses = [(1, 0)];
        let total = 21_073u32;
        let previous: HashSet<AppId> = (1..=total).collect();

        // 386 CM-denied tokens on a 21,073-app library (1.83% <= 5%, visible = 20,687 > 0):
        // MUST NOT be hard-truncated at 64!
        let mut denied_386 = TerminalRejections::default();
        for id in (total - 385)..=total {
            denied_386.insert_denied_missing_token(id);
        }
        let cache_386 = Cache {
            owner: 17,
            change_number: 100,
            full_at: 100,
            packages: BTreeMap::from([(1, (1..=total).collect())]),
            apps: (1..=(total - 386)).map(app).collect(),
            terminal_rejections: denied_386,
            ..Default::default()
        };
        let gaps_386 = Gaps::for_refresh(&cache_386, &licenses, &previous, &HashSet::new());
        assert!(gaps_386.is_empty(), "386 denied tokens on 21k library (1.83% <= 5%) must complete");
        assert_eq!(gaps_386.terminal_rejections().denied_missing_token, 386);
        assert_eq!(gaps_386.transient_missing_apps(), 0);

        // 1,054 CM-denied tokens on 21,073 apps (5.002% > 5%): MUST trigger NO-WIPE!
        let mut denied_over = TerminalRejections::default();
        for id in (total - 1_053)..=total {
            denied_over.insert_denied_missing_token(id);
        }
        let cache_over = Cache {
            owner: 17,
            change_number: 100,
            full_at: 100,
            packages: BTreeMap::from([(1, (1..=total).collect())]),
            apps: (1..=(total - 1_054)).map(app).collect(),
            terminal_rejections: denied_over,
            ..Default::default()
        };
        let gaps_over = Gaps::for_refresh(&cache_over, &licenses, &previous, &HashSet::new());
        assert!(!gaps_over.is_empty(), ">5% denied tokens on 21k library must trip NO-WIPE");
        assert_eq!(gaps_over.unexplained_previous.len(), 1_054);

        // Small library checks: 500 apps -> 25 (5%) allowed, 26 (5.2%) rejected; visible=0 always rejected.
        assert!(terminal_previous_within_no_wipe_bound(25, 500, 475));
        assert!(!terminal_previous_within_no_wipe_bound(26, 500, 474));
        assert!(!terminal_previous_within_no_wipe_bound(1, 500, 0));
        assert!(terminal_previous_within_no_wipe_bound(386, 21_073, 20_687));
        assert!(!terminal_previous_within_no_wipe_bound(1_054, 21_073, 20_019));
    }
}

#[cfg(test)]
mod w177_library_tests {
    use super::*;
    #[test]
    fn w177_pic_keys_and_account_acquisition() {
        let app = parse_app(11, r#""appinfo" { "common" { "type" "game" "steam_release_date" "123" "review_percentage" "87" "metacritic_score" "79" } }"#).unwrap();
        assert_eq!((app.library_sort.release, app.library_sort.review_percent, app.library_sort.metacritic), (Some(123), Some(87), Some(79)));
        let packages = BTreeMap::from([(1, vec![11,12]), (2, vec![11]), (3, vec![13])]);
        assert_eq!(first_acquisition(&packages, &[(1, 120),(2, 100),(3, 0),(4,90)]), HashMap::from([(11,100),(12,120)]));
    }
}


#[cfg(test)]
mod w106_manual_download_pics_tests {
    use super::*;

    #[test]
    fn w106_manual_download_memberships_do_not_use_stale_or_denied_packages_as_absence() {
        let mut cache=Cache::default();
        cache.packages.insert(1,vec![212680,3029110]);
        cache.packages.insert(9,vec![9999]); // no longer in current licenses
        cache.terminal_rejections.insert_denied_or_unknown_package(2);
        let (owned,complete)=manual_membership(&cache,&[(1,0),(2,0)]);
        assert_eq!(owned,HashSet::from([212680,3029110]));
        assert!(!complete);
        cache.packages.insert(2,vec![]); // explicit valid empty membership
        let (_,complete)=manual_membership(&cache,&[(1,0),(2,0)]);
        assert!(complete);
    }

    #[test]
    fn w110_manual_membership_accepts_explicit_decoded_subid_zero_without_granting_unowned_apps() {
        let mut cache = Cache::default();
        // Package 0 in licenses before PICS decodes it: grants nothing and stays incomplete.
        let (owned, complete) = manual_membership(&cache, &[(0, 0), (11010, 0)]);
        assert!(owned.is_empty());
        assert!(!complete);

        // Positively decoded Steam Comp Sub (SubID 0) + licensed paid package 11010.
        // AppID 0 inside a package buffer must still be filtered out.
        cache.packages.insert(0, vec![0, 3029110, 1493710, 1628350]);
        cache.packages.insert(11010, vec![48000]);
        // Unlicensed stale package must never grant ownership.
        cache.packages.insert(74780, vec![391540]);

        let (owned, complete) = manual_membership(&cache, &[(0, 0), (11010, 0)]);
        assert!(complete, "all licensed packages including SubID 0 are positively decoded");
        assert!(owned.contains(&3029110), "SubID 0 grants Lepton 11 membership");
        assert!(owned.contains(&1493710) && owned.contains(&1628350));
        assert!(owned.contains(&48000));
        assert!(!owned.contains(&0), "AppID 0 must always be filtered");
        assert!(!owned.contains(&391540), "unlicensed paid app must stay unowned");
        assert!(!owned.contains(&999999), "unknown unowned paid app must stay unowned");

        // If SubID 0 is NOT in the accepted license list, cached package 0 grants nothing.
        let (owned_without_sub0, complete_without_sub0) = manual_membership(&cache, &[(11010, 0)]);
        assert!(complete_without_sub0);
        assert_eq!(owned_without_sub0, HashSet::from([48000]));

        // A malformed PICS reply missing `packageid` (`None`) must never spoof SubID 0,
        // while an explicit `packageid: Some(0)` with a valid VDF buffer decodes cleanly.
        let mut valid_sub0_buf = vec![1, 0, 0, 0];
        valid_sub0_buf.extend_from_slice(b"\x000\x00\x00appids\x00\x010\x003029110\x00\x08\x08\x08");
        let spoof_reply = CMsgClientPicsProductInfoResponse {
            packages: vec![c_msg_client_pics_product_info_response::PackageInfo {
                packageid: None,
                change_number: Some(42),
                buffer: Some(valid_sub0_buf.clone()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (decoded, _, _, _) =
            classify_package_info_replies(vec![(HashSet::from([0]), vec![spoof_reply])], &HashSet::new());
        assert!(!decoded.contains_key(&0), "missing packageid field must not spoof SubID 0");

        let legit_reply = CMsgClientPicsProductInfoResponse {
            packages: vec![c_msg_client_pics_product_info_response::PackageInfo {
                packageid: Some(0),
                change_number: Some(42),
                buffer: Some(valid_sub0_buf),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (decoded, _, _, _) =
            classify_package_info_replies(vec![(HashSet::from([0]), vec![legit_reply])], &HashSet::new());
        assert_eq!(decoded.get(&0), Some(&vec![3029110]));
    }

    #[test]
    fn w106_manual_download_targeted_pics_requires_one_exact_library_row() {
        let app=|id|OwnedApp{app_id:id,kind:"game".into(),..Default::default()};
        let row=|apps|CatalogBatchReply{apps,..Default::default()};
        assert_eq!(exact_manual_metadata(row(vec![app(212680)]),212680).unwrap().app_id,212680);
        assert!(exact_manual_metadata(row(vec![app(3029110)]),212680).is_none());
        assert!(exact_manual_metadata(row(vec![app(212680),app(212680)]),212680).is_none());
        let mut bad=row(vec![app(212680)]);
        bad.counts.appid_mismatch=1;
        assert!(exact_manual_metadata(bad,212680).is_none());
        let mut bad=row(vec![app(212680)]);
        bad.unknown.insert(212680);
        assert!(exact_manual_metadata(bad,212680).is_none());
    }
}
