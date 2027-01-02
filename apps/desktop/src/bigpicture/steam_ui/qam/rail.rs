//! Geometry and focus arbitration from the M4 right QAM shell (10e5ecb6).
//! The host retains the tab enum, visible/Decky selection, per-tab focus
//! storage, banner/layout painting, and page/action dispatch.

use egui::{Id, Rect, Ui};
#[cfg(test)]
use egui::pos2;

use super::super::super::focus::{Dir, Focus, Place};
#[cfg(test)]
use super::super::super::steam_skin::SpMetrics;
use super::super::{chrome, primitives};

// Historical full-width test model. These are no longer mistaken for the
// real width selector: the production output profile is in panel_paint.
#[cfg(test)]
const NATIVE_QAM_WIDTH_RATIO: f32 = 660.0 / 1920.0;
#[cfg(test)]
const NATIVE_QAM_RAIL_RATIO: f32 = 90.0 / 1920.0;

/// Compute the actual paintable part of a row without disturbing its navigation slot.
pub(super) fn visible_row(row: Rect, viewport: Rect, ui_clip: Rect) -> Option<Rect> {
    let clip = row.intersect(viewport).intersect(ui_clip);
    clip.is_positive().then_some(clip)
}

/// Activity cards and controls use the same *complete* rect for painting and
/// input. A clipped row remains registered for D-pad reveal, not activation.
pub(crate) fn complete_activity_row(row: Rect, viewport: Rect) -> Option<Rect> {
    (primitives::rect_is_finite(row)
        && primitives::rect_is_finite(viewport)
        && row.is_positive()
        && viewport.contains_rect(row))
        .then_some(row)
}

/// Fit a complete row only when the aperture itself is too shallow for
/// its normal pitch. A partially scrolled card keeps exactly the same pitch.
pub(crate) fn adaptive_activity_height(nominal: f32, view: f32) -> f32 {
    let floor = crate::bigpicture::paint::MIN_HIT_TARGET_PX;
    if view.is_finite() && view >= floor && view < nominal {
        (view - 0.5).max(floor)
    } else {
        nominal
    }
}

/// Whole-row bottom-clipping guard shared across QAM panes: prevents half-line
/// text slices (e.g., `刷新设备` cut across the bottom edge above the footer bar).
pub(crate) fn visible_whole_row(
    row: Rect,
    viewport: Rect,
    ui_clip: Rect,
    allow_partial_bottom: bool,
) -> Option<Rect> {
    let effective = viewport.intersect(ui_clip);
    match super::panel_paint::row_clip_decision(row, effective, allow_partial_bottom) {
        super::panel_paint::RowVisibility::Paint(clip) => Some(clip),
        _ => None,
    }
}

/// Use the standard launcher shell or the output-bound native game drawer
/// profile. Both use the same calibrated vertical/control scale.
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_calibrated_qam_layout(
    screen: Rect,
    raw_scale: f32,
    pixels_per_point: f32,
    ui_text_scale_pct: u8,
    high_contrast: bool,
    extent: f32,
    is_ingame_drawer: bool,
) -> (QamLayout, f32) {
    // Launcher callers pass `drawer_screen` which already excludes the global
    // footer bar (40..41.5 CSS px). Reconstruct the full-viewport height when
    // deriving the `1.42×` reference unit so launcher and in-game share one scale
    // (`760.56 - 41.5 = 719.06` yields exact `1.42x` for both 40 and 41.5 CSS footers).
    let full_for_scale = if is_ingame_drawer || !primitives::rect_is_finite(screen) {
        screen
    } else {
        let full_h = screen.height() * (760.56 / 719.06);
        Rect::from_min_size(screen.min, egui::vec2(screen.width(), full_h))
    };
    let cal_scale = super::panel_paint::qam_calibrated_scale(
        full_for_scale,
        raw_scale,
        pixels_per_point,
        ui_text_scale_pct,
        high_contrast,
    );
    let header_h = if is_ingame_drawer {
        0.0
    } else {
        chrome::header_height(screen, cal_scale)
    };
    let footer_h = if is_ingame_drawer {
        chrome::footer_height(screen, cal_scale)
    } else {
        0.0
    };
    let g = super::panel_paint::compute_steam_qam_layout_for_output(
        screen,
        header_h,
        footer_h,
        cal_scale,
        extent,
        is_ingame_drawer,
        pixels_per_point,
    );
    (QamLayout::from_shell(g), cal_scale)
}

/// Launcher composition has two rectangles: the full output in egui points
/// (scale reference) and the area ROOT reserved between its shared chrome bars
/// (paint, scrim, scroll and hit bounds). They are from the same layout pass.
#[derive(Clone, Copy)]
pub(in crate::bigpicture) struct LauncherQamFrame {
    pub full: Rect,
    pub body: Rect,
    pub picture_scale: f32,
    pub auto_view: bool,
}

impl LauncherQamFrame {
    pub(in crate::bigpicture) fn layout(
        self,
        pixels_per_point: f32,
        ui_text_scale_pct: u8,
        high_contrast: bool,
        extent: f32,
    ) -> (QamLayout, f32) {
        use super::panel_paint::{REFERENCE_DPR, compute_steam_qam_layout, sanitize_scale};

        let picture = sanitize_scale(self.picture_scale);
        let base = if self.auto_view && !high_contrast
            && primitives::rect_is_finite(self.full) && self.full.is_positive()
            && pixels_per_point.is_finite() && pixels_per_point > 0.0
        {
            // The full output is already in logical points. The 1080p
            // reference in physical pixels converts to points just once,
            // including the historical one-physical-pixel-per-CSS floor.
            let fit = (self.full.width() / 1920.0).min(self.full.height() / 1080.0);
            (fit * REFERENCE_DPR).max(pixels_per_point.recip())
        } else {
            picture
        };
        let scale = if high_contrast {
            picture
        } else {
            sanitize_scale(base * f32::from(ui_text_scale_pct.clamp(75, 200)) / 100.0)
        };
        let bounds = if primitives::rect_is_finite(self.full)
            && primitives::rect_is_finite(self.body)
        {
            self.body.intersect(self.full)
        } else {
            Rect::ZERO
        };
        // The live ROOT footer and header are already excluded. In
        // particular, do not back-solve the output height from this strip.
        let shell = compute_steam_qam_layout(bounds, 0.0, 0.0, scale, extent, false);
        (QamLayout::from_shell(shell), scale)
    }
}

/// Compute vertically centered `64 CSS px` (`91px` @ 1.42×) rail slots using the shared
/// [`super::panel_paint::compute_rail_slots`] geometry (works for both 6 stock and 7 tabs).
pub(crate) fn compute_calibrated_rail_slots<T: Copy>(
    rail_rect: Rect,
    tabs: &[T],
    calibrated_scale: f32,
) -> Vec<QamRailSlot<T>> {
    super::panel_paint::compute_rail_slots(rail_rect, tabs.len(), calibrated_scale)
        .into_iter()
        .zip(tabs.iter().copied())
        .map(|(rect, tab)| QamRailSlot { tab, rect })
        .collect()
}

/// The actual painted rail belongs to one drawer/surface and one ordered
/// sequence of logical IDs, including the real clipped viewport. A new set or
/// geometry cannot inherit the old pointer release (nor a queued controller
/// confirm). The host still owns tab availability and B routing.
#[derive(Default)]
pub(crate) struct RailPresentation {
    last: Option<RailPresentationFrame>,
}
#[derive(PartialEq)]
struct RailPresentationFrame {
    scope: Id,
    visit: u64,
    frame: u64,
    clip: Rect,
    slots: Vec<QamRailSlot<Id>>,
}
impl RailPresentation {
    pub(crate) fn retire(&mut self) { self.last=None; }
    /// (same visit, same actual geometry into an adjacent visit). The
    /// second arm is for the already-confirmed Decky focus-only handoff,
    /// never a fresh click or controller confirm.
    pub(crate) fn observe(&mut self, scope: Id, visit: u64, frame: u64, clip: Rect,
        slots: Vec<QamRailSlot<Id>>, live: bool) -> (bool, bool)
    {
        if !live || !clip.is_positive() || !primitives::rect_is_finite(clip) || slots.is_empty() {
            self.retire();
            return (false, false);
        }
        let continuous = self.last.as_ref().filter(|old| old.scope == scope
            && old.frame.checked_add(1) == Some(frame) && old.clip == clip && old.slots == slots);
        let ready = continuous.is_some_and(|old| old.visit == visit);
        let handoff = continuous.is_some_and(|old| old.visit.wrapping_add(1).max(1) == visit);
        self.last = Some(RailPresentationFrame { scope, visit, frame, clip, slots });
        (ready, handoff)
    }
}

/// A vertical step uses adjacent physical bands, never skipping a clipped
/// neighbor or synthesizing a destination from logical availability alone.
pub(crate) fn presented_neighbor<T: Copy + Eq>(tabs: &[T], current: T, delta: i32,
    complete: impl Fn(T) -> bool) -> Option<T> {
    let pos = tabs.iter().position(|&tab| tab == current)?;
    if !complete(current) || !matches!(delta, -1 | 1) { return None; }
    let next = tabs[(pos as i32 + delta).rem_euclid(tabs.len() as i32) as usize];
    (next != current && complete(next)).then_some(next)
}

/// Virtual rail geometry remains registered for logical focus; the actual
/// visible whole slot is the only touch or controller-confirm target.
pub(crate) fn complete_rail_slot(rect:Rect, clip:Rect, paint_clip:Rect)->bool {
    primitives::rect_is_finite(rect)&&primitives::rect_is_finite(clip)
        &&primitives::rect_is_finite(paint_clip)&&rect.is_positive()
        &&clip.contains_rect(rect)&&paint_clip.contains_rect(rect)
}

/// One uninterrupted projected primary contact inside a single whole painted
/// band. Egui's click slop and the terminal up alone don't reveal a brief
/// excursion into another band (notably Help/Decky on a compact rail).
#[derive(Clone, Copy)]
struct RailContact {
    frame: u64,
    rect: Option<Rect>,
    ppp: u32,
    armed: bool,
    released: bool,
}

impl RailContact {
    fn observe(
        prior: Option<Self>,
        frame: u64,
        rect: Option<Rect>,
        ppp: u32,
        events: &[egui::Event],
    ) -> Self {
        let mut next = Self { frame, rect, ppp, armed: false, released: false };
        let Some(rect) = rect else { return next; };
        let Some(old) = prior.filter(|old| old.rect == Some(rect) && old.ppp == ppp) else {
            return next;
        };
        if old.frame == frame { return old; }
        if old.frame.checked_add(1) != Some(frame) { return next; }

        // The seam belongs to the band below. The upper band's physical up
        // must not get selected merely because Rect::contains is inclusive.
        let inside = |p: egui::Pos2| rect.contains(p) && p.y < rect.bottom();
        next.armed = old.armed;
        for event in events {
            match *event {
                egui::Event::PointerMoved(pos) if !inside(pos) => next.armed = false,
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed: true, ..
                } => {
                    next.armed = inside(pos);
                    next.released = false;
                }
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed: false, ..
                } => {
                    next.released = next.armed && inside(pos);
                    next.armed = false;
                }
                // Existing Focus projection handles Cancel, contact
                // identity and native End/Gone+up ordering.
                _ => {}
            }
        }
        next
    }
}

fn witness_rail_contact(ui: &Ui, id: Id, rect: Option<Rect>) -> Option<Rect> {
    let ctx = ui.ctx();
    let key = id.with(("qam-rail-primary", ctx.viewport_id()));
    let frame = ctx.cumulative_frame_nr();
    let ppp = ctx.pixels_per_point().to_bits();
    let old = ctx.data(|d| d.get_temp::<RailContact>(key));
    let next = ui.input(|i| RailContact::observe(old, frame, rect, ppp, &i.raw.events));
    ctx.data_mut(|d| d.insert_temp(key, next));
    next.rect.filter(|_| next.released)
}

pub(crate) fn register_rail_slot(ui:&Ui,focus:&mut Focus,id:Id,rect:Rect,clip:Rect,paint_clip:Rect,active:bool)
    -> (super::super::super::focus::Hit,bool)
{
    let complete=active&&ui.is_enabled()&&ui.is_visible()&&!ui.ctx().will_discard()
        &&complete_rail_slot(rect,clip.intersect(ui.clip_rect()),paint_clip);
    // Focus::item intentionally accepts controller on virtual rows for reveal;
    // rail has no reveal action, so consume the clipped A before registering.
    if !complete && focus.current==Some(id){focus.take_press();}
    // A short up outside the slot may still be assigned to its original
    // egui down ID. Require the physical up inside the same painted band;
    // retain the logical/controller path for a fully visible rail slot.
    focus.witness_next_pointer_click(id, witness_rail_contact(ui, id, complete.then_some(rect)));
    let hit = focus.item_with_terminal_up(
        ui, id, rect, if complete { clip.intersect(paint_clip) } else { Rect::NOTHING }, Place::Bar,
    );
    (hit,complete)
}

/// The right-hand QAM drawer and its inner-left rail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QamLayout {
    /// Scrim area: the screen strip the drawer may occupy, already clamped
    /// between the global chrome bars (zero duplicate footer inside).
    pub bounds: Rect,
    pub panel_rect: Rect,
    pub rail_rect: Rect,
    pub divider_x: f32,
    pub content_pane: Rect,
    pub header_rect: Rect,
    /// Scrolling body viewport below the QAM-local heading; extends to
    /// the panel bottom (no embedded footer reserved).
    pub viewport: Rect,
}

impl QamLayout {
    fn from_shell(shell: super::panel_paint::QamShellGeometry) -> Self {
        Self {
            bounds: shell.bounds,
            panel_rect: shell.panel_rect,
            rail_rect: shell.rail_rect,
            divider_x: shell.divider_x,
            content_pane: shell.content_pane,
            header_rect: shell.header_rect,
            viewport: shell.viewport,
        }
    }

    pub(crate) fn visible_panel(self) -> Rect {
        self.panel_rect.intersect(self.bounds)
    }
}

/// Hitbox for one vertical `64px` (min `48px`) rail icon slot on the inner-left edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct QamRailSlot<T> {
    pub tab: T,
    pub rect: Rect,
}

