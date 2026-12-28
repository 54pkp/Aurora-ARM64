{
    use crate::bigpicture::settings::property_input::PropertyInputPolicy;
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
        let help = ui.painter().layout(t!("In-game layout support depends on the game and launch method.").to_owned(),
            w::font(14.0 * s), body_ink, width.max(1.0));
        let help_h = (29.0 * s).max(help.size().y + 8.0 * s);
        let help_rect = Rect::from_min_size(pos2(left, y), vec2(width, help_h));
        let help_clip = clip.intersect(help_rect);
        if help_clip.is_positive() {
            let painter = ui.painter().with_clip_rect(help_clip);
            painter.galley(pos2(help_rect.left(), help_rect.center().y - help.size().y * 0.5), help, body_ink);
        }
        y = help_rect.bottom();
        let config_label = t!("Controller settings");
        let visible_config_label = if configurator_available {
            config_label.to_owned()
        } else {
            format!("{config_label} · {}", t!("Not verified"))
        };
        let link_font = w::font(14.0 * s);
        let link_wrap = (width - 12.0 * s).max(1.0);
        let link_text = ui.painter().layout(visible_config_label.clone(), link_font.clone(), body_ink, link_wrap);
        let link_h = (30.0 * s).max(link_text.size().y + 10.0 * s);
        let link_w = (link_text.size().x + 12.0 * s).min(width);
        let config_rect = Rect::from_min_size(pos2(left, y), vec2(width, link_h));
        // The exact same fully measured link rectangle is used for navigation,
        // B restoration and painting, including wrapped localized labels.
        let link = Rect::from_min_size(config_rect.min, vec2(link_w, link_h));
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
                    let ink = if configurator_available && hit.focused { SpPalette::HIGH_EMPHASIS } else { body_ink };
                    let text = painter.layout(visible_config_label.clone(), link_font.clone(), ink, link_wrap);
                    let text_top = link.center().y - text.size().y * 0.5;
                    let underline = (text_top + text.size().y + 2.0 * s).min(link.bottom() - s);
                    painter.galley(pos2(link.left(), text_top), text, ink);
                    if configurator_available {
                        painter.line_segment(
                            [pos2(link.left(), underline), pos2((link.right() - 12.0 * s).max(link.left()), underline)],
                            Stroke::new(s, ink),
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


    // The existing overview cache remains the source for the mapped rows.
    // Only the new Steam row uses the passive producer witness; rereading the
    // overview cache cannot extend the life of a physical connection report.
    use crate::bigpicture::steam_ui::controller::controller_calibration_paint::controller_deep_bridge::{
        PropertyControllerStatus, PropertySteamControllerSample, property_controller_status_rows,
    };
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const STEAM_STATUS_LEASE: Duration = Duration::from_secs(2);
    type StatusSubscription = Box<dyn Send + Sync>;
    struct SteamStatusFeed {
        visible_at: Instant,
        retired: bool,
        sample: Option<PropertySteamControllerSample>,
    }
    struct SteamStatusWatch {
        scope: Id,
        feed: Arc<Mutex<SteamStatusFeed>>,
        _subscription: Arc<Mutex<Option<StatusSubscription>>>,
    }
    impl SteamStatusWatch {
        fn new(scope: Id, now: Instant) -> Self {
            let feed = Arc::new(Mutex::new(SteamStatusFeed { visible_at: now, retired: false, sample: None }));
            let subscription = Arc::new(Mutex::new(None::<StatusSubscription>));
            let stop = Arc::downgrade(&subscription);
            let sink = Arc::clone(&feed);
            let guard = client::DetectionSnapshot::observe_inputs(move |snapshot| {
                let now = Instant::now();
                let mut feed = sink.lock().unwrap_or_else(|e| e.into_inner());
                if now.saturating_duration_since(feed.visible_at) >= STEAM_STATUS_LEASE {
                    feed.retired = true;
                    feed.sample = None;
                    drop(feed);
                    if let Some(stop) = stop.upgrade() {
                        stop.lock().unwrap_or_else(|e| e.into_inner()).take();
                    }
                    return;
                }
                if feed.sample.is_none_or(|sample| sample.refresh_due(now)) {
                    feed.sample = Some(PropertySteamControllerSample::from_producer(snapshot, now));
                }
            });
            *subscription.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(guard));
            Self { scope, feed, _subscription: subscription }
        }

        fn visible_count(&self, now: Instant) -> Option<Option<usize>> {
            let mut feed = self.feed.lock().unwrap_or_else(|e| e.into_inner());
            if feed.retired || now.saturating_duration_since(feed.visible_at) >= STEAM_STATUS_LEASE {
                return None;
            }
            feed.visible_at = now;
            Some(feed.sample.and_then(|sample| sample.count_at(now)))
        }
    }

    let steam_status_key = Id::unique("properties-steam-controller-status");
    let steam_connection = if policy_access {
        let scope = steam_status_key.with((properties_owner, f.app.state.launch_epoch, id,
            bp.page_focus_epoch, bp.page_since.to_bits()));
        let now = Instant::now();
        let current = ui.ctx().data(|d| d.get_temp::<Arc<SteamStatusWatch>>(steam_status_key));
        let result = current.as_ref().filter(|watch| watch.scope == scope)
            .and_then(|watch| watch.visible_count(now));
        let count = if let Some(count) = result {
            count
        } else {
            let next = Arc::new(SteamStatusWatch::new(scope, now));
            ui.ctx().data_mut(|d| d.insert_temp(steam_status_key, next));
            None
        };
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        count
    } else {
        ui.ctx().data_mut(|d| d.remove::<Arc<SteamStatusWatch>>(steam_status_key));
        None
    };

    // One status panel, separate configured policy and observed connection.
    // Scanned device names, paths and IDs are deliberately not UI data.
    let status_title = format!("{} · {}", t!("Steam Input"), t!("Status"));
    let indent = if odin_body { (20.0 * s).min(width * 0.08) } else { 0.0 };
    let matrix_w = (width - indent).max(0.0);
    let heading_text = ui.painter().layout(status_title, w::font(14.0 * s),
        SpPalette::GREYNEUTRAL_12, matrix_w.max(1.0));
    let heading = Rect::from_min_size(pos2(left + indent, y),
        vec2(matrix_w, (29.0 * s).max(heading_text.size().y + 6.0 * s)));
    let heading_clip = clip.intersect(heading);
    if heading_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(heading_clip);
        painter.galley(pos2(heading.left(), heading.center().y - heading_text.size().y * 0.5),
            heading_text, SpPalette::GREYNEUTRAL_12);
    }
    y = heading.bottom();
    let rows = property_controller_status_rows();
    let pad = (30.0 * s).min(matrix_w * 0.08);
    let family_x = left + indent + pad;
    let policy_x = left + indent + (178.0 * s).min(matrix_w * 0.38);
    let connection_x = left + indent + (0.74 * matrix_w).min(matrix_w - pad);
    let gap = (8.0 * s).min(matrix_w * 0.04);
    let columns = [
        (policy_x - family_x - gap).max(1.0),
        (connection_x - policy_x - gap).max(1.0),
        (left + indent + matrix_w - connection_x - gap).max(1.0),
    ];
    // All three real status columns wrap independently. Reserve the maximum
    // measured line height per row before painting or positioning later fields.
    let counts = connections.into_iter().chain([steam_connection]);
    let measured: Vec<_> = rows.into_iter().zip(counts)
        .map(|(row, count)| {
            use client::ControllerFamily::*;
            use PropertyControllerStatus::*;
            let (label, policy_label) = match row {
                Mapped(family) => {
                    let label = match family {
                        Xbox => t!("Xbox"),
                        PlayStation => t!("PlayStation"),
                        SwitchPro => t!("Switch Pro"),
                        Generic => t!("Generic"),
                    };
                    (label, property_family_readout_policy(policy).family_label(family, globals))
                }
                SteamController => (t!("Steam Controller"), t!("Not verified").to_owned()),
            };
            let connection = match count {
                Some(0) => t!("Disconnected").to_string(),
                Some(1) => t!("Connected").to_string(),
                Some(n) => format!("{} ({n})", t!("Connected")),
                None => t!("Not verified").to_string(),
            };
            let p = ui.painter();
            let galleys = [
                p.layout(label.to_owned(), w::font(14.0 * s), SpPalette::GREYNEUTRAL_12, columns[0]),
                p.layout(policy_label.to_string(), w::font(14.0 * s), SpPalette::FIELD_LABEL, columns[1]),
                p.layout(connection, w::font(14.0 * s), SpPalette::GREYNEUTRAL_12, columns[2]),
            ];
            let height = galleys.iter().map(|g| g.size().y).fold(0.0_f32, f32::max);
            (galleys, (30.0 * s).max(height + 6.0 * s), count.is_some_and(|n| n > 0))
        }).collect();
    let panel_h = measured.iter().map(|(_, h, _)| *h).sum::<f32>() + 5.0 * s;
    let panel = Rect::from_min_size(pos2(left + indent, y), vec2(matrix_w, panel_h));
    let panel_clip = clip.intersect(panel);
    if panel_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(panel_clip);
        painter.rect_filled(panel, primitives::corner_radius(2.0 * s), Color32::from_rgb(32, 35, 39));
        let mut row_top = panel.top() + 2.0 * s;
        for (galleys, height, connected) in measured {
            let cy = row_top + height * 0.5;
            if connected {
                painter.circle_filled(pos2(family_x - 12.0 * s, cy), 3.5 * s,
                    Color32::from_rgb(55, 131, 211));
            }
            for (g, (x, ink)) in galleys.into_iter().zip([
                (family_x, SpPalette::GREYNEUTRAL_12),
                (policy_x, SpPalette::FIELD_LABEL),
                (connection_x, SpPalette::GREYNEUTRAL_12),
            ]) {
                painter.galley(pos2(x, cy - g.size().y * 0.5), g, ink);
            }
            row_top += height;
        }
    }
    y = panel.bottom() + if odin_body { card_gap } else { 6.0 * s };


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && id != 0 && f.app.state.steam_id != 0 && owned.as_ref().is_some_and(|a| !a.is_dlc()) {
        use crate::bigpicture::settings::game_input;
        use client::pads::emulation::FaceButtonLayout;
        let busy = op_busy || running || launch_pending || f.app.state.launching == Some(id);
        let (target_value, target_detail) = game_input::virtual_target_property_readout(id);
        let painted_target = (target_value, target_detail.clone());
        let before_target = game_input::per_game_virtual_target_override(id);
        let native_access = preference_key.is_some() && policy_access && !busy;
        let native_scope = preference_key.filter(|_| native_access && !focus_rebased
            && !retired_dropdown && !controller_handoff && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y);
        let target_id = Id::unique(("properties-controller-target", id));
        let target_scope = native_scope.map(|key| key.with(("native-target", target_value, &target_detail)));
        let target_act = if !native_access {
            let h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h;
            ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(target_id.with("complete-row-input")));
            paint_locked_property(ui, &mut bp.focus, target_id,
                r, clip, t!("Virtual controller target"), if busy { t!("Busy") } else { t!("Not verified") }, odin_body, s);
            false
        } else {
            let h = if odin_body { card_single_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h;
            guarded_complete_property_row(ui, &mut bp.focus, target_id, r, clip, target_scope, |ui, focus| {
                if odin_body {
                    paint_properties_card_dropdown(ui, focus, target_id, r, clip,
                        t!("Virtual controller target"), None, target_value, s)
                } else {
                    primitives::sp_row_action(ui, focus, target_id, r, clip, t!("Virtual controller target"),
                        None, Some(target_value), false, s).activated
                }
            })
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
            // The user's press must still describe the currently resolved
            // target and original override, not a setting that changed in flight.
            if game_input::virtual_target_property_readout(id) != painted_target
                || game_input::per_game_virtual_target_override(id) != before_target
                || game_input::cycle_virtual_target_with_global(id,1) == before_target {
                f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
            }
            ui.ctx().request_repaint();
        }
        let face = game_input::virtual_face_layout(id);
        let override_face = client::device_emulation::effective_policy(id).face_layout.is_some();
        let face_label = game_input::effective_game_face_label(id);
        let face_id = Id::unique(("properties-controller-face", id));
        let face_scope = native_scope.map(|key| key.with(("native-face", face_label, override_face)));
        let face_act = if !native_access {
            let h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h + if odin_body { card_gap } else { 0.0 };
            ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(face_id.with("complete-row-input")));
            paint_locked_property(ui, &mut bp.focus, face_id,
                r, clip, t!("Controller button labels"), if busy { t!("Busy") } else { t!("Not verified") }, odin_body, s);
            false
        } else {
            let h = if odin_body { card_detail_h } else { row_h };
            let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
            y += h + if odin_body { card_gap } else { 0.0 };
            guarded_complete_property_row(ui, &mut bp.focus, face_id, r, clip, face_scope, |ui, focus| {
                if odin_body {
                    paint_properties_card_dropdown(ui, focus, face_id, r, clip, t!("Controller button labels"),
                        override_face.then(|| t!("Per-game override")), face_label, s)
                } else {
                    primitives::sp_row_action(ui, focus, face_id, r, clip, t!("Controller button labels"),
                        override_face.then(|| t!("Per-game override")), Some(face_label), false, s).activated
                }
            })
        };
        if face_act && !busy {
            if game_input::virtual_face_layout(id) != face
                || client::device_emulation::effective_policy(id).face_layout.is_some() != override_face
                || game_input::effective_game_face_label(id) != face_label {
                f.actions.push(extensions::Action::Toast(t!("Could not save controller settings.").into()));
            } else if override_face {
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
