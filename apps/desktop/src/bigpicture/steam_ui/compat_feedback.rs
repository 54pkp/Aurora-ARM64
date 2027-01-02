//! Detail and Properties compatibility feedback. The client owns the RPC, scoped
//! receipt and one-use review proof. No cached eligibility or inferred vote.
use client::compatibility_feedback::{Choice, Error, Event, Opinion, Reason, Reasons, Review, State, View};
use egui::{pos2, vec2, Color32, Id, Rect, Ui};
use model::{AppId, SteamId};
use i18n::t;
use super::super::{BigPicture, Frame, Page, focus::Place};
use super::super::steam_skin::SpPalette;
use super::detail::DetailTab;
use super::game_menus::GamePropertiesTab;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    owner: SteamId,
    login: u64,
    launch: u64,
    app: AppId,
    visit: u64,
    viewport: egui::ViewportId,
}
impl Scope {
    fn owns_client(self, state: &client::State) -> bool {
        state.online() && state.launch_epoch == self.launch
            && crate::offline_ui::session_owner(state) == Some(self.owner)
    }
    fn current(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, id: AppId) -> Option<Self> {
        if bp.steam_detail_tab != DetailTab::Activity || !app.state.online()
            || !uncovered(bp) || app.overlay.is_visible()
            || app.launch_popup.is_some() || !super::super::handoff::focused(ctx) { return None; }
        Self::detail(bp, app, ctx, id)
    }
    fn detail(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, id: AppId) -> Option<Self> {
        let state = &app.state;
        let owner = crate::offline_ui::session_owner(state)?;
        let login = app.qam_identity_epochs().0;
        (id != 0 && owner != 0 && login != 0 && state.launch_epoch != 0
            && !app.demo && !app.exiting && state.account != "demo"
            && bp.active && bp.is_steam_skin() && !bp.in_game()
            && bp.page() == Page::Game(id))
            .then_some(Self { owner, login, launch: state.launch_epoch, app: id,
                visit: bp.page_focus_epoch, viewport: ctx.viewport_id() })
    }
}
impl Scope {
    fn properties(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, id: AppId) -> Option<Self> {
        let state = &app.state;
        let owner = crate::offline_ui::session_owner(state)?;
        let login = app.qam_identity_epochs().0;
        let game = state.apps.as_ref().and_then(|apps| apps.get(&id));
        (id != 0 && !model::art::is_shortcut_app_id(id) && owner != 0 && login != 0
            && state.launch_epoch != 0 && !app.demo && !app.exiting && bp.active
            && bp.is_steam_skin() && !bp.in_game() && bp.page() == Page::GameManage(id)
            && game.is_some_and(|game| game.app_id == id && game.kind.eq_ignore_ascii_case("game")))
            .then_some(Self { owner, login, launch: state.launch_epoch, app: id,
                visit: bp.page_focus_epoch, viewport: ctx.viewport_id() })
    }
}
fn properties_uncovered(bp: &BigPicture) -> bool {
    uncovered(bp) && bp.manage.launch.is_none() && !bp.manage.confirm_uninstall
        && bp.manage.cleanup_plan.is_none() && bp.manage.beta_preview.is_none() && bp.manage.dlc_plan.is_none()
}
fn properties_visible(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, scope: Scope) -> bool {
    Scope::properties(bp, app, ctx, scope.app) == Some(scope)
        && properties_uncovered(bp) && !app.overlay.is_visible() && app.launch_popup.is_none()
        && super::super::handoff::focused(ctx)
}
fn properties_live(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, scope: Scope) -> bool {
    app.state.online() && properties_visible(bp, app, ctx, scope)
}
fn uncovered(bp: &BigPicture) -> bool {
    bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && bp.shortcut_picker.is_none()
        && !bp.guide_chord_sheet && !bp.osk_open() && !bp.launch_dialog
        && !bp.launch_modal_owns_input() && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
}

/// Detail and a later Properties host may project the service response
/// differently: eligibility is not the request-to-prompt or the recorded vote.
pub(super) fn detail_offer(seen: State) -> bool {
    seen.prompt == Some(true) && seen.eligible == Some(true)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Host { Detail, Properties }
impl Host {
    fn accepts(self, state: State) -> bool {
        match self {
            Self::Detail => detail_offer(state),
            Self::Properties => state.eligible == Some(true),
        }
    }
    fn page(self, app: AppId) -> Page {
        match self { Self::Detail => Page::Game(app), Self::Properties => Page::GameManage(app) }
    }
}
fn opinion_label(opinion: Opinion) -> &'static str {
    match opinion {
        Opinion::Unset => t!("Not answered"),
        Opinion::Agree => t!("Agree"),
        Opinion::Disagree => t!("Disagree"),
        Opinion::Ignore => t!("Ignore"),
    }
}
const REASONS: [Reason; 5] = [Reason::Performance, Reason::Stability, Reason::Legibility, Reason::Input, Reason::Other];
fn reason_label(reason: Reason) -> &'static str {
    match reason {
        Reason::Performance => t!("Performance"),
        Reason::Stability => t!("Stability"),
        Reason::Legibility => t!("Legibility"),
        Reason::Input => t!("Input"),
        Reason::Other => t!("Other"),
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage { Offer, Reasons(u8), Confirm(Choice), Rechecking, Result, InitialUnavailable, Hidden }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailDiscovery { First, Interrupted, Retrying, Exhausted, Finished }
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
enum Intent {
    Agree, Disagree, Ignore, Later, Toggle(usize), ReviewReasons, ReviewDraft,
    Confirm, EditReasons, Retry, Close,
}
fn choice_for_reasons(bits: u8) -> Choice {
    Choice::Disagree(Reasons::selected(REASONS.into_iter().enumerate()
        .filter(|(index, _)| bits & (1 << *index) != 0).map(|(_, reason)| reason)))
}
fn bits_for_reasons(reasons: Reasons) -> u8 {
    REASONS.into_iter().enumerate().filter(|(_, reason)| reasons.contains(*reason))
        .fold(0, |bits, (index, _)| bits | (1 << index))
}
fn selected_choice_text(choice: Choice) -> String {
    match choice {
        Choice::Agree => opinion_label(Opinion::Agree).into(),
        Choice::Ignore => opinion_label(Opinion::Ignore).into(),
        Choice::Disagree(bits) => {
            let mut text = opinion_label(Opinion::Disagree).to_owned();
            for reason in REASONS.into_iter().filter(|reason| bits.contains(*reason)) {
                text.push('\n');
                text.push_str(reason_label(reason));
            }
            text
        }
    }
}
fn observed(event: Event) -> Option<State> {
    match event {
        Event::Ready(s) | Event::Reviewing { observed: s, .. }
        | Event::AlreadyRecordedOpinion(s) | Event::ConfirmedOpinion(s) => Some(s),
        _ => None,
    }
}
// A definitively failed visit can use the normal fresh-read path. An
// ambiguous write instead uses a strictly read-only projection below.
fn can_recheck(stage: Stage, event: Event) -> bool {
    stage == Stage::Result && matches!(event, Event::Failed(
        Error::Busy | Error::Changed | Error::InvalidResponse | Error::Unavailable | Error::Rejected(_)
    ))
}
fn result_label(event: Event) -> Option<&'static str> {
    match event {
        Event::Loading => Some(t!("Checking…")),
        Event::Submitting => Some(t!("Submitting feedback…")),
        Event::AlreadyRecordedOpinion(_) => Some(t!("This opinion is already recorded.")),
        Event::ConfirmedOpinion(_) => Some(t!("Steam confirmed your opinion.")),
        Event::Failed(Error::Unverified) => Some(t!("Steam did not confirm the feedback. Do not submit again without checking.")),
        Event::Failed(_) => Some(t!("Feedback unavailable.")),
        _ => None,
    }
}

