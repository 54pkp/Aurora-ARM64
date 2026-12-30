//! Private, fixed-target painter evidence. Never attests an input, a swap or physical scanout.
use super::{AppId, BigPicture, Focus, GamePropertiesTab, Id, Place, Rect, Ui};
use client::VerifyQaRequest;
use egui::{Context, LayerId, Shape, ViewportId};
use std::path::Path;

pub(super) const TARGET: AppId = 3029110;

fn admitted() -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        client::store::qa_transfers_active()
            && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"))
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        false
    }
}

pub(super) fn enabled(app: AppId) -> bool {
    app == TARGET && admitted()
}

pub(super) fn clear(bp: &BigPicture, ui: &Ui) -> bool {
    bp.active
        && bp.is_steam_skin()
        && !bp.in_game()
        && !bp.is_deck_preview()
        && !bp.is_lock_screen_active()
        && !bp.chat_input_blocked
        && !bp.guide_chord_sheet
        && !bp.top_level_motion.sliding
        && !bp.pin_modal_open()
        && !bp.activate_product.is_open()
        && !bp.cloud_conflict.is_open()
        && bp.shortcut_picker.is_none()
        && bp.library_filter_drawer.is_none()
        && !bp.launch_dialog
        && bp.quick_access.is_none()
        && bp.menu.is_none()
        && !bp.osk_open()
        && super::super::super::qa_state::may_capture(bp)
        && super::super::super::handoff::focused(ui.ctx())
        && visible(ui)
}
fn visible(ui: &Ui) -> bool {
    ui.ctx().viewport_id() == ViewportId::ROOT
        && !ui.ctx().will_discard()
        && ui.is_visible()
        && ui.is_enabled()
        && ui.opacity() >= 0.999
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    GearProperties,
    GearOther,
    TabInstalled,
    TabOther,
    Browse,
    Verify,
    LastCheck,
}
impl Action {
    fn token(self) -> &'static str {
        match self {
            Self::GearProperties => "properties",
            Self::GearOther => "other",
            Self::TabInstalled => "installed_tab",
            Self::TabOther => "other_tab",
            Self::Browse => "browse",
            Self::Verify => "verify",
            Self::LastCheck => "last_check",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Gear,
    Properties,
    Installed,
}
impl Phase {
    fn token(self) -> &'static str {
        match self {
            Self::Gear => "gear",
            Self::Properties => "properties",
            Self::Installed => "installed",
        }
    }
    fn accepts(self, a: Action) -> bool {
        match self {
            Self::Gear => matches!(a, Action::GearProperties | Action::GearOther),
            Self::Properties => matches!(a, Action::TabOther),
            Self::Installed => matches!(a, Action::TabInstalled | Action::Browse | Action::Verify),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct CopyProof {
    installed_match: bool,
    primary_library: bool,
}
fn exact(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str()
}
fn absolute(p: &Path) -> bool {
    p.is_absolute()
        && p.components().all(|v| {
            !matches!(
                v,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
}
fn copy_proof(
    app: AppId,
    selected: &model::InstalledGame,
    root: &Path,
    roots: &[std::path::PathBuf],
    records: &[model::InstalledGame],
    complete: bool,
) -> Option<CopyProof> {
    if app != TARGET
        || selected.app_id != app
        || !complete
        || !absolute(root)
        || !absolute(&selected.library)
        || !absolute(&selected.install_dir)
        || !selected
            .install_dir
            .starts_with(selected.library.join("steamapps").join("common"))
        || !matches!(selected.state, model::InstallState::Installed)
        || roots.iter().filter(|r| exact(r, root)).count() != 1
        || roots.iter().filter(|r| exact(r, &selected.library)).count() != 1
    {
        return None;
    }
    let mut found = records.iter().filter(|g| g.app_id == app);
    let g = found.next()?;
    let installed_match = exact(&g.library, &selected.library)
        && exact(&g.install_dir, &selected.install_dir)
        && matches!(g.state, model::InstallState::Installed);
    if !installed_match || found.next().is_some() {
        return None;
    }
    Some(CopyProof {
        installed_match,
        primary_library: exact(&g.library, root),
    })
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) fn selected(
    app: AppId,
    g: &model::InstalledGame,
    local: &local::LocalState,
) -> Option<CopyProof> {
    copy_proof(
        app,
        g,
        &local.steam_root,
        &local.libraries,
        &local.installations,
        local.incomplete_scans.is_empty(),
    )
}

fn key() -> Id {
    Id::unique("w123-private-tool-properties")
}
pub(super) fn gear_visit(bp: &BigPicture, ui: &Ui, app: AppId, opened: f64) {
    if enabled(app) && clear(bp, ui) && bp.page() == super::Page::Game(app) {
        let ctx = ui.ctx();
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| {
            d.insert_temp(
                key().with("gear"),
                (pass, bp.page_focus_epoch, opened.to_bits()),
            )
        });
    }
}
pub(super) fn gear_scope(ctx: &Context, opened: f64) -> Option<(u64, u64)> {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, u64, u64)>(key().with("gear")))
        .filter(|p| p.0 == pass && p.2 == opened.to_bits())
        .map(|p| (p.1, p.2))
}

#[derive(Clone, Copy, PartialEq)]
struct Mark {
    pass: u64,
    layer: LayerId,
    id: Option<Id>,
    index: usize,
    origin: usize,
    end: usize,
    rect: Rect,
    ink: Rect,
    action: Action,
}
#[derive(Clone,Default)]
struct Originals { pass: Option<u64>, glyphs: Vec<std::sync::Weak<egui::Galley>> }
pub(super) struct Cursor(usize);
impl Cursor {
    pub(super) fn start(ui: &Ui, app: AppId, focused: bool) -> Option<Self> {
        if !focused || !enabled(app) || !visible(ui) {
            return None;
        }
        Some(Self(ui.ctx().graphics(|g| {
            g.get(ui.layer_id()).map_or(0, |p| p.next_idx().0)
        })))
    }
    pub(super) fn finish(self, ui: &Ui, id: Id, rect: Rect, clip: Rect, action: Action) {
        if let Some(m) = self.mark(ui, Some(id), rect, clip, action, None) {
            ui.ctx().data_mut(|d| d.insert_temp(key().with("paint"), Some(m)));
        }
    }

    // Observe only the actual bounded value span; legacy and wide layouts paint title/value in opposite order.
    pub(super) fn last_check(self, ui: &Ui, visit: (u64, u64), seq: VerifyQaRequest, rect: Rect, clip: Rect, value: &str) {
        if let Some(m) = self.mark(ui, None, rect, clip, Action::LastCheck, Some(value)) {
            ui.ctx().data_mut(|d| d.insert_temp(key().with("last-check"), Some((visit, seq, m))));
        }
    }

    fn mark(self, ui: &Ui, id: Option<Id>, rect: Rect, clip: Rect, action: Action, value: Option<&str>) -> Option<Mark> {
        let ctx = ui.ctx();
        if !rect.is_finite()
            || !rect.is_positive()
            || !clip
                .intersect(ui.clip_rect())
                .intersect(ctx.content_rect())
                .contains_rect(rect)
        {
            return None;
        }
        let pass = ctx.cumulative_pass_nr();
        let layer = ui.layer_id();
        let (mut mark, glyph) = ctx.graphics(|g| {
            let p = g.get(layer)?;
            let mut glyphs = p
                .all_entries()
                .enumerate()
                .skip(self.0)
                .filter_map(|(idx, e)| {
                    let Shape::Text(t) = &e.shape else {
                        return None;
                    };
                    let ink = e.shape.visual_bounding_rect();
                    (value.is_none_or(|s| !s.is_empty() && !t.galley.elided && t.galley.job.text == s)
                        && t.galley.num_vertices != 0
                        && t.opacity_factor > 0.
                        && ink.is_finite()
                        && ink.is_positive()
                        && rect.contains_rect(ink)
                        && e.clip_rect.contains_rect(ink)
                        && e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY)
                        .then(|| (idx, ink, std::sync::Arc::downgrade(&t.galley)))
                });
            let (index, ink, glyph) = glyphs.next()?;
            if value.is_some() && glyphs.next().is_some() { return None; }
            Some((Mark {
                pass,
                layer,
                id,
                index,
                origin: 0,
                end: p.next_idx().0,
                rect,
                ink,
                action,
            }, glyph))
        })?;
        mark.origin = ctx.data_mut(|d| {
            let orig = d.get_temp_mut_or_default::<Originals>(key().with("original-glyphs"));
            if orig.pass != Some(pass) { orig.pass = Some(pass); orig.glyphs.clear(); }
            let n = orig.glyphs.len();
            orig.glyphs.push(glyph);
            n
        });
        Some(mark)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction { Up, Down, Lb, Rb }
impl Direction {
    fn token(self) -> &'static str {
        match self { Self::Up => "up", Self::Down => "down", Self::Lb => "lb", Self::Rb => "rb" }
    }
}

#[derive(Clone, Copy)]
struct Hop { phase: Phase, from: Mark, next: Mark, goal: Mark, dir: Direction }
type NavRow = (Id, Action, Option<Mark>);
pub(super) struct Nav { phase: Phase, rows: Vec<NavRow> }
impl Nav {
    pub(super) fn start(ui: &Ui, app: AppId, phase: Phase, eligible: bool) -> Option<Self> {
        (eligible && enabled(app) && visible(ui)).then(|| Self { phase, rows: Vec::new() })
    }
    // Called only following the actual Focus::item registration, including clipped rows.
    pub(super) fn row(&mut self, cursor: Option<Cursor>, ui: &Ui, id: Id, rect: Rect, clip: Rect, action: Action, focused: bool) {
        let mark = cursor.and_then(|c| c.mark(ui, Some(id), rect, clip, action, None));
        if focused && let Some(m) = mark {
            ui.ctx().data_mut(|d| d.insert_temp(key().with("paint"), Some(m)));
        }
        self.rows.push((id, action, mark));
    }
    pub(super) fn finish(self, ui: &Ui, focus: &Focus) {
        let hop = (|| {
            if focus.by_pointer || focus.current_place()? != if self.phase == Phase::Gear { Place::Page } else { Place::Bar } { return None; }
            let (at, step, target, dir) = registered_hop(self.phase, focus.current?, &self.rows, |id| focus.exists(id))?;
            Some(Hop { phase: self.phase, from: self.rows[at].2?, next: self.rows[step].2?, goal: self.rows[target].2?, dir })
        })();
        ui.ctx().data_mut(|d| d.insert_temp(key().with("route"), hop));
    }
}

// Gear Up/Down follows begin_drawer's registration order. On the Properties rail use ONLY
// the explicit LB/RB GamePropertiesTab::step path, not a guessed global geometric neighbour.
fn registered_hop(phase: Phase, from: Id, rows: &[NavRow], exists: impl Fn(Id) -> bool)
    -> Option<(usize, usize, usize, Direction)> {
    let (goal, other, backward, forward) = match phase {
        Phase::Gear => (Action::GearProperties, Action::GearOther, Direction::Up, Direction::Down),
        Phase::Properties => (Action::TabInstalled, Action::TabOther, Direction::Lb, Direction::Rb),
        Phase::Installed => return None,
    };
    let mut target = None;
    for (i, &(id, a, _)) in rows.iter().enumerate() {
        if !exists(id) || rows[..i].iter().any(|r| r.0 == id) || (a != goal && a != other) { return None; }
        if a == goal && target.replace(i).is_some() { return None; }
    }
    let at = rows.iter().position(|r| r.0 == from)?;
    let target = target?;
    if at < target { Some((at, at + 1, target, forward)) }
    else if at > target { Some((at, at - 1, target, backward)) }
    else { None }
}

pub(super) fn tab_action(t: GamePropertiesTab) -> Action {
    if t == GamePropertiesTab::InstalledFiles {
        Action::TabInstalled
    } else {
        Action::TabOther
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State {
    visit: (u64, u64),
    phase: Phase,
    action: Action,
    copy: Option<CopyProof>,
    nav: Option<(Id, Direction)>, // the ID is private dedup state, never logged
}
fn exact_result<T: Copy + PartialEq>(stage: (u64,u64), painted: (u64,u64), phase: Phase, live: Option<T>, seq: T) -> bool {
    painted == stage && phase == Phase::Installed && live == Some(seq)
}

fn edge(last: Option<(u64, State)>, frame: u64, current: State) -> bool {
    !last.is_some_and(|(n, v)| v == current && (n == frame || n.checked_add(1) == Some(frame)))
}
fn unblocked(ctx: &Context, m: Mark) -> bool {
    if let Some(id) = m.id {
        let Some(r) = ctx.read_response(id) else { return false };
        if !r.enabled() || r.layer_id != m.layer || !r.interact_rect.contains_rect(m.rect) { return false; }
    } else if m.action != Action::LastCheck {
        return false;
    }
    if ctx
            .layer_transform_to_global(m.layer)
            .is_some_and(|t| t != egui::emath::TSTransform::IDENTITY)
    {
        return false;
    }
    let layers: Vec<_> = ctx.memory(|mem| mem.layer_ids().collect());
    let Some(at) = layers.iter().position(|l| *l == m.layer) else {
        return false;
    };
    let mut known = layers.clone();
    if !known.contains(&LayerId::debug()) {
        known.push(LayerId::debug());
    }
    let upper: Vec<_> = known
        .iter()
        .enumerate()
        .filter(|(i, layer)| {
            layer.order > m.layer.order || (layer.order == m.layer.order && *i > at)
        })
        .map(|(_, l)| (*l, ctx.layer_transform_to_global(*l).unwrap_or_default()))
        .collect();
    ctx.graphics(|g| {
        // Egui also drains unregistered paint lists *after* registered areas of that
        // order. Their ordering/transform isn't attributable here: reject the pass.
        // Only inspect a clone, and only on this private fixed-target observation.
        let known_len: usize = known
            .iter()
            .filter_map(|l| g.get(*l))
            .map(|p| p.next_idx().0)
            .sum();
        if g.clone().drain(&layers, &Default::default()).len() != known_len {
            return false;
        }
        let Some(p) = g.get(m.layer) else {
            return false;
        };
        let Some(e) = p.all_entries().nth(m.index) else {
            return false;
        };
        if !matches!(&e.shape,Shape::Text(t) if t.galley.num_vertices != 0 && t.opacity_factor > 0.)
            || e.shape.visual_bounding_rect() != m.ink
            || !e.clip_rect.contains_rect(m.ink)
            || e.transform_after_tessellation != egui::emath::TSTransform::IDENTITY
        {
            return false;
        }
        let overlap = |e: &egui::epaint::ClippedShape, t: egui::emath::TSTransform| {
            let r = e.transform_after_tessellation * e.shape.visual_bounding_rect();
            !matches!(e.shape, Shape::Noop)
                && (t * r.intersect(e.clip_rect))
                    .intersect(m.rect)
                    .is_positive()
        };
        !p.all_entries()
            .skip(m.end)
            .any(|e| overlap(e, egui::emath::TSTransform::IDENTITY))
            && !upper.iter().any(|(l, t)| {
                g.get(*l)
                    .is_some_and(|p| p.all_entries().any(|e| overlap(e, *t)))
            })
    })
}
pub(super) fn stage(
    ui: &Ui,
    focus: &Focus,
    visit: (u64, u64),
    phase: Phase,
    copy: Option<CopyProof>,
    live_seq: Option<VerifyQaRequest>,
) {
    let ctx = ui.ctx();
    let pass = ctx.cumulative_pass_nr();
    let mark = ctx
        .data_mut(|d| d.remove_temp::<Option<Mark>>(key().with("paint")).flatten())
        .filter(|m| {
            m.pass == pass
                && m.layer == ui.layer_id()
                && m.id.is_some() && m.id == focus.current
                && focus.focused().is_some_and(|(r, _)| r == m.rect)
                && phase.accepts(m.action)
        });
    let (route, result) = ctx.data_mut(|d| (
        d.remove_temp::<Option<Hop>>(key().with("route")).flatten(),
        d.remove_temp::<Option<((u64, u64), VerifyQaRequest, Mark)>>(key().with("last-check")).flatten(),
    ));
    if !visible(ui) || (phase != Phase::Gear && copy.is_none()) { return; }
    let route = route.filter(|h| h.phase == phase && mark == Some(h.from)
        && [h.next, h.goal].iter().all(|m| m.pass == pass && m.layer == ui.layer_id()
            && m.id.is_some_and(|id| focus.exists(id))));
    let result = result.filter(|(seen, seq, m)| exact_result(visit,*seen,phase,live_seq,*seq)
        && copy.is_some_and(|c| c.installed_match) && m.pass == pass && m.layer == ui.layer_id()
        && m.id.is_none() && m.action == Action::LastCheck).map(|(_, seq, m)| (seq, m));
    if mark.is_none() && result.is_none() { return; }
    let pending = Pending { visit, phase, copy, mark, route, result };
    let install = ctx.data_mut(|d| {
        d.insert_temp(key().with("pending"), Some(pending));
        if d.get_temp::<bool>(key()).unwrap_or(false) {
            return false;
        }
        d.insert_temp(key(), true);
        true
    });
    if install {
        let _ = ctx.plugin_or_default::<Retained>();
        ctx.on_end_pass("private-tool-properties", std::sync::Arc::new(finish_pass));
    }
}

fn current_root(view: ViewportId, discard: bool, current: u64, candidate: u64) -> bool {
    view == ViewportId::ROOT && !discard && current == candidate
}

#[derive(Clone, Copy)]
struct Pending { visit: (u64,u64), phase: Phase, copy: Option<CopyProof>, mark: Option<Mark>, route: Option<Hop>, result: Option<(VerifyQaRequest, Mark)> }

#[derive(PartialEq)]
struct Tail(std::mem::Discriminant<Shape>, Rect, Rect);
fn tail(e: &egui::epaint::ClippedShape) -> Option<Tail> {
    (e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY)
        .then(|| Tail(std::mem::discriminant(&e.shape), e.shape.visual_bounding_rect(), e.clip_rect))
}
fn covers(e: &egui::epaint::ClippedShape, rect: Rect) -> bool {
    !matches!(e.shape, Shape::Noop) && (e.transform_after_tessellation * e.shape.visual_bounding_rect())
        .intersect(e.clip_rect).intersect(rect).is_positive()
}
struct OutputInk {
    // Weak identity only: never retain/log another row's contents.
    glyph: std::sync::Weak<egui::Galley>, ink: Rect, rect: Rect, clip: Rect, tail: Vec<Tail>,
}
impl OutputInk {
    fn capture(ctx: &Context, m: Mark) -> Option<Self> {
        if !unblocked(ctx, m) { return None; }
        let original = ctx.data_mut(|d| {
            let orig = d.get_temp_mut_or_default::<Originals>(key().with("original-glyphs"));
            (orig.pass == Some(m.pass)).then(|| orig.glyphs.get(m.origin).cloned()).flatten()
        })?;
        ctx.graphics(|g| {
            let list = g.get(m.layer)?;
            let mut entries = list.all_entries().skip(m.index);
            let e = entries.next()?;
            let Shape::Text(t) = &e.shape else { return None };
            if !original.ptr_eq(&std::sync::Arc::downgrade(&t.galley)) { return None; }
            let rest = entries.take(m.end.checked_sub(m.index + 1)?)
                .map(|s| (!covers(s,m.ink)).then(|| tail(s)).flatten()).collect::<Option<Vec<_>>>()?;
            Some(Self { glyph: original, ink: m.ink, rect: m.rect, clip: e.clip_rect, tail: rest })
        })
    }
    fn retained(&self, shapes: &[egui::epaint::ClippedShape]) -> bool {
        let mut matches = shapes.iter().enumerate().filter(|(_,e)| {
            matches!(&e.shape, Shape::Text(t) if self.glyph.ptr_eq(&std::sync::Arc::downgrade(&t.galley)) && t.galley.num_vertices != 0 && t.opacity_factor > 0.)
                && e.clip_rect == self.clip && e.shape.visual_bounding_rect() == self.ink
                && e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY
        });
        let Some((at,_)) = matches.next() else { return false; };
        if matches.next().is_some() { return false; }
        let after = at + 1;
        let Some(end) = after.checked_add(self.tail.len()) else { return false; };
        let Some(suffix) = shapes.get(after..end) else { return false; };
        self.tail.iter().zip(suffix).all(|(f,s)| tail(s).as_ref() == Some(f) && !covers(s,self.ink))
            && !shapes[end..].iter().any(|e| covers(e,self.rect))
    }
}
struct Checked {
    p: Pending, frame: u64, pass: u64, focus: Option<OutputInk>,
    nav: Option<(OutputInk,OutputInk)>, result: Option<OutputInk>,
}
#[derive(Default)]
struct Retained { check: Option<Checked>, last: Option<(u64,State)>, last_result: Option<(u64,(u64,u64),VerifyQaRequest)> }
impl egui::Plugin for Retained {
    fn debug_name(&self) -> &'static str { "Private Tool Properties retained paint" }
    fn output_hook(&mut self, ctx: &Context, out: &mut egui::FullOutput) {
        if ctx.viewport_id() != ViewportId::ROOT { return; }
        let Some(c) = self.check.take() else { return; };
        if c.pass.checked_add(1) != Some(ctx.cumulative_pass_nr_for(ViewportId::ROOT))
            || out.platform_output.requested_discard() || !admitted() || !super::super::super::handoff::focused(ctx) { return; }
        let p = c.p;
        if let Some(m) = p.mark && c.focus.is_some_and(|f| f.retained(&out.shapes)) {
            let nav = c.nav.and_then(|(step,goal)| (step.retained(&out.shapes) && goal.retained(&out.shapes)).then_some(()))
                .and_then(|()| p.route).and_then(|h| Some((m.id?,h.dir)));
            let state = State { visit: p.visit, phase: p.phase, action: m.action, copy: p.copy, nav };
            let old = self.last.replace((c.frame, state));
            if edge(old, c.frame, state) {
                tracing::info!(target:"aurora::qa_local_tool", pid=std::process::id(), egui_pass=c.pass,
                    phase=state.phase.token(), focused_action=state.action.token(),
                    installed_match=state.copy.map(|v| v.installed_match), primary_library_match=state.copy.map(|v| v.primary_library),
                    next_dir=nav.map(|(_,d)| d.token()), "QA_TOOL_PROPERTIES");
            }
        }
        if let Some((seq,_)) = p.result && c.result.is_some_and(|f| f.retained(&out.shapes)) {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !client::session::qa_verify::current(seq) { return; }
            let old = self.last_result.replace((c.frame,p.visit,seq));
            if !old.is_some_and(|(f,v,s)| v==p.visit && s==seq && (f==c.frame || f.checked_add(1)==Some(c.frame))) {
                tracing::info!(target:"aurora::qa_local_tool", pid=std::process::id(), app_id=TARGET, egui_pass=c.pass,
                    phase="installed", installed_match=p.copy.map(|c|c.installed_match),
                    primary_library_match=p.copy.map(|c|c.primary_library), verify_seq=seq.sequence(), account_epoch=seq.account_epoch(), login_epoch=seq.login_epoch(),
                    last_check_drawn=true, "QA_TOOL_PROPERTIES");
            }
        }
    }
}

fn finish_pass(ui: &mut Ui) {
    let ctx = ui.ctx();
    if ctx.viewport_id() != ViewportId::ROOT {
        return;
    }
    let Some(p) = ctx.data_mut(|d| d.remove_temp::<Option<Pending>>(key().with("pending")).flatten()) else { return; };
    let pass = ctx.cumulative_pass_nr();
    let capture = |m: Mark| current_root(ctx.viewport_id(),ctx.will_discard(),pass,m.pass)
        .then(|| OutputInk::capture(ctx,m)).flatten();
    if !admitted() || !super::super::super::handoff::focused(ctx) { return; }
    let focus = p.mark.and_then(capture);
    let result = p.result.and_then(|(_,m)| capture(m));
    if focus.is_none() && result.is_none() { return; }
    let nav = p.route.filter(|_| focus.is_some()).and_then(|h| Some((capture(h.next)?,capture(h.goal)?)));
    ctx.plugin_or_default::<Retained>().lock().check = Some(Checked {
        p, frame: ctx.cumulative_frame_nr(), pass, focus, nav, result,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rows(root: &Path) -> model::InstalledGame {
        model::InstalledGame {
            app_id: TARGET,
            name: String::new(),
            library: root.into(),
            install_dir: root.join("steamapps/common/fixture"),
            size_on_disk: 0,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: Some(0),
            state: model::InstallState::Installed,
        }
    }
    #[test]
    fn w123_properties_record_not_root_fallback() {
        let root = std::env::current_dir().unwrap().join("primary");
        let alt = root.with_file_name("secondary");
        let roots = vec![root.clone(), alt.clone()];
        let a = rows(&root);
        let b = rows(&alt);
        assert_eq!(
            copy_proof(TARGET, &a, &root, &roots, &[a.clone()], true),
            Some(CopyProof {
                installed_match: true,
                primary_library: true
            })
        );
        assert_eq!(
            copy_proof(TARGET, &b, &root, &roots, &[b.clone()], true),
            Some(CopyProof {
                installed_match: true,
                primary_library: false
            })
        );
        for bad in [vec![], vec![a.clone(), b.clone()], vec![b.clone()]] {
            assert!(copy_proof(TARGET, &a, &root, &roots, &bad, true).is_none());
        }
        assert!(copy_proof(0, &a, &root, &roots, &[a.clone()], true).is_none());
        assert!(copy_proof(TARGET, &a, &root, &roots, &[a.clone()], false).is_none());
        let mut stale = a.clone();
        stale.install_dir.push("other");
        assert!(copy_proof(TARGET, &a, &root, &roots, &[stale], true).is_none());
        assert!(copy_proof(TARGET, &a, &root, &[], &[a.clone()], true).is_none());
    }
    #[test]
    fn w123_properties_retained_root_only() {
        assert!(current_root(ViewportId::ROOT, false, 42, 42));
        assert!(!current_root(ViewportId::ROOT, true, 42, 42));
        assert!(!current_root(ViewportId::ROOT, false, 42, 41));
        assert!(!current_root(
            ViewportId::from_hash_of("aux"),
            false,
            42,
            42
        ));
    }
    #[test]
    fn w124_one_registered_hop_only_and_no_neighbor_disclosure() {
        let ids = [1, 2, 3, 4].map(Id::new);
        for (phase, other, goal, forward, backward) in [
            (Phase::Gear, Action::GearOther, Action::GearProperties, Direction::Down, Direction::Up),
            (Phase::Properties, Action::TabOther, Action::TabInstalled, Direction::Rb, Direction::Lb),
        ] {
            let rows = [(ids[0],other,None),(ids[1],other,None),(ids[2],goal,None),(ids[3],other,None)];
            assert_eq!(registered_hop(phase,ids[0],&rows,|_|true),Some((0,1,2,forward)));
            assert_eq!(registered_hop(phase,ids[3],&rows,|_|true),Some((3,2,2,backward)));
            for absent in ids { assert_eq!(registered_hop(phase,ids[0],&rows,|id|id!=absent),None); }
            assert_eq!(registered_hop(phase,ids[2],&rows,|_|true),None);
            assert_eq!(registered_hop(phase,Id::new(9),&rows,|_|true),None);
            assert_eq!(registered_hop(phase,ids[0],&rows[..2],|_|true),None);
            let mut duplicate = rows;
            duplicate[3].1 = goal;
            assert_eq!(registered_hop(phase,ids[0],&duplicate,|_|true),None);
            duplicate[3] = duplicate[0];
            assert_eq!(registered_hop(phase,ids[0],&duplicate,|_|true),None);
            assert_eq!(registered_hop(Phase::Installed,ids[0],&rows,|_|true),None);
        }
    }
    #[test]
    fn w124_last_check_stale_copy_visit_and_replacement_never_match() {
        let old = 11u64;
        let new = 12u64;
        assert!(exact_result((3,9),(3,9),Phase::Installed,Some(old),old));
        assert!(!exact_result((3,9),(3,9),Phase::Installed,None,old));
        assert!(!exact_result((3,9),(3,9),Phase::Installed,Some(new),old));
        assert!(!exact_result((4,9),(3,9),Phase::Installed,Some(old),old));
        assert!(!exact_result((3,9),(3,9),Phase::Properties,Some(old),old));
    }
    #[test]
    fn w124_result_is_the_complete_actual_glyph_not_title_or_overlap() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let rect = Rect::from_min_max(egui::pos2(20.,20.),egui::pos2(240.,64.));
        let mut proof = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(320.,180.))), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(rect);
            let first = ctx.graphics(|g| g.get(ui.layer_id()).map_or(0,|l|l.next_idx().0));
            p.text(rect.center(),egui::Align2::CENTER_CENTER,"Last check fixture",egui::FontId::proportional(13.),egui::Color32::WHITE);
            let probe = |clip, value: &str| Cursor(first).mark(ui,None,rect,clip,Action::LastCheck,Some(value));
            assert!(probe(rect,"Title only").is_none());
            assert!(probe(rect.shrink(1.),"Last check fixture").is_none());
            let mark = probe(rect,"Last check fixture").expect("actual complete value");
            proof = Some(ctx.graphics(|g| {
                let e = g.get(mark.layer).unwrap().all_entries().nth(mark.index).unwrap();
                let Shape::Text(t) = &e.shape else { panic!("not text") };
                OutputInk { glyph: std::sync::Arc::downgrade(&t.galley), ink:mark.ink,rect,clip:e.clip_rect,tail:vec![] }
            }));
            p.text(rect.center(),egui::Align2::CENTER_CENTER,"Last check fixture",egui::FontId::proportional(13.),egui::Color32::WHITE);
            assert!(probe(rect,"Last check fixture").is_none(), "ambiguous result");
        });
        textures.finish(&mut out);
        let proof = proof.unwrap();
        let mut single: Vec<_> = out.shapes.into_iter().filter(|e| matches!(&e.shape, Shape::Text(t) if proof.glyph.ptr_eq(&std::sync::Arc::downgrade(&t.galley)))).take(1).collect();
        assert!(proof.retained(&single));
        single.push(single[0].clone());
        assert!(!proof.retained(&single));
        single[1].shape = Shape::rect_filled(rect,egui::CornerRadius::ZERO,egui::Color32::BLACK);
        assert!(!proof.retained(&single));
        single.pop();
        single[0].clip_rect = Rect::NOTHING;
        assert!(!proof.retained(&single));
        assert!(!proof.retained(&[]));
    }
    #[test]
    fn w123_properties_edges_and_phase_binding() {
        let s = State {
            visit: (1, 3),
            phase: Phase::Gear,
            action: Action::GearProperties,
            copy: None,
            nav: None,
        };
        assert!(edge(None, 11, s));
        assert!(!edge(Some((10, s)), 11, s));
        assert!(!edge(Some((11, s)), 11, s));
        assert!(edge(Some((9, s)), 11, s));
        assert!(edge(Some((10, s)), 11, State { visit: (2, 3), ..s }));
        assert!(!Phase::Gear.accepts(Action::Verify));
        assert!(!Phase::Properties.accepts(Action::GearOther));
        assert!(Phase::Installed.accepts(Action::TabInstalled));
        assert!(Phase::Installed.accepts(Action::Verify));
    }
}
