//! Read-only native Recent Players tab inside `Tab::Friends`.
//! Reuses `Command::LoadRecentPlayers`, `State::session_coplay`, and
//! `State::recent_players` without altering the left Steam menu or mixing
//! messaging/voice controls.

use std::collections::HashSet;

use egui::{Align2, CornerRadius, Id, Rect, Ui, pos2, vec2};
use i18n::t;
use model::art;
use ui::{icons, widgets as w};

use super::super::focus::{Hit, Place};
use super::super::steam_skin::SpPalette;
use super::super::{BigPicture, Frame, Page, Tab, paint};
use super::{friend_categories, friend_window};

pub(super) fn tab_id() -> Id {
    Id::unique("bp-friends-tab-players")
}

pub(super) fn refresh_id() -> Id {
    Id::unique("bp-recent-players-refresh")
}

pub(super) fn row_id(steam_id: model::SteamId) -> Id {
    Id::unique(("bp-recent-player-row", steam_id))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecentPlayerRow {
    pub(super) steam_id: model::SteamId,
    pub(super) name: String,
    pub(super) subtitle: String,
    pub(super) avatar_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ListState {
    Rows,
    Loading,
    Failed(String),
    Empty,
}

pub(super) fn count(state: &client::State) -> usize {
    let mut seen = HashSet::new();
    for (steam_id, _, _) in &state.session_coplay {
        seen.insert(*steam_id);
    }
    if let Some(Ok(list)) = &state.recent_players {
        for r in list {
            seen.insert(r.steam_id);
        }
    }
    seen.len()
}

pub(super) fn collect_rows(state: &client::State) -> Vec<RecentPlayerRow> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for (steam_id, app_id, ts) in &state.session_coplay {
        if !seen.insert(*steam_id) {
            continue;
        }
        let p = state.persona(*steam_id);
        let name = if p.name.is_empty() {
            steam_id.to_string()
        } else {
            p.name
        };
        let game_name = state
            .app_name(*app_id)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("App {app_id}"));
        let played_at = if *ts > 0 {
            ui::date(*ts)
        } else {
            t!("Current session").to_string()
        };
        let subtitle = format!("{game_name} · {played_at}");
        rows.push(RecentPlayerRow {
            steam_id: *steam_id,
            name,
            subtitle,
            avatar_url: art::avatar_full(p.avatar_hash.as_deref()),
        });
    }
    if let Some(Ok(list)) = &state.recent_players {
        for r in list {
            if !seen.insert(r.steam_id) {
                continue;
            }
            let p = state.persona(r.steam_id);
            let name = if !p.name.is_empty() {
                p.name
            } else if !r.name.is_empty() {
                r.name.clone()
            } else {
                r.steam_id.to_string()
            };
            let avatar_url = p
                .avatar_hash
                .as_deref()
                .map(|h| art::avatar_full(Some(h)))
                .unwrap_or_else(|| r.avatar.clone());
            let mut sub = Vec::new();
            if !r.game_name.is_empty() {
                sub.push(r.game_name.clone());
            } else if let Some(app_id) = r.app_id.filter(|&id| id != 0) {
                // The community response may contain an app link without a title.
                // Resolve that exact app locally, as for session co-play.
                sub.push(
                    state
                        .app_name(app_id)
                        .filter(|name| !name.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| format!("App {app_id}")),
                );
            }
            if !r.played_at.is_empty() {
                sub.push(r.played_at.clone());
            }
            rows.push(RecentPlayerRow {
                steam_id: r.steam_id,
                name,
                subtitle: sub.join(" · "),
                avatar_url,
            });
        }
    }
    rows
}

pub(super) fn classify_state(state: &client::State, rows: &[RecentPlayerRow]) -> ListState {
    if !rows.is_empty() {
        ListState::Rows
    } else if let Some(Err(e)) = &state.recent_players {
        ListState::Failed(i18n::tr_dyn(e))
    } else if state.recent_players.is_none() && state.online() {
        ListState::Loading
    } else {
        ListState::Empty
    }
}

#[derive(Clone, Copy)]
struct RowsLayout {
    first: f32,
    pitch: f32,
}

impl RowsLayout {
    fn top(self, index: usize) -> f32 {
        self.first + index as f32 * self.pitch
    }
}

#[derive(Clone)]
struct ReturnOrigin {
    owner: Option<model::SteamId>,
    launch_epoch: u64,
    steam_id: model::SteamId,
    prior_order: Vec<model::SteamId>,
    opener_top: f32,
    scroll_pos: f32,
    scroll_target: f32,
}

#[derive(Clone, Copy)]
struct PresentedRowsLayout {
    rows: RowsLayout,
    top: f32,
    row_height: f32,
    clip: Rect,
}

impl PresentedRowsLayout {
    fn full_row(self, index: usize) -> bool {
        let y = self.top + self.rows.top(index);
        self.clip.is_positive() && self.row_height > 0.0
            && y >= self.clip.top() && y + self.row_height <= self.clip.bottom()
    }

    fn same_viewport(self, before: Self) -> bool {
        self.top == before.top
            && self.clip == before.clip
            && self.row_height == before.row_height
            && self.rows.pitch == before.rows.pitch
    }

    fn lost_visible_anchor(self, before: Self, old: usize, current: usize) -> bool {
        // The same settled viewport lost a visible identity because its row
        // moved, not because the user scrolled or a different viewport opened.
        self.same_viewport(before) && before.full_row(old) && !self.full_row(current)
    }
}

#[derive(Clone)]
struct PresentedOrder {
    owner: Option<model::SteamId>,
    launch_epoch: u64,
    page_epoch: u64,
    frame: u64,
    ids: Vec<model::SteamId>,
    layout: PresentedRowsLayout,
}

fn return_key(bp: &BigPicture, ctx: &egui::Context) -> Id {
    Id::unique(("bp-recent-players-return", bp.in_game(), ctx.viewport_id()))
}

fn presented_order_key(bp: &BigPicture, ctx: &egui::Context) -> Id {
    Id::unique(("bp-recent-players-presented-order", bp.in_game(), ctx.viewport_id()))
}

fn load_scope_key(bp: &BigPicture, ctx: &egui::Context) -> Id {
    Id::unique(("bp-recent-players-loaded", bp.in_game(), ctx.viewport_id()))
}

pub(super) fn retire_return_elsewhere(bp: &BigPicture, ctx: &egui::Context) {
    if bp.tab != Tab::Friends {
        let key = return_key(bp, ctx);
        ctx.data_mut(|d| d.remove::<ReturnOrigin>(key));
    }
}

fn nearest_live_neighbor(
    prior: &[model::SteamId],
    live: &[model::SteamId],
    removed: model::SteamId,
) -> Option<model::SteamId> {
    let pos = prior.iter().position(|&id| id == removed)?;
    let live_set: HashSet<model::SteamId> = live.iter().copied().collect();
    let (before, at_and_after) = prior.split_at(pos);
    let mut next = at_and_after.iter().skip(1);
    let mut prev = before.iter().rev();
    for _ in 1..prior.len() {
        if let Some(&id) = next
            .next()
            .into_iter()
            .chain(prev.next())
            .find(|id| live_set.contains(id))
        {
            return Some(id);
        }
    }
    None
}

impl ReturnOrigin {
    fn destination(&self, live_ids: &[model::SteamId]) -> Option<usize> {
        let live_index = |id| live_ids.iter().position(|&live| live == id);
        live_index(self.steam_id)
            .or_else(|| nearest_live_neighbor(&self.prior_order, live_ids, self.steam_id)
                .and_then(live_index))
            // A same-session replacement page can contain no old IDs at all.
            // Keep a nearby current row, not whichever label happens to match.
            .or_else(|| (!live_ids.is_empty()).then(|| {
                self.prior_order.iter().position(|&id| id == self.steam_id)
                    .unwrap_or_default().min(live_ids.len() - 1)
            }))
    }

    fn scroll_at(&self, current_row_top: f32) -> (f32, f32) {
        // Move the viewport with the identity, including a newly inserted or
        // removed notice/refresh row. The root still clamps against live bounds.
        let delta = current_row_top - self.opener_top;
        (self.scroll_pos + delta, self.scroll_target + delta)
    }
}

