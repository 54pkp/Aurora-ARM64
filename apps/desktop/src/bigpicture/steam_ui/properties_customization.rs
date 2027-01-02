//! Native Customization sort-name draft. This is local Prefs data only:
//! the real authenticated owner/app and current visible visit are authority.

#[path = "properties_customization/artwork.rs"]
pub(super) mod artwork;

use super::*;
use super::super::chrome::launcher_caret::{osk_cluster, osk_cluster_spans, osk_snap_caret};
use std::ops::Range;
use std::sync::{Arc, Mutex};

pub(super) type Binding = (model::SteamId, u64, AppId, u64, u64);
type Handle = Arc<Mutex<Option<Editor>>>;
const MAX_CHARS: usize = 127;

pub(super) fn binding(
    bp: &BigPicture,
    owner: Option<model::SteamId>,
    epoch: u64,
) -> Option<Binding> {
    let (Page::GameManage(app), Some(owner)) = (bp.page(), owner) else {
        return None;
    };
    (bp.manage.property_tab == GamePropertiesTab::Customization
        && owner != 0
        && app != 0
        && epoch != 0)
        .then_some((
            owner,
            epoch,
            app,
            bp.page_since.to_bits(),
            bp.page_focus_epoch,
        ))
}

pub(super) fn field_id(binding: Binding) -> Id {
    Id::unique(("w50-properties-sort-name", binding))
}

fn editor_key(ctx: &egui::Context) -> Id {
    Id::new(("w50-sort-name-editor", ctx.viewport_id()))
}

fn enter_key(ctx: &egui::Context) -> Id {
    editor_key(ctx).with("physical-enter")
}

// Called by the existing private editor root before its pad/key batch. An
// actual physical Enter is not an A on the keyboard's currently focused cap.
pub(super) fn reserve_enter(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    let first_pass = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let fresh = ctx.input_mut(|i| {
        let n = i
            .events
            .iter()
            .filter(|e| {
                matches!(e,
            egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: false, modifiers, .. }
                if modifiers.is_none())
            })
            .count();
        i.events.retain(|e| {
            !matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::Enter,
                    ..
                }
            )
        });
        first_pass && n == 1
    });
    let key = enter_key(ctx);
    ctx.data_mut(|d| {
        if fresh {
            d.insert_temp(key, pass);
        } else {
            d.remove::<u64>(key);
        }
    });
}

fn take_enter(ctx: &egui::Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let key = enter_key(ctx);
    ctx.data_mut(|d| {
        let got = d.get_temp::<u64>(key);
        d.remove::<u64>(key);
        got == Some(pass)
    })
}

fn visible_binding(
    bp: &BigPicture,
    ui: &Ui,
    f: &Frame<'_>,
    app: AppId,
    owner: Option<model::SteamId>,
    inline_confirm: bool,
) -> Option<Binding> {
    let state = &f.app.state;
    if !bp.is_steam_skin()
        || bp.in_game()
        || f.app.demo
        || f.app.exiting
        || state.account == "demo"
        || state.phase != client::state::Phase::LoggedIn
        || !state.online()
        || owner != Some(state.steam_id)
        || bp.pin_modal_open()
        || bp.is_lock_screen_active()
        || bp.is_surface_pin_restricted(
            super::super::super::system::family_pin::RestrictedSurface::Settings,
        )
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.launch_modal_owns_input()
        || !property_view_clear(bp, ui, app, inline_confirm)
    {
        return None;
    }
    binding(bp, owner, state.launch_epoch).filter(|scope| scope.2 == app)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Baseline {
    name: Option<String>,
    revision: u64,
}

impl Baseline {
    fn read(prefs: &crate::app::Prefs, scope: Binding) -> Self {
        Self {
            name: prefs
                .bp_library_sort_as(scope.0, scope.2)
                .map(str::to_owned),
            revision: prefs.bp_library_sort_revision(scope.0),
        }
    }
}

// Same rules as the signed Prefs setter, which remains the final authority.
fn normalized(value: &str) -> Option<&str> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let value = value.trim();
    (value.chars().count() <= MAX_CHARS).then_some(value)
}

fn expected_value(value: &str) -> Option<Option<&str>> {
    normalized(value).map(|value| (!value.is_empty()).then_some(value))
}

// Mutate the actual Prefs snapshot and re-read it; an absent alias is
// the default-title state, not an empty saved override.
fn write_name_snapshot(
    prefs: &mut crate::app::Prefs, scope: Binding, base: &Baseline, value: &str,
) -> Option<bool> {
    let expected=expected_value(value)?;
    if Baseline::read(prefs,scope)!=*base {return None;}
    if base.name.as_deref()==expected {return Some(false);}
    if !prefs.set_bp_library_sort_as(scope.0,scope.2,value) {return None;}
    let saved=Baseline::read(prefs,scope);
    (saved.name.as_deref()==expected && saved.revision==base.revision.wrapping_add(1))
        .then_some(true)
}

