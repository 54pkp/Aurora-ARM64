//! Top installed apps across libraries. Each physical library/AppID pair
//! contributes once; the only receiver is still the existing app-global Manage.

use std::collections::BTreeMap;
use std::path::Path;

use model::AppId;

use super::{StorageEntry, storage_details::{CachedCopy, DetailGameKind}};

const LIMIT: usize = 24;

/// Keep the quantity that determines the rank visible before a long title.
pub(super) fn rank_heading(name: &str, size: &str, qualifier: &str, steam: bool) -> String {
    // Both amount and its recording scope must survive long-title elision.
    if steam { format!("{size} · {qualifier} · {name}") }
    else { format!("{name} · {qualifier} {size}") }
}

#[test]
fn rank_caption_preserves_default_and_prioritizes_size_on_steam() {
    let long = "遊戲".repeat(100);
    assert!(rank_heading(&long, "42 GiB", "recorded", true).starts_with("42 GiB · "));
    assert!(rank_heading(&long, "42 GiB", "recorded", true).starts_with("42 GiB · recorded · "));
    assert_eq!(rank_heading(&long, "42 GiB", "recorded", false), format!("{long} · recorded 42 GiB"));
}

pub(super) fn row_key(app_id: AppId) -> String {
    // Preserve the old app-global row identity, now emitted at most once.
    format!("storage-game-{app_id}")
}

#[derive(Clone, Copy)]
pub(super) struct TopApp<'a> {
    pub app_id: AppId,
    pub name: &'a str,
    pub copy_count: usize,
    pub base_bytes: u64,
    pub shader_cache_bytes: u64,
    pub compatdata_bytes: u64,
    pub workshop_bytes: u64,
    // Preserve exact ordering of the recorded inputs even if the legacy
    // bounded presentation quantities reach their u64 ceiling.
    wide: [u128; 4],
}

impl TopApp<'_> {
    pub(super) fn measured_bytes(self) -> u64 {
        self.base_bytes
            .saturating_add(self.shader_cache_bytes)
            .saturating_add(self.compatdata_bytes)
            .saturating_add(self.workshop_bytes)
    }

    pub(super) fn measured_rank(self) -> u128 {
        self.wide.into_iter().fold(0u128, u128::saturating_add)
    }

    pub(super) fn aux_rank(self) -> [u128; 3] {
        [self.wide[1], self.wide[2], self.wide[3]]
    }
}

/// The storage capacity formatter takes u64. Never wrap or print a saturated
/// aggregate as an exact measurement; use the localized bounded lower limit.
pub(super) fn recorded_bytes_label(bytes: u128) -> String {
    let display = super::storage_details::capacity_amount;
    u64::try_from(bytes).map(display)
        .unwrap_or_else(|_| format!("≥ {}", display(u64::MAX)))
}

struct Aggregate<'a> {
    app: TopApp<'a>,
    name_root: &'a Path,
}

/// A same-root free-space receipt establishes an observed volume, not an
/// unconditional claim that its recorded manifests still belong to it.
/// As in the first-paint storage path, a known entirely free volume
/// contradicts retained copy rows. Likewise, free > total cannot authorize
/// a rank. No known total is not evidence of an empty volume.
fn legacy_copy_observation_is_usable(entry: &StorageEntry) -> bool {
    super::storage_details::entry_is_observed(entry)
        && entry.breakdown.free_space_bytes.is_some_and(|available| {
            let total = entry.mount_summary.total_bytes;
            total == 0 || available < total
        })
}

/// One copy identity per root/AppId. Repeated identical rows contribute only
/// once; conflicting directories or byte observations withhold that AppId.
fn distinct_copies(entry: &StorageEntry) -> Vec<&CachedCopy> {
    if !legacy_copy_observation_is_usable(entry) {
        return Vec::new();
    }
    distinct_observed_copies(&entry.cached_copies)
}

fn distinct_observed_copies(copies: &[CachedCopy]) -> Vec<&CachedCopy> {
    let mut by_library_app: BTreeMap<AppId, Option<&CachedCopy>> = BTreeMap::new();
    for copy in copies {
        if copy.app_id == 0 {
            continue;
        }
        by_library_app
            .entry(copy.app_id)
            .and_modify(|observed| {
                let Some(previous) = *observed else { return };
                // One manifest per Steam library/AppId. A different directory,
                // missing identity, or conflicting sizes does not authorize
                // attaching these auxiliary bytes to either observation.
                if copy.install_dir != previous.install_dir
                    || copy.base_bytes != previous.base_bytes
                    || copy.install_dir.as_os_str().is_empty()
                {
                    *observed = None;
                } else if copy.name < previous.name {
                    *observed = Some(copy);
                }
            })
            .or_insert_with(|| (!copy.install_dir.as_os_str().is_empty()).then_some(copy));
    }
    by_library_app.into_values().flatten().collect()
}

/// One projection-local index, not a full inventory scan per card.
pub(super) fn copy_by_app(entry: &StorageEntry) -> BTreeMap<AppId, &CachedCopy> {
    distinct_copies(entry).into_iter().map(|copy| (copy.app_id, copy)).collect()
}

pub(super) fn unambiguous_copy(entry: &StorageEntry, app_id: AppId) -> Option<&CachedCopy> {
    if !legacy_copy_observation_is_usable(entry) {
        return None;
    }
    let mut rows = entry.cached_copies.iter().filter(|copy| copy.app_id == app_id);
    let first = rows.next()?;
    if app_id == 0 || first.install_dir.as_os_str().is_empty() { return None; }
    rows.try_fold(first, |a, b| {
        (a.install_dir == b.install_dir && a.base_bytes == b.base_bytes)
            .then_some(if a.name <= b.name { a } else { b })
    })
}

