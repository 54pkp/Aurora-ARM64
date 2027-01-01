//! Account pages inside Settings, read natively from Steam: account
//! details, purchase history, licenses and your Steam Family. Sensitive
//! account changes (password, email, phone, Steam Guard) stay on Steam's
//! site; Steam Family management runs natively through `FamilyGroups`.

use super::settings::{account_web::{Handoff, Site}, info_row};
use client::Command;
use egui::{Color32, Margin, Rect, Sense, Ui, vec2};
use extensions::Ctx;
use i18n::t;
use model::{FamilyActionDone, FamilyRole, Relationship, SteamId, art};
use ui::{Theme, icons, widgets as w};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccountView {
    #[default]
    Home,
    Details,
    Purchases,
    Licenses,
}

#[derive(Clone)]
enum FamilyConfirm {
    Leave { family_id: u64, family_name: String },
    RemoveMember { family_id: u64, steam_id: SteamId, name: String },
    CancelInvite { family_id: u64, steam_id: SteamId, name: String },
    DeclineInvite { family_id: u64, inviter_name: String },
    DeleteFamily { family_id: u64, family_name: String },
}

/// Scope only the real native family-library search, never a rename/invite
/// editor. Keep no query/preedit text in the ownership marker.
#[derive(Clone)]
struct FamilyLibrarySearchFocus {
    ctx: egui::Context,
    id: egui::Id,
    composing: bool,
}

// A scoped child gives the actual widget a persistent interaction ID; a
// label or a parent built from the current list position cannot do that.
fn family_member_row(scope: egui::Id, m: &model::FamilyMember) -> egui::Id {
    scope.with(("member", m.steam_id, m.role.to_steam(), m.joined))
}

fn family_invited_row(scope: egui::Id, member: SteamId, role: FamilyRole) -> egui::Id {
    scope.with(("outgoing", member, role.to_steam()))
}

fn family_row_button(
    ui: &mut Ui, t: &Theme, id: egui::Id, icon: Option<&str>, label: &str, kind: w::Kind,
) -> egui::Response {
    ui.scope_builder(egui::UiBuilder::new().id(id), |ui| {
        w::button(ui, t, icon, label, kind, w::Size::Sm)
    }).inner
}

fn family_search_focus_key() -> egui::Id { egui::Id::unique("bp_family_library_search_focus") }

fn family_text_editing_key() -> egui::Id { egui::Id::unique("bp_family_text_editing") }

fn family_search_escape_hold_key() -> egui::Id { egui::Id::unique("bp_family_search_escape_hold") }

fn family_search_ime(ui: &Ui, previous: bool) -> (bool, bool) {
    // Retain the boolean composition boundary across frames without storing
    // preedit text. A commit/cancel frame still belongs to native IME.
    ui.input(|i| {
        let mut composing = previous;
        let mut edge = false;
        for ev in &i.raw.events {
            match ev {
                egui::Event::Ime(ime) => {
                    edge = true;
                    match ime {
                        egui::ImeEvent::Preedit { text, .. } => composing = !text.is_empty(),
                        egui::ImeEvent::DeleteSurrounding { .. } => {}
                        _ => composing = false,
                    }
                }
                egui::Event::WindowFocused(false) => composing = false,
                _ => {}
            }
        }
        (composing, previous || edge)
    })
}

/// Compare the cached display catalogue to the actual current verified
/// family. The existing provider separately checks exact connection,
/// AppID and running report age. Never infer utilization from a persona.
struct FamilyCopyCatalog<'a> {
    members: std::collections::BTreeSet<SteamId>,
    live_apps: std::collections::BTreeMap<model::AppId, Option<&'a model::SharedApp>>,
    displayed_apps: std::collections::BTreeMap<model::AppId, usize>,
}

impl<'a> FamilyCopyCatalog<'a> {
    fn current(state: &'a client::State, me: SteamId, displayed: &model::FamilyStatus) -> Option<Self> {
        use std::collections::{BTreeMap, BTreeSet};
        let (viewer, live) = client::family::verified_family(state)?;
        let group = displayed.family.as_ref()?;
        if viewer != me || !family_matches(me, displayed) || group.id != live.id || !group.shared_available
            || !client::family::family_guard_scope(state).is_some_and(|s| s.has_connection_identity())
        {
            return None;
        }
        let roster = |family: &model::Family| family.members.iter()
            .map(|m| (m.steam_id, (m.role, m.joined))).collect::<BTreeMap<_, _>>();
        if roster(group) != roster(live) { return None; }
        let members = group.members.iter().map(|m| m.steam_id).collect::<BTreeSet<_>>();
        let mut live_apps = BTreeMap::new();
        for app in &live.shared {
            live_apps.entry(app.app_id).and_modify(|r| *r = None).or_insert(Some(app));
        }
        let mut displayed_apps = BTreeMap::new();
        for app in &group.shared {
            *displayed_apps.entry(app.app_id).or_default() += 1;
        }
        Some(Self { members, live_apps, displayed_apps })
    }

    fn owners(&self, app: &model::SharedApp) -> Option<Vec<SteamId>> {
        if app.app_id == 0 || app.excluded || app.name.trim().is_empty() || app.owners.is_empty() {
            return None;
        }
        let mut owners = app.owners.clone();
        owners.sort_unstable();
        if owners.iter().any(|id| *id == 0 || !self.members.contains(id))
            || owners.windows(2).any(|pair| pair[0] == pair[1])
        {
            return None;
        }
        Some(owners)
    }

    fn row(&self, state: &client::State, app: &model::SharedApp) -> Option<(String, std::time::Duration)> {
        if self.displayed_apps.get(&app.app_id) != Some(&1) { return None; }
        let owners = self.owners(app)?;
        let actual = self.live_apps.get(&app.app_id)?.as_ref()?;
        if self.owners(actual)? != owners { return None; }
        let (pool, remaining) = client::family::copy_occupancy_with_lifetime(state, app.app_id)?;
        let summary = copy_occupancy_summary(&pool, &owners, remaining)?;
        Some((summary, remaining))
    }
}

fn copy_occupancy_summary(pool: &client::family::CopyOccupancy, owners: &[SteamId],
    remaining: std::time::Duration) -> Option<String>
{
    if remaining.is_zero() || !pool.matches_owners(owners) { return None; }
    let mut line = t!("{used} in use by other family members", used = pool.in_use_by_others());
    let unknown = owners.iter()
        .filter(|&&owner| pool.copy_use(owner) == client::family::CopyUse::Unknown).count();
    if unknown != 0 {
        line.push_str(&format!("\n{}: {unknown}", t!("Copy use not verified")));
    }
    // This is an observed pool count, never a launch/borrow permission and
    // never a guessed attribution to a member or a copy.
    Some(line)
}

struct NativeFamilyVisit {
    owner: SteamId,
    epoch: u64,
    attempt: Option<u64>,
    key: Option<std::sync::Weak<()>>,
}

impl NativeFamilyVisit {
    fn current(state: &client::State) -> Self {
        Self { owner: family_owner(state), epoch: state.launch_epoch, attempt: state.connection_attempt,
            key: state.inventory_access.as_ref().map(std::sync::Arc::downgrade) }
    }

    fn same(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch && self.attempt == other.attempt
            && match (&self.key, &other.key) {
                (Some(a), Some(b)) => a.ptr_eq(b), (None, None) => true, _ => false,
            }
    }
}

pub struct AccountPages {
    pub view: AccountView,
    pub(super) web: Handoff,
    license_filter: String,
    shared_filter: String,
    family_search_focus: Option<FamilyLibrarySearchFocus>,
    family_search_paint: Option<FamilyLibrarySearchFocus>,
    /// Loads already asked for this visit: security, purchases, licenses, family.
    asked: [bool; 4],
    loading_more: bool,
    family_create_name: String,
    family_renaming: bool,
    family_rename_text: String,
    family_invite_open: bool,
    family_invite_fresh: bool,
    family_invite_query: String,
    family_invite_role: FamilyRole,
    family_confirm: Option<FamilyConfirm>,
    family_confirm_fresh: bool,
    family_confirm_origin: Option<egui::Id>,
    family_return_focus: Option<egui::Id>,
    family_row_epoch: u64,
    family_busy: bool,
    family_owner: SteamId,
    family_visit: Option<NativeFamilyVisit>,
    family_pending: bool,
    family_entry_focus: bool,
    /// Temporary focus owner for the embedded offline/loading status only.
    family_status_focus: Option<egui::Id>,
    family_fresh: bool,
    family_cache: Option<std::sync::Arc<model::FamilyStatus>>,
    family_notice: Option<(bool, String)>,
}

impl Default for AccountPages {
    fn default() -> Self {
        Self {
            view: AccountView::Home,
            web: Handoff::default(),
            license_filter: String::new(),
            shared_filter: String::new(),
            family_search_focus: None,
            family_search_paint: None,
            asked: [false; 4],
            loading_more: false,
            family_create_name: String::new(),
            family_renaming: false,
            family_rename_text: String::new(),
            family_invite_open: false,
            family_invite_fresh: false,
            family_invite_query: String::new(),
            family_invite_role: FamilyRole::Adult,
            family_confirm: None,
            family_confirm_fresh: false,
            family_confirm_origin: None,
            family_return_focus: None,
            family_row_epoch: 0,
            family_busy: false,
            family_owner: 0,
            family_visit: None,
            family_pending: false,
            family_entry_focus: false,
            family_status_focus: None,
            family_fresh: false,
            family_cache: None,
            family_notice: None,
        }
    }
}

fn family_owner(state: &client::State) -> SteamId {
    if state.phase == client::state::Phase::LoggedIn && state.account != "demo" { state.steam_id } else { 0 }
}

fn security_live(state: &client::State) -> bool {
    state.online() && family_owner(state) != 0
}

fn can_accept_invite(inv: &model::FamilyInvite) -> bool {
    !inv.awaiting_2fa && inv.inviter != 0 && inv.family_id != 0 && inv.role != FamilyRole::Unknown
}

fn family_role_label(role: FamilyRole) -> &'static str {
    match role {
        FamilyRole::Adult => t!("Adult"),
        FamilyRole::Child => t!("Child"),
        FamilyRole::Unknown => t!("Member"),
    }
}

fn family_role_summary(role: FamilyRole) -> &'static str {
    match role {
        FamilyRole::Adult => {
            t!("Adult · can manage invites and members; parental controls are set on Steam's website.")
        }
        FamilyRole::Child => {
            t!("Child · play limits and purchase requests are read-only here and managed on Steam's website.")
        }
        FamilyRole::Unknown => t!("Member role not confirmed by Steam yet."),
    }
}

fn parental_controls_boundary_notice(role: FamilyRole) -> &'static str {
    match role {
        FamilyRole::Child => {
            t!("Parental controls, playtime limits, and purchase requests are read-only in Aurora and require Steam's official website.")
        }
        FamilyRole::Adult | FamilyRole::Unknown => {
            t!("Parental controls, child restrictions, and purchase approvals cannot be changed locally in Aurora. Open Steam's official website to manage them.")
        }
    }
}

fn shared_game_ownership_label(
    owners: &[SteamId],
    me: SteamId,
    excluded: bool,
    mut resolve_name: impl FnMut(SteamId) -> String,
) -> String {
    let resolved: Vec<String> = owners
        .iter()
        .map(|o| {
            if *o == me {
                t!("you").to_string()
            } else {
                let name = resolve_name(*o);
                if name.trim().is_empty() {
                    o.to_string()
                } else {
                    name
                }
            }
        })
        .collect();
    let mut line = if resolved.is_empty() {
        t!("Family library copy (owner unknown)").to_string()
    } else if resolved.len() > 1 {
        t!(
            "Owned by {names} ({n} copies)",
            names = resolved.join(", "),
            n = resolved.len()
        )
    } else {
        t!("Owned by {names}", names = resolved.join(", "))
    };
    if excluded {
        line.push_str(&format!("  ·  {}", t!("can't be shared")));
    }
    line
}

fn family_matches(me: SteamId, status: &model::FamilyStatus) -> bool {
    client::family::status_matches_viewer(me, status)
}