fn commit_name(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &mut Frame<'_>,
    scope: Binding,
    owner: Option<model::SteamId>,
    inline_confirm: bool,
    base: &Baseline,
    value: &str,
) -> bool {
    if ui.ctx().current_pass_index() != 0
        || ui.ctx().will_discard()
        || visible_binding(bp, ui, f, scope.2, owner, inline_confirm) != Some(scope)
    {
        return false;
    }
    let Some(changed)=write_name_snapshot(&mut f.app.prefs,scope,base,value) else{return false;};
    if changed {
        // Only invalidate after a real preference mutation/readback, never
        // rename the app or update a search/display label.
        bp.library_cache_rev = bp.library_cache_rev.wrapping_add(1);
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortNameEnter {
    None,
    Candidate,
    Apply,
}

fn sort_name_enter(
    enter: bool, before: bool, after: bool, inhibited: bool, native: &SortNamePreedit,
) -> SortNameEnter {
    // A clear is not necessarily a cancel: the platform can deliver the
    // chosen word after a blank frame. Never apply the old draft in that gap.
    match (enter && !inhibited && *native == SortNamePreedit::None, before, after) {
        (true, true, true) => SortNameEnter::Candidate,
        (true, false, false) => SortNameEnter::Apply,
        _ => SortNameEnter::None,
    }
}

fn is_physical_sort_mutation(event: &egui::Event) -> bool {
    use egui::{Event, Key};
    matches!(event,
        Event::Text(_) | Event::Paste(_)
        | Event::Key { key: Key::Backspace | Key::Delete | Key::Home | Key::End
            | Key::ArrowLeft | Key::ArrowRight, pressed: true, .. }
    ) || matches!(event, Event::Key { key: Key::A, pressed: true, modifiers, .. } if modifiers.command)
}

fn has_physical_sort_edit(ctx: &egui::Context) -> bool {
    ctx.input(|input| input.events.iter().any(|event| {
        is_physical_sort_mutation(event) || matches!(event, egui::Event::Copy | egui::Event::Cut)
    }))
}

#[derive(Default, Debug, PartialEq, Eq)]
enum SortNamePreedit {
    #[default]
    None,
    Live,
    Cleared,
}

/// Another Properties visit cannot consume the final event of a composition
/// that B, focus loss or reflow already retired. Only the viewport latch
/// crosses those boundaries; no previous draft or spelling is retained.
#[derive(Default)]
struct SortNameNativeIme {
    offered: Option<u64>,
    preedit: SortNamePreedit,
    preview: String,
    preview_active: Range<usize>,
}

// The native commit and the nonmutating preview share the same scalar
// budget for a replacement (select-all) versus insertion into a draft.
fn sort_name_candidate_room(committed: usize, selected_all: bool) -> usize {
    MAX_CHARS.saturating_sub(if selected_all { 0 } else { committed })
}

/// The first cluster crossing the capacity is excluded entirely. The
/// input is bounded by the preedit filter's one-scalar lookahead.
fn sort_name_whole_preview_prefix(text: &str, limit: usize) -> usize {
    let count = text.chars().count();
    if count <= limit { count }
    else { osk_cluster(text, limit, false).map_or(limit, |(start, _)| start) }
}

// Match the OSK's literal-prefix boundary rule while leaving its shared
// mutation path untouched: an RI/ZWJ/mark can change the first cluster when
// it follows a committed cluster. Both literal and contextual boundaries
// must admit the clipped prefix; committed text is never discarded.
fn sort_name_insert_preview_prefix(text: &str, caret: usize, selected_all: bool,
    candidate: &str, room: usize) -> usize {
    let shown = sort_name_whole_preview_prefix(candidate, room);
    if selected_all || shown == 0 || shown == candidate.chars().count() { return shown; }
    let Some((prior, _)) = osk_cluster(text, caret, true).filter(|&(_, end)| end == caret)
        else { return shown; };
    let preceding = &text[osk::char_to_byte(text, prior)..osk::char_to_byte(text, caret)];
    let contextual = format!("{preceding}{candidate}");
    let spans = osk_cluster_spans(&contextual);
    osk_cluster_spans(candidate).into_iter().map(|(_, end)| end)
        .take_while(|&end| end <= shown)
        .filter(|&end| spans.binary_search_by_key(&(caret - prior + end), |&(_, end)| end).is_ok())
        .last().unwrap_or(0)
}

// egui gives scalar offsets in the unfiltered preedit. Retain its active
// segment through filtering, and use one scalar of lookahead to avoid
// cutting a joined emoji or combining sequence at the display limit.
fn sort_preedit_preview(text: &str, active: Option<&Range<usize>>) -> (String, Range<usize>) {
    let requested = active.cloned().unwrap_or(0..usize::MAX);
    let mut range = 0..0;
    let mut shown = String::new();
    let mut count = 0;
    for (i, ch) in text.chars().enumerate().filter(|(_, c)| {
        !c.is_control() && !matches!(*c, '\u{2028}' | '\u{2029}')
    }).take(MAX_CHARS + 1) {
        range.start += usize::from(i < requested.start);
        range.end += usize::from(i < requested.end);
        shown.push(ch);
        count += 1;
    }
    if count > MAX_CHARS {
        count = sort_name_whole_preview_prefix(&shown, MAX_CHARS);
        shown.truncate(osk::char_to_byte(&shown, count));
    }
    let start = range.start.min(count);
    (shown, start..range.end.clamp(start, count))
}

impl SortNameNativeIme {
    fn accepts_commit(&self, allowed: bool) -> bool {
        allowed && self.preedit != SortNamePreedit::None
    }

    fn retire_layout(&mut self) {
        // Keep the viewport's owed latch. A queued terminal event still has
        // to drain, but may not write into the draft under the new layout.
        self.offered = None;
        self.preedit = SortNamePreedit::None;
        self.preview.clear();
        self.preview_active = 0..0;
    }

    fn retire_cleared(&mut self) -> bool {
        if self.preedit != SortNamePreedit::Cleared {
            return false;
        }
        // Leave the viewport's owed latch intact until the platform drains
        // its final event. A different visit must not acquire this word.
        self.preedit = SortNamePreedit::None;
        true
    }

    fn take(&mut self, ctx: &egui::Context, armed: bool) -> (String, bool) {
        use egui::{Event, ImeEvent};
        let key = Id::new(("w52-sort-name-ime-owed", ctx.viewport_id()));
        let mut owed = ctx.data(|d| d.get_temp::<bool>(key).unwrap_or(false));
        let frame = ctx.cumulative_frame_nr();
        let allowed = armed && self.offered.is_some_and(|f| f.checked_add(1) == Some(frame));
        let mut claimed = self.preedit == SortNamePreedit::Live;
        if !allowed {
            self.preedit = SortNamePreedit::None;
            self.preview.clear();
        }
        let mut committed = String::new();
        ctx.input_mut(|input| {
            // This private field has no surrounding-text contract. A replacement
            // packet cannot safely be interpreted as an insertion, even when
            // Commit arrives before DeleteSurrounding in the same native frame.
            let replacement = input.events.iter().any(|event|
                matches!(event, Event::Ime(ImeEvent::DeleteSurrounding { .. })));
            if replacement {
                self.preedit = SortNamePreedit::None;
                self.preview.clear();
                self.preview_active = 0..0;
            }
            // Native backends can mirror a Commit as an adjacent Text event.
            // Retired commits must not fall through to the ordinary editor as
            // literal text; unrelated physical edits still retain their path.
            let mut echoes = Vec::new();
            let mut i = 0;
            while let (Some(first), Some(second)) = (input.events.get(i), input.events.get(i+1)) {
                let echo = match (first, second) {
                    (Event::Text(literal), Event::Ime(ImeEvent::Commit(word))) if literal == word => Some(i),
                    (Event::Ime(ImeEvent::Commit(word)), Event::Text(literal)) if literal == word => Some(i+1),
                    _ => None,
                };
                if let Some(echo) = echo {
                    echoes.push(echo);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let mut ordinal = 0;
            input.events.retain(|_| {
                let keep = echoes.binary_search(&ordinal).is_err();
                ordinal += 1;
                keep
            });
            let physical = allowed && !replacement && input.events.iter().any(is_physical_sort_mutation);
            // If an earlier batch already cleared the preview, independent
            // physical editing wins even when the stale Commit arrives first
            // in this batch. Enter is reserved separately and is not an edit.
            // The native adapter can forward an empty Preedit after a
            // previous composition or focus visit has retired. If no word
            // is live here and the batch contains only empty preedit IME
            // notifications, they do not own a fresh physical edit. Keep
            // any owed terminal event fenced; it still cannot commit.
            let idle_clear = self.preedit == SortNamePreedit::None
                && input.events.iter().all(|event| match event {
                    Event::Ime(ImeEvent::Preedit { text, .. }) => text.is_empty(),
                    Event::Ime(_) => false,
                    _ => true,
                });
            let mut prefer_physical = physical && (self.retire_cleared() || idle_clear);
            let mut accepted_commit = false;
            input.events.retain(|event| {
                let Event::Ime(ime) = event else { return true };
                claimed = true;
                match ime {
                    ImeEvent::Preedit { text, active_range_chars } if !text.is_empty() => {
                        if allowed && !replacement && (!owed || self.preedit != SortNamePreedit::None) {
                            self.preedit = SortNamePreedit::Live;
                            (self.preview, self.preview_active) =
                                sort_preedit_preview(text, active_range_chars.as_ref());
                        }
                        owed = true;
                    }
                    ImeEvent::Preedit { .. } => {
                        self.preview.clear();
                        if self.preedit != SortNamePreedit::None {
                            self.preedit = SortNamePreedit::Cleared;
                        }
                    }
                    ImeEvent::Commit(text) => {
                        // A current word may legitimately clear its preview just
                        // before Commit. A bare or retired tail has no owner.
                        if self.accepts_commit(allowed && !replacement) {
                            accepted_commit = true;
                            committed.push_str(text);
                        } else {
                            prefer_physical |= physical;
                        }
                        self.preedit = SortNamePreedit::None;
                        self.preview.clear();
                        owed = false;
                    }
                    ImeEvent::Enabled | ImeEvent::Disabled => {
                        self.preedit = SortNamePreedit::None;
                        self.preview.clear();
                        owed = false;
                    }
                    // The whole replacement frame was fenced above; no delete,
                    // insertion, physical edit, or Apply may escape this batch.
                    ImeEvent::DeleteSurrounding { .. } => {}
                }
                false
            });
            if physical && !accepted_commit {
                // A clear without a matching Commit also permits independent
                // edits in its own batch. Do not swallow keys with a stale tail.
                prefer_physical |= self.retire_cleared();
                if prefer_physical && self.preedit == SortNamePreedit::None {
                    claimed = false;
                }
            }
            if claimed {
                input.events.retain(|event| !matches!(event, Event::Text(_) | Event::Paste(_)
                    | Event::Copy | Event::Cut | Event::Key { .. }));
            }
        });
        ctx.data_mut(|d| d.insert_temp(key, owed));
        (committed, claimed)
    }
}

fn sort_name_ime_cursor(painter: &egui::Painter, field: Rect, value: &str,
    font: egui::FontId, ink: Color32, caret: usize,
) -> Rect {
    osk::single_line_ime_cursor_rect(painter, field, value, font, ink, caret)
}

struct Editor {
    scope: Binding,
    base: Baseline,
    draft: String,
    keyboard: osk::OskState,
    opened: u64,
    last_frame: u64,
    last_pass: u64,
    viewport: egui::ViewportId,
    invalid: bool,
    keyboard_shown: Option<PropertiesInputShown>,
    first_clipped_frame: Option<u64>,
    native_ime: SortNameNativeIme,
}

impl Editor {
    fn new(scope: Binding, base: Baseline, frame: u64, viewport: egui::ViewportId) -> Self {
        let draft = base.name.clone().unwrap_or_default();
        let mut keyboard = osk::OskState::local_draft();
        keyboard.reset_focus();
        keyboard.sync_target(field_id(scope), &draft);
        keyboard.discard_presses();
        Self {
            scope,
            base,
            draft,
            keyboard,
            opened: frame,
            last_frame: frame,
            last_pass: 0,
            viewport,
            invalid: false,
            keyboard_shown: None,
            first_clipped_frame: None,
            native_ime: SortNameNativeIme::default(),
        }
    }

    // Preserve the draft across a resize or reconnect, but never forward
    // an old confirm or a held touch into the newly positioned keyboard.
    fn overlay_id(&self)->Id {
        // Reopening the same game and field is still a new editor: egui must
        // not reuse an OSK cap's retained touch/confirm from its predecessor.
        field_id(self.scope).with(("sort-name-osk",self.opened))
    }

    fn caret_id(&self)->Id {
        field_id(self.scope).with(("sort-name-caret",self.opened))
    }

    // A single clipped layout frame can occur while the same owner reflows.
    // It may retain the local draft, but never the keyboard or its old gesture.
    // Two distinct clipped frames close the editor; layout passes
    // in one frame are not separate observations.
    fn observe_clip(&mut self, frame: u64, stable_pass: bool, fully_visible: bool) -> bool {
        if !stable_pass {
            return true;
        }
        if fully_visible {
            self.first_clipped_frame = None;
            return true;
        }
        self.keyboard_shown = None;
        self.keyboard.discard_presses();
        *self.first_clipped_frame.get_or_insert(frame) == frame
    }

    fn keyboard_ready(&mut self, geometry: Id, frame: u64, pointer: bool) -> bool {
        let shown = PropertiesInputShown::observe(self.keyboard_shown, geometry, frame, pointer);
        self.keyboard_shown = Some(shown);
        shown.ready && !shown.wait_pointer_up
    }

    fn move_caret(&mut self, ui: &Ui, painter: &egui::Painter, inner: Rect, s: f32, ink: Color32, at: egui::Pos2) {
        let caret = osk::library_launcher_caret_at(
            painter, inner, &self.draft, w::font(16.0 * s), ink, self.keyboard.caret, at,
        );
        let before = (self.keyboard.caret, self.keyboard.selected_all);
        self.keyboard.apply_launcher_caret(ui.ctx(), caret);
        if before != (self.keyboard.caret, self.keyboard.selected_all) {
            self.native_ime.retire_cleared();
        }
    }

    fn edit_physical_draft(&mut self, ctx: &egui::Context, chinese_ui: bool) -> bool {
        let physical_batch = has_physical_sort_edit(ctx);
        let before = self.draft.clone();
        let before_caret = (self.keyboard.caret, self.keyboard.selected_all);
        let before_composing = self.keyboard.composing();
        #[cfg(any(test, target_os = "linux"))]
        let prior_spelling = self.keyboard.draft_spelling();
        osk::edit_template_search_physical(&mut self.keyboard, &mut self.draft, ctx, chinese_ui);
        if normalized(&self.draft).is_none() {
            self.draft = before.clone();
            (self.keyboard.caret, self.keyboard.selected_all) = before_caret;
            self.keyboard.discard_presses();
            self.invalid = true;
            #[cfg(any(test, target_os = "linux"))]
            if before_composing {
                self.keyboard
                    .retry_rejected_word(prior_spelling, &[osk::OverlayAction::Char(' ')]);
            }
        } else if self.draft != before
            || (self.invalid && before_composing && !self.keyboard.composing())
        {
            self.invalid = false;
        }
        physical_batch || self.draft != before
            || (self.keyboard.caret, self.keyboard.selected_all) != before_caret
    }

    // OSK layout changes are local to this draft. The platform IME owns a
    // separate preview, so discarding the OSK's spelling alone does not
    // retire the previous layout's platform Commit.
    fn retire_native_layout(&mut self, previous: &'static str) -> bool {
        if self.keyboard.qa_language() == previous {
            return false;
        }
        self.native_ime.retire_layout();
        true
    }

    fn take_native_frame(&mut self, ctx: &egui::Context, armed: bool) -> (bool, bool) {
        let previous = self.keyboard.qa_language();
        if armed {
            // Sync before admitting platform events, not only in draw_overlay.
            self.keyboard.sync_prefs(ctx);
        }
        let layout_changed = self.retire_native_layout(previous);
        let event = ctx.input(|input| input.events.iter().any(|e| matches!(e, egui::Event::Ime(_))));
        let allowed = armed && !layout_changed;
        let (text, captured) = self.native_ime.take(ctx, allowed);
        if armed && captured && event {
            self.keyboard.retire_for_physical_text();
            self.keyboard.reserve_physical_draft_frame(ctx);
            self.native_commit_draft(&text);
            ctx.request_repaint();
        }
        (captured, layout_changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn step_overlay(
        &mut self,
        ui: &mut Ui,
        theme: &ui::Theme,
        s: f32,
        bounds: Rect,
        now: f64,
        dir: Option<Dir>,
        confirm: bool,
        enter: bool,
        enter_action: SortNameEnter,
        native: bool,
        edit_frame: bool,
        was_composing: bool,
        composing: bool,
        had_popup: bool,
    ) -> (bool, bool, bool) {
        let mut overlay = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(self.overlay_id())
                .max_rect(bounds),
        );
        overlay.set_clip_rect(bounds);
        #[cfg(any(test, target_os = "linux"))]
        let spelling = self.keyboard.draft_spelling();
        let previous_language = self.keyboard.qa_language();
        let mut actions = osk::draw_overlay(
            &mut self.keyboard,
            &overlay,
            theme,
            s,
            bounds,
            now,
            t!("Apply"),
            osk::OskInput {
                dir: if native { None } else { dir },
                confirm: confirm && dir.is_none() && !enter && !edit_frame,
                // The existing OSK composer turns a Submit in live
                // Pinyin into its first word, never a form submit.
                rt: enter_action == SortNameEnter::Candidate,
                ..Default::default()
            },
        );
        let layout_changed = self.retire_native_layout(previous_language);
        if native || layout_changed {
            // The platform composition or the layout transition owns this frame. Still let
            // the owner's physical Back or on-screen Cancel close it.
            actions.retain(|op| matches!(op, osk::OverlayAction::Hide | osk::OverlayAction::Escape));
        }
        let caret_idle = actions.is_empty()
            && !edit_frame && !was_composing && !self.keyboard.composing()
            && !layout_changed && !had_popup && !self.keyboard.has_extended_popup()
            && !enter && !confirm && dir.is_none();
        if composing && !actions.is_empty()
            && actions.iter().all(|op| matches!(op, osk::OverlayAction::Char(_)))
        {
            // A picked word is a unit; do not put its first codepoint
            // into the local field if the remainder cannot fit.
            let used = if self.keyboard.selected_all { 0 } else { self.draft.chars().count() };
            if actions.len() > MAX_CHARS.saturating_sub(used) {
                self.invalid = true;
                #[cfg(any(test, target_os = "linux"))]
                self.keyboard.retry_rejected_word(spelling, &actions);
                actions.clear();
            }
        } else if self.invalid && composing && !self.keyboard.composing() && actions.is_empty() {
            // Cancelling or erasing the rejected Pinyin syllable restores a submittable draft.
            self.invalid = false;
        }
        let mut close = false;
        let mut apply = false;
        let explicit_single = actions.len() == 1;
        let before_overlay = self.draft.clone();
        for action in actions {
            let before = self.draft.clone();
            let cursor = (self.keyboard.caret, self.keyboard.selected_all);
            let out = osk::apply_overlay_action(
                &mut self.keyboard,
                &mut self.draft,
                action,
                Some(MAX_CHARS),
                false,
            );
            if normalized(&self.draft).is_none() {
                self.draft = before.clone();
                (self.keyboard.caret, self.keyboard.selected_all) = cursor;
                self.keyboard.discard_presses();
                self.invalid = true;
            } else if self.draft != before {
                self.invalid = false;
            }
            if self.draft != before || (self.keyboard.caret, self.keyboard.selected_all) != cursor {
                self.native_ime.retire_cleared();
            }
            if out.hide {
                close = true;
                break;
            }
            if out.submitted
                && !self.invalid
                && explicit_single
                && !edit_frame
                && self.native_ime.preedit == SortNamePreedit::None
                && !was_composing
                && !composing
                && !self.keyboard.composing()
                && !enter
                && self.draft == before_overlay
            {
                apply = true;
                break;
            }
        }
        (caret_idle, close, apply)
    }

    fn native_commit_draft(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let room = sort_name_candidate_room(self.draft.chars().count(), self.keyboard.selected_all);
        // Accept the whole word, combining sequence or emoji, or none of it.
        if text.chars().any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
            || text.chars().count() > room
        {
            self.invalid = true;
        } else if osk::insert_text_at_caret(&mut self.keyboard, &mut self.draft, text, Some(MAX_CHARS), false) {
            self.invalid = false;
        }
    }

    fn preview(&self) -> (std::borrow::Cow<'_, str>, usize, Option<std::ops::Range<usize>>) {
        let count = self.draft.chars().count();
        if self.native_ime.preview.is_empty() {
            return (std::borrow::Cow::Borrowed(&self.draft), self.keyboard.caret.min(count),
                self.keyboard.selected_all.then_some(0..count));
        }
        let start = if self.keyboard.selected_all { 0 } else { osk_snap_caret(&self.draft, self.keyboard.caret) };
        let end = if self.keyboard.selected_all { count } else { start };
        // A bounded platform candidate is not necessarily bounded once
        // inserted among committed text. Never clip the pre-existing suffix,
        // and never show half of a candidate grapheme to fill the remaining
        // scalar budget. This limits visual preview only; Commit remains atomic.
        let room = sort_name_candidate_room(count, self.keyboard.selected_all);
        let shown = sort_name_insert_preview_prefix(&self.draft, start, self.keyboard.selected_all,
            &self.native_ime.preview, room);
        if shown == 0 {
            return (std::borrow::Cow::Borrowed(&self.draft), start, None);
        }
        let candidate = &self.native_ime.preview[..osk::char_to_byte(&self.native_ime.preview, shown)];
        let mut text = self.draft.clone();
        text.replace_range(osk::char_to_byte(&self.draft, start)..osk::char_to_byte(&self.draft, end),
            candidate);
        // Snap within the final displayed string: a mark/ZWJ can join
        // text already present on either side of the inserted preview. The
        // platform's active segment may extend beyond the displayed prefix.
        let active_start = self.native_ime.preview_active.start.min(shown);
        let active_end = self.native_ime.preview_active.end.clamp(active_start, shown);
        let end = osk_snap_caret(&text, start + active_end);
        let selection = (active_start < active_end).then(|| {
            let pos = start + active_start;
            osk_cluster(&text, pos, false).map_or(pos, |(lo, _)| lo)..end
        });
        (std::borrow::Cow::Owned(text), end, selection)
    }

    fn current(&self, scope: Binding, viewport: egui::ViewportId, frame: u64) -> bool {
        self.scope == scope
            && self.viewport == viewport
            && (self.last_frame..=self.last_frame.saturating_add(1)).contains(&frame)
    }
}

fn publish(ctx: &egui::Context, editor: &Editor, handle: &Handle, frame: u64) {
    let scope = editor.scope;
    let viewport = editor.viewport;
    let opened = editor.opened;
    let weak = Arc::downgrade(handle);
    let check = weak.clone();
    // The existing global controller/B/Guide private-editor lifecycle is
    // shared, but this receipt has an exact distinct field origin and tab.
    publish_private_beta_back(
        ctx,
        PrivateBetaBackReceipt {
            scope,
            viewport,
            frame,
            opener: field_id(scope),
            is_live: Arc::new(move |frame| {
                let Some(handle) = check.upgrade() else {
                    return false;
                };
                let slot = handle.lock().unwrap_or_else(|e| e.into_inner());
                slot.as_ref()
                    .is_some_and(|ed| ed.opened == opened && ed.current(scope, viewport, frame))
            }),
            close: Arc::new(move |_| {
                let Some(handle) = weak.upgrade() else {
                    return false;
                };
                let mut slot = handle.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|ed| {
                    ed.scope == scope && ed.opened == opened && ed.viewport == viewport
                }) {
                    *slot = None;
                    true
                } else {
                    false
                }
            }),
        },
    );
}

fn handle(ctx: &egui::Context) -> Handle {
    let key = editor_key(ctx);
    let (handle, register) = ctx.data_mut(|d| {
        let handle = d.get_temp::<Handle>(key).unwrap_or_else(|| {
            let handle = Arc::new(Mutex::new(None));
            d.insert_temp(key, handle.clone());
            handle
        });
        let registration = key.with("end-pass-registered");
        let register = !d.get_temp::<bool>(registration).unwrap_or(false);
        if register {
            d.insert_temp(registration, true);
        }
        (handle, register)
    });
    if register {
        let viewport = ctx.viewport_id();
        ctx.on_end_pass(
            "w50-sort-name-retire",
            Arc::new(move |end| {
                let ctx = end.ctx();
                if ctx.viewport_id() != viewport || ctx.will_discard() {
                    return;
                }
                let pass = ctx.cumulative_pass_nr();
                let Some(handle) = ctx.data(|d| d.get_temp::<Handle>(key)) else {
                    return;
                };
                let gone = {
                    let mut slot = handle.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.as_ref().is_some_and(|ed| {
                        ed.last_pass != pass || !super::super::super::handoff::focused(ctx)
                    }) {
                        slot.take().map(|ed| ed.scope)
                    } else {
                        None
                    }
                };
                if let Some(scope) = gone {
                    let receipt_key = private_beta_back_key(ctx);
                    ctx.data_mut(|d| {
                        if d.get_temp::<PrivateBetaBackReceipt>(receipt_key)
                            .is_some_and(|r| r.scope == scope && r.opener == field_id(scope))
                        {
                            d.remove::<PrivateBetaBackReceipt>(receipt_key);
                        }
                    });
                }
            }),
        );
    }
    handle
}

/// Stacked selectors normally accept the whole card. When wrapped copy
/// makes a complete paint impossible, focus and hit-test the value field
/// like the custom name editor. Never arm a clipped fragment of a control.
pub(super) fn selector_hit_rect(row: Rect, local_field: Option<Rect>, clip: Rect) -> Rect {
    local_field
        .filter(|_| row.height() > clip.height())
        .map_or(row, |field| field.translate(row.min.to_vec2()))
}

struct Layout {
    row: Rect,
    field: Rect,
    title: Arc<egui::Galley>,
    note: Arc<egui::Galley>,
    text_left: f32,
}

fn layout(
    ui: &Ui,
    left: f32,
    y: f32,
    width: f32,
    s: f32,
    hit_floor: f32,
    title: &str,
    desc: &str,
) -> Layout {
    let pad = (12.0 * s).min(width * 0.06);
    let field_h = (40.0 * s).max(hit_floor);
    let stack = width < 460.0 * s;
    let field_w = if stack {
        (width - pad * 2.0).max(1.0)
    } else {
        (width * 0.30).max(120.0 * s).min((width * 0.45).max(1.0))
    };
    let text_width = (width - 2.0 * pad - if stack { 0.0 } else { field_w + pad }).max(1.0);
    let painter = ui.painter();
    let title = painter.layout(
        title.to_owned(),
        w::font(SpTypography::FIELD_LABEL * s),
        SpPalette::FIELD_LABEL,
        text_width,
    );
    let note = painter.layout(
        desc.to_owned(),
        w::font(SpTypography::FIELD_DESC * s),
        SpPalette::GREYNEUTRAL_12,
        text_width,
    );
    let copy = title.size().y + 3.0 * s + note.size().y;
    let height = if stack {
        (2.0 * pad + copy + pad + field_h).max(64.0 * s)
    } else {
        (2.0 * pad + copy.max(field_h)).max(64.0 * s)
    };
    let row = Rect::from_min_size(pos2(left, y), vec2(width, height));
    let field_left = if stack {
        left + pad
    } else {
        row.right() - pad - field_w
    };
    let field_top = if stack {
        y + pad + copy + pad
    } else {
        row.center().y - field_h / 2.0
    };
    Layout {
        row,
        field: Rect::from_min_size(pos2(field_left, field_top), vec2(field_w, field_h)),
        title,
        note,
        text_left: left + pad,
    }
}

pub(super) struct Painted {
    pub y: f32,
    pub available: bool,
    pub blocks_art: bool,
}

// The editor paints the glyphs using a horizontally scrolled galley. A
// tap may resolve against it only when the same whole field was visible
// and not covered by the currently painted keyboard.
fn editor_caret_area(inner: Rect, clip: Rect, keyboard: Option<Rect>) -> bool {
    inner.width() >= 4.0
        && inner.height() >= 4.0
        && complete_row_clip(inner, clip)
        && keyboard.is_some_and(|r| r.is_finite() && r.is_positive()
            && !r.intersect(inner).is_positive())
}

fn failure(f: &mut Frame<'_>) {
    f.actions.push(extensions::Action::Toast(
        t!("Custom sort name could not be saved. Review it again.").into(),
    ));
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    app: AppId,
    owner: Option<model::SteamId>,
    inline_confirm: bool,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    s: f32,
    hit_floor: f32,
    card_sub_h: f32,
    card_gap: f32,
    odin_body: bool,
    row_h: f32,
    card_detail_h: f32,
) -> Painted {
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let viewport = ctx.viewport_id();
    let scope = visible_binding(bp, ui, f, app, owner, inline_confirm);
    let pads = bp.pads;
    let base = scope.map(|scope| Baseline::read(&f.app.prefs, scope));
    let title = i18n::steam_loc_or("#AppProperties_Customization_SortOrder", "Custom Sort Name");
    let desc = i18n::steam_loc_or(
        "#AppProperties_Customization_SortOrder_Description",
        "This name will not be displayed, but will be used instead of the displayed name when sorting games in your library. Use this to control the sort order of this game relative to other games.",
    );
    let misc = i18n::steam_loc_or("#AppProperties_Customization_MiscSection", "Miscellaneous");
    if odin_body {
        y = paint_properties_subheading(ui, clip, left, y, width, &misc, card_sub_h, s);
    } else {
        let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
        primitives::sp_section_header(ui.painter(), hdr, &misc, s);
        y = hdr.bottom() + 4.0 * s;
    }
    let l = layout(ui, left, y, width, s, hit_floor, &title, &desc);
    y = l.row.bottom() + card_gap;
    let h = handle(&ctx);
    let mut slot = h.lock().unwrap_or_else(|e| e.into_inner());
    let old = slot.as_ref().map(|ed| (ed.scope, ed.opened));
    let fully_visible = complete_row_clip(
        l.field,
        clip.intersect(ui.clip_rect()).intersect(ui.painter().clip_rect()),
    );
    let stable_pass = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let valid_editor = slot.as_mut().is_some_and(|ed| {
        Some(ed.scope) == scope
            && ed.current(ed.scope, viewport, frame)
            && base.as_ref() == Some(&ed.base)
            && ed.observe_clip(frame, stable_pass, fully_visible)
    });
    if old.is_some() && !valid_editor {
        *slot = None;
        // No stale owner or hidden/clipped field may retain a keyboard or
        // submit. Only restore the original field when it still belongs here.
        if let Some((old_scope, _)) = old {
            if scope == Some(old_scope) {
                finish_private_beta_editor_back(bp, &ctx, field_id(old_scope));
            } else {
                retire_private_beta_back(&ctx);
                fence_private_beta_input(&ctx);
                discard_private_beta_events(&ctx);
                bp.focus.take_press();
            }
        }
        bp.focus.retire_drawer_pointer_for_repaint();
        let _=take_enter(&ctx);
        ctx.request_repaint();
    }
    let field = scope.map(field_id);
    let mut opened = false;
    let was_editing = slot.is_some();
    let mut focused = false;
    if let (Some(scope), Some(base), Some(field)) = (scope, base.as_ref(), field) {
        bp.preferred = Some(field);
        if !was_editing {
            let signature = Id::new((scope, base, viewport, pads));
            let hit = guarded_complete_property_row(
                ui,
                &mut bp.focus,
                field,
                l.field,
                clip,
                (stable_pass && !private_beta_input_fenced(&ctx)).then_some(signature),
                |ui, focus| {
                    let hit = focus.item(ui, field, l.field, clip, Place::Page);
                    focused = hit.focused;
                    record_qa_focus_label(field, l.field, clip, focused, &title);
                    if let Some(resp) = hit.response {
                        resp.on_hover_cursor(egui::CursorIcon::Text);
                    }
                    hit.activated
                },
            );
            if hit
                && visible_binding(bp, ui, f, app, owner, inline_confirm) == Some(scope)
                && Baseline::read(&f.app.prefs, scope) == *base
                && fully_visible
            {
                *slot = Some(Editor::new(scope, base.clone(), frame, viewport));
                opened = true;
                fence_private_beta_input(&ctx);
                discard_private_beta_events(&ctx);
                bp.focus.take_press();
                ctx.request_repaint();
            }
        } else {
            bp.focus.current = Some(field);
            focused = true;
            bp.focus.take_press();
        }
    }

    let painter = ui.painter().with_clip_rect(clip.intersect(l.row));
    let pad = (12.0 * s).min(width * 0.06);
    painter.rect_filled(
        l.row,
        primitives::corner_radius(2.0 * s),
        SpPalette::GREYNEUTRAL_6,
    );
    painter.galley(
        pos2(l.text_left, l.row.top() + pad),
        l.title.clone(),
        SpPalette::FIELD_LABEL,
    );
    painter.galley(
        pos2(l.text_left, l.row.top() + pad + l.title.size().y + 3.0 * s),
        l.note.clone(),
        SpPalette::GREYNEUTRAL_12,
    );
    painter.rect_filled(
        l.field,
        primitives::corner_radius(0.0),
        Color32::from_rgb(0x38, 0x3a, 0x40),
    );
    if focused {
        painter.rect_stroke(
            l.field,
            primitives::corner_radius(2.0 * s),
            Stroke::new(1.5 * s, SpPalette::HIGH_EMPHASIS),
            egui::StrokeKind::Inside,
        );
        bp.focus.hide_ring();
    }
    let inner = l.field.shrink2(vec2(
        (10.0 * s).min(l.field.width() * 0.10),
        (5.0 * s).min(l.field.height() * 0.15),
    ));
    let mut close = false;
    let mut apply = false;
    if let Some(ed) = slot.as_mut() {
        ed.last_frame = frame;
        ed.last_pass = ctx.cumulative_pass_nr();
        publish(&ctx, ed, &h, frame);
        let bounds = ctx.content_rect();
        let geometry = Id::new((
            pads,
            s.to_bits(),
            ctx.pixels_per_point().to_bits(),
            [bounds.min, bounds.max, l.field.min, l.field.max]
                .map(|p| (p.x.to_bits(), p.y.to_bits())),
        ));
        let touching = ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()
            || i.events.iter().any(|e| matches!(e, egui::Event::Touch { .. })));
        let armed = stable_pass
            && fully_visible
            && ed.keyboard_ready(geometry, frame, touching)
            && bounds.is_positive()
            && !opened
            && frame > ed.opened
            && scope == Some(ed.scope)
            && base.as_ref() == Some(&ed.base);
        let (dir, confirm) = take_private_beta_edges(&ctx, Some(ed.scope));
        let enter = take_enter(&ctx);
        let mut caret_idle = false;
        let (native, layout_changed) = if stable_pass {
            ed.take_native_frame(&ctx, armed)
        } else {
            // A discarded pass may replay the raw event list. Do not
            // reopen the IME transaction or route its tail to another field.
            discard_private_beta_events(&ctx);
            (false, false)
        };
        if armed {
            let was_composing = ed.keyboard.composing();
            let edit_frame = native
                || ed.edit_physical_draft(&ctx, i18n::language() == i18n::Lang::SimplifiedChinese);
            let composing = ed.keyboard.composing();
            let had_popup = ed.keyboard.has_extended_popup();
            let enter_action = sort_name_enter(enter, was_composing, composing,
                layout_changed || edit_frame || had_popup || dir.is_some() || confirm || touching,
                &ed.native_ime.preedit);
            apply = enter_action == SortNameEnter::Apply && !ed.invalid;
            ed.keyboard.field_rect = Some(l.field);
            ed.keyboard.sync_target(field_id(ed.scope), &ed.draft);
            if !apply {
                let (idle, should_close, should_apply) = ed.step_overlay(
                    ui,
                    &f.t,
                    s,
                    bounds,
                    f.now,
                    dir,
                    confirm,
                    enter,
                    enter_action,
                    native,
                    edit_frame,
                    was_composing,
                    composing,
                    had_popup,
                );
                caret_idle = idle;
                close = should_close;
                apply = should_apply;
            }
        } else if !fully_visible {
            // A clipped frame owns no keyboard, caret gesture or platform
            // IME location. Back still belongs to the same local draft visit.
            ctx.request_repaint();
        } else {
            // Draw the opening keyboard on the first frame but accept no
            // opening edge. Its own settle/release guard remains intact.
            if bounds.is_positive() {
                ed.keyboard.field_rect = Some(l.field);
                let mut overlay = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(ed.overlay_id())
                        .max_rect(bounds),
                );
                overlay.set_clip_rect(bounds);
                let _ = osk::draw_overlay(
                    &mut ed.keyboard,
                    &overlay,
                    &f.t,
                    s,
                    bounds,
                    f.now,
                    t!("Apply"),
                    Default::default(),
                );
                ed.keyboard.discard_presses();
            }
        }
        let tap = ed.caret_id();
        let keyboard = osk::painted_keyboard_rect(&ctx);
        let field_visible = editor_caret_area(inner, painter.clip_rect(), keyboard);
        let caret_scope = (armed && caret_idle && !close && !apply && field_visible)
            .then(|| Id::new((ed.scope, ed.opened, viewport, geometry, &ed.draft,
                ed.keyboard.caret, ed.keyboard.selected_all, keyboard.map(|dock| {
                    [dock.min.x, dock.min.y, dock.max.x, dock.max.y].map(f32::to_bits)
                }))));
        // Keep a pointer-only text hit distinct from the editor opener. The
        // existing complete-row gate clears a press on resize/scroll/owner
        // changes and prevents a release from the opening frame being replayed.
        let gesture = begin_complete_property_row(ui, &mut bp.focus, tap, inner, clip, caret_scope);
        let at = caret_scope.and_then(|_| {
            let hit = ui.interact(inner, tap, egui::Sense::CLICK)
                .on_hover_cursor(egui::CursorIcon::Text);
            hit.clicked_by(egui::PointerButton::Primary)
                .then(|| hit.interact_pointer_pos()).flatten()
        });
        if gesture.accept(ui, tap, at.is_some())
            && let Some(at) = at.filter(|at| inner.contains(*at))
        {
            ed.move_caret(ui, &painter, inner, s, f.t.text, at);
        }
        if !close && !apply && field_visible {
            let (visible, caret, selection) = ed.preview();
            let font = w::font(16.0 * s);
            osk::paint_single_line_selection(
                &painter, inner, &visible, "", font.clone(), &f.t, f.now, true, caret, selection,
            );
            if armed && !ed.keyboard.has_extended_popup() {
                let cursor = sort_name_ime_cursor(&painter, inner, &visible, font, f.t.text, caret);
                let to_global = ctx.layer_transform_to_global(ui.layer_id()).unwrap_or_default();
                ctx.output_mut(|output| {
                    output.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect: to_global * inner,
                        cursor_rect: to_global * cursor,
                        should_interrupt_composition: false,
                    });
                });
                ed.native_ime.offered = Some(frame);
            }
        } else if !close && !apply && fully_visible
            && !keyboard.is_some_and(|dock| dock.intersect(inner).is_positive()) {
            // Opening animation or a transient clip may paint, but cannot
            // publish an IME location or a new caret gesture.
            osk::paint_single_line_field(
                &painter, inner, &ed.draft, "", w::font(16.0 * s), &f.t, f.now, true,
                ed.keyboard.caret, ed.keyboard.selected_all,
            );
        }
        if ed.invalid && !close && !apply {
            // A rejected edit leaves the prior draft intact. No writer ran.
            // Keep the reason in the actual visible field's vicinity.
            let warning = ui.painter().layout(
                t!("Use up to 127 characters without control characters.").to_owned(),
                w::font(SpTypography::FIELD_DESC * s),
                SpPalette::FIELD_LABEL,
                width.max(1.0),
            );
            let height = (warning.size().y + 4.0 * s).max(22.0 * s);
            ui.painter().with_clip_rect(clip).galley(
                pos2(left, y + (height - warning.size().y) / 2.0),
                warning,
                SpPalette::FIELD_LABEL,
            );
            y += height;
        }
    }
    if apply {
        let committed = slot.as_ref().is_some_and(|ed| {
            commit_name(
                bp,
                ui,
                f,
                ed.scope,
                owner,
                inline_confirm,
                &ed.base,
                &ed.draft,
            )
        });
        if !committed {
            failure(f);
        }
        close = true;
    }
    if close {
        if let Some(ed) = slot.take() {
            finish_private_beta_editor_back(bp, &ctx, field_id(ed.scope));
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.preferred = Some(field_id(ed.scope));
        }
    }
    let mut blocks_art = opened || was_editing || slot.is_some() || private_beta_input_fenced(&ctx);
    if let (Some(scope), Some(base)) = (scope, base.as_ref().filter(|base| base.name.is_some())) {
        let reset = field_id(scope).with("reset");
        let rect = Rect::from_min_size(
            pos2(left, y),
            vec2(width, if odin_body { card_detail_h } else { row_h }),
        );
        if blocks_art {
            paint_properties_action_face(
                ui,
                rect,
                clip,
                t!("Reset to defaults"),
                Some(&title),
                t!("Reset"),
                false,
                false,
                false,
                odin_body,
                s,
            );
        } else if guarded_complete_property_row(
            ui,
            &mut bp.focus,
            reset,
            rect,
            clip,
            stable_pass.then_some(Id::new((scope, base, viewport, pads, "reset"))),
            |ui, focus| {
                if odin_body {
                    paint_properties_card_action(
                        ui,
                        focus,
                        reset,
                        rect,
                        clip,
                        t!("Reset to defaults"),
                        Some(&title),
                        Some(t!("Reset")),
                        false,
                        s,
                    )
                } else {
                    primitives::sp_row_action(
                        ui,
                        focus,
                        reset,
                        rect,
                        clip,
                        t!("Reset to defaults"),
                        Some(icons::RESTORE),
                        Some(&title),
                        false,
                        s,
                    )
                    .activated
                }
            },
        ) {
            if !commit_name(bp, ui, f, scope, owner, inline_confirm, base, "") {
                failure(f);
            }
            // Consume this whole reset gesture. The same press must not open
            // a new editor for a different baseline or be replayed as Apply.
            finish_private_beta_editor_back(bp,&ctx,field_id(scope));
            blocks_art=true;
            bp.focus.retire_drawer_pointer_for_repaint();
            let _=take_enter(&ctx);
        }
        y = rect.bottom() + card_gap;
    }
    // Reset is handled above, so even its accepting frame shows the
    // confirmed stored state, not a stale old sort name under the new focus.
    if slot.is_none() {
        let actual = scope.map(|scope| Baseline::read(&f.app.prefs, scope));
        let value = if let Some(base) = actual.as_ref() {
            base.name.as_deref().unwrap_or("")
        } else {
            t!("Unavailable")
        };
        paint::line(
            &painter, inner.left_center(), Align2::LEFT_CENTER, value, w::font(16.0 * s),
            SpPalette::FIELD_LABEL, inner.width().max(1.0),
        );
    }
    Painted {
        y,
        available: scope.is_some(),
        blocks_art,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w50_sort_name_editor_rejects_wrong_scope_and_old_frame() {
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.manage.property_tab = GamePropertiesTab::Customization;
        let scope = binding(&bp, Some(7), 3).unwrap();
        let base = Baseline {
            name: Some("Synthetic".into()),
            revision: 2,
        };
        let viewport = egui::ViewportId::ROOT;
        let ed = Editor::new(scope, base, 10, viewport);
        assert!(ed.current(scope, viewport, 11));
        for other in [
            (8, scope.1, scope.2, scope.3, scope.4),
            (7, 4, scope.2, scope.3, scope.4),
            (7, 3, 43, scope.3, scope.4),
            (7, 3, 42, scope.3 + 1, scope.4),
            (7, 3, 42, scope.3, scope.4 + 1),
        ] {
            assert!(!ed.current(other, viewport, 11));
            assert_ne!(field_id(scope), field_id(other));
        }
        assert!(!ed.current(scope, viewport, 12));
        assert!(!ed.current(scope, egui::ViewportId::from_hash_of("another"), 11));
        bp.manage.property_tab = GamePropertiesTab::Betas;
        assert!(binding(&bp, Some(7), 3).is_none());
        assert!(binding(&bp, None, 3).is_none());
    }
    #[test]
    fn w51_sort_name_reflow_and_reconnect_require_a_fresh_gesture() {
        let base = Baseline { name: Some("Draft".into()), revision: 2 };
        let mut ed = Editor::new((7, 3, 42, 1, 0), base, 1, egui::ViewportId::ROOT);
        let original = Id::new((1, 100));
        let resized = Id::new((1, 150));
        let unplugged = Id::new((0, 150));
        assert!(!ed.keyboard_ready(original, 1, false));
        assert!(ed.keyboard_ready(original, 2, true));
        assert!(!ed.keyboard_ready(resized, 3, true));
        assert!(!ed.keyboard_ready(resized, 3, false));
        assert!(!ed.keyboard_ready(resized, 4, true));
        assert!(ed.keyboard_ready(resized, 5, false));
        assert!(!ed.keyboard_ready(unplugged, 6, false));
        assert!(ed.keyboard_ready(unplugged, 7, false));
        assert_eq!(ed.draft, "Draft");
    }

    #[test]
    fn w51_oversized_controller_selector_requires_a_complete_value() {
        use crate::bigpicture::steam_ui::controller::controller_calibration_paint::controller_deep_bridge::stacked_property_controller;

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [0.85, 1.0, 1.25, 1.5] {
                let title = "Long localized game title ".repeat(40);
                let layout = stacked_property_controller(
                    ui.painter(),
                    [&title, "Requires a restart", "Use default settings"],
                    [w::font(16.0 * scale), w::font(14.0 * scale), w::font(16.0 * scale)],
                    320.0, scale, true,
                ).unwrap();
                let clip = Rect::from_min_size(pos2(20.0, 40.0), vec2(320.0, 180.0));
                let row = Rect::from_min_size(
                    pos2(20.0, clip.bottom() - layout.height), vec2(320.0, layout.height));
                let field = Some(layout.well);
                let hit = selector_hit_rect(row, field, clip);
                assert!(!complete_row_clip(row, clip));
                assert!(complete_row_clip(hit, clip));
                assert!(!complete_row_clip(hit, hit.shrink(1.0)));
                assert_eq!(selector_hit_rect(row, field, row), row);
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn m24k_one_clipped_pass_keeps_local_draft_but_rearms_exact_input() {
        let original = Id::new("original");
        let resized = Id::new("resized");
        let mut ed = ime_editor((7, 3, 42, 1, 0), "Before");
        ed.native_commit_draft(" \u{4e2d}");
        let draft = ed.draft.clone();
        assert!(!ed.keyboard_ready(original, 1, false));
        assert!(ed.keyboard_ready(original, 2, false));

        assert!(ed.observe_clip(3, false, false));
        assert!(ed.observe_clip(3, true, false));
        assert!(ed.observe_clip(3, true, false));
        assert!(ed.keyboard_shown.is_none());
        assert_eq!(ed.draft, draft);
        assert!(ed.observe_clip(4, true, true));
        assert!(!ed.keyboard_ready(resized, 4, true));
        assert!(!ed.keyboard_ready(resized, 5, true));
        assert!(ed.keyboard_ready(resized, 6, false));
        assert_eq!(ed.draft, draft);
        assert_eq!(ed.base.name.as_deref(), Some("Before"));

        assert!(ed.observe_clip(7, true, false));
        assert!(ed.observe_clip(8, false, false));
        assert!(!ed.observe_clip(8, true, false));
    }

    #[test]
    fn w51_sort_name_field_stays_reachable_under_wrapped_copy() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [0.85, 1.0, 1.25, 1.5] {
                for width in [320.0, 640.0, 1000.0] {
                    let l = layout(ui, 16.0, 24.0, width, scale, 44.0,
                        "Personnaliser le nom pour le tri", &"Long localized description ".repeat(14));
                    assert!(l.row.contains_rect(l.field));
                    assert!(l.field.height() >= 43.99);
                    let note_end = l.text_left + l.note.size().x;
                    let copy_bottom = l.row.top() + (l.text_left - l.row.left())
                        + l.title.size().y + 3.0 * scale + l.note.size().y;
                    assert!(note_end <= l.field.left() || copy_bottom <= l.field.top());
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_sort_name_caret_uses_the_visible_scrolled_text() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.25, 1.5] {
                let clip = Rect::from_min_size(pos2(20.0, 24.0), vec2(410.0, 250.0));
                let l = layout(ui, 20.0, 26.0, 320.0, s, 44.0,
                    "Custom Sort Name", "Use this name when sorting games.");
                let field = l.field.shrink2(vec2(8.0 * s, 4.0 * s));
                let dock = Rect::from_min_size(pos2(20.0, 250.0), vec2(410.0, 230.0));
                assert!(editor_caret_area(field, clip, Some(dock)));
                assert!(!editor_caret_area(field, clip, None));
                assert!(!editor_caret_area(field, clip, Some(field.translate(vec2(0.0, 2.0)))));
                assert!(!editor_caret_area(field, field.shrink(1.0), Some(dock)));

                let name = "Synthetic Game Title ".repeat(6);
                let mut ed = Editor::new((7, 3, 42, 1, 0),
                    Baseline { name: Some(name.clone()), revision: 2 }, 1, egui::ViewportId::ROOT);
                let len = name.chars().count();
                assert_eq!(ed.keyboard.caret, len);
                ed.keyboard.selected_all = true;
                ed.move_caret(ui, ui.painter(), field, s, Color32::WHITE, field.left_center());
                assert!((1..len).contains(&ed.keyboard.caret));
                assert!(!ed.keyboard.selected_all);
                assert_eq!(ed.draft, name);
            }
        });
        textures.finish(&mut output);
    }

    fn ime_editor(scope: Binding, text: &str) -> Editor {
        Editor::new(scope, Baseline { name: Some(text.into()), revision: 2 }, 0,
            egui::ViewportId::ROOT)
    }

    fn sort_ime_frame(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        ed: &mut Editor,
        events: Vec<egui::Event>,
    ) -> SortNameEnter {
        sort_ime_frame_and_reservation(ctx, textures, ed, events).0
    }

    fn sort_ime_frame_and_reservation(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        ed: &mut Editor,
        events: Vec<egui::Event>,
    ) -> (SortNameEnter, bool) {
        let mut result = (SortNameEnter::None, false);
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            reserve_enter(ui.ctx());
            let enter = take_enter(ui.ctx());
            let (text, native) = ed.native_ime.take(ui.ctx(), true);
            ed.native_commit_draft(&text);
            let edit_frame = native || ed.edit_physical_draft(ui.ctx(), false);
            result = (sort_name_enter(enter, false, false, edit_frame, &ed.native_ime.preedit), enter);
            ed.native_ime.offered = Some(ui.ctx().cumulative_frame_nr());
        });
        textures.finish(&mut output);
        result
    }

    fn sort_enter(pressed: bool) -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: Some(egui::Key::Enter),
            pressed,
            // Like egui-winit, leave repeat classification to egui's key-down state.
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn sort_preedit(text: &str) -> egui::Event {
        egui::Event::Ime(egui::ImeEvent::Preedit { text: text.into(), active_range_chars: None })
    }

    fn m44d_native_batch(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        ime: &mut SortNameNativeIme,
        events: Vec<egui::Event>,
        armed: bool,
    ) -> (String, bool, bool, SortNameEnter) {
        let mut observed = (String::new(), false, false, SortNameEnter::None);
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            reserve_enter(ui.ctx());
            let enter = take_enter(ui.ctx());
            let (committed, claimed) = ime.take(ui.ctx(), armed);
            let physical = has_physical_sort_edit(ui.ctx());
            let action = sort_name_enter(enter, false, false, claimed || physical, &ime.preedit);
            observed = (committed, claimed, physical, action);
            ime.offered = Some(ui.ctx().cumulative_frame_nr());
        });
        textures.finish(&mut output);
        observed
    }

    #[test]
    fn m44d_sort_name_idle_clear_preserves_physical_batch() {
        use egui::Event;
        for physical in [Event::Text("fresh".into()), Event::Paste("fresh".into()), Event::Key { key: egui::Key::ArrowLeft, physical_key: Some(egui::Key::ArrowLeft), pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }] {
            for physical_first in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut ime = SortNameNativeIme::default();
                m44d_native_batch(&ctx, &mut textures, &mut ime, vec![], true);
                let mut events = vec![sort_preedit(""), physical.clone()];
                if physical_first { events.reverse(); }
                events.push(sort_enter(true));
                let observed = m44d_native_batch(&ctx, &mut textures, &mut ime, events, true);
                assert_eq!(observed, (String::new(), false, true, SortNameEnter::None));
                assert_eq!(ime.preedit, SortNamePreedit::None);
                m44d_native_batch(&ctx, &mut textures, &mut ime, vec![sort_enter(false)], true);
                assert_eq!(m44d_native_batch(&ctx, &mut textures, &mut ime,
                    vec![sort_enter(true)], true).3, SortNameEnter::Apply);
            }
        }
    }

    #[test]
    fn m44d_sort_name_active_composition_still_owns_lifecycle_or_commit_batch() {
        use egui::{Event, ImeEvent};
        for clear_first in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ime = SortNameNativeIme::default();
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![], true);
            assert!(m44d_native_batch(&ctx, &mut textures, &mut ime,
                vec![sort_preedit("wo")], true).1);
            let mut terminal = vec![Event::Ime(ImeEvent::Commit("word".into())), Event::Text("echo".into()), sort_enter(true)];
            if clear_first { terminal.insert(0, sort_preedit("")); }
            let observed = m44d_native_batch(&ctx, &mut textures, &mut ime, terminal, true);
            assert_eq!(observed, ("word".into(), true, false, SortNameEnter::None));
        }
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut old = SortNameNativeIme::default();
        m44d_native_batch(&ctx, &mut textures, &mut old, vec![], true);
        m44d_native_batch(&ctx, &mut textures, &mut old, vec![sort_preedit("old")], true);
        let mut next = SortNameNativeIme::default();
        m44d_native_batch(&ctx, &mut textures, &mut next, vec![], false);
        assert_eq!(m44d_native_batch(&ctx, &mut textures, &mut next, vec![
            sort_preedit(""), Event::Text("new".into()),
        ], true), (String::new(), false, true, SortNameEnter::None));
        assert_eq!(m44d_native_batch(&ctx, &mut textures, &mut next, vec![
            Event::Ime(ImeEvent::Commit("stale".into())),
        ], true).0, "");
        assert!(m44d_native_batch(&ctx, &mut textures, &mut next, vec![sort_preedit("fresh")], true).1);
        assert_eq!(m44d_native_batch(&ctx, &mut textures, &mut next, vec![
            Event::Ime(ImeEvent::Commit("fresh".into())),
        ], true).0, "fresh");
    }

    #[test]
    fn m44d_sort_name_idle_clear_keeps_editor_draft_and_enter_fence() {
        use egui::Event;
        for physical_first in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ed = ime_editor((7, 3, 42, 1, 0), "Draft");
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
            let mut events = vec![sort_preedit(""), Event::Text("X".into())];
            if physical_first { events.reverse(); }
            events.push(sort_enter(true));
            assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, events), SortNameEnter::None);
            assert_eq!(ed.draft, "DraftX");
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_enter(false)]);
            assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed,
                vec![sort_enter(true)]), SortNameEnter::Apply);
        }
    }


    #[test]
    fn w52_sort_name_candidate_and_platform_commit_are_not_apply() {
        use SortNameEnter::{Apply, Candidate, None as Ignore};
        assert_eq!(sort_name_enter(true, true, true, false, &SortNamePreedit::None), Candidate);
        assert_eq!(sort_name_enter(true, true, false, false, &SortNamePreedit::None), Ignore);
        assert_eq!(sort_name_enter(true, false, true, false, &SortNamePreedit::None), Ignore);
        assert_eq!(sort_name_enter(true, false, false, true, &SortNamePreedit::None), Ignore);
        assert_eq!(sort_name_enter(true, false, false, false, &SortNamePreedit::None), Apply);

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ed = ime_editor((7, 3, 42, 1, 0), "排序");
        assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]), Ignore);
        assert_eq!(
            sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_preedit("ni"), sort_enter(true)]),
            (Ignore, true),
        );
        assert_eq!(ed.draft, "排序");
        assert_eq!(ed.preview().0.as_ref(), "排序ni");
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Ignore, false));
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(false)]), (Ignore, false));
        // An independent Enter while the existing candidate is still live is
        // reserved but may not Apply, even without another Preedit event.
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Ignore, true));
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(false)]), (Ignore, false));
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![
            sort_preedit(""), egui::Event::Ime(egui::ImeEvent::Commit("你👩‍💻e\u{301}".into())),
            sort_enter(true),
        ]), (Ignore, true));
        assert_eq!(ed.draft, "排序你👩‍💻e\u{301}");
        assert!(ed.native_ime.preview.is_empty());
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Ignore, false));
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(false)]), (Ignore, false));
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Apply, true));
    }

    #[test]
    fn m13k_sort_name_release_then_press_in_one_batch_confirms_once_after_native_commit() {
        use SortNameEnter::{Apply, None as Ignore};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ed = ime_editor((7, 3, 42, 1, 0), "Draft");
        assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]), Ignore);
        assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("ni")]), Ignore);
        assert_eq!(ed.draft, "Draft");
        // The key may precede the platform commit in the native event batch.
        assert_eq!(
            sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![
                sort_enter(true),
                sort_preedit(""),
                egui::Event::Ime(egui::ImeEvent::Commit("\u{306b}".into())),
            ]),
            (Ignore, true),
        );
        assert_eq!(ed.draft, "Draft\u{306b}");
        assert!(ed.native_ime.preview.is_empty());
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Ignore, false));
        assert_eq!(
            sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(false), sort_enter(true)]),
            (Apply, true),
        );
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), (Ignore, false));
        assert_eq!(ed.draft, "Draft\u{306b}");
    }

    #[test]
    fn w52_sort_name_preedit_keeps_the_active_segment_in_displayed_clusters() {
        use egui::{Event, ImeEvent};
        let pre = |text: &str, active_range_chars| Event::Ime(ImeEvent::Preedit {
            text: text.into(), active_range_chars,
        });
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ed = ime_editor((7, 3, 42, 1, 0), "甲乙");
        ed.keyboard.caret = 1;
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        let word = "中文👩‍💻好";
        // Scalar indices 3..4 are inside the joined emoji. The selection
        // is projected past the existing 甲, not over the whole preedit.
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![pre(word, Some(3..4))]);
        assert_eq!(ed.preview(), (std::borrow::Cow::Borrowed("甲中文👩‍💻好乙"), 6, Some(3..6)));
        // The filtered tab still counts in the platform's scalar indices.
        // A collapsed cursor snaps forward, with no selection.
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![pre("文\t👩‍💻", Some(4..4))]);
        assert_eq!(ed.preview(), (std::borrow::Cow::Borrowed("甲文👩‍💻乙"), 5, None));
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![pre("字", Some(usize::MAX..usize::MAX))]);
        assert_eq!(ed.preview(), (std::borrow::Cow::Borrowed("甲字乙"), 2, None));
        assert_eq!(ed.draft, "甲乙");
        assert_eq!(ed.keyboard.caret, 1);
    }

    #[test]
    fn w52_sort_name_long_preview_does_not_display_half_a_candidate() {
        use egui::{Event, ImeEvent};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ed = ime_editor((7, 3, 42, 1, 0), "既有标题");
        // The opening layout policy legitimately retires a pre-setup
        // selection. Select after the first settled/armed editor frame, as
        // a real user would; do not undo that lifecycle reset in production.
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        ed.keyboard.selected_all = true;
        assert!(ed.keyboard.selected_all);
        let prefix = "界".repeat(MAX_CHARS - 1);
        for suffix in ["👩‍💻", "e\u{301}", "🇨🇳"] {
            let word = format!("{prefix}{suffix}尾");
            let pre = Event::Ime(ImeEvent::Preedit {
                text: word.clone(), active_range_chars: Some(MAX_CHARS - 1..usize::MAX),
            });
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![pre]);
            let (visible, caret, selected) = ed.preview();
            assert!(ed.keyboard.selected_all);
            assert_eq!(visible.as_ref(), prefix.as_str());
            assert_eq!((caret, selected), (MAX_CHARS - 1, None));
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![Event::Ime(ImeEvent::Commit(word))]);
            assert_eq!(ed.draft, "既有标题");
            assert!(ed.invalid);
            assert!(ed.keyboard.selected_all);
        }
    }

    #[test]
    fn m22u_sort_name_preview_uses_remaining_room_without_clipping_committed_suffix() {
        use egui::{Event, ImeEvent};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let committed = "界".repeat(MAX_CHARS - 2);
        let mut ed = ime_editor((7, 3, 42, 1, 0), &committed);
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        ed.keyboard.caret = 64;
        for suffix in ["e\u{301}", "\u{1f469}\u{200d}\u{1f4bb}", "\u{1f1ef}\u{1f1f5}"] {
            let candidate = format!("A{suffix}");
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![Event::Ime(ImeEvent::Preedit {
                text: candidate.clone(), active_range_chars: Some(1..usize::MAX),
            })]);
            let (visible, caret, selected) = ed.preview();
            let expected = format!("{}A{}", "界".repeat(64), "界".repeat(MAX_CHARS - 2 - 64));
            assert_eq!(visible.as_ref(), expected);
            assert_eq!(visible.chars().count(), MAX_CHARS - 1);
            assert_eq!((caret, selected), (65, None));
            assert_eq!(ed.draft, committed);
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![Event::Ime(ImeEvent::Commit(candidate))]);
            assert!(ed.invalid);
            assert_eq!(ed.draft, committed);
            assert_eq!(ed.keyboard.caret, 64);
        }
        // A preceding, unpaired RI changes regional pairing: the candidate
        // literal's first two RIs fit two scalars but their joint context
        // would split the second flag. Refuse the preview prefix completely.
        let ri_draft = format!("{}\u{1f1ef}", "界".repeat(MAX_CHARS - 3));
        let mut ri = ime_editor((7, 3, 44, 1, 0), &ri_draft);
        let ri_ctx = egui::Context::default();
        let mut ri_textures = crate::test_textures::FrameTextures::default();
        sort_ime_frame(&ri_ctx, &mut ri_textures, &mut ri, vec![]);
        let flags = "\u{1f1f5}\u{1f1fa}\u{1f1f8}";
        sort_ime_frame(&ri_ctx, &mut ri_textures, &mut ri, vec![sort_preedit(flags)]);
        assert_eq!(ri.preview(), (std::borrow::Cow::Borrowed(ri_draft.as_str()), MAX_CHARS - 2, None));
        sort_ime_frame(&ri_ctx, &mut ri_textures, &mut ri, vec![Event::Ime(ImeEvent::Commit(flags.into()))]);
        assert!(ri.invalid);
        assert_eq!(ri.draft, ri_draft);
        // Full existing text remains untouched; a zero-room IME candidate
        // cannot paint an extra scalar or erase its original cursor.
        let full = "界".repeat(MAX_CHARS);
        let mut ed = ime_editor((7, 3, 43, 1, 0), &full);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        ed.keyboard.caret = 64;
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("字")]);
        assert_eq!(ed.preview(), (std::borrow::Cow::Borrowed(full.as_str()), 64, None));
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![Event::Ime(ImeEvent::Commit("字".into()))]);
        assert!(ed.invalid);
        assert_eq!(ed.draft, full);
        // A current explicit select-all still has the entire replacement
        // budget; preview is independent of saved data until confirmation.
        ed.keyboard.selected_all = true;
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("字")]);
        assert_eq!(ed.preview().0.as_ref(), "字");
        assert_eq!(ed.draft, full);
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![Event::Ime(ImeEvent::Commit("字".into()))]);
        assert!(!ed.invalid);
        assert_eq!(ed.draft, "字");
    }

    #[test]
    fn w52_sort_name_candidate_enter_in_clear_commit_gap_does_not_apply() {
        use egui::{Event, ImeEvent};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ed = ime_editor((7, 3, 42, 1, 0), "旧名");
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("zi")]);
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("")]);
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]),
            (SortNameEnter::None, true));
        assert_eq!(ed.draft, "旧名");
        assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![
            Event::Ime(ImeEvent::Commit("字".into())), sort_enter(false),
        ]), SortNameEnter::None);
        assert_eq!(ed.draft, "旧名字");
        assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_enter(true)]), SortNameEnter::Apply);
    }

    #[test]
    fn w52_sort_name_back_retires_preedit_and_late_commit_cannot_edit_successor() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.manage.property_tab = GamePropertiesTab::Customization;
        let scope = binding(&bp, Some(7), 3).unwrap();
        let mut ed = ime_editor(scope, "原名称");
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
        sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("jiu")]);
        assert_eq!(ed.native_ime.preview, "jiu");

        let h: Handle = Arc::new(Mutex::new(Some(ed)));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            {
                let mut slot = h.lock().unwrap();
                let ed = slot.as_mut().unwrap();
                ed.last_frame = frame;
                publish(ui.ctx(), ed, &h, frame);
            }
            assert!(consume_private_beta_editor_back(&mut bp, ui.ctx(), Some(7), 3));
            assert_eq!(bp.focus.current, Some(field_id(scope)));
        });
        textures.finish(&mut output);
        assert!(h.lock().unwrap().is_none());

        let mut next = ime_editor(scope, "原名称");
        sort_ime_frame(&ctx, &mut textures, &mut next, vec![]);
        assert_eq!(sort_ime_frame_and_reservation(&ctx, &mut textures, &mut next, vec![
            egui::Event::Ime(egui::ImeEvent::Commit("旧".into())), sort_enter(true),
        ]), (SortNameEnter::None, true));
        assert_eq!(next.draft, "原名称");
        sort_ime_frame(&ctx, &mut textures, &mut next, vec![sort_preedit("xin")]);
        sort_ime_frame(&ctx, &mut textures, &mut next, vec![egui::Event::Ime(egui::ImeEvent::Commit("新".into()))]);
        assert_eq!(next.draft, "原名称新");
    }

    #[test]
    fn w52_sort_name_cleared_preedit_retires_on_ordinary_edit() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        for clear_in_edit_batch in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ed = ime_editor((7, 3, 42, 1, 0), "甲乙");
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("jiu")]);
            let mut edit = Vec::new();
            if clear_in_edit_batch {
                edit.push(sort_preedit(""));
            } else {
                sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("")]);
                assert_eq!(ed.native_ime.preedit, SortNamePreedit::Cleared);
            }
            edit.push(Event::Key {
                key: Key::ArrowLeft,
                physical_key: Some(Key::ArrowLeft),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
            sort_ime_frame(&ctx, &mut textures, &mut ed, edit);
            assert_eq!(ed.keyboard.caret, 1);
            assert_eq!(ed.native_ime.preedit, SortNamePreedit::None);
            assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, vec![
                Event::Ime(ImeEvent::Commit("旧".into())),
                Event::Text("X".into()),
                sort_enter(true),
            ]), SortNameEnter::None);
            assert_eq!(ed.draft, "甲X乙");
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("xin")]);
            sort_ime_frame(&ctx, &mut textures, &mut ed, vec![
                sort_preedit(""), Event::Ime(ImeEvent::Commit("新".into())),
                Event::Text("duplicate".into()),
            ]);
            assert_eq!(ed.draft, "甲X新乙");
        }
    }

    #[test]
    fn w52_sort_name_late_tail_and_typing_share_a_batch_without_crossing_games() {
        use egui::{Event, ImeEvent};
        for switch_app in [false, true] {
            for commit_first in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut ed = ime_editor((7, 3, 42, 1, 0), "甲");
                sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
                sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("jiu")]);
                sort_ime_frame(&ctx, &mut textures, &mut ed, vec![sort_preedit("")]);
                if switch_app {
                    ed = ime_editor((7, 3, 43, 2, 1), "乙");
                    sort_ime_frame(&ctx, &mut textures, &mut ed, vec![]);
                }
                let mut events = vec![
                    Event::Ime(ImeEvent::Commit("旧".into())), Event::Text("X".into()),
                ];
                if !commit_first {
                    events.reverse();
                }
                assert_eq!(sort_ime_frame(&ctx, &mut textures, &mut ed, events), SortNameEnter::None);
                assert_eq!(ed.draft, if switch_app { "乙X" } else { "甲X" });
            }
        }
    }

    #[test]
    fn w52_sort_name_whole_grapheme_and_scrolled_caret_do_not_cross_clips() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let scope = (7, 3, 42, 1, 0);
            let text = "Очень длинное название игры ".repeat(4) + "e\u{301} 👩‍💻";
            assert!(text.chars().count() < MAX_CHARS);
            for scale in [0.85, 1.0, 1.25, 1.5] {
                let mut ed = ime_editor(scope, &text);
                let inner = Rect::from_min_size(pos2(30.0, 48.0), vec2(150.0, 38.0 * scale));
                let dock = inner.translate(vec2(0.0, 140.0));
                for point in [inner.left_center(), inner.right_center()] {
                    ed.move_caret(ui, ui.painter(), inner, scale, Color32::WHITE, point);
                    let at = ed.keyboard.caret;
                    assert!(at > 0 && at <= text.chars().count());
                    let before = text.chars().nth(at - 1);
                    let after = text.chars().nth(at);
                    assert_ne!(after, Some('\u{301}'));
                    assert_ne!(after, Some('\u{200d}'));
                    assert_ne!(before, Some('\u{200d}'));
                    let cursor = sort_name_ime_cursor(ui.painter(), inner, &text,
                        w::font(16.0 * scale), Color32::WHITE, at);
                    assert!(inner.contains_rect(cursor));
                    let galley = ui.painter().layout_no_wrap(text.clone(),
                        w::font(16.0 * scale), Color32::WHITE);
                    let local = galley.pos_from_cursor(egui::text::CCursor::new(at)).min.x.max(0.0);
                    let scroll = (local - inner.width() * 0.7)
                        .clamp(0.0, (galley.size().x - inner.width() + 6.0).max(0.0));
                    let logical = (inner.left() + local - scroll).clamp(inner.left(), inner.right());
                    assert!((cursor.center().x
                        - logical.clamp(inner.left() + 1.25, inner.right() - 1.25)).abs() < 0.001);
                }
                assert!(editor_caret_area(inner, inner, Some(dock)));
                assert!(!editor_caret_area(inner, inner.shrink(1.0), Some(dock)));
                assert!(!editor_caret_area(inner, inner, Some(inner)));
                assert_eq!(ed.draft, text);
            }
            let full = "界".repeat(MAX_CHARS - 2);
            let mut ed = ime_editor(scope, &full);
            ed.native_commit_draft("👩‍💻");
            assert!(ed.invalid);
            assert_eq!(ed.draft, full);
            ed.native_commit_draft("e\u{301}");
            assert!(!ed.invalid);
            assert_eq!(ed.draft, full + "e\u{301}");
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_sort_name_reset_readback_reorders_real_title_keys_and_reopens_empty() {
        use crate::bigpicture::screens::library_search::{LibrarySortKey,LibrarySortMode};
        use std::cmp::Ordering;
        let mut prefs=crate::app::Prefs::default();
        let scope=(7,3,42,1,0);
        let other_owner=(8,3,42,1,0);
        let empty=Baseline::read(&prefs,scope);
        assert!(empty.name.is_none());
        let mixed=format!("Z{}", "\u{4e2d}A".repeat(63));
        assert_eq!(mixed.chars().count(),127);
        let original=LibrarySortKey{app_id:42,title:"Alpha \u{6d4b}\u{8bd5}",..Default::default()};
        let peer=LibrarySortKey{app_id:43,title:"Beta \u{6d4b}\u{8bd5}",..Default::default()};
        let title_order=|prefs:&crate::app::Prefs| LibrarySortMode::Title.cmp_entries_with_sort_names(
            &original,&peer,prefs.bp_library_sort_names(scope.0));
        assert_eq!(title_order(&prefs),Ordering::Less);
        assert_eq!(write_name_snapshot(&mut prefs,scope,&empty,&mixed),Some(true));
        let named=Baseline::read(&prefs,scope);
        assert_eq!(named.name.as_deref(),Some(mixed.as_str()));
        assert_eq!(title_order(&prefs),Ordering::Greater);
        let other_base=Baseline::read(&prefs,other_owner);
        assert_eq!(write_name_snapshot(&mut prefs,other_owner,&other_base,"Separate"),Some(true));
        // Old empty baseline cannot overwrite a new committed name.
        assert_eq!(write_name_snapshot(&mut prefs,scope,&empty,""),None);
        let first=Editor::new(scope,named.clone(),10,egui::ViewportId::ROOT);
        let mut cancelled=first;
        let old_id=cancelled.overlay_id();
        let old_caret=cancelled.caret_id();
        cancelled.draft.clear();
        let action=osk::apply_overlay_action(&mut cancelled.keyboard,&mut cancelled.draft,
            osk::OverlayAction::Hide,Some(MAX_CHARS),false);
        assert!(action.hide&&!action.submitted);
        drop(cancelled);
        assert_eq!(Baseline::read(&prefs,scope),named,"touch cancel never submits the cleared draft");
        assert_eq!(title_order(&prefs),Ordering::Greater);
        assert_eq!(write_name_snapshot(&mut prefs,scope,&named,"  "),Some(true));
        let reset=Baseline::read(&prefs,scope);
        assert!(reset.name.is_none());
        assert_eq!(reset.revision,named.revision.wrapping_add(1));
        assert_eq!(title_order(&prefs),Ordering::Less);
        assert_eq!(prefs.bp_library_sort_as(other_owner.0,other_owner.2),Some("Separate"));
        assert_eq!(write_name_snapshot(&mut prefs,scope,&named,"Stale confirm"),None);
        let reopened=Editor::new(scope,reset.clone(),20,egui::ViewportId::ROOT);
        assert!(reopened.draft.is_empty());
        assert_ne!(reopened.overlay_id(),old_id);
        assert_ne!(reopened.caret_id(),old_caret);
        assert_eq!(write_name_snapshot(&mut prefs,scope,&reset,""),Some(false));
        assert_eq!(Baseline::read(&prefs,scope),reset);
        assert_eq!(original.title,"Alpha \u{6d4b}\u{8bd5}");
    }

    #[test]
    fn w52_sort_name_pad_back_and_touch_escape_restore_original_input_visit() {
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp=BigPicture::default();
        bp.open(Page::GameManage(42),1.0);
        bp.manage.property_tab=GamePropertiesTab::Customization;
        let scope=binding(&bp,Some(7),3).unwrap();
        let base=Baseline{name:None,revision:4};
        let mut ed=Editor::new(scope,base.clone(),1,egui::ViewportId::ROOT);
        ed.native_commit_draft("\u{4e2d}English");
        let old_id=ed.overlay_id();
        let h:Handle=Arc::new(Mutex::new(Some(ed)));
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            let frame=ui.ctx().cumulative_frame_nr();
            {
                let mut slot=h.lock().unwrap();
                let ed=slot.as_mut().unwrap();
                ed.last_frame=frame;
                publish(ui.ctx(),ed,&h,frame);
            }
            assert!(consume_private_beta_editor_back(&mut bp,ui.ctx(),Some(7),3));
            assert_eq!(bp.focus.current,Some(field_id(scope)));
            assert!(private_beta_input_fenced(ui.ctx()));
        });
        textures.finish(&mut out);
        assert!(h.lock().unwrap().is_none());
        let mut next=Editor::new(scope,base,20,egui::ViewportId::ROOT);
        assert!(next.draft.is_empty());
        assert_ne!(next.overlay_id(),old_id);
        let geometry=Id::new("same-field-geometry");
        assert!(!next.keyboard_ready(geometry,20,true));
        assert!(!next.keyboard_ready(geometry,21,true));
        let _=next.keyboard_ready(geometry,22,false);
        assert!(next.keyboard_ready(geometry,23,false));
        next.native_commit_draft("Pending \u{4e2d}");
        let action=osk::apply_overlay_action(&mut next.keyboard,&mut next.draft,
            osk::OverlayAction::Escape,Some(MAX_CHARS),false);
        assert!(action.hide&&!action.submitted);
        let mut out=ctx.run_ui(egui::RawInput::default(),|ui|{
            finish_private_beta_editor_back(&mut bp,ui.ctx(),field_id(scope));
            assert_eq!(bp.focus.current,Some(field_id(scope)));
            assert!(private_beta_input_fenced(ui.ctx()));
        });
        textures.finish(&mut out);
        bp.open(Page::GameManage(43),2.0);
        bp.manage.property_tab=GamePropertiesTab::Customization;
        let successor=binding(&bp,Some(7),3).unwrap();
        assert!(!next.current(successor,egui::ViewportId::ROOT,21));
        assert_ne!(field_id(scope),field_id(successor));
    }

    #[test]
    fn m42m_sort_name_globe_retires_native_tail_and_touch_picks_one_bounded_word() {
        use crate::bigpicture::osk_prefs::{OskInputLanguage, OskPreferences};
        use egui::{Event, ImeEvent, Modifiers, PointerButton};

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let theme = ui::Theme::default();
        let globe = Id::unique(("bp-osk-k", 4usize, 1usize));
        let touch = |at, pressed| vec![
            Event::PointerMoved(at),
            Event::PointerButton { pos: at, button: PointerButton::Primary, pressed,
                modifiers: Modifiers::NONE },
        ];
        let prefix = "界".repeat(MAX_CHARS - 6);
        let suffix = "👩‍💻末";
        let original = format!("{prefix}{suffix}");

        for scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.open(Page::GameManage(42), 1.0);
            bp.manage.property_tab = GamePropertiesTab::Customization;
            let scope = binding(&bp, Some(7), 3).unwrap();
            let mut ed = ime_editor(scope, &original);
            ed.keyboard.allow_pinyin(true);
            ed.keyboard.instant_menus = true;
            ed.keyboard.nav_sounds = false;
            osk::publish_overlay_preferences_for_test(&ctx, OskPreferences {
                enabled_languages: vec![OskInputLanguage::ZhCnPinyin, OskInputLanguage::EnUsQwerty],
                current_layout: Some(OskInputLanguage::ZhCnPinyin),
                ..Default::default()
            });
            crate::bigpicture::steam_skin_switch::publish_active_skin(
                &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );

            let mut now = 1.0;
            let mut step = |ed: &mut Editor, textures: &mut crate::test_textures::FrameTextures,
                            events: Vec<Event>| {
                now += 0.1;
                let mut raw = egui::RawInput {
                    screen_rect: Some(screen), time: Some(now), focused: true, events,
                    ..Default::default()
                };
                let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
                vp.native_pixels_per_point = Some(scale);
                vp.focused = Some(true);
                let mut apply = false;
                let mut close = false;
                let mut out = ctx.run_ui(raw, |ui| {
                    let ctx = ui.ctx().clone();
                    if ctx.current_pass_index() != 0 || ctx.will_discard() {
                        return;
                    }
                    let touching = ctx.input(|i| i.pointer.any_down() || i.pointer.any_released());
                    reserve_enter(&ctx);
                    let enter = take_enter(&ctx);
                    let (native, layout_changed) = ed.take_native_frame(&ctx, true);
                    let was_composing = ed.keyboard.composing();
                    let edit_frame = native || ed.edit_physical_draft(&ctx, true);
                    let composing = ed.keyboard.composing();
                    let popup = ed.keyboard.has_extended_popup();
                    let enter_action = sort_name_enter(enter, was_composing, composing,
                        layout_changed || edit_frame || touching || popup, &ed.native_ime.preedit);
                    apply = enter_action == SortNameEnter::Apply && !ed.invalid;
                    if !apply {
                        ed.keyboard.field_rect = Some(Rect::from_min_size(pos2(40.0, 60.0), vec2(320.0, 40.0)));
                        ed.keyboard.sync_target(field_id(ed.scope), &ed.draft);
                        let (_, should_close, should_apply) = ed.step_overlay(ui, &theme, scale,
                            screen, now, None, false, enter, enter_action,
                            native, edit_frame, was_composing, composing, popup);
                        close = should_close;
                        apply = should_apply;
                    }
                    ed.native_ime.offered = Some(ctx.cumulative_frame_nr());
                });
                textures.finish(&mut out);
                (close, apply)
            };

            assert_eq!(step(&mut ed, &mut textures, vec![]), (false, false));
            assert_eq!(step(&mut ed, &mut textures, vec![]), (false, false));
            ed.keyboard.caret = MAX_CHARS - 6;
            assert_eq!(step(&mut ed, &mut textures, vec![sort_preedit("jiu")]), (false, false));
            assert_eq!(ed.native_ime.preview, "jiu");
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin");

            let at = ctx.read_response(globe).expect("real Globe cap").rect.center();
            assert_eq!(step(&mut ed, &mut textures, touch(at, true)), (false, false));
            let mut release = touch(at, false);
            release.push(sort_enter(true));
            assert_eq!(step(&mut ed, &mut textures, release), (false, false));
            assert_eq!(ed.keyboard.qa_language(), "EnUsQwerty");
            assert!(ed.native_ime.preview.is_empty(), "old platform preedit must disappear on layout change");
            assert_eq!(step(&mut ed, &mut textures, vec![sort_enter(false)]), (false, false));
            assert_eq!(step(&mut ed, &mut textures, vec![
                sort_preedit(""), Event::Ime(ImeEvent::Commit("旧".into())), sort_enter(true),
            ]), (false, false));
            assert_eq!(ed.draft, original, "old native terminal and Enter are not an edit");
            assert_eq!(step(&mut ed, &mut textures, vec![sort_enter(false)]), (false, false));

            let at = ctx.read_response(globe).expect("new layout Globe cap").rect.center();
            assert_eq!(step(&mut ed, &mut textures, touch(at, true)), (false, false));
            assert_eq!(step(&mut ed, &mut textures, touch(at, false)), (false, false));
            assert_eq!(ed.keyboard.qa_language(), "ZhCnPinyin");
            ed.keyboard.seed_bounded_pinyin_fixture("nihao");
            assert_eq!(step(&mut ed, &mut textures, vec![]), (false, false));
            let at = ed.keyboard.painted_bounded_candidate_fixture(0)
                .expect("real first Pinyin candidate rect").center();
            assert_eq!(step(&mut ed, &mut textures, touch(at, true)), (false, false));
            let mut release = touch(at, false);
            release.push(sort_enter(true));
            assert_eq!(step(&mut ed, &mut textures, release), (false, false));
            let expected = format!("{prefix}你好{suffix}");
            assert_eq!(ed.draft, expected);
            assert_eq!(ed.draft.chars().count(), MAX_CHARS);
            assert_eq!(ed.keyboard.caret, MAX_CHARS - 4);
            assert_eq!(step(&mut ed, &mut textures, vec![sort_enter(true)]), (false, false));
            assert_eq!(ed.draft, expected, "held Enter cannot submit or insert the word twice");

            // Same actual private Back route, not a manual draft clear.
            let base = ed.base.clone();
            let old_id = ed.overlay_id();
            let h: Handle = Arc::new(Mutex::new(Some(ed)));
            let mut cancelled = false;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                {
                    let mut slot = h.lock().unwrap();
                    if let Some(ed) = slot.as_mut() {
                        ed.last_frame = frame;
                        publish(ui.ctx(), ed, &h, frame);
                    }
                }
                cancelled |= consume_private_beta_editor_back(&mut bp, ui.ctx(), Some(7), 3);
            });
            textures.finish(&mut out);
            assert!(cancelled);
            assert!(h.lock().unwrap().is_none());
            assert_eq!(bp.focus.current, Some(field_id(scope)));

            let mut reopened = Editor::new(scope, base, ctx.cumulative_frame_nr(), egui::ViewportId::ROOT);
            assert_eq!(reopened.draft, original);
            assert_ne!(reopened.overlay_id(), old_id);
            // Re-arm only a fresh visit: a bare old terminal plus a new Enter
            // edge cannot leak the canceled text to a second game.
            bp.open(Page::GameManage(43), 2.0);
            bp.manage.property_tab = GamePropertiesTab::Customization;
            let next_scope = binding(&bp, Some(7), 3).unwrap();
            assert_ne!(field_id(next_scope), field_id(scope));
            assert!(!reopened.current(next_scope, egui::ViewportId::ROOT, reopened.last_frame));
            let next = "另一个游戏👩‍💻";
            reopened = ime_editor(next_scope, next);
            assert_eq!(step(&mut reopened, &mut textures, vec![sort_enter(false)]), (false, false));
            assert_eq!(step(&mut reopened, &mut textures, vec![
                Event::Ime(ImeEvent::Commit("串入".into())), sort_enter(true),
            ]), (false, false));
            assert_eq!(reopened.draft, next);
        }
    }

    #[test]
    fn w53_sort_name_rejected_pinyin_candidate_preserves_preedit_and_page() {
        use egui::{Event, Key, Modifiers};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut now = 1.0_f64;

        let mut step = |ed: &mut Editor,
                        scale: f32,
                        events: Vec<Event>,
                        confirm: bool,
                        enter: bool|
         -> (bool, bool) {
            now += 0.1;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(now),
                focused: true,
                events,
                ..Default::default()
            };
            let vp = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
            vp.native_pixels_per_point = Some(scale);
            vp.focused = Some(true);
            let mut result = (false, false);
            let mut out = ctx.run_ui(raw, |ui| {
                let was_composing = ed.keyboard.composing();
                let edit_frame = ed.edit_physical_draft(ui.ctx(), true);
                let composing = ed.keyboard.composing();
                let had_popup = ed.keyboard.has_extended_popup();
                let enter_action = sort_name_enter(
                    enter,
                    was_composing,
                    composing,
                    edit_frame || had_popup || confirm,
                    &ed.native_ime.preedit,
                );
                ed.keyboard.field_rect = Some(Rect::from_min_size(
                    pos2(40.0, 60.0),
                    vec2(320.0 * scale, 40.0 * scale),
                ));
                ed.keyboard.sync_target(field_id(ed.scope), &ed.draft);
                let (_, close, apply) = ed.step_overlay(
                    ui,
                    &theme,
                    scale,
                    screen,
                    now,
                    None,
                    confirm,
                    enter,
                    enter_action,
                    false,
                    edit_frame,
                    was_composing,
                    composing,
                    had_popup,
                );
                result = (close, apply);
            });
            textures.finish(&mut out);
            result
        };

        let key_edge = |key: Key, pressed: bool| Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let key_tap = |key| vec![key_edge(key, true), key_edge(key, false)];
        let pick_events = |key: Key, text: &str| {
            vec![key_edge(key, true), Event::Text(text.into()), key_edge(key, false)]
        };
        let nihao: [(usize, usize); 5] = [(3, 6), (1, 8), (2, 6), (2, 1), (1, 9)];
        let shijian: [(usize, usize); 7] = [(2, 2), (2, 6), (1, 8), (2, 7), (1, 8), (2, 1), (3, 6)];
        let cand0 = Id::unique(("bp-osk-pinyin", 2usize));
        let cand1 = Id::unique(("bp-osk-pinyin", 3usize));

        for (idx, scale) in [1.0_f32, 1.5_f32].into_iter().enumerate() {
            let base_draft = "界".repeat(MAX_CHARS - 1);
            let mut ed = ime_editor((7, 3, 42 + idx as u32, 1, 0), &base_draft);
            ed.keyboard.instant_menus = true;
            ed.keyboard.nav_sounds = false;

            // Warm up in zh-CN layout so Pinyin is active.
            assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));

            // 1) Page 1 multi-char candidate ("nihao" -> "你好") rejected via
            //    soft-keyboard tap/confirm, RT (Enter), physical Space, and physical 1.
            for &(row, col) in &nihao {
                ed.keyboard.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
            }
            assert_eq!(ed.keyboard.demo_composition(), Some(("nihao", 1)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, false));

            // Soft-keyboard candidate confirm on slot 0 ("你好").
            ed.keyboard.focus.current = Some(cand0);
            assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
            assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("nihao", 1)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));

            // Soft-keyboard RT (Enter -> SortNameEnter::Candidate) on slot 0.
            assert_eq!(step(&mut ed, scale, vec![], false, true), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("nihao", 1)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));

            // Physical Space and physical 1 on page 1.
            for events in [pick_events(Key::Space, " "), pick_events(Key::Num1, "1")] {
                assert_eq!(step(&mut ed, scale, events, false, false), (false, false));
                assert_eq!(ed.keyboard.demo_composition(), Some(("nihao", 1)));
                assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));
            }

            // Delete clears the pending word but leave this physical key held
            // so we can verify that its later repeat cannot edit the new word.
            assert_eq!(step(&mut ed, scale, vec![key_edge(Key::Delete, true)], false, false), (false, false));
            assert!(!ed.keyboard.composing());
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, false));

            // 2) Page 2 multi-char candidate ("shijian" page 2 -> "识见") rejected
            //    via soft-keyboard confirm, RT, physical Space, and physical 1.
            for &(row, col) in &shijian {
                ed.keyboard.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
            }
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 1)));
            assert_eq!(step(&mut ed, scale, key_tap(Key::ArrowRight), false, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));

            ed.keyboard.focus.current = Some(cand0);
            assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
            assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));

            assert_eq!(step(&mut ed, scale, vec![], false, true), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));

            for events in [pick_events(Key::Space, " "), pick_events(Key::Num1, "1")] {
                assert_eq!(step(&mut ed, scale, events, false, false), (false, false));
                assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));
                assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));
            }

            // egui derives repeat from its held-key set, not the supplied flag.
            // Until this Delete is released, it has no authority over the new word.
            assert_eq!(step(&mut ed, scale, vec![key_edge(Key::Delete, true)], false, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));
            assert_eq!((ed.draft.as_str(), ed.keyboard.caret, ed.invalid), (base_draft.as_str(), MAX_CHARS - 1, true));
            assert_eq!(step(&mut ed, scale, vec![key_edge(Key::Delete, false)], false, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("shijian", 2)));
            assert!(ed.invalid);

            // A fresh Delete can cancel; re-compose "nihao" and pick a fitting word.
            assert_eq!(step(&mut ed, scale, key_tap(Key::Delete), false, false), (false, false));
            assert!(!ed.keyboard.composing() && !ed.invalid);

            for &(row, col) in &nihao {
                ed.keyboard.focus.current = Some(Id::unique(("bp-osk-k", row, col)));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
            }
            assert_eq!(step(&mut ed, scale, pick_events(Key::Space, " "), false, false), (false, false));
            assert_eq!(ed.keyboard.demo_composition(), Some(("nihao", 1)));
            assert!(ed.invalid);

            // Pick fitting 1-char candidate ("你") via soft-keyboard confirm at 100% and physical 2 at 150%.
            if idx == 0 {
                ed.keyboard.focus.current = Some(cand1);
                assert_eq!(step(&mut ed, scale, vec![], false, false), (false, false));
                assert_eq!(step(&mut ed, scale, vec![], true, false), (false, false));
            } else {
                assert_eq!(step(&mut ed, scale, pick_events(Key::Num2, "2"), false, false), (false, false));
            }
            let expected = format!("{base_draft}你");
            assert_eq!(ed.draft, expected);
            assert_eq!(ed.draft.chars().count(), MAX_CHARS);
            assert_eq!(ed.keyboard.caret, MAX_CHARS);
            assert!(!ed.invalid);
        }
    }

    #[test]
    fn w50_sort_name_limit_empty_restore_and_controls_match_prefs() {
        assert_eq!(expected_value("   "), Some(None));
        assert_eq!(expected_value("  中文😀  "), Some(Some("中文😀")));
        assert!(normalized(&"界".repeat(127)).is_some());
        assert!(normalized(&"界".repeat(128)).is_none());
        assert!(normalized("no\tcontrol").is_none());
        assert!(normalized("no\nline").is_none());
    }

    #[test]
    fn m53a_sort_name_surrounding_replacement_cannot_be_inserted_or_apply() {
        use egui::{Event, ImeEvent, Key, Modifiers};
        for delete_first in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ime = SortNameNativeIme::default();
            let mut ed = ime_editor((7, 3, 42, 1, 0), &format!("{}👩‍💻尾", "界".repeat(MAX_CHARS - 7)));
            let original = ed.draft.clone();
            ed.keyboard.caret = MAX_CHARS - 7;
            let caret = ed.keyboard.caret;
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![], true);
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![sort_preedit("ni")], true);
            let word = "你😀";
            let mut events = vec![
                Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 1, after_chars: 1 }),
                Event::Ime(ImeEvent::Commit(word.into())),
            ];
            if !delete_first { events.reverse(); }
            events.extend([Event::Text(word.into()), Event::Key {
                key: Key::Backspace, physical_key: Some(Key::Backspace),
                pressed: true, repeat: false, modifiers: Modifiers::NONE,
            }, sort_enter(true)]);
            let got = m44d_native_batch(&ctx, &mut textures, &mut ime, events, true);
            ed.native_commit_draft(&got.0);
            assert_eq!(ed.draft, original);
            assert_eq!(got, (String::new(), true, false, SortNameEnter::None));
            assert_eq!(ed.keyboard.caret, caret);
            assert!(!ed.invalid);
            assert!(ime.preview.is_empty());
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![sort_enter(false)], true);
            // The next independent whole word has real capacity and remains
            // local. Candidate Enter cannot save until a new confirmation.
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![sort_preedit("xin")], true);
            let good=m44d_native_batch(&ctx, &mut textures, &mut ime,
                vec![Event::Ime(ImeEvent::Commit("新e\u{301}".into())),sort_enter(true)],true);
            ed.native_commit_draft(&good.0);
            assert_eq!(good.3, SortNameEnter::None);
            assert_eq!(ed.draft, format!("{}新e\u{301}👩‍💻尾", "界".repeat(MAX_CHARS - 7)));
            assert_eq!(ed.draft.chars().count(), MAX_CHARS);
            assert_eq!(ed.keyboard.caret, caret+3);
            m44d_native_batch(&ctx, &mut textures, &mut ime, vec![sort_enter(false)], true);
            assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut ime,vec![sort_enter(true)],true).3,
                SortNameEnter::Apply);
        }
    }

    #[test]
    fn m53a_sort_name_delete_only_retires_preedit_before_delayed_commit() {
        use egui::{Event, ImeEvent};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut ime = SortNameNativeIme::default();
        let blocked = (String::new(), true, false, SortNameEnter::None);
        m44d_native_batch(&ctx,&mut textures,&mut ime,vec![],true);
        m44d_native_batch(&ctx,&mut textures,&mut ime,vec![sort_preedit("jiu")],true);
        assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut ime,vec![
            Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 1, after_chars: 0 }),
            sort_preedit("late"), sort_enter(true)],true),blocked);
        assert_eq!(ime.preedit,SortNamePreedit::None);
        assert!(ime.preview.is_empty());
        assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut ime,vec![
            Event::Ime(ImeEvent::Commit("旧".into())),Event::Text("旧".into()),sort_enter(false)],true),blocked);
        m44d_native_batch(&ctx,&mut textures,&mut ime,vec![sort_preedit("xin")],true);
        assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut ime,vec![
            Event::Ime(ImeEvent::Commit("新".into())),sort_enter(true)],true),
            ("新".into(),true,false,SortNameEnter::None));
    }

    #[test]
    fn m53a_sort_name_rejected_replacement_does_not_replay_text_into_successor() {
        use egui::{Event, ImeEvent};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut old = SortNameNativeIme::default();
        let blocked = (String::new(), true, false, SortNameEnter::None);
        m44d_native_batch(&ctx,&mut textures,&mut old,vec![],true);
        m44d_native_batch(&ctx,&mut textures,&mut old,vec![sort_preedit("old")],true);
        let mut next=SortNameNativeIme::default();
        m44d_native_batch(&ctx,&mut textures,&mut next,vec![],false);
        assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut next,vec![
            Event::Ime(ImeEvent::DeleteSurrounding { before_chars: 2, after_chars: 1 }),
            Event::Ime(ImeEvent::Commit("旧".into())),Event::Text("旧".into()),sort_enter(true)],true),
            blocked);
        assert_eq!(next.preedit,SortNamePreedit::None);
        m44d_native_batch(&ctx,&mut textures,&mut next,vec![sort_enter(false)],true);
        m44d_native_batch(&ctx,&mut textures,&mut next,vec![sort_preedit("xin")],true);
        assert_eq!(m44d_native_batch(&ctx,&mut textures,&mut next,vec![
            Event::Ime(ImeEvent::Commit("新".into())),sort_enter(true)],true),
            ("新".into(),true,false,SortNameEnter::None));
    }
    #[test]
    fn m53a_sort_name_retired_echo_filters_only_adjacent_equal_text() {
        use egui::{Event, ImeEvent};
        for text_first in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ime = SortNameNativeIme::default();
            m44d_native_batch(&ctx,&mut textures,&mut ime,vec![],true);
            m44d_native_batch(&ctx,&mut textures,&mut ime,vec![sort_preedit("jiu")],true);
            m44d_native_batch(&ctx,&mut textures,&mut ime,vec![
                Event::Ime(ImeEvent::DeleteSurrounding {before_chars:1,after_chars:0})
            ],true);
            let mut events=vec![Event::Ime(ImeEvent::Commit("旧".into())),Event::Text("旧".into())];
            if text_first { events.reverse(); }
            events.push(Event::Text("新😀".into()));
            let mut output=ctx.run_ui(egui::RawInput{events,..Default::default()},|ui|{
                let (words, claimed)=ime.take(ui.ctx(),true);
                assert!(words.is_empty());
                assert!(!claimed);
                assert_eq!(ui.ctx().input(|i| i.events.clone()),vec![Event::Text("新😀".into())]);
            });
            textures.finish(&mut output);
        }
    }


}
