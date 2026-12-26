//! Fixed-target, private QA evidence for the real Steam detail painter.
//! No input, navigation, UI or physical-output claims. IDs/owner/geometry
//! are used only for local predicates and never included in the receipt.
use super::{AppId, BigPicture, DetailTab, Frame, GameDetailModel, SpPalette, Ui};
use crate::bigpicture::{Page, focus::Place};
use egui::{Context, Id, LayerId, Rect, Shape, ViewportId, epaint::ClippedShape};

const TARGET: AppId = 3029110;

fn admitted() -> bool {
    cfg!(all(target_os = "linux", target_arch = "aarch64"))
        && client::store::qa_transfers_active()
        && std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"))
}

fn target_matches(page: &Page, app: AppId, typed_owned: bool, visible_owner: bool, soundtrack: bool) -> bool {
    *page == Page::Game(TARGET) && app == TARGET && typed_owned && visible_owner && !soundtrack
}

fn clear(bp: &BigPicture, ui: &Ui) -> bool {
    bp.active && bp.is_steam_skin() && !bp.in_game() && !bp.is_deck_preview()
        && !bp.is_lock_screen_active() && !bp.chat_input_blocked && !bp.guide_chord_sheet
        && !bp.top_level_motion.sliding && !bp.pin_modal_open() && !bp.activate_product.is_open()
        && !bp.cloud_conflict.is_open() && bp.shortcut_picker.is_none()
        && bp.library_filter_drawer.is_none() && !bp.launch_dialog && bp.quick_access.is_none()
        && bp.menu.is_none() && bp.game_gear_menu.is_none() && !bp.osk_open()
        && bp.detail_status.is_none() && !bp.search_osk_open
        && crate::bigpicture::qa_state::may_capture(bp)
        && crate::bigpicture::handoff::focused(ui.ctx())
        && ui.ctx().viewport_id() == ViewportId::ROOT && ui.layer_id() == LayerId::background()
        && !ui.ctx().will_discard() && !ui.is_sizing_pass() && ui.is_visible()
        && ui.is_enabled() && ui.opacity() == 1.0
}

pub(super) fn begin(bp: &BigPicture, ui: &Ui, f: &mut Frame<'_>, model: &GameDetailModel) -> Option<Draw> {
    if !admitted() || !clear(bp, ui) || !f.is_steam_skin() || f.app.demo
        || client::store::preview_root().is_some()
        || bp.page() != Page::Game(TARGET) || model.app_id != TARGET || model.is_soundtrack {
        return None;
    }
    let owner = crate::offline_ui::session_owner(&f.app.state)?;
    let typed_owned = f.app.state.apps.as_ref().and_then(|apps| apps.get(&TARGET))
        .is_some_and(|a| a.app_id == TARGET && a.kind.eq_ignore_ascii_case("tool"));
    if !typed_owned { return None; }
    // Use the same real owner-checked hidden snapshot as Search, not titles,
    // a stale visibility cache, a public route string or an inferred tool.
    let visible_owner = crate::bigpicture::screens::with_library(f.app, f.actions, |lib, cx| {
        crate::offline_ui::session_owner(cx.state) == Some(owner)
            && lib.managed_hidden(owner, cx.state.steam_id).is_some_and(|hidden| !hidden.contains(&TARGET))
    }).unwrap_or(false);
    target_matches(&bp.page(), model.app_id, typed_owned, visible_owner, model.is_soundtrack)
        .then(Draw::default)
}

// No raw Shape/text/mesh is saved by the observer. Contiguous anonymous
// footprints uniquely anchor the actual painter's output in the final pass.
#[derive(Clone, PartialEq)]
struct Foot {
    kind: std::mem::Discriminant<Shape>,
    bounds: Rect,
    clip: Rect,
    visible_ink: bool,
}
impl Foot {
    fn from(e: &ClippedShape) -> Option<Self> {
        (e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY).then(|| Self {
            kind: std::mem::discriminant(&e.shape), bounds: e.shape.visual_bounding_rect(), clip: e.clip_rect,
            visible_ink: icon_ink(&e.shape),
        })
    }
}

#[derive(Clone, Copy)]
enum Anchor {
    Face { rect: Rect, fill: egui::Color32 },
    Ink,
}

struct Proof {
    region: Rect,
    anchor: Anchor,
    span: Vec<Foot>,
}

fn text_ink(s: &Shape) -> bool {
    matches!(s, Shape::Text(t) if t.galley.num_vertices != 0 && t.opacity_factor > 0.)
}

fn icon_ink(s: &Shape) -> bool {
    text_ink(s) || matches!(s, Shape::Mesh(m) if !m.indices.is_empty()
        && m.vertices.iter().any(|v| v.color.a() > 0))
}