/// Compute the QAM layout between the shared top and bottom bars (zero
/// duplicate footer). The drawer and its inner heading are calibrated
/// locally; the shared bars, outer panel bounds, and control scale are not.
///
/// - Launcher (`is_ingame_drawer == false`): `screen` is the launcher
///   `drawer_screen` (full top, ending above the global footer), so the
///   panel occupies `screen.top() + header_h .. screen.bottom()`.
/// - In-game (`is_ingame_drawer == true`): `screen` is the full game
///   surface, so the panel occupies
///   `screen.top() .. screen.bottom() - footer_h`, leaving the bottom
///   strip to the single global `chrome::draw_footer_bar`.
///
/// `extent` is the slide-in fraction (`0` = fully off the right edge,
/// `1` = flush). At every extent the drawer keeps the larger of its
/// scale-aware logical width and the native horizontal floor. A narrow
/// viewport caps the drawer at 90%, shrinking both panes proportionally.
#[cfg(test)]
pub(crate) fn compute_qam_layout(
    screen: Rect,
    scale: f32,
    extent: f32,
    is_ingame_drawer: bool,
) -> QamLayout {
    let s = primitives::sanitize_scale(scale);
    let e = if extent.is_finite() {
        extent.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (top, bottom) = if is_ingame_drawer {
        (
            screen.top(),
            screen.bottom() - chrome::footer_height(screen, s),
        )
    } else {
        (
            screen.top() + chrome::header_height(screen, s),
            screen.bottom(),
        )
    };
    // A compact/resizing window can be shorter than the scaled header or footer.
    let screen_bottom = screen.bottom().max(screen.top());
    let top = top.clamp(screen.top(), screen_bottom);
    let bottom = bottom.clamp(top, screen_bottom);
    let bounds = Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), bottom));

    let screen_w = screen.width().max(0.0);
    let desired_width = (SpMetrics::QAM_TOTAL_WIDTH * s).max(screen_w * NATIVE_QAM_WIDTH_RATIO);
    let desired_rail = (SpMetrics::QAM_RAIL_WIDTH * s).max(screen_w * NATIVE_QAM_RAIL_RATIO);
    let width = desired_width.min(screen_w * 0.90);
    let rail_w = desired_rail * (width / desired_width);
    let panel_rect = Rect::from_min_max(
        pos2(screen.right() - width * e, top),
        pos2(screen.right() + width * (1.0 - e), bottom),
    );
    let rail_rect = Rect::from_min_max(
        panel_rect.min,
        pos2(panel_rect.left() + rail_w, panel_rect.bottom()),
    );
    let content_pane =
        Rect::from_min_max(pos2(rail_rect.right(), panel_rect.top()), panel_rect.max);
    // R8 retained the older 1.495x title while the native-width panel's
    // content pane now represents ~1.90x. Calibrate the title alone, without
    // moving the shared chrome or making the live body controls larger.
    let chrome_top = chrome::header_height(screen, s);
    let nominal_body = SpMetrics::QAM_TOTAL_WIDTH - SpMetrics::QAM_RAIL_WIDTH;
    let desired_title = primitives::sanitize_scale((content_pane.width() / nominal_body).max(s));
    // Leave a standard row plus its leading/clearance in the viewport when
    // the original layout had the space. Continuous fit avoids a jump at
    // the short-screen boundary, and never enlarges an already tight header.
    let reserve = (SpMetrics::FIELD_ROW_HEIGHT + 24.0) * s;
    let max_fit = ((content_pane.height() - reserve + chrome_top)
        / (SpMetrics::HEADER_HEIGHT + SpMetrics::QAM_HEADER_HEIGHT))
        .max(s);
    let title_scale = desired_title.min(max_fit);
    let local_top = (chrome::header_height(screen, title_scale) - chrome_top).max(0.0);
    let header_top = (content_pane.top() + local_top).min(content_pane.bottom());
    let header_bottom = (header_top + SpMetrics::QAM_HEADER_HEIGHT * title_scale)
        .min(content_pane.bottom());
    let header_rect = Rect::from_min_max(
        pos2(content_pane.left(), header_top),
        pos2(content_pane.right(), header_bottom),
    );
    let viewport = Rect::from_min_max(
        pos2(content_pane.left(), header_rect.bottom()),
        content_pane.max,
    );
    QamLayout {
        bounds,
        panel_rect,
        rail_rect,
        divider_x: rail_rect.right(),
        content_pane,
        header_rect,
        viewport,
    }
}

/// Compute non-overlapping vertical icon slots strictly inside `rail_rect`:
/// `64px * scale` tall each, vertically centered with an optional bottom dock.
/// Short viewports shrink the slots together so that they never overlap or
/// escape the rail.
#[cfg(test)]
pub(crate) fn compute_qam_rail_slots<T: Copy>(
    rail_rect: Rect,
    tabs: &[T],
    scale: f32,
    dock_last: bool,
) -> Vec<QamRailSlot<T>> {
    if tabs.is_empty() || !primitives::rect_is_finite(rail_rect) {
        return Vec::new();
    }
    let s = primitives::sanitize_scale(scale);
    let pad = (8.0 * s).min(rail_rect.height() * 0.05);
    let inner_top = rail_rect.top() + pad;
    let inner_bottom = rail_rect.bottom() - pad;
    let usable_h = (inner_bottom - inner_top).max(0.0);
    let slot_h = (SpMetrics::QAM_RAIL_TAB_HEIGHT * s).min(usable_h / tabs.len() as f32);
    let main_count = tabs.len() - usize::from(dock_last);
    let main_height = main_count as f32 * slot_h;
    let main_end = if dock_last { inner_bottom - slot_h } else { inner_bottom };
    // Keep the ordinary stack centered at the same location when Decky is
    // toggled, unless a compact rail needs the available space above its dock.
    let centered_top = rail_rect.center().y - main_height * 0.5;
    let main_top = centered_top.min(main_end - main_height).max(inner_top);
    tabs.iter()
        .enumerate()
        .map(|(i, &tab)| {
            let (top, bottom) = if i == main_count {
                (main_end, inner_bottom)
            } else {
                let top = (main_top + i as f32 * slot_h).min(main_end);
                let bottom = (main_top + (i + 1) as f32 * slot_h).min(main_end);
                (top, bottom)
            };
            QamRailSlot {
                tab,
                rect: Rect::from_min_max(pos2(rail_rect.left(), top), pos2(rail_rect.right(), bottom)),
            }
        })
        .collect()
}

/// Use the six measured Odin bands. A five-entry legacy slice reserves the
/// Media band; the full route fills it without moving Help or the Decky dock.
#[cfg(test)]
pub(crate) fn compute_native_qam_stock_slots<T: Copy>(
    rail_rect: Rect,
    tabs: &[T],
    scale: f32,
    dock_last: bool,
) -> Vec<QamRailSlot<T>> {
    let stock_count = tabs.len().saturating_sub(usize::from(dock_last));
    // Same-device 1920x1080 o-67..o-72: approximately 121.5px per
    // selected band, with a 90px rail. The body/UI scale is unchanged.
    const NATIVE_SLOT_TO_RAIL_WIDTH: f32 = 121.5 / 90.0;

    let mut slots = compute_qam_rail_slots(rail_rect, tabs, scale, dock_last);
    if !(5..=6).contains(&stock_count) || slots.len() != tabs.len() {
        return slots;
    }
    let s = primitives::sanitize_scale(scale);
    let pad = (8.0 * s).min(rail_rect.height() * 0.05);
    let slot_h = (SpMetrics::QAM_RAIL_TAB_HEIGHT * s)
        .max(rail_rect.width() * NATIVE_SLOT_TO_RAIL_WIDTH);
    let limit = slots.get(stock_count).map_or(rail_rect.bottom() - pad, |dock| dock.rect.top());
    // All six live highlight/hit bands share the available rail. Shrink or
    // slide the stack continuously when a dock or zoom consumes its margin;
    // the older five-entry route still preserves its intentional Media gap.
    if stock_count == 6 {
        let start = rail_rect.top() + pad;
        let (top, h) = six_band_stack(start, limit, rail_rect.center().y, slot_h);
        for (i, slot) in slots[..stock_count].iter_mut().enumerate() {
            slot.rect = Rect::from_min_max(
                pos2(rail_rect.left(), (top + i as f32 * h).min(limit)),
                pos2(rail_rect.right(), (top + (i + 1) as f32 * h).min(limit)),
            );
        }
        return slots;
    }
    let top = rail_rect.center().y - 3.0 * slot_h;
    let stock_bottom = top + 6.0 * slot_h;
    if top < rail_rect.top() + pad || stock_bottom > limit {
        return slots;
    }
    for (i, slot) in slots[..stock_count].iter_mut().enumerate() {
        let band = if stock_count == 5 && i == 4 { 5 } else { i };
        slot.rect = Rect::from_min_max(
            pos2(rail_rect.left(), top + band as f32 * slot_h),
            pos2(rail_rect.right(), top + (band + 1) as f32 * slot_h),
        );
    }
    slots
}

#[cfg(test)]
fn six_band_stack(start: f32, end: f32, center: f32, preferred: f32) -> (f32, f32) {
    let h = preferred.min((end - start).max(0.0) / 6.0);
    let top = (center - 3.0*h).clamp(start, (end - 6.0*h).max(start));
    (top, h)
}

/// Mirrored inner-left rail horizontal D-pad arbitration:
/// - On the selected rail tab: `Dir::Right` requests content entry;
///   `begin_focus` uses the first actual page row, not geometric proximity.
/// - On an unselected (for example, hovered) tab, Right first reanchors to
///   the displayed page's tab instead of entering a different tab's body.
///   Left stays on the rail; Up/Down pass through.
/// - On a steppable slider/choice in the content pane: `Dir::Left`/
///   `Dir::Right` steps the value (`(None, ±1, None)`).
/// - On a non-steppable row in the content pane: `Dir::Left` jumps directly
///   to `active_tab_id` (`(None, 0, Some(active_tab_id))`); `Dir::Right`
///   stays in the pane. An empty pane leaves focus on the rail.
fn resolve_qam_horizontal_nav(
    dir: Option<Dir>,
    prev_focus: Option<Id>,
    prev_is_rail_tab: bool,
    prev_is_steppable: bool,
    active_tab_id: Id,
) -> (Option<Dir>, i32, Option<Id>) {
    if prev_is_rail_tab {
        return match dir {
            Some(Dir::Right) if prev_focus != Some(active_tab_id) => (None, 0, Some(active_tab_id)),
            Some(Dir::Left | Dir::Right) => (None, 0, None),
            other => (other, 0, None),
        };
    }
    if prev_is_steppable && prev_focus.is_some() {
        return match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        };
    }
    match dir {
        Some(Dir::Left) => (None, 0, Some(active_tab_id)),
        Some(Dir::Right) => (None, 0, None),
        other => (other, 0, None),
    }
}

/// Values from the caller's actual visible tab set and pending input.
/// The caller still selects the active tab and establishes Decky subpage focus.
pub(crate) struct RailInput<'a> {
    pub preferred_entry: &'a [Id],
    pub visible_tabs: &'a [Id],
    pub active_tab: Id,
    pub decky_subpage: bool,
    pub dir: Option<Dir>,
    pub pressed: bool,
    pub active: bool,
}

pub(crate) struct RailFrame {
    pub entered_empty: bool,
    pub previous_focus: Option<Id>,
    pub step: (Option<Id>, i32),
}

