//! Family controls and PIN settings.
use super::*;

impl SettingsState {
    pub(in crate::bigpicture) fn restore_pin_row(&mut self, section: usize, row: Id) -> bool {
        if self.section != section { return false; }
        self.last_focus = Some(row);
        true
    }
}

#[derive(Clone, Copy)]
enum FamilyPinActions {
    Set,
    Manage,
    Unlock,
}

impl FamilyPinActions {
    fn from_state(configured: bool, state: family_pin::PinLockState) -> Self {
        match (configured, state) {
            (false, _) => Self::Set,
            (true, family_pin::PinLockState::Unlocked) => Self::Manage,
            (true, _) => Self::Unlock,
        }
    }

    fn return_row(self, section: usize, prefix: &str, requested: Id) -> Id {
        let [set, lock, unlock, remove] = ["set", "lock", "unlock", "remove"]
            .map(|suffix| family_pin_row_id(section, prefix, suffix));
        if ![set, lock, unlock, remove].contains(&requested) {
            // Other openers (e.g. the wake policy toggle) keep their stable ID.
            return requested;
        }
        match self {
            Self::Set => set,
            Self::Manage if [set, lock, remove].contains(&requested) => requested,
            Self::Manage => lock,
            Self::Unlock => unlock,
        }
    }
}

fn family_pin_row_id(section: usize, prefix: &str, suffix: &str) -> Id {
    Id::unique(("bp-set-row", section, format!("{prefix}-{suffix}").as_str()))
}

impl BigPicture {
    pub(in crate::bigpicture) fn restore_family_pin_focus(
        &mut self, section: usize, requested: Id, ctrl: &family_pin::PinLockController,
    ) -> bool {
        self.restore_family_pin_focus_for(section, requested, PinWitness::observe(ctrl))
    }

    fn restore_family_pin_focus_for(
        &mut self, section: usize, requested: Id, witness: PinWitness,
    ) -> bool {
        if self.page() != Page::Settings || witness.mandatory
            || !personal_pin_scope_current(self.pin_session_scope)
        {
            return false;
        }
        let row = match section {
            ACCOUNT | SECURITY => {
                let prefix = if section == ACCOUNT { "acct-pin" } else { "sec-pin" };
                FamilyPinActions::from_state(witness.configured, witness.state)
                    .return_row(section, prefix, requested)
            }
            _ => requested,
        };
        if !self.settings.restore_pin_row(section, row) {
            return false;
        }
        self.focus.current = Some(row);
        self.focus.by_pointer = false;
        true
    }
}