fn usable_rect(r: Rect) -> bool { r.is_finite() && r.is_positive() }

fn anchor_matches(anchor: Anchor, e: &ClippedShape, region: Rect) -> bool {
    e.transform_after_tessellation == egui::emath::TSTransform::IDENTITY
        && e.clip_rect.contains_rect(region)
        && match anchor {
            Anchor::Face { rect, fill } => matches!(&e.shape, Shape::Rect(r) if r.rect == rect && r.fill == fill),
            Anchor::Ink => text_ink(&e.shape) && e.shape.visual_bounding_rect() == region,
        }
}

fn covers(e: &ClippedShape, region: Rect) -> bool {
    if matches!(e.shape, Shape::Noop) { return false; }
    let bounds = e.transform_after_tessellation * e.shape.visual_bounding_rect();
    !bounds.is_finite() || bounds.intersect(e.clip_rect).intersect(region).is_positive()
}

pub(super) fn cursor(ui: &Ui) -> usize {
    ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(0, |p| p.next_idx().0))
}

impl Proof {
    fn capture_gear(ui: &Ui, first: usize, rect: Rect, focused: bool) -> Option<Self> {
        let clip = ui.clip_rect().intersect(ui.ctx().content_rect());
        let fill = if focused { SpPalette::FOCUS_BG } else { SpPalette::ICON_BTN_BG };
        if !usable_rect(rect) || !clip.contains_rect(rect) || fill.a() == 0 { return None; }
        ui.ctx().graphics(|g| {
            let p = g.get(ui.layer_id())?;
            let mut entries = p.all_entries().skip(first);
            // The actual face may snap at fractional DPR and may follow a shadow.
            let face = entries.find(|e| matches!(&e.shape, Shape::Rect(r)
                if r.fill == fill && r.rect.expand(1.).contains_rect(rect)
                    && rect.expand(1.).contains_rect(r.rect)))?;
            let Shape::Rect(r) = &face.shape else { return None };
            let region = r.rect;
            let anchor = Anchor::Face { rect: region, fill };
            if !usable_rect(region) || !clip.contains_rect(region) || !anchor_matches(anchor, face, region) {
                return None;
            }
            let mut spans = vec![Foot::from(face)?];
            let mut ink = false;
            for e in entries {
                let b = e.shape.visual_bounding_rect();
                if icon_ink(&e.shape) && usable_rect(b) && region.contains_rect(b) && e.clip_rect.contains_rect(b) {
                    ink = true;
                }
                spans.push(Foot::from(e)?);
            }
            ink.then_some(Self { region, anchor, span: spans })
        })
    }

    fn capture_tab(ui: &Ui, first: usize, strip: Rect) -> Option<Self> {
        let clip = ui.clip_rect().intersect(ui.ctx().content_rect());
        if !usable_rect(strip) { return None; }
        ui.ctx().graphics(|g| {
            let p = g.get(ui.layer_id())?;
            let mut entries = p.all_entries().skip(first);
            let e = entries.find(|e| {
                let ink = e.shape.visual_bounding_rect();
                text_ink(&e.shape) && usable_rect(ink) && strip.contains_rect(ink)
                    && clip.contains_rect(ink) && e.clip_rect.contains_rect(ink)
            })?;
            let region = e.shape.visual_bounding_rect();
            let span = std::iter::once(e).chain(entries).map(Foot::from).collect::<Option<Vec<_>>>()?;
            Some(Self { region, anchor: Anchor::Ink, span })
        })
    }

    fn retained(&self, shapes: &[ClippedShape]) -> bool {
        let mut anchors = shapes.iter().enumerate().filter(|(_, e)| anchor_matches(self.anchor, e, self.region));
        let Some((i, _)) = anchors.next() else { return false };
        if anchors.next().is_some() { return false; }
        let Some(end) = i.checked_add(self.span.len()) else { return false };
        let Some(actual) = shapes.get(i..end) else { return false };
        self.span.iter().zip(actual).all(|(a, b)| Foot::from(b).as_ref() == Some(a))
            && !shapes[end..].iter().any(|e| covers(e, self.region))
    }
}

#[derive(Default)]
enum Gear {
    #[default]
    Absent,
    Outside,
    PartialClip,
    Unproven,
    Painted { proof: Proof, id: Id, focused: bool, allowed: bool },
}

