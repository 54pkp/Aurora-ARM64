//! Owner-local phrase chooser for the real friend and group composers.
//! Shares the existing picker Back/input owner; no command or input injection.
use super::*;
use crate::bigpicture::osk_prefs::quick_chat::QuickSet;

pub(super) fn button_id(target: ChatTarget) -> Id {
    Id::unique(("bp-chat-quick-entry", target))
}

pub(super) fn slot_id(target: ChatTarget, index: usize) -> Id {
    Id::unique(("bp-chat-quick-slot", target, index))
}

pub(super) fn owns_focus(target: ChatTarget, current: Option<Id>) -> bool {
    (0..=8).any(|i| current == Some(slot_id(target, i)))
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

fn slot_layout(bounds: Rect, s: f32) -> Option<(Rect, Vec<Rect>)> {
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
        return Some((header, slots));
    }
    None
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
    if !active || (first && !bp.drafts.observe_quick_chat(&ctx, &f.app.state, target, set)) {
        return None;
    }
    let bounds = Rect::from_min_max(pos2(left, top), pos2(right, bottom))
        .intersect(ui.clip_rect()).intersect(f.view);
    let (header, slots) = slot_layout(bounds, f.s)?;
    let p = ui.painter().with_clip_rect(bounds);
    let palette = super::super::steam_skin::SpPalette::GREYNEUTRAL_4;
    p.rect_filled(Rect::from_min_max(header.min, pos2(bounds.right(), bounds.bottom())),
        egui::CornerRadius::ZERO, palette);
    let undo = bp.drafts.quick_chat_can_undo(&ctx);
    let undo_width = if undo { (100.0 * f.s).min(header.width() * 0.4) } else { 0.0 };
    paint::line(&p, pos2(header.left() + 12.0 * f.s, header.center().y), Align2::LEFT_CENTER,
        t!("Quick Chat"), w::font_bold(17.0 * f.s),
        super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
        (header.width() - undo_width - 24.0 * f.s).max(1.0));
    if !owns_focus(target, bp.focus.current)
        || (!undo && bp.focus.current == Some(slot_id(target, 8))) {
        bp.focus.redirect_direction(slot_id(target, 0));
    }
    let armed = first && bp.drafts.quick_chat_armed(frame)
        && bp.drafts.accepts_picker_edge(target, frame);
    let mut selected = None;
    let undo_rect = Rect::from_min_size(pos2(header.right() - undo_width, header.top()),
        vec2(undo_width, header.height()));
    for (index, rect, label, enabled) in slots.iter().copied().enumerate()
        .map(|(i, rect)| (i, rect, set.slots[i].as_str(), bp.drafts.quick_chat_fits(i)))
        .chain(undo.then_some((8, undo_rect, t!("Undo"), true))) {
        let visible = rect.is_positive() && rect.intersect(bounds) == rect;
        if !visible { continue; }
        let hit = bp.focus.item(ui, slot_id(target, index), rect, bounds, Place::Page);
        let (bg, fg) = if hit.focused {
            (super::super::steam_skin::SpPalette::HIGH_EMPHASIS,
                super::super::steam_skin::SpPalette::FOCUS_INK)
        } else {
            (super::super::steam_skin::SpPalette::GREYNEUTRAL_7,
                super::super::steam_skin::SpPalette::HIGH_EMPHASIS)
        };
        p.rect_filled(rect, paint::radius(2.0 * f.s), bg);
        let left = rect.left() + 10.0 * f.s;
        let indent = if index < 8 {
            // The slot ordinal is stable, while its phrase is private and
            // painted only here (not a text-bearing widget/accessibility ID).
            paint::line(&p, pos2(left, rect.center().y), Align2::LEFT_CENTER,
                &(index + 1).to_string(), w::font_bold(13.0 * f.s), fg, 24.0 * f.s);
            28.0 * f.s
        } else { 0.0 };
        paint::line(&p, pos2(left + indent, rect.center().y), Align2::LEFT_CENTER,
            label, w::font_semibold(15.0 * f.s), if enabled { fg } else { fg.gamma_multiply(0.48) },
            (rect.right() - left - indent - 8.0 * f.s).max(1.0));
        if armed && enabled && hit.activated && selected.is_none() { selected = Some(index); }
    }
    if let Some(index) = selected {
        if bp.drafts.apply_quick_chat(&ctx, &f.app.state, target, set, index, &mut bp.osk) {
            bp.chat_emoticon_picker = false;
            bp.focus.redirect_direction(super::chat_input_id());
            ctx.request_repaint();
        }
    }
    Some(bottom - header.top() + 6.0 * f.s)
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let (_, slots) = slot_layout(bounds, scale).unwrap();
            assert_eq!(slots.len(), 8);
            for (i, rect) in slots.iter().enumerate() {
                assert_eq!(rect.intersect(bounds), *rect);
                assert!(rect.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(slots[..i].iter().all(|other| !other.intersect(*rect).is_positive()));
            }
        }
    }
}
