//! A game's achievements: yours, and optionally a friend's side by side,
//! like Steam's "Compare achievements".

use super::{HubView, Io, View};
use crate::bigpicture::{self as bp,RunningAchievementControl as AchControl,LauncherAchievementControl as PadControl};
use crate::builtin::achievement_summary::{achievement_rarity_number, completion_stats, model_global_percent, resolved_achievement_progress, SyncFreshness};
use client::Command;
use client::hub::{GlobalAchievement, GlobalAchievementsScope, GlobalAchievementsTicket, Request};
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Ui, vec2};
use i18n::t;
use model::{Achievement, AppId, SteamId, art};
use std::collections::HashMap;
use ui::{Theme, icons, widgets as w};

pub(super) fn show(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, friend: Option<SteamId>) {
    let selection_id = egui::Id::new(("achievement-selection", ui.ctx().viewport_id(), io.overlay));
    let running=bp::running_achievement_input(ui,io.state,app,friend);
    // The running overlay owns a different, sealed native input route. Never
    // attach the launcher search or tab state to that surface.
    let ordinary = running.is_none() && !io.overlay;
    let detail_page = ordinary
        && crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx());
    let native_global = detail_page && io.state.account != "demo";
    if !detail_page { hv.ach_page = AchievementPage::default(); }
    let launcher=detail_page.then(||bp::launcher_achievement_input(ui,io.state,app,friend)).flatten();
    if let Some(input)=running{
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        if !input.allowed{return;}
        if input.fresh{
            // This is an independent running-menu visit, not the prior
            // desktop/another game's filter or comparison.
            hv.ach_filter=0;hv.ach_sort=0;
        }
        if (input.clear_friend || input.fresh) && friend.is_some(){
            if let Some(last)=hv.stack.last_mut(){
                *last=View::Achievements{app,friend:None};
                bp::running_achievement_friend_selected(ui,None,input.clear_friend);
            }
            return;
        }
    }
    let scope = AchievementScope::read(io.state, app);
    let scope_key = egui::Id::new(("builtin-achievements-scope", ui.ctx().viewport_id(), io.overlay, running.is_some()));
    let previous = ui.ctx().data_mut(|d| {
        let previous = d.get_temp::<AchievementScope>(scope_key);
        d.insert_temp(scope_key, scope);
        previous
    });
    let changed = previous.is_none_or(|old| !old.same_view(scope));
    let refresh = changed || previous.is_some_and(|old| !old.online && scope.online);
    if changed {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        hv.ach_filter = 0;
        hv.ach_sort = 0;
        hv.ach_page = AchievementPage::default();
    }
    // A new account/epoch must not inherit a comparison selection from the
    // prior private view. The State already retires the account's records;
    // scope the view and its request throttle as well.
    let retire_friend = scope.owner.is_none() || previous.is_some_and(|old| old.identity() != scope.identity());
    if retire_friend && friend.is_some() {
        if let Some(last) = hv.stack.last_mut() { *last = View::Achievements { app, friend: None }; }
        if running.is_some() { bp::running_achievement_friend_selected(ui, None, true); }
        return;
    }
    let Some(owner) = scope.owner else {
        return w::empty(ui, t, icons::TROPHY, t!("Sign in to view achievements."), "");
    };
    if detail_page && scope.epoch == 0 {
        hv.ach_page = AchievementPage::default();
        return w::empty(ui,t,icons::TROPHY,t!("Achievements"),t!("Unavailable"));
    }
    let online = io.state.online();
    let comparison_key = scope_key.with("comparison-subject");
    let comparison_changed = ui.ctx().data_mut(|d| {
        let old = d.get_temp::<Option<SteamId>>(comparison_key).flatten();
        d.insert_temp(comparison_key, friend);
        old != friend
    });
    let lang = io.lang();
    let language_key = scope_key.with("content-language");
    let language_changed = ui.ctx().data_mut(|d| {
        let previous = d.get_temp::<String>(language_key);
        d.insert_temp(language_key, lang.clone());
        previous.is_some_and(|old| old != lang)
    });
    let refresh = refresh || language_changed;
    let have = io.state.achievement_list.contains_key(&app);
    let friend = friend.filter(|f| *f != 0 && *f != owner);
    let detail_scope = DetailScope { owner, epoch: scope.epoch, app, friend };
    let name = io.state.app_name(app).unwrap_or_default().to_string();
    let state = io.state;
    let view = resolve_achievement_view(state, app);
    let presentation = RowPresentation {
        detail_page,
        show_rarity: rarity_is_current(online, state.achievement_refresh_failed.contains(&app)),
    };
    if detail_page {
        if hv.ach_page.bind(AchievementPageScope {
            owner, epoch: scope.epoch, app, friend, online, language: lang.clone(),
            visit: launcher.map(|input| input.visit),
        }) == PageBinding::NewSubject {
            hv.ach_filter=0;
            hv.ach_sort=0;
            ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        }
        // This is solely the logged-in player's real history. No other
        // comparison subject contributes hours, and no cache implies zero.
        if online && scope.epoch != 0 && hv.should_request(
            format!("{}/own-history", scope.request_key(owner, &lang, None)),
            state.player_games.contains_key(&owner) && !refresh,
        ) {
            io.send(Command::LoadPlayerGames { steam_id: owner, language: lang.clone() });
        }
    }
    ui.add_space(14.0);
    if detail_page {
        detail_header(ui, t, app, &name, header_progress(&view), own_playtimes(state, scope));
    } else {
    // Existing desktop and running menu header are independent.
    ui.horizontal(|ui| {
        let (r, resp) = ui.allocate_exact_size(vec2(138.0, 64.0), Sense::click());
        w::image_or_title(ui, t, r, &art::header(app), &name, CornerRadius::same(4));
        if resp.on_hover_text(t!("Community hub")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
            && running.is_none_or(|input|!input.compare_open) {
            io.go(View::Hub { app, tab: super::HubTab::All });
        }
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(6.0);
            ui.label(w::text_bold(&name, if io.overlay { 18.0 } else { 24.0 }, t.text));
            ui.label(w::text(t!("Achievements"), 13.5, t.text_dim));
        });
    });
    }
    ui.add_space(12.0);
    let detail_anchor = detail_page.then(|| Rect::from_min_size(ui.cursor().min, vec2(1.0, 1.0)));
    let previous_projection = detail_page.then(|| (
        hv.ach_page.global, hv.ach_page.query.clone(), hv.ach_filter, hv.ach_sort,
    ));
    // Retire an unavailable order before painting any controls. A later
    // fresh read can offer rarity again, but must not reapply an old choice.
    hv.ach_sort = available_achievement_sort(hv.ach_sort, presentation.show_rarity);
    // Tabs belong to the ordinary page, not to the result of the private
    // read. A failed or unfinished My tab must still offer the Global tab.
    if detail_page {
        draw_achievement_tabs(ui, &mut hv.ach_page, launcher, selection_id, native_global);
    }
    if native_global && hv.ach_page.global {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        show_global_achievements(ui, t, io, &mut hv.ach_page, scope, &lang, launcher, detail_anchor);
        return;
    }
    hv.ach_page.global_read.close();
    // On an exact visit change, give an existing same-owner record a fresh
    // read when online, while keeping it visible. An old request key cannot
    // throttle a new account, launch epoch, game, or language.
    if online {
        let key = scope.request_key(owner, &lang, None);
        if refresh { hv.asked.remove(&key); }
        if hv.should_request(key, have && !refresh) {
            io.send(Command::LoadAchievements { app_id: app, language: lang.clone() });
        }
        if let Some(f) = friend {
            let key = scope.request_key(owner, &lang, Some(f));
            let fresh_scope = refresh || comparison_changed;
            if fresh_scope { hv.asked.remove(&key); }
            let have = friend_achievement_read(io.state, scope, f, &lang).is_some();
            hv.ask(io, key, have && !fresh_scope, || Request::Achievements {
                steam_id: f, app_id: app, language: lang.clone(),
            });
        }
    }
    if !online && matches!(io.state.achievement_list.get(&app), Some(Ok(_))) {
        caption_cached(ui, t);
    }
    if have && io.state.achievement_refresh_failed.contains(&app) {
        ui.horizontal_wrapped(|ui| {
            ui.label(w::text(t!("Couldn't refresh achievements. Showing previous results."), 13.0, t.text_dim));
            if io.state.online() {
                let response=w::button(ui,t,Some(icons::REFRESH),t!("Try again"),w::Kind::Secondary,w::Size::Sm);
                let accepted=if running.is_some(){bp::running_achievement_control(ui,&response,AchControl::RetryRefresh)}
                else if launcher.is_some(){bp::launcher_achievement_control(ui,&response,PadControl::RetryRefresh)}else{response.clicked()};
                if accepted{io.send(Command::LoadAchievements{app_id:app,language:lang.clone()});}
            }
        });
    }
    if running.is_some() || refresh || comparison_changed || !matches!(&view, AchievementView::Loaded(_)) {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
    }
    let loaded = matches!(&view, AchievementView::Loaded(_));
    if detail_page && !loaded {
        // The search field no longer exists on this paint. Its draft cannot
        // keep the native visit in editing-only mode and swallow the user's
        // local escape from an unavailable comparison. Preserve the query.
        hv.ach_page.cancel_search();
        if launcher.is_some() { bp::launcher_achievement_editing(ui, false); }
    }
    if !loaded && local_compare_clear_available(ordinary, friend, online, loaded) {
        // No friend list or remote data is needed to leave a comparison.
        // In particular an empty/private/error/offline own list may return
        // before the normal picker is painted.
        let mut clear = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(w::text(t!("Compare with"), 13.0, t.text_dim));
            clear = local_compare_clear_button(ui, t, launcher.is_some());
        });
        if clear {
            if launcher.is_some() { bp::launcher_achievement_compare(ui, false); }
            ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
            io.go(View::Achievements { app, friend: None });
            return;
        }
    }
    let mine = match view {
        AchievementView::Unavailable => return w::empty(ui, t, icons::TROPHY, t!("Sign in to view achievements."), ""),
        AchievementView::Loading { progress } => {
            if !detail_page { if let Some((done, total)) = progress { summary_only(ui, t, io.state, done, total); } }
            return w::loading(ui, t, &t!("Loading achievements…"));
        }
        AchievementView::OfflineEmpty => return w::empty(ui, t, icons::TROPHY, t!("You're offline"), t!("Achievement list has not been synced.")),
        AchievementView::OfflineSummary { done, total } => {
            if !detail_page { summary_only(ui, t, io.state, done, total); }
            ui.label(w::text(t!("You're offline"), 12.5, t.text_dim));
            return;
        }
        AchievementView::Error { error, progress } => {
            if !detail_page { if let Some((done, total)) = progress { summary_only(ui, t, io.state, done, total); } }
            let e = error.to_string();
            let message=t!("Couldn't load achievements: {error}", error=e);
            let again=if running.is_some()||launcher.is_some(){
                let mut accepted=false;
                ui.vertical_centered(|ui|{
                    ui.add_space(40.0);
                    ui.label(w::text(icons::WARNING,34.0,t.text_faint));
                    ui.add_space(6.0);
                    ui.label(w::text(i18n::tr_dyn(&message),14.0,t.text_dim));
                    ui.add_space(8.0);
                    if io.state.online(){
                        let response=w::button(ui,t,Some(icons::REFRESH),t!("Try again"),w::Kind::Secondary,w::Size::Sm);
                        accepted=if running.is_some(){bp::running_achievement_control(ui,&response,AchControl::RetryError)}
                            else{bp::launcher_achievement_control(ui,&response,PadControl::RetryError)};
                    }
                });
                accepted
            }else{super::error(ui,t,&message)};
            if again && io.state.online(){io.send(Command::LoadAchievements{app_id:app,language:lang});}
            return;
        }
        AchievementView::Empty => return w::empty(ui, t, icons::TROPHY, t!("No achievements"), t!("This game has no achievements.")),
        AchievementView::Loaded(l) => l.to_vec(),
    };
    let theirs: Option<Result<Vec<Achievement>, String>> = friend
        .and_then(|f| friend_achievement_read(io.state, scope, f, &lang))
        .map(|r| r.map(|rows| rows.to_vec()).map_err(str::to_owned));
    let matched: Vec<Option<&Achievement>> = match &theirs {
        Some(Ok(list)) => match_friend_achievements(&mine, list),
        _ => vec![None; mine.len()],
    };

    // The new detail header already contains the player's full progress.
    // Preserve the existing comparison summary and its explicit subject.
    if !detail_page || friend.is_some() {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if !detail_page {
            let done = mine.iter().filter(|a| a.unlocked).count();
            summary(ui, t, &art::avatar(io.state.me().and_then(|m| m.avatar_hash.as_deref())), &t!("You"), done, mine.len());
        }
        if let Some(f) = friend {
            ui.add_space(10.0);
            let p = io.state.persona(f);
            match &theirs {
                None | Some(Err(_)) if !online => {
                    ui.label(w::text(t!("No cached achievements for this player."), 13.0, t.text_dim));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().color(t.accent));
                        ui.label(w::text(t!("Loading {name}'s achievements…", name = p.name), 13.0, t.text_dim));
                    });
                }
                Some(Err(e)) if e == "private" => {
                    ui.label(w::text(t!("{name}'s game details are private.", name = p.name), 13.0, t.text_dim));
                }
                Some(Err(e)) if e == "none" => {
                    ui.label(w::text(t!("{name} doesn't have this game, or keeps game details private.", name = p.name), 13.0, t.text_dim));
                }
                Some(Err(e)) => {
                    ui.label(w::text(t!("Couldn't load {name}'s achievements: {error}", name = p.name, error = e), 13.0, t.danger));
                }
                Some(Ok(list)) if list.is_empty() => {
                    ui.label(w::text(t!("No comparable achievements."), 13.0, t.text_dim));
                }
                Some(Ok(list)) => {
                    let done = list.iter().filter(|a| a.unlocked).count();
                    summary(ui, t, &art::avatar(p.avatar_hash.as_deref()), &p.name, done, list.len());
                    if !online { caption_cached(ui, t); }
                }
            }
        }
    });
    ui.add_space(10.0);
    }

    if detail_page {
        let previous_query = hv.ach_page.query.clone();
        if launcher.is_some(){
            if let Some(text)=bp::launcher_achievement_take_search(ui){
                hv.ach_page.draft=text;hv.ach_page.submit_search();
            }
        }
        ui.add_enabled_ui(launcher.is_none_or(|i|i.allowed),|ui|detail_search(ui, t, &mut hv.ach_page, launcher));
        if hv.ach_page.editing || previous_query != hv.ach_page.query {
            ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        }
        ui.add_space(8.0);
    }
    // Compare picker, filter and order.
    let mut subject_changed = false;
    ui.add_enabled_ui(!detail_page || !hv.ach_page.editing, |ui| {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        ui.label(w::text(t!("Compare with"), 13.0, t.text_dim));
        let current = friend.map(|f| io.state.persona(f).name).unwrap_or_else(|| t!("Nobody").to_string());
        let mut pick: Option<Option<SteamId>> = None;
        if let Some(input)=running{
            // The native running visit keeps comparison *within* its actual
            // view. Every option is a real visible response, not a fake key
            // sent into another ComboBox or an unrelated embedded page.
            if io.state.online(){
                let response=w::button(ui,t,None,&current,w::Kind::Secondary,w::Size::Sm);
                if bp::running_achievement_control(ui,&response,AchControl::Compare){
                    bp::running_achievement_compare_open(ui,!input.compare_open);
                }
                if input.compare_open{
                    ui.vertical(|ui|{
                        let response=ui.selectable_label(friend.is_none(),t!("Nobody"));
                        if bp::running_achievement_control(ui,&response,AchControl::Friend(None)){pick=Some(None);}
                        for p in io.state.friend_list(){
                            if p.steam_id==0 || p.steam_id==io.state.steam_id{continue;}
                            let response=ui.selectable_label(friend==Some(p.steam_id),&p.name);
                            if bp::running_achievement_control(ui,&response,AchControl::Friend(Some(p.steam_id))){
                                pick=Some(Some(p.steam_id));
                            }
                        }
                    });
                }
            }else{
                ui.label(w::text(&current,13.0,t.text_dim));
            }
        }else if let Some(input)=launcher {
            // Ordinary launcher comparison opens its own real rows, not
            // an inaccessible popup and not the running-menu authorization.
            if online {
                let response=w::button(ui,t,None,&current,w::Kind::Secondary,w::Size::Sm);
                if bp::launcher_achievement_control(ui,&response,PadControl::Compare){
                    bp::launcher_achievement_compare(ui,!input.compare_open);
                }
                if input.compare_open{
                    ui.vertical(|ui|{
                        let response=ui.selectable_label(friend.is_none(),t!("Nobody"));
                        if bp::launcher_achievement_control(ui,&response,PadControl::Friend(None)){pick=Some(None);}
                        for p in io.state.friend_list(){
                            if p.steam_id==0||p.steam_id==owner{continue;}
                            let response=ui.selectable_label(friend==Some(p.steam_id),&p.name);
                            if bp::launcher_achievement_control(ui,&response,PadControl::Friend(Some(p.steam_id))){
                                pick=Some(Some(p.steam_id));
                            }
                        }
                    });
                }
            }else{
                ui.label(w::text(&current,13.0,t.text_dim));
                if local_compare_clear_available(ordinary, friend, online, true)
                    && local_compare_clear_button(ui, t, true) { pick=Some(None); }
            }
        }else if online{
            egui::ComboBox::from_id_salt(("ach-compare",owner,scope.epoch,app)).selected_text(current).width(200.0).show_ui(ui,|ui|{
                if ui.selectable_label(friend.is_none(),t!("Nobody")).clicked(){pick=Some(None);}
                for p in io.state.friend_list(){
                    if p.steam_id == 0 || p.steam_id == owner { continue; }
                    if ui.selectable_label(friend==Some(p.steam_id),&p.name).clicked(){pick=Some(Some(p.steam_id));}
                }
            });
        }else{
            ui.label(w::text(&current,13.0,t.text_dim));
            if local_compare_clear_available(ordinary, friend, online, true)
                && local_compare_clear_button(ui, t, false) { pick=Some(None); }
        }
        if let Some(f)=pick{
            if launcher.is_some(){bp::launcher_achievement_compare(ui,false);}
            if let Some(next)=comparison_change(friend,f,online) {
                subject_changed = true;
                if running.is_some() || io.overlay{
                    if let Some(last)=hv.stack.last_mut(){
                        *last=View::Achievements{app,friend:next};
                        if running.is_some(){bp::running_achievement_friend_selected(ui,next,false);}
                    }
                }else{io.go(View::Achievements{app,friend:next});}
            } else if f == friend {
                // Selecting the same comparison is an explicit retry only
                // after a transient, current-scope failure, not a new route.
                if online && let Some(steam_id) = f
                    && matches!(&theirs, Some(Err(e)) if client::hub::comparison_achievement_retryable(e))
                {
                    hv.retry(io, Request::Achievements { steam_id, app_id: app, language: lang.clone() });
                }
                if running.is_some() {
                    bp::running_achievement_friend_selected(ui,friend,false);
                }
            }
        }
        ui.add_space(12.0);
        if let Some(input)=running{
            ui.add_enabled_ui(!input.compare_open,|ui|{
                running_segments(ui,t,&mut hv.ach_filter,&[(0,t!("All")),(1,t!("Unlocked")),(2,t!("Locked"))],AchControl::Filter);
            });
        }else if let Some(input)=launcher{
            ui.add_enabled_ui(!input.compare_open,|ui|{
                launcher_segments(ui,t,&mut hv.ach_filter,&[(0,t!("All")),(1,t!("Unlocked")),(2,t!("Locked"))],PadControl::Filter);
            });
        }else{
            w::segmented(ui,t,&mut hv.ach_filter,&[(0,&t!("All")),(1,&t!("Unlocked")),(2,&t!("Locked"))]);
        }
        ui.add_space(6.0);
        // An unavailable option must not register a pointer or controller
        // target. Scope these changing controls away from the content below.
        ui.push_id("achievement-sort-controls", |ui| {
            let sort_options = [(0, t!("Default order")), (1, t!("Recently unlocked")), (2, t!("Rarest first"))];
            let sorts = &sort_options[..achievement_sort_count(presentation.show_rarity)];
            if let Some(input) = running {
                ui.add_enabled_ui(!input.compare_open, |ui| {
                    running_segments(ui, t, &mut hv.ach_sort, sorts, AchControl::Sort);
                });
            } else if let Some(input) = launcher {
                ui.add_enabled_ui(!input.compare_open, |ui| {
                    launcher_segments(ui, t, &mut hv.ach_sort, sorts, PadControl::Sort);
                });
            } else {
                w::segmented(ui, t, &mut hv.ach_sort, sorts);
            }
            if !presentation.show_rarity {
                ui.label(w::text(t!("Rarity sorting is unavailable."), 12.0, t.text_dim));
            }
        });
    });
    });
    if subject_changed {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        return;
    }
    ui.add_space(10.0);

    if let Some((global, query, filter, sort)) = previous_projection {
        if (global, query.as_str(), filter, sort)
            != (hv.ach_page.global, hv.ach_page.query.as_str(), hv.ach_filter, hv.ach_sort)
        {
            // A new projection cannot inherit the old row selection or scroll.
            ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
            scroll_to_filters(ui, detail_anchor);
        }
    }
    let mut list = filtered_achievements(&mine, &matched, hv.ach_filter, hv.ach_sort, presentation.show_rarity);
    if detail_page {
        apply_detail_projection(&mut list, &matched, &hv.ach_page, hv.ach_sort, presentation.show_rarity);
    }
    let locked_section = group_native_mine_default(
        &mut list, detail_page, friend.is_some(), hv.ach_page.global, hv.ach_sort,
    );
    // Use exactly the same row identity for prior/current membership and
    // actual paint. Ambiguous or masked rows remain non-interactive.
    let row_id = |ui:&Ui,a:&Achievement,key:AchievementKey<'_>| {
        let id=ui.make_persistent_id(AchievementRowSalt((
            "achievement-row",detail_scope,key,a.icon_gray.as_str(),a.description.as_str(),
        )));
        if detail_page {id.with(AchievementRowSalt((
            &hv.ach_page.scope,hv.ach_page.global,&hv.ach_page.query,hv.ach_filter,hv.ach_sort,
        )))} else {id}
    };
    // The running overlay has a separate native control allowlist. This is a
    // read-only inline detail, not a new controller action on that surface.
    let allow_details = running.is_none() && detail_scope.is_bound()
        && (!detail_page || !hv.ach_page.editing)
        && launcher.is_none_or(|input|!input.compare_open);
    let counts = if allow_details { achievement_key_counts(&mine) } else { HashMap::new() };
    if allow_details && launcher.is_some_and(|input|input.allowed&&!input.compare_open) && online
        && detail_scope.is_bound() && friend.is_none() && hv.ach_filter==2 && !hv.ach_page.global
        && !hv.ach_page.editing && !io.state.achievement_refresh_failed.contains(&app)
    {
        let unlocked:Vec<_>=mine.iter().filter(|a|a.unlocked&&!a.hidden)
            .filter_map(|a|detail_key(a,None,&counts).map(|key|row_id(ui,a,key))).collect();
        bp::launcher_achievement_locked_refresh(ui,&unlocked,list.is_empty());
    }
    if hv.ach_filter != 0 || (detail_page && !hv.ach_page.query.is_empty()) {
        // The bar above is the whole game's completion, not a falsely perfect
        // filtered subset. Make the displayed subset's denominator explicit.
        ui.label(w::text(t!("Showing {shown} of {total} achievements", shown = list.len(), total = mine.len()), 13.0, t.text_dim));
    }
    if list.is_empty() {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        w::empty(ui, t, icons::TROPHY, t!("Nothing to show with this filter."), "");
        if hv.ach_filter != 0 || (detail_page && !hv.ach_page.query.is_empty()) {
            ui.vertical_centered(|ui| {
                let response=w::button(ui,t,None,t!("All"),w::Kind::Secondary,w::Size::Sm);
                let accepted=if running.is_some(){bp::running_achievement_control(ui,&response,AchControl::Clear)}
                else if launcher.is_some(){bp::launcher_achievement_control(ui,&response,PadControl::Clear)}else{response.clicked()};
                if accepted {
                    hv.ach_filter = 0;
                    if detail_page {
                        hv.ach_page.clear_search();
                        scroll_to_filters(ui, detail_anchor);
                    }
                }
            });
        }
        return;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let held = ui.ctx().data(|d| d.get_temp::<AchievementSelection>(selection_id));
    let selected = held.as_ref().filter(|_| allow_details).and_then(|held| {
        selected_achievement(held, detail_scope, frame, &list, &counts, &matched)
    });
    ui.ctx().data_mut(|d| {
        if let (Some(_), Some(mut held)) = (selected, held) {
            held.frame = frame;
            d.insert_temp(selection_id, held);
        } else {
            d.remove::<AchievementSelection>(selection_id);
        }
    });

    let friend_name = friend.map(|f| state.persona(f).name);
    let mut reading = None;
    let mut row_activated = false;
    for (offset, (idx, a)) in list.into_iter().enumerate() {
        paint_mine_locked_heading(ui, t, locked_section, offset);
        let expanded = selected == Some(idx);
        if w::skip_offscreen_row(ui, presentation.height()) {
            if expanded {
                reading = achievement_detail(ui, t, a, matched[idx], friend_name.as_deref(), presentation);
            }
            ui.add_space(presentation.gap());
            continue;
        }
        let other = matched[idx];
        let key = detail_key(a, other, &counts);
        // The old pressed result cannot follow a new filter/tab/query.
        let button_id = key.map(|key|row_id(ui,a,key));
        if row(ui, t, a, other, friend.is_some(), button_id, expanded, launcher.is_some(), presentation) {
            if let Some((name, icon)) = key {
                row_activated = true;
                ui.ctx().data_mut(|d| {
                    if expanded {
                        d.remove::<AchievementSelection>(selection_id);
                    } else {
                        d.insert_temp(selection_id, AchievementSelection {
                            scope: detail_scope, frame, name: name.to_owned(), icon: icon.to_owned(),
                            icon_gray: a.icon_gray.clone(), description: a.description.clone(),
                            reading: None,
                        });
                    }
                });
                ui.ctx().request_repaint();
            }
        }
        if expanded {
            reading = achievement_detail(ui, t, a, other, friend_name.as_deref(), presentation);
        }
        ui.add_space(presentation.gap());
    }
    if let (Some(origin), Some(reading)) = (detail_anchor, reading)
        && !row_activated && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && ui.is_enabled() && ui.is_visible() && launcher.is_none_or(|input| input.allowed)
    {
        // The detail can move on a passive refresh while its exact row stays
        // selected. Anchor its content, not an index, and don't fight normal
        // wheel/pad scrolling (the shared content origin moves with it).
        let next = ReadingAnchor {
            frame,
            offset_y: reading.top() - origin.top(),
            visible: reading.intersect(ui.clip_rect()).is_positive(),
        };
        let delta = ui.ctx().data_mut(|d| {
            let mut held = d.get_temp::<AchievementSelection>(selection_id)?;
            let delta = ReadingAnchor::scroll_delta(held.reading.replace(next), next);
            d.insert_temp(selection_id, held);
            delta
        });
        if let Some(delta) = delta {
            ui.scroll_with_delta(vec2(0.0, delta));
        }
    }
}