// Only the Properties body explains a current typed terminal receipt.
// NotEligible also represents unknown eligibility, and a service code is not UI text.
fn properties_result_label(event: Event) -> Option<&'static str> {
    match event {
        Event::Failed(Error::NotEligible) => Some(t!("Steam did not confirm eligibility for this feedback.")),
        Event::Failed(Error::Changed) => Some(t!("The recorded opinion changed. Check its current status.")),
        Event::Failed(Error::Rejected(_)) => Some(t!("Steam declined this feedback. Retry only checks the current status.")),
        _ => result_label(event),
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RowProof { id: Id, rect: Rect }
struct Presented { frame: u64, rows: Vec<RowProof> }
fn continuing(previous: Option<&Presented>, frame: u64, rows: &[RowProof]) -> bool {
    previous.is_some_and(|p| p.frame.checked_add(1) == Some(frame) && p.rows == rows)
}

// A second paint of the same egui frame means the first paint was
// discarded. Never leave its rows or pending input as the witness for the
// next frame, including a replacement paint that no longer owns this page.
fn begin_feedback_paint(presented: &mut Option<Presented>, intent: &mut Option<Intent>,
    first: bool) -> Option<Presented>
{
    *intent = None;
    let previous = presented.take();
    if first { previous } else { None }
}

// A replacement pass may omit the feedback body entirely. Its host still
// reaches finish, where a discarded/covered pass cannot certify old rows.
fn finish_feedback_paint(presented: &mut Option<Presented>, permitted: bool, ctx: &egui::Context) -> bool {
    // The host can request a replacement pass after the row was painted.
    // Re-check at the actual consuming boundary, even if the replacement
    // omits the feedback body entirely.
    let permitted = permitted && ctx.current_pass_index() == 0 && !ctx.will_discard();
    if !permitted { *presented = None; }
    permitted
}

fn feedback_row_id(host: Host, scope: Scope, revision: u64, index: usize) -> Id {
    let tag = match host { Host::Detail => "detail-compat-feedback", Host::Properties => "properties-compat-feedback" };
    // Even when the host reuses a page-focus epoch, the input identity
    // belongs to the exact account/login/app/viewport and revision.
    Id::new((tag, scope.owner, scope.login, scope.launch, scope.app, scope.visit,
        scope.viewport, revision, index))
}


/// One non-cloneable visit, held by the actual BigPicture owner. A retired
/// visit remains marked until navigation; reconnect or redraw cannot retry it.
pub(crate) struct DetailVisit {
    host: Host,
    scope: Scope,
    view: Option<View>,
    review: Option<Review>,
    // Presentation only; a failed attempt never leaves a re-usable Review.
    // Properties may carry this choice through a same-scope read-only recheck.
    draft: Option<Choice>,
    event: Event,
    // A subsequent read is an observation, never a receipt for the old SET.
    unverified: bool,
    readback_opinion: Option<Opinion>,
    dismissed: bool,
    offered: bool,
    detail_discovery: DetailDiscovery,
    stage: Stage,
    revision: u64,
    presented: Option<Presented>,
    intent: Option<Intent>,
    opener: Option<Id>,
    current_rows: Vec<RowProof>,
    owned_ids: Vec<Id>,
    clipped_back_focus: Option<Id>,
    visible: bool,
}
impl DetailVisit {
    fn new(scope: Scope, view: View) -> Self {
        Self::for_host(scope, view, Host::Detail)
    }
    fn for_host(scope: Scope, view: View, host: Host) -> Self {
        Self { host, scope, view: Some(view), review: None, draft: None, event: Event::Loading,
            unverified: false, readback_opinion: None, dismissed: false,
            offered: false,
            detail_discovery: if host == Host::Detail { DetailDiscovery::First } else { DetailDiscovery::Finished },
            stage: Stage::Hidden, revision: 0, presented: None,
            intent: None, opener: None, current_rows: Vec::new(), owned_ids: Vec::new(),
            clipped_back_focus: None, visible: false }
    }
    fn set_stage(&mut self, stage: Stage) {
        if self.stage != stage {
            self.stage = stage;
            self.retire_rows();
        }
    }
    fn retire_rows(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.presented = None;
        self.intent = None;
        self.clipped_back_focus = None;
    }
    pub(crate) fn withdraw(&mut self) {
        self.detail_discovery = DetailDiscovery::Finished;
        if let Some(mut view) = self.view.take() { self.event = view.withdraw(); }
        self.unverified |= self.event == Event::Failed(Error::Unverified);
        if self.unverified { self.event = Event::Failed(Error::Unverified); }
        self.review = None;
        self.draft = None;
        self.readback_opinion = None;
        self.set_stage(Stage::Hidden);
        self.retire_rows();
        self.current_rows.clear();
        self.owned_ids.clear();
        self.visible = false;
    }
    // A temporary cover or tab hop does not widen the visit. An already
    // interrupted first READ may wait for the same surface to return, but
    // leaving Activity while Loading does not itself create a new retry.
    // No Offer or possible SET enters this budget.
    fn suspend_detail_discovery(&mut self, same_visit: bool, activity_interrupted: bool) {
        let next = match self.detail_discovery {
            DetailDiscovery::First if activity_interrupted => DetailDiscovery::Interrupted,
            DetailDiscovery::Interrupted if same_visit => DetailDiscovery::Interrupted,
            DetailDiscovery::Retrying | DetailDiscovery::Exhausted if same_visit => DetailDiscovery::Exhausted,
            _ => DetailDiscovery::Finished,
        };
        if self.view.is_some() || self.stage != Stage::Hidden || self.detail_discovery != next {
            self.withdraw();
        }
        if !self.offered && !self.unverified { self.detail_discovery = next; }
    }
    fn recover_detail_discovery(&mut self, state: &client::State, live: Option<Scope>) -> Option<client::Command> {
        if self.detail_discovery != DetailDiscovery::Interrupted || self.view.is_some()
            || self.offered || self.unverified || live != Some(self.scope)
            || !self.scope.owns_client(state)
        {
            return None;
        }
        let (view, command) = state.open_compatibility_feedback(self.scope.app)?;
        self.view = Some(view);
        self.detail_discovery = DetailDiscovery::Retrying;
        self.event = Event::Loading;
        self.set_stage(Stage::InitialUnavailable);
        Some(command)
    }
    fn show_detail_discovery_unavailable(&mut self, live: Option<Scope>) {
        if live == Some(self.scope) && matches!(self.detail_discovery,
            DetailDiscovery::Interrupted | DetailDiscovery::Exhausted) && self.stage == Stage::Hidden
        {
            self.event = Event::Failed(Error::Unavailable);
            self.set_stage(Stage::InitialUnavailable);
        }
    }
    fn show_unverified(&mut self, live_scope: Option<Scope>) {
        if self.unverified && !self.dismissed && live_scope == Some(self.scope)
            && self.stage == Stage::Hidden
        {
            self.set_stage(Stage::Result);
        }
    }
    fn owns_focus(&self, current: Option<Id>) -> bool {
        current.is_some_and(|id| self.owned_ids.contains(&id))
    }
    fn poll(&mut self, state: &client::State, ctx: &egui::Context) {
        let Some(view) = self.view.as_mut() else { return; };
        let mut event = view.poll(state, self.scope.app);
        if self.event == Event::Submitting && event == Event::Failed(Error::Expired) {
            // Scope loss may return Expired while the retired write reports Unverified.
            event = view.withdraw();
        }
        self.project_event(event, ctx);
    }
    fn project_event(&mut self, event: Event, ctx: &egui::Context) {
        if self.unverified {
            // A new View can legally return Ready even when Steam no longer
            // prompts or accepts edits. Read only that opinion; discard the lease.
            if self.stage == Stage::Rechecking && event != Event::Loading {
                let opinion = match event { Event::Ready(s) => s.existing, _ => None };
                self.withdraw();
                self.readback_opinion = opinion;
                self.set_stage(Stage::Result);
            } else if self.stage == Stage::Rechecking {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
            return;
        }
        if event == Event::Failed(Error::Unverified) || (self.host == Host::Properties
            && self.event == Event::Submitting
            && matches!(event, Event::Failed(Error::Expired) | Event::Cancelled))
        {
            self.unverified = true;
            self.withdraw();
            self.set_stage(Stage::Result);
            return;
        }
        if matches!(self.detail_discovery, DetailDiscovery::First | DetailDiscovery::Retrying)
            && event != Event::Loading
        {
            if matches!(event, Event::Failed(Error::Unavailable | Error::Busy | Error::Expired)) {
                let next = if self.detail_discovery == DetailDiscovery::First {
                    DetailDiscovery::Interrupted
                } else {
                    DetailDiscovery::Exhausted
                };
                self.withdraw(); // retire the first inbox before a new READ is possible
                self.detail_discovery = next;
                self.event = event;
                self.set_stage(Stage::InitialUnavailable);
                ctx.request_repaint();
                return;
            }
            self.detail_discovery = DetailDiscovery::Finished;
        }
        self.event = event;
        match self.event {
            Event::Ready(seen) if !self.offered && self.host.accepts(seen) => {
                self.offered = true;
                self.set_stage(Stage::Offer);
            }
            Event::Ready(seen) if !self.host.accepts(seen) => {
                self.withdraw();
                if self.host == Host::Properties { self.event = Event::Ready(seen); }
            }
            Event::Loading | Event::Submitting => {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                if self.event == Event::Submitting { self.set_stage(Stage::Result); }
            }
            Event::ConfirmedOpinion(_) | Event::AlreadyRecordedOpinion(_) | Event::Failed(_)
                if self.offered || self.stage == Stage::Rechecking => {
                self.review = None;
                if matches!(self.event, Event::ConfirmedOpinion(_) | Event::AlreadyRecordedOpinion(_)
                    | Event::Failed(Error::Expired)) {
                    self.draft = None;
                }
                self.set_stage(Stage::Result);
            }
            Event::Failed(error) if self.host == Host::Properties => {
                self.withdraw();
                self.event = Event::Failed(error);
            }
            Event::Cancelled | Event::Failed(_) => self.withdraw(),
            _ => {}
        }
    }
    fn poll_detail(&mut self, bp: &mut BigPicture, state: &client::State, ctx: &egui::Context) {
        self.update_detail_rows(bp, |visit| visit.poll(state, ctx));
    }

    fn update_detail_rows(&mut self, bp: &mut BigPicture, update: impl FnOnce(&mut Self)) {
        let before = self.controls();
        let stage = self.stage;
        let event = self.event;
        let revision = self.revision;
        // Preserve an actual, fully visible feedback row, not a parent/rail
        // focus or a positive-but-clipped row whose press had no witness.
        let focused = before.iter().enumerate().find_map(|(index, (_, _, action))| {
            let id = self.action_row_id(index, *action);
            (bp.focus.current == Some(id) && self.current_rows.iter().any(|row| row.id == id))
                .then_some(*action)
        });
        update(self);
        let after = self.controls();
        let receipt_changed = self.result_receipt_changed(stage, event);
        if before != after || self.revision != revision || receipt_changed {
            if self.revision == revision { self.retire_rows(); }
            if let Some(action) = focused {
                let index = after.iter().position(|(_, _, next)| *next == action)
                    .or_else(|| (stage == Stage::Rechecking && self.stage == Stage::Offer).then_some(0))
                    .or_else(|| after.iter().position(|(_, _, next)| *next == Intent::Close));
                let target = index.and_then(|i| after.get(i)
                    .map(|(_, _, next)| self.action_row_id(i, *next)))
                    .or(self.opener).unwrap_or_else(|| DetailTab::Activity.id());
                retire_feedback_press(bp, Some(target));
            }
        }
    }

    fn result_receipt_changed(&self, stage: Stage, event: Event) -> bool {
        stage == Stage::Result && self.stage == Stage::Result && event != self.event
    }

    fn row_id(&self, index: usize) -> Id {
        feedback_row_id(self.host, self.scope, self.revision, index)
    }
    fn action_row_id(&self, index: usize, intent: Intent) -> Id {
        let id = self.row_id(index);
        // Retry can replace Close at index zero with the same geometry.
        // Do not let a press armed on Close become a new read.
        if intent == Intent::Retry { id.with("feedback-recheck") } else { id }
    }
    fn has_back_surface(&self, focus: Option<Id>) -> bool {
        self.visible || self.clipped_back_focus.is_some_and(|id| Some(id) == focus)
    }
    fn stage_owns_focus(&self, id: Id) -> bool {
        self.controls().into_iter().enumerate()
            .any(|(index, (_, _, intent))| self.action_row_id(index, intent) == id)
    }
    fn recheck(&mut self, state: &client::State, live_scope: Option<Scope>) -> Option<client::Command> {
        if live_scope != Some(self.scope) || !self.scope.owns_client(state)
            || !(can_recheck(self.stage, self.event)
            || (self.unverified && self.stage == Stage::Result))
        {
            return None;
        }
        let (view, command) = state.open_compatibility_feedback(self.scope.app)?;
        let scope = self.scope;
        let host = self.host;
        let opener = self.opener;
        let draft = self.draft;
        let revision = self.revision.wrapping_add(1);
        self.withdraw();
        let unverified = self.unverified;
        // The former inbox, opinion, review proof and painted rows are
        // dropped. Properties carries only the local selection, not consent.
        *self = Self::for_host(scope, view, host);
        // Explicit post-offer rechecks must not inherit initial discovery.
        self.detail_discovery = DetailDiscovery::Finished;
        self.unverified = unverified;
        if unverified { self.event = Event::Failed(Error::Unverified); }
        else { self.draft = draft; }
        self.stage = Stage::Rechecking;
        self.opener = opener;
        self.revision = revision;
        Some(command)
    }
    fn begin_review(&mut self, state: &client::State, choice: Choice) {
        if let Some(review) = self.view.as_mut().and_then(|v| v.review(state, self.scope.app, choice)) {
            self.review = Some(review);
            if self.host == Host::Properties { self.draft = Some(choice); }
            self.set_stage(Stage::Confirm(choice));
        }
    }
    fn apply(&mut self, state: &client::State, intent: Intent) -> Option<client::Command> {
        // The real service projection remains current independently of the
        // local choice. There is no write on selection or reason toggling.
        if self.unverified || !observed(self.event).is_some_and(|seen| self.host.accepts(seen)) { return None; }
        match (self.stage, intent) {
            (Stage::Offer, Intent::Agree) => self.begin_review(state, Choice::Agree),
            (Stage::Offer, Intent::Ignore) => self.begin_review(state, Choice::Ignore),
            (Stage::Offer, Intent::Disagree) => {
                let prior = match self.draft {
                    Some(Choice::Disagree(reasons)) => bits_for_reasons(reasons),
                    _ => 0,
                };
                self.set_stage(Stage::Reasons(prior));
            }
            (Stage::Offer, Intent::ReviewDraft) => {
                if let Some(choice) = self.draft { self.begin_review(state, choice); }
            }
            (Stage::Reasons(bits), Intent::Toggle(index)) if index < REASONS.len() =>
                self.set_stage(Stage::Reasons(bits ^ (1 << index))),
            (Stage::Reasons(bits), Intent::ReviewReasons) => self.begin_review(state, choice_for_reasons(bits)),
            (Stage::Confirm(choice), Intent::Confirm) => {
                let review = self.review.take().filter(|r| r.choice() == choice)?;
                let command = self.view.as_mut()?.confirm(state, self.scope.app, review)?;
                self.event = Event::Submitting;
                self.set_stage(Stage::Result);
                return Some(command);
            }
            _ => {}
        }
        None
    }
    fn controls(&self) -> Vec<(&'static str, Option<bool>, Intent)> {
        let mut rows = match self.stage {
            Stage::Offer => {
                let mut choices = Vec::new();
                if self.draft.is_some() { choices.push((t!("Review"), None, Intent::ReviewDraft)); }
                choices.extend([(t!("Agree"), None, Intent::Agree), (t!("Disagree"), None, Intent::Disagree)]);
                if self.host == Host::Detail {
                    choices.push((t!("Ignore"), None, Intent::Ignore));
                    choices.push((t!("Later"), None, Intent::Later));
                }
                choices
            }
            Stage::Reasons(bits) => {
                let mut rows: Vec<_> = REASONS.into_iter().enumerate().map(|(i, reason)|
                    (reason_label(reason), Some(bits & (1 << i) != 0), Intent::Toggle(i))).collect();
                rows.push((t!("Review"), None, Intent::ReviewReasons));
                rows
            }
            Stage::Confirm(Choice::Disagree(_)) => vec![
                (t!("Confirm"), None, Intent::Confirm), (t!("Back"), None, Intent::EditReasons),
            ],
            Stage::Confirm(_) => vec![(t!("Confirm"), None, Intent::Confirm)],
            Stage::Result if self.unverified => vec![(t!("Refresh"), None, Intent::Retry)],
            Stage::Result if can_recheck(self.stage, self.event) => vec![(t!("Retry"), None, Intent::Retry)],
            Stage::Result | Stage::Rechecking | Stage::InitialUnavailable => Vec::new(),
            Stage::Hidden => return Vec::new(),
        };
        rows.push((t!("Close"), None, Intent::Close));
        rows
    }
    fn title(&self) -> &'static str {
        match self.stage {
            Stage::Offer => t!("Do you agree with this game's compatibility rating?"),
            Stage::Reasons(_) => t!("What issues did you experience?"),
            Stage::Confirm(_) => t!("Review compatibility feedback"),
            Stage::Result | Stage::Rechecking | Stage::InitialUnavailable => t!("Compatibility feedback"),
            Stage::Hidden => "",
        }
    }
    fn confirmation(&self) -> Option<String> {
        match self.stage {
            Stage::Confirm(choice) => Some(selected_choice_text(choice)),
            _ => match self.host {
                Host::Detail => result_label(self.event),
                Host::Properties => properties_result_label(self.event),
            }.map(str::to_owned),
        }
    }
    fn draft_label(&self) -> Option<String> {
        self.draft.map(|choice| format!("{}: {}", t!("Selected"), selected_choice_text(choice)))
    }
    /// A layout measured from the full text; every row lives in the existing
    /// detail scroller rather than a fixed-height modal that can crop actions.
    pub(super) fn paint(&mut self, bp: &mut BigPicture, ui: &Ui, app: AppId, area: Rect, clip: Rect, s: f32, active: bool) -> f32 {
        self.clipped_back_focus = None;
        let frame = ui.ctx().cumulative_frame_nr();
        let first = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
        let old = begin_feedback_paint(&mut self.presented, &mut self.intent, first);
        if self.stage == Stage::Hidden || self.scope.app != app || self.scope.visit != bp.page_focus_epoch
            || bp.page() != self.host.page(app) || self.scope.viewport != ui.ctx().viewport_id() {
            self.visible = false; return 0.0;
        }
        let clip = clip.intersect(ui.clip_rect());
        let width = area.width();
        if width <= 36.0 * s || !width.is_finite() || !s.is_finite() || s <= 0.0 {
            self.visible = false;
            self.current_rows.clear();
            return 0.0;
        }
        // A new revision may already own controller focus before its first
        // paint. Never mistake that feedback action for the outside opener.
        if self.stage == Stage::Offer && self.opener.is_none()
            && let Some(id) = bp.focus.current
            && !self.owns_focus(Some(id)) && !self.stage_owns_focus(id)
        {
            self.opener = Some(id);
        }
        let p = ui.painter().with_clip_rect(clip);
        let pad = 12.0 * s;
        let mut y = area.top() + pad;
        let text_line = |text: &str, font: egui::FontId, color: Color32, y: &mut f32| {
            let galley = wrapped(&p, text, font, width - pad * 2.0, color);
            p.galley(pos2(area.left() + pad, *y), galley.clone(), color);
            *y += galley.size().y + 8.0 * s;
        };
        text_line(self.title(), ui::widgets::font_semibold(20.0 * s), SpPalette::HIGH_EMPHASIS, &mut y);
        if let Some(label) = if self.unverified {
            self.readback_opinion.map(opinion_label)
        } else {
            observed(self.event).map(|seen| seen.existing.map(opinion_label).unwrap_or(t!("Unknown")))
        } {
            text_line(&format!("{}: {}", t!("Recorded opinion"), label),
                ui::widgets::font(16.0 * s), SpPalette::GREYNEUTRAL_12, &mut y);
        }
        if self.unverified && self.stage == Stage::Rechecking {
            text_line(t!("Checking…"), ui::widgets::font(18.0 * s), SpPalette::HIGH_EMPHASIS, &mut y);
        }
        if let Some(text) = self.confirmation() {
            text_line(&text, ui::widgets::font(18.0 * s), SpPalette::HIGH_EMPHASIS, &mut y);
        }
        if !matches!(self.stage, Stage::Reasons(_) | Stage::Confirm(_))
            && let Some(draft) = self.draft_label() {
            text_line(&draft, ui::widgets::font(16.0 * s), SpPalette::GREYNEUTRAL_12, &mut y);
        }
        self.current_rows.clear();
        self.owned_ids.clear();
        let mut activated = None;
        let mut ambiguous = false;
        for (index, (label, selected, intent)) in self.controls().into_iter().enumerate() {
            let text = match selected { Some(true) => format!("✓  {label}"), Some(false) => format!("□  {label}"), None => label.to_owned() };
            let galley = wrapped(&p, &text, ui::widgets::font_semibold(19.0 * s), width - 2.0 * pad, SpPalette::HIGH_EMPHASIS);
            let row = Rect::from_min_size(pos2(area.left(), y), vec2(width, (48.0 * s).max(galley.size().y + 16.0 * s)));
            let id = self.action_row_id(index, intent);
            self.owned_ids.push(id);
            let complete = row.is_positive() && clip.contains_rect(row);
            if active && !complete && bp.focus.current == Some(id)
                && row.intersect(clip).is_positive()
            {
                // Back may unwind the focused editor even while a row is
                // clipped. This is not a widget, press witness, or approval.
                self.clipped_back_focus = Some(id);
            }
            let controller = active && first && bp.recording_fresh_a && bp.focus.controller_press_on(id)
                && bp.focus.last_dir.is_none() && !bp.focus.moved;
            let hit = if active && complete {
                Some(bp.focus.item(ui, id, row, clip, Place::Page))
            } else {
                if active {
                    // Keep the full row in D-pad/scroll order, but never
                    // register a clickable fragment or activate a covered row.
                    // A fresh A on the logical row may reveal it, not confirm it.
                    if controller { bp.focus.redirect_direction(id); }
                    bp.focus.passive_page_geometry(ui, std::iter::once((id, row)));
                }
                None
            };
            let focused = hit.as_ref().is_some_and(|h| h.focused)
                || (active && !complete && bp.focus.current == Some(id));
            p.rect_filled(row, 4.0, if focused { SpPalette::GREYNEUTRAL_8 } else { SpPalette::GREYNEUTRAL_6 });
            p.galley(pos2(row.left() + pad, row.center().y - galley.size().y * 0.5), galley, SpPalette::HIGH_EMPHASIS);
            if complete {
                self.current_rows.push(RowProof { id, rect: row });
                if first && active && hit.as_ref().is_some_and(|h| h.activated && (controller
                    || h.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary))))
                {
                    ambiguous |= activated.is_some_and(|old| old != intent);
                    activated = Some(intent);
                }
            }
            y = row.bottom()+6.0*s;
        }
        let held = ui.ctx().input(|i| i.pointer.any_down() || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
        let stable = continuing(old.as_ref(), frame, &self.current_rows);
        let neutral = !held && !bp.recording_fresh_a && activated.is_none() && !bp.focus.moved;
        self.visible = !self.current_rows.is_empty();
        if active && first && self.visible && (stable || neutral) {
            self.presented = Some(Presented { frame, rows: self.current_rows.clone() });
        }
        if stable && active && first && !ambiguous {
            self.intent = activated;
        }
        (y - area.top() + pad).max(0.0)
    }
}
fn wrapped(p: &egui::Painter, text: &str, font: egui::FontId, width: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}
fn restore(bp: &mut BigPicture, visit: &DetailVisit) {
    let opener = visit.opener.unwrap_or_else(|| DetailTab::Activity.id());
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.redirect_direction(opener);
    bp.preferred = Some(opener);
}
fn close(bp: &mut BigPicture, visit: &mut DetailVisit) {
    let submitting = visit.event == Event::Submitting;
    let was_unverified = visit.unverified;
    visit.withdraw();
    if was_unverified { visit.dismissed = true; }
    // A past wire boundary is not cancelled. Keep its honest result locally
    // for this still-current visit; no action can send it again.
    if submitting && visit.event == Event::Failed(Error::Unverified) {
        visit.set_stage(Stage::Result);
    }
    restore(bp, visit);
}
// The View keeps its live read, but the old one-use Review is dropped.
// Re-entering the confirmation must mint a new proof from the current View.
fn edit_reasons(bp: &mut BigPicture, visit: &mut DetailVisit) -> bool {
    let Stage::Confirm(Choice::Disagree(reasons)) = visit.stage else { return false; };
    visit.review = None;
    visit.draft = None;
    visit.set_stage(Stage::Reasons(bits_for_reasons(reasons)));
    retire_feedback_press(bp, Some(visit.action_row_id(REASONS.len(), Intent::ReviewReasons)));
    true
}
fn handle_detail_exit(bp: &mut BigPicture, visit: &mut DetailVisit, intent: Intent) -> bool {
    match intent {
        Intent::Close => close(bp, visit),
        Intent::Later if visit.stage == Stage::Offer => close(bp, visit),
        _ => return false,
    }
    true
}
pub(in crate::bigpicture) fn consume_back(bp: &mut BigPicture) -> bool {
    if matches!(bp.page(), Page::GameManage(_)) { return consume_properties_back(bp); }
    let Some(mut visit) = bp.detail_compat_feedback.take() else { return false; };
    let owns = uncovered(bp) && bp.page() == Page::Game(visit.scope.app)
        && bp.steam_detail_tab == DetailTab::Activity
        && bp.page_focus_epoch == visit.scope.visit && visit.has_back_surface(bp.focus.current)
        && visit.stage != Stage::Hidden
        && (!matches!(visit.stage, Stage::Offer | Stage::InitialUnavailable)
            || bp.focus.current.is_some_and(|id| visit.current_rows.iter().any(|row| row.id == id)));
    if owns && !edit_reasons(bp, &mut visit) { close(bp, &mut visit); }
    bp.detail_compat_feedback = Some(visit);
    owns
}
pub(in crate::bigpicture) fn retire(bp: &mut BigPicture) {
    if let Some(mut visit) = bp.detail_compat_feedback.take() { visit.withdraw(); }
    if let Some(mut visit) = bp.properties_compat_feedback.take() { visit.withdraw(); }
}
pub(in crate::bigpicture) fn reconcile(bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) {
    reconcile_properties(bp, app, ctx);
    let Some(mut visit) = bp.detail_compat_feedback.take() else { return; };
    let same_scope = Scope::detail(bp, app, ctx, visit.scope.app) == Some(visit.scope);
    let same_activity = same_scope && bp.steam_detail_tab == DetailTab::Activity;
    if !same_scope || Scope::current(bp, app, ctx, visit.scope.app) != Some(visit.scope) {
        let focused = visit.owns_focus(bp.focus.current);
        visit.suspend_detail_discovery(same_scope, same_activity);
        if focused {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.current = None;
            bp.preferred = None;
        }
    }
    if same_scope { bp.detail_compat_feedback = Some(visit); }
}
// The real pre-existing fixture receiver is the single consumer. Count immediately
// across Detail's initial View::open send: the command enum also carries Confirm.
// No other sender (including Properties or a retry) can create this witness.
#[cfg(test)]
pub(in crate::bigpicture) mod detail_discovery_probe {
    use super::{AppId, Scope, View};
    use client::compatibility_feedback::TestOpenProof;
    use std::sync::{Arc, Mutex, Weak};
    use tokio::sync::mpsc::{self, UnboundedReceiver, error::TryRecvError};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Read<V> {
        pub app: AppId, pub owner: model::SteamId, pub login: u64, pub launch: u64,
        pub visit: u64, pub viewport: V, pub frame: u64,
    }

    type LiveRead = Read<egui::ViewportId>;
    type Receiver = UnboundedReceiver<client::Command>;
    struct Witness {
        read: LiveRead,
        before: usize,
        after: usize,
        proof: Option<TestOpenProof>,
        competing_retired: bool,
    }
    struct Tape {
        rx: Receiver,
        sends: Vec<Witness>,
        verified: usize,
        emitted: usize,
        retired: usize,
    }
    fn key() -> egui::Id { egui::Id::new("m39l-detail-first-open") }

