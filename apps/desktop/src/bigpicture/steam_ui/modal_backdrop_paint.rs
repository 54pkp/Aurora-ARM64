//! Same-frame overlay backdrop sampling for D01 Power and launcher QAM.
//! The renderer supplies a callback for its actual composited pixels. No saved
//! image, previous frame or reference PNG is ever an input to this effect.
use egui::{Color32, Painter, Rect};
use std::{any::Any, sync::{Arc, Weak}};

pub(crate) const D01_DIM: f32 = 0.85;
const D01_BLUR_CSS_PX: f32 = 3.0;
/// Verified SteamOS `<BackgroundGlass>` `.darkblur` dim factor (`rgba(0,0,0,0.70)`).
pub(crate) const BACKGROUND_GLASS_DIM: f32 = 0.70;
/// SteamOS idle launcher `<BackgroundGlass>` `.Blur` uses `blur(8px)` on
/// BOTH side drawers. CSS pixels become point sigma once at the paint scale;
/// the actual Glow/CPU kernel then multiplies once by the physical DPR.
/// QA109/113's six-CSS-pixel QAM-only calibration is historical, not a
/// second production token: same-background official Guide/QAM pixels agree.
pub(crate) const BACKGROUND_GLASS_BLUR_CSS_PX: f32 = 8.0;
// Keep the larger halo budget for launcher side drawers on high-DPI surfaces.
const BASE_RADIUS: usize = 48;
// Keep the software kernel bounded by the same paired-tap capacity as Glow.
pub(crate) const MAX_PAIRS: usize = 49;
const MAX_RADIUS: usize = (MAX_PAIRS - 1) * 2;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BackdropBlur {
    sigma_points: f32,
    launcher_qam: bool,
    preserve_destination_alpha: bool,
}

impl BackdropBlur {
    pub(crate) fn sigma_points(self) -> f32 { self.sigma_points }

    /// Admission for native callbacks without constructing Gaussian weights
    /// in the UI pass. The renderer still validates its actual mapping.
    pub(crate) fn supports_ppp(self, ppp: f32) -> bool {
        let limit = if self.launcher_qam { MAX_RADIUS } else { BASE_RADIUS };
        BlurKernel::validated_sigma(self.sigma_points, ppp, limit).is_some()
    }

    pub(crate) fn kernel(self, pixels_per_point: f32) -> Option<BlurKernel> {
        let sigma_points = self.sigma_points();
        let mut kernel = if self.launcher_qam {
            BlurKernel::launcher_qam(sigma_points, pixels_per_point)
        } else {
            BlurKernel::new(sigma_points, pixels_per_point)
        }?;
        // The draw-buffer capture compatibility is independent of the
        // compositor alpha policy, including the ordinary-sized D01 dialog.
        kernel.preserve_destination_alpha = self.preserve_destination_alpha;
        Some(kernel)
    }
}

fn veil_alpha(dim: f32, extent: f32) -> u8 {
    if !dim.is_finite() || !extent.is_finite() {
        return 0;
    }
    (255.0 * dim.clamp(0.0, 1.0) * extent.clamp(0.0, 1.0)).round() as u8
}

fn effective_veil_alpha(alpha: u8, opacity: f32) -> u8 {
    if alpha == 0 || !opacity.is_finite() || opacity <= 0.0 {
        return 0;
    }
    Color32::from_black_alpha(alpha)
        .gamma_multiply(opacity.clamp(0.0, 1.0))
        .a()
}

/// Decompose `target \ cover` into up to four disjoint positive rectangles.
fn subtract_rect(target: Rect, cover: Rect, out: &mut Vec<Rect>) {
    let overlap = target.intersect(cover);
    if !overlap.is_positive() {
        out.push(target);
        return;
    }
    let strips = [
        Rect::from_min_max(target.min, egui::pos2(target.right(), overlap.top())),
        Rect::from_min_max(egui::pos2(target.left(), overlap.bottom()), target.max),
        Rect::from_min_max(
            egui::pos2(target.left(), overlap.top()),
            egui::pos2(overlap.left(), overlap.bottom()),
        ),
        Rect::from_min_max(
            egui::pos2(overlap.right(), overlap.top()),
            egui::pos2(target.right(), overlap.bottom()),
        ),
    ];
    for strip in strips {
        if strip.is_positive() {
            out.push(strip);
        }
    }
}

fn subtract_covered_rects(target: Rect, covers: &[Rect]) -> Vec<Rect> {
    let mut remaining = vec![target];
    let mut next = Vec::new();
    for &cover in covers {
        if remaining.is_empty() {
            break;
        }
        next.clear();
        for piece in remaining.drain(..) {
            subtract_rect(piece, cover, &mut next);
        }
        std::mem::swap(&mut remaining, &mut next);
    }
    remaining
}

fn is_uncovered(rect: Rect, covers: &[Rect]) -> bool {
    rect.is_positive() && !covers.iter().any(|cover| cover.intersect(rect).is_positive())
}

pub(crate) fn paint_power_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    paint_d01_backdrop_guarded(painter, rect, points_per_css_px, extent, false, None, callback);
}

type DrawCallback = dyn Any + Send + Sync;

#[derive(Clone)]
struct BackdropShapes {
    // Weak because the native callback may hold the context itself. Never
    // keep a strong callback in context data across passes.
    marker: Option<(egui::layers::ShapeIdx, Weak<DrawCallback>)>,
    veil: egui::layers::ShapeIdx,
}


#[derive(Clone)]
pub(crate) struct RootVeilTicket(Arc<()>);

#[derive(Clone)]
struct RootDialogVeil {
    // The requested aperture (including its currently covered pieces) and
    // effective alpha belong to this exact paint submission.
    rect: Rect,
    alpha: u8,
    layer: egui::LayerId,
    shapes: BackdropShapes,
    slots: Option<[egui::layers::ShapeIdx; 2]>,
    ticket: RootVeilTicket,
    order: u64,
    veil_clip: Rect,
    veil_ink: egui::Shape,
    extra_veils: Vec<(egui::layers::ShapeIdx, egui::Shape)>,
    marker_clip: Option<Rect>,
    aux_ink: egui::Shape,
}

#[derive(Clone)]
struct RootVeilList {
    frame: u64,
    pass: u64,
    entries: Vec<RootDialogVeil>,
}

fn d01_veil_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("ordinary-root-d01-veil", ctx.viewport_id()))
}

fn glass_veil_key(ctx: &egui::Context) -> egui::Id {
    egui::Id::unique(("ordinary-root-glass-veil", ctx.viewport_id()))
}

impl RootDialogVeil {
    fn capture(p: &Painter, rect: Rect, alpha: u8, shapes: BackdropShapes,
        slots: Option<[egui::layers::ShapeIdx; 2]>, extra_veils: Vec<egui::layers::ShapeIdx>) -> Option<Self> {
        let layer = p.layer_id();
        let (veil_clip, marker_clip) = p.ctx().graphics(|g| {
            let list = g.get(layer)?;
            let veil = list.all_entries().nth(shapes.veil.0)?;
            if !matches!(&veil.shape, egui::Shape::Noop) || veil.clip_rect != rect {
                return None;
            }
            if !extra_veils.iter().all(|index| list.all_entries().nth(index.0)
                .is_some_and(|part| part.clip_rect == rect && matches!(&part.shape, egui::Shape::Noop)))
            {
                return None;
            }
            let marker_index = slots.map(|s| s[0]).or_else(|| shapes.marker.as_ref().map(|m| m.0));
            let marker_clip = match marker_index {
                Some(index) => {
                    let entry = list.all_entries().nth(index.0)?;
                    match &shapes.marker {
                        Some((_, weak)) if entry.clip_rect == rect && matches!(&entry.shape, egui::Shape::Callback(mark)
                            if mark.rect == rect && weak.upgrade().is_some_and(|old| Arc::ptr_eq(&old, &mark.callback))) => {},
                        None if entry.clip_rect.contains_rect(rect) && matches!(&entry.shape, egui::Shape::Noop) => {},
                        _ => return None,
                    }
                    Some(entry.clip_rect)
                }
                None => None,
            };
            Some((veil.clip_rect, marker_clip))
        })?;
        Some(Self {
            rect, alpha, layer, shapes, slots, ticket: RootVeilTicket(Arc::new(())), order: 0,
            veil_clip, veil_ink: egui::Shape::Noop,
            extra_veils: extra_veils.into_iter().map(|idx| (idx, egui::Shape::Noop)).collect(),
            marker_clip, aux_ink: egui::Shape::Noop,
        })
    }

    fn veil_matches(&self, ctx: &egui::Context) -> bool {
        ctx.graphics(|g| g.get(self.layer).and_then(|list|
            list.all_entries().nth(self.shapes.veil.0)).is_some_and(|entry|
                entry.clip_rect == self.veil_clip && entry.shape == self.veil_ink))
    }

    fn extra_matches(&self, ctx: &egui::Context, index: egui::layers::ShapeIdx, ink: &egui::Shape) -> bool {
        ctx.graphics(|g| g.get(self.layer).and_then(|list| list.all_entries().nth(index.0))
            .is_some_and(|entry| entry.clip_rect == self.veil_clip && &entry.shape == ink))
    }

    fn marker_matches(&self, ctx: &egui::Context) -> bool {
        let index = self.slots.map(|s| s[0]).or_else(|| self.shapes.marker.as_ref().map(|m| m.0));
        let Some(index) = index else { return true };
        ctx.graphics(|g| g.get(self.layer).and_then(|list|
            list.all_entries().nth(index.0)).is_some_and(|entry| {
                if Some(entry.clip_rect) != self.marker_clip { return false; }
                match (&self.shapes.marker, &entry.shape) {
                    (None, shape) => shape == &self.aux_ink,
                    (Some((_, weak)), egui::Shape::Callback(mark)) => mark.rect == self.rect
                        && weak.upgrade().is_some_and(|old| Arc::ptr_eq(&old, &mark.callback)),
                    _ => false,
                }
            }))
    }

    fn live(&self, ctx: &egui::Context) -> bool {
        self.veil_matches(ctx)
            && self.extra_veils.iter().all(|(index, ink)| self.extra_matches(ctx, *index, ink))
            && (self.slots.is_none() || self.marker_matches(ctx))
    }

    fn retire(&self, ctx: &egui::Context) {
        // A replaced entry may belong to another control. Withdraw only the
        // surviving exact pieces/callback of our own paint submission.
        let veil = self.veil_matches(ctx);
        let marker_index = self.slots.map(|s| s[0]).or_else(|| self.shapes.marker.as_ref().map(|m| m.0));
        let marker = marker_index.filter(|_| self.marker_matches(ctx));
        let extra: Vec<_> = self.extra_veils.iter().filter_map(|(index, ink)|
            self.extra_matches(ctx, *index, ink).then_some(*index)).collect();
        if veil || marker.is_some() || !extra.is_empty() {
            ctx.graphics_mut(|g| {
                let list = g.entry(self.layer);
                if veil { list.mutate_shape(self.shapes.veil, |s| s.shape = egui::Shape::Noop); }
                for index in extra { list.mutate_shape(index, |s| s.shape = egui::Shape::Noop); }
                if let Some(marker) = marker {
                    list.mutate_shape(marker, |s| s.shape = egui::Shape::Noop);
                }
            });
        }
    }

    fn replace_ink(&mut self, ctx: &egui::Context, pieces: Vec<egui::Shape>) {
        let mut pieces = pieces;
        // An unneeded callback slot is still an explicitly owned inert slot.
        // Use it for the first strip, retaining two plain rectangles for the
        // common top/bottom gap; larger composites stay inside this exact pair.
        let aux = if self.slots.is_some() && self.shapes.marker.is_none() && pieces.len() > 1 {
            pieces.remove(0)
        } else { egui::Shape::Noop };
        // Existing non-slotted partial aperture owners originally emit one
        // rectangle per uncovered strip. Retain those real slots and only
        // use a composite if a subsequent refinement needs more pieces.
        let mut remaining = pieces.into_iter();
        let ink = if self.extra_veils.is_empty() {
            combine_veil_ink(remaining.by_ref().collect())
        } else {
            remaining.next().unwrap_or(egui::Shape::Noop)
        };
        let extra: Vec<_> = (0..self.extra_veils.len()).map(|i| {
            if i + 1 == self.extra_veils.len() {
                combine_veil_ink(remaining.by_ref().collect())
            } else { remaining.next().unwrap_or(egui::Shape::Noop) }
        }).collect();
        if self.veil_ink == ink && self.aux_ink == aux
            && self.extra_veils.iter().zip(&extra).all(|((_, old), new)| old == new)
        { return; }
        // Direct shape replacement retains the original layer, ordering and
        // clip and uses the already opacity-adjusted alpha exactly once.
        if self.live(ctx) {
            ctx.graphics_mut(|g| {
                let list = g.entry(self.layer);
                list.mutate_shape(self.shapes.veil, |entry| entry.shape = ink.clone());
                for ((index, _), shape) in self.extra_veils.iter().zip(&extra) {
                    list.mutate_shape(*index, |entry| entry.shape = shape.clone());
                }
                if let Some(slots) = self.slots.filter(|_| self.shapes.marker.is_none()) {
                    list.mutate_shape(slots[0], |entry| entry.shape = aux.clone());
                }
            });
            self.veil_ink = ink;
            self.aux_ink = aux;
            for ((_, old), new) in self.extra_veils.iter_mut().zip(extra) { *old = new; }
        }
    }
}

fn combine_veil_ink(mut pieces: Vec<egui::Shape>) -> egui::Shape {
    match pieces.len() {
        0 => egui::Shape::Noop,
        1 => pieces.pop().unwrap(),
        _ => egui::Shape::Vec(pieces),
    }
}

fn current_veil_list(ctx: &egui::Context, key: egui::Id, frame: u64, pass: u64)
    -> Vec<RootDialogVeil>
{
    ctx.data(|d| d.get_temp::<RootVeilList>(key))
        .filter(|list| list.frame == frame && list.pass == pass)
        .map_or_else(Vec::new, |list| list.entries)
}

fn store_live_veils(ctx: &egui::Context, key: egui::Id, frame: u64, pass: u64,
    entries: Vec<RootDialogVeil>)
{
    ctx.data_mut(|d| {
        if entries.is_empty() { d.remove::<RootVeilList>(key); }
        else { d.insert_temp(key, RootVeilList { frame, pass, entries }); }
    });
}

