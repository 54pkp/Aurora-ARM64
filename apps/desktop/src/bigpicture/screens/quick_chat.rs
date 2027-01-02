//! Owner-local phrase chooser for the real friend and group composers.
//! Shares the existing picker Back/input owner; no command or input injection.
use super::{chat_emoticons::{VisibleTap, current_popup_activation, native_popup_release, popup_fully_visible}, *};
use crate::bigpicture::focus::Dir;
use crate::bigpicture::osk_prefs::quick_chat::QuickSet;

pub(super) fn button_id(target: ChatTarget) -> Id {
    Id::unique(("bp-chat-quick-entry", target))
}

pub(super) fn slot_id(target: ChatTarget, index: usize) -> Id {
    Id::unique(("bp-chat-quick-slot", target, index))
}

// Modal focus owner, not a widget, when the tray cannot insert or undo.
fn blocked_id(target: ChatTarget) -> Id {
    Id::unique(("bp-chat-quick-blocked", target))
}

pub(super) fn owns_focus(target: ChatTarget, current: Option<Id>) -> bool {
    current == Some(blocked_id(target)) || (0..=8).any(|i| current == Some(slot_id(target, i)))
}

/// Treat the Quick Chat and Emoticons buttons as one measured composer span.
pub(super) fn split_picker_width(pair: f32, quick: f32, emoji: f32, gap: f32) -> (f32, f32, f32) {
    if quick == 0.0 { return (0.0, pair, 0.0); }
    let gap = gap.min(pair / 4.0).max(0.0);
    let available = (pair - gap).max(0.0);
    let requested = available * quick / (quick + emoji).max(1.0);
    let min = paint::MIN_HIT_TARGET_PX;
    let quick = if available >= 2.0 * min { requested.clamp(min, available - min) } else { requested };
    (quick, available - quick, gap)
}

fn slot_layout(bounds: Rect, s: f32) -> Option<(Rect, Vec<Rect>, usize)> {
    if !bounds.is_positive() || !s.is_finite() || s <= 0.0 { return None; }
    let gap = 6.0 * s;
    let min = paint::MIN_HIT_TARGET_PX.max(30.0 * s);
    let header_h = (32.0 * s).max(paint::MIN_HIT_TARGET_PX);
    // Prefer two broad text columns. Compact/narrow viewports can use more
    // columns to keep all eight full hit targets in the visible tray.
    for cols in [2usize, 4, 1] {
        let rows = 8usize.div_ceil(cols);
        let width = (bounds.width() - gap * (cols - 1) as f32) / cols as f32;
        let row_h = ((bounds.height() - header_h - gap * rows as f32) / rows as f32)
            .min((48.0 * s).max(min));
        let min_width = (if cols == 4 { 70.0 } else { 90.0 } * s).max(min);
        if width < min_width || row_h < min { continue; }
        let height = header_h + rows as f32 * (row_h + gap);
        let top = (bounds.bottom() - height).max(bounds.top());
        let header = Rect::from_min_size(pos2(bounds.left(), top), vec2(bounds.width(), header_h));
        let slots = (0..8).map(|i| {
            let min = pos2(bounds.left() + (i % cols) as f32 * (width + gap),
                header.bottom() + gap + (i / cols) as f32 * (row_h + gap));
            Rect::from_min_size(min, vec2(width, row_h)).intersect(bounds)
        }).collect();
        return Some((header, slots, cols));
    }
    None
}

type SlotGeometry = (Rect, Vec<Rect>, usize);

fn fit_slot_layout(bounds: Rect, requested: f32) -> Option<(SlotGeometry, f32)> {
    if let Some(layout) = slot_layout(bounds, requested) {
        return Some((layout, requested));
    }
    if !requested.is_finite() || requested <= 1.0 {
        return None;
    }
    // Space above the composer changes as the keyboard and draft preview
    // reflow. Keep all eight phrases accessible where the normal-scale tray
    // fits. Reduce only this tray's paint scale, not the saved view scale or
    // the minimum physical hit target enforced by slot_layout.
    let mut scale = 1.0;
    let mut layout = slot_layout(bounds, scale)?;
    let mut upper = requested;
    for _ in 0..8 {
        let trial = scale + (upper - scale) * 0.5;
        if let Some(fit) = slot_layout(bounds, trial) {
            scale = trial;
            layout = fit;
        } else {
            upper = trial;
        }
    }
    Some((layout, scale))
}

fn phrase_rect(slot: Rect, scale: f32) -> Rect {
    Rect::from_min_max(
        pos2(slot.left() + 38.0 * scale, slot.top() + 2.0 * scale),
        pos2(slot.right() - 8.0 * scale, slot.bottom() - 2.0 * scale),
    )
}

fn phrase_galley(p: &egui::Painter, rect: Rect, phrase: &str, font: egui::FontId,
    color: egui::Color32) -> std::sync::Arc<egui::Galley>
{
    let mut job = egui::text::LayoutJob::simple(phrase.to_owned(), font.clone(), color, rect.width());
    job.wrap.max_rows = if rect.height() >= 2.55 * font.size { 2 } else { 1 };
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    p.layout_job(job)
}

fn paint_phrase(p: &egui::Painter, rect: Rect, phrase: &str, font: egui::FontId, color: egui::Color32) -> bool {
    if !rect.is_positive() { return false; }
    // Configured phrases are private text, even if they happen to equal a
    // public control label accepted by the generic QA paint recorder.
    let galley = phrase_galley(p, rect, phrase, font, color);
    let origin = pos2(rect.left(), rect.center().y - galley.size().y * 0.5) - galley.rect.min.to_vec2();
    let elided = galley.elided;
    p.with_clip_rect(rect).galley(origin, galley, color);
    elided
}

#[derive(Clone)]
struct PhrasePreview {
    owner: Id,
    scope: Id,
    frame: u64,
    rect: Rect,
    scale: f32,
    pixels_per_point: f32,
    pages: usize,
    page: usize,
    tap: VisibleTap,
}

impl PhrasePreview {
    fn follows(&self, earlier: &Self) -> bool {
        earlier.precedes(self.owner, self.scope, self.frame, self.rect, self.scale, self.pixels_per_point)
            && self.pages == earlier.pages
    }

    fn precedes(&self, owner: Id, scope: Id, frame: u64, rect: Rect, scale: f32, pixels_per_point: f32) -> bool {
        self.owner == owner && self.scope == scope && self.frame.checked_add(1) == Some(frame)
            && self.rect == rect && self.scale == scale && self.pixels_per_point == pixels_per_point
    }

    // Route preview input against the previously visible owner, before a
    // simultaneous pointer release can move focus to a different phrase.
    fn browse(&mut self, ui: &Ui, key: Id, lb: bool, rb: bool) -> bool {
        if self.pages <= 1 { return false; }
        let (prev_rect, text_rect, _, next_rect) = preview_apertures(self.rect);
        let compact = text_rect.width() < 70.0;
        let prev = key.with((self.owner, false));
        let next = key.with((self.owner, true));
        let targets = [(prev, prev_rect), (next, next_rect)];
        let compact_target = [(prev, self.rect)];
        let (released, _) = self.tap.cell_gesture(ui, if compact { &compact_target } else { &targets });
        let (page_up, page_down) = ui.input(|input| {
            let pressed = |key| input.raw.events.iter().any(|event| matches!(event,
                egui::Event::Key { key: k, pressed: true, repeat: false, modifiers, .. }
                    if *k == key && modifiers.is_none()));
            (pressed(egui::Key::PageUp), pressed(egui::Key::PageDown))
        });
        let previous = lb || page_up || released == Some(prev);
        let following = rb || page_down || released == Some(next);
        if !previous && !following { return false; }
        self.page = if compact && released == Some(prev) && self.page == 0 && !following {
            self.pages - 1
        } else {
            preview_page(self.page, self.pages, previous, following)
        };
        self.tap = VisibleTap::default();
        true
    }
}

fn preview_apertures(rect: Rect) -> (Rect, Rect, Rect, Rect) {
    let edge = paint::MIN_HIT_TARGET_PX;
    let prev = Rect::from_min_size(rect.min, vec2(edge, rect.height()));
    let next = Rect::from_min_size(pos2(rect.right() - edge, rect.top()), vec2(edge, rect.height()));
    let count = Rect::from_min_max(pos2(next.left() - edge, rect.top()), next.left_bottom());
    let text = Rect::from_min_max(prev.right_top(), count.left_bottom()).shrink2(vec2(4.0, 0.0));
    (prev, text, count, next)
}

fn preview_galley(p: &egui::Painter, text: &str, rect: Rect, s: f32,
    fg: egui::Color32) -> std::sync::Arc<egui::Galley>
{
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), w::font_semibold(15.0 * s),
        fg, rect.width());
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    p.layout_job(job)
}

fn paint_preview_row(p: &egui::Painter, rect: Rect, galley: std::sync::Arc<egui::Galley>,
    page: usize, fg: egui::Color32)
{
    let row = galley.rows[page].rect();
    let top = rect.center().y - row.height() * 0.5;
    let origin = pos2(rect.left() - row.left(), top - row.top());
    let aperture = Rect::from_min_max(pos2(rect.left(), top),
        pos2(rect.right(), top + row.height())).intersect(rect);
    // As with the ordinary phrase paint, metadata/QA/reader never sees it.
    p.with_clip_rect(aperture).galley(origin, galley, fg);
}

