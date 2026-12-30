//! Private, fixed-target search painter witness. Nothing here changes input, filters,
//! networking or the public QA/screenshot schema. A retained paint is not a presentation.
use super::*;
use crate::bigpicture::focus::Dir;
use egui::{Context, LayerId, Shape, ViewportId, epaint::ClippedShape};

pub(super) const TARGET: AppId = 3029110;

fn admitted() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && client::store::qa_transfers_active()
        && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"))
}
fn eligible(empty: bool, tab: SearchTab, id: AppId, source: Source, owned_visible: bool) -> bool {
    empty && tab == SearchTab::Tools && id == TARGET && source == Source::Library && owned_visible
}

pub(super) fn enabled(ui: &Ui, bp: &BigPicture, f: &Frame) -> bool {
    admitted()
        && !f.app.demo
        && client::store::preview_root().is_none()
        && f.app.state.steam_id != 0
        && bp.active
        && bp.page() == Page::Search
        && !bp.in_game()
        && !bp.is_lock_screen_active()
        && !bp.chat_input_blocked
        && !bp.guide_chord_sheet
        && !bp.osk_open()
        && !bp.search_osk_open
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && bp.game_gear_menu.is_none()
        && bp.library_filter_drawer.is_none()
        && bp.shortcut_picker.is_none()
        && !bp.pin_modal_open()
        && !bp.activate_product.is_open()
        && !bp.cloud_conflict.is_open()
        && !bp.top_level_motion.sliding
        && f.is_steam_skin()
        && ui.ctx().viewport_id() == ViewportId::ROOT
        && ui.layer_id() == LayerId::background()
        && !ui.is_sizing_pass()
        && ui.is_visible()
        && ui.is_enabled()
        && ui.opacity() == 1.0
        && !ui.ctx().will_discard()
        && crate::bigpicture::handoff::focused(ui.ctx())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    empty: bool,
    tab: &'static str,
    ready: bool,
    focus: &'static str,
    visible: bool,
    focused: bool,
    allowed: bool,
    dir: Option<&'static str>,
}

// No shape/text/texture/ID is retained. Capture a short piece of original paint
// geometry anchored by its actual filled backplate. Resolve it uniquely in
// the flattened output, AFTER later chrome, modal, transforms and clippings.
#[derive(Clone, PartialEq)]
struct Foot {
    kind: std::mem::Discriminant<Shape>,
    bounds: Rect,
    clip: Rect,
}
impl Foot {
    fn from(e: &ClippedShape) -> Option<Self> {
        (e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY).then(|| Self {
            kind: std::mem::discriminant(&e.shape),
            bounds: e.shape.visual_bounding_rect(),
            clip: e.clip_rect,
        })
    }
}
#[derive(Clone)]
struct Proof {
    region: Rect,
    base: Rect,
    fill: Color32,
    span: Vec<Foot>,
}
impl Proof {
    fn capture(p: &egui::Painter, first: usize, region: Rect, base: Rect) -> Option<Self> {
        if !region.is_finite()
            || !region.is_positive()
            || !p.clip_rect().contains_rect(region)
            || !p.ctx().content_rect().contains_rect(region)
            || p.layer_id() != LayerId::background()
            || p.ctx()
                .layer_transform_to_global(p.layer_id())
                .unwrap_or_default()
                != egui::emath::TSTransform::IDENTITY
        {
            return None;
        }
        p.ctx().graphics(|g| {
            let list = g.get(p.layer_id())?;
            let mut entries = list.all_entries().skip(first);
            let e = entries.next()?;
            let Shape::Rect(r) = &e.shape else {
                return None;
            };
            if r.rect != base || r.fill.a() == 0 || !e.clip_rect.contains_rect(region) {
                return None;
            }
            let span = std::iter::once(e)
                .chain(entries)
                .map(Foot::from)
                .collect::<Option<Vec<_>>>()?;
            Some(Self {
                region,
                base,
                fill: r.fill,
                span,
            })
        })
    }
    fn retained(&self, shapes: &[ClippedShape]) -> bool {
        let mut spans = shapes.iter().enumerate().filter(|(_, e)| {
            matches!(&e.shape, Shape::Rect(r) if r.rect == self.base && r.fill == self.fill)
                && e.clip_rect.contains_rect(self.region)
        });
        let Some((i, _)) = spans.next() else {
            return false;
        };
        if spans.next().is_some() {
            return false;
        }
        let end = i + self.span.len();
        let Some(span) = shapes.get(i..end) else {
            return false;
        };
        if !self
            .span
            .iter()
            .zip(span)
            .all(|(a, b)| Foot::from(b).as_ref() == Some(a))
        {
            return false;
        }
        !shapes[end..].iter().any(|s| {
            let bb = s.transform_after_tessellation * s.shape.visual_bounding_rect();
            bb.intersect(s.clip_rect)
                .intersect(self.region)
                .is_positive()
        })
    }
}