/// Invoke once before registering rail/content widgets. Uses the real prior
/// focus data, including the host's steppable marks. Restore the same focus
/// object into its previous section at frame end as before.
pub(crate) fn begin_focus(ui: &Ui, focus: &mut Focus, input: RailInput<'_>) -> RailFrame {
    let previous_focus = focus.current;
    let aurora_close = Id::unique(("bp-qa", "close"));
    let was_rail = previous_focus.is_some_and(|id| input.visible_tabs.contains(&id));
    // The last real Bar may have vanished as Voice/Decky availability
    // contracts. Its ID is not a steppable body control, even though it
    // is absent from today's active list. Do not step its former geometry.
    let retired_rail=!input.decky_subpage
        && (!input.visible_tabs.contains(&input.active_tab)
            || (!was_rail && previous_focus.is_some() && focus.current_place()==Some(Place::Bar)));
    if retired_rail {
        focus.begin_drawer(ui,None,false,|id|!input.visible_tabs.contains(&id),false);
        focus.current=input.visible_tabs.contains(&input.active_tab).then_some(input.active_tab);
        focus.by_pointer=false;
        focus.moved=true;
        focus.take_press();
        focus.retire_drawer_pointer_for_repaint();
        return RailFrame{entered_empty:false,previous_focus,step:(None,0)};
    }
    let steppable = previous_focus.is_some_and(|id| focus.was_steppable(id));
    let dir = input.dir.filter(|_| input.active);
    let revealing = super::quick_settings::observe_reveal_rail(
        ui, input.active_tab, input.active && !input.decky_subpage,
    );
    let entering = !input.decky_subpage && was_rail && dir == Some(Dir::Right)
        && previous_focus == Some(input.active_tab);
    let first_page = entering.then(|| focus.preferred_drawer_page_item(input.preferred_entry)).flatten();
    let (nav, horizontal, direct) = if input.decky_subpage {
        // Keep the special Decky values route; never jump back to an outer tab.
        match dir {
            Some(Dir::Left) => (None, -1, None),
            Some(Dir::Right) => (None, 1, None),
            other => (other, 0, None),
        }
    } else {
        resolve_qam_horizontal_nav(dir, previous_focus, was_rail, steppable, input.active_tab)
    };
    let step = (
        previous_focus.filter(|_| focus.current_place() == Some(Place::Page)),
        if revealing { 0 } else { horizontal },
    );

    focus.begin_drawer(
        ui,
        nav,
        input.active && input.pressed && dir.is_none() && !revealing,
        |id| {
            // The prior frame may still contain AuroraDefault's Close when
            // changing skins. Never navigate to it in the Steam drawer.
            if id == aurora_close {
                return true;
            }
            let rail = input.visible_tabs.contains(&id);
            if input.decky_subpage {
                rail
            } else if was_rail {
                !rail
            } else {
                rail
            }
        },
        false,
    );
    if revealing && matches!(dir, Some(Dir::Up | Dir::Down)) {
        // Repeats are resolved against the pending semantic origin, not the
        // last visible jump candidate (possibly a different rail/tab).
        focus.current = previous_focus;
        focus.moved = false;
    }
    if let Some(target) = first_page.or_else(|| direct.filter(|id| input.visible_tabs.contains(id))) {
        if was_rail && !entering {
            // Keep a concurrent pointer move from stealing the corrected
            // rail focus, but register today's slot for the next fresh tap.
            focus.retire_drawer_pointer_for_repaint();
        }
        focus.current = Some(target);
        focus.by_pointer = false;
        focus.moved = true;
    }
    RailFrame {
        entered_empty: entering && first_page.is_none(),
        previous_focus,
        step,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn m46l_compact_launchers_physical_help_decky_seam_resolves_to_painted_band() {
        use egui::{Event, Modifiers, PointerButton, Pos2, pos2, vec2};
        use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab};

        let ppp = 1.42_f32;
        let screen = egui::Rect::from_min_size(Pos2::ZERO, vec2(960.0 / ppp, 372.0 / ppp));
        let body = egui::Rect::from_min_max(pos2(0.0, 60.0 / ppp), pos2(screen.right(), 312.0 / ppp));
        let (layout, scale) = LauncherQamFrame {
            full: screen, body, picture_scale: 1.5 / ppp, auto_view: false,
        }.layout(ppp, 100, false, 1.0);
        let tabs = DEFAULT_RAIL_TABS_7.map(|icon| egui::Id::unique(("m46l", icon as u8)));
        let help = tabs[5];
        let decky = tabs[6];
        let slots = compute_calibrated_rail_slots(layout.rail_rect, &tabs, scale);
        let point = pos2(layout.rail_rect.center().x, 276.0 / ppp);
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        focus.current = Some(decky);
        let mut rail = RailPresentation::default();
        let scope = egui::Id::unique("m46l:launcher");
        let mut time = 0.0;
        let mut frame = |input: Vec<Event>, shown, confirm| {
            time += 0.1;
            let mut active = Vec::new();
            let mut hit = None;
            let mut raw = egui::RawInput {
                screen_rect: Some(screen), time: Some(time), focused: true, events: input,
                ..Default::default()
            };
            raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
            let mut out = ctx.run_ui(raw, |ui| {
                let clip = layout.visible_panel().intersect(ui.clip_rect());
                let (ready, _) = rail.observe(scope, 1, ui.ctx().cumulative_frame_nr(), clip, slots.clone(), true);
                focus.begin_drawer(ui, None, confirm, |_| false, false);
                if !ready {
                    focus.retire_drawer_pointer_for_repaint();
                    focus.take_press();
                }
                let painter = ui.painter().with_clip_rect(clip);
                for (slot, icon) in slots.iter().zip(DEFAULT_RAIL_TABS_7) {
                    let (item, complete) = register_rail_slot(ui, &mut focus, slot.tab, slot.rect, clip, painter.clip_rect(), true);
                    assert!(complete);
                    if item.activated { active.push(slot.tab); }
                    if slot.tab == shown { hit = item.response.as_ref().map(|response| response.interact_rect); }
                    paint_qam_rail_tab(&painter, slot.rect, icon, slot.tab == shown, false, false, 0, scale);
                }
                focus.end(&[shown], shown);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == QamPalette::RAIL_TAB_UNFOCUSED_BG => Some((r.rect, shape.clip_rect)),
                _ => None,
            });
            (active, hit, painted)
        };
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        let move_down = |pos| vec![Event::PointerMoved(pos), edge(pos, true)];
        let _ = frame(vec![], help, false);
        let (_, hit, ink) = frame(move_down(point), help, false);
        assert_eq!(hit, Some(slots[5].rect));
        assert_eq!(ink, Some((slots[5].rect, slots[5].rect)));
        assert_eq!(frame(vec![edge(point, false)], help, false).0, vec![help],
            "a legal integral screen-pixel tap on the upper side of the painted seam is not dead");
        assert_eq!(slots[5].rect.bottom(), slots[6].rect.top());
        // A genuine cross-seam contact can neither reopen Help nor retarget Decky.
        let help_near_seam = pos2(point.x, slots[5].rect.bottom() - 0.25);
        let decky_near_seam = pos2(point.x, slots[6].rect.top() + 0.25);
        let _ = frame(move_down(help_near_seam), help, false);
        assert!(frame(vec![Event::PointerMoved(decky_near_seam), edge(decky_near_seam, false)], help, false).0.is_empty());
        // Fresh controller focus and a fresh tap can still reach the actual tail.
        let decky_center = slots[6].rect.center();
        let _ = frame(move_down(decky_center), decky, false);
        let (actions, hit, ink) = frame(vec![edge(decky_center, false)], decky, false);
        assert_eq!(actions, vec![decky]);
        assert_eq!(hit, Some(slots[6].rect));
        assert_eq!(ink, Some((slots[6].rect, slots[6].rect)));
        assert_eq!(frame(vec![], decky, true).0, vec![decky]);
    }
    use egui::{Pos2, vec2};

    use super::*;

    fn w53_m43p_badge_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let numeric_fonts = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(egui::FontFamily::Name("bold".into()), numeric_fonts);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn w53_m43p_rail_badges_retire_and_reflow_without_changing_contact() {
        use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab};
        use egui::{Event, Modifiers, PointerButton, Shape};

        let ctx = w53_m43p_badge_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 360.0));
        let normal = Rect::from_min_size(pos2(20.0, 20.0), vec2(60.0, 280.0));
        let compact = Rect::from_min_size(pos2(20.0, 20.0), vec2(34.0, 160.0));
        let marker_rects = |rail: Rect, clip: Rect, scale, count, update, selected| {
            let slots = compute_calibrated_rail_slots(rail, &DEFAULT_RAIL_TABS_7, scale);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| {
                    let p = ui.painter().with_clip_rect(clip);
                    for (i, slot) in slots.iter().enumerate() {
                        paint_qam_rail_tab(
                            &p, slot.rect, slot.tab, i == selected, true,
                            i == 6 && update, if i == 0 { count } else { 0 }, scale,
                        );
                    }
                },
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            let badges = out.shapes.iter().filter_map(|entry| match &entry.shape {
                Shape::Rect(r) if r.fill == QamPalette::ACCENT_BLUE => Some(r.rect),
                _ => None,
            }).collect::<Vec<_>>();
            let dots = out.shapes.iter().filter_map(|entry| match &entry.shape {
                Shape::Circle(c) if c.fill == QamPalette::PLUGIN_DOT_ORANGE => {
                    Some(Rect::from_center_size(c.center, egui::Vec2::splat(c.radius * 2.0)))
                }
                _ => None,
            }).collect::<Vec<_>>();
            let labels = out.shapes.iter().filter_map(|entry| match &entry.shape {
                Shape::Text(t) => Some((t.galley.text().to_owned(), entry.clip_rect)),
                _ => None,
            }).collect::<Vec<_>>();
            (slots, badges, dots, labels)
        };

        for (rail, scale) in [(normal, 1.0), (compact, 1.5)] {
            let (slots, badges, dots, labels) = marker_rects(rail, screen, scale, 137, true, 0);
            let notice = slots[0].rect;
            let decky = slots[6].rect;
            assert_eq!(badges.len(), 1);
            assert_eq!(dots.len(), 1);
            assert!(notice.contains_rect(badges[0]) && decky.contains_rect(dots[0]));
            assert_eq!(labels, [("99+".to_owned(), badges[0])]);
            let (reselected, still_badges, still_dots, _) =
                marker_rects(rail, screen, scale, 137, true, 6);
            assert_eq!(reselected, slots);
            assert_eq!(still_badges, badges);
            assert_eq!(still_dots, dots);

            let clipped = Rect::from_min_max(screen.min, pos2(badges[0].center().x, screen.bottom()));
            let (_, clipped_badges, _, clipped_labels) =
                marker_rects(rail, clipped, scale, 137, true, 0);
            assert!(clipped_badges.is_empty() && clipped_labels.is_empty());
            assert!(!complete_rail_slot(notice, clipped, clipped));

            // Clearing both readbacks on the same band does not move the hit
            // face or revoke a continuous contact; hiding/reflow still does.
            let (cleared, clear_badges, clear_dots, clear_labels) =
                marker_rects(rail, screen, scale, 0, false, 5);
            assert_eq!(cleared, slots);
            assert!(clear_badges.is_empty() && clear_dots.is_empty() && clear_labels.is_empty());
            assert!(complete_rail_slot(notice, screen, screen));
            let p = badges[0].center();
            let edge = |pressed| Event::PointerButton {
                pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let ppp = ctx.pixels_per_point().to_bits();
            let first = RailContact::observe(None, 1, Some(notice), ppp, &[]);
            let held = RailContact::observe(Some(first), 2, Some(notice), ppp, &[edge(true)]);
            assert!(held.armed);
            assert!(RailContact::observe(
                Some(held), 3, Some(cleared[0].rect), ppp, &[edge(false)],
            ).released);
            assert!(!RailContact::observe(Some(held), 3, None, ppp, &[edge(false)]).released);
        }
    }

    #[test]
    fn w53_m43p_rail_unread_numerals_have_small_text_contrast() {
        use super::super::panel_paint::{QamPalette, QamTabIcon, paint_qam_rail_tab};
        use egui::{Color32, Shape};

        fn luminance(c: Color32) -> f32 {
            let linear = |n: u8| {
                let s = f32::from(n) / 255.0;
                if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
            };
            linear(c.r()) * 0.2126 + linear(c.g()) * 0.7152 + linear(c.b()) * 0.0722
        }

        let ctx = w53_m43p_badge_context();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(160.0, 160.0));
        for (size, scale) in [(vec2(48.0, 64.0), 1.0), (vec2(30.0, 24.0), 1.5)] {
            for (selected, focused) in [(false, false), (true, false), (true, true)] {
                let slot = Rect::from_min_size(pos2(16.0, 16.0), size);
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                    |ui| paint_qam_rail_tab(
                        ui.painter(), slot, QamTabIcon::Notifications,
                        selected, focused, false, 137, scale,
                    ),
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                let badge = out.shapes.iter().find_map(|entry| match &entry.shape {
                    Shape::Rect(r) if r.fill == QamPalette::ACCENT_BLUE => Some(r),
                    _ => None,
                }).expect("live unread badge");
                let numerals = out.shapes.iter().find_map(|entry| match &entry.shape {
                    Shape::Text(t) if t.galley.text() == "99+" => Some((t, entry.clip_rect)),
                    _ => None,
                }).expect("live unread numerals");
                assert_eq!(numerals.1, badge.rect);
                let glyph_ink = numerals.0.override_text_color.unwrap_or_else(|| {
                    let color = numerals.0.galley.job.sections[0].format.color;
                    if color == Color32::PLACEHOLDER { numerals.0.fallback_color } else { color }
                });
                assert_eq!(glyph_ink.a(), 255);
                let (background, foreground) = (luminance(badge.fill), luminance(glyph_ink));
                let contrast = (background.max(foreground) + 0.05)
                    / (background.min(foreground) + 0.05);
                assert!(contrast >= 4.5, "only {contrast:.2}:1 for selected={selected} focused={focused}");
            }
        }
    }


    #[test]
    fn w52_qam_rail_presentation_retires_old_scope_geometry_and_set() {
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.0,1080.0));
        let ids:Vec<_>=(0..7).map(Id::new).collect();
        let mut witness=RailPresentation::default();
        let scope=Id::new("native fixture");
        let (layout,s)=compute_calibrated_qam_layout(screen,1.0,1.0,100,false,1.0,true);
        let slots=compute_calibrated_rail_slots(layout.rail_rect,&ids,s);
        let clip=layout.visible_panel();
        assert_eq!(witness.observe(scope,7,1,clip,slots.clone(),true),(false,false));
        assert_eq!(witness.observe(scope,7,2,clip,slots.clone(),true),(true,false));
        assert_eq!(witness.observe(scope,7,2,clip,slots.clone(),true),(false,false),"replay cannot authorize a second action");
        let reduced=compute_calibrated_rail_slots(layout.rail_rect,&ids[..6],s);
        assert_eq!(witness.observe(scope,7,3,clip,reduced.clone(),true),(false,false));
        assert_eq!(witness.observe(scope,7,4,clip,reduced.clone(),true),(true,false));
        assert_eq!(witness.observe(scope,8,5,clip,reduced.clone(),true),(false,true),"only already-confirmed focus handoff");
        assert_eq!(witness.observe(scope,8,6,clip,reduced.clone(),true),(true,false));
        assert_eq!(witness.observe(scope,10,7,clip,reduced,true),(false,false),"skipped visit cannot borrow handoff");
        let launcher=Rect::from_min_size(Pos2::ZERO,vec2(1280.0,720.0));
        let (g,s)=compute_calibrated_qam_layout(launcher,1.0,1.42,150,false,1.0,false);
        let next=compute_calibrated_rail_slots(g.rail_rect,&ids,s);
        let launcher_scope=Id::new("launcher fixture");
        assert_eq!(witness.observe(launcher_scope,10,8,g.visible_panel(),next.clone(),true),(false,false));
        assert_eq!(witness.observe(launcher_scope,10,9,g.visible_panel(),next.clone(),true),(true,false));
        assert_eq!(witness.observe(launcher_scope,10,10,g.visible_panel(),next.clone(),false),(false,false));
        assert_eq!(witness.observe(launcher_scope,11,11,g.visible_panel(),next,true),(false,false));
        assert!(complete_rail_slot(slots[6].rect,clip,clip));
        let cut=Rect::from_min_max(clip.min,pos2(clip.right(),slots[6].rect.center().y));
        assert!(!complete_rail_slot(slots[6].rect,cut,clip));
    }

    #[test]
    fn w52_qam_removed_actual_bar_focus_cannot_step_or_activate_old_body() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(900.0,500.0));
        let mut focus=Focus::default();
        let current=Id::new("current tab");
        let old=Id::new("removed tab");
        let body=Id::new("body");
        let mut now=1.0;
        let mut frame=|focus:&mut Focus,tabs:&[Id],active:Id,dir:Option<Dir>,pressed:bool|{
            now+=0.1;
            let mut hit=false;
            let mut step=0;
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),time:Some(now),focused:true,..Default::default()},|ui|{
                let r=begin_focus(ui,focus,RailInput{preferred_entry:&[body],visible_tabs:tabs,active_tab:active,
                    decky_subpage:false,dir,pressed,active:true});
                step=r.step.1;
                for (i,&id) in tabs.iter().enumerate(){
                    let rect=Rect::from_min_size(pos2(0.0,i as f32*60.0),vec2(60.0,60.0));
                    let (h,complete)=register_rail_slot(ui,focus,id,rect,screen,screen,true);
                    hit|=h.activated&&complete;
                }
                let h=focus.item(ui,body,Rect::from_min_size(pos2(70.0,0.0),vec2(200.0,50.0)),screen,Place::Page);
                hit|=h.activated;
                focus.mark_steppable(body);
                focus.end(&[current],current);
            });
            crate::test_textures::finish_frame(&ctx,&mut out);
            (hit,step,focus.current)
        };
        focus.current=Some(old);
        frame(&mut focus,&[current,old],current,None,false);
        assert_eq!(frame(&mut focus,&[current],current,Some(Dir::Left),true),(false,0,Some(current)));
        assert_eq!(frame(&mut focus,&[current],current,None,false),(false,0,Some(current)));
        assert_eq!(frame(&mut focus,&[current],current,None,true),(true,0,Some(current)));
    }

    #[test]
    fn w52_qam_partial_slot_is_neither_touch_nor_confirm_target() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 500.0));
        let rect = Rect::from_min_size(pos2(70.0, 350.0), vec2(60.0, 60.0));
        let short = Rect::from_min_max(screen.min, pos2(screen.right(), 400.0));
        let id = Id::new("last rail slot");
        let inside = pos2(rect.center().x, 380.0);
        let mut focus = Focus::default();
        focus.current = Some(id);
        let mut now = 1.0;
        let mut paint = |focus: &mut Focus, clip: Rect, confirm: bool, events: Vec<egui::Event>| {
            now += 0.1;
            let mut hit = (false, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events,
                ..Default::default()
            }, |ui| {
                focus.begin_drawer(ui, None, confirm, |_| false, false);
                let (actual, complete) = register_rail_slot(ui, focus, id, rect, clip, clip, true);
                hit = (actual.activated, complete);
                focus.end(&[id], id);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            hit
        };
        let pointer = |pressed| egui::Event::PointerButton {
            pos: inside, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(paint(&mut focus, short, false, vec![]), (false, false));
        assert_eq!(paint(&mut focus, short, true, vec![]), (false, false));
        assert_eq!(paint(&mut focus, short, false, vec![egui::Event::PointerMoved(inside), pointer(true)]), (false, false));
        assert_eq!(paint(&mut focus, screen, false, vec![pointer(false)]), (false, true));
        assert_eq!(paint(&mut focus, screen, false, vec![]), (false, true));
        assert_eq!(paint(&mut focus, screen, false, vec![pointer(true)]), (false, true));
        assert_eq!(paint(&mut focus, screen, false, vec![pointer(false)]), (true, true));
    }


    #[test]
    fn w53_m43c_rail_contact_never_rearms_after_crossing_or_reflow() {
        use egui::{Event, Modifiers, PointerButton};
        let a = Rect::from_min_size(pos2(4.0, 7.0), vec2(28.0, 22.0));
        let down = pos2(a.center().x, a.bottom() - 0.5);
        let seam = pos2(down.x, a.bottom());
        let other = pos2(down.x, a.bottom() + 0.5);
        let edge = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for ppp in [1.0_f32, 1.42, 1.5] {
            let ppp = ppp.to_bits();
            let first = RailContact::observe(None, 7, Some(a), ppp, &[]);
            let armed = RailContact::observe(Some(first), 8, Some(a), ppp, &[edge(down, true)]);
            assert!(armed.armed);
            let across = RailContact::observe(Some(armed), 9, Some(a), ppp,
                &[Event::PointerMoved(other), Event::PointerMoved(down)]);
            assert!(!across.armed);
            for (last, frame, face, dpr, up) in [
                (across, 10, Some(a), ppp, down),
                (armed, 9, Some(a), ppp, seam),
                (armed, 9, Some(a.translate(vec2(0.0, -0.25))), ppp, down),
                (armed, 9, Some(a), ppp ^ 1, down),
                (armed, 9, None, ppp, down),
                (armed, 10, Some(a), ppp, down),
            ] {
                assert!(!RailContact::observe(Some(last), frame, face, dpr, &[edge(up, false)]).released);
            }
            let released = RailContact::observe(Some(armed), 9, Some(a), ppp,
                &[Event::PointerMoved(pos2(down.x, down.y - 0.25)), edge(down, false)]);
            assert!(released.released && !released.armed);
            let fresh = RailContact::observe(Some(across), 10, Some(a), ppp, &[edge(down, true)]);
            assert!(RailContact::observe(Some(fresh), 11, Some(a), ppp, &[edge(down, false)]).released);
        }
    }

    #[test]
    fn w53_qam_rail_terminal_up_tracks_painted_bands_after_native_reopen() {
        use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab};

        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut presentation = RailPresentation::default();
        let tabs = DEFAULT_RAIL_TABS_7.map(|icon| Id::new(("w53-qam", icon as u8)));
        let [notifications, _, _, performance, _, help, decky] = tabs;
        focus.current = Some(notifications);
        let native = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let short = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 460.0));
        let body = Rect::from_min_max(pos2(0.0, 60.0), pos2(short.right(), short.bottom() - 60.0));
        let (native_layout, native_scale) =
            compute_calibrated_qam_layout(native, 1.90, 1.0, 100, false, 1.0, true);
        let (short_layout, short_scale) = LauncherQamFrame {
            full: short, body, picture_scale: 1.5, auto_view: false,
        }.layout(1.0, 125, false, 1.0);
        assert!((native_layout.panel_rect.width() - 660.0).abs() < 0.01);
        assert_eq!(short_layout.bounds, body);
        assert!((short_scale - 1.875).abs() < 0.001);
        let native_slots = compute_calibrated_rail_slots(native_layout.rail_rect, &tabs, native_scale);
        let short_slots = compute_calibrated_rail_slots(short_layout.rail_rect, &tabs, short_scale);
        let native_tail = native_slots[6].rect;
        let short_tail = short_slots[6].rect;

        let native_scope = Id::new("native game QAM");
        let launcher_scope = Id::new("launcher QAM");
        let native_frame = (native, native_layout, native_scale, native_scope);
        let short_frame = (short, short_layout, short_scale, launcher_scope);
        let mut now = 1.0;
        let mut frame = |(screen, layout, scale, scope): (Rect, QamLayout, f32, Id),
                         visit, enabled, selected, bottom: Option<f32>, confirm, events| {
            now += 0.1;
            let slots = compute_calibrated_rail_slots(layout.rail_rect, &tabs, scale);
            let mut seen = (false, Vec::new(), None);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(now), focused: true, events,
                ..Default::default()
            }, |ui| {
                let mut clip = layout.visible_panel().intersect(ui.clip_rect());
                if let Some(bottom) = bottom { clip.max.y = clip.max.y.min(bottom); }
                let rail_clip = layout.content_pane.union(layout.rail_rect).intersect(clip);
                let (ready, _) = presentation.observe(
                    scope, visit, ui.ctx().cumulative_frame_nr(), rail_clip, slots.clone(), enabled,
                );
                focus.begin_drawer(ui, None, confirm, |_| false, false);
                if !ready {
                    focus.retire_drawer_pointer_for_repaint();
                    focus.take_press();
                }
                if enabled {
                    let painter = ui.painter().with_clip_rect(rail_clip);
                    for (slot, icon) in slots.iter().zip(DEFAULT_RAIL_TABS_7) {
                        let (hit, _) = register_rail_slot(ui, &mut focus, slot.tab, slot.rect, clip, rail_clip, true);
                        if slot.tab == selected {
                            seen.2 = hit.response.as_ref().map(|r| r.interact_rect);
                        }
                        paint_qam_rail_tab(&painter, slot.rect, icon, slot.tab == selected, false, false, 0, scale);
                        if hit.activated { seen.1.push(slot.tab); }
                    }
                }
                focus.end(&[selected], selected);
                seen.0 = ready;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let painted = out.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.fill == QamPalette::RAIL_TAB_UNFOCUSED_BG => Some(shape.clip_rect),
                _ => None,
            });
            (seen.0, seen.1, seen.2, painted)
        };

        let edge = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let down = |pos| vec![egui::Event::PointerMoved(pos), edge(pos, true)];
        assert!(!frame(native_frame, 1, true, decky, None, false, vec![]).0);
        let native_ready = frame(native_frame, 1, true, decky, None, false, down(native_tail.center()));
        assert_eq!((native_ready.0, native_ready.2, native_ready.3),
            (true, Some(native_tail), Some(native_tail)));
        assert!(!frame(native_frame, 1, false, decky, None, false, vec![]).0);
        let reopened = frame(short_frame, 2, true, decky, None, false,
            vec![edge(short_tail.center(), false)]);
        assert!(!reopened.0 && reopened.1.is_empty());
        let cut = short_tail.center().y;
        frame(short_frame, 2, true, decky, Some(cut), false, vec![]);
        let partial = frame(short_frame, 2, true, decky, Some(cut), true, vec![]);
        assert!(partial.0 && partial.1.is_empty() && partial.2.is_none());
        assert_eq!(partial.3, Some(Rect::from_min_max(
            short_tail.min, pos2(short_tail.right(), cut),
        )));

        frame(short_frame, 2, true, decky, None, false, vec![]);
        let inside = pos2(short_tail.center().x, short_tail.bottom() - 0.75);
        let outside = inside + vec2(0.0, 1.5);
        let armed = frame(short_frame, 2, true, decky, None, false, down(inside));
        assert_eq!((armed.0, armed.2, armed.3), (true, Some(short_tail), Some(short_tail)));
        assert!(armed.1.is_empty());
        let rejected = frame(short_frame, 2, true, decky, None, false,
            vec![edge(outside, false), egui::Event::PointerMoved(inside)]);
        assert!(rejected.1.is_empty(), "release below Decky must not select it even if the pointer returns");

        // A sub-click-slop move can cross the real Help/Decky seam and
        // return before its physical up. Suppress it without suppressing a
        // fresh tap into either complete band or a later controller confirm.
        let help_rect = short_slots[5].rect;
        let just_inside = pos2(help_rect.center().x, help_rect.bottom() - 0.6);
        let neighboring = pos2(just_inside.x, short_tail.top() + 0.6);
        frame(short_frame, 2, true, help, None, false, down(just_inside));
        assert!(frame(short_frame, 2, true, help, None, false, vec![
            egui::Event::PointerMoved(neighboring), egui::Event::PointerMoved(just_inside),
            edge(just_inside, false),
        ]).1.is_empty(), "contact crossing from Help into Decky cannot re-arm Help");
        frame(short_frame, 2, true, help, None, false, down(just_inside));
        assert_eq!(frame(short_frame, 2, true, help, None, false,
            vec![edge(just_inside, false)]).1, [help]);

        let mut selected = notifications;
        for (i, tab) in [decky, help, performance, notifications].into_iter().enumerate() {
            let visit = 2 + i as u64;
            let slot = short_slots.iter().find(|slot| slot.tab == tab).unwrap().rect;
            frame(short_frame, visit, true, selected, None, false, vec![]);
            assert!(frame(short_frame, visit, true, selected, None, false, down(slot.center())).1.is_empty());
            let hit = frame(short_frame, visit, true, selected, None, false, vec![edge(slot.center(), false)]);
            assert_eq!(hit.1, [tab], "the release selects only its own rail band");
            selected = hit.1[0];
            let presented = frame(short_frame, visit, true, selected, None, true, vec![]);
            assert_eq!((presented.1.as_slice(), presented.2, presented.3),
                (&[tab][..], Some(slot), Some(slot)));
        }
    }


    #[test]
    fn wave35a_rows_outside_the_scissor_do_not_layout_text() {
        let row = Rect::from_min_max(pos2(0., 10.), pos2(100., 60.));
        let pane = Rect::from_min_max(pos2(0., 60.), pos2(100., 100.));
        assert_eq!(visible_row(row, pane, row), None);
        assert_eq!(visible_row(row, row, pane), None);
        assert_eq!(visible_row(row, row, row), Some(row));
    }

    #[test]
    fn wave29_scaled_chrome_collapses_inside_short_window() {
        for height in [0.0, 12.0, 63.5, 80.0, 540.0] {
            let screen = Rect::from_min_size(pos2(3.5, 10.5), vec2(960.0, height));
            for ingame in [false, true] {
                let g = compute_qam_layout(screen, 1.5, 1.0, ingame);
                for band in [g.bounds, g.rail_rect, g.content_pane, g.header_rect, g.viewport] {
                    assert!(band.top() >= screen.top() && band.bottom() <= screen.bottom());
                    assert!(band.bottom() >= band.top());
                }
            }
        }
    }

    #[test]
    fn w25_six_live_bands_fit_above_dock_without_a_height_jump() {
        let mut previous = 0.0;
        for end in 420..900 {
            let (top,h) = six_band_stack(22.0,end as f32,412.0,110.0);
            assert!(h > 0.0 && top >= 22.0 && top+6.0*h <= end as f32 + 0.001);
            assert!(previous == 0.0 || (h-previous).abs() <= 1.0/6.0 + 0.001);
            previous = h;
        }
    }

    fn keys() -> [Id; 6] {
        [
            Id::unique(("bp-qa-tab", 2usize)), // Notifications
            Id::unique(("bp-qa-tab", 3usize)), // Friends
            Id::unique(("bp-qa-tab", 0usize)), // Quick Settings
            Id::unique(("bp-qa-tab", 1usize)), // Performance
            Id::unique(("bp-qa-tab", "help")),
            Id::unique(("bp-qa-tab", 4usize)), // Decky only where exposed by host
        ]
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Content {
        Empty,
        Button,
        Slider,
        DeckySubpage,
    }

    struct Harness {
        ctx: egui::Context,
        focus: Focus,
        value: i32,
        time: f64,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                focus: Focus::default(),
                value: 5,
                time: 1.0,
            }
        }

        fn frame(
            &mut self,
            tabs: &[Id],
            active_tab: Id,
            mode: Content,
            dir: Option<Dir>,
        ) -> (Option<Id>, i32, Option<Id>) {
            let mut observed = None;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let launcher = Rect::from_min_max(screen.min, pos2(screen.right(), 680.0));
            let layout = compute_qam_layout(launcher, 1.0, 1.0, false);
            let rect = Rect::from_min_size(
                layout.viewport.left_top() + vec2(12.0, 30.0),
                vec2(layout.viewport.width() - 24.0, 48.0),
            );
            let content_id = Id::unique("test-qam-content");
            self.time += 0.1;
            let mut out = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(self.time),
                    ..Default::default()
                },
                |ui| {
                    let frame = begin_focus(
                        ui,
                        &mut self.focus,
                        RailInput {
                            preferred_entry: &[],
                            visible_tabs: tabs,
                            active_tab,
                            decky_subpage: mode == Content::DeckySubpage,
                            dir,
                            pressed: false,
                            active: true,
                        },
                    );
                    for slot in compute_qam_rail_slots(layout.rail_rect, tabs, 1.0, false) {
                        let _ = self.focus.item(ui, slot.tab, slot.rect, screen, Place::Bar);
                    }
                    if mode != Content::Empty {
                        let _ = self.focus.item(ui, content_id, rect, screen, Place::Page);
                    }
                    if mode == Content::Slider {
                        self.focus.mark_steppable(content_id);
                        if frame.step.0 == Some(content_id) {
                            self.value = (self.value + frame.step.1).clamp(0, 10);
                        }
                        ui.put(rect, egui::Slider::new(&mut self.value, 0..=10));
                    }
                    let preferred = if mode == Content::DeckySubpage {
                        content_id
                    } else {
                        active_tab
                    };
                    self.focus.end(&[preferred], preferred);
                    observed = Some((self.focus.current, frame.step.1, frame.previous_focus));
                },
            );
            crate::test_textures::finish_frame(&self.ctx, &mut out);
            observed.expect("headless QAM rendered")
        }
    }


    #[test]
    fn w52_qam_rail_right_reanchors_after_hover_before_entering_the_active_body() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let body = Rect::from_min_max(pos2(0.0, 56.8), pos2(1920.0, 1021.0));
        let [notifications, friends, settings, performance, help, decky] = keys();
        let media = Id::unique(("bp-qa-tab", "w52-media"));
        let tabs = [notifications, friends, settings, performance, media, help, decky];
        let row = Id::unique(("w52-qam", "settings-button"));

        for ingame in [false, true] {
            let (layout, scale) = if ingame {
                compute_calibrated_qam_layout(full, 1.42, 1.0, 100, false, 1.0, true)
            } else {
                LauncherQamFrame { full, body, picture_scale: 1.42, auto_view: true }
                    .layout(1.0, 100, false, 1.0)
            };
            if ingame {
                assert!((layout.panel_rect.width() - 660.0).abs() < 0.01);
            } else {
                assert_eq!(layout.bounds, body);
                assert!(layout.panel_rect.width() < 660.0);
            }
            let slots = compute_calibrated_rail_slots(layout.rail_rect, &tabs, scale);
            let dock_rect = slots.last().unwrap().rect;
            assert!(layout.bounds.contains_rect(dock_rect));
            let hover = dock_rect.center();
            let row_rect = Rect::from_min_size(
                layout.viewport.left_top() + vec2(24.0, 24.0),
                vec2(200.0, 48.0),
            );
            assert!(layout.viewport.contains_rect(row_rect));

            let ctx = egui::Context::default();
            let mut focus = Focus::default();
            focus.current = Some(settings);
            let render = |focus: &mut Focus, time: f64, dir: Option<Dir>, events: Vec<egui::Event>| {
                let mut state = None;
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(full), time: Some(time), events, focused: true, ..Default::default() },
                    |ui| {
                        begin_focus(ui, focus, RailInput {
                            preferred_entry: &[row],
                            visible_tabs: &tabs,
                            active_tab: settings,
                            decky_subpage: false,
                            dir,
                            pressed: false,
                            active: true,
                        });
                        let mut activated_tab = None;
                        for slot in &slots {
                            let hit = focus.item(ui, slot.tab, slot.rect, layout.bounds, Place::Bar);
                            if hit.activated {
                                activated_tab = Some(slot.tab);
                            }
                        }
                        let body_hit = focus.item(ui, row, row_rect, layout.viewport, Place::Page);
                        focus.end(&[settings], settings);
                        state = Some((focus.current, focus.by_pointer, activated_tab, body_hit.activated));
                    },
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                state.expect("calibrated rail rendered")
            };

            let outside = egui::Event::PointerMoved(pos2(24.0, 200.0));
            assert_eq!(render(&mut focus, 1.0, None, vec![outside]), (Some(settings), false, None, false));
            assert_eq!(render(&mut focus, 1.8, None, vec![egui::Event::PointerMoved(hover)]),
                (Some(decky), true, None, false));

            // The cursor stays over the unselected Decky band even when it
            // moves on the handoff frame. Right cannot enter Settings from it.
            let inside = hover + vec2(4.0, 0.0);
            assert_eq!(render(&mut focus, 2.0, Some(Dir::Right), vec![egui::Event::PointerMoved(inside)]),
                (Some(settings), false, None, false));
            assert_eq!(render(&mut focus, 2.2, Some(Dir::Right), vec![]),
                (Some(row), false, None, false));

            // The correction retires only its own pointer frame, never the
            // last slot's real touch/mouse hit area.
            let tap = |pressed| egui::Event::PointerButton {
                pos: inside, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            };
            assert_eq!(render(&mut focus, 2.4, None, vec![tap(true)]).2, None);
            assert_eq!(render(&mut focus, 2.5, None, vec![tap(false)]).2, Some(decky));
        }
    }

    #[test]
    fn w41a_rail_right_prefers_registered_page_not_the_fixed_banner_or_first_battery() {
        let ctx = egui::Context::default();
        let tab = keys()[1];
        let view = Id::unique(("bp-qa-view", 553420_u32));
        let battery = Id::unique(("bp-qa", "perf-battery"));
        let game = Id::unique(("bp-qa", "perf-profile-per-game"));
        for paused in [false, true] {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let rect = ui.max_rect();
                focus.begin(ui, None, false);
                for (id, place) in [(tab, Place::Bar), (view, Place::Bar), (battery, Place::Page), (game, Place::Page)] {
                    focus.item(ui, id, rect, rect, place);
                }
                focus.current = Some(tab);
                if paused { focus.pause_frame(); }
                let frame = begin_focus(ui, &mut focus, RailInput {
                    visible_tabs: &[tab], preferred_entry: &[view, game], active_tab: tab,
                    decky_subpage: false, dir: Some(Dir::Right), pressed: false, active: true,
                });
                assert!(!frame.entered_empty);
                assert_eq!(focus.current, Some(game));
                assert!(focus.moved);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w42_launcher_auto_uses_full_output_and_exact_chrome_bounds() {
        let near = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 0.2, "{actual} != {expected}");
        };
        for ppp in [1.0_f32, 1.42, 2.0] {
            let full = Rect::from_min_size(pos2(23.0, 17.0), vec2(1920.0 / ppp, 1080.0 / ppp));
            // Both former Home chrome and stock chrome must be used exactly,
            // never as inputs to QAM scale or a second subtraction.
            for (top, footer) in [(46.0, 48.0), (57.0, 59.0)] {
                let body = Rect::from_min_max(
                    pos2(full.left(), full.top() + top / ppp),
                    pos2(full.right(), full.bottom() - footer / ppp),
                );
                for raw in [1.15, 1.38, 1.90] {
                    let frame = LauncherQamFrame { full, body, picture_scale: raw / ppp, auto_view: true };
                    for extent in [0.0_f32, 0.5, 1.0] {
                        let (layout, scale) = frame.layout(ppp, 100, false, extent);
                        near(scale * ppp, 1.42);
                        near(layout.panel_rect.width() * ppp, 492.03);
                        near(layout.rail_rect.width() * ppp, 67.45);
                        near((layout.panel_rect.left() - full.left()) * ppp, 1920.0 - 492.03 * extent);
                        near(layout.visible_panel().width().max(0.0) * ppp, 492.03 * extent);
                        assert_eq!(layout.bounds, body);
                        assert_eq!(layout.panel_rect.top(), body.top());
                        assert_eq!(layout.panel_rect.bottom(), body.bottom());
                        assert_eq!(layout.rail_rect.right(), layout.content_pane.left());
                        assert_eq!(layout.header_rect.bottom(), layout.viewport.top());
                        assert!(layout.viewport.bottom() < body.bottom());
                        let slots = compute_calibrated_rail_slots(layout.rail_rect, &[0, 1, 2, 3, 4, 5, 6], scale);
                        assert!(slots.iter().all(|slot| layout.rail_rect.expand(0.001).contains_rect(slot.rect)));
                        let scrim = super::super::panel_paint::qam_exposed_backdrop(layout.bounds, layout.panel_rect);
                        assert_eq!(scrim.right(), layout.panel_rect.left());
                        assert_eq!(scrim.bottom(), body.bottom());
                    }
                }
            }
        }
    }

    #[test]
    fn w47_compact_production_rail_keeps_decky_above_global_footer() {
        use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamTabIcon};
        for (w, h) in [(960.0, 540.0), (542.0, 306.0), (340.0, 240.0)] {
            let full = Rect::from_min_size(pos2(19.0, 11.0), vec2(w, h));
            for zoom in [100, 125, 150] {
                let footer = 40.0 * f32::from(zoom) / 100.0;
                let body = Rect::from_min_max(full.min + vec2(0.0, footer),
                    full.max - vec2(0.0, footer));
                let frame = LauncherQamFrame {
                    full, body, picture_scale: 1.42, auto_view: false,
                };
                let (layout, scale) = frame.layout(1.0, zoom, false, 1.0);
                let slots = compute_calibrated_rail_slots(layout.rail_rect, &DEFAULT_RAIL_TABS_7, scale);
                assert_eq!(slots.len(), DEFAULT_RAIL_TABS_7.len());
                assert_eq!(slots.last().unwrap().tab, QamTabIcon::Plugins);
                assert!(slots.iter().all(|slot| slot.rect.is_positive()
                    && layout.visible_panel().expand(0.001).contains_rect(slot.rect)));
                assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top() + 0.001));
                let decky = slots.last().unwrap().rect;
                assert!(decky.bottom() <= body.bottom() && body.contains(decky.center()));
                assert!(layout.viewport.bottom() < body.bottom());
            }
        }
    }

    #[test]
    fn w42_launcher_manual_view_text_contrast_and_aspect_remain_independent() {
        let near = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 0.002, "{actual} != {expected}");
        };
        let ppp = 1.6;
        for (w, h, auto_scale) in [(1920.0, 1080.0, 1.42), (2560.0, 1080.0, 1.42), (1280.0, 720.0, 1.0)] {
            let full = Rect::from_min_size(Pos2::ZERO, vec2(w / ppp, h / ppp));
            let body = full.shrink(30.0);
            let auto = LauncherQamFrame { full, body, picture_scale: 1.38 / ppp, auto_view: true };
            let manual_100 = LauncherQamFrame { auto_view: false, ..auto };
            let manual_150 = LauncherQamFrame { picture_scale: 2.07 / ppp, ..manual_100 };
            near(auto.layout(ppp, 100, false, 1.0).1 * ppp, auto_scale);
            near(auto.layout(ppp, 125, false, 1.0).1 * ppp, auto_scale * 1.25);
            near(manual_100.layout(ppp, 100, false, 1.0).1 * ppp, 1.38);
            near(manual_150.layout(ppp, 100, false, 1.0).1 * ppp, 2.07);
            near(manual_150.layout(ppp, 125, false, 1.0).1 * ppp, 2.07 * 1.25);
            let (contrast, scale) = auto.layout(ppp, 150, true, 1.0);
            near(scale * ppp, 1.38);
            assert_eq!(contrast.bounds, body);
            assert_eq!(contrast.panel_rect.right(), body.right());
        }
    }

    #[test]
    fn w05_qam_launcher_retains_492_with_91px_slot_pitch_and_clean_footer() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let launcher = Rect::from_min_max(full.min, pos2(full.right(), 1080.0 - 40.0 * 1.42));
        let (layout, s) = compute_calibrated_qam_layout(launcher, 1.495, 1.0, 100, false, 1.0, false);
        assert!((s - 1.42).abs() < 0.001, "expected s=1.42, got {s}");
        assert!((layout.panel_rect.width() - 492.03).abs() < 0.5);
        assert!((layout.rail_rect.width() - 67.45).abs() < 0.8);
        assert!((layout.content_pane.width() - 424.58).abs() < 0.8);
        assert!(layout.viewport.bottom() < layout.panel_rect.bottom());
        let slots = compute_calibrated_rail_slots(layout.rail_rect, &[0, 1, 2, 3, 4, 5, 6], s);
        assert_eq!(slots.len(), 7);
        assert!((slots[0].rect.height() - 90.88).abs() < 0.5);
        assert!(slots.windows(2).all(|w| (w[0].rect.bottom() - w[1].rect.top()).abs() < 0.01));
        // Whole-row clip guard blocks a half-sliced bottom row cleanly.
        let half_cut = Rect::from_min_size(
            pos2(layout.viewport.left(), layout.viewport.bottom() - 12.0),
            vec2(layout.viewport.width(), 60.0),
        );
        assert_eq!(visible_whole_row(half_cut, layout.viewport, full, false), None);
        assert!(visible_whole_row(half_cut, layout.viewport, full, true).is_some());
    }

    #[test]
    fn w05_qam_separate_host_profiles_agree_at_open_half_closed_across_dpr() {
        for ppp in [1.0_f32, 1.42, 2.0] {
            for (game_drawer, width, bottom) in [
                (false, 492.03, 1080.0 - 41.5 * 1.42),
                (true, 660.0, 1080.0),
            ] {
                let screen = Rect::from_min_size(pos2(23.0, 17.0), vec2(1920.0 / ppp, bottom / ppp));
                for extent in [0.0_f32, 0.5, 1.0] {
                    let (g, s) = compute_calibrated_qam_layout(screen, 1.90 / ppp, ppp, 100, false, extent, game_drawer);
                    let near = |actual: f32, expected: f32| assert!((actual - expected).abs() < 0.2);
                    near(g.panel_rect.width() * ppp, width);
                    near((g.panel_rect.left() - screen.left()) * ppp, 1920.0 - width * extent);
                    near((g.panel_rect.right() - screen.left()) * ppp, 1920.0 + width * (1.0 - extent));
                    near(g.visible_panel().width().max(0.0) * ppp, width * extent);
                    assert_eq!(g.rail_rect.right(), g.content_pane.left());
                    assert_eq!(g.content_pane.right(), g.panel_rect.right());
                    near(s * ppp, 1.42);
                }
            }
        }
    }

    #[test]
    fn w36_qam_native_width_and_full_slots_are_independent_of_text_scale() {
        for ppp in [1.0_f32, 1.42, 2.0] {
            let game = Rect::from_min_size(pos2(23.0, 17.0), vec2(1920.0 / ppp, 1080.0 / ppp));
            let launcher = Rect::from_min_size(game.min, vec2(1920.0 / ppp, (1080.0 - 41.5 * 1.42) / ppp));
            for (raw, text) in [(1.42, 100), (1.90, 100), (1.90, 125), (1.90, 150)] {
                for extent in [0.0_f32, 0.08, 0.5, 1.0] {
                    let (native, ns) = compute_calibrated_qam_layout(game, raw / ppp, ppp, text, false, extent, true);
                    let (idle, ls) = compute_calibrated_qam_layout(launcher, raw / ppp, ppp, text, false, extent, false);
                    let near = |actual: f32, expected: f32| {
                        assert!((actual - expected).abs() < 0.25, "{actual} != {expected}");
                    };
                    near(ns * ppp, 1.42 * f32::from(text) / 100.0);
                    near(ns * ppp, ls * ppp);
                    near(native.panel_rect.width() * ppp, 660.0);
                    near(native.rail_rect.width() * ppp, 90.0);
                    near(native.content_pane.width() * ppp, 570.0);
                    near(native.visible_panel().width().max(0.0) * ppp, 660.0 * extent);
                    near(idle.panel_rect.width() * ppp, super::super::panel_paint::PANEL_DRAWER_WIDTH_CSS * ls * ppp);
                    near(idle.rail_rect.width() * ppp, super::super::panel_paint::RAIL_DRAWER_WIDTH_CSS * ls * ppp);
                    let span = super::super::panel_paint::qam_content_span(native.content_pane, ns);
                    assert!(native.content_pane.left() <= span.min && span.min < span.max);
                    assert!(span.max <= native.content_pane.right());
                    assert!(native.viewport.bottom() < native.panel_rect.bottom());

                    for tabs in [&[0, 1, 2, 3, 4, 5][..], &[0, 1, 2, 3, 4, 5, 6][..]] {
                        let slots = compute_calibrated_rail_slots(native.rail_rect, tabs, ns);
                        assert_eq!(slots.iter().map(|slot| slot.tab).collect::<Vec<_>>().as_slice(), tabs);
                        assert!(slots.iter().all(|slot| native.rail_rect.expand(0.001).contains_rect(slot.rect)));
                        assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top() + 0.001));
                        let point = slots.last().unwrap().rect.center();
                        assert_eq!(slots.iter().filter(|slot| slot.rect.contains(point)).count(), 1);
                        near(slots[0].rect.intersect(native.bounds).width().max(0.0) * ppp,
                            (660.0 * extent).min(90.0));
                    }
                }
            }
        }
    }

    #[test]
    fn w05_qam_high_contrast_compact_view_uses_standard_proportional_cap() {
        let screen = Rect::from_min_size(pos2(9.0, 13.0), vec2(180.0, 500.0));
        for game_drawer in [false, true] {
            let (g, s) = compute_calibrated_qam_layout(screen, 2.0, 1.0, 125, true, 1.0, game_drawer);
            close_px(s, 2.0);
            close_px(g.panel_rect.width(), 162.0);
            close_px(g.panel_rect.right(), screen.right());
            close_px(g.rail_rect.width(), 162.0 * 47.5 / 346.5);
            assert!(g.rail_rect.is_positive() && g.content_pane.is_positive());
            assert_eq!(g.rail_rect.right(), g.content_pane.left());
            assert!(g.viewport.bottom() <= g.bounds.bottom());
        }
    }

    #[test]
    fn m4_rail_geometry_uses_logical_48_300_when_floor_is_smaller() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 720.0));
        let launcher = Rect::from_min_max(screen.min, pos2(screen.right(), 680.0));
        let layout = compute_qam_layout(launcher, 1.0, 1.0, false);
        assert_eq!(layout.panel_rect.size(), vec2(348.0, 640.0));
        assert_eq!(layout.rail_rect.width(), 48.0);
        assert_eq!(layout.content_pane.width(), 300.0);
        assert_eq!(layout.header_rect.height(), 64.0);
        assert_eq!(layout.rail_rect.right(), layout.content_pane.left());
        let ingame = compute_qam_layout(screen, 1.0, 1.0, true);
        assert_eq!(ingame.panel_rect.top(), screen.top());
        assert_eq!(ingame.panel_rect.x_range(), layout.panel_rect.x_range());
        assert_eq!(ingame.panel_rect.bottom(), layout.panel_rect.bottom());
        assert_eq!(ingame.rail_rect.bottom(), 680.0);

        let tabs = keys();
        let visible = compute_qam_rail_slots(layout.rail_rect, &tabs[..5], 1.0, false);
        assert_eq!(
            visible.iter().map(|slot| slot.tab).collect::<Vec<_>>(),
            tabs[..5]
        );
        assert!(
            visible
                .iter()
                .all(|slot| layout.rail_rect.contains_rect(slot.rect))
        );
        assert!(!visible.iter().any(|slot| slot.tab == tabs[5]));
        let dedicated = compute_qam_rail_slots(layout.rail_rect, &tabs, 1.0, true);
        assert_eq!(dedicated.last().unwrap().tab, tabs[5]);
        assert_eq!(dedicated[5].rect.bottom(), layout.rail_rect.bottom() - 8.0);
        assert_eq!(dedicated[4].rect, visible[4].rect);
        for h in [0.0, 48.0, 240.0, 344.0, 640.0] {
            let rail = Rect::from_min_size(pos2(0.0, 40.0), vec2(48.0, h));
            let slots = compute_qam_rail_slots(rail, &tabs, 1.0, true);
            assert!(slots.windows(2).all(|p| p[0].rect.bottom() <= p[1].rect.top() + 0.001));
            assert!(slots.iter().all(|slot| rail.expand(0.001).contains_rect(slot.rect)));
        }
    }


    #[test]
    fn layer_bounds_cover_top_origin_without_masking_footer() {
        let screen = Rect::from_min_size(pos2(19.0, 13.0), vec2(1280.0, 800.0));
        for s in [0.85, 1.0, 1.6] {
            let bottom = screen.bottom() - chrome::footer_height(screen, s);
            let launcher = Rect::from_min_max(screen.min, pos2(screen.right(), bottom));
            for e in [0.0, 0.5, 1.0] {
                let layer = compute_qam_layout(screen, s, e, true);
                let page = compute_qam_layout(launcher, s, e, false);
                for r in [layer.bounds, layer.panel_rect, layer.rail_rect, layer.content_pane] {
                    assert_eq!(r.top(), screen.top());
                    assert_eq!(r.bottom(), bottom);
                }
                assert_eq!(page.bounds.top(), screen.top() + chrome::header_height(screen, s));
                assert_eq!(page.bounds.bottom(), bottom);
            }
        }
    }

    fn close_px(actual: f32, expected: f32) {
        assert!((actual - expected).abs() < 0.01, "{actual} != {expected}");
    }

    #[test]
    fn w15_qam_matches_native_horizontal_geometry_at_captured_launcher_scale() {
        // R3/R4 share this effective Aurora scale (348 * 1.495 ≈ 520 px).
        // The official refs start at x=1260 with rail divider at x=1350.
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.495;
        let chrome_top = chrome::header_height(full, s);
        let chrome_bottom = full.bottom() - chrome::footer_height(full, s);
        let launcher = Rect::from_min_max(full.min, pos2(full.right(), chrome_bottom));
        for (screen, is_ingame) in [(launcher, false), (full, true)] {
            let qam = compute_qam_layout(screen, s, 1.0, is_ingame);
            close_px(qam.panel_rect.left(), 1260.0);
            close_px(qam.panel_rect.right(), 1920.0);
            close_px(qam.divider_x, 1350.0);
            close_px(qam.rail_rect.width(), 90.0);
            close_px(qam.content_pane.width(), 570.0);
            assert_eq!(qam.rail_rect.right(), qam.content_pane.left());
            assert_eq!(qam.header_rect.x_range(), qam.viewport.x_range());
            close_px(qam.panel_rect.top(), if is_ingame { full.top() } else { chrome_top });
            close_px(qam.panel_rect.bottom(), chrome_bottom);
            assert_eq!(qam.header_rect.bottom(), qam.viewport.top());
        }
    }

    #[test]
    fn w15_qam_horizontal_floor_respects_zoom_narrow_viewports_and_sliding_clip() {
        // Ratio floor on a regular viewport, unchanged scale-aware logical
        // size at high zoom, and proportional narrow-width compression.
        let origin = pos2(23.0, 17.0);
        for (available, s, width, rail) in [
            (1280.0, 1.0, 440.0, 60.0),
            (1920.0, 2.25, 783.0, 108.0),
            (220.0, 2.0, 198.0, 198.0 * 48.0 / 348.0),
            (0.0, 1.0, 0.0, 0.0),
        ] {
            let screen = Rect::from_min_size(origin, vec2(available, 360.0));
            for (extent, fraction) in [
                (0.0, 0.0),
                (0.5, 0.5),
                (1.0, 1.0),
                (1.5, 1.0),
                (f32::NAN, 0.0),
            ] {
                let qam = compute_qam_layout(screen, s, extent, true);
                close_px(qam.panel_rect.width(), width);
                close_px(qam.rail_rect.width(), rail);
                close_px(qam.panel_rect.left(), screen.right() - width * fraction);
                close_px(qam.panel_rect.intersect(qam.bounds).width().max(0.0), width * fraction);
                assert!(qam.panel_rect.left() >= screen.left() + available * 0.10 - 0.001);
                assert_eq!(qam.divider_x, qam.content_pane.left());
                assert_eq!(qam.content_pane.right(), qam.panel_rect.right());
                assert!(qam.content_pane.width() >= 0.0);
                let slots = compute_qam_rail_slots(qam.rail_rect, &keys(), s, true);
                if rail == 0.0 {
                    assert!(slots.is_empty());
                    continue;
                }
                assert_eq!(slots.len(), 6);
                assert!(slots.iter().all(|slot| qam.rail_rect.contains_rect(slot.rect)));
                assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top()));
            }
        }
    }



    #[test]
    fn w18_qam_header_uses_native_inner_top_and_divider_without_moving_outer_chrome() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.495;
        let bottom = full.bottom() - chrome::footer_height(full, s);
        let launcher = Rect::from_min_max(full.min, pos2(full.right(), bottom));
        for (screen, in_game) in [(launcher, false), (full, true)] {
            let layout = compute_qam_layout(screen, s, 1.0, in_game);
            let shift = if in_game { chrome::header_height(full, s) } else { 0.0 };
            close_px(layout.panel_rect.top(), 59.8 - shift);
            close_px(layout.panel_rect.bottom(), bottom);
            close_px(layout.rail_rect.top(), layout.panel_rect.top());
            close_px(layout.header_rect.top(), 76.0 - shift);
            close_px(layout.header_rect.bottom(), 197.6 - shift);
            close_px(layout.viewport.top(), 197.6 - shift);
            close_px(layout.content_pane.left(), 1350.0);
        }
    }

    #[test]
    fn w18_qam_wide_short_viewports_keep_the_available_first_row_space() {
        for (w, h, s) in [(1920.0, 100.0, 1.495), (1920.0, 240.0, 1.495),
            (1920.0, 350.0, 1.495), (3840.0, 300.0, 1.5), (220.0, 220.0, 2.0)]
        {
            let screen = Rect::from_min_size(pos2(13.0, 19.0), vec2(w, h));
            let layout = compute_qam_layout(screen, s, 0.6, true);
            let pane = layout.content_pane;
            let original_header = (SpMetrics::QAM_HEADER_HEIGHT * s).min(pane.height());
            let original_body = pane.height() - original_header;
            let minimum = original_body.min((SpMetrics::FIELD_ROW_HEIGHT + 24.0) * s);
            assert!(pane.contains_rect(layout.header_rect));
            assert!(pane.contains_rect(layout.viewport));
            assert!(layout.header_rect.height() >= original_header - 0.001);
            assert!(layout.viewport.height() + 0.001 >= minimum);
            assert_eq!(layout.viewport.top(), layout.header_rect.bottom());
            assert_eq!(layout.divider_x, pane.left());
        }
    }

    #[test]
    fn w17_qam_native_stock_bands_fit_reference_positions_without_a_sixth_stock_tab() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.495;
        let qam = compute_qam_layout(screen, s, 1.0, true);
        let tabs = keys();
        let slots = compute_native_qam_stock_slots(qam.rail_rect, &tabs, s, true);
        let ordinary = compute_native_qam_stock_slots(qam.rail_rect, &tabs[..5], s, false);
        assert_eq!(slots.iter().map(|slot| slot.tab).collect::<Vec<_>>(), tabs);
        assert_eq!(ordinary.len(), 5);
        assert_eq!(&slots[..5], ordinary.as_slice());
        let center_shift = chrome::header_height(screen, s) / 2.0;
        for (i, (top, bottom)) in [(177.0, 299.0), (298.0, 420.0),
            (420.0, 542.0), (542.0, 664.0), (785.0, 906.0)].into_iter().enumerate()
        {
            assert!((slots[i].rect.top() - (top - center_shift)).abs() <= 3.0, "stock slot {i} top: {:?}", slots[i].rect);
            assert!((slots[i].rect.bottom() - (bottom - center_shift)).abs() <= 3.0, "stock slot {i} bottom: {:?}", slots[i].rect);
        }
        let gap = pos2(qam.rail_rect.center().x, 724.0 - center_shift);
        assert!(slots.iter().all(|slot| !slot.rect.contains(gap)));
        assert_eq!(slots[5], compute_qam_rail_slots(qam.rail_rect, &tabs, s, true)[5]);
    }

    #[test]
    fn w17_qam_compact_stock_rail_keeps_all_real_ids_and_decky_dock_without_overlap() {
        let tabs = keys();
        for height in [0.0, 60.0, 240.0, 525.0, 850.0] {
            let rect = Rect::from_min_size(pos2(1260.0, 42.0), vec2(90.0, height));
            let slots = compute_native_qam_stock_slots(rect, &tabs, 1.495, true);
            let compact = compute_qam_rail_slots(rect, &tabs, 1.495, true);
            assert_eq!(slots, compact);
            assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top()));
            assert!(slots.iter().all(|slot| rect.contains_rect(slot.rect)));
        }
    }

    #[test]
    fn w11_qam_stock_rail_and_title_match_native_positions_at_reference_scale() {
        // Geometry from official Odin F2 captures o-67 through o-72. The
        // measured effective drawer scale is test input, not an app default.
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.90;
        let layout = compute_qam_layout(full, s, 1.0, true);
        let close = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() <= 2.0, "{actual} != {expected}");
        };
        close(layout.panel_rect.left(), 1260.0);
        close(layout.rail_rect.right(), 1350.0);
        close(layout.panel_rect.top(), full.top());
        close(layout.header_rect.bottom(), 197.0 - chrome::header_height(full, s));
        let tabs = [0, 1, 2, 3, 4, 5];
        let slots = compute_qam_rail_slots(layout.rail_rect, &tabs, s, false);
        close(slots[0].rect.top(), 177.0 - chrome::header_height(full, s) / 2.0);
        close(slots[0].rect.height(), 122.0);
        close(slots[5].rect.bottom(), 906.0 - chrome::header_height(full, s) / 2.0);
        assert!((slots[0].rect.top() - layout.rail_rect.top()
            - (layout.rail_rect.bottom() - slots[5].rect.bottom())).abs() < 0.01);
        assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() == pair[1].rect.top()));
    }

    #[test]
    fn w11_qam_compact_rail_keeps_decky_separate_without_displacing_normal_tabs_when_it_fits() {
        let tabs = [0, 1, 2, 3, 4, 5];
        for height in [68.0, 193.0, 351.0, 650.0, 970.0] {
            let rail = Rect::from_min_size(pos2(120.0, 83.0), vec2(72.0, height));
            let slots = compute_qam_rail_slots(rail, &tabs, 1.5, true);
            let ordinary = compute_qam_rail_slots(rail, &tabs[..5], 1.5, false);
            assert!(slots.iter().all(|slot| rail.expand(0.001).contains_rect(slot.rect)));
            assert!(slots.windows(2).all(|pair| pair[0].rect.bottom() <= pair[1].rect.top()));
            assert_eq!(slots.iter().map(|slot| slot.tab).collect::<Vec<_>>(), tabs);
            assert_eq!(slots[5].rect.bottom(), rail.bottom() - (8.0_f32 * 1.5).min(height * 0.05));
            if ordinary[4].rect.bottom() <= slots[5].rect.top() {
                assert_eq!(&slots[..5], ordinary.as_slice());
            }
        }
    }

    #[test]
    fn m4_rail_actual_focus_frames_keep_normal_empty_and_steppable_routes_distinct() {
        let tabs = keys();
        let active = tabs[2];
        let content = Id::unique("test-qam-content");
        let mut normal = Harness::new();

        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, None),
            (Some(active), 0, None)
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, Some(Dir::Right)),
            (Some(content), 0, Some(active))
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, None),
            (Some(content), 0, Some(content))
        );
        assert_eq!(
            normal.frame(&tabs[..5], active, Content::Button, Some(Dir::Left)),
            (Some(active), 0, Some(content))
        );

        let mut slider = Harness::new();
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, None).0,
            Some(active)
        );
        assert_eq!(
            slider
                .frame(&tabs[..5], active, Content::Slider, Some(Dir::Right))
                .0,
            Some(content)
        );
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, Some(Dir::Left)),
            (Some(content), -1, Some(content))
        );
        assert_eq!(slider.value, 4);
        assert_eq!(
            slider.frame(&tabs[..5], active, Content::Slider, Some(Dir::Right)),
            (Some(content), 1, Some(content))
        );
        assert_eq!(slider.value, 5);

        let mut empty = Harness::new();
        assert_eq!(
            empty.frame(&tabs[..5], active, Content::Empty, None).0,
            Some(active)
        );
        assert_eq!(
            empty
                .frame(&tabs[..5], active, Content::Empty, Some(Dir::Right))
                .0,
            Some(active)
        );
        assert_eq!(
            empty
                .frame(&tabs[..5], active, Content::Empty, Some(Dir::Up))
                .0,
            Some(tabs[1])
        );
        assert!(!empty.focus.exists(tabs[5]));
        assert!(!empty.focus.exists(Id::unique(("bp-qa", "close"))));
    }

    #[test]
    fn m4_rail_actual_focus_decky_keeps_legacy_horizontal_step_without_rail_jump() {
        let tabs = keys();
        let active = tabs[5];
        let content = Id::unique("test-qam-content");
        let mut decky = Harness::new();
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, None).0,
            Some(content)
        );
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, Some(Dir::Left)),
            (Some(content), -1, Some(content))
        );
        assert_eq!(
            decky.frame(&tabs, active, Content::DeckySubpage, Some(Dir::Right)),
            (Some(content), 1, Some(content))
        );
    }
}