fn preview_page(page: usize, pages: usize, previous: bool, next: bool) -> usize {
    match (previous, next) {
        (true, false) => page.saturating_sub(1),
        (false, true) => page.saturating_add(1).min(pages.saturating_sub(1)),
        _ => page,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_phrase_preview(p: &egui::Painter, old: Option<&PhrasePreview>, scope: Id, frame: u64,
    owner: Id, rect: Rect, s: f32, pixels_per_point: f32, label: &str) -> Option<(PhrasePreview, bool)>
{
    let (prev_rect, mut text_rect, count_rect, next_rect) = preview_apertures(rect);
    let compact = text_rect.width() < 70.0;
    if compact {
        text_rect = Rect::from_min_max(rect.min + vec2(4.0, 0.0),
            rect.right_bottom() - vec2(24.0, 0.0));
    }
    if !text_rect.is_positive() { return None; }
    use super::super::steam_skin::SpPalette;
    let fg = SpPalette::HIGH_EMPHASIS;
    let galley = preview_galley(p, label, text_rect, s, fg);
    let pages = galley.rows.len();
    if pages == 0 || galley.elided || galley.rows.iter().any(|row|
        row.rect().height() > text_rect.height() || row.rect().width() > text_rect.width() + 1.0)
    {
        return None;
    }
    let mut state = PhrasePreview {
        owner, scope, frame, rect, scale: s, pixels_per_point, pages, page: pages - 1,
        tap: VisibleTap::default(),
    };
    // Default to the distinguishing tail on every newly focused phrase.
    // Read earlier/later rows with LB/RB, Page Up/Down or the arrow targets.
    let prior = old.filter(|old| state.follows(old));
    if let Some(old) = prior {
        state.page = old.page;
        state.tap = old.tap;
    }
    let arrow = |rect: Rect, glyph: &str, enabled| {
        paint::line(p, rect.center(), Align2::CENTER_CENTER, glyph, w::font_semibold(19.0 * s),
            if enabled { fg } else { fg.gamma_multiply(0.48) }, rect.width());
    };
    p.rect_filled(rect, paint::radius(2.0 * s), SpPalette::GREYNEUTRAL_7);
    if compact {
        let compact_arrow = Rect::from_min_max(text_rect.right_top(), rect.right_bottom());
        arrow(compact_arrow, "‹", pages > 1);
    } else {
        arrow(prev_rect, "‹", state.page > 0);
        arrow(next_rect, "›", state.page + 1 < pages);
        paint::line(p, count_rect.center(), Align2::CENTER_CENTER, &format!("{}/{}", state.page + 1, pages),
            w::font(11.0 * s), fg, count_rect.width());
    }
    paint_preview_row(p, text_rect, galley, state.page, fg);
    Some((state, prior.is_some()))
}

#[derive(Clone)]
struct PaintedSlots {
    scope: Id,
    frame: u64,
    painted: Vec<(Id, Rect, bool)>,
    focus: Option<Id>,
    tap: VisibleTap,
}

impl PaintedSlots {
    fn adjacent(&self, scope: Id, frame: u64) -> bool {
        self.scope == scope && self.frame.checked_add(1) == Some(frame)
    }

    fn continues(&self, scope: Id, frame: u64, painted: &[(Id, Rect, bool)]) -> bool {
        self.adjacent(scope, frame) && self.painted.as_slice() == painted
    }
}

fn slot_neighbor(index: usize, cols: usize, dir: Dir, undo_visible: bool) -> usize {
    if index == 8 {
        // The optional Undo header is right-aligned above the last column.
        return if dir == Dir::Down { cols - 1 } else { index };
    }
    match dir {
        Dir::Left if index % cols > 0 => index - 1,
        Dir::Right if index % cols + 1 < cols => index + 1,
        Dir::Up if index >= cols => index - cols,
        Dir::Up if undo_visible => 8,
        Dir::Down if index + cols < 8 => index + cols,
        _ => index,
    }
}

fn tray_slot_focus(
    target: ChatTarget, painted: &[(Id, Rect, bool)], current: Option<Id>,
    previous: Option<Id>, direction: Option<(Id, Dir)>, cols: usize, same_layout: bool,
) -> Option<Id> {
    let availability = |id| painted.iter().find(|(key, _, _)| *key == id)
        .map(|(_, _, enabled)| *enabled);
    let enabled = |id| availability(id) == Some(true);
    // A reflow reveals the same slot, not a neighbour calculated from the
    // new columns using an edge that started under the old layout.
    if !same_layout && let Some(old) = previous.filter(|&id| enabled(id)) {
        return Some(old);
    }
    if let Some((from, dir)) = direction
        && let Some(index) = (0..=8).find(|&i| slot_id(target, i) == from)
        && enabled(from)
    {
        let mut cursor = index;
        let undo = enabled(slot_id(target, 8));
        loop {
            let next = slot_neighbor(cursor, cols, dir, undo);
            if next == cursor { break; }
            let id = slot_id(target, next);
            match availability(id) {
                Some(true) => return Some(id),
                Some(false) => cursor = next,
                // Keep the old boundary for a truly clipped/missing row.
                None => return Some(from),
            }
        }
        if index < 8 {
            // Sparse grids can have no fitting cell on the same axis. Keep
            // D-pad reachability within the requested half-plane without
            // compacting/reassigning any numbered phrase.
            let row = (index / cols) as isize;
            let col = (index % cols) as isize;
            let nearest = (0..8).filter(|&candidate| enabled(slot_id(target, candidate)))
                .filter_map(|candidate| {
                    let dr = (candidate / cols) as isize - row;
                    let dc = (candidate % cols) as isize - col;
                    let (forward, across) = match dir {
                        Dir::Left => (-dc, dr),
                        Dir::Right => (dc, dr),
                        Dir::Up => (-dr, dc),
                        Dir::Down => (dr, dc),
                    };
                    (forward > 0).then_some((forward, across.abs(), candidate))
                }).min();
            if let Some((_, _, candidate)) = nearest {
                return Some(slot_id(target, candidate));
            }
        }
        if index == 8 && dir == Dir::Down {
            // Undo spans the header. The right column need not contain a
            // fitting phrase; don't trap focus there if another column does.
            return painted.iter().find(|(id, _, fit)| *fit && *id != from)
                .map(|(id, _, _)| *id).or(Some(from));
        }
        return Some(from);
    }
    current.filter(|&id| enabled(id)).or_else(|| previous.filter(|&id| enabled(id)))
        .or_else(|| painted.iter().find(|(_, _, fit)| *fit).map(|(id, _, _)| *id))
}

// The physical composer routes native IME before this tray paints. A late
// terminal may still be present in raw input after the tray took ownership
// (and cleared its saved preedit flag). Never treat that same batch, or an
// auto-repeating confirm, as a new phrase edit. Windows' generic keyboard
// mapping can also supply a Press::A for repeat; native pad/touch remains
// available on a fresh, unambiguous batch.
fn tray_input_quarantined(ui: &Ui) -> bool {
    ui.input(|input| input.raw.events.iter().any(|event| matches!(event,
        egui::Event::Ime(_) | egui::Event::Key {
            key: egui::Key::Enter | egui::Key::Space, pressed: true, repeat: true, ..
        })))
}

fn tray_pick_ready(stable: bool, browsing: bool, quarantined: bool) -> bool {
    stable && !browsing && !quarantined
}

fn picked_slot(current: Option<Id>, id: Id, activated: bool, stable: bool) -> bool {
    stable && activated && current == Some(id)
}

// A clipped phrase cannot be picked at its first paint or at the first
// paint of a different slot, even when that slot has identical text.
fn preview_allows_pick(long: bool, preview: Option<&(PhrasePreview, bool)>) -> bool {
    !long || preview.is_some_and(|(_, same_preview)| *same_preview)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    bp: &mut BigPicture, ui: &mut Ui, f: &Frame, target: ChatTarget, set: &QuickSet,
    left: f32, right: f32, bottom: f32, top: f32,
) -> Option<f32> {
    let ctx = ui.ctx().clone();
    let frame = ctx.cumulative_frame_nr();
    let first = ctx.current_pass_index() == 0 && !ctx.will_discard();
    let active = ui.is_enabled() && ui.opacity() >= 0.99 && !f.app.demo && !f.app.exiting
        && bp.chat_visible(target, &ctx) && super::super::handoff::focused(&ctx)
        && !bp.chat_keys && !bp.osk.composing() && !BigPicture::chat_back_frame(&ctx)
        && bp.drafts.quick_chat_owner(&f.app.state, target);
    let key = Id::unique(("bp-chat-quick-controls", bp.in_game(), ctx.viewport_id()));
    let preview_key = key.with("private-phrase-preview");
    let forget = || ctx.data_mut(|d| {
        d.remove::<PaintedSlots>(key);
        d.remove::<PhrasePreview>(preview_key);
    });
    if !active || (first && !bp.drafts.observe_quick_chat(&ctx, &f.app.state, target, set)) {
        if first { forget(); }
        return None;
    }
    let bounds = Rect::from_min_max(pos2(left, top), pos2(right, bottom))
        .intersect(ui.clip_rect()).intersect(f.view);
    let Some(((header, slots, cols), s)) = fit_slot_layout(bounds, f.s) else {
        if first { forget(); }
        return None;
    };
    let p = ui.painter().with_clip_rect(bounds);
    let palette = super::super::steam_skin::SpPalette::GREYNEUTRAL_4;
    p.rect_filled(Rect::from_min_max(header.min, pos2(bounds.right(), bounds.bottom())),
        egui::CornerRadius::ZERO, palette);
    let undo = bp.drafts.quick_chat_can_undo(&ctx);
    let undo_width = if undo {
        (100.0 * s).min(header.width() * 0.4).max(paint::MIN_HIT_TARGET_PX)
    } else { 0.0 };
    // The picker readback above is authoritative. An absent/invalid picker
    // returns without painting, not a misleading capacity message.
    let fits: [bool; 8] = std::array::from_fn(|i| bp.drafts.quick_chat_fits(i));

    let undo_rect = Rect::from_min_size(pos2(header.right() - undo_width, header.top()),
        vec2(undo_width, header.height()));
    let controls: Vec<_> = slots.into_iter().enumerate()
        .map(|(i, rect)| (i, rect, set.slots[i].as_str(), fits[i]))
        .chain(undo.then_some((8, undo_rect, t!("Undo"), true)))
        .filter(|(_, rect, _, _)| popup_fully_visible(*rect, bounds))
        .collect();
    let painted: Vec<_> = controls.iter()
        .map(|(i, rect, _, enabled)| (slot_id(target, *i), *rect, *enabled)).collect();
    let targets: Vec<_> = painted.iter().filter(|(_, _, enabled)| *enabled)
        .map(|(id, rect, _)| (*id, *rect)).collect();
    let state = &f.app.state;
    let scope = super::chat_history::reader_scope(state.steam_id, f.app.qam_identity_epochs().0,
        state.launch_epoch, target).with(bp.page_focus_epoch);
    let cached = ctx.data(|d| d.get_temp::<PaintedSlots>(key))
        .filter(|previous| previous.adjacent(scope, frame));
    let prior = cached.as_ref().filter(|previous| previous.continues(scope, frame, &painted));
    let old_focus = cached.as_ref().and_then(|p| p.focus);
    // The chat host tentatively redirects an escaped geometric step to slot
    // one. The exact previous origin, not that ordinal fallback, owns D-pad.
    let direction = bp.focus.direction_source()
        .filter(|&(id, place)| place == Place::Page && old_focus == Some(id))
        .map(|(id, _)| id).zip(bp.focus.last_dir);
    let focus = tray_slot_focus(target, &painted, bp.focus.current, old_focus,
        direction, cols, prior.is_some());
    let owner = focus.unwrap_or_else(|| blocked_id(target));
    let repaired = Some(owner) != bp.focus.current;
    if first {
        if repaired || focus.is_none() {
            let _ = bp.focus.take_press();
        }
        if repaired {
            bp.focus.redirect_direction(owner);
        }
        if focus.is_none() {
            bp.focus.hide_ring();
        }
        if prior.is_none() {
            // Changed fit/geometry/visit may repaint live widgets, but must
            // not expose a pointer contact from the retired projection.
            bp.focus.retire_drawer_pointer_for_repaint();
        }
    }
    let stable = first && !repaired && focus.is_some() && prior.is_some()
        && bp.focus.last_dir.is_none() && bp.drafts.quick_chat_armed(frame)
        && bp.drafts.accepts_picker_edge(target, frame);
    let preview_rect = Rect::from_min_max(header.min,
        pos2(header.right() - undo_width, header.bottom()));
    let pixels_per_point = ctx.pixels_per_point();
    let quarantined = tray_input_quarantined(ui);
    if first && quarantined {
        // Do not carry a pointer down from this or an earlier batch across
        // an IME/repeat frame. The picker still paints the exact live draft.
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    let mut old_preview = ctx.data(|d| d.get_temp::<PhrasePreview>(preview_key));
    let mut browsing = false;
    if let Some(old) = &mut old_preview {
        if stable && !quarantined && old.precedes(owner, scope, frame, preview_rect, s, pixels_per_point) {
            browsing = old.browse(ui, preview_key, f.lb, f.rb);
        } else {
            old.tap = VisibleTap::default();
        }
    }
    if browsing {
        // Paging reads private text only. Keep the current slot and retire
        // both a same-frame confirmation and any in-flight slot contact.
        let _ = bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    let picks_live = tray_pick_ready(stable, browsing, quarantined);
    let mut tap = if picks_live { prior.map_or_else(VisibleTap::default, |previous| previous.tap) }
        else { VisibleTap::default() };
    // Moving a finger retires its tap; Quick Chat has no swipe paging.
    let (released, native_drag) = if picks_live { tap.cell_gesture(ui, &targets) } else { (None, false) };
    if native_drag {
        bp.focus.retire_drawer_pointer_for_repaint();
    }
    let native_release = ctx.input(|input| native_popup_release(released, &input.raw.events));
    if native_release.is_some() {
        let _ = bp.focus.take_press();
    }
    let mut native_target = None;
    let registered = controls.into_iter().map(|(index, rect, label, enabled)| {
        let id = slot_id(target, index);
        if !enabled {
            return (index, id, rect, label, false, false);
        }
        let hit = bp.focus.item(ui, id, rect, bounds, Place::Page);
        if native_release == Some(id)
            && hit.response.as_ref().is_some_and(|response| response.enabled())
        {
            native_target = Some(id);
        }
        (index, id, rect, label, enabled, current_popup_activation(&hit, id, released))
    }).collect::<Vec<_>>();
    // A later hovered slot can change logical focus during registration.
    // A native-only touch owns its exact live widget; otherwise keep the
    // final ordinary focus. Neither route can activate a second slot.
    if let Some(id) = native_target {
        bp.focus.redirect_direction(id);
    }
    let current = bp.focus.current;
    let mut selected = None;
    let mut long_focus = None;
    for (index, id, rect, label, enabled, activated) in registered {
        let (bg, fg) = if current == Some(id) {
            (super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
                super::super::steam_skin::SpPalette::FOCUS_INK)
        } else {
            (super::super::steam_skin::SpPalette::GREYNEUTRAL_7,
                super::super::steam_skin::SpPalette::HIGH_EMPHASIS)
        };
        p.rect_filled(rect, paint::radius(2.0 * s), bg);
        let left = rect.left() + 10.0 * s;
        let fg = if enabled { fg } else { fg.gamma_multiply(0.48) };
        if index < 8 {
            // The ordinal and the private phrase have disjoint paint bounds.
            paint::line(&p, pos2(left, rect.center().y), Align2::LEFT_CENTER,
                &(index + 1).to_string(), w::font_bold(13.0 * s), fg, 24.0 * s);
            let elided = paint_phrase(&p, phrase_rect(rect, s), label, w::font_semibold(15.0 * s), fg);
            if elided && enabled && current == Some(id) {
                long_focus = Some((id, label));
            }
        } else {
            paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(15.0 * s),
                fg, (rect.width() - 16.0 * s).max(1.0));
        }
        if picked_slot(current, id, enabled && (activated || native_target == Some(id)), picks_live) {
            selected = Some(index);
        }
    }
    let preview = long_focus.and_then(|(id, phrase)| draw_phrase_preview(
        &p, old_preview.as_ref(), scope, frame, id, preview_rect, s, pixels_per_point, phrase,
    ));
    if preview.is_none() {
        let heading = if fits.contains(&true) { t!("Quick Chat") } else { t!("Character limit") };
        paint::line(&p, pos2(header.left() + 12.0 * s, header.center().y), Align2::LEFT_CENTER,
            heading, w::font_bold(17.0 * s), super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
            (header.width() - undo_width - 24.0 * s).max(1.0));
    }
    // A long phrase must already have a matching private paint. The edge
    // that first focuses it, or that changes/repages the preview, never inserts.
    if let Some(index) = selected.filter(|_| preview_allows_pick(long_focus.is_some(), preview.as_ref()))
    {
        if bp.drafts.apply_quick_chat(&ctx, &f.app.state, target, set, index, &mut bp.osk) {
            bp.chat_emoticon_picker = false;
            super::chat_emoticons::return_to_composer(bp);
            forget();
            ctx.request_repaint();
            return Some(bottom - header.top() + 6.0 * s);
        }
    }
    if first {
        let focus = current.filter(|id| targets.iter().any(|(key, _)| key == id));
        ctx.data_mut(|d| {
            d.insert_temp(key, PaintedSlots { scope, frame, painted, focus, tap });
            if let Some((state, _)) = preview {
                d.insert_temp(preview_key, state);
            } else {
                d.remove::<PhrasePreview>(preview_key);
            }
        });
    }
    Some(bottom - header.top() + 6.0 * s)
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    use egui::Pos2;

    #[test]
    fn m52d_quick_chat_ime_terminal_and_auto_repeat_cannot_be_new_phrase_edits() {
        use egui::{Event, ImeEvent, Key, Modifiers, RawInput};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let target = ChatTarget::Friend(41);
        let slot = slot_id(target, 0);
        let key = |key, pressed, repeat| Event::Key { key, physical_key: None, pressed,
            repeat, modifiers: Modifiers::NONE };
        let enter = || key(Key::Enter, true, false);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 180.0));
        // The Windows generic keyboard consumer uses consume_key. The raw
        // Ime/Key provenance remains available even after it consumes Press A.
        let mut outcomes = Vec::new();
        for (events, admitted) in [
            (vec![Event::Ime(ImeEvent::Preedit { text: "旧组合".into(), active_range_chars: None }), enter()], false),
            (vec![key(Key::Enter, false, false)], false),
            (vec![Event::Ime(ImeEvent::Commit("旧组合".into())), enter()], false),
            (vec![key(Key::Enter, false, false)], false),
            (vec![Event::Ime(ImeEvent::Disabled), enter()], false),
            (vec![key(Key::Enter, true, true)], false),
            (vec![key(Key::Space, true, false)], true),
            (vec![key(Key::Space, true, true)], false),
            (vec![key(Key::Enter, false, false), key(Key::Space, false, false)], false),
            (vec![enter()], true),
            (vec![key(Key::Space, true, false)], true),
        ] {
            let mut actual = false;
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let activated = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)
                    || i.consume_key(Modifiers::NONE, Key::Space));
                actual = picked_slot(Some(slot), slot, activated,
                    tray_pick_ready(true, false, tray_input_quarantined(ui)));
            });
            textures.finish(&mut out);
            outcomes.push((actual, admitted));
        }
        assert_eq!(outcomes.iter().map(|(actual, _)| *actual).collect::<Vec<_>>(),
            outcomes.iter().map(|(_, expected)| *expected).collect::<Vec<_>>());
    }

    #[test]
    fn m52d_quick_chat_ime_batch_retires_touch_instead_of_replaying_into_next_draft() {
        use egui::{Event, ImeEvent, RawInput, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let target = ChatTarget::Group(51, 52);
        let slot = slot_id(target, 0);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 150.0));
        let ((_, slots, _), _) = fit_slot_layout(screen, 1.5).unwrap();
        let items = [(slot, slots[0])];
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2), phase,
            pos: slots[0].center(), force: None,
        };
        let mut tap = VisibleTap::default();
        let mut edits = 0;
        for (events, expected) in [
            (vec![touch(TouchPhase::Start)], 0),
            // A native terminal from the previous editing surface arrived
            // while the current contact is still down.
            (vec![Event::Ime(ImeEvent::Commit("旧组合".into()))], 0),
            (vec![touch(TouchPhase::End)], 0),
            (vec![touch(TouchPhase::Start)], 0),
            (vec![touch(TouchPhase::End)], 1),
        ] {
            let mut out = ctx.run_ui(RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let picks_live = tray_pick_ready(true, false, tray_input_quarantined(ui));
                if !picks_live {
                    tap = VisibleTap::default();
                }
                let (released, _) = if picks_live { tap.cell_gesture(ui, &items) } else { (None, false) };
                let native = ui.input(|input| native_popup_release(released, &input.raw.events));
                if picked_slot(Some(slot), slot, native == Some(slot), picks_live) {
                    edits += 1;
                }
            });
            textures.finish(&mut out);
            assert_eq!(edits, expected);
        }
    }

    #[test]
    fn w52_quick_chat_discards_old_geometry_and_uses_one_final_owner() {
        let target = ChatTarget::Friend(101);
        let other = ChatTarget::Group(102, 103);
        let scope = Id::unique((1_u64, 2_u64, target));
        let first = slot_id(target, 0);
        let second = slot_id(target, 1);
        let r = Rect::from_min_size(pos2(20.0, 30.0), vec2(150.0, 48.0));
        let painted = PaintedSlots {
            scope, frame: 7, painted: vec![(first, r, true)], focus: Some(first), tap: VisibleTap::default(),
        };
        assert!(painted.continues(scope, 8, &[(first, r, true)]));
        assert!(!painted.continues(scope, 8, &[(first, r.translate(vec2(1.0, 0.0)), true)]));
        assert!(!painted.continues(scope, 8, &[(first, r, false)]));
        assert!(!painted.continues(scope, 8, &[]));
        assert!(!painted.continues(scope, 7, &[(first, r, true)]));
        assert!(!painted.continues(scope, 9, &[(first, r, true)]));
        assert!(!painted.continues(Id::unique((1_u64, 2_u64, other)), 8, &[(first, r, true)]));
        assert!(!picked_slot(Some(second), first, true, true));
        assert!(!picked_slot(Some(first), first, false, true));
        assert!(!picked_slot(Some(first), first, true, false));
        assert!(picked_slot(Some(first), first, true, true));
    }

    #[test]
    fn w52_quick_chat_unprojected_touch_targets_only_the_matching_slot() {
        use egui::{Event, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let target = ChatTarget::Friend(101);
        let first = slot_id(target, 0);
        let second = slot_id(target, 1);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(540.0, 300.0));
        let a = Rect::from_min_size(pos2(20.0, 30.0), vec2(150.0, 48.0));
        let b = a.translate(vec2(160.0, 0.0));
        let targets = [(first, a), (second, b)];
        let touch = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2), phase, pos, force: None,
        };
        let mut tap = VisibleTap::default();
        let center = b.center();
        let excursion = center + vec2(24.0, 0.0);
        assert!(b.contains(excursion));
        for (events, expected) in [
            (vec![touch(TouchPhase::Start, center)], None),
            (vec![touch(TouchPhase::End, a.center())], None),
            (vec![touch(TouchPhase::Start, center)], None),
            (vec![touch(TouchPhase::End, excursion)], None),
            (vec![touch(TouchPhase::Start, center)], None),
            (vec![touch(TouchPhase::Move, excursion), touch(TouchPhase::End, center)], None),
            (vec![touch(TouchPhase::Start, center)], None),
            (vec![touch(TouchPhase::End, center + vec2(1.0, 2.0))], Some(second)),
        ] {
            let mut exact = None;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                let (released, _) = tap.cell_gesture(ui, &targets);
                exact = ui.input(|input| native_popup_release(released, &input.raw.events));
            });
            textures.finish(&mut output);
            assert_eq!(exact, expected);
            if let Some(id) = exact {
                assert!(picked_slot(Some(id), second, true, true));
                assert!(!picked_slot(Some(id), first, true, true));
                assert!(!picked_slot(Some(id), second, true, false));
            }
        }
        let native_end = touch(TouchPhase::End, b.center());
        let projected_end = Event::PointerButton {
            pos: b.center(), button: egui::PointerButton::Primary, pressed: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(native_popup_release(Some(second), &[native_end, projected_end]).is_none());
    }

    #[test]
    fn w52_quick_chat_target_switch_retires_touch_before_fresh_controller_or_tap() {
        use egui::{Event, RawInput, TouchPhase};
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let friend = ChatTarget::Friend(17);
        let channel = ChatTarget::Group(18, 19);
        let bounds = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 150.0));
        let ((_, slots, cols), _) = fit_slot_layout(bounds, 1.5).unwrap();
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(2),
            phase, pos: slots[0].center(), force: None,
        };
        let mut previous: Option<PaintedSlots> = None;
        let mut inserts = Vec::new();
        for (target, events, controller) in [
            (friend, vec![], false),
            (friend, vec![touch(TouchPhase::Start)], false),
            (channel, vec![touch(TouchPhase::End)], false),
            (channel, vec![], true),
            (channel, vec![touch(TouchPhase::Start)], false),
            (channel, vec![touch(TouchPhase::End)], false),
        ] {
            let mut output = ctx.run_ui(RawInput {
                screen_rect: Some(bounds), events, ..Default::default()
            }, |ui| {
                let scope = Id::unique(("synthetic-chat-visit", target));
                let frame = ui.ctx().cumulative_frame_nr();
                let painted: Vec<_> = slots.iter().enumerate()
                    .map(|(i, rect)| (slot_id(target, i), *rect, true)).collect();
                let targets: Vec<_> = painted.iter().map(|&(id, rect, _)| (id, rect)).collect();
                let prior = previous.as_ref().filter(|p| p.continues(scope, frame, &painted));
                let stable = prior.is_some();
                let first = slot_id(target, 0);
                let mut tap = prior.map_or_else(VisibleTap::default, |p| p.tap);
                let released = if stable { tap.release(ui, &targets) } else { None };
                let native = ui.input(|i| native_popup_release(released, &i.raw.events));
                let focus = tray_slot_focus(target, &painted, Some(first), Some(first), None, cols, stable);
                for &(id, _, _) in &painted {
                    if picked_slot(focus, id, native == Some(id) || (controller && id == first), stable) {
                        inserts.push((target, id));
                    }
                }
                previous = Some(PaintedSlots { scope, frame, painted, focus, tap });
            });
            textures.finish(&mut output);
        }
        let id = slot_id(channel, 0);
        assert_eq!(inserts, vec![(channel, id), (channel, id)]);
    }

    #[test]
    fn w52_quick_chat_boundary_and_reflow_keep_the_exact_painted_slot() {
        let target = ChatTarget::Group(21, 23);
        let first = slot_id(target, 0);
        let last = slot_id(target, 7);
        let undo = slot_id(target, 8);
        let outside = Id::new("outside-quick-chat");
        for cols in [1, 2, 4] {
            let mut painted: Vec<_> = (0..8).map(|i| (slot_id(target, i),
                Rect::from_min_size(pos2(80.0 * (i % cols) as f32, 42.0 * (i / cols + 1) as f32),
                    vec2(80.0, 42.0)), true)).collect();
            let choose = |painted: &[_], from, dir, same_layout| tray_slot_focus(target,
                painted, Some(first), Some(from), Some((from, dir)), cols, same_layout);
            assert_eq!(choose(&painted, last, Dir::Down, true), Some(last));
            assert_eq!(choose(&painted, last, Dir::Right, true), Some(last));
            assert_eq!(choose(&painted, first, Dir::Up, true), Some(first));
            assert_eq!(choose(&painted, last, Dir::Up, true), Some(slot_id(target, 7 - cols)));
            assert_eq!(choose(&painted, last, Dir::Up, false), Some(last));
            assert_eq!(tray_slot_focus(target, &painted, Some(outside), Some(last),
                None, cols, true), Some(last));
            painted.push((undo, Rect::from_min_size(Pos2::ZERO, vec2(80.0, 42.0)), true));
            assert_eq!(choose(&painted, first, Dir::Up, true), Some(undo));
            assert_eq!(choose(&painted, undo, Dir::Down, true), Some(slot_id(target, cols - 1)));
            let clipped = slot_id(target, 7 - cols);
            painted.retain(|(id, _, _)| *id != clipped);
            assert_eq!(choose(&painted, last, Dir::Up, true), Some(last));
        }
    }

    #[test]
    fn w53_quick_chat_skips_inert_slots_and_keeps_undo_reachable() {
        let target = ChatTarget::Friend(101);
        let slot = |i| slot_id(target, i);
        let mut painted: Vec<_> = (0..8).map(|i| {
            let rect = Rect::from_min_size(pos2((i % 4) as f32 * 48.0, (i / 4 + 1) as f32 * 48.0),
                vec2(44.0, 44.0));
            (slot(i), rect, false)
        }).collect();
        let choose = |painted: &[_], from, dir, stable| tray_slot_focus(target,
            painted, Some(from), Some(from), Some((from, dir)), 4, stable);
        assert_eq!(choose(&painted, slot(0), Dir::Right, true), None);
        assert!(owns_focus(target, Some(blocked_id(target))));
        assert!(!owns_focus(ChatTarget::Group(102, 103), Some(blocked_id(target))));
        painted.push((slot(8), Rect::from_min_size(Pos2::ZERO, vec2(44.0, 44.0)), true));
        assert_eq!(choose(&painted, slot(0), Dir::Right, true), Some(slot(8)));
        assert_eq!(choose(&painted, slot(8), Dir::Down, true), Some(slot(8)));
        painted[0].2 = true;
        painted[2].2 = true;
        assert_eq!(choose(&painted, slot(0), Dir::Right, true), Some(slot(2)));
        assert_eq!(choose(&painted, slot(2), Dir::Left, true), Some(slot(0)));
        assert_eq!(choose(&painted, slot(8), Dir::Down, true), Some(slot(0)));
        assert_eq!(choose(&painted, slot(0), Dir::Right, false), Some(slot(0)));
        let previous = PaintedSlots { scope: blocked_id(target), frame: 4,
            painted: painted.clone(), focus: Some(slot(2)), tap: VisibleTap::default() };
        painted[2].2 = false;
        assert!(!previous.continues(blocked_id(target), 5, &painted));
        assert_eq!(choose(&painted, slot(2), Dir::Left, false), Some(slot(0)));
        painted[5].2 = true;
        assert_eq!(choose(&painted, slot(0), Dir::Right, true), Some(slot(5)));
        assert_eq!(choose(&painted, slot(5), Dir::Left, true), Some(slot(0)));
        assert_eq!(choose(&painted, slot(5), Dir::Right, true), Some(slot(5)));
    }

    #[test]
    fn w52_quick_chat_compressed_tray_reveals_same_phrase_without_old_touch() {
        use egui::{Event, TouchPhase};
        let target = ChatTarget::Friend(101);
        let original = slot_id(target, 7);
        let tall = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 360.0));
        let short = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 150.0));
        assert!(slot_layout(short, 1.5).is_none());
        let ((_, original_rects, _), requested) = fit_slot_layout(tall, 1.5).unwrap();
        let ((header, rects, cols), compact) = fit_slot_layout(short, 1.5).unwrap();
        assert_eq!(requested, 1.5);
        assert!((1.0..1.5).contains(&compact));
        assert_eq!(rects.len(), 8);
        assert_eq!(fit_slot_layout(short, 1.0).unwrap().1, 1.0);
        assert!(fit_slot_layout(Rect::from_min_size(Pos2::ZERO, vec2(430.0, 80.0)), 1.5).is_none());
        let paint = |rects: &[Rect]| rects.iter().enumerate()
            .map(|(i, &rect)| (slot_id(target, i), rect, true)).collect::<Vec<_>>();
        let original_painted = paint(&original_rects);
        let compact_painted = paint(&rects);
        let targets = |painted: &[(Id, Rect, bool)]| painted.iter()
            .map(|&(id, rect, _)| (id, rect)).collect::<Vec<_>>();
        let original_targets = targets(&original_painted);
        let compact_targets = targets(&compact_painted);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let scope = Id::unique("synthetic-quick-chat-visit");
        let touch = |phase, pos| Event::Touch {
            device_id: egui::TouchDeviceId(9), id: egui::TouchId(2), phase, pos, force: None,
        };
        let mut previous: Option<PaintedSlots> = None;
        // Start on the old layout, release on the same slot after reflow,
        // then issue one fresh press/release at the remeasured rectangle.
        let mut accepted = Vec::new();
        for (i, (event, controls, hits)) in [
            (None, &original_painted, &original_targets),
            (Some(touch(TouchPhase::Start, original_rects[7].center())), &original_painted, &original_targets),
            (Some(touch(TouchPhase::End, rects[7].center())), &compact_painted, &compact_targets),
            (Some(touch(TouchPhase::Start, rects[7].center())), &compact_painted, &compact_targets),
            (Some(touch(TouchPhase::End, rects[7].center())), &compact_painted, &compact_targets),
        ].into_iter().enumerate() {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(tall), events: event.into_iter().collect(), ..Default::default()
            }, |ui| {
                let bounds = if i < 2 { tall } else { short };
                let painter = ui.painter().with_clip_rect(bounds);
                let frame = ui.ctx().cumulative_frame_nr();
                let prior = previous.as_ref().filter(|p| p.continues(scope, frame, controls));
                let focus = tray_slot_focus(target, controls, Some(original),
                    previous.as_ref().and_then(|p| p.focus), None, cols, prior.is_some());
                assert_eq!(focus, Some(original));
                let mut tap = prior.map_or_else(VisibleTap::default, |p| p.tap);
                if prior.is_some() {
                    let release = tap.release(ui, hits);
                    if let Some(id) = ui.input(|input| native_popup_release(release, &input.raw.events))
                        && picked_slot(focus, id, true, true)
                    {
                        accepted.push(id);
                    }
                }
                for &(_, rect, _) in controls {
                    assert!(popup_fully_visible(rect, bounds));
                    assert!(rect.width() >= paint::MIN_HIT_TARGET_PX);
                    assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::WHITE);
                }
                previous = Some(PaintedSlots {
                    scope, frame, painted: controls.to_vec(), focus, tap,
                });
            });
            textures.with_frame(&mut output, |_, output| {
                assert!(output.shapes.iter().filter(|shape| matches!(shape.shape, egui::Shape::Rect(_))).count() >= 8);
            });
        }
        assert!(popup_fully_visible(header, short));
        assert_eq!(accepted, [original]);
    }

    #[test]
    fn w52_compact_chat_picker_respects_preedit_then_back_owns_only_the_picker() {
        use crate::bigpicture::{Page, osk::ActivityCursor, osk_prefs::quick_chat::synthetic_snapshot};
        let target = ChatTarget::Friend(2);
        let set = synthetic_snapshot(1, 1, "synthetic phrase");
        let mut state = client::State::default();
        state.steam_id = 1;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.launch_epoch = 17;
        state.friends.insert(2, model::Relationship::Friend);
        let draft = "prefix e\u{301}\u{4e2d} suffix";
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 150.0));
        let mut bp = BigPicture::default();
        bp.active = true;
        bp.drafts.bind(1);
        bp.open(Page::Chat(target), 1.0);
        bp.drafts.select(Some(target));
        bp.chat_for = Some(target);
        bp.drafts.text = draft.into();
        bp.osk.caret = 7;
        bp.osk.selected_all = true;
        for frame in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(compact), ..Default::default() }, |ui| {
                bp.drafts.observe_reader(ui.ctx(), &state, 1, bp.page_focus_epoch, target, state.online());
                if frame == 0 { return; }
                assert!(bp.drafts.accepts_picker_edge(target, ui.ctx().cumulative_frame_nr()));
                let cursor = ActivityCursor::capture(draft, bp.osk.caret, None, bp.osk.selected_all);
                bp.drafts.system_preedit(true);
                assert!(!bp.drafts.can_open_emoticons());
                assert!(!bp.drafts.begin_quick_chat(ui.ctx(), &state, target, set.clone(),
                    cursor, bp.osk.composing()));
                bp.drafts.system_preedit(false);
                assert!(bp.drafts.begin_quick_chat(ui.ctx(), &state, target, set.clone(),
                    cursor, bp.osk.composing()));
                let ((_, slots, _), _) = fit_slot_layout(compact, 1.5).unwrap();
                for rect in slots {
                    ui.painter().rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::WHITE);
                }
                bp.chat_emoticon_picker = true;
                bp.focus.redirect_direction(slot_id(target, 7));
                bp.back(2.0);
                assert_eq!(bp.page(), Page::Chat(target));
                assert!(!bp.chat_emoticon_picker, "the first Back closes only the picker");
                assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
                bp.drafts.close_quick_chat(ui.ctx());
                assert_eq!(bp.drafts.text, draft);
                assert_eq!(bp.osk.caret, 7);
                assert!(bp.osk.selected_all);
                assert!(bp.drafts.take_send(1, target, true, false).is_none());
            });
            textures.finish(&mut output);
        }
    }

    #[test]
    fn w52_quick_chat_large_scale_keeps_eight_disjoint_phrase_and_touch_regions() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(430.0, 150.0));
        assert!(slot_layout(screen, 1.5).is_none());
        let ((header, slots, cols), scale) = fit_slot_layout(screen, 1.5).unwrap();
        assert_eq!(cols, 4);
        assert!(scale >= 1.0 && scale < 1.5);
        assert_eq!(slots.len(), 8);
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            for (i, slot) in slots.iter().copied().enumerate() {
                assert_eq!(slot.intersect(screen), slot);
                assert!(slot.width() >= 44.0 && slot.height() >= 44.0);
                assert!(!slot.intersect(header).is_positive());
                assert!(slots[..i].iter().all(|other| !slot.intersect(*other).is_positive()));
                let text = phrase_rect(slot, scale);
                assert_eq!(text.intersect(slot), text);
                assert!(text.left() > slot.left() + 34.0 * scale);
                let phrase = format!("{} — {}", i, "Längere übersetzte Chatnachricht ".repeat(4));
                let galley = phrase_galley(ui.painter(), text, &phrase,
                    egui::FontId::proportional(15.0 * scale), egui::Color32::WHITE);
                assert!(galley.elided);
                assert!((1..=2).contains(&galley.rows.len()));
                assert!(galley.size().x <= text.width() + 1.0);
                assert!(galley.size().y <= text.height());
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w53_quick_chat_private_preview_tail_and_all_pages_fit() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts_with(&ctx, false);
        for (width, height, requested) in [(430.0, 150.0, 1.0), (430.0, 150.0, 1.5),
            (360.0, 300.0, 1.5), (740.0, 420.0, 1.5)] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, height));
            let mut tails = Vec::new();
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let ((header, slots, _), s) = fit_slot_layout(screen, requested).unwrap();
                let header = Rect::from_min_max(header.min,
                    pos2(header.right() - (100.0 * s).min(header.width() * 0.4), header.bottom()));
                let (_, rect, _, _) = preview_apertures(header);
                for (front, tail) in [("同前缀长短语".repeat(35), '甲'), ("同前缀长短语".repeat(35), '乙'),
                    ("A long shared prefix ".repeat(10), 'X'), ("A long shared prefix ".repeat(10), 'Y')] {
                    let label = format!("{front}{tail}");
                    let p = ui.painter();
                    let fg = egui::Color32::WHITE;
                    let row = phrase_galley(p, phrase_rect(slots[0], s), &label,
                        w::font_semibold(15.0 * s), fg);
                    let galley = preview_galley(p, &label, rect, s, fg);
                    let represented: String = galley.rows.iter().map(|r| r.text()).collect();
                    let pages = galley.rows.len();
                    let tail_text = galley.rows.last().map(|r| r.text()).unwrap_or_default();
                    let fits = galley.rows.iter().all(|r| r.rect().width() <= rect.width() + 1.0
                        && r.rect().height() <= rect.height());
                    let mut page = pages.saturating_sub(1);
                    for _ in 1..pages { page = preview_page(page, pages, true, false); }
                    let reached_front = page == 0 && preview_page(0, pages, true, false) == 0;
                    paint_preview_row(p, rect, galley.clone(), pages.saturating_sub(1), fg);
                    tails.push((row.elided, !galley.elided && pages > 1 && fits, represented == label,
                        tail_text.ends_with(tail), reached_front));
                }
            });
            textures.with_frame(&mut output, |_, out| {
                assert_eq!(tails, vec![(true, true, true, true, true); 4]);
                let preview_shapes = out.shapes.iter().filter(|shape|
                    matches!(&shape.shape, egui::Shape::Text(text) if !text.galley.elided
                        && text.galley.rows.len() > 1 && shape.clip_rect.height() < 48.0)).count();
                assert_eq!(preview_shapes, 4);
            });
        }
    }

    #[test]
    fn m57e_quick_chat_duplicate_long_rows_keep_ordinal_across_150_percent_preview() {
        use egui::{Event, Key, Modifiers, RawInput};
        let target = ChatTarget::Friend(75);
        let other = ChatTarget::Group(75, 6);
        let one = slot_id(target, 0);
        let two = slot_id(target, 6);
        assert_ne!(one, two);
        assert_ne!(two, slot_id(other, 6));
        let repeated = "x".repeat(255) + "A";
        let changed = "x".repeat(255) + "B";
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 480.0));
        let ((header, slots, cols), s) = fit_slot_layout(screen.shrink(24.0), 1.5).unwrap();
        assert_eq!(s, 1.5);
        let projected: Vec<_> = slots.iter().enumerate().map(|(i, &r)|
            (slot_id(target, i), r, i == 0 || i == 6)).collect();
        let empty: Vec<_> = projected.iter().map(|&(id, r, _)| (id, r, false)).collect();
        assert_eq!(tray_slot_focus(target, &empty, Some(one), None, None, cols, true), None);
        assert_eq!(tray_slot_focus(target, &projected, Some(one), Some(one),
            Some((one, Dir::Down)), cols, true), Some(two));
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts_with(&ctx, false);
        let mut textures = FrameTextures::default();
        let rect = Rect::from_min_size(header.min, vec2(320.0, header.height()));
        let scope = Id::new("m57e-visit");
        let preview_key = scope.with("private");
        let mut before: Option<(PhrasePreview, bool)> = None;
        let mut accepted = Vec::new();
        let page_up = Event::Key { key: Key::PageUp, physical_key: None,
            pressed: true, repeat: false, modifiers: Modifiers::NONE };
        // The same string in two positions must never share a focus or
        // approval witness. Moving from one to the other resets to its tail.
        // Re-opening after a long 256-scalar edit paints a fresh projection.
        for (i, (owner, phrase, reset, browse, confirm)) in [
            (one, &repeated, false, false, true),
            (one, &repeated, false, true, true),
            (two, &repeated, false, false, true),
            (two, &repeated, false, false, true),
            (two, &changed, true, false, true),
            (two, &changed, false, false, true),
        ].into_iter().enumerate() {
            if reset { before = None; }
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen),
                events: if browse { vec![page_up.clone()] } else { vec![] }, ..Default::default() }, |ui| {
                let painter = ui.painter();
                let frame = ui.ctx().cumulative_frame_nr();
                let mut browsing = false;
                if browse {
                    let (previous, _) = before.as_mut().unwrap();
                    assert!(previous.precedes(owner, scope, frame, rect, s, ctx.pixels_per_point()));
                    browsing = previous.browse(ui, preview_key, false, false);
                    assert!(browsing && previous.page + 1 < previous.pages);
                }
                let preview = draw_phrase_preview(painter, before.as_ref().map(|(state, _)| state),
                    scope, frame, owner, rect, s, ctx.pixels_per_point(), phrase).unwrap();
                assert!(preview.0.pages > 1);
                if [0, 2, 4].contains(&i) {
                    assert!(!preview.1 && preview.0.page + 1 == preview.0.pages);
                }
                let ready = tray_pick_ready(true, browsing, tray_input_quarantined(ui))
                    && preview_allows_pick(true, Some(&preview));
                for id in [one, two] {
                    if picked_slot(Some(owner), id, confirm, ready) {
                        accepted.push((i, id));
                    }
                }
                before = Some(preview);
            });
            textures.finish(&mut out);
        }
        assert_eq!(accepted, [(3, two), (5, two)]);
    }

    #[test]
    fn w53_quick_chat_preview_pages_retire_on_owner_or_projection_change() {
        let target = ChatTarget::Friend(101);
        let before = PhrasePreview {
            owner: slot_id(target, 0), scope: Id::new("quick-preview"), frame: 31,
            rect: Rect::from_min_size(Pos2::ZERO, vec2(320.0, 44.0)),
            scale: 1.0, pixels_per_point: 1.42, pages: 9, page: 8, tap: VisibleTap::default(),
        };
        let mut after = PhrasePreview { frame: 32, ..before.clone() };
        assert!(after.follows(&before));
        assert_eq!(preview_page(8, 9, true, false), 7);
        assert_eq!(preview_page(8, 9, false, true), 8);
        assert_eq!(preview_page(7, 9, true, true), 7);
        after.owner = slot_id(target, 1);
        assert!(!after.follows(&before));
        after.owner = before.owner;
        after.scope = Id::new("different-reader");
        assert!(!after.follows(&before));
        after.scope = before.scope;
        after.pixels_per_point = 1.5;
        assert!(!after.follows(&before));
        after.pixels_per_point = before.pixels_per_point;
        after.frame = 33;
        assert!(!after.follows(&before));
    }

    #[test]
    fn w53_quick_chat_preview_navigation_keeps_pages_and_rejects_stale_contacts() {
        use egui::{Event, RawInput, TouchPhase};

        for (width, scale) in [(360.0, 1.0), (170.0, 1.5)] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 130.0));
            let rect = Rect::from_min_size(pos2(16.0, 8.0), vec2(width, 48.0));
            let key = Id::new("w53-quick-chat-preview-input");
            let owner = slot_id(ChatTarget::Friend(101), 0);
            let scope = key.with("current visit");
            let mut preview = PhrasePreview {
                owner, scope, frame: 7, rect, scale, pixels_per_point: 1.0, pages: 4,
                page: 3, tap: VisibleTap::default(),
            };
            assert!(preview.precedes(owner, scope, 8, rect, scale, 1.0));
            assert!(!preview.precedes(owner, scope, 8, rect, scale, 1.5));
            assert!(!preview.precedes(owner, scope, 9, rect, scale, 1.0));
            let prev = preview_apertures(rect).0.center();
            let touch = |phase, pos| Event::Touch {
                device_id: egui::TouchDeviceId(2), id: egui::TouchId(3), phase, pos, force: None,
            };
            let outside = rect.right_bottom() + vec2(12.0, 12.0);
            let page_up = Event::Key { key: egui::Key::PageUp, physical_key: None, pressed: true,
                repeat: false, modifiers: egui::Modifiers::NONE };
            for (events, lb, rb, expected, page) in [
                (vec![touch(TouchPhase::End, prev)], false, false, false, 3),
                (vec![touch(TouchPhase::Start, prev)], false, false, false, 3),
                (vec![touch(TouchPhase::End, outside)], false, false, false, 3),
                (vec![page_up], false, false, true, 2),
                (vec![], true, true, true, 2),
                (vec![touch(TouchPhase::Start, prev)], false, false, false, 2),
                (vec![touch(TouchPhase::End, prev)], false, false, true, 1),
                (vec![], false, false, false, 1),
                (vec![], false, true, true, 2),
            ] {
                let mut browsed = false;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    browsed = preview.browse(ui, key, lb, rb);
                });
                textures.finish(&mut out);
                assert_eq!((browsed, preview.page, preview.owner), (expected, page, owner));
            }
        }
    }

    #[test]
    fn m54o_quick_chat_compact_preview_pages_and_reopens_without_reusing_contact() {
        use egui::{Event, Modifiers, RawInput, TouchPhase};

        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        ui::install_fonts_with(&ctx, false);
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 560.0));
        // A narrow tray with Undo painted beside the private preview, at 150%.
        let bounds = Rect::from_min_size(pos2(8.0, 8.0), vec2(178.0, 540.0));
        let ((header, slots, _), scale) = fit_slot_layout(bounds, 1.5).unwrap();
        let undo_width = (100.0 * scale).min(header.width() * 0.4).max(paint::MIN_HIT_TARGET_PX);
        let rect = Rect::from_min_max(header.min, pos2(header.right() - undo_width, header.bottom()));
        assert!(preview_apertures(rect).1.width() < 70.0);
        let target = ChatTarget::Friend(101);
        let a = slot_id(target, 4);
        let b = slot_id(target, 5);
        let key = Id::unique("m54o-quick-chat-compact");
        let visit = key.with("open");
        let reentry = key.with("reopen");
        let stem = "Same prefix\u{540c}\u{524d}\u{7f00} ".repeat(14);
        let first = format!("{stem}\u{7532}");
        let second = format!("{stem}\u{4e59}");
        assert!(first.chars().count() <= 256 && second.chars().count() <= 256);
        let key_up = || Event::Key { key: egui::Key::PageUp, physical_key: None, pressed: true,
            repeat: false, modifiers: Modifiers::NONE };
        let touch = |phase| Event::Touch {
            device_id: egui::TouchDeviceId(2), id: egui::TouchId(3), phase, pos: rect.center(), force: None,
        };
        let mut prior: Option<PhrasePreview> = None;
        let mut draw_frame = |owner, scope, label: Option<&str>, events, lb, rb| {
            let mut observation = None;
            let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), events, focused: true,
                ..Default::default() }, |ui| {
                let frame = ctx.cumulative_frame_nr();
                let ppp = ctx.pixels_per_point();
                let browsed = if let Some(prev) = prior.as_mut() {
                    if label.is_some() && prev.precedes(owner, scope, frame, rect, scale, ppp) {
                        prev.browse(ui, key, lb, rb)
                    } else { false }
                } else { false };
                let next = label.and_then(|label| draw_phrase_preview(
                    ui.painter(), prior.as_ref(), scope, frame, owner, rect, scale, ppp, label,
                ));
                observation = next.as_ref().map(|(p, _)| (p.page, p.pages, p.owner, browsed));
                if label.is_some() { prior = next.map(|(p, _)| p); }
            });
            textures.with_frame(&mut out, |_, out| {
                let previews: Vec<_> = out.shapes.iter().filter_map(|shape| {
                    let egui::Shape::Text(t) = &shape.shape else { return None; };
                    (label.is_some_and(|s| t.galley.job.text == s)).then_some((t, shape.clip_rect))
                }).collect();
                assert_eq!(previews.len(), usize::from(label.is_some()));
                if let Some((page, pages, _, _)) = observation {
                    let (text, clip) = previews[0];
                    assert!(rect.contains_rect(clip));
                    assert!(slots.iter().all(|s| !s.intersect(clip).is_positive()));
                    assert_eq!(text.galley.rows.len(), pages);
                    let shown = text.galley.rows[page].rect().translate(text.pos.to_vec2());
                    assert!(clip.contains(shown.center()), "expected paged row is not painted");
                    if page + 1 == pages {
                        assert_eq!(text.galley.rows[page].text().chars().last(), label.unwrap().chars().last());
                    }
                }
            });
            observation
        };
        let (tail, pages, _, _) = draw_frame(a, visit, Some(&first), vec![], false, false).unwrap();
        assert!(pages >= 4 && tail == pages - 1);
        assert_eq!(draw_frame(a, visit, Some(&first), vec![key_up()], false, false),
            Some((tail - 1, pages, a, true)));
        assert_eq!(draw_frame(a, visit, Some(&first), vec![touch(TouchPhase::Start)], false, false),
            Some((tail - 1, pages, a, false)));
        assert_eq!(draw_frame(a, visit, Some(&first), vec![touch(TouchPhase::End)], false, false),
            Some((tail - 2, pages, a, true)));
        for page in (0..tail - 2).rev() {
            assert_eq!(draw_frame(a, visit, Some(&first), vec![], true, false),
                Some((page, pages, a, true)));
        }
        assert_eq!(draw_frame(a, visit, Some(&first), vec![touch(TouchPhase::Start)], false, false),
            Some((0, pages, a, false)));
        assert_eq!(draw_frame(a, visit, Some(&first), vec![touch(TouchPhase::End)], false, false),
            Some((tail, pages, a, true)), "one compact touch wraps from the front to the distinguishing tail");
        assert_eq!(draw_frame(a, visit, Some(&first), vec![touch(TouchPhase::Start)], false, false),
            Some((tail, pages, a, false)));
        let (page, count, owner, browsed) =
            draw_frame(b, visit, Some(&second), vec![touch(TouchPhase::End)], false, false).unwrap();
        assert_eq!((page, owner, browsed), (count - 1, b, false));
        assert_eq!(draw_frame(b, visit, Some(&second), vec![], true, false),
            Some((count - 2, count, b, true)));
        let _ = draw_frame(b, visit, Some(&second), vec![touch(TouchPhase::Start)], false, false);
        assert!(draw_frame(b, visit, None, vec![], false, false).is_none());
        let (page, count, owner, browsed) =
            draw_frame(b, reentry, Some(&second), vec![touch(TouchPhase::End)], false, false).unwrap();
        assert_eq!((page, owner, browsed), (count - 1, b, false));
    }


    #[test]
    fn w53_quick_chat_real_tray_previews_focused_tail_without_edit_or_send() {
        use crate::bigpicture::{Page, osk::ActivityCursor, osk_prefs::quick_chat::synthetic_snapshot};
        use egui::{Event, RawInput, TouchPhase};

        // Follow the native emote/Quick Chat fixture: one offline demo app
        // per child and an isolated temporary profile, never real settings.
        const CHILD: &str = "AURORA_W53_QUICK_PHRASE_CHILD";
        const DONE: &str = "W53_QUICK_PHRASE_TRAY_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_quick_chat_real_tray_previews_focused_tail_without_edit_or_send");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"]
            {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        let app_ctx = egui::Context::default();
        let mut app = crate::app::SteamApp::new(&eframe::CreationContext::_new_kittest(app_ctx), None);
        assert!(app.demo);
        app.demo = false;
        app.state = client::State::default();
        app.state.steam_id = 41;
        app.state.launch_epoch = 17;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.state.friends.insert(42, model::Relationship::Friend);

        let target = ChatTarget::Friend(42);
        for (scale, size, lang, prefix, first_tail, second_tail) in [
            (1.0, vec2(430.0, 150.0), i18n::Lang::English, "Shared long prefix ".repeat(11), 'X', 'Y'),
            (1.5, vec2(520.0, 240.0), i18n::Lang::English, "Shared long prefix ".repeat(11), 'X', 'Y'),
            (1.5, vec2(520.0, 240.0), i18n::Lang::SimplifiedChinese, "同前缀长短语".repeat(35), '甲', '乙'),
            (1.5, vec2(430.0, 150.0), i18n::Lang::SimplifiedChinese, "同前缀长短语".repeat(35), '甲', '乙'),
        ] {
            i18n::set_language(lang);
            let mut set = synthetic_snapshot(41, 1, "short");
            set.slots[0] = format!("{prefix}{first_tail}");
            set.slots[1] = format!("{prefix}{second_tail}");
            let view = Rect::from_min_size(pos2(20.0, 20.0), size);
            let screen = Rect::from_min_size(Pos2::ZERO, size + vec2(40.0, 40.0));
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts_with(&ctx, false);
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.active = true;
            bp.open(Page::Chat(target), 1.0);
            bp.chat_for = Some(target);
            bp.drafts.bind(41);
            bp.drafts.select(Some(target));
            let original = "fixture draft";
            bp.drafts.text = original.into();
            bp.osk.caret = 4;
            bp.osk.selected_all = true;
            bp.chat_follow = false;
            let scroll_key = format!("chat-{target:?}");
            bp.scroller(&scroll_key).pos = 73.0;
            bp.scroller(&scroll_key).target = 73.0;
            let ((header, slots, _), painted_scale) = fit_slot_layout(view, scale).unwrap();
            if size.x == 520.0 {
                assert_eq!(painted_scale, 1.5, "this projection must retain full manual scale");
            }
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(6), id: egui::TouchId(4), phase,
                pos: slots[2].center(), force: None,
            };
            let page_up = Event::Key { key: egui::Key::PageUp, physical_key: None, pressed: true,
                repeat: false, modifiers: egui::Modifiers::NONE };
            let mut paint = |bp: &mut BigPicture, index, open, back, events: Vec<Event>, expect_preview, tail| {
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut actions = Vec::new();
                let mut drawn = false;
                let mut output = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                    events, focused: true, ..Default::default() }, |ui| {
                    bp.focus.begin(ui, None, false);
                    bp.drafts.observe_reader(ui.ctx(), &app.state, 1, bp.page_focus_epoch, target, true);
                    if back {
                        bp.back(now);
                        bp.drafts.cancel_quick_chat(ui.ctx(), &app.state, target, &mut bp.osk);
                    }
                    if open {
                        let cursor = ActivityCursor::capture(&bp.drafts.text, bp.osk.caret, None, bp.osk.selected_all);
                        bp.chat_emoticon_picker = bp.drafts.begin_quick_chat(ui.ctx(), &app.state,
                            target, set.clone(), cursor, false);
                    }
                    if let Some(index) = index {
                        bp.focus.redirect_direction(slot_id(target, index));
                        let f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                            s: scale, view, pad: 0.0, now, x: false, y: false,
                            lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        drawn = draw(bp, ui, &f, target, &set,
                            view.left(), view.right(), view.bottom(), view.top()).is_some();
                    }
                });
                textures.with_frame(&mut output, |_, out| {
                    let previews: Vec<_> = out.shapes.iter().filter_map(|shape| {
                        let egui::Shape::Text(text) = &shape.shape else { return None; };
                        // An inline phrase can fit on two complete rows. Exclude only
                        // bounded slot text painted in its own aperture; a duplicate or
                        // misplaced full preview must still fail the checks below.
                        let inline_slot = text.galley.job.wrap.max_rows <= 2
                            && slots.iter().enumerate().any(|(i, slot)| {
                                shape.clip_rect == phrase_rect(*slot, painted_scale)
                                    && text.galley.job.text == set.slots[i]
                            });
                        (!inline_slot && !text.galley.elided && text.galley.rows.len() > 1)
                            .then_some((text, shape.clip_rect))
                    }).collect();
                    assert_eq!(previews.len(), if expect_preview { 1 } else { 0 });
                    if let Some((text, clip)) = previews.first() {
                        let expect = &set.slots[index.unwrap()];
                        assert_eq!(&text.galley.job.text, expect);
                        assert!(popup_fully_visible(*clip, header));
                        assert!(slots.iter().all(|slot| !slot.intersect(*clip).is_positive()));
                        assert!(clip.bottom() < view.bottom());
                        let row = text.galley.rows.last().unwrap();
                        assert!(row.text().ends_with(expect.chars().last().unwrap()));
                        let ink_row = row.rect().translate(text.pos.to_vec2());
                        assert_eq!(clip.contains(ink_row.center()), tail);
                    }
                });
                assert!(actions.is_empty());
                assert_eq!(drawn, index.is_some());
                if let Some(index) = index {
                    assert_eq!(bp.focus.current, Some(slot_id(target, index)));
                }
                assert!(!bp.chat_follow);
                let scroll = bp.scroller(&scroll_key);
                assert_eq!((scroll.pos, scroll.target), (73.0, 73.0));
                assert_eq!(bp.drafts.text, original);
                assert_eq!(bp.osk.caret, 4);
                assert!(bp.osk.selected_all);
                assert!(bp.drafts.take_send(41, target, true, false).is_none());
            };
            paint(&mut bp, None, false, false, vec![], false, false);
            paint(&mut bp, Some(0), true, false, vec![], true, true);
            paint(&mut bp, Some(0), false, false, vec![], true, true);
            // A release over another live slot in the same frame must not
            // move the paging owner or displace the newly painted page.
            paint(&mut bp, Some(0), false, false, vec![touch(TouchPhase::Start)], true, true);
            paint(&mut bp, Some(0), false, false, vec![page_up, touch(TouchPhase::End)], true, false);
            paint(&mut bp, Some(0), false, false, vec![], true, false);
            paint(&mut bp, Some(1), false, false, vec![], true, true);
            paint(&mut bp, Some(2), false, false, vec![touch(TouchPhase::Start)], false, false);
            paint(&mut bp, None, false, true, vec![touch(TouchPhase::End)], false, false);
            assert_eq!(bp.page(), Page::Chat(target));
            assert!(!bp.chat_emoticon_picker);
            assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            assert_eq!(bp.drafts.text, original);
        }
        println!("{DONE}");
    }


    #[test]
    fn w53_quick_chat_live_slot_readback_rejects_late_edges_and_accepts_one_fresh_edit() {
        const CHILD: &str = "AURORA_W53_QUICK_SLOT_REVISION_CHILD";
        const DONE: &str = "W53_QUICK_SLOT_REVISION_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let test = format!("{module}::w53_quick_chat_live_slot_readback_rejects_late_edges_and_accepts_one_fresh_edit");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "STEAM_ROOT"]
            {
                child.env(key, home.path());
            }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }

        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        with_quick_chat_replay_fixture(
            || crate::app::SteamApp::new(
                &eframe::CreationContext::_new_kittest(egui::Context::default()), None),
            run_quick_chat_slot_revision_cases,
        );
        println!("{DONE}");
    }

    // Like the frozen chat-history replay fixture, park heavyweight values
    // across a ready await in a pinned heap frame. Build the empty frame
    // before polling so packing, construction and painting do not stack up.
    // No executor, extra thread or test-runner stack override is needed.
    #[inline(never)]
    fn quick_chat_replay_frame<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut value = make();
            std::future::ready(()).await;
            visit(&mut value);
        })
    }

    fn with_quick_chat_replay_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let mut frame = quick_chat_replay_frame(make, visit);
        match frame.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(()) => {}
            Poll::Pending => unreachable!("quick-chat replay has no pending work"),
        }
    }

    #[inline(never)]
    fn run_quick_chat_slot_revision_cases(app: &mut crate::app::SteamApp) {
        assert!(app.demo);
        app.demo = false;
        with_quick_chat_replay_fixture(client::State::default, |fresh| {
            std::mem::swap(&mut app.state, fresh);
        });
        let account = 41;
        let target = ChatTarget::Friend(42);
        app.state.steam_id = account;
        app.state.launch_epoch = 17;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.link = client::Link::Online;
        app.state.friends.insert(42, model::Relationship::Friend);

        let emoji = "\u{1f469}\u{1f3fd}\u{200d}\u{1f680} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
        // A cleared override reads the localized default, not the old phrase
        // or an empty string. Exercise both routes independently.
        for in_game in [false, true] {
            for (replacement, late_touch) in [(emoji, true), ("", false)] {
                with_quick_chat_replay_fixture(BigPicture::default, |bp| {
                    replay_quick_chat_slot_revision_case(
                        app, bp, account, target, emoji, replacement, late_touch, in_game,
                    );
                });
            }
        }

        #[inline(never)]
        fn replay_quick_chat_slot_revision_case(
            app: &mut crate::app::SteamApp,
            bp: &mut BigPicture,
            account: u64,
            target: ChatTarget,
            emoji: &str,
            replacement: &str,
            late_touch: bool,
            in_game: bool,
        ) {
            use crate::bigpicture::{Page, osk::ActivityCursor, osk_prefs::quick_chat::{
                VisitRead, snapshot, visit_fixture::Fixture, visit_snapshot,
            }};
            use egui::{Event, RawInput, TouchPhase};

            let enter = |pressed, repeat| Event::Key {
                key: egui::Key::Enter, physical_key: None, pressed, repeat,
                modifiers: egui::Modifiers::NONE,
            };

            let prefs = Fixture::warm(account);
            let reload = |value| {
                prefs.external_edit(account, value);
                let visit = VisitRead::default();
                assert!(visit_snapshot(account, &visit).is_none());
                prefs.take_load().expect("synthetic owner-local reload")();
                assert_eq!(visit_snapshot(account, &visit), snapshot(account));
                snapshot(account).expect("published synthetic snapshot")
            };
            let before = reload("old synthetic phrase");
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            ui::install_fonts_with(&ctx, false);
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 480.0));
            let view = screen.shrink2(vec2(24.0, 24.0));
            let scale = 1.5;
            let ((_, rects, _), _) = fit_slot_layout(view, scale).unwrap();
            let touch = |phase| Event::Touch {
                device_id: egui::TouchDeviceId(9), id: egui::TouchId(3),
                phase, pos: rects[0].center(), force: None,
            };

            let original = "draft e\u{301} / ";
            bp.active = true;
            bp.open(Page::Chat(target), 1.0);
            bp.surface = if in_game { crate::bigpicture::PictureSurface::Pages }
                else { crate::bigpicture::PictureSurface::Launcher };
            assert_eq!(bp.in_game(), in_game);
            bp.chat_for = Some(target);
            bp.drafts.bind(account);
            bp.drafts.select(Some(target));
            bp.drafts.text = original.into();
            let editor = Id::unique(("bp-osk-chat", target));
            bp.osk.sync_target(editor, original);
            bp.osk.restore_activity_cursor(original,
                ActivityCursor::capture(original, original.chars().count(), None, false));

            let mut paint = |bp: &mut BigPicture, set: &QuickSet, open, back, events: Vec<Event>| {
                let now = 1.0 + ctx.cumulative_frame_nr() as f64 / 60.0;
                let mut actions = Vec::new();
                let mut drawn = false;
                let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(now),
                    events, focused: true, ..Default::default() }, |ui| {
                    let confirm = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    bp.focus.begin(ui, None, confirm);
                    bp.drafts.observe_reader(ui.ctx(), &app.state, 1, bp.page_focus_epoch, target, true);
                    bp.drafts.render_connected(target, true);
                    if back {
                        bp.back(now);
                        bp.drafts.cancel_quick_chat(ui.ctx(), &app.state, target, &mut bp.osk);
                    }
                    if open && let Some(cursor) = bp.osk.activity_cursor(editor, &bp.drafts.text) {
                        bp.chat_emoticon_picker = bp.drafts.begin_quick_chat(ui.ctx(), &app.state,
                            target, set.clone(), cursor, bp.osk.composing());
                        if bp.chat_emoticon_picker {
                            bp.focus.redirect_direction(slot_id(target, 0));
                        }
                    }
                    if bp.chat_emoticon_picker {
                        let f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s: scale, view, pad: 0.0, now, x: false, y: false,
                            lt: false, rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                        drawn = draw(bp, ui, &f, target, set, view.left(), view.right(),
                            view.bottom(), view.top()).is_some();
                    }
                });
                textures.finish(&mut out);
                assert!(actions.is_empty(), "fixture cannot enqueue a send or external action");
                drawn
            };

            assert!(!paint(bp, &before, false, false, vec![]));
            assert!(paint(bp, &before, true, false, vec![]));
            assert!(paint(bp, &before, false, false, vec![]));
            if late_touch {
                assert!(paint(bp, &before, false, false, vec![touch(TouchPhase::Start)]));
            }
            let after = reload(replacement);
            assert_ne!(before, after);
            assert_ne!(before.slots[0], after.slots[0]);
            if replacement.is_empty() {
                assert!(!after.slots[0].is_empty(), "clearing an override restores the default");
            } else {
                assert_eq!(after.slots[0], emoji);
            }
            let late = if late_touch { touch(TouchPhase::End) } else { enter(true, false) };
            // Touch: host still holds the previous paint snapshot, so only the
            // final edit's authoritative reread can reject the release.
            // Keyboard: host already sees the cleared/replaced projection.
            let host_read = if late_touch { &before } else { &after };
            assert_eq!(paint(bp, host_read, false, false, vec![late]), late_touch);
            assert_eq!(bp.drafts.text, original);
            if late_touch {
                assert!(!paint(bp, &after, false, false, vec![]));
            }
            assert!(!paint(bp, &after, false, true, vec![enter(false, false)]));
            assert_eq!(bp.page(), Page::Chat(target));
            assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            assert_eq!(bp.osk.caret, original.chars().count());

            for _ in 0..3 {
                assert!(!paint(bp, &after, false, false, vec![]));
            }
            // Opening while native IME owns a Pinyin preedit must leave the
            // composer undisturbed, not turn an old confirmation into a pick.
            bp.drafts.system_preedit(true);
            assert!(!paint(bp, &after, true, false, vec![enter(true, false)]));
            assert_eq!(bp.drafts.text, original);
            bp.drafts.system_preedit(false);
            assert!(!paint(bp, &after, false, false, vec![enter(false, false)]));

            assert!(paint(bp, &after, true, false, vec![]));
            assert!(paint(bp, &after, false, false, vec![]));
            // A terminal from the old composition must not convert this
            // confirm to a phrase edit, and holding Enter cannot retry it.
            assert!(paint(bp, &after, false, false, vec![
                Event::Ime(egui::ImeEvent::Commit("旧组合".into())), enter(true, false),
            ]));
            assert_eq!(bp.drafts.text, original);
            assert!(paint(bp, &after, false, false, vec![enter(true, true)]));
            assert_eq!(bp.drafts.text, original);
            assert!(paint(bp, &after, false, false, vec![enter(false, false)]));
            assert!(paint(bp, &after, false, false, vec![enter(true, false)]));
            let expected = format!("{original}{}", after.slots[0]);
            assert_eq!(bp.drafts.text, expected);
            assert!(!bp.chat_emoticon_picker);
            assert_eq!(bp.focus.current, Some(super::super::chat_input_id()));
            assert!(!paint(bp, &after, false, false, vec![enter(true, true)]));
            assert_eq!(bp.drafts.text, expected);
            assert!(bp.drafts.take_send(account, target, true, false).is_none());
        }
    }

    #[test]
    fn composer_buttons_and_eight_slots_fit_at_scale() {
        for span in [100.0, 250.0, 500.0] {
            let (quick, emo, gap) = split_picker_width(span, 130.0, 160.0, 10.0);
            assert!(quick > 0.0 && emo > 0.0 && (quick + emo + gap - span).abs() < 0.01);
        }
        assert_eq!(split_picker_width(100.0, 0.0, 80.0, 10.0), (0.0, 100.0, 0.0));
        for (width, height, scale) in [(1000.0, 400.0, 1.42), (510.0, 190.0, 1.5),
            (300.0, 600.0, 1.0)] {
            let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height));
            let (_, slots, _) = slot_layout(bounds, scale).unwrap();
            assert_eq!(slots.len(), 8);
            for (i, rect) in slots.iter().enumerate() {
                assert_eq!(rect.intersect(bounds), *rect);
                assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(slots[..i].iter().all(|other| !other.intersect(*rect).is_positive()));
            }
        }
    }
}
