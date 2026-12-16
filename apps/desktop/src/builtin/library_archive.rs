//! Static library data predating account ownership. Keep original snapshots
//! separate from editable shelves, the current account and Steam's merge base.
use super::*;

/// Read-only disclosure for a Steam dynamic collection that is not ported to
/// Aurora's editable local collections. Never enters Steam writeback or merge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct DynamicCollection {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) games: Vec<AppId>,
}

impl From<&model::SteamCollection> for DynamicCollection {
    fn from(col: &model::SteamCollection) -> Self {
        Self { id: col.id.clone(), name: col.name.clone(), games: col.games.clone() }
    }
}

impl DynamicCollection {
    pub(crate) fn title(&self) -> String {
        let text = visible_name(&self.name);
        if text.is_empty() {
            t!("Unnamed collection").to_owned()
        } else {
            t!("Collection · {name}", name = text)
        }
    }

    pub(crate) fn limit_summary(&self) -> String {
        format!("{} · {} ({})", self.title(), t!("Unsupported"), self.games.len())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Profile {
    favorites: BTreeSet<AppId>,
    hidden: BTreeSet<AppId>,
    collections: Vec<Collection>,
    base: Option<client::collections::Collections>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dynamic: Vec<DynamicCollection>,
}

impl Profile {
    fn populated(&self) -> bool {
        !(self.favorites.is_empty()
            && self.hidden.is_empty()
            && self.collections.is_empty()
            && self.dynamic.is_empty())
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
    dynamic_view: Arc<Vec<DynamicCollection>>,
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

fn canonical_name_key(name: &str) -> String {
    visible_name(name).to_lowercase()
}

fn valid_collection_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 40
        && !trimmed.chars().any(char::is_control)
        && !visible_name(trimmed).is_empty()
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
        let mut dynamic: BTreeMap<String, (String, String, BTreeSet<AppId>)> = BTreeMap::new();
        for source in &self.snapshots {
            favorites.extend(source.favorites.iter().copied());
            hidden.extend(source.hidden.iter().copied());
            for c in &source.collections {
                let name = c.name.trim();
                let (_, items) = names.entry(name.to_lowercase()).or_insert_with(|| (name.to_owned(), BTreeSet::new()));
                items.extend(c.games.iter().copied());
            }
            for d in &source.dynamic {
                let id = d.id.trim();
                let name = d.name.trim();
                let key = if !id.is_empty() {
                    format!("id:{}", id.to_lowercase())
                } else {
                    format!("name:{}", canonical_name_key(name))
                };
                let entry = dynamic
                    .entry(key)
                    .or_insert_with(|| (id.to_owned(), name.to_owned(), BTreeSet::new()));
                if entry.1.is_empty() && !name.is_empty() {
                    entry.1 = name.to_owned();
                }
                entry.2.extend(d.games.iter().copied());
            }
        }
        let mut rows = vec![];
        for (label, items) in [(Label::Favorite, favorites), (Label::Hidden, hidden)] {
            if !items.is_empty() { rows.push(Group { label, games: items.into_iter().collect() }); }
        }
        for (name, items) in names.into_values() {
            rows.push(Group { label: Label::Named(name), games: items.into_iter().collect() });
        }
        let dynamic_rows: Vec<DynamicCollection> = dynamic
            .into_values()
            .map(|(id, name, games)| DynamicCollection { id, name, games: games.into_iter().collect() })
            .collect();
        self.unique_games = rows
            .iter()
            .flat_map(|g| g.games.iter().copied())
            .chain(dynamic_rows.iter().flat_map(|d| d.games.iter().copied()))
            .collect::<BTreeSet<_>>()
            .len();
        self.view = Arc::new(rows);
        self.dynamic_view = Arc::new(dynamic_rows);
    }
}

// Steam's built-in groups may be absent on a new account. Reading an archive
// must not create a pair of empty groups or malformed named groups just
// because the local model has them.
pub(super) fn account_delta_source(
    mut local: client::collections::Collections, base: &client::collections::Collections,
) -> client::collections::Collections {
    local.retain(|key, row| {
        if matches!(key.as_str(), "favorite" | "hidden") {
            !row.games.is_empty() || base.contains_key(key)
        } else {
            valid_collection_name(&row.name) || base.contains_key(key)
        }
    });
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
        if !self.collection_demo && next.is_some() && self.collection_owner == next { return; }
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
            dynamic: Vec::new(),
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
            && (!self.device_collections.view.is_empty() || !self.device_collections.dynamic_view.is_empty()))
            .then(|| self.device_collections.view.clone())
    }