// The ordinary comparison is a local route. A prior subject can always
// be abandoned without data, but an offline picker never chooses another
// subject or treats a cached row as a fresh permission grant.
fn comparison_change(current: Option<SteamId>, picked: Option<SteamId>, online: bool)
    -> Option<Option<SteamId>> {
    (picked != current && (online || picked.is_none())).then_some(picked)
}

fn local_compare_clear_available(ordinary: bool, friend: Option<SteamId>, online: bool, loaded: bool) -> bool {
    ordinary && friend.is_some() && (!online || !loaded)
}

fn local_compare_clear_button(ui: &mut Ui, t: &Theme, launcher: bool) -> bool {
    let response=w::button(ui,t,None,t!("Nobody"),w::Kind::Secondary,w::Size::Sm);
    if launcher {
        bp::launcher_achievement_control(ui,&response,PadControl::Friend(None))
    } else {
        response.clicked() && ui.ctx().current_pass_index()==0 && !ui.ctx().will_discard()
    }
}

fn scroll_to_filters(ui: &mut Ui, anchor: Option<Rect>) {
    if let Some(anchor) = anchor.filter(|_| !ui.ctx().will_discard()) {
        ui.scroll_to_rect(anchor, Some(Align::Min));
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct AchievementPageScope {
    owner: SteamId,
    epoch: u64,
    app: AppId,
    friend: Option<SteamId>,
    online: bool,
    language: String,
    visit: Option<u64>,
}

#[derive(Default)]
pub(super) struct AchievementPage {
    scope: Option<AchievementPageScope>,
    global: bool,
    query: String,
    // Only committed text crosses a native tab change, within this page visit.
    inactive_query: String,
    draft: String,
    editing: bool,
    composing: bool,
    global_read: GlobalAchievementVisit,
}

#[derive(Debug, PartialEq, Eq)]
enum PageBinding {
    Unchanged,
    LinkChanged,
    NewSubject,
}

impl AchievementPageScope {
    fn same_subject(&self, other: &Self) -> bool {
        self.owner == other.owner && self.epoch == other.epoch && self.app == other.app
            && self.language == other.language && self.friend == other.friend && self.visit == other.visit
    }
}

impl AchievementPage {
    fn bind(&mut self, scope: AchievementPageScope) -> PageBinding {
        match self.scope.as_ref() {
            Some(old) if old == &scope => PageBinding::Unchanged,
            Some(old) if old.same_subject(&scope) => {
                // A cached view is still the same projection. Keep the
                // committed search and selected tab, but never carry an IME
                // draft, active read ticket, or old interactive ID across it.
                self.cancel_search();
                self.global_read.close();
                self.scope = Some(scope);
                PageBinding::LinkChanged
            }
            _ => {
                *self = Self { scope: Some(scope), ..Default::default() };
                PageBinding::NewSubject
            }
        }
    }

    fn select_native_tab(&mut self, global: bool) {
        if self.global == global { return; }
        std::mem::swap(&mut self.query, &mut self.inactive_query);
        self.global = global;
        self.cancel_search();
        self.global_read.close();
    }

    fn submit_search(&mut self) {
        self.query = self.draft.trim().chars().take(256).collect();
        self.draft.clone_from(&self.query);
        self.editing = false;
        self.composing = false;
    }

    fn cancel_search(&mut self) {
        self.draft.clone_from(&self.query);
        self.editing = false;
        self.composing = false;
    }

    fn clear_search(&mut self) {
        self.query.clear();
        self.draft.clear();
        self.editing = false;
        self.composing = false;
    }
}

#[derive(Default)]
struct GlobalAchievementVisit {
    id: u64,
    frame: Option<u64>,
    error_frame: Option<u64>,
    ticket: Option<GlobalAchievementsTicket>,
}

impl GlobalAchievementVisit {
    fn observe(&mut self, frame: u64) -> u64 {
        // Evaluate this path only for the actually drawn Global tab.
        // A gap (a covered or closed view) cannot adopt an old reply.
        if self.frame.is_some_and(|last| frame != last && frame != last.saturating_add(1)) {
            self.close();
        }
        if self.id == 0 {
            self.id = super::READER_ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.frame = Some(frame);
        self.id
    }

    fn retire_attempt(&mut self) {
        if let Some(ticket) = self.ticket.take() {
            ticket.retire();
        }
    }

    fn close(&mut self) {
        self.retire_attempt();
        self.id = 0;
        self.frame = None;
        self.error_frame = None;
    }
}

impl Drop for GlobalAchievementVisit {
    fn drop(&mut self) {
        self.retire_attempt();
    }
}

fn draw_achievement_tabs(
    ui: &mut Ui, page: &mut AchievementPage, launcher: Option<bp::LauncherAchievementInput>,
    selection: egui::Id, native_global: bool,
) {
    ui.vertical_centered(|ui| {
        ui.horizontal_wrapped(|ui| {
            for (global, token, fallback) in [
                (false, "#Achievements_Tab_MyAchievements", "My Achievements"),
                (true, "#Achievements_Tab_GlobalAchievements", "Global Achievements"),
            ] {
                let label = i18n::steam_loc_or(token, fallback);
                let response = ui.selectable_label(page.global == global, label);
                let hit = if launcher.is_some() {
                    bp::launcher_achievement_control(ui, &response, PadControl::Tab(global))
                } else {
                    response.clicked() && ui.ctx().current_pass_index() == 0
                };
                if hit && !page.editing && !ui.ctx().will_discard() && page.global != global {
                    if native_global {
                        page.select_native_tab(global);
                        if launcher.is_some() {
                            bp::launcher_achievement_tab_changed(ui, global);
                        }
                    } else {
                        page.global = global;
                    }
                    ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection); });
                }
            }
        });
    });
}

