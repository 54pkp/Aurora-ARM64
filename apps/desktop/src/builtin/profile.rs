//! Profiles: yours and your friends'. Shows the equipped profile background,
//! avatar frame, level, bio, and (for you) stats and game history.

use ui::widgets::EditMenu;
use client::Command;
use client::social::{CommentPageRead, comment_pagination, next_comment_start};
use egui::{Align, Align2, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, Ui, pos2, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use model::{Persona, Relationship, SteamId, Visibility, art};
use std::collections::{HashMap, HashSet};
use ui::{Theme, icons, widgets as w};

#[path = "profile_classic.rs"]
mod classic;
#[path = "profile_pages.rs"]
mod pages;
#[path = "profile_edit.rs"]
pub(crate) mod edit;
#[path = "profile_themes.rs"]
pub(crate) mod themes;
#[path = "profile_showcases.rs"]
mod showcases;
#[path = "profile_sidebar.rs"]
mod sidebar;

/// What the profile page shows: the profile, or one of its lists.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
enum Section {
    #[default]
    Profile,
    Games,
    Badges,
    Reviews,
    Groups,
    CommonGroups,
    /// A game's card collection (the game and foil set in `Profile::cards`).
    Cards,
    /// Editing your own profile.
    Edit,
}

impl Section {
    fn slug(self) -> &'static str {
        match self {
            Section::Profile => "",
            Section::Games => "games",
            Section::Badges => "badges",
            Section::Reviews => "reviews",
            Section::Groups => "groups",
            Section::CommonGroups => "groupscommon",
            Section::Cards => "cards",
            Section::Edit => "edit",
        }
    }

    fn from_slug(s: Option<&str>) -> Section {
        [Section::Games, Section::Badges, Section::Reviews, Section::Groups, Section::CommonGroups, Section::Cards].into_iter().find(|x| Some(x.slug()) == s).unwrap_or_default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum GameSort {
    #[default]
    Recent,
    Playtime,
    Name,
}

/// A cached successful profile page or list is not proof of current access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProfileContentAccess { Open, Unconfirmed, FriendsOnly, Private, Offline }

fn profile_content_access(
    viewer: Option<SteamId>, subject: SteamId, live: bool, visibility: Visibility, friend: bool,
) -> ProfileContentAccess {
    use ProfileContentAccess::*;
    if subject != 0 && viewer == Some(subject) { return Open; }
    if subject == 0 || viewer.is_none() || !live { return Offline; }
    match visibility {
        Visibility::Public => Open,
        Visibility::FriendsOnly if friend => Open,
        Visibility::FriendsOnly => FriendsOnly,
        Visibility::Private => Private,
        Visibility::Unknown => Unconfirmed,
    }
}

/// The existing authenticated ProfileInfo event also records the exact
/// subject in the current animation receipt, even when both animation
/// fields are absent. Thus an old profile surviving Reconnecting or
/// same-owner reauth is not a readback for the replacement transport.
pub(crate) fn current_profile_info(state: &client::State, subject: SteamId) -> Option<&model::ProfileInfo> {
    let info = state.profiles.get(&subject).filter(|info| info.steam_id == subject)?;
    (state.account == "demo" || state.current_profile_avatar_motion(subject).is_some()).then_some(info)
}

/// Use profile content only from the exact, current subject. A missing or
/// mismatched projection is not proof of public visibility.
pub(crate) fn profile_subject_access(
    state: &client::State, viewer: Option<SteamId>, subject: SteamId, live: bool,
) -> ProfileContentAccess {
    let visibility = current_profile_info(state, subject).map(|profile| profile.visibility).unwrap_or_default();
    let friend = state.friends.get(&subject) == Some(&Relationship::Friend);
    profile_content_access(viewer, subject, live, visibility, friend)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ProfileSurface {
    viewer: Option<SteamId>,
    epoch: u64,
    subject: SteamId,
    access: ProfileContentAccess,
    remote_ready: bool,
    steam_layout: bool,
}

#[derive(Clone, Copy)]
struct ProfileListReturn { generation: u64, destination: Section, source: egui::Id }

impl ProfileListReturn {
    fn matches(self, generation: u64, destination: Section, source: egui::Id) -> bool {
        self.generation == generation && self.destination == destination && self.source == source
    }
}

/// An in-app badge link owns a single return, not a row number or label.
/// Badge has no separate persistent ID; its exact current card URL supplements
/// the AppID/foil pair, which must be unique in the current badge readback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BadgeReturnPhase { Opening, Viewing, Returning { scroll_frames: u8 } }

struct ProfileBadgeReturn {
    generation: u64,
    scope: ProfileBadgeRead,
    cards: (model::AppId, bool),
    url: String,
    phase: BadgeReturnPhase,
}

type ProfileBadgeRead = (SteamId, u64, SteamId);
type ProfileCardRead = (SteamId, u64, SteamId, model::AppId, bool);

fn profile_badge_read(state: &client::State, subject: SteamId) -> Option<ProfileBadgeRead> {
    let viewer = crate::offline_ui::session_owner(state)?;
    let epoch = state.launch_epoch;
    (state.online() && epoch != 0 && subject != 0).then_some((viewer, epoch, subject))
}

fn profile_card_read(state: &client::State, subject: SteamId, app: model::AppId, foil: bool) -> Option<ProfileCardRead> {
    let (viewer, epoch, subject) = profile_badge_read(state, subject)?;
    (app != 0 && state.card_set_epoch == epoch).then_some((viewer, epoch, subject, app, foil))
}

/// Pending reads use the real result cache. Only an explicit Retry can
/// replace a failure; normal frames and private results never issue a retry.
fn profile_list_read_allowed<T>(current: Option<&Result<T, String>>, retry: bool) -> bool {
    match current {
        None => !retry,
        Some(Err(error)) => retry && error != "private",
        Some(Ok(_)) => false,
    }
}

type ReviewRetryScope = (SteamId, u64, SteamId, u32);

#[derive(Clone, Copy)]
struct ProfileReviewRetry {
    // Viewer, login epoch, subject and page; never store response data here.
    scope: ReviewRetryScope,
    interrupted: bool,
}

#[derive(Default)]
pub struct Profile {
    surface: Option<ProfileSurface>,
    surface_generation: u64,
    list_return: Option<ProfileListReturn>,
    returning_to_profile: bool,
    badge_return: Option<ProfileBadgeReturn>,
    badge_return_fallback: bool,
    restricted_section: Option<Section>,
    owner: Option<SteamId>,
    edit_epoch: u64,
    flags: super::settings::SharedFlags,
    /// `None` = your own profile.
    viewing: Option<SteamId>,
    /// A custom profile URL (steamcommunity.com/id/<name>) waiting for its
    /// SteamID, and the ones asked for.
    vanity: Option<String>,
    vanity_requested: HashSet<String>,
    requested: HashSet<SteamId>,
    games_requested: HashSet<SteamId>,
    /// The profile, or one of its lists (games, badges, reviews, groups).
    section: Section,
    /// Reviews page shown (1-based), and the review pages and group lists asked for.
    review_page: u32,
    lists_requested: HashSet<(SteamId, Section, u32)>,
    ordinary_review_epoch: Option<(SteamId,u64)>,
    review_retry: Option<ProfileReviewRetry>,
    // Only this route owns the strong token; State and workers use weak receipts.
    review_retry_ticket: Option<(std::sync::Arc<()>, client::ProfileReviewRequest)>,
    review_retry_painted: bool,
    review_retry_input_epoch: u64,
    /// The card collection shown: game and foil set.
    cards: (model::AppId, bool),
    cards_requested: HashSet<ProfileCardRead>,
    badges_requested: HashSet<ProfileBadgeRead>,
    games_search: String,
    games_sort: GameSort,
    showcase_requested: HashSet<SteamId>,
    classic_inventory_requested: HashSet<SteamId>,
    /// Last request for an item showcase inventory: (profile, app, context).
    /// Failed inventory RPCs need a retry; keeping only a set left the tiles
    /// shimmering forever after one transient Steam failure.
    showcase_inventories: HashMap<(SteamId, model::AppId, u64), std::time::Instant>,
    /// Steam profile pages and name histories asked for.
    page_reads: sidebar::ProfilePageReads,
    aliases_requested: HashSet<SteamId>,
    /// "Clear Previous Aliases" waiting for confirmation.
    confirm_clear_aliases: bool,
    alias_menu_epoch: u64,
    comments_requested: HashSet<SteamId>,
    comment_read: Option<CommentPageRead>,
    comments_painted: bool,
    /// Draft text belongs to both the current viewer and the profile it targets.
    comment_drafts: HashMap<(SteamId, SteamId), String>,
    /// Which page of comments shows (first comment's index), per profile.
    comment_start: std::collections::HashMap<SteamId, u32>,
    /// Editing your profile ("Edit profile" pages).
    edit: edit::EditState,
}

impl Profile {
    pub fn new(flags: super::settings::SharedFlags) -> Self {
        Self { flags, ..Self::default() }
    }

    fn access_for_section(&self, access: ProfileContentAccess, online: bool, profile_ready: bool) -> ProfileContentAccess {
        use ProfileContentAccess::*;
        match self.section {
            Section::Profile | Section::Games | Section::Edit => access,
            _ if access != Open => access,
            _ if !online => Offline,
            _ if !profile_ready => Unconfirmed,
            _ => Open,
        }
    }

    fn review_retry_for(&mut self, scope: ReviewRetryScope) -> Option<ProfileReviewRetry> {
        if self.review_retry.is_some_and(|retry| retry.scope != scope) {
            self.retire_review_retry();
        }
        self.review_retry
    }

    fn drop_review_retry_ticket(&mut self) {
        if self.review_retry_ticket.take().is_some() && let Some(retry) = self.review_retry {
            self.lists_requested.remove(&(retry.scope.2, Section::Reviews, retry.scope.3));
        }
    }

    fn retire_review_retry(&mut self) {
        self.drop_review_retry_ticket();
        self.review_retry = None;
        self.review_retry_input_epoch = self.review_retry_input_epoch.wrapping_add(1);
    }

    fn interrupt_review_retry(&mut self) {
        self.drop_review_retry_ticket();
        if let Some(retry) = &mut self.review_retry {
            retry.interrupted = true;
        }
        // A press from the previous connection cannot activate a new Retry.
        self.review_retry_input_epoch = self.review_retry_input_epoch.wrapping_add(1);
    }

    fn start_review_retry(&mut self, ctx: &Ctx, scope: ReviewRetryScope) {
        let Some((owner, request)) = ctx.state.begin_profile_review_retry(scope.2, scope.3) else { return; };
        if request.scope() != scope || !self.lists_requested.insert((scope.2, Section::Reviews, scope.3)) { return; }
        self.review_retry = Some(ProfileReviewRetry { scope, interrupted: false });
        self.review_retry_ticket = Some((owner, request.clone()));
        self.review_retry_input_epoch = self.review_retry_input_epoch.wrapping_add(1);
        ctx.send(Command::LoadProfileReviewsScoped { request });
    }

    fn bind_surface(&mut self, surface: ProfileSurface) -> bool {
        if self.surface == Some(surface) { return false; }
        self.retire_badge_return();
        if self.review_retry.is_some_and(|retry| {
            let (viewer, epoch, subject, _) = retry.scope;
            surface.viewer != Some(viewer) || surface.epoch != epoch || surface.subject != subject
        }) {
            self.retire_review_retry();
        }
        self.comment_read = None;
        self.surface = Some(surface);
        self.surface_generation = self.surface_generation.wrapping_add(1);
        self.list_return = None;
        self.returning_to_profile = false;
        true
    }

    fn press_profile_list_link(&mut self, response: &egui::Response, section: Section) -> bool {
        if self.returning_to_profile && self.list_return.is_some_and(|saved|
            saved.matches(self.surface_generation, section, response.id))
            && response.enabled()
        {
            response.request_focus();
            response.scroll_to_me(Some(Align::Center));
            self.list_return = None;
        }
        if !response.clicked() { return false; }
        self.list_return = Some(ProfileListReturn {
            generation: self.surface_generation, destination: section, source: response.id,
        });
        true
    }

    fn retire_badge_return(&mut self) {
        if self.badge_return.take().is_some_and(|saved|
            matches!(saved.phase, BadgeReturnPhase::Returning { .. }))
            && self.section == Section::Badges
        {
            self.badge_return_fallback = true;
        }
    }

    fn navigate_badge_return(
        &mut self, previous: Section, previous_subject: Option<SteamId>, previous_cards: (model::AppId, bool),
    ) {
        let subject = if self.vanity.is_none() {
            self.viewing.or_else(|| self.surface.and_then(|surface| surface.viewer))
        } else {
            None
        };
        let returned = previous == Section::Cards && self.section == Section::Badges
            && subject.is_some() && subject == previous_subject;
        self.badge_return_fallback = returned;
        let Some(saved) = self.badge_return.as_mut() else { return };
        let subject_matches = subject == Some(saved.scope.2)
            && self.surface_generation == saved.generation;
        match saved.phase {
            BadgeReturnPhase::Opening if subject_matches && previous == Section::Badges
                && self.section == Section::Cards && self.cards == saved.cards =>
            {
                saved.phase = BadgeReturnPhase::Viewing;
            }
            BadgeReturnPhase::Viewing if subject_matches && returned && previous_cards == saved.cards => {
                saved.phase = BadgeReturnPhase::Returning { scroll_frames: 0 };
                self.badge_return_fallback = false;
            }
            _ => self.badge_return = None,
        }
    }

    fn restricted_page(
        &mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId,
        access: ProfileContentAccess, changed: bool,
    ) {
        use ProfileContentAccess::*;
        ui.add_space(40.0);
        w::centered(ui, PAGE_W, 0.0, |ui| {
            panel(ui, t, |ui| {
                if self.section != Section::Profile {
                    let (label, destination) = if self.section == Section::Cards {
                        (t!("Back to badges"), format!("{id}/{}", Section::Badges.slug()))
                    } else {
                        (t!("Back to profile"), id.to_string())
                    };
                    let back = w::button(ui, t, Some(icons::ARROW_LEFT), label, w::Kind::Ghost, w::Size::Sm);
                    if back.clicked() && !changed {
                        ctx.navigate("profile", Some(destination));
                    }
                    if (std::mem::take(&mut self.badge_return_fallback) || changed) && back.enabled() { back.request_focus(); }
                    ui.add_space(8.0);
                }
                let name = profile_persona(ctx.state, id).name;
                if !name.is_empty() {
                    ui.add(egui::Label::new(w::text_bold(name, 24.0, t.text)).wrap());
                }
                let title = match access {
                    FriendsOnly => t!("This profile is visible to friends only"),
                    Private => t!("This profile is private"),
                    Unconfirmed => t!("Couldn't open this profile"),
                    Offline => t!("This page needs a connection to Steam."),
                    Open => return,
                };
                ui.add(egui::Label::new(w::text_bold(title, 16.0, t.text)).wrap());
                if matches!(access, FriendsOnly | Private) {
                    ui.add(egui::Label::new(w::text(t!("Games, inventory and friends are hidden by its owner."), 13.0, t.text_dim)).wrap());
                }
                if access == Unconfirmed {
                    if self.requested.contains(&id) {
                        ui.add(egui::Spinner::new().size(18.0).color(t.accent));
                    } else if w::button(ui, t, Some(icons::REFRESH), t!("Retry"), w::Kind::Secondary, w::Size::Sm).clicked()
                        && self.requested.insert(id)
                    {
                        ctx.send(Command::LoadProfile { steam_id: id });
                    }
                }
                if self.section == Section::Profile {
                    ui.horizontal_wrapped(|ui| {
                        if profile_can_open_chat(ctx.state, id)
                            && w::button(ui, t, Some(icons::CHAT), t!("Send a message"), w::Kind::Primary, w::Size::Sm).clicked()
                        {
                            ctx.act(extensions::Action::OpenChat(id));
                        }
                        if w::button(ui, t, Some(icons::EXTERNAL), t!("View on Steam"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            crate::links::open_page(ui.ctx(), &format!("https://steamcommunity.com/profiles/{id}"));
                        }
                        if w::button(ui, t, Some(icons::COPY), t!("Copy SteamID"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            ui.ctx().copy_text(id.to_string());
                            ctx.toast(t!("SteamID copied"));
                        }
                    });
                }
            });
        });
    }

    fn retire_alias_menu(&mut self) {
        self.confirm_clear_aliases = false;
        self.alias_menu_epoch = self.alias_menu_epoch.wrapping_add(1);
        // An interrupted read must not suppress a fresh request after reconnect.
        self.aliases_requested.clear();
    }
}

impl Extension for Profile {
    fn manifest(&self) -> Manifest {
        Manifest { id: "profile", name: "Profile", author: "Aurora", description: "Profiles", core: true, ..Manifest::DEFAULT }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("profile", "Profile", icons::USER_CIRCLE).main().order(40)]
    }

    fn on_event(&mut self, event: &client::Event, ctx: &mut Ctx) {
        if super::community_home::viewer_changed(&mut self.owner, event) {
            *self = Self {
                owner: self.owner,
                edit_epoch: self.edit_epoch.wrapping_add(1),
                alias_menu_epoch: self.alias_menu_epoch.wrapping_add(1),
                review_retry_input_epoch: self.review_retry_input_epoch.wrapping_add(1),
                surface_generation: self.surface_generation.wrapping_add(1),
                flags: self.flags.clone(),
                ..Default::default()
            };
        }
        if matches!(event, client::Event::Connecting | client::Event::LoggedIn { .. }
            | client::Event::LoggedOut { .. } | client::Event::LoginFailed(_)
            | client::Event::LoginCancelled | client::Event::ConnectionError { .. }
            | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }))
        {
            self.retire_badge_return();
            self.page_reads.retire();
            self.requested.clear();
            self.games_requested.clear();
            self.showcase_requested.clear();
            self.classic_inventory_requested.clear();
            self.cards_requested.clear();
            self.badges_requested.clear();
            self.comments_requested.clear();
            self.comment_read = None;
            self.lists_requested.retain(|(_, section, _)| !matches!(section, Section::Groups | Section::Reviews));
            self.ordinary_review_epoch=None;
            if matches!(event, client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. })) {
                self.interrupt_review_retry();
            } else {
                self.retire_review_retry();
            }
        }
        if self.page_reads.bind(ctx.state) {
            if let client::Event::ProfilePageReadFinished { read, .. } = event {
                self.page_reads.received(*read, ctx.state.profile_page_receipt(*read).is_some());
            }
        }
        match event {
            client::Event::LaunchEpoch { owner, epoch } if *owner == ctx.state.steam_id && *epoch == ctx.state.launch_epoch => {
                let current=Some((*owner,*epoch));
                if self.ordinary_review_epoch!=current{
                    self.ordinary_review_epoch=current;
                    self.lists_requested.retain(|(_,section,_)|*section!=Section::Reviews);
                }
                if self.review_retry.is_some_and(|retry| retry.scope.0 != *owner || retry.scope.1 != *epoch) {
                    self.retire_review_retry();
                }
                self.cards_requested.retain(|(viewer, login, ..)| viewer == owner && login == epoch);
                self.badges_requested.retain(|(viewer, login, _)| viewer == owner && login == epoch);
            }
            client::Event::Link(client::Link::Online) => {
                if ctx.state.steam_id!=0 && ctx.state.launch_epoch!=0{
                    self.ordinary_review_epoch=Some((ctx.state.steam_id,ctx.state.launch_epoch));
                }
            }
            client::Event::Badges { steam_id, .. } => {
                if let Some(key) = profile_badge_read(ctx.state, *steam_id) {
                    self.badges_requested.remove(&key);
                }
            }
            client::Event::Comments { steam_id, .. } => {
                self.comments_requested.remove(steam_id);
            }
            client::Event::CardSetSnapshot { viewer, login_epoch, steam_id, app_id, foil, .. } => {
                let key = (*viewer, *login_epoch, *steam_id, *app_id, *foil);
                if profile_card_read(ctx.state, *steam_id, *app_id, *foil) == Some(key) {
                    self.cards_requested.remove(&key);
                }
            }
            client::Event::Profile(p) => { self.requested.remove(&p.steam_id); }
            client::Event::PlayerGames { steam_id, .. } => { self.games_requested.remove(steam_id); }
            client::Event::Showcases { steam_id, .. } => { self.showcase_requested.remove(steam_id); }
            client::Event::Reviews { steam_id, page, .. } if ctx.state.account=="demo" => {
                let scoped = self.review_retry_ticket.as_ref().is_some_and(|(_, request)| {
                    let (_, _, subject, p) = request.scope();
                    subject == *steam_id && p == *page
                });
                if !scoped { self.lists_requested.remove(&(*steam_id, Section::Reviews, *page)); }
            }
            client::Event::ProfileReviewsCurrent(read) => {
                if ctx.state.ordinary_profile_review_applied(read)
                    && let Some((_,_,subject,page))=read.terminal_scope_for(ctx.state.steam_id){
                    let scoped=self.review_retry_ticket.as_ref().is_some_and(|(_,request)|{
                        let (_,_,who,p)=request.scope();who==subject && p==page
                    });
                    if !scoped{self.lists_requested.remove(&(subject,Section::Reviews,page));}
                }
            }
            client::Event::ProfileReviewsScoped { request, .. } => {
                if self.review_retry_ticket.as_ref().is_some_and(|(_, current)| current.same_request(request))
                    && ctx.state.scoped_profile_review_for(request).is_some()
                {
                    let (_, _, subject, page) = request.scope();
                    self.lists_requested.remove(&(subject, Section::Reviews, page));
                }
            }
            client::Event::Connecting | client::Event::LoginCancelled
            | client::Event::Link(client::Link::Offline | client::Link::Reconnecting { .. }) => self.retire_alias_menu(),
            _ => {}
        }
        self.edit_event(event, ctx);
        if let client::Event::AliasesCleared(result) = event {
            match result {
                Ok(()) => ctx.toast(t!("Name history cleared")),
                Err(e) => ctx.toast(t!("Couldn't clear the name history: {error}", error = i18n::tr_dyn(e))),
            }
        }
        if let client::Event::CommentPosted { steam_id, result } = event {
            match result {
                Ok(()) => {
                    if let Some(viewer) = crate::offline_ui::session_owner(ctx.state) {
                        self.comment_drafts.remove(&(viewer, *steam_id));
                    }
                    ctx.toast(t!("Comment posted"));
                }
                Err(e) => ctx.toast(t!("Couldn't post the comment: {error}", error = i18n::tr_dyn(e))),
            }
        }
    }

    fn tick(&mut self, _ctx: &mut Ctx) {
        if !std::mem::take(&mut self.comments_painted) { self.comment_read = None; }
        // Registry tick runs after paint, including while hidden in the
        // tray. Leaving this list drops its request without a new fetch.
        if !std::mem::take(&mut self.review_retry_painted)
            && self.review_retry_ticket.is_some()
        {
            self.interrupt_review_retry();
        }
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.comment_read = None;
        // Modal consent belongs to the profile route that opened it.
        self.retire_alias_menu();
        self.retire_review_retry();
        let previous_subject = self.viewing;
        let previous_section = self.section;
        let previous_cards = self.cards;
        self.returning_to_profile = false;
        // "edit" or "edit/<section>": your profile's settings.
        if let Some(rest) = arg.and_then(|a| a.strip_prefix("edit")) {
            if rest.is_empty() || rest.starts_with('/') {
                self.viewing = None;
                self.vanity = None;
                self.section = Section::Edit;
                self.list_return = None;
                self.badge_return = None;
                self.badge_return_fallback = false;
                self.edit.section = edit::Section::from_arg(rest.trim_start_matches('/'));
                return;
            }
        }
        // "<id>/<part>", or just "<part>" ("games", "badges"…) for your own.
        // "id:<name>/<part>": a custom profile URL, resolved before showing.
        let mut parts = arg.unwrap_or_default().split('/').peekable();
        self.vanity = parts.peek().and_then(|a| a.strip_prefix("id:")).filter(|v| !v.is_empty()).map(|v| v.to_ascii_lowercase());
        self.viewing = parts.peek().and_then(|a| a.parse().ok());
        if self.viewing.is_some() || self.vanity.is_some() || parts.peek() == Some(&"") {
            parts.next();
        }
        self.section = Section::from_slug(parts.next());
        self.returning_to_profile = self.section == Section::Profile
            && self.vanity.is_none() && previous_subject == self.viewing
            && self.list_return.is_some_and(|saved| saved.destination == previous_section);
        if !self.returning_to_profile
            && (!self.list_return.is_some_and(|saved| saved.destination == self.section)
                || previous_subject != self.viewing && previous_subject.is_some())
        {
            self.list_return = None;
        }
        self.review_page = 1;
        if self.section == Section::Cards {
            self.cards = (parts.next().and_then(|a| a.parse().ok()).unwrap_or(0), parts.next() == Some("foil"));
        }
        self.navigate_badge_return(previous_section, previous_subject, previous_cards);
        self.games_search.clear();
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let steam_profile_ui = self.flags.lock().unwrap().steam_profile_ui;
        ui.ctx().data_mut(|d| d.remove::<ProfileStyle>(profile_style_id()));
        // A custom profile URL: find its SteamID first.
        if let Some(vanity) = self.vanity.clone() {
            match ctx.state.vanity_ids.get(&vanity) {
                Some(Ok(steam_id)) => {
                    self.viewing = Some(*steam_id);
                    self.vanity = None;
                }
                Some(Err(e)) => {
                    let e = e.clone();
                    ui.add_space(60.0);
                    ui.vertical_centered(|ui| {
                        ui.label(w::text_bold(t!("Couldn't open this profile"), 18.0, t.text));
                        ui.label(w::text(i18n::tr_dyn(&e), 13.5, t.text_dim));
                        if w::button(ui, &t, Some(icons::EXTERNAL), t!("View on Steam"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            crate::links::open_page(ui.ctx(), &format!("https://steamcommunity.com/id/{vanity}/"));
                        }
                    });
                    return;
                }
                None => {
                    if !profile_session_live(ctx.state) {
                        ui.label(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim));
                        return;
                    }
                    if self.vanity_requested.insert(vanity.clone()) {
                        ctx.send(Command::ResolveProfileUrl { vanity });
                    }
                    ui.add_space(80.0);
                    ui.vertical_centered(|ui| ui.add(egui::Spinner::new().size(28.0).color(t.accent)));
                    return;
                }
            }
        }
        let id = self.viewing.filter(|id| *id != ctx.state.steam_id).unwrap_or(ctx.state.steam_id);
        let viewer = crate::offline_ui::session_owner(ctx.state);
        let mine = id != 0 && viewer == Some(id);
        let online = profile_session_live(ctx.state);
        if !mine || !online {
            self.confirm_clear_aliases = false;
        }
        if id == 0 {
            ui.label(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim));
            return;
        }
        if online && current_profile_info(ctx.state, id).is_none()
            && self.requested.insert(id)
        {
            ctx.send(Command::LoadProfile { steam_id: id });
        }
        let access = profile_subject_access(ctx.state, viewer, id, online);
        let remote_ready = online && current_profile_info(ctx.state, id).is_some();
        let changed = self.bind_surface(ProfileSurface {
            viewer, epoch: ctx.state.launch_epoch, subject: id, access, remote_ready, steam_layout: steam_profile_ui,
        });
        // Keep opener identity across subroutes, but never register an
        // online-only subpage from an offline or unconfirmed profile.
        let section_access = self.access_for_section(access, online, remote_ready);
        if section_access != ProfileContentAccess::Open {
            self.retire_badge_return();
            if self.section == Section::Reviews && self.review_retry.is_some_and(|retry| !retry.interrupted) {
                // Covered or unconfirmed content cannot retain a live retry.
                // Reconnect still needs a new explicit Retry, not auto replay.
                self.interrupt_review_retry();
            }
            let new_restricted_route = changed || self.restricted_section != Some(self.section);
            self.restricted_section = Some(self.section);
            ui.push_id(("profile-restricted", self.surface_generation, self.section), |ui| {
                self.restricted_page(ui, &t, ctx, id, section_access, new_restricted_route);
            });
            return;
        }
        self.restricted_section = None;
        let open = true;
        if remote_ready && !ctx.state.player_games.contains_key(&id) && self.games_requested.insert(id) {
            ctx.send(Command::LoadPlayerGames { steam_id: id, language: i18n::language().steam_name().into() });
        }
        // Right-click on empty space: "Copy page URL" (this profile on Steam).
        let path = match self.section {
            Section::Games => "games/?tab=all",
            Section::Badges => "badges/",
            Section::Reviews => "recommended/",
            Section::Groups => "groups/",
            Section::CommonGroups => "groupscommon/",
            Section::Cards => "badges/",
            Section::Edit => "edit/info",
            Section::Profile => "",
        };
        crate::links::page_url_menu(ui, &format!("https://steamcommunity.com/profiles/{id}/{path}"));

        if !steam_profile_ui {
            ui.push_id(("profile-classic", self.surface_generation, self.section), |ui| {
                self.classic_page(ui, &t, ctx, id, remote_ready);
            });
            if self.returning_to_profile {
                self.list_return = None;
                self.returning_to_profile = false;
            }
            return;
        }
        let persona = profile_persona(ctx.state, id);
        let info = current_profile_info(ctx.state, id).cloned();
        let display_name = profile_public_name(ctx.state, &persona, mine).to_owned();

        // The profile's own Steam theme or game profile colors its panels,
        // like on Steam. Profiles without one keep Aurora's look.
        let steam_theme = match remote_ready.then(|| self.cached_profile_page(ctx.state, id))
            .flatten().and_then(|r| r.as_ref().ok()) {

            Some(p) if p.theme == "GameProfile" => themes::from_vars(&p.theme_vars),
            Some(p) if !p.theme.is_empty() => themes::get(&p.theme),
            _ => info.as_ref().map(|i| i.theme.as_str()).filter(|t| !t.is_empty() && *t != "Default").and_then(themes::get),
        };
        ui.ctx().data_mut(|d| d.insert_temp(profile_style_id(), ProfileStyle::Steam(steam_theme)));

        // Full-page background, like a Steam profile.
        let full = ui.max_rect();
        let bg_url = info.as_ref().and_then(|i| i.background.clone());
        // Steam's page is black around and below a profile background,
        // whatever Aurora theme is in use.
        if bg_url.is_some() && self.section == Section::Profile {
            ui.painter().rect_filled(full, CornerRadius::ZERO, Color32::BLACK);
        }
        if bg_url.is_none() {
            w::gradient(ui.painter(), Rect::from_min_size(full.min, vec2(full.width(), 340.0)), t.accent.gamma_multiply(0.30), t.accent_2.gamma_multiply(0.18), true);
            w::fade_down(ui, Rect::from_min_size(full.min, vec2(full.width(), 340.0)), t.bg, 0.0);
        }

        let is_game_profile = matches!(self.cached_profile_page(ctx.state, id), Some(Ok(p)) if p.theme == "GameProfile");
        let bg_full = info.as_ref().is_some_and(|i| i.background_full);

        egui::ScrollArea::vertical()
            .id_salt(("profile", self.surface_generation, self.section, (self.section == Section::Cards).then_some(self.cards)))
            .auto_shrink([false, false]).show(ui, |ui| {
            // As on Steam, the background belongs to the page: its own size,
            // centered at the top ("Full Screen": as wide as the window), and
            // it scrolls away with the content.
            let page_top = ui.max_rect().top();
            let bg_rect = bg_url.as_deref().and_then(|url| w::paint_page_background(ui, full.center().x, page_top, url, bg_full.then_some(full.width())));
            // The page column and its parts, painted once their size is known.
            let column_slot = ui.painter().add(egui::Shape::Noop);
            let content_slot = ui.painter().add(egui::Shape::Noop);
            let tint_slot = ui.painter().add(egui::Shape::Noop);
            w::centered(ui, PAGE_W, 0.0, |ui| {
                match self.section {
                    Section::Profile => {}
                    Section::Games => {
                        ui.add_space(40.0);
                        return self.games_page(ui, &t, ctx, id, &display_name, mine);
                    }
                    Section::Edit => {
                        ui.add_space(40.0);
                        return ui.push_id(("profile-edit", self.edit_epoch), |ui| self.edit_page(ui, &t, ctx)).inner;
                    }
                    other => {
                        ui.add_space(40.0);
                        return self.list_page(ui, &t, ctx, id, &display_name, mine, other);
                    }
                }
                // Steam's grid: a 976 px column; the header holds the avatar,
                // the name column at 228 px and the Level block at 676 px;
                // below, a 652 px and a 288 px column with 12 px gutters.
                let col = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 0.0));
                // The columns get the height the scroll area offers, like any
                // page content; infinite room would push centered rows (and
                // everything after them, like the comments) out of sight.
                let col_h = ui.available_height().max(1.0);
                let scale_w = col.width();
                let right_w = RIGHT_W.min(scale_w * 0.32);
                let left_w = (scale_w - right_w - GUTTER * 3.0).max(200.0);
                let right_x = col.left() + GUTTER * 2.0 + left_w;
                let lanes = ProfileHeaderLanes::measure(scale_w, right_x - col.left(), right_w);
                let header_top = col.top();
                // ---- header ----
                let avatar_box = Rect::from_min_size(pos2(col.left() + 24.0, header_top + 24.0),
                    egui::Vec2::splat(lanes.avatar_size));
                {
                    // Steam: a 166 px box, the picture inset 2 px (162 px) on
                    // the status color's border, and the frame drawn over the
                    // picture at 1.22× its size, centered.
                    let img = avatar_box.shrink(2.0);
                    let still = art::avatar_full(persona.avatar_hash.as_deref());
                    let avatar_url = info.as_ref().and_then(|i| i.animated_avatar.as_deref()).unwrap_or(&still);
                    let frame = info.as_ref().and_then(|i| i.avatar_frame.as_deref());
                    if frame.is_none() {
                        ui.painter().rect_filled(avatar_box, CornerRadius::ZERO, avatar_border(&t, &persona));
                    }
                    // Animated avatars and frames play, capped for performance.
                    if !w::paint_cover_animated(ui, img, avatar_url, CornerRadius::ZERO, AVATAR_FPS) {
                        w::skeleton(ui, &t, img, CornerRadius::ZERO);
                    }
                    if let Some(frame) = frame {
                        w::paint_cover_animated(ui, Rect::from_center_size(img.center(), img.size() * 1.22), frame, CornerRadius::ZERO, AVATAR_FPS);
                    }
                }
                let name_x = col.left() + lanes.name_x;
                let name_w = lanes.name_width;
                let mut name_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(name_x, header_top + 28.0), vec2(name_w, col_h))).layout(Layout::top_down(Align::Min)));
                // Child layout may still report requested widths (e.g. a long
                // unbroken real name). Never paint into the action lane.
                let name_clip = name_ui.clip_rect();
                name_ui.set_clip_rect(name_clip.intersect(Rect::from_min_max(
                    pos2(name_x, name_clip.top()), pos2(name_x + name_w, name_clip.bottom()))));
                {
                    let ui = &mut name_ui;
                    ui.set_width(name_w);
                    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
                    // Rows as tall as their text, like Steam's lines: the
                    // theme's 32 px button height would pad the location and
                    // summary rows and push the summary down.
                    ui.spacing_mut().interact_size.y = 0.0;
                    {
                                let name = if mine || persona.nickname.is_none() {
                                    display_name.clone()
                                } else {
                                    persona.display_name()
                                };
                                // Steam's `profile_header_centered_persona`: the
                                // name and the real name / location line, with
                                // 18 px under it before the summary (the same
                                // when there's no location line).
                                let persona_block = ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    // Pin the alias control at the end of the actual
                                    // heading width; the name cannot claim that space.
                                    let caret_width = ui.available_width().clamp(0.0, 26.0);
                                    let name_width = (ui.available_width() - caret_width - ui.spacing().item_spacing.x).max(0.0);
                                    if name_width > 0.0 {
                                        // Measure the full title against the reserved text lane,
                                        // without introducing a second focusable scroll surface.
                                        ui.add_sized(vec2(name_width, 30.0), egui::Label::new(
                                            w::text(&name, 30.0, Color32::WHITE)).truncate()
                                            .selectable(false)).on_hover_text(&name);
                                    }
                                    // Alias history belongs to the live viewer and
                                    // is not revived by a cache left at reconnect.
                                    let menu_available = online && current_profile_info(ctx.state, id).is_some();
                                    ui.push_id(("profile-aliases", id, self.alias_menu_epoch), |ui| {
                                        ui.add_enabled_ui(menu_available, |ui| {
                                            let chevron = ui.add_sized(vec2(caret_width, 22.0), egui::Label::new(
                                                w::text(icons::CARET_DOWN, 16.0, t.text_dim)).sense(Sense::click()))
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .on_hover_text(t!("Previous names"))
                                                .on_disabled_hover_text(t!("This page needs a connection to Steam."));
                                            if menu_available {
                                                egui::Popup::menu(&chevron).width(280.0)
                                                    .show(|ui| self.aliases_menu(ui, &t, ctx, id, mine && online));
                                            }
                                        });
                                    });
                                });
                                if let Some(i) = &info {
                                    // Real name, then the country flag and location, like Steam.
                                    let flag = match self.cached_profile_page(ctx.state, id) {
                                        Some(Ok(p)) => p.country_flag.clone(),
                                        _ => String::new(),
                                    };
                                    if !i.real_name.is_empty() || !i.location.is_empty() {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 6.0;
                                            if !i.real_name.is_empty() {
                                                ui.label(w::text(&i.real_name, 14.0, t.text_dim));
                                            }
                                            if !i.location.is_empty() {
                                                if !i.real_name.is_empty() {
                                                    ui.add_space(4.0);
                                                }
                                                if !flag.is_empty() {
                                                    let (fr, _) = ui.allocate_exact_size(vec2(16.0, 11.0), Sense::hover());
                                                    w::paint_contain(ui, fr, &flag, Align2::CENTER_CENTER);
                                                }
                                                ui.label(w::text(&i.location, 14.0, t.text_dim));
                                            }
                                        });
                                    }
                                } else {
                                    let (r, _) = ui.allocate_exact_size(vec2(220.0, 14.0), Sense::hover());
                                    w::skeleton(ui, &t, r, CornerRadius::same(4));
                                }
                                }).response.rect;
                                let gap = persona_block.bottom() + PERSONA_PADDING_BOTTOM - ui.cursor().top();
                                ui.add_space(gap.max(0.0));
                                // Leading line breaks go, but not full-width
                                // spaces: people indent with them, and Steam
                                // keeps that indent.
                                match info.as_ref().map(|i| i.summary.trim_end().trim_start_matches(|c: char| c.is_ascii_whitespace()).to_string()) {
                                    Some(s) if !s.trim().is_empty() => {
                                        // Steam's BBCode, emoticons and emoji, like the real profile.
                                        summary(ui, &t, ctx, id, self.surface_generation, self.alias_menu_epoch, &s);
                                    }
                                    Some(_) => {
                                        ui.label(w::text(t!("No profile summary yet."), 13.5, t.text_faint));
                                    }
                                    None => {
                                        for wdt in [380.0, 300.0] {
                                            let (r, _) = ui.allocate_exact_size(vec2(wdt, 12.0), Sense::hover());
                                            w::skeleton(ui, &t, r, CornerRadius::same(4));
                                        }
                                    }
                                }
                    }
                }
                // Level, featured badge, actions and Member since, at the
                // right column's x like Steam.
                let action_top = if lanes.stacked {
                    avatar_box.bottom().max(name_ui.min_rect().bottom()) + GUTTER
                } else {
                    header_top + 28.0
                };
                let action_at = pos2(col.left() + lanes.action_x, action_top);
                let mut side_ui = ui.new_child(egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(action_at, vec2(lanes.action_width, col_h)))
                    .layout(Layout::top_down(Align::Min)));
                side_ui.set_width(lanes.action_width);
                let since = info.as_ref().and_then(|i| i.member_since);
                self.header_side(&mut side_ui, &t, ctx, id, mine, since, remote_ready);
                // Steam's header is at least 230 px tall; taller when its text runs longer.
                let header_bottom = (header_top + HEADER_H).max(name_ui.min_rect().bottom() + 24.0).max(side_ui.min_rect().bottom() + 24.0);
                ui.allocate_rect(Rect::from_min_max(col.min, pos2(col.right(), header_bottom)), Sense::hover());

                // ---- the two columns ----
                let content_top = header_bottom;
                let mut left_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(col.left() + GUTTER, content_top + GUTTER), vec2(left_w, col_h))).layout(Layout::top_down(Align::Min)));
                left_ui.set_width(left_w);
                {
                    let ui = &mut left_ui;
                    if remote_ready {
                        self.showcases(ui, &t, ctx, id);
                        self.recent_activity(ui, &t, ctx, id);
                        self.comments(ui, &t, ctx, id, mine);
                    } else {
                        // The own profile keeps ownership-checked local play
                        // history, not companion views from the retired link.
                        self.recent_games_readout(ui, &t, ctx, id, false);
                    }
                }
                // Steam's right column is its own box with its content 10 px
                // in, 12 px away from the left column.
                let right_inner = right_w - PANEL_PAD * 2.0;
                let mut right_ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(right_x + PANEL_PAD, content_top + GUTTER), vec2(right_inner, col_h))).layout(Layout::top_down(Align::Min)));
                right_ui.set_width(right_inner);
                if remote_ready {
                    self.right_column(&mut right_ui, &t, ctx, id, mine, open, &persona);
                } else if mine {
                    self.local_games_link(&mut right_ui, &t, ctx, id);
                }
                let content_bottom = left_ui.min_rect().bottom().max(right_ui.min_rect().bottom()) + GUTTER;
                ui.allocate_rect(Rect::from_min_max(pos2(col.left(), content_top), pos2(col.right(), content_bottom)), Sense::hover());

                // ---- the page column behind it all, as Steam themes paint it ----
                let column = Rect::from_min_max(pos2(col.left(), page_top), pos2(col.right(), content_bottom));
                match profile_theme(ui) {
                    // Game profiles: a see-through header, and each column
                    // frosted on its own with a gap between, like Steam.
                    Some(theme) if is_game_profile => {
                        let boxes = [
                            Rect::from_min_max(pos2(col.left() + GUTTER, content_top), pos2(right_x - GUTTER, content_bottom)),
                            Rect::from_min_max(pos2(right_x, content_top), pos2(right_x + right_w, content_bottom)),
                        ];
                        if let (Some(url), Some(bg)) = (bg_url.as_deref(), bg_rect) {
                            let shapes: Vec<egui::Shape> = boxes.iter().filter_map(|b| w::blurred_background_shape(ui, bg, *b, url)).collect();
                            ui.painter().set(content_slot, egui::Shape::Vec(shapes));
                        }
                        ui.painter().set(tint_slot, egui::Shape::Vec(boxes.iter().map(|b| egui::Shape::rect_filled(*b, CornerRadius::ZERO, theme.frost_tint())).collect()));
                    }
                    // Other themes: the whole column tinted, the panels on top.
                    Some(theme) => {
                        ui.painter().set(column_slot, egui::Shape::rect_filled(column, CornerRadius::ZERO, theme.column_fill()));
                    }
                    // Steam's default look.
                    None => {
                        ui.painter().set(column_slot, egui::Shape::rect_filled(column, CornerRadius::ZERO, Color32::from_black_alpha(110)));
                    }
                }
            });
            ui.add_space(40.0);
        });
        if self.returning_to_profile {
            // Never restore to a different row or steal focus on a later repaint.
            self.list_return = None;
            self.returning_to_profile = false;
        }
        if mine && online {
            self.clear_aliases_dialog(ui, &t, ctx);
        }
    }
}

