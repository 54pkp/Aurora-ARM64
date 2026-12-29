//! Current detail compatibility feedback. The client owns the RPC, scoped
//! receipt and one-use review proof. No cached eligibility or inferred vote.
use client::compatibility_feedback::{Choice, Error, Event, Opinion, Reason, Reasons, Review, State, View};
use egui::{pos2, vec2, Color32, Id, Rect, Ui};
use model::{AppId, SteamId};
use i18n::t;
use super::super::{BigPicture, Frame, Page, focus::Place};
use super::super::steam_skin::SpPalette;
use super::detail::DetailTab;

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
enum Stage { Offer, Reasons(u8), Confirm(Choice), Result, Hidden }
#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent { Agree, Disagree, Ignore, Toggle(usize), ReviewReasons, Confirm, Close }
fn choice_for_reasons(bits: u8) -> Choice {
    Choice::Disagree(Reasons::selected(REASONS.into_iter().enumerate()
        .filter(|(index, _)| bits & (1 << *index) != 0).map(|(_, reason)| reason)))
}
fn observed(event: Event) -> Option<State> {
    match event {
        Event::Ready(s) | Event::Reviewing { observed: s, .. }
        | Event::AlreadyRecordedOpinion(s) | Event::ConfirmedOpinion(s) => Some(s),
        _ => None,
    }
}
fn result_label(event: Event) -> Option<&'static str> {
    match event {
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
    scope: Scope,
    view: Option<View>,
    review: Option<Review>,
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
        Self { scope, view: Some(view), review: None, event: Event::Loading,
            offered: false, stage: Stage::Hidden, revision: 0, presented: None,
            intent: None, opener: None, current_rows: Vec::new(), owned_ids: Vec::new(), visible: false }
    }
    fn set_stage(&mut self, stage: Stage) {
        if self.stage != stage {
            self.stage = stage;
            self.revision = self.revision.wrapping_add(1);
            self.presented = None;
            self.intent = None;
        }
    }
    pub(crate) fn withdraw(&mut self) {
        if let Some(mut view) = self.view.take() { self.event = view.withdraw(); }
        self.review = None;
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
        self.event = view.poll(state, self.scope.app);
        match self.event {
            Event::Ready(seen) if !self.offered && detail_offer(seen) => {
                self.offered = true;
                self.set_stage(Stage::Offer);
            }
            Event::Ready(seen) if !detail_offer(seen) => self.withdraw(),
            Event::Loading | Event::Submitting => {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
                if self.event == Event::Submitting { self.set_stage(Stage::Result); }
            }
            Event::ConfirmedOpinion(_) | Event::AlreadyRecordedOpinion(_) | Event::Failed(_) if self.offered => {
                self.review = None; self.set_stage(Stage::Result);
            }
            Event::Cancelled | Event::Failed(_) => self.withdraw(),
            _ => {}
        }
    }
    fn row_id(&self, index: usize) -> Id {
        Id::new(("detail-compat-feedback", self.scope.visit, self.revision, index))
    }
    fn begin_review(&mut self, state: &client::State, choice: Choice) {
        if let Some(review) = self.view.as_mut().and_then(|v| v.review(state, self.scope.app, choice)) {
            self.review = Some(review);
            self.set_stage(Stage::Confirm(choice));
        }
    }
    fn apply(&mut self, state: &client::State, intent: Intent) -> Option<client::Command> {
        // The real service projection remains current independently of the
        // local choice. There is no write on selection or reason toggling.
        if !observed(self.event).is_some_and(detail_offer) { return None; }
        match (self.stage, intent) {
            (Stage::Offer, Intent::Agree) => self.begin_review(state, Choice::Agree),
            (Stage::Offer, Intent::Ignore) => self.begin_review(state, Choice::Ignore),
            (Stage::Offer, Intent::Disagree) => self.set_stage(Stage::Reasons(0)),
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
            Stage::Offer => vec![(t!("Agree"), None, Intent::Agree), (t!("Disagree"), None, Intent::Disagree),
                (t!("Ignore"), None, Intent::Ignore)],
            Stage::Reasons(bits) => {
                let mut rows: Vec<_> = REASONS.into_iter().enumerate().map(|(i, reason)|
                    (reason_label(reason), Some(bits & (1 << i) != 0), Intent::Toggle(i))).collect();
                rows.push((t!("Review"), None, Intent::ReviewReasons));
                rows
            }
            Stage::Confirm(_) => vec![(t!("Confirm"), None, Intent::Confirm)],
            Stage::Result => Vec::new(),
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
            Stage::Result => t!("Compatibility feedback"),
            Stage::Hidden => "",
        }
    }
    fn confirmation(&self) -> Option<String> {
        match self.stage {
            Stage::Confirm(Choice::Agree) => Some(opinion_label(Opinion::Agree).into()),
            Stage::Confirm(Choice::Ignore) => Some(opinion_label(Opinion::Ignore).into()),
            Stage::Confirm(Choice::Disagree(bits)) => {
                let mut text = opinion_label(Opinion::Disagree).to_owned();
                for reason in REASONS.into_iter().filter(|reason| bits.contains(*reason)) {
                    text.push_str("\n"); text.push_str(reason_label(reason));
                }
                Some(text)
            }
            _ => result_label(self.event).map(str::to_owned),
        }
    }
    /// A layout measured from the full text; every row lives in the existing
    /// detail scroller rather than a fixed-height modal that can crop actions.
    pub(super) fn paint(&mut self, bp: &mut BigPicture, ui: &Ui, app: AppId, area: Rect, clip: Rect, s: f32, active: bool) -> f32 {
        if self.stage == Stage::Hidden || self.scope.app != app || self.scope.visit != bp.page_focus_epoch
            || bp.page() != Page::Game(app) || self.scope.viewport != ui.ctx().viewport_id() {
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
        if !self.owns_focus(bp.focus.current) && bp.focus.current.is_some() { self.opener = bp.focus.current; }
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
        self.current_rows.clear();
        self.owned_ids.clear();
        let mut activated = None;
        for (index, (label, selected, intent)) in self.controls().into_iter().enumerate() {
            let text = match selected { Some(true) => format!("✓  {label}"), Some(false) => format!("□  {label}"), None => label.to_owned() };
            let galley = wrapped(&p, &text, ui::widgets::font_semibold(19.0 * s), width - 2.0 * pad, SpPalette::HIGH_EMPHASIS);
            let row = Rect::from_min_size(pos2(area.left(), y), vec2(width, (48.0 * s).max(galley.size().y + 16.0 * s)));
            let id = self.row_id(index);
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
        if stable && active && first { self.intent = activated; }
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
pub(in crate::bigpicture) fn consume_back(bp: &mut BigPicture) -> bool {
    let Some(mut visit) = bp.detail_compat_feedback.take() else { return false; };
    let owns = uncovered(bp) && bp.page() == Page::Game(visit.scope.app)
        && bp.page_focus_epoch == visit.scope.visit && visit.visible && visit.stage != Stage::Hidden;
    if owns { close(bp, &mut visit); }
    bp.detail_compat_feedback = Some(visit);
    owns
}
pub(in crate::bigpicture) fn retire(bp: &mut BigPicture) {
    if let Some(mut visit) = bp.detail_compat_feedback.take() { visit.withdraw(); }
}
pub(in crate::bigpicture) fn reconcile(bp: &mut BigPicture, app: &crate::app::SteamApp, ctx: &egui::Context) {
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
    if let Some(visit) = bp.detail_compat_feedback.as_mut() {
        if !candidate || !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99 {
            visit.withdraw();
        } else {
            visit.poll(&f.app.state, ui.ctx());
        }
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
        visit.poll(&f.app.state, ui.ctx());
        if visit.revision == revision {
            if intent == Intent::Close { close(bp, &mut visit); }
            else {
                if let Some(command) = visit.apply(&f.app.state, intent) { f.app.client.send(command); }
                if visit.revision != revision && visit.stage != Stage::Hidden {
                    let next = visit.row_id(match intent { Intent::Toggle(index) => index, _ => 0 });
                    bp.focus.take_press();
                    bp.focus.retire_drawer_pointer_for_repaint();
                    bp.focus.redirect_direction(next);
                    bp.preferred = Some(next);
                }
            }
        }
        ui.ctx().request_repaint();
    }
    bp.detail_compat_feedback = Some(visit);
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let mut state = client::State::default();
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
            let mut changed = client::State::default();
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
        ui::install_fonts(&ctx);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0,1.25,1.5] {
                for text in ["合成兼容性反馈：输入、性能与较长名称", "Синтетическая проверка совместимости и причин", "Synthetic compatibility feedback with a long description"] {
                    let text = text.repeat(5);
                    let g = wrapped(ui.painter(),&text,ui::widgets::font_semibold(19.0*s),210.0,Color32::WHITE);
                    assert_eq!(g.job.text,text);
                    assert!(!g.elided && g.size().x <= 211.0);
                    assert!(g.size().y > 48.0*s);
                }
            }
        }).textures_delta.clear();
    }
}