fn show_global_achievements(
    ui: &mut Ui, t: &Theme, io: &mut Io, page: &mut AchievementPage, view: AchievementScope,
    language: &str, launcher: Option<bp::LauncherAchievementInput>, anchor: Option<Rect>,
) {
    ui.add_space(8.0);
    if !view.online {
        page.global_read.close();
        global_search_unavailable(ui, page, launcher);
        return w::empty(ui, t, icons::TROPHY, t!("You're offline"), t!("Achievement list has not been synced."));
    }
    let Some((owner, login)) = super::native_reader_owner(io.state)
        .filter(|(owner, _)| Some(*owner) == view.owner
            && view.app != 0 && view.epoch != 0 && io.native_app.is_none_or(|app| app == view.app))
    else {
        page.global_read.close();
        global_search_unavailable(ui, page, launcher);
        return w::empty(ui, t, icons::TROPHY, t!("Achievements"), t!("Unavailable"));
    };
    let visit = page.global_read.observe(ui.ctx().cumulative_frame_nr());
    let scope = GlobalAchievementsScope {
        owner, epoch: view.epoch, login, app: view.app, language: language.to_owned(), visit,
    };
    let may_act = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
        && ui.is_enabled() && ui.is_visible() && launcher.is_none_or(|input| input.allowed);
    let (outcome, remaining)=global_attempt(io, page, scope, may_act);
    draw_global_outcome(ui, t, page, launcher, anchor, may_act, outcome, remaining);
}

fn global_attempt(
    io: &mut Io, page: &mut AchievementPage, scope: GlobalAchievementsScope, may_act: bool,
) -> (Option<client::hub::GlobalAchievementsResult>, Option<std::time::Duration>) {
    if page.global_read.ticket.as_ref().is_some_and(|ticket| !ticket.current(&scope)) {
        page.global_read.retire_attempt();
    }

    if may_act && page.global_read.ticket.is_none()
        && let Some(ticket) = io.state.hub.begin_global_achievements(scope.clone())
    {
        page.global_read.ticket = Some(ticket.clone());
        io.send(Command::Hub(Request::GlobalAchievements(ticket)));
    }
    let outcome = page.global_read.ticket.as_ref().and_then(|ticket| ticket.read(&scope));
    let remaining = page.global_read.ticket.as_ref().and_then(|ticket| ticket.remaining());
    (outcome, remaining)
}

// Share exactly the same error/loading/results painter with offline synthetic
// frames; only the host can mint, dispatch or publish a real scoped read.
fn draw_global_outcome(
    ui: &mut Ui, t: &Theme, page: &mut AchievementPage, launcher: Option<bp::LauncherAchievementInput>,
    anchor: Option<Rect>, may_act: bool, outcome: Option<client::hub::GlobalAchievementsResult>,
    remaining: Option<std::time::Duration>,
) {
    let rows = match (outcome, remaining) {
        (Some(Ok(rows)), _) => { page.global_read.error_frame = None; rows },
        (None, Some(time)) => {
            page.global_read.error_frame = None;
            ui.ctx().request_repaint_after(time);
            global_search_unavailable(ui, page, launcher);
            return w::loading(ui, t, &t!("Loading achievements…"));
        }
        (None, None) | (Some(Err(_)), _) => {
            global_search_unavailable(ui, page, launcher);
            let message = t!("Couldn't load achievements: {error}", error = t!("Unavailable"));
            w::empty(ui, t, icons::TROPHY, t!("Achievements"), &message);
            if may_act && page.global_read.ticket.is_some() {
                let frame = ui.ctx().cumulative_frame_nr();
                let was_visible = page.global_read.error_frame.replace(frame)
                    .is_some_and(|last| last.checked_add(1) == Some(frame));
                ui.vertical_centered(|ui| {
                    let response = w::button(ui, t, Some(icons::REFRESH), t!("Try again"), w::Kind::Secondary, w::Size::Sm);
                    let accepted = if launcher.is_some() {
                        bp::launcher_achievement_control(ui, &response, PadControl::RetryError)
                    } else {
                        response.clicked()
                    };
                    if accepted && was_visible {
                        // No press left over from My or an earlier attempt.
                        page.global_read.error_frame = None;
                        page.global_read.retire_attempt();
                        ui.ctx().request_repaint();
                    }
                });
            }
            return;
        }
    };

    if rows.is_empty() {
        global_search_unavailable(ui, page, launcher);
        // No visible rows. Never mark the whole game empty based on the
        // number of rows removed by a privacy rule.
        return w::empty(ui, t, icons::TROPHY, t!("No achievements"), "");
    }
    let old_query = page.query.clone();
    if launcher.is_some() && let Some(text) = bp::launcher_achievement_take_search(ui) {
        page.draft = text;
        page.submit_search();
    }
    ui.add_enabled_ui(launcher.is_none_or(|input| input.allowed),
        |ui| detail_search(ui, t, page, launcher));
    if old_query != page.query {
        scroll_to_filters(ui, anchor);
    }
    let filtered = global_achievement_rows(&rows, &page.query);
    if filtered.is_empty() {
        w::empty(ui, t, icons::TROPHY, t!("Nothing to show with this filter."), "");
        let response = w::button(ui, t, None, t!("All"), w::Kind::Secondary, w::Size::Sm);
        if may_act && (if launcher.is_some() {
            bp::launcher_achievement_control(ui, &response, PadControl::Clear)
        } else {
            response.clicked()
        }) {
            page.clear_search();
            scroll_to_filters(ui, anchor);
        }
    }
    for row in filtered {
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(icon) = &row.icon {
                    let side = (ui.available_width() * 0.16).clamp(1.0, 52.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
                    w::image_or_skeleton(ui, t, rect, icon, CornerRadius::same(4));
                }
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(w::text_semibold(&row.name, 16.0, t.text)).wrap());
                    if !row.description.is_empty() {
                        ui.add(egui::Label::new(w::text(&row.description, 12.0, t.text_dim)).wrap());
                    }
                    let percent = row.percent;
                    let label = percent.map_or_else(|| t!("Global unlock rate unavailable").to_owned(), rarity_label);
                    ui.add(egui::Label::new(w::text(label, 11.5, t.text_dim)).wrap());
                    if let Some(percent) = percent {
                        achievement_progress(ui, t, percent / 100.0);
                    }
                });
            });
        });
        ui.add_space(5.0);
    }
}

fn global_search_unavailable(ui: &Ui, page: &mut AchievementPage, launcher: Option<bp::LauncherAchievementInput>) {
    page.cancel_search();
    if launcher.is_some() {
        // A submission made against a vanished field cannot be replayed by Retry.
        let _=bp::launcher_achievement_take_search(ui);
        bp::launcher_achievement_editing(ui, false);
    }
}

fn global_achievement_rows<'a>(rows: &'a [GlobalAchievement], query: &str) -> Vec<&'a GlobalAchievement> {
    let query = query.to_lowercase();
    let mut rows: Vec<_> = rows.iter().filter(|row| query.is_empty()
        || row.name.to_lowercase().contains(&query) || row.description.to_lowercase().contains(&query))
        .collect();
    // Public rows have no private name to mask. Equal names keep wire order.
    rows.sort_by(|a, b| commonness_order(a.percent, b.percent).then_with(|| a.name.cmp(&b.name)));
    rows
}

fn detail_search(ui: &mut Ui, t: &Theme, page: &mut AchievementPage, launcher:Option<bp::LauncherAchievementInput>) {
    let mut escape = false;
    let mut enter = false;
    let mut ime_frame = page.composing;
    if page.editing && ui.is_enabled() {
        // Give IME candidate commit/cancel its own frame; Enter must not
        // submit a draft while the native TextEdit is still composing.
        ui.input(|i| {
            for event in &i.events {
                if let egui::Event::Ime(event) = event {
                    ime_frame = true;
                    match event {
                        egui::ImeEvent::Preedit { text, .. } => page.composing = !text.is_empty(),
                        egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled => page.composing = false,
                        _ => {}
                    }
                }
            }
        });
    }
    if page.editing && ui.is_enabled() && !ime_frame {
        escape = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if !escape {
            enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        }
    }
    let mut response = None;
    let mut submit = false;
    let mut cancel = launcher.is_some_and(|input|input.cancel_search);
    ui.horizontal_wrapped(|ui| {
        let field_scope = egui::Id::new(AchievementRowSalt(("achievement-detail-search", &page.scope, page.global)));
        ui.push_id(field_scope, |ui| {
            let width = ui.available_width().min(300.0).max(1.0);
            let field = if width >= 72.0 {
                w::search(ui, t, &mut page.draft, t!("Search"), width)
            } else {
                ui.add(egui::TextEdit::singleline(&mut page.draft).hint_text(t!("Search")).desired_width(width))
            };
            let osk_requested=launcher.is_some() && bp::launcher_achievement_control(ui,&field,PadControl::Search)
                && bp::launcher_achievement_request_search(ui,&page.draft);
            if osk_requested {
                // Root owns a separate copy; cancellation leaves the committed
                // query untouched. No old inline editor competes for input.
                page.cancel_search();
                field.surrender_focus();
            } else if field.has_focus() || field.gained_focus() { page.editing = true; }
            response = Some(field);
        });
        if page.editing || page.draft != page.query {
            let action = w::button(ui,t,Some(icons::SEARCH),t!("Search"),w::Kind::Secondary,w::Size::Sm);
            submit = (if launcher.is_some(){bp::launcher_achievement_control(ui,&action,PadControl::Submit)}
                else{action.clicked()}) && !ime_frame && !page.composing;
            let action=w::button(ui,t,None,t!("Cancel"),w::Kind::Secondary,w::Size::Sm);
            cancel |= if launcher.is_some(){bp::launcher_achievement_control(ui,&action,PadControl::Cancel)}
                else{action.clicked()};
        }
    });
    if ui.ctx().will_discard() { return; }
    if escape || cancel {
        page.cancel_search();
        if let Some(r) = response { r.surrender_focus(); }
    } else if enter || submit {
        page.submit_search();
        if let Some(r) = response { r.surrender_focus(); }
    }
    if launcher.is_some(){bp::launcher_achievement_editing(ui,page.editing);}
}

