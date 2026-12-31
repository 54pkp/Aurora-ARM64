{
    use crate::bigpicture::settings::property_input::{
        PROPERTY_INPUT_STATUS_LEN, PropertyConnectionSample, PropertyInputPolicy,
    };
    use super::controller::property_readback::property_family_state_reason;
    use super::controller::controller_calibration_paint::controller_deep_bridge::stacked_property_controller;

    let policy_access = has_manage_snapshot && id != 0 && !f.app.demo
        && property_preference_epoch(properties_owner, f.app.state.steam_id, f.app.state.launch_epoch).is_some();
    let preferences_revision = client::preferences_revision();
    let settings = policy_access.then(client::controller_settings);
    let saved_policy_ready = policy_access && properties_owner.is_some_and(|owner| {
        with_library(f.app,f.actions,|lib,cx| {
            lib.observe_game_input(cx.state,owner,id,bp.page_focus_epoch)
        }) == Some(true)
    });
    let input_review = settings.as_ref().filter(|_| saved_policy_ready)
        .and_then(|config| verified_steam_input_review(id, config, preferences_revision));
    let override_mode = input_review.map(|review| review.mode);
    let policy = PropertyInputPolicy::from_raw(override_mode);
    let origin = Id::unique(("bp-manage-controller", id));
    let live = crate::bigpicture::controller_property_account(&f.app.state)
        .filter(|(owner, _)| properties_owner == Some(*owner) && !f.app.demo);
    let frame = ui.ctx().cumulative_frame_nr();

    const fn controller_property_action_pass(
        discarded: bool,
        picker_return: bool,
        configurator_return: bool,
    ) -> bool {
        !discarded && !picker_return && !configurator_return
    }

    #[cfg(test)]
    const _: () = {
        // Only an ordinary paint may arm the three controller entry paths.
        assert!(controller_property_action_pass(false, false, false));
        assert!(!controller_property_action_pass(true, false, false));
        assert!(!controller_property_action_pass(false, true, false));
        assert!(!controller_property_action_pass(false, false, true));
        assert!(!controller_property_action_pass(true, true, true));
    };

    fn controller_selector_needs_reveal(target: Rect, viewport: Rect) -> bool {
        target.is_finite() && target.is_positive() && viewport.is_finite()
            && target.height() <= viewport.height()
            && target.left() >= viewport.left() && target.right() <= viewport.right()
            && !viewport.contains_rect(target)
    }

    #[cfg(test)]
    {
        for scale in [1.0, 1.25, 1.5] {
            let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 160.0) * scale);
            let target = |y: f32, h: f32| Rect::from_min_size(pos2(8.0, y * scale), vec2(240.0, h) * scale);
            assert!(controller_selector_needs_reveal(target(-16.0, 48.0), viewport));
            assert!(controller_selector_needs_reveal(target(172.0, 48.0), viewport));
            assert!(!controller_selector_needs_reveal(target(24.0, 48.0), viewport));
            assert!(!controller_selector_needs_reveal(target(-16.0, 168.0), viewport));
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn controller_copy_scope(parent: Id, copy: Option<&model::InstalledGame>) -> Id {
        parent.with(("controller-install", copy.map(|g|
            (g.app_id, &g.library, &g.install_dir, g.state.label(), g.last_updated, g.last_update_bytes))))
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    fn exact_policy_copy<'a>(selected: Option<&'a model::InstalledGame>, rows: &[model::InstalledGame],
        id: model::AppId) -> Option<&'a model::InstalledGame> {
        selected.filter(|g| {
            if id == 0 || g.app_id != id || g.library.as_os_str().is_empty() || g.install_dir.as_os_str().is_empty() { return false; }
            let mut copies = rows.iter().filter(|row| row.app_id == id && row.library == g.library && row.install_dir == g.install_dir);
            copies.next().is_some_and(|row| row.state == g.state && row.last_updated == g.last_updated
                && row.last_update_bytes == g.last_update_bytes && row.size_on_disk == g.size_on_disk)
                && copies.next().is_none()
        })
    }

    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    {
        let scope = Id::new("native copy witness");
        let mut game = model::InstalledGame {
            app_id: 42, name: "Fixture".into(), install_dir: "/fixture/game".into(),
            library: "/fixture".into(), size_on_disk: 4096, last_updated: Some(1),
            last_update_bytes: None, last_played: None, playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let shown = controller_copy_scope(scope, Some(&game));
        assert!(exact_policy_copy(None, std::slice::from_ref(&game),42).is_none());
        assert!(exact_policy_copy(Some(&game), std::slice::from_ref(&game),42).is_some());
        assert!(exact_policy_copy(Some(&game), &[game.clone(),game.clone()],42).is_none());
        let mut same_title = game.clone();
        same_title.install_dir = "/fixture/other-copy".into();
        assert!(exact_policy_copy(Some(&game), std::slice::from_ref(&same_title),42).is_none());
        assert_ne!(shown, controller_copy_scope(scope,Some(&same_title)));
        assert_ne!(shown, controller_copy_scope(scope, None));
        game.last_updated = Some(2);
        assert_ne!(shown, controller_copy_scope(scope, Some(&game)));
    }

    // The classic layout measures the configurator link after the selectors.
    // Fence the return before any row can consume an edge, but still record
    // the actual link geometry where it is painted.
    let configurator_return = bp.controller_property_link_restoring(live, id, origin, frame);
    let current_inputs = !focus_rebased && !retired_dropdown && !controller_handoff
        && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
    let accepts_input = |ui: &Ui| {
        current_inputs && controller_property_action_pass(
            ui.ctx().will_discard(), returning_opener.is_some(), configurator_return,
        )
    };
    // A child navigation needs the same live parent that can issue its return
    // ticket. An unscoped open would enter the child without an exact B target.
    let parent_scroll = bp.scroll.get(&format!("{}/page", bp.page_state_key()))
        .map_or((0.0_f32, 0.0_f32), |state| (state.pos, state.target));
    let configurator_available = policy_access && live.is_some() && preference_key.is_some()
        && bp.manage.app_id == Some(id) && bp.manage.property_tab == GamePropertiesTab::Controller
        && !bp.stack.is_empty() && parent_scroll.0.is_finite() && parent_scroll.1.is_finite()
        && parent_scroll.0 >= 0.0 && parent_scroll.1 >= 0.0;
    let retire_link_focus = !configurator_available && bp.focus.current == Some(origin);
    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    let synthetic = crate::bigpicture::settings::game_input::SyntheticPolicy::current(ui.ctx());
    #[cfg(all(test, target_os = "linux", target_arch = "aarch64"))]
    let synthetic_device = synthetic.as_ref().map(|fixture| {
        let snapshot = client::DetectionSnapshot { backend: "fixture", note: None,
            controllers: vec![client::DetectedController {
                id: format!("synthetic-pad-{}", fixture.device()), name: "Identical synthetic pad".into(),
                family: client::ControllerFamily::Xbox, vendor_id: 1, product_id: 2,
                connection: client::ConnectionKind::Wired, slot: Some(0), battery_percent: None,
                backend: "fixture", has_rumble: false, has_gyro: false, live: Default::default(),
            }] };
        (property_controller_devices(1, &snapshot, true), true)
    });
    #[cfg(not(all(test, target_os = "linux", target_arch = "aarch64")))]
    let synthetic_device: Option<(Id, bool)> = None;
    let observation = policy_access.then(|| {
        synthetic_device.unwrap_or_else(|| observe_property_controller_devices(bp, ui.ctx()))
    });
    fn settled_controller_scope(observation: Option<(Id, bool)>) -> Option<Id> {
        observation.and_then(|(key, settled)| settled.then_some(key))
    }

    let devices = settled_controller_scope(observation);
    let settled = devices.is_some();

    #[cfg(test)]
    {
        let fixture = Id::new("settled controller scope");
        assert_eq!(settled_controller_scope(None), None);
        assert_eq!(settled_controller_scope(Some((fixture, false))), None);
        assert_eq!(settled_controller_scope(Some((fixture, true))), Some(fixture));

        let pad = |id: &str, family, slot| client::DetectedController {
            id: id.into(), name: "LongUnbrokenSyntheticControllerDisplayName".repeat(6), family,
            vendor_id: 1, product_id: 2, connection: client::ConnectionKind::Wired, slot: Some(slot),
            battery_percent: None, backend: "fixture", has_rumble: false, has_gyro: false,
            live: Default::default(),
        };
        let mut devices = client::DetectionSnapshot {
            backend: "fixture",
            controllers: vec![pad("first", client::ControllerFamily::Xbox, 0),
                pad("second", client::ControllerFamily::Generic, 1)],
            note: None,
        };
        let old_key = property_controller_devices(2, &devices, true);
        let review = SteamInputReview { mode: 0, family_mask: 15, revision: 7 };
        let opening = PropertiesDropdownScope { owner: 1, app: 42, visit: 3, tab: GamePropertiesTab::Controller };
        let mut picker = PropertiesDropdownSession::new(opening, PropertiesDropdownKind::SteamInput, 1).unwrap();
        picker.steam_input_review = Some(review);
        picker.steam_input_devices = settled_controller_scope(Some((old_key, true)));

        devices.controllers[1].name.push_str(" renamed");
        assert!(picker.controller_review_current(Some(review), property_controller_devices(2, &devices, true)));
        devices.controllers[1].id = "replacement-same-slot".into();
        assert!(!picker.controller_review_current(Some(review), property_controller_devices(2, &devices, true)));
        devices.controllers.pop();
        let sampling = property_controller_devices(1, &devices, false);
        assert!(settled_controller_scope(Some((sampling, false))).is_none());
        let fresh = property_controller_devices(1, &devices, true);
        assert!(!picker.controller_review_current(Some(review), fresh));
        let reopened = settled_controller_scope(Some((fresh, true))).unwrap();
        picker.steam_input_devices = Some(reopened);
        assert!(picker.controller_review_current(Some(review), reopened));
        assert!(!picker.controller_review_current(
            Some(SteamInputReview { mode: 1, ..review }), reopened,
        ));
        assert!(!picker.controller_review_current(
            Some(SteamInputReview { family_mask: 7, ..review }), reopened,
        ));
        // Rapid game switch invalidates the open Steam Input dropdown session.
        assert!(picker.current(Some(opening), 1));
        assert!(!picker.current(Some(PropertiesDropdownScope { app: 77, ..opening }), 1));
        // Global family toggles never overwrite an explicit per-game Disable.
        let all_on = client::FamilyToggles { xbox: true, playstation: true, switch_pro: true, generic: true };
        assert_eq!(
            property_family_state_reason(PropertyInputPolicy::DisabledForGame, client::ControllerFamily::Xbox, Some(&all_on)),
            (t!("Disabled"), Some(t!("Per-game"))),
        );
    }
    let controller_scope = preference_key.zip(devices).map(|(key, devices)| key.with(devices));
    let link_scope = preference_key.zip(observation.map(|(key, _)| key))
        .map(|(key, devices)| key.with(devices)).filter(|_| configurator_available && accepts_input(ui));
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
        restoring_outer = configurator_available && bp.controller_property_link_geometry(
            live, id, origin, frame, link, clip.intersect(ui.clip_rect()));
        let active_link_scope = link_scope.filter(|_| !restoring_outer);
        configuration_activated = guarded_complete_property_row(
            ui, &mut bp.focus, origin, link, clip, active_link_scope,
            |ui, focus| {
                // Keep the verified return anchor and directional reveal, but
                // do not send a pointer confirmation on return or gated frames.
                let hit = configurator_available.then(|| {
                    if active_link_scope.is_some() {
                        focus.item(ui, origin, link, clip, Place::Page)
                    } else {
                        let quiet = ui.new_child(egui::UiBuilder::new()
                            .id_salt(("quiet-controller-link", origin)).max_rect(link).disabled());
                        focus.item(&quiet, origin, link, clip, Place::Page)
                    }
                });
                let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                record_qa_focus_label(origin, link, clip, focused, &visible_config_label);
                let link_clip = clip.intersect(link).intersect(ui.clip_rect());
                if link_clip.is_positive() {
                    let painter = ui.painter().with_clip_rect(link_clip);
                    let ink = if focused { SpPalette::HIGH_EMPHASIS } else { body_ink };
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
                let activated = hit.as_ref().is_some_and(|hit| hit.activated);
                if active_link_scope.is_some() && let Some(resp) = hit.and_then(|hit| hit.response) {
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                activated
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
    let restart = t!("Changes apply when the game restarts.|controller");
    let steam_input_id = Id::unique(("bp-props-steam-input", id));
    let reason = if !policy_access || policy == PropertyInputPolicy::Unknown {
        Some(t!("Not verified"))
    } else if !language_write_ready || !settled {
        Some(t!("Busy"))
    } else if preference_key.is_none() {
        Some(t!("Unavailable"))
    } else {
        None
    };
    if reason.is_none() {
        bp.preferred = Some(steam_input_id);
    } else if ui.is_enabled() && bp.focus.current == Some(steam_input_id) {
        bp.focus.take_press();
        bp.focus.current = Some(GamePropertiesTab::Controller.id());
        bp.focus.by_pointer = false;
        bp.focus.set_first_page_entry(false);
    }
    let selector = |ui: &mut Ui, focus: &mut Focus, row_id: Id, top: f32, card_h: f32,
                    title: &str, subtitle: Option<&str>, value: &str, reason: Option<&str>,
                    input_scope: Option<Id>, retain_readonly_focus: &mut bool| {
        let note = reason.or(subtitle).unwrap_or_default();
        let card_chrome = odin_body || reason.is_some();
        let label_size = SpTypography::FIELD_LABEL * s;
        let fonts = [
            if card_chrome { w::font(label_size) } else { w::font_medium(label_size) },
            w::font(SpTypography::FIELD_DESC * s),
            w::font(if card_chrome { label_size } else { SpTypography::ACTIVITY_META * s }),
        ];
        let stacked = stacked_property_controller(ui.painter(), [title, note, value],
            fonts, width, s, card_chrome);
        let normal_h = if odin_body { card_h } else { row_h };
        let h = stacked.as_ref().map_or(normal_h, |layout| layout.height.max(normal_h));
        let r = Rect::from_min_size(pos2(left, top), vec2(width, h));
        let viewport = clip.intersect(ui.clip_rect());
        let hit_rect = properties_customization::selector_hit_rect(
            r, stacked.as_ref().map(|layout| layout.well), viewport);
        let passive = *retain_readonly_focus && reason.is_some()
            && focus.current == Some(row_id) && ui.is_enabled() && ui.is_visible()
            && complete_row_clip(hit_rect, viewport);
        *retain_readonly_focus = passive;
        if reason.is_some() && focus.current == Some(row_id) {
            focus.take_press();
            if !passive { focus.current = None; }
        }
        // The complete-row guard consumes A before Focus::item can reveal a
        // scrolled selector. Use that edge only to reveal its measured target;
        // a subsequent press on settled geometry is still required to open it.
        if input_scope.is_some() && ui.is_enabled() && ui.is_visible()
            && focus.last_dir.is_none() && !focus.moved && focus.controller_press_on(row_id)
            && controller_selector_needs_reveal(hit_rect, viewport)
        {
            focus.take_press();
            focus.redirect_direction(row_id);
            ui.ctx().request_repaint();
        }
        let activated = guarded_complete_property_row(ui, focus, row_id,
            hit_rect, clip, input_scope, |ui, focus| {
            if let Some(layout) = stacked {
                let hit = if passive {
                    let readonly = ui.new_child(egui::UiBuilder::new()
                        .id_salt(("native-policy-passive", row_id)).max_rect(r).disabled());
                    Some(focus.item(&readonly, row_id, hit_rect, Rect::NOTHING, Place::Page))
                } else {
                    reason.is_none().then(|| focus.item(ui, row_id, hit_rect, clip, Place::Page))
                };
                let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                let activated = hit.as_ref().is_some_and(|hit| hit.activated);
                record_qa_focus_label(row_id, hit_rect, clip, focused, title);
                if focused { focus.hide_ring(); }
                if let Some(resp) = hit.and_then(|hit| hit.response) {
                    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                let visible = r.intersect(clip).intersect(ui.clip_rect());
                if visible.is_positive() {
                    let p = ui.painter().with_clip_rect(visible);
                    let cr = primitives::corner_radius(2.0 * s);
                    let fill = match (card_chrome, focused) {
                        (true, true) => SpPalette::SETTINGS_FOCUS_END,
                        (true, false) => SpPalette::GREYNEUTRAL_6,
                        (false, true) => SpPalette::GREYNEUTRAL_8,
                        (false, false) => Color32::TRANSPARENT,
                    };
                    p.rect_filled(r, cr, fill);
                    if !card_chrome {
                        p.line_segment([r.left_bottom(), r.right_bottom()],
                            Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
                    }
                    let high_contrast = ui.ctx().data(|d|
                        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false));
                    if focused && high_contrast {
                        p.rect_stroke(r, cr, Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG),
                            egui::StrokeKind::Inside);
                    }
                    let well = layout.well.translate(r.min.to_vec2());
                    let well_fill = if focused { SpPalette::FOCUS_BG } else { Color32::from_rgb(0x44, 0x46, 0x4d) };
                    let well_ink = if focused { SpPalette::FOCUS_INK } else { SpPalette::FIELD_LABEL };
                    let title_ink = if focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
                    let note_ink = if focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
                    p.rect_filled(well, cr, well_fill);
                    let [title, note, value] = layout.text;
                    p.galley(r.min + vec2(layout.x, layout.title_y), title, title_ink);
                    p.galley(r.min + vec2(layout.x, layout.note_y), note, note_ink);
                    p.galley(pos2(well.left() + layout.well_pad, well.center().y - value.size().y * 0.5),
                        value, well_ink);
                    if reason.is_none() {
                        let glyph = layout.chevron;
                        let tip = pos2(well.right() - layout.well_pad - glyph, well.center().y);
                        p.add(egui::Shape::convex_polygon(vec![
                            tip + vec2(-glyph, -glyph * 0.45), tip + vec2(glyph, -glyph * 0.45),
                            tip + vec2(0.0, glyph * 0.55),
                        ], well_ink, Stroke::NONE));
                    }
                }
                activated
            } else if let Some(reason) = reason {
                paint_properties_card_dropdown_mode(ui, focus, row_id, r, clip,
                    title, Some(reason), value, false, s);
                if passive {
                    let readonly = ui.new_child(egui::UiBuilder::new()
                        .id_salt(("native-policy-passive", row_id)).max_rect(r).disabled());
                    let hit = focus.item(&readonly, row_id, hit_rect, Rect::NOTHING, Place::Page);
                    record_qa_focus_label(row_id, hit_rect, clip, hit.focused, title);
                    if hit.focused {
                        focus.hide_ring();
                        ui.painter().with_clip_rect(viewport).rect_stroke(r,
                            primitives::corner_radius(2.0 * s), Stroke::new(s.max(1.5), SpPalette::FOCUS_BG),
                            egui::StrokeKind::Inside);
                    }
                }
                false
            } else if odin_body {
                paint_properties_card_dropdown(ui, focus, row_id, r, clip,
                    title, subtitle, value, s)
            } else {
                primitives::sp_row_action(ui, focus, row_id, r, clip,
                    title, subtitle, Some(value), false, s).activated
            }
        });
        (activated, r.bottom())
    };
    let input_scope = controller_scope
        .filter(|_| reason.is_none() && accepts_input(ui) && !restoring_outer)
        .map(|key| key.with(input_review));
    let (steam_input_act, bottom) = selector(ui, &mut bp.focus, steam_input_id, y, card_detail_h,
        &override_title, Some(restart), ctrl_label, reason, input_scope, &mut false);
    y = bottom + if odin_body { card_gap } else { 0.0 };
    if steam_input_act && let Some(opening) = input_review.zip(devices) {
        opening_steam_input = Some(opening);
        active_dropdown = Some(PropertiesDropdownKind::SteamInput);
        ui.ctx().request_repaint();
    }

    let globals = settings.as_ref().map(|v| &v.families);
    // Keep the ordinary settling/gesture logic above; the display column,
    // including Steam, uses one fresh observation from the passive producer.
    use crate::bigpicture::steam_ui::controller::property_readback::{
        PropertyConnectionIndicator, PropertyControllerStatus, property_controller_status_rows,
    };
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const STEAM_STATUS_LEASE: Duration = Duration::from_secs(2);
    type StatusSubscription = Box<dyn Send + Sync>;
    type ConnectionCounts = [Option<usize>; PROPERTY_INPUT_STATUS_LEN];

    fn status_wake_epoch() -> u64 {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { crate::odin_resume::recovery::global_wake_epoch() }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        { 0 }
    }

    struct SteamStatusFeed {
        wake: u64,
        visible_at: Instant,
        retired: bool,
        sample: Option<PropertyConnectionSample>,
    }
    impl SteamStatusFeed {
        fn new(wake: u64, now: Instant) -> Self {
            Self { wake, visible_at: now, retired: false, sample: None }
        }

        fn retire(&mut self) {
            self.retired = true;
            self.sample = None;
        }

        fn active_at(&mut self, now: Instant, wake: u64) -> bool {
            if self.retired || self.wake != wake
                || now.saturating_duration_since(self.visible_at) >= STEAM_STATUS_LEASE
            {
                self.retire();
                return false;
            }
            true
        }

        fn observe(&mut self, snapshot: &client::DetectionSnapshot, now: Instant,
            wake: impl Fn() -> u64) -> bool
        {
            if !self.active_at(now, wake()) { return false; }
            // A source/topology change takes effect on this producer frame;
            // never wait for (or refresh age from) the overview cache.
            let sample = PropertyConnectionSample::from_producer(self.sample, snapshot, now);
            if !self.active_at(now, wake()) { return false; }
            self.sample = Some(sample);
            true
        }

        fn visible_counts(&mut self, now: Instant, wake: impl Fn() -> u64)
            -> Option<Option<ConnectionCounts>>
        {
            if !self.active_at(now, wake()) { return None; }
            let counts = self.sample.and_then(|sample| sample.counts_at(now));
            if !self.active_at(now, wake()) { return None; }
            self.visible_at = now;
            Some(counts)
        }
    }

    struct SteamStatusWatch {
        scope: Id,
        feed: Arc<Mutex<SteamStatusFeed>>,
        subscription: Arc<Mutex<Option<StatusSubscription>>>,
    }
    impl SteamStatusWatch {
        fn new(scope: Id, wake: u64, now: Instant) -> Self {
            let feed = Arc::new(Mutex::new(SteamStatusFeed::new(wake, now)));
            let subscription = Arc::new(Mutex::new(None::<StatusSubscription>));
            let stop = Arc::downgrade(&subscription);
            let sink = Arc::clone(&feed);
            let guard = client::DetectionSnapshot::observe_inputs(move |snapshot| {
                let mut feed = sink.lock().unwrap_or_else(|e| e.into_inner());
                if !feed.observe(snapshot, Instant::now(), status_wake_epoch) {
                    drop(feed);
                    if let Some(stop) = stop.upgrade() {
                        stop.lock().unwrap_or_else(|e| e.into_inner()).take();
                    }
                }
            });
            // The callback can run before observe_inputs returns. Do not
            // install an observer guard if that feed has already retired.
            {
                let mut feed = feed.lock().unwrap_or_else(|e| e.into_inner());
                if feed.active_at(Instant::now(), status_wake_epoch()) {
                    *subscription.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(guard));
                }
            }
            Self { scope, feed, subscription }
        }

        fn retire(&self) {
            self.feed.lock().unwrap_or_else(|e| e.into_inner()).retire();
            self.subscription.lock().unwrap_or_else(|e| e.into_inner()).take();
        }

        fn visible_counts(&self, now: Instant) -> Option<Option<ConnectionCounts>> {
            self.feed.lock().unwrap_or_else(|e| e.into_inner())
                .visible_counts(now, status_wake_epoch)
        }
    }

    #[cfg(test)]
    {
        use std::cell::Cell;
        // Same page, title and account, but Instant advances just 10ms across
        // suspend. No actual watcher, device or global epoch mutation in this fixture.
        let now = Instant::now();
        let after = now + Duration::from_millis(10);
        let current = Cell::new(41u64);
        let wake = || current.get();
        let scope = Id::new(("fixture-property-controller", 42u32));
        let old_key = scope.with(wake());
        let connected = client::DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![client::DetectedController {
                id: "synthetic-controller".into(), name: "Fixture".into(),
                family: client::ControllerFamily::Generic,
                vendor_id: 0x28de, product_id: 0x1102,
                connection: client::ConnectionKind::Unknown, slot: None, battery_percent: None,
                backend: "SDL3", has_rumble: false, has_gyro: false, live: Default::default(),
            }],
            note: None,
        };
        let empty = client::DetectionSnapshot { backend: "SDL3", ..Default::default() };
        let mut old = SteamStatusFeed::new(wake(), now);
        assert!(old.observe(&connected, now, wake));
        assert_eq!(old.visible_counts(now, wake), Some(Some([Some(0), Some(0), Some(0), Some(0), Some(1)])));
        // A callback may beat the first post-wake paint. It must also
        // retire itself without waiting for the consumer to notice.
        let mut late_first = SteamStatusFeed::new(wake(), now);
        assert!(late_first.observe(&connected, now, wake));
        current.set(42);
        assert!(!late_first.observe(&connected, after, wake));
        assert!(late_first.retired && late_first.sample.is_none());
        assert_ne!(old_key, scope.with(wake()));
        assert_eq!(old.visible_counts(after, wake), None);
        assert!(old.retired && old.sample.is_none());
        let mut next = SteamStatusFeed::new(wake(), after);
        assert_eq!(next.visible_counts(after, wake), Some(None));
        assert!(!old.observe(&connected, after, wake), "late old callback must not resurrect its feed");
        assert_eq!(next.visible_counts(after, wake), Some(None));
        assert!(next.observe(&empty, after, wake));
        assert_eq!(next.visible_counts(after, wake), Some(Some([Some(0); PROPERTY_INPUT_STATUS_LEN])));

        // Catch a wake between the two checks, both for producer and consumer.
        let mut racing = SteamStatusFeed::new(42, after);
        let race = Cell::new(42);
        let during = || { let before = race.get(); race.set(43); before };
        assert!(!racing.observe(&connected, after, during));
        assert!(racing.retired && racing.sample.is_none());
        let mut reading = SteamStatusFeed::new(42, after);
        assert!(reading.observe(&connected, after, || 42));
        race.set(42);
        assert_eq!(reading.visible_counts(after, during), None);
        assert!(reading.retired && reading.sample.is_none());
    }

    let steam_status_key = Id::unique(("properties-steam-controller-status", ui.ctx().viewport_id()));
    let connection_counts = if policy_access && synthetic_device.is_none() {
        let wake = status_wake_epoch();
        let scope = steam_status_key.with((properties_owner, f.app.state.launch_epoch, id,
            bp.page_focus_epoch, bp.page_since.to_bits(), bp.pads)).with(wake);
        let now = Instant::now();
        let current = ui.ctx().data(|d| d.get_temp::<Arc<SteamStatusWatch>>(steam_status_key));
        let result = current.as_ref().filter(|watch| watch.scope == scope)
            .and_then(|watch| watch.visible_counts(now));
        let count = if let Some(count) = result {
            count
        } else {
            if let Some(old) = current.as_ref() { old.retire(); }
            let next = Arc::new(SteamStatusWatch::new(scope, wake, now));
            ui.ctx().data_mut(|d| d.insert_temp(steam_status_key, next));
            None
        };
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        // A wake during readback or installation must not paint the old
        // connection column even when the navigation scope is unchanged.
        if status_wake_epoch() != wake {
            let stale = ui.ctx().data(|d| d.get_temp::<Arc<SteamStatusWatch>>(steam_status_key));
            if let Some(stale) = stale { stale.retire(); }
            ui.ctx().data_mut(|d| d.remove::<Arc<SteamStatusWatch>>(steam_status_key));
            ui.ctx().request_repaint();
            None
        } else if settled { count } else { None }
    } else {
        let old = ui.ctx().data(|d| d.get_temp::<Arc<SteamStatusWatch>>(steam_status_key));
        if let Some(old) = old { old.retire(); }
        ui.ctx().data_mut(|d| d.remove::<Arc<SteamStatusWatch>>(steam_status_key));
        None
    };

    // A globally unavailable observation is not five independent negative
    // device findings. Keep the shared uncertainty explicit once, while a
    // partially known observation still names each individual unknown row.
    fn connection_readout(observation: Option<ConnectionCounts>)
        -> (bool, [PropertyConnectionIndicator; PROPERTY_INPUT_STATUS_LEN])
    {
        let counts = observation.unwrap_or([None; PROPERTY_INPUT_STATUS_LEN]);
        (counts.iter().all(Option::is_none), counts.map(PropertyConnectionIndicator::from_count))
    }

    fn paint_connection_mark(p: &egui::Painter, at: Pos2, radius: f32, state: PropertyConnectionIndicator) {
        let ink = SpPalette::GREYNEUTRAL_12;
        match state {
            PropertyConnectionIndicator::Connected(_) => {
                p.circle_filled(at, radius, Color32::from_rgb(55, 131, 211));
            }
            PropertyConnectionIndicator::Disconnected => {
                p.circle_stroke(at, radius, Stroke::new((radius * 0.32).max(0.7), ink));
            }
            PropertyConnectionIndicator::Unknown => {
                p.line_segment([at - vec2(radius, 0.0), at + vec2(radius, 0.0)],
                    Stroke::new((radius * 0.32).max(0.7), ink));
            }
        }
    }

    // A long localized family or reason expands its measured row. Keep the
    // gap and the dot reservation inside the first column even at 150%.
    fn status_columns(width: f32, scale: f32) -> (f32, f32, [f32; 2]) {
        let pad = (30.0 * scale).min(width * 0.14);
        let policy = (178.0 * scale).min(width * 0.43);
        let gap = (8.0 * scale).min(width * 0.04);
        (pad, policy, [(policy - pad - gap).max(1.0), (width - policy - pad).max(1.0)])
    }

    fn status_galley(p: &egui::Painter, state: &str, reason: Option<&str>, scale: f32, width: f32)
        -> Arc<egui::Galley>
    {
        let font = w::font(14.0 * scale);
        let mut job = egui::text::LayoutJob::default();
        job.append(state, 0.0, egui::TextFormat { font_id: font.clone(), color: SpPalette::FIELD_LABEL, ..Default::default() });
        if let Some(reason) = reason {
            job.append(" · ", 0.0, egui::TextFormat { font_id: font.clone(), color: SpPalette::GREYNEUTRAL_12, ..Default::default() });
            job.append(reason, 0.0, egui::TextFormat { font_id: font, color: SpPalette::GREYNEUTRAL_12, ..Default::default() });
        }
        job.wrap.max_width = width.max(1.0);
        job.wrap.break_anywhere = true;
        p.layout_job(job)
    }

    #[cfg(test)]
    {
        // Executed by the real controller Properties paint fixture. Missing,
        // expired or entirely unverified producer states never fabricate a
        // disconnection; only a known-empty complete sample produces zeros.
        for observation in [None, Some([None; PROPERTY_INPUT_STATUS_LEN])] {
            let (global_unknown, rows) = connection_readout(observation);
            assert!(global_unknown);
            assert!(rows.iter().all(|state| *state == PropertyConnectionIndicator::Unknown));
        }
        let (global_unknown, rows) = connection_readout(Some([Some(0); PROPERTY_INPUT_STATUS_LEN]));
        assert!(!global_unknown);
        assert!(rows.iter().all(|state| *state == PropertyConnectionIndicator::Disconnected));
        let (global_unknown, rows) = connection_readout(Some([Some(0), Some(1), None, Some(2), None]));
        assert!(!global_unknown);
        assert_eq!(rows[0], PropertyConnectionIndicator::Disconnected);
        assert_eq!(rows[1], PropertyConnectionIndicator::Connected(1));
        assert_eq!(rows[2], PropertyConnectionIndicator::Unknown);
        assert_eq!(rows[3], PropertyConnectionIndicator::Connected(2));
        assert_eq!(rows[4], PropertyConnectionIndicator::Unknown);
        assert_eq!(rows[0].label(), t!("Disconnected"));
        assert_eq!(rows[1].label(), t!("Connected"));
        assert_eq!(rows[2].label(), t!("Not verified"));
        assert_eq!(rows[3].label(), format!("{} (2)", t!("Connected")));
        for scale in [1.0_f32, 1.25, 1.42, 1.5] {
            for width in [210.0_f32, 420.0, 960.0] {
                let (pad, policy, columns) = status_columns(width, scale);
                assert!(pad > 0.0 && policy > pad);
                assert!(pad + columns[0] < policy);
                assert!(policy + columns[1] < width);
                let family = status_galley(ui.painter(), "An unusually long translated controller family",
                    None, scale, columns[0]);
                let state = status_galley(ui.painter(), "Enabled",
                    Some("A very long translated effective global policy reason"), scale, columns[1]);
                assert!(!family.elided && !state.elided);
                assert!(family.size().x <= columns[0] + 1.0 && state.size().x <= columns[1] + 1.0);
            }
        }
    }
    let (global_connection_unknown, connection_rows) = connection_readout(connection_counts);

    // One status panel, separate configured policy and observed connection.
    // Scanned device names, paths and IDs are deliberately not UI data.
    let status_title = format!("{} · {}", t!("Steam Input"), t!("Status"));
    let status_title = if global_connection_unknown {
        format!("{status_title}\n{}: {}", t!("Connection"), t!("Not verified"))
    } else { status_title };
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
    let (pad, policy_offset, columns) = status_columns(matrix_w, s);
    let family_x = left + indent + pad;
    let mark_x = left + indent + pad * 0.45;
    let mark_radius = (3.5 * s).min(pad * 0.21);
    let policy_x = left + indent + policy_offset;
    // Family + actual policy reason only. Connection is an independent mark
    // and an accessible passive description, not a competing text column.
    let measured: Vec<_> = rows.into_iter().zip(connection_rows)
        .map(|(row, connection)| {
            use client::ControllerFamily::*;
            use PropertyControllerStatus::*;
            let (label, (state, reason)) = match row {
                Mapped(family) => {
                    let label = match family {
                        Xbox => t!("Xbox"),
                        PlayStation => t!("PlayStation"),
                        SwitchPro => t!("Switch Pro"),
                        Generic => t!("Generic"),
                    };
                    (label, property_family_state_reason(policy, family, globals))
                }
                SteamController => (t!("Steam Controller"), (t!("Not verified"), None)),
            };
            let p = ui.painter();
            let mut family_job = egui::text::LayoutJob::simple(label.to_owned(), w::font(14.0 * s),
                SpPalette::GREYNEUTRAL_12, columns[0]);
            family_job.wrap.break_anywhere = true;
            let galleys = [p.layout_job(family_job), status_galley(p, state, reason, s, columns[1])];
            let height = galleys.iter().map(|g| g.size().y).fold(0.0_f32, f32::max);
            let explanation = format!("{label}: {} · {}{}", connection.label(), state,
                reason.map_or(String::new(), |reason| format!(" · {reason}")));
            (galleys, (30.0 * s).max(height + 6.0 * s), connection, explanation)
        }).collect();
    let panel_h = measured.iter().map(|(_, h, _, _)| *h).sum::<f32>() + 5.0 * s;
    let panel = Rect::from_min_size(pos2(left + indent, y), vec2(matrix_w, panel_h));
    let panel_clip = clip.intersect(panel);
    if panel_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(panel_clip);
        painter.rect_filled(panel, primitives::corner_radius(2.0 * s), Color32::from_rgb(32, 35, 39));
        let mut row_top = panel.top() + 2.0 * s;
        for (index, (galleys, height, connection, explanation)) in measured.into_iter().enumerate() {
            let cy = row_top + height * 0.5;
            paint_connection_mark(&painter, pos2(mark_x, cy), mark_radius, connection);
            let row = Rect::from_min_size(pos2(panel.left(), row_top), vec2(matrix_w, height));
            let exposed = row.intersect(panel_clip).intersect(ui.clip_rect());
            if exposed.is_positive() && ui.is_visible() && ui.is_enabled() {
                let response = ui.interact(exposed, steam_input_id.with(("read-only-family-status", index)), egui::Sense::hover());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, explanation.as_str()));
                let _ = response.on_hover_text(explanation.as_str());
            }
            for (g, x) in galleys.into_iter().zip([family_x, policy_x]) {
                painter.galley(pos2(x, cy - g.size().y * 0.5), g, SpPalette::FIELD_LABEL);
            }
            row_top += height;
        }
    }
    // One secondary, localized legend for all five rows. Measure each
    // independent glyph+label in a third of this width; no focusable control.
    let legend_top = panel.bottom() + 3.0 * s;
    let legend_total = (420.0 * s).min(matrix_w);
    let legend_width = legend_total / 3.0;
    let legend_mark = (3.5 * s).min(legend_width * 0.08);
    let legend_pad = (18.0 * s).min(legend_width * 0.20);
    let legend: Vec<_> = [PropertyConnectionIndicator::Connected(1),
        PropertyConnectionIndicator::Disconnected, PropertyConnectionIndicator::Unknown]
        .into_iter().map(|state| {
            let mut job = egui::text::LayoutJob::simple(state.label(), w::font(12.0 * s),
                SpPalette::GREYNEUTRAL_12, (legend_width - legend_pad - 4.0 * s).max(1.0));
            job.wrap.break_anywhere = true;
            (state, ui.painter().layout_job(job))
        }).collect();
    let legend_h = legend.iter().map(|(_, g)| g.size().y).fold(0.0_f32, f32::max) + 4.0 * s;
    let legend_rect = Rect::from_min_size(pos2(panel.left(), legend_top), vec2(legend_total, legend_h));
    let legend_clip = legend_rect.intersect(clip).intersect(ui.clip_rect());
    if legend_clip.is_positive() {
        let painter = ui.painter().with_clip_rect(legend_clip);
        for (i, (state, label)) in legend.into_iter().enumerate() {
            let x = legend_rect.left() + i as f32 * legend_width;
            let cy = legend_rect.center().y;
            paint_connection_mark(&painter, pos2(x + legend_pad * 0.42, cy), legend_mark, state);
            painter.galley(pos2(x + legend_pad, cy - label.size().y * 0.5), label, SpPalette::GREYNEUTRAL_12);
        }
    }
    y = legend_rect.bottom() + if odin_body { card_gap } else { 6.0 * s };


    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !f.app.demo && id != 0 && f.app.state.steam_id != 0 && owned.as_ref().is_some_and(|a| !a.is_dlc()) {
        use crate::bigpicture::settings::game_input;
        use client::pads::emulation::FaceButtonLayout;
        let busy = op_busy || running || launch_pending || f.app.state.launching == Some(id)
            || installed.as_ref().is_some_and(|g| !matches!(
                g.state, model::InstallState::Installed | model::InstallState::UpdateRequired));
        let target_id = Id::unique(("properties-controller-target", id));
        let face_id = Id::unique(("properties-controller-face", id));
        // The exact observed copy is part of this visit. Never authorize an
        // owned-but-uninstalled title, a missing manual volume or a duplicate.
        let rows = if f.app.local.installations.is_empty() { &f.app.local.games }
            else { &f.app.local.installations };
        let verified_copy = exact_policy_copy(installed.as_ref(), rows, id);
        let native_access = controller_scope.is_some() && policy_access && !busy && !f.app.exiting
            && crate::offline_ui::matches_session(&f.app.state, properties_owner) && verified_copy.is_some();
        let policy_scope = controller_scope.filter(|_| native_access).map(|key| game_input::PolicyScope {
            visit: controller_copy_scope(key, verified_copy).with((f.app.qam_identity_epochs(),
                f.app.state.connection_attempt, verified_copy.map(|g| g.size_on_disk))),
            app: id, revision: preferences_revision,
        });
        let can_confirm = native_access && accepts_input(ui) && !restoring_outer && ui.is_enabled();
        // This is a presentation bookmark, not authorization. The worker still
        // owns the entire read/compare/save/readback transaction.
        #[derive(Clone, Copy)]
        struct SavingRow {
            scope: game_input::PolicyScope,
            row: Id,
            frame: u64,
            accepted_frame: u64,
            keep_focus: bool,
            receipt: Option<u64>,
        }
        let bookmark_key = Id::new(("properties-native-save-row", ui.ctx().viewport_id()));
        let bookmark_allowed = native_access && ui.is_enabled() && ui.is_visible()
            && !restoring_outer && dropdown_session.is_none() && active_dropdown.is_none();
        let mut bookmark = ui.ctx().data(|data| data.get_temp::<SavingRow>(bookmark_key))
            .filter(|saved| bookmark_allowed && Some(saved.scope) == policy_scope
                && saved.frame <= frame
                && frame <= saved.frame.saturating_add(1));
        let io = game_input::property_policy_view(ui.ctx(), policy_scope, can_confirm);
        if let Some(saved) = bookmark.as_mut() {
            // A fresh load (including one caused by an intervening visit) is
            // not the receipt for this write, even if it uses the same app.
            if !io.saving && !io.save_failed && io.read.is_none() {
                bookmark = None;
            } else if saved.receipt.is_some_and(|receipt| receipt < frame) && !io.save_failed {
                bookmark = None;
            } else {
                saved.frame = frame;
                saved.keep_focus &= bp.focus.current == Some(saved.row);
                if !io.saving && frame > saved.accepted_frame && saved.receipt.is_none() {
                    saved.receipt = Some(frame);
                }
            }
        }
        // A retained pass might immediately follow the accepting pass. Treat
        // the entire receipt frame as read-only, including pointer release.
        let fencing = bookmark.is_some_and(|saved| saved.accepted_frame == frame || saved.receipt == Some(frame));
        let failed_row = bookmark.filter(|_| io.save_failed).map(|saved| saved.row);
        let editable = native_access && (io.read.is_some() || io.failed) && !fencing;
        let native_scope = policy_scope.filter(|_| editable && can_confirm)
            .map(|scope| scope.visit.with(scope.revision));
        if !native_access && ui.is_enabled() && matches!(bp.focus.current, Some(key) if key == target_id || key == face_id) {
            bp.focus.take_press();
            bp.focus.current = Some(GamePropertiesTab::Controller.id());
            bp.focus.by_pointer = false;
            bp.focus.set_first_page_entry(false);
        }
        let waiting = if !native_access { t!("Not verified") } else if io.failed { t!("Retry") }
            else if io.saving { t!("Saving…") } else { t!("Loading…") };
        let failure = t!("Could not save controller settings.");
        let (target_value, target_detail) = io.read.as_ref().map(|v| v.target_readout())
            .unwrap_or_else(|| (waiting, if io.failed { t!("Not verified") } else { waiting }.to_owned()));
        let override_face = io.read.as_ref().is_some_and(|v| v.device_face_override());
        let face = io.read.as_ref().map(|v| v.effective_face());
        let face_label = face.map(game_input::face_layout_label).unwrap_or(waiting);
        let face_origin = io.read.as_ref().map(|v| v.face_scope_label());
        let mut accepted = false;
        for (row, title, readout, subtitle, row_scope) in [
            (target_id, t!("Virtual controller target"), target_value, None,
                native_scope.map(|key| key.with(("native-target",
                    io.read.as_ref().and_then(|v| v.review.pref.target), target_value, &target_detail)))),
            (face_id, t!("Controller button labels"), face_label, face_origin,
                native_scope.map(|key| key.with(("native-face", face, override_face, face_label, face_origin)))),
        ] {
            let other_failure = failed_row.is_some_and(|origin| origin != row);
            let row_reason = if failed_row == Some(row) && fencing { Some(failure) }
                else if other_failure { Some(t!("Not verified")) }
                else if fencing { Some(subtitle.unwrap_or_default()) }
                else if !editable || accepted { Some(if busy { t!("Busy") } else { waiting }) }
                else { None };
            let subtitle = if failed_row == Some(row) { Some(failure) } else { subtitle };
            let value = if other_failure { t!("Not verified") } else { readout };
            let scope = row_scope.filter(|_| row_reason.is_none());
            let mut keep_focus = bookmark.is_some_and(|saved| saved.row == row && saved.keep_focus
                && (io.saving || fencing));
            let (activated, bottom) = selector(ui, &mut bp.focus, row, y,
                if row == target_id && row_reason.is_none() && subtitle.is_none() { card_single_h } else { card_detail_h },
                title, subtitle, value, row_reason, scope, &mut keep_focus);
            y = bottom + if odin_body { card_gap } else if row == target_id { 6.0 * s } else { 0.0 };
            if (io.saving || fencing) && let Some(saved) = bookmark.as_mut().filter(|saved| saved.row == row) {
                saved.keep_focus &= keep_focus;
            }
            if !activated || accepted { continue; }
            let Some(scope) = policy_scope.filter(|_| scope.is_some()) else { continue; };
            if row == face_id && override_face {
                // Existing standalone editor: opening never writes a per-game policy.
                if client::preferences_revision() == scope.revision {
                    open_device_preferences(bp, ui, f.app.state.steam_id, id, DeviceTarget::Face, f.now);
                }
                continue;
            }
            let choice = if row == target_id { io.read.as_ref().map(|v| v.next_target()) }
                else { face.map(|face| game_input::VirtualReviewChoice::Face(match face {
                    FaceButtonLayout::XboxABXY => FaceButtonLayout::NintendoABXY,
                    FaceButtonLayout::NintendoABXY => FaceButtonLayout::XboxABXY,
                })) };
            accepted = game_input::decide_property_policy(ui.ctx(), scope, io.read.as_ref(), choice);
            if accepted {
                // Retry passes no previous receipt and no choice: only a read.
                bookmark = choice.is_some().then_some(SavingRow {
                    scope, row, frame, accepted_frame: frame,
                    keep_focus: bp.focus.current == Some(row), receipt: None,
                });
            }
        }
        if !ui.ctx().will_discard() {
            ui.ctx().data_mut(|data| {
                if let Some(saved) = bookmark { data.insert_temp(bookmark_key, saved); }
                else { data.remove::<SavingRow>(bookmark_key); }
            });
        }
        // Keep both actionable selectors adjacent; target/capability details
        // are secondary, non-interactive and still fully readable below them.
        let detail_pad = (12.0 * s).min(width * 0.08);
        let detail_w = (width - 2.0 * detail_pad).max(1.0);
        let detail_ink = SpPalette::GREYNEUTRAL_12;
        let details = format!("{} · {}\n{target_detail}", t!("Virtual controller target"), t!("Details"));
        let detail_galley = game_input::layout_target_property_detail(ui.painter(), details, s, detail_w);
        let detail_rect = Rect::from_min_size(pos2(left + detail_pad, y + 4.0 * s),
            vec2(detail_w, detail_galley.size().y));
        let detail_clip = clip.intersect(detail_rect).intersect(ui.clip_rect());
        if detail_clip.is_positive() {
            ui.painter().with_clip_rect(detail_clip).galley(detail_rect.min, detail_galley, detail_ink);
        }
        y = detail_rect.bottom() + if odin_body { card_gap } else { 6.0 * s };
    }

    if !odin_body {
        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
        y += row_h;
        restoring_outer = configurator_available && bp.controller_property_link_geometry(
            live, id, origin, frame, r, clip.intersect(ui.clip_rect()));
        let active_link_scope = link_scope.filter(|_| !restoring_outer);
        configuration_activated = guarded_complete_property_row(
            ui, &mut bp.focus, origin, r, clip, active_link_scope, |ui, focus| {
                let caption = t!("Controller settings");
                if active_link_scope.is_some() {
                    primitives::sp_row_action(ui, focus, origin, r, clip, caption,
                        None, None, false, s).activated
                } else {
                    paint_readonly_property_preference(ui, focus, origin, r, clip, configurator_available,
                        |ui, focus| {
                            primitives::sp_row_action(ui, focus, origin, r, clip, caption,
                                (!configurator_available).then(|| t!("Not verified")), None, false, s);
                        });
                    false
                }
            },
        );
    }
    if restoring_outer {
        bp.preferred = Some(origin);
        bp.focus.take_press();
    } else if configuration_activated && ui.is_enabled() && !ui.ctx().will_discard()
        && let Some(live) = live.filter(|_| link_scope.is_some())
    {
        bp.open_controller_from_properties(id, Some(live), origin, f.now);
    } else if retire_link_focus && ui.is_enabled()
        && bp.focus.current.is_none_or(|current| current == origin)
    {
        let fallback = if reason.is_none() { steam_input_id } else { GamePropertiesTab::Controller.id() };
        bp.focus.take_press();
        bp.focus.current = Some(fallback);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
        bp.focus.set_first_page_entry(false);
        bp.preferred = Some(fallback);
    }
}
