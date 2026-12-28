//! Visit- and account-scoped quick-chat settings. Only the visible field painter
//! receives phrase text; row labels, focus/narration IDs and feedback never do.
use super::super::*;
use crate::bigpicture::{
    handoff, identity, osk,
    osk_prefs::quick_chat::{self as prefs, QuickSet},
};
use std::sync::{Arc, Mutex};

const KEYS: [&str; 8] = [
    "osk-quick-chat-1", "osk-quick-chat-2", "osk-quick-chat-3", "osk-quick-chat-4",
    "osk-quick-chat-5", "osk-quick-chat-6", "osk-quick-chat-7", "osk-quick-chat-8",
];
const MAX_CHARS: usize = 256;
const MAX_BYTES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    owner: u64,
    epoch: u64,
    visit: u64,
    viewport: egui::ViewportId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Pass {
    frame: u64,
    pass: u64,
}

impl Pass {
    fn read(ctx: &egui::Context) -> Self {
        Self { frame: ctx.cumulative_frame_nr(), pass: ctx.cumulative_pass_nr() }
    }
    fn follows(self, old: Self) -> bool {
        self.pass >= old.pass && (self.frame == old.frame || old.frame.checked_add(1) == Some(self.frame))
    }
}

#[derive(Clone)]
struct Draft {
    slot: usize,
    before: QuickSet,
    text: String,
    keyboard: Arc<Mutex<osk::OskState>>,
    opened_frame: u64,
    failed: bool,
}

#[derive(Clone)]
struct Visit {
    scope: Scope,
    pass: Pass,
    current: Option<QuickSet>,
    draft: Option<Draft>,
    changed: bool,
}

fn visit_id(ctx: &egui::Context) -> Id {
    // Never acquire the Context again while its data is borrowed.
    Id::unique(("w50-quick-chat-visit", ctx.viewport_id()))
}

fn host_id(ctx: &egui::Context) -> Id {
    Id::unique(("w50-quick-chat-host", ctx.viewport_id()))
}

fn host_prepared(bp: &BigPicture, ctx: &egui::Context) -> bool {
    let id = host_id(ctx);
    let pass = Pass::read(ctx);
    let visit = bp.page_focus_epoch;
    ctx.data(|data| data.get_temp::<(Pass,u64)>(id)) == Some((pass,visit))
}

fn read(ctx: &egui::Context) -> Option<Visit> {
    let id = visit_id(ctx);
    ctx.data(|data| data.get_temp::<Visit>(id))
}

fn write(ctx: &egui::Context, visit: Visit) {
    let id = visit_id(ctx);
    ctx.data_mut(|data| data.insert_temp(id, visit));
}

/// Call on every root pass, including a page that no longer shows Settings.
pub(in crate::bigpicture) fn retire(ctx: &egui::Context) {
    let id = visit_id(ctx);
    let host = host_id(ctx);
    ctx.data_mut(|data| {
        data.remove::<Visit>(id);
        data.remove::<(Pass,u64)>(host);
    });
}

pub(super) fn surface_live(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game()
        && bp.page() == Page::Settings && bp.settings.section == KEYBOARD
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open()
        && !bp.is_lock_screen_active() && !bp.launch_dialog && !bp.launch_modal_owns_input()
        && !bp.guide_chord_sheet && bp.shortcut_picker.is_none()
        && !bp.osk_open() && !settings_dropdown_visible(bp) && handoff::focused(ctx)
}

fn scope_for(bp: &BigPicture, state: &client::State, demo: bool, exiting: bool,
    ctx: &egui::Context) -> Option<Scope> {
    if !surface_live(bp, ctx) || demo || exiting { return None; }
    let owner = identity::viewer(state)?;
    (state.launch_epoch != 0).then_some(Scope {
        owner, epoch: state.launch_epoch, visit: bp.page_focus_epoch, viewport: ctx.viewport_id(),
    })
}

fn scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Scope> {
    scope_for(bp, &f.app.state, f.app.demo, f.app.exiting, ctx)
}

fn prepared(bp: &BigPicture, ctx: &egui::Context) -> Option<Visit> {
    let pass = Pass::read(ctx);
    read(ctx).filter(|v| surface_live(bp, ctx) && v.pass == pass
        && v.scope.visit == bp.page_focus_epoch && v.scope.viewport == ctx.viewport_id())
}