// Internal equality only: never serialize, format or emit this stamp. The
// complete visibility proof uses its existing Arc, not a new ID inventory.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ScopeStamp {
    owner: Owner,
    visibility: LibraryVisibility,
    visit: u64,
    arrival: u64,
    edit_epoch: u64,
    generation: u64,
}
impl ScopeStamp {
    pub(super) fn new(owner: Owner, visibility: LibraryVisibility, visit: u64,
        arrival: u64, edit_epoch: u64, generation: u64) -> Self {
        Self { owner, visibility, visit, arrival, edit_epoch, generation }
    }
    fn current(&self, bp: &BigPicture) -> bool {
        self.visit == bp.page_focus_epoch && self.arrival == bp.page_since.to_bits()
            && self.edit_epoch == bp.query_changed.to_bits() && bp.query.is_empty()
    }
}

#[derive(Default)]
pub(super) struct Draw {
    pill: Option<Proof>,
    pill_above: bool,
    card: Option<(Id, bool, bool, Proof)>,
    saw_target: bool,
    invalid_target: bool,
    verified_partition: bool,
    grid_focus: Option<(Id, Rect)>,
    tools_branch: bool,
    tools_focus: Option<(Id, Rect)>,
    ambiguous_focus: bool,
    grid_paints: Vec<Proof>,
    focus_paint: Option<(Id, Proof)>,
}
pub(super) fn cursor(p: &egui::Painter) -> usize {
    p.ctx()
        .graphics(|g| g.get(p.layer_id()).map_or(0, |l| l.next_idx().0))
}
impl Draw {
    pub(super) fn partition(&mut self, complete: bool) {
        self.verified_partition = complete;
    }
    pub(super) fn pill(&mut self, p: &egui::Painter, start: usize, rect: Rect) {
        self.pill = Proof::capture(p, start, rect, rect);
        // Only vertical scroll past the top of the real viewport may use the
        // separate deep witness. A fully visible but unproved pill, lateral
        // clipping, transforms or a different layer cannot do so.
        let clip = p.clip_rect().intersect(p.ctx().content_rect());
        self.pill_above = above_clip(rect, clip)
            && p.layer_id() == LayerId::background()
            && p.ctx().layer_transform_to_global(p.layer_id()).unwrap_or_default()
                == egui::emath::TSTransform::IDENTITY;
    }
    pub(super) fn tools_branch(&mut self) {
        self.tools_branch = true;
    }
    pub(super) fn needs_grid_paint(&self) -> bool {
        self.tools_branch && self.verified_partition
    }
    pub(super) fn grid_paint(&mut self, p: &egui::Painter, start: usize, c: &ssv::SearchCardLayout, fid: Id) {
        if !self.needs_grid_paint() { return; }
        let focus = self.tools_focus == Some((fid, c.container));
        if let Some(proof) = Proof::capture(p, start, c.container, c.art_rect) {
            // Keep candidates only for the fully visible cells painted in this
            // pass (bounded by the actual viewport, not the catalog). The first
            // one may subsequently be covered by stationary chrome. Select a
            // retained candidate at output, without recording which card it was.
            // No application identity, text, image, index or count is emitted.
            if focus { self.focus_paint = Some((fid, proof.clone())); }
            self.grid_paints.push(proof);
        }
    }
    pub(super) fn tools_focus(&mut self, fid: Id, rect: Rect) {
        if self.tools_branch {
            self.ambiguous_focus |= self.tools_focus.replace((fid, rect)).is_some();
        }
    }
    pub(super) fn observe_grid(&mut self, bp: &BigPicture, cells: &[ssv::SearchCardLayout]) {
        if let (Some(id), Some((rect, Place::Page))) = (bp.focus.current, bp.focus.focused())
            && cells.iter().any(|c| c.container == rect)
        {
            self.grid_focus = Some((id, rect));
        }
    }
    pub(super) fn is_target(
        empty: bool,
        tab: SearchTab,
        id: AppId,
        source: Source,
        owned_visible: bool,
    ) -> bool {
        eligible(empty, tab, id, source, owned_visible)
    }
    pub(super) fn card(
        &mut self,
        p: &egui::Painter,
        start: usize,
        c: &ssv::SearchCardLayout,
        fid: Id,
        focused: bool,
        allowed: bool,
    ) {
        if self.saw_target {
            self.card = None;
            self.invalid_target = true;
            return;
        }
        self.saw_target = true;
        self.card = Proof::capture(p, start, c.container, c.art_rect)
            .map(|proof| (fid, focused, allowed, proof));
        // A normally clipped target is not negative evidence and may slide
        // into view on a later pass. A full-sized but inexplicably missing
        // paint, or a duplicate, invalidates the independent chain instead.
        self.invalid_target = self.card.is_none()
            && p.clip_rect().contains_rect(c.container)
            && p.ctx().content_rect().contains_rect(c.container);
    }
    pub(super) fn finish(
        self,
        ui: &Ui,
        bp: &BigPicture,
        tab: SearchTab,
        tabs: &[SearchTab],
        ready: bool,
        stamp: Option<ScopeStamp>,
    ) {
        // An incomplete or unverified Tools result is unknown, not an absent target.
        if bp.query.is_empty() && tab == SearchTab::Tools && !self.verified_partition {
            return;
        }
        let grid = self
            .grid_focus
            .filter(|(id, _)| bp.focus.current == Some(*id));
        let focus = if bp.focus.current == Some(top_search_id()) {
            "bar"
        } else if tabs
            .iter()
            .any(|t| bp.focus.current == Some(tab_focus_id(*t)))
        {
            "tab"
        } else if grid.is_some() {
            "grid"
        } else {
            "other"
        };
        // Only advertise a navigation step from an actual registered grid cell
        // on a verified common axis and in the registered geometric direction. Partial graphs
        // (e.g. header not registered yet) are not guessed; no field in that case.
        let (visible, focused, allowed, dir, card) = match self.card {
            Some((id, was_focused, allowed, proof))
                if bp.query.is_empty() && tab == SearchTab::Tools =>
            {
                let focused = was_focused && bp.focus.current == Some(id);
                let dir = if !allowed {
                    None
                } else if focused {
                    Some("none")
                } else {
                    bp.focus
                        .focused()
                        .filter(|(r, place)| {
                            *place == Place::Page
                                && ui.clip_rect().contains_rect(*r)
                                && (grid.is_some() || focus == "tab")
                        })
                        .and_then(|(from, _)| {
                            hint(from, proof.region, bp.focus.demo_direction(id, &[]))
                        })
                };
                (true, focused, allowed, dir, Some(proof))
            }
            // Retain this flag below: legacy QA never emits negative evidence
            // for an ambiguous, transformed or clipped target.
            _ => (false, false, false, None, None),
        };
        let row = Row {
            empty: bp.query.is_empty(),
            tab: match tab {
                SearchTab::All => "all",
                SearchTab::Tools => "tools",
                _ => "other",
            },
            ready,
            focus,
            visible,
            focused,
            allowed,
            dir,
        };
        let ctx = ui.ctx();
        let ambiguous = self.saw_target && card.is_none();
        let focused_grid = self.tools_focus.filter(|(id, rect)| !self.ambiguous_focus
            && rect.is_finite() && rect.is_positive() && bp.focus.current == Some(*id)
            && bp.focus.focused() == Some((*rect, Place::Page)));
        let valid_focus = focus != "other" && bp.focus.focused().is_some_and(|(r, _)|
            r.is_finite() && r.is_positive()) && !self.ambiguous_focus
            && (focus != "grid" || focused_grid.is_some());
        let deep = stamp.filter(|s| s.current(bp) && ready && self.verified_partition
            && self.tools_branch && tab == SearchTab::Tools && bp.query.is_empty())
            .map(|stamp| DeepFrame {
                stamp,
                above: self.pill_above,
                seed_focus: valid_focus,
                grid_focus: focused_grid.is_some(),
                // Offscreen focus is routinely registered during scrolling;
                // it is not actionable. Keep continuity, but only emit when
                // the actual focus and target are both completely visible.
                focus_visible: focused_grid.is_some_and(|(_, rect)|
                    ui.clip_rect().contains_rect(rect) && ctx.content_rect().contains_rect(rect)),
                grid: self.grid_paints,
                focus_paint: self.focus_paint.filter(|(id, _)|
                    focused_grid.is_some_and(|(focus, _)| focus == *id)).map(|(_, proof)| proof),
                invalid_target: self.invalid_target,
            });
        let pending = Pending {
            pass: ctx.cumulative_pass_nr(),
            visit: bp.page_focus_epoch,
            row,
            pill: self.pill,
            card,
            ambiguous,
            deep,
        };
        ctx.plugin_or_default::<Retained>().lock().pending = Some(pending);
    }
}

