//! Static library data predating account ownership. Keep original snapshots
//! separate from editable shelves, the current account and Steam's merge base.
use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Profile {
    favorites: BTreeSet<AppId>,
    hidden: BTreeSet<AppId>,
    collections: Vec<Collection>,
    base: Option<client::collections::Collections>,
}

impl Profile {
    fn populated(&self) -> bool {
        !(self.favorites.is_empty() && self.hidden.is_empty() && self.collections.is_empty())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Device {
    // The merged display is derived, never serialized over source records.
    snapshots: Vec<Profile>,
    // Conflicting owner evidence is private. Never expose it device-wide.
    isolated: Vec<(Option<SteamId>, Option<SteamId>, Profile)>,
    #[serde(skip)]
    view: Arc<Vec<Group>>,
    #[serde(skip)]
    unique_games: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Label { Favorite, Hidden, Named(String) }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    label: Label,
    pub(crate) games: Vec<AppId>,
}

fn visible_name(name: &str) -> String {
    name.chars().filter(|ch| !matches!(*ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Group {
    pub(crate) fn title(&self) -> String {
        match &self.label {
            Label::Favorite => t!("Favorites").to_owned(),
            Label::Hidden => t!("Hidden games").to_owned(),
            Label::Named(name) => {
                let text = visible_name(name);
                if text.is_empty() { t!("Unnamed collection").to_owned() } else { t!("Collection · {name}", name = text) }
            }
        }
    }

    pub(crate) fn ui_scope_id(&self) -> (&'static str, u8, &str) {
        match &self.label {
            Label::Favorite => ("device-archive", 0, ""),
            Label::Hidden => ("device-archive", 1, ""),
            Label::Named(name) => ("device-archive", 2, name.as_str()),
        }
    }
}

impl Device {
    fn rebuild(&mut self) {
        let mut favorites = BTreeSet::new();
        let mut hidden = BTreeSet::new();
        let mut names: BTreeMap<String, (String, BTreeSet<AppId>)> = BTreeMap::new();
        for source in &self.snapshots {
            favorites.extend(source.favorites.iter().copied());
            hidden.extend(source.hidden.iter().copied());
            for c in &source.collections {
                let name = c.name.trim();
                let (_, items) = names.entry(name.to_lowercase()).or_insert_with(|| (name.to_owned(), BTreeSet::new()));
                items.extend(c.games.iter().copied());
            }
        }
        let mut rows = vec![];
        for (label, items) in [(Label::Favorite, favorites), (Label::Hidden, hidden)] {
            if !items.is_empty() { rows.push(Group { label, games: items.into_iter().collect() }); }
        }
        for (name, items) in names.into_values() {
            rows.push(Group { label: Label::Named(name), games: items.into_iter().collect() });
        }
        self.unique_games = rows.iter().flat_map(|g| g.games.iter().copied()).collect::<BTreeSet<_>>().len();
        self.view = Arc::new(rows);
    }
}

// Steam's built-in groups may be absent on a new account. Reading an archive
// must not create a pair of empty groups just because the local model has them.
pub(super) fn account_delta_source(
    mut local: client::collections::Collections, base: &client::collections::Collections,
) -> client::collections::Collections {
    local.retain(|key, row| !matches!(key.as_str(), "favorite" | "hidden") || !row.games.is_empty() || base.contains_key(key));
    local
}

impl Library {
    pub(super) fn active_collection_account(&self, state: &client::State) -> bool {
        state.phase == client::state::Phase::LoggedIn && state.online() && state.steam_id != 0 && state.account != "demo"
            && self.collection_owner == Some(state.steam_id) && self.account == Some(state.steam_id)
    }

    pub(super) fn restore_collection_profiles(&mut self, owner: Option<SteamId>, mut parked: BTreeMap<SteamId, Profile>, mut device: Device) {
        // Earlier development builds used zero for an unassigned snapshot.
        if let Some(old) = parked.remove(&0) {
            if old.base.is_some() {
                device.isolated.push((Some(0), None, old));
            } else if old.populated() {
                device.snapshots.push(old);
            }
        }
        device.rebuild();
        self.device_collections = device;
        self.parked_collections = parked;
        self.collection_owner = owner;
        // Before even the first login, do not expose a previous account's lists.
        self.switch_collections(None);
    }

    pub(super) fn switch_collections(&mut self, next: Option<SteamId>) {
        let next = next.filter(|id| *id != 0);
        self.collections_loaded = false;
        self.collections_saving = false;
        self.collections_retry = None;
        if next.is_some() && self.collection_owner == next { return; }
        self.collections_view = None;
        self.dragging_game = None;
        self.naming = None;
        self.hidden_only = false;
        self.show_hidden = false;
        if matches!(self.filter, Filter::Collection(_) | Filter::Favorites) {
            self.filter = Filter::All;
        }
        let demo = std::mem::take(&mut self.collection_demo);
        let owner = self.collection_owner.take();
        let base_owner = self.collections_base.as_ref().map(|(id, _)| *id);
        let profile = Profile {
            favorites: std::mem::take(&mut self.favorites),
            hidden: std::mem::take(&mut self.hidden),
            collections: std::mem::take(&mut self.collections),
            base: self.collections_base.take().map(|(_, base)| base),
        };
        match (owner, base_owner) {
            (None, None) if demo => {}
            _ if demo => self.device_collections.isolated.push((owner, base_owner, profile)),
            (None, None) => {
                if profile.populated() {
                    self.device_collections.snapshots.push(profile);
                    self.device_collections.rebuild();
                }
            }
            _ => {
                let key = owner.or(base_owner).unwrap_or(0);
                if key == 0 || base_owner.is_some_and(|id| id != key) || self.parked_collections.contains_key(&key) {
                    self.device_collections.isolated.push((owner, base_owner, profile));
                } else {
                    self.parked_collections.insert(key, profile);
                }
            }
        }
        if let Some(id) = next {
            let profile = self.parked_collections.remove(&id).unwrap_or_default();
            self.favorites = profile.favorites;
            self.hidden = profile.hidden;
            self.collections = profile.collections;
            self.collections_base = profile.base.map(|base| (id, base));
            self.collection_owner = Some(id);
        }
    }

    pub(crate) fn device_groups(&self, state: &client::State) -> Option<Arc<Vec<Group>>> {
        (state.phase == client::state::Phase::LoggedIn && state.steam_id != 0 && state.account != "demo"
            && self.collection_owner == Some(state.steam_id) && self.account == Some(state.steam_id)
            && !self.collection_demo && !self.hide_collections
            && !self.device_collections.view.is_empty()).then(|| self.device_collections.view.clone())
    }

    fn matching_account_group(&self, row: &Group) -> bool {
        match &row.label {
            Label::Favorite => !self.favorites.is_empty(),
            Label::Hidden => !self.hidden.is_empty(),
            Label::Named(name) => {
                let key = visible_name(name).to_lowercase();
                self.collections.iter().any(|c| visible_name(&c.name).to_lowercase() == key)
            }
        }
    }

    pub(crate) fn device_overview(
        &self, state: &client::State, group: Option<usize>,
    ) -> Option<(Arc<Vec<Group>>, String)> {
        let groups = self.device_groups(state)?;
        let mut summary = format!("{} ({}) · {} ({})", t!("Collections"), groups.len(), t!("Games"), self.device_collections.unique_games);
        if group.and_then(|i| groups.get(i)).is_some_and(|row| self.matching_account_group(row)) {
            summary.push('\n');
            summary.push_str(t!("View only · Unknown owner · Separate from your account's collection with the same name."));
        }
        Some((groups, summary))
    }

    pub(super) fn device_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &Ctx, group: Option<usize>) {
        let Some((groups, summary)) = self.device_overview(ctx.state, group) else {
            self.collections_view = None;
            return;
        };
        let active = group.and_then(|i| groups.get(i));
        if group.is_some() && active.is_none() {
            self.collections_view = Some(CollectionsView::Device(None));
        }
        let owner = ctx.state.steam_id;
        egui::ScrollArea::vertical().id_salt(("device-collections", owner, active.map(Group::ui_scope_id))).show(ui, |ui| {
            ui.add_space(20.0);
            w::centered(ui, 1200.0, 24.0, |ui| {
                if w::button(ui, t, Some(icons::BACK), t!("Back"), w::Kind::Secondary, w::Size::Md).clicked() {
                    self.collections_view = Some(if active.is_some() { CollectionsView::Device(None) } else { CollectionsView::Overview });
                    return;
                }
                ui.label(w::text_bold(t!("Collections on this device"), 21.0, t.text));
                ui.add(egui::Label::new(w::text(t!("Recovered from this device. Read only, visible across accounts and never synced to Steam."), 14.0, t.text_dim)).wrap());
                ui.add(egui::Label::new(w::text(summary, 13.0, t.text_dim)).wrap());
                ui.add_space(12.0);
                if let Some(row) = active {
                    ui.label(w::text_semibold(format!("{} ({})", row.title(), row.games.len()), 17.0, t.text));
                    if row.games.is_empty() { ui.label(w::text(t!("No games in this collection."), 14.0, t.text_dim)); }
                    for &id in &row.games {
                        let label = ctx.state.app_name(id).filter(|s| !s.trim().is_empty()).unwrap_or_else(|| t!("Game"));
                        ui.label(w::text(format!("{label}  #{id}"), 15.0, t.text));
                    }
                } else {
                    for (i, row) in groups.iter().enumerate() {
                        let text = format!("{} ({})", row.title(), row.games.len());
                        ui.push_id((owner, row.ui_scope_id()), |ui| {
                            if w::button(ui, t, Some(icons::TAG), &text, w::Kind::Secondary, w::Size::Md).clicked() {
                                self.collections_view = Some(CollectionsView::Device(Some(i)));
                            }
                        });
                    }
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, ids: &[AppId]) -> Collection {
        Collection { name: name.into(), games: ids.iter().copied().collect(), steam_id: Some("old-slot".into()) }
    }

    fn login(v: &mut Library, id: SteamId) {
        v.switch_collections(Some(id));
        v.account = Some(id);
    }

    #[test]
    fn recovered_groups_merge_by_name_without_rewriting_snapshots_or_aliasing_special_groups() {
        let mut v = Library::default();
        v.favorites.insert(1);
        v.hidden.insert(2);
        v.collections = vec![named("  RPG  ", &[3, 7]), named("Favorites", &[4])];
        let old = Profile {
            hidden: [5].into_iter().collect(),
            collections: vec![named("rpg", &[3, 8]), named("空", &[])],
            ..Default::default()
        };
        v.restore_collection_profiles(None, [(0, old)].into_iter().collect(), Device::default());
        let local = &v.device_collections;
        assert_eq!(local.snapshots.len(), 2);
        assert_eq!(local.snapshots[1].collections[0].name, "  RPG  ");
        assert_eq!(local.snapshots[1].collections[0].games.len(), 2);
        assert_eq!(local.view.len(), 5);
        assert_eq!(local.view[0].label, Label::Favorite);
        assert_eq!(local.view[0].games, [1]);
        assert_eq!(local.view[1].label, Label::Hidden);
        assert_eq!(local.view[1].games, [2, 5]);
        assert_eq!(local.view[2].games, [4]);
        assert_eq!(local.view[3].games, [3, 7, 8]);
        assert!(local.view[4].games.is_empty());
        assert!(!v.parked_collections.contains_key(&0));
    }

    #[test]
    fn viewing_history_never_enters_the_steam_merge_or_produces_an_empty_upload() {
        let mut v = Library::default();
        v.favorites.insert(9);
        v.hidden.insert(10);
        v.collections.push(named("same", &[11]));
        v.restore_collection_profiles(None, Default::default(), Default::default());
        let original = v.device_collections.view.clone();
        for owner in [7, 8, 7] {
            login(&mut v, owner);
            v.merge_steam_collections(&[]);
            assert!(v.favorites.is_empty() && v.hidden.is_empty() && v.collections.is_empty());
            let active = v.collections_local();
            let base = &v.collections_base.as_ref().unwrap().1;
            let (save, delete) = client::collections::diff(base, &account_delta_source(active, base));
            assert!(save.is_empty() && delete.is_empty());
            assert_eq!(v.device_collections.view, original);
            v.switch_collections(None);
        }
        login(&mut v, 7);
        v.merge_steam_collections(&[model::SteamCollection {
            id: "old-slot".into(), name: "same".into(), games: vec![23], dynamic: false,
        }]);
        assert_eq!(v.collections[0].games, [23].into_iter().collect());
        assert_eq!(v.device_collections.view[2].games, [11]);
        let mut base = client::collections::Collections::new();
        base.insert("favorite".into(), client::collections::Entry { name: String::new(), games: [99].into_iter().collect() });
        // Clearing a real favorite is still a legitimate account edit.
        assert!(account_delta_source(v.collections_local(), &base).contains_key("favorite"));
    }

    #[test]
    fn owner_proven_by_old_base_stays_private_and_conflicting_evidence_is_isolated() {
        let mut v = Library::default();
        v.favorites.insert(40);
        v.collections_base = Some((7, Default::default()));
        v.restore_collection_profiles(None, Default::default(), Default::default());
        assert!(v.device_collections.view.is_empty() && v.favorites.is_empty());
        login(&mut v, 8);
        assert!(v.favorites.is_empty());
        v.hidden.insert(41);
        login(&mut v, 7);
        assert!(v.favorites.contains(&40) && v.hidden.is_empty());
        login(&mut v, 8);
        assert!(v.hidden.contains(&41) && v.favorites.is_empty());
        v.collections_base = Some((7, Default::default()));
        v.switch_collections(None);
        assert!(v.device_collections.view.is_empty());
        assert_eq!(v.device_collections.isolated.len(), 1);
        assert!(v.device_collections.isolated[0].2.hidden.contains(&41));
        assert!(v.parked_collections[&7].favorites.contains(&40));
    }

    #[test]
    fn device_archive_summary_is_private_to_the_viewer_and_never_adopts_a_name_match() {
        let mut v = Library::default();
        v.favorites.insert(10);
        v.collections.push(named("RPG", &[10, 20]));
        v.restore_collection_profiles(None, Default::default(), Default::default());
        let stored = serde_json::to_string(&v.device_collections).unwrap();
        assert_eq!(v.device_collections.unique_games, 2);
        assert!(!stored.contains("unique_games"));
        login(&mut v, 7);
        v.collections.push(named("  rpg  ", &[30]));
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let (rows, summary) = v.device_overview(&state, Some(1)).unwrap();
        assert_ne!(rows[0].ui_scope_id(), rows[1].ui_scope_id());
        assert_eq!(rows[1].games, [10, 20]);
        assert!(summary.contains('\n'));
        assert_eq!(v.collections[0].games, [30].into_iter().collect());
        v.hide_collections = true;
        assert!(v.device_overview(&state, None).is_none());
        v.hide_collections = false;
        v.collection_demo = true;
        assert!(v.device_overview(&state, None).is_none());
        v.collection_demo = false;
        login(&mut v, 8);
        assert!(v.device_overview(&state, None).is_none());
        state.steam_id = 8;
        assert!(!v.device_overview(&state, Some(1)).unwrap().1.contains('\n'));
        assert!(v.favorites.is_empty() && v.collections.is_empty());
        assert_eq!(serde_json::to_string(&v.device_collections).unwrap(), stored);
        assert_eq!(visible_name("  Old\n\u{202e} title  "), "Old title");
    }

    #[test]
    fn demo_cannot_replace_the_history_or_publish_its_own_groups() {
        let mut v = Library::default();
        v.favorites.insert(1);
        v.restore_collection_profiles(None, Default::default(), Default::default());
        login(&mut v, 7);
        v.hidden.insert(4);
        v.switch_collections(None);
        v.collection_demo = true;
        v.account = Some(9);
        v.favorites.insert(555);
        v.collections.push(named("preview", &[6]));
        let saved: Saved = serde_json::from_str(&v.save().unwrap()).unwrap();
        assert!(saved.favorites.is_empty() && saved.collections.is_empty());
        assert_eq!(saved.device_collections.snapshots.len(), 1);
        assert!(saved.parked_collections[&7].hidden.contains(&4));
        login(&mut v, 7);
        assert_eq!(v.device_collections.view[0].games, [1]);
        assert_eq!(v.device_collections.snapshots.len(), 1);
        assert!(v.hidden.contains(&4) && v.favorites.is_empty());
    }

    #[test]
    fn old_saved_schema_round_trips_without_adoption_or_repeated_migration() {
        let mut saved: Saved = serde_json::from_str(r#"{"favorites":[1],"hidden":[2],"collections":[{"name":"清单","games":[9]}]}"#).unwrap();
        for who in [7, 8, 7] {
            let mut v = Library::default();
            v.favorites = saved.favorites;
            v.hidden = saved.hidden;
            v.collections = saved.collections;
            v.collections_base = saved.collections_base;
            v.restore_collection_profiles(saved.collection_owner, saved.parked_collections, saved.device_collections);
            login(&mut v, who);
            assert_eq!(v.device_collections.snapshots.len(), 1);
            assert_eq!(v.device_collections.view[2].games, [9]);
            assert!(!v.favorites.contains(&1) && !v.hidden.contains(&2) && v.collections.is_empty());
            v.favorites.insert(who as u32);
            saved = serde_json::from_str(&v.save().unwrap()).unwrap();
        }
        assert_eq!(saved.favorites, [7].into_iter().collect());
        assert!(saved.parked_collections[&8].favorites.contains(&8));
    }
}