#[derive(Default)]
pub(super) struct Draw {
    gear: Gear,
    tab: Option<Proof>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Row {
    target_detail: bool,
    start_allowed: bool,
    focused: &'static str,
    gear_visible: Option<bool>,
    gear_focused: Option<bool>,
    gear_allowed: Option<bool>,
    next_dir: Option<&'static str>,
}

fn visible_fields(gear: &Gear, current: Option<Id>) -> (Option<bool>, Option<bool>, Option<bool>, Option<&'static str>) {
    match gear {
        Gear::Absent => (Some(false), None, Some(false), None),
        // A clipped Focus item may still be logically registered for A. Do
        // not infer whether that offscreen control can be activated.
        Gear::Outside => (Some(false), None, None, None),
        Gear::PartialClip | Gear::Unproven => (None, None, None, None),
        Gear::Painted { id, focused, allowed, .. } => {
            let focused = *focused && current == Some(*id);
            // No speculative path through incomplete focus registrations.
            (Some(true), Some(focused), Some(*allowed), (focused && *allowed).then_some("none"))
        }
    }
}

fn focus_kind(bp: &BigPicture) -> &'static str {
    let Some(id) = bp.focus.current else { return "none" };
    match bp.focus.current_place() {
        Some(Place::Bar) => "bar",
        Some(Place::Page) if id == super::detail_play_id(TARGET) => "primary",
        Some(Place::Page) if id == super::detail_controller_id(TARGET) => "controller",
        Some(Place::Page) if id == super::detail_gear_id(TARGET) => "gear",
        Some(Place::Page) if id == super::detail_stop_id(TARGET) => "stop",
        Some(Place::Page) if DetailTab::ALL.iter().any(|tab| id == tab.id()) => "tab",
        Some(Place::Page) => "body",
        None => "unknown",
    }
}

impl Draw {
    pub(super) fn gear(&mut self, ui: &Ui, first: usize, rect: Rect, clip: Rect,
        id: Id, hit: &crate::bigpicture::focus::Hit) {
        let effective = clip.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        self.gear = if !usable_rect(rect) { Gear::Unproven }
            else if !rect.intersect(effective).is_positive() { Gear::Outside }
            else if !effective.contains_rect(rect) { Gear::PartialClip }
            else if let Some(proof) = Proof::capture_gear(ui, first, rect, hit.focused) {
                let allowed = hit.response.as_ref().is_some_and(|r| r.enabled()
                    && r.layer_id == ui.layer_id() && r.interact_rect.contains_rect(proof.region));
                Gear::Painted { proof, id, focused: hit.focused, allowed }
            } else { Gear::Unproven };
    }

    pub(super) fn tabs(&mut self, ui: &Ui, first: usize, strip: Rect) {
        self.tab = Proof::capture_tab(ui, first, strip);
    }

    pub(super) fn finish(self, ui: &Ui, bp: &BigPicture) {
        if !clear(bp, ui) || bp.page() != Page::Game(TARGET) || matches!(&self.gear, Gear::Unproven) {
            return;
        }
        if self.tab.is_none() && !matches!(&self.gear, Gear::Painted { .. }) { return; }
        let (visible, focused, allowed, dir) = visible_fields(&self.gear, bp.focus.current);
        let row = Row {
            target_detail: true,
            // Exact existing page-input routing predicate, not visibility of the
            // icon or a fabricated button press. The caller stages only idle draw results.
            start_allowed: bp.should_route_start_to_page(&Page::Game(TARGET)),
            focused: focus_kind(bp), gear_visible: visible, gear_focused: focused,
            gear_allowed: allowed, next_dir: dir,
        };
        let ctx = ui.ctx();
        ctx.plugin_or_default::<Retained>().lock().pending = Some(Pending {
            pass: ctx.cumulative_pass_nr(), visit: bp.page_focus_epoch, row, draw: self,
        });
    }
}

struct Pending {
    pass: u64,
    visit: u64,
    row: Row,
    draw: Draw,
}

#[derive(Default)]
struct Retained {
    pending: Option<Pending>,
    last: Option<(u64, u64, Row)>,
}

fn final_root(root: bool, pass: u64, completed: u64, discard: bool, authorized: bool) -> bool {
    root && !discard && authorized && pass.checked_add(1) == Some(completed)
}

fn changed(old: Option<(u64, u64, Row)>, visit: u64, frame: u64, row: Row) -> bool {
    !old.is_some_and(|(v, f, r)| v == visit && r == row && (f == frame || f.checked_add(1) == Some(frame)))
}

impl egui::Plugin for Retained {
    fn debug_name(&self) -> &'static str { "QA local tool Detail" }

