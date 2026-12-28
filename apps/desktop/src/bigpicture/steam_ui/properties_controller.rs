{
    use crate::bigpicture::settings::property_input::{self, PropertyInputPolicy};
    use super::controller::controller_calibration_paint::controller_deep_bridge::{
        property_connection_status, property_family_readout_policy,
    };

    let policy_access = has_manage_snapshot && id != 0 && !f.app.demo
        && property_preference_epoch(properties_owner, f.app.state.steam_id, f.app.state.launch_epoch).is_some();
    let settings = policy_access.then(client::controller_settings);
    let override_mode = settings.as_ref().and_then(|config| {
        let mode = client::app_controller(id);
        let configured = config.app_overrides.get(&id).copied().unwrap_or(0);
        verified_steam_input_mode(configured, mode)
    });
    let policy = PropertyInputPolicy::from_raw(override_mode);
    let origin = Id::unique(("bp-manage-controller", id));
    let live = crate::bigpicture::controller_property_account(&f.app.state)
        .filter(|(owner, _)| properties_owner == Some(*owner) && !f.app.demo);
    let frame = ui.ctx().cumulative_frame_nr();
    let current_inputs = !focus_rebased && !retired_dropdown && !controller_handoff
        && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
    // A child navigation needs the same live parent that can issue its return
    // ticket. An unscoped open would enter the child without an exact B target.
    let configurator_available = policy_access && live.is_some() && preference_key.is_some();
    let link_scope = preference_key.filter(|_| configurator_available && current_inputs
        && !ui.ctx().will_discard());
    let mut restoring_outer = false;
    let mut configuration_activated = false;
    if odin_body {
        let body_ink = SpPalette::GREYNEUTRAL_12;
        let help_rect = Rect::from_min_size(pos2(left, y), vec2(width, 29.0 * s));
        let help_clip = clip.intersect(help_rect);
        if help_clip.is_positive() {
            let painter = ui.painter().with_clip_rect(help_clip);
            paint::line(&painter, help_rect.left_center(), Align2::LEFT_CENTER,
                t!("In-game layout support depends on the game and launch method."),
                w::font(14.0 * s), body_ink, width);
        }
        y = help_rect.bottom();
        let config_label = t!("Controller settings");
        let config_rect = Rect::from_min_size(pos2(left, y), vec2(width, 30.0 * s));
        let link_font = w::font(14.0 * s);
        let link_w = paint::text_width(ui.painter(), config_label, link_font.clone()) + 12.0 * s;
        let link = Rect::from_min_size(config_rect.min, vec2(link_w.min(width), config_rect.height()));
        restoring_outer = bp.controller_property_link_geometry(live, id, origin, frame, link,
            clip.intersect(ui.clip_rect()));
        configuration_activated = guarded_complete_property_row(
            ui, &mut bp.focus, origin, link, clip,
            link_scope.filter(|_| !restoring_outer),
            |ui, focus| {
                let hit = focus.item(ui, origin, link, clip, Place::Page);
                record_qa_focus_label(origin, link, clip, hit.focused, config_label);
                let link_clip = clip.intersect(link).intersect(ui.clip_rect());
                if link_clip.is_positive() {
                    let painter = ui.painter().with_clip_rect(link_clip);
                    let ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { body_ink };
                    if configurator_available {
                        paint::line(&painter, link.left_center(), Align2::LEFT_CENTER,
                            config_label, link_font, ink, link.width());
                        let underline = link.center().y + 8.0 * s;
                        painter.line_segment(
                            [pos2(link.left(), underline), pos2((link.right() - 12.0 * s).max(link.left()), underline)],
                            Stroke::new(s, ink),
                        );
                    } else {
                        paint::line(
                            &ui.painter().with_clip_rect(clip.intersect(config_rect)),
                            config_rect.left_center(), Align2::LEFT_CENTER,
                            &format!("{config_label} · {}", t!("Not verified")),
                            link_font, body_ink, config_rect.width(),
                        );
                    }
                }
                if configurator_available && let Some(resp) = hit.response {
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                hit.activated
            },
        );
        y = config_rect.bottom();
    } else {
        let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
        primitives::sp_section_header(ui.painter(), hdr, t!("Controller"), s);
        y = hdr.bottom() + 4.0 * s;
    }

    let ctrl_label = policy.label();
    let override_title = format!("{name} · {}", t!("Steam Input"));
    let restart = if i18n::language() == i18n::Lang::SimplifiedChinese {
        "重启游戏后生效"
    } else {
        t!("Changes apply when the game restarts.")
    };
    let steam_input_id = Id::unique(("bp-props-steam-input", id));
    bp.preferred = Some(steam_input_id);
    let h = if odin_body { card_detail_h } else { row_h };
    let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
    y += h + if odin_body { card_gap } else { 0.0 };
    let reason = if !policy_access || policy == PropertyInputPolicy::Unknown {
        Some(t!("Not verified"))
    } else if !language_write_ready {
        Some(t!("Busy"))
    } else if preference_key.is_none() {
        Some(t!("Unavailable"))
    } else {
        None
    };
    let input_scope = preference_key.filter(|_| reason.is_none() && current_inputs && !restoring_outer)
        .map(|key| key.with(override_mode));
    let steam_input_act = guarded_complete_property_row(ui, &mut bp.focus, steam_input_id,
        r, clip, input_scope, |ui, focus| {
        if let Some(reason) = reason {
            paint_readonly_property_preference(ui, focus, steam_input_id, r, clip, false, |ui, focus| {
                paint_properties_card_dropdown(ui, focus, steam_input_id, r, clip,
                    &override_title, Some(reason), ctrl_label, s);
            });
            false
        } else if odin_body {
            paint_properties_card_dropdown(ui, focus, steam_input_id, r, clip,
                &override_title, Some(restart), ctrl_label, s)
        } else {
            primitives::sp_row_action(ui, focus, steam_input_id, r, clip,
                &override_title, Some(restart), Some(ctrl_label), false, s).activated
        }
    });
    if steam_input_act {
        active_dropdown = Some(PropertiesDropdownKind::SteamInput);
        ui.ctx().request_repaint();
    }

    let globals = settings.as_ref().map(|v| &v.families);
    let connections = if policy_access {
        let pads = bp.pads;
        let (observed, settled) = bp.settings.observe_controllers(pads, ui.ctx());
        // The ordinary sampler already schedules its reconnect burst. Once
        // stable, a same-count device swap still needs a new render to reach
        // that sampler's existing 3s stale check even with no user input.
        if settled {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(3_100));
        }
        property_connection_status(Some((observed, settled)))
    } else {
        property_connection_status(None)
    };

    // One status panel, separate configured policy and observed connection.
    // Scanned device names, paths and IDs are deliberately not UI data.
    let status_title = format!("{} · {}", t!("Steam Input"), t!("Status"));
    let indent = if odin_body { (20.0 * s).min(width * 0.08) } else { 0.0 };
    let matrix_w = (width - indent).max(0.0);
    let heading = Rect::from_min_size(pos2(left + indent, y), vec2(matrix_w, 29.0 * s));
    let heading_clip = clip.intersect(heading);
    if heading_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(heading_clip);
        paint::line(&painter, heading.left_center(), Align2::LEFT_CENTER, &status_title,
            w::font(14.0 * s), SpPalette::GREYNEUTRAL_12, matrix_w);
    }
    y = heading.bottom();
    let rows = [
        t!("Xbox"), t!("PlayStation"), t!("Switch Pro"), t!("Generic"),
    ];
    let row = 30.0 * s;
    let panel = Rect::from_min_size(pos2(left + indent, y), vec2(matrix_w, 4.0 * row + 5.0 * s));
    let panel_clip = clip.intersect(panel);
    if panel_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(panel_clip);
        painter.rect_filled(panel, primitives::corner_radius(2.0 * s), Color32::from_rgb(32, 35, 39));
        let pad = (30.0 * s).min(matrix_w * 0.08);
        let family_x = panel.left() + pad;
        let policy_x = panel.left() + (178.0 * s).min(matrix_w * 0.38);
        let connection_x = panel.left() + (0.74 * matrix_w).min(matrix_w - pad);
        for (i, ((label, family), count)) in rows.into_iter()
            .zip(property_input::PROPERTY_INPUT_FAMILIES).zip(connections).enumerate()
        {
            let cy = panel.top() + 2.0 * s + (i as f32 + 0.5) * row;
            let policy_label = property_family_readout_policy(policy).family_label(family, globals);
            let connection = match count {
                Some(0) => t!("Disconnected").to_string(),
                Some(1) => t!("Connected").to_string(),
                Some(n) => format!("{} ({n})", t!("Connected")),
                None => t!("Not verified").to_string(),
            };
            if count.is_some_and(|n| n > 0) {
                painter.circle_filled(pos2(family_x - 12.0 * s, cy), 3.5 * s,
                    Color32::from_rgb(55, 131, 211));
            }
            paint::line(&painter, pos2(family_x, cy), Align2::LEFT_CENTER, label, w::font(14.0 * s),
                SpPalette::GREYNEUTRAL_12, (policy_x - family_x - 8.0 * s).max(1.0));
            paint::line(&painter, pos2(policy_x, cy), Align2::LEFT_CENTER, &policy_label, w::font(14.0 * s),
                SpPalette::FIELD_LABEL, (connection_x - policy_x - 8.0 * s).max(1.0));
            paint::line(&painter, pos2(connection_x, cy), Align2::LEFT_CENTER, &connection, w::font(14.0 * s),
                SpPalette::GREYNEUTRAL_12, (panel.right() - connection_x - 8.0 * s).max(1.0));
        }
    }
    y = panel.bottom() + if odin_body { card_gap } else { 6.0 * s };


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && id != 0 && f.app.state.steam_id != 0 && owned.as_ref().is_some_and(|a| !a.is_dlc()) {
        use crate::bigpicture::settings::game_input;
        use client::pads::emulation::FaceButtonLayout;
        let busy = op_busy || running || launch_pending || f.app.state.launching == Some(id);
        let (target_value, target_detail) = game_input::virtual_target_property_readout(id);
        let target_act = if busy {
            let h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h;
            paint_locked_property(ui, &mut bp.focus, Id::unique(("properties-controller-target", id)),
                r, clip, t!("Virtual controller target"), t!("Busy"), odin_body, s);
            false
        } else if odin_body {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_single_h));
            y += card_single_h;
            paint_properties_card_dropdown(
                ui, &mut bp.focus, Id::unique(("properties-controller-target", id)), r, clip,
                t!("Virtual controller target"), None, target_value, s,
            )
        } else {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            y += row_h;
            primitives::sp_row_action(ui, &mut bp.focus, Id::unique(("properties-controller-target", id)),
                r, clip, t!("Virtual controller target"),
                None, Some(target_value), false, s).activated
        };
        // The target ID, capabilities and failure text are not an action or a
        // narrow dropdown value. Measure every wrapped row, even when scrolled
        // off-screen, so the next control and content height follow the text.
        let detail_pad = (12.0 * s).min(width * 0.08);
        let detail_w = (width - 2.0 * detail_pad).max(1.0);
        let detail_ink = SpPalette::GREYNEUTRAL_12;
        let detail_galley = game_input::layout_target_property_detail(ui.painter(), target_detail, s, detail_w);
        let detail_rect = Rect::from_min_size(pos2(left + detail_pad, y + 4.0 * s),
            vec2(detail_w, detail_galley.size().y));
        let detail_clip = clip.intersect(detail_rect);
        if detail_clip.is_positive() {
            ui.painter().with_clip_rect(detail_clip).galley(detail_rect.min, detail_galley, detail_ink);
        }
        y = detail_rect.bottom() + if odin_body { card_gap } else { 6.0 * s };
        if target_act && !busy {
            let before = game_input::per_game_virtual_target_override(id);
            if game_input::cycle_virtual_target_with_global(id,1) == before {
                f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
            }
            ui.ctx().request_repaint();
        }
        let face = game_input::virtual_face_layout(id);
        let override_face = client::device_emulation::effective_policy(id).face_layout.is_some();
        let face_act = if busy {
            let h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h + if odin_body { card_gap } else { 0.0 };
            paint_locked_property(ui, &mut bp.focus, Id::unique(("properties-controller-face", id)),
                r, clip, t!("Controller button labels"), t!("Busy"), odin_body, s);
            false
        } else if odin_body {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
            y += card_detail_h + card_gap;
            paint_properties_card_dropdown(
                ui, &mut bp.focus, Id::unique(("properties-controller-face", id)), r, clip,
                t!("Controller button labels"),
                override_face.then(|| t!("Per-game override")),
                game_input::effective_game_face_label(id), s,
            )
        } else {
            let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            y += row_h;
            primitives::sp_row_action(ui, &mut bp.focus, Id::unique(("properties-controller-face", id)),
                r, clip, t!("Controller button labels"),
                override_face.then(|| t!("Per-game override")), Some(game_input::effective_game_face_label(id)), false, s).activated
        };
        if face_act && !busy {
            if override_face {
                open_device_preferences(bp, ui, f.app.state.steam_id, id, DeviceTarget::Face, f.now);
            } else {
                let next = match face { FaceButtonLayout::XboxABXY => FaceButtonLayout::NintendoABXY,
                    FaceButtonLayout::NintendoABXY => FaceButtonLayout::XboxABXY };
                if !game_input::set_virtual_face_layout(id,next) {
                    f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
                }
                ui.ctx().request_repaint();
            }
        }
    }

    if !odin_body {
        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        y += row_h;
        restoring_outer = bp.controller_property_link_geometry(live, id, origin, frame, r,
            clip.intersect(ui.clip_rect()));
        configuration_activated = guarded_complete_property_row(
            ui, &mut bp.focus, origin, r, clip, link_scope.filter(|_| !restoring_outer),
            |ui, focus| primitives::sp_row_action(ui, focus, origin, r, clip, t!("Controller settings"),
                (!configurator_available).then(|| t!("Not verified")), None, false, s).activated,
        );
    }
    if restoring_outer {
        bp.preferred = Some(origin);
        bp.focus.take_press();
    } else if configuration_activated && ui.is_enabled() && !ui.ctx().will_discard()
        && let Some(live) = live.filter(|_| link_scope.is_some())
    {
        bp.open_controller_from_properties(id, Some(live), origin, f.now);
    }
}
