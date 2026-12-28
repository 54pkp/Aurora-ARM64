//! Local, account-bound report review. No report service is configured in
//! this build. Never treat a preview or local ticket as external acceptance.
use super::Press;
use crate::bigpicture::osk;
use egui::{Context, Event, ImeEvent, Key, Rect, Ui};
use std::sync::atomic::{AtomicU64, Ordering};

const LIMIT: usize = 1024;
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope { pub account: u64, pub login: u64, pub drawer: u64, pub visit: u64 }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage { #[default] Home, Editing, Review, Confirm, Sending, Failed, Accepted }

/// A transport adapter must supply its verified identity; there is no
/// default endpoint, inferred URL, debug service, or auto-submit fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Service(u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket { scope: Scope, request: u64, service: Service }

#[derive(Default)]
struct Presentation {
    visible_frame: Option<u64>,
    armed_frame: Option<u64>,
    activated_frame: Option<u64>,
}

impl Presentation {
    fn observe(&mut self, frame: u64, visible: bool, activated: bool, neutral: bool) {
        // A frame in which this row was not actually painted must not
        // carry the prior review across an obscured or skipped pass.
        if !visible || self.visible_frame.is_some_and(|last|
            last != frame && last.checked_add(1) != Some(frame)) {
            *self = Self::default();
        }
        if !visible { return; }
        self.visible_frame = Some(frame);
        self.activated_frame = activated.then_some(frame);
        if !activated && neutral { self.armed_frame = Some(frame); }
    }

    fn authorizes(&self, frame: u64) -> bool {
        self.visible_frame == Some(frame) && self.activated_frame == Some(frame)
            && self.armed_frame.is_some_and(|armed| frame > armed)
    }
}

#[derive(Default)]
pub(super) struct Flow {
    account: Option<(u64, u64)>,
    scope: Option<Scope>,
    pub stage: Stage,
    draft: String,
    request: Option<Ticket>,
    receipt: Option<String>,
    presentation: Presentation,
    editor: Option<Editor>,
    retired_editor: bool,
    pub tour: Option<u8>,
}

impl Flow {
    pub(super) fn observe(&mut self, scope: Option<Scope>, visible: bool) {
        let owner = scope.map(|s| (s.account, s.login)).filter(|(a, l)| *a != 0 && *l != 0);
        if owner != self.account {
            self.leave();
            self.draft.clear();
            self.account = owner;
        }
        if self.scope != scope || !visible { self.leave(); }
        self.scope = scope.filter(|_| visible && owner.is_some());
    }
    pub(super) fn leave(&mut self) {
        self.retired_editor |= self.editor.take().is_some();
        self.request = None;
        self.presentation = Presentation::default();
        self.receipt = None;
        self.stage = Stage::Home;
        self.tour = None;
        self.scope = None;
    }
    pub(super) fn scope(&self) -> Option<Scope> { self.scope }
    pub(super) fn owner(&self) -> Option<(u64, u64)> { self.account }
    pub(super) fn restore_draft(&mut self, draft: String) { self.commit_draft(draft); }
    pub(super) fn draft(&self) -> &str { &self.draft }
    pub(super) fn receipt(&self) -> Option<&str> {
        (self.stage == Stage::Accepted && self.scope.is_some()).then_some(())?;
        self.receipt.as_deref()
    }
    pub(super) fn open(&mut self) -> bool {
        if self.scope.is_none() || self.stage != Stage::Home { return false; }
        self.stage = Stage::Editing; true
    }
    pub(super) fn edit_from_review(&mut self) {
        if matches!(self.stage, Stage::Review | Stage::Confirm | Stage::Failed) {
            self.stage = Stage::Editing; self.presentation = Presentation::default();
        }
    }
    pub(super) fn edit(&mut self, frame: u64) {
        if self.stage == Stage::Editing && self.editor.is_none() && let Some(scope) = self.scope {
            self.editor = Some(Editor::new(scope, self.draft.clone(), frame));
        }
    }
    fn valid_text(text: &str) -> bool {
        text.chars().count() <= LIMIT && !text.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    }
    fn commit_draft(&mut self, draft: String) {
        if Self::valid_text(&draft) { self.draft = draft; }
    }
    pub(super) fn review(&mut self) -> bool {
        if self.stage != Stage::Editing || self.scope.is_none() || self.draft.trim().is_empty() || !Self::valid_text(&self.draft) {
            return false;
        }
        self.stage = Stage::Review;
        self.presentation = Presentation::default();
        true
    }
    pub(super) fn presented(&mut self, frame: u64, visible: bool, activated: bool, neutral: bool) {
        if !matches!(self.stage, Stage::Review | Stage::Confirm) { return; }
        self.presentation.observe(frame, visible, activated, neutral);
    }
    pub(super) fn confirm(&mut self, frame: u64) -> bool {
        if self.stage != Stage::Review || self.scope.is_none() || !self.presentation.authorizes(frame) { return false; }
        self.stage = Stage::Confirm;
        self.presentation = Presentation::default();
        true
    }
    fn begin_send(&mut self, frame: u64, service: Option<Service>) -> Option<Ticket> {
        if self.stage != Stage::Confirm || !self.presentation.authorizes(frame) { return None; }
        let scope = self.scope?;
        self.presentation = Presentation::default();
        let Some(service) = service else { self.stage = Stage::Failed; return None; };
        let request = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        if request == 0 { self.stage = Stage::Failed; return None; }
        let ticket = Ticket { scope, request, service };
        self.request = Some(ticket);
        self.stage = Stage::Sending;
        Some(ticket)
    }
    // No configured verified receiver in the product. Local retry rechecks
    // the capability and always returns through review+fresh confirmation.
    pub(super) fn submit(&mut self, frame: u64) {
        let _ = self.begin_send(frame, None);
    }
    fn terminal(&mut self, ticket: Ticket, response: Result<String, ()>) -> bool {
        if self.stage != Stage::Sending || self.scope != Some(ticket.scope) || self.request != Some(ticket) { return false; }
        self.request = None;
        self.receipt = response.ok().filter(|id| !id.is_empty() && id.len() <= 128
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)));
        self.stage = if self.receipt.is_some() { Stage::Accepted } else { Stage::Failed };
        true
    }
    pub(super) fn back(&mut self) -> bool {
        if self.tour.take().is_some() { return true; }
        match self.stage {
            Stage::Home => return false,
            Stage::Confirm => self.stage = Stage::Review,
            Stage::Review => self.stage = Stage::Editing,
            _ => { self.stage = Stage::Home; self.request = None; self.receipt = None; }
        }
        self.presentation = Presentation::default();
        true
    }
    pub(super) fn retry(&mut self) {
        if self.stage == Stage::Failed && self.scope.is_some() {
            self.stage = Stage::Review;
            self.presentation = Presentation::default();
        }
    }
    pub(super) fn owns_input(&self) -> bool { self.editor.is_some() || self.retired_editor }
    pub(super) fn editor_open(&self) -> bool { self.editor.is_some() }
    pub(super) fn cancel_editor(&mut self) {
        if self.editor.take().is_some() { self.retired_editor = true; }
    }
    pub(super) fn editor_press(&mut self, p: Press, from_keys: bool) {
        if let Some(editor) = &mut self.editor && !from_keys {
            if matches!(p, Press::B | Press::ToggleOsk) { editor.cancel = true; editor.input = Default::default(); }
            else if !editor.cancel && editor.painted { editor.input.handle_press(p, false); }
        }
    }
    pub(super) fn capture_text(&mut self, ctx: &Context, valid: bool) {
        if !valid { self.cancel_editor(); }
        if !self.owns_input() { return; }
        let captured = ctx.input_mut(|i| {
            let mut out = Vec::new();
            i.events.retain(|event| {
                match event {
                    Event::Key { key: Key::F1 | Key::F2 | Key::Home, modifiers, .. } if modifiers.is_none() => return true,
                    Event::Ime(ImeEvent::Commit(text)) => out.push(Event::Text(text.clone())),
                    Event::Key { .. } | Event::Text(_) | Event::Paste(_) => out.push(event.clone()),
                    Event::Ime(_) | Event::Copy | Event::Cut => {}
                    _ => return true,
                }
                false
            });
            out
        });
        if let Some(e) = &mut self.editor {
            e.cancel |= captured.iter().any(osk::draft_escape_edge);
            e.events.extend(captured);
        }
    }
    pub(super) fn draw_editor(&mut self, ui: &Ui, screen: Rect, s: f32, theme: &ui::Theme, now: f64, valid: bool) {
        if !valid { self.cancel_editor(); }
        let result = self.editor.as_mut().and_then(|editor| editor.frame(ui, screen, s, theme, now));
        if let Some(commit) = result {
            if let Some(e) = self.editor.take() {
                if commit { self.commit_draft(e.text); }
            }
            self.retired_editor = true;
            ui.ctx().request_repaint();
        } else if self.editor.is_none() {
            self.retired_editor = false;
        }
    }
}

