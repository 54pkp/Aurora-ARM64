//! Owner-local Library display settings, never account metadata or capability.
use super::{LibraryView, library_sort_name_owner, library_search_sort_scope, sync_bp_sort_from_steam};
use crate::app::{LibrarySortReadback, Prefs};
use crate::bigpicture::{BigPicture, Frame};
use crate::bigpicture::screens::library_search::LibrarySortMode;
use crate::bigpicture::steam_ui::library::{CollectionKey, CollectionSort, LibraryTab, ShortcutSort, set_root_collection_sort};

pub(super) enum Choice { Steam(LibrarySortMode), NonSteam(ShortcutSort), Collections(CollectionSort) }

fn steam_mode(value: Option<u8>) -> LibrarySortMode {
    match value {
        Some(0)=>LibrarySortMode::Title, Some(2)=>LibrarySortMode::Playtime,
        Some(3)=>LibrarySortMode::Size, Some(4)=>LibrarySortMode::ReleaseDate,
        Some(5)=>LibrarySortMode::ReviewScore, Some(6)=>LibrarySortMode::FriendsPlaying,
        Some(7)=>LibrarySortMode::AchievementCompletion, Some(8)=>LibrarySortMode::AddedDate,
        Some(9)=>LibrarySortMode::Metacritic, _=>LibrarySortMode::Recent,
    }
}
fn steam_code(mode: LibrarySortMode) -> u8 {
    match mode { LibrarySortMode::Title=>0, LibrarySortMode::Recent=>1,
        LibrarySortMode::Playtime=>2, LibrarySortMode::Size=>3, LibrarySortMode::ReleaseDate=>4,
        LibrarySortMode::ReviewScore=>5, LibrarySortMode::FriendsPlaying=>6,
        LibrarySortMode::AchievementCompletion=>7, LibrarySortMode::AddedDate=>8, LibrarySortMode::Metacritic=>9 }
}
/// Stable view IDs, deliberately independent of translated names, ordering,
/// filter text, timestamp, or member contents. The owner is separate in Prefs.
pub(super) fn steam_view_key(tab: LibraryTab, collection: Option<&CollectionKey>, owner: model::SteamId) -> Option<String> {
    if owner==0 { return None; }
    if let Some(collection)=collection {
        if tab!=LibraryTab::Collections || collection.owner()!=owner { return None; }
        let key=match collection {
            CollectionKey::AccountStatic{id,..} if !id.trim().is_empty()=>format!("collection/account-static/{id}"),
            CollectionKey::LocalStaticSnapshot{id,..} if !id.trim().is_empty()=>format!("collection/local-snapshot/{id}"),
            #[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
            CollectionKey::LocalGroup{id,..}=>format!("collection/local-group/{id}"),
            #[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
            CollectionKey::AccountDynamic{id,..} if !id.trim().is_empty()=>format!("collection/account-dynamic/{id}"),
            #[cfg(any(test,all(target_os="linux",target_arch="aarch64")))]
            CollectionKey::DeviceDynamic{id,..} if !id.trim().is_empty()=>format!("collection/device-dynamic/{id}"),
            _=>return None,
        };
        return Some(key);
    }
    Some(match tab {
        LibraryTab::GreatOnDeck=>"tab/great-on-deck",
        LibraryTab::AllGames=>"tab/all-games",
        LibraryTab::Installed=>"tab/installed",
        LibraryTab::Favorites=>"tab/favorites",
        LibraryTab::RemotePlay=>"tab/remote-play",
        LibraryTab::Soundtracks=>"tab/soundtracks",
        LibraryTab::NonSteam|LibraryTab::Collections=>return None,
    }.to_owned())
}
fn scoped_steam_mode(prefs:&Prefs, owner:model::SteamId, view:Option<&str>)->LibrarySortMode {
    let legacy=prefs.bp_library_sort_readback(owner).unwrap_or_default().steam;
    steam_mode(view.and_then(|view|prefs.bp_library_view_sort(owner,view)).or(legacy))
}
pub(super) fn projected_steam_mode(bp:&BigPicture,f:&Frame)->Option<LibrarySortMode> {
    let who=owner(bp,f)?;
    let key=steam_view_key(bp.steam_library_tab,bp.steam_library_collection.as_ref().map(|(key,_)|key),who);
    Some(scoped_steam_mode(&f.app.prefs,who,key.as_deref()))
}