fn remember_family_entry(bp: &mut BigPicture) {
    let row = Id::unique(("bp-set-row", bp.settings.section, "family-manage"));
    bp.focus.current = Some(row);
    bp.settings.last_focus = Some(row);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettingsOrigin {
    scope: Option<family_pin::PinSessionScope>,
    section: usize,
    visit: u64,
    in_game: bool,
    generation: u64,
}

impl SettingsOrigin {
    fn capture(bp: &BigPicture) -> Self {
        Self { scope: bp.pin_session_scope, section: bp.settings.section,
            visit: bp.page_focus_epoch, in_game: bp.in_game(),
            generation: personal_action_generation() }
    }

    fn same_visit(self, bp: &BigPicture, state: &client::State, demo: bool) -> bool {
        let actual = family_pin::PinSessionScope::new(crate::offline_ui::session_owner(state), state.launch_epoch);
        !demo && self.generation != u64::MAX && self.scope.is_some()
            && actual == self.scope && self == Self::capture(bp)
    }

    fn current(self, bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> bool {
        personal_settings_front(bp, f, ctx, self.section)
            && self.same_visit(bp, &f.app.state, f.app.demo)
            && personal_scope(&f.app.state) == self.scope
    }
}

pub(super) fn personal_settings_front(bp: &BigPicture, f: &Frame, ctx: &egui::Context, section: usize) -> bool {
    bp.active && bp.page() == Page::Settings && bp.settings.section == section && !f.app.exiting
        && !f.app.login.cancelling && f.app.login.signing_in.is_none()
        && bp.menu.is_none() && bp.quick_access.is_none() && !bp.pin_modal_open() && !bp.osk_open()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open() && !bp.launch_dialog
        && !bp.guide_chord_sheet && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && !ctx.input(|input| input.key_pressed(egui::Key::Escape))
        && crate::bigpicture::handoff::focused(ctx)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PinWitness {
    configured: bool,
    state: family_pin::PinLockState,
    policy: family_pin::LockScreenPolicy,
    mandatory: bool,
}
impl PinWitness {
    fn observe(ctrl: &family_pin::PinLockController) -> Self {
        Self { configured: ctrl.is_configured(), state: ctrl.state(), policy: ctrl.policy(),
            mandatory: ctrl.mandatory_required() }
    }
    fn current(self, ctrl: &family_pin::PinLockController) -> bool {
        !self.mandatory && self == Self::observe(ctrl)
    }
}

fn stale_security(f: &mut Frame, ctx: &egui::Context) {
    f.actions.push(Action::Toast(t!("Settings changed or could not be saved. Go back and reopen.").into()));
    ctx.request_repaint();
}

fn pin_row_action(prefix: &str, key: &str, next: &str, purpose: crate::bigpicture::pin_modal::PinModalPurpose,
    origin: SettingsOrigin, witness: PinWitness) -> Act {
    let from = format!("{prefix}-{key}");
    let to = format!("{prefix}-{next}");
    act(move |bp, f, ctx| {
        if !origin.current(bp, f, ctx) { stale_security(f, ctx); return; }
        let Some(owner) = origin.scope.map(|scope| scope.owner) else { return };
        let ctrl = bp.pin_controller_mut();
        ctrl.bind_session_owner(Some(owner));
        ctrl.tick(net_diag::current_unix_secs().unwrap_or(0));
        if !witness.current(ctrl) { stale_security(f, ctx); return; }
        let section = bp.settings.section;
        let opener = Id::unique(("bp-set-row", section, from.as_str()));
        let successor = Id::unique(("bp-set-row", section, to.as_str()));
        bp.focus.current = Some(opener);
        bp.settings.last_focus = Some(opener);
        bp.open_pin_modal(purpose, net_diag::current_unix_secs().unwrap_or(0));
        if let Some(modal) = bp.pin_modal.as_mut() {
            modal.remember_settings_row(owner, section, opener, successor);
            preserve_security_pin_opener(ctx, section, &from);
        }
    })
}

pub(super) fn family_readout_rows(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context) -> Vec<Row> {
    retire_personal_focus_on_render(bp);
    let now = FamilyReceiptStamp::now();
    if f.app.demo || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings) {
        bp.settings.family_readout.revoke();
        let reason = if f.app.demo { t!("Unavailable in Demo mode") }
            else { t!("Restricted by Family View PIN") };
        return vec![
            Row::Info { label: t!("Manage your Steam Family").into(), value: reason.into() },
            Row::Info { label: t!("Family data").into(), value: reason.into() },
        ];
    }
    let origin = SettingsOrigin::capture(bp);
    let account = family_action_session(&f.app.state)
        .filter(|_| origin.same_visit(bp, &f.app.state, f.app.demo)
            && personal_scope(&f.app.state) == origin.scope);
    if account.is_none() {
        bp.settings.family_readout.revoke();
        let reason = super::family_readout::family_unavailable_reason(&f.app.state);
        return vec![
            Row::Info { label: t!("Manage your Steam Family").into(), value: reason.into() },
            Row::Info { label: t!("Family data").into(), value: reason.into() },
        ];
    }
    if bp.in_game() {
        let mut rows = bp.settings.family_readout.rows(ctx, &f.app.state, now);
        rows.insert(0, Row::Info { label: t!("Manage your Steam Family").into(),
            value: t!("Available in the launcher").into() });
        return rows;
    }
    if account.is_some() {
        bp.settings.family_readout.submit_refresh(&f.app.state, now, false, |request|
            f.app.client.try_load_settings_family(&f.app.state, request, i18n::language().steam_name().to_owned()));
    }
    let mut rows = bp.settings.family_readout.rows(ctx, &f.app.state, now);
    // Neither navigation nor an explicit refresh is a management mutation.
    if let Some(session) = account {
        // The management page owns its own fresh receipt and mutation/role
        // checks, including creation and invitation acceptance for non-members.
        // A stale action from another login cannot navigate into it.
        rows.insert(0, action_row("family-manage", icons::USERS, t!("Manage your Steam Family"),
            act(move |bp, f, ctx| {
                if !bp.in_game() && origin.current(bp, f, ctx)
                    && family_action_session(&f.app.state) == Some(session)
                    && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings) {
                    remember_family_entry(bp);
                    bp.open(Page::Embedded("bp-family-management".into(), None), f.now);
                } else { stale_security(f, ctx); }
            })));
    }
    if let Some(session) = account {
        if let Some(wait) = bp.settings.family_readout.manual_wait(session.0, now) {
            ctx.request_repaint_after(wait);
            rows.insert(1, Row::Info { label: t!("Refresh Steam Family").into(), value: t!("Refresh available shortly").into() });
            return rows;
        }
        rows.insert(1, action_row("family-refresh", icons::REFRESH, t!("Refresh Steam Family"),
            act(move |bp, f, ctx| {
                if !bp.in_game() && origin.current(bp, f, ctx)
                    && !bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
                    && family_action_session(&f.app.state) == Some(session)
                    && bp.settings.family_readout.submit_refresh(&f.app.state, FamilyReceiptStamp::now(), true,
                        |request| f.app.client.try_load_settings_family(&f.app.state, request, i18n::language().steam_name().to_owned())) {
                } else { stale_security(f, ctx); }
            })));
    }
    rows
}

/// A local presentation receipt, not an authentication or PIN grant.
/// State intentionally leaves a same-account persona/epoch in memory during
/// LoggedIn -> LaunchEpoch. Hide those fields until the admitted new scope,
/// and require a new owner-specific persona / wallet event for its values.
#[derive(Default)]
struct PersonalPresentation {
    floor: u64,
    scope: Option<family_pin::PinSessionScope>,
    persona: Option<(String, model::PersonaState)>,
    wallet: Option<(i64, i32)>,
    link: Option<client::Link>,
}

#[derive(Default)]
struct PersonalPresentationChange {
    identity: bool,
    account_readout: bool,
}

impl PersonalPresentation {
    fn raw_scope(state: &client::State) -> Option<family_pin::PinSessionScope> {
        family_pin::PinSessionScope::new(crate::offline_ui::session_owner(state), state.launch_epoch)
    }

    fn scope_for(&self, state: &client::State) -> Option<family_pin::PinSessionScope> {
        let scope = Self::raw_scope(state)?;
        (self.scope == Some(scope)).then_some(scope)
    }

    fn persona_current(&self, state: &client::State) -> bool {
        let Some(scope) = self.scope_for(state) else { return false };
        !matches!(state.link, client::Link::Reconnecting { .. })
            && state.me().is_some_and(|me| me.steam_id == scope.owner
                && self.persona.as_ref().is_some_and(|(name, presence)|
                    *name == me.name && *presence == me.state))
    }

    fn wallet_current(&self, state: &client::State) -> bool {
        self.scope_for(state).is_some() && state.online()
            && self.wallet.is_some_and(|(balance, currency)|
                state.wallet == Some((balance, currency))
                    && state.market_currency() == Some(currency))
    }

    fn observe(&mut self, state: &client::State, event: &client::Event) -> PersonalPresentationChange {
        use client::Event;
        if matches!(event, Event::Connecting | Event::LoggedIn { .. } | Event::LoggedOut { .. }
            | Event::ConnectionError { .. } | Event::LoginFailed(_) | Event::LoginCancelled) {
            self.floor = self.floor.max(state.launch_epoch);
            self.scope = None;
            self.persona = None;
            self.wallet = None;
            self.link = Some(state.link);
            return PersonalPresentationChange { identity: true, account_readout: false };
        }
        match event {
            Event::LaunchEpoch { owner, epoch } => {
                let expected = family_pin::PinSessionScope::new(Some(*owner), *epoch);
                if *epoch > self.floor && expected.is_some() && Self::raw_scope(state) == expected {
                    self.floor = *epoch;
                    self.scope = expected;
                    self.persona = None;
                    self.wallet = None;
                    self.link = Some(state.link);
                    return PersonalPresentationChange { identity: true, account_readout: false };
                }
            }
            Event::Link(link) => {
                if self.link != Some(*link) {
                    self.wallet = None;
                    // A confirmed offline owner may keep its current profile
                    // name, but reconnecting or a fresh online link cannot
                    // reuse prior presence/readback.
                    if *link != client::Link::Offline { self.persona = None; }
                }
                self.link = Some(*link);
            }
            Event::Personas(list) => {
                if let Some(scope) = self.scope_for(state)
                    && list.iter().any(|persona| persona.steam_id == scope.owner)
                {
                    // A late payload while reconnecting is not a fresh
                    // presentation for that owner. In particular, going
                    // Offline afterward must not make it visible again.
                    let next = (!matches!(state.link, client::Link::Reconnecting { .. }))
                        .then(|| state.me())
                        .flatten()
                        .filter(|me| me.steam_id == scope.owner);
                    let changed = match (self.persona.as_ref(), next) {
                        (Some((name, presence)), Some(me)) => *name != me.name || *presence != me.state,
                        (None, None) => false,
                        _ => true,
                    };
                    if changed {
                        self.persona = next.map(|me| (me.name.clone(), me.state));
                        return PersonalPresentationChange { identity: false, account_readout: true };
                    }
                }
            }
            Event::Wallet { balance, currency, .. } => {
                if self.scope_for(state).is_some() {
                    let next = (state.online() && state.market_currency() == Some(*currency)
                        && state.wallet == Some((*balance, *currency))).then_some((*balance, *currency));
                    if self.wallet != next {
                        self.wallet = next;
                        return PersonalPresentationChange { identity: false, account_readout: true };
                    }
                }
            }
            _ => {}
        }
        PersonalPresentationChange::default()
    }
}

thread_local! {
    static PERSONAL_PRESENTATION: std::cell::RefCell<PersonalPresentation> =
        std::cell::RefCell::new(PersonalPresentation::default());
}

pub(super) fn personal_scope(state: &client::State) -> Option<family_pin::PinSessionScope> {
    PERSONAL_PRESENTATION.with(|slot| slot.borrow().scope_for(state))
}

fn personal_pin_scope_current(scope: Option<family_pin::PinSessionScope>) -> bool {
    scope.is_some() && PERSONAL_PRESENTATION.with(|slot| slot.borrow().scope == scope)
}

pub(super) fn personal_persona_current(state: &client::State) -> bool {
    PERSONAL_PRESENTATION.with(|slot| slot.borrow().persona_current(state))
}

pub(super) fn personal_wallet_current(state: &client::State) -> bool {
    PERSONAL_PRESENTATION.with(|slot| slot.borrow().wallet_current(state))
}

thread_local! {
    // A presentation-only lease, separate from PIN verification and Family mutations.
    static FAMILY_ACTION_LINK: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

fn retire_family_actions(event: &client::Event) {
    use client::Event;
    if matches!(event, Event::Link(_) | Event::Connecting | Event::LoggedIn { .. }
        | Event::LoggedOut { .. } | Event::ConnectionError { .. } | Event::LoginFailed(_) | Event::LoginCancelled)
    {
        FAMILY_ACTION_LINK.with(|generation| generation.set(generation.get().saturating_add(1)));
    }
}

pub(super) fn personal_action_generation() -> u64 {
    FAMILY_ACTION_LINK.with(std::cell::Cell::get)
}

// Online account actions must survive neither a relogin nor a reconnect with the same epoch.
fn family_action_session(state: &client::State) -> Option<(model::SteamId, u64, u64)> {
    let generation = personal_action_generation();
    client::family::viewer(state)
        .filter(|_| state.online() && state.launch_epoch != 0 && generation != u64::MAX)
        .map(|owner| (owner, state.launch_epoch, generation))
}

#[derive(Clone, Copy)]
enum FamilyChange { Lock, Wake, Login, DesktopSwitch, Restrict }

fn apply_family_change(
    ctrl: &mut family_pin::PinLockController,
    change: FamilyChange,
    save: impl FnOnce(&family_pin::PinLockController) -> std::io::Result<()>,
) -> Option<Action> {
    // Apply to this session first. A write failure must never undo the lock
    // or quietly present the in-memory policy as durable.
    let mut policy = ctrl.policy();
    let setting = match change {
        FamilyChange::Lock => { ctrl.lock(); None }
        FamilyChange::Wake => Some(&mut policy.lock_on_wake),
        FamilyChange::Login => Some(&mut policy.lock_on_login),
        FamilyChange::DesktopSwitch => Some(&mut policy.lock_on_desktop_switch),
        FamilyChange::Restrict => Some(&mut policy.restrict_store_and_settings),
    };
    if let Some(setting) = setting {
        let relaxing = *setting;
        if relaxing && ctrl.is_configured() && !matches!(ctrl.state(), family_pin::PinLockState::Unlocked) {
            return Some(Action::Toast(t!("Restricted by Family View PIN").into()));
        }
        *setting = !*setting;
        if relaxing {
            // Persist only a candidate. The live policy never becomes weaker
            // while the write is pending or if it fails.
            let mut candidate = ctrl.clone();
            candidate.set_policy(policy);
            return match save(&candidate) {
                Ok(()) => { ctrl.set_policy(policy); None }
                Err(_) => {
                    // A failed relaxation must not leave a live verification grant.
                    ctrl.lock();
                    Some(Action::Toast(t!("Could not save this change. Protection remains on.").into()))
                }
            };
        }
        ctrl.set_policy(policy);
    }
    match save(ctrl) {
        Err(_) => Some(Action::Toast(t!("This Family View change is active for this session only. It could not be saved.").into())),
        Ok(()) if matches!(change, FamilyChange::Lock) => Some(Action::Toast(t!("Lock Family View").into())),
        Ok(()) => None,
    }
}

// Policy flags survive PIN removal, but without a configured PIN they do not
// enforce anything. The root switches show the effective protection, not the
// dormant preferences. Setting up a PIN stays in the existing authenticated
// modal; neither opening nor cancelling it writes a policy.
fn effective_policy(configured: bool, policy: family_pin::LockScreenPolicy, change: FamilyChange) -> bool {
    configured && match change {
        FamilyChange::Wake => policy.lock_on_wake,
        FamilyChange::Login => policy.lock_on_login,
        // Store/Settings restriction is also enforced by DesktopSwitch.
        FamilyChange::DesktopSwitch => policy.lock_on_desktop_switch || policy.restrict_store_and_settings,
        FamilyChange::Restrict => policy.restrict_store_and_settings,
        FamilyChange::Lock => false,
    }
}

fn policy_toggle_enabled(configured: bool, state: family_pin::PinLockState,
    policy: family_pin::LockScreenPolicy, change: FamilyChange) -> bool {
    // Turning off the desktop switch alone cannot relax the independent
    // Store/Settings policy. The visible control explains which policy owns it.
    if configured && matches!(change, FamilyChange::DesktopSwitch) && policy.restrict_store_and_settings {
        return false;
    }
    !effective_policy(configured, policy, change) || state == family_pin::PinLockState::Unlocked
}

fn policy_row(prefix: &str, suffix: &str, label: &str, note: &str,
    configured: bool, state: family_pin::PinLockState, policy: family_pin::LockScreenPolicy,
    change: FamilyChange, origin: SettingsOrigin, witness: PinWitness) -> Row {
    let on = effective_policy(configured, policy, change);
    let enabled = !witness.mandatory && policy_toggle_enabled(configured, state, policy, change);
    let note = if !configured {
        t!("Set Family View PIN")
    } else if matches!(change, FamilyChange::DesktopSwitch) && policy.restrict_store_and_settings {
        t!("Restrict Store & Settings in Family View")
    } else if !enabled {
        t!("Unlock Family View")
    } else {
        note
    };
    toggle_enabled(format!("{prefix}-{suffix}"), label, note, on, enabled,
        family_policy_action(prefix, suffix, change, origin, witness))
}

fn family_policy_action(prefix: &str, suffix: &str, change: FamilyChange,
    origin: SettingsOrigin, witness: PinWitness) -> Act {
    let key = format!("{prefix}-{suffix}");
    act(move |bp, f, ctx| {
        if !origin.current(bp, f, ctx) { stale_security(f, ctx); return; }
        let Some(owner) = origin.scope.map(|scope| scope.owner) else { return };
        let ctrl = bp.pin_controller_mut();
        ctrl.bind_session_owner(Some(owner));
        ctrl.tick(net_diag::current_unix_secs().unwrap_or(0));
        let policy = ctrl.policy();
        if !witness.current(ctrl) || !policy_toggle_enabled(ctrl.is_configured(), ctrl.state(), policy, change) {
            stale_security(f, ctx); return;
        }
        if !ctrl.is_configured() {
            // Configure first; do not commit a policy on cancel or claim an
            // inactive flag is protection. If this preference was disabled
            // before PIN removal, the user can enable it after setup.
            let section = bp.settings.section;
            let opener = Id::unique(("bp-set-row", section, key.as_str()));
            bp.focus.current = Some(opener);
            bp.settings.last_focus = Some(opener);
            bp.open_pin_modal(crate::bigpicture::pin_modal::PinModalPurpose::ConfigureNew,
                net_diag::current_unix_secs().unwrap_or(0));
            if let Some(modal) = bp.pin_modal.as_mut() {
                modal.remember_settings_row(owner, section, opener, opener);
                preserve_security_pin_opener(ctx, section, &key);
            }
            return;
        }
        if let Some(notice) = apply_family_change(ctrl, change, family_pin::PinLockController::save_to_disk) {
            f.actions.push(notice);
        }
    })
}

fn family_change(change: FamilyChange, origin: SettingsOrigin, witness: PinWitness) -> Act {
    act(move |bp, f, ctx| {
        if !origin.current(bp, f, ctx) { stale_security(f, ctx); return; }
        let Some(owner) = origin.scope.map(|scope| scope.owner) else { return };
        let ctrl = bp.pin_controller_mut();
        ctrl.bind_session_owner(Some(owner));
        ctrl.tick(net_diag::current_unix_secs().unwrap_or(0));
        if !witness.current(ctrl) { stale_security(f, ctx); return; }
        if let Some(notice) = apply_family_settings_change(bp, change, origin, family_pin::PinLockController::save_to_disk) {
            f.actions.push(notice);
        }
    })
}

fn apply_family_settings_change(
    bp: &mut BigPicture, change: FamilyChange, origin: SettingsOrigin,
    save: impl FnOnce(&family_pin::PinLockController) -> std::io::Result<()>,
) -> Option<Action> {
    let ctrl = bp.pin_controller_mut();
    let notice = apply_family_change(ctrl, change, save);
    if matches!(change, FamilyChange::Lock) {
        let after = PinWitness::observe(ctrl);
        let prefix = if origin.section == ACCOUNT { "acct-pin" } else { "sec-pin" };
        let previous = family_pin_row_id(origin.section, prefix, "lock");
        bp.restore_family_pin_focus_for(origin.section, previous, after);
    }
    notice
}

// Presentation only: an untrusted clock cannot justify a numeric countdown.
// Use the controller's existing maximum cooldown, not a second policy timer.
fn family_pin_status(configured: bool, state: family_pin::PinLockState, now_secs: Option<u64>) -> String {
    match (configured, state) {
        (false, _) => t!("Not configured").to_owned(),
        (true, family_pin::PinLockState::Locked) => t!("PIN configured · Locked").to_owned(),
        (true, family_pin::PinLockState::Unlocked) => t!("PIN configured · Unlocked").to_owned(),
        (true, family_pin::PinLockState::CooldownUntil(until)) => {
            let remaining = now_secs.and_then(|now| until.checked_sub(now)).filter(|&secs| {
                secs > 0 && family_pin::cooldown_secs_for_failures(u32::MAX)
                    .is_some_and(|max| secs <= max)
            });
            if let Some(secs) = remaining {
                t!("Too many incorrect attempts. Try again in {secs}s.", secs = secs)
            } else {
                format!("{} · {}: {}", t!("PIN configured · Locked"), t!("Countdown timer"), t!("Unavailable"))
            }
        }
    }
}

/// This is a read-only explanation, not an expiry or an authentication
/// grant. Desktop mode is an access gate, not an automatic relock trigger.
fn family_relock_hint(witness: PinWitness, current_scope: bool) -> Option<String> {
    if !current_scope || witness.mandatory || !witness.configured
        || witness.state != family_pin::PinLockState::Unlocked {
        return None;
    }
    let mut conditions = vec![t!("Lock Family View"), t!("Session or account changes")];
    if witness.policy.lock_on_wake { conditions.push(t!("Lock on wake from sleep")); }
    if witness.policy.lock_on_login { conditions.push(t!("Lock on startup / sign-in")); }
    Some(conditions.join("; "))
}

pub(super) fn family_pin_rows(bp: &mut BigPicture, key_prefix: &str) -> Vec<Row> {
    family_pin_rows_at(bp, key_prefix, net_diag::current_unix_secs())
}

fn family_pin_rows_at(bp: &mut BigPicture, key_prefix: &str, now_secs: Option<u64>) -> Vec<Row> {
    retire_personal_focus_on_render(bp);
    let restricted = bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Settings)
        || bp.is_surface_pin_restricted(family_pin::RestrictedSurface::Store);
    let origin = SettingsOrigin::capture(bp);
    let live = bp.active;
    if live && !personal_pin_scope_current(origin.scope) {
        // Do not bind a retained owner or expose an old owner cooldown while
        // the new authenticated session is still loading. The root PIN
        // controller continues enforcing device and mandatory protection.
        return vec![
            Row::Info { label: t!("Family View PIN").into(), value: t!("Unavailable").into() },
            Row::Info { label: t!("Local PIN settings").into(), value:
                if restricted { t!("Restricted by Family View PIN") } else { t!("Unavailable") }.into() },
        ];
    }
    let pin_ctrl = bp.pin_controller_mut();
    if live { pin_ctrl.bind_session_owner(origin.scope.map(|scope| scope.owner)); }
    // Preserve the existing security clock input and state transitions.
    pin_ctrl.tick(now_secs.unwrap_or(0));
    let witness = PinWitness::observe(pin_ctrl);
    let pin_configured = pin_ctrl.is_configured();
    let pin_state = pin_ctrl.state();
    let pin_policy = pin_ctrl.policy();
    let mut pin_status = family_pin_status(pin_configured, pin_state, now_secs);
    if restricted {
        pin_status.push_str(&format!(" · {}", t!("Restricted by Family View PIN")));
    }

    // Keep the existing status row and its stable identity: the native
    // Security disclosure expects that one row, including when collapsed.
    if let Some(hint) = family_relock_hint(witness, live && origin.scope.is_some()) {
        pin_status.push_str(&format!("\n{}: {hint}", t!("Current session relocks on")));
    }
    let mut rows = vec![Row::Info {
        label: t!("Family View PIN").into(),
        value: pin_status,
    }];
    // Active product surfaces without a current authenticated scope cannot
    // make a mutation. Inactive row projections may retain shape for layout,
    // but their captured None scope can never authorize an action.
    if live && (origin.scope.is_none() || witness.mandatory) {
        rows.push(Row::Info { label: t!("Local PIN settings").into(), value: t!("Unavailable").into() });
        return rows;
    }

    match FamilyPinActions::from_state(pin_configured, pin_state) {
        FamilyPinActions::Set => rows.push(Row::Button {
            key: format!("{key_prefix}-set"),
            icon: icons::KEY,
            label: t!("Set Family View PIN").into(),
            danger: false,
            checked: false,
            act: pin_row_action(key_prefix, "set", "set", crate::bigpicture::pin_modal::PinModalPurpose::ConfigureNew, origin, witness),
        }),
        FamilyPinActions::Manage => {
            rows.push(Row::Button {
                key: format!("{key_prefix}-lock"),
                icon: icons::LOCK,
                label: t!("Lock Family View").into(),
                danger: false,
                checked: false,
                act: family_change(FamilyChange::Lock, origin, witness),
            });
            rows.push(Row::Button {
                key: format!("{key_prefix}-set"),
                icon: icons::KEY,
                label: t!("Set Family View PIN").into(),
                danger: false,
                checked: false,
                act: pin_row_action(key_prefix, "set", "set", crate::bigpicture::pin_modal::PinModalPurpose::ConfigureNew, origin, witness),
            });
            rows.push(Row::Button {
                key: format!("{key_prefix}-remove"),
                icon: icons::TRASH,
                label: t!("Remove PIN").into(),
                danger: true,
                checked: false,
                act: pin_row_action(key_prefix, "remove", "set", crate::bigpicture::pin_modal::PinModalPurpose::VerifyToDisable, origin, witness),
            });
        }
        FamilyPinActions::Unlock => rows.push(Row::Button {
            key: format!("{key_prefix}-unlock"),
            icon: icons::LOCK_SIMPLE,
            label: t!("Unlock Family View").into(),
            danger: false,
            checked: false,
            act: pin_row_action(key_prefix, "unlock", "lock", crate::bigpicture::pin_modal::PinModalPurpose::Unlock, origin, witness),
        }),
    }

    rows.extend([
        policy_row(key_prefix, "wake", t!("Lock on wake from sleep"),
            t!("Require your Family View PIN after waking the handheld from sleep."),
            pin_configured, pin_state, pin_policy, FamilyChange::Wake, origin, witness),
        policy_row(key_prefix, "login", t!("Lock on startup / sign-in"),
            t!("Require PIN before entering Big Picture on startup or sign-in."),
            pin_configured, pin_state, pin_policy, FamilyChange::Login, origin, witness),
        policy_row(key_prefix, "desktop", t!("Lock when switching to Desktop Mode"),
            t!("Protect switching out of Game Mode with your Lock Screen PIN."),
            pin_configured, pin_state, pin_policy, FamilyChange::DesktopSwitch, origin, witness),
        policy_row(key_prefix, "restrict", t!("Restrict Store & Settings in Family View"),
            t!("Require PIN unlock to access Store purchases and system settings."),
            pin_configured, pin_state, pin_policy, FamilyChange::Restrict, origin, witness),
    ]);

    rows
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    fn failed_save(_: &family_pin::PinLockController) -> std::io::Result<()> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }

    fn assert_session_only(notice: Option<Action>) {
        assert!(matches!(notice, Some(Action::Toast(text)) if text == t!("This Family View change is active for this session only. It could not be saved.")));
    }

    #[test]
    fn c03_security_policy_save_failure_preserves_active_lock_and_surfaces_receipt() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("1357").unwrap());
        let mut policy = ctrl.policy();
        policy.restrict_store_and_settings = true;
        ctrl.set_policy(policy);
        let notice = apply_family_change(&mut ctrl, FamilyChange::Restrict, failed_save);
        assert!(matches!(notice, Some(Action::Toast(text)) if text == t!("Could not save this change. Protection remains on.")));
        assert_eq!(ctrl.policy(), policy);
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
        assert!(!ctrl.can_access_surface(family_pin::RestrictedSurface::Settings));
        assert_session_only(apply_family_change(&mut ctrl, FamilyChange::Lock, failed_save));
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
    }

    #[test]
    fn lock_stays_enforced_and_warns_if_saving_fails() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        assert_eq!(ctrl.state(), family_pin::PinLockState::Unlocked);
        assert_session_only(apply_family_change(&mut ctrl, FamilyChange::Lock, failed_save));
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
        assert!(!ctrl.can_access_surface(family_pin::RestrictedSurface::Store));
        assert!(!ctrl.can_access_surface(family_pin::RestrictedSurface::Settings));
    }

    #[test]
    fn m29r_pin_family_settings_recovers_visible_rows_after_relock() {
        use crate::bigpicture::pin_modal::{PinLockModal, PinModalOutcome, PinModalPurpose};
        use family_pin::{PinCode, PinLockState};

        let scope = family_pin::PinSessionScope::new(Some(7), 3);
        let previous = PERSONAL_PRESENTATION.with(|slot| std::mem::replace(
            &mut *slot.borrow_mut(), PersonalPresentation { scope, ..Default::default() }));
        let mut bp = BigPicture { active: true, pin_session_scope: scope, ..Default::default() };
        let scratch = tempfile::tempdir().unwrap();
        let blocker = scratch.path().join("not-a-directory");
        std::fs::write(&blocker, b"fixture").unwrap();

        for (section, prefix) in [(ACCOUNT, "acct-pin"), (SECURITY, "sec-pin")] {
            bp.open_settings_at(section, 0.5);
            bp.pin_session_scope = scope;
            let row = |suffix| family_pin_row_id(section, prefix, suffix);
            let unlock = row("unlock");
            let mut ctrl = family_pin::PinLockController::unconfigured();
            ctrl.bind_session_owner(scope.map(|scope| scope.owner));
            ctrl.set_pin(&PinCode::from_digits("2468").unwrap());
            assert_eq!(ctrl.state(), PinLockState::Unlocked);
            let assert_live_focus = |bp: &mut BigPicture, expected: Id| {
                assert_eq!(bp.focus.current, Some(expected));
                assert_eq!(bp.settings.last_focus, Some(expected));
                assert!(!bp.focus.by_pointer);
                let rows = family_pin_rows_at(bp, prefix, Some(100));
                assert!(rows.iter().any(|entry| matches!(entry, Row::Button { key, .. }
                    if Id::unique(("bp-set-row", section, key.as_str())) == expected)));
            };

            for (purpose, opener) in [
                (PinModalPurpose::VerifyToDisable, row("remove")),
                (PinModalPurpose::ConfigureNew, row("set")),
            ] {
                let mut attempt = ctrl.clone();
                bp.pin_controller = Some(attempt.clone());
                let mut modal = PinLockModal::open(purpose, 100);
                modal.remember_settings_row(7, section, opener, row("set"));
                assert!(bp.restore_family_pin_focus(section, opener, &attempt));
                assert_live_focus(&mut bp, opener);
                bp.focus.by_pointer = true;

                if purpose == PinModalPurpose::ConfigureNew {
                    modal.set_persist_path(blocker.join("family_pin.json"));
                }
                let passes = if purpose == PinModalPurpose::ConfigureNew { 2 } else { 1 };
                for _ in 0..passes {
                    for _ in 0..family_pin::MIN_PIN_LEN {
                        assert!(modal.push_digit(9, &attempt, 100));
                    }
                    assert_eq!(modal.submit(&mut attempt, 100), PinModalOutcome::Pending);
                }
                assert_eq!(attempt.state(), PinLockState::Locked);
                assert!(attempt.is_configured());
                if purpose == PinModalPurpose::VerifyToDisable {
                    assert_eq!(attempt.failed_attempts(), 1);
                }
                assert_eq!(modal.handle_back(), PinModalOutcome::Cancelled);
                bp.pin_controller = Some(attempt.clone());
                assert!(bp.restore_family_pin_focus(section, opener, &attempt));
                assert_live_focus(&mut bp, unlock);
            }

            bp.pin_controller = Some(ctrl.clone());
            assert!(bp.restore_family_pin_focus(section, row("lock"), &ctrl));
            let origin = SettingsOrigin::capture(&bp);
            assert_session_only(apply_family_settings_change(&mut bp, FamilyChange::Lock, origin, failed_save));
            assert_eq!(bp.pin_controller_mut().state(), PinLockState::Locked);
            assert_live_focus(&mut bp, unlock);

            ctrl.clear_pin();
            bp.pin_controller = Some(ctrl.clone());
            assert!(bp.restore_family_pin_focus(section, unlock, &ctrl));
            assert_live_focus(&mut bp, row("set"));
        }
        PERSONAL_PRESENTATION.with(|slot| *slot.borrow_mut() = previous);
    }

    #[test]
    fn each_policy_change_stays_active_and_warns_if_saving_fails() {
        use family_pin::LockScreenPolicy;
        let off = LockScreenPolicy { lock_on_wake: false, lock_on_login: false,
            lock_on_desktop_switch: false, restrict_store_and_settings: false };
        for (change, expected) in [
            (FamilyChange::Wake, LockScreenPolicy { lock_on_wake: true, ..off }),
            (FamilyChange::Login, LockScreenPolicy { lock_on_login: true, ..off }),
            (FamilyChange::DesktopSwitch, LockScreenPolicy { lock_on_desktop_switch: true, ..off }),
            (FamilyChange::Restrict, LockScreenPolicy { restrict_store_and_settings: true, ..off }),
        ] {
            let mut ctrl = family_pin::PinLockController::unconfigured();
            ctrl.set_policy(off);
            let notice = apply_family_change(&mut ctrl, change, |active| {
                assert_eq!(active.policy(), expected);
                failed_save(active)
            });
            assert_session_only(notice);
            assert_eq!(ctrl.policy(), expected);
        }
    }

    #[test]
    fn failed_relaxation_of_any_policy_keeps_protection() {
        use family_pin::LockScreenPolicy;
        let on = LockScreenPolicy { lock_on_wake: true, lock_on_login: true,
            lock_on_desktop_switch: true, restrict_store_and_settings: true };
        for change in [FamilyChange::Wake, FamilyChange::Login, FamilyChange::DesktopSwitch, FamilyChange::Restrict] {
            let mut ctrl = family_pin::PinLockController::unconfigured();
            ctrl.set_policy(on);
            let notice = apply_family_change(&mut ctrl, change, |candidate| {
                assert_ne!(candidate.policy(), on);
                failed_save(candidate)
            });
            assert_eq!(ctrl.policy(), on);
            assert!(matches!(notice, Some(Action::Toast(text)) if text == t!("Could not save this change. Protection remains on.")));
        }
    }

    #[test]
    fn locked_session_cannot_relax_policy_even_if_save_would_succeed() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        let before = ctrl.policy();
        ctrl.lock();
        let notice = apply_family_change(&mut ctrl, FamilyChange::Restrict, |_| panic!("must not attempt a save"));
        assert!(matches!(notice, Some(Action::Toast(text)) if text == t!("Restricted by Family View PIN")));
        assert_eq!(ctrl.policy(), before);
        assert_eq!(ctrl.state(), family_pin::PinLockState::Locked);
    }

    #[test]
    fn family_back_restores_initiating_row_and_pin_row_is_section_scoped() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open_settings_at(FAMILY_READOUT, 0.5);
        remember_family_entry(&mut bp);
        let row = Id::unique(("bp-set-row", FAMILY_READOUT, "family-manage"));
        bp.open(Page::Embedded("bp-family-management".into(), None), 1.0);
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Settings);
        assert_eq!(bp.focus.current, Some(row));
        assert!(!bp.settings.restore_pin_row(FAMILY_READOUT + 1, Id::unique("stale")));
        assert!(bp.settings.restore_pin_row(FAMILY_READOUT, row));
        assert_eq!(bp.settings.last_focus, Some(row));
    }

    #[test]
    fn pin_switches_show_enforced_state_not_dormant_policy_and_do_not_bypass_restriction() {
        use family_pin::{LockScreenPolicy, PinLockState};
        let defaults = LockScreenPolicy::default();
        for change in [FamilyChange::Wake, FamilyChange::Login, FamilyChange::DesktopSwitch, FamilyChange::Restrict] {
            assert!(!effective_policy(false, defaults, change));
            assert!(policy_toggle_enabled(false, PinLockState::Unlocked, defaults, change));
            let row = policy_row("sec-pin", "fixture", "fixture", "fixture",
                false, PinLockState::Unlocked, defaults, change,
                SettingsOrigin { scope: None, section: 0, visit: 0, in_game: false, generation: 1 },
                PinWitness { configured: false, state: PinLockState::Unlocked, policy: defaults, mandatory: false });
            assert!(matches!(row, Row::Toggle { on: false, enabled: true, .. }));
        }
        assert!(effective_policy(true, defaults, FamilyChange::Wake));
        assert!(effective_policy(true, defaults, FamilyChange::Login));
        assert!(!policy_toggle_enabled(true, PinLockState::Locked, defaults, FamilyChange::Wake));
        assert!(!policy_toggle_enabled(true, PinLockState::CooldownUntil(42), defaults, FamilyChange::Login));
        assert!(policy_toggle_enabled(true, PinLockState::Unlocked, defaults, FamilyChange::Wake));
        let restriction = LockScreenPolicy { lock_on_desktop_switch: false, restrict_store_and_settings: true, ..defaults };
        assert!(effective_policy(true, restriction, FamilyChange::DesktopSwitch));
        assert!(!policy_toggle_enabled(true, PinLockState::Unlocked, restriction, FamilyChange::DesktopSwitch));
        let direct = LockScreenPolicy { restrict_store_and_settings: false, lock_on_desktop_switch: true, ..defaults };
        assert!(effective_policy(true, direct, FamilyChange::DesktopSwitch));
        assert!(policy_toggle_enabled(true, PinLockState::Unlocked, direct, FamilyChange::DesktopSwitch));
        let off = LockScreenPolicy { lock_on_desktop_switch: false, ..direct };
        assert!(!effective_policy(true, off, FamilyChange::DesktopSwitch));
        assert!(policy_toggle_enabled(true, PinLockState::Locked, off, FamilyChange::DesktopSwitch));
    }

    #[test]
    fn online_family_action_rejects_old_epoch_and_other_account() {
        let mut state = client::State::default();
        let login = |state: &mut client::State, owner, epoch| {
            state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            state.apply(&client::Event::LaunchEpoch { owner, epoch });
            state.apply(&client::Event::Link(client::Link::Online));
        };
        login(&mut state, 7, 3);
        let old_action = family_action_session(&state);
        assert_eq!(old_action.map(|(owner, epoch, _)| (owner, epoch)), Some((7, 3)));
        let reconnecting = client::Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 0 });
        state.apply(&reconnecting);
        retire_family_actions(&reconnecting);
        assert_eq!(family_action_session(&state), None);
        let online = client::Event::Link(client::Link::Online);
        state.apply(&online);
        retire_family_actions(&online);
        assert_ne!(family_action_session(&state), old_action);
        assert_eq!(state.launch_epoch, 3);
        let same_owner_new_link = family_action_session(&state);
        login(&mut state, 7, 4);
        assert_ne!(family_action_session(&state), same_owner_new_link);
        login(&mut state, 8, 5);
        assert_eq!(family_action_session(&state).map(|(owner, epoch, _)| (owner, epoch)), Some((8, 5)));
    }

    #[test]
    fn successful_writes_keep_the_existing_feedback() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        assert!(matches!(apply_family_change(&mut ctrl, FamilyChange::Lock, |_| Ok(())),
            Some(Action::Toast(text)) if text == t!("Lock Family View")));
        // An unlocked owner may persist a policy relaxation.
        let mut owner = family_pin::PinLockController::unconfigured();
        owner.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        assert!(apply_family_change(&mut owner, FamilyChange::Wake, |_| Ok(())).is_none());
    }
    #[test]
    fn w52_personal_presentation_requires_new_epoch_and_owner_readbacks() {
        use client::{Event, Link};
        let mut projection = PersonalPresentation::default();
        let mut state = client::State::default();
        let login = |owner| Event::LoggedIn { steam_id: owner, account: "fixture".into() };
        let persona = |owner, name: &str| Event::Personas(vec![model::Persona {
            steam_id: owner, name: name.to_owned(), ..Default::default()
        }]);
        let send = |state: &mut client::State, projection: &mut PersonalPresentation, event: Event| {
            state.apply(&event);
            projection.observe(state, &event).identity
        };
        assert!(send(&mut state, &mut projection, login(7)));
        assert!(projection.scope_for(&state).is_none());
        assert!(send(&mut state, &mut projection, Event::LaunchEpoch { owner: 7, epoch: 4 }));
        assert_eq!(projection.scope_for(&state).unwrap().owner, 7);
        assert!(projection.persona.is_none() && projection.wallet.is_none());
        send(&mut state, &mut projection, Event::Link(Link::Online));
        send(&mut state, &mut projection, persona(7, "caller fixture"));
        send(&mut state, &mut projection, Event::Wallet { balance: 12, currency: 23, pending: 0 });
        assert!(projection.persona.is_some() && projection.wallet.is_some());
        // State's same-owner relogin deliberately retains the old epoch and
        // persona allocation; a new presentation must not borrow either.
        assert!(send(&mut state, &mut projection, login(7)));
        assert_eq!(state.launch_epoch, 4);
        assert!(state.me().is_some());
        assert!(projection.scope_for(&state).is_none());
        assert!(projection.persona.is_none() && projection.wallet.is_none());
        send(&mut state, &mut projection, persona(7, "uncorrelated old fixture"));
        assert!(projection.persona.is_none());
        assert!(!send(&mut state, &mut projection, Event::LaunchEpoch { owner: 7, epoch: 4 }));
        assert!(projection.scope_for(&state).is_none());
        assert!(send(&mut state, &mut projection, Event::LaunchEpoch { owner: 7, epoch: 5 }));
        assert!(projection.persona.is_none() && projection.wallet.is_none());
        send(&mut state, &mut projection, persona(8, "another fixture"));
        assert!(projection.persona.is_none());
        send(&mut state, &mut projection, persona(7, "fresh fixture"));
        assert!(projection.persona.is_some());
        send(&mut state, &mut projection, Event::Link(Link::Reconnecting { attempt: 1, retry_in: 1 }));
        assert!(projection.persona.is_none() && projection.wallet.is_none());
        assert!(projection.scope_for(&state).is_some(), "known same owner connection status remains");
        send(&mut state, &mut projection, Event::Link(Link::Online));
        assert!(projection.persona.is_none() && projection.wallet.is_none());
        send(&mut state, &mut projection, persona(7, "current offline fixture"));
        send(&mut state, &mut projection, Event::Link(Link::Offline));
        assert!(projection.persona.is_some() && projection.wallet.is_none(), "confirmed same owner profile remains offline");
        send(&mut state, &mut projection, login(8));
        assert!(projection.scope_for(&state).is_none());
        send(&mut state, &mut projection, Event::LaunchEpoch { owner: 8, epoch: 6 });
        assert_eq!(projection.scope_for(&state).unwrap().owner, 8);
        send(&mut state, &mut projection, persona(7, "retired fixture"));
        assert!(projection.persona.is_none());
        send(&mut state, &mut projection, persona(8, "current fixture"));
        assert!(projection.persona.is_some());
        assert!(!send(&mut state, &mut projection, Event::LaunchEpoch { owner: 8, epoch: 6 }));
        assert!(projection.persona.is_some(), "duplicate epoch is not a new presentation");
        send(&mut state, &mut projection, Event::LoggedOut { reason: String::new() });
        assert!(projection.scope_for(&state).is_none() && projection.persona.is_none() && projection.wallet.is_none());
    }

    #[test]
    fn w39_security_origin_rejects_same_account_relogin_other_owner_and_new_visit() {
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        state.steam_id = 7;
        state.launch_epoch = 4;
        bp.pin_session_scope = family_pin::PinSessionScope::new(Some(7), 4);
        bp.settings.section = FAMILY_READOUT;
        bp.page_focus_epoch = 12;
        let origin = SettingsOrigin::capture(&bp);
        assert!(origin.same_visit(&bp, &state, false));
        assert!(!origin.same_visit(&bp, &state, true));
        retire_family_actions(&client::Event::Link(client::Link::Reconnecting { attempt: 1, retry_in: 1 }));
        assert!(!origin.same_visit(&bp, &state, false), "same owner and visit cannot revive an old link action");
        let origin = SettingsOrigin::capture(&bp);
        assert!(origin.same_visit(&bp, &state, false));
        state.launch_epoch = 5;
        assert!(!origin.same_visit(&bp, &state, false));
        bp.pin_session_scope = family_pin::PinSessionScope::new(Some(7), 5);
        assert!(!origin.same_visit(&bp, &state, false));
        let latest = SettingsOrigin::capture(&bp);
        assert!(latest.same_visit(&bp, &state, false));
        bp.page_focus_epoch += 1;
        assert!(!latest.same_visit(&bp, &state, false));
        let fresh = SettingsOrigin::capture(&bp);
        bp.settings.section += 1;
        assert!(!fresh.same_visit(&bp, &state, false));
        state.steam_id = 8;
        assert!(!SettingsOrigin::capture(&bp).same_visit(&bp, &state, false));
        state.steam_id = 7;
        state.phase = client::State::default().phase;
        assert!(!SettingsOrigin::capture(&bp).same_visit(&bp, &state, false));
    }

    #[test]
    fn w45_personal_account_transition_retires_old_review_and_focus_once() {
        let mut bp=BigPicture::default();
        bp.settings.section=ACCOUNT;
        let old=Id::unique(("bp-set-row",ACCOUNT,"acct-signout"));
        bp.focus.current=Some(old);
        bp.settings.last_focus=Some(old);
        bp.settings.last_row_index=Some(3);
        bp.settings.root_row_ids=vec![old];
        bp.settings.root_rendered=true;
        bp.settings.confirm_until=10.0;
        bp.settings.signout_guard=Some(ConfirmModal::open(DestructiveAction::SignOut));
        let mut state=client::State::default();
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=7;state.account="synthetic".into();state.launch_epoch=4;
        retire_personal_review(&mut bp.settings,&state,&client::Event::Link(client::Link::Reconnecting{attempt:1,retry_in:1}));
        assert!(bp.settings.signout_guard.is_none());
        assert_eq!(bp.settings.confirm_until,0.0);
        assert!(bp.settings.root_rendered);
        state.launch_epoch=5;
        retire_personal_review(&mut bp.settings,&state,&client::Event::LaunchEpoch{owner:7,epoch:5});
        assert!(!bp.settings.root_rendered);
        assert!(bp.settings.last_focus.is_none());
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current,Some(nav_id(ACCOUNT)));
        assert!(bp.settings.root_row_ids.is_empty());
        bp.focus.current=Some(old);
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current,Some(old)); // not a recurring focus hijack
    }

    #[test]
    fn w52_personal_picker_retires_equal_options_at_link_or_owner_transition() {
        use client::{Event, Link};
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        let mut state=client::State::default();
        let login=Event::LoggedIn{steam_id:7,account:"fixture".into()};
        state.apply(&login);
        retire_personal_review(&mut bp.settings,&state,&login);
        let epoch=Event::LaunchEpoch{owner:7,epoch:4};
        state.apply(&epoch);
        retire_personal_review(&mut bp.settings,&state,&epoch);
        let row=Id::unique(("bp-set-row",ACCOUNT,"acct-status"));
        let open=|bp:&mut BigPicture,section,row| {
            let step=menu_step(["fixture online","fixture away"],Some(0),
                |_,_,_,_|panic!("old status picker must not submit"));
            let origin=ListedChoiceOrigin{section,row,title:"fixture status".into(),
                value:"fixture online".into(),options:step.menu.clone().unwrap()};
            bp.settings.listed_dropdown.route_row(&ctx,origin,step,true);
        };
        bp.settings.section=ACCOUNT;
        bp.focus.current=Some(row);
        bp.settings.last_focus=Some(row);
        bp.settings.pending_step=Some((row,1));
        // Opened before the root's row cache is committed.
        open(&mut bp,ACCOUNT,row);
        assert!(bp.settings.listed_dropdown.is_open());
        assert!(bp.settings.root_row_ids.is_empty());
        state.apply(&Event::Link(Link::Reconnecting{attempt:1,retry_in:1}));
        retire_personal_review(&mut bp.settings,&state,&Event::Link(state.link));
        assert!(!bp.settings.listed_dropdown.is_open());
        assert!(bp.settings.listed_dropdown.fresh.is_none());
        assert!(bp.settings.listed_dropdown.closed_this_frame(&ctx));
        assert_eq!(bp.settings.root_row_ids,vec![row]);
        assert!(bp.settings.pending_step.is_none());
        // Equal displayed catalogue in the very same frame cannot refresh
        // the retired child with another account's callback.
        open(&mut bp,ACCOUNT,row);
        assert!(!bp.settings.listed_dropdown.is_open());
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current,Some(nav_id(ACCOUNT)));
        assert!(bp.settings.root_row_ids.is_empty());
        bp.focus.current=Some(row);
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current,Some(row)); // fence consumed once
        // The same owner reauthenticating is a distinct presentation even
        // if the status labels and epoch have not yet visibly changed.
        let mut out=ctx.run_ui(Default::default(), |_| {});
        crate::test_textures::finish_frame(&ctx, &mut out);
        open(&mut bp,ACCOUNT,row);
        assert!(bp.settings.listed_dropdown.is_open());
        let next_login=Event::LoggedIn{steam_id:7,account:"fixture".into()};
        state.apply(&next_login);
        retire_personal_review(&mut bp.settings,&state,&next_login);
        assert!(!bp.settings.listed_dropdown.is_open());
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current,Some(nav_id(ACCOUNT)));
        // New actual frame, a nonpersonal picker must not be retired.
        let mut out=ctx.run_ui(Default::default(), |_| {});
        crate::test_textures::finish_frame(&ctx, &mut out);
        bp.settings.section=SYSTEM;
        let other=Id::unique(("bp-set-row",SYSTEM,"gen-lang"));
        open(&mut bp,SYSTEM,other);
        assert!(bp.settings.listed_dropdown.is_open());
        retire_personal_review(&mut bp.settings,&state,&Event::Link(Link::Online));
        assert!(bp.settings.listed_dropdown.is_open());
        assert!(bp.settings.listed_dropdown.fresh.is_some());
    }

    #[test]
    fn w53_personal_same_session_readback_retires_only_the_stale_account_visit() {
        use client::{Event, Link};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut state = client::State::default();
        let previous = PERSONAL_PRESENTATION.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
        let generation = personal_action_generation();
        let nickname = "很长的展示名字".repeat(20);
        let person = |owner, name: &str| Event::Personas(vec![model::Persona {
            steam_id: owner, name: name.into(), ..Default::default()
        }]);
        let wallet = |balance, pending| Event::Wallet { balance, currency: 23, pending };
        let send = |bp: &mut BigPicture, state: &mut client::State, event: Event| {
            state.apply(&event);
            retire_personal_review(&mut bp.settings, state, &event);
        };
        for event in [
            Event::LoggedIn { steam_id: 7, account: "fixture".into() },
            Event::LaunchEpoch { owner: 7, epoch: 4 },
            Event::Link(Link::Online),
            person(7, "before"),
            wallet(12, 0),
        ] { send(&mut bp, &mut state, event); }
        let row = Id::unique(("bp-set-row", ACCOUNT, "acct-status"));
        bp.settings.section = ACCOUNT;
        let arm = |bp: &mut BigPicture| {
            bp.focus.current = Some(row);
            bp.settings.last_focus = Some(row);
            bp.settings.pending_step = Some((row, 1));
            bp.settings.root_row_ids = vec![row];
            bp.settings.root_rendered = true;
            bp.settings.confirm_until = 12.0;
            bp.settings.signout_guard = Some(ConfirmModal::open(DestructiveAction::SignOut));
        };
        arm(&mut bp);
        let step = menu_step(["fixture online", "fixture away"], Some(0),
            |_, _, _, _| panic!("a retired account choice must not act"));
        let origin = ListedChoiceOrigin {
            section: ACCOUNT, row, title: "fixture status".into(),
            value: "fixture online".into(), options: step.menu.clone().unwrap()
        };
        bp.settings.listed_dropdown.route_row(&ctx, origin, step, true);
        assert!(bp.settings.listed_dropdown.is_open());
        send(&mut bp, &mut state, wallet(12, 5)); // pending amount is not drawn here
        send(&mut bp, &mut state, person(8, "other owner"));
        assert!(bp.settings.signout_guard.is_some());
        assert!(bp.settings.listed_dropdown.is_open());
        send(&mut bp, &mut state, person(7, &nickname));
        assert!(personal_persona_current(&state));
        assert!(personal_wallet_current(&state));
        assert!(bp.settings.signout_guard.is_none());
        assert!(bp.settings.pending_step.is_none());
        assert!(bp.settings.listed_dropdown.closed_this_frame(&ctx));
        assert!(!bp.settings.root_rendered);
        retire_personal_focus_on_render(&mut bp);
        assert_eq!(bp.focus.current, Some(nav_id(ACCOUNT)));
        arm(&mut bp);
        send(&mut bp, &mut state, person(7, &nickname));
        assert!(bp.settings.signout_guard.is_some()); // no continuous focus hijack
        send(&mut bp, &mut state, wallet(13, 0));
        assert!(personal_wallet_current(&state));
        assert!(bp.settings.signout_guard.is_none());
        assert!(bp.settings.pending_step.is_none());
        assert_eq!(personal_action_generation(), generation, "readouts are not new link/PIN grants");

        bp.settings.section = SECURITY;
        arm(&mut bp);
        send(&mut bp, &mut state, wallet(15, 0));
        assert!(bp.settings.root_rendered);
        assert!(bp.settings.pending_step.is_some());
        assert_eq!(personal_scope(&state).unwrap().session, 4);
        PERSONAL_PRESENTATION.with(|slot| *slot.borrow_mut() = previous);
    }

    #[test]
    fn w52_personal_reconnect_payload_cannot_reappear_on_offline_transition() {
        use client::{Event,Link};
        let mut projection=PersonalPresentation::default();
        let mut state=client::State::default();
        let mut send=|event:Event| {
            state.apply(&event);
            projection.observe(&state,&event);
            projection.persona.is_some()
        };
        let persona=|name:&str| Event::Personas(vec![model::Persona{
            steam_id:7,name:name.into(),..Default::default()}]);
        assert!(!send(Event::LoggedIn{steam_id:7,account:"fixture".into()}));
        assert!(!send(Event::LaunchEpoch{owner:7,epoch:4}));
        assert!(!send(Event::Link(Link::Online)));
        assert!(send(persona("current fixture")));
        assert!(!send(Event::Link(Link::Reconnecting{attempt:1,retry_in:1})));
        assert!(!send(persona("late fixture")));
        assert!(!send(Event::Link(Link::Offline)));
        assert!(send(persona("fresh offline fixture")));
    }

    #[test]
    fn w39_security_stale_pin_policy_or_lock_snapshot_cannot_relax_or_open_new_review() {
        let mut ctrl = family_pin::PinLockController::unconfigured();
        ctrl.set_pin(&family_pin::PinCode::from_digits("1357").unwrap());
        let old = PinWitness::observe(&ctrl);
        assert!(old.current(&ctrl));
        ctrl.lock();
        assert!(!old.current(&ctrl));
        let locked = PinWitness::observe(&ctrl);
        assert!(locked.current(&ctrl));
        let mut policy = ctrl.policy();
        policy.lock_on_wake = !policy.lock_on_wake;
        ctrl.set_policy(policy);
        assert!(!locked.current(&ctrl));
    }

    #[test]
    fn family_relock_hint_is_bound_to_current_unlocked_session_and_policy() {
        use family_pin::{LockScreenPolicy, PinLockState};
        let mut witness = PinWitness {
            configured: true, state: PinLockState::Unlocked,
            policy: LockScreenPolicy { lock_on_wake: false, lock_on_login: false,
                lock_on_desktop_switch: true, restrict_store_and_settings: true },
            mandatory: false,
        };
        let base = [t!("Lock Family View"), t!("Session or account changes")].join("; ");
        assert_eq!(family_relock_hint(witness, true), Some(base.clone()));
        assert_eq!(family_relock_hint(witness, false), None);
        witness.policy.lock_on_wake = true;
        assert_eq!(family_relock_hint(witness, true), Some(format!("{base}; {}", t!("Lock on wake from sleep"))));
        witness.policy.lock_on_login = true;
        assert_eq!(family_relock_hint(witness, true), Some(format!("{base}; {}; {}",
            t!("Lock on wake from sleep"), t!("Lock on startup / sign-in"))));
        witness.mandatory = true;
        assert_eq!(family_relock_hint(witness, true), None);
        witness.mandatory = false;
        for state in [PinLockState::Locked, PinLockState::CooldownUntil(500)] {
            witness.state = state;
            assert_eq!(family_relock_hint(witness, true), None);
        }
        witness.state = PinLockState::Unlocked;
        witness.configured = false;
        assert_eq!(family_relock_hint(witness, true), None);
    }

    #[test]
    fn w52_pin_clock_display_is_locked_without_a_plausible_countdown_and_recovers() {
        use family_pin::PinLockState;
        let until = 1_800_000_000u64;
        let max = family_pin::cooldown_secs_for_failures(u32::MAX).unwrap();
        let cooldown = PinLockState::CooldownUntil(until);
        let unavailable = format!("{} · {}: {}", t!("PIN configured · Locked"), t!("Countdown timer"), t!("Unavailable"));
        // No clock, Unix epoch, implausible rollback and inconsistent future
        // samples cannot be displayed as billions of seconds or "unlocked".
        for now in [None, Some(0), Some(until - max - 1), Some(until), Some(until + 1)] {
            assert_eq!(family_pin_status(true, cooldown, now), unavailable);
        }
        for secs in [max, 5, 1] {
            assert_eq!(family_pin_status(true, cooldown, Some(until - secs)),
                t!("Too many incorrect attempts. Try again in {secs}s.", secs = secs));
        }
        // An invalid sample does not latch off the next valid readout.
        assert_eq!(family_pin_status(true, cooldown, None), unavailable);
        assert_eq!(family_pin_status(true, cooldown, Some(until - 2)),
            t!("Too many incorrect attempts. Try again in {secs}s.", secs = 2));
        assert_eq!(family_pin_status(true, PinLockState::Locked, None), t!("PIN configured · Locked"));
        assert_eq!(family_pin_status(true, PinLockState::Unlocked, None), t!("PIN configured · Unlocked"));
        assert_eq!(family_pin_status(false, cooldown, None), t!("Not configured"));
    }

    #[test]
    fn w52_pin_clock_display_hides_another_scope_before_reading_controller() {
        // No PIN fixture or verification needed: the existing scoped readout
        // must return before obtaining the controller, for any clock sample.
        let old = family_pin::PinSessionScope::new(Some(7), 2);
        let other = family_pin::PinSessionScope::new(Some(8), 3);
        assert!(old.is_some() && other.is_some() && old != other);
        let previous = PERSONAL_PRESENTATION.with(|slot| std::mem::replace(
            &mut *slot.borrow_mut(), PersonalPresentation { scope: other, ..Default::default() }));
        let mut bp = BigPicture { active: true, pin_session_scope: old, ..Default::default() };
        assert!(bp.pin_controller.is_none());
        for now in [None, Some(0), Some(1_800_000_000)] {
            let rows = family_pin_rows_at(&mut bp, "sec-pin", now);
            assert!(rows.iter().all(|row| matches!(row, Row::Info { .. })));
            assert!(rows.iter().any(|row| matches!(row, Row::Info { label, value }
                if label == t!("Family View PIN") && value == t!("Unavailable"))));
            assert!(bp.pin_controller.is_none(), "must not touch the old controller");
        }
        PERSONAL_PRESENTATION.with(|slot| *slot.borrow_mut() = previous);
    }


    #[test]
    fn m46a_security_loading_switch_fences_old_pin_row_and_restores_current_focus() {
        use client::{Event, Link};

        let previous = PERSONAL_PRESENTATION.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
        let mut state = client::State::default();
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.open_settings_at(SECURITY, 1.0);
        let send = |bp: &mut BigPicture, state: &mut client::State, event: Event| {
            state.apply(&event);
            retire_personal_review(&mut bp.settings, state, &event);
        };
        send(&mut bp, &mut state, Event::LoggedIn { steam_id: 7, account: "fixture-a".into() });
        send(&mut bp, &mut state, Event::LaunchEpoch { owner: 7, epoch: 2 });
        send(&mut bp, &mut state, Event::Link(Link::Online));
        bp.pin_session_scope = personal_scope(&state);
        assert_eq!(bp.pin_session_scope.unwrap().owner, 7);

        let old_opener = family_pin_row_id(SECURITY, "sec-pin", "unlock");
        let mut old = family_pin::PinLockController::unconfigured();
        old.bind_session_owner(Some(7));
        old.set_pin(&family_pin::PinCode::from_digits("2468").unwrap());
        old.lock();
        bp.pin_controller = Some(old.clone());
        assert!(bp.restore_family_pin_focus(SECURITY, old_opener, &old));
        assert!(family_pin_rows_at(&mut bp, "sec-pin", Some(100)).iter().any(|row|
            matches!(row, Row::Button { key, .. } if key == "sec-pin-unlock")));
        bp.settings.root_rendered = true;
        bp.settings.root_row_ids = vec![old_opener];
        bp.settings.pending_step = Some((old_opener, 1));

        send(&mut bp, &mut state, Event::LoggedIn { steam_id: 8, account: "fixture-b".into() });
        assert!(personal_scope(&state).is_none());
        assert!(!bp.restore_family_pin_focus(SECURITY, old_opener, &old));
        let rows = family_pin_rows_at(&mut bp, "sec-pin", None);
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[0], Row::Info { label, value }
            if label == t!("Family View PIN") && value == t!("Unavailable")));
        assert!(rows.iter().all(|row| matches!(row, Row::Info { .. })));
        assert_eq!(bp.focus.current, Some(nav_id(SECURITY)));
        assert_eq!(bp.settings.last_focus, Some(nav_id(SECURITY)));
        assert!(bp.settings.root_row_ids.is_empty() && bp.settings.pending_step.is_none());

        send(&mut bp, &mut state, Event::LaunchEpoch { owner: 7, epoch: 2 });
        assert!(personal_scope(&state).is_none());
        send(&mut bp, &mut state, Event::LaunchEpoch { owner: 8, epoch: 3 });
        // A newly received owner does not reactivate the old root before its
        // own surface scope has caught up.
        assert!(!bp.restore_family_pin_focus(SECURITY, old_opener, &old));
        assert!(family_pin_rows_at(&mut bp, "sec-pin", None).iter().all(|row|
            matches!(row, Row::Info { .. })));
        bp.pin_session_scope = personal_scope(&state);
        assert_eq!(bp.pin_session_scope.unwrap().owner, 8);
        let mut current = family_pin::PinLockController::unconfigured();
        current.bind_session_owner(Some(8));
        bp.pin_controller = Some(current.clone());
        let setup = family_pin_row_id(SECURITY, "sec-pin", "set");
        assert!(bp.restore_family_pin_focus(SECURITY, setup, &current));
        let rows = family_pin_rows_at(&mut bp, "sec-pin", Some(101));
        assert!(rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == "sec-pin-set")));
        assert!(!rows.iter().any(|row| matches!(row, Row::Button { key, .. } if key == "sec-pin-unlock")));
        assert_eq!(bp.focus.current, Some(setup));
        PERSONAL_PRESENTATION.with(|slot| *slot.borrow_mut() = previous);
    }

    #[test]
    fn w39_active_security_without_confirmed_session_is_only_readout() {
        let mut bp = BigPicture { active: true, ..Default::default() };
        bp.pin_controller_mut().set_pin(&family_pin::PinCode::from_digits("1357").unwrap());
        assert!(bp.pin_session_scope.is_none());
        let rows = family_pin_rows(&mut bp, "sec-pin");
        assert!(rows.iter().all(|r| matches!(r, Row::Info { .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { value, .. } if value == t!("Unavailable"))));
        let mut state = client::State::default();
        let login = client::Event::LoggedIn { steam_id: 7, account: "fixture".into() };
        let epoch = client::Event::LaunchEpoch { owner: 7, epoch: 2 };
        PERSONAL_PRESENTATION.with(|slot| {
            let mut projection = slot.borrow_mut();
            *projection = PersonalPresentation::default();
            state.apply(&login);
            projection.observe(&state, &login);
            state.apply(&epoch);
            projection.observe(&state, &epoch);
        });
        bp.pin_session_scope = family_pin::PinSessionScope::new(Some(7), 2);
        let rows = family_pin_rows(&mut bp, "sec-pin");
        assert!(rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "sec-pin-unlock")));
        assert!(!rows.iter().any(|r| matches!(r, Row::Button { key, .. } if key == "sec-pin-remove")));
        // Same-account relogin can leave bp.pin_session_scope unchanged
        // until the new epoch; the old local status/actions must disappear.
        PERSONAL_PRESENTATION.with(|slot| {
            state.apply(&login);
            slot.borrow_mut().observe(&state, &login);
        });
        let rows = family_pin_rows(&mut bp, "sec-pin");
        assert!(rows.iter().all(|r| matches!(r, Row::Info { .. })));
        assert!(rows.iter().any(|r| matches!(r, Row::Info { label, value }
            if label == t!("Family View PIN") && value == t!("Unavailable"))));
        PERSONAL_PRESENTATION.with(|slot| *slot.borrow_mut() = PersonalPresentation::default());
    }

}