/// Where a profile link goes.
enum Link {
    Page(&'static str, Option<String>),
    /// One of this profile's lists.
    Section(Section),
    Web(String),
}

impl Profile {
    fn local_games_link(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId) {
        if crate::offline_ui::session_owner(ctx.state) != Some(id) { return; }
        let response = w::button(ui, t, Some(icons::BOOKS), t!("Games"), w::Kind::Secondary, w::Size::Sm);
        if self.press_profile_list_link(&response, Section::Games) {
            ctx.navigate("profile", Some(format!("{id}/games")));
        }
    }

    /// Right column: level, links with counts, and friends.
    fn sidebar(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, mine: bool, open: bool) {
        if !open {
            return;
        }
        let owned = ctx.state.apps.as_ref().map(|a| a.values().filter(|a| !a.is_dlc()).count());
        let games = match ctx.state.player_games.get(&id) {
            Some(Ok(g)) if mine && g.is_empty() => owned.map(|n| n.to_string()).unwrap_or_default(),
            Some(Ok(g)) => g.len().to_string(),
            Some(Err(_)) => "—".into(),
            None if mine => owned.map(|n| n.to_string()).unwrap_or_default(),
            None => String::new(),
        };
        let items: u64 = match ctx.state.inventory_apps.get(&id) {
            Some(Ok(apps)) => apps.iter().flat_map(|a| a.contexts.iter()).map(|c| c.2 as u64).sum(),
            _ => ctx.state.inventories.iter().filter(|(k, _)| k.0 == id).map(|(_, v)| v.total as u64).sum(),
        };
        let web = |path: &str| Link::Web(format!("https://steamcommunity.com/profiles/{id}/{path}"));
        let friends_link = if mine { Link::Page("community", None) } else { web("friends/") };
        let friends_count = if mine { ctx.state.friend_count().to_string() } else { String::new() };
        // Counts once those lists have loaded.
        let reviews = match ctx.state.reviews.get(&(id, 1)) {
            Some(Ok(r)) if r.total > 0 => r.total.to_string(),
            _ => String::new(),
        };
        let groups = match ctx.state.groups.get(&id) {
            Some(Ok(g)) if !g.is_empty() => g.len().to_string(),
            _ => String::new(),
        };
        let links: Vec<(&str, &str, String, Link)> = vec![
            (icons::BOOKS, t!("Games"), games, Link::Section(Section::Games)),
            (icons::BACKPACK, t!("Inventory"), if items > 0 { items.to_string() } else { String::new() }, Link::Page("inventory", Some(id.to_string()))),
            (icons::USERS, t!("Friends"), friends_count, friends_link),
            (icons::MEDAL, t!("Badges"), String::new(), Link::Section(Section::Badges)),
            (icons::CAMERA, t!("Screenshots"), String::new(), Link::Page("user_files", Some(format!("{id}/screenshots")))),
            (icons::CUBE, t!("Workshop items"), String::new(), Link::Page("user_files", Some(format!("{id}/workshop")))),
            (icons::BOOKS, t!("Guides"), String::new(), Link::Page("user_files", Some(format!("{id}/guides")))),
            (icons::THUMBS_UP, t!("Reviews"), reviews, Link::Section(Section::Reviews)),
            (icons::USERS_THREE, t!("Groups"), groups, Link::Section(Section::Groups)),
        ];
        panel(ui, t, |ui| {
            for (icon, label, count, link) in links {
                ui.push_id(("profile-side-link", id, label), |ui| {
                    let external = matches!(link, Link::Web(_));
                    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
                    let p = ui.painter();
                    p.rect_filled(r, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface_hover, hover));
                    p.text(pos2(r.left() + 14.0, r.center().y), Align2::CENTER_CENTER, icon, w::font(16.0), t.accent);
                    p.text(pos2(r.left() + 34.0, r.center().y), Align2::LEFT_CENTER, label, w::font_medium(14.0), w::mix(t.text_dim, t.text, hover));
                    if !count.is_empty() {
                        p.text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, &count, w::font_bold(14.0), t.text);
                    } else if external {
                        p.text(pos2(r.right() - 10.0, r.center().y), Align2::RIGHT_CENTER, icons::EXTERNAL, w::font(12.0), t.text_faint);
                    }
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    let resp = if external { resp.on_hover_text(t!("Opens in your browser")) } else { resp };
                    match link {
                        Link::Section(s) if self.press_profile_list_link(&resp, s) => {
                            ctx.navigate("profile", Some(format!("{id}/{}", s.slug())));
                        }
                        Link::Page(page, arg) if resp.clicked() => ctx.navigate(page, arg),
                        Link::Web(url) if resp.clicked() => crate::links::open_page(ui.ctx(), &url),
                        _ => {}
                    }
                });
            }
        });
        if mine {
            let friends: Vec<_> = ctx.state.friend_list().into_iter()
                .map(|p| project_profile_presence(ctx.state, p)).collect();
            if !friends.is_empty() {
                ui.add_space(12.0);
                panel(ui, t, |ui| {
                    let online = friends.iter().filter(|p| !matches!(p.state, model::PersonaState::Offline | model::PersonaState::Invisible)).count();
                    ui.horizontal(|ui| {
                        ui.label(w::text_bold(t!("Friends"), 16.0, t.text));
                        ui.label(w::text(t!("{n} online", n = online), 12.5, t.online));
                    });
                    ui.add_space(6.0);
                    for p in friends.iter().take(8) {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, t.corner_small(), t.surface_hover);
                        }
                        let av = Rect::from_min_size(r.min + vec2(4.0, 4.0), vec2(32.0, 32.0));
                        if !w::paint_cover(ui, av, &art::avatar(p.avatar_hash.as_deref()), CornerRadius::same(4)) {
                            w::skeleton(ui, t, av, CornerRadius::same(4));
                        }
                        let color = crate::shell::status_color(t, p);
                        ui.painter().text(pos2(av.right() + 10.0, r.top() + 13.0), Align2::LEFT_CENTER, &p.name, w::font_semibold(13.0), t.text);
                        ui.painter().text(pos2(av.right() + 10.0, r.top() + 29.0), Align2::LEFT_CENTER, crate::shell::status_text(ctx.state, p), w::font(11.5), color);
                        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            ctx.navigate("profile", Some(p.steam_id.to_string()));
                        }
                    }
                    if friends.len() > 8 && ui.link(w::text(t!("See all {n} friends", n = friends.len()), 12.5, t.accent)).clicked() {
                        ctx.navigate("community", None);
                    }
                });
            }
        }
    }

    fn request_badges(&mut self, ctx: &Ctx, id: SteamId, retry: bool) {
        let Some(key) = profile_badge_read(ctx.state, id) else { return; };
        if profile_list_read_allowed(ctx.state.badges.get(&id), retry) && self.badges_requested.insert(key) {
            ctx.send(Command::LoadBadges { steam_id: id });
        }
    }

    fn request_card_collection(&mut self, ctx: &Ctx, key: ProfileCardRead, retry: bool) {
        let (_, _, id, app, foil) = key;
        if profile_card_read(ctx.state, id, app, foil) == Some(key)
            && profile_list_read_allowed(ctx.state.card_sets.get(&(id, app, foil)), retry)
            && self.cards_requested.insert(key)
        {
            ctx.send(Command::LoadCardSet { steam_id: id, app_id: app, foil });
        }
    }

    fn read_comments(&mut self, ctx: &Ctx, id: SteamId, start: u32) {
        if ctx.state.account == "demo" {
            self.comment_start.insert(id, start);
            ctx.send(Command::LoadComments { steam_id: id, start });
        } else if let Some(scope) = ctx.state.comment_page_scope() {
            let read = CommentPageRead::next(self.comment_read, scope, id, start);
            self.comment_read = Some(read);
            ctx.send(Command::LoadCommentsForVisit { read });
        }
    }

    fn visible_comments<'a>(&self, state: &'a client::State, id: SteamId)
        -> Option<&'a Result<model::Comments, String>>
    {
        if state.account == "demo" { return state.comments.get(&id); }
        let read = self.comment_read.filter(|read| read.matches(state.comment_page_scope(), id))?;
        state.comment_page(read)
    }

    fn request_social(&mut self, ctx: &mut Ctx, id: SteamId) {
        if !ctx.state.online() { return; }
        self.request_badges(ctx, id, false);
        if ctx.state.account == "demo" {
            if !ctx.state.comments.contains_key(&id) && self.comments_requested.insert(id) {
                ctx.send(Command::LoadComments { steam_id: id, start: 0 });
            }
        } else if let Some(scope) = ctx.state.comment_page_scope() {
            let current = self.comment_read.filter(|read| read.matches(Some(scope), id));
            let start = current.map_or(Some(0), |read| next_comment_start(ctx.state, read));
            if let Some(start) = start { self.read_comments(ctx, id, start); }
        }
        // For the review and group counts in the sidebar.
        if profile_session_live(ctx.state)
            && !ctx.state.reviews.contains_key(&(id, 1))
            && self.lists_requested.insert((id, Section::Reviews, 1))
        {
            ctx.send(Command::LoadReviews { steam_id: id, page: 1 });
        }
        if self.lists_requested.insert((id, Section::Groups, 0)) {
            ctx.send(Command::LoadGroups { steam_id: id });
        }
    }

    /// Profile comments, with posting. Respects profiles that hide or turn
    /// off comments (Steam answers with the reason, which is shown).
    fn comments(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, mine: bool) {
        self.comments_painted = true;
        self.request_social(ctx, id);
        let online = ctx.state.online();
        panel(ui, t, |ui| {
            if !online {
                ui.label(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim));
            }
            let total = match self.visible_comments(ctx.state, id) {
                Some(Ok(c)) => c.total,
                _ => 0,
            };
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Comments"), 17.0, t.text));
                if total > 0 {
                    ui.label(w::text(total.to_string(), 14.0, t.text_dim));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if online && w::icon_button(ui, t, icons::REFRESH, t!("Refresh"), false, 0).clicked() {
                        self.read_comments(ctx, id, 0);
                    }
                });
            });
            ui.add_space(6.0);
            let data = match self.visible_comments(ctx.state, id) {
                None if !online => return,
                None => {
                    for _ in 0..2 {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
                        w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                    }
                    return;
                }
                Some(Err(e)) => {
                    let why = if e.to_lowercase().contains("private") {
                        t!("This profile's comments are private.").to_string()
                    } else {
                        t!("Comments aren't available on this profile: {reason}", reason = i18n::tr_dyn(e))
                    };
                    ui.horizontal(|ui| {
                        ui.label(w::text(icons::LOCK_SIMPLE, 16.0, t.text_faint));
                        ui.label(w::text(why, 13.0, t.text_dim));
                    });
                    return;
                }
                Some(Ok(c)) => c.clone(),
            };
            if online && let Some(viewer) = crate::offline_ui::session_owner(ctx.state) {
                // Composer.
                let draft = self.comment_drafts.entry((viewer, id)).or_default();
                let hint = if mine { t!("Write a comment on your profile…") } else { t!("Add a comment…") };
                ui.add(egui::TextEdit::multiline(draft).id_salt(("profile-comment", self.surface_generation)).hint_text(hint).desired_rows(2).desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).with_edit_menu();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let text = draft.trim().to_string();
                    ui.add_enabled_ui(!text.is_empty() && text.chars().count() <= 1000, |ui| {
                        if w::button(ui, t, Some(icons::SEND), t!("Post comment"), w::Kind::Primary, w::Size::Sm).clicked() {
                            ctx.send(Command::PostComment { steam_id: id, text });
                        }
                    });
                    ui.label(w::text(format!("{}/1000", draft.chars().count()), 11.5, t.text_faint));
                });
                ui.add_space(8.0);
            }
            if data.items.is_empty() {
                ui.label(w::text(t!("No comments yet."), 13.0, t.text_faint));
            }
            // At most a page, even if Steam sends more (e.g. after posting).
            for c in data.items.iter().take(model::COMMENTS_PER_PAGE as usize) {
                ui.separator();
                ui.horizontal_top(|ui| {
                    let (av, resp) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::click());
                    match &c.avatar {
                        Some(u) => {
                            if !w::paint_cover(ui, av, u, CornerRadius::same(4)) {
                                w::skeleton(ui, t, av, CornerRadius::same(4));
                            }
                        }
                        None => w::placeholder(ui, t, av, "", CornerRadius::same(4)),
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ctx.navigate("profile", Some(c.author.to_string()));
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            if ui.add(egui::Label::new(w::text_semibold(&c.name, 13.5, t.accent)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                ctx.navigate("profile", Some(c.author.to_string()));
                            }
                            if c.time > 0 {
                                ui.label(w::text(ui::ago(c.time), 11.5, t.text_faint));
                            }
                            // Steam lets you delete any comment on your profile, and your own anywhere.
                            if online && (mine || c.author == ctx.state.steam_id) {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if w::icon_button(ui, t, icons::TRASH, t!("Delete comment"), false, 0).clicked() {
                                        ctx.send(Command::DeleteComment { steam_id: id, comment_id: c.id });
                                    }
                                });
                            }
                        });
                        match profile_style(ui) {
                            ProfileStyle::Classic => {
                                w::markup_label(ui, c.html.trim(), 13.5, t.text);
                            }
                            ProfileStyle::Steam(_) => {
                                let url = ui::steam_text::show(ui, t, c.html.trim(), ui::steam_text::Mode::Markup, 13.5, t.text);
                                showcases::follow(ctx, url);
                            }
                        }
                    });
                });
            }
            let start = if ctx.state.account == "demo" {
                self.comment_start.get(&id).copied().unwrap_or(0)
            } else { self.comment_read.map_or(0, |read| read.start) };
            let menu = comment_pagination(start, data.total);
            if online && menu.pages > 1 && menu.correction.is_none() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let mut go = None;
                    ui.add_enabled_ui(menu.newer.is_some(), |ui| {
                        if w::button(ui, t, Some(icons::CARET_LEFT), t!("Newer"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            go = menu.newer;
                        }
                    });
                    ui.label(w::text(t!("Page {page} of {pages}", page = menu.page, pages = menu.pages), 12.5, t.text_dim));
                    ui.add_enabled_ui(menu.older.is_some(), |ui| {
                        if w::button(ui, t, Some(icons::CARET_RIGHT), t!("Older"), w::Kind::Ghost, w::Size::Sm).clicked() {
                            go = menu.older;
                        }
                    });
                    if let Some(s) = go { self.read_comments(ctx, id, s); }
                });
            }
        });
    }

    /// Recently played games on someone else's profile, like Steam's.
    fn recent_games(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId) {
        self.recent_games_readout(ui, t, ctx, id, true);
    }

    fn recent_games_readout(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, allow_loading: bool) {
        let cached = current_profile_info(ctx.state, id)
            .and_then(|_| ctx.state.player_games.get(&id)).cloned();
        let offline = !ctx.state.online();
        // Only the active account can fall back to personal_games' ownership-checked history.
        let own_local = id != 0 && crate::offline_ui::session_owner(ctx.state) == Some(id);
        let fallback = || own_local.then(|| Ok(Vec::new()));
        let result = match cached {
            Some(Err(_)) if own_local => fallback(),
            result => result.or_else(fallback),
        };
        let Some(result) = result else {
            panel(ui, t, |ui| {
                ui.label(w::text_bold(t!("Recent activity"), 17.0, t.text));
                if offline || !allow_loading {
                    ui.label(w::text(if offline { t!("This page needs a connection to Steam.") }
                        else { t!("Couldn't open this profile") }, 13.5, t.text_dim));
                    return;
                }
                for _ in 0..3 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
                    w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                }
            });
            return;
        };
        let Ok(mut games) = result else { return };
        // Your own profile: fall back to this PC's play history.
        if games.is_empty() && id == ctx.state.steam_id {
            games = local_profile_games(ctx);
        }
        let total_hours: u64 = games.iter().map(|g| g.playtime_minutes).sum::<u64>() / 60;
        let recent_minutes: u64 = games.iter().map(|g| g.playtime_2weeks).sum();
        games.sort_by_key(|g| std::cmp::Reverse((g.playtime_2weeks, g.last_played)));
        panel(ui, t, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(t!("Recent activity"), 17.0, t.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(w::text(t!("{hours} hours past 2 weeks · {total} hours total", hours = format!("{:.1}", recent_minutes as f64 / 60.0), total = total_hours), 12.5, t.text_dim));
                });
            });
            ui.add_space(6.0);
            let shown: Vec<_> = games.iter().filter(|g| g.last_played.is_some() || g.playtime_2weeks > 0).take(4).collect();
            if shown.is_empty() {
                ui.label(w::text(t!("No recent games."), 13.5, t.text_faint));
            }
            for g in shown {
                game_row(ui, t, ctx, g);
            }
            ui.add_space(6.0);
            if ui.link(w::text(t!("See all {n} games", n = games.len()), 13.0, t.accent)).clicked() {
                ctx.navigate("profile", Some(format!("{id}/games")));
            }
        });
    }

    /// Full games list for a profile.
    fn games_page(&mut self, ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, name: &str, mine: bool) {
        ui.horizontal(|ui| {
            if w::button(ui, t, Some(icons::ARROW_LEFT), t!("Back to profile"), w::Kind::Ghost, w::Size::Sm).clicked() {
                ctx.navigate("profile", Some(id.to_string()));
            }
        });
        ui.add_space(8.0);
        panel(ui, t, |ui| {
            let title = if mine { t!("Your games").to_string() } else { t!("{name}'s games", name = name) };
            ui.label(w::text_bold(title, 24.0, t.text));
            let games = match ctx.state.player_games.get(&id).cloned()
                .filter(|_| current_profile_info(ctx.state, id).is_some())
            {
                None if mine => local_profile_games(ctx),
                None if !ctx.state.online() => {
                    ui.label(w::text(t!("This page needs a connection to Steam."), 13.5, t.text_dim));
                    return;
                }
                None => {
                    for _ in 0..8 {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
                        w::skeleton(ui, t, r.shrink2(vec2(0.0, 4.0)), t.corner_small());
                    }
                    return;
                }
                Some(Err(e)) => {
                    let body = if e == "private" { t!("Its owner has chosen not to show their games.").to_string() } else { e };
                    w::empty(ui, t, icons::LOCK_SIMPLE, t!("These games are hidden"), &body);
                    return;
                }
                Some(Ok(g)) => g,
            };
            let hours: u64 = games.iter().map(|g| g.playtime_minutes).sum::<u64>() / 60;
            let shared = if mine { 0 } else { games.iter().filter(|g| ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&g.app_id))).count() };
            let mut sub = t!("{n} games · {hours} hours on record", n = games.len(), hours = hours);
            if !mine && shared > 0 {
                sub = format!("{sub} · {}", t!("{n} in common with you", n = shared));
            }
            ui.label(w::text(sub, 13.5, t.text_dim));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                w::search(ui, t, &mut self.games_search, &t!("Search games"), 280.0);
                ui.add_space(8.0);
                w::segmented(ui, t, &mut self.games_sort, &[(GameSort::Recent, &t!("Recently played")), (GameSort::Playtime, &t!("Playtime")), (GameSort::Name, &t!("Name"))]);
            });
            ui.add_space(10.0);
            let q = self.games_search.trim().to_lowercase();
            let mut list: Vec<_> = games.iter().filter(|g| q.is_empty() || g.name.to_lowercase().contains(&q)).collect();
            match self.games_sort {
                GameSort::Recent => list.sort_by_key(|g| std::cmp::Reverse(g.last_played.unwrap_or(0))),
                GameSort::Playtime => list.sort_by_key(|g| std::cmp::Reverse(g.playtime_minutes)),
                GameSort::Name => list.sort_by(|a, b| model::cmp_ignore_case(&a.name, &b.name)),
            }
            if list.is_empty() {
                ui.label(w::text(t!("No games match your search."), 13.5, t.text_faint));
            }
            let row_h = 62.0;
            egui::ScrollArea::vertical().id_salt(("profile-games", id)).max_height(ui.ctx().content_rect().height() - 260.0).auto_shrink([false, true]).show_rows(ui, row_h, list.len(), |ui, range| {
                for g in &list[range] {
                    game_row(ui, t, ctx, g);
                }
            });
        });
    }
}