/// Host must refresh before input/paint, and on leaving Settings/cover/blur.
/// No phrase or user identity is retained in the view when the scope retires.
pub(in crate::bigpicture) fn prepare(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) {
    prepare_state(bp, &f.app.state, f.app.demo, f.app.exiting, ctx);
}

/// Same preparation at the launcher root before Frame exists and before B
/// routing. This is the authoritative current login, not a viewed profile.
pub(in crate::bigpicture) fn prepare_state(bp: &mut BigPicture, state: &client::State,
    demo: bool, exiting: bool, ctx: &egui::Context) {
    if !surface_live(bp, ctx) || demo || exiting {
        retire(ctx);
        if identity::viewer(state).is_none() { let _ = prefs::snapshot(0); }
        return;
    }
    let pass = Pass::read(ctx);
    let host = host_id(ctx);
    let visit = bp.page_focus_epoch;
    ctx.data_mut(|data| data.insert_temp(host,(pass,visit)));
    let Some(scope) = scope_for(bp, state, demo, exiting, ctx) else {
        let id = visit_id(ctx);
        ctx.data_mut(|data| data.remove::<Visit>(id));
        if identity::viewer(state).is_none() { let _ = prefs::snapshot(0); }
        return;
    };
    let previous = read(ctx).filter(|v| v.scope == scope && pass.follows(v.pass));
    if previous.as_ref().is_some_and(|v| v.pass == pass) { return; }
    let current = prefs::snapshot(scope.owner);
    let mut changed = previous.as_ref().is_some_and(|v| v.changed);
    let draft = previous.and_then(|v| v.draft).and_then(|draft| {
        if current.as_ref() == Some(&draft.before) { Some(draft) }
        else { changed = true; None }
    });
    write(ctx, Visit { scope, pass, current, draft, changed });
}

pub(in crate::bigpicture) fn is_field_key(key: &str) -> bool {
    KEYS.contains(&key)
}

fn slot(key: &str) -> Option<usize> {
    KEYS.iter().position(|candidate| *candidate == key)
}

fn field_id(slot: usize) -> Id {
    Id::unique(("bp-set-row", KEYBOARD, KEYS[slot]))
}

fn option_label(slot: usize) -> String {
    t!("Option {n}", n = slot+1)
}

/// Only call for the currently visible private single-line field. Never use
/// this value as a row label, accessible name, QA field, narration or log.
pub(in crate::bigpicture) fn field_value(bp: &BigPicture, ctx: &egui::Context, key: &str) -> Option<String> {
    let slot = slot(key)?;
    let view = prepared(bp, ctx)?;
    let current = view.current.as_ref()?;
    Some(view.draft.filter(|d| d.slot == slot).map_or_else(|| current.slots[slot].clone(), |d| d.text))
}

fn open(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, slot: usize) {
    if slot >= KEYS.len() || ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let Some(mut view) = prepared(bp, ctx) else { return; };
    if scope(bp, f, ctx) != Some(view.scope) || view.draft.is_some() { return; }
    let Some(before) = view.current.clone() else { return; };
    view.draft = Some(Draft {
        slot, text: before.slots[slot].clone(), before,
        keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
        opened_frame: view.pass.frame, failed: false,
    });
    view.changed = false;
    write(ctx, view);
    bp.focus.current = Some(field_id(slot));
    bp.focus.pause_frame();
    ctx.request_repaint();
}

pub(super) fn append_rows(bp: &BigPicture, ctx: &egui::Context, rows: &mut Vec<Row>) {
    // Upstream host owns true text-field paint and input. Until that host
    // explicitly prepares this pass, do not expose fake generic buttons.
    if !host_prepared(bp, ctx) { return; }
    rows.push(Row::Info { label: t!("Quick Chat Options").into(), value: String::new() });
    let view = prepared(bp, ctx);
    if view.as_ref().is_none_or(|v| v.current.is_none()) {
        rows.push(Row::Info { label: t!("Quick chat options unavailable.").into(), value: String::new() });
    } else if view.as_ref().is_some_and(|v| v.changed) {
        rows.push(Row::Info { label: t!("Quick chat options changed. Reopen to edit.").into(), value: String::new() });
    }
    for (i, key) in KEYS.into_iter().enumerate() {
        // Actual text fields are registered/painted by the native host. The
        // dispatch label is public only; disabled/unavailable fields cannot edit.
        rows.push(action_row(key, "", &option_label(i), act(move |bp, f, ctx| open(bp, f, ctx, i))));
    }
}

