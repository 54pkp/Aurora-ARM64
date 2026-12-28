//! A game's achievements: yours, and optionally a friend's side by side,
//! like Steam's "Compare achievements".

use super::{HubView, Io, View};
use crate::bigpicture::{self as bp,RunningAchievementControl as AchControl};
use client::Command;
use client::hub::Request;
use egui::{Align, Align2, CornerRadius, Layout, Rect, Sense, Ui, vec2};
use i18n::t;
use model::{Achievement, AppId, SteamId, art};
use std::collections::HashMap;
use ui::{Theme, icons, widgets as w};

pub(super) fn show(hv: &mut HubView, ui: &mut Ui, t: &Theme, io: &mut Io, app: AppId, friend: Option<SteamId>) {
    let running=bp::running_achievement_input(ui,io.state,app,friend);
    if let Some(input)=running{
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
    let lang = io.lang();
    let scope = DetailScope { owner: io.state.steam_id, epoch: io.state.launch_epoch, app, friend };
    let selection_id = egui::Id::new(("achievement-selection", ui.ctx().viewport_id(), io.overlay));
    let have = io.state.achievement_list.contains_key(&app);
    if io.state.online() && hv.should_request(format!("ach{app}"), have) {
        io.send(Command::LoadAchievements { app_id: app, language: lang.clone() });
    }
    if let Some(f) = friend {
        let have = io.state.hub.achievements.contains_key(&(f, app));
        if io.state.online() {
            hv.ask(io, format!("ach{app}/{f}"), have, || Request::Achievements { steam_id: f, app_id: app, language: lang.clone() });
        }
    }
    let name = io.state.app_name(app).unwrap_or_default().to_string();
    ui.add_space(14.0);
    // Header: the game and the page.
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
    ui.add_space(12.0);
    if have && io.state.achievement_refresh_failed.contains(&app) {
        ui.horizontal_wrapped(|ui| {
            ui.label(w::text(t!("Couldn't refresh achievements. Showing previous results."), 13.0, t.text_dim));
            if io.state.online() {
                let response=w::button(ui,t,Some(icons::REFRESH),t!("Try again"),w::Kind::Secondary,w::Size::Sm);
                let accepted=if running.is_some(){bp::running_achievement_control(ui,&response,AchControl::RetryRefresh)}else{response.clicked()};
                if accepted{io.send(Command::LoadAchievements{app_id:app,language:lang.clone()});}
            }
        });
    }
    let view = resolve_achievement_view(io.state, app);
    if running.is_some() || !matches!(&view, AchievementView::Loaded(_)) {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
    }
    let mine = match view {
        AchievementView::Loading => return w::loading(ui, t, &t!("Loading achievements…")),
        AchievementView::OfflineEmpty => return w::empty(ui, t, icons::TROPHY, t!("You're offline"), ""),
        AchievementView::OfflineSummary { done, total } => {
            w::card(t).show(ui, |ui| {
                ui.set_width(ui.available_width());
                summary(ui, t, &art::avatar(io.state.me().and_then(|m| m.avatar_hash.as_deref())), &t!("You"), done, total);
                ui.add_space(6.0);
                ui.label(w::text(t!("You're offline"), 12.5, t.text_dim));
            });
            return;
        }
        AchievementView::Error(e) => {
            let e = e.to_string();
            let message=t!("Couldn't load achievements: {error}", error=e);
            let again=if running.is_some(){
                let mut accepted=false;
                ui.vertical_centered(|ui|{
                    ui.add_space(40.0);
                    ui.label(w::text(icons::WARNING,34.0,t.text_faint));
                    ui.add_space(6.0);
                    ui.label(w::text(i18n::tr_dyn(&message),14.0,t.text_dim));
                    ui.add_space(8.0);
                    if io.state.online(){
                        let response=w::button(ui,t,Some(icons::REFRESH),t!("Try again"),w::Kind::Secondary,w::Size::Sm);
                        accepted=bp::running_achievement_control(ui,&response,AchControl::RetryError);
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
        .and_then(|f| io.state.hub.achievements.get(&(f, app)))
        .map(|r| r.as_ref().map(|l| l.to_vec()).map_err(|e| e.clone()));
    let matched: Vec<Option<&Achievement>> = match &theirs {
        Some(Ok(list)) => match_friend_achievements(&mine, list),
        _ => vec![None; mine.len()],
    };

    // Summary bars.
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let done = mine.iter().filter(|a| a.unlocked).count();
        summary(ui, t, &art::avatar(io.state.me().and_then(|m| m.avatar_hash.as_deref())), &t!("You"), done, mine.len());
        if let Some(f) = friend {
            ui.add_space(10.0);
            let p = io.state.persona(f);
            match &theirs {
                None if !io.state.online() => {
                    ui.label(w::text(t!("You're offline"), 13.0, t.text_dim));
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
                Some(Ok(list)) => {
                    let done = list.iter().filter(|a| a.unlocked).count();
                    summary(ui, t, &art::avatar(p.avatar_hash.as_deref()), &p.name, done, list.len());
                }
            }
        }
    });
    ui.add_space(10.0);

    // Compare picker, filter and order.
    let mut subject_changed = false;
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
        }else{
            egui::ComboBox::from_id_salt(("ach-compare",app)).selected_text(current).width(200.0).show_ui(ui,|ui|{
                if ui.selectable_label(friend.is_none(),t!("Nobody")).clicked(){pick=Some(None);}
                for p in io.state.friend_list(){
                    if ui.selectable_label(friend==Some(p.steam_id),&p.name).clicked(){pick=Some(Some(p.steam_id));}
                }
            });
        }
        if let Some(f)=pick{
            subject_changed = f != friend;
            if running.is_some() || io.overlay{
                if let Some(last)=hv.stack.last_mut(){
                    *last=View::Achievements{app,friend:f};
                    if running.is_some(){bp::running_achievement_friend_selected(ui,f,false);}
                }
            }else{io.go(View::Achievements{app,friend:f});}
        }
        ui.add_space(12.0);
        if let Some(input)=running{
            ui.add_enabled_ui(!input.compare_open,|ui|{
                running_segments(ui,t,&mut hv.ach_filter,&[(0,t!("All")),(1,t!("Unlocked")),(2,t!("Locked"))],AchControl::Filter);
                ui.add_space(6.0);
                running_segments(ui,t,&mut hv.ach_sort,&[(0,t!("Default order")),(1,t!("Recently unlocked")),(2,t!("Rarest first"))],AchControl::Sort);
            });
        }else{
            w::segmented(ui,t,&mut hv.ach_filter,&[(0,&t!("All")),(1,&t!("Unlocked")),(2,&t!("Locked"))]);
            ui.add_space(6.0);
            w::segmented(ui,t,&mut hv.ach_sort,&[(0,&t!("Default order")),(1,&t!("Recently unlocked")),(2,&t!("Rarest first"))]);
        }
    });
    if subject_changed {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        return;
    }
    ui.add_space(10.0);

    let mut list: Vec<(usize, &Achievement)> = mine
        .iter()
        .enumerate()
        .filter(|(_, a)| match hv.ach_filter {
            1 => a.unlocked,
            2 => !a.unlocked,
            _ => true,
        })
        .collect();
    match hv.ach_sort {
        1 => list.sort_by(|(_, a), (_, b)| b.unlocked.cmp(&a.unlocked).then(b.unlock_time.cmp(&a.unlock_time))),
        2 => list.sort_by(|(ai, a), (bi, b)| {
            rarity_order(visible_rarity(a, matched[*ai]), visible_rarity(b, matched[*bi]))
        }),
        _ => {}
    }
    if list.is_empty() {
        ui.ctx().data_mut(|d| { d.remove::<AchievementSelection>(selection_id); });
        w::empty(ui, t, icons::TROPHY, t!("Nothing to show with this filter."), "");
        if hv.ach_filter != 0 {
            ui.vertical_centered(|ui| {
                let response=w::button(ui,t,None,t!("All"),w::Kind::Secondary,w::Size::Sm);
                let accepted=if running.is_some(){bp::running_achievement_control(ui,&response,AchControl::Clear)}else{response.clicked()};
                if accepted{hv.ach_filter=0;}
            });
        }
        return;
    }
    // The running overlay has a separate native control allowlist. This is a
    // read-only inline detail, not a new controller action on that surface.
    let allow_details = running.is_none() && scope.is_bound();
    let counts = if allow_details { achievement_key_counts(&mine) } else { HashMap::new() };
    let frame = ui.ctx().cumulative_frame_nr();
    let held = ui.ctx().data(|d| d.get_temp::<AchievementSelection>(selection_id));
    let selected = held.as_ref().filter(|_| allow_details).and_then(|held| {
        selected_achievement(held, scope, frame, &list, &counts, &matched)
    });
    ui.ctx().data_mut(|d| {
        if let (Some(_), Some(mut held)) = (selected, held) {
            held.frame = frame;
            d.insert_temp(selection_id, held);
        } else {
            d.remove::<AchievementSelection>(selection_id);
        }
    });

    for (idx, a) in list {
        let expanded = selected == Some(idx);
        if w::skip_offscreen_row(ui, 72.0) {
            if expanded {
                achievement_detail(ui, t, a, matched[idx]);
            }
            ui.add_space(4.0);
            continue;
        }
        let other = matched[idx];
        let key = detail_key(a, other, &counts);
        let button_id = key.map(|key| ui.make_persistent_id((
            "achievement-row", scope, key, a.icon_gray.as_str(), a.description.as_str(),
        )));
        if row(ui, t, a, other, friend.is_some(), button_id, expanded) {
            if let Some((name, icon)) = key {
                ui.ctx().data_mut(|d| {
                    if expanded {
                        d.remove::<AchievementSelection>(selection_id);
                    } else {
                        d.insert_temp(selection_id, AchievementSelection {
                            scope, frame, name: name.to_owned(), icon: icon.to_owned(),
                            icon_gray: a.icon_gray.clone(), description: a.description.clone(),
                        });
                    }
                });
                ui.ctx().request_repaint();
            }
        }
        if expanded {
            achievement_detail(ui, t, a, other);
        }
        ui.add_space(4.0);
    }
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

type AchievementKey<'a> = (&'a str, &'a str);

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

#[derive(Clone)]
struct AchievementSelection {
    scope: DetailScope,
    frame: u64,
    name: String,
    icon: String,
    icon_gray: String,
    description: String,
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
    Loading,
    OfflineEmpty,
    OfflineSummary { done: usize, total: usize },
    Empty,
    Error(&'a str),
    Loaded(&'a [Achievement]),
}

fn resolve_achievement_view(state: &client::State, app: AppId) -> AchievementView<'_> {
    match state.achievement_list.get(&app) {
        Some(Ok(list)) if list.is_empty() => AchievementView::Empty,
        Some(Ok(list)) => AchievementView::Loaded(list),
        None | Some(Err(_)) if !state.online() => match state.achievements.get(&app).copied() {
            Some((_, 0)) => AchievementView::Empty,
            Some((done, total)) => AchievementView::OfflineSummary {
                done: (done as usize).min(total as usize),
                total: total as usize,
            },
            None => AchievementView::OfflineEmpty,
        },
        Some(Err(err)) => AchievementView::Error(err.as_str()),
        None => AchievementView::Loading,
    }
}

fn completion_stats(done: usize, total: usize) -> (usize, usize, usize, f32) {
    let clamped = done.min(total);
    if total == 0 {
        return (0, 0, 0, 0.0);
    }
    let pct = clamped.saturating_mul(100) / total;
    let ratio = (clamped as f32 / total as f32).clamp(0.0, 1.0);
    (clamped, total, pct, if ratio.is_finite() { ratio } else { 0.0 })
}

fn observed_global_percent(raw: f32) -> Option<f32> {
    // The producer currently substitutes zero for an absent/unparseable wire
    // field, so this UI cannot distinguish it from a genuine exact 0%.
    (raw > 0.0 && raw <= 100.0).then_some(raw)
}

fn visible_rarity(row: &Achievement, friend: Option<&Achievement>) -> Option<f32> {
    if is_hidden_for_viewer(row, friend) { None } else { observed_global_percent(row.global_percent) }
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

fn rarity_label(percent: f32) -> String {
    let pct = if percent < 0.05 { "<0.1".to_owned() } else { format!("{percent:.1}") };
    t!("{pct}% of players", pct = pct)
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

#[derive(Debug, PartialEq)]
struct RowLayout {
    text_w: f32,
    bar_w: f32,
    col_w: f32,
    divider_offset: f32,
}

fn row_layout(width: f32, compare: bool) -> RowLayout {
    let width = width.max(0.0);
    let cols = if compare { 2.0 } else { 1.0 };
    let remaining = (width - 80.0 - 60.0 - if compare { 20.0 } else { 12.0 }).max(0.0);
    let col_w = ((width - 80.0) * if compare { 0.25 } else { 0.34 }).clamp(108.0, 160.0).min(remaining / cols);
    let right_w = col_w * cols + if compare { 20.0 } else { 12.0 };
    let text_w = (width - 80.0 - right_w).max(0.0);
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
            w::progress(ui, t, ratio, ui.available_width());
        });
    });
}

fn achievement_detail(ui: &mut Ui, t: &Theme, row: &Achievement, friend: Option<&Achievement>) {
    let (name, description, masked) = display_achievement_copy(row, friend, false);
    if masked {
        return;
    }
    w::card(t).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(egui::Label::new(w::text_semibold(name, 15.0, t.text)).wrap());
        if !description.is_empty() {
            ui.add(egui::Label::new(w::text(description, 13.0, t.text_dim)).wrap());
        }
        if let Some(percent) = visible_rarity(row, friend) {
            ui.add(egui::Label::new(w::text(rarity_label(percent), 11.5, t.text_faint)).wrap());
        }
    });
}

fn row(
    ui: &mut Ui, t: &Theme, a: &Achievement, other: Option<&Achievement>,
    compare: bool, button_id: Option<egui::Id>, expanded: bool,
) -> bool {
    let width = ui.available_width().max(0.0);
    let layout = row_layout(width, compare);
    let (auto_id, r) = ui.allocate_space(vec2(width, 72.0));
    let (id, sense) = button_id.map_or((auto_id, Sense::hover()), |id| (id, Sense::click()));
    let resp = ui.interact(r, id, sense);
    let clicked = button_id.is_some() && resp.clicked() && !ui.ctx().will_discard();
    let focused = resp.has_focus();
    let bg = if expanded || resp.hovered() { t.surface_hover } else { t.surface };
    ui.painter().rect_filled(r, t.corner_small(), bg);
    if focused || expanded {
        ui.painter().rect_stroke(r, t.corner_small(), egui::Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    }
    let resp = if button_id.is_some() { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp };
    let icon_rect = Rect::from_min_size(r.min + vec2(8.0, 8.0), vec2(56.0, 56.0));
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
    let title_g = truncated_galley(ui, name, w::font_semibold(14.0), title_color, layout.text_w);
    clip.galley(egui::pos2(x, r.top() + 11.0), title_g, title_color);
    let desc_g = truncated_galley(ui, desc, w::font(12.0), t.text_faint, layout.text_w);
    clip.galley(egui::pos2(x, r.top() + 31.0), desc_g, t.text_faint);
    // Unknown or masked rarity supplies neither a bar nor a fabricated
    // rarity number. Masked rows never reveal the rarity via sort order.
    if !secret && layout.text_w > 0.0 {
        let percent = visible_rarity(a, other);
        let label_x = if let Some(percent) = percent.filter(|_| layout.bar_w > 0.0) {
            let bar = Rect::from_min_size(egui::pos2(x, r.bottom() - 12.0), vec2(layout.bar_w, 4.0));
            clip.rect_filled(bar, CornerRadius::same(2), t.raised);
            clip.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * (percent / 100.0), 4.0)), CornerRadius::same(2), t.accent.gamma_multiply(0.7));
            bar.right() + 8.0
        } else {
            x
        };
        let pct_w = (x + layout.text_w - label_x).max(1.0);
        let label = percent.map_or_else(|| "—".to_owned(), rarity_label);
        let pct_g = truncated_galley(ui, label, w::font(11.0), t.text_faint, pct_w);
        clip.galley(egui::pos2(label_x, r.bottom() - 16.0), pct_g, t.text_faint);
    }
    // Your column (and the friend's).
    let status = |unlocked: bool, time: u64| -> (String, egui::Color32) {
        if unlocked {
            (if time > 0 { t!("Unlocked {date}", date = ui::date(time)) } else { t!("Unlocked").to_string() }, t.in_game)
        } else {
            (t!("Locked").to_string(), t.text_faint)
        }
    };
    let (mine, c) = status(a.unlocked, a.unlock_time);
    let col = if compare { r.right() - layout.divider_offset - 10.0 } else { r.right() - 12.0 };
    let mine_clip = ui.painter().with_clip_rect(Rect::from_min_max(egui::pos2(col - layout.col_w, r.top()), egui::pos2(col, r.bottom())));
    mine_clip.text(egui::pos2(col, r.center().y - 8.0), Align2::RIGHT_CENTER, if a.unlocked { icons::CHECK } else { icons::LOCK_SIMPLE }, w::font(15.0), c);
    let mine_g = truncated_galley(ui, mine, w::font(11.5), c, layout.col_w);
    mine_clip.galley(egui::pos2(col - mine_g.size().x, r.center().y + 3.0), mine_g, c);
    if compare {
        let (theirs, c) = match other {
            Some(o) => status(o.unlocked, o.unlock_time),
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
        let their_g = truncated_galley(ui, theirs, w::font(11.5), c, layout.col_w);
        their_clip.galley(egui::pos2(x - their_g.size().x, r.center().y + 3.0), their_g, c);
        if layout.col_w > 0.0 {
            ui.painter().vline(r.right() - layout.divider_offset, (r.top() + 10.0)..=(r.bottom() - 10.0), egui::Stroke::new(1.0, t.border));
        }
    }
    clicked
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
                let l = row_layout(width, compare);
                assert!(l.text_w >= 60.0 && l.col_w >= 80.0);
                let status = if compare { 2.0 * l.col_w + 20.0 } else { l.col_w + 12.0 };
                assert!(80.0 + l.text_w + status <= width + 0.01);
                assert!(l.bar_w == 0.0 || l.bar_w + 8.0 + 96.0 <= l.text_w + 0.01);
            }
        }
        let tiny = row_layout(340.0, true);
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
            assert_eq!(observed_global_percent(invalid), None);
        }
        assert_eq!(observed_global_percent(12.5), Some(12.5));
        assert_eq!(observed_global_percent(100.0), Some(100.0));
        assert!(rarity_label(0.001).contains("<0.1"));
        assert!(rarity_order(Some(42.0), None).is_lt());
        let mut hidden = ach("Hidden", "hide.png", "", false, true);
        hidden.global_percent = 2.5;
        assert_eq!(visible_rarity(&hidden, None), None);
        hidden.unlocked = true;
        assert_eq!(visible_rarity(&hidden, None), Some(2.5));
    }

    #[test]
    fn offline_cached_achievements_and_zero_achievement_games_render_cleanly() {
        let mut state = client::State::default();
        state.link = client::Link::Offline;

        // Offline with nothing cached -> clean OfflineEmpty (no infinite spinner).
        assert!(matches!(resolve_achievement_view(&state, 100), AchievementView::OfflineEmpty));

        // Offline with cached 0/0 summary -> clean Empty state.
        state.achievements.insert(101, (0, 0));
        assert!(matches!(resolve_achievement_view(&state, 101), AchievementView::Empty));

        // Offline with cached summary progress -> readable OfflineSummary.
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

        // Zero-achievement game with empty cached list -> clean Empty state (both offline and online).
        state.achievement_list.insert(104, Ok(Vec::new()));
        assert!(matches!(resolve_achievement_view(&state, 104), AchievementView::Empty));
        state.link = client::Link::Online;
        assert!(matches!(resolve_achievement_view(&state, 104), AchievementView::Empty));
        assert!(matches!(resolve_achievement_view(&state, 105), AchievementView::Loading));
        assert!(matches!(resolve_achievement_view(&state, 100), AchievementView::Error(_)));
    }

    #[test]
    fn w39_detail_tracks_only_the_current_unique_visible_subject() {
        let scope = DetailScope { owner: 7, epoch: 11, app: 42, friend: None };
        let held = AchievementSelection {
            scope, frame: 15, name: "Starter".into(), icon: "a.png".into(),
            icon_gray: String::new(), description: "desc-Starter".into(),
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
