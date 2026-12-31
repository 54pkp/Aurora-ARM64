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

fn paint_phrase(p: &egui::Painter, rect: Rect, phrase: &str, font: egui::FontId, color: egui::Color32) {
    if !rect.is_positive() { return; }
    // Configured phrases are private text, even if they happen to equal a
    // public control label accepted by the generic QA paint recorder.
    let galley = phrase_galley(p, rect, phrase, font, color);
    let origin = pos2(rect.left(), rect.center().y - galley.size().y * 0.5) - galley.rect.min.to_vec2();
    p.with_clip_rect(rect).galley(origin, galley, color);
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

fn picked_slot(current: Option<Id>, id: Id, activated: bool, stable: bool) -> bool {
    stable && activated && current == Some(id)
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
    let forget = || ctx.data_mut(|d| { d.remove::<PaintedSlots>(key); });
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
    let heading = if fits.contains(&true) { t!("Quick Chat") } else { t!("Character limit") };
    paint::line(&p, pos2(header.left() + 12.0 * s, header.center().y), Align2::LEFT_CENTER,
        heading, w::font_bold(17.0 * s),
        super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
        (header.width() - undo_width - 24.0 * s).max(1.0));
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
    let mut tap = if stable { prior.map_or_else(VisibleTap::default, |previous| previous.tap) }
        else { VisibleTap::default() };
    // Moving a finger retires its tap; Quick Chat has no swipe paging.
    let (released, native_drag) = if stable { tap.cell_gesture(ui, &targets) } else { (None, false) };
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
            paint_phrase(&p, phrase_rect(rect, s), label, w::font_semibold(15.0 * s), fg);
        } else {
            paint::line(&p, rect.center(), Align2::CENTER_CENTER, label, w::font_semibold(15.0 * s),
                fg, (rect.width() - 16.0 * s).max(1.0));
        }
        if picked_slot(current, id, enabled && (activated || native_target == Some(id)), stable) {
            selected = Some(index);
        }
    }
    if let Some(index) = selected {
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
        ctx.data_mut(|d| d.insert_temp(key, PaintedSlots { scope, frame, painted, focus, tap }));
    }
    Some(bottom - header.top() + 6.0 * s)
}

#[cfg(test)]
mod tests {
    use crate::test_textures::FrameTextures;
    use super::*;
    use egui::Pos2;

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