struct Editor {
    text: String,
    keyboard: osk::OskState,
    input: osk::OskInput,
    events: Vec<Event>,
    opened: u64,
    painted: bool,
    cancel: bool,
}
impl Editor {
    fn new(scope: Scope, text: String, frame: u64) -> Self {
        let mut keyboard = osk::OskState::game_draft();
        keyboard.allow_pinyin(i18n::language() == i18n::Lang::SimplifiedChinese);
        keyboard.sync_target(egui::Id::unique(("qam-report-editor", scope.account, scope.login, scope.drawer, scope.visit)), &text);
        Self { text, keyboard, input: Default::default(), events: Vec::new(), opened: frame, painted: false, cancel: false }
    }
    fn frame(&mut self, ui: &Ui, screen: Rect, s: f32, theme: &ui::Theme, now: f64) -> Option<bool> {
        if self.cancel { return Some(false); }
        if ui.ctx().cumulative_frame_nr() <= self.opened { ui.ctx().request_repaint(); return None; }
        if !self.events.is_empty() {
            let events = std::mem::take(&mut self.events);
            let outside = ui.ctx().input_mut(|i| std::mem::replace(&mut i.events, events));
            let before = self.text.clone();
            let caret = self.keyboard.caret;
            let selected = self.keyboard.selected_all;
            let (changed, _) = osk::edit_physical_segment(&mut self.keyboard, &mut self.text, ui.ctx(), false, false, true, false);
            ui.ctx().input_mut(|i| i.events = outside);
            if !Flow::valid_text(&self.text) {
                self.text = before; self.keyboard.caret = caret; self.keyboard.selected_all = selected;
            } else if changed { ui.ctx().request_repaint(); }
        }
        let input = std::mem::take(&mut self.input);
        for action in osk::draw_overlay(&mut self.keyboard, ui, theme, s, screen, now, i18n::t!("Done"), input) {
            let result = osk::apply_overlay_action(&mut self.keyboard, &mut self.text, action, Some(LIMIT), false);
            if result.hide { return Some(false); }
            if result.submitted { return Some(true); }
            if result.changed { ui.ctx().request_repaint(); }
        }
        self.painted = true;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn scope() -> Scope { Scope { account: 1, login: 2, drawer: 3, visit: 4 } }
    fn confirm(flow: &mut Flow, at: u64) {
        assert!(flow.review());
        flow.presented(at, true, false, true);
        assert!(!flow.confirm(at));
        flow.presented(at+1, true, true, false);
        assert!(flow.confirm(at+1));
        flow.presented(at+2, true, false, true);
        flow.presented(at+3, true, true, false);
    }
    #[test]
    fn w13_report_unconfigured_fails_without_send_and_retains_draft() {
        let mut f = Flow::default();
        f.observe(Some(scope()), true);
        assert!(f.open());
        f.commit_draft("Synthetic issue".into());
        confirm(&mut f, 1);
        assert!(f.begin_send(4, None).is_none());
        assert_eq!(f.stage, Stage::Failed);
        assert_eq!(f.draft(), "Synthetic issue");
        f.retry();
        assert_eq!(f.stage, Stage::Review);
        assert!(!f.confirm(5));
    }
    #[test]
    fn w13_report_rejected_retry_and_late_receipt_after_visit_or_login() {
        let mut f = Flow::default();
        let a = scope();
        f.observe(Some(a), true);
        assert!(f.open());
        f.commit_draft("Fixture".into());
        confirm(&mut f, 1);
        let old = f.begin_send(4, Some(Service(8))).unwrap();
        assert_eq!(f.stage, Stage::Sending);
        assert!(f.terminal(old, Err(())));
        assert_eq!(f.stage, Stage::Failed);
        f.retry();
        f.presented(5, true, false, true);
        f.presented(6, true, true, false);
        assert!(f.confirm(6));
        f.presented(7, true, false, true);
        f.presented(8, true, true, false);
        let new = f.begin_send(8, Some(Service(8))).unwrap();
        assert_ne!(old, new);
        assert!(!f.terminal(old, Ok("stale".into())));
        assert!(f.terminal(new, Ok("CASE-12".into())));
        assert_eq!(f.receipt(), Some("CASE-12"));
        f.leave();
        f.observe(Some(Scope { visit: 5, ..a }), true);
        assert_eq!(f.draft(), "Fixture");
        assert!(!f.terminal(new, Ok("stale".into())));
        f.observe(Some(Scope { login: 3, visit: 6, ..a }), true);
        assert!(f.draft().is_empty());
    }
    #[test]
    fn w37_report_cannot_confirm_from_skipped_paint_or_new_visit() {
        let mut f = Flow::default();
        let a = scope();
        f.observe(Some(a), true);
        assert!(f.open()); f.commit_draft("Fixture".into()); assert!(f.review());
        f.presented(1, true, false, true);
        f.presented(3, true, true, false); // skipped visible frame
        assert!(!f.confirm(3));
        f.presented(4, true, false, true);
        assert!(!f.confirm(5)); // no current handler/visible row
        f.presented(5, true, false, false); // holds are allowed across visible frames
        f.presented(6, true, true, false);
        assert!(f.confirm(6));
        f.presented(7, true, false, true);
        f.presented(8, false, true, false);
        assert!(f.begin_send(8, Some(Service(8))).is_none());
        f.observe(Some(Scope { visit: a.visit + 1, ..a }), true);
        assert!(f.begin_send(8, Some(Service(8))).is_none());
        assert_eq!(f.stage, Stage::Home);
        assert_eq!(f.draft(), "Fixture");
        assert!(f.receipt().is_none());
    }

    #[test]
    fn w13_report_cropped_or_same_frame_confirmation_is_not_authority() {
        let mut f = Flow::default();
        f.observe(Some(scope()), true);
        assert!(f.open()); f.commit_draft("Fixture".into()); assert!(f.review());
        f.presented(1, true, false, true);
        f.presented(2, false, false, true);
        assert!(!f.confirm(3));
        f.presented(4, true, false, true);
        f.presented(5, true, true, false);
        assert!(f.confirm(5));
        f.presented(5, true, true, true);
        assert!(f.begin_send(5, Some(Service(1))).is_none());
        assert_eq!(f.stage, Stage::Confirm);
    }
}
