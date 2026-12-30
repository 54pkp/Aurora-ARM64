//! Ready-only revision-scoped raw data index. Never caches authorization or a Play
//! verdict. Row indices preserve the original game's first AppID match and
//! the exact selected copy in the folder worker's own index space.
use model::{AppId,InstalledGame};
use std::collections::{HashMap,HashSet};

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
    pub(super) fn new(stamp: Stamp, index: std::sync::Arc<Index>) -> Self {
        Self { stamp, index }
    }

    pub(super) fn into_matching_index(self, stamp: Stamp) -> Option<std::sync::Arc<Index>> {
        (self.stamp == stamp).then_some(self.index)
    }
}

pub(super) struct Index {
    first:HashMap<AppId,usize>,
    unique:Vec<bool>,
    music:HashSet<AppId>,
}

impl Index {
    pub(super) fn new(games:&[InstalledGame],all_copies:&[InstalledGame],rows:&[InstalledGame],
        mut pics_music:impl FnMut(AppId)->bool)->Self {
        let mut first=HashMap::with_capacity(games.len());
        let mut music=HashSet::new();
        use std::collections::hash_map::Entry;

        for (index, game) in games.iter().enumerate() {
            let first_for_app = match first.entry(game.app_id) {
                Entry::Vacant(entry) => {
                    entry.insert(index);
                    true
                }
                Entry::Occupied(_) => false,
            };
            if local::is_soundtrack(game) || (first_for_app && pics_music(game.app_id)) {
                music.insert(game.app_id);
            }
        }
        for copy in all_copies {
            // PICS is an AppID-level snapshot, not copy-specific. A new copy
            // can still prove music through its own local install path.
            if !music.contains(&copy.app_id)
                && (local::is_soundtrack(copy)
                    || (!first.contains_key(&copy.app_id) && pics_music(copy.app_id)))
            {
                music.insert(copy.app_id);
            }
        }

        let mut seen = HashMap::with_capacity(rows.len());
        let mut unique = vec![true; rows.len()];
        for (index, row) in rows.iter().enumerate() {
            let key = (row.app_id, row.library.as_path(), row.install_dir.as_path());
            match seen.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(index);
                }
                Entry::Occupied(entry) => {
                    unique[*entry.get()] = false;
                    unique[index] = false;
                }
            }
        }
        Self{first,unique,music}
    }

    pub(super) fn is_music(&self,id:AppId)->bool {self.music.contains(&id)}
    pub(super) fn default_copy<'a>(&self,games:&'a[InstalledGame],id:AppId)->Option<&'a InstalledGame>{
        games.get(*self.first.get(&id)?).filter(|row|row.app_id==id)
    }
    pub(super) fn matches_row(&self,index:usize,row:&InstalledGame,selected:Option<&InstalledGame>)->bool{
        self.unique.get(index)==Some(&true)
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
}
