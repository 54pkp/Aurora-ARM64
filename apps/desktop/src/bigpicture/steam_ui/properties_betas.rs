{
    // Included only by GamePropertiesTab::Betas. The parent keeps the existing
    // public version/installation permissions. This volatile editor never
    // chooses a branch, applies an install, or persists a private code.
    use egui::StrokeKind;
    use super::super::osk::{OskInput, OskState, OverlayAction};
    use std::{
        sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}},
        time::{Duration, Instant},
    };
    use tokio::sync::oneshot::{Receiver, error::TryRecvError};

    const CODE_LIMIT: usize = 256;
    const DRAFT_TTL: Duration = Duration::from_secs(60);
    const RECEIPT_TTL: Duration = Duration::from_secs(18);
    static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

    type Scope = (model::SteamId, u64, model::AppId, u64, u64);
    struct Code {
        bytes: [u8; CODE_LIMIT],
        used: usize,
    }
    impl Code {
        fn new() -> Self { Self { bytes: [0; CODE_LIMIT], used: 0 } }
        fn clear(&mut self) {
            self.bytes.fill(0);
            self.used = 0;
        }
        fn push(&mut self, c: char) {
            if c.is_control() || self.used + c.len_utf8() > CODE_LIMIT {
                return;
            }
            let end = self.used + c.len_utf8();
            c.encode_utf8(&mut self.bytes[self.used..end]);
            self.used = end;
        }
        fn backspace(&mut self) {
            if self.used == 0 { return; }
            let mut start = self.used - 1;
            while start > 0 && self.bytes[start] & 0xc0 == 0x80 { start -= 1; }
            self.bytes[start..self.used].fill(0);
            self.used = start;
        }
        fn masked(&self) -> String {
            "•".repeat(self.bytes[..self.used].iter().filter(|b| **b & 0xc0 != 0x80).count())
        }
        fn take_for_explicit_check(&mut self) -> String {
            let text = std::str::from_utf8(&self.bytes[..self.used]).expect("code UTF-8 invariant").to_owned();
            self.clear();
            text
        }
    }
    impl Drop for Code { fn drop(&mut self) { self.clear(); } }

    fn local(en: &'static str, zh: &'static str) -> &'static str {
        if i18n::language() == i18n::Lang::SimplifiedChinese { zh } else { en }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Note { Checking, Granted, Rejected, Unavailable, TimedOut, Changed, Invalid, Expired }
    impl Note {
        fn label(self) -> String {
            use i18n::Lang;
            let lang = i18n::language();
            let official = match self {
                Self::Granted => Some(("#AppProperties_Beta_AccessCodeSuccess", "Success! Beta unlocked.")),
                Self::Rejected => Some(("#AppProperties_Beta_AccessCodeInvalid", "Beta access code invalid")),
                _ => None,
            };
            if let Some((token, fallback)) = official {
                return i18n::steam_loc_for_lang(lang, token, fallback);
            }
            // These transaction states have no equivalent official Beta token.
            // Keep the fallback copy in this scoped feature until catalogs can be edited.
            let (en, zh, ru, fr, es) = match self {
                Self::Checking => ("Checking access code…", "正在检查访问代码…", "Проверяем код доступа…", "Vérification du code d’accès…", "Comprobando el código de acceso…"),
                Self::Unavailable => ("Could not check the code. Try again when online.", "暂时无法检查代码。请联网后重试。", "Не удалось проверить код. Повторите попытку в сети.", "Impossible de vérifier le code. Réessayez en ligne.", "No se pudo comprobar el código. Vuelve a intentarlo en línea."),
                Self::TimedOut => ("The check timed out. Enter the code again.", "检查超时。请重新输入代码。", "Время проверки истекло. Введите код снова.", "La vérification a expiré. Saisissez de nouveau le code.", "Se agotó el tiempo de espera. Vuelve a introducir el código."),
                Self::Changed => ("Steam session changed. Enter the code again.", "Steam 会话已变更。请重新输入代码。", "Сеанс Steam изменился. Введите код снова.", "La session Steam a changé. Saisissez de nouveau le code.", "La sesión de Steam cambió. Vuelve a introducir el código."),
                Self::Invalid => ("Could not verify the reply. Enter the code again.", "无法核验回执。请重新输入代码。", "Не удалось проверить ответ. Введите код снова.", "Impossible de vérifier la réponse. Saisissez de nouveau le code.", "No se pudo verificar la respuesta. Vuelve a introducir el código."),
                Self::Expired => ("Draft expired. Enter the code again.", "草稿已过期。请重新输入代码。", "Срок черновика истёк. Введите код снова.", "Le brouillon a expiré. Saisissez de nouveau le code.", "El borrador caducó. Vuelve a introducir el código."),
                Self::Granted | Self::Rejected => unreachable!(),
            };
            match lang {
                Lang::English => en,
                Lang::SimplifiedChinese => zh,
                Lang::Russian => ru,
                Lang::French => fr,
                Lang::Spanish => es,
            }.to_owned()
        }
    }

    struct Grant {
        request: u64,
        names: Vec<String>,
    }
    struct Pending {
        request: u64,
        deadline: Instant,
        recv: Receiver<client::AppBetaReceipt>,
    }
    struct Visit {
        scope: Scope,
        last_pass: u64,
        last_frame: u64,
        draft: Code,
        draft_until: Option<Instant>,
        keyboard: Option<OskState>,
        keyboard_opened: u64,
        changed_frame: u64,
        pending: Option<Pending>,
        grant: Option<Grant>,
        last_request: Option<u64>,
        note: Option<Note>,
    }
    impl Visit {
        fn new(scope: Scope, pass: u64, frame: u64) -> Self {
            Self {
                scope, last_pass: pass, last_frame: frame, draft: Code::new(),
                draft_until: None, keyboard: None, keyboard_opened: frame,
                changed_frame: frame, pending: None, grant: None,
                last_request: None, note: None,
            }
        }
        fn granted_names(&self) -> &[String] {
            self.grant.as_ref()
                .filter(|grant| Some(grant.request) == self.last_request)
                .map_or(&[], |grant| grant.names.as_slice())
        }

        fn start_edit(&mut self, frame: u64, now: Instant) {
            let mut keyboard = OskState::local_draft();
            keyboard.allow_pinyin(false);
            keyboard.discard_presses();
            self.keyboard = Some(keyboard);
            self.keyboard_opened = frame;
            self.changed_frame = frame;
            self.draft_until = Some(now + DRAFT_TTL);
            self.note = None;
        }
        fn cancel_edit(&mut self, frame: u64) {
            self.keyboard = None;
            self.changed_frame = frame;
            self.draft.clear();
            self.draft_until = None;
        }
        fn can_send(&self, frame: u64) -> bool {
            frame != self.changed_frame && self.keyboard.is_none()
                && self.pending.is_none() && self.draft.used > 0
        }
        fn send_check(&mut self, frame: u64, now: Instant,
            dispatch: impl FnOnce(Scope, u64, String) -> Option<Receiver<client::AppBetaReceipt>>,
        ) {
            if !self.can_send(frame) { return; }
            // A new explicit check supersedes the previous proof even if
            // dispatch fails. Neither proof nor its name is an install ticket.
            self.grant = None;
            self.last_request = None;
            let Ok(request) = NEXT_REQUEST.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
                |id| id.checked_add(1)) else {
                self.cancel_edit(frame);
                self.note = Some(Note::Unavailable);
                return;
            };
            self.last_request = Some(request);
            let text = self.draft.take_for_explicit_check();
            self.draft_until = None;
            self.changed_frame = frame;
            self.pending = dispatch(self.scope, request, text)
                .map(|recv| Pending { request, deadline: now + RECEIPT_TTL, recv });
            self.note = Some(if self.pending.is_some() { Note::Checking } else { Note::Unavailable });
        }
        fn observe(&mut self, now: Instant, frame: u64) {
            use client::AppBetaResult as R;
            if self.draft_until.is_some_and(|due| now >= due) {
                self.cancel_edit(frame);
                self.note = Some(Note::Expired);
            }
            let Some(pending) = &mut self.pending else { return; };
            self.note = Some(if now >= pending.deadline {
                Note::TimedOut
            } else {
                match pending.recv.try_recv() {
                    Ok(r) if (r.owner, r.epoch, r.app_id, r.request_id)
                        == (self.scope.0, self.scope.1, self.scope.2, pending.request) =>
                    {
                        match r.result {
                            R::Granted(names) if !names.is_empty()
                                && self.last_request == Some(pending.request) => {
                                    self.grant = Some(Grant { request: pending.request, names });
                                    Note::Granted
                                }
                            R::Granted(_) => Note::Invalid,
                            R::Rejected => Note::Rejected,
                            R::Unavailable => Note::Unavailable,
                            R::TimedOut => Note::TimedOut,
                            R::SessionChanged => Note::Changed,
                            R::InvalidResponse => Note::Invalid,
                        }
                    }
                    // Do not resurrect a retired request or reuse its code.
                    Ok(_) => Note::Invalid,
                    Err(TryRecvError::Closed) => Note::Unavailable,
                    Err(TryRecvError::Empty) => return,
                }
            });
            self.pending = None;
            self.changed_frame = frame;
        }
    }

    fn track_visit(slot: &mut Option<Visit>, scope: Option<Scope>, pass: u64, frame: u64, now: Instant) {
        if slot.as_ref().is_some_and(|old| Some(old.scope) != scope
            || frame > old.last_frame.saturating_add(1))
        {
            *slot = None;
        }
        if let Some(scope) = scope {
            let visit = slot.get_or_insert_with(|| Visit::new(scope, pass, frame));
            visit.last_pass = pass;
            visit.last_frame = frame;
            visit.observe(now, frame);
        }
    }
    fn has_exact_base_manifest(depots: &[model::DepotInfo], branch: &str) -> bool {
        depots.iter().any(|depot| {
            depot.dlc_app.is_none() && !depot.shared_install && !depot.low_violence
                && depot.is_global_realm()
                // DepotInfo::manifest falls back to public. That fallback
                // alone cannot prove that a branch-switch target exists.
                && depot.manifests.iter().any(|(name, gid, _)| name == branch && *gid != 0)
        })
    }

    fn retire_unpainted(slot: &mut Option<Visit>, pass: u64, focused: bool) {
        if !focused || slot.as_ref().is_some_and(|visit| visit.last_pass != pass) {
            *slot = None;
        }
    }
    // This source is an included block expression. Test builds exercise the
    // same transaction once when a fixture draws Betas. Only synthetic receipts.
    #[cfg(test)]
    {
        static FIXTURES: std::sync::Once = std::sync::Once::new();
        FIXTURES.call_once(|| {
            use client::AppBetaResult as R;
            let mut depot = model::DepotInfo {
                manifests: vec![("public".to_owned(), 10, 0), ("branch".to_owned(), 0, 20)],
                ..Default::default()
            };
            assert!(!has_exact_base_manifest(std::slice::from_ref(&depot), "branch"));
            assert!(has_exact_base_manifest(std::slice::from_ref(&depot), "public"));
            depot.manifests[1].1 = 11;
            assert!(has_exact_base_manifest(std::slice::from_ref(&depot), "branch"));
            depot.dlc_app = Some(63);
            assert!(!has_exact_base_manifest(&[depot], "branch"));

            let scope: Scope = (1, 2, 3, 4, 5);
            let now = Instant::now();
            let mut v = Visit::new(scope, 0, 0);
            for ch in "fakeé".chars() { v.draft.push(ch); }
            assert_eq!(v.draft.masked(), "•••••");
            v.draft.backspace();
            assert_eq!(v.draft.masked(), "••••");
            assert!(!v.can_send(0));
            let (tx, rx) = tokio::sync::oneshot::channel();
            v.send_check(1, now, |sc, request, text| {
                assert_eq!(sc, scope);
                assert_ne!(request, 0);
                assert_eq!(text, "fake");
                Some(rx)
            });
            assert!(v.draft.bytes.iter().all(|byte| *byte == 0));
            assert_eq!(v.note, Some(Note::Checking));
            v.send_check(2, now, |_, _, _| panic!("duplicate in-flight check"));
            let receipt = |visit: &Visit, epoch, result| client::AppBetaReceipt {
                owner: scope.0, epoch, app_id: scope.2,
                request_id: visit.pending.as_ref().unwrap().request, result,
            };
            tx.send(receipt(&v, scope.1, R::Rejected)).unwrap();
            v.observe(now, 2);
            assert_eq!(v.note, Some(Note::Rejected));
            v.send_check(3, now, |_, _, _| panic!("retry without fresh draft"));
            for (frame, bad, expected) in [(4, true, Note::Invalid), (6, false, Note::Granted)] {
                v.draft.push('x');
                let (tx, rx) = tokio::sync::oneshot::channel();
                v.send_check(frame, now, |_, _, _| Some(rx));
                tx.send(receipt(&v, scope.1 + if bad { 1 } else { 0 }, R::Granted(vec!["synthetic".into()]))).unwrap();
                v.observe(now, frame + 1);
                assert_eq!(v.note, Some(expected));
                assert_eq!(v.granted_names().len(), usize::from(!bad));
                if !bad {
                    assert_eq!(v.granted_names(), ["synthetic"]);
                }
            }
            v.draft.push('x');
            let (tx, rx) = tokio::sync::oneshot::channel();
            v.send_check(8, now, |_, _, _| Some(rx));
            assert!(v.granted_names().is_empty());
            drop(tx);
            v.observe(now, 9);
            assert_eq!(v.note, Some(Note::Unavailable));
            v.draft.push('x');
            v.send_check(9, now, |_, _, _| panic!("same-frame retry"));
            let (sender, receiver) = tokio::sync::oneshot::channel();
            v.send_check(10, now, |_, _, _| Some(receiver));
            let mut stale = receipt(&v, scope.1, R::Granted(vec!["wrong-request".into()]));
            stale.request_id += 1;
            sender.send(stale).unwrap();
            v.observe(now, 11);
            assert_eq!(v.note, Some(Note::Invalid));
            assert!(v.granted_names().is_empty());
            v.draft.push('x');
            let (tx, rx) = tokio::sync::oneshot::channel();
            v.send_check(12, now, |_, _, _| Some(rx));
            let late = receipt(&v, scope.1, R::Granted(vec!["late".into()]));
            let mut slot = Some(v);
            retire_unpainted(&mut slot, 1, true);
            assert!(slot.is_none());
            assert!(tx.send(late).is_err());
            track_visit(&mut slot, Some(scope), 2, 13, now);
            let v = slot.as_mut().unwrap();
            v.draft.push('x');
            v.draft_until = Some(now);
            v.observe(now, 14);
            assert_eq!(v.note, Some(Note::Expired));
            assert!(v.draft.bytes.iter().all(|byte| *byte == 0));
            v.draft.push('x');
            let other = (scope.0, scope.1 + 1, scope.2, scope.3, scope.4);
            track_visit(&mut slot, Some(other), 3, 14, now);
            assert_eq!(slot.as_ref().unwrap().draft.used, 0);
            assert!(slot.as_ref().unwrap().granted_names().is_empty());
            let v = slot.as_mut().unwrap();
            v.draft.push('x');
            let (_tx, rx) = tokio::sync::oneshot::channel();
            v.send_check(15, now, |_, _, _| Some(rx));
            v.observe(now + RECEIPT_TTL, 16);
            assert_eq!(v.note, Some(Note::TimedOut));
            track_visit(&mut slot, None, 4, 16, now);
            assert!(slot.is_none());
        });
    }

    type Volatile = Arc<Mutex<Option<Visit>>>;
    let pass = ui.ctx().cumulative_pass_nr();
    let frame = ui.ctx().cumulative_frame_nr();
    let now = Instant::now();
    let state = &f.app.state;
    let blocked_by_game = op_busy || running || launch_pending || state.launching == Some(id);
    let private_scope = properties_owner
        .filter(|&owner| owner == state.steam_id && state.launch_epoch != 0
            && state.online() && state.phase == client::state::Phase::LoggedIn
            && property_view_clear(bp, ui, id, has_inline_confirm)
            && !bp.in_game() && !blocked_by_game && !f.app.exiting)
        .map(|owner| (owner, state.launch_epoch, id, bp.page_since.to_bits(), bp.page_focus_epoch));
    let viewport_id = ui.ctx().viewport_id();
    let volatile_key = Id::new(("w13-private-beta-volatile", viewport_id));
    let install_hook_key = volatile_key.with("retire-hook");
    let (volatile, install_hook) = ui.ctx().data_mut(|d| {
        let volatile = d.get_temp::<Volatile>(volatile_key)
            .unwrap_or_else(|| {
                let volatile = Volatile::default();
                d.insert_temp(volatile_key, volatile.clone());
                volatile
            });
        let install = !d.get_temp::<bool>(install_hook_key).unwrap_or(false);
        if install { d.insert_temp(install_hook_key, true); }
        (volatile, install)
    });
    if install_hook {
        // Root hotkeys run before the property arm: Q/E/[ ] would otherwise
        // change tabs while a physical keyboard is typing the private code.
        // Preserve text events and genuine global/menu/Back controls. Only a
        // continuously painted, focused editor may claim the mapped keys.
        ui.ctx().on_begin_pass("w13-private-beta-typing", Arc::new(move |begin| {
            let ctx = begin.ctx();
            if ctx.viewport_id() != viewport_id || !super::super::handoff::focused(ctx) {
                return;
            }
            let owns = ctx.data(|d| d.get_temp::<Volatile>(volatile_key)).is_some_and(|state| {
                let slot = state.lock().unwrap_or_else(|e| e.into_inner());
                let frame = ctx.cumulative_frame_nr();
                slot.as_ref().is_some_and(|v| v.keyboard.is_some()
                    && frame <= v.last_frame.saturating_add(1))
            });
            if owns {
                let typing = super::super::input::key_map(true);
                let auxiliary = super::super::input::key_map(false);
                ctx.input_mut(|i| i.events.retain(|event| {
                    !matches!(event, egui::Event::Key { key, .. }
                        if auxiliary.iter().any(|(k, _)| k == key)
                            && !typing.iter().any(|(k, _)| k == key))
                }));
                // Enter is handled as an editor-only Done by the local
                // overlay below; translate into a private non-text edge.
                let editor_enter = ctx.input_mut(|i| {
                    let mut accepted = false;
                    i.events.retain(|event| {
                        if let egui::Event::Key { key: egui::Key::Enter, pressed, repeat, modifiers, .. } = event {
                            accepted |= *pressed && !*repeat && modifiers.is_none();
                            false
                        } else {
                            true
                        }
                    });
                    accepted
                });
                if editor_enter {
                    let pass = ctx.cumulative_pass_nr();
                    ctx.data_mut(|d| d.insert_temp(volatile_key.with("enter"), pass));
                }
            }
        }));
        ui.ctx().on_end_pass("w13-private-beta-retire", Arc::new(move |end| {
            let ctx = end.ctx();
            if ctx.viewport_id() != viewport_id || ctx.will_discard() { return; }
            if let Some(volatile) = ctx.data(|d| d.get_temp::<Volatile>(volatile_key)) {
                let pass = ctx.cumulative_pass_nr();
                let mut slot = volatile.lock().unwrap_or_else(|e| e.into_inner());
                retire_unpainted(&mut slot, pass, super::super::handoff::focused(ctx));
            }
        }));
    }
    let mut private = volatile.lock().unwrap_or_else(|e| e.into_inner());
    let was_pending = private.as_ref().is_some_and(|visit| visit.pending.is_some());
    track_visit(&mut private, private_scope, pass, frame, now);
    // Drain the foreground controller edge before any public branch/button can
    // see it while the scoped local keyboard owns input.
    let editor_open = private.as_ref().is_some_and(|visit| visit.keyboard.is_some());
    let private_blocks_mutation = editor_open || private.as_ref().is_some_and(|visit|
        visit.pending.is_some() || visit.changed_frame == frame);
    let public_switch_allowed = !private_blocks_mutation && !snap.dlc_pending
        && bp.manage.dlc_plan.is_none();
    let (editor_dir, editor_confirm) = take_private_beta_edges(ui.ctx(), private_scope);
    if editor_open { bp.focus.take_press(); }

            if wide_fields.is_none() && !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Game Versions & Betas"), s);
                y = hdr.bottom() + 4.0 * s;
            }

            if let Some(o) = &owned {
                let installed_branch =
                    crate::builtin::library::display_branch("", &bp.manage.installed_build.1);
                let chosen =
                    crate::builtin::library::display_branch(&snap.branch, installed_branch);
                let mut public_branches = manage::version_rows(&o.branches, installed_branch, chosen);
                sort_public_versions(&mut public_branches);
                if public_branches.is_empty() {
                    if odin_body {
                        paint_properties_card_info(
                            ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                            clip, t!("Versions & betas"), t!("None (default version)"), s,
                        );
                        y += card_single_h + card_gap;
                    } else {
                        primitives::sp_row_info(
                            ui.painter(),
                            Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                            t!("Versions & betas"),
                            t!("None (default version)"),
                            s,
                        );
                        y += row_h;
                    }
                } else {
                    let switch = (chosen != installed_branch && has_exact_base_manifest(&o.depots, chosen))
                        .then(|| {
                            manage::switch_id(id, &bp.manage.installed_build, chosen, &public_branches)
                        })
                        .flatten();
                    let installed_branch = installed_branch.to_owned();
                    let chosen = chosen.to_owned();
                    let mut picked = false;
                    if let Some(fields) = wide_fields {
                        wide_version_header(ui, clip, left, width, fields);
                        y = fields.versions_start();
                    }
                    for (index, &branch) in public_branches.iter().enumerate() {
                        let label = if branch.name == "public" {
                            t!("None (default version)").to_string()
                        } else if !branch.description.is_empty() {
                            format!("{} · {}", branch.name, branch.description)
                        } else {
                            branch.name.clone()
                        };
                        let selected = chosen == branch.name;
                        let status = if installed.is_some()
                            && bp.manage.installed_build.0 != 0
                            && branch.name == installed_branch
                        {
                            Some(t!("Installed"))
                        } else if selected {
                            Some(t!("Selected"))
                        } else {
                            None
                        };
                        let branch_id = Id::unique(("bp-manage-beta", id, &branch.name));
                        let height = wide_fields.map_or(if odin_body { card_detail_h } else { row_h }, |fields| fields.version_height(index, hit_floor));
                        let rect = Rect::from_min_size(pos2(left, y), vec2(width, height));
                        let activated = if let Some(fields) = wide_fields {
                            wide_version_row(ui, &mut bp.focus, branch_id, rect, clip, branch,
                                status, selected, index, fields.unit)
                        } else if odin_body {
                            paint_properties_card_action(ui, &mut bp.focus, branch_id, rect,
                                clip, &label, None, status, false, s)
                        } else {
                            primitives::sp_row_action(ui, &mut bp.focus, branch_id, rect,
                                clip, &label, None, status, false, s).activated
                        };
                        if !private_blocks_mutation && activated
                            && !picked
                            && (!client::STANDALONE_ARM || (!bp.focus.moved && !bp.launch_dialog))
                        {
                            picked = true;
                            let target = branch.name.clone();
                            with_library(f.app, f.actions, |lib, _| lib.set_game_branch(id, target));
                        }
                        y += height + if wide_fields.is_none() && odin_body { card_gap } else { 0.0 };
                    }

                    if let (Some(g), Some(switch)) = (&installed, switch) {
                        let switch_btn_id = switch.with((&g.library, &g.install_dir));
                        let preview_active = bp.manage.beta_preview.as_ref().is_some_and(|p| {
                            p.app_id == id
                                && p.to_branch == chosen
                                && p.target_path == g.install_dir
                        });
                        let beta_label = if defer_copy {
                            t!("Busy")
                        } else if offline_apply {
                            t!("Go online to apply changes")
                        } else {
                            t!("Switch now")
                        };

                        y += 10.0 * s;
                        if preview_active {
                            let preview = bp.manage.beta_preview.clone().unwrap();
                            let detail = format!(
                                "{} · {} (#{}) → {} (#{}) · {}: {} · {}",
                                t!("Confirm branch switch (preview)"),
                                preview.from_branch,
                                preview.from_build,
                                preview.to_branch,
                                preview.to_build,
                                t!("Target path"),
                                preview.target_path.display(),
                                t!("Cancel touches zero files. Switching branches never touches saves, shared runtimes, or other games.")
                            );
                            let callout = Rect::from_min_size(pos2(left, y), vec2(width, 76.0 * s));
                            primitives::sp_warning_callout(ui.painter(), callout, &detail, false, s);
                            y = callout.bottom() + 10.0 * s;

                            let cancel_id = Id::unique(("bp-manage-beta-cancel", id));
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
                                switch.with((&g.library, &g.install_dir, "confirm")),
                                confirm_rect,
                                clip,
                                Some(icons::DOWNLOAD),
                                beta_label,
                                if defer_copy || offline_apply {
                                    SpButtonKind::Neutral
                                } else {
                                    SpButtonKind::InstallBlue
                                },
                                None,
                                s,
                            );
                            if !private_blocks_mutation && cancel_hit.activated {
                                bp.manage.cancel_inline_confirm(&mut bp.focus);
                                pending_focus = Some(switch_btn_id);
                                ui.ctx().request_repaint();
                            } else if public_switch_allowed && confirm_hit.activated {
                                if defer_copy {
                                    manage::notify_locked(bp, f, manage::busy_message());
                                } else if offline_apply {
                                    manage::notify_locked(bp, f, t!("Go online to apply changes"));
                                } else if !picked
                                    && (!client::STANDALONE_ARM
                                        || (!bp.focus.moved && !bp.launch_dialog))
                                {
                                    bp.manage.beta_preview = None;
                                    // Re-match the public preview against live metadata
                                    // before queueing. The private grant cannot create it.
                                    if manage::build_beta_switch_preview(
                                        id, o, &installed_branch, bp.manage.installed_build.0,
                                        &chosen, g, &bp.manage.installed_depots,
                                    ).as_ref() == Some(&preview)
                                    {
                                        let lib_path = g.library.clone();
                                        with_library(f.app, f.actions, |lib, cx| {
                                            lib.apply_game_changes(cx, id, lib_path)
                                        });
                                    }
                                }
                            }
                            y = confirm_rect.bottom() + 14.0 * s;
                        } else {
                            manage::apply_uninstall_focus(
                                &mut pending_focus,
                                switch_btn_id,
                                &mut bp.preferred,
                                &mut bp.focus.current,
                            );
                            let btn_rect = Rect::from_min_size(
                                pos2(left, y),
                                vec2(width.min(280.0 * s), paint::row_height(48.0, s)),
                            );
                            if primitives::sp_button(
                                ui,
                                &mut bp.focus,
                                switch_btn_id,
                                btn_rect,
                                clip,
                                Some(icons::DOWNLOAD),
                                beta_label,
                                if defer_copy || offline_apply {
                                    SpButtonKind::Neutral
                                } else {
                                    SpButtonKind::InstallBlue
                                },
                                None,
                                s,
                            )
                            .activated
                            && public_switch_allowed
                            {
                                if defer_copy {
                                    manage::notify_locked(bp, f, manage::busy_message());
                                } else if offline_apply {
                                    manage::notify_locked(bp, f, t!("Go online to apply changes"));
                                } else if !picked
                                    && (!client::STANDALONE_ARM
                                        || (!bp.focus.moved && !bp.launch_dialog))
                                {
                                    bp.manage.beta_preview = manage::build_beta_switch_preview(
                                        id,
                                        o,
                                        &installed_branch,
                                        bp.manage.installed_build.0,
                                        &chosen,
                                        g,
                                        &bp.manage.installed_depots,
                                    );
                                    if bp.manage.beta_preview.is_some() {
                                        pending_focus =
                                            Some(Id::unique(("bp-manage-beta-cancel", id)));
                                        ui.ctx().request_repaint();
                                    }
                                }
                            }
                            y = btn_rect.bottom() + 14.0 * s;
                        }
                    }
                }
            } else if odin_body {
                paint_properties_card_info(
                    ui, Rect::from_min_size(pos2(left, y), vec2(width, card_single_h)),
                    clip, t!("Versions & betas"), t!("None (default version)"), s,
                );
                y += card_single_h + card_gap;
            } else {
                primitives::sp_row_info(
                    ui.painter(),
                    Rect::from_min_size(pos2(left, y), vec2(width, row_h)),
                    t!("Versions & betas"),
                    t!("None (default version)"),
                    s,
                );
                y += row_h;
            }

    // Official public reference: table followed by a label/help pair, then
    // a 40 CSS-pixel field, 10 gap and 160-wide secondary button. Stack only
    // when the full field and trailing action cannot coexist on narrow panes.
    let unit = wide_fields.map_or(s, |fields| fields.unit);
    let painter = ui.painter().with_clip_rect(clip);
    if steam_launcher && id != 0 && owned.as_ref().is_some_and(|game| !game.is_dlc()) {
        y += 20.0 * unit;
        let title = i18n::steam_loc_or("#AppProperties_Beta_Private", local("Private Versions", "私密版本"));
        let help = i18n::steam_loc_or("#AppProperties_Beta_AccessCode", local(
            "Enter access code to unlock a private game version or beta:", "输入访问代码以解锁私密游戏版本或测试版："));
        let check_label = i18n::steam_loc_or("#AppProperties_Beta_CheckCode", local("Check Code", "检查代码"));
        paint::line(&painter, pos2(left, y), Align2::LEFT_TOP, &title,
            w::font(14.0 * unit), SpPalette::HIGH_EMPHASIS, width);
        y += 21.0 * unit;
        paint::line(&painter, pos2(left, y), Align2::LEFT_TOP,
            &help,
            w::font(14.0 * unit), Color32::from_rgb(139, 146, 154), width);
        y += if width < 370.0 * unit { 42.0 * unit } else { 26.0 * unit };
        let h = (40.0 * unit).max(hit_floor);
        let gap = 10.0 * unit;
        let stacked = width < 310.0 * unit;
        let button_w = if stacked { width } else { 160.0 * unit };
        let field = Rect::from_min_size(pos2(left, y),
            vec2(if stacked { width } else { (width - button_w - gap).max(0.0) }, h));
        let check = Rect::from_min_size(
            if stacked { pos2(left, field.bottom() + gap) } else { pos2(field.right() + gap, y) },
            vec2(button_w, h),
        );
        let scope_focus = private_scope.map(|scope| Id::unique(("w13-private-beta", scope)));
        let field_id = scope_focus.unwrap_or(volatile_key).with("field");
        let check_id = scope_focus.unwrap_or(volatile_key).with("check");
        let inputs_allowed = !editor_open && !private_beta_input_fenced(ui.ctx()) && !blocked_by_game
            && ui.ctx().current_pass_index() == 0
            && !ui.ctx().will_discard() && !(f.lb || f.rb || f.lt || f.rt);
        let fully_visible = |r: Rect| primitives::rect_is_finite(r) && r.is_positive()
            && clip.contains(r.min) && clip.contains(r.max);
        if was_pending && private.as_ref().is_some_and(|v| v.pending.is_none())
            && bp.focus.current == Some(check_id)
        {
            bp.focus.current = Some(field_id);
            bp.preferred = Some(field_id);
        }
        let field_enabled = inputs_allowed && private.as_ref().is_some_and(|v| v.pending.is_none());
        let field_opened = if field_enabled {
            let hit = bp.focus.item(ui, field_id, field, clip, super::super::focus::Place::Page);
            hit.activated && fully_visible(field) && !bp.focus.moved
        } else {
            false
        };
        let editing = (editor_open && fully_visible(field) && ui.is_enabled()
            && super::super::handoff::focused(ui.ctx())) || field_opened;
        let field_focused = field_enabled && bp.focus.current == Some(field_id);
        let field_fill = if field_focused { Color32::from_rgb(61, 68, 79) }
            else { Color32::from_rgb(49, 51, 56) };
        painter.rect_filled(field, CornerRadius::same(2), field_fill);
        if field_focused {
            painter.rect_stroke(field, CornerRadius::same(2),
                Stroke::new(1.0, SpPalette::HIGH_EMPHASIS), StrokeKind::Inside);
            bp.focus.hide_ring();
        }
        if let Some(visit) = private.as_mut() {
            if editor_open && !editing {
                visit.cancel_edit(frame);
                retire_private_beta_back(ui.ctx());
                fence_private_beta_input(ui.ctx());
                discard_private_beta_events(ui.ctx());
            }
            if field_opened {
                visit.start_edit(frame, now);
                fence_private_beta_input(ui.ctx());
                discard_private_beta_events(ui.ctx());
            }
            if editing && visit.keyboard.is_some() {
                let scope = visit.scope;
                let weak = Arc::downgrade(&volatile);
                let check = weak.clone();
                publish_private_beta_back(ui.ctx(), PrivateBetaBackReceipt {
                    scope, frame, opener: field_id, viewport: viewport_id,
                    is_live: Arc::new(move |current_frame| {
                        let Some(live) = check.upgrade() else { return false; };
                        let slot = live.lock().unwrap_or_else(|err| err.into_inner());
                        slot.as_ref().is_some_and(|visit| visit.scope == scope && visit.keyboard.is_some()
                            && (visit.last_frame..=visit.last_frame.saturating_add(1)).contains(&current_frame)
                            && visit.draft_until.is_some_and(|until| Instant::now() < until))
                    }),
                    close: Arc::new(move |current_frame| {
                        let Some(live) = weak.upgrade() else { return false };
                        let mut slot = live.lock().unwrap_or_else(|err| err.into_inner());
                        let Some(visit) = slot.as_mut().filter(|visit| visit.scope == scope
                            && visit.keyboard.is_some()) else { return false };
                        visit.cancel_edit(current_frame);
                        true
                    }),
                });
            }
            if editing { bp.focus.current = Some(field_id); }
            let mask = visit.draft.masked();
            paint::line(&painter, pos2(field.left() + 10.0 * unit, field.center().y),
                Align2::LEFT_CENTER, &mask, w::font(16.0 * unit), SpPalette::HIGH_EMPHASIS,
                (field.width() - 20.0 * unit).max(0.0));
            if editing && frame != visit.keyboard_opened && ui.ctx().current_pass_index() == 0 {
                // We never publish copy/cut/paste or pass plaintext to an egui
                // text widget/undo stack. Enter closes the editor, never sends.
                let mut finish = ui.ctx().data(|d| d.get_temp::<u64>(volatile_key.with("enter"))) == Some(pass);
                let mut cancel = false;
                ui.ctx().input_mut(|input| input.events.retain_mut(|event| {
                    match event {
                        egui::Event::Text(text) => {
                            for ch in text.chars() { visit.draft.push(ch); }
                            std::mem::take(text).into_bytes().fill(0);
                            false
                        }
                        egui::Event::Paste(text) => {
                            std::mem::take(text).into_bytes().fill(0);
                            false
                        }
                        egui::Event::Copy | egui::Event::Cut | egui::Event::Ime(_) => false,
                        egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => {
                            visit.draft.backspace();
                            false
                        }
                        egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if modifiers.is_none() => { finish = true; false }
                        egui::Event::Key { key: egui::Key::Escape, pressed: true, repeat: false, .. } => {
                            cancel = true;
                            false
                        }
                        _ => true,
                    }
                }));
                if let Some(keyboard) = visit.keyboard.as_mut() {
                    keyboard.field_rect = Some(field);
                    keyboard.sync_target(field_id, &mask);
                    let actions = osk::draw_overlay(keyboard, ui, &f.t, unit, screen, f.now,
                        t!("Done"), OskInput { dir: editor_dir, confirm: editor_confirm && !finish && !cancel, ..Default::default() });
                    for action in actions {
                        match action {
                            OverlayAction::Char(ch) => visit.draft.push(ch),
                            OverlayAction::Backspace => visit.draft.backspace(),
                            OverlayAction::Submit => finish = true,
                            OverlayAction::Hide | OverlayAction::Escape => cancel = true,
                            _ => {}
                        }
                    }
                }
                if cancel {
                    visit.cancel_edit(frame);
                    finish_private_beta_editor_back(bp, ui.ctx(), field_id);
                } else if finish {
                    visit.keyboard = None;
                    retire_private_beta_back(ui.ctx());
                    fence_private_beta_input(ui.ctx());
                    discard_private_beta_events(ui.ctx());
                    visit.changed_frame = frame;
                    let target = if visit.draft.used > 0 { check_id } else { field_id };
                    bp.focus.current = Some(target);
                    bp.preferred = Some(target);
                    ui.ctx().request_repaint();
                }
            }
        }
        let check_focusable = private.as_ref().is_some_and(|v|
            v.keyboard.is_none() && v.pending.is_none() && v.draft.used > 0) && !blocked_by_game;
        let send_ready = inputs_allowed && !editing
            && private.as_ref().is_some_and(|visit| visit.can_send(frame));
        let requested = if check_focusable {
            let hit = primitives::sp_button(ui, &mut bp.focus, check_id, check, clip, None,
                &check_label, SpButtonKind::Neutral, None, unit);
            send_ready && hit.activated && fully_visible(check) && !bp.focus.moved
        } else {
            painter.rect_filled(check, CornerRadius::same(2), Color32::from_rgb(59, 62, 67));
            painter.text(check.center(), Align2::CENTER_CENTER, &check_label,
                w::font(16.0 * unit), Color32::from_rgb(139, 146, 154));
            false
        };
        if requested && let Some(visit) = private.as_mut() {
            visit.send_check(frame, now, |(owner, epoch, app_id, _, _), request, text| {
                f.app.client.try_check_app_beta(owner, epoch, app_id, request, text)
            });
        }
        y = check.bottom() + 14.0 * unit;
        let note = private.as_ref().and_then(|v| v.note).map(Note::label).or_else(|| {
            if blocked_by_game {
                Some(t!("Busy").to_owned())
            } else if private_scope.is_none() {
                Some(t!("Go online").to_owned())
            } else { None }
        });
        if let Some(note) = note {
            paint::line(&painter, pos2(left, y), Align2::LEFT_TOP, &note,
                w::font(14.0 * unit), SpPalette::HIGH_EMPHASIS, width);
            y += 24.0 * unit;
        }
        if let Some(visit) = private.as_ref() {
            let granted = visit.granted_names();
            if !granted.is_empty() {
                // Deliberately separate from the public version selector and
                // switch/manifest path. Grants only identify eligible versions.
                let unchanged = match i18n::language() {
                    i18n::Lang::English => "No installation changes were made.",
                    i18n::Lang::SimplifiedChinese => "未更改安装。",
                    i18n::Lang::Russian => "Установленные файлы не изменены.",
                    i18n::Lang::French => "Aucun fichier installé n’a été modifié.",
                    i18n::Lang::Spanish => "No se modificó la instalación.",
                };
                paint::line(&painter, pos2(left, y), Align2::LEFT_TOP, unchanged,
                    w::font(14.0 * unit), SpPalette::FIELD_LABEL, width);
                y += 24.0 * unit;
                for name in granted {
                    let row = Rect::from_min_size(pos2(left, y), vec2(width, 36.0 * unit));
                    painter.rect_filled(row, CornerRadius::same(2), SpPalette::GREYNEUTRAL_6);
                    paint::line(&painter, pos2(left + 12.0 * unit, row.center().y),
                        Align2::LEFT_CENTER, name, w::font(16.0 * unit),
                        SpPalette::HIGH_EMPHASIS, (width - 24.0 * unit).max(1.0));
                    y = row.bottom() + 4.0 * unit;
                }
            }
            if visit.pending.is_some() { ui.ctx().request_repaint_after(Duration::from_millis(100)); }
            if let Some(due) = visit.draft_until {
                ui.ctx().request_repaint_after(due.saturating_duration_since(now));
            }
            if field_opened { ui.ctx().request_repaint(); }
        }
    }
}