fn local_profile_games(ctx: &Ctx) -> Vec<model::PlayerGame> {
    crate::offline_ui::personal_games(ctx.state, ctx.local).iter().map(|game| model::PlayerGame {
        app_id: game.app_id, name: game.name.clone(), playtime_minutes: game.playtime_minutes.unwrap_or(0),
        playtime_2weeks: 0, last_played: game.last_played, icon: None,
    }).collect()
}

/// One game with playtime; opens it in your library if you own it, else the store.
fn game_row(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, g: &model::PlayerGame) {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 62.0), Sense::click());
    let hover = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.1);
    ui.painter().rect_filled(row, t.corner_small(), w::mix(Color32::TRANSPARENT, t.surface_hover, hover));
    let img = Rect::from_min_size(row.min + vec2(6.0, 8.0), vec2(98.0, 46.0));
    w::image_or_skeleton(ui, t, img, &art::header(g.app_id), t.corner_small());
    let owned = ctx.state.apps.as_ref().is_some_and(|a| a.contains_key(&g.app_id));
    let p = ui.painter();
    p.text(pos2(img.right() + 12.0, row.top() + 20.0), Align2::LEFT_CENTER, &g.name, w::font_semibold(14.0), t.text);
    let mut sub = t!("{time} on record", time = ui::playtime(g.playtime_minutes));
    if g.playtime_2weeks > 0 {
        sub = format!("{sub} · {}", t!("{time} past 2 weeks", time = ui::playtime(g.playtime_2weeks)));
    }
    if let Some(when) = g.last_played {
        sub = format!("{sub} · {}", t!("last played {when}", when = ui::ago(when)));
    }
    p.text(pos2(img.right() + 12.0, row.top() + 42.0), Align2::LEFT_CENTER, sub, w::font(12.0), t.text_dim);
    if owned {
        p.text(pos2(row.right() - 12.0, row.center().y), Align2::RIGHT_CENTER, format!("{}  {}", icons::CHECK, t!("In your library")), w::font_semibold(12.0), t.online);
    }
    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        if owned {
            ctx.navigate("library", Some(g.app_id.to_string()));
        } else {
            ctx.navigate("store", Some(format!("app:{}", g.app_id)));
        }
    }
}