#[cfg(test)]
mod m48r_opening_reflow {
    use super::*;
    use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, ViewportId, pos2, vec2};

    #[test]
    fn m48r_opening_release_cannot_be_inherited_across_live_scale_or_slide() {
        let tabs = DEFAULT_RAIL_TABS_7.map(|icon| Id::unique(("qam-open-reflow", icon as u8)));
        let decky = tabs[6];
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for ppp in [1.0_f32, 1.42, 1.5] {
            for ingame in [false, true] {
                for zoom in [100, 125, 150] {
                    let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / ppp, 1080.0 / ppp));
                    let body = Rect::from_min_max(pos2(0.0, 56.8 / ppp), pos2(full.right(), 1021.0 / ppp));
                    let host = LauncherQamFrame { full, body, picture_scale: 1.42 / ppp, auto_view: true };
                    let layout = |extent, text| if ingame {
                        compute_calibrated_qam_layout(full, 1.9 / ppp, ppp, text, false, extent, true)
                    } else {
                        host.layout(ppp, text, false, extent)
                    };
                    let last = |(g, s): (QamLayout, f32)| {
                        compute_calibrated_rail_slots(g.rail_rect, &tabs, s).last().unwrap().rect
                    };
                    let before_zoom = if zoom == 150 { 125 } else { 100 };
                    let started = layout(0.33, before_zoom);
                    let moved = layout(0.35, zoom);
                    let final_frame = layout(1.0, zoom);
                    let expected_width = if ingame { 660.0 } else { 346.5 * 1.42 * f32::from(zoom) / 100.0 };
                    assert!((final_frame.0.panel_rect.width() * ppp - expected_width).abs() < 0.2);
                    assert!(final_frame.0.viewport.bottom() < final_frame.0.bounds.bottom());
                    let shared = last(started).intersect(last(moved));
                    assert!(shared.is_positive(), "old/new are required to overlap: {ppp}, {ingame}, {zoom}");
                    let touch = shared.center();
                    let ctx = egui::Context::default();
                    let scope = Id::unique(("qam-open-reflow-scope", ingame));
                    let mut presentation = RailPresentation::default();
                    let mut now = 1.0;
                    let mut render = |(g, s): (QamLayout, f32), events| {
                        now += 0.015;
                        let mut raw = RawInput { screen_rect: Some(full), time: Some(now), events, focused: true, ..Default::default() };
                        raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                        let mut seen = None;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let clip = g.visible_panel().intersect(ui.clip_rect());
                            let slots = compute_calibrated_rail_slots(g.rail_rect, &tabs, s);
                            let rect = slots.last().unwrap().rect;
                            let paint_clip = g.content_pane.union(g.rail_rect).intersect(clip);
                            let complete = complete_rail_slot(rect, clip, paint_clip);
                            let ready = presentation.observe(scope, 1, ui.ctx().cumulative_frame_nr(),
                                clip, slots, true).0;
                            let receipt = witness_rail_contact(ui, decky, complete.then_some(rect));
                            let painter = ui.painter().with_clip_rect(paint_clip);
                            paint_qam_rail_tab(&painter, rect, DEFAULT_RAIL_TABS_7[6], true, false, true, 0, s);
                            seen = Some((ready, complete, receipt, rect.intersect(paint_clip), rect));
                            assert!((ui.ctx().pixels_per_point() - ppp).abs() < 0.001);
                        });
                        crate::test_textures::finish_frame(&ctx, &mut out);
                        let (ready, complete, receipt, painted, rect) = seen.unwrap();
                        assert_eq!(out.shapes.iter().find_map(|s| match &s.shape {
                            egui::Shape::Rect(r) if r.fill == QamPalette::RAIL_TAB_UNFOCUSED_BG => Some(s.clip_rect),
                            _ => None,
                        }), painted.is_positive().then_some(painted));
                        (ready, complete, receipt, rect)
                    };
                    let partial = render(layout(0.07, before_zoom), vec![]);
                    assert!(!partial.0 && !partial.1 && partial.2.is_none());
                    assert!(!render(started, vec![]).0);
                    let down = render(started, vec![Event::PointerMoved(touch), button(touch, true)]);
                    assert!(down.0 && down.1 && down.2.is_none());
                    let shifted = render(moved, vec![button(touch, false)]);
                    assert!(shifted.2.is_none(), "old down reached moved Decky");
                    assert!(!shifted.0 && shifted.1, "moving paint inherited settled geometry");
                    assert!(!render(final_frame, vec![]).0);
                    let final_rect = last(final_frame);
                    let center = final_rect.center();
                    let fresh_down = render(final_frame, vec![Event::PointerMoved(center), button(center, true)]);
                    assert!(fresh_down.0 && fresh_down.1 && fresh_down.2.is_none());
                    let fresh_up = render(final_frame, vec![button(center, false)]);
                    assert_eq!(fresh_up.2, Some(final_rect));
                }
            }
        }
    }
}


