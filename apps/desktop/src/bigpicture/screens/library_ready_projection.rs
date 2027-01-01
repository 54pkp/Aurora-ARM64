//! Ready-only revision-scoped raw data index. Never caches authorization or a Play
//! verdict. Row indices preserve the original game's first AppID match and
//! the exact selected copy in the folder worker's own index space.
use model::{AppId,InstalledGame};
use std::{collections::{HashMap,HashSet}, sync::Arc};

#[derive(Clone,Copy,PartialEq,Eq)]
pub(super) struct Stamp {
    pub owner:u64,
    pub login:u64,
    pub local_rev:u64,
    pub apps_rev:u64,
    pub games:usize,
    pub rows:usize,
}
#[derive(Clone)]
pub(super) struct Cached {
    stamp: Stamp,
    index: std::sync::Arc<Index>,
}

impl Cached {
    pub(super) fn resolve(
        cached: Option<Self>,
        stamp: Stamp,
        games: &[InstalledGame],
        all_copies: &[InstalledGame],
        rows: &[InstalledGame],
        pics_music: impl FnMut(AppId) -> bool,
    ) -> (Self, bool) {
        if let Some(cached) = cached {
            if cached.stamp == stamp {
                return (cached, false);
            }
            // A catalog publication cannot change the raw local copy keys.
            if cached.stamp == (Stamp { apps_rev: cached.stamp.apps_rev, ..stamp }) {
                let next = Index::with_catalog(cached.index.raw.clone(), pics_music);
                return (Self::new(stamp, Arc::new(next)), true);
            }
        }
        (Self::new(stamp, Arc::new(Index::new(games, all_copies, rows, pics_music))), true)
    }

    pub(super) fn index(&self) -> Arc<Index> {
        self.index.clone()
    }

    pub(super) fn new(stamp: Stamp, index: std::sync::Arc<Index>) -> Self {
        Self { stamp, index }
    }

    #[cfg(test)]
    pub(super) fn into_matching_index(self, stamp: Stamp) -> Option<std::sync::Arc<Index>> {
        (self.stamp == stamp).then_some(self.index)
    }
}

struct RawIndex {
    first: HashMap<AppId, usize>,
    unique: Vec<bool>,
    local_music: HashSet<AppId>,
    pics_candidates: Vec<AppId>,
}

impl RawIndex {
    fn new(games: &[InstalledGame], all_copies: &[InstalledGame], rows: &[InstalledGame]) -> Self {
        let mut first=HashMap::with_capacity(games.len());
        let mut local_music = HashSet::new();
        let mut pics_candidates = Vec::with_capacity(games.len());
        use std::collections::hash_map::Entry;

        for (index, game) in games.iter().enumerate() {
            let first_for_app = match first.entry(game.app_id) {
                Entry::Vacant(entry) => {
                    entry.insert(index);
                    true
                }
                Entry::Occupied(_) => false,
            };
            if local::is_soundtrack(game) {
                local_music.insert(game.app_id);
            } else if first_for_app {
                pics_candidates.push(game.app_id);
            }
        }
        let mut extra_apps = HashSet::new();
        for copy in all_copies {
            // A peer can prove local soundtrack status even when the
            // selected game's path is common/. PICS remains AppID-level.
            if local_music.contains(&copy.app_id) {
                continue;
            }
            if local::is_soundtrack(copy) {
                local_music.insert(copy.app_id);
            } else if !first.contains_key(&copy.app_id) && extra_apps.insert(copy.app_id) {
                pics_candidates.push(copy.app_id);
            }
        }

        // Native selected-copy launch rejects a second row for this AppID
        // that shares either the library root or the install directory. A
        // non-Installed conflicting row still invalidates the identity.
        let mut by_library = HashMap::with_capacity(rows.len());
        let mut by_install_dir = HashMap::with_capacity(rows.len());
        let mut unique = vec![true; rows.len()];
        for (index, row) in rows.iter().enumerate() {
            for entry in [
                by_library.entry((row.app_id, row.library.as_path())),
                by_install_dir.entry((row.app_id, row.install_dir.as_path())),
            ] {
                match entry {
                    Entry::Vacant(entry) => {
                        entry.insert(index);
                    }
                    Entry::Occupied(entry) => {
                        unique[*entry.get()] = false;
                        unique[index] = false;
                    }
                }
            }
        }
        Self { first, unique, local_music, pics_candidates }
    }
}

pub(super) struct Index {
    raw: Arc<RawIndex>,
    music: HashSet<AppId>,
}