// Projection and presentation of the existing Security rows; never create a new PIN action.
pub(super) fn gap19_security_order(row: &Row) -> u8 {
    match row {
        Row::Info { .. } => 0,
        Row::Toggle { key, .. } if key == "sec-pin-wake" => 1,
        Row::Toggle { key, .. } if key == "sec-pin-desktop" => 2,
        _ => 3,
    }
}

fn security_local_option_key(key: &str) -> bool {
    matches!(key, "sec-pin-set" | "sec-pin-lock" | "sec-pin-unlock"
        | "sec-pin-remove" | "sec-pin-login" | "sec-pin-restrict")
}

fn preserve_security_pin_opener(ctx: &egui::Context, section: usize, key: &str) {
    if section == SECURITY && security_local_option_key(key) {
        // The flat accessible layout exposes these rows without a disclosure.
        // If the reference layout returns while the PIN sheet covers it, keep
        // the opener (or its PIN-state successor) in the body, not under a
        // closed disclosure. This is presentation state, not PIN authority.
        let disclosure = Id::unique("bp-w201-security-local-options");
        ctx.data_mut(|data| data.insert_temp(disclosure, true));
    }
}

// Do not fold a new/unknown warning or action under the local disclosure.
pub(super) fn w201_security_role(row: &Row) -> u8 {
    match gap19_security_order(row) {
        3 if !security_local_option_key(gap8_download_key(row)) => 4,
        role => role,
    }
}