#[cfg(test)]
mod m51h_rail_scope_reentry {
    use super::*;
    use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, ViewportId, pos2, vec2};

    #[test]
    fn w53_cover_and_same_geometry_scope_swap_retire_old_rail_contact_without_losing_fresh_body_route() {
        let tab_ids = DEFAULT_RAIL_TABS_7.map(|icon| Id::unique(("m51h-scope-swap", icon as u8)));
        let help = tab_ids[5];
        let decky = tab_ids[6];
        let body_id = Id::unique("m51h-body-action");
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        for ppp in [1.0_f32, 1.42, 2.0] {
            for text in [75_u8, 100, 200] {
                for game in [false, true] {
                    let full = Rect::from_min_size(pos2(7.0, 11.0), vec2(1920.0/ppp, 1080.0/ppp));
                    let body = Rect::from_min_max(pos2(full.left(),full.top()+56.8/ppp),
                        pos2(full.right(),full.bottom()-59.0/ppp));
                    let (layout, scale) = if game {
                        compute_calibrated_qam_layout(full, 1.9/ppp, ppp, text, false, 1.0, true)
                    } else {
                        LauncherQamFrame { full, body, picture_scale: 1.42/ppp, auto_view:true }
                            .layout(ppp,text,false,1.0)
                    };
                    let expect_width = if game { 660.0 } else { 346.5*1.42*f32::from(text)/100.0 };
                    assert!((layout.panel_rect.width()*ppp-expect_width).abs()<0.1);
                    assert!((scale*ppp-1.42*f32::from(text)/100.0).abs()<0.1);
                    let slots = compute_calibrated_rail_slots(layout.rail_rect,&tab_ids,scale);
                    assert_eq!(slots.len(),7);
                    assert!(slots.windows(2).all(|w| w[0].rect.bottom()==w[1].rect.top()));
                    let center=slots[6].rect.center();
                    let ctx=egui::Context::default();
                    let mut focus=Focus::default();
                    let mut presentation=RailPresentation::default();
                    let mut textures=crate::test_textures::FrameTextures::default();
                    let mut time=10.0;
                    let scope_a=Id::new(("launcher-or-game",game,1u64));
                    let scope_b=Id::new(("launcher-or-game",game,2u64));
                    let mut frame=|scope,live:bool,cover:bool,events:Vec<Event>,dir,confirm:bool,scroll:f32| {
                        time+=0.1;
                        let mut raw=RawInput{screen_rect:Some(full),time:Some(time),focused:true,events,..Default::default()};
                        raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                        let mut receipt=None;
                        let mut out=ctx.run_ui(raw,|ui|{
                            let clip=layout.visible_panel().intersect(ui.clip_rect());
                            let paint_clip=if cover { Rect::NOTHING } else {clip};
                            let (ready,handoff)=presentation.observe(scope,1,ui.ctx().cumulative_frame_nr(),clip,slots.clone(),live&&!cover);
                            let rf=begin_focus(ui,&mut focus,RailInput{preferred_entry:&[body_id],visible_tabs:&tab_ids,active_tab:help,decky_subpage:false,dir,
                                pressed:confirm&&ready,active:live&&!cover});
                            if !ready { focus.retire_drawer_pointer_for_repaint(); focus.take_press(); }
                            let mut actions=Vec::new();
                            for (slot,icon) in slots.iter().zip(DEFAULT_RAIL_TABS_7) {
                                let (hit,complete)=register_rail_slot(ui,&mut focus,slot.tab,slot.rect,clip,paint_clip,live&&!cover);
                                assert_eq!(complete,live&&!cover);
                                if hit.activated&&complete {actions.push(slot.tab);}
                                paint_qam_rail_tab(&ui.painter().with_clip_rect(paint_clip),slot.rect,icon,slot.tab==help,hit.focused,false,0,scale);
                            }
                            let row=Rect::from_min_size(pos2(layout.viewport.left()+10.0,layout.viewport.top()+60.0-scroll),vec2((layout.viewport.width()-20.0).max(1.0),30.0));
                            focus.item(ui,body_id,row,layout.viewport,Place::Page);
                            if rf.entered_empty {focus.end_drawer_entry(&[body_id],help);} else {focus.end(&[help],help);}
                            receipt=Some((ready,handoff,actions,focus.current));
                        });
                        textures.finish(&mut out);
                        let painted=out.shapes.iter().find_map(|s| match &s.shape{
                            egui::Shape::Rect(r) if matches!(r.fill,QamPalette::RAIL_TAB_FOCUSED_BG|QamPalette::RAIL_TAB_UNFOCUSED_BG)=>Some(s.clip_rect),_=>None});
                        assert_eq!(painted,(!cover).then_some(slots[5].rect));
                        receipt.unwrap()
                    };
                    assert!(!frame(scope_a,true,false,vec![],None,false,0.0).0);
                    assert!(frame(scope_a,true,false,vec![Event::PointerMoved(center),button(center,true)],None,false,0.0).0);
                    let swap=frame(scope_b,true,false,vec![button(center,false)],None,true,0.0);
                    assert_eq!((swap.0,swap.1,swap.2),(false,false,vec![]),"identical geometry cannot transfer previous scope release or A");
                    let down=frame(scope_b,true,false,vec![Event::PointerMoved(center),button(center,true)],None,false,0.0);
                    assert!(down.0);
                    assert!(frame(scope_b,true,true,vec![button(center,false)],None,false,0.0).2.is_empty());
                    assert!(!frame(scope_b,true,false,vec![],None,false,0.0).0);
                    assert!(frame(scope_b,true,false,vec![Event::PointerMoved(center),button(center,true)],None,false,0.0).0);
                    assert_eq!(frame(scope_b,true,false,vec![button(center,false)],None,false,0.0).2,vec![decky]);
                    // Body scrolling does not shift the rail. Right from hovered
                    // Decky first returns to the currently displayed Help tab.
                    assert_eq!(frame(scope_b,true,false,vec![],Some(Dir::Right),false,12.0).3,Some(help));
                    assert_eq!(frame(scope_b,true,false,vec![],Some(Dir::Right),false,16.0).3,Some(body_id));
                    assert_eq!(frame(scope_b,true,false,vec![],Some(Dir::Left),false,18.0).3,Some(help));
                }
            }
        }
    }
}