fn header_progress(view: &AchievementView<'_>) -> Option<(usize, usize)> {
    match view {
        AchievementView::Loaded(rows) => Some((rows.iter().filter(|a| a.unlocked).count(), rows.len())),
        AchievementView::Empty => Some((0, 0)),
        AchievementView::Loading { progress } | AchievementView::Error { progress, .. } => *progress,
        AchievementView::OfflineSummary { done, total } => Some((*done, *total)),
        _ => None,
    }
}

fn own_playtimes(state: &client::State, scope: AchievementScope) -> Option<(u64, u64)> {
    let owner = scope.owner?;
    if scope.epoch == 0 || !scope.same_view(AchievementScope::read(state, scope.app)) {
        return None;
    }
    let mut matching = state.player_games.get(&owner)?.as_ref().ok()?.iter()
        .filter(|game| game.app_id == scope.app);
    let game = matching.next()?;
    if matching.next().is_some() { return None; }
    Some((game.playtime_minutes, game.playtime_2weeks))
}

fn detail_header(ui: &mut Ui, t: &Theme, app: AppId, name: &str,
    progress: Option<(usize, usize)>, playtime: Option<(u64,u64)>)
{
    // Portrait library art, not a friend's avatar or the wide web header.
    // At small widths stack the actual cover and measured stats instead of
    // forcing the progress/long localized labels past the body clip.
    let header = |ui: &mut Ui| {
        ui.add(egui::Label::new(w::text_bold(name, 24.0, t.text)).wrap());
        ui.add_space(10.0);
        w::card(t).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if let Some((done, all)) = progress {
                let (done, all, pct, ratio) = completion_stats(done, all);
                ui.add(egui::Label::new(w::text_semibold(
                    t!("{done} of {all} ({pct}%)", done=done, all=all,pct=pct), 14.0,t.text)).wrap());
                achievement_progress(ui, t, ratio);
            } else {
                ui.label(w::text(t!("Achievements"), 14.0, t.text_dim));
                ui.label(w::text(t!("Unavailable"), 13.0, t.text_faint));
            }
            ui.add_space(7.0);
            ui.horizontal_wrapped(|ui| {
                for (label, minutes) in [
                    (i18n::steam_loc_or("#Achievements_HeaderStats_Playtime_Label", "Hours Played"),
                        playtime.map(|p| p.0)),
                    (i18n::steam_loc_or("#Achievements_HeaderStats_PlaytimeRecent_Label", "Past 2 weeks"),
                        playtime.map(|p| p.1)),
                ] {
                    ui.vertical(|ui| {
                        ui.add(egui::Label::new(w::text(label, 12.0, t.text_dim)).wrap());
                        ui.label(w::text_semibold(minutes.map(ui::playtime).unwrap_or_else(|| "—".into()), 16.0, t.text));
                    });
                }
            });
        });
    };
    let cover = |ui: &mut Ui| {
        let width=ui.available_width().min(144.0).max(1.0);
        let (r, _) = ui.allocate_exact_size(vec2(width,width*1.5),Sense::hover());
        w::image_or_title(ui,t,r,&art::capsule(app),name,CornerRadius::same(4));
    };
    if ui.available_width() >= 520.0 {
        ui.horizontal(|ui| {
            cover(ui);
            ui.add_space(14.0);
            ui.vertical(header);
        });
    } else {
        cover(ui);
        header(ui);
    }
}

fn apply_detail_projection(rows: &mut Vec<(usize, &Achievement)>, matched: &[Option<&Achievement>],
    page: &AchievementPage, sort: u8, show_rarity: bool)
{
    let query = page.query.to_lowercase();
    if !query.is_empty() {
        rows.retain(|(idx, row)| {
            let other = matched.get(*idx).copied().flatten();
            // Match only what the current viewer can read. A masked name,
            // description or rarity cannot be discovered by probing search.
            let (name, desc, _) = display_achievement_copy(row, other, false);
            name.to_lowercase().contains(&query) || desc.to_lowercase().contains(&query)
        });
    }
    if page.global && sort == 0 && show_rarity {
        rows.sort_by(|(ai,a),(bi,b)| {
            let left = visible_rarity(a, matched.get(*ai).copied().flatten(), show_rarity);
            let right = visible_rarity(b, matched.get(*bi).copied().flatten(), show_rarity);
            commonness_order(left, right)
                .then_with(|| personal_rarity_tie(left, right, (*ai, a), (*bi, b)))
        });
    }
}

fn launcher_segments(ui:&mut Ui,t:&Theme,value:&mut u8,options:&[(u8,&str)],key:impl Fn(u8)->PadControl){
    ui.horizontal_wrapped(|ui|{
        for (opt,label) in options{
            let response=w::button(ui,t,None,label,if *value==*opt{w::Kind::Primary}else{w::Kind::Secondary},w::Size::Sm);
            if bp::launcher_achievement_control(ui,&response,key(*opt)){*value=*opt;}
        }
    });
}

/// Scoped segmented controls preserve the real filter/sort state and expose
/// each visible response. The ordinary desktop segmented control is unchanged.
fn running_segments(ui:&mut Ui,t:&Theme,value:&mut u8,options:&[(u8,&str)],key:impl Fn(u8)->AchControl){
    ui.horizontal(|ui|{
        ui.spacing_mut().item_spacing.x=4.0;
        for &(opt,label) in options{
            let response=w::button(ui,t,None,label,if *value==opt{w::Kind::Primary}else{w::Kind::Secondary},w::Size::Sm);
            if bp::running_achievement_control(ui,&response,key(opt)){*value=opt;}
        }
    });
}

/// The model lacks a stable API achievement ID. Only compare an exact
/// (image, name) pair that uniquely identifies one row on each side.
fn match_friend_achievements<'a>(mine: &[Achievement], theirs: &'a [Achievement]) -> Vec<Option<&'a Achievement>> {
    fn key(a: &Achievement) -> (&str, &str) {
        (&a.icon, &a.name)
    }
    let mut counts = HashMap::new();
    for a in mine {
        *counts.entry(key(a)).or_insert(0usize) += 1;
    }
    let mut candidates = HashMap::new();
    for a in theirs {
        candidates.entry(key(a)).and_modify(|v| *v = None).or_insert(Some(a));
    }
    mine.iter().map(|a| {
        if (a.icon.is_empty() && a.name.is_empty()) || counts.get(&key(a)) != Some(&1) {
            return None;
        }
        candidates.get(&key(a)).copied().flatten()
    }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AchievementScope {
    owner: Option<SteamId>,
    epoch: u64,
    app: AppId,
    online: bool,
}

impl AchievementScope {
    fn read(state: &client::State, app: AppId) -> Self {
        Self {
            owner: crate::offline_ui::session_owner(state).filter(|_| app != 0),
            epoch: state.launch_epoch,
            app,
            online: state.online(),
        }
    }

    fn same_view(self, other: Self) -> bool {
        self.identity() == other.identity() && self.app == other.app
    }

    fn identity(self) -> (Option<SteamId>, u64) { (self.owner, self.epoch) }

    fn request_key(self, owner: SteamId, language: &str, friend: Option<SteamId>) -> String {
        format!("ach/{owner}/{}/{}/{language}/{}", self.epoch, self.app, friend.unwrap_or(0))
    }
}

fn friend_achievement_read<'a>(
    state: &'a client::State, scope: AchievementScope, friend: SteamId, language: &str,
) -> Option<Result<&'a [Achievement], &'a str>> {
    let owner = scope.owner?;
    if friend == 0 || friend == owner || scope != AchievementScope::read(state, scope.app) {
        return None;
    }
    state.hub.achievements.get(&(friend, scope.app))?.read(language, scope.online)
}

type AchievementKey<'a> = (&'a str, &'a str);

// Keep the exact row identity in its hash without displaying account or hidden
// achievement data if egui formats the salt for diagnostics.
#[derive(Hash)]
struct AchievementRowSalt<T>(T);

impl<T> std::fmt::Debug for AchievementRowSalt<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AchievementRowSalt([redacted])")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DetailScope {
    owner: SteamId,
    epoch: u64,
    app: AppId,
    friend: Option<SteamId>,
}

impl DetailScope {
    fn is_bound(self) -> bool {
        self.owner != 0 && self.epoch != 0 && self.app != 0
    }
}

#[derive(Clone, Copy)]
struct ReadingAnchor {
    frame: u64,
    offset_y: f32,
    visible: bool,
}

impl ReadingAnchor {
    fn scroll_delta(previous: Option<Self>, current: Self) -> Option<f32> {
        let previous = previous.filter(|anchor| {
            anchor.visible && anchor.frame.checked_add(1) == Some(current.frame)
        })?;
        let delta = previous.offset_y - current.offset_y;
        (delta.is_finite() && delta.abs() >= 0.5).then_some(delta)
    }
}

#[derive(Clone)]
struct AchievementSelection {
    scope: DetailScope,
    frame: u64,
    name: String,
    icon: String,
    icon_gray: String,
    description: String,
    reading: Option<ReadingAnchor>,
}

fn achievement_key(row: &Achievement) -> AchievementKey<'_> {
    (&row.name, &row.icon)
}

fn achievement_key_counts(rows: &[Achievement]) -> HashMap<AchievementKey<'_>, usize> {
    let mut counts = HashMap::new();
    for row in rows {
        *counts.entry(achievement_key(row)).or_default() += 1;
    }
    counts
}

fn detail_key<'a>(
    row: &'a Achievement,
    friend: Option<&Achievement>,
    counts: &HashMap<AchievementKey<'a>, usize>,
) -> Option<AchievementKey<'a>> {
    let key = achievement_key(row);
    // The wire/model has no stable achievement ID here. Never guess from a
    // row offset, icon alone, or an ambiguous visible-name/icon pair.
    (!key.0.is_empty() && !key.1.is_empty() && counts.get(&key) == Some(&1)
        && !is_hidden_for_viewer(row, friend)).then_some(key)
}

fn selected_achievement<'a>(
    held: &AchievementSelection,
    scope: DetailScope,
    frame: u64,
    list: &[(usize, &'a Achievement)],
    counts: &HashMap<AchievementKey<'a>, usize>,
    matched: &[Option<&Achievement>],
) -> Option<usize> {
    if !scope.is_bound() || scope != held.scope || frame < held.frame || frame - held.frame > 1 {
        return None;
    }
    list.iter().find_map(|&(idx, row)| {
        (detail_key(row, matched.get(idx).copied().flatten(), counts)
            == Some((held.name.as_str(), held.icon.as_str()))
            && row.icon_gray == held.icon_gray && row.description == held.description).then_some(idx)
    })
}

#[derive(Debug)]
enum AchievementView<'a> {
    Unavailable,
    Loading { progress: Option<(usize, usize)> },
    OfflineEmpty,
    OfflineSummary { done: usize, total: usize },
    Empty,
    Error { error: &'a str, progress: Option<(usize, usize)> },
    Loaded(&'a [Achievement]),
}

fn summary_progress(state: &client::State, app: AppId) -> Option<(usize, usize)> {
    resolved_achievement_progress(None, state.achievements.get(&app).copied())
}

fn resolve_achievement_view(state: &client::State, app: AppId) -> AchievementView<'_> {
    if AchievementScope::read(state, app).owner.is_none() {
        return AchievementView::Unavailable;
    }
    let progress = summary_progress(state, app);
    match state.achievement_list.get(&app) {
        // Only a successful full schema response proves that there are no
        // achievements. A summary's 0/0 can be default/omitted data.
        Some(Ok(list)) if list.is_empty() => AchievementView::Empty,
        Some(Ok(list)) => AchievementView::Loaded(list),
        Some(Err(err)) if state.online() => AchievementView::Error { error: err.as_str(), progress },
        None | Some(Err(_)) if !state.online() => match progress {
            Some((done, total)) => AchievementView::OfflineSummary { done, total },
            None => AchievementView::OfflineEmpty,
        },
        None => AchievementView::Loading { progress },
        // The online/offline guards above together cover every error.
        Some(Err(err)) => AchievementView::Error { error: err.as_str(), progress },
    }
}

fn caption_cached(ui: &mut Ui, t: &Theme) {
    ui.label(w::text(t!("Previously loaded achievement results."), 12.5, t.text_dim));
}

fn summary_only(ui: &mut Ui, t: &Theme, state: &client::State, done: usize, total: usize) {
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        summary(ui, t, &art::avatar(state.me().and_then(|m| m.avatar_hash.as_deref())), t!("You"), done, total);
        ui.add_space(6.0);
        ui.label(w::text(t!("Achievement list has not been synced."), 12.5, t.text_dim));
    });
}

fn filtered_achievements<'a>(
    mine: &'a [Achievement], matched: &[Option<&Achievement>], filter: u8, sort: u8,
    show_rarity: bool,
) -> Vec<(usize, &'a Achievement)> {
    let mut rows: Vec<_> = mine.iter().enumerate().filter(|(_, a)| match filter {
        1 => a.unlocked,
        2 => !a.unlocked,
        _ => true,
    }).collect();
    match available_achievement_sort(sort, show_rarity) {
        1 => rows.sort_by(|(_, a), (_, b)| {
            b.unlocked.cmp(&a.unlocked).then(unlock_date(b).cmp(&unlock_date(a)))
        }),
        2 => rows.sort_by(|(ai, a), (bi, b)| {
            let left = visible_rarity(a, matched.get(*ai).copied().flatten(), show_rarity);
            let right = visible_rarity(b, matched.get(*bi).copied().flatten(), show_rarity);
            rarity_order(left, right)
                .then_with(|| personal_rarity_tie(left, right, (*ai, a), (*bi, b)))
        }),
        _ => {}
    }
    rows
}

/// Group only the native personal Default order, after filtering and search.
/// Keep each row's source index for comparison lookups and reading anchors.
fn group_native_mine_default(
    rows: &mut [(usize, &Achievement)],
    native_detail: bool,
    comparing: bool,
    global: bool,
    sort: u8,
) -> Option<usize> {
    if !native_detail || comparing || global || sort != 0 {
        return None;
    }
    rows.sort_by_key(|(_, row)| !row.unlocked);
    rows.iter().position(|(_, row)| !row.unlocked)
}

fn paint_mine_locked_heading(ui: &mut Ui, t: &Theme, start: Option<usize>, offset: usize) {
    if start == Some(offset) {
        // This is only a heading, not a row target or a controller action.
        ui.add(egui::Label::new(w::text_bold(t!("Locked"), 15.0, t.text_dim)).sense(Sense::hover()));
        ui.add_space(4.0);
    }
}

fn achievement_sort_count(show_rarity: bool) -> usize {
    if show_rarity { 3 } else { 2 }
}

