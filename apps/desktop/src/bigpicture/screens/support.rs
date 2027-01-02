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
    browser_blocked: bool,
}

impl SupportReview {
    fn observe_browser_capability(&mut self, blocked: bool, frame: u64) -> bool {
        if self.browser_blocked == blocked {
            return false;
        }
        self.browser_blocked = blocked;
        self.shown = Some(frame);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewAction { Cancel, Open, Copy }

impl ReviewAction {
    fn row(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Open => "open",
            Self::Copy => "copy",
        }
    }

    fn visible(self, topic: SupportTopic, browser_blocked: bool) -> bool {
        match self {
            Self::Cancel => true,
            Self::Open => !browser_blocked,
            Self::Copy => topic == SupportTopic::General,
        }
    }
}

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

// Capture the painted source row for either skin, not an earlier focus item.
fn review_opener_fraction(current: Option<Id>, opener: Id, focused: Option<(Rect, Place)>, clip: Rect) -> Option<f32> {
    if current != Some(opener) { return None; }
    match focused {
        Some((row, Place::Page)) => support_opener_fraction(row, clip),
        _ => None,
    }
}

// A return anchor belongs to one exact, still available category and visit.
fn review_return_placement(
    review: SupportReview, scope: (SteamId, Option<AppId>), login_epoch: u64,
    visit: u64, opener_present: bool,
) -> Option<(SupportTopic, f32)> {
    if !opener_present || review.scope != scope || review.visit != visit
        || !support_review_login_current(review, login_epoch)
    {
        return None;
    }
    review.opener_fraction.map(|fraction| (review.topic, fraction))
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

fn steam_support_row(
    bp: &mut BigPicture,
    ui: &Ui,
    view: Rect,
    pad: f32,
    s: f32,
    id: Id,
    y: &mut f32,
    icon: &str,
    label: &str,
    badge: &str,
) -> Hit {
    let left = view.left() + pad;
    let width = (view.width() - 2.0 * pad).max(1.0);
    let gap = (12.0 * s).max(8.0);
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
    paint_support_row_text(&p, rect, &layout, ink, sub_ink);
    hit
}

fn paint_support_row_text(
    p: &egui::Painter,
    rect: Rect,
    layout: &SupportRowLayout,
    ink: Color32,
    sub_ink: Color32,
) {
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
}

#[allow(clippy::too_many_arguments)]
fn compact_support_row(
    bp: &mut BigPicture,
    ui: &Ui,
    theme: &ui::Theme,
    view: Rect,
    pad: f32,
    s: f32,
    id: Id,
    y: &mut f32,
    icon: &str,
    label: &str,
    badge: &str,
) -> Hit {
    let left = view.left() + pad;
    let width = (view.width() - 2.0 * pad).max(1.0);
    // Use the entire aperture for fit, not the part of the row already visible.
    // Keep it in directional navigation while clipped, but require the same
    // full-row visibility as Steam styling before confirming an action.
    let layout = layout_support_row(ui.painter(), width, s, ui.clip_rect().height(), label, badge);
    let row = Rect::from_min_size(pos2(left, *y), vec2(width, layout.height));
    *y = row.bottom() + (12.0 * s).max(8.0);
    let hit = support_hit(&mut bp.focus, ui, id, row);
    let visible = row.intersect(ui.clip_rect());
    if visible.is_positive() {
        let p = ui.painter().with_clip_rect(visible);
        p.rect_filled(
            row,
            paint::radius(10.0 * s),
            w::mix(theme.surface, theme.surface_hover, hit.glow),
        );
        let icon_scale = layout.icon_scale;
        p.text(
            pos2(left + 18.0 * icon_scale, row.center().y),
            Align2::CENTER_CENTER,
            icon,
            w::font((19.0 * icon_scale).min(row.height() * 0.75)),
            theme.accent,
        );
        paint_support_row_text(&p, row, &layout, theme.text, theme.text_dim);
        if hit.focused {
            bp.focus.ring_around(row, 10.0 * s);
        }
    }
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
    if !f.is_steam_skin() {
        return compact_support_row(bp, ui, &f.t, f.view, f.pad, f.s, id, y, icon, label, badge);
    }
    steam_support_row(bp, ui, f.view, f.pad, f.s, id, y, icon, label, badge)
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

#[derive(Clone, Copy)]
struct SupportCanvas {
    view: Rect,
    pad: f32,
    s: f32,
    now: f64,
    text: Color32,
    steam_skin: bool,
}

impl SupportCanvas {
    fn from_frame(f: &Frame) -> Self {
        Self {
            view: f.view,
            pad: f.pad,
            s: f.s,
            now: f.now,
            text: f.t.text,
            steam_skin: f.is_steam_skin(),
        }
    }
}

fn in_game_page(
    bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32,
    scope: (SteamId, Option<AppId>), active: bool, route_id: Id,
) -> f32 {
    let canvas = SupportCanvas::from_frame(f);
    in_game_page_with(
        bp, ui, &f.app.state, &f.app.local.games, canvas, top, scope, active, route_id,
        &mut |ui, y, title| { heading(ui, f, y, title); },
        &mut |bp, ui, id, y, icon, label| detail::control(bp, ui, f, id, y, icon, label),
    )
}

#[allow(clippy::too_many_arguments)]
fn in_game_page_with(
    bp: &mut BigPicture,
    ui: &Ui,
    state: &client::State,
    local_games: &[model::InstalledGame],
    canvas: SupportCanvas,
    top: f32,
    scope: (SteamId, Option<AppId>),
    active: bool,
    route_id: Id,
    paint_heading: &mut impl FnMut(&Ui, &mut f32, &str),
    paint_control: &mut impl FnMut(&mut BigPicture, &Ui, Id, &mut f32, &str, &str) -> (bool, Rect),
) -> f32 {
    let visit = bp.page_focus_epoch;
    let mut route = detail::GameVisit::observe(ui.data(|d| d.get_temp(route_id)), visit, state, scope.0, scope.1);
    let key = |tag| support_key(scope, tag);
    let back = key("ingame-back");
    let details = key("ingame-details");
    let close = key("ingame-details-back");
    let mut y = top + 18.0 * canvas.s;
    let left = canvas.view.left() + canvas.pad;
    let width = (canvas.view.width() - 2.0 * canvas.pad).max(1.0);
    let ink = if canvas.steam_skin { SpPalette::GREYNEUTRAL_12 } else { canvas.text };
    let line = |y: &mut f32, text: &str| {
        *y = local_text(ui.painter(), pos2(left, *y), width, canvas.s, ink, text).bottom() + 14.0 * canvas.s;
    };
    let can_act = active && !bp.focus.moved && ui.ctx().current_pass_index() == 0;

    let closing = matches!(bp.support_local_detail_back,
        Some((bound, epoch, true)) if bound == scope && epoch == visit);
    bp.support_local_detail_back = None;
    if route.app().is_some() && route.details && closing {
        route.details = false;
        restore_local_game_focus(bp, active, details);
    }

    paint_heading(ui, &mut y, if route.details { t!("Details") } else { t!("Help with a game") });
    let Some(app) = route.app() else {
        // Never retarget a stale support page to the game that replaced it.
        // Drop the old nested Back latch before offering a real page Back.
        if [details, close].contains(&bp.focus.current.unwrap_or(back)) {
            restore_local_game_focus(bp, active, back);
        }
        bp.preferred = Some(back);
        let (pressed, _) = paint_control(bp, ui, back, &mut y, icons::CARET_LEFT, t!("Back"));
        line(&mut y, t!("Unavailable"));
        ui.data_mut(|d| d.insert_temp(route_id, route));
        if pressed && can_act && !bp.focus.moved {
            bp.back(canvas.now);
        }
        return y - top + 20.0 * canvas.s;
    };

    // Keep the short action/recovery row before the potentially long title.
    // The name is resolved only after the exact current game is established.
    let shown_details = route.details;
    let back_row = if shown_details { close } else { back };
    bp.preferred = Some(back_row);
    let (pressed, _) = paint_control(
        bp, ui, back_row, &mut y, icons::CARET_LEFT,
        if shown_details { t!("Close") } else { t!("Back") },
    );
    if pressed && can_act && !bp.focus.moved {
        if route.details {
            bp.support_local_detail_back = Some((scope, visit, true));
            detail::restore_local_focus(bp, details);
            ui.ctx().request_repaint();
        } else {
            bp.back(canvas.now);
            return 0.0;
        }
    } else if route.details && active {
        bp.support_local_detail_back = Some((scope, visit, false));
    }
    let name = crate::builtin::support_game_label(app, state.app_name(app),
        local_games.iter().filter(|g| g.app_id == app).map(|g| g.name.as_str()));
    if !route.details {
        let (pressed, _) = paint_control(bp, ui, details, &mut y, icons::INFO, t!("Details"));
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
        let mut local = local_games.iter().filter(|g| g.app_id == app);
        let install = local.next().filter(|_| local.next().is_none()).map(|g| g.state);
        if let Some(status) = install.filter(|v| *v != InstallState::Unknown) {
            line(&mut y, &format!("{} · {}", t!("Installed files"), i18n::tr_dyn(status.label())));
            if matches!(status, InstallState::Downloading | InstallState::UpdateRequired) {
                line(&mut y, advice(Some(status), None));
            }
        } else {
            line(&mut y, t!("No results"));
        }
    } else {
        line(&mut y, t!("In game"));
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Available in the launcher")));
    }
    ui.data_mut(|d| d.insert_temp(route_id, route));
    y - top + 20.0 * canvas.s
}

fn restore_local_game_focus(bp: &mut BigPicture, active: bool, id: Id) {
    if active {
        detail::restore_local_focus(bp, id);
    }
}

const PICKER_PAGE: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CatalogProof {
    Current(u64),
    Cached,
}

fn picker_catalog(state: &client::State, owner: SteamId) -> Option<(&std::collections::BTreeMap<AppId, model::OwnedApp>, CatalogProof)> {
    if super::super::identity::viewer(state) != Some(owner) || state.launch_epoch == 0 {
        return None;
    }
    let apps = state.apps.as_ref()?;
    if state.online() {
        // Online Apps can still be the startup cache. Only the accepted
        // account/transport catalogue can confirm a currently owned row.
        let turn = state.current_catalog_license.as_ref().map_or(0, |proof| proof.turn);
        (apps.is_empty() || apps.keys().any(|&id| state.has_current_catalog_license(id)))
            .then_some((apps, CatalogProof::Current(turn)))
    } else {
        // The session loads the offline catalogue by exact account and the
        // reducer clears Apps on account replacement. Do not claim live ownership.
        Some((apps, CatalogProof::Cached))
    }
}

fn eligible_game(state: &client::State, proof: CatalogProof, id: AppId, row: &model::OwnedApp) -> bool {
    id != 0 && id == row.app_id && row.parent.is_none() && row.kind.eq_ignore_ascii_case("game")
        && (proof == CatalogProof::Cached || state.has_current_catalog_license(id))
}

fn filtered_owned_games(state: &client::State, owner: SteamId, query: &str) -> Option<(CatalogProof, Vec<(AppId, String)>)> {
    let (apps, proof) = picker_catalog(state, owner)?;
    let needle = query.trim().to_lowercase();
    let mut rows: Vec<_> = apps.iter().filter_map(|(&id, row)| {
        if !eligible_game(state, proof, id, row) {
            return None;
        }
        let title = crate::builtin::support_game_label(id, Some(row.name.as_str()), std::iter::empty::<&str>());
        (needle.is_empty() || title.to_lowercase().contains(&needle) || id.to_string() == needle)
            .then(|| (row.name.to_lowercase(), id, title))
    }).collect();
    rows.sort_unstable();
    Some((proof, rows.into_iter().map(|(_, id, title)| (id, title)).collect()))
}

fn cached_library_caption() -> &'static str {
    match i18n::language() {
        i18n::Lang::SimplifiedChinese => "离线：仅显示已缓存的游戏库。",
        i18n::Lang::French => "Hors ligne : seule la bibliothèque en cache est affichée.",
        i18n::Lang::Spanish => "Sin conexión: solo se muestra la biblioteca en caché.",
        i18n::Lang::Russian => "Не в сети: показана только сохранённая библиотека.",
        i18n::Lang::English => "Offline: showing only the cached library.",
    }
}

fn still_owned(state: &client::State, owner: SteamId, app: AppId) -> bool {
    picker_catalog(state, owner).is_some_and(|(apps, proof)| {
        apps.get(&app).is_some_and(|row| eligible_game(state, proof, app, row))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerChildStatus {
    Present,
    AwaitingCatalog,
    Retired,
}

fn picker_child_status(
    state: &client::State, owner: SteamId, epoch: u64, app: AppId, retired: bool,
) -> PickerChildStatus {
    if retired || epoch == 0 || epoch != state.launch_epoch
        || super::super::identity::viewer(state) != Some(owner)
    {
        return PickerChildStatus::Retired;
    }
    if still_owned(state, owner, app) {
        return PickerChildStatus::Present;
    }
    // Reconnect can show a same-account cached display list while the new
    // authoritative readback is pending. Keep only the route, not permission
    // to use the cached row. A completed catalogue (including empty) is not a wait.
    let awaiting = state.online() && picker_catalog(state, owner).is_none()
        && !state.current_catalog_license.as_ref().is_some_and(|proof| {
            proof.epoch == epoch && proof.owner == owner && proof.apps.is_some()
        })
        && state.apps.as_ref().and_then(|apps| apps.get(&app))
            .is_some_and(|row| eligible_game(state, CatalogProof::Cached, app, row));
    if awaiting { PickerChildStatus::AwaitingCatalog } else { PickerChildStatus::Retired }
}

#[derive(Clone, Copy)]
struct PickedGame {
    id: AppId,
    child_visit: u64,
    fraction: Option<f32>,
    retired: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct PickerPaint {
    proof: CatalogProof,
    visible: Vec<AppId>,
    aperture: [u32; 2],
    query: String,
}

#[derive(Clone)]
struct OwnedPicker {
    owner: SteamId,
    epoch: u64,
    visit: u64,
    depth: usize,
    query: String,
    offset: usize,
    child: Option<PickedGame>,
    painted: Option<(u64, PickerPaint)>,
}

impl OwnedPicker {
    fn returning(&self, owner: SteamId, depth: usize, visit: u64) -> bool {
        self.owner == owner && self.depth == depth
            && self.child.is_some_and(|c| {
                let delta = visit.wrapping_sub(c.child_visit);
                delta > 0 && delta < (1_u64 << 63)
            })
    }
}

fn picker_state_id() -> Id {
    Id::unique("support-owned-game-picker")
}

fn picker_row_id(owner: SteamId, epoch: u64, proof: CatalogProof, app: AppId) -> Id {
    Id::unique(("support-game-choice", owner, epoch, proof, app))
}

fn fence_picker_input(bp: &mut BigPicture) {
    bp.focus.take_press();
    bp.focus.retire_drawer_pointer_for_repaint();
}

fn picker_search(bp: &mut BigPicture, ui: &Ui, canvas: SupportCanvas, y: &mut f32, field: Id, query: &mut String, active: bool) -> bool {
    let rect = Rect::from_min_size(
        pos2(canvas.view.left() + canvas.pad, *y),
        vec2((canvas.view.width() - 2.0 * canvas.pad).max(1.0), paint::row_height(52.0, canvas.s)),
    );
    *y = rect.bottom() + 12.0 * canvas.s;
    let hit = support_hit(&mut bp.focus, ui, field, rect);
    let edit = field.with("text");
    let enabled = active && !bp.focus.moved && ui.clip_rect().contains_rect(rect) && !ui.ctx().will_discard();
    let mut child = Ui::new(ui.ctx().clone(), edit.with("ui"), egui::UiBuilder::new()
        .max_rect(rect).layer_id(ui.layer_id()));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    if !enabled { child.disable(); }
    if !enabled || !hit.focused {
        ui.ctx().memory_mut(|m| m.surrender_focus(edit));
    }
    let response = child.add_sized(rect.size(), egui::TextEdit::singleline(query)
        .id(edit).font(w::font(17.0 * canvas.s)).hint_text(t!("Find a game you own")).char_limit(96));
    if enabled && response.clicked() {
        bp.focus.current = Some(field);
        bp.focus.by_pointer = false;
    }
    if enabled && hit.activated { response.request_focus(); }
    if bp.focus.current == Some(field) {
        bp.focus.ring_around_clipped(rect, 4.0 * canvas.s, ui.clip_rect());
    }
    enabled && response.changed()
}

fn draw_owned_picker(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, y: &mut f32, owner: SteamId, active: bool) -> bool {
    let canvas = SupportCanvas::from_frame(f);
    draw_owned_picker_with(
        bp, ui, &f.app.state, canvas, top, y, owner, active,
        &mut |ui, y, title| { heading(ui, f, y, title); },
        &mut |bp, ui, id, y, icon, label, badge| support_row(bp, ui, f, id, y, icon, label, badge),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_owned_picker_with(
    bp: &mut BigPicture,
    ui: &Ui,
    state: &client::State,
    canvas: SupportCanvas,
    top: f32,
    y: &mut f32,
    owner: SteamId,
    active: bool,
    paint_heading: &mut impl FnMut(&Ui, &mut f32, &str),
    paint_row: &mut impl FnMut(&mut BigPicture, &Ui, Id, &mut f32, &str, &str, &str) -> Hit,
) -> bool {
    let epoch = state.launch_epoch;
    let id = picker_state_id();
    let frame = ui.ctx().cumulative_frame_nr();
    let visit = bp.page_focus_epoch;
    let depth = bp.stack.len();
    let prior = ui.data(|d| d.get_temp::<OwnedPicker>(id));
    let is_return = |p: &OwnedPicker| p.returning(owner, depth, visit);
    let returning = prior.as_ref().filter(|p| is_return(p)).cloned();
    let mut picker = prior.filter(|p| p.owner == owner && p.epoch == epoch && p.depth == depth
        && (p.visit == visit || is_return(p)))
        .unwrap_or_else(|| OwnedPicker { owner, epoch, visit, depth, query: String::new(),
            offset: 0, child: None, painted: None });
    let returned = returning.as_ref().and_then(|p| p.child);
    let hold_return = returned.is_some() && !active;
    let back = support_key((owner, None), "back");
    let field = Id::unique(("support-owned-search", owner, epoch, visit));
    let mut restore = None;
    let return_status = returning.as_ref().zip(returned).map(|(p, child)| {
        picker_child_status(state, owner, p.epoch, child.id, child.retired)
    });
    if let Some(child) = returned && active && return_status != Some(PickerChildStatus::AwaitingCatalog) {
        fence_picker_input(bp);
        if return_status == Some(PickerChildStatus::Present)
            && let Some((_, proof)) = picker_catalog(state, owner)
        {
            let row = picker_row_id(owner, epoch, proof, child.id);
            bp.focus.redirect_direction(row);
            restore = Some((row, child.fraction));
        } else {
            bp.focus.redirect_direction(back);
        }
        picker.visit = visit;
        picker.child = None;
        picker.painted = None;
    }

    paint_heading(ui, y, t!("Help with a game"));
    let mut text = |s: &str| {
        let ink = if canvas.steam_skin { SpPalette::GREYNEUTRAL_12 } else { canvas.text };
        let r = local_text(ui.painter(), pos2(canvas.view.left() + canvas.pad, *y),
            (canvas.view.width() - 2.0 * canvas.pad).max(1.0), canvas.s, ink, s);
        *y = r.bottom() + 14.0 * canvas.s;
    };
    if return_status == Some(PickerChildStatus::AwaitingCatalog) {
        // Do not consume the child's one-shot return or replace its query,
        // page, or anchor while the current row cannot be reconstructed.
        text(t!("Not verified for this session"));
        return false;
    }
    let Some((_, proof)) = picker_catalog(state, owner) else {
        text(t!("Not verified for this session"));
        picker.painted = None;
        if !hold_return {
            ui.data_mut(|d| d.insert_temp(id, picker));
        }
        return false;
    };
    if proof == CatalogProof::Cached {
        text(cached_library_caption());
    }
    if picker_search(bp, ui, canvas, y, field, &mut picker.query, active && returned.is_none()) {
        picker.offset = 0;
        picker.painted = None;
    }
    let Some((_, rows)) = filtered_owned_games(state, owner, &picker.query) else {
        return false;
    };
    while picker.offset >= rows.len() && picker.offset != 0 {
        picker.offset = picker.offset.saturating_sub(PICKER_PAGE);
    }
    if let Some(child) = returned.filter(|_| restore.is_some()) {
        if let Some(index) = rows.iter().position(|(id, _)| *id == child.id) {
            picker.offset = (index / PICKER_PAGE) * PICKER_PAGE;
        } else {
            bp.focus.redirect_direction(back);
            restore = None;
        }
    }
    let shown = &rows[picker.offset..rows.len().min(picker.offset + PICKER_PAGE)];
    let aperture = ui.clip_rect();
    let paint = PickerPaint { proof, visible: shown.iter().map(|r| r.0).collect(),
        aperture: [aperture.width().to_bits(), aperture.height().to_bits()], query: picker.query.clone() };
    let stable = picker.painted.as_ref().is_some_and(|(seen, previous)| {
        frame.checked_sub(*seen) == Some(1) && previous == &paint
    });
    if !stable && active {
        fence_picker_input(bp);
        ui.ctx().request_repaint();
    }
    picker.painted = active.then_some((frame, paint));
    let allow = active && stable && returned.is_none() && !bp.focus.moved
        && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();
    if shown.is_empty() {
        let r = local_text(ui.painter(), pos2(canvas.view.left() + canvas.pad, *y),
            (canvas.view.width() - 2.0 * canvas.pad).max(1.0), canvas.s, canvas.text, t!("No games match."));
        *y = r.bottom() + 14.0 * canvas.s;
    }
    for (app, title) in shown {
        let row = picker_row_id(owner, epoch, proof, *app);
        let hit = paint_row(bp, ui, row, y, icons::INFO, title, "");
        if let Some((target, Some(fraction))) = restore && target == row
            && restore_opener_placement(bp, row, aperture, canvas.view.top() - top, fraction)
        {
            ui.ctx().request_repaint();
        }
        if hit.activated && allow && still_owned(state, owner, *app) {
            let fraction = bp.focus.focused().and_then(|(rect, place)| {
                (place == Place::Page).then(|| support_opener_fraction(rect, aperture)).flatten()
            });
            ui.ctx().memory_mut(|m| m.surrender_focus(field.with("text")));
            fence_picker_input(bp);
            bp.open(Page::Support(owner, Some(*app)), canvas.now);
            if bp.page() == Page::Support(owner, Some(*app)) {
                picker.child = Some(PickedGame { id: *app, child_visit: bp.page_focus_epoch,
                    fraction, retired: false });
                ui.data_mut(|d| d.insert_temp(id, picker));
                return true;
            }
        }
    }
    for (action, show, label) in [
        (-1, picker.offset > 0, t!("Previous")),
        (1, picker.offset + PICKER_PAGE < rows.len(), t!("Next")),
    ] {
        if !show { continue; }
        let action_key = field.with((action, picker.offset));
        if paint_row(bp, ui, action_key, y, icons::SEARCH, label, "").activated && allow {
            picker.offset = if action < 0 { picker.offset - PICKER_PAGE } else { picker.offset + PICKER_PAGE };
            picker.painted = None;
            fence_picker_input(bp);
            bp.focus.redirect_direction(field);
            ui.ctx().request_repaint();
            break;
        }
    }
    if !hold_return {
        ui.data_mut(|d| d.insert_temp(id, picker));
    }
    false
}

fn picker_child_route(
    bp: &mut BigPicture, ui: &Ui, state: &client::State, owner: SteamId, app: AppId,
) -> Option<(PickerChildStatus, bool)> {
    let key = picker_state_id();
    let mut picker = ui.data(|d| d.get_temp::<OwnedPicker>(key))?;
    if picker.owner != owner || picker.depth + 1 != bp.stack.len() || picker.depth == 0
        || bp.stack.get(picker.depth - 1) != Some(&Page::Support(owner, None))
    {
        return None;
    }
    let child = picker.child.as_mut().filter(|c| c.id == app)?;
    let status = picker_child_status(state, owner, picker.epoch, app, child.retired);
    let first = status == PickerChildStatus::Retired && !child.retired;
    if first {
        child.retired = true;
        ui.data_mut(|d| d.insert_temp(key, picker));
    }
    Some((status, first))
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
        && !bp.pin_modal_open()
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
    let picker_child = app.and_then(|id| picker_child_route(bp, ui, state, owner, id));
    let awaiting_catalog = matches!(picker_child, Some((PickerChildStatus::AwaitingCatalog, _)));
    let opener_present = online && login_epoch != 0 && !bp.in_game() && !awaiting_catalog;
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
            // Both skins register the same source row. Keep the review's
            // release/hover from moving focus while the parent repaints.
            bp.focus.suppress_drawer_pointer();
            returning = review_return_placement(closed, scope, login_epoch,
                bp.page_focus_epoch, opener_present);
            ui.ctx().request_repaint();
        }
    }
    if let Some((PickerChildStatus::Retired, first)) = picker_child {
        bp.support_pending = None;
        bp.support_local_detail_back = None;
        if first {
            ui.data_mut(|d| {
                d.remove::<SupportReview>(review_id);
                d.remove::<detail::OpenPanel>(detail_id);
            });
            fence_picker_input(bp);
            bp.focus.redirect_direction(key("back"));
        }
        heading(ui, f, &mut y, t!("Help with a game"));
        bp.preferred = Some(key("back"));
        let back = support_row(bp, ui, f, key("back"), &mut y, icons::CARET_LEFT, t!("Back"), "");
        line(&mut y, t!("Not verified for this session"));
        if back.activated && page_active && !first && !bp.focus.moved
            && ui.ctx().current_pass_index() == 0
        {
            bp.back(f.now);
        }
        return y - top + 20.0 * s;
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
        let browser_blocked = crate::links::external_browser_blocked_in_session();
        if review.observe_browser_capability(browser_blocked, frame) {
            bp.focus.take_press();
            bp.focus.retire_drawer_pointer_for_repaint();
            bp.focus.redirect_direction(key("cancel"));
            ui.ctx().request_repaint();
        }
        let shown = *review.shown.get_or_insert(frame);
        review.last_seen = frame;
        ui.data_mut(|d| d.insert_temp(review_id, review));
        let title = if kind == SupportTopic::Refund || browser_blocked {
            kind.title()
        } else {
            t!("Open in browser")
        };
        heading(ui, f, &mut y, title);
        if browser_blocked {
            line(&mut y, &format!("{} · {}", t!("Open in browser"), t!("Not available in Aurora")));
            if kind == SupportTopic::Refund {
                line(&mut y, t!("For refunds or order cancellations, check the purchase in Steam Support. Aurora cannot submit or verify a request."));
            }
        } else {
            line(
                &mut y,
                t!(
                    "This opens Steam Support in your external browser. Check which account is signed in there. Aurora will not submit a request."
                ),
            );
        }
        let Some(url) = kind.url(app) else {
            bp.support_pending = None;
            ui.data_mut(|d| d.remove::<SupportReview>(review_id));
            return 0.0;
        };
        line(&mut y, topic.as_deref().unwrap_or_else(|| t!("Privacy and security")));
        line(&mut y, &url);
        bp.preferred = Some(key("cancel"));
        let mut activated = [false; 3];
        for (index, action) in [ReviewAction::Cancel, ReviewAction::Open, ReviewAction::Copy].into_iter().enumerate() {
            if !action.visible(kind, browser_blocked) {
                continue;
            }
            let (entry, icon, label) = match action {
                ReviewAction::Cancel => (EntryKind::Local, icons::CARET_LEFT, t!("Cancel")),
                ReviewAction::Open => (EntryKind::ExternalWeb, icons::INFO, t!("Open in browser")),
                ReviewAction::Copy => (EntryKind::Local, icons::COPY, t!("Copy link")),
            };
            activated[index] = support_row(
                bp, ui, f, key(action.row()), &mut y, entry.icon(icon), label, entry.badge(t!("Aurora")),
            ).activated;
        }
        let [cancel, open, copy] = activated;
        let settled = !bp.focus.moved && ui.ctx().current_pass_index() == 0;
        if let Some(action) = review_action(shown, frame, settled, cancel, open, copy) {
            // Session policy can change after the rows were registered. Keep
            // the review and its safe choices instead of dismissing on a refusal.
            if action == ReviewAction::Open && crate::links::external_browser_blocked_in_session() {
                bp.focus.take_press();
                bp.focus.retire_drawer_pointer_for_repaint();
                bp.focus.redirect_direction(key("cancel"));
                ui.ctx().request_repaint();
                return y - top + 20.0 * s;
            }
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
            t!("Steam Support")
        },
    );
    bp.preferred = Some(key("back"));
    let returning_picker = app.is_none() && ui.data(|d| d.get_temp::<OwnedPicker>(picker_state_id()))
        .is_some_and(|p| p.returning(owner, bp.stack.len(), bp.page_focus_epoch)
            && p.child.is_some_and(|child| picker_child_status(state, owner, p.epoch, child.id, child.retired)
                != PickerChildStatus::AwaitingCatalog));
    if returning_picker && page_active {
        fence_picker_input(bp);
    }
    let closing_local = matches!(bp.support_local_detail_back,
        Some((bound, visit, true)) if bound == scope && visit == bp.page_focus_epoch);
    let can_act = page_active && !returning_picker && !closing_local
        && !bp.focus.moved && ui.ctx().current_pass_index() == 0;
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
        if app.is_none() {
            ui.data_mut(|d| d.remove::<OwnedPicker>(picker_state_id()));
        }
        bp.back(f.now);
        return 0.0;
    }
    if app.is_none() && !bp.in_game()
        && draw_owned_picker(bp, ui, f, top, &mut y, owner, page_active)
    {
        return 0.0;
    }
    if app.is_none() && !bp.in_game() {
        heading(ui, f, &mut y, t!("Privacy and security"));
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
        let check = (!bp.in_game() && install.is_some_and(complete_manifest))
            .then(|| check_folders(ui, f.app));
        let found = check.as_ref().and_then(|check| check.ready.get()).map(|rows| rows.contains_key(&id));
        let label = install
            .filter(|v| *v != InstallState::Unknown)
            .map(|v| i18n::tr_dyn(v.label()))
            .unwrap_or_else(|| t!("Unknown").into());
        let install_issue = detail::InstallIssue::project(install, found);
        let failure = (!awaiting_catalog).then(|| detail::launch_failure(state, owner, id)).flatten();
        let panel = detail::Panel {
            scope, epoch: login_epoch, visit: bp.page_focus_epoch,
            install: install_issue, failure: failure.map(|(scope, _)| scope),
        };
        let route = bp.support_local_detail_back.filter(|(owner, visit, _)| {
            *owner == scope && *visit == bp.page_focus_epoch
        });
        let observed = saved_detail.and_then(|saved| {
            saved.observe(panel, active_detail, frame, route.map(|(_, _, closing)| closing))
        });
        let current_detail = observed.map(|(saved, _)| saved);
        let returning_local = observed.filter(|(_, returning)| *returning).map(|(saved, _)| saved);
        let opened = current_detail.is_some_and(|saved| !saved.returned);
        if !opened {
            bp.support_local_detail_back = None;
        }
        if let Some(saved) = current_detail {
            ui.data_mut(|d| d.insert_temp(detail_id, saved));
        } else if saved_detail.is_some() {
            ui.data_mut(|d| d.remove::<detail::OpenPanel>(detail_id));
            if page_active && bp.focus.current == Some(key("local-details-back")) {
                detail::restore_local_focus(bp, key("back"));
            }
        }
        if let Some(label) = &topic {
            line(&mut y, label);
        }
        if awaiting_catalog {
            line(&mut y, t!("Not verified for this session"));
        }
        line(&mut y, &format!("{} · {label}", t!("Installed files")));
        if state.playing == Some(id) {
            line(&mut y, t!("In game"));
        } else if state.launching == Some(id) {
            line(&mut y, t!("Launching…"));
        } else {

            if returning_local.is_some() {
                detail::restore_local_focus(bp, key("local-details"));
            }
            if let Some(saved) = current_detail.filter(|_| opened) {
                if !saved.current(panel, active_detail, frame) || !panel.has_content() {
                    line(&mut y, t!("Unavailable"));
                } else {
                    if let Some((_, raw)) = failure {
                        line(&mut y, t!("Launch failed"));
                        if let Some(advice) = detail::launch_advice(raw) {
                            line(&mut y, advice);
                        }
                    }
                    if let Some(issue) = install_issue {
                        line(&mut y, issue.advice());
                    }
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
                return y - top + 20.0 * s;
            }
            line(&mut y, advice(install, found));
            if !bp.in_game() && install.is_some_and(complete_manifest) && found.is_none() {
                line(&mut y, t!("Scanning…"));
            }
            if active_detail && (panel.has_content() || current_detail.is_some()) {
                let opener = key("local-details");
                let label = if panel.has_content() { t!("Details") } else { t!("Unavailable") };
                let (pressed, row) = detail::control(bp, ui, f, opener, &mut y, icons::INFO, label);
                if let Some(saved) = returning_local {
                    if let Some(fraction) = saved.opener_fraction
                        && restore_opener_placement(bp, opener, ui.clip_rect(), f.view.top() - top, fraction)
                    {
                        ui.ctx().request_repaint();
                    }
                } else if pressed && can_act
                    && let Some(saved) = detail::OpenPanel::open_nonempty(
                        panel, support_opener_fraction(row, ui.clip_rect()), frame,
                    )
                {
                    ui.data_mut(|d| d.insert_temp(detail_id, saved));
                    bp.support_local_detail_back = Some((scope, bp.page_focus_epoch, false));
                    bp.focus.take_press();
                    ui.ctx().request_repaint();
                    return y - top + 20.0 * s;
                }
            }
            let retry_id = detail_id.with("recheck");
            let previous_retry = ui.data(|d| d.get_temp::<detail::RetryAnchor>(retry_id));
            let retry = previous_retry.and_then(|anchor| {
                anchor.observe(panel, active_detail, frame)
            });
            if retry.is_none() && previous_retry.is_some() {
                ui.data_mut(|d| d.remove::<detail::RetryAnchor>(retry_id));
            }
            let paint = detail::RetryPaint::project(install, found, active_detail && !awaiting_catalog);
            if paint == detail::RetryPaint::Action || retry.is_some() {
                let retry_row = key("local-recheck");
                let label = match paint {
                    detail::RetryPaint::Action => t!("Recheck install folders"),
                    detail::RetryPaint::Scanning => t!("Scanning…"),
                    detail::RetryPaint::Unavailable if found == Some(true) && !awaiting_catalog => t!("Installed files"),
                    detail::RetryPaint::Unavailable => t!("Unavailable"),
                };
                let offer_id = retry_id.with("painted-action");
                let result = check.as_ref().filter(|_| {
                    paint == detail::RetryPaint::Action && !closing_local && returning_local.is_none()
                }).map(|check| &check.ready);
                let prior = result.and_then(|result| {
                    ui.data(|d| d.get_temp::<detail::RetryOffer>(offer_id))
                        .filter(|offered| offered.same_offer(panel, ui, result))
                });
                let contact = prior.as_ref().and_then(|offered| offered.pointer_contact(ui));
                bp.focus.witness_next_pointer_click(retry_row, contact);
                let (pressed, row) = detail::control(bp, ui, f, retry_row, &mut y, icons::INFO, label);
                let retry_now = detail::RetryOffer::dispatch(prior.as_ref(), ui, pressed, can_act);
                if retry_now {
                    // Only an explicit repeat after a current, complete negative
                    // may replace the cell; an old worker cannot publish into it.
                    ui.ctx().data_mut(|d| {
                        d.remove::<FolderCheck>(Id::unique("bp-lib-folders"));
                        d.remove::<detail::RetryOffer>(offer_id);
                    });
                    let anchor = detail::RetryAnchor::new(panel, frame, support_opener_fraction(row, ui.clip_rect()), paint);
                    ui.data_mut(|d| d.insert_temp(retry_id, anchor));
                    detail::restore_local_focus(bp, retry_row);
                    ui.ctx().request_repaint();
                } else {
                    // Do not transfer a released pointer into the next contact.
                    let held = ui.input(|input| input.pointer.primary_down());
                    let next = result.and_then(|result| {
                        detail::RetryOffer::new(panel, ui, row, result, contact.filter(|_| held))
                    });
                    ui.data_mut(|d| {
                        if let Some(next) = next {
                            d.insert_temp(offer_id, next);
                        } else {
                            d.remove::<detail::RetryOffer>(offer_id);
                        }
                    });
                }
                if !retry_now && let Some(mut anchor) = retry {
                    if bp.focus.current == Some(retry_row) {
                        if anchor.relayout(paint, found) && !bp.focus.moved
                            && let Some(fraction) = anchor.fraction
                            && restore_opener_placement(bp, retry_row, ui.clip_rect(), f.view.top() - top, fraction)
                        {
                            ui.ctx().request_repaint();
                        }
                        ui.data_mut(|d| d.insert_temp(retry_id, anchor));
                    } else {
                        ui.data_mut(|d| d.remove::<detail::RetryAnchor>(retry_id));
                    }
                }
            }
            if !awaiting_catalog {
                let soundtrack = is_soundtrack_app(state, &f.app.local, id);
                local_action = local_game_action(id, install, found, soundtrack, bp.in_game());
            }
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
            if matches!(action, LocalAction::Downloads) {
                ui.data_mut(|d| d.remove::<OwnedPicker>(picker_state_id()));
            }
            open_local_action(bp, action, f.now);
            return 0.0;
        }
    }
    if online && bp.in_game() {
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Available in the launcher")));
    } else if opener_present {
        for kind in [SupportTopic::General, SupportTopic::Refund] {
            let browser_blocked = crate::links::external_browser_blocked_in_session();
            let entry = if browser_blocked { EntryKind::Local } else { EntryKind::ExternalWeb };
            let request = support_row(bp, ui, f, key(kind.row()), &mut y,
                entry.icon(icons::INFO), kind.title(), entry.badge(t!("Aurora")));
            if request.activated && allow && can_act {
                let review = SupportReview {
                    scope,
                    login_epoch,
                    visit: bp.page_focus_epoch,
                    armed: frame,
                    topic: kind,
                    opener_fraction: review_opener_fraction(
                        bp.focus.current, key(kind.row()), bp.focus.focused(), ui.clip_rect(),
                    ),
                    shown: None,
                    last_seen: frame,
                    browser_blocked,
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
    fn w53_m43m_support_child_waits_only_for_same_catalog_and_never_revives_a_retired_route() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".to_owned() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&client::Event::Link(client::Link::Offline));
        state.apply(&client::Event::Apps(vec![model::OwnedApp {
            app_id: 42, name: "Fixture question".to_owned(), kind: "game".to_owned(), ..Default::default()
        }]));
        assert_eq!(picker_child_status(&state, 7, 9, 42, false), PickerChildStatus::Present);
        state.apply(&client::Event::Link(client::Link::Online));
        assert!(picker_catalog(&state, 7).is_none() && !still_owned(&state, 7, 42));
        assert_eq!(picker_child_status(&state, 7, 9, 42, false), PickerChildStatus::AwaitingCatalog);
        assert_eq!(picker_child_status(&state, 7, 8, 42, false), PickerChildStatus::Retired);
        assert_eq!(picker_child_status(&state, 8, 9, 42, false), PickerChildStatus::Retired);
        assert_eq!(picker_child_status(&state, 7, 9, 43, false), PickerChildStatus::Retired);

        // Synthetic accepted readbacks in the same session; no network or account IO.
        state.catalog_license_epoch = 9;
        let receipt = |turn, contents: &[AppId]| Some(client::CurrentCatalogLicense {
            owner: 7, epoch: 9, turn, apps: Some(std::sync::Arc::new(contents.iter().copied().collect())),
        });
        state.current_catalog_license = receipt(1, &[]);
        assert_eq!(picker_child_status(&state, 7, 9, 42, false), PickerChildStatus::Retired);
        state.current_catalog_license = receipt(2, &[42]);
        assert_eq!(picker_child_status(&state, 7, 9, 42, false), PickerChildStatus::Present);
        assert_eq!(picker_child_status(&state, 7, 9, 42, true), PickerChildStatus::Retired);
    }

    #[test]
    fn m54l_same_title_child_is_not_game_help_and_late_failure_keeps_return_anchor() {
        use client::{Event, Link, LaunchOutcome, LaunchPhase, LaunchScope};
        let mut state = client::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&Event::Link(Link::Offline));
        let make = |app_id, parent| model::OwnedApp { app_id, parent,
            name: "Same title".into(), kind: "game".into(), ..Default::default() };
        // A child/DLC catalogue row can have the same title and a misleading
        // game kind. It must not gain the independent game-help route.
        state.apply(&Event::Apps(vec![make(42, None), make(43, None), make(44, Some(42))]));
        let (cached, rows) = filtered_owned_games(&state, 7, "same title").unwrap();
        assert_eq!(cached, CatalogProof::Cached);
        assert_eq!(rows.iter().map(|row| row.0).collect::<Vec<_>>(), [42, 43]);
        assert_ne!(rows[0].1, rows[1].1);
        assert_eq!(picker_child_status(&state,7,9,44,false), PickerChildStatus::Retired);
        let row_a = picker_row_id(7,9,cached,42);
        let row_b = picker_row_id(7,9,cached,43);
        assert_ne!(row_a,row_b);
        state.apply(&Event::Link(Link::Online));
        assert_eq!(picker_child_status(&state,7,9,42,false), PickerChildStatus::AwaitingCatalog);
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 10 });
        let report = |turn, apps: Option<std::collections::BTreeSet<AppId>>| Event::CurrentCatalogLicense(
            client::CurrentCatalogLicense { owner:7, epoch:10, turn, apps:apps.map(std::sync::Arc::new) });
        state.apply(&report(1,None));
        state.apply(&report(1,Some([43,44].into_iter().collect())));
        let (proof, rows) = filtered_owned_games(&state,7,"same title").unwrap();
        assert_eq!(proof,CatalogProof::Current(1));
        assert_eq!(rows.iter().map(|row| row.0).collect::<Vec<_>>(),[43]);
        assert_eq!(picker_child_status(&state,7,10,42,false), PickerChildStatus::Retired);
        assert_eq!(picker_child_status(&state,7,10,43,false), PickerChildStatus::Present);
        assert_eq!(picker_child_status(&state,7,10,44,false), PickerChildStatus::Retired);
        assert_ne!(picker_row_id(7,10,proof,43),row_b);

        let a = LaunchScope { owner:7, login_epoch:10, app_id:42, turn:11, phase:LaunchPhase::Prepare };
        let b = LaunchScope { app_id:43, turn:12, ..a };
        state.apply(&Event::Link(Link::Offline));
        state.apply(&Event::LaunchScoped { scope:a, outcome:LaunchOutcome::Begun });
        state.apply(&Event::LaunchScoped { scope:b, outcome:LaunchOutcome::Begun });
        state.apply(&Event::LaunchScoped { scope:a, outcome:LaunchOutcome::Failed("Offline".into()) });
        assert!(detail::launch_failure(&state,7,43).is_none());
        state.apply(&Event::LaunchScoped { scope:b, outcome:LaunchOutcome::Failed("Offline".into()) });
        assert_eq!(detail::launch_failure(&state,7,43).map(|(s,_)|s),Some(b));
        assert!(detail::launch_failure(&state,7,42).is_none());
        let panel = detail::Panel { scope:(7,Some(43)), epoch:10, visit:30,
            install:None, failure:Some(b) };
        let aperture = Rect::from_min_size(pos2(0.0,10.0),vec2(250.0,120.0));
        let opener = Rect::from_min_size(pos2(10.0,44.0),vec2(220.0,40.0));
        let fraction = support_opener_fraction(opener,aperture).unwrap();
        let open = detail::OpenPanel::open_nonempty(panel,Some(fraction),100).unwrap();

        // A new launch retires old details, even if late old results arrive
        // again with identical visible advice. Only Back's anchor survives.
        let next = LaunchScope { turn:13, ..b };
        state.apply(&Event::LaunchScoped { scope:next, outcome:LaunchOutcome::Begun });
        state.apply(&Event::LaunchScoped { scope:b, outcome:LaunchOutcome::Failed("Offline".into()) });
        assert!(detail::launch_failure(&state,7,43).is_none());
        let empty = detail::Panel { failure:None,..panel };
        let (retired,closing) = open.observe(empty,true,101,Some(false)).unwrap();
        assert!(!closing && !retired.current(panel,true,101));
        assert!(retired.observe(detail::Panel {scope:(7,Some(42)),..panel},true,102,Some(true)).is_none());
        let (returned,back) = retired.observe(empty,true,102,Some(true)).unwrap();
        assert!(back && returned.returned);
        assert_eq!(returned.opener_fraction,Some(fraction));
        let shifted = opener.translate(vec2(0.0,-60.0));
        let scroll = support_return_target(shifted,aperture,100.0,fraction).unwrap();
        let restored = shifted.translate(vec2(0.0,100.0-scroll));
        assert_eq!(support_opener_fraction(restored,aperture),Some(fraction));
        assert!(detail::OpenPanel::open_nonempty(empty,None,103).is_none());
    }

    #[test]
    fn w53_support_owned_uninstalled_game_picker_keeps_scope_and_back_anchor() {
        let mut state = client::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".to_owned() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&client::Event::Link(client::Link::Offline));
        assert!(filtered_owned_games(&state, 7, "").is_none());
        let owned = |app_id, kind: &str| model::OwnedApp {
            app_id, name: "Same title".to_owned(), kind: kind.to_owned(), ..Default::default()
        };
        state.apply(&client::Event::Apps(vec![owned(42, "game"), owned(43, "game"), owned(44, "tool")]));
        let (proof, rows) = filtered_owned_games(&state, 7, "same title").unwrap();
        assert_eq!(proof, CatalogProof::Cached);
        assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), [42, 43]);
        assert_ne!(rows[0].1, rows[1].1);
        assert_eq!(filtered_owned_games(&state, 7, "43").unwrap().1[0].0, 43);
        assert!(filtered_owned_games(&state, 7, "different").unwrap().1.is_empty());
        assert!(filtered_owned_games(&state, 8, "").is_none());

        state.apply(&client::Event::Link(client::Link::Online));
        assert!(filtered_owned_games(&state, 7, "").is_none());
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 10 });
        let license = |apps: Option<std::collections::BTreeSet<AppId>>| client::Event::CurrentCatalogLicense(
            client::CurrentCatalogLicense { owner: 7, epoch: 10, turn: 1, apps: apps.map(std::sync::Arc::new) }
        );
        state.apply(&license(None));
        state.apply(&license(Some([42].into_iter().collect())));
        assert!(still_owned(&state, 7, 42));
        assert!(!still_owned(&state, 7, 43));

        let mut bp = BigPicture::default();
        bp.open(Page::Support(7, None), 1.0);
        let parent_visit = bp.page_focus_epoch;
        let row = picker_row_id(7, 10, CatalogProof::Current(1), 42);
        assert_ne!(row, picker_row_id(7, 10, CatalogProof::Current(2), 42));
        bp.focus.current = Some(row);
        bp.open(Page::Support(7, Some(42)), 2.0);
        let picker = OwnedPicker { owner: 7, epoch: 10, depth: bp.stack.len() - 1, visit: parent_visit,
            query: "same title".to_owned(), offset: 0, painted: None, child: Some(PickedGame {
                id: 42, child_visit: bp.page_focus_epoch, fraction: Some(0.25), retired: false,
            }) };
        bp.back(3.0);
        assert!(picker.returning(7, bp.stack.len(), bp.page_focus_epoch));
        assert_eq!(picker.query, "same title");
        assert_eq!(bp.page(), Page::Support(7, None));
        assert_eq!(bp.focus.current, Some(row));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        for scale in [1.0, 1.42] {
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(470.0 * scale, 330.0 * scale));
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.current = Some(row);
                bp.focus.begin(ui, None, true);
                fence_picker_input(&mut bp);
                let hit = support_hit(&mut bp.focus, ui, row,
                    Rect::from_min_size(pos2(15.0, 100.0), vec2(400.0, 62.0 * scale)));
                assert!(hit.focused && !hit.activated);
                assert!(restore_opener_placement(&mut bp, row, ui.clip_rect(), 135.0, 0.25));
            });
            textures.finish(&mut out);
        }
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".to_owned() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 11 });
        assert!(!still_owned(&state, 7, 42));
        let replacement = picker_row_id(7, state.launch_epoch, CatalogProof::Cached, 42);
        assert_ne!(replacement, row);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 360.0));
        let bounds = Rect::from_min_size(pos2(24.0, 90.0), vec2(380.0, 72.0));
        let pos = bounds.center();
        let button = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        for (id, events, hit) in [
            (row, vec![], false),
            (row, vec![egui::Event::PointerMoved(pos), button(true)], false),
            (replacement, vec![button(false)], false),
            (replacement, vec![button(true)], false),
            (replacement, vec![button(false)], true),
        ] {
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), events, ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                assert_eq!(support_hit(&mut bp.focus, ui, id, bounds).activated, hit);
                bp.focus.end(&[id], id);
            });
            textures.finish(&mut out);
        }
        state.apply(&client::Event::LoggedIn { steam_id: 8, account: "replacement".to_owned() });
        assert!(filtered_owned_games(&state, 7, "").is_none());
    }

    #[test]
    fn w53_support_review_blocks_odin_opener_and_preserves_safe_fallback() {
        let scope = (7, Some(42));
        let mut review = SupportReview { scope, login_epoch: 9, visit: 2, armed: 3,
            topic: SupportTopic::General, opener_fraction: None, shown: Some(4), last_seen: 4, browser_blocked: false };
        assert!(ReviewAction::Open.visible(review.topic, false));
        assert!(review.observe_browser_capability(true, 5));
        assert_eq!(review_action(review.shown.unwrap(), 5, true, false, true, false), None);
        assert!(!ReviewAction::Open.visible(review.topic, review.browser_blocked));
        assert!(ReviewAction::Cancel.visible(review.topic, review.browser_blocked));
        assert!(ReviewAction::Copy.visible(review.topic, review.browser_blocked));
        assert!(!ReviewAction::Copy.visible(SupportTopic::Refund, review.browser_blocked));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 360.0));
        let open = support_key(scope, "open");
        let cancel = support_key(scope, "cancel");
        let copy = support_key(scope, "copy");
        let row = |i| Rect::from_min_size(pos2(15.0, 33.0 + 86.0 * i as f32), vec2(392.0, 64.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut before = ctx.run_ui(input.clone(), |ui| {
            bp.focus.current = Some(open);
            bp.focus.begin(ui, None, false);
            assert!(!support_hit(&mut bp.focus, ui, open, row(1)).activated);
        });
        textures.finish(&mut before);
        let mut blocked = ctx.run_ui(input.clone(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(open));
            fence_picker_input(&mut bp);
            bp.focus.redirect_direction(cancel);
            let registered = [ReviewAction::Cancel, ReviewAction::Open, ReviewAction::Copy].into_iter()
                .filter(|action| action.visible(review.topic, review.browser_blocked))
                .enumerate().map(|(i, action)| {
                    let id = support_key(scope, action.row());
                    assert!(!support_hit(&mut bp.focus, ui, id, row(i)).activated);
                    id
                }).collect::<Vec<_>>();
            assert_eq!(registered, [cancel, copy]);
        });
        textures.finish(&mut blocked);
        let mut usable = ctx.run_ui(input, |ui| {
            bp.focus.current = Some(copy);
            bp.focus.begin(ui, None, true);
            assert!(support_hit(&mut bp.focus, ui, copy, row(1)).activated);
            assert_eq!(review_action(review.shown.unwrap(), 6, true, false, false, true), Some(ReviewAction::Copy));
            assert_eq!(review.topic.url(scope.1).as_deref(), Some("https://help.steampowered.com/en/wizard/HelpWithGame/?appid=42"));
        });
        textures.finish(&mut usable);
    }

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
    fn m46a_compact_support_reveals_translated_actions_before_activation() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ui::install_fonts(&ctx);
        let mut bp = BigPicture::default();
        let theme = ui::Theme::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(512.0, 340.0));
        let clip = Rect::from_min_size(pos2(28.0, 60.0), vec2(220.0, 76.0));
        let scale = 1.5;
        assert!(paint::row_height(62.0, scale) > clip.height());
        for (tag, label, badge) in [
            ("back", "Back", "Aurora"),
            ("back", "Zurück", "Aurora"),
            ("cancel", "Annuler", "Aurora"),
            ("open", "Im Browser öffnen", "↗"),
            ("copy", "Copier le lien", "Aurora"),
        ] {
            let id = support_key((7, Some(42)), tag);
            let mut height = None;
            for (top, expected) in [(clip.top() + 45.0, false), (clip.top(), true)] {
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        focused: true,
                        ..Default::default()
                    },
                    |ui| {
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(clip));
                        child.set_clip_rect(clip);
                        let mut y = top;
                        bp.focus.current = Some(id);
                        bp.focus.begin(&child, None, true);
                        let hit = compact_support_row(
                            &mut bp, &child, &theme, clip, 0.0, scale, id, &mut y, "i", label, badge,
                        );
                        let (row, place) = bp.focus.focused().expect("registered support action");
                        assert_eq!(place, Place::Page);
                        assert!(hit.focused);
                        assert_eq!(clip.contains_rect(row), expected);
                        assert_eq!(hit.activated, expected);
                        assert!((paint::MIN_HIT_TARGET_PX..=clip.height()).contains(&row.height()));
                        assert_eq!(*height.get_or_insert(row.height()), row.height());
                        bp.focus.end(&[id], id);
                    },
                );
                textures.finish(&mut out);
            }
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
    fn m57g_long_review_scroll_is_skin_independent_and_retired_category_never_restores() {
        let scope = (7, Some(42));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, 720.0));
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let mut textures = FrameTextures::default();
        let paragraphs = [
            "First: check the installation and read the exact reported issue before making changes.",
            "Second: the network is unavailable. Read this local explanation without opening any external service.",
            "Third: the last verification did not establish the game folder. Return without issuing a new request.",
        ];
        for (topic, prior_fraction) in [(SupportTopic::General, 0.25_f32), (SupportTopic::Refund, 0.75)] {
            let opener = support_key(scope, topic.row());
            let mut old_row = None;
            let mut reflow_row = None;
            let clip1 = Rect::from_min_size(pos2(24.0, 80.0), vec2(460.0, 260.0));
            let clip2 = Rect::from_min_size(pos2(24.0, 60.0), vec2(260.0, 180.0));
            for (scale, clip, target) in [(1.0_f32, clip1, &mut old_row), (1.5, clip2, &mut reflow_row)] {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let mut y = clip.top();
                    let mut prior = y;
                    for text in paragraphs {
                        let block = local_text(ui.painter(), pos2(clip.left() + 12.0, y),
                            clip.width() - 24.0, scale, Color32::WHITE, text);
                        assert!(block.top() >= prior && block.height() > 21.0 * scale);
                        prior = block.bottom();
                        y = prior + 14.0 * scale;
                    }
                    let layout = layout_support_row(ui.painter(), clip.width() - 24.0, scale,
                        clip.height(), topic.title(), "Aurora");
                    let row = Rect::from_min_size(pos2(clip.left() + 12.0, y), vec2(clip.width() - 24.0, layout.height));
                    assert!(row.top() > prior);
                    assert_eq!(layout.label.text(), topic.title());
                    assert!(layout.height <= clip.height());
                    *target = Some(row);
                });
                textures.finish(&mut out);
            }
            let row = old_row.unwrap();
            let anchored = row.translate(vec2(0.0,
                clip1.top() + (clip1.height() - row.height()) * prior_fraction - row.top()));
            let captured = review_opener_fraction(Some(opener), opener, Some((anchored, Place::Page)), clip1);
            assert!((captured.unwrap() - prior_fraction).abs() < 1e-4);
            assert_eq!(review_opener_fraction(Some(support_key(scope, "back")), opener,
                Some((anchored, Place::Page)), clip1), None);
            assert_eq!(review_opener_fraction(Some(opener), opener, Some((anchored, Place::Bar)), clip1), None);
            assert_eq!(review_opener_fraction(Some(opener), opener,
                Some((anchored.translate(vec2(0.0, clip1.height())), Place::Page)), clip1), None);

            let review = SupportReview { scope, login_epoch: 9, visit: 13, armed: 100,
                topic, opener_fraction: captured, shown: Some(101), last_seen: 102, browser_blocked: false };
            // An offline external opener is never restored, even when its
            // geometry is unchanged. A new game/login/visit cannot inherit the
            // old category's return target after its delayed readback.
            for (live_scope, epoch, visit, available) in [
                (scope, 9, 13, false), (scope, 10, 13, true),
                ((7, Some(43)), 9, 13, true), (scope, 9, 14, true),
            ] {
                assert!(review_return_placement(review, live_scope, epoch, visit, available).is_none());
            }
            let (returned_topic, fraction) = review_return_placement(review, scope, 9, 13, true).unwrap();
            assert_eq!(returned_topic, topic);
            let paint_scroll = 850.0;
            let painted = reflow_row.unwrap().translate(vec2(0.0, -paint_scroll));
            let actual_target = support_return_target(painted, clip2, paint_scroll, fraction).unwrap();
            let revealed = painted.translate(vec2(0.0, paint_scroll - actual_target));
            assert!(clip2.contains_rect(revealed));
            assert!((support_opener_fraction(revealed, clip2).unwrap() - prior_fraction).abs() < 1e-4);
            assert!((actual_target - paint_scroll).abs() > 1.0);
            // The local read-only diagnostic may retain its own Back anchor
            // while the external review is unavailable; no stale result can
            // turn it into a new category or reopen retired details.
            let panel = detail::Panel { scope, epoch: 9, visit: 13,
                install: Some(detail::InstallIssue::FolderUnavailable), failure: None };
            let opened = detail::OpenPanel::open_nonempty(panel, captured, 200).unwrap();
            let offline = detail::Panel { install: None, ..panel };
            let (retired, closing) = opened.observe(offline, true, 201, Some(false)).unwrap();
            assert!(!closing && !retired.current(panel, true, 201));
            let (returned, closing) = retired.observe(offline, true, 202, Some(true)).unwrap();
            assert!(closing && returned.returned && returned.opener_fraction == captured);
            assert!(retired.observe(detail::Panel { visit: 14, ..panel }, true, 202, Some(true)).is_none());
            assert!(retired.observe(detail::Panel { scope: (7, Some(43)), ..panel }, true, 202, Some(true)).is_none());
        }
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
                    browser_blocked: false,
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
            browser_blocked: false,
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
            browser_blocked: false,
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
            browser_blocked: false,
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

    fn collect_shape_text(shape: &egui::Shape, into: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(run) => into.push(run.galley.job.text.clone()),
            egui::Shape::Vec(shapes) => {
                for child in shapes {
                    collect_shape_text(child, into);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn w53_m43c_support_detail_b_retires_result_then_restores_exact_picker_chain() {
        let scope = (7, Some(42));
        let mut bp = BigPicture::default();
        bp.open(Page::Support(7, None), 1.0);
        let picked = picker_row_id(7, 9, CatalogProof::Cached, 42);
        bp.focus.current = Some(picked);
        bp.open(Page::Support(scope.0, scope.1), 2.0);
        let visit = bp.page_focus_epoch;
        let panel = detail::Panel { scope, epoch: 9, visit,
            install: Some(detail::InstallIssue::Incomplete), failure: None };
        let expired = detail::Panel { install: None, ..panel };
        let open = detail::OpenPanel::open(panel, Some(0.25), 100);
        bp.support_local_detail_back = Some((scope, visit, false));
        let close = support_key(scope, "local-details-back");
        let opener = support_key(scope, "local-details");
        bp.focus.current = Some(close);

        // Real Back always marks this same detail for one pop by the page.
        // A second call in the pending batch still cannot pop the game page.
        bp.back(3.0);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Support(scope.0, scope.1));
        let back = bp.support_local_detail_back.take()
            .map(|(bound, epoch, closing)| bound == scope && epoch == visit && closing);
        let (retained, returning) = open.observe(expired, true, 101, back).unwrap();
        assert!(returning && retained.returned && !retained.current(expired, true, 101));

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 154.0));
        let aperture = Rect::from_min_size(pos2(0.0, 35.0), vec2(260.0, 55.0));
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut observed = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(aperture);
            bp.focus.begin(ui, None, true);
            detail::restore_local_focus(&mut bp, opener);
            let mut y = -30.0;
            let hit = steam_support_row(&mut bp, ui, screen, 14.0, 1.5, opener, &mut y,
                icons::INFO, "Details", "");
            let positioned = retained.opener_fraction.is_some_and(|fraction| {
                restore_opener_placement(&mut bp, opener, aperture, 220.0, fraction)
            });
            observed = Some((hit.focused, hit.activated, positioned));
        });
        textures.finish(&mut out);
        assert_eq!(observed, Some((true, false, true)));
        assert!(bp.support_pending.is_none());
        assert_eq!(bp.focus.current, Some(opener));
        bp.back(4.0);
        assert_eq!(bp.page(), Page::Support(7, None));
        assert_ne!(bp.page_focus_epoch, visit);
        assert_eq!(bp.focus.current, Some(picked));
    }

    #[test]
    fn w53_support_picker_b_back_survives_nested_manage_visit_and_unfocused_return() {
        struct LangGuard(i18n::Lang);
        impl Drop for LangGuard {
            fn drop(&mut self) { i18n::set_language(self.0); }
        }
        let _lang_guard = LangGuard(i18n::language());

        let make_state = |owner: SteamId, epoch: u64, licensed: &[AppId]| {
            let mut state = client::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: owner, account: "fixture".to_owned() });
            state.apply(&client::Event::LaunchEpoch { owner, epoch });
            state.apply(&client::Event::Link(client::Link::Online));
            let apps = (1..=10).map(|i| model::OwnedApp {
                app_id: 100 + i,
                name: format!("Alpha Game {i:02}"),
                kind: "game".to_owned(),
                ..Default::default()
            }).collect();
            state.apply(&client::Event::Apps(apps));
            let apps = std::sync::Arc::new(licensed.iter().copied().collect());
            let license = |turn, apps| client::Event::CurrentCatalogLicense(
                client::CurrentCatalogLicense { owner, epoch, turn, apps },
            );
            // A catalogue completion only proves ownership in the open request's turn.
            state.apply(&license(1, Some(std::sync::Arc::clone(&apps))));
            assert!(filtered_owned_games(&state, owner, "alpha").is_none());
            state.apply(&license(1, None));
            state.apply(&license(2, Some(std::sync::Arc::clone(&apps))));
            assert!(filtered_owned_games(&state, owner, "alpha").is_none());
            state.apply(&license(1, Some(apps)));
            assert_eq!(
                filtered_owned_games(&state, owner, "alpha").unwrap().0,
                CatalogProof::Current(1),
            );
            state
        };

        let all_ids: Vec<AppId> = (101..=110).collect();
        let target_app: AppId = 108; // Page 2 (index 7 >= PICKER_PAGE == 6)

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            for scale in [1.0_f32, 1.42, 1.5] {
                let owner: SteamId = 7;
                let epoch: u64 = 10;
                let state = make_state(owner, epoch, &all_ids);
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0 * scale, 1000.0 * scale));
                let canvas = SupportCanvas {
                    view: screen,
                    pad: 24.0 * scale,
                    s: scale,
                    now: 5.0,
                    text: SpPalette::HIGH_EMPHASIS,
                    steam_skin: true,
                };
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::Support(owner, None), 1.0);
                let parent_visit = bp.page_focus_epoch;
                let parent_depth = bp.stack.len();

                // Enter Support(owner, Some(target_app)) (visit=N), then Manage (N+1),
                // B back to Support(owner, Some(target_app)) (N+2), B back to Support(owner, None) (N+3).
                bp.open(Page::Support(owner, Some(target_app)), 2.0);
                let child_visit = bp.page_focus_epoch;
                let seeded = OwnedPicker {
                    owner,
                    epoch,
                    visit: parent_visit,
                    depth: parent_depth,
                    query: "alpha".to_owned(),
                    offset: PICKER_PAGE,
                    child: Some(PickedGame {
                        id: target_app,
                        child_visit,
                        fraction: Some(0.35),
                        retired: false,
                    }),
                    painted: None,
                };
                ctx.data_mut(|d| d.insert_temp(picker_state_id(), seeded));

                bp.open(Page::GameManage(target_app), 3.0);
                assert_eq!(bp.page_focus_epoch, child_visit.wrapping_add(1));
                bp.back(4.0);
                assert_eq!(bp.page(), Page::Support(owner, Some(target_app)));
                assert_eq!(bp.page_focus_epoch, child_visit.wrapping_add(2));
                bp.back(5.0);
                assert_eq!(bp.page(), Page::Support(owner, None));
                assert_eq!(bp.stack.len(), parent_depth);
                assert_eq!(bp.page_focus_epoch, child_visit.wrapping_add(3));

                let stored = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert!(stored.returning(owner, bp.stack.len(), bp.page_focus_epoch));
                assert!(!stored.returning(owner + 1, bp.stack.len(), bp.page_focus_epoch));
                assert!(!stored.returning(owner, bp.stack.len() + 1, bp.page_focus_epoch));
                assert!(!stored.returning(owner, bp.stack.len(), child_visit));

                // 1) Unfocused / occluded return frame (!active): must still draw list
                // in disabled state and must not consume the child receipt or alter scroll/focus.
                bp.focus.current = None;
                bp.scroller("page").target = 999.0;
                let mut y_unfocused = 40.0 * scale;
                let mut out_unfocused = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: false, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut r = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                            steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                        };
                        let opened = draw_owned_picker_with(
                            &mut bp, ui, &state, canvas, -120.0, &mut y_unfocused, owner, false, &mut h, &mut r,
                        );
                        assert!(!opened);
                    },
                );
                textures.finish(&mut out_unfocused);
                let mut unfocused_texts = Vec::new();
                for shape in &out_unfocused.shapes {
                    collect_shape_text(&shape.shape, &mut unfocused_texts);
                }
                assert!(y_unfocused > 40.0 * scale);
                assert!(unfocused_texts.iter().any(|s| s == t!("Help with a game")));
                assert!(unfocused_texts.iter().any(|s| s.contains("Alpha Game 08")));
                assert_eq!(bp.focus.current, None);
                assert_eq!(bp.scroller("page").target, 999.0);
                let held = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert!(held.child.is_some());
                assert_eq!(held.query, "alpha");
                assert_eq!(held.offset, PICKER_PAGE);

                // Active but awaiting authenticated catalogue: the return remains
                // held rather than falling back or consuming the original anchor.
                let mut awaiting = make_state(owner, epoch, &all_ids);
                awaiting.current_catalog_license = None;
                let mut y_wait = 40.0 * scale;
                let mut painted_rows = 0;
                let mut opened = None;
                let mut out_wait = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        opened = Some(draw_owned_picker_with(
                            &mut bp, ui, &awaiting, canvas, -120.0, &mut y_wait, owner, true,
                            &mut |_, _, _| {},
                            &mut |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                                painted_rows += 1;
                                steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                            },
                        ));
                    },
                );
                textures.finish(&mut out_wait);
                let held = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert_eq!(opened, Some(false));
                assert_eq!(painted_rows, 0);
                assert_eq!(held.child.unwrap().id, target_app);
                assert_eq!(held.query, "alpha");
                assert_eq!(held.offset, PICKER_PAGE);
                assert_eq!(bp.focus.current, None);
                assert_eq!(bp.scroller("page").target, 999.0);

                // 2) Active return frame: consumes receipt, restores query, page offset,
                // target game row focus, and exact restore_opener_placement scroll target.
                let expected_row = picker_row_id(owner, epoch, CatalogProof::Current(1), target_app);
                let mut y_active = 40.0 * scale;
                let mut out_active = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut r = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                            steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                        };
                        let opened = draw_owned_picker_with(
                            &mut bp, ui, &state, canvas, -120.0, &mut y_active, owner, true, &mut h, &mut r,
                        );
                        assert!(!opened);
                    },
                );
                textures.finish(&mut out_active);
                let consumed = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert_eq!(consumed.query, "alpha");
                assert_eq!(consumed.offset, PICKER_PAGE);
                assert!(consumed.child.is_none());
                assert_eq!(consumed.visit, bp.page_focus_epoch);
                assert_eq!(bp.focus.current, Some(expected_row));
                assert!((bp.scroller("page").target - 999.0).abs() > 1.0);
                assert!(!bp.focus.moved);

                // 3) Retired child boundary falls back safely to Back without applying old scroll.
                let back = support_key((owner, None), "back");
                let retired_visit = bp.page_focus_epoch;
                bp.open(Page::Support(owner, Some(target_app)), 6.0);
                let retired_child_visit = bp.page_focus_epoch;
                ctx.data_mut(|d| {
                    d.insert_temp(picker_state_id(), OwnedPicker {
                        owner,
                        epoch,
                        visit: retired_visit,
                        depth: parent_depth,
                        query: "alpha".to_owned(),
                        offset: PICKER_PAGE,
                        child: Some(PickedGame {
                            id: target_app,
                            child_visit: retired_child_visit,
                            fraction: Some(0.35),
                            retired: true,
                        }),
                        painted: None,
                    });
                });
                bp.open(Page::GameManage(target_app), 7.0);
                bp.back(8.0);
                bp.back(9.0);
                bp.scroller("page").target = 777.0;
                let mut y_retired = 40.0 * scale;
                let mut out_retired = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut r = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                            steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                        };
                        draw_owned_picker_with(
                            &mut bp, ui, &state, canvas, -120.0, &mut y_retired, owner, true, &mut h, &mut r,
                        );
                    },
                );
                textures.finish(&mut out_retired);
                assert_eq!(bp.focus.current, Some(back));
                assert_eq!(bp.scroller("page").target, 777.0);

                // 4) Relogin (new epoch) clears query/offset and redirects focus to Back.
                let relogin_state = make_state(owner, epoch + 1, &all_ids);
                let relogin_visit = bp.page_focus_epoch;
                bp.open(Page::Support(owner, Some(target_app)), 10.0);
                let relogin_child_visit = bp.page_focus_epoch;
                ctx.data_mut(|d| {
                    d.insert_temp(picker_state_id(), OwnedPicker {
                        owner,
                        epoch,
                        visit: relogin_visit,
                        depth: parent_depth,
                        query: "alpha".to_owned(),
                        offset: PICKER_PAGE,
                        child: Some(PickedGame {
                            id: target_app,
                            child_visit: relogin_child_visit,
                            fraction: Some(0.35),
                            retired: false,
                        }),
                        painted: None,
                    });
                });
                bp.open(Page::GameManage(target_app), 11.0);
                bp.back(12.0);
                bp.back(13.0);
                let mut y_relogin = 40.0 * scale;
                let mut out_relogin = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut r = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                            steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                        };
                        draw_owned_picker_with(
                            &mut bp, ui, &relogin_state, canvas, -120.0, &mut y_relogin, owner, true, &mut h, &mut r,
                        );
                    },
                );
                textures.finish(&mut out_relogin);
                let reset_relogin = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert!(reset_relogin.query.is_empty());
                assert_eq!(reset_relogin.offset, 0);
                assert!(reset_relogin.child.is_none());
                assert_eq!(bp.focus.current, Some(back));

                // 5) Account switch (new owner) clears query/offset/child completely.
                let other_owner: SteamId = 8;
                let other_state = make_state(other_owner, epoch + 1, &all_ids);
                ctx.data_mut(|d| {
                    d.insert_temp(picker_state_id(), OwnedPicker {
                        owner,
                        epoch: epoch + 1,
                        visit: bp.page_focus_epoch,
                        depth: parent_depth,
                        query: "alpha".to_owned(),
                        offset: PICKER_PAGE,
                        child: Some(PickedGame {
                            id: target_app,
                            child_visit: bp.page_focus_epoch.wrapping_sub(1),
                            fraction: Some(0.35),
                            retired: false,
                        }),
                        painted: None,
                    });
                });
                let mut y_switch = 40.0 * scale;
                let mut out_switch = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut r = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str, badge: &str| {
                            steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, badge)
                        };
                        draw_owned_picker_with(
                            &mut bp, ui, &other_state, canvas, 0.0, &mut y_switch, other_owner, true, &mut h, &mut r,
                        );
                    },
                );
                textures.finish(&mut out_switch);
                let reset_switch = ctx.data(|d| d.get_temp::<OwnedPicker>(picker_state_id())).unwrap();
                assert_eq!(reset_switch.owner, other_owner);
                assert!(reset_switch.query.is_empty());
                assert_eq!(reset_switch.offset, 0);
                assert!(reset_switch.child.is_none());
            }
        }
    }

    #[test]
    fn w53_ingame_support_uses_middle_dot_separator_without_mojibake() {
        struct LangGuard(i18n::Lang);
        impl Drop for LangGuard {
            fn drop(&mut self) { i18n::set_language(self.0); }
        }
        let _lang_guard = LangGuard(i18n::language());

        let owner: SteamId = 7;
        let app: AppId = 42;
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = owner;
        state.launch_epoch = 9;
        state.playing = Some(app);
        state.playing_revision = 3;
        state.link = client::Link::Online;
        let local_games = vec![model::InstalledGame {
            app_id: app,
            name: "Synthetic In-Game Fixture".to_owned(),
            install_dir: std::path::PathBuf::from("synthetic-game"),
            library: std::path::PathBuf::from("synthetic-lib"),
            size_on_disk: 1024,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        }];

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            let expected_main = format!("{} · {}", t!("Steam Support"), t!("Available in the launcher"));
            let expected_detail = format!("{} · {}", t!("Installed files"), i18n::tr_dyn(InstallState::Installed.label()));

            for scale in [1.0_f32, 1.42, 1.5] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0 * scale, 720.0 * scale));
                let canvas = SupportCanvas {
                    view: screen,
                    pad: 24.0 * scale,
                    s: scale,
                    now: 2.0,
                    text: SpPalette::HIGH_EMPHASIS,
                    steam_skin: true,
                };
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.open(Page::Support(owner, Some(app)), 1.0);
                let route_id = Id::unique(("support-ingame-copy-test", lang as u8, scale.to_bits()));

                // Main in-game support view
                let mut out_main = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut c = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str| {
                            let top_y = *y;
                            let hit = steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, "");
                            let left = canvas.view.left() + canvas.pad;
                            let width = (canvas.view.width() - 2.0 * canvas.pad).max(1.0);
                            let gap = (12.0 * canvas.s).max(8.0);
                            let row = Rect::from_min_max(pos2(left, top_y), pos2(left + width, *y - gap));
                            (hit.activated, row)
                        };
                        let height = in_game_page_with(
                            &mut bp, ui, &state, &local_games, canvas, 0.0, (owner, Some(app)), true, route_id,
                            &mut h, &mut c,
                        );
                        assert!(height > 0.0);
                    },
                );
                textures.finish(&mut out_main);
                let mut main_texts = Vec::new();
                for shape in &out_main.shapes {
                    collect_shape_text(&shape.shape, &mut main_texts);
                }
                assert!(main_texts.iter().any(|s| s == &expected_main));
                assert!(main_texts.iter().all(|s| !s.contains('\u{8def}')));

                // Detail in-game support view
                let mut route = detail::GameVisit::observe(None, bp.page_focus_epoch, &state, owner, Some(app));
                route.details = true;
                ctx.data_mut(|d| d.insert_temp(route_id, route));
                let mut out_detail = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() },
                    |ui| {
                        bp.focus.begin(ui, None, false);
                        let mut h = |ui: &Ui, y: &mut f32, title: &str| {
                            let r = local_text(
                                ui.painter(),
                                pos2(canvas.view.left() + canvas.pad, *y),
                                (canvas.view.width() - 2.0 * canvas.pad).max(1.0),
                                canvas.s,
                                SpPalette::HIGH_EMPHASIS,
                                title,
                            );
                            *y = r.bottom() + 12.0 * canvas.s;
                        };
                        let mut c = |bp: &mut BigPicture, ui: &Ui, id: Id, y: &mut f32, icon: &str, label: &str| {
                            let top_y = *y;
                            let hit = steam_support_row(bp, ui, canvas.view, canvas.pad, canvas.s, id, y, icon, label, "");
                            let left = canvas.view.left() + canvas.pad;
                            let width = (canvas.view.width() - 2.0 * canvas.pad).max(1.0);
                            let gap = (12.0 * canvas.s).max(8.0);
                            let row = Rect::from_min_max(pos2(left, top_y), pos2(left + width, *y - gap));
                            (hit.activated, row)
                        };
                        let height = in_game_page_with(
                            &mut bp, ui, &state, &local_games, canvas, 0.0, (owner, Some(app)), true, route_id,
                            &mut h, &mut c,
                        );
                        assert!(height > 0.0);
                    },
                );
                textures.finish(&mut out_detail);
                let mut detail_texts = Vec::new();
                for shape in &out_detail.shapes {
                    collect_shape_text(&shape.shape, &mut detail_texts);
                }
                assert!(detail_texts.iter().any(|s| s == &expected_detail));
                assert!(detail_texts.iter().all(|s| !s.contains('\u{8def}')));
            }
        }
    }
}