/// Steam's profile grid, in CSS pixels (= points): the page column, the
/// gutters, the right column and the header's minimum height. The left
/// column is what's left: 976 − 3 × 12 − 288 = 652.
const PAGE_W: f32 = 976.0;
const GUTTER: f32 = 12.0;
const RIGHT_W: f32 = 288.0;
const HEADER_H: f32 = 230.0;
/// Space under the name and location before the summary (Steam's
/// `.profile_header_centered_persona { padding-bottom: 18px }`).
const PERSONA_PADDING_BOTTOM: f32 = 18.0;

/// The border behind a profile picture without a frame, in Steam's status
/// colors (dimmed, as its gradient border reads).
fn avatar_border(t: &Theme, p: &model::Persona) -> Color32 {
    crate::shell::status_color(t, p).gamma_multiply(0.55)
}

/// Frame-rate cap for animated avatars and avatar frames.
const AVATAR_FPS: f32 = 24.0;

pub(crate) fn profile_session_live(state: &client::State) -> bool {
    state.online() && crate::offline_ui::session_owner(state).is_some()
}

/// Adapt an existing persona for profile presentation, never call the presence
/// API or turn cached rich presence into an active game after disconnect.
pub(crate) fn project_profile_presence(state: &client::State, mut persona: model::Persona) -> model::Persona {
    use model::PersonaState::{Invisible, Offline};
    let owner = crate::offline_ui::session_owner(state);
    let live = profile_session_live(state);
    if owner.is_none() {
        // A nickname is the viewer's choice, unlike the public Steam name.
        persona.nickname = None;
    }
    if !live || (persona.state == Invisible && owner != Some(persona.steam_id)) {
        persona.state = Offline;
    }
    if matches!(persona.state, Offline | Invisible) {
        persona.game_app_id = None;
        persona.game_name = None;
        persona.rich_status = None;
        persona.lobby = None;
        persona.server = None;
        persona.connect = None;
        persona.broadcasting = false;
    }
    persona
}