// Compare to the ordered reducer, not just the Steam ID in a late reply.
fn current_family_status(state: &client::State, status: &model::FamilyStatus) -> bool {
    let me = family_owner(state);
    let Some(Ok(live)) = state.family.as_ref() else { return false };
    if !state.online() || !family_matches(me, status) || live.role != status.role
        || live.invites != status.invites { return false; }
    match (&status.family, &live.family) {
        (None, None) => true, // Verified invitations may arrive after leaving.
        (Some(group), Some(now)) => client::family::family_guard_scope(state).is_some()
            && group.id == now.id && group.invites == now.invites
            && group.members.len() == now.members.len()
            // Both rosters have already passed the unique-member check.
            // A permutation is not a revocation; role/rejoin still is.
            && group.members.iter().all(|a| now.members.iter().any(|b|
                (a.steam_id, a.role, a.joined) == (b.steam_id, b.role, b.joined))),
        _ => false,
    }
}

// Only surface bounded, user-facing validation messages. Transport details
// can contain Steam IDs and must not be reflected into the family screen.
fn family_error_label(reason: &str) -> &'static str {
    match reason {
        "Family name cannot be empty" => t!("Family name cannot be empty"),
        "Family name is too long (64 characters max)" => t!("Family name is too long (64 characters max)"),
        "Invalid Steam ID" => t!("Invalid Steam ID"),
        "Invalid family role" => t!("Invalid family role"),
        _ => t!("Steam could not complete this family action."),
    }
}

fn language() -> String {
    i18n::language().steam_name().to_string()
}

fn date(unix: Option<u64>) -> String {
    unix.map(ui::date).unwrap_or_else(|| "—".into())
}

/// "Loading…", or the error with a Retry button. True when Retry is pressed.
fn not_ready<T>(ui: &mut Ui, t: &Theme, r: Option<&Result<T, String>>) -> bool {
    match r {
        None => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(w::text(t!("Loading…"), 13.5, t.text_dim));
            });
            false
        }
        Some(Err(e)) => {
            ui.label(w::text(t!("Steam didn't answer: {error}", error = e), 13.5, t.danger));
            ui.add_space(6.0);
            w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked()
        }
        Some(Ok(_)) => false,
    }
}

fn section(ui: &mut Ui, t: &Theme, title: &str) {
    ui.add_space(14.0);
    ui.label(w::caption_text(t, title));
    ui.add_space(6.0);
}

/// Cells of one table row, left to right, with fixed widths (the last
/// takes what's left). Returns the row's rect.
fn row(ui: &mut Ui, t: &Theme, widths: &[f32], striped: bool, mut cell: impl FnMut(usize, &mut Ui)) -> Rect {
    let frame = egui::Frame::new().fill(if striped { t.surface } else { Color32::TRANSPARENT }).inner_margin(Margin::symmetric(10, 7)).corner_radius(t.corner_small());
    frame
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                for (i, wdt) in widths.iter().enumerate() {
                    let width = if i + 1 == widths.len() { ui.available_width().max(*wdt) } else { *wdt };
                    ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_width(width);
                        cell(i, ui);
                    });
                }
            });
        })
        .response
        .rect
}

fn wrapped(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).wrap());
}

impl AccountPages {
    /// Back to the account overview, above each page.
    fn header(&mut self, ui: &mut Ui, t: &Theme, title: &str, subtitle: Option<&str>) {
        if w::button(ui, t, Some(icons::CARET_LEFT), t!("Account"), w::Kind::Ghost, w::Size::Sm).clicked() {
            self.web.clear();
            self.loading_more = false;
            self.view = AccountView::Home;
        }
        ui.add_space(4.0);
        w::page_title(ui, t, title, subtitle);
    }

    /// Opening a page asks Steam again (the data can change any time).
    pub fn open(&mut self, view: AccountView) {
        self.web.clear();
        self.view = view;
        self.asked = [false; 4];
        self.loading_more = false;
        self.discard_family_edits();
    }

    pub fn show(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        match self.view {
            AccountView::Home => {}
            AccountView::Details => self.details(ui, t, ctx),
            AccountView::Purchases => self.purchases(ui, t, ctx),
            AccountView::Licenses => self.licenses(ui, t, ctx),
        }
    }

    pub(super) fn reset_security(&mut self) {
        self.web.clear();
        self.asked[0] = false;
    }

    pub fn ask_security(&mut self, ctx: &mut Ctx) {
        if !security_live(ctx.state) {
            return;
        }
        if !self.asked[0] {
            self.asked[0] = true;
            ctx.send(Command::LoadAccountSecurity);
        }
    }

    /// Sensitive security, contact, and parental-control changes only open on
    /// Steam's website; never mutate local account/family state or fake completion.
    fn request_web_action(&mut self, ui: &Ui, ctx: &Ctx, site: Site) {
        self.web.request(ui, ctx, site);
    }

    fn details(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.header(ui, t, t!("Account details"), Some(t!("Your account's contact, security and sign-in details.")));
        let live = security_live(ctx.state);
        self.ask_security(ctx);
        let security = ctx.state.account_security.clone();

        section(ui, t, t!("Steam account"));
        info_row(ui, t, t!("Account name"), &ctx.state.account, None);
        info_row(ui, t, t!("Steam ID"), &ctx.state.steam_id.to_string(), None);
        // The store country follows the wallet's currency, like Steam's page.
        let country = model::store_country(ctx.state.wallet.map(|(_, c)| c), &ctx.state.country).map(|c| c.to_uppercase()).unwrap_or_else(|| "—".into());
        info_row(ui, t, t!("Store country"), &country, None);
        let balance = ctx.state.wallet.map(|(b, c)| model::format_money(b, c)).unwrap_or_else(|| "—".into());
        if info_row(ui, t, t!("Steam Wallet"), &balance, Some(t!("Purchase history"))) {
            self.open(AccountView::Purchases);
        }
        let vac = match ctx.state.profiles.get(&ctx.state.steam_id) {
            Some(p) if p.vac_banned => t!("VAC bans on record").to_string(),
            Some(_) => t!("No VAC bans").to_string(),
            None => "…".into(),
        };
        info_row(ui, t, t!("VAC status"), &vac, None);

        section(ui, t, t!("Contact"));
        wrapped(ui, w::text(t!("Account security and contact changes open on Steam's website and aren't completed locally."), 12.5, t.text_dim));
        ui.add_space(4.0);
        let email = ctx.state.email.as_ref().map(|(e, ok)| if *ok { format!("{e}  ·  {}", t!("verified")) } else { format!("{e}  ·  {}", t!("not verified")) }).unwrap_or_else(|| "—".into());
        if info_row(ui, t, t!("Email address"), &email, Some(t!("Change email address"))) {
            self.request_web_action(ui, ctx, Site::Email);
        }
        let phone = match &security {
            Some(Ok(s)) if s.phone_verified => t!("A verified phone number is on your account").to_string(),
            _ if client::STANDALONE_ARM || !live => t!("Unknown").to_string(),
            Some(Ok(_)) => t!("No phone number").to_string(),
            _ => "…".into(),
        };
        if info_row(ui, t, t!("Phone number"), &phone, Some(t!("Manage phone number"))) {
            self.request_web_action(ui, ctx, Site::Phone);
        }

        section(ui, t, t!("Security"));
        if live && not_ready(ui, t, security.as_ref()) {
            self.asked[0] = false;
        }
        if let Some(Ok(s)) = &security {
            let guard = if s.authenticator {
                t!("Steam Guard Mobile Authenticator, since {date}", date = date(s.authenticator_since)).to_string()
            } else if s.steam_guard {
                t!("Codes by email, since {date}", date = date(s.steam_guard_since)).to_string()
            } else {
                (if client::STANDALONE_ARM { t!("Unknown") } else { t!("Off: your account isn't protected") }).to_string()
            };
            if info_row(ui, t, t!("Steam Guard"), &guard, Some(t!("Manage Steam Guard"))) {
                self.request_web_action(ui, ctx, Site::Guard);
            }
            let password = match (s.password_changed, s.password_reset) {
                (Some(c), _) => t!("Last changed: {date}", date = date(Some(c))).to_string(),
                (None, Some(r)) => t!("Last reset: {date}", date = date(Some(r))).to_string(),
                _ => "—".to_string(),
            };
            if info_row(ui, t, t!("Password"), &password, Some(t!("Change password"))) {
                self.request_web_action(ui, ctx, Site::Password);
            }
            if info_row(ui, t, t!("Authorized devices"), t!("See and remove devices signed in to your account"), Some(t!("Manage devices"))) {
                self.request_web_action(ui, ctx, Site::Devices);
            }
            if s.email_changed.is_some() {
                info_row(ui, t, t!("Email address last changed"), &date(s.email_changed), None);
            }
            if !s.devices.is_empty() {
                section(ui, t, t!("Computers Steam Guard remembers"));
                for d in &s.devices {
                    let name = if d.name.is_empty() { t!("Unnamed computer").to_string() } else { d.name.clone() };
                    let value = [date(d.since), d.ip.clone()].into_iter().filter(|s| !s.is_empty() && s != "—").collect::<Vec<_>>().join("  ·  ");
                    info_row(ui, t, &name, &value, None);
                }
            }
        } else if client::STANDALONE_ARM || !live {
            if info_row(ui, t, t!("Steam Guard"), t!("Unknown"), Some(t!("Manage Steam Guard"))) {
                self.request_web_action(ui, ctx, Site::Guard);
            }
            if info_row(ui, t, t!("Password"), "—", Some(t!("Change password"))) {
                self.request_web_action(ui, ctx, Site::Password);
            }
            if info_row(ui, t, t!("Authorized devices"), t!("See and remove devices signed in to your account"), Some(t!("Manage devices"))) {
                self.request_web_action(ui, ctx, Site::Devices);
            }
        }
    }

    fn purchases(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.header(ui, t, t!("Purchase history"), Some(t!("Store and in-game purchases, gifts, refunds, wallet and Market transactions.")));
        let live = security_live(ctx.state);
        if live && !self.asked[1] {
            self.asked[1] = true;
            self.loading_more = false;
            ctx.send(Command::LoadPurchases { language: language(), cursor: None });
        } else if !live {
            self.loading_more = false;
        }
        let page = ctx.state.purchases.clone();
        if !live && page.is_none() {
            wrapped(ui, w::text(t!("Connect to Steam to view this page."), 13.5, t.text_dim));
            return;
        }
        if live && not_ready(ui, t, page.as_ref()) {
            self.asked[1] = false;
        }
        let Some(Ok(page)) = page else { return };
        if page.rows.is_empty() {
            ui.label(w::text(t!("No purchases yet."), 14.0, t.text_dim));
            return;
        }
        const WIDTHS: [f32; 5] = [92.0, 260.0, 150.0, 96.0, 110.0];
        row(ui, t, &WIDTHS, false, |i, ui| {
            let h = [t!("DATE"), t!("ITEMS"), t!("TYPE"), t!("TOTAL"), t!("WALLET")][i];
            ui.label(w::text_bold(h, 10.5, t.text_faint));
        });
        for (n, p) in page.rows.iter().enumerate() {
            let dim = if p.refunded { t.text_faint } else { t.text };
            row(ui, t, &WIDTHS, n % 2 == 0, |i, ui| match i {
                0 => wrapped(ui, w::text(&p.date, 12.5, t.text_dim)),
                1 => {
                    let mut lines = p.items.iter();
                    if let Some(first) = lines.next() {
                        wrapped(ui, w::text_medium(first, 13.0, dim));
                    }
                    for l in lines {
                        wrapped(ui, w::text(l, 12.0, t.text_dim));
                    }
                }
                2 => {
                    wrapped(ui, w::text(&p.kind, 12.5, dim));
                    if !p.payment.is_empty() {
                        wrapped(ui, w::text(&p.payment, 11.5, t.text_faint));
                    }
                }
                3 => {
                    let mut total = w::text_medium(&p.total, 13.0, dim);
                    if p.refunded {
                        total = total.strikethrough();
                    }
                    wrapped(ui, total);
                }
                _ => {
                    if !p.wallet_change.is_empty() {
                        let up = p.wallet_change.starts_with('+');
                        wrapped(ui, w::text_medium(&p.wallet_change, 12.5, if up { t.play } else { t.text_dim }));
                    }
                    if !p.wallet_balance.is_empty() {
                        wrapped(ui, w::text(&p.wallet_balance, 11.5, t.text_faint));
                    }
                }
            });
        }
        ui.add_space(10.0);
        if live && let Some(cursor) = &page.more {
            if self.loading_more {
                ui.spinner();
            } else if w::button(ui, t, None, t!("Load more transactions"), w::Kind::Secondary, w::Size::Md).clicked() {
                self.loading_more = true;
                ctx.send(Command::LoadPurchases { language: language(), cursor: Some(cursor.clone()) });
            }
        }
        ui.add_space(6.0);
        ui.label(w::text(t!("For help with a purchase, Steam Support has a page per transaction."), 12.0, t.text_faint));
        if w::button(ui, t, Some(icons::QUESTION), t!("Steam Support"), w::Kind::Ghost, w::Size::Sm).clicked() {
            ctx.navigate("support", None);
        }
    }