pub(in crate::bigpicture) fn is_editing(bp: &BigPicture, ctx: &egui::Context) -> bool {
    prepared(bp, ctx).is_some_and(|v| v.draft.is_some())
}

fn restore(bp: &mut BigPicture, ctx: &egui::Context, slot: usize) {
    bp.focus.pause_frame();
    bp.focus.current = Some(field_id(slot));
    bp.preferred = Some(field_id(slot));
    ctx.request_repaint();
}

/// First Back consumer when editing. Do not let the same B reach the rail.
pub(in crate::bigpicture) fn consume_back(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    let Some(mut view) = read(ctx) else { return false; };
    let Some(draft) = view.draft.take() else { return false; };
    if prepared(bp, ctx).is_some() {
        write(ctx, view);
        restore(bp, ctx, draft.slot);
    } else {
        retire(ctx);
    }
    true
}

pub(in crate::bigpicture) fn keyboard_input(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> Option<osk::OskInput> {
    let view = prepared(bp, ctx)?;
    let draft = view.draft.as_ref()?;
    if scope(bp, f, ctx) != Some(view.scope) { retire(ctx); return None; }
    let nav = if view.pass.frame > draft.opened_frame && !ctx.will_discard() && ctx.current_pass_index() == 0 {
        osk::OskInput { dir: bp.focus.last_dir, confirm: bp.focus.take_press(),
            x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default() }
    } else { osk::OskInput::default() };
    bp.focus.pause_frame();
    Some(nav)
}

fn valid_phrase(text: &str) -> bool {
    text.len() <= MAX_BYTES && text.chars().count() <= MAX_CHARS
        && !text.chars().any(|ch| ch.is_control() || matches!(ch,
            '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn new_keyboard() -> Arc<Mutex<osk::OskState>> {
    Arc::new(Mutex::new(osk::OskState::local_draft()))
}

fn save_draft(view: &Visit, draft: &Draft) -> std::io::Result<()> {
    if !valid_phrase(&draft.text) || view.current.as_ref() != Some(&draft.before) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut after = draft.before.clone();
    after.slots[draft.slot] = draft.text.clone();
    prefs::save(view.scope.owner, &draft.before, &after)
}

/// Host calls with the exclusive OSK input, after row content paint and
/// before dispatching any underlying row/rail/chrome input. Never send text.
pub(in crate::bigpicture) fn draw_editor(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, nav: osk::OskInput) {
    let ctx = ui.ctx();
    let Some(mut view) = prepared(bp, ctx) else { return; };
    let Some(mut draft) = view.draft.take() else { return; };
    if !ui.is_enabled() || scope(bp, f, ctx) != Some(view.scope) {
        retire(ctx);
        return;
    }
    // Cancel beats simultaneous confirmation, even before the OSK paints.
    if nav.back || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        write(ctx, view);
        restore(bp, ctx, draft.slot);
        return;
    }

    let keyboard = draft.keyboard.clone();
    let mut state = keyboard.lock().unwrap_or_else(|e| e.into_inner());
    let screen = ctx.content_rect();
    let prior = draft.text.clone();
    state.configure_private_field_pinyin(true, i18n::language() == i18n::Lang::SimplifiedChinese);
    state.sync_target(field_id(draft.slot), &draft.text);
    let can_input = view.pass.frame > draft.opened_frame && !ctx.will_discard()
        && ctx.current_pass_index() == 0;
    // Local composition without external clipboard or chat assets.
    if can_input {
        osk::edit_template_search_physical(&mut state, &mut draft.text, ctx,
            i18n::language() == i18n::Lang::SimplifiedChinese);
    }
    let actions = osk::draw_overlay(&mut state, ui, &f.t, f.s, screen, f.now, t!("Save"), nav);
    if can_input && actions.iter().any(|a| matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape)) {
        drop(state);
        write(ctx, view);
        restore(bp, ctx, draft.slot);
        return;
    }
    let mut submit = false;
    if can_input {
        for action in actions {
            if matches!(action, osk::OverlayAction::Copy | osk::OverlayAction::Cut |
                osk::OverlayAction::Paste | osk::OverlayAction::Tab |
                osk::OverlayAction::BackTab | osk::OverlayAction::FunctionKey(_)) { continue; }
            let outcome = osk::apply_overlay_action(&mut state, &mut draft.text, action, None, false);
            if outcome.submitted { submit = true; break; }
        }
    } else {
        draft.text = prior.clone();
        // Render-only/discarded passes cannot leave a press or deferred
        // release armed for a later editable pass.
        state.discard_presses();
    }
    // Entire attempted edit is rejected rather than truncating a Unicode
    // sequence or accepting a prefix. Do not submit it in the same frame.
    if !valid_phrase(&draft.text) {
        draft.text = prior.clone();
        draft.failed = true;
        submit = false;
        drop(state);
        draft.keyboard = new_keyboard();
    } else {
        let h = (54.0*f.s).min(screen.height());
        let bottom = (screen.bottom()-osk::overlay_height(screen,f.s,&state)-8.0*f.s)
            .clamp(screen.top()+h,screen.bottom());
        let card = Rect::from_min_max(pos2(screen.left()+screen.width()*0.1,bottom-h),
            pos2(screen.right()-screen.width()*0.1,bottom));
        let painter = ui.painter().with_clip_rect(card.intersect(screen));
        painter.rect_filled(card, 3.0, Color32::from_rgb(45,48,56));
        osk::paint_single_line_field(&painter, card.shrink2(vec2(12.0*f.s,4.0*f.s)),
            &draft.text, &option_label(draft.slot), egui::FontId::proportional(16.0*f.s),
            &f.t, f.now, true, state.caret, state.selected_all);
        drop(state);
    }
    if submit {
        // Recheck the actual live owner and pass after the local edit. The
        // PREFS CAS also revalidates the private version witness and returns
        // success only after the real publication; no optimistic UI success.
        if scope(bp,f,ctx) != Some(view.scope) || ctx.will_discard() {
            retire(ctx);
            return;
        }
        match save_draft(&view, &draft) {
            Ok(()) => {
                view.current = prefs::snapshot(view.scope.owner);
                write(ctx, view);
                restore(bp, ctx, draft.slot);
                return;
            }
            Err(_) => { draft.failed = true; }
        }
    }
    if draft.failed && (submit || draft.text == prior) {
        // No phrase, raw error or account identifier in feedback or logs.
        f.actions.push(Action::Toast(t!("Quick chat option was not saved. Try again.").into()));
        draft.failed = false;
    }
    view.draft = Some(draft);
    write(ctx, view);
    ctx.request_repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_chat_keys_are_exact_unique_and_public() {
        for (i, key) in KEYS.into_iter().enumerate() {
            assert_eq!(slot(key), Some(i));
            assert!(is_field_key(key));
        }
        assert_eq!(slot("osk-quick-chat-0"), None);
        assert_eq!(slot("osk-quick-chat-9"), None);
        assert_eq!(slot("osk-quick-chat-01"), None);
    }

    #[test]
    fn quick_chat_entire_edit_validation_matches_prefs_without_truncation() {
        assert!(valid_phrase(""));
        assert!(valid_phrase("  "));
        assert!(valid_phrase("合成🙂 e\u{301} 👩\u{200d}💻"));
        assert!(valid_phrase(&"🙂".repeat(256)));
        assert!(!valid_phrase(&"🙂".repeat(257)));
        assert!(!valid_phrase(&"a".repeat(257)));
        for invalid in ["a\nb", "a\u{0085}", "a\u{2028}b", "a\u{202e}b", "a\u{2066}b"] {
            assert!(!valid_phrase(invalid));
        }
    }

    #[test]
    fn quick_chat_pass_continuity_does_not_revive_reopened_drafts() {
        let a = Pass { frame: 10, pass: 13 };
        assert!((Pass { frame: 10, pass: 14 }).follows(a));
        assert!(!(Pass { frame: 10, pass: 12 }).follows(a));
        assert!((Pass { frame: 11, pass: 15 }).follows(a));
        assert!(!(Pass { frame: 12, pass: 16 }).follows(a));
        assert!(!(Pass { frame: 9, pass: 12 }).follows(a));
        let base = Scope { owner: 7, epoch: 2, visit: 8, viewport: egui::ViewportId::ROOT };
        assert!(base != Scope { owner: 8, ..base });
        assert!(base != Scope { epoch: 3, ..base });
        assert!(base != Scope { visit: 9, ..base });
    }
}