#[cfg(test)]
mod m54g_return {
    use super::*;
    use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamPalette, paint_qam_rail_tab_scaled};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Shape, TouchDeviceId, TouchId, TouchPhase, ViewportId, vec2};

    #[test]
    fn mixed_touch_pad_badge_and_last_to_first_on_live_rail() {
        for game in [false, true] {
        for ppp in [1.0_f32, 1.42, 2.0] {
        for text in [75_u8, 100, 200] {
            let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(1920.0/ppp,1080.0/ppp));
            let body = Rect::from_min_max(pos2(0.,56.8/ppp),pos2(full.right(),full.bottom()-59./ppp));
            let layout = |extent| if game {
                compute_calibrated_qam_layout(full,1.9/ppp,ppp,text,false,extent,true)
            } else {
                LauncherQamFrame { full, body, picture_scale:1.42/ppp, auto_view:true }
                    .layout(ppp,text,false,extent)
            };
            let (opened,scale)=layout(1.0);
            let expected=if game {660.0} else {346.5*1.42*f32::from(text)/100.0};
            assert!((opened.panel_rect.width()*ppp-expected).abs()<0.1);
            let tabs=DEFAULT_RAIL_TABS_7.map(|icon|Id::new(("m54g-wrap",icon as u8)));
            let first=tabs[0]; let last=tabs[6];
            let slots=compute_calibrated_rail_slots(opened.rail_rect,&tabs,scale);
            assert_eq!(slots.len(),7);
            assert!(slots.windows(2).all(|pair| pair[0].rect.bottom()==pair[1].rect.top()));
            let first_center=slots[0].rect.center();
            let last_center=slots[6].rect.center();
            let ctx=egui::Context::default();
            let mut fonts=egui::FontDefinitions::default();
            let numeric=fonts.families[&egui::FontFamily::Proportional].clone();
            fonts.families.insert(egui::FontFamily::Name("bold".into()),numeric);
            ctx.set_fonts(fonts);
            let mut focus=Focus::default(); focus.current=Some(last);
            let mut witness=RailPresentation::default();
            let mut textures=crate::test_textures::FrameTextures::default();
            let mut time=0.0;
            let scope=Id::new(("m54g-drawer",game));
            let mut frame=|extent,count,update,selected,visit,step:Option<i32>,a,events:Vec<Event>| {
                time+=0.1;
                let (g,s)=layout(extent);
                let slots=compute_calibrated_rail_slots(g.rail_rect,&tabs,s);
                let mut raw=RawInput{screen_rect:Some(full),time:Some(time),focused:true,events,..Default::default()};
                raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point=Some(ppp);
                let mut receipt=None;
                let mut out=ctx.run_ui(raw,|ui|{
                    let clip=g.visible_panel().intersect(ui.clip_rect());
                    let (ready,_)=witness.observe(scope,visit,ui.ctx().cumulative_frame_nr(),clip,slots.clone(),extent>0.0);
                    let mut actions=Vec::new();
                    let mut complete_ids=Vec::new();
                    let mut interactive=Vec::new();
                    begin_focus(ui,&mut focus,RailInput{
                        preferred_entry:&[],visible_tabs:&tabs,active_tab:selected,decky_subpage:false,
                        dir:None,pressed:a&&ready,active:extent>0.0
                    });
                    if !ready {focus.retire_drawer_pointer_for_repaint();focus.take_press();}
                    for (i,(slot,icon)) in slots.iter().zip(DEFAULT_RAIL_TABS_7).enumerate(){
                        let (hit,complete)=register_rail_slot(ui,&mut focus,slot.tab,slot.rect,clip,clip,extent>0.);
                        if complete {complete_ids.push(slot.tab);}
                        if let Some(r)=hit.response.as_ref(){interactive.push((slot.tab,r.interact_rect));}
                        if hit.activated&&complete{actions.push(slot.tab);}
                        paint_qam_rail_tab_scaled(&ui.painter().with_clip_rect(clip),slot.rect,icon,
                            slot.tab==selected,hit.focused,i==6&&update,if i==0{count}else{0},s,
                            if hit.focused{26.5/24.0}else{1.0});
                    }
                    // Same production wrap resolver, given its real set of complete painted bands.
                    let next=step.filter(|_|ready).and_then(|delta|
                        presented_neighbor(&tabs,selected,delta,|id|complete_ids.contains(&id)));
                    focus.end(&[selected],selected);
                    // Fixture mirrors the host's focus assignment after accepting a step.
                    if let Some(target)=next { focus.current=Some(target); focus.by_pointer=false; }
                    receipt=Some((ready,actions,next,complete_ids,interactive,focus.current));
                });
                textures.finish(&mut out);
                let mut labels=Vec::new(); let mut dots=0;
                for sh in &out.shapes {
                    match &sh.shape {
                        Shape::Text(t) if ["99+","1","9"].contains(&t.galley.text()) =>{
                            assert!(slots[0].rect.contains_rect(sh.clip_rect));
                            labels.push(t.galley.text().to_owned());
                        }
                        Shape::Circle(c) if c.fill==QamPalette::PLUGIN_DOT_ORANGE => {
                            let r=Rect::from_center_size(c.center,vec2(c.radius*2.,c.radius*2.));
                            assert!(slots[6].rect.contains_rect(r)); dots+=1;
                        }
                        _=>{}
                    }
                }
                let receipt=receipt.unwrap();
                for (id,rect) in &receipt.4 {
                    let slot=slots.iter().find(|slot|slot.tab==*id).unwrap().rect;
                    assert_eq!(*rect,slot,"interaction belongs exactly to painted band");
                    assert!(receipt.3.contains(id));
                }
                (receipt.0,receipt.1,receipt.2,receipt.3,receipt.5,labels,dots)
            };
            let touch=|finger,down,pos:Pos2|vec![
                Event::PointerMoved(pos),
                Event::Touch{device_id:TouchDeviceId(1),id:TouchId(finger),pos,force:None,phase:if down{TouchPhase::Start}else{TouchPhase::End}},
                Event::PointerButton{pos,button:PointerButton::Primary,pressed:down,modifiers:Modifiers::NONE}
            ];
            // Primed fully open, both badge and update marker are observational,
            // with no changes to the complete rail identities or contact boxes.
            assert!(!frame(1.,137,true,last,1,None,false,vec![]).0);
            let stable=frame(1.,137,true,last,1,None,false,vec![]);
            assert_eq!(stable.3,tabs); assert_eq!(stable.5,["99+"]);assert_eq!(stable.6,1);
            // Controller last-to-first and back have actual complete painted endpoints.
            assert_eq!(frame(1.,9,true,last,1,Some(1),false,vec![]).2,Some(first));
            assert_eq!(frame(1.,0,false,first,2,Some(-1),false,vec![]).2,None,"new visit cannot inherit step");
            assert_eq!(frame(1.,0,false,first,2,Some(-1),false,vec![]).2,Some(last));
            // Fresh native touch sees the whole notification tile, not just the badge.
            let down=frame(1.,137,true,first,2,None,false,touch(10,true,first_center));
            assert!(down.1.is_empty());
            let up=frame(1.,0,false,first,2,None,false,touch(10,false,first_center));
            assert_eq!(up.1,[first]); assert_eq!(up.3,tabs);
            assert!(up.5.is_empty()); assert_eq!(up.6,0);
            // Tail contact is retired as the drawer slides into a partial horizontal slot.
            assert!(frame(1.,1,true,first,2,None,false,touch(11,true,last_center)).1.is_empty());
            let partial=frame(0.04,9,true,last,2,Some(1),true,touch(11,false,last_center));
            assert!(partial.1.is_empty()); assert_eq!(partial.2,None);assert!(partial.3.is_empty());
            let moving=frame(0.5,9,true,last,2,Some(1),true,vec![]);
            assert!(moving.1.is_empty());assert_eq!(moving.2,None);
            let returning=frame(1.,1,true,last,3,Some(1),true,vec![]);
            assert!(returning.1.is_empty());assert_eq!(returning.2,None);
            let ready=frame(1.,1,true,last,3,None,false,vec![]);
            assert!(ready.0);assert_eq!(ready.3,tabs);assert_eq!(ready.5,["1"]);assert_eq!(ready.6,1);
            assert!(frame(1.,1,true,last,3,None,false,touch(12,true,last_center)).1.is_empty());
            let live=frame(1.,9,false,last,3,None,false,touch(12,false,last_center));
            assert_eq!(live.1,[last]);assert_eq!(live.3,tabs);assert_eq!(live.5,["9"]);assert_eq!(live.6,0);
            // Fresh controller use after touch-up stays live without requiring
            // a second physical touch, and wrap arrives at the first real tile.
            let pad=frame(1.,9,false,last,3,Some(1),false,vec![]);
            assert_eq!((pad.2,pad.4),(Some(first),Some(first)));
            // The host changes visit with the accepted selection; old A on
            // its first paint is retired, then a fresh A targets only the head.
            assert!(frame(1.,9,false,first,4,None,true,vec![]).1.is_empty());
            assert_eq!(frame(1.,9,false,first,4,None,true,vec![]).1,[first]);
        }}}
    }
}


