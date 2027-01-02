{
    use self::properties_rail_profile::{
        BetaVersionStatus, beta_build_matches, beta_display_description, beta_expanded_layout, beta_has_hard_break,
        beta_leading_target, beta_restore_focus, beta_version_status,
    };

    // Included only by GamePropertiesTab::Betas. The parent keeps the existing
    // public version/installation permissions. The separate volatile private
    // editor never chooses a branch, applies an install, or persists a code.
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

    // Keep extractable application keys, with an immediate locale fallback
    // until the shared catalog lands. The official token (where one exists)
    // remains preferred over either of these application strings.
    fn beta_copy(
        lang: i18n::Lang, translated: &'static str, fallback: [&'static str; 5],
    ) -> &'static str {
        use i18n::Lang::*;
        if translated != fallback[0] {
            return translated;
        }
        fallback[match lang {
            English => 0, SimplifiedChinese => 1, Russian => 2, French => 3, Spanish => 4,
        }]
    }

    fn beta_review_changed_copy(lang: i18n::Lang) -> &'static str {
        beta_copy(lang, i18n::t!("Branch details changed. Review the switch again.", @lang lang), [
            "Branch details changed. Review the switch again.",
            "分支信息已变更，请重新审核切换。",
            "Данные ветки изменились. Проверьте переключение ещё раз.",
            "Les informations de la branche ont changé. Vérifiez à nouveau le changement.",
            "La información de la rama cambió. Revisa de nuevo el cambio.",
        ])
    }

    fn beta_choice_not_saved_copy(lang: i18n::Lang) -> &'static str {
        beta_copy(lang, i18n::t!("Branch choice: save unconfirmed.", @lang lang), [
            "Branch choice: save unconfirmed.",
            "未确认保存分支。",
            "Сохранение ветки не подтверждено.",
            "Enregistrement de la branche non confirmé.",
            "No se confirmó el guardado de la rama.",
        ])
    }

    fn beta_private_copy(lang: i18n::Lang) -> [String; 3] {
        let title = beta_copy(lang, i18n::t!("Private Versions", @lang lang), [
            "Private Versions", "私密版本", "Скрытые версии", "Versions privées", "Versiones privadas",
        ]);
        let help = beta_copy(lang, i18n::t!("Enter access code to unlock a private game version or beta:", @lang lang), [
            "Enter access code to unlock a private game version or beta:",
            "输入访问代码以解锁私密游戏版本或测试版：",
            "Введите код доступа, чтобы открыть скрытую или бета-версию игры:",
            "Saisissez le code d’accès pour déverrouiller une version privée ou bêta du jeu :",
            "Introduce el código de acceso para desbloquear una versión privada o beta del juego:",
        ]);
        let check = beta_copy(lang, i18n::t!("Check Code", @lang lang), [
            "Check Code", "检查代码", "Проверить код", "Vérifier le code", "Verificar código",
        ]);
        [
            i18n::steam_loc_for_lang(lang, "#AppProperties_Beta_Private", title),
            i18n::steam_loc_for_lang(lang, "#AppProperties_Beta_AccessCode", help),
            i18n::steam_loc_for_lang(lang, "#AppProperties_Beta_CheckCode", check),
        ]
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Note { Checking, Granted, Rejected, Unavailable, TimedOut, Changed, Invalid, Expired }
    impl Note {
        fn label(self, online: bool) -> String {
            self.label_for(online, i18n::language())
        }

        fn exposes_readonly_result(self) -> bool {
            matches!(self, Self::Rejected | Self::TimedOut | Self::Unavailable)
        }

        fn label_for(self, online: bool, lang: i18n::Lang) -> String {
            use i18n::Lang;
            let official = match self {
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
                Self::Unavailable if online => (
                    "Could not check the code right now. Enter the code again to retry.",
                    "暂时无法检查代码。如需重试，请重新输入代码。",
                    "Не удалось проверить код. Для повтора введите код заново.",
                    "Impossible de vérifier le code pour le moment. Saisissez-le de nouveau pour réessayer.",
                    "No se pudo comprobar el código ahora. Vuelve a introducirlo para reintentar.",
                ),
                Self::Unavailable => ("Could not check the code. Try again when online.", "暂时无法检查代码。请联网后重试。", "Не удалось проверить код. Повторите попытку в сети.", "Impossible de vérifier le code. Réessayez en ligne.", "No se pudo comprobar el código. Vuelve a intentarlo en línea."),
                Self::TimedOut => ("The check timed out. Enter the code again.", "检查超时。请重新输入代码。", "Время проверки истекло. Введите код снова.", "La vérification a expiré. Saisissez de nouveau le code.", "Se agotó el tiempo de espera. Vuelve a introducir el código."),
                Self::Changed => ("Steam session changed. Enter the code again.", "Steam 会话已变更。请重新输入代码。", "Сеанс Steam изменился. Введите код снова.", "La session Steam a changé. Saisissez de nouveau le code.", "La sesión de Steam cambió. Vuelve a introducir el código."),
                Self::Invalid => ("Could not verify the reply. Enter the code again.", "无法核验回执。请重新输入代码。", "Не удалось проверить ответ. Введите код снова.", "Impossible de vérifier la réponse. Saisissez de nouveau le code.", "No se pudo verificar la respuesta. Vuelve a introducir el código."),
                Self::Expired => ("Draft expired. Enter the code again.", "草稿已过期。请重新输入代码。", "Срок черновика истёк. Введите код снова.", "Le brouillon a expiré. Saisissez de nouveau le code.", "El borrador caducó. Vuelve a introducir el código."),
                Self::Granted => ("Eligible private versions received", "已获取符合条件的私密版本", "Получены доступные закрытые версии", "Versions privées admissibles reçues", "Versiones privadas elegibles recibidas"),
                Self::Rejected => unreachable!(),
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
        presentation: Option<Id>,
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
                changed_frame: frame, presentation: None, pending: None, grant: None,
                last_request: None, note: None,
            }
        }
        fn granted_names(&self) -> &[String] {
            self.grant.as_ref()
                .filter(|grant| Some(grant.request) == self.last_request)
                .map_or(&[], |grant| grant.names.as_slice())
        }

        fn start_edit(&mut self, frame: u64, now: Instant) {
            // A new deliberate code review retires the previous metadata
            // list; it must never carry forward an apparent grant.
            self.grant = None;
            self.last_request = None;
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
        fn observe_presentation(&mut self, presentation: Id, frame: u64) -> bool {
            let changed = self.presentation.replace(presentation).is_some_and(|old| old != presentation);
            if changed {
                // A real submitted check stays attached to the same account,
                // visit and request. Do not replay it on a language change.
                // An unfinished editor is closed; a finished draft needs a
                // newly painted Check Code rather than old Enter/A.
                if self.keyboard.is_some() { self.cancel_edit(frame); }
                else { self.changed_frame = frame; }
            }
            changed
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

    // Eligibility permits the empty offline form on the live Properties
    // page. A host paint-only frame must not paint even the empty field.
    fn private_beta_foreground(ui: &Ui, view_clear: bool) -> bool {
        view_clear && ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
    }

    fn private_beta_form_presented(steam_launcher: bool, app: model::AppId, owned: Option<&model::OwnedApp>) -> bool {
        steam_launcher && app != 0
            && owned.is_some_and(|game| game.app_id == app && !game.is_dlc())
    }

    fn track_visit(slot: &mut Option<Visit>, scope: Option<Scope>, pass: u64, frame: u64) -> Option<Scope> {
        let retired = slot.as_ref().filter(|old| Some(old.scope) != scope
            || frame > old.last_frame.saturating_add(1)).map(|old| old.scope);
        if retired.is_some() {
            *slot = None;
        }
        if let Some(scope) = scope {
            let visit = slot.get_or_insert_with(|| Visit::new(scope, pass, frame));
            visit.last_pass = pass;
            visit.last_frame = frame;
        }
        retired
    }

    fn beta_scaled_presentation(locale: Id, scale: f32, rail_scale: f32, pixels_per_point: f32) -> Id {
        locale.with((scale.to_bits(), rail_scale.to_bits(), pixels_per_point.to_bits()))
    }

    fn private_beta_focus_scope(scope: Scope) -> Id {
        Id::unique(("w13-private-beta", scope))
    }

    fn retire_private_beta_input(ctx: &egui::Context, volatile_key: Id, scope: Scope) {
        let focus = private_beta_focus_scope(scope);
        retire_private_beta_back(ctx);
        fence_private_beta_input(ctx);
        discard_private_beta_events(ctx);
        ctx.data_mut(|d| {
            d.remove::<u64>(volatile_key.with("enter"));
            d.remove::<CompleteRowInput>(focus.with("field").with("complete-row-input"));
            d.remove::<CompleteRowInput>(focus.with("check").with("complete-row-input"));
        });
        ctx.request_repaint();
    }

    fn sync_private_beta_visit(
        slot: &mut Option<Visit>, scope: Option<Scope>, presentation: Id, ctx: &egui::Context,
        volatile_key: Id, pass: u64, frame: u64, now: Instant,
    ) -> bool {
        let retired = track_visit(slot, scope, pass, frame);
        let presentation_changed = slot.as_mut().and_then(|visit| {
            visit.observe_presentation(presentation, frame).then_some(visit.scope)
        });
        // Revoke stale input before reading any receipt. When the form is no
        // longer presented, track_visit has already dropped its receiver.
        if let Some(scope) = retired.or(presentation_changed) {
            retire_private_beta_input(ctx, volatile_key, scope);
        }
        let expired_editor = slot.as_mut().and_then(|visit| {
            let was_editing = visit.keyboard.is_some();
            visit.observe(now, frame);
            (was_editing && visit.keyboard.is_none()).then_some(visit.scope)
        });
        if let Some(scope) = expired_editor {
            retire_private_beta_input(ctx, volatile_key, scope);
        }
        retired.is_some() || presentation_changed.is_some() || expired_editor.is_some()
    }
    #[cfg(test)]
    fn has_exact_base_manifest(depots: &[model::DepotInfo], branch: &str) -> bool {
        depots.iter().any(|depot| {
            depot.dlc_app.is_none() && !depot.shared_install && !depot.low_violence
                && depot.is_global_realm()
                // DepotInfo::manifest falls back to public. That fallback
                // alone cannot prove that a branch-switch target exists.
                && depot.manifests.iter().any(|(name, gid, _)| name == branch && *gid != 0)
        })
    }


    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PublicBetaHold {
        Unsupported,
        Offline,
        Busy,
        Metadata,
        ManifestMissing,
        ManifestZero,
    }

    fn public_beta_manifest<'a>(
        owned: &'a model::OwnedApp,
        app: model::AppId,
        branch: &str,
    ) -> Result<(&'a model::Branch, Vec<(u32, u64, u64)>), PublicBetaHold> {
        let mut matches = owned.branches.iter().filter(|b| b.name == branch);
        let target = matches.next().filter(|b| !b.password && b.build_id != 0
            && !b.name.is_empty() && b.name.trim() == b.name);
        let target = target.filter(|_| owned.app_id == app && !owned.is_dlc()
            && matches.next().is_none()).ok_or(PublicBetaHold::Metadata)?;
        let mut exact = Vec::new();
        let mut zero = false;
        for depot in owned.depots.iter().filter(|d| d.dlc_app.is_none() && !d.shared_install
            && !d.low_violence && d.is_global_realm()) {
            // Never use DepotInfo::manifest here: it falls back to public.
            let mut entries = depot.manifests.iter().filter(|m| m.0 == branch);
            if let Some((_, gid, bytes)) = entries.next() {
                if depot.id == 0 || entries.next().is_some() { return Err(PublicBetaHold::Metadata); }
                if *gid == 0 { zero = true; }
                else { exact.push((depot.id, *gid, *bytes)); }
            }
        }
        if zero { return Err(PublicBetaHold::ManifestZero); }
        if exact.is_empty() { return Err(PublicBetaHold::ManifestMissing); }
        exact.sort_unstable();
        if exact.windows(2).any(|p| p[0].0 == p[1].0) { return Err(PublicBetaHold::Metadata); }
        Ok((target, exact))
    }

    // Exact public row proof. The saved branch preference is not permission
    // to pick an invalid, duplicated, or non-installable public fallback.
    fn public_beta_pick_signature(owned: &model::OwnedApp, app: AppId, name: &str,
        scope: Id, previous: &str) -> Option<Id> {
        let (branch, manifests) = public_beta_manifest(owned, app, name).ok()?;
        Some(beta_branch_input_scope(scope, branch).with((manifests, previous)))
    }

    fn public_beta_hold_label(hold: PublicBetaHold) -> &'static str {
        beta_hold_copy(hold, i18n::language())
    }

    fn beta_hold_copy(hold: PublicBetaHold, lang: i18n::Lang) -> &'static str {
        match hold {
            PublicBetaHold::Unsupported => i18n::t!("Unavailable", @lang lang),
            PublicBetaHold::Offline => i18n::t!("Go online to apply changes", @lang lang),
            PublicBetaHold::Busy => i18n::t!("Busy", @lang lang),
            PublicBetaHold::Metadata => beta_copy(lang, i18n::t!("Branch details unavailable.", @lang lang), [
                "Branch details unavailable.", "分支信息暂不可用。", "Данные ветки недоступны.",
                "Informations de la branche indisponibles.", "Información de la rama no disponible.",
            ]),
            PublicBetaHold::ManifestMissing => beta_copy(lang, i18n::t!("Branch manifest unavailable.", @lang lang), [
                "Branch manifest unavailable.", "该分支的安装清单暂不可用。", "Манифест ветки недоступен.",
                "Manifeste de la branche indisponible.", "Manifiesto de la rama no disponible.",
            ]),
            PublicBetaHold::ManifestZero => beta_copy(lang, i18n::t!("Invalid branch manifest.", @lang lang), [
                "Invalid branch manifest.", "该分支的安装清单无效。", "Недействительный манифест ветки.",
                "Manifeste de la branche non valide.", "Manifiesto de la rama no válido.",
            ]),
        }
    }

    fn beta_table_layout(wide: bool, demo: bool, secondary: bool, has_catalog: bool,
        top: f32, unit: f32) -> Option<WideBody> {
        // Layout describes the pane, not whether any branch can mutate.
        (wide && !demo && !secondary && has_catalog).then_some(WideBody { top, unit })
    }

    fn beta_row_focusable(signature: Option<Id>, reviewing: bool) -> bool {
        signature.is_some() && !reviewing
    }

    // B/one-shot settlement and a pending check must not retire the current
    // logical field/check from the page graph. Register its real geometry
    // with disabled interaction while resetting the complete-row gesture.
    fn beta_reveal_clipped_press(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, eligible: bool) {
        if eligible && focus.last_dir.is_none() && !focus.moved && focus.controller_press_on(id)
            && (!complete_row_clip(rect,clip) || !complete_row_clip(rect,ui.clip_rect()))
        {
            // A stale offscreen A can reveal its own real row only. The
            // complete-row guard still requires settled geometry and fresh A.
            focus.take_press();
            focus.redirect_direction(id);
            ui.ctx().request_repaint();
        }
    }

    // Only the public rows/review controls use this wrapper. The common
    // gesture already binds exact scope/geometry, but Focus::item may
    // assign a pointer click before the gesture rejects a stale release.
    // Keep passive rows in the controller graph without an interactive hit,
    // and never let a rejected release transfer the selected focus.
    fn beta_guarded_public_row(ui:&mut Ui,focus:&mut Focus,id:Id,rect:Rect,clip:Rect,
        scope:Option<Id>,draw:impl FnOnce(&mut Ui,&mut Focus)->bool)->bool
    {
        beta_guarded_row(ui, focus, id, rect, clip, scope, false, draw)
    }

    // A native short tap can begin and end inside one egui input batch.
    // Require both exact native edges and their primary-pointer projections;
    // this cannot manufacture an egui click or inherit another finger's end.
    fn beta_paired_touch(events: &[egui::Event], rect: Rect) -> bool {
        use egui::{Event, PointerButton, TouchPhase};
        if events.iter().any(|e| matches!(e, Event::MouseWheel { .. } | Event::Zoom(_) | Event::Rotate(_))
            || matches!(e, Event::PointerButton { button, .. } if *button != PointerButton::Primary)) {
            return false;
        }
        let mut pointer = events.iter().filter_map(|e| match *e {
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } => Some((pressed, pos)),
            _ => None,
        });
        let mut touch = events.iter().filter_map(|e| match *e {
            Event::Touch { phase, pos, .. } if phase != TouchPhase::Move => Some((phase, pos)),
            _ => None,
        });
        let (Some((true, start)), Some((false, end)), None) =
            (pointer.next(), pointer.next(), pointer.next()) else { return false; };
        let mut held = false;
        for event in events {
            match *event {
                Event::PointerButton { button: PointerButton::Primary, pressed, .. } => held = pressed,
                Event::PointerMoved(pos) if held && !rect.contains(pos) => return false,
                _ => {}
            }
        }
        if (touch.next(), touch.next(), touch.next())
            != (Some((TouchPhase::Start, start)), Some((TouchPhase::End, end)), None) {
            return false;
        }
        super::super::recording_contact_edges(events, rect, None, true).1
    }

    fn beta_guarded_row(ui:&mut Ui,focus:&mut Focus,id:Id,rect:Rect,clip:Rect,
        scope:Option<Id>,allow_paired_touch:bool,draw:impl FnOnce(&mut Ui,&mut Focus)->bool)->bool
    {
        let prior=(focus.current,focus.by_pointer,focus.moved);
        let scope=scope.filter(|_|ui.is_enabled()&&ui.is_visible()
            &&complete_row_clip(rect,clip)&&complete_row_clip(rect,ui.clip_rect()));
        let armed=scope.is_some();
        let controller_edge = focus.controller_press_on(id) || focus.last_dir.is_some() || focus.moved;
        let mut gesture = begin_complete_property_row(ui, focus, id, rect, clip, scope);
        let paired = allow_paired_touch && armed && !controller_edge
            && gesture.released && gesture.gate.consumed != Some(gesture.frame)
            && gesture.gate.shown.is_some_and(|shown| shown.ready && !shown.wait_pointer_up)
            && ui.input(|i| !i.pointer.primary_down()
                && beta_paired_touch(&i.events, rect));
        gesture.pointer |= paired;
        let activated = if armed { draw(ui,focus) } else {
            let mut passive=ui.new_child(egui::UiBuilder::new().id_salt(id.with("beta-passive")).max_rect(rect));
            passive.set_clip_rect(clip.intersect(ui.clip_rect()));
            passive.disable();
            let _=draw(&mut passive,focus);
            false
        };
        let accepted = gesture.accept(ui, id, activated);
        if !accepted&&focus.current==Some(id)&&ui.ctx().read_response(id)
            .is_some_and(|r|r.clicked_by(egui::PointerButton::Primary))
        {
            (focus.current,focus.by_pointer,focus.moved)=prior;
            if prior.0!=Some(id){focus.hide_ring();}
            ui.ctx().request_repaint();
        }
        accepted
    }

    type BetaChoiceVisit=(Option<model::SteamId>,u64,(u64,u64));

    type BetaReviewNotice = (BetaChoiceVisit, (Option<u64>, u64));

    fn current_beta_review_notice(
        ctx: &egui::Context, key: Id, scope: BetaReviewNotice,
    ) -> bool {
        let previous = ctx.data(|d| d.get_temp::<BetaReviewNotice>(key));
        // A different connection or visit retires the old note permanently:
        // coming back to the same offline label cannot resurrect it.
        if previous.is_some() && previous != Some(scope) && !ctx.will_discard() {
            ctx.data_mut(|d| d.remove::<BetaReviewNotice>(key));
        }
        previous == Some(scope)
    }

    #[cfg(test)]
    fn m42d_beta_review_notice_does_not_revive_after_reconnect() {
        let scope = ((None, 17, (2, 3)), (None, 55));
        for incoming in [
            ((None, 17, (2, 3)), (None, 56)),
            ((Some(7), 17, (2, 3)), (Some(56), 56)),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let key = Id::new("m42d-beta-review-change");
            let mut draw = |scope_now, begin, expected| {
                let mut visible = false;
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    if begin {
                        ui.ctx().data_mut(|d| d.insert_temp(key, scope));
                    }
                    visible = current_beta_review_notice(ui.ctx(), key, scope_now);
                });
                textures.finish(&mut out);
                assert_eq!(visible, expected, "old branch review feedback returned");
            };
            draw(scope, true, true);
            draw(scope, false, true);
            draw(incoming, false, false);
            draw(scope, false, false);
            draw(scope, true, true); // An independent new failure remains visible.
        }
    }


    fn beta_readback_current(viewer: Option<model::SteamId>, state_owner: model::SteamId,
        login: u64, app: AppId, managed_app: Option<AppId>) -> bool {
        state_owner != 0 && viewer == Some(state_owner) && login != 0
            && app != 0 && managed_app == Some(app)
    }

    fn beta_chosen_branch<'a>(readback_current: bool, snapshot: Option<&'a str>,
        installed: Option<&'a str>) -> &'a str {
        if !readback_current { return ""; }
        // A missing Manage snapshot is not an empty (default) preference.
        // Preserve a proven installed copy, but never manufacture a selected
        // public row from two absent readbacks merely because catalog data exists.
        match snapshot {
            Some(choice) => crate::builtin::library::display_branch(choice, installed.unwrap_or_default()),
            None => installed.unwrap_or_default(),
        }
    }

    fn beta_proven_installed<'a>(
        readback_current: bool,
        app_id: AppId,
        installed: Option<&model::InstalledGame>,
        manage: &'a manage::ManageState,
    ) -> Option<(u64, &'a str)> {
        if !readback_current {
            return None;
        }
        manage.installed_build_for_copy(app_id, installed)
    }

    #[cfg(test)]
    fn m57g_missing_manage_snapshot_never_fabricates_public_selection() {
        let private_name = "fixture-hidden-release";
        let long_name = "fixture-preview-branch-long-name-0123456789-abcdefghijklmnopqrstuvwxyz";
        let app = 701;
        let owned = model::OwnedApp {
            app_id: app,
            branches: vec![
                model::Branch { name: "public".into(), build_id: 17, updated: 101, ..Default::default() },
                model::Branch { name: long_name.into(), build_id: 23, updated: 102,
                    description: "Synthetic long release notes.
Second line of explanation remains separate from status.".repeat(3),
                    ..Default::default() },
                model::Branch { name: private_name.into(), build_id: 33, password: true, ..Default::default() },
            ],
            depots: vec![model::DepotInfo { id: 1, manifests: vec![
                ("public".into(), 1011, 10), (long_name.into(), 1022, 20),
            ], ..Default::default() }],
            ..Default::default()
        };
        let cases = [
            (true, None, None, "", None, None),
            (true, Some(""), None, "public", Some(BetaVersionStatus::Selected), None),
            (true, None, Some(("public", 17)), "public", Some(BetaVersionStatus::Installed), None),
            (true, None, Some((long_name, 23)), long_name, None, Some(BetaVersionStatus::Installed)),
            (true, Some(long_name), Some(("public", 17)), long_name,
                Some(BetaVersionStatus::CurrentInstalled), Some(BetaVersionStatus::Pending)),
            (true, Some("fixture-retired"), Some(("public", 17)), "fixture-retired",
                Some(BetaVersionStatus::CurrentInstalled), None),
            (false, Some(long_name), Some(("public", 17)), "", None, None),
        ];
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        for (frame, (current, snapshot, installed, expected, public_status, long_status)) in cases.into_iter().enumerate() {
            let owner = current.then_some(7);
            let current = beta_readback_current(owner, 7, 11, app, Some(app));
            let proven = current.then_some(installed).flatten();
            let saved = current.then_some(snapshot).flatten().filter(|s| !s.is_empty());
            let chosen = beta_chosen_branch(current, snapshot, proven.map(|(name, _)| name));
            assert_eq!(chosen, expected, "frame {frame}: absent snapshot is not default");
            let rows = if current { beta_table_rows(&owned.branches, proven.map_or("", |(name, _)| name), chosen, true) } else { vec![] };
            assert_eq!(rows.len(), if current { 2 } else { 0 });
            assert!(rows.iter().all(|row| row.name != private_name));
            let (missing, missing_choice) = beta_missing_readbacks(&rows, proven, saved);
            assert_eq!(missing, None);
            assert_eq!(missing_choice, saved == Some("fixture-retired"));
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 700.0));
            let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.5);
            let mut output = ctx.run_ui(raw, |ui| {
                for row in &rows {
                    let expected = if row.name == "public" { public_status } else { long_status };
                    let status = beta_version_status((&row.name, row.build_id), chosen, proven, saved);
                    assert_eq!(status, expected);
                    let text = beta_row_text_for_lang(ui.painter(), row, status.map(|s| beta_status_label_for_lang(s, i18n::Lang::English)),
                        300.0, 66.0, false, 1.5, i18n::Lang::English);
                    assert_eq!(text.status.is_some(), expected.is_some());
                    if row.name == long_name {
                        let desc = text.description.as_ref().unwrap();
                        assert!(text.name.rows.len() > 1 && desc.rows.len() > 1);
                        assert!(text.height >= text.name.size().y + desc.size().y + text.status.as_ref().map_or(0.0, |g| g.size().y));
                    }
                }
            });
            textures.finish(&mut output);
        }
        // Withdrawal cannot grant a substitute, and B may only focus the
        // still-current selected row or rail (not the missing review opener).
        let scope = Id::new(("m57g", app, 1_u64));
        let signature = public_beta_pick_signature(&owned, app, long_name, scope, "public").unwrap();
        let opener = beta_branch_id(app, long_name).with("switch");
        let public = beta_branch_id(app, "public");
        let rail = GamePropertiesTab::Betas.id();
        let review = PublicBetaReview { signature, opened_frame: 4, opener, presented_frame: 5, presentation: scope };
        let mut refreshed = owned.clone();
        refreshed.branches.retain(|b| b.name != long_name);
        assert!(public_beta_pick_signature(&refreshed, app, long_name, scope, "public").is_none());
        let same_name_other_app = model::OwnedApp { app_id: app + 1, ..owned.clone() };
        assert!(public_beta_pick_signature(&same_name_other_app, app, long_name, scope, "public").is_none());
        assert_eq!(beta_focus_return(Some(review), None, Some(public), rail), public);
        assert_eq!(beta_focus_return(Some(review), None, None, rail), rail);
        assert!(!public_beta_can_send(false, true, false, true));
        assert!(!public_beta_can_send(true, true, true, true));
    }

    #[cfg(test)]
    fn w52_m24f_beta_readback_retires_unbound_same_app() {
        assert!(beta_readback_current(Some(7),7,2,42,Some(42)));
        assert!(!beta_readback_current(Some(8),7,2,42,Some(42)));
        assert!(!beta_readback_current(None,7,2,42,Some(42)));
        assert!(!beta_readback_current(Some(7),7,0,42,Some(42)));
        assert!(!beta_readback_current(Some(7),7,2,42,Some(43)));
    }

    const BETA_CHOICE_FAILURE_TTL: Duration = Duration::from_secs(5);

    #[derive(Clone)]
    struct BetaChoiceFailure {
        target: String,
        selection: Id,
        when: Instant,
        last_frame: u64,
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn beta_choice_failure_outcome(
        ctx: &egui::Context, key: Id, committed: bool, target: String, selection: Id, now: Instant,
    ) {
        let last_frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if committed {
                d.remove::<BetaChoiceFailure>(key);
            } else {
                d.insert_temp(key, BetaChoiceFailure { target, selection, when: now, last_frame });
            }
        });
        if !committed {
            ctx.request_repaint_after(BETA_CHOICE_FAILURE_TTL);
        }
    }

    fn beta_current_choice_failure(
        ctx: &egui::Context, key: Id, now: Instant, current_selection: impl FnOnce(&str) -> Option<Id>,
    ) -> Option<BetaChoiceFailure> {
        let frame = ctx.cumulative_frame_nr();
        let mut failure = ctx.data(|d| d.get_temp::<BetaChoiceFailure>(key))?;
        if frame <= failure.last_frame.saturating_add(1)
            && now.saturating_duration_since(failure.when) < BETA_CHOICE_FAILURE_TTL
            && current_selection(&failure.target) == Some(failure.selection)
        {
            if frame != failure.last_frame {
                failure.last_frame = frame;
                ctx.data_mut(|d| d.insert_temp(key, failure.clone()));
            }
            Some(failure)
        } else {
            ctx.data_mut(|d| d.remove::<BetaChoiceFailure>(key));
            None
        }
    }


    #[cfg(test)]
    fn w53_m46l_beta_refresh_exit_and_same_name_game_return() {
        let synthetic = |app_id, build_id, manifest_id| model::OwnedApp {
            app_id,
            branches: vec![model::Branch {
                name: "preview".into(), description: "Synthetic catalog entry".into(),
                build_id, updated: 101, ..Default::default()
            }],
            depots: vec![model::DepotInfo {
                id: 1, manifests: vec![("preview".into(), manifest_id, 1000)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let a = synthetic(701, 123, 8001);
        let b = synthetic(702, 123, 8001);
        let b_refreshed = synthetic(702, 124, 8002);
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let now = Instant::now();
        let rail = GamePropertiesTab::Betas.id();
        let rect = Rect::from_min_size(pos2(35.0, 35.0), vec2(210.0, 54.0));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(340.0, 220.0));
        let cursor = rect.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: cursor, button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };

        // Same label, build and coordinates across games do not share a row
        // or its catalog proof. All row input below uses the real guard.
        let a_id = beta_branch_id(a.app_id, "preview");
        let b_id = beta_branch_id(b.app_id, "preview");
        assert_ne!(a_id, b_id);
        let test_scope = Id::new("m46l-same-name-synthetic");
        assert!(public_beta_pick_signature(&a, b.app_id, "preview", test_scope, "public").is_none());
        assert_ne!(
            public_beta_pick_signature(&b, b.app_id, "preview", test_scope, "public"),
            public_beta_pick_signature(&b_refreshed, b.app_id, "preview", test_scope, "public"),
        );

        // A stale press from A is released over B. A fresh press over B is
        // then invalidated by a refresh keeping that row's name and position.
        // Only the subsequent complete B gesture can yield an actionable edge.
        // Its synthetic failure note stays put until the reviewed branch exits,
        // and a later A visit cannot retrieve or adopt the old result.
        let mut advances = 0;
        let mut focus = Focus::default();
        let viewport = ctx.viewport_id();
        for (tick, (app, visit, row_present, events, advances_now, show_note)) in [
            (&a, 1_u64, true, vec![egui::Event::PointerMoved(cursor)], false, false),
            (&a, 1, true, vec![pointer(true)], false, false),
            (&b, 2, true, vec![pointer(false)], false, false),
            (&b, 2, true, vec![], false, false),
            (&b, 2, true, vec![pointer(true)], false, false),
            (&b_refreshed, 2, true, vec![pointer(false)], false, false),
            (&b_refreshed, 2, true, vec![], false, false),
            (&b_refreshed, 2, true, vec![pointer(true)], false, false),
            (&b_refreshed, 2, true, vec![pointer(false)], true, true),
            (&b_refreshed, 2, true, vec![], false, true),
            (&b_refreshed, 2, false, vec![], false, false),
            (&b_refreshed, 2, true, vec![], false, false),
            (&a, 3, true, vec![], false, false),
        ].into_iter().enumerate() {
            let id = beta_branch_id(app.app_id, "preview");
            let scope = test_scope.with((app.app_id, visit));
            let key = Id::new(("w18-public-beta-review", viewport, app.app_id))
                .with("preference-unavailable");
            let signature = row_present.then(|| {
                public_beta_pick_signature(app, app.app_id, "preview", scope, "public").unwrap()
            });
            let mut observed = (false, false);
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                focus.begin(ui, None, false);
                focus.current = Some(rail);
                let accepted = beta_guarded_public_row(ui, &mut focus, id, rect, screen, signature,
                    |ui, focus| focus.item(ui, id, rect, screen, Place::Page).activated);
                if let Some(selection) = signature.filter(|_| accepted) {
                    beta_choice_failure_outcome(ui.ctx(), key, false, "preview".into(), selection, now);
                }
                let feedback = beta_current_choice_failure(ui.ctx(), key, now, |name| {
                    (name == "preview").then_some(signature).flatten()
                });
                observed = (accepted, feedback.is_some());
            });
            textures.finish(&mut out);
            assert_eq!(observed, (advances_now, show_note), "Betas scope/frame {tick}");
            advances += usize::from(observed.0);
        }
        assert_eq!(advances, 1);
    }

    #[derive(Clone)]
    struct BetaChoiceRows {
        visit:BetaChoiceVisit,
        ids:Vec<Id>,
    }

    fn beta_retired_row(old:Option<&BetaChoiceRows>,current:&BetaChoiceRows,known:&[Id],
        focus:[Option<Id>;3],selected:Option<Id>,rail:Id)->Option<Id>
    {
        if old.is_some_and(|old|old.visit!=current.visit
            &&focus.into_iter().flatten().any(|id|old.ids.contains(&id)))
        {
            // A matching name under a different account/epoch/visit is
            // not permission to adopt the previous selection or gesture.
            return Some(rail);
        }
        let retired=focus.into_iter().flatten().any(|id|
            (known.contains(&id)||old.is_some_and(|old|old.ids.contains(&id)))
                &&!current.ids.contains(&id));
        // Never substitute the first entry of a newly ordered table. The
        // genuine still-selectable choice is safe; otherwise the rail.
        retired.then(||selected.filter(|id|current.ids.contains(id)).unwrap_or(rail))
    }

    #[derive(Clone,Copy)]
    struct BetaRowPlacement {
        scope:Id,
        frame:u64,
        content:Rect,
        clip:Rect,
    }

    // A changed subscription/build/manifest retires input authority, not a
    // still-selectable row's navigation identity. Keep reflow tracking scoped
    // to the same account, login, page visit and app; the per-row widget ID
    // already carries the branch name. No gesture uses this placement key.
    fn beta_branch_placement_scope(visit: BetaChoiceVisit, app: AppId, eligible: Option<Id>) -> Option<Id> {
        eligible.map(|_| Id::new(("beta-branch-placement", visit, app)))
    }

    fn beta_placement_changed(old:BetaRowPlacement,next:BetaRowPlacement)->bool {
        if old.scope!=next.scope||old.frame.checked_add(1)!=Some(next.frame){return false;}
        let moved=|a:Rect,b:Rect| (a.min-b.min).length()>0.25||(a.max-b.max).length()>0.25;
        moved(old.content,next.content)||moved(old.clip,next.clip)
    }

    // Track content-relative geometry rather than the scrolling paint
    // pose. An insertion or changed wrapped row can relocate this exact
    // controller focus; a user's ordinary scroll must not snap it back.
    fn beta_reveal_changed_placement(ui:&Ui,focus:&mut Focus,id:Id,rect:Rect,clip:Rect,
        scope:Option<Id>,scroll_pos:f32,scrolling:bool,armed:bool)
    {
        // Discarded layout passes never publish the placement receipt.
        if ui.ctx().will_discard(){return;}
        let key=id.with(("beta-row-placement",ui.ctx().viewport_id()));
        let actual_clip=clip.intersect(ui.clip_rect());
        let next=scope.filter(|_|rect.is_finite()&&rect.is_positive()&&actual_clip.is_finite()
            &&actual_clip.is_positive()&&scroll_pos.is_finite()).map(|scope|BetaRowPlacement{
                scope,frame:ui.ctx().cumulative_frame_nr(),content:rect.translate(vec2(0.0,scroll_pos)),
                clip:actual_clip,
            });
        let previous=ui.ctx().data_mut(|d|{
            let old=d.get_temp::<BetaRowPlacement>(key);
            if let Some(next)=next {d.insert_temp(key,next);}else{d.remove::<BetaRowPlacement>(key);}
            old
        });
        if previous.zip(next).is_some_and(|(old,next)|beta_placement_changed(old,next))
            &&armed&&ui.ctx().current_pass_index()==0&&!scrolling
            &&focus.current==Some(id)&&!focus.by_pointer&&!focus.moved
            &&focus.last_dir.is_none()&&!complete_row_clip(rect,actual_clip)
        {
            focus.take_press();
            focus.redirect_direction(id);
            ui.ctx().request_repaint();
        }
    }

    fn beta_focus_only(ui: &mut Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect) {
        guarded_complete_property_row(ui, focus, id, rect, clip, None, |ui, focus| {
            let mut passive = ui.new_child(egui::UiBuilder::new().id_salt(id.with("passive")).max_rect(rect));
            passive.set_clip_rect(clip.intersect(ui.clip_rect()));
            passive.disable();
            let _ = focus.item(&passive, id, rect, clip, Place::Page);
            false
        });
    }

    #[derive(Clone, Copy)]
    enum CheckFocusBefore {
        Pending(Scope),
        Draft(Scope),
    }

    impl CheckFocusBefore {
        fn capture(visit: &Visit) -> Option<Self> {
            if visit.pending.is_some() {
                Some(Self::Pending(visit.scope))
            } else if visit.keyboard.is_none() && visit.draft.used != 0 {
                Some(Self::Draft(visit.scope))
            } else {
                None
            }
        }
    }

    fn private_beta_check_return(before: Option<CheckFocusBefore>, visit: Option<&Visit>,
        frame: u64, current: Option<Id>, check: Id, field: Id) -> Option<Id> {
        // Without an explicit return, an expired draft drops Check from the
        // focus graph and geometric fallback may jump into the public table.
        // Only retire a focused Check in the visit that actually changed.
        let visit = visit.filter(|v| v.pending.is_none() && v.keyboard.is_none()
            && v.changed_frame == frame && v.note.is_some())?;
        let changed = match before? {
            CheckFocusBefore::Pending(scope) => scope == visit.scope,
            CheckFocusBefore::Draft(scope) => scope == visit.scope
                && visit.draft.used == 0 && visit.note == Some(Note::Expired),
        };
        (changed && current == Some(check)).then_some(field)
    }

    fn beta_review_vertical_target(direction: Option<Dir>, cancel: Id, confirm: Id) -> Option<Id> {
        match direction {
            Some(Dir::Up) => Some(cancel),
            Some(Dir::Down) => Some(confirm),
            _ => None,
        }
    }

    fn beta_private_hold_label(online: bool, busy: bool, eligible: bool, reviewing: bool)
        -> Option<&'static str>
    {
        if busy {
            Some(t!("Busy"))
        } else if !online {
            Some(t!("Go online"))
        } else if !eligible && !reviewing {
            Some(t!("Unavailable"))
        } else {
            None
        }
    }

    // Use the original official table for ordinary short rows. A long/locked
    // row gets measured galleys for the real name, selected/installed status
    // and description independently, so the status cannot be hidden behind it.
    struct BetaRowText {
        name: std::sync::Arc<egui::Galley>,
        description: Option<std::sync::Arc<egui::Galley>>,
        status: Option<std::sync::Arc<egui::Galley>>,
        stacked_date: Option<std::sync::Arc<egui::Galley>>,
        left_pad: f32,
        right_pad: f32,
        height: f32,
    }
    #[allow(clippy::too_many_arguments)]
    fn beta_row_text_for_lang(p: &egui::Painter, branch: &model::Branch, status: Option<&str>,
        width: f32, minimum: f32, wide: bool, s: f32, lang: i18n::Lang) -> BetaRowText {
        let name: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_name(branch, lang)
        } else if branch.name == "public" {
            std::borrow::Cow::Borrowed(i18n::t!("None (default version)", @lang lang))
        } else {
            std::borrow::Cow::Borrowed(branch.name.as_str())
        };
        let raw_desc: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_desc(branch, lang)
        } else {
            std::borrow::Cow::Borrowed(branch.description.as_str())
        };
        let date = (wide && branch.updated != 0).then(|| ui::date(branch.updated));
        let stacked = date.as_ref().is_some_and(|date| width < 260.0*s
            || paint::text_width(p,date,w::font(SpTypography::FIELD_DESC*s)) > width*0.26);
        let left_pad = (40.0*s).min(width*0.22);
        let right_pad = (9.0*s).min(width*0.08);
        let split_date = date.is_some() && !stacked;
        let row_geometry = WideBody { top: 0.0, unit: s };
        let text_w = row_geometry.beta_text_width(width,left_pad,right_pad,split_date);
        let text_w = if split_date { text_w.min((width * 0.71 - left_pad - right_pad).max(1.0)) } else { text_w };
        let layout = |value: &str, font, ink| {
            let mut job=egui::text::LayoutJob::simple(value.to_owned(),font,ink,text_w);
            job.wrap.break_anywhere=true;
            p.layout_job(job)
        };
        let name=layout(name.as_ref(),w::font_semibold(SpTypography::ACTIVITY_META*s),SpPalette::HIGH_EMPHASIS);
        let description = (!raw_desc.is_empty()).then(|| {
            let display = beta_display_description(raw_desc.as_ref());
            layout(display.as_ref(), w::font(SpTypography::FIELD_DESC*s), SpPalette::GREYNEUTRAL_12)
        });
        let status=status.map(|value|layout(value,w::font(SpTypography::FIELD_DESC*s),SpPalette::FIELD_LABEL));
        let stacked_date=date.as_deref().filter(|_|stacked).map(|value|layout(value,
            w::font(SpTypography::FIELD_DESC*s),SpPalette::GREYNEUTRAL_12));
        let measured = (name.size().y + description.as_ref().map_or(0.0, |g|g.size().y + 3.0*s)
            + status.as_ref().map_or(0.0, |g|g.size().y + 3.0*s)
            + stacked_date.as_ref().map_or(0.0,|g|g.size().y+3.0*s)+12.0*s).max(minimum);
        let name_and_status = name.size().y + status.as_ref().map_or(0.0, |g|g.size().y + 3.0*s);
        let height = measured.max(row_geometry.beta_wrapped_height(minimum, name_and_status,
            description.as_ref().map(|g|g.size().y), stacked_date.as_ref().map(|g|g.size().y)));
        BetaRowText {name,description,status,stacked_date,left_pad,right_pad,height}
    }

    fn beta_row_text(p: &egui::Painter, branch: &model::Branch, status: Option<&str>,
        width: f32, minimum: f32, wide: bool, s: f32) -> BetaRowText {
        beta_row_text_for_lang(p, branch, status, width, minimum, wide, s, i18n::language())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_expanded_beta_row(ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, target: Rect,
        clip: Rect, branch: &model::Branch, text: &BetaRowText, selected: bool,
        index: usize, enabled: bool, wide: bool, s: f32) -> bool {
        let hit=enabled.then(||focus.item(ui,id,target,clip,Place::Page));
        let focused=hit.as_ref().is_some_and(|h|h.focused);
        let activated=hit.as_ref().is_some_and(|h|h.activated);
        if enabled {
            let label: std::borrow::Cow<'_, str> = if wide {
                beta_branch_wide_name(branch, i18n::language())
            } else if branch.name=="public" {
                std::borrow::Cow::Borrowed(t!("None (default version)"))
            } else {
                std::borrow::Cow::Borrowed(branch.name.as_str())
            };
            record_qa_focus_label(id,target,clip,focused,label.as_ref());
        }
        if focused {focus.hide_ring();}
        if let Some(response)=hit.and_then(|h|h.response) {response.on_hover_cursor(egui::CursorIcon::PointingHand);}
        let p=ui.painter().with_clip_rect(clip.intersect(rect));
        let fill=if focused {SpPalette::SETTINGS_FOCUS_END}
            else if wide && index%2==0 {Color32::from_rgb(44,48,58)}else{SpPalette::GREYNEUTRAL_6};
        p.rect_filled(rect,CornerRadius::ZERO,fill);
        let dot=pos2(rect.left()+text.left_pad*0.47,target.center().y);
        if selected {
            p.rect_filled(Rect::from_min_size(rect.min,vec2(2.0*s,rect.height())),CornerRadius::ZERO,SpPalette::BLUE_8);
            p.circle_filled(dot,6.5*s,SpPalette::BLUE_8);
            p.circle_filled(dot,5.0*s,SpPalette::HIGH_EMPHASIS);
            p.circle_filled(dot,3.4*s,SpPalette::BLUE_8);
        }else{p.circle_stroke(dot,5.5*s,Stroke::new((1.5*s).max(1.0),SpPalette::FIELD_LABEL));}
        if focused{p.rect_stroke(target,CornerRadius::ZERO,Stroke::new(1.5*s,SpPalette::FOCUS_BG),egui::StrokeKind::Inside);}
        let x=rect.left()+text.left_pad;
        let mut y=rect.top()+6.0*s;
        p.galley(pos2(x,y),text.name.clone(),SpPalette::HIGH_EMPHASIS);
        y+=text.name.size().y;
        if let Some(g)=text.status.as_ref(){y+=3.0*s;p.galley(pos2(x,y),g.clone(),SpPalette::FIELD_LABEL);y+=g.size().y;}
        if let Some(g)=text.description.as_ref(){y+=3.0*s;p.galley(pos2(x,y),g.clone(),SpPalette::GREYNEUTRAL_12);y+=g.size().y;}
        if let Some(g)=text.stacked_date.as_ref(){y+=3.0*s;p.galley(pos2(x,y),g.clone(),SpPalette::GREYNEUTRAL_12);}
        else if wide && branch.updated!=0{
            paint::line(&p,pos2(rect.right()-text.right_pad,target.center().y),Align2::RIGHT_CENTER,&ui::date(branch.updated),
                w::font(SpTypography::FIELD_DESC*s),SpPalette::GREYNEUTRAL_12,rect.width()*0.26);
        }
        activated
    }

    // The standalone selector intentionally hides a redundant single version
    // in the legacy Manage surface. The Steam Betas table instead shows the
    // exact default row, even when it is the only version. Never invent one
    // from an install or infer one from an ambiguous/private branch name.
    fn beta_table_rows<'a>(
        branches: &'a [model::Branch], installed: &str, chosen: &str, steam_table: bool,
    ) -> Vec<&'a model::Branch> {
        let mut names = std::collections::HashMap::new();
        for branch in branches {
            *names.entry(branch.name.as_str()).or_insert(0usize) += 1;
        }
        let selectable = |branch: &&model::Branch| !branch.password && branch.build_id != 0
            && !branch.name.is_empty() && branch.name.trim() == branch.name
            && names.get(branch.name.as_str()) == Some(&1);
        if steam_table {
            // Never hide the only remaining legal row, even if a persisted
            // beta was withdrawn or the installed branch is no longer public.
            // No fabricated default when the real metadata is missing.
            branches.iter().filter(selectable).collect()
        } else {
            manage::version_rows(branches, installed, chosen).into_iter().filter(selectable).collect()
        }
    }

    #[derive(Clone)]
    struct BetaBranchFilter {
        scope: Id,
        frame: u64,
        query: String,
    }

    impl BetaBranchFilter {
        fn for_frame(scope: Id, frame: u64, old: Option<Self>) -> Self {
            old.filter(|old| old.scope == scope && frame.checked_sub(old.frame).is_some_and(|gap| gap <= 1))
                .map_or(Self { scope, frame, query: String::new() }, |old| Self { frame, ..old })
        }
    }

    fn beta_branch_filter_matches(name: &str, default_label: &str, query: &str) -> bool {
        query.is_empty() || name.to_lowercase().contains(query)
            || (name == "public" && default_label.to_lowercase().contains(query))
    }

    fn beta_search_field(ui: &Ui, focus: &mut Focus, field: Id, edit: Id, rect: Rect, clip: Rect,
        query: &mut String, enabled: bool, s: f32) -> bool
    {
        let clip = clip.intersect(ui.clip_rect());
        let fresh = enabled && ui.is_enabled() && ui.is_visible() && ui.ctx().current_pass_index() == 0
            && !ui.ctx().will_discard()
            && complete_row_clip(rect, clip);
        let controller = focus.last_dir.is_none() && !focus.moved && focus.controller_press_on(field);
        // Do not replace the existing first branch/rail entry default.
        let entry = focus.take_first_page_entry();
        focus.passive_page_geometry(ui, std::iter::once((field, rect)));
        focus.set_first_page_entry(entry);
        if controller { focus.take_press(); }
        let owned_text = ui.ctx().memory(|m| m.has_focus(edit));
        if owned_text && (!fresh || focus.current != Some(field)) {
            ui.ctx().memory_mut(|m| m.surrender_focus(edit));
        }
        let mut child = Ui::new(ui.ctx().clone(), edit.with("ui"), egui::UiBuilder::new()
            .max_rect(rect).layer_id(ui.layer_id()));
        child.set_clip_rect(clip.intersect(rect));
        // An invisible editor cannot own text or leave a latent grey click.
        if !fresh { child.disable(); }
        let response = child.add_sized(rect.size(), egui::TextEdit::singleline(query)
            .id(edit).font(w::font(17.0 * s)).hint_text(t!("Search")).char_limit(128));
        if fresh && response.clicked() {
            focus.current = Some(field);
            focus.by_pointer = false;
        }
        if fresh && controller { response.request_focus(); }
        if focus.current == Some(field) {
            focus.ring_around_clipped(rect, 4.0 * s, clip);
        }
        controller || owned_text || (fresh && (response.changed() || response.has_focus() || response.lost_focus()))
    }

    fn beta_compact_branch_label(branch: &model::Branch, lang: i18n::Lang) -> std::borrow::Cow<'_, str> {
        if branch.name == "public" {
            std::borrow::Cow::Borrowed(i18n::t!("None (default version)", @lang lang))
        } else if branch.description.is_empty() {
            std::borrow::Cow::Borrowed(branch.name.as_str())
        } else {
            std::borrow::Cow::Owned(format!("{} · {}", branch.name, branch.description))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_compact_beta_choice(
        ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, branch: &model::Branch,
        label: &str, status: Option<&str>, odin_body: bool, s: f32,
    ) -> bool {
        // Non-default choices already include their description in the label.
        // Keep the localized default name and the status in their own slots.
        let subtitle = (branch.name == "public" && !branch.description.is_empty())
            .then_some(branch.description.as_str());
        if odin_body {
            paint_properties_card_action(ui, focus, id, rect, clip, label, subtitle, status, false, s)
        } else {
            primitives::sp_row_action(ui, focus, id, rect, clip, label, subtitle, status, false, s).activated
        }
    }

    // A temporary editor/check/review lock does not change the measurements
    // of otherwise valid public rows. In particular it cannot push the code
    // field out of its viewport just after opening the keyboard.
    #[allow(clippy::too_many_arguments)]
    fn beta_readonly_compact_row_for_lang(ui: &Ui, rect: Rect, clip: Rect, branch: &model::Branch,
        status: Option<&str>, selected: bool, index: usize, wide: bool, s: f32, lang: i18n::Lang) {
        let p=ui.painter().with_clip_rect(rect.intersect(clip));
        let bg=if wide && index%2==0 {Color32::from_rgb(44,48,58)}else{SpPalette::GREYNEUTRAL_6};
        p.rect_filled(rect,CornerRadius::ZERO,bg);
        let left_pad=(40.0*s).min(rect.width()*0.22);
        let dot=pos2(rect.left()+left_pad*0.47,rect.center().y);
        if selected {
            p.rect_filled(Rect::from_min_size(rect.min,vec2(2.0*s,rect.height())),CornerRadius::ZERO,SpPalette::BLUE_8);
            p.circle_filled(dot,6.5*s,SpPalette::BLUE_8);
            p.circle_filled(dot,5.0*s,SpPalette::HIGH_EMPHASIS);
            p.circle_filled(dot,3.4*s,SpPalette::BLUE_8);
        } else {
            p.circle_stroke(dot,5.5*s,Stroke::new((1.5*s).max(1.0),SpPalette::FIELD_LABEL));
        }
        let name: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_name(branch, lang)
        } else if branch.name=="public" {
            std::borrow::Cow::Borrowed(i18n::t!("None (default version)", @lang lang))
        } else {
            std::borrow::Cow::Borrowed(branch.name.as_str())
        };
        let desc: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_desc(branch, lang)
        } else {
            std::borrow::Cow::Borrowed(branch.description.as_str())
        };
        let sub=match (desc.is_empty(),status) {
            (true, label)=>label.unwrap_or_default().to_owned(),
            (false,None)=>desc.into_owned(),
            (false,Some(label))=>format!("{desc} · {label}"),
        };
        let x=rect.left()+left_pad;
        let text_width=if wide {(rect.width()*0.71-left_pad).max(1.0)}else{(rect.width()-left_pad-9.0*s).max(1.0)};
        let cy=rect.center().y;
        paint::line(&p,pos2(x,if sub.is_empty(){cy}else{cy-9.0*s}),Align2::LEFT_CENTER,name.as_ref(),
            w::font_semibold(SpTypography::ACTIVITY_META*s),SpPalette::HIGH_EMPHASIS,text_width);
        if !sub.is_empty() {
            paint::line(&p,pos2(x,cy+9.0*s),Align2::LEFT_CENTER,&sub,
                w::font(SpTypography::FIELD_DESC*s),SpPalette::FIELD_LABEL,text_width);
        }
        if wide && branch.updated!=0 {
            paint::line(&p,pos2(rect.right()-9.0*s,cy),Align2::RIGHT_CENTER,&ui::date(branch.updated),
                w::font(SpTypography::FIELD_DESC*s),SpPalette::GREYNEUTRAL_12,rect.width()*0.26);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn beta_readonly_compact_row(ui: &Ui, rect: Rect, clip: Rect, branch: &model::Branch,
        status: Option<&str>, selected: bool, index: usize, wide: bool, s: f32) {
        beta_readonly_compact_row_for_lang(ui, rect, clip, branch, status, selected, index, wide, s, i18n::language());
    }

    fn beta_status_label(status: BetaVersionStatus) -> &'static str {
        beta_status_label_for_lang(status, i18n::language())
    }

    fn beta_status_label_for_lang(status: BetaVersionStatus, lang: i18n::Lang) -> &'static str {
        match status {
            BetaVersionStatus::Installed => i18n::t!("Installed", @lang lang),
            BetaVersionStatus::Selected => i18n::t!("Selected", @lang lang),
            BetaVersionStatus::CurrentInstalled => match lang {
                i18n::Lang::English => "Current installed version",
                i18n::Lang::SimplifiedChinese => "当前已安装",
                i18n::Lang::Russian => "Текущая установленная версия",
                i18n::Lang::French => "Version installée actuellement",
                i18n::Lang::Spanish => "Versión instalada actual",
            },
            BetaVersionStatus::Pending => match lang {
                i18n::Lang::English => "Awaiting switch",
                i18n::Lang::SimplifiedChinese => "待应用",
                i18n::Lang::Russian => "Ожидает применения",
                i18n::Lang::French => "En attente d’application",
                i18n::Lang::Spanish => "Pendiente de aplicar",
            },
        }
    }

    fn beta_branch_id(app_id: model::AppId, name: &str) -> Id {
        Id::unique(("bp-manage-beta", app_id, name))
    }

    fn beta_branch_input_scope(view: Id, branch: &model::Branch) -> Id {
        // A developer can replace the warning without changing build or
        // timestamp. A press on the previous description is no longer current.
        view.with((&branch.name, &branch.description, branch.build_id, branch.updated))
    }

    fn beta_wrapped_text(
        painter: &egui::Painter, text: &str, font: egui::FontId, color: Color32, width: f32,
    ) -> Arc<egui::Galley> {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width.max(1.0));
        // No single-line ellipsis or max_rows. Long branch identifiers can
        // be unbroken; visual wrapping must not change the actual branch key.
        job.wrap.break_anywhere = true;
        painter.layout_job(job)
    }

    fn paint_beta_choice_failure(
        painter: &egui::Painter, viewport: Rect, active: Option<Rect>, unit: f32, lang: i18n::Lang,
    ) -> Option<Rect> {
        let margin = (6.0 * unit).min(viewport.width() * 0.04);
        let inner = viewport.shrink(margin);
        if !inner.is_positive() { return None; }
        let width = inner.width().min(480.0 * unit);
        let pad = (6.0 * unit).min(width * 0.06);
        let ink = SpPalette::HIGH_EMPHASIS;
        let text = beta_choice_not_saved_copy(lang);
        let galley = beta_wrapped_text(painter, text, w::font(14.0 * unit), ink, width - 2.0 * pad);
        let height = galley.size().y + 2.0 * pad;
        if height > inner.height() { return None; }
        let top = Rect::from_min_size(inner.left_top(), vec2(width, height));
        let bottom = top.translate(vec2(0.0, inner.height() - height));
        // Paint only; never add a widget, scroll extent, or focus entry.
        // Prefer the edge away from the initiating row if it is still visible.
        let rect = if active.is_some_and(|row| row.intersects(bottom)) { top } else { bottom };
        let p = painter.with_clip_rect(viewport);
        p.rect_filled(rect, primitives::corner_radius(3.0 * unit), SpPalette::GREYNEUTRAL_6);
        p.galley(rect.min + vec2(pad, pad), galley, ink);
        Some(rect)
    }

    // Public rows may omit a retired/locked branch, or show a newer
    // catalog build under the same name. Report only an already proven
    // local copy's build; never reveal a filtered branch name or substitute
    // the catalog build for the installed one.
    fn beta_missing_readbacks(
        rows: &[&model::Branch], installed: Option<(&str, u64)>, saved: Option<&str>,
    ) -> (Option<u64>, bool) {
        let build = installed.filter(|(name, build)| *build != 0
            && !rows.iter().any(|row| beta_build_matches((&row.name, row.build_id), (*name, *build))))
            .map(|(_, build)| build);
        let lost_choice = saved.is_some_and(|name| !name.is_empty()
            && !rows.iter().any(|row| row.name == name));
        (build, lost_choice)
    }

    // A status is a read-only label of ink in this presentation, not a focus
    // item, tooltip, live announcement, or second hit target.
    fn expose_beta_status(ui: &Ui, p: &egui::Painter, id: Id, ink: Rect, text: &str) {
        let clip = ui.clip_rect().intersect(p.clip_rect());
        let pixel = ui.ctx().pixels_per_point().recip();
        if !private_beta_foreground(ui, true) || !p.is_visible() || !p.opacity().is_finite() || p.opacity() < 0.99
            || ui.ctx().will_discard() || text.trim().is_empty()
            || !ink.is_finite() || !clip.is_finite() || !clip.contains_rect(ink)
            || ink.width() < pixel || ink.height() < pixel
        {
            return;
        }
        let response = ui.interact(ink, id, egui::Sense::hover());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    }

    // Empty and missing-readback rows have no action or focus identity.
    // Measure both strings and advance the very same cursor as real rows.
    fn beta_readonly_details(
        p: &egui::Painter, at: Pos2, width: f32, unit: f32, minimum: f32,
        title: &str, value: &str,
    ) -> Rect {
        beta_readonly_details_with_status(p, at, width, unit, minimum, title, value, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn beta_readonly_details_with_status(
        p: &egui::Painter, at: Pos2, width: f32, unit: f32, minimum: f32,
        title: &str, value: &str, status: Option<(&Ui, Id)>,
    ) -> Rect {
        let pad = (12.0 * unit).min(width * 0.10);
        let text_width = width - 2.0 * pad;
        let title_ink = SpPalette::FIELD_LABEL;
        let value_ink = SpPalette::HIGH_EMPHASIS;
        let title = beta_wrapped_text(p, title, w::font(SpTypography::FIELD_DESC * unit),
            title_ink, text_width);
        let value_galley = beta_wrapped_text(p, value, w::font_semibold(SpTypography::ACTIVITY_META * unit),
            value_ink, text_width);
        let gap = 4.0 * unit;
        let ink_h = title.size().y + value_galley.size().y + gap;
        let row = Rect::from_min_size(at, vec2(width, minimum.max(ink_h + 12.0 * unit)));
        p.rect_filled(row, primitives::corner_radius(2.0 * unit), SpPalette::GREYNEUTRAL_6);
        let p = p.with_clip_rect(row);
        let x = row.left() + pad;
        let y = row.center().y - ink_h * 0.5;
        let value_y = y + title.size().y + gap;
        p.galley(pos2(x, y), title, title_ink);
        let origin = pos2(x, value_y);
        if let Some((ui, status_id)) = status {
            let ink = primitives::chrome_galley_bounds(&value_galley).translate(origin.to_vec2());
            expose_beta_status(ui, &p, status_id, ink, value);
        }
        p.galley(origin, value_galley, value_ink);
        row
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_beta_private_note(
        ui: &Ui, p: &egui::Painter, at: Pos2, width: f32, unit: f32,
        text: &str, status_id: Option<Id>,
    ) -> Rect {
        let ink_color = SpPalette::HIGH_EMPHASIS;
        let galley = beta_wrapped_text(p, text, w::font(14.0 * unit), ink_color, width);
        if let Some(id) = status_id {
            // Match the exact left/top placement used by paint::line_galley.
            let origin = at - galley.rect.min.to_vec2();
            let ink = primitives::chrome_galley_bounds(&galley).translate(origin.to_vec2());
            expose_beta_status(ui, p, id, ink, text);
        }
        paint::line_galley(p, at, Align2::LEFT_TOP, text, galley, ink_color)
    }


    #[cfg(test)]
    #[test]
    fn m45j_beta_status_labels_match_only_fully_visible_paint() {
        use egui::accesskit::Action;
        for (text, public) in [
            ("Unavailable", true),
            ("No results", true),
            (Note::Rejected.label_for(true, i18n::Lang::English).as_str(), false),
            (Note::TimedOut.label_for(true, i18n::Lang::English).as_str(), false),
        ] {
            for (covered, clipped) in [(false, false), (true, false), (false, true)] {
                let ctx = egui::Context::default();
                ctx.enable_accesskit();
                ui::install_fonts(&ctx);
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(500.0, 250.0));
                let id = Id::new(("m45j-beta-status", text));
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let clip = if clipped {
                        Rect::from_min_max(screen.min, pos2(40.0, screen.bottom()))
                    } else { screen };
                    let p = ui.painter().with_clip_rect(clip);
                    let emit = !covered;
                    if public {
                        beta_readonly_details_with_status(&p, pos2(30.0, 35.0), 250.0, 1.0,
                            40.0, "Versions & betas", text, emit.then_some((&*ui, id)));
                    } else {
                        paint_beta_private_note(ui, &p, pos2(30.0, 35.0), 250.0, 1.0,
                            text, emit.then_some(id));
                    }
                });
                textures.finish(&mut out);
                assert!(out.shapes.iter().any(|s| matches!(&s.shape,
                    egui::Shape::Text(shape) if shape.galley.job.text == text)));
                let tree = out.platform_output.accesskit_update.as_ref().expect("AccessKit tree");
                let visible = !covered && !clipped;
                let exact: Vec<_> = tree.nodes.iter().filter(|(_, n)| n.value() == Some(text)).collect();
                assert_eq!(exact.len(), usize::from(visible), "{text} covered={covered} clipped={clipped}");
                if let Some((node_id, node)) = exact.first().copied() {
                    assert_eq!(*node_id, id.accesskit_id());
                    assert_eq!(node.role(), egui::Role::Label);
                    assert_ne!(tree.focus, *node_id);
                    assert!(!node.supports_action(Action::Focus));
                    assert!(!node.supports_action(Action::Click));
                }
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn m45j_beta_check_copy_reports_online_unavailable_without_network_guess() {
        use client::AppBetaResult as R;
        use i18n::Lang;
        let scope: Scope = (1, 2, 3, 4, 5);
        let now = Instant::now();
        let mut slot = Some(Visit::new(scope, 0, 0));
        let visit = slot.as_mut().unwrap();
        visit.draft.push('x');
        visit.send_check(1, now, |_, _, _| None);
        assert_eq!(visit.note, Some(Note::Unavailable));
        let mut online = Box::<client::State>::default();
        online.link = client::Link::Online;
        let mut offline = Box::<client::State>::default();
        offline.link = client::Link::Offline;
        let check = |note: Note| {
            assert_eq!(note.label_for(online.online(), Lang::English),
                "Could not check the code right now. Enter the code again to retry.");
            assert_eq!(note.label_for(offline.online(), Lang::English),
                "Could not check the code. Try again when online.");
        };
        check(visit.note.unwrap());
        for (frame, result, expected) in [
            (2, R::Unavailable, Note::Unavailable),
            (4, R::Rejected, Note::Rejected),
            (6, R::TimedOut, Note::TimedOut),
            (8, R::SessionChanged, Note::Changed),
        ] {
            visit.draft.push('x');
            let (tx, rx) = tokio::sync::oneshot::channel();
            visit.send_check(frame, now, |_, _, _| Some(rx));
            let receipt = client::AppBetaReceipt {
                owner: scope.0, epoch: scope.1, app_id: scope.2,
                request_id: visit.pending.as_ref().unwrap().request, result,
            };
            assert!(tx.send(receipt).is_ok());
            visit.observe(now, frame + 1);
            assert_eq!(visit.note, Some(expected));
            if expected == Note::Unavailable {
                check(visit.note.unwrap());
            } else {
                assert_eq!(expected.label_for(true, Lang::English), expected.label_for(false, Lang::English));
            }
            assert!(!visit.can_send(frame + 1));
        }
        visit.draft.push('x');
        let (late_tx, late_rx) = tokio::sync::oneshot::channel();
        visit.send_check(10, now, |_, _, _| Some(late_rx));
        let request = visit.pending.as_ref().unwrap().request;
        let next_scope = (scope.0, scope.1, scope.2 + 1, scope.3, scope.4);
        assert_eq!(track_visit(&mut slot, Some(next_scope), 11, 11), Some(scope));
        assert!(late_tx.send(client::AppBetaReceipt {
            owner: scope.0, epoch: scope.1, app_id: scope.2, request_id: request,
            result: R::Rejected,
        }).is_err());
        let next = slot.as_mut().unwrap();
        next.observe(now, 12);
        assert_eq!(next.note, None);
        assert!(!next.can_send(12));
        assert_eq!(beta_private_hold_label(offline.online(), false, false, false), Some(t!("Go online")));
    }

    struct BetaActionLayout {
        rect: Rect,
        caption: Arc<egui::Galley>,
        icon: Option<Arc<egui::Galley>>,
        gap: f32,
        primitive_fits: bool,
    }

    fn beta_action_layout(
        p: &egui::Painter, at: Pos2, width: f32, s: f32, label: &str, icon: &str, primary: bool,
    ) -> BetaActionLayout {
        let ink = SpPalette::HIGH_EMPHASIS;
        let icon = p.layout_no_wrap(icon.to_owned(), w::font(if primary { 18.0 * s } else { 16.0 * s }), ink);
        let primitive_reserve = 36.0 * s + icon.size().x;
        let pad = (14.0 * s).min(width * 0.13);
        // A decorative icon must not leave a one-glyph text column.
        let icon = (width - 2.0 * pad - 8.0 * s - icon.size().x >= 32.0 * s).then_some(icon);
        let gap = if icon.is_some() { 8.0 * s } else { 0.0 };
        let icon_w = icon.as_ref().map_or(0.0, |g| g.size().x);
        let display = if primary { label.to_uppercase() } else { label.to_owned() };
        let font = w::font_bold(if primary { SpTypography::PLAY_BUTTON * s } else { SpTypography::FIELD_LABEL * s });
        let mut job = egui::text::LayoutJob::default();
        job.append(&display, 0.0, egui::TextFormat {
            font_id: font, color: ink, extra_letter_spacing: if primary { s } else { 0.0 }, ..Default::default()
        });
        job.wrap.max_width = (width - 2.0 * pad - icon_w - gap).max(1.0);
        job.wrap.break_anywhere = true;
        let caption = p.layout_job(job);
        let content_h = caption.size().y.max(icon.as_ref().map_or(0.0, |g| g.size().y));
        let nominal_h = paint::row_height(48.0, s);
        let primitive_fits = icon.is_some() && caption.rows.len() == 1
            && width >= paint::MIN_HIT_TARGET_PX && caption.size().x + primitive_reserve <= width
            && content_h + 12.0 * s <= nominal_h;
        let rect = Rect::from_min_size(at, vec2(width, nominal_h.max(content_h + 12.0 * s)));
        BetaActionLayout { rect, caption, icon, gap, primitive_fits }
    }

    fn beta_review_actions(
        p: &egui::Painter, at: Pos2, width: f32, s: f32, cancel: &str, confirm: &str,
    ) -> [BetaActionLayout; 2] {
        let gap = 12.0 * s;
        if width >= 320.0 * s {
            let column = ((width - gap) * 0.5).min(240.0 * s);
            let mut left = beta_action_layout(p, at, column, s, cancel, icons::X, false);
            let mut right = beta_action_layout(p, at + vec2(column + gap, 0.0), column, s, confirm,
                icons::DOWNLOAD, true);
            if left.primitive_fits && right.primitive_fits {
                let height = left.rect.height().max(right.rect.height());
                left.rect.max.y = left.rect.min.y + height;
                right.rect.max.y = right.rect.min.y + height;
                return [left, right];
            }
        }
        let first = beta_action_layout(p, at, width, s, cancel, icons::X, false);
        let second = beta_action_layout(p, pos2(at.x, first.rect.bottom() + gap), width, s,
            confirm, icons::DOWNLOAD, true);
        [first, second]
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_beta_action(
        ui: &Ui, focus: &mut Focus, id: Id, clip: Rect, layout: &BetaActionLayout,
        label: &str, icon: &str, kind: SpButtonKind, s: f32, enabled: bool,
    ) -> bool {
        let rect = layout.rect;
        if enabled && layout.primitive_fits {
            let hit = primitives::sp_button(ui, focus, id, rect, clip, Some(icon), label, kind, None, s);
            record_qa_focus_label(id, rect, clip, hit.focused, label);
            return hit.activated;
        }
        // Wrapped and disabled buttons share the measured visual rectangle.
        // Only an actually enabled action registers the single complete hit.
        let hit = enabled.then(|| focus.item(ui, id, rect, clip, Place::Page));
        let focused = hit.as_ref().is_some_and(|hit| hit.focused);
        let activated = hit.as_ref().is_some_and(|hit| hit.activated);
        if let Some(response) = hit.and_then(|hit| hit.response) {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if enabled { record_qa_focus_label(id, rect, clip, focused, label); }
        if focused { focus.hide_ring(); }
        let p = ui.painter().with_clip_rect(rect.intersect(clip).intersect(ui.clip_rect()));
        let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
        let primary = enabled && kind == SpButtonKind::InstallBlue;
        if primary {
            primitives::sp_horizontal_gradient(&p, rect, cr, SpPalette::INSTALL_GRADIENT_START, SpPalette::INSTALL_GRADIENT_END);
            if focused {
                p.rect_stroke(rect, cr, Stroke::new((2.0 * s).max(1.5), SpPalette::FOCUS_BG), StrokeKind::Inside);
            }
        } else {
            p.rect_filled(rect, cr, if focused { SpPalette::FOCUS_BG } else { SpPalette::GREYNEUTRAL_7 });
        }
        let ink = if !enabled { SpPalette::FIELD_LABEL }
            else if focused && !primary { SpPalette::FOCUS_INK } else { SpPalette::HIGH_EMPHASIS };
        let content_width = layout.caption.size().x
            + layout.icon.as_ref().map_or(0.0, |g| g.size().x + layout.gap);
        let mut x = rect.center().x - content_width * 0.5;
        if let Some(icon) = &layout.icon {
            let bounds = Align2::LEFT_CENTER.anchor_size(pos2(x, rect.center().y), icon.size());
            p.add(egui::Shape::galley_with_override_text_color(bounds.min - icon.rect.min.to_vec2(), icon.clone(), ink));
            x += icon.size().x + layout.gap;
        }
        let bounds = Align2::LEFT_CENTER.anchor_size(pos2(x, rect.center().y), layout.caption.size());
        p.add(egui::Shape::galley_with_override_text_color(bounds.min - layout.caption.rect.min.to_vec2(), layout.caption.clone(), ink));
        // Record only the stable action label, never Beta metadata or paths.
        if enabled { paint::qa_record_control(&p, rect, label); }
        activated
    }

    // Keep the ordinary 40+20+45 CSS bands of the official Beta table.
    // A translated intro/header is measured, not silently ellipsized; any
    // larger band advances the same y coordinate used for row hit geometry.
    fn beta_version_header_for_lang(ui: &Ui, clip: Rect, x: f32, width: f32, form: WideBody, lang: i18n::Lang) -> f32 {
        let p=ui.painter().with_clip_rect(clip);
        let s=form.unit;
        let inset=(12.0*s).min(width*0.08);
        let usable=(width-2.0*inset).max(1.0);
        let title=beta_selection_title(lang);
        let hint=beta_selection_desc(lang);
        let title_g=beta_wrapped_text(&p,&title,w::font(SpTypography::FIELD_LABEL*s),SpPalette::FIELD_LABEL,usable);
        let hint_g=beta_wrapped_text(&p,&hint,w::font(SpTypography::FIELD_DESC*s),SpPalette::GREYNEUTRAL_12,usable);
        let col_name=beta_column_name(lang);
        let col_updated=beta_column_updated(lang);
        if title_g.rows.len()==1 && hint_g.rows.len()==1
            && title_g.size().y+hint_g.size().y+4.0*s<=40.0*s
        {
            let font=w::font_medium(13.0*s);
            let a_w=paint::text_width(&p,&col_name,font.clone());
            let b_w=paint::text_width(&p,&col_updated,font);
            if a_w<=width*0.60 && b_w<=width*0.27 && 40.0*s+a_w+8.0*s+b_w+8.0*s<=width {
                wide_version_header_for_lang(ui,clip,x,width,form,lang);
                return form.versions_start();
            }
        }
        let intro_h=(40.0*s).max(title_g.size().y+hint_g.size().y+6.0*s);
        let intro=Rect::from_min_size(pos2(x,form.first()),vec2(width,intro_h));
        p.rect_filled(intro,primitives::corner_radius(2.0*s),SpPalette::GREYNEUTRAL_6);
        let title_y=intro.top()+2.0*s;
        let hint_y=intro.bottom()-2.0*s;
        paint::line_galley(&p,pos2(x+inset,title_y),Align2::LEFT_TOP,&title,title_g,SpPalette::FIELD_LABEL);
        paint::line_galley(&p,pos2(x+inset,hint_y),Align2::LEFT_BOTTOM,&hint,hint_g,SpPalette::GREYNEUTRAL_12);
        let (old_top,old_h)=form.version_header();
        let header_top=old_top+intro_h-40.0*s;
        let head_left=(40.0*s).min(width*0.18);
        let head_right=(8.0*s).min(width*0.08);
        let date_width=(width*0.27-head_right).max(1.0);
        let name_width=(width-head_left-head_right-date_width-8.0*s).max(1.0);
        let font=w::font_medium(13.0*s);
        let name_g=beta_wrapped_text(&p,&col_name,font.clone(),SpPalette::FIELD_LABEL,name_width);
        let date_g=beta_wrapped_text(&p,&col_updated,font,SpPalette::GREYNEUTRAL_11,date_width);
        let hh=old_h.max(name_g.size().y.max(date_g.size().y)+10.0*s);
        let header=Rect::from_min_size(pos2(x,header_top),vec2(width,hh));
        p.rect_filled(header,CornerRadius::ZERO,SpPalette::GREYNEUTRAL_8);
        paint::line_galley(&p,pos2(x+head_left,header.center().y),Align2::LEFT_CENTER,&col_name,name_g,SpPalette::FIELD_LABEL);
        paint::line_galley(&p,pos2(header.right()-head_right,header.center().y),Align2::RIGHT_CENTER,&col_updated,date_g,SpPalette::GREYNEUTRAL_11);
        header.bottom()+4.5*s
    }

    fn beta_version_header(ui: &Ui, clip: Rect, x: f32, width: f32, form: WideBody) -> f32 {
        beta_version_header_for_lang(ui, clip, x, width, form, i18n::language())
    }

    // Only regression tests inspect the geometry returned by the live painter.
    #[cfg(not(test))]
    type PrivateFieldPaint = ();

    #[cfg(test)]
    #[derive(Clone, Copy, Debug)]
    struct PrivateFieldPaint {
        border: bool,
        caret: Option<Rect>,
        text_origin_x: f32,
        tail_x: f32,
        overflowed: bool,
    }

    /// Paint the private access-code field using ONLY masked bullets (never
    /// plaintext). Keeps highlight fill + inside border while editing or
    /// focused, draws a non-plaintext end caret while editing, and scrolls
    /// overflowing bullets left so the tail remains visible without right-side
    /// truncation.
    fn paint_private_code_field(
        painter: &egui::Painter,
        field: Rect,
        mask: &str,
        editing: bool,
        field_focused: bool,
        unit: f32,
    ) -> PrivateFieldPaint {
        let active = editing || field_focused;
        let fill = if active { Color32::from_rgb(61, 68, 79) }
            else { Color32::from_rgb(49, 51, 56) };
        painter.rect_filled(field, CornerRadius::same(2), fill);
        if active {
            let stroke_w = if editing { (1.5 * unit).max(1.0) } else { 1.0 };
            painter.rect_stroke(field, CornerRadius::same(2),
                Stroke::new(stroke_w, SpPalette::HIGH_EMPHASIS), StrokeKind::Inside);
        }
        let pad_x = (10.0 * unit).min(field.width() * 0.15);
        let pad_y = (4.0 * unit).min(field.height() * 0.15);
        let inner = Rect::from_min_max(
            pos2(field.left() + pad_x, field.top() + pad_y),
            pos2((field.right() - pad_x).max(field.left() + pad_x),
                (field.bottom() - pad_y).max(field.top() + pad_y)),
        );
        let font = w::font(16.0 * unit);
        let caret_w = (2.0 * unit).max(1.5);
        let caret_gap = (2.0 * unit).max(1.0);
        let caret_reserve = if editing { caret_w + caret_gap } else { 0.0 };
        let avail_w = (inner.width() - caret_reserve).max(0.0);
        let galley = painter.layout_no_wrap(mask.to_owned(), font.clone(), SpPalette::HIGH_EMPHASIS);
        let mask_w = galley.size().x;
        let overflowed = !mask.is_empty() && mask_w > avail_w && avail_w > 0.0;
        let mut text_clip_left = inner.left();
        let text_clip_right = (inner.right() - caret_reserve).max(text_clip_left);
        if overflowed {
            let cue = painter.layout_no_wrap("…".to_owned(), font, SpPalette::GREYNEUTRAL_12);
            let cue_w = cue.size().x + 2.0 * unit;
            if text_clip_right - text_clip_left > cue_w + 8.0 * unit {
                let cue_pos = pos2(text_clip_left, inner.center().y - cue.size().y * 0.5);
                painter.with_clip_rect(inner.intersect(painter.clip_rect()))
                    .galley(cue_pos, cue, SpPalette::GREYNEUTRAL_12);
                text_clip_left += cue_w;
            }
        }
        let (text_origin_x, tail_x) = if overflowed {
            (text_clip_right - mask_w, text_clip_right)
        } else {
            (text_clip_left, text_clip_left + mask_w)
        };
        if !mask.is_empty() && text_clip_right > text_clip_left {
            let text_clip = Rect::from_min_max(
                pos2(text_clip_left, inner.top()),
                pos2(text_clip_right, inner.bottom()),
            ).intersect(painter.clip_rect());
            if text_clip.is_positive() {
                let origin = pos2(text_origin_x, inner.center().y - galley.size().y * 0.5);
                painter.with_clip_rect(text_clip).galley(origin, galley, SpPalette::HIGH_EMPHASIS);
            }
        }
        let caret = if editing && inner.width() >= caret_w && inner.height() >= 4.0 {
            let caret_h = (18.0 * unit).min(inner.height()).max(4.0);
            let x = if mask.is_empty() {
                inner.left()
            } else {
                (tail_x + caret_gap).min(inner.right() - caret_w).max(inner.left())
            };
            Some(Rect::from_min_size(
                pos2(x, inner.center().y - caret_h * 0.5),
                vec2(caret_w, caret_h),
            ))
        } else {
            None
        };
        if let Some(rect) = caret {
            painter.with_clip_rect(inner.intersect(painter.clip_rect()))
                .rect_filled(rect, CornerRadius::ZERO, SpPalette::HIGH_EMPHASIS);
        }
        #[cfg(test)]
        { PrivateFieldPaint { border: active, caret, text_origin_x, tail_x, overflowed } }
    }

    fn beta_private_unchanged_copy(lang: i18n::Lang) -> &'static str {
        beta_copy(lang,
            i18n::t!("Private installation authorization unavailable. No installation changes were made.", @lang lang),
            [
                "Private installation authorization unavailable. No installation changes were made.",
                "尚无私密版本安装授权。未更改安装。",
                "Разрешение на закрытую установку недоступно. Установленные файлы не изменены.",
                "Autorisation d’installation privée indisponible. Aucun fichier installé n’a été modifié.",
                "Autorización de instalación privada no disponible. No se modificó la instalación.",
            ],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_private_granted_section(
        painter: &egui::Painter,
        left: f32,
        mut y: f32,
        width: f32,
        unit: f32,
        clip: Rect,
        granted: &[String],
        lang: i18n::Lang,
    ) -> (f32, Option<Rect>) {
        if granted.is_empty() {
            return (y, None);
        }
        let unchanged = beta_private_unchanged_copy(lang);
        let notice = beta_wrapped_text(painter, unchanged, w::font(14.0 * unit),
            SpPalette::FIELD_LABEL, width);
        let notice_rect = paint::line_galley(painter, pos2(left, y), Align2::LEFT_TOP,
            unchanged, notice, SpPalette::FIELD_LABEL);
        y += (24.0 * unit).max(notice_rect.height() + 4.0 * unit);
        let mut rects = Vec::with_capacity(granted.len() + 1);
        rects.push(notice_rect);
        for name in granted {
            let inset = (12.0 * unit).min(width * 0.1);
            let galley = beta_wrapped_text(painter, name, w::font(16.0 * unit),
                SpPalette::HIGH_EMPHASIS, width - 2.0 * inset);
            let row_h = (36.0 * unit).max(galley.size().y + 12.0 * unit);
            let row = Rect::from_min_size(pos2(left, y), vec2(width, row_h));
            painter.rect_filled(row, CornerRadius::same(2), SpPalette::GREYNEUTRAL_6);
            paint::line_galley(&painter.with_clip_rect(row.intersect(clip)),
                pos2(left + inset, row.center().y), Align2::LEFT_CENTER, name,
                galley, SpPalette::HIGH_EMPHASIS);
            rects.push(row);
            y = row.bottom() + 4.0 * unit;
        }
        (y, WideBody::beta_result_bounds(rects))
    }

    fn beta_code_controls(
        painter: &egui::Painter, x: f32, y: f32, width: f32,
        unit: f32, hit_floor: f32, label: &str,
    ) -> (Rect, Rect, Arc<egui::Galley>) {
        let gap = 10.0 * unit;
        let font = w::font_bold(SpTypography::FIELD_LABEL * unit);
        let preferred = (160.0 * unit).max(paint::text_width(painter, label, font.clone()) + 28.0 * unit);
        let stacked = width < 140.0 * unit + gap + preferred;
        let button_w = if stacked { width } else { preferred };
        let pad = (14.0 * unit).min(button_w * 0.16);
        let caption = beta_wrapped_text(painter, label, font,
            SpPalette::HIGH_EMPHASIS, button_w - 2.0 * pad);
        let field_h = (40.0 * unit).max(hit_floor);
        let button_h = field_h.max(caption.size().y + 12.0 * unit);
        let field = Rect::from_min_size(pos2(x, y), vec2(
            if stacked { width } else { width - gap - button_w },
            if stacked { field_h } else { button_h },
        ));
        let check = Rect::from_min_size(
            if stacked { pos2(x, field.bottom() + gap) } else { pos2(field.right() + gap, y) },
            vec2(button_w, button_h),
        );
        (field, check, caption)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_wrapped_beta_check(
        ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect, label: &str,
        caption: &Arc<egui::Galley>, enabled: bool,
    ) -> bool {
        let hit = enabled.then(|| focus.item(ui, id, rect, clip, Place::Page));
        let focused = hit.as_ref().is_some_and(|hit| hit.focused);
        let activated = hit.as_ref().is_some_and(|hit| hit.activated);
        if enabled { record_qa_focus_label(id, rect, clip, focused, label); }
        if focused { focus.hide_ring(); }
        if let Some(response) = hit.and_then(|hit| hit.response) {
            response.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        let fill = if focused { SpPalette::FOCUS_BG } else { Color32::from_rgb(59, 62, 67) };
        let ink = if focused { SpPalette::FOCUS_INK }
            else if enabled { SpPalette::HIGH_EMPHASIS }
            else { Color32::from_rgb(139, 146, 154) };
        let p = ui.painter().with_clip_rect(rect.intersect(clip));
        p.rect_filled(rect, CornerRadius::same(2), fill);
        paint::line_galley(&p, rect.center(), Align2::CENTER_CENTER, label, caption.clone(), ink);
        activated
    }

    #[derive(Clone, Copy)]
    struct PublicBetaReview {
        signature: Id,
        opened_frame: u64,
        opener: Id,
        presented_frame: u64,
        presentation: Id,
    }

    impl PublicBetaReview {
        fn follows_presentation(self, frame: u64) -> bool {
            frame.checked_sub(self.presented_frame).is_some_and(|age| age <= 1)
        }

        fn accepts_new_input(self, frame: u64, presentation: Id) -> bool {
            frame > self.opened_frame
                && self.presented_frame.checked_add(1) == Some(frame)
                && self.presentation == presentation
        }
    }

    // Presence in the focus graph is independent of the fresh-input fence.
    // Use the same opener for return focus and for the actual painted action.
    fn beta_review_opener(switch: Option<Id>, live_signature: Option<Id>,
        review_available: bool) -> Option<(Id, Id)>
    {
        switch.zip(live_signature).filter(|_| review_available)
    }

    fn beta_focus_return(receipt: Option<PublicBetaReview>, live_switch: Option<(Id, Id)>,
        selected: Option<Id>, rail: Id) -> Id
    {
        receipt.zip(live_switch)
            .filter(|(old, (current, scope))| old.opener == *current && old.signature == *scope)
            .map(|(old, _)| old.opener)
            .or_else(|| live_switch.map(|(current, _)| current).filter(|_| receipt.is_none()))
            .or(selected)
            .unwrap_or(rail)
    }

    // A receipt is for this exact frozen preview and this exact copy/visit, not
    // for a previously selected name. None is a change, not a recoverable click.
    fn public_beta_still_current(
        frozen: &manage::BetaSwitchPreview,
        receipt: Option<PublicBetaReview>,
        live: Option<(&manage::BetaSwitchPreview, Id)>,
        frame: u64,
    ) -> bool {
        receipt.zip(live).is_some_and(|(receipt, (preview, scope))| {
            receipt.signature == scope && frozen == preview && receipt.follows_presentation(frame)
        })
    }

    #[cfg(test)]
    fn w52_m26a_beta_review_requires_a_continuously_presented_current_surface() {
        let scope = Id::new(("fixture-connection-floor", 1_u64));
        let first = Id::new(("fixture-scale", 100_u16, 100_u16));
        let changed = Id::new(("fixture-scale", 142_u16, 150_u16));
        let opened = PublicBetaReview { signature: scope, opened_frame: 20,
            opener: Id::new("fixture-opener"), presented_frame: 20, presentation: first };
        assert!(!opened.accepts_new_input(20, first)); // Opening A is not consent.
        assert!(opened.accepts_new_input(21, first));
        assert!(!opened.accepts_new_input(21, changed)); // Same footprint is not enough.
        assert!(!opened.follows_presentation(22)); // The review disappeared.
        assert!(!opened.follows_presentation(19));
        let redrawn = PublicBetaReview { presented_frame: 21, presentation: changed, ..opened };
        assert!(!redrawn.accepts_new_input(21, changed)); // Same-frame rerender.
        assert!(redrawn.accepts_new_input(22, changed));
        assert!(!redrawn.accepts_new_input(22, first));
        assert_eq!(beta_focus_return(Some(redrawn), Some((opened.opener, scope)),
            None, Id::new("fixture-rail")), opened.opener); // Reflow did not replace its opener.
    }

    #[cfg(test)]
    fn w53_m48h_beta_back_restores_live_opener_on_fenced_repaint() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let opener = Id::unique("fixture-m48h-switch");
        let branch = Id::unique("fixture-m48h-current-branch");
        let rail = Id::unique("fixture-m48h-betas-tab");
        let scope = Id::unique("fixture-m48h-catalog-and-owner");
        let receipt = PublicBetaReview { signature: scope, opened_frame: 7, opener,
            presented_frame: 8, presentation: scope };

        // Physical Back has already closed the review. Its first body paint
        // may recreate the private section, consuming input for that frame.
        // The same public action is nevertheless still present and must win
        // over the rail. No native branch selection or check is attempted.
        let mut observed = None;
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO, egui::vec2(480.0, 240.0))), ..Default::default() };
        let mut output = ctx.run_ui(input, |ui| {
            let current = beta_review_opener(Some(opener), Some(scope), true);
            let back = beta_focus_return(Some(receipt), current, None, rail);
            ui.ctx().memory_mut(|memory| memory.request_focus(back));
            let rect = egui::Rect::from_min_size(egui::pos2(20.0, 72.0), egui::vec2(128.0, 44.0));
            let click = ui.interact(rect, opener, egui::Sense::click());
            observed = Some((back, click.has_focus(), click.clicked()));
        });
        textures.finish(&mut output);
        assert_eq!(observed, Some((opener, true, false)),
            "do not lose the exact painted opener during the input fence");
        assert!(!public_beta_can_send(true, true, false, false), "the fenced input cannot submit");
        assert!(!public_beta_can_send(true, true, true, true), "Cancel always wins");

        // A different release or owner cannot adopt the old review's focus.
        let refreshed = beta_review_opener(Some(opener), Some(scope.with("refreshed-release")), true);
        assert_eq!(beta_focus_return(Some(receipt), refreshed, Some(branch), rail), branch);
        let other_owner = beta_review_opener(Some(opener), Some(scope.with("other-owner")), true);
        assert_eq!(beta_focus_return(Some(receipt), other_owner, None, rail), rail);
        let offline = beta_review_opener(Some(opener), None, true);
        let private_busy = beta_review_opener(Some(opener), Some(scope), false);
        for blocked in [offline, private_busy] {
            assert_eq!(beta_focus_return(Some(receipt), blocked, None, rail), rail);
        }
    }

    #[cfg(test)]
    fn m49r_beta_preference_cancel_and_withdrawal_require_a_fresh_review() {
        let app = 701;
        let snapshot = model::OwnedApp {
            app_id: app,
            branches: vec![model::Branch {
                name: "fixture-preview".into(), build_id: 23, updated: 101,
                ..Default::default()
            }],
            depots: vec![model::DepotInfo {
                id: 17, manifests: vec![("fixture-preview".into(), 31, 200)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let withdrawn = model::OwnedApp { app_id: app, ..Default::default() };
        let scope = Id::unique("fixture-beta-catalog");
        let opener = beta_branch_id(app, "fixture-preview").with("switch");
        let rail = GamePropertiesTab::Betas.id();
        let presentation = Id::unique("fixture-beta-presentation");
        let preview = manage::BetaSwitchPreview {
            app_id: app, from_branch: "public".into(), from_build: 19,
            to_branch: "fixture-preview".into(), to_build: 23,
            to_description: String::new(),
            current_bytes: 190,
            target_path: std::path::PathBuf::from("synthetic-install"),
            estimated_target_bytes: 200,
        };
        let original = public_beta_pick_signature(&snapshot, app, "fixture-preview", scope, "public").unwrap();
        let refreshed = public_beta_pick_signature(&snapshot, app, "fixture-preview", scope, "fixture-other").unwrap();
        assert_ne!(original, refreshed, "same row/manifest cannot retain the old preference ticket");

        let old = PublicBetaReview { signature: original, opened_frame: 4, opener,
            presented_frame: 5, presentation };
        let fresh = PublicBetaReview { signature: refreshed, opened_frame: 9, opener,
            presented_frame: 10, presentation };
        let cases = [
            (6, Some(old), Some(original), true, opener, false),
            (6, Some(old), Some(refreshed), false, rail, false),
            (7, Some(old), public_beta_pick_signature(&withdrawn, app, "fixture-preview", scope, "public"), false, rail, false),
            (8, Some(old), Some(original), false, opener, false),
            (11, Some(fresh), Some(refreshed), false, opener, true),
        ];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (frame, review, signature, cancelled, expected_focus, expected_send) in cases {
            let mut observed = None;
            let mut frame_output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let live_opener = beta_review_opener(Some(opener), signature, true);
                let target = beta_focus_return(review, live_opener, None, rail);
                ui.ctx().memory_mut(|memory| memory.request_focus(target));
                let rect = egui::Rect::from_min_size(egui::pos2(8.0, 8.0), egui::vec2(128.0, 44.0));
                let control = ui.interact(rect, target, egui::Sense::click());
                let live = public_beta_still_current(&preview, review,
                    signature.map(|s| (&preview, s)), frame);
                let fresh_input = review.is_some_and(|receipt| receipt.accepts_new_input(frame, presentation));
                observed = Some((target, control.has_focus(),
                    public_beta_can_send(live, true, cancelled, fresh_input)));
            });
            textures.finish(&mut frame_output);
            assert_eq!(observed, Some((expected_focus, true, expected_send)), "beta frame {frame}");
        }
    }


    #[cfg(test)]
    fn m54j_beta_review_reorder_is_benign_but_equal_total_manifest_redistribution_retires() {
        let app = 701;
        let branch = "fixture-preview";
        let snapshot = model::OwnedApp {
            app_id: app,
            branches: vec![model::Branch { name: branch.into(), build_id: 23, updated: 101,
                ..Default::default() }, model::Branch { name: "fixture-other".into(), build_id: 24,
                ..Default::default() }],
            depots: vec![
                model::DepotInfo { id: 17, manifests: vec![(branch.into(), 31, 100)], ..Default::default() },
                model::DepotInfo { id: 18, manifests: vec![(branch.into(), 32, 200)], ..Default::default() },
            ], ..Default::default()
        };
        let mut reordered = snapshot.clone();
        reordered.branches.reverse();
        reordered.depots.reverse();
        let mut refreshed = reordered.clone();
        refreshed.depots[0].manifests[0].2 = 150;
        refreshed.depots[1].manifests[0].2 = 150;
        // Same branch/build/GIDs and even same visible aggregate estimate,
        // but independently changed manifest byte evidence for both depots.
        let preview = manage::BetaSwitchPreview {
            app_id: app, from_branch: "public".into(), from_build: 19,
            to_branch: branch.into(), to_build: 23, to_description: String::new(),
            current_bytes: 250, target_path: std::path::PathBuf::from("synthetic-install"),
            estimated_target_bytes: 300,
        };
        let mut other_app = reordered.clone();
        other_app.app_id = 702;
        let view = Id::unique(("m54j-visit", app));
        let signature = |catalog| public_beta_pick_signature(catalog, app, branch, view, "public");
        let original = signature(&snapshot).expect("complete unique manifests");
        assert_eq!(signature(&reordered), Some(original), "list arrival order is not a branch change");
        let changed = signature(&refreshed).expect("still an eligible branch");
        assert_ne!(changed, original, "equal total bytes cannot conceal changed individual depot evidence");
        assert_eq!(signature(&other_app), None);
        let opener = beta_branch_id(app, branch).with("switch");
        let rail = GamePropertiesTab::Betas.id();
        let presented = Id::unique("m54j-beta-presentation");
        let receipt = PublicBetaReview {signature: original, opener, opened_frame: 4,
            presented_frame: 5, presentation: presented};
        let fresh = PublicBetaReview {signature: changed, opener, opened_frame: 8,
            presented_frame: 9, presentation: presented};
        let cases = [
            (6, Some(receipt), Some(original), true, false, opener),
            (6, Some(receipt), Some(original), false, true, opener),
            (6, Some(receipt), Some(changed), false, false, rail),
            (6, Some(receipt), None, false, false, rail),
            (10, Some(fresh), Some(changed), false, true, opener),
        ];
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        for (frame, review, live, cancel, may_send, focus) in cases {
            let mut observed = None;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let target = beta_focus_return(review, beta_review_opener(Some(opener), live, true), None, rail);
                ui.ctx().memory_mut(|mem| mem.request_focus(target));
                let rect = egui::Rect::from_min_size(egui::pos2(8.0,8.0), egui::vec2(140.0,44.0));
                let hit = ui.interact(rect, target, egui::Sense::click());
                let current = public_beta_still_current(&preview, review, live.map(|s| (&preview,s)), frame);
                let fresh = review.is_some_and(|r| r.accepts_new_input(frame, presented));
                observed = Some((target, hit.has_focus(), public_beta_can_send(current,true,cancel,fresh)));
            });
            textures.finish(&mut out);
            assert_eq!(observed, Some((focus,true,may_send)));
        }
    }

    #[cfg(test)]
    fn m49r_beta_buffered_private_reply_is_discarded_on_same_scope_reentry() {
        use client::AppBetaResult as R;
        let scope: Scope = (1, 2, 701, 4, 5);
        let now = Instant::now();
        let mut slot = None;
        assert_eq!(track_visit(&mut slot, Some(scope), 8, 8), None);
        let (old_tx, old_rx) = tokio::sync::oneshot::channel();
        let old = slot.as_mut().unwrap();
        old.pending = Some(Pending { request: 91, deadline: now + RECEIPT_TTL, recv: old_rx });
        old.last_request = Some(91);
        old.note = Some(Note::Checking);
        let receipt = |request_id, result| client::AppBetaReceipt {
            owner: scope.0, epoch: scope.1, app_id: scope.2, request_id, result,
        };
        assert!(old_tx.send(receipt(91, R::Granted(vec!["fixture-retired".into()]))).is_ok());

        // Even a fully buffered reply is not a live receipt after the form closes.
        assert_eq!(track_visit(&mut slot, None, 9, 9), Some(scope));
        assert!(slot.is_none());
        assert_eq!(track_visit(&mut slot, Some(scope), 10, 10), None);
        let current = slot.as_mut().unwrap();
        current.observe(now, 10);
        assert!(current.pending.is_none() && current.note.is_none());
        assert!(current.granted_names().is_empty());

        let (tx, rx) = tokio::sync::oneshot::channel();
        current.pending = Some(Pending { request: 92, deadline: now + RECEIPT_TTL, recv: rx });
        current.last_request = Some(92);
        current.note = Some(Note::Checking);
        current.observe(now, 11);
        assert_eq!(current.note, Some(Note::Checking));
        assert!(tx.send(receipt(92, R::Granted(vec!["fixture-current".into()]))).is_ok());
        current.observe(now, 12);
        assert_eq!(current.note, Some(Note::Granted));
        assert_eq!(current.granted_names(), ["fixture-current"]);
        assert!(current.pending.is_none());
        assert!(!current.can_send(12));
    }



    // Match the platform of Library's real preference and install-plan handlers.
    const PUBLIC_BETA_MUTATION_AVAILABLE: bool =
        cfg!(all(target_os = "linux", target_arch = "aarch64"));

    fn public_beta_action_owner(owner: Option<model::SteamId>) -> Option<model::SteamId> {
        owner.filter(|_| PUBLIC_BETA_MUTATION_AVAILABLE)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn public_beta_can_send(current: bool, confirmed: bool, cancelled: bool, fresh: bool) -> bool {
        current && confirmed && !cancelled && fresh
    }


    fn retire_unpainted(slot: &mut Option<Visit>, pass: u64, focused: bool) {
        if !focused || slot.as_ref().is_some_and(|visit| visit.last_pass != pass) {
            *slot = None;
        }
    }
    #[cfg(test)]
    fn w52_beta_manual_scale_missing_readbacks() {
        let mut catalog: Vec<_> = (0..72).map(|n| model::Branch {
            name: format!("synthetic-long-public-version-{n}"),
            description: "Synthetic update description. ".repeat(4),
            build_id: n + 100,
            ..Default::default()
        }).collect();
        catalog.push(model::Branch { name: "synthetic-protected".into(), password: true,
            build_id: 999, ..Default::default() });
        let public = beta_table_rows(&catalog, "synthetic-protected", "retired", true);
        assert_eq!(public.len(), 72);
        assert!(!public.iter().any(|b|b.password));
        let first = public[0];
        assert_eq!(beta_missing_readbacks(&public, Some((&first.name, first.build_id)), None),
            (None, false));
        assert_eq!(beta_missing_readbacks(&public, Some((&first.name, 7)), Some(&first.name)),
            (Some(7), false));
        assert_eq!(beta_missing_readbacks(&public, Some(("synthetic-protected", 9)), Some("retired")),
            (Some(9), true));
        assert_eq!(beta_missing_readbacks(&[], None, None), (None, false));
        assert_eq!(beta_missing_readbacks(&[], Some(("unknown", 0)), Some("")),
            (None, false));

        for scale in [1.0, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let bounds = Rect::from_min_size(Pos2::ZERO, vec2(180.0, 500.0));
            let heading = "Current installed game version with a very long local-language caption";
            let state = "Unavailable"; // no substitute branch in an empty list
            let mut row = Rect::NOTHING;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |u| {
                row = beta_readonly_details(u.painter(), pos2(4.0, 8.0), 160.0,
                    scale, 44.0, heading, state);
            });
            textures.finish(&mut out);
            let ink: Vec<_> = out.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if [heading, state].contains(&t.galley.job.text.as_str()) => {
                    assert!(!t.galley.elided);
                    assert!(row.expand(1.0).contains_rect(t.visual_bounding_rect()));
                    Some(t.visual_bounding_rect())
                }
                _ => None,
            }).collect();
            assert_eq!(ink.len(), 2);
            assert!(ink[0].bottom() < ink[1].top(), "separate measured status lines");
        }
    }

    #[cfg(test)]
    fn w53_public_beta_choice_failure_is_pinned_and_does_not_clear_review() {
        use i18n::Lang::{English, SimplifiedChinese};
        for (lang, scale) in [(English, 1.0), (English, 1.5), (SimplifiedChinese, 1.0), (SimplifiedChinese, 1.5)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(420.0, 310.0));
            let body = Rect::from_min_size(pos2(34.0, 72.0), vec2(175.0, 165.0));
            let review_key = Id::unique("synthetic-independent-review");
            let key = Id::unique("synthetic-choice");
            let selection = Id::unique(("viewer", 5, "visit", 7, "A", "B", 110_u64));
            let now = Instant::now();
            let failure = beta_choice_not_saved_copy(lang);
            let review = beta_review_changed_copy(lang);
            assert_ne!(failure, review);
            for step in 0..4 {
                let mut rect = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |u| {
                    if step == 0 {
                        beta_choice_failure_outcome(u.ctx(), key, false, "B".into(), selection, now);
                    }
                    if step == 1 {
                        // An independently retired review still owns its own feedback.
                        u.ctx().data_mut(|d| d.insert_temp(review_key, true));
                    }
                    if step == 2 {
                        beta_choice_failure_outcome(u.ctx(), key, true, "B".into(), selection, now);
                    }
                    if beta_current_choice_failure(u.ctx(), key, now, |name|
                        (name == "B").then_some(selection)
                    ).is_some() {
                        let y = if step == 0 { body.bottom() - 34.0 } else { body.top() };
                        let active = Rect::from_min_size(pos2(body.left(), y), vec2(body.width(), 34.0));
                        rect = paint_beta_choice_failure(u.painter(), body, Some(active), scale, lang);
                    }
                    if u.ctx().data(|d| d.get_temp::<bool>(review_key)) == Some(true) {
                        u.painter().text(pos2(4.0, 8.0), Align2::LEFT_TOP, review,
                            w::font(14.0 * scale), SpPalette::FIELD_LABEL);
                    }
                });
                textures.finish(&mut out);
                let failure_ink = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == failure => {
                        assert!(!text.galley.elided);
                        assert!(body.contains_rect(text.visual_bounding_rect()));
                        Some(())
                    }
                    _ => None,
                }).count();
                let review_ink = out.shapes.iter().filter(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text == review)).count();
                assert_eq!(failure_ink, usize::from(step <= 1));
                assert_eq!(review_ink, usize::from(step >= 1));
                if let Some(rect) = rect {
                    assert!(body.contains_rect(rect));
                    if step == 0 { assert!(rect.bottom() < body.bottom() - 34.0, "{lang:?} {scale}: {rect:?} overlaps bottom row in {body:?}"); }
                    else { assert!(rect.top() > body.top() + 34.0, "{lang:?} {scale}: {rect:?} overlaps top row in {body:?}"); }
                }
            }
        }
    }

    #[cfg(test)]
    fn w53_public_beta_choice_failure_retires_without_revival() {
        let ctx = egui::Context::default();
        let key = Id::unique("synthetic-failure");
        let now = Instant::now();
        let original = Id::unique((1_u64, 5_u64, 21_u64, "A", "B"));
        for replacement in [
            Some(Id::unique((2_u64, 5_u64, 21_u64, "A", "B"))), // account
            Some(Id::unique((1_u64, 6_u64, 21_u64, "A", "B"))), // connection
            Some(Id::unique((1_u64, 5_u64, 22_u64, "A", "B"))), // visit
            Some(Id::unique((1_u64, 5_u64, 21_u64, "C", "B"))), // readback
            None, // closed, covered, or target no longer valid
        ] {
            beta_choice_failure_outcome(&ctx, key, false, "B".into(), original, now);
            assert!(beta_current_choice_failure(&ctx, key, now, |_| replacement).is_none());
            assert!(beta_current_choice_failure(&ctx, key, now, |_| Some(original)).is_none());
        }
        beta_choice_failure_outcome(&ctx, key, false, "B".into(), original, now);
        assert!(beta_current_choice_failure(&ctx, key, now + BETA_CHOICE_FAILURE_TTL,
            |_| Some(original)).is_none());

        beta_choice_failure_outcome(&ctx, key, false, "B".into(), original, now);
        let mut textures = crate::test_textures::FrameTextures::default();
        for _ in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |_| ());
            textures.finish(&mut out);
        }
        assert!(beta_current_choice_failure(&ctx, key, now, |_| Some(original)).is_none(),
            "returning after a frame gap cannot replay the old failure");
    }

    #[cfg(test)]
    fn w52_beta_manual_scale_footer_reflow() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 240.0));
        let old = Rect::from_min_size(pos2(50.0, 155.0), vec2(168.0, 48.0));
        let new = Rect::from_min_size(pos2(50.0, 203.0), vec2(168.0, 72.0));
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let id = Id::new("w52-beta-scale-switch");
        let proof = Id::new("w52-beta-scale-install-proof");
        let mut focus = Focus::default();
        for (rect, press, must_reveal) in [(old, false, false), (new, true, true)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |u| {
                focus.begin(u, None, press);
                focus.current = Some(id);
                focus.by_pointer = false;
                beta_reveal_changed_placement(u, &mut focus, id, rect, screen,
                    Some(proof), 900.0, false, true);
                assert_eq!(focus.moved, must_reveal);
                if must_reveal {
                    assert!(!focus.controller_press_on(id), "old confirm can only reveal");
                }
            });
            textures.finish(&mut out);
        }
    }

    #[cfg(test)]
    fn w52_m24c_beta_current_subscription_reflow_keeps_same_branch_visible() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 700.0));
        let clip = Rect::from_min_size(pos2(20.0, 10.0), vec2(220.0, 180.0));
        let visit = (Some(7), 3, (11, 19));
        let id = Id::new(("bp-manage-beta", 10_u32, "synthetic-same-branch"));
        let mut catalog = model::OwnedApp {
            app_id: 10,
            branches: vec![model::Branch {
                name: "synthetic-same-branch".into(), build_id: 101, ..Default::default()
            }],
            depots: vec![model::DepotInfo {
                id: 11, manifests: vec![("public".into(), 3, 45),
                    ("synthetic-same-branch".into(), 31, 45)], ..Default::default()
            }],
            ..Default::default()
        };
        let actor = Id::new("m24c synthetic current subscription");
        let first_signature = public_beta_pick_signature(&catalog, 10, "synthetic-same-branch", actor, "public").unwrap();
        catalog.branches[0].build_id = 102;
        catalog.branches[0].description = "Synthetic release notes changed".into();
        let next_signature = public_beta_pick_signature(&catalog, 10, "synthetic-same-branch", actor, "synthetic-same-branch").unwrap();
        let first = beta_branch_placement_scope(visit, 10, Some(first_signature));
        let next = beta_branch_placement_scope(visit, 10, Some(next_signature));
        assert_ne!(first_signature, next_signature);
        catalog.depots[0].manifests[1].1 = 0;
        assert!(public_beta_pick_signature(&catalog, 10, "synthetic-same-branch", actor, "public").is_none());
        assert_eq!(first, next);
        assert_ne!(next, beta_branch_placement_scope((Some(8), 3, (11, 19)), 10, Some(next_signature)));
        assert_ne!(next, beta_branch_placement_scope((Some(7), 4, (11, 19)), 10, Some(next_signature)));
        assert_eq!(beta_branch_placement_scope(visit, 10, None), None);
        let mut focus = Focus::default();
        focus.current = Some(id);
        for (scope, description, press, reflow) in [
            (first, "Known".to_owned(), false, false),
            (next, "Long asynchronous synthetic subscription readback ".repeat(12), true, true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.begin(ui, None, press);
                let prior = beta_readonly_details(ui.painter(), clip.min, clip.width(), 1.5,
                    48.0, "Synthetic installed version", &description);
                let target = Rect::from_min_size(pos2(clip.left(), prior.bottom()), vec2(clip.width(), 48.0));
                assert_eq!(complete_row_clip(target, clip), !reflow);
                beta_reveal_changed_placement(ui, &mut focus, id, target, clip, scope,
                    0.0, false, true);
                assert_eq!(focus.current, Some(id));
                assert_eq!(focus.moved, reflow);
                if reflow { assert!(!focus.controller_press_on(id)); }
            });
            textures.finish(&mut out);
        }
    }

    #[cfg(test)]
    fn m29yn_betas_reopen_manifest_refresh_and_copy_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let lib_a = dir.path().join("lib_a");
        let lib_b = dir.path().join("lib_b");
        let install_a = lib_a.join("steamapps").join("common").join("Sample");
        let install_b = lib_b.join("steamapps").join("common").join("Sample");
        std::fs::create_dir_all(&install_a).unwrap();
        std::fs::create_dir_all(&install_b).unwrap();
        let acf_a = lib_a.join("steamapps").join("appmanifest_42.acf");
        let v1 = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"3001\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"alpha\"\n\t}\n}\n";
        let v2 = "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"buildid\"\t\t\"3002\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\"\t\t\"bravo\"\n\t}\n}\n";
        assert_eq!(v1.len(), v2.len());
        std::fs::write(&acf_a, v1).unwrap();

        let make = |lib: &std::path::Path, install: &std::path::Path| model::InstalledGame {
            app_id: 42,
            name: "Sample".into(),
            library: lib.to_path_buf(),
            install_dir: install.to_path_buf(),
            size_on_disk: 4096,
            last_updated: Some(1_700_000_000),
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let copy_a = make(&lib_a, &install_a);
        let copy_b = make(&lib_b, &install_b);
        let libs = vec![lib_a.clone(), lib_b.clone()];
        let mut manage = manage::ManageState::default();
        manage.refresh_betas_manifest_on_entry(42, Some(&copy_a), &libs, false, (1, 1), 10);
        assert_eq!(beta_proven_installed(true, 42, Some(&copy_a), &manage), Some((3001, "alpha")));
        assert_eq!(beta_proven_installed(true, 42, Some(&copy_b), &manage), None);
        assert_eq!(beta_proven_installed(false, 42, Some(&copy_a), &manage), None);

        // Exit Betas and re-enter within 10s after same-size/same-stamp manifest update.
        manage.clear_betas_visit();
        std::fs::write(&acf_a, v2).unwrap();
        manage.refresh_betas_manifest_on_entry(42, Some(&copy_a), &libs, false, (1, 2), 14);
        assert_eq!(beta_proven_installed(true, 42, Some(&copy_a), &manage), Some((3002, "bravo")));
        assert_eq!(
            beta_version_status(("bravo", 3002), "bravo", Some(("bravo", 3002)), Some("bravo")),
            Some(BetaVersionStatus::Installed),
        );
    }

    #[cfg(test)]
    fn beta_same_name_catalog_paints_exact_readback_in_both_layouts() {
        let dir = tempfile::tempdir().unwrap();
        let install = dir.path().join("steamapps").join("common").join("Synthetic");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(dir.path().join("steamapps").join("appmanifest_42.acf"),
            "\"AppState\"\n{\n\t\"appid\" \"42\"\n\t\"buildid\" \"101\"\n\t\"UserConfig\"\n\t{\n\t\t\"BetaKey\" \"preview-2026\"\n\t}\n}\n").unwrap();
        let copy = model::InstalledGame {
            app_id: 42, name: "Synthetic".into(), library: dir.path().to_path_buf(),
            install_dir: install, size_on_disk: 4096, last_updated: Some(1_700_000_000),
            last_update_bytes: None, last_played: None, playtime_minutes: None,
            state: model::InstallState::Installed,
        };
        let mut manage = manage::ManageState::default();
        manage.refresh_betas_manifest_on_entry(
            42, Some(&copy), std::slice::from_ref(&copy.library), false, (1, 1), 10,
        );
        let proof = beta_proven_installed(true, 42, Some(&copy), &manage)
            .map(|(build, branch)| (branch, build));
        assert_eq!(proof, Some(("preview-2026", 101)));
        let chosen = "preview-2026";
        let scale = 1.42;
        let lang = i18n::Lang::SimplifiedChinese;
        let label = |status| beta_status_label_for_lang(status, lang);
        let installed = label(BetaVersionStatus::Installed);
        let current = label(BetaVersionStatus::CurrentInstalled);
        let selected = label(BetaVersionStatus::Selected);
        let hidden = "synthetic-protected-release";
        for wide in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let width = (if wide { 720.0 } else { 340.0 }) * scale;
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(width + 36.0, 320.0));
            let mut focus = Focus::default();
            let radio = beta_branch_id(copy.app_id, chosen);
            let mut prior_scope = None;
            for (frame, build) in [101_u64, 203, 101].into_iter().enumerate() {
                let branches = [
                    model::Branch { name: chosen.into(), build_id: build, ..Default::default() },
                    model::Branch { name: hidden.into(), build_id: 101, password: true, ..Default::default() },
                ];
                let rows = beta_table_rows(&branches, chosen, chosen, true);
                assert_eq!(rows.len(), 1);
                let row = rows[0];
                let id = beta_branch_id(copy.app_id, &row.name);
                let scope = beta_branch_input_scope(Id::new("synthetic-beta-visit"), row);
                if let Some(previous) = prior_scope {
                    assert_ne!(previous, scope, "transaction identity still includes the catalog build");
                }
                prior_scope = Some(scope);
                let status = beta_version_status((&row.name, row.build_id), chosen, proof, Some(chosen))
                    .map(label);
                let is_selected = chosen == row.name;
                let (unrepresented, unavailable) = beta_missing_readbacks(&rows, proof, Some(chosen));
                assert!(!unavailable);
                let rect = Rect::from_min_size(pos2(8.0, 12.0), vec2(width, 62.0 * scale));
                let mut input = egui::RawInput {
                    screen_rect: Some(screen), time: Some(frame as f64 / 60.0), ..Default::default()
                };
                input.viewports.entry(egui::ViewportId::ROOT).or_default()
                    .native_pixels_per_point = Some(scale);
                let mut acted = false;
                let mut out = ctx.run_ui(input, |ui| {
                    focus.begin(ui, None, false);
                    if frame == 0 { focus.current = Some(radio); }
                    if wide {
                        acted = wide_version_row_for_lang(ui, &mut focus, id, rect, screen, row,
                            status, is_selected, 0, scale, lang);
                    } else {
                        beta_readonly_compact_row_for_lang(ui, rect, screen, row, status, is_selected, 0,
                            false, scale, lang);
                        acted = focus.item(ui, id, rect, screen,
                            crate::bigpicture::focus::Place::Page).activated;
                    }
                    focus.end(&[radio], radio);
                    if let Some(build) = unrepresented {
                        beta_readonly_details(ui.painter(), pos2(8.0, rect.bottom() + 8.0),
                            width, scale, 44.0, current, &format!("#{build}"));
                    }
                });
                textures.finish(&mut out);
                assert!(!acted && is_selected && id == radio && focus.current == Some(radio));
                let ink: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                }).collect();
                assert!(!ink.iter().any(|text| text.contains(hidden) || text.contains("#203")));
                assert!(ink.contains(&chosen));
                if build == 101 {
                    assert_eq!((status, unrepresented), (Some(installed), None));
                    assert!(ink.iter().any(|text| text.contains(installed)));
                    assert!(!ink.contains(&"#101"));
                } else {
                    assert_eq!((status, unrepresented), (Some(selected), Some(101)));
                    assert!(ink.iter().any(|text| text.contains(selected)));
                    assert!(ink.contains(&current) && ink.contains(&"#101"));
                    assert!(!ink.contains(&installed));
                }
            }
        }
    }

    #[cfg(test)]
    fn w53_compact_public_beta_paints_current_description_and_retires_old_press() {
        use i18n::Lang::{English, SimplifiedChinese};

        for (lang, old, current) in [
            (English, "Old notes", "New notes"),
            (SimplifiedChinese, "旧版说明", "新版说明"),
        ] {
            for odin_body in [false, true] {
                for scale in [1.0_f32, 1.42] {
                    let ctx = egui::Context::default();
                    let mut textures = crate::test_textures::FrameTextures::default();
                    ui::install_fonts(&ctx);
                    let mut focus = Focus::default();
                    let rail = GamePropertiesTab::Betas.id();
                    let app = 42;
                    let row_id = beta_branch_id(app, "public");
                    let mut owned = model::OwnedApp {
                        app_id: app,
                        branches: vec![
                            model::Branch { name: "public".into(), build_id: 100,
                                updated: 1_677_801_600, ..Default::default() },
                            model::Branch { name: "preview".into(), build_id: 91, ..Default::default() },
                        ],
                        depots: vec![model::DepotInfo {
                            id: 11, manifests: vec![("public".into(), 201, 45),
                                ("preview".into(), 190, 45)], ..Default::default()
                        }],
                        ..Default::default()
                    };
                    let pending = beta_status_label_for_lang(BetaVersionStatus::Pending, lang);
                    let name = i18n::t!("None (default version)", @lang lang);
                    let nominal = if odin_body { 64.0 * scale }
                        else { paint::row_height(SpMetrics::FIELD_ROW_HEIGHT, scale) };
                    let row_rect = Rect::from_min_size(pos2(20.0 * scale, 20.0 * scale),
                        vec2(540.0 * scale, nominal));
                    let pointer = row_rect.center();
                    let edge = |pressed| egui::Event::PointerButton {
                        pos: pointer, button: egui::PointerButton::Primary, pressed,
                        modifiers: egui::Modifiers::NONE,
                    };
                    let visit = Id::new("synthetic public beta visit");
                    let mut original_scope = None;
                    let mut updated_scope = None;
                    for (frame, (description, events, closed, readonly)) in [
                        (old, vec![egui::Event::PointerMoved(pointer)], false, false),
                        (old, vec![edge(true)], false, false),
                        (current, vec![edge(false)], false, false),
                        (current, vec![], false, false),
                        (current, vec![], true, false),
                        (current, vec![], false, false),
                        ("", vec![], false, false),
                        (current, vec![edge(true)], false, true),
                        (current, vec![edge(false)], false, true),
                    ].into_iter().enumerate() {
                        owned.branches[0].description = description.into();
                        let rows = beta_table_rows(&owned.branches, "preview", "public", true);
                        let branch = rows[0];
                        let id = beta_branch_id(app, &branch.name);
                        let status = beta_version_status((&branch.name, branch.build_id), "public",
                            Some(("preview", 91)), Some("public"));
                        let label = beta_compact_branch_label(branch, lang);
                        let scope = public_beta_pick_signature(&owned, app, "public",
                            if frame >= 5 { visit.with("reopened") } else { visit }, "public");
                        let permit = if readonly { None } else { scope };
                        let clip = Rect::from_min_size(Pos2::ZERO, vec2(590.0 * scale,
                            if frame >= 5 { 115.0 * scale } else { 225.0 * scale }));
                        let mut input = egui::RawInput { screen_rect: Some(clip), events,
                            time: Some(frame as f64 / 60.0), ..Default::default() };
                        input.viewports.entry(egui::ViewportId::ROOT).or_default()
                            .native_pixels_per_point = Some(scale);
                        let mut accepted = false;
                        let mut raw_click = false;
                        let mut out = ctx.run_ui(input, |ui| {
                            focus.begin(ui, None, false);
                            focus.current = Some(rail);
                            focus.by_pointer = false;
                            if closed { return; }
                            accepted = beta_guarded_public_row(ui, &mut focus, id, row_rect, clip, permit,
                                |ui, focus| {
                                    if readonly {
                                        beta_readonly_compact_row_for_lang(ui, row_rect, clip, branch,
                                            Some(pending), true, 0, false, scale, lang);
                                        false
                                    } else {
                                        paint_compact_beta_choice(ui, focus, id, row_rect, clip, branch,
                                            label.as_ref(), status.map(|s| beta_status_label_for_lang(s, lang)),
                                            odin_body, scale)
                                    }
                                });
                            raw_click = ui.ctx().read_response(id)
                                .is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
                        });
                        textures.finish(&mut out);
                        assert_eq!(id, row_id, "a catalog-copy update keeps the default row ID");
                        assert_eq!(status, Some(BetaVersionStatus::Pending));
                        assert!(scope.is_some(), "fixture needs real exact-manifest eligibility");
                        assert!(!accepted, "no accepted action on frame {frame}");
                        if frame == 2 || readonly {
                            assert_eq!(focus.current, Some(rail), "stale/disabled click transferred focus");
                        }
                        if readonly { assert!(!raw_click, "read-only row registered an activation"); }
                        if frame == 1 { original_scope = scope; }
                        if frame == 2 {
                            assert!(raw_click, "the old release must reach the unchanged widget ID");
                            assert_ne!(scope, original_scope, "copy-only changes retire old input");
                            updated_scope = scope;
                        }
                        if frame == 3 { assert_eq!(scope, updated_scope, "unchanged copy retains identity"); }
                        if frame == 5 { assert_ne!(scope, updated_scope, "reopened pane is a new visit"); }

                        let ink: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(t) => Some(t),
                            _ => None,
                        }).collect();
                        let find = |wanted: &str| {
                            let text = ink.iter().find(|t| t.galley.job.text == wanted)
                                .unwrap_or_else(|| panic!("missing {wanted:?}: {lang:?}, scale {scale}, frame {frame}"));
                            assert!(!text.galley.elided);
                            let bounds = text.visual_bounding_rect();
                            assert!(row_rect.expand(1.0).contains_rect(bounds));
                            bounds
                        };
                        if closed {
                            assert!(!ink.iter().any(|t| t.galley.job.text == name
                                || t.galley.job.text.contains(current)));
                            continue;
                        }
                        let name_ink = find(name);
                        if readonly {
                            let desc_ink = find(&format!("{current} · {pending}"));
                            assert!(name_ink.bottom() <= desc_ink.top() + 1.0);
                        } else {
                            let status_ink = find(pending);
                            if !description.is_empty() {
                                let desc_ink = find(description);
                                assert!(name_ink.bottom() <= desc_ink.top() + 1.0);
                                assert!(desc_ink.right() <= status_ink.left() + 1.0);
                            }
                        }
                        if description != old {
                            assert!(!ink.iter().any(|t| t.galley.job.text.contains(old)));
                        }
                        if description.is_empty() {
                            assert!(!ink.iter().any(|t| t.galley.job.text.contains(current)));
                        }
                    }

                    // Reference paths: the same refreshed public row is visible in the
                    // wide table, and a long current description is fully wrapped.
                    let long = std::iter::repeat_n(current, 24).collect::<Vec<_>>().join(" ");
                    for (wide, description) in [(true, current), (false, long.as_str())] {
                        owned.branches[0].description = description.into();
                        let branch = &owned.branches[0];
                        let width = if wide { 800.0 * scale } else { row_rect.width() };
                        let clip = Rect::from_min_size(Pos2::ZERO, vec2(width + 50.0, 520.0 * scale));
                        let mut drawn = Rect::NOTHING;
                        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip),
                            ..Default::default() }, |ui| {
                            focus.begin(ui, None, false);
                            if wide {
                                drawn = Rect::from_min_size(row_rect.min, vec2(width, nominal));
                                let _ = wide_version_row_for_lang(ui, &mut focus, row_id, drawn, clip,
                                    branch, Some(pending), true, 0, scale, lang);
                            } else {
                                let text = beta_row_text_for_lang(ui.painter(), branch, Some(pending),
                                    width, nominal, false, scale, lang);
                                drawn = Rect::from_min_size(row_rect.min, vec2(width, text.height));
                                let _ = paint_expanded_beta_row(ui, &mut focus, row_id, drawn,
                                    beta_leading_target(drawn, nominal), clip, branch, &text,
                                    true, 0, true, false, scale);
                            }
                        });
                        textures.finish(&mut out);
                        let exact = if wide { format!("{current} · {pending}") } else { long.clone() };
                        let ink = out.shapes.iter().find_map(|shape| match &shape.shape {
                            egui::Shape::Text(t) if t.galley.job.text == exact => Some(t),
                            _ => None,
                        }).expect("the current wide or expanded description is actually painted");
                        assert!(!ink.galley.elided && drawn.expand(1.0).contains_rect(ink.visual_bounding_rect()));
                        if !wide { assert!(ink.galley.rows.len() > 1 && drawn.height() > nominal); }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn m29yn_betas_wide_default_copy_truth_5lang() {
        use i18n::Lang::{English, French, Russian, SimplifiedChinese, Spanish};

        let default_branch = model::Branch {
            name: "public".into(),
            description: String::new(),
            build_id: 100,
            updated: 1_677_801_600,
            password: false,
        };
        for lang in [English, SimplifiedChinese, Russian, French, Spanish] {
            let expected_title = beta_selection_title(lang);
            let expected_hint = beta_selection_desc(lang);
            let expected_col_name = beta_column_name(lang);
            let expected_col_date = beta_column_updated(lang);
            let expected_name = beta_default_public_name(lang);
            let expected_desc = beta_default_public_desc(lang);

            for scale in [1.0_f32, 1.42] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.0 * scale, 761.0 * scale));
                let clip = Rect::from_min_size(pos2(308.0 * scale, 40.0 * scale), vec2(1007.0 * scale, 680.0 * scale));
                let form = WideBody { top: 40.0 * scale, unit: scale };
                let row_h = form.version_height(0, 44.0);
                let mut row_rect = Rect::NOTHING;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let row_y = beta_version_header_for_lang(ui, clip, clip.left(), clip.width(), form, lang);
                    assert!(row_y >= form.versions_start() - 0.01);
                    row_rect = Rect::from_min_size(pos2(clip.left(), row_y), vec2(clip.width(), row_h));
                    beta_readonly_compact_row_for_lang(
                        ui, row_rect, clip, &default_branch, None, true, 0, true, scale, lang,
                    );
                    let wrapped = beta_row_text_for_lang(
                        ui.painter(), &default_branch, None, 240.0 * scale, row_h, true, scale, lang,
                    );
                    assert_eq!(wrapped.name.job.text, expected_name);
                    assert_eq!(wrapped.description.as_ref().expect("default public desc").job.text, expected_desc);
                    assert!(!wrapped.name.elided && !wrapped.description.as_ref().unwrap().elided);
                });
                textures.finish(&mut out);

                let find_ink = |wanted: &str| {
                    out.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(t) if t.galley.job.text == wanted => {
                            assert!(!t.galley.elided, "{lang:?} @ {scale}x elided: {wanted}");
                            Some(t.visual_bounding_rect())
                        }
                        _ => None,
                    }).unwrap_or_else(|| panic!("missing `{wanted}` for {lang:?} @ {scale}x"))
                };
                let title_ink = find_ink(&expected_title);
                let hint_ink = find_ink(&expected_hint);
                let col_name_ink = find_ink(&expected_col_name);
                let col_date_ink = find_ink(&expected_col_date);
                let name_ink = find_ink(&expected_name);
                let desc_ink = find_ink(&expected_desc);
                let date_ink = find_ink(&ui::date(default_branch.updated));

                assert!(title_ink.bottom() <= hint_ink.top() + 0.5);
                assert!(col_name_ink.right() <= col_date_ink.left() - 0.5);
                assert!(row_rect.expand(1.0).contains_rect(name_ink));
                assert!(row_rect.expand(1.0).contains_rect(desc_ink));
                assert!(row_rect.expand(1.0).contains_rect(date_ink));
                assert!(name_ink.bottom() <= desc_ink.top() + 0.5);
                assert!(name_ink.right() <= date_ink.left() - 0.5 && desc_ink.right() <= date_ink.left() - 0.5);
            }
        }
    }

    #[cfg(test)]
    fn m29yn_betas_private_editor_and_granted_reveal() {
        use crate::bigpicture::focus::Scroller;

        for scale in [1.0_f32, 1.42, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ui::install_fonts(&ctx);
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.0 * scale, 761.0 * scale));
            let clip = Rect::from_min_size(pos2(308.0 * scale, 40.0 * scale), vec2(960.0 * scale, 520.0 * scale));
            let field = Rect::from_min_size(pos2(clip.left(), clip.top() + 60.0 * scale), vec2(240.0 * scale, 40.0 * scale));

            let mut run_field = |mask: &str, editing: bool, focused: bool| {
                let mut painted = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let p = ui.painter().with_clip_rect(clip);
                    painted = Some(paint_private_code_field(&p, field, mask, editing, focused, scale));
                });
                textures.finish(&mut out);
                (painted.unwrap(), out.shapes)
            };

            // 1. Active editor keeps highlight fill, border, and end caret without plaintext.
            let mut draft = Code::new();
            let (p0, shapes0) = run_field(&draft.masked(), true, false);
            assert!(p0.border && !p0.overflowed);
            let caret0 = p0.caret.expect("empty active editor draws caret");
            assert!(field.contains_rect(caret0));
            assert!(shapes0.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == field && r.fill == Color32::from_rgb(61, 68, 79))));
            assert!(shapes0.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == field && r.stroke.color == SpPalette::HIGH_EMPHASIS && r.stroke.width >= 1.0)));
            assert!(shapes0.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == caret0 && r.fill == SpPalette::HIGH_EMPHASIS)));

            // 2. Typing synthetic code advances masked tail and caret without exposing plaintext.
            for ch in "abcd".chars() { draft.push(ch); }
            let mask4 = draft.masked();
            let (p4, shapes4) = run_field(&mask4, true, false);
            let caret4 = p4.caret.expect("caret follows short mask");
            assert!(caret4.left() > caret0.left() && field.contains_rect(caret4));
            for shape in &shapes4 {
                if let egui::Shape::Text(t) = &shape.shape {
                    assert!(!t.galley.job.text.chars().any(|c| c.is_ascii_alphanumeric()),
                        "private field must never paint plaintext");
                }
            }

            // 3. Overflow keeps tail + caret visible, shifts left on push and right on backspace.
            for _ in 0..68 { draft.push('z'); }
            let mask72 = draft.masked();
            let (p72, shapes72) = run_field(&mask72, true, false);
            assert!(p72.overflowed && p72.text_origin_x < field.left());
            let caret72 = p72.caret.expect("overflow keeps caret visible");
            assert!(field.contains_rect(caret72));
            assert!(p72.tail_x <= caret72.left(), "the last masked glyph must not overlap the caret");
            assert!(shapes72.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == "…")));
            assert!(shapes72.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.job.text == mask72 && !t.galley.elided)));

            draft.push('x');
            let mask73 = draft.masked();
            let (p73, _) = run_field(&mask73, true, false);
            assert!(p73.overflowed && p73.text_origin_x < p72.text_origin_x - 0.5);
            assert!((p73.tail_x - p72.tail_x).abs() < 0.01, "an overflowing field keeps its visible end fixed");
            assert!(field.contains_rect(p73.caret.expect("caret remains visible on push")));

            draft.backspace();
            let (p_back, _) = run_field(&draft.masked(), true, false);
            assert!(p_back.overflowed && (p_back.text_origin_x - p72.text_origin_x).abs() < 0.01);

            while draft.used > 3 { draft.backspace(); }
            let (p3, _) = run_field(&draft.masked(), true, false);
            assert!(!p3.overflowed && p3.text_origin_x > field.left());
            assert!(p3.caret.unwrap().left() < caret4.left());

            let (p_focus_only, _) = run_field(&draft.masked(), false, true);
            assert!(p_focus_only.border && p_focus_only.caret.is_none());
            let (p_idle, shapes_idle) = run_field(&draft.masked(), false, false);
            assert!(!p_idle.border && p_idle.caret.is_none());
            assert!(shapes_idle.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                if r.rect == field && r.fill == Color32::from_rgb(49, 51, 56))));

            // 4. Note::Granted reveal spans field through unchanged notice and granted rows.
            let bottom_field = Rect::from_min_size(
                pos2(clip.left(), clip.bottom() - 95.0 * scale),
                vec2(clip.width() - 170.0 * scale, 40.0 * scale),
            );
            let granted = vec!["synthetic-private-alpha".to_owned(), "synthetic-private-beta".to_owned()];
            let mut status_rect = Rect::NOTHING;
            let mut granted_bounds = None;
            let mut content_end_y = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter().with_clip_rect(clip);
                let note = Note::Granted.label(true);
                let mut y = bottom_field.bottom() + 14.0 * scale;
                let sg = beta_wrapped_text(&p, &note, w::font(14.0 * scale), SpPalette::HIGH_EMPHASIS, clip.width());
                status_rect = paint::line_galley(&p, pos2(clip.left(), y), Align2::LEFT_TOP, &note, sg, SpPalette::HIGH_EMPHASIS);
                y += (24.0 * scale).max(status_rect.height() + 4.0 * scale);
                let (next_y, bounds) = paint_private_granted_section(
                    &p, clip.left(), y, clip.width(), scale, clip, &granted, i18n::Lang::English,
                );
                content_end_y = next_y;
                granted_bounds = bounds;
            });
            textures.finish(&mut out);

            let granted_bounds = granted_bounds.expect("granted section bounds");
            assert!(granted_bounds.bottom() > clip.bottom(), "unrevealed granted rows clip below viewport");
            let result_rect = WideBody::beta_result_bounds([status_rect, granted_bounds]).unwrap();
            let (start, end, view) = WideBody::beta_result_reveal(bottom_field, result_rect, clip, 0.0).unwrap();
            let mut sc = Scroller::default();
            sc.reveal(start, end, view, 0.0);
            sc.reveal(bottom_field.top() - clip.top(), bottom_field.bottom() - clip.top(), view, 0.0);
            sc.clamp(content_end_y - clip.top() + 36.0 * scale, view);
            assert!(sc.target > 0.0);
            let offset = vec2(0.0, -sc.target);
            for rect in [bottom_field, status_rect, granted_bounds] {
                assert!(clip.expand(0.5).contains_rect(rect.translate(offset)),
                    "scale={scale} rect={rect:?} shifted={:?} clip={clip:?}", rect.translate(offset));
            }
        }
    }

    #[cfg(test)]
    fn m42d_private_beta_background_paint_has_no_code_field() {
        for scale in [1.0_f32, 1.5] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(440.0, 360.0));
            let public = Rect::from_min_size(pos2(12.0, 12.0), vec2(260.0, 44.0));
            let field = Rect::from_min_size(pos2(12.0, 100.0), vec2(180.0, 40.0) * scale);
            // Disabling input, fading the view and covering the host all
            // preserve the public paint. Only the live face may paint a field.
            for (enabled, opacity, clear, expected) in [
                (true, 1.0, true, true),
                (false, 1.0, true, false),
                (true, 0.5, true, false),
                (true, 1.0, false, false),
                (true, 1.0, true, true),
            ] {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    if !enabled { ui.disable(); }
                    ui.set_opacity(opacity);
                    ui.painter().rect_filled(public, CornerRadius::ZERO, Color32::WHITE);
                    if private_beta_foreground(ui, clear) {
                        let _ = paint_private_code_field(ui.painter(), field, "", false, false, scale);
                    }
                });
                textures.finish(&mut out);
                let painted = |rect| out.shapes.iter().any(|shape|
                    matches!(&shape.shape, egui::Shape::Rect(r) if r.rect == rect));
                assert!(painted(public), "the cover does not remove the public background");
                assert_eq!(painted(field), expected, "private code field visible on wrong surface");
            }
        }
    }

    #[cfg(test)]
    fn m32h_beta_private_hidden_form_retires() {
        let scope: Scope = (1, 2, 7, 4, 5);
        let owned = model::OwnedApp { app_id: scope.2, kind: "game".into(), ..Default::default() };
        let dlc = model::OwnedApp { kind: "dlc".into(), ..owned.clone() };
        let other = model::OwnedApp { app_id: 8, ..owned.clone() };
        for (steam_launcher, hidden, clear) in [
            (true, None, true), (true, Some(&dlc), true),
            (false, Some(&owned), true), (true, Some(&other), true),
            (true, Some(&owned), false),
        ] {
            for branch in ["editor", "in-flight", "granted"] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut slot = None;
                let key = Id::new("m32h-private-hidden-fixture");
                let now = Instant::now();
                let presentation = beta_scaled_presentation(Id::new(("en", "english")), 1.0, 1.0, 1.0);
                let mut draw = |launcher, owned, clear, slot: &mut Option<Visit>| {
                    let mut fence = None;
                    let mut out = ctx.run_ui(Default::default(), |ui| {
                        let ctx = ui.ctx();
                        let eligible_scope = (private_beta_foreground(ui, clear)
                            && private_beta_form_presented(launcher, scope.2, owned)).then_some(scope);
                        let retired = sync_private_beta_visit(
                            slot, eligible_scope, presentation, ctx, key,
                            ctx.cumulative_pass_nr(), ctx.cumulative_frame_nr(), now,
                        );
                        fence = Some((retired, private_beta_input_fenced(ctx)));
                    });
                    textures.finish(&mut out);
                    fence.unwrap()
                };
                assert_eq!(draw(true, Some(&owned), true, &mut slot), (false, false));
                let visit = slot.as_mut().unwrap();
                let frame = visit.last_frame;
                visit.start_edit(frame, now);
                visit.draft.push('x');
                let mut pending_reply = None;
                if branch != "editor" {
                    visit.keyboard = None;
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    visit.send_check(frame + 1, now, |_, _, _| Some(rx));
                    let receipt = client::AppBetaReceipt {
                        owner: scope.0, epoch: scope.1, app_id: scope.2,
                        request_id: visit.last_request.unwrap(),
                        result: client::AppBetaResult::Granted(vec!["synthetic-old".into()]),
                    };
                    if branch == "granted" {
                        tx.send(receipt).unwrap();
                        visit.observe(now, frame + 1);
                        assert_eq!(visit.granted_names(), ["synthetic-old"]);
                    } else {
                        pending_reply = Some((tx, receipt));
                    }
                }
                assert_eq!(draw(steam_launcher, hidden, clear, &mut slot), (true, true));
                assert!(slot.is_none(), "hidden form must not retain editor, receiver, or grant ({branch})");
                if let Some((tx, receipt)) = pending_reply {
                    assert!(tx.send(receipt).is_err(), "retire the old receiver before Observe");
                }
                assert_eq!(draw(true, Some(&owned), true, &mut slot), (false, false));
                let live = slot.as_ref().unwrap();
                assert!(live.keyboard.is_none() && live.draft.used == 0 && live.pending.is_none());
                assert!(live.granted_names().is_empty() && live.last_request.is_none());
            }
        }
    }

    #[cfg(test)]
    fn m32h_beta_private_dpr_edge_retires() {
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for scale in [1.0_f32, 1.3, 1.5] {
                for screen in [
                    Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)),
                    Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)),
                ] {
                    let scope: Scope = (1, 2, 7, 4, 5);
                    let ctx = egui::Context::default();
                    ui::install_fonts(&ctx);
                    let mut textures = crate::test_textures::FrameTextures::default();
                    let mut focus = Focus::default();
                    let mut slot = None;
                    let key = Id::new("m32h-private-dpr-fixture");
                    let check_id = private_beta_focus_scope(scope).with("check");
                    let now = Instant::now();
                    let mut sent = 0;
                    let mut reply = None;
                    let mut previous_rect = None;
                    let mut check_rect = None;
                    // Keep logical geometry fixed; change only the physical
                    // presentation while the initial physical press is held.
                    for (tick, (dpr, edge)) in [
                        (1.0, None), (1.0, None), (1.0, Some(true)),
                        (1.42, None), (1.42, Some(false)), (1.42, None),
                        (1.42, Some(true)), (1.42, Some(false)), (1.5, None),
                    ].into_iter().enumerate() {
                        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        raw.viewports.get_mut(&raw.viewport_id).unwrap().native_pixels_per_point = Some(dpr);
                        if let (Some(pressed), Some(rect)) = (edge, check_rect) {
                            let point: Pos2 = rect;
                            raw.events = vec![
                                egui::Event::PointerMoved(point),
                                egui::Event::PointerButton {
                                    pos: point, button: egui::PointerButton::Primary,
                                    pressed, modifiers: egui::Modifiers::NONE,
                                },
                            ];
                        }
                        let mut geometry = None;
                        let mut actual_dpr = 0.0;
                        let mut out = ctx.run_ui(raw, |ui| {
                            let frame = ui.ctx().cumulative_frame_nr();
                            actual_dpr = ui.ctx().pixels_per_point();
                            let presentation = beta_scaled_presentation(
                                Id::new((lang.code(), "english")), scale, scale, actual_dpr,
                            );
                            let _ = sync_private_beta_visit(
                                &mut slot, Some(scope), presentation, ui.ctx(), key,
                                ui.ctx().cumulative_pass_nr(), frame, now,
                            );
                            let [_, _, label] = beta_private_copy(lang);
                            // A deliberately wide unwrapped label, where the
                            // physical scale change does not move the logical controls.
                            let (field, check, _) = beta_code_controls(
                                ui.painter(), 40.0, 110.0, 730.0, scale, 44.0, &label,
                            );
                            geometry = Some((field, check));
                            check_rect = Some(check.center());
                            focus.begin(ui, None, false);
                            let Some(visit) = slot.as_mut() else { return };
                            if tick == 0 { visit.draft.push('x'); }
                            let accepted = !private_beta_input_fenced(ui.ctx()) && visit.can_send(frame)
                                && guarded_complete_property_row(ui, &mut focus, check_id, check, screen,
                                    Some(private_beta_focus_scope(scope).with(presentation)),
                                    |ui, focus| focus.item(ui, check_id, check, screen, Place::Page).activated);
                            if accepted {
                                visit.send_check(frame, now, |_, _, _| {
                                    sent += 1;
                                    let (tx, rx) = tokio::sync::oneshot::channel();
                                    reply = Some(tx);
                                    Some(rx)
                                });
                            }
                        });
                        textures.finish(&mut out);
                        assert!((actual_dpr - dpr).abs() < 0.005);
                        if let Some(before) = previous_rect {
                            assert_eq!(geometry, Some(before), "fixture specifically keeps point geometry identical");
                        }
                        previous_rect = geometry;
                        assert_eq!(sent, usize::from(tick >= 7),
                            "old physical release cannot send; a fresh complete click must send exactly once ({tick})");
                    }
                    let live = slot.as_ref().unwrap();
                    assert!(live.pending.is_some());
                    assert!(!reply.unwrap().is_closed(), "submitted Check survives a geometry-only change on the same visit");
                }
            }
        }
    }

    #[cfg(test)]
    fn w53_m43b_beta_filter_contact_requires_same_visible_branch() {
        use egui::{Event, Modifiers, PointerButton, TouchDeviceId, TouchId, TouchPhase};
        let rail = Id::unique("m43b-beta-rail");
        let old_row = beta_branch_id(42, "staging");
        let long = "ÉTAPE-public-branch-".repeat(20);
        let new_row = beta_branch_id(42, &long);
        let surface = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 220.0));
        let rect = Rect::from_min_size(pos2(40.0, 55.0), vec2(260.0, 55.0));
        let at = rect.center();
        let clip = Rect::from_min_max(surface.min, pos2(surface.right(), rect.center().y));
        let down = Event::PointerButton { pos: at, button: PointerButton::Primary,
            pressed: true, modifiers: Modifiers::NONE };
        let up = Event::PointerButton { pos: at, button: PointerButton::Primary,
            pressed: false, modifiers: Modifiers::NONE };
        let finger = |id, phase| Event::Touch {
            device_id: TouchDeviceId(1), id: TouchId(id), phase, pos: at, force: None,
        };
        let tap = || vec![Event::PointerMoved(at), down.clone(), finger(3, TouchPhase::Start),
            up.clone(), Event::PointerGone, finger(3, TouchPhase::End)];
        assert!(beta_paired_touch(&tap(), rect));
        assert!(!beta_paired_touch(&[up.clone(), finger(3, TouchPhase::End)], rect));
        assert!(!beta_paired_touch(&[down.clone(), finger(3, TouchPhase::Start),
            up.clone(), finger(9, TouchPhase::End)], rect));
        assert!(!beta_paired_touch(&[down.clone(), finger(3, TouchPhase::Start),
            up.clone(), finger(3, TouchPhase::Cancel)], rect));
        assert!(beta_branch_filter_matches(&long, "Default", "étape"));
        assert!(beta_branch_filter_matches("public", "Default", "default"));
        assert!(!beta_branch_filter_matches("staging", "Default", "étape"));
        let visit = (Some(4), 1, (2, 3));
        let before = BetaChoiceRows { visit, ids: vec![old_row, new_row] };
        let after = BetaChoiceRows { visit, ids: vec![new_row] };
        assert_eq!(beta_retired_row(Some(&before), &after, &before.ids, [Some(old_row), None, None],
            None, rail), Some(rail));
        let swapped = BetaChoiceRows { visit, ids: vec![new_row, old_row] };
        assert_eq!(beta_retired_row(Some(&before), &swapped, &before.ids, [Some(old_row), None, None],
            Some(new_row), rail), None);

        let old_proof = Id::unique("staging:build-1");
        let new_proof = Id::unique("synthetic-long:build-2");
        // The "search result" changes either the actual row in the same
        // position, or the same branch's exact metadata/manifest proof.
        for (label, id, proof, hit, pressed, events, accepts) in [
            ("same short touch", old_row, Some(old_proof), surface, false, tap(), true),
            ("refreshed row at old coordinates", new_row, Some(new_proof), surface, false, tap(), false),
            ("refreshed manifest", old_row, Some(new_proof), surface, false, tap(), false),
            ("withdrawn/protected", old_row, None, surface, false, tap(), false),
            ("clipped row", old_row, Some(old_proof), clip, false, tap(), false),
            ("same fresh controller", old_row, Some(old_proof), surface, true, Vec::new(), true),
            ("controller on replacement", new_row, Some(new_proof), surface, true, Vec::new(), false),
            // Existing Focus arbitration gives a real hit priority over a
            // competing A. Only that still-current row may claim the frame.
            ("current touch owns competing A", old_row, Some(old_proof), surface, true, tap(), true),
            ("replacement wins neither input", new_row, Some(new_proof), surface, true, tap(), false),
        ] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus = Focus::default();
            for (t, (row, proof, clip, dir_press, events, expected)) in [
                (old_row, Some(old_proof), surface, false, Vec::new(), false),
                (old_row, Some(old_proof), surface, false, Vec::new(), false),
                (id, proof, hit, pressed, events, accepts),
            ].into_iter().enumerate() {
                let mut action = false;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(surface),
                    time: Some(t as f64 / 60.0), events, ..Default::default() }, |ui| {
                    focus.begin(ui, None, dir_press);
                    focus.current = Some(if dir_press { row } else { rail });
                    focus.by_pointer = false;
                    action = beta_guarded_row(ui, &mut focus, row, rect, clip, proof, true,
                        |ui, focus| focus.item(ui, row, rect, clip, Place::Page).activated);
                });
                textures.finish(&mut out);
                assert_eq!(action, expected, "{label}: frame {t}");
            }
        }
    }

    #[cfg(test)]
    fn w53_m43b_beta_filter_text_field_owns_input() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut focus = Focus::default();
        let scope = Id::unique("m43b-beta-filter-visit");
        let field = Id::unique("m43b-beta-filter-field");
        let edit = field.with(scope);
        let surface = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 240.0));
        let box_rect = Rect::from_min_size(pos2(35.0, 28.0), vec2(280.0, 48.0));
        let mut filter = BetaBranchFilter::for_frame(scope, 0, None);
        for (i, (enabled, pressed, events, blocks)) in [
            (true, false, vec![], false),
            (true, true, vec![], true),
            (true, false, vec![egui::Event::Text("ÉTAPE".into())], true),
            // Lost focus fences this input batch as well; the subsequent
            // neutral disabled paint cannot retain the text owner.
            (false, false, vec![egui::Event::Text("retired".into())], true),
            (false, false, vec![], false),
        ].into_iter().enumerate() {
            let mut observed = false;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(surface), events,
                time: Some(i as f64 / 60.0), ..Default::default() }, |ui| {
                focus.begin(ui, None, pressed);
                focus.current = Some(field);
                focus.by_pointer = false;
                observed = beta_search_field(ui, &mut focus, field, edit, box_rect, surface,
                    &mut filter.query, enabled, 1.0);
            });
            textures.finish(&mut out);
            assert_eq!(observed, blocks, "search edit ownership at frame {i}");
        }
        assert_eq!(filter.query, "ÉTAPE");
        assert_eq!(BetaBranchFilter::for_frame(scope, 1, Some(filter.clone())).query, "ÉTAPE");
        assert!(BetaBranchFilter::for_frame(scope, 2, Some(filter.clone())).query.is_empty());
        assert!(BetaBranchFilter::for_frame(scope.with("different app or login"), 1, Some(filter)).query.is_empty());
    }

    // This source is an included block expression. Test builds exercise the
    // same transaction once when a fixture draws Betas. Only synthetic receipts.
    #[cfg(test)]
    {
        static FIXTURES: std::sync::Once = std::sync::Once::new();
        FIXTURES.call_once(|| {
            m32h_beta_private_hidden_form_retires();
            m42d_private_beta_background_paint_has_no_code_field();
            m42d_beta_review_notice_does_not_revive_after_reconnect();
            w53_m43b_beta_filter_contact_requires_same_visible_branch();
            w53_m43b_beta_filter_text_field_owns_input();
            m32h_beta_private_dpr_edge_retires();
            use client::AppBetaResult as R;
            // This fixture is called by the actual included Betas screen
            // in the existing properties multiframe test. No backend or
            // account/device calls: only synthetic branch ids and egui input.
            let rail=GamePropertiesTab::Betas.id();
            let first=Id::new("fixture-beta-default");
            let selected=Id::new("fixture-beta-selected");
            let retired=Id::new("fixture-beta-retired");
            let visit=(Some(77),4,(1,2));
            let old=BetaChoiceRows{visit,ids:vec![first,selected,retired]};
            let reordered=BetaChoiceRows{visit,ids:vec![retired,first,selected]};
            assert_eq!(beta_retired_row(Some(&old),&reordered,&reordered.ids,
                [Some(retired),None,None],Some(selected),rail),None);
            let current=BetaChoiceRows{visit,ids:vec![first,selected]};
            assert_eq!(beta_retired_row(Some(&old),&current,&current.ids,
                [Some(retired),None,None],Some(selected),rail),Some(selected));
            assert_eq!(beta_retired_row(Some(&old),&current,&current.ids,
                [None,Some(retired),None],None,rail),Some(rail),
                "a withdrawn row must never substitute the arbitrary first option");
            let other=BetaChoiceRows{visit:(Some(78),4,(1,2)),ids:current.ids.clone()};
            assert_eq!(beta_retired_row(Some(&current),&other,&other.ids,
                [Some(selected),None,None],Some(first),rail),Some(rail));
            let reconnect=BetaChoiceRows{visit:(Some(77),5,(1,2)),ids:current.ids.clone()};
            assert_eq!(beta_retired_row(Some(&current),&reconnect,&reconnect.ids,
                [None,None,Some(selected)],Some(selected),rail),Some(rail));

            let surface=Rect::from_min_size(pos2(0.0,0.0),vec2(320.0,240.0));
            let rect=Rect::from_min_size(pos2(30.0,50.0),vec2(180.0,54.0));
            let shifted=rect.translate(vec2(0.0,8.0));
            let proof=Id::new("fixture-beta-release-A");
            let replacement=proof.with("changed-branch-metadata");
            let placement=BetaRowPlacement{scope:proof,frame:1,content:rect,clip:surface};
            assert!(!beta_placement_changed(placement,BetaRowPlacement{frame:2,
                content:rect.translate(vec2(0.0,-50.0)).translate(vec2(0.0,50.0)),..placement}),
                "scroll alone is not a reordering");
            assert!(beta_placement_changed(placement,BetaRowPlacement{frame:2,content:shifted,..placement}));
            assert!(!beta_placement_changed(placement,BetaRowPlacement{frame:2,scope:replacement,content:shifted,..placement}),
                "replacement release cannot inherit old focus reveal");

            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut focus=Focus::default();
            let pointer=rect.center();
            let edge=|pressed|egui::Event::PointerButton{pos:pointer,button:egui::PointerButton::Primary,
                pressed,modifiers:egui::Modifiers::NONE};
            for (tick,(row,permit,events,press,wanted,raw,accepts)) in [
                (rect,Some(proof),vec![egui::Event::PointerMoved(pointer)],false,rail,false,false),
                (rect,Some(proof),vec![edge(true)],false,rail,false,false),
                // Same row id, moved geometry and changed proof. A real stale
                // click hits the widget, but cannot inherit focus or select.
                (shifted,Some(replacement),vec![edge(false)],false,rail,true,false),
                (shifted,Some(replacement),vec![],false,rail,false,false),
                (shifted,Some(replacement),vec![edge(true)],false,rail,false,false),
                (shifted,Some(replacement),vec![edge(false)],false,rail,true,true),
                (shifted,None,vec![edge(true)],false,rail,false,false),
                (shifted,None,vec![edge(false)],false,rail,false,false),
                (shifted,Some(replacement),vec![],false,selected,false,false),
                (shifted,Some(replacement),vec![],true,selected,true,true),
            ].into_iter().enumerate(){
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(surface),events,..Default::default()},|u|{
                    focus.begin(u,None,press);
                    focus.current=Some(wanted);
                    focus.by_pointer=false;
                    let mut activated=false;
                    let accepted=beta_guarded_public_row(u,&mut focus,selected,row,surface,permit,|u,focus|{
                        activated=focus.item(u,selected,row,surface,Place::Page).activated;
                        activated
                    });
                    assert_eq!(activated,raw,"actual registered widget activation at {tick}");
                    assert_eq!(accepted,accepts,"complete gesture acceptance at {tick}");
                    if tick==2||permit.is_none(){assert_eq!(focus.current,Some(rail),"rejected release cannot steal focus");}
                    if accepts {assert_eq!(focus.current,Some(selected));}
                });
                textures.finish(&mut out);
            }
            // Both long labels are real producer text. Preserve the compact
            // radio target so a viewport-taller name cannot be an impossible
            // click, and keep the next row below the measured complete ink.
            for scale in [1.0,1.25,1.5] {
                let branch=model::Branch{name:"fixture-long-public-branch-".repeat(12),
                    description:"Synthetic release notes with a long warning. ".repeat(5),build_id:77,..Default::default()};
                let test_screen=Rect::from_min_size(pos2(0.0,0.0),vec2(650.0,3500.0));
                let ctx=egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ui::install_fonts(&ctx);
                let mut bounds=None;
                let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(test_screen),..Default::default()},|u|{
                    let text=beta_row_text(u.painter(),&branch,Some("Selected"),480.0,54.0*scale,true,scale);
                    let rect=Rect::from_min_size(pos2(25.0,20.0),vec2(480.0,text.height));
                    let target=beta_leading_target(rect,54.0*scale);
                    assert_eq!(target.height(),54.0*scale);
                    assert!(rect.height()>target.height());
                    let mut focus=Focus::default();
                    focus.begin(u,None,false);
                    assert!(!paint_expanded_beta_row(u,&mut focus,selected,rect,target,test_screen,
                        &branch,&text,true,0,false,true,scale));
                    bounds=Some(rect);
                });
                textures.finish(&mut out);
                let rect=bounds.unwrap();
                for exact in [&branch.name,&branch.description] {
                    let ink=out.shapes.iter().find_map(|s|match &s.shape{
                        egui::Shape::Text(t) if t.galley.job.text==*exact=>{
                            assert!(!t.galley.elided);assert!(t.galley.rows.len()>1);
                            Some(t.visual_bounding_rect())
                        },_=>None,
                    }).expect("complete real branch text");
                    assert!(rect.expand(0.5).contains_rect(ink));
                }
            }
            w52_beta_manual_scale_missing_readbacks();
            w52_beta_manual_scale_footer_reflow();
            w53_public_beta_choice_failure_is_pinned_and_does_not_clear_review();
            w53_public_beta_choice_failure_retires_without_revival();
            w53_m46l_beta_refresh_exit_and_same_name_game_return();
            w52_m26a_beta_review_requires_a_continuously_presented_current_surface();
            m49r_beta_preference_cancel_and_withdrawal_require_a_fresh_review();
            m49r_beta_buffered_private_reply_is_discarded_on_same_scope_reentry();
            w52_m24c_beta_current_subscription_reflow_keeps_same_branch_visible();
            w52_m24f_beta_readback_retires_unbound_same_app();
            m57g_missing_manage_snapshot_never_fabricates_public_selection();
            m29yn_betas_reopen_manifest_refresh_and_copy_provenance();
            beta_same_name_catalog_paints_exact_readback_in_both_layouts();
            w53_compact_public_beta_paints_current_description_and_retires_old_press();
            m29yn_betas_wide_default_copy_truth_5lang();
            m29yn_betas_private_editor_and_granted_reveal();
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


            // W18 public branch: a public fallback, a DLC and exact gid=0 do
            // not grant permission to switch. The first eligible copy/build
            // needs a fresh review; no stale, canceled or offline dispatch.
            let mut owned = model::OwnedApp {
                app_id: 7,
                branches: vec![model::Branch {
                    name: "preview".into(), build_id: 100, ..Default::default()
                }],
                depots: vec![
                    model::DepotInfo { id: 11, manifests: vec![("public".into(), 3, 45)], ..Default::default() },
                    model::DepotInfo { id: 22, dlc_app: Some(2),
                        manifests: vec![("preview".into(), 4, 46)], ..Default::default() },
                ],
                ..Default::default()
            };
            assert!(matches!(public_beta_manifest(&owned, 7, "preview"), Err(PublicBetaHold::ManifestMissing)));
            owned.depots[0].manifests.push(("preview".into(), 0, 45));
            assert!(matches!(public_beta_manifest(&owned, 7, "preview"), Err(PublicBetaHold::ManifestZero)));
            owned.depots[0].manifests[1].1 = 31;
            assert_eq!(public_beta_manifest(&owned, 7, "preview").unwrap().1, vec![(11, 31, 45)]);
            let pick_scope=Id::new("w37-branch-pick");
            let pick=public_beta_pick_signature(&owned,7,"preview",pick_scope,"public").unwrap();
            let mut relabeled = owned.clone();
            relabeled.branches[0].description = "Different release notes".into();
            assert_ne!(public_beta_pick_signature(&relabeled,7,"preview",pick_scope,"public"), Some(pick));
            assert_ne!(public_beta_pick_signature(&owned,7,"preview",pick_scope,"other"),Some(pick));
            assert!(public_beta_pick_signature(&owned,7,"missing",pick_scope,"public").is_none());
            let mut changed=owned.clone();
            changed.depots[0].manifests[1].1=0;
            assert!(public_beta_pick_signature(&changed,7,"preview",pick_scope,"public").is_none());
            changed=owned.clone();
            changed.branches.push(changed.branches[0].clone());
            assert!(public_beta_pick_signature(&changed,7,"preview",pick_scope,"public").is_none());
            changed=owned.clone();changed.branches[0].build_id+=1;
            assert_ne!(public_beta_pick_signature(&changed,7,"preview",pick_scope,"public"),Some(pick));
            // Input lock and geometry are independent: during a private
            // check/OSK, a short public row loses its action but not its pitch.
            assert!(beta_row_focusable(Some(pick),false));
            assert!(!beta_row_focusable(None,false));
            assert!(!beta_expanded_layout(None,false,false,90.0,75.0,150.0));
            assert!(beta_expanded_layout(Some("Offline"),false,false,90.0,75.0,150.0));
            assert!(beta_expanded_layout(None,false,false,300.0,75.0,150.0));
            assert!(beta_expanded_layout(None,true,false,90.0,75.0,150.0));
            let long=model::Branch{name:"build_very_long_feature_branch_".repeat(8),
                description:"Developer preview description ".repeat(8),
                // A two-column row must have a real timestamp. Zero means no
                // date in production and leaves the full body to the text.
                build_id:42,updated:1_704_067_200,..Default::default()};
            for scale in [1.0,1.5]{
                let text=beta_row_text(ui.painter(),&long,Some("Selected"),480.0,58.0*scale,true,scale);
                assert_eq!(text.name.job.text,long.name);
                assert!(!text.name.elided);
                assert_eq!(text.status.as_ref().unwrap().job.text,"Selected");
                assert!(!text.status.as_ref().unwrap().elided);
                assert_eq!(text.description.as_ref().unwrap().job.text,long.description);
                assert!(text.height>58.0*scale);
                assert!(text.stacked_date.is_none(), "480pt fixture must use a side date");
                assert!(text.name.size().x <= (480.0*0.71-48.0*scale)+2.0);
                assert!(text.name.rows.len() > 1);

                // Missing dates and narrow panes have different production
                // budgets. Neither may elide a real branch key or its copy.
                for (width, updated, name, description) in [
                    (480.0, 0, "Missing build timestamp", "Synthetic preview with no build date."),
                    (168.0, long.updated, "多语言测试分支", "完整保留狭窄视口中的版本说明。"),
                    (190.0, long.updated, "Экспериментальная ветвь", "Описание доступного выпуска."),
                    (212.0, long.updated, "Branche expérimentale", "Description de la version disponible."),
                    (230.0, long.updated, "Rama experimental", "Descripción de la versión disponible."),
                ] {
                    let branch = model::Branch {
                        name: name.repeat(8), description: description.repeat(6),
                        updated, build_id: 43, ..Default::default()
                    };
                    let body = beta_row_text(ui.painter(), &branch, Some("Selected"),
                        width, 58.0*scale, true, scale);
                    let budget = width - body.left_pad - body.right_pad;
                    for (galley, expected) in [
                        (&body.name, branch.name.as_str()),
                        (body.description.as_ref().unwrap(), branch.description.as_str()),
                        (body.status.as_ref().unwrap(), "Selected"),
                    ] {
                        assert_eq!(galley.job.text, expected);
                        assert!(!galley.elided);
                        assert!(galley.size().x <= budget + 2.0);
                    }
                    assert!(body.name.rows.len() > 1 && body.height > 58.0*scale);
                    if updated == 0 {
                        assert!(body.stacked_date.is_none());
                    } else {
                        let date = body.stacked_date.as_ref().expect("narrow date stacks");
                        assert_eq!(date.job.text, ui::date(updated));
                        assert!(!date.elided && date.size().x <= budget + 2.0);
                    }
                }
                let label = "Synthetic access-code check label ".repeat(5);
                let (field, check, caption) = beta_code_controls(
                    ui.painter(), 5.0, 10.0, 250.0 * scale, scale, 44.0, &label,
                );
                assert!(check.top() > field.bottom());
                assert_eq!(field.right(), check.right());
                assert_eq!(caption.job.text, label);
                assert!(!caption.elided && caption.rows.len() > 1);
                assert!(check.height() >= caption.size().y + 11.0 * scale);
                let (field, check, caption) = beta_code_controls(
                    ui.painter(), 5.0, 10.0, 680.0 * scale, scale, 44.0, "Check Code",
                );
                assert_eq!(field.top(), check.top());
                assert!((check.left() - field.right() - 10.0 * scale).abs() < 0.01);
                assert_eq!(caption.rows.len(), 1);
            }
            // Every supported locale gets a usable fallback and actual
            // action geometry. A long localized caption can exceed a column
            // without truncation or overlapping the other action/focus rect.
            use i18n::Lang::{English, SimplifiedChinese, Russian, French, Spanish};
            for lang in [English, SimplifiedChinese, Russian, French, Spanish] {
                let private = beta_private_copy(lang);
                assert!(private.iter().all(|value| !value.is_empty() && !value.starts_with('#')));
                if lang != English {
                    assert_ne!(beta_hold_copy(PublicBetaHold::ManifestZero, lang),
                        beta_hold_copy(PublicBetaHold::ManifestZero, English));
                    assert_ne!(beta_review_changed_copy(lang), beta_review_changed_copy(English));
                }
                let cancel = i18n::t!("Cancel", @lang lang);
                let confirm = i18n::t!("Switch now", @lang lang);
                for scale in [1.0, 1.25, 1.5] {
                    for width in [168.0, 300.0, 520.0] {
                        let at = pos2(11.0, 80.0);
                        let [a,b] = beta_review_actions(ui.painter(), at, width, scale, cancel, confirm);
                        assert!(!a.rect.intersects(b.rect));
                        for action in [&a, &b] {
                            assert!(action.rect.left() >= at.x && action.rect.right() <= at.x + width + 0.01);
                            assert!(action.rect.height() >= paint::MIN_HIT_TARGET_PX);
                            assert!(!action.caption.elided);
                            assert!(action.caption.size().y + 12.0 * scale <= action.rect.height() + 0.01);
                        }
                    }
                    let caption = format!("{confirm} {}", "synthetic-very-long-review-label-".repeat(3));
                    let [a,b] = beta_review_actions(ui.painter(), pos2(5.0, 20.0), 180.0,
                        scale, cancel, &caption);
                    assert!(b.rect.top() > a.rect.bottom() && b.caption.rows.len() > 1 && !b.primitive_fits);
                    assert_eq!(b.caption.job.text, caption.to_uppercase());
                    assert!(b.rect.height() > paint::row_height(48.0, scale));
                }
            }
            // Scope and paint signatures remain exact with the new action
            // rectangles: another App, withdrawn branch, and a moved target
            // cannot consume the previously pressed A or pointer release.
            let mut other_app = owned.clone();
            other_app.app_id = 8;
            let other_pick = public_beta_pick_signature(&other_app, 8, "preview", pick_scope.with(8), "public").unwrap();
            let mut guard = CompleteRowInput::default();
            assert!(!guard.observe(Some(pick), 1, false, false, false, false));
            assert!(guard.observe(Some(pick), 2, true, true, false, false));
            assert!(!guard.observe(Some(other_pick), 3, false, false, true, false));
            assert!(!guard.pointer_press);
            assert!(!guard.observe(None, 4, false, false, false, false));
            assert!(!guard.observe(Some(pick.with("relayout")), 5, false, false, false, false));
            assert!(guard.observe(Some(pick.with("relayout")), 6, false, false, false, false));
            owned.depots.push(owned.depots[0].clone());
            assert!(matches!(public_beta_manifest(&owned, 7, "preview"), Err(PublicBetaHold::Metadata)));
            owned.depots.pop();

            let first = manage::BetaSwitchPreview {
                app_id: 7, from_branch: "public".into(), from_build: 99,
                to_branch: "preview".into(), to_build: 100, to_description: String::new(),
                target_path: "fixture/original-copy/game".into(), current_bytes: 9, estimated_target_bytes: 45,
            };
            let scope = Id::new("fixture-original-library");
            let opener = Id::new("fixture-beta-opener");
            let tab = Id::new("fixture-beta-rail");
            let selected = Id::new("fixture-beta-selected");
            let ticket = Some(PublicBetaReview {
                signature: scope, opened_frame: 1, opener, presented_frame: 1, presentation: scope,
            });
            for scale in [1.0, 1.5] {
                let table = beta_table_layout(true, false, false, true, 40.0 * scale, scale).unwrap();
                assert!((table.versions_start() - 231.5 * scale).abs() < 0.01);
                assert!(beta_table_layout(true, false, true, true, 0.0, scale).is_none());
            }
            assert!(beta_row_focusable(Some(scope), false));
            assert!(!beta_row_focusable(Some(scope), true));
            assert!(!beta_row_focusable(None, false));
            assert_eq!(beta_review_vertical_target(Some(Dir::Up), opener, selected), Some(opener));
            assert_eq!(beta_review_vertical_target(Some(Dir::Down), opener, selected), Some(selected));
            assert_eq!(beta_review_vertical_target(Some(Dir::Right), opener, selected), None);
            let mut online = Box::<client::State>::default();
            online.link = client::Link::Online;
            let mut offline = Box::<client::State>::default();
            offline.link = client::Link::Offline;
            assert_eq!(beta_private_hold_label(online.online(), false, false, true), None);
            assert_eq!(beta_private_hold_label(online.online(), false, false, false), Some(t!("Unavailable")));
            assert_eq!(beta_private_hold_label(offline.online(), false, false, false), Some(t!("Go online")));
            assert_eq!(beta_private_hold_label(online.online(), true, false, false), Some(t!("Busy")));
            assert_eq!(beta_focus_return(ticket, Some((opener, scope)), Some(selected), tab), opener);
            assert_eq!(beta_focus_return(ticket, Some((opener, scope.with("new-login"))), Some(selected), tab), selected);
            assert_eq!(beta_focus_return(ticket, None, None, tab), tab);
            assert_eq!(beta_focus_return(None, Some((opener, scope)), Some(selected), tab), opener);
            let default = model::Branch { name: "public".into(), build_id: 99, ..Default::default() };
            assert_eq!(beta_table_rows(std::slice::from_ref(&default), "public", "public", true)[0].name, "public");
            assert_eq!(beta_table_rows(std::slice::from_ref(&default), "withdrawn", "withdrawn", true)[0].name, "public");
            assert_eq!(beta_table_rows(std::slice::from_ref(&default), "withdrawn", "rejected", true)[0].name, "public");
            assert!(beta_table_rows(&[], "withdrawn", "withdrawn", true).is_empty());
            assert!(beta_table_rows(&[model::Branch { build_id: 0, ..default.clone() }],
                "withdrawn", "withdrawn", true).is_empty());
            let same_name_private = model::Branch { password: true, ..default.clone() };
            assert!(beta_table_rows(&[default.clone(), same_name_private], "public", "public", true).is_empty());
            let another = model::Branch { name: "release-long".repeat(48), build_id: 100, ..Default::default() };
            assert_eq!(beta_table_rows(&[default.clone(), another.clone()], "public", "public", true).len(), 2);
            assert_ne!(beta_branch_input_scope(scope, &default), beta_branch_input_scope(scope, &another));
            let replaced = model::Branch { build_id: 101, ..another.clone() };
            assert_ne!(beta_branch_input_scope(scope, &another), beta_branch_input_scope(scope, &replaced));
            assert!(!public_beta_still_current(&first, None, Some((&first, scope)), 2));
            assert!(public_beta_still_current(&first, ticket, Some((&first, scope)), 2));
            assert!(!public_beta_still_current(&first, ticket, Some((&first, scope)), 3));
            owned.branches[0].build_id = 101;
            let mut latest = first.clone();
            latest.to_build = public_beta_manifest(&owned, 7, "preview").unwrap().0.build_id;
            assert!(!public_beta_still_current(&first, ticket, Some((&latest, scope)), 2));
            latest.to_build = first.to_build;
            latest.target_path = "fixture/replaced-path/game".into();
            assert!(!public_beta_still_current(&first, ticket, Some((&latest, scope)), 2));
            assert!(!public_beta_still_current(&first, ticket, Some((&first, Id::new("fixture-copy-2"))), 2));
            assert!(!public_beta_still_current(&first, ticket, None, 2)); // Offline, missing branch, gone copy.
            owned.branches[0].password = true;
            assert!(matches!(public_beta_manifest(&owned, 7, "preview"), Err(PublicBetaHold::Metadata)));
            // A valid synthetic owner grants no public row/review on a build
            // without the real preference and install-plan handlers.
            assert_eq!(public_beta_action_owner(None), None);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            assert_eq!(public_beta_action_owner(Some(77)), Some(77));
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            assert_eq!(public_beta_action_owner(Some(77)), None);
            assert!(!public_beta_can_send(true, true, true, true)); // Touch Cancel wins.
            assert!(!public_beta_can_send(false, true, false, true)); // B has retired the receipt.
            assert!(!public_beta_can_send(true, true, false, false)); // Opener edge is not new consent.
            assert!(public_beta_can_send(true, true, false, true));
            // A down/up that crossed a disabled state or changed scope is
            // not a new review edge. Exercise the same guard the UI uses.
            let mut input = CompleteRowInput::default();
            assert!(!input.observe(None, 1, true, true, false, false));
            assert!(!input.observe(Some(scope), 2, false, false, true, false));
            let _ = input.observe(Some(scope), 3, false, false, false, false);
            assert!(!input.pointer_press);
            assert!(input.observe(Some(scope), 4, true, true, false, false));
            assert!(input.pointer_press);
            assert!(!input.observe(None, 5, false, false, true, false));
            assert!(!input.pointer_press);

            let scope: Scope = (1, 2, 3, 4, 5);
            let now = Instant::now();
            // The app/locale boundary is independent of server proof.
            let mut locale_visit = Visit::new(scope, 1, 1);
            let en = Id::new(("en", "english"));
            let fr = Id::new(("fr", "english"));
            let french_game = Id::new(("fr", "french"));
            assert!(!locale_visit.observe_presentation(en, 1));
            locale_visit.start_edit(2, now);
            locale_visit.draft.push('x');
            assert!(locale_visit.observe_presentation(fr, 3));
            assert!(locale_visit.keyboard.is_none());
            assert!(locale_visit.draft.bytes.iter().all(|&byte| byte == 0));
            assert!(!locale_visit.can_send(3));
            locale_visit.draft.push('y'); // Already-finished draft, no live editor.
            assert!(locale_visit.observe_presentation(french_game, 4));
            assert!(!locale_visit.can_send(4));
            assert!(!locale_visit.observe_presentation(french_game, 5));
            assert!(locale_visit.can_send(5));
            let (_respond, receive) = tokio::sync::oneshot::channel();
            locale_visit.send_check(5, now, |_, _, _| Some(receive));
            let pending_request = locale_visit.pending.as_ref().unwrap().request;
            assert!(locale_visit.observe_presentation(en, 6));
            assert_eq!(locale_visit.pending.as_ref().unwrap().request, pending_request);
            assert!(!locale_visit.can_send(7));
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
            let before_receipt = CheckFocusBefore::capture(&v);
            tx.send(receipt(&v, scope.1, R::Rejected)).unwrap();
            v.observe(now, 2);
            assert_eq!(v.note, Some(Note::Rejected));
            let field=Id::new("w44-synthetic-field");
            let check=Id::new("w44-synthetic-check");
            assert_eq!(private_beta_check_return(before_receipt,Some(&v),2,Some(check),check,field),Some(field));
            assert_eq!(private_beta_check_return(before_receipt,Some(&v),2,Some(field),check,field),None);
            assert_eq!(private_beta_check_return(before_receipt,Some(&v),3,Some(check),check,field),None);
            assert_eq!(private_beta_check_return(Some(CheckFocusBefore::Pending(
                (scope.0,scope.1+1,scope.2,scope.3,scope.4))),Some(&v),2,Some(check),check,field),None);
            assert_eq!(private_beta_check_return(before_receipt,None,2,Some(check),check,field),None);
            assert!(!v.can_send(2)); // status receipt is not a new Check edge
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
            // Reopen the code editor retires the old metadata even if the
            // next edit is canceled; it cannot supply a private install ticket.
            v.start_edit(7, now);
            assert!(v.granted_names().is_empty());
            v.cancel_edit(7);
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
            let _ = track_visit(&mut slot, Some(scope), 2, 13);
            let v = slot.as_mut().unwrap();
            v.draft.push('x');
            v.draft_until = Some(now);
            let before_expiry = CheckFocusBefore::capture(v);
            assert_eq!(private_beta_check_return(before_expiry,Some(v),13,Some(check),check,field),None);
            v.observe(now, 14);
            assert_eq!(v.note, Some(Note::Expired));
            assert!(v.draft.bytes.iter().all(|byte| *byte == 0));
            assert_eq!(private_beta_check_return(before_expiry,Some(v),14,Some(check),check,field),Some(field));
            assert_eq!(private_beta_check_return(before_expiry,Some(v),14,Some(tab),check,field),None);
            let mut next_app = Visit::new((scope.0,scope.1,scope.2+1,scope.3,scope.4), 2, 14);
            next_app.note = Some(Note::Expired);
            assert_eq!(private_beta_check_return(before_expiry,Some(&next_app),14,Some(check),check,field),None);
            v.draft.push('x');
            let other = (scope.0, scope.1 + 1, scope.2, scope.3, scope.4);
            let _ = track_visit(&mut slot, Some(other), 3, 14);
            assert_eq!(slot.as_ref().unwrap().draft.used, 0);
            assert!(slot.as_ref().unwrap().granted_names().is_empty());
            let v = slot.as_mut().unwrap();
            v.draft.push('x');
            let (_tx, rx) = tokio::sync::oneshot::channel();
            v.send_check(15, now, |_, _, _| Some(rx));
            v.observe(now + RECEIPT_TTL, 16);
            assert_eq!(v.note, Some(Note::TimedOut));
            let _ = track_visit(&mut slot, None, 4, 16);
            assert!(slot.is_none());
        });
    }

    type Volatile = Arc<Mutex<Option<Visit>>>;
    let pass = ui.ctx().cumulative_pass_nr();
    let frame = ui.ctx().cumulative_frame_nr();
    let now = Instant::now();
    // The shared Updates/Betas metrics deliberately disappear during a busy
    // operation or inline confirmation. Keep the Betas table in place; only
    // enablement changes. Other property tabs retain their original metrics.
    let wide_fields = beta_table_layout(odin_body, f.app.demo, secondary, owned.is_some(),
        top, props_rail_scale);
    let state = &f.app.state;
    let blocked_by_game = op_busy || running || launch_pending || state.launching == Some(id);
    // Do not treat an ordinary inline review as a background host surface.
    // It still fences private input below, while the live body remains visible.
    let private_foreground = private_beta_foreground(ui,
        property_view_clear(bp, ui, id, false) && !chrome::footer_cover_owns_input(bp, ui.ctx()));
    let private_form_presented = private_foreground
        && private_beta_form_presented(steam_launcher, id, owned.as_ref());
    let private_scope = properties_owner
        .filter(|&owner| private_form_presented && owner == state.steam_id && state.launch_epoch != 0
            && state.online() && state.phase == client::state::Phase::LoggedIn
            && property_view_clear(bp, ui, id, has_inline_confirm)
            && !bp.in_game() && !blocked_by_game && !f.app.exiting)
        .map(|owner| (owner, state.launch_epoch, id, bp.page_since.to_bits(), bp.page_focus_epoch));
    let viewport_id = ui.ctx().viewport_id();
    let ui_locale = i18n::language().code();
    let beta_presentation = Id::new((ui_locale, snap.language.as_str()));
    let beta_connection = (state.connection_attempt, state.connection_attempt_floor);
    // Layout scale and device scale may change without moving a compact
    // row in points. They still change which presentation owns old input.
    let private_beta_presentation = beta_scaled_presentation(
        beta_presentation, s, props_rail_scale, ui.ctx().pixels_per_point(),
    );
    let public_beta_presentation = private_beta_presentation;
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
    let check_before = private.as_ref().and_then(CheckFocusBefore::capture);
    if sync_private_beta_visit(
        &mut private, private_scope, private_beta_presentation, ui.ctx(), volatile_key, pass, frame, now,
    ) {
        bp.focus.take_press();
    }
    // Drain the foreground controller edge before any public branch/button can
    // see it while the scoped local keyboard owns input.
    let editor_open = private.as_ref().is_some_and(|visit| visit.keyboard.is_some());
    let private_blocks_mutation = editor_open || private.as_ref().is_some_and(|visit|
        visit.pending.is_some() || visit.changed_frame == frame);
    let public_review_available = !editor_open && !snap.dlc_pending
        && bp.manage.dlc_plan.is_none() && private.as_ref().is_none_or(|visit| visit.pending.is_none());
    // A newly repainted private pane still fences mutations this frame,
    // but must not hide a valid public opener while handing focus back from B.
    let public_switch_allowed = public_review_available && !private_blocks_mutation;
    let edges = take_private_beta_edges(ui.ctx(), private_scope);
    let (editor_dir, editor_confirm) = if private_beta_input_fenced(ui.ctx()) {
        (None, false)
    } else { edges };
    if editor_open { bp.focus.take_press(); }

            if wide_fields.is_none() && !odin_body {
                let hdr = Rect::from_min_size(pos2(left, y), vec2(width, 26.0 * s));
                primitives::sp_section_header(ui.painter(), hdr, t!("Game Versions & Betas"), s);
                y = hdr.bottom() + 4.0 * s;
            }


    // Refresh local manifest build/branch on entering or re-entering Betas
    // (or when the selected copy mismatches cached source), even within 10s.
    let visit = (bp.page_since.to_bits(), bp.page_focus_epoch);
    bp.manage.refresh_betas_manifest_on_entry(
        id, installed.as_ref(), &f.app.local.libraries, op_busy, visit, frame,
    );

    // A synthetic demo may supply a valid synthetic identity for read-only paint; mutation remains separately forbidden.
    let readback_current = !f.app.exiting
        && beta_readback_current(super::super::identity::viewer(state), state.steam_id,
            state.launch_epoch, id, bp.manage.app_id);
    let (proven_build_id, installed_branch) =
        if let Some((build, branch)) = beta_proven_installed(readback_current, id, installed.as_ref(), &bp.manage) {
            (Some(build), crate::builtin::library::display_branch("", branch).to_owned())
        } else {
            (None, String::new())
        };
    let chosen = beta_chosen_branch(readback_current,
        has_manage_snapshot.then_some(snap.branch.as_str()),
        proven_build_id.map(|_| installed_branch.as_str())).to_owned();
    let proven_installed = proven_build_id.map(|build| (installed_branch.as_str(), build));
    let saved_choice = (readback_current && has_manage_snapshot && !snap.branch.is_empty()).then_some(snap.branch.as_str());
    let mut public_branches = owned.as_ref().filter(|o| readback_current && o.app_id == id)
        .map(|o| beta_table_rows(&o.branches, &installed_branch, &chosen, steam_launcher))
        .unwrap_or_default();
    sort_public_versions(&mut public_branches);

    let review_key = Id::new(("w18-public-beta-review", viewport_id, id));
    let live_owner = public_beta_action_owner(super::super::identity::viewer(state).filter(|owner| *owner == state.steam_id
        && state.launch_epoch != 0 && state.online() && !state.account.is_empty() && !f.app.demo
        && has_manage_snapshot && owned.as_ref().is_some_and(|app| app.app_id == id && !app.is_dlc())));
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let live_owner = live_owner.filter(|_| state.held.catalog_ready);
    let note_scope = (live_owner, state.launch_epoch, visit);
    let notice_scope = (note_scope, beta_connection);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let volume_key = review_key.with("volume");
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let frozen_volume = ui.ctx().data(|d| d.get_temp::<Option<local::odin_storage::LibraryId>>(volume_key)).flatten();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let live_volume = installed.as_ref().and_then(|g| local::odin_storage::scanned_library(&g.library).ok());
    let note_key = review_key.with("changed");
    let branch_failure_key = review_key.with("preference-unavailable");
    let fence_key = review_key.with("fence");
    let receipt = ui.ctx().data(|d| d.get_temp::<PublicBetaReview>(review_key));
    let touch_cancel = ui.input(|input| input.events.iter().any(|event| {
        matches!(event, egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. })
    }));
    let visibility_ok = property_view_clear(bp, ui, id,
        bp.manage.confirm_uninstall || bp.manage.cleanup_plan.is_some() || bp.manage.dlc_plan.is_some());
    // Search is local to this exact viewer, app, connection and contiguous
    // Properties visit. It only filters visibility; the unfiltered catalog
    // still supplies exact eligibility, installed readback and manifests.
    let search_key = review_key.with("branch-search");
    let search_id = search_key.with("focus");
    let search_scope = readback_current.then(|| Id::unique((state.steam_id, state.launch_epoch, visit, id,
        beta_connection)));
    let search_edit = search_id.with(search_scope);
    let previous_search = ui.ctx().data(|d| d.get_temp::<BetaBranchFilter>(search_key));
    let mut search = search_scope.map(|scope| BetaBranchFilter::for_frame(scope, frame, previous_search.clone()));
    if let Some(stale) = previous_search.filter(|old| Some(old.scope) != search_scope
        || frame.checked_sub(old.frame).is_none_or(|gap| gap > 1)) {
        ui.ctx().memory_mut(|m| m.surrender_focus(search_id.with(Some(stale.scope))));
        if [bp.focus.current, pending_focus, bp.preferred].contains(&Some(search_id)) {
            let rail = GamePropertiesTab::Betas.id();
            bp.focus.take_press();
            bp.focus.redirect_direction(rail);
            bp.preferred = Some(rail);
            pending_focus = None;
        }
    }
    let mut search_blocks = false;
    let mut search_changed = false;
    let mut search_visible = false;
    if let Some(filter) = search.as_mut().filter(|filter| public_branches.len() > 1 || !filter.query.is_empty()
        || bp.focus.current == Some(search_id)) {
        let rect = Rect::from_min_size(pos2(left, y), vec2(width, row_h.max(hit_floor)));
        let before = filter.query.clone();
        search_blocks = beta_search_field(ui, &mut bp.focus, search_id, search_edit, rect, clip,
            &mut filter.query, visibility_ok && !editor_open && !private_blocks_mutation
                && bp.manage.beta_preview.is_none() && !touch_cancel, s);
        search_changed = before != filter.query;
        search_visible = true;
        y = rect.bottom() + card_gap;
    } else if [bp.focus.current, pending_focus, bp.preferred].contains(&Some(search_id)) {
        let rail = GamePropertiesTab::Betas.id();
        bp.focus.take_press();
        bp.focus.redirect_direction(rail);
        bp.preferred = Some(rail);
        pending_focus = None;
    }
    if ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard() {
        ui.ctx().data_mut(|d| {
            if let Some(filter) = search.clone() { d.insert_temp(search_key, filter); }
            else { d.remove::<BetaBranchFilter>(search_key); }
        });
    }
    let query = search.as_ref().map_or(String::new(), |filter| filter.query.trim().to_lowercase());
    let default_label = t!("None (default version)");
    let visible_branches = public_branches.iter().copied()
        .filter(|branch| beta_branch_filter_matches(&branch.name, default_label, &query))
        .collect::<Vec<_>>();
    let switch_id = installed.as_ref().filter(|_| {
        readback_current && beta_branch_filter_matches(&chosen, default_label, &query) && match proven_installed {
            Some((current, _)) => chosen != current,
            None => saved_choice.is_some_and(|saved| saved != "public"),
        }
    }).map(|g| {
        manage::switch_id(id, &bp.manage.installed_build, &chosen, &public_branches)
            .unwrap_or_else(|| Id::unique(("w18-unavailable-switch", id, &chosen)))
            .with((&g.library, &g.install_dir))
    });
    let online = state.online();
    let login_epoch = state.launch_epoch;
    let exiting = f.app.exiting;
    let current_review = |bp: &BigPicture| {
        if !PUBLIC_BETA_MUTATION_AVAILABLE { return Err(PublicBetaHold::Unsupported); }
        if offline_apply || !online { return Err(PublicBetaHold::Offline); }
        if defer_copy || blocked_by_game || snap.dlc_pending || bp.manage.dlc_plan.is_some() || !visibility_ok
            || bp.in_game() || exiting
        {
            return Err(PublicBetaHold::Busy);
        }
        let g = installed.as_ref().filter(|g| g.app_id == id).ok_or(PublicBetaHold::Metadata)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if live_volume.is_none() {
            return Err(PublicBetaHold::Metadata);
        }
        let owner = live_owner.filter(|owner| properties_owner == Some(*owner)
            && has_manage_snapshot && bp.manage.installed_build_for_copy(id, Some(g)).is_some())
            .ok_or(PublicBetaHold::Metadata)?;
        let o = owned.as_ref().ok_or(PublicBetaHold::Metadata)?;
        let (target, exact) = public_beta_manifest(o, id, &chosen)?;
        let mut preview = manage::build_beta_switch_preview(
            id, o, &installed_branch, bp.manage.installed_build.0,
            &chosen, g, &bp.manage.installed_depots,
        ).filter(|preview| preview.to_build == target.build_id).ok_or(PublicBetaHold::Metadata)?;
        // The review may quote only known exact manifests, never public data
        // for a branch with a missing target. The worker still revalidates.
        preview.estimated_target_bytes = exact.iter()
            .fold(0u64, |sum, (_, _, bytes)| sum.saturating_add(*bytes));
        let signature = Id::new((owner, login_epoch, visit, id, &g.library, &g.install_dir,
            (g.last_updated, g.last_update_bytes, g.size_on_disk), &bp.manage.installed_build,
            &snap.branch, target.build_id, target.updated, exact))
            .with((beta_connection, beta_presentation, &target.description));
        Ok((preview, signature))
    };
    let candidate = switch_id.map(|_| current_review(bp));
    let live = candidate.as_ref().and_then(|c| c.as_ref().ok());
    let live_opener = beta_review_opener(switch_id, live.map(|(_, signature)| *signature),
        public_review_available);
    let ready_switch = live_opener.map(|(id, _)| id);
    let presentation_scope = live_owner.filter(|_| has_manage_snapshot && online && visibility_ok
        && !defer_copy && !blocked_by_game && !snap.dlc_pending && bp.manage.dlc_plan.is_none()
        && !bp.in_game() && !f.app.demo && !exiting)
        .map(|owner| Id::new((owner, login_epoch, visit, id,
            installed.as_ref().map(|g|(&g.library,&g.install_dir,g.last_updated,g.last_update_bytes,g.size_on_disk)),
            &bp.manage.installed_build, beta_connection, public_beta_presentation)));
    let failure_scope = presentation_scope.filter(|_| !editor_open && ui.is_visible()
        && super::super::handoff::focused(ui.ctx()))
        .map(|_| Id::unique((note_scope, id, beta_connection,
            installed.as_ref().map(|g| (&g.library, &g.install_dir)), &bp.manage.installed_build)));
    // Unlike input tickets, failure feedback survives pure layout reflow.
    let failed_selection = |branch: &str| failure_scope.and_then(|scope|
        owned.as_ref().and_then(|o| public_beta_pick_signature(o, id, branch, scope, &snap.branch)));
    let selection_scope = presentation_scope.filter(|_|public_switch_allowed);
    let pick_signature = |branch: &model::Branch| selection_scope.and_then(|scope|
        owned.as_ref().and_then(|o| public_beta_pick_signature(o,id,&branch.name,scope,&snap.branch)));
    let same_branch = visible_branches.iter().find(|branch| branch.name == chosen && pick_signature(branch).is_some())
        .map(|branch| beta_branch_id(id, &branch.name));
    let cancel_id = Id::unique(("bp-manage-beta-cancel", id));
    let focus_return = beta_focus_return(receipt, live_opener, same_branch, GamePropertiesTab::Betas.id());
    let frozen = bp.manage.beta_preview.clone();
    let reviewing = frozen.is_some();
    let review_current = frozen.as_ref().is_some_and(|preview| {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if frozen_volume != live_volume {
            return false;
        }
        public_beta_still_current(preview, receipt, live.map(|(preview, scope)| (preview, *scope)), frame)
    });
    let invalid = frozen.is_some() && !review_current;
    let retire_preview = (frozen.is_some() && (invalid || touch_cancel))
        || (frozen.is_none() && receipt.is_some()); // physical B resolved it upstream
    if retire_preview {
        if frozen.is_some() {
            bp.manage.cancel_inline_confirm(&mut bp.focus);
        }
        bp.focus.take_press();
        bp.focus.redirect_direction(focus_return);
        bp.preferred = Some(focus_return);
        pending_focus = (focus_return != GamePropertiesTab::Betas.id()).then_some(focus_return);
        ui.ctx().data_mut(|d| {
            d.remove::<PublicBetaReview>(review_key);
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            d.remove::<Option<local::odin_storage::LibraryId>>(volume_key);
            d.insert_temp(fence_key, frame);
            if invalid { d.insert_temp(note_key, notice_scope); }
        });
        ui.ctx().request_repaint();
    }
    // An old selectable switch is not part of today's focus graph at all.
    let previous_key = review_key.with("focusable-opener");
    let previous_switch = ui.ctx().data_mut(|d| {
        let old = d.get_temp::<Id>(previous_key);
        if let Some(new) = ready_switch { d.insert_temp(previous_key, new); }
        else { d.remove::<Id>(previous_key); }
        old
    });
    if let Some(old) = previous_switch.filter(|old| Some(*old) != ready_switch) {
        if pending_focus == Some(old) { pending_focus = Some(focus_return); }
        if bp.preferred == Some(old) { bp.preferred = Some(focus_return); }
        if bp.focus.current == Some(old) {
            bp.focus.take_press();
            bp.focus.moved = true;
            bp.focus.current = Some(focus_return);
        }
    }
    let no_reuse = touch_cancel || retire_preview || search_blocks || search_changed || private_beta_input_fenced(ui.ctx())
        || ui.ctx().data(|d| d.get_temp::<u64>(fence_key)) == Some(frame);

    // Remember actual selectable IDs for this exact visit. If a refresh
    // invalidates the focused branch, quarantine the same edge and return to
    // a current selectable row/section rather than a hidden ordinal.
    let branch_rows_key=review_key.with("selectable-rows");
    let known_rows=public_branches.iter().map(|b|beta_branch_id(id,&b.name)).collect::<Vec<_>>();
    let selectable_rows=BetaChoiceRows {visit:note_scope,ids:visible_branches.iter()
        .filter(|b|pick_signature(b).is_some()).map(|b|beta_branch_id(id,&b.name)).collect()};
    let old_rows=ui.ctx().data_mut(|d|{
        let old=d.get_temp::<BetaChoiceRows>(branch_rows_key);
        d.insert_temp(branch_rows_key,selectable_rows.clone());
        old
    });
    let retired_target=beta_retired_row(old_rows.as_ref(),&selectable_rows,&known_rows,
        [bp.focus.current,pending_focus,bp.preferred],same_branch,GamePropertiesTab::Betas.id());
    if let Some(fallback)=retired_target {
        let fallback = if search_visible && (search_blocks || search_changed) { search_id } else { fallback };
        bp.focus.take_press();
        bp.focus.redirect_direction(fallback);
        bp.preferred=Some(fallback);
        pending_focus=(fallback!=GamePropertiesTab::Betas.id()).then_some(fallback);
        ui.ctx().request_repaint();
    }
    if touch_cancel||retired_target.is_some(){ui.ctx().data_mut(|d|d.insert_temp(fence_key,frame));}
    let no_reuse=no_reuse||retired_target.is_some();
    if search_blocks || search_changed {
        bp.focus.take_press();
        ui.ctx().data_mut(|d| d.insert_temp(fence_key, frame));
    }

    let reader_clear = private_foreground && visibility_ok && !editor_open && !exiting;
    let empty_reader = reader_clear
        .then(|| (&*ui, Id::unique(("bp-beta-public-status", viewport_id, id, visit))));
    if visible_branches.is_empty() && !query.is_empty() {
        let painter = ui.painter().with_clip_rect(clip);
        let empty = beta_readonly_details_with_status(&painter, pos2(left, y), width, s, hit_floor,
            t!("Versions & betas"), t!("No results"), empty_reader);
        y = empty.bottom() + card_gap;
    } else if public_branches.is_empty() {
        let default_known=chosen=="public" && (installed.is_some() && installed_branch=="public"
            && bp.manage.installed_build.0!=0 || owned.as_ref().is_some_and(|o|public_beta_manifest(o,id,"public").is_ok()));
        let empty_caption=if default_known {t!("None (default version)")}else{t!("Unavailable")};
        let painter = ui.painter().with_clip_rect(clip);
        let empty = beta_readonly_details_with_status(&painter, pos2(left, y), width, s,
            if odin_body { card_single_h } else { row_h }, t!("Versions & betas"), empty_caption, empty_reader);
        y = empty.bottom() + card_gap;
    } else if let Some(fields) = wide_fields {
        y = beta_version_header(ui, clip, left, width, fields);
    }
    let (scroll_pos, scrolling) = {
        let sc = bp.scroller("page");
        (sc.pos, sc.pos != sc.target || f.stick_scroll != 0.0
            || ui.input(|i| i.smooth_scroll_delta != Vec2::ZERO))
    };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mut picked = false;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let picked = false;
    let branch_view = (visibility_ok && !blocked_by_game && !exiting && !bp.in_game()
        && !private_beta_input_fenced(ui.ctx()) && !no_reuse
        && public_review_available && !private_blocks_mutation && frozen.is_none()
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && !(f.lb || f.rb || f.lt || f.rt)
        && live_owner.is_some())
        .then(|| Id::new(("beta-branch-input", viewport_id, id, note_scope, &snap.branch, &query)));
    let mut branch_failure = beta_current_choice_failure(ui.ctx(), branch_failure_key, now, |name| {
        if reviewing || retire_preview || touch_cancel { None } else { failed_selection(name) }
    });
    let mut failed_row = None;
    for (index, &branch) in visible_branches.iter().enumerate() {
        let lang = i18n::language();
        let label = beta_compact_branch_label(branch, lang);
        let selected = chosen == branch.name;
        let row_status = beta_version_status((&branch.name, branch.build_id), &chosen,
            proven_installed, saved_choice);
        let status = row_status.map(beta_status_label);
        let signature=pick_signature(branch);
        let enabled = beta_row_focusable(signature, reviewing || retire_preview);
        // The presentation reason is the actual durable branch capability,
        // not whether the current private editor has temporarily fenced input.
        let reason = if !PUBLIC_BETA_MUTATION_AVAILABLE { Some(public_beta_hold_label(PublicBetaHold::Unsupported)) }
            else if !online { Some(public_beta_hold_label(PublicBetaHold::Offline)) }
            else if blocked_by_game || defer_copy || snap.dlc_pending || bp.manage.dlc_plan.is_some() {
                Some(public_beta_hold_label(PublicBetaHold::Busy))
            }
            else if presentation_scope.is_none() { Some(t!("Unavailable")) }
            else { owned.as_ref().and_then(|o|public_beta_manifest(o,id,&branch.name).err()).map(public_beta_hold_label) };
        let expanded_status=match (status,reason){
            (Some(status),Some(reason))=>Some(format!("{status} · {reason}")),
            (Some(status),None)=>Some(status.to_owned()),
            (None,Some(reason))=>Some(reason.to_owned()),
            _=>None,
        };
        let branch_id=beta_branch_id(id,&branch.name);
        if enabled { beta_restore_focus(&mut pending_focus, branch_id, &mut bp.preferred, &mut bp.focus); }
        let minimum=wide_fields.map_or(if odin_body{card_detail_h}else{row_h},
            |fields|fields.version_height(index,hit_floor)).max(hit_floor);
        let wide=wide_fields.is_some();
        let unit=wide_fields.map_or(s,|fields|fields.unit);
        let p=ui.painter();
        let name: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_name(branch, lang)
        } else if branch.name=="public" {
            std::borrow::Cow::Borrowed(t!("None (default version)"))
        } else {
            std::borrow::Cow::Borrowed(branch.name.as_str())
        };
        let desc: std::borrow::Cow<'_, str> = if wide {
            beta_branch_wide_desc(branch, lang)
        } else {
            std::borrow::Cow::Borrowed(branch.description.as_str())
        };
        let sub=match (desc.is_empty(),status){
            (true,Some(status))=>status.to_owned(),(true,None)=>String::new(),
            (false,Some(status))=>format!("{desc} · {status}"),
            (false,None)=>desc.into_owned(),
        };
        let old_text_width=if wide{(width*0.71-40.0*unit).max(1.0)}else{(width*0.44).max(1.0)};
        let date_stacked=wide && branch.updated!=0 && (width<260.0*unit
            || paint::text_width(p,&ui::date(branch.updated),w::font(SpTypography::FIELD_DESC*unit))>width*0.26);
        let detail_required = beta_has_hard_break(name.as_ref(), &sub)
            || (!wide && (selected && matches!(row_status, Some(BetaVersionStatus::Installed
                | BetaVersionStatus::CurrentInstalled))
                || status.is_some_and(|label| paint::text_width(p, label,
                    w::font(SpTypography::FIELD_DESC * unit)) > width * 0.25)));
        let overflow=beta_expanded_layout(reason,date_stacked,detail_required,
            paint::text_width(p,if wide{name.as_ref()}else{label.as_ref()},w::font_semibold(SpTypography::ACTIVITY_META*unit)),
            paint::text_width(p,&sub,w::font(SpTypography::FIELD_DESC*unit)),old_text_width);
        let text=overflow.then(||beta_row_text(p,branch,expanded_status.as_deref(),width,minimum,wide,unit));
        let height=text.as_ref().map_or(minimum,|t|t.height);
        let rect=Rect::from_min_size(pos2(left,y),vec2(width,height));
        let target = if overflow { beta_leading_target(rect, minimum) } else { rect };
        if branch_failure.as_ref().is_some_and(|failure| failure.target == branch.name) {
            failed_row = Some(target);
        }
        let draw=|ui:&mut Ui,focus:&mut Focus|{
            if let Some(text)=text.as_ref(){
                paint_expanded_beta_row(ui,focus,branch_id,rect,target,clip,branch,text,selected,index,enabled,wide,unit)
            }else if !enabled {
                beta_readonly_compact_row(ui,rect,clip,branch,status,selected,index,wide,unit);
                false
            }else if let Some(fields)=wide_fields{
                wide_version_row(ui,focus,branch_id,rect,clip,branch,status,selected,index,fields.unit)
            }else{
                paint_compact_beta_choice(ui,focus,branch_id,rect,clip,branch,label.as_ref(),status,odin_body,s)
            }
        };
        let permit=signature.filter(|_|enabled&&!no_reuse&&!picked&&ui.ctx().current_pass_index()==0&&!ui.ctx().will_discard())
            .zip(branch_view).map(|(sig,view)|sig.with(view));
        beta_reveal_changed_placement(ui,&mut bp.focus,branch_id,target,clip,
            beta_branch_placement_scope(note_scope, id, signature.filter(|_| enabled)),
            scroll_pos,scrolling,permit.is_some());
        beta_reveal_clipped_press(ui,&mut bp.focus,branch_id,target,clip,permit.is_some());
        let activated=beta_guarded_row(ui,&mut bp.focus,branch_id,target,clip,permit,!scrolling,draw);
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let _ = activated;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if activated && enabled && !picked && !selected{
            picked=true;
            let target_name=branch.name.clone();
            let committed=with_library(f.app,f.actions,|lib,cx|{
                let issued = lib.game_manage_snapshot(id);
                if issued.branch != snap.branch || issued.language != snap.language
                    || i18n::language().code() != ui_locale || lib.is_app_busy(cx,id)
                    || cx.state.steam_id!=live_owner.unwrap_or_default() || cx.state.launch_epoch!=login_epoch
                    || (cx.state.connection_attempt, cx.state.connection_attempt_floor) != beta_connection
                    || !cx.state.online() || cx.state.playing==Some(id) || cx.state.launching==Some(id)
                {return false;}
                let current=cx.state.apps.as_ref().and_then(|apps|apps.get(&id));
                let current_signature=selection_scope.and_then(|scope|current.and_then(|o|
                    public_beta_pick_signature(o,id,&target_name,scope,&snap.branch)));
                if current_signature!=signature{return false;}
                live_owner.is_some_and(|owner|lib.select_public_beta(cx,owner,login_epoch,id,
                    &snap.branch,&target_name,branch.build_id,branch.updated))
            }).unwrap_or(false);
            if let Some(selection) = failed_selection(&target_name) {
                beta_choice_failure_outcome(ui.ctx(), branch_failure_key, committed,
                    target_name, selection, now);
            }
            branch_failure = beta_current_choice_failure(ui.ctx(), branch_failure_key, now, failed_selection);
            failed_row = branch_failure.as_ref().map(|_| target);
            if committed {
                // Installing is a separate action. Keep focus on the option
                // the user just picked, even if statuses rewrap the next frame.
                pending_focus = Some(branch_id);
            }
            bp.focus.take_press();bp.focus.moved=true;
            ui.ctx().data_mut(|d|d.insert_temp(fence_key,frame));
            ui.ctx().request_repaint();
        }
        y+=height+if wide_fields.is_none()&&odin_body{card_gap}else{0.0};
    }

    if !public_branches.is_empty() && live_owner.is_none() {
        let reason = if PUBLIC_BETA_MUTATION_AVAILABLE && !online { t!("Go online to apply changes") } else { t!("Unavailable") };
        y = paint::wrapped(&ui.painter().with_clip_rect(clip), pos2(left, y),
            reason, w::font(14.0 * s), SpPalette::FIELD_LABEL,
            width, usize::MAX).bottom() + 8.0 * s;
    }

    let (unrepresented_build, unrepresented_choice) = beta_missing_readbacks(&public_branches,
        proven_installed, saved_choice);
    if unrepresented_build.is_some() || unrepresented_choice {
        let painter = ui.painter().with_clip_rect(clip);
        for (label, value) in [
            (beta_status_label(BetaVersionStatus::CurrentInstalled),
                unrepresented_build.map(|build| format!("#{build}"))),
            (t!("Selected game version"),
                unrepresented_choice.then(|| t!("Unavailable").to_owned())),
        ] {
            if let Some(value) = value {
                let row = beta_readonly_details(&painter, pos2(left, y + 6.0 * s),
                    width, s, hit_floor, label, &value);
                y = row.bottom() + 6.0 * s;
            }
        }
    }

    let action_label = t!("Switch now");
    if let Some(switch) = switch_id {
        y += 10.0 * s;
        if let (Some(preview), Some(receipt), Some((_, scope))) = (&frozen, receipt, live)
            && !retire_preview
        {
            let detail = format!("{} · {} (#{}) → {} (#{}) · {}: {} · {}",
                t!("Confirm branch switch (preview)"), preview.from_branch, preview.from_build,
                preview.to_branch, preview.to_build, t!("Target path"), preview.target_path.display(),
                t!("Cancel touches zero files. Switching branches never touches saves, shared runtimes, or other games."));
            // Keep the real review target and warning readable even when
            // a branch/path has no spaces and the original 3-line box cannot fit.
            let p = ui.painter().with_clip_rect(clip);
            let icon_w = paint::text_width(&p, icons::WARNING, w::font(16.0 * s));
            let text_x = left + 24.0 * s + icon_w;
            let text_width = (width - 36.0 * s - icon_w).max(1.0);
            let content = beta_wrapped_text(&p, &detail, w::font(SpTypography::ACTIVITY_META * s),
                SpPalette::HIGH_EMPHASIS, text_width);
            let callout = Rect::from_min_size(pos2(left, y), vec2(width, (76.0 * s).max(content.size().y + 20.0 * s)));
            primitives::sp_warning_callout(&p, callout, "", false, s);
            let p = p.with_clip_rect(callout.intersect(clip));
            paint::line_galley(&p, pos2(text_x, callout.center().y), Align2::LEFT_CENTER,
                &detail, content, SpPalette::HIGH_EMPHASIS);
            y = callout.bottom() + 10.0 * s;

            bp.preferred = Some(cancel_id);
            beta_restore_focus(&mut pending_focus, cancel_id, &mut bp.preferred, &mut bp.focus);
            let cancel_label = t!("Cancel");
            let [cancel_layout, confirm_layout] = beta_review_actions(
                ui.painter(), pos2(left, y), width, s, cancel_label, action_label,
            );
            // Focus, host reveal, the complete-row guard and the painter all
            // use exactly the measured, translated action rectangle.
            let cancel_rect = cancel_layout.rect;
            let confirm_rect = confirm_layout.rect;
            let navigable = frame > receipt.opened_frame && ui.ctx().current_pass_index() == 0
                && !ui.ctx().will_discard() && !no_reuse && public_switch_allowed;
            let fresh = navigable && receipt.accepts_new_input(frame, public_beta_presentation);
            if ui.is_visible() && !ui.ctx().will_discard() {
                // Keep the review and its exact Back target during reflow, but
                // a different presentation first needs to draw before acting.
                ui.ctx().data_mut(|d| d.insert_temp(review_key, PublicBetaReview {
                    presented_frame: frame, presentation: public_beta_presentation, ..receipt
                }));
            }
            let confirm_id = switch.with("confirm");
            // The actions sit side by side when there is room, but the
            // review still owns vertical gamepad navigation. A direction
            // edge may never double as confirmation.
            if navigable && let Some(target) = beta_review_vertical_target(
                bp.focus.last_dir, cancel_id, confirm_id,
            ) {
                bp.focus.take_press();
                bp.focus.redirect_direction(target);
            }
            let action_scope = scope.with((receipt.opened_frame, public_beta_presentation));
            let placement_scope = Some(scope.with(receipt.opened_frame));
            beta_reveal_changed_placement(ui, &mut bp.focus, cancel_id, cancel_rect, clip,
                placement_scope, scroll_pos, scrolling, navigable);
            beta_reveal_changed_placement(ui, &mut bp.focus, confirm_id, confirm_rect, clip,
                placement_scope, scroll_pos, scrolling, navigable && !picked);
            beta_reveal_clipped_press(ui,&mut bp.focus,cancel_id,cancel_rect,clip,navigable);
            beta_reveal_clipped_press(ui,&mut bp.focus,confirm_id,confirm_rect,clip,navigable && !picked);
            let cancel = beta_guarded_public_row(ui, &mut bp.focus, cancel_id, cancel_rect, clip,
                fresh.then_some(action_scope),
                |ui, focus| paint_beta_action(ui, focus, cancel_id, clip, &cancel_layout,
                    cancel_label, icons::X, SpButtonKind::Neutral, s, true));
            let confirmed = beta_guarded_public_row(
                ui, &mut bp.focus, confirm_id, confirm_rect, clip,
                (fresh && !cancel && !picked).then_some(action_scope),
                |ui, focus| paint_beta_action(ui, focus, confirm_id, clip, &confirm_layout,
                    action_label, icons::DOWNLOAD, SpButtonKind::InstallBlue, s, true),
            );
            if cancel || picked || confirmed {
                // Rebuild from live public metadata at the confirmation edge, even
                // when the rendered review appeared current. No private grant is
                // a source for this transaction.
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let latest = confirmed.then(|| current_review(bp)).and_then(Result::ok);
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let matches = public_beta_still_current(
                    preview, Some(receipt), latest.as_ref().map(|(p, scope)| (p, *scope)), frame,
                );
                bp.manage.cancel_inline_confirm(&mut bp.focus);
                bp.focus.take_press();
                bp.focus.redirect_direction(focus_return);
                bp.preferred = Some(focus_return);
                pending_focus = (focus_return != GamePropertiesTab::Betas.id()).then_some(focus_return);
                #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                let dispatched = false;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                let mut dispatched = false;
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                if public_beta_can_send(matches && frozen_volume == live_volume, confirmed, cancel || picked, fresh)
                    && let (Some(g), Some(owner), Some(o)) = (&installed, live_owner, owned.as_ref())
                    && let Ok((target, manifests)) = public_beta_manifest(o, id, &chosen)
                {
                    // Real current Library preference, copy and plan admission
                    // are checked again. A true return is a request, not proof
                    // that the worker accepted it or that files changed.
                    dispatched = with_library(f.app, f.actions, |lib, cx| {
                        let live = lib.game_manage_snapshot(id);
                        if i18n::language().code() != ui_locale || live.language != snap.language
                            || (cx.state.connection_attempt, cx.state.connection_attempt_floor) != beta_connection
                        {
                            return false;
                        }
                        lib.submit_public_beta_switch(cx, owner, login_epoch, g,
                            &bp.manage.installed_build, &target.name, target.build_id, target.updated,
                            &manifests, frozen_volume.as_ref())
                    }).unwrap_or(false);
                }
                ui.ctx().data_mut(|d| {
                    d.remove::<PublicBetaReview>(review_key);
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    d.remove::<Option<local::odin_storage::LibraryId>>(volume_key);
                    d.insert_temp(fence_key, frame);
                    if confirmed && !dispatched && !cancel {
                        d.insert_temp(note_key, notice_scope);
                    }
                    if dispatched {
                        d.remove::<BetaReviewNotice>(note_key);
                    }
                });
                ui.ctx().request_repaint();
            }
            y = cancel_rect.bottom().max(confirm_rect.bottom()) + 14.0 * s;
        } else {
            let layout = beta_action_layout(ui.painter(), pos2(left, y), width.min(280.0 * s),
                s, action_label, icons::DOWNLOAD, true);
            let rect = layout.rect;
            if let Some((_, scope)) = live_opener {
                beta_restore_focus(&mut pending_focus, switch, &mut bp.preferred, &mut bp.focus);
                let can_open = !no_reuse && !picked && public_switch_allowed
                    && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
                beta_reveal_changed_placement(ui, &mut bp.focus, switch, rect, clip,
                    Some(scope), scroll_pos, scrolling, can_open);
                beta_reveal_clipped_press(ui,&mut bp.focus,switch,rect,clip,can_open);
                let activated = beta_guarded_public_row(
                    ui, &mut bp.focus, switch, rect, clip,
                    can_open.then_some(scope.with(public_beta_presentation)),
                    |ui, focus| paint_beta_action(ui, focus, switch, clip, &layout,
                        action_label, icons::DOWNLOAD, SpButtonKind::InstallBlue, s, true),
                );
                if activated && let Ok((preview, signature)) = current_review(bp) {
                    bp.manage.beta_preview = Some(preview);
                    pending_focus = Some(cancel_id);
                    ui.ctx().data_mut(|d| {
                        d.remove::<BetaReviewNotice>(note_key);
                        d.insert_temp(review_key, PublicBetaReview {
                            signature, opened_frame: frame, opener: switch, presented_frame: frame,
                            presentation: public_beta_presentation,
                        });
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        d.insert_temp(volume_key, live_volume.clone());
                        d.insert_temp(fence_key, frame);
                    });
                    ui.ctx().request_repaint();
                }
            } else if live.is_some() || candidate.as_ref().is_some_and(Result::is_err) {
                let reason=candidate.as_ref().and_then(|r|r.as_ref().err()).copied().map(public_beta_hold_label);
                // Paint the button in the original footprint, but register no
                // focus row, selectable widget, pointer or touch hit target.
                paint_beta_action(ui, &mut bp.focus, switch, clip, &layout, action_label,
                    icons::DOWNLOAD, SpButtonKind::InstallBlue, s, false);
                if let Some(reason)=reason {
                    let p = ui.painter().with_clip_rect(clip);
                    let text = beta_wrapped_text(&p, reason, w::font(14.0 * s), SpPalette::FIELD_LABEL, width);
                    let reason_rect = paint::line_galley(&p, pos2(left, rect.bottom() + 6.0 * s),
                        Align2::LEFT_TOP, reason, text, SpPalette::FIELD_LABEL);
                    y = (rect.bottom() + 28.0 * s).max(reason_rect.bottom() + 6.0 * s);
                } else {
                    y=rect.bottom()+14.0*s; // temporary private lock retains the original footprint
                }
            }
            if live.is_some() { y = rect.bottom() + 14.0 * s; }
        }
    }
    if current_beta_review_notice(ui.ctx(), note_key, notice_scope) {
        let p = ui.painter().with_clip_rect(clip);
        let note = beta_review_changed_copy(i18n::language());
        let galley=beta_wrapped_text(&p,note,w::font(14.0*s),SpPalette::FIELD_LABEL,width);
        let r=paint::line_galley(&p,pos2(left,y),Align2::LEFT_TOP,note,galley,SpPalette::FIELD_LABEL);
        y+=(24.0*s).max(r.height()+4.0*s);
    }


    // Official public reference: table followed by a label/help pair, then
    // a 40 CSS-pixel field, 10 gap and 160-wide secondary button. Stack only
    // when the full field and trailing action cannot coexist on narrow panes.
    let unit = wide_fields.map_or(s, |fields| fields.unit);
    let painter = ui.painter().with_clip_rect(clip);
    if private_form_presented {
        y += 20.0 * unit;
        let [title, help, check_label] = beta_private_copy(i18n::language());
        let title_galley = beta_wrapped_text(&painter, &title, w::font(14.0 * unit),
            SpPalette::HIGH_EMPHASIS, width);
        let title_rect = paint::line_galley(&painter, pos2(left, y), Align2::LEFT_TOP,
            &title, title_galley, SpPalette::HIGH_EMPHASIS);
        y += (21.0 * unit).max(title_rect.height() + 2.0 * unit);
        let help_ink = Color32::from_rgb(139, 146, 154);
        let help_galley = beta_wrapped_text(&painter, &help, w::font(14.0 * unit), help_ink, width);
        let help_rect = paint::line_galley(&painter, pos2(left, y), Align2::LEFT_TOP,
            &help, help_galley, help_ink);
        y += (26.0 * unit).max(help_rect.height() + 6.0 * unit);
        let (field, check, caption) =
            beta_code_controls(&painter, left, y, width, unit, hit_floor, &check_label);
        let scope_focus = private_scope.map(private_beta_focus_scope);
        let field_id = scope_focus.unwrap_or(volatile_key).with("field");
        let check_id = scope_focus.unwrap_or(volatile_key).with("check");
        let inputs_allowed = !editor_open && !private_beta_input_fenced(ui.ctx()) && !blocked_by_game
            && ui.ctx().current_pass_index() == 0
            && !ui.ctx().will_discard() && !(f.lb || f.rb || f.lt || f.rt);
        let overlay_bounds = WideBody::beta_overlay_bounds(screen,ui.ctx().content_rect(),
            clip.intersect(ui.clip_rect()),field);
        let field_enabled = !editor_open && !blocked_by_game
            && private.as_ref().is_some_and(|v| v.pending.is_none());
        let returned_field = field_enabled.then(|| private_beta_check_return(
            check_before, private.as_ref(), frame, bp.focus.current, check_id, field_id,
        )).flatten();
        let mut return_from_check = returned_field.is_some();
        if let Some(target) = returned_field {
            bp.focus.take_press();
            bp.focus.redirect_direction(target);
            bp.preferred = Some(target);
        }
        let settled = private.as_ref().is_some_and(|v| v.changed_frame != frame);
        let private_input = scope_focus.filter(|_| inputs_allowed && !picked && !no_reuse
            && settled && !return_from_check).map(|scope| scope.with(private_beta_presentation));
        // A fenced Back or settled response still paints/registers the exact
        // opener this frame. No activation is admitted until a fresh gesture.
        beta_reveal_clipped_press(ui,&mut bp.focus,field_id,field,clip,field_enabled&&private_input.is_some());
        let field_opened = if field_enabled && private_input.is_some() && overlay_bounds.is_some() {
            guarded_complete_property_row(ui, &mut bp.focus, field_id, field, clip, private_input,
                |ui, focus| focus.item(ui, field_id, field, clip, Place::Page).activated)
        } else {
            if editor_open && overlay_bounds.is_some() {
                bp.focus.current=Some(field_id);
                beta_focus_only(ui,&mut bp.focus,field_id,field,clip);
                bp.focus.hide_ring();
            } else if field_enabled {
                beta_focus_only(ui,&mut bp.focus,field_id,field,clip);
            }
            false
        };
        if private_beta_input_fenced(ui.ctx()) && field_enabled && bp.focus.current==Some(field_id)
            && overlay_bounds.is_some() {
            // Genuine Back returns to the same visible opener without adding
            // an arbitrary host scroll margin or replaying the closing press.
            manage::record_action_margin(ui.ctx(),id,0.0);
        }
        let editing = (editor_open && overlay_bounds.is_some() && ui.is_enabled() && ui.is_visible()
            && super::super::handoff::focused(ui.ctx())) || field_opened;
        let field_focused = field_enabled && bp.focus.current == Some(field_id);
        if editing || field_focused {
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
            if touch_cancel {
                if let Some(keyboard) = visit.keyboard.as_mut() { keyboard.discard_presses(); }
            }
            let accept_editor_input = editing && !touch_cancel && frame != visit.keyboard_opened
                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
                && i18n::language().code() == ui_locale;
            let mut finish = false;
            let mut cancel = false;
            let mut draft_changed = false;
            if accept_editor_input {
                // We never publish copy/cut/paste or pass plaintext to an egui
                // text widget/undo stack. Enter closes the editor, never sends.
                finish = ui.ctx().data(|d| d.get_temp::<u64>(volatile_key.with("enter"))) == Some(pass);
                ui.ctx().input_mut(|input| input.events.retain_mut(|event| {
                    match event {
                        egui::Event::Text(text) => {
                            let before = visit.draft.used;
                            for ch in text.chars() { visit.draft.push(ch); }
                            draft_changed |= visit.draft.used != before;
                            std::mem::take(text).into_bytes().fill(0);
                            false
                        }
                        egui::Event::Paste(text) => {
                            std::mem::take(text).into_bytes().fill(0);
                            false
                        }
                        egui::Event::Copy | egui::Event::Cut | egui::Event::Ime(_) => false,
                        egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => {
                            let before = visit.draft.used;
                            visit.draft.backspace();
                            draft_changed |= visit.draft.used != before;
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
            }
            let mask = if cancel { String::new() } else { visit.draft.masked() };
            paint_private_code_field(
                &painter, field, &mask, editing && !cancel && !finish, field_focused, unit,
            );
            if accept_editor_input {
                if !cancel && !finish && let Some(keyboard) = visit.keyboard.as_mut() {
                    keyboard.field_rect = Some(field);
                    keyboard.sync_target(field_id, &mask);
                    // The parent is the scrolled Properties body (with top
                    // and bottom chrome removed). Keyboard keys/Done own a
                    // foreground viewport overlay, not that body's clip.
                    // Only a fully visible current source field admits it.
                    let actions = if let Some(bounds)=overlay_bounds {
                        let mut overlay=ui.new_child(egui::UiBuilder::new()
                            .id_salt(field_id.with("private-beta-viewport")).max_rect(bounds));
                        overlay.set_clip_rect(bounds);
                        osk::draw_overlay(keyboard, &overlay, &f.t, unit, bounds, f.now,
                            t!("Done"), OskInput { dir: editor_dir, confirm: editor_confirm && editor_dir.is_none() && !finish && !cancel, ..Default::default() })
                    } else { cancel=true; Vec::new() };
                    for action in actions {
                        match action {
                            OverlayAction::Char(ch) => {
                                let before = visit.draft.used;
                                visit.draft.push(ch);
                                draft_changed |= visit.draft.used != before;
                            }
                            OverlayAction::Backspace => {
                                let before = visit.draft.used;
                                visit.draft.backspace();
                                draft_changed |= visit.draft.used != before;
                            }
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
                } else if draft_changed {
                    ui.ctx().request_repaint();
                }
            }
        } else {
            paint_private_code_field(&painter, field, "", false, field_focused, unit);
        }
        let check_focusable = private.as_ref().is_some_and(|v|
            v.keyboard.is_none() && v.pending.is_none() && v.draft.used > 0) && !blocked_by_game;
        let checking_owner = private.as_ref().is_some_and(|v|v.pending.is_some())
            && bp.focus.current == Some(check_id);
        let send_ready = inputs_allowed && !editing && private_input.is_some()
            && private.as_ref().is_some_and(|visit| visit.can_send(frame));
        beta_reveal_clipped_press(ui,&mut bp.focus,check_id,check,clip,check_focusable&&send_ready&&!field_opened);
        let requested = if check_focusable && send_ready && !field_opened {
            guarded_complete_property_row(ui, &mut bp.focus, check_id, check, clip,
                private_input,
                |ui, focus| {
                    if caption.rows.len() > 1 || caption.size().x + 28.0 * unit > check.width() {
                        paint_wrapped_beta_check(ui, focus, check_id, check, clip, &check_label, &caption, true)
                    } else {
                        primitives::sp_button(ui, focus, check_id, check, clip, None,
                            &check_label, SpButtonKind::Neutral, None, unit).activated
                    }
                })
        } else {
            if check_focusable || checking_owner { beta_focus_only(ui,&mut bp.focus,check_id,check,clip); }
            paint_wrapped_beta_check(ui, &mut bp.focus, check_id, check, clip, &check_label, &caption, false)
        };
        if requested && i18n::language().code() == ui_locale && let Some(visit) = private.as_mut() {
            visit.send_check(frame, now, |(owner, epoch, app_id, _, _), request, text| {
                f.app.client.try_check_app_beta(owner, epoch, app_id, request, text)
            });
            if visit.pending.is_none() && bp.focus.current==Some(check_id) {
                // Local dispatch rejection has no async interval; restore
                // the same field and show the true unavailable result.
                return_from_check=true;
                bp.focus.take_press();
                bp.focus.redirect_direction(field_id);
                bp.preferred=Some(field_id);
            }
        }
        y = check.bottom() + 14.0 * unit;
        let result = private.as_ref().filter(|visit| Some(visit.scope) == private_scope)
            .and_then(|visit| visit.note);
        let note = result.map(|note| note.label(online)).or_else(|| {
            beta_private_hold_label(online, blocked_by_game, private_scope.is_some(), reviewing)
                .map(str::to_owned)
        });
        let mut reveal_parts = Vec::new();
        if let Some(note) = note {
            let status_id = (reader_clear && !reviewing && result.is_some_and(Note::exposes_readonly_result))
                .then(|| field_id.with("readonly-status"));
            let status_rect = paint_beta_private_note(
                ui, &painter, pos2(left, y), width, unit, &note, status_id,
            );
            reveal_parts.push(status_rect);
            y += (24.0 * unit).max(status_rect.height() + 4.0 * unit);
        }
        if let Some(visit) = private.as_ref() {
            let granted = visit.granted_names();
            if !granted.is_empty() {
                // Deliberately separate from the public version selector and
                // switch/manifest path. Grants only identify eligible versions.
                let (next_y, granted_bounds) = paint_private_granted_section(
                    &painter, left, y, width, unit, clip, granted, i18n::language(),
                );
                y = next_y;
                if let Some(bounds) = granted_bounds {
                    reveal_parts.push(bounds);
                }
            }
            if visit.pending.is_some() { ui.ctx().request_repaint_after(Duration::from_millis(100)); }
            if let Some(due) = visit.draft_until {
                ui.ctx().request_repaint_after(due.saturating_duration_since(now));
            }
            if field_opened { ui.ctx().request_repaint(); }
        }
        if return_from_check && bp.focus.current == Some(field_id) && !bp.focus.by_pointer
            && let Some(result_rect) = WideBody::beta_result_bounds(reveal_parts)
            && let Some((start, end, view)) = WideBody::beta_result_reveal(
                field, result_rect, clip, bp.scroller("page").pos,
            )
        {
            bp.scroller("page").reveal(start, end, view, 0.0);
            // Host follows the actual focused field, without overriding
            // this measured one-shot field+result reveal with a default margin.
            manage::record_action_margin(ui.ctx(), id, 0.0);
            ui.ctx().request_repaint();
        }
    }
    if branch_failure.is_some() {
        // Keep the failure readable at the current scroll position, without
        // moving the selected branch or turning feedback into an action.
        let body = clip.intersect(Rect::from_min_max(
            pos2(left, clip.top()), pos2(left + width, clip.bottom()),
        ));
        let _ = paint_beta_choice_failure(ui.painter(), body, failed_row, s, i18n::language());
    }
}