pub(super) fn first_volume_games(entry: &StorageEntry) -> Vec<super::storage_details::GameLine> {
    // Provisional inventory is only a recorded base list; do not read
    // missing/unconfirmed auxiliary categories or guess a completed total.
    distinct_copies(entry).into_iter().map(|copy| super::storage_details::GameLine {
        app_id: copy.app_id, name: copy.name.clone(), bytes: u128::from(copy.base_bytes), kind: None,
    }).collect()
}

pub(super) fn detail_games(entry: &StorageEntry) -> (Vec<super::storage_details::GameLine>, usize) {
    measured_detail_games(entry, distinct_copies(entry), VolumeTitles::default())
}

/// Recorded cross-library rank for a proven root, even when a secondary
/// root has no legacy action sentinel. Manifest SizeOnDisk == 0 means
/// unknown, not zero measured bytes. Auxiliary files alone do not prove
/// the size of the installation. The rank caller reports omitted IDs.
pub(super) fn accounted_detail_games(
    entry: &StorageEntry, complete: bool,
) -> Option<(Vec<super::storage_details::GameLine>, usize)> {
    project_accounted_games(entry, complete, VolumeTitles::default(), |copy| copy.base_bytes != 0)
}

pub(super) fn accounted_detail_games_with_titles(
    entry: &StorageEntry, complete: bool, titles: VolumeTitles<'_>,
) -> Option<(Vec<super::storage_details::GameLine>, usize)> {
    // The single-volume inventory has its own presentation contract, not
    // a proof that every row can participate in a measured-size ranking.
    project_accounted_games(entry, complete, titles, |_| true)
}

fn project_accounted_games(
    entry: &StorageEntry, complete: bool, titles: VolumeTitles<'_>,
    include: impl Fn(&CachedCopy) -> bool,
) -> Option<(Vec<super::storage_details::GameLine>, usize)> {
    if !complete || entry.path.as_os_str().is_empty()
        || entry.path.components().any(|c| matches!(c, std::path::Component::ParentDir))
        || entry.breakdown.library != entry.path
    {
        return None;
    }
    // Recorded manifest rows are keyed by path and may outlive an eject or
    // same-path remount. A complete scan with no game bytes on THIS root
    // cannot certify those rows, even if a sibling library on the same
    // volume still has games. First-pass and legacy projections are separate.
    if entry.breakdown.games_bytes == 0 {
        return Some((Vec::new(), 0));
    }
    // Deduplicate and detect conflicting copies before applying size
    // eligibility: hiding the unknown side must not certify its sibling.
    let copies = distinct_observed_copies(&entry.cached_copies)
        .into_iter()
        .filter(|copy| include(copy))
        .collect();
    Some(measured_detail_games(entry, copies, titles))
}

/// Minimal read-only storage projection for strictly verified tools/runtimes
/// belonging to THIS exact accounted root. Never enters `cached_copies`,
/// `CopyProjection`, or `project()` (global top apps), and never grants
/// Manage/Move/Uninstall permissions.
pub(super) fn accounted_detail_runtimes(
    entry: &StorageEntry,
    complete: bool,
    runtimes: &[local::StorageRuntimeEntry],
) -> Option<(Vec<super::storage_details::GameLine>, usize)> {
    if !complete
        || entry.path.as_os_str().is_empty()
        || entry.path.components().any(|c| matches!(c, std::path::Component::ParentDir))
        || entry.breakdown.library != entry.path
    {
        return None;
    }
    if entry.breakdown.games_bytes == 0 {
        return Some((Vec::new(), 0));
    }
    let matching: Vec<&local::StorageRuntimeEntry> = runtimes
        .iter()
        .filter(|rt| rt.library == entry.path)
        .collect();
    let mut by_app: BTreeMap<AppId, Option<&local::StorageRuntimeEntry>> = BTreeMap::new();
    for rt in &matching {
        if rt.app_id == 0 {
            continue;
        }
        by_app
            .entry(rt.app_id)
            .and_modify(|observed| {
                let Some(previous) = *observed else { return };
                if rt.install_dir != previous.install_dir
                    || rt.size_on_disk != previous.size_on_disk
                    || rt.install_dir.as_os_str().is_empty()
                {
                    *observed = None;
                } else if rt.name < previous.name {
                    *observed = Some(*rt);
                }
            })
            .or_insert_with(|| (!rt.install_dir.as_os_str().is_empty()).then_some(*rt));
    }
    let distinct: Vec<&local::StorageRuntimeEntry> = by_app.into_values().flatten().collect();
    let omitted = matching.len().saturating_sub(distinct.len());
    let lines = distinct
        .into_iter()
        .map(|rt| {
            let aux = entry.per_game.get(&rt.app_id).filter(|value| value.app_id == rt.app_id);
            let bytes = aux.map_or(u128::from(rt.size_on_disk), |a| {
                u128::from(rt.size_on_disk)
                    + u128::from(a.shader_cache_bytes)
                    + u128::from(a.compatdata_bytes)
                    + u128::from(a.workshop_bytes)
            });
            super::storage_details::GameLine {
                app_id: rt.app_id,
                name: rt.name.clone(),
                bytes,
                kind: Some(DetailGameKind::SteamToolOrRuntime),
            }
        })
        .collect();
    Some((lines, omitted))
}