fn nonsteam_mode(value: Option<u8>) -> ShortcutSort {
    match value { Some(1)=>ShortcutSort::Alphabetical, Some(2)=>ShortcutSort::Recent, _=>ShortcutSort::Library }
}
fn collection_mode(value: Option<u8>) -> CollectionSort {
    match value { Some(1)=>CollectionSort::NameDescending, Some(2)=>CollectionSort::CountDescending,
        Some(3)=>CollectionSort::CountAscending, _=>CollectionSort::NameAscending }
}
fn admit(prefs:&mut Prefs, owner:model::SteamId, choice:Choice)->bool {
    let mut next=prefs.bp_library_sort_readback(owner).unwrap_or_default();
    // Old/future encodings are ignored independently rather than preventing
    // a user from choosing a valid mode for a different category.
    next.steam=next.steam.filter(|v|*v<=9);
    next.nonsteam=next.nonsteam.filter(|v|*v<=2);
    next.collections=next.collections.filter(|v|*v<=3);
    match choice {
        Choice::Steam(mode)=>next.steam=Some(steam_code(mode)),
        Choice::NonSteam(v)=>next.nonsteam=Some(match v { ShortcutSort::Library=>0, ShortcutSort::Alphabetical=>1, ShortcutSort::Recent=>2 }),
        Choice::Collections(v)=>next.collections=Some(match v { CollectionSort::NameAscending=>0, CollectionSort::NameDescending=>1, CollectionSort::CountDescending=>2, CollectionSort::CountAscending=>3 }),
    }
    prefs.set_bp_library_sort_readback(owner,next)
}
pub(super) fn owner(bp:&BigPicture, f:&Frame)->Option<model::SteamId> {
    let owner=library_sort_name_owner(&f.app.state,f.app.demo,f.app.exiting)?;
    let scope=library_search_sort_scope(bp,f)?;
    (scope.login!=0 && owner==scope.visit.owner).then_some(owner)
}
pub(super) fn restore(bp:&mut BigPicture, ui:&egui::Ui, f:&Frame, view:&mut LibraryView) {
    let Some(who)=owner(bp,f).filter(|who|*who==view.owner) else {return};
    let saved=f.app.prefs.bp_library_sort_readback(who).unwrap_or_default();
    let key=steam_view_key(bp.steam_library_tab,bp.steam_library_collection.as_ref().map(|(key,_)|key),who);
    if view.steam_sort_view!=key {
        view.explicit_search_sort=None;
        view.steam_sort_view=key;
    }
    view.steam_filter.sort_mode=scoped_steam_mode(&f.app.prefs,who,view.steam_sort_view.as_deref());
    sync_bp_sort_from_steam(bp,view.steam_filter.sort_mode);
    view.shortcut_view.sort=nonsteam_mode(saved.nonsteam);
    set_root_collection_sort(ui.ctx(),who,collection_mode(saved.collections));
}
// A setter's false can mean either no change or rejection. Accept only the
// exact owner/view readback, never the result of an optimistic local cache.
fn persist_choice(prefs: &mut Prefs, who: model::SteamId, view: Option<String>, choice: Choice) -> bool {
    match choice {
        Choice::Steam(mode) => {
            let Some(key) = view.filter(|key| !key.is_empty()) else { return false; };
            let code = steam_code(mode);
            prefs.set_bp_library_view_sort(who, key.clone(), code);
            prefs.bp_library_view_sort(who, &key) == Some(code)
        }
        Choice::NonSteam(sort) => {
            let code = match sort { ShortcutSort::Library => 0, ShortcutSort::Alphabetical => 1, ShortcutSort::Recent => 2 };
            admit(prefs, who, Choice::NonSteam(sort));
            prefs.bp_library_sort_readback(who).and_then(|saved| saved.nonsteam) == Some(code)
        }
        Choice::Collections(sort) => {
            let code = match sort { CollectionSort::NameAscending => 0, CollectionSort::NameDescending => 1,
                CollectionSort::CountDescending => 2, CollectionSort::CountAscending => 3 };
            admit(prefs, who, Choice::Collections(sort));
            prefs.bp_library_sort_readback(who).and_then(|saved| saved.collections) == Some(code)
        }
    }
}