    pub struct Probe<'a> {
        original: &'a mut Receiver,
        tape: Arc<Mutex<Tape>>,
    }
    impl<'a> Probe<'a> {
        pub fn borrow(original: &'a mut Receiver) -> Self {
            // isolated() lends (rather than gives) its receiver. Hold that exact
            // receiver for the matrix and put it back on Drop. The closed
            // placeholder is never read; no client sender is replaced or paused.
            let rx = std::mem::replace(original, mpsc::unbounded_channel().1);
            Self { original, tape: Arc::new(Mutex::new(Tape {
                rx, sends: vec![], verified: 0, emitted: 0, retired: 0,
            })) }
        }
        pub fn attach(&self, ctx: &egui::Context) {
            let key = key();
            ctx.data_mut(|d| d.insert_temp(key, Arc::downgrade(&self.tape)));
        }
        pub fn verified(&self) -> usize { self.tape.lock().unwrap().verified }
        pub(super) fn emitted(&self) -> usize { self.tape.lock().unwrap().emitted }
        pub(super) fn retired(&self) -> usize { self.tape.lock().unwrap().retired }
        pub fn assert_frame_start(&self) {
            let tape = self.tape.lock().unwrap();
            assert!(!tape.rx.is_closed() && tape.rx.is_empty() && tape.sends.is_empty(),
                "command or witness crossed the frame boundary");
        }
        pub fn check(&self, detail: Option<AppId>, expected: Option<LiveRead>) -> Result<(), &'static str> {
            self.check_outcome(detail, expected, false)
        }
        pub(super) fn check_retired(&self, detail: AppId, expected: LiveRead) -> Result<(), &'static str> {
            self.check_outcome(Some(detail), Some(expected), true)
        }
        fn check_outcome(&self, detail: Option<AppId>, expected: Option<LiveRead>,
            expect_retired: bool) -> Result<(), &'static str> {
            let mut tape = self.tape.lock().unwrap();
            let Tape { rx, sends, verified, emitted, retired } = &mut *tape;
            let positions: Vec<_> = sends.iter().map(|w| (w.read, w.before, w.after)).collect();
            let proof = match sends.as_slice() {
                [w] if w.competing_retired == expect_retired => w.proof.as_ref(),
                _ => None,
            };
            verify_frame(detail, expected, &positions, rx.len(), || match rx.try_recv() {
                Ok(client::Command::LoadAchievements { app_id, .. }) => Entry::Achievements(app_id),
                Ok(client::Command::LoadFriendsGameplayInfo { app_id }) => Entry::Friends(app_id),
                Ok(client::Command::LoadAppUserNews { app_id, .. }) => Entry::News(app_id),
                Ok(command @ client::Command::CompatibilityFeedback(_))
                    if proof.is_some_and(|p| if expect_retired {
                        p.matches_retired(&command)
                    } else { p.matches(&command) }) => Entry::Feedback,
                Ok(_) => Entry::Other,
                Err(TryRecvError::Empty) => Entry::Empty,
                Err(TryRecvError::Disconnected) => Entry::Disconnected,
            })?;
            if sends.pop().is_some() {
                *emitted += 1;
                if expect_retired { *retired += 1; } else { *verified += 1; }
            }
            Ok(())
        }
    }
    impl Drop for Probe<'_> {
        fn drop(&mut self) {
            let mut tape = self.tape.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::swap(self.original, &mut tape.rx);
        }
    }

    pub(super) struct Pending(Arc<Mutex<Tape>>, LiveRead, usize, Option<TestOpenProof>);
    pub(super) fn before(ctx: &egui::Context, scope: Scope, view: &View,
        command: &client::Command) -> Option<Pending> {
        let key = key();
        let tape = ctx.data(|d| d.get_temp::<Weak<Mutex<Tape>>>(key))?.upgrade()?;
        let read = Read { app: scope.app, owner: scope.owner, login: scope.login,
            launch: scope.launch, visit: scope.visit, viewport: scope.viewport,
            frame: ctx.cumulative_frame_nr() };
        let before = tape.lock().unwrap().rx.len();
        let proof = view.test_open_proof(scope.owner, scope.launch, scope.app)
            .filter(|p| p.matches(command)); // actually live before enqueue, not inferred at frame end
        Some(Pending(tape, read, before, proof))
    }
    pub(super) fn after(pending: Option<Pending>) {
        if let Some(Pending(tape, read, before, proof)) = pending {
            let mut tape = tape.lock().unwrap();
            let after = tape.rx.len();
            tape.sends.push(Witness { read, before, after, proof, competing_retired: false });
        }
    }

    // A retirement is only evidence for the *same* enqueued live command
    // from this actual competing finish, not generic View loss or expiry.
    pub(super) struct CompetingRetirement(Arc<Mutex<Tape>>, LiveRead);
    pub(super) fn before_competing(ctx: &egui::Context, scope: Scope, view: &View)
        -> Option<CompetingRetirement> {
        let tape = ctx.data(|d| d.get_temp::<Weak<Mutex<Tape>>>(key()))?.upgrade()?;
        let read = Read { app: scope.app, owner: scope.owner, login: scope.login,
            launch: scope.launch, visit: scope.visit, viewport: scope.viewport,
            frame: ctx.cumulative_frame_nr() };
        let matched = {
            let inner = tape.lock().unwrap();
            matches!(inner.sends.as_slice(), [w] if w.read == read
                && !w.competing_retired
                && w.before.checked_add(1) == Some(w.after) && w.after <= inner.rx.len()
                && w.proof.as_ref().is_some_and(|p| p.matches_live_view(view)))
        };
        matched.then_some(CompetingRetirement(tape, read))
    }
    pub(super) fn after_competing(pending: Option<CompetingRetirement>, finished: bool) {
        if !finished { return; }
        if let Some(CompetingRetirement(tape, read)) = pending {
            let mut inner = tape.lock().unwrap();
            if let [w] = inner.sends.as_mut_slice() && w.read == read {
                w.competing_retired = true;
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Entry { Achievements(AppId), Friends(AppId), News(AppId), Feedback, Other, Empty, Disconnected }

    fn verify_frame<V: Copy + Eq>(
        detail: Option<AppId>, expected: Option<Read<V>>, sends: &[(Read<V>, usize, usize)],
        queued: usize, mut receive: impl FnMut() -> Entry,
    ) -> Result<(), &'static str> {
        let slot = match (expected, sends) {
            (None, []) => None,
            (Some(want), [(got, before, after)]) if detail == Some(want.app) && *got == want
                && before.checked_add(1) == Some(*after) && *after <= queued => Some(*before),
            _ => return Err("missing, duplicate, foreign, stale or misplaced Detail Open witness"),
        };
        for i in 0..queued {
            match (Some(i) == slot, receive()) {
                (true, Entry::Feedback) => {}
                (false, Entry::Achievements(app) | Entry::Friends(app) | Entry::News(app))
                    if Some(app) == detail => {}
                _ => return Err("unexpected command, app or position in original actor queue"),
            }
        }
        if receive() != Entry::Empty { return Err("actor must be connected and empty after the frame"); }
        Ok(())
    }

    #[test]
    fn w53_detail_probe_certifies_live_open_not_same_slot_enum() {
        #[derive(Clone, Copy, Debug)]
        enum Case { Current, ReorderedReads, OtherLive, OtherRetired, CurrentRetired,
            MissingProof, NoWitness, OldFrame, OldVisit, OtherViewport, NotFirstPaint }

        #[inline(never)]
        fn fixture_state() -> Box<client::State> {
            let mut state = Box::new(client::State::default());
            state.steam_id = 71;
            state.launch_epoch = 9;
            state.phase = client::state::Phase::LoggedIn;
            state.link = client::Link::Online;
            state
        }

        let id = 79011;
        let state = fixture_state();
        for case in [Case::Current, Case::ReorderedReads, Case::OtherLive,
            Case::OtherRetired, Case::CurrentRetired, Case::MissingProof,
            Case::NoWitness, Case::OldFrame, Case::OldVisit, Case::OtherViewport, Case::NotFirstPaint] {
            // Same Custom receiver borrowed by the real root matrix. No
            // actor/Connection, no real credentials or service. This is a
            // same-slot mutation of exactly one synthetic enqueued command.
            let (tx, mut rx) = mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let probe = Probe::borrow(&mut rx);
            let ctx = egui::Context::default();
            probe.attach(&ctx);
            probe.assert_frame_start();

            let scope = Scope { app: id, owner: 71, login: 3, launch: 9, visit: 17,
                viewport: ctx.viewport_id() };
            let read = Read { app: id, owner: 71, login: 3, launch: 9, visit: 17,
                viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr() };
            let achievements = || client::Command::LoadAchievements { app_id: id, language: "english".into() };
            let friends = || client::Command::LoadFriendsGameplayInfo { app_id: id };
            let (mut current, opening) = state.open_compatibility_feedback(id).unwrap();
            let (mut other, foreign) = state.open_compatibility_feedback(id).unwrap();
            let opening_copy = opening.clone();
            assert!(current.test_open_proof(71, 9, id).unwrap().matches(&opening_copy));
            assert!(other.test_open_proof(71, 9, id).unwrap().matches(&foreign));

            let reordered = matches!(case, Case::ReorderedReads);
            client.send(if reordered { friends() } else { achievements() });
            if matches!(case, Case::MissingProof) { current.withdraw(); }
            let pending = if matches!(case, Case::NoWitness) { None }
                else { before(&ctx, scope, &current, &opening) };
            if matches!(case, Case::OtherRetired) { other.withdraw(); }
            let enqueued = if matches!(case, Case::OtherLive | Case::OtherRetired) {
                // Wrong payload replaces the current command: same outer
                // enum, same app/login, same certified before/after boundary.
                foreign
            } else { opening };
            client.send(enqueued);
            after(pending);
            if matches!(case, Case::CurrentRetired) { current.withdraw(); }
            client.send(if reordered { achievements() } else { friends() });
            {
                let tape = probe.tape.lock().unwrap();
                assert_eq!(tape.rx.len(), 3);
                if !matches!(case, Case::NoWitness) {
                    assert_eq!(tape.sends.len(), 1);
                    let w = &tape.sends[0];
                    assert_eq!((w.read, w.before, w.after), (read, 1, 2));
                }
            }
            let expected = match case {
                Case::OldFrame => Some(Read { frame: read.frame + 1, ..read }),
                Case::OldVisit => Some(Read { visit: read.visit + 1, ..read }),
                Case::OtherViewport => Some(Read { viewport: egui::ViewportId::from_hash_of("other-synthetic-view"), ..read }),
                Case::NotFirstPaint => None,
                _ => Some(read),
            };
            let result = probe.check(Some(id), expected);
            if matches!(case, Case::Current | Case::ReorderedReads) {
                assert!(result.is_ok(), "{case:?}: {result:?}");
                assert_eq!(probe.verified(), 1);
                probe.assert_frame_start();
                assert!(current.test_open_proof(71, 9, id).unwrap().matches(&opening_copy),
                    "proof must not claim the original command (even through a clone)");
            } else {
                assert!(result.is_err(), "same-slot negative accepted: {case:?}");
                assert_eq!(probe.verified(), 0);
                // A failed frame cannot donate its still-queued read or
                // witness to a later unrelated frame, even with no expected
                // Open. No reset/repair after failure.
                {
                    let tape = probe.tape.lock().unwrap();
                    assert!(!tape.sends.is_empty() || !tape.rx.is_empty());
                }
                assert!(probe.check(None, None).is_err(), "failed frame residual accepted: {case:?}");
                assert_eq!(probe.verified(), 0);
            }
        }
    }

    #[test]
    fn w53_retired_detail_probe_rejects_unwitnessed_and_substituted_open() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Case { NoEnqueue, Disconnected, NoCompeting, OtherView, OtherVisit, OtherFrame,
            ForeignPayload, ClaimedRetirementButStillLive }

        #[inline(never)]
        fn fixture() -> Box<client::State> {
            let mut s = Box::new(client::State::default());
            s.steam_id = 71; s.launch_epoch = 9;
            s.phase = client::state::Phase::LoggedIn; s.link = client::Link::Online;
            s
        }
        let s = fixture();
        let id = 79011;
        for case in [Case::NoEnqueue, Case::Disconnected, Case::NoCompeting, Case::OtherView,
            Case::OtherVisit, Case::OtherFrame, Case::ForeignPayload, Case::ClaimedRetirementButStillLive] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let client = client::Client::from_sender(tx);
            let probe = Probe::borrow(&mut rx);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            probe.attach(&ctx);
            probe.assert_frame_start();
            let scope = Scope { app: id, owner: 71, login: 3, launch: 9, visit: 17, viewport: ctx.viewport_id() };
            let read = Read { app: id, owner: 71, login: 3, launch: 9, visit: 17,
                viewport: ctx.viewport_id(), frame: ctx.cumulative_frame_nr() };
            let (mut current, opening) = s.open_compatibility_feedback(id).unwrap();
            let (mut other, foreign) = s.open_compatibility_feedback(id).unwrap();
            let pending = before(&ctx, scope, &current, &opening);
            if case == Case::ForeignPayload { client.send(foreign); }
            else if !matches!(case, Case::NoEnqueue | Case::Disconnected) { client.send(opening); }
            after(pending);
            if case == Case::OtherFrame {
                let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
                textures.finish(&mut out);
                assert_ne!(ctx.cumulative_frame_nr(), read.frame);
            }
            let retirement = if case == Case::NoCompeting { None } else {
                let observed_scope = if case == Case::OtherVisit { Scope { visit: 18, ..scope } } else { scope };
                let observed_view = if case == Case::OtherView { &other } else { &current };
                before_competing(&ctx, observed_scope, observed_view)
            };
            if matches!(case, Case::NoEnqueue | Case::Disconnected | Case::OtherView | Case::OtherVisit | Case::OtherFrame) {
                assert!(retirement.is_none(), "unexpected retirement witness {case:?}");
            }
            if case != Case::ClaimedRetirementButStillLive { current.withdraw(); }
            other.withdraw();
            // False outcome declaration by a negative-only fixture cannot
            // turn a live, foreign or absent payload into a historical read.
            after_competing(retirement, true);
            if case == Case::Disconnected { drop(client); }
            assert!(probe.check_retired(id, read).is_err(), "invalid retired Open accepted: {case:?}");
            assert_eq!((probe.emitted(), probe.verified(), probe.retired()), (0, 0, 0));
        }
    }

    #[test]
    fn m39l_detail_frame_binds_first_open_among_app_reads() {
        use Entry::*;
        let id = 79011;
        let scope = Read { app: id, owner: 71, login: 3, launch: 9, visit: 17, viewport: 5u64, frame: 23 };
        let send = (scope, 2, 3);
        let queue = [Achievements(id), Friends(id), Feedback, News(id)];
        let run = |page, want, sends: &[(_, usize, usize)], entries: &[Entry]| {
            let mut rx = entries.iter().copied();
            verify_frame(page, want, sends, entries.len(), || rx.next().unwrap_or(Empty))
        };
        assert!(run(Some(id), Some(scope), &[send], &queue).is_ok());
        assert!(run(Some(id), Some(scope), &[(scope, 0, 1)], &[Feedback]).is_ok());
        assert!(run(Some(id), None, &[], &[News(id), Achievements(id), Friends(id)]).is_ok());
        assert!(run(None, None, &[], &[]).is_ok());
        for stale in [
            Read { app: id + 1, ..scope }, Read { owner: 72, ..scope },
            Read { login: 4, ..scope }, Read { launch: 10, ..scope }, Read { visit: 18, ..scope },
            Read { viewport: 6, ..scope }, Read { frame: 22, ..scope },
        ] {
            assert!(run(Some(id), Some(scope), &[(stale, 2, 3)], &queue).is_err());
        }
        for read in [News(id), Achievements(id), Friends(id), Feedback, Other] {
            assert!(run(None, None, &[], &[read]).is_err()); // Home, Back or page change
        }
        assert!(run(None, Some(scope), &[send], &queue).is_err());
        assert!(run(Some(id + 1), Some(scope), &[(scope, 0, 1)], &[Feedback]).is_err());
        assert!(run(Some(id), Some(scope), &[], &queue).is_err()); // same enum, foreign sender
        assert!(run(Some(id), None, &[send], &queue).is_err()); // outside first paint
        assert!(run(Some(id), Some(scope), &[send, send], &queue).is_err());
        assert!(run(Some(id), Some(scope), &[(scope, 1, 2)], &queue).is_err());
        assert!(run(Some(id), Some(scope), &[(scope, 2, 2)], &queue).is_err());
        assert!(run(Some(id), Some(scope), &[(scope, 2, 4)], &queue).is_err());
        assert!(run(Some(id), Some(scope), &[(scope, 4, 5)], &queue).is_err());
        assert!(run(Some(id), Some(scope), &[send], &[Feedback, Friends(id), Feedback]).is_err());
        assert!(run(Some(id), Some(scope), &[send], &[News(id), Friends(id), Feedback, Feedback]).is_err());
        for bad in [News(id+1), Achievements(id+1), Friends(id+1), Other, Disconnected] {
            assert!(run(Some(id), Some(scope), &[send], &[bad, Friends(id), Feedback]).is_err());
        }
        assert!(run(Some(id), Some(scope), &[send], &[News(id), Friends(id), Other]).is_err());
        assert!(verify_frame::<u8>(None, None, &[], 0, || Disconnected).is_err());
        assert!(verify_frame::<u8>(None, None, &[], 0, || Feedback).is_err());
    }
}

pub(super) fn prepare(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, app: AppId, candidate: bool) {
    reconcile(bp, f.app, ui.ctx());
    if candidate && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && bp.detail_compat_feedback.is_none()
        && let Some(scope) = Scope::current(bp, f.app, ui.ctx(), app)
        && let Some((view, command)) = f.app.state.open_compatibility_feedback(app)
    {
        #[cfg(test)]
        let opening = detail_discovery_probe::before(ui.ctx(), scope, &view, &command);
        bp.detail_compat_feedback = Some(DetailVisit::new(scope, view));
        f.app.client.send(command);
        #[cfg(test)]
        detail_discovery_probe::after(opening);
    }
    if let Some(mut visit) = bp.detail_compat_feedback.take() {
        if !candidate || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99 {
            let same_visit = Scope::detail(bp, f.app, ui.ctx(), app) == Some(visit.scope)
                && (candidate || bp.steam_detail_tab != DetailTab::Activity);
            visit.suspend_detail_discovery(same_visit, same_visit && candidate);
        } else if feedback_ui_clear(ui) {
            let live = Scope::current(bp, f.app, ui.ctx(), app);
            visit.show_detail_discovery_unavailable(live);
            visit.show_unverified(live);
            visit.poll_detail(bp, &f.app.state, ui.ctx());
        }
        bp.detail_compat_feedback = Some(visit);
    }
}
/// Only the live detail host calls this after painting all competing actions.
pub(super) fn finish(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, allow: bool, competing: bool) {
    let Some(mut visit) = bp.detail_compat_feedback.take() else { return; };
    let intent = visit.intent.take();
    // Competing detail navigation dispatches after this function. Revoke
    // now, not a frame later when the newly opened layer already owns input.
    if competing || Scope::current(bp, f.app, ui.ctx(), visit.scope.app) != Some(visit.scope) {
        let same_visit = Scope::detail(bp, f.app, ui.ctx(), visit.scope.app) == Some(visit.scope);
        let interrupted = !competing && same_visit && bp.steam_detail_tab == DetailTab::Activity;
        #[cfg(test)]
        let retirement = if competing {
            visit.view.as_ref().and_then(|view|
                detail_discovery_probe::before_competing(ui.ctx(), visit.scope, view))
        } else { None };
        visit.suspend_detail_discovery(same_visit, interrupted);
        #[cfg(test)]
        detail_discovery_probe::after_competing(retirement,
            visit.view.is_none() && visit.detail_discovery == DetailDiscovery::Finished);
        bp.detail_compat_feedback = Some(visit);
        return;
    }
    let permitted = allow && feedback_ui_clear(ui);
    if finish_feedback_paint(&mut visit.presented, permitted, ui.ctx()) {
        let live = Scope::current(bp, f.app, ui.ctx(), visit.scope.app);
        if let Some(intent) = intent {
            let revision = visit.revision;
            visit.poll_detail(bp, &f.app.state, ui.ctx());
            if visit.revision == revision && !handle_detail_exit(bp, &mut visit, intent) {
                apply_current_intent(bp, f, &mut visit, intent, revision, live);
            }
            ui.ctx().request_repaint();
        } else if !bp.recording_fresh_a && !ui.ctx().input(|i|
            i.pointer.any_down() || i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space))
            && let Some(command) = visit.recover_detail_discovery(&f.app.state, live)
        {
            // Wait until every competing navigation action and the neutral
            // input fence have been checked. This is one fresh READ, no SET.
            f.app.client.send(command);
            ui.ctx().request_repaint();
        }
    }
    bp.detail_compat_feedback = Some(visit);
}