struct Pending {
    pass: u64,
    visit: u64,
    row: Row,
    pill: Option<Proof>,
    card: Option<Proof>,
    ambiguous: bool,
    deep: Option<DeepFrame>,
}
#[derive(Clone, Copy)]
struct PaintEvidence {
    pill: bool,
    card: bool,
    legacy: bool,
}
impl Pending {
    fn paint_evidence(&self, shapes: &[ClippedShape]) -> PaintEvidence {
        let pill = self.pill.as_ref().is_some_and(|c| c.retained(shapes));
        let card = self.card.as_ref().is_some_and(|c| c.retained(shapes));
        // This remains exactly the original same-pass event's predicate.
        let legacy = !self.ambiguous && pill && (self.card.is_none() || card);
        PaintEvidence {pill, card, legacy}
    }
}
struct DeepFrame {
    stamp: ScopeStamp,
    above: bool,
    seed_focus: bool,
    grid_focus: bool,
    focus_visible: bool,
    grid: Vec<Proof>,
    focus_paint: Option<Proof>,
    invalid_target: bool,
}
struct Confirmed {
    stamp: ScopeStamp,
    pill_pass: u64,
    last_pass: u64,
}
#[derive(Default)]
struct Chain {
    confirmed: Option<Confirmed>,
    last_target: Option<Row>,
}
impl Chain {
    fn observe(&mut self, pass: u64, stamp: ScopeStamp, seed: bool, scrolled: bool) -> Option<u64> {
        let mut prior = self.confirmed.take().filter(|c|
            c.stamp == stamp && c.last_pass.checked_add(1) == Some(pass));
        if prior.is_none() || !scrolled { self.last_target = None; }
        if seed {
            let pill_pass = prior.as_ref().map_or(pass, |c| c.pill_pass);
            self.confirmed = Some(Confirmed {stamp, pill_pass, last_pass: pass});
            return None; // a deep sample may only claim a previous retained pill
        }
        if scrolled && let Some(mut c) = prior.take() {
            c.last_pass = pass;
            let pill_pass = c.pill_pass;
            self.confirmed = Some(c);
            return Some(pill_pass);
        }
        self.last_target = None;
        None
    }
    fn observe_retained(&mut self, p: Pending, paint: PaintEvidence,
        shapes: &[ClippedShape]) -> Option<u64> {
        let Some(deep) = p.deep else { *self = Self::default(); return None; };
        if deep.invalid_target || (p.card.is_some() && !paint.card) {
            *self = Self::default();
            return None;
        }
        // Classification is independent of the target's crop. A retained full
        // pill and the same complete Tools partition remain valid even while
        // the target cell intersects the viewport only partially. This is NOT
        // a target receipt and it does not relax the legacy event's predicate.
        let seed = paint.pill && deep.seed_focus;
        let focus_retained = deep.focus_paint.as_ref().is_some_and(|g| g.retained(shapes));
        let scrolled = deep.above && deep.grid_focus
            && (!deep.focus_visible || focus_retained)
            && deep.grid.iter().any(|g| g.retained(shapes));
        let pill_pass = self.observe(p.pass, deep.stamp, seed, scrolled)?;
        if !deep_sample(p.row, deep.focus_visible && focus_retained, paint.card, p.ambiguous) {
            self.last_target = None;
            return None;
        }
        if self.last_target.replace(p.row) == Some(p.row) { return None; }
        Some(pill_pass)
    }
}
#[derive(Default)]
struct Retained {
    pending: Option<Pending>,
    last: Option<(u64, Row)>,
    chain: Chain,
}
fn above_clip(rect: Rect, clip: Rect) -> bool {
    rect.is_finite() && rect.is_positive() && clip.is_finite() && clip.is_positive()
        && rect.top() < clip.top() && rect.bottom() <= clip.bottom()
        && rect.left() >= clip.left() && rect.right() <= clip.right()
}
fn final_root(root: bool, pass: u64, completed: u64, discard: bool, authorized: bool) -> bool {
    root && !discard && authorized && pass.checked_add(1) == Some(completed)
}
impl egui::Plugin for Retained {
    fn debug_name(&self) -> &'static str {
        "QA local tool Search"
    }
    fn output_hook(&mut self, ctx: &Context, out: &mut egui::FullOutput) {
        // A nested viewport must neither emit nor consume the waiting ROOT sample.
        let root = ctx.viewport_id() == ViewportId::ROOT;
        let completed = ctx.cumulative_pass_nr_for(ViewportId::ROOT);
        if !root { return; }
        // Even a ROOT pass outside Search, or one that never finishes drawing,
        // retires the private continuity chain. No stale geometry can seed it.
        let Some(p) = self.pending.take() else {
            self.chain = Chain::default();
            return;
        };
        if !final_root(
            root,
            p.pass,
            completed,
            out.platform_output.requested_discard(),
            admitted() && crate::bigpicture::handoff::focused(ctx),
        ) {
            self.chain = Chain::default();
            return;
        }
        let paint = p.paint_evidence(&out.shapes);
        let r = p.row;
        let pass = p.pass;
        if paint.legacy {
            // Preserve the original same-pass pill and target proof and its
            // deduplication. The new branch never changes this event.
            let old = self.last.replace((p.visit, r));
            if changed(old, p.visit, r) {
                tracing::info!(target: "aurora::qa_local_tool", pid=std::process::id(),egui_pass=p.pass,
                    query_empty=r.empty,tab=r.tab,ready=r.ready,focus=r.focus,target_visible=r.visible,
                    target_focused=r.focused,target_allowed=r.allowed,next_dir=r.dir,"QA_SEARCH_TOOLS");
            }
        }
        let Some(pill_pass) = self.chain.observe_retained(p, paint, &out.shapes) else { return; };
        tracing::info!(target: "aurora::qa_local_tool", pid=std::process::id(),egui_pass=pass,
            prior_pill_pass=pill_pass,query_empty=r.empty,tab=r.tab,ready=r.ready,focus=r.focus,
            target_visible=r.visible,target_focused=r.focused,target_allowed=r.allowed,next_dir=r.dir,
            "QA_SEARCH_TOOLS_DEEP_TARGET");
    }
}
fn deep_sample(row: Row, visible_focus: bool, retained_target: bool, ambiguous: bool) -> bool {
    row.empty && row.tab == "tools" && row.ready && row.focus == "grid"
        && row.visible && row.allowed && visible_focus && retained_target && !ambiguous
}
fn hint(from: Rect, to: Rect, dir: Option<Dir>) -> Option<&'static str> {
    let offset = to.center() - from.center();
    match dir {
        Some(Dir::Left) if offset.y.abs() < 0.5 && offset.x < -1.0 => Some("left"),
        Some(Dir::Right) if offset.y.abs() < 0.5 && offset.x > 1.0 => Some("right"),
        Some(Dir::Up)
            if from.left().max(to.left()) < from.right().min(to.right()) && offset.y < -1.0 =>
        {
            Some("up")
        }
        Some(Dir::Down)
            if from.left().max(to.left()) < from.right().min(to.right()) && offset.y > 1.0 =>
        {
            Some("down")
        }
        _ => None,
    }
}
fn changed(old: Option<(u64, Row)>, visit: u64, row: Row) -> bool {
    old != Some((visit, row))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn stamp() -> ScopeStamp {
        ScopeStamp::new(Owner {account: 17, language: "english", country: None, online: true,
            demo: false, store_allowed: true}, LibraryVisibility::new(17, 3, Default::default()),
            11, 12, 13, 14)
    }
    fn row() -> Row {
        Row {empty: true, tab: "tools", ready: true, focus: "grid", visible: true,
            focused: false, allowed: true, dir: Some("down")}
    }
    #[test]
    fn w124_deep_tools_chain_requires_prior_consecutive_same_scope() {
        let s = stamp();
        let mut c = Chain::default();
        assert_eq!(c.observe(10, s.clone(), false, true), None); // no full pill yet
        assert_eq!(c.observe(11, s.clone(), true, false), None);
        assert_eq!(c.observe(12, s.clone(), false, true), Some(11));
        assert_eq!(c.observe(13, s.clone(), false, true), Some(11));
        // A missing ROOT pass, failed gate or unretained grid cuts the chain.
        assert_eq!(c.observe(15, s.clone(), false, true), None);
        assert_eq!(c.observe(16, s.clone(), false, true), None);
        c.observe(20, s.clone(), true, false);
        assert_eq!(c.observe(21, s.clone(), false, false), None);
        assert_eq!(c.observe(22, s.clone(), false, true), None);
        for changed in [
            ScopeStamp {owner: Owner {account: 18, ..s.owner.clone()}, ..s.clone()},
            ScopeStamp {visibility: LibraryVisibility::new(17, 3, [22].into_iter().collect()), ..s.clone()},
            ScopeStamp {visit: 21, ..s.clone()}, ScopeStamp {arrival: 22, ..s.clone()},
            ScopeStamp {edit_epoch: 23, ..s.clone()}, ScopeStamp {generation: 24, ..s.clone()},
        ] {
            let mut c = Chain::default();
            c.observe(1, s.clone(), true, false);
            assert_eq!(c.observe(2, changed, false, true), None);
            assert_eq!(c.observe(3, s.clone(), false, true), None); // no resurrection
        }
        let mut c = Chain::default();
        c.observe(u64::MAX, s.clone(), true, false);
        assert_eq!(c.observe(0, s, false, true), None);
    }
    #[test]
    fn w124_deep_target_requires_real_retained_visible_grid_and_card() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let stamp = stamp();
        let mut c = Chain::default();
        let mut pill = None;
        let clip = Rect::from_min_max(pos2(30., 80.), pos2(500., 400.));
        let pill_rect = Rect::from_min_size(pos2(60., 95.), vec2(80., 30.));
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter().with_clip_rect(clip);
            let n = cursor(&p);
            p.rect_filled(pill_rect, 0, Color32::WHITE);
            pill = Proof::capture(&p, n, pill_rect, pill_rect);
        });
        textures.finish(&mut out);
        assert!(pill.unwrap().retained(&out.shapes));
        assert_eq!(c.observe(1, stamp.clone(), true, false), None);
        // Draw the same branch after the header scrolls beyond the clip.
        let above = pill_rect.translate(vec2(0., -75.));
        assert!(above_clip(above, clip));
        assert!(!above_clip(pill_rect, clip));
        assert!(!above_clip(above.translate(vec2(-90., 0.)), clip));
        let mut draw = Draw::default();
        let visible = Rect::from_min_size(pos2(200., 220.), vec2(100., 45.));
        let target = ssv::SearchCardLayout {container: visible, art_rect: visible,
            caption_rect: visible};
        let clipped = Rect::from_min_size(pos2(200., 390.), vec2(100., 45.));
        let fid = Id::new("qa-fixture-target");
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter().with_clip_rect(clip);
            draw.partition(true);
            draw.tools_branch();
            let start = cursor(&p);
            p.rect_filled(above, 0, Color32::WHITE);
            draw.pill(&p, start, above);
            let start = cursor(&p);
            p.rect_filled(clipped, 0, Color32::WHITE);
            assert!(Proof::capture(&p, start, clipped, clipped).is_none());
            let mut clipped_draw = Draw::default();
            let clipped_target = ssv::SearchCardLayout {container: clipped, art_rect: clipped,
                caption_rect: clipped};
            clipped_draw.card(&p,start,&clipped_target,fid,true,true);
            assert!(clipped_draw.saw_target && clipped_draw.card.is_none() && !clipped_draw.invalid_target);
            draw.tools_focus(fid, visible);
            let start = cursor(&p);
            p.rect_filled(visible, 0, Color32::WHITE);
            draw.card(&p,start,&target,fid,true,true);
            draw.grid_paint(&p,start,&target,fid);
        });
        textures.finish(&mut out);
        assert!(draw.pill_above && draw.pill.is_none()); // old event cannot fire
        let grid = draw.grid_paints.into_iter().next().unwrap();
        let focus = draw.focus_paint.unwrap().1;
        let card = draw.card.unwrap().3;
        assert!(grid.retained(&out.shapes) && focus.retained(&out.shapes) && card.retained(&out.shapes));
        assert_eq!(c.observe(2, stamp.clone(), false, draw.pill_above && grid.retained(&out.shapes)), Some(1));
        let r = row();
        assert!(deep_sample(r, focus.retained(&out.shapes), card.retained(&out.shapes), false));
        for r in [Row {empty:false,..r}, Row {tab:"other",..r}, Row {ready:false,..r},
            Row {focus:"other",..r}, Row {visible:false,..r}, Row {allowed:false,..r}] {
            assert!(!deep_sample(r,true,true,false));
        }
        assert!(!deep_sample(r,false,true,false));
        assert!(!deep_sample(r,true,false,false));
        assert!(!deep_sample(r,true,true,true));
        let mut covered = out.shapes.clone();
        covered.push(ClippedShape {clip_rect:visible, shape:Shape::rect_filled(visible,0,Color32::BLACK),
            transform_after_tessellation:egui::emath::TSTransform::IDENTITY});
        assert!(!card.retained(&covered));
        assert_eq!(c.observe(3, stamp.clone(), false, grid.retained(&covered)), None);
        assert_eq!(c.observe(4, stamp, false, true), None);
    }
    #[test]
    fn w124_deep_chain_crosses_partial_target_and_chrome_occluded_first_cell() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let same_stamp = stamp();
        let clip = Rect::from_min_max(pos2(30., 80.), pos2(500., 400.));
        let pill = Rect::from_min_size(pos2(60., 95.), vec2(80., 30.));
        let grid = Rect::from_min_size(pos2(60., 185.), vec2(100., 45.));
        let covered_first = Rect::from_min_size(pos2(60., 90.), vec2(100., 45.));
        let clipped_target = Rect::from_min_size(pos2(220., 385.), vec2(100., 45.));
        let visible_target = Rect::from_min_size(pos2(220., 240.), vec2(100., 45.));
        let other = Id::new("qa-fixture-grid");
        let target = Id::new("qa-fixture-fixed-target");
        let layout = |rect| ssv::SearchCardLayout {container:rect, art_rect:rect, caption_rect:rect};
        let mut render = |pass: u64, partial: bool, above: bool, hide_all: bool| {
            let mut draw = Draw::default();
            let first = if above { covered_first } else { grid };
            let header = if above { pill.translate(vec2(0.,-100.)) } else { pill };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                draw = Draw::default();
                draw.partition(true);
                draw.tools_branch();
                let p = ui.painter().with_clip_rect(clip);
                let start = cursor(&p);
                p.rect_filled(header,0,Color32::WHITE);
                draw.pill(&p,start,header);
                // Intermediate frame's actual focus may already be on the
                // partially clipped target; its logical grid row is real.
                if !partial && !above { draw.tools_focus(other, first); }
                let start = cursor(&p);
                p.rect_filled(first,0,Color32::WHITE);
                draw.grid_paint(&p,start,&layout(first),other);
                if partial || above {
                    let rect = if partial { clipped_target } else { visible_target };
                    draw.tools_focus(target,rect);
                    let start = cursor(&p);
                    p.rect_filled(rect,0,Color32::WHITE);
                    draw.card(&p,start,&layout(rect),target,true,true);
                    draw.grid_paint(&p,start,&layout(rect),target);
                }
                if above {
                    // Stationary chrome is deliberately added after the first
                    // real candidate and target (as in the production root).
                    p.rect_filled(covered_first,0,Color32::BLACK);
                    if hide_all { p.rect_filled(visible_target,0,Color32::BLACK); }
                }
            });
            textures.finish(&mut out);
            let r = if above && !partial { Row {focused:true,dir:Some("none"),..row()} }
                else { Row {visible:false,focused:false,allowed:false,dir:None,..row()} };
            let pending = Pending {
                pass, visit: same_stamp.visit, row:r, pill:draw.pill,
                ambiguous:draw.saw_target && draw.card.is_none(),card:draw.card.map(|(_,_,_,proof)|proof),
                deep:Some(DeepFrame {stamp:same_stamp.clone(), above:draw.pill_above,
                    seed_focus:true, grid_focus:draw.tools_focus.is_some(),focus_visible:!partial,
                    grid:draw.grid_paints,focus_paint:draw.focus_paint.map(|(_,proof)|proof),
                    invalid_target:draw.invalid_target}),
            };
            (pending,out.shapes)
        };
        let mut chain = Chain::default();
        let (initial,shapes) = render(1,false,false,false);
        let paint=initial.paint_evidence(&shapes);
        assert!(paint.pill && paint.legacy && !paint.card);
        assert_eq!(chain.observe_retained(initial,paint,&shapes),None);
        let (middle,shapes) = render(2,true,false,false);
        let paint=middle.paint_evidence(&shapes);
        assert!(middle.ambiguous && !middle.deep.as_ref().unwrap().invalid_target);
        assert!(paint.pill && !paint.legacy && !paint.card); // legacy must not certify crop
        assert_eq!(chain.observe_retained(middle,paint,&shapes),None); // neither deep nor legacy target
        let confirmed=chain.confirmed.as_ref().unwrap();
        assert_eq!((confirmed.pill_pass,confirmed.last_pass),(1,2));
        let (deep,shapes) = render(3,false,true,false);
        let paint=deep.paint_evidence(&shapes);
        assert!(!paint.pill && !paint.legacy && paint.card);
        let candidates=&deep.deep.as_ref().unwrap().grid;
        assert!(!candidates[0].retained(&shapes));
        assert!(candidates[1..].iter().any(|g|g.retained(&shapes)));
        assert_eq!(chain.observe_retained(deep,paint,&shapes),Some(1));
        let (masked,shapes) = render(4,false,true,true);
        let paint=masked.paint_evidence(&shapes);
        assert!(!paint.card && !paint.legacy);
        assert!(!masked.deep.as_ref().unwrap().grid.iter().any(|g|g.retained(&shapes)));
        assert_eq!(chain.observe_retained(masked,paint,&shapes),None);
        assert!(chain.confirmed.is_none());
        let (unseeded,shapes) = render(5,false,true,false);
        let paint=unseeded.paint_evidence(&shapes);
        assert_eq!(chain.observe_retained(unseeded,paint,&shapes),None);
    }
    #[test]
    fn w123_tools_only_fixed_owned_nonhidden_empty_query_source() {
        for tab in SearchTab::WITH_HIDDEN {
            assert_eq!(
                eligible(true, tab, TARGET, Source::Library, true),
                tab == SearchTab::Tools
            );
        }
        for source in [Source::Hidden, Source::Store] {
            assert!(!eligible(true, SearchTab::Tools, TARGET, source, true));
        }
        assert!(!eligible(
            false,
            SearchTab::Tools,
            TARGET,
            Source::Library,
            true
        ));
        assert!(!eligible(
            true,
            SearchTab::Tools,
            TARGET,
            Source::Library,
            false
        ));
        assert!(!eligible(
            true,
            SearchTab::Tools,
            TARGET + 1,
            Source::Library,
            true
        ));
    }
    #[test]
    fn w123_tools_retained_shapes_not_occluded_mutated_or_duplicated() {
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut proof = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter();
            let rect = Rect::from_min_size(pos2(100.0, 120.0), vec2(50.0, 25.0));
            let first = cursor(p);
            p.rect_filled(rect, 0, Color32::WHITE);
            proof = Proof::capture(p, first, rect, rect);
        });
        textures.finish(&mut out);
        let p = proof.unwrap();
        assert!(p.retained(&out.shapes));
        let mut more = out.shapes.clone();
        more.extend(out.shapes.iter().cloned());
        assert!(!p.retained(&more));
        let mut mask = out.shapes.clone();
        mask.push(ClippedShape {
            clip_rect: p.region,
            shape: Shape::rect_filled(p.region.shrink(3.0), 0, Color32::BLACK),
            transform_after_tessellation: egui::emath::TSTransform::IDENTITY,
        });
        assert!(!p.retained(&mask));
        let mut clipped = out.shapes.clone();
        for e in &mut clipped {
            e.clip_rect = p.region.shrink(4.0);
        }
        assert!(!p.retained(&clipped));
        assert!(!p.retained(&[]));
    }
    #[test]
    fn w123_tools_final_root_and_discard() {
        assert!(final_root(true, 17, 18, false, true));
        assert!(!final_root(false, 17, 18, false, true));
        assert!(!final_root(true, 17, 18, true, true));
        assert!(!final_root(true, 17, 18, false, false));
        assert!(!final_root(true, 17, 19, false, true));
        assert!(!final_root(true, u64::MAX, 0, false, true));
    }
    #[test]
    fn w123_tools_dedup_visit_and_axis() {
        let row = Row {
            empty: true,
            tab: "tools",
            ready: true,
            focus: "grid",
            visible: true,
            focused: false,
            allowed: true,
            dir: Some("left"),
        };
        assert!(changed(None, 2, row));
        assert!(!changed(Some((2, row)), 2, row));
        assert!(changed(Some((2, row)), 3, row));
        assert!(changed(
            Some((2, row)),
            2,
            Row {
                focused: true,
                ..row
            }
        ));
        let r = Rect::from_min_size(pos2(10., 10.), vec2(20., 20.));
        assert_eq!(
            hint(r, r.translate(vec2(32., 0.)), Some(Dir::Right)),
            Some("right")
        );
        assert_eq!(
            hint(r, r.translate(vec2(0., 32.)), Some(Dir::Down)),
            Some("down")
        );
        assert_eq!(hint(r, r.translate(vec2(32., 32.)), Some(Dir::Down)), None);
        assert_eq!(hint(r, r.translate(vec2(32., 0.)), Some(Dir::Left)), None);
    }
}