#[allow(clippy::too_many_arguments)]
fn open_profile(
    bp: &mut BigPicture,
    ctx: &egui::Context,
    now: f64,
    owner: Option<model::SteamId>,
    launch_epoch: u64,
    steam_id: model::SteamId,
    prior_order: Vec<model::SteamId>,
    layout: RowsLayout,
) {
    let Some(index) = prior_order.iter().position(|&id| id == steam_id) else {
        return;
    };
    let sc = bp.scroller("page");
    let origin = ReturnOrigin {
        owner,
        launch_epoch,
        steam_id,
        prior_order,
        opener_top: layout.top(index),
        scroll_pos: sc.pos,
        scroll_target: sc.target,
    };
    let key = return_key(bp, ctx);
    bp.open(Page::Profile(steam_id), now);
    if bp.page() == Page::Profile(steam_id) {
        ctx.data_mut(|d| d.insert_temp(key, origin));
    }
}

#[derive(Clone, Copy)]
struct ReturnViewport {
    body: Rect,
    clip: Rect,
    row_height: f32,
}

impl ReturnViewport {
    fn fit(self, row_top: f32, scroll: f32) -> f32 {
        let visible = self.body.intersect(self.clip);
        if !visible.is_positive() || self.row_height <= 0.0 {
            return scroll;
        }
        // These are row-top positions relative to the unscrolled body origin.
        // If the clip is shorter than one row, show as much as it can contain.
        let min = visible.top() - self.body.top();
        let max = (visible.bottom() - self.body.top() - self.row_height).max(min);
        let y = row_top - scroll;
        if y < min {
            row_top - min
        } else if y > max {
            row_top - max
        } else {
            scroll
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_return(
    bp: &mut BigPicture,
    ui: &Ui,
    owner: Option<model::SteamId>,
    launch_epoch: u64,
    live_ids: &[model::SteamId],
    layout: RowsLayout,
    viewport: Option<ReturnViewport>,
) -> bool {
    if !ui.is_enabled()
        || !super::super::handoff::focused(ui.ctx())
        || ui.ctx().will_discard()
        || ui.ctx().current_pass_index() != 0
        || bp.page() != Page::Tab(Tab::Friends)
    {
        return false;
    }
    let key = return_key(bp, ui.ctx());
    let Some(origin) = ui.data_mut(|d| {
        let saved = d.get_temp::<ReturnOrigin>(key);
        d.remove::<ReturnOrigin>(key);
        saved
    }) else {
        return false;
    };
    let opener = row_id(origin.steam_id);
    if bp.focus.current != Some(opener) {
        return false;
    }
    let same_session = origin.owner == owner && origin.launch_epoch == launch_epoch;
    let index = same_session.then(|| origin.destination(live_ids)).flatten();
    if let Some(index) = index {
        let row_top = layout.top(index);
        let (pos, target) = origin.scroll_at(row_top);
        // Each end of the saved scroll animation must keep the chosen row in
        // the live clip, even if the viewport changed while Profile was open.
        let (pos, target) = viewport.map_or((pos, target), |view| {
            (view.fit(row_top, pos), view.fit(row_top, target))
        });
        let sc = bp.scroller("page");
        sc.pos = pos;
        sc.target = target;
    }
    let dest = index.map(|index| row_id(live_ids[index])).unwrap_or_else(tab_id);
    bp.focus.current = Some(dest);
    bp.focus.by_pointer = false;
    if dest != opener {
        bp.focus.moved = true;
    }
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    true
}

#[allow(clippy::too_many_arguments)]
fn repair_live_refresh(
    bp: &mut BigPicture,
    ui: &Ui,
    owner: Option<model::SteamId>,
    launch_epoch: u64,
    live_ids: &[model::SteamId],
    layout: PresentedRowsLayout,
    manual_scroll: bool,
    returned: bool,
) -> bool {
    if !ui.is_enabled()
        || !super::super::handoff::focused(ui.ctx())
        || ui.ctx().will_discard()
        || ui.ctx().current_pass_index() != 0
    {
        return false;
    }
    let key = presented_order_key(bp, ui.ctx());
    let frame = ui.ctx().cumulative_frame_nr();
    let page_epoch = bp.page_focus_epoch;
    let previous = ui.data_mut(|d| {
        let prev = d.get_temp::<PresentedOrder>(key);
        d.insert_temp(
            key,
            PresentedOrder {
                owner,
                launch_epoch,
                page_epoch,
                frame,
                ids: live_ids.to_vec(),
                layout,
            },
        );
        prev
    });
    let Some(prev) = previous.filter(|_| !returned) else {
        return false;
    };
    let Some(old_index) = bp.focus.current.and_then(|cur| {
        prev.ids.iter().position(|&sid| row_id(sid) == cur)
    }) else {
        return false;
    };
    let old_sid = prev.ids[old_index];
    let same_session = prev.owner == owner && prev.launch_epoch == launch_epoch;
    if same_session && let Some(current_index) = live_ids.iter().position(|&id| id == old_sid) {
        if manual_scroll || bp.focus.by_pointer || prev.page_epoch != page_epoch
            || prev.frame.checked_add(1) != Some(frame)
            || !layout.lost_visible_anchor(prev.layout, old_index, current_index)
        {
            return false;
        }
        // The root can now reveal the current off-screen geometry. Do not
        // activate the row or overwrite any manual scroll in this frame.
        bp.focus.moved = true;
        bp.focus.take_press();
        bp.focus.retire_drawer_pointer_for_repaint();
        return true;
    }
    let dest = if same_session {
        nearest_live_neighbor(&prev.ids, live_ids, old_sid)
            .or_else(|| {
                // A latest snapshot can replace every prior ID. Keep a nearby
                // current row only when retiring a fully painted controller row
                // in this same settled visit, not across scroll or pointer input.
                if manual_scroll
                    || bp.focus.by_pointer
                    || prev.page_epoch != page_epoch
                    || prev.frame.checked_add(1) != Some(frame)
                    || !layout.same_viewport(prev.layout)
                    || !prev.layout.full_row(old_index)
                {
                    return None;
                }
                let last = live_ids.len().checked_sub(1)?;
                Some(live_ids[old_index.min(last)])
            })
            .map(row_id)
    } else {
        None
    }
    .unwrap_or_else(tab_id);
    bp.focus.current = Some(dest);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame,
    f_left: f32,
    mut sy: f32,
    f_width: f32,
    vs: f32,
    active: bool,
    top: f32,
) -> f32 {
    let clip = ui.clip_rect();
    let owner = (!f.app.demo && !f.app.exiting)
        .then(|| crate::offline_ui::session_owner(&f.app.state))
        .flatten();
    let launch_epoch = f.app.state.launch_epoch;

    // Trigger one initial read-only LoadRecentPlayers per online session.
    if active && !f.app.demo && !f.app.exiting && f.app.state.online() {
        let scope = (owner, launch_epoch);
        let lkey = load_scope_key(bp, ui.ctx());
        let loaded = ui.ctx().data(|d| d.get_temp::<(Option<model::SteamId>, u64)>(lkey));
        if loaded != Some(scope) {
            ui.ctx().data_mut(|d| d.insert_temp(lkey, scope));
            f.app.client.send(client::Command::LoadRecentPlayers);
        }
    }

    let rows = collect_rows(&f.app.state);
    let live_ids: Vec<model::SteamId> = rows.iter().map(|r| r.steam_id).collect();
    let list_state = classify_state(&f.app.state, &rows);

    let desc_rect = Rect::from_min_size(
        pos2(f_left, sy),
        vec2(f_width, (24.0 * vs).max(18.0)),
    );
    sy = desc_rect.bottom() + 8.0 * vs;
    let show_refresh = f.app.state.online();
    let refresh_rect = show_refresh.then(|| {
        let rect = Rect::from_min_size(
            pos2(f_left, sy),
            vec2(f_width, (44.0 * vs).max(paint::MIN_HIT_TARGET_PX)),
        );
        sy = rect.bottom() + 8.0 * vs;
        rect
    });
    let error = f.app.state.recent_players.as_ref()
        .and_then(|result| result.as_ref().err())
        .filter(|_| !rows.is_empty())
        .map(|err| {
            let rect = Rect::from_min_size(
                pos2(f_left, sy),
                vec2(f_width, (26.0 * vs).max(20.0)),
            );
            sy = rect.bottom() + 6.0 * vs;
            (err.as_str(), rect)
        });
    let row_h = (56.0 * vs).max(paint::MIN_HIT_TARGET_PX);
    let pitch = row_h + 4.0 * vs;
    let layout = RowsLayout { first: sy - top, pitch };
    let painted_pos = f.view.top() - top;
    let returned = restore_return(
        bp, ui, owner, launch_epoch, &live_ids, layout,
        Some(ReturnViewport { body: f.view, clip, row_height: row_h }),
    );
    if returned && bp.scroller("page").pos != painted_pos {
        // The parent headers are already drawn at painted_pos. Let the native
        // page scroller repaint the whole projection together; do not use an
        // old-body rectangle for a second reveal on this inhibited pass.
        bp.focus.moved = false;
        ui.ctx().request_repaint();
    }
    let manual_scroll = f.stick_scroll != 0.0
        || ui.input(|i| i.smooth_scroll_delta.y != 0.0 || i.pointer.primary_down()
            || i.pointer.primary_pressed() || i.pointer.primary_released());
    let repaired = repair_live_refresh(
        bp, ui, owner, launch_epoch, &live_ids,
        PresentedRowsLayout { rows: layout, top, row_height: row_h, clip },
        manual_scroll, returned,
    );
    let retired = returned || repaired;

    let presentable = active && super::super::handoff::focused(ui.ctx()) && !ui.ctx().will_discard();
    let input_scope = Id::new((
        "native-recent-players-visit",
        owner,
        launch_epoch,
        bp.page_focus_epoch,
        bp.in_game(),
    ));
    let mut gate = friend_categories::InputGate::begin(ui, input_scope, presentable, !retired);

    // Subtitle line (truncated cleanly on narrow zh-CN 1.42 / fr 1.5 viewports).
    if desc_rect.intersect(clip).is_positive() {
        paint::line(
            &ui.painter().with_clip_rect(desc_rect.intersect(clip)),
            desc_rect.left_center(),
            Align2::LEFT_CENTER,
            t!("People you've recently played multiplayer games with."),
            w::font(13.5 * vs),
            SpPalette::GREYNEUTRAL_11,
            f_width.max(1.0),
        );
    }

    // Read-only Refresh action row when online.
    if let Some(refresh_rect) = refresh_rect {
        let r_id = refresh_id();
        let hit = if active {
            bp.focus.item(ui, r_id, refresh_rect, clip, Place::Page)
        } else {
            Hit {
                focused: bp.focus.current == Some(r_id),
                activated: false,
                glow: 0.0,
                response: None,
            }
        };
        if hit.focused {
            bp.focus.hide_ring();
        }
        if gate.allow(r_id, refresh_rect, clip, &hit) && !retired {
            f.app.client.send(client::Command::LoadRecentPlayers);
            ui.ctx().request_repaint();
        }
        if refresh_rect.intersect(clip).is_positive() {
            let p = ui.painter().with_clip_rect(refresh_rect.intersect(clip));
            let bg = if hit.focused {
                SpPalette::FOCUS_BG
            } else {
                SpPalette::GREYNEUTRAL_6
            };
            let ink = if hit.focused {
                SpPalette::FOCUS_INK
            } else {
                SpPalette::HIGH_EMPHASIS
            };
            p.rect_filled(refresh_rect, CornerRadius::ZERO, bg);
            let label = format!("{}  {}", icons::REFRESH, t!("Refresh"));
            paint::line(
                &p,
                pos2(refresh_rect.left() + 14.0 * vs, refresh_rect.center().y),
                Align2::LEFT_CENTER,
                &label,
                w::font_medium(15.0 * vs),
                ink,
                (refresh_rect.width() - 28.0 * vs).max(1.0),
            );
        }
    }

    // If session_coplay rows exist but the remote recent_players load failed,
    // keep showing the session rows and display a compact error notice above them.
    if let Some((err, err_rect)) = error {
        if err_rect.intersect(clip).is_positive() {
            paint::line(
                &ui.painter().with_clip_rect(err_rect.intersect(clip)),
                err_rect.left_center(),
                Align2::LEFT_CENTER,
                &i18n::tr_dyn(err),
                w::font_medium(13.5 * vs),
                f.t.danger,
                f_width.max(1.0),
            );
        }
    }

    if rows.is_empty() {
        let (title, body, color) = match &list_state {
            ListState::Loading => (
                t!("Players"),
                t!("Loading recent players…").to_string(),
                SpPalette::GREYNEUTRAL_11,
            ),
            ListState::Failed(err) => (
                t!("Players"),
                err.clone(),
                f.t.danger,
            ),
            ListState::Empty | ListState::Rows => (
                t!("Players"),
                t!("No recent co-op or multiplayer players recorded yet.").to_string(),
                SpPalette::GREYNEUTRAL_11,
            ),
        };
        let card_h = (92.0 * vs).max(76.0);
        let card_rect = Rect::from_min_size(pos2(f_left, sy), vec2(f_width, card_h));
        if card_rect.intersect(clip).is_positive() {
            let p = ui.painter().with_clip_rect(card_rect.intersect(clip));
            p.rect_filled(card_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
            let pad = 14.0 * vs;
            let text_w = (card_rect.width() - 2.0 * pad).max(1.0);
            paint::line(
                &p,
                pos2(card_rect.left() + pad, card_rect.top() + 26.0 * vs),
                Align2::LEFT_CENTER,
                title,
                w::font_semibold(16.0 * vs),
                SpPalette::HIGH_EMPHASIS,
                text_w,
            );
            paint::line(
                &p,
                pos2(card_rect.left() + pad, card_rect.top() + 58.0 * vs),
                Align2::LEFT_CENTER,
                &body,
                w::font(13.5 * vs),
                color,
                text_w,
            );
        }
        sy = card_rect.bottom() + 20.0 * vs;
        gate.finish(ui);
        bp.preferred = Some(if show_refresh { refresh_id() } else { tab_id() });
        return (sy - top).max(f.view.height());
    }

    let focus_idx = bp
        .focus
        .current
        .and_then(|cur| rows.iter().position(|r| row_id(r.steam_id) == cur));
    bp.preferred = Some(row_id(rows[0].steam_id));

    let mut opened = None;
    for i in friend_window(rows.len(), sy, row_h, pitch, clip, active, focus_idx) {
        let row = &rows[i];
        let key = row_id(row.steam_id);
        let rect = Rect::from_min_size(pos2(f_left, sy + i as f32 * pitch), vec2(f_width, row_h));
        let on_screen = rect.intersect(clip).is_positive();
        let hit = if active {
            bp.focus.item(ui, key, rect, clip, Place::Page)
        } else {
            Hit {
                focused: bp.focus.current == Some(key),
                activated: false,
                glow: 0.0,
                response: None,
            }
        };
        if hit.focused {
            bp.focus.hide_ring();
        }
        if gate.allow(key, rect, clip, &hit) && !retired && on_screen {
            opened = Some(row.steam_id);
        }
        if !on_screen {
            continue;
        }
        paint_player_row(ui, rect, clip, row, hit.focused, vs, row_h);
    }

    gate.finish(ui);
    if let Some(steam_id) = opened {
        open_profile(bp, ui.ctx(), f.now, owner, launch_epoch, steam_id, live_ids, layout);
    }
    sy += rows.len() as f32 * pitch;
    sy - top + 20.0 * vs
}

fn paint_player_row(ui: &Ui, rect: Rect, clip: Rect, row: &RecentPlayerRow, focused: bool, vs: f32, row_h: f32) {
    let p = ui.painter().with_clip_rect(rect.intersect(clip));
    let bg = if focused {
        SpPalette::FOCUS_BG
    } else {
        SpPalette::GREYNEUTRAL_6
    };
    let ink = if focused {
        SpPalette::FOCUS_INK
    } else {
        SpPalette::HIGH_EMPHASIS
    };
    let sub_ink = if focused {
        SpPalette::FOCUS_INK.gamma_multiply(0.75)
    } else {
        SpPalette::GREYNEUTRAL_11
    };
    p.rect_filled(rect, CornerRadius::ZERO, bg);

    let av_side = (row_h - 14.0 * vs).clamp(24.0, 44.0 * vs);
    let av_rect = Rect::from_min_size(
        pos2(rect.left() + 10.0 * vs, rect.center().y - av_side * 0.5),
        vec2(av_side, av_side),
    );
    if !w::paint_cover(ui, av_rect, &row.avatar_url, CornerRadius::ZERO) {
        p.rect_filled(av_rect, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_8);
    }

    let text_x = av_rect.right() + 12.0 * vs;
    let caret_reserve = 28.0 * vs;
    let text_w = (rect.right() - text_x - caret_reserve).max(1.0);
    if row.subtitle.is_empty() {
        paint::line(
            &p,
            pos2(text_x, rect.center().y),
            Align2::LEFT_CENTER,
            &row.name,
            w::font_semibold(15.5 * vs),
            ink,
            text_w,
        );
    } else {
        paint::line(
            &p,
            pos2(text_x, rect.top() + row_h * 0.34),
            Align2::LEFT_CENTER,
            &row.name,
            w::font_semibold(15.0 * vs),
            ink,
            text_w,
        );
        paint::line(
            &p,
            pos2(text_x, rect.top() + row_h * 0.69),
            Align2::LEFT_CENTER,
            &row.subtitle,
            w::font(12.5 * vs),
            sub_ink,
            text_w,
        );
    }
    paint::line(
        &p,
        pos2(rect.right() - 14.0 * vs, rect.center().y),
        Align2::RIGHT_CENTER,
        icons::CARET_RIGHT,
        w::font_medium(15.0 * vs),
        sub_ink,
        20.0 * vs,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w53_recent_players_back_reveals_anchor_in_current_clip() {
        let owner = Some(76561198000000001);
        let a = 76561198000000121;
        let b = 76561198000000122;
        let c = 76561198000000123;
        let d = 76561198000000124;
        let old = [a, d, c, b];
        let old_layout = RowsLayout { first: 106.0, pitch: 90.0 };
        let new_layout = RowsLayout { first: 130.0, pitch: 90.0 };
        let row_height = 84.0;
        let clip_top = 124.0;
        let fixture = [
            // Old row Y=220; after relocation, move both scroll endpoints
            // just enough to fit the row in a short, nonzero-origin body.
            (214.0, 0.0, vec![a, d, b, c], owner, 3, Some(b), Some((180.0, 180.0))),
            // A stable viewport preserves independent in-flight endpoints.
            (600.0, 0.0, vec![a, d, b, c], owner, 3, Some(b), Some((90.0, 95.0))),
            // The lower clip boundary fits target already but not pos.
            (300.0, 0.0, vec![a, d, b, c], owner, 3, Some(b), Some((94.0, 95.0))),
            // A clipped header with a previously visible surviving neighbor.
            (214.0, 10.0, vec![a, c, d], owner, 3, Some(c), Some((90.0, 90.0))),
            // If even a full row will not fit, anchor its visible top.
            (60.0, 0.0, vec![a, d, b, c], owner, 3, Some(b), Some((286.0, 286.0))),
            // If only target would hide the row above the clip, clamp only it.
            (600.0, 0.0, vec![a, d, b, c], owner, 3, Some(b), Some((270.0, 286.0))),
            // Owner/launch changes and settled empty state never reveal old rows.
            (214.0, 0.0, vec![a, d, b, c], Some(9), 3, None, None),
            (214.0, 0.0, vec![a, d, b, c], owner, 4, None, None),
            (214.0, 0.0, vec![], owner, 3, None, None),
        ];
        for (n, (height, inset, live, live_owner, epoch, expected, scroll)) in fixture.into_iter().enumerate() {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.switch_tab(Tab::Friends, 0.1, true);
            bp.focus.current = Some(row_id(b));
            {
                let s = bp.scroller("page");
                (s.pos, s.target) = if n == 5 { (336.0, 396.0) } else { (156.0, 161.0) };
            }
            open_profile(&mut bp, &ctx, 1.0, owner, 3, b, old.to_vec(), old_layout);
            assert_eq!(bp.page(), Page::Profile(b));
            bp.back(2.0);
            assert_eq!(bp.page(), Page::Tab(Tab::Friends));
            let before = {
                let s = bp.scroller("page");
                (s.pos, s.target)
            };
            let body = Rect::from_min_size(pos2(0.0, 100.0), vec2(360.0, height));
            let clip = Rect::from_min_max(pos2(0.0, clip_top + inset), body.right_bottom());
            let view = ReturnViewport { body, clip, row_height };
            for first in [true, false] {
                let mut result = None;
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        focused: true,
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 740.0))),
                        ..Default::default()
                    },
                    |ui| {
                        ui.set_clip_rect(clip);
                        bp.focus.begin(ui, None, first);
                        let returned = restore_return(&mut bp, ui, live_owner, epoch, &live, new_layout, Some(view));
                        let pos = bp.scroller("page").pos;
                        let target = bp.scroller("page").target;
                        if let Some(sid) = expected {
                            let idx = live.iter().position(|&id| id == sid).unwrap();
                            let y = body.top() + new_layout.top(idx) - pos;
                            let rect = Rect::from_min_size(pos2(16.0, y), vec2(328.0, row_height));
                            assert!(rect.top() >= clip.top(), "fixture {n}: row under header");
                            if clip.height() >= row_height {
                                assert!(rect.bottom() <= clip.bottom(), "fixture {n}: row under footer");
                                let target_y = body.top() + new_layout.top(idx) - target;
                                assert!(target_y >= clip.top() && target_y + row_height <= clip.bottom(),
                                    "fixture {n}: animation would hide the row");
                            } else {
                                assert_eq!(rect.top(), clip.top());
                            }
                            ui.painter().rect_filled(rect, CornerRadius::ZERO, egui::Color32::WHITE);
                        }
                        result = Some((returned, pos, target, bp.focus.take_press()));
                    },
                );
                textures.finish(&mut output);
                let (returned, pos, target, old_press) = result.unwrap();
                assert_eq!(returned, first, "fixture {n}: return receipt must be single-use");
                assert!(!old_press);
                assert_eq!(bp.focus.current, Some(expected.map(row_id).unwrap_or_else(tab_id)));
                assert_eq!((pos, target), scroll.unwrap_or(before), "fixture {n}");
            }
        }
    }

