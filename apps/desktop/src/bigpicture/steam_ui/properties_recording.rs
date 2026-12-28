{
            use super::super::settings::game_input::recording_property_input::{
                RecordingPropertyInput, RecordingPropertyRow as Row, RecordingPropertyRows as Rows,
            };
            use super::super::system::recording::{RecordingManager, RecordingMode, RecordingState};
            use super::super::{PropertyRecordingAction, RecordingUiAction};
            use crate::app::client_lifecycle::{RecordingSurface, RecentRecordingState};
            let global_mode = {
                let manager = RecordingManager::global().lock().unwrap_or_else(|e| e.into_inner());
                manager.config().mode
            };
            use super::super::{GameRecordingPolicy, RecordingPolicyDropdown};
            let policy = super::super::game_recording_policy(f.app, id);
            // A single observed preference supplies both the saved label and
            // the effective mode, with master Off absolute even for overrides.
            let mode = policy.map_or(RecordingMode::Off, |p| p.resolve(global_mode));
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
            let identity_key = key.with("login-global-policy");
            let owner = super::super::signed_recording_owner(f.app);
            let live_scope = live_properties_dropdown_scope(bp, ui, id, owner, has_inline_confirm);
            let preference_scope = property_preference_key(bp,ui,id,owner,&f.app.state,has_inline_confirm);
            let mode_code = |mode| match mode { RecordingMode::Off => 0u8, RecordingMode::Manual => 1, RecordingMode::Background => 2 };
            let policy_index = policy.ok().and_then(|p| GameRecordingPolicy::OPTIONS.iter().position(|v| *v==p));
            let identity = preference_scope.zip(policy_index).map(|(scope,index)| scope.with((mode_code(global_mode),index)));
            let policy_ready = live_scope.is_some() && identity.is_some() && global_mode != RecordingMode::Off;
            let reset_recording_focus = |focus: &mut Focus, next: Option<Id>| {
                focus.take_press();
                focus.current = next;
                focus.by_pointer = false;
                focus.moved = true;
                focus.set_first_page_entry(false);
            };
            let (current, previous_identity) = ui.ctx().data(|d| (d.get_temp::<RecordingPolicyDropdown>(key),
                d.get_temp::<Id>(identity_key)));
            let mut dropdown = current.filter(|sheet| live_scope.is_some_and(|scope|
                scope.owner == sheet.owner && scope.app == sheet.app_id && scope.visit == sheet.visit)
                && frame <= sheet.frame.saturating_add(1) && policy == Ok(sheet.initial)
                && policy_ready && identity == previous_identity);
            if current.is_some() && dropdown.is_none() {
                ui.ctx().data_mut(|d| {
                    d.remove::<RecordingPolicyDropdown>(key);
                    d.remove::<PropertiesDropdownInput>(input_key);
                    d.remove::<Id>(identity_key);
                });
                // Restore a real opener only on the still-live Properties page.
                let next = property_view_clear(bp, ui, id, has_inline_confirm)
                    .then_some(if policy_ready { policy_id } else { settings_id });
                reset_recording_focus(&mut bp.focus, next);
            }
            if let Some(mut sheet) = dropdown.take() {
                // Same focused owner/app/visit and unchanged original choice.
                // Exclusive modal body; no other recording action can run.
                let mut input = ui.ctx().data(|d| d.get_temp::<PropertiesDropdownInput>(input_key)).unwrap_or_default();
                let selected = GameRecordingPolicy::OPTIONS.iter().position(|p| *p == sheet.initial).unwrap_or(0);
                let outcome = show_properties_adaptive_picker(ui, &mut bp.focus, orig_view,
                    key.with(identity), super::gap5_geometry::Menu::Gyro,
                    &options, Some(selected), s, title, &mut input);
                if outcome == SpDropdownOutcome::Open {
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
                        let scope_now=property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm);
                        let result=if global_now==global_mode && global_now!=RecordingMode::Off
                            && scope_now==preference_scope && owner_now==Some(sheet.owner)
                            && super::super::game_recording_policy(f.app,id)==Ok(sheet.initial)
                        {
                            super::super::set_game_recording_policy(f.app,sheet.owner,id,sheet.initial,next)
                                .and_then(|()|if super::super::game_recording_policy(f.app,id)==Ok(next) {
                                    Ok(())
                                } else { Err("Recording state changed") })
                        } else { Err("Recording state changed") };
                        if let Err(reason)=result { f.actions.push(extensions::Action::Toast(i18n::tr(reason).into())); }
                    }
                    ui.ctx().data_mut(|d| {
                        d.remove::<RecordingPolicyDropdown>(key);
                        d.remove::<PropertiesDropdownInput>(input_key);
                        d.remove::<Id>(identity_key);
                    });
                    reset_recording_focus(&mut bp.focus, Some(policy_id));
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
            let clean_input = !focus_rebased && !retired_dropdown && !controller_handoff
                && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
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
                let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h + 28.0 * s));
                y += card_detail_h + 28.0 * s + card_gap;
                guarded_complete_property_row(ui,&mut bp.focus,settings_id,r,clip,settings_scope,|ui,focus|
                    paint_properties_card_action(ui, focus, settings_id, r, clip,
                        t!("Game Recording"), Some(reason),
                        Some(t!("Manage Game Recording")), false, s))
            } else {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                y += row_h;
                guarded_complete_property_row(ui,&mut bp.focus,settings_id,r,clip,settings_scope,|ui,focus|
                    primitives::sp_row_action(ui, focus, settings_id, r, clip,
                        t!("Game Recording"), Some(reason),
                        Some(t!("Manage Game Recording")), false, s).activated)
            };
            if rec_act {
                bp.open_settings_at(super::super::settings::GAME_RECORDING, f.now);
                return (y - top + 36.0 * s).max(orig_view.height());
            }
            let policy_value = if global_mode == RecordingMode::Off { t!("Disabled") } else {
                policy_index.map(|idx| options[idx]).unwrap_or(t!("Unavailable"))
            };
            let row = Rect::from_min_size(pos2(left, y), vec2(width, if odin_body { card_detail_h } else { row_h }));
            y = row.bottom() + if odin_body { card_gap } else { 0.0 };
            // Reuse the picker identity, and reject old edges from focus changes or another widget.
            let policy_input_scope = identity.filter(|_| policy_ready && clean_input)
                .map(|scope| scope.with(runtime_scope));
            let policy_act = if !policy_ready {
                // A disabled/removed row cannot retain an earlier press.
                ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(policy_id.with("complete-row-input")));
                // Preserve the actual disabled dropdown well when global Off
                // (official reference node 55), with a noninteractive cause.
                if odin_body && row.intersects(clip) {
                    let painter = ui.painter().with_clip_rect(row.intersect(clip));
                    let radius = primitives::corner_radius(2.0 * s);
                    painter.rect_filled(row, radius, SpPalette::GREYNEUTRAL_6);
                    let pad = (12.0 * s).min(row.width() * 0.08);
                    let well_w = (250.0 * s).min((row.width() - pad * 2.0) * 0.5).max(1.0);
                    let well = Rect::from_center_size(pos2(row.right() - pad - well_w * 0.5, row.center().y),
                        vec2(well_w, (40.0 * s).min(row.height())));
                    let ink = SpPalette::GREYNEUTRAL_10;
                    painter.rect_filled(well, radius, Color32::from_rgb(19, 20, 24));
                    let text_w = (well.left() - row.left() - pad * 2.0).max(1.0);
                    paint::line(&painter, pos2(row.left() + pad, row.center().y - 10.0 * s), Align2::LEFT_CENTER,
                        title, w::font(SpTypography::FIELD_LABEL * s), ink, text_w);
                    paint::line(&painter, pos2(row.left() + pad, row.center().y + 12.0 * s), Align2::LEFT_CENTER,
                        if global_mode == RecordingMode::Off { t!("Enable recording in Settings first") } else { t!("Unavailable") },
                        w::font(SpTypography::FIELD_DESC * s), ink, text_w);
                    paint::line(&painter, pos2(well.left() + pad, well.center().y), Align2::LEFT_CENTER,
                        policy_value, w::font(SpTypography::FIELD_LABEL * s), ink, (well_w - 3.0 * pad).max(1.0));
                    let tip = pos2(well.right() - pad, well.center().y);
                    let size = (5.0 * s).min(well.width() * 0.08);
                    painter.add(egui::Shape::convex_polygon(vec![
                        tip + vec2(-size, -size * 0.45), tip + vec2(size, -size * 0.45), tip + vec2(0.0, size * 0.55)
                    ], ink, Stroke::NONE));
                } else {
                    paint_locked_property(ui, &mut bp.focus, policy_id, row, clip, title, policy_value, odin_body, s);
                }
                false
            } else if odin_body {
                guarded_complete_property_row(ui,&mut bp.focus,policy_id,row,clip,policy_input_scope,|ui,focus|
                    paint_properties_card_dropdown(ui,focus,policy_id,row,clip,title,
                        Some(policy_cue),policy_value,s))
            } else {
                guarded_complete_property_row(ui,&mut bp.focus,policy_id,row,clip,policy_input_scope,|ui,focus|
                    primitives::sp_row_action(ui,focus,policy_id,row,clip,title,
                        Some(policy_cue),Some(policy_value),false,s).activated)
            };
            if policy_act && let (Some(scope), Ok(initial), Some(identity)) = (live_scope, policy, identity) {
                // This activation opens a chooser only; no mode or capture write.
                bp.focus.take_press();
                ui.ctx().data_mut(|d| {
                    d.insert_temp(key, RecordingPolicyDropdown { owner: scope.owner, app_id: id,
                        visit: scope.visit, initial, frame });
                    d.insert_temp(identity_key,identity);
                    d.remove::<PropertiesDropdownInput>(input_key);
                });
                ui.ctx().request_repaint();
                return (y - top + 36.0 * s).max(orig_view.height());
            }

            // A disabled master preserves the saved preference in readback;
            // this is not an explicit per-game Off and grants nothing on recovery.
            let detail = if global_mode == RecordingMode::Off {
                policy_index.map(|idx| format!("{} · {}", reason, options[idx])).unwrap_or_else(|| reason.into())
            } else { reason.into() };
            if odin_body {
                paint_properties_card_info(ui, Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h)),
                    clip, mode_label, &detail, s);
                y += card_detail_h + card_gap;
            } else {
                primitives::sp_row_info(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    mode_label, &detail, s);
                y += row_h;
            }
            let visit = bp.page_since.to_bits();
            // Review lifetime requires at least one real complete row of the
            // review body, not policy availability alone. The native root
            // validates each exact action's separate prepaint/release witness.
            let rec_row_h=if odin_body {card_detail_h}else{row_h};
            let rec_row_gap=if odin_body {card_gap}else{0.0};
            let audio_available=super::super::property_recording_audio_available();
            let review_rows=if audio_available{3}else{2};
            let body_visible=runtime_current&&ctl.manual_ticket.is_none()&&(0..review_rows).any(|index|{
                let row=Rect::from_min_size(pos2(left,y+index as f32*(rec_row_h+rec_row_gap)),vec2(width,rec_row_h));
                complete_row_clip(row,clip)&&complete_row_clip(row,ui.clip_rect())
            });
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
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, rec_row_h));
                    y = r.bottom() + rec_row_gap;
                    let row_id = row.id(id);
                    // Keep the native press/contact witness. The additional
                    // row scope prevents a prior mode/grant from arming it.
                    let witness = super::super::begin_property_recording_reveal(bp, f.app, ui, id, visit, action, row_id, r, clip);
                    let activated = if odin_body {
                        paint_properties_card_action(ui, &mut bp.focus, row_id, r, clip, label, None, value, false, s)
                    } else {
                        primitives::sp_row_action(ui, &mut bp.focus, row_id, r, clip, label, None, value, false, s).activated
                    };
                    let accepted = authorization_ready && activated;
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
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, rec_row_h));
                        y = r.bottom() + rec_row_gap;
                        let row_id = row.id(id);
                        guarded_complete_property_row(ui, &mut bp.focus, row_id, r, clip,
                            gesture_scope.map(|scope| scope.with(row)), |ui, focus| if odin_body {
                                paint_properties_card_action(ui, focus, row_id, r, clip, label, None, None, false, s)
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
                    if let Some(action)=action{
                        let live=super::super::recording_controls(f.app,RecordingSurface::Settings);
                        let live_owner=super::super::signed_recording_owner(f.app);
                        let global_now=RecordingManager::global().lock().unwrap_or_else(|e|e.into_inner()).config().mode;
                        let same_launch=global_now==global_mode && global_now!=RecordingMode::Off
                            && launch.is_some() && super::super::recording_identity(f.app)==launch
                            && property_preference_key(bp,ui,id,live_owner,&f.app.state,has_inline_confirm)==preference_scope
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
                    Some(RecentRecordingState::Failed { .. })=>Some((t!("Recording save not confirmed"),String::new())),
                    None if mode == RecordingMode::Background && active => Some((t!("Save recent clip"),
                        t!("Return to the game and press Guide + Select to save a clip.").to_owned())),
                    _=>None,
                };
                if let Some((label,value))=recent{
                    let r=Rect::from_min_size(pos2(left,y),vec2(width,rec_row_h));
                    if odin_body {paint_properties_card_info(ui,r,clip,label,&value,s);}
                    else {primitives::sp_row_info(ui.painter(),r,label,&value,s);}
                    y=r.bottom()+rec_row_gap;
                }
            }

            if !super::super::property_recording_audio_available() {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, if odin_body { card_detail_h } else { row_h }));
                y = r.bottom() + if odin_body { card_gap } else { 0.0 };
                if odin_body {
                    paint_properties_card_info(ui, r, clip, t!("Game audio"), t!("Unavailable"), s);
                } else {
                    primitives::sp_row_info(ui.painter(), r, t!("Game audio"), t!("Unavailable"), s);
                }
            }
            if odin_body {
                paint_properties_card_info(
                    ui, Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h)),
                    clip, t!("Capture settings"),
                    t!("Aurora on this device, not Steam cloud settings"), s,
                );
                y += card_detail_h + card_gap;
            } else {
                primitives::sp_row_info(ui.painter(), Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    t!("Capture settings"),
                    t!("Aurora on this device, not Steam cloud settings"), s);
                y += row_h;
            }
            #[cfg(target_os = "linux")]
            if property_link_policy::available(f.app.demo, f.app.state.steam_id, id, f.app.state.online()).0 {
                let media_act = if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                    y += card_detail_h + card_gap;
                    let row_id=Id::unique(("bp-game-recording-media",id));
                    guarded_complete_property_row(ui,&mut bp.focus,row_id,r,clip,preference_scope,|ui,focus|
                        paint_properties_card_action(ui,focus,row_id,r,clip,
                            t!("Screenshots and game clips"),None,Some(t!("Open")),false,s))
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
