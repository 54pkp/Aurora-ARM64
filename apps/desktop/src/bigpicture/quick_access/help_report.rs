//! Local, account-bound optional draft review for the public discussions link.
//! The draft never leaves this app; the only action copies the fixed public URL.
use super::{Press, help_discussions};
use crate::bigpicture::osk;
use egui::{Context, Event, ImeEvent, Key, Rect, Ui};

const LIMIT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scope { pub account: u64, pub login: u64, pub drawer: u64, pub visit: u64 }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage { #[default] Home, Editing, Review, Confirm }

#[derive(Default)]
struct Presentation {
    observed_frame: Option<u64>,
    visible_frame: Option<u64>,
    armed_frame: Option<u64>,
    activated_frame: Option<u64>,
}

impl Presentation {
    fn observe(&mut self, frame: u64, visible: bool, activated: bool, neutral: bool) {
        let duplicate = self.observed_frame == Some(frame);
        self.observed_frame = Some(frame);
        // A frame in which this row was not actually painted must not
        // carry the prior review across an obscured or skipped pass.
        if !visible || self.visible_frame.is_some_and(|last|
            last != frame && last.checked_add(1) != Some(frame)) {
            self.visible_frame = None;
            self.armed_frame = None;
            self.activated_frame = None;
        }
        // A later multi-pass redraw in the same frame must not overwrite the
        // first pass's armed_frame or activated_frame.
        if !visible || duplicate { return; }
        self.visible_frame = Some(frame);
        self.activated_frame = activated.then_some(frame);
        if !activated && neutral { self.armed_frame = Some(frame); }
    }

    fn authorizes(&self, frame: u64) -> bool {
        self.visible_frame == Some(frame) && self.activated_frame == Some(frame)
            && self.armed_frame.is_some_and(|armed| frame > armed)
    }
}

#[derive(Clone, Copy)]
enum RetiredEditor {
    AwaitingPaint,
    Painted(u64),
}

#[derive(Default)]
pub(super) struct Flow {
    account: Option<(u64, u64)>,
    scope: Option<Scope>,
    pub stage: Stage,
    draft: String,
    discussions: help_discussions::LinkCopy,
    presentation: Presentation,
    editor: Option<Editor>,
    retired_editor: Option<RetiredEditor>,
    native_ime_retired: bool,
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
        self.cancel_editor();
        self.discussions.observe(None);
        self.presentation = Presentation::default();
        self.stage = Stage::Home;
        self.tour = None;
        self.scope = None;
    }
    pub(super) fn scope(&self) -> Option<Scope> { self.scope }
    pub(super) fn owner(&self) -> Option<(u64, u64)> { self.account }
    pub(super) fn restore_draft(&mut self, draft: String) { self.commit_draft(draft); }
    pub(super) fn draft(&self) -> &str { &self.draft }
    pub(super) fn observe_discussions(&mut self, scope: Option<help_discussions::Visit>) {
        self.discussions.observe(scope);
    }
    pub(super) fn copy_available(&self) -> bool { self.discussions.available() }
    pub(super) fn copy_requested(&self) -> bool { self.discussions.requested() }
    pub(super) fn record_queued_copy(&mut self, frame: u64) { self.discussions.record_queued_copy(frame); }
    pub(super) fn present_copy(&mut self, frame: u64, visible: bool, activated: bool, neutral: bool)
        -> Option<&'static str>
    {
        let surface = match self.stage {
            Stage::Home => help_discussions::Surface::Entry,
            Stage::Confirm => help_discussions::Surface::DraftReview,
            _ => return None,
        };
        self.discussions.present(surface, frame, visible, activated, neutral)
    }
    pub(super) fn open(&mut self) -> bool {
        if self.scope.is_none() || self.stage != Stage::Home { return false; }
        self.discussions.reset_action();
        self.stage = Stage::Editing; true
    }
    pub(super) fn edit_from_review(&mut self) {
        if matches!(self.stage, Stage::Review | Stage::Confirm) {
            self.discussions.reset_action();
            self.stage = Stage::Editing; self.presentation = Presentation::default();
        }
    }
    pub(super) fn edit(&mut self, frame: u64) {
        if self.stage == Stage::Editing && self.editor.is_none() && let Some(scope) = self.scope {
            self.install_editor(Editor::new(scope, self.draft.clone(), frame));
        }
    }
    fn install_editor(&mut self, mut editor: Editor) {
        editor.native_ime_retired = self.native_ime_retired;
        self.editor = Some(editor);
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
        self.discussions.reset_action();
        self.stage = Stage::Review;
        self.presentation = Presentation::default();
        true
    }
    pub(super) fn presented(&mut self, frame: u64, visible: bool, activated: bool, neutral: bool) {
        if self.stage != Stage::Review { return; }
        self.presentation.observe(frame, visible, activated, neutral);
    }
    pub(super) fn confirm(&mut self, frame: u64) -> bool {
        if self.stage != Stage::Review || self.scope.is_none() || !self.presentation.authorizes(frame) { return false; }
        self.discussions.reset_action();
        self.stage = Stage::Confirm;
        self.presentation = Presentation::default();
        true
    }
    pub(super) fn back(&mut self) -> bool {
        if self.tour.take().is_some() { return true; }
        match self.stage {
            Stage::Home => { self.discussions.reset_action(); return false; },
            Stage::Confirm => self.stage = Stage::Review,
            Stage::Review => self.stage = Stage::Editing,
            Stage::Editing => self.stage = Stage::Home,
        }
        self.discussions.reset_action();
        self.presentation = Presentation::default();
        true
    }
    pub(super) fn owns_input(&self) -> bool { self.editor.is_some() || self.retired_editor.is_some() }
    pub(super) fn editor_open(&self) -> bool { self.editor.is_some() }
    fn take_editor(&mut self) -> Option<Editor> {
        let editor = self.editor.take()?;
        self.native_ime_retired = editor.native_ime_retired || editor.native_ime_composing
            || editor.pending_native_preedit(&[]);
        Some(editor)
    }
    pub(super) fn cancel_editor(&mut self) {
        if self.take_editor().is_some() {
            self.retired_editor = Some(RetiredEditor::AwaitingPaint);
        }
    }
    pub(super) fn editor_press(&mut self, p: Press, from_keys: bool) {
        if let Some(editor) = &mut self.editor && !from_keys {
            if matches!(p, Press::ToggleOsk) {
                editor.close();
            } else if matches!(p, Press::B) {
                // Resolve against the frame that owns the text and all other
                // controller edges, including RT queued in the same batch.
                editor.back_pending = true;
            } else if !editor.cancel && !editor.back_pending && editor.first_paint.is_some() {
                editor.input.handle_press(p, false);
            }
        }
    }
    pub(super) fn capture_text(&mut self, ctx: &Context, valid: bool) {
        if !valid { self.cancel_editor(); }
        if !self.owns_input() { return; }
        let frame = ctx.cumulative_frame_nr();
        let edit = self.editor.as_ref().is_some_and(|e| e.accepts_edit(frame));
        let cancel = self.editor.as_ref().is_some_and(|e| e.accepts_cancel(frame));
        let captured = ctx.input_mut(|i| take_report_text(&mut i.events, edit, cancel));
        if let Some(editor) = &mut self.editor {
            editor.capture(frame, captured);
        }
    }
    pub(super) fn draw_editor(&mut self, ui: &Ui, screen: Rect, s: f32, theme: &ui::Theme, now: f64, valid: bool) {
        if !valid { self.cancel_editor(); }
        let result = self.editor.as_mut().and_then(|editor| editor.frame(ui, screen, s, theme, now));
        if let Some(commit) = result {
            if let Some(e) = self.take_editor() {
                if commit { self.commit_draft(e.text); }
            }
            self.retired_editor = Some(RetiredEditor::Painted(ui.ctx().cumulative_frame_nr()));
            ui.ctx().request_repaint();
        } else if self.editor.is_none() {
            let frame = ui.ctx().cumulative_frame_nr();
            // A sizing/discarded pass can paint again in this same frame.
            // Keep old input owned by the retired editor throughout it.
            self.retired_editor = match self.retired_editor {
                Some(RetiredEditor::AwaitingPaint) => {
                    ui.ctx().request_repaint();
                    Some(RetiredEditor::Painted(frame))
                }
                Some(RetiredEditor::Painted(retired)) if retired == frame => self.retired_editor,
                _ => None,
            };
        }
    }
}

// The editor owns physical input even while its edit surface is unarmed.
// A fresh Escape for the established editor is Cancel, not an edit. Other
// disallowed input is dropped rather than banked across paint or retirement.
fn take_report_text(events: &mut Vec<Event>, edit: bool, cancel: bool) -> Vec<Event> {
    let mut captured = Vec::new();
    events.retain(|event| {
        match event {
            Event::Key { key: Key::F1 | Key::F2 | Key::Home, pressed, repeat, modifiers, .. }
                if modifiers.is_none() => return !*pressed || !*repeat,
            event if cancel && osk::draft_escape_edge(event) => {
                captured.push(event.clone());
            }
            Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Ime(_) => {
                if edit { captured.push(event.clone()); }
            }
            Event::Copy | Event::Cut => {}
            _ => return true,
        }
        false
    });
    captured
}