fn measured_detail_games(
    entry: &StorageEntry, copies: Vec<&CachedCopy>, titles: VolumeTitles<'_>,
) -> (Vec<super::storage_details::GameLine>, usize) {
    let omitted = entry.cached_copies.len().saturating_sub(copies.len());
    let games = copies.into_iter().map(|copy| {
        let aux = entry.per_game.get(&copy.app_id).filter(|value| value.app_id == copy.app_id);
        let bytes = aux.map_or(u128::from(copy.base_bytes), |a| u128::from(copy.base_bytes)
            + u128::from(a.shader_cache_bytes)
            + u128::from(a.compatdata_bytes)
            + u128::from(a.workshop_bytes));
        let kind = titles.installed_game_kind(&entry.path, copy);
        super::storage_details::GameLine { app_id: copy.app_id, name: copy.name.clone(), bytes, kind }
    }).collect();
    (games, omitted)
}


#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum RootOrder {
    #[default]
    Largest,
    Smallest,
    Name,
    LastPlayed,
}

impl RootOrder {
    pub(super) const ALL: [Self; 4] = [Self::Largest, Self::Smallest, Self::Name, Self::LastPlayed];

    pub(super) fn index(self) -> usize {
        match self { Self::Largest => 0, Self::Smallest => 1, Self::Name => 2, Self::LastPlayed => 3 }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Largest => i18n::t!("By size on disk"),
            Self::Smallest => i18n::t!("Smallest first"),
            Self::Name => i18n::t!("By name"),
            Self::LastPlayed => i18n::t!("Recently played"),
        }
    }
}

/// Borrow this frame's already localized PICS records. Never put an
/// account-dependent title into the volume scan or a copy's action key.
#[derive(Clone, Copy, Default)]
pub(super) struct VolumeTitles<'a> {
    rows: Option<&'a BTreeMap<AppId, model::OwnedApp>>,
    // Connection and catalogue turn, in the enclosing owner's launch epoch.
    // Only display provenance: never an ownership/copy/action permission.
    pub(super) kind_receipt: Option<(u64, u64)>,
}

impl<'a> VolumeTitles<'a> {
    pub(super) fn current(state: &'a client::State, steam: bool) -> Self {
        if !steam || state.launch_epoch == 0 || crate::offline_ui::session_owner(state).is_none() {
            return Self::default();
        }
        // The login preview and the fresh PICS catalogue use the same Apps
        // event. The actor publishes the scoped completion *after* the accepted
        // catalogue replaces that preview. A begin or failed fetch can leave
        // the old rows visible; neither is a type witness. An empty personal
        // licence set is fine: membership never supplies (or restricts) kind.
        let kind_receipt = state.store_preferences_connection().and_then(|connection| {
            let p = state.current_catalog_license.as_ref()?;
            (p.owner == state.steam_id && p.epoch == state.launch_epoch && p.turn != 0
                && p.turn != state.catalog_license_retired_turn
                && (p.apps.is_some()
                    || state.store_os_coverage() == client::StoreOsCoverage::Complete))
                .then_some((connection, p.turn))
        });
        Self { rows: state.apps.as_ref(), kind_receipt }
    }

    fn current_app(self, id: AppId) -> Option<&'a model::OwnedApp> {
        if id == 0 || model::art::is_shortcut_app_id(id) { return None; }
        self.rows?.get(&id).filter(|app| app.app_id == id)
    }

    /// The ordinary manifest list includes soundtracks and unknown app types.
    /// A badge needs both current catalog evidence and this root's ordinary
    /// installation, not a same-name folder, another disk, or the byte count.
    /// Only inspect the received path; never probe the filesystem here.
    fn installed_game_kind(self, root: &Path, copy: &CachedCopy) -> Option<DetailGameKind> {
        self.kind_receipt?;
        if self.current_app(copy.app_id)?.kind != "game" { return None; }
        let relative = copy.install_dir.strip_prefix(root).ok()?;
        let folder = relative.file_name()?.to_str()?;
        (relative.parent() == Some(Path::new("steamapps/common")) && local::is_valid_folder_name(folder))
            .then_some(DetailGameKind::InstalledGame)
    }

    pub(super) fn apply(self, id: AppId, title: &mut String) {
        let Some(app) = self.current_app(id) else { return };
        let name = app.name.trim();
        if !matches!(app.kind.as_str(), "game" | "demo" | "application" | "tool" | "music" | "video" | "dlc")
            || !super::super::screens::library_search::usable_title(name)
            || app.name.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return;
        }
        if name != title.as_str() { name.clone_into(title); }
    }

    pub(super) fn sort(self, games: &mut [super::storage_details::GameLine], order: RootOrder,
        played: &PlayedDates) {
        for game in games.iter_mut() { self.apply(game.app_id, &mut game.name); }
        sort_volume_games(games, order, played);
    }
}

// Frame-local, already validated for the selected volume and active owner.
// Unknown is absence, never an arbitrary timestamp or a cached other-copy value.
pub(super) type PlayedDates = BTreeMap<AppId, u64>;