#[derive(Clone, Copy)]
struct VeilPiece {
    rect: Rect,
    alpha: u8,
}

fn raise_veil_pieces(pieces: &mut Vec<VeilPiece>, cover: Rect, alpha: u8) {
    let mut next = Vec::new();
    for piece in pieces.drain(..) {
        let overlap = piece.rect.intersect(cover);
        if alpha <= piece.alpha || !overlap.is_positive() {
            next.push(piece);
        } else {
            let mut exclusive = Vec::new();
            subtract_rect(piece.rect, overlap, &mut exclusive);
            next.extend(exclusive.into_iter().map(|rect| VeilPiece { rect, alpha: piece.alpha }));
            next.push(VeilPiece { rect: overlap, alpha });
        }
    }
    *pieces = next;
}

fn piece_ink(rect: Rect, whole: bool, pieces: Vec<VeilPiece>) -> Vec<egui::Shape> {
    let fill = |rect, alpha| egui::Shape::rect_filled(rect, 0.0, Color32::from_black_alpha(alpha));
    if whole && pieces.first().is_some_and(|first| pieces.iter().all(|p| p.alpha == first.alpha)) {
        // Proven full occupancy, not an area sum or approximate bounding box.
        return vec![fill(rect, pieces[0].alpha)];
    }
    pieces.into_iter().map(|p| fill(p.rect, p.alpha)).collect()
}

// Keep the two families' receipts distinct. Only the same ROOT viewport/pass
// composes both sets, in submission order; child viewports retain their local
// family policy. Never adopt a shape merely because it is black.
struct LiveVeils {
    frame: u64,
    pass: u64,
    key: egui::Id,
    other: Option<egui::Id>,
    entries: Vec<(egui::Id, RootDialogVeil)>,
}

impl LiveVeils {
    fn load(ctx: &egui::Context, key: egui::Id) -> Self {
        let d01 = d01_veil_key(ctx);
        let glass = glass_veil_key(ctx);
        let other = (ctx.viewport_id() == egui::ViewportId::ROOT)
            .then_some(if key == d01 { glass } else { d01 });
        let frame = ctx.cumulative_frame_nr();
        let pass = ctx.cumulative_pass_nr();
        let mut entries = Vec::new();
        let mut stale = false;
        for family in [Some(key), other].into_iter().flatten() {
            for entry in current_veil_list(ctx, family, frame, pass) {
                if entry.live(ctx) { entries.push((family, entry)); }
                else { entry.retire(ctx); stale = true; }
            }
        }
        entries.sort_by_key(|(_, entry)| entry.order);
        let mut live = Self { frame, pass, key, other, entries };
        if stale { live.rebuild(ctx); }
        live
    }

    fn covers(&self) -> Vec<Rect> {
        self.entries.iter().map(|(_, entry)| entry.rect).collect()
    }

    fn push(&mut self, entry: RootDialogVeil) {
        self.push_at(entry, None);
    }

    fn push_at(&mut self, mut entry: RootDialogVeil, prior_order: Option<u64>) {
        entry.order = prior_order.unwrap_or_else(|| self.entries.last().map_or(0, |(_, old)| old.order + 1));
        let index = self.entries.partition_point(|(_, old)| old.order < entry.order);
        self.entries.insert(index, (self.key, entry));
    }

    fn previous_slot_order(&self, p: &Painter, slots: [egui::layers::ShapeIdx; 2]) -> Option<u64> {
        self.entries.iter().find(|(family, entry)| {
            *family == self.key && entry.layer == p.layer_id() && entry.slots == Some(slots)
        }).map(|(_, entry)| entry.order)
    }

    fn permits_d01_blur(&self, rect: Rect, layer: egui::LayerId,
        replacement: Option<([egui::layers::ShapeIdx; 2], u64)>) -> bool
    {
        self.entries.iter().all(|(_, entry)| {
            !entry.rect.intersect(rect).is_positive() || replacement.is_some_and(|(slots, order)| {
                // Rewriting an already owned slot does not move it to the end of
                // the paint list. A later dim-only entry cannot have tinted its
                // source. Never resample a preceding veil or duplicate a blur.
                entry.layer == layer && entry.order > order
                    && entry.shapes.marker.is_none() && entry.shapes.veil.0 > slots[1].0
                    && entry.slots.is_none_or(|other| other[0].0 > slots[1].0)
            })
        })
    }

    fn rebuild(&mut self, ctx: &egui::Context) {
        // Each point is assigned to its earliest proven aperture. Later
        // requests raise only their own intersection. Retaining all live
        // claims, including currently empty slot ink, lets a replacement
        // withdraw its contribution without sticking its alpha to older ink.
        let mut preceding = Vec::new();
        for i in 0..self.entries.len() {
            let receipt = &self.entries[i].1;
            let rect = receipt.rect;
            let uncovered = subtract_covered_rects(rect, &preceding);
            let whole = uncovered.as_slice() == [rect];
            let mut pieces: Vec<_> = uncovered.into_iter()
                .map(|rect| VeilPiece { rect, alpha: receipt.alpha }).collect();
            for (_, next) in &self.entries[i + 1..] {
                raise_veil_pieces(&mut pieces, next.rect, next.alpha);
            }
            let ink = piece_ink(rect, whole, pieces);
            self.entries[i].1.replace_ink(ctx, ink);
            preceding.push(rect);
        }
    }

    fn save(self, ctx: &egui::Context) {
        for key in [Some(self.key), self.other].into_iter().flatten() {
            let entries = self.entries.iter().filter(|(family, _)| *family == key)
                .map(|(_, entry)| entry.clone()).collect();
            store_live_veils(ctx, key, self.frame, self.pass, entries);
        }
    }

    fn take_slots(&mut self, p: &Painter, slots: [egui::layers::ShapeIdx; 2]) -> bool {
        if slots[0].0.checked_add(1) != Some(slots[1].0) { return false; }
        let layer = p.layer_id();
        if let Some(index) = self.entries.iter().position(|(family, entry)|
            *family == d01_veil_key(p.ctx()) && entry.layer == layer && entry.slots == Some(slots)) {
            let (_, old) = self.entries.remove(index);
            // load already proved both entries, including the marker/Noop.
            old.retire(p.ctx());
            self.rebuild(p.ctx());
            return true;
        }
        // A dormant covered contribution may itself contain Noop ink.
        // Its index does not become an unclaimed reservation.
        if self.entries.iter().any(|(_, entry)| entry.layer == layer && slots.iter().any(|slot|
            *slot == entry.shapes.veil
                || entry.slots.is_some_and(|owned| owned.contains(slot))
                || entry.shapes.marker.as_ref().is_some_and(|m| m.0 == *slot)
                || entry.extra_veils.iter().any(|(index, _)| index == slot)))
        { return false; }
        // Only declared, adjacent inert slots with the current painter clip
        // can establish a fresh owner. Do not clear another control's paint.
        p.ctx().graphics(|g| g.get(layer).is_some_and(|list| slots.iter().all(|slot|
            list.all_entries().nth(slot.0).is_some_and(|entry|
                entry.clip_rect == p.clip_rect() && matches!(&entry.shape, egui::Shape::Noop)))))
    }
}

// Opaque slot ticket for the GL preset adapter's exact receipt. It proves
// only this paint ledger's current owned pair; arbitrary Vecs, stale passes,
// other viewports/layers and externally replaced slots cannot acquire it.
pub(crate) fn owned_d01_slot_ticket(p: &Painter, slots: [egui::layers::ShapeIdx; 2])
    -> Option<RootVeilTicket>
{
    let ctx = p.ctx();
    if ctx.viewport_id() != egui::ViewportId::ROOT { return None; }
    let key = d01_veil_key(ctx);
    let frame = ctx.cumulative_frame_nr();
    let pass = ctx.cumulative_pass_nr();
    current_veil_list(ctx, key, frame, pass).into_iter()
        .find(|entry| entry.slots == Some(slots) && entry.layer == p.layer_id() && entry.live(ctx))
        .map(|entry| entry.ticket)
}

pub(crate) fn owned_d01_slot_matches(p: &Painter, slots: [egui::layers::ShapeIdx; 2],
    ticket: &RootVeilTicket) -> bool
{
    owned_d01_slot_ticket(p, slots).is_some_and(|current| Arc::ptr_eq(&current.0, &ticket.0))
}

pub(crate) fn retire_owned_d01_slots(p: &Painter, slots: [egui::layers::ShapeIdx; 2],
    ticket: &RootVeilTicket) -> bool
{
    if !owned_d01_slot_matches(p, slots, ticket) { return false; }
    let mut live = LiveVeils::load(p.ctx(), d01_veil_key(p.ctx()));
    let retired = live.take_slots(p, slots);
    if retired {
        // The verified reservation is inert again on the owning painter's
        // original clip. A smaller prior submission must not poison reopen.
        for slot in slots { p.set(slot, egui::Shape::Noop); }
    }
    live.save(p.ctx());
    retired
}

fn paint_d01_backdrop_guarded(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    preserve_destination_alpha: bool,
    slots: Option<[egui::layers::ShapeIdx; 2]>,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let ctx = painter.ctx();
    let mut live = LiveVeils::load(ctx, d01_veil_key(ctx));
    let replacement = slots.and_then(|slots| live.previous_slot_order(painter, slots).map(|order| (slots, order)));
    if let Some(slots) = slots {
        if !live.take_slots(painter, slots) {
            ctx.request_repaint();
            live.save(ctx);
            return;
        }
        // Exact caller-owned inert or retired pair only.
        for slot in slots { painter.set(slot, egui::Shape::Noop); }
    }
    let clipped = rect.intersect(painter.clip_rect());
    let e = if extent.is_finite() { extent.clamp(0.0, 1.0) } else { 1.0 };
    let alpha = effective_veil_alpha(veil_alpha(D01_DIM, e), painter.opacity());
    if !clipped.is_finite() || !clipped.is_positive() || alpha == 0 || !painter.is_visible() {
        live.save(ctx);
        return;
    }

    let p = painter.with_clip_rect(clipped);
    let emit = |index: usize, shape: egui::Shape| {
        if let Some(slots) = slots { p.set(slots[index], shape); slots[index] }
        else { p.add(shape) }
    };
    let sigma_points = D01_BLUR_CSS_PX * points_per_css_px * e;
    let mut marker = None;
    // A covered request can only keep a blur in its original, earlier
    // reservation when no overlapping blur has already been submitted.
    if live.permits_d01_blur(clipped, p.layer_id(), replacement) && p.opacity() >= 0.999
        && p.is_visible() && sigma_points.is_finite() && sigma_points > 0.0
    {
        if let Some(callback) = callback(BackdropBlur {
            sigma_points, launcher_qam: false, preserve_destination_alpha,
        }) {
            let weak = Arc::downgrade(&callback);
            marker = Some((emit(0, egui::Shape::Callback(egui::PaintCallback { rect: clipped, callback })), weak));
        }
    }
    let veil = emit(1, egui::Shape::Noop);
    let extra = if slots.is_none() {
        (1..subtract_covered_rects(clipped, &live.covers()).len())
            .map(|_| p.add(egui::Shape::Noop)).collect()
    } else { Vec::new() };
    if let Some(receipt) = RootDialogVeil::capture(&p, clipped, alpha,
        BackdropShapes { marker, veil }, slots, extra)
    {
        live.push_at(receipt, replacement.map(|(_, order)| order));
        live.rebuild(ctx);
    }
    live.save(ctx);
}

/// D01 dialog has the same verified dim and narrow Gaussian as Power; its
/// existing root Glow transport retains the window's destination alpha.
pub(crate) fn paint_dialog_backdrop(
    painter: &Painter,
    rect: Rect,
    points_per_css_px: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    paint_d01_backdrop_guarded(painter, rect, points_per_css_px, extent, true, None, callback);
}

pub(crate) fn paint_dialog_backdrop_at(
    painter: &Painter, rect: Rect, points_per_css_px: f32, extent: f32,
    slots: Option<[egui::layers::ShapeIdx; 2]>,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    paint_d01_backdrop_guarded(painter, rect, points_per_css_px, extent, true, slots, callback);
}

/// Verified SteamOS launcher QAM dim factor (`rgba(0,0,0,0.70)`, `BackgroundGlass .darkblur`).
pub(crate) const QAM_BACKDROP_DIM: f32 = BACKGROUND_GLASS_DIM;

/// Shared outer `<BackgroundGlass>` same-frame Gaussian blur underlay for launcher
/// side drawers (Right QAM and Left Main Menu), retaining the high-DPI-safe
/// `MAX_RADIUS = 96` halo budget on strictly the exposed canvas rectangle.
pub(crate) fn paint_background_glass_blur(
    painter: &Painter,
    exposed: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let _ = paint_background_glass_blur_tracked(painter, exposed, blur_css_px, scale, extent, callback);
}

fn paint_background_glass_blur_tracked(
    painter: &Painter,
    exposed: Rect,
    blur_css_px: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) -> Option<(egui::layers::ShapeIdx, Weak<DrawCallback>)> {
    if !exposed.is_finite()
        || !blur_css_px.is_finite()
        || blur_css_px <= 0.0
        || !extent.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
        || painter.opacity() < 0.999
        || !painter.is_visible()
    {
        return None;
    }
    let rect = exposed.intersect(painter.clip_rect());
    let sigma_points = blur_css_px * scale * extent.clamp(0.0, 1.0);
    if rect.is_positive() && sigma_points > 0.0 && sigma_points.is_finite()
        && !has_live_glass_veil(painter.ctx(), rect)
    {
        if let Some(callback) = callback(BackdropBlur { sigma_points, launcher_qam: true, preserve_destination_alpha: true }) {
            let weak = Arc::downgrade(&callback);
            let idx = painter.with_clip_rect(rect).add(egui::PaintCallback { rect, callback });
            return Some((idx, weak));
        }
    }
    None
}

/// True when the current pass already holds a live `<BackgroundGlass>` dim veil
/// overlapping `rect`, so a side-drawer switch or duplicate footer pass must not
/// resample already-dimmed pixels.
pub(crate) fn has_live_glass_veil(ctx: &egui::Context, rect: Rect) -> bool {
    if !rect.is_finite() || !rect.is_positive() {
        return false;
    }
    let live = LiveVeils::load(ctx, glass_veil_key(ctx));
    let covered = !is_uncovered(rect, &live.covers());
    live.save(ctx);
    covered
}

