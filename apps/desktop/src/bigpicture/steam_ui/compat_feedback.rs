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
    fn current(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, id: AppId) -> Option<Self> {
        let state = &app.state;
        let owner = crate::offline_ui::session_owner(state)?;
        let login = app.qam_identity_epochs().0;
        (id != 0 && owner != 0 && login != 0 && state.launch_epoch != 0 && state.online()
            && !app.demo && !app.exiting && state.account != "demo"
            && bp.active && bp.is_steam_skin() && !bp.in_game()
            && bp.page() == Page::Game(id) && bp.steam_detail_tab == DetailTab::Activity
            && uncovered(bp) && !app.overlay.is_visible() && app.launch_popup.is_none()
            && super::super::handoff::focused(ctx))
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
fn properties_live(bp: &BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context, scope: Scope) -> bool {
    Scope::properties(bp, app, ctx, scope.app) == Some(scope) && app.state.online()
        && properties_uncovered(bp) && !app.overlay.is_visible() && app.launch_popup.is_none()
        && super::super::handoff::focused(ctx)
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
enum Stage { Offer, Reasons(u8), Confirm(Choice), Rechecking, Result, Hidden }
#[derive(Clone, Copy, PartialEq, Eq)]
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
// A new read may replace a definitively failed visit, never an ambiguous
// write or a retired scope. This is not permission to replay a submission.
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

#[derive(Clone, Copy, PartialEq)]
struct RowProof { id: Id, rect: Rect }
struct Presented { frame: u64, rows: Vec<RowProof> }
fn continuing(previous: Option<&Presented>, frame: u64, rows: &[RowProof]) -> bool {
    previous.is_some_and(|p| p.frame.checked_add(1) == Some(frame) && p.rows == rows)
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
    offered: bool,
    stage: Stage,
    revision: u64,
    presented: Option<Presented>,
    intent: Option<Intent>,
    opener: Option<Id>,
    current_rows: Vec<RowProof>,
    owned_ids: Vec<Id>,
    visible: bool,
}
impl DetailVisit {
    fn new(scope: Scope, view: View) -> Self {
        Self::for_host(scope, view, Host::Detail)
    }
    fn for_host(scope: Scope, view: View, host: Host) -> Self {
        Self { host, scope, view: Some(view), review: None, draft: None, event: Event::Loading,
            offered: false, stage: Stage::Hidden, revision: 0, presented: None,
            intent: None, opener: None, current_rows: Vec::new(), owned_ids: Vec::new(), visible: false }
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
    }
    pub(crate) fn withdraw(&mut self) {
        if let Some(mut view) = self.view.take() { self.event = view.withdraw(); }
        self.review = None;
        self.draft = None;
        self.set_stage(Stage::Hidden);
        self.current_rows.clear();
        self.owned_ids.clear();
        self.visible = false;
    }
    fn owns_focus(&self, current: Option<Id>) -> bool {
        current.is_some_and(|id| self.owned_ids.contains(&id))
    }
    fn poll(&mut self, state: &client::State, ctx: &egui::Context) {
        let Some(view) = self.view.as_mut() else { return; };
        let event = view.poll(state, self.scope.app);
        self.project_event(event, ctx);
    }
    fn project_event(&mut self, event: Event, ctx: &egui::Context) {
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
        let receipt_changed = stage == Stage::Result && self.stage == Stage::Result && event != self.event;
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

    fn row_id(&self, index: usize) -> Id {
        let tag = match self.host { Host::Detail => "detail-compat-feedback", Host::Properties => "properties-compat-feedback" };
        Id::new((tag, self.scope.visit, self.revision, index))
    }
    fn action_row_id(&self, index: usize, intent: Intent) -> Id {
        let id = self.row_id(index);
        // Retry can replace Close at index zero with the same geometry.
        // Do not let a press armed on Close become a new read.
        if intent == Intent::Retry { id.with("feedback-recheck") } else { id }
    }
    fn stage_owns_focus(&self, id: Id) -> bool {
        self.controls().into_iter().enumerate()
            .any(|(index, (_, _, intent))| self.action_row_id(index, intent) == id)
    }
    fn recheck(&mut self, state: &client::State) -> Option<client::Command> {
        if !can_recheck(self.stage, self.event) { return None; }
        let (view, command) = state.open_compatibility_feedback(self.scope.app)?;
        let scope = self.scope;
        let host = self.host;
        let opener = self.opener;
        let draft = self.draft;
        let revision = self.revision.wrapping_add(1);
        self.withdraw();
        // The former inbox, opinion, review proof and painted rows are
        // dropped. Properties carries only the local selection, not consent.
        *self = Self::for_host(scope, view, host);
        self.draft = draft;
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
        if !observed(self.event).is_some_and(|seen| self.host.accepts(seen)) { return None; }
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
            Stage::Result if can_recheck(self.stage, self.event) => vec![(t!("Retry"), None, Intent::Retry)],
            Stage::Result | Stage::Rechecking => Vec::new(),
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
            Stage::Result | Stage::Rechecking => t!("Compatibility feedback"),
            Stage::Hidden => "",
        }
    }
    fn confirmation(&self) -> Option<String> {
        match self.stage {
            Stage::Confirm(choice) => Some(selected_choice_text(choice)),
            _ => result_label(self.event).map(str::to_owned),
        }
    }
    fn draft_label(&self) -> Option<String> {
        self.draft.map(|choice| format!("{}: {}", t!("Selected"), selected_choice_text(choice)))
    }
    /// A layout measured from the full text; every row lives in the existing
    /// detail scroller rather than a fixed-height modal that can crop actions.
    pub(super) fn paint(&mut self, bp: &mut BigPicture, ui: &Ui, app: AppId, area: Rect, clip: Rect, s: f32, active: bool) -> f32 {
        if self.stage == Stage::Hidden || self.scope.app != app || self.scope.visit != bp.page_focus_epoch
            || bp.page() != self.host.page(app) || self.scope.viewport != ui.ctx().viewport_id() {
            self.visible = false; return 0.0;
        }
        let frame = ui.ctx().cumulative_frame_nr();
        let first = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
        let old = if first { self.presented.take() } else { None };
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
        if let Some(seen) = observed(self.event) {
            let label = seen.existing.map(opinion_label).unwrap_or(t!("Unknown"));
            text_line(&format!("{}: {}", t!("Recorded opinion"), label),
                ui::widgets::font(16.0 * s), SpPalette::GREYNEUTRAL_12, &mut y);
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
            let controller = active && first && bp.recording_fresh_a && bp.focus.controller_press_on(id)
                && bp.focus.last_dir.is_none() && !bp.focus.moved;
            let hit = active.then(|| bp.focus.item(ui, id, row, clip, Place::Page));
            let focused = hit.as_ref().is_some_and(|h| h.focused);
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
    visit.withdraw();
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
        && bp.page_focus_epoch == visit.scope.visit && visit.visible && visit.stage != Stage::Hidden
        && (visit.stage != Stage::Offer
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
    if Scope::current(bp, app, ctx, visit.scope.app) != Some(visit.scope) {
        let focused = visit.owns_focus(bp.focus.current);
        visit.withdraw();
        if focused {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.current = None;
            bp.preferred = None;
        }
    }
    bp.detail_compat_feedback = Some(visit);
}
pub(super) fn prepare(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, app: AppId, candidate: bool) {
    reconcile(bp, f.app, ui.ctx());
    if candidate && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && bp.detail_compat_feedback.is_none()
        && let Some(scope) = Scope::current(bp, f.app, ui.ctx(), app)
        && let Some((view, command)) = f.app.state.open_compatibility_feedback(app)
    {
        bp.detail_compat_feedback = Some(DetailVisit::new(scope, view));
        f.app.client.send(command);
    }
    if let Some(mut visit) = bp.detail_compat_feedback.take() {
        if !candidate || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99 {
            visit.withdraw();
        } else {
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
        visit.withdraw();
        bp.detail_compat_feedback = Some(visit);
        return;
    }
    if allow && Scope::current(bp, f.app, ui.ctx(), visit.scope.app) == Some(visit.scope)
        && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && let Some(intent) = intent
    {
        let revision = visit.revision;
        visit.poll_detail(bp, &f.app.state, ui.ctx());
        if visit.revision == revision && !handle_detail_exit(bp, &mut visit, intent) {
            apply_current_intent(bp, f, &mut visit, intent, revision);
        }
        ui.ctx().request_repaint();
    }
    bp.detail_compat_feedback = Some(visit);
}

fn apply_current_intent(bp: &mut BigPicture, f: &mut Frame<'_>, visit: &mut DetailVisit, intent: Intent, revision: u64) {
    if intent == Intent::EditReasons {
        edit_reasons(bp, visit);
        return;
    }
    let command = if intent == Intent::Retry {
        // Only reached after the host's exact-live scope and freshly painted
        // input checks, and a fresh poll of the terminal event.
        visit.recheck(&f.app.state)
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

/// Properties asks the service once on actual page entry. The reply is only a
/// rail capability, not permission to submit. A leave/return obtains a fresh
/// inbox, never reusing a previously selected option or confirmation.
pub(crate) struct PropertiesVisit {
    flow: DetailVisit,
    eligible: bool,
    selected: bool,
    blocked: bool,
    unverified: bool,
}
impl PropertiesVisit {
    fn withdraw(&mut self) {
        self.flow.withdraw();
        self.unverified |= self.flow.event == Event::Failed(Error::Unverified);
    }
    fn block(&mut self, bp: &mut BigPicture) {
        if self.blocked { return; }
        let focus = self.flow.owns_focus(bp.focus.current);
        self.withdraw();
        self.blocked = true;
        if focus || self.selected { retire_feedback_press(bp, None); }
    }
    fn offered(&self, active: bool) -> bool {
        // An already displayed tab can show an honest terminal or offline
        // readout. Do not advertise a lost capability on the other tabs.
        (self.eligible && !self.blocked) || (active && self.selected)
    }
    fn poll(&mut self, bp: &mut BigPicture, state: &client::State, ctx: &egui::Context) {
        let before = self.flow.event;
        let stage = self.flow.stage;
        let was_unverified = self.unverified;
        let revision = self.flow.revision;
        let old_rows = self.flow.controls();
        let old_focus = if self.selected {
            old_rows.iter().enumerate().find_map(|(index, (_, _, action))|
                (bp.focus.current == Some(self.flow.action_row_id(index, *action))).then_some(*action))
        } else { None };
        self.flow.poll(state, ctx);
        if let Some(seen) = observed(self.flow.event) {
            self.eligible = Host::Properties.accepts(seen);
        } else if self.flow.event == Event::Failed(Error::NotEligible) {
            self.eligible = false;
        }
        self.unverified |= self.flow.event == Event::Failed(Error::Unverified)
            || (before == Event::Submitting && matches!(self.flow.event,
                Event::Failed(Error::Expired) | Event::Cancelled));
        let rows = self.flow.controls();
        if old_rows != rows || self.flow.revision != revision || was_unverified != self.unverified {
            if self.flow.revision == revision { self.flow.retire_rows(); }
            if let Some(old_focus) = old_focus {
                // Match the action, not the old ordinal: Retry can move Close.
                // A completed recheck returns focus to the newly available review.
                let index = if stage == Stage::Rechecking && self.flow.stage == Stage::Offer { 0 }
                    else { rows.iter().position(|(_, _, action)| *action == old_focus).unwrap_or(0) };
                let next = rows.get(index).filter(|_| !self.unverified)
                    .map(|(_, _, action)| self.flow.action_row_id(index, *action))
                    .unwrap_or_else(|| GamePropertiesTab::Feedback.id());
                retire_feedback_press(bp, Some(next));
            }
        }
    }
}
fn reconcile_properties(bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return; };
    if !properties_live(bp, app, ctx, visit.flow.scope) { visit.block(bp); }
    bp.properties_compat_feedback = Some(visit);
}
pub(super) fn pause_properties(bp: &mut BigPicture) {
    if let Some(mut visit) = bp.properties_compat_feedback.take() {
        visit.block(bp);
        bp.properties_compat_feedback = Some(visit);
    }
}
fn feedback_ui_clear(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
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
            eligible: false, selected: false, blocked: false, unverified: false,
        });
        f.app.client.send(command); // read-only discovery, no choice or write
    }
    let active = bp.manage.property_tab == GamePropertiesTab::Feedback;
    let scope = Scope::properties(bp, f.app, ui.ctx(), app);
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return false; };
    let eligible = visit.eligible;
    if scope == Some(visit.flow.scope) && !visit.blocked && feedback_ui_clear(ui) {
        visit.poll(bp, &f.app.state, ui.ctx());
    }
    if eligible != visit.eligible {
        // Tab count can change rail pitch. Never carry a held input across it.
        let focus = bp.focus.current;
        retire_feedback_press(bp, focus);
    }
    let offered = scope == Some(visit.flow.scope) && (visit.offered(active)
        || (visit.eligible && properties_live(bp, f.app, ui.ctx(), visit.flow.scope)));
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
    } else if active && reopen && visit.selected && !visit.blocked && !visit.unverified
        && feedback_ui_clear(ui) && properties_live(bp, f.app, ui.ctx(), scope)
        && let Some(command) = visit.flow.recheck(&f.app.state)
    {
        // Selecting the current failed tab is the same explicit fresh read
        // as Retry; keep only the same-scope local draft.
        retire_feedback_press(bp, Some(GamePropertiesTab::Feedback.id()));
        f.app.client.send(command);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    } else if active && (!visit.selected || reopen) && !visit.unverified
        && (visit.blocked || visit.flow.view.is_none() || matches!(visit.flow.event, Event::Failed(_) | Event::Cancelled))
        && feedback_ui_clear(ui) && properties_live(bp, f.app, ui.ctx(), scope)
        && let Some((view, command)) = f.app.state.open_compatibility_feedback(scope.app)
    {
        let revision = visit.flow.revision.wrapping_add(1);
        visit.withdraw();
        // The old lease may have crossed the write boundary. In that case
        // retaining the truthful terminal notice beats opening a new editor.
        if !visit.unverified {
            visit.flow = DetailVisit::for_host(scope, view, Host::Properties);
            visit.flow.revision = revision;
            visit.blocked = false;
            f.app.client.send(command); // explicit return to the tab, fresh read only
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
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
            _ => result_label(event).unwrap_or(t!("Feedback unavailable.")),
        }]
    }
}
pub(super) fn paint_properties(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>, app: AppId, area: Rect, clip: Rect, s: f32) -> f32 {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return 0.0; };
    let scope_ok = Scope::properties(bp, f.app, ui.ctx(), app) == Some(visit.flow.scope);
    let active = scope_ok && !visit.blocked && !visit.unverified && visit.selected && feedback_ui_clear(ui)
        && properties_live(bp, f.app, ui.ctx(), visit.flow.scope);
    let height = if scope_ok && !visit.blocked && !visit.unverified && visit.flow.stage != Stage::Hidden {
        visit.flow.paint(bp, ui, app, area, clip, s, active)
    } else {
        let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        let mut y = area.top();
        for message in properties_status(f.app.state.online(), scope_ok && visit.unverified,
            if scope_ok && !visit.blocked { visit.flow.event } else { Event::Cancelled }) {
            let ink = wrapped(&painter, message, ui::widgets::font(18.0 * s), area.width(), SpPalette::HIGH_EMPHASIS);
            painter.galley(pos2(area.left(), y), ink.clone(), SpPalette::HIGH_EMPHASIS);
            y += ink.size().y + 8.0 * s;
        }
        if scope_ok && !visit.blocked && let Some(draft) = visit.flow.draft_label() {
            let ink = wrapped(&painter, &draft, ui::widgets::font(16.0 * s), area.width(), SpPalette::GREYNEUTRAL_12);
            painter.galley(pos2(area.left(), y), ink.clone(), SpPalette::GREYNEUTRAL_12);
            y += ink.size().y + 8.0 * s;
        }
        y - area.top()
    };
    bp.properties_compat_feedback = Some(visit);
    height
}
pub(super) fn finish_properties(bp: &mut BigPicture, ui: &Ui, f: &mut Frame<'_>) {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return; };
    let intent = visit.flow.intent.take();
    if !properties_live(bp, f.app, ui.ctx(), visit.flow.scope) { visit.block(bp); }
    if visit.selected && !visit.blocked && !visit.unverified && feedback_ui_clear(ui)
        && bp.manage.property_tab == GamePropertiesTab::Feedback && let Some(intent) = intent
    {
        let revision = visit.flow.revision;
        visit.poll(bp, &f.app.state, ui.ctx());
        if visit.flow.revision == revision && !visit.unverified {
            if intent == Intent::Close {
                visit.withdraw();
                retire_feedback_press(bp, Some(GamePropertiesTab::Feedback.id()));
            } else { apply_current_intent(bp, f, &mut visit.flow, intent, revision); }
        }
        ui.ctx().request_repaint();
    }
    bp.properties_compat_feedback = Some(visit);
}
fn consume_properties_back(bp: &mut BigPicture) -> bool {
    let Some(mut visit) = bp.properties_compat_feedback.take() else { return false; };
    let owns = properties_uncovered(bp) && visit.selected && !visit.blocked
        && bp.page() == Page::GameManage(visit.flow.scope.app) && bp.page_focus_epoch == visit.flow.scope.visit
        && bp.manage.property_tab == GamePropertiesTab::Feedback && visit.flow.visible
        && matches!(visit.flow.stage, Stage::Reasons(_) | Stage::Confirm(_) | Stage::Rechecking | Stage::Result);
    if owns && !edit_reasons(bp, &mut visit.flow) {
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
        (bp, state, PropertiesVisit { flow, eligible: true, selected: true, blocked: false, unverified: false })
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
            (Event::Failed(Error::Unverified), 0),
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
                assert!(v.recheck(&state).is_none());
            }
            v.event = Event::Failed(Error::Changed);
            assert!(v.controls().iter().any(|(_, _, action)| *action == Intent::Retry));
            let read = v.recheck(&state).expect("synthetic read only");
            drop(read);
            assert!(v.scope == scope && v.host == host);
            assert!(v.stage == Stage::Rechecking);
            assert_eq!(v.opener, Some(opener));
            assert!(v.event == Event::Loading && v.review.is_none() && !v.offered);
            assert!(v.intent.is_none() && v.presented.is_none());
            assert!(v.recheck(&state).is_none());
            assert!(v.apply(&state, Intent::Confirm).is_none());
            let offline = boxed_client_state();
            v.stage = Stage::Result;
            v.event = Event::Failed(Error::Busy);
            assert!(v.recheck(&offline).is_none());
        }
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
        drop(visit.flow.recheck(&state).expect("new read-only request"));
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
}