    const TEST_LAYOUT: RowsLayout = RowsLayout { first: 64.0, pitch: 60.0 };

    #[test]
    fn w53_recent_players_retire_return_on_tab_exit() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        let owner = Some(76561198000000001);
        let steam_id = 76561198000000101;

        bp.switch_tab(Tab::Friends, 0.1, true);
        bp.focus.current = Some(row_id(steam_id));
        open_profile(&mut bp, &ctx, 1.0, owner, 3, steam_id, vec![steam_id], TEST_LAYOUT);
        assert_eq!(bp.page(), Page::Profile(steam_id));
        bp.back(2.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Friends));

        let key = return_key(&bp, &ctx);
        let other_surface_key = Id::unique((
            "bp-recent-players-return",
            !bp.in_game(),
            ctx.viewport_id(),
        ));
        let saved = ctx.data_mut(|d| d.get_temp::<ReturnOrigin>(key)).unwrap();
        ctx.data_mut(|d| d.insert_temp(other_surface_key, saved));

        for (tab, now, retained) in [
            (Tab::Friends, 2.1, true),
            (Tab::Library, 3.0, false),
            (Tab::Friends, 4.0, false),
        ] {
            if bp.tab != tab {
                bp.switch_tab(tab, now, true);
            }
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    ..Default::default()
                },
                |ui| {
                    retire_return_elsewhere(&bp, ui.ctx());
                    assert_eq!(
                        ui.data_mut(|d| d.get_temp::<ReturnOrigin>(key))
                            .map(|origin| origin.steam_id),
                        retained.then_some(steam_id),
                    );
                    assert!(
                        ui.data_mut(|d| d.get_temp::<ReturnOrigin>(other_surface_key))
                            .is_some(),
                    );
                    if tab == Tab::Friends && !retained {
                        assert!(!restore_return(&mut bp, ui, owner, 3, &[steam_id], TEST_LAYOUT, None));
                    }
                },
            );
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w53_recent_players_late_results_keep_the_latest_focused_row_in_a_narrow_window() {
        use client::{Event, RecentPlayersReadTicket};
        let owner = 76561198000000001;
        let epoch = 3;
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture-owner".into() });
        state.apply(&Event::LaunchEpoch { owner, epoch });
        state.apply(&Event::Link(client::Link::Online));
        state.apply(&Event::CoplayRecorded { steam_id: owner + 1, app_id: 42, time: 0 });
        let first = RecentPlayersReadTicket { owner, epoch, ordinal: 1 };
        let latest = RecentPlayersReadTicket { ordinal: 2, ..first };
        for ticket in [first, latest] {
            state.apply(&Event::RecentPlayersStarted { ticket });
        }
        let players = (1..=12).map(|n| model::RecentPlayer {
            steam_id: owner + n, name: "Same name".into(), ..Default::default()
        }).collect();
        state.apply(&Event::RecentPlayers { ticket: latest, result: Ok(players) });

        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.switch_tab(Tab::Friends, 0.1, true);
        ctx.data_mut(|d| d.insert_temp(Id::unique("bp-friends-steam-tab"), 2usize));
        let target = row_id(owner + 9);
        bp.focus.current = Some(target);
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 185.0));
        let scale = 1.5_f32;
        let row_h = (56.0 * scale).max(paint::MIN_HIT_TARGET_PX);
        let pitch = row_h + 4.0 * scale;
        let mut reveal = None;
        for result in [None, Some(Ok(Vec::new())), Some(Err("late failure".into()))] {
            if let Some(result) = result {
                state.apply(&Event::RecentPlayers { ticket: first, result });
            }
            let rows = collect_rows(&state);
            assert_eq!(classify_state(&state, &rows), ListState::Rows);
            assert_eq!((rows.len(), count(&state)), (12, 12));
            let ids: Vec<_> = rows.iter().map(|row| row.steam_id).collect();
            assert_eq!(ids[0], owner + 1);
            assert_eq!(row_id(ids[8]), target);
            let mut repaired = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(clip), focused: true, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                let y = -bp.scroller("page").pos;
                repaired = Some(repair_live_refresh(
                    &mut bp, ui, Some(owner), epoch, &ids,
                    PresentedRowsLayout { rows: RowsLayout { first: 0.0, pitch }, top: y,
                        row_height: row_h, clip },
                    false, false,
                ));
                let index = ids.iter().position(|id| Some(row_id(*id)) == bp.focus.current);
                for i in friend_window(ids.len(), y, row_h, pitch, clip, true, index) {
                    let rect = Rect::from_min_size(pos2(0.0, y + pitch * i as f32), vec2(clip.width(), row_h));
                    bp.focus.item(ui, row_id(ids[i]), rect, clip, Place::Page);
                }
            });
            textures.finish(&mut out);
            assert_eq!(repaired, Some(false));
            assert_eq!(bp.focus.current, Some(target));
            let (rect, place) = bp.focus.focused().expect("focused row retained by virtualization");
            assert_eq!(place, Place::Page);
            let page = bp.scroller("page");
            if reveal.is_some() { assert!(clip.contains_rect(rect)); }
            page.reveal(page.pos + rect.top(), page.pos + rect.bottom(), clip.height(), 8.0);
            page.clamp(rows.len() as f32 * pitch, clip.height());
            assert!(page.target > 0.0);
            assert_eq!(*reveal.get_or_insert(page.target), page.target);
            page.pos = page.target;
        }
    }

    #[test]
    fn w53_recent_players_live_reorder_reveals_only_the_original_visible_controller_row() {
        let owner = 76561198000000200;
        let ids: Vec<_> = (1..=9).map(|n| owner + n).collect();
        let selected = ids[2];
        let mut reordered = ids.clone();
        reordered.rotate_right(4);
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 185.0));
        let layout = PresentedRowsLayout {
            rows: RowsLayout { first: 64.0, pitch: 60.0 },
            top: -72.0,
            row_height: 56.0,
            clip,
        };
        let index = reordered.iter().position(|&id| id == selected).unwrap();
        assert!(layout.full_row(2) && !layout.full_row(index));

        for (manual, pointer, next, expected) in [
            (false, false, reordered.as_slice(), true),
            (true, false, reordered.as_slice(), false),
            (false, true, reordered.as_slice(), false),
            (false, false, ids.as_slice(), false),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.switch_tab(Tab::Friends, 0.1, true);
            bp.focus.current = Some(row_id(selected));
            let mut passes = Vec::new();
            for (live, press) in [(ids.as_slice(), false), (next, true), (next, false)] {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(clip), focused: true, ..Default::default()
                }, |ui| {
                    bp.focus.begin(ui, None, press);
                    bp.focus.by_pointer = pointer;
                    let repaired = repair_live_refresh(
                        &mut bp, ui, Some(owner), 7, live, layout, manual, false,
                    );
                    let focused = live.iter().position(|&id| row_id(id) == bp.focus.current.unwrap());
                    let first_y = layout.top + layout.rows.first;
                    let mut opened = None;
                    let mut gate = friend_categories::InputGate::begin(ui, Id::new("recent-reflow"), true, !repaired);
                    for i in friend_window(live.len(), first_y, layout.row_height, layout.rows.pitch,
                        clip, true, focused)
                    {
                        let key = row_id(live[i]);
                        let y = layout.top + layout.rows.top(i);
                        let rect = Rect::from_min_size(pos2(0.0, y), vec2(clip.width(), layout.row_height));
                        let hit = bp.focus.item(ui, key, rect, clip, Place::Page);
                        if gate.allow(key, rect, clip, &hit) { opened = Some(live[i]); }
                    }
                    gate.finish(ui);
                    passes.push((repaired, bp.focus.moved, bp.focus.current, opened,
                        bp.focus.focused().map(|(rect, _)| rect.top())));
                });
                textures.finish(&mut out);
            }
            assert!(!passes[0].0 && !passes[2].0, "do not re-run the reveal");
            assert_eq!(passes[1].0, expected);
            assert_eq!(passes[1].2, Some(row_id(selected)));
            if expected {
                assert!(passes[1].1, "the root scroll follows the actual registered row");
                assert_eq!(passes[1].3, None, "the reorder frame cannot open a profile");
                assert_eq!(passes[1].4, Some(layout.top + layout.rows.top(index)));
            }
        }
        // Manual/in-flight viewport movement itself is not a refresh displacement.
        let scrolled = PresentedRowsLayout { top: layout.top - 10.0, ..layout };
        assert!(!scrolled.lost_visible_anchor(layout, 2, index));
    }

    #[test]
    fn m46a_recent_players_replacement_page_keeps_the_live_list_reachable() {
        let owner = 76561198000000200;
        let old = [owner + 1, owner + 2, owner + 3, owner + 4];
        let replacement = [owner + 31, owner + 32];
        let with_neighbor = [owner + 11, old[3], owner + 12];
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 192.0));
        let layout = PresentedRowsLayout {
            rows: RowsLayout { first: 8.0, pitch: 62.0 },
            top: 0.0,
            row_height: 56.0,
            clip,
        };
        assert!(layout.full_row(2));
        for (live, other_owner, new_visit, pointer, manual, next_top, expected) in [
            (replacement.as_slice(), false, false, false, false, 0.0, Some(replacement[1])),
            (with_neighbor.as_slice(), false, false, false, false, 0.0, Some(old[3])),
            (&[][..], false, false, false, false, 0.0, None),
            (replacement.as_slice(), true, false, false, false, 0.0, None),
            (replacement.as_slice(), false, true, false, false, 0.0, None),
            (replacement.as_slice(), false, false, true, false, 0.0, None),
            (replacement.as_slice(), false, false, false, true, 0.0, None),
            (replacement.as_slice(), false, false, false, false, -12.0, None),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.switch_tab(Tab::Friends, 0.1, true);
            bp.focus.current = Some(row_id(old[2]));

            // Tab arrival cleared the previous page's hit geometry. Its first
            // paint must reveal the logical opener without spending a press;
            // only then does the replacement scenario start on a settled list.
            let mut arrival = ctx.run_ui(egui::RawInput {
                screen_rect: Some(clip), focused: true, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, true);
                assert!(bp.focus.moved, "the unpainted opener requests its initial reveal");
                assert_eq!(bp.focus.current, Some(row_id(old[2])));
                for (i, &sid) in old.iter().enumerate() {
                    let rect = Rect::from_min_size(
                        pos2(clip.left(), layout.top + layout.rows.top(i)),
                        vec2(clip.width(), layout.row_height),
                    );
                    let hit = bp.focus.item(ui, row_id(sid), rect, clip, Place::Page);
                    assert!(!hit.activated, "arrival cannot spend the old confirm");
                    if i == 2 {
                        assert!(hit.focused && clip.contains_rect(rect));
                    }
                }
                assert!(!bp.focus.take_press());
            });
            textures.finish(&mut arrival);

            let mut painted = Vec::new();
            for (step, ids) in [old.as_slice(), live, live].into_iter().enumerate() {
                if step == 1 && new_visit {
                    bp.page_focus_epoch = bp.page_focus_epoch.wrapping_add(1);
                }
                let raw = egui::RawInput {
                    screen_rect: Some(clip), focused: true, ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    bp.focus.begin(ui, None, step == 1);
                    bp.focus.by_pointer = pointer;
                    let owner = if step != 0 && other_owner { owner + 500 } else { owner };
                    let shown = PresentedRowsLayout {
                        top: if step == 0 { layout.top } else { next_top },
                        ..layout
                    };
                    let repaired = repair_live_refresh(
                        &mut bp, ui, Some(owner), 7, ids, shown, manual, false,
                    );
                    for (i, &sid) in ids.iter().enumerate() {
                        let rect = Rect::from_min_size(
                            pos2(clip.left(), shown.top + shown.rows.top(i)),
                            vec2(clip.width(), shown.row_height),
                        );
                        let hit = bp.focus.item(ui, row_id(sid), rect, clip, Place::Page);
                        assert!(!hit.activated, "refresh cannot lend a press to a live row");
                    }
                    painted.push((repaired, bp.focus.current, bp.focus.moved, bp.focus.take_press()));
                });
                textures.finish(&mut out);
            }
            let expected = expected.map(row_id).unwrap_or_else(tab_id);
            assert_eq!(painted[0], (false, Some(row_id(old[2])), false, false));
            assert_eq!(painted[1], (true, Some(expected), true, false),
                "replacement must not abandon a settled current list or inherit A");
            assert_eq!(painted[2], (false, Some(expected), false, false),
                "the retargeting is not replayed on the next frame");
        }
    }

    #[test]
    fn w53_recent_players_profile_return_reprojects_the_live_identity_and_retires_a() {
        use client::{Event, RecentPlayersReadTicket};

        let owner = 76561198000000200;
        let epoch = 7;
        let ids: Vec<_> = (1..=12).map(|n| owner + n).collect();
        let opening = ids[7];
        let mut reordered = ids.clone();
        reordered.rotate_left(4);
        let mut removed = reordered.clone();
        removed.retain(|&id| id != opening);
        let replaced: Vec<_> = (21..=32).map(|n| owner + n).collect();
        let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 190.0));
        let old_layout = RowsLayout { first: 150.0, pitch: 90.0 };
        // Availability can remove the Refresh row independently of a reordered
        // result. This is the row layout of the newly rendered current visit.
        let new_layout = RowsLayout { first: 72.0, pitch: 90.0 };
        let original_y = 64.0;

        for (next, expected) in [
            (reordered, Some(opening)),
            (removed, Some(ids[8])),
            (replaced.clone(), Some(replaced[7])),
            (Vec::new(), None),
        ] {
            let ctx = egui::Context::default();
            ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut state = client::State::default();
            state.apply(&Event::LoggedIn { steam_id: owner, account: "fixture-owner".into() });
            state.apply(&Event::LaunchEpoch { owner, epoch });
            state.apply(&Event::Link(client::Link::Online));
            let live = |ids: &[model::SteamId]| ids.iter().copied().map(|steam_id| model::RecentPlayer {
                steam_id, name: "Same name".into(), ..Default::default()
            }).collect();
            let first = RecentPlayersReadTicket { owner, epoch, ordinal: 1 };
            state.apply(&Event::RecentPlayersStarted { ticket: first });
            state.apply(&Event::RecentPlayers { ticket: first, result: Ok(live(&ids)) });
            let prior_order = collect_rows(&state).into_iter().map(|row| row.steam_id).collect();
            let original = old_layout.top(7) - original_y;
            bp.switch_tab(Tab::Friends, 0.1, true);
            ctx.data_mut(|d| d.insert_temp(Id::unique("bp-friends-steam-tab"), 2usize));
            bp.focus.current = Some(row_id(opening));
            bp.scroller("page").pos = original;
            bp.scroller("page").target = original + 5.0;
            open_profile(&mut bp, &ctx, 1.0, Some(owner), epoch, opening, prior_order, old_layout);
            assert_eq!(bp.page(), Page::Profile(opening));

            let late = RecentPlayersReadTicket { ordinal: 2, ..first };
            let newest = RecentPlayersReadTicket { ordinal: 3, ..first };
            for ticket in [late, newest] {
                state.apply(&Event::RecentPlayersStarted { ticket });
            }
            state.apply(&Event::RecentPlayers { ticket: newest, result: Ok(live(&next)) });
            state.apply(&Event::RecentPlayers { ticket: late, result: Err("late page".into()) });
            if expected.is_none() {
                state.apply(&Event::Link(client::Link::Offline));
                assert!(!state.online());
            }
            let live_ids: Vec<_> = collect_rows(&state).into_iter().map(|row| row.steam_id).collect();
            assert_eq!(live_ids, next);
            bp.back(2.0);
            assert_eq!(bp.page(), Page::Tab(Tab::Friends));
            let raw = || egui::RawInput { screen_rect: Some(narrow), focused: true, ..Default::default() };
            let mut restored = None;
            let mut out = ctx.run_ui(raw(), |ui| {
                bp.focus.begin(ui, None, true);
                let returned = restore_return(&mut bp, ui, Some(owner), epoch, &live_ids, new_layout, None);
                let sc = bp.scroller("page");
                restored = Some((returned, sc.pos, sc.target, bp.focus.take_press()));
            });
            textures.finish(&mut out);
            let (returned, pos, target, carried_a) = restored.expect("one retained return pass");
            assert!(returned && !carried_a);
            assert_eq!(bp.focus.current, Some(expected.map(row_id).unwrap_or_else(tab_id)));
            if let Some(expected) = expected {
                let i = live_ids.iter().position(|&id| id == expected).unwrap();
                assert_eq!(new_layout.top(i) - pos, original_y);
                assert_eq!(target - pos, 5.0);
                assert!(friend_window(live_ids.len(), new_layout.first - pos,
                    84.0, new_layout.pitch, narrow, true, Some(i)).contains(&i));
                assert!(narrow.contains_rect(Rect::from_min_size(
                    pos2(12.0, new_layout.top(i) - pos), vec2(328.0, 84.0))));
            } else {
                assert_eq!(classify_state(&state, &[]), ListState::Empty);
            }

            // Any later recovery or rapid same-name update may not resurrect
            // the consumed origin or perform a second scroll projection.
            state.apply(&Event::Link(client::Link::Online));
            let resumed_epoch = if expected.is_none() {
                // The real State reducer requires a new epoch after reconnect.
                state.apply(&Event::LaunchEpoch { owner, epoch: epoch + 1 });
                epoch + 1
            } else {
                epoch
            };
            let recovered = RecentPlayersReadTicket { epoch: resumed_epoch, ordinal: 4, ..first };
            state.apply(&Event::RecentPlayersStarted { ticket: recovered });
            state.apply(&Event::RecentPlayers { ticket: recovered, result: Ok(live(&ids)) });
            let recovered_ids: Vec<_> = collect_rows(&state).into_iter().map(|row| row.steam_id).collect();
            assert_eq!(recovered_ids, ids);
            let mut second_return = None;
            let mut out = ctx.run_ui(raw(), |ui| {
                bp.focus.begin(ui, None, false);
                second_return = Some(restore_return(&mut bp, ui, Some(owner), resumed_epoch,
                    &recovered_ids, old_layout, None));
            });
            textures.finish(&mut out);
            assert_eq!(second_return, Some(false));
            assert_eq!((bp.scroller("page").pos, bp.scroller("page").target), (pos, target));
        }
    }

    #[test]
    fn w53_recent_players_native_entry_profile_b_round_trip() {
        let ctx = egui::Context::default();
        ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
        let mut textures = crate::test_textures::FrameTextures::default();

        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn {
            steam_id: 76561198000000001,
            account: "fixture-owner".into(),
        });
        state.apply(&client::Event::Link(client::Link::Online));
        state.apply(&client::Event::LaunchEpoch {
            owner: 76561198000000001,
            epoch: 3,
        });

        // 1) Distinguish Loading, Failed, and Empty cleanly.
        assert_eq!(classify_state(&state, &collect_rows(&state)), ListState::Loading);
        state.recent_players = Some(Err("Network timeout".into()));
        assert_eq!(
            classify_state(&state, &collect_rows(&state)),
            ListState::Failed(i18n::tr_dyn("Network timeout"))
        );
        state.recent_players = Some(Ok(Vec::new()));
        assert_eq!(classify_state(&state, &collect_rows(&state)), ListState::Empty);

        // 2) Same-name rows still register by full SteamId; session_coplay + recent_players merge.
        let sid_a: model::SteamId = 76561198000000101;
        let sid_b: model::SteamId = 76561198000000102;
        let sid_c: model::SteamId = 76561198000000103;
        state.personas.insert(
            sid_a,
            model::Persona {
                steam_id: sid_a,
                name: "DuplicateName".into(),
                ..Default::default()
            },
        );
        state.personas.insert(
            sid_b,
            model::Persona {
                steam_id: sid_b,
                name: "DuplicateName".into(),
                ..Default::default()
            },
        );
        state.session_coplay.push((sid_a, 570, 0));
        state.recent_players = Some(Ok(vec![
            model::RecentPlayer {
                steam_id: sid_a,
                name: "DuplicateName".into(),
                avatar: String::new(),
                app_id: Some(570),
                game_name: "Dota 2".into(),
                played_at: "Today".into(),
            },
            model::RecentPlayer {
                steam_id: sid_b,
                name: "DuplicateName".into(),
                avatar: String::new(),
                app_id: Some(730),
                game_name: "Counter-Strike 2".into(),
                played_at: "Yesterday".into(),
            },
            model::RecentPlayer {
                steam_id: sid_c,
                name: "ThirdPlayer".into(),
                avatar: String::new(),
                app_id: Some(440),
                game_name: "TF2".into(),
                played_at: "Last week".into(),
            },
        ]));

        let rows = collect_rows(&state);
        assert_eq!(rows.len(), 3);
        assert_eq!(count(&state), 3);
        assert_eq!(rows[0].name, "DuplicateName");
        assert_eq!(rows[1].name, "DuplicateName");
        assert_ne!(row_id(rows[0].steam_id), row_id(rows[1].steam_id));
        assert_eq!(classify_state(&state, &rows), ListState::Rows);

        // 3) Open Page::Profile(sid_b) with A, return with B -> same page, same row, same scroll.
        let mut bp = BigPicture::default();
        bp.switch_tab(Tab::Friends, 0.1, true);
        let tab_key = Id::unique("bp-friends-steam-tab");
        ctx.data_mut(|d| d.insert_temp(tab_key, 2usize));
        bp.focus.current = Some(row_id(sid_b));
        bp.scroller("page").pos = 184.0;
        bp.scroller("page").target = 184.0;

        let owner = Some(76561198000000001);
        let live_ids: Vec<_> = rows.iter().map(|r| r.steam_id).collect();
        use crate::bigpicture::focus::Dir;
        // Drive the real page-focus and prior-paint admission before interpreting A or a
        // direction. In particular, moved on the very first Back frame also requests that
        // the opener be revealed; it is not evidence that a directional action was accepted.
        let mut row_frame = |bp: &mut BigPicture, dir: Option<Dir>, press: bool| {
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused: true,
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 720.0))),
                ..Default::default()
            }, |ui| {
                if ui.ctx().current_pass_index() != 0 { return; }
                bp.focus.begin(ui, dir, press);
                let returned = restore_return(bp, ui, owner, 3, &live_ids, TEST_LAYOUT, None);
                let scope = Id::new(("native-recent-players-visit", owner, 3u64, bp.page_focus_epoch, bp.in_game()));
                let mut gate = friend_categories::InputGate::begin(ui, scope, true, !returned);
                let clip = ui.clip_rect();
                let mut opened = None;
                for (index, &sid) in live_ids.iter().enumerate() {
                    let rect = Rect::from_min_size(pos2(16.0, 64.0 + 60.0 * index as f32), vec2(328.0, 56.0));
                    let id = row_id(sid);
                    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
                    if gate.allow(id, rect, clip, &hit) { opened = Some(sid); }
                }
                gate.finish(ui);
                result = Some((returned, opened, bp.focus.direction_source_id()));
            });
            textures.finish(&mut out);
            result.expect("retained first pass")
        };
        assert_eq!(row_frame(&mut bp, None, false), (false, None, None));
        let (_, opened, _) = row_frame(&mut bp, None, true);
        assert_eq!(opened, Some(sid_b));
        open_profile(&mut bp, &ctx, 1.0, owner, 3, opened.unwrap(), live_ids.clone(), TEST_LAYOUT);
        assert_eq!(bp.page(), Page::Profile(sid_b));

        bp.back(2.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Friends));
        assert_eq!(bp.focus.current, Some(row_id(sid_b)));
        assert_eq!(row_frame(&mut bp, Some(Dir::Down), true), (true, None, None));
        assert_eq!(bp.focus.current, Some(row_id(sid_b)));
        assert_eq!(bp.scroller("page").pos, 184.0);
        assert_eq!(bp.scroller("page").target, 184.0);
        // The receipt is single-use. After a neutral pass there is no residual move;
        // a genuinely fresh Down can then leave the original B row for C (and Up returns).
        assert_eq!(row_frame(&mut bp, None, false), (false, None, None));
        assert!(!bp.focus.moved);
        assert_eq!(row_frame(&mut bp, Some(Dir::Down), false), (false, None, Some(row_id(sid_b))));
        assert_eq!(bp.focus.current, Some(row_id(sid_c)));
        assert_eq!(row_frame(&mut bp, Some(Dir::Up), false), (false, None, Some(row_id(sid_c))));
        assert_eq!(bp.focus.current, Some(row_id(sid_b)));

        // 4) Refresh removes sid_b while on Profile -> B falls back to real neighbor sid_c,
        //    and retires any just-pressed A so it cannot activate sid_c.
        open_profile(&mut bp, &ctx, 3.0, owner, 3, sid_b, live_ids.clone(), TEST_LAYOUT);
        assert_eq!(bp.page(), Page::Profile(sid_b));
        bp.back(4.0);
        let shrunk_ids = vec![sid_a, sid_c];
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 720.0))),
                ..Default::default()
            },
            |ui| {
                if ui.ctx().current_pass_index() != 0 {
                    return;
                }
                bp.focus.begin(ui, None, true);
                assert!(restore_return(&mut bp, ui, owner, 3, &shrunk_ids, TEST_LAYOUT, None));
                assert!(!bp.focus.take_press(), "a retired row cannot activate its replacement");
                assert_eq!(bp.focus.current, Some(row_id(sid_c)));
                assert!(bp.focus.moved);
            },
        );
        textures.finish(&mut out);

        // 5) Refresh empties the list -> falls back to Players tab_id().
        open_profile(&mut bp, &ctx, 5.0, owner, 3, sid_c, shrunk_ids, TEST_LAYOUT);
        bp.back(6.0);
        let mut out = ctx.run_ui(
            egui::RawInput {
                focused: true,
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 720.0))),
                ..Default::default()
            },
            |ui| {
                if ui.ctx().current_pass_index() != 0 {
                    return;
                }
                bp.focus.begin(ui, None, true);
                assert!(restore_return(&mut bp, ui, owner, 3, &[], TEST_LAYOUT, None));
                assert!(!bp.focus.take_press(), "the tab fallback must not inherit A");
                assert_eq!(bp.focus.current, Some(tab_id()));
                assert!(bp.focus.moved);
            },
        );
        textures.finish(&mut out);

        // 6) Unfocused frame must not reuse old key / allow activation via InputGate,
        //    and zh-CN 1.42 / fr 1.5 narrow-screen row layout stays bounded.
        let scope = Id::new(("native-recent-players-visit", owner, 3u64, bp.page_focus_epoch, false));
        let row_rect = Rect::from_min_size(pos2(16.0, 80.0), vec2(328.0, 56.0));
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 640.0));
        let target_id = row_id(sid_a);

        bp.focus.current = Some(target_id);
        // The formerly focused row is visible again. Compare loss, first refocus and a
        // fresh A on the retained row with actual hit responses (a None response can
        // never pass the gate, even if its admission checks are broken).
        for (focused, press, expected) in [
            (true, false, false), (false, true, false), (true, true, false), (true, true, true),
        ] {
            let mut allowed = None;
            let mut out = ctx.run_ui(egui::RawInput {
                focused, screen_rect: Some(clip), ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, press);
                let presentable = crate::bigpicture::handoff::focused(ui.ctx());
                let mut gate = friend_categories::InputGate::begin(ui, scope, presentable, true);
                let hit = bp.focus.item(ui, target_id, row_rect, clip, Place::Page);
                allowed = Some(gate.allow(target_id, row_rect, clip, &hit));
                gate.finish(ui);
            });
            textures.finish(&mut out);
            assert_eq!(allowed, Some(expected), "focused={focused} press={press}");
        }

        // Verify zh-CN 1.42 and fr 1.5 narrow-screen text layout bounds do not panic or overflow.
        let saved_lang = i18n::language();
        for (lang, scale) in [(i18n::Lang::SimplifiedChinese, 1.42f32), (i18n::Lang::French, 1.5f32)] {
            i18n::set_language(lang);
            let narrow = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 640.0));
            let mut out = ctx.run_ui(
                egui::RawInput {
                    focused: true,
                    screen_rect: Some(narrow),
                    ..Default::default()
                },
                |ui| {
                    let p = ui.painter().with_clip_rect(narrow);
                    let row_h = (56.0 * scale).max(paint::MIN_HIT_TARGET_PX);
                    let av_side = (row_h - 14.0 * scale).clamp(24.0, 44.0 * scale);
                    let text_w = (narrow.width() - (10.0 * scale + av_side + 12.0 * scale + 28.0 * scale)).max(1.0);
                    assert!(text_w >= 1.0 && av_side >= 24.0);
                    paint::line(
                        &p,
                        pos2(narrow.left() + 10.0 * scale + av_side + 12.0 * scale, narrow.top() + row_h * 0.5),
                        Align2::LEFT_CENTER,
                        t!("No recent co-op or multiplayer players recorded yet."),
                        w::font(13.5 * scale),
                        SpPalette::HIGH_EMPHASIS,
                        text_w,
                    );
                },
            );
            textures.finish(&mut out);
        }
        i18n::set_language(saved_lang);
    }

    #[test]
    fn m54g_missing_avatar_does_not_cover_the_focused_same_name_rows_action() {
        use egui::Shape;
        let ctx = egui::Context::default();
        // Keep the leaf test independent of OS font discovery. The actual
        // widget helpers still resolve their named medium/semibold weights.
        let mut fonts = egui::FontDefinitions::default();
        let proportional = fonts.families[&egui::FontFamily::Proportional].clone();
        for weight in ["medium", "semibold"] {
            fonts.families.insert(egui::FontFamily::Name(weight.into()), proportional.clone());
        }
        ctx.set_fonts(fonts);
        let mut textures = crate::test_textures::FrameTextures::default();
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 280.0));
        let long_name = "Alex Équipe 東京 Spieler ".repeat(12);
        let a = RecentPlayerRow {
            steam_id: 76561198000000301,
            name: long_name.clone(),
            subtitle: "Joué récemment avec une équipe particulièrement longue".repeat(6),
            avatar_url: String::new(),
        };
        let b = RecentPlayerRow { steam_id: a.steam_id + 1, ..a.clone() };
        assert_ne!(row_id(a.steam_id), row_id(b.steam_id));
        for vs in [1.42, 1.5] {
            let h = (56.0f32 * vs).max(paint::MIN_HIT_TARGET_PX);
            let row = Rect::from_min_size(pos2(11.0, 55.0), vec2(300.0, h));
            let clip = view.intersect(Rect::from_min_max(pos2(5.0, 34.0), pos2(328.0, 205.0)));
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() },
                |ui| paint_player_row(ui, row, clip, &b, true, vs, h),
            );
            let painted = out.shapes.clone();
            textures.finish(&mut out);
            let fallback = painted.iter().find_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill == SpPalette::GREYNEUTRAL_8 => Some((r.rect, s.clip_rect)),
                _ => None,
            }).expect("missing avatar must paint its placeholder");
            assert!(row.contains_rect(fallback.0));
            assert_eq!(fallback.1, row.intersect(clip));
            let mut body_text = 0;
            let mut action = None;
            for s in painted {
                let Shape::Text(t) = &s.shape else { continue };
                if s.clip_rect != row.intersect(clip) { continue; }
                let bounds = t.galley.rect.translate(t.pos.to_vec2());
                if t.galley.job.text == icons::CARET_RIGHT {
                    action = Some(bounds);
                } else {
                    assert!(t.galley.elided && t.galley.rows.len() == 1);
                    assert!(bounds.left() > fallback.0.right());
                    assert!(bounds.right() <= row.right() - 28.0 * vs + 0.5);
                    body_text += 1;
                }
            }
            assert_eq!(body_text, 2);
            let action = action.expect("row still exposes the profile affordance");
            assert!(action.right() <= row.right() && action.left() >= row.right() - 28.0 * vs);
            assert!(action.intersects(row.intersect(clip)));

        }
    }

    #[test]
    fn m56d_recent_players_preserves_game_and_player_identity_across_receipts() {
        use client::{Event, RecentPlayersReadTicket as Ticket};

        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 8 });
        state.apply(&Event::Link(client::Link::Online));
        let a = 76561198000000821;
        let b = 76561198000000822;
        let c = 76561198000000823;
        let d = 76561198000000824;
        let e = 76561198000000825;
        state.app_names.insert(310, "Équipe locale".into());
        state.app_names.insert(320, "游戏 Beta".into());
        let player = |steam_id, app_id, game_name: &str, played_at: &str| model::RecentPlayer {
            steam_id,
            name: "Alex 同名".into(),
            app_id,
            game_name: game_name.into(),
            played_at: played_at.into(),
            ..Default::default()
        };
        let previous = Ticket { owner: 7, epoch: 8, ordinal: 1 };
        let newest = Ticket { ordinal: 2, ..previous };
        state.apply(&Event::RecentPlayersStarted { ticket: previous });
        state.apply(&Event::RecentPlayersStarted { ticket: newest });
        state.apply(&Event::RecentPlayers {
            ticket: newest,
            result: Ok(vec![
                player(b, Some(320), "", "hier"),
                player(a, Some(310), "Earlier workshop match", "yesterday"),
                player(c, Some(330), "", "2026年10月5日"),
                player(b, Some(330), "Repeated page must not overwrite B", "old"),
                player(d, Some(320), "Published title", "ayer"),
                player(e, Some(0), "", "2026年10月4日"),
            ]),
        });
        let before: Vec<_> = collect_rows(&state).iter().map(|row| row.steam_id).collect();
        assert_eq!(before, [b, a, c, d, e]);

        // Local match recorded as the game exits, while the older request
        // is still in flight. The latest remote snapshot remains authoritative.
        state.apply(&Event::CoplayRecorded { steam_id: a, app_id: 310, time: 50 });
        state.apply(&Event::RecentPlayers {
            ticket: previous,
            result: Ok(vec![player(d, Some(330), "Overtaken result", "older")]),
        });
        let rows = collect_rows(&state);
        let live: Vec<_> = rows.iter().map(|row| row.steam_id).collect();
        assert_eq!(live, [a, b, c, d, e]);
        assert_eq!(count(&state), live.len());
        assert!(rows[0].subtitle.starts_with("Équipe locale · "));
        assert_eq!(rows[1].name, "Alex 同名");
        assert_eq!(rows[2].name, rows[1].name);
        assert_eq!(rows[1].subtitle, "游戏 Beta · hier");
        assert_eq!(rows[2].subtitle, "App 330 · 2026年10月5日");
        assert_eq!(rows[3].subtitle, "Published title · ayer");
        assert_eq!(rows[4].subtitle, "2026年10月4日");

        let origin = ReturnOrigin {
            owner: Some(7),
            launch_epoch: 8,
            steam_id: b,
            prior_order: before,
            opener_top: 0.0,
            scroll_pos: 0.0,
            scroll_target: 0.0,
        };
        let reopened = live[origin.destination(&live).expect("original player remains")];
        assert_eq!(reopened, b);
        assert_eq!(row_id(reopened), row_id(b));
        assert_ne!(row_id(reopened), row_id(c));
    }

}