// Native IME and the in-app candidate strip are independent. Preserve ordinary
// text and normalize only committed native text, but keep candidate authority
// for the entire frame, including a terminal event followed by Enter or RT.
#[allow(deprecated)]
fn normalize_report_ime(
    events: &mut Vec<Event>, composing: &mut bool, retired: &mut bool,
    rearm_frame: &mut Option<u64>, frame: u64,
) -> bool {
    let mut owns_done = *composing;
    // A retired composing editor's Commit can arrive after the new editor
    // has armed for ordinary typing. Empty preedit/Enabled do not prove a
    // new composition; wait for a later frame after a nonterminal preedit.
    if *retired && rearm_frame.is_some_and(|seen| frame > seen) {
        *retired = false;
        *rearm_frame = None;
    }
    let quarantined = *retired;
    let saw_preedit = quarantined && events.iter().any(|event|
        matches!(event, Event::Ime(ImeEvent::Preedit { .. })));
    let terminal = quarantined && events.iter().any(|event| matches!(event,
        Event::Ime(ImeEvent::Commit(_) | ImeEvent::Disabled | ImeEvent::DeleteSurrounding { .. })));
    let echo = terminal.then(|| events.iter().enumerate().map(|(i, event)| {
        let Event::Text(value) = event else { return false; };
        [i.checked_sub(1), i.checked_add(1)].into_iter().flatten().any(|j|
            matches!(events.get(j), Some(Event::Ime(ImeEvent::Commit(text))) if value == text))
    }).collect::<Vec<_>>());
    let mut index = 0;
    events.retain_mut(|event| {
        let repeats_commit = echo.as_ref().is_some_and(|echo| echo[index]);
        index += 1;
        if repeats_commit { return false; }
        match event {
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                owns_done = true;
                *composing = !terminal && !text.is_empty();
            }
            Event::Ime(ImeEvent::Commit(text)) => {
                owns_done = true;
                *composing = false;
                if quarantined { return false; }
                *event = Event::Text(std::mem::take(text));
                return true;
            }
            Event::Ime(ImeEvent::Disabled) => {
                *composing = false;
            }
            Event::Ime(ImeEvent::DeleteSurrounding { .. }) => {
                owns_done = true;
                *composing = false;
            }
            Event::Ime(_) => {}
            _ => return true,
        }
        false
    });
    if terminal {
        *rearm_frame = None;
    } else if saw_preedit {
        *rearm_frame = (*composing).then_some(frame);
    }
    owns_done
}

fn fresh_report_enter(event: &Event) -> bool {
    matches!(event, Event::Key {
        key: Key::Enter, pressed: true, repeat: false, modifiers, ..
    } if modifiers.is_none())
}

// Reserve the resting shell even during the keyboard slide. The input
// belongs to this editor, while the underlying report still shows the
// last committed draft. Never store the live buffer in QA labels or IDs.
fn draft_band(screen: Rect, height: f32, top: bool, scale: f32) -> Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !height.is_finite() || height <= 0.0 {
        return None;
    }
    let h = (88.0 * scale).min(screen.height() - height);
    if h < 12.0 { return None; }
    let y = if top { screen.top() + height } else { screen.bottom() - height - h };
    Some(Rect::from_min_size(egui::pos2(screen.left(), y), egui::vec2(screen.width(), h)))
}

fn draft_origin(inner: Rect, cursor: Rect, text_height: f32) -> egui::Pos2 {
    let overflow = (text_height - inner.height()).max(0.0);
    let scroll = (cursor.center().y - inner.height() * 0.5).clamp(0.0, overflow);
    egui::pos2(inner.left(), inner.top() - scroll)
}

struct Editor {
    text: String,
    keyboard: osk::OskState,
    input: osk::OskInput,
    events: Vec<Event>,
    event_frame: Option<u64>,
    native_ime_composing: bool,
    native_ime_retired: bool,
    native_ime_rearm_frame: Option<u64>,
    // Physical paste/rollback and retiring a keyboard layer own their frame,
    // including later sizing/discarded passes.
    submit_block_frame: Option<u64>,
    back_frame: Option<u64>,
    back_pending: bool,
    opened: u64,
    first_paint: Option<u64>,
    cancel: bool,
}
impl Editor {
    fn new(scope: Scope, text: String, frame: u64) -> Self {
        Self::with_ui_language(scope, text, frame, i18n::language() == i18n::Lang::SimplifiedChinese)
    }

    fn with_ui_language(scope: Scope, text: String, frame: u64, chinese_ui: bool) -> Self {
        let mut keyboard = osk::OskState::game_draft();
        // The nonsecret draft can use any enabled layout. UI language only
        // chooses the initial layout; this private draft must not learn.
        keyboard.configure_private_field_pinyin(true, chinese_ui);
        keyboard.sync_target(egui::Id::unique(("qam-report-editor", scope.account, scope.login, scope.drawer, scope.visit)), &text);
        Self {
            text, keyboard, input: Default::default(), events: Vec::new(),
            event_frame: None, native_ime_composing: false, native_ime_retired: false,
            native_ime_rearm_frame: None, submit_block_frame: None,
            back_frame: None, back_pending: false,
            opened: frame, first_paint: None, cancel: false,
        }
    }

    fn accepts_edit(&self, frame: u64) -> bool {
        !self.cancel && self.back_frame != Some(frame)
            && self.first_paint.is_some_and(|painted| frame > painted)
    }

    fn accepts_cancel(&self, frame: u64) -> bool {
        !self.cancel && frame > self.opened
    }

    fn capture(&mut self, frame: u64, events: Vec<Event>) {
        let physical_back = self.accepts_cancel(frame) && events.iter().any(osk::draft_escape_edge);
        if std::mem::take(&mut self.back_pending) || physical_back {
            // Back owns the whole batch, including a preedit that has not
            // reached frame() yet. Its pending terminal must not cross visits.
            self.native_ime_retired |= self.native_ime_composing || self.pending_native_preedit(&events);
            self.native_ime_composing = false;
            self.native_ime_rearm_frame = None;
            self.back(frame);
            return;
        }
        if !self.accepts_edit(frame) || events.is_empty() { return; }
        if self.event_frame.replace(frame) != Some(frame) {
            self.events.clear();
        }
        self.events.extend(events);
    }

    fn pending_native_preedit(&self, current_capture: &[Event]) -> bool {
        // The root may already have captured the first preedit before the
        // controller Back/toggle arrives. It is still live native composition
        // even though the editor has not painted it yet.
        self.events.iter().chain(current_capture).any(|event|
            matches!(event, Event::Ime(ImeEvent::Preedit { text, .. }) if !text.is_empty()))
    }

    fn close(&mut self) {
        self.native_ime_retired |= self.pending_native_preedit(&[]);
        self.cancel = true;
        self.back_pending = false;
        self.input = Default::default();
        self.event_frame = None;
        self.events.clear();
    }

    fn back(&mut self, frame: u64) {
        if self.cancel || self.back_frame == Some(frame) { return; }
        self.native_ime_retired |= self.pending_native_preedit(&[]);
        if !self.keyboard.extended_popup_cancel() {
            if !self.keyboard.composing() {
                self.close();
                return;
            }
            // Shared OSK cancellation also retires the held confirmation
            // and clears the active Pinyin word without applying it.
            self.keyboard.retire_for_physical_text();
        }
        self.back_frame = Some(frame);
        self.submit_block_frame = Some(frame);
        self.input = Default::default();
        self.event_frame = None;
        self.events.clear();
    }

    fn take_events(&mut self, frame: u64) -> Vec<Event> {
        let events = std::mem::take(&mut self.events);
        if self.event_frame.take() == Some(frame) && self.accepts_edit(frame) {
            events
        } else {
            Vec::new()
        }
    }

    fn apply_physical_segment(&mut self, ctx: &Context, events: &mut Vec<Event>) -> (bool, bool) {
        if events.is_empty() {
            return (false, false);
        }
        ctx.input_mut(|i| i.events = std::mem::take(events));
        let (changed, _) = osk::edit_physical_segment(
            &mut self.keyboard, &mut self.text, ctx, false, false, true, false,
        );
        (changed, ctx.input(|i| i.events.iter().any(fresh_report_enter)))
    }

