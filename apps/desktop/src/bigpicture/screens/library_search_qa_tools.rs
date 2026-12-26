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

#[derive(Default)]
pub(super) struct Draw {
    pill: Option<Proof>,
    card: Option<(Id, bool, bool, Proof)>,
    saw_target: bool,
    verified_partition: bool,
    grid_focus: Option<(Id, Rect)>,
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
            return;
        }
        self.saw_target = true;
        self.card = Proof::capture(p, start, c.container, c.art_rect)
            .map(|proof| (fid, focused, allowed, proof));
    }
    pub(super) fn finish(
        self,
        ui: &Ui,
        bp: &BigPicture,
        tab: SearchTab,
        tabs: &[SearchTab],
        ready: bool,
    ) {
        let Some(pill) = self.pill else { return };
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
            _ if self.saw_target => return, // ambiguous, transformed or clipped: not negative evidence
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
        let pending = Pending {
            pass: ctx.cumulative_pass_nr(),
            visit: bp.page_focus_epoch,
            row,
            pill,
            card,
        };
        ctx.plugin_or_default::<Retained>().lock().pending = Some(pending);
    }
}

struct Pending {
    pass: u64,
    visit: u64,
    row: Row,
    pill: Proof,
    card: Option<Proof>,
}
#[derive(Default)]
struct Retained {
    pending: Option<Pending>,
    last: Option<(u64, Row)>,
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
        if !root
            || !self
                .pending
                .as_ref()
                .is_some_and(|p| p.pass.checked_add(1) == Some(completed))
        {
            return;
        }
        let Some(p) = self.pending.take() else { return };
        if !final_root(
            root,
            p.pass,
            completed,
            out.platform_output.requested_discard(),
            admitted() && crate::bigpicture::handoff::focused(ctx),
        ) || !p.pill.retained(&out.shapes)
            || p.card.as_ref().is_some_and(|c| !c.retained(&out.shapes))
        {
            return;
        }
        let r = p.row;
        let old = self.last.replace((p.visit, r));
        if !changed(old, p.visit, r) {
            return;
        }
        tracing::info!(target: "aurora::qa_local_tool", pid=std::process::id(),egui_pass=p.pass,
            query_empty=r.empty,tab=r.tab,ready=r.ready,focus=r.focus,target_visible=r.visible,
            target_focused=r.focused,target_allowed=r.allowed,next_dir=r.dir,"QA_SEARCH_TOOLS");
    }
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
        let mut proof = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter();
            let rect = Rect::from_min_size(pos2(100.0, 120.0), vec2(50.0, 25.0));
            let first = cursor(p);
            p.rect_filled(rect, 0, Color32::WHITE);
            proof = Proof::capture(p, first, rect, rect);
        });
        out.textures_delta.clear();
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
