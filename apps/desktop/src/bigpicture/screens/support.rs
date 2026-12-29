//! Read-only game and account help. Never load tickets or enter the profile editor.
use super::*;
use super::super::steam_skin::SpPalette;
use egui::{Stroke, StrokeKind};
use model::{InstallState, SteamId, Visibility};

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
    visit: u64,
    armed: u64,
    topic: SupportTopic,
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

fn restore_focus_after_consent(bp: &mut BigPicture, scope: (SteamId, Option<AppId>), topic: SupportTopic) {
    // A closing review owns the pending input, not the newly uncovered row.
    bp.focus.take_press();
    bp.focus.redirect_direction(support_key(scope, topic.row()));
}

fn restore_unlatched_review(
    bp: &mut BigPicture,
    review: SupportReview,
    scope: (SteamId, Option<AppId>),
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
        if opener_present {
            restore_focus_after_consent(bp, scope, review.topic);
        } else {
            // Going offline or entering a game can remove the browser row
            // and revoke its consent in the same draw. Reveal the safe Back
            // row instead; the closing input cannot act on it.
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

fn stack_badge(width: f32, label_px: f32, badge_px: f32, scale: f32) -> bool {
    badge_px > 0.0 && width < label_px + badge_px + 92.0 * scale
}

fn support_hit(focus: &mut super::super::focus::Focus, ui: &Ui, id: Id, rect: Rect) -> Hit {
    // A scrolled-off row still participates in controller navigation. A
    // clipped browser/copy action can only reveal itself, never dispatch.
    let full = rect.is_positive() && rect.is_finite() && ui.clip_rect().contains_rect(rect)
        && ui.is_visible() && !ui.is_sizing_pass() && !ui.ctx().will_discard();
    let mut hit = focus.item(ui, id, rect, if full { ui.clip_rect() } else { Rect::NOTHING }, Place::Page);
    hit.activated &= full;
    hit
}

fn support_row(
    bp: &mut BigPicture,
    ui: &Ui,
    f: &Frame,
    id: Id,
    rect: Rect,
    icon: &str,
    label: &str,
    badge: &str,
) -> Hit {
    if !f.is_steam_skin() {
        return compact_row(bp, ui, f, id, rect, icon, label, badge);
    }
    let s = f.s;
    let hit = support_hit(&mut bp.focus, ui, id, rect);
    suppress_outer_ring_if_steam(bp, true, hit.focused);
    let p = ui.painter();
    let r = paint::radius(2.0 * s);
    let (fill, ink, sub_ink, border, icon_color) = steam_row_colors(hit.focused);
    p.rect_filled(rect, r, fill);
    p.rect_stroke(rect, r, Stroke::new(1.0, border), StrokeKind::Inside);
    let cy = rect.center().y;
    let icon_x = rect.left() + 18.0 * s;
    p.text(
        pos2(icon_x, cy),
        Align2::LEFT_CENTER,
        icon,
        w::font(19.0 * s),
        icon_color,
    );
    // Use two text lanes when the measured caption and badge cannot share one.
    // The entire original card remains one navigation target.
    let label_width = paint::text_width(p, label, w::font_semibold(18.0 * s));
    let badge_width = paint::text_width(p, badge, w::font_semibold(15.0 * s));
    if stack_badge(rect.width(), label_width, badge_width, s) {
        let x = (icon_x + 30.0 * s).min(rect.right());
        let available = (rect.right() - x - 12.0 * s).max(1.0);
        paint::line(p, pos2(x, cy - 10.0 * s), Align2::LEFT_CENTER,
            label, w::font_semibold(18.0 * s), ink, available);
        paint::line(p, pos2(x, cy + 12.0 * s), Align2::LEFT_CENTER,
            badge, w::font_semibold(15.0 * s), sub_ink, available);
        return hit;
    }
    let badge_w = if badge.is_empty() {
        0.0
    } else {
        // stack_badge already reserved the measured label. A fixed 35%
        // cap could still truncate the external-browser disclosure.
        let max_badge_w = (rect.width() - label_width - 88.0 * s).max(1.0);
        let bw = paint::text_width(p, badge, w::font_semibold(15.0 * s)).min(max_badge_w);
        paint::line(
            p,
            pos2(rect.right() - 16.0 * s, cy),
            Align2::RIGHT_CENTER,
            badge,
            w::font_semibold(15.0 * s),
            sub_ink,
            max_badge_w,
        );
        bw + 24.0 * s
    };
    let text_x = icon_x + 30.0 * s;
    paint::line(
        p,
        pos2(text_x, cy),
        Align2::LEFT_CENTER,
        label,
        w::font_semibold(18.0 * s),
        ink,
        (rect.right() - text_x - badge_w - 16.0 * s).max(1.0),
    );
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

pub(super) fn page(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, top: f32, owner: SteamId, app: Option<AppId>) -> f32 {
    let state = &f.app.state;
    let review_id = Id::unique("support-review-topic");
    if f.app.demo || super::super::identity::viewer(state) != Some(owner) || app == Some(0) {
        bp.support_pending = None;
        ui.data_mut(|d| d.remove::<SupportReview>(review_id));
        bp.back(f.now);
        return 0.0;
    }
    super::paint_steam_viewport_bg(ui, f, top);
    let online = state.online();
    let page_active = !f.app.exiting
        && bp.active
        && ui.is_enabled()
        && !bp.launch_dialog
        && bp.menu.is_none()
        && bp.quick_access.is_none()
        && super::super::handoff::focused(ui.ctx());
    let opener_present = online && !bp.in_game();
    let allow = opener_present && page_active;
    let scope = (owner, app);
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
    let row_h = (62.0 * s).max(44.0);
    let row_step = row_h + (12.0 * s).max(8.0);
    let row = |y| Rect::from_min_size(pos2(left, y), vec2(width, row_h));
    let line = |y: &mut f32, text: &str| {
        let color = if f.is_steam_skin() {
            SpPalette::GREYNEUTRAL_12
        } else {
            f.t.text
        };
        let r = paint::wrapped(ui.painter(), pos2(left, *y), text, w::font(21.0 * s), color, width, usize::MAX);
        *y = r.bottom() + 14.0 * s;
    };
    let key = |tag: &'static str| support_key(scope, tag);
    // Global B clears the latch before this page draws. Consume its UI-only
    // record once to restore the real opener and let the host reveal that row.
    // This record alone cannot authorize Open or Copy.
    let review = ui.data(|d| d.get_temp::<SupportReview>(review_id));
    if bp.support_pending.is_none() && let Some(closed) = review {
        ui.data_mut(|d| d.remove::<SupportReview>(review_id));
        if restore_unlatched_review(bp, closed, scope, frame, page_active, opener_present) {
            ui.ctx().request_repaint();
        }
    }
    if let Some((_, first)) = bp.support_pending {
        let Some(mut review) = review.filter(|r| r.scope == scope && r.armed == first && r.visit == bp.page_focus_epoch) else {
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
            row(y),
            EntryKind::Local.icon(icons::CARET_LEFT),
            t!("Cancel"),
            EntryKind::Local.badge(t!("Aurora")),
        )
        .activated;
        y += row_step;
        let open = support_row(
            bp,
            ui,
            f,
            key("open"),
            row(y),
            EntryKind::ExternalWeb.icon(icons::INFO),
            t!("Open in browser"),
            EntryKind::ExternalWeb.badge(""),
        )
        .activated;
        y += row_step;
        let copy = kind == SupportTopic::General && support_row(
            bp,
            ui,
            f,
            key("copy"),
            row(y),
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
        return y - top + 90.0 * s;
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
        row(y),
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
    y += row_step;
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
        if let Some(label) = &topic {
            line(&mut y, label);
        }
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
        line(&mut y, &format!("{} · {label}", t!("Installed files")));
        if state.playing == Some(id) {
            line(&mut y, t!("In game"));
        } else if state.launching == Some(id) {
            line(&mut y, t!("Launching…"));
        } else {
            line(&mut y, advice(install, found));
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
            row(y),
            EntryKind::Local.icon(icon),
            label,
            EntryKind::Local.badge(t!("Aurora")),
        );
        if hit.activated && can_act {
            open_local_action(bp, action, f.now);
            return 0.0;
        }
        y += row_step;
    }
    if online && bp.in_game() {
        line(&mut y, &format!("{} · {}", t!("Steam Support"), t!("Available in the launcher")));
    } else if online {
        for kind in [SupportTopic::General, SupportTopic::Refund] {
            let request = support_row(bp, ui, f, key(kind.row()), row(y),
                EntryKind::ExternalWeb.icon(icons::INFO), kind.title(), EntryKind::ExternalWeb.badge(""));
            y += row_step;
            if request.activated && allow && can_act {
                let review = SupportReview {
                    scope,
                    visit: bp.page_focus_epoch,
                    armed: frame,
                    topic: kind,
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
    }
    y - top + 20.0 * s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bigpicture::input::Press;

    #[test]
    fn w51_support_requires_full_row_before_open_or_copy() {
        let ctx = egui::Context::default();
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
            out.textures_delta.clear();
        }
    }

    #[test]
    fn w27_support_layout_gives_long_badges_a_second_lane() {
        assert!(stack_badge(300.0, 148.0, 125.0, 1.0));
        assert!(!stack_badge(500.0, 148.0, 125.0, 1.0));
        assert!(!stack_badge(90.0, 148.0, 0.0, 1.0));
        assert!(stack_badge(450.0, 222.0, 187.5, 1.5));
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
            source.textures_delta.clear();
            let armed = armed.unwrap();
            bp.support_pending = Some((scope, armed));
            let mut review = None;
            let mut visible = ctx.run_ui(input.clone(), |ui| {
                let shown = ui.ctx().cumulative_frame_nr();
                assert!(shown > armed);
                review = Some(SupportReview {
                    scope, visit: bp.page_focus_epoch, armed, topic, shown: Some(shown), last_seen: shown,
                });
                bp.focus.current = Some(consent);
                bp.focus.by_pointer = false;
                bp.focus.begin(ui, None, false);
                let clip = screen.intersect(ui.clip_rect());
                assert!(bounds.intersect(clip).is_positive());
                assert!(!bp.focus.item(ui, consent, bounds, clip, Place::Page).activated);
            });
            visible.textures_delta.clear();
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
                assert!(restore_unlatched_review(&mut bp, review, scope, frame, true, true));
                assert_eq!(bp.focus.current, Some(opener));
                assert!(bp.focus.moved);
                assert!(!bp.focus.controller_press_on(opener));
                assert!(!restore_unlatched_review(&mut bp, review, scope, frame, true, true));
                assert!(!bp.focus.item(ui, opener, bounds, screen.intersect(ui.clip_rect()), Place::Page).activated);
            });
            closed.textures_delta.clear();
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
            back.textures_delta.clear();
        }
    }

    #[test]
    fn closed_review_cannot_steal_focus_on_reopen_or_when_covered() {
        let scope = (7, None);
        let mut bp = BigPicture::default();
        bp.open(Page::Support(scope.0, scope.1), 1.0);
        let review = SupportReview {
            scope, visit: bp.page_focus_epoch, armed: 10, topic: SupportTopic::General,
            shown: Some(11), last_seen: 12,
        };
        let cancel = Some(support_key(scope, "cancel"));
        bp.focus.current = cancel;
        assert!(!restore_unlatched_review(&mut bp, review, scope, 13, false, true));
        assert!(!restore_unlatched_review(&mut bp, review, scope, 14, true, true));
        assert!(!restore_unlatched_review(&mut bp, review, (8, None), 13, true, true));
        assert_eq!(bp.focus.current, cancel);
        bp.back(2.0);
        bp.open(Page::Support(scope.0, scope.1), 3.0);
        bp.focus.current = cancel;
        assert!(!restore_unlatched_review(&mut bp, review, scope, 13, true, true));
        assert_eq!(bp.focus.current, cancel);
    }

    #[test]
    fn w52_support_focus_returns_to_back_when_offline_removes_browser_opener() {
        let scope = (7, Some(42));
        let mut bp = BigPicture::default();
        bp.open(Page::Support(scope.0, scope.1), 1.0);
        let review = SupportReview {
            scope, visit: bp.page_focus_epoch, armed: 10, topic: SupportTopic::Refund,
            shown: Some(11), last_seen: 12,
        };
        let review_row = support_key(scope, "open");
        let back = support_key(scope, "back");
        bp.focus.current = Some(review_row);
        assert!(!restore_unlatched_review(&mut bp, review, scope, 13, false, false));
        assert_eq!(bp.focus.current, Some(review_row)); // Covered: never steal focus.

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            assert!(bp.focus.controller_press_on(review_row));
            assert!(restore_unlatched_review(&mut bp, review, scope, 13, true, false));
            assert_eq!(bp.focus.current, Some(back));
            assert!(bp.focus.moved);
            assert!(!bp.focus.controller_press_on(back));
            assert!(!restore_unlatched_review(&mut bp, review, scope, 13, true, false));
        });
        out.textures_delta.clear();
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
            output.textures_delta.clear();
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