    fn licenses(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.header(ui, t, t!("Licenses and product key activations"), Some(t!("Every game, DLC and package on your account, and how you got it.")));
        let live = security_live(ctx.state);
        if live && !self.asked[2] {
            self.asked[2] = true;
            ctx.send(Command::LoadLicenses { language: language() });
        }
        let list = ctx.state.licenses.clone();
        if !live && list.is_none() {
            wrapped(ui, w::text(t!("Connect to Steam to view this page."), 13.5, t.text_dim));
            return;
        }
        if live && not_ready(ui, t, list.as_ref()) {
            self.asked[2] = false;
        }
        let Some(Ok(list)) = list else { return };
        ui.horizontal(|ui| {
            w::search(ui, t, &mut self.license_filter, t!("Search licenses"), 320.0);
            ui.add_space(12.0);
            ui.label(w::text(t!("{n} licenses", n = list.len()), 13.0, t.text_dim));
        });
        ui.add_space(8.0);
        let needle = self.license_filter.to_lowercase();
        const WIDTHS: [f32; 3] = [100.0, 440.0, 160.0];
        row(ui, t, &WIDTHS, false, |i, ui| {
            ui.label(w::text_bold([t!("DATE"), t!("ITEM"), t!("ACQUISITION METHOD")][i], 10.5, t.text_faint));
        });
        for (n, l) in list.iter().filter(|l| needle.is_empty() || l.name.to_lowercase().contains(&needle)).enumerate() {
            row(ui, t, &WIDTHS, n % 2 == 0, |i, ui| match i {
                0 => wrapped(ui, w::text(&l.date, 12.5, t.text_dim)),
                1 => wrapped(ui, w::text(&l.name, 13.0, t.text)),
                _ => wrapped(ui, w::text(&l.method, 12.5, t.text_dim)),
            });
        }
    }

    fn retire_family_library_search(&mut self) {
        self.family_search_paint = None;
        if let Some(prior) = self.family_search_focus.take() {
            prior.ctx.memory_mut(|m| m.surrender_focus(prior.id));
            // Don't retire a different invite/rename editor's marker.
            prior.ctx.data_mut(|d| {
                if d.get_temp::<(egui::Id, u64, bool)>(family_search_focus_key())
                    .is_some_and(|(id, _, _)| id == prior.id)
                {
                    d.remove::<(egui::Id, u64, bool)>(family_search_focus_key());
                    d.remove::<bool>(family_text_editing_key());
                }
            });
        }
    }