/// Keep native row objects (including their values, focus keys and actions).
/// Only collapse known page shapes, with one readout and one of each primary switch.
pub(super) fn project<T>(rows: &mut Vec<T>, open: bool, rank: impl Fn(&T) -> u8) -> bool {
    let mut counts = [0usize; 4];
    for row in rows.iter() {
        let Some(n) = counts.get_mut(usize::from(rank(row))) else { return false; };
        *n += 1;
    }
    if counts[..3] != [1, 1, 1] || counts[3] == 0 { return false; }
    rows.sort_by_key(&rank);
    if !open { rows.retain(|row| rank(row) < 3); }
    true
}

#[cfg(test)]
#[test]
fn m57q_pin_origin_keeps_only_owned_local_options_in_reference_layout() {
    let disclosure = Id::unique("bp-w201-security-local-options");
    let open = |ctx: &egui::Context| ctx.data(|data| data.get_temp::<bool>(disclosure).unwrap_or(false));
    for (section, origin, returns_to, should_open) in [
        (SECURITY, "sec-pin-unlock", "sec-pin-lock", true),
        (SECURITY, "sec-pin-restrict", "sec-pin-restrict", true),
        (SECURITY, "sec-pin-wake", "sec-pin-wake", false),
        (ACCOUNT, "acct-pin-unlock", "sec-pin-lock", false),
    ] {
        let ctx = egui::Context::default();
        preserve_security_pin_opener(&ctx, section, origin);
        assert_eq!(open(&ctx), should_open);
        let mut rows = vec![
            toggle("sec-pin-restrict", "", "", false, act(|_, _, _| {})),
            toggle("sec-pin-desktop", "", "", false, act(|_, _, _| {})),
            action_row("sec-pin-lock", icons::LOCK, "", act(|_, _, _| {})),
            Row::Info { label: String::new(), value: String::new() },
            toggle("sec-pin-wake", "", "", false, act(|_, _, _| {})),
        ];
        assert!(project(&mut rows, open(&ctx), w201_security_role));
        assert_eq!(rows.iter().any(|row| gap8_download_key(row) == returns_to),
            should_open || returns_to == "sec-pin-wake");
    }
}