fn available_achievement_sort(sort: u8, show_rarity: bool) -> u8 {
    if usize::from(sort) < achievement_sort_count(show_rarity) { sort } else { 0 }
}

fn rarity_is_current(online: bool, refresh_failed: bool) -> bool {
    SyncFreshness::from_read_state(online, refresh_failed).allows_rarity()
}

fn visible_rarity(row: &Achievement, friend: Option<&Achievement>, show_rarity: bool) -> Option<f32> {
    if !show_rarity || is_hidden_for_viewer(row, friend) { None } else { model_global_percent(row.global_percent) }
}

/// The wire supplies seconds and uses 0 when there is no timestamp.
fn unlock_date(row: &Achievement) -> Option<u64> {
    (row.unlocked && row.unlock_time != 0).then_some(row.unlock_time)
}

fn status_label(row: &Achievement) -> String {
    match unlock_date(row) {
        Some(ts) => t!("Unlocked {date}", date = ui::date(ts)),
        None if row.unlocked => t!("Unlocked").to_string(),
        None => t!("Locked").to_string(),
    }
}

fn rarity_order(left: Option<f32>, right: Option<f32>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left, right) {
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn commonness_order(left: Option<f32>, right: Option<f32>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.total_cmp(&left),
        _ => rarity_order(left, right), // Unknown remains last in either direction.
    }
}

fn personal_rarity_tie(
    left: Option<f32>, right: Option<f32>, (ai, a): (usize, &Achievement), (bi, b): (usize, &Achievement),
) -> std::cmp::Ordering {
    if left.is_some() && right.is_some() {
        a.name.cmp(&b.name).then_with(|| ai.cmp(&bi))
    } else {
        // Do not let a hidden achievement's name act as an ordering signal.
        ai.cmp(&bi)
    }
}

fn rarity_label(percent: f32) -> String {
    // Same decimal contract as the separately signed shared formatter. The
    // current base may still contain its earlier implementation.
    let number = achievement_rarity_number(percent);
    let pct = if percent < 100.0 && number == "100.0" {
        ">99.9".to_owned()
    } else {
        number
    };
    t!("{pct}% of players", pct = pct)
}

/// A finite partial rate/count must leave at least one logical point of
/// unfilled track (half for sub-two-point tracks). Full and zero are exact;
/// the displayed numeric value and ordering remain the actual source values.
fn achievement_paint_ratio(width: f32, ratio: f32) -> f32 {
    if !width.is_finite() || width <= 0.0 || !ratio.is_finite() || ratio <= 0.0 {
        0.0
    } else if ratio >= 1.0 {
        1.0
    } else {
        ratio.min((width - 1.0_f32.min(width * 0.5)) / width)
    }
}

fn achievement_progress(ui: &mut Ui, t: &Theme, ratio: f32) {
    let width = ui.available_width();
    w::progress(ui, t, achievement_paint_ratio(width, ratio), width);
}

fn is_hidden_for_viewer(mine: &Achievement, other: Option<&Achievement>) -> bool {
    !mine.unlocked && (mine.hidden || other.is_some_and(|o| o.hidden))
}

fn display_achievement_copy(mine: &Achievement, other: Option<&Achievement>, revealed: bool) -> (String, String, bool) {
    let masked = is_hidden_for_viewer(mine, other) && !revealed;
    if masked {
        (t!("Hidden achievement").to_string(), t!("Details are revealed once unlocked.").to_string(), true)
    } else {
        (clean_single_line(&mine.name), clean_single_line(&mine.description), false)
    }
}

fn clean_single_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy)]
struct RowPresentation {
    detail_page: bool,
    show_rarity: bool,
}

impl RowPresentation {
    fn height(self) -> f32 { if self.detail_page { 80.0 } else { 72.0 } }
    fn gap(self) -> f32 { if self.detail_page { 8.0 } else { 4.0 } }
}

#[derive(Debug, PartialEq)]
struct RowLayout {
    text_w: f32,
    bar_w: f32,
    col_w: f32,
    divider_offset: f32,
}

fn row_layout(width: f32, compare: bool, detail_page: bool) -> RowLayout {
    let width = width.max(0.0);
    let leading = if detail_page { 88.0 } else { 80.0 };
    let cols = if compare { 2.0 } else { 1.0 };
    let gap = if compare { 20.0 } else { 12.0 };
    let remaining = (width - leading - 60.0 - gap).max(0.0);
    let col_w = ((width - leading) * if compare { 0.25 } else { 0.34 }).clamp(108.0, 160.0).min(remaining / cols);
    let text_w = (width - leading - (col_w * cols + gap)).max(0.0);
    let pct_reserve = 96.0;
    let bar_w = if text_w >= pct_reserve + 32.0 {
        (text_w - pct_reserve - 8.0).min(200.0)
    } else {
        0.0
    };
    let divider_offset = col_w + 10.0;
    RowLayout { text_w, bar_w, col_w, divider_offset }
}

fn truncated_galley(ui: &Ui, text: String, font: egui::FontId, color: egui::Color32, max_width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(1.0));
    ui.painter().layout_job(job)
}

fn two_line_galley(
    ui: &Ui, text: String, font: egui::FontId, color: egui::Color32, max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text, font, color, max_width.max(1.0));
    job.wrap.max_rows = 2;
    ui.painter().layout_job(job)
}

fn rarity_bar_width(max_bar: f32, text_w: f32, label_w: f32) -> f32 {
    let fit = max_bar.min(text_w - label_w - 8.0);
    if fit >= 32.0 { fit } else { 0.0 }
}

fn summary(ui: &mut Ui, t: &Theme, avatar: &str, who: &str, done: usize, all: usize) {
    let (done, all, pct, ratio) = completion_stats(done, all);
    ui.horizontal(|ui| {
        w::avatar(ui, t, avatar, 34.0, None);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.horizontal(|ui| {
                let name_w = (ui.available_width() - 130.0).max(80.0);
                ui.allocate_ui_with_layout(vec2(name_w, 0.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(w::text_semibold(who, 13.5, t.text)).truncate());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(w::text(t!("{done} of {all} ({pct}%)", done = done, all = all, pct = pct), 12.5, t.text_dim));
                });
            });
            achievement_progress(ui, t, ratio);
        });
    });
}

fn achievement_detail(
    ui: &mut Ui, t: &Theme, row: &Achievement, friend: Option<&Achievement>,
    friend_name: Option<&str>, presentation: RowPresentation,
) -> Option<Rect> {
    let (name, description, masked) = display_achievement_copy(row, friend, false);
    if masked {
        return None;
    }
    let detail = w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(w::text_semibold(name, 15.0, t.text)).wrap());
        if !description.is_empty() {
            ui.add(egui::Label::new(w::text(description, 13.0, t.text_dim)).wrap());
        }
        let mine = status_label(row);
        let status = if friend_name.is_some() { format!("{}: {mine}", t!("You")) } else { mine };
        ui.add(egui::Label::new(w::text(status, 12.0, t.text_dim)).wrap());
        if let Some((friend, name)) = friend.zip(friend_name) {
            let label = format!("{}: {}", clean_single_line(name), status_label(friend));
            ui.add(egui::Label::new(w::text(label, 12.0, t.text_dim)).wrap());
        }
        let rarity = visible_rarity(row, friend, presentation.show_rarity);
        if rarity.is_some() || presentation.detail_page {
            let label = rarity.map_or_else(|| t!("Global unlock rate unavailable").to_owned(), rarity_label);
            ui.add(egui::Label::new(w::text(label, 11.5, t.text_faint)).wrap());
        }
    });
    Some(detail.response.rect)
}