    fn family_library_search(&mut self, ui: &mut Ui, t: &Theme, embedded: bool, eligible: bool) -> egui::Response {
        let before = ui.memory(|m| m.focused());
        let previous = self.family_search_focus.as_ref()
            .filter(|p| before == Some(p.id)).is_some_and(|p| p.composing);
        let (composing, ime_fenced) = family_search_ime(ui, previous);
        let escape = ui.input(|i| i.raw.events.iter().any(|e| matches!(e,
            egui::Event::Key { key: egui::Key::Escape, pressed: true, modifiers, .. }
                if !modifiers.any())));
        let field = if embedded {
            ui.add_enabled_ui(eligible, |ui|
                w::search(ui, t, &mut self.shared_filter, t!("Search the family library"), 320.0)).inner
        } else {
            w::search(ui, t, &mut self.shared_filter, t!("Search the family library"), 320.0)
        };
        if embedded && eligible && ui.is_enabled() && ui.is_visible()
            && field.rect.intersects(ui.clip_rect())
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true))
        {
            if escape && !ime_fenced && (field.has_focus() || before == Some(field.id)) {
                // Physical Escape belongs to this field first, not the page.
                let _ = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
                field.surrender_focus();
                ui.ctx().data_mut(|d| d.insert_temp(family_search_escape_hold_key(), true));
            } else if field.has_focus() {
                // TextEdit normally releases focus on Escape before the host
                // gets a chance to classify it. Keep its existing arrow/tab
                // behavior while we own Escape (native composition first).
                ui.memory_mut(|m| m.set_focus_lock_filter(field.id, egui::EventFilter {
                    horizontal_arrows: true, vertical_arrows: true, escape: true, ..Default::default()
                }));
                self.family_search_paint = Some(FamilyLibrarySearchFocus {
                    ctx: ui.ctx().clone(), id: field.id, composing,
                });
            }
        }
        field
    }

    fn finish_family_library_search(&mut self, ui: &Ui, embedded: bool) {
        let painted = self.family_search_paint.take();
        let eligible = painted.as_ref().is_some_and(|p| embedded && !self.family_owns_dialog()
            && ui.is_enabled() && ui.is_visible() && ui.memory(|m| m.has_focus(p.id))
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true)));
        if eligible {
            let next = painted.expect("verified current search paint");
            let id = next.id;
            let composing = next.composing;
            self.family_search_focus = Some(next);
            let frame = ui.ctx().cumulative_frame_nr();
            ui.ctx().data_mut(|d| {
                d.insert_temp(family_text_editing_key(), true);
                d.insert_temp(family_search_focus_key(), (id, frame, composing));
            });
        } else {
            // The base field may have acquired focus in the same pass that
            // opens a modal, even without a previous search lease.
            if let Some(painted) = painted {
                painted.ctx.memory_mut(|m| m.surrender_focus(painted.id));
            }
            self.retire_family_library_search();
        }
    }

    fn discard_family_edits(&mut self) {
        self.retire_family_library_search();
        self.family_confirm = None;
        self.family_confirm_fresh = false;
        self.family_confirm_origin = None;
        self.family_return_focus = None;
        self.family_invite_open = false;
        self.family_invite_query.clear();
        self.family_invite_role = FamilyRole::Adult;
        self.family_renaming = false;
        self.family_rename_text.clear();
        self.family_create_name.clear();
    }

    /// Re-entering from the BP back stack must not replay an old draft or
    /// destructive confirmation. Do not cancel or resubmit a live operation.
    pub(super) fn enter_family_management(&mut self) {
        self.family_row_epoch = self.family_row_epoch.wrapping_add(1);
        self.discard_family_edits();
        self.family_entry_focus = true;
        self.family_status_focus = None;
        if !self.family_pending && !self.family_busy {
            self.asked[3] = false;
            self.family_fresh = false;
        }
    }

    fn family_owns_dialog(&self) -> bool {
        self.family_confirm.is_some() || self.family_invite_open || self.family_renaming
    }

    // Waiting for fresh data must not focus a destructive action. Hand off
    // once to Refresh, but never steal focus back from navigation or a dialog.
    fn claim_family_entry(&mut self, id: egui::Id, focused: Option<egui::Id>, temporary: bool) -> bool {
        if self.family_owns_dialog() { return false; }
        if self.family_entry_focus {
            self.family_entry_focus = false;
            self.family_status_focus = temporary.then_some(id);
            return true;
        }
        if let Some(previous) = self.family_status_focus {
            if previous != id && (focused.is_none() || focused == Some(previous)) {
                self.family_status_focus = temporary.then_some(id);
                return true;
            }
            if focused.is_some() && focused != Some(previous) {
                self.family_status_focus = None;
            }
        }
        false
    }

    fn family_status_line(&mut self, ui: &mut Ui, t: &Theme, text: &str, embedded: bool) {
        let label = egui::Label::new(w::text(text, 13.5, t.text_dim)).wrap();
        if embedded {
            let status = ui.add(label.sense(egui::Sense::focusable_noninteractive()));
            if self.claim_family_entry(status.id, ui.memory(|m| m.focused()), true) {
                status.request_focus();
            }
        } else {
            ui.add(label);
        }
    }

    fn open_family_confirm(&mut self, confirm: FamilyConfirm) {
        self.family_confirm = Some(confirm);
        self.family_confirm_fresh = true;
        self.family_confirm_origin = None;
    }

    fn open_family_row_confirm(&mut self, confirm: FamilyConfirm, origin: egui::Id) {
        self.open_family_confirm(confirm);
        self.family_confirm_origin = Some(origin);
    }

    fn family_action_scope(&self, embedded: bool, group: u64, role: FamilyRole) -> egui::Id {
        egui::Id::unique(("family-roster-action", embedded, self.family_owner, self.family_row_epoch, group, role.to_steam()))
    }

    fn family_row_click(&self, ui: &Ui, button: &egui::Response) -> bool {
        let Some(opener) = self.family_return_focus else { return button.clicked() };
        // The cancel frame belongs to the modal. The next paint may return
        // focus only to its exact, fully visible opener, and is not an action.
        if button.id == opener && button.enabled() && ui.clip_rect().contains_rect(button.rect)
            && ui.input(|i| i.viewport().focused.unwrap_or(i.raw.focused)
                && i.viewport().minimized != Some(true))
        {
            button.request_focus();
        }
        false
    }

    fn sync_family_visit(&mut self, state: &client::State) {
        let next = NativeFamilyVisit::current(state);
        if self.family_visit.as_ref().is_some_and(|old| !old.same(&next)) {
            self.web.clear();
            self.invalidate_family();
            if state.online() || next.owner != self.family_owner {
                self.family_cache = None;
                self.shared_filter.clear();
                self.family_notice = None;
            }
        }
        self.family_visit = Some(next);
    }

    fn bind_family(&mut self, owner: SteamId) {
        if self.family_owner != owner {
            self.family_owner = owner;
            self.family_cache = None;
            self.shared_filter.clear();
            self.family_notice = None;
            self.invalidate_family();
        }
    }

    fn invalidate_family(&mut self) {
        self.family_row_epoch = self.family_row_epoch.wrapping_add(1);
        self.discard_family_edits();
        self.family_busy = false;
        self.family_fresh = false;
        self.family_pending = false;
        self.asked[3] = false;
    }

    fn request_family(&mut self, online: bool) -> bool {
        if !online || self.family_owner == 0 || self.family_busy || self.family_pending || self.asked[3] {
            return false;
        }
        self.family_pending = true;
        self.family_fresh = false;
        self.asked[3] = true;
        self.discard_family_edits();
        true
    }

    pub(super) fn family_event(&mut self, event: &client::Event, state: &client::State) {
        use client::Event;
        self.sync_family_visit(state);
        if matches!(event, Event::Purchases { .. }) {
            self.loading_more = false;
        }
        if self.family_owner != 0 && (state.phase != client::state::Phase::LoggedIn || state.steam_id != self.family_owner) {
            self.web.clear();
            self.asked = [false; 4];
            self.loading_more = false;
            self.license_filter.clear();
            self.view = AccountView::Home;
            self.bind_family(0);
        }
        if !matches!(
            event,
            Event::LoggedIn { .. }
                | Event::LoggedOut { .. }
                | Event::ConnectionError { .. }
                | Event::LoginFailed(_)
                | Event::LoginCancelled
                | Event::Link(_)
                | Event::Family { .. }
                | Event::FamilyAction(..)
        ) {
            return;
        }
        let me = family_owner(state);
        if matches!(
            event,
            Event::LoggedOut { .. }
                | Event::ConnectionError { .. }
                | Event::LoginFailed(_)
                | Event::LoginCancelled
        ) {
            self.web.clear();
            self.asked = [false; 4];
            self.loading_more = false;
            self.license_filter.clear();
            self.view = AccountView::Home;
            self.bind_family(0);
            self.invalidate_family();
            return;
        }
        let owner_changed = self.family_owner != 0 && self.family_owner != me;
        self.bind_family(me);
        if !state.online() || matches!(event, Event::LoggedIn { .. }) {
            self.web.clear();
            self.asked = [false; 4];
            self.loading_more = false;
            if owner_changed || me == 0 {
                self.license_filter.clear();
                self.view = AccountView::Home;
            }
            self.invalidate_family();
            return;
        }
        if matches!(event, Event::FamilyAction(Ok(FamilyActionDone::Left | FamilyActionDone::Deleted))) {
            self.family_row_epoch = self.family_row_epoch.wrapping_add(1);
            self.family_cache = None;
            self.family_fresh = false;
            self.discard_family_edits();
            self.web.clear();
        }
        match event {
            Event::Family { steam_id, result } if me != 0 && *steam_id == me => {
                if let Ok(status) = result && !current_family_status(state, status) {
                    self.family_cache = None;
                    self.family_fresh = false;
                    self.discard_family_edits();
                    // Only the trusted reload can settle the post-mutation wait.
                    return;
                }
                self.family_pending = false;
                self.asked[3] = true;
                self.discard_family_edits();
                self.family_fresh = false;
                if let Ok(status) = result {
                    let scope = |s: &model::FamilyStatus| s.family.as_ref().and_then(|f|
                        f.members.iter().find(|m| m.steam_id == me).map(|m| (f.id, m.role, m.joined)));
                    if self.family_cache.as_deref().and_then(scope) != scope(status) {
                        // Do not let a later promotion or same-ID rejoin bring
                        // back an action focused under an earlier authority.
                        self.family_row_epoch = self.family_row_epoch.wrapping_add(1);
                    }
                    if self.family_cache.as_ref().and_then(|s| s.family.as_ref()).map(|f| f.id)
                        != status.family.as_ref().map(|f| f.id)
                    {
                        self.shared_filter.clear();
                    }
                    self.family_cache = Some(std::sync::Arc::new(status.clone()));
                    self.family_fresh = true;
                }
            }
            Event::FamilyAction(result) if self.family_busy && me != 0 => {
                self.family_busy = false;
                if result.is_ok() && !matches!(result, Ok(FamilyActionDone::InviteResent)) {
                    // These operations already schedule a reload. Never edit the pre-action snapshot.
                    self.family_cache = None;
                    self.family_fresh = false;
                    self.family_pending = true;
                    self.discard_family_edits();
                }
                self.family_result(result);
            }
            _ => {}
        }
    }

    fn family_result(&mut self, result: &Result<FamilyActionDone, String>) {
        self.family_notice = Some(match result {
            Ok(FamilyActionDone::Created) => {
                self.family_create_name.clear();
                (false, t!("Steam Family created.").to_string())
            }
            Ok(FamilyActionDone::Renamed) => {
                self.family_renaming = false;
                (false, t!("Family name updated.").to_string())
            }
            Ok(FamilyActionDone::Invited { needs_2fa: true }) => (false, t!("Invitation sent. Confirm it in your Steam Mobile App if prompted.").to_string()),
            Ok(FamilyActionDone::Invited { needs_2fa: false }) => (false, t!("Invitation sent.").to_string()),
            Ok(FamilyActionDone::InviteCancelled) => (false, t!("Invitation cancelled.").to_string()),
            Ok(FamilyActionDone::InviteResent) => (false, t!("Invitation resent.").to_string()),
            Ok(FamilyActionDone::Joined { needs_2fa: true }) => (false, t!("Join request sent. Confirm it in your Steam Mobile App if prompted.").to_string()),
            Ok(FamilyActionDone::Joined { needs_2fa: false }) => (false, t!("You joined the Steam Family.").to_string()),
            Ok(FamilyActionDone::Removed) => (false, t!("Member removed from the family.").to_string()),
            Ok(FamilyActionDone::Left) => (false, t!("You left the Steam Family.").to_string()),
            Ok(FamilyActionDone::Deleted) => (false, t!("Steam Family deleted.").to_string()),
            Err(reason) => (true, family_error_label(reason).to_string()),
        });
    }

    fn family_notice_banner(&mut self, ui: &mut Ui, t: &Theme) {
        let Some((is_err, msg)) = self.family_notice.clone() else { return };
        let accent = if is_err { t.danger } else { t.accent };
        egui::Frame::new()
            .fill(accent.gamma_multiply(0.14))
            .stroke(egui::Stroke::new(1.0, accent.gamma_multiply(0.45)))
            .corner_radius(t.corner_small())
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    wrapped(ui, w::text(&msg, 13.0, if is_err { t.danger } else { t.text }));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::X), "", w::Kind::Ghost, w::Size::Sm).clicked() {
                            self.family_notice = None;
                        }
                    });
                });
            });
        ui.add_space(10.0);
    }

    fn family_confirm_matches(&self, confirm: &FamilyConfirm, me: SteamId) -> bool {
        let Some(status) = self.family_cache.as_deref() else { return false };
        if !family_matches(me, status) {
            return false;
        }
        match confirm {
            FamilyConfirm::Leave { family_id, .. } => {
                status.family.as_ref().is_some_and(|f| f.id == *family_id && f.members.iter().any(|m| m.steam_id == me))
            }
            FamilyConfirm::RemoveMember { family_id, steam_id, .. } => {
                status.role == FamilyRole::Adult
                    && *steam_id != 0
                    && *steam_id != me
                    && status.family.as_ref().is_some_and(|f| f.id == *family_id && f.members.iter().any(|m| m.steam_id == *steam_id))
            }
            FamilyConfirm::CancelInvite { family_id, steam_id, .. } => {
                status.role == FamilyRole::Adult
                    && *steam_id != 0
                    && *steam_id != me
                    && status.family.as_ref().is_some_and(|f| f.id == *family_id && f.invites.iter().any(|(id, _)| *id == *steam_id))
            }
            FamilyConfirm::DeclineInvite { family_id, .. } => {
                status.family.is_none() && status.invites.iter().any(|inv| inv.family_id == *family_id)
            }
            FamilyConfirm::DeleteFamily { family_id, .. } => {
                status.role == FamilyRole::Adult
                    && status.family.as_ref().is_some_and(|f| f.id == *family_id && f.members.len() <= 1)
            }
        }
    }

    fn resolve_family_confirm(&mut self, state: &client::State, confirmed: bool, cancelled: bool) -> Option<Command> {
        let confirm = self.family_confirm.as_ref()?.clone();
        let me = family_owner(state);
        let live = state.online()
            && me != 0
            && me == self.family_owner
            && self.family_fresh
            && !self.family_busy
            && self.family_visit.as_ref().is_some_and(|v| v.same(&NativeFamilyVisit::current(state)))
            && self.family_cache.as_deref().is_some_and(|s| current_family_status(state, s))
            && self.family_confirm_matches(&confirm, me);
        if cancelled || !live {
            self.family_confirm = None;
            self.family_confirm_fresh = false;
            let origin = self.family_confirm_origin.take();
            self.family_return_focus = if cancelled && live { origin } else { None };
            return None;
        }
        if !confirmed {
            return None;
        }
        self.family_confirm = None;
        self.family_confirm_fresh = false;
        self.family_confirm_origin = None;
        self.family_busy = true;
        Some(match confirm {
            FamilyConfirm::Leave { family_id, .. } => Command::RemoveFromFamily { family_id, steam_id: me, language: language() },
            FamilyConfirm::RemoveMember { family_id, steam_id, .. } => Command::RemoveFromFamily { family_id, steam_id, language: language() },
            FamilyConfirm::CancelInvite { family_id, steam_id, .. } => Command::CancelFamilyInvite { family_id, steam_id, language: language() },
            FamilyConfirm::DeclineInvite { family_id, .. } => Command::CancelFamilyInvite { family_id, steam_id: me, language: language() },
            FamilyConfirm::DeleteFamily { family_id, .. } => Command::DeleteFamily { family_id, language: language() },
        })
    }

    fn family_confirm_modal(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        let Some(confirm) = self.family_confirm.clone() else { return };
        let fresh = std::mem::take(&mut self.family_confirm_fresh);
        let (title, body, action_label) = match &confirm {
            FamilyConfirm::Leave { family_name, .. } => (
                t!("Leave {name}?", name = family_name).to_string(),
                t!("You won't be able to join or create another Steam Family for 1 year after joining your previous family.").to_string(),
                t!("Leave family").to_string(),
            ),
            FamilyConfirm::RemoveMember { name, .. } => (
                t!("Remove {name}?", name = name).to_string(),
                t!("They will lose access to shared games, and their slot will be on cooldown for 1 year.").to_string(),
                t!("Remove").to_string(),
            ),
            FamilyConfirm::CancelInvite { name, .. } => (
                t!("Cancel invitation?").to_string(),
                t!("Cancel the pending family invitation for {name}?", name = name).to_string(),
                t!("Cancel invite").to_string(),
            ),
            FamilyConfirm::DeclineInvite { inviter_name, .. } => (
                t!("Decline invitation?").to_string(),
                t!("Decline the Steam Family invitation from {name}?", name = inviter_name).to_string(),
                t!("Decline").to_string(),
            ),
            FamilyConfirm::DeleteFamily { family_name, .. } => (
                t!("Delete {name}?", name = family_name).to_string(),
                t!("This permanently deletes the Steam Family.").to_string(),
                t!("Delete family").to_string(),
            ),
        };
        let (mut confirmed, mut cancelled) = (false, false);
        let modal = w::modal(ui.ctx(), egui::Id::unique("confirm-family-action")).show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.label(w::text_bold(&title, 18.0, t.text));
            ui.add_space(8.0);
            wrapped(ui, w::text(&body, 13.5, t.text_dim));
            ui.add_space(20.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                confirmed = w::button(ui, t, None, &action_label, w::Kind::Danger, w::Size::Md).clicked();
                let cancel_btn = w::button(ui, t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                if fresh {
                    cancel_btn.request_focus();
                }
                cancelled = cancel_btn.clicked();
            });
        });
        cancelled |= modal.should_close()
            || ui.ctx().input(|i| {
                i.key_pressed(egui::Key::Escape)
                    || !i.viewport().focused.unwrap_or(i.raw.focused)
                    || i.viewport().minimized == Some(true)
                    || i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
            });
        if let Some(cmd) = self.resolve_family_confirm(ctx.state, confirmed && !fresh, cancelled) {
            ctx.send(cmd);
        }
    }

    fn family_invite_modal(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, family: &model::Family) {
        if !self.family_invite_open {
            return;
        }
        let mut close = false;
        let fresh = std::mem::take(&mut self.family_invite_fresh);
        let mut chosen: Option<SteamId> = None;
        let me = ctx.state.steam_id;
        let already = |id: SteamId| id == me || family.members.iter().any(|m| m.steam_id == id) || family.invites.iter().any(|(i, _)| *i == id);

        let modal = w::modal(ui.ctx(), egui::Id::unique("family-invite-member")).show(ui.ctx(), |ui| {
            ui.set_width(480.0);
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Invite to family"), 18.0, t.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cancel = w::button(ui, t, Some(icons::X), "", w::Kind::Ghost, w::Size::Sm);
                    if fresh { cancel.request_focus(); }
                    if !fresh && cancel.clicked() { close = true; }
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(w::text(t!("Role:"), 13.0, t.text_dim));
                let adult_kind = if self.family_invite_role == FamilyRole::Adult { w::Kind::Primary } else { w::Kind::Secondary };
                let child_kind = if self.family_invite_role == FamilyRole::Child { w::Kind::Primary } else { w::Kind::Secondary };
                if w::button(ui, t, None, t!("Adult"), adult_kind, w::Size::Sm).clicked() {
                    self.family_invite_role = FamilyRole::Adult;
                }
                if w::button(ui, t, None, t!("Child"), child_kind, w::Size::Sm).clicked() {
                    self.family_invite_role = FamilyRole::Child;
                }
            });
            ui.add_space(4.0);
            let role_note = family_role_summary(self.family_invite_role);
            wrapped(ui, w::text(role_note, 12.0, t.text_dim));
            ui.add_space(10.0);
            let field = w::search(ui, t, &mut self.family_invite_query, t!("Search friends or enter a SteamID64"), ui.available_width());
            if field.has_focus() { ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("bp_family_text_editing"), true)); }
            ui.add_space(8.0);

            let trimmed = self.family_invite_query.trim();
            if let Ok(parsed_id) = trimmed.parse::<u64>()
                && parsed_id >= 76_561_197_960_265_728
                && !already(parsed_id)
            {
                ui.horizontal(|ui| {
                    ui.label(w::text(t!("SteamID: {id}", id = parsed_id), 13.0, t.text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if w::button(ui, t, Some(icons::USER_PLUS), t!("Invite"), w::Kind::Primary, w::Size::Sm).clicked() {
                            chosen = Some(parsed_id);
                        }
                    });
                });
                ui.add_space(6.0);
            }

            let needle = trimmed.to_lowercase();
            let mut friends: Vec<(SteamId, String, Option<String>)> = ctx
                .state
                .friends
                .iter()
                .filter(|(id, rel)| **rel == Relationship::Friend && !already(**id))
                .map(|(id, _)| {
                    let p = ctx.state.persona(*id);
                    let name = if p.display_name().is_empty() { id.to_string() } else { p.display_name() };
                    (*id, name, p.avatar_hash.clone())
                })
                .filter(|(id, name, _)| needle.is_empty() || name.to_lowercase().contains(&needle) || id.to_string().contains(&needle))
                .collect();
            friends.sort_by_key(|(_, name, _)| name.to_lowercase());

            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                if friends.is_empty() {
                    ui.label(w::text(t!("No eligible friends found. You can also paste a 64-bit SteamID above."), 12.5, t.text_dim));
                } else {
                    for (id, name, avatar_hash) in friends {
                        let p = ctx.state.persona(id);
                        egui::Frame::new().inner_margin(Margin::symmetric(6, 4)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                w::avatar(ui, t, &art::avatar(avatar_hash.as_deref()), 28.0, Some(crate::shell::status_color(t, &p)));
                                ui.label(w::text_medium(&name, 13.5, t.text));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if w::button(ui, t, Some(icons::USER_PLUS), t!("Invite"), w::Kind::Secondary, w::Size::Sm).clicked() {
                                        chosen = Some(id);
                                    }
                                });
                            });
                        });
                    }
                }
            });
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if w::button(ui, t, None, t!("Close"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    close = true;
                }
            });
        });

        close |= modal.should_close()
            || ui.ctx().input(|i| {
                i.key_pressed(egui::Key::Escape)
                    || !i.viewport().focused.unwrap_or(i.raw.focused)
                    || i.viewport().minimized == Some(true)
                    || i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false)))
            });
        let live = ctx.state.online()
            && family_owner(ctx.state) == self.family_owner
            && self.family_owner != 0
            && self.family_fresh
            && !self.family_busy;
        if close || !live {
            self.family_invite_open = false;
            self.family_invite_query.clear();
        } else if let Some(steam_id) = chosen.filter(|id| !fresh && !already(*id)) {
            self.family_invite_open = false;
            self.family_invite_query.clear();
            self.family_busy = true;
            ctx.send(Command::InviteToFamily {
                family_id: family.id,
                steam_id,
                role: self.family_invite_role,
                language: language(),
            });
        }
    }

    fn family_web_parental_card(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, role: FamilyRole) {
        section(ui, t, t!("Parental controls and purchase requests"));
        w::panel(t).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    wrapped(ui, w::text(parental_controls_boundary_notice(role), 13.0, t.text_dim));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let trigger = w::button(ui, t, Some(icons::GEAR), t!("Open on Steam"), w::Kind::Secondary, w::Size::Sm);
                    self.web.family_trigger(ui, ctx, &trigger);
                });
            });
        });
    }

    pub fn family(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx) {
        self.family_page(ui, t, ctx, false, false);
    }

    pub(super) fn family_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, embedded: bool, has_header: bool) {
        self.family_search_paint = None;
        if embedded {
            ui.ctx().data_mut(|d| {
                d.remove::<bool>(family_text_editing_key());
                d.remove::<(egui::Id, u64, bool)>(family_search_focus_key());
            });
        }
        let restoring_row_focus = self.family_return_focus.is_some();
        self.draw_family_page(ui, t, ctx, embedded, has_header);
        if restoring_row_focus { self.family_return_focus = None; }
        self.finish_family_library_search(ui, embedded);
        if embedded {
            let open = self.family_owns_dialog();
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("bp_family_submodal_open"), open));
        }
    }

    fn draw_family_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, embedded: bool, has_header: bool) {
        let me = family_owner(ctx.state);
        self.sync_family_visit(ctx.state);
        self.bind_family(me);
        if self.family_fresh && !self.family_cache.as_deref().is_some_and(|s| current_family_status(ctx.state, s)) {
            self.family_fresh = false;
            if ctx.state.online() { self.family_cache = None; }
            self.discard_family_edits();
            self.web.clear();
        }
        if !has_header {
            let title = if embedded { t!("Family management") } else { t!("Family") };
            w::page_title(ui, t, title, Some(t!("Steam Families: share your library and set limits for children.")));
        }
        if me == 0 {
            self.family_status_line(ui, t, t!("Sign in to view your Steam Family."), embedded);
            return;
        }
        self.family_notice_banner(ui, t);
        let online = ctx.state.online();
        if self.request_family(online) {
            ctx.send(Command::LoadFamily { language: language() });
        }
        if embedded && online && !self.family_pending && !self.family_busy {
            ui.push_id("bp-family-safe-refresh", |ui| {
                let refresh = w::button(ui, t, Some(icons::REFRESH), t!("Refresh Steam Family"), w::Kind::Secondary, w::Size::Md);
                if self.claim_family_entry(refresh.id, ui.memory(|m| m.focused()), false) {
                    refresh.request_focus();
                }
                if refresh.clicked() {
                    self.asked[3] = false;
                    if self.request_family(online) {
                        ctx.send(Command::LoadFamily { language: language() });
                    }
                }
            });
        }
        let editable = online && self.family_fresh;
        if !editable {
            self.discard_family_edits();
            let label = if !online {
                t!("Connect to Steam to manage your family.")
            } else if self.family_pending {
                t!("Loading…")
            } else {
                t!("Could not verify your Steam Family.")
            };
            self.family_status_line(ui, t, label, embedded);
            if !embedded && online && !self.family_pending && w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                self.asked[3] = false;
                ui.ctx().request_repaint();
            }
        }
        // The embedded page never presents a stale last-session roster as live,
        // even read-only. The existing desktop read-only offline view is unchanged.
        if embedded && !editable { return; }
        let Some(status) = self.family_cache.clone() else { return };
        self.family_body(ui, t, ctx, me, &status, editable, embedded);
    }

    fn family_body(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, me: SteamId, status: &model::FamilyStatus, editable: bool, embedded: bool) {
        if self.family_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                self.family_status_line(ui, t, t!("Updating Steam Family…"), embedded);
            });
            ui.add_space(8.0);
        }

        let Some(family) = &status.family else {
            if !status.invites.is_empty() {
                section(ui, t, t!("Pending invitations"));
                for inv in &status.invites {
                    let row = self.family_action_scope(embedded, inv.family_id, status.role)
                        .with(("incoming", inv.inviter, inv.role.to_steam()));
                    let p = ctx.state.persona(inv.inviter);
                    let inviter_name = if p.display_name().is_empty() { inv.inviter.to_string() } else { p.display_name() };
                    w::panel(t).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 36.0, Some(crate::shell::status_color(t, &p)));
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.label(w::text_semibold(t!("{name} invited you to their family.", name = &inviter_name), 14.0, t.text));
                                    let label = family_role_label(inv.role);
                                    let color = match inv.role {
                                        FamilyRole::Adult => t.accent,
                                        FamilyRole::Child => t.away,
                                        FamilyRole::Unknown => t.text_dim,
                                    };
                                    w::pill(ui, label, color, color.gamma_multiply(0.15));
                                });
                                if inv.awaiting_2fa {
                                    ui.label(w::text(t!("Awaiting Steam Guard confirmation"), 12.0, t.away));
                                }
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add_enabled_ui(editable && !self.family_busy, |ui| {
                                    if can_accept_invite(inv) {
                                        let accept = family_row_button(ui, t, row.with("accept"), Some(icons::CHECK), t!("Accept"), w::Kind::Primary);
                                        if self.family_row_click(ui, &accept) {
                                            self.family_busy = true;
                                            ctx.send(Command::JoinFamily { family_id: inv.family_id, language: language() });
                                        }
                                    }
                                    let decline = family_row_button(ui, t, row.with("decline"), Some(icons::X), t!("Decline"), w::Kind::Ghost);
                                    if self.family_row_click(ui, &decline) {
                                        self.open_family_row_confirm(FamilyConfirm::DeclineInvite {
                                            family_id: inv.family_id,
                                            inviter_name: inviter_name.clone(),
                                        }, decline.id);
                                    }
                                });
                            });
                        });
                    });
                    ui.add_space(6.0);
                }
                ui.add_space(8.0);
            }

            w::panel(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(w::text_semibold(t!("You're not in a Steam Family"), 16.0, t.text));
                ui.add_space(4.0);
                wrapped(ui, w::text(t!("A Steam Family shares games between up to six accounts, with parental controls for children."), 13.5, t.text_dim));
                if status.cooldown > 0 {
                    ui.add_space(6.0);
                    ui.label(w::text(t!("You can join a family again in {days} days.", days = status.cooldown.div_ceil(86_400)), 13.0, t.away));
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(editable && !self.family_busy && status.cooldown == 0, |ui| {
                        let field = w::search(ui, t, &mut self.family_create_name, t!("New family name"), 260.0);
                        if field.has_focus() { ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("bp_family_text_editing"), true)); }
                        let can_create = client::account::validate_family_name(&self.family_create_name).is_ok();
                        ui.add_enabled_ui(can_create, |ui| {
                            if w::button(ui, t, Some(icons::USERS_THREE), t!("Create family"), w::Kind::Primary, w::Size::Md).clicked() {
                                self.family_busy = true;
                                ctx.send(Command::CreateFamily { name: self.family_create_name.trim().to_string(), language: language() });
                            }
                        });
                    });
                });
            });
            self.family_web_parental_card(ui, t, ctx, status.role);
            if editable && !self.family_busy { self.family_confirm_modal(ui, t, ctx); }
            return;
        };

        let is_adult = editable && status.role == FamilyRole::Adult;
        ui.horizontal(|ui| {
            if self.family_renaming && ui.ctx().input(|i| i.key_pressed(egui::Key::Escape)) {
                self.family_renaming = false;
                self.family_rename_text.clear();
            }
            if is_adult && self.family_renaming {
                let field = w::search(ui, t, &mut self.family_rename_text, t!("Family name"), 240.0);
                if field.has_focus() { ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique("bp_family_text_editing"), true)); }
                let can_save = client::account::validate_family_name(&self.family_rename_text).is_ok() && !self.family_busy;
                ui.add_enabled_ui(can_save, |ui| {
                    if w::button(ui, t, Some(icons::CHECK), t!("Save"), w::Kind::Primary, w::Size::Sm).clicked() {
                        self.family_busy = true;
                        ctx.send(Command::RenameFamily {
                            family_id: family.id,
                            name: self.family_rename_text.trim().to_string(),
                            language: language(),
                        });
                    }
                });
                if w::button(ui, t, None, t!("Cancel"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    self.family_renaming = false;
                }
            } else {
                ui.label(w::text_bold(&family.name, 22.0, t.text));
                if is_adult && !self.family_busy && w::button(ui, t, None, t!("Rename"), w::Kind::Ghost, w::Size::Sm).clicked() {
                    self.family_rename_text = family.name.clone();
                    self.family_renaming = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let trigger = w::button(ui, t, Some(icons::GEAR), t!("Open on Steam"), w::Kind::Ghost, w::Size::Sm)
                    .on_hover_text(t!("Parental controls and purchase requests open on Steam's site"));
                self.web.family_trigger(ui, ctx, &trigger);
                ui.add_enabled_ui(editable && !self.family_busy, |ui| {
                    if is_adult && family.members.len() <= 1 {
                        if w::button(ui, t, Some(icons::TRASH), t!("Delete family"), w::Kind::Danger, w::Size::Sm).clicked() {
                            self.open_family_confirm(FamilyConfirm::DeleteFamily {
                                family_id: family.id,
                                family_name: family.name.clone(),
                            });
                        }
                    } else if w::button(ui, t, Some(icons::SIGN_OUT), t!("Leave family"), w::Kind::Secondary, w::Size::Sm).clicked() {
                        self.open_family_confirm(FamilyConfirm::Leave {
                            family_id: family.id,
                            family_name: family.name.clone(),
                        });
                    }
                    if is_adult && family.free_spots > 0 && w::button(ui, t, Some(icons::USER_PLUS), t!("Invite member"), w::Kind::Primary, w::Size::Sm).clicked() {
                        self.family_invite_query.clear();
                        self.family_invite_role = FamilyRole::Adult;
                        self.family_invite_fresh = true;
                        self.family_invite_open = true;
                    }
                });
            });
        });
        let mut facts = vec![t!("{n} members", n = family.members.len()).to_string(), t!("{n} free spots", n = family.free_spots).to_string()];
        if !family.country.is_empty() {
            facts.push(family.country.clone());
        }
        ui.label(w::text(facts.join("  ·  "), 13.0, t.text_dim));
        if family.slot_cooldown > 0 {
            ui.label(w::text(t!("A new member can join in {days} days.", days = family.slot_cooldown.div_ceil(86_400)), 12.5, t.away));
        }

        section(ui, t, t!("Members"));
        if embedded { wrapped(ui, w::text(t!("Current member roles are read-only here."), 12.5, t.text_dim)); }
        let family_scope = self.family_action_scope(embedded, family.id, status.role);
        for m in &family.members {
            let row = family_member_row(family_scope, m);
            let p = ctx.state.persona(m.steam_id);
            let name = if p.display_name().is_empty() { m.steam_id.to_string() } else { p.display_name() };
            w::panel(t).inner_margin(Margin::symmetric(12, 10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 40.0, Some(crate::shell::status_color(t, &p)));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(w::text_semibold(&name, 14.5, t.text));
                            if m.steam_id == me {
                                ui.label(w::text(t!("(you)"), 12.5, t.text_faint));
                            }
                            let label = family_role_label(m.role);
                            let color = match m.role {
                                FamilyRole::Adult => t.accent,
                                FamilyRole::Child => t.away,
                                FamilyRole::Unknown => t.text_dim,
                            };
                            w::pill(ui, label, color, color.gamma_multiply(0.15));
                        });
                        let mut line = t!("Joined {date}", date = date(Some(m.joined).filter(|j| *j > 0))).to_string();
                        if m.cooldown > 0 {
                            line.push_str(&format!("  ·  {}", t!("can join another family in {days} days", days = m.cooldown.div_ceil(86_400))));
                        }
                        ui.label(w::text(line, 12.5, t.text_dim));
                        if m.role == FamilyRole::Child {
                            wrapped(ui, w::text(family_role_summary(m.role), 11.5, t.text_faint));
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if is_adult && m.steam_id != me && m.steam_id != 0 {
                            ui.add_enabled_ui(editable && !self.family_busy, |ui| {
                                let remove = family_row_button(ui, t, row.with("remove"), Some(icons::TRASH), t!("Remove"), w::Kind::Ghost);
                                if self.family_row_click(ui, &remove) {
                                    self.open_family_row_confirm(FamilyConfirm::RemoveMember {
                                        family_id: family.id,
                                        steam_id: m.steam_id,
                                        name: name.clone(),
                                    }, remove.id);
                                }
                            });
                        }
                        let profile = family_row_button(ui, t, row.with("profile"), None, t!("Profile"), w::Kind::Ghost);
                        if self.family_row_click(ui, &profile) {
                            ctx.navigate("profile", Some(m.steam_id.to_string()));
                        }
                    });
                });
            });
            ui.add_space(6.0);
        }
        if !family.invites.is_empty() {
            section(ui, t, t!("Invited"));
            for (id, role) in &family.invites {
                let row = family_invited_row(family_scope, *id, *role);
                let p = ctx.state.persona(*id);
                let name = if p.display_name().is_empty() { id.to_string() } else { p.display_name() };
                w::panel(t).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        w::avatar(ui, t, &art::avatar(p.avatar_hash.as_deref()), 32.0, Some(crate::shell::status_color(t, &p)));
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(w::text_semibold(&name, 14.0, t.text));
                                let label = family_role_label(*role);
                                let color = match role {
                                    FamilyRole::Adult => t.accent,
                                    FamilyRole::Child => t.away,
                                    FamilyRole::Unknown => t.text_dim,
                                };
                                w::pill(ui, label, color, color.gamma_multiply(0.15));
                            });
                            ui.label(w::text(t!("Hasn't accepted yet"), 12.0, t.text_dim));
                        });
                        if is_adult && *id != 0 && *id != me {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.add_enabled_ui(editable && !self.family_busy, |ui| {
                                    let cancel = family_row_button(ui, t, row.with("cancel"), Some(icons::X), t!("Cancel invite"), w::Kind::Ghost);
                                    if self.family_row_click(ui, &cancel) {
                                        self.open_family_row_confirm(FamilyConfirm::CancelInvite {
                                            family_id: family.id,
                                            steam_id: *id,
                                            name: name.clone(),
                                        }, cancel.id);
                                    }
                                    let resend = family_row_button(ui, t, row.with("resend"), Some(icons::REFRESH), t!("Resend"), w::Kind::Secondary);
                                    if self.family_row_click(ui, &resend) {
                                        self.family_busy = true;
                                        ctx.send(Command::ResendFamilyInvite { family_id: family.id, steam_id: *id });
                                    }
                                });
                            });
                        }
                    });
                });
                ui.add_space(6.0);
            }
        }

        section(ui, t, t!("Family library"));
        if !family.shared_available {
            wrapped(ui, w::text(t!("Could not load the family library."), 13.5, t.text_dim));
            if editable && !self.family_busy && w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked() {
                self.asked[3] = false;
                ui.ctx().request_repaint();
            }
        }
        let shareable = family.shared.iter().filter(|a| !a.excluded).count();
        let search_eligible = editable && !self.family_busy && family.shared_available && !self.family_owns_dialog();
        ui.horizontal(|ui| {
            self.family_library_search(ui, t, embedded, search_eligible);
            ui.add_space(12.0);
            if family.shared_available {
                ui.label(w::text(t!("{n} games can be shared", n = shareable), 13.0, t.text_dim));
            }
        });
        ui.add_space(8.0);
        let needle = self.shared_filter.to_lowercase();
        let copies = (embedded && editable && !self.family_busy)
            .then(|| FamilyCopyCatalog::current(ctx.state, me, status)).flatten();
        for a in family.shared.iter().filter(|a| needle.is_empty() || a.name.to_lowercase().contains(&needle)) {
            let occupancy = copies.as_ref().and_then(|catalog| catalog.row(ctx.state, a));
            let resp = egui::Frame::new().inner_margin(Margin::symmetric(6, 4)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(92.0, 43.0), Sense::hover());
                    w::image_or_skeleton(ui, t, r, &art::header(a.app_id), t.corner_small());
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        ui.label(w::text_medium(&a.name, 13.5, if a.excluded { t.text_faint } else { t.text }));
                        let line = shared_game_ownership_label(&a.owners, me, a.excluded, |o| ctx.state.persona(o).display_name());
                        ui.label(w::text(line, 12.0, t.text_dim));
                        if embedded {
                            let use_line = occupancy.as_ref().map(|(line, _)| line.as_str())
                                .unwrap_or_else(|| t!("Copy use not verified"));
                            wrapped(ui, w::text(use_line, 12.0, t.text_dim));
                        }
                    });
                });
            });
            if let Some((_, until_stale)) = occupancy
                && ui.is_rect_visible(resp.response.rect)
            {
                ui.ctx().request_repaint_after(until_stale);
            }
            if resp.response.interact(Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                ctx.navigate("store", Some(a.app_id.to_string()));
            }
        }

        self.family_web_parental_card(ui, t, ctx, status.role);

        if is_adult && !self.family_busy && family.free_spots > 0 {
            self.family_invite_modal(ui, t, ctx, family);
        }
        if editable && !self.family_busy { self.family_confirm_modal(ui, t, ctx); }
    }
}