pub(super) fn summary_height(unit: f32, wrapped_text_height: f32) -> f32 {
    (84.0 * unit).max(wrapped_text_height + 16.0 * unit)
}

#[cfg(test)]
#[test]
fn w201_projection_preserves_state_order_and_unknown_rows() {
    let source = [(3, "set", false), (2, "desktop", false), (3, "login", true),
        (1, "wake", true), (0, "configured", true)];
    let mut rows = source.to_vec();
    assert!(project(&mut rows, false, |r| r.0));
    assert_eq!(rows, [source[4], source[3], source[1]]);
    let mut rows = source.to_vec();
    assert!(project(&mut rows, true, |r| r.0));
    assert_eq!(rows, [source[4], source[3], source[1], source[0], source[2]]);
    for shape in [vec![0, 0, 1, 2, 3], vec![0, 1, 3], vec![0, 1, 2], vec![0, 1, 2, 4],
        vec![3, 0, 2, 0, 1], vec![3, 2, 0]] {
        let mut rows = shape.clone();
        assert!(!project(&mut rows, false, |r| *r));
        assert_eq!(rows, shape);
    }
}

#[cfg(test)]
#[test]
fn w201_security_card_uses_real_frame_height_and_grows_when_wrapped() {
    assert_eq!(summary_height(1.0, 30.0), 84.0);
    assert_eq!(summary_height(0.5, 15.0), 42.0);
    assert_eq!(summary_height(1.0, 98.0), 114.0);
}