    fn matching_account_group(&self, row: &Group) -> bool {
        match &row.label {
            Label::Favorite => !self.favorites.is_empty(),
            Label::Hidden => !self.hidden.is_empty(),
            Label::Named(name) => {
                let key = canonical_name_key(name);
                !key.is_empty() && self.collections.iter().any(|c| canonical_name_key(&c.name) == key)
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
        if !self.device_collections.dynamic_view.is_empty() {
            let names = self.device_collections.dynamic_view.iter()
                .map(DynamicCollection::limit_summary)
                .collect::<Vec<_>>()
                .join(" · ");
            summary.push('\n');
            summary.push_str(&format!("{} ({}): {names}", t!("Unsupported"), self.device_collections.dynamic_view.len()));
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
                    if !self.device_collections.dynamic_view.is_empty() {
                        ui.add_space(12.0);
                        ui.label(w::text_semibold(format!("{} ({})", t!("Unsupported"), self.device_collections.dynamic_view.len()), 15.0, t.text_dim));
                        for row in self.device_collections.dynamic_view.iter() {
                            ui.push_id(("device-dynamic", owner, row.id.as_str(), row.name.as_str()), |ui| {
                                ui.add(egui::Label::new(w::text(row.limit_summary(), 14.0, t.text_dim)).wrap());
                            });
                        }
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

    #[test]
    fn local_collection_create_rename_delete_duplicate_rejection_and_atomic_persistence() {
        use sha2::{Digest, Sha256};

        // Name validation rejects empty, whitespace, BiDi/control-only, control-containing, and >40-char names.
        for bad in ["", "   ", "\t\n", "\u{200f}\u{202e}", "RPG\nHack", &"字".repeat(41)] {
            assert!(!valid_collection_name(bad), "expected rejection for {bad:?}");
        }
        for good in ["周末游戏", "  空之轨迹  ", &"字".repeat(40)] {
            assert!(valid_collection_name(good), "expected acceptance for {good:?}");
        }
        assert_eq!(canonical_name_key("  RPG  "), canonical_name_key("r\u{200e}pg"));
        assert_eq!(canonical_name_key("周末游戏"), canonical_name_key(" 周\u{200f}末游戏 "));

        // Prepare synthetic Steam config files and record their exact bytes & SHA-256 hashes.
        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let cloud_ns = steam_root.join("userdata/7/config/cloud-storage-namespace-1.json");
        let shared_cfg = steam_root.join("userdata/7/7/remote/sharedconfig.vdf");
        std::fs::create_dir_all(cloud_ns.parent().unwrap()).unwrap();
        std::fs::create_dir_all(shared_cfg.parent().unwrap()).unwrap();
        let cloud_bytes = br#"[["user-collections.uc-1",{"value":"{\"id\":\"uc-1\",\"name\":\"Steam\",\"added\":[10]}"}]]"#.to_vec();
        let shared_bytes = br#""UserRoamingConfigStore" { "Software" { "Valve" { "Steam" { "apps" { "10" { "tags" { "0" "favorite" } } } } } } }"#.to_vec();
        std::fs::write(&cloud_ns, &cloud_bytes).unwrap();
        std::fs::write(&shared_cfg, &shared_bytes).unwrap();
        let cloud_hash = Sha256::digest(&cloud_bytes).to_vec();
        let shared_hash = Sha256::digest(&shared_bytes).to_vec();

        // Helper mimicking atomic per-account create/rename with empty & duplicate rejection.
        let create_local = |v: &mut Library, raw: &str, games: &[AppId]| -> Result<usize, &'static str> {
            if !valid_collection_name(raw) {
                return Err("invalid");
            }
            let key = canonical_name_key(raw);
            if v.collections.iter().any(|c| canonical_name_key(&c.name) == key) {
                return Err("duplicate");
            }
            v.collections.push(Collection {
                name: raw.trim().to_owned(),
                games: games.iter().copied().collect(),
                steam_id: Some(client::collections::new_id()),
            });
            Ok(v.collections.len() - 1)
        };
        let rename_local = |v: &mut Library, index: usize, raw: &str| -> Result<(), &'static str> {
            if index >= v.collections.len() {
                return Err("missing");
            }
            if !valid_collection_name(raw) {
                return Err("invalid");
            }
            let key = canonical_name_key(raw);
            if v.collections.iter().enumerate().any(|(i, c)| i != index && canonical_name_key(&c.name) == key) {
                return Err("duplicate");
            }
            v.collections[index].name = raw.trim().to_owned();
            Ok(())
        };

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState { steam_root, ..Default::default() };
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;

        let mut v = Library::default();
        login(&mut v, 7);

        // Create, reject duplicates/empty, rename, and delete collections.
        let idx_a = create_local(&mut v, "  周末游戏  ", &[100, 200]).unwrap();
        let idx_b = create_local(&mut v, "RPG", &[300]).unwrap();
        assert_eq!(create_local(&mut v, "   ", &[1]), Err("invalid"));
        assert_eq!(create_local(&mut v, "周末游戏", &[1]), Err("duplicate"));
        assert_eq!(create_local(&mut v, "r\u{200e}pg", &[1]), Err("duplicate"));

        assert_eq!(rename_local(&mut v, idx_a, "   "), Err("invalid"));
        assert_eq!(rename_local(&mut v, idx_a, "rpg"), Err("duplicate"));
        assert_eq!(rename_local(&mut v, idx_a, "  空之轨迹合集  "), Ok(()));
        assert_eq!(v.collections[idx_a].name, "空之轨迹合集");
        assert_eq!(v.collections[idx_a].games, [100, 200].into_iter().collect());

        v.filter = Filter::Collection(idx_b);
        v.collections_view = Some(CollectionsView::Detail(idx_b));
        v.delete_collection(idx_a);
        assert_eq!(v.collections.len(), 1);
        assert_eq!(v.collections[0].name, "RPG");
        assert!(v.filter == Filter::Collection(0));
        assert_eq!(v.collections_view, Some(CollectionsView::Detail(0)));

        // Toggle favorites and hidden games per account.
        {
            let mut ctx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(v.toggle_favorite(&mut ctx, 100));
            assert!(v.favorites.contains(&100));
            assert!(!v.toggle_favorite(&mut ctx, 100));
            assert!(!v.favorites.contains(&100));
            assert!(v.toggle_favorite(&mut ctx, 200));

            assert!(v.toggle_hidden(&mut ctx, 300));
            assert!(v.hidden.contains(&300));
            assert!(!v.toggle_hidden(&mut ctx, 300));
            assert!(!v.hidden.contains(&300));
            assert!(v.toggle_hidden(&mut ctx, 400));
        }

        // Switch to account 8: account 7's collections/favorites/hidden do not leak.
        login(&mut v, 8);
        assert!(v.collections.is_empty() && v.favorites.is_empty() && v.hidden.is_empty());
        create_local(&mut v, "Account 8 Only", &[808]).unwrap();
        v.favorites.insert(808);

        // Atomic write (tmp -> rename) and reload per account.
        let save_path = tmp.path().join("aurora-library.json");
        let tmp_path = tmp.path().join("aurora-library.json.tmp");
        std::fs::write(&tmp_path, v.save().unwrap()).unwrap();
        std::fs::rename(&tmp_path, &save_path).unwrap();

        let mut restored = Library::default();
        restored.load(&std::fs::read_to_string(&save_path).unwrap());
        assert!(restored.collections.is_empty() && restored.favorites.is_empty());

        login(&mut restored, 7);
        assert_eq!(restored.collections.len(), 1);
        assert_eq!(restored.collections[0].name, "RPG");
        assert_eq!(restored.favorites, [200].into_iter().collect());
        assert_eq!(restored.hidden, [400].into_iter().collect());

        login(&mut restored, 8);
        assert_eq!(restored.collections.len(), 1);
        assert_eq!(restored.collections[0].name, "Account 8 Only");
        assert_eq!(restored.favorites, [808].into_iter().collect());
        assert!(restored.hidden.is_empty());

        // Steam's local files were never mutated.
        assert_eq!(std::fs::read(&cloud_ns).unwrap(), cloud_bytes);
        assert_eq!(std::fs::read(&shared_cfg).unwrap(), shared_bytes);
        assert_eq!(Sha256::digest(std::fs::read(&cloud_ns).unwrap()).as_slice(), cloud_hash.as_slice());
        assert_eq!(Sha256::digest(std::fs::read(&shared_cfg).unwrap()).as_slice(), shared_hash.as_slice());
    }

    #[test]
    fn dynamic_collections_disclose_read_only_limits_without_silent_loss_or_steam_writeback() {
        let steam_list = vec![
            model::SteamCollection { id: "uc-static".into(), name: "手选列表".into(), games: vec![10], dynamic: false },
            model::SteamCollection { id: "uc-dyn-1".into(), name: "动态 · 动作游戏".into(), games: vec![101, 102], dynamic: true },
            model::SteamCollection { id: String::new(), name: "   ".into(), games: vec![103], dynamic: true },
        ];
        let dynamic_records: Vec<DynamicCollection> = steam_list.iter().filter(|c| c.dynamic).map(DynamicCollection::from).collect();
        assert_eq!(dynamic_records.len(), 2);

        // Dynamic collections never enter editable collections or Steam upload deltas.
        let mut v = Library::default();
        let dyn_only = Profile { dynamic: dynamic_records.clone(), ..Default::default() };
        assert!(dyn_only.populated());
        let mut duplicate_dyn = Profile {
            dynamic: vec![DynamicCollection { id: "uc-dyn-1".into(), name: String::new(), games: vec![102, 104] }],
            ..Default::default()
        };
        duplicate_dyn.collections.push(named("历史静态", &[55]));
        v.restore_collection_profiles(
            None,
            [(0, dyn_only)].into_iter().collect(),
            Device { snapshots: vec![duplicate_dyn], ..Default::default() },
        );

        login(&mut v, 7);
        v.merge_steam_collections(&steam_list);
        assert_eq!(v.collections.len(), 1);
        assert_eq!(v.collections[0].name, "手选列表");
        let active = v.collections_local();
        let base = &v.collections_base.as_ref().unwrap().1;
        assert!(!base.contains_key("uc-dyn-1"));
        let (save, delete) = client::collections::diff(base, &account_delta_source(active, base));
        assert!(save.is_empty() && delete.is_empty());

        // Dynamic collections are merged/deduplicated into dynamic_view and disclosed in device_overview & device_page.
        assert_eq!(v.device_collections.dynamic_view.len(), 2);
        let merged_dyn = v.device_collections.dynamic_view.iter().find(|d| d.id == "uc-dyn-1").unwrap();
        assert_eq!(merged_dyn.games, [101, 102, 104]);
        assert!(merged_dyn.limit_summary().contains("动态 · 动作游戏"));
        assert!(merged_dyn.limit_summary().contains(t!("Unsupported")));
        assert!(merged_dyn.limit_summary().contains("(3)"));

        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let (_groups, summary) = v.device_overview(&state, None).unwrap();
        assert!(summary.contains(t!("Unsupported")));
        assert!(summary.contains("动态 · 动作游戏"));
        assert!(summary.contains(t!("Unnamed collection")));

        // Render device_page headlessly to confirm dynamic collection disclosures paint cleanly.
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let local = local::LocalState::default();
        let theme = Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        let cx = Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        let egui_ctx = egui::Context::default();
        let mut out = egui_ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 600.0))),
                ..Default::default()
            },
            |ui| v.device_page(ui, &theme, &cx, None),
        );
        out.textures_delta.clear();

        // A dynamic-only archive (with zero static groups) is still visible instead of silently dropped.
        let mut only_dyn = Library::default();
        only_dyn.restore_collection_profiles(
            None,
            [(0, Profile { dynamic: dynamic_records, ..Default::default() })].into_iter().collect(),
            Device::default(),
        );
        login(&mut only_dyn, 7);
        let (groups, summary) = only_dyn.device_overview(&state, None).unwrap();
        assert!(groups.is_empty());
        assert!(summary.contains("动态 · 动作游戏"));
    }

    #[test]
    fn demo_flag_never_hijacks_owner_switch_and_blank_collections_never_upload() {
        let mut v = Library::default();
        login(&mut v, 7);
        v.favorites.insert(11);
        v.collection_demo = true;
        // Even if collection_owner matches next, an active demo flag must isolate and not reuse stale demo state.
        v.switch_collections(Some(7));
        assert!(!v.collection_demo);
        assert!(v.favorites.is_empty());
        assert_eq!(v.device_collections.isolated.len(), 1);
        assert!(v.device_collections.view.is_empty());

        // Blank/control-only named collections never enter Steam upload unless already present in base.
        let mut local = client::collections::Collections::new();
        local.insert("uc-blank".into(), client::collections::Entry { name: " \u{200f} ".into(), games: [1].into_iter().collect() });
        local.insert("uc-ok".into(), client::collections::Entry { name: "我的收藏".into(), games: [2].into_iter().collect() });
        local.insert("uc-in-base".into(), client::collections::Entry { name: " ".into(), games: [3].into_iter().collect() });
        let mut base = client::collections::Collections::new();
        base.insert("uc-in-base".into(), client::collections::Entry { name: "Old".into(), games: [3].into_iter().collect() });
        let filtered = account_delta_source(local, &base);
        assert!(!filtered.contains_key("uc-blank"));
        assert!(filtered.contains_key("uc-ok"));
        assert!(filtered.contains_key("uc-in-base"));
    }
}