fn apply_current_intent(bp: &mut BigPicture, f: &mut Frame<'_>, visit: &mut DetailVisit, intent: Intent, revision: u64, live: Option<Scope>) {
    if live != Some(visit.scope) { return; }
    if intent == Intent::EditReasons {
        edit_reasons(bp, visit);
        return;
    }
    let command = if intent == Intent::Retry {
        // Only reached after the host's exact-live scope and freshly painted
        // input checks, and a fresh poll of the terminal event.
        visit.recheck(&f.app.state, live)
    } else {
        visit.apply(&f.app.state, intent)
    };
    if let Some(command) = command { f.app.client.send(command); }
    if visit.revision != revision && visit.stage != Stage::Hidden {
        let index = match intent { Intent::Toggle(index) => index, _ => 0 };
        let next = visit.controls().get(index).map(|(_, _, action)| visit.action_row_id(index, *action));
        retire_feedback_press(bp, next);
    }
}
fn retire_feedback_press(bp: &mut BigPicture, target: Option<Id>) {
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    if let Some(target) = target { bp.focus.redirect_direction(target); }
    else { bp.focus.current = None; }
    bp.preferred = target;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialDiscovery {
    Pending,
    Interrupted,
    Finished,
}

/// Properties discovers a rail capability, not permission to submit.
/// Only an interrupted initial discovery can be repeated automatically.
pub(crate) struct PropertiesVisit {
    flow: DetailVisit,
    eligible: bool,
    selected: bool,
    blocked: bool,
    surface_clear: bool,
    initial_discovery: InitialDiscovery,
}
impl PropertiesVisit {
    fn observe_initial_discovery(&mut self, ctx: &egui::Context) {
        if self.initial_discovery != InitialDiscovery::Pending { return; }
        self.initial_discovery = match self.flow.event {
            Event::Loading => return,
            Event::Failed(Error::Unavailable | Error::Busy | Error::Expired) | Event::Cancelled
                if !self.flow.offered && !self.flow.unverified => {
                    ctx.request_repaint();
                    InitialDiscovery::Interrupted
                }
            _ => InitialDiscovery::Finished,
        };
    }
    fn recover_initial_discovery(
        &mut self, state: &client::State, live: Option<Scope>,
    ) -> Option<client::Command> {
        if self.initial_discovery != InitialDiscovery::Interrupted
            || self.eligible || self.selected || self.flow.offered || self.flow.unverified
            || self.flow.view.is_some() || self.flow.stage != Stage::Hidden
            || live != Some(self.flow.scope)
        {
            return None;
        }
        let command = self.reopen(state, live)?;
        self.initial_discovery = InitialDiscovery::Finished;
        Some(command)
    }
    fn withdraw(&mut self) { self.flow.withdraw(); }
    fn block(&mut self, bp: &mut BigPicture) { self.suspend(bp, false); }
    fn suspend(&mut self, bp: &mut BigPicture, offline_same_tab: bool) {
        if self.blocked {
            if !offline_same_tab { self.flow.draft = None; }
            return;
        }
        let draft = if offline_same_tab && !self.flow.unverified && self.flow.view.is_some()
            && observed(self.flow.event).is_some_and(|seen| Host::Properties.accepts(seen))
        {
            match self.flow.stage {
                Stage::Reasons(bits) => Some(choice_for_reasons(bits)),
                Stage::Confirm(choice) => Some(choice),
                // A fresh eligible read may show a retained local draft on
                // the Offer again. Another link interruption in the same
                // visit does not erase that choice or turn it into consent.
                Stage::Offer => self.flow.draft,
                _ => None,
            }
        } else { None };
        let focus = self.flow.owns_focus(bp.focus.current);
        let initial_loading = self.initial_discovery == InitialDiscovery::Pending
            && self.flow.event == Event::Loading;
        self.withdraw();
        if initial_loading && !self.flow.unverified {
            self.initial_discovery = InitialDiscovery::Interrupted;
        }
        if !self.flow.unverified { self.flow.draft = draft; }
        self.blocked = true;
        if focus || self.selected { retire_feedback_press(bp, None); }
    }
    fn offline_draft(&self) -> Option<String> {
        self.blocked.then(|| self.flow.draft_label()).flatten().map(|draft| {
            format!("{}\n{draft}", t!("Your optional draft stays local and is not submitted."))
        })
    }
    fn reopen(&mut self, state: &client::State, live: Option<Scope>) -> Option<client::Command> {
        if live != Some(self.flow.scope) || !self.flow.scope.owns_client(state) { return None; }
        if self.flow.unverified {
            self.flow.dismissed = false;
            self.flow.show_unverified(live);
            self.blocked = false;
            return self.flow.recheck(state, live);
        }
        if !self.blocked && can_recheck(self.flow.stage, self.flow.event) {
            return self.flow.recheck(state, live);
        }
        if !(self.blocked || self.flow.view.is_none()
            || matches!(self.flow.event, Event::Failed(_) | Event::Cancelled)) { return None; }
        let draft = self.blocked.then_some(self.flow.draft).flatten();
        let revision = self.flow.revision.wrapping_add(1);
        self.withdraw();
        // A withdrawal can discover a SET already on the wire.
        if self.flow.unverified { return None; }
        let (view, command) = state.open_compatibility_feedback(self.flow.scope.app)?;
        self.flow = DetailVisit::for_host(self.flow.scope, view, Host::Properties);
        self.flow.revision = revision;
        self.flow.draft = draft;
        self.blocked = false;
        Some(command)
    }
    fn offered(&self, active: bool) -> bool {
        // An already displayed tab can show an honest terminal or offline
        // readout. Do not advertise a lost capability on the other tabs.
        (self.eligible && !self.blocked) || (active && self.selected)
    }
    fn poll(&mut self, bp: &mut BigPicture, state: &client::State, ctx: &egui::Context) {
        self.update_rows(bp, ctx, |flow| flow.poll(state, ctx));
    }

    fn update_rows(
        &mut self, bp: &mut BigPicture, ctx: &egui::Context, update: impl FnOnce(&mut DetailVisit),
    ) {
        let stage = self.flow.stage;
        let event = self.flow.event;
        let was_unverified = self.flow.unverified;
        let revision = self.flow.revision;
        let old_rows = self.flow.controls();
        let old_focus = if self.selected {
            old_rows.iter().enumerate().find_map(|(index, (_, _, action))|
                (bp.focus.current == Some(self.flow.action_row_id(index, *action))).then_some(*action))
        } else { None };
        update(&mut self.flow);
        self.observe_initial_discovery(ctx);
        if self.flow.unverified {
            self.eligible = false;
        } else if let Some(seen) = observed(self.flow.event) {
            self.eligible = Host::Properties.accepts(seen);
        } else if self.flow.event == Event::Failed(Error::NotEligible) {
            self.eligible = false;
        }
        let rows = self.flow.controls();
        // An in-flight and a verified result can both show only Close.
        // A press witnessed on the former must not dismiss the new receipt.
        if old_rows != rows || self.flow.revision != revision || was_unverified != self.flow.unverified
            || self.flow.result_receipt_changed(stage, event)
        {
            if self.flow.revision == revision { self.flow.retire_rows(); }
            if let Some(old_focus) = old_focus {
                // Match the action, not the old ordinal: Retry can move Close.
                // A completed recheck returns focus to the newly available review.
                let index = if stage == Stage::Rechecking && self.flow.stage == Stage::Offer { 0 }
                    else { rows.iter().position(|(_, _, action)| *action == old_focus).unwrap_or(0) };
                let next = rows.get(index)
                    .map(|(_, _, action)| self.flow.action_row_id(index, *action))
                    .unwrap_or_else(|| GamePropertiesTab::Feedback.id());
                retire_feedback_press(bp, Some(next));
            }
        }
    }
}
fn reconcile_properties(bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return; };
    if Scope::properties(bp, app, ctx, visit.flow.scope.app) != Some(visit.flow.scope) {
        visit.block(bp);
        return;
    }
    if !properties_live(bp, app, ctx, visit.flow.scope) {
        let offline_same_tab = !app.state.online() && visit.selected
            && bp.manage.property_tab == GamePropertiesTab::Feedback
            && properties_visible(bp, app, ctx, visit.flow.scope);
        visit.suspend(bp, offline_same_tab);
    }
    bp.properties_compat_feedback = Some(visit);
}
pub(super) fn pause_properties(bp: &mut BigPicture) {
    if let Some(mut visit) = bp.properties_compat_feedback.take() {
        visit.surface_clear = false;
        visit.block(bp);
        bp.properties_compat_feedback = Some(visit);
    }
}
fn feedback_ui_clear(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
}
// An opt-in probe on the fixture's original actor queue. Only these two
// producers call View::open (directly or via recover_initial_discovery).
// The enum also carries writes: never treat its discriminant as read authority.
#[cfg(test)]
pub(super) mod discovery_probe {
    use super::{AppId, Scope};
    use std::sync::{Arc, Mutex, Weak};
    use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Origin { First, Recover }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Read {
        pub origin: Origin, pub app: AppId, pub owner: model::SteamId,
        pub login: u64, pub launch: u64, pub visit: u64,
        pub viewport: egui::ViewportId, pub frame: u64,
    }

    struct Tape {
        rx: UnboundedReceiver<client::Command>,
        sends: Vec<(Read, usize, usize)>,
        verified: (usize, usize), // first, recovered
    }
    #[derive(Clone)]
    pub struct Probe(Arc<Mutex<Tape>>);

    impl Probe {
        pub fn install(ctx: &egui::Context, rx: UnboundedReceiver<client::Command>) -> Self {
            let probe = Self(Arc::new(Mutex::new(Tape { rx, sends: Vec::new(), verified: (0, 0) })));
            ctx.data_mut(|d| d.insert_temp(egui::Id::new("m39h-properties-discovery-probe"), Arc::downgrade(&probe.0)));
            probe
        }

        pub fn verified_counts(&self) -> (usize, usize) { self.0.lock().unwrap().verified }

        // Called after consuming the egui frame, before the next input. No
        // filtering/draining; every unexpected source, position or command fails.
        pub fn check(&self, expected: Option<Read>) -> Result<(), &'static str> {
            let mut tape = self.0.lock().unwrap();
            let Tape { rx, sends, verified } = &mut *tape;
            verify_frame(expected, sends, rx.len(), || match rx.try_recv() {
                Ok(client::Command::CompatibilityFeedback(_)) => Entry::Feedback,
                Ok(_) => Entry::Other,
                Err(TryRecvError::Empty) => Entry::Empty,
                Err(TryRecvError::Disconnected) => Entry::Disconnected,
            })?;
            if let Some((read, _, _)) = sends.pop() {
                match read.origin { Origin::First => verified.0 += 1, Origin::Recover => verified.1 += 1 }
            }
            Ok(())
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Entry { Feedback, Other, Empty, Disconnected }

    // The queue kind alone cannot distinguish READ from SET. Require exactly
    // the prescribed read-only sender, its actual queue slot, and no residue.
    fn verify_frame<R: Copy + Eq>(
        expected: Option<R>, sends: &[(R, usize, usize)], queued: usize,
        mut receive: impl FnMut() -> Entry,
    ) -> Result<(), &'static str> {
        match expected {
            Some(read) if sends != [(read, 0, 1)] || queued != 1 =>
                return Err("missing, duplicate, out-of-scope or uncorrelated discovery"),
            Some(_) if receive() != Entry::Feedback => return Err("wrong discovery command"),
            None if !sends.is_empty() || queued != 0 => return Err("unexpected actor command"),
            _ => {}
        }
        if receive() != Entry::Empty { return Err("actor not connected and empty"); }
        Ok(())
    }

    #[test]
    fn m39h_updates_actor_frame_rejects_unexpected_and_duplicate_commands() {
        use Entry::{Disconnected, Empty, Feedback, Other};
        let read = (43u64, 7, 19); // frame, app, visit
        let witness = (read, 0, 1);
        let run = |expected, sends: &[_], queue: &[Entry]| {
            let mut it = queue.iter().copied();
            verify_frame(expected, sends, queue.len(), || it.next().unwrap_or(Empty))
        };
        assert!(run(None, &[], &[]).is_ok());
        assert!(run(Some(read), &[witness], &[Feedback]).is_ok());
        assert!(run(None, &[], &[Other]).is_err());
        assert!(run(None, &[], &[Feedback]).is_err()); // same enum, wrong sender
        assert!(run(Some(read), &[], &[Feedback]).is_err());
        assert!(run(Some(read), &[witness], &[]).is_err());
        assert!(run(Some(read), &[witness], &[Other]).is_err());
        assert!(run(Some(read), &[witness], &[Feedback, Feedback]).is_err());
        assert!(run(Some(read), &[witness, witness], &[Feedback, Feedback]).is_err());
        assert!(run(Some(read), &[(read, 1, 1)], &[Feedback]).is_err()); // unrelated queued item
        assert!(run(Some(read), &[(read, 0, 0)], &[Feedback]).is_err()); // later replacement
        assert!(run(Some(read), &[((42, 7, 19), 0, 1)], &[Feedback]).is_err()); // stale frame
        assert!(run(Some(read), &[((43, 8, 19), 0, 1)], &[Feedback]).is_err()); // wrong game
        assert!(run(Some(read), &[((43, 7, 18), 0, 1)], &[Feedback]).is_err()); // retired visit
        assert!(verify_frame::<u8>(None, &[], 0, || Disconnected).is_err());
    }

    pub(super) fn before(ctx: &egui::Context, origin: Origin, scope: Scope) -> Option<(Probe, Read, usize)> {
        let weak = ctx.data(|d| d.get_temp::<Weak<Mutex<Tape>>>(egui::Id::new("m39h-properties-discovery-probe")))?;
        let probe = Probe(weak.upgrade()?);
        let prior = probe.0.lock().unwrap().rx.len();
        let read = Read { origin, app: scope.app, owner: scope.owner, login: scope.login,
            launch: scope.launch, visit: scope.visit, viewport: scope.viewport,
            frame: ctx.cumulative_frame_nr() };
        Some((probe, read, prior))
    }