/// The reference card is y262..345 at 1080p; permit growth for translations and real notices.
pub(super) fn w201_security_summary(p: &Painter, at: egui::Pos2, width: f32, unit: f32,
    value: &str, open: bool, focused: bool) -> Rect {
    let width = width.max(1.0);
    let inset = (23.0 * unit).min(width * 0.25).max(0.0);
    let room = (width - 2.0 * inset).max(1.0);
    let ink = if focused { Color32::WHITE } else { steam_skin_settings::COLOR_SETTING_SECONDARY };
    // No HTML or styled remote content: a single wrapping text disclosure.
    // Keep the current actual PIN state visible in both expanded/collapsed
    // states, including a genuine lockout.
    let legend = format!("{}  {} · {} {}", t!("Choose when to show the lock screen."),
        value, t!("Local PIN settings"), if open { "−" } else { "+" });
    let text = layout_wrapped(p, &legend, w::font(23.0 * unit), ink, room, usize::MAX);
    let h = summary_height(unit, text.size().y);
    let r = Rect::from_min_size(at, vec2(width, h));
    let qp = p.with_clip_rect(r.intersect(p.clip_rect()));
    qp.rect_filled(r, paint::radius(3.0 * unit), if focused { Color32::from_rgb(56, 58, 65) }
        else { Color32::from_rgb(35, 38, 46) });
    qp.galley(pos2(r.left() + inset, r.center().y - text.size().y * 0.5), text, ink);
    r
}