/// Samples only the exposed launcher to the left of the right QAM drawer using
/// the same production `<BackgroundGlass>` blur token as the left drawer.
#[cfg(test)]
pub(crate) fn paint_launcher_qam_underlay(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() {
        return;
    }
    let exposed = launcher_qam_exposed(bounds, panel_left);
    paint_background_glass_blur(painter, exposed, BACKGROUND_GLASS_BLUR_CSS_PX, scale, extent, callback);
}

fn launcher_qam_exposed(bounds: Rect, panel_left: f32) -> Rect {
    Rect::from_min_max(
        bounds.min,
        egui::pos2(panel_left.min(bounds.right()), bounds.bottom()),
    )
}

/// Unified outer `<BackgroundGlass>` launcher QAM backdrop (`sp.js` Mod 13434 / 70240)
/// used identically across all 7 QAM tabs and all Decky subpages: emits the single
/// invariant Gaussian blur underlay followed by one pure-black `rgba(0,0,0,0.70)` dim
/// veil strictly on the exposed left canvas (`blur -> dim`).
pub(crate) fn paint_launcher_qam_backdrop(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    scale: f32,
    extent: f32,
    callback: impl FnOnce(BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    let mut callback = Some(callback);
    paint_launcher_qam_backdrop_with_footer(
        painter, bounds, panel_left, Rect::NOTHING, scale, extent,
        |_, blur| callback.take().and_then(|callback| callback(blur)),
    );
}

/// Only a full-width launcher aperture on the same root can leave the global
/// translucent footer below it. Never infer a footer from a cropped child.
pub(crate) fn launcher_qam_footer_band(bounds: Rect, root: Rect, clip: Rect) -> Rect {
    if !bounds.is_finite() || !bounds.is_positive() || !root.is_finite()
        || !root.is_positive() || bounds.left() != root.left() || bounds.right() != root.right()
        || bounds.top() < root.top()
    {
        return Rect::NOTHING;
    }
    let band = background_glass_footer_band(bounds, root);
    if band.is_positive() && band.intersect(clip) == band {
        band
    } else {
        Rect::NOTHING
    }
}

/// The optional footer is disjoint from the exposed body. Submit both blur
/// markers before either veil so Glow can source both from the same pre-glass
/// root, including the shared Gaussian halo. Dim-only fallback follows the
/// exact same geometry when the callback is unavailable.
pub(crate) fn paint_launcher_qam_backdrop_with_footer(
    painter: &Painter,
    bounds: Rect,
    panel_left: f32,
    footer: Rect,
    scale: f32,
    extent: f32,
    mut callback: impl FnMut(Rect, BackdropBlur) -> Option<Arc<dyn Any + Send + Sync>>,
) {
    if !bounds.is_finite() || !panel_left.is_finite() || !extent.is_finite() {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    if e <= 0.0 || veil_alpha(QAM_BACKDROP_DIM, e) == 0 {
        return;
    }
    let body = launcher_qam_exposed(bounds, panel_left);
    // A stale aperture (e.g. while the root is resized) must not lay a
    // second dim/blur over the body. Only its exact disjoint full-width
    // continuation is eligible, whether Glow is available or not.
    let footer = disjoint_launcher_footer(bounds, footer);
    let ctx = painter.ctx();
    let live = LiveVeils::load(ctx, glass_veil_key(ctx));
    let covers = live.covers();
    live.save(ctx);
    let regions = [body, footer];
    let mut markers: [Option<(egui::layers::ShapeIdx, Weak<DrawCallback>)>; 2] = [None, None];
    for (slot, region) in regions.into_iter().enumerate() {
        let rect = region.intersect(painter.clip_rect());
        if rect.is_positive() && is_uncovered(rect, &covers) {
            markers[slot] = paint_background_glass_blur_tracked(
                painter, rect, BACKGROUND_GLASS_BLUR_CSS_PX, scale, e,
                |blur| callback(rect, blur),
            );
        }
    }
    for (region, marker) in regions.into_iter().zip(markers) {
        paint_background_glass_dim_internal(painter, region, QAM_BACKDROP_DIM, e, marker);
    }
}

fn disjoint_launcher_footer(bounds: Rect, footer: Rect) -> Rect {
    if bounds.is_finite() && bounds.is_positive() && footer.is_finite() && footer.is_positive()
        && footer.left() == bounds.left() && footer.right() == bounds.right()
        && footer.top() == bounds.bottom()
    { footer } else { Rect::NOTHING }
}

/// Full-width bottom strip occupied by the semi-transparent global `.BasicFooter`
/// directly below `drawer_bounds` (`drawer_bounds.bottom() .. full_viewport.bottom()`).
/// Returns `Rect::NOTHING` when `drawer_bounds` already reaches `full_viewport.bottom()`.
pub(crate) fn background_glass_footer_band(drawer_bounds: Rect, full_viewport: Rect) -> Rect {
    if !drawer_bounds.is_finite()
        || !full_viewport.is_finite()
        || full_viewport.bottom() <= drawer_bounds.bottom() + 0.5
    {
        return Rect::NOTHING;
    }
    Rect::from_min_max(
        egui::pos2(drawer_bounds.left(), drawer_bounds.bottom()),
        egui::pos2(drawer_bounds.right(), full_viewport.bottom()),
    )
}

/// The launcher side drawer and QAM can paint in either order in one pass.
/// Register the left body's actual aperture, not just its blur rectangle:
/// the panel itself paints after this full-width dim.
pub(crate) fn paint_launcher_body_glass_dim(painter: &Painter, bounds: Rect, extent: f32) {
    paint_background_glass_dim_internal(painter, bounds, BACKGROUND_GLASS_DIM, extent, None);
}

/// Paint the single unified `<BackgroundGlass>` dim (`rgba(0,0,0,dim * extent)`) across
/// the disjoint bottom `footer_band` behind a semi-transparent global footer, avoiding
/// opaque black cutoffs and never double-darkening `drawer_bounds`.
pub(crate) fn paint_background_glass_footer_dim(
    painter: &Painter,
    footer_band: Rect,
    dim: f32,
    extent: f32,
) {
    paint_background_glass_dim_internal(painter, footer_band, dim, extent, None);
}

fn paint_background_glass_dim_internal(
    painter: &Painter,
    footer_band: Rect,
    dim: f32,
    extent: f32,
    marker: Option<(egui::layers::ShapeIdx, Weak<DrawCallback>)>,
) {
    if !footer_band.is_finite()
        || !footer_band.is_positive()
        || !dim.is_finite()
        || !extent.is_finite()
    {
        return;
    }
    let e = extent.clamp(0.0, 1.0);
    let alpha = veil_alpha(dim, e);
    let effective = effective_veil_alpha(alpha, painter.opacity());
    let clip = footer_band.intersect(painter.clip_rect());
    if effective == 0 || !clip.is_positive() || !painter.is_visible() {
        return;
    }
    let ctx = painter.ctx();
    let mut live = LiveVeils::load(ctx, glass_veil_key(ctx));
    let p = painter.with_clip_rect(clip);
    // A callback is emitted before the matching dim phase. If another live
    // aperture already covered any of it, withdraw only that exact marker.
    let marker = if is_uncovered(clip, &live.covers()) {
        marker
    } else {
        if let Some((index, weak)) = marker {
            ctx.graphics_mut(|g| {
                let list = g.entry(p.layer_id());
                let ours = list.all_entries().nth(index.0).is_some_and(|entry|
                    entry.clip_rect == clip && matches!(&entry.shape, egui::Shape::Callback(mark)
                        if mark.rect == clip && weak.upgrade().is_some_and(|old| Arc::ptr_eq(&old, &mark.callback))));
                if ours { list.mutate_shape(index, |entry| entry.shape = egui::Shape::Noop); }
            });
        }
        None
    };
    let veil = p.add(egui::Shape::Noop);
    let extra = (1..subtract_covered_rects(clip, &live.covers()).len())
        .map(|_| p.add(egui::Shape::Noop)).collect();
    if let Some(receipt) = RootDialogVeil::capture(&p, clip, effective,
        BackdropShapes { marker, veil }, None, extra)
    {
        live.push(receipt);
        live.rebuild(ctx);
    }
    live.save(ctx);
}

/// A launcher QAM child is painted after the sharp root header and before
/// the footer. Sample the real page and its footer underlay, never re-filter
/// header glyphs. A cropped/unrelated child cannot claim the root scrim.
pub(crate) fn qam_preset_glass_rect(root: Rect, body: Rect, clip: Rect) -> Option<Rect> {
    if !root.is_finite() || !root.is_positive() || !body.is_finite() || !body.is_positive()
        || root.left() != body.left() || root.right() != body.right() || !root.contains_rect(body)
    {
        return None;
    }
    let glass = root.with_min_y(body.top());
    clip.contains_rect(glass).then_some(glass)
}

/// Grow a framebuffer rectangle by a symmetric halo, clamped to the frame.
/// The caller's pixel origin can be bottom-left (Glow) or top-left (software).
pub(crate) fn expand_scissor([x, y, dx, dy]: [i32; 4], [w, h]: [i32; 2], px: i32, py: i32) -> [i32; 4] {
    let (l, b) = ((x - px).max(0), (y - py).max(0));
    [l, b, (x + dx).saturating_add(px).min(w) - l, (y + dy).saturating_add(py).min(h) - b]
}

pub(crate) struct BlurKernel {
    pub radius: usize,
    pub weights: [f32; MAX_RADIUS + 1],
    // Glow BackgroundGlass keeps the destination/window alpha unchanged.
    pub(crate) preserve_destination_alpha: bool,
}
impl BlurKernel {
    pub fn new(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, BASE_RADIUS, false)
    }

    pub fn launcher_qam(sigma_points: f32, ppp: f32) -> Option<Self> {
        Self::with_radius_limit(sigma_points, ppp, MAX_RADIUS, true)
    }

    fn validated_sigma(sigma_points: f32, ppp: f32, limit: usize) -> Option<f32> {
        let sigma = sigma_points * ppp;
        if !sigma.is_finite()
            || !ppp.is_finite()
            || ppp <= 0.0
            || sigma < 0.25
            || sigma * 3.0 > limit as f32
        {
            return None;
        }
        Some(sigma)
    }

    fn with_radius_limit(sigma_points: f32, ppp: f32, limit: usize, preserve_destination_alpha: bool) -> Option<Self> {
        let sigma = Self::validated_sigma(sigma_points, ppp, limit)?;
        let radius = (3.0 * sigma).ceil() as usize;
        let mut weights = [0.0; MAX_RADIUS + 1];
        for (i, w) in weights.iter_mut().take(radius + 1).enumerate() {
            let x = i as f32 / sigma;
            *w = (-0.5 * x * x).exp();
        }
        let sum = weights[0] + 2.0 * weights[1..=radius].iter().sum::<f32>();
        for w in &mut weights {
            *w /= sum;
        }
        Some(Self { radius, weights, preserve_destination_alpha })
    }
    /// Combine neighboring discrete taps into one bilinear GPU fetch.
    pub fn pairs(&self) -> ([f32; MAX_PAIRS], [f32; MAX_PAIRS], i32) {
        let mut offsets = [0.0; MAX_PAIRS];
        let mut weights = [0.0; MAX_PAIRS];
        weights[0] = self.weights[0];
        let mut count = 1;
        for i in (1..=self.radius).step_by(2) {
            let a = self.weights[i];
            let b = if i < self.radius {
                self.weights[i + 1]
            } else {
                0.0
            };
            weights[count] = a + b;
            offsets[count] = i as f32 + b / (a + b);
            count += 1;
        }
        (offsets, weights, count as i32)
    }
}

#[cfg(test)]
mod software {
    use super::{BlurKernel, expand_scissor};
    use egui::Rect;
    include!("modal_backdrop_software.rs");
}
#[cfg(test)]
pub(crate) use software::{blur_rgba8, blur_rgba8_pair};

#[cfg(test)]
pub(crate) mod veil_evidence {
    use super::*;
    use egui::epaint::{ClippedShape, Primitive, RectShape, WHITE_UV};

    // (paint-list index, raw ink, owning scissor, black alpha). A clipped
    // composite inherits one scissor, not an independent scissor per leaf.
    pub(crate) type Part = (usize, Rect, Rect, u8);

    pub(crate) fn parts(
        ctx: &egui::Context, out: &egui::FullOutput,
        select: impl Fn(usize, &RectShape, Rect) -> bool,
    ) -> Vec<Part> {
        fn leaves<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a RectShape>) {
            match shape {
                egui::Shape::Rect(r) => out.push(r),
                egui::Shape::Vec(children) => children.iter().for_each(|s| leaves(s, out)),
                _ => {}
            }
        }
        let mut result = Vec::new();
        for (index, entry) in out.shapes.iter().enumerate() {
            let mut rects = Vec::new();
            leaves(&entry.shape, &mut rects);
            for r in rects {
                if r.fill.a() == 0 || r.fill != Color32::from_black_alpha(r.fill.a())
                    || !select(index, r, entry.clip_rect) { continue; }
                assert!(r.rect.is_positive() && entry.clip_rect.contains_rect(r.rect));
                assert_eq!(r.corner_radius, egui::CornerRadius::ZERO);
                assert_eq!((r.stroke.width, r.blur_width, r.angle), (0.0, 0.0, 0.0));
                assert!(r.brush.is_none(), "a textured quad is not the solid veil");
                // Read the actual egui tessellation, including the inherited
                // clip. The center must lie inside a triangle of solid veil ink.
                let mesh = ctx.tessellate(vec![ClippedShape {
                    shape: egui::Shape::Rect(r.clone()), ..entry.clone()
                }], out.pixels_per_point);
                assert_eq!(mesh.len(), 1);
                assert_eq!(mesh[0].clip_rect, entry.clip_rect);
                let Primitive::Mesh(m) = &mesh[0].primitive else { panic!("not veil triangles") };
                let p = r.rect.center();
                let cross = |a: egui::Pos2, b: egui::Pos2, q: egui::Pos2| {
                    (b.x - a.x) * (q.y - a.y) - (b.y - a.y) * (q.x - a.x)
                };
                assert!(m.indices.chunks_exact(3).any(|ix| {
                    let v = [ix[0], ix[1], ix[2]].map(|i| &m.vertices[i as usize]);
                    let [a, b, c] = v.map(|v| v.pos);
                    let edges = [cross(a, b, p), cross(b, c, p), cross(c, a, p)];
                    v.iter().all(|v| v.color == r.fill && v.uv == WHITE_UV)
                        && cross(a, b, c) != 0.0
                        && (edges.iter().all(|x| *x >= 0.0) || edges.iter().all(|x| *x <= 0.0))
                }), "no solid {:?} mesh at {p:?}", r.fill);
                result.push((index, r.rect, entry.clip_rect, r.fill.a()));
            }
        }
        result
    }

    pub(crate) fn assert_coverage(parts: &[Part], viewport: Rect, claims: &[(Rect, u8)]) {
        // Both observed boundaries and expected ones partition the plane.
        // Checking entire half-open cell interiors detects even a thin gap,
        // duplicate, or off-by-one strip: no center sampling or area tolerance.
        let mut xs = vec![viewport.left(), viewport.right()];
        let mut ys = vec![viewport.top(), viewport.bottom()];
        for r in parts.iter().map(|(_, r, clip, _)| r.intersect(*clip))
            .chain(claims.iter().map(|&(r, _)| r))
        {
            assert!(r.is_finite() && r.is_positive() && viewport.contains_rect(r));
            xs.extend([r.left(), r.right()]);
            ys.extend([r.top(), r.bottom()]);
        }
        xs.sort_by(f32::total_cmp); xs.dedup();
        ys.sort_by(f32::total_cmp); ys.dedup();
        for x in xs.windows(2) {
            for y in ys.windows(2) {
                let cell = Rect::from_min_max(egui::pos2(x[0], y[0]), egui::pos2(x[1], y[1]));
                let ink: Vec<_> = parts.iter().filter(|(_, r, clip, _)| r.intersect(*clip).contains_rect(cell))
                    .map(|part| part.3).collect();
                let expected = claims.iter().filter(|(r, alpha)| *alpha != 0 && r.contains_rect(cell))
                    .map(|&(_, alpha)| alpha).max();
                assert_eq!(ink.as_slice(), expected.as_slice(), "veil coverage at {cell:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;


    #[test]
    fn m57e_reserved_dialog_repaint_keeps_blur_before_later_dim_only_glass() {
        let root = Rect::from_min_max(egui::pos2(4.0, 7.0), egui::pos2(84.0, 67.0));
        let clip = root.shrink(2.0);
        let request = Rect::from_min_max(egui::pos2(10.0, 12.0), egui::pos2(61.0, 61.0));
        let glass = Rect::from_min_max(egui::pos2(20.0, 16.0), egui::pos2(67.0, 64.0));
        for has_transport in [true, false] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let raw = || {
                let mut raw = egui::RawInput { screen_rect: Some(root), ..Default::default() };
                raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
                raw
            };
            let make = |blur| has_transport.then(|| Arc::new(blur) as Arc<DrawCallback>);
            let mut out = ctx.run_ui(raw(), |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let slots = [p.add(egui::Shape::Noop), p.add(egui::Shape::Noop)];
                paint_dialog_backdrop_at(&p, request, 1.0, 1.0, Some(slots), make);
                paint_launcher_body_glass_dim(&p, glass, 1.0);
                paint_dialog_backdrop_at(&p, request, 1.5, 1.0, Some(slots), make);
            });
            textures.finish(&mut out);
            let parts = veil_evidence::parts(&ctx, &out, |_, _, _| true);
            veil_evidence::assert_coverage(&parts, root, &[(request, 217), (glass, 179)]);
            // The overlap belongs to the reserved dialog ink, not the later
            // glass slot. Compare the actual paint-list positions.
            let overlap = request.intersect(glass).center();
            let glass_only = egui::pos2(65.0, 49.0);
            let ink_index = |point| parts.iter().find(|(_, rect, _, _)| rect.contains(point))
                .map(|part| (part.0, part.3)).unwrap();
            let (overlap_idx, overlap_alpha) = ink_index(overlap);
            let (glass_idx, glass_alpha) = ink_index(glass_only);
            assert_eq!((overlap_alpha, glass_alpha), (217, 179));
            assert!(overlap_idx < glass_idx, "replacement must retain its actual earlier paint position");
            let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, entry)| {
                if let egui::Shape::Callback(mark) = &entry.shape {
                    Some((i, entry.clip_rect, mark))
                } else { None }
            }).collect();
            assert_eq!(markers.len(), usize::from(has_transport));
            if let Some((idx, scissor, mark)) = markers.first().copied() {
                assert_eq!((mark.rect, scissor), (request, request));
                assert!(parts.iter().all(|(i, rect, _, _)| *i > idx || !rect.intersect(request).is_positive()));
                let blur = *mark.callback.downcast_ref::<BackdropBlur>().unwrap();
                assert_eq!(blur.sigma_points(), 4.5);
                let k = blur.kernel(out.pixels_per_point).unwrap();
                assert!(k.preserve_destination_alpha);
                let mut rgba: Vec<_> = (0..128 * 104).flat_map(|i| {
                    let val = if (i / 128 + i % 128) % 2 == 0 { 28 } else { 208 };
                    [val, 11, 13, (i % 251) as u8]
                }).collect();
                let before = rgba.clone();
                let px = Rect::from_min_max(
                    (mark.rect.min.to_vec2() * out.pixels_per_point).to_pos2(),
                    (mark.rect.max.to_vec2() * out.pixels_per_point).to_pos2(),
                );
                assert!(blur_rgba8(&mut rgba, 128, 104, px, &k));
                assert_ne!(rgba, before);
                assert!(rgba.chunks_exact(4).zip(before.chunks_exact(4)).all(|(a, b)| a[3] == b[3]));
                assert_eq!(&rgba[..4], &before[..4]);
            }

            let mut closed = ctx.run_ui(raw(), |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_launcher_body_glass_dim(&p, glass, 1.0);
            });
            textures.finish(&mut closed);
            let parts = veil_evidence::parts(&ctx, &closed, |_, _, _| true);
            veil_evidence::assert_coverage(&parts, root, &[(glass, 179)]);
            assert!(!closed.shapes.iter().any(|s| matches!(s.shape, egui::Shape::Callback(_))));
        }
    }


    #[test]
    fn m57e_reserved_repaint_wont_resample_earlier_ink_or_duplicate_a_later_blur() {
        let xy = egui::pos2;
        let root = Rect::from_min_max(xy(0.0, 0.0), xy(90.0, 70.0));
        let old = Rect::from_min_max(xy(5.0, 10.0), xy(28.0, 56.0));
        let new = Rect::from_min_max(xy(5.0, 10.0), xy(53.0, 56.0));
        let glass = Rect::from_min_max(xy(33.0, 14.0), xy(72.0, 62.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let make = |blur| Some(Arc::new(blur) as Arc<DrawCallback>);
        for earlier_dim in [true, false] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                let p = ui.painter();
                if earlier_dim {
                    paint_launcher_body_glass_dim(p, glass, 1.0);
                }
                let slots = [p.add(egui::Shape::Noop), p.add(egui::Shape::Noop)];
                paint_dialog_backdrop_at(p, old, 1.0, 1.0, Some(slots), make);
                if !earlier_dim {
                    paint_launcher_qam_backdrop(p, glass, glass.right(), 1.0, 1.0, make);
                }
                paint_dialog_backdrop_at(p, new, 1.5, 1.0, Some(slots), make);
            });
            textures.finish(&mut out);
            let parts = veil_evidence::parts(&ctx, &out, |_, _, _| true);
            veil_evidence::assert_coverage(&parts, root, &[(new, 217), (glass, 179)]);
            let markers: Vec<_> = out.shapes.iter().filter_map(|entry| match &entry.shape {
                egui::Shape::Callback(mark) => Some((entry.clip_rect, mark.rect)),
                _ => None,
            }).collect();
            let expected = if earlier_dim { vec![] } else { vec![(glass, glass)] };
            assert_eq!(markers, expected);
        }
    }


    fn m40u_alpha_at(shapes: &[egui::epaint::ClippedShape], point: egui::Pos2) -> Vec<u8> {
        fn collect(shape: &egui::Shape, point: egui::Pos2, out: &mut Vec<u8>) {
            match shape {
                egui::Shape::Vec(children) => children.iter().for_each(|s| collect(s, point, out)),
                egui::Shape::Rect(r) if r.rect.contains(point) && r.fill.r() == 0
                    && r.fill.g() == 0 && r.fill.b() == 0 && r.fill.a() != 0 => out.push(r.fill.a()),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for entry in shapes {
            if entry.clip_rect.contains(point) { collect(&entry.shape, point, &mut out); }
        }
        out
    }

    fn m40u_check_max(shapes: &[egui::epaint::ClippedShape], root: Rect, claims: &[(Rect, u8)]) {
        // Exhaust the interior of every cell in the exact rect arrangement.
        // No boundary or sample-point epsilon is used to hide an overlap.
        let mut xs = vec![root.left(), root.right()];
        let mut ys = vec![root.top(), root.bottom()];
        for (rect, _) in claims {
            xs.extend([rect.left(), rect.right()]);
            ys.extend([rect.top(), rect.bottom()]);
        }
        xs.sort_by(f32::total_cmp); xs.dedup();
        ys.sort_by(f32::total_cmp); ys.dedup();
        for x in xs.windows(2) {
            for y in ys.windows(2) {
                let point = egui::pos2((x[0] + x[1]) * 0.5, (y[0] + y[1]) * 0.5);
                let expected = claims.iter().filter(|(rect, _)| rect.contains(point))
                    .map(|(_, alpha)| *alpha).max().unwrap_or(0);
                let actual = m40u_alpha_at(shapes, point);
                assert_eq!(actual, if expected == 0 { vec![] } else { vec![expected] }, "point {point:?}");
            }
        }
    }

    fn m40u_snapshot(p: &Painter) -> Vec<egui::epaint::ClippedShape> {
        p.ctx().graphics(|g| g.get(p.layer_id()).map_or_else(Vec::new,
            |list| list.all_entries().cloned().collect()))
    }



    // Drive actual paint receipts into the software counterpart, not just
    // separately asserted marker geometry and kernel examples.
    #[test]
    fn m54d_root_switch_feeds_current_clipped_blur_without_double_dim() {
        use egui::{RawInput, Shape, ViewportId, pos2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = |x, y, r, b| Rect::from_min_max(pos2(x, y), pos2(r, b));
        let first_footer = rect(0.0, 31.25, 64.0, 48.0);
        let mut previous = Vec::new();
        for (phase, (root, body, clip, panel_left, request, footer, scale, dpr)) in [
            (rect(0.0, 0.0, 64.0, 48.0), rect(0.0, 3.0, 64.0, 31.25),
                rect(3.25, 5.5, 58.5, 45.0), 43.0, Some(rect(1.5, 2.0, 51.0, 39.5)),
                first_footer, 1.0_f32, 1.25_f32),
            (rect(0.0, 0.0, 64.0, 48.0), rect(0.0, 3.0, 64.0, 31.25),
                rect(3.25, 5.5, 58.5, 45.0), 39.0, None,
                first_footer, 1.25, 1.25),
            (rect(0.0, 0.0, 80.0, 56.0), rect(0.0, 4.0, 80.0, 42.5),
                rect(7.25, 6.5, 74.0, 52.0), 55.0, Some(rect(26.5, 3.5, 81.0, 47.0)),
                first_footer, 1.5, 1.5),
        ].into_iter().enumerate() {
            let exposed = rect(body.left(), body.top(), panel_left, body.bottom()).intersect(clip);
            let dialog = request.map(|r| r.intersect(clip));
            let mut raw = RawInput { screen_rect: Some(root), ..Default::default() };
            raw.viewports.get_mut(&ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpr);
            let mut out = ctx.run_ui(raw, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                if let Some(request) = request {
                    paint_dialog_backdrop(&p, request, scale, 1.0, |blur| Some(Arc::new(blur)));
                }
                paint_launcher_qam_backdrop_with_footer(
                    &p, body, panel_left, footer, scale, 1.0, |_, blur| Some(Arc::new(blur)),
                );
            });
            textures.finish(&mut out);
            assert_eq!(out.pixels_per_point, dpr);
            let mut claims = vec![(exposed, 179)];
            if let Some(dialog) = dialog { claims.push((dialog, 217)); }
            if phase != 2 { claims.push((footer.intersect(clip), 179)); }
            m40u_check_max(&out.shapes, root, &claims);

            let parts = veil_evidence::parts(&ctx, &out, |_, _, _| true);
            let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(index, s)| {
                if let Shape::Callback(mark) = &s.shape {
                    Some((index, s.clip_rect, mark, *mark.callback.downcast_ref::<BackdropBlur>().unwrap()))
                } else { None }
            }).collect();
            let expected = if let Some(dialog) = dialog {
                vec![(dialog, 3.0 * scale)]
            } else {
                vec![(exposed, 8.0 * scale), (footer.intersect(clip), 8.0 * scale)]
            };
            assert_eq!(markers.len(), expected.len(), "phase {phase}: callback count");
            for ((index, clip, marker, blur), (rect, sigma)) in markers.iter().zip(&expected) {
                assert_eq!((*clip, marker.rect, blur.sigma_points()), (*rect, *rect, *sigma));
                assert!(parts.iter().all(|(ink, _, _, _)| *index < *ink),
                    "phase {phase}: root must be sampled before its veil");
                let kernel = blur.kernel(dpr).unwrap();
                assert!(kernel.preserve_destination_alpha);
                assert_eq!(kernel.radius, (3.0 * sigma * dpr).ceil() as usize);
            }

            let to_pixels = |r: Rect| rect(r.left() * dpr, r.top() * dpr, r.right() * dpr, r.bottom() * dpr);
            let w = (root.width() * dpr) as usize;
            let h = (root.height() * dpr) as usize;
            // Each frame's root has a distinct phase-dependent channel;
            // the alternating bands cross the body/footer Gaussian halo.
            let source: Vec<u8> = (0..w*h).flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let edge = ((body.bottom() * dpr).round() as usize).saturating_sub(2);
                let red = if (y < edge) ^ (x / 13 % 2 == 0) { 240 } else { 20 };
                [red, 43 + (phase as u8) * 61, 80, 31 + ((x + 7*y) % 173) as u8]
            }).collect();
            let rects: Vec<_> = markers.iter().map(|(_, _, marker, _)| to_pixels(marker.rect)).collect();
            let k = markers[0].3.kernel(dpr).unwrap();
            let mut rendered = source.clone();
            let mut expected_pixels = source.clone();
            let mut first = source.clone();
            assert!(blur_rgba8(&mut first, w, h, rects[0], &k));
            assert_ne!(first, source);
            if rects.len() == 2 {
                assert!(blur_rgba8_pair(&mut rendered, w, h, rects[0], rects[1], &k));
                let mut second = source.clone();
                assert!(blur_rgba8(&mut second, w, h, rects[1], &k));
                let mut serial = first.clone();
                assert!(blur_rgba8(&mut serial, w, h, rects[1], &k));
                assert!(serial != rendered, "footer must not read the already-filtered body");
                for (i, dest) in expected_pixels.chunks_exact_mut(4).enumerate() {
                    let pixel = pos2((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
                    let in_rect = |r: Rect| {
                        pixel.x > r.left().round() && pixel.x < r.right().round()
                            && pixel.y > r.top().round() && pixel.y < r.bottom().round()
                    };
                    let read = if in_rect(rects[0]) { &first }
                        else if in_rect(rects[1]) { &second } else { &source };
                    dest.copy_from_slice(&read[i*4..i*4+4]);
                }
            } else {
                assert!(blur_rgba8(&mut rendered, w, h, rects[0], &k));
                expected_pixels = first;
                // Check pixels not authorized by the output clip against the root,
                // rather than comparing only two calls with the same rectangle.
                for (i, pixel) in rendered.chunks_exact(4).enumerate() {
                    let (x, y) = ((i % w) as f32, (i / w) as f32);
                    let r = to_pixels(expected[0].0);
                    if x < r.left().round() || x >= r.right().round()
                        || y < r.top().round() || y >= r.bottom().round()
                    {
                        assert_eq!(pixel, &source[i*4..i*4+4]);
                    }
                }
            }
            assert!(rendered == expected_pixels, "phase {phase}: wrong root pixel or scissor");
            assert!(rendered.chunks_exact(4).zip(source.chunks_exact(4))
                .all(|(a, b)| a[3] == b[3] && a[1] == b[1]));
            assert_ne!(rendered, previous);
            previous = rendered;
        }
    }

    #[test]
    fn m46u_nested_switch_drops_old_veil_with_offset_clip_and_real_dpr() {
        use egui::{RawInput, Shape, ViewportId, pos2};
        let rect = |x0, y0, x1, y1| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
        let root = rect(11.25, 19.5, 444.75, 291.5);
        let cropped = rect(28.75, 40.25, 418.5, 263.75);
        let parent = rect(15.75, 53.75, 348.25, 232.5);
        let nested = rect(201.75, 97.25, 427.5, 275.5);
        let body = rect(root.left(), 54.5, root.right(), 221.25);
        let footer = rect(root.left(), body.bottom(), root.right(), root.bottom());
        let panel_left = 319.25;
        let exposed = rect(body.left(), body.top(), panel_left, body.bottom());
        let initial = parent.intersect(cropped);
        let replacement = nested.intersect(cropped);
        let qam = exposed.intersect(cropped);
        let qam_footer = footer.intersect(cropped);
        let d01 = 217;
        let glass = 179;
        for dpr in [1.25_f32, 1.5, 2.0] {
            for has_glow in [false, true] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let raw = || {
                    let mut raw = RawInput {
                        screen_rect: Some(root),
                        ..Default::default()
                    };
                    raw.viewports
                        .get_mut(&ViewportId::ROOT)
                        .unwrap()
                        .native_pixels_per_point = Some(dpr);
                    raw
                };
                let make = |blur: BackdropBlur| -> Option<Arc<DrawCallback>> {
                    has_glow.then(|| Arc::new(blur) as Arc<DrawCallback>)
                };
                let check_markers = |shapes: &[egui::epaint::ClippedShape],
                                     expected: &[(Rect, f32)]| {
                    let markers: Vec<_> = shapes
                        .iter()
                        .enumerate()
                        .filter_map(|(i, s)| {
                            if let Shape::Callback(marker) = &s.shape {
                                Some((i, s.clip_rect, marker))
                            } else {
                                None
                            }
                        })
                        .collect();
                    assert_eq!(markers.len(), if has_glow { expected.len() } else { 0 });
                    for ((i, clip, marker), (bounds, sigma)) in markers.into_iter().zip(expected) {
                        let blur = marker.callback.downcast_ref::<BackdropBlur>().unwrap();
                        assert_eq!(
                            (marker.rect, clip, blur.sigma_points()),
                            (*bounds, *bounds, *sigma)
                        );
                        assert!(blur.preserve_destination_alpha);
                        assert_eq!(
                            blur.kernel(dpr).unwrap().radius,
                            (3.0 * sigma * dpr).ceil() as usize
                        );
                        assert!(m40u_alpha_at(&shapes[..i], bounds.center()).is_empty());
                    }
                };
                let mut retired_ticket = None;
                let mut old_shapes = Vec::new();
                let mut switched = ctx.run_ui(raw(), |ui| {
                    let p = ui.painter().with_clip_rect(cropped);
                    let slots = [p.add(Shape::Noop), p.add(Shape::Noop)];
                    paint_dialog_backdrop_at(&p, parent, 1.25, 1.0, Some(slots), make);
                    old_shapes = m40u_snapshot(&p);
                    retired_ticket = owned_d01_slot_ticket(&p, slots);
                    let retired = retired_ticket.as_ref().unwrap();
                    // A parent is cancelled during a same-pass nested-dialog switch.
                    assert!(retire_owned_d01_slots(&p, slots, retired));
                    paint_dialog_backdrop_at(&p, nested, 1.25, 1.0, Some(slots), make);
                    assert!(!retire_owned_d01_slots(&p, slots, retired));
                    paint_launcher_qam_backdrop_with_footer(
                        &p,
                        body,
                        panel_left,
                        footer,
                        1.25,
                        1.0,
                        |_, blur| make(blur),
                    );
                });
                textures.finish(&mut switched);
                assert_eq!(switched.pixels_per_point, dpr);
                m40u_check_max(&old_shapes, root, &[(initial, d01)]);
                check_markers(&old_shapes, &[(initial, 3.75)]);
                m40u_check_max(
                    &switched.shapes,
                    root,
                    &[(replacement, d01), (qam, glass), (qam_footer, glass)],
                );
                check_markers(&switched.shapes, &[(replacement, 3.75)]);

                // The next egui frame closes the dialog. Its old coverage must not
                // suppress the new glass or leave a dim in the former dialog-only strip.
                let mut returned = ctx.run_ui(raw(), |ui| {
                    let p = ui.painter().with_clip_rect(cropped);
                    let slots = [p.add(Shape::Noop), p.add(Shape::Noop)];
                    assert!(!retire_owned_d01_slots(
                        &p,
                        slots,
                        retired_ticket.as_ref().unwrap()
                    ));
                    paint_launcher_qam_backdrop_with_footer(
                        &p,
                        body,
                        panel_left,
                        footer,
                        1.25,
                        1.0,
                        |_, blur| make(blur),
                    );
                });
                textures.finish(&mut returned);
                assert_eq!(returned.pixels_per_point, dpr);
                m40u_check_max(&returned.shapes, root, &[(qam, glass), (qam_footer, glass)]);
                check_markers(&returned.shapes, &[(qam, 10.0), (qam_footer, 10.0)]);

                // A stale footer from the prior layout must not be reused on
                // resize. The next valid footer must reclaim its new aperture.
                let resized_body = rect(root.left(), body.top(), root.right(), 234.5);
                let resized_footer = rect(
                    root.left(),
                    resized_body.bottom(),
                    root.right(),
                    root.bottom(),
                );
                let resized_qam = rect(body.left(), body.top(), panel_left, resized_body.bottom())
                    .intersect(cropped);
                let mut stale = ctx.run_ui(raw(), |ui| {
                    let p = ui.painter().with_clip_rect(cropped);
                    paint_launcher_qam_backdrop_with_footer(
                        &p,
                        resized_body,
                        panel_left,
                        footer,
                        1.25,
                        1.0,
                        |_, blur| make(blur),
                    );
                });
                textures.finish(&mut stale);
                m40u_check_max(&stale.shapes, root, &[(resized_qam, glass)]);
                check_markers(&stale.shapes, &[(resized_qam, 10.0)]);
                let mut restored = ctx.run_ui(raw(), |ui| {
                    let p = ui.painter().with_clip_rect(cropped);
                    paint_launcher_qam_backdrop_with_footer(
                        &p,
                        resized_body,
                        panel_left,
                        resized_footer,
                        1.25,
                        1.0,
                        |_, blur| make(blur),
                    );
                });
                textures.finish(&mut restored);
                let restored_footer = resized_footer.intersect(cropped);
                m40u_check_max(
                    &restored.shapes,
                    root,
                    &[(resized_qam, glass), (restored_footer, glass)],
                );
                check_markers(
                    &restored.shapes,
                    &[(resized_qam, 10.0), (restored_footer, 10.0)],
                );
            }
        }
    }

    #[test]
    fn w53_d01_qam_bidirectional_per_pixel_coverage() {
        use egui::{RawInput, Shape, pos2};
        let root = Rect::from_min_max(pos2(0., 0.), pos2(480., 270.));
        let body = Rect::from_min_max(pos2(0., 20.), pos2(480., 240.));
        let exposed = Rect::from_min_max(body.min, pos2(340., body.bottom()));
        let partial = Rect::from_min_max(pos2(80., 40.), pos2(380., 220.));
        // The 24 original failures are the body + equal-extent subset.
        // Additional exclusive strips, independent extents, and inherited fades.
        for dialog in [body, partial] {
            for scale in [1.0, 1.42, 1.5] {
                for (d_ext, q_ext) in [(1.0, 1.0), (0.35, 0.35), (0.35, 1.0), (1.0, 0.35)] {
                    for has_glow in [false, true] {
                        for dialog_first in [false, true] {
                            for parent_opacity in [1.0, 0.5] {
                                let ctx = egui::Context::default();
                                let mut textures = FrameTextures::default();
                                let make = |blur: BackdropBlur| -> Option<Arc<DrawCallback>> {
                                    has_glow.then(|| Arc::new(blur) as Arc<DrawCallback>)
                                };
                                let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                                    let mut p = ui.painter().with_clip_rect(root);
                                    p.set_opacity(parent_opacity);
                                    let d = || paint_dialog_backdrop(&p, dialog, scale, d_ext, make);
                                    let q = || paint_launcher_qam_backdrop(&p, body, 340., scale, q_ext, make);
                                    if dialog_first { d(); q(); } else { q(); d(); }
                                });
                                textures.finish(&mut out);
                                let d_alpha = effective_veil_alpha(veil_alpha(D01_DIM, d_ext), parent_opacity);
                                let q_alpha = effective_veil_alpha(veil_alpha(QAM_BACKDROP_DIM, q_ext), parent_opacity);
                                m40u_check_max(&out.shapes, root, &[(dialog, d_alpha), (exposed, q_alpha)]);
                                let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, shape)| match &shape.shape {
                                    Shape::Callback(cb) => Some((i, cb, shape.clip_rect)),
                                    _ => None,
                                }).collect();
                                assert_eq!(markers.len(), usize::from(has_glow && parent_opacity >= 0.999));
                                if let Some((index, marker, clip)) = markers.first() {
                                    let first_rect = if dialog_first { dialog } else { exposed };
                                    let token = marker.callback.downcast_ref::<BackdropBlur>().expect("actual shared callback token");
                                    let sigma = if dialog_first { D01_BLUR_CSS_PX * scale * d_ext }
                                        else { BACKGROUND_GLASS_BLUR_CSS_PX * scale * q_ext };
                                    assert_eq!(marker.rect, first_rect);
                                    assert_eq!(*clip, first_rect);
                                    assert_eq!(token.sigma_points(), sigma);
                                    assert!(token.preserve_destination_alpha);
                                    assert!(out.shapes[..*index].iter().all(|s|
                                        m40u_alpha_at(std::slice::from_ref(s), first_rect.center()).is_empty()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn w53_reserved_d01_strips_replacement_and_retirement_keep_live_coverage() {
        use egui::{RawInput, Shape, pos2};
        let root = Rect::from_min_max(pos2(0., 0.), pos2(480., 270.));
        let body = Rect::from_min_max(pos2(0., 20.), pos2(480., 240.));
        let edge = Rect::from_min_max(pos2(0., 60.), pos2(300., 210.));
        let center = Rect::from_min_max(pos2(80., 60.), pos2(300., 210.));
        let shorter = Rect::from_min_max(root.min, pos2(root.right(), 120.));
        for scale in [1.0, 1.42, 1.5] {
            for has_glow in [false, true] {
                for prior in [body, edge, center] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let make = |blur: BackdropBlur| -> Option<Arc<DrawCallback>> {
                        has_glow.then(|| Arc::new(blur) as Arc<DrawCallback>)
                    };
                    let mut stages = Vec::new();
                    let mut receipts = Vec::new();
                    let mut last = None;
                    let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                        let p = ui.painter().with_clip_rect(root);
                        paint_dialog_backdrop(&p, prior, scale, 0.35, make);
                        let slots = [p.add(Shape::Noop), p.add(Shape::Noop)];
                        paint_dialog_backdrop_at(&p, root, scale, 1.0, Some(slots), make);
                        let a = owned_d01_slot_ticket(&p, slots);
                        receipts.push(a.is_some());
                        paint_dialog_backdrop_at(&p, root, scale, 1.0, Some([slots[1], slots[0]]), make);
                        receipts.push(a.as_ref().is_some_and(|ticket| owned_d01_slot_matches(&p, slots, ticket)));
                        stages.push(m40u_snapshot(&p));
                        // A same-pass exact slot replacement, not a new stack.
                        paint_dialog_backdrop_at(&p, shorter, scale, 1.0, Some(slots), make);
                        let b = owned_d01_slot_ticket(&p, slots);
                        receipts.push(a.as_ref().is_some_and(|ticket| !owned_d01_slot_matches(&p, slots, ticket)));
                        receipts.push(b.as_ref().is_some_and(|ticket| !owned_d01_slot_matches(&p, [slots[1], slots[0]], ticket)));
                        stages.push(m40u_snapshot(&p));
                        receipts.push(b.as_ref().is_some_and(|ticket| retire_owned_d01_slots(&p, slots, ticket)));
                        stages.push(m40u_snapshot(&p));
                        // Open again and replace only one part with an unrelated control.
                        paint_dialog_backdrop_at(&p, root, scale, 1.0, Some(slots), make);
                        let c = owned_d01_slot_ticket(&p, slots);
                        receipts.push(c.is_some());
                        p.set(slots[1], Shape::rect_filled(root.shrink(4.0), 0.0, Color32::GREEN));
                        receipts.push(c.as_ref().is_some_and(|ticket| !owned_d01_slot_matches(&p, slots, ticket)
                            && !retire_owned_d01_slots(&p, slots, ticket)));
                        // Process current live proof and retire only our surviving part.
                        let _ = has_live_glass_veil(&ctx, root);
                        stages.push(m40u_snapshot(&p));
                        last = c.map(|ticket| (slots, ticket));
                    });
                    textures.finish(&mut out);
                    assert!(receipts.iter().all(|v| *v), "prior {prior:?} scale {scale} glow={has_glow}: {receipts:?}");
                    assert_eq!(stages.len(), 4);
                    m40u_check_max(&stages[0], root, &[(prior, 76), (root, 217)]);
                    m40u_check_max(&stages[1], root, &[(prior, 76), (shorter, 217)]);
                    m40u_check_max(&stages[2], root, &[(prior, 76)]);
                    m40u_check_max(&stages[3], root, &[(prior, 76)]);
                    let markers = |shapes: &[egui::epaint::ClippedShape]| shapes.iter()
                        .filter(|s| matches!(&s.shape, Shape::Callback(_))).count();
                    for stage in &stages { assert_eq!(markers(stage), usize::from(has_glow)); }
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == Color32::GREEN)));
                    // The original 6 top/bottom cases must still expose real
                    // plain Rect entries, not merely a bounding box or Vec.
                    if prior == body {
                        let top = Rect::from_min_max(root.min, pos2(root.right(), body.top()));
                        let bottom = Rect::from_min_max(pos2(root.left(), body.bottom()), root.max);
                        for strip in [top, bottom] {
                            assert!(stages[0].iter().any(|s| matches!(&s.shape, Shape::Rect(r)
                                if r.rect == strip && r.fill == Color32::from_black_alpha(217))));
                        }
                    }
                    let mut stale = false;
                    let mut next = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                        let p = ui.painter().with_clip_rect(root);
                        stale = last.as_ref().is_some_and(|(slots, ticket)| !owned_d01_slot_matches(&p, *slots, ticket));
                        paint_dialog_backdrop(&p, root, scale, 1.0, make);
                    });
                    textures.finish(&mut next);
                    assert!(stale);
                    m40u_check_max(&next.shapes, root, &[(root, 217)]);
                    assert_eq!(markers(&next.shapes), usize::from(has_glow));
                }
            }
        }
    }


    #[test]
    fn w53_root_veil_scope_retires_sizing_pass_and_child_viewport() {
        use egui::{RawInput, Shape, ViewportId, pos2};
        let root = Rect::from_min_max(pos2(0., 0.), pos2(480., 270.));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut first = None;
        let mut pass_ok = false;
        let mut first_frame = 0;
        let mut second_frame = 1;
        let mut output = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            if let Some((slots, ticket, pass)) = &first {
                second_frame = ctx.cumulative_frame_nr();
                pass_ok = ctx.cumulative_pass_nr() != *pass
                    && !owned_d01_slot_matches(&p, *slots, ticket);
                // Retained pass starts from fresh ownership and must not
                // inherit the sizing pass's alpha or old slot receipt.
                paint_launcher_qam_backdrop(&p, root, root.right(), 1.0, 0.35, |_| None);
            } else {
                let slots = [p.add(Shape::Noop), p.add(Shape::Noop)];
                paint_dialog_backdrop_at(&p, root, 1.0, 1.0, Some(slots), |_| None);
                first_frame = ctx.cumulative_frame_nr();
                first = owned_d01_slot_ticket(&p, slots)
                    .map(|ticket| (slots, ticket, ctx.cumulative_pass_nr()));
                ctx.request_discard("synthetic first sizing pass");
            }
        });
        textures.finish(&mut output);
        assert!(pass_ok);
        assert_eq!(first_frame, second_frame);
        m40u_check_max(&output.shapes, root, &[(root, 62)]);

        let child = ViewportId::from_hash_of("m40u-other-viewport");
        let mut child_raw = RawInput { viewport_id: child, screen_rect: Some(root), ..Default::default() };
        child_raw.viewports.entry(child).or_default();
        let mut child_view = ViewportId::ROOT;
        let mut old_rejected = false;
        let mut output = ctx.run_ui(child_raw, |ui| {
            let p = ui.painter().with_clip_rect(root);
            child_view = ctx.viewport_id();
            old_rejected = first.as_ref().is_some_and(|(slots, ticket, _)| !owned_d01_slot_matches(&p, *slots, ticket));
            paint_dialog_backdrop(&p, root, 1.0, 1.0, |_| None);
            paint_launcher_qam_backdrop(&p, root, root.right(), 1.0, 1.0, |_| None);
        });
        textures.finish(&mut output);
        assert_eq!(child_view, child);
        assert!(old_rejected);
        // Cross-family composition is deliberately limited to the ROOT. The
        // prior independent child-viewport family policy is not expanded.
        assert_eq!(m40u_alpha_at(&output.shapes, root.center()), vec![217, 179]);
    }

    #[test]
    fn m27a_nested_root_dialog_uses_one_current_veil_and_marker_across_layers_and_resize() {
        use egui::{Id, LayerId, Order, RawInput, Shape, pos2};
        for has_glow in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            for root in [Rect::from_min_max(pos2(0.0, 0.0), pos2(120.0, 90.0)),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(160.0, 100.0))]
            {
                let make = |_: BackdropBlur| -> Option<Arc<DrawCallback>> {
                    has_glow.then(|| Arc::new(()) as Arc<DrawCallback>)
                };
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                    let first = ui.painter().with_clip_rect(root);
                    let second = ui.ctx().layer_painter(LayerId::new(Order::Foreground,
                        Id::new("m27a-child-dialog"))).with_clip_rect(root);
                    paint_dialog_backdrop(&first, root, 1.0, 1.0, make);
                    first.rect_filled(root.shrink(24.0), 0.0, Color32::GREEN);
                    // Only the shared backdrop is deduplicated, not the
                    // foreground card, pointer or focus control.
                    paint_dialog_backdrop(&second, root, 1.25, 1.0, make);
                    second.rect_filled(root.shrink(32.0), 0.0, Color32::BLUE);
                });
                textures.finish(&mut out);
                let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == root && r.fill == dim)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(m) if m.rect == root)).count(), usize::from(has_glow));
                for color in [Color32::GREEN, Color32::BLUE] {
                    assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == color)));
                }
            }
        }
    }

    #[test]
    fn m27a_nested_faded_parent_keeps_dim_only_without_resampling() {
        use egui::{RawInput, Shape, pos2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            let mut faded = p.clone();
            faded.set_opacity(0.5);
            paint_dialog_backdrop(&faded, root, 1.0, 1.0, |_| {
                panic!("a faded callback must not sample at full strength")
            });
            paint_dialog_backdrop(&p, root, 1.0, 1.0, |_| {
                panic!("a later modal must not sample a dimmed root")
            });
        });
        textures.finish(&mut out);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect == root && r.fill.r() == 0 && r.fill.g() == 0
                && r.fill.b() == 0 && r.fill.a() > 0)).count(), 1);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, Shape::Callback(_))));
    }

    #[test]
    fn m27a_retired_root_veil_replaces_its_own_marker_without_hiding_new_dialog() {
        use egui::{RawInput, Shape, pos2};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 60.0));
        let make = |_: BackdropBlur| -> Option<Arc<DrawCallback>> { Some(Arc::new(())) };
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            paint_dialog_backdrop(&p, root, 1.0, 1.0, make);
            let key = d01_veil_key(&ctx);
            let prior = ctx.data(|d| d.get_temp::<RootVeilList>(key)).unwrap().entries[0].clone();
            // Simulate a same-pass owner withdrawing just its own veil.
            p.set(prior.shapes.veil, Shape::Noop);
            paint_dialog_backdrop(&p, root, 1.0, 1.0, make);
        });
        textures.finish(&mut out);
        let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Rect(r) if r.rect == root && r.fill == dim)).count(), 1);
        assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
            Shape::Callback(m) if m.rect == root)).count(), 1);
    }

    #[test]
    fn m28j_nested_body_mixed_aperture_and_power_dialogs_never_double_darken_or_reblur() {
        use egui::{Id, LayerId, Order, RawInput, Shape, pos2};
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1353.5, 761.5));
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1353.5, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1353.5, 720.0));
        let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
        for has_glow in [false, true] {
            let ctx = egui::Context::default();
            let make = |blur: BackdropBlur| -> Option<Arc<DrawCallback>> {
                has_glow.then(|| Arc::new(blur) as Arc<DrawCallback>)
            };
            for scale in [1.0_f32, 1.42, 1.5] {
                // Case A: nested modals on body/drawer_screen (strictly smaller than content_rect).
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let first = ui.painter().with_clip_rect(view);
                    let second = ui.ctx().layer_painter(LayerId::new(Order::Foreground,
                        Id::new("m28j-nested-body"))).with_clip_rect(view);
                    paint_dialog_backdrop(&first, view, scale, 1.0, make);
                    paint_dialog_backdrop(&second, view, scale, 1.0, make);
                    paint_power_backdrop(&second, view, scale, 1.0, make);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == view && r.fill == dim)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(m) if m.rect == view)).count(), usize::from(has_glow));

                // Case B: full-screen modal followed by drawer_screen modal and Power modal.
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    paint_dialog_backdrop(&p, screen, scale, 1.0, make);
                    paint_dialog_backdrop(&p, drawer_screen, scale, 1.0, make);
                    paint_power_backdrop(&p, screen, scale, 1.0, make);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.fill == dim)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(_))).count(), usize::from(has_glow));

                // Case C: body-rect modal followed by full-screen modal, then a third full-screen modal.
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    paint_dialog_backdrop(&p, view, scale, 1.0, make);
                    paint_dialog_backdrop(&p, screen, scale, 1.0, make);
                    paint_dialog_backdrop(&p, screen, scale, 1.0, make);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let veils: Vec<Rect> = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Rect(r) if r.fill == dim => Some(r.rect),
                    _ => None,
                }).collect();
                assert_eq!(veils.len(), 3, "view + disjoint top/bottom strips only");
                for i in 0..veils.len() {
                    for j in i + 1..veils.len() {
                        assert!(!veils[i].intersect(veils[j]).is_positive(), "strips must never overlap");
                    }
                }
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(m) if m.rect == view)).count(), usize::from(has_glow));
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(_))).count(), usize::from(has_glow));

                // Case D: Power modal first, then Dialog modal on the same aperture.
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(screen);
                    paint_power_backdrop(&p, screen, scale, 1.0, make);
                    paint_dialog_backdrop(&p, screen, scale, 1.0, make);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Rect(r) if r.rect == screen && r.fill == dim)).count(), 1);
                assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape,
                    Shape::Callback(_))).count(), usize::from(has_glow));
            }
        }
    }

    #[test]
    fn m28j_animating_nested_modal_upgrades_single_veil_and_skips_zero_alpha_tail() {
        use egui::{RawInput, Shape, pos2};
        let root = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 180.0));
        let make = |blur: BackdropBlur| -> Option<Arc<DrawCallback>> { Some(Arc::new(blur)) };
        let ctx = egui::Context::default();

        // Tiny sub-1/255 animation tail must emit neither veil nor blur.
        let mut tail = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
            let p = ui.painter().with_clip_rect(root);
            paint_dialog_backdrop(&p, root, 1.42, 0.001, make);
            paint_power_backdrop(&p, root, 1.42, 0.001, make);
            paint_launcher_qam_backdrop(&p, root, 220.0, 1.42, 0.001, make);
        });
        crate::test_textures::finish_frame(&ctx, &mut tail);
        assert!(tail.shapes.is_empty());

        // Animating parent (0.35) + settled child (1.0): single veil raised to 217, one blur only.
        for (first_ext, second_ext) in [(0.35_f32, 1.0_f32), (1.0_f32, 0.35_f32)] {
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(root), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(root);
                paint_dialog_backdrop(&p, root, 1.42, first_ext, make);
                paint_dialog_backdrop(&p, root, 1.42, second_ext, make);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let veils: Vec<Color32> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Rect(r) if r.rect == root => Some(r.fill),
                _ => None,
            }).collect();
            assert_eq!(veils, vec![Color32::from_black_alpha(217)]);
            assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Callback(_))).count(), 1);
        }
    }

    #[test]
    fn m28j_background_glass_same_pass_switch_deduplicates_dim_and_blur() {
        use egui::{RawInput, Shape, pos2};
        let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(480.0, 270.0));
        let body = Rect::from_min_max(pos2(0.0, 20.0), pos2(480.0, 240.0));
        let footer = Rect::from_min_max(pos2(0.0, 240.0), full.max);
        let exposed = Rect::from_min_max(body.min, pos2(340.0, body.bottom()));
        let make = |_: Rect, blur: BackdropBlur| -> Option<Arc<DrawCallback>> { Some(Arc::new(blur)) };
        let ctx = egui::Context::default();
        for scale in [1.0_f32, 1.42, 1.5] {
            // Duplicate same-pass QAM backdrop across animation ramp: 1 veil/region upgraded to 179, 2 blurs total.
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(full);
                paint_launcher_qam_backdrop_with_footer(&p, body, 340.0, footer, scale, 0.45, make);
                paint_launcher_qam_backdrop_with_footer(&p, body, 340.0, footer, scale, 1.0, make);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let veils: Vec<(Rect, u8)> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill.r() == 0 && r.fill.g() == 0 && r.fill.b() == 0 => {
                    Some((r.rect, r.fill.a()))
                }
                _ => None,
            }).collect();
            assert_eq!(veils, vec![(exposed, 179), (footer, 179)]);
            assert_eq!(out.shapes.iter().filter(|s| matches!(&s.shape, Shape::Callback(_))).count(), 2);

            // Left menu footer dim followed by QAM backdrop in the same pass: footer never double-darkens or reblurs.
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(full);
                paint_background_glass_footer_dim(&p, footer, BACKGROUND_GLASS_DIM, 0.5);
                assert!(has_live_glass_veil(&ctx, footer));
                paint_launcher_qam_backdrop_with_footer(&p, body, 340.0, footer, scale, 1.0, make);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let footer_veils: Vec<u8> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Rect(r) if r.rect == footer => Some(r.fill.a()),
                _ => None,
            }).collect();
            assert_eq!(footer_veils, vec![179]);
            let callbacks: Vec<Rect> = out.shapes.iter().filter_map(|s| match &s.shape {
                Shape::Callback(m) => Some(m.rect),
                _ => None,
            }).collect();
            assert_eq!(callbacks, vec![exposed]);
        }
    }

    #[test]
    fn m28j_software_blur_matches_gpu_paired_taps_luminance_and_rejects_bad_kernel() {
        let (w, h) = (48usize, 32usize);
        let rect = Rect::from_min_max(egui::pos2(6.0, 4.0), egui::pos2(42.0, 28.0));
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let v = if x < 18 { 24u8 } else if x < 32 { 216u8 } else { ((x * 5 + y * 3) % 256) as u8 };
                let a = (60 + (x * 7 + y * 11) % 190) as u8;
                let off = (y * w + x) * 4;
                src[off..off + 4].copy_from_slice(&[v, v.saturating_sub(12), v.saturating_add(8), a]);
            }
        }
        let sample_lin = |buf: &[u8], x: f32, y: f32, ch: usize| -> f32 {
            let cx = x.clamp(0.0, (w - 1) as f32);
            let cy = y.clamp(0.0, (h - 1) as f32);
            let x0 = cx.floor() as usize;
            let y0 = cy.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let y1 = (y0 + 1).min(h - 1);
            let tx = cx - x0 as f32;
            let ty = cy - y0 as f32;
            let at = |ix: usize, iy: usize| f32::from(buf[(iy * w + ix) * 4 + ch]);
            let top = at(x0, y0) * (1.0 - tx) + at(x1, y0) * tx;
            let bot = at(x0, y1) * (1.0 - tx) + at(x1, y1) * tx;
            top * (1.0 - ty) + bot * ty
        };
        for kernel in [
            BlurKernel::new(3.0, 1.0).unwrap(),
            BlurKernel::new(3.0, 1.42).unwrap(),
            BlurKernel::launcher_qam(8.0, 1.0).unwrap(),
            BlurKernel::launcher_qam(8.0, 1.42).unwrap(),
        ] {
            let mut sw = src.clone();
            assert!(blur_rgba8(&mut sw, w, h, rect, &kernel));
            let (offs, pw, count) = kernel.pairs();
            let count = count as usize;
            let mut tmp = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    for ch in 0..4 {
                        let mut acc = sample_lin(&src, x as f32, y as f32, ch) * pw[0];
                        for k in 1..count {
                            acc += (sample_lin(&src, x as f32 + offs[k], y as f32, ch)
                                + sample_lin(&src, x as f32 - offs[k], y as f32, ch))
                                * pw[k];
                        }
                        tmp[(y * w + x) * 4 + ch] = acc.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            let mut gpu = src.clone();
            let channels = if kernel.preserve_destination_alpha { 3 } else { 4 };
            for y in 4..28 {
                for x in 6..42 {
                    for ch in 0..channels {
                        let mut acc = sample_lin(&tmp, x as f32, y as f32, ch) * pw[0];
                        for k in 1..count {
                            acc += (sample_lin(&tmp, x as f32, y as f32 + offs[k], ch)
                                + sample_lin(&tmp, x as f32, y as f32 - offs[k], ch))
                                * pw[k];
                        }
                        gpu[(y * w + x) * 4 + ch] = acc.round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            let max_diff = sw.iter().zip(&gpu).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
            assert!(max_diff <= 1, "GL bilinear vs software blur diverged by {max_diff}");
        }

        // Malformed or unnormalized kernels must be rejected without touching the buffer.
        let mut bad_buf = src.clone();
        let mut unnorm = BlurKernel::new(3.0, 1.0).unwrap();
        unnorm.weights[0] = 0.9;
        assert!(!blur_rgba8(&mut bad_buf, w, h, rect, &unnorm));
        assert_eq!(bad_buf, src);
        let mut oob = BlurKernel::new(3.0, 1.0).unwrap();
        oob.radius = oob.weights.len();
        assert!(!blur_rgba8(&mut bad_buf, w, h, rect, &oob));
        assert!(!blur_rgba8_pair(
            &mut bad_buf,
            w,
            h,
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(48.0, 16.0)),
            Rect::from_min_max(egui::pos2(0.0, 16.0), egui::pos2(48.0, 32.0)),
            &unnorm,
        ));
        assert_eq!(bad_buf, src);
    }

    #[test]
    fn w41_d01_dialog_alpha_policy_matches_its_kernel_without_changing_blur_or_dim() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(60.0, 40.0));
        let mut kernels = Vec::new();
        let dim = Color32::from_black_alpha((255.0 * D01_DIM).round() as u8);
        for dialog in [false, true] {
            let mut kernel = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(rect);
                let save = |blur: BackdropBlur| { kernel = blur.kernel(1.0); None };
                if dialog { paint_dialog_backdrop(&p, rect, 1.0, 1.0, save); }
                else { paint_power_backdrop(&p, rect, 1.0, 1.0, save); }
            });
            textures.finish(&mut out);
            assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape,
                egui::Shape::Rect(r) if r.rect == rect && r.fill == dim)).count(), 1);
            kernels.push(kernel.unwrap());
        }
        assert_eq!(kernels[0].radius, kernels[1].radius);
        assert_eq!(kernels[0].weights, kernels[1].weights);
        assert!(!kernels[0].preserve_destination_alpha && kernels[1].preserve_destination_alpha);
        let mut original = vec![0; 12 * 6 * 4];
        for (i, pixel) in original.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[70, 90, 110, if i % 12 < 6 { 0 } else { 255 }]);
        }
        let mut power = original.clone();
        let mut dialog = original.clone();
        let sample = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(12.0, 6.0));
        assert!(blur_rgba8(&mut power, 12, 6, sample, &kernels[0]));
        assert!(blur_rgba8(&mut dialog, 12, 6, sample, &kernels[1]));
        assert!(power.chunks_exact(4).zip(dialog.chunks_exact(4)).all(|(a,b)| a[..3] == b[..3]));
        assert!(dialog.chunks_exact(4).zip(original.chunks_exact(4)).all(|(a,b)| a[3] == b[3]));
        assert!(power.chunks_exact(4).zip(original.chunks_exact(4)).any(|(a,b)| a[3] != b[3]));

    }

    #[test]
    fn w41_faded_d01_does_not_emit_unattenuated_callback() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(60.0, 40.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let mut p = ui.painter().with_clip_rect(rect);
            p.set_opacity(0.5);
            paint_dialog_backdrop(&p, rect, 1.0, 1.0, |_| {
                panic!("callback cannot inherit painter opacity");
            });
        });
        textures.finish(&mut out);
        assert!(!out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Callback(_))));
        let dims: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect == rect && r.fill.r() == 0 && r.fill.g() == 0
                && r.fill.b() == 0 && r.fill.a() > 0 => Some(r.fill.a()),
            _ => None,
        }).collect();
        assert_eq!(dims.len(), 1);
        assert!(dims[0] < (255.0 * D01_DIM).round() as u8);
    }

    #[test]
    fn unavailable_transport_keeps_a_single_clipped_dim_without_fake_blur() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_max(egui::pos2(35.0, 25.0), egui::pos2(155.0, 135.0));
        let clip = Rect::from_min_max(egui::pos2(40.0, 40.0), egui::pos2(100.0, 100.0));
        for (extent, scale, expected, callback_attempted) in [
            (1.0, 1.0, Some(217), true),
            (1.0, f32::NAN, Some(217), false),
            (f32::NAN, 0.0, Some(217), false),
            (0.5, 1.0, Some(108), true),
            (0.0, 1.0, None, false),
        ] {
            let calls = std::cell::Cell::new(0);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_power_backdrop(&ui.painter().with_clip_rect(clip), bounds, scale, extent, |_| {
                    calls.set(calls.get() + 1);
                    None // no native framebuffer / inactive / experiment disabled
                });
            });
            textures.finish(&mut out);
            let dims = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.rect == clip => {
                    assert_eq!(shape.clip_rect, clip);
                    Some(rect.fill)
                }
                egui::Shape::Callback(_) => panic!("unsupported transport emitted a marker"),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(dims, expected.map(Color32::from_black_alpha).into_iter().collect::<Vec<_>>());
            assert_eq!(calls.get(), i32::from(callback_attempted));
        }
    }

    #[test]
    fn background_glass_qam_and_main_menu_share_high_dpi_kernel_and_single_dim() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 80.0));
        let exposed = Rect::from_min_max(bounds.min, egui::pos2(60.0, 80.0));
        for (supported, extent, alpha, sigma) in [
            (true, 1.0, 179, BACKGROUND_GLASS_BLUR_CSS_PX),
            (false, 1.0, 179, BACKGROUND_GLASS_BLUR_CSS_PX),
            (true, 0.5, 89, BACKGROUND_GLASS_BLUR_CSS_PX * 0.5),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_launcher_qam_backdrop(ui.painter(), bounds, 60.0, 1.0, extent, |blur| {
                    assert_eq!(blur.sigma_points, sigma);
                    assert!(blur.launcher_qam);
                    supported.then(|| Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                });
            });
            textures.finish(&mut out);
            let dims: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(r) if r.rect == exposed => Some(r.fill),
                _ => None,
            }).collect();
            assert_eq!(dims, vec![Color32::from_black_alpha(alpha)]);
            let markers: Vec<_> = out.shapes.iter().enumerate().filter_map(|(i, shape)| match &shape.shape {
                egui::Shape::Callback(m) => Some((i, m)),
                _ => None,
            }).collect();
            assert_eq!(markers.len(), usize::from(supported));
            if let Some((i, mark)) = markers.first() {
                assert_eq!(mark.rect, exposed);
                let dim = out.shapes.iter().position(|shape| matches!(&shape.shape,
                    egui::Shape::Rect(r) if r.rect == exposed)).unwrap();
                assert!(*i < dim);
                let blur = mark.callback.downcast_ref::<BackdropBlur>().unwrap();
                let kernel = blur.kernel(1.0).unwrap();
                let mut frame = vec![255u8; 100 * 80 * 4];
                for row in frame.chunks_exact_mut(100 * 4) {
                    for pixel in row[..30 * 4].chunks_exact_mut(4) {
                        pixel.copy_from_slice(&[0, 0, 0, 255]);
                    }
                }
                let original = frame.clone();
                assert!(blur_rgba8(&mut frame, 100, 80, mark.rect, &kernel));
                assert!(frame[(40 * 100 + 29) * 4] > 0);
                assert!(frame[(40 * 100 + 30) * 4] < 255);
                for (a, b) in frame.chunks_exact(100 * 4).zip(original.chunks_exact(100 * 4)) {
                    assert_eq!(&a[60 * 4..], &b[60 * 4..]);
                }
            }
        }

        // Left Main Menu shares the exact same BackgroundGlass helper at 8.0 CSS px on right exposed rect.
        let right_exposed = Rect::from_min_max(egui::pos2(30.0, 0.0), egui::pos2(100.0, 80.0));
        let mut menu_out = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_background_glass_blur(
                ui.painter(),
                right_exposed,
                BACKGROUND_GLASS_BLUR_CSS_PX,
                1.42,
                1.0,
                |blur| {
                    assert!((blur.sigma_points - 8.0 * 1.42).abs() < 1e-4);
                    assert!(blur.launcher_qam, "side drawers share MAX_RADIUS=96 high-DPI halo");
                    Some(Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                },
            );
        });
        textures.finish(&mut menu_out);
        assert_eq!(
            menu_out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == right_exposed)).count(),
            1
        );
    }

    #[test]
    fn qam_samples_exposed_launcher_before_foreground() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let bounds = Rect::from_min_max(egui::pos2(0.0, 10.0), egui::pos2(80.0, 50.0));
        let clip = bounds.shrink(2.0);
        let control = Rect::from_min_size(egui::pos2(60.0, 20.0), egui::vec2(9.0, 9.0));
        for (left, extent, supported, expected) in [
            (55.0, 1.0, true, Some(8.0)),
            (62.0, 0.5, true, Some(4.0)),
            (55.0, 1.0, false, None),
            (55.0, 0.0, true, None),
            (55.0, f32::NAN, true, None),
            (f32::NAN, 1.0, true, None),
            (0.0, 1.0, true, None),
        ] {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let p = ui.painter().with_clip_rect(clip);
                paint_launcher_qam_underlay(&p, bounds, left, 1.0, extent, |blur| {
                    supported.then(|| Arc::new(blur) as Arc<dyn Any + Send + Sync>)
                });
                p.rect_filled(control, 0.0, Color32::MAGENTA);
            });
            textures.finish(&mut out);
            let foreground = out.shapes.iter().position(|s| matches!(&s.shape,
                egui::Shape::Rect(r) if r.rect == control && r.fill == Color32::MAGENTA)).unwrap();
            let markers = out.shapes.iter().enumerate().filter_map(|(i, s)| match &s.shape {
                egui::Shape::Callback(mark) => Some((i, s.clip_rect, mark)),
                _ => None,
            }).collect::<Vec<_>>();
            assert_eq!(markers.len(), usize::from(expected.is_some()));
            if let Some(sigma) = expected {
                let (i, effective, marker) = markers[0];
                assert!(i < foreground);
                assert_eq!(marker.rect, effective);
                assert_eq!(effective.min, clip.min);
                assert_eq!(effective.max, egui::pos2(left, clip.bottom()));
                let blur = marker.callback.downcast_ref::<BackdropBlur>().unwrap();
                assert_eq!(blur.sigma_points, sigma);
                let k = blur.kernel(1.0).unwrap();
                let mut frame = vec![255; 80 * 50 * 4];
                for row in frame.chunks_exact_mut(80 * 4) { row[..25 * 4].fill(0); }
                let before = frame.clone();
                assert!(blur_rgba8(&mut frame, 80, 50, marker.rect, &k));
                assert!(frame[(25 * 80 + 24) * 4] > 0 && frame[(25 * 80 + 25) * 4] < 255);
                assert_eq!(&frame[..80 * 4 * 10], &before[..80 * 4 * 10]);
                assert_eq!(&frame[(25 * 80 + 60) * 4..(25 * 80 + 60) * 4 + 4],
                    &before[(25 * 80 + 60) * 4..(25 * 80 + 60) * 4 + 4]);
            }
        }
    }

    #[test]
    fn kernel_dpr_and_pair_weights() {
        let pad = BlurKernel::new(8.0, 1.5).unwrap().radius as i32 + 1;
        let rows = expand_scissor([31, 17, 134, 65], [250, 100], 1, pad);
        assert_eq!(rows, [30, 0, 136, 100]);
        assert_eq!(expand_scissor(rows, [250, 100], pad, 1), [0, 0, 203, 100]);
        for height in 1usize..=20 {
            for y0 in 0..height {
                for y1 in y0 + 1..=height {
                    for halo in [0usize, 1, 3, 9, MAX_RADIUS] {
                        let [left, top, width, span] = expand_scissor(
                            [4, y0 as i32, 7, (y1 - y0) as i32],
                            [17, height as i32], 0, halo.min(height) as i32,
                        );
                        assert_eq!((left, width), (4, 7));
                        assert_eq!(top as usize, y0.saturating_sub(halo));
                        assert_eq!((top + span) as usize, (y1 + halo).min(height));
                    }
                }
            }
        }
        for (sigma, ppp) in [(3.0, 1.0), (3.0, 1.42), (8.0, 1.42)] {
            let k = BlurKernel::new(sigma, ppp).unwrap();
            assert_eq!(k.radius, (3.0_f32 * sigma * ppp).ceil() as usize);
            let (offsets, pairs, n) = k.pairs();
            assert!((pairs[0] + 2.0 * pairs[1..n as usize].iter().sum::<f32>() - 1.0).abs() < 1e-5);
            for j in 1..n as usize {
                let i = 2 * j - 1;
                assert!((pairs[j] * (1.0 - (offsets[j] - i as f32)) - k.weights[i]).abs() < 1e-5);
            }
        }
        for x in [0.0, f32::NAN, f32::INFINITY, 100.0] {
            assert!(BlurKernel::new(x, 1.0).is_none());
        }
    }
    #[test]
    fn w39_adjacent_footer_must_sample_pre_glass_not_filtered_body() {
        let k = BlurKernel::launcher_qam(2.0, 1.0).unwrap();
        let body = Rect::from_min_max(egui::pos2(8.0, 0.0), egui::pos2(24.0, 16.0));
        let footer = Rect::from_min_max(egui::pos2(0.0, 16.0), egui::pos2(24.0, 24.0));
        assert!(!body.intersect(footer).is_positive());
        let mut raw = vec![0; 24 * 24 * 4];
        for (i, p) in raw.chunks_exact_mut(4).enumerate() {
            let v = if i / 24 < 16 { 255 } else { 0 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        // Original sequential root copy would read body's already convolved
        // lower rows for its second filter, despite disjoint output scissors.
        let mut serial = raw.clone();
        assert!(blur_rgba8(&mut serial, 24, 24, body, &k));
        let pre_footer = serial.clone();
        assert!(blur_rgba8(&mut serial, 24, 24, footer, &k));
        let mut fresh_footer = raw.clone();
        assert!(blur_rgba8(&mut fresh_footer, 24, 24, footer, &k));
        let seam = (16 * 24 + 18) * 4;
        assert_ne!(serial[seam], fresh_footer[seam], "second read of blurred halo changes RGB despite disjoint writes");
        assert_eq!(&serial[..16 * 24 * 4], &pre_footer[..16 * 24 * 4]);
        assert_eq!(&fresh_footer[..16 * 24 * 4], &raw[..16 * 24 * 4]);
    }

    #[test]
    fn w39_background_glass_software_matches_gl_destination_alpha() {
        let rect = Rect::from_min_max(egui::pos2(2.0, 1.0), egui::pos2(10.0, 5.0));
        let mut source = vec![0u8; 12 * 6 * 4];
        for (i, pixel) in source.chunks_exact_mut(4).enumerate() {
            let x = i % 12;
            let v = if x < 6 { 16 } else { 180 };
            pixel.copy_from_slice(&[v, v, v, (i * 37 % 255) as u8]);
        }
        let mut glass = source.clone();
        let mut generic = source.clone();
        let k = BlurKernel::launcher_qam(2.0, 1.0).unwrap();
        let old = BlurKernel::new(2.0, 1.0).unwrap();
        assert!(blur_rgba8(&mut glass, 12, 6, rect, &k));
        assert!(blur_rgba8(&mut generic, 12, 6, rect, &old));
        let mut alpha_changed = false;
        for ((actual, original), ordinary) in glass.chunks_exact(4).zip(source.chunks_exact(4)).zip(generic.chunks_exact(4)) {
            assert_eq!(actual[3], original[3]);
            assert_eq!(actual[..3], ordinary[..3]);
            alpha_changed |= ordinary[3] != original[3];
        }
        assert!(alpha_changed);
        assert_ne!(glass, source, "RGB blur still real");
    }

    #[test]
    fn w52_m26l_software_pair_uses_one_pre_glass_root_and_rejects_overlap() {
        let (w,h)=(16,12);
        let body=Rect::from_min_max(egui::pos2(3.,1.),egui::pos2(14.,6.));
        let footer=Rect::from_min_max(egui::pos2(0.,6.),egui::pos2(16.,12.));
        let mut source=vec![0u8;w*h*4];
        for (i,p) in source.chunks_exact_mut(4).enumerate(){
            let v=if i/w<6 {0}else{255};
            p.copy_from_slice(&[v,v,v,70+(i%140) as u8]);
        }
        let kernel=BlurKernel::launcher_qam(1.5,1.).unwrap();
        let mut first=source.clone();
        let mut second=source.clone();
        assert!(blur_rgba8(&mut first,w,h,body,&kernel));
        assert!(blur_rgba8(&mut second,w,h,footer,&kernel));
        let mut actual=source.clone();
        assert!(blur_rgba8_pair(&mut actual,w,h,body,footer,&kernel));
        for (i,p) in actual.chunks_exact(4).enumerate(){
            let (x,y)=(i%w,i/w);
            let expected=if y>=6 {&second}else if x>=3&&x<14&&y>=1 {&first}else{&source};
            assert_eq!(p,&expected[i*4..i*4+4]);
            assert_eq!(p[3],source[i*4+3]);
        }
        let mut sequential=first.clone();
        assert!(blur_rgba8(&mut sequential,w,h,footer,&kernel));
        assert_ne!(sequential,actual,"footer halo must not sample filtered body");
        let mut bad=source.clone();
        assert!(!blur_rgba8_pair(&mut bad,w,h,body,footer.with_min_y(5.),&kernel));
        assert_eq!(bad,source);
        assert!(!blur_rgba8_pair(&mut bad,w,h+1,body,footer,&kernel));
        assert_eq!(bad,source);
    }

    #[test]
    fn same_frame_edge_and_clip_no_stale_source() {
        let w = 31;
        let h = 9;
        let mut frame = [0u8; 31 * 9 * 4];
        for y in 0..h {
            for x in 0..w {
                let val = if x < 15 { 0 } else { 255 };
                frame[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[val, val, val, 255]);
            }
        }
        let before = frame;
        let k = BlurKernel::new(3.0, 1.0).unwrap();
        let clip = Rect::from_min_max(egui::pos2(8.0, 2.0), egui::pos2(23.0, 7.0));
        assert!(blur_rgba8(&mut frame, w, h, clip, &k));
        assert_eq!(&frame[..w * 4 * 2], &before[..w * 4 * 2]);
        assert!(frame[(4 * w + 14) * 4] > 0 && frame[(4 * w + 15) * 4] < 255);
        assert_eq!(frame[(4 * w + 15) * 4 + 3], 255);
        frame.fill(72);
        assert!(blur_rgba8(&mut frame, w, h, clip, &k));
        assert!(frame.iter().all(|&v| v == 72));
    }
}

#[test]
fn qam_high_dpi_retains_exact_sigma_within_bounded_halo() {
    let marker = BackdropBlur { sigma_points: BACKGROUND_GLASS_BLUR_CSS_PX, launcher_qam: true, preserve_destination_alpha: true };
    // Keep the prior six-CSS-pixel calibration's exact historical evidence;
    // it did not justify a bigger halo or a silently narrower current kernel.
    let historical = BackdropBlur { sigma_points: 6.0, ..marker };
    for (sample, dprs) in [(historical, &[2.0, 2.5, 3.0, 4.0, 5.0][..]),
        (marker, &[1.0, 1.42, 2.0, 2.5, 3.0, 4.0][..])] {
        for &ppp in dprs {
            let k = sample.kernel(ppp).unwrap();
            assert_eq!(k.radius, (3.0 * sample.sigma_points() * ppp).ceil() as usize);
            let sum = k.weights[0] + 2.0 * k.weights[1..=k.radius].iter().sum::<f32>();
            assert!((sum - 1.0).abs() < 2e-6);
            assert!((k.weights[1] / k.weights[0] - (-0.5 / (sample.sigma_points() * ppp).powi(2)).exp()).abs() < 2e-6);
        }
    }
    assert!(BlurKernel::new(8.0, 2.5).is_none());
    assert!(historical.kernel(5.34).is_none());
    assert!(marker.kernel(4.01).is_none() && marker.kernel(5.0).is_none());
    assert!(marker.kernel(5.34).is_none());
    assert!(marker.kernel(f32::NAN).is_none());
}

#[test]
fn qam_qa109_scale_reduces_softening_without_reverting_to_sharp() {
    // The settled QA109 callback logged sigma=11.775922 at ppp=1 for 8 CSS px.
    let scale = 11.775922 / 8.0;
    let old = BlurKernel::launcher_qam(8.0 * scale, 1.0).unwrap();
    let tuned = BlurKernel::launcher_qam(6.0 * scale, 1.0).unwrap();
    let current = BlurKernel::launcher_qam(BACKGROUND_GLASS_BLUR_CSS_PX * scale, 1.0).unwrap();
    assert_eq!((old.radius, tuned.radius), (36, 27));
    assert_eq!(current.radius, old.radius);
    assert_eq!(current.weights, old.weights);

    // This exercises the actual CPU painter kernel on the same input for both
    // radii. Production Glow uses the same taps; no sharp layer is reblended.
    const SIDE: usize = 96;
    let source: Vec<u8> = (0..SIDE * SIDE)
        .flat_map(|i| {
            let v = if (i % SIDE / 24 + i / SIDE / 24) % 2 == 0 { 32 } else { 224 };
            [v, v, v, 255]
        })
        .collect();
    let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(SIDE as f32));
    let gradient = |rgba: &[u8], step: usize| -> usize {
        (8..SIDE - 8)
            .flat_map(|y| (8..SIDE - 8).map(move |x| (y * SIDE + x) * 4))
            .map(|i| usize::from(rgba[i].abs_diff(rgba[i + step])))
            .sum()
    };
    let mut old_frame = source.clone();
    let mut tuned_frame = source.clone();
    let mut current_frame = source.clone();
    assert!(blur_rgba8(&mut old_frame, SIDE, SIDE, rect, &old));
    assert!(blur_rgba8(&mut tuned_frame, SIDE, SIDE, rect, &tuned));
    assert!(blur_rgba8(&mut current_frame, SIDE, SIDE, rect, &current));
    assert_eq!(current_frame, old_frame, "current common 8 CSS glass at the QA109 scale");
    for step in [4, SIDE * 4] {
        let old = gradient(&old_frame, step);
        let tuned = gradient(&tuned_frame, step);
        let sharp = gradient(&source, step);
        assert!(0 < old && old < tuned && tuned < sharp, "{old} < {tuned} < {sharp}");
    }
}