#[cfg(test)]
mod family_access_tests {
    use super::*;
    use client::{Event, Link, State};

    fn live() -> State {
        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state
    }

    fn deliver(page: &mut AccountPages, state: &mut State, event: Event) {
        state.apply(&event);
        page.family_event(&event, state);
    }

    fn group(role: FamilyRole) -> model::FamilyStatus {
        model::FamilyStatus {
            role,
            family: Some(model::Family {
                id: 11,
                members: vec![model::FamilyMember { steam_id: 7, role, ..Default::default() }],
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn w52_family_library_search_real_text_focus_esc_modal_and_reentry() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let theme = Theme::default();
        let mut page = AccountPages::default();
        let mut field_id = None;
        // First paint obtains the genuine TextEdit response ID; next actual
        // pass owns focus. No synthetic boolean alone may publish editing.
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let field = page.family_library_search(ui, &theme, true, true);
            field_id = Some(field.id);
            field.request_focus();
            page.finish_family_library_search(ui, true);
        });
        textures.finish(&mut out);
        let id = field_id.unwrap();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let field = page.family_library_search(ui, &theme, true, true);
            assert_eq!(field.id, id);
            assert!(field.has_focus());
            page.finish_family_library_search(ui, true);
            assert_eq!(ctx.data(|d| d.get_temp::<bool>(family_text_editing_key())), Some(true));
            assert_eq!(ctx.data(|d| d.get_temp::<(egui::Id, u64, bool)>(family_search_focus_key()))
                .map(|(id, _, _)| id), Some(id));
        });
        textures.finish(&mut out);
        let escape = egui::Event::Key { key: egui::Key::Escape, physical_key: None,
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let mut out = ctx.run_ui(egui::RawInput { events: vec![escape], ..Default::default() }, |ui| {
            page.family_library_search(ui, &theme, true, true);
            page.finish_family_library_search(ui, true);
            assert!(!ui.memory(|m| m.has_focus(id)));
            assert!(ctx.data(|d| d.get_temp::<(egui::Id,u64,bool)>(family_search_focus_key())).is_none());
        });
        textures.finish(&mut out);
        // A modal/disabled view cannot publish stale focus; reopening only
        // clears the editor lease, not the existing same-family filter.
        ctx.memory_mut(|m| m.request_focus(id));
        page.shared_filter = "fixture query".into();
        page.family_invite_open = true;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            page.family_library_search(ui, &theme, true, true);
            page.finish_family_library_search(ui, true);
            assert!(ctx.data(|d| d.get_temp::<(egui::Id,u64,bool)>(family_search_focus_key())).is_none());
            assert!(!ui.memory(|m| m.has_focus(id)));
        });
        textures.finish(&mut out);
        page.enter_family_management();
        assert!(page.family_search_focus.is_none() && page.family_search_paint.is_none());
        assert_eq!(page.shared_filter, "fixture query");
    }

    fn occupancy_fixture() -> (State, model::FamilyStatus) {
        let mut state = live();
        state.apply(&Event::Link(Link::Online));
        let mut status = group(FamilyRole::Adult);
        let family = status.family.as_mut().unwrap();
        family.shared_available = true;
        for steam_id in [8, 9, 10] {
            family.members.push(model::FamilyMember { steam_id, role: FamilyRole::Adult, ..Default::default() });
        }
        family.shared = (1..=20).map(|app_id| model::SharedApp {
            app_id, name: "Same title".into(), owners: vec![7, 8, 9], ..Default::default()
        }).collect();
        state.apply(&Event::Family { steam_id: 7, result: Ok(status.clone()) });
        state.apply(&Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        (state, status)
    }

    fn occupancy_report(state: &mut State, app_id: model::AppId, rows: &[(SteamId, SteamId)]) {
        state.apply(&Event::FamilyRunningApps { steam_id: 7, family_id: 11, apps: vec![
            model::FamilyRunningApp { app_id, playing_members: rows.iter()
                .map(|&(member, owner)| model::FamilyPlayingMember { member, owner }).collect() }
        ] });
    }

    #[test]
    fn w52_family_complete_catalogue_actual_pool_count_anonymous_and_expiry() {
        let (mut state, status) = occupancy_fixture();
        let group = status.family.as_ref().unwrap();
        // This target lies beyond the first-layer 16-game summary.
        let target = &group.shared[19];
        occupancy_report(&mut state, target.app_id, &[(8, 8), (10, 0)]);
        let catalog = FamilyCopyCatalog::current(&state, 7, &status).unwrap();
        let (line, remaining) = catalog.row(&state, target).unwrap();
        assert_eq!(line, format!("{}\n{}: 2", t!("{used} in use by other family members", used = 2), t!("Copy use not verified")));
        assert!(!remaining.is_zero());
        assert!(catalog.row(&state, &group.shared[18]).is_none()); // same title, other AppID
        let (pool, _) = client::family::copy_occupancy_with_lifetime(&state, target.app_id).unwrap();
        assert!(copy_occupancy_summary(&pool, &[7,8,9], std::time::Duration::ZERO).is_none());
        assert!(copy_occupancy_summary(&pool, &[7,8,10], remaining).is_none());
        occupancy_report(&mut state, target.app_id, &[]);
        let catalog = FamilyCopyCatalog::current(&state, 7, &status).unwrap();
        assert_eq!(catalog.row(&state, target).unwrap().0, t!("{used} in use by other family members", used = 0));
        state.apply(&Event::Link(Link::Offline));
        assert!(FamilyCopyCatalog::current(&state, 7, &status).is_none());
    }

    #[test]
    fn w52_family_complete_catalogue_rejects_stale_group_roster_or_owner_rows() {
        let (mut state, status) = occupancy_fixture();
        occupancy_report(&mut state, 20, &[(8, 8)]);
        for mutate in [
            0, 1, 2, 3, 4, 5, 6,
        ] {
            let mut stale = status.clone();
            let group = stale.family.as_mut().unwrap();
            match mutate {
                0 => group.id += 1,
                1 => group.members[1].joined += 1,
                2 => group.shared[19].owners = vec![7,8,10],
                3 => group.shared[19].owners = vec![7,8,8],
                4 => group.shared[19].excluded = true,
                5 => group.shared.push(group.shared[19].clone()),
                _ => group.shared_available = false,
            }
            let app = &stale.family.as_ref().unwrap().shared[19];
            assert!(FamilyCopyCatalog::current(&state, 7, &stale)
                .and_then(|catalog| catalog.row(&state, app)).is_none());
        }
        assert!(FamilyCopyCatalog::current(&state, 8, &status).is_none());
        let mut reversed = status.clone();
        reversed.family.as_mut().unwrap().shared[19].owners.reverse();
        let catalog = FamilyCopyCatalog::current(&state, 7, &reversed).unwrap();
        assert!(catalog.row(&state, &reversed.family.as_ref().unwrap().shared[19]).is_some());
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        assert!(FamilyCopyCatalog::current(&state, 7, &status).is_none());
    }

    #[test]
    fn embedded_family_owns_safe_entry_without_stealing_from_dialog_or_navigation() {
        let mut page = AccountPages::default();
        let waiting = egui::Id::unique("synthetic-wait");
        let safe = egui::Id::unique("synthetic-refresh");
        let manual = egui::Id::unique("synthetic-navigation");
        page.enter_family_management();
        page.family_invite_open = true;
        assert!(!page.claim_family_entry(waiting, None, true));
        assert!(page.family_entry_focus);
        page.family_invite_open = false;
        assert!(page.claim_family_entry(waiting, None, true));
        assert!(!page.claim_family_entry(waiting, Some(waiting), true));
        assert!(page.claim_family_entry(safe, Some(waiting), false));
        assert!(!page.claim_family_entry(safe, Some(manual), false));
        page.enter_family_management();
        assert!(page.claim_family_entry(waiting, None, true));
        assert!(!page.claim_family_entry(safe, Some(manual), false));
        assert!(!page.claim_family_entry(safe, None, false));
    }

    #[test]
    fn w2b_report_validation_but_never_copy_transport_or_member_details() {
        assert_eq!(family_error_label("Invalid family role"), t!("Invalid family role"));
        assert_eq!(family_error_label("rpc 12345 for member 42"), t!("Steam could not complete this family action."));
    }

    #[test]
    fn w2b_enter_management_discards_drafts_while_preserving_inflight_work() {
        let mut page = AccountPages::default();
        page.family_owner = 7;
        page.family_invite_open = true;
        page.family_busy = true;
        page.asked[3] = true;
        page.enter_family_management();
        assert!(!page.family_invite_open && page.family_entry_focus);
        assert!(page.family_busy && !page.request_family(true));
        page.family_busy = false;
        page.enter_family_management();
        assert!(page.request_family(true));
        assert!(!page.request_family(true));
    }

    #[test]
    fn m29zt_native_family_late_roster_after_leave_stays_unverified() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            for (action, width, zoom) in [(FamilyActionDone::Left, 900.0, 1.0), (FamilyActionDone::Deleted, 640.0, 1.35)] {
                let mut frames = crate::builtin::settings::family_render_fixture::Frames::new(width, zoom);
                let old = || {
                    let mut status = group(FamilyRole::Adult);
                    status.family.as_mut().unwrap().name = "Synthetic older group".into();
                    status
                };
                let mut state = live();
                let mut page = AccountPages::default();
                deliver(&mut page, &mut state, Event::LaunchEpoch { owner: 7, epoch: 9 });
                deliver(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
                let family = |status| Event::Family { steam_id: 7, result: Ok(status) };
                deliver(&mut page, &mut state, family(old()));
                assert!(page.family_fresh);
                frames.paint(&mut page, &state, Some(1), vec![]);
                let adult_rows = frames.paint(&mut page, &state, Some(1), vec![]);
                assert!(adult_rows.iter().any(|(text, _)| text == "Synthetic older group"));
                assert!(adult_rows.iter().any(|(text, _)| text.ends_with(t!("Rename"))));
                page.family_busy = true;
                deliver(&mut page, &mut state, Event::FamilyAction(Ok(action)));
                deliver(&mut page, &mut state, family(old()));
                assert!(!page.family_fresh && page.family_cache.is_none() && page.family_pending);
                assert!(!page.family_owns_dialog() && !page.request_family(true));
                let rejected = frames.paint(&mut page, &state, Some(1), vec![]);
                assert!(rejected.iter().any(|(text, _)| text == t!("Loading…")));
                assert!(!rejected.iter().any(|(text, _)| text == "Synthetic older group" || text.ends_with(t!("Rename"))));
                let offer = model::FamilyStatus { invites: vec![model::FamilyInvite {
                    family_id: 22, inviter: 9, role: FamilyRole::Child, awaiting_2fa: false,
                }], ..Default::default() };
                deliver(&mut page, &mut state, family(offer));
                assert!(page.family_fresh && !page.family_pending);
                assert_eq!(page.family_cache.as_ref().unwrap().invites.len(), 1);
                let invitations = frames.paint(&mut page, &state, Some(1), vec![]);
                assert!(invitations.iter().any(|(text, _)| text == t!("Pending invitations")));
                page.family_busy = true;
                deliver(&mut page, &mut state, Event::FamilyAction(Ok(FamilyActionDone::Joined { needs_2fa: false })));
                assert!(!page.family_fresh && page.family_cache.is_none());
                let mut joined = group(FamilyRole::Child);
                joined.family.as_mut().unwrap().id = 22;
                joined.family.as_mut().unwrap().name = "Synthetic new group".into();
                deliver(&mut page, &mut state, family(joined));
                assert!(page.family_fresh && page.family_cache.as_deref().is_some_and(|s| current_family_status(&state, s)));
                let joined = frames.paint(&mut page, &state, Some(1), vec![]);
                assert!(joined.iter().any(|(text, _)| text == "Synthetic new group"));
                assert!(!joined.iter().any(|(text, _)| text.ends_with(t!("Rename"))));
                page.family_renaming = true;
                deliver(&mut page, &mut state, Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
                assert!(!page.family_fresh && !page.family_renaming && page.family_cache.is_none());
            }
        });
    }

    #[test]
    fn family_reconnect_requires_a_fresh_matching_reply() {
        let mut state = live();
        let mut page = AccountPages::default();
        let snapshot = Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Adult)) };
        deliver(&mut page, &mut state, snapshot);
        assert!(page.family_fresh);
        page.family_invite_open = true;
        page.family_busy = true;
        let lost = Event::Link(Link::Reconnecting { attempt: 1, retry_in: 0 });
        state.apply(&lost);
        page.family_event(&lost, &state);
        assert!(!page.family_fresh && !page.family_busy && !page.family_invite_open);
        assert!(page.family_cache.is_some() && !page.request_family(state.online()));
        let up = Event::Link(Link::Online);
        state.apply(&up);
        page.family_event(&up, &state);
        assert!(page.request_family(state.online()));
        assert!(!page.request_family(state.online()));
        deliver(&mut page, &mut state, Event::Family { steam_id: 8, result: Ok(group(FamilyRole::Adult)) });
        assert!(page.family_pending && !page.family_fresh);
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Err("timeout".into()) });
        assert!(!page.family_pending && !page.family_fresh && page.family_cache.is_some());
        assert!(!page.request_family(true));
        page.asked[3] = false;
        assert!(page.request_family(true));
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Child)) });
        assert!(page.family_fresh && !page.family_renaming);
        assert_eq!(page.family_cache.unwrap().role, FamilyRole::Child);
    }

    #[test]
    fn family_roles_and_guard_are_not_inferred() {
        let mut status = group(FamilyRole::Child);
        status.role = FamilyRole::Adult;
        assert!(!family_matches(7, &status));
        assert!(!family_matches(8, &status));
        assert!(!family_matches(7, &group(FamilyRole::Unknown)));
        status.family.as_mut().unwrap().members.clear();
        assert!(!family_matches(7, &status));
        let mut inv = model::FamilyInvite { family_id: 11, inviter: 9, role: FamilyRole::Child, awaiting_2fa: true };
        assert!(!can_accept_invite(&inv));
        inv.awaiting_2fa = false;
        assert!(can_accept_invite(&inv));
    }

    #[test]
    fn m43b_family_stable_member_action_focus_at_large_text() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        ctx.set_zoom_factor(1.5);
        let theme = Theme::default();
        let mut page = AccountPages { family_owner: 7, ..Default::default() };
        let scope = page.family_action_scope(true, 11, FamilyRole::Adult);
        let a = model::FamilyMember { steam_id: 9, role: FamilyRole::Child, joined: 15, cooldown: 0 };
        let b = model::FamilyMember { steam_id: 8, role: FamilyRole::Child, joined: 15, cooldown: 0 };
        let pending_b = family_invited_row(scope, b.steam_id, b.role);
        let a_row = family_member_row(scope, &a);
        let b_row = family_member_row(scope, &b);
        let mut paint = |page: &AccountPages, rows: &[egui::Id], request, confirm| {
            let events = if confirm { vec![egui::Event::Key {
                key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
                modifiers: egui::Modifiers::NONE,
            }] } else { Vec::new() };
            let mut painted = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(740.0, 510.0))),
                events,
                focused: true,
                ..Default::default()
            }, |ui| {
                for &row in rows {
                    // Identical visible names and button labels are deliberate.
                    ui.label("Fixture");
                    let button = family_row_button(ui, &theme, row.with("profile"), None, "Profile", w::Kind::Ghost);
                    if request == Some(row) { button.request_focus(); }
                    let action = page.family_row_click(ui, &button);
                    painted.push((row, button.id, button.has_focus(), button.rect, action));
                }
            });
            textures.finish(&mut out);
            painted
        };
        let before = paint(&page, &[a_row, pending_b], Some(a_row), false);
        let after = paint(&page, &[b_row, a_row], None, false);
        assert!((ctx.zoom_factor() - 1.5).abs() < f32::EPSILON);
        assert_ne!(before[1].1, after[0].1, "pending action cannot follow a joined member");
        assert_ne!(before[0].1, after[0].1, "a same-name neighbor must not inherit focus");
        assert_eq!(before[0].1, after[1].1);
        assert!(after[1].2 && !after[0].2);
        assert!(after[1].3.top() > before[0].3.top(), "the selected control actually moved");

        // The cancel return reclaims only the original action, after paint;
        // stale Enter cannot activate either row on this return frame.
        ctx.memory_mut(|m| m.request_focus(after[0].1));
        page.family_return_focus = Some(after[1].1);
        let returned = paint(&page, &[b_row, a_row], None, true);
        assert!(returned.iter().all(|row| !row.4));
        assert_eq!(ctx.memory(|m| m.focused()), Some(after[1].1));
        page.family_return_focus = None;

        // Same numerical member ID after a membership or authorization change
        // is a new interaction target. Do not wire it to the old response.
        let rejoined = model::FamilyMember { joined: 25, ..a };
        let rejoin = paint(&page, &[b_row, family_member_row(scope, &rejoined)], None, false);
        assert_ne!(after[1].1, rejoin[1].1);
        assert!(!rejoin[1].2);
        assert_ne!(scope, page.family_action_scope(true, 11, FamilyRole::Child));
    }

    #[test]
    fn m43b_family_cancel_returns_only_for_current_roster_and_not_after_reload() {
        let mut state = live();
        let mut page = AccountPages::default();
        let mut status = group(FamilyRole::Adult);
        status.family.as_mut().unwrap().members.push(model::FamilyMember {
            steam_id: 9, role: FamilyRole::Child, joined: 15, ..Default::default()
        });
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) });
        let scope = page.family_action_scope(true, 11, FamilyRole::Adult);
        let opener = egui::Id::unique("fixture-remove");
        let confirm = || FamilyConfirm::RemoveMember { family_id: 11, steam_id: 9, name: "Fixture".into() };

        // Simulate the accepted reducer roster reordered before the next visit
        // draws: an order-only update still describes the exact selected member.
        let mut reordered = status.clone();
        reordered.family.as_mut().unwrap().members.reverse();
        state.family = Some(Ok(reordered));
        assert!(current_family_status(&state, &status));
        page.open_family_row_confirm(confirm(), opener);
        assert!(page.resolve_family_confirm(&state, true, true).is_none());
        assert_eq!(page.family_return_focus, Some(opener));

        page.family_return_focus = None;
        page.open_family_row_confirm(confirm(), opener);
        let mut rejoined = status.clone();
        rejoined.family.as_mut().unwrap().members[1].joined = 25;
        state.family = Some(Ok(rejoined));
        assert!(page.resolve_family_confirm(&state, true, false).is_none());
        assert!(page.family_confirm.is_none() && page.family_return_focus.is_none());

        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) });
        page.open_family_row_confirm(confirm(), opener);
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Err("synthetic read failure".into()) });
        assert!(page.family_confirm.is_none() && page.family_return_focus.is_none());
        page.enter_family_management();
        assert!(page.request_family(state.online()));
        assert_ne!(page.family_action_scope(true, 11, FamilyRole::Adult), scope);
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status.clone()) });
        assert!(page.family_fresh && page.family_confirm.is_none() && page.family_return_focus.is_none());

        let adult_scope = page.family_action_scope(true, 11, FamilyRole::Adult);
        page.open_family_row_confirm(confirm(), opener);
        let mut demoted = status.clone();
        demoted.role = FamilyRole::Child;
        demoted.family.as_mut().unwrap().members[0].role = FamilyRole::Child;
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(demoted) });
        assert!(page.resolve_family_confirm(&state, true, false).is_none());
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) });
        assert_ne!(page.family_action_scope(true, 11, FamilyRole::Adult), adult_scope);
    }

    #[test]
    fn family_switch_clears_confirmations_and_late_notices() {
        let mut state = live();
        let mut page = AccountPages::default();
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Adult)) });
        page.family_confirm = Some(FamilyConfirm::DeleteFamily { family_id: 11, family_name: "old".into() });
        page.family_rename_text = "draft".into();
        page.family_busy = true;
        let login = Event::LoggedIn { steam_id: 8, account: "next".into() };
        state.apply(&login);
        page.family_event(&login, &state);
        page.family_event(&Event::FamilyAction(Ok(FamilyActionDone::Deleted)), &state);
        assert!(page.family_confirm.is_none() && page.family_cache.is_none() && page.family_notice.is_none());
        assert!(!page.family_busy && page.family_rename_text.is_empty());
        assert!(page.request_family(true));
    }

    #[test]
    fn family_confirm_defaults_to_cancel_and_rejects_stale_or_offline_sessions() {
        let mut state = live();
        let mut page = AccountPages::default();
        let mut status = group(FamilyRole::Adult);
        status.family.as_mut().unwrap().members.push(model::FamilyMember {
            steam_id: 9,
            role: FamilyRole::Child,
            ..Default::default()
        });
        status.family.as_mut().unwrap().invites.push((12, FamilyRole::Child));
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(status) });

        // Cancel wins over simultaneous confirm and fires no command.
        page.open_family_confirm(FamilyConfirm::RemoveMember { family_id: 11, steam_id: 9, name: "kid".into() });
        assert!(page.family_confirm_fresh);
        assert!(page.resolve_family_confirm(&state, false, false).is_none());
        assert!(page.family_confirm.is_some() && !page.family_busy);
        assert!(page.resolve_family_confirm(&state, true, true).is_none());
        assert!(page.family_confirm.is_none() && !page.family_confirm_fresh && !page.family_busy);

        // Explicit confirm on live matching snapshot dispatches once and marks busy.
        page.open_family_confirm(FamilyConfirm::RemoveMember { family_id: 11, steam_id: 9, name: "kid".into() });
        assert!(matches!(
            page.resolve_family_confirm(&state, true, false),
            Some(Command::RemoveFromFamily { family_id: 11, steam_id: 9, .. })
        ));
        assert!(page.family_busy && page.family_confirm.is_none());
        assert!(page.resolve_family_confirm(&state, true, false).is_none());

        // Offline transition drops confirmation even if confirm is true.
        page.family_busy = false;
        page.open_family_confirm(FamilyConfirm::CancelInvite { family_id: 11, steam_id: 12, name: "inv".into() });
        state.apply(&Event::Link(Link::Offline));
        assert!(page.resolve_family_confirm(&state, true, false).is_none());
        assert!(page.family_confirm.is_none() && !page.family_busy);

        // Back online with a fresh child role rejects adult-only actions and mismatched family IDs.
        state.apply(&Event::Link(Link::Online));
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Child)) });
        page.open_family_confirm(FamilyConfirm::DeleteFamily { family_id: 11, family_name: "fam".into() });
        assert!(page.resolve_family_confirm(&state, true, false).is_none());
        assert!(page.family_confirm.is_none());

        page.open_family_confirm(FamilyConfirm::Leave { family_id: 99, family_name: "wrong".into() });
        assert!(page.resolve_family_confirm(&state, true, false).is_none());
        assert!(page.family_confirm.is_none());

        // Incoming invite decline requires a matching pending invite.
        let pending_invite = model::FamilyStatus {
            role: FamilyRole::Unknown,
            family: None,
            invites: vec![model::FamilyInvite { family_id: 22, inviter: 9, role: FamilyRole::Adult, awaiting_2fa: false }],
            ..Default::default()
        };
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(pending_invite) });
        page.open_family_confirm(FamilyConfirm::DeclineInvite { family_id: 22, inviter_name: "host".into() });
        assert!(matches!(
            page.resolve_family_confirm(&state, true, false),
            Some(Command::CancelFamilyInvite { family_id: 22, steam_id: 7, .. })
        ));
    }

    #[test]
    fn account_session_transitions_invalidate_stale_subpages_and_loading_more() {
        let mut state = live();
        let mut page = AccountPages::default();
        page.open(AccountView::Purchases);
        page.asked = [true, true, true, true];
        page.loading_more = true;
        page.license_filter = "portal".into();
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Adult)) });
        page.open_family_confirm(FamilyConfirm::DeleteFamily { family_id: 11, family_name: "fam".into() });

        // Purchases reply settles loading_more.
        page.family_event(
            &Event::Purchases { more: true, result: Ok(model::PurchasePage::default()) },
            &state,
        );
        assert!(!page.loading_more);

        // Switching Settings tabs discards open family confirmations/edits.
        page.open(AccountView::Details);
        assert!(page.family_confirm.is_none() && !page.family_confirm_fresh);

        // Going offline resets asked flags and loading_more.
        page.asked = [true, true, true, true];
        page.loading_more = true;
        let off = Event::Link(Link::Offline);
        state.apply(&off);
        page.family_event(&off, &state);
        assert_eq!(page.asked, [false; 4]);
        assert!(!page.loading_more && !page.family_fresh);

        // Auth failure / logout resets subpage view, filters, and family cache.
        state.apply(&Event::Link(Link::Online));
        page.view = AccountView::Licenses;
        page.license_filter = "secret".into();
        let failed = Event::LoginFailed("expired".into());
        state.apply(&failed);
        page.family_event(&failed, &state);
        assert_eq!(page.view, AccountView::Home);
        assert!(page.license_filter.is_empty());
        assert!(page.family_cache.is_none() && page.family_owner == 0);
        assert_eq!(page.asked, [false; 4]);
    }

    #[test]
    fn read_only_security_guards_and_family_actions_never_fake_local_completion() {
        let mut state = State::default();
        assert!(!security_live(&state));

        state.apply(&Event::LoggedIn { steam_id: 7, account: "demo".into() });
        assert!(!security_live(&state));

        state = live();
        assert!(security_live(&state));
        state.apply(&Event::Link(Link::Offline));
        assert!(!security_live(&state));

        // FamilyAction when idle or offline never fabricates a completion notice or edits cache.
        let mut page = AccountPages::default();
        state = live();
        deliver(&mut page, &mut state, Event::Family { steam_id: 7, result: Ok(group(FamilyRole::Adult)) });
        page.family_event(&Event::FamilyAction(Ok(FamilyActionDone::Renamed)), &state);
        assert!(page.family_notice.is_none() && page.family_fresh && page.family_cache.is_some());

        // Confirmed rename invalidates local snapshot and waits for Steam's authoritative reload.
        page.family_busy = true;
        page.family_event(&Event::FamilyAction(Ok(FamilyActionDone::Renamed)), &state);
        assert!(!page.family_busy && page.family_pending && !page.family_fresh && page.family_cache.is_none());
        assert!(page.family_notice.as_ref().is_some_and(|(is_err, _)| !is_err));
    }

    #[test]
    fn family_roles_and_parental_controls_state_web_boundary_in_zh_cn() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            assert_eq!(family_role_label(FamilyRole::Adult), "成人");
            assert_eq!(family_role_label(FamilyRole::Child), "儿童");
            assert_eq!(family_role_label(FamilyRole::Unknown), "成员");

            let adult_summary = family_role_summary(FamilyRole::Adult);
            let child_summary = family_role_summary(FamilyRole::Child);
            assert!(adult_summary.contains("成人") && adult_summary.contains("Steam 网站"));
            assert!(child_summary.contains("儿童") && child_summary.contains("只读") && child_summary.contains("Steam 网站"));

            let adult_boundary = parental_controls_boundary_notice(FamilyRole::Adult);
            let child_boundary = parental_controls_boundary_notice(FamilyRole::Child);
            assert!(adult_boundary.contains("Steam 官方网站") && adult_boundary.contains("无法在本地"));
            assert!(child_boundary.contains("Steam 官方网站") && child_boundary.contains("只读"));
        });
    }

    #[test]
    fn shared_game_ownership_label_handles_self_other_multi_copy_and_excluded() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let own = shared_game_ownership_label(&[7], 7, false, |_| String::new());
            assert_eq!(own, "由 你 拥有");

            let borrowed = shared_game_ownership_label(&[9], 7, false, |id| {
                if id == 9 { "Alice".into() } else { String::new() }
            });
            assert_eq!(borrowed, "由 Alice 拥有");

            let multi = shared_game_ownership_label(&[7, 9], 7, false, |id| {
                if id == 9 { "Alice".into() } else { String::new() }
            });
            assert_eq!(multi, "由 你, Alice 拥有（共 2 份）");

            let blank_name = shared_game_ownership_label(&[99], 7, true, |_| "   ".into());
            assert_eq!(blank_name, "由 99 拥有  ·  无法共享");

            let unknown = shared_game_ownership_label(&[], 7, false, |_| String::new());
            assert_eq!(unknown, "家庭游戏库副本（所有者未知）");
        });
    }
}