pub(crate) fn profile_persona(state: &client::State, id: SteamId) -> model::Persona {
    let persona = state.persona(id);
    if id == 0 || persona.steam_id != id {
        return model::Persona { steam_id: id, ..Default::default() };
    }
    project_profile_presence(state, persona)
}

/// Cached transcripts and drafts remain reachable offline. Mirror the direct
/// recipient restrictions in client/session.rs without adding a friendship
/// requirement or changing the separate authenticated send check.
pub(crate) fn profile_can_open_chat(state: &client::State, id: SteamId) -> bool {
    crate::offline_ui::session_owner(state).is_some_and(|owner| {
        id != 0 && id != owner
            && !matches!(state.friends.get(&id), Some(Relationship::Blocked | Relationship::Ignored))
    })
}

/// Steam's summary (profilev2.css + InitProfileSummary): 13 px text on
/// 18 px lines; shown whole when it's at most 76 px tall, otherwise cut to
/// 57 px with "View more info".
const SUMMARY_TEXT: f32 = 13.0;
const SUMMARY_FITS: f32 = 76.0;
const SUMMARY_CLIPPED: f32 = 57.0;

/// The display name is public persona data, not the account login or a
/// free-floating, possibly earlier AccountInfo display string.
fn profile_public_name<'a>(state: &client::State, persona: &'a Persona, mine: bool) -> &'a str {
    let name = persona.name.trim();
    if name.is_empty() || (mine && name.eq_ignore_ascii_case(state.account.trim())) {
        t!("Unknown")
    } else {
        name
    }
}

