{
        // A retired panel may refer to a now-disabled opener after an update,
        // changed volume, or verify transition. Focus only a live root action.
        fn installed_return_target(opener:Option<Id>,move_id:Id,verify_id:Id,manage_id:Id,
            move_ready:bool,verify_ready:bool,manage_ready:bool)->Id{
            if opener==Some(move_id)&&move_ready{move_id}
            else if opener==Some(manage_id)&&manage_ready{manage_id}
            else if opener==Some(verify_id)&&verify_ready{verify_id}
            else if move_ready{move_id}
            else if verify_ready{verify_id}
            else if manage_ready{manage_id}
            else{GamePropertiesTab::InstalledFiles.id()}
        }
        fn restore_installed_root(bp:&mut BigPicture,pending:&mut Option<Id>,target:Id){
            bp.focus.take_press();
            bp.focus.pause_frame();
            bp.focus.moved=true;
            bp.focus.by_pointer=false;
            bp.focus.current=Some(target);
            bp.preferred=Some(target);
            *pending=(target!=GamePropertiesTab::InstalledFiles.id()).then_some(target);
        }
        #[cfg(test)]
        {
            let move_id=Id::new("w37-move");
            let verify_id=Id::new("w37-verify");
            let manage_id=Id::new("w37-manage");
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,true,true,true),move_id);
            assert_eq!(installed_return_target(Some(manage_id),move_id,verify_id,manage_id,true,true,true),manage_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,true,false),verify_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,false,true),manage_id);
            assert_eq!(installed_return_target(Some(manage_id),move_id,verify_id,manage_id,true,false,false),move_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,false,false),GamePropertiesTab::InstalledFiles.id());
        }
        let back_key = installed_back_key(ui.ctx());
        let panel_key = Id::unique(("bp-installed-files-panel",ui.ctx().viewport_id()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let qa_legacy = installed.as_ref().is_some_and(|g|
                qa_tool_properties::enabled(id) && properties_owner.is_some() && has_manage_snapshot
                && active_tab == GamePropertiesTab::InstalledFiles && qa_tool_properties::clear(bp, ui)
                && property_view_clear(bp, ui, id, has_inline_confirm)
                && !f.app.exiting && !f.app.demo && qa_tool_properties::selected(id, g, &f.app.local).is_some());
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let qa_legacy = true;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let scoped = if qa_legacy { None } else {
                installed.as_ref().and_then(|g| manage::install::properties_integrity_view(bp, f, g))
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let scoped_blocking = !qa_legacy && (scoped.as_ref().is_some_and(|v| !v.can_start && !running && f.app.state.launching != Some(id))
                || f.app.state.integrity_verifies.get(&id).is_some_and(|snap|
                    snap.ticket.matches_context(f.app.state.steam_id, f.app.state.launch_epoch) && snap.phase.active()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let scoped_review = installed.as_ref().and_then(|g|
                manage::install::properties_integrity_review(&f.app.state, g, scoped.as_ref()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            manage::install::retire_properties_integrity_repair(bp, ui.ctx(), qa_legacy, scoped_review.as_ref());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let paint_scoped_readout = |ui: &Ui, y: &mut f32| {
                // Exactly the same request/receipt projection as the Downloads
                // page, including rejected, unknown-total, cancel and terminal.
                // An old Library report is never consulted on this route.
                if let Some(row) = scoped.as_ref().filter(|row| row.has_job) {
                    let p = ui.painter().with_clip_rect(clip);
                    *y = paint::wrapped(&p, pos2(left, *y + 4.0*s), &row.status,
                        w::font(SpTypography::FIELD_LABEL*s), SpPalette::HIGH_EMPHASIS, width, 5).bottom() + 8.0*s;
                    if let Some(fraction) = row.fraction {
                        let track = Rect::from_min_size(pos2(left, *y), vec2(width, 6.0*s));
                        p.rect_filled(track, paint::radius(2.0*s), SpPalette::GREYNEUTRAL_6);
                        let fill = Rect::from_min_size(track.min, vec2(track.width()*fraction.clamp(0.0,1.0), track.height()));
                        if fill.is_positive() { p.rect_filled(fill, paint::radius(2.0*s), SpPalette::PLAY_GREEN); }
                        *y = track.bottom()+12.0*s;
                    }
                }
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !scoped_blocking
                && manage::progress_show(bp, ui, f, id, &mut y, width) {
                paint_scoped_readout(ui, &mut y);
                // The live update/retry owns this view. Do not resurrect a
                // hidden pre-update accordion or its retired Back receipt.
                ui.ctx().data_mut(|d|{
                    d.remove::<InstalledBackReceipt>(back_key);
                    d.remove::<InstalledBackReceipt>(back_key.with("retired"));
                    d.remove::<PanelVisit>(panel_key);
                });
                f.view = orig_view;
                f.pad = orig_pad;
                f.s = orig_s;
                return (y - top).max(orig_view.height());
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !scoped_blocking
                && manage::retry_show(
                bp,
                ui,
                f,
                id,
                scoped_review.is_some() || (qa_legacy && snap.qa_verify_seq.is_some()
                    && snap.verify_report.is_some_and(|(_, _, healthy)| !healthy)),
                op_busy,
                &mut y,
                width,
            ) {
                paint_scoped_readout(ui, &mut y);
                // The live update/retry owns this view. Do not resurrect a
                // hidden pre-update accordion or its retired Back receipt.
                ui.ctx().data_mut(|d|{
                    d.remove::<InstalledBackReceipt>(back_key);
                    d.remove::<InstalledBackReceipt>(back_key.with("retired"));
                    d.remove::<PanelVisit>(panel_key);
                });
                f.view = orig_view;
                f.pad = orig_pad;
                f.s = orig_s;
                return (y - top).max(orig_view.height());
            }

        #[derive(Clone, PartialEq, Eq)]
        struct InstalledCopy {
            account: model::SteamId,
            login_epoch: u64,
            app: AppId,
            visit: (u64, u64),
            library: std::path::PathBuf,
            folder: std::path::PathBuf,
            bytes: u64,
            updated: Option<u64>,
            state: model::InstallState,
        }
        #[derive(Clone)]
        enum FilePanel {
            Move,
            Manage,
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            Review(local::storage_breakdown::MovePreflightReport),
        }
        #[derive(Clone)]
        struct PanelVisit {
            copy: InstalledCopy,
            panel: FilePanel,
            frame: u64,
        }
        if let Some(g) = installed.as_ref() {
            let copy = InstalledCopy {
                account: f.app.state.steam_id,
                login_epoch: f.app.state.launch_epoch,
                app: id,
                visit: (bp.page_focus_epoch, bp.page_since.to_bits()),
                library: g.library.clone(),
                folder: g.install_dir.clone(),
                bytes: g.size_on_disk,
                updated: g.last_updated,
                state: g.state,
            };
            let frame = ui.ctx().cumulative_frame_nr();
            let base_enabled = property_view_clear(bp, ui, id, false)
                && !f.app.demo && !f.app.exiting;
            let fresh = base_enabled && !bp.focus.moved && ui.ctx().current_pass_index() == 0
                && !ui.ctx().will_discard();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let current_copies = &f.app.local.installations;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let current_copies = &f.app.local.games;
            let copy_live = f.app.local.libraries.contains(&g.library)
                && current_copies.iter().any(|found| {
                    found.app_id == id
                        && found.library == g.library && found.install_dir == g.install_dir
                        && found.size_on_disk == g.size_on_disk && found.last_updated == g.last_updated
                        && found.state == g.state
                });
            let busy = !language_write_ready || f.app.state.moving.contains_key(&id)
                || f.app.state.backing_up.contains_key(&id);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let busy = busy || scoped_blocking;
            let old = ui.ctx().data(|d| d.get_temp::<PanelVisit>(panel_key));
            let move_id = Id::unique(("bp-installed-move-picker", id));
            let manage_id = Id::unique(("bp-installed-manage-picker", id));
            let manage_back = manage_id.with("back");
            let move_back = move_id.with("back");
            let returning_uninstall = bp.focus.current == Some(Id::unique(("bp-manage-uninst", id)))
                || pending_focus == Some(Id::unique(("bp-manage-uninst", id)));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let returning_move = bp.installed_move_picker_return_pending(id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let returning_move = false;
            let retired_receipt = take_installed_back_receipt(ui.ctx(), back_key.with("retired"))
                .filter(|receipt| installed_back_current(*receipt,copy.account,copy.app,copy.visit,frame));
            let retired=retired_receipt.is_some();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let allow_scoped_panel = !scoped_blocking;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let allow_scoped_panel = true;
            let visible = old.as_ref().filter(|v| {
                allow_scoped_panel && !retired && base_enabled && copy_live && v.copy == copy
                    && ((v.frame..=v.frame.saturating_add(1)).contains(&frame)
                        || (returning_move && matches!(&v.panel, FilePanel::Move))
                        || (returning_uninstall && matches!(&v.panel, FilePanel::Manage)))
            });
            let old_in_visit=old.as_ref().filter(|v|v.copy.account==copy.account
                && v.copy.login_epoch==copy.login_epoch && v.copy.app==copy.app && v.copy.visit==copy.visit);
            let invalidated=old_in_visit.is_some()&&visible.is_none();
            let closing=retired||invalidated;
            let fresh=fresh&&!closing;
            let mut next_panel = visible.map(|v| v.panel.clone());
            let panel = next_panel.clone();
            if bp.manage.cleanup_plan.is_some()
                && !matches!(panel.as_ref(), Some(FilePanel::Manage))
            {
                // A different copy, user, page or focus cannot inherit this plan.
                bp.manage.cancel_inline_confirm(&mut bp.focus);
            }

            let volume = manage::move_drive_labels(std::iter::once(g.library.as_path()))
                .into_iter().next().filter(|v| !v.trim().is_empty());
            let size = if copy_live {
                ui::bytes(g.size_on_disk)
            } else {
                t!("Unknown").to_owned()
            };
            let storage = if copy_live {
                match volume {
                    Some(volume) => t!("{size} on {drive}", size = size, drive = volume),
                    None => size,
                }
            } else {
                t!("Drive unavailable").to_owned()
            };
            if odin_body {
                let p = ui.painter().with_clip_rect(clip);
                let lbl = format!("{}: ", t!("Size of installation"));
                let font = w::font(SpTypography::ACTIVITY_META * s);
                let lbl_w = paint::text_width(&p, &lbl, font.clone());
                let h = 24.0 * s;
                let storage_w=paint::text_width(&p,&storage,w::font_medium(SpTypography::ACTIVITY_META*s));
                if lbl_w <= width * 0.45 && storage_w <= (width-lbl_w-5.0*s).max(1.0) {
                    paint::line(&p, pos2(left, y + h * 0.5), Align2::LEFT_CENTER,
                        &lbl, font, SpPalette::GREYNEUTRAL_11, width * 0.45);
                    paint::line(&p, pos2(left + lbl_w + 5.0 * s, y + h * 0.5), Align2::LEFT_CENTER,
                        &storage, w::font_medium(SpTypography::ACTIVITY_META * s), SpPalette::BLUE_8,
                        (width - lbl_w - 5.0 * s).max(1.0));
                    y += h + 18.0 * s;
                } else {
                    let mut job=egui::text::LayoutJob::simple(format!("{lbl}{storage}"),font,
                        SpPalette::GREYNEUTRAL_12,width.max(1.0));
                    job.wrap.break_anywhere=true;
                    let galley=p.layout_job(job);
                    let height=galley.size().y;
                    p.galley(pos2(left,y),galley,SpPalette::GREYNEUTRAL_12);
                    y+=height+18.0*s;
                }
            } else {
                primitives::sp_row_info(ui.painter(), Rect::from_min_size(pos2(left,y),vec2(width,row_h)),
                    t!("Size of installation"), &storage, s);
                y += row_h;
            }

            let action = |ui: &Ui, focus: &mut Focus, y: &mut f32, row: Id, title: &str,
                          caption: &str, disabled: Option<&str>| {
                let h = if odin_body { card_detail_h } else { row_h };
                let r = Rect::from_min_size(pos2(left, *y), vec2(width, h));
                *y += h + if odin_body { card_gap } else { 0.0 };
                if let Some(reason) = disabled {
                    if row == move_id {
                        paint_locked_property_button(ui, focus, row, r, clip, title, caption, reason, odin_body, s);
                    } else {
                        paint_locked_property(ui, focus, row, r, clip, title, reason, odin_body, s);
                    }
                    return false;
                }
                let target=if odin_body {r}else{
                    Rect::from_center_size(r.center(),vec2(r.width().max(paint::MIN_HIT_TARGET_PX),
                        r.height().max(paint::MIN_HIT_TARGET_PX)))
                };
                let activated=if odin_body {
                    paint_properties_card_action(ui, focus, row, r, clip, title, None, Some(caption), false, s)
                } else {
                    primitives::sp_row_action(ui, focus, row, r, clip, title, None, Some(caption), false, s).activated
                };
                activated&&complete_row_clip(target,clip)&&complete_row_clip(target,ui.clip_rect())
            };

            let live_target = f.app.local.libraries.iter().any(|p| p != &g.library)
                || bp.manage.move_targets.iter().any(|(p, _)| p != &g.library && f.app.local.libraries.contains(p));
            let move_block = if !copy_live {
                Some(t!("Drive unavailable"))
            } else if running {
                Some(t!("Available when no game is running"))
            } else if busy {
                Some(t!("Busy"))
            } else if copy.account == 0 || f.app.state.phase != client::state::Phase::LoggedIn {
                Some(t!("Sign in"))
            } else if secondary || !has_manage_snapshot || !base_enabled {
                Some(t!("Unavailable"))
            } else if !live_target {
                Some(t!("No other library drives available. Connect a drive and rescan libraries."))
            } else {
                None
            };
            let manage_ready=base_enabled&&copy_live&&allow_scoped_panel;
            let verify_id=Id::unique(("bp-manage-verify",id));
            let legacy_verify_ready=has_manage_snapshot&&!busy&&!running&&copy_live&&base_enabled;
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            let verify_ready=if qa_legacy{legacy_verify_ready}else{
                let available=base_enabled&&copy_live&&has_manage_snapshot&&!bp.pin_modal_open()
                    &&!bp.is_lock_screen_active()&&!bp.cloud_conflict.is_open()
                    &&bp.shortcut_picker.is_none()&&!bp.guide_chord_sheet;
                scoped.as_ref().and_then(|row|manage::install::properties_integrity_intent(row,
                    available&&!busy&&!running&&!op_busy,available)).is_some()
            };
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            let verify_ready=legacy_verify_ready;
            let return_to=|opener:Option<Id>|installed_return_target(opener,move_id,verify_id,manage_id,
                move_block.is_none(),verify_ready,manage_ready);
            let stale_root=if panel.is_none(){
                [pending_focus,bp.focus.current].into_iter().flatten().find(|row|
                    (*row==move_id&&move_block.is_some())||(*row==verify_id&&!verify_ready)
                    ||(*row==manage_id&&!manage_ready))
            }else{None};
            let closing=closing||stale_root.is_some();
            let fresh=fresh&&!closing;
            if closing{
                let original=retired_receipt.and_then(|r|old_in_visit.map(|_|r.opener))
                    .or_else(||old_in_visit.map(|v|match &v.panel{
                        FilePanel::Manage=>manage_id,
                        FilePanel::Move=>move_id,
                        #[cfg(not(all(target_os = "linux",target_arch = "aarch64")))]
                        FilePanel::Review(_)=>move_id,
                    })).or(stale_root);
                restore_installed_root(bp,&mut pending_focus,return_to(original));
                ui.ctx().request_repaint();
            }
            // W32 Storage Y is an explicit one-use source handoff, not a
            // synthetic A or a preselected destination. Only the real fully
            // painted opener in this exact new InstalledFiles visit can
            // consume it. An unavailable/covered source retires it instead.
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let storage_handoff = {
                let r = Rect::from_min_size(pos2(left, y), vec2(width,
                    if odin_body { card_detail_h } else { row_h }));
                let target = if odin_body { r } else {
                    Rect::from_center_size(r.center(), vec2(r.width().max(paint::MIN_HIT_TARGET_PX),
                        r.height().max(paint::MIN_HIT_TARGET_PX)))
                };
                let whole = target.is_finite() && target.is_positive()
                    && clip.is_finite() && clip.intersect(ui.clip_rect()).contains_rect(target);
                bp.take_storage_move_picker(f, ui.ctx(), g,
                    panel.is_none() && !closing && base_enabled && copy_live && allow_scoped_panel
                    && !busy && fresh && whole && move_block.is_none()
                    && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
                    && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet)
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let storage_handoff = false;
            if storage_handoff {
                // Do not borrow stale pending focus, a held A or an old
                // Properties panel; the existing chooser opens on Cancel.
                pending_focus = None;
                bp.focus.take_press();
                bp.focus.set_first_page_entry(false);
            }
            let switching = if panel.is_none() {
                if !closing&&pending_focus.is_none(){
                    bp.preferred=Some(return_to(None));
                }
                if move_block.is_none(){
                    manage::apply_uninstall_focus(&mut pending_focus, move_id,
                        &mut bp.preferred, &mut bp.focus.current);
                }
                let request = action(ui, &mut bp.focus, &mut y, move_id,
                    t!("Move this game's content to another folder or drive"),
                    t!("Move install folder"), move_block);
                if storage_handoff || request && fresh {
                    next_panel = Some(FilePanel::Move);
                    bp.focus.pause_frame();
                    bp.focus.current = Some(move_back);
                    bp.preferred = Some(move_back);
                    ui.ctx().request_repaint();
                    true
                } else {
                    false
                }
            } else {
                false
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if panel.is_none() && !switching && !qa_legacy {
                use manage::install::PropertiesIntegrityIntent;
                if verify_ready{
                    manage::apply_uninstall_focus(&mut pending_focus,verify_id,&mut bp.preferred,&mut bp.focus.current);
                }
                let available = base_enabled && copy_live && has_manage_snapshot && !bp.pin_modal_open()
                    && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
                    && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet;
                let live = available && fresh && !ui.ctx().will_discard();
                let intent = scoped.as_ref().and_then(|row| manage::install::properties_integrity_intent(row,
                    available && !busy && !running && !op_busy, available));
                let cancelling = matches!(intent.as_ref(), Some(PropertiesIntegrityIntent::Cancel(..)));
                let caption = if cancelling { t!("Cancel verification") } else { t!("Verify integrity of game files") };
                let h = if odin_body { card_detail_h } else { row_h };
                let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                y += h + if odin_body { card_gap } else { 0.0 };
                let controller_before = bp.focus.controller_press_on(verify_id);
                let activated = if intent.is_none() {
                    let reason = if !copy_live { t!("Drive unavailable") }
                        else if running { t!("Available when no game is running") }
                        else if scoped_blocking || op_busy { t!("Busy") }
                        else if copy.account == 0 { t!("Sign in") }
                        else { t!("Unavailable") };
                    paint_locked_property_button(ui, &mut bp.focus, verify_id, r, clip,
                        t!("Verify this game's files are installed correctly"), caption, reason, odin_body, s);
                    false
                } else if odin_body {
                    paint_properties_card_action(ui, &mut bp.focus, verify_id, r, clip,
                        t!("Verify this game's files are installed correctly"), None, Some(caption), false, s)
                } else {
                    primitives::sp_row_action(ui, &mut bp.focus, verify_id, r, clip, caption,
                        None, None, false, s).activated
                };
                // Compact rows use the primitive's real minimum hit rectangle.
                let target = if odin_body { r } else {
                    Rect::from_center_size(r.center(), vec2(r.width().max(paint::MIN_HIT_TARGET_PX),
                        r.height().max(paint::MIN_HIT_TARGET_PX)))
                };
                if manage::install::properties_integrity_permitted(bp, ui, intent.as_ref(), verify_id,
                    target, clip, activated, controller_before, live)
                    && let Some(ref request) = intent
                {
                    if !manage::install::submit_properties_integrity(bp, f, g, request) {
                        f.actions.push(extensions::Action::Toast(t!("Unavailable").into()));
                    }
                    ui.ctx().request_repaint();
                }
                paint_scoped_readout(ui, &mut y);
            }
            if panel.is_none() && !switching && qa_legacy {
                if verify_ready{
                    manage::apply_uninstall_focus(&mut pending_focus,verify_id,&mut bp.preferred,&mut bp.focus.current);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let tool_ink = qa_tool_properties::Cursor::start(ui, id, bp.focus.current == Some(verify_id));
                let verify_locked = !has_manage_snapshot || busy || running || !copy_live || !base_enabled;
                let verify_act = if verify_locked {
                    let h = if odin_body { card_detail_h } else { row_h };
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, h));
                    y += h + if odin_body { card_gap } else { 0.0 };
                    let reason = if !copy_live {
                        t!("Drive unavailable")
                    } else if running {
                        t!("Available when no game is running")
                    } else if busy {
                        t!("Busy")
                    } else if copy.account == 0 {
                        t!("Sign in")
                    } else {
                        t!("Unavailable")
                    };
                    paint_locked_property_button(ui, &mut bp.focus, verify_id, r, clip,
                        t!("Verify this game's files are installed correctly"),
                        t!("Verify integrity of game files"), reason, odin_body, s);
                    false
                } else if odin_body {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                    y += card_detail_h + card_gap;
                    paint_properties_card_action(
                        ui, &mut bp.focus, verify_id, r, clip,
                        t!("Verify this game's files are installed correctly"), None,
                        Some(t!("Verify integrity of game files")), false, s,
                    )
                } else {
                    let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                    y += row_h;
                    primitives::sp_row_action(
                        ui, &mut bp.focus, verify_id, r, clip,
                        t!("Verify integrity of game files"), None,
                        if op_busy { Some(t!("Busy")) } else { None }, false, s,
                    ).activated
                };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if let Some(start) = tool_ink && !verify_act && bp.focus.current == Some(verify_id)
                    && let Some((rect, Place::Page)) = bp.focus.focused() {
                    start.finish(ui, verify_id, rect, clip, qa_tool_properties::Action::Verify);
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if has_manage_snapshot && g.app_id == id {
                    drawn.verify = Some((clip, verify_locked, verify_act));
                }
                if verify_act && fresh {
                    if op_busy {
                        manage::notify_locked(bp, f, manage::busy_message());
                    } else {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        {
                            let pass = (qa_tool_properties::enabled(id) && properties_owner.is_some()
                                && has_manage_snapshot && active_tab == GamePropertiesTab::InstalledFiles
                                && qa_tool_properties::clear(bp, ui) && property_view_clear(bp, ui, id, has_inline_confirm)
                                && bp.focus.current == Some(verify_id) && !f.app.exiting && !f.app.demo
                                && qa_tool_properties::selected(id,g,&f.app.local).is_some())
                                .then(|| ui.ctx().cumulative_pass_nr());
                            if pass.is_some() {
                                with_library(f.app, f.actions, |lib, cx| lib.verify_game_properties(cx, g, pass));
                            }
                        }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        with_library(f.app, f.actions, |lib, cx| lib.verify_game_quiet(cx, g));
                    }
                }

                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let legacy_report = snap.verify_report.filter(|_| snap.qa_verify_seq.is_some());
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let legacy_report = snap.verify_report;
                if let Some((ok, total, _healthy)) = legacy_report {
                    let msg = t!("Last check: {ok} of {total} files OK", ok = ok, total = total);
                    let checked_row = Rect::from_min_size(pos2(left, y), vec2(width, if odin_body { card_single_h } else { row_h }));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let check_ink = snap.qa_verify_seq.and_then(|seq| qa_tool_properties::Cursor::start(ui, id, true).map(|cursor| (seq, cursor)));
                    if odin_body {
                        paint_properties_card_info(
                            ui, checked_row, clip, t!("Verify integrity of game files"), &msg, s,
                        );
                        y += card_single_h + card_gap;
                    } else {
                        primitives::sp_row_info(
                            ui.painter(),
                            checked_row,
                            t!("Verify integrity of game files"),
                            &msg,
                            s,
                        );
                        y += row_h;
                    }
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some((seq,cursor)) = check_ink {
                        cursor.last_check(ui, (bp.page_focus_epoch, bp.page_since.to_bits()), seq, checked_row, clip, &msg);
                    }
                }

            }
            if panel.is_none() && !switching {
                if manage_ready{
                    manage::apply_uninstall_focus(&mut pending_focus, manage_id,
                        &mut bp.preferred, &mut bp.focus.current);
                }
                if action(ui, &mut bp.focus, &mut y, manage_id, t!("Manage installed files"),
                          t!("Manage"), (!manage_ready).then(|| if !allow_scoped_panel { t!("Busy") } else { t!("Unavailable") }))
                    && fresh
                {
                    next_panel = Some(FilePanel::Manage);
                    bp.focus.pause_frame();
                    bp.focus.current = Some(manage_back);
                    bp.preferred = Some(manage_back);
                    ui.ctx().request_repaint();
                }
            }

            if panel.is_none() && !switching && (!live_target || !copy_live) && !busy {
                let scan_id = move_id.with("rescan");
                let can_rescan = base_enabled && copy.account != 0;
                if action(ui, &mut bp.focus, &mut y, scan_id, t!("Rescan libraries"),
                          t!("Rescan"), (!can_rescan).then(|| t!("Unavailable"))) && fresh
                {
                    f.actions.push(extensions::Action::ReloadLocal);
                    bp.focus.pause_frame();
                    ui.ctx().request_repaint();
                }
            }

            if matches!(panel.as_ref(), Some(FilePanel::Move)) {
                // Only explicit dismissal or a fresh current destination row
                // can affect this panel; opening it submits nothing.
                bp.preferred = Some(move_back);
                let close = action(ui, &mut bp.focus, &mut y, move_back,
                    t!("Move install folder"), t!("Cancel"), None) && fresh;
                if close || busy {
                    next_panel = None;
                    restore_installed_root(bp,&mut pending_focus,return_to(Some(move_id)));
                    ui.ctx().request_repaint();
                } else {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    manage::move_ui_show(bp, ui, f, g, busy, &mut y, left, width);
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    {
                        let targets: Vec<_> = f.app.local.libraries.iter()
                            .filter(|p| *p != &g.library).cloned().collect();
                        let labels = manage::move_drive_labels(targets.iter().map(|p| p.as_path()));
                        for (dest, caption) in targets.into_iter().zip(labels) {
                            let row = Id::unique(("bp-manage-move", id, &dest));
                            let description = t!("Move to {path}", path = caption);
                            if action(ui, &mut bp.focus, &mut y, row, &description, t!("Review move"),
                                      (!base_enabled).then(|| t!("Unavailable")))
                                && fresh
                            {
                                let active: Vec<AppId> = f.app.state.playing.into_iter()
                                    .chain(f.app.state.launching).collect();
                                match local::storage_breakdown::preflight_move_game(g, &dest, &active, None) {
                                    Ok(report) => {
                                        next_panel = Some(FilePanel::Review(report));
                                        bp.focus.current = Some(move_back);
                                        bp.focus.pause_frame();
                                    }
                                    Err(reason) => f.actions.push(extensions::Action::Toast(t!(
                                        "Move preflight check failed: {reason}", reason = reason))),
                                }
                            }
                        }
                    }
                }
            }

            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if let Some(FilePanel::Review(report)) = panel.as_ref() {
                let label = t!("Move to {path}", path = report.target_library.display());
                let status = format!("{} / {}", ui::bytes(report.game_bytes), ui::bytes(report.available_bytes));
                let line = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                primitives::sp_row_info(ui.painter(), line, &label, &status, s);
                y += row_h;
                bp.preferred = Some(move_back);
                let cancel = action(ui, &mut bp.focus, &mut y, move_back, t!("Review move"),
                    t!("Cancel"), None) && fresh;
                let target_live = f.app.local.libraries.contains(&report.target_library);
                let confirm = if cancel { false } else {
                    action(ui, &mut bp.focus, &mut y, move_id.with("confirm"),
                        t!("Confirm move"), t!("Move"),
                        (busy || !target_live || !copy_live).then(|| t!("Storage changed"))) && fresh
                };
                if cancel || !target_live || busy {
                    next_panel = None;
                    restore_installed_root(bp,&mut pending_focus,return_to(Some(move_id)));
                } else if confirm && visible.is_some_and(|v| frame > v.frame) {
                    let active: Vec<AppId> = f.app.state.playing.into_iter()
                        .chain(f.app.state.launching).collect();
                    let current = local::storage_breakdown::preflight_move_game(
                        g, &report.target_library, &active, None);
                    if current.ok().as_ref() == Some(report) {
                        // Queue only. Progress is shown only after a real worker event.
                        f.app.client.send(Command::MoveGame {
                            game: g.clone(), dest_library: report.target_library.clone(),
                        });
                    } else {
                        f.actions.push(extensions::Action::Toast(
                            t!("Storage or session changed. Review the move again.").into()));
                    }
                    next_panel = None;
                    restore_installed_root(bp,&mut pending_focus,return_to(Some(move_id)));
                }
            }

            if matches!(panel.as_ref(), Some(FilePanel::Manage)) {
                bp.preferred = Some(manage_back);
                if bp.manage.cleanup_plan.is_some() {
                    // The exact cleanup review, not this accordion, owns Cancel.
                } else if action(ui, &mut bp.focus, &mut y, manage_back, t!("Manage installed files"),
                                 t!("Cancel"), None) && fresh
                {
                    next_panel = None;
                    restore_installed_root(bp,&mut pending_focus,return_to(Some(manage_id)));
                    ui.ctx().request_repaint();
                }
                if next_panel.is_some() && bp.manage.cleanup_plan.is_none() {
                    let browse_id = Id::unique(("bp-manage-browse", id));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let tool_ink = qa_tool_properties::Cursor::start(ui, id, bp.focus.current == Some(browse_id));
                    let browse = action(ui, &mut bp.focus, &mut y, browse_id, t!("Browse local files"),
                        t!("Browse"), (!copy_live).then(|| t!("Drive unavailable")));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(start) = tool_ink && !browse && bp.focus.current == Some(browse_id)
                        && let Some((rect, Place::Page)) = bp.focus.focused()
                    {
                        start.finish(ui, browse_id, rect, clip, qa_tool_properties::Action::Browse);
                    }
                    if browse && fresh && copy_live && bp.manage.cleanup_plan.is_none() {
                        local::open_folder(&g.install_dir);
                    }
                }
            }
                // Scoped cache & compatibility prefix cleanup (Cancel focused by default).
                if matches!(panel.as_ref(), Some(FilePanel::Manage)) && next_panel.is_some() && !secondary {
                let path = g.install_dir.display().to_string();
                primitives::sp_row_info(ui.painter(),
                    Rect::from_min_size(pos2(left,y),vec2(width,row_h)),
                    t!("Location"), &path, s);
                y += row_h;
                    let cleanup_locked =
                        busy || !base_enabled || !copy_live;
                    let shader_id = Id::unique(("bp-manage-clean-shader", id));
                    let compat_id = Id::unique(("bp-manage-clean-compat", id));
                    manage::apply_uninstall_focus(
                        &mut pending_focus,
                        shader_id,
                        &mut bp.preferred,
                        &mut bp.focus.current,
                    );
                    let shader_act = if odin_body {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                        y += card_detail_h + card_gap;
                        paint_properties_card_action(
                            ui, &mut bp.focus, shader_id, r, clip,
                            t!("Clear shader cache (this game only)"), None,
                            Some(if cleanup_locked { t!("Busy") } else { t!("Clear") }), false, s,
                        )
                    } else {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                        y += row_h;
                        primitives::sp_row_action(
                            ui, &mut bp.focus, shader_id, r, clip,
                            t!("Clear shader cache (this game only)"), None,
                            if cleanup_locked { Some(t!("Busy")) } else { None }, false, s,
                        ).activated
                    };
                    if shader_act && fresh && bp.manage.cleanup_plan.is_none()
                    {
                        if cleanup_locked {
                            manage::notify_locked(
                                bp,
                                f,
                                if running {
                                    t!("Close the game first.")
                                } else {
                                    manage::busy_message()
                                },
                            );
                        } else {
                            match local::manage::plan_cleanup(
                                g,
                                local::manage::CleanupScope::ShaderCache,
                            ) {
                                Ok(plan) => {
                                    bp.manage.cleanup_plan = Some(plan);
                                    pending_focus =
                                        Some(Id::unique(("bp-manage-clean-cancel", id)));
                                    ui.ctx().request_repaint();
                                }
                                Err(e) => f.actions.push(extensions::Action::Toast(e)),
                            }
                        }
                    }

                    manage::apply_uninstall_focus(
                        &mut pending_focus,
                        compat_id,
                        &mut bp.preferred,
                        &mut bp.focus.current,
                    );
                    let compat_clean_act = if odin_body {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                        y += card_detail_h + card_gap;
                        paint_properties_card_action(
                            ui, &mut bp.focus, compat_id, r, clip,
                            t!("Clean compatibility prefix (preserves saves)"), None,
                            Some(if cleanup_locked { t!("Busy") } else { t!("Clear") }), false, s,
                        )
                    } else {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                        y += row_h;
                        primitives::sp_row_action(
                            ui, &mut bp.focus, compat_id, r, clip,
                            t!("Clean compatibility prefix (preserves saves)"), None,
                            if cleanup_locked { Some(t!("Busy")) } else { None }, false, s,
                        ).activated
                    };
                    if compat_clean_act && fresh && bp.manage.cleanup_plan.is_none()
                    {
                        if cleanup_locked {
                            manage::notify_locked(
                                bp,
                                f,
                                if running {
                                    t!("Close the game first.")
                                } else {
                                    manage::busy_message()
                                },
                            );
                        } else {
                            match local::manage::plan_cleanup(
                                g,
                                local::manage::CleanupScope::CompatPrefix,
                            ) {
                                Ok(plan) => {
                                    bp.manage.cleanup_plan = Some(plan);
                                    pending_focus =
                                        Some(Id::unique(("bp-manage-clean-cancel", id)));
                                    ui.ctx().request_repaint();
                                }
                                Err(e) => f.actions.push(extensions::Action::Toast(e)),
                            }
                        }
                    }

                    if let Some(plan) = bp.manage.cleanup_plan.clone().filter(|plan| {
                        let bucket = match plan.scope {
                            local::manage::CleanupScope::ShaderCache => "shadercache",
                            local::manage::CleanupScope::CompatPrefix => "compatdata",
                        };
                        plan.app_id == id
                            && plan.root == g.library.join("steamapps").join(bucket).join(id.to_string())
                    }) {
                        y += 10.0 * s;
                        let title = match plan.scope {
                            local::manage::CleanupScope::ShaderCache => {
                                t!("Confirm shader cache cleanup")
                            }
                            local::manage::CleanupScope::CompatPrefix => {
                                t!("Confirm compatibility prefix cleanup")
                            }
                        };
                        let detail = if plan.targets.is_empty() {
                            format!(
                                "{title} · {}",
                                t!("No cleanable files found in this scope.")
                            )
                        } else {
                            format!(
                                "{title} · {}: {} ({} {}) · {}",
                                t!("Will free"),
                                ui::bytes(plan.total_bytes),
                                plan.total_files,
                                t!("files"),
                                t!("Cancel touches zero files. Never touches saves, shared runtimes, or other games.")
                            )
                        };
                        let callout = Rect::from_min_size(pos2(left, y), vec2(width, 68.0 * s));
                        primitives::sp_warning_callout(ui.painter(), callout, &detail, true, s);
                        y = callout.bottom() + 10.0 * s;

                        let cancel_id = Id::unique(("bp-manage-clean-cancel", id));
                        bp.preferred = Some(cancel_id);
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            cancel_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                        let btn_w = ((width - 12.0 * s) * 0.5).min(240.0 * s);
                        let btn_h = paint::row_height(48.0, s);
                        let cancel_rect = Rect::from_min_size(pos2(left, y), vec2(btn_w, btn_h));
                        let confirm_rect = Rect::from_min_size(
                            pos2(cancel_rect.right() + 12.0 * s, y),
                            vec2(btn_w, btn_h),
                        );
                        let cancel_hit = primitives::sp_button(
                            ui,
                            &mut bp.focus,
                            cancel_id,
                            cancel_rect,
                            clip,
                            Some(icons::X),
                            t!("Cancel"),
                            SpButtonKind::Neutral,
                            None,
                            s,
                        );
                        let confirm_hit = primitives::sp_button(
                            ui,
                            &mut bp.focus,
                            Id::unique(("bp-manage-clean-confirm", id)),
                            confirm_rect,
                            clip,
                            Some(icons::TRASH),
                            t!("Confirm cleanup"),
                            if cleanup_locked || plan.targets.is_empty() {
                                SpButtonKind::Neutral
                            } else {
                                SpButtonKind::Danger
                            },
                            None,
                            s,
                        );
                        if cancel_hit.activated && fresh {
                            bp.manage.cancel_inline_confirm(&mut bp.focus);
                            pending_focus = Some(match plan.scope {
                                local::manage::CleanupScope::ShaderCache => shader_id,
                                local::manage::CleanupScope::CompatPrefix => compat_id,
                            });
                            ui.ctx().request_repaint();
                        } else if confirm_hit.activated && fresh {
                            if cleanup_locked {
                                manage::notify_locked(
                                    bp,
                                    f,
                                    if running {
                                        t!("Close the game first.")
                                    } else {
                                        manage::busy_message()
                                    },
                                );
                            } else if plan.targets.is_empty() {
                                manage::notify_locked(
                                    bp,
                                    f,
                                    t!("No cleanable files found in this scope."),
                                );
                            } else {
                                match local::manage::execute_cleanup(&plan, true) {
                                    Ok(report) => {
                                        f.actions.push(extensions::Action::Toast(format!(
                                            "{}: {}",
                                            t!("Cleanup complete, freed"),
                                            ui::bytes(report.freed_bytes)
                                        )));
                                    }
                                    Err(e) => f.actions.push(extensions::Action::Toast(e)),
                                }
                                bp.manage.cleanup_plan = None;
                                pending_focus = Some(match plan.scope {
                                local::manage::CleanupScope::ShaderCache => shader_id,
                                local::manage::CleanupScope::CompatPrefix => compat_id,
                            });
                            }
                        }
                        y = confirm_rect.bottom() + 14.0 * s;
                    }

                    // The launch row only opens the standard modal on the next draw.
                    y += 10.0 * s;
                    let cancel_id = Id::unique(("bp-manage-uninst-cancel", id));
                    let uninst_id = Id::unique(("bp-manage-uninst", id));
                    let uninstall_locked = busy || snap.uninstalling || !copy_live || !base_enabled;
                    manage::apply_uninstall_focus(
                        &mut pending_focus,
                        uninst_id,
                        &mut bp.preferred,
                        &mut bp.focus.current,
                    );
                    let label = if running {
                        t!("Close the game first.")
                    } else if snap.uninstalling {
                        t!("Uninstalling…")
                    } else {
                        t!("Uninstall")
                    };
                    let uninst_act = if odin_body {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, card_detail_h));
                        y += card_detail_h + card_gap;
                        paint_properties_card_action(
                            ui, &mut bp.focus, uninst_id, r, clip,
                            label, None, Some(label), true, s,
                        )
                    } else {
                        let r = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
                        y += row_h;
                        primitives::sp_row_action(
                            ui, &mut bp.focus, uninst_id, r, clip,
                            label, None, None, true, s,
                        ).activated
                    };
                    if uninst_act && fresh && bp.manage.cleanup_plan.is_none()
                    {
                        if uninstall_locked {
                            let msg = if running {
                                t!("Close the game first.")
                            } else if snap.uninstalling {
                                t!("Uninstalling…")
                            } else {
                                manage::busy_message()
                            };
                            manage::notify_locked(bp, f, msg);
                        } else {
                            manage::remember_review_row(bp, f.app.state.steam_id, id, uninst_id);
                            bp.manage.confirm_uninstall = true;
                            pending_focus = Some(cancel_id);
                            ui.ctx().request_repaint();
                        }
                    }
                }
            if ui.ctx().current_pass_index() == 0 {
                ui.ctx().data_mut(|d| {
                    if let Some(panel) = next_panel {
                        let opener = match &panel {
                            FilePanel::Manage => manage_id,
                            FilePanel::Move => move_id,
                            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                            FilePanel::Review(_) => move_id,
                        };
                        d.insert_temp(back_key, InstalledBackReceipt {
                            owner: copy.account, app: copy.app, visit: copy.visit, frame, opener,
                        });
                        d.insert_temp(panel_key, PanelVisit { copy, panel, frame });
                    } else {
                        d.remove::<PanelVisit>(panel_key);
                        d.remove::<InstalledBackReceipt>(back_key);
                    }
                });
            }
            } else {
                let retired=take_installed_back_receipt(ui.ctx(),back_key.with("retired")).is_some_and(|receipt|
                    installed_back_current(receipt,f.app.state.steam_id,id,
                        (bp.page_focus_epoch,bp.page_since.to_bits()),ui.ctx().cumulative_frame_nr()));
                let old=ui.ctx().data(|d|d.get_temp::<PanelVisit>(panel_key)).is_some_and(|v|
                    v.copy.account==f.app.state.steam_id&&v.copy.login_epoch==f.app.state.launch_epoch
                        &&v.copy.app==id&&v.copy.visit==(bp.page_focus_epoch,bp.page_since.to_bits()));
                ui.ctx().data_mut(|d| {
                    d.remove::<PanelVisit>(panel_key);
                    d.remove::<InstalledBackReceipt>(back_key);
                });
                if retired||old{
                    restore_installed_root(bp,&mut pending_focus,GamePropertiesTab::InstalledFiles.id());
                    ui.ctx().request_repaint();
                }
                if odin_body {
                    paint_properties_card_info(
                        ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                        clip, t!("Installed Files"), t!("Not installed"), s,
                    );
                    y += card_single_h + 8.0 * s;
                } else {
                    primitives::sp_row_info(
                        ui.painter(),
                        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                        t!("Installed Files"),
                        t!("Not installed"),
                        s,
                    );
                    y += row_h + 8.0 * s;
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if !op_busy && !launch_pending && manage::install_entry(bp, ui, f, id, &mut y, width) {
                    f.view = orig_view;
                    f.pad = orig_pad;
                    f.s = orig_s;
                    return (y - top).max(orig_view.height());
                }
            }
}