impl Index {
    fn new(games: &[InstalledGame], all_copies: &[InstalledGame], rows: &[InstalledGame],
        pics_music: impl FnMut(AppId) -> bool) -> Self {
        Self::with_catalog(Arc::new(RawIndex::new(games, all_copies, rows)), pics_music)
    }

    fn with_catalog(raw: Arc<RawIndex>, mut pics_music: impl FnMut(AppId) -> bool) -> Self {
        let mut music = raw.local_music.clone();
        music.extend(raw.pics_candidates.iter().copied().filter(|id| pics_music(*id)));
        Self { raw, music }
    }

    pub(super) fn is_music(&self,id:AppId)->bool {self.music.contains(&id)}
    pub(super) fn default_copy<'a>(&self,games:&'a[InstalledGame],id:AppId)->Option<&'a InstalledGame>{
        games.get(*self.raw.first.get(&id)?).filter(|row|row.app_id==id)
    }
    pub(super) fn matches_row(&self,index:usize,row:&InstalledGame,selected:Option<&InstalledGame>)->bool{
        self.raw.unique.get(index)==Some(&true)
            && row.state==model::InstallState::Installed
            && selected.is_some_and(|copy|copy.app_id==row.app_id&&copy.library==row.library
                && copy.install_dir==row.install_dir&&copy.state==model::InstallState::Installed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell,path::PathBuf};
    fn game(id:AppId,library:&str,relative:&str)->InstalledGame {
        let root=PathBuf::from(library);
        InstalledGame{app_id:id,name:"fixture".into(),install_dir:root.join(relative),library:root,
            size_on_disk:1,last_updated:Some(1),last_update_bytes:None,last_played:None,playtime_minutes:None,
            state:model::InstallState::Installed}
    }
    #[test]
    fn w52_ready_frame_index_linear_and_exact_music_union(){
        let games:Vec<_>=(1..=1000).map(|id|game(id,"/fixture", &format!("steamapps/common/{id}"))).collect();
        let mut copies=games.clone();
        copies.push(game(7,"/other","steamapps/music/music"));
        let checks=Cell::new(0);
        let index=Index::new(&games,&copies,&copies,|id|{checks.set(checks.get()+1);id==6});
        assert!(checks.get()<=games.len()+copies.len());
        assert!(index.is_music(6)&&index.is_music(7)&&!index.is_music(8));
        for (n,row) in games.iter().enumerate() {
            assert!(index.matches_row(n,row,index.default_copy(&games,row.app_id)));
        }
        assert_eq!(checks.get(),1000);
    }
    #[test]
    fn w52_ready_frame_first_game_and_duplicate_copy_never_fall_back(){
        let a=game(41,"/first","steamapps/common/a");
        let b=game(41,"/second","steamapps/common/a");
        let games=vec![a.clone(),b.clone()];
        let rows=vec![a.clone(),b.clone(),b.clone()];
        let index=Index::new(&games,&rows,&rows,|_|false);
        assert!(index.matches_row(0,&a,index.default_copy(&games,41)));
        assert!(!index.matches_row(1,&b,index.default_copy(&games,41)));
        assert!(!index.matches_row(1,&b,Some(&b)));
        assert!(!index.matches_row(2,&b,Some(&b)));
        let rows=vec![a.clone(),b.clone()];
        let index=Index::new(&games,&rows,&rows,|_|false);
        assert!(index.matches_row(1,&b,Some(&b)));
        assert!(!index.matches_row(0,&a,Some(&b)));
        assert!(!index.matches_row(1,&b,None));
    }

    #[test]
    fn w52_ready_raw_index_reuses_steady_generations_and_accepts_same_size_batch_updates() {
        use std::sync::Arc;

        let a = game(43, "/physical-a", "steamapps/common/game");
        let b = game(43, "/physical-b", "steamapps/common/game");
        let c = game(44, "/physical-a", "steamapps/common/another");
        let old_rows = [a.clone(), c.clone()];
        let new_rows = [c.clone(), b.clone()];
        let stamp = Stamp { owner: 71, login: 19, local_rev: 3, apps_rev: 8, games: 2, rows: 2 };
        let original = Arc::new(Index::new(&old_rows, &old_rows, &old_rows, |id| id == 44));
        let cache = Cached::new(stamp, original.clone());

        for _ in 0..120 {
            assert!(Arc::ptr_eq(&cache.clone().into_matching_index(stamp).unwrap(), &original));
        }
        assert!(original.is_music(44));
        assert!(original.matches_row(0, &a, original.default_copy(&old_rows, 43)));

        for revised in [
            Stamp { owner: 72, ..stamp },
            Stamp { login: 20, ..stamp },
            Stamp { local_rev: 4, ..stamp },
            Stamp { apps_rev: 9, ..stamp },
            Stamp { games: 3, ..stamp },
            Stamp { rows: 3, ..stamp },
        ] {
            assert!(cache.clone().into_matching_index(revised).is_none());
        }
        let refreshed = Stamp { local_rev: 4, apps_rev: 9, ..stamp };
        let next = Cached::new(
            refreshed,
            Arc::new(Index::new(&new_rows, &new_rows, &new_rows, |_| false)),
        ).into_matching_index(refreshed).unwrap();
        assert!(!next.is_music(44));
        assert!(next.matches_row(1, &b, next.default_copy(&new_rows, 43)));
        assert!(!next.matches_row(0, &a, next.default_copy(&new_rows, 43)));

        // Even the cached raw index does not grant readiness when the live
        // selected copy or its current install state no longer qualifies.
        let mut not_installed = b.clone();
        not_installed.state = model::InstallState::UpdateRequired;
        assert!(!next.matches_row(1, &b, Some(&not_installed)));
        assert!(!next.matches_row(1, &b, None));
    }

    #[test]
    fn m43q_ready_catalog_refresh_keeps_local_index_and_updates_music() {
        use std::sync::Arc;
        let mut games: Vec<_> = (1..=2_048)
            .map(|id| game(id, "/main", &format!("steamapps/common/{id}")))
            .collect();
        let mut copies = games.clone();
        let a = games[41].clone();
        let b = game(42, "/peer", "steamapps/common/42");
        copies.extend([b.clone(), b.clone()]);
        copies.push(game(7, "/peer", "steamapps/music/score"));
        let stamp = Stamp { owner: 71, login: 19, local_rev: 4, apps_rev: 20,
            games: games.len(), rows: copies.len() };
        let calls = Cell::new(0);
        let (mut cache, changed) = Cached::resolve(None, stamp, &games, &copies, &copies, |id| {
            calls.set(calls.get() + 1);
            id == 9
        });
        assert!(changed);
        assert_eq!(calls.get(), games.len());
        let before = cache.index();
        assert!(before.is_music(7) && before.is_music(9));
        assert!(before.matches_row(41, &a, before.default_copy(&games, 42)));
        assert!(!before.matches_row(games.len(), &b, Some(&b)));
        for _ in 0..120 {
            let (next, changed) = Cached::resolve(Some(cache), stamp, &games, &copies, &copies,
                |_| panic!("steady Ready frame must not repeat PICS lookup"));
            assert!(!changed && Arc::ptr_eq(&next.index(), &before));
            cache = next;
        }

        let refreshed = Stamp { apps_rev: 21, ..stamp };
        let (cache, changed) = Cached::resolve(Some(cache), refreshed, &games, &copies, &copies,
            |id| id == 10);
        let after_catalog = cache.index();
        assert!(changed && !Arc::ptr_eq(&before, &after_catalog));
        assert!(Arc::ptr_eq(&before.raw, &after_catalog.raw),
            "apps-only publication must not rebuild local copy keys or uniqueness");
        assert!(after_catalog.is_music(7) && after_catalog.is_music(10) && !after_catalog.is_music(9));

        // Withdraw the old selected copy and retain one distinct peer, at
        // the same vector sizes. The new local revision owns its own indices.
        games[41] = b.clone();
        copies[41] = b.clone();
        let extra = games.len();
        copies[extra] = game(2_049, "/main", "steamapps/common/2049");
        copies[extra + 1] = game(2_050, "/main", "steamapps/common/2050");
        copies.swap(41, 42);
        let (cache, changed) = Cached::resolve(Some(cache), Stamp { local_rev: 5, ..refreshed },
            &games, &copies, &copies, |id| id == 10);
        let after_disk = cache.index();
        assert!(changed && !Arc::ptr_eq(&after_catalog.raw, &after_disk.raw));
        let current = after_disk.default_copy(&games, 42);
        assert!(after_disk.matches_row(42, &copies[42], current));
        assert!(!after_disk.matches_row(42, &copies[42], Some(&a)));
        assert!(!after_disk.matches_row(42, &copies[42], None));
        let mut pending = b;
        pending.state = model::InstallState::UpdateRequired;
        assert!(!after_disk.matches_row(42, &copies[42], Some(&pending)));
        assert!(after_disk.is_music(7) && after_disk.is_music(10));
    }


    #[test]
    fn m46q_ready_same_library_conflict_waits_for_unambiguous_reinstall() {
        let selected = game(41, "/main", "steamapps/common/current");
        let mut overlap = game(41, "/main", "steamapps/common/stale");
        overlap.state = model::InstallState::Downloading;
        let other = game(42, "/main", "steamapps/common/stale");
        let games = [selected.clone(), other.clone()];
        let rows = [selected.clone(), overlap.clone(), other.clone()];
        let stamp = Stamp { owner: 71, login: 19, local_rev: 7, apps_rev: 12, games: 2, rows: 3 };
        let (cache, _) = Cached::resolve(None, stamp, &games, &rows, &rows, |_| false);
        let before = cache.index();
        assert!(!before.matches_row(0, &selected, before.default_copy(&games, 41)));
        assert!(!before.matches_row(1, &overlap, Some(&overlap)));
        assert!(before.matches_row(2, &other, Some(&other)));

        // The next same-sized publication has only a genuinely distinct copy.
        let peer = game(41, "/other", "steamapps/common/current");
        let fresh_rows = [selected.clone(), peer.clone(), other.clone()];
        let (cache, changed) = Cached::resolve(Some(cache), Stamp { local_rev: 8, ..stamp },
            &games, &fresh_rows, &fresh_rows, |_| false);
        assert!(changed);
        let ready = cache.index();
        assert!(ready.matches_row(0, &selected, ready.default_copy(&games, 41)));
        assert!(ready.matches_row(1, &peer, Some(&peer)));
        assert!(!ready.matches_row(0, &selected, Some(&peer)));
        let pending = InstalledGame { state: model::InstallState::UpdateRequired, ..selected.clone() };
        assert!(!ready.matches_row(0, &selected, Some(&pending)));
        assert!(!ready.matches_row(0, &selected, None));
    }

    #[test]
    fn m46q_ready_same_install_dir_conflict_does_not_select_either_root() {
        let selected = game(41, "/main", "steamapps/common/a");
        let mut overlap = game(41, "/other", "steamapps/common/b");
        overlap.install_dir = selected.install_dir.clone();
        let other = game(42, "/main", "steamapps/common/a");
        let rows = [overlap.clone(), selected.clone(), other.clone()];
        let index = Index::new(&rows, &rows, &rows, |_| false);
        assert!(!index.matches_row(0, &overlap, Some(&overlap)));
        assert!(!index.matches_row(1, &selected, Some(&selected)));
        assert!(index.matches_row(2, &other, Some(&other)));
    }

    #[test]
    fn m49b_ready_checks_both_live_install_states_without_rebuilding_raw_identity() {
        use model::InstallState;

        let primary = game(41, "/external", "steamapps/common/primary");
        let unchanged = game(42, "/internal", "steamapps/common/other");
        let games = [primary.clone(), unchanged.clone()];
        let stamp = Stamp { owner: 81, login: 23, local_rev: 4, apps_rev: 7, games: 2, rows: 2 };
        let (mut cache, _) = Cached::resolve(None, stamp, &games, &games, &games, |_| false);
        let original = cache.index();
        // Manifest flags are one source only. An Installed state isn't a Play
        // authorization: folder, active job and build checks remain downstream.
        let cases = [
            (InstallState::Installed, InstallState::Installed, vec![41, 42]),
            (InstallState::Downloading, InstallState::Installed, vec![42]),
            (InstallState::Installed, InstallState::Downloading, vec![42]),
            (InstallState::UpdateRequired, InstallState::Installed, vec![42]),
            (InstallState::Installed, InstallState::Unknown, vec![42]),
            (InstallState::Installed, InstallState::Installed, vec![41, 42]),
        ];
        for (row_state, selected_state, expected) in cases {
            let rows = [InstalledGame { state: row_state, ..primary.clone() }, unchanged.clone()];
            let selected = [InstalledGame { state: selected_state, ..primary.clone() }, unchanged.clone()];
            let (next, changed) = Cached::resolve(Some(cache), stamp, &selected, &rows, &rows,
                |_| panic!("live install state must not force a catalog lookup"));
            let index = next.index();
            assert!(!changed && Arc::ptr_eq(&original, &index));
            let actual: Vec<_> = rows.iter().enumerate()
                .filter(|(n, row)| index.matches_row(*n, row, index.default_copy(&selected, row.app_id)))
                .map(|(_, row)| row.app_id).collect();
            assert_eq!(actual, expected, "row={row_state:?}, selected={selected_state:?}");
            cache = next;
        }
    }
}