pub(super) fn sort_volume_games(games: &mut [super::storage_details::GameLine], order: RootOrder,
    played: &PlayedDates) {
    match order {
        RootOrder::Name => games.sort_by_cached_key(|g| (g.name.to_lowercase(), g.app_id)),
        RootOrder::LastPlayed => games.sort_by(|a, b| {
            let date = |id| played.get(&id).copied().filter(|&at| at > 0);
            date(b.app_id).cmp(&date(a.app_id)).then(a.app_id.cmp(&b.app_id))
        }),
        _ => games.sort_by(|a, b| {
            let bytes = if order == RootOrder::Largest { b.bytes.cmp(&a.bytes) } else { a.bytes.cmp(&b.bytes) };
            bytes.then(a.app_id.cmp(&b.app_id))
        }),
    }
}

#[test]
fn w52_storage_last_played_known_descending_unknown_last_and_appid_ties() {
    use super::storage_details::GameLine;
    let mut games = vec![
        GameLine { app_id: 9, name: "Z".into(), bytes: 500, kind: None },
        GameLine { app_id: 6, name: "B".into(), bytes: 100, kind: None },
        GameLine { app_id: 2, name: "Y".into(), bytes: 20, kind: None },
        GameLine { app_id: 4, name: "A".into(), bytes: 30, kind: None },
        GameLine { app_id: 1, name: "R".into(), bytes: 10, kind: None },
    ];
    let dates = PlayedDates::from([(9, 90), (2, 90), (6, 60), (4, 0)]);
    for _ in 0..2 {
        sort_volume_games(&mut games, RootOrder::LastPlayed, &dates);
        assert_eq!(games.iter().map(|g| g.app_id).collect::<Vec<_>>(), [2, 9, 6, 1, 4]);
        games.reverse();
    }
    sort_volume_games(&mut games, RootOrder::LastPlayed, &PlayedDates::new());
    assert_eq!(games.iter().map(|g| g.app_id).collect::<Vec<_>>(), [1, 2, 4, 6, 9]);
    assert_eq!(RootOrder::ALL[3], RootOrder::LastPlayed);
    assert_eq!(RootOrder::LastPlayed.index(), 3);
    // The additional mode must not alter any copy's physical byte rank.
    sort_volume_games(&mut games, RootOrder::Largest, &dates);
    assert_eq!(games.iter().map(|g| g.app_id).collect::<Vec<_>>(), [9, 6, 4, 2, 1]);
}