struct ProfileHeaderLanes {
    avatar_size: f32,
    name_x: f32,
    name_width: f32,
    action_x: f32,
    action_width: f32,
    stacked: bool,
}

impl ProfileHeaderLanes {
    fn measure(width: f32, right_x: f32, right_width: f32) -> Self {
        let inline_name = right_x - GUTTER - 228.0;
        if inline_name >= 160.0 {
            Self { avatar_size: 166.0, name_x: 228.0, name_width: inline_name,
                action_x: right_x, action_width: right_width, stacked: false }
        } else {
            let avatar_size = (width * 0.25).min(100.0);
            let name_x = avatar_size + GUTTER * 3.0;
            Self { avatar_size, name_x, name_width: (width - name_x - GUTTER).max(0.0),
                action_x: GUTTER, action_width: (width - GUTTER * 2.0).max(0.0), stacked: true }
        }
    }
}

fn profile_summary_bounds(width: f32, height: f32) -> (f32, f32) {
    ((width - 48.0).clamp(1.0, 620.0), (height - 92.0).clamp(1.0, 480.0))
}

/// The profile summary, cut to Steam's height. When it runs longer,
/// "View more info" opens the whole of it in an "Info" dialog, like Steam.
fn summary(ui: &mut Ui, t: &Theme, ctx: &mut Ctx, id: SteamId, generation: u64, visit: u64, text: &str) {
    let open_id = egui::Id::unique(("aurora-profile-summary-open", id, generation, visit));
    let top = ui.cursor().min;
    let width = ui.available_width();
    // Steam's 76 px / 57 px on its fixed 18 px lines are 4 and 3 lines. Our
    // rows vary with the font and inline pictures, so lines are counted:
    // the text's own lines, or (when it wraps) last frame's height in rows.
    let height_id = egui::Id::unique(("aurora-profile-summary-height", id, generation, width.to_bits(), ui.ctx().pixels_per_point().to_bits()));
    let measured = ui.ctx().data(|d| d.get_temp::<f32>(height_id)).unwrap_or(0.0);
    let lines = ui::steam_text::line_count(&ui::steam_text::parse(text, ui::steam_text::Mode::Markup)).max(1);
    let row = ui.text_style_height(&egui::TextStyle::Body).max(SUMMARY_TEXT * 1.35) + 2.0;
    let rows = lines.max((measured / row).floor() as usize);
    let long = rows > (SUMMARY_FITS / 18.0) as usize;
    let per_line = if measured > 0.0 { measured / rows as f32 } else { row };
    let shown_max = if long { per_line * (SUMMARY_CLIPPED / 18.0).round() + 1.0 } else { f32::INFINITY };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(top, vec2(width, ui.available_height().max(1.0)))).layout(Layout::top_down(Align::Min)));
    child.set_clip_rect(child.clip_rect().intersect(Rect::from_min_size(top, vec2(width, shown_max))));
    let url = ui::steam_text::show(&mut child, t, text, ui::steam_text::Mode::Markup, SUMMARY_TEXT, t.text);
    let full = child.min_rect().height();
    ui.ctx().data_mut(|d| d.insert_temp(height_id, full));
    ui.allocate_rect(Rect::from_min_size(top, vec2(width, full.min(shown_max))), Sense::hover());
    showcases::follow(ctx, url);
    if !long {
        return;
    }
    ui.add_space(6.0);
    let r = ui.add(egui::Label::new(w::text(t!("View more info"), 13.0, t.text_dim)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        ui.ctx().data_mut(|d| d.insert_temp(open_id, true));
    }
    if !ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false) {
        return;
    }
    let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let mut follow = None;
    let screen = ui.ctx().content_rect();
    let (body_width, body_height) = profile_summary_bounds(screen.width(), screen.height());
    let modal = w::modal(ui.ctx(), open_id.with("modal")).show(ui.ctx(), |ui| {
        ui.set_width(body_width);
        ui.horizontal(|ui| {
            ui.label(w::text_bold(t!("Info"), 20.0, t.text));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::icon_button(ui, t, icons::X, t!("Close"), false, 0).clicked() {
                    close = true;
                }
            });
        });
        ui.add_space(10.0);
        egui::ScrollArea::vertical().max_height(body_height).auto_shrink([false, true]).show(ui, |ui| {
            follow = ui::steam_text::show(ui, t, text, ui::steam_text::Mode::Markup, 15.0, t.text);
        });
    });
    if modal.should_close() {
        close = true;
    }
    if follow.is_some() {
        close = true;
        showcases::follow(ctx, follow);
    }
    if close {
        ui.ctx().data_mut(|d| d.remove::<bool>(open_id));
    }
}

/// The layout and Steam theme used while drawing the profile.
#[derive(Clone, Copy, Default)]
enum ProfileStyle {
    #[default]
    Classic,
    Steam(Option<themes::SteamTheme>),
}

fn profile_style_id() -> egui::Id {
    egui::Id::unique("aurora-profile-style")
}

fn profile_style(ui: &Ui) -> ProfileStyle {
    ui.ctx().data(|d| d.get_temp(profile_style_id()).unwrap_or_default())
}

/// The shown profile's Steam theme, if it has one.
pub(super) fn profile_theme(ui: &Ui) -> Option<themes::SteamTheme> {
    match profile_style(ui) {
        ProfileStyle::Classic => None,
        ProfileStyle::Steam(theme) => theme,
    }
}

/// A section title: on a themed profile, on Steam's showcase header bar.
pub(super) fn section_title(ui: &mut Ui, t: &Theme, title: &str) {
    section_title_impl(ui, t, title, false);
}

/// Showcase titles can be user-provided; only their header text is bounded.
fn showcase_section_title(ui: &mut Ui, t: &Theme, title: &str) {
    section_title_impl(ui, t, title, true);
}

fn section_title_impl(ui: &mut Ui, t: &Theme, title: &str, bounded: bool) {
    match profile_theme(ui) {
        Some(theme) => {
            // Steam's bar runs edge to edge across the panel's top, over its
            // padding; it's always the panel's first item.
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
            let bar = Rect::from_min_max(pos2(r.left() - PANEL_PAD, r.top() - PANEL_PAD), pos2(r.right() + PANEL_PAD, r.bottom()));
            w::gradient(ui.painter(), bar, theme.showcase_header_left, theme.showcase_header, true);
            if bounded {
                paint_bounded_showcase_title(ui.painter(), bar, title);
            } else {
                ui.painter().text(pos2(bar.left() + 10.0, bar.center().y), Align2::LEFT_CENTER, title, w::font(16.0), Color32::WHITE);
            }
            ui.add_space(PANEL_PAD);
        }
        None => {
            ui.label(w::text_bold(title, 17.0, t.text));
        }
    }
}

fn paint_bounded_showcase_title(painter: &egui::Painter, bar: Rect, title: &str) {
    let text_rect = bar.shrink2(vec2(10.0, 0.0));
    if text_rect.width() <= 0.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(title.to_owned(), w::font(16.0), Color32::WHITE);
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width());
    let painter = painter.with_clip_rect(text_rect);
    let galley = painter.layout_job(job);
    painter.galley(
        pos2(text_rect.left(), bar.center().y - galley.size().y * 0.5),
        galley,
        Color32::WHITE,
    );
}