    fn output_hook(&mut self, ctx: &Context, out: &mut egui::FullOutput) {
        if ctx.viewport_id() != ViewportId::ROOT { return; }
        let Some(p) = self.pending.take() else { return };
        let completed = ctx.cumulative_pass_nr_for(ViewportId::ROOT);
        if !final_root(true, p.pass, completed, out.platform_output.requested_discard(),
            admitted() && crate::bigpicture::handoff::focused(ctx)) {
            return;
        }
        // Later masks, changed transforms/clips and ambiguous anchors invalidate
        // the observation rather than becoming negative button evidence.
        if p.draw.tab.as_ref().is_some_and(|proof| !proof.retained(&out.shapes)) { return; }
        if let Gear::Painted { proof, .. } = &p.draw.gear {
            if !proof.retained(&out.shapes) { return; }
        }
        let row = p.row;
        let frame = ctx.cumulative_frame_nr_for(ViewportId::ROOT);
        let old = self.last.replace((p.visit, frame, row));
        if !changed(old, p.visit, frame, row) { return; }
        tracing::info!(target: "aurora::qa_local_tool", pid=std::process::id(), egui_pass=p.pass,
            target_detail=row.target_detail, start_allowed=row.start_allowed, focus=row.focused,
            gear_visible=?row.gear_visible, gear_focused=?row.gear_focused, gear_allowed=?row.gear_allowed,
            next_dir=?row.next_dir, "QA_TOOL_DETAIL");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w124_detail_identity_requires_exact_owned_nonhidden_tool() {
        assert!(target_matches(&Page::Game(TARGET), TARGET, true, true, false));
        assert!(!target_matches(&Page::Game(TARGET + 1), TARGET, true, true, false));
        assert!(!target_matches(&Page::Game(TARGET), TARGET + 1, true, true, false));
        assert!(!target_matches(&Page::Game(TARGET), TARGET, false, true, false));
        assert!(!target_matches(&Page::Game(TARGET), TARGET, true, false, false));
        assert!(!target_matches(&Page::Game(TARGET), TARGET, true, true, true));
        assert!(!target_matches(&Page::Search, TARGET, true, true, false));
    }

    #[test]
    fn w124_detail_retained_gate_and_missing_button_do_not_imply_start_disabled() {
        assert!(final_root(true, 7, 8, false, true));
        assert!(!final_root(false, 7, 8, false, true));
        assert!(!final_root(true, 7, 9, false, true));
        assert!(!final_root(true, 7, 8, true, true));
        assert!(!final_root(true, 7, 8, false, false));
        let fields = visible_fields(&Gear::Outside, None);
        assert_eq!(fields, (Some(false), None, None, None));
        assert_eq!(visible_fields(&Gear::PartialClip, None), (None, None, None, None));
        let row = Row { target_detail: true, start_allowed: true, focused: "body",
            gear_visible: fields.0, gear_focused: fields.1, gear_allowed: fields.2, next_dir: fields.3 };
        assert!(!changed(Some((2, 3, row)), 2, 4, row));
        assert!(changed(Some((2, 3, row)), 3, 4, row));
        assert!(changed(Some((2, 3, row)), 2, 5, row));
        assert!(changed(Some((2, 3, row)), 2, 4, Row { start_allowed: false, ..row }));
    }

    #[test]
    fn w124_detail_footprint_rejects_cover_clipping_and_duplicate() {
        let rect = Rect::from_min_size(egui::pos2(40., 30.), egui::vec2(30., 30.));
        let e = ClippedShape { clip_rect: rect, shape: Shape::rect_filled(rect, 0, egui::Color32::WHITE),
            transform_after_tessellation: egui::emath::TSTransform::IDENTITY };
        let proof = Proof { region: rect, anchor: Anchor::Face { rect, fill: egui::Color32::WHITE },
            span: vec![Foot::from(&e).unwrap()] };
        assert!(proof.retained(&[e.clone()]));
        let id = Id::unique("fixture-gear");
        let gear = Gear::Painted { proof: Proof {
            region: rect, anchor: Anchor::Face { rect, fill: egui::Color32::WHITE },
            span: vec![Foot::from(&e).unwrap()],
        }, id, focused: true, allowed: true };
        assert_eq!(visible_fields(&gear, Some(id)), (Some(true), Some(true), Some(true), Some("none")));
        assert_eq!(visible_fields(&gear, None), (Some(true), Some(false), Some(true), None));
        assert!(!proof.retained(&[e.clone(), e.clone()]));
        let mask = ClippedShape { clip_rect: rect, shape: Shape::rect_filled(rect.shrink(2.), 0, egui::Color32::BLACK),
            transform_after_tessellation: egui::emath::TSTransform::IDENTITY };
        assert!(!proof.retained(&[e.clone(), mask]));
        let mut clipped = e.clone();
        clipped.clip_rect = rect.shrink(1.);
        assert!(!proof.retained(&[clipped]));
    }
}