    pub(super) fn after(pending: Option<(Probe, Read, usize)>) {
        if let Some((probe, read, prior)) = pending {
            let mut tape = probe.0.lock().unwrap();
            let after = tape.rx.len();
            tape.sends.push((read, prior, after));
        }
    }
}
pub(super) fn prepare_properties(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, app: AppId, allowed: bool) -> bool {
    reconcile_properties(bp, f.app, ui.ctx());
    if !allowed || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99 { pause_properties(bp); }
    if allowed && feedback_ui_clear(ui) && bp.properties_compat_feedback.is_none()
        && let Some(scope) = Scope::properties(bp, f.app, ui.ctx(), app)
        && properties_live(bp, f.app, ui.ctx(), scope)
        && let Some((view, command)) = f.app.state.open_compatibility_feedback(app)
    {
        bp.properties_compat_feedback = Some(PropertiesVisit {
            flow: DetailVisit::for_host(scope, view, Host::Properties),
            eligible: false, selected: false, blocked: false, surface_clear: true,
            initial_discovery: InitialDiscovery::Pending,
        });
        #[cfg(test)]
        let pending = discovery_probe::before(ui.ctx(), discovery_probe::Origin::First, scope);
        f.app.client.send(command); // read-only discovery, no choice or write
        #[cfg(test)]
        discovery_probe::after(pending);
    }
    let active = bp.manage.property_tab == GamePropertiesTab::Feedback;
    let scope = Scope::properties(bp, f.app, ui.ctx(), app);
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return false; };
    let eligible = visit.eligible;
    visit.surface_clear = allowed && feedback_ui_clear(ui);
    // An interrupted first read never created a visible tab from which to retry.
    // Reopen only the current clear, online, non-Feedback surface, at most once.
    if visit.surface_clear && !active && scope == Some(visit.flow.scope)
        && properties_live(bp, f.app, ui.ctx(), visit.flow.scope)
        && let Some(command) = visit.recover_initial_discovery(&f.app.state, scope)
    {
        #[cfg(test)]
        let pending = discovery_probe::before(ui.ctx(), discovery_probe::Origin::Recover, visit.flow.scope);
        f.app.client.send(command); // fresh READ only; old View and input were revoked
        #[cfg(test)]
        discovery_probe::after(pending);
    }
    if visit.surface_clear && active && visit.selected && visit.flow.unverified
        && properties_live(bp, f.app, ui.ctx(), visit.flow.scope)
    {
        visit.flow.show_unverified(scope);
        if !visit.flow.dismissed { visit.blocked = false; }
    }
    if visit.surface_clear && scope == Some(visit.flow.scope) && !visit.blocked {
        visit.poll(bp, &f.app.state, ui.ctx());
    }
    if eligible != visit.eligible {
        // Tab count can change rail pitch. Never carry a held input across it.
        let focus = bp.focus.current;
        retire_feedback_press(bp, focus);
    }
    let offered = scope == Some(visit.flow.scope) && (visit.offered(active)
        || ((visit.eligible || visit.flow.unverified)
            && properties_live(bp, f.app, ui.ctx(), visit.flow.scope)));
    bp.properties_compat_feedback = Some(visit);
    offered
}
pub(super) fn properties_tab(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, active: bool, reopen: bool) {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return; };
    let scope = visit.flow.scope;
    if !active && visit.selected {
        visit.withdraw();
        let rail = bp.manage.property_tab.id();
        retire_feedback_press(bp, Some(rail));
    } else if active && (!visit.selected || reopen)
        && visit.surface_clear && feedback_ui_clear(ui) && properties_live(bp, f.app, ui.ctx(), scope)
        && let Some(command) = visit.reopen(&f.app.state, Some(scope))
    {
        retire_feedback_press(bp, Some(GamePropertiesTab::Feedback.id()));
        f.app.client.send(command); // explicit fresh read, never a write
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    } else if active && visit.selected
        && matches!(visit.flow.stage, Stage::Reasons(_) | Stage::Confirm(_))
        && bp.focus.current.is_some_and(|id| !visit.flow.stage_owns_focus(id))
    {
        // Retreat to the rail/header also invalidates the reviewed choice.
        visit.withdraw();
        let focus = bp.focus.current;
        retire_feedback_press(bp, focus);
    }
    visit.selected = active;
    bp.properties_compat_feedback = Some(visit);
}
fn properties_status(online: bool, unverified: bool, event: Event) -> Vec<&'static str> {
    if !online {
        let mut lines = vec![t!("Offline")];
        if unverified { lines.extend(result_label(Event::Failed(Error::Unverified))); }
        lines
    } else if unverified {
        result_label(Event::Failed(Error::Unverified)).into_iter().collect()
    } else {
        vec![match event {
            Event::Loading => t!("Loading…"),
            Event::Ready(State { eligible: None, .. }) => t!("Unknown"),
            _ => properties_result_label(event).unwrap_or(t!("Feedback unavailable.")),
        }]
    }
}
pub(super) fn paint_properties(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, app: AppId, area: Rect, clip: Rect, s: f32) -> f32 {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return 0.0; };
    let scope_ok = Scope::properties(bp, f.app, ui.ctx(), app) == Some(visit.flow.scope);
    let visible = scope_ok && visit.selected && visit.surface_clear
        && properties_visible(bp, f.app, ui.ctx(), visit.flow.scope);
    let active = visible && !visit.blocked && feedback_ui_clear(ui) && f.app.state.online();
    let height = if active && visit.flow.stage != Stage::Hidden {
        visit.flow.paint(bp, ui, app, area, clip, s, active)
    } else {
        paint_properties_readout(&visit, ui, area, clip, s, f.app.state.online(), visible)
    };
    bp.properties_compat_feedback = Some(visit);
    height
}
fn paint_properties_readout(visit: &PropertiesVisit, ui: &Ui, area: Rect, clip: Rect, s: f32, online: bool, visible: bool) -> f32 {
    let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let mut y = area.top();
    for message in properties_status(online, visible && visit.flow.unverified,
        if visible && !visit.blocked { visit.flow.event } else { Event::Cancelled }) {
        let ink = wrapped(&painter, message, ui::widgets::font(18.0 * s), area.width(), SpPalette::HIGH_EMPHASIS);
        painter.galley(pos2(area.left(), y), ink.clone(), SpPalette::HIGH_EMPHASIS);
        y += ink.size().y + 8.0 * s;
    }
    if visible && let Some(draft) = visit.offline_draft() {
        let ink = wrapped(&painter, &draft, ui::widgets::font(16.0 * s), area.width(), SpPalette::GREYNEUTRAL_12);
        painter.galley(pos2(area.left(), y), ink.clone(), SpPalette::GREYNEUTRAL_12);
        y += ink.size().y + 8.0 * s;
    }
    y - area.top()
}
pub(super) fn finish_properties(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>) {
    reconcile_properties(bp, f.app, ui.ctx());
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return; };
    let intent = visit.flow.intent.take();
    let live = properties_live(bp, f.app, ui.ctx(), visit.flow.scope).then_some(visit.flow.scope);
    let permitted = live.is_some() && visit.selected && !visit.blocked && visit.surface_clear && feedback_ui_clear(ui)
        && bp.manage.property_tab == GamePropertiesTab::Feedback;
    if finish_feedback_paint(&mut visit.flow.presented, permitted, ui.ctx()) && let Some(intent) = intent {
        let revision = visit.flow.revision;
        visit.poll(bp, &f.app.state, ui.ctx());
        if visit.flow.revision == revision {
            if intent == Intent::Close {
                visit.flow.dismissed = visit.flow.unverified;
                visit.withdraw();
                retire_feedback_press(bp, Some(GamePropertiesTab::Feedback.id()));
            } else { apply_current_intent(bp, f, &mut visit.flow, intent, revision, live); }
        }
        ui.ctx().request_repaint();
    }
    bp.properties_compat_feedback = Some(visit);
}
fn consume_properties_back(bp: &mut BigPicture) -> bool {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return false; };
    let owns = properties_uncovered(bp) && visit.selected && !visit.blocked
        && bp.page() == Page::GameManage(visit.flow.scope.app) && bp.page_focus_epoch == visit.flow.scope.visit
        && bp.manage.property_tab == GamePropertiesTab::Feedback
        && visit.flow.has_back_surface(bp.focus.current)
        && matches!(visit.flow.stage, Stage::Reasons(_) | Stage::Confirm(_) | Stage::Rechecking | Stage::Result);
    if owns && !edit_reasons(bp, &mut visit.flow) {
        visit.flow.dismissed = visit.flow.unverified;
        visit.withdraw();
        retire_feedback_press(bp, Some(GamePropertiesTab::Feedback.id()));
    }
    bp.properties_compat_feedback = Some(visit);
    owns
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Construct BigPicture in an isolated non-inlined frame and keep only the
    /// heap pointer on test stacks so unoptimized ARM64 debug frames never
    /// accumulate multiple ~hundred-KiB BigPicture locals or tuple return slots.
    #[inline(never)]
    fn boxed_bigpicture() -> Box<BigPicture> {
        Box::new(BigPicture::default())
    }

    #[inline(never)]
    fn boxed_client_state() -> Box<client::State> {
        Box::new(client::State::default())
    }

    #[inline(never)]
    fn property_fixture() -> (Box<BigPicture>, Box<client::State>, PropertiesVisit) {
        let mut state = boxed_client_state();
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let mut bp = boxed_bigpicture();
        bp.stack.push(Page::GameManage(42));
        bp.page_focus_epoch = 11;
        bp.manage.property_tab = GamePropertiesTab::Feedback;
        let scope = Scope { owner: 1, launch: 7, login: 10, app: 42, visit: 11,
            viewport: egui::ViewportId::ROOT };
        let (view, opening) = state.open_compatibility_feedback(42).unwrap();
        drop(opening); // All tests discard the real read command; no network.
        let flow = DetailVisit::for_host(scope, view, Host::Properties);
        (bp, state, PropertiesVisit { flow, eligible: true, selected: true, blocked: false,
            surface_clear: true, initial_discovery: InitialDiscovery::Finished })
    }

    #[inline(never)]
    fn detail_fixture() -> (Box<BigPicture>, Box<client::State>, DetailVisit) {
        let (mut bp, state, visit) = property_fixture();
        bp.stack.pop();
        bp.stack.push(Page::Game(42));
        bp.steam_detail_tab = DetailTab::Activity;
        let mut flow = visit.flow;
        flow.host = Host::Detail;
        flow.event = Event::Ready(State { prompt: Some(true), eligible: Some(true), existing: None });
        flow.offered = true;
        flow.set_stage(Stage::Offer);
        (bp, state, flow)
    }

    fn witnessed(id: Id) -> RowProof {
        RowProof { id, rect: Rect::from_min_size(pos2(20.0, 120.0), vec2(240.0, 48.0)) }
    }

    #[test]
    fn w53_detail_feedback_back_uses_current_row_or_editor_ownership() {
        let (mut bp, _, mut flow) = detail_fixture();
        let offer = flow.action_row_id(0, Intent::Agree);
        // Some other row is fully visible, but the focused offer row is clipped.
        flow.current_rows = vec![witnessed(flow.action_row_id(1, Intent::Disagree))];
        flow.visible = true;
        flow.opener = Some(DetailTab::Activity.id());
        bp.detail_compat_feedback = Some(flow);
        bp.focus.current = Some(DetailTab::Activity.id());
        assert!(!consume_back(&mut bp), "the passive offer is not a parent-page Back owner");
        assert_eq!(bp.focus.current, Some(DetailTab::Activity.id()));
        bp.focus.current = Some(offer);
        assert!(!consume_back(&mut bp), "another visible row cannot own a clipped row's Back");

        let visit = bp.detail_compat_feedback.as_mut().unwrap();
        visit.set_stage(Stage::Reasons(1));
        visit.intent = Some(Intent::ReviewReasons);
        assert!(consume_back(&mut bp));
        let closed = bp.detail_compat_feedback.as_ref().unwrap();
        assert!(closed.stage == Stage::Hidden && closed.intent.is_none() && closed.view.is_none());
        assert!(!consume_back(&mut bp));

        let (mut direct, _, mut offer_flow) = detail_fixture();
        direct.stack.insert(0, Page::Tab(crate::bigpicture::Tab::Library));
        let offer = offer_flow.action_row_id(0, Intent::Agree);
        offer_flow.current_rows = vec![witnessed(offer)];
        offer_flow.visible = true;
        direct.detail_compat_feedback = Some(offer_flow);
        direct.focus.current = Some(offer);
        assert!(consume_back(&mut direct), "a fully visible focused offer can dismiss itself");
        direct.back(0.0);
        assert!(direct.page() == Page::Tab(crate::bigpicture::Tab::Library));

        let (mut passive, _, mut offer_flow) = detail_fixture();
        passive.stack.insert(0, Page::Tab(crate::bigpicture::Tab::Library));
        offer_flow.current_rows = vec![witnessed(offer_flow.action_row_id(0, Intent::Agree))];
        offer_flow.visible = true;
        passive.detail_compat_feedback = Some(offer_flow);
        passive.focus.current = Some(DetailTab::Activity.id());
        passive.back(0.0);
        assert!(passive.page() == Page::Tab(crate::bigpicture::Tab::Library));
    }

    #[test]
    fn w53_feedback_review_back_preserves_only_local_reason_draft() {
        let choice = choice_for_reasons(0b0_1100);
        let (mut bp, state, mut flow) = detail_fixture();
        assert!(flow.controls().iter().any(|(_, _, action)| *action == Intent::Later));
        assert!(flow.controls().iter().any(|(_, _, action)| *action == Intent::Ignore));
        assert!(flow.apply(&state, Intent::Ignore).is_none(), "a projected event cannot mint a real review");
        assert!(handle_detail_exit(&mut bp, &mut flow, Intent::Later));
        assert!(flow.view.is_none() && flow.review.is_none() && flow.stage == Stage::Hidden);

        for host in [Host::Detail, Host::Properties] {
            let (mut bp, mut state, mut props) = property_fixture();
            props.flow.host = host;
            if host == Host::Detail {
                bp.stack.pop();
                bp.stack.push(Page::Game(42));
                bp.steam_detail_tab = DetailTab::Activity;
            }
            let v = &mut props.flow;
            v.event = Event::Ready(State { prompt: Some(true), eligible: Some(true), existing: None });
            v.visible = true;
            v.set_stage(Stage::Confirm(choice));
            let old_confirm = v.action_row_id(0, Intent::Confirm);
            v.intent = Some(Intent::Confirm);
            assert!(v.controls().iter().any(|(_, _, action)| *action == Intent::EditReasons));
            assert!(edit_reasons(&mut bp, v), "the explicit edit action preserves choices");
            assert!(v.stage == Stage::Reasons(0b0_1100) && v.view.is_some() && v.draft.is_none());
            assert_ne!(v.action_row_id(0, Intent::Confirm), old_confirm);

            v.set_stage(Stage::Confirm(choice));
            v.intent = Some(Intent::Confirm);
            match host {
                Host::Detail => bp.detail_compat_feedback = Some(props.flow),
                Host::Properties => bp.properties_compat_feedback = Some(props),
            }
            assert!(consume_back(&mut bp), "this same editor also owns B/Esc on review");
            let v = match host {
                Host::Detail => bp.detail_compat_feedback.as_mut().unwrap(),
                Host::Properties => &mut bp.properties_compat_feedback.as_mut().unwrap().flow,
            };
            assert!(v.stage == Stage::Reasons(0b0_1100) && v.view.is_some());
            assert!(v.review.is_none() && v.draft.is_none() && v.intent.is_none() && v.presented.is_none());
            assert_eq!(bp.focus.current, Some(v.action_row_id(REASONS.len(), Intent::ReviewReasons)));
            assert!(v.apply(&state, Intent::Confirm).is_none());
            assert!(v.apply(&state, Intent::ReviewReasons).is_none());
            assert!(v.review.is_none(), "the real View has no verified response");
            state.steam_id = 2;
            v.poll(&state, &egui::Context::default());
            assert!(v.draft.is_none() && v.review.is_none() && v.stage != Stage::Reasons(0b0_1100));
        }
    }

    #[test]
    fn w53_detail_feedback_async_retry_keeps_close_focus_without_replay() {
        let context = egui::Context::default();
        let confirmed = State { prompt: None, eligible: Some(true), existing: Some(Opinion::Agree) };
        for (outcome, close_index) in [
            (Event::Failed(Error::Rejected(15)), 1),
            (Event::Failed(Error::Busy), 1),
            (Event::Failed(Error::Unverified), 1),
            (Event::ConfirmedOpinion(confirmed), 0),
        ] {
            for keep_outside in [false, true] {
                let (mut bp, state, mut flow) = detail_fixture();
                flow.set_stage(Stage::Result);
                flow.event = Event::Submitting;
                let close = flow.action_row_id(0, Intent::Close);
                let outside = DetailTab::Activity.id();
                bp.focus.current = Some(if keep_outside { outside } else { close });
                flow.current_rows = vec![witnessed(close)];
                flow.presented = Some(Presented { frame: 9, rows: flow.current_rows.clone() });
                flow.intent = Some(Intent::Close);
                flow.update_detail_rows(&mut bp, |v| v.project_event(outcome, &context));
                let expected = flow.action_row_id(close_index, Intent::Close);
                assert_ne!(close, expected, "the prior press must not survive a receipt");
                assert_eq!(bp.focus.current, Some(if keep_outside { outside } else { expected }));
                assert!(flow.intent.is_none() && flow.presented.is_none());
                let scaled = RowProof { id: expected, rect: witnessed(expected).rect.expand(24.0) };
                assert!(!continuing(flow.presented.as_ref(), 10, &[scaled]));
                assert_eq!(flow.controls().iter().any(|(_, _, i)| *i == Intent::Retry), close_index == 1);
                assert!(flow.apply(&state, Intent::Confirm).is_none());
            }
        }
    }

    #[test]
    fn m44d_properties_late_receipt_retires_old_close_even_when_rows_match() {
        let ctx = egui::Context::default();
        let seen = State { prompt: Some(false), eligible: Some(true), existing: Some(Opinion::Agree) };
        for received in [Event::ConfirmedOpinion(seen), Event::AlreadyRecordedOpinion(seen)] {
            for focus_in_result in [true, false] {
                let (mut bp, _, mut visit) = property_fixture();
                visit.flow.event = Event::Submitting;
                visit.flow.set_stage(Stage::Result);
                let rows = visit.flow.controls();
                let close = visit.flow.action_row_id(0, Intent::Close);
                let rail = GamePropertiesTab::Feedback.id();
                let before = visit.flow.revision;
                visit.flow.visible = true;
                visit.flow.current_rows = vec![witnessed(close)];
                visit.flow.presented = Some(Presented { frame: 8, rows: visit.flow.current_rows.clone() });
                visit.flow.intent = Some(Intent::Close);
                bp.focus.current = Some(if focus_in_result { close } else { rail });
                // The same update/retirement runs whether the mailbox is polled
                // before paint or between paint and the final intent gate.
                visit.update_rows(&mut bp, &ctx, |flow| flow.project_event(received, &ctx));
                assert!(visit.flow.event == received && visit.flow.stage == Stage::Result);
                assert_eq!(visit.flow.controls(), rows, "this transition has identical Close rows");
                let fresh_close = visit.flow.action_row_id(0, Intent::Close);
                assert_ne!(before, visit.flow.revision, "finish_properties must reject the old revision");
                assert_ne!(fresh_close, close);
                assert!(visit.flow.presented.is_none() && visit.flow.intent.is_none());
                assert_eq!(bp.focus.current, Some(if focus_in_result { fresh_close } else { rail }));
                let revision = visit.flow.revision;
                visit.update_rows(&mut bp, &ctx, |flow| flow.project_event(received, &ctx));
                assert_eq!(revision, visit.flow.revision, "early receipt is not retired again on repoll");
            }
        }
    }

    #[test]
    fn w52_store_feedback_recheck_is_explicit_read_and_retires_old_review_and_target() {
        for host in [Host::Detail, Host::Properties] {
            let (_, state, properties) = property_fixture();
            let scope = properties.flow.scope;
            let mut v = properties.flow;
            v.host = host;
            let opener = Id::new("synthetic-opener");
            v.opener = Some(opener);
            v.stage = Stage::Result;
            let close = v.action_row_id(0, Intent::Close);
            assert_ne!(close, v.action_row_id(0, Intent::Retry));
            for error in [Error::Unverified, Error::Expired, Error::NotEligible, Error::AlreadyHandled] {
                v.event = Event::Failed(error);
                assert!(v.controls().iter().all(|(_, _, action)| *action != Intent::Retry));
                assert!(v.recheck(&state, Some(scope)).is_none());
            }
            v.event = Event::Failed(Error::Changed);
            assert!(v.controls().iter().any(|(_, _, action)| *action == Intent::Retry));
            let read = v.recheck(&state, Some(scope)).expect("synthetic read only");
            drop(read);
            assert!(v.scope == scope && v.host == host);
            assert!(v.stage == Stage::Rechecking);
            assert_eq!(v.opener, Some(opener));
            assert!(v.event == Event::Loading && v.review.is_none() && !v.offered);
            assert!(v.intent.is_none() && v.presented.is_none());
            assert!(v.recheck(&state, Some(scope)).is_none());
            assert!(v.apply(&state, Intent::Confirm).is_none());
            v.project_event(Event::Failed(Error::Unverified), &egui::Context::default());
            assert!(v.unverified && v.draft.is_none() && v.review.is_none());
            assert!(v.recheck(&state, Some(Scope { login: scope.login + 1, ..scope })).is_none());
            let offline = boxed_client_state();
            v.stage = Stage::Result;
            v.event = Event::Failed(Error::Busy);
            assert!(v.recheck(&offline, Some(scope)).is_none());
        }
    }

    fn feedback_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        events: Vec<egui::Event>,
        mut draw: impl FnMut(&mut egui::Ui, Rect, Rect),
    ) -> String {
        const WIDTH: f32 = 960.0;
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH, 800.0));
        let area = Rect::from_min_size(pos2(260.0, 44.0), vec2(300.0, 1.0));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(viewport), events, ..Default::default()
        }, |ui| draw(ui, area, viewport));
        textures.finish(&mut out);
        fn append_text(shape: &egui::Shape, out: &mut String) {
            match shape {
                egui::Shape::Text(s) => { out.push_str(s.galley.text()); out.push('\n'); }
                egui::Shape::Vec(shapes) => for shape in shapes { append_text(shape, out); },
                _ => {}
            }
        }
        let mut text = String::new();
        for shape in &out.shapes { append_text(&shape.shape, &mut text); }
        text
    }

    fn different_scopes(scope: Scope) -> [Scope; 6] {
        [
            Scope { owner: scope.owner + 1, ..scope },
            Scope { login: scope.login + 1, ..scope },
            Scope { launch: scope.launch + 1, ..scope },
            Scope { app: scope.app + 1, ..scope },
            Scope { visit: scope.visit + 1, ..scope },
            Scope { viewport: egui::ViewportId::from_hash_of("other-feedback-viewport"), ..scope },
        ]
    }

    #[test]
    fn w53_feedback_offline_same_visit_keeps_local_choice_not_consent() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let (mut bp, mut state, mut visit) = property_fixture();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let scope = visit.flow.scope;
            let seen = State { prompt: Some(false), eligible: Some(true), existing: None };
            let choice = choice_for_reasons(0b0_1100);
            visit.flow.project_event(Event::Ready(seen), &ctx);
            assert!(visit.flow.apply(&state, Intent::Disagree).is_none());
            assert!(visit.flow.apply(&state, Intent::Toggle(2)).is_none());
            assert!(visit.flow.apply(&state, Intent::Toggle(3)).is_none());
            for reviewed in [false, true] {
                if reviewed {
                    // A synthetic receipt can exercise the host's reviewed
                    // projection, but cannot mint a real client Review.
                    visit.flow.event = Event::Reviewing { observed: seen, choice };
                    visit.flow.set_stage(Stage::Confirm(choice));
                }
                feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    visit.flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                });
                let old = visit.flow.action_row_id(0, if reviewed { Intent::Confirm } else { Intent::Toggle(0) });
                visit.flow.intent = Some(Intent::Confirm);
                state.link = client::Link::Offline;
                visit.suspend(&mut bp, true);
                assert!(visit.flow.view.is_none() && visit.flow.review.is_none());
                assert!(visit.flow.presented.is_none() && visit.flow.intent.is_none() && visit.flow.current_rows.is_empty());
                assert_eq!(visit.flow.draft, Some(choice));
                assert!(visit.reopen(&state, None).is_none());
                assert!(visit.reopen(&state, Some(scope)).is_none());
                assert_eq!(visit.flow.draft, Some(choice));
                let offline = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    paint_properties_readout(&visit, ui, area, clip, 1.42, false, true);
                });
                assert!(offline.contains(t!("Offline")));
                assert!(offline.contains(t!("Your optional draft stays local and is not submitted.")));
                assert!(offline.contains(reason_label(Reason::Legibility)) && offline.contains(reason_label(Reason::Input)));
                assert!(!offline.contains(t!("Steam confirmed your opinion.")));
                state.link = client::Link::Online;
                assert!(visit.flow.controls().is_empty() && visit.flow.view.is_none()); // no auto read
                for other in different_scopes(scope) {
                    assert!(visit.reopen(&state, Some(other)).is_none());
                }
                drop(visit.reopen(&state, Some(scope)).expect("explicit fresh read"));
                assert!(visit.flow.stage == Stage::Hidden && visit.flow.review.is_none());
                assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
                visit.flow.project_event(Event::Ready(seen), &ctx);
                let recovered = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    visit.flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                });
                assert!(recovered.contains(t!("Review")) && !recovered.contains(t!("Steam confirmed your opinion.")));
                assert!(visit.flow.current_rows.iter().all(|row| row.id != old));
                assert!(visit.flow.controls().iter().any(|row| row.2 == Intent::ReviewDraft));
                assert!(visit.flow.controls().iter().all(|row| row.2 != Intent::Confirm));
                assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
            }
            visit.flow.set_stage(Stage::Reasons(0b0_1100));
            visit.suspend(&mut bp, true);
            assert!(visit.offline_draft().is_some());
            visit.block(&mut bp); // a real cover or scope loss while already offline
            assert!(visit.offline_draft().is_none());
            let clean = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                paint_properties_readout(&visit, ui, area, clip, 1.42, false, false);
            });
            assert!(!clean.contains(reason_label(Reason::Input)));
            assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
            drop(visit.reopen(&state, Some(scope)).expect("fresh read after actual cover"));
            visit.flow.draft = Some(choice);
            visit.flow.project_event(Event::Ready(State { eligible: Some(false), ..seen }), &ctx);
            assert!(visit.flow.draft.is_none() && visit.flow.controls().is_empty());
            assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
        });
    }


    #[test]
    fn m55g_properties_second_offline_keeps_current_local_selection_only() {
        let (mut bp, mut state, mut visit) = property_fixture();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let scope = visit.flow.scope;
        let seen = State { prompt: Some(false), eligible: Some(true), existing: None };

        // Only actual local reason choices; the synthetic read is never sent.
        visit.flow.project_event(Event::Ready(seen), &ctx);
        assert!(visit.flow.apply(&state, Intent::Disagree).is_none());
        assert!(visit.flow.apply(&state, Intent::Toggle(2)).is_none());
        let old_choice = choice_for_reasons(1 << 2);
        state.link = client::Link::Offline;
        visit.suspend(&mut bp, true);
        assert_eq!(visit.flow.draft, Some(old_choice));

        state.link = client::Link::Online;
        drop(visit.reopen(&state, Some(scope)).expect("explicit fresh read"));
        visit.flow.project_event(Event::Ready(seen), &ctx);
        let online = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
            bp.focus.begin(ui, None, false);
            visit.flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
        });
        assert!(online.contains(reason_label(Reason::Legibility)));
        assert!(visit.flow.controls().iter().any(|row| row.2 == Intent::ReviewDraft));
        assert!(visit.flow.controls().iter().all(|row| row.2 != Intent::Confirm));

        // Link drops before the user reviews the same local selection again.
        state.link = client::Link::Offline;
        visit.suspend(&mut bp, true);
        assert_eq!(visit.flow.draft, Some(old_choice));
        assert!(visit.flow.review.is_none() && visit.flow.view.is_none());
        assert!(visit.flow.presented.is_none() && visit.flow.intent.is_none());
        let readout = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
            paint_properties_readout(&visit, ui, area, clip, 1.42, false, true);
        });
        assert!(readout.contains(t!("Offline")));
        assert!(readout.contains(reason_label(Reason::Legibility)));
        assert!(!readout.contains(t!("Steam confirmed your opinion.")));

        // Explicit reread and change choice. Old bits must not reappear.
        state.link = client::Link::Online;
        drop(visit.reopen(&state, Some(scope)).expect("fresh read after second outage"));
        visit.flow.project_event(Event::Ready(seen), &ctx);
        assert!(visit.flow.apply(&state, Intent::Disagree).is_none());
        assert!(visit.flow.apply(&state, Intent::Toggle(2)).is_none());
        assert!(visit.flow.apply(&state, Intent::Toggle(3)).is_none());
        let changed = choice_for_reasons(1 << 3);
        state.link = client::Link::Offline;
        visit.suspend(&mut bp, true);
        assert_eq!(visit.flow.draft, Some(changed));
        let changed_readout = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
            paint_properties_readout(&visit, ui, area, clip, 1.42, false, true);
        });
        assert!(changed_readout.contains(reason_label(Reason::Input)));
        assert!(!changed_readout.contains(reason_label(Reason::Legibility)));

        // Scope changes and lack of current eligibility remain revocation boundaries.
        state.link = client::Link::Online;
        for other in different_scopes(scope) {
            assert!(visit.reopen(&state, Some(other)).is_none());
        }
        drop(visit.reopen(&state, Some(scope)).expect("fresh read after changed choice"));
        visit.flow.project_event(Event::Ready(State { eligible: None, ..seen }), &ctx);
        assert!(visit.flow.draft.is_none() && visit.flow.controls().is_empty());
        assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
        state.link = client::Link::Offline;
        visit.suspend(&mut bp, true);
        assert!(visit.offline_draft().is_none());
    }

    #[test]
    fn w53_feedback_unverified_can_only_request_scoped_readback() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            for host in [Host::Properties, Host::Detail] {
                let (mut bp, mut state, mut visit) = property_fixture();
                if host == Host::Detail {
                    bp.stack.pop();
                    bp.stack.push(Page::Game(42));
                    bp.steam_detail_tab = DetailTab::Activity;
                    visit.flow.host = host;
                }
                let flow = &mut visit.flow;
                let scope = flow.scope;
                flow.set_stage(Stage::Confirm(Choice::Ignore));
                flow.draft = Some(Choice::Ignore);
                let old_confirm = flow.action_row_id(0, Intent::Confirm);
                feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                });
                let pos = flow.current_rows[0].rect.center();
                let pointer = |pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                feedback_frame(&ctx, &mut textures, vec![pointer(true)], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                });
                flow.set_stage(Stage::Result);
                flow.event = Event::Submitting;
                flow.project_event(Event::Failed(Error::Unverified), &ctx);
                flow.withdraw(); // host/lane is not live
                state.link = client::Link::Offline;
                flow.show_unverified(None);
                assert!(flow.controls().is_empty());
                assert!(flow.recheck(&state, None).is_none());
                state.link = client::Link::Online;
                flow.show_unverified(Some(scope));
                assert!(flow.unverified && flow.view.is_none() && flow.review.is_none() && flow.draft.is_none());
                assert!(flow.readback_opinion.is_none() && !flow.controls().is_empty());
                assert_ne!(old_confirm, flow.action_row_id(0, Intent::Retry));
                feedback_frame(&ctx, &mut textures, vec![pointer(false)], |ui, area, clip| {
                    bp.focus.current = Some(old_confirm);
                    bp.recording_fresh_a = true;
                    bp.focus.begin(ui, None, true);
                    flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                    assert!(flow.intent.is_none(), "old controller and pointer cannot arm new READ");
                });
                bp.recording_fresh_a = false;
                for other in different_scopes(scope) {
                    assert!(flow.recheck(&state, Some(other)).is_none());
                }
                state.steam_id = 2;
                assert!(flow.recheck(&state, Some(scope)).is_none());
                state.steam_id = scope.owner;
                let read = flow.recheck(&state, Some(scope)).expect("one explicit read-only command");
                assert!(matches!(read, client::Command::CompatibilityFeedback(_)));
                assert!(flow.recheck(&state, Some(scope)).is_none(), "do not open a second read in flight");
                assert!(flow.apply(&state, Intent::Confirm).is_none());
                let known = Event::Ready(State { prompt: Some(false), eligible: Some(false), existing: Some(Opinion::Agree) });
                flow.project_event(known, &ctx);
                assert_eq!(flow.readback_opinion, Some(Opinion::Agree));
                assert!(flow.view.is_none() && flow.review.is_none() && flow.draft.is_none());
                let painted = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    flow.paint(&mut bp, ui, 42, area, clip, 1.42, true);
                });
                assert!(painted.contains(t!("Recorded opinion")) && painted.contains(opinion_label(Opinion::Agree)));
                assert!(painted.contains(result_label(Event::Failed(Error::Unverified)).unwrap()));
                assert!(!painted.contains(t!("Steam confirmed your opinion.")));
                assert!(flow.controls().iter().all(|row| matches!(row.2, Intent::Retry | Intent::Close)));
                assert!(flow.apply(&state, Intent::ReviewDraft).is_none());
                assert!(flow.apply(&state, Intent::Confirm).is_none());
                for missing in [
                    Event::Ready(State { prompt: None, eligible: None, existing: None }),
                    Event::Failed(Error::Unavailable),
                ] {
                    drop(flow.recheck(&state, Some(scope)).expect("explicit repeat read"));
                    flow.project_event(missing, &ctx);
                    assert!(flow.unverified && flow.readback_opinion.is_none());
                }
                drop(flow.recheck(&state, Some(scope)).expect("read open when scope is lost"));
                flow.withdraw();
                flow.show_unverified(Some(Scope { app: 99, ..scope }));
                flow.project_event(known, &ctx); // simulated late old response
                assert!(flow.stage == Stage::Hidden && flow.readback_opinion.is_none());
                assert!(flow.apply(&state, Intent::Confirm).is_none());
            }
        });
    }

    #[test]
    fn w53_properties_failed_choice_is_local_and_recheck_does_not_restore_consent() {
        let (mut bp, state, mut visit) = property_fixture();
        let choice = Choice::Disagree(Reasons::selected([Reason::Input, Reason::Legibility]));
        visit.flow.draft = Some(choice);
        visit.flow.set_stage(Stage::Result);
        visit.flow.event = Event::Failed(Error::Rejected(15));
        let prior_retry = visit.flow.action_row_id(0, Intent::Retry);
        let label = visit.flow.draft_label().expect("same-scope failed draft");
        assert!(label.contains(reason_label(Reason::Input)) && label.contains(reason_label(Reason::Legibility)));
        assert!(observed(visit.flow.event).is_none(), "draft is not recorded opinion");
        assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
        drop(visit.flow.recheck(&state, Some(visit.flow.scope)).expect("new read-only request"));
        assert!(visit.flow.stage == Stage::Rechecking && visit.flow.event == Event::Loading);
        assert!(visit.flow.review.is_none() && visit.flow.draft == Some(choice));
        assert_ne!(prior_retry, visit.flow.action_row_id(0, Intent::Retry));
        assert_eq!(visit.flow.draft_label().as_deref(), Some(label.as_str()));

        // Even with a projected Ready frame, the real View has no verified
        // response/Review yet. Neither ReviewDraft nor Confirm can dispatch.
        visit.flow.event = Event::Ready(State { prompt: None, eligible: Some(true), existing: None });
        visit.flow.set_stage(Stage::Offer);
        assert!(visit.flow.controls().iter().any(|(_, _, i)| *i == Intent::ReviewDraft));
        assert!(visit.flow.apply(&state, Intent::ReviewDraft).is_none());
        assert!(visit.flow.review.is_none() && visit.flow.apply(&state, Intent::Confirm).is_none());
        assert!(visit.flow.apply(&state, Intent::Disagree).is_none());
        assert!(matches!(visit.flow.stage, Stage::Reasons(0b0_1100)));
        visit.block(&mut bp);
        assert!(visit.flow.draft_label().is_none() && visit.flow.review.is_none());
        assert!(visit.flow.controls().is_empty());
    }

    #[test]
    fn w53_properties_feedback_terminal_causes_remain_distinct() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                let (mut bp, state, mut visit) = property_fixture();
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);

                let cases = [
                    (Error::NotEligible, t!("Steam did not confirm eligibility for this feedback."), false),
                    (Error::Changed, t!("The recorded opinion changed. Check its current status."), true),
                    (Error::Rejected(98765), t!("Steam declined this feedback. Retry only checks the current status."), true),
                    (Error::Unavailable, t!("Feedback unavailable."), true),
                ];
                for scale in [1.0, 1.42, 1.5] {
                    for (error, expected, recheck) in cases {
                        // Inject only the typed receipt: no review proof, actor or SET.
                        visit.flow.offered = true;
                        visit.flow.project_event(Event::Failed(error), &ctx);
                        let painted = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                            bp.focus.begin(ui, None, false);
                            visit.flow.paint(&mut bp, ui, 42, area, clip, scale, true);
                        });
                        assert!(painted.contains(expected));
                        for (other, other_label, _) in cases {
                            if other != error { assert!(!painted.contains(other_label)); }
                        }
                        assert!(!painted.contains("98765"));
                        assert_eq!(properties_status(true, false, visit.flow.event), [expected]);
                        assert_eq!(result_label(visit.flow.event), Some(t!("Feedback unavailable.")),
                            "Detail keeps its existing copy");
                        assert_eq!(visit.flow.controls().iter().map(|row| row.2).collect::<Vec<_>>(),
                            if recheck { vec![Intent::Retry, Intent::Close] } else { vec![Intent::Close] });
                        assert!(visit.flow.intent.is_none() && visit.flow.apply(&state, Intent::Confirm).is_none());
                        assert!(visit.flow.recheck(&state, Some(Scope { app: 99, ..visit.flow.scope })).is_none());

                        if recheck {
                            // Only an explicit check starts a new READ, never reuses consent.
                            let scope = visit.flow.scope;
                            drop(visit.flow.recheck(&state, Some(scope)).expect("fresh read-only request"));
                            assert!(visit.flow.stage == Stage::Rechecking && visit.flow.review.is_none());
                            assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
                        }
                    }
                }

                visit.flow.offered = true;
                visit.flow.project_event(Event::Failed(Error::NotEligible), &ctx);
                bp.focus.current = Some(visit.flow.action_row_id(0, Intent::Close));
                let old_visit = bp.page_focus_epoch;
                bp.page_focus_epoch += 1;
                let stale = feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    visit.flow.paint(&mut bp, ui, 42, area, clip, 1.5, true);
                    paint_properties_readout(&visit, ui, area, clip, 1.5, true, false);
                });
                assert!(!stale.contains(t!("Steam did not confirm eligibility for this feedback.")));
                bp.page_focus_epoch = old_visit;

                visit.flow.project_event(Event::Failed(Error::Unverified), &ctx);
                let unverified = t!("Steam did not confirm the feedback. Do not submit again without checking.");
                assert_eq!(visit.flow.confirmation().as_deref(), Some(unverified));
                assert_eq!(properties_status(false, true, Event::Failed(Error::Rejected(98765))),
                    [t!("Offline"), unverified]);
                assert_eq!(visit.flow.controls().first().map(|row| (row.0, row.2)),
                    Some((t!("Refresh"), Intent::Retry)));
                feedback_frame(&ctx, &mut textures, vec![], |ui, area, clip| {
                    bp.focus.begin(ui, None, false);
                    visit.flow.paint(&mut bp, ui, 42, area, clip, 1.5, true);
                });
                bp.properties_compat_feedback = Some(visit);
                assert!(consume_properties_back(&mut bp));
                assert_eq!(bp.focus.current, Some(GamePropertiesTab::Feedback.id()));
                assert!(!consume_properties_back(&mut bp), "next Back belongs to the parent");
            });
        }
    }

    #[test]
    fn w53_properties_failure_reflow_and_account_expiry_retire_old_rows_and_focus() {
        let (mut bp, mut state, mut visit) = property_fixture();
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 640.0));
        let area = Rect::from_min_size(pos2(320.0, 40.0), vec2(280.0, 1.0));
        visit.flow.offered = true;
        visit.flow.draft = Some(Choice::Agree);
        visit.flow.event = Event::Failed(Error::Rejected(15));
        visit.flow.set_stage(Stage::Result);
        for scale in [1.0, 1.5] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                visit.flow.paint(&mut bp, ui, 42, area, viewport, scale, true);
                assert_eq!(visit.flow.current_rows.len(), 2);
                assert_eq!(visit.flow.current_rows[0].id, visit.flow.action_row_id(0, Intent::Retry));
                assert!(visit.flow.intent.is_none());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let old = visit.flow.action_row_id(0, Intent::Retry);
        bp.focus.current = Some(old);
        // Use real View::poll on a different account, not a fake authorization.
        state.steam_id = 2;
        visit.poll(&mut bp, &state, &ctx);
        assert!(visit.flow.event == Event::Failed(Error::Expired));
        assert!(visit.flow.draft.is_none() && visit.flow.review.is_none());
        assert_eq!(bp.focus.current, Some(visit.flow.action_row_id(0, Intent::Close)));
        assert_ne!(bp.focus.current, Some(old));
        assert!(visit.flow.presented.is_none());
        assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
    }

    #[test]
    fn w52_store_feedback_properties_eligibility_does_not_inherit_prompt_or_opinion() {
        for eligible in [None, Some(false), Some(true)] {
            for prompt in [None, Some(false), Some(true)] {
                for existing in [None, Some(Opinion::Unset), Some(Opinion::Agree)] {
                    let seen = State { prompt, eligible, existing };
                    assert_eq!(Host::Properties.accepts(seen), eligible == Some(true));
                    assert_eq!(Host::Detail.accepts(seen), eligible == Some(true) && prompt == Some(true));
                    assert_eq!(observed(Event::Ready(seen)).unwrap().existing, existing);
                }
            }
        }
        let recorded = State { prompt: Some(false), eligible: Some(true), existing: Some(Opinion::Agree) };
        let prior = properties_status(true, false, Event::AlreadyRecordedOpinion(recorded));
        let confirmed = properties_status(true, false, Event::ConfirmedOpinion(recorded));
        let offline = properties_status(false, false, Event::Ready(recorded));
        let unknown = properties_status(true, true, Event::Cancelled);
        assert_ne!(prior, confirmed);
        assert_ne!(offline, unknown);
        let not_reported = State { eligible: None, ..recorded };
        let denied = State { eligible: Some(false), ..recorded };
        assert_ne!(properties_status(true, false, Event::Ready(not_reported)),
            properties_status(true, false, Event::Ready(denied)));
        assert_eq!(properties_status(false, true, Event::Cancelled), [offline[0], unknown[0]]);
        assert_ne!(unknown, properties_status(true, false, Event::Failed(Error::NotEligible)));
    }

    #[test]
    fn w53_properties_feedback_discovery_resumes_after_interrupted_initial_read() {
        const CHILD: &str = "AURORA_M31V_FEEDBACK_DISCOVERY_CHILD";
        const DONE: &str = "M31V_REAL_PROPERTIES_DISCOVERY_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_properties_feedback_discovery_resumes_after_interrupted_initial_read");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                command.env(key, home.path());
            }
            let out = command.output().expect("run isolated Properties discovery fixture");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "isolated fixture exited {}: {}\n{}", out.status, String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr));
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("must never construct a live client");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx); // no actor; commands stay synthetic and local
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = 1;
        app.state.launch_epoch = 7;
        app.state.account = "properties-discovery-fixture".into();
        app.state.link = client::Link::Online;
        app.state.apps = Some([42, 43, 44, 45].map(|id| (id, model::OwnedApp {
            app_id: id, name: format!("Synthetic {id}"), kind: "game".into(), ..Default::default()
        })).into_iter().collect());
        let mut bp = boxed_bigpicture();
        bp.active = true;
        let skin = crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode;
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        bp.sync_skin_with_ctx(&ctx);
        let mut frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, id, focused, width, scale| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 540.0));
            let view = Rect::from_min_max(pos2(0.0, 38.0), pos2(width, 504.0));
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            let mut actions = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused,
                time: Some(now), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                    view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll: 0.0 };
                super::super::game_menus::draw_properties(bp, ui, &mut f, view.top(), id);
                let tab = bp.manage.property_tab.id();
                bp.focus.end(&[bp.preferred.unwrap_or(tab)], tab);
            });
            textures.finish(&mut out);
            assert!(actions.is_empty());
            assert!(bp.manage.property_tab == GamePropertiesTab::General);
            if let Some(visit) = &bp.properties_compat_feedback {
                assert!(!visit.offered(false) && !visit.selected);
                assert!(visit.flow.review.is_none() && visit.flow.intent.is_none());
                assert!(visit.flow.stage == Stage::Hidden);
            }
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|command| matches!(command, client::Command::CompatibilityFeedback(_)))
                .collect::<Vec<_>>()
        };

        // Normal first READ; focus/coverage and offline frames never dispatch.
        bp.open(Page::GameManage(42), 0.0);
        let old = frame(&mut bp, &mut app, 42, true, 960.0, 1.42);
        assert_eq!(old.len(), 1);
        let first_scope = bp.properties_compat_feedback.as_ref().unwrap().flow.scope;
        assert!(frame(&mut bp, &mut app, 42, false, 960.0, 1.42).is_empty());
        app.state.link = client::Link::Offline;
        assert!(frame(&mut bp, &mut app, 42, true, 960.0, 1.42).is_empty());
        assert!(bp.properties_compat_feedback.as_ref().unwrap().flow.view.is_none());
        app.state.link = client::Link::Online;
        assert_eq!(frame(&mut bp, &mut app, 42, true, 720.0, 1.0).len(), 1);
        let retry = bp.properties_compat_feedback.as_ref().unwrap();
        assert!(retry.flow.scope == first_scope && retry.flow.view.is_some());
        assert_eq!(retry.initial_discovery, InitialDiscovery::Finished);
        assert!(frame(&mut bp, &mut app, 42, false, 720.0, 1.0).is_empty());
        assert!(frame(&mut bp, &mut app, 42, true, 720.0, 1.0).is_empty(),
            "a second interruption must not mint another automatic READ");

        // A different game gets its own first READ, not a revival of the old ticket.
        bp.open(Page::GameManage(43), 0.1);
        assert_eq!(frame(&mut bp, &mut app, 43, true, 960.0, 1.42).len(), 1);
        let first = bp.properties_compat_feedback.as_mut().unwrap();
        assert!(first.flow.scope != first_scope && first.flow.scope.app == 43);
        drop(old);
        // Inject the same typed result the production View projects; no RPC.
        first.flow.project_event(Event::Failed(Error::Unavailable), &ctx);
        first.observe_initial_discovery(&ctx);
        assert_eq!(frame(&mut bp, &mut app, 43, true, 960.0, 1.42).len(), 1);
        assert!(frame(&mut bp, &mut app, 43, true, 960.0, 1.42).is_empty());

        // A definitive negative result is not an interrupted discovery.
        bp.open(Page::GameManage(44), 0.2);
        assert_eq!(frame(&mut bp, &mut app, 44, true, 960.0, 1.42).len(), 1);
        let denied = bp.properties_compat_feedback.as_mut().unwrap();
        denied.flow.project_event(Event::Ready(State { prompt: Some(false),
            eligible: Some(false), existing: None }), &ctx);
        denied.observe_initial_discovery(&ctx);
        assert!(frame(&mut bp, &mut app, 44, true, 960.0, 1.42).is_empty());
        assert_eq!(bp.properties_compat_feedback.as_ref().unwrap().initial_discovery,
            InitialDiscovery::Finished);

        // An interrupted A cannot recover after a route/visit switch, even if A's
        // app id is supplied to the scope check by a retired renderer.
        bp.open(Page::GameManage(45), 0.3);
        assert_eq!(frame(&mut bp, &mut app, 45, true, 960.0, 1.42).len(), 1);
        assert!(frame(&mut bp, &mut app, 45, false, 960.0, 1.42).is_empty());
        let mut retiring = bp.properties_compat_feedback.take().unwrap();
        let stale = Scope { visit: retiring.flow.scope.visit.wrapping_add(1), ..retiring.flow.scope };
        assert!(retiring.recover_initial_discovery(&app.state, Some(stale)).is_none());
        assert!(retiring.flow.view.is_none());
        println!("{DONE}");
    }

    #[test]
    fn w53_detail_first_open_retired_by_start_gear_same_frame_repass() {
        use std::future::Future;
        use std::task::{Context, Waker};
        const CHILD: &str = "AURORA_M41Z_DETAIL_RETIRE_CHILD";
        const DONE: &str = "M41Z_REAL_DETAIL_RETIRE_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_detail_first_open_retired_by_start_gear_same_frame_repass");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_DATA_HOME",
                "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                command.env(key, home.path());
            }
            let out = command.output().expect("isolated Detail retirement fixture");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "isolated fixture exited {}: {}\n{}", out.status, String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr));
            return;
        }

        // A boxed return value can still reserve a SteamApp-sized stack slot
        // during new(). Pin the unpolled fixture first, then construct the app
        // across a ready await in that heap frame on this same test thread.
        #[inline(never)]
        fn fixture_app(ctx: &egui::Context) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
            Box::pin(async move {
                let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
                std::future::ready(()).await;
                exercise_detail_gear_repass(ctx, &mut app);
            })
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("must never construct live client");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let mut fixture = fixture_app(&ctx);
        assert!(fixture.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
        println!("{DONE}");
    }

    #[inline(never)]
    fn exercise_detail_gear_repass(ctx: &egui::Context, app: &mut crate::app::SteamApp) {
        use super::detail_discovery_probe::{Probe, Read};
        use super::super::detail::{self, DetailCompatBadge, GameDetailAction, GameDetailModel, PrimaryCtaKind};
        use crate::bigpicture::{PictureSurface, Tab};
        use crate::bigpicture::input::Press;

        let mut textures = crate::test_textures::FrameTextures::default();
        assert!(app.demo);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        let probe = Probe::borrow(&mut rx);
        probe.attach(ctx);
        app.demo = false;
        app.prefs.ui_nav_sounds = false;
        let id = 42;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = 1;
        app.state.launch_epoch = 7;
        app.state.account = "detail-retire-fixture".into();
        app.state.link = client::Link::Online;
        app.state.apps = Some([(id, model::OwnedApp { app_id: id, name: "Synthetic detail".into(),
            kind: "game".into(), ..Default::default() })].into_iter().collect());
        let mut bp = boxed_bigpicture();
        bp.active = true;
        bp.surface = PictureSurface::Launcher;
        let skin = crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode;
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        bp.sync_skin_with_ctx(ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 864.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(960.0, 816.0));
        let mut warm = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {});
        textures.finish(&mut warm);
        let mut frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, start: bool| {
            probe.assert_frame_start();
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            let model = GameDetailModel {
                app_id: id, name: "Synthetic Detail".into(), is_soundtrack: false, full_game: None,
                favorite: false, active_tab: bp.steam_detail_tab, primary_cta: PrimaryCtaKind::Play,
                exit_problem: None, cloud_status: String::new(), cloud_syncing: false,
                cloud_requires_attention: false, last_played: String::new(), last_played_unix: None,
                play_time: String::new(), compat_badge: DetailCompatBadge::Unknown,
                compat_summary: String::new(), install_launch_preview: None, game_info_features: [false; 3],
                achievements_unlocked: 0, achievements_total: 0, achievements: Vec::new(), dlc_count: 0,
                collections: Vec::new(), category_badges: Vec::new(), friends_playing: Vec::new(),
                activities: Vec::new(), has_media_page: false, has_workshop_page: false,
                has_community_news_page: false, controller_summary: String::new(),
                developer_publisher: String::new(), game_info_summary: None,
            };
            let expected_owner = app.state.steam_id;
            let expected_login = app.qam_identity_epochs().0;
            let expected_launch = app.state.launch_epoch;
            let expected_visit = bp.page_focus_epoch;
            let viewport = ctx.viewport_id();
            let mut actions = Vec::new();
            let mut passes = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                time: Some(now), ..Default::default() }, |ui| {
                let pass = ui.ctx().current_pass_index();
                let painted_frame = ui.ctx().cumulative_frame_nr();
                let clear = bp.game_gear_menu.is_none();
                if !clear { ui.disable(); }
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let start_edge = start && pass == 0 && bp.should_route_start_to_page(&Page::Game(id));
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                    s: 1.42, view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: start_edge, stick_scroll: 0.0 };
                let (_, chosen) = detail::draw(bp, ui, &mut f, view.top() - 96.0, &model);
                let activity = DetailTab::Activity.id();
                bp.focus.end(&[bp.preferred.unwrap_or(activity)], activity);
                let gear_action = matches!(&chosen, Some(GameDetailAction::OpenGearMenu));
                let unexpected = chosen.is_some() && !(start_edge && gear_action);
                if let Some(action @ GameDetailAction::OpenGearMenu) = chosen.filter(|_| start_edge) {
                    // Actual production local Gear action entry, and no
                    // other action is dispatched by this offline fixture.
                    super::super::super::screens::apply_game_detail_action(bp, ui, &mut f, id, action);
                }
                let terminal = bp.detail_compat_feedback.as_ref().is_some_and(|v|
                    v.view.is_none() && v.detail_discovery == DetailDiscovery::Finished);
                passes.push((pass, painted_frame, clear, start_edge, gear_action, unexpected,
                    bp.game_gear_menu.is_some(), terminal));
                if start && pass == 0 {
                    // Discard only after actual prepare enqueue, competing
                    // finish, and local Gear dispatch have all occurred.
                    ui.ctx().request_discard("repaint with actual Gear owner");
                }
            });
            textures.finish(&mut out);
            assert!(actions.is_empty(), "synthetic Detail must not dispatch unrelated extension actions");
            assert!(passes.iter().all(|p| !p.5));
            assert_eq!(bp.page(), Page::Game(id));
            assert_eq!(bp.page_focus_epoch, expected_visit);
            let read = Read { app: id, owner: expected_owner, login: expected_login,
                launch: expected_launch, visit: expected_visit, viewport, frame: passes[0].1 };
            (passes, read)
        };

        bp.open(Page::Game(id), 0.0);
        bp.steam_detail_tab = DetailTab::Activity;
        let visit = bp.page_focus_epoch;
        assert!(bp.detail_compat_feedback.is_none());
        ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
        let (passes, read) = frame(&mut bp, app, true);
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[0], (0, read.frame, true, true, true, false, true, true));
        assert_eq!(passes[1], (1, read.frame, false, false, false, false, true, true));
        probe.check_retired(id, read).expect("actual emitted exact Open, retired in competing pass 0");
        assert_eq!((probe.emitted(), probe.verified(), probe.retired()), (1, 0, 1));
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let (covered, _) = frame(&mut bp, app, false);
        assert_eq!(covered.len(), 1);
        assert!(covered[0].6 && covered[0].7);
        probe.check(Some(id), None).expect("covered same visit cannot re-enqueue");

        // Actual root Gear Back action and owner close, same page and visit.
        assert!(bp.game_gear_menu.as_mut().unwrap().handle_press(Press::B, 2.0));
        bp.close_game_gear_menu();
        assert_eq!(bp.page_focus_epoch, visit);
        let (back, _) = frame(&mut bp, app, false);
        assert!(back[0].2 && !back[0].6 && back[0].7);
        probe.check(Some(id), None).expect("same visit Back cannot recover competing initial read");
        assert_eq!((probe.emitted(), probe.verified(), probe.retired()), (1, 0, 1));

        // Leave and return through actual local navigation. The same app,
        // same account, but a genuinely new page owner gets one independent
        // legal Open, not revival of the retired prior one.
        bp.switch_tab(Tab::Home, 3.0, true);
        assert_eq!(bp.page(), Page::Tab(Tab::Home));
        bp.open(Page::Game(id), 3.1);
        bp.steam_detail_tab = DetailTab::Activity;
        assert_ne!(bp.page_focus_epoch, visit);
        app.state.link = client::Link::Offline;
        let _ = frame(&mut bp, app, false);
        probe.check(Some(id), None).expect("offline new visit has no certified enqueue");
        app.state.link = client::Link::Online;
        let (next, new_read) = frame(&mut bp, app, false);
        assert!(next[0].2 && !next[0].6 && !next[0].7);
        assert_ne!(read.visit, new_read.visit);
        probe.check(Some(id), Some(new_read)).expect("new visit exact live first read");
        assert_eq!((probe.emitted(), probe.verified(), probe.retired()), (2, 1, 1));
        let _ = frame(&mut bp, app, false);
        probe.check(Some(id), None).expect("new visit may emit only once");
        probe.assert_frame_start();
    }

    #[test]
    fn w53_detail_activity_first_read_recovers_once_without_approval_or_replay() {
        const CHILD: &str = "AURORA_M34J_DETAIL_FEEDBACK_CHILD";
        const DONE: &str = "M34J_REAL_DETAIL_FEEDBACK_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_detail_activity_first_read_recovers_once_without_approval_or_replay");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"] {
                command.env(key, home.path());
            }
            let out = command.output().expect("run isolated Detail feedback fixture");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "isolated fixture exited {}: {}\n{}", out.status, String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr));
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("must never construct a live client");
        store::disable_for_preview().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts(&ctx);
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let mut app = crate::app::SteamApp::new(&cc, None);
        assert!(app.demo);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.client = client::Client::from_sender(tx);
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = 1;
        app.state.launch_epoch = 7;
        app.state.account = "detail-feedback-fixture".into();
        app.state.link = client::Link::Online;
        app.state.apps = Some([42, 43, 44, 45, 46].map(|id| (id, model::OwnedApp {
            app_id: id, name: format!("Synthetic {id}"), kind: "game".into(), ..Default::default()
        })).into_iter().collect());
        let mut bp = boxed_bigpicture();
        bp.active = true;
        let skin = crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode;
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_active_skin"), skin));
        bp.sync_skin_with_ctx(&ctx);

        let mut frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp, focused, width, scale| {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 864.0));
            let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(width, 816.0));
            let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
            use super::super::detail::{self, DetailCompatBadge, GameDetailModel, PrimaryCtaKind};
            let id = match bp.page() { Page::Game(id) => id, _ => panic!("fixture expects Detail") };
            let model = GameDetailModel {
                app_id: id, name: "合成游戏 Synthetic game".repeat(4), is_soundtrack: false, full_game: None,
                favorite: false, active_tab: bp.steam_detail_tab, primary_cta: PrimaryCtaKind::Play,
                exit_problem: None, cloud_status: String::new(), cloud_syncing: false,
                cloud_requires_attention: false, last_played: String::new(), last_played_unix: None,
                play_time: String::new(), compat_badge: DetailCompatBadge::Unknown,
                compat_summary: String::new(), install_launch_preview: None, game_info_features: [false; 3],
                achievements_unlocked: 0, achievements_total: 0, achievements: Vec::new(), dlc_count: 0,
                collections: Vec::new(), category_badges: Vec::new(), friends_playing: Vec::new(),
                activities: Vec::new(), has_media_page: false, has_workshop_page: false,
                has_community_news_page: false, controller_summary: String::new(),
                developer_publisher: String::new(), game_info_summary: None,
            };
            let mut actions = Vec::new();
            let mut chosen = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused,
                time: Some(now), ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.begin(ui, None, false);
                let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(), s: scale,
                    view, pad: 24.0, now, x: false, y: false, lt: false, rt: false,
                    lb: false, rb: false, start: false, stick_scroll: 0.0 };
                (_, chosen) = detail::draw(bp, ui, &mut f, view.top() - 96.0, &model);
                let activity = DetailTab::Activity.id();
                bp.focus.end(&[bp.preferred.unwrap_or(activity)], activity);
            });
            textures.finish(&mut out);
            assert!(actions.is_empty() && chosen.is_none());
            let saw_status = out.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.text() == t!("Feedback unavailable.")));
            let commands = std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|command| matches!(command, client::Command::CompatibilityFeedback(_)))
                .collect::<Vec<_>>();
            (commands, saw_status)
        };
        let open = |bp: &mut BigPicture, id| {
            bp.open(Page::Game(id), 0.0);
            bp.steam_detail_tab = DetailTab::Activity;
        };
        let failed = |bp: &mut BigPicture, error| {
            bp.detail_compat_feedback.as_mut().unwrap().project_event(Event::Failed(error), &ctx);
        };

        // The normal Activity host opens a READ; its first temporary failure
        // retires the old View before exactly one fresh READ can be dispatched.
        open(&mut bp, 42);
        let (first, _) = frame(&mut bp, &mut app, true, 960.0, 1.42);
        assert_eq!(first.len(), 1);
        let scope = bp.detail_compat_feedback.as_ref().unwrap().scope;
        failed(&mut bp, Error::Unavailable);
        let failed_visit = bp.detail_compat_feedback.as_ref().unwrap();
        assert_eq!(failed_visit.detail_discovery, DetailDiscovery::Interrupted);
        assert!(failed_visit.view.is_none() && failed_visit.review.is_none());
        // A covered/unfocused frame or another tab in the same visit cannot
        // launch recovery. The initial failure remains pending on return.
        assert!(frame(&mut bp, &mut app, false, 672.0, 1.5).0.is_empty());
        bp.steam_detail_tab = DetailTab::YourStuff;
        assert!(frame(&mut bp, &mut app, true, 672.0, 1.5).0.is_empty());
        bp.steam_detail_tab = DetailTab::Activity;
        let (second, _) = frame(&mut bp, &mut app, true, 672.0, 1.5);
        assert_eq!(second.len(), 1);
        let retry = bp.detail_compat_feedback.as_ref().unwrap();
        assert!(retry.scope == scope && retry.review.is_none());
        assert_eq!(retry.detail_discovery, DetailDiscovery::Retrying);
        drop((first, second)); // no actor, no RPC and no SET
        failed(&mut bp, Error::Expired);
        let (extra, status) = frame(&mut bp, &mut app, true, 672.0, 1.5);
        assert!(extra.is_empty() && status);
        let terminal = bp.detail_compat_feedback.as_ref().unwrap();
        assert_eq!(terminal.detail_discovery, DetailDiscovery::Exhausted);
        assert!(terminal.controls().iter().all(|(_, _, action)| *action == Intent::Close));
        bp.focus.current = Some(DetailTab::Activity.id());
        assert!(!consume_back(&mut bp), "passive notice must not steal the parent Back");
        let row = bp.detail_compat_feedback.as_ref().unwrap().action_row_id(0, Intent::Close);
        assert!(bp.detail_compat_feedback.as_ref().unwrap().current_rows.iter().any(|proof| proof.id == row));
        bp.focus.current = Some(row);
        assert!(consume_back(&mut bp), "current, witnessed status Close owns B");
        assert!(frame(&mut bp, &mut app, true, 672.0, 1.5).0.is_empty());

        // A short offline edge while the first READ is Loading has the same
        // budget, but no command is allowed until the original visible scope returns.
        open(&mut bp, 43);
        assert_eq!(frame(&mut bp, &mut app, true, 960.0, 1.0).0.len(), 1);
        app.state.link = client::Link::Offline;
        assert!(frame(&mut bp, &mut app, true, 960.0, 1.0).0.is_empty());
        app.state.link = client::Link::Online;
        assert_eq!(frame(&mut bp, &mut app, true, 960.0, 1.0).0.len(), 1);
        assert!(frame(&mut bp, &mut app, true, 960.0, 1.0).0.is_empty());

        // A definitive negative result is never rediscovered; explicitly
        // closing or leaving a visit also does not recover its original READ.
        open(&mut bp, 44);
        assert_eq!(frame(&mut bp, &mut app, true, 960.0, 1.42).0.len(), 1);
        let denied = bp.detail_compat_feedback.as_mut().unwrap();
        denied.project_event(Event::Ready(State { prompt: Some(false),
            eligible: Some(true), existing: None }), &ctx);
        assert_eq!(denied.detail_discovery, DetailDiscovery::Finished);
        assert!(frame(&mut bp, &mut app, true, 960.0, 1.42).0.is_empty());

        open(&mut bp, 45);
        assert_eq!(frame(&mut bp, &mut app, true, 960.0, 1.42).0.len(), 1);
        failed(&mut bp, Error::Unavailable);
        let mut old = bp.detail_compat_feedback.take().unwrap();
        let prior = old.scope;
        for stale in [
            Scope { owner: prior.owner + 1, ..prior },
            Scope { login: prior.login + 1, ..prior },
            Scope { app: prior.app + 1, ..prior },
            Scope { visit: prior.visit + 1, ..prior },
            Scope { viewport: egui::ViewportId::from_hash_of("other"), ..prior },
        ] {
            assert!(old.recover_detail_discovery(&app.state, Some(stale)).is_none());
        }
        assert!(handle_detail_exit(&mut bp, &mut old, Intent::Close));
        assert!(old.recover_detail_discovery(&app.state, Some(prior)).is_none());
        bp.detail_compat_feedback = Some(old);
        assert!(frame(&mut bp, &mut app, true, 960.0, 1.42).0.is_empty());
        open(&mut bp, 46);
        assert_eq!(frame(&mut bp, &mut app, true, 960.0, 1.42).0.len(), 1);
        let current = bp.detail_compat_feedback.as_mut().unwrap();
        assert!(current.scope != prior);
        current.project_event(Event::Ready(State { prompt: Some(true),
            eligible: Some(true), existing: None }), &ctx);
        assert!(current.stage == Stage::Offer && current.review.is_none());
        let mut offer = bp.detail_compat_feedback.take().unwrap();
        assert!(handle_detail_exit(&mut bp, &mut offer, Intent::Later));
        let offer_scope = offer.scope;
        assert!(offer.recover_detail_discovery(&app.state, Some(offer_scope)).is_none());
        println!("{DONE}");
    }

    #[test]
    fn w52_store_feedback_properties_back_cover_and_lost_scope_cannot_reuse_approval() {
        let (mut bp, state, mut visit) = property_fixture();
        let seen = State { prompt: Some(false), eligible: Some(true), existing: None };
        visit.flow.event = Event::Ready(seen);
        visit.flow.set_stage(Stage::Offer);
        assert_eq!(visit.flow.controls().len(), 3); // two explicit choices plus Close
        assert!(visit.flow.apply(&state, Intent::Agree).is_none());
        assert!(visit.flow.review.is_none(), "a synthetic row cannot mint the real Review");
        visit.flow.set_stage(Stage::Confirm(Choice::Agree));
        visit.flow.visible = true;
        assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
        bp.properties_compat_feedback = Some(visit);
        bp.page_focus_epoch += 1;
        assert!(!consume_back(&mut bp), "the prior visit cannot handle current B");
        bp.page_focus_epoch -= 1;
        assert!(consume_back(&mut bp));
        let mut closed = bp.properties_compat_feedback.take().unwrap();
        assert!(closed.flow.view.is_none() && closed.flow.review.is_none());
        assert!(closed.flow.apply(&state, Intent::Confirm).is_none());
        assert!(!closed.flow.visible);
        closed.block(&mut bp);
        assert!(!closed.offered(false) && closed.offered(true));
        bp.properties_compat_feedback = Some(closed);
        assert!(!consume_back(&mut bp)); // no hidden/past inner catcher
        retire(&mut bp);
        assert!(bp.properties_compat_feedback.is_none() && bp.detail_compat_feedback.is_none());

        let (mut bp, state, mut props) = property_fixture();
        props.flow.event = Event::Ready(seen);
        props.flow.set_stage(Stage::Confirm(Choice::Disagree(Reasons::selected([Reason::Input]))));
        props.suspend(&mut bp, true);
        props.block(&mut bp);
        assert!(props.flow.draft.is_none() && props.flow.review.is_none());
        assert!(props.flow.apply(&state, Intent::Confirm).is_none());
    }

    #[test]
    fn w52_store_feedback_properties_measured_rows_scale_and_reject_old_geometry() {
        let (mut bp, _, mut visit) = property_fixture();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let viewport = Rect::from_min_size(pos2(0.0,0.0),vec2(960.0,540.0));
        let area = Rect::from_min_size(pos2(360.0,60.0),vec2(240.0,1.0));
        visit.flow.event = Event::Ready(State { prompt: Some(false), eligible: Some(true), existing: Some(Opinion::Agree) });
        visit.flow.set_stage(Stage::Reasons(1));
        let mut prior: Option<Vec<RowProof>> = None;
        for scale in [1.0, 1.25, 1.5] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(viewport), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let height = visit.flow.paint(&mut bp, ui, 42, area, viewport, scale, true);
                assert!(height >= 7.0 * 48.0 * scale);
                assert!(!visit.flow.current_rows.is_empty());
                assert!(visit.flow.current_rows.iter().all(|row| row.rect.height() + 0.01 >= 48.0*scale && viewport.contains_rect(row.rect)));
                assert!(visit.flow.intent.is_none());
            });
            textures.finish(&mut out);
            if let Some(old) = prior.as_ref() {
                assert!(old.as_slice() != visit.flow.current_rows.as_slice(), "measured targets change at a new scale");
            }
            prior = Some(visit.flow.current_rows.clone());
        }
        let old = visit.flow.row_id(0);
        visit.flow.set_stage(Stage::Confirm(Choice::Agree));
        assert_ne!(old, visit.flow.row_id(0));
        assert!(visit.flow.presented.is_none());
        let detail_id = Id::new(("detail-compat-feedback", visit.flow.scope.visit, visit.flow.revision, 0_usize));
        assert_ne!(detail_id, visit.flow.row_id(0));
    }

    #[test]
    fn w52_store_feedback_detail_prompt_eligibility_and_recorded_opinion_are_independent() {
        for prompt in [None, Some(false), Some(true)] {
            for eligible in [None, Some(false), Some(true)] {
                for existing in [None, Some(Opinion::Unset), Some(Opinion::Agree), Some(Opinion::Ignore)] {
                    let seen = State { prompt, eligible, existing };
                    assert_eq!(detail_offer(seen), prompt == Some(true) && eligible == Some(true));
                    assert_eq!(observed(Event::Ready(seen)).unwrap().existing, existing);
                }
            }
        }
        assert_eq!(choice_for_reasons(0), Choice::Disagree(Reasons::default()));
        let Choice::Disagree(bits) = choice_for_reasons(0b1_0101) else { panic!("reason draft") };
        assert!(bits.contains(Reason::Performance) && bits.contains(Reason::Legibility) && bits.contains(Reason::Other));
        assert!(!bits.contains(Reason::Stability) && !bits.contains(Reason::Input));
        assert_ne!(result_label(Event::Failed(Error::Unverified)), result_label(Event::Submitting));
        assert_ne!(result_label(Event::ConfirmedOpinion(State { prompt: None, eligible: None, existing: Some(Opinion::Agree) })),
            result_label(Event::AlreadyRecordedOpinion(State { prompt: None, eligible: None, existing: Some(Opinion::Agree) })));
    }
    #[test]
    fn w52_store_feedback_detail_cannot_mint_a_command_from_faked_projection_or_stale_app() {
        let mut state = boxed_client_state();
        state.steam_id = 1;
        state.launch_epoch = 7;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        let scope = Scope { owner: 1, launch: 7, login: 10, app: 42, visit: 11,
            viewport: egui::ViewportId::ROOT };
        let (view, opening) = state.open_compatibility_feedback(42).expect("synthetic current view");
        drop(opening); // No RPC dispatch, no account operation.
        let mut visit = DetailVisit::new(scope, view);
        let forged = State { prompt: Some(true), eligible: Some(true), existing: None };
        visit.event = Event::Ready(forged);
        visit.stage = Stage::Offer;
        assert!(visit.apply(&state, Intent::Agree).is_none());
        assert!(visit.review.is_none(), "actual View is still Loading");
        visit.stage = Stage::Confirm(Choice::Agree);
        assert!(visit.apply(&state, Intent::Confirm).is_none());
        let actual = visit.view.as_mut().unwrap().poll(&state, 43);
        assert!(matches!(actual, Event::Failed(Error::Expired)));
        visit.withdraw();
        assert!(visit.view.is_none() && visit.review.is_none());
        assert!(visit.stage == Stage::Hidden);
        assert!(visit.apply(&state, Intent::Confirm).is_none());
        for (owner, epoch, link) in [
            (2, 7, client::Link::Online),
            (1, 8, client::Link::Online),
            (1, 7, client::Link::Offline),
        ] {
            let (mut old, opening) = state.open_compatibility_feedback(42).unwrap();
            drop(opening);
            let mut changed = boxed_client_state();
            changed.steam_id = owner;
            changed.launch_epoch = epoch;
            changed.phase = client::state::Phase::LoggedIn;
            changed.link = link;
            assert!(matches!(old.poll(&changed,42),Event::Failed(Error::Expired)));
            assert!(old.review(&changed,42,Choice::Ignore).is_none());
        }
    }
    #[test]
    fn m56w_feedback_row_identity_cannot_follow_an_old_scope_contact() {
        use egui::{Event as InputEvent, PointerButton, Modifiers, RawInput, Sense};
        let scope = Scope { owner: 1, login: 10, launch: 7, app: 42, visit: 11,
            viewport: egui::ViewportId::ROOT };
        let rect = Rect::from_min_size(pos2(20.0,40.0),vec2(240.0,48.0));
        let screen = Rect::from_min_size(pos2(0.0,0.0),vec2(800.0,600.0));
        let at = rect.center();
        let click = |pressed| InputEvent::PointerButton {
            pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let mut checks = Vec::new();
        for host in [Host::Detail, Host::Properties] {
            let old = feedback_row_id(host, scope, 2, 1);
            assert_eq!(old, feedback_row_id(host, scope, 2, 1));
            for next in different_scopes(scope) {
                let new = feedback_row_id(host, next, 2, 1);
                let ctx = egui::Context::default();
                let mut clicks = Vec::new();
                // Old down, newly scoped same physical row, then new down/up.
                for (id, events) in [
                    (old, vec![]),
                    (old, vec![InputEvent::PointerMoved(at),click(true)]),
                    (new, vec![click(false)]),
                    (new, vec![click(true)]),
                    (new, vec![click(false)]),
                ] {
                    let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen),events,..Default::default() }, |ui| {
                        clicks.push(ui.interact(rect,id,Sense::click()).clicked_by(PointerButton::Primary));
                    });
                    crate::test_textures::finish_frame(&ctx, &mut output);
                }
                let prior = Presented { frame: 8, rows: vec![RowProof { id: old, rect }] };
                let reused = continuing(Some(&prior),9,&[RowProof { id: new, rect }]);
                checks.push((old == new,reused,clicks));
            }
            assert_ne!(old, feedback_row_id(host, scope, 3, 1));
            assert_ne!(old, feedback_row_id(host, scope, 2, 2));
        }
        assert_ne!(feedback_row_id(Host::Detail,scope,2,1),feedback_row_id(Host::Properties,scope,2,1));
        assert_eq!(checks.len(),12);
        for (same,reused,clicks) in checks {
            assert!(!same && !reused, "old feedback scope must not retain input/focus identity; clicks={clicks:?}");
            assert_eq!(clicks, [false,false,false,false,true], "old release must not click replacement; fresh click works");
        }
    }

    #[test]
    fn m56w_finish_retires_late_discard_before_either_host_consumes_intent() {
        for intent in [Intent::Toggle(1), Intent::Confirm, Intent::Close] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            let row = RowProof { id: Id::new("synthetic-feedback-row"),
                rect: Rect::from_min_size(pos2(20.,40.),vec2(240.,48.)) };
            let mut presented = None;
            let mut pending = None;
            let mut local_consumptions = 0;
            let mut checks = Vec::new();
            // Both real hosts take intent and call this same final gate before
            // applying selection, closing or consuming a one-use Review.
            // Replacement pass deliberately omits the feedback painter.
            for step in 0..4 {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    let c = ui.ctx();
                    let pass = c.current_pass_index();
                    let frame = c.cumulative_frame_nr();
                    let mut stable = false;
                    if pass == 0 {
                        let old = begin_feedback_paint(&mut presented,&mut pending,true);
                        stable = continuing(old.as_ref(),frame,&[row]);
                        if step == 0 || step == 2 || stable {
                            presented = Some(Presented {frame,rows:vec![row]});
                        }
                        if step == 1 || step == 3 { if stable { pending = Some(intent); } }
                        if step == 1 { c.request_discard("synthetic late host reflow"); }
                    }
                    let action = pending.take();
                    let allowed = finish_feedback_paint(&mut presented,true,c);
                    if allowed && action.is_some() { local_consumptions += 1; }
                    checks.push((step,pass,stable,c.will_discard(),allowed,presented.is_some(),local_consumptions));
                });
                crate::test_textures::finish_frame(&ctx,&mut output);
            }
            assert_eq!(checks.len(),5);
            assert_eq!(checks[1],(1,0,true,true,false,false,0),"late discard has no local action or witness");
            assert_eq!(checks[2],(1,1,false,false,false,false,0),"replacement without body cannot revive witness");
            assert_eq!(checks[3],(2,0,false,false,true,true,0),"a fresh neutral frame is needed");
            assert_eq!(checks[4],(3,0,true,false,true,true,1),"a fresh stable action is accepted once");
        }
    }

    #[test]
    fn w52_store_feedback_detail_witness_rejects_same_frame_clipped_reflow_and_old_stage() {
        let id = Id::new("synthetic feedback confirm");
        let rect = Rect::from_min_size(pos2(8.0,12.0),vec2(300.0,48.0));
        let old = Presented { frame: 8, rows: vec![RowProof { id, rect }] };
        assert!(continuing(Some(&old),9,&old.rows));
        assert!(!continuing(Some(&old),8,&old.rows));
        assert!(!continuing(Some(&old),10,&old.rows));
        assert!(!continuing(Some(&old),9,&[]));
        assert!(!continuing(Some(&old),9,&[RowProof{id,rect:rect.translate(vec2(0.0,1.0))}]));
        assert!(!continuing(Some(&old),9,&[RowProof{id:id.with(1),rect}]));
    }
    #[test]
    fn m42n_detail_feedback_clipped_review_keeps_scroll_focus_without_a_widget() {
        crate::builtin::with_language(i18n::Lang::SimplifiedChinese, || {
            let (mut bp, state, mut flow) = detail_fixture();
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let opener = DetailTab::Activity.id();
            bp.focus.current = Some(opener);
            let mut draw = |bp: &mut BigPicture, flow: &mut DetailVisit, events, scale,
                            bottom: Option<f32>, confirm| {
                feedback_frame(&ctx, &mut textures, events, |ui, area, viewport| {
                    let mut clip = viewport;
                    if let Some(bottom) = bottom { clip.max.y = bottom; }
                    bp.recording_fresh_a = confirm;
                    bp.focus.begin(ui, None, confirm);
                    bp.focus.item(ui, opener,
                        Rect::from_min_size(pos2(20.0, 18.0), vec2(190.0, 24.0)),
                        viewport, Place::Page);
                    flow.paint(bp, ui, 42, area, clip, scale, true);
                    bp.focus.end(&[opener], opener);
                })
            };
            draw(&mut bp, &mut flow, vec![], 1.0, None, false);
            assert_eq!(flow.opener, Some(opener));

            // This is a projected review, not an approved client Review or SET.
            let choice = choice_for_reasons(0b1_1111);
            flow.set_stage(Stage::Confirm(choice));
            let review = flow.action_row_id(0, Intent::Confirm);
            let painted = draw(&mut bp, &mut flow, vec![], 1.5, None, false);
            for reason in REASONS {
                assert!(painted.contains(reason_label(reason)));
            }
            assert!(painted.contains(t!("Recorded opinion")));
            let row = flow.current_rows.iter().find(|r| r.id == review).unwrap().rect;
            assert!(row.height() + 0.01 >= 72.0);
            let above_cover = pos2(row.center().x, row.top() + row.height() * 0.25);
            let pointer = |pressed| egui::Event::PointerButton { pos: above_cover,
                button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
            // Hold a real egui contact before the sticky/viewport clip changes.
            draw(&mut bp, &mut flow, vec![pointer(true)], 1.5, None, false);
            let bottom = Some(row.center().y);
            draw(&mut bp, &mut flow, vec![pointer(false)], 1.5, bottom, false);
            bp.focus.current = Some(review);
            draw(&mut bp, &mut flow, vec![], 1.5, bottom, true);
            assert!(flow.intent.is_none());
            assert!(flow.current_rows.iter().all(|r| r.id != review));
            assert!(ctx.read_response(review).is_none(), "the partly clipped row is not a pointer widget");
            assert_eq!(bp.focus.current, Some(review));
            assert!(bp.focus.focused().is_some_and(|(rect, _)| rect == row));
            assert!(bp.focus.moved, "A may request reveal without confirming a clipped row");

            // A held edge on the first newly revealed frame is still stale.
            draw(&mut bp, &mut flow, vec![], 1.5, None, true);
            assert!(flow.intent.is_none());
            draw(&mut bp, &mut flow, vec![], 1.5, None, false);
            draw(&mut bp, &mut flow, vec![], 1.5, None, true);
            assert_eq!(flow.intent.take(), Some(Intent::Confirm));
            assert!(flow.apply(&state, Intent::Confirm).is_none(), "no real Review; no vote");

            bp.detail_compat_feedback = Some(flow);
            assert!(consume_back(&mut bp));
            let mut flow = bp.detail_compat_feedback.take().unwrap();
            assert!(flow.stage == Stage::Reasons(0b1_1111) && flow.intent.is_none());
            draw(&mut bp, &mut flow, vec![], 1.5, None, false);
            bp.detail_compat_feedback = Some(flow);
            assert!(consume_back(&mut bp));
            assert_eq!(bp.focus.current, Some(opener));
            assert_eq!(bp.preferred, Some(opener));
            assert!(!consume_back(&mut bp), "closed feedback must not intercept another Back");
        });
    }


    #[test]
    fn m46n_clipped_focused_feedback_back_unwinds_only_current_review() {
        for host in [Host::Detail, Host::Properties] {
            let (mut bp, state, mut visit) = property_fixture();
            if host == Host::Detail {
                bp.stack.pop();
                bp.stack.push(Page::Game(42));
                bp.steam_detail_tab = DetailTab::Activity;
                visit.flow.host = Host::Detail;
            }
            let choice = choice_for_reasons(0b1_1111);
            visit.flow.event = Event::Ready(State {
                prompt: Some(true), eligible: Some(true), existing: None,
            });
            visit.flow.set_stage(Stage::Confirm(choice)); // projection, not a real Review
            let review = visit.flow.action_row_id(0, Intent::Confirm);
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut last_row = None;
            feedback_frame(&ctx, &mut textures, vec![], |ui, area, viewport| {
                bp.focus.begin(ui, None, false);
                visit.flow.paint(&mut bp, ui, 42, area, viewport, 1.5, true);
                last_row = visit.flow.current_rows.iter().find(|proof| proof.id == review).copied();
            });
            let row = last_row.expect("uncut review should have a real painted row").rect;
            let mut paint_clip = |bp: &mut BigPicture, flow: &mut DetailVisit, bottom: f32, active: bool| {
                bp.focus.current = Some(review);
                feedback_frame(&ctx, &mut textures, vec![], |ui, area, mut viewport| {
                    viewport.max.y = bottom;
                    bp.recording_fresh_a = true;
                    bp.focus.begin(ui, None, true);
                    flow.paint(bp, ui, 42, area, viewport, 1.5, active);
                    assert!(flow.current_rows.is_empty());
                    assert!(flow.intent.is_none());
                });
            };

            for (bottom, active, change_visit, change_focus, expected) in [
                (row.top(), true, false, false, false),
                (row.center().y, false, false, false, false),
                (row.center().y, true, true, false, false),
                (row.center().y, true, false, true, false),
                (row.center().y, true, false, false, true),
            ] {
                paint_clip(&mut bp, &mut visit.flow, bottom, active);
                if change_visit { bp.page_focus_epoch += 1; }
                if change_focus { bp.focus.current = Some(DetailTab::Activity.id()); }
                if host == Host::Detail {
                    let PropertiesVisit { flow, eligible, selected, blocked, surface_clear, initial_discovery } = visit;
                    bp.detail_compat_feedback = Some(flow);
                    assert_eq!(consume_back(&mut bp), expected,
                        "only a same-visit, active, focused and partly visible row owns Back");
                    let flow = bp.detail_compat_feedback.take().unwrap();
                    visit = PropertiesVisit { flow, eligible, selected, blocked, surface_clear, initial_discovery };
                } else {
                    bp.properties_compat_feedback = Some(visit);
                    assert_eq!(consume_back(&mut bp), expected,
                        "only a same-visit, active, focused and partly visible row owns Back");
                    visit = bp.properties_compat_feedback.take().unwrap();
                }
                if change_visit { bp.page_focus_epoch -= 1; }
                assert!(visit.flow.intent.is_none() && visit.flow.review.is_none());
            }
            assert!(visit.flow.stage == Stage::Reasons(0b1_1111));
            assert!(visit.flow.presented.is_none());
            assert!(visit.flow.apply(&state, Intent::Confirm).is_none());
        }
    }

    #[test]
    fn w52_store_feedback_detail_long_reasons_wrap_at_narrow_scale() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0,1.25,1.5] {
                for text in ["合成兼容性反馈：输入、性能与较长名称", "Синтетическая проверка совместимости и причин", "Synthetic compatibility feedback with a long description"] {
                    let text = text.repeat(5);
                    let g = wrapped(ui.painter(),&text,ui::widgets::font_semibold(19.0*s),210.0,Color32::WHITE);
                    assert_eq!(g.job.text,text);
                    assert!(!g.elided && g.size().x <= 211.0);
                    assert!(g.size().y > 48.0*s);
                }
            }
        });
        textures.finish(&mut out);
    }
    #[test]
    fn m52t_feedback_discarded_reflow_cannot_seed_next_reason_press() {
        for host in [Host::Detail, Host::Properties] {
            let (mut bp, state, mut props) = property_fixture();
            props.flow.host = host;
            if host == Host::Detail {
                bp.stack.pop();
                bp.stack.push(Page::Game(42));
                bp.steam_detail_tab = DetailTab::Activity;
            }
            props.flow.event = Event::Ready(State {
                prompt: Some(true), eligible: Some(true), existing: None,
            });
            let bits = 0b1_0101;
            let flow = &mut props.flow;
            flow.set_stage(Stage::Reasons(bits));
            let target = flow.action_row_id(1, Intent::Toggle(1));
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 2.try_into().unwrap());
            ui::install_fonts(&ctx);
            let mut textures = crate::test_textures::FrameTextures::default();
            let viewport = Rect::from_min_size(pos2(0.,0.), vec2(960.,900.));
            let area = Rect::from_min_size(pos2(20.,20.), vec2(400.,1.));
            bp.focus.current = Some(target);

            // Acquire a real neutral, fully measured row set.
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(viewport), ..Default::default()
                }, |ui| {
                    bp.recording_fresh_a = false;
                    bp.focus.begin(ui,None,false);
                    flow.paint(&mut bp,ui,42,area,viewport,1.25,true);
                    bp.focus.end(&[target],target);
                });
                textures.finish(&mut out);
            }
            let mut rows = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), ..Default::default()
            }, |ui| {
                bp.recording_fresh_a = false;
                bp.focus.begin(ui,None,false);
                let pass = ui.ctx().current_pass_index();
                let pos = if pass == 0 { area } else { area.translate(vec2(0.,60.)) };
                flow.paint(&mut bp,ui,42,pos,viewport,1.25,true);
                bp.focus.end(&[target],target);
                rows.push(flow.current_rows.clone());
                if pass == 0 {
                    assert!(flow.presented.is_some(), "fixture must acquire a real first-pass witness");
                    ui.ctx().request_discard("reason description reflow");
                }
            });
            textures.finish(&mut out);
            assert_eq!(rows.len(),2);
            assert!(!rows[0].is_empty() && !rows[1].is_empty() && rows[0]!=rows[1]);
            assert!(flow.presented.is_none() && flow.intent.is_none(),
                "the discarded first paint must not seed a next-frame action");

            // A later frame returns to the old geometry; the prior
            // actually displayed geometry was different.
            bp.focus.current = Some(target);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(viewport), ..Default::default()
            }, |ui| {
                bp.recording_fresh_a = true;
                bp.focus.begin(ui,None,true);
                flow.paint(&mut bp,ui,42,area,viewport,1.25,true);
                assert!(flow.intent.is_none());
                bp.focus.end(&[target],target);
            });
            textures.finish(&mut out);
            assert!(flow.stage == Stage::Reasons(bits));
            assert!(flow.review.is_none());
            // Only the local reason draft survives Back from a projected
            // secondary review; it never supplies a real client proof.
            flow.set_stage(Stage::Confirm(choice_for_reasons(bits)));
            flow.intent = Some(Intent::Confirm);
            assert!(edit_reasons(&mut bp, flow));
            assert!(flow.stage == Stage::Reasons(bits));
            assert!(flow.presented.is_none() && flow.intent.is_none());
            assert!(flow.apply(&state, Intent::Confirm).is_none());
        }
    }

}