#[cfg(test)]
#[test]
fn security_boundary_keeps_unrecognized_real_rows_and_never_activates_them() {
    let no_op = || act(|_, _, _| panic!("presentation may not execute actions"));
    let mut rows = vec![
        toggle("sec-pin-wake", "wake", "", true, no_op()),
        Row::Info { label: "state".into(), value: "fixture".into() },
        toggle("sec-pin-desktop", "desktop", "", false, no_op()),
        toggle("future-warning", "new warning", "", true, no_op()),
    ];
    assert!(!project(&mut rows, false, w201_security_role));
    assert!(matches!(&rows[..], [Row::Toggle { key: wake, on: true, .. }, Row::Info { value, .. },
        Row::Toggle { key: desktop, on: false, .. }, Row::Toggle { key: future, on: true, .. }]
        if wake == "sec-pin-wake" && value == "fixture" && desktop == "sec-pin-desktop" && future == "future-warning"));
}

/// The identity transition event retires the previous personal root while
/// retaining its old row IDs solely until the next paint can fence focus.
/// Ordinary layout refreshes do not carry this invalidated-root witness.
pub(super) fn retire_personal_focus_on_render(bp: &mut BigPicture) {
    if matches!(bp.settings.section, ACCOUNT | SECURITY | FAMILY_READOUT)
        && !bp.settings.root_rendered && !bp.settings.root_row_ids.is_empty()
    {
        let rail = nav_id(bp.settings.section);
        bp.focus.take_press();
        bp.settings.pending_step=None;
        bp.focus.set_first_page_entry(false);
        bp.focus.redirect_direction(rail);
        bp.preferred=Some(rail);
        bp.settings.last_focus=Some(rail);
        bp.settings.last_row_index=None;
        bp.settings.root_row_ids.clear();
    }
}