pub(super) fn persist(bp:&BigPicture,f:&mut Frame,choice:Choice) -> bool {
    let Some(who) = owner(bp,f) else { return false; };
    let tab = bp.steam_library_tab;
    let collection = bp.steam_library_collection.as_ref().map(|(key,_)|key);
    let key = match &choice {
        Choice::Steam(_) => {
            if bp.library_search_open || !bp.library_query.trim().is_empty() { return false; }
            let key = steam_view_key(tab, collection, who);
            if key.is_none() { return false; }
            key
        }
        Choice::NonSteam(_) if tab == LibraryTab::NonSteam && collection.is_none() => None,
        Choice::Collections(_) if tab == LibraryTab::Collections && collection.is_none() => None,
        _ => return false,
    };
    persist_choice(&mut f.app.prefs, who, key, choice)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m28g_sort_write_requires_exact_readback_and_noop_is_not_a_rejection() {
        let mut prefs = Prefs::default();
        let (owner, other) = (model::account_to_steam_id(1), model::account_to_steam_id(2));
        let key = "tab/favorites".to_owned();
        assert!(!persist_choice(&mut prefs, 0, Some(key.clone()), Choice::Steam(LibrarySortMode::Size)));
        assert!(!persist_choice(&mut prefs, owner, None, Choice::Steam(LibrarySortMode::Size)));
        assert!(!persist_choice(&mut prefs, owner, Some(String::new()), Choice::Steam(LibrarySortMode::Size)));
        assert!(persist_choice(&mut prefs, owner, Some(key.clone()), Choice::Steam(LibrarySortMode::Size)));
        // The writer returns false for a no-op, but the actual readback matches.
        assert!(persist_choice(&mut prefs, owner, Some(key.clone()), Choice::Steam(LibrarySortMode::Size)));
        assert!(persist_choice(&mut prefs, owner, None, Choice::NonSteam(ShortcutSort::Recent)));
        assert!(persist_choice(&mut prefs, owner, None, Choice::NonSteam(ShortcutSort::Recent)));
        assert!(persist_choice(&mut prefs, owner, None, Choice::Collections(CollectionSort::CountDescending)));
        assert!(!persist_choice(&mut prefs, 0, None, Choice::Collections(CollectionSort::CountAscending)));
        assert_eq!(scoped_steam_mode(&prefs, owner, Some(&key)), LibrarySortMode::Size);
        assert_eq!(scoped_steam_mode(&prefs, other, Some(&key)), LibrarySortMode::Recent);
        let saved = prefs.bp_library_sort_readback(owner).unwrap();
        assert_eq!(nonsteam_mode(saved.nonsteam), ShortcutSort::Recent);
        assert_eq!(collection_mode(saved.collections), CollectionSort::CountDescending);
        assert!(prefs.bp_library_sort_readback(other).is_none());
    }

    #[test]
    fn w52_library_sort_view_overrides_roundtrip_independent_typed_collections_and_tabs() {
        use LibrarySortMode as Sort;
        let mut prefs=Prefs::default();
        let (owner,other)=(model::account_to_steam_id(1),model::account_to_steam_id(2));
        let a=CollectionKey::AccountDynamic{owner,id:"same".into()};
        let b=CollectionKey::DeviceDynamic{owner,id:"same".into()};
        let c=CollectionKey::LocalGroup{owner,id:1};
        let d=CollectionKey::LocalGroup{owner,id:2};
        let key=|k|steam_view_key(LibraryTab::Collections,Some(k),owner).unwrap();
        let keys=[key(&a),key(&b),key(&c),key(&d),
            steam_view_key(LibraryTab::AllGames,None,owner).unwrap(),
            steam_view_key(LibraryTab::Favorites,None,owner).unwrap()];
        assert_eq!(keys.iter().collect::<std::collections::HashSet<_>>().len(),keys.len());
        assert!(steam_view_key(LibraryTab::Collections,Some(&a),other).is_none());
        assert!(steam_view_key(LibraryTab::Favorites,Some(&a),owner).is_none());
        assert!(steam_view_key(LibraryTab::Collections,None,owner).is_none());
        assert!(steam_view_key(LibraryTab::NonSteam,None,owner).is_none());
        assert_ne!(key(&CollectionKey::LocalGroup{owner,id:0}),keys[2]);
        assert!(admit(&mut prefs,owner,Choice::Steam(Sort::Recent)));
        for key in &keys {assert_eq!(scoped_steam_mode(&prefs,owner,Some(key)),Sort::Recent);}
        for (key,mode) in keys.iter().zip([Sort::Size,Sort::Title,Sort::Playtime,Sort::Recent,Sort::Title,Sort::AddedDate]) {
            assert!(prefs.set_bp_library_view_sort(owner,key.clone(),steam_code(mode)));
            assert!(!prefs.set_bp_library_view_sort(owner,key.clone(),steam_code(mode)));
        }
        assert!(!prefs.set_bp_library_view_sort(0,keys[0].clone(),3));
        assert!(!prefs.set_bp_library_view_sort(owner,keys[0].clone(),255));
        let encoded=serde_json::to_string(&prefs).unwrap();
        let reopened:Prefs=serde_json::from_str(&encoded).unwrap();
        assert_eq!(reopened.bp_library_sort_readback(owner),prefs.bp_library_sort_readback(owner));
        for (key,mode) in keys.iter().zip([Sort::Size,Sort::Title,Sort::Playtime,Sort::Recent,Sort::Title,Sort::AddedDate]) {
            assert_eq!(scoped_steam_mode(&reopened,owner,Some(key)),mode);
            assert_eq!(reopened.bp_library_view_sort(other,key),None);
        }
        assert_eq!(scoped_steam_mode(&reopened,owner,None),Sort::Recent);
    }

    #[test]
    fn w52_library_sort_modes_roundtrip_same_owner_not_other_and_invalid_defaults() {
        let mut prefs=Prefs::default();
        let (owner,other)=(model::account_to_steam_id(1),model::account_to_steam_id(2));
        assert!(!admit(&mut prefs,0,Choice::Steam(LibrarySortMode::Size)));
        assert!(admit(&mut prefs,owner,Choice::Steam(LibrarySortMode::Size)));
        assert!(!admit(&mut prefs,owner,Choice::Steam(LibrarySortMode::Size)));
        assert!(admit(&mut prefs,owner,Choice::NonSteam(ShortcutSort::Recent)));
        assert!(admit(&mut prefs,owner,Choice::Collections(CollectionSort::CountDescending)));
        assert!(prefs.bp_library_sort_readback(other).is_none());
        let serialized=serde_json::to_string(&prefs).unwrap();
        let reopened:Prefs=serde_json::from_str(&serialized).unwrap();
        let same=reopened.bp_library_sort_readback(owner).unwrap();
        assert!(reopened.bp_library_sort_readback(other).is_none());
        let legacy:Prefs=serde_json::from_str("{}").unwrap();
        assert!(legacy.bp_library_sort_readback(owner).is_none());
        assert_eq!(steam_mode(same.steam),LibrarySortMode::Size);
        assert_eq!(nonsteam_mode(same.nonsteam),ShortcutSort::Recent);
        assert_eq!(collection_mode(same.collections),CollectionSort::CountDescending);
        let invalid=LibrarySortReadback {steam:Some(255),nonsteam:Some(99),collections:Some(99)};
        assert!(!prefs.set_bp_library_sort_readback(owner,invalid));
        assert_eq!(steam_mode(invalid.steam),LibrarySortMode::Recent);
        assert_eq!(nonsteam_mode(invalid.nonsteam),ShortcutSort::Library);
        assert_eq!(collection_mode(invalid.collections),CollectionSort::NameAscending);
        for mode in LibrarySortMode::ALL { assert_eq!(steam_mode(Some(steam_code(mode))),mode); }
    }
}
