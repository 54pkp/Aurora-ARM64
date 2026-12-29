{
            use super::super::settings::recording_property_input::{
                RecordingPropertyInput, RecordingPropertyRow as Row, RecordingPropertyRows as Rows,
                recording_property_presentation_scope, recording_property_presentation_is_current,
                recording_property_stack, recording_property_info_layout, recording_property_exit_focus,
                recording_replay_instruction, recording_property_input_pass,
                recording_property_action_layout, recording_property_review_visible, RecordingPropertyActionLayout,
                recording_property_replay_retention, RecordingPropertyPickerWitness,
            };
            use super::super::settings::property_input::{
                PropertyCommit, commit_property_value, recording_preference_readout,
                recording_wrapped_galley,
            };
            use super::super::system::recording::{RecordingManager, RecordingMode, RecordingState};
            use super::super::{PropertyRecordingAction, RecordingUiAction};
            use crate::app::client_lifecycle::{RecordingSurface, RecentRecordingState};
            let (global_mode, buffer_minutes) = {
                let manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                let config = manager.config();
                (config.mode, config.buffer_minutes)
            };
            use super::super::{GameRecordingPolicy, RecordingPolicyDropdown};
            let policy = super::super::game_recording_policy(f.app, id);
            // The saved choice is not capture permission or a running session.
            let preference = recording_preference_readout(global_mode, policy);
            let mode = preference.effective;
            let title = if global_mode==RecordingMode::Off {t!("Background recording")} else {t!("Recording mode")};
            let options = GameRecordingPolicy::OPTIONS.map(|choice| match choice {
                GameRecordingPolicy::Inherit => t!("Use global settings"),
                GameRecordingPolicy::Disabled => t!("Off"),
                GameRecordingPolicy::RequestManual => t!("Manual recording"),
                GameRecordingPolicy::RequestBackground => t!("Background recording"),
            });
            let policy_id = Id::unique(("bp-game-recording-policy", id));
            let settings_id = Id::unique(("bp-game-recording-settings", id));
            let key = super::super::recording_policy_dropdown_key();
            let input_key = key.with("input");
            let witness_key = key.with("preference-picker-witness");
            let owner = super::super::signed_recording_owner(f.app);
            let live_scope = live_properties_dropdown_scope(bp, ui, id, owner, has_inline_confirm);
            let ui_locale = i18n::language().code();
            let presentation_scope = |scope, locale| {
                recording_property_presentation_scope(scope, locale, &snap.language)
            };
            let preference_opener = property_preference_key(bp,ui,id,owner,&f.app.state,has_inline_confirm);
            let preference_scope = preference_opener.map(|scope| presentation_scope(scope, ui_locale));
            let mode_code = |mode| match mode { RecordingMode::Off => 0u8, RecordingMode::Manual => 1, RecordingMode::Background => 2 };
            let policy_index = preference.selected;
            let identity = preference_scope.zip(policy_index).map(|(scope,index)| scope.with((mode_code(global_mode),index)));
            let policy_ready = live_scope.is_some() && identity.is_some() && preference.editable;
            let reset_recording_focus = |focus: &mut Focus, next: Option<Id>| {
                focus.take_press();
                focus.current = next;
                focus.by_pointer = false;
                focus.moved = true;
                focus.set_first_page_entry(false);
            };
            let (current, witness) = ui.ctx().data(|d| (d.get_temp::<RecordingPolicyDropdown>(key),
                d.get_temp::<RecordingPropertyPickerWitness>(witness_key)));
            let input_unfenced = !focus_rebased && !retired_dropdown && !controller_handoff
                && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
            let mut dropdown = current.filter(|sheet| !controller_handoff
                && live_scope.is_some_and(|scope|
                    scope.owner == sheet.owner && scope.app == sheet.app_id && scope.visit == sheet.visit)
                && frame.checked_sub(sheet.frame).is_some_and(|age| age <= 1) && policy == Ok(sheet.initial)
                && policy_ready
                && witness.is_some_and(|shown| shown.is_current(preference_opener, identity)));
            let picker_retired = current.is_some() && dropdown.is_none();
            if picker_retired {
                ui.ctx().data_mut(|d| {
                    d.remove::<RecordingPolicyDropdown>(key);
                    d.remove::<PropertiesDropdownInput>(input_key);
                    d.remove::<RecordingPropertyPickerWitness>(witness_key);
                });
                // The shared temp key can still hold another game's picker.
                // Retiring it must not steal this page's current rail/row focus.
                if witness.is_some_and(|shown| shown.owns_opener(preference_opener)) {
                    let next = recording_property_exit_focus(property_view_clear(bp, ui, id, has_inline_confirm),
                        policy_ready, policy_id, settings_id);
                    reset_recording_focus(&mut bp.focus, next);
                }
            }
            if let Some(mut sheet) = dropdown.take() {
                // Same focused owner/app/visit and unchanged original choice.
                // Exclusive modal body; no other recording action can run.
                let mut input = ui.ctx().data(|d| d.get_temp::<PropertiesDropdownInput>(input_key)).unwrap_or_default();
                let selected = GameRecordingPolicy::OPTIONS.iter().position(|p| *p == sheet.initial).unwrap_or(0);
                let before_paint = (bp.focus.current, bp.focus.by_pointer, bp.focus.moved);
                let allow_picker_input = input_unfenced && recording_property_input_pass(ui.ctx());
                if !allow_picker_input {
                    bp.focus.take_press();
                    input.block_activation(frame);
                }
                let outcome = show_properties_adaptive_picker(ui, &mut bp.focus, orig_view,
                    key.with(identity), super::gap5_geometry::Menu::Gyro,
                    &options, Some(selected), s, title, &mut input);
                let retain_choice = !allow_picker_input || !recording_property_input_pass(ui.ctx());
                if retain_choice {
                    // The picker can still report outside dismissal or a
                    // widget outcome while painting a throwaway layout.
                    // Keep the real sheet and require a fresh press.
                    input.block_activation(frame);
                    bp.focus.take_press();
                    (bp.focus.current, bp.focus.by_pointer, bp.focus.moved) = before_paint;
                }
                if retain_choice || outcome == SpDropdownOutcome::Open {
                    sheet.frame = frame;
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(key, sheet);
                        d.insert_temp(input_key, input);
                    });
                } else {
                    if let SpDropdownOutcome::Selected(i) = outcome
                        && let Some(&next) = GameRecordingPolicy::OPTIONS.get(i)
                    {
                        // The master mode and signed login may change while a
                        // picker paints. Recheck before the real owner CAS.
                        let global_now=RecordingManager::global().lock().unwrap_or_else(|e|e.into_inner()).config().mode;
                        let owner_now=super::super::signed_recording_owner(f.app);
                        let scope_now = property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm);
                        let current = (global_now == global_mode && global_now != RecordingMode::Off
                            && recording_property_presentation_is_current(preference_scope, scope_now,
                                i18n::language().code(), &snap.language)
                            && owner_now == Some(sheet.owner))
                            .then(|| super::super::game_recording_policy(f.app, id).ok()).flatten();
                        let result = commit_property_value(&sheet.initial, current, next, |wanted| -> Result<Option<GameRecordingPolicy>, &'static str> {
                            super::super::set_game_recording_policy(
                                f.app, sheet.owner, id, sheet.initial, *wanted,
                            )?;
                            Ok(super::super::game_recording_policy(f.app, id).ok())
                        });
                        let reason = match result {
                            PropertyCommit::Unchanged | PropertyCommit::Verified => None,
                            PropertyCommit::Stale => Some("Recording state changed"),
                            PropertyCommit::Failed(reason) => Some(reason),
                            PropertyCommit::Unverified => Some("Capture settings unavailable"),
                        };
                        if let Some(reason) = reason {
                            f.actions.push(extensions::Action::Toast(i18n::tr(reason).into()));
                        }
                    }
                    ui.ctx().data_mut(|d| {
                        d.remove::<RecordingPolicyDropdown>(key);
                        d.remove::<PropertiesDropdownInput>(input_key);
                        d.remove::<RecordingPropertyPickerWitness>(witness_key);
                    });
                    // Restore only a real opener after the terminal reread.
                    // The master can turn Off or the signed page can retire
                    // during this picker; never leave stale policy focus.
                    let master_now=RecordingManager::global().lock().unwrap_or_else(|e|e.into_inner()).config().mode;
                    let owner_now=super::super::signed_recording_owner(f.app);
                    let scope_now=property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm);
                    let ready_now=recording_property_presentation_is_current(preference_scope,scope_now,
                        i18n::language().code(),&snap.language)
                        && recording_preference_readout(master_now,super::super::game_recording_policy(f.app,id)).editable;
                    let next=recording_property_exit_focus(property_view_clear(bp,ui,id,has_inline_confirm),
                        ready_now,policy_id,settings_id);
                    reset_recording_focus(&mut bp.focus, next);
                    ui.ctx().request_repaint();
                }
                return (y - top + 36.0 * s).max(orig_view.height());
            }
            // Preferences describe intent, not a live grant. Only a matched,
            // current game launch may describe a recording or supply runtime rows.
            let ctl = super::super::recording_controls(f.app, RecordingSurface::Settings);
            let launch = super::super::recording_identity(f.app)
                .filter(|&(who, game, _)| owner == Some(who) && game == id);
            let runtime_current = policy_ready && mode != RecordingMode::Off
                && ctl.app_id == Some(id) && ctl.mode == mode && launch.is_some();
            let state = ctl.state.as_ref().filter(|_| runtime_current);
            let state_app = match state {
                Some(RecordingState::Recording { app_id, .. }) => *app_id,
                _ => None,
            };
            let active = state_app == Some(id);
            let idle = matches!(state, Some(RecordingState::Idle));
            let unavailable = match state {
                Some(RecordingState::Unavailable { reason }) => Some(*reason),
                _ => None,
            };
            let saving = matches!(state, Some(RecordingState::Saving))
                || runtime_current && matches!(ctl.recent, Some(RecentRecordingState::Saving));
            // Read cached native readiness for this exact candidate only. A
            // known missing backend must not masquerade as reviewable; an
            // unknown cache neither proves support nor creates a live grant.
            let backend_unavailable = if runtime_current && idle && ctl.can_review && !ctl.reviewing
                && !ctl.awaiting_return && !ctl.review_elsewhere && ctl.manual_ticket.is_none()
            {
                f.app.recording_ui.target(launch).and_then(|target| {
                    let manager = RecordingManager::try_global()?.try_lock().ok()?;
                    let (_, readiness) = manager.try_qam_readback(target)?;
                    readiness.err()
                })
            } else { None };
            let review_eligible = idle && ctl.can_review && backend_unavailable.is_none();
            let runtime_scope = identity.zip(launch).filter(|_| runtime_current).map(|(scope, launch)| {
                scope.with((launch, state_app, idle, unavailable, saving, ctl.manual_ticket,
                    review_eligible, ctl.reviewing, ctl.awaiting_return, ctl.review_elsewhere, ctl.can_revoke))
            });
            let clean_input = input_unfenced && !picker_retired && recording_property_input_pass(ui.ctx());
            let view_clear = property_view_clear(bp, ui, id, has_inline_confirm);
            let fallback = if policy_ready { policy_id } else { settings_id };
            if !policy_ready && bp.focus.current == Some(policy_id) {
                reset_recording_focus(&mut bp.focus, view_clear.then_some(fallback));
            }
            // Global Off remains a master ceiling, not a write of per-game Off.
            let mode_label = if global_mode != RecordingMode::Off && policy.is_err() { t!("Unavailable") } else { match mode {
                RecordingMode::Off => t!("Off"),
                RecordingMode::Manual => t!("Manual"),
                RecordingMode::Background => t!("Background"),
            } };
            if !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Game Recording"), s);
                y = hdr.bottom() + 4.0 * s;
            }
            bp.preferred = Some(fallback);
            // Navigation is still available when the master is Off; it does
            // not grant capture. Require the same complete visible row.
            let settings_scope = (view_clear && clean_input).then(|| Id::new((
                id, f.app.state.launch_epoch, bp.page_since.to_bits(), bp.page_focus_epoch,
                ui.ctx().viewport_id(), identity, mode_code(global_mode), runtime_scope,
                ui_locale, snap.language.as_str(),
            )));
            let reason = if global_mode == RecordingMode::Off { t!("Enable recording in Settings first") }
                else if policy.is_err() { t!("Capture settings unavailable") }
                else if mode == RecordingMode::Off { t!("Recording off") }
                else if ctl.app_id == Some(id) && ctl.mode != mode { t!("Recording state changed") }
                else if !runtime_current { t!("No authorized game recording session") }
                else if saving { t!("Saving") }
                else if ctl.awaiting_return { t!("Return to the game to start recording") }
                else if ctl.manual_ticket.is_some() { t!("Manual recording stopped. Save or discard this recording.") }
                else if active { t!("Recording") }
                else if let Some(reason) = unavailable.and_then(|_| state.and_then(|state| recording_status_for_app(state, id))) {
                    i18n::tr(reason)
                }
                else if let Some(reason) = backend_unavailable { i18n::tr(reason) }
                else if ctl.review_elsewhere { t!("Finish the current recording review first.") }
                else if ctl.reviewing || review_eligible { t!("Recording requires your confirmation") }
                else { t!("No active recording") };
            let policy_cue = if runtime_current && (active || ctl.can_revoke || ctl.reviewing
                || ctl.awaiting_return || ctl.review_elsewhere || ctl.manual_ticket.is_some())
            {
                t!("Changing recording mode ends the current authorization.")
            } else { t!("Capture settings") };
            let rec_act = if odin_body {
                let heading = t!("Game Recording");
                let manage_label = t!("Manage Game Recording");
                let master_off = global_mode == RecordingMode::Off;
                let status_text = if master_off { t!("Game recording is disabled for all games.") } else { reason };
                let hint = if master_off {
                    Some(reason)
                } else if runtime_current {
                    match ctl.recent {
                        Some(RecentRecordingState::Failed { reason }) => Some(reason.message()),
                        _ => None,
                    }
                } else {
                    None
                };
                let pad = (12.0 * s).min(width * 0.08);
                let inner_w = (width - 2.0 * pad).max(1.0);
                let gap = 12.0 * s;
                let stacked = inner_w < 350.0 * s;
                let title_font = w::font(SpTypography::FIELD_LABEL * s);
                let desc_font = w::font(SpTypography::FIELD_DESC * s);
                let painter = ui.painter();
                let btn_w = (paint::text_width(painter, manage_label, title_font.clone()) + 32.0 * s)
                    .clamp(160.0 * s, 300.0 * s)
                    .min(if stacked { inner_w } else { inner_w * 0.45 });
                let text_w = if stacked { inner_w } else { inner_w - btn_w - gap };
                let title_galley = recording_wrapped_galley(painter, heading, title_font.clone(), text_w);
                let status_galley = recording_wrapped_galley(painter, status_text, desc_font.clone(), text_w);
                let hint_galley = hint.map(|hint| recording_wrapped_galley(painter, hint, desc_font, text_w));
                let manage_galley = recording_wrapped_galley(painter, manage_label, title_font, btn_w - 16.0 * s);
                let status_top = title_galley.size().y + 4.0 * s;
                let hint_top = status_top + status_galley.size().y + 12.0 * s;
                let text_h = hint_galley.as_ref().map_or(status_top + status_galley.size().y,
                    |galley| hint_top + galley.size().y);
                let btn_h = (40.0 * s).max(manage_galley.size().y + 12.0 * s);
                let content_h = if stacked { text_h + gap + btn_h } else { text_h.max(btn_h) };
                let min_h = if master_off { 96.0 * s } else { card_detail_h };
                let row = Rect::from_min_size(pos2(left, y), vec2(width, min_h.max(content_h + 24.0 * s)));
                let text_at = pos2(row.left() + pad, row.top() + 12.0 * s);
                let button_top = text_at.y + if stacked { text_h + gap } else { 0.0 };
                let button = Rect::from_min_size(pos2(row.right() - pad - btn_w, button_top),
                    vec2(btn_w, btn_h));
                y = row.bottom() + card_gap;
                guarded_complete_property_row(ui, &mut bp.focus, settings_id, button, clip, settings_scope, |ui, focus| {
                    let hit = focus.item(ui, settings_id, button, clip, Place::Page);
                    record_qa_focus_label(settings_id, button, clip, hit.focused, manage_label);
                    if hit.focused { focus.hide_ring(); }
                    if let Some(response) = hit.response { response.on_hover_cursor(egui::CursorIcon::PointingHand); }
                    let visible = row.intersect(clip).intersect(ui.clip_rect());
                    if visible.is_positive() {
                        let p = ui.painter().with_clip_rect(visible);
                        let radius = primitives::corner_radius(2.0 * s);
                        let card = if hit.focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 };
                        let title_ink = if hit.focused { SpPalette::HIGH_EMPHASIS } else { SpPalette::FIELD_LABEL };
                        let desc_ink = if hit.focused { SpPalette::FIELD_LABEL } else { SpPalette::GREYNEUTRAL_12 };
                        let (btn_fill, btn_ink) = if hit.focused { (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK) }
                            else { (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::FIELD_LABEL) };
                        p.rect_filled(row, radius, card);
                        p.rect_filled(button, radius, btn_fill);
                        paint::line_galley(&p, text_at, Align2::LEFT_TOP, heading, title_galley, title_ink);
                        paint::line_galley(&p, text_at + vec2(0.0, status_top), Align2::LEFT_TOP,
                            status_text, status_galley, desc_ink);
                        if let (Some(hint), Some(galley)) = (hint, hint_galley) {
                            paint::line_galley(&p, text_at + vec2(0.0, hint_top), Align2::LEFT_TOP,
                                hint, galley, desc_ink);
                        }
                        paint::line_galley(&p, button.center(), Align2::CENTER_CENTER,
                            manage_label, manage_galley, btn_ink);
                    }
                    hit.activated
                })
            } else {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                y += row_h;
                guarded_complete_property_row(ui,&mut bp.focus,settings_id,r,clip,settings_scope,|ui,focus|
                    primitives::sp_row_action(ui, focus, settings_id, r, clip,
                        t!("Game Recording"), Some(reason),
                        Some(t!("Manage Game Recording")), false, s).activated)
            };
            if rec_act && recording_property_input_pass(ui.ctx()) {
                bp.open_property_recording_settings(ui.ctx(), f, id);
                return (y - top + 36.0 * s).max(orig_view.height());
            }
            let policy_value = if global_mode == RecordingMode::Off { t!("Disabled") } else {
                policy_index.map(|idx| options[idx]).unwrap_or(t!("Unavailable"))
            };
            // Keep the normal right-hand well, but measure narrow/large-text
            // rows before placing controls. The well owns the stacked hit.
            let policy_input_scope = identity.filter(|_| policy_ready && clean_input)
                .map(|scope| scope.with(runtime_scope));
            let policy_act = if odin_body {
                let p = ui.painter();
                let pad = (12.0 * s).min(width * 0.08);
                let inner = (width - 2.0 * pad).max(1.0);
                let title_font = w::font(SpTypography::FIELD_LABEL * s);
                let cue_font = w::font(SpTypography::FIELD_DESC * s);
                let cue = if policy_ready { policy_cue } else if global_mode == RecordingMode::Off {
                    t!("This game will not be recorded.")
                } else if policy.is_err() {
                    t!("Capture settings unavailable")
                } else { t!("Unavailable") };
                let value_w = paint::text_width(p, policy_value, title_font.clone());
                let well_w = (if policy_ready { (value_w + 48.0 * s).clamp(250.0 * s, 290.0 * s) }
                    else { 250.0 * s }).min(inner * 0.5);
                let inline_left = (inner - well_w - 12.0 * s).max(1.0);
                let stacked = recording_property_stack(
                    paint::text_width(p, title, title_font.clone()),
                    paint::text_width(p, cue, cue_font.clone()),
                    value_w + 36.0 * s, inline_left, well_w,
                );
                let well_w = if stacked { inner } else { well_w };
                let text_w = if stacked { inner } else { inline_left };
                let face_pad = (12.0 * s).min(well_w * 0.12);
                let arrow_lane = (24.0 * s).min(well_w * 0.23);
                let label = recording_wrapped_galley(p, title, title_font.clone(), text_w);
                let sub = recording_wrapped_galley(p, cue, cue_font, text_w);
                let value = recording_wrapped_galley(p, policy_value, title_font,
                    (well_w - face_pad - arrow_lane).max(1.0));
                let line_gap = 4.0 * s;
                let text_h = label.size().y + line_gap + sub.size().y;
                let well_h = (40.0 * s).max(value.size().y + 12.0 * s);
                let content_h = if stacked { text_h + 8.0 * s + well_h } else { text_h.max(well_h) };
                let row = Rect::from_min_size(pos2(left,y),
                    vec2(width, card_detail_h.max(content_h + 20.0 * s)));
                let text_top = if stacked { row.top() + 10.0 * s } else { row.center().y - text_h * 0.5 };
                let well_top = if stacked { text_top + text_h + 8.0 * s } else { row.center().y - well_h * 0.5 };
                let well = Rect::from_min_size(pos2(row.right() - pad - well_w, well_top),
                    vec2(well_w, well_h));
                let hit_rect = if stacked { well } else { row };
                y = row.bottom() + card_gap;
                let draw = |ui: &mut Ui, focus: &mut Focus| {
                    let hit = policy_ready.then(|| focus.item(ui, policy_id, hit_rect, clip, Place::Page));
                    let focused = hit.as_ref().is_some_and(|hit| hit.focused);
                    if let Some(hit) = &hit {
                        record_qa_focus_label(policy_id, hit_rect, clip, focused, title);
                        if focused { focus.hide_ring(); }
                        if let Some(response) = hit.response.clone() {
                            response.on_hover_cursor(egui::CursorIcon::PointingHand);
                        }
                    }
                    let visible = row.intersect(clip).intersect(ui.clip_rect());
                    if visible.is_positive() {
                        let p = ui.painter().with_clip_rect(visible);
                        let radius = primitives::corner_radius(2.0 * s);
                        p.rect_filled(row, radius, if focused { SpPalette::SETTINGS_FOCUS_END } else { SpPalette::GREYNEUTRAL_6 });
                        let text = if !policy_ready { SpPalette::GREYNEUTRAL_10 } else if focused {
                            SpPalette::HIGH_EMPHASIS
                        } else { SpPalette::FIELD_LABEL };
                        let description = if !policy_ready { text } else { SpPalette::GREYNEUTRAL_12 };
                        let (fill, ink) = if !policy_ready { (Color32::from_rgb(19, 20, 24), text) }
                            else if focused { (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK) }
                            else { (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::FIELD_LABEL) };
                        p.rect_filled(well, radius, fill);
                        paint::line_galley(&p, pos2(left+pad,text_top), Align2::LEFT_TOP,
                            title, label.clone(), text);
                        paint::line_galley(&p, pos2(left+pad,text_top+label.size().y+line_gap),
                            Align2::LEFT_TOP, cue, sub, description);
                        paint::line_galley(&p, pos2(well.left()+face_pad,well.center().y),
                            Align2::LEFT_CENTER, policy_value, value, ink);
                        let tip = pos2(well.right() - arrow_lane * 0.5, well.center().y);
                        let size = (5.0 * s).min(well.width() * 0.08);
                        p.add(egui::Shape::convex_polygon(vec![
                            tip + vec2(-size, -size * 0.45), tip + vec2(size, -size * 0.45), tip + vec2(0.0, size * 0.55)
                        ], ink, Stroke::NONE));
                    }
                    hit.is_some_and(|hit| hit.activated)
                };
                guarded_complete_property_row(ui,&mut bp.focus,policy_id,hit_rect,clip,policy_input_scope,draw)
            } else {
                let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                y = row.bottom();
                if !policy_ready {
                    ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(policy_id.with("complete-row-input")));
                    paint_locked_property(ui, &mut bp.focus, policy_id, row, clip, title, policy_value, odin_body, s);
                    false
                } else {
                    guarded_complete_property_row(ui,&mut bp.focus,policy_id,row,clip,policy_input_scope,|ui,focus|
                        primitives::sp_row_action(ui,focus,policy_id,row,clip,title,
                            Some(policy_cue),Some(policy_value),false,s).activated)
                }
            };
            if policy_act && recording_property_input_pass(ui.ctx())
                && let (Some(scope), Ok(initial), Some(identity), Some(opener)) =
                    (live_scope, policy, identity, preference_opener)
            {
                // This activation opens a chooser only; no mode or capture write.
                bp.focus.take_press();
                ui.ctx().data_mut(|d| {
                    d.insert_temp(key, RecordingPolicyDropdown { owner: scope.owner, app_id: id,
                        visit: scope.visit, initial, frame });
                    d.insert_temp(witness_key, RecordingPropertyPickerWitness::new(opener, identity));
                    d.remove::<PropertiesDropdownInput>(input_key);
                });
                ui.ctx().request_repaint();
                return (y - top + 36.0 * s).max(orig_view.height());
            }

            // Narrow native windows and large text can leave OdinWide.
            // Preserve the classic inline face when it fits; measure long
            // instructions and failure reasons in both presentations.
            let paint_recording_info = |ui: &Ui, top: f32, label: &str, value: &str| {
                let (minimum_height, inset) = if odin_body {
                    (card_detail_h, (12.0 * s).min(width * 0.08))
                } else {
                    (row_h, 14.0 * s)
                };
                let info = recording_property_info_layout(
                    ui.painter(), label, value, w::font(SpTypography::FIELD_LABEL * s),
                    w::font(SpTypography::ACTIVITY_META * s), width, minimum_height, s, inset,
                );
                if !odin_body && !info.stacked {
                    let row = Rect::from_min_size(pos2(left, top), vec2(width, row_h));
                    primitives::sp_row_info(ui.painter(), row, label, value, s);
                    return row.bottom();
                }
                let row = Rect::from_min_size(pos2(left, top), vec2(width, info.height));
                let visible = row.intersect(clip).intersect(ui.clip_rect());
                if visible.is_positive() {
                    let p = ui.painter().with_clip_rect(visible);
                    let label_ink = if odin_body {
                        p.rect_filled(row, primitives::corner_radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
                        SpPalette::FIELD_LABEL
                    } else {
                        p.line_segment([row.left_bottom(), row.right_bottom()],
                            Stroke::new(s.max(1.0), SpPalette::FIELD_SEPARATOR));
                        SpPalette::GREYNEUTRAL_12
                    };
                    if info.stacked {
                        let content_h = info.label.size().y + info.line_gap + info.value.size().y;
                        let text_top = row.center().y - content_h * 0.5;
                        let value_top = text_top + info.label.size().y + info.line_gap;
                        paint::line_galley(&p, pos2(row.left() + info.pad, text_top),
                            Align2::LEFT_TOP, label, info.label, label_ink);
                        paint::line_galley(&p, pos2(row.left() + info.pad, value_top),
                            Align2::LEFT_TOP, value, info.value, SpPalette::HIGH_EMPHASIS);
                    } else {
                        paint::line_galley(&p, pos2(row.left() + info.pad, row.center().y),
                            Align2::LEFT_CENTER, label, info.label, label_ink);
                        paint::line_galley(&p, pos2(row.right() - info.pad, row.center().y),
                            Align2::RIGHT_CENTER, value, info.value, SpPalette::HIGH_EMPHASIS);
                    }
                }
                row.bottom() + if odin_body { card_gap } else { 0.0 }
            };

            // An explicit saved choice remains visible under master Off,
            // independent of the effective-disabled dropdown and capture grant.
            let mode_detail = if global_mode == RecordingMode::Off {
                match policy {
                    Ok(GameRecordingPolicy::Inherit) => None,
                    Ok(_) => policy_index.map(|idx| (t!("Saved recording preference"), options[idx])),
                    Err(_) => Some((t!("Saved recording preference"), t!("Unavailable"))),
                }
            } else {
                Some((mode_label, reason))
            };
            if let Some((label, detail)) = mode_detail {
                y = paint_recording_info(ui, y, label, detail);
            }
            let visit = bp.page_since.to_bits();
            // Review lifetime requires at least one real complete row of the
            // review body, not policy availability alone. The native root
            // validates each exact action's separate prepaint/release witness.
            let rec_row_h=if odin_body {card_detail_h}else{row_h};
            let rec_row_gap=if odin_body {card_gap}else{0.0};
            let action_layout = |ui: &Ui, label: &str, value: Option<&str>| {
                recording_property_action_layout(ui.painter(),label,value.unwrap_or(label),
                    w::font(SpTypography::FIELD_LABEL*s),width,rec_row_h,s)
            };
            let action_height = |ui: &Ui,label: &str,value: Option<&str>| {
                if odin_body { action_layout(ui,label,value).height } else {rec_row_h}
            };
            // Keep the standard inline card when both captions fit. A
            // measured stacked action retains the exact same complete hit
            // row and witness; its label and action value cannot overlap.
            let paint_action = |ui: &Ui,focus: &mut Focus,row_id: Id,r: Rect,
                label: &str,value: Option<&str>,layout: &RecordingPropertyActionLayout| {
                if !layout.stacked {
                    return paint_properties_card_action(ui,focus,row_id,r,clip,label,None,value,false,s);
                }
                let hit=focus.item(ui,row_id,r,clip,Place::Page);
                record_qa_focus_label(row_id,r,clip,hit.focused,label);
                if hit.focused {focus.hide_ring();}
                if let Some(response)=hit.response {response.on_hover_cursor(egui::CursorIcon::PointingHand);}
                let visible=r.intersect(clip).intersect(ui.clip_rect());
                if visible.is_positive() {
                    let p=ui.painter().with_clip_rect(visible);
                    let radius=primitives::corner_radius(2.0*s);
                    p.rect_filled(r,radius,if hit.focused {SpPalette::SETTINGS_FOCUS_END}else{SpPalette::GREYNEUTRAL_6});
                    let x=r.left()+layout.pad;
                    let text_top=r.center().y-layout.content_height*0.5;
                    let btn_top=if layout.button_only {text_top}else {
                        paint::line_galley(&p,pos2(x,text_top),Align2::LEFT_TOP,label,
                            layout.label.clone(),if hit.focused {SpPalette::HIGH_EMPHASIS}else{SpPalette::FIELD_LABEL});
                        text_top+layout.label.size().y+layout.gap
                    };
                    let button=Rect::from_min_size(pos2(x,btn_top),
                        vec2((r.width()-2.0*layout.pad).max(1.0),layout.button_height));
                    let (fill,ink)=if hit.focused {(SpPalette::FOCUS_BG,SpPalette::FOCUS_INK)}
                        else {(Color32::from_rgb(0x44,0x46,0x4d),SpPalette::FIELD_LABEL)};
                    p.rect_filled(button,radius,fill);
                    paint::line_galley(&p,button.center(),Align2::CENTER_CENTER,
                        value.unwrap_or(label),layout.button.clone(),ink);
                }
                hit.activated
            };
            let audio_available=super::super::property_recording_audio_available();
            let cancel_h=action_height(ui,t!("Cancel"),None);
            // Both possible audio values reserve the same measured row,
            // so revealing/toggling audio never shifts the consent witness.
            let audio_h=action_height(ui,t!("Include game audio"),Some(t!("On")))
                .max(action_height(ui,t!("Include game audio"),Some(t!("Off"))));
            let confirm_h=action_height(ui,t!("Confirm recording"),Some(t!("Include game audio")))
                .max(action_height(ui,t!("Confirm recording"),Some(t!("Video only"))));
            let review_heights=if audio_available {vec![cancel_h,audio_h,confirm_h]} else {vec![cancel_h,confirm_h]};
            let body_visible=runtime_current&&ctl.manual_ticket.is_none()
                &&recording_property_review_visible(left,y,width,&review_heights,rec_row_gap,clip,ui.clip_rect());
            let reviewing=super::super::property_recording_review_state(f.app,id,visit,frame,body_visible);
            let rows = RecordingPropertyInput {
                current: runtime_current,
                manual: mode == RecordingMode::Manual,
                active,
                awaiting_return: ctl.awaiting_return,
                confirming: reviewing.map(|audio| (audio_available, audio)),
                other_review: ctl.review_elsewhere || ctl.reviewing,
                manual_ticket: ctl.manual_ticket,
                can_revoke: ctl.can_revoke,
                can_review: review_eligible,
            }.rows();
            let action_scope = runtime_scope.map(|scope| scope.with(rows));
            let focus_scope = runtime_scope.map(|scope| rows.focus_scope(scope));
            let focus_key = key.with("visible-recording-actions");
            let previous_scope = ui.ctx().data(|d| d.get_temp::<(u64, Id)>(focus_key))
                .filter(|(at, _)| frame.checked_sub(*at).is_some_and(|gap| gap <= 1))
                .map(|(_, scope)| scope);
            if rows.should_retire(bp.focus.current, id, previous_scope, focus_scope) {
                reset_recording_focus(&mut bp.focus, view_clear.then_some(fallback));
                ui.ctx().request_repaint();
            }
            ui.ctx().data_mut(|d| {
                if let Some(scope) = focus_scope { d.insert_temp(focus_key, (frame, scope)); }
                else { d.remove::<(u64, Id)>(focus_key); }
            });
            let gesture_scope = action_scope.filter(|_| clean_input);
            // Keep the root's real touch-contact proof (including a fast
            // tap within one frame). This extra latch only retires contact
            // begun before a mode/action change and waits for neutral input.
            let auth_key = key.with("authorization-input-scope");
            let authorization_ready = if matches!(rows, Rows::Review | Rows::Confirm { .. } | Rows::AwaitingReturn)
                && let Some(scope) = gesture_scope
            {
                let pointer_active = ui.input(|input| input.pointer.primary_down()
                    || input.pointer.primary_released()
                    || input.events.iter().any(|event| matches!(event, egui::Event::Touch { .. })));
                ui.ctx().data_mut(|d| {
                    let prior = d.get_temp::<PropertiesInputShown>(auth_key);
                    let shown = PropertiesInputShown::observe(prior, scope, frame, pointer_active);
                    d.insert_temp(auth_key, shown);
                    shown.ready && !shown.wait_pointer_up
                })
            } else {
                ui.ctx().data_mut(|d| d.remove::<PropertiesInputShown>(auth_key));
                false
            };
            if runtime_current {
                let mut authorization_row = |action: PropertyRecordingAction, row: Row, label: &str, value: Option<&str>| {
                    let layout=action_layout(ui,label,value);
                    let height=match row {
                        Row::ReviewCancel=>cancel_h, Row::Audio=>audio_h, Row::Confirm=>confirm_h,
                        _=>if odin_body {layout.height}else{rec_row_h},
                    };
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, height));
                    y = r.bottom() + rec_row_gap;
                    let row_id = row.id(id);
                    // Keep the native press/contact witness. The additional
                    // row scope prevents a prior mode/grant from arming it.
                    let witness = super::super::begin_property_recording_reveal(bp, f.app, ui, id, visit, action, row_id, r, clip);
                    let activated = if odin_body {
                        paint_action(ui,&mut bp.focus,row_id,r,label,value,&layout)
                    } else {
                        primitives::sp_row_action(ui, &mut bp.focus, row_id, r, clip, label, None, value, false, s).activated
                    };
                    let accepted = authorization_ready && activated && recording_property_input_pass(ui.ctx());
                    if activated && !accepted { ui.ctx().request_repaint(); }
                    match super::super::finish_property_recording_reveal(f.app, ui, witness, accepted) {
                        Ok(applied) => applied,
                        Err(reason) => {
                            if accepted { f.actions.push(extensions::Action::Toast(i18n::tr(reason).into())); }
                            false
                        }
                    }
                };
                let changed = match rows {
                    Rows::Confirm { audio_available, audio } => {
                        let cancel = authorization_row(PropertyRecordingAction::Cancel, Row::ReviewCancel, t!("Cancel"), None);
                        let audio_changed = audio_available && authorization_row(PropertyRecordingAction::Audio,
                            Row::Audio, t!("Include game audio"), Some(if audio { t!("On") } else { t!("Off") }));
                        let confirm = authorization_row(PropertyRecordingAction::Confirm, Row::Confirm,
                            t!("Confirm recording"), Some(if audio { t!("Include game audio") } else { t!("Video only") }));
                        cancel || audio_changed || confirm
                    }
                    Rows::AwaitingReturn => authorization_row(PropertyRecordingAction::Cancel, Row::AwaitingCancel,
                        t!("Cancel recording authorization"), None),
                    Rows::Review => authorization_row(PropertyRecordingAction::Review, Row::Review,
                        t!("Review recording authorization"), None),
                    _ => false,
                };
                drop(authorization_row);
                if changed {
                    bp.focus.take_press();
                    ui.ctx().request_repaint();
                } else if matches!(rows, Rows::ManualTicket(_) | Rows::Revoke) {
                    // Exact manual ticket or same-session Stop, never one as
                    // a stand-in for the other and never an inferred replay.
                    let mut runtime_row = |row: Row, label: &str| {
                        let layout=action_layout(ui,label,None);
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, if odin_body {layout.height}else{rec_row_h}));
                        y = r.bottom() + rec_row_gap;
                        let row_id = row.id(id);
                        guarded_complete_property_row(ui, &mut bp.focus, row_id, r, clip,
                            gesture_scope.map(|scope| scope.with(row)), |ui, focus| if odin_body {
                                paint_action(ui,focus,row_id,r,label,None,&layout)
                            } else {
                                primitives::sp_row_action(ui, focus, row_id, r, clip, label, None, None, false, s).activated
                            })
                    };
                    let action = match rows {
                        Rows::ManualTicket(ticket) => {
                            let save = runtime_row(Row::Save, t!("Save recording"));
                            let discard = runtime_row(Row::Discard, t!("Discard"));
                            match (save, discard) {
                                (true, false) => Some(RecordingUiAction::SaveManual(ticket)),
                                (false, true) => Some(RecordingUiAction::DiscardManual(ticket)),
                                _ => None,
                            }
                        }
                        Rows::Revoke => {
                            let label = if mode == RecordingMode::Manual { t!("Stop and save recording") }
                                else if active { t!("Stop recording") } else { t!("Revoke recording permission") };
                            runtime_row(Row::Revoke, label).then_some(RecordingUiAction::Revoke)
                        }
                        _ => None,
                    };
                    drop(runtime_row);
                    if let Some(action) = action.filter(|_| recording_property_input_pass(ui.ctx())) {
                        let live=super::super::recording_controls(f.app,RecordingSurface::Settings);
                        let live_owner=super::super::signed_recording_owner(f.app);
                        let global_now=RecordingManager::global().lock().unwrap_or_else(|e|e.into_inner()).config().mode;
                        let scope_now = property_preference_key(bp,ui,id,live_owner,&f.app.state,has_inline_confirm);
                        let same_launch=global_now==global_mode && global_now!=RecordingMode::Off
                            && launch.is_some() && super::super::recording_identity(f.app)==launch
                            && recording_property_presentation_is_current(preference_scope, scope_now,
                                i18n::language().code(), &snap.language)
                            && live_owner==owner && live.mode==mode && live.app_id==Some(id)
                            && super::super::game_recording_policy(f.app,id)==policy;
                        let same_action=match action{
                            RecordingUiAction::SaveManual(ticket)|RecordingUiAction::DiscardManual(ticket)=>
                                mode==RecordingMode::Manual&&live.manual_ticket==Some(ticket),
                            RecordingUiAction::Revoke=>live.can_revoke&&live.manual_ticket.is_none()
                                && active==matches!(live.state.as_ref(),
                                    Some(RecordingState::Recording { app_id: Some(game), .. }) if *game == id),
                            _=>false,
                        };
                        let result=if same_launch&&same_action{
                            super::super::request_recording_control(f.app,RecordingSurface::Settings,action)
                        }else{Err("Recording state changed")};
                        if let Err(reason)=result{f.actions.push(extensions::Action::Toast(i18n::tr(reason).into()));}
                        bp.focus.take_press();
                        ui.ctx().request_repaint();
                    }
                }
            }

            if runtime_current {
                // A queued save is not a published clip. Use only the scoped
                // terminal readback and exact recorded duration.
                let recent=match ctl.recent{
                    Some(RecentRecordingState::Saving)=>Some((t!("Saving"),String::new())),
                    Some(RecentRecordingState::Saved{duration_ms})=>Some((t!("Clip saved"),format!("{duration_ms} ms"))),
                    Some(RecentRecordingState::Failed { reason }) =>
                        Some((t!("Recording save not confirmed"), reason.message().to_owned())),
                    _=>None,
                };
                let instruction = recording_replay_instruction(ctl.app_id, mode, state, ctl.recent.as_ref())
                    .map(|(label, value)| (label, value.to_owned()));
                for (label,value) in recent.into_iter().chain(instruction) {
                    y = paint_recording_info(ui, y, label, &value);
                }
            }

            // Read the manager's saved preference for this game's effective
            // background mode even when the global mode is Manual. This is
            // informational and never seeds a gesture or extends a live grant.
            if let Some(minutes) = recording_property_replay_retention(mode, buffer_minutes) {
                y = paint_recording_info(ui, y,
                    &t!("Background retention preference ({min} min)", min = minutes),
                    t!("Applies to the next authorization. It can shorten but cannot extend the current authorization."));
            }
            if !super::super::property_recording_audio_available() {
                if odin_body {
                    y = paint_recording_info(ui, y, t!("Game audio"), t!("Unavailable"));
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    primitives::sp_row_info(ui.painter(), r, t!("Game audio"), t!("Unavailable"), s);
                    y = r.bottom();
                }
            }
            if odin_body {
                y = paint_recording_info(ui, y, t!("Capture settings"),
                    t!("Aurora on this device, not Steam cloud settings"));
            } else {
                primitives::sp_row_info(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    t!("Capture settings"),
                    t!("Aurora on this device, not Steam cloud settings"), s);
                y += row_h;
            }
            #[cfg(target_os = "linux")]
            if property_link_policy::available(f.app.demo, f.app.state.steam_id, id, f.app.state.online()).0 {
                let media_act = if odin_body {
                    let label=t!("Screenshots and game clips");
                    let value=Some(t!("Open"));
                    let layout=action_layout(ui,label,value);
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, layout.height));
                    y += layout.height + card_gap;
                    let row_id=Id::unique(("bp-game-recording-media",id));
                    guarded_complete_property_row(ui,&mut bp.focus,row_id,r,clip,preference_scope,|ui,focus|
                        paint_action(ui,focus,row_id,r,label,value,&layout))
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    let row_id=Id::unique(("bp-game-recording-media",id));
                    guarded_complete_property_row(ui,&mut bp.focus,row_id,r,clip,preference_scope,|ui,focus|
                        primitives::sp_row_action(ui,focus,row_id,r,clip,t!("Screenshots and game clips"),
                            None,None,false,s).activated)
                };
                if media_act {
                    bp.open(Page::Media(id), f.now);
                }
            }
        }