fn row(
    ui: &mut Ui, t: &Theme, a: &Achievement, other: Option<&Achievement>,
    compare: bool, button_id: Option<egui::Id>, expanded: bool, launcher: bool,
    presentation: RowPresentation,
) -> bool {
    let width = ui.available_width().max(0.0);
    let layout = row_layout(width, compare, presentation.detail_page);
    let (auto_id, r) = ui.allocate_space(vec2(width, presentation.height()));
    let (id, sense) = button_id.map_or((auto_id, Sense::hover()), |id| (id, Sense::click()));
    let resp = ui.interact(r, id, sense);
    let launcher_response=button_id.filter(|_|launcher).map(|id|(id,resp.clone()));
    let clicked=launcher_response.is_none()&&button_id.is_some()&&resp.clicked()&&!ui.ctx().will_discard();
    let focused = resp.has_focus();
    let bg = if expanded || resp.hovered() { t.surface_hover } else { t.surface };
    ui.painter().rect_filled(r, t.corner_small(), bg);
    if focused || expanded {
        ui.painter().rect_stroke(r, t.corner_small(), egui::Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    }
    let resp = if button_id.is_some() { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let tile = presentation.height() - 16.0;
    let icon_rect = Rect::from_min_size(r.min + vec2(8.0, 8.0), vec2(tile, tile));
    let (name, desc, secret) = display_achievement_copy(a, other, false);
    if secret {
        ui.painter().text(icon_rect.center(), Align2::CENTER_CENTER, icons::LOCK_SIMPLE, w::font(22.0), t.text_faint);
    } else {
        let icon = if a.unlocked || a.icon_gray.is_empty() { &a.icon } else { &a.icon_gray };
        w::image_or_skeleton(ui, t, icon_rect, icon, CornerRadius::same(4));
    }
    if !secret && (!name.is_empty() || !desc.is_empty()) {
        let tip = if desc.is_empty() { name.clone() } else { format!("{name}\n{desc}") };
        resp.on_hover_text(tip);
    }
    let x = icon_rect.right() + 12.0;
    let text_rect = Rect::from_min_size(egui::pos2(x, r.top()), vec2(layout.text_w, r.height()));
    let clip = ui.painter().with_clip_rect(text_rect.intersect(r));
    let title_color = if a.unlocked { t.text } else { t.text_dim };
    let (title_g, title_offset, desc_offset) = if presentation.detail_page {
        let title = two_line_galley(ui, name, w::font_semibold(16.0), title_color, layout.text_w);
        let desc_offset = 11.0 + title.size().y;
        (title, 8.0, desc_offset)
    } else {
        (truncated_galley(ui, name, w::font_semibold(14.0), title_color, layout.text_w), 11.0, 31.0)
    };
    clip.galley(egui::pos2(x, r.top() + title_offset), title_g, title_color);
    let desc_g = truncated_galley(ui, desc, w::font(12.0), t.text_faint, layout.text_w);
    clip.galley(egui::pos2(x, r.top() + desc_offset), desc_g, t.text_faint);
    // Unknown or masked rarity supplies neither a bar nor a fabricated
    // rarity number. Masked rows never reveal the rarity via sort order.
    if !is_hidden_for_viewer(a, other) && layout.text_w > 0.0 {
        let percent = visible_rarity(a, other, presentation.show_rarity);
        let label = percent.map_or_else(|| t!("Global unlock rate unavailable").to_owned(), rarity_label);
        let bar_w = if presentation.detail_page && percent.is_some() && layout.bar_w > 0.0 {
            let full = ui.painter().layout_no_wrap(label.clone(), w::font(11.0), t.text_faint);
            rarity_bar_width(layout.bar_w, layout.text_w, full.size().x)
        } else { layout.bar_w };
        let label_x = if let Some(percent) = percent.filter(|_| bar_w > 0.0) {
            let bar = Rect::from_min_size(egui::pos2(x, r.bottom() - 12.0), vec2(bar_w, 4.0));
            clip.rect_filled(bar, CornerRadius::same(2), t.raised);
            clip.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * achievement_paint_ratio(bar.width(), percent / 100.0), 4.0)), CornerRadius::same(2), t.accent.gamma_multiply(0.7));
            bar.right() + 8.0
        } else {
            x
        };
        let pct_w = (x + layout.text_w - label_x).max(1.0);
        let pct_g = truncated_galley(ui, label, w::font(11.0), t.text_faint, pct_w);
        clip.galley(egui::pos2(label_x, r.bottom() - 16.0), pct_g, t.text_faint);
    }
    // Your column (and the friend's).
    let status = |row: &Achievement| {
        (status_label(row), if row.unlocked { t.in_game } else { t.text_faint })
    };
    let (mine, c) = status(a);
    let col = if compare { r.right() - layout.divider_offset - 10.0 } else { r.right() - 12.0 };
    let mine_clip = ui.painter().with_clip_rect(Rect::from_min_max(egui::pos2(col - layout.col_w, r.top()), egui::pos2(col, r.bottom())));
    mine_clip.text(egui::pos2(col, r.center().y - 8.0), Align2::RIGHT_CENTER, if a.unlocked { icons::CHECK } else { icons::LOCK_SIMPLE }, w::font(15.0), c);
    let status_galley = |label: String, color| {
        if presentation.detail_page {
            two_line_galley(ui, label, w::font(11.5), color, layout.col_w)
        } else {
            truncated_galley(ui, label, w::font(11.5), color, layout.col_w)
        }
    };
    let mine_g = status_galley(mine, c);
    mine_clip.galley(egui::pos2(col - mine_g.size().x, r.center().y + 3.0), mine_g, c);
    if compare {
        // A friend's date or badge can identify a row still hidden to the viewer.
        // The same privacy boundary applies to the desktop and running
        // comparison, not just the newer launcher presentation.
        let other = other.filter(|_| !secret);
        let (theirs, c) = match other {
            Some(o) => status(o),
            None => ("—".to_string(), t.text_faint),
        };
        let x = r.right() - 12.0;
        let badge = match other {
            Some(o) if o.unlocked => Some(icons::CHECK),
            Some(_) => Some(icons::LOCK_SIMPLE),
            None => None,
        };
        let their_clip = ui.painter().with_clip_rect(Rect::from_min_max(egui::pos2(x - layout.col_w, r.top()), egui::pos2(x, r.bottom())));
        if let Some(glyph) = badge {
            their_clip.text(egui::pos2(x, r.center().y - 8.0), Align2::RIGHT_CENTER, glyph, w::font(15.0), c);
        }
        let their_g = status_galley(theirs, c);
        their_clip.galley(egui::pos2(x - their_g.size().x, r.center().y + 3.0), their_g, c);
        if layout.col_w > 0.0 {
            ui.painter().vline(r.right() - layout.divider_offset, (r.top() + 10.0)..=(r.bottom() - 10.0), egui::Stroke::new(1.0, t.border));
        }
    }
    // The native focus rectangle belongs on top of the actual row fill.
    launcher_response.map_or(clicked,|(id,response)|bp::launcher_achievement_control(ui,&response,PadControl::Row(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ach(name: &str, icon: &str, icon_gray: &str, unlocked: bool, hidden: bool) -> Achievement {
        Achievement {
            name: name.into(),
            description: format!("desc-{name}"),
            icon: icon.into(),
            icon_gray: icon_gray.into(),
            unlocked,
            hidden,
            ..Achievement::default()
        }
    }

    #[test]
    fn w52_public_global_tab_visit_retires_on_gap_and_back() {
        let mut visit = GlobalAchievementVisit::default();
        let first = visit.observe(100);
        assert_ne!(first, 0);
        assert_eq!(visit.observe(100), first);
        assert_eq!(visit.observe(101), first);
        let after_gap = visit.observe(103);
        assert_ne!(after_gap, first);
        visit.close();
        assert_ne!(visit.observe(104), after_gap);
    }

    #[test]
    fn w52_global_rows_use_public_text_and_rank_known_zero_before_unknown() {
        let row = |name: &str, description: &str, percent| GlobalAchievement {
            name: name.into(), description: description.into(), icon: None, percent,
        };
        let supplied = [
            row("Read public", "description", None),
            row("Confirmed zero", "description", Some(0.0)),
            row("High rate", "Public achievement", Some(89.0)),
            row("Middle rate", "Public achievement", Some(3.0)),
        ];
        let labels: Vec<_> = global_achievement_rows(&supplied, "")
            .into_iter().map(|r| r.name.as_str()).collect();
        assert_eq!(labels, ["High rate", "Middle rate", "Confirmed zero", "Read public"]);
        assert_eq!(global_achievement_rows(&supplied, "PUBLIC ACHIEVEMENT").len(), 2);
        assert!(global_achievement_rows(&supplied, "private unlock").is_empty());
    }

    #[test]
    fn m29c_rarity_sort_retires_on_offline_or_failed_refresh_and_stays_retired() {
        let active = available_achievement_sort(2, rarity_is_current(true, false));
        assert_eq!(active, 2);
        assert_eq!(achievement_sort_count(true), 3);

        for (online, failed) in [(false, false), (true, true), (false, true)] {
            let current = rarity_is_current(online, failed);
            assert_eq!(achievement_sort_count(current), 2);
            let fallback = available_achievement_sort(active, current);
            assert_eq!(fallback, 0);
            assert_eq!(available_achievement_sort(fallback, true), 0);
            assert_eq!(available_achievement_sort(1, current), 1);
        }
    }

    #[test]
    fn m29c_equal_global_rates_sort_by_public_name_then_wire_order() {
        let row = |name: &str, detail: &str, percent| GlobalAchievement {
            name: name.into(), description: detail.into(), icon: None, percent,
        };
        let rows = [
            row("Zulu", "unknown-z", None),
            row("Zeta", "known-z", Some(7.0)),
            row("Alpha", "first-alpha", Some(7.0)),
            row("Alpha", "second-alpha", Some(7.0)),
            row("Beta", "unknown-b", None),
            row("Zero", "known-zero", Some(0.0)),
        ];
        let order: Vec<_> = global_achievement_rows(&rows, "").into_iter()
            .map(|row| row.description.as_str()).collect();
        assert_eq!(order, ["first-alpha", "second-alpha", "known-z", "known-zero", "unknown-b", "unknown-z"]);
    }

    #[test]
    fn m29c_equal_personal_rates_order_visible_names_without_sorting_hidden_names() {
        let mut rows = [
            ach("Zulu", "a", "", false, false),
            ach("Alpha", "b", "", false, false),
            ach("Hidden Z", "c", "", false, true),
            ach("Hidden A", "d", "", false, false),
            ach("Alpha", "e", "", false, false),
            ach("Common", "f", "", false, false),
        ];
        for a in &mut rows { a.global_percent = 7.0; }
        rows[5].global_percent = 42.0;
        let other = Achievement { hidden: true, ..rows[3].clone() };
        let matched = [None, None, None, Some(&other), None, None];
        let order = |rows: &[(usize, &Achievement)]| rows.iter().map(|(index, _)| *index).collect::<Vec<_>>();
        assert_eq!(order(&filtered_achievements(&rows, &matched, 0, 2, true)), [1, 4, 0, 5, 2, 3]);
        assert_eq!(order(&filtered_achievements(&rows, &matched, 0, 2, false)), [0, 1, 2, 3, 4, 5]);

        let mut projection = filtered_achievements(&rows, &matched, 0, 0, true);
        let page = AchievementPage { global: true, ..Default::default() };
        apply_detail_projection(&mut projection, &matched, &page, 0, true);
        assert_eq!(order(&projection), [5, 1, 4, 0, 2, 3]);
    }

    #[test]
    fn w53_global_failure_returns_to_my_committed_query() {
        use client::hub::GlobalAchievementsFailure;
        use PadControl::{Search, Tab, RetryError};

        struct Fixture {
            ctx: egui::Context, textures: crate::test_textures::FrameTextures,
            host: bp::AchievementPaintHarness, state: client::State, page: AchievementPage,
            scope: AchievementPageScope, rows: Vec<Achievement>, issued: usize,
            outcome: u8, paint: Vec<String>, scale: f32,
        }
        impl Fixture {
            fn frame(&mut self, events: Vec<egui::Event>, confirm: bool) {
                let ctx=self.ctx.clone();
                let mut input=egui::RawInput{focused:true, events,
                    screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,vec2(920.0,610.0)/self.scale)),
                    ..Default::default()};
                if let Some(view)=input.viewports.get_mut(&egui::ViewportId::ROOT){
                    view.native_pixels_per_point=Some(self.scale);
                }
                let mut out=ctx.run_ui(input, |ui|{
                    self.host.publish(&ctx,confirm);
                    let launch=bp::launcher_achievement_input(ui,&self.state,self.scope.app,None);
                    self.page.bind(self.scope.clone());
                    let t=Theme::default();
                    draw_achievement_tabs(ui,&mut self.page,launch,egui::Id::new("w53-selection"),true);
                    if self.page.global {
                        let visit=self.page.global_read.observe(ctx.cumulative_frame_nr());
                        let mut io=Io::new(&self.state,false);
                        let scope=GlobalAchievementsScope{owner:self.scope.owner,epoch:self.scope.epoch,
                            login:17,app:self.scope.app,language:self.scope.language.clone(),visit};
                        let (_,remaining)=global_attempt(&mut io,&mut self.page,scope,true);
                        self.issued+=io.cmds.iter().filter(|cmd|matches!(cmd,Command::Hub(Request::GlobalAchievements(_)))).count();
                        // Inject only the external service's outcome/clock, after real scope
                        // and command issuance. Never wait on or connect to an actual service.
                        let result=match self.outcome {
                            0=>Some(Err(GlobalAchievementsFailure::Unavailable)),
                            1=>None,
                            _=>Some(Ok(vec![
                                GlobalAchievement{name:"Public nebula".into(),description:"".into(),icon:None,percent:Some(4.0)},
                                GlobalAchievement{name:"Public other".into(),description:"".into(),icon:None,percent:None},
                            ].into())),
                        };
                        draw_global_outcome(ui,&t,&mut self.page,launch,None,true,result,
                            if self.outcome==1 {None}else{remaining});
                    }else{
                        detail_search(ui,&t,&mut self.page,launch);
                        let matched=vec![None;self.rows.len()];
                        let mut rows=filtered_achievements(&self.rows,&matched,0,0,true);
                        apply_detail_projection(&mut rows,&matched,&self.page,0,true);
                        for (_,r) in rows {row(ui,&t,r,None,false,None,false,false,
                            RowPresentation{detail_page:true,show_rarity:true});}
                    }
                    self.host.finish(&ctx);
                });
                self.textures.finish(&mut out);
                self.paint=out.shapes.iter().filter_map(|c|match &c.shape{
                    egui::Shape::Text(t)=>Some(t.galley.job.text.clone()), _=>None,
                }).collect();
            }
            fn idle(&mut self){self.frame(vec![],false);}
            fn click(&mut self,control:PadControl){
                let pos=self.host.rect(control).expect("present, fully visible control").center();
                for pressed in [true,false]{
                    self.frame(vec![egui::Event::PointerMoved(pos),egui::Event::PointerButton{
                        pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE,
                    }],false);
                }
            }
            fn enter(&mut self,word:&str){
                self.click(Search);
                self.frame(vec![egui::Event::Text(word.to_owned())],false);
                for pressed in [true,false]{
                    self.frame(vec![egui::Event::Key{key:egui::Key::Enter,physical_key:None,
                        pressed,repeat:false,modifiers:egui::Modifiers::NONE}],false);
                }
                self.idle();
            }
            fn has(&self,txt:&str)->bool{self.paint.iter().any(|s|s==txt)}
        }

        let owner=model::account_to_steam_id(104);
        for (lang,language) in [(i18n::Lang::English,"english"),(i18n::Lang::SimplifiedChinese,"schinese")] {
            crate::builtin::with_language(lang,||{
                for scale in [1.0,1.5] {
                    let ctx=egui::Context::default();
                    let mut fonts=egui::FontDefinitions::default();
                    let family=fonts.families[&egui::FontFamily::Proportional].clone();
                    for font in [w::font(14.0),w::font_semibold(14.0),w::font_bold(14.0)] {
                        fonts.families.insert(font.family,family.clone());
                    }
                    ctx.set_fonts(fonts);
                    let mut state=client::State::default();
                    state.apply(&client::Event::ConnectingScoped{attempt:1});
                    state.apply(&client::Event::LoggedIn{steam_id:owner,account:"synthetic".into()});
                    state.apply(&client::Event::LaunchEpoch{owner,epoch:3});
                    state.apply(&client::Event::Link(client::Link::Online));
                    let scope=AchievementPageScope{owner,epoch:3,app:42,friend:None,online:true,visit:Some(7),language:language.into()};
                    let mut f=Fixture{ctx,textures:Default::default(),host:bp::AchievementPaintHarness::new(owner,3,42,7),
                        state,page:Default::default(),scope,rows:vec![ach("Mine comet","","",true,false),
                        ach("Mine orbit","","",true,false)],issued:0,outcome:0,paint:vec![],scale};
                    f.idle();f.idle();
                    f.enter("comet");
                    assert_eq!((&*f.page.query,&*f.page.draft),("comet","comet"));
                    assert!(f.has("comet") && f.has("Mine comet") && !f.has("Mine orbit"));
                    for fault in [0,1] {
                        f.outcome=fault;
                        let before=f.issued;
                        f.click(Tab(true));f.idle();f.idle();
                        assert!(f.page.global && f.page.query.is_empty());
                        assert!(f.host.rect(RetryError).is_some() && f.paint.iter().any(|s|s.contains(i18n::tr("Try again"))));
                        assert_eq!(f.issued,before+1);
                        let ticket=f.page.global_read.ticket.clone().unwrap();
                        let scope=GlobalAchievementsScope{owner,epoch:3,login:17,app:42,language:language.into(),visit:f.page.global_read.id};
                        assert!(ticket.current(&scope));
                        // Fault must be presented first. A fresh click retires the old ticket;
                        // only the next draw may request another even on the same tab visit.
                        f.click(RetryError);
                        assert_eq!(f.issued,before+1);
                        assert!(!ticket.current(&scope));
                        assert!(ticket.read(&scope).is_none());
                        f.idle();
                        let retry=f.page.global_read.ticket.clone().unwrap();
                        assert!(retry.current(&scope));
                        assert_eq!(f.issued,before+2);
                        let old_retry_pos=f.host.rect(RetryError).unwrap().center();
                        f.click(Tab(false));
                        assert!(!f.page.global && f.host.armed().is_none());
                        assert!(!retry.current(&scope));
                        // Stray release, A and late unowned text on the return frame:
                        // no fresh target, no retry/selection/search replay.
                        f.frame(vec![egui::Event::PointerButton{pos:old_retry_pos,
                            button:egui::PointerButton::Primary,pressed:false,modifiers:egui::Modifiers::NONE},
                            egui::Event::Text("late".into())],true);
                        assert!(!f.page.global && !f.page.editing && f.host.armed().is_none());
                        f.idle();
                        assert_eq!(f.host.armed(),f.host.rect(Tab(false)).map(|r|(Tab(false),r)));
                        assert!(f.host.armed().is_some());
                        assert_eq!((&*f.page.query,&*f.page.draft),("comet","comet"));
                        assert!(f.has("comet") && f.has("Mine comet") && !f.has("Mine orbit"));
                        assert_eq!(f.issued,before+2);
                    }

                    f.outcome=2;f.click(Tab(true));f.idle();f.idle();f.enter("nebula");
                    assert!(f.has("nebula") && f.has("Public nebula") && !f.has("Public other"));
                    f.click(Tab(false));f.idle();f.idle();
                    assert!(f.has("comet") && f.has("Mine comet") && !f.has("Mine orbit"));
                    f.click(Tab(true));f.idle();f.idle();
                    assert!(f.has("nebula") && f.has("Public nebula") && !f.has("Public other"));
                    assert!(!f.has("comet"));
                    f.click(Search);
                    f.frame(vec![egui::Event::Ime(egui::ImeEvent::Preedit{
                        text:"unsubmitted".into(),active_range_chars:None,
                    })],false);
                    assert!(f.page.editing && f.page.composing);
                    assert_eq!(f.page.query,"nebula");
                    f.outcome=0;f.idle();f.idle();
                    assert!(!f.page.editing && !f.page.composing && f.page.draft=="nebula");
                    f.click(Tab(false));f.idle();f.idle();
                    assert!(f.has("comet") && !f.has("unsubmitted") && f.has("Mine comet"));
                }
            });
        }
    }

    #[test]
    fn w53_achievement_tab_discards_draft_and_revokes_both_queries_on_scope_change() {
        let s=AchievementPageScope{owner:7,epoch:2,app:3,friend:None,online:true,language:"english".into(),visit:Some(9)};
        for different in [
            AchievementPageScope{app:4,..s.clone()},AchievementPageScope{friend:Some(11),..s.clone()},
            AchievementPageScope{owner:8,..s.clone()},AchievementPageScope{epoch:7,..s.clone()},
            AchievementPageScope{language:"schinese".into(),..s.clone()},AchievementPageScope{visit:Some(10),..s.clone()},
        ]{
            let mut page=AchievementPage::default();page.bind(s.clone());
            page.draft="mine".into();page.submit_search();
            page.draft="uncommitted IME".into();page.editing=true;page.composing=true;
            page.select_native_tab(true);
            assert!(!page.editing&&!page.composing&&page.draft.is_empty());
            page.draft="public".into();page.submit_search();
            page.select_native_tab(false);assert_eq!(page.draft,"mine");
            assert_eq!(page.bind(different),PageBinding::NewSubject);
            assert!(page.query.is_empty()&&page.draft.is_empty()&&page.inactive_query.is_empty());
            assert_eq!(page.bind(s.clone()),PageBinding::NewSubject);
            page.select_native_tab(true);assert!(page.query.is_empty()&&page.draft.is_empty());
        }
    }

    #[test]
    fn w52_detail_query_cancel_scope_and_masked_global_order() {
        let mut page = AchievementPage::default();
        let scope = AchievementPageScope {
            owner: 1, epoch: 3, app: 9, friend: None, online: true, language: "english".into(), visit: None,
        };
        page.bind(scope.clone());
        page.draft = "visible".into();
        page.submit_search();
        page.draft = "private secret".into();
        page.editing = true;
        page.cancel_search();
        assert_eq!(page.query, "visible");
        assert_eq!(page.draft, "visible");
        let mut rows = vec![
            ach("Visible", "a", "ag", true, false),
            ach("Private secret", "b", "bg", false, true),
            ach("Other visible", "c", "cg", false, false),
        ];
        rows[0].global_percent=20.0;
        rows[1].global_percent=99.0;
        rows[2].global_percent=80.0;
        let matched=vec![None;3];
        let mut list=filtered_achievements(&rows,&matched,0,0,true);
        page.global=true;
        apply_detail_projection(&mut list,&matched,&page,0,true);
        assert_eq!(list.iter().map(|(i,_)| *i).collect::<Vec<_>>(), vec![2,0]);
        page.draft="private secret".into();
        page.submit_search();
        let mut list=filtered_achievements(&rows,&matched,0,0,true);
        apply_detail_projection(&mut list,&matched,&page,0,true);
        assert!(list.is_empty());
        page.editing = true;
        page.composing = true;
        page.draft = "unsubmitted text".into();
        page.global_read.observe(1);
        assert_eq!(page.bind(AchievementPageScope { online: false, ..scope.clone() }), PageBinding::LinkChanged);
        assert!(page.global && !page.editing && !page.composing);
        assert_eq!(page.query, "private secret");
        assert_eq!(page.draft, page.query);
        assert_eq!(page.global_read.id, 0);
        assert_eq!(page.bind(scope.clone()), PageBinding::LinkChanged);
        assert_eq!(page.query, "private secret");
        let other = AchievementPageScope { app: 10, ..scope };
        assert_eq!(page.bind(other), PageBinding::NewSubject);
        assert!(!page.global && page.query.is_empty() && page.draft.is_empty());
    }

    #[test]
    fn w26g_passive_reorder_keeps_the_visible_long_description_anchor() {
        let anchor = |offset_y, visible| ReadingAnchor { frame: 10, offset_y, visible };
        let next = |offset_y, visible| ReadingAnchor { frame: 11, offset_y, visible };
        // Offscreen/collapsed or a new selection cannot pull the list back.
        assert_eq!(ReadingAnchor::scroll_delta(None, next(220.0, true)), None);
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, false)), next(20.0, true)), None);
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, true)), anchor(20.0, true)), None);
        // The relative offset is unaffected by manual scrolling.
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, true)), next(420.0, false)), None);
        // A cache refresh moved the expanded row two slots on a short screen.
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, true)), next(596.0, false)), Some(-176.0));
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, true)), next(244.0, true)), Some(176.0));
        assert_eq!(ReadingAnchor::scroll_delta(Some(anchor(420.0, true)), next(f32::NAN, false)), None);
    }

    #[test]
    fn w52_achievement_comparison_exit_is_local_and_noop_never_routes() {
        // Old picked==current still routed; abandoning a comparison needs
        // no network or live list, but going to another subject does.
        assert_eq!(comparison_change(Some(42),Some(42),true),None);
        assert_eq!(comparison_change(None,None,true),None);
        assert_eq!(comparison_change(Some(42),None,false),Some(None));
        assert_eq!(comparison_change(Some(42),Some(43),false),None);
        assert_eq!(comparison_change(None,Some(43),false),None);
        assert_eq!(comparison_change(Some(42),Some(43),true),Some(Some(43)));
        assert!(local_compare_clear_available(true,Some(42),false,true));
        assert!(local_compare_clear_available(true,Some(42),true,false));
        assert!(local_compare_clear_available(true,Some(42),false,false));
        assert!(!local_compare_clear_available(true,Some(42),true,true));
        assert!(!local_compare_clear_available(true,None,false,false));
        assert!(!local_compare_clear_available(false,Some(42),false,false));
        let mut page=AchievementPage::default();
        page.draft="original".into();
        page.submit_search();
        page.draft="uncommitted".into();page.editing=true;page.composing=true;
        page.cancel_search();
        assert_eq!(page.query,"original");
        assert_eq!(page.draft,"original");
        assert!(!page.editing && !page.composing);
    }

    #[test]
    fn w52_achievement_masked_comparison_ink_never_reveals_friend_unlock() {
        let mine=ach("Synthetic hidden title","synthetic-icon","synthetic-gray",false,true);
        let mut other=ach("Synthetic hidden title","synthetic-icon","synthetic-gray",true,true);
        other.unlock_time=1_000_000_000;
        for detail_page in [false,true] {
            let ctx=egui::Context::default();
            let mut fonts=egui::FontDefinitions::default();
            let fallback=fonts.families[&egui::FontFamily::Proportional].clone();
            for family in [w::font(14.0).family,w::font_semibold(14.0).family] {
                fonts.families.insert(family,fallback.clone());
            }
            ctx.set_fonts(fonts);
            let mut out=ctx.run_ui(egui::RawInput {
                screen_rect:Some(Rect::from_min_size(egui::Pos2::ZERO,vec2(720.0,300.0))),
                ..Default::default()
            },|ui|{
                assert!(!row(ui,&Theme::default(),&mine,Some(&other),true,None,false,false,
                    RowPresentation{detail_page,show_rarity:true}));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let has_text=|label:&str|out.shapes.iter().any(|shape|matches!(&shape.shape,
                egui::Shape::Text(t) if t.galley.job.text==label));
            assert!(has_text(t!("Hidden achievement")));
            assert!(has_text("—"));
            assert!(!has_text("Synthetic hidden title"));
            assert!(!has_text(&status_label(&other)));
            assert!(!has_text(icons::CHECK));
        }
    }

    #[test]
    fn comparison_never_guesses_from_shared_icons_or_reveals_locked_details() {
        let mine = [ach("Secret", "a", "", false, true), ach("Shared", "b", "", false, false)];
        let other = [ach("Secret", "a", "", true, true), ach("Different", "b", "", true, false)];
        let rows = match_friend_achievements(&mine, &other);
        assert!(rows[0].is_some_and(|o| o.unlocked));
        assert!(is_hidden_for_viewer(&mine[0], rows[0]));
        assert!(!is_hidden_for_viewer(&other[0], Some(&mine[0])));
        assert!(rows[1].is_none());
        let dup = [other[0].clone(), other[0].clone()];
        assert!(match_friend_achievements(&mine, &dup).iter().all(Option::is_none));
        assert!(match_friend_achievements(&dup, &other).iter().all(Option::is_none));
        let collision = [ach("b|c", "a", "", false, false)];
        let different = [ach("c", "a|b", "", true, false)];
        assert!(match_friend_achievements(&collision, &different)[0].is_none());
    }

    #[test]
    fn row_layout_keeps_rarity_bar_inside_text_column_on_small_screens_and_cleans_labels() {
        for compare in [false, true] {
            for width in [320.0, 480.0, 720.0, 1080.0] {
                let l = row_layout(width, compare, false);
                assert!(l.text_w >= 60.0 && l.col_w >= 80.0);
                let status = if compare { 2.0 * l.col_w + 20.0 } else { l.col_w + 12.0 };
                assert!(80.0 + l.text_w + status <= width + 0.01);
                assert!(l.bar_w == 0.0 || l.bar_w + 8.0 + 96.0 <= l.text_w + 0.01);
            }
        }
        let tiny = row_layout(340.0, true, false);
        assert_eq!(tiny.bar_w, 0.0);
        assert_eq!(clean_single_line("  Long\n\tTitle  Here "), "Long Title Here");
    }

    #[test]
    fn hidden_achievements_mask_spoilers_until_unlocked_or_explicitly_revealed() {
        let locked_hidden = ach("Final Boss", "boss.png", "boss_gray.png", false, true);
        let friend_unlocked = ach("Final Boss", "boss.png", "boss_gray.png", true, true);

        // Masked when locked & not revealed, even if a compared friend already unlocked it.
        let (title, desc, masked) = display_achievement_copy(&locked_hidden, Some(&friend_unlocked), false);
        assert!(masked);
        assert_eq!(title, t!("Hidden achievement"));
        assert_eq!(desc, t!("Details are revealed once unlocked."));
        assert!(!title.contains("Final Boss") && !desc.contains("desc-Final Boss"));

        // Explicit reveal unmasks title and spoiler description.
        let (title, desc, masked) = display_achievement_copy(&locked_hidden, Some(&friend_unlocked), true);
        assert!(!masked);
        assert_eq!(title, "Final Boss");
        assert_eq!(desc, "desc-Final Boss");

        // Unlocked hidden achievement is always unmasked.
        let unlocked_hidden = ach("Final Boss", "boss.png", "boss_gray.png", true, true);
        let (title, desc, masked) = display_achievement_copy(&unlocked_hidden, None, false);
        assert!(!masked);
        assert_eq!(title, "Final Boss");
        assert_eq!(desc, "desc-Final Boss");
    }

    #[test]
    fn completion_stats_and_rarity_are_safe_for_zero_and_non_finite_values() {
        // 0/0 must never divide by zero or produce NaN.
        let (done, total, pct, ratio) = completion_stats(0, 0);
        assert_eq!((done, total, pct), (0, 0, 0));
        assert!(ratio.is_finite() && ratio == 0.0);

        // Over-counted done clamps cleanly to total.
        let (done, total, pct, ratio) = completion_stats(12, 10);
        assert_eq!((done, total, pct), (10, 10, 100));
        assert!((ratio - 1.0).abs() < 1e-6);

        let (done, total, pct, ratio) = completion_stats(3, 8);
        assert_eq!((done, total, pct), (3, 8, 37));
        assert!((ratio - 0.375).abs() < 1e-6);

        // Non-finite, absent, or out-of-range values never become 0%/100%.
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 0.0, 142.5] {
            assert_eq!(model_global_percent(invalid), None);
        }
        assert_eq!(model_global_percent(12.5), Some(12.5));
        assert_eq!(model_global_percent(100.0), Some(100.0));
        assert_eq!(rarity_label(0.001), t!("{pct}% of players", pct = "<0.1"));
        assert_eq!(rarity_label(99.94), t!("{pct}% of players", pct = "99.9"));
        assert_eq!(rarity_label(99.99), t!("{pct}% of players", pct = ">99.9"));
        assert_eq!(rarity_label(100.0), t!("{pct}% of players", pct = "100.0"));
        assert!(rarity_order(Some(42.0), None).is_lt());
        let mut hidden = ach("Hidden", "hide.png", "", false, true);
        hidden.global_percent = 2.5;
        assert_eq!(visible_rarity(&hidden, None, true), None);
        hidden.unlocked = true;
        assert_eq!(visible_rarity(&hidden, None, true), Some(2.5));
    }

    #[test]
    fn w52_near_full_rarity_and_counts_keep_an_unfilled_track() {
        let high = f32::from_bits(100.0_f32.to_bits() - 1);
        assert_eq!(rarity_label(high), t!("{pct}% of players", pct = ">99.9"));
        assert!(rarity_order(Some(99.94), Some(99.99)).is_lt());
        assert!(rarity_order(Some(99.99), Some(100.0)).is_lt());
        let (_, _, count_pct, count_ratio) = completion_stats(199, 200);
        assert_eq!(count_pct, 99);
        for scale in [0.85, 1.0, 1.42, 1.5] {
            for width in [32.0 * scale, 200.0 * scale] {
                assert_eq!(achievement_paint_ratio(width, 1.0), 1.0);
                assert_eq!(achievement_paint_ratio(width, 0.0), 0.0);
                assert_eq!(achievement_paint_ratio(width, 0.0001), 0.0001);
                for partial in [count_ratio, 99.99 / 100.0, high / 100.0] {
                    assert!(width * achievement_paint_ratio(width, partial) <= width - 0.99);
                }
            }
        }
        assert_eq!(achievement_paint_ratio(1.0, 0.995), 0.5);
        assert_eq!(achievement_paint_ratio(0.0, 0.995), 0.0);
        assert_eq!(achievement_paint_ratio(f32::NAN, 0.995), 0.0);
    }

    #[test]
    fn stale_rate_preserves_schema_order_and_dates_require_an_actual_unlock() {
        let mut rows = [
            ach("First", "a", "", false, false),
            ach("Second", "b", "", false, false),
            ach("Third", "c", "", true, false),
        ];
        rows[0].global_percent = 45.0;
        rows[1].global_percent = 20.0;
        rows[2].global_percent = 70.0;
        rows[1].unlock_time = 1_582_934_400;
        assert_eq!(unlock_date(&rows[1]), None);
        assert_eq!(unlock_date(&rows[2]), None);
        rows[2].unlock_time = 1_767_225_600;
        assert_eq!(unlock_date(&rows[2]), Some(1_767_225_600));
        assert!(status_label(&rows[2]).contains(&ui::date(1_767_225_600)));

        let order = |rows: &[(usize, &Achievement)]| rows.iter().map(|(idx, _)| *idx).collect::<Vec<_>>();
        for show_rarity in [rarity_is_current(false, false), rarity_is_current(true, true)] {
            assert!(!show_rarity);
            assert_eq!(visible_rarity(&rows[0], None, show_rarity), None);
            assert_eq!(order(&filtered_achievements(&rows, &[], 0, 2, show_rarity)), [0, 1, 2]);
            let mut global = filtered_achievements(&rows, &[], 0, 0, show_rarity);
            let page = AchievementPage { global: true, ..Default::default() };
            apply_detail_projection(&mut global, &[], &page, 0, show_rarity);
            assert_eq!(order(&global), [0, 1, 2]);
        }
        assert!(rarity_is_current(true, false));
        assert_eq!(order(&filtered_achievements(&rows, &[], 0, 1, true)), [2, 0, 1]);
        let compact = RowPresentation { detail_page: true, show_rarity: true };
        assert_eq!((compact.height(), compact.height() - 16.0, compact.gap()), (80.0, 64.0, 8.0));
        assert_eq!(rarity_bar_width(120.0, 230.0, 160.0), 62.0);
        assert_eq!(rarity_bar_width(120.0, 230.0, 205.0), 0.0);
        for width in [300.0, 420.0, 700.0] {
            let layout = row_layout(width, true, true);
            assert!(88.0 + layout.text_w + layout.col_w * 2.0 + 20.0 <= width + 0.01);
        }
    }

    fn owned_fixture() -> client::State {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 41, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 41, epoch: 3 });
        state
    }

    #[test]
    fn w52_detail_history_only_uses_unique_current_owner_and_app() {
        let mut state = owned_fixture();
        let app=100;
        let game=|id, total, recent| model::PlayerGame {
            app_id:id, name:"Synthetic".into(), playtime_minutes:total,
            playtime_2weeks:recent, last_played:None, icon:None,
        };
        let scope=AchievementScope::read(&state,app);
        state.player_games.insert(42,Ok(vec![game(app,999,999)]));
        assert_eq!(own_playtimes(&state,scope),None);
        state.player_games.insert(41,Ok(vec![game(app,320,44),game(102,120,4)]));
        assert_eq!(own_playtimes(&state,scope),Some((320,44)));
        state.player_games.insert(41,Ok(vec![game(app,320,44),game(app,12,3)]));
        assert_eq!(own_playtimes(&state,scope),None);
        state.player_games.insert(41,Ok(vec![game(app,320,44)]));
        assert_eq!(own_playtimes(&state,AchievementScope{epoch:scope.epoch+1,..scope}),None);
        assert_eq!(own_playtimes(&state,AchievementScope{owner:Some(42),..scope}),None);
    }

    #[test]
    fn w37_achievement_offline_empty_and_summary_only_do_not_claim_no_achievements() {
        let mut state = owned_fixture();
        state.link = client::Link::Offline;
        assert!(matches!(resolve_achievement_view(&state, 100), AchievementView::OfflineEmpty));
        state.achievements.insert(101, (0, 0));
        assert!(matches!(resolve_achievement_view(&state, 101), AchievementView::OfflineEmpty));
        state.achievements.insert(102, (4, 10));
        assert!(matches!(resolve_achievement_view(&state, 102), AchievementView::OfflineSummary { done: 4, total: 10 }));

        // Failed earlier reads do not become endless loading or mask offline summaries.
        state.achievement_list.insert(100, Err("earlier transport error".into()));
        state.achievement_list.insert(102, Err("earlier transport error".into()));
        assert!(matches!(resolve_achievement_view(&state, 100), AchievementView::OfflineEmpty));
        assert!(matches!(resolve_achievement_view(&state, 102), AchievementView::OfflineSummary { done: 4, total: 10 }));

        // Offline with full cached achievement list -> readable Loaded list.
        let cached = vec![ach("Starter", "s.png", "", true, false)];
        state.achievement_list.insert(103, Ok(cached));
        assert!(matches!(resolve_achievement_view(&state, 103), AchievementView::Loaded(list) if list.len() == 1 && list[0].name == "Starter"));
        // Authority comes from a complete successful list, not the summary.
        state.achievement_list.insert(104, Ok(Vec::new()));
        state.achievements.insert(104, (9, 10));
        assert!(matches!(resolve_achievement_view(&state, 104), AchievementView::Empty));
        state.link = client::Link::Online;
        assert!(matches!(resolve_achievement_view(&state, 104), AchievementView::Empty));
        assert!(matches!(resolve_achievement_view(&state, 101), AchievementView::Loading { progress: None }));
        assert!(matches!(resolve_achievement_view(&state, 102), AchievementView::Error { progress: Some((4, 10)), .. }));
        state.achievement_list.remove(&102);
        assert!(matches!(resolve_achievement_view(&state, 102), AchievementView::Loading { progress: Some((4, 10)) }));
        assert!(matches!(resolve_achievement_view(&state, 105), AchievementView::Loading { progress: None }));
        assert!(matches!(resolve_achievement_view(&state, 100), AchievementView::Error { progress: None, .. }));
        state.achievements.insert(106, (11, 10));
        assert!(matches!(resolve_achievement_view(&state, 106), AchievementView::Loading { progress: None }));
    }

    #[test]
    fn w37_achievement_owner_game_epochs_revoke_previous_friend_and_request_keys() {
        let mut state = owned_fixture();
        state.link = client::Link::Online;
        state.achievement_list.insert(7, Ok(vec![ach("Owned", "one", "", true, false)]));
        state.hub.apply(&client::hub::Response::Achievements {
            steam_id: 42, app_id: 7, language: "english".into(),
            result: Ok(vec![ach("Friend", "one", "", false, false)]),
        });
        let old = AchievementScope::read(&state, 7);
        assert!(friend_achievement_read(&state, old, 42, "english").is_some());
        assert!(friend_achievement_read(&state, AchievementScope::read(&state, 8), 42, "english").is_none());
        assert!(friend_achievement_read(&state, old, 41, "english").is_none());
        let old_key = old.request_key(41, "english", Some(42));
        assert_ne!(old_key, AchievementScope::read(&state, 8).request_key(41, "english", Some(42)));
        state.apply(&client::Event::LaunchEpoch { owner: 41, epoch: 4 });
        let next = AchievementScope::read(&state, 7);
        assert!(!next.same_view(old));
        assert_ne!(next.request_key(41, "english", Some(42)), old_key);
        assert!(friend_achievement_read(&state, old, 42, "english").is_none());
        state.apply(&client::Event::LoggedIn { steam_id: 88, account: "other".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 88, epoch: 5 });
        assert!(friend_achievement_read(&state, next, 42, "english").is_none());
        assert!(friend_achievement_read(&state, AchievementScope::read(&state, 7), 42, "english").is_none());
        assert!(!matches!(resolve_achievement_view(&state, 7), AchievementView::Loaded(_)));
        let mut unauthenticated = client::State::default();
        unauthenticated.achievement_list.insert(7, Ok(vec![ach("Stale", "", "", true, false)]));
        assert!(matches!(resolve_achievement_view(&unauthenticated, 7), AchievementView::Unavailable));
    }

    #[test]
    fn w37_achievement_filter_does_not_change_whole_game_progress_and_unknown_rarity_sorts_last() {
        let mut rows = vec![ach("Unknown", "a", "", false, true),
            ach("Common", "b", "", true, false), ach("Rare", "c", "", true, false),
            ach("Invalid", "d", "", false, false)];
        rows[0].global_percent = 0.0;
        rows[1].global_percent = 90.0;
        rows[2].global_percent = 1.2;
        rows[3].global_percent = f32::NAN;
        let all = filtered_achievements(&rows, &[], 0, 2, true);
        assert_eq!(all.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [2, 1, 0, 3]);
        assert_eq!(filtered_achievements(&rows, &[], 1, 2, true).len(), 2);
        assert_eq!(filtered_achievements(&rows, &[], 2, 2, true).len(), 2);
        let done = rows.iter().filter(|a| a.unlocked).count();
        assert_eq!(completion_stats(done, rows.len()), (2, 4, 50, 0.5));
    }

    #[test]
    fn w53_native_mine_defaults_to_stable_unlocked_then_locked_with_one_passive_heading() {
        let rows = [
            ach("L1", "l1", "", false, false),
            ach("U1", "u1", "", true, false),
            ach("L2", "l2", "", false, true),
            ach("U2", "u2", "", true, false),
        ];
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        fonts.families.insert(w::font_bold(15.0).family, proportional);
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        let hidden_label = t!("Hidden achievement").to_string();
        let scope = DetailScope { owner: 7, epoch: 11, app: 42, friend: None };
        let held = AchievementSelection {
            scope, frame: 15, name: rows[0].name.clone(), icon: rows[0].icon.clone(),
            icon_gray: rows[0].icon_gray.clone(), description: rows[0].description.clone(),
            reading: None,
        };
        let counts = achievement_key_counts(&rows);
        for (source, filter, query, expected, start) in [
            (&rows[..], 0, "", &[1, 3, 0, 2][..], Some(2)),
            (&rows[..], 1, "", &[1, 3][..], None),
            (&rows[..], 2, "", &[0, 2][..], Some(0)),
            (&rows[..], 0, "u1", &[1][..], None),
            (&rows[..], 0, "L2", &[][..], None),
            (&rows[..], 0, hidden_label.as_str(), &[2][..], Some(0)),
        ] {
            let page = AchievementPage { query: query.into(), ..Default::default() };
            let mut visible = filtered_achievements(source, &[], filter, 0, true);
            apply_detail_projection(&mut visible, &[], &page, 0, true);
            let section = group_native_mine_default(&mut visible, true, false, false, 0);
            assert_eq!(section, start);
            assert_eq!(visible.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(), expected);
            assert_eq!(
                selected_achievement(&held, scope, 16, &visible, &counts, &[]),
                expected.contains(&0).then_some(0),
            );

            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 420.0))),
                ..Default::default()
            }, |ui| {
                for (offset, (idx, _)) in visible.iter().enumerate() {
                    paint_mine_locked_heading(ui, &theme, section, offset);
                    ui.label(format!("source {idx}"));
                }
            });
            textures.finish(&mut out);
            let painted: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            }).collect();
            let mut expected_text: Vec<String> = expected.iter().map(|idx| format!("source {idx}")).collect();
            if let Some(offset) = start {
                expected_text.insert(offset, t!("Locked").to_string());
            }
            assert_eq!(painted, expected_text.iter().map(String::as_str).collect::<Vec<_>>());
        }

        // Neither the comparison/private route nor another sort/tab should
        // be regrouped, even if its own sorted list contains locked items.
        for (native, compare, global, sort) in [
            (false, false, false, 0), (true, true, false, 0), (true, false, true, 0),
            (true, false, false, 1), (true, false, false, 2),
        ] {
            let mut visible = filtered_achievements(&rows, &[], 0, sort, true);
            let order = visible.iter().map(|(idx, _)| *idx).collect::<Vec<_>>();
            assert_eq!(group_native_mine_default(&mut visible, native, compare, global, sort), None);
            assert_eq!(visible.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(), order);
        }
    }

    #[test]
    fn w43_achievement_row_salt_preserves_identity_and_redacts_debug() {
        let scope = DetailScope {
            owner: 1001,
            epoch: 2002,
            app: 3003,
            friend: Some(4004),
        };
        let original = (
            "achievement-row",
            scope,
            ("synthetic-locked-title", "synthetic-icon"),
            "synthetic-gray-icon",
            "synthetic-private-description",
        );
        let salt = AchievementRowSalt(original);
        let id = egui::Id::new(&salt);
        // egui's diagnostic ID constructor now requires Debug. Keep both
        // constructor inputs redacted, but independently compare the exact
        // Hash write sequence of the original tuple and the wrapper. This
        // retains the unwrapped identity assertion without formatting
        // DetailScope or its private fields.
        #[derive(Default)]
        struct HashProbe(Vec<Vec<u8>>);
        impl std::hash::Hasher for HashProbe {
            fn finish(&self) -> u64 { 0 }
            fn write(&mut self, bytes: &[u8]) { self.0.push(bytes.to_vec()); }
        }
        fn hash_probe(value: &impl std::hash::Hash) -> Vec<Vec<u8>> {
            let mut probe = HashProbe::default();
            value.hash(&mut probe);
            probe.0
        }
        assert!(hash_probe(&salt) == hash_probe(&original),
            "redacted salt must preserve every raw tuple hash write");
        assert_eq!(id, egui::Id::new(AchievementRowSalt(original)));
        let changed_scope = DetailScope { friend: None, ..scope };
        assert_ne!(
            id,
            egui::Id::new(AchievementRowSalt((
                original.0, changed_scope, original.2, original.3, original.4,
            ))),
        );
        assert_eq!(format!("{salt:?}"), "AchievementRowSalt([redacted])");
        assert_eq!(format!("{salt:#?}"), "AchievementRowSalt([redacted])");
    }

    #[test]
    fn w41_rarity_sort_does_not_promote_a_spoiler_marked_on_either_side() {
        let mut mine = [
            ach("Known but hidden in comparison", "a.png", "", false, false),
            ach("Public rate", "b.png", "", false, false),
        ];
        mine[0].global_percent = 0.01;
        mine[1].global_percent = 30.0;
        let other = Achievement { hidden: true, ..mine[0].clone() };
        let rows = filtered_achievements(&mine, &[Some(&other), None], 0, 2, true);
        assert_eq!(rows.iter().map(|(idx, _)| *idx).collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn w39_detail_tracks_only_the_current_unique_visible_subject() {
        let scope = DetailScope { owner: 7, epoch: 11, app: 42, friend: None };
        let held = AchievementSelection {
            scope, frame: 15, name: "Starter".into(), icon: "a.png".into(),
            icon_gray: String::new(), description: "desc-Starter".into(), reading: None,
        };
        let select = |rows: &[Achievement], scope, frame, filtered: Option<usize>, other: Option<&Achievement>| {
            let list: Vec<_> = rows.iter().enumerate().filter(|(idx, _)| Some(*idx) != filtered).collect();
            let matched = vec![other; rows.len()];
            selected_achievement(&held, scope, frame, &list, &achievement_key_counts(rows), &matched)
        };
        let a = ach("Starter", "a.png", "", false, false);
        let b = ach("Other", "b.png", "", false, false);
        let refreshed = [b.clone(), a.clone()];
        assert_eq!(select(&refreshed, scope, 16, None, None), Some(1));
        assert_eq!(select(&refreshed, scope, 16, Some(1), None), None);
        assert_eq!(select(&refreshed, scope, 17, None, None), None);
        assert_eq!(select(&[b], scope, 16, None, None), None);
        let changed_definition = Achievement { description: "New achievement".into(), ..a.clone() };
        assert_eq!(select(&[changed_definition], scope, 16, None, None), None);
        assert_eq!(select(&[a.clone(), a.clone()], scope, 16, Some(1), None), None);
        for changed in [
            DetailScope { app: 43, ..scope },
            DetailScope { epoch: 12, ..scope },
            DetailScope { owner: 8, ..scope },
            DetailScope { friend: Some(9), ..scope },
        ] {
            assert_eq!(select(&refreshed, changed, 16, None, None), None);
        }
        let secret = Achievement { hidden: true, ..a.clone() };
        assert_eq!(select(&[secret.clone()], scope, 16, None, None), None);
        assert_eq!(select(&[a], scope, 16, None, Some(&secret)), None);
    }
}
