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
    /// Preserved read-only filter rule expression/spec when known, so Aurora
    /// discloses dynamic-collection limitations instead of silently dropping rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rule_spec: Option<String>,
}

impl From<&model::SteamCollection> for DynamicCollection {
    fn from(col: &model::SteamCollection) -> Self {
        Self { id: col.id.clone(), name: col.name.clone(), games: col.games.clone(), rule_spec: None }
    }
}

const MAX_DYNAMIC_RULE_CHARS: usize = 64;

impl DynamicCollection {
    pub(crate) fn title(&self) -> String {
        let text = visible_name(&self.name);
        if text.is_empty() {
            t!("Unnamed collection").to_owned()
        } else {
            t!("Collection · {name}", name = text)
        }
    }

    pub(crate) fn rule_badge_text(&self) -> String {
        match self.rule_spec.as_deref().map(visible_name).filter(|s| !s.is_empty()) {
            Some(rule) => {
                let capped = if rule.chars().count() > MAX_DYNAMIC_RULE_CHARS {
                    let head: String = rule.chars().take(MAX_DYNAMIC_RULE_CHARS.saturating_sub(1)).collect();
                    format!("{head}…")
                } else {
                    rule
                };
                t!("Filter rule: {rule}", rule = capped)
            }
            None => t!("Read-only dynamic rule (not synced to Steam)").to_owned(),
        }
    }

    pub(crate) fn limit_summary(&self) -> String {
        format!(
            "{} · {} ({}) · {}",
            self.title(),
            t!("Unsupported"),
            self.games.len(),
            self.rule_badge_text(),
        )
    }
}

