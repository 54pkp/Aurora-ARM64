//! Visit- and account-scoped quick-chat settings. Phrase text stays in the
//! private field and editor painters, never in labels or feedback.
use super::super::*;
use crate::bigpicture::{
    handoff, identity, osk,
    osk_prefs::quick_chat::{self as prefs, QuickSet},
};
use std::sync::{Arc, Mutex};
use ::ui::Theme;
#[cfg(any(test,target_os="linux"))]
use crate::bigpicture::osk_draft_text::DraftTextInput;
#[cfg(not(any(test,target_os="linux")))]
#[derive(Clone,Default)]
struct DraftTextInput;
#[cfg(not(any(test,target_os="linux")))]
impl DraftTextInput {
    fn take_native_ime(&mut self,_:&egui::Context,_:bool)->(String,bool){(String::new(),false)}
    fn composing(&self)->bool {false}
    // This build does not offer a native IME composition to the draft.
    fn pending_preedit_before_back(&self, _: &egui::Context) -> bool { false }
}

const KEYS: [&str; 8] = [
    "osk-quick-chat-1", "osk-quick-chat-2", "osk-quick-chat-3", "osk-quick-chat-4",
    "osk-quick-chat-5", "osk-quick-chat-6", "osk-quick-chat-7", "osk-quick-chat-8",
];
pub(in crate::bigpicture) const SWAP_KEY: &str = "osk-quick-chat-swap";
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

// Absence can mean a contended cache or a bounded readback retry, not a
// different preference revision. Scope continuity is checked separately.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DraftWitness {
    Pending,
    Current,
    Superseded,
}

fn draft_witness<T: Eq>(before: &T, observed: Option<&T>) -> DraftWitness {
    match observed {
        None => DraftWitness::Pending,
        Some(now) if now == before => DraftWitness::Current,
        Some(_) => DraftWitness::Superseded,
    }
}

#[derive(Clone)]
struct Draft {
    slot: usize,
    return_scroll: (f32, f32),
    before: QuickSet,
    text: String,
    keyboard: Arc<Mutex<osk::OskState>>,
    opened_frame: u64,
    preedit_back_frame: Option<u64>,
    native_ime: DraftTextInput,
    ime_offered: Option<u64>,
    pending_save: Option<PendingSave>,
    failed: bool,
    swap: Option<SwapEdit>,
}

#[derive(Clone)]
struct PendingSave { receipt:prefs::SaveReceipt, retry_at:std::time::Instant }
impl PendingSave {
    fn new(receipt:prefs::SaveReceipt)->Self {
        Self{receipt,retry_at:std::time::Instant::now()+std::time::Duration::from_millis(250)}
    }
}

fn retire_draft_ownership(ctx:&egui::Context,draft:&mut Draft) {
    let _=draft.native_ime.take_native_ime(ctx,false);
    draft.ime_offered=None;
    ctx.output_mut(|out|out.ime=None);
    if let Some(pending)=draft.pending_save.take() { prefs::abandon(&pending.receipt); }
}

// A deliberate Back may suspend one unsaved edit while the same private
// Settings visit stays live. Never park the keyboard, its composition,
// pointer/release proof, or a stale write authorization.
#[derive(Clone)]
struct ParkedDraft {
    slot: usize,
    before: QuickSet,
    text: String,
    swap: Option<SwapEdit>,
}

impl ParkedDraft {
    fn capture(draft: &Draft) -> Option<Self> {
        if draft.pending_save.is_some() || draft.native_ime.composing() { return None; }
        let swap = draft.swap.as_ref().map(|edit| SwapEdit {
            first: edit.first, second: edit.second, focus: edit.focus,
            ..SwapEdit::default()
        });
        let dirty = match &swap {
            Some(edit) => edit.first.is_some(),
            None => draft.text != draft.before.slots[draft.slot],
        };
        dirty.then(|| Self {
            slot: draft.slot, before: draft.before.clone(), text: draft.text.clone(), swap,
        })
    }

    fn matches(&self, slot: usize, swapping: bool, before: &QuickSet) -> bool {
        self.slot == slot && self.swap.is_some() == swapping && &self.before == before
    }
}

#[derive(Clone)]
struct Visit {
    scope: Scope,
    pass: Pass,
    current: Option<QuickSet>,
    visit_read: Option<prefs::VisitRead>,
    draft: Option<Draft>,
    parked: Option<ParkedDraft>,
    parked_cover: bool,
    changed: bool,
}

impl Visit {
    fn park_on_back(&mut self, draft: &Draft, force: bool) {
        if force {
            self.parked = None;
        } else if !self.changed && let Some(parked) = ParkedDraft::capture(draft) {
            self.parked = Some(parked);
        }
    }

    fn take_parked(&mut self, slot: usize, swapping: bool, before: &QuickSet) -> Option<ParkedDraft> {
        if self.current.as_ref() != Some(before) { return None; }
        self.parked.take_if(|d| d.matches(slot, swapping, before))
    }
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
    if let Some(mut draft)=read(ctx).and_then(|v|v.draft) { retire_draft_ownership(ctx,&mut draft); }
    let id = visit_id(ctx);
    let host = host_id(ctx);
    ctx.data_mut(|data| {
        data.remove::<Visit>(id);
        data.remove::<(Pass,u64)>(host);
    });
}

fn base_surface_live(bp: &BigPicture, ctx: &egui::Context) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game()
        && bp.page() == Page::Settings && bp.settings.section == KEYBOARD
        && bp.menu.is_none() && bp.quick_access.is_none() && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open()
        && !bp.is_lock_screen_active() && !bp.launch_dialog && !bp.launch_modal_owns_input()
        && !bp.guide_chord_sheet && bp.shortcut_picker.is_none()
        && !bp.osk_open() && handoff::focused(ctx)
}

pub(super) fn surface_live(bp: &BigPicture, ctx: &egui::Context) -> bool {
    base_surface_live(bp,ctx) && !settings_dropdown_visible(bp)
}

fn parked_preview_cover(bp: &BigPicture, ctx: &egui::Context) -> bool {
    base_surface_live(bp,ctx)
        && matches!(super::dropdowns::visible_settings_dropdown(bp),
            Some(super::dropdowns::VisibleSettingsDropdown::KeyboardPreview))
        && !bp.settings.listed_dropdown.is_open()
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
    if !demo && !exiting && parked_preview_cover(bp,ctx) {
        let pass = Pass::read(ctx);
        let scope = identity::viewer(state).filter(|_| state.launch_epoch != 0).map(|owner| Scope {
            owner,epoch:state.launch_epoch,visit:bp.page_focus_epoch,viewport:ctx.viewport_id()
        });
        let previous = read(ctx);
        if let Some(scope) = scope
            && let Some(previous) = previous.filter(|v| v.scope == scope && pass.follows(v.pass)
                && v.draft.is_none() && v.parked.is_some() && !v.changed) {
            let mut parked = refresh_visit(scope,pass,prefs::snapshot(scope.owner),Some(previous));
            parked.parked_cover=true;
            // Preserve only a committed, suspended text/slot witness. Neither
            // editor/keyboard nor host input, focus or write permission lives
            // under this separate theme preview.
            let host = host_id(ctx);
            ctx.data_mut(|d| d.remove::<(Pass,u64)>(host));
            if parked.parked.is_some() { write(ctx,parked); } else { retire(ctx); }
        } else { retire(ctx); }
        return;
    }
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
        if let Some(mut draft)=read(ctx).and_then(|v|v.draft) { retire_draft_ownership(ctx,&mut draft); }
        ctx.data_mut(|data| data.remove::<Visit>(id));
        if identity::viewer(state).is_none() { let _ = prefs::snapshot(0); }
        return;
    };
    let mut previous = read(ctx);
    if previous.as_ref().is_some_and(|v| v.scope == scope && v.pass == pass) { return; }
    if previous.as_ref().is_some_and(|v|v.scope!=scope || !pass.follows(v.pass)) {
        if let Some(mut draft)=previous.take().and_then(|v|v.draft) { retire_draft_ownership(ctx,&mut draft); }
        previous=None;
    }
    if let Some(prior)=previous.as_mut().filter(|v|v.parked_cover)
        && let Some(parked)=prior.parked.as_ref() {
        if !prefs::refresh_parked_after_cover(scope.owner,&parked.before) {
            let mut waiting=refresh_visit(scope,pass,None,previous);
            waiting.parked_cover=true;
            write(ctx,waiting);
            ctx.request_repaint_after(std::time::Duration::from_millis(240));
            return;
        }
    }
    let ticket = previous.as_ref().and_then(|v| v.visit_read.clone()).unwrap_or_default();
    let mut next = refresh_visit(scope, pass, prefs::visit_snapshot(scope.owner, &ticket), previous);
    next.visit_read = Some(ticket);
    schedule_pending_readback(ctx, &next);
    write(ctx,next);
}

fn refresh_visit(scope: Scope, pass: Pass, current: Option<QuickSet>, previous: Option<Visit>) -> Visit {
    let (draft, parked, changed, visit_read) = previous.filter(|v| v.scope == scope && pass.follows(v.pass))
        .map_or((None, None, false, None), |v| {
            // A durable readback may arrive before its single receipt is
            // consumed by this visit. Don't call it external conflict until
            // the exact receipt itself resolves.
            let changed = v.draft.as_ref().is_some_and(|d| v.changed || (d.pending_save.is_none() &&
                draft_witness(&d.before, current.as_ref()) == DraftWitness::Superseded));
            // A failed explicit CAS can be followed by a successful read of a
            // different revision. Keep the user's local edit visible for this
            // live visit; never update its before-image or reauthorize Save.
            let parked = v.parked.filter(|d|
                draft_witness(&d.before, current.as_ref()) != DraftWitness::Superseded);
            (v.draft, parked, changed, v.visit_read)
        });
    Visit { scope, pass, current, visit_read, draft, parked, parked_cover:false, changed }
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

fn swap_id() -> Id {
    Id::unique(("bp-set-row", KEYBOARD, SWAP_KEY))
}

fn option_label(slot: usize) -> String {
    t!("Option {n}", n = slot+1)
}

/// Readback for the visible Settings field. The editor alone paints the
/// pending draft, even if a readback is unavailable or a write failed. Never
/// use this value as a row label, accessible name, QA field, narration or log.
pub(in crate::bigpicture) fn field_value(bp: &BigPicture, ctx: &egui::Context, key: &str) -> Option<String> {
    let slot = slot(key)?;
    let view = prepared(bp, ctx)?;
    Some(view.current.as_ref()?.slots[slot].clone())
}

/// Presentation lease only: no numbered text, draft or account label reaches the UI.
pub(in crate::bigpicture) fn swap_read_scope(bp: &BigPicture, f: &Frame, ctx: &egui::Context) -> Option<Id> {
    let view = prepared(bp, ctx)?;
    let current = confirmed_swap_scope(view.scope, scope(bp, f, ctx), view.current.is_some(), view.draft.is_some())?;
    Some(swap_id().with((current.owner, current.epoch, current.visit, current.viewport)))
}

fn confirmed_swap_scope<S: Eq>(shown: S, live: Option<S>, has_readback: bool, editing: bool) -> Option<S> {
    (has_readback && !editing && live.as_ref() == Some(&shown)).then_some(shown)
}

fn open(bp: &mut BigPicture, f: &mut Frame, ctx: &egui::Context, slot: usize, swapping: bool) {
    if slot >= KEYS.len() || ctx.will_discard() || ctx.current_pass_index() != 0 { return; }
    let Some(mut view) = prepared(bp, ctx) else { return; };
    if scope(bp, f, ctx) != Some(view.scope) || view.draft.is_some() { return; }
    let Some(before) = view.current.clone() else {
        // Swap has one public inline reason. A stale invocation must not
        // turn a missing readback into a second notification.
        if !swapping { f.actions.push(Action::Toast(t!("Quick chat options unavailable.").into())); }
        return;
    };
    let return_scroll = {
        let rows = bp.scroller("rows");
        (rows.pos, rows.target)
    };
    let parked = view.take_parked(slot, swapping, &before);
    let (text, swap) = parked.map_or_else(
        || (before.slots[slot].clone(), swapping.then(SwapEdit::default)),
        |parked| (parked.text, parked.swap),
    );
    view.draft = Some(Draft {
        slot, return_scroll, text, before,
        keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
        opened_frame: view.pass.frame, preedit_back_frame: None, native_ime: Default::default(), ime_offered: None, pending_save: None, failed: false, swap,
    });
    view.changed = false;
    write(ctx, view);
    bp.focus.current = Some(if swapping { swap_id() } else { field_id(slot) });
    bp.focus.pause_frame();
    ctx.request_repaint();
}

pub(super) fn append_rows(bp: &BigPicture, ctx: &egui::Context, rows: &mut Vec<Row>) {
    // Upstream host owns true text-field paint and input. Until that host
    // explicitly prepares this pass, do not expose fake generic buttons.
    if !host_prepared(bp, ctx) { return; }
    rows.push(Row::Info { label: t!("Quick Chat Options").into(), value: String::new() });
    let view = prepared(bp, ctx);
    for (i, key) in KEYS.into_iter().enumerate() {
        // Actual text fields are registered/painted by the native host. The
        // dispatch label is public only; disabled/unavailable fields cannot edit.
        rows.push(action_row(key, "", &option_label(i), act(move |bp, f, ctx| open(bp, f, ctx, i, false))));
    }
    // The official inputs are fixed numbered slots. This local helper
    // edits two of them atomically; it neither renumbers nor sends.
    rows.push(action_row(SWAP_KEY, "", t!("Swap Quick Chat Options"),
        act(|bp, f, ctx| open(bp, f, ctx, 0, true))));
    // A transient read or a changed before-image must not move the actual
    // numbered fields underneath the remembered origin/scroll position.
    if view.as_ref().is_none_or(|v| v.current.is_none()) {
        rows.push(Row::Info { label: t!("Quick chat options unavailable.").into(), value: String::new() });
    } else if view.as_ref().is_some_and(|v| v.changed) {
        rows.push(Row::Info { label: t!("Quick chat options changed. Reopen to edit.").into(), value: String::new() });
    }
}

pub(in crate::bigpicture) fn is_editing(bp: &BigPicture, ctx: &egui::Context) -> bool {
    prepared(bp, ctx).is_some_and(|v| v.draft.is_some())
}

fn restore_rows(scroll: &mut crate::bigpicture::focus::Scroller, origin: (f32, f32)) {
    // The source is the actual same-visit settings scroller. The ordinary
    // Settings body clamps and reveals it against current layout on return.
    if origin.0.is_finite() && origin.1.is_finite() && origin.0 >= 0.0 && origin.1 >= 0.0 {
        (scroll.pos, scroll.target) = origin;
    }
}

fn restore(bp: &mut BigPicture, ctx: &egui::Context, draft: &Draft) {
    restore_rows(bp.scroller("rows"), draft.return_scroll);
    let id = if draft.swap.is_some() { swap_id() } else { field_id(draft.slot) };
    bp.focus.pause_frame();
    bp.focus.retire_drawer_pointer_for_repaint();
    bp.focus.current = Some(id);
    bp.preferred = Some(id);
    bp.settings.last_focus = Some(id);
    bp.settings.last_row_index = None;
    bp.settings.rows_paused = None;
    bp.settings.pending_step = None;
    ctx.request_repaint();
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BackDisposition { AlreadyConsumed, ClearPreedit, Close }

fn back_disposition(frame: u64, previous: Option<u64>, composing: bool, force: bool) -> BackDisposition {
    if force { BackDisposition::Close }
    else if previous == Some(frame) { BackDisposition::AlreadyConsumed }
    else if composing { BackDisposition::ClearPreedit }
    else { BackDisposition::Close }
}

/// The first B/Escape cancels an uncommitted spelling. Another independent
/// Back returns to the numbered fields, parking unsaved work only for this
/// same live visit. Neither branch saves or lets the edge reach the rail.
pub(in crate::bigpicture) fn consume_back(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    consume_draft_back(bp, ctx, false)
}

/// Forced exits never suspend a draft, even during composition.
pub(in crate::bigpicture) fn cancel_editor(bp: &mut BigPicture, ctx: &egui::Context) -> bool {
    consume_draft_back(bp, ctx, true)
}

pub(in crate::bigpicture) fn preedit_back_this_frame(bp: &BigPicture, ctx: &egui::Context) -> bool {
    prepared(bp, ctx).and_then(|v| v.draft)
        .is_some_and(|d| d.preedit_back_frame == Some(ctx.cumulative_frame_nr()))
}

fn native_ime_offer_current(draft: &Draft, frame: u64) -> bool {
    frame > draft.opened_frame
        && draft.ime_offered.is_some_and(|at| at == frame || at.checked_add(1) == Some(frame))
}

fn consume_draft_back(bp: &mut BigPicture, ctx: &egui::Context, force: bool) -> bool {
    let Some(mut view) = read(ctx) else { return false; };
    let Some(mut draft) = view.draft.take() else { return false; };
    if prepared(bp, ctx).is_none() {
        retire(ctx);
        return true;
    }
    let frame = ctx.cumulative_frame_nr();
    let keyboard = draft.keyboard.clone();
    let mut state = keyboard.lock().unwrap_or_else(|e| e.into_inner());
    // The root receives B before the editor processes this platform batch.
    // A first preedit may already belong to the last painted native offer.
    let pending_preedit = !force && draft.pending_save.is_none()
        && native_ime_offer_current(&draft, frame)
        && draft.native_ime.pending_preedit_before_back(ctx);
    let composing = state.composing() || draft.native_ime.composing() || pending_preedit;
    match back_disposition(frame, draft.preedit_back_frame, composing, force) {
        BackDisposition::AlreadyConsumed => {
            // ROOT and the editor can see the same Escape/re-pass.
            drop(state);
            view.draft = Some(draft);
            write(ctx, view);
        }
        BackDisposition::ClearPreedit => {
            let _=draft.native_ime.take_native_ime(ctx,false);
            draft.ime_offered=None;
            state.retire_for_physical_text();
            state.discard_presses();
            state.reserve_physical_draft_frame(ctx);
            drop(state);
            draft.preedit_back_frame = Some(frame);
            view.draft = Some(draft);
            write(ctx, view);
            bp.focus.pause_frame();
            ctx.request_repaint();
        }
        BackDisposition::Close => {
            drop(state);
            let uncertain=draft.pending_save.is_some();
            retire_draft_ownership(ctx,&mut draft);
            view.park_on_back(&draft, force || uncertain);
            view.changed = false;
            write(ctx, view);
            restore(bp, ctx, &draft);
        }
    }
    true
}

pub(in crate::bigpicture) fn keyboard_input(bp: &mut BigPicture, f: &Frame, ctx: &egui::Context) -> Option<osk::OskInput> {
    let view = prepared(bp, ctx)?;
    let draft = view.draft.as_ref()?;
    if scope(bp, f, ctx) != Some(view.scope) { retire(ctx); return None; }
    let nav = if view.pass.frame > draft.opened_frame && draft.preedit_back_frame != Some(view.pass.frame)
        && !ctx.will_discard() && ctx.current_pass_index() == 0 {
        osk::OskInput { dir: bp.focus.last_dir, confirm: bp.focus.take_press(),
            x: f.x, y: f.y, lt: f.lt, rt: f.rt, lb: f.lb, rb: f.rb, ..Default::default() }
    } else { osk::OskInput::default() };
    bp.focus.pause_frame();
    Some(nav)
}

fn edit_physical_draft(
    state: &mut osk::OskState, text: &mut String, ctx: &egui::Context, chinese_ui: bool,
) -> bool {
    // Validate the original literal, not the sanitized single-line text. A
    // rejected frame must not change selection, spelling, caret or hit Save.
    let rejected = ctx.input(|i| {
        // Raw controls are never repairable. For literal-only input, also
        // enforce the combined size before replacing the selection. A real
        // editing shortcut (e.g. Ctrl+A then Paste in the same packet) can
        // alter the available room; its ordinary final-size guard still runs.
        let mut chars = if state.selected_all { 0 } else { text.chars().count() };
        let mut bytes = if state.selected_all { 0 } else { text.len() };
        let mut simple = true;
        let mut literal = false;
        for event in &i.events {
            match event {
                egui::Event::Text(s) | egui::Event::Paste(s) => {
                    if !valid_phrase(s) { return true; }
                    literal = true;
                    chars = chars.saturating_add(s.chars().count());
                    bytes = bytes.saturating_add(s.len());
                }
                egui::Event::Cut | egui::Event::Key { pressed: true, .. } => simple = false,
                _ => {}
            }
        }
        literal && simple && (chars > MAX_CHARS || bytes > MAX_BYTES)
    });
    if rejected {
        ctx.input_mut(|i| i.events.retain(|e| !matches!(e,
            egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Copy | egui::Event::Cut
            | egui::Event::Key { pressed:true, .. })));
        state.reserve_physical_draft_frame(ctx);
        return true;
    }
    // The shared editor drains accepted events. Count only that receipt:
    // a Pinyin correction can change candidates without changing text.
    let events = ctx.input(|input| input.events.len());
    osk::edit_template_search_physical(state, text, ctx, chinese_ui);
    if ctx.input(|input| input.events.len()) < events {
        // Preserve the existing OSK Cancel path but retire competing Save
        // and other soft presses before they can compose or publish.
        state.reserve_physical_draft_frame(ctx);
    }
    false
}

// Native commits are already literal. Do not feed them to the local
// Pinyin parser. An invalid commit must leave the exact caret/selection,
// text and local spelling intact.
fn native_literal(state:&mut osk::OskState,text:&mut String,commit:&str)->bool {
    if commit.is_empty() { return true; }
    let used_chars=if state.selected_all {0} else {text.chars().count()};
    let used_bytes=if state.selected_all {0} else {text.len()};
    if !valid_phrase(commit) || used_chars+commit.chars().count()>MAX_CHARS
        || used_bytes+commit.len()>MAX_BYTES { return false; }
    if !osk::insert_text_at_caret(state,text,commit,None,false) { return false; }
    state.retire_for_physical_text();
    true
}

fn apply_draft_actions(
    state: &mut osk::OskState, text: &mut String, ctx: &egui::Context,
    actions: Vec<osk::OverlayAction>,
) -> bool {
    use osk::OverlayAction as A;
    // Inspect the entire batch, not just the prefix before Submit. A clear,
    // candidate insertion, caret movement, no-op Delete or forbidden
    // clipboard action is an independent intent, never a Save receipt.
    let mut competing = state.physical_draft_frame(ctx);
    let mut submits = 0usize;
    for action in actions {
        match action {
            A::Submit => { submits += 1; }
            A::Hide | A::Escape => { return false; }
            A::Copy | A::Cut | A::Paste | A::Tab | A::BackTab | A::FunctionKey(_) => {
                competing = true;
            }
            _ => {
                competing = true;
                let _ = osk::apply_overlay_action(state, text, action, None, false);
            }
        }
    }
    submits == 1 && !competing && !state.composing()
        && osk::apply_overlay_action(state, text, A::Submit, None, false).submitted
}

fn valid_phrase(text: &str) -> bool {
    text.len() <= MAX_BYTES && text.chars().count() <= MAX_CHARS
        && !text.chars().any(|ch| ch.is_control() || matches!(ch,
            '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

/// Reject the whole edit, but keep the exact local caret, selection and OSK
/// navigation state. Replacing OskState here reopens at the wrong end of a
/// long multilingual phrase and loses the control the user just touched.
fn reject_invalid_edit(
    state: &mut osk::OskState, text: &mut String, prior: &str, cursor: (usize, bool),
) -> bool {
    if valid_phrase(text) { return false; }
    prior.clone_into(text);
    // Cancel candidate/confirmation state and any pending pointer release.
    // A rejected edit must never become the next frame's Save or Emoji Recent.
    state.retire_for_physical_text();
    state.clear_emoji_recent();
    (state.caret, state.selected_all) = cursor;
    true
}

fn save_draft(view: &Visit, draft: &Draft) -> std::io::Result<prefs::SaveOutcome> {
    if draft.pending_save.is_some() || draft.native_ime.composing() { return Err(std::io::ErrorKind::WouldBlock.into()); }
    if !valid_phrase(&draft.text) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // Preserve the local draft during a transient miss, but never publish it
    // without a fresh matching version. prefs::save still does the disk CAS.
    if view.changed || draft_witness(&draft.before, view.current.as_ref()) != DraftWitness::Current {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    let mut after = draft.before.clone();
    after.slots[draft.slot] = draft.text.clone();
    prefs::save(view.scope.owner, &draft.before, &after)
}

/// Fit only in the free band next to the current keyboard. Never clamp a
/// desired card into the occupied candidate/Save strip at large scale.
fn draft_card_rect(screen: Rect, keyboard: Rect, dock_top: bool, scale: f32) -> Option<Rect> {
    if !screen.is_finite() || !screen.is_positive() || !keyboard.is_finite()
        || !scale.is_finite() || scale <= 0.0 { return None; }
    let keyboard = keyboard.intersect(screen);
    let free = if dock_top {
        Rect::from_min_max(pos2(screen.left(), keyboard.bottom()), screen.max)
    } else {
        Rect::from_min_max(screen.min, pos2(screen.right(), keyboard.top()))
    };
    if !free.is_positive() { return None; }
    let gap = (8.0 * scale).min(free.height() * 0.12);
    let h = (54.0 * scale).min(free.height() - gap);
    if h < 16.0 || screen.width() < 48.0 { return None; }
    let x = screen.left() + screen.width() * 0.1;
    let (y,end) = if dock_top {
        let y = free.top()+gap;
        (y, (y+h).min(free.bottom()))
    } else {
        let end = free.bottom()-gap;
        ((end-h).max(free.top()),end)
    };
    let card = Rect::from_min_max(pos2(x,y), pos2(screen.right()-screen.width()*0.1,end));
    (free.contains_rect(card) && !card.intersect(keyboard).is_positive()).then_some(card)
}

/// Only the live editor has left the page. The Settings body is clipped
/// before its footer; passing that clip to a bottom-docked keyboard can
/// cut off live keys, or hide a top-docked editor's small preview band.
fn draft_surface(ui: &Ui, screen: Rect) -> Ui {
    let ctx = ui.ctx();
    let id = Id::unique(("w52-quick-chat-draft-surface", ctx.viewport_id()));
    let mut surface = egui::Ui::new(ctx.clone(), id, egui::UiBuilder::new()
        .max_rect(screen).layer_id(egui::LayerId::new(egui::Order::Foreground, id)));
    surface.set_clip_rect(screen);
    surface
}

#[derive(Clone, Copy)]
struct DraftCardContent {
    label: Rect,
    field: Rect,
    stacked: bool,
}

fn draft_card_content(card: Rect, scale: f32, label_width: f32) -> Option<DraftCardContent> {
    let inset = card.shrink2(vec2((12.0 * scale).min(card.width() * 0.08),
        (4.0 * scale).min(card.height() * 0.1)));
    if inset.width() < 8.0 || inset.height() < 4.0 { return None; }
    let stacked = inset.height() >= 39.0 * scale;
    let (label, field) = if stacked {
        let field_top = inset.top() + 17.0 * scale;
        (Rect::from_min_max(inset.min, pos2(inset.right(), field_top)),
         Rect::from_min_max(pos2(inset.left(), field_top), inset.max))
    } else {
        // A two-line stack cannot fit when compacted by zoom or a candidate
        // bar. Keep the public option label beside the private edit value,
        // as in the Settings rows, instead of making its identity vanish.
        let gap = (6.0 * scale).min(inset.width() * 0.08);
        let width = (label_width + 2.0).min((inset.width() - gap) * 0.38);
        let label_right = inset.left() + width;
        (Rect::from_min_max(inset.min, pos2(label_right, inset.bottom())),
         Rect::from_min_max(pos2(label_right + gap, inset.top()), inset.max))
    };
    (label.is_positive() && field.width() >= 4.0 && field.height() >= 4.0
        && inset.contains_rect(label) && inset.contains_rect(field)
        && !label.intersect(field).is_positive())
        .then_some(DraftCardContent { label, field, stacked })
}

fn paint_draft_card(painter: &egui::Painter, theme: &Theme, now: f64, scale: f32,
    card: Rect, label: &str, text: &str, caret: usize, selected_all: bool,
) -> Option<DraftCardContent> {
    let painter = painter.with_clip_rect(card);
    let label_px = (13.0 * scale).min(card.height() * 0.55);
    let label_width = painter.layout_no_wrap(label.to_owned(),
        egui::FontId::proportional(label_px), theme.text_faint).size().x;
    let layout = draft_card_content(card, scale, label_width)?;
    painter.rect_filled(card, 3.0, Color32::from_rgb(45,48,56));
    let label_px = label_px * (layout.label.width() / label_width.max(1.0)).min(1.0);
    let (anchor, align) = if layout.stacked {
        (layout.label.left_top(), Align2::LEFT_TOP)
    } else {
        (layout.label.left_center(), Align2::LEFT_CENTER)
    };
    painter.with_clip_rect(layout.label).text(anchor, align, label,
        egui::FontId::proportional(label_px), theme.text_faint);
    let font_px = (16.0 * scale).min(layout.field.height() * if layout.stacked { 0.85 } else { 0.72 });
    // The shared renderer keeps scalar caret offsets visible and expands its
    // ink clip slightly for the caret. The owner's hard clip still applies.
    osk::paint_single_line_field(&painter.with_clip_rect(layout.field), layout.field, text, "",
        egui::FontId::proportional(font_px), theme, now, true, caret, selected_all);
    // The shared painter changes the caret ink every half second, but it
    // doesn't drive frames itself. Wake only for the next visible phase.
    if !paint::is_reduced_motion_ctx(painter.ctx()) && now.is_finite() && now >= 0.0 {
        let delay = (0.5 - now.rem_euclid(0.5)).max(0.001);
        painter.ctx().request_repaint_after(std::time::Duration::from_secs_f64(delay));
    }
    Some(layout)
}

fn visible_save_request(submit: bool, preview: Option<DraftCardContent>) -> bool {
    // A key can still be visible on an extremely compact candidate panel
    // when its owner's draft isn't. Never commit an unseen edit.
    submit && preview.is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SwapContact {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy)]
struct SwapPress {
    contact: SwapContact,
    target: usize,
    projected: bool,
}

/// Native touch may also emit a primary mouse edge. Treat the native
/// contact as authoritative; identical projections are not a second click.
fn swap_pointer_target(
    press: &mut Option<SwapPress>, events: &[egui::Event], mouse_down: bool,
    hit: impl Fn(egui::Pos2) -> Option<usize>,
) -> Option<usize> {
    use egui::{Event, PointerButton, TouchPhase};

    // Commit a retained press only at the end of an unambiguous batch.
    let mut held = press.take();
    let touch = held.is_some_and(|p| !matches!(p.contact, SwapContact::Mouse))
        || events.iter().any(|e| matches!(e, Event::Touch { .. }));
    let prior = held;
    if touch && prior.is_some_and(|p| p.contact == SwapContact::Mouse) { return None; }

    let mut start = None;
    let mut end = None;
    let mut projected_start = None;
    let mut projected_end = None;
    let mut gone = false;
    let mut result = None;
    for event in events {
        let (contact, phase, pos) = match *event {
            Event::WindowFocused(false) => return None,
            Event::PointerGone => {
                if !touch && end.is_none() { return None; }
                gone = true;
                continue;
            }
            Event::PointerButton { button: PointerButton::Primary, pos, pressed, .. } if touch => {
                if pressed {
                    if projected_end.is_some() || projected_start.replace(pos).is_some() { return None; }
                } else if projected_end.replace(pos).is_some() { return None; }
                continue;
            }
            Event::PointerButton { button: PointerButton::Primary, pos, pressed, .. } =>
                (SwapContact::Mouse, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos),
            Event::PointerMoved(pos) if !touch => (SwapContact::Mouse, TouchPhase::Move, pos),
            Event::Touch { device_id, id, phase, pos, .. } => (SwapContact::Touch(device_id, id), phase, pos),
            _ => continue,
        };
        match phase {
            TouchPhase::Start if held.is_none() && start.is_none() && end.is_none() && !gone => {
                start = Some(pos);
                held = Some(SwapPress { contact, target: hit(pos)?, projected: false });
            }
            TouchPhase::Move if !touch && held.is_none() => {}
            TouchPhase::Move if held.is_some_and(|p| p.contact == contact && hit(pos) == Some(p.target)) => {}
            TouchPhase::End if end.is_none() && held.is_some_and(|p| p.contact == contact) => {
                end = Some(pos);
                result = held.take().map(|p| p.target).filter(|&target| hit(pos) == Some(target));
            }
            _ => return None, // Mixed contact, cancellation or an edge outside the owned gesture.
        }
    }

    if touch {
        let projected = prior.map_or(projected_start.is_some(), |p| p.projected);
        if (projected_start.is_some() && projected_start != start)
            || (projected_end.is_some() && projected_end != end)
            || (end.is_some() && (projected != projected_end.is_some() || mouse_down))
            || (end.is_none() && (gone || (held.is_some() && projected != mouse_down)))
        {
            return None;
        }
        if let Some(p) = &mut held { p.projected = projected; }
    } else if held.is_some() && (!mouse_down || gone) {
        return None;
    }
    *press = held;
    result
}

// Identity is the fixed slot ordinal, never its possibly duplicate, empty
// or long Unicode text. Keep the original owner/version witness.
#[derive(Clone, Default)]
struct SwapEdit {
    first: Option<usize>,
    second: Option<usize>,
    focus: usize,
    painted: Option<(u64, [Rect; 10], i18n::Lang)>,
    press: Option<SwapPress>,
}

impl SwapEdit {
    fn choose(&mut self, slot: usize) {
        if slot >= KEYS.len() { return; }
        if self.first == Some(slot) {
            self.first = None;
            self.second = None;
        } else if self.first.is_none() {
            self.first = Some(slot);
        } else if self.second == Some(slot) {
            self.second = None;
        } else {
            self.second = Some(slot);
        }
    }

    fn pair(&self) -> Option<(usize, usize)> {
        let (a,b) = (self.first?,self.second?);
        (a < KEYS.len() && b < KEYS.len() && a != b).then_some((a,b))
    }

    fn desired(&self, before: &QuickSet) -> Option<QuickSet> {
        let (a,b) = self.pair()?;
        let mut after = before.clone();
        after.slots.swap(a,b);
        after.slots.iter().all(|text| valid_phrase(text)).then_some(after)
    }

    fn input(&mut self, frame: u64, cells: [Rect;10], language: i18n::Lang,
        admitted: bool, save_enabled: bool, nav: osk::OskInput,
        events: &[egui::Event], mouse_down: bool) -> Option<usize> {
        use crate::bigpicture::focus::Dir;
        use egui::{Event, PointerButton};

        let stable = self.painted.as_ref().is_some_and(|(old, rects, lang)|
            old.checked_add(1) == Some(frame) && *rects == cells && *lang == language);
        self.painted = Some((frame, cells, language));
        if !admitted || !stable || events.iter().any(|e| matches!(e, Event::WindowFocused(false))) {
            self.press = None;
            return None;
        }
        let visible = |i: usize| cells.get(i).is_some_and(|r| r.is_finite() && r.is_positive());
        let enabled = |i| visible(i) && (i != 8 || save_enabled);
        let hit = |pos: egui::Pos2| (0..cells.len()).find(|&i| enabled(i) && cells[i].contains(pos));

        if nav.toggle || nav.x || nav.y || nav.lt || nav.rt || nav.lb || nav.rb || nav.l3 {
            self.press = None;
            return None;
        }
        if nav.dir.is_some() || nav.confirm {
            let old_press = self.press.take().is_some();
            let pointer_edges = events.iter().any(|e| matches!(e,
                Event::PointerButton { button: PointerButton::Primary, .. } | Event::Touch { .. }));
            if pointer_edges || mouse_down || old_press { return None; }
            if let Some(dir) = nav.dir {
                let i = self.focus;
                let next = match dir {
                    Dir::Left if i % 2 == 1 => i - 1,
                    Dir::Right if i % 2 == 0 => i + 1,
                    Dir::Up if i >= 2 => i - 2,
                    Dir::Down if i < 8 => i + 2,
                    _ => i,
                };
                if visible(next) { self.focus = next; }
                return None;
            }
            return (nav.confirm && enabled(self.focus)).then_some(self.focus);
        }
        if self.press.is_some_and(|p| !enabled(p.target)) { self.press = None; }
        let target = swap_pointer_target(&mut self.press, events, mouse_down, hit)?;
        self.focus = target;
        Some(target)
    }
}

fn save_swap(view: &Visit,draft: &Draft,edit: &SwapEdit) -> std::io::Result<prefs::SaveOutcome> {
    if draft.pending_save.is_some() { return Err(std::io::ErrorKind::WouldBlock.into()); }
    if view.changed || draft_witness(&draft.before,view.current.as_ref()) != DraftWitness::Current {
        return Err(std::io::ErrorKind::WouldBlock.into());
    }
    let after=edit.desired(&draft.before).ok_or(std::io::ErrorKind::InvalidInput)?;
    prefs::save(view.scope.owner,&draft.before,&after)
}

fn swap_rects(screen: Rect,s: f32) -> Option<(Rect,[Rect;10])> {
    if !screen.is_finite() || !screen.is_positive() || !s.is_finite() || s<=0.0 {return None;}
    let edge=(12.0*s).min(screen.height()*0.035);
    let panel=screen.shrink2(vec2((screen.width()*0.09).min(64.0*s),edge));
    let header=(32.0*s).min(panel.height()*0.12);
    let gap=(6.0*s).min(panel.height()*0.018);
    let h=(panel.height()-header-gap*6.0)/5.0;
    let w=(panel.width()-gap)/2.0;
    if h<paint::MIN_HIT_TARGET_PX || w<paint::MIN_HIT_TARGET_PX || !panel.is_positive() {return None;}
    let cells=std::array::from_fn(|i|Rect::from_min_size(
        pos2(panel.left()+(i%2) as f32*(w+gap),panel.top()+header+gap+(i/2) as f32*(h+gap)),vec2(w,h)));
    cells.iter().all(|r|panel.contains_rect(*r)).then_some((panel,cells))
}

fn schedule_pending_readback(ctx: &egui::Context, view: &Visit) {
    // The prefs worker publishes a snapshot but cannot wake the UI itself.
    // Poll only while a matching readback is still useful, never at frame rate.
    if view.current.is_none() && !view.changed {
        ctx.request_repaint_after(std::time::Duration::from_millis(240));
    }
}

// Read the ordered raw events without copying private editor input. The
// surface geometry is in root screen coordinates, just like these edges.
fn swap_input(ctx: &egui::Context, edit: &mut SwapEdit, frame: u64, cells: [Rect;10],
    admitted: bool, save_enabled: bool, nav: osk::OskInput) -> Option<usize> {
    let language = i18n::language();
    ctx.input(|i| edit.input(frame, cells, language,
        admitted && i.raw.focused && i.viewport().focused != Some(false)
            && i.viewport().minimized != Some(true),
        save_enabled, nav, &i.raw.events, i.pointer.primary_down()))
}

fn swap_native_ime_draining(ctx: &egui::Context, ime: &mut DraftTextInput, draining: bool) -> bool {
    // Swap never owns native text, but a just-retired editor can still
    // deliver its terminal packet after Swap has admitted fresh input.
    // Drain it without letting a simultaneous confirmation or other local
    // input act on the reorder surface. Back has already been handled.
    let has_ime = ctx.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::Ime(_))));
    if has_ime && ctx.current_pass_index() == 0 && !ctx.will_discard() {
        let (_, ime_blocked) = ime.take_native_ime(ctx, false);
        draining || ime_blocked
    } else {
        draining
    }
}

fn draw_swap_editor(bp:&mut BigPicture,ui:&Ui,f:&mut Frame,mut view:Visit,
    mut draft:Draft,nav:osk::OskInput,draining:bool) {
    let ctx=ui.ctx();
    let screen=ctx.content_rect();
    let mut edit=draft.swap.take().expect("local swap selection");
    let draining = swap_native_ime_draining(ctx, &mut draft.native_ime, draining);
    let (mut submit,mut cancel)=(false,false);
    if let Some((panel,cells))=swap_rects(screen,f.s) {
        let surface=draft_surface(ui,screen);
        let p=surface.painter();
        p.rect_filled(screen,0.0,Color32::from_rgb(19,24,30));
        let header=if view.changed {t!("Quick chat options changed. Reopen to edit.")}
            else if view.current.is_none() {t!("Quick chat options unavailable.")}
            else {t!("Swap Quick Chat Options")};
        let font=egui::FontId::proportional(18.0*f.s);
        let width=p.layout_no_wrap(header.to_owned(),font.clone(),f.t.text).size().x;
        p.text(panel.left_top(),Align2::LEFT_TOP,header,
            egui::FontId::proportional(font.size*(panel.width()/width.max(1.0)).min(1.0)),f.t.text);
        if ctx.current_pass_index()==0 && !ctx.will_discard() {
            let can_save=edit.pair().is_some()&&!view.changed&&view.current.is_some();
            if let Some(target)=swap_input(ctx, &mut edit, view.pass.frame, cells,
                !draining && view.pass.frame>draft.opened_frame,can_save,nav) {
                match target {
                    0..=7=>edit.choose(target),
                    8 if edit.pair().is_some() && !view.changed && view.current.is_some()=>submit=true,
                    9=>cancel=true,
                    _=>{}
                }
            }
        } else {edit.press=None;}
        for (i,rect) in cells.into_iter().enumerate() {
            let selected=i<KEYS.len()&&(edit.first==Some(i)||edit.second==Some(i));
            let enabled=i!=8||(edit.pair().is_some()&&!view.changed&&view.current.is_some());
            let color=if !enabled {Color32::from_rgb(40,43,48)}
                else if selected {Color32::from_rgb(35,94,130)}
                else if i==edit.focus {Color32::from_rgb(64,68,76)}
                else {Color32::from_rgb(35,38,46)};
            let p=p.with_clip_rect(rect);
            p.rect_filled(rect,3.0,color);
            if i==edit.focus {
                p.rect_stroke(rect,3.0,egui::Stroke::new(2.0,Color32::WHITE),egui::StrokeKind::Inside);
            }
            let inner=rect.shrink2(vec2((8.0*f.s).min(rect.width()*0.05),3.0));
            if i<KEYS.len() {
                let label=if selected {format!("\u{2194} {}",option_label(i))} else {option_label(i)};
                let font=egui::FontId::proportional((13.0*f.s).min(inner.height()*0.38));
                p.with_clip_rect(Rect::from_min_max(inner.min,pos2(inner.right(),inner.center().y)))
                    .text(inner.left_top(),Align2::LEFT_TOP,label,font.clone(),f.t.text_faint);
                // Actual phrase stays in the private clipped painter, not
                // input metadata, QA, accessibility labels or narration.
                let source=match edit.pair(){Some((a,b)) if i==a=>b,Some((a,b)) if i==b=>a,_=>i};
                let mut job=egui::text::LayoutJob::simple_singleline(draft.before.slots[source].clone(),font,f.t.text);
                job.wrap.max_width=inner.width();
                job.wrap.max_rows=1;
                job.wrap.break_anywhere=true;
                let g=p.layout_job(job);
                p.with_clip_rect(Rect::from_min_max(pos2(inner.left(),inner.center().y),inner.max))
                    .galley(pos2(inner.left(),inner.center().y),g,f.t.text);
            } else {
                let label=if i==8 {t!("Save")} else {t!("Cancel")};
                let ink=if enabled {f.t.text} else {f.t.text_faint};
                let font=egui::FontId::proportional((16.0*f.s).min(inner.height()*0.65));
                let width=p.layout_no_wrap(label.to_owned(),font.clone(),ink).size().x;
                p.text(inner.center(),Align2::CENTER_CENTER,label,
                    egui::FontId::proportional(font.size*(inner.width()/width.max(1.0)).min(1.0)),ink);
            }
        }
    } else if screen.is_finite() && screen.is_positive() {
        // Too little room for eight complete targets: expose just Cancel,
        // never an invisible Save or old layout's pointer release.
        let surface=draft_surface(ui,screen);
        let p=surface.painter();
        p.rect_filled(screen,0.0,Color32::from_rgb(19,24,30));
        let label=t!("Cancel");
        let font=egui::FontId::proportional((16.0*f.s).min(screen.height()*0.65));
        let width=p.layout_no_wrap(label.to_owned(),font.clone(),f.t.text).size().x;
        p.text(screen.center(),Align2::CENTER_CENTER,label,
            egui::FontId::proportional(font.size*(screen.width()/width.max(1.0)).min(1.0)),f.t.text);
        let mut cells=[Rect::NOTHING;10];
        cells[9]=screen;
        edit.focus=9;
        if ctx.current_pass_index()==0 && !ctx.will_discard() {
            cancel=swap_input(ctx, &mut edit, view.pass.frame, cells,
                !draining&&view.pass.frame>draft.opened_frame,false,nav)==Some(9);
        } else {edit.press=None;}
    } else {edit.press=None;edit.painted=None;}
    if cancel {
        draft.swap=Some(edit);
        view.changed=false;
        write(ctx,view);
        restore(bp,ctx,&draft);
        return;
    }
    if submit {
        if scope(bp,f,ctx)!=Some(view.scope)||ctx.will_discard(){retire(ctx);return;}
        match save_swap(&view,&draft,&edit) {
            Ok(prefs::SaveOutcome::Confirmed)=>{
                draft.swap=Some(edit);
                view.current=prefs::snapshot(view.scope.owner);
                view.parked = None;
                view.changed=false;
                write(ctx,view);
                restore(bp,ctx,&draft);
                return;
            }
            Ok(prefs::SaveOutcome::Pending(receipt))=>{
                draft.pending_save=Some(PendingSave::new(receipt));
                let _=draft.native_ime.take_native_ime(ctx,false);draft.ime_offered=None;ctx.output_mut(|out|out.ime=None);
                f.actions.push(Action::Toast(t!("Quick chat save is awaiting confirmation.").into()));
            }
            Ok(prefs::SaveOutcome::Conflict)=>{
                view.changed=true; f.actions.push(Action::Toast(t!("Quick chat options changed. Reopen to edit.").into()));
            }
            Ok(prefs::SaveOutcome::NotPublished)|Err(_)=>{
                let message=if view.changed {t!("Quick chat options changed. Reopen to edit.")}
                    else {t!("Quick chat option was not saved. Try again.")};
                f.actions.push(Action::Toast(message.into()));
            }
        }
    }
    draft.swap=Some(edit);
    view.draft=Some(draft);
    schedule_pending_readback(ctx, &view);
    write(ctx,view);
}
fn draft_input_limit_message(chinese_ui: bool) -> &'static str {
    if chinese_ui { "快捷回复限单行，最多 256 个字符。" }
    else { "Use a single line of up to 256 characters." }
}

/// Host calls with the exclusive OSK input, after row content paint and
/// before dispatching any underlying row/rail/chrome input. Never send text.
pub(in crate::bigpicture) fn draw_editor(bp: &mut BigPicture, ui: &Ui, f: &mut Frame,
    nav: osk::OskInput, input_draining: bool, preedit_back_draining: bool) {
    let ctx = ui.ctx();
    let Some(mut view) = prepared(bp, ctx) else { return; };
    if !ui.is_enabled() || !ui.is_visible() || scope(bp, f, ctx) != Some(view.scope) {
        retire(ctx);
        return;
    }
    // Cancel beats simultaneous confirmation, even before the OSK paints.
    // ROOT may already have consumed this exact preedit Back.
    if !input_draining && !preedit_back_draining && (nav.back || ctx.input(|i| i.key_pressed(egui::Key::Escape))) {
        consume_back(bp, ctx);
        return;
    }
    let Some(mut draft) = view.draft.take() else { return; };
    // One original action is awaiting durable readback, not another Save.
    // Keep its exact draft/number/scroll parked in the active editor.
    let was_pending=draft.pending_save.is_some();
    if let Some(pending)=draft.pending_save.clone() {
        if view.changed {
            prefs::abandon(&pending.receipt);
            draft.pending_save=None;
        } else if !ctx.will_discard() && ctx.current_pass_index()==0 && std::time::Instant::now()>=pending.retry_at {
            match prefs::confirm(&pending.receipt) {
                prefs::SaveOutcome::Confirmed=>{
                    draft.pending_save=None;
                    view.current=prefs::snapshot(view.scope.owner);
                    view.parked=None;view.changed=false;
                    retire_draft_ownership(ctx,&mut draft);
                    write(ctx,view);restore(bp,ctx,&draft);return;
                }
                prefs::SaveOutcome::Pending(receipt)=>{
                    draft.pending_save=Some(PendingSave{receipt,retry_at:std::time::Instant::now()+std::time::Duration::from_secs(1)});
                }
                prefs::SaveOutcome::NotPublished=>{
                    draft.pending_save=None;view.current=prefs::snapshot(view.scope.owner);
                    draft.failed=false;
                    f.actions.push(Action::Toast(t!("Quick chat option was not saved. Try again.").into()));
                }
                prefs::SaveOutcome::Conflict=>{
                    draft.pending_save=None;view.changed=true;
                    f.actions.push(Action::Toast(t!("Quick chat options changed. Reopen to edit.").into()));
                }
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    let input_draining=input_draining || was_pending || draft.pending_save.is_some();
    if draft.swap.is_some() {
        draw_swap_editor(bp, ui, f, view, draft, nav, input_draining || preedit_back_draining);
        return;
    }

    let keyboard_state = draft.keyboard.clone();
    let mut state = keyboard_state.lock().unwrap_or_else(|e| e.into_inner());
    let screen = ctx.content_rect();
    if !screen.is_finite() || !screen.is_positive() {
        state.discard_presses();
        drop(state);
        view.draft = Some(draft);
        write(ctx,view);
        return;
    }
    let prior = draft.text.clone();
    let chinese_ui = i18n::language() == i18n::Lang::SimplifiedChinese;
    state.configure_private_field_pinyin(true, chinese_ui);
    state.sync_target(field_id(draft.slot), &draft.text);
    let prior_cursor = (state.caret, state.selected_all);
    let can_input = !input_draining && !preedit_back_draining && view.pass.frame > draft.opened_frame
        && draft.preedit_back_frame != Some(view.pass.frame)
        && !ctx.will_discard() && ctx.current_pass_index() == 0;
    // The root neutral/drain receipt gates both physical text and raw OSK
    // contacts. A default controller-nav struct alone is not this boundary.
    if input_draining {
        state.reserve_physical_draft_frame(ctx);
        state.discard_presses();
    }
    // System IME and local Pinyin are distinct streams. The platform
    // requires the previous visible, same-draft painted caret offer.
    // Rejected input is frame-local, not a failed preference publication.
    let mut input_rejected = false;
    let native_accept = can_input && native_ime_offer_current(&draft, view.pass.frame);
    if !ctx.will_discard() && ctx.current_pass_index()==0 {
        let (commit,blocked)=draft.native_ime.take_native_ime(ctx,native_accept);
        if blocked {
            state.reserve_physical_draft_frame(ctx);state.cancel_confirm();state.discard_presses();
        }
        if native_accept && !native_literal(&mut state, &mut draft.text, &commit) {
            input_rejected = true;
        }
    }
    // Ordinary physical Text retains the pre-existing local Pinyin path.
    if can_input && !draft.native_ime.composing() && !input_rejected {
        input_rejected = edit_physical_draft(&mut state, &mut draft.text, ctx, chinese_ui);
    }
    // Reserve the same live context geometry the actual OSK will use,
    // including custom top docking and Pinyin candidates. Captured paint
    // can extend that reserve if an input changes the candidate geometry.
    state.sync_prefs(ctx);
    let top = osk::overlay_dock_at_top_for_ctx(ctx, screen, f.s, &state);
    let height = osk::overlay_height_for_ctx(ctx, screen, f.s, &state).clamp(0.0, screen.height());
    let keyboard = Rect::from_min_size(
        pos2(screen.left(), if top {screen.top()} else {screen.bottom()-height}),
        vec2(screen.width(),height));
    let surface = draft_surface(ui, screen);
    let actions = osk::draw_overlay(&mut state, &surface, &f.t, f.s, screen, f.now, t!("Save"),
        if can_input { nav } else { osk::OskInput::default() });
    let keyboard = osk::painted_keyboard_rect(ctx).map_or(keyboard, |painted| keyboard.union(painted));
    if can_input && actions.iter().any(|a| matches!(a, osk::OverlayAction::Hide | osk::OverlayAction::Escape)) {
        drop(state);
        retire_draft_ownership(ctx,&mut draft);
        view.changed = false;
        write(ctx, view);
        restore(bp, ctx, &draft);
        return;
    }
    let mut submit = false;
    if can_input {
        // OSK actions are applied after its paint. Give changed keyboard
        // state a follow-up frame; an idle draw has no such receipt.
        if !actions.is_empty() {
            ctx.request_repaint();
        }
        submit = apply_draft_actions(&mut state, &mut draft.text, ctx, actions)
            && !draft.native_ime.composing() && draft.pending_save.is_none();
    } else {
        draft.text = prior.clone();
        // Render-only/discarded passes cannot leave a press or deferred
        // release armed for a later editable pass.
        state.discard_presses();
        if preedit_back_draining || draft.preedit_back_frame == Some(view.pass.frame) {
            state.retire_for_physical_text();
        }
    }
    // Entire attempted edit is rejected rather than truncating a Unicode
    // sequence or accepting a prefix. Do not submit it in the same frame.
    if reject_invalid_edit(&mut state, &mut draft.text, &prior, prior_cursor) {
        input_rejected |= can_input;
        submit = false;
        state.reserve_physical_draft_frame(ctx);
    }
    if input_rejected {
        // No phrase, and no Save attempt, for any rejected edit stream.
        submit = false;
        f.actions.push(Action::Toast(draft_input_limit_message(chinese_ui).into()));
    }
    let (caret, selected_all) = (state.caret, state.selected_all);
    let offer_ime = cfg!(any(test,target_os="linux")) && can_input && !state.has_extended_popup();
    drop(state);
    let preview = draft_card_rect(screen, keyboard, top, f.s).and_then(|card|
        paint_draft_card(surface.painter(), &f.t, f.now, f.s, card,
            &option_label(draft.slot), &draft.text, caret, selected_all));
    if offer_ime && let Some(content)=preview {
        let field=content.field.intersect(surface.clip_rect()).intersect(screen);
        if field.is_positive() && field.is_finite() && field.width()>=4.0 && field.height()>=4.0 {
            let font_px=(16.0*f.s).min(content.field.height()*if content.stacked {0.85} else {0.72});
            let cursor=osk::single_line_ime_cursor_rect(&surface.painter().with_clip_rect(field),
                content.field,&draft.text,egui::FontId::proportional(font_px),f.t.text,caret);
            let global=ctx.layer_transform_to_global(surface.layer_id()).unwrap_or_default();
            ctx.output_mut(|out|out.ime=Some(egui::output::IMEOutput {
                purpose:egui::IMEPurpose::Normal,rect:global*field,cursor_rect:global*cursor,
                should_interrupt_composition:false,
            }));
            draft.ime_offered=Some(view.pass.frame);
        } else { draft.ime_offered=None; }
    } else if ctx.current_pass_index()==0 { draft.ime_offered=None;ctx.output_mut(|out|out.ime=None); }
    if submit && !visible_save_request(submit, preview) {
        // A later resize may restore the preview, but not this old Save
        // gesture. Keep the draft and require a newly armed physical edge.
        let mut state = keyboard_state.lock().unwrap_or_else(|e| e.into_inner());
        state.cancel_confirm();
        state.discard_presses();
        drop(state);
        draft.failed = true;
        submit = false;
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
            Ok(prefs::SaveOutcome::Confirmed) => {
                retire_draft_ownership(ctx,&mut draft);
                view.current = prefs::snapshot(view.scope.owner);
                view.parked = None;
                view.changed = false;
                write(ctx, view);
                restore(bp, ctx, &draft);
                return;
            }
            Ok(prefs::SaveOutcome::Pending(receipt))=>{
                draft.pending_save=Some(PendingSave::new(receipt));
                let _=draft.native_ime.take_native_ime(ctx,false);draft.ime_offered=None;ctx.output_mut(|out|out.ime=None);
                f.actions.push(Action::Toast(t!("Quick chat save is awaiting confirmation.").into()));
            }
            Ok(prefs::SaveOutcome::Conflict)=>{ view.changed=true;draft.failed=true; }
            Ok(prefs::SaveOutcome::NotPublished)|Err(_) => { draft.failed=true; }
        }
    }
    if draft.failed && (submit || draft.text == prior) {
        // No phrase, raw error or account identifier in feedback or logs.
        let message = if view.changed { t!("Quick chat options changed. Reopen to edit.") }
            else { t!("Quick chat option was not saved. Try again.") };
        f.actions.push(Action::Toast(message.into()));
        draft.failed = false;
    }
    view.draft = Some(draft);
    schedule_pending_readback(ctx, &view);
    write(ctx, view);
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum QuickChatCase { Native, Preview, HotSwitch, ScopeChange, PhysicalLiteral, RejectedInput, TouchSwitch }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum QuickChatStep { Open, OpenSwap, OpenOther, Paint, Back, ForceCancel, PreviewOpen, PreviewPaint, PreviewBack, Owner, Epoch, Visit }

    fn quick_chat_login(owner: u64, epoch: u64) -> client::State {
        let mut state = client::State::default();
        for event in [
            client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: owner, account: "synthetic-quick-chat".into() },
            client::Event::LaunchEpoch { owner, epoch },
            client::Event::Link(client::Link::Online),
        ] { state.apply(&event); }
        state
    }

    #[test]
    fn w53_swap_readback_scope_rejects_waiting_and_replaced_visits() {
        let a = (17, 3, 1);
        let b = (29, 4, 2);
        assert_eq!(confirmed_swap_scope(a, Some(a), false, false), None);
        assert_eq!(confirmed_swap_scope(a, Some(b), true, false), None);
        assert_eq!(confirmed_swap_scope(b, None, true, false), None);
        assert_eq!(confirmed_swap_scope(b, Some(b), true, true), None);
        assert_eq!(confirmed_swap_scope(b, Some(b), true, false), Some(b));
        assert_eq!(confirmed_swap_scope(b, Some(b), false, false), None);
    }

    #[test]
    fn w53_keyboard_root_swap_requires_current_readback_and_fresh_input() {
        const CHILD: &str = "AURORA_W53_SNIPPET_SWAP_READ_FIXTURE";
        const DONE: &str = "w53-root-swap-read-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().expect("named test"), "--nocapture", "--skip", "--demo",
                    "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().expect("isolated offline ROOT fixture");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("private profile");
        store::disable_for_preview().unwrap();
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for scale in [1.0, 1.5] {
                i18n::set_language(lang);
                let ctx = egui::Context::default();
                with_root_readback_fixture(&ctx, |app, bp, ctx| {
                    run_root_readback_visit(app, bp, ctx, lang, scale);
                });
            }
        }
        println!("{DONE}");
    }

    // Use exactly the Context that paints this language/scale visit when
    // constructing the host. The staged heap fixtures lend references on the
    // original thread rather than passing large by-value constructor slots
    // to the scene. Keep the helper used by M39C unchanged.
    #[inline(never)]
    fn with_root_readback_fixture(
        ctx: &egui::Context,
        visit: impl FnOnce(&mut crate::app::SteamApp, &mut BigPicture, &egui::Context),
    ) {
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        eprintln!("quick-chat root fixture: constructing host");
        native_quick_chat_replay::with_native_fixture(|| crate::app::SteamApp::new(&cc, None), |app| {
            eprintln!("quick-chat root fixture: host ready");
            app.demo = false;
            native_quick_chat_replay::set_owner(app, 17, 3);
            app.prefs.bigpicture_instant_menus = true;
            eprintln!("quick-chat root fixture: constructing page");
            native_quick_chat_replay::with_native_fixture(BigPicture::default, |bp| {
                eprintln!("quick-chat root fixture: page ready");
                visit(app, bp, ctx);
                eprintln!("quick-chat root fixture: scenario complete");
            });
        });
    }

    #[inline(never)]
    fn run_root_readback_visit(
        app: &mut crate::app::SteamApp,
        bp: &mut BigPicture,
        ctx: &egui::Context,
        lang: i18n::Lang,
        scale: f32,
    ) {
        use crate::bigpicture::{nav_sound, settings::{quick_chat_host, SettingsPageLayout}, steam_skin_switch};
        use egui::{Event, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let key = |pressed| Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed,
            repeat: false, modifiers: Modifiers::NONE };
        let contact = |pos, down: bool| vec![
            Event::Touch { device_id: TouchDeviceId(1), id: TouchId(11),
                phase: if down { TouchPhase::Start } else { TouchPhase::End }, pos, force: None },
            Event::PointerMoved(pos), Event::PointerButton { pos, button: PointerButton::Primary,
                pressed: down, modifiers: Modifiers::NONE }];
        bp.active = true;
        bp.settings.osk_prefs_loaded = true;
        steam_skin_switch::publish_active_skin(ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(ctx);
        bp.open_settings_at(KEYBOARD, 1.0);
        let fixture = prefs::visit_fixture::Fixture::warm(17);
        fixture.external_edit(17, "private synthetic owner A");
        let denied = prefs::denied_save_attempts();
        let id = swap_id();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 600.0));
        let view = screen.shrink2(vec2(0.0, 44.0));
        let mut textures = FrameTextures::default();
        let mut now = 1.0;
        let mut first_frame = true;
        let mut frame = |bp: &mut BigPicture, app: &mut crate::app::SteamApp,
            events: Vec<Event>, pad: bool, back: bool| {
            now += 0.24;
            let mut actions = Vec::new();
            let mut confirm = false;
            let mut whole = None;
            let mut editing = false;
            let mut first = true;
            let mut back_taken = false;
            let mut public_reasons = None;
            let log_first = std::mem::take(&mut first_frame);
            if log_first { eprintln!("quick-chat root fixture: first frame begin"); }
            let (_, cues) = nav_sound::record_test_cues(|| {
                let raw = egui::RawInput { screen_rect: Some(screen), time: Some(now), focused: true,
                    events, ..Default::default() };
                let mut out = ctx.run_ui(raw, |ui| {
                    if !std::mem::take(&mut first) { return; }
                    let cx = ui.ctx().clone();
                    quick_chat_host::prepare_root(bp, &app.state, false, false, &cx);
                    if back { back_taken = quick_chat_host::consume_exit(bp, &cx); }
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    bp.focus.begin(ui, None, pad || enter);
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ::ui::Theme::default(),
                        s: scale, view, pad: 24.0, now, x: false, y: false, lt: false, rt: false, lb: false,
                        rb: false, start: false, stick_scroll: 0.0 };
                    SettingsPageLayout::draw_columns(bp, ui, &mut f, true, scale);
                    whole = cx.read_response(id).map(|response| response.rect);
                    editing = read(&cx).and_then(|v| v.draft).is_some_and(|d| d.swap.is_some());
                    // Public row semantics come from the same provider used by draw_columns.
                    let mut rows = Vec::new();
                    append_rows(bp, &cx, &mut rows);
                    public_reasons = Some(rows.iter().filter(|row| matches!(row,
                        Row::Info { label, .. } if label == t!("Quick chat options unavailable."))).count());
                    let stamp = (cx.viewport_id(), cx.cumulative_pass_nr());
                    confirm = cx.data(|d| d.get_temp::<(egui::ViewportId,u64)>(
                        Id::unique("w21-settings-body-confirm"))) == Some(stamp);
                    bp.focus.end(&[], id);
                });
                textures.finish(&mut out);
                if log_first { eprintln!("quick-chat root fixture: first frame consumed"); }
            });
            if let Some(v) = read(ctx) {
                assert_eq!(public_reasons, Some(usize::from(v.current.is_none())));
            }
            let toasts = actions.iter().filter(|a| matches!(a, Action::Toast(_))).count();
            (editing, confirm, cues.contains(&nav_sound::Cue::Confirm), toasts, whole, back_taken)
        };
        let quiet = |r: &(bool, bool, bool, usize, Option<Rect>, bool)| {
            assert_eq!((r.0,r.1,r.2,r.3), (false,false,false,0));
        };
        quiet(&frame(bp,app,vec![],false,false));
        let a = fixture.take_load().expect("A started");
        // Bring the same logical row into view by the real ROOT focus reveal.
        bp.focus.current = Some(id);
        bp.settings.last_focus = Some(id);
        bp.settings.rows_paused = None;
        quiet(&frame(bp,app,vec![],false,false));
        let scroll = bp.scroller("rows");
        scroll.pos = scroll.target;
        let first = frame(bp,app,vec![],false,false);
        quiet(&first);
        let center = first.4.expect("painted Swap").center();
        let fields: Vec<_> = (0..8).map(field_id).chain(std::iter::once(id)).collect();
        assert!(bp.settings.root_row_ids.windows(9).any(|rows| rows == fields.as_slice()));
        quiet(&frame(bp,app,vec![key(true)],false,false));
        quiet(&frame(bp,app,vec![key(false)],false,false));
        quiet(&frame(bp,app,vec![],true,false));
        quiet(&frame(bp,app,contact(center,true),false,false));
        quiet(&frame(bp,app,contact(center,false),false,false));
        native_quick_chat_replay::set_owner(app, 29, 4);
        fixture.external_edit(29, "private synthetic owner B");
        quiet(&frame(bp,app,vec![],false,false));
        let b = fixture.take_load().expect("B started");
        a();
        quiet(&frame(bp,app,vec![],true,false));
        quiet(&frame(bp,app,contact(center,true),false,false));
        b();
        quiet(&frame(bp,app,contact(center,false),false,false));
        let scroll = bp.scroller("rows");
        scroll.pos = scroll.target;
        quiet(&frame(bp,app,vec![],false,false));
        let ready = frame(bp,app,vec![],false,false);
        quiet(&ready);
        let center = ready.4.expect("current painted Swap").center();
        let origin = { let s = bp.scroller("rows"); (s.pos,s.target) };
        let opened = if lang == i18n::Lang::English && scale == 1.0 {
            quiet(&frame(bp,app,contact(center,true),false,false));
            frame(bp,app,contact(center,false),false,false)
        } else if scale == 1.0 {
            frame(bp,app,vec![key(true)],false,false)
        } else {
            frame(bp,app,vec![],true,false)
        };
        assert!(opened.0 && opened.3 == 0, "one fresh action opens Swap");
        assert!(read(ctx).and_then(|v| v.draft).is_some_and(|d|
            d.before.slots[0] == "private synthetic owner B" && d.return_scroll == origin));
        let returned = frame(bp,app,vec![key(false)],false,true);
        assert!(returned.5 && !returned.0 && returned.3 == 0);
        assert_eq!(bp.focus.current, Some(id));
        assert_eq!(prefs::denied_save_attempts(), denied);
        assert!(fixture.take_load().is_none(), "no write or duplicate load on Back");
    }

    // Keep the real app and page in separate pinned, borrowed fixtures on
    // the original test thread. Neither a T-sized return slot nor a large
    // owner State is retained in the scene's painting frame.
    #[inline(never)]
    fn with_quick_visit(
        case: &str,
        initialize: impl FnOnce(&mut crate::app::SteamApp),
        visit: impl FnOnce(&mut crate::app::SteamApp, &mut BigPicture),
    ) {
        let cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        eprintln!("quick-chat visit fixture {case}: constructing host");
        native_quick_chat_replay::with_native_fixture(|| crate::app::SteamApp::new(&cc, None), |app| {
            eprintln!("quick-chat visit fixture {case}: host ready");
            app.demo = false;
            initialize(app);
            eprintln!("quick-chat visit fixture {case}: constructing page");
            native_quick_chat_replay::with_native_fixture(BigPicture::default, |bp| {
                eprintln!("quick-chat visit fixture {case}: page ready");
                visit(app, bp);
                eprintln!("quick-chat visit fixture {case}: scenario complete");
            });
        });
    }

    #[test]
    fn w53_quick_chat_fresh_keyboard_visit_reloads_external_revision() {
        // SteamApp fixture must not use the host profile or network.
        const CHILD: &str = "AURORA_W53_QC_VISIT_READ_FIXTURE";
        const DONE: &str = "w53-qc-visit-read-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").output().expect("isolated offline quick-chat fixture");
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                "{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated profile");
        store::disable_for_preview().unwrap();
        with_quick_visit("fresh keyboard readback",
            |app| native_quick_chat_replay::set_owner(app, 17, 3),
            run_fresh_keyboard_visit);
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_fresh_keyboard_visit(app: &mut crate::app::SteamApp, bp: &mut BigPicture) {
        use crate::bigpicture::{Tab, settings::quick_chat_host, steam_skin_switch};
        bp.active = true;
        bp.settings.osk_prefs_loaded = true;
        let ctx = egui::Context::default();
        steam_skin_switch::publish_active_skin(&ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open_settings_at(KEYBOARD, 1.0);
        let fixture = prefs::visit_fixture::Fixture::warm(17);
        fixture.external_edit(17, "revision N");
        let attempts = prefs::denied_save_attempts();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let mut textures = FrameTextures::default();
        let mut now = 1.0;
        let mut first_frame = true;
        let mut render = |bp: &mut BigPicture, app: &mut crate::app::SteamApp,
            expected: Option<&str>, edit: bool, back: bool| {
            now += 0.24;
            let mut actions = Vec::new();
            let mut first = true;
            let mut observed = None;
            let mut draft = None;
            let raw = egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(now), ..Default::default() };
            let log_first = std::mem::take(&mut first_frame);
            if log_first { eprintln!("quick-chat visit fixture: first frame begin"); }
            let mut output = ctx.run_ui(raw, |ui| {
                if !std::mem::take(&mut first) { return; }
                let ctx = ui.ctx();
                quick_chat_host::prepare_root(bp, &app.state, app.demo, app.exiting, ctx);
                quick_chat_host::prepare_root(bp, &app.state, app.demo, app.exiting, ctx);
                observed = field_value(bp, ctx, KEYS[0]);
                if edit {
                    let mut f = Frame { app: &mut *app, actions: &mut actions, t: ::ui::Theme::default(),
                        s: 1.0, view: screen, pad: 24.0, now, x: false, y: false, lt: false,
                        rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                    open(bp, &mut f, ctx, 0, false);
                }
                draft = read(ctx).and_then(|v| v.draft).map(|d| d.before.slots[0].clone());
                if back { quick_chat_host::consume_exit(bp, ctx); }
            });
            textures.finish(&mut output);
            if log_first { eprintln!("quick-chat visit fixture: first frame consumed"); }
            assert_eq!(observed.as_deref(), expected, "numbered field must use the current visit's readback");
            assert_eq!(draft.as_deref(), if edit { expected } else { None });
        };

        render(bp, app, None, true, false);
        let initial = fixture.take_load().expect("first real Settings read");
        render(bp, app, None, false, false);
        assert!(fixture.take_load().is_none(), "repaint does not duplicate the load");
        initial();
        render(bp, app, Some("revision N"), false, false);
        assert!(fixture.take_load().is_none());

        bp.open(Page::Tab(Tab::Library), 2.0);
        render(bp, app, None, false, false);
        fixture.external_edit(17, "revision N+1");
        bp.open_settings_at(KEYBOARD, 2.1);
        render(bp, app, None, true, false);
        let first_return = fixture.take_load().expect("same owner needs a new load");
        bp.open(Page::Tab(Tab::Library), 2.2);
        render(bp, app, None, false, false);
        bp.open_settings_at(KEYBOARD, 2.3);
        render(bp, app, None, true, false);
        let current = fixture.take_load().expect("new visit cannot reuse a prior request");
        first_return();
        render(bp, app, None, true, false);
        current();
        render(bp, app, Some("revision N+1"), true, true);
        assert!(read(&ctx).is_some_and(|v| v.draft.is_none()));
        render(bp, app, Some("revision N+1"), false, false);
        assert!(fixture.take_load().is_none());
        assert_eq!(prefs::denied_save_attempts(), attempts, "Back and repaint never invoke Save");

        app.state.apply(&client::Event::LaunchEpoch { owner: 17, epoch: 4 });
        render(bp, app, None, true, false);
        let previous_epoch = fixture.take_load().expect("new login epoch needs fresh read");
        app.state.apply(&client::Event::LaunchEpoch { owner: 17, epoch: 5 });
        render(bp, app, None, true, false);
        let previous_owner = fixture.take_load().expect("same-owner relogin needs fresh read");
        previous_epoch();
        render(bp, app, None, true, false);
        native_quick_chat_replay::set_owner(app, 29, 9);
        fixture.external_edit(29, "other owner");
        render(bp, app, None, true, false);
        let other = fixture.take_load().expect("new owner needs fresh read");
        previous_owner();
        render(bp, app, None, true, false);
        other();
        render(bp, app, Some("other owner"), false, false);
        assert_eq!(prefs::denied_save_attempts(), attempts);
    }

    // The original libtest entry remains a small parent: it checks both the real
    // child exit status and the original DONE marker. The child has its normal stack.
    use native_quick_chat_replay::w53_private_native_quick_chat;

    mod native_quick_chat_replay {
        use super::*;
        use super::QuickChatStep as Step;
        use crate::app::SteamApp;
        use crate::bigpicture::{Tab, steam_skin_switch, settings::{keyboard_preview, notifications}};
        use crate::bigpicture::osk_prefs::OskInputLanguage::{EnUsQwerty, ZhCnPinyin};
        use egui::{Event, ImeEvent, Key, Modifiers};

        pub(super) fn w53_private_native_quick_chat(case: QuickChatCase) {
            // Reuse the same isolated demo profile scheme as the original
            // actual Settings modal harness. No host owner/preferences IO.
            const CHILD:&str="AURORA_W53_QC_NATIVE_PREVIEW_FIXTURE";
            const DONE:&str="w53-qc-native-preview-finished";
            if std::env::var_os(CHILD).is_none() {
                let thread=std::thread::current();let exact=thread.name().expect("named test");
                let out=std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact",exact,"--nocapture","--skip","--demo","--skip","--no-local","--skip","--no-auto-login"])
                    .env(CHILD,"1").output().expect("isolated offline quick-chat fixture");
                assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE),
                    "{}\n{}",String::from_utf8_lossy(&out.stdout),String::from_utf8_lossy(&out.stderr));
                return;
            }
            run_offline_child(case);
            println!("{DONE}");
        }

        #[inline(never)]
        fn run_offline_child(case: QuickChatCase) {
            let _profile=client::store::begin_demo_preview(std::env::args_os()).unwrap().expect("isolated profile");
            store::disable_for_preview().unwrap();
            let cc=eframe::CreationContext::_new_kittest(egui::Context::default());
            eprintln!("quick-chat fixture: constructing host");
            with_native_fixture(|| SteamApp::new(&cc, None), |app| {
                eprintln!("quick-chat fixture: host ready");
                app.demo = false;
                run_scenarios(case, app);
            });
        }

        // A plain Box::new(make()) can reserve a T-sized return slot in the
        // calling debug frame while the nested production constructors execute.
        // Pack an *unpolled* frame in a separate call. T stays live across the
        // ready await, so its storage belongs to the pinned frame during the visit.
        #[inline(never)]
        fn pack_native_fixture<T>(
            make: impl FnOnce() -> T,
            visit: impl FnOnce(&mut T),
        ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
            Box::pin(async move {
                let mut value = make();
                std::future::ready(()).await;
                visit(&mut value);
            })
        }

        #[inline(never)]
        pub(super) fn with_native_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
            use std::future::Future;
            use std::task::{Context, Waker};
            let mut fixture = pack_native_fixture(make, visit);
            assert!(fixture.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
        }

        // In particular, the owner-transition frame need not reserve room
        // for a by-value State on frames that never change owner.
        #[inline(never)]
        pub(super) fn set_owner(app: &mut SteamApp, owner: u64, epoch: u64) {
            app.state = quick_chat_login(owner, epoch);
        }

        #[inline(never)]
        fn run_scenarios(case: QuickChatCase, app: &mut SteamApp) {
            let screen = Rect::from_min_size(pos2(0., 0.), vec2(
                if case == QuickChatCase::RejectedInput { 960.0 } else { 1280.0 }, 720.0));
            let scenarios: &[(f32, Option<i18n::Lang>)] = if case == QuickChatCase::RejectedInput {
                &[(1.0, Some(i18n::Lang::English)), (1.5, Some(i18n::Lang::English)),
                  (1.0, Some(i18n::Lang::SimplifiedChinese)), (1.5, Some(i18n::Lang::SimplifiedChinese))]
            } else {
                &[(1.0, None), (1.5, None)]
            };
            // Each named fixture re-enters in its own offline child process.
            for &(scale, language) in scenarios {
                if let Some(lang) = language { i18n::set_language(lang); }
                set_owner(app, 17, 3);
                let ctx=egui::Context::default();
                let mut textures = FrameTextures::default();
                eprintln!("quick-chat fixture: constructing page");
                with_native_fixture(BigPicture::default, |bp| {
                    eprintln!("quick-chat fixture: page ready");
                    run_scenario(app, bp, &ctx, &mut textures, case, screen, scale, language);
                });
            }
        }

        struct NativeFrames<'a> {
            app: &'a mut SteamApp,
            ctx: &'a egui::Context,
            textures: &'a mut FrameTextures,
            screen: Rect,
            scale: f32,
            scope: Scope,
            before: QuickSet,
            now: f64,
        }

        impl NativeFrames<'_> {
            #[inline(never)]
            fn render(&mut self, bp: &mut BigPicture, events: Vec<Event>, step: Step, mut nav: osk::OskInput)
                -> (bool, Vec<Action>)
            {
                self.now += 0.24;
                let now = self.now;
                let (ctx, screen, scale, scope) = (self.ctx, self.screen, self.scale, self.scope);
                let app = &mut *self.app;
                let before = &self.before;
                let mut actions=Vec::new();
                let mut raw=egui::RawInput{focused:true,screen_rect:Some(screen),time:Some(now),events,..Default::default()};
                raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point=Some(scale);
                let mut first=true;
                let mut frame_error=None;
                macro_rules! check_frame {
                    ($condition:expr,$message:literal) => { if !$condition {frame_error=Some($message);return;} };
                }
                let mut output=ctx.run_ui(raw,|ui|{
                    if !std::mem::take(&mut first){return;}
                    let ctx=ui.ctx();
                    let prior = read(ctx).map(|view| view.scope);
                    match step {
                        Step::Owner => set_owner(app, 29, 3),
                        Step::Epoch => {
                            let owner = app.state.steam_id;
                            app.state.apply(&client::Event::LaunchEpoch { owner, epoch: 4 });
                        }
                        Step::Visit => {
                            bp.open(Page::Tab(Tab::Library), now);
                            bp.open_settings_at(KEYBOARD, now);
                        }
                        _ => {}
                    }
                    notifications::publish_osk_prefs(ctx,&bp.settings.osk_prefs);
                    prepare_state(bp,&app.state,app.demo,app.exiting,ctx);
                    let mut f=Frame{app:&mut *app,actions:&mut actions,t: ::ui::Theme::default(),
                        s:scale,view:screen,pad:24.0,now,x:false,y:false,lt:false,rt:false,lb:false,rb:false,start:false,stick_scroll:0.0};
                    if matches!(step, Step::PreviewOpen | Step::PreviewPaint | Step::PreviewBack) {
                        if step==Step::PreviewOpen {check_frame!(keyboard_preview::open(bp,&f,ctx),"preview did not open");}
                        if step==Step::PreviewBack {check_frame!(keyboard_preview::reserve_back(bp),"preview did not reserve Back");}
                        // Run actual root admission under the actual cover,
                        // followed by its real preview A/paint/B consumption.
                        prepare(bp,&f,ctx);
                        check_frame!(!host_prepared(bp,ctx),"covered editor host must not be prepared");
                        check_frame!(read(ctx).is_some_and(|v|v.draft.is_none()&&v.parked.is_some()),"covered draft must be parked");
                        keyboard_preview::draw(bp,ui,&f,screen);
                        return;
                    }
                    // Test writer intentionally denies all actual IO. Supply
                    // the fixture readback to the normal Visit projection.
                    let Some(live)=super::super::scope(bp,&f,ctx) else {frame_error=Some("live synthetic Settings owner");return;};
                    if matches!(step, Step::Owner | Step::Epoch | Step::Visit) {
                        check_frame!(prior.is_some_and(|old| old!=live),"owner must have changed");
                        let Some(retired)=read(ctx) else {frame_error=Some("root did not admit the new scope");return;};
                        check_frame!(retired.scope == live && retired.draft.is_none() && retired.parked.is_none(),
                            "root must retire the old editor before any test readback");
                    }
                    let snapshot = if live.owner == scope.owner { before.clone() }
                        else { prefs::synthetic_snapshot(live.owner, 41, "") };
                    write(ctx,refresh_visit(live,Pass::read(ctx),Some(snapshot),read(ctx)));
                    if matches!(step, Step::Open | Step::OpenSwap | Step::OpenOther) {
                        let (ordinal, swap) = match step {
                            Step::OpenSwap => (0, true),
                            Step::OpenOther => (6, false),
                            _ => (7, false),
                        };
                        open(bp,&mut f,ctx,ordinal,swap);
                        let Some(k)=read(ctx).and_then(|v|v.draft).map(|d|d.keyboard) else {
                            frame_error=Some("opened draft has no keyboard");return;
                        };
                        let Ok(mut k)=k.lock() else {frame_error=Some("draft keyboard lock poisoned");return;};
                        k.nav_sounds=false;
                    }
                    if step==Step::Back {check_frame!(consume_back(bp,ctx),"Back must be consumed");return;}
                    if step==Step::ForceCancel {check_frame!(cancel_editor(bp,ctx),"cancel must retire the editor");return;}
                    for press in crate::bigpicture::input::keyboard(ctx,true){nav.handle_press(press,true);}
                    draw_editor(bp,ui,&mut f,nav,false,false);
                    // Access the public field while its host pass is current.
                    check_frame!(field_value(bp,ctx,KEYS[7]).as_deref()==Some(""),
                        "the field shows the supplied readback, never the unsaved draft");
                });
                self.textures.finish(&mut output);
                assert!(frame_error.is_none(),"{frame_error:?}");
                let offered=output.platform_output.ime.is_some();
                (offered,actions)
            }
        }

        fn enter() -> Event {
            Event::Key { key: Key::Enter, physical_key: Some(Key::Enter), pressed: true,
                repeat: false, modifiers: Modifiers::NONE }
        }

        fn preedit(text: &str) -> Event {
            Event::Ime(ImeEvent::Preedit { text: text.into(), active_range_chars: None })
        }

        #[inline(never)]
        fn run_scenario(
            app: &mut SteamApp, bp: &mut BigPicture,
            ctx: &egui::Context, textures: &mut FrameTextures,
            case: QuickChatCase, screen: Rect, scale: f32, language: Option<i18n::Lang>,
        ) {
            bp.active = true;
            steam_skin_switch::publish_active_skin(ctx,steam_skin_switch::ActiveSkin::SteamGameMode);
            bp.sync_skin_with_ctx(ctx);bp.open_settings_at(KEYBOARD,1.0);
            bp.settings.osk_prefs_loaded=true;
            if matches!(case, QuickChatCase::HotSwitch | QuickChatCase::PhysicalLiteral | QuickChatCase::TouchSwitch) {
                bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty, ZhCnPinyin];
                bp.settings.osk_prefs.current_layout = Some(ZhCnPinyin);
            } else if case == QuickChatCase::RejectedInput {
                // Exercise the literal character path regardless of UI language.
                bp.settings.osk_prefs.enabled_languages = vec![EnUsQwerty];
                bp.settings.osk_prefs.current_layout = Some(EnUsQwerty);
            }
            if case == QuickChatCase::TouchSwitch {
                let scroll = bp.scroller("rows");
                (scroll.pos, scroll.target) = (31.0, 47.0);
            }
            let scope=Scope{owner:17,epoch:3,visit:bp.page_focus_epoch,viewport:egui::ViewportId::ROOT};
            let before=prefs::synthetic_snapshot(scope.owner,41,"");
            let mut frames = NativeFrames { app, ctx, textures, screen, scale, scope, before, now: 1.0 };
            let idle = osk::OskInput::default();
            eprintln!("quick-chat fixture: first frame begin");
            frames.render(bp, vec![], Step::Open, idle);
            eprintln!("quick-chat fixture: first frame consumed");
            let mut offered=false;
            for _ in 0..4 {offered|=frames.render(bp,vec![],Step::Paint,idle).0;}
            assert!(offered,"real visible field must offer native caret geometry");
            let attempts = prefs::denied_save_attempts();
            match case {
                QuickChatCase::RejectedInput => rejected_input(&mut frames, bp, language, attempts),
                QuickChatCase::PhysicalLiteral => physical_literal(&mut frames, bp, attempts),
                QuickChatCase::HotSwitch => hot_switch(&mut frames, bp, attempts),
                QuickChatCase::ScopeChange => scope_change(&mut frames, bp, attempts),
                QuickChatCase::TouchSwitch => touch_switch(&mut frames, bp, attempts),
                QuickChatCase::Native | QuickChatCase::Preview => native_or_preview(&mut frames, bp, case),
            }
        }

        #[inline(never)]
        fn touch_switch(frames: &mut NativeFrames<'_>, bp: &mut BigPicture, attempts: usize) {
            use egui::{PointerButton, TouchDeviceId, TouchId, TouchPhase};

            let ctx = frames.ctx;
            let quiet = osk::OskInput::default();
            frames.render(bp, vec![preedit("ni")], Step::Back, quiet);
            let kept = read(ctx).unwrap().draft.expect("first B cancels spelling only");
            assert_eq!(kept.slot, 7);
            assert!(kept.text.is_empty() && !kept.native_ime.composing());
            frames.render(bp, vec![], Step::Back, quiet);
            assert!(read(ctx).unwrap().draft.is_none());
            assert_eq!(bp.focus.current, Some(field_id(7)));
            let rows = bp.scroller("rows");
            assert_eq!((rows.pos, rows.target), (31.0, 47.0));

            let cells = swap_rects(frames.screen, frames.scale).unwrap().1;
            let tap = |id, ordinal: usize| {
                let pos = cells[ordinal].center();
                let mouse = |pressed| Event::PointerButton {
                    pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
                };
                let touch = |phase| Event::Touch {
                    device_id: TouchDeviceId(49), id: TouchId(id), phase, pos, force: None,
                };
                vec![mouse(true), touch(TouchPhase::Start), mouse(false),
                     touch(TouchPhase::End), Event::PointerGone]
            };
            frames.render(bp, vec![], Step::OpenSwap, quiet);
            frames.render(bp, tap(1, 1), Step::Paint, quiet);
            frames.render(bp, tap(2, 4), Step::Paint, quiet);
            let retired = "\u{4f60}";
            let mut conjoined = tap(3, 8);
            conjoined.extend([Event::Ime(ImeEvent::Commit(retired.into())), Event::Text(retired.into())]);
            let (_, actions) = frames.render(bp, conjoined, Step::Paint, quiet);
            assert!(actions.is_empty());
            assert_eq!(prefs::denied_save_attempts(), attempts);
            assert_eq!(read(ctx).unwrap().draft.unwrap().swap.unwrap().pair(), Some((1, 4)));
            frames.render(bp, tap(4, 8), Step::Paint, quiet);
            assert_eq!(prefs::denied_save_attempts(), attempts + 1);

            frames.render(bp, vec![], Step::Back, quiet);
            assert_eq!(bp.focus.current, Some(swap_id()));
            frames.render(bp, vec![], Step::OpenOther, quiet);
            assert!(frames.render(bp, vec![], Step::Paint, quiet).0);
            let next = read(ctx).unwrap().draft.unwrap();
            assert_eq!(next.slot, 6);
            assert!(next.text.is_empty() && !next.native_ime.composing());
            frames.render(bp, vec![preedit("hao")], Step::Paint, quiet);
            let fresh = "\u{597d}";
            frames.render(bp, vec![Event::Ime(ImeEvent::Commit(fresh.into())),
                Event::Text(fresh.into())], Step::Paint, quiet);
            assert_eq!(read(ctx).unwrap().draft.unwrap().text, fresh);
            frames.render(bp, vec![enter()], Step::Paint, quiet);
            assert_eq!(prefs::denied_save_attempts(), attempts + 2);
            assert_eq!(read(ctx).unwrap().current.as_ref().unwrap().slots[6], "");
            retire(ctx);
        }

        #[inline(never)]
        fn rejected_input(
            frames: &mut NativeFrames<'_>, bp: &mut BigPicture, language: Option<i18n::Lang>, attempts: usize,
        ) {
            let ctx = frames.ctx;
            let idle = osk::OskInput::default();
            let expected_limit = if language == Some(i18n::Lang::SimplifiedChinese) {
                "\u{5feb}\u{6377}\u{56de}\u{590d}\u{9650}\u{5355}\u{884c}\u{ff0c}\u{6700}\u{591a} 256 \u{4e2a}\u{5b57}\u{7b26}\u{3002}"
            } else {
                "Use a single line of up to 256 characters."
            };
            let expect_limit = |actions: Vec<Action>| {
                assert!(matches!(actions.as_slice(), [Action::Toast(message)]
                    if message.as_str() == expected_limit));
                assert_eq!(prefs::denied_save_attempts(), attempts);
            };
            let drafts = || read(ctx).unwrap().draft.unwrap();
            let full = "\u{7532}\u{1f642}".repeat(128);
            let (_, actions) = frames.render(bp, vec![Event::Text(full.clone())], Step::Paint, idle);
            assert!(actions.is_empty());
            assert_eq!(drafts().text, full);
            let keyboard = drafts().keyboard;
            frames.render(bp, vec![], Step::Paint, idle);
            {
                let mut state = keyboard.lock().unwrap();
                state.focus.current = Some(Id::unique(("bp-osk-k", 3usize, 6usize)));
                state.caret = 5;
            }
            // An actual focused QWERTY character at the exact limit.
            expect_limit(frames.render(bp, vec![], Step::Paint,
                osk::OskInput { confirm: true, ..idle }).1);
            assert_eq!(drafts().text, full);
            {
                let state = keyboard.lock().unwrap();
                assert_eq!((state.caret, state.selected_all), (5, false));
            }
            assert!(frames.render(bp, vec![], Step::Paint, idle).1.is_empty());
            {
                let mut state = keyboard.lock().unwrap();
                state.caret = 7;
                state.selected_all = true;
            }
            assert!(frames.render(bp, vec![preedit("invalid")], Step::Paint, idle).1.is_empty());
            let invalid = "first\u{2028}second";
            // The terminal frame may carry an echoed Text and Save edge.
            // There is exactly one input advisory, never a save failure.
            expect_limit(frames.render(bp, vec![
                Event::Ime(ImeEvent::Commit(invalid.into())),
                Event::Text(invalid.into()),
            ], Step::Paint, osk::OskInput { rt: true, ..idle }).1);
            assert_eq!(drafts().text, full);
            {
                let state = keyboard.lock().unwrap();
                assert_eq!((state.caret, state.selected_all), (7, true));
            }
            assert!(frames.render(bp, vec![], Step::Paint, idle).1.is_empty());
            expect_limit(frames.render(bp, vec![Event::Text(invalid.into())], Step::Paint, idle).1);
            assert_eq!(drafts().text, full);
            let lawful = Event::Text(full.clone());
            assert!(frames.render(bp, vec![lawful], Step::Paint, idle).1.is_empty());
            assert_eq!(drafts().text, full);
            assert_eq!(prefs::denied_save_attempts(), attempts);
            frames.render(bp, vec![], Step::Paint, idle);
            let (_, actions) = frames.render(bp, vec![enter()], Step::Paint, idle);
            assert!(matches!(actions.as_slice(), [Action::Toast(message)]
                if message.as_str() == t!("Quick chat option was not saved. Try again.")));
            assert_eq!(prefs::denied_save_attempts(), attempts + 1);
            assert_eq!(drafts().text, full);
            assert!(frames.render(bp, vec![preedit("retired")], Step::Paint, idle).1.is_empty());
            assert!(frames.render(bp, vec![], Step::ForceCancel, idle).1.is_empty());
            assert_eq!(bp.focus.current, Some(field_id(7)));
            assert!(frames.render(bp, vec![], Step::Open, idle).1.is_empty());
            assert!(frames.render(bp, vec![], Step::Paint, idle).0);
            let (_, actions) = frames.render(bp, vec![Event::Ime(ImeEvent::Commit(invalid.into()))],
                Step::Paint, idle);
            assert!(actions.is_empty(), "a retired IME packet must not report a new rejection");
            assert!(drafts().text.is_empty());
            assert_eq!(prefs::denied_save_attempts(), attempts + 1);
            retire(ctx);
        }

        #[inline(never)]
        fn physical_literal(
            frames: &mut NativeFrames<'_>, bp: &mut BigPicture, attempts: usize,
        ) {
            let ctx = frames.ctx;
            let idle = osk::OskInput::default();
            let key = read(ctx).unwrap().draft.unwrap().keyboard;
            frames.render(bp, vec![Event::Text("草稿".into())], Step::Paint, idle);
            // Use the visible N key rather than an unbound fake spelling.
            key.lock().unwrap().focus.current = Some(Id::unique(("bp-osk-k",3usize,6usize)));
            frames.render(bp,vec![],Step::Paint,osk::OskInput{confirm:true,..idle});
            frames.render(bp,vec![],Step::Paint,idle);
            { let mut k=key.lock().unwrap(); k.caret=1; k.selected_all=true; }
            let spelling = key.lock().unwrap().demo_composition().map(|(s,n)|(s.to_owned(),n));
            assert!(spelling.is_some());
            let full = "\u{1f642}".repeat(MAX_CHARS);
            assert_eq!(full.len(), MAX_BYTES);
            let rt = osk::OskInput { rt: true, ..idle };
            let assert_unchanged = || {
                let draft = read(ctx).unwrap().draft.unwrap();
                let k = draft.keyboard.lock().unwrap();
                assert_eq!(draft.text, "草稿");
                assert_eq!((k.caret, k.selected_all), (1, true));
                assert_eq!(
                    k.demo_composition().map(|(s, n)| (s.to_owned(), n)),
                    spelling
                );
                assert_eq!(prefs::denied_save_attempts(), attempts);
            };

            // This surface consumes clipboard events rather than treating them as literal input.
            for pasted in ["甲\r\n乙".to_owned(), full.clone()] {
                let (_, effects) = frames.render(bp, vec![Event::Paste(pasted)], Step::Paint, rt);
                assert!(effects.is_empty());
                assert_unchanged();
            }

            // A rejected literal packet must discard the whole frame, even with an RT edge.
            let limit = draft_input_limit_message(i18n::language() == i18n::Lang::SimplifiedChinese);
            for events in [
                vec![Event::Text("甲\r\n乙".into())],
                vec![Event::Text("valid prefix".into()), Event::Text("甲\u{2028}乙".into())],
                vec![Event::Text(format!("{full}字"))],
            ] {
                let (_, effects) = frames.render(bp, events, Step::Paint, rt);
                assert!(matches!(effects.as_slice(), [Action::Toast(message)] if message.as_str() == limit));
                assert_unchanged();
            }
            let (_, effects) =
                frames.render(bp, vec![Event::Text(full.clone())], Step::Paint, rt);
            assert!(effects.is_empty());
            assert_eq!(read(ctx).unwrap().draft.unwrap().text,full);
            assert_eq!(prefs::denied_save_attempts(),attempts);
            frames.render(bp,vec![],Step::Paint,idle);
            frames.render(bp,vec![enter()],Step::Paint,idle);
            assert_eq!(prefs::denied_save_attempts(),attempts+1);
            retire(ctx);
        }

        #[inline(never)]
        fn hot_switch(
            frames: &mut NativeFrames<'_>, bp: &mut BigPicture, attempts: usize,
        ) {
            let ctx = frames.ctx;
            let idle = osk::OskInput::default();
            // A real local Pinyin spelling must not be reinterpreted as literal text
            // when the live Settings layout switches before the next physical edit.
            // Ordinary platform Text is already literal. Compose with the real
            // focused N / I keycaps and distinct controller A edges instead.
            let keyboard = read(ctx).unwrap().draft.unwrap().keyboard;
            let press = osk::OskInput { confirm: true, ..Default::default() };
            keyboard.lock().unwrap().focus.current = Some(Id::unique(("bp-osk-k", 3usize, 6usize)));
            frames.render(bp, vec![], Step::Paint, press);
            frames.render(bp, vec![], Step::Paint, idle);
            keyboard.lock().unwrap().focus.current = Some(Id::unique(("bp-osk-k", 1usize, 8usize)));
            frames.render(bp, vec![], Step::Paint, press);
            let local = read(ctx).unwrap().draft.unwrap();
            assert_eq!(local.keyboard.lock().unwrap().demo_composition().map(|(text, _)| text), Some("ni"));
            assert!(local.text.is_empty());
            assert!(bp.settings.osk_prefs.select_layout(EnUsQwerty));
            frames.render(bp, vec![], Step::Paint, idle);
            assert!(!read(ctx).unwrap().draft.unwrap().keyboard.lock().unwrap().composing());
            frames.render(bp, vec![Event::Text("a".into())], Step::Paint, idle);
            frames.render(bp, vec![preedit("discard")], Step::Paint, idle);
            let old = read(ctx).unwrap().draft.unwrap();
            assert_eq!(old.text, "a");
            assert!(old.native_ime.composing());
            frames.render(bp, vec![], Step::ForceCancel, idle);
            let closed = read(ctx).unwrap();
            assert!(closed.draft.is_none() && closed.parked.is_none());
            assert_eq!(bp.focus.current, Some(field_id(7)));
            frames.render(bp, vec![], Step::Open, idle);
            assert!(frames.render(bp, vec![], Step::Paint, idle).0);
            let (_, a) = frames.render(bp, vec![Event::Ime(ImeEvent::Commit("late".into())),
                Event::Text("late".into()), enter()], Step::Paint,
                osk::OskInput { rt: true, ..Default::default() });
            assert!(a.is_empty() && read(ctx).unwrap().draft.unwrap().text.is_empty());
            let up = Event::Key { key: Key::Enter, physical_key: Some(Key::Enter),
                pressed: false, repeat: false, modifiers: Modifiers::NONE };
            frames.render(bp, vec![up.clone(), preedit("nouveau")], Step::Paint, idle);
            let value = "e\u{301}\u{65e5}\u{672c}\u{8a9e}";
            let (_, a) = frames.render(bp, vec![Event::Text(value.into()),
                Event::Ime(ImeEvent::Commit(value.into())), enter()], Step::Paint, idle);
            assert!(a.is_empty());
            let kept = read(ctx).unwrap().draft.unwrap();
            assert_eq!(kept.text, value);
            assert!(!kept.native_ime.composing());
            assert_eq!(prefs::denied_save_attempts(), attempts, "no write on IME or stale terminal");
            frames.render(bp, vec![up], Step::Paint, idle);
            let (_, a) = frames.render(bp, vec![enter()], Step::Paint, idle);
            assert!(a.iter().any(|act| matches!(act, Action::Toast(message)
                if message.as_str() == t!("Quick chat option was not saved. Try again."))));
            assert_eq!(prefs::denied_save_attempts(), attempts + 1, "one explicit writer attempt");
            let v = read(ctx).unwrap();
            assert_eq!(v.current.as_ref().unwrap().slots[7], "");
            assert_eq!(v.draft.unwrap().text, value);
            frames.render(bp, vec![], Step::Paint, idle);
            assert_eq!(prefs::denied_save_attempts(), attempts + 1, "no retry on paint");
            retire(ctx);
        }

        #[inline(never)]
        fn scope_change(
            frames: &mut NativeFrames<'_>, bp: &mut BigPicture, attempts: usize,
        ) {
            let ctx = frames.ctx;
            let idle = osk::OskInput::default();
            for transition in [Step::Owner, Step::Epoch, Step::Visit] {
                frames.render(bp, vec![preedit("first")], Step::Paint, idle);
                frames.render(bp, vec![Event::Ime(ImeEvent::Commit("private".into()))], Step::Paint, idle);
                frames.render(bp, vec![preedit("unfinished")], Step::Paint, idle);
                let old = read(ctx).unwrap().draft.unwrap();
                assert_eq!(old.text, "private");
                assert!(old.native_ime.composing());
                frames.render(bp, vec![], transition, idle);
                frames.render(bp, vec![], Step::Open, idle);
                assert!(frames.render(bp, vec![], Step::Paint, idle).0);
                let (_, a) = frames.render(bp, vec![Event::Ime(ImeEvent::Commit("old".into())),
                    Event::Text("old".into())], Step::Paint, osk::OskInput { rt: true, ..Default::default() });
                let new = read(ctx).unwrap();
                let clean = new.draft.unwrap();
                assert!(a.is_empty() && clean.text.is_empty() && clean.pending_save.is_none());
                assert!(new.parked.is_none() && !clean.native_ime.composing());
                assert_eq!(prefs::denied_save_attempts(), attempts);
            }
            retire(ctx);
        }

        #[inline(never)]
        fn native_or_preview(
            frames: &mut NativeFrames<'_>, bp: &mut BigPicture, case: QuickChatCase,
        ) {
            let ctx = frames.ctx;
            let idle = osk::OskInput::default();
            let scope = frames.scope;
            let phrase="粵語e\u{301}👩‍💻".repeat(10);
            frames.render(bp,vec![preedit("ni")],Step::Paint,idle);
            assert!(read(ctx).unwrap().draft.unwrap().native_ime.composing());
            let mut confirm = osk::OskInput::default();
            confirm.handle_press(crate::bigpicture::input::Press::A, false);
            let (_,actions)=frames.render(bp,vec![Event::Ime(ImeEvent::Commit(phrase.clone())),Event::Text(phrase.clone()),enter()],Step::Paint,
                confirm);
            let draft=read(ctx).unwrap().draft.unwrap();
            assert_eq!(draft.text,phrase,"commit without Text path and adjacent echo applied exactly once");
            assert!(draft.pending_save.is_none() && actions.is_empty(),"no implicit Save or feedback");
            // The first Preedit and B can arrive on the same ROOT frame,
            // before draw_editor sets native_ime.composing(). Keep the
            // already committed phrase and its selection, not the preedit.
            assert!(frames.render(bp, vec![], Step::Paint, idle).0);
            let (caret, selected_all) = {
                let mut state = draft.keyboard.lock().unwrap();
                state.caret = 2;
                state.selected_all = true;
                (state.caret, state.selected_all)
            };
            frames.render(bp, vec![preedit("first")], Step::Back, idle);
            let kept = read(ctx).unwrap().draft.expect("first B cancels preedit only");
            assert_eq!(kept.text, phrase);
            assert!(!kept.native_ime.composing() && kept.pending_save.is_none());
            {
                let state = kept.keyboard.lock().unwrap();
                assert_eq!((state.caret, state.selected_all), (caret, selected_all));
            }
            let (_, actions) = frames.render(bp, vec![Event::Ime(ImeEvent::Commit("late".into())),
                Event::Text("late".into())], Step::Paint, idle);
            assert!(actions.is_empty());
            assert_eq!(read(ctx).unwrap().draft.unwrap().text, phrase);

            frames.render(bp,vec![preedit("old")],Step::Paint,idle);
            frames.render(bp,vec![],Step::Back,idle);
            assert!(!read(ctx).unwrap().draft.unwrap().native_ime.composing());
            frames.render(bp,vec![Event::Ime(ImeEvent::Commit("retired".into())),Event::Text("retired".into())],Step::Paint,idle);
            assert_eq!(read(ctx).unwrap().draft.unwrap().text,phrase);
            if case == QuickChatCase::Preview {
                frames.render(bp,vec![],Step::Back,idle);
                assert!(read(ctx).is_some_and(|v|v.draft.is_none()&&v.parked.is_some()));
                frames.render(bp,vec![],Step::PreviewOpen,idle);
                frames.render(bp,vec![],Step::PreviewPaint,idle);
                frames.render(bp,vec![],Step::PreviewBack,idle);
                assert!(!bp.settings.keyboard_preview.is_open());
                frames.render(bp,vec![],Step::Open,idle);
                let v=read(ctx).unwrap();let d=v.draft.unwrap();
                assert_eq!((d.slot,d.text.as_str()),(7,phrase.as_str()));
                assert!(!d.native_ime.composing()&&d.pending_save.is_none());
                // Scope version and owner negative cases use exactly the
                // same refresh projection as prepare_state.
                let v=read(ctx).unwrap();let mut suspended=v.clone();
                let draft=suspended.draft.take().unwrap();suspended.park_on_back(&draft,false);
                for changed in [Scope{epoch:scope.epoch+1,..scope},Scope{owner:29,..scope},
                    Scope{visit:scope.visit+1,..scope}] {
                    let pass=Pass{frame:suspended.pass.frame+1,pass:suspended.pass.pass+1};
                    let retired=refresh_visit(changed,pass,Some(frames.before.clone()),Some(suspended.clone()));
                    assert!(retired.parked.is_none());
                }
                let next=prefs::synthetic_snapshot(scope.owner,42,"other");
                let pass=Pass{frame:suspended.pass.frame+1,pass:suspended.pass.pass+1};
                assert!(refresh_visit(scope,pass,Some(next),Some(suspended)).parked.is_none());
            } else {
                // Whole invalid native commit preserves the exact local draft.
                frames.render(bp,vec![preedit("new")],Step::Paint,idle);
                frames.render(bp,vec![Event::Ime(ImeEvent::Commit("bad\nline".into())),enter()],Step::Paint,
                    osk::OskInput{rt:true,..Default::default()});
                assert_eq!(read(ctx).unwrap().draft.unwrap().text,phrase);
            }
            retire(ctx);
        }
    }

    #[test]
    fn w53_quick_chat_parked_text_survives_only_same_theme_preview_visit() {
        w53_private_native_quick_chat(QuickChatCase::Preview);
    }

    #[test]
    fn w53_quick_chat_physical_multiline_is_rejected_before_sanitization() {
        w53_private_native_quick_chat(QuickChatCase::PhysicalLiteral);
    }

    #[test]
    fn m34p_quick_chat_rejected_osk_ime_and_physical_inputs_never_report_save_failure() {
        w53_private_native_quick_chat(QuickChatCase::RejectedInput);
    }

    #[test]
    fn m55n_quick_chat_host_back_swap_touch_returns_to_numbered_fields() {
        w53_private_native_quick_chat(QuickChatCase::TouchSwitch);
    }

    #[test]
    fn w53_quick_chat_accepts_current_native_ime_commit_without_save() {
        w53_private_native_quick_chat(QuickChatCase::Native);
    }

    #[test]
    fn m30f_quick_chat_hot_layout_forced_cancel_reopen_and_single_denied_save() {
        w53_private_native_quick_chat(QuickChatCase::HotSwitch);
    }

    #[test]
    fn m30f_quick_chat_owner_epoch_and_visit_drop_old_ime_before_reentry() {
        w53_private_native_quick_chat(QuickChatCase::ScopeChange);
    }

    #[test]
    fn w53_m29yu_quick_chat_idle_modals_settle_and_keep_fresh_input() {
        const CHILD: &str = "AURORA_W53_M29YU_QUICK_CHAT_IDLE";
        const DONE: &str = "w53-m29yu-quick-chat-idle-done";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip", "--no-local",
                    "--skip", "--no-auto-login"])
                .env(CHILD, "1")
                .output()
                .expect("launch isolated offline quick-chat fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        for scale in [1.0, 1.5] {
            for swapping in [false, true] {
                with_quick_visit(&format!("idle scale={scale} swapping={swapping}"), set_idle_visit_owner,
                    |app, bp| run_idle_quick_visit(app, bp, scale, swapping));
            }
        }
        println!("{DONE}");
    }

    #[inline(never)]
    fn set_idle_visit_owner(app: &mut crate::app::SteamApp) {
        app.state = client::State::default();
        for event in [
            client::Event::ConnectingScoped { attempt: 9 },
            client::Event::LoggedIn { steam_id: 17, account: "quick-chat-idle-fixture".into() },
            client::Event::LaunchEpoch { owner: 17, epoch: 3 },
            client::Event::Link(client::Link::Online),
        ] { app.state.apply(&event); }
    }

    #[inline(never)]
    fn run_idle_quick_visit(app: &mut crate::app::SteamApp, bp: &mut BigPicture,
        scale: f32, swapping: bool)
    {
        use crate::bigpicture::{input, steam_skin_switch};
        use egui::{Event, Key, Modifiers};
        use std::time::Duration;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let key = |key, pressed| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE,
        };
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let requests = Arc::new(Mutex::new(Vec::new()));
        ctx.set_repaint_observer({
            let requests = requests.clone();
            move |info| requests.lock().unwrap().push(info.delay)
        });

        bp.active = true;
        steam_skin_switch::publish_active_skin(&ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open_settings_at(KEYBOARD, 1.0);
        let scope = Scope {
            owner: 17, epoch: 3, visit: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
        };
        let before = prefs::synthetic_snapshot(scope.owner, 41, "");
        let origin = (31.0, 47.0);
        { let rows = bp.scroller("rows"); (rows.pos, rows.target) = origin; }
        let mut first_frame = true;
        let mut render = |bp: &mut BigPicture, now, begin, readback, events: Vec<Event>, mut nav: osk::OskInput| {
            let mut first = true;
            let mut delays = Vec::new();
            let mut frame_error = None;
            let mut actions = Vec::new();
            let log_first = std::mem::take(&mut first_frame);
            if log_first { eprintln!("quick-chat visit fixture: first frame begin"); }
            let mut output = ctx.run_ui(
                egui::RawInput { focused: true, screen_rect: Some(screen), time: Some(now), events, ..Default::default() },
                |ui| {
                    if !std::mem::take(&mut first) { return; }
                    let ctx = ui.ctx();
                    if !surface_live(bp, ctx) { frame_error = Some("surface must be live"); return; }
                    let current = if readback { Some(before.clone()) } else { None };
                    write(ctx, refresh_visit(scope, Pass::read(ctx), current, read(ctx)));
                    let mut frame = Frame {
                        app: &mut *app, actions: &mut actions, t: ::ui::Theme::default(),
                        s: scale, view: screen, pad: 24.0, now, x: false, y: false,
                        lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0,
                    };
                    if super::scope(bp, &frame, ctx) != Some(scope) { frame_error = Some("exact scope"); return; }
                    if begin {
                        open(bp, &mut frame, ctx, 0, swapping);
                        let Some(keyboard) = read(ctx).and_then(|v| v.draft).map(|d| d.keyboard) else {
                            frame_error = Some("opened draft has no keyboard"); return;
                        };
                        let Ok(mut keyboard) = keyboard.lock() else {
                            frame_error = Some("draft keyboard lock poisoned"); return;
                        };
                        keyboard.nav_sounds = false;
                    }
                    for press in input::keyboard(ctx, true) {
                        nav.handle_press(press, true);
                    }
                    // Observe all requests within the actual modal draw, even when an
                    // unrelated zero delay would hide their source in ViewportOutput.
                    requests.lock().unwrap().clear();
                    draw_editor(bp, ui, &mut frame, nav, false, false);
                    delays = std::mem::take(&mut *requests.lock().unwrap());
                },
            );
            textures.finish(&mut output);
            if log_first { eprintln!("quick-chat visit fixture: first frame consumed"); }
            assert!(frame_error.is_none(), "{frame_error:?}");
            (delays, actions, output.shapes)
        };
        let quiet = osk::OskInput::default();
        render(bp, 1.0, true, true, vec![], quiet);
        for now in [1.34, 1.60, 1.90, 2.10] {
            render(bp, now, false, true, vec![], quiet);
        }
        for now in [2.125, 2.625, 3.125] {
            let (delays, actions, _) = render(bp, now, false, true, vec![], quiet);
            assert!(actions.is_empty());
            assert!(!delays.contains(&Duration::ZERO), "idle mode {swapping}, scale {scale}: {delays:?}");
            if !swapping {
                assert!(delays.contains(&Duration::from_millis(375)), "keep the real caret phase timer: {delays:?}");
            } else {
                assert!(delays.is_empty(), "stable Swap needs no timer: {delays:?}");
            }
        }
        let (delays, _, _) = render(bp, 3.25, false, false, vec![], quiet);
        assert!(delays.contains(&Duration::from_millis(240)));
        assert!(!delays.contains(&Duration::ZERO), "pending readback uses a bounded retry");
        render(bp, 3.49, false, true, vec![], quiet);

        if !swapping {
            // Reduced motion must not keep a hidden blink ticker alive.
            paint::set_reduced_motion_ctx(&ctx, true);
            let (delays, _, _) = render(bp, 3.625, false, true, vec![], quiet);
            assert!(delays.is_empty(), "reduced-motion idle editor: {delays:?}");
            let (_, actions, shapes) = render(bp, 3.75, false, true, vec![Event::Text("\u{00e9}".into())], quiet);
            assert!(actions.is_empty());
            let view = read(&ctx).unwrap();
            assert_eq!(view.current.as_ref().unwrap().slots[0], "");
            assert_eq!(view.draft.unwrap().text, "\u{00e9}");
            assert!(shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == "\u{00e9}")
            }), "first fresh character paints on the same frame");
            let (_, actions, _) = render(bp, 3.85, false, true, vec![key(Key::Enter, true)], quiet);
            assert!(actions.iter().any(|action| matches!(action, Action::Toast(_))),
                "fresh Save reaches the real offline-guarded write path");
            assert_eq!(read(&ctx).unwrap().draft.unwrap().text, "\u{00e9}", "denied write retains the draft");
        } else {
            let nav = |dir, confirm| osk::OskInput { dir, confirm, ..Default::default() };
            render(bp, 3.75, false, true, vec![], nav(None, true));
            render(bp, 3.85, false, true, vec![], nav(Some(Dir::Right), false));
            render(bp, 3.95, false, true, vec![], nav(None, true));
            assert_eq!(read(&ctx).unwrap().draft.unwrap().swap.unwrap().pair(), Some((0, 1)),
                "fresh D-pad gestures still select slots after idle");
        }
        let restore = if swapping { swap_id() } else { field_id(0) };
        render(bp, 4.1, false, true, vec![key(Key::Escape, true)], quiet);
        assert!(read(&ctx).unwrap().draft.is_none());
        assert_eq!(bp.focus.current, Some(restore));
        assert_eq!(bp.settings.last_focus, Some(restore));
        let rows = bp.scroller("rows");
        assert_eq!((rows.pos, rows.target), origin);
    }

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
    fn w52_quick_chat_physical_input_reserves_save_even_during_preedit() {
        for composing in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut state = osk::OskState::local_draft();
            let mut text = "草稿".to_owned();
            state.sync_target(field_id(0), &text);
            state.configure_private_field_pinyin(true, composing);
            let event = if composing {
                let mut spelling = crate::bigpicture::pinyin::Pinyin::default();
                for ch in "ni".chars() { spelling.push(ch); }
                state.retry_rejected_word(spelling.spelling(), &[osk::OverlayAction::Char('拟')]);
                assert!(state.composing());
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    physical_key: Some(egui::Key::Backspace),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }
            } else {
                egui::Event::Text("n".into())
            };
            let mut frame = ctx.run_ui(egui::RawInput {
                events: vec![event],
                ..Default::default()
            }, |ui| {
                edit_physical_draft(&mut state, &mut text, ui.ctx(), composing);
                assert!(state.physical_draft_frame(ui.ctx()));
                assert_eq!(state.composing(), composing);
                assert_eq!(text.as_str(), if composing { "草稿" } else { "草稿n" });
                assert!(!apply_draft_actions(&mut state, &mut text, ui.ctx(),
                    vec![osk::OverlayAction::Submit]));
            });
            textures.finish(&mut frame);
        }
    }

    #[test]
    fn w52_quick_chat_real_enter_cannot_save_over_physical_delete() {
        use crate::bigpicture::{input, steam_skin_switch};
        use egui::{Event, Key, Modifiers};

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        steam_skin_switch::publish_active_skin(&ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let scale = 1.42 * 1.5;
        let prefix = "synthetic \u{5408}\u{6210}\u{1f469}\u{200d}\u{1f4bb} e\u{301}";
        let mut text = format!("{prefix}\u{5c3e}");
        let mut keyboard = osk::OskState::local_draft();
        keyboard.nav_sounds = false;
        keyboard.sync_target(field_id(7), &text);
        keyboard.caret = prefix.chars().count();
        let key = |key: Key, pressed: bool| Event::Key {
            key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE,
        };

        let mut draw = |now, events: Vec<Event>, expect_enter: bool| {
            let mut save = None;
            let mut first_pass = true;
            let mut output = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() },
                |ui| {
                    if !std::mem::take(&mut first_pass) { return; }
                    // Use the same typing map and OSK receipt as the ROOT host.
                    let mut nav = osk::OskInput::default();
                    for press in input::keyboard(ui.ctx(), true) {
                        nav.handle_press(press, true);
                    }
                    assert_eq!(nav.rt, expect_enter);
                    assert!(!nav.confirm, "physical Enter must not click a focused cap");
                    edit_physical_draft(&mut keyboard, &mut text, ui.ctx(), false);
                    let actions = osk::draw_overlay(
                        &mut keyboard, ui, &::ui::Theme::default(), scale, screen, now, "Save", nav,
                    );
                    if now >= 1.36 {
                        let top = osk::overlay_dock_at_top_for_ctx(ui.ctx(), screen, scale, &keyboard);
                        let height = osk::overlay_height_for_ctx(ui.ctx(), screen, scale, &keyboard)
                            .clamp(0.0, screen.height());
                        let planned = Rect::from_min_size(
                            pos2(screen.left(), if top { screen.top() } else { screen.bottom() - height }),
                            vec2(screen.width(), height),
                        );
                        let occupied = planned.union(osk::painted_keyboard_rect(ui.ctx())
                            .expect("the settled production keyboard reserves its visible panel"));
                        let card = draft_card_rect(screen, occupied, top, scale)
                            .expect("the 1.5x editor keeps a visible draft above or below its keyboard");
                        assert!(screen.contains_rect(card) && !card.intersect(occupied).is_positive());
                    }
                    save = Some(apply_draft_actions(&mut keyboard, &mut text, ui.ctx(), actions));
                },
            );
            textures.finish(&mut output);
            (save.expect("a retained pass must draw the local OSK"), text.clone())
        };

        // Wait for real overlay registration and its opening animation.
        assert!(!draw(1.0, vec![], false).0);
        assert!(!draw(1.36, vec![], false).0);
        assert!(!draw(1.38, vec![], false).0);
        let (save, edited) = draw(1.4, vec![key(Key::Delete, true), key(Key::Enter, true)], true);
        assert!(!save, "the edit owns the frame, not Save");
        assert_eq!(edited, prefix);
        assert!(!draw(1.43, vec![key(Key::Delete, false), key(Key::Enter, false)], false).0);
        let (save, edited) = draw(1.48, vec![key(Key::Enter, true)], true);
        assert!(save, "a later fresh Enter may Save");
        assert_eq!(edited, prefix, "Save did not replay the deleted codepoint or a cap");
    }

    #[test]
    fn w52_quick_chat_clear_requires_fresh_save_after_edit() {
        use osk::OverlayAction::{ForwardDelete, SelectAll, Submit};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut state = osk::OskState::local_draft();
        let mut text = "合成草稿".to_owned();
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            state.sync_target(field_id(0), &text);
            assert!(!apply_draft_actions(&mut state, &mut text, ui.ctx(),
                vec![SelectAll, ForwardDelete, Submit]));
            assert!(text.is_empty());
        });
        textures.finish(&mut frame);
        let mut frame = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(apply_draft_actions(&mut state, &mut text, ui.ctx(), vec![Submit]));
        });
        textures.finish(&mut frame);
    }

    #[test]
    fn w52_quick_chat_submit_before_delete_or_candidate_never_saves_old_draft() {
        use osk::OverlayAction::{Char, ForwardDelete, SelectAll, Submit, CaretLeft, Paste};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for actions in [vec![Submit, SelectAll, ForwardDelete],
            vec![SelectAll, Submit, ForwardDelete], vec![SelectAll, ForwardDelete, Submit]]
        {
            let mut state = osk::OskState::local_draft();
            let mut text = "\u{5408}\u{6210}".to_owned();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                state.sync_target(field_id(7), &text);
                assert!(!apply_draft_actions(&mut state, &mut text, ui.ctx(), actions.clone()));
                assert!(text.is_empty(), "the actual last numbered slot is cleared locally");
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(!apply_draft_actions(&mut state,&mut text,ui.ctx(),vec![Submit, Char('\u{5b57}')]));
                assert_eq!(text, "\u{5b57}");
                assert!(!apply_draft_actions(&mut state,&mut text,ui.ctx(),vec![Submit, CaretLeft]));
                assert!(!apply_draft_actions(&mut state,&mut text,ui.ctx(),vec![Submit, Paste]));
                assert!(!apply_draft_actions(&mut state,&mut text,ui.ctx(),vec![Submit, Submit]));
            });
            textures.finish(&mut out);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(apply_draft_actions(&mut state,&mut text,ui.ctx(),vec![Submit]));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_quick_chat_cancel_restore_keeps_numbered_slot_and_original_rows_scroll() {
        let scope=Scope { owner:7, epoch:3, visit:8, viewport:egui::ViewportId::ROOT };
        let pass=|frame| Pass { frame, pass:frame };
        let mut before=prefs::synthetic_snapshot(7,1,"synthetic");
        before.slots[6]="synthetic seventh".into();
        before.slots[7]="synthetic eighth".into();
        let mut reordered=before.clone();
        reordered.slots.swap(6,7);
        let mut view=refresh_visit(scope,pass(1),Some(before.clone()),None);
        view.draft=Some(Draft { slot:7,return_scroll:(321.0,328.0),before:before.clone(),
            text:String::new(), keyboard:Arc::new(Mutex::new(osk::OskState::local_draft())),
            opened_frame:1,preedit_back_frame:None,native_ime:Default::default(),ime_offered:None,pending_save:None,failed:false,swap:None });
        let view=refresh_visit(scope,pass(2),Some(reordered.clone()),Some(view));
        assert!(view.changed);
        let mut view=refresh_visit(scope,pass(3),None,Some(view));
        assert_eq!(view.draft.as_ref().unwrap().text,"");
        assert!(save_draft(&view,view.draft.as_ref().unwrap()).is_err());
        let cancelled=view.draft.take().unwrap();
        let mut scroll=crate::bigpicture::focus::Scroller::default();
        (scroll.pos,scroll.target)=(20.0,40.0);
        restore_rows(&mut scroll,cancelled.return_scroll);
        assert_eq!((scroll.pos,scroll.target),(321.0,328.0));
        assert_eq!(field_id(cancelled.slot),field_id(7));
        restore_rows(&mut scroll,(f32::NAN,0.0));
        assert_eq!((scroll.pos,scroll.target),(321.0,328.0));
        let next=refresh_visit(scope,pass(4),Some(reordered.clone()),Some(view));
        assert!(!next.changed && next.draft.is_none());
        assert_eq!(next.current.as_ref(),Some(&reordered));
        assert_ne!(next.current.as_ref(),Some(&before));
    }

    #[test]
    fn w52_quick_chat_compact_150_percent_requires_actual_visible_draft_before_save() {
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(760.0,480.0));
        let scale=1.5*1.42;
        for top in [true,false] {
            let fully_occupied=screen;
            assert!(draft_card_rect(screen,fully_occupied,top,scale).is_none());
            assert!(!visible_save_request(true,None));
            let panel=if top { Rect::from_min_max(screen.min,pos2(screen.right(),350.0)) }
                else { Rect::from_min_max(pos2(screen.left(),130.0),screen.max) };
            let card=draft_card_rect(screen,panel,top,scale).unwrap();
            assert!(!card.intersect(panel).is_positive());
            let ctx=egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut out=ctx.run_ui(egui::RawInput { screen_rect:Some(screen), ..Default::default() }, |ui| {
                let synthetic="\u{5408}\u{6210}".repeat(120);
                let content=paint_draft_card(ui.painter(),&Theme::default(),1.0,scale,card,
                    "Option 8",&synthetic,synthetic.chars().count(),false);
                assert!(visible_save_request(true,content));
                assert!(!visible_save_request(false,content));
                let layout=content.unwrap();
                assert!(card.contains_rect(layout.field) && !layout.field.intersect(panel).is_positive());
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_quick_chat_rejected_mixed_script_edit_keeps_caret_and_selection() {
        use osk::OverlayAction::{Char, Submit};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let slot = field_id(6);
        let key = Id::unique("synthetic-emoji-key");
        let prefix = "合成👩\u{200d}💻 e\u{301} العربية";
        let before = format!("{prefix}{}", "x".repeat(MAX_CHARS - prefix.chars().count()));
        assert!(valid_phrase(&before));
        let mut state = osk::OskState::local_draft();
        let mut text = before.clone();
        state.sync_target(slot, &text);
        state.focus.current = Some(key);

        for (cursor, rejected) in [((5, false), '🙂'), ((MAX_CHARS, true), '\u{202e}')] {
            (state.caret, state.selected_all) = cursor;
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(!apply_draft_actions(&mut state, &mut text, ui.ctx(), vec![Char(rejected), Submit]));
                assert!(!valid_phrase(&text));
                assert!(reject_invalid_edit(&mut state, &mut text, &before, cursor));
                state.sync_target(slot, &text);
                assert_eq!(text, before);
                assert_eq!((state.caret, state.selected_all), cursor);
                assert_eq!(state.focus.current, Some(key));
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_quick_chat_pending_read_keeps_edit_without_granting_save() {
        // An equal visible phrase can come back at a new revision or login.
        let before = (17, 3, 41, "synthetic phrase");
        let same = before;
        let replaced = (17, 3, 42, "synthetic phrase");
        let new_login = (17, 4, 41, "synthetic phrase");
        let pending = draft_witness(&before, None);
        assert_eq!(pending, DraftWitness::Pending);
        assert_ne!(pending, DraftWitness::Current);
        assert_ne!(pending, DraftWitness::Superseded);
        assert_eq!(draft_witness(&before, Some(&same)), DraftWitness::Current);
        assert_eq!(draft_witness(&before, Some(&replaced)), DraftWitness::Superseded);
        assert_eq!(draft_witness(&before, Some(&new_login)), DraftWitness::Superseded);
    }

    #[test]
    fn w51_quick_chat_back_clears_spelling_once_and_force_close_cannot_save() {
        assert_eq!(back_disposition(4,None,true,false), BackDisposition::ClearPreedit);
        assert_eq!(back_disposition(4,Some(4),false,false), BackDisposition::AlreadyConsumed);
        assert_eq!(back_disposition(5,Some(4),false,false), BackDisposition::Close);
        assert_eq!(back_disposition(4,Some(4),true,true), BackDisposition::Close);
        assert_eq!(back_disposition(5,Some(4),true,false), BackDisposition::ClearPreedit);
        assert_ne!(field_id(0),field_id(7));
    }

    #[test]
    fn w51_quick_chat_editor_card_never_overlaps_top_or_bottom_save_panel() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(960.0,540.0));
        for s in [1.0,1.25,1.5] {
            for top in [false,true] {
                for height in [300.0,480.0,518.0] {
                    let panel = Rect::from_min_size(pos2(0.0,if top {0.0} else {540.0-height}),
                        vec2(960.0,height));
                    let card = draft_card_rect(screen,panel,top,s).unwrap();
                    assert!(screen.contains_rect(card) && !card.intersect(panel).is_positive());
                    assert!(if top {card.top()>=panel.bottom()} else {card.bottom()<=panel.top()});
                }
                assert!(draft_card_rect(screen,screen,top,s).is_none());
            }
        }
    }

    #[test]
    fn w52_quick_chat_full_dock_and_compact_preview_keep_visible_ink() {
        use crate::bigpicture::{
            osk_prefs::{OskPositionMode, OskPreferences},
            steam_skin_switch,
        };

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 360.0));
        let body = Rect::from_min_max(screen.min, pos2(screen.right(), screen.bottom() - 62.0));
        let scale = 1.42 * 1.5;
        let theme = Theme {
            text_faint: Color32::from_rgb(183, 127, 69),
            ..Theme::default()
        };
        let letter = Id::unique(("bp-osk-k", 1usize, 3usize)); // e
        let value = format!("{}e\u{301}\u{1f469}\u{200d}\u{1f4bb}\u{5c3e}", "\u{5408}".repeat(245));
        assert!(valid_phrase(&value));

        for position in [OskPositionMode::DockBottom, OskPositionMode::DockTop] {
            let top = position == OskPositionMode::DockTop;
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            steam_skin_switch::publish_active_skin(&ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
            let mut keyboard = osk::OskState::local_draft();
            keyboard.nav_sounds = false;
            keyboard.apply_preferences(OskPreferences { position, scale_pct: 125, ..Default::default() });
            keyboard.configure_private_field_pinyin(true, true);
            keyboard.sync_target(field_id(7), &value);
            keyboard.caret = value.chars().count();

            let mut render = |now: f64, state: &mut osk::OskState, nav: osk::OskInput, expect_settled: bool, top: bool, scale: f32| {
                let mut first = true;
                let mut boxes = None;
                let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now),
                    ..Default::default() }, |ui| {
                    if !std::mem::take(&mut first) { return; }
                    ui.set_clip_rect(body);
                    let surface = draft_surface(ui, screen);
                    assert_eq!(surface.clip_rect(), screen);
                    let real_top = osk::overlay_dock_at_top_for_ctx(ui.ctx(), screen, scale, state);
                    assert_eq!(real_top, top);
                    let height = osk::overlay_height_for_ctx(ui.ctx(), screen, scale, state)
                        .clamp(0.0, screen.height());
                    let plan = Rect::from_min_size(
                        pos2(screen.left(), if top { screen.top() } else { screen.bottom() - height }),
                        vec2(screen.width(), height));
                    let actions = osk::draw_overlay(
                        state, &surface, &theme, scale, screen, now, "Save", nav,
                    );
                    assert!(actions.is_empty(), "testing a real Pinyin cap must not save or insert");
                    if !expect_settled { return; }
                    let painted = osk::painted_keyboard_rect(ui.ctx()).expect("same-pass keyboard paint");
                    if top {
                        assert!((painted.top() - screen.top()).abs() < 1.0);
                    } else {
                        assert!((painted.bottom() - screen.bottom()).abs() < 1.0,
                            "page clip must not remove the keyboard's last row");
                    }
                    for key in [Id::unique(("bp-osk-k", 2usize, 12usize)),
                        Id::unique(("bp-osk-k", 4usize, 6usize))] {
                        assert!(state.focus.exists(key), "the current keyboard registers Save and Cancel");
                    }
                    let occupied = plan.union(painted);
                    let card = draft_card_rect(screen, occupied, top, scale).expect("reserved preview band");
                    assert!(screen.contains_rect(card) && !card.intersect(occupied).is_positive());
                    let layout = paint_draft_card(surface.painter(), &theme, now, scale,
                        card, "Synthetic option 8", &value, state.caret, true).expect("both ink regions");
                    assert!(visible_save_request(true,Some(layout)),
                        "a real settled candidate/preview still allows a fresh explicit Save");
                    assert!(!layout.stacked);
                    if top {
                        assert!(!body.contains_rect(layout.field), "reproduces former body-clipped preview");
                    }
                    assert!(card.contains_rect(layout.label) && card.contains_rect(layout.field));
                    assert!(!layout.label.intersect(layout.field).is_positive());
                    assert_eq!(state.caret, value.chars().count());
                    boxes = Some(layout);
                });
                textures.with_frame(&mut output, |_, output| {
                    if let Some(layout) = boxes {
                        for region in [layout.label, layout.field] {
                            assert!(output.shapes.iter().any(|shape|
                                shape.clip_rect == region && matches!(&shape.shape, egui::Shape::Text(_))),
                                "each actually painted text shape has its own disjoint clip");
                        }
                        assert!(output.shapes.iter().any(|shape| {
                            if shape.clip_rect != layout.label { return false; }
                            let egui::Shape::Text(label) = &shape.shape else { return false; };
                            if label.galley.job.text != "Synthetic option 8" { return false; }
                            let color = label.override_text_color.unwrap_or_else(|| {
                                let color = label.galley.job.sections[0].format.color;
                                if color == Color32::PLACEHOLDER { label.fallback_color } else { color }
                            });
                            color == theme.text_faint
                        }), "the original shared UI Theme supplies the actual public option label ink");
                        assert!(output.shapes.iter().any(|shape| shape.clip_rect == layout.field
                            && matches!(&shape.shape, egui::Shape::Rect(_))), "selection stays within the field clip");
                        assert!(output.shapes.iter().any(|shape| shape.clip_rect == layout.field
                            && matches!(&shape.shape, egui::Shape::LineSegment { .. })), "visible tail caret uses the same clip");
                    } else {
                        assert!(!expect_settled);
                    }
                });
            };

            render(1.0, &mut keyboard, osk::OskInput::default(), false, top, scale);
            render(1.34, &mut keyboard, osk::OskInput::default(), false, top, scale);
            keyboard.focus.current = Some(letter);
            render(1.36, &mut keyboard, osk::OskInput::default(), true, top, scale);
            assert_eq!(keyboard.focus.current, Some(letter));
            render(1.4, &mut keyboard, osk::OskInput { confirm: true, ..Default::default() }, true, top, scale);
            render(1.48, &mut keyboard, osk::OskInput::default(), true, top, scale);
            assert!(keyboard.composing(), "settled pass must include the live candidate strip");

            let flipped = if top { OskPositionMode::DockBottom } else { OskPositionMode::DockTop };
            keyboard.apply_preferences(OskPreferences { position: flipped, scale_pct: 125, ..Default::default() });
            // Redock and change text scale during the same draft and preedit.
            render(1.55, &mut keyboard, osk::OskInput::default(), true, !top, 1.42 * 1.35);
            assert!(keyboard.composing());
        }
    }

    #[test]
    fn w52_quick_chat_failed_save_and_conflict_preserve_only_same_visit_draft() {
        let scope = Scope { owner: 7, epoch: 3, visit: 9, viewport: egui::ViewportId::ROOT };
        let before = prefs::synthetic_snapshot(scope.owner, 41, "synthetic original");
        let next = prefs::synthetic_snapshot(scope.owner, 42, "synthetic newer");
        let pass = |frame: u64| Pass { frame, pass: frame };
        for edit in ["synthetic rename \u{5408}\u{5c3e}", ""] {
            let mut view = refresh_visit(scope, pass(1), Some(before.clone()), None);
            view.draft = Some(Draft {
                slot: 7, return_scroll: (235.0, 241.0), before: before.clone(), text: edit.to_owned(),
                keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())), opened_frame: 0,
                preedit_back_frame: None, native_ime: Default::default(), ime_offered: None, pending_save: None, failed: false, swap: None,
            });
            assert_eq!(save_draft(&view, view.draft.as_ref().unwrap()).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied, "the test preference writer fails without disk I/O");
            let view = refresh_visit(scope, pass(2), None, Some(view));
            assert_eq!(view.draft.as_ref().unwrap().text, edit);
            assert!(!view.changed);
            let view = refresh_visit(scope, pass(3), Some(next.clone()), Some(view));
            let kept = view.draft.as_ref().expect("new revision must not erase the local draft");
            assert_eq!(kept.text, edit);
            assert!(view.changed);
            assert_eq!(save_draft(&view, kept).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            let mut view = refresh_visit(scope, pass(4), Some(before.clone()), Some(view));
            // Even if a later read looks like the prior snapshot, there is no
            // silent rebase or implicit authorization to retry a stale Save.
            assert_eq!(save_draft(&view, view.draft.as_ref().unwrap()).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock);
            let new_scope = Scope { epoch: 4, ..scope };
            assert!(refresh_visit(new_scope, pass(5), None, Some(view.clone())).draft.is_none());
            assert!(refresh_visit(scope, pass(6), None, Some(view.clone())).draft.is_none());
            // Cancel detaches the draft. A later same-owner frame observes
            // the real current value and cannot revive the renamed/cleared text.
            assert_eq!(view.draft.take().unwrap().text, edit);
            let view = refresh_visit(scope, pass(5), Some(next.clone()), Some(view));
            assert!(view.draft.is_none());
            assert!(!view.changed, "a discarded before-image cannot leave an active conflict");
            assert_eq!(view.current.as_ref().unwrap().slots[7], "synthetic newer");
        }
    }

    #[test]
    fn w53_quick_chat_settings_field_only_paints_readback_after_write_failure() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.settings.open_at(KEYBOARD);
        bp.stack.push(Page::Settings);
        bp.page_focus_epoch = 9;
        let scope = Scope {
            owner: 7, epoch: 3, visit: bp.page_focus_epoch, viewport: egui::ViewportId::ROOT,
        };
        let before = prefs::synthetic_snapshot(scope.owner, 41, "synthetic saved");
        let changed = prefs::synthetic_snapshot(scope.owner, 42, "synthetic refreshed");
        let key = KEYS[7];
        for (stage, current, expected) in [
            (0, Some(before.clone()), Some("synthetic saved")),
            (1, None, None),
            (2, Some(changed.clone()), Some("synthetic refreshed")),
            (3, Some(changed.clone()), Some("synthetic refreshed")),
        ] {
            let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
                let ctx = ui.ctx();
                assert!(surface_live(&bp, ctx));
                let current_scope = if stage == 3 { Scope { epoch: 4, ..scope } } else { scope };
                let mut view = refresh_visit(current_scope, Pass::read(ctx), current.clone(), read(ctx));
                if stage == 0 {
                    view.draft = Some(Draft {
                        slot: 7, return_scroll: (0.0, 0.0), before: before.clone(),
                        text: "synthetic unsaved".into(),
                        keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
                        opened_frame: 0, preedit_back_frame: None, native_ime: Default::default(), ime_offered: None, pending_save: None, failed: false, swap: None,
                    });
                    assert_eq!(save_draft(&view, view.draft.as_ref().unwrap()).unwrap_err().kind(),
                        std::io::ErrorKind::PermissionDenied);
                }
                let draft = view.draft.as_ref().map(|d| d.text.as_str());
                assert_eq!(draft, (stage != 3).then_some("synthetic unsaved"));
                write(ctx, view);
                assert_eq!(field_value(&bp, ctx, key).as_deref(), expected);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
        }
    }

    #[test]
    fn w52_fixed_quick_chat_swap_preserves_numbered_identity_and_cancel() {
        let mut before=prefs::synthetic_snapshot(7,1,"same");
        before.slots[0]=String::new();
        before.slots[7]="\u{5408}\u{5c3e}".repeat(128);
        let mut edit=SwapEdit::default();
        edit.choose(7);
        assert!(edit.desired(&before).is_none());
        edit.choose(0);
        let changed=edit.desired(&before).unwrap();
        assert_eq!(changed.slots[0],before.slots[7]);
        assert_eq!(changed.slots[7],"");
        assert_eq!(&changed.slots[1..7],&before.slots[1..7]);
        assert_ne!(field_id(0),field_id(7));
        edit.choose(0);
        assert!(edit.desired(&before).is_none());
        assert_eq!(before.slots[0],"");
        edit.choose(7);
        edit.choose(1);
        edit.choose(2);
        assert_eq!(edit.desired(&before).as_ref(),Some(&before));
        edit.choose(1);
        assert!(edit.desired(&before).is_none());
    }

    #[test]
    fn w53_quick_chat_swap_exact_pointer_and_touch_edges() {
        const CHILD: &str = "AURORA_W53_QUICK_CHAT_SWAP_EDGES";
        const DONE: &str = "w53-quick-chat-swap-edges-done";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--skip", "--demo", "--skip",
                    "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1")
                .output().expect("launch isolated offline Swap fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os())
            .unwrap().expect("private preview profile");
        store::disable_for_preview().unwrap();
        for scale in [1.0, 1.5] {
            i18n::set_language(i18n::Lang::English);
            with_quick_visit(&format!("swap exact edges scale={scale}"), |_| {},
                |app, bp| run_swap_quick_visit(app, bp, scale));
        }
        i18n::set_language(i18n::Lang::English);
        println!("{DONE}");
    }

    #[inline(never)]
    fn run_swap_quick_visit(app: &mut crate::app::SteamApp, bp: &mut BigPicture, scale: f32) {
        use crate::bigpicture::{input, steam_skin_switch};
        use egui::{Event, ImeEvent, Key, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let mouse = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        let tap = |pos| vec![mouse(pos, true), mouse(pos, false)];
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(31), id: TouchId(id), phase, pos, force: None,
        };
        let wide = Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0));
        let reflow = Rect::from_min_size(egui::Pos2::ZERO, vec2(1210.0, 700.0));
        let narrow = Rect::from_min_size(egui::Pos2::ZERO, vec2(120.0, 130.0));
        let outside = pos2(-10.0, -10.0);
        let quiet = osk::OskInput::default();
        let confirm = osk::OskInput { confirm: true, ..Default::default() };
        let origin = (31.0, 47.0);

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();

        bp.active = true;
        steam_skin_switch::publish_active_skin(&ctx, steam_skin_switch::ActiveSkin::SteamGameMode);
        bp.sync_skin_with_ctx(&ctx);
        bp.open_settings_at(KEYBOARD, 1.0);
        { let rows = bp.scroller("rows"); (rows.pos, rows.target) = origin; }
        let phrase = "Team \u{6362}\u{4f4d} \u{1f469}\u{200d}\u{1f4bb} ".repeat(12);
        let mut before = prefs::synthetic_snapshot(17, 44, &phrase);
        before.slots[1] = "synthetic second".into();
        let mut now = 1.0;
        let mut first_frame = true;
        let mut render = |bp: &mut BigPicture, screen: Rect, owner, begin,
            events: Vec<Event>, nav: osk::OskInput| {
            now += 0.08;
            native_quick_chat_replay::set_owner(app, owner, 3);
            let mut actions = Vec::new();
            let mut first = true;
            let mut frame_error = None;
            let log_first = std::mem::take(&mut first_frame);
            if log_first { eprintln!("quick-chat visit fixture: first frame begin"); }
            let mut output = ctx.run_ui(egui::RawInput {
                focused: true, screen_rect: Some(screen), time: Some(now), events, ..Default::default()
            }, |ui| {
                if !std::mem::take(&mut first) { return; }
                let ctx = ui.ctx();
                let scope = Scope { owner, epoch: 3, visit: bp.page_focus_epoch, viewport: ctx.viewport_id() };
                let observed = if owner == 17 { before.clone() }
                    else { prefs::synthetic_snapshot(owner, 44, "other synthetic owner") };
                write(ctx, refresh_visit(scope, Pass::read(ctx), Some(observed), read(ctx)));
                let mut frame = Frame {
                    app: &mut *app, actions: &mut actions, t: ::ui::Theme::default(),
                    s: scale, view: screen, pad: 24.0, now, x: false, y: false,
                    lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0,
                };
                if super::scope(bp, &frame, ctx) != Some(scope) { frame_error = Some("exact scope"); return; }
                if begin { open(bp, &mut frame, ctx, 0, true); }
                let mut nav = nav;
                for press in input::keyboard(ctx, true) {
                    nav.handle_press(press, true);
                }
                draw_editor(bp, ui, &mut frame, nav, false, false);
            });
            textures.finish(&mut output);
            if log_first { eprintln!("quick-chat visit fixture: first frame consumed"); }
            assert!(frame_error.is_none(), "{frame_error:?}");
            assert!(actions.iter().all(|a| matches!(a, Action::Toast(_))), "Swap must never insert chat");
            (actions.len(), output.shapes)
        };

        let cells = swap_rects(wide, scale).unwrap().1;
        let save = cells[8].center();
        assert_eq!(render(bp, wide, 17, true, vec![], quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, tap(cells[0].center()), quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, tap(cells[1].center()), quiet).0, 0);
        let pair = || read(&ctx).unwrap().draft.unwrap().swap.unwrap().pair();
        assert_eq!(pair(), Some((0, 1)));

        for down in [cells[2].center(), outside] {
            assert_eq!(render(bp, wide, 17, false,
                vec![mouse(down, true), mouse(save, false)], quiet).0, 0);
            assert_eq!(pair(), Some((0, 1)));
        }
        assert_eq!(render(bp, wide, 17, false,
            vec![touch(1, TouchPhase::Start, save), touch(2, TouchPhase::End, save)], quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, vec![touch(1, TouchPhase::Cancel, save)], quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, vec![
            mouse(save, true), Event::PointerMoved(outside), mouse(save, false),
        ], quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, vec![
            mouse(cells[2].center(), true), touch(8, TouchPhase::Start, save),
            mouse(save, false), touch(8, TouchPhase::End, save),
        ], quiet).0, 0);
        assert_eq!(render(bp, wide, 17, false, tap(save), confirm).0, 0);
        assert_eq!(pair(), Some((0, 1)));

        assert_eq!(render(bp, wide, 17, false, vec![mouse(save, true)], quiet).0, 0);
        let new_save = swap_rects(reflow, scale).unwrap().1[8].center();
        assert_eq!(render(bp, reflow, 17, false, vec![mouse(new_save, false)], quiet).0, 0);
        assert_eq!(render(bp, reflow, 17, false, vec![mouse(new_save, true)], quiet).0, 0);
        i18n::set_language(i18n::Lang::SimplifiedChinese);
        assert_eq!(render(bp, reflow, 17, false, vec![mouse(new_save, false)], quiet).0, 0);

        // Both event streams report the same physical tap. Only one can
        // reach the real offline-guarded CAS, and it leaves the draft live.
        assert_eq!(render(bp, reflow, 17, false, vec![
            mouse(new_save, true), touch(3, TouchPhase::Start, new_save),
            mouse(new_save, false), touch(3, TouchPhase::End, new_save), Event::PointerGone,
        ], quiet).0, 1);
        assert_eq!(render(bp, reflow, 17, false, vec![], quiet).0, 0);
        assert_eq!(pair(), Some((0, 1)));
        assert!(read(&ctx).unwrap().current.as_ref() == Some(&before));

        // The preceding touch Save left the real Save cell focused. A
        // terminal packet from a retired phrase must not reach the writer,
        // whether the competing confirmation is a fresh A or physical Enter.
        let key = |pressed| Event::Key {
            key: Key::Enter, physical_key: Some(Key::Enter), pressed, repeat: false,
            modifiers: Modifiers::NONE,
        };
        let terminal = || vec![Event::Ime(ImeEvent::Commit(phrase.clone())), Event::Text(phrase.clone())];
        let focus = || read(&ctx).unwrap().draft.unwrap().swap.unwrap().focus;
        let attempts = prefs::denied_save_attempts();
        assert_eq!(focus(), 8);
        let mut a = osk::OskInput::default();
        a.handle_press(input::Press::A, false);
        assert_eq!(render(bp, reflow, 17, false, terminal(), a).0, 0);
        let mut enter = terminal();
        enter.push(key(true));
        assert_eq!(render(bp, reflow, 17, false, enter, quiet).0, 0);
        assert_eq!((pair(), focus()), (Some((0, 1)), 8));
        assert_eq!(prefs::denied_save_attempts(), attempts);
        assert_eq!(render(bp, reflow, 17, false, vec![key(false)], quiet).0, 0);
        assert_eq!(render(bp, reflow, 17, false, vec![key(true)], quiet).0, 0,
            "keyboard Enter maps to the text-editor shortcut, not Swap Save");
        assert_eq!(render(bp, reflow, 17, false, vec![key(false)], quiet).0, 0);
        assert_eq!(render(bp, reflow, 17, false, vec![], a).0, 1);
        assert_eq!(prefs::denied_save_attempts(), attempts + 1, "fresh controller A reaches the real writer once");

        let mut back = a;
        back.handle_press(input::Press::B, false);
        let mut late = terminal();
        late.push(key(false));
        assert_eq!(render(bp, reflow, 17, false, late, back).0, 0);
        assert!(read(&ctx).is_some_and(|v| v.draft.is_none() && v.parked.is_some()
            && v.current.as_ref() == Some(&before)));
        assert_eq!(bp.focus.current, Some(swap_id()));
        { let rows = bp.scroller("rows"); assert_eq!((rows.pos, rows.target), origin); }
        assert_eq!(prefs::denied_save_attempts(), attempts + 1, "Back wins over simultaneous A");
        assert_eq!(render(bp, reflow, 17, true, vec![], quiet).0, 0);
        assert_eq!(pair(), Some((0, 1)), "same-visit re-entry keeps the unsaved pair");

        assert!(swap_rects(narrow, scale).is_none());
        let cancel = narrow.center();
        let (_, shapes) = render(bp, narrow, 17, false, vec![], quiet);
        assert!(shapes.iter().any(|s| matches!(&s.shape,
            egui::Shape::Text(text) if text.galley.job.text == t!("Cancel"))));
        assert_eq!(render(bp, narrow, 17, false,
            vec![mouse(outside, true), mouse(cancel, false)], quiet).0, 0);
        assert_eq!(pair(), Some((0, 1)));
        assert_eq!(render(bp, narrow, 17, false, vec![touch(4, TouchPhase::Start, cancel)], quiet).0, 0);
        assert_eq!(render(bp, narrow, 17, false, vec![touch(4, TouchPhase::End, cancel)], quiet).0, 0);
        assert!(read(&ctx).unwrap().draft.is_none());
        assert_eq!(bp.focus.current, Some(swap_id()));
        let rows = bp.scroller("rows");
        assert_eq!((rows.pos, rows.target), origin);

        render(bp, wide, 17, true, vec![], quiet);
        render(bp, wide, 17, false, tap(cells[0].center()), quiet);
        render(bp, wide, 17, false, tap(cells[1].center()), quiet);
        render(bp, wide, 17, false, vec![mouse(save, true)], quiet);
        assert_eq!(render(bp, wide, 18, false, vec![mouse(save, false)], quiet).0, 0);
        assert!(read(&ctx).unwrap().draft.is_none(), "a prior owner's gesture cannot survive a handoff");
    }

    #[test]
    fn w52_fixed_quick_chat_swap_touch_and_controller_require_fresh_visible_gesture() {
        let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(640.0,360.0));
        let (_,cells)=swap_rects(screen,1.42*1.5).unwrap();
        let mut edit=SwapEdit::default();
        let nav=osk::OskInput{confirm:true,..Default::default()};
        use egui::{Event, Modifiers, PointerButton};
        let none = &[];
        let language = i18n::Lang::English;
        let edge = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        assert_eq!(edit.input(1,cells,language,false,false,nav,none,false),None);
        assert_eq!(edit.input(2,cells,language,true,true,nav,none,false),Some(0));
        edit.choose(0);
        let right=osk::OskInput{dir:Some(crate::bigpicture::focus::Dir::Right),confirm:true,..Default::default()};
        assert_eq!(edit.input(3,cells,language,true,true,right,none,false),None);
        assert_eq!(edit.input(4,cells,language,true,true,nav,none,false),Some(1));
        edit.choose(1);
        assert_eq!(edit.pair(),Some((0,1)));
        let quiet=osk::OskInput::default();
        let a=cells[8].center();
        assert_eq!(edit.input(5,cells,language,true,true,quiet,&[edge(a,true)],true),None);
        let (_,moved)=swap_rects(screen.translate(vec2(8.0,0.0)),1.42*1.5).unwrap();
        assert_eq!(edit.input(6,moved,language,true,true,quiet,&[edge(a,false)],false),None);
        let b=moved[9].center();
        assert_eq!(edit.input(7,moved,language,true,true,quiet,&[edge(b,true)],true),None);
        assert_eq!(edit.input(8,moved,language,true,true,quiet,&[edge(b,false)],false),Some(9));
        assert_eq!(edit.input(8,moved,language,true,true,nav,none,false),None);
        let disabled=moved[8].center();
        assert_eq!(edit.input(9,moved,language,true,false,quiet,&[edge(disabled,true)],true),None);
        assert_eq!(edit.input(10,moved,language,true,true,quiet,&[edge(disabled,false)],false),None);
        assert!(swap_rects(Rect::from_min_size(pos2(0.0,0.0),vec2(60.0,45.0)),2.0).is_none());
    }

    #[test]
    fn m55n_quick_chat_pinyin_back_next_editor_and_fresh_touch() {
        use egui::{Event, ImeEvent, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};

        let preedit = |s: &str| Event::Ime(ImeEvent::Preedit {
            text: s.into(), active_range_chars: None,
        });
        let commit = |s: &str| Event::Ime(ImeEvent::Commit(s.into()));
        let mouse = |pos, pressed| Event::PointerButton {
            pos, pressed, button: PointerButton::Primary, modifiers: Modifiers::NONE,
        };
        let touch = |id, phase, pos| Event::Touch {
            device_id: TouchDeviceId(37), id: TouchId(id), phase, pos, force: None,
        };
        for ime_first in [true, false] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 600.0));
            let (_, cells) = swap_rects(screen, 1.5).unwrap();
            let save = cells[8].center();
            let mut frame_at = 0.0;
            let mut frame = |events: Vec<Event>, run: &mut dyn FnMut(&egui::Context)| {
                frame_at += 0.15;
                let mut first = true;
                let mut out = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(frame_at),
                    events, ..Default::default()
                }, |ui| {
                    if std::mem::take(&mut first) { run(ui.ctx()); }
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            };
            let mut first_editor = DraftTextInput::default();
            frame(vec![preedit("ni")], &mut |ctx| {
                let now = ctx.cumulative_frame_nr();
                assert!(first_editor.pending_preedit_before_back(ctx));
                assert_eq!(back_disposition(now, None, true, false), BackDisposition::ClearPreedit);
                let (text, blocked) = first_editor.take_native_ime(ctx, false);
                assert!(blocked && text.is_empty() && !first_editor.composing());
                assert_eq!(
                    back_disposition(now, Some(now), false, false),
                    BackDisposition::AlreadyConsumed,
                );
            });
            frame(vec![], &mut |ctx| {
                assert_eq!(
                    back_disposition(ctx.cumulative_frame_nr(), None, false, false),
                    BackDisposition::Close,
                );
                assert!(first_editor.take_native_ime(ctx, false).0.is_empty());
            });

            let mut swap_ime = DraftTextInput::default();
            let mut edit = SwapEdit::default();
            edit.choose(1);
            edit.choose(4);
            let quiet = osk::OskInput::default();
            let mut select = |ctx: &egui::Context| {
                let draining = swap_native_ime_draining(ctx, &mut swap_ime, false);
                swap_input(ctx, &mut edit, ctx.cumulative_frame_nr(), cells, !draining, true, quiet)
            };
            frame(vec![], &mut |ctx| assert_eq!(select(ctx), None)); // paint owned geometry
            let tap = |id| vec![
                mouse(save, true), touch(id, TouchPhase::Start, save),
                mouse(save, false), touch(id, TouchPhase::End, save), Event::PointerGone,
            ];
            let mut packet = tap(1);
            let retired = "\u{4f60}";
            let tail = if ime_first {
                vec![commit(retired), Event::Text(retired.into())]
            } else {
                vec![Event::Text(retired.into()), commit(retired)]
            };
            if ime_first { packet.splice(0..0, tail); } else { packet.extend(tail); }
            frame(packet, &mut |ctx| {
                assert_eq!(select(ctx), None, "old composition must not confirm the next surface");
                assert!(!ctx.input(|i| i.events.iter().any(|e| matches!(e, Event::Ime(_) | Event::Text(_)))));
            });
            frame(tap(2), &mut |ctx| assert_eq!(select(ctx), Some(8), "fresh touch confirms once"));
            frame(vec![], &mut |ctx| assert_eq!(select(ctx), None, "no replay"));
            assert_eq!(edit.pair(), Some((1, 4)));

            let mut next_editor = DraftTextInput::default();
            frame(vec![preedit("hao")], &mut |ctx| {
                assert!(next_editor.take_native_ime(ctx, true).0.is_empty());
                assert!(next_editor.composing());
            });
            let fresh = "\u{597d}";
            frame(vec![commit(fresh), Event::Text(fresh.into())], &mut |ctx| {
                assert_eq!(next_editor.take_native_ime(ctx, true), (fresh.to_owned(), true));
                assert!(!next_editor.composing());
            });
        }
    }


    #[test]
    fn w53_m57m_preedit_back_replays_only_the_committed_matching_draft() {
        use egui::{Event, ImeEvent, Key, Modifiers};

        native_quick_chat_replay::with_native_fixture(BigPicture::default, |bp| {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 600.0));
            crate::bigpicture::steam_skin_switch::publish_active_skin(
                &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
            bp.active = true;
            bp.sync_skin_with_ctx(&ctx);
            bp.open_settings_at(KEYBOARD, 1.0);
            let scope = Scope {
                owner: 17, epoch: 3, visit: bp.page_focus_epoch,
                viewport: egui::ViewportId::ROOT,
            };
            let before = prefs::synthetic_snapshot(scope.owner, 41, "saved");
            let changed = prefs::synthetic_snapshot(scope.owner, 42, "new revision");
            let text = "\u{51c6}\u{5907}\u{597d}";
            let retired = "\u{4f60}";
            let origin = (13.0, 29.0);
            let save_attempts = prefs::denied_save_attempts();
            let commit = || Event::Ime(ImeEvent::Commit(retired.into()));
            let echo = || Event::Text(retired.into());
            let enter = |repeat| Event::Key {
                key: Key::Enter, physical_key: Some(Key::Enter), pressed: true,
                repeat, modifiers: Modifiers::NONE,
            };
            let mut now = 1.0;
            let mut frame = |events: Vec<Event>, run: &mut dyn FnMut(&egui::Context)| {
                now += 0.15;
                let mut first = true;
                let mut output = ctx.run_ui(egui::RawInput {
                    focused: true, screen_rect: Some(screen), time: Some(now), events,
                    ..Default::default()
                }, |ui| {
                    if std::mem::take(&mut first) { run(ui.ctx()); }
                });
                textures.finish(&mut output);
            };

            frame(vec![], &mut |ctx| {
                let pass = Pass::read(ctx);
                let mut visit = refresh_visit(scope, pass, Some(before.clone()), None);
                visit.draft = Some(Draft {
                    slot: 7, return_scroll: origin, before: before.clone(), text: text.into(),
                    keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
                    opened_frame: pass.frame, preedit_back_frame: None,
                    native_ime: Default::default(), ime_offered: Some(pass.frame),
                    pending_save: None, failed: false, swap: None,
                });
                write(ctx, visit);
            });

            let mut first = (false, false, false, false);
            frame(vec![
                Event::Ime(ImeEvent::Preedit { text: "ni".into(), active_range_chars: None }),
                commit(), echo(), enter(false),
            ], &mut |ctx| {
                write(ctx, refresh_visit(scope, Pass::read(ctx), Some(before.clone()), read(ctx)));
                first.0 = consume_back(bp, ctx);
                first.1 = preedit_back_this_frame(bp, ctx);
                first.2 = consume_back(bp, ctx); // editor and ROOT observe the same B
                first.3 = !ctx.input(|input| input.events.iter().any(
                    |event| matches!(event, Event::Text(_) | Event::Ime(_))
                ));
            });
            assert_eq!(first, (true, true, true, true));
            let kept = read(&ctx).unwrap();
            assert!(kept.parked.is_none(), "the first edge must not close or park");
            let draft = kept.draft.expect("same-frame duplicate must retain the editor");
            assert_eq!((draft.slot, draft.text.as_str(), draft.return_scroll), (7, text, origin));
            assert!(!draft.native_ime.composing() && draft.pending_save.is_none());

            let mut second = (false, false);
            frame(vec![echo(), commit(), enter(true)], &mut |ctx| {
                write(ctx, refresh_visit(scope, Pass::read(ctx), Some(before.clone()), read(ctx)));
                second.0 = consume_back(bp, ctx); // independent second edge; old terminal arrives late
                second.1 = !ctx.input(|input| input.events.iter().any(
                    |event| matches!(event, Event::Text(_) | Event::Ime(_))
                ));
            });
            assert_eq!(second, (true, true));
            let closed = read(&ctx).unwrap();
            assert!(closed.draft.is_none());
            assert_eq!(bp.focus.current, Some(field_id(7)));
            assert_eq!(bp.preferred, Some(field_id(7)));
            assert_eq!(bp.settings.last_focus, Some(field_id(7)));
            let rows = bp.scroller("rows");
            assert_eq!((rows.pos, rows.target), origin);
            let next_pass = Pass { frame: closed.pass.frame + 1, pass: closed.pass.pass + 1 };
            let mut revised = refresh_visit(scope, next_pass, Some(changed.clone()), Some(closed.clone()));
            assert!(revised.parked.is_none(), "a superseded snapshot must be retired");
            assert!(revised.take_parked(7, false, &changed).is_none(), "old readback cannot reopen");
            let mut next = refresh_visit(scope, next_pass, Some(before.clone()), Some(closed));
            assert!(next.take_parked(6, false, &before).is_none(), "other numbered field stays clean");
            assert_eq!(next.take_parked(7, false, &before).unwrap().text, text);
            assert!(next.take_parked(7, false, &before).is_none(), "no second use");
            assert_eq!(prefs::denied_save_attempts(), save_attempts);
        });
    }

    #[test]
    fn w52_fixed_quick_chat_swap_same_snapshot_only() {
        let scope=Scope{owner:7,epoch:3,visit:8,viewport:egui::ViewportId::ROOT};
        let mut before=prefs::synthetic_snapshot(7,1,"original");
        before.slots[7]="last".into();
        let mut edit=SwapEdit::default();
        edit.choose(0); edit.choose(7);
        let draft=Draft{slot:0,return_scroll:(320.0,340.0),before:before.clone(),text:before.slots[0].clone(),
            keyboard:Arc::new(Mutex::new(osk::OskState::local_draft())),opened_frame:0,
            preedit_back_frame:None,native_ime:Default::default(),ime_offered:None,pending_save:None,failed:false,swap:Some(edit.clone())};
        let mut visit=refresh_visit(scope,Pass{frame:1,pass:1},Some(before.clone()),None);
        assert_eq!(save_swap(&visit,&draft,&edit).unwrap_err().kind(),std::io::ErrorKind::PermissionDenied);
        visit.current=None;
        assert_eq!(save_swap(&visit,&draft,&edit).unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
        visit.current=Some(prefs::synthetic_snapshot(7,2,"newer"));
        assert_eq!(save_swap(&visit,&draft,&edit).unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
        visit.current=Some(before);
        visit.changed=true;
        assert_eq!(save_swap(&visit,&draft,&edit).unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
        let mut scroll=crate::bigpicture::focus::Scroller::default();
        restore_rows(&mut scroll,draft.return_scroll);
        assert_eq!((scroll.pos,scroll.target),(320.0,340.0));
    }
    #[test]
    fn quick_chat_back_parks_only_on_same_live_visit_and_before_image() {
        let scope = Scope { owner: 7, epoch: 3, visit: 9, viewport: egui::ViewportId::ROOT };
        let before = prefs::synthetic_snapshot(scope.owner, 41, "synthetic original");
        let newer = prefs::synthetic_snapshot(scope.owner, 42, "synthetic newer");
        let pass = |frame| Pass { frame, pass: frame };
        let phrase = "a\u{5408}\u{1f469}\u{200d}\u{1f4bb}e\u{301}".repeat(36);
        for text in [phrase.as_str(), ""] {
            let draft = Draft {
                slot: 7, return_scroll: (235.0, 241.0), before: before.clone(),
                text: text.to_owned(), keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
                opened_frame: 0, preedit_back_frame: None, native_ime: Default::default(), ime_offered: None, pending_save: None, failed: false, swap: None,
            };
            let mut visit = refresh_visit(scope, pass(1), Some(before.clone()), None);
            visit.park_on_back(&draft, false);
            assert!(visit.draft.is_none());
            let mut pending = refresh_visit(scope, pass(2), None, Some(visit.clone()));
            assert!(pending.take_parked(7, false, &before).is_none());
            let mut same = refresh_visit(scope, pass(3), Some(before.clone()), Some(pending));
            assert!(same.take_parked(6, false, &before).is_none());
            assert!(same.take_parked(7, true, &before).is_none());
            assert_eq!(same.take_parked(7, false, &before).unwrap().text, text);
            assert!(same.take_parked(7, false, &before).is_none());

            let mut changed = refresh_visit(scope, pass(2), Some(newer.clone()), Some(visit.clone()));
            assert!(changed.take_parked(7, false, &newer).is_none());
            assert!(refresh_visit(scope, pass(3), Some(before.clone()), Some(changed)).parked.is_none());
            for other in [Scope { owner: 8, ..scope }, Scope { epoch: 4, ..scope },
                          Scope { visit: 10, ..scope }] {
                assert!(refresh_visit(other, pass(2), None, Some(visit.clone())).parked.is_none());
            }
            assert!(refresh_visit(scope, pass(3), None, Some(visit.clone())).parked.is_none());
            visit.park_on_back(&draft, true);
            assert!(visit.parked.is_none());
        }
    }

    #[test]
    fn quick_chat_back_preserves_ordinals_but_not_swap_gesture() {
        let scope = Scope { owner: 7, epoch: 3, visit: 9, viewport: egui::ViewportId::ROOT };
        let before = prefs::synthetic_snapshot(scope.owner, 41, "duplicate");
        let mut visit = refresh_visit(scope, Pass { frame: 10, pass: 10 }, Some(before.clone()), None);
        let draft = Draft {
            slot: 0, return_scroll: (0.0, 0.0), before: before.clone(),
            text: before.slots[0].clone(), keyboard: Arc::new(Mutex::new(osk::OskState::local_draft())),
            opened_frame: 4, preedit_back_frame: None, native_ime: Default::default(), ime_offered: None, pending_save: None, failed: false,
            swap: Some(SwapEdit {
                first: Some(7), second: Some(1), focus: 8,
                painted: Some((10, [Rect::NOTHING; 10], i18n::Lang::English)),
                press: Some(SwapPress { contact: SwapContact::Mouse, target: 8, projected: false }),
            }),
        };
        visit.park_on_back(&draft, false);
        let mut same = refresh_visit(scope, Pass { frame: 11, pass: 11 }, Some(before.clone()), Some(visit));
        let restored = same.take_parked(0, true, &before).unwrap().swap.unwrap();
        assert_eq!(restored.pair(), Some((7, 1)));
        assert_eq!(restored.focus, 8);
        assert!(restored.painted.is_none() && restored.press.is_none());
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
