//! Native Properties artwork previews and source-scoped button gestures.
use super::super::*;
use super::binding;
use crate::builtin::library::{choose_custom_art, clear_custom_art, custom_art};
use crate::local_art::{
    ChangeError, ChangeFeedback, ChangeOperation, ChangeStatus, is_registered_uri,
};

type Receipt = Option<(ChangeOperation, ChangeStatus)>;

fn contain(bounds: Rect, size: Vec2) -> Option<Rect> {
    if !bounds.is_positive()
        || !bounds.min.is_finite()
        || !bounds.max.is_finite()
        || !size.x.is_finite()
        || !size.y.is_finite()
        || size.x <= 0.0
        || size.y <= 0.0
    {
        return None;
    }
    let scale = (bounds.width() / size.x).min(bounds.height() / size.y);
    let fitted = size * scale;
    if !fitted.x.is_finite() || !fitted.y.is_finite() || fitted.x <= 0.0 || fitted.y <= 0.0 {
        return None;
    }
    Some(Align2::CENTER_CENTER.align_size_within_rect(fitted, bounds))
}

fn is_pending(receipt: Receipt) -> bool {
    receipt.is_some_and(|(_, state)| state == ChangeStatus::Pending)
}

fn known_custom(uri: Option<&str>) -> bool {
    uri.is_some_and(is_registered_uri)
}

fn focus_change_after_reset(available: bool, pending: bool, custom: bool, focused: bool) -> bool {
    available && !pending && !custom && focused
}

fn receipt_label(
    receipt: Receipt,
    applied_to_current: bool,
    preview_drawn: bool,
) -> Option<&'static str> {
    match receipt {
        Some((_, ChangeStatus::Pending)) => Some(t!("Saving…")),
        Some((ChangeOperation::Import, ChangeStatus::Applied))
            if applied_to_current && preview_drawn =>
        {
            Some(t!("Artwork saved"))
        }
        Some((ChangeOperation::Reset, ChangeStatus::Applied)) if applied_to_current => {
            Some(t!("Default artwork restored"))
        }
        Some((_, ChangeStatus::Applied)) => None,
        Some((_, ChangeStatus::Failed(error))) => Some(match error {
            ChangeError::InvalidImage => t!("Invalid or unsupported image"),
            ChangeError::Source => t!("Could not read the selected image"),
            ChangeError::Storage => t!("Could not save artwork changes"),
            ChangeError::Incomplete => t!("Artwork changed, but cleanup failed"),
            ChangeError::Readback => t!("Could not verify the artwork change"),
            ChangeError::Busy => t!("Busy, try again"),
            ChangeError::Unavailable => t!("Unavailable"),
            ChangeError::Superseded => t!("Replaced by a newer action"),
        }),
        None => None,
    }
}