fn retire_personal_picker(state: &mut SettingsState) -> Option<(usize, Id)> {
    let (section, row) = state.listed_dropdown.opened.as_ref().map(|(origin, _)|
        (origin.section, origin.row))?;
    if !matches!(section, ACCOUNT | SECURITY | FAMILY_READOUT) { return None; }
    // The picker catalogue intentionally compares visible labels/options,
    // not account identity. Close this actual old personal child before
    // a successor scope with equal options can refresh its StepAct.
    if let Some(ctx) = state.listed_dropdown.context.clone() {
        let _ = state.listed_dropdown.close(&ctx);
    } else {
        // A child without its saved Context cannot be an actionable
        // picker. Retire it without affecting the independent mode guard.
        let preview = state.listed_dropdown.mode_preview.take();
        state.listed_dropdown = ListedDropdown::default();
        state.listed_dropdown.mode_preview = preview;
    }
    Some((section,row))
}

fn retire_personal_review(state: &mut SettingsState, live: &client::State, event: &client::Event) {
    use client::Event;
    let change = PERSONAL_PRESENTATION.with(|slot| slot.borrow_mut().observe(live, event));
    let personal = matches!(state.section, ACCOUNT | SECURITY | FAMILY_READOUT);
    let transition = change.identity || matches!(event,Event::Link(_));
    // The account rows (including the confirm panel) may now be laid out
    // with a different nickname or balance. Retire only that old Account
    // choice/review; don't turn a readout refresh into a new session or
    // cancel a separately submitted offline-mode operation.
    let account_replaced = change.account_readout && state.section == ACCOUNT;
    let replacing_account_picker = account_replaced && state.listed_dropdown.opened.as_ref()
        .is_some_and(|(origin, _)| origin.section == ACCOUNT);
    let retired_picker = if transition || replacing_account_picker { retire_personal_picker(state) } else { None };
    if transition || account_replaced {
        state.confirm_until=0.0;
        state.signout_guard=None;
        if transition && state.section == ACCOUNT {
            crate::bigpicture::quick_access::steam_offline_switch::cancel_surface(
                crate::bigpicture::quick_access::steam_offline_switch::Surface::Account);
        }
        if personal {
            state.pending_step=None;
            state.choice_can_step_left.clear();
            state.choice_ids.clear();
        }
    }
    let picker_in_section = retired_picker.filter(|(section,_)| *section==state.section);
    if personal && (change.identity || account_replaced || picker_in_section.is_some()) {
        state.last_focus=None;
        state.last_row_index=None;
        state.nav_paused=None;
        state.rows_paused=None;
        // Keep previous IDs only as a one-shot fence. A dropdown can have
        // opened before the next root row cache was committed; its real
        // originating row is still sufficient to retire that old focus.
        if state.root_row_ids.is_empty() && let Some((_,row)) = picker_in_section {
            state.root_row_ids.push(row);
        }
        state.root_rendered=false;
    }
}

impl SettingsState {
    pub(in crate::bigpicture) fn observe_family_event(
        &mut self, state: &client::State, event: &client::Event, received: Option<FamilyReceiptStamp>,
    ) {
        // This existing Settings hook observes the same admitted event queue, after State.apply.
        super::cloud_readout::observe_after_apply(state, event);
        retire_family_actions(event);
        retire_personal_review(self,state,event);
        self.family_readout.observe(state, event, received, FamilyReceiptStamp::now());
    }
}

#[cfg(test)]
#[test]
fn m46a_security_summary_wraps_live_and_unavailable_notices_in_its_painted_row() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 1500.0));
    let at = pos2(12.0, 32.0);
    let long = "The current session relocks when the account changes. The device also requires its local lock screen PIN after waking or signing in.";
    for unit in [1.0, 1.42, 1.5] {
        for (value, open, expected_wrap) in [(long, true, true), (t!("Unavailable"), false, false)] {
            let mut row = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                row = w201_security_summary(ui.painter(), at, 220.0, unit, value, open, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let mut matched = 0;
            for clipped in &out.shapes {
                let (clip_rect, shape) = (&clipped.clip_rect, &clipped.shape);
                if let egui::Shape::Text(text) = shape && text.galley.job.text.contains(value) {
                    matched += 1;
                    assert!(!text.galley.elided);
                    assert!(text.galley.job.text.contains(t!("Local PIN settings")));
                    let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                    assert!(row.expand(0.5).contains_rect(ink), "{row:?} vs {ink:?}");
                    assert!(clip_rect.expand(0.5).contains_rect(ink), "{clip_rect:?} vs {ink:?}");
                    if expected_wrap {
                        assert!(text.galley.rows.len() >= 3);
                        assert!(row.height() > 84.0 * unit);
                    }
                }
            }
            assert_eq!(matched, 1);
        }
    }
}

#[cfg(test)]
#[test]
fn m55o_security_summary_reentry_remeasures_current_text_and_keeps_following_target_visible() {
    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1024.0, 1800.0));
    let clip = Rect::from_min_max(pos2(20.0, 24.0), pos2(944.0, 1700.0));
    let at = pos2(36.0, 42.0);
    let longer = "Current display information with an unusually long translated notice; the next action row must remain visible after the text is remeasured for the resized page.";
    let shorter = "New presentation";
    let mut previous_height = 0.0;
    // No action or credential is supplied. Change only render inputs and focus.
    for (i, (width, unit, value, open, focused)) in [
        (410.0, 1.0, shorter, false, false),
        (280.0, 1.5, longer, true, true),
        (280.0, 1.5, longer, false, false),
        (410.0, 1.0, shorter, true, true),
    ].into_iter().enumerate() {
        let mut row = Rect::NOTHING;
        let mut following = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), ..Default::default()
        }, |ui| {
            let painter = ui.painter().with_clip_rect(clip);
            row = w201_security_summary(&painter, at, width, unit, value, open, focused);
            following = Rect::from_min_size(pos2(at.x, row.bottom() + 8.0 * unit),
                vec2(width, 60.0 * unit));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert!(clip.contains_rect(row));
        assert!(clip.contains_rect(following));
        let mut seen = 0;
        for clipped in &out.shapes {
            if let egui::Shape::Text(text) = &clipped.shape
                && text.galley.job.text.contains(t!("Local PIN settings")) {
                seen += 1;
                assert!(text.galley.job.text.contains(value));
                assert!(!text.galley.job.text.contains(if value == longer { shorter } else { longer }));
                assert!(!text.galley.elided);
                let ink = text.galley.mesh_bounds.translate(text.pos.to_vec2());
                assert!(row.expand(0.5).contains_rect(ink), "summary text must remain in its measured row: {row:?} vs {ink:?}");
                assert!(clipped.clip_rect.expand(0.5).contains_rect(ink));
                assert!(!ink.intersects(following), "following row must not be obscured");
            }
        }
        assert_eq!(seen, 1);
        if i == 0 { previous_height = row.height(); }
        if i == 1 || i == 2 { assert!(row.height() > 84.0 * unit); }
        if i == 3 { assert_eq!(row.height(), previous_height); }
    }
}

#[cfg(test)]
#[test]
fn m55o_presentation_focus_reentry_keeps_other_section_return_rows_out() {
    let mut settings = SettingsState::default();
    let first = Id::unique(("m55o-visual-fixture", SECURITY, 0));
    let second = Id::unique(("m55o-visual-fixture", ACCOUNT, 1));
    settings.section = SECURITY;
    assert!(settings.restore_pin_row(SECURITY, first));
    assert_eq!(settings.last_focus, Some(first));
    settings.section = ACCOUNT;
    assert!(settings.restore_pin_row(ACCOUNT, second));
    assert!(!settings.restore_pin_row(SECURITY, first));
    assert_eq!(settings.last_focus, Some(second));
    settings.section = SECURITY;
    assert!(settings.restore_pin_row(SECURITY, first));
    assert!(!settings.restore_pin_row(ACCOUNT, second));
    assert_eq!(settings.last_focus, Some(first));
}