#[test]
fn qam_backdrop_helper_preserves_qa113_sigma_and_emits_blur_before_dim_veil() {
    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    let bounds = Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(1352.0, 720.0));
    let panel_left = 1004.0;
    let exposed = Rect::from_min_max(bounds.min, egui::pos2(panel_left, bounds.bottom()));
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter().with_clip_rect(bounds);
        paint_launcher_qam_backdrop(&p, bounds, panel_left, 1.0, 1.0, |blur| {
            // The historical QA113 marker used six; this actual production
            // callback must now carry the common official eight CSS token.
            assert_eq!(blur.sigma_points(), 8.0);
            assert_eq!(blur.sigma_points(), BACKGROUND_GLASS_BLUR_CSS_PX);
            assert!(blur.launcher_qam);
            Some(Arc::new(blur))
        });
    });
    textures.finish(&mut out);
    let cb_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Callback(c) if c.rect == exposed)).unwrap();
    let dim_idx = out.shapes.iter().position(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.rect == exposed && r.fill == Color32::from_black_alpha(179))).unwrap();
    assert!(cb_idx < dim_idx, "Gaussian blur must precede 0.70 dim veil");
}

#[test]
fn launcher_qam_footer_requires_the_uncropped_root_aperture() {
    let root = Rect::from_min_max(egui::pos2(9.0, 5.0), egui::pos2(209.0, 125.0));
    let body = Rect::from_min_max(egui::pos2(9.0, 14.0), egui::pos2(209.0, 110.0));
    let band = Rect::from_min_max(egui::pos2(9.0, 110.0), root.max);
    assert_eq!(launcher_qam_footer_band(body, root, root), band);
    assert!(!body.intersect(band).is_positive());
    assert_eq!(launcher_qam_footer_band(body, root, body), Rect::NOTHING);
    assert_eq!(launcher_qam_footer_band(body.shrink(1.0), root, root), Rect::NOTHING);
    assert_eq!(launcher_qam_footer_band(root, root, root), Rect::NOTHING);
}