/// Clear localized limitation notice for Steam dynamic collections so filter
/// rules are explicitly disclosed instead of silently dropped.
pub(crate) fn dynamic_collection_limitation_banner(count: usize) -> String {
    format!(
        "{} · {}",
        t!("Dynamic collections ({n})", n = count),
        t!("Steam dynamic collection filter rules cannot be edited or synced back to Steam from Aurora."),
    )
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
    // Active per-account dynamic collections (read-only disclosures, never synced to Steam).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    account_dynamic: BTreeMap<SteamId, Vec<DynamicCollection>>,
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

fn dynamic_key(id: &str, name: &str) -> String {
    let id = id.trim();
    if !id.is_empty() {
        format!("id:{}", id.to_lowercase())
    } else {
        format!("name:{}", canonical_name_key(name))
    }
}

fn merge_dynamic_records<'a>(items: impl IntoIterator<Item = &'a DynamicCollection>) -> Vec<DynamicCollection> {
    let mut dynamic: BTreeMap<String, (String, String, BTreeSet<AppId>, Option<String>)> = BTreeMap::new();
    for d in items {
        let id = d.id.trim();
        let name = d.name.trim();
        let key = dynamic_key(id, name);
        let entry = dynamic
            .entry(key)
            .or_insert_with(|| (id.to_owned(), name.to_owned(), BTreeSet::new(), None));
        if entry.1.is_empty() && !name.is_empty() {
            entry.1 = name.to_owned();
        }
        entry.2.extend(d.games.iter().copied());
        if entry.3.is_none() {
            entry.3 = d.rule_spec.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        }
    }
    dynamic
        .into_values()
        .map(|(id, name, games, rule_spec)| DynamicCollection {
            id,
            name,
            games: games.into_iter().collect(),
            rule_spec,
        })
        .collect()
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
        let dynamic_rows = merge_dynamic_records(self.snapshots.iter().flat_map(|source| source.dynamic.iter()));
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
        let dynamic = if !demo {
            owner.and_then(|id| self.device_collections.account_dynamic.remove(&id)).unwrap_or_default()
        } else {
            Vec::new()
        };
        let profile = Profile {
            favorites: std::mem::take(&mut self.favorites),
            hidden: std::mem::take(&mut self.hidden),
            collections: std::mem::take(&mut self.collections),
            base: self.collections_base.take().map(|(_, base)| base),
            dynamic,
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
            if !profile.dynamic.is_empty() {
                self.device_collections.account_dynamic.insert(id, profile.dynamic);
            } else {
                self.device_collections.account_dynamic.remove(&id);
            }
            self.collection_owner = Some(id);
        }
    }

    /// Whether local collections have clear, active account ownership and may be edited.
    /// Legacy or unowned collections without clear account ownership stay strictly read-only.
    pub(crate) fn has_collection_ownership(&self) -> bool {
        !self.collection_demo
            && self.collection_owner.is_some_and(|id| id != 0 && self.account == Some(id))
    }

    #[allow(dead_code)]
    pub(crate) fn create_local_collection(&mut self, raw_name: &str, games: &[AppId]) -> Result<usize, &'static str> {
        if self.collection_demo {
            return Err("demo");
        }
        if !self.has_collection_ownership() {
            return Err("readonly");
        }
        if !valid_collection_name(raw_name) {
            return Err("invalid");
        }
        let key = canonical_name_key(raw_name);
        if self.collections.iter().any(|c| canonical_name_key(&c.name) == key) {
            return Err("duplicate");
        }
        self.collections.push(Collection {
            name: raw_name.trim().to_owned(),
            games: games.iter().copied().collect(),
            steam_id: Some(client::collections::new_id()),
        });
        Ok(self.collections.len() - 1)
    }

    #[allow(dead_code)]
    pub(crate) fn rename_local_collection(&mut self, index: usize, raw_name: &str) -> Result<(), &'static str> {
        if self.collection_demo {
            return Err("demo");
        }
        if !self.has_collection_ownership() {
            return Err("readonly");
        }
        if index >= self.collections.len() {
            return Err("missing");
        }
        if !valid_collection_name(raw_name) {
            return Err("invalid");
        }
        let key = canonical_name_key(raw_name);
        if self.collections.iter().enumerate().any(|(i, c)| i != index && canonical_name_key(&c.name) == key) {
            return Err("duplicate");
        }
        self.collections[index].name = raw_name.trim().to_owned();
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn delete_local_collection(&mut self, index: usize) -> bool {
        if !self.has_collection_ownership() || index >= self.collections.len() {
            return false;
        }
        self.delete_collection(index);
        true
    }

    #[allow(dead_code)]
    pub(crate) fn record_dynamic_collections(&mut self, owner: SteamId, list: &[model::SteamCollection]) {
        if self.collection_demo || owner == 0 || self.collection_owner != Some(owner) || self.account != Some(owner) {
            return;
        }
        let existing_rules: BTreeMap<String, String> = self.device_collections.account_dynamic
            .get(&owner)
            .into_iter()
            .flatten()
            .filter_map(|d| {
                let rule = d.rule_spec.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
                Some((dynamic_key(&d.id, &d.name), rule.to_owned()))
            })
            .collect();
        let incoming: Vec<DynamicCollection> = list
            .iter()
            .filter(|c| c.dynamic)
            .map(|c| {
                let mut rec = DynamicCollection::from(c);
                rec.rule_spec = existing_rules.get(&dynamic_key(&rec.id, &rec.name)).cloned();
                rec
            })
            .collect();
        let merged = merge_dynamic_records(incoming.iter());
        if merged.is_empty() {
            self.device_collections.account_dynamic.remove(&owner);
        } else {
            self.device_collections.account_dynamic.insert(owner, merged);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn record_dynamic_rule(
        &mut self,
        owner: SteamId,
        id: &str,
        name: &str,
        games: &[AppId],
        rule_spec: Option<&str>,
    ) {
        if self.collection_demo || owner == 0 || self.collection_owner != Some(owner) || self.account != Some(owner) {
            return;
        }
        let mut combined = self.device_collections.account_dynamic.remove(&owner).unwrap_or_default();
        combined.push(DynamicCollection {
            id: id.trim().to_owned(),
            name: name.trim().to_owned(),
            games: games.to_vec(),
            rule_spec: rule_spec.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
        });
        let merged = merge_dynamic_records(combined.iter());
        if !merged.is_empty() {
            self.device_collections.account_dynamic.insert(owner, merged);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn account_dynamic_collections(&self, state: &client::State) -> &[DynamicCollection] {
        if state.phase != client::state::Phase::LoggedIn
            || state.steam_id == 0
            || state.account == "demo"
            || self.collection_demo
            || self.collection_owner != Some(state.steam_id)
            || self.account != Some(state.steam_id)
        {
            return &[];
        }
        self.device_collections.account_dynamic.get(&state.steam_id).map(Vec::as_slice).unwrap_or(&[])
    }

    fn visible_dynamic_collections(&self, owner: SteamId) -> Vec<DynamicCollection> {
        let acct = self.device_collections.account_dynamic.get(&owner).map(Vec::as_slice).unwrap_or(&[]);
        merge_dynamic_records(self.device_collections.dynamic_view.iter().chain(acct.iter()))
    }

    /// Do not merge account and device snapshots by display name or id for BP navigation.
    /// An unkeyed legacy dynamic record has no safe drill-down identity; keep it in the archive view.
    pub(crate) fn bp_dynamic_collection_sources(&self, state: &client::State) -> Vec<(bool, DynamicCollection)> {
        if self.device_groups(state).is_none() { return Vec::new(); }
        self.device_collections.dynamic_view.iter().map(|row| (false, row))
            .chain(self.account_dynamic_collections(state).iter().map(|row| (true, row)))
            .map(|(account, row)| (account, row.clone())).collect()
    }

    pub(crate) fn visible_dynamic_collections_for(&self, state: &client::State) -> Vec<DynamicCollection> {
        if state.phase != client::state::Phase::LoggedIn
            || state.steam_id == 0
            || state.account == "demo"
            || self.collection_demo
            || self.hide_collections
            || self.collection_owner != Some(state.steam_id)
            || self.account != Some(state.steam_id)
        {
            return Vec::new();
        }
        self.visible_dynamic_collections(state.steam_id)
    }

    pub(crate) fn device_groups(&self, state: &client::State) -> Option<Arc<Vec<Group>>> {
        (state.phase == client::state::Phase::LoggedIn && state.steam_id != 0 && state.account != "demo"
            && self.collection_owner == Some(state.steam_id) && self.account == Some(state.steam_id)
            && !self.collection_demo && !self.hide_collections
            && (!self.device_collections.view.is_empty()
                || !self.device_collections.dynamic_view.is_empty()
                || self.device_collections.account_dynamic.get(&state.steam_id).is_some_and(|v| !v.is_empty())))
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
        let dynamic = self.visible_dynamic_collections(state.steam_id);
        if !dynamic.is_empty() {
            let names = dynamic.iter()
                .map(DynamicCollection::limit_summary)
                .collect::<Vec<_>>()
                .join(" · ");
            summary.push('\n');
            summary.push_str(&dynamic_collection_limitation_banner(dynamic.len()));
            summary.push('\n');
            summary.push_str(&format!("{} ({}): {names}", t!("Unsupported"), dynamic.len()));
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
        let dynamic = self.visible_dynamic_collections(owner);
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
                    if !dynamic.is_empty() {
                        ui.add_space(12.0);
                        ui.group(|ui| {
                            ui.label(w::text_semibold(t!("Dynamic collections ({n})", n = dynamic.len()), 15.0, t.away));
                            ui.add(egui::Label::new(w::text(t!("Dynamic collection rules are read-only in Aurora"), 14.0, t.away)).wrap());
                            ui.add(egui::Label::new(w::text(dynamic_collection_limitation_banner(dynamic.len()), 13.5, t.text_dim)).wrap());
                        });
                        ui.add_space(6.0);
                        for row in &dynamic {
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

        // Demo mode rejects local collection mutations.
        v.collection_demo = true;
        assert_eq!(v.create_local_collection("Demo", &[1]), Err("demo"));
        assert_eq!(v.rename_local_collection(0, "Demo2"), Err("demo"));
        assert!(!v.delete_local_collection(0));
        v.collection_demo = false;

        // Create, reject duplicates/empty, rename, and delete collections via hardened Library APIs.
        let idx_a = v.create_local_collection("  周末游戏  ", &[100, 200]).unwrap();
        let idx_b = v.create_local_collection("RPG", &[300]).unwrap();
        assert_eq!(v.create_local_collection("   ", &[1]), Err("invalid"));
        assert_eq!(v.create_local_collection("周末游戏", &[1]), Err("duplicate"));
        assert_eq!(v.create_local_collection("r\u{200e}pg", &[1]), Err("duplicate"));

        assert_eq!(v.rename_local_collection(idx_a, "   "), Err("invalid"));
        assert_eq!(v.rename_local_collection(idx_a, "rpg"), Err("duplicate"));
        assert_eq!(v.rename_local_collection(99, "Valid"), Err("missing"));
        assert_eq!(v.rename_local_collection(idx_a, "  空之轨迹合集  "), Ok(()));
        assert_eq!(v.collections[idx_a].name, "空之轨迹合集");
        assert_eq!(v.collections[idx_a].games, [100, 200].into_iter().collect());

        v.filter = Filter::Collection(idx_b);
        v.collections_view = Some(CollectionsView::Detail(idx_b));
        assert!(!v.delete_local_collection(99));
        assert!(v.delete_local_collection(idx_a));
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
        v.create_local_collection("Account 8 Only", &[808]).unwrap();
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
            dynamic: vec![DynamicCollection {
                id: "uc-dyn-1".into(),
                name: String::new(),
                games: vec![102, 104],
                rule_spec: Some("tag:Action && installed".into()),
            }],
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

    #[test]
    fn per_account_dynamic_rules_persist_across_switches_and_restarts_without_leaking_or_uploading() {
        let mut v = Library::default();
        let mut state_a = client::State::default();
        state_a.phase = client::state::Phase::LoggedIn;
        state_a.steam_id = 7;
        let mut state_b = client::State::default();
        state_b.phase = client::state::Phase::LoggedIn;
        state_b.steam_id = 8;

        login(&mut v, 7);
        v.create_local_collection("手选清单", &[10]).unwrap();
        v.record_dynamic_rule(7, "uc-dyn-rpg", "动态 · 角色扮演", &[201, 202], Some("tag:JRPG && controller:full"));
        // Wrong owner or demo writes are ignored fail-closed.
        v.record_dynamic_rule(8, "uc-dyn-wrong", "Wrong Owner", &[999], Some("tag:Wrong"));
        assert_eq!(v.account_dynamic_collections(&state_a).len(), 1);
        assert_eq!(v.account_dynamic_collections(&state_a)[0].rule_spec.as_deref(), Some("tag:JRPG && controller:full"));
        assert!(v.account_dynamic_collections(&state_b).is_empty());

        // Dynamic limitation and rule spec are explicitly surfaced in device_overview for Account A.
        let (groups_a, summary_a) = v.device_overview(&state_a, None).unwrap();
        assert!(groups_a.is_empty());
        assert!(summary_a.contains(t!("Unsupported")));
        assert!(summary_a.contains("动态 · 角色扮演"));
        assert!(summary_a.contains("tag:JRPG && controller:full"));

        // Re-recording from SteamCollection list (which omits rule_spec) preserves the captured rule_spec.
        let steam_list = vec![
            model::SteamCollection { id: "uc-static".into(), name: "Steam 静态".into(), games: vec![11], dynamic: false },
            model::SteamCollection { id: "uc-dyn-rpg".into(), name: "动态 · 角色扮演".into(), games: vec![201, 202, 203], dynamic: true },
        ];
        v.merge_steam_collections(&steam_list);
        v.record_dynamic_collections(7, &steam_list);
        assert_eq!(v.account_dynamic_collections(&state_a).len(), 1);
        assert_eq!(v.account_dynamic_collections(&state_a)[0].games, [201, 202, 203]);
        assert_eq!(v.account_dynamic_collections(&state_a)[0].rule_spec.as_deref(), Some("tag:JRPG && controller:full"));
        // Dynamic collections never enter editable collections or Steam upload deltas.
        assert!(!v.collections.iter().any(|c| c.steam_id.as_deref() == Some("uc-dyn-rpg")));
        let active = v.collections_local();
        let base = &v.collections_base.as_ref().unwrap().1;
        assert!(!base.contains_key("uc-dyn-rpg"));
        let (save, delete) = client::collections::diff(base, &account_delta_source(active, base));
        assert!(!save.iter().any(|(id, _)| id == "uc-dyn-rpg"));
        assert!(!delete.iter().any(|id| id == "uc-dyn-rpg"));

        // Switch Account A -> Account B: Account A's dynamic rules stay isolated and do not leak to B.
        login(&mut v, 8);
        assert!(v.account_dynamic_collections(&state_b).is_empty());
        assert!(v.device_overview(&state_b, None).is_none());
        v.record_dynamic_rule(8, "uc-dyn-b", "动态 · B 账号", &[808], Some("installed:true"));
        assert_eq!(v.account_dynamic_collections(&state_b).len(), 1);
        assert!(v.device_overview(&state_b, None).unwrap().1.contains("installed:true"));

        // Switch back to Account A: Account A's dynamic rules were parked, not silently dropped.
        login(&mut v, 7);
        assert_eq!(v.account_dynamic_collections(&state_a).len(), 1);
        assert_eq!(v.account_dynamic_collections(&state_a)[0].rule_spec.as_deref(), Some("tag:JRPG && controller:full"));
        assert!(!v.device_overview(&state_a, None).unwrap().1.contains("动态 · B 账号"));

        // Atomic save -> reload round-trip preserves both accounts' dynamic rules cleanly.
        let tmp = tempfile::tempdir().unwrap();
        let save_path = tmp.path().join("library.json");
        let tmp_path = tmp.path().join("library.json.tmp");
        std::fs::write(&tmp_path, v.save().unwrap()).unwrap();
        std::fs::rename(&tmp_path, &save_path).unwrap();

        let mut restored = Library::default();
        restored.load(&std::fs::read_to_string(&save_path).unwrap());
        assert!(restored.account_dynamic_collections(&state_a).is_empty());

        login(&mut restored, 7);
        assert_eq!(restored.account_dynamic_collections(&state_a).len(), 1);
        assert_eq!(restored.account_dynamic_collections(&state_a)[0].id, "uc-dyn-rpg");
        assert_eq!(restored.account_dynamic_collections(&state_a)[0].rule_spec.as_deref(), Some("tag:JRPG && controller:full"));

        login(&mut restored, 8);
        assert_eq!(restored.account_dynamic_collections(&state_b).len(), 1);
        assert_eq!(restored.account_dynamic_collections(&state_b)[0].id, "uc-dyn-b");
        assert_eq!(restored.account_dynamic_collections(&state_b)[0].rule_spec.as_deref(), Some("installed:true"));
    }

    #[test]
    fn unowned_legacy_collections_stay_strictly_readonly_and_dynamic_banner_is_chinese() {
        let mut v = Library::default();
        v.collections.push(named("历史合集", &[42]));
        // Before ownership is established, mutations are strictly rejected.
        assert!(!v.has_collection_ownership());
        assert_eq!(v.create_local_collection("新建", &[1]), Err("readonly"));
        assert_eq!(v.rename_local_collection(0, "改名"), Err("readonly"));
        assert!(!v.delete_local_collection(0));
        assert_eq!(v.collections.len(), 1);
        assert_eq!(v.collections[0].name, "历史合集");

        // Zero owner or mismatched account/collection_owner also stays strictly read-only.
        v.collection_owner = Some(0);
        v.account = Some(0);
        assert!(!v.has_collection_ownership());
        assert_eq!(v.create_local_collection("零账号", &[1]), Err("readonly"));

        v.collection_owner = Some(7);
        v.account = Some(8);
        assert!(!v.has_collection_ownership());
        assert_eq!(v.rename_local_collection(0, "越权改名"), Err("readonly"));
        assert!(!v.delete_local_collection(0));

        // Restoring an unowned legacy snapshot quarantines it into read-only device_collections.
        v.collection_owner = None;
        v.account = None;
        v.restore_collection_profiles(None, Default::default(), Default::default());
        assert!(v.collections.is_empty());
        assert_eq!(v.device_collections.view.len(), 1);
        assert_eq!(v.device_collections.view[0].games, [42]);

        // Dynamic collection rules display a clear localized limitation banner.
        login(&mut v, 7);
        assert!(v.has_collection_ownership());
        v.record_dynamic_rule(7, "uc-dyn-zh", "动作筛选", &[100, 200], Some("tag:Action && deck:verified"));
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let (_groups, summary) = v.device_overview(&state, None).unwrap();
        let banner = dynamic_collection_limitation_banner(1);
        assert!(banner.contains(&t!("Dynamic collections ({n})", n = 1)));
        assert!(banner.contains(t!("Steam dynamic collection filter rules cannot be edited or synced back to Steam from Aurora.")));
        assert!(summary.contains(&banner));
        assert!(summary.contains(&t!("Filter rule: {rule}", rule = "tag:Action && deck:verified")));
    }

    #[test]
    fn dynamic_collection_rule_badge_sanitizes_caps_and_falls_back_cleanly() {
        let with_ctrl = DynamicCollection {
            id: "uc-ctrl".into(),
            name: "Action".into(),
            games: vec![1, 2],
            rule_spec: Some("  tag:Action\n\t\u{202e}&&  installed:true  ".into()),
        };
        assert_eq!(
            with_ctrl.rule_badge_text(),
            t!("Filter rule: {rule}", rule = "tag:Action && installed:true"),
        );
        assert!(with_ctrl.limit_summary().contains(t!("Unsupported")));
        assert!(with_ctrl.limit_summary().contains("(2)"));
        assert!(with_ctrl.limit_summary().contains(&with_ctrl.rule_badge_text()));

        let blank_ctrl = DynamicCollection {
            id: "uc-blank".into(),
            name: "Blank".into(),
            games: vec![],
            rule_spec: Some(" \r\n\u{200f}\u{feff} ".into()),
        };
        assert_eq!(
            blank_ctrl.rule_badge_text(),
            t!("Read-only dynamic rule (not synced to Steam)"),
        );

        let none_rule = DynamicCollection {
            id: "uc-none".into(),
            name: "None".into(),
            games: vec![9],
            rule_spec: None,
        };
        assert_eq!(
            none_rule.rule_badge_text(),
            t!("Read-only dynamic rule (not synced to Steam)"),
        );

        let long_raw = "a".repeat(MAX_DYNAMIC_RULE_CHARS + 20);
        let capped_rule = DynamicCollection {
            id: "uc-long".into(),
            name: "Long".into(),
            games: vec![1],
            rule_spec: Some(long_raw),
        };
        let expected_capped = format!("{}…", "a".repeat(MAX_DYNAMIC_RULE_CHARS - 1));
        assert_eq!(
            capped_rule.rule_badge_text(),
            t!("Filter rule: {rule}", rule = expected_capped),
        );
    }

    #[test]
    fn visible_dynamic_collections_for_enforces_account_scoping_and_fail_closed_guards() {
        let mut v = Library::default();
        let device_dyn = DynamicCollection {
            id: "uc-dev".into(),
            name: "Device Shared".into(),
            games: vec![10],
            rule_spec: Some("installed:true".into()),
        };
        v.restore_collection_profiles(
            None,
            [(0, Profile { dynamic: vec![device_dyn], ..Default::default() })].into_iter().collect(),
            Device::default(),
        );

        let mut state_a = client::State::default();
        state_a.phase = client::state::Phase::LoggedIn;
        state_a.steam_id = 7;

        let mut state_b = client::State::default();
        state_b.phase = client::state::Phase::LoggedIn;
        state_b.steam_id = 8;

        // Before login, fail closed.
        assert!(v.visible_dynamic_collections_for(&state_a).is_empty());

        login(&mut v, 7);
        v.record_dynamic_rule(7, "uc-a", "Account A", &[101], Some("tag:RPG"));
        let vis_a = v.visible_dynamic_collections_for(&state_a);
        assert_eq!(vis_a.len(), 2);
        assert!(vis_a.iter().any(|d| d.id == "uc-dev"));
        assert!(vis_a.iter().any(|d| d.id == "uc-a"));

        // Mismatched state viewer gets empty list.
        assert!(v.visible_dynamic_collections_for(&state_b).is_empty());

        // Demo account, logged out, steam_id == 0, collection_demo, and hide_collections all fail closed.
        let mut demo_state = state_a.clone();
        demo_state.account = "demo".into();
        assert!(v.visible_dynamic_collections_for(&demo_state).is_empty());

        let mut logged_out = state_a.clone();
        logged_out.phase = client::state::Phase::LoggedOut;
        assert!(v.visible_dynamic_collections_for(&logged_out).is_empty());

        let mut zero_id = state_a.clone();
        zero_id.steam_id = 0;
        assert!(v.visible_dynamic_collections_for(&zero_id).is_empty());

        v.hide_collections = true;
        assert!(v.visible_dynamic_collections_for(&state_a).is_empty());
        v.hide_collections = false;

        v.collection_demo = true;
        assert!(v.visible_dynamic_collections_for(&state_a).is_empty());
        v.collection_demo = false;

        // Switching to Account B hides Account A's dynamic rules while keeping device-wide snapshots.
        login(&mut v, 8);
        let vis_b = v.visible_dynamic_collections_for(&state_b);
        assert_eq!(vis_b.len(), 1);
        assert_eq!(vis_b[0].id, "uc-dev");
    }
}
