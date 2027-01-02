{
            use super::super::settings::recording_property_input::{
                RecordingPropertyInput, RecordingPropertyRow as Row, RecordingPropertyRows as Rows,
                recording_property_presentation_scope, recording_property_presentation_is_current,
                recording_property_policy_hold, recording_property_policy_offered, recording_property_feedback,
                recording_property_receipt, recording_property_closed_manual_tail, recording_property_card_status,
                recording_property_stack, recording_property_info_layout, recording_property_exit_focus,
                recording_property_stale_focus_target, recording_property_policy_detail,
                recording_policy_option_label, recording_property_hotkey_info,
                recording_property_recent_shortcut, recording_replay_instruction_with_shortcut,
                recording_property_input_pass, recording_live_label, recording_save_status,
                recording_storage_issue, recording_property_idle_backend,
                recording_property_action_layout, recording_property_review_visible, RecordingPropertyActionLayout,
                try_recording_property_entry, RecordingPropertyPickerParent, RecordingPropertyPickerWitness,
                try_recording_property_config, try_recording_property_snapshot,
                recording_property_unknown, RecordingPropertyAvailability,
                recording_property_presentation, RecordingPropertyPresentation,
                recording_property_off_feedback, recording_property_card_cue, paint_recording_property_existing_cue,
                try_recording_property_policy, RecordingPolicyWarmKey, poll_recording_policy_warm,
                start_recording_policy_warm, PropertyManualAction, PropertyDiscardReview,
                PropertyDiscardReturn, property_discard_review_key, property_discard_key,
                property_discard_layout, observed_settings_save, PropertyRetentionAction,
            };
            use super::super::settings::property_input::{
                PropertyCommit, commit_property_value, recording_preference_readout,
                recording_wrapped_galley,
            };
            use super::super::system::recording::{RecordingMode, RecordingState};
            use super::super::PropertyRecordingAction;
            use crate::app::client_lifecycle::{RecordingSurface, RecentRecordingState};
            // The numeric launch epoch may still be unchanged when the
            // same account receives a new LoggedIn event. The warm-policy
            // read and Manage navigation already use this independent login
            // generation. Bind picker, row, and final reread to it too.
            fn recording_property_session_key(scope: Option<Id>, account_epoch: u64) -> Option<Id> {
                scope.map(|scope| scope.with(("recording-property-login", account_epoch)))
            }
            let owner = super::super::signed_recording_owner(f.app);
            let warm_key = |owner, return_visit, depth| RecordingPolicyWarmKey{
                owner, login:f.app.state.launch_epoch, account_epoch:f.app.qam_identity_epochs().0,
                app:id,depth,return_visit,viewport:ui.ctx().viewport_id(),
            };
            let returned_to_opener=bp.focus.current==Some(Id::unique(("bp-game-recording-settings",id)))
                && f.now>=bp.page_since && f.now-bp.page_since<=1.5;
            poll_recording_policy_warm(ui.ctx(),owner.filter(|_| !f.app.demo && !f.app.exiting
                && !f.app.recording_private_surface() && property_view_clear(bp,ui,id,has_inline_confirm))
                .map(|owner|warm_key(owner,bp.page_focus_epoch,bp.stack.len())),frame,returned_to_opener);
            let snapshot = try_recording_property_snapshot(f.app);
            let manager_available = snapshot.is_some();
            // A current initialized manager may have a known config even
            // when the independent runtime/policy projection is unavailable.
            // The existing nonblocking config read never starts the manager.
            let master_mode = snapshot.as_ref().map(|(mode, _, _, _)| *mode)
                .or_else(|| try_recording_property_config().map(|(mode, _)| mode));
            let (global_mode, buffer_minutes, ctl, readback) = snapshot
                .unwrap_or_else(|| (RecordingMode::Off, 0, recording_property_unknown(), Default::default()));
            use super::super::{GameRecordingPolicy, RecordingPolicyDropdown};
            let observed_entry = manager_available.then(|| try_recording_property_entry(owner, id)).flatten();
            let observed_policy = observed_entry.map(|row| row.map(super::super::GameRecordingEntry::mode));
            let policy_known = observed_policy.is_some_and(|result| result.is_ok());
            let policy = observed_policy.unwrap_or(Err("Capture settings unavailable"));
            let property_available=manager_available && policy_known;
            let presentation = recording_property_presentation(master_mode, manager_available, observed_policy);
            let master_off = presentation == RecordingPropertyPresentation::MasterOff;
            // The saved choice is not capture permission or a running session.
            let preference = recording_preference_readout(global_mode, policy);
            let mode = preference.effective;
            let title = if master_off {t!("Background recording")} else {t!("Recording mode")};
            let options = GameRecordingPolicy::OPTIONS.map(recording_policy_option_label);
            let policy_id = Id::unique(("bp-game-recording-policy", id));
            let settings_id = Id::unique(("bp-game-recording-settings", id));
            let key = super::super::recording_policy_dropdown_key();
            let input_key = key.with("input");
            let witness_key = key.with("preference-picker-witness");
            let body_layout_key = key.with("complete-parent-layout");
            let picker_parent_key = key.with("open-parent-layout");
            let availability_key = key.with("manager-availability");
            let availability_scope=Id::new((id,owner,f.app.state.launch_epoch,f.app.qam_identity_epochs().0,bp.page_since.to_bits(),
                bp.page_focus_epoch,ui.ctx().viewport_id()));
            let pointer_active=ui.input(|i| i.pointer.primary_down() || i.pointer.primary_pressed()
                || i.pointer.primary_released() || i.events.iter().any(|e|matches!(e,egui::Event::Touch{..})));
            let capture_input_ready=ui.ctx().data_mut(|d| {
                let (next,ready)=RecordingPropertyAvailability::observe(
                    d.get_temp::<RecordingPropertyAvailability>(availability_key),
                    availability_scope,frame,property_available,pointer_active);
                d.insert_temp(availability_key,next);
                ready
            });
            if !property_available && property_view_clear(bp,ui,id,has_inline_confirm) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
            }
            // A submit-time read may fail even when this paint's snapshot
            // was current. Retire this frame and require a fresh neutral edge.
            let retire_recording_input = |ctx:&egui::Context| {
                ctx.data_mut(|d|{
                    let (next,_)=RecordingPropertyAvailability::observe(
                        d.get_temp::<RecordingPropertyAvailability>(availability_key),
                        availability_scope,frame,false,pointer_active);
                    d.insert_temp(availability_key,next);
                    d.remove::<PropertiesInputShown>(key.with("authorization-input-scope"));
                    d.remove::<(u64,Id)>(key.with("visible-recording-actions"));
                    d.remove::<CompleteRowInput>(policy_id.with("complete-row-input"));
                    for row in [Row::Review,Row::ReviewCancel,Row::Audio,Row::Confirm,
                        Row::AwaitingCancel,Row::Save,Row::Discard,Row::Revoke] {
                        d.remove::<CompleteRowInput>(row.id(id).with("complete-row-input"));
                    }
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            };
            if !property_available { retire_recording_input(ui.ctx()); }
            let live_scope = live_properties_dropdown_scope(bp, ui, id, owner, has_inline_confirm);
            let ui_locale = i18n::language().code();
            let presentation_scope = |scope, locale| {
                recording_property_presentation_scope(scope, locale, &snap.language)
            };
            let preference_opener = recording_property_session_key(
                                property_preference_key(bp,ui,id,owner,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
            let preference_scope = preference_opener.map(|scope| presentation_scope(scope, ui_locale));
            let mode_code = |mode| match mode { RecordingMode::Off => 0u8, RecordingMode::Manual => 1, RecordingMode::Background => 2 };
            let launch = super::super::recording_identity(f.app)
                .filter(|&(who, game, _)| owner == Some(who) && game == id);
            let mode_hold = recording_property_policy_hold(id, launch.map(|(_, game, _)| game), &ctl);
            let policy_index = preference.selected;
            let identity = preference_scope.zip(policy_index).map(|(scope,index)| scope.with((mode_code(global_mode),index,launch,mode_hold)));
            // If the only offered choice is the already-stored Off, expose a
            // read-only row, not a one-item menu with no possible change.
            let has_policy_change = |initial, hold| GameRecordingPolicy::OPTIONS.into_iter()
                .any(|next| next != initial && recording_property_policy_offered(initial, next, hold));
            let policy_ready = presentation == RecordingPropertyPresentation::GamePolicy
                && property_available && live_scope.is_some() && identity.is_some() && preference.editable
                && policy.is_ok_and(|initial| has_policy_change(initial, mode_hold));
            let reset_recording_focus = |focus: &mut Focus, next: Option<Id>| {
                focus.take_press();
                focus.current = next;
                focus.by_pointer = false;
                focus.moved = true;
                focus.set_first_page_entry(false);
            };
            let parent_geometry = preference_opener.map(|scope| scope.with((
                orig_view.min.x.to_bits(), orig_view.min.y.to_bits(),
                orig_view.max.x.to_bits(), orig_view.max.y.to_bits(),
                clip.min.x.to_bits(), clip.min.y.to_bits(), clip.max.x.to_bits(), clip.max.y.to_bits(),
                s.to_bits(), ui.ctx().pixels_per_point().to_bits(),
            )));
            let (current, witness, picker_parent) = ui.ctx().data(|d| (
                d.get_temp::<RecordingPolicyDropdown>(key),
                d.get_temp::<RecordingPropertyPickerWitness>(witness_key),
                d.get_temp::<RecordingPropertyPickerParent>(picker_parent_key)
                    .and_then(|parent| parent.reobserve(parent_geometry, frame)),
            ));
            let input_unfenced = !focus_rebased && !retired_dropdown && !controller_handoff
                && !f.lb && !f.lt && !f.rb && !f.rt && !f.x && !f.y;
            let mut dropdown = current.filter(|sheet| !controller_handoff
                && live_scope.is_some_and(|scope|
                    scope.owner == sheet.owner && scope.app == sheet.app_id && scope.visit == sheet.visit)
                && frame.checked_sub(sheet.frame).is_some_and(|age| age <= 1) && policy == Ok(sheet.initial)
                && policy_ready && picker_parent.is_some()
                && witness.is_some_and(|shown| shown.is_current(preference_opener, identity)));
            // Physical Back removes the sheet before this body paints. The
            // surviving witness retires the old touch and preserves scroll
            // only for that exact still-visible opener.
            let picker_retired = (current.is_some() || witness.is_some()) && dropdown.is_none();
            if picker_retired {
                ui.ctx().data_mut(|d| {
                    d.remove::<RecordingPolicyDropdown>(key);
                    d.remove::<PropertiesDropdownInput>(input_key);
                    d.remove::<RecordingPropertyPickerWitness>(witness_key);
                    d.remove::<RecordingPropertyPickerParent>(picker_parent_key);
                });
                // The shared temp key can still hold another game's picker.
                // Retiring it must not steal this page's current rail/row focus.
                if witness.is_some_and(|shown| shown.owns_opener(preference_opener)) {
                    if let Some(parent) = picker_parent {
                        restore_properties_scroll(bp, parent.offset);
                    }
                    retire_recording_input(ui.ctx());
                    let next = recording_property_exit_focus(property_view_clear(bp, ui, id, has_inline_confirm),
                        policy_ready, policy_id, settings_id);
                    reset_recording_focus(&mut bp.focus, next);
                }
            }
            if let (Some(mut sheet), Some(parent)) = (dropdown.take(), picker_parent) {
                restore_properties_scroll(bp, parent.offset);
                // Same focused owner/app/visit and unchanged original choice.
                // Exclusive modal body; no other recording action can run.
                let mut input = ui.ctx().data(|d| d.get_temp::<PropertiesDropdownInput>(input_key)).unwrap_or_default();
                let offered: Vec<_> = GameRecordingPolicy::OPTIONS.iter().copied().enumerate()
                    .filter(|&(_, next)| recording_property_policy_offered(sheet.initial, next, mode_hold)).collect();
                let labels: Vec<_> = offered.iter().map(|&(idx, _)| options[idx]).collect();
                let selected = offered.iter().position(|&(_, choice)| choice == sheet.initial);
                let before_paint = (bp.focus.current, bp.focus.by_pointer, bp.focus.moved);
                let allow_picker_input = input_unfenced && capture_input_ready && recording_property_input_pass(ui.ctx());
                if !allow_picker_input {
                    bp.focus.take_press();
                    input.block_activation(frame);
                }
                let outcome = show_properties_adaptive_picker(ui, &mut bp.focus, orig_view,
                    key.with(identity), super::gap5_geometry::Menu::Gyro,
                    &labels, selected, s, title, &mut input);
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
                        d.insert_temp(picker_parent_key, parent);
                    });
                } else {
                    if let SpDropdownOutcome::Selected(i) = outcome
                        && let Some(&(_, next)) = offered.get(i)
                    {
                        // The master mode and signed login may change while a
                        // picker paints. Recheck before the real owner CAS.
                        let refreshed=try_recording_property_snapshot(f.app);
                        let global_now=refreshed.as_ref().map(|(mode,_,_,_)|*mode);
                        let owner_now=super::super::signed_recording_owner(f.app);
                        let launch_now=super::super::recording_identity(f.app)
                            .filter(|&(who, game, _)| owner_now==Some(who) && game==id);
                        let hold_now=refreshed.as_ref().and_then(|(_,_,live,_)|
                            recording_property_policy_hold(id,launch_now.map(|(_,game,_)|game),live));
                        let live_policy=try_recording_property_policy(owner_now,id);
                        let available_now = global_now.is_some() && live_policy.is_some_and(|result| result.is_ok());
                        let scope_now = recording_property_session_key(
                                property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
                        let current = (global_now == Some(global_mode) && global_mode != RecordingMode::Off
                            && recording_property_presentation_is_current(preference_scope, scope_now,
                                i18n::language().code(), &snap.language)
                            && owner_now == Some(sheet.owner) && launch_now == launch && mode_hold == hold_now
                            && recording_property_policy_offered(sheet.initial, next, hold_now))
                            .then(|| live_policy.and_then(Result::ok)).flatten();
                        let result = commit_property_value(&sheet.initial, current, next, |wanted| -> Result<Option<GameRecordingPolicy>, &'static str> {
                            super::super::set_game_recording_policy(
                                f.app, sheet.owner, id, sheet.initial, *wanted,
                            )?;
                            Ok(try_recording_property_policy(Some(sheet.owner),id).and_then(Result::ok))
                        });
                        if !available_now { retire_recording_input(ui.ctx()); }
                        let reason = match result {
                            PropertyCommit::Unchanged | PropertyCommit::Verified => None,
                            PropertyCommit::Stale if !available_now => Some("Capture settings unavailable"),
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
                        d.remove::<RecordingPropertyPickerParent>(picker_parent_key);
                    });
                    retire_recording_input(ui.ctx());
                    // Restore only a real opener after the terminal reread.
                    // The master can turn Off or the signed page can retire
                    // during this picker; never leave stale policy focus.
                    let fresh=try_recording_property_snapshot(f.app);
                    let owner_now=super::super::signed_recording_owner(f.app);
                    let launch_now=super::super::recording_identity(f.app)
                        .filter(|&(who, game, _)| owner_now==Some(who) && game==id);
                    let scope_now=recording_property_session_key(
                                property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
                    let ready_now=recording_property_presentation_is_current(preference_scope,scope_now,
                        i18n::language().code(),&snap.language)
                        && fresh.as_ref().is_some_and(|(master,_,live,_)| {
                            let hold=recording_property_policy_hold(id,launch_now.map(|(_,game,_)|game),live);
                            try_recording_property_policy(owner_now,id).is_some_and(|policy|
                                recording_preference_readout(*master,policy).editable
                                    && policy.is_ok_and(|initial|has_policy_change(initial,hold)))
                        });
                    let next=recording_property_exit_focus(property_view_clear(bp,ui,id,has_inline_confirm),
                        ready_now,policy_id,settings_id);
                    if let (Some(next), Some(scope)) = (next, live_scope) {
                        queue_properties_picker_return(bp, ui.ctx(), scope, f.app.state.launch_epoch, next);
                    } else {
                        reset_recording_focus(&mut bp.focus, None);
                    }
                    ui.ctx().request_repaint();
                }
                return parent.extent;
            }
            // Preferences describe intent, not a live grant. Only a matched,
            // current game launch may describe a recording or supply runtime rows.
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
            let view_clear = property_view_clear(bp, ui, id, has_inline_confirm);
            let reentry = (view_clear && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open())
                .then(|| observed_settings_save(f.app, Some(id))).flatten();
            let recent = recording_property_feedback(runtime_current, state, ctl.recent);
            let saving = recent == Some(RecentRecordingState::Saving)
                || reentry.as_ref().is_some_and(|save| save.busy);
            // Same nonblocking manager observation supplied cached readiness.
            // Unknown backend state is not an active grant.
            let (backend_unavailable, review_eligible) = recording_property_idle_backend(
                runtime_current, saving, &ctl, readback.backend_unavailable);
            let source = readback.source.filter(|_| runtime_current && !f.app.recording_private_surface());
            let manual_tail = recording_property_closed_manual_tail(runtime_current, &ctl, source, saving);
            let runtime_scope = identity.zip(launch).filter(|_| runtime_current).map(|(scope, launch)| {
                scope.with((launch, state_app, idle, unavailable, saving, ctl.manual_ticket,
                    review_eligible, ctl.reviewing, ctl.awaiting_return, ctl.review_elsewhere, ctl.can_revoke))
            });
            let mut clean_input = input_unfenced && !picker_retired && recording_property_input_pass(ui.ctx());
            if saving || active || ctl.awaiting_return {
                // A new frame or completed closed interval can change the
                // honest status without input while the properties are visible.
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            let fallback = if policy_ready { policy_id } else { settings_id };
            let media_id = Id::unique(("bp-game-recording-media", id));
            #[cfg(target_os = "linux")]
            let media_available = !master_off
                && property_link_policy::available(f.app.demo, f.app.state.steam_id, id, f.app.state.online()).0;
            #[cfg(not(target_os = "linux"))]
            let media_available = false;
            if let Some(next_focus) = recording_property_stale_focus_target(
                bp.focus.current, view_clear, policy_ready, media_available, policy_id, settings_id, media_id,
            ) {
                if !policy_ready {
                    ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(policy_id.with("complete-row-input")));
                }
                if !media_available {
                    ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(media_id.with("complete-row-input")));
                }
                reset_recording_focus(&mut bp.focus, next_focus);
                ui.ctx().request_repaint();
            }
            // The sealed manual actor, exact projected ticket and current
            // policy/launch/visit all have to agree, including the current
            // output identity. The independent review is never a mode picker.
            let discard_review_id = property_discard_review_key(ui.ctx());
            let return_id = discard_review_id.with("return");
            let discard_view = view_clear && bp.active && bp.is_steam_skin()
                && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                && ui.is_visible() && ui.opacity() >= 0.99;
            let discard_binding = (discard_view && runtime_current && mode == RecordingMode::Manual
                && !saving && !ctl.awaiting_return && !ctl.reviewing && !ctl.review_elsewhere)
                .then(|| property_discard_key(f.app, runtime_scope, ctl.manual_ticket,
                    bp.page_since.to_bits(), bp.page_focus_epoch, ui.ctx().viewport_id())).flatten();
            let mut discard_opening = None;
            let return_receipt = ui.ctx().data(|d| d.get_temp::<PropertyDiscardReturn>(return_id));
            let mut discard_restoring = false;
            if let Some(receipt) = return_receipt {
                ui.ctx().data_mut(|d| d.remove::<PropertyDiscardReturn>(return_id));
                if receipt.current(discard_binding, frame) {
                    restore_properties_scroll(bp, receipt.review.origin_scroll);
                    reset_recording_focus(&mut bp.focus, Some(Row::Discard.id(id)));
                    discard_restoring = true;
                }
                clean_input = false;
                retire_recording_input(ui.ctx());
            }
            if let Some(mut review) = ui.ctx().data(|d| d.get_temp::<PropertyDiscardReview>(discard_review_id)) {
                let first = review.last == review.opened;
                let current_review = review.current(discard_binding, frame, f.now)
                    && (first || review.owns(bp.focus.current));
                if current_review {
                    let cancel_id = review.row(false);
                    let confirm_id = review.row(true);
                    if first { reset_recording_focus(&mut bp.focus, Some(cancel_id)); }
                    bp.preferred = Some(cancel_id);
                    // Do not register the underlying policy, Save/Discard or
                    // media actions while the review owns this body.
                    let visible = orig_view.intersect(clip).intersect(ui.clip_rect());
                    if !visible.is_finite() || !visible.is_positive() || !s.is_finite() || s<=0.0 {
                        ui.ctx().data_mut(|d| d.remove::<PropertyDiscardReview>(discard_review_id));
                        retire_recording_input(ui.ctx());
                        bp.focus.take_press();
                        ui.ctx().request_repaint();
                        return review.parent_extent.max(orig_view.height());
                    }
                    let warning = t!("Discard this recording? This cannot be undone.");
                    let labels = [t!("Cancel"), t!("Discard recording")];
                    let layout = property_discard_layout(ui.painter(), visible, s,
                        w::font(SpTypography::FIELD_LABEL * s), warning, labels[0], labels[1]);
                    let geometry = layout.geometry();
                    let full = layout.whole(clip, ui.clip_rect());
                    let ready = review.ready(frame, geometry);
                    let pressed = bp.focus.controller_press_on(cancel_id) || bp.focus.controller_press_on(confirm_id);
                    let keyboard_active = ui.input(|i| i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
                    let scope = runtime_scope.filter(|_| full && clean_input && capture_input_ready)
                        .map(|scope| scope.with((Rows::ManualTicket(review.key.ticket), review.key.authority,
                            review.opened, geometry)));
                    // The actual painted warning and both row rectangles share
                    // one finite clip. A clipped warning never arms consent.
                    let painter = ui.painter().with_clip_rect(visible);
                    painter.rect_filled(layout.panel, primitives::corner_radius(4.0*s), SpPalette::GREYNEUTRAL_6);
                    paint::line_galley(&painter, layout.warning_rect.left_top(), Align2::LEFT_TOP,
                        warning, layout.warning.clone(), SpPalette::HIGH_EMPHASIS);
                    let mut draw_review = |row_id, rect, label: &str, galley: std::sync::Arc<egui::Galley>| {
                        guarded_complete_property_row(ui, &mut bp.focus, row_id, rect, visible,
                            scope.map(|scope| scope.with(row_id)), |ui, focus| {
                                let hit = focus.item(ui, row_id, rect, visible, Place::Page);
                                record_qa_focus_label(row_id, rect, visible, hit.focused, label);
                                if hit.focused { focus.hide_ring(); }
                                if let Some(response) = hit.response { response.on_hover_cursor(egui::CursorIcon::PointingHand); }
                                let p = ui.painter().with_clip_rect(visible);
                                let fill = if hit.focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_6 };
                                let ink = if hit.focused { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                                p.rect_filled(rect, primitives::corner_radius(2.0*s), fill);
                                p.rect_stroke(rect, primitives::corner_radius(2.0*s),
                                    Stroke::new(1.0*s, SpPalette::FIELD_SEPARATOR), egui::StrokeKind::Inside);
                                paint::line_galley(&p, rect.center(), Align2::CENTER_CENTER, label, galley, ink);
                                hit.activated
                            })
                    };
                    let cancel = draw_review(cancel_id, layout.cancel_rect, labels[0], layout.cancel.clone());
                    let confirm = draw_review(confirm_id, layout.confirm_rect, labels[1], layout.confirm.clone());
                    drop(draw_review);
                    let neutral = !pointer_active && !keyboard_active && !pressed && !cancel && !confirm
                        && bp.focus.last_dir.is_none() && !bp.focus.moved;
                    let pass = recording_property_input_pass(ui.ctx());
                    review.observe(frame, full && pass && discard_view && scope.is_some(), neutral, geometry);
                    if pass && ((cancel && !confirm) || (confirm && !cancel && ready)) {
                        // Close and consume before the original endpoint, even
                        // on backend failure. A failed attempt needs a new Ask.
                        let do_confirm = confirm && !cancel;
                        let actual = try_recording_property_snapshot(f.app);
                        let live_owner=super::super::signed_recording_owner(f.app);
                        let live_policy=try_recording_property_policy(live_owner,id);
                        let live_scope = recording_property_session_key(
                                property_preference_key(bp,ui,id,live_owner,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
                        let same = discard_view && live_owner==owner && live_policy==Some(policy)
                            && recording_property_presentation_is_current(preference_scope, live_scope,
                                i18n::language().code(), &snap.language)
                            && super::super::recording_identity(f.app)==launch
                            && actual.as_ref().is_some_and(|(master,_,live,_)| *master==global_mode
                                && *master!=RecordingMode::Off && live.mode==RecordingMode::Manual
                                && live.app_id==Some(id) && live.manual_ticket==Some(review.key.ticket)
                                && !live.awaiting_return && !live.reviewing && !live.review_elsewhere
                                && !matches!(live.state.as_ref(), Some(RecordingState::Saving))
                                && !matches!(live.recent, Some(RecentRecordingState::Saving)));
                        let now_key= same.then(|| property_discard_key(f.app, runtime_scope,
                            Some(review.key.ticket), bp.page_since.to_bits(), bp.page_focus_epoch,
                            ui.ctx().viewport_id())).flatten();
                        let mut slot = Some(review);
                        let action = if do_confirm { PropertyDiscardReview::confirm(&mut slot, now_key,
                            frame, f.now, geometry, ready) } else { None };
                        let receipt = if !do_confirm { PropertyDiscardReview::cancel(&mut slot, now_key,
                            frame, f.now) } else { None };
                        ui.ctx().data_mut(|d| {
                            d.remove::<PropertyDiscardReview>(discard_review_id);
                            d.remove::<CompleteRowInput>(cancel_id.with("complete-row-input"));
                            d.remove::<CompleteRowInput>(confirm_id.with("complete-row-input"));
                            if let Some(receipt)=receipt { d.insert_temp(return_id,receipt); }
                        });
                        retire_recording_input(ui.ctx());
                        bp.focus.take_press();
                        if let Some(action) = action {
                            if let Err(reason) = super::super::request_recording_control(f.app, RecordingSurface::Settings, action) {
                                f.actions.push(extensions::Action::Toast(i18n::tr(reason).into()));
                            }
                        } else if do_confirm {
                            f.actions.push(extensions::Action::Toast(t!("Recording state changed").into()));
                        }
                        ui.ctx().request_repaint();
                    } else {
                        ui.ctx().data_mut(|d| d.insert_temp(discard_review_id, review));
                        ui.ctx().request_repaint();
                    }
                    // Keep the exact parent extent while only the independent
                    // review has controls. B/Cancel can restore its old scroll.
                    return review.parent_extent.max(orig_view.height());
                }
                // No review follows a new account, page, ticket, policy,
                // focus owner, visibility or missed frame. No action leaks
                // into the underlying rows on the frame that retires it.
                ui.ctx().data_mut(|d| {
                    d.remove::<PropertyDiscardReview>(discard_review_id);
                    d.remove::<CompleteRowInput>(review.row(false).with("complete-row-input"));
                    d.remove::<CompleteRowInput>(review.row(true).with("complete-row-input"));
                });
                if review.owns(bp.focus.current) && discard_binding == Some(review.key) {
                    restore_properties_scroll(bp, review.origin_scroll);
                    reset_recording_focus(&mut bp.focus, Some(Row::Discard.id(id)));
                    discard_restoring = true;
                }
                clean_input = false;
                retire_recording_input(ui.ctx());
            }
            // Global Off remains a master ceiling, not a write of per-game Off.
            if !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Game Recording"), s);
                y = hdr.bottom() + 4.0 * s;
            }
            bp.preferred = Some(if discard_restoring { Row::Discard.id(id) } else { fallback });
            // Navigation is still available when the master is Off; it does
            // not grant capture. Require the same complete visible row.
            let settings_scope = (view_clear && clean_input).then(|| Id::new((
                id, owner, f.app.state.launch_epoch, f.app.qam_identity_epochs().0,
                bp.page_since.to_bits(), bp.page_focus_epoch, ui.ctx().viewport_id(),
                identity, (master_mode.map(mode_code), property_available),
                ui_locale, snap.language.as_str(),
            )));
            let reason = if master_off { t!("Game recording is disabled for all games.") }
                else if !property_available { t!("Capture settings unavailable") }
                else if policy.is_err() { t!("Capture settings unavailable") }
                else if mode == RecordingMode::Off { t!("Recording off") }
                else if ctl.app_id == Some(id) && ctl.mode != mode { t!("Recording state changed") }
                else if !runtime_current { t!("No authorized game recording session") }
                else if ctl.awaiting_return { t!("Return to the game to start recording") }
                else if manual_tail { t!("Manual recording stopped. Save or discard this recording.") }
                else if let Some(label) = recording_live_label(source) { label }
                else if active { t!("Unknown") }
                else if let Some(reason) = unavailable.and_then(|_| state.and_then(|state| recording_status_for_app(state, id))) {
                    // Match the global display: keep known storage reasons, but never
                    // echo backend diagnostics or a destination path into this page.
                    super::super::system::recording::capture_unavailable_label(reason)
                }
                else if let Some(reason) = backend_unavailable {
                    super::super::system::recording::capture_unavailable_label(reason)
                }
                else if ctl.review_elsewhere { t!("Finish the current recording review first.") }
                else if ctl.reviewing || review_eligible { t!("Recording requires your confirmation") }
                else if state.is_none() { t!("Capture settings unavailable") }
                else { t!("No active recording") };
            let policy_cue = if let Some(reason) = mode_hold { i18n::tr(reason) }
            else if runtime_current && (active || ctl.can_revoke || ctl.reviewing
                || ctl.awaiting_return || ctl.review_elsewhere || ctl.manual_ticket.is_some())
            {
                t!("Changing recording mode ends the current authorization.")
            } else { t!("Capture settings") };
            // Master Off can coexist with an already submitted save. Report
            // only the same game's observed feedback; never arm a new action.
            let off_feedback = recording_property_off_feedback(master_off,
                launch.is_some() && ctl.app_id == Some(id) && reentry.is_none(), ctl.state.as_ref(), ctl.recent);
            let receipt = recording_property_receipt(state, source, off_feedback.or(recent),
                reentry.as_ref().map(|save| save.state), manual_tail);
            let save_label = reentry.as_ref().filter(|save| Some(save.state) == receipt)
                .map(|save| save.label.clone())
                .or_else(|| receipt.map(|state| recording_save_status(state, None)));
            // The user sees the exact in-flight or terminal result on the main
            // card without scrolling to a repeated diagnostic/status row.
            let status_text = recording_property_card_status(
                reason, save_label.as_deref(), master_off || manual_tail);
            let local_hint = t!("Existing recordings remain on this device.");
            let hint = if recording_storage_issue(receipt, Some(reason)) { t!("Manage recordings") }
                else if master_off { t!("Enable recording in Settings first") }
                else if save_label.is_some() && reason != status_text { reason }
                else { local_hint };
            // The classic action row ellipsizes its right 45% lane and both
            // left lines. Reuse the measured card when those captions do not fit.
            let classic_caption_overflow = |p: &egui::Painter, heading: &str, detail: Option<&str>, value: &str, editable: bool| {
                let inner = (width - 28.0 * s).max(1.0);
                let value_w =
                    paint::text_width(p, value, w::font(SpTypography::ACTIVITY_META * s));
                let left_lane = (inner - value_w - 12.0 * s).max(1.0);
                let title_font = if editable {
                    w::font_medium(SpTypography::FIELD_LABEL * s)
                } else {
                    w::font(SpTypography::FIELD_LABEL * s)
                };
                let value_lane = (inner * if editable { 0.45 } else { 0.55 }).max(1.0);
                heading.contains('\n') || value.contains('\n') || detail.is_some_and(|text| text.contains('\n'))
                    || recording_property_stack(
                        paint::text_width(p, heading, title_font),
                        detail.map_or(0.0, |text| paint::text_width(p, text,
                            w::font(SpTypography::FIELD_DESC * s))),
                        value_w, left_lane, value_lane,
                    )
            };
            let heading = t!("Game Recording");
            let manage_label = t!("Manage Game Recording");
            let manage_wraps = classic_caption_overflow(ui.painter(), heading, Some(&status_text), manage_label, true);
            let rec_act = if odin_body || master_off || save_label.is_some() || manage_wraps {
                let layout = BigPicture::measure_recording_manage_card(
                    ui.painter(), pos2(left, y), width, s, if master_off { 96.0 * s } else { card_detail_h },
                    heading, &status_text, hint, manage_label,
                    w::font(SpTypography::FIELD_LABEL * s), w::font(SpTypography::FIELD_DESC * s),
                );
                let (row, button) = (layout.card, layout.button);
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
                        paint::line_galley(&p, layout.heading_at, Align2::LEFT_TOP,
                            heading, layout.heading, title_ink);
                        paint::line_galley(&p, layout.status_at, Align2::LEFT_TOP,
                            &status_text, layout.status, desc_ink);
                        paint::line_galley(&p, layout.hint_at, Align2::LEFT_TOP, hint, layout.hint, desc_ink);
                        paint::line_galley(&p, button.center(), Align2::CENTER_CENTER,
                            manage_label, layout.action, btn_ink);
                    }
                    hit.activated
                })
            } else {
                let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                y += row_h;
                guarded_complete_property_row(ui,&mut bp.focus,settings_id,r,clip,settings_scope,|ui,focus|
                    primitives::sp_row_action(ui, focus, settings_id, r, clip,
                        heading, Some(&status_text),
                        Some(manage_label), false, s).activated)
            };
            if rec_act && recording_property_input_pass(ui.ctx()) {
                let prior_depth=bp.stack.len();
                let login=f.app.state.launch_epoch;
                let account_epoch=f.app.qam_identity_epochs().0;
                let viewport=ui.ctx().viewport_id();
                bp.open_property_recording_settings(ui.ctx(), f, id);
                // Only the existing real successful Manage navigation may
                // ask a bounded read-only policy worker. A PIN-blocked push
                // or passive paint can never warm either recorder or policy.
                if bp.page()==Page::Settings && bp.stack.len()==prior_depth+1
                    && bp.stack.ends_with(&[Page::GameManage(id),Page::Settings])
                    && let Some(owner)=owner
                    && super::super::signed_recording_owner(f.app)==Some(owner)
                    && f.app.state.launch_epoch==login && f.app.qam_identity_epochs().0==account_epoch
                    && !f.app.recording_private_surface() && ui.ctx().viewport_id()==viewport
                {
                    start_recording_policy_warm(RecordingPolicyWarmKey{owner,login,account_epoch,
                        app:id,depth:prior_depth,return_visit:bp.page_focus_epoch.wrapping_add(1),viewport},ui.ctx());
                }
                return (y - top + 36.0 * s).max(orig_view.height());
            }
            let policy_value = if master_off { t!("Disabled") }
                else if presentation == RecordingPropertyPresentation::Unavailable { t!("Unavailable") } else {
                policy_index.map(|idx| options[idx]).unwrap_or(t!("Unavailable"))
            };
            // Keep the normal right-hand well, but measure narrow/large-text
            // rows before placing controls. The well owns the stacked hit.
            let policy_input_scope = identity.filter(|_| policy_ready && clean_input && capture_input_ready)
                .map(|scope| scope.with(runtime_scope));
            // A display-only read of already cached policy is allowed even
            // if the independent runtime projection was unavailable.
            let policy_detail = recording_property_policy_detail(
                presentation,
                global_mode,
                observed_policy.or_else(|| master_off.then(|| try_recording_property_policy(owner, id)).flatten()),
            );
            // Both policy layouts render this readback once, as part of the cue.
            let cue_base = if master_off { t!("This game will not be recorded.") }
            else if !property_available { t!("Capture settings unavailable") }
            else if mode_hold.is_some() || policy_ready { policy_cue }
            else if policy.is_err() { t!("Capture settings unavailable") }
            else { t!("Unavailable") };
            let cue = recording_property_card_cue(
                cue_base,
                policy_detail.as_ref().map(|(label, detail)| (*label, detail.as_str())),
            );
            let cue_font = w::font(SpTypography::FIELD_DESC * s);
            let policy_wraps = classic_caption_overflow(ui.painter(), title, None, policy_value, policy_ready);
            let policy_act = if odin_body || master_off || policy_wraps {
                let p = ui.painter();
                let pad = (12.0 * s).min(width * 0.08);
                let inner = (width - 2.0 * pad).max(1.0);
                let title_font = w::font(SpTypography::FIELD_LABEL * s);
                let value_w = paint::text_width(p, policy_value, title_font.clone());
                let well_w = (if policy_ready { (value_w + 48.0 * s).clamp(250.0 * s, 290.0 * s) }
                    else { 250.0 * s }).min(inner * 0.5);
                let inline_left = (inner - well_w - 12.0 * s).max(1.0);
                let stacked = recording_property_stack(
                    paint::text_width(p, title, title_font.clone()),
                    paint::text_width(p, &cue, cue_font.clone()),
                    value_w + 36.0 * s, inline_left, well_w,
                );
                let well_w = if stacked { inner } else { well_w };
                let text_w = if stacked { inner } else { inline_left };
                let face_pad = (12.0 * s).min(well_w * 0.12);
                let arrow_lane = if policy_ready { (24.0 * s).min(well_w * 0.23) } else { face_pad };
                let label = recording_wrapped_galley(p, title, title_font.clone(), text_w);
                let sub = recording_wrapped_galley(p, &cue, cue_font, text_w);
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
                            Align2::LEFT_TOP, &cue, sub, description);
                        paint::line_galley(&p, pos2(well.left()+face_pad,well.center().y),
                            Align2::LEFT_CENTER, policy_value, value, ink);
                        if policy_ready {
                            let tip = pos2(well.right() - arrow_lane * 0.5, well.center().y);
                            let size = (5.0 * s).min(well.width() * 0.08);
                            p.add(egui::Shape::convex_polygon(vec![
                                tip + vec2(-size, -size * 0.45), tip + vec2(size, -size * 0.45), tip + vec2(0.0, size * 0.55)
                            ], ink, Stroke::NONE));
                        }
                    }
                    hit.is_some_and(|hit| hit.activated)
                };
                guarded_complete_property_row(ui,&mut bp.focus,policy_id,hit_rect,clip,policy_input_scope,draw)
            } else {
                let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                let activated = if !policy_ready {
                    ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(policy_id.with("complete-row-input")));
                    paint_locked_property(ui, &mut bp.focus, policy_id, row, clip, title, policy_value, false, s);
                    false
                } else {
                    guarded_complete_property_row(ui,&mut bp.focus,policy_id,row,clip,policy_input_scope,|ui,focus|
                        primitives::sp_row_action(ui,focus,policy_id,row,clip,title,
                            None,Some(policy_value),false,s).activated)
                };
                // The existing policy face is still the only focus/hit target;
                // the wrapping readback below it contributes only scroll extent.
                y = paint_recording_property_existing_cue(
                    ui.painter(), row, clip, &cue, cue_font, s,
                    if policy_ready { SpPalette::GREYNEUTRAL_12 } else { SpPalette::GREYNEUTRAL_10 },
                );
                activated
            };
            let prior_parent = ui.ctx().data(|d| d.get_temp::<RecordingPropertyPickerParent>(body_layout_key))
                .and_then(|parent| parent.reobserve(parent_geometry, frame));
            if policy_act && recording_property_input_pass(ui.ctx())
                && let (Some(scope), Ok(initial), Some(identity), Some(opener), Some(geometry), Some(prior_parent)) =
                    (live_scope, policy, identity, preference_opener, parent_geometry, prior_parent)
                && let Some(parent) = RecordingPropertyPickerParent::new(
                    geometry, frame, prior_parent.extent, orig_view.height(), bp.scroller("page").pos)
            {
                // This activation opens a chooser only; no mode or capture write.
                bp.focus.take_press();
                ui.ctx().data_mut(|d| {
                    d.insert_temp(key, RecordingPolicyDropdown { owner: scope.owner, app_id: id,
                        visit: scope.visit, initial, frame });
                    d.insert_temp(witness_key, RecordingPropertyPickerWitness::new(opener, identity));
                    d.insert_temp(picker_parent_key, parent);
                    d.remove::<PropertiesDropdownInput>(input_key);
                });
                ui.ctx().request_repaint();
                return parent.extent;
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
            if !discard_restoring && rows.should_retire(bp.focus.current, id, previous_scope, focus_scope) {
                reset_recording_focus(&mut bp.focus, view_clear.then_some(fallback));
                ui.ctx().request_repaint();
            }
            ui.ctx().data_mut(|d| {
                if let Some(scope) = focus_scope { d.insert_temp(focus_key, (frame, scope)); }
                else { d.remove::<(u64, Id)>(focus_key); }
            });
            let gesture_scope = action_scope.filter(|_| clean_input && capture_input_ready);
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
                    let candidate = authorization_ready && activated && recording_property_input_pass(ui.ctx());
                    let still_available = !candidate || try_recording_property_snapshot(f.app)
                        .is_some_and(|(master,_,live,_)| master == global_mode && master != RecordingMode::Off
                            && live.app_id == Some(id) && live.mode == mode
                            && super::super::recording_identity(f.app) == launch
                            && try_recording_property_policy(owner,id)==Some(policy));
                    if candidate && !still_available {
                        retire_recording_input(ui.ctx());
                        f.actions.push(extensions::Action::Toast(t!("Capture settings unavailable").into()));
                    }
                    let accepted = candidate && still_available;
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
                                (true, false) => Some(PropertyManualAction::Save(ticket)),
                                (false, true) => Some(PropertyManualAction::AskDiscard(ticket)),
                                _ => None,
                            }
                        }
                        Rows::Revoke => {
                            let label = if mode == RecordingMode::Manual { t!("Stop and save recording") }
                                else if active { t!("Stop recording") } else { t!("Revoke recording permission") };
                            runtime_row(Row::Revoke, label).then_some(PropertyManualAction::Revoke)
                        }
                        _ => None,
                    };
                    drop(runtime_row);
                    if let Some(action) = action.filter(|_| recording_property_input_pass(ui.ctx())) {
                        let current=try_recording_property_snapshot(f.app);
                        let live_owner=super::super::signed_recording_owner(f.app);
                        let live_policy=try_recording_property_policy(live_owner,id);
                        let global_now=current.as_ref().map(|(master,_,_,_)|*master);
                        let scope_now = recording_property_session_key(
                                property_preference_key(bp,ui,id,live_owner,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
                        let same_launch=global_now==Some(global_mode) && global_mode!=RecordingMode::Off
                            && launch.is_some() && super::super::recording_identity(f.app)==launch
                            && recording_property_presentation_is_current(preference_scope, scope_now,
                                i18n::language().code(), &snap.language)
                            && live_owner==owner && current.as_ref().is_some_and(|(_,_,live,_)|live.mode==mode && live.app_id==Some(id))
                            && live_policy==Some(policy);
                        let same_action=current.as_ref().is_some_and(|(_,_,live,_)|match action{
                            PropertyManualAction::Save(ticket)|PropertyManualAction::AskDiscard(ticket)=>
                                mode==RecordingMode::Manual&&live.manual_ticket==Some(ticket),
                            PropertyManualAction::Revoke=>live.can_revoke&&live.manual_ticket.is_none()
                                && active==matches!(live.state.as_ref(),
                                    Some(RecordingState::Recording { app_id: Some(game), .. }) if *game == id),
                        });
                        let result=if current.is_none() || live_policy.is_none(){
                            retire_recording_input(ui.ctx());
                            Err("Capture settings unavailable")
                        }else if same_launch&&same_action{
                            match action {
                                PropertyManualAction::AskDiscard(ticket) => {
                                    // The original destructive row is now only
                                    // a review opener. Its exact actor scope,
                                    // prior body extent and original scroll
                                    // are captured, not inferred from a label.
                                    let current_binding=property_discard_key(f.app,runtime_scope, Some(ticket),
                                        bp.page_since.to_bits(),bp.page_focus_epoch,ui.ctx().viewport_id());
                                    match (discard_binding,current_binding) {
                                        (Some(shown),Some(current)) if shown==current => {
                                            discard_opening = Some((current,bp.scroller("page").pos));
                                            clean_input = false;
                                            retire_recording_input(ui.ctx());
                                            Ok(())
                                        }
                                        _ => Err("Recording state changed"),
                                    }
                                }
                                other => match other.root() {
                                    Some(root) => super::super::request_recording_control(f.app,RecordingSurface::Settings,root),
                                    None => Err("Recording state changed"),
                                },
                            }
                        }else{Err("Recording state changed")};
                        if let Err(reason)=result{f.actions.push(extensions::Action::Toast(i18n::tr(reason).into()));}
                        bp.focus.take_press();
                        ui.ctx().request_repaint();
                    }
                }
            }

            // Passive result is independent of recording mode/readiness. Only
            // a complete, current gesture on the exact live job can cancel it.
            let cancel_id = Id::unique(("bp-game-recording-cancel-save", id));
            if let Some(save) = reentry.as_ref() {
                if let Some(cancel) = save.cancel.as_ref() {
                    let label = t!("Cancel save");
                    let layout = action_layout(ui, label, None);
                    let row = Rect::from_min_size(pos2(left, y), vec2(width, layout.height));
                    y = row.bottom() + rec_row_gap;
                    let scope = (view_clear && clean_input && discard_view && !discard_restoring)
                        .then(|| cancel.witness().with((visit, bp.page_focus_epoch, ui.ctx().viewport_id())));
                    if guarded_complete_property_row(ui, &mut bp.focus, cancel_id, row, clip, scope,
                        |ui, focus| paint_action(ui, focus, cancel_id, row, label, None, &layout))
                    {
                        if !property_view_clear(bp, ui, id, has_inline_confirm) || !cancel.request(f.app) {
                            f.actions.push(extensions::Action::Toast(t!("Save cancellation was not accepted").into()));
                        }
                        bp.focus.take_press();
                        ui.ctx().request_repaint();
                    }
                }
            }
            if reentry.as_ref().and_then(|save| save.cancel.as_ref()).is_none() {
                ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(cancel_id.with("complete-row-input")));
                if bp.focus.current == Some(cancel_id) {
                    reset_recording_focus(&mut bp.focus, view_clear.then_some(fallback));
                    ui.ctx().request_repaint();
                }
            }
            let recent_shortcut = (presentation == RecordingPropertyPresentation::GamePolicy && property_available)
                .then(|| recording_property_recent_shortcut(f.app, owner))
                .flatten();
            if runtime_current && !saving && !recording_storage_issue(receipt, Some(reason)) {
                if let Some((label, value)) = recording_replay_instruction_with_shortcut(
                    ctl.app_id, mode, state, source, receipt, recent_shortcut.as_deref(),
                ) {
                    y = paint_recording_info(ui, y, &label, &value);
                }
            }
            if presentation == RecordingPropertyPresentation::GamePolicy && property_available && mode != RecordingMode::Off {
                if let Some((label, value)) = recording_property_hotkey_info(f.app, owner, mode) {
                    y = paint_recording_info(ui, y, &label, &value);
                }
            }

            // A game preference is not permission. Keep the global slider in
            // Settings separate, and bind press/release to exactly what was read.
            let retention_id = |action: PropertyRetentionAction| {
                Id::unique(("bp-game-recording-retention", id, action as i8))
            };
            let mut offered_retention = [false; PropertyRetentionAction::ALL.len()];
            if let (Some(account), Some(Ok(entry))) = (owner, observed_entry)
                && let Some(minutes) = entry.effective_minutes(global_mode, buffer_minutes)
            {
                let source = if entry.minutes().is_some() { t!("Per-game override") } else { t!("Use global setting") };
                let title = t!("Background retention preference ({min} min)", min = minutes);
                y = paint_recording_info(ui, y, &format!("{title} · {source}"),
                    t!("Applies to the next authorization. It can shorten but cannot extend the current authorization."));
                let row_scope = preference_scope.filter(|_| view_clear && clean_input && capture_input_ready)
                    .map(|w| w.with((mode_code(global_mode), policy_index, buffer_minutes, entry.minutes())));
                for action in PropertyRetentionAction::ALL {
                    let Some(next) = action.target(minutes, entry.minutes()) else { continue };
                    let row_id = retention_id(action);
                    offered_retention[action.slot()] = true;
                    // Name the destination, not an ambiguous “−15 min” delta.
                    // Focus/accessibility now distinguishes the two actions too.
                    let (label,value) = match next {
                        Some(n) => (format!("{}: {}", t!("Per-game override"), t!("{n} min", n=n)), t!("Apply").to_owned()),
                        None => (t!("Use global setting").to_owned(), t!("{n} min", n=buffer_minutes)),
                    };
                    let layout=action_layout(ui,&label,Some(&value));
                    let r=Rect::from_min_size(pos2(left,y),vec2(width,layout.height));
                    y=r.bottom()+card_gap;
                    if guarded_complete_property_row(ui,&mut bp.focus,row_id,r,clip,row_scope,|ui,focus|
                        paint_action(ui,focus,row_id,r,&label,Some(&value),&layout))
                    {
                        let owner_now=super::super::signed_recording_owner(f.app);
                        let scope_now=recording_property_session_key(
                                property_preference_key(bp,ui,id,owner_now,&f.app.state,has_inline_confirm), f.app.qam_identity_epochs().0);
                        let unchanged=owner_now==Some(account)
                            && recording_property_presentation_is_current(preference_scope,scope_now,
                                i18n::language().code(),&snap.language)
                            && try_recording_property_snapshot(f.app).as_ref().is_some_and(|(m,n,_,_)|
                                (*m,*n)==(global_mode,buffer_minutes))
                            && try_recording_property_entry(owner_now,id)==Some(Ok(entry));
                        let result=if unchanged { super::super::set_game_recording_retention(f.app,account,id,entry,
                            (global_mode,buffer_minutes),next) } else { Err("Recording state changed") };
                        if let Err(reason)=result {f.actions.push(extensions::Action::Toast(i18n::tr(reason).into()));}
                        retire_recording_input(ui.ctx());
                        clean_input=false;
                        break;
                    }
                }
            }
            for action in PropertyRetentionAction::ALL {
                let old=retention_id(action);
                if !offered_retention[action.slot()] {
                    ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(old.with("complete-row-input")));
                    if bp.focus.current==Some(old) { reset_recording_focus(&mut bp.focus,view_clear.then_some(fallback)); }
                }
            }
            if !master_off && !super::super::property_recording_audio_available() {
                if odin_body {
                    y = paint_recording_info(ui, y, t!("Game audio"), t!("Unavailable"));
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    primitives::sp_row_info(ui.painter(), r, t!("Game audio"), t!("Unavailable"), s);
                    y = r.bottom();
                }
            }
            if !odin_body && !master_off {
                y = paint_recording_info(ui, y, t!("Local recording options"), local_hint);
            }
            #[cfg(target_os = "linux")]
            if !media_available {
                // Retire any previous gallery gesture on this paint; Manage
                // and the existing game-details/main-menu Media paths remain.
                ui.ctx().data_mut(|d| d.remove::<CompleteRowInput>(media_id.with("complete-row-input")));
            } else {
                let media_act = if odin_body {
                    let label=t!("Screenshots and game clips");
                    let value=Some(t!("Open"));
                    let layout=action_layout(ui,label,value);
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, layout.height));
                    y += layout.height + card_gap;
                    guarded_complete_property_row(ui,&mut bp.focus,media_id,r,clip,preference_scope.filter(|_|clean_input),|ui,focus|
                        paint_action(ui,focus,media_id,r,label,value,&layout))
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    guarded_complete_property_row(ui,&mut bp.focus,media_id,r,clip,preference_scope.filter(|_|clean_input),|ui,focus|
                        primitives::sp_row_action(ui,focus,media_id,r,clip,t!("Screenshots and game clips"),
                            None,None,false,s).activated)
                };
                if media_act {
                    bp.open(Page::Media(id), f.now);
                }
            }
            // Publish only from the ordinary fully arranged body. The
            // open/closed picker never supplies a replacement extent.
            let body_parent = parent_geometry.filter(|_| clean_input && recording_property_input_pass(ui.ctx()))
                .and_then(|geometry| RecordingPropertyPickerParent::new(geometry, frame,
                    (y - top + 36.0 * s).max(orig_view.height()), orig_view.height(), bp.scroller("page").pos));
            ui.ctx().data_mut(|d| match body_parent {
                Some(parent) => { d.insert_temp(body_layout_key, parent); }
                None => { d.remove::<RecordingPropertyPickerParent>(body_layout_key); }
            });
            if let Some((binding, origin_scroll)) = discard_opening {
                // Capture the body's real final extent (the ordinary
                // Properties return expression below the include). The
                // existing dropdown ink cache is not an ordinary body
                // receipt and cannot supply this value.
                let extent = (y - top + 36.0 * s).max(orig_view.height());
                if let Some(review) = PropertyDiscardReview::new(binding,frame,f.now,origin_scroll,extent) {
                    ui.ctx().data_mut(|d| d.insert_temp(discard_review_id,review));
                    reset_recording_focus(&mut bp.focus,Some(review.row(false)));
                    bp.preferred = Some(review.row(false));
                } else {
                    f.actions.push(extensions::Action::Toast(t!("Recording state changed").into()));
                }
                ui.ctx().request_repaint();
            }
        }