/// Translucent panel so the profile background shows through.
pub(super) fn panel(ui: &mut Ui, t: &Theme, add: impl FnOnce(&mut Ui)) {
    // A themed profile's panels take its background color (a game profile
    // may make them see-through, as Steam does).
    // Steam's panels: square, 10 px padding, 12 px apart.
    let style = profile_style(ui);
    let (fill, stroke, radius) = match style {
        ProfileStyle::Steam(Some(theme)) => (theme.panel_fill(), Stroke::NONE, CornerRadius::ZERO),
        _ => (t.chrome.gamma_multiply(0.85), Stroke::new(1.0, t.border), t.corner()),
    };
    let padding = match style {
        ProfileStyle::Classic => 18,
        ProfileStyle::Steam(_) => PANEL_PAD as i8,
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(radius)
        .inner_margin(Margin::same(padding))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// Padding inside profile panels, as on Steam.
const PANEL_PAD: f32 = 10.0;

/// Steam-style level circle; color steps every 10 levels.
fn level_badge(ui: &mut Ui, t: &Theme, level: u32) {
    let colors = [0x9B9B9B, 0xC02942, 0xD95B43, 0xFECC23, 0x467A3C, 0x4E8DDB, 0x7652C9, 0xC252C9, 0x542437, 0x997C52];
    let c = colors[(level as usize / 10) % colors.len()];
    let color = Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let (r, _) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::hover());
    ui.painter().circle_stroke(r.center(), 16.0, Stroke::new(2.5, color));
    ui.painter().text(r.center(), Align2::CENTER_CENTER, level.to_string(), w::font_bold(13.5), t.text);
}

/// The game and foil flag of a badge crafted from a card collection.
pub(crate) fn card_set_of(url: &str) -> Option<(model::AppId, bool)> {
    let rest = url.split("/gamecards/").nth(1)?;
    let app = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    Some((app, rest.contains("border=1")))
}

/// A badge from a card collection opens that collection here; others
/// open their page on Steam.
fn open_badge(ctx: &mut Ctx, id: SteamId, badge: &model::Badge) {
    match card_set_of(&badge.url) {
        Some((app, foil)) => ctx.navigate("profile", Some(format!("{id}/cards/{app}{}", if foil { "/foil" } else { "" }))),
        None if !badge.url.is_empty() => {
            crate::links::open_http(&badge.url);
        }
        None => {}
    }
}

/// A badge picture with its name and details on hover; true when clicked.
fn badge_icon(ui: &mut Ui, t: &Theme, badge: &model::Badge, size: f32) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    match &badge.icon {
        Some(u) => {
            if !w::paint_contain(ui, r, u, Align2::CENTER_CENTER) {
                w::skeleton(ui, t, r, CornerRadius::same(6));
            }
        }
        None => w::placeholder(ui, t, r, "", CornerRadius::same(6)),
    }
    let tip = [badge.title.as_str(), badge.detail.as_str(), badge.unlocked.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    #[test]
    fn denied_profile_content_does_not_trust_cached_success_or_old_friend_status() {
        use super::{ProfileContentAccess::*, profile_content_access};
        use model::Visibility;
        assert_eq!(profile_content_access(Some(7), 9, true, Visibility::Public, false), Open);
        assert_eq!(profile_content_access(Some(7), 9, true, Visibility::FriendsOnly, true), Open);
        assert_eq!(profile_content_access(Some(7), 9, true, Visibility::FriendsOnly, false), FriendsOnly);
        assert_eq!(profile_content_access(Some(7), 9, true, Visibility::Private, true), Private);
        assert_eq!(profile_content_access(Some(7), 9, true, Visibility::Unknown, true), Unconfirmed);
        assert_eq!(profile_content_access(Some(7), 9, false, Visibility::FriendsOnly, true), Offline);
        assert_eq!(profile_content_access(None, 9, true, Visibility::Public, true), Offline);
        assert_eq!(profile_content_access(Some(7), 7, false, Visibility::Private, false), Open);
        assert_eq!(profile_content_access(None, 0, false, Visibility::Unknown, false), Offline);
    }

    #[test]
    fn profile_sidebar_return_cannot_retarget_a_different_row_or_scope() {
        use super::{Profile, ProfileContentAccess, ProfileListReturn, ProfileSurface, Section};
        let mut profile = Profile::default();
        let scope = ProfileSurface { viewer: Some(7), epoch: 1, subject: 9,
            access: ProfileContentAccess::Open, remote_ready: true, steam_layout: true };
        assert!(profile.bind_surface(scope));
        let row = egui::Id::new("games");
        let saved = ProfileListReturn { generation: profile.surface_generation,
            destination: Section::Games, source: row };
        profile.list_return = Some(saved);
        assert!(!profile.bind_surface(scope));
        assert!(saved.matches(profile.surface_generation, Section::Games, row));
        assert!(!saved.matches(profile.surface_generation, Section::Reviews, row));
        assert!(!saved.matches(profile.surface_generation, Section::Games, egui::Id::new("other games")));
        assert!(profile.bind_surface(ProfileSurface { access: ProfileContentAccess::Private, ..scope }));
        assert!(profile.list_return.is_none());
        assert!(!saved.matches(profile.surface_generation, Section::Games, row));
        assert!(profile.bind_surface(ProfileSurface { subject: 10, ..scope }));
        assert!(profile.bind_surface(ProfileSurface { subject: 10, epoch: 2, ..scope }));
        assert!(profile.bind_surface(ProfileSurface { viewer: Some(8), subject: 10, epoch: 2, ..scope }));
    }

    #[test]
    fn w53_m28v_profile_subroutes_keep_offline_games_but_gate_remote_cards() {
        use super::{ProfileContentAccess::*, Section};
        let mut profile = Profile::default();
        profile.on_navigate("profile", Some("10/badges"));
        assert_eq!(profile.section, Section::Badges);
        assert_eq!(profile.access_for_section(Open, false, false), Offline);
        assert_eq!(profile.access_for_section(FriendsOnly, true, true), FriendsOnly);
        profile.on_navigate("profile", Some("10/cards/42/foil"));
        assert_eq!(profile.section, Section::Cards);
        assert_eq!(profile.access_for_section(Open, false, false), Offline);
        assert_eq!(profile.access_for_section(Open, true, false), Unconfirmed);
        assert_eq!(profile.access_for_section(Open, true, true), Open);
        assert_eq!(profile.access_for_section(Private, true, true), Private);
        assert_eq!(profile.access_for_section(FriendsOnly, true, true), FriendsOnly);
        assert_eq!(profile.access_for_section(Unconfirmed, true, true), Unconfirmed);
        profile.on_navigate("profile", Some("10/games"));
        assert_eq!(profile.section, Section::Games);
        assert_eq!(profile.access_for_section(Open, false, false), Open);
        assert_eq!(profile.access_for_section(Offline, false, false), Offline);
        assert_eq!(profile.access_for_section(FriendsOnly, true, true), FriendsOnly);
        profile.on_navigate("profile", Some("20/reviews"));
        assert_eq!(profile.section, Section::Reviews);
        assert_eq!(profile.access_for_section(Open, false, false), Offline);
        assert_eq!(profile.access_for_section(Private, true, true), Private);
    }

    #[test]
    fn w53_m28v_profile_header_lanes_do_not_intersect_at_zoom() {
        use super::{GUTTER, PAGE_W, ProfileHeaderLanes, RIGHT_W};
        for width in [100.0_f32, 250.0, 430.0, 550.0, 700.0, PAGE_W] {
            let right_width = RIGHT_W.min(width * 0.32);
            let right_x = GUTTER * 2.0 + (width - right_width - GUTTER * 3.0).max(200.0);
            let lanes = ProfileHeaderLanes::measure(width, right_x, right_width);
            assert!(lanes.name_width > 0.0);
            assert!(lanes.name_x + lanes.name_width <= width);
            assert!(lanes.action_x + lanes.action_width <= width);
            if lanes.stacked {
                assert!(24.0 + lanes.avatar_size <= lanes.name_x);
            } else {
                assert!(lanes.name_x + lanes.name_width < lanes.action_x);
            }
        }
    }

    #[test]
    fn w53_m28v_profile_name_does_not_show_an_old_account_info_string() {
        use super::profile_public_name;
        use i18n::t;
        use model::Persona;
        let mut state = client::State::default();
        state.account = "current-login".into();
        state.persona_name = "previous viewer".into();
        let mut persona = Persona::default();
        assert_eq!(profile_public_name(&state, &persona, true), t!("Unknown"));
        persona.name = "CURRENT-LOGIN".into();
        assert_eq!(profile_public_name(&state, &persona, true), t!("Unknown"));
        persona.name = "current public name".into();
        persona.nickname = Some("private alias".into());
        assert_eq!(profile_public_name(&state, &persona, true), "current public name");
    }

    #[test]
    fn long_summary_body_is_bounded_on_short_and_narrow_surfaces() {
        use super::profile_summary_bounds;
        assert_eq!(profile_summary_bounds(320.0, 240.0), (272.0, 148.0));
        assert_eq!(profile_summary_bounds(1440.0, 960.0), (620.0, 480.0));
        assert_eq!(profile_summary_bounds(10.0, 20.0), (1.0, 1.0));
    }
    use super::{Profile, profile_can_open_chat, profile_persona, project_profile_presence};
    use extensions::Extension;
    use model::Relationship;

    #[test]
    fn w52_profile_presence_retires_cached_game_without_losing_current_avatar() {
        use model::PersonaState::{Invisible, Offline, Online};
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 11, account: "fixture".into() });
        state.link = client::Link::Online;
        let fixture = model::Persona {
            steam_id: 22, state: Online, avatar_hash: Some("fixture-avatar".into()),
            nickname: Some("fixture nickname".into()), game_app_id: Some(42),
            game_name: Some("fixture game".into()), connect: Some("fixture stale link".into()),
            rich_status: Some("fixture stale detail".into()), ..Default::default()
        };
        state.personas.insert(22, fixture.clone());
        assert!(profile_persona(&state, 22).in_game());
        for presence in [Offline, Invisible] {
            state.personas.get_mut(&22).unwrap().state = presence;
            let hidden = profile_persona(&state, 22);
            assert_eq!(hidden.state, Offline);
            assert_eq!(hidden.avatar_hash, fixture.avatar_hash);
            assert!(!hidden.in_game() && hidden.rich_status.is_none() && hidden.connect.is_none());
        }
        let mine = project_profile_presence(&state, model::Persona { steam_id: 11, state: Invisible, ..fixture.clone() });
        assert_eq!(mine.state, Invisible);
        assert!(!mine.in_game());
        state.personas.insert(22, fixture);
        state.link = client::Link::Offline;
        let offline = profile_persona(&state, 22);
        assert_eq!(offline.state, Offline);
        assert!(!offline.in_game());
        assert!(offline.avatar_hash.is_some());
        state.apply(&client::Event::LoggedOut { reason: "fixture".into() });
        assert!(profile_persona(&state, 22).avatar_hash.is_none());
        state.apply(&client::Event::LoggedIn { steam_id: 33, account: "other fixture".into() });
        assert!(profile_persona(&state, 22).nickname.is_none());
    }

    #[test]
    fn w52_profile_alias_confirmation_does_not_cross_routes_or_reconnect() {
        let mut profile = Profile::default();
        profile.confirm_clear_aliases = true;
        profile.aliases_requested.insert(22);
        let first = profile.alias_menu_epoch;
        profile.on_navigate("profile", Some("22"));
        assert!(!profile.confirm_clear_aliases);
        assert!(profile.aliases_requested.is_empty());
        assert_ne!(first, profile.alias_menu_epoch);
        profile.confirm_clear_aliases = true;
        let second = profile.alias_menu_epoch;
        profile.retire_alias_menu();
        assert!(!profile.confirm_clear_aliases);
        assert_ne!(second, profile.alias_menu_epoch);
    }

    #[test]
    fn w52_profile_message_route_requires_current_viewer_and_admitted_recipient() {
        let mut state = client::State::default();
        state.friends.insert(22, Relationship::Friend);
        assert!(!profile_can_open_chat(&state, 22));
        state.apply(&client::Event::LoggedIn { steam_id: 11, account: "fixture".into() });
        state.friends.insert(22, Relationship::Friend);
        state.link = client::Link::Offline;
        assert!(profile_can_open_chat(&state, 22), "cached friend transcript remains reachable");
        assert!(!profile_can_open_chat(&state, 0));
        assert!(!profile_can_open_chat(&state, 11));
        state.friends.remove(&22);
        assert!(profile_can_open_chat(&state, 22), "no added friendship requirement");
        for restricted in [Relationship::Blocked, Relationship::Ignored] {
            state.friends.insert(22, restricted);
            assert!(!profile_can_open_chat(&state, 22));
        }
        state.apply(&client::Event::LoggedOut { reason: "fixture".into() });
        assert!(!profile_can_open_chat(&state, 22));
    }

    struct CollectionReadFixture {
        profile: Profile,
        state: client::State,
        local: local::LocalState,
        theme: ui::Theme,
        client: client::Client,
        registry: extensions::Registry,
        actions: Vec<extensions::Action>,
        rx: tokio::sync::mpsc::UnboundedReceiver<client::Command>,
    }

    impl CollectionReadFixture {
        fn new() -> Self {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut fixture = Self {
                profile: Profile::default(),
                state: client::State::default(),
                local: local::LocalState::default(),
                theme: ui::Theme::default(),
                client: client::Client::from_sender(tx),
                registry: extensions::Registry::default(),
                actions: Vec::new(),
                rx,
            };
            fixture.login(11, 17);
            fixture
        }

        fn step(&mut self, update: impl FnOnce(&mut Profile, &mut extensions::Ctx<'_>)) {
            let mut ctx = extensions::Ctx::new(&self.state, &self.local, &self.theme, 1.0,
                &self.client, &mut self.registry, &mut self.actions);
            update(&mut self.profile, &mut ctx);
        }

        fn event(&mut self, event: client::Event) {
            self.state.apply(&event);
            self.step(|profile, ctx| profile.on_event(&event, ctx));
        }

        fn login(&mut self, owner: model::SteamId, epoch: u64) {
            self.event(client::Event::LoggedIn { steam_id: owner, account: "fixture".into() });
            self.event(client::Event::LaunchEpoch { owner, epoch });
            self.event(client::Event::Link(client::Link::Online));
        }
    }

    #[test]
    fn m55r_builtin_comments_same_profile_revisit_does_not_reuse_read() {
        use client::{Command, Event, social::comment_pagination};
        let mut f = CollectionReadFixture::new();
        f.step(|p, c| p.read_comments(c, 22, 0));
        let Ok(Command::LoadCommentsForVisit { read: first }) = f.rx.try_recv()
            else { panic!("first profile comment request") };
        f.event(Event::CommentPageStarted { read: first });
        f.event(Event::CommentPageFinished {
            read: first, result: Ok(model::Comments { total: 13, items: vec![] }),
        });
        f.step(|p, c| {
            let Some(Ok(page)) = p.visible_comments(c.state, 22) else { panic!("first result") };
            p.read_comments(c, 22, comment_pagination(first.start, page.total).older.unwrap());
        });
        let Ok(Command::LoadCommentsForVisit { read: older }) = f.rx.try_recv()
            else { panic!("older profile comment request") };
        assert_eq!(older.start, model::COMMENTS_PER_PAGE);
        f.event(Event::CommentPageStarted { read: older });
        f.event(Event::CommentPageFinished { read: first, result: Err("old page".into()) });
        f.step(|p, c| assert!(p.visible_comments(c.state, 22).is_none()));
        f.event(Event::CommentPageFinished {
            read: older, result: Ok(model::Comments { total: 13, items: vec![] }),
        });

        f.profile.on_navigate("profile", Some("22"));
        f.step(|p, c| {
            assert!(p.visible_comments(c.state, 22).is_none());
            p.read_comments(c, 22, 0);
        });
        let Ok(Command::LoadCommentsForVisit { read: revisited }) = f.rx.try_recv()
            else { panic!("new visit request") };
        assert_ne!(revisited, first);
        assert!(revisited.matches(f.state.comment_page_scope(), 22) && revisited.start == 0);
        f.event(Event::CommentPageStarted { read: revisited });
        f.event(Event::CommentPageFinished {
            read: revisited, result: Ok(model::Comments { total: 1, items: vec![] }),
        });
        f.step(|p, c| assert!(matches!(p.visible_comments(c.state, 22), Some(Ok(page)) if page.total == 1)));
    }

    #[test]
    fn w53_m29c_badges_retry_does_not_wait_for_comments_or_autoretry_private() {
        use client::{Command, Event, Link};
        let mut f = CollectionReadFixture::new();
        f.step(|p, c| {
            p.request_social(c, 22);
            p.request_social(c, 22);
        });
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadBadges { steam_id: 22 })));
        let Ok(Command::LoadCommentsForVisit { read }) = f.rx.try_recv() else { panic!("initial comment read") };
        assert!(read.start == 0 && read.matches(f.state.comment_page_scope(), 22));
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadReviews { steam_id: 22, page: 1 })));
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadGroups { steam_id: 22 })));
        assert!(f.rx.try_recv().is_err());

        f.event(Event::Badges { steam_id: 22, result: Err("synthetic timeout".into()) });
        assert_eq!(f.profile.comment_read, Some(read), "badge result is not a comment result");
        f.step(|p, c| p.request_social(c, 22));
        assert!(f.rx.try_recv().is_err(), "no request from another paint");
        f.step(|p, c| {
            p.request_badges(c, 22, true);
            p.request_badges(c, 22, true);
        });
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadBadges { steam_id: 22 })));
        assert!(f.rx.try_recv().is_err(), "exactly one retry");

        f.event(Event::Badges { steam_id: 22, result: Err("private".into()) });
        f.step(|p, c| {
            p.request_badges(c, 22, false);
            p.request_badges(c, 22, true);
        });
        assert!(f.rx.try_recv().is_err(), "a private receipt enables no retry");

        f.event(Event::Link(Link::Offline));
        assert!(f.profile.badges_requested.is_empty());
        assert!(f.profile.comments_requested.is_empty());
        assert!(f.profile.comment_read.is_none());
        f.step(|p, c| p.request_badges(c, 22, true));
        assert!(f.rx.try_recv().is_err());
        f.login(33, 18);
        f.step(|p, c| p.request_badges(c, 22, false));
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadBadges { steam_id: 22 })));
        assert!(f.rx.try_recv().is_err());
    }

    #[test]
    fn w53_m29c_card_collection_retry_requires_exact_live_receipt() {
        use client::{Command, Event, Link};
        let mut f = CollectionReadFixture::new();
        let normal = (11, 17, 22, 42, false);
        let foil = (11, 17, 22, 42, true);
        let reply = |viewer, login_epoch, foil, result| Event::CardSetSnapshot {
            viewer, login_epoch, steam_id: 22, app_id: 42, foil, result,
        };

        f.step(|p, c| {
            p.request_card_collection(c, normal, false);
            p.request_card_collection(c, foil, false);
            p.request_card_collection(c, normal, false);
        });
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadCardSet { steam_id: 22, app_id: 42, foil: false })));
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadCardSet { steam_id: 22, app_id: 42, foil: true })));
        assert!(f.rx.try_recv().is_err());
        f.event(reply(11, 16, false, Err("stale predecessor".into())));
        assert!(f.profile.cards_requested.contains(&normal));
        f.event(reply(11, 17, true, Err("private".into())));
        assert!(!f.profile.cards_requested.contains(&foil));
        assert!(f.profile.cards_requested.contains(&normal));
        f.step(|p, c| p.request_card_collection(c, foil, true));
        assert!(f.rx.try_recv().is_err());

        f.event(reply(11, 17, false, Err("synthetic timeout".into())));
        assert!(!f.profile.cards_requested.contains(&normal));
        f.step(|p, c| p.request_card_collection(c, normal, false));
        assert!(f.rx.try_recv().is_err(), "failure does not trigger a render-loop retry");
        f.step(|p, c| {
            p.request_card_collection(c, normal, true);
            p.request_card_collection(c, normal, true);
        });
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadCardSet { app_id: 42, foil: false, .. })));
        assert!(f.rx.try_recv().is_err());

        f.event(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 0 }));
        assert!(f.profile.cards_requested.is_empty());
        f.event(Event::Link(Link::Online));
        f.step(|p, c| p.request_card_collection(c, normal, false));
        assert!(f.rx.try_recv().is_err(), "Online alone cannot restore an old card epoch");
        f.login(11, 18);
        let fresh = (11, 18, 22, 42, false);
        f.step(|p, c| p.request_card_collection(c, fresh, false));
        assert!(matches!(f.rx.try_recv(), Ok(Command::LoadCardSet { steam_id: 22, app_id: 42, foil: false })));
        f.event(reply(11, 17, false, Err("late predecessor".into())));
        assert!(f.profile.cards_requested.contains(&fresh));
        f.event(reply(11, 18, false, Ok(model::CardSet::default())));
        assert!(!f.profile.cards_requested.contains(&fresh));
        f.step(|p, c| p.request_card_collection(c, fresh, true));
        assert!(f.rx.try_recv().is_err(), "success is not retried");
    }

    #[test]
    fn w52_profile_sidebar_real_readout_recovers_offline_failure_and_cache_eviction() {
        use super::sidebar::ProfilePageReadout;
        let mut profile = Profile::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 11, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 11, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Offline));
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Offline));
            assert!(rx.try_recv().is_err());
        }
        state.apply(&client::Event::Link(client::Link::Online));
        // Even a populated but unattributed raw page is not a language receipt.
        state.profile_pages.insert(22, Ok(model::ProfilePage::default()));
        let first;
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Waiting));
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Waiting));
            first = match rx.try_recv() {
                Ok(client::Command::LoadProfilePage { steam_id:22, read, .. }) => read,
                other => panic!("expected page read: {other:?}"),
            };
            assert!(rx.try_recv().is_err());
        }
        state.apply(&client::Event::ProfilePageReadStarted { read:first });
        let event = client::Event::ProfilePageReadFinished { read:first, result:Err("fixture error".into()) };
        state.apply(&event);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            profile.on_event(&event, &mut ctx);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Failed(e) if e == "fixture error"));
            assert!(rx.try_recv().is_err(), "no repeat after a current failure");
        }
        state.profile_pages.clear();
        let second;
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Waiting));
            second = match rx.try_recv() {
                Ok(client::Command::LoadProfilePage { steam_id:22, read, .. }) => read,
                other => panic!("expected page retry: {other:?}"),
            };
            assert!(rx.try_recv().is_err());
        }
        state.apply(&client::Event::ProfilePageReadStarted { read:second });
        let event = client::Event::ProfilePageReadFinished { read:second, result:Ok(model::ProfilePage::default()) };
        state.apply(&event);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            profile.on_event(&event, &mut ctx);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Ready(_)));
        }
        let offline = client::Event::Link(client::Link::Offline);
        state.apply(&offline);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            profile.on_event(&offline, &mut ctx);
            assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Offline));
            assert!(rx.try_recv().is_err());
        }
        state.apply(&client::Event::Link(client::Link::Online));
        let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
        assert!(matches!(profile.page_data(&mut ctx, 22), ProfilePageReadout::Waiting));
        assert!(matches!(rx.try_recv(), Ok(client::Command::LoadProfilePage { steam_id:22, .. })));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn only_steam_layout_requests_steam_profile_page_and_showcases() {
        let flags = super::super::settings::SharedFlags::default();
        let mut profile = super::Profile::new(flags.clone());
        let egui = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&egui);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let me = 76561198000000000;
        let other = 76561198000000001;
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: me, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: me, epoch: 1 });
        state.apply(&client::Event::Link(client::Link::Online));
        let local = local::LocalState::default();
        let theme = ui::Theme::default();
        let mut registry = extensions::Registry::default();
        let mut actions = Vec::new();

        // Before a live Event::Profile confirms the current authenticated
        // transport, Steam layout requests only LoadProfile and withholds
        // remote companion reads (LoadProfilePage / LoadShowcases).
        flags.lock().unwrap().steam_profile_ui = true;
        profile.on_navigate("profile", None);
        {
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let mut output = egui.run_ui(egui::RawInput::default(), |ui| profile.page("profile", ui, &mut ctx));
            textures.finish(&mut output);
        }
        let mut loaded_profile = false;
        let mut page = false;
        let mut showcases = false;
        while let Ok(command) = rx.try_recv() {
            match command {
                client::Command::LoadProfile { steam_id } if steam_id == me => loaded_profile = true,
                client::Command::LoadProfilePage { .. } => page = true,
                client::Command::LoadShowcases { .. } => showcases = true,
                _ => {}
            }
        }
        assert!(loaded_profile);
        assert_eq!((page, showcases), (false, false));

        // Once live profiles arrive on the current transport, only the Steam
        // layout requests LoadProfilePage and LoadShowcases (for own and other
        // public profiles), while the classic layout requests neither.
        for steam_id in [me, other] {
            let event = client::Event::Profile(model::ProfileInfo {
                steam_id,
                visibility: model::Visibility::Public,
                ..Default::default()
            });
            state.apply(&event);
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            profile.on_event(&event, &mut ctx);
        }

        for (steam_style, profile_arg, expected_id) in [
            (false, None, me),
            (true, None, me),
            (false, Some("76561198000000001"), other),
            (true, Some("76561198000000001"), other),
        ] {
            flags.lock().unwrap().steam_profile_ui = steam_style;
            profile.on_navigate("profile", profile_arg);
            let mut ctx = extensions::Ctx::new(&state, &local, &theme, 1.0, &client, &mut registry, &mut actions);
            let mut output = egui.run_ui(egui::RawInput::default(), |ui| profile.page("profile", ui, &mut ctx));
            textures.finish(&mut output);
            let mut page = false;
            let mut showcases = false;
            while let Ok(command) = rx.try_recv() {
                match command {
                    client::Command::LoadProfilePage { steam_id, .. } => {
                        assert_eq!(steam_id, expected_id);
                        page = true;
                    }
                    client::Command::LoadShowcases { steam_id, .. } => {
                        assert_eq!(steam_id, expected_id);
                        showcases = true;
                    }
                    _ => {}
                }
            }
            assert_eq!((page, showcases), (steam_style, steam_style));
        }
    }

    #[test]
    fn badges_from_card_collections() {
        assert_eq!(super::card_set_of("https://steamcommunity.com/id/x/gamecards/570/"), Some((570, false)));
        assert_eq!(super::card_set_of("https://steamcommunity.com/profiles/1/gamecards/20920/?border=1"), Some((20920, true)));
        assert_eq!(super::card_set_of("https://steamcommunity.com/id/x/badges/13"), None);
    }

    #[test]
    fn w53_m31p_profile_reviews_offline_and_reconnect_clears_request_slot_and_gates_social_load() {
        use super::Section;
        use client::{Command, Event, Link};
        let mut f = CollectionReadFixture::new();
        f.step(|p, c| p.request_social(c, 22));
        let mut saw_reviews = false;
        while let Ok(cmd) = f.rx.try_recv() {
            if matches!(cmd, Command::LoadReviews { steam_id: 22, page: 1 }) {
                saw_reviews = true;
            }
        }
        assert!(saw_reviews);
        assert!(f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));

        f.profile.lists_requested.insert((22, Section::Reviews, 2));
        f.event(Event::Link(Link::Offline));
        assert!(!f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));
        assert!(!f.profile.lists_requested.contains(&(22, Section::Reviews, 2)));

        f.step(|p, c| p.request_social(c, 22));
        assert!(f.rx.try_recv().is_err(), "offline must not request reviews");
        assert!(!f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));

        f.event(Event::Link(Link::Online));
        f.step(|p, c| p.request_social(c, 22));
        let mut reloaded_reviews = false;
        while let Ok(cmd) = f.rx.try_recv() {
            if matches!(cmd, Command::LoadReviews { steam_id: 22, page: 1 }) {
                reloaded_reviews = true;
            }
        }
        assert!(reloaded_reviews, "coming back online must re-request reviews");
        assert!(f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));

        f.event(Event::Link(Link::Reconnecting { attempt: 1, retry_in: 5 }));
        assert!(!f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));

        f.event(Event::LoggedOut { reason: "fixture".into() });
        f.state.link = Link::Online;
        f.step(|p, c| p.request_social(c, 22));
        let mut sent_without_session = false;
        while let Ok(cmd) = f.rx.try_recv() {
            if matches!(cmd, Command::LoadReviews { .. }) {
                sent_without_session = true;
            }
        }
        assert!(!sent_without_session, "LoadReviews requires a live profile session");
        assert!(!f.profile.lists_requested.contains(&(22, Section::Reviews, 1)));
    }

    #[test]
    fn navigates_to_edit_and_own_sections() {
        let mut p = super::Profile::default();
        p.on_navigate("profile", Some("id:fixture/games"));
        assert!(p.vanity.is_some());
        p.on_navigate("profile", Some("edit"));
        assert!(p.vanity.is_none());
        assert!(p.viewing.is_none() && p.section == super::Section::Edit && p.edit.section == super::edit::Section::General);
        p.on_navigate("profile", Some("edit/privacy"));
        assert!(p.viewing.is_none() && p.section == super::Section::Edit && p.edit.section == super::edit::Section::Privacy);
        p.on_navigate("profile", Some("edit/theme"));
        assert!(p.viewing.is_none() && p.section == super::Section::Edit && p.edit.section == super::edit::Section::Theme);
        p.on_navigate("profile", Some("badges"));
        assert!(p.viewing.is_none() && p.section == super::Section::Badges);
        p.on_navigate("profile", Some("76561197960265729/games"));
        assert!(p.viewing == Some(76561197960265729) && p.section == super::Section::Games);
        p.on_navigate("profile", None);
        assert!(p.viewing.is_none() && p.section == super::Section::Profile);
    }
}
