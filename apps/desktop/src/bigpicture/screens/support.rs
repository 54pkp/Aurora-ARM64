//! Read-only game and account help. Never load tickets or enter the profile editor.
use super::*;
use super::super::steam_skin::SpPalette;
use egui::{Pos2, Stroke, StrokeKind};
use model::{InstallState, SteamId, Visibility};
mod detail;

fn destination(app: Option<AppId>) -> Option<String> {
    const BASE: &str = "https://help.steampowered.com/en/wizard/";
    match app {
        Some(0) => None,
        Some(id) => Some(format!("{BASE}HelpWithGame/?appid={id}")),
        None => Some(format!("{BASE}HelpWithAccount")),
    }
}

fn advice(state: Option<InstallState>, found: Option<bool>) -> &'static str {
    match state {
        None | Some(InstallState::Unknown) => t!("Installation not confirmed. Check the library and storage before installing again."),
        Some(InstallState::Downloading) => t!("Check Downloads for a paused or incomplete download before launching."),
        Some(InstallState::Installed) if found.is_none() => {
            t!("Installation not confirmed. Check the library and storage before installing again.")
        }
        Some(_) if found == Some(false) => {
            t!("The last library check could not confirm the game folder. Check that the storage is connected.")
        }
        Some(InstallState::UpdateRequired) => t!("Check Downloads for the required update before launching."),
        Some(InstallState::Installed) => {
            t!("If the game closes at startup, check Installed files under Manage. File verification may download repairs.")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    Local,
    ExternalWeb,
}

impl EntryKind {
    fn icon(self, local_icon: &'static str) -> &'static str {
        match self {
            Self::Local => local_icon,
            Self::ExternalWeb => icons::EXTERNAL,
        }
    }

    fn badge(self, local_badge: &'static str) -> &'static str {
        match self {
            Self::Local => local_badge,
            Self::ExternalWeb => t!("Opens in your browser"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalAction {
    Downloads,
    Manage(AppId),
}

fn local_game_action(
    app: AppId,
    install: Option<InstallState>,
    found: Option<bool>,
    soundtrack: bool,
    in_game: bool,
) -> Option<LocalAction> {
    if app == 0 || in_game {
        return None;
    }
    match install {
        Some(InstallState::Downloading | InstallState::UpdateRequired) => Some(LocalAction::Downloads),
        Some(InstallState::Installed) if !soundtrack && found == Some(true) => Some(LocalAction::Manage(app)),
        _ => None,
    }
}

fn open_local_action(bp: &mut BigPicture, action: LocalAction, now: f64) {
    // Recheck the live surface at dispatch, not only while building the row.
    if bp.in_game() { return; }
    match action {
        LocalAction::Downloads => bp.switch_tab(Tab::Downloads, now, true),
        LocalAction::Manage(id) => {
            let manage = Page::GameManage(id);
            if bp.stack.len() >= 2 && bp.stack[bp.stack.len() - 2] == manage {
                bp.back(now);
            } else {
                bp.open(manage, now);
            }
        }
    }
}

fn support_key(scope: (SteamId, Option<AppId>), tag: &'static str) -> Id {
    Id::unique(("support", scope, tag))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SupportTopic { General, Refund }

impl SupportTopic {
    fn row(self) -> &'static str {
        match self { Self::General => "request", Self::Refund => "refund" }
    }
    fn title(self) -> &'static str {
        match self { Self::General => t!("Steam Support"), Self::Refund => t!("Request a refund") }
    }
    fn url(self, app: Option<AppId>) -> Option<String> {
        match self {
            Self::General => destination(app),
            Self::Refund => Some("https://help.steampowered.com/en/wizard/HelpWithPurchase".to_owned()),
        }
    }
}

#[derive(Clone, Copy)]
struct SupportReview {
    scope: (SteamId, Option<AppId>),
    login_epoch: u64,
    visit: u64,
    armed: u64,
    topic: SupportTopic,
    opener_fraction: Option<f32>,
    shown: Option<u64>,
    last_seen: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewAction { Cancel, Open, Copy }

fn review_action(shown: u64, frame: u64, settled: bool, cancel: bool, open: bool, copy: bool) -> Option<ReviewAction> {
    if cancel || (open && copy) { return Some(ReviewAction::Cancel); }
    if !settled || frame <= shown { return None; }
    if open { Some(ReviewAction::Open) } else if copy { Some(ReviewAction::Copy) } else { None }
}

// Record the exact opener's position in the travel available to that row.
// This restores its original offset at the same size, and a reachable offset
// if translated text, scale or the viewport changes while review is visible.
fn support_opener_fraction(row: Rect, clip: Rect) -> Option<f32> {
    if !row.is_finite() || !row.is_positive() || !clip.is_finite()
        || !clip.contains_rect(row)
    {
        return None;
    }
    let room = (clip.height() - row.height()).max(0.0);
    Some(if room > 0.0 { ((row.top() - clip.top()) / room).clamp(0.0, 1.0) } else { 0.0 })
}

fn support_return_target(row: Rect, clip: Rect, painted_scroll: f32, fraction: f32) -> Option<f32> {
    if !row.is_finite() || !row.is_positive() || !clip.is_finite()
        || !clip.is_positive() || !painted_scroll.is_finite() || !fraction.is_finite()
    {
        return None;
    }
    let room = (clip.height() - row.height()).max(0.0);
    let target = painted_scroll + row.top() - clip.top() - room * fraction.clamp(0.0, 1.0);
    target.is_finite().then_some(target.max(0.0))
}

fn restore_opener_placement(
    bp: &mut BigPicture,
    opener: Id,
    clip: Rect,
    painted_scroll: f32,
    fraction: f32,
) -> bool {
    if bp.focus.current != Some(opener) {
        return false;
    }
    let Some((row, Place::Page)) = bp.focus.focused() else {
        return false;
    };
    let Some(target) = support_return_target(row, clip, painted_scroll, fraction) else {
        return false;
    };
    // Set only the target. The root will step/clamp against the freshly
    // painted parent, without also applying a generic focus-follow margin.
    bp.scroller("page").target = target;
    bp.focus.moved = false;
    true
}

fn restore_focus_after_consent(bp: &mut BigPicture, scope: (SteamId, Option<AppId>), topic: SupportTopic) {
    // A closing review owns the pending input, not the newly uncovered row.
    bp.focus.take_press();
    bp.focus.redirect_direction(support_key(scope, topic.row()));
}

fn support_review_login_current(review: SupportReview, login_epoch: u64) -> bool {
    login_epoch != 0 && review.login_epoch == login_epoch
}

fn restore_unlatched_review(
    bp: &mut BigPicture,
    review: SupportReview,
    scope: (SteamId, Option<AppId>),
    login_epoch: u64,
    frame: u64,
    page_active: bool,
    opener_present: bool,
) -> bool {
    if !page_active || bp.support_pending.is_some() || bp.page() != Page::Support(scope.0, scope.1)
        || review.scope != scope || review.visit != bp.page_focus_epoch
        || !frame.checked_sub(review.last_seen).is_some_and(|age| age <= 1)
    {
        return false;
    }
    let owns_focus = ["cancel", "open"].into_iter().any(|row| bp.focus.current == Some(support_key(scope, row)))
        || (review.topic == SupportTopic::General && bp.focus.current == Some(support_key(scope, "copy")));
    if owns_focus {
        if opener_present && support_review_login_current(review, login_epoch) {
            restore_focus_after_consent(bp, scope, review.topic);
        } else {
            // Offline, entering a game or a replaced login revokes the old
            // consent. Even the same account/app cannot restore its former
            // opener or scroll receipt. Reveal safe Back, consuming its input.
            bp.focus.take_press();
            bp.focus.redirect_direction(support_key(scope, "back"));
        }
    }
    owns_focus
}

fn steam_row_colors(focused: bool) -> (Color32, Color32, Color32, Color32, Color32) {
    if focused {
        (
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
            SpPalette::GREYNEUTRAL_6,
            SpPalette::FOCUS_BG,
            SpPalette::FOCUS_INK,
        )
    } else {
        (
            SpPalette::GREYNEUTRAL_6,
            SpPalette::HIGH_EMPHASIS,
            SpPalette::GREYNEUTRAL_11,
            SpPalette::GREYNEUTRAL_8,
            SpPalette::BLUE_8,
        )
    }
}

fn suppress_outer_ring_if_steam(bp: &mut BigPicture, steam_skin: bool, focused: bool) {
    if steam_skin && focused {
        bp.focus.hide_ring();
    }
}

struct SupportRowLayout {
    label: std::sync::Arc<egui::Galley>,
    badge: Option<std::sync::Arc<egui::Galley>>,
    stacked: bool,
    label_x: f32,
    right_pad: f32,
    stack_gap: f32,
    icon_scale: f32,
    height: f32,
}

impl SupportRowLayout {
    fn content_height(&self) -> f32 {
        let lh = self.label.size().y;
        let bh = self.badge.as_ref().map_or(0.0, |g| g.size().y);
        if self.stacked {
            lh + self.stack_gap + bh
        } else {
            lh.max(bh)
        }
    }
}

fn layout_support_row(
    p: &egui::Painter,
    width: f32,
    scale: f32,
    viewport_h: f32,
    label: &str,
    badge: &str,
) -> SupportRowLayout {
    // Retain the usual icon and gutters except on the narrow layout. The
    // disclosure and main label share a single real action and scroll target.
    let decor = scale.min(width / 140.0);
    let label_x = 48.0 * decor;
    let right_pad = 16.0 * decor;
    let stack_gap = 2.0 * decor;
    let text_w = (width - label_x - right_pad).max(1.0);
    let fit_height = (viewport_h.is_finite() && viewport_h >= paint::MIN_HIT_TARGET_PX)
        .then_some((viewport_h - 2.0).max(paint::MIN_HIT_TARGET_PX));
    let preferred = paint::row_height(62.0, scale);
    let min_height = fit_height.map_or(preferred, |h| preferred.min(h));
    let layout = |ratio: f32| {
        let font = |base: f32| w::font_semibold((base * scale * ratio).max(14.0).min(base * scale));
        let label_font = font(18.0);
        let badge_font = font(15.0);
        let ink = Color32::PLACEHOLDER;
        let natural_label = p.layout_no_wrap(label.to_owned(), label_font.clone(), ink);
        let natural_badge = (!badge.is_empty())
            .then(|| p.layout_no_wrap(badge.to_owned(), badge_font.clone(), ink));
        let stacked = natural_badge
            .as_ref()
            .is_some_and(|b| natural_label.size().x + b.size().x + 28.0 * decor > text_w);
        let label = if natural_label.size().x > text_w {
            p.layout(label.to_owned(), label_font, ink, text_w)
        } else {
            natural_label
        };
        let badge = natural_badge.map(|g| {
            if g.size().x > text_w {
                p.layout(badge.to_owned(), badge_font, ink, text_w)
            } else {
                g
            }
        });
        let mut row = SupportRowLayout {
            label,
            badge,
            stacked,
            label_x,
            right_pad,
            stack_gap,
            icon_scale: decor,
            height: min_height,
        };
        row.height = min_height.max(row.content_height() + 10.0 * decor);
        row
    };
    let mut row = layout(1.0);
    if let Some(fit) = fit_height
        && row.height > fit
    {
        // Fit against the whole viewport, never the visible slice as a row
        // scrolls. Keep the font floor; if it still cannot fit, do not weaken
        // the "fully visible before dispatch" rule for Open or Copy.
        for ratio in [0.9, 0.8, 0.7, 0.6, 0.0] {
            row = layout(ratio);
            if row.height <= fit {
                break;
            }
        }
    }
    row
}

fn support_hit(focus: &mut super::super::focus::Focus, ui: &Ui, id: Id, rect: Rect) -> Hit {
    // A scrolled-off row still participates in controller navigation. A
    // clipped browser/copy action can only reveal itself, never dispatch.
    let full = rect.is_positive()
        && rect.is_finite()
        && ui.clip_rect().contains_rect(rect)
        && ui.is_visible()
        && !ui.is_sizing_pass()
        && !ui.ctx().will_discard();
    let mut hit = focus.item(
        ui,
        id,
        rect,
        if full { ui.clip_rect() } else { Rect::NOTHING },
        Place::Page,
    );
    hit.activated &= full;
    hit
}

fn support_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    y: &mut f32,
    icon: &str,
    label: &str,
    badge: &str,
) -> Hit {
    let s = f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let gap = (12.0 * s).max(8.0);
    if !f.is_steam_skin() {
        let rect = Rect::from_min_size(pos2(left, *y), vec2(width, paint::row_height(62.0, s)));
        *y = rect.bottom() + gap;
        return compact_row(bp, ui, f, id, rect, icon, label, badge);
    }
    let layout = layout_support_row(
        ui.painter(),
        width,
        s,
        ui.clip_rect().height(),
        label,
        badge,
    );
    let rect = Rect::from_min_size(pos2(left, *y), vec2(width, layout.height));
    *y = rect.bottom() + gap;
    let hit = support_hit(&mut bp.focus, ui, id, rect);
    suppress_outer_ring_if_steam(bp, true, hit.focused);
    let visible = rect.intersect(ui.clip_rect());
    if !visible.is_positive() {
        return hit;
    }
    let p = ui.painter().with_clip_rect(visible);
    let r = paint::radius(2.0 * s);
    let (fill, ink, sub_ink, border, icon_color) = steam_row_colors(hit.focused);
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    let icon_s = layout.icon_scale;
    p.text(
        pos2(rect.left() + 18.0 * icon_s, rect.center().y),
        Align2::LEFT_CENTER,
        icon,
        w::font((19.0 * icon_s).min(rect.height() * 0.75)),
        icon_color,
    );
    let x = rect.left() + layout.label_x;
    let cy = rect.center().y;
    let paint_text = |at: Pos2, g: &std::sync::Arc<egui::Galley>, color| {
        p.galley(at - g.rect.min.to_vec2(), g.clone(), color);
    };
    if layout.stacked {
        let top = cy - layout.content_height() * 0.5;
        paint_text(pos2(x, top), &layout.label, ink);
        if let Some(badge) = &layout.badge {
            paint_text(
                pos2(x, top + layout.label.size().y + layout.stack_gap),
                badge,
                sub_ink,
            );
        }
    } else {
        paint_text(
            pos2(x, cy - layout.label.size().y * 0.5),
            &layout.label,
            ink,
        );
        if let Some(badge) = &layout.badge {
            paint_text(
                pos2(
                    rect.right() - layout.right_pad - badge.size().x,
                    cy - badge.size().y * 0.5,
                ),
                badge,
                sub_ink,
            );
        }
    }
    hit
}

fn visibility(value: Visibility) -> &'static str {
    match value {
        Visibility::Public => t!("Public"),
        Visibility::FriendsOnly => t!("Friends only"),
        Visibility::Private => t!("Private"),
        Visibility::Unknown => t!("Unknown"),
    }
}

fn local_text(p: &egui::Painter, pos: Pos2, width: f32, scale: f32, color: Color32, text: &str) -> Rect {
    paint::wrapped(p, pos, text, w::font(21.0 * scale), color, width, usize::MAX)
}

fn in_game_page(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32,
    scope: (SteamId, Option<AppId>), active: bool, route_id: Id,
) -> f32 {
    let visit = bp.page_focus_epoch;
    let state = &f.app.state;
    let mut route = detail::GameVisit::observe(ui.data(|d| d.get_temp(route_id)), visit, state, scope.0, scope.1);
    let key = |tag| support_key(scope, tag);
    let back = key("ingame-back");
    let details = key("ingame-details");
    let close = key("ingame-details-back");
    let mut y = top + 18.0 * f.s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let ink = if f.is_steam_skin() { SpPalette::GREYNEUTRAL_12 } else { f.t.text };
    let line = |y: &mut f32, text: &str| {
        *y = local_text(ui.painter(), pos2(left, *y), width, f.s, ink, text).bottom() + 14.0 * f.s;
    };
    let can_act = active && !bp.focus.moved && ui.ctx().current_pass_index() == 0;

    let closing = matches!(bp.support_local_detail_back,
        Some((bound, epoch, true)) if bound == scope && epoch == visit);
    bp.support_local_detail_back = None;
    if route.app().is_some() && route.details && closing {
        route.details = false;
        restore_local_game_focus(bp, active, details);
    }

    heading(ui, f, &mut y, if route.details { t!("Details") } else { t!("Help with a game") });
    let Some(app) = route.app() else {
        // Never retarget a stale support page to the game that replaced it.
        // Drop the old nested Back latch before offering a real page Back.
        if [details, close].contains(&bp.focus.current.unwrap_or(back)) {
            restore_local_game_focus(bp, active, back);
        }
        bp.preferred = Some(back);
        let (pressed, _) = detail::control(bp, ui, f, back, &mut y, icons::CARET_LEFT, t!("Back"));
        line(&mut y, t!("Unavailable"));
        ui.data_mut(|d| d.insert_temp(route_id, route));
        if pressed && can_act && !bp.focus.moved {
            bp.back(f.now);
        }
        return y - top + 20.0 * f.s;
    };

    // Keep the short action/recovery row before the potentially long title.
    // The name is resolved only after the exact current game is established.
    let shown_details = route.details;
    let back_row = if shown_details { close } else { back };
    bp.preferred = Some(back_row);
    let (pressed, _) = detail::control(
        bp, ui, f, back_row, &mut y, icons::CARET_LEFT,
        if shown_details { t!("Close") } else { t!("Back") },
    );
    if pressed && can_act && !bp.focus.moved {
        if route.details {
            bp.support_local_detail_back = Some((scope, visit, true));
            detail::restore_local_focus(bp, details);
            ui.ctx().request_repaint();
        } else {
            bp.back(f.now);
            return 0.0;
        }
    } else if route.details && active {
        bp.support_local_detail_back = Some((scope, visit, false));
    }
    let name = crate::builtin::support_game_label(app, state.app_name(app),
        f.app.local.games.iter().filter(|g| g.app_id == app).map(|g| g.name.as_str()));
    if !route.details {
        let (pressed, _) = detail::control(bp, ui, f, details, &mut y, icons::INFO, t!("Details"));
        if pressed && can_act && !bp.focus.moved && !closing {
            route.details = true;
            bp.support_local_detail_back = Some((scope, visit, false));
            detail::restore_local_focus(bp, close);
            ui.ctx().request_repaint();
        }
    }

    line(&mut y, &name);
    if !state.online() {
        line(&mut y, t!("You're offline"));
    }
    if shown_details {
        // Do not start a folder probe in game or replay a previous launch
        // failure after this game is already running.
        let mut local = f.app.local.games.iter().filter(|g| g.app_id == app);
        let install = local.next().filter(|_| local.next().is_none()).map(|g| g.state);
        if let Some(status) = install.filter(|v| *v != InstallState::Unknown) {
            line(&mut y, &format!("{} 路 {}", t!("Installed files"), i18n::tr_dyn(status.label())));
            if matches!(status, InstallState::Downloading | InstallState::UpdateRequired) {
                line(&mut y, advice(Some(status), None));
            }
        } else {
            line(&mut y, t!("No results"));
        }
    } else {
        line(&mut y, t!("In game"));
        line(&mut y, &format!("{} 路 {}", t!("Steam Support"), t!("Available in the launcher")));
    }
    ui.data_mut(|d| d.insert_temp(route_id, route));
    y - top + 20.0 * f.s
}

fn restore_local_game_focus(bp: &mut BigPicture, active: bool, id: Id) {
    if active {
        detail::restore_local_focus(bp, id);
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, owner: SteamId, app: Option<AppId>) -> f32 {
    let state = &f.app.state;
    let route_id = Id::unique("support-ingame-visit");
    let review_id = Id::unique("support-review-topic");
    let detail_id = Id::unique("support-local-detail");
    if f.app.demo || super::super::identity::viewer(state) != Some(owner) || app == Some(0) {
        bp.support_pending = None;
        bp.support_local_detail_back = None;
        ui.data_mut(|d| {
            d.remove::<SupportReview>(review_id);
            d.remove::<detail::OpenPanel>(detail_id);
        });
        bp.back(f.now);
        return 0.0;
    }
    super::paint_steam_viewport_bg(ui, f, top);
    let online = state.online();
    let login_epoch = state.launch_epoch;
    let page_active = !f.app.exiting
        && bp.active
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx());
    let scope = (owner, app);
    if bp.in_game() && app.is_some() {
        bp.support_pending = None;
        ui.data_mut(|d| {
            d.remove::<SupportReview>(review_id);
            d.remove::<detail::OpenPanel>(detail_id);
        });
        return in_game_page(bp, ui, f, top, scope, page_active, route_id);
    }
    // A closed drawer must not carry its nested Back latch into a launcher page.
    if ui.data(|d| d.get_temp::<detail::GameVisit>(route_id))
        .is_some_and(|route| route.belongs_to(bp.page_focus_epoch))
    {
        bp.support_local_detail_back = None;
        ui.data_mut(|d| d.remove::<detail::GameVisit>(route_id));
    }
    let opener_present = online && login_epoch != 0 && !bp.in_game();
    let allow = opener_present && page_active;
    let frame = ui.ctx().cumulative_frame_nr();
    if !allow || !matches!(bp.support_pending, Some((target, first)) if target == scope && first <= frame) {
        bp.support_pending = None;
    }
    let topic = app.map(|id| crate::builtin::support_game_label(id, state.app_name(id),
        f.app.local.games.iter().filter(|g| g.app_id == id).map(|g| g.name.as_str())));
    let s = f.s;
    let mut y = top + 18.0 * s;
    let left = f.view.left() + f.pad;
    let width = (f.view.width() - 2.0 * f.pad).max(1.0);
    let line = |y: &mut f32, text: &str| {
        let color = if f.is_steam_skin() {
            SpPalette::GREYNEUTRAL_12
        } else {
            f.t.text
        };
        let r = local_text(ui.painter(), pos2(left, *y), width, s, color, text);
        *y = r.bottom() + 14.0 * s;
    };
    let key = |tag: &'static str| support_key(scope, tag);
    let saved_detail = ui.data(|d| d.get_temp::<detail::OpenPanel>(detail_id));
    let active_detail = page_active && !bp.in_game() && bp.support_pending.is_none()
        && app.is_some() && !app.is_some_and(|id| state.playing == Some(id) || state.launching == Some(id));
    if !active_detail || saved_detail.is_none() {
        bp.support_local_detail_back = None;
        ui.data_mut(|d| d.remove::<detail::OpenPanel>(detail_id));
    }
    // Global B clears the latch before this page draws. Consume its UI-only
    // record once to restore the real opener and let the host reveal that row.
    // This record alone cannot authorize Open or Copy.
    let review = ui.data(|d| d.get_temp::<SupportReview>(review_id));
    if review.is_some_and(|r| !support_review_login_current(r, login_epoch)) {
        bp.support_pending = None;
    }
    let mut returning = None;
    if bp.support_pending.is_none() && let Some(closed) = review {
        ui.data_mut(|d| d.remove::<SupportReview>(review_id));
        if restore_unlatched_review(bp, closed, scope, login_epoch, frame, page_active, opener_present) {
            if f.is_steam_skin() {
                // A release or hover from review must not replace the source
                // while the underlying page is being painted again.
                bp.focus.suppress_drawer_pointer();
                if opener_present && support_review_login_current(closed, login_epoch) {
                    returning = closed.opener_fraction.map(|fraction| (closed.topic, fraction));
                }
            }
            ui.ctx().request_repaint();
        }
    }
    if let Some((_, first)) = bp.support_pending {
        let Some(mut review) = review.filter(|r| r.scope == scope && r.armed == first
            && r.visit == bp.page_focus_epoch && support_review_login_current(*r, login_epoch)) else {
            bp.support_pending = None;
            ui.data_mut(|d| d.remove::<SupportReview>(review_id));
            ui.ctx().request_repaint();
            return 0.0;
        };
        let kind = review.topic;
        let shown = *review.shown.get_or_insert(frame);
        review.last_seen = frame;
        ui.data_mut(|d| d.insert_temp(review_id, review));
        heading(ui, f, &mut y, if kind == SupportTopic::Refund { kind.title() } else { t!("Open in browser") });
        line(
            &mut y,
            t!(
                "This opens Steam Support in your external browser. Check which account is signed in there. Aurora will not submit a request."
            ),
        );
        let Some(url) = kind.url(app) else {
            bp.support_pending = None;
            ui.data_mut(|d| d.remove::<SupportReview>(review_id));
            return 0.0;
        };
        line(&mut y, topic.as_deref().unwrap_or_else(|| t!("Privacy and security")));
        line(&mut y, &url);
        bp.preferred = Some(key("cancel"));
        let cancel = support_row(
            bp,
            ui,
            f,
            key("cancel"),
            &mut y,
            EntryKind::Local.icon(icons::CARET_LEFT),
            t!("Cancel"),
            EntryKind::Local.badge(t!("Aurora")),
        )
        .activated;
        let open = support_row(
            bp,
            ui,
            f,
            key("open"),
            &mut y,
            EntryKind::ExternalWeb.icon(icons::INFO),
            t!("Open in browser"),
            EntryKind::ExternalWeb.badge(""),
        )
        .activated;
        let copy = kind == SupportTopic::General && support_row(
            bp,
            ui,
            f,
            key("copy"),
            &mut y,
            EntryKind::Local.icon(icons::COPY),
            t!("Copy link"),
            EntryKind::Local.badge(t!("Aurora")),
        )
        .activated;
        let settled = !bp.focus.moved && ui.ctx().current_pass_index() == 0;
        if let Some(action) = review_action(shown, frame, settled, cancel, open, copy) {
            bp.support_pending = None;
            bp.focus.take_press();
            // The source row is not registered in this review pass. Retain
            // the focus-only receipt until the underlying page paints again.
            match action {
                ReviewAction::Open => { crate::links::open_support(ui.ctx(), &url); }
                ReviewAction::Copy => ui.ctx().copy_text(url),
                ReviewAction::Cancel => {}
            }
            ui.ctx().request_repaint();
        }
        return y - top + 20.0 * s;
    }

    heading(
        ui,
        f,
        &mut y,
        if app.is_some() {
            t!("Help with a game")
        } else {
            t!("Privacy and security")
        },
    );
    bp.preferred = Some(key("back"));
    let can_act = page_active && !bp.focus.moved && ui.ctx().current_pass_index() == 0;
    if support_row(
        bp,
        ui,
        f,
        key("back"),
        &mut y,
        EntryKind::Local.icon(icons::CARET_LEFT),
        t!("Back"),
        EntryKind::Local.badge(t!("Aurora")),
    )
    .activated
        && can_act
    {
        bp.back(f.now);
        return 0.0;
    }
    // A read-only explanation, not a promise that a purchase is eligible.
    // Keep it before installation advice and never dispatch a financial action.
    line(&mut y, t!("For refunds or order cancellations, check the purchase in Steam Support. Aurora cannot submit or verify a request."));
    if !online {
        line(&mut y, t!("You're offline"));
    }
    let mut local_action = None;
    if let Some(id) = app {
        let mut games = f.app.local.games.iter().filter(|g| g.app_id == id);
        let game = games.next().filter(|_| games.next().is_none());
        let install = game.map(|g| g.state);
        let found = if !bp.in_game() && install.is_some_and(complete_manifest) {
            check_folders(ui, f.app).ready.get().map(|rows| rows.contains_key(&id))
        } else {
            None
        };
        let label = install
            .filter(|v| *v != InstallState::Unknown)
            .map(|v| i18n::tr_dyn(v.label()))
            .unwrap_or_else(|| t!("Unknown").into());
        let install_issue = detail::InstallIssue::project(install, found);
        let failure = detail::launch_failure(state, owner, id);
        let panel = detail::Panel {
            scope, epoch: login_epoch, visit: bp.page_focus_epoch,
            install: install_issue, failure: failure.map(|(scope, _)| scope),
        };
        let route = bp.support_local_detail_back.filter(|(owner, visit, _)| {
            *owner == scope && *visit == bp.page_focus_epoch
        });
        let current_detail = saved_detail
            .filter(|saved| route.is_some() && saved.current(panel, active_detail, frame));
        let back_requested = route.is_some_and(|(_, _, closing)| closing);
        let returning_local = current_detail.filter(|_| back_requested);
        let opened = current_detail.is_some() && !back_requested;
        if !opened {
            bp.support_local_detail_back = None;
        }
        if !opened && let Some(label) = &topic {
            line(&mut y, label);
        }
        line(&mut y, &format!("{} · {label}", t!("Installed files")));
        if state.playing == Some(id) {
            line(&mut y, t!("In game"));
        } else if state.launching == Some(id) {
            line(&mut y, t!("Launching…"));
        } else {

            if saved_detail.is_some() && !opened {
                ui.data_mut(|d| d.remove::<detail::OpenPanel>(detail_id));
                if returning_local.is_some() {
                    detail::restore_local_focus(bp, key("local-details"));
                } else if page_active && bp.focus.current == Some(key("local-details-back")) {
                    detail::restore_local_focus(bp, key("back"));
                }
            }
            if let Some(mut saved) = current_detail.filter(|_| opened) {
                saved.last_seen = frame;
                if let Some((_, raw)) = failure {
                    line(&mut y, t!("Launch failed"));
                    if let Some(advice) = detail::launch_advice(raw) {
                        line(&mut y, advice);
                    }
                }
                if let Some(issue) = install_issue {
                    line(&mut y, issue.advice());
                }
                // Both real B and the painted Close return through the same
                // parent paint; no browser handoff or other action is armed.
                let (close, _) = detail::control(bp, ui, f, key("local-details-back"), &mut y,
                    icons::CARET_LEFT, t!("Close"));
                if close && can_act {
                    bp.support_local_detail_back = Some((scope, bp.page_focus_epoch, true));
                    bp.focus.take_press();
                    bp.focus.suppress_drawer_pointer();
                    ui.ctx().request_repaint();
                } else {
                    bp.support_local_detail_back = Some((scope, bp.page_focus_epoch, false));
                }
                ui.data_mut(|d| d.insert_temp(detail_id, saved));
                return y - top + 20.0 * s;
            }
            line(&mut y, advice(install, found));
            if !bp.in_game() && install.is_some_and(complete_manifest) && found.is_none() {
                line(&mut y, t!("Scanning…"));
            }
            if active_detail && (install_issue.is_some() || failure.is_some()) {
                let opener = key("local-details");
                let (pressed, row) =
                    detail::control(bp, ui, f, opener, &mut y, icons::INFO, t!("Details"));
                if let Some(saved) = returning_local {
                    if let Some(fraction) = saved.opener_fraction
                        && restore_opener_placement(bp, opener, ui.clip_rect(), f.view.top() - top, fraction)
                    {
                        ui.ctx().request_repaint();
                    }
                } else if pressed && can_act {
                    let saved = detail::OpenPanel {
                        panel,
                        opener_fraction: support_opener_fraction(row, ui.clip_rect()),
                        last_seen: frame,
                    };
                    ui.data_mut(|d| d.insert_temp(detail_id, saved));
                    bp.support_local_detail_back = Some((scope, bp.page_focus_epoch, false));
                    bp.focus.take_press();
                    ui.ctx().request_repaint();
                    return y - top + 20.0 * s;
                }
            }
            if detail::can_recheck(install, found, bp.in_game()) {
                let (recheck, _) = detail::control(bp, ui, f, key("local-recheck"), &mut y,
                    icons::INFO, t!("Recheck install folders"));
                if recheck && can_act && returning_local.is_none() {
                    // Use Library's existing local-only scope and fresh
                    // result cell. An older worker cannot overwrite it.
                    ui.ctx().data_mut(|d| d.remove::<FolderCheck>(Id::unique("bp-lib-folders")));
                    detail::restore_local_focus(bp, key("back"));
                    ui.ctx().request_repaint();
                }
            }
            let soundtrack = is_soundtrack_app(state, &f.app.local, id);
            local_action = local_game_action(id, install, found, soundtrack, bp.in_game());
        }
    } else {
        line(&mut y, t!("Last known settings. Unknown does not mean disabled."));
        let ask = f.app.shared_flags().lock().ok().map(|flags| flags.ask_account);
        let ask = match ask {
            Some(true) => t!("On"),
            Some(false) => t!("Off"),
            None => t!("Unknown"),
        };
        line(&mut y, &format!("{} · {ask}", t!("Ask which account to use")));
        if online {
            let profile = state.profiles.get(&owner).map(|p| p.visibility).unwrap_or_default();
            line(&mut y, &format!("{} · {}", t!("My profile"), visibility(profile)));
            // The protocol maps an absent optional flag to false.
            let guard = if matches!(&state.account_security, Some(Ok(data)) if data.steam_guard) {
                t!("Enabled")
            } else {
                t!("Unknown")
            };
            line(&mut y, &format!("{} · {guard}", t!("Steam Guard")));
        }
    }
    if let Some(action) = local_action {
        let (tag, icon, label) = match action {
            LocalAction::Downloads => ("local-downloads", icons::DOWNLOAD, t!("Open Downloads")),
            LocalAction::Manage(_) => ("local-manage", icons::GEAR, t!("Manage")),
        };
        let hit = support_row(
            bp,
            ui,
            f,
            key(tag),
            &mut y,
            EntryKind::Local.icon(icon),
            label,
            EntryKind::Local.badge(t!("Aurora")),
        );
        if hit.activated && can_act {
            open_local_action(bp, action, f.now);
            return 0.0;
        }
    }
    if online && bp.in_game() {
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Available in the launcher")));
    } else if opener_present {
        for kind in [SupportTopic::General, SupportTopic::Refund] {
            let request = support_row(bp, ui, f, key(kind.row()), &mut y,
                EntryKind::ExternalWeb.icon(icons::INFO), kind.title(), EntryKind::ExternalWeb.badge(""));
            if request.activated && allow && can_act {
                let review = SupportReview {
                    scope,
                    login_epoch,
                    visit: bp.page_focus_epoch,
                    armed: frame,
                    topic: kind,
                    opener_fraction: match bp.focus.focused() {
                        Some((row, Place::Page)) if f.is_steam_skin() => {
                            support_opener_fraction(row, ui.clip_rect())
                        }
                        _ => None,
                    },
                    shown: None,
                    last_seen: frame,
                };
                ui.data_mut(|d| d.insert_temp(review_id, review));
                bp.support_pending = Some((scope, frame));
                bp.focus.current = Some(key("cancel"));
                bp.focus.by_pointer = false;
                bp.preferred = Some(key("cancel"));
                ui.ctx().request_repaint();
                break;
            }
        }
    } else if online {
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Unavailable")));
    }
    if let Some((kind, fraction)) = returning
        && restore_opener_placement(bp, key(kind.row()), ui.clip_rect(), f.view.top() - top, fraction)
    {
        ui.ctx().request_repaint();
    }
    y - top + 20.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::input::Press;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w51_support_requires_full_row_before_open_or_copy() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut focus = super::super::super::focus::Focus::default();
        let id = support_key((7, Some(42)), "open");
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 300.0));
        for (y, expected) in [(280.0, false), (340.0, false), (100.0, true)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                focus.current = Some(id);
                focus.begin(ui, None, true);
                let rect = Rect::from_min_size(pos2(40.0, y), vec2(400.0, 93.0));
                let hit = support_hit(&mut focus, ui, id, rect);
                assert!(hit.focused);
                assert_eq!(hit.activated, expected);
                assert_eq!(focus.focused(), Some((rect, Place::Page)));
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w52_support_long_disclosure_stays_whole_and_short_back_reveals() {
        use super::super::super::focus::Scroller;

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 420.0));
        let clip = Rect::from_min_size(pos2(40.0, 70.0), vec2(220.0, 66.0));
        let id = support_key((7, Some(42)), "back");
        let mut focus = super::super::super::focus::Focus::default();
        focus.current = Some(id);
        let scale = 2.25;
        assert!(paint::row_height(62.0, scale) > clip.height());
        let mut draw_back = |textures: &mut FrameTextures, top| {
            let mut pressed = false;
            let mut rect = Rect::NOTHING;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    focused: true,
                    ..Default::default()
                },
                |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                    child.set_clip_rect(clip);
                    let p = child.painter();
                    let layout =
                        layout_support_row(p, clip.width(), scale, clip.height(), "Back", "Aurora");
                    assert!(layout.height >= paint::MIN_HIT_TARGET_PX);
                    assert!(layout.height <= clip.height());
                    rect = Rect::from_min_size(
                        pos2(clip.left(), top),
                        vec2(clip.width(), layout.height),
                    );
                    focus.begin(&child, None, true);
                    let hit = support_hit(&mut focus, &child, id, rect);
                    assert!(hit.focused);
                    pressed = hit.activated;
                    focus.end(&[id], id);
                },
            );
            textures.finish(&mut output);
            (rect, pressed)
        };
        let hidden_top = clip.top() + 100.0;
        let (hidden, pressed) = draw_back(&mut textures, hidden_top);
        assert!(!pressed);
        let mut scroll = Scroller::default();
        scroll.reveal(
            hidden.top() - clip.top(),
            hidden.bottom() - clip.top(),
            clip.height(),
            0.0,
        );
        let (visible, pressed) = draw_back(&mut textures, hidden_top - scroll.target);
        assert!(clip.contains_rect(visible));
        assert!(pressed);
        assert_eq!(visible.height(), hidden.height());

        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            for (title, disclosure) in [
                ("Open in browser", "Opens in your browser"),
                ("打开浏览器", "在外部浏览器中打开"),
                ("Consulter l’assistance", "S’ouvre dans votre navigateur"),
            ] {
                let width = 220.0;
                let layout = layout_support_row(p, width, scale, 140.0, title, disclosure);
                assert!(layout.stacked);
                let badge = layout.badge.as_ref().unwrap();
                let text_width = width - layout.label_x - layout.right_pad;
                assert_eq!(layout.label.text(), title);
                assert_eq!(badge.text(), disclosure);
                assert!(!layout.label.elided && !badge.elided);
                assert!(layout.label.size().x <= text_width + 1.0);
                assert!(badge.size().x <= text_width + 1.0);
                assert!(layout.content_height() <= layout.height && layout.height <= 140.0);
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_support_review_restores_exact_opener_placement_after_reflow() {
        let rect = |top, height| Rect::from_min_size(pos2(40.0, top), vec2(220.0, height));
        let clip = rect(100.0, 240.0);
        let original = rect(226.0, 72.0);
        let fraction = support_opener_fraction(original, clip).unwrap();
        assert_eq!(fraction, 0.75);

        // Review was scrolled independently. Convert the new screen-space
        // rect using that exact paint offset, not the remembered parent pixels.
        let from_review = 540.0;
        let after_review = original.translate(vec2(0.0, 400.0 - from_review));
        assert_eq!(support_return_target(after_review, clip, from_review, fraction), Some(400.0));

        // Reflowed long text adds height to earlier content and the opener.
        let narrow_clip = rect(120.0, 180.0);
        let taller = rect(270.0, 96.0);
        let target = support_return_target(taller, narrow_clip, from_review, fraction).unwrap();
        let revealed = taller.translate(vec2(0.0, from_review - target));
        assert!(narrow_clip.contains_rect(revealed));
        assert_eq!(revealed.top() - narrow_clip.top(), 63.0);
        assert_eq!(support_opener_fraction(rect(90.0, 72.0), clip), None);
        assert_eq!(support_opener_fraction(Rect::NOTHING, clip), None);
        assert_eq!(support_return_target(taller, narrow_clip, f32::NAN, fraction), None);
    }

    #[test]
    fn refund_review_requires_a_later_frame_and_only_one_deliberate_action() {
        assert_eq!(review_action(4, 4, true, false, true, false), None);
        assert_eq!(review_action(4, 5, false, false, true, false), None);
        assert_eq!(review_action(4, 5, true, true, true, false), Some(ReviewAction::Cancel));
        assert_eq!(review_action(4, 5, true, false, true, true), Some(ReviewAction::Cancel));
        assert_eq!(review_action(4, 5, true, false, true, false), Some(ReviewAction::Open));
    }

    #[test]
    fn support_urls_only_take_numeric_games_or_the_account_topic() {
        assert_eq!(SupportTopic::Refund.url(Some(42)).as_deref(),
            Some("https://help.steampowered.com/en/wizard/HelpWithPurchase"));
        assert_ne!(SupportTopic::General.row(), SupportTopic::Refund.row());
        assert_eq!(destination(Some(0)), None);
        assert_eq!(
            destination(Some(12)).as_deref(),
            Some("https://help.steampowered.com/en/wizard/HelpWithGame/?appid=12")
        );
        assert_eq!(
            destination(None).as_deref(),
            Some("https://help.steampowered.com/en/wizard/HelpWithAccount")
        );
    }

    #[test]
    fn back_revokes_browser_permission_before_leaving_support() {
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Support(7, Some(42)));
        bp.support_pending = Some(((7, Some(42)), 10));
        bp.back(1.0);
        assert!(bp.support_pending.is_none());
        assert_eq!(bp.page(), Page::Support(7, Some(42)));
        bp.support_pending = Some(((7, Some(42)), 11));
        bp.open_menu(2.0);
        assert!(bp.support_pending.is_none());
    }

    #[test]
    fn global_back_restores_the_exact_support_opener_for_viewport_reveal() {
        let scope = (7, Some(42));
        for (topic, row) in [(SupportTopic::General, "copy"), (SupportTopic::Refund, "open")] {
            let mut bp = BigPicture::default();
            bp.open(Page::Game(42), 1.0);
            bp.open(Page::Support(scope.0, scope.1), 2.0);
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 640.0));
            let bounds = Rect::from_min_size(pos2(40.0, 180.0), vec2(500.0, 62.0));
            let opener = support_key(scope, topic.row());
            let consent = support_key(scope, row);
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut armed = None;
            let mut source = ctx.run_ui(input.clone(), |ui| {
                bp.focus.current = Some(opener);
                bp.focus.by_pointer = false;
                bp.focus.begin(ui, None, false);
                let clip = screen.intersect(ui.clip_rect());
                assert!(bounds.intersect(clip).is_positive());
                assert!(!bp.focus.item(ui, opener, bounds, clip, Place::Page).activated);
                armed = Some(ui.ctx().cumulative_frame_nr());
            });
            textures.finish(&mut source);
            let armed = armed.unwrap();
            bp.support_pending = Some((scope, armed));
            let mut review = None;
            let mut visible = ctx.run_ui(input.clone(), |ui| {
                let shown = ui.ctx().cumulative_frame_nr();
                assert!(shown > armed);
                review = Some(SupportReview {
                    scope, login_epoch: 9, visit: bp.page_focus_epoch, armed, topic, opener_fraction: None,
                    shown: Some(shown), last_seen: shown,
                });
                bp.focus.current = Some(consent);
                bp.focus.by_pointer = false;
                bp.focus.begin(ui, None, false);
                let clip = screen.intersect(ui.clip_rect());
                assert!(bounds.intersect(clip).is_positive());
                assert!(!bp.focus.item(ui, consent, bounds, clip, Place::Page).activated);
            });
            textures.finish(&mut visible);
            let review = review.unwrap();
            let mut close_input = input.clone();
            close_input.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None,
                pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
            let mut closed = ctx.run_ui(close_input, |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                assert_eq!(frame.checked_sub(review.last_seen), Some(1));
                let press = crate::bigpicture::input::keyboard(ui.ctx(), false).contains(&Press::A);
                assert!(press);
                bp.focus.begin(ui, None, press);
                // The prior visible review owns a real controller press.
                // Global Back must revoke it before the opener is revealed.
                assert!(bp.focus.controller_press_on(consent));
                bp.back(3.0);
                assert_eq!(bp.page(), Page::Support(scope.0, scope.1));
                assert!(bp.support_pending.is_none());
                assert!(restore_unlatched_review(&mut bp, review, scope, 9, frame, true, true));
                assert_eq!(bp.focus.current, Some(opener));
                assert!(bp.focus.moved);
                assert!(!bp.focus.controller_press_on(opener));
                assert!(!restore_unlatched_review(&mut bp, review, scope, 9, frame, true, true));
                let clip = screen.intersect(ui.clip_rect());
                let from_review = 200.0;
                bp.scroller("page").pos = from_review;
                let source_place = support_opener_fraction(bounds, clip).unwrap();
                assert!(!restore_opener_placement(&mut bp, opener, clip, from_review, source_place));
                let shifted = bounds.translate(vec2(0.0, -40.0));
                assert!(!bp.focus.item(ui, opener, shifted, clip, Place::Page).activated);
                assert!(restore_opener_placement(&mut bp, opener, clip, from_review, source_place));
                assert_eq!(bp.focus.current, Some(opener));
                assert!((bp.scroller("page").target - 160.0).abs() < 0.01);
                assert_eq!(bp.scroller("page").pos, from_review);
            });
            textures.finish(&mut closed);
            let mut back_input = input;
            back_input.events.extend([
                egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: false, repeat: false,
                    modifiers: egui::Modifiers::NONE },
                egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
                    modifiers: egui::Modifiers::NONE },
            ]);
            let mut back = ctx.run_ui(back_input, |ui| {
                assert_eq!(crate::bigpicture::input::keyboard(ui.ctx(), false), vec![Press::B]);
                bp.back(4.0);
                assert_eq!(bp.page(), Page::Game(42));
            });
            textures.finish(&mut back);
        }
    }

    #[test]
    fn closed_review_cannot_steal_focus_on_reopen_or_when_covered() {
        let scope = (7, None);
        let mut bp = BigPicture::default();
        bp.open(Page::Support(scope.0, scope.1), 1.0);
        let review = SupportReview {
            scope, login_epoch: 9, visit: bp.page_focus_epoch, armed: 10, topic: SupportTopic::General,
            opener_fraction: None, shown: Some(11), last_seen: 12,
        };
        let cancel = Some(support_key(scope, "cancel"));
        bp.focus.current = cancel;
        assert!(!restore_unlatched_review(&mut bp, review, scope, 9, 13, false, true));
        assert!(!restore_unlatched_review(&mut bp, review, scope, 9, 14, true, true));
        assert!(!restore_unlatched_review(&mut bp, review, (8, None), 9, 13, true, true));
        assert_eq!(bp.focus.current, cancel);
        bp.back(2.0);
        bp.open(Page::Support(scope.0, scope.1), 3.0);
        bp.focus.current = cancel;
        assert!(!restore_unlatched_review(&mut bp, review, scope, 9, 13, true, true));
        assert_eq!(bp.focus.current, cancel);
    }

    #[test]
    fn w52_support_same_owner_new_login_invalidates_review_and_old_scroll_focus() {
        let scope = (7, Some(42));
        let mut bp = BigPicture::default();
        bp.open(Page::Support(scope.0, scope.1), 1.0);
        let review = SupportReview {
            scope, login_epoch: 9, visit: bp.page_focus_epoch, armed: 10,
            topic: SupportTopic::General, opener_fraction: Some(0.75),
            shown: Some(11), last_seen: 12,
        };
        assert!(support_review_login_current(review, 9));
        assert!(!support_review_login_current(review, 0));
        assert!(!support_review_login_current(review, 10));
        let stale = support_key(scope, "open");
        let back = support_key(scope, "back");
        bp.focus.current = Some(stale);
        bp.scroller("page").target = 55.0;
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(750.0, 560.0));
        let bounds = Rect::from_min_size(pos2(40.0, 180.0), vec2(500.0, 62.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut initial = ctx.run_ui(input.clone(), |ui| {
            bp.focus.begin(ui, None, false);
            assert!(!bp.focus.item(ui, stale, bounds, ui.clip_rect(), Place::Page).activated);
        });
        textures.finish(&mut initial);
        let mut next = ctx.run_ui(input, |ui| {
            // Same app/page/owner and contiguous capture, but fresh epoch.
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(stale));
            assert!(restore_unlatched_review(&mut bp, review, scope, 10, 13, true, true));
            assert_eq!(bp.focus.current, Some(back));
            assert!(bp.focus.moved);
            assert!(!bp.focus.controller_press_on(back));
            assert_eq!(bp.scroller("page").target, 55.0); // old fractional placement not applied
            assert!(!bp.focus.item(ui, back, bounds, ui.clip_rect(), Place::Page).activated);
            assert!(!restore_unlatched_review(&mut bp, review, scope, 10, 13, true, true));
        });
        textures.finish(&mut next);
    }

    #[test]
    fn w52_support_focus_returns_to_back_when_offline_removes_browser_opener() {
        let scope = (7, Some(42));
        let mut bp = BigPicture::default();
        bp.open(Page::Support(scope.0, scope.1), 1.0);
        let review = SupportReview {
            scope, login_epoch: 9, visit: bp.page_focus_epoch, armed: 10, topic: SupportTopic::Refund,
            opener_fraction: None, shown: Some(11), last_seen: 12,
        };
        let review_row = support_key(scope, "open");
        let back = support_key(scope, "back");
        bp.focus.current = Some(review_row);
        assert!(!restore_unlatched_review(&mut bp, review, scope, 9, 13, false, false));
        assert_eq!(bp.focus.current, Some(review_row)); // Covered: never steal focus.

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 640.0));
        let bounds = Rect::from_min_size(pos2(40.0, 180.0), vec2(500.0, 62.0));
        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        // New visits first reveal the focused row and fence any opening
        // press. Only the next frame can own a fresh confirmation.
        let mut revealed = ctx.run_ui(input.clone(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(!bp.focus.controller_press_on(review_row));
            assert!(ui.clip_rect().contains_rect(bounds));
            assert!(!bp.focus.item(ui, review_row, bounds, ui.clip_rect(), Place::Page).activated);
        });
        textures.finish(&mut revealed);
        input.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None,
            pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
        let mut out = ctx.run_ui(input, |ui| {
            let press = crate::bigpicture::input::keyboard(ui.ctx(), false).contains(&Press::A);
            assert!(press);
            bp.focus.begin(ui, None, press);
            assert!(bp.focus.controller_press_on(review_row));
            assert!(restore_unlatched_review(&mut bp, review, scope, 9, 13, true, false));
            assert_eq!(bp.focus.current, Some(back));
            assert!(bp.focus.moved);
            assert!(!bp.focus.controller_press_on(back));
            assert!(!restore_unlatched_review(&mut bp, review, scope, 9, 13, true, false));
            assert!(!bp.focus.item(ui, back, bounds, ui.clip_rect(), Place::Page).activated);
        });
        textures.finish(&mut out);
    }

    #[test]
    fn partial_install_does_not_suggest_a_verified_folder() {
        let ok = advice(Some(InstallState::Installed), Some(true));
        assert_ne!(advice(Some(InstallState::Downloading), None), ok);
        assert_ne!(advice(Some(InstallState::UpdateRequired), Some(true)), ok);
        assert_ne!(advice(Some(InstallState::Installed), Some(false)), ok);
        assert_eq!(advice(None, None), advice(Some(InstallState::Unknown), None));
        assert_eq!(visibility(Visibility::Unknown), t!("Unknown"));
    }

    #[test]
    fn support_entries_distinguish_local_actions_from_external_web_handoff() {
        assert_eq!(EntryKind::ExternalWeb.icon(icons::INFO), icons::EXTERNAL);
        assert_eq!(EntryKind::ExternalWeb.badge(t!("Aurora")), t!("Opens in your browser"));
        assert_eq!(EntryKind::Local.icon(icons::GEAR), icons::GEAR);
        assert_eq!(EntryKind::Local.badge(t!("Aurora")), t!("Aurora"));

        assert_eq!(
            local_game_action(42, Some(InstallState::Downloading), None, false, false),
            Some(LocalAction::Downloads)
        );
        assert_eq!(
            local_game_action(42, Some(InstallState::UpdateRequired), Some(true), false, false),
            Some(LocalAction::Downloads)
        );
        assert_eq!(
            local_game_action(42, Some(InstallState::Installed), Some(true), false, false),
            Some(LocalAction::Manage(42))
        );
        // Missing folder, soundtracks, unconfirmed installs, and in-game overlay suppress local Manage.
        assert_eq!(local_game_action(42, Some(InstallState::Installed), None, false, false), None);
        assert_eq!(local_game_action(42, Some(InstallState::Installed), Some(false), false, false), None);
        assert_eq!(local_game_action(42, Some(InstallState::Installed), Some(true), true, false), None);
        assert_eq!(local_game_action(42, Some(InstallState::Installed), Some(true), false, true), None);
        assert_eq!(local_game_action(42, None, None, false, false), None);
        assert_eq!(local_game_action(0, Some(InstallState::Installed), Some(true), false, false), None);
    }

    #[test]
    fn local_support_navigation_and_consent_dismissal_keep_stack_and_focus_clean() {
        let mut bp = BigPicture::default();
        bp.open(Page::GameManage(42), 1.0);
        bp.open(Page::Support(7, Some(42)), 2.0);
        // Already came from GameManage(42): pop back instead of stacking a duplicate Manage page.
        open_local_action(&mut bp, LocalAction::Manage(42), 3.0);
        assert_eq!(bp.page(), Page::GameManage(42));
        assert_eq!(bp.stack.len(), 1);

        // From Game(42) -> Support -> Manage opens Manage cleanly.
        let mut bp = BigPicture::default();
        bp.open(Page::Game(42), 1.0);
        bp.open(Page::Support(7, Some(42)), 2.0);
        open_local_action(&mut bp, LocalAction::Manage(42), 3.0);
        assert_eq!(bp.page(), Page::GameManage(42));

        // Recheck at the action boundary if the surface changed after rendering.
        let mut overlay = BigPicture::default();
        overlay.surface = super::super::super::PictureSurface::Pages;
        let prior = overlay.page();
        open_local_action(&mut overlay, LocalAction::Manage(42), 3.5);
        assert_eq!(overlay.page(), prior);

        // Downloads local action switches directly to the Downloads tab.
        open_local_action(&mut bp, LocalAction::Downloads, 4.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Downloads));

        // Dismissing browser consent restores controller focus to the Steam Support entry.
        bp.focus.by_pointer = true;
        restore_focus_after_consent(&mut bp, (7, Some(42)), SupportTopic::General);
        assert_eq!(bp.focus.current, Some(support_key((7, Some(42)), "request")));
        assert!(!bp.focus.by_pointer);
    }

    #[test]
    fn steam_skin_support_row_uses_sp_palette_and_suppresses_outer_ring_only_in_steam_skin() {
        assert_eq!(
            steam_row_colors(true),
            (
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
                SpPalette::GREYNEUTRAL_6,
                SpPalette::FOCUS_BG,
                SpPalette::FOCUS_INK,
            )
        );
        assert_eq!(
            steam_row_colors(false),
            (
                SpPalette::GREYNEUTRAL_6,
                SpPalette::HIGH_EMPHASIS,
                SpPalette::GREYNEUTRAL_11,
                SpPalette::GREYNEUTRAL_8,
                SpPalette::BLUE_8,
            )
        );

        let count_ring_shapes = |steam_skin: bool, focused_target: bool| -> usize {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            if steam_skin {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        Id::unique("aurora_active_skin"),
                        crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
                    );
                });
            }
            let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(320.0, 200.0));
            let id = Id::unique("support-row-ring-test");
            let bounds = Rect::from_min_size(pos2(16.0, 40.0), vec2(280.0, 56.0));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let hit = bp.focus.item(ui, id, bounds, screen, Place::Page);
                suppress_outer_ring_if_steam(&mut bp, steam_skin, hit.focused && focused_target);
                bp.focus.paint_ring(ui, &ui::Theme::default(), 1.0, 8.0, screen);
            });
            textures.finish(&mut output);
            output
                .shapes
                .iter()
                .filter(|shape| matches!(&shape.shape, egui::Shape::Rect(r) if r.stroke.width > 0.0))
                .count()
        };

        assert_eq!(count_ring_shapes(true, true), 0);
        assert!(count_ring_shapes(false, true) > 0);
        assert!(count_ring_shapes(true, false) > 0);
    }
}