fn draw_preview(
    ui: &Ui,
    bounds: Rect,
    clip: Rect,
    uri: Option<&str>,
    pending: bool,
    card: bool,
    s: f32,
) -> bool {
    let visible = bounds.intersect(clip).intersect(ui.clip_rect());
    if !visible.is_positive() {
        return false;
    }
    let painter = ui.painter().with_clip_rect(visible);
    let (corner, fill) = if card {
        (primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6)
    } else {
        (CornerRadius::ZERO, SpPalette::GREYNEUTRAL_5)
    };
    painter.rect_filled(bounds, corner, fill);
    if let Some((texture, target)) = uri
        .filter(|uri| is_registered_uri(uri))
        .and_then(|uri| w::load_contained_texture(ui, uri, bounds.size()))
        .and_then(|texture| contain(bounds, texture.size).map(|target| (texture, target)))
        && target.intersect(visible).is_positive()
        && uri.is_some_and(is_registered_uri)
    {
        painter.image(
            texture.id,
            target,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        return visible.contains(bounds.min) && visible.contains(bounds.max);
    }
    let message = if pending {
        t!("Saving…")
    } else {
        t!("Preview unavailable")
    };
    painter.text(
        bounds.center(),
        Align2::CENTER_CENTER,
        message,
        egui::FontId::proportional(11.0 * s),
        Color32::WHITE,
    );
    false
}

#[allow(clippy::too_many_arguments)]
pub(in crate::bigpicture) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    app: AppId,
    owner: Option<model::SteamId>,
    has_inline_confirm: bool,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    s: f32,
    odin_body: bool,
    card_gap: f32,
    row_h: f32,
    card_detail_h: f32,
    sort_available: bool,
    sort_blocks_art: bool,
) -> f32 {
    let binding = binding(bp, owner, f.app.state.launch_epoch).filter(|scope| {
        scope.0 == f.app.state.steam_id
            && scope.2 == app
            && bp.active
            && bp.is_steam_skin()
            && !bp.in_game()
            && !f.app.exiting
            && !f.app.demo
    });
    let mut feedback = ChangeFeedback::begin(ui.ctx(), binding);
    let available = binding.is_some()
        && !sort_blocks_art
        && !bp.pin_modal_open()
        && !bp.is_lock_screen_active()
        && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open()
        && !bp.is_surface_pin_restricted(
            crate::bigpicture::system::family_pin::RestrictedSurface::Settings,
        )
        && !bp.launch_modal_owns_input()
        && ui.is_visible()
        && ui.opacity() >= 0.99
        && !ui.ctx().will_discard()
        && property_view_clear(bp, ui, app, has_inline_confirm);
    let mut first = !sort_available && available;
    let row_height = if odin_body { card_detail_h } else { row_h };
    let row_step = row_height + if odin_body { card_gap } else { 0.0 };

    for (kind, label) in [
        ("capsule", t!("Custom cover")),
        ("hero", t!("Custom background")),
        ("logo", t!("Custom logo")),
    ] {
        // Read status before the source. Pending deliberately shows neither
        // the old custom source nor a default pretending to have been restored.
        let receipt = feedback.as_ref().and_then(|view| view.status(kind));
        let pending = is_pending(receipt);
        let custom = binding.and_then(|_| custom_art(app, kind));
        let preview =
            Rect::from_min_size(pos2(left, y), vec2((width * 0.34).min(214.0 * s), 58.0 * s));
        let default;
        let uri = if pending {
            None
        } else if let Some(uri) = custom.as_deref() {
            Some(uri) // A corrupt/unregistered custom source never falls back to a default.
        } else {
            default = match kind {
                "capsule" => model::art::capsule(app),
                "hero" => model::art::hero(app),
                _ => model::art::logo(app),
            };
            Some(default.as_str())
        };
        let preview_drawn = draw_preview(ui, preview, clip, uri, pending, odin_body, s);
        y += if odin_body {
            58.0 * s + card_gap
        } else {
            62.0 * s
        };

        let change_id = Id::unique(("bp-game-change-art", app, kind));
        let reset_id = Id::unique(("bp-game-reset-art", app, kind));
        let scope = binding.filter(|_| available && !pending).map(|binding| {
            Id::unique((
                "w52-properties-art-activation",
                binding,
                kind,
                custom.as_deref(),
            ))
        });
        let reset_enabled = known_custom(custom.as_deref());
        let applied_to_current = receipt.is_some_and(|(_, status)| status == ChangeStatus::Applied)
            && feedback
                .as_ref()
                .is_some_and(|view| view.applied_matches_preview(kind, custom.as_deref()));
        let reason = if sort_blocks_art {
            None
        } else {
            receipt_label(receipt, applied_to_current, preview_drawn)
                .or_else(|| (!available).then(|| t!("Unavailable")))
                .or_else(|| (preview_drawn && custom.is_none()).then(|| t!("Default")))
        };

        let draw_row = |ui: &mut Ui,
                        focus: &mut Focus,
                        row_id: Id,
                        r: Rect,
                        row_scope: Option<Id>,
                        title: &str,
                        subtitle: Option<&str>,
                        button: &str,
                        classic_icon: &str,
                        classic_value: &str| {
            guarded_complete_property_row(ui, focus, row_id, r, clip, row_scope, |ui, focus| {
                if row_scope.is_none() {
                    // Keep the already focused pending row, never add a new
                    // focus target while its operation owns input.
                    let focused = available
                        && pending
                        && focus.current == Some(row_id)
                        && focus.item(ui, row_id, r, clip, Place::Page).focused;
                    if focused {
                        focus.hide_ring();
                    }
                    record_qa_focus_label(row_id, r, clip, focused, title);
                    paint_properties_action_face(
                        ui, r, clip, title, subtitle, button, false, focused, false, odin_body, s,
                    );
                    false
                } else if odin_body {
                    paint_properties_card_action(
                        ui,
                        focus,
                        row_id,
                        r,
                        clip,
                        title,
                        subtitle,
                        Some(button),
                        false,
                        s,
                    )
                } else {
                    primitives::sp_row_action(
                        ui,
                        focus,
                        row_id,
                        r,
                        clip,
                        title,
                        if row_id == change_id {
                            subtitle.or(Some(classic_icon))
                        } else {
                            Some(classic_icon)
                        },
                        Some(classic_value),
                        false,
                        s,
                    )
                    .activated
                }
            })
        };

        if first {
            bp.preferred = Some(change_id);
            first = false;
        }
        if focus_change_after_reset(
            available,
            pending,
            reset_enabled,
            bp.focus.current == Some(reset_id),
        ) {
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.take_press();
            bp.preferred = Some(change_id);
            if let Some(view) = feedback.as_mut() {
                view.take_applied_reset(kind);
            }
        }

        let change = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
        y += row_step;
        if draw_row(
            ui,
            &mut bp.focus,
            change_id,
            change,
            scope,
            label,
            reason,
            t!("Change"),
            icons::IMAGE,
            t!("Change"),
        ) && custom_art(app, kind) == custom
            && let Some(view) = feedback.as_mut()
        {
            match choose_custom_art(ui.ctx(), app, kind) {
                Ok(None) => {} // Cancelled picker never queues a write.
                Ok(Some(receipt)) => view.record(kind, ChangeOperation::Import, Ok(receipt)),
                Err(error) => view.record(kind, ChangeOperation::Import, Err(error)),
            }
        }

        // Always reserve the same row. A source arriving/disappearing may
        // enable/disable Reset but must not move later art actions.
        let reset = Rect::from_min_size(pos2(left, y), vec2(width, row_height));
        y += row_step;
        let reset_scope = scope.filter(|_| reset_enabled);
        if draw_row(
            ui,
            &mut bp.focus,
            reset_id,
            reset,
            reset_scope,
            t!("Reset to defaults"),
            Some(label),
            t!("Reset"),
            icons::RESTORE,
            label,
        ) && custom_art(app, kind) == custom
            && let Some(view) = feedback.as_mut()
            && !is_pending(view.status(kind))
        {
            view.record(
                kind,
                ChangeOperation::Reset,
                clear_custom_art(ui.ctx(), app, kind),
            );
        }
    }
    if let Some(feedback) = feedback {
        feedback.save(ui.ctx());
    }
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extreme_artwork_keeps_the_entire_source_within_its_preview() {
        let bounds = Rect::from_min_size(pos2(5.0, 20.0), vec2(214.0, 58.0));
        for source in [
            vec2(4096.0, 1.0),
            vec2(1.0, 4096.0),
            vec2(400.0, 180.0),
            vec2(1.0, 1.0),
        ] {
            let target = contain(bounds, source).unwrap();
            assert!(bounds.expand(0.001).contains(target.min));
            assert!(bounds.expand(0.001).contains(target.max));
            assert!((target.center() - bounds.center()).length() < 0.001);
            let x_scale = target.width() / source.x;
            let y_scale = target.height() / source.y;
            assert!((x_scale - y_scale).abs() < 0.001);
        }
        for source in [
            vec2(0.0, 4.0),
            vec2(4.0, f32::NAN),
            vec2(f32::INFINITY, 1.0),
        ] {
            assert_eq!(contain(bounds, source), None);
        }
    }

    #[test]
    fn import_success_requires_matching_readback_and_a_painted_preview() {
        let imported = Some((ChangeOperation::Import, ChangeStatus::Applied));
        let reset = Some((ChangeOperation::Reset, ChangeStatus::Applied));
        assert_eq!(
            receipt_label(imported, true, true),
            Some(t!("Artwork saved"))
        );
        assert_eq!(receipt_label(imported, true, false), None);
        assert_eq!(receipt_label(imported, false, true), None);
        assert_eq!(
            receipt_label(reset, true, false),
            Some(t!("Default artwork restored"))
        );
        assert_eq!(receipt_label(reset, false, true), None);
    }

    #[test]
    fn disappearing_reset_returns_only_its_own_focus_and_only_after_pending() {
        assert!(focus_change_after_reset(true, false, false, true));
        for (available, pending, custom, focused) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, true, true),
            (true, false, false, false),
        ] {
            assert!(!focus_change_after_reset(
                available, pending, custom, focused
            ));
        }
    }
}