/// Aggregate the already-received storage snapshot, not an unrelated latest
/// installed-list join. Physical bytes are recorded best-known totals, not a
/// claim about unreadable directories, allocation, or shared hardlinks.
pub(super) fn project(entries: &[StorageEntry]) -> Vec<TopApp<'_>> {
    let mut by_app: BTreeMap<AppId, Aggregate<'_>> = BTreeMap::new();
    let mut root_counts = BTreeMap::new();
    for entry in entries {
        *root_counts.entry(entry.path.as_path()).or_insert(0usize) += 1;
    }
    for entry in entries {
        let root = entry.path.as_path();
        if root_counts.get(root) != Some(&1) {
            continue;
        }
        for copy in distinct_copies(entry) {
            let aggregate = by_app.entry(copy.app_id).or_insert_with(|| Aggregate {
                app: TopApp {
                    app_id: copy.app_id,
                    name: copy.name.as_str(),
                    copy_count: 0,
                    base_bytes: 0,
                    shader_cache_bytes: 0,
                    compatdata_bytes: 0,
                    workshop_bytes: 0,
                    wide: [0; 4],
                },
                name_root: root,
            });
            if root.as_os_str().as_encoded_bytes()
                < aggregate.name_root.as_os_str().as_encoded_bytes()
            {
                aggregate.app.name = copy.name.as_str();
                aggregate.name_root = root;
            }
            let app = &mut aggregate.app;
            app.copy_count = app.copy_count.saturating_add(1);
            app.base_bytes = app.base_bytes.saturating_add(copy.base_bytes);
            app.wide[0] = app.wide[0].saturating_add(u128::from(copy.base_bytes));
            if let Some(aux) = entry
                .per_game
                .get(&app.app_id)
                .filter(|aux| aux.app_id == app.app_id)
            {
                app.shader_cache_bytes = app
                    .shader_cache_bytes
                    .saturating_add(aux.shader_cache_bytes);
                app.compatdata_bytes = app.compatdata_bytes.saturating_add(aux.compatdata_bytes);
                app.workshop_bytes = app.workshop_bytes.saturating_add(aux.workshop_bytes);
                for (n, bytes) in [aux.shader_cache_bytes, aux.compatdata_bytes, aux.workshop_bytes].into_iter().enumerate() {
                    app.wide[n + 1] = app.wide[n + 1].saturating_add(u128::from(bytes));
                }
            }
        }
    }

    let mut rows: Vec<_> = by_app.into_values().map(|entry| entry.app).collect();
    rows.sort_unstable_by(|a, b| {
        b.measured_rank()
            .cmp(&a.measured_rank())
            .then(a.app_id.cmp(&b.app_id))
    });
    rows.truncate(LIMIT);
    rows
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use local::storage_breakdown::PerGameStorageBreakdown;

    use super::*;

    fn copy(app_id: AppId, bytes: u64, name: &str) -> CachedCopy {
        CachedCopy {
            app_id,
            name: name.to_owned(),
            base_bytes: bytes,
            install_dir: PathBuf::from(format!("fixtures/steamapps/common/{app_id}")),
        }
    }

    fn aux(app_id: AppId, shader: u64, compat: u64, workshop: u64) -> PerGameStorageBreakdown {
        PerGameStorageBreakdown {
            app_id,
            shader_cache_bytes: shader,
            compatdata_bytes: compat,
            workshop_bytes: workshop,
        }
    }

    fn entry(
        path: &str,
        cached_copies: Vec<CachedCopy>,
        measurements: impl IntoIterator<Item = (AppId, PerGameStorageBreakdown)>,
    ) -> StorageEntry {
        StorageEntry {
            path: PathBuf::from(path),
            free_bytes: Some(0),
            summary: Default::default(),
            breakdown: local::storage_breakdown::LibraryStorageBreakdown {
                library: PathBuf::from(path),
                free_space_bytes: Some(0),
                ..Default::default()
            },
            per_game: measurements.into_iter().collect(),
            cached_copies,
            orphaned: Default::default(),
            mount_summary: Default::default(),
            verified_removable_mount: None,
        }
    }

    #[test]
    fn w41_unobserved_or_replaced_volume_does_not_contribute_stale_apps() {
        let mut stale = entry("/fixture/same-name", vec![copy(42, 900, "Old")], []);
        let current = entry("/fixture/other", vec![copy(42, 100, "Current")], []);
        stale.breakdown.free_space_bytes = None;
        assert!(detail_games(&stale).0.is_empty());
        assert!(unambiguous_copy(&stale, 42).is_none());
        let rows = [stale.clone(), current.clone()];
        let apps = project(&rows);
        assert_eq!((apps[0].copy_count, apps[0].base_bytes), (1, 100));

        // Same display root, but the received observation names another
        // library. Even a reported zero free bytes is not valid for this root.
        stale.breakdown.free_space_bytes = Some(0);
        stale.breakdown.library = PathBuf::from("/fixture/prior-address");
        let rows = [stale.clone(), current.clone()];
        assert_eq!(project(&rows)[0].base_bytes, 100);
        assert!(unambiguous_copy(&stale, 42).is_none());

        // A fresh, same-root scan with measured zero free bytes is usable.
        stale.breakdown.library = stale.path.clone();
        stale.cached_copies = vec![copy(42, 25, "Replacement")];
        let rows = [stale, current];
        let apps = project(&rows);
        assert_eq!((apps[0].copy_count, apps[0].base_bytes), (2, 125));
    }

    #[test]
    fn w53_m42n_storage_rank_retires_empty_same_root_without_reusing_rank() {
        let a = copy(42, 4096, "Same name");
        let b = copy(77, 2048, "Same name");
        let mut selected = entry("/fixture/a/Steam", vec![a, b.clone()], [(42, aux(42, 8, 0, 0))]);
        let sibling = entry("/fixture/b/Steam", vec![b], []);
        selected.mount_summary.total_bytes = 16_384;
        // Real zero free bytes means full, not empty. Exact AppID rank
        // remains stable even when both names match and size ordering changes.
        let (mut rows, omitted) = detail_games(&selected);
        assert_eq!(omitted, 0);
        sort_volume_games(&mut rows, RootOrder::Largest, &PlayedDates::new());
        assert_eq!(rows.iter().map(|r| (r.app_id, r.bytes)).collect::<Vec<_>>(),
            [(42, 4104), (77, 2048)]);
        let old_key = row_key(rows[0].app_id);
        sort_volume_games(&mut rows, RootOrder::Smallest, &PlayedDates::new());
        assert_ne!(row_key(rows[0].app_id), old_key);
        assert_eq!(row_key(rows[1].app_id), old_key);

        // The previous scan's copies remain under the same path. Free
        // matching or exceeding the new total cannot make them current.
        for available in [None, Some(16_384), Some(16_385)] {
            selected.breakdown.free_space_bytes = available;
            assert!(first_volume_games(&selected).is_empty());
            assert!(detail_games(&selected).0.is_empty());
            assert!(copy_by_app(&selected).is_empty());
            assert!(unambiguous_copy(&selected, 42).is_none());
            let entries = [selected.clone(), sibling.clone()];
            let ranking = project(&entries);
            assert_eq!(ranking.len(), 1);
            assert_eq!((ranking[0].app_id, ranking[0].measured_rank()), (77, 2048));
            assert_ne!(row_key(ranking[0].app_id), old_key);
        }

        // Measured zero game bytes on this accounted root remains an
        // explicit empty inventory, independently of its sibling's games.
        assert_eq!(accounted_detail_games(&selected, true).unwrap().0.len(), 0);
        // Unknown total doesn't contradict independently observed free space.
        selected.mount_summary.total_bytes = 0;
        selected.breakdown.free_space_bytes = Some(16_384);
        assert!(unambiguous_copy(&selected, 42).is_some());
    }

    #[test]
    fn w52_storage_titles_follow_live_pics_before_sort_without_rewriting_the_copy() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        state.launch_epoch = 1;
        let named = |id, name: &str| model::OwnedApp {
            app_id: id, name: name.into(), kind: "game".into(), ..Default::default()
        };
        let shortcut = 0x8000_0009;
        state.apps = Some(BTreeMap::from([
            (11, named(11, " 合成标题 ")), (12, named(12, "Alpha")),
            (13, named(13, "Unknown")), (14, named(99, "Other")),
            (15, named(15, "Spoof\u{202e}7")), (16, named(16, " ")),
            (17, model::OwnedApp { kind: "shortcut".into(), ..named(17, "Catalog") }),
            (shortcut, named(shortcut, "Catalog")), (0, named(0, "Zero")),
        ]));
        let volume = entry("/fixture/drive", vec![copy(11, 34, "A"), copy(12, 20, "B")], []);
        let titles = VolumeTitles::current(&state, true);
        for mut games in [first_volume_games(&volume), detail_games(&volume).0] {
            titles.sort(&mut games, RootOrder::Name, &Default::default());
            assert_eq!((games[0].app_id, games[0].name.as_str(), games[0].bytes), (12, "Alpha", 20));
            assert_eq!((games[1].app_id, games[1].name.as_str(), games[1].bytes), (11, "合成标题", 34));
            titles.sort(&mut games, RootOrder::Largest, &Default::default());
            assert_eq!(games[0].app_id, 11);
        }
        assert_eq!(unambiguous_copy(&volume, 11).unwrap().name, "A");
        for id in [0, 13, 14, 15, 16, 17, 18, shortcut] {
            let mut name = String::from("My custom name");
            titles.apply(id, &mut name);
            assert_eq!(name, "My custom name");
        }
        let mut name = String::from("Manifest");
        VolumeTitles::current(&state, false).apply(11, &mut name);
        assert_eq!(name, "Manifest");
        state.apps.as_mut().unwrap().insert(11, named(11, "Alpha"));
        let mut same_name = detail_games(&volume).0;
        same_name.reverse();
        VolumeTitles::current(&state, true).sort(&mut same_name, RootOrder::Name, &Default::default());
        assert_eq!(same_name.iter().map(|g| g.app_id).collect::<Vec<_>>(), [11, 12]);
        state.launch_epoch = 0;
        VolumeTitles::current(&state, true).apply(11, &mut name);
        assert_eq!(name, "Manifest");
        state.launch_epoch = 2;
        state.steam_id = 0;
        VolumeTitles::current(&state, true).apply(11, &mut name);
        assert_eq!(name, "Manifest");
    }

    #[test]
    fn complete_secondary_volume_projects_copies_without_making_them_actionable() {
        let mut other = copy(44, 900, "Conflicting");
        other.install_dir.push("replacement");
        let mut volume = entry("/fixture/b/Games", vec![
            copy(41, 50, "Repeated"), copy(41, 50, "Repeated"), copy(42, 100, "Larger"),
            copy(44, 900, "Old"), other,
        ], [(41, aux(41, 2, 3, 5)), (44, aux(44, 999, 0, 0))]);
        volume.free_bytes = None;
        volume.breakdown.free_space_bytes = None;
        volume.breakdown.games_bytes = 1050;
        assert!(accounted_detail_games(&volume, false).is_none());
        let (mut games, omitted) = accounted_detail_games(&volume, true).unwrap();
        assert_eq!(omitted, 3);
        sort_volume_games(&mut games, RootOrder::Largest, &Default::default());
        assert_eq!(games.iter().map(|g| (g.app_id, g.bytes)).collect::<Vec<_>>(), [(42, 100), (41, 60)]);
        assert!(copy_by_app(&volume).is_empty());
        assert!(unambiguous_copy(&volume, 41).is_none());
        volume.breakdown.library = PathBuf::from("/fixture/a/Games");
        assert!(accounted_detail_games(&volume, true).is_none());
    }

    #[test]
    fn w53_m43r_recorded_rank_withholds_unknown_copy_until_measured() {
        let first = entry("/fixture/a/Steam", vec![copy(42, 80, "Same name")], []);
        let mut second = entry("/fixture/b/Steam", vec![
            copy(42, 0, "Same name"),
            copy(77, 85, "Same name"),
        ], [(42, aux(42, 10, 0, 0))]);
        // Both roots are accounted. In particular, the secondary root does
        // not need a legacy free-space/action sentinel to supply rank rows.
        let mut first = first;
        first.breakdown.games_bytes = 80;
        second.breakdown.games_bytes = 105;
        second.free_bytes = None;
        second.breakdown.free_space_bytes = None;

        let (a, omitted) = accounted_detail_games(&first, true).unwrap();
        assert_eq!(omitted, 0);
        assert_eq!((a[0].app_id, a[0].bytes), (42, 80));
        let (b, omitted) = accounted_detail_games(&second, true).unwrap();
        assert_eq!(omitted, 1);
        assert_eq!(b.iter().map(|r| (r.app_id, r.bytes)).collect::<Vec<_>>(), [(77, 85)]);
        let (shown, omitted) = accounted_detail_games_with_titles(
            &second, true, VolumeTitles::default(),
        ).unwrap();
        assert_eq!(omitted, 0);
        assert_eq!(shown.iter().map(|r| (r.app_id, r.bytes)).collect::<Vec<_>>(), [(42, 10), (77, 85)]);

        second.cached_copies[0].base_bytes = 20;
        let (b, omitted) = accounted_detail_games(&second, true).unwrap();
        assert_eq!(omitted, 0);
        assert_eq!(b.iter().map(|r| (r.app_id, r.bytes)).collect::<Vec<_>>(), [(42, 30), (77, 85)]);
        assert_eq!(a[0].bytes + b[0].bytes, 110);

        // One resolved and one unknown record for the same copy still
        // conflict. Filtering the unknown record first would admit it.
        second.cached_copies.push(copy(42, 0, "Same name"));
        let (b, omitted) = accounted_detail_games(&second, true).unwrap();
        assert_eq!(omitted, 2);
        assert_eq!(b.iter().map(|r| (r.app_id, r.bytes)).collect::<Vec<_>>(), [(77, 85)]);
        assert!(copy_by_app(&second).is_empty());
    }

    #[test]
    fn w13_root_sort_does_not_change_per_volume_bytes_or_copy_identity() {
        let volume = entry("/fixture/selected", vec![
            copy(11, 500, "Beta"), copy(12, 20, "Alpha"), copy(13, 500, "Gamma"),
        ], [(12, aux(12, 1, 2, 3))]);
        let (mut games, omitted) = detail_games(&volume);
        assert_eq!(omitted, 0);
        let ids = |xs: &[super::super::storage_details::GameLine]| xs.iter().map(|g| g.app_id).collect::<Vec<_>>();
        sort_volume_games(&mut games, RootOrder::Largest, &Default::default());
        assert_eq!(ids(&games), [11, 13, 12]);
        sort_volume_games(&mut games, RootOrder::Smallest, &Default::default());
        assert_eq!(ids(&games), [12, 11, 13]);
        sort_volume_games(&mut games, RootOrder::Name, &Default::default());
        assert_eq!(ids(&games), [12, 11, 13]);
        assert_eq!(games[0].bytes, 26);
        assert_eq!(volume.cached_copies[1].base_bytes, 20);
    }

    #[test]
    fn m5_storage_top_apps_aggregates_each_app_copy_and_its_local_aux_once() {
        let mut roots = [
            entry(
                "/virtual/a",
                vec![copy(42, 100, "First"), copy(7, 200, "Independent")],
                [(42, aux(42, 11, 13, 17))],
            ),
            entry(
                "/virtual/b",
                vec![copy(42, 180, "Second")],
                [(42, aux(42, 19, 23, 29)), (7, aux(7, 1000, 0, 0))],
            ),
        ];
        // An extra measurement for 7 on B must not be assigned to the only
        // observed 7 installation on A.
        let snapshot = |input: &[StorageEntry]| {
            project(input)
                .into_iter()
                .map(|app| {
                    (
                        row_key(app.app_id),
                        app.name.to_owned(),
                        app.copy_count,
                        app.base_bytes,
                        app.shader_cache_bytes,
                        app.compatdata_bytes,
                        app.workshop_bytes,
                        app.measured_bytes(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected = [
            (
                "storage-game-42".to_owned(),
                "First".to_owned(),
                2,
                280,
                30,
                36,
                46,
                392,
            ),
            (
                "storage-game-7".to_owned(),
                "Independent".to_owned(),
                1,
                200,
                0,
                0,
                0,
                200,
            ),
        ];
        assert_eq!(snapshot(&roots), expected);
        roots.reverse();
        assert_eq!(snapshot(&roots), expected);

        // Frozen pre-fix AppId-only map generated two identical row keys,
        // then added 112 auxiliary bytes to both emitted physical rows.
        let old_aux_42 = 30 + 36 + 46;
        assert_eq!((100 + old_aux_42, 180 + old_aux_42), (212, 292));
        assert_eq!(212 + 292 - expected[0].7, 112);
    }

    #[test]
    fn w11_detail_volume_uses_only_unambiguous_copy_and_its_same_root_aux() {
        let copy_a = copy(17, 50, "One");
        let mut conflicted = copy(33, 8, "Conflicting");
        conflicted.install_dir = PathBuf::from("fixtures/steamapps/common/different");
        let volume = entry("/fixture/volume", vec![
            copy_a.clone(), copy_a, copy(33, 8, "Other"), conflicted,
        ], [(17, aux(17, 2, 3, 5)), (33, aux(33, 1000, 0, 0))]);
        let (games, omitted) = detail_games(&volume);
        assert_eq!(omitted, 3);
        assert_eq!(games.len(), 1);
        assert_eq!((games[0].app_id, games[0].bytes), (17, 60));
    }

    #[test]
    fn m5_storage_top_apps_groups_before_cutoff_and_saturates_totals_and_ties() {
        let mut left = (100..125).map(|id| copy(id, 80, "Tie")).collect::<Vec<_>>();
        left.push(copy(42, 50, "Aggregate"));
        left.push(copy(900, u64::MAX - 5, "Saturate by category"));
        let roots = [
            entry("/virtual/a", left, [(900, aux(900, u64::MAX - 8, 0, 0))]),
            entry(
                "/virtual/b",
                vec![copy(42, 50, "Aggregate"), copy(900, 20, "Saturate")],
                [(42, aux(42, 0, 1, 0)), (900, aux(900, 13, u64::MAX, 17))],
            ),
        ];
        let rows = project(&roots);
        assert_eq!(rows.len(), LIMIT);
        assert_eq!((rows[0].app_id, rows[0].measured_bytes()), (900, u64::MAX));
        assert_eq!(
            (rows[0].base_bytes, rows[0].shader_cache_bytes),
            (u64::MAX, u64::MAX)
        );
        assert_eq!((rows[1].app_id, rows[1].measured_bytes()), (42, 101));
        assert_eq!(
            rows[2..].iter().map(|row| row.app_id).collect::<Vec<_>>(),
            (100..122).collect::<Vec<_>>()
        );
    }

    #[test]
    fn w45_rank_above_u64_limit_retains_real_order_and_labels_lower_bound() {
        let roots = [
            entry("/fixture/a/Steam", vec![copy(7, u64::MAX, "Exact"), copy(9, u64::MAX, "Larger")],
                [(9, aux(9, 3, 0, 0))]),
            entry("/fixture/b/Steam", vec![copy(7, 1, "Same app"), copy(9, 2, "Same app")], []),
        ];
        let rows = project(&roots);
        assert_eq!(rows.iter().map(|row| row.app_id).collect::<Vec<_>>(), [9, 7]);
        assert_eq!(rows[0].measured_rank(), u128::from(u64::MAX) + 5);
        assert_eq!(rows[1].measured_rank(), u128::from(u64::MAX) + 1);
        assert!(rows.iter().all(|row| row.measured_bytes() == u64::MAX));
        assert!(recorded_bytes_label(rows[0].measured_rank()).starts_with("≥ "));
        assert_eq!(recorded_bytes_label(u128::from(u64::MAX)), ui::bytes(u64::MAX));
        let (mut games, omitted) = detail_games(&roots[0]);
        assert_eq!(omitted, 0);
        sort_volume_games(&mut games, RootOrder::Largest, &Default::default());
        assert_eq!((games[0].app_id, games[0].bytes), (9, u128::from(u64::MAX) + 3));
        sort_volume_games(&mut games, RootOrder::Smallest, &Default::default());
        assert_eq!(games[0].app_id, 7);
    }

    #[test]
    fn w45_same_display_name_scan_recovery_keeps_app_row_identity_and_distinct_roots() {
        let mut scanning = entry("/fixture/a/Steam", vec![copy(42, 90, "Fixture")], []);
        let ready = entry("/fixture/b/Steam", vec![copy(42, 10, "Fixture"), copy(8, 40, "Other")], []);
        scanning.breakdown.free_space_bytes = None;
        let mut roots = [scanning, ready];
        let before = project(&roots);
        let original = before.iter().find(|row| row.app_id == 42).unwrap();
        let key = row_key(original.app_id);
        assert_eq!((original.copy_count, original.measured_rank()), (1, 10));
        assert_eq!(before[0].app_id, 8);
        roots[0].breakdown.free_space_bytes = Some(0);
        let after = project(&roots);
        assert_eq!(row_key(after[0].app_id), key);
        assert_eq!((after[0].copy_count, after[0].measured_rank()), (2, 100));
        roots.reverse();
        let reordered = project(&roots);
        assert_eq!((reordered[0].app_id, reordered[0].measured_rank()), (42, 100));
    }

    #[test]
    fn m56i_storage_overflow_cutoff_tracks_current_removable_root_and_app_identity() {
        let main = entry(
            "/fixture/same-mount/Steam",
            (100..125).map(|id| copy(id, u64::MAX, "Same app title")).collect(),
            (100..124).map(|id| (id, aux(id, 1, 0, 0))),
        );
        let mut removable = entry(
            "/fixture/same-mount/External/Steam",
            vec![copy(124, 2, "Same app title")],
            [],
        );
        let id_snapshot = |rows: &[TopApp<'_>]| {
            rows.iter().map(|row| row.app_id).collect::<Vec<_>>()
        };
        let absent = (100..124).collect::<Vec<_>>();
        let present = std::iter::once(124).chain(100..123).collect::<Vec<_>>();
        for (observed_root, free, want) in [
            ("/fixture/same-mount/External/Steam", Some(0), &present),
            ("/fixture/same-mount/External/Steam", None, &absent),
            ("/fixture/retired/Steam", Some(0), &absent),
            ("/fixture/same-mount/External/Steam", Some(0), &present),
        ] {
            removable.breakdown.library = PathBuf::from(observed_root);
            removable.breakdown.free_space_bytes = free;
            for entries in [[main.clone(), removable.clone()], [removable.clone(), main.clone()]] {
                let rows = project(&entries);
                assert_eq!(&id_snapshot(&rows), want, "rank-cutoff follows only the current receipt");
                assert!(rows.iter().all(|row| row.measured_bytes() == u64::MAX));
                assert!(rows.iter().all(|row| recorded_bytes_label(row.measured_rank()).starts_with("\u{2265} ")));
                if let Some(target) = rows.iter().find(|row| row.app_id == 124) {
                    assert_eq!(row_key(target.app_id), "storage-game-124");
                    assert_eq!((target.copy_count, target.measured_rank()), (2, u128::from(u64::MAX) + 2));
                }
            }
        }
    }


    #[test]
    fn m5_storage_top_apps_does_not_count_duplicate_roots_or_ambiguous_copy_keys() {
        let mut other_dir = copy(42, 50, "Other directory");
        other_dir.install_dir = PathBuf::from("fixtures/steamapps/common/conflict");
        let mut no_identity = copy(23, 1000, "No identity");
        no_identity.install_dir.clear();
        let mut roots = [
            entry(
                "/virtual/a",
                vec![copy(42, 50, "First directory"), other_dir],
                [(42, aux(42, 1, 2, 3))],
            ),
            entry(
                "/virtual/b",
                vec![
                    copy(42, 30, "Original"),
                    copy(42, 30, "Original"),
                    copy(42, 30, "A label"),
                    copy(9, 50, "Uncertain size"),
                    copy(9, 90, "Uncertain size"),
                    copy(9, 50, "Uncertain size"),
                    no_identity,
                ],
                [(42, aux(42, 1, 2, 3)), (9, aux(9, 2000, 0, 0))],
            ),
            entry("/virtual/c", vec![copy(7, 30, "Duplicate root")], []),
            entry("/virtual/c", vec![copy(7, 40, "Duplicate root")], []),
        ];
        for reorder in [false, true] {
            if reorder {
                roots[1].cached_copies.reverse();
            }
            let rows = project(&roots);
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].app_id, rows[0].copy_count, rows[0].measured_bytes()),
                (42, 1, 36)
            );
            assert_eq!(rows[0].name, "A label");
        }
    }
}
