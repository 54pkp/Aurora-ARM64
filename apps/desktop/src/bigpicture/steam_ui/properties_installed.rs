{
        // A retired panel may refer to a now-disabled opener after an update,
        // changed volume, or verify transition. Focus only a live root action.
        fn installed_return_target(opener:Option<Id>,move_id:Id,verify_id:Id,manage_id:Id,
            move_ready:bool,verify_ready:bool,manage_ready:bool,rescan:Option<Id>)->Id{
            if let Some(rescan)=rescan && opener==Some(rescan){rescan}
            else if opener==Some(move_id)&&move_ready{move_id}
            else if opener==Some(move_id)&&let Some(rescan)=rescan{rescan}
            else if opener==Some(manage_id)&&manage_ready{manage_id}
            else if opener==Some(verify_id)&&verify_ready{verify_id}
            else if move_ready{move_id}
            else if verify_ready{verify_id}
            else if manage_ready{manage_id}
            else if let Some(rescan)=rescan{rescan}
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
        // A new scan can reorder, add, or remove a destination while its
        // row is focused or a touch is in flight. A picker/review owns the
        // list it displayed, not just its source copy or a reused row ID.
        fn installed_move_list_changed(previous: Option<&[std::path::PathBuf]>,
            current: &[std::path::PathBuf]) -> bool {
            previous.is_some_and(|paths| paths != current)
        }
        fn installed_panel_scope_changed(
            shown: &InstalledCopy,
            current: &InstalledCopy,
            move_presentation_changed: bool,
            previous_libraries: Option<&[std::path::PathBuf]>,
            current_libraries: &[std::path::PathBuf],
        ) -> bool {
            shown != current
                || move_presentation_changed
                || installed_move_list_changed(previous_libraries, current_libraries)
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum InstalledDiskState {
            Ready, Missing, Changed, ReadOnly, Incomplete, Unknown,
        }
        impl InstalledDiskState {
            fn reason(self) -> Option<&'static str> {
                match self {
                    Self::Ready => None,
                    Self::Missing => Some(t!("Drive unavailable")),
                    Self::Changed => Some(t!("Storage changed")),
                    Self::ReadOnly => Some(t!("Read-only")),
                    Self::Incomplete => Some(t!("Scan incomplete")),
                    Self::Unknown => Some(t!("Unknown")),
                }
            }
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum CoherentVolumeError {
            ReadOnly,
            Unavailable,
            LibraryChanged,
            Unknown,
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        fn installed_receipt_disk_state<V>(receipt: &Result<V, CoherentVolumeError>) -> InstalledDiskState {
            match receipt {
                Ok(_) => InstalledDiskState::Ready,
                Err(CoherentVolumeError::ReadOnly) => InstalledDiskState::ReadOnly,
                Err(CoherentVolumeError::Unavailable) => InstalledDiskState::Missing,
                Err(CoherentVolumeError::LibraryChanged) => InstalledDiskState::Changed,
                Err(CoherentVolumeError::Unknown) => InstalledDiskState::Unknown,
            }
        }
        fn installed_disk_state(root_present: bool, exact_copy: bool, incomplete: bool,
            receipt: InstalledDiskState) -> InstalledDiskState {
            if !root_present { return InstalledDiskState::Missing; }
            if receipt != InstalledDiskState::Ready { return receipt; }
            if incomplete { return InstalledDiskState::Incomplete; }
            if !exact_copy { return InstalledDiskState::Unknown; }
            InstalledDiskState::Ready
        }
        // The manifest conversion maps missing/zero SizeOnDisk and an empty
        // depot sum to zero. The public field cannot prove an actual 0 B.
        fn installed_known_bytes(state: InstalledDiskState, bytes: u64) -> Option<u64> {
            (state == InstalledDiskState::Ready && bytes > 0).then_some(bytes)
        }
        fn installed_storage_caption(
            disk_state: InstalledDiskState,
            size_on_disk: Option<u64>,
            libraries: &[std::path::PathBuf],
            library: &std::path::Path,
        ) -> String {
            let copy_live = disk_state == InstalledDiskState::Ready;
            let disk_reason = disk_state.reason();
            let size = size_on_disk.and_then(|bytes| installed_known_bytes(disk_state, bytes))
                .map(ui::bytes)
                .unwrap_or_else(|| t!("Unknown").to_owned());
            if copy_live {
                match installed_source_caption(libraries, library) {
                    Some(volume) => t!("{size} on {drive}", size = size, drive = volume),
                    None => size,
                }
            } else {
                match disk_reason {
                    Some(reason) if reason != t!("Unknown") => format!("{size} - {reason}"),
                    _ => size,
                }
            }
        }
        // A full meter is not a terminal receipt, and a float conversion
        // must not turn a partial, unknown, or inconsistent sample into 100%.
        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        fn installed_progress_fraction(done: u64, total: u64) -> Option<f32> {
            if total == 0 || done > total { return None; }
            let f = (done as f64 / total as f64) as f32;
            Some(if done == total { 1.0 } else { f.min(f32::from_bits(1.0_f32.to_bits()-1)) })
        }

        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        fn installed_parent_transfer_readout(
            state: &client::State, id: AppId, installed: Option<&model::InstalledGame>,
            phase: manage::PropertiesTransferState, allow_copy_bytes: bool,
        ) -> Option<(String, Option<f32>)> {
            use manage::PropertiesTransferState as S;
            use model::DownloadPhase as P;
            let (text, meter) = property_transfer_readout(state, id, installed, phase, allow_copy_bytes)?;
            // Keep the parent's queue, recovery, error and identity precedence.
            if phase != S::Active || state.download_queue.contains(&id) {
                return Some((text, meter));
            }
            let Some(d) = state.downloads.get(&id).filter(|d| d.app_id == id && d.error.is_none())
                else { return Some((text, None)); };
            if d.phase == P::Downloading && !d.paused && !state.online() {
                return Some((t!("Offline").to_owned(), None));
            }
            // Only the currently measured axis belongs to this phase.
            // Preparing, Checking and Finishing may retain the old wire counters.
            let bytes = match d.phase {
                P::Downloading => Some((d.downloaded, d.download_total)),
                P::Verifying => Some((d.disk_done, d.disk_total)),
                _ => None,
            };
            let text = if d.phase == P::Verifying { t!("Verifying files…").to_owned() } else { text };
            Some((text, meter.and_then(|_| bytes.and_then(|(done, total)| installed_progress_fraction(done, total)))))
        }


        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        fn installed_progress_copy_live(
            id: AppId, game: Option<&model::InstalledGame>,
            libraries: &[std::path::PathBuf], copies: &[model::InstalledGame],
        ) -> bool {
            game.is_some_and(|g| libraries.contains(&g.library) && properties_exact_inventory_row(id, g, copies))
        }

        #[cfg(test)]
        #[test]
        fn w53_m48h_installed_parent_progress_uses_current_phase_and_copy() {
            use client::Link;
            use model::DownloadPhase as P;
            let id = 7;
            let library = std::path::PathBuf::from("/fixture/library");
            let game = model::InstalledGame { app_id: id, name: "Fixture".into(),
                install_dir: library.join("steamapps/common/game"), library: library.clone(),
                size_on_disk: 100, last_updated: Some(1), last_update_bytes: None,
                last_played: None, playtime_minutes: None, state: model::InstallState::Installed };
            let twin = model::InstalledGame { app_id: 8, ..game.clone() };
            let copies = [game.clone(), twin.clone()];
            let volumes = [library];
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(pos2(0.0,0.0), vec2(520.0,380.0));
            let mut state = client::State::default();
            let d = model::DownloadStatus { app_id: id, install_dir: Some(game.install_dir.clone()),
                speed: 81_000, ..Default::default() };
            for scale in [1.0, 1.5] {
                for (phase, link, net, disk, expected, label) in [
                    (P::Downloading, Link::Online, (30,100), (50,100), Some(0.3), Some(t!("Downloading"))),
                    (P::Finishing, Link::Online, (100,100), (100,100), None, None),
                    (P::Checking, Link::Online, (100,100), (60,100), None, None),
                    (P::Preparing, Link::Online, (100,100), (0,0), None, None),
                    (P::Downloading, Link::Reconnecting { attempt: 1, retry_in: 0 },
                        (100,100), (60,100), None, Some(t!("Offline"))),
                    (P::Downloading, Link::Online, (18,0), (0,0), None, None),
                    (P::Verifying, Link::Offline, (100,100), (8,32), Some(0.25), Some(t!("Verifying files…"))),
                    (P::Verifying, Link::Online, (100,100), (10,0), None, Some(t!("Verifying files…"))),
                    (P::Verifying, Link::Online, (100,100), (33,32), None, Some(t!("Verifying files…"))),
                    (P::Downloading, Link::Online, (u64::MAX-1,u64::MAX), (0,0),
                        Some(f32::from_bits(1.0_f32.to_bits()-1)), None),
                ] {
                    state.link = link;
                    state.downloads.insert(id, model::DownloadStatus { phase, downloaded: net.0,
                        download_total: net.1, disk_done: disk.0, disk_total: disk.1, ..d.clone() });
                    let live = installed_progress_copy_live(id, Some(&game), &volumes, &copies);
                    let state_kind = manage::properties_transfer_state(&state, id, Some(&game));
                    let (text, fraction) = installed_parent_transfer_readout(&state, id, Some(&game), state_kind, live).unwrap();
                    let mut y = 20.0;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        paint_property_transfer_readout(ui, screen, 12.0, &mut y, 244.0*scale, scale, &text, fraction);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    assert_eq!(fraction, expected, "{phase:?}, {link:?}, {net:?}, {disk:?}");
                    if let Some(label) = label { assert_eq!(text, label); }
                    assert!(out.shapes.iter().any(|shape| matches!(&shape.shape,
                        egui::Shape::Text(t) if t.galley.text() == text)));
                    assert_eq!(out.shapes.iter().filter(|shape| matches!(&shape.shape,
                        egui::Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_6)).count(),
                        usize::from(expected.is_some()));
                }
            }
            // Equal synthetic paths alone don't link an old transfer to another title.
            let other = manage::properties_transfer_state(&state, twin.app_id, Some(&twin));
            assert!(installed_parent_transfer_readout(&state, twin.app_id, Some(&twin), other, true).is_none());
            let kind = manage::properties_transfer_state(&state, id, Some(&game));
            let unavailable = installed_progress_copy_live(id, Some(&game), &[], &copies);
            assert!(!unavailable);
            assert!(installed_parent_transfer_readout(&state, id, Some(&game), kind, unavailable).unwrap().1.is_none());
            assert!(!installed_progress_copy_live(id, Some(&game), &volumes, &[game.clone(), game.clone()]));
            state.downloads.insert(id, model::DownloadStatus {
                phase: P::Failed, error: Some("operation cancelled.".to_owned()), ..d.clone()
            });
            let cancelled = manage::properties_transfer_state(&state, id, Some(&game));
            assert!(installed_parent_transfer_readout(&state, id, Some(&game), cancelled, true).is_none());
            state.downloads.insert(id, model::DownloadStatus {
                phase: P::Failed, error: Some("fixture failure".to_owned()), ..d
            });
            let failed = manage::properties_transfer_state(&state, id, Some(&game));
            assert_eq!(installed_parent_transfer_readout(&state, id, Some(&game), failed, true),
                Some((t!("The last download did not finish.").to_owned(), None)));
        }

        #[cfg(test)]
        #[test]
        fn w53_m48h_installed_moving_meter_does_not_fabricate_completion() {
            let move_read = |done_bytes, total_bytes, live| {
                let transfer = client::state::TransferProgress { done_bytes, total_bytes };
                installed_work_state(false, Some(&transfer), None, false, false, None,
                    None, None, false, false).copy_progress_readout(false, live).unwrap()
            };
            for (done, total) in [(10,0),(33,32)] {
                assert_eq!(move_read(done,total,true), (t!("Moving game…").to_owned(), None));
            }
            assert_eq!(move_read(8,32,false), (t!("Moving game…").to_owned(), None));
            assert_eq!(move_read(0,32,true).1, Some(0.0));
            assert_eq!(move_read(8,32,true).1, Some(0.25));
            let (almost, meter) = move_read(u64::MAX-1,u64::MAX,true);
            assert!(almost.ends_with("99%") && meter.unwrap() < 1.0);
            let (whole, meter) = move_read(32,32,true);
            assert!(whole.ends_with("100%") && meter == Some(1.0));
            let released = installed_work_state(false, None, None, false, false, None, None, None, false, false);
            assert!(!released.conflicting() && released.copy_progress_readout(false, true).is_none());
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum InstalledWorkState {
            Idle,
            Uninstalling,
            Moving(Option<(u64, u64)>),
            Updating(Option<(u64, u64)>),
            Verifying(Option<(u64, u64)>),
            ScopedVerifyBlocked(&'static str),
            BackingUp(Option<(u64, u64)>),
            Restoring(Option<(u64, u64)>),
            Launching,
            Busy,
        }
        impl InstalledWorkState {
            fn active(self) -> bool { self != Self::Idle }
            fn conflicting(self) -> bool { !matches!(self, Self::Idle | Self::Launching) }
            fn reason(self, online: bool) -> Option<&'static str> {
                match self {
                    Self::Idle => None,
                    Self::Uninstalling => Some(t!("Uninstalling…")),
                    Self::Moving(_) => Some(t!("Moving game…")),
                    Self::Updating(_) => Some(if online { t!("Downloading") } else { t!("Offline") }),
                    Self::Verifying(_) => Some(t!("Verifying files…")),
                    Self::ScopedVerifyBlocked(reason) => Some(reason),
                    Self::BackingUp(_) | Self::Restoring(_) | Self::Launching | Self::Busy => Some(t!("Busy")),
                }
            }
            #[cfg(test)]
            fn progress_readout(self, online: bool) -> Option<(String, Option<f32>)> {
                self.copy_progress_readout(online, true)
            }

            #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
            fn copy_progress_readout(self, online: bool, copy_live: bool) -> Option<(String, Option<f32>)> {
                let format_bytes = |label: &str, bytes: Option<(u64, u64)>| {
                    if copy_live && let Some((done, total)) = bytes
                        && let Some(fraction) = installed_progress_fraction(done, total)
                    {
                        let percent = u128::from(done) * 100 / u128::from(total);
                        (format!("{label} · {} / {} · {percent}%", ui::bytes(done), ui::bytes(total)), Some(fraction))
                    } else {
                        (label.to_owned(), None)
                    }
                };
                match self {
                    Self::Uninstalling => Some((t!("Uninstalling…").to_owned(), None)),
                    Self::Moving(bytes) => Some(format_bytes(t!("Moving game…"), bytes)),
                    Self::Updating(bytes) => Some(format_bytes(if online { t!("Downloading") } else { t!("Offline") }, bytes)),
                    Self::Verifying(bytes) => Some(format_bytes(t!("Verifying files…"), bytes)),
                    Self::BackingUp(bytes) | Self::Restoring(bytes) => Some(format_bytes(t!("Busy"), bytes)),
                    Self::Idle | Self::Launching | Self::Busy | Self::ScopedVerifyBlocked(_) => None,
                }
            }
        }
        #[allow(clippy::too_many_arguments)]
        fn installed_work_state(
            uninstalling: bool,
            moving: Option<&client::state::TransferProgress>,
            download: Option<&model::DownloadStatus>,
            queued: bool,
            held: bool,
            scoped_verify_reason: Option<&'static str>,
            backing_up: Option<&client::state::TransferProgress>,
            restoring: Option<&client::state::RestoreProgress>,
            launching: bool,
            op_busy: bool,
        ) -> InstalledWorkState {
            let bytes = |done: u64, total: u64| (total > 0 && done <= total).then_some((done, total));
            if uninstalling { return InstalledWorkState::Uninstalling; }
            if let Some(m) = moving { return InstalledWorkState::Moving(bytes(m.done_bytes, m.total_bytes)); }
            if let Some(reason) = scoped_verify_reason { return InstalledWorkState::ScopedVerifyBlocked(reason); }
            if let Some(d) = download {
                // A cancelled/failed active-looking row must not display its
                // old meter or unlock the still-unretired app operation.
                if d.error.is_some() && !matches!(d.phase,
                    model::DownloadPhase::Queued | model::DownloadPhase::Done | model::DownloadPhase::Failed) {
                    return InstalledWorkState::Busy;
                }
                if d.phase == model::DownloadPhase::Verifying {
                    let (done, total) = d.shown();
                    return InstalledWorkState::Verifying(bytes(done, total));
                }
                if !matches!(d.phase, model::DownloadPhase::Queued | model::DownloadPhase::Done | model::DownloadPhase::Failed) {
                    let (done, total) = d.shown();
                    return InstalledWorkState::Updating(bytes(done, total));
                }
            }
            if queued || held { return InstalledWorkState::Updating(None); }
            if let Some(b) = backing_up { return InstalledWorkState::BackingUp(bytes(b.done_bytes, b.total_bytes)); }
            if let Some(r) = restoring { return InstalledWorkState::Restoring(bytes(r.done_bytes, r.total_bytes)); }
            if launching { return InstalledWorkState::Launching; }
            if op_busy { return InstalledWorkState::Busy; }
            InstalledWorkState::Idle
        }
        #[cfg(test)]
        fn absence_confirmed(received: bool, incomplete: bool, another_copy: bool) -> bool {
            properties_no_copy_evidence(received, incomplete, another_copy) == PropertiesCopyEvidence::Absent
        }
        /// Discovery publishes cached identities separately from the consumed
        /// inventory. If a previously displayed mount changes first, do not
        /// attach its new identity to the old inventory revision.
        fn paired_inventory(prior: Option<(u64, bool, bool)>, revision: u64) -> bool {
            prior.is_none_or(|(old_revision, same_volume, was_paired)|
                old_revision != revision || (same_volume && was_paired))
        }

        // Discovery tracks physical volumes per scanner generation, not per game
        // or open property page. Rendering B must never erase A's rejection.
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        #[derive(Clone)]
        struct InstalledVolumePairs<V> {
            scope: (model::SteamId, u64, u64), // owner, login epoch, inventory revision
            roots: std::collections::BTreeMap<std::path::PathBuf, (Option<V>, bool)>,
        }
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        impl<V: Clone + PartialEq> InstalledVolumePairs<V> {
            fn new(scope: (model::SteamId, u64, u64)) -> Self {
                Self { scope, roots: Default::default() }
            }
            fn observe(&mut self, scope: (model::SteamId, u64, u64), root: &std::path::Path,
                volume: &Option<V>, publish: bool) -> bool {
                if self.scope != scope {
                    if !publish { return true; }
                    self.roots.clear();
                    self.scope = scope;
                }
                let old = self.roots.get(root);
                let paired = paired_inventory(old.map(|(was, allowed)|
                    (self.scope.2, was == volume, *allowed)), scope.2);
                if publish && old.is_none_or(|(was, allowed)| was != volume || *allowed != paired) {
                    self.roots.insert(root.to_owned(), (volume.clone(), paired));
                }
                paired
            }
        }

        fn installed_source_caption(roots: &[std::path::PathBuf], source: &std::path::Path) -> Option<String> {
            manage::inventory_drive_caption(roots,source)
        }

        #[cfg(test)]
        fn w52_disk_row_volume_regression() {
            use std::path::Path;
            let a = Path::new("/run/media/fixture/EG8Y7/First");
            let b = Path::new("/run/media/fixture/EG8Y7/Second");
            let c = Path::new("/fixture/internal");
            let roots = vec![c.to_owned(), a.to_owned(), b.to_owned()];
            let first = installed_source_caption(&roots, a).unwrap();
            let second = installed_source_caption(&roots, b).unwrap();
            assert!(first.starts_with("2/3 · ") && second.starts_with("3/3 · "));
            assert!(!second.contains("/run/media/") && first != second);
            assert_eq!(installed_source_caption(&[a.to_owned()], a),
                manage::move_drive_labels(std::iter::once(a)).pop());
            assert!(installed_source_caption(&[c.to_owned()], a).is_none());
            assert!(installed_source_caption(&[a.to_owned(), a.to_owned()], a).is_none());
            let scope = (7, 4, 10);
            let mut pairs = InstalledVolumePairs::new(scope);
            assert!(pairs.observe(scope, a, &Some(1), true));
            assert!(pairs.observe(scope, b, &Some(2), true));
            assert!(!pairs.observe(scope, a, &None, true)); // offline
            assert!(pairs.observe(scope, b, &Some(2), true));
            assert!(!pairs.observe(scope, a, &Some(9), true)); // remount, no publication
            assert!(!pairs.observe(scope, a, &Some(1), true)); // old medium also stays retired
            assert!(pairs.observe((7, 4, 11), a, &Some(1), false)); // discarded pass
            assert!(!pairs.observe(scope, a, &Some(1), false));
            assert!(pairs.observe((7, 4, 11), a, &Some(1), true)); // newer inventory
            assert_eq!(pairs.roots.len(), 1);
            assert!(!pairs.observe((7, 4, 11), a, &Some(2), true));
            assert!(pairs.observe((7, 5, 11), a, &Some(2), true)); // new login
            assert!(pairs.observe((8, 5, 11), a, &Some(3), true)); // new owner
        }

        fn installed_inventory_size(bytes: u64, work: InstalledWorkState, scan: InstalledScanState) -> Option<u64> {
            // The installation may still have a verified location, but its
            // last manifest byte count is not a completed measurement while
            // file-changing work or a replacement inventory is outstanding.
            (scan == InstalledScanState::Idle
                && !matches!(work, InstalledWorkState::Updating(_) | InstalledWorkState::Moving(_)
                    | InstalledWorkState::Uninstalling | InstalledWorkState::Restoring(_)))
                .then_some(bytes)
        }
        fn installed_rescan_row(disk: InstalledDiskState, inventory_size: Option<u64>,
            live_target: bool, scan: InstalledScanState, allowed: bool,
            idle_for_size_recovery: bool) -> (bool, bool) {
            let existing = !live_target || disk != InstalledDiskState::Ready
                || scan != InstalledScanState::Idle;
            // A paired copy can outlive a bad/missing SizeOnDisk in its ACF.
            // A different library supplies a Move destination, not size proof.
            let missing_size = disk == InstalledDiskState::Ready
                && inventory_size.is_some_and(|bytes| installed_known_bytes(disk, bytes).is_none());
            (existing || missing_size, allowed && (existing || (missing_size && idle_for_size_recovery)))
        }
        #[cfg(any(test, not(all(target_os = "linux", target_arch = "aarch64"))))]
        fn installed_move_review_current(
            shown: Id,
            current: Id,
            report: &local::storage_breakdown::MovePreflightReport,
            app: AppId,
            source: &std::path::Path,
            targets: &[std::path::PathBuf],
        ) -> bool {
            shown == current && report.app_id == app && report.source_library.as_path() == source
                && report.target_library.as_path() != source
                && targets.iter().filter(|path| *path == &report.target_library).count() == 1
        }
        fn queue_installed_scan(app:&crate::app::SteamApp, ctx:&egui::Context,
            actions:&mut Vec<extensions::Action>, now:f64) -> bool {
            if actions.iter().any(|a| matches!(a,extensions::Action::ReloadLocal))
                || !app.reserve_installed_scan(ctx,now) {return false;}
            actions.push(extensions::Action::ReloadLocal);
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            true
        }
        fn installed_panel_available(base_enabled: bool, copy_live: bool, busy: bool) -> bool {
            base_enabled && copy_live && !busy
        }
        // A read-only local verification can survive a network transition.
        // Its old input cannot: the operation stamp must also match the
        // presentation that the player actually saw, not just point geometry.
        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        fn installed_verify_presentation(
            inventory: Id, locale: &str, scale: f32, pixels_per_point: f32,
            connection: impl std::hash::Hash + std::fmt::Debug,
        ) -> Option<Id> {
            (scale.is_finite() && scale > 0.0 && pixels_per_point.is_finite() && pixels_per_point > 0.0)
                .then(|| inventory.with((locale, scale.to_bits(), pixels_per_point.to_bits(), connection)))
        }

        #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
        fn installed_scoped_verify_readout<'a>(
            activity: crate::builtin::downloads::IntegrityActivity,
            status: &'a str, fraction: Option<f32>, lang: i18n::Lang,
        ) -> (&'a str, Option<f32>) {
            use crate::builtin::downloads::{IntegrityActivity as A, installed_verify_pending_label};
            // Cancellation/acceptance wait has no ongoing percentage.
            // The actor may still retain a final full byte sample, but that
            // is not success or fresh work after the user requested Stop.
            if let Some(pending) = installed_verify_pending_label(activity, lang) {
                return (pending, None);
            }
            (status, fraction.filter(|value| activity == A::Running
                && value.is_finite() && (0.0..=1.0).contains(value)))
        }

        // An AppID-level legacy receipt is not evidence for a disconnected or
        // unpublished installation. Retain the receipt itself, but do not paint
        // its file counts until the current copy and inventory are available.
        fn installed_legacy_verify_report(
            report: Option<(usize, usize, bool)>,
            disk: InstalledDiskState,
            scan: InstalledScanState,
            transfer: manage::PropertiesTransferState,
        ) -> Option<(usize, usize, bool)> {
            report.filter(|_| {
                disk == InstalledDiskState::Ready
                    && scan == InstalledScanState::Idle
                    && transfer == manage::PropertiesTransferState::Idle
            })
        }

        #[cfg(test)]
        #[test]
        fn w53_m57v_legacy_verify_report_needs_current_inventory() {
            use manage::PropertiesTransferState as Transfer;
            let done = Some((18, 18, true));
            let incomplete = Some((11, 18, false));
            let show = installed_legacy_verify_report;
            for report in [done, incomplete] {
                assert_eq!(show(report, InstalledDiskState::Ready, InstalledScanState::Idle, Transfer::Idle), report);
                for disk in [InstalledDiskState::Missing, InstalledDiskState::Changed,
                    InstalledDiskState::ReadOnly, InstalledDiskState::Incomplete, InstalledDiskState::Unknown] {
                    assert_eq!(show(report, disk, InstalledScanState::Idle, Transfer::Idle), None);
                }
                for scan in [InstalledScanState::Requested, InstalledScanState::Unconfirmed] {
                    assert_eq!(show(report, InstalledDiskState::Ready, scan, Transfer::Idle), None);
                }
                for transfer in [Transfer::Active, Transfer::Recovery] {
                    assert_eq!(show(report, InstalledDiskState::Ready, InstalledScanState::Idle, transfer), None);
                }
            }
            assert_eq!(show(None, InstalledDiskState::Ready, InstalledScanState::Idle, Transfer::Idle), None);
        }

        fn installed_verify_action_reason<'a>(hold: bool, caption: &str, disabled: Option<&'a str>)
            -> Option<&'a str> {
            // Pending Verify uses the same status for its caption and lock
            // reason. Painting it twice inflates a stacked card at large type.
            // Only suppress the duplicate presentation, never the lock.
            disabled.filter(|reason| !hold || *reason != caption)
        }

        #[cfg(test)]
        #[test]
        fn w53_m53s_pending_verify_caption_keeps_distinct_disabled_reason() {
            let pending = "Cancellation requested. Waiting for confirmation.";
            assert_eq!(installed_verify_action_reason(true, pending, Some(pending)), None);
            let distinct = "The selected library is unavailable.";
            assert_eq!(installed_verify_action_reason(true, pending, Some(distinct)), Some(distinct));
            assert_eq!(installed_verify_action_reason(false, pending, Some(pending)), Some(pending));
            assert_eq!(installed_verify_action_reason(true, pending, None), None);
        }

        // The stacked action uses the same unelided text lane for disabled
        // reasons and title/caption, including long other-copy explanations.
        fn installed_action_text_galley(p: &egui::Painter, text: &str, font: egui::FontId, lane: f32)
            -> std::sync::Arc<egui::Galley>
        {
            let mut job = egui::text::LayoutJob::simple(
                text.to_owned(), font, Color32::PLACEHOLDER, lane.max(1.0),
            );
            job.wrap.break_anywhere = true;
            p.layout_job(job)
        }

        // The native integrity status and the cross-platform Browse receipt
        // both use this wrapping helper, including outside test builds.
        fn installed_verify_status_galley(p: &egui::Painter, status: &str, width: f32, scale: f32)
            -> std::sync::Arc<egui::Galley>
        {
            let mut layout = egui::text::LayoutJob::simple(
                status.to_owned(), w::font(SpTypography::FIELD_LABEL*scale),
                Color32::PLACEHOLDER, width.max(1.0),
            );
            layout.wrap.break_anywhere = true;
            p.layout_job(layout)
        }
        // The install-size text and secondary Manage option share a band.
        // Reserve its trailing gap once after the actual taller member;
        // do not let the button's bottom collapse the first card's spacing.
        fn installed_size_band_layout(
            top: f32, text_bottom: f32, manage: Option<(f32, bool)>, s: f32,
        ) -> (Option<f32>, f32) {
            let gap = 18.0 * s;
            let Some((height, alongside)) = manage else {
                return (None, text_bottom + gap);
            };
            let manage_top = if alongside { top } else { text_bottom + 8.0 * s };
            (Some(manage_top), text_bottom.max(manage_top + height) + gap)
        }

        fn installed_action_visible(target: Rect, viewport: Rect) -> bool {
            target.is_finite() && target.is_positive() && viewport.is_finite()
                && target.width() + 0.01 >= paint::MIN_HIT_TARGET_PX
                && target.height() + 0.01 >= paint::MIN_HIT_TARGET_PX
                && viewport.contains_rect(target)
        }

        fn installed_action_needs_reveal(target: Rect, viewport: Rect) -> bool {
            target.is_finite() && target.is_positive() && viewport.is_finite()
                && target.height() <= viewport.height()
                && target.left() >= viewport.left() && target.right() <= viewport.right()
                && !viewport.contains_rect(target)
        }

        fn keep_installed_verify_status_focus(ui: &mut Ui, focus: &mut Focus, row: Id, target: Rect, clip: Rect) {
            // Register only logical focus for the existing focused row, with
            // neither a pointer hit nor an actionable controller edge.
            focus.take_press();
            let passive = ui.new_child(egui::UiBuilder::new().max_rect(target).disabled());
            let _ = focus.item(&passive, row, target, Rect::NOTHING, Place::Page);
            if target.intersect(clip).is_positive() {
                focus.ring_around_clipped(target, 0.0, clip);
            }
        }

        fn installed_root_retired(row: Id, availability: [(Id, bool); 4]) -> bool {
            availability.into_iter().any(|(id, available)| id == row && !available)
        }
        // The stock warning painter deliberately truncates at three lines.
        // A review is different: the actual safety text must have room before
        // either action is presented, even with unbroken translated words.
        fn installed_warning_text(p: &egui::Painter, detail: &str, width: f32, s: f32)
            -> (f32, std::sync::Arc<egui::Galley>) {
            let icon_w = paint::text_width(p, icons::WARNING, w::font(16.0 * s));
            let inset = 24.0 * s + icon_w;
            let mut job = egui::text::LayoutJob::simple(detail.to_owned(),
                w::font(SpTypography::ACTIVITY_META * s), SpPalette::HIGH_EMPHASIS,
                (width - inset - 12.0 * s).max(1.0));
            job.wrap.break_anywhere = true;
            (inset, p.layout_job(job))
        }
        fn installed_review_required_width(p: &egui::Painter, icon: &str, label: &str, s: f32) -> f32 {
            paint::text_width(p, icon, w::font(16.0 * s))
                + paint::text_width(p, label, w::font_bold(SpTypography::FIELD_LABEL * s))
                + 36.0 * s
        }
        // Use the ordinary two-button geometry whenever the real painted
        // labels fit. Otherwise stack the actions, not their targets. Extremely
        // narrow buttons get a measured full label instead of an ellipsis.
        fn installed_review_controls(p: &egui::Painter, x: f32, y: f32, width: f32,
            s: f32, cancel: &str, confirm: &str)
            -> (Rect, Rect, Option<std::sync::Arc<egui::Galley>>, Option<std::sync::Arc<egui::Galley>>) {
            let gap = 12.0 * s;
            let compact = ((width - gap) * 0.5).min(240.0 * s);
            let cancel_need = installed_review_required_width(p, icons::X, cancel, s);
            let confirm_need = installed_review_required_width(p, icons::TRASH, confirm, s);
            let stacked = compact < cancel_need.max(confirm_need)
                || compact < paint::MIN_HIT_TARGET_PX;
            let button_w = if stacked { width } else { compact };
            let wrap = |label: &str, need: f32| {
                (need > button_w).then(|| {
                    let pad = (14.0 * s).min(button_w * 0.12);
                    let mut job = egui::text::LayoutJob::simple(label.to_owned(),
                        w::font_bold(SpTypography::FIELD_LABEL * s), Color32::PLACEHOLDER,
                        (button_w - 2.0 * pad).max(1.0));
                    job.wrap.break_anywhere = true;
                    p.layout_job(job)
                })
            };
            let cancel_text = wrap(cancel, cancel_need);
            let confirm_text = wrap(confirm, confirm_need);
            let button_height = |text: Option<&std::sync::Arc<egui::Galley>>| {
                paint::row_height(48.0, s).max(text.map_or(0.0, |g| g.size().y + 16.0 * s))
            };
            let a = Rect::from_min_size(pos2(x, y), vec2(button_w, button_height(cancel_text.as_ref())));
            let b = Rect::from_min_size(
                if stacked { pos2(x, a.bottom() + gap) } else { pos2(a.right() + gap, y) },
                vec2(button_w, button_height(confirm_text.as_ref())));
            (a, b, cancel_text, confirm_text)
        }
        #[allow(clippy::too_many_arguments)]
        fn installed_review_button(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
            icon: &str, label: &str, kind: SpButtonKind, wrapped: Option<&std::sync::Arc<egui::Galley>>,
            scope: Option<Id>, s: f32) -> bool {
            let neutral = kind == SpButtonKind::Neutral;
            // Use the stock button's complete expanded hit target, not just
            // its visual bounds. Clipped input may only reveal the control.
            let target = Rect::from_center_size(rect.center(), vec2(
                rect.width().max(paint::MIN_HIT_TARGET_PX),
                rect.height().max(paint::MIN_HIT_TARGET_PX)));
            let gesture = begin_complete_property_row(ui, focus, id, target, clip, scope);
            let hit = primitives::sp_button(ui, focus, id, rect, clip,
                wrapped.is_none().then_some(icon), if wrapped.is_some() { "" } else { label },
                kind, None, s);
            if let Some(galley) = wrapped {
                let p = ui.painter().with_clip_rect(rect.intersect(clip));
                let ink = if hit.focused && neutral { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
                paint::line_galley(&p, rect.center(), Align2::CENTER_CENTER, label, galley.clone(), ink);
                paint::qa_record_control(&p, rect.intersect(clip), label);
                record_qa_focus_label(id, rect, clip, hit.focused, label);
            }
            gesture.accept(ui, id, hit.activated) && complete_row_clip(target, clip)
                && complete_row_clip(target, ui.clip_rect())
        }
        fn installed_move_input(copy: Id, viewing_picker: bool, locale: &str, game_language: &str) -> Id {
            copy.with((viewing_picker, locale, game_language))
        }
        fn installed_copy_input_keys(
            copy: Id, inventory: impl egui::AsIdSalt, locale: &str, game_language: &str,
        ) -> (Id, Id) {
            (copy.with(inventory), installed_move_input(copy, true, locale, game_language))
        }
        #[cfg(test)]
        {
            static MOVE_SPACE_INVENTORY: std::sync::Once = std::sync::Once::new();
            MOVE_SPACE_INVENTORY.call_once(|| {
                w53_m42l_installed_move_space_retains_only_the_current_inventory();
                w53_m43k_installed_panel_retires_changed_copy_and_keeps_unchanged_scope();
            });
            let scope = Id::new(("installed-verify", 12_u64, 91_u32));
            let first = scope.with((10_u64, InstalledScanState::Idle));
            let pending = scope.with((10_u64, InstalledScanState::Requested));
            let new = scope.with((11_u64, InstalledScanState::Idle));
            let live = |inventory, locale, scale, ppp, transport|
                installed_verify_presentation(inventory, locale, scale, ppp, transport);
            let prior = live(first, "en", 1.0, 1.0, (1u8, 16u64));
            assert!(prior.is_some());
            for changed in [
                live(pending, "en", 1.0, 1.0, (1, 16)),
                live(new, "en", 1.0, 1.0, (1, 16)),
                live(first.with("other-app-or-visit"), "en", 1.0, 1.0, (1, 16)),
                live(first, "zh-CN", 1.0, 1.0, (1, 16)),
                live(first, "en", 1.42, 1.0, (1, 16)),
                live(first, "en", 1.0, 1.5, (1, 16)),
                live(first, "en", 1.0, 1.0, (2, 16)), // same login, different link
                live(first, "en", 1.0, 1.0, (1, 17)), // reconnect, same final link
            ] {
                assert!(changed.is_some());
                assert_ne!(prior, changed);
            }
            assert!(live(first, "en", f32::NAN, 1.0, (1, 16)).is_none());
            assert!(live(first, "en", 1.0, 0.0, (1, 16)).is_none());
            let move_id=Id::new("w37-move");
            let verify_id=Id::new("w37-verify");
            let manage_id=Id::new("w37-manage");
            let scan = Id::new("w48-rescan");
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,true,true,true,Some(scan)),move_id);
            assert_eq!(installed_return_target(Some(manage_id),move_id,verify_id,manage_id,true,true,true,Some(scan)),manage_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,true,false,None),verify_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,false,true,None),manage_id);
            assert_eq!(installed_return_target(Some(manage_id),move_id,verify_id,manage_id,true,false,false,None),move_id);
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,false,false,None),GamePropertiesTab::InstalledFiles.id());
            assert_eq!(installed_return_target(Some(move_id),move_id,verify_id,manage_id,false,true,true,Some(scan)),scan);
            let source = Id::new((88u32, "matched-copy"));
            let shown = installed_move_input(source, true, "en", "english");
            assert_ne!(shown, installed_move_input(source, false, "en", "english"));
            assert_ne!(shown, installed_move_input(source, true, "zh-CN", "english"));
            assert_ne!(shown, installed_move_input(source, true, "en", "french"));
            assert_ne!(shown, installed_move_input(source.with("replacement"), true, "en", "english"));
            let (old_action, old_picker) = installed_copy_input_keys(source,
                (10u64, InstalledScanState::Idle, true), "en", "english");
            let (new_action, new_picker) = installed_copy_input_keys(source,
                (11u64, InstalledScanState::Idle, true), "en", "english");
            assert_ne!(old_action, new_action);
            assert_eq!(old_action, source.with((10u64, InstalledScanState::Idle, true)));
            let (requested_action, requested_picker) = installed_copy_input_keys(source,
                (10u64, InstalledScanState::Requested, true), "en", "english");
            let (unpaired_action, unpaired_picker) = installed_copy_input_keys(source,
                (10u64, InstalledScanState::Idle, false), "en", "english");
            assert_ne!(old_action, requested_action);
            assert_ne!(old_action, unpaired_action);
            assert_eq!(old_picker, requested_picker);
            assert_eq!(old_picker, unpaired_picker);
            assert_eq!(old_picker, new_picker);
            assert_eq!(old_picker, shown);
            let (different_action, different_picker) = installed_copy_input_keys(
                source.with("replacement"), (11u64, InstalledScanState::Idle, true), "en", "english");
            assert_ne!(new_action, different_action);
            assert_ne!(new_picker, different_picker);
            // Exact destination order and membership are the painted target;
            // a Manage panel has no destination list to invalidate.
            let p = std::path::PathBuf::from;
            let a = p("/fixture/very-long-removable-library-name");
            let b = p("/fixture/second-library");
            let first = vec![a.clone(), b.clone()];
            assert!(!installed_move_list_changed(Some(&first), &first));
            assert!(installed_move_list_changed(Some(&first), &[b.clone(), a.clone()]));
            assert!(installed_move_list_changed(Some(&first), &[a.clone()]));
            assert!(installed_move_list_changed(Some(&first), &[a.clone(), b.clone(), p("/fixture/new")]));
            assert!(!installed_move_list_changed(None, &[b]));
            assert!(installed_panel_available(true, true, false));
            assert!(!installed_panel_available(true, true, true));
            assert!(!installed_panel_available(false, true, false));
            assert!(!installed_panel_available(true, false, false));
            let before = [(move_id, false), (verify_id, true), (manage_id, true), (scan, true)];
            let after = [(move_id, true), (verify_id, true), (manage_id, true), (scan, false)];
            assert!(!installed_root_retired(scan, before));
            assert!(installed_root_retired(scan, after));
            assert!(!installed_root_retired(move_id, after));
            assert!(!installed_root_retired(Id::new("unrelated"), after));
            for scale in [1.0, 1.25, 1.5] {
                let viewport = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 160.0) * scale);
                let target = |y: f32, h: f32| Rect::from_min_size(pos2(8.0, y * scale), vec2(240.0, h) * scale);
                assert!(installed_action_needs_reveal(target(-16.0, 48.0), viewport));
                assert!(installed_action_needs_reveal(target(172.0, 48.0), viewport));
                assert!(!installed_action_needs_reveal(target(24.0, 48.0), viewport));
                assert!(!installed_action_needs_reveal(target(-16.0, 168.0), viewport));
                assert!(installed_action_visible(target(24.0, 48.0), viewport));
                assert!(!installed_action_visible(target(172.0, 48.0), viewport));
                let painted = target(24.0, 48.0);
                let child_clip = Rect::from_min_max(viewport.min, pos2(viewport.right(), painted.center().y));
                assert!(!installed_action_visible(painted, viewport.intersect(child_clip)));
                assert!(!installed_action_visible(Rect::from_center_size(painted.center(), vec2(8.0, 8.0)), viewport));
            }
            assert_eq!(installed_return_target(Some(scan),move_id,verify_id,manage_id,true,true,true,None),move_id);
            assert_eq!(installed_return_target(Some(scan),move_id,verify_id,manage_id,true,true,true,Some(scan)),scan);
            assert_eq!(installed_return_target(None,move_id,verify_id,manage_id,false,false,false,Some(scan)),scan);
            use InstalledDiskState::*;
            assert_eq!(installed_disk_state(true, true, false, Ready), Ready);
            assert_eq!(installed_disk_state(false, true, false, Ready), Missing);
            assert_eq!(installed_disk_state(true, true, false, ReadOnly), ReadOnly);
            assert_eq!(installed_disk_state(true, true, true, Ready), Incomplete);
            assert_eq!(installed_disk_state(true, false, false, Ready), Unknown);
            assert_eq!(installed_disk_state(true, true, false, Unknown), Unknown);
            assert_eq!(installed_known_bytes(Ready,1024),Some(1024));
            assert_eq!(installed_known_bytes(Ready,0),None);
            assert_eq!(installed_known_bytes(Missing,1024),None);
            assert_eq!(installed_known_bytes(Incomplete,1024),None);
            assert!(!absence_confirmed(false, false, false));
            assert!(!absence_confirmed(true, true, false));
            assert!(!absence_confirmed(true, false, true));
            assert!(absence_confirmed(true, false, false));
            static DISK_ROW_VOLUMES: std::sync::Once = std::sync::Once::new();
            DISK_ROW_VOLUMES.call_once(w52_disk_row_volume_regression);
            assert!(paired_inventory(None,4));
            assert!(paired_inventory(Some((4,true,true)),4));
            assert!(!paired_inventory(Some((4,false,true)),4));
            assert!(!paired_inventory(Some((4,true,false)),4));
            assert!(paired_inventory(Some((4,false,false)),5));
            // Same original regression, now exercised by the actual receipt
            // tracker instead of a general publication-revision surrogate.
            crate::app::test_installed_scan_tracker_contract();
            // Use actual measured galleys, not guessed character counts.
            static REVIEW_FIXTURES: std::sync::Once = std::sync::Once::new();
            REVIEW_FIXTURES.call_once(|| {
                let p = ui.painter();
                let warning = "Confirmer le nettoyage · Keine gespeicherten Spiele entfernen · ".repeat(8);
                let long = "Confirmer le nettoyage des fichiers de compatibilité";
                for scale in [1.0, 1.42, 1.5] {
                    // Real text and button galley measurements at both
                    // inline and stacked widths (including long volume path).
                    for band_width in [180.0 * scale, 800.0 * scale] {
                        let button_font = w::font(SpTypography::FIELD_LABEL * scale);
                        let manage_label = t!("Manage");
                        let (button_w, inline) = installed_manage_option_width(band_width,
                            paint::text_width(p, manage_label, button_font.clone()), scale,
                            paint::MIN_HIT_TARGET_PX);
                        let mut job = egui::text::LayoutJob::simple(manage_label.to_owned(), button_font,
                            Color32::PLACEHOLDER, (button_w - 16.0 * scale).max(1.0));
                        job.wrap.break_anywhere = true;
                        let button_h = (p.layout_job(job).size().y + 12.0 * scale)
                            .max(40.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                        let size_width = if inline { band_width - button_w - 12.0 * scale }
                            else { band_width };
                        let value = format!("48.2 GiB on {}", "very-long-volume-path-without-spaces".repeat(12));
                        let size_font = w::font_medium(SpTypography::ACTIVITY_META * scale);
                        let mut value_job = egui::text::LayoutJob::simple(value, size_font,
                            Color32::PLACEHOLDER, size_width.max(1.0));
                        value_job.wrap.break_anywhere = true;
                        let value_galley = p.layout_job(value_job);
                        assert!(value_galley.rows.len() > 1 && !value_galley.elided);
                        // Same full content for Location and legacy path/capacity
                        // fields, even a single unbroken synthetic folder.
                        let location = format!("/fixture/{}", "long-volume-name-no-spaces".repeat(24));
                        let [heading, detail] = installed_info_galleys(p, "Location", &location, size_width, scale);
                        assert!(!heading.elided && !detail.elided && detail.rows.len() > 1);
                        assert_eq!(detail.text(), location.as_str());
                        assert!(detail.size().x <= size_width + 1.0);
                        assert!(!installed_info_inline(size_width, 48.0 * scale, scale,
                            heading.size(), vec2(size_width * 2.0, detail.size().y)));
                        let label_galley = p.layout(format!("{}: ", t!("Size of installation")),
                            w::font(SpTypography::ACTIVITY_META * scale), Color32::PLACEHOLDER, size_width.max(1.0));
                        let top = 30.0;
                        let text_bottom = top + label_galley.size().y + 2.0 * scale + value_galley.size().y;
                        let (manage_top, next) = installed_size_band_layout(top, text_bottom,
                            Some((button_h, inline)), scale);
                        let manage_top = manage_top.unwrap();
                        let button = Rect::from_min_size(pos2(band_width - button_w, manage_top),
                            vec2(button_w, button_h));
                        assert!(button.right() <= band_width + 0.01);
                        if inline {
                            assert_eq!(manage_top, top);
                            assert!(button.left() >= size_width + 12.0 * scale - 0.01);
                        } else {
                            assert!(button.top() >= text_bottom + 8.0 * scale - 0.01);
                        }
                        let move_top = next;
                        let verify_top = move_top + 64.0 * scale + 6.0 * scale;
                        assert!(move_top >= text_bottom.max(button.bottom()) + 18.0 * scale - 0.02);
                        assert!(verify_top > move_top + 64.0 * scale);
                    }
                    let (inline, next) = installed_size_band_layout(0.0, 24.0 * scale,
                        Some((40.0 * scale, true)), scale);
                    assert_eq!(inline, Some(0.0));
                    assert!((next - 58.0 * scale).abs() < 0.01);
                    let (without_manage, next) = installed_size_band_layout(0.0, 24.0 * scale, None, scale);
                    assert!(without_manage.is_none());
                    assert!((next - 42.0 * scale).abs() < 0.01);
                    let width = 160.0 * scale;
                    let status = format!("/fixture/{} · 120.4 MiB / 210.9 MiB",
                        "оченьдлинноеназвание".repeat(8));
                    let wrapped = installed_verify_status_galley(p, &status, width, scale);
                    assert!(!wrapped.elided && wrapped.rows.len() > 2);
                    assert!(wrapped.size().x <= width + 1.0);
                    let (inset, g) = installed_warning_text(p, &warning, width, scale);
                    assert!(g.rows.len() > 3);
                    assert!(!g.elided);
                    assert!(g.size().x <= (width - inset - 12.0 * scale).max(1.0) + 1.0);
                    let (a, b, _, text) = installed_review_controls(p, 20.0, 30.0, width, scale, "Annuler", long);
                    assert!(b.top() > a.bottom());
                    assert!(a.right() <= 20.0 + width + 0.01 && b.right() <= 20.0 + width + 0.01);
                    let g = text.expect("long translated action must wrap in narrow pane");
                    assert!(!g.elided);
                    assert!(b.height() >= g.size().y + 16.0 * scale - 0.01);
                    let (a, b, ca, cb) = installed_review_controls(p, 0.0, 0.0, 800.0 * scale, scale, "Cancel", "Confirm");
                    assert_eq!(a.top(), b.top());
                    assert!(a.right() < b.left() && ca.is_none() && cb.is_none());
                }
            });
        }
        let clip = clip.intersect(ui.clip_rect()).intersect(ui.ctx().content_rect());
        let back_key = installed_back_key(ui.ctx());
        let panel_key = Id::unique(("bp-installed-files-panel",ui.ctx().viewport_id()));
        // Keep input geometry/visit scoped, while the actual inventory
        // request survives a return into the same authenticated session.
        // The browse worker still retains its own existing visit contract.
        let browse_key = Id::unique("bp-installed-browse-worker");
        let scan_scope = Id::new((f.app.state.steam_id,f.app.state.launch_epoch,id,
            bp.page_focus_epoch,bp.page_since.to_bits()));
        let scan_revision = f.app.local_rev;
        let scan_state = f.app.installed_scan_state(f.now);
        let scan_pending = scan_state == InstalledScanState::Requested;
        let scan_blocked = scan_state != InstalledScanState::Idle;
        if scan_pending { ui.ctx().request_repaint_after(std::time::Duration::from_millis(250)); }
        let scan_reason = if scan_pending { t!("Scan requested") } else { t!("Not confirmed") };
        let scan_caption = if scan_pending { t!("Scan requested") } else { t!("Rescan") };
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
            let scoped_other_copy = if scoped_blocking && !running && f.app.state.launching != Some(id) {
                installed.as_ref().zip(scoped.as_ref()).and_then(|(g, row)|
                    manage::install::properties_integrity_other_copy_activity(bp, f, g, row))
            } else { None };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let scoped_review = (transfer_state == manage::PropertiesTransferState::Idle)
                .then(|| installed.as_ref().and_then(|g|
                    manage::install::properties_integrity_review(&f.app.state, g, scoped.as_ref())))
                .flatten();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            manage::install::retire_properties_integrity_repair(bp, ui.ctx(), qa_legacy, scoped_review.as_ref());
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let paint_scoped_readout = |ui: &Ui, y: &mut f32| {
                // Exactly the same request/receipt projection as the Downloads
                // page, including rejected, unknown-total, cancel and terminal.
                // An old Library report is never consulted on this route.
                if let Some(row) = scoped.as_ref().filter(|row| row.has_job
                    && (scoped_blocking || transfer_state == manage::PropertiesTransferState::Idle)) {
                    let (status, fraction) = installed_scoped_verify_readout(
                        row.activity, &row.status, row.fraction, i18n::language());
                    let p = ui.painter().with_clip_rect(clip);
                    let galley = installed_verify_status_galley(&p, status, width, s);
                    *y = paint::line_galley(&p, pos2(left, *y + 4.0*s), Align2::LEFT_TOP,
                        status, galley, SpPalette::HIGH_EMPHASIS).bottom() + 8.0*s;
                    if let Some(fraction) = fraction {
                        let track = Rect::from_min_size(pos2(left, *y), vec2(width, 6.0*s));
                        p.rect_filled(track, paint::radius(2.0*s), SpPalette::GREYNEUTRAL_6);
                        let fill = Rect::from_min_size(track.min, vec2(track.width()*fraction.clamp(0.0,1.0), track.height()));
                        if fill.is_positive() { p.rect_filled(fill, paint::radius(2.0*s), SpPalette::PLAY_GREEN); }
                        *y = track.bottom()+12.0*s;
                    }
                }
                // Other-copy contention appears solely as the disabled action's
                // grey reason, never as a selected-copy readout or progress bar.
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
                observe_browse(ui.ctx(), browse_key, None, f.now);
                f.view = orig_view;
                f.pad = orig_pad;
                f.s = orig_s;
                return (y - top).max(orig_view.height());
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if !scoped_blocking && active_language_hold.is_none()
                && manage::retry_show(
                bp,
                ui,
                f,
                id,
                scoped_review.is_some() || (transfer_state == manage::PropertiesTransferState::Idle
                    && qa_legacy && snap.qa_verify_seq.is_some()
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
                observe_browse(ui.ctx(), browse_key, None, f.now);
                f.view = orig_view;
                f.pad = orig_pad;
                f.s = orig_s;
                return (y - top).max(orig_view.height());
            }

        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let copy_live = installed_progress_copy_live(id, installed.as_ref(),
                &f.app.local.libraries, &f.app.local.games);
            if let Some((text, fraction)) = installed_parent_transfer_readout(
                &f.app.state, id, installed.as_ref(), transfer_state, copy_live)
            {
                paint_property_transfer_readout(ui, clip, left, &mut y, width, s, &text, fraction);
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[repr(u8)]
        enum BrowseOutcome {
            Pending, HandedOff, Missing, PermissionDenied, NoHandler, Rejected, Retired,
        }
        impl BrowseOutcome {
            fn read(value: u8) -> Self {
                match value {
                    v if v == Self::Pending as u8 => Self::Pending,
                    v if v == Self::HandedOff as u8 => Self::HandedOff,
                    v if v == Self::Missing as u8 => Self::Missing,
                    v if v == Self::PermissionDenied as u8 => Self::PermissionDenied,
                    v if v == Self::NoHandler as u8 => Self::NoHandler,
                    v if v == Self::Rejected as u8 => Self::Rejected,
                    _ => Self::Retired,
                }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        enum BrowseReadout {
            Idle, Pending, Unconfirmed, Finished(BrowseOutcome),
        }
        impl BrowseReadout {
            fn busy(self) -> bool { matches!(self, Self::Pending | Self::Unconfirmed) }
            fn failed(self) -> bool {
                matches!(self, Self::Finished(BrowseOutcome::Missing | BrowseOutcome::PermissionDenied
                    | BrowseOutcome::NoHandler | BrowseOutcome::Rejected))
            }
            fn message(self) -> Option<&'static str> {
                match self {
                    Self::Idle | Self::Finished(BrowseOutcome::Retired) => None,
                    Self::Pending | Self::Finished(BrowseOutcome::Pending) => Some(t!("Request pending")),
                    Self::Unconfirmed => Some(t!("Not confirmed")),
                    // A zero-status system launcher is a completed handoff,
                    // not proof that a file-manager window appeared.
                    Self::Finished(BrowseOutcome::HandedOff) => Some(t!("Request sent.")),
                    Self::Finished(BrowseOutcome::Missing) => Some(t!("Drive unavailable")),
                    Self::Finished(BrowseOutcome::PermissionDenied) => Some(t!("Permission denied")),
                    Self::Finished(BrowseOutcome::NoHandler) => Some(t!("Unavailable")),
                    Self::Finished(BrowseOutcome::Rejected) => Some(t!("The system could not complete the request.")),
                }
            }
        }

        #[derive(Clone)]
        struct BrowseJob {
            scope: BrowseScope,
            result: std::sync::Arc<std::sync::atomic::AtomicU8>,
            last_seen: std::sync::Arc<std::sync::atomic::AtomicU64>,
            requested_at: f64,
        }
        impl BrowseJob {
            const RETIRED_FRAME: u64 = u64::MAX;
            fn new(scope: BrowseScope, frame: u64, now: f64) -> Self {
                Self { scope,
                    result: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(BrowseOutcome::Pending as u8)),
                    last_seen: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(frame)),
                    requested_at: now }
            }
            fn current(&self, frame: u64) -> bool {
                let previous = self.last_seen.load(std::sync::atomic::Ordering::Acquire);
                previous != Self::RETIRED_FRAME && (previous..=previous.saturating_add(1)).contains(&frame)
            }
            fn finish(&self, state: BrowseOutcome) {
                self.result.store(state as u8, std::sync::atomic::Ordering::Release);
            }
            fn outcome(&self) -> BrowseOutcome {
                BrowseOutcome::read(self.result.load(std::sync::atomic::Ordering::Acquire))
            }
            // Observe only the exact active Manage copy/visit. Retiring this
            // view does NOT free an unfinished worker slot or reissue its call.
            fn observe(&self, scope: Option<&BrowseScope>, frame: u64, now: f64) -> (BrowseReadout, bool) {
                let same = scope == Some(&self.scope) && self.current(frame);
                self.last_seen.store(if same { frame } else { Self::RETIRED_FRAME }, std::sync::atomic::Ordering::Release);
                let outcome = self.outcome();
                if outcome == BrowseOutcome::Pending {
                    let elapsed = now - self.requested_at;
                    let readout = if elapsed.is_finite() && (0.0..15.0).contains(&elapsed) {
                        BrowseReadout::Pending
                    } else { BrowseReadout::Unconfirmed };
                    // A still-running old handoff can only occupy the one lane.
                    return (readout, true);
                }
                if same && outcome != BrowseOutcome::Retired {
                    (BrowseReadout::Finished(outcome), true)
                } else { (BrowseReadout::Idle, false) }
            }
        }
        fn observe_browse(ctx: &egui::Context, key: Id, scope: Option<&BrowseScope>, now: f64) -> BrowseReadout {
            let Some(job) = ctx.data(|d| d.get_temp::<BrowseJob>(key)) else { return BrowseReadout::Idle; };
            let frame = ctx.cumulative_frame_nr();
            // Neither a discarded pass nor an auxiliary viewport may spend or
            // retire the actual root visit's lifecycle.
            if ctx.viewport_id() != egui::ViewportId::ROOT || ctx.will_discard() || ctx.current_pass_index() != 0 {
                return if job.outcome() == BrowseOutcome::Pending { BrowseReadout::Pending } else { BrowseReadout::Idle };
            }
            let (readout, keep) = job.observe(scope, frame, now);
            if !keep { ctx.data_mut(|d| d.remove::<BrowseJob>(key)); }
            if readout.busy() { ctx.request_repaint_after(std::time::Duration::from_millis(250)); }
            readout
        }

        fn run_browse_handoff(
            folder: &std::path::Path,
            validate: impl FnOnce() -> Result<(), BrowseOutcome>,
            still_current: impl FnOnce() -> bool,
            opener: impl FnOnce(&std::path::Path) -> std::io::Result<()>,
        ) -> BrowseOutcome {
            if let Err(reason) = validate() { return reason; }
            if !still_current() { return BrowseOutcome::Retired; }
            match opener(folder) {
                Ok(()) => BrowseOutcome::HandedOff,
                Err(e) => match e.kind() {
                    std::io::ErrorKind::NotFound => BrowseOutcome::NoHandler,
                    std::io::ErrorKind::PermissionDenied => BrowseOutcome::PermissionDenied,
                    _ => BrowseOutcome::Rejected,
                },
            }
        }

        fn validate_browse_copy(copy: &InstalledCopy) -> Result<(), BrowseOutcome> {
            // No parent/default/fallback and no shell interpretation of this
            // path. Native Odin repeats its existing read-only mount and
            // exact installed-directory/no-symlink check off the UI thread.
            if !installed_copy_folder_valid(copy) {
                return Err(BrowseOutcome::Missing);
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                let Some(volume) = copy.volume.as_ref() else { return Err(BrowseOutcome::Missing); };
                if volume.check_launch(&copy.folder).is_err() { return Err(BrowseOutcome::Missing); }
            }
            match std::fs::metadata(&copy.folder) {
                Ok(meta) if meta.is_dir() => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(BrowseOutcome::PermissionDenied),
                _ => Err(BrowseOutcome::Missing),
            }
        }

        fn browse_admissible(prior: Option<&BrowseJob>, qa: bool) -> bool {
            !qa && prior.is_none_or(|job| job.outcome() != BrowseOutcome::Pending)
        }

        fn start_browse(ctx: &egui::Context, key: Id, scope: BrowseScope, now: f64, qa: bool) -> bool {
            if cfg!(test) || !now.is_finite() || ctx.viewport_id()!=egui::ViewportId::ROOT
                || ctx.current_pass_index()!=0 || ctx.will_discard() { return false; }
            let frame = ctx.cumulative_frame_nr();
            let prior = ctx.data(|d| d.get_temp::<BrowseJob>(key));
            if !browse_admissible(prior.as_ref(), qa) { return false; }
            let job = BrowseJob::new(scope, frame, now);
            ctx.data_mut(|d| d.insert_temp(key, job.clone()));
            let worker = job.clone();
            let wake = ctx.clone();
            // open::that waits on the actual platform launcher status. It
            // never runs on the paint pass. Some system launchers own a
            // foreground window; allow only ONE in-flight worker, even when
            // its UI readout times out. Do not kill an external application,
            // declare success, or start a second one on an unobserved exit.
            if std::thread::Builder::new().name("installed-browse".into()).spawn(move || {
                let result = run_browse_handoff(&worker.scope.copy.folder,
                    || validate_browse_copy(&worker.scope.copy),
                    || worker.current(wake.cumulative_frame_nr()),
                    |path| open::that(path));
                worker.finish(result);
                wake.request_repaint();
            }).is_err() {
                job.finish(BrowseOutcome::Rejected);
            }
            ctx.request_repaint();
            true
        }

        #[cfg(test)]
        #[test]
        fn w52_installed_browse_actual_result_and_no_fallback() {
            use std::io::{Error, ErrorKind};
            let folder = std::path::Path::new("synthetic-selected-copy");
            for (error, expected) in [
                (None, BrowseOutcome::HandedOff),
                (Some(ErrorKind::NotFound), BrowseOutcome::NoHandler),
                (Some(ErrorKind::PermissionDenied), BrowseOutcome::PermissionDenied),
                (Some(ErrorKind::Other), BrowseOutcome::Rejected), // launcher nonzero
            ] {
                let calls = std::cell::Cell::new(0);
                let result = run_browse_handoff(folder, || Ok(()), || true, |path| {
                    assert_eq!(path, folder);
                    calls.set(calls.get()+1);
                    error.map_or(Ok(()), |kind| Err(Error::from(kind)))
                });
                assert_eq!(result, expected);
                assert_eq!(calls.get(), 1);
            }
            for (validation, current, expected) in [
                (Err(BrowseOutcome::Missing), true, BrowseOutcome::Missing),
                (Ok(()), false, BrowseOutcome::Retired),
            ] {
                assert_eq!(run_browse_handoff(folder, || validation, || current,
                    |_| panic!("stale/missing copy must never open a directory")), expected);
            }
        }

        #[cfg(test)]
        #[test]
        fn w52_installed_browse_busy_retry_and_retired_receipt() {
            let scope = BrowseScope { copy: InstalledCopy {
                account: 77, login_epoch: 3, app: 4, visit: (5, 6),
                library: "fixture-library".into(), folder: "fixture-library/steamapps/common/game".into(),
                bytes: 256, updated: None, state: model::InstallState::Installed,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None,
            }, inventory_revision: 7 };
            let job = BrowseJob::new(scope.clone(), 1, 1.0);
            assert!(browse_admissible(None, false));
            assert!(!browse_admissible(None, true));
            assert!(!browse_admissible(Some(&job), false));
            assert_eq!(job.observe(Some(&scope), 2, 2.0), (BrowseReadout::Pending, true));
            assert_eq!(job.observe(Some(&scope), 3, 16.0), (BrowseReadout::Unconfirmed, true));
            assert!(BrowseReadout::Unconfirmed.busy());
            assert!(!browse_admissible(Some(&job), false), "unconfirmed timeout does not release a worker");
            job.finish(BrowseOutcome::Rejected);
            let (failed, keep) = job.observe(Some(&scope), 4, 17.0);
            assert_eq!(failed, BrowseReadout::Finished(BrowseOutcome::Rejected));
            assert!(keep && failed.failed() && !failed.busy(), "the same visible row can explicitly retry");
            assert!(browse_admissible(Some(&job), false));
            assert!(!browse_admissible(Some(&job), true));
            let retry = BrowseJob::new(scope.clone(), 4, 17.0);
            assert_eq!(retry.outcome(), BrowseOutcome::Pending);
            assert_eq!(job.outcome(), BrowseOutcome::Rejected);
            let mut changed = scope.clone();
            changed.copy.folder.push("replacement");
            assert_eq!(retry.observe(Some(&changed), 5, 18.0), (BrowseReadout::Pending, true));
            assert!(!retry.current(5));
            assert!(!browse_admissible(Some(&retry), false), "retired but still in-flight");
            retry.finish(BrowseOutcome::HandedOff);
            assert_eq!(retry.observe(Some(&changed), 6, 19.0), (BrowseReadout::Idle, false));
            assert_eq!(retry.observe(Some(&scope), 7, 20.0), (BrowseReadout::Idle, false), "old return cannot revive");
            let left = BrowseJob::new(scope.clone(), 10, 21.0);
            left.finish(BrowseOutcome::Rejected);
            assert_eq!(left.observe(Some(&scope), 12, 23.0), (BrowseReadout::Idle, false), "unpainted visit gap");
            let mut account = scope.clone(); account.copy.account += 1;
            let mut login = scope.clone(); login.copy.login_epoch += 1;
            let mut app = scope.clone(); app.copy.app += 1;
            let mut visit = scope.clone(); visit.copy.visit.0 += 1;
            for changed in [account, login, app, visit] {
                let old = BrowseJob::new(scope.clone(), 20, 24.0);
                old.finish(BrowseOutcome::Rejected);
                assert_eq!(old.observe(Some(&changed), 21, 25.0), (BrowseReadout::Idle, false));
            }
            let other_inventory = BrowseScope { inventory_revision: 8, ..scope.clone() };
            let old = BrowseJob::new(scope.clone(), 30, 26.0);
            old.finish(BrowseOutcome::Rejected);
            assert_eq!(old.observe(Some(&other_inventory), 31, 27.0), (BrowseReadout::Idle, false));
            let ctx = egui::Context::default();
            assert!(!start_browse(&ctx, Id::new("fake-browse"), scope, 1.0, true));
            assert!(ctx.data(|d| d.get_temp::<BrowseJob>(Id::new("fake-browse"))).is_none());
        }

        #[cfg(test)]
        #[test]
        fn m34e_installed_scoped_block_reason_has_no_progress_and_wraps() {
            let reason = t!("Another installation copy is waiting for verification acceptance.", @lang i18n::Lang::English);
            let blocked = installed_work_state(false, None, None, false, false, Some(reason), None, None, false, false);
            assert!(blocked.active() && blocked.conflicting());
            assert_eq!(blocked.reason(true), Some(reason));
            assert_eq!(blocked.reason(false), Some(reason));
            assert!(blocked.progress_readout(true).is_none(), "another copy owns all progress");
            assert_ne!(blocked.reason(true), Some(t!("Verifying files…")));
            for scale in [1.42_f32, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
                let mut seen = Vec::new();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    for label in [reason, "另一份安装副本正在等待验证请求被受理。",
                        "Otra copia de la instalación está esperando que se acepte la solicitud de verificación."] {
                        let lane = 140.0*scale;
                        let g = installed_action_text_galley(ui.painter(), label, w::font(SpTypography::FIELD_DESC*scale), lane);
                        seen.push((g.text() == label, !g.elided, g.size().x <= lane+1.0, g.rows.len()>1));
                    }
                });
                textures.finish(&mut out);
                assert_eq!(seen, vec![(true, true, true, true); 3]);
            }
        }

        #[cfg(test)]
        #[test]
        fn w52_installed_local_state_fallbacks_and_duplicate_action_guard() {
            let move_half = client::state::TransferProgress { done_bytes: 512, total_bytes: 1024 };
            let move_unknown = client::state::TransferProgress { done_bytes: 0, total_bytes: 0 };
            let restore = client::state::RestoreProgress {
                app_id: 42, name: "Synthetic".into(), done_bytes: 250, total_bytes: 1000,
            };
            let mut dl = model::DownloadStatus::default();
            dl.phase = model::DownloadPhase::Downloading;
            dl.downloaded = 300;
            dl.download_total = 1000;
            let mut verifying = model::DownloadStatus::default();
            verifying.phase = model::DownloadPhase::Verifying;
            verifying.disk_done = 400;
            verifying.disk_total = 800;

            let uninst = installed_work_state(true, Some(&move_half), Some(&dl), true, true, Some(t!("Verifying files…")), None, None, true, true);
            assert_eq!(uninst, InstalledWorkState::Uninstalling);
            assert!(uninst.active() && uninst.conflicting());
            assert_eq!(uninst.reason(true), Some(t!("Uninstalling…")));

            let moving = installed_work_state(false, Some(&move_half), Some(&dl), false, false, None, None, None, false, true);
            assert_eq!(moving, InstalledWorkState::Moving(Some((512, 1024))));
            assert!(moving.conflicting());
            assert_eq!(moving.reason(true), Some(t!("Moving game…")));
            let (msg, frac) = moving.progress_readout(true).unwrap();
            assert!(msg.contains(t!("Moving game…")) && msg.contains("50%"));
            assert!((frac.unwrap() - 0.5).abs() < 0.01);

            let moving_unknown = installed_work_state(false, Some(&move_unknown), None, false, false, None, None, None, false, false);
            assert_eq!(moving_unknown, InstalledWorkState::Moving(None));
            let (msg, frac) = moving_unknown.progress_readout(true).unwrap();
            assert_eq!(msg, t!("Moving game…"));
            assert!(frac.is_none());

            let updating = installed_work_state(false, None, Some(&dl), false, false, None, None, None, false, false);
            assert_eq!(updating, InstalledWorkState::Updating(Some((300, 1000))));
            assert_eq!(updating.reason(true), Some(t!("Downloading")));
            assert_eq!(updating.reason(false), Some(t!("Offline")));
            let (offline_msg, offline_frac) = updating.progress_readout(false).unwrap();
            assert!(offline_msg.contains(t!("Offline")) && offline_frac.is_some());

            let queued = installed_work_state(false, None, None, true, false, None, None, None, false, false);
            assert_eq!(queued, InstalledWorkState::Updating(None));
            assert_eq!(queued.reason(false), Some(t!("Offline")));

            let verify = installed_work_state(false, None, Some(&verifying), false, false, None, None, None, false, false);
            assert_eq!(verify, InstalledWorkState::Verifying(Some((400, 800))));
            assert_eq!(verify.reason(false), Some(t!("Verifying files…")));
            assert!((verify.progress_readout(false).unwrap().1.unwrap() - 0.5).abs() < 0.01);

            let restoring = installed_work_state(false, None, None, false, false, None, None, Some(&restore), false, false);
            assert_eq!(restoring, InstalledWorkState::Restoring(Some((250, 1000))));
            assert!(restoring.conflicting());

            let launching = installed_work_state(false, None, None, false, false, None, None, None, true, false);
            assert_eq!(launching, InstalledWorkState::Launching);
            assert!(launching.active() && !launching.conflicting());

            let idle = installed_work_state(false, None, None, false, false, None, None, None, false, false);
            assert_eq!(idle, InstalledWorkState::Idle);
            assert!(!idle.active() && idle.reason(true).is_none() && idle.progress_readout(true).is_none());

            // Multi-frame & scaling duplicate-action guard on review button:
            // first visible frame arms neutral state, fresh press activates once,
            // held/same-frame or scope-changed press cannot re-trigger.
            for scale in [1.0_f32, 1.42, 1.5] {
                let ctx = egui::Context::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 540.0) * scale);
                let rect = Rect::from_min_size(pos2(40.0, 40.0) * scale, vec2(220.0, 48.0) * scale);
                let clipped = Rect::from_min_max(screen.min, pos2(screen.right(), rect.center().y));
                let row = Id::new(("w52-review-guard", scale.to_bits()));
                let scope_a = Id::new("plan-a");
                let scope_b = Id::new("plan-b");
                let mut focus = Focus::default();
                focus.current = Some(row);
                let mut tick = |press: bool, scope: Option<Id>, clip: Rect| {
                    let mut fired = false;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        focus.by_pointer = false;
                        focus.begin(ui, None, press);
                        fired = installed_review_button(ui, &mut focus, row, rect, clip,
                            icons::TRASH, "Confirm", SpButtonKind::Danger, None, scope, scale);
                        focus.end(&[row], row);
                    });
                    crate::test_textures::finish_frame(&ctx, &mut out);
                    fired
                };
                assert!(!tick(true, Some(scope_a), screen), "first-frame held press must not activate");
                assert!(!tick(false, Some(scope_a), screen), "neutral visible frame arms input");
                assert!(!tick(true, Some(scope_a), clipped), "clipped target must not activate");
                assert!(!tick(false, Some(scope_a), screen), "re-arm on full visibility");
                assert!(!tick(true, Some(scope_b), screen), "changed plan scope must not activate");
                assert!(!tick(false, Some(scope_b), screen), "arm new plan scope");
                assert!(tick(true, Some(scope_b), screen), "fresh visible press activates once");
                assert!(!tick(true, None, screen), "retired review scope must not re-fire");
            }
        }

        #[cfg(test)]
        fn w53_m43k_installed_panel_retires_changed_copy_and_keeps_unchanged_scope() {
            let copy = InstalledCopy {
                account: 7,
                login_epoch: 11,
                app: 42,
                visit: (3, 5),
                library: "/fixture/source".into(),
                folder: "/fixture/source/game".into(),
                bytes: 4096,
                updated: Some(9),
                state: model::InstallState::Installed,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None,
            };
            let libraries = ["/fixture/first".into(), "/fixture/second".into()];
            let same = |current: &InstalledCopy| {
                !installed_panel_scope_changed(&copy, current, false, Some(&libraries), &libraries)
            };
            assert!(same(&copy));
            for stale in [
                InstalledCopy { account: 8, ..copy.clone() },
                InstalledCopy { login_epoch: 12, ..copy.clone() },
                InstalledCopy { app: 43, ..copy.clone() },
                InstalledCopy { visit: (3, 6), ..copy.clone() },
                InstalledCopy { library: "/fixture/replacement".into(), ..copy.clone() },
                InstalledCopy { folder: "/fixture/source/replacement".into(), ..copy.clone() },
                InstalledCopy { bytes: 4097, ..copy.clone() },
                InstalledCopy { updated: Some(10), ..copy.clone() },
                InstalledCopy { state: model::InstallState::UpdateRequired, ..copy.clone() },
            ] {
                assert!(!same(&stale), "the old panel cannot follow a changed copy or owner");
            }
            let old = Id::unique("m43k-installed-fixture-copy");
            let (root, panel) = installed_copy_input_keys(old,
                (7_u64, InstalledScanState::Idle, true), "en", "english");
            let (new_root, same_panel) = installed_copy_input_keys(old,
                (8_u64, InstalledScanState::Idle, true), "en", "english");
            assert_ne!(root, new_root, "a new revision retires the root contact");
            assert_eq!(panel, same_panel, "a new revision alone keeps the exact picker");
            assert!(!installed_panel_scope_changed(
                &copy, &copy, panel != same_panel, Some(&libraries), &libraries,
            ));
            let (_, relaid_panel) = installed_copy_input_keys(old,
                (8_u64, InstalledScanState::Idle, true), "fr", "english");
            assert!(installed_panel_scope_changed(
                &copy, &copy, panel != relaid_panel, Some(&libraries), &libraries,
            ));
            assert!(installed_panel_scope_changed(
                &copy, &copy, false, Some(&libraries), &libraries[..1],
            ));
            let reversed = [libraries[1].clone(), libraries[0].clone()];
            assert!(installed_panel_scope_changed(
                &copy, &copy, false, Some(&libraries), &reversed,
            ));
            assert!(!installed_panel_scope_changed(&copy, &copy, false, None, &reversed),
                "an unchanged native panel uses its own live target-list validation");
        }

        #[cfg(test)]
        fn w53_m42l_installed_move_space_retains_only_the_current_inventory() {
            use std::path::{Path, PathBuf};
            let source = Path::new("/fixture/E/steam-lib");
            let dest = Path::new("/fixture/F/second-lib");
            let other = Path::new("/fixture/G/replacement");
            let report = local::storage_breakdown::MovePreflightReport {
                app_id: 17,
                source_library: source.into(),
                target_library: dest.into(),
                game_bytes: 2048,
                margin_bytes: 1024,
                required_bytes: 3072,
                available_bytes: 4096,
            };
            let rows = vec![dest.to_owned(), other.to_owned()];
            let copy = Id::new((17, source, "same verified copy"));
            let stamp = |rev, scan| {
                let (key, _) = installed_copy_input_keys(copy, (rev, scan, true), "en", "english");
                installed_move_input(key, true, "en", "english")
            };
            let shown = stamp(21_u64, InstalledScanState::Idle);
            assert!(installed_move_review_current(shown, shown, &report, 17, source, &rows));
            assert!(!installed_move_review_current(shown, shown, &report, 19, source, &rows));
            assert!(!installed_move_review_current(shown, shown, &report, 17, other, &rows));
            assert!(!installed_move_review_current(shown, shown, &report, 17, source, &[other.into()]));
            assert!(!installed_move_review_current(shown, shown, &report, 17, source,
                &[PathBuf::from(dest), PathBuf::from(dest)]));
            for current in [stamp(22, InstalledScanState::Idle),
                stamp(21, InstalledScanState::Requested), stamp(21, InstalledScanState::Unconfirmed)] {
                assert!(!installed_move_review_current(shown, current, &report, 17, source, &rows));
            }
            // A fresh review on the same paths after a new scan is allowed.
            let published = stamp(22, InstalledScanState::Idle);
            assert!(installed_move_review_current(published, published, &report, 17, source, &rows));

            let libraries = [source.to_owned(), dest.to_owned()];
            let same_drive = installed_source_caption(&libraries, source).unwrap();
            for (work, scan) in [
                (InstalledWorkState::Updating(Some((9, 10))), InstalledScanState::Idle),
                (InstalledWorkState::Moving(None), InstalledScanState::Idle),
                (InstalledWorkState::Idle, InstalledScanState::Requested),
                (InstalledWorkState::Idle, InstalledScanState::Unconfirmed),
            ] {
                let pending = installed_inventory_size(2048, work, scan);
                assert_eq!(pending, None);
                let expected = t!("{size} on {drive}", size = t!("Unknown"), drive = same_drive.clone());
                assert_eq!(installed_storage_caption(InstalledDiskState::Ready, pending, &libraries, source), expected);
            }
            // Non-file-changing verification does not obscure a known size.
            assert_eq!(installed_inventory_size(2048, InstalledWorkState::Verifying(None),
                InstalledScanState::Idle), Some(2048));
            assert_eq!(installed_known_bytes(InstalledDiskState::Ready, 0), None);
        }


        #[test]
        fn m49u_installed_review_does_not_follow_completed_move_to_reordered_library() {
            use std::path::PathBuf;

            let source = PathBuf::from("/run/media/fixture/EG8Y7/First");
            let dest = PathBuf::from("/run/media/fixture/EG8Y7/Second");
            let spare = PathBuf::from("/fixture/internal");
            let install = InstalledCopy {
                account: 7, login_epoch: 11, app: 42, visit: (3, 5),
                library: source.clone(), folder: source.join("steamapps/common/fixture"),
                bytes: 4096, updated: Some(9), state: model::InstallState::Installed,
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: None,
            };
            let old_report = local::storage_breakdown::MovePreflightReport {
                app_id: install.app, source_library: source.clone(), target_library: dest.clone(),
                game_bytes: 4096, margin_bytes: 1024, required_bytes: 5120, available_bytes: 8192,
            };
            let inventory = [source.clone(), dest.clone(), spare.clone()];
            let targets = [dest.clone(), spare.clone()];
            let keys = |copy: &InstalledCopy, rev, scan, paired| {
                let id = Id::new((copy.account, copy.login_epoch, copy.app, copy.visit,
                    &copy.library, &copy.folder, copy.bytes, copy.updated,
                    std::mem::discriminant(&copy.state)));
                installed_copy_input_keys(id, (rev, scan, paired), "en", "english")
            };
            let review = |key| installed_move_input(key, true, "en", "english");
            let ready = InstalledDiskState::Ready;
            let idle = InstalledScanState::Idle;
            let old_scope = (install.account, install.login_epoch, 10);
            let mut volumes = InstalledVolumePairs::new(old_scope);
            assert!(volumes.observe(old_scope, &source, &Some(1), true));
            assert!(volumes.observe(old_scope, &dest, &Some(2), true));
            let (old_input, old_picker) = keys(&install, 10_u64, idle, true);
            let shown = review(old_input);
            assert!(installed_move_review_current(shown, shown, &old_report, install.app, &source, &targets));

            // A fully sampled move has not yet published the new installation.
            assert_eq!(installed_inventory_size(4096, InstalledWorkState::Moving(Some((4096, 4096))), idle), None);
            let pending = InstalledScanState::Requested;
            let (scanning, same_picker) = keys(&install, 10_u64, pending, true);
            assert_eq!(same_picker, old_picker); // native picker owns its own live rows
            assert!(!installed_move_review_current(shown, review(scanning), &old_report, install.app, &source, &targets));
            let unknown = installed_inventory_size(4096, InstalledWorkState::Idle, pending);
            assert_eq!(unknown, None);
            assert_eq!(installed_storage_caption(ready, unknown, &inventory, &source),
                t!("{size} on {drive}", size = t!("Unknown"),
                    drive = installed_source_caption(&inventory, &source).unwrap()));

            // The destination vanishes / reappears before the inventory revision advances.
            assert!(!volumes.observe(old_scope, &dest, &None, true));
            assert!(!volumes.observe(old_scope, &dest, &Some(22), true));
            assert!(!installed_move_review_current(shown, shown, &old_report, install.app, &source, &[spare.clone()]));

            // The new scan attests B. The same names and app ID do not let the
            // old report become a B-to-C confirmation or retain A's space.
            let current = InstalledCopy {
                library: dest.clone(), folder: dest.join("steamapps/common/fixture"),
                updated: Some(12), ..install.clone()
            };
            let new_scope = (current.account, current.login_epoch, 11);
            assert!(volumes.observe(new_scope, &dest, &Some(22), true));
            let reordered = [dest.clone(), spare.clone(), source.clone()];
            let live_targets = [spare.clone(), source.clone()];
            let (new_input, new_picker) = keys(&current, 11_u64, idle, true);
            assert!(installed_panel_scope_changed(&install, &current, old_picker != new_picker,
                Some(&targets), &live_targets));
            let size = installed_inventory_size(current.bytes, InstalledWorkState::Idle, idle);
            assert_eq!(size, Some(current.bytes));
            let current_caption = installed_source_caption(&reordered, &dest).unwrap();
            assert_ne!(current_caption, installed_source_caption(&reordered, &source).unwrap());
            assert_eq!(installed_storage_caption(ready, size, &reordered, &dest),
                t!("{size} on {drive}", size = ui::bytes(current.bytes), drive = current_caption));
            let fresh = review(new_input);
            assert!(!installed_move_review_current(fresh, fresh, &old_report, current.app, &dest, &live_targets));
            let new_report = local::storage_breakdown::MovePreflightReport {
                source_library: dest.clone(), target_library: spare,
                available_bytes: 6144, ..old_report
            };
            assert!(installed_move_review_current(fresh, fresh, &new_report, current.app, &dest, &live_targets));
            assert!(!installed_move_review_current(fresh, review(keys(&current, 12_u64, idle, true).0),
                &new_report, current.app, &dest, &live_targets));
        }

        #[cfg(test)]
        #[test]
        fn m30n_installed_first_visit_rejects_replaced_volume_before_inventory_publication() {
            use std::path::PathBuf;
            const MIB: u64 = 1024 * 1024;
            let card_root = PathBuf::from("/run/media/fixture/EG8Y7/Library");
            let internal = PathBuf::from("/fixture/internal");
            let roots = vec![internal.clone(), card_root.clone()];

            // Synthetic volume tokens representing two distinct physical cards
            // mounted sequentially at the exact same path `card_root`.
            let vol_a = 101_u64;
            let vol_b = 202_u64;

            for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
                crate::builtin::with_language(lang, || {
                    for scale in [1.0_f32, 1.5_f32] {
                        let ctx = egui::Context::default();
                        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                        ctx.set_pixels_per_point(scale);
                        let mut textures = crate::test_textures::FrameTextures::default();

                        // Helper running BOTH the real coherent Properties disk
                        // projection and the shared Verify volume proof, plus
                        // painting the real size band & locked/enabled actions
                        // across normal and narrow widths.
                        let mut evaluate_and_paint = |paired: Result<u64, CoherentVolumeError>,
                                                      inventory_gen: u64,
                                                      live: Result<u64, CoherentVolumeError>,
                                                      published_gen: u64,
                                                      size_on_disk: u64,
                                                      incomplete: bool,
                                                      base_enabled: bool,
                                                      busy: bool,
                                                      first_visit_ledger: &mut InstalledVolumePairs<u64>,
                                                      scope: (model::SteamId, u64, u64)| {
                            let reconciled = local::reconcile_published_volume_with_generation(
                                paired,
                                inventory_gen,
                                live,
                                published_gen,
                                CoherentVolumeError::LibraryChanged,
                                CoherentVolumeError::Unknown,
                            );
                            let verify_vol = crate::builtin::downloads::Downloads::coherent_verify_volume(
                                paired,
                                inventory_gen,
                                live,
                                published_gen,
                                CoherentVolumeError::LibraryChanged,
                                CoherentVolumeError::Unknown,
                            );
                            let mut receipt_state = installed_receipt_disk_state(&reconciled);
                            let paired_ok = first_visit_ledger.observe(
                                scope,
                                &card_root,
                                &reconciled.as_ref().ok().copied(),
                                true,
                            );
                            if receipt_state == InstalledDiskState::Ready && !paired_ok {
                                receipt_state = InstalledDiskState::Unknown;
                            }
                            let disk_state = installed_disk_state(true, true, incomplete, receipt_state);
                            let copy_live = disk_state == InstalledDiskState::Ready;
                            let caption = installed_storage_caption(disk_state, Some(size_on_disk), &roots, &card_root);
                            let allow_panel = installed_panel_available(base_enabled, copy_live, busy);
                            let move_ready = base_enabled && copy_live && !busy;
                            let verify_ready = base_enabled && copy_live && !busy && verify_vol.is_some();
                            let manage_ready = allow_panel;
                            let browse_ready = allow_panel;
                            let show_rescan = !copy_live;

                            // Paint real Properties Installed Files size band and
                            // action cards at both normal and narrow widths,
                            // verifying disabled controls never fire on press.
                            let mut painted_texts = Vec::new();
                            let mut fired_any = false;
                            for width in [620.0_f32, 210.0_f32] {
                                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(width + 40.0, 520.0) * scale);
                                let clip = Rect::from_min_size(pos2(16.0, 16.0) * scale, vec2(width, 480.0) * scale);
                                let mut focus = Focus::default();
                                let move_id = Id::unique(("m30n-move", width.to_bits(), scale.to_bits()));
                                let verify_id = Id::unique(("m30n-verify", width.to_bits(), scale.to_bits()));
                                let manage_id = Id::unique(("m30n-manage", width.to_bits(), scale.to_bits()));
                                focus.current = Some(move_id);
                                let mut out = ctx.run_ui(
                                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                                    |ui| {
                                        focus.by_pointer = false;
                                        focus.begin(ui, None, true);
                                        let p = ui.painter().with_clip_rect(clip);
                                        let left = clip.left();
                                        let mut y = clip.top();
                                        let lbl = format!("{}: ", t!("Size of installation"));
                                        let val_font = w::font_medium(SpTypography::ACTIVITY_META * scale);
                                        let mut job = egui::text::LayoutJob::simple(
                                            format!("{lbl}{caption}"),
                                            val_font,
                                            Color32::PLACEHOLDER,
                                            (width * scale).max(1.0),
                                        );
                                        job.wrap.break_anywhere = true;
                                        let galley = p.layout_job(job);
                                        y = paint::line_galley(
                                            &p,
                                            pos2(left, y),
                                            Align2::LEFT_TOP,
                                            &caption,
                                            galley,
                                            SpPalette::BLUE_8,
                                        )
                                        .bottom()
                                            + 8.0 * scale;
                                        let card_h = (60.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                                        for (row_id, title, btn_caption, ready) in [
                                            (move_id, t!("Move this game's content to another folder or drive"), t!("Move install folder"), move_ready),
                                            (verify_id, t!("Verify this game's files are installed correctly"), t!("Verify integrity of game files"), verify_ready),
                                            (manage_id, t!("Manage installed files"), t!("Manage"), manage_ready),
                                        ] {
                                            let rect = Rect::from_min_size(pos2(left, y), vec2(width * scale, card_h));
                                            if ready {
                                                let hit = paint_properties_card_action(
                                                    ui, &mut focus, row_id, rect, clip, title, None, Some(btn_caption), false, scale,
                                                );
                                                fired_any |= hit;
                                            } else {
                                                let reason = disk_state.reason().unwrap_or_else(|| t!("Unavailable"));
                                                paint_locked_property_button(
                                                    ui, &mut focus, row_id, rect, clip, title, btn_caption, reason, true, scale,
                                                );
                                            }
                                            y += card_h + 6.0 * scale;
                                        }
                                        focus.end(&[move_id, verify_id, manage_id], move_id);
                                    },
                                );
                                for shape in &out.shapes {
                                    if let egui::Shape::Text(text) = &shape.shape {
                                        painted_texts.push(text.galley.job.text.clone());
                                    }
                                }
                                textures.finish(&mut out);
                            }
                            (
                                disk_state,
                                verify_vol,
                                caption,
                                (move_ready, verify_ready, manage_ready, browse_ready, show_rescan),
                                painted_texts,
                                fired_any,
                            )
                        };

                        // Phase 1: A scanned complete -> Ready with A's 500 MiB.
                        let mut ledger_a = InstalledVolumePairs::new((7, 4, 1));
                        let (st, vv, cap, btns, _, _) = evaluate_and_paint(
                            Ok(vol_a), 1, Ok(vol_a), 1, 500 * MIB, false, true, false,
                            &mut ledger_a, (7, 4, 1),
                        );
                        assert_eq!(st, InstalledDiskState::Ready);
                        assert_eq!(vv, Some(vol_a));
                        assert!(cap.contains(&ui::bytes(500 * MIB)));
                        assert_eq!(btns, (true, true, true, true, false));

                        // Phase 2 (THE BUG): First visit (FRESH empty ledger, prior == None!)
                        // A's inventory (gen 1, 500 MiB) is still published while B's volume
                        // cache (gen 2, vol_b) was already published ahead of B's inventory.
                        let mut fresh_first_visit = InstalledVolumePairs::new((7, 4, 1));
                        let (st, vv, cap, btns, texts, fired) = evaluate_and_paint(
                            Ok(vol_a), 1, Ok(vol_b), 2, 500 * MIB, false, true, false,
                            &mut fresh_first_visit, (7, 4, 1),
                        );
                        assert_eq!(st, InstalledDiskState::Changed);
                        assert_eq!(vv, None, "shared Verify must reject A inventory against B volume cache");
                        assert!(cap.contains(t!("Unknown")) && cap.contains(t!("Storage changed")));
                        assert!(!cap.contains(&ui::bytes(500 * MIB)), "old volume A size must not display on B");
                        assert!(!texts.iter().any(|s| s.contains(&ui::bytes(500 * MIB))));
                        assert_eq!(btns, (false, false, false, false, true));
                        assert!(!fired, "locked controls must fire zero actions");

                        // Phase 3: Recovery when B publishes complete inventory (gen 2, 320 MiB).
                        let (st, vv, cap, btns, _, _) = evaluate_and_paint(
                            Ok(vol_b), 2, Ok(vol_b), 2, 320 * MIB, false, true, false,
                            &mut fresh_first_visit, (7, 4, 2),
                        );
                        assert_eq!(st, InstalledDiskState::Ready);
                        assert_eq!(vv, Some(vol_b));
                        assert!(cap.contains(&ui::bytes(320 * MIB)) && !cap.contains(&ui::bytes(500 * MIB)));
                        assert_eq!(btns, (true, true, true, true, false));

                        // Phase 4: Disk dropped (live cache reports Unavailable).
                        let (st, vv, cap, btns, _, fired) = evaluate_and_paint(
                            Ok(vol_b), 2, Err(CoherentVolumeError::Unavailable), 3, 320 * MIB,
                            false, true, false, &mut fresh_first_visit, (7, 4, 2),
                        );
                        assert_eq!(st, InstalledDiskState::Missing);
                        assert_eq!(vv, None);
                        assert!(cap.contains(t!("Unknown")) && cap.contains(t!("Drive unavailable")));
                        assert!(!cap.contains(&ui::bytes(320 * MIB)));
                        assert_eq!(btns, (false, false, false, false, true));
                        assert!(!fired);
                        // Dropped drive with incomplete scan must NOT claim confirmed Not installed.
                        assert!(!absence_confirmed(true, true, false));

                        // Phase 5: Same-path replacement disk WITHOUT original copy (complete scan, no copy).
                        assert!(absence_confirmed(true, false, false));
                        assert!(!absence_confirmed(true, false, true), "another copy is not confirmed absence");

                        // Phase 6: Out-of-order two rounds (Round 1 arrives after Round 2 published)
                        // and missing paired volume proof (gen == 0).
                        let mut ooo_ledger = InstalledVolumePairs::new((7, 4, 5));
                        let (st, vv, cap, btns, _, fired) = evaluate_and_paint(
                            Ok(vol_b), 2, Ok(vol_b), 4, 320 * MIB, false, true, false,
                            &mut ooo_ledger, (7, 4, 5),
                        );
                        assert_eq!(st, InstalledDiskState::Changed);
                        assert_eq!(vv, None);
                        assert!(cap.contains(t!("Unknown")) && !cap.contains(&ui::bytes(320 * MIB)));
                        assert_eq!(btns, (false, false, false, false, true));
                        assert!(!fired);

                        let mut missing_proof = InstalledVolumePairs::new((7, 4, 6));
                        let (st, vv, cap, btns, _, fired) = evaluate_and_paint(
                            Err(CoherentVolumeError::Unknown), 0, Ok(vol_b), 4, 320 * MIB,
                            false, true, false, &mut missing_proof, (7, 4, 6),
                        );
                        assert_eq!(st, InstalledDiskState::Unknown);
                        assert_eq!(vv, None);
                        assert_eq!(cap, t!("Unknown"));
                        assert_eq!(btns, (false, false, false, false, true));
                        assert!(!fired);

                        // Phase 7 (PROPS-INSTALLED-DEPOT-SIZE-PROOF headless verification):
                        // Ready volume + unknown/0 size (partial or overflow depot sum) stays
                        // Unknown and does not newly unlock gated actions.
                        let mut ready_unknown_size = InstalledVolumePairs::new((7, 4, 7));
                        let (st, vv, cap, btns, texts, fired) = evaluate_and_paint(
                            Ok(vol_b), 4, Ok(vol_b), 4, 0, false, false, true,
                            &mut ready_unknown_size, (7, 4, 7),
                        );
                        assert_eq!(st, InstalledDiskState::Ready);
                        assert_eq!(vv, Some(vol_b));
                        assert_eq!(installed_known_bytes(st, 0), None);
                        assert!(cap.contains(t!("Unknown")), "Ready+0B must display Unknown: {cap}");
                        assert!(texts.iter().any(|s| s.contains(t!("Unknown"))));
                        assert_eq!(btns, (false, false, false, false, false), "gated actions stay locked");
                        assert!(!fired);
                    }
                });
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let scoped_verify_reason = scoped_blocking.then(||
            manage::install::properties_integrity_block_reason(scoped.as_ref(), scoped_other_copy, i18n::language()));
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let scoped_verify_reason = None;
        let work_state = installed_work_state(
            snap.uninstalling,
            f.app.state.moving.get(&id),
            f.app.state.downloads.get(&id).filter(|d| d.app_id == id),
            f.app.state.download_queue.contains(&id),
            f.app.state.download_held(id),
            scoped_verify_reason,
            f.app.state.backing_up.get(&id),
            f.app.state.restoring.as_ref().filter(|job| job.app_id == id),
            launch_pending || f.app.state.launching == Some(id),
            op_busy,
        );
        let work_reason = work_state.reason(f.app.state.online());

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
            // The non-native legacy picker/review has no live list witness.
            // Native move_ui keeps missing rows visible, but retires its own
            // readiness against the live list and mount receipts.
            move_libraries: Option<Vec<std::path::PathBuf>>,
            presentation: Id,
        }
        if let Some(g) = installed.as_ref() {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let volume_receipt = f.app.local.scanned_library(&g.library);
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
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                volume: volume_receipt.as_ref().ok().cloned(),
            };
            let frame = ui.ctx().cumulative_frame_nr();
            let base_enabled = property_view_clear(bp, ui, id, false)
                && !f.app.demo && !f.app.exiting;

            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let current_copies = &f.app.local.installations;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let current_copies = &f.app.local.games;
            let exact = properties_exact_inventory_row(id, g, current_copies);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let receipt_state = installed_receipt_disk_state(
                &volume_receipt.as_ref().map(|_| ()).map_err(|err| match err {
                    local::odin_storage::StorageError::ReadOnly => CoherentVolumeError::ReadOnly,
                    local::odin_storage::StorageError::Unavailable => CoherentVolumeError::Unavailable,
                    local::odin_storage::StorageError::LibraryChanged => CoherentVolumeError::LibraryChanged,
                    _ => CoherentVolumeError::Unknown,
                }),
            );
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let receipt_state = InstalledDiskState::Ready;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let incomplete = f.app.local.incomplete_scans.contains(&g.library);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let incomplete = false;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (receipt_state, mount_paired) = {
                let key = panel_key.with("inventory-volume-pair");
                let scope = (copy.account, copy.login_epoch, scan_revision);
                let publish = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
                let paired = ui.ctx().data_mut(|data| {
                    let ledger = data.get_temp_mut_or_insert_with(key, || InstalledVolumePairs::new(scope));
                    ledger.observe(scope, &copy.library, &copy.volume, publish)
                });
                (if receipt_state == InstalledDiskState::Ready && !paired {
                    InstalledDiskState::Unknown
                } else { receipt_state },paired)
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let mount_paired = true;
            let disk_state = installed_disk_state(f.app.local.libraries.contains(&g.library),
                exact, incomplete, receipt_state);
            let copy_live = disk_state == InstalledDiskState::Ready;
            let disk_reason = disk_state.reason();
            // The same actual worker state used by Verify/Retry must also
            // retire Move/Manage. Keep browsing while a game merely runs
            // distinct from a conflicting file operation.
            let conflicting_work = work_state.conflicting();
            // An unsettled failed operation owns its safe recovery path, not
            // Move/Verify/Manage over the same files. Retry itself still sees
            // the real worker state, never this display-only recovery lock.
            let installed_writes_ready = installed_writes_ready(language_write_ready, active_language_hold);
            let busy = !installed_writes_ready
                || work_state.active()
                || scan_blocked
                || transfer_state == manage::PropertiesTransferState::Recovery;
            let move_libraries: Vec<_> = f.app.local.libraries.iter()
                .filter(|path| *path != &g.library).cloned().collect();
            let old = ui.ctx().data(|d| d.get_temp::<PanelVisit>(panel_key));
            let locale = i18n::language().code();
            let copy_identity = Id::new((copy.account, copy.login_epoch, copy.app, copy.visit,
                &copy.library, &copy.folder, copy.bytes, copy.updated, std::mem::discriminant(&copy.state)));
            // A new inventory revision retires root action contacts, but
            // does not close a native picker for the exact same live source.
            // The native move_ui owns the full target-list and volume
            // retirement (including missing rows and preflight checks).
            // PanelVisit.copy still compares the real LibraryId itself.
            let (copy_key, panel_presentation) = installed_copy_input_keys(copy_identity,
                (scan_revision, scan_state, mount_paired), locale, &snap.language);
            // On the legacy path a preflight report is a snapshot, not a
            // live capacity read. Retire it on inventory publication even
            // when the destination path list happens to be unchanged.
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let review_presentation = installed_move_input(copy_key, true, locale, &snap.language);
            let panel_scope_changed = old.as_ref().is_some_and(|v| {
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                if let FilePanel::Review(report) = &v.panel
                    && !installed_move_review_current(v.presentation, review_presentation,
                        report, id, &g.library, &move_libraries)
                {
                    return true;
                }
                installed_panel_scope_changed(
                    &v.copy, &copy,
                    odin_body && matches!(&v.panel, FilePanel::Move) && v.presentation != panel_presentation,
                    v.move_libraries.as_deref(), &move_libraries,
                )
            });
            if panel_scope_changed {
                // A same-account relog, changed installation or replacement
                // drive can preserve widget IDs. Do not transfer focus/input
                // or the previous child's Back receipt to the replacement.
                bp.focus.take_press();
                pending_focus = None;
                ui.ctx().data_mut(|d| {
                    d.remove::<InstalledBackReceipt>(back_key);
                    d.remove::<InstalledBackReceipt>(back_key.with("retired"));
                });
                ui.ctx().request_repaint();
            }
            let fresh = base_enabled && !panel_scope_changed && !bp.focus.moved
                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
            let move_id = Id::unique(("bp-installed-move-picker", id));
            let manage_id = Id::unique(("bp-installed-manage-picker", id));
            let manage_back = manage_id.with("back");
            let move_back = move_id.with("back");
            let scan_id = move_id.with("rescan");
            let returning_uninstall = bp.focus.current == Some(Id::unique(("bp-manage-uninst", id)))
                || pending_focus == Some(Id::unique(("bp-manage-uninst", id)));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let returning_move = bp.installed_move_picker_return_pending(id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let returning_move = false;
            let retired_receipt = take_installed_back_receipt(ui.ctx(), back_key.with("retired"))
                .filter(|receipt| installed_back_current(*receipt,copy.account,copy.app,copy.visit,frame));
            let retired=retired_receipt.is_some();
            let allow_scoped_panel = installed_panel_available(base_enabled, copy_live, conflicting_work || scan_blocked);
            let visible = old.as_ref().filter(|v| {
                allow_scoped_panel && !retired && !panel_scope_changed && v.copy == copy
                    && ((v.frame..=v.frame.saturating_add(1)).contains(&frame)
                        || (returning_move && matches!(&v.panel, FilePanel::Move))
                        || (returning_uninstall && matches!(&v.panel, FilePanel::Manage)))
            });
            let old_in_visit=old.as_ref().filter(|v|v.copy.account==copy.account
                && v.copy.login_epoch==copy.login_epoch && v.copy.app==copy.app && v.copy.visit==copy.visit);
            let invalidated=(old_in_visit.is_some()||panel_scope_changed)&&visible.is_none();
            let closing=retired||invalidated;
            let fresh=fresh&&!closing;
            let mut next_panel = visible.map(|v| v.panel.clone());
            let panel = next_panel.clone();
            let browse_id = Id::unique(("bp-manage-browse", id));
            let browse_owner = identity::viewer(&f.app.state) == Some(copy.account) && copy.account != 0;
            let browse_live = matches!(panel.as_ref(), Some(FilePanel::Manage)) && allow_scoped_panel
                && base_enabled && browse_owner && bp.manage.cleanup_plan.is_none()
                && !has_inline_confirm && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                && !f.app.overlay.is_visible() && f.app.launch_popup.is_none();
            let browse_scope = browse_live.then(|| BrowseScope { copy: copy.clone(), inventory_revision: scan_revision });
            let browse_readout = observe_browse(ui.ctx(), browse_key, browse_scope.as_ref(), f.now);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let browse_qa = cfg!(test) || client::store::qa_transfers_active() || qa_tool_properties::enabled(id)
                || std::env::var_os("AURORA_QA_PRESENT").as_deref() == Some(std::ffi::OsStr::new("1"));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let browse_qa = cfg!(test);
            if bp.manage.cleanup_plan.is_some()
                && !matches!(panel.as_ref(), Some(FilePanel::Manage))
            {
                // A different copy, user, page or focus cannot inherit this plan.
                bp.manage.cancel_inline_confirm(&mut bp.focus);
            }

            let inventory_size = installed_inventory_size(g.size_on_disk, work_state, scan_state);
            let storage = installed_storage_caption(
                disk_state,
                inventory_size,
                &f.app.local.libraries,
                &g.library,
            );
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let tool_fixture = qa_tool_properties::enabled(id);
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let tool_fixture = false;
            let compact_manage = installed_compact_manage(steam_launcher, !secondary,
                owned.as_ref().map(|app| app.kind.as_str()),
                copy_live && !busy && !running && has_manage_snapshot && allow_scoped_panel
                    && properties_owner.is_some(), tool_fixture);
            // Keep the actual management opener ID/child unchanged. Its compact
            // face shares the installation-size band rather than adding a
            // third root card. Paint/register it after Move and Verify so the
            // normal rail A still enters those body controls first.
            let mut manage_option = None;
            if odin_body || compact_manage {
                let p = ui.painter().with_clip_rect(clip);
                let band_top = y;
                let lbl = format!("{}: ", t!("Size of installation"));
                let font = w::font(SpTypography::ACTIVITY_META * s);
                let value_font = w::font_medium(SpTypography::ACTIVITY_META * s);
                let option = (compact_manage && panel.is_none()).then(|| {
                    let label = t!("Manage");
                    let font = w::font(SpTypography::FIELD_LABEL * s);
                    let (option_width, alongside) = installed_manage_option_width(
                        width, paint::text_width(&p, label, font.clone()), s, hit_floor);
                    let mut job = egui::text::LayoutJob::simple(label.to_owned(), font,
                        Color32::PLACEHOLDER, (option_width - 16.0 * s).max(1.0));
                    job.wrap.break_anywhere = true;
                    let galley = p.layout_job(job);
                    let option_height = (galley.size().y + 12.0 * s).max(40.0 * s).max(hit_floor);
                    (option_width, option_height, alongside, galley)
                });
                let size_width = option.as_ref().filter(|(_, _, alongside, _)| *alongside)
                    .map_or(width, |(option_width, _, _, _)| (width - option_width - 12.0 * s).max(1.0));
                let lbl_w = paint::text_width(&p, &lbl, font.clone());
                let value_w = (size_width - lbl_w - 5.0 * s).max(1.0);
                let h = 24.0 * s;
                if lbl_w <= size_width * 0.45
                    && paint::text_width(&p, &storage, value_font.clone()) <= value_w
                {
                    paint::line(&p, pos2(left, y + h * 0.5), Align2::LEFT_CENTER,
                        &lbl, font, SpPalette::GREYNEUTRAL_11, size_width * 0.45);
                    paint::line(&p, pos2(left + lbl_w + 5.0 * s, y + h * 0.5), Align2::LEFT_CENTER,
                        &storage, value_font, SpPalette::BLUE_8, value_w);
                    y += h;
                } else {
                    y = paint::wrapped(&p, pos2(left, y), &lbl, font,
                        SpPalette::GREYNEUTRAL_11, size_width, usize::MAX).bottom() + 2.0 * s;
                    let mut job = egui::text::LayoutJob::simple(
                        storage.clone(), value_font, Color32::PLACEHOLDER, size_width.max(1.0));
                    job.wrap.break_anywhere = true;
                    let galley = p.layout_job(job);
                    y = paint::line_galley(&p, pos2(left, y), Align2::LEFT_TOP,
                        &storage, galley, SpPalette::BLUE_8).bottom();
                }
                let (manage_top, next_y) = installed_size_band_layout(band_top, y,
                    option.as_ref().map(|(_, height, alongside, _)| (*height, *alongside)), s);
                if let (Some((option_width, option_height, _, galley)), Some(top)) = (option, manage_top) {
                    let rect = Rect::from_min_size(
                        pos2(left + width - option_width, top),
                        vec2(option_width, option_height));
                    manage_option = Some((rect, galley));
                }
                y = next_y;
            } else {
                y = paint_installed_info_row(ui, left, y, width, row_h, clip,
                    t!("Size of installation"), &storage, s);
            }
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            if transfer_state == manage::PropertiesTransferState::Idle
                && let Some((status, fraction)) = work_state.copy_progress_readout(f.app.state.online(), copy_live)
            {
                let p = ui.painter().with_clip_rect(clip);
                let galley = installed_verify_status_galley(&p, &status, width, s);
                y = paint::line_galley(&p, pos2(left, y + 2.0 * s), Align2::LEFT_TOP,
                    &status, galley, SpPalette::HIGH_EMPHASIS).bottom() + 6.0 * s;
                if let Some(fraction) = fraction {
                    let track = Rect::from_min_size(pos2(left, y), vec2(width, 6.0 * s));
                    p.rect_filled(track, paint::radius(2.0 * s), SpPalette::GREYNEUTRAL_6);
                    let fill = Rect::from_min_size(track.min, vec2(track.width() * fraction.clamp(0.0, 1.0), track.height()));
                    if fill.is_positive() { p.rect_filled(fill, paint::radius(2.0 * s), SpPalette::PLAY_GREEN); }
                    y = track.bottom() + 12.0 * s;
                }
            }

            // The registered rectangle is the actual painted card or well.
            // Never expand a hit rectangle outside a smaller painted button.
            let installed_action_clip = clip.intersect(ui.clip_rect());
            let fully_visible = |target: Rect| installed_action_visible(target, installed_action_clip);

            // Keep the official side-by-side card whenever all three text
            // lanes fit. At a narrow viewport or larger type, measure a
            // stacked fallback instead of clipping the action or its reason.
            let move_action_scope = |row| {
                if row == browse_id {
                    return (fresh && browse_scope.is_some() && !browse_readout.busy()
                        && i18n::language().code() == locale).then(|| copy_key.with(("browse", browse_readout, locale)));
                }
                (fresh && i18n::language().code() == locale).then(|| installed_move_input(
                    copy_key, row == move_back, locale, &snap.language,
                ))
            };
            let verify_id = Id::unique(("bp-manage-verify", id));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let is_scoped_action = |row| row != verify_id || qa_legacy;
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let is_scoped_action = |_row| true;
            let reveal_root_action = |ui: &Ui, focus: &mut Focus, row: Id, target: Rect| {
                // A displaced action well can be registered for scroll reveal,
                // but the first clipped controller edge never opens a child.
                if fresh && ui.is_enabled() && ui.is_visible()
                    && !ui.ctx().will_discard() && focus.last_dir.is_none() && !focus.moved
                    && focus.controller_press_on(row)
                    && installed_action_needs_reveal(target, clip.intersect(ui.clip_rect()))
                {
                    focus.take_press();
                    focus.redirect_direction(row);
                    ui.ctx().request_repaint();
                }
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let verify_pending = scoped.as_ref().and_then(|row| crate::builtin::downloads::installed_verify_pending_label(row.activity, i18n::language()));
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let verify_available = base_enabled && copy_live && has_manage_snapshot && !bp.pin_modal_open()
                && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
                && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let verify_hold = !qa_legacy && verify_available && verify_pending.is_some();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let verify_hold = false;
            let draw_action_styled = |ui: &mut Ui, focus: &mut Focus, y: &mut f32, row: Id,
                               title: &str, caption: &str, disabled: Option<&str>, danger: bool| {
                let clip = clip.intersect(ui.clip_rect());
                let base_h = (if odin_body { card_detail_h } else { row_h }).max(paint::MIN_HIT_TARGET_PX);
                let font = w::font(SpTypography::FIELD_LABEL * s);
                let desc = w::font(SpTypography::FIELD_DESC * s);
                let p = ui.painter();
                let pad = if odin_body { (12.0 * s).min(width * 0.08) }
                    else { (14.0 * s).min(width * 0.20) };
                let inner = (width - 2.0 * pad).max(0.0);
                let caption_font = if odin_body { font.clone() }
                    else { w::font(SpTypography::ACTIVITY_META * s) };
                let caption_w = paint::text_width(p, caption, caption_font);
                let button = if odin_body {
                    (caption_w + 32.0 * s).clamp(140.0 * s, 260.0 * s).min(inner * 0.48)
                } else {
                    caption_w.min(inner * 0.45)
                };
                let title_w = inner - button - 12.0 * s;
                let display_reason = installed_verify_action_reason(verify_hold && row == verify_id, caption, disabled);
                let stacked = caption_w > button - if odin_body { 16.0 * s } else { 0.0 }
                    || paint::text_width(p, title, font.clone()) > title_w
                    || display_reason.is_some_and(|r| paint::text_width(p, r, desc.clone()) > title_w);
                let gap = if odin_body { card_gap } else { 0.0 };
                if !stacked || inner <= 0.0 || !inner.is_finite() {
                    let rect = Rect::from_min_size(pos2(left, *y), vec2(width, base_h));
                    *y += base_h + gap;
                    let target = rect;
                    if inner <= 0.0 || !target.is_finite() || !target.is_positive() {
                        return (false, target);
                    }
                    if let Some(reason) = disabled {
                        if verify_hold && row == verify_id && focus.current == Some(row) {
                            let shown = rect.intersect(clip);
                            keep_installed_verify_status_focus(ui, focus, row, rect, clip);
                            if shown.is_positive() {
                                let response = ui.interact(shown, row, egui::Sense::hover());
                                response.widget_info(|| egui::WidgetInfo::labeled(
                                    egui::Role::Button, false, caption));
                                paint_properties_action_face(ui, rect, clip, title, display_reason, caption,
                                    false, false, false, odin_body, s);
                            }
                        } else {
                            paint_locked_property_button(ui, focus, row, rect, clip,
                                title, caption, reason, odin_body, s);
                        }
                        return (false, target);
                    }
                    reveal_root_action(ui, focus, row, target);
                    let move_gesture = is_scoped_action(row).then(||
                        begin_complete_property_row(ui,focus,row,target,clip,move_action_scope(row)));
                    let hit = if odin_body {
                        paint_properties_card_action(ui, focus, row, rect, clip, title,
                            None, Some(caption), danger, s)
                    } else {
                        primitives::sp_row_action(ui, focus, row, rect, clip, title,
                            None, Some(caption), danger, s).activated
                    };
                    let hit = move_gesture.map_or(hit, |witness| witness.accept(ui,row,hit));
                    return (hit && installed_action_visible(target, clip), target);
                }

                let layout = |text: &str, font: egui::FontId, lane: f32|
                    installed_action_text_galley(p, text, font, lane);
                let title_g = layout(title, font.clone(), inner);
                let reason_g = display_reason.map(|reason| layout(reason, desc, inner));
                let button_pad_x = (8.0 * s).min(inner * 0.12);
                let caption_g = layout(caption, font, inner - 2.0 * button_pad_x);
                let inset_y = 8.0 * s;
                let line_gap = 4.0 * s;
                let reason_h = reason_g.as_ref().map_or(0.0, |g| line_gap + g.size().y);
                let btn_w = (caption_g.size().x + 2.0 * button_pad_x)
                    .max(paint::MIN_HIT_TARGET_PX).min(inner);
                let btn_h = (caption_g.size().y + 2.0 * inset_y).max(40.0 * s)
                    .max(paint::MIN_HIT_TARGET_PX);
                let h = (2.0 * inset_y + title_g.size().y + reason_h + line_gap + btn_h).max(base_h);
                let rect = Rect::from_min_size(pos2(left, *y), vec2(width, h));
                let button_rect = Rect::from_min_size(
                    pos2(rect.right() - pad - btn_w, rect.bottom() - inset_y - btn_h),
                    vec2(btn_w, btn_h),
                );
                // The wrapped description may be taller than the viewport.
                // Reveal and confirm the actual well, not the entire card.
                let target = button_rect;
                *y += h + gap;
                let shown = rect.intersect(clip);
                if !target.is_finite() || !target.is_positive() {
                    return (false, target);
                }
                let (focus_here, pressed) = if disabled.is_none() {
                    reveal_root_action(ui, focus, row, target);
                    let move_gesture = is_scoped_action(row).then(||
                        begin_complete_property_row(ui,focus,row,target,clip,move_action_scope(row)));
                    let hit = focus.item(ui, row, target, clip, Place::Page);
                    record_qa_focus_label(row, target, clip, hit.focused, title);
                    if let Some(resp) = hit.response {
                        resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    }
                    let pressed = move_gesture.map_or(hit.activated, |witness| witness.accept(ui,row,hit.activated));
                    (hit.focused, pressed && installed_action_visible(target, clip))
                } else {
                    if focus.current == Some(row) {
                        if verify_hold && row == verify_id {
                            keep_installed_verify_status_focus(ui, focus, row, target, clip);
                        } else {
                            focus.take_press();
                            focus.current = None;
                        }
                    }
                    let shown_button = target.intersect(clip);
                    if shown_button.is_positive() {
                        let response = ui.interact(shown_button, row, egui::Sense::hover());
                        response.widget_info(|| egui::WidgetInfo::labeled(
                            egui::Role::Button, false,
                            display_reason.map_or_else(|| caption.to_owned(), |reason| format!("{caption} · {reason}"))));
                    }
                    (false, false)
                };
                if focus_here { focus.hide_ring(); }
                if shown.is_positive() {
                    let p = ui.painter().with_clip_rect(shown);
                    let radius = primitives::corner_radius(2.0 * s);
                    p.rect_filled(rect, radius, if focus_here {
                        SpPalette::SETTINGS_FOCUS_END
                    } else { SpPalette::GREYNEUTRAL_6 });
                    let x = rect.left() + pad;
                    let y0 = rect.top() + inset_y;
                    let ink = if danger && !focus_here && disabled.is_none() {
                        SpPalette::DESTRUCTIVE_RED
                    } else if focus_here {
                        SpPalette::HIGH_EMPHASIS
                    } else { SpPalette::FIELD_LABEL };
                    let title_h = title_g.size().y;
                    paint::line_galley(&p, pos2(x, y0), Align2::LEFT_TOP, title, title_g, ink);
                    if let (Some(reason), Some(g)) = (display_reason, reason_g) {
                        paint::line_galley(&p, pos2(x, y0 + title_h + line_gap), Align2::LEFT_TOP,
                            reason, g, SpPalette::GREYNEUTRAL_12);
                    }
                    let (fill, ink) = match (disabled.is_none(), danger, focus_here) {
                        (false, _, _) => (Color32::from_rgb(0x3b, 0x3e, 0x43), SpPalette::GREYNEUTRAL_12),
                        (true, true, true) => (SpPalette::DESTRUCTIVE_RED, SpPalette::HIGH_EMPHASIS),
                        (true, true, false) => (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::DESTRUCTIVE_RED),
                        (true, false, true) => (SpPalette::FOCUS_BG, SpPalette::FOCUS_INK),
                        (true, false, false) => (Color32::from_rgb(0x44, 0x46, 0x4d), SpPalette::FIELD_LABEL),
                    };
                    p.rect_filled(button_rect, radius, fill);
                    paint::line_galley(&p, button_rect.center(), Align2::CENTER_CENTER,
                        caption, caption_g, ink);
                }
                (pressed, target)
            };
            let draw_action = |ui: &mut Ui, focus: &mut Focus, y: &mut f32, row: Id,
                               title: &str, caption: &str, disabled: Option<&str>| {
                draw_action_styled(ui, focus, y, row, title, caption, disabled, false)
            };
            let action = |ui: &mut Ui, focus: &mut Focus, y: &mut f32, row: Id, title: &str,
                          caption: &str, disabled: Option<&str>| {
                draw_action_styled(ui, focus, y, row, title, caption, disabled, false).0
            };

            let signed_in = copy.account != 0 && f.app.state.phase == client::state::Phase::LoggedIn;
            let live_target = !move_libraries.is_empty();
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let (admission_block, admission_reason) = {
                use client::MoveAdmissionView;
                let admission = f.app.client.reviewed_move_admission(&f.app.state, g);
                if admission.blocks_move() {
                    // Rejection has no global MoveFinished event. Observe the
                    // exact cell even if the engine has nothing else to paint.
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                }
                match admission {
                    MoveAdmissionView::Waiting => (Some(t!("Waiting for confirmation")), Some(t!("Request sent."))),
                    MoveAdmissionView::OtherSource => (Some(t!("Storage changed")), None),
                    MoveAdmissionView::Rejected(reason) => (None, Some(i18n::tr(reason.label_key()))),
                    MoveAdmissionView::Clear => (None, None),
                }
            };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let (admission_block, admission_reason): (Option<&str>, Option<&str>) = (None, None);
            let move_block = if let Some(block) = admission_block {
                Some(block)
            } else if !copy_live {
                disk_reason
            } else if scan_blocked {
                Some(scan_reason)
            } else if running {
                Some(t!("Available when no game is running"))
            } else if busy {
                Some(work_reason.unwrap_or_else(|| t!("Busy")))
            } else if !signed_in {
                Some(t!("Sign in"))
            } else if secondary || !has_manage_snapshot || !base_enabled {
                Some(t!("Unavailable"))
            } else if !live_target {
                Some(t!("No other library drives available. Connect a drive and rescan libraries."))
            } else {
                None
            };
            let manage_ready = allow_scoped_panel;
            let legacy_verify_ready=has_manage_snapshot&&!busy&&!running&&copy_live&&base_enabled;
            #[cfg(all(target_os="linux",target_arch="aarch64"))]
            let verify_ready=if qa_legacy{legacy_verify_ready}else{
                scoped.as_ref().and_then(|row|manage::install::properties_integrity_intent(row,
                    verify_available&&!busy&&!running&&!op_busy,verify_available)).is_some()
            };
            #[cfg(not(all(target_os="linux",target_arch="aarch64")))]
            let verify_ready=legacy_verify_ready;
            let (show_rescan, can_rescan) = installed_rescan_row(
                disk_state, inventory_size, live_target, scan_state,
                !conflicting_work && installed_writes_ready && base_enabled && signed_in,
                !running && !work_state.active() && !op_busy
                    && transfer_state != manage::PropertiesTransferState::Recovery,
            );
            let return_to=|opener:Option<Id>|installed_return_target(opener,move_id,verify_id,manage_id,
                move_block.is_none(),verify_ready,manage_ready,can_rescan.then_some(scan_id));
            let stale_root=if panel.is_none(){
                let availability = [(move_id, move_block.is_none()), (verify_id, verify_ready || verify_hold),
                    (manage_id, manage_ready), (scan_id, can_rescan)];
                [pending_focus,bp.focus.current].into_iter().flatten()
                    .find(|row| installed_root_retired(*row, availability))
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
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if old.as_ref().is_some_and(|v| matches!(&v.panel, FilePanel::Move)) {
                    // A replacement retires the hidden modal's Back receipt too.
                    // It cannot be replayed on a later opening of this picker.
                    bp.retire_installed_move_picker_return(ui.ctx());
                }
                restore_installed_root(bp,&mut pending_focus,return_to(original));
                ui.ctx().request_repaint();
            }
            let switching = if panel.is_none() {
                if !closing && pending_focus.is_none() {
                    bp.preferred = Some(return_to(None));
                }
                if move_block.is_none() {
                    manage::apply_uninstall_focus(&mut pending_focus, move_id,
                        &mut bp.preferred, &mut bp.focus.current);
                }
                let move_help = t!("Move this game's content to another folder or drive");
                let move_help = admission_reason.map_or_else(|| move_help.to_owned(),
                    |reason| format!("{move_help}\n{reason}"));
                let (request, move_target) = draw_action(ui, &mut bp.focus, &mut y, move_id,
                    &move_help, t!("Move install folder"), move_block);
                // Storage Y authorizes only opening the current source's
                // picker. Use this frame's measured action rectangle, not
                // the old single-line row, and never preselect a destination.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let storage_handoff = bp.take_storage_move_picker(f, ui.ctx(), g,
                    !closing && base_enabled && copy_live && allow_scoped_panel
                    && !busy && fresh && fully_visible(move_target) && move_block.is_none()
                    && !bp.pin_modal_open() && !bp.is_lock_screen_active() && !bp.cloud_conflict.is_open()
                    && bp.shortcut_picker.is_none() && !bp.guide_chord_sheet);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let storage_handoff = { let _ = move_target; false };
                if storage_handoff {
                    pending_focus = None;
                    bp.focus.take_press();
                    bp.focus.set_first_page_entry(false);
                }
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
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let _ = bp.take_storage_move_picker(f, ui.ctx(), g, false);
                false
            };
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            if panel.is_none() && !switching && !qa_legacy {
                use manage::install::PropertiesIntegrityIntent;
                if verify_ready{
                    manage::apply_uninstall_focus(&mut pending_focus,verify_id,&mut bp.preferred,&mut bp.focus.current);
                }
                let available = verify_available;
                let ctx = ui.ctx();
                let state = &f.app.state;
                let presentation = installed_verify_presentation(
                    scan_scope.with((scan_revision, scan_state)), locale, s, ctx.pixels_per_point(),
                    (std::mem::discriminant(&state.link), state.connection_attempt_floor),
                ).filter(|_| ui.is_visible() && ui.opacity() >= 0.99);
                let live = available && fresh && !ctx.will_discard();
                let intent = scoped.as_ref().and_then(|row| manage::install::properties_integrity_intent(row,
                    available && !busy && !running && !op_busy, available));
                let cancelling = matches!(intent.as_ref(), Some(PropertiesIntegrityIntent::Cancel(..)));
                let caption = verify_pending.unwrap_or_else(|| if cancelling { t!("Cancel verification") }
                    else { t!("Verify integrity of game files") });
                let controller_before = bp.focus.controller_press_on(verify_id);
                let reason = intent.is_none().then(|| {
                    if !copy_live { disk_reason.unwrap_or_else(||t!("Unknown")) }
                    else if scan_blocked { scan_reason }
                    else if running { t!("Available when no game is running") }
                    else if let Some(status) = verify_pending { status }
                    else if let Some(other) = scoped_other_copy { other.label(i18n::language()) }
                    else if scoped_blocking || op_busy || conflicting_work { work_reason.unwrap_or_else(|| t!("Busy")) }
                    else if !signed_in { t!("Sign in") }
                    else { t!("Unavailable") }
                });
                let (activated, target) = draw_action(ui, &mut bp.focus, &mut y, verify_id,
                    t!("Verify this game's files are installed correctly"), caption, reason);
                if manage::install::properties_integrity_permitted(bp, ui, intent.as_ref(), presentation,
                    verify_id, target, clip, activated, controller_before, live)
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
                let reason = verify_locked.then(|| {
                    if !copy_live { disk_reason.unwrap_or_else(||t!("Unknown")) }
                    else if scan_blocked { scan_reason }
                    else if running { t!("Available when no game is running") }
                    else if busy { work_reason.unwrap_or_else(|| t!("Busy")) }
                    else if !signed_in { t!("Sign in") }
                    else { t!("Unavailable") }
                });
                let verify_act = action(ui, &mut bp.focus, &mut y, verify_id,
                    t!("Verify this game's files are installed correctly"),
                    t!("Verify integrity of game files"), reason);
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

                let legacy_report = installed_legacy_verify_report(
                    snap.verify_report, disk_state, scan_state, transfer_state,
                );
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let legacy_report = legacy_report.filter(|_| snap.qa_verify_seq.is_some());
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
                let manage_pressed = if let Some((rect, galley)) = manage_option {
                    // Exact same installed-copy witness as the full row; the
                    // compact shape/visit is bound separately by the gesture.
                    let scope = move_action_scope(manage_id).filter(|_| manage_ready && fresh
                        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
                        && !has_inline_confirm && !bp.cloud_conflict.is_open()
                        && !bp.activate_product.is_open() && !bp.guide_chord_sheet);
                    reveal_root_action(ui, &mut bp.focus, manage_id, rect);
                    paint_installed_manage_option(ui, &mut bp.focus, manage_id, rect,
                        clip.intersect(ui.clip_rect()), galley, scope.filter(|_| fully_visible(rect)), s)
                } else {
                    action(ui, &mut bp.focus, &mut y, manage_id, t!("Manage installed files"),
                           t!("Manage"), (!manage_ready).then(|| if conflicting_work { work_reason.unwrap_or_else(|| t!("Busy")) }
                               else if scan_blocked { scan_reason }
                               else if !copy_live { disk_reason.unwrap_or_else(||t!("Unknown")) } else { t!("Unavailable") }))
                };
                if manage_pressed && fresh {
                    next_panel = Some(FilePanel::Manage);
                    bp.focus.pause_frame();
                    bp.focus.current = Some(manage_back);
                    bp.preferred = Some(manage_back);
                    ui.ctx().request_repaint();
                }
            }

            if panel.is_none() && !switching && show_rescan {
                if can_rescan {
                    manage::apply_uninstall_focus(&mut pending_focus, scan_id,
                        &mut bp.preferred, &mut bp.focus.current);
                }
                let scan_title = if scan_state == InstalledScanState::Unconfirmed {
                    t!("Not confirmed")
                } else { t!("Rescan libraries") };
                if action(ui, &mut bp.focus, &mut y, scan_id, scan_title,
                          scan_caption, (!can_rescan).then(|| t!("Unavailable"))) && fresh
                    && queue_installed_scan(&*f.app,ui.ctx(),f.actions,f.now)
                {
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
                if close || busy || admission_block.is_some() {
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
                        let labels = manage::inventory_move_drive_labels(&f.app.local.libraries,&g.library,&targets);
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
                y = paint_installed_info_row(ui, left, y, width, row_h, clip, &label, &status, s);
                bp.preferred = Some(move_back);
                let cancel = action(ui, &mut bp.focus, &mut y, move_back, t!("Review move"),
                    t!("Cancel"), None) && fresh;
                let target_live = f.app.local.libraries.contains(&report.target_library);
                let confirm_id = move_id.with((
                    "confirm",
                    &report.target_library,
                    report.game_bytes,
                    report.available_bytes,
                ));
                let confirm = if cancel { false } else {
                    action(ui, &mut bp.focus, &mut y, confirm_id,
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
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    let tool_ink = qa_tool_properties::Cursor::start(ui, id, bp.focus.current == Some(browse_id));
                    let caption = if browse_readout.busy() { t!("Busy") }
                        else if browse_readout.failed() { t!("Retry") } else { t!("Browse") };
                    let browse = action(ui, &mut bp.focus, &mut y, browse_id, t!("Browse local files"),
                        caption, (!browse_live).then(|| if !copy_live { disk_reason.unwrap_or_else(|| t!("Unknown")) }
                            else if !browse_owner { t!("Sign in") } else { t!("Unavailable") }));
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if let Some(start) = tool_ink && !browse && bp.focus.current == Some(browse_id)
                        && let Some((rect, Place::Page)) = bp.focus.focused()
                    {
                        start.finish(ui, browse_id, rect, clip, qa_tool_properties::Action::Browse);
                    }
                    if let Some(message) = browse_readout.message() {
                        let p = ui.painter().with_clip_rect(clip);
                        let galley = installed_verify_status_galley(&p, message, width, s);
                        y = paint::line_galley(&p, pos2(left, y + 4.0*s), Align2::LEFT_TOP,
                            message, galley, SpPalette::HIGH_EMPHASIS).bottom() + 8.0*s;
                    }
                    if browse && fresh && !browse_readout.busy() && bp.manage.cleanup_plan.is_none()
                        && let Some(scope) = browse_scope.clone()
                        && start_browse(ui.ctx(), browse_key, scope, f.now, browse_qa)
                    {
                        // Retain the original Browse focus, not a different
                        // parent or another directory. Only a later new
                        // complete press on this row can retry a failure.
                        bp.focus.take_press();
                        bp.focus.pause_frame();
                        bp.focus.current = Some(browse_id);
                    }
                }
            }
            let manage_open = matches!(panel.as_ref(), Some(FilePanel::Manage)) && next_panel.is_some();
            let location_scope = browse_scope.as_ref().filter(|_| !bp.guide_chord_sheet);
            if let Some(folder) =
                installed_manage_location(manage_open, &g.install_dir, secondary, location_scope)
            {
                let path = folder.display().to_string();
                y = paint_installed_info_row(ui, left, y, width, row_h, clip,
                    t!("Location"), &path, s);
            }
                // Scoped cache & compatibility prefix cleanup (Cancel focused by default).
                if manage_open && !secondary {
                    let cleanup_locked =
                        busy || !base_enabled || !copy_live;
                    let cleanup_block = if bp.manage.cleanup_plan.is_some() {
                        Some(t!("Busy"))
                    } else if cleanup_locked {
                        Some(if !copy_live {
                            disk_reason.unwrap_or_else(|| t!("Unknown"))
                        } else if running {
                            t!("Close the game first.")
                        } else if scan_blocked {
                            scan_reason
                        } else if busy {
                            work_reason.unwrap_or_else(|| t!("Busy"))
                        } else {
                            t!("Unavailable")
                        })
                    } else {
                        None
                    };
                    let shader_id = Id::unique(("bp-manage-clean-shader", id));
                    let compat_id = Id::unique(("bp-manage-clean-compat", id));
                    if cleanup_block.is_none() {
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            shader_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                    }
                    let shader_act = action(
                        ui, &mut bp.focus, &mut y, shader_id,
                        t!("Clear shader cache (this game only)"),
                        t!("Clear"), cleanup_block,
                    );
                    if shader_act && fresh && bp.manage.cleanup_plan.is_none() {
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

                    if cleanup_block.is_none() {
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            compat_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                    }
                    let compat_clean_act = action(
                        ui, &mut bp.focus, &mut y, compat_id,
                        t!("Clean compatibility prefix (preserves saves)"),
                        t!("Clear"), cleanup_block,
                    );
                    if compat_clean_act && fresh && bp.manage.cleanup_plan.is_none() {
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
                        let p = ui.painter().with_clip_rect(clip);
                        let (inset, warning) = installed_warning_text(&p, &detail, width, s);
                        let callout = Rect::from_min_size(pos2(left, y),
                            vec2(width, (68.0 * s).max(warning.size().y + 20.0 * s)));
                        primitives::sp_warning_callout(&p, callout, "", true, s);
                        paint::line_galley(&p.with_clip_rect(callout.intersect(clip)),
                            pos2(left + inset, callout.center().y), Align2::LEFT_CENTER,
                            &detail, warning, SpPalette::HIGH_EMPHASIS);
                        y = callout.bottom() + 10.0 * s;

                        let cancel_id = Id::unique(("bp-manage-clean-cancel", id));
                        bp.preferred = Some(cancel_id);
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            cancel_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                        let cancel_label = t!("Cancel");
                        let confirm_label = t!("Confirm cleanup");
                        let (cancel_rect, confirm_rect, cancel_text, confirm_text) =
                            installed_review_controls(ui.painter(), left, y, width, s, cancel_label, confirm_label);
                        let cleanup_scope_tag = match plan.scope {
                            local::manage::CleanupScope::ShaderCache => 0u8,
                            local::manage::CleanupScope::CompatPrefix => 1u8,
                        };
                        let review_scope = (fresh && i18n::language().code() == locale).then(|| {
                            copy_key.with(("cleanup-review", cleanup_scope_tag, plan.total_bytes, plan.total_files, &plan.root, locale))
                        });
                        let cancel_hit = installed_review_button(ui, &mut bp.focus, cancel_id,
                            cancel_rect, clip, icons::X, cancel_label, SpButtonKind::Neutral,
                            cancel_text.as_ref(), review_scope, s);
                        let confirm_hit = installed_review_button(ui, &mut bp.focus,
                            Id::unique(("bp-manage-clean-confirm", id)), confirm_rect, clip,
                            icons::TRASH, confirm_label, if cleanup_locked || plan.targets.is_empty() {
                                SpButtonKind::Neutral
                            } else {
                                SpButtonKind::Danger
                            }, confirm_text.as_ref(), review_scope, s);
                        if cancel_hit && fresh {
                            bp.manage.cancel_inline_confirm(&mut bp.focus);
                            pending_focus = Some(match plan.scope {
                                local::manage::CleanupScope::ShaderCache => shader_id,
                                local::manage::CleanupScope::CompatPrefix => compat_id,
                            });
                            ui.ctx().request_repaint();
                        } else if confirm_hit && fresh {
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
                    let uninstall_block = if bp.manage.cleanup_plan.is_some() {
                        Some(t!("Busy"))
                    } else if uninstall_locked {
                        Some(if !copy_live {
                            disk_reason.unwrap_or_else(|| t!("Unknown"))
                        } else if running {
                            t!("Close the game first.")
                        } else if snap.uninstalling {
                            t!("Uninstalling…")
                        } else if scan_blocked {
                            scan_reason
                        } else if busy {
                            work_reason.unwrap_or_else(|| t!("Busy"))
                        } else {
                            t!("Unavailable")
                        })
                    } else {
                        None
                    };
                    if uninstall_block.is_none() {
                        manage::apply_uninstall_focus(
                            &mut pending_focus,
                            uninst_id,
                            &mut bp.preferred,
                            &mut bp.focus.current,
                        );
                    }
                    let caption = if snap.uninstalling {
                        t!("Uninstalling…")
                    } else {
                        t!("Uninstall")
                    };
                    let uninst_act = draw_action_styled(
                        ui, &mut bp.focus, &mut y, uninst_id,
                        t!("Uninstall"), caption, uninstall_block, true,
                    ).0;
                    if uninst_act && fresh && bp.manage.cleanup_plan.is_none() {
                        manage::remember_review_row(bp, f.app.state.steam_id, id, uninst_id);
                        bp.manage.confirm_uninstall = true;
                        pending_focus = Some(cancel_id);
                        ui.ctx().request_repaint();
                    }
                }
            if ui.ctx().current_pass_index() == 0 {
                if !matches!(next_panel.as_ref(), Some(FilePanel::Manage)) || bp.manage.cleanup_plan.is_some() {
                    observe_browse(ui.ctx(), browse_key, None, f.now);
                }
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
                        let move_libraries = (!cfg!(all(target_os = "linux", target_arch = "aarch64"))
                            && !matches!(&panel, FilePanel::Manage)).then_some(move_libraries);
                        let presentation = panel_presentation;
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        let presentation = if matches!(&panel, FilePanel::Review(_)) {
                            review_presentation
                        } else {
                            presentation
                        };
                        d.insert_temp(panel_key, PanelVisit { copy, panel, frame, move_libraries,
                            presentation });
                    } else {
                        d.remove::<PanelVisit>(panel_key);
                        d.remove::<InstalledBackReceipt>(back_key);
                    }
                });
            }
            } else {
                observe_browse(ui.ctx(), browse_key, None, f.now);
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
                let evidence = properties_published_copy(&f.app.local, scan_revision, id, None, scan_state);
                let absent = evidence == PropertiesCopyEvidence::Absent;
                let status = evidence.fallback();
                if odin_body {
                    paint_properties_card_info(
                        ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                        clip, t!("Installed Files"), status, s,
                    );
                    y += card_single_h + 8.0 * s;
                } else {
                    primitives::sp_row_info(
                        ui.painter(),
                        Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                        t!("Installed Files"),
                        status,
                        s,
                    );
                    y += row_h + 8.0 * s;
                }
                if !absent {
                    let row = Id::unique(("bp-installed-move-picker",id)).with("rescan");
                    let allowed = property_view_clear(bp,ui,id,false) && !f.app.demo && !f.app.exiting
                        && f.app.state.steam_id != 0 && f.app.state.phase == client::state::Phase::LoggedIn
                        && !op_busy && transfer_state != manage::PropertiesTransferState::Recovery
                        && !launch_pending && !running && !retired && !old;
                    if allowed && pending_focus.is_none() { bp.preferred = Some(row); }
                    let rect = Rect::from_min_size(pos2(left,y),vec2(width,if odin_body{card_detail_h}else{row_h}));
                    let target = if odin_body { rect } else {
                        Rect::from_center_size(rect.center(),vec2(rect.width().max(paint::MIN_HIT_TARGET_PX),
                            rect.height().max(paint::MIN_HIT_TARGET_PX)))
                    };
                    let scope = allowed.then(||scan_scope.with((scan_revision,scan_state)));
                    let witness = begin_complete_property_row(ui,&mut bp.focus,row,target,clip,scope);
                    let scan_title = if scan_state == InstalledScanState::Unconfirmed {
                        t!("Not confirmed")
                    } else { t!("Rescan libraries") };
                    let rescan_block = if running {
                        t!("Available when no game is running")
                    } else if let Some(reason) = work_reason {
                        reason
                    } else if f.app.state.steam_id == 0 || f.app.state.phase != client::state::Phase::LoggedIn {
                        t!("Sign in")
                    } else {
                        t!("Unavailable")
                    };
                    let activated = if !allowed {
                        paint_locked_property_button(ui,&mut bp.focus,row,rect,clip,scan_title,
                            scan_caption,rescan_block,odin_body,s);
                        false
                    } else if odin_body {
                        paint_properties_card_action(ui,&mut bp.focus,row,rect,clip,scan_title,
                            None,Some(scan_caption),false,s)
                    } else {
                        primitives::sp_row_action(ui,&mut bp.focus,row,rect,clip,scan_title,
                            None,Some(scan_caption),false,s).activated
                    };
                    if witness.accept(ui,row,activated)
                        && queue_installed_scan(&*f.app,ui.ctx(),f.actions,f.now)
                    {
                        bp.focus.pause_frame();
                        ui.ctx().request_repaint();
                    }
                    y += rect.height()+if odin_body{card_gap}else{0.0};
                } else if [bp.focus.current,pending_focus].contains(&Some(Id::unique(("bp-installed-move-picker",id)).with("rescan"))) {
                    restore_installed_root(bp,&mut pending_focus,GamePropertiesTab::InstalledFiles.id());
                }
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if absent && !op_busy && transfer_state != manage::PropertiesTransferState::Recovery
                    && !launch_pending && manage::install_entry(bp, ui, f, id, &mut y, width) {
                    f.view = orig_view;
                    f.pad = orig_pad;
                    f.s = orig_s;
                    return (y - top).max(orig_view.height());
                }
            }
}
