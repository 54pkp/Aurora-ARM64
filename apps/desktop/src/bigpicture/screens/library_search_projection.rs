//! State for one native Search visit. Queries are not cached with provider rows.
//! The Store adapter must replace its old response slot on a fresh request.

pub(super) type AppId = u32;

/// Exact same-provider proof for the native Library cache. A revision alone
/// can repeat when an extension is replaced. An Arc keeps cache comparisons
/// and row matching on the very same hidden snapshot without changing it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryVisibility {
    pub(crate) owner: u64,
    pub(crate) revision: u64,
    pub(crate) hidden: std::sync::Arc<std::collections::BTreeSet<AppId>>,
}

impl LibraryVisibility {
    pub(crate) fn new(
        owner: u64, revision: u64, hidden: std::collections::BTreeSet<AppId>,
    ) -> Self {
        Self { owner, revision, hidden: std::sync::Arc::new(hidden) }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(super) enum Scope {
    #[default]
    All,
    Library,
    Store,
    Friends,
    Hidden,
}

impl Scope {
    #[cfg(test)]
    pub(super) const ALL: [Self; 4] = [Self::All, Self::Library, Self::Store, Self::Friends];

    pub(super) fn shows(self, source: Source) -> bool {
        matches!((self, source),
            (Self::All, Source::Library | Source::Store)
            | (Self::Library, Source::Library) | (Self::Store, Source::Store)
            | (Self::Hidden, Source::Hidden))
    }

    #[cfg(test)]
    pub(super) fn shoulder(self, lb: bool, rb: bool) -> Option<Self> {
        let delta = match (lb, rb) {
            (true, false) => Self::ALL.len() - 1,
            (false, true) => 1,
            _ => return None,
        };
        let at = Self::ALL.iter().position(|s| *s == self)?;
        Some(Self::ALL[(at + delta) % Self::ALL.len()])
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Source {
    Library,
    Store,
    Hidden,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct RowKey {
    pub(super) generation: u64,
    pub(super) source: Source,
    pub(super) app: AppId,
    // Independent Store attempt. Library identity survives a Store retry.
    attempt: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct StoreRetryKey {
    generation: u64,
    attempt: u64,
}

/// A SteamID is not an AppID. Bind it to the logged-in owner and exact visit
/// generation before using it as either an interaction ID or a Back target.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct FriendKey {
    owner: u64,
    generation: u64,
    pub(super) steam_id: u64,
}

/// A real non-Steam Library key is not a Steam AppID or a row position.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct ShortcutKey {
    pub(super) owner: u64,
    pub(super) key: egui::Id,
    generation: u64,
}

/// Native result identity, not a geometry/index guess. A friend's prior slot
/// is only a reveal/fallback hint; it is never used to address an action.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum FocusAnchor {
    Row(RowKey),
    Shortcut(ShortcutKey),
    Friend { key: FriendKey, slot: usize },
    Retry(StoreRetryKey),
    StoreMore(StoreRetryKey),
    StoreContinue(StoreRetryKey),
}

/// A keyboard-return hint is not an interaction key. It cannot activate a
/// row or carry a Store response/attempt across an edit. Resolve it against
/// the new, already filtered grid, or leave focus on the selected category.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EditorResult {
    App(Source, AppId),
    Shortcut(egui::Id),
    Friend(u64),
}

impl FocusAnchor {
    fn editor_result(self) -> Option<EditorResult> {
        match self {
            Self::Row(key) => Some(EditorResult::App(key.source, key.app)),
            Self::Shortcut(key) => Some(EditorResult::Shortcut(key.key)),
            Self::Friend { key, .. } => Some(EditorResult::Friend(key.steam_id)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Owner {
    pub(super) account: u64,
    pub(super) language: &'static str,
    pub(super) country: Option<String>,
    pub(super) online: bool,
    pub(super) demo: bool,
    pub(super) store_allowed: bool,
}

impl Owner {
    pub(super) fn can_read_store(&self) -> bool {
        self.account != 0 && self.online && self.store_allowed && !self.demo
    }

    pub(super) fn current_offline(&self) -> bool {
        self.account != 0 && !self.demo && !self.online
    }

    // Connectivity, Store restriction and the first known country change
    // response authority, not the user's chosen category. A relogin is
    // retired by sync_session. Losing or replacing a known country is still
    // a different view, as is changing the account, demo mode or language.
    fn keeps_category_for(&self, next: &Self) -> bool {
        self.account == next.account
            && self.demo == next.demo
            && self.language == next.language
            && (self.country == next.country || self.country.is_none())
    }
}

#[derive(Clone, Default)]
pub(super) struct Visit {
    owner: Option<Owner>,
    // A same-account relogin can occur while Search is below a subpage.
    // The owner/locale value alone cannot distinguish those two sessions.
    session: Option<(u64,u64)>,
    query: String,
    edit_epoch: u64,
    arrival: Option<u64>,
    generation: u64,
    store_issued: bool,
    store_failed: bool,
    store_attempt: u64,
    focus_anchor: Option<FocusAnchor>,
    library_count: Option<usize>,
    store_count: Option<usize>,
    store_full_entry: bool,
    store_provider_generation: Option<u64>,
    store_next: Option<crate::builtin::store::NativeSearchNext>,
    hidden_matches: std::collections::BTreeSet<AppId>,
    pub(super) scope: Scope,
}

impl Visit {
    /// Bind the actual client and UI login generations before syncing the
    /// query. A new session retires the owner immediately; sync() then clears
    /// its generation, counts, category, response slot and focus together.
    pub(super) fn sync_session(&mut self, session: (u64,u64)) -> bool {
        if self.session == Some(session) {
            return false;
        }
        let changed = self.session.is_some() || self.owner.is_some();
        self.session = Some(session);
        if changed {
            self.owner = None;
            self.retire_store_slot();
            self.focus_anchor = None;
            self.library_count = None;
            self.hidden_matches.clear();
        }
        changed
    }

    pub(super) fn session_current(&self, session: (u64,u64)) -> bool {
        self.session == Some(session)
    }

    pub(super) fn account_changed(&self,owner:&Owner)->bool{
        self.owner.as_ref().is_some_and(|prior|prior.account!=owner.account || prior.demo!=owner.demo)
    }
    /// Returns (invalidated rows, same-view Back). A re-open is not a Back,
    /// even if the retained Search field happens to contain identical text.
    pub(super) fn sync(
        &mut self, owner: Owner, query: &str, edit_epoch: u64, arrival: u64, back: bool,
    ) -> (bool, bool) {
        let arrival_changed = self.arrival != Some(arrival);
        let owner_changed = self.owner.as_ref() != Some(&owner);
        let changed = owner_changed || self.query != query || self.edit_epoch != edit_epoch
            || (arrival_changed && !back);
        let category_owner_changed = self.owner.as_ref().is_none_or(|prior|
            !prior.keeps_category_for(&owner));
        if category_owner_changed || (arrival_changed && !back) {
            self.scope = Scope::All;
        }
        self.owner = Some(owner);
        self.arrival = Some(arrival);
        if changed {
            self.generation = self.generation.wrapping_add(1);
            self.store_issued = false;
            self.store_failed = false;
            self.store_attempt = 0;
            self.focus_anchor = None;
            self.library_count = None;
            self.store_count = None;
            self.store_full_entry = false;
            self.store_provider_generation = None;
            self.store_next = None;
            self.hidden_matches.clear();
            self.query.clear();
            self.query.push_str(query);
            self.edit_epoch = edit_epoch;
        }
        (changed, arrival_changed && back && !changed)
    }

    /// Only Store authority changed. The same Search visit, edited text
    /// and local identity remain eligible for fresh paint-level focus proof.
    pub(super) fn only_store_authority_changed(
        &self, owner: &Owner, query: &str, edit_epoch: u64, arrival: u64,
    ) -> bool {
        self.arrival == Some(arrival) && self.store_authority_changed(owner, query, edit_epoch)
    }

    /// Carry a paint-only non-Store focus target across a Store authority change.
    /// The old input key and all Store projection state still retire in sync;
    /// only the current grid can attest that the re-keyed row still exists.
    #[cfg(test)]
    pub(super) fn sync_with_local_focus(
        &mut self,
        owner: Owner,
        query: &str,
        edit_epoch: u64,
        arrival: u64,
        back: bool,
        focused: Option<FocusAnchor>,
    ) -> (bool, bool, Option<FocusAnchor>) {
        self.sync_local(owner, query, edit_epoch, arrival, back, focused, false)
    }

    // Only the native Search opener can attest to a direct detail round-trip.
    // The ordinary sync API deliberately rejects a changed arrival, even
    // when its caller passes back=true and the old row still exists.
    pub(super) fn store_authority_changed(&self, owner: &Owner, query: &str, edit_epoch: u64) -> bool {
        self.query == query && self.edit_epoch == edit_epoch
            && self.owner.as_ref().is_some_and(|old| old != owner && old.keeps_category_for(owner))
    }

    pub(super) fn sync_local(
        &mut self, owner: Owner, query: &str, edit_epoch: u64, arrival: u64,
        back: bool, focused: Option<FocusAnchor>, direct_detail_back: bool,
    ) -> (bool, bool, Option<FocusAnchor>) {
        let detail_back = back && direct_detail_back &&
            self.store_authority_changed(&owner, query, edit_epoch);
        let local = focused.filter(|&anchor| {
            self.focus_anchor == Some(anchor)
                && self.anchor_current(anchor)
                && (detail_back || self.only_store_authority_changed(&owner, query, edit_epoch, arrival))
                && (matches!(
                    anchor,
                    FocusAnchor::Row(RowKey { source: Source::Library, .. })
                        | FocusAnchor::Shortcut(_)
                        | FocusAnchor::Friend { .. }
                ) || (detail_back
                    && matches!(anchor, FocusAnchor::Row(RowKey { source: Source::Hidden, .. }))))
        });
        let (changed, returned) = self.sync(owner, query, edit_epoch, arrival, back);
        let local = local.and_then(|anchor| match anchor {
            FocusAnchor::Row(key) => Some(FocusAnchor::Row(self.key(key.source, key.app))),
            FocusAnchor::Shortcut(key) => self.shortcut_key(key.key).map(FocusAnchor::Shortcut),
            FocusAnchor::Friend { key, slot } => self.friend_key(key.steam_id)
                .map(|key| FocusAnchor::Friend { key, slot }),
            _ => None,
        });
        (changed, returned || detail_back, local)
    }

    pub(super) fn fresh_store_slot(&self) -> bool {
        !self.store_issued
    }

    /// Submit only the text bound to this visit, not residual text left by
    /// the previous debounce, an IME edge, a cleared query or another login.
    /// The first admitted read always replaces the provider slot, even if
    /// its prior request had the same string (A → B → A).
    pub(super) fn store_poll(
        &self, owner: &Owner, session: (u64, u64), query: &str,
        edit_epoch: u64, submitted: &str, editor_fenced: bool,
    ) -> Option<bool> {
        (!editor_fenced && owner.can_read_store() && self.session_current(session)
            && self.owner.as_ref() == Some(owner) && self.edit_epoch == edit_epoch
            && !query.is_empty() && self.query == query && submitted == query)
            .then(|| self.fresh_store_slot())
    }

    pub(super) fn store_polled(&mut self) {
        self.store_issued = true;
    }

    /// Accept only the current polled error as a retry basis. A missing
    /// provider retires its prior attempt so a reinstalled extension cannot
    /// resume an old response or accept its stale error button.
    pub(super) fn observe_store<T>(&mut self, polled: bool, result: &Projection<T>) {
        if matches!(result, Projection::Unavailable) && self.store_issued {
            self.retire_store_slot();
        } else if polled {
            self.store_polled();
        }
        self.store_failed = polled && matches!(result, Projection::Error(_));
    }

    /// Observe the complete provider update before measuring the current pill.
    /// Keep the change witness atomic so retirement/retry invalidates the old
    /// count and can request another paint if the provider advances.
    pub(super) fn update_store_response<T>(&mut self, polled: bool, result: &Projection<T>,
        count: Option<usize>) -> bool {
        let before = (self.store_count, self.store_retry_key(), self.store_more_key());
        self.observe_store(polled, result);
        self.set_source_count(Source::Store, count);
        before != (self.store_count, self.store_retry_key(), self.store_more_key())
    }

    pub(super) fn store_retry_key(&self) -> Option<StoreRetryKey> {
        (self.store_issued && self.store_failed && self.scope.shows(Source::Store))
            .then_some(StoreRetryKey { generation: self.generation, attempt: self.store_attempt })
    }

    // The overflow action belongs to the response, not to a particular app.
    pub(super) fn store_more_key(&self) -> Option<StoreRetryKey> {
        (self.store_issued && !self.store_failed && !self.query.trim().is_empty()
            && self.scope.shows(Source::Store)
            && (self.store_full_entry || self.store_count.is_some_and(|n| n >= 19))
            && self.owner.as_ref().is_some_and(Owner::can_read_store))
            .then_some(StoreRetryKey { generation: self.generation, attempt: self.store_attempt })
    }

    pub(super) fn more_current(&self, key: StoreRetryKey, owner: &Owner, query: &str, epoch: u64) -> bool {
        self.store_more_key() == Some(key) && self.owner.as_ref() == Some(owner)
            && self.query == query && self.edit_epoch == epoch
    }

    /// The native next action and independent explicit Store entry are
    /// supplied only by a currently polled, genuine suggestion response.
    pub(super) fn set_native_store_actions(&mut self, full_entry: bool,
        next: Option<crate::builtin::store::NativeSearchNext>, provider: Option<u64>) -> bool
    {
        let before = (self.store_full_entry,self.store_next,self.store_provider_generation);
        if let Some(provider) = provider {
            if self.store_provider_generation.is_some_and(|prior| prior != provider) {
                // A new backend base (e.g. platform/descriptor change) can
                // share the same text but not any old Store input identity.
                self.store_attempt = self.store_attempt.wrapping_add(1);
            }
            self.store_provider_generation = Some(provider);
        }
        self.store_full_entry = full_entry;
        self.store_next = if full_entry { next } else { None };
        before != (self.store_full_entry,self.store_next,self.store_provider_generation)
    }

    pub(super) fn store_continue(&self) -> Option<(StoreRetryKey, crate::builtin::store::NativeSearchNext)> {
        let key = self.store_more_key()?;
        Some((key, self.store_next?))
    }

    pub(super) fn continue_current(&self, key: StoreRetryKey, ticket: crate::builtin::store::NativeSearchNext,
        owner: &Owner, query: &str, epoch: u64) -> bool
    {
        self.store_continue() == Some((key,ticket)) && self.more_current(key,owner,query,epoch)
    }

    pub(super) fn refresh_native_store(&mut self) {
        self.retire_store_slot();
        self.clear_focus();
    }

    pub(super) fn cancel_native_store_next(&mut self) {
        self.store_next = None;
    }

    fn retire_store_slot(&mut self) {
        self.store_issued = false;
        self.store_failed = false;
        self.store_count = None;
        self.store_full_entry = false;
        self.store_provider_generation = None;
        self.store_next = None;
        self.store_attempt = self.store_attempt.wrapping_add(1);
    }

    pub(super) fn set_source_count(&mut self, source: Source, count: Option<usize>) -> bool {
        let slot = match source {
            Source::Library => &mut self.library_count,
            Source::Store => &mut self.store_count,
            // Hidden identity/count is supplied atomically by its current row set.
            Source::Hidden => return false,
        };
        if *slot != count {
            *slot = count;
            true
        } else {
            false
        }
    }

    /// Only exact current-query hidden IDs may be actionable. Removing a
    /// hidden match invalidates that row before a new frame's input is handled.
    pub(super) fn set_hidden_matches(&mut self, ids: impl IntoIterator<Item = AppId>) {
        self.hidden_matches = if self.query.trim().is_empty() {
            Default::default()
        } else {
            ids.into_iter().filter(|id| *id != 0).collect()
        };
    }

    pub(super) fn pill_count(&self, scope: Scope) -> Option<usize> {
        if self.query.is_empty() {
            return None;
        }
        match scope {
            Scope::Library => self.library_count,
            Scope::Store => self.store_count,
            Scope::All => match (self.library_count, self.store_count) {
                (Some(a), Some(b)) => Some(a.saturating_add(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            },
            Scope::Friends => None,
            Scope::Hidden => Some(self.hidden_matches.len()),
        }
    }

    /// One explicit retry of the exact submitted query on a live, eligible
    /// provider. Only the next normal read gets a fresh slot; no read here.
    pub(super) fn retry_store(
        &mut self, key: StoreRetryKey, owner: &Owner, query: &str,
        edit_epoch: u64, submitted: bool,
    ) -> bool {
        if self.store_retry_key() != Some(key) || !submitted || !owner.can_read_store()
            || query.is_empty() || self.owner.as_ref() != Some(owner)
            || self.query != query || self.edit_epoch != edit_epoch
        {
            return false;
        }
        self.retire_store_slot();
        true
    }

    pub(super) fn key(&self, source: Source, app: AppId) -> RowKey {
        RowKey { generation: self.generation, source, app,
            attempt: if source == Source::Store { self.store_attempt } else { 0 } }
    }

    pub(super) fn shortcut_key(&self, key: egui::Id) -> Option<ShortcutKey> {
        let owner = self.owner.as_ref()?;
        (owner.account != 0 && !owner.demo && self.scope.shows(Source::Library))
            .then_some(ShortcutKey { owner: owner.account, key, generation: self.generation })
    }

    pub(super) fn shortcut_current(
        &self, key: ShortcutKey, owner: &Owner, query: &str, edit_epoch: u64,
    ) -> bool {
        self.shortcut_key(key.key) == Some(key)
            && self.owner.as_ref() == Some(owner) && self.query == query
            && self.edit_epoch == edit_epoch
    }

    pub(super) fn friend_key(&self, steam_id: u64) -> Option<FriendKey> {
        let owner = self.owner.as_ref()?;
        (owner.account != 0 && !owner.demo && steam_id != 0
            && matches!(self.scope, Scope::All | Scope::Friends))
            .then_some(FriendKey { owner: owner.account, generation: self.generation, steam_id })
    }

    pub(super) fn friend_current(
        &self, key: FriendKey, owner: &Owner, query: &str, edit_epoch: u64,
    ) -> bool {
        self.friend_key(key.steam_id) == Some(key)
            && self.owner.as_ref() == Some(owner) && self.query == query
            && self.edit_epoch == edit_epoch
    }

    /// Resolve in the current unified grid, including any non-friend cards
    /// before or between friends. Prefer identity even after crossing rows;
    /// only a disappeared friend permits a geometry-based *focus* fallback.
    pub(super) fn restore_friend_focus(
        &self, prior: FocusAnchor, friends: impl IntoIterator<Item = (usize, u64)>,
        columns: usize,
    ) -> Option<FocusAnchor> {
        let FocusAnchor::Friend { key, slot } = prior else { return None };
        if !self.anchor_current(prior) || columns == 0 {
            return None;
        }
        let mut nearest = None;
        for (candidate_slot, id) in friends {
            let Some(candidate) = self.friend_key(id) else { continue };
            let anchor = FocusAnchor::Friend { key: candidate, slot: candidate_slot };
            if candidate == key {
                return Some(anchor);
            }
            let rows = (candidate_slot / columns).abs_diff(slot / columns);
            let cols = (candidate_slot % columns).abs_diff(slot % columns);
            let distance = (rows.saturating_add(cols), candidate_slot.abs_diff(slot), candidate_slot);
            if nearest.is_none_or(|(best, _)| distance < best) {
                nearest = Some((distance, anchor));
            }
        }
        nearest.map(|(_, anchor)| anchor)
    }

    pub(super) fn focus_anchor(&self) -> Option<FocusAnchor> {
        self.focus_anchor
    }

    pub(super) fn same_editor_visit(&self, owner: &Owner, arrival: u64) -> bool {
        self.arrival == Some(arrival) && self.owner.as_ref() == Some(owner)
    }

    /// Local OSK focus may survive only the link bit changing. A Store
    /// permission, language, country, account, visit or edit change is not
    /// this transition. A relogin has already retired the owner in sync_session.
    pub(super) fn editor_link_changed(&self, next: &Owner, arrival: u64) -> bool {
        self.arrival == Some(arrival) && self.owner.as_ref().is_some_and(|old|
            old.account != 0 && !old.demo && old.online != next.online
            && old.account == next.account && old.language == next.language
            && old.country == next.country && old.demo == next.demo
            && old.store_allowed == next.store_allowed)
    }

    pub(super) fn editor_edit_is(&self, query: &str, epoch: u64) -> bool {
        self.query == query && self.edit_epoch == epoch
    }

    /// A blank field after a typed query is a reset, not an editor return
    /// that may carry the prior query's selected result into the idle grid.
    pub(super) fn clears_typed_query(&self, next: &str) -> bool {
        !self.query.is_empty() && next.is_empty()
    }

    pub(super) fn editor_result(&self) -> Option<EditorResult> {
        self.focus_anchor
            .filter(|anchor| self.anchor_current(*anchor))
            .and_then(FocusAnchor::editor_result)
    }

    pub(super) fn resolve_editor_result(
        &self, result: EditorResult, grid: impl IntoIterator<Item = FocusAnchor>,
    ) -> Option<FocusAnchor> {
        grid.into_iter().find(|&anchor|
            anchor.editor_result() == Some(result) && self.anchor_current(anchor))
    }

    pub(super) fn clear_focus(&mut self) {
        self.focus_anchor = None;
    }

    fn anchor_current(&self, anchor: FocusAnchor) -> bool {
        match anchor {
            FocusAnchor::Row(key) => self.owner.as_ref().is_some_and(|owner|
                self.current(key, owner, &self.query, self.edit_epoch)),
            FocusAnchor::Shortcut(key) => self.shortcut_key(key.key) == Some(key),
            FocusAnchor::Friend { key, .. } => self.friend_key(key.steam_id) == Some(key),
            FocusAnchor::Retry(key) => self.store_retry_key() == Some(key),
            FocusAnchor::StoreMore(key) => self.store_more_key() == Some(key),
            FocusAnchor::StoreContinue(key) => self.store_continue().is_some_and(|(current,_)| current == key),
        }
    }

    pub(super) fn remember_focus(&mut self, anchor: FocusAnchor) {
        if self.anchor_current(anchor) {
            self.focus_anchor = Some(anchor);
        }
    }

    /// actual must come from the current registered, genuine result rows.
    /// No geometry-based AppID substitution or cross-source fallback. The
    /// renderer may first resolve a still-selected Friend anchor against its
    /// current friend rows. Return only a non-result scope anchor here.
    pub(super) fn reconcile_focus(
        &mut self, actual: Option<FocusAnchor>, old_still_focused: bool,
    ) -> Option<Scope> {
        if let Some(anchor) = actual.filter(|anchor| self.anchor_current(*anchor)) {
            self.focus_anchor = Some(anchor);
            None
        } else {
            let retired = self.focus_anchor.take().is_some();
            (retired && old_still_focused).then_some(self.scope)
        }
    }

    /// Check again immediately before opening a native destination, not just
    /// when the tile was painted or when its previous-frame focus was stored.
    pub(super) fn current(
        &self, key: RowKey, owner: &Owner, query: &str, edit_epoch: u64,
    ) -> bool {
        let eligible = match key.source {
            Source::Library => owner.account != 0 || owner.demo,
            Source::Store => owner.can_read_store(),
            Source::Hidden => owner.account != 0 && !owner.demo
                && !query.trim().is_empty() && self.hidden_matches.contains(&key.app),
        };
        let query_eligible = !query.is_empty()
            || (key.source == Source::Library && owner.account != 0 && !owner.demo
                && self.library_count.is_some_and(|count| count > 0));
        eligible && query_eligible && key.app != 0 && key.generation == self.generation
            && key.attempt == self.key(key.source, key.app).attempt
            && self.scope.shows(key.source)
            && self.owner.as_ref() == Some(owner) && self.query == query
            && self.edit_epoch == edit_epoch
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PartialStatus {
    Loading,
    Offline,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Projection<T> {
    Unavailable,
    // A short query must be explicitly submitted. No provider request or
    // automatic debounce is pending yet.
    AwaitingSubmit,
    Loading,
    Error(String),
    Empty,
    // Confirmed rows are independently actionable; the source as a whole
    // is not complete while catalog or visibility data remains pending.
    Partial(T, PartialStatus),
    Ready(T),
}

/// State of a single requested source; cached/partial rows never certify empty.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllSourceState { Empty, Matches, Loading, Failed, Unknown }

impl AllSourceState {
    pub(super) fn from_projection<T>(source: &Projection<T>) -> Self {
        match source {
            Projection::Empty => Self::Empty,
            Projection::Ready(_) => Self::Matches,
            Projection::Loading | Projection::Partial(_, PartialStatus::Loading) => Self::Loading,
            Projection::Error(_) => Self::Failed,
            Projection::Unavailable | Projection::AwaitingSubmit
                | Projection::Partial(_, PartialStatus::Offline) => Self::Unknown,
        }
    }
}

pub(super) fn all_sources_state(sources: [AllSourceState; 3]) -> AllSourceState {
    use AllSourceState::*;
    if sources.contains(&Failed) { Failed }
    else if sources.contains(&Unknown) { Unknown }
    else if sources.contains(&Loading) { Loading }
    else if sources.iter().all(|s| *s == Empty) { Empty }
    else { Matches }
}

impl<T> Projection<T> {
    pub(super) fn partial_status(&self) -> Option<PartialStatus> {
        match self {
            Self::Partial(_, status) => Some(*status),
            _ => None,
        }
    }
}

/// Catalog availability comes from the existing state.apps snapshot. A
/// validated same-owner hidden provider is required before even a local read.
/// An absent owned catalog does not erase existing installed matches.
pub(super) fn library_projection<T>(
    visibility_ready: bool, catalog_complete: bool, online: bool,
    read_rows: impl FnOnce() -> Option<T>, is_empty: impl FnOnce(&T) -> bool,
) -> Projection<T> {
    if !visibility_ready {
        return Projection::Unavailable;
    }
    let Some(rows) = read_rows() else {
        // A failed or retired visibility read is not a zero-hit result.
        return Projection::Unavailable;
    };
    if is_empty(&rows) {
        if catalog_complete {
            Projection::Empty
        } else if online {
            Projection::Loading
        } else {
            Projection::Unavailable
        }
    } else if catalog_complete {
        Projection::Ready(rows)
    } else {
        Projection::Partial(rows, if online { PartialStatus::Loading } else { PartialStatus::Offline })
    }
}

/// The provider must be present even while debounce is waiting. Returning
/// false is not a dispatched read, so the next exact query still gets a
/// fresh Store response slot.
pub(super) fn store_source<T>(
    eligible: bool, with_provider: impl FnOnce() -> Option<(bool, Projection<T>)>,
) -> (bool, Projection<T>) {
    if eligible {
        with_provider().unwrap_or((false, Projection::Unavailable))
    } else {
        (false, Projection::Unavailable)
    }
}

/// Only a fully classified, current provider result may become a hit. A
/// pending classification is not an empty result, and a denied one is never
/// shown as an interactive placeholder.
pub(super) fn confirmed_rows<T>(
    rows: Vec<T>, mut visible: impl FnMut(&T) -> Option<bool>,
) -> Projection<Vec<T>> {
    let mut pending = false;
    let items: Vec<_> = rows.into_iter().filter(|item| match visible(item) {
        Some(visible) => visible,
        None => {
            pending = true;
            false
        }
    }).collect();
    if items.is_empty() {
        if pending { Projection::Loading } else { Projection::Empty }
    } else if pending {
        Projection::Partial(items, PartialStatus::Loading)
    } else {
        Projection::Ready(items)
    }
}


/// Preserve the provider's ranked order. Neither a repeated AppID nor an
/// unknown visibility classification may introduce a new selectable result.
pub(super) fn store_projection<T>(
    response: Option<Result<Vec<T>, String>>,
    mut app_id: impl FnMut(&T) -> AppId,
    mut shown: impl FnMut(AppId) -> Option<bool>,
) -> Projection<Vec<T>> {
    match response {
        None => Projection::Loading,
        Some(Err(error)) => Projection::Error(error),
        Some(Ok(items)) => {
            let mut seen = std::collections::HashSet::new();
            confirmed_rows(items, |item| {
                let id = app_id(item);
                if id == 0 || !seen.insert(id) {
                    Some(false)
                } else {
                    shown(id)
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(account: u64, language: &'static str) -> Owner {
        Owner { account, language, country: Some("us".into()), online: true,
            demo: false, store_allowed: true }
    }

    #[test]
    fn w52_editor_result_is_one_identity_in_the_current_filtered_grid() {
        let mut visit = Visit::default();
        let who = owner(42, "english");
        visit.sync_session((7, 8));
        visit.sync(who.clone(), "first", 1, 10, false);
        let old = FocusAnchor::Row(visit.key(Source::Store, 42));
        visit.remember_focus(old);
        let hint = visit.editor_result().unwrap();

        assert!(visit.same_editor_visit(&who, 10));
        visit.sync(who.clone(), "second", 2, 10, false);
        assert!(visit.same_editor_visit(&who, 10));
        assert!(visit.store_poll(&who, (7, 8), "second", 2, "first", false).is_none());
        assert_eq!(visit.store_poll(&who, (7, 8), "second", 2, "second", false), Some(true));
        assert_eq!(visit.resolve_editor_result(hint, []), None);
        let library = FocusAnchor::Row(visit.key(Source::Library, 42));
        let nearby = FocusAnchor::Row(visit.key(Source::Store, 43));
        let current = FocusAnchor::Row(visit.key(Source::Store, 42));
        // Same AppID in another source, old provider key, and prior slot
        // occupant must not substitute for the current same-source card.
        assert_eq!(visit.resolve_editor_result(hint, [library, old, nearby]), None);
        assert_eq!(visit.resolve_editor_result(hint, [library, old, nearby, current]), Some(current));
        visit.scope = Scope::Library;
        assert_eq!(visit.resolve_editor_result(hint, [current]), None);
        assert!(!visit.same_editor_visit(&who, 11));
        assert!(!visit.same_editor_visit(&owner(43, "english"), 10));
        assert!(visit.sync_session((7, 9)));
        assert!(!visit.same_editor_visit(&who, 10));
    }

    #[test]
    fn w52_shortcut_action_identity_is_isolated_from_app_ids_and_old_visits() {
        let mut v = Visit::default();
        let who = owner(42, "english");
        let key = egui::Id::new(17);
        assert!(v.shortcut_key(key).is_none());
        v.sync_session((11, 12));
        v.sync(who.clone(), "xh", 1, 2, false);
        let original = v.shortcut_key(key).unwrap();
        let anchor = FocusAnchor::Shortcut(original);
        assert_ne!(anchor, FocusAnchor::Row(v.key(Source::Library, 17)));
        assert!(v.shortcut_current(original, &who, "xh", 1));
        assert!(!v.shortcut_current(original, &who, "xh", 2));
        v.remember_focus(anchor);
        assert_eq!(v.focus_anchor(), Some(anchor));
        assert_eq!(v.sync(who.clone(), "xh", 1, 3, true), (false, true));
        assert_eq!(v.focus_anchor(), Some(anchor));
        v.scope = Scope::Store;
        assert!(!v.shortcut_current(original, &who, "xh", 1));
        v.scope = Scope::Library;
        v.sync_session((11, 13));
        v.sync(who.clone(), "xh", 1, 3, false);
        assert!(!v.shortcut_current(original, &who, "xh", 1));
        let current = v.shortcut_key(key).unwrap();
        assert!(!v.shortcut_current(current, &owner(43, "english"), "xh", 1));
        v.sync(who.clone(), "other", 2, 3, false);
        assert!(!v.shortcut_current(current, &who, "other", 2));
    }

    #[test]
    fn w19_friend_search_actions_require_current_owner_query_scope_and_full_id() {
        let logged = owner(42, "english");
        let id = 0x1_0000_0077_u64;
        let mut visit = Visit::default();
        visit.sync(logged.clone(), "a", 1, 1, false);
        let initial = visit.friend_key(id).unwrap();
        let namesake = visit.friend_key(0x2_0000_0077).unwrap();
        assert_ne!(initial, namesake); // equal low 32 bits are not equal SteamIDs
        assert!(visit.friend_current(initial, &logged, "a", 1));
        assert!(!visit.friend_current(initial, &owner(43, "english"), "a", 1));
        assert!(visit.friend_key(0).is_none());
        visit.scope = Scope::Library;
        assert!(!visit.friend_current(initial, &logged, "a", 1));
        visit.scope = Scope::Friends;
        assert!(visit.friend_current(initial, &logged, "a", 1));
        visit.sync(logged.clone(), "b", 2, 1, false);
        visit.sync(logged.clone(), "a", 3, 1, false);
        assert!(!visit.friend_current(initial, &logged, "a", 3));
        assert!(visit.friend_current(visit.friend_key(id).unwrap(), &logged, "a", 3));
    }

    #[test]
    fn w52_store_continuation_ticket_is_retired_by_provider_edit_owner_and_refresh() {
        use crate::builtin::store::{NativeSearchNext,NativeSearchNextKind as Kind};
        let a=owner(7,"english");
        let mut visit=Visit::default();
        visit.sync(a.clone(),"query",2,1,false);
        visit.store_polled();
        let first=NativeSearchNext::fixture(3,0,38,Kind::Load);
        visit.set_native_store_actions(true,Some(first),Some(3));
        let (key, _)=visit.store_continue().unwrap();
        let row=visit.key(Source::Store,42);
        assert!(visit.continue_current(key,first,&a,"query",2));
        let changed=NativeSearchNext::fixture(3,1,38,Kind::Retry);
        visit.set_native_store_actions(true,Some(changed),Some(3));
        assert!(!visit.continue_current(key,first,&a,"query",2));
        assert!(visit.continue_current(key,changed,&a,"query",2));
        // Another platform/descriptor provider with the same text retires
        // both the previous action ID and old same-AppID result input.
        let new=NativeSearchNext::fixture(4,0,38,Kind::Load);
        visit.set_native_store_actions(true,Some(new),Some(4));
        let (new_key,_)=visit.store_continue().unwrap();
        assert_ne!(key,new_key);
        assert!(!visit.current(row,&a,"query",2));
        assert!(!visit.continue_current(key,new,&a,"query",2));
        visit.refresh_native_store();
        assert!(visit.store_continue().is_none() && visit.store_more_key().is_none());
        visit.sync(a.clone(),"other",3,1,false);
        visit.sync(a.clone(),"query",4,1,false);
        assert!(!visit.continue_current(new_key,new,&a,"query",4));
        visit.sync(owner(8,"english"),"query",4,1,false);
        assert!(!visit.continue_current(new_key,new,&a,"query",4));
    }

    #[test]
    fn w51_retracted_store_provider_invalidates_the_already_painted_pill() {
        let mut visit = Visit::default();
        let who = owner(7, "english");
        visit.sync(who.clone(), "雪", 1, 1, false);
        assert!(visit.update_store_response(true, &Projection::Ready(()), Some(54)));
        let old = visit.store_more_key().unwrap();
        assert_eq!(visit.pill_count(Scope::Store), Some(54));
        assert!(!visit.update_store_response(true, &Projection::Ready(()), Some(54)));
        assert!(visit.update_store_response(false, &Projection::<()>::Unavailable, None));
        assert_eq!(visit.pill_count(Scope::Store), None);
        assert!(visit.fresh_store_slot());
        assert!(visit.store_more_key().is_none());
        assert!(!visit.more_current(old, &who, "雪", 1));
        assert!(!visit.update_store_response(false, &Projection::<()>::Unavailable, None));
        assert!(visit.update_store_response(true, &Projection::Ready(()), Some(54)));
        assert_ne!(visit.store_more_key(), Some(old));
    }

    #[test]
    fn query_a_b_a_retires_the_first_store_slot_even_without_a_b_request() {
        let mut view = Visit::default();
        view.sync(owner(7, "english"), "a", 1, 1, false);
        assert!(view.fresh_store_slot());
        view.store_polled();
        let old = view.key(Source::Store, 42);
        view.sync(owner(7, "english"), "b", 2, 1, false);
        view.sync(owner(7, "english"), "a", 3, 1, false);
        assert!(view.fresh_store_slot());
        assert!(!view.current(old, &owner(7, "english"), "a", 3));
        assert!(view.current(view.key(Source::Store, 42), &owner(7, "english"), "a", 3));
    }

    #[test]
    fn w52_mixed_query_clear_and_reentry_cannot_reactivate_the_old_local_row() {
        let owner = owner(7, "schinese");
        let mut visit = Visit::default();
        let a = "\u{661f}\u{6d77} guidao";
        visit.sync(owner.clone(), a, 1, 22, false);
        let original = visit.key(Source::Library, 11);
        visit.remember_focus(FocusAnchor::Row(original));
        assert_eq!(visit.focus_anchor(), Some(FocusAnchor::Row(original)));
        for (query, epoch, new_app) in [("\u{661f}\u{6d77} tian", 2, 12), ("", 3, 13), (a, 4, 11)] {
            let (changed, _, retained) = visit.sync_with_local_focus(
                owner.clone(), query, epoch, 22, false, Some(FocusAnchor::Row(original)),
            );
            assert!(changed && retained.is_none());
            visit.set_source_count(Source::Library, Some(1));
            visit.remember_focus(FocusAnchor::Row(original));
            assert!(visit.focus_anchor().is_none());
            assert!(!visit.current(original, &owner, query, epoch));
            let current = visit.key(Source::Library, new_app);
            assert!(visit.current(current, &owner, query, epoch));
            assert_ne!(current, original);
        }
    }

    #[test]
    fn w41_synthetic_store_responses_cannot_cross_a_clear_edit_locale_or_login() {
        use std::{cell::RefCell, rc::Rc};
        type Slot = Rc<RefCell<Option<Projection<Vec<u32>>>>>;
        fn poll(
            visit: &mut Visit, slot: &mut Slot, owner: &Owner, session: (u64, u64),
            query: &str, epoch: u64, submitted: &str, ime: bool,
        ) -> bool {
            let Some(fresh) = visit.store_poll(owner, session, query, epoch, submitted, ime)
                else { return false };
            if fresh {
                *slot = Slot::default();
            }
            let response = slot.borrow();
            let count = match &*response {
                Some(Projection::Ready(rows)) => Some(rows.len()),
                Some(Projection::Empty) => Some(0),
                _ => None,
            };
            visit.observe_store(true, response.as_ref().unwrap_or(&Projection::Loading));
            visit.set_source_count(Source::Store, count);
            true
        }

        let mut visit = Visit::default();
        let mut slot = Slot::default();
        let account = owner(42, "japanese");
        let session = (8, 10);
        let a = "二つ\u{1f980}";
        let b = "new query";
        visit.sync_session(session);
        visit.sync(account.clone(), a, 1, 1, false);
        assert!(poll(&mut visit, &mut slot, &account, session, a, 1, a, false));
        let first = slot.clone();
        let old_hit = visit.key(Source::Store, 123);
        visit.sync(account.clone(), b, 2, 1, false);
        assert!(!poll(&mut visit, &mut slot, &account, session, b, 2, a, false));
        visit.sync(account.clone(), a, 3, 1, false);
        *first.borrow_mut() = Some(Projection::Ready(vec![123]));
        assert!(!poll(&mut visit, &mut slot, &account, session, a, 3, a, true));
        assert!(poll(&mut visit, &mut slot, &account, session, a, 3, a, false));
        assert!(!Rc::ptr_eq(&first, &slot));
        assert!(slot.borrow().is_none());
        assert!(!visit.current(old_hit, &account, a, 3));
        *slot.borrow_mut() = Some(Projection::Empty);
        assert!(poll(&mut visit, &mut slot, &account, session, a, 3, a, false));
        assert_eq!(visit.pill_count(Scope::Store), Some(0));

        let empty_slot = slot.clone();
        visit.sync(account.clone(), "", 4, 1, false);
        assert!(!poll(&mut visit, &mut slot, &account, session, "", 4, a, false));
        assert!(!poll(&mut visit, &mut slot, &account, session, "", 4, "", false));
        assert!(Rc::ptr_eq(&empty_slot, &slot)); // cleared zero must not reissue the old search
        assert_eq!(visit.pill_count(Scope::Store), None);

        let locale = owner(42, "schinese");
        visit.sync(locale.clone(), a, 5, 1, false);
        assert!(!poll(&mut visit, &mut slot, &account, session, a, 5, a, false));
        let relogin = (8, 11);
        visit.sync_session(relogin);
        let replacement = owner(87, "schinese");
        visit.sync(replacement.clone(), a, 6, 1, false);
        assert!(!poll(&mut visit, &mut slot, &locale, relogin, a, 6, a, false));
        assert!(!poll(&mut visit, &mut slot, &replacement, session, a, 6, a, false));
        assert!(poll(&mut visit, &mut slot, &replacement, relogin, a, 6, a, false));
        assert!(!Rc::ptr_eq(&empty_slot, &slot));
        assert!(slot.borrow().is_none());
    }

    #[test]
    fn w36_same_account_relogin_retires_exact_search_results_retry_and_back_anchor() {
        for next in [(8, 10), (7, 11)] {
            let who = owner(42, "schinese");
            let mut visit = Visit::default();
            assert!(!visit.sync_session((7,10)));
            assert_eq!(visit.sync(who.clone(), "xinghe", 1, 1, false), (true,false));
            let row = visit.key(Source::Store, 42);
            let friend = visit.friend_key(0x1_0000_0042).unwrap();
            visit.observe_store(true, &Projection::Ready(()));
            visit.remember_focus(FocusAnchor::Row(row));
            assert!(!visit.sync_session((7,10)));
            assert_eq!(visit.sync(who.clone(), "xinghe", 1, 2, true), (false,true));
            assert_eq!(visit.focus_anchor(), Some(FocusAnchor::Row(row)));
            visit.observe_store(true, &Projection::<()>::Error("synthetic".into()));
            let retry = visit.store_retry_key().unwrap();
            visit.remember_focus(FocusAnchor::Retry(retry));

            assert!(visit.sync_session(next));
            assert!(!visit.session_current((7,10)));
            assert!(visit.session_current(next));
            assert!(visit.store_retry_key().is_none());
            assert!(visit.focus_anchor().is_none());
            assert!(!visit.current(row, &who, "xinghe", 1));
            assert!(!visit.friend_current(friend, &who, "xinghe", 1));
            assert_eq!(visit.sync(who.clone(), "xinghe", 1, 3, true), (true,false));
            assert!(visit.fresh_store_slot());
            assert!(visit.focus_anchor().is_none());
            assert!(!visit.retry_store(retry, &who, "xinghe", 1, true));
            assert_ne!(visit.key(Source::Store, 42), row);
            assert_ne!(visit.friend_key(0x1_0000_0042), Some(friend));
        }
    }

    #[test]
    fn language_account_and_region_changes_retire_same_query_hits() {
        for change in [owner(8, "english"), owner(7, "schinese"), Owner { country: None,
            ..owner(7, "english") }, Owner { online: false, ..owner(7, "english") },
            Owner { store_allowed: false, ..owner(7, "english") }] {
            let mut view = Visit::default();
            view.sync(owner(7, "english"), "星河", 1, 1, false);
            let old = view.key(Source::Store, 42);
            view.store_polled();
            assert_eq!(view.sync(change.clone(), "星河", 1, 1, false), (true, false));
            assert!(view.fresh_store_slot());
            assert!(!view.current(old, &change, "星河", 1));
            assert_eq!(
                view.current(view.key(Source::Store, 42), &change, "星河", 1),
                change.can_read_store(),
            );
        }
    }


    #[test]
    fn hidden_detail_rekey_is_only_a_hint_and_needs_current_same_source_membership() {
        let prior = Owner { country: None, ..owner(7, "english") };
        let next = Owner { country: Some("US".into()), ..prior.clone() };
        let mut view = Visit::default();
        view.sync_session((1, 2));
        view.sync(prior.clone(), "Fixture", 11, 1, false);
        view.scope = Scope::Hidden;
        view.set_hidden_matches([42]);
        let old = view.key(Source::Hidden, 42);
        view.remember_focus(FocusAnchor::Row(old));

        for (new_owner, text, epoch, back, direct, current_session) in [
            (next.clone(), "Fixture", 11, true, true, false),
            (next.clone(), "Fixture", 12, true, true, true),
            (next.clone(), "Other", 11, true, true, true),
            (next.clone(), "Fixture", 11, false, true, true),
            (next.clone(), "Fixture", 11, true, false, true),
            (Owner { language: "french", ..next.clone() }, "Fixture", 11, true, true, true),
            (Owner { account: 8, ..next.clone() }, "Fixture", 11, true, true, true),
        ] {
            let mut visit = view.clone();
            if !current_session { visit.sync_session((1, 3)); }
            assert!(visit.sync_local(new_owner, text, epoch, 2, back, Some(FocusAnchor::Row(old)), direct).2.is_none());
        }

        // Even a same-visit authority change is not a direct Hidden detail Back.
        assert!(view.clone().sync_local(next.clone(), "Fixture", 11, 1, false,
            Some(FocusAnchor::Row(old)), false).2.is_none());
        let mut no_prior_proof = view.clone();
        no_prior_proof.set_hidden_matches([]);
        assert!(no_prior_proof.sync_local(next.clone(), "Fixture", 11, 2, true,
            Some(FocusAnchor::Row(old)), true).2.is_none());
        let mut known = view.clone();
        known.sync(Owner { country: Some("CN".into()), ..prior }, "Fixture", 11, 1, false);
        known.set_hidden_matches([42]);
        let known_key = known.key(Source::Hidden, 42);
        known.remember_focus(FocusAnchor::Row(known_key));
        assert!(known.sync_local(next.clone(), "Fixture", 11, 2, true,
            Some(FocusAnchor::Row(known_key)), true).2.is_none());

        let (changed, back, hint) = view.sync_local(next.clone(), "Fixture", 11, 2, true,
            Some(FocusAnchor::Row(old)), true);
        let current = view.key(Source::Hidden, 42);
        let anchor = FocusAnchor::Row(current);
        assert_eq!((changed, back, hint), (true, true, Some(anchor)));
        assert_ne!(current, old);
        assert!(!view.current(old, &next, "Fixture", 11));
        assert!(!view.current(current, &next, "Fixture", 11));
        let store = FocusAnchor::Row(view.key(Source::Store, 42));
        let mut other_source = view.clone();
        other_source.scope = Scope::Friends;
        let friend = FocusAnchor::Friend { key: other_source.friend_key(42).unwrap(), slot: 0 };
        assert_eq!(view.resolve_editor_result(EditorResult::App(Source::Hidden, 42), [store, friend]), None);
        view.set_hidden_matches([43]);
        assert!(!view.current(current, &next, "Fixture", 11));
        view.set_hidden_matches([42, 43]);
        assert!(view.current(current, &next, "Fixture", 11));
        assert_eq!(view.reconcile_focus(Some(anchor), false), None);
        assert_eq!(view.focus_anchor(), Some(anchor));
    }

    #[test]
    fn w47_availability_preserves_category_but_retires_every_result_and_retry() {
        let online = owner(7, "english");
        let session = (7, 19);
        for scope in [Scope::Store, Scope::Library, Scope::Friends, Scope::Hidden] {
            let mut view = Visit::default();
            view.sync_session(session);
            view.sync(online.clone(), "mixed 中文", 1, 1, false);
            view.scope = scope;
            let old = view.key(Source::Store, 42);
            let library = view.key(Source::Library, 42);
            view.set_source_count(Source::Store, Some(42));
            view.set_source_count(Source::Library, Some(1));
            view.set_hidden_matches([42]);
            view.observe_store(true, &Projection::<()>::Error("synthetic".into()));
            let retry = view.store_retry_key();
            if let Some(key) = retry {
                view.remember_focus(FocusAnchor::Retry(key));
            }
            let offline = Owner { online: false, ..online.clone() };
            assert!(offline.current_offline());
            assert_eq!(view.sync(offline.clone(), "mixed 中文", 1, 1, false), (true, false));
            assert_eq!(view.scope, scope);
            assert!(view.fresh_store_slot() && view.focus_anchor().is_none());
            assert_eq!(view.pill_count(Scope::Store), None);
            assert_eq!(view.pill_count(Scope::Library), None);
            assert!(!view.current(old, &offline, "mixed 中文", 1));
            assert!(!view.current(library, &offline, "mixed 中文", 1));
            assert!(view.store_poll(&offline, session, "mixed 中文", 1, "mixed 中文", false).is_none());
            if let Some(key) = retry {
                assert!(!view.retry_store(key, &offline, "mixed 中文", 1, true));
            }

            let restricted = Owner { store_allowed: false, ..online.clone() };
            assert!(!restricted.current_offline());
            assert_eq!(view.sync(restricted.clone(), "mixed 中文", 1, 1, false), (true, false));
            assert_eq!(view.scope, scope);
            assert!(view.store_poll(&restricted, session, "mixed 中文", 1, "mixed 中文", false).is_none());
            assert_eq!(view.sync(online.clone(), "mixed 中文", 1, 1, false), (true, false));
            assert_eq!(view.scope, scope);
            assert_eq!(view.store_poll(&online, session, "mixed 中文", 1, "mixed 中文", false), Some(true));
            assert!(!view.current(old, &online, "mixed 中文", 1));
            assert_ne!(view.key(Source::Store, 42), old);
            assert!(view.sync_session((7, 20)));
            view.sync(online.clone(), "mixed 中文", 1, 2, true);
            assert_eq!(view.scope, Scope::All);
        }
        for change in [
            owner(8, "english"),
            owner(7, "schinese"),
            Owner { country: None, ..online.clone() },
            Owner { demo: true, ..online.clone() },
        ] {
            let mut view = Visit::default();
            view.sync(online.clone(), "same", 1, 1, false);
            view.scope = Scope::Store;
            view.sync(change, "same", 1, 1, false);
            assert_eq!(view.scope, Scope::All);
        }
        assert!(!Owner { account: 0, online: false, ..online.clone() }.current_offline());
        assert!(!Owner { demo: true, online: false, ..online }.current_offline());
    }

    #[test]
    fn w52_availability_keeps_only_focused_local_identity_with_a_fresh_key() {
        let online = owner(7, "schinese");
        let offline = Owner { online: false, ..online.clone() };
        let query = "星河 xing";
        let mut view = Visit::default();
        view.sync_session((7, 19));
        view.sync(online.clone(), query, 1, 8, false);
        let old_store = view.key(Source::Store, 42);
        view.observe_store(true, &Projection::Ready(vec![42]));
        view.set_source_count(Source::Store, Some(23));
        let old_more = view.store_more_key().unwrap();
        let old_row = view.key(Source::Library, 42);
        let old_focus = FocusAnchor::Row(old_row);
        view.remember_focus(old_focus);

        let (changed, returned, new_focus) =
            view.sync_with_local_focus(offline.clone(), query, 1, 8, false, Some(old_focus));
        let new_row = view.key(Source::Library, 42);
        assert_eq!((changed, returned, new_focus), (true, false, Some(FocusAnchor::Row(new_row))));
        assert_ne!(old_row, new_row);
        assert!(!view.current(old_row, &offline, query, 1));
        assert!(!view.current(old_store, &offline, query, 1));
        assert!(!view.more_current(old_more, &offline, query, 1));
        assert!(view.focus_anchor().is_none(), "only a current paint can re-admit the focus key");
        assert!(view.store_more_key().is_none());

        let shortcut = egui::Id::new("w52-offline-shortcut");
        let old_shortcut = view.shortcut_key(shortcut).unwrap();
        let shortcut_focus = FocusAnchor::Shortcut(old_shortcut);
        view.remember_focus(shortcut_focus);
        let (_, _, new_focus) =
            view.sync_with_local_focus(online.clone(), query, 1, 8, false, Some(shortcut_focus));
        assert_eq!(new_focus, view.shortcut_key(shortcut).map(FocusAnchor::Shortcut));
        assert!(!view.shortcut_current(old_shortcut, &online, query, 1));
        assert_eq!(view.store_poll(&online, (7, 19), query, 1, query, false), Some(true));
        assert!(!view.more_current(old_more, &online, query, 1));
    }

    #[test]
    fn w52_friend_focus_rekeys_only_for_same_view_store_authority() {
        for (language, query) in [
            ("english", "orbit"),
            ("schinese", "\u{661f}\u{6cb3}"),
            ("russian", "\u{43e}\u{440}\u{431}\u{438}\u{442}\u{430}"),
            ("french", "\u{e9}toile"),
            ("spanish", "constelaci\u{f3}n"),
        ] {
            for scope in [Scope::All, Scope::Friends] {
                let initial = owner(7, language);
                let restricted = Owner { store_allowed: false, ..initial.clone() };
                let mut visit = Visit::default();
                visit.sync_session((7, 19));
                visit.sync(initial.clone(), query, 1, 8, false);
                visit.scope = scope;
                let steam_id = 0x1_0000_0042;
                let key = visit.friend_key(steam_id).unwrap();
                let old = FocusAnchor::Friend { key, slot: 9 };
                visit.remember_focus(old);

                let (changed, back, retained) = visit.clone().sync_with_local_focus(
                    restricted.clone(), query, 1, 8, false, None,
                );
                assert_eq!((changed, back, retained), (true, false, None));
                let mut relogged = visit.clone();
                assert!(relogged.sync_session((7, 20)));
                assert!(relogged.sync_with_local_focus(
                    restricted.clone(), query, 1, 8, false, Some(old),
                ).2.is_none());
                assert!(visit.clone().sync_with_local_focus(
                    restricted.clone(), query, 2, 8, false, Some(old),
                ).2.is_none());

                let (changed, back, retained) = visit.sync_with_local_focus(
                    restricted.clone(), query, 1, 8, false, Some(old),
                );
                let new_key = visit.friend_key(steam_id).unwrap();
                assert_ne!(key, new_key);
                assert_eq!((changed, back, retained),
                    (true, false, Some(FocusAnchor::Friend { key: new_key, slot: 9 })));
                assert_eq!(visit.scope, scope);
                assert!(visit.focus_anchor().is_none(), "no membership proof before paint");
                assert!(!visit.friend_current(key, &restricted, query, 1));

                let painted = FocusAnchor::Friend { key: new_key, slot: 2 };
                assert_eq!(visit.reconcile_focus(Some(painted), true), None);
                assert_eq!(visit.focus_anchor(), Some(painted));
                assert_eq!(visit.sync(restricted.clone(), query, 1, 9, true), (false, true));
                assert_eq!(visit.focus_anchor(), Some(painted));
                assert_eq!(visit.reconcile_focus(None, true), Some(scope));
                assert_eq!(visit.focus_anchor(), None);
            }
        }
    }

    #[test]
    fn w52_focus_is_not_carried_across_edit_visit_owner_country_or_missing_focus() {
        let online = Owner { country: Some("CN".into()), ..owner(7, "schinese") };
        let offline = Owner { online: false, ..online.clone() };
        let query = "xing he";
        let mut view = Visit::default();
        view.sync_session((7, 19));
        view.sync(online, query, 1, 8, false);
        let local = FocusAnchor::Row(view.key(Source::Library, 42));
        view.remember_focus(local);

        for (owner, q, edit, arrival, back, focused) in [
            (offline.clone(), query, 1, 8, false, None),
            (offline.clone(), "xing", 1, 8, false, Some(local)),
            (offline.clone(), query, 2, 8, false, Some(local)),
            (offline.clone(), query, 1, 9, false, Some(local)),
            (offline.clone(), query, 1, 9, true, Some(local)),
            (Owner { country: None, ..offline.clone() }, query, 1, 8, false, Some(local)),
            (Owner { account: 8, ..offline.clone() }, query, 1, 8, false, Some(local)),
            (Owner { language: "english", ..offline.clone() }, query, 1, 8, false, Some(local)),
        ] {
            assert_eq!(
                view.clone().sync_with_local_focus(owner, q, edit, arrival, back, focused).2,
                None,
            );
        }
        let mut store_view = view.clone();
        let store_focus = FocusAnchor::Row(store_view.key(Source::Store, 42));
        store_view.remember_focus(store_focus);
        assert_eq!(store_view.focus_anchor(), Some(store_focus));
        assert!(store_view.sync_with_local_focus(
            offline.clone(), query, 1, 8, false, Some(store_focus),
        ).2.is_none());

        assert!(view.sync_session((7, 20)));
        assert!(view.sync_with_local_focus(offline, query, 1, 8, false, Some(local)).2.is_none());
    }

    #[test]
    fn w52_search_ime_cross_page_revoke_old_store_key_keep_exact_local_back_focus() {
        let known = owner(7, "schinese");
        let waiting = Owner { country: None, ..known.clone() };
        let session = (7, 19);
        let query = "\u{661f}\u{6cb3} xing";
        let mut visit = Visit::default();
        visit.sync_session(session);
        visit.sync(waiting.clone(), query, 1, 8, false);
        let stale = visit.key(Source::Store, 42);
        visit.observe_store(true, &Projection::<()>::Loading);
        let before = FocusAnchor::Row(visit.key(Source::Library, 42));
        visit.remember_focus(before);
        assert!(visit.only_store_authority_changed(&known, query, 1, 8));
        assert!(!visit.only_store_authority_changed(&known, query, 1, 9));
        assert!(!visit.only_store_authority_changed(&known, query, 2, 8));
        let (changed, returned, retained) =
            visit.sync_with_local_focus(known.clone(), query, 1, 8, false, Some(before));
        let current = FocusAnchor::Row(visit.key(Source::Library, 42));
        assert_eq!((changed, returned, retained), (true, false, Some(current)));
        assert_ne!(current, before);
        assert!(!visit.current(stale, &known, query, 1));
        assert!(visit.focus_anchor().is_none(), "a rekey does not itself admit activation");

        // Confirmed current paint, then a detail round-trip. An expired Store
        // answer for the same numeric AppID cannot commandeer the local row.
        assert_eq!(visit.reconcile_focus(Some(current), false), None);
        assert_eq!(visit.sync(known.clone(), query, 1, 9, true), (false, true));
        assert_eq!(visit.focus_anchor(), Some(current));
        assert!(!visit.current(stale, &known, query, 1));
        assert_eq!(visit.store_poll(&waiting, session, query, 1, query, false), None);
        assert_eq!(visit.store_poll(&known, session, query, 1, query, false), Some(true));
    }

    #[test]
    fn w52_late_store_country_keeps_selected_category_but_retires_old_search() {
        let ready = owner(7, "schinese");
        let waiting = Owner { country: None, ..ready.clone() };
        let session = (7, 19);
        let query = "\u{661f}\u{6cb3}\u{ff1a}xing";
        for scope in [Scope::All, Scope::Library, Scope::Friends, Scope::Store] {
            let mut visit = Visit::default();
            visit.sync_session(session);
            visit.sync(waiting.clone(), query, 1, 1, false);
            visit.scope = scope;

            // The live Store adapter has been polled, but is waiting for a
            // country; local Library/Friends results can already exist.
            assert_eq!(visit.store_poll(&waiting, session, query, 1, query, false), Some(true));
            visit.update_store_response(true, &Projection::<()>::Loading, None);
            visit.set_source_count(Source::Library, Some(1));
            let old_store = visit.key(Source::Store, 42);
            let old_library = visit.key(Source::Library, 42);
            let old_focus = match scope {
                Scope::Store => None,
                Scope::Friends => Some(FocusAnchor::Friend {
                    key: visit.friend_key(42).unwrap(), slot: 0,
                }),
                _ => Some(FocusAnchor::Row(old_library)),
            };
            if let Some(anchor) = old_focus {
                visit.remember_focus(anchor);
                assert_eq!(visit.focus_anchor(), old_focus);
            }

            assert_eq!(visit.sync(ready.clone(), query, 1, 1, false), (true, false));
            assert_eq!(visit.scope, scope);
            assert_ne!(visit.key(Source::Store, 42), old_store);
            assert_ne!(visit.key(Source::Library, 42), old_library);
            assert!(!visit.current(old_store, &ready, query, 1));
            assert!(!visit.current(old_library, &ready, query, 1));
            assert!(visit.focus_anchor().is_none());
            assert!(visit.pill_count(Scope::Library).is_none());
            assert!(visit.pill_count(Scope::Store).is_none());
            assert!(visit.fresh_store_slot());
            assert_eq!(visit.store_poll(&waiting, session, query, 1, query, false), None);
            assert_eq!(visit.store_poll(&ready, session, query, 1, query, true), None);
            assert_eq!(visit.store_poll(&ready, session, query, 1, query, false), Some(true));

            let replacement = Owner { country: Some("de".into()), ..ready.clone() };
            assert_eq!(visit.sync(replacement, query, 1, 1, false), (true, false));
            assert_eq!(visit.scope, Scope::All, "replacing a known region is still a new view");
        }
    }

    #[test]
    fn categories_share_query_but_store_and_library_keep_separate_keys() {
        let scope_owner = owner(7, "english");
        let mut view = Visit::default();
        view.sync(scope_owner.clone(), "Portal", 1, 1, false);
        let local = view.key(Source::Library, 42);
        let store = view.key(Source::Store, 42);
        assert_ne!(local, store);
        assert!(view.current(local, &scope_owner, "Portal", 1));
        assert!(view.current(store, &scope_owner, "Portal", 1));
        view.scope = Scope::Library;
        assert!(view.current(local, &scope_owner, "Portal", 1));
        assert!(!view.current(store, &scope_owner, "Portal", 1));
        view.scope = Scope::Friends;
        assert!(!view.current(local, &scope_owner, "Portal", 1));
        assert!(!view.current(store, &scope_owner, "Portal", 1));
    }

    #[test]
    fn m55z_new_multilingual_detail_return_keeps_local_focus_after_late_store_empty() {
        for late_response in [Ok(vec![]), Ok(vec![42]), Err("old read failed".into())] {
            let who = owner(7, "schinese");
            let session = (8, 10);
            let old_query = "\u{96ea} old";
            let new_query = "\u{661f}\u{6cb3} \u{e9}toile";
            let mut view = Visit::default();
            view.sync_session(session);
            view.sync(who.clone(), old_query, 1, 1, false);
            view.scope = Scope::Store;
            assert_eq!(view.store_poll(&who, session, old_query, 1, old_query, false), Some(true));
            view.store_polled();
            let retired_store = view.key(Source::Store, 42);
            view.remember_focus(FocusAnchor::Row(retired_store));
            let response = store_projection(Some(late_response), |id: &u32| *id, |_| Some(true));

            assert_eq!(view.sync(who.clone(), "", 2, 1, false), (true, false));
            assert!(view.focus_anchor().is_none());
            assert_eq!(view.store_poll(&who, session, "", 2, old_query, false), None);
            assert_eq!(view.pill_count(Scope::Store), None);

            assert_eq!(view.sync(who.clone(), new_query, 3, 1, false), (true, false));
            view.scope = Scope::Library;
            assert_eq!(view.store_poll(&who, session, new_query, 3, old_query, false), None);
            view.set_source_count(Source::Library, Some(2));
            let row = view.key(Source::Library, 42);
            let chosen = FocusAnchor::Row(row);
            view.remember_focus(chosen);
            assert_eq!(view.focus_anchor(), Some(chosen));
            assert_eq!(view.sync(who.clone(), new_query, 3, 2, true), (false, true));
            assert_eq!(view.scope, Scope::Library);
            assert!(view.editor_edit_is(new_query, 3));
            assert_eq!(view.focus_anchor(), Some(chosen));

            // The old payload really is projectable (even Empty or Error).
            // Only the current query is admitted to the current provider slot.
            assert!(matches!(response, Projection::Empty | Projection::Ready(_) | Projection::Error(_)));
            assert_eq!(view.store_poll(&who, session, new_query, 3, old_query, false), None);
            assert_eq!(view.pill_count(Scope::Store), None);
            assert_eq!(view.store_poll(&who, session, new_query, 3, new_query, false), Some(true));
            view.update_store_response(true, &Projection::<Vec<u32>>::Empty, Some(0));
            assert_eq!(view.pill_count(Scope::Store), Some(0));
            assert_eq!(view.pill_count(Scope::Library), Some(2));

            // Same AppID does not imply the same result or authorize a
            // different category. A fresh empty Store result cannot take Back focus.
            assert!(!view.current(retired_store, &who, new_query, 3));
            let live_store = view.key(Source::Store, 42);
            assert!(!view.current(live_store, &who, new_query, 3));
            view.remember_focus(FocusAnchor::Row(live_store));
            assert_eq!(view.focus_anchor(), Some(chosen));
            assert_eq!(view.reconcile_focus(Some(chosen), true), None);
            assert_eq!(view.focus_anchor(), Some(chosen));
            assert!(view.current(row, &who, new_query, 3));
        }
    }

    #[test]
    fn back_preserves_category_and_anchors_but_forward_reopen_does_not() {
        let scope_owner = owner(7, "english");
        let mut view = Visit::default();
        view.sync(scope_owner.clone(), "Portal", 1, 1, false);
        view.scope = Scope::Store;
        view.store_polled();
        let old = view.key(Source::Store, 42);
        assert_eq!(view.sync(scope_owner.clone(), "Portal", 1, 2, true), (false, true));
        assert_eq!(view.scope, Scope::Store);
        assert!(view.current(old, &scope_owner, "Portal", 1));
        assert!(!view.fresh_store_slot());
        assert_eq!(view.sync(scope_owner.clone(), "Portal", 1, 3, false), (true, false));
        assert_eq!(view.scope, Scope::All);
        assert!(!view.current(old, &scope_owner, "Portal", 1));
    }

    #[test]
    fn hidden_rows_are_not_visible_and_unknown_is_not_empty() {
        assert_eq!(confirmed_rows(vec![1], |_| Some(false)), Projection::Empty);
        assert_eq!(confirmed_rows(vec![1], |_| None), Projection::Loading);
        assert_eq!(confirmed_rows(vec![1, 2, 3], |x| match x {
            1 => Some(false), 2 => None, _ => Some(true),
        }), Projection::Partial(vec![3], PartialStatus::Loading));
    }

    #[test]
    fn store_projection_distinguishes_pending_error_empty_and_provider_order() {
        let ids = [9, 2, 2, 7, 0, 3, 3, 8];
        let response = Some(Ok(ids.to_vec()));
        assert_eq!(store_projection(response, |id| *id, |id| match id {
            9 | 8 => Some(false), 7 => None, _ => Some(true),
        }), Projection::Partial(vec![2, 3], PartialStatus::Loading));
        assert_eq!(store_projection(None, |id: &u32| *id, |_| Some(true)), Projection::Loading);
        assert_eq!(store_projection(Some(Err("offline".into())), |id: &u32| *id, |_| None),
            Projection::Error("offline".into()));
        assert_eq!(store_projection(Some(Ok(vec![])), |id: &u32| *id, |_| Some(true)),
            Projection::Empty);
        assert_eq!(store_projection(Some(Ok(vec![0, 7, 7])), |id| *id, |_| None),
            Projection::Loading);
    }

    #[test]
    fn same_final_query_edit_retires_old_row_before_debounce() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        let old = view.key(Source::Store, 42);
        view.store_polled();
        assert_eq!(view.sync(who.clone(), "Portal", 2, 1, false), (true, false));
        assert!(!view.current(old, &who, "Portal", 2));
        assert!(view.fresh_store_slot());
    }

    #[test]
    fn returned_anchor_cannot_survive_owner_or_query_changes() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        view.scope = Scope::Library;
        let anchor = view.key(Source::Library, 42);
        assert_eq!(view.sync(who.clone(), "Portal", 1, 2, true), (false, true));
        assert!(view.current(anchor, &who, "Portal", 1));
        let other = owner(8, "english");
        assert_eq!(view.sync(other.clone(), "Portal", 1, 3, true), (true, false));
        assert!(!view.current(anchor, &other, "Portal", 1));
        assert_eq!(view.scope, Scope::All);
        assert_eq!(view.sync(other.clone(), "", 2, 3, false), (true, false));
        assert!(!view.current(view.key(Source::Library, 42), &other, "", 2));
    }

    #[test]
    fn search_blank_owned_rows_require_current_projection_and_never_allow_store() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "", 1, 1, false);
        let lib = view.key(Source::Library, 42);
        assert!(!view.current(lib, &who, "", 1));
        view.set_source_count(Source::Library, Some(1));
        assert!(view.current(lib, &who, "", 1));
        assert!(!view.current(view.key(Source::Store, 42), &who, "", 1));
        view.remember_focus(FocusAnchor::Row(lib));
        assert_eq!(view.focus_anchor(), Some(FocusAnchor::Row(lib)));
        let other = owner(8, "english");
        view.sync(other.clone(), "", 1, 1, false);
        assert!(!view.current(lib, &other, "", 1));
        assert_eq!(view.focus_anchor(), None);
    }

    #[test]
    fn library_search_hidden_identity_retires_on_membership_query_owner_or_scope() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        let hidden = view.key(Source::Hidden, 42);
        view.set_hidden_matches([42, 42, 0, 43]);
        assert_eq!(view.pill_count(Scope::Hidden), Some(2));
        assert!(!view.current(hidden, &who, "Portal", 1));
        view.scope = Scope::Hidden;
        assert!(view.current(hidden, &who, "Portal", 1));
        assert!(!view.current(view.key(Source::Library, 42), &who, "Portal", 1));
        assert!(!view.current(view.key(Source::Hidden, 99), &who, "Portal", 1));
        view.remember_focus(FocusAnchor::Row(hidden));
        view.set_hidden_matches([43]);
        assert!(!view.current(hidden, &who, "Portal", 1));
        assert_eq!(view.reconcile_focus(None, true), Some(Scope::Hidden));
        view.sync(who.clone(), "", 2, 1, false);
        view.set_hidden_matches([42]);
        assert!(!view.current(view.key(Source::Hidden, 42), &who, "", 2));
        let other = owner(8, "english");
        view.sync(other.clone(), "Portal", 3, 1, false);
        view.scope = Scope::Hidden;
        assert!(!view.current(view.key(Source::Hidden, 42), &other, "Portal", 3));
    }

    #[test]
    fn no_owner_has_no_native_store_or_library_result_action() {
        let who = owner(0, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        assert!(!view.current(view.key(Source::Store, 42), &who, "Portal", 1));
        assert!(!view.current(view.key(Source::Library, 42), &who, "Portal", 1));
    }

    #[test]
    fn missing_or_wrong_owner_library_does_not_invoke_read() {
        let projected = library_projection(false, true, true,
            || -> Option<Vec<u32>> { panic!("unverified visibility must not read rows") },
            |rows| rows.is_empty());
        assert_eq!(projected, Projection::Unavailable);
    }

    #[test]
    fn partial_catalog_preserves_verified_local_hits_without_claiming_empty() {
        for online in [false, true] {
            let pending = if online { PartialStatus::Loading } else { PartialStatus::Offline };
            assert_eq!(library_projection(true, false, online, || Some(vec![7u32, 3]), |r| r.is_empty()),
                Projection::Partial(vec![7, 3], pending));
            let empty = library_projection(true, false, online, || Some(Vec::<u32>::new()), |r| r.is_empty());
            assert_eq!(empty, if online { Projection::Loading } else { Projection::Unavailable });
            assert_eq!(library_projection(true, true, online, || Some(Vec::<u32>::new()), |r| r.is_empty()),
                Projection::Empty);
            assert_eq!(library_projection(true, true, online, || Some(vec![7u32, 3]), |r| r.is_empty()),
                Projection::Ready(vec![7, 3]));
        }
    }

    #[test]
    fn store_provider_missing_before_debounce_is_unavailable_and_no_slot_issued() {
        assert_eq!(store_source::<Vec<u32>>(false, || panic!("not eligible")),
            (false, Projection::Unavailable));
        assert_eq!(store_source::<Vec<u32>>(true, || None), (false, Projection::Unavailable));
        assert_eq!(store_source::<Vec<u32>>(true, || Some((false, Projection::Loading))),
            (false, Projection::Loading));
        assert_eq!(store_source::<Vec<u32>>(true, || Some((true, Projection::Error("fixture".into())))),
            (true, Projection::Error("fixture".into())));
        assert_eq!(confirmed_rows(vec![2u32, 9, 3], |id| Some(*id != 9)),
            Projection::Ready(vec![2, 3]));
    }

    #[test]
    fn explicit_same_query_retry_retires_only_failed_store_attempt_once() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        view.observe_store(true, &Projection::<Vec<u32>>::Error("fixture".into()));
        let retry = view.store_retry_key().unwrap();
        let store = view.key(Source::Store, 42);
        let library = view.key(Source::Library, 42);
        assert!(!view.fresh_store_slot());
        assert!(view.retry_store(retry, &who, "Portal", 1, true));
        assert!(view.fresh_store_slot());
        assert!(view.store_retry_key().is_none());
        assert!(!view.retry_store(retry, &who, "Portal", 1, true));
        assert!(!view.current(store, &who, "Portal", 1));
        assert!(view.current(library, &who, "Portal", 1));
        view.observe_store(true, &Projection::<Vec<u32>>::Error("second failure".into()));
        let next = view.store_retry_key().unwrap();
        assert_ne!(retry, next);
        assert!(!view.retry_store(retry, &who, "Portal", 1, true));
        assert!(view.retry_store(next, &who, "Portal", 1, true));
    }

    #[test]
    fn retry_rejects_wrong_scope_owner_edit_submission_and_nonerror_states() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        view.observe_store(true, &Projection::<Vec<u32>>::Error("fixture".into()));
        let retry = view.store_retry_key().unwrap();
        assert!(!view.retry_store(retry, &who, "Portal", 1, false));
        assert!(!view.retry_store(retry, &owner(8, "english"), "Portal", 1, true));
        assert!(!view.retry_store(retry, &who, "Portal", 2, true));
        assert!(!view.retry_store(retry, &who, "Other", 1, true));
        view.scope = Scope::Library;
        assert!(!view.retry_store(retry, &who, "Portal", 1, true));
        view.scope = Scope::Store;
        for result in [Projection::<Vec<u32>>::Loading, Projection::Empty,
            Projection::Ready(vec![42]), Projection::Partial(vec![42], PartialStatus::Loading)] {
            view.observe_store(true, &result);
            assert!(view.store_retry_key().is_none());
            assert!(!view.retry_store(retry, &who, "Portal", 1, true));
        }
    }

    #[test]
    fn missing_store_provider_retires_its_attempt_and_never_issues_a_read() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        view.observe_store(true, &Projection::<Vec<u32>>::Error("fixture".into()));
        let old = view.store_retry_key().unwrap();
        let row = view.key(Source::Store, 42);
        let library = view.key(Source::Library, 42);
        view.observe_store(false, &Projection::<Vec<u32>>::Unavailable);
        assert!(view.fresh_store_slot());
        assert!(view.store_retry_key().is_none());
        assert!(!view.current(row, &who, "Portal", 1));
        let next = view.key(Source::Store, 42);
        view.observe_store(false, &Projection::<Vec<u32>>::Unavailable);
        assert_eq!(view.key(Source::Store, 42), next);
        assert!(view.current(library, &who, "Portal", 1));
        view.observe_store(true, &Projection::<Vec<u32>>::Error("new provider".into()));
        assert!(!view.retry_store(old, &who, "Portal", 1, true));
    }

    #[test]
    fn back_keeps_exact_result_and_reordering_does_not_change_focus_identity() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        let anchor = FocusAnchor::Row(view.key(Source::Library, 42));
        view.remember_focus(anchor);
        assert_eq!(view.sync(who, "Portal", 1, 2, true), (false, true));
        assert_eq!(view.focus_anchor(), Some(anchor));
        // A reordered provider still registers the same AppID/source.
        assert_eq!(view.reconcile_focus(Some(anchor), true), None);
        assert_eq!(view.focus_anchor(), Some(anchor));
    }

    #[test]
    fn removed_result_falls_back_to_scope_not_other_source_same_app_or_neighbor() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who, "Portal", 1, 1, false);
        let library = FocusAnchor::Row(view.key(Source::Library, 42));
        let store = FocusAnchor::Row(view.key(Source::Store, 42));
        assert_ne!(library, store);
        view.remember_focus(library);
        assert_eq!(view.reconcile_focus(None, true), Some(Scope::All));
        assert_eq!(view.focus_anchor(), None);
        assert_eq!(view.reconcile_focus(None, true), None);
        // A real pointer/keyboard move to the other source may be remembered.
        assert_eq!(view.reconcile_focus(Some(store), false), None);
        assert_eq!(view.focus_anchor(), Some(store));
    }

    #[test]
    fn retired_retry_or_result_cannot_be_stolen_back_after_user_moved() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        view.scope = Scope::Store;
        view.observe_store(true, &Projection::<Vec<u32>>::Error("fixture".into()));
        let retry = view.store_retry_key().unwrap();
        let retry_anchor = FocusAnchor::Retry(retry);
        view.remember_focus(retry_anchor);
        assert!(view.retry_store(retry, &who, "Portal", 1, true));
        // The old retry cannot be a current registered target.
        assert_eq!(view.reconcile_focus(Some(retry_anchor), true), Some(Scope::Store));
        let row = FocusAnchor::Row(view.key(Source::Store, 42));
        view.remember_focus(row);
        // A deliberate move to the query/source control clears the old anchor.
        assert_eq!(view.reconcile_focus(None, false), None);
        assert_eq!(view.focus_anchor(), None);
        assert_eq!(view.reconcile_focus(None, true), None);
    }

    #[test]
    fn new_query_owner_and_source_changes_cannot_reuse_old_anchor() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "Portal", 1, 1, false);
        let first = FocusAnchor::Row(view.key(Source::Library, 42));
        view.remember_focus(first);
        view.scope = Scope::Store;
        assert_eq!(view.reconcile_focus(Some(first), true), Some(Scope::Store));
        view.scope = Scope::All;
        view.remember_focus(first);
        view.sync(owner(8, "schinese"), "Portal", 1, 2, true);
        assert_eq!(view.focus_anchor(), None);
        view.remember_focus(first);
        assert_eq!(view.focus_anchor(), None);
    }

    #[test]
    fn library_visibility_proof_compares_exact_snapshot_not_just_revision() {
        use std::collections::BTreeSet;
        let first = LibraryVisibility::new(7, 0, BTreeSet::from([2, 42]));
        let equivalent = LibraryVisibility::new(7, 0, BTreeSet::from([42, 2]));
        let changed_hidden = LibraryVisibility::new(7, 0, BTreeSet::from([2, 9]));
        let changed_owner = LibraryVisibility::new(8, 0, BTreeSet::from([2, 42]));
        let changed_revision = LibraryVisibility::new(7, 1, BTreeSet::from([2, 42]));
        assert_eq!(first, equivalent);
        assert_ne!(first, changed_hidden);
        assert_ne!(first, changed_owner);
        assert_ne!(first, changed_revision);
        assert!(first.hidden.contains(&42));
        assert!(!changed_hidden.hidden.contains(&42));
    }

    #[test]
    fn missing_actual_read_never_becomes_a_confirmed_empty_catalog() {
        for online in [false, true] {
            for complete in [false, true] {
                assert_eq!(library_projection::<Vec<u32>>(true, complete, online,
                    || None, |rows| rows.is_empty()), Projection::Unavailable);
            }
        }
        assert_eq!(library_projection(true, true, true, || Some(Vec::<u32>::new()),
            |rows| rows.is_empty()), Projection::Empty);
    }

    #[test]
    fn verified_result_counts_clear_on_query_or_owner_change_and_never_fabricate() {
        let who = owner(7, "english");
        let mut view = Visit::default();
        view.sync(who.clone(), "", 0, 1, false);
        assert_eq!(view.pill_count(Scope::All), None);
        assert_eq!(view.pill_count(Scope::Library), None);

        view.sync(who.clone(), "Portal", 1, 1, false);
        assert_eq!(view.pill_count(Scope::All), None);
        assert!(view.set_source_count(Source::Library, Some(2)));
        assert_eq!(view.pill_count(Scope::Library), Some(2));
        assert_eq!(view.pill_count(Scope::All), Some(2));
        assert!(view.set_source_count(Source::Store, Some(23)));
        assert_eq!(view.pill_count(Scope::Store), Some(23));
        assert_eq!(view.pill_count(Scope::All), Some(25));
        assert_eq!(view.pill_count(Scope::Friends), None);

        view.sync(who, "Hades", 2, 1, false);
        assert_eq!(view.pill_count(Scope::All), None);
        assert_eq!(view.pill_count(Scope::Library), None);
        assert_eq!(view.pill_count(Scope::Store), None);
        assert_eq!(Scope::All.shoulder(false, true), Some(Scope::Library));
        assert_eq!(Scope::All.shoulder(true, false), Some(Scope::Friends));
    }
}

#[cfg(test)]
#[test]
fn ui_w15_global_empty_requires_every_requested_source_to_complete_empty() {
    use AllSourceState::*;
    assert_eq!(all_sources_state([Empty, Empty, Empty]), Empty);
    for nonempty in [Matches, Loading, Failed, Unknown] {
        assert_ne!(all_sources_state([Empty, nonempty, Empty]), Empty);
        assert_ne!(all_sources_state([nonempty, Empty, Empty]), Empty);
        assert_ne!(all_sources_state([Empty, Empty, nonempty]), Empty);
    }
    assert_eq!(AllSourceState::from_projection(&Projection::Partial((), PartialStatus::Offline)), Unknown);
}

/// Same-AppID native Library aliases witnessed while admitting the current
/// row. Only differing titles for admitted, visible apps are kept.
pub(in crate::bigpicture::screens) type LibraryRankAliases = std::sync::Arc<std::collections::HashMap<AppId, Vec<String>>>;

/// The rank memo can never authorize a row: callers first build the live
/// projection, then apply this order to those exact rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AdmittedRankId {
    Library(AppId),
    Store(AppId),
    Shortcut(egui::Id),
    Friend(u64),
}

pub(super) type AdmittedRankInput<'a> = (&'a str, Vec<&'a str>, bool);

/// Compile a destination-to-source ranking to swaps once. Reapplying a hot
/// order to fresh live cards needs no second full-length vector.
pub(super) struct AdmittedRankOrder {
    len: usize,
    swaps: Vec<(usize, usize)>,
}

impl AdmittedRankOrder {
    fn new(mut order: Vec<usize>) -> Self {
        let len = order.len();
        let mut swaps = Vec::new();
        for i in 0..len {
            let mut current = i;
            while order[current] != i {
                let next = order[current];
                order[current] = current;
                swaps.push((current, next));
                current = next;
            }
            order[current] = current;
        }
        Self { len, swaps }
    }

    pub(super) fn apply<T>(&self, rows: &mut [T]) {
        debug_assert_eq!(self.len, rows.len());
        for &(a, b) in &self.swaps {
            rows.swap(a, b);
        }
    }
}

#[derive(Clone)]
struct AdmittedRankMemo {
    query: String,
    rows: Vec<(AdmittedRankId, String, Vec<String>, bool)>,
    order: std::sync::Arc<AdmittedRankOrder>,
}

#[derive(Clone, Default)]
pub(super) struct AdmittedRankCache(Option<std::sync::Arc<AdmittedRankMemo>>);

impl AdmittedRankCache {
    const MAX_ROWS: usize = 16_384;
    const MAX_TEXT: usize = 2 * 1024 * 1024;

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }

    pub(super) fn order(
        &mut self,
        query: &str,
        ids: &[AdmittedRankId],
        rows: &[AdmittedRankInput<'_>],
        rank: impl FnOnce() -> Vec<usize>,
    ) -> std::sync::Arc<AdmittedRankOrder> {
        debug_assert_eq!(ids.len(), rows.len());
        if let Some(old) = &self.0
            && old.query == query
            && old.rows.len() == rows.len()
            && old.rows.iter().zip(ids.iter().zip(rows)).all(
                |((id, title, aliases, installed), (next_id, (next_title, next_aliases, next_installed)))|
                    id == next_id && title.as_str() == *next_title && installed == next_installed
                    && aliases.iter().map(String::as_str).eq(next_aliases.iter().copied()),
            )
        {
            return std::sync::Arc::clone(&old.order);
        }

        let order = std::sync::Arc::new(AdmittedRankOrder::new(rank()));
        // A one-projection memo with a finite lifetime and size; never keep
        // an unbounded catalog or accumulate queries, titles or alias rows.
        let mut bytes = query.len();
        let fits = rows.len() <= Self::MAX_ROWS && rows.iter().all(|(title, aliases, _)| {
            bytes = bytes.saturating_add(title.len());
            for alias in aliases {
                // Charge at least one String descriptor per alias, even
                // when a provider returns empty or very short names.
                bytes = bytes.saturating_add(alias.len()).saturating_add(std::mem::size_of::<String>());
            }
            bytes <= Self::MAX_TEXT
        });
        self.0 = fits.then(|| std::sync::Arc::new(AdmittedRankMemo {
            query: query.to_owned(),
            rows: ids.iter().copied().zip(rows).map(|(id, (title, aliases, installed))|
                (id, (*title).to_owned(), aliases.iter().map(|s| (*s).to_owned()).collect(), *installed)
            ).collect(),
            order: std::sync::Arc::clone(&order),
        }));
        order
    }
}

#[cfg(test)]
mod admitted_rank_cache_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn search_rank_memo_reuses_live_equal_rows_but_not_equal_titles_with_new_identity() {
        use AdmittedRankId::*;
        let mut memo = AdmittedRankCache::default();
        let names: Vec<_> = (0..4096).map(|index| format!("星海 Station {index:05}")).collect();
        let mut rows: Vec<_> = names.iter().map(|s| (s.as_str(), vec![], false)).collect();
        rows[0] = ("同名", vec!["Blue"], false);
        rows[1] = ("同名", vec!["Blue"], false);
        rows[2] = ("同名", vec!["Blue"], false);
        rows[3] = ("同名", vec!["Blue"], false);
        let mut ids: Vec<_> = (1..=4096).map(Library).collect();
        ids[0] = Library(7);
        ids[1] = Store(7);
        ids[2] = Friend(7);
        ids[3] = Shortcut(egui::Id::new(7));
        ids[6] = Library(9000);
        let passes = Cell::new(0);
        let run = |memo: &mut AdmittedRankCache, query, ids: &[AdmittedRankId], rows: &[AdmittedRankInput<'_>]| {
            memo.order(query, ids, rows, || {
                passes.set(passes.get() + 1);
                (0..rows.len()).collect()
            })
        };
        let first = run(&mut memo, "Blue", &ids, &rows);
        for _ in 0..64 {
            let live_rows = rows.clone();
            let order = run(&mut memo, "Blue", &ids, &live_rows);
            assert!(std::sync::Arc::ptr_eq(&first, &order));
        }
        assert_eq!(passes.get(), 1);
        // Reorder same display text across identity domains, then change
        // installed status and actual alias. None may reuse the old ordinal.
        ids.swap(0, 1);
        let _ = run(&mut memo, "Blue", &ids, &rows);
        rows[1].2 = true;
        let _ = run(&mut memo, "Blue", &ids, &rows);
        rows[1].1 = vec!["蓝", "Blue"];
        let _ = run(&mut memo, "Blue", &ids, &rows);
        let _ = run(&mut memo, "蓝", &ids, &rows);
        let _ = run(&mut memo, "蓝", &ids[..4095], &rows[..4095]);
        memo.clear();
        let _ = run(&mut memo, "蓝", &ids[..4095], &rows[..4095]);
        assert_eq!(passes.get(), 7);
    }

    #[test]
    fn cached_rank_swaps_reorder_fresh_cards_and_refresh_when_query_or_rows_change() {
        use AdmittedRankId::*;
        let mut memo = AdmittedRankCache::default();
        let ids = [Library(1), Store(1), Friend(1), Library(2), Store(2)];
        let rows = [("Blue", vec![], false), ("Blue", vec![], false),
            ("Blue", vec![], false), ("Blue", vec![], false), ("Blue", vec![], false)];
        let first = memo.order("Blue", &ids, &rows, || vec![2, 4, 1, 3, 0]);
        let same = memo.order("Blue", &ids, &rows, || panic!("identical reply must not rank again"));
        assert!(std::sync::Arc::ptr_eq(&first, &same));
        let mut post_reply = [10, 20, 30, 40, 50];
        same.apply(&mut post_reply);
        assert_eq!(post_reply, [30, 50, 20, 40, 10]);
        let shortened = memo.order("B", &ids, &rows, || vec![4, 3, 2, 1, 0]);
        let mut new_titles = [10, 20, 30, 40, 50];
        shortened.apply(&mut new_titles);
        assert_eq!(new_titles, [50, 40, 30, 20, 10]);
        memo.clear();
        assert!(!std::sync::Arc::ptr_eq(&shortened, &memo.order("B", &ids, &rows, || (0..5).collect())));
    }

    #[test]
    fn rank_cache_refuses_over_budget_without_hiding_live_rows() {
        let large = "x".repeat(AdmittedRankCache::MAX_TEXT + 1);
        let mut memo = AdmittedRankCache::default();
        let passes = Cell::new(0);
        for _ in 0..2 {
            let order = memo.order("x", &[AdmittedRankId::Library(1)], &[(large.as_str(), vec![], true)], || {
                passes.set(passes.get() + 1);
                vec![0]
            });
            let mut fresh = [0];
            order.apply(&mut fresh);
            assert_eq!(fresh, [0]);
        }
        assert_eq!(passes.get(), 2);
        assert!(memo.0.is_none());
    }
}