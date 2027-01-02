//! Read-only native community reader, entered from Game Detail or the current
//! running game's visible Guides row. The host owns the return stack.
use super::super::{input::Press, menu::RunningGuidesOrigin, nav_sound, osk};
use super::{BigPicture, Frame, Page, Place};
use super::community_news::{ReaderRowsPaint, reader_pointer_edges};
use crate::builtin::hub::{self, HubTab, HubView, Io, ReaderAdmission, ReaderChoice, ReaderUpdate, ReaderVisit, View};
use client::{Command, hub::Request};
use egui::{Id, Rect, Ui};
use i18n::t;
use model::AppId;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering::Relaxed},
};
use ui::widgets as w;

pub(in crate::bigpicture) const ROUTE: &str = "bp-native-hub-reader";
static VISITS: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Hub,
    Guides,
    Discussions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Visit {
    app: AppId,
    target: Target,
    generation: u64,
    token: u64,
    running: bool,
}

impl Visit {
    fn arg(self) -> String {
        let tab = match self.target {
            Target::Hub => "hub",
            Target::Guides => "guides",
            Target::Discussions => "discussions",
        };
        let suffix = if self.running { "/running" } else { "" };
        format!("{}/{tab}/{}/{}{suffix}", self.app, self.generation, self.token)
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut p = raw.split('/');
        let app = p.next()?.parse::<AppId>().ok().filter(|i| *i != 0)?;
        let target = match p.next()? {
            "hub" => Target::Hub,
            "guides" => Target::Guides,
            "discussions" => Target::Discussions,
            _ => return None,
        };
        let generation = p.next()?.parse().ok()?;
        let token = p.next()?.parse::<u64>().ok().filter(|i| *i != 0)?;
        let running = match p.next() {
            None => false,
            Some("running") if target == Target::Guides && generation != 0 => true,
            _ => return None,
        };
        p.next().is_none().then_some(Self { app, target, generation, token, running })
    }

    fn initial(self) -> View {
        match self.target {
            Target::Hub => View::Hub {
                app: self.app,
                tab: HubTab::All,
            },
            Target::Guides => View::Guides(self.app),
            Target::Discussions => View::Forum {
                app: self.app,
                forum: String::new(),
            },
        }
    }

    fn key(self) -> ReaderVisit {
        ReaderVisit {
            app: self.app,
            generation: self.generation,
            token: self.token,
        }
    }

    fn active(self, bp: &BigPicture) -> bool {
        page_visit(bp) == Some(self)
    }

    fn allows(self, view: &View) -> bool {
        match view {
            View::Hub {
                app,
                tab: HubTab::All | HubTab::Guides | HubTab::Discussions,
            }
            | View::Guides(app)
            | View::Forum { app, .. } => *app == self.app,
            View::Thread(url) => {
                url.starts_with(&format!("https://steamcommunity.com/app/{}/", self.app))
            }
            View::Item(id) => *id != 0, // Opened only from a guide list; the renderer also rechecks the selected entry.
            _ => false,
        }
    }
}

pub(super) fn open(bp: &mut BigPicture, f: &mut Frame, id: AppId, target: Target) {
    if id == 0 || bp.page() != Page::Game(id) {
        return;
    }
    let entry=super::detail_community_reader_entry(&f.app.state,f.app.demo,id,false);
    let super::DetailCommunityEntry::Ready{generation,..}=entry else{
        if let Some(reason)=entry.reason(){f.actions.push(extensions::Action::Toast(reason.into()));}
        return;
    };
    let visit = Visit {
        app: id,
        target,
        generation,
        token: VISITS.fetch_add(1, Relaxed),
        running: false,
    };
    bp.open(Page::Embedded(ROUTE.into(), Some(visit.arg())), f.now);
}

#[derive(Clone, Copy)]
struct RunningVisit {
    visit: Visit,
    origin: RunningGuidesOrigin,
    viewport: egui::ViewportId,
    opened_frame: u64,
    // Once the reader ticket expires it is never authorized again, even
    // if reconnection reports the same generation. Only Back may use it.
    revoked: bool,
}

fn reader_slot(visit:Visit,viewport:egui::ViewportId) -> Id {
    // Preserve the existing running-menu bridge between its input host and
    // native sheet; ordinary launcher readers are actual viewport-local.
    if visit.running{Id::new(ROUTE)}else{Id::new((ROUTE,"reader",viewport))}
}
fn running_slot() -> Id { Id::new((ROUTE, "running-origin")) }
fn edges_slot() -> Id { Id::new((ROUTE, "running-input")) }

// Input deliberately shares the running slots with the native sheet. Paint
// must not retire those slots from a stale page or a non-source viewport.
fn running_paint_is_current(
    visit: Visit,
    active: Option<Visit>,
    viewport: egui::ViewportId,
    source: Option<(Visit, egui::ViewportId)>,
) -> bool {
    active == Some(visit) && source.is_none_or(|key| key == (visit, viewport))
}

pub(in crate::bigpicture) fn open_from_running(
    bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId, origin: RunningGuidesOrigin,
) -> bool {
    if origin.app() != id || !origin.source_current(bp, ui, f) {
        return false;
    }
    let visit = Visit {
        app: id,
        target: Target::Guides,
        generation: origin.generation(),
        token: VISITS.fetch_add(1, Relaxed),
        running: true,
    };
    bp.open(Page::Embedded(ROUTE.into(), Some(visit.arg())), f.now);
    if !visit.active(bp) || !origin.reader_current(bp, ui, f) {
        return false;
    }
    let ctx = ui.ctx();
    let opened_frame = ctx.cumulative_frame_nr();
    let viewport = ctx.viewport_id();
    let slot=reader_slot(visit,viewport);
    ctx.data_mut(|d| {
        d.remove::<Arc<Mutex<Reader>>>(slot);
        d.remove::<RunningEdges>(edges_slot());
        d.insert_temp(running_slot(), RunningVisit {
            visit, origin, viewport, opened_frame, revoked: false,
        });
    });
    ctx.request_repaint();
    true
}

#[derive(Clone)]
struct RunningEdges {
    visit: Visit,
    frame: u64,
    presses: Vec<(Press, bool)>,
    interrupted: bool,
}

struct Reader {
    visit: Visit,
    owner: model::SteamId,
    revision:u64,
    actions:Option<ReaderRowsPaint>,
    view: HubView,
    keyboard: Option<osk::OskState>,
    keyboard_input: Option<(u64, osk::OskInput)>,
    blocked_frame: Option<u64>,
    painted_frame: Option<u64>,
    requested_focus: Option<Id>,
    wait_pointer_up: bool,
}

fn page_visit(bp: &BigPicture) -> Option<Visit> {
    if let Page::Embedded(route, Some(arg)) = bp.page()
        && route == ROUTE
    {
        return Visit::parse(&arg);
    }
    None
}

fn restore_focus(bp: &mut BigPicture, target: Option<Id>) {
    bp.focus.current = target;
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
}

fn forum_breadcrumb_origin(stack: &[View]) -> Option<&View> {
    match stack {
        [.., previous @ (View::Forum { .. } | View::Hub { tab: HubTab::Discussions, .. }), View::Thread(_)] => {
            Some(previous)
        }
        _ => None,
    }
}

fn apply_choice(view: &mut HubView, visit: Visit, choice: ReaderChoice) -> ReaderUpdate {
    let origin = forum_breadcrumb_origin(&view.stack).cloned();
    let mut go_back = false;
    let mut update = view.apply_reader_choice(visit.key(), choice, |target| {
        let allowed = visit.allows(target);
        go_back = allowed && origin.as_ref() == Some(target);
        allowed && !go_back
    });
    if go_back && let Some(anchor) = view.reader_back() {
        // The native thread breadcrumb is a return to the actual parent.
        // Push would lose the topic anchor and make the next Back reopen it.
        update.focus = Some(anchor);
        update.retire_requests = true;
    }
    update
}

fn reader_confirm_visible(bounds: Rect, interact: Rect, clip: Rect) -> bool {
    bounds.is_finite() && bounds.is_positive() && clip.is_finite()
        && clip.contains_rect(bounds) && interact.contains_rect(bounds)
}

fn reader_pointer_replaces_anchor(
    pending: Option<Id>, row: Id, bounds: Rect, stable: bool, down: Option<egui::Pos2>,
) -> bool {
    pending.is_some_and(|anchor| anchor != row) && stable
        && down.is_some_and(|pos| bounds.contains(pos))
}

// A drag belongs to the scroll area that was visible when it began. Keep its
// release from acting on the breadcrumb/list freshly revealed by Back.
fn reader_pointer_busy(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.pointer.primary_down()
        || i.pointer.button_released(egui::PointerButton::Primary))
}

fn reader_pointer_ready(wait_up: &mut bool, visible: bool, busy: bool) -> bool {
    if !visible {
        *wait_up = true;
        return false;
    }
    if *wait_up && busy {
        return false;
    }
    *wait_up = false;
    true
}

fn cancel_edge(presses: &[(Press, bool)], escape: bool) -> bool {
    escape || presses.iter().any(|&(press, _)| press == Press::B)
}

fn retain_after_back(presses: &mut Vec<(Press, bool)>, allow_root_back: bool) {
    let mut allow_root_back = allow_root_back;
    presses.retain(|&(press, _)| match press {
        Press::B => std::mem::take(&mut allow_root_back),
        Press::A
        | Press::Move(_)
        | Press::ToggleOsk
        | Press::X
        | Press::Y
        | Press::Lb
        | Press::Rb
        | Press::Lt
        | Press::Rt
        | Press::L3
        | Press::Scroll(_) => false,
        _ => true,
    });
}

/// Call before the host's global input dispatch, only while this page owns input.
/// Returns true when an uncaught root Back remains for the host stack.
pub(in crate::bigpicture) fn route_input(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    presses: &mut Vec<(Press, bool)>,
) -> bool {
    let Some(visit) = page_visit(bp) else {
        return false;
    };
    let slot=reader_slot(visit,ctx.viewport_id());
    let reader = ctx.data(|d| d.get_temp::<Arc<Mutex<Reader>>>(slot));
    if visit.running {
        // An expired draw retires the origin and never runs reader_input.
        // Leave exactly one Back for the host stack on the next input pass.
        // Never recreate the revoked running menu or forward an old selection.
        if !ctx.data(|d| d.get_temp::<RunningVisit>(running_slot()))
            .is_some_and(|running| running.visit == visit)
        {
            let back = cancel_edge(presses, false) && !reader_pointer_busy(ctx)
                && !presses.iter().any(|(p, _)| matches!(p, Press::Guide | Press::Start | Press::QuickAccess));
            retain_after_back(presses, back);
            return back;
        }
        route_running_input(visit, ctx, presses, reader.as_ref(), bp.in_game());
        return false;
    }
    let Some(reader) = reader else {
        let back = cancel_edge(presses, false);
        retain_after_back(presses,back);
        return back;
    };
    let Ok(mut reader) = reader.lock() else {
        let back=cancel_edge(presses,false);
        retain_after_back(presses,back);
        return back;
    };
    if reader.visit != visit {
        let back=cancel_edge(presses,false);
        retain_after_back(presses,back);
        return back;
    }
    // Ordinary native detail readers own their own inner ScrollArea too.
    // ROOT's scroller is clamped at view.height for this route; forwarding
    // these wheel steps to ROOT would make long text unreachable by stick.
    let frame=ctx.cumulative_frame_nr();
    let scroll=if reader.keyboard.is_none() && reader.blocked_frame!=Some(frame) {
        native_reader_scroll(presses,1.0)
    }else{0.0};
    let root_back=reader_input(bp,ctx,presses,&mut reader);
    if !root_back && reader.blocked_frame!=Some(frame) && scroll!=0.0 {
        keep_detail_scroll(ctx,visit,frame,scroll);
    }
    presses.retain(|(p,_)|!matches!(p,Press::Scroll(_)));
    if root_back {
        drop(reader);
        let scroll_slot=detail_scroll_slot(ctx.viewport_id());
        ctx.data_mut(|d|{
            d.remove::<Arc<Mutex<Reader>>>(slot);
            d.remove::<DetailScroll>(scroll_slot);
        });
    }
    root_back
}

#[derive(Clone, Copy)]
struct DetailScroll {
    visit:Visit,
    frame:u64,
    units:f32,
}

fn detail_scroll_slot(viewport:egui::ViewportId)->Id {Id::new((ROUTE,"detail-scroll",viewport))}

fn keep_detail_scroll(ctx:&egui::Context,visit:Visit,frame:u64,units:f32) {
    if visit.running || !units.is_finite() || units==0.0{return;}
    let key=detail_scroll_slot(ctx.viewport_id());
    ctx.data_mut(|d|{
        // The same retained frame cannot enqueue a second wheel edge.
        if !d.get_temp::<DetailScroll>(key).is_some_and(|v|v.visit==visit && v.frame==frame) {
            d.insert_temp(key,DetailScroll{visit,frame,units});
        }
    });
}

fn take_detail_scroll(ctx:&egui::Context,visit:Visit,frame:u64,scale:f32)->f32 {
    let key=detail_scroll_slot(ctx.viewport_id());
    let edge=ctx.data_mut(|d|{
        let edge=d.get_temp::<DetailScroll>(key);
        d.remove::<DetailScroll>(key);
        edge
    });
    if visit.running || !scale.is_finite() || scale<=0.0{return 0.0;}
    edge.filter(|v|v.visit==visit && v.frame==frame)
        .map_or(0.0,|v|v.units*scale)
}

fn take_running_edges(ctx: &egui::Context, visit: Visit, frame: u64) -> Option<RunningEdges> {
    ctx.data_mut(|d| {
        let edges = d.get_temp::<RunningEdges>(edges_slot());
        d.remove::<RunningEdges>(edges_slot());
        edges.filter(|e| e.visit == visit && e.frame == frame)
    })
}

fn native_reader_scroll(presses: &[(Press, bool)], scale: f32) -> f32 {
    let mut delta = 0.0;
    for (press, _) in presses {
        let Press::Scroll(step) = press else { return 0.0 };
        delta -= f32::from(*step) * 110.0 * scale;
    }
    delta
}

// A covered, discarded or Back-blocked paint cannot consume the semantic
// return witness. HubView also consumes the saved scroll only from a live
// list. Defer a transient missing/empty receipt until the same visible visit.
fn retire_reader_list_return(live: bool, discard: impl FnOnce() -> bool) -> bool {
    live && discard()
}

// Reject the contact that straddles a definitively retired return witness.
// Its release may still be geometrically stable over a header button. Fence
// only pointer admission; this must not discard deliberate scrolling or
// require a second update to the HubView's return lifecycle.
fn reader_return_pointer_edges(
    retired: bool,
    down: Option<egui::Pos2>,
    held: bool,
    release: bool,
    wait_up: &mut bool,
) -> (Option<egui::Pos2>, bool, bool) {
    if retired && (down.is_some() || held || release) {
        *wait_up = true;
        (None, false, false)
    } else {
        (down, held, release)
    }
}

// The frame which retires a missing anchor may still carry an A addressed to
// the previous focus. Drain that edge and keep it exclusive over a coincident
// pointer; only a new confirm on the witnessed list can open another row.
fn reader_confirm_edge(pressed: bool, focus: Option<Id>, retired: bool) -> (Option<Id>, bool) {
    let edge = pressed.then_some(focus).flatten();
    (if retired { None } else { edge }, edge.is_some())
}

// A deliberate scroll can take over from a return anchor that never came
// back (for example, a refreshed guide list is now an error page). Keep the
// anchor until the same body has actually painted and no other input owns it.
fn admit_running_scroll(
    delta: f32, body_input: bool, uninterrupted: bool, pointer_busy: bool,
    focus_moved: bool, requested_focus: &mut Option<Id>,
) -> f32 {
    if !body_input || !uninterrupted || pointer_busy || focus_moved
        || !delta.is_finite() || delta == 0.0
    {
        return 0.0;
    }
    *requested_focus = None;
    delta
}

fn route_running_input(
    visit: Visit, ctx: &egui::Context, presses: &mut Vec<(Press, bool)>,
    reader: Option<&Arc<Mutex<Reader>>>, native_sheet: bool,
) {
    let frame = ctx.cumulative_frame_nr();
    let keyboard = reader.and_then(|r| r.lock().ok())
        .is_some_and(|r| r.visit == visit && r.keyboard.is_some());
    let mut incoming = presses.clone();
    let interrupted = fence_running_presses(presses, keyboard);
    // The native sheet runs its own frame without ROOT's feed_input.
    // Its copy in RunningEdges is the sole owner of this wheel step.
    if native_sheet {
        presses.retain(|(p, _)| !matches!(p, Press::Scroll(_)));
    }
    if incoming.iter().any(|(press, _)| matches!(press, Press::Move(_))) {
        incoming.retain(|(press, _)| *press != Press::A);
    }
    ctx.data_mut(|d| {
        let mut edges = d.get_temp::<RunningEdges>(edges_slot())
            .filter(|e| e.visit == visit && e.frame == frame)
            .unwrap_or(RunningEdges { visit, frame, presses: Vec::new(), interrupted: false });
        edges.presses.extend(incoming);
        edges.interrupted |= interrupted;
        d.insert_temp(edges_slot(), edges);
    });
}

fn fence_running_presses(presses: &mut Vec<(Press, bool)>, keyboard: bool) -> bool {
    let interrupted = presses.iter().any(|(p, _)| matches!(p, Press::Guide | Press::Start | Press::QuickAccess));
    let moved = presses.iter().any(|(p, _)| matches!(p, Press::Move(_)));
    if interrupted || keyboard || cancel_edge(presses, false) {
        retain_after_back(presses, false);
    } else {
        presses.retain(|(p, _)| !matches!(p, Press::ToggleOsk) && (!moved || *p != Press::A));
    }
    interrupted
}

// Used directly by the detail entry; for a running entry only a live draw
// may call it, after validating the owner/app/login/playing revision again.
fn reader_input(
    bp: &mut BigPicture, ctx: &egui::Context, presses: &mut Vec<(Press, bool)>, reader: &mut Reader,
) -> bool {
    let frame = ctx.cumulative_frame_nr();
    if reader.blocked_frame == Some(frame) {
        retain_after_back(presses, false);
        return false;
    }
    let escape = reader.view.reader_is_editing() && ctx.input(|i| i.events.iter().any(|e| {
        matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())
    }));
    if cancel_edge(presses, escape) {
        if reader_pointer_busy(ctx) {
            ctx.stop_dragging();
            reader.wait_pointer_up = true;
        }
        let handled = if reader.keyboard.take().is_some() {
            reader.view.reader_search_refocus();
            true
        } else if let Some(anchor) = reader.view.reader_back() {
            reader.requested_focus = anchor;
            restore_focus(bp, anchor);
            true
        } else {
            false
        };
        reader.blocked_frame = Some(frame);
        reader.keyboard_input = None;
        reader.revision=reader.revision.wrapping_add(1);
        reader.actions=None;
        reader.wait_pointer_up=true;
        retain_after_back(presses, !handled);
        ctx.request_repaint();
        return !handled;
    }

    // A delayed result may arrive after Back. Do not discard its exact
    // return anchor on an early A or stale pointer edge. A new move or a
    // fresh contact on a witnessed parent row can take over.
    if reader.requested_focus.is_some()
        && !reader.view.reader_list_return_pending()
        && presses.iter().any(|&(p,_)|matches!(p,Press::Move(_)))
        && reader.actions.as_ref().is_some_and(|paint|
            paint.frame.checked_add(1)==Some(frame) && !paint.rows.is_empty())
    {
        reader.requested_focus=None;
    }
    if reader.view.reader_is_editing()
        && reader.keyboard.is_none()
        && presses.iter().any(|&(press, _)| press == Press::ToggleOsk)
    {
        reader.keyboard = Some(osk::OskState::game_draft());
        reader.blocked_frame = Some(frame);
        retain_after_back(presses, false);
        ctx.request_repaint();
        return false;
    }
    if reader.keyboard.is_some() {
        let mut input = osk::OskInput::default();
        presses.retain(|&(press, from_keys)| match press {
            Press::A
            | Press::Move(_)
            | Press::ToggleOsk
            | Press::X
            | Press::Y
            | Press::Lb
            | Press::Rb
            | Press::Lt
            | Press::Rt
            | Press::L3 => {
                input.handle_press(press, from_keys);
                false
            }
            Press::Scroll(_) => false,
            _ => true,
        });
        reader.keyboard_input = Some((frame, input));
    }
    false
}

pub(super) fn draw(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, arg: Option<&str>) -> f32 {
    let Some(visit) = arg.and_then(Visit::parse) else {
        return f.view.height();
    };
    let ctx = ui.ctx().clone();
    let viewport = ctx.viewport_id();
    let running = ctx.data(|d| d.get_temp::<RunningVisit>(running_slot()));
    if visit.running && !running_paint_is_current(
        visit, page_visit(bp), viewport, running.map(|r| (r.visit, r.viewport)),
    ) {
        return f.view.height();
    }
    let area = f.view.shrink2(egui::vec2(f.pad * 0.5, 6.0 * f.s));
    let slot=reader_slot(visit,viewport);
    ui.painter()
        .rect_filled(f.view, egui::CornerRadius::ZERO, f.t.bg);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt((ROUTE, visit.token))
            .max_rect(area)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    child.set_clip_rect(area.intersect(ui.clip_rect()));
    hub::rich::set_native_guide_scale(&mut child, f.s);
    if visit.running && !running.is_some_and(|r| r.visit == visit && !r.revoked && r.origin.reader_current(bp, ui, f)) {
        let frame = ctx.cumulative_frame_nr();
        let back = running.filter(|r| r.visit == visit && r.origin.return_current(bp, ui, f));
        let edges = take_running_edges(&ctx, visit, frame);
        ctx.data_mut(|d| {
            d.remove::<Arc<Mutex<Reader>>>(slot);
            d.remove::<RunningEdges>(edges_slot());
            d.remove::<RunningVisit>(running_slot());
            if let Some(mut r) = back {
                r.revoked = true;
                d.insert_temp(running_slot(), r);
            }
        });
        child.add_space(14.0);
        child.label(w::text(
            t!("This game's guide session has ended. Reopen Guides from the running game menu."),
            15.0, f.t.text_dim,
        ));
        // A revoked reader can never dispatch an action. A return-only
        // control is armed only after this invalid message has painted;
        // the old reader's first frame/gesture is discarded.
        if let Some(r) = back {
            let eligible = r.revoked && RunningGuidesOrigin::input_visible(bp, ui, f)
                && bp.menu.is_none() && !edges.as_ref().is_some_and(|e| e.interrupted);
            let clicked = child.add_enabled(eligible, egui::Button::new(t!("Back"))).clicked();
            let pad = eligible && !reader_pointer_busy(&ctx)
                && edges.as_ref().is_some_and(|e| cancel_edge(&e.presses, false));
            if eligible && (clicked || pad) {
                ctx.data_mut(|d| {d.remove::<RunningVisit>(running_slot());});
                r.origin.restore(bp, ui, f);
                nav_sound::play_input_cue(&ctx, nav_sound::Cue::Back, true);
            }
        }
        return f.view.height();
    }
    let running = running.filter(|_| visit.running);
    let entry=super::detail_community_reader_entry(&f.app.state,f.app.demo,visit.app,false);
    let owner = hub::native_reader_owner(&f.app.state);
    let revoke_slot=Id::new((ROUTE,"revoked-native",ctx.viewport_id()));
    let revoked=ctx.data(|d|d.get_temp::<Visit>(revoke_slot))==Some(visit);
    if revoked || entry.reason().is_some() || owner.map(|(_, g)| g) != Some(visit.generation) {
        ctx.data_mut(|d| {
            d.remove::<Arc<Mutex<Reader>>>(slot);
            if !visit.running {d.insert_temp(revoke_slot,visit);}
        });
        child.add_space(14.0);
        child.label(w::text(entry.reason().unwrap_or_else(||t!("Unavailable")),15.0,f.t.text_dim));
        // The original host Back stack remains usable, but this expired
        // instance never admits another reader even if a ticket later returns.
        return f.view.height();
    }
    let Some((actual_owner,_))=owner else{return f.view.height();};
    // Never take the reader lock while holding Context's data lock. Paint
    // and input already hold the reader while touching Context. Keep each
    // actual viewport isolated even if another renders a duplicate visit.
    let prev=ctx.data(|d|d.get_temp::<Arc<Mutex<Reader>>>(slot));
    let reader=prev.filter(|prev|prev.lock().is_ok_and(|r|r.visit==visit && r.owner==actual_owner))
        .unwrap_or_else(||{
        let mut view = HubView::default();
        view.open(visit.initial(), true);
        let next = Arc::new(Mutex::new(Reader {
            visit,
            owner:actual_owner,
            revision:0,
            actions:None,
            view,
            keyboard: None,
            keyboard_input: None,
            blocked_frame: None,
            painted_frame: None,
            requested_focus: None,
            wait_pointer_up: false,
        }));
        ctx.data_mut(|d|d.insert_temp(slot,next.clone()));
        next
    });
    let Ok(mut reader) = reader.lock() else {
        return f.view.height();
    };
    let frame = ctx.cumulative_frame_nr();
    let running_input = running.map(|r| {
        let edges = take_running_edges(&ctx, visit, frame);
        let visible = child.is_enabled() && child.is_visible()
            && child.clip_rect().is_positive()
            && bp.menu.is_none() && RunningGuidesOrigin::input_visible(bp, ui, f)
            && r.opened_frame != frame
            && !edges.as_ref().is_some_and(|e| e.interrupted);
        let pointer_safe = reader_pointer_ready(&mut reader.wait_pointer_up, visible, reader_pointer_busy(&ctx));
        (r, edges.map_or_else(Vec::new, |e| e.presses), pointer_safe)
    });
    let running_visible = running_input.as_ref().is_none_or(|(_, _, visible)| *visible);
    let mut scroll_delta = if visit.running {0.0}else{take_detail_scroll(&ctx,visit,frame,f.s)};
    if let Some((running, mut presses, visible)) = running_input {
        if !visible {
            reader.keyboard_input = None;
        } else if reader.painted_frame != Some(frame) {
            if bp.in_game() && reader.keyboard.is_none() {
                scroll_delta = native_reader_scroll(&presses, f.s);
            }
            let was_blocked = reader.blocked_frame == Some(frame);
            let back = cancel_edge(&presses, false);
            if reader_input(bp, &ctx, &mut presses, &mut reader) {
                drop(reader);
                ctx.data_mut(|d| {
                    d.remove::<Arc<Mutex<Reader>>>(slot);
                    d.remove::<RunningVisit>(running_slot());
                    d.remove::<RunningEdges>(edges_slot());
                });
                running.origin.restore(bp, ui, f);
                nav_sound::play_input_cue(&ctx, nav_sound::Cue::Back, true);
                return f.view.height();
            }
            if back && !was_blocked && reader.blocked_frame == Some(frame) {
                nav_sound::play_input_cue(&ctx, nav_sound::Cue::Back, true);
            }
        }
    }
    let live = child.is_enabled() && child.is_visible()
        && running_visible
        && visit.active(bp)
        && !f.app.exiting && bp.menu.is_none() && bp.quick_access.is_none()
        && super::super::handoff::focused(&ctx)
        && !super::super::reader_frame_marked(&ctx,"covered")
        && ctx.current_pass_index() == 0 && !ctx.will_discard()
        && reader.blocked_frame != Some(frame)
        && reader.painted_frame != Some(frame);
    let body=reader.view.reader_body_identity();
    let row_scope=Id::new((ROUTE,visit.token,visit.generation,actual_owner,bp.page_focus_epoch,
        reader.revision,body,i18n::language().steam_name(),ctx.viewport_id(),
        [area.min.x.to_bits(),area.min.y.to_bits(),area.max.x.to_bits(),area.max.y.to_bits(),
            f.s.to_bits(),ctx.pixels_per_point().to_bits()]));
    let prior=reader.actions.clone();
    let mut painted=ReaderRowsPaint::new(row_scope,frame);
    let (pointer_down,held,release)=reader_pointer_edges(&ctx);
    let uninterrupted=prior.as_ref().is_some_and(|old|painted.follows(old));
    if !uninterrupted { reader.wait_pointer_up |= held || release; }
    let pointer_safe = reader_pointer_ready(&mut reader.wait_pointer_up, live, reader_pointer_busy(&ctx) || held || release);
    // Remove stale projected releases before the underlying reader can
    // process a direct pointer action. A real press on a currently witnessed
    // row is separately checked below; scroll/physical editor paths survive.
    let editing=reader.view.reader_is_editing();
    let release_owned=prior.as_ref().is_some_and(|old|painted.follows(old)&&
        (old.contact.is_some()||pointer_down.is_some_and(|p|old.rows.iter().any(|(_,r)|r.contains(p)))));
    let body_input = live && reader.keyboard.is_none() && pointer_safe
        && (!release || release_owned || (editing&&uninterrupted));
    scroll_delta = admit_running_scroll(
        scroll_delta, body_input, uninterrupted, held || release || pointer_down.is_some(),
        bp.focus.moved, &mut reader.requested_focus,
    );
    let manual_scroll = body_input && uninterrupted
        && (scroll_delta != 0.0 || ctx.input(|i| i.smooth_scroll_delta.y != 0.0
            || (i.pointer.primary_down() && i.pointer.delta() != egui::Vec2::ZERO)));
    let return_retired = retire_reader_list_return(live, || {
        reader.view.discard_reader_list_return(visit.key(), &f.app.state, manual_scroll)
    });
    if return_retired {
        reader.requested_focus = None;
    }
    let (row_down, row_held, row_release) = reader_return_pointer_edges(
        return_retired, pointer_down, held, release, &mut reader.wait_pointer_up,
    );
    if !body_input {child.disable();}
    let physical_search_key=body_input && editing && uninterrupted && ctx.input(|i|i.events.iter().any(|e|
        matches!(e,egui::Event::Key{key:egui::Key::Enter|egui::Key::Escape,pressed:true,repeat:false,modifiers,..} if modifiers.is_none())));
    // Focus::item also handles pointers. Snapshot the single A edge before a
    // pointer on another tile can change the focused ID during layout.
    let pressed = body_input && !bp.focus.moved && bp.focus.take_press();
    // One hardware confirmation owns this batch, including an A drained
    // with the now-invalid return witness. A coincident pointer cannot
    // enqueue a second choice before that A resolves.
    let (mut confirm, controller_confirm_pending) =
        reader_confirm_edge(pressed, bp.focus.current, return_retired);
    let desired = reader.requested_focus;
    let return_pending = reader.view.reader_list_return_waiting(visit.key(), &f.app.state);
    let mut recovered = false;
    let mut pointer_replaced_anchor = false;
    let mut controller_admitted=false;
    let mut pointer_admitted=0usize;
    let mut invalid_pointer=false;
    let (commands, choice) = {
        let mut focus = |row_ui: &Ui, response: &egui::Response| {
            if !response.enabled() || !row_ui.is_enabled() {
                return ReaderAdmission::None;
            }
            let clip = row_ui.clip_rect().intersect(area).intersect(ctx.content_rect());
            let fully_shown=reader_confirm_visible(response.rect,response.interact_rect,clip);
            if !response.sense.senses_click() {
                // Non-action reading segments support D-pad and reveal, but
                // cannot consume another row's fresh pointer or offer a route.
                if confirm==Some(response.id){confirm.take();}
                let hit=bp.focus.item(row_ui,response.id,response.rect,Rect::NOTHING,Place::Page);
                if hit.focused {
                    bp.focus.hide_ring();
                    if bp.focus.moved && !clip.contains_rect(response.rect) {
                        response.scroll_to_me(Some(egui::Align::Center));
                    }
                }
                return ReaderAdmission::None;
            }
            let (stable,pointer)=if fully_shown {
                painted.record(prior.as_ref(),response.id,response.rect,row_down,row_held,row_release)
            } else {(false,false)};
            // A removed or failed list row cannot supply the old return
            // anchor. Let an explicit new press take over, never a release
            // inherited from the child, a clipped row, or changed geometry.
            let replaces = !controller_confirm_pending && reader_pointer_replaces_anchor(
                desired, response.id, response.rect, stable, row_down,
            );
            pointer_replaced_anchor |= replaces;
            if !return_pending && desired == Some(response.id) && !recovered && !pointer_replaced_anchor {
                restore_focus(bp, desired);
                if !fully_shown {response.scroll_to_me(Some(egui::Align::Center));}
                recovered=fully_shown;
            }
            let before=(bp.focus.current,bp.focus.by_pointer,bp.focus.moved);
            let hit = bp
                .focus
                .item(row_ui, response.id, response.rect, clip, Place::Page);
            if hit.focused && bp.focus.moved && !clip.contains_rect(response.rect) {
                response.scroll_to_me(Some(egui::Align::Center));
            }
            let admitted_pointer = response.clicked()
                && !controller_confirm_pending
                && pointer_admitted == 0 && !invalid_pointer
                && (desired.is_none() || replaces) && pointer && !bp.focus.moved;
            if response.clicked() {
                if admitted_pointer {
                    pointer_admitted += 1;
                    hub::rich::witness_guide_index_hit(row_ui, response.id);
                } else {
                    // Focus::item can project a rejected release onto a
                    // replacement row even though the actual reader denies
                    // it. Keep the prior logical focus/return anchor.
                    invalid_pointer = true;
                    if !replaces {
                        (bp.focus.current,bp.focus.by_pointer,bp.focus.moved)=before;
                    }
                }
            }
            if confirm != Some(response.id) {
                return if admitted_pointer { ReaderAdmission::Pointer } else { ReaderAdmission::None };
            }
            confirm.take();
            if desired.is_none() && stable {
                controller_admitted=true;
                ReaderAdmission::Confirm
            } else {
                // Reveal without navigating or replaying this A; only a new
                // confirm on the fully visible row can perform the action.
                response.scroll_to_me(Some(egui::Align::Center));
                ReaderAdmission::None
            }
        };
        let mut io = Io::new_witnessed_reader(&f.app.state, visit.key(), &mut focus, scroll_delta);
        reader.view.show(&mut child, &f.t, &mut io);
        io.finish_reader(visit.key())
    };
    if !live || !visit.active(bp) || hub::native_reader_owner(&f.app.state) != owner
        || running.is_some_and(|r| !r.origin.reader_current(bp, ui, f)
            || !RunningGuidesOrigin::input_visible(bp, ui, f))
    {
        reader.view.retire_reader_commands(&commands);
        if reader.painted_frame != Some(frame) || !visit.active(bp) {
            reader.actions=None;
        }
        return f.view.height();
    }
    reader.painted_frame = Some(frame);
    if reader.view.reader_body_identity()!=body {
        // Forum pagination can change the surface directly during paint,
        // before an Io ReaderChoice exists. The old witnessed body cannot
        // own the next page's confirmation or queued old-page request.
        reader.view.retire_reader_commands(&commands);
        reader.revision=reader.revision.wrapping_add(1);
        reader.actions=None;
        reader.requested_focus=None;
        reader.wait_pointer_up=true;
        restore_focus(bp,None);
        ctx.stop_dragging();
        ctx.request_repaint();
        return f.view.height();
    }
    reader.actions=Some(painted);
    if recovered || pointer_replaced_anchor {
        reader.requested_focus = None;
    }
    if pointer_replaced_anchor {
        reader.view.discard_reader_list_return(visit.key(), &f.app.state, true);
    }

    let out = if let Some(mut keyboard) = reader.keyboard.take() {
        let input = reader
            .keyboard_input
            .take()
            .filter(|(f, _)| *f == frame)
            .map_or_else(osk::OskInput::default, |(_, input)| input);
        let mut out = ReaderUpdate::default();
        if let Some(draft) = reader.view.reader_search_draft() {
            let _ =
                osk::edit_physical_segment(&mut keyboard, draft, &ctx, false, false, false, false);
            let actions = osk::draw_overlay(
                &mut keyboard,
                ui,
                &f.t,
                f.s,
                ctx.content_rect(),
                f.now,
                &t!("Search"),
                input,
            );
            let mut dismissed = false;
            for action in actions {
                let effect =
                    osk::apply_overlay_action(&mut keyboard, draft, action, Some(256), false);
                if effect.hide {
                    dismissed = true;
                    reader.view.reader_search_refocus();
                    break;
                }
                if effect.submitted {
                    dismissed = true;
                    out = reader.view.reader_search_submit();
                    break;
                }
            }
            if !dismissed {
                reader.keyboard = Some(keyboard);
            } else {
                ctx.request_repaint();
            }
        }
        out
    } else {
        // Io offers a pointer choice independently of the controller callback.
        // Do not commit a stale or ambiguous click after a body reflow/return.
        let admitted=controller_admitted || physical_search_key
            || (pointer_admitted==1 && !invalid_pointer);
        choice.filter(|_|admitted).map_or_else(ReaderUpdate::default,
            |choice| apply_choice(&mut reader.view, visit, choice))
    };
    if out.retire_requests || out.focus.is_some() || out.show_osk {
        reader.revision=reader.revision.wrapping_add(1);
        reader.actions=None;
        reader.wait_pointer_up=held||release;
    }
    if out.show_osk {
        reader.keyboard = Some(osk::OskState::game_draft());
        ctx.request_repaint();
    }
    if let Some(anchor) = out.focus {
        reader.requested_focus = anchor;
        restore_focus(bp, anchor);
        ctx.request_repaint();
    }
    if out.retire_requests {
        reader.view.retire_reader_commands(&commands);
        ctx.request_repaint();
    } else {
        for cmd in commands {
            if let Command::Hub(Request::Reader(ticket)) = cmd {
                if ticket.app == visit.app
                    && ticket.login_generation == visit.generation
                    && owner == Some((ticket.owner, ticket.login_generation))
                {
                    f.app.client.send(Command::Hub(Request::Reader(ticket)));
                }
            }
        }
    }
    f.view.height()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w36_forum_breadcrumb_only_uses_immediate_discussion_origin() {
        let hub = View::Hub { app: 42, tab: HubTab::Discussions };
        let forum = View::Forum { app: 42, forum: "discussions/7/".into() };
        let thread = View::Thread("https://steamcommunity.com/app/42/discussions/7/1/".into());
        assert_eq!(forum_breadcrumb_origin(&[hub.clone(), thread.clone()]), Some(&hub));
        assert_eq!(forum_breadcrumb_origin(&[hub, forum.clone(), thread.clone()]), Some(&forum));
        assert!(forum_breadcrumb_origin(&[thread.clone()]).is_none());
        assert!(forum_breadcrumb_origin(&[View::Guides(42), thread]).is_none());
        assert!(forum_breadcrumb_origin(&[forum]).is_none());
    }

    #[test]
    fn w36_reader_a_reveals_half_clipped_or_clipped_interaction_rect() {
        let row = Rect::from_min_max(egui::pos2(20.0, 80.0), egui::pos2(100.0, 120.0));
        let clipped = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(200.0, 100.0));
        let shown = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(200.0, 140.0));
        assert!(clipped.intersects(row));
        assert!(!reader_confirm_visible(row, row, clipped));
        assert!(!reader_confirm_visible(row, row.intersect(clipped), shown));
        assert!(reader_confirm_visible(row, row, shown));
        assert!(!reader_confirm_visible(Rect::NOTHING, row, shown));
    }

    #[test]
    fn w14_reader_host_back_restores_exact_game_card_focus() {
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 0.1);
        let source = Id::new("synthetic-detail-card");
        bp.focus.current = Some(source);
        let v = Visit {
            app: 42,
            target: Target::Guides,
            generation: 5,
            token: 7,
            running: false,
        };
        bp.open(Page::Embedded(ROUTE.into(), Some(v.arg())), 0.2);
        bp.back(0.3);
        assert_eq!(bp.page(), Page::Game(42));
        assert_eq!(bp.focus.current, Some(source));
    }

    #[test]
    fn w16_reader_back_retires_same_frame_confirm_and_duplicate_back() {
        use super::super::super::focus::Dir;
        for root in [false, true] {
            let mut presses = vec![
                (Press::A, false),
                (Press::B, false),
                (Press::Move(Dir::Down), false),
                (Press::B, false),
                (Press::A, false),
                (Press::QuickAccess, false),
            ];
            assert!(cancel_edge(&presses, false));
            retain_after_back(&mut presses, root);
            assert_eq!(
                presses,
                if root {
                    vec![(Press::B, false), (Press::QuickAccess, false)]
                } else {
                    vec![(Press::QuickAccess, false)]
                }
            );
        }
    }

    #[test]
    fn w43_reader_back_fences_the_old_drag_through_its_release() {
        let mut wait = true;
        assert!(!reader_pointer_ready(&mut wait, true, true)); // old contact still down
        assert!(!reader_pointer_ready(&mut wait, true, true)); // old release frame
        assert!(wait);
        assert!(reader_pointer_ready(&mut wait, true, false)); // next quiet frame
        assert!(!wait);
        assert!(reader_pointer_ready(&mut wait, true, true)); // a new contact
        assert!(!reader_pointer_ready(&mut wait, false, false)); // covered reader
        assert!(!reader_pointer_ready(&mut wait, true, true));
    }

    #[test]
    fn w52_reader_missing_return_only_yields_to_a_fresh_witnessed_contact() {
        let scope = Id::new("synthetic-guide-list");
        let row = Id::new("synthetic-current-retry");
        let missing = Id::new("synthetic-lost-guide");
        let rect = Rect::from_min_size(egui::pos2(12.0, 30.0), egui::vec2(84.0, 30.0));
        let new_press = Some(rect.center());
        let mut painted = ReaderRowsPaint::new(scope, 8);
        painted.record(None, row, rect, None, false, false);

        let mut down = ReaderRowsPaint::new(scope, 9);
        let (stable, fire) = down.record(Some(&painted), row, rect, new_press, true, false);
        assert!(!fire);
        assert!(reader_pointer_replaces_anchor(Some(missing), row, rect, stable, new_press));
        assert!(!reader_pointer_replaces_anchor(Some(row), row, rect, stable, new_press));

        let mut up = ReaderRowsPaint::new(scope, 10);
        let (stable, fire) = up.record(Some(&down), row, rect, None, false, true);
        assert!(fire);
        assert!(!reader_pointer_replaces_anchor(Some(missing), row, rect, stable, None));

        let mut reflow = ReaderRowsPaint::new(scope, 9);
        let shifted = rect.translate(egui::vec2(2.0, 0.0));
        let (stable, _) = reflow.record(Some(&painted), row, shifted, new_press, true, false);
        assert!(!reader_pointer_replaces_anchor(Some(missing), row, shifted, stable, new_press));

        let mut other_login = ReaderRowsPaint::new(scope.with("different"), 9);
        let (stable, _) = other_login.record(Some(&painted), row, rect, new_press, true, false);
        assert!(!reader_pointer_replaces_anchor(Some(missing), row, rect, stable, new_press));
    }

    #[test]
    fn m52v_reader_covered_empty_does_not_retire_return_or_replay_a_on_visible_removal() {
        let anchor = Id::new("synthetic-guide-1001-creator-73");
        let replacement = Id::new("synthetic-guide-1002-creator-88");
        let mut requested = Some(anchor);
        let mut checked = 0;
        // While covered, no empty receipt is allowed to spend the return
        // token. A later visible exact reappearance still owns its offset.
        for live in [false, false, true] {
            let retired = retire_reader_list_return(live, || {
                checked += 1;
                !live // hidden empty; fresh visible list still contains the anchor
            });
            if retired { requested = None; }
            assert!(!retired);
            assert_eq!(requested, Some(anchor));
        }
        assert_eq!(checked, 1);

        // A visible definitive absence retires only on its own pass.
        let retired = retire_reader_list_return(true, || true);
        if retired { requested = None; }
        assert_eq!(requested, None);
        // Automatic fallback focus must not turn old A into another article.
        let (confirm, pointer_owned_by_a) = reader_confirm_edge(true, Some(replacement), retired);
        assert_eq!(confirm, None);
        assert!(pointer_owned_by_a);
        assert_eq!(reader_confirm_edge(false, Some(replacement), false), (None,false));
        assert_eq!(reader_confirm_edge(true, Some(replacement), false), (Some(replacement),true));
        assert_eq!(reader_confirm_edge(true, None, false), (None,false));
    }

    #[test]
    fn w53_search_return_retirement_drains_a_stable_old_contact_not_the_next_one() {
        let scope = Id::new("synthetic-search-return-query");
        let control = Id::new("synthetic-guides-tab");
        let rect = Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(110.0, 30.0));
        let result_arrives = |ready| retire_reader_list_return(true, || ready);
        let mut waiting_up = false;

        let mut idle = ReaderRowsPaint::new(scope, 8);
        idle.record(None, control, rect, None, false, false);
        let mut press = ReaderRowsPaint::new(scope, 9);
        assert_eq!(
            press.record(Some(&idle), control, rect, Some(rect.center()), true, false),
            (true, false),
        );
        assert_eq!(press.contact, Some((control, rect)));

        // An exact reply settled the list as empty or without the opener:
        // the old contact remains stable over the same enabled tab.
        let mut baseline = ReaderRowsPaint::new(scope, 10);
        assert_eq!(baseline.record(Some(&press), control, rect, None, false, true), (true, true));
        let mut retired = ReaderRowsPaint::new(scope, 10);
        let (down, held, release) =
            reader_return_pointer_edges(result_arrives(true), None, false, true, &mut waiting_up);
        assert_eq!(retired.record(Some(&press), control, rect, down, held, release), (true, false));
        assert!(waiting_up);
        assert!(retired.contact.is_none());

        // A quiet pass clears the fence; a genuine new press and release can
        // change tabs without dragging the old selection into the new sort.
        assert!(reader_pointer_ready(&mut waiting_up, true, false));
        let mut settled = ReaderRowsPaint::new(scope, 11);
        settled.record(Some(&retired), control, rect, None, false, false);
        let mut fresh = ReaderRowsPaint::new(scope, 12);
        let (down, held, release) = reader_return_pointer_edges(
            result_arrives(false), Some(rect.center()), true, false, &mut waiting_up,
        );
        assert_eq!(fresh.record(Some(&settled), control, rect, down, held, release), (true, false));
        let mut fresh_up = ReaderRowsPaint::new(scope, 13);
        let (down, held, release) =
            reader_return_pointer_edges(false, None, false, true, &mut waiting_up);
        assert_eq!(fresh_up.record(Some(&fresh), control, rect, down, held, release), (true, true));

        // The identical-looking control in a different sort/tab/generation
        // cannot borrow this contact even if its geometry did not change.
        for new_scope in [scope.with("other-sort"), scope.with("other-tab"), scope.with(7u64)] {
            let mut different = ReaderRowsPaint::new(new_scope, 13);
            assert_eq!(different.record(Some(&fresh), control, rect, None, false, true), (false, false));
        }
    }

    #[test]
    fn w53_search_return_fence_does_not_create_an_extra_quiet_frame() {
        let point = egui::pos2(5.0, 5.0);
        let mut wait = false;
        assert_eq!(reader_return_pointer_edges(true, None, false, false, &mut wait), (None, false, false));
        assert!(!wait);
        assert_eq!(reader_return_pointer_edges(true, Some(point), true, true, &mut wait), (None, false, false));
        assert!(!reader_pointer_ready(&mut wait, true, true));
        assert!(reader_pointer_ready(&mut wait, true, false));
        assert_eq!(reader_return_pointer_edges(false, Some(point), true, false, &mut wait), (Some(point), true, false));
        assert!(!wait);
    }

    #[test]
    fn w52_running_reader_scroll_releases_missing_anchor_after_error_repaint() {
        let anchor = Id::new("synthetic-prior-guide");
        let scope = Id::new("synthetic-running-guide-list");
        let error_body = ReaderRowsPaint::new(scope, 8);
        assert!(error_body.rows.is_empty()); // Retry is still below the viewport.
        let next = ReaderRowsPaint::new(scope, 9);
        let other = ReaderRowsPaint::new(scope.with("different"), 9);
        let scroll = [(Press::Scroll(1), false)];
        let competing = [(Press::B, false), scroll[0]];
        for scale in [1.0, 1.25, 1.42, 1.5] {
            let delta = native_reader_scroll(&scroll, scale);
            let mut pending = Some(anchor);
            for (step, live, continuous, busy, moved) in [
                (delta, false, next.follows(&error_body), false, false),
                (delta, true, other.follows(&error_body), false, false),
                (delta, true, next.follows(&error_body), true, false),
                (delta, true, next.follows(&error_body), false, true),
                (native_reader_scroll(&competing, scale), true, true, false, false),
            ] {
                assert_eq!(admit_running_scroll(step, live, continuous, busy, moved, &mut pending), 0.0);
                assert_eq!(pending, Some(anchor));
            }
            assert_eq!(admit_running_scroll(delta, true, next.follows(&error_body), false, false, &mut pending), -110.0 * scale);
            assert_eq!(pending, None);
        }
    }

    #[test]
    fn w20_running_route_has_separate_visit_and_rejects_unscoped_targets() {
        let detail = Visit::parse("42/guides/5/7").unwrap();
        let running = Visit::parse("42/guides/5/7/running").unwrap();
        assert_ne!(detail, running);
        assert!(!detail.running && running.running);
        assert_eq!(running.arg(), "42/guides/5/7/running");
        assert!(Visit::parse("42/hub/5/7/running").is_none());
        assert!(Visit::parse("42/guides/0/7/running").is_none());
    }

    #[test]
    fn w52_detail_hub_inner_scroll_is_one_frame_visit_and_viewport_only() {
        let ctx=egui::Context::default();
        let visit=Visit::parse("42/discussions/5/7").unwrap();
        let other=Visit{token:8,..visit};
        assert_ne!(reader_slot(visit,egui::ViewportId::ROOT),
            reader_slot(visit,egui::ViewportId::from_hash_of("secondary-reader")));
        let running=Visit::parse("42/guides/5/7/running").unwrap();
        assert_eq!(reader_slot(running,egui::ViewportId::ROOT),Id::new(ROUTE));
        for scale in [1.0,1.25,1.5] {
            let step=native_reader_scroll(&[(Press::Scroll(1),false)],1.0);
            keep_detail_scroll(&ctx,visit,12,step);
            keep_detail_scroll(&ctx,visit,12,step*2.0);
            assert_eq!(take_detail_scroll(&ctx,visit,12,scale),-110.0*scale);
            assert_eq!(take_detail_scroll(&ctx,visit,12,scale),0.0);
            keep_detail_scroll(&ctx,visit,13,step);
            assert_eq!(take_detail_scroll(&ctx,other,13,scale),0.0);
            keep_detail_scroll(&ctx,visit,14,step);
            assert_eq!(take_detail_scroll(&ctx,visit,15,scale),0.0);
            assert_eq!(native_reader_scroll(&[(Press::Scroll(1),false),(Press::A,false)],scale),0.0);
        }
    }

    #[test]
    fn w52_detail_hub_route_consumes_scroll_and_retires_exact_back() {
        let ctx=egui::Context::default();
        let mut bp=BigPicture::default();
        bp.open(Page::Game(42),0.1);
        let opener=Id::new("synthetic-discussions-card");
        bp.focus.current=Some(opener);
        let visit=Visit::parse("42/discussions/5/7").unwrap();
        bp.open(Page::Embedded(ROUTE.into(),Some(visit.arg())),0.2);
        let mut view=HubView::default();
        view.open(visit.initial(),true);
        let slot=reader_slot(visit,ctx.viewport_id());
        let entry=Arc::new(Mutex::new(Reader{
            visit,owner:7,view,revision:0,actions:None,keyboard:None,keyboard_input:None,
            blocked_frame:None,painted_frame:None,requested_focus:None,wait_pointer_up:false,
        }));
        ctx.data_mut(|d|d.insert_temp(slot,entry));
        let mut edge=vec![(Press::Scroll(1),false)];
        assert!(!route_input(&mut bp,&ctx,&mut edge));
        assert!(edge.is_empty()); // ROOT never receives the same wheel step
        let frame=ctx.cumulative_frame_nr();
        assert_eq!(take_detail_scroll(&ctx,visit,frame,1.25),-137.5);
        let mut mixed=vec![(Press::Scroll(1),false),(Press::A,false)];
        assert!(!route_input(&mut bp,&ctx,&mut mixed));
        assert_eq!(mixed,[(Press::A,false)]);
        assert_eq!(take_detail_scroll(&ctx,visit,frame,1.25),0.0);
        let mut back=vec![(Press::B,false),(Press::A,false),(Press::B,false)];
        assert!(route_input(&mut bp,&ctx,&mut back));
        assert_eq!(back,[(Press::B,false)]);
        assert!(ctx.data(|d|d.get_temp::<Arc<Mutex<Reader>>>(slot)).is_none());
        bp.back(0.3);
        assert_eq!(bp.page(),Page::Game(42));
        assert_eq!(bp.focus.current,Some(opener));
    }

    #[test]
    fn w51_running_reader_scroll_has_one_owner_and_one_frame_at_each_scale() {
        let ctx = egui::Context::default();
        let visit = Visit::parse("42/guides/5/7/running").unwrap();
        let frame = ctx.cumulative_frame_nr();
        let step = (Press::Scroll(1), false);
        for scale in [0.75, 1.0, 1.5, 2.0] {
            assert_eq!(native_reader_scroll(&[(Press::Scroll(-1), false)], scale), 110.0 * scale);
            assert_eq!(native_reader_scroll(&[step, (Press::B, false)], scale), 0.0);
            let mut input = vec![step];
            route_running_input(visit, &ctx, &mut input, None, true);
            assert!(input.is_empty());
            let edges = take_running_edges(&ctx, visit, frame).unwrap();
            assert_eq!(native_reader_scroll(&edges.presses, scale), -110.0 * scale);
            assert!(take_running_edges(&ctx, visit, frame).is_none());
        }
        let mut root = vec![step];
        route_running_input(visit, &ctx, &mut root, None, false);
        assert_eq!(root, [step]);
        assert!(take_running_edges(&ctx, visit, frame + 1).is_none());
        let mut mixed = vec![step, (Press::A, false)];
        route_running_input(visit, &ctx, &mut mixed, None, true);
        assert_eq!(mixed, [(Press::A, false)]);
        let edges = take_running_edges(&ctx, visit, frame).unwrap();
        assert_eq!(native_reader_scroll(&edges.presses, 1.0), 0.0);
        let mut input = vec![step];
        route_running_input(visit, &ctx, &mut input, None, true);
        assert!(take_running_edges(&ctx, Visit { token: 8, ..visit }, frame).is_none());
        assert!(take_running_edges(&ctx, visit, frame).is_none());
    }

    #[test]
    fn w53_running_reader_stale_paint_cannot_retire_current_return_source() {
        let source = egui::ViewportId::ROOT;
        let other_viewport = egui::ViewportId::from_hash_of("synthetic-other-viewport");
        let active = Visit::parse("42/guides/5/7/running").unwrap();
        let old_game = Visit::parse("44/guides/5/6/running").unwrap();
        let old_same_game = Visit::parse("42/guides/5/6/running").unwrap();
        let old_login = Visit::parse("42/guides/4/7/running").unwrap();
        let current = Some((active, source));
        assert!(running_paint_is_current(active, Some(active), source, current));
        // Actual source paint can still show and retire an expired origin.
        assert!(running_paint_is_current(active, Some(active), source, None));
        assert!(!running_paint_is_current(active, Some(active), other_viewport, current));
        assert!(!running_paint_is_current(active, None, source, current));
        for stale in [old_game, old_same_game, old_login] {
            assert!(!running_paint_is_current(stale, Some(active), source, current));
            // Different page instance / context must not consume the other
            // visit's scoped reader, pending edges, or return-to-source ticket.
            assert!(!running_paint_is_current(stale, Some(stale), source, current));
        }
    }

    #[test]
    fn w51_expired_running_guides_release_one_host_back_without_restoring_the_drawer() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 0.1);
        let source = Id::new("reader-parent");
        bp.focus.current = Some(source);
        let visit = Visit::parse("42/guides/5/7/running").unwrap();
        bp.open(Page::Embedded(ROUTE.into(), Some(visit.arg())), 0.2);
        let back = (Press::B, false);
        let a = (Press::A, false);
        let qam = (Press::QuickAccess, false);
        let mut interrupted = vec![back, a, qam];
        assert!(!route_input(&mut bp, &ctx, &mut interrupted));
        assert_eq!(interrupted, [qam]);
        let mut keys = vec![back, a, (Press::Scroll(1), false), back];
        assert!(route_input(&mut bp, &ctx, &mut keys));
        assert_eq!(keys, [back]);
        assert!(ctx.data(|d| d.get_temp::<RunningEdges>(edges_slot())).is_none());
        bp.back(0.3);
        assert_eq!(bp.page(), Page::Game(42));
        assert_eq!(bp.focus.current, Some(source));
        assert!(bp.menu.is_none());
    }

    #[test]
    fn w20_running_input_does_not_leak_cancel_or_moved_confirm_to_the_host() {
        use super::super::super::focus::Dir;
        let a = (Press::A, false);
        let down = (Press::Move(Dir::Down), false);
        let back = (Press::B, false);
        let qam = (Press::QuickAccess, false);
        for (mut presses, osk, interrupt, expected) in [
            (vec![a, down], false, false, vec![down]),
            (vec![back, a, down, back], false, false, vec![]),
            (vec![back, a, qam], false, true, vec![qam]),
            (vec![a, down], true, false, vec![]),
        ] {
            assert_eq!(fence_running_presses(&mut presses, osk), interrupt);
            assert_eq!(presses, expected);
        }
    }

    #[test]
    fn w14_reader_root_preserves_app_and_target_and_never_admits_external_routes() {
        for target in [Target::Hub, Target::Guides, Target::Discussions] {
            let v = Visit {
                app: 42,
                target,
                generation: 5,
                token: 7,
                running: false,
            };
            assert_eq!(Visit::parse(&v.arg()), Some(v));
            assert!(v.allows(&v.initial()));
            assert!(!v.allows(&View::Forum {
                app: 43,
                forum: String::new()
            }));
            assert!(!v.allows(&View::Page("store".into(), None)));
            assert!(!v.allows(&View::Thread(
                "https://steamcommunity.com/app/420/discussions/0/1/".into()
            )));
        }
        assert!(Visit::parse("0/guides/5/7").is_none());
        assert!(Visit::parse("42/guides/5/7/extra").is_none());
    }
}