    fn edit_captured(&mut self, ctx: &Context, events: Vec<Event>) -> bool {
        let outside = ctx.input_mut(|i| std::mem::take(&mut i.events));
        let before = self.text.clone();
        let caret = self.keyboard.caret;
        let selected = self.keyboard.selected_all;
        let mut ordinary = Vec::new();
        let mut changed = false;
        let mut multiline_paste = false;
        for event in events {
            match event {
                Event::Paste(text) if text.contains(['\r', '\n']) => {
                    // Apply preceding caret/selection edits first. Report
                    // repro steps are multiline; shared OSK paste is not.
                    multiline_paste = true;
                    self.submit_block_frame = Some(ctx.cumulative_frame_nr());
                    changed |= self.apply_physical_segment(ctx, &mut ordinary).0;
                    if self.keyboard.accepts_input(ctx) {
                        self.keyboard.retire_for_physical_text();
                        let text = text.replace("\r\n", "\n").replace('\r', "\n");
                        changed |= osk::insert_text_at_caret_with_linebreaks(
                            &mut self.keyboard, &mut self.text, &text, None, false, true,
                        );
                    }
                }
                event => ordinary.push(event),
            }
        }
        let (changed_tail, enter) = self.apply_physical_segment(ctx, &mut ordinary);
        ctx.input_mut(|i| i.events = outside);
        if !Flow::valid_text(&self.text) {
            self.text = before;
            self.keyboard.caret = caret;
            self.keyboard.selected_all = selected;
            self.submit_block_frame = Some(ctx.cumulative_frame_nr());
            return false;
        } else if changed || changed_tail {
            ctx.request_repaint();
        }
        // Match shared physical edits: no Enter from a paste frame may
        // advance even the local Done action. Unowned events stay unmodified.
        !multiline_paste && enter
    }

    fn paint_draft(&self, ui: &Ui, band: Rect, s: f32, theme: &ui::Theme) {
        let band = band.intersect(ui.clip_rect());
        if band.width() < 20.0 || band.height() < 12.0 { return; }
        let p = ui.painter().with_clip_rect(band);
        p.rect_filled(band, 0.0, theme.raised);
        let inner = band.shrink2(egui::vec2((16.0 * s).min(band.width() * 0.1), (6.0 * s).min(band.height() * 0.12)));
        let font = ui::widgets::font((18.0 * s).min(inner.height() * 0.68));
        let p = p.with_clip_rect(inner);
        if self.text.is_empty() {
            osk::paint_single_line_field(&p, inner, "", i18n::t!("Edit report"), font, theme,
                ui.input(|i| i.time), true, 0, false);
            return;
        }
        let galley = p.layout(self.text.clone(), font, theme.text, inner.width());
        let caret = self.keyboard.caret.min(self.text.chars().count());
        let cursor = galley.pos_from_cursor(egui::text::CCursor::new(caret));
        let origin = draft_origin(inner, cursor, galley.size().y);
        if self.keyboard.selected_all {
            p.rect_filled(Rect::from_min_size(origin, galley.size()), 0.0, theme.accent.gamma_multiply(0.35));
        }
        p.galley(origin, galley, theme.text);
        let x = (origin.x + cursor.left()).clamp(inner.left() + 1.0, inner.right() - 1.0);
        p.vline(x, (origin.y + cursor.top())..=(origin.y + cursor.bottom()), egui::Stroke::new(2.0, theme.accent));
    }

    fn frame(&mut self, ui: &Ui, screen: Rect, s: f32, theme: &ui::Theme, now: f64) -> Option<bool> {
        let frame = ui.ctx().cumulative_frame_nr();
        if std::mem::take(&mut self.back_pending) { self.back(frame); }
        if self.cancel { return Some(false); }
        if frame <= self.opened { ui.ctx().request_repaint(); return None; }
        // The current owner needs the same layout for physical edits and
        // draft geometry as for the shared overlay drawn later in this pass.
        self.keyboard.sync_prefs(ui.ctx());
        let mut input = std::mem::take(&mut self.input);
        if !self.accepts_edit(frame) { input = Default::default(); }
        let was_composing = self.keyboard.composing();
        let mut events = self.take_events(frame);
        if normalize_report_ime(&mut events, &mut self.native_ime_composing, &mut self.native_ime_retired,
            &mut self.native_ime_rearm_frame, frame)
        {
            self.submit_block_frame = Some(frame);
        }
        if !events.is_empty() {
            input.rt |= self.edit_captured(ui.ctx(), events);
        }
        let allow_actions = self.accepts_edit(frame);
        if self.submit_block_frame == Some(frame) {
            // A rejected physical edit or a locally retired keyboard layer
            // cannot share an edge with Done/Enter/RT on any pass.
            self.keyboard.reserve_physical_draft_frame(ui.ctx());
        }
        let top = osk::overlay_dock_at_top_for_ctx(ui.ctx(), screen, s, &self.keyboard);
        let height = osk::overlay_height_for_ctx(ui.ctx(), screen, s, &self.keyboard);
        // Extended-key popups must paint above the draft.
        if let Some(band) = draft_band(screen, height, top, s) {
            self.paint_draft(ui, band, s, theme);
        }
        let composing = self.keyboard.composing();
        let actions = osk::draw_overlay(&mut self.keyboard, ui, theme, s, screen, now, i18n::t!("Done"), input);
        if was_composing || composing || self.keyboard.composing() {
            self.submit_block_frame = Some(frame);
        }
        // The first draw may see an old pointer release (including on another
        // pass of the same frame). It is not authority to edit or submit.
        if allow_actions {
            if actions.iter().any(|action| matches!(action, osk::OverlayAction::Hide | osk::OverlayAction::Escape)) {
                return Some(false);
            }
            let word_scalars = if composing {
                actions.iter().filter(|a| matches!(a, osk::OverlayAction::Char(_))).count()
            } else { 0 };
            let selection = self.keyboard.chat_selection_range(&self.text);
            let used = if self.keyboard.selected_all { 0 } else {
                self.text.chars().count().saturating_sub(selection.map_or(0, |span| span.len()))
            };
            // A selected word is one owner edit, not a sequence of scalar
            // inserts that can leave a clipped prefix at the draft limit.
            if word_scalars <= LIMIT.saturating_sub(used) {
                let before_word = (word_scalars != 0).then(|| (
                    self.text.clone(), self.keyboard.caret, self.keyboard.selected_all,
                ));
                for action in actions {
                    // Precheck the whole word, then apply without per-scalar
                    // clipping. A mixed action batch can move the selection:
                    // validate the result as a unit before retaining it.
                    let max = if word_scalars != 0 { None } else { Some(LIMIT) };
                    let result = osk::apply_overlay_action(&mut self.keyboard, &mut self.text, action, max, false);
                    if result.hide { return Some(false); }
                    if result.submitted && self.submit_block_frame != Some(frame) { return Some(true); }
                    if result.changed { ui.ctx().request_repaint(); }
                }
                if let Some((before, caret, selected)) = before_word && !Flow::valid_text(&self.text) {
                    self.text = before;
                    self.keyboard.caret = caret;
                    self.keyboard.selected_all = selected;
                }
            }
        }
        if !ui.is_sizing_pass() && !ui.ctx().will_discard() {
            self.first_paint.get_or_insert(frame);
        }
        None
    }
}