#[cfg(test)]
mod m56n_voice_reflow {
    use super::*;
    use super::super::panel_paint::{DEFAULT_RAIL_TABS_7, QamTabIcon, paint_qam_rail_tab_scaled};
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, ViewportId, vec2};

    #[test]
    fn optional_voice_reflows_painted_plugin_band_without_inheriting_old_contact() {
        for game in [false, true] {
            for ppp in [1.42_f32, 2.0] {
                let full = Rect::from_min_size(Pos2::ZERO, vec2(960.0 / ppp, 420.0 / ppp));
                let body = Rect::from_min_max(pos2(0.0, 56.8 / ppp),
                    pos2(full.right(), full.bottom() - 59.0 / ppp));
                let (layout, scale) = if game {
                    compute_calibrated_qam_layout(full, 1.9 / ppp, ppp, 150, false, 1.0, true)
                } else {
                    LauncherQamFrame { full, body, picture_scale: 1.42 / ppp, auto_view: true }
                        .layout(ppp, 150, false, 1.0)
                };
                let old = DEFAULT_RAIL_TABS_7.to_vec();
                let mut offered = old.clone();
                offered.insert(6, QamTabIcon::Voice);
                let ids = |icons: &[QamTabIcon]| icons.iter().map(|&icon|
                    Id::new(("m56n-voice", icon as u8))).collect::<Vec<_>>();
                let old_ids = ids(&old);
                let new_ids = ids(&offered);
                let plugin = *old_ids.last().unwrap();
                let help = old_ids[5];
                let old_slots = compute_calibrated_rail_slots(layout.rail_rect, &old_ids, scale);
                let new_slots = compute_calibrated_rail_slots(layout.rail_rect, &new_ids, scale);
                let old_hit = old_slots.last().unwrap().rect;
                let new_hit = new_slots.last().unwrap().rect;
                let shared = old_hit.intersect(new_hit);
                assert!(shared.is_positive() && old_hit != new_hit);
                let pos = shared.center(); // still the physical Plugin band after reflow
                let ctx = egui::Context::default();
                let mut fonts = egui::FontDefinitions::default();
                let numeric = fonts.families[&egui::FontFamily::Proportional].clone();
                fonts.families.insert(egui::FontFamily::Name("bold".into()), numeric);
                ctx.set_fonts(fonts);
                let mut focus = Focus::default();
                focus.current = Some(plugin);
                let mut presentation = RailPresentation::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut time = 0.0;
                let scope = Id::new(("voice-reflow", game));
                let mut frame = |icons: &[QamTabIcon], selected, a, step: Option<i32>, events:Vec<Event>| {
                    time += 0.1;
                    let tabs = ids(icons);
                    let slots = compute_calibrated_rail_slots(layout.rail_rect, &tabs, scale);
                    let mut raw = RawInput { screen_rect: Some(full), time: Some(time),
                        focused: true, events, ..Default::default() };
                    raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
                    let mut receipt = None;
                    let mut out = ctx.run_ui(raw, |ui| {
                        let clip = layout.visible_panel().intersect(ui.clip_rect());
                        let (ready, _) = presentation.observe(scope, 1, ui.ctx().cumulative_frame_nr(),
                            clip, slots.clone(), true);
                        begin_focus(ui, &mut focus, RailInput { preferred_entry: &[],
                            visible_tabs: &tabs, active_tab: selected, decky_subpage: false,
                            dir: None, pressed: a && ready, active: true });
                        if !ready { focus.retire_drawer_pointer_for_repaint(); focus.take_press(); }
                        let mut actions = Vec::new();
                        let mut tail = None;
                        let mut complete = Vec::new();
                        for (slot, icon) in slots.iter().zip(icons) {
                            let (hit, whole) = register_rail_slot(ui, &mut focus, slot.tab, slot.rect, clip, clip, true);
                            if whole { complete.push(slot.tab); }
                            if hit.activated && whole { actions.push(slot.tab); }
                            if slot.tab == plugin { tail = hit.response.as_ref().map(|r| r.interact_rect); }
                            paint_qam_rail_tab_scaled(&ui.painter().with_clip_rect(clip), slot.rect,
                                *icon, slot.tab == selected, hit.focused, *icon == QamTabIcon::Plugins,
                                if *icon == QamTabIcon::Notifications {127} else {0}, scale,
                                if hit.focused {26.5 / 24.0} else {1.0});
                        }
                        let next = step.filter(|_| ready).and_then(|delta|
                            presented_neighbor(&tabs, selected, delta, |id| complete.contains(&id)));
                        focus.end(&[selected], selected);
                        if let Some(next) = next { focus.current = Some(next); focus.by_pointer = false; }
                        receipt = Some((ready, actions, tail, next, complete));
                    });
                    textures.finish(&mut out);
                    let result = receipt.unwrap();
                    assert_eq!(result.4, tabs, "all actual offered slots must be whole");
                    if result.0 {
                        assert_eq!(result.2, Some(slots.last().unwrap().rect));
                    } else if let Some(rect) = result.2 {
                        assert_eq!(rect, slots.last().unwrap().rect);
                    }
                    result
                };
                let edge = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
                    pressed, modifiers: Modifiers::NONE };
                assert!(!frame(&old, plugin, false, None, vec![]).0);
                assert!(frame(&old, plugin, false, None, vec![Event::PointerMoved(pos), edge(true)]).0);
                let changed = frame(&offered, plugin, true, Some(-1), vec![edge(false)]);
                assert!(!changed.0 && changed.1.is_empty() && changed.3.is_none(),
                    "new Voice tile invalidates held Plugin contact and controller intent");
                let routed = frame(&offered, plugin, false, Some(-1), vec![]);
                let voice = new_ids[6];
                assert_eq!(routed.3, Some(voice));
                assert_eq!(frame(&offered, voice, false, Some(1), vec![]).3, Some(plugin));
                assert_eq!(frame(&offered, plugin, true, None, vec![]).1, vec![plugin]);
                assert!(frame(&offered, plugin, false, None, vec![Event::PointerMoved(pos), edge(true)]).1.is_empty());
                assert!(frame(&old, plugin, true, None, vec![edge(false)]).1.is_empty());
                assert_eq!(frame(&old, plugin, false, Some(-1), vec![]).3, Some(help));
                assert_eq!(frame(&old, help, false, Some(1), vec![]).3, Some(plugin));
                assert_eq!(frame(&old, plugin, true, None, vec![]).1, vec![plugin]);
                assert!(frame(&old, plugin, false, None, vec![Event::PointerMoved(pos), edge(true)]).1.is_empty());
                assert_eq!(frame(&old, plugin, false, None, vec![edge(false)]).1, vec![plugin],
                    "fresh pointer contact remains actionable after returning from controller input");
            }
        }
    }
}