#[test]
fn w94_b6_background_glass_footer_band_is_disjoint_and_never_double_darkens() {
    let full = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1920.0, 1080.0));
    let drawer = Rect::from_min_max(egui::pos2(0.0, 57.0), egui::pos2(1920.0, 1022.0));
    let band = background_glass_footer_band(drawer, full);
    assert_eq!(band, Rect::from_min_max(egui::pos2(0.0, 1022.0), egui::pos2(1920.0, 1080.0)));
    assert!(!band.intersect(drawer).is_positive(), "footer band must be disjoint from drawer_bounds");
    assert_eq!(background_glass_footer_band(full, full), Rect::NOTHING);
    assert_eq!(background_glass_footer_band(Rect::NOTHING, full), Rect::NOTHING);

    let ctx = egui::Context::default();
    let mut textures = crate::test_textures::FrameTextures::default();
    for (extent, expected) in [(0.0, None), (0.5, Some(89)), (1.0, Some(179)), (f32::NAN, None)] {
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
            paint_background_glass_footer_dim(ui.painter(), band, QAM_BACKDROP_DIM, extent);
        });
        textures.finish(&mut out);
        let fills: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.rect == band => Some(r.fill),
            _ => None,
        }).collect();
        assert_eq!(
            fills,
            expected.map(Color32::from_black_alpha).into_iter().collect::<Vec<_>>(),
            "extent={extent}"
        );
    }
}