#[cfg(test)]
mod tests {
use crate::test_textures::FrameTextures;
    use super::*;
    fn scope() -> Scope { Scope { account: 1, login: 2, drawer: 3, visit: 4 } }
    fn copy_visit(s: Scope, online: bool) -> help_discussions::Visit {
        help_discussions::Visit { owner: Some((s.account,s.login)), transport: 1,
            drawer: s.drawer, visit: s.visit, page: 5, viewport: egui::ViewportId::ROOT, online }
    }
    fn confirm(flow: &mut Flow, at: u64) {
        assert!(flow.review());
        flow.presented(at, true, false, true);
        assert!(!flow.confirm(at));
        flow.presented(at+1, true, true, false);
        assert!(flow.confirm(at+1));
        flow.observe_discussions(Some(copy_visit(scope(), true)));
    }
    fn key(key: Key, repeat: bool) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat, modifiers: egui::Modifiers::NONE }
    }
    fn release(key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn w51_live_report_caret_stays_outside_both_keyboard_docks() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::pos2(31.0, 17.0), egui::vec2(640.0, 420.0));
        let text = "Step one\n設定とヘルプ\n".repeat(35);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for scale in [1.0, 1.42, 2.0] {
                for top in [false, true] {
                    let height = screen.height() - 44.0;
                    let band = draft_band(screen, height, top, scale).unwrap();
                    assert!(screen.contains_rect(band));
                    if top { assert!(band.top() >= screen.top() + height); }
                    else { assert!(band.bottom() <= screen.bottom() - height); }
                    let inner = band.shrink(5.0);
                    let galley = ui.painter().layout(text.clone(), ui::widgets::font(18.0), egui::Color32::WHITE, inner.width());
                    for caret in [0, 120, text.chars().count()] {
                        let cursor = galley.pos_from_cursor(egui::text::CCursor::new(caret));
                        let origin = draft_origin(inner, cursor, galley.size().y);
                        assert!((inner.top()..=inner.bottom()).contains(&(origin.y + cursor.center().y)));
                    }
                }
            }
        });
        textures.finish(&mut out);
        assert!(draft_band(screen, screen.height(), false, 2.0).is_none());
    }

    #[test]
    fn w39_report_shields_first_and_retiring_pass_without_eating_fresh_system_edges() {
        let mut raw = vec![
            Event::Paste("old surface".into()),
            Event::Ime(ImeEvent::Commit("old preedit".into())),
            key(Key::Enter, false),
            key(Key::F2, true),
            key(Key::F2, false),
            key(Key::Home, false),
            key(Key::F1, false),
        ];
        assert!(take_report_text(&mut raw, false, false).is_empty());
        assert_eq!(raw, [key(Key::F2, false), key(Key::Home, false), key(Key::F1, false)]);
        let mut f = Flow::default();
        f.observe(Some(scope()), true);
        assert!(f.open());
        f.edit(10);
        assert!(f.owns_input());
        f.cancel_editor();
        assert!(f.owns_input() && !f.editor_open());
    }

    #[test]
    fn w39_report_same_frame_owner_only_and_enter_has_no_repeat_authority() {
        let mut editor = Editor::new(scope(), String::new(), 10);
        editor.capture(10, vec![Event::Text("previous focus".into())]);
        editor.first_paint = Some(11);
        editor.capture(11, vec![Event::Paste("same paint".into())]);
        assert!(editor.take_events(11).is_empty());
        editor.capture(12, vec![Event::Text("missed pass".into())]);
        assert!(editor.take_events(13).is_empty());
        let mut raw = vec![key(Key::Enter, true), Event::Ime(ImeEvent::Commit("local".into()))];
        editor.capture(14, take_report_text(&mut raw, true, true));
        assert!(raw.is_empty(), "the editor owns the raw input exactly once");
        let mut pending = editor.take_events(14);
        // Capture preserves the IME event for the owning editor. The frame
        // converts it to text only after reserving that frame's Done action.
        assert_eq!(pending, [key(Key::Enter, true), Event::Ime(ImeEvent::Commit("local".into()))]);
        assert!(normalize_report_ime(
            &mut pending,
            &mut editor.native_ime_composing,
            &mut editor.native_ime_retired,
            &mut editor.native_ime_rearm_frame,
            14,
        ));
        assert_eq!(pending, [key(Key::Enter, true), Event::Text("local".into())]);
        assert!(!pending.iter().any(fresh_report_enter));
        assert!(fresh_report_enter(&key(Key::Enter, false)));
        assert!(editor.take_events(14).is_empty());
        editor.capture(15, vec![key(Key::Escape, false), key(Key::Enter, false)]);
        assert!(editor.cancel);
        assert!(editor.take_events(15).is_empty(), "Back wins over a same-frame confirmation");
    }

    #[test]
    fn w52_report_accepts_fresh_back_before_edit_arming_without_committing() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 630.0));
        let theme = ui::Theme::daylight();
        for controller in [false, true] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            ui::install_fonts(&ctx);
            let mut flow = Flow::default();
            flow.observe(Some(scope()), true);
            assert!(flow.open());
            flow.restore_draft("retained synthetic draft".into());

            let mut paint = |flow: &mut Flow, now: f64, events: Vec<Event>, opening: bool, pad_back: bool| {
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true,
                    screen_rect: Some(screen),
                    time: Some(now),
                    events,
                    ..Default::default()
                }, |ui| {
                    if opening {
                        flow.edit(ui.ctx().cumulative_frame_nr());
                    }
                    // Same routing as the QAM host: keyboard-derived B is
                    // never authoritative here; the physical edge is captured.
                    flow.editor_press(Press::B, !pad_back);
                    flow.capture_text(ui.ctx(), true);
                    flow.draw_editor(ui, screen, 1.5, &theme, now, true);
                });
                textures.finish(&mut out);
            };

            paint(&mut flow, 1.0, vec![key(Key::Escape, false), key(Key::Enter, false)], true, false);
            let editor = flow.editor.as_ref().expect("same-frame Escape belongs to the opener");
            assert!(editor.first_paint.is_none());
            assert!(!editor.cancel);
            paint(&mut flow, 1.05, vec![
                release(Key::Escape), release(Key::Enter), key(Key::Escape, false),
                Event::Paste("must not replace the draft".into()), key(Key::Enter, false),
            ].into_iter().filter(|event| !controller || !osk::draft_escape_edge(event)).collect(),
                false, controller);

            assert!(!flow.editor_open(), "both Back routes dismiss before edit arming");
            assert!(flow.owns_input(), "retirement still shields the underlying help row");
            assert_eq!(flow.stage, Stage::Editing, "do not close the underlying Report visit");
            assert_eq!(flow.draft(), "retained synthetic draft");
            assert!(!flow.copy_requested());
            paint(&mut flow, 1.18, vec![key(Key::Escape, true)], false, false);
            assert!(!flow.owns_input());
            assert_eq!(flow.stage, Stage::Editing, "repeat does not back out a second time");
        }
    }

    #[test]
    fn w52_m28j_report_retirement_shields_additional_paints_in_the_same_frame() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 630.0));
        let theme = ui::Theme::daylight();
        for route_hidden in [false, true] {
            let ctx = Context::default();
            let mut flow = Flow::default();
            flow.observe(Some(scope()), true);
            assert!(flow.open());
            flow.restore_draft("synthetic local draft".into());
            flow.edit(ctx.cumulative_frame_nr());

            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                ..Default::default()
            }, |ui| {
                if route_hidden {
                    flow.observe(Some(scope()), false);
                } else {
                    flow.editor_press(Press::B, false);
                }
                flow.draw_editor(ui, screen, 1.5, &theme, 1.0, !route_hidden);
                assert!(!flow.editor_open());
                assert!(flow.owns_input());
                // A repeated paint within the retirement frame must not
                // expose the report's parent rows to the ending input batch.
                flow.draw_editor(ui, screen, 1.5, &theme, 1.0, !route_hidden);
                assert!(flow.owns_input());
                assert_eq!(flow.draft(), "synthetic local draft");
                assert!(!flow.copy_requested());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);

            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                events: vec![key(Key::Enter, true)],
                ..Default::default()
            }, |ui| {
                flow.capture_text(ui.ctx(), !route_hidden);
                flow.draw_editor(ui, screen, 1.5, &theme, 1.05, !route_hidden);
                assert!(!flow.owns_input());
                assert_eq!(flow.stage, if route_hidden { Stage::Home } else { Stage::Editing });
                assert_eq!(flow.draft(), "synthetic local draft");
                assert!(!flow.copy_requested());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w52_offline_copy_needs_fresh_visible_review_and_back_retains_local_draft() {
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        flow.restore_draft("synthetic offline reproduction".into());
        confirm(&mut flow, 1);
        flow.observe_discussions(Some(copy_visit(scope(), false)));
        assert_eq!(flow.present_copy(4,true,true,false), None);
        assert!(!flow.copy_requested());
        assert_eq!(flow.present_copy(5,false,true,false), None);
        assert_eq!(flow.present_copy(6,true,false,true), None);
        assert_eq!(flow.present_copy(7,true,true,false), Some(help_discussions::URL));
        assert!(!flow.copy_requested());
        flow.record_queued_copy(7);
        assert!(flow.copy_requested());
        assert_eq!(flow.present_copy(7,true,true,false), None);
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Review);
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Editing);
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Home);
        assert!(!flow.back(), "next Back is available to the owner");
        assert_eq!(flow.draft(), "synthetic offline reproduction");
        assert!(!flow.copy_requested());
    }

    #[test]
    fn w50_report_editor_preserves_multiline_repro_paste_without_advancing() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 630.0));
        let theme = ui::Theme::daylight();
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        flow.restore_draft("replace this draft".into());

        let mut frame = |flow: &mut Flow, now: f64, events: Vec<Event>, open: bool, presses: &[Press]| {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(screen),
                time: Some(now),
                events,
                ..Default::default()
            }, |ui| {
                if open {
                    flow.edit(ui.ctx().cumulative_frame_nr());
                }
                for &press in presses { flow.editor_press(press, false); }
                flow.capture_text(ui.ctx(), true);
                flow.draw_editor(ui, screen, 1.0, &theme, now, true);
            });
            textures.finish(&mut out);
        };
        // The default Steam private keyboard has a real 160 ms input
        // arming gate. Give each simulated frame the same monotonic
        // input/paint clock, rather than leaving the slide at now=0.
        frame(&mut flow, 1.0, vec![], true, &[]);
        frame(&mut flow, 1.02, vec![], false, &[]); // first real OSK paint cannot edit
        frame(&mut flow, 1.04, vec![key(Key::Enter, false)], false, &[]);
        assert!(flow.editor_open(), "opening slide is not Done");
        assert_eq!(flow.draft(), "replace this draft");
        let select_all = Event::Key {
            key: Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers { ctrl: true, command: true, ..Default::default() },
        };
        let expected = "Step 1\n\u{6b65}\u{9aa4} 2\nStep 3\nStep 4 (end)";
        frame(&mut flow, 1.25, vec![
            release(Key::Enter), select_all,
            Event::Paste("Step 1\r\n\u{6b65}\u{9aa4} 2\rStep 3\nStep 4\u{0007}".into()),
            Event::Text(" (end)".into()),
            key(Key::Enter, false),
        ], false, &[]);
        assert_eq!(flow.editor.as_ref().unwrap().text, expected);
        assert_eq!(flow.draft(), "replace this draft", "paste is not Done");

        let too_long = format!("\n{}", "x".repeat(LIMIT));
        // A competing real controller R2 must not accept even a rejected
        // multiline-only paste (there is no ordinary Text event to claim it).
        frame(&mut flow, 1.45, vec![release(Key::Enter), Event::Paste(too_long)], false, &[Press::Rt]);
        assert_eq!(flow.editor.as_ref().unwrap().text, expected, "no partial paste");
        assert_eq!(flow.draft(), "replace this draft", "R2 cannot accept a paste frame");

        frame(&mut flow, 1.65, vec![key(Key::Enter, false)], false, &[]);
        assert!(!flow.editor_open());
        assert_eq!(flow.draft(), expected);
        assert_eq!(flow.stage, Stage::Editing);
        assert!(flow.review());
        assert_eq!(flow.stage, Stage::Review);
        assert!(!flow.copy_requested());
    }

    #[test]
    fn w51_multiline_only_paste_owns_done_and_back_preserves_unsent_draft() {
        let ctx = Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 630.0));
        let theme = ui::Theme::daylight();
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        flow.restore_draft("prior unsent".into());
        let mut frame = |flow: &mut Flow, now: f64, events: Vec<Event>, open: bool, presses: &[Press]| {
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(now), events,
                ..Default::default()
            }, |ui| {
                if open { flow.edit(ui.ctx().cumulative_frame_nr()); }
                for &press in presses { flow.editor_press(press, false); }
                flow.capture_text(ui.ctx(), true);
                flow.draw_editor(ui, screen, 1.0, &theme, now, true);
            });
            textures.finish(&mut out);
        };
        frame(&mut flow, 2.0, vec![], true, &[]);
        frame(&mut flow, 2.02, vec![], false, &[]);
        frame(&mut flow, 2.25, vec![Event::Paste("\nStep two".into()), key(Key::Enter, false)], false, &[Press::Rt]);
        assert_eq!(flow.editor.as_ref().unwrap().text, "prior unsent\nStep two");
        assert_eq!(flow.draft(), "prior unsent", "R2 is not a second authority over paste");
        frame(&mut flow, 2.45, vec![key(Key::Enter, true)], false, &[]);
        assert!(flow.editor_open(), "a held Enter cannot commit the draft");
        frame(&mut flow, 2.55, vec![release(Key::Enter)], false, &[]);
        frame(&mut flow, 2.65, vec![key(Key::Enter, false)], false, &[Press::Rt, Press::B]);
        assert!(!flow.editor_open(), "Back wins over competing Done");
        assert_eq!(flow.draft(), "prior unsent");
        assert_eq!(flow.stage, Stage::Editing);
        assert!(!flow.copy_requested());
    }

    struct W52ReportLanguage {
        ctx: Context,
        textures: FrameTextures,
        screen: Rect,
        theme: ui::Theme,
    }

    impl W52ReportLanguage {
        fn new() -> Self {
            let ctx = Context::default();
            ui::install_fonts(&ctx);
            crate::bigpicture::steam_skin_switch::publish_active_skin(
                &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
            Self {
                ctx,
                textures: FrameTextures::default(),
                screen: Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0)),
                theme: ui::Theme::daylight(),
            }
        }

        fn allow_chinese(&self, allowed: bool) {
            use crate::bigpicture::osk_prefs::{OskInputLanguage, OskPreferences};
            let mut enabled_languages = vec![OskInputLanguage::EnUsQwerty];
            if allowed { enabled_languages.push(OskInputLanguage::ZhCnPinyin); }
            let prefs = OskPreferences { enabled_languages, key_hover_haptics: false, ..Default::default() };
            self.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_osk_prefs"), prefs));
        }

        fn frame(&mut self, flow: &mut Flow, now: f64, events: Vec<Event>, open: bool, presses: &[Press]) {
            let mut input = Some((open, presses));
            let mut out = self.ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(self.screen),
                time: Some(now),
                events,
                ..Default::default()
            }, |ui| {
                if let Some((open, presses)) = input.take() {
                    if open {
                        assert_eq!(flow.stage, Stage::Editing);
                        assert!(!flow.editor_open());
                        let mut editor = Editor::with_ui_language(
                            flow.scope().unwrap(), flow.draft().to_owned(), ui.ctx().cumulative_frame_nr(), false,
                        );
                        editor.keyboard.nav_sounds = false;
                        flow.install_editor(editor);
                    }
                    for &press in presses { flow.editor_press(press, false); }
                }
                flow.capture_text(ui.ctx(), true);
                flow.draw_editor(ui, self.screen, 1.0, &self.theme, now, true);
            });
            self.textures.finish(&mut out);
        }

        fn settle(&mut self, flow: &mut Flow, t: f64) {
            self.frame(flow, t, vec![], true, &[]);
            self.frame(flow, t + 0.02, vec![], false, &[]);
            self.frame(flow, t + 0.25, vec![], false, &[]);
        }

        fn globe() -> egui::Id { egui::Id::unique(("bp-osk-k", 4usize, 1usize)) }

        fn press_globe(&mut self, flow: &mut Flow, t: f64) {
            let editor = flow.editor.as_mut().unwrap();
            assert!(editor.keyboard.focus.exists(Self::globe()), "Globe must be painted and registered");
            editor.keyboard.focus.current = Some(Self::globe());
            self.frame(flow, t, vec![], false, &[Press::A]);
        }
    }

    #[test]
    fn w52_report_english_globe_accepts_enabled_chinese_and_preserves_multiline_draft() {
        let mut h = W52ReportLanguage::new();
        h.allow_chinese(true);
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        flow.restore_draft("Synthetic draft".into());

        h.settle(&mut flow, 1.0);
        assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_language(), "EnUsQwerty");
        h.press_globe(&mut flow, 1.30);
        assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_language(), "ZhCnPinyin");
        h.frame(&mut flow, 1.40, vec![
            Event::Paste("\r\n\u{6b65}\u{9aa4} 2".into()), key(Key::Enter, false),
        ], false, &[Press::Rt]);
        assert_eq!(flow.editor.as_ref().unwrap().text, "Synthetic draft\n\u{6b65}\u{9aa4} 2");
        assert_eq!(flow.draft(), "Synthetic draft", "paste frame cannot commit via competing Done");
        h.frame(&mut flow, 1.50, vec![], false, &[Press::B, Press::Rt]);
        assert!(!flow.editor_open());
        assert_eq!(flow.draft(), "Synthetic draft");
        assert_eq!(flow.stage, Stage::Editing);
        assert!(!flow.copy_requested());
    }


    #[test]
    fn w53_report_editor_back_cancels_popup_and_preedit_before_closing_and_blocks_limit_submit() {
        use crate::bigpicture::osk_prefs::{OskInputLanguage, OskPreferences};

        fn report(text: &str) -> Flow {
            let mut flow = Flow::default();
            flow.observe(Some(scope()), true);
            assert!(flow.open());
            flow.restore_draft(text.to_owned());
            flow
        }

        fn spell_ceshi(h: &mut W52ReportLanguage, flow: &mut Flow, start: f64) {
            let draft = flow.draft().to_owned();
            // Globe retires the old layout's focus map. A neutral frame paints
            // the new map, and unpressed frames separate the real A taps.
            // Letter rows reserve column zero for Tab, Caps, and Shift.
            for (index, (row, column)) in [(3usize, 3usize), (1, 3), (2, 2), (2, 6), (1, 8)]
                .into_iter().enumerate()
            {
                let tap = start + index as f64 * 0.1;
                h.frame(flow, tap, vec![], false, &[]);
                let cap = egui::Id::unique(("bp-osk-k", row, column));
                let editor = flow.editor.as_mut().unwrap();
                assert_eq!(editor.keyboard.qa_preedit_len(), index, "a neutral frame never inserts or repeats");
                assert_eq!(editor.text, draft, "preedit stays out of the report text");
                assert!(editor.keyboard.focus.exists(cap), "painted spelling key is owned");
                editor.keyboard.focus.current = Some(cap);
                h.frame(flow, tap + 0.02, vec![], false, &[Press::A]);
                let editor = flow.editor.as_ref().unwrap();
                assert_eq!(editor.keyboard.qa_preedit_len(), index + 1, "one A tap inserts one letter");
                assert_eq!(editor.text, draft, "a letter tap does not commit the preedit");
                assert_eq!(flow.draft(), draft);
                assert!(!flow.copy_requested());
            }
            assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_preedit_len(), 5);
        }

        for pad in [false, true] {
            let mut h = W52ReportLanguage::new();
            h.allow_chinese(true);
            let mut flow = report("Retained local draft");
            h.settle(&mut flow, 1.0);
            h.press_globe(&mut flow, 1.30);
            assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_language(), "ZhCnPinyin");
            spell_ceshi(&mut h, &mut flow, 1.45);

            let mut events = vec![key(Key::Enter, false)];
            if !pad { events.push(key(Key::Escape, false)); }
            let presses: &[Press] = if pad { &[Press::Rt, Press::B, Press::Rt] } else { &[Press::Rt] };
            h.frame(&mut flow, 2.00, events, false, presses);
            let editor = flow.editor.as_ref().expect("Back must only retire active Pinyin");
            assert!(!editor.keyboard.composing());
            assert_eq!(editor.text, "Retained local draft");
            assert!(!flow.copy_requested());

            h.frame(&mut flow, 2.10, vec![release(Key::Enter), release(Key::Escape)], false, &[]);
            let events = if pad { vec![] } else { vec![key(Key::Escape, false)] };
            h.frame(&mut flow, 2.20, events, false, if pad { &[Press::B] } else { &[] });
            assert!(!flow.editor_open(), "the next fresh Back closes only the editor");
            assert_eq!(flow.stage, Stage::Editing);
            assert_eq!(flow.draft(), "Retained local draft");
        }

        for (language, expected, pad) in [
            (OskInputLanguage::FrFrAzerty, "FrFrAzerty", true),
            (OskInputLanguage::EsEsQwerty, "EsEsQwerty", false),
        ] {
            let mut h = W52ReportLanguage::new();
            let prefs = OskPreferences {
                enabled_languages: vec![OskInputLanguage::EnUsQwerty, language],
                key_hover_haptics: false,
                ..Default::default()
            };
            h.ctx.data_mut(|d| d.insert_temp(egui::Id::unique("aurora_osk_prefs"), prefs));
            let mut flow = report("Draft with accents");
            h.settle(&mut flow, 3.0);
            h.press_globe(&mut flow, 3.30);
            h.frame(&mut flow, 3.40, vec![], false, &[]);
            let editor = flow.editor.as_mut().unwrap();
            assert_eq!(editor.keyboard.qa_language(), expected);
            let cap = egui::Id::unique(("bp-osk-k", 1usize, 2usize));
            assert!(editor.keyboard.focus.exists(cap));
            assert!(editor.keyboard.open_extended_popup(
                cap, Rect::from_min_size(egui::pos2(180.0, 570.0), egui::vec2(54.0, 44.0)), 'e',
            ));
            h.frame(&mut flow, 3.50, vec![], false, &[]);
            assert!(flow.editor.as_ref().unwrap().keyboard.has_extended_popup());
            let mut events = vec![key(Key::Enter, false)];
            if !pad { events.push(key(Key::Escape, false)); }
            h.frame(&mut flow, 3.60, events, false, if pad { &[Press::B, Press::Rt] } else { &[Press::Rt] });
            let editor = flow.editor.as_ref().expect("Back must dismiss only the accent strip");
            assert!(!editor.keyboard.has_extended_popup());
            assert_eq!(editor.text, "Draft with accents");
            h.frame(&mut flow, 3.70, vec![release(Key::Enter), release(Key::Escape)], false, &[]);
            let events = if pad { vec![] } else { vec![key(Key::Escape, false)] };
            h.frame(&mut flow, 3.80, events, false, if pad { &[Press::B] } else { &[] });
            assert!(!flow.editor_open());
            assert_eq!(flow.draft(), "Draft with accents");
            assert!(!flow.copy_requested());
        }

        for (room, suffix) in [(1, ""), (2, "测试")] {
            let mut h = W52ReportLanguage::new();
            h.allow_chinese(true);
            let original = "x".repeat(LIMIT - room);
            let mut flow = report(&original);
            h.settle(&mut flow, 5.0);
            h.press_globe(&mut flow, 5.30);
            spell_ceshi(&mut h, &mut flow, 5.45);
            h.frame(&mut flow, 6.00, vec![], false, &[Press::Rt]);
            let editor = flow.editor.as_ref().expect("RT selecting a word is not Done");
            assert_eq!(editor.text, format!("{original}{suffix}"));
            assert_eq!(flow.draft(), original);
            if room == 1 {
                h.frame(&mut flow, 6.10, vec![Event::Paste("no".into()), key(Key::Enter, false)], false, &[Press::Rt]);
                assert_eq!(flow.editor.as_ref().unwrap().text, original, "no partial paste or same-frame submit");
                assert_eq!(flow.draft(), original);
            }
            assert!(!flow.copy_requested());
        }
    }

    #[test]
    fn w53_m43r_report_native_ime_does_not_complete_draft() {
        let mut h = W52ReportLanguage::new();
        h.allow_chinese(false);
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        flow.restore_draft("Local issue: ".into());
        h.settle(&mut flow, 1.0);

        let preedit = |text: &str| Event::Ime(ImeEvent::Preedit {
            text: text.into(), active_range_chars: None,
        });
        h.frame(&mut flow, 1.35, vec![preedit("shi")], false, &[]);
        h.frame(&mut flow, 1.45, vec![key(Key::Enter, false)], false, &[Press::Rt]);
        assert_eq!(flow.editor.as_ref().expect("candidate owns Done").text, "Local issue: ");
        assert_eq!(flow.draft(), "Local issue: ");

        let committed = "\u{8bd5}";
        h.frame(&mut flow, 1.55, vec![release(Key::Enter), preedit(""),
            Event::Ime(ImeEvent::Commit(committed.into())), key(Key::Enter, false)], false, &[Press::Rt]);
        assert_eq!(flow.editor.as_ref().expect("commit frame is not Done").text, format!("Local issue: {committed}"));
        assert_eq!(flow.draft(), "Local issue: ");
        h.frame(&mut flow, 1.65, vec![key(Key::Enter, true)], false, &[]);
        assert!(flow.editor_open(), "held candidate Enter does not become a fresh Done");
        h.frame(&mut flow, 1.75, vec![release(Key::Enter)], false, &[]);
        h.frame(&mut flow, 1.85, vec![key(Key::Enter, false)], false, &[]);
        assert!(!flow.editor_open());
        assert_eq!(flow.draft(), format!("Local issue: {committed}"));
        assert_eq!(flow.stage, Stage::Editing);
        assert!(!flow.confirm(20));
        assert!(flow.review());
        assert_eq!(flow.stage, Stage::Review);
        flow.presented(21, true, true, false);
        assert!(!flow.confirm(21), "a fresh, separately armed review action is still required");
        assert!(!flow.copy_requested());
    }

    #[test]
    fn w53_m43r_report_cover_retires_editor_without_discarding_committed_draft() {
        let mut h = W52ReportLanguage::new();
        h.allow_chinese(false);
        let mut flow = Flow::default();
        let scope = scope();
        flow.observe(Some(scope), true);
        assert!(flow.open());
        flow.restore_draft("Reviewed local draft".into());
        h.settle(&mut flow, 2.0);
        h.frame(&mut flow, 2.35, vec![Event::Ime(ImeEvent::Preedit {
            text: "ni".into(), active_range_chars: None,
        })], false, &[]);

        flow.observe(Some(scope), false);
        assert!(!flow.editor_open());
        assert!(flow.owns_input(), "occlusion still shields the retired editor");
        h.frame(&mut flow, 2.45, vec![Event::Ime(ImeEvent::Commit("late".into())),
            key(Key::Enter, false)], false, &[Press::B, Press::B, Press::Rt]);
        assert_eq!(flow.stage, Stage::Home);
        assert_eq!(flow.draft(), "Reviewed local draft");

        flow.observe(Some(scope), true);
        assert!(flow.open());
        h.settle(&mut flow, 2.55);
        let editor = flow.editor.as_ref().unwrap();
        assert_eq!(editor.text, "Reviewed local draft");
        assert!(!editor.native_ime_composing, "the new editor does not inherit candidate state");
        h.frame(&mut flow, 2.90, vec![release(Key::Enter)], false, &[Press::B, Press::B, Press::Rt]);
        assert!(!flow.editor_open());
        assert_eq!(flow.stage, Stage::Editing, "repeated Back stays within the retiring editor frame");
        assert_eq!(flow.draft(), "Reviewed local draft");
        assert!(!flow.copy_requested());
    }


    #[test]
    fn w53_m46a_report_reopen_cannot_accept_the_retired_native_ime_commit() {
        fn preedit(text: &str) -> Event {
            Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None })
        }

        for retirement in 0..3 {
            let mut h = W52ReportLanguage::new();
            h.allow_chinese(false);
            let mut flow = Flow::default();
            let old_scope = scope();
            flow.observe(Some(old_scope), true);
            assert!(flow.open());
            flow.restore_draft("Original local draft".into());
            h.settle(&mut flow, 1.0);
            if retirement == 1 {
                // Back and the first native preedit can arrive in one batch.
                h.frame(&mut flow, 1.35, vec![preedit("old")], false, &[Press::B]);
            } else {
                h.frame(&mut flow, 1.35, vec![preedit("old")], false, &[]);
                flow.observe(Some(old_scope), false);
            }
            assert!(!flow.editor_open());
            assert_eq!(flow.draft(), "Original local draft");
            let new_scope = if retirement == 2 { Scope { login: 3, ..old_scope } } else { old_scope };
            flow.observe(Some(new_scope), true);
            if flow.stage == Stage::Home { assert!(flow.open()); }
            if retirement == 2 {
                assert_eq!(flow.draft(), "");
                flow.restore_draft("New login draft".into());
            }
            let original = flow.draft().to_owned();
            h.settle(&mut flow, 2.0);

            let stale = "\u{65e7}";
            h.frame(&mut flow, 2.35, vec![preedit("stale"), preedit(""),
                Event::Ime(ImeEvent::Commit(stale.into())), Event::Text(stale.into()),
                key(Key::Enter, false)], false, &[Press::Rt]);
            assert_eq!(flow.editor.as_ref().expect("old terminal owns Done").text, original);
            assert_eq!(flow.draft(), original);
            assert!(!flow.copy_requested());

            h.frame(&mut flow, 2.45, vec![release(Key::Enter), preedit("new")], false, &[]);
            let fresh = "\u{65b0}";
            h.frame(&mut flow, 2.55, vec![preedit(""),
                Event::Ime(ImeEvent::Commit(fresh.into())), key(Key::Enter, false)], false, &[Press::Rt]);
            let edited = format!("{original}{fresh}");
            assert_eq!(flow.editor.as_ref().expect("fresh terminal is not Done").text, edited);
            assert_eq!(flow.draft(), original);
            h.frame(&mut flow, 2.65, vec![release(Key::Enter)], false, &[]);
            h.frame(&mut flow, 2.75, vec![key(Key::Enter, false)], false, &[]);
            assert!(!flow.editor_open());
            assert_eq!(flow.draft(), edited);
            assert!(!flow.copy_requested());
        }
    }

    #[test]
    fn w52_report_globe_obeys_disabled_and_live_revoked_chinese() {
        let mut h = W52ReportLanguage::new();
        h.allow_chinese(false);
        let mut flow = Flow::default();
        flow.observe(Some(scope()), true);
        assert!(flow.open());
        h.settle(&mut flow, 2.0);
        let k = &flow.editor.as_ref().unwrap().keyboard;
        assert_eq!(k.qa_language(), "EnUsQwerty");
        assert!(!k.focus.exists(W52ReportLanguage::globe()), "no unavailable layout choice");

        h.allow_chinese(true);
        h.frame(&mut flow, 2.35, vec![], false, &[]);
        h.press_globe(&mut flow, 2.45);
        assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_language(), "ZhCnPinyin");

        h.allow_chinese(false);
        h.frame(&mut flow, 2.55, vec![], false, &[]);
        let k = &flow.editor.as_ref().unwrap().keyboard;
        assert_eq!(k.qa_language(), "EnUsQwerty");
        assert!(!k.focus.exists(W52ReportLanguage::globe()));
        assert!(!flow.copy_requested());
    }

    #[test]
    fn w52_report_reopened_scope_does_not_inherit_chinese_or_old_input() {
        let mut h = W52ReportLanguage::new();
        h.allow_chinese(true);
        let mut flow = Flow::default();
        let owner = scope();
        flow.observe(Some(owner), true);
        assert!(flow.open());
        flow.restore_draft("Earlier local draft".into());
        h.settle(&mut flow, 3.0);
        h.press_globe(&mut flow, 3.30);
        assert_eq!(flow.editor.as_ref().unwrap().keyboard.qa_language(), "ZhCnPinyin");
        h.frame(&mut flow, 3.40, vec![Event::Paste("\nOld visit only".into())], false, &[]);
        assert_eq!(flow.editor.as_ref().unwrap().text, "Earlier local draft\nOld visit only");

        flow.observe(Some(Scope { visit: owner.visit + 1, ..owner }), true);
        assert!(!flow.editor_open());
        assert!(flow.owns_input(), "retiring owner still shields stale input");
        assert!(flow.open());
        h.frame(&mut flow, 3.50, vec![Event::Text("stale".into()), key(Key::Enter, false)], true, &[Press::A]);
        h.frame(&mut flow, 3.52, vec![Event::Paste("old release".into())], false, &[]);
        h.frame(&mut flow, 3.75, vec![], false, &[]);
        let editor = flow.editor.as_ref().unwrap();
        assert_eq!(editor.keyboard.qa_language(), "EnUsQwerty");
        assert_eq!(editor.text, "Earlier local draft");
        h.frame(&mut flow, 3.85, vec![], false, &[Press::B]);
        assert!(!flow.editor_open());
        assert_eq!(flow.stage, Stage::Editing);
        assert_eq!(flow.draft(), "Earlier local draft");
        assert!(!flow.copy_requested());
    }


    #[test]
    fn m48r_report_cancel_between_capture_passes_quarantines_the_old_native_ime() {
        fn preedit(text: &str) -> Event {
            Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None })
        }
        fn commit(text: &str) -> Event { Event::Ime(ImeEvent::Commit(text.into())) }

        fn frame<R>(ctx: &Context, events: Vec<Event>, mut run: impl FnMut(&Context) -> R) -> R {
            let mut receipt = None;
            let mut output = ctx.run_ui(egui::RawInput { focused: true, events, ..Default::default() }, |ui| {
                if receipt.is_none() { receipt = Some(run(ui.ctx())); }
            });
            crate::test_textures::finish_frame(ctx, &mut output);
            receipt.expect("real egui frame")
        }
        fn arm(ctx: &Context, flow: &mut Flow) {
            frame(ctx, vec![], |ctx| flow.edit(ctx.cumulative_frame_nr()));
            frame(ctx, vec![], |ctx| {
                // The overlay is already rendered at the raw input boundary.
                flow.editor.as_mut().unwrap().first_paint = Some(ctx.cumulative_frame_nr());
            });
        }
        fn normalized(ctx: &Context, flow: &mut Flow, events: Vec<Event>) -> (Vec<Event>, bool) {
            frame(ctx, events, |ctx| {
                flow.capture_text(ctx, true);
                let now = ctx.cumulative_frame_nr();
                let ed = flow.editor.as_mut().unwrap();
                let mut events = ed.take_events(now);
                let blocks_done = normalize_report_ime(&mut events, &mut ed.native_ime_composing,
                    &mut ed.native_ime_retired, &mut ed.native_ime_rearm_frame, now);
                (events, blocks_done)
            })
        }
        for (cancel, pending, expected) in [
            ("pad-back", "old", true),
            ("osk-toggle", "old", true),
            ("cover", "old", true),
            ("pad-back", "", false),
        ] {
            let ctx = Context::default();
            let scope = scope();
            let mut flow = Flow::default();
            flow.observe(Some(scope), true);
            assert!(flow.open());
            flow.restore_draft("Committed local draft".into());
            arm(&ctx, &mut flow);

            frame(&ctx, vec![preedit(pending)], |ctx| {
                // Both hosts capture raw text before routing controller edges;
                // the drawer then captures again before the editor paints.
                flow.capture_text(ctx, true);
                let ed = flow.editor.as_ref().unwrap();
                assert!(!ed.native_ime_composing, "not yet drawn");
                assert_eq!(ed.events, [preedit(pending)]);
                match cancel {
                    "pad-back" => {
                        flow.editor_press(Press::B, false);
                        flow.capture_text(ctx, true);
                        assert!(flow.editor.as_ref().unwrap().cancel);
                        flow.cancel_editor();
                    }
                    "osk-toggle" => {
                        flow.editor_press(Press::ToggleOsk, false);
                        assert!(flow.editor.as_ref().unwrap().cancel);
                        flow.cancel_editor();
                    }
                    _ => {
                        flow.observe(Some(scope), false);
                        assert_eq!(flow.stage, Stage::Home);
                        flow.observe(Some(scope), true);
                        assert!(flow.open());
                    }
                }
                assert!(!flow.editor_open());
                assert_eq!(flow.draft(), "Committed local draft");
                assert!(!flow.copy_requested());
            });

            arm(&ctx, &mut flow);
            let (events, blocks_done) = normalized(&ctx, &mut flow, vec![
                commit("terminal"), Event::Text("terminal".into()), key(Key::Enter, false)
            ]);
            assert!(blocks_done, "terminal frame owns Done: {cancel}");
            if expected {
                assert_eq!(events, [key(Key::Enter, false)], "old terminal or echo leaked: {cancel}");
                let (rearm, blocks_done) = normalized(&ctx, &mut flow, vec![preedit("new")]);
                assert!(rearm.is_empty() && blocks_done, "rearm frame still belongs to quarantine");
                let (fresh, blocks_done) = normalized(&ctx, &mut flow, vec![commit("fresh")]);
                assert!(blocks_done);
                assert_eq!(fresh, [Event::Text("fresh".into())]);
            } else {
                assert!(events.contains(&Event::Text("terminal".into())),
                    "empty preedit must not quarantine a legitimate direct commit");
            }
            assert_eq!(flow.draft(), "Committed local draft");
            assert_eq!(flow.stage, Stage::Editing);
            assert!(!flow.copy_requested());
        }
    }

    #[test]
    fn w13_report_without_managed_scope_cannot_copy_and_retains_draft() {
        let mut f = Flow::default();
        f.observe(Some(scope()), true);
        assert!(f.open());
        f.commit_draft("Synthetic issue".into());
        confirm(&mut f, 1);
        f.observe_discussions(None);
        assert_eq!(f.present_copy(4,true,false,true),None);
        assert_eq!(f.present_copy(5,true,true,false),None);
        assert!(!f.copy_requested());
        assert_eq!(f.draft(), "Synthetic issue");
        assert!(f.back());
        assert_eq!(f.stage, Stage::Review);
        assert!(!f.confirm(6));
    }
    #[test]
    fn w13_report_explicit_copy_and_late_activation_after_visit_or_login() {
        let mut f = Flow::default();
        let a = scope();
        f.observe(Some(a), true);
        assert!(f.open());
        f.commit_draft("Fixture".into());
        confirm(&mut f, 1);
        assert_eq!(f.present_copy(4,true,false,true),None);
        assert_eq!(f.present_copy(5,true,true,false),Some(help_discussions::URL));
        assert!(!f.copy_requested());
        f.record_queued_copy(5);
        assert!(f.copy_requested());
        assert_eq!(f.present_copy(5,true,true,false),None);
        assert_eq!(f.present_copy(6,true,true,false),None);
        f.leave();
        let b = Scope { visit:5,..a };
        f.observe(Some(b),true);
        f.observe_discussions(Some(copy_visit(b,true)));
        assert_eq!(f.stage,Stage::Home);
        assert_eq!(f.draft(),"Fixture");
        assert!(!f.copy_requested());
        assert_eq!(f.present_copy(7,true,true,false),None);
        assert_eq!(f.present_copy(8,true,false,true),None);
        assert_eq!(f.present_copy(9,true,true,false),Some(help_discussions::URL));
        f.record_queued_copy(9);
        assert!(f.copy_requested());
        f.observe(Some(Scope { login:3,visit:6,..a }),true);
        assert!(!f.copy_requested());
        assert!(f.draft().is_empty());
        assert_eq!(f.present_copy(10,true,true,false),None);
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
        f.observe_discussions(Some(copy_visit(a,true)));
        assert_eq!(f.present_copy(7,true,false,true),None);
        assert_eq!(f.present_copy(8,false,true,false),None);
        f.observe(Some(Scope { visit: a.visit+1,..a }),true);
        assert_eq!(f.present_copy(8,true,true,false),None);
        assert_eq!(f.stage,Stage::Home);
        assert_eq!(f.draft(),"Fixture");
        assert!(!f.copy_requested());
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
        f.observe_discussions(Some(copy_visit(scope(),true)));
        assert_eq!(f.present_copy(5,true,true,true),None);
        assert_eq!(f.stage, Stage::Confirm);
        assert!(!f.copy_requested());
    }
    #[test]
    fn m57g_failed_copy_reconnect_and_cancel_keep_one_local_draft() {
        let original = "échec/重试/ошибка: ".repeat(56);
        assert!(original.chars().count() <= LIMIT);
        let a = scope();
        let visit = copy_visit(a, true);
        let mut flow = Flow::default();
        flow.observe(Some(a), true);
        flow.observe_discussions(Some(visit));
        assert!(flow.open());
        flow.restore_draft(original.clone());
        confirm(&mut flow, 1);
        assert_eq!(flow.present_copy(4, true, false, true), None);
        assert_eq!(flow.present_copy(5, true, true, false), Some(help_discussions::URL));
        // Simulate a request that the host never queued. No clipboard call.
        assert!(!flow.copy_requested());
        assert_eq!(flow.present_copy(5, true, true, false), None);
        assert_eq!(flow.present_copy(6, true, true, false), None);
        flow.observe_discussions(None);
        flow.record_queued_copy(5);
        assert!(!flow.copy_requested());
        assert_eq!(flow.draft(), original);

        let reconnect = help_discussions::Visit { transport: visit.transport + 1, ..visit };
        flow.observe_discussions(Some(reconnect));
        assert_eq!(flow.present_copy(7, true, true, false), None);
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Review);
        flow.presented(8, true, true, false);
        assert!(!flow.confirm(8), "a repeated confirmation cannot borrow the retired review");
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Editing);
        assert_eq!(flow.draft(), original);
        assert!(flow.back());
        assert_eq!(flow.stage, Stage::Home);
        assert!(flow.open());
        assert_eq!(flow.draft(), original);

        assert!(flow.review());
        flow.presented(9, true, false, true);
        flow.presented(10, true, true, false);
        assert!(flow.confirm(10));
        assert_eq!(flow.present_copy(11, true, true, false), None);
        assert_eq!(flow.present_copy(12, true, false, true), None);
        assert_eq!(flow.present_copy(13, true, true, false), Some(help_discussions::URL));
        flow.record_queued_copy(13);
        assert!(flow.copy_requested(), "only an explicit request labeled queued, never sent");
        assert_eq!(flow.present_copy(13, true, true, false), None);
        assert_eq!(flow.present_copy(14, true, true, false), None);
        assert!(flow.back());
        flow.record_queued_copy(13);
        assert!(!flow.copy_requested());
        assert_eq!(flow.draft(), original);
    }

    #[test]
    fn m54g_overlong_feedback_preserves_scrolled_draft_through_cancel_and_reopen() {
        let ctx = Context::default();
        ui::install_fonts(&ctx);
        let theme = ui::Theme::daylight();
        let mut flow = Flow::default();
        let a = scope();
        flow.observe(Some(a), true);
        flow.observe_discussions(Some(copy_visit(a, true)));
        assert!(flow.open());
        flow.restore_draft(" \t\n".into());
        assert!(!flow.review(), "whitespace validation must not advance or queue copy");
        assert_eq!(flow.stage, Stage::Editing);
        assert!(!flow.copy_requested());

        let original = "Step: try again\n設定とヘルプ\n".repeat(35);
        assert!(original.chars().count() < LIMIT);
        flow.restore_draft(original.clone());
        let screen = Rect::from_min_size(egui::pos2(17.0, 31.0), egui::vec2(440.0, 300.0));
        let mut tick = 0_u32;
        let mut run = |flow: &mut Flow, events: Vec<Event>, presses: &[Press], open: bool| {
            tick += 1;
            let now = f64::from(tick) / 10.0;
            let mut first = true;
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                if std::mem::take(&mut first) {
                    if open { flow.edit(ctx.cumulative_frame_nr()); }
                    for &press in presses { flow.editor_press(press, false); }
                }
                flow.capture_text(ui.ctx(), true);
                flow.draw_editor(ui, screen, 1.42, &theme, now, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(output.platform_output.commands.is_empty(), "no clipboard or navigation command");
            output.shapes
        };
        run(&mut flow, vec![], &[], true);
        run(&mut flow, vec![], &[], false);
        let shapes = run(&mut flow, vec![Event::Paste(format!("\n{}", "測".repeat(LIMIT))),
            key(Key::Enter, false)], &[Press::Rt], false);
        let editor = flow.editor.as_ref().expect("rejected paste + Done must remain in editor");
        assert!(editor.text == original, "rejected long paste must roll back the full editor buffer");
        assert_eq!(flow.draft(), original);
        let (text, clip) = shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == original => Some((text, shape.clip_rect)),
            _ => None,
        }).expect("retained draft actually paints");
        let cursor = text.galley.pos_from_cursor(egui::text::CCursor::new(editor.keyboard.caret));
        assert!(text.galley.size().y > clip.height() && text.pos.y < clip.top(), "long draft must scroll within the clip");
        assert!(screen.contains_rect(clip));
        assert!((clip.top()..=clip.bottom()).contains(&(text.pos.y + cursor.center().y)), "rollback must retain visible caret");

        run(&mut flow, vec![release(Key::Enter), key(Key::Escape, false)], &[Press::B, Press::B, Press::Rt], false);
        assert!(!flow.editor_open());
        assert_eq!(flow.stage, Stage::Editing);
        assert_eq!(flow.draft(), original);
        let b = Scope { visit: a.visit + 1, ..a };
        flow.observe(Some(b), true);
        assert!(flow.open());
        flow.observe_discussions(Some(copy_visit(b, true)));
        run(&mut flow, vec![release(Key::Escape), Event::Text("stale".into()), key(Key::Enter, true)], &[Press::Rt], true);
        run(&mut flow, vec![key(Key::Enter, true), Event::Text("unarmed".into())], &[Press::Rt], false);
        run(&mut flow, vec![key(Key::Enter, true)], &[], false);
        assert_eq!(flow.editor.as_ref().expect("repeated Enter is not Done").text, original);
        run(&mut flow, vec![release(Key::Enter)], &[], false);
        run(&mut flow, vec![key(Key::Enter, false)], &[], false);
        assert!(!flow.editor_open(), "fresh local Done closes the editor only");
        assert_eq!(flow.stage, Stage::Editing);
        assert_eq!(flow.draft(), original);
        assert!(flow.review());
        assert!(!flow.confirm(100), "review still requires a fresh visible proof");
        assert!(!flow.copy_requested());
    }

}
