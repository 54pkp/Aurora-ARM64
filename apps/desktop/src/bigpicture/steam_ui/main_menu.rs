//! 1:1 SteamOS Game Mode Left Steam Main Menu (`sp.js` `mod 18831` / `mod 64617`).
//!
//! Empirical Odin 3 SteamUI specifications:
//! - Strictly `240px` logical width (`SpMetrics::MAIN_MENU_WIDTH`, clamped to `92%` on narrow viewports),
//!   `#0e141b` (`SpPalette::GREYNEUTRAL_2`) drawer sitting strictly between the `40px` Top Bar and
//!   `40px` Bottom Action Bar (`300ms` slide-in with `rgba(0,0,0,0.50)` dimmed scrim).
//! - **ZERO top user-profile header** and **ZERO bottom "Exit Big Picture" bar** in `View::Main`.
//! - Strictly **8 permanent idle focusable rows** in exact official order:
//!   `Home`, `Library`, `Store`, `Friends & Chat`, `Media` (NEVER `Screenshots`),
//!   `Downloads`, `Settings`, `Power` (+ optional Running Game block above `sp_gradient_divider`).
//! - `48px` row height (floored at `44px`), `20px` icon, `18px` Medium label,
//!   `#1a9fff` active-route left pill indicator (`3x24px`, `6px` radius),
//!   `SURFACE_TRANSLUCENT_20` + smooth `1.1x` `cubic_bezier_steam_focus` scale (`1.0x` reduced motion)
//!   + `focus.hide_ring()`, preserving canonical `main_menu_item_id("home")`.

use egui::{Align2, CornerRadius, Id, Pos2, Rect, Ui, Vec2, pos2, vec2};
use i18n::t;
use model::AppId;
use ui::{icons, widgets as w};

use super::super::focus::{Focus, Place, Scroller};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{Tab, menu, paint, ui_motion};
use super::{chrome, primitives};

/// Active top-level route highlighted with the SteamOS `#1a9fff` left `.ActiveDot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainMenuRoute {
    Home,
    Library,
    Store,
    Friends,
    Media,
    Downloads,
    Settings,
    Other,
}

/// Pure user intent returned by [`draw`] and mapped to `menu::MenuAction` inside `menu.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MainMenuTarget {
    ResumeGame,
    GameDetails(AppId),
    ControllerSettings(AppId),
    ExitGame(AppId),
    Tab(Tab),
    Media,
    Settings,
    Power,
}

/// Focusable row descriptor inside the Left Steam Main Menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MainMenuRow {
    pub id: Id,
    pub icon: &'static str,
    pub label: String,
    pub badge: String,
    pub active_route: bool,
    pub danger: bool,
    pub target: MainMenuTarget,
}

/// Optional running-game header/context rendered above the gradient divider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MainMenuRunningGame {
    pub app_id: AppId,
    pub name: String,
    pub in_game: bool,
}

/// Read-only presentation model built by `menu.rs::build_main_menu_model`.
#[derive(Clone, Debug)]
pub(crate) struct MainMenuModel {
    pub active_route: MainMenuRoute,
    pub running_game: Option<MainMenuRunningGame>,
    pub online_friends: usize,
    pub active_downloads: usize,
}

/// Pure geometry metrics for the `240px` Left Steam Main Menu drawer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MainMenuDrawerLayout {
    pub bounds: Rect,
    pub width: f32,
    pub row_height: f32,
}

/// Canonical focus ID matching `menu::menu_id` (`Id::unique(("bp-menu", key))`).
pub(crate) fn main_menu_item_id(key: &str) -> Id {
    Id::unique(("bp-menu", key))
}

/// Strictly `240.0 * s` (`SpMetrics::MAIN_MENU_WIDTH`), clamped to `screen.width() * 0.92`.
pub(crate) fn compute_main_menu_width(screen: Rect, scale: f32) -> f32 {
    let s = primitives::sanitize_scale(scale);
    let preferred = SpMetrics::MAIN_MENU_WIDTH * s;
    if screen.width().is_finite() && screen.width() > 0.0 {
        preferred.min(screen.width() * 0.92)
    } else {
        preferred
    }
}

/// Vertical bounds strictly between `40px` top bar and `40px` bottom bar
/// (`screen.top() + header_height .. screen.bottom()` in launcher/pages mode where `drawer_screen`
/// already ends above the footer; `screen.top() .. screen.bottom() - footer_height` in `is_ingame_drawer` mode).
pub(crate) fn compute_main_menu_bounds(screen: Rect, scale: f32, is_ingame_drawer: bool) -> Rect {
    if !primitives::rect_is_finite(screen) {
        return Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
    }
    let s = primitives::sanitize_scale(scale);
    let (top, bottom) = if is_ingame_drawer {
        let footer_h = chrome::footer_height(screen, s);
        (screen.top(), (screen.bottom() - footer_h).max(screen.top()))
    } else {
        let header_h = chrome::header_height(screen, s);
        ((screen.top() + header_h).min(screen.bottom()), screen.bottom())
    };
    Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), bottom))
}

/// Combined drawer layout metrics (headlessly unit-testable).
pub(crate) fn compute_main_menu_layout(
    screen: Rect,
    scale: f32,
    is_ingame_drawer: bool,
) -> MainMenuDrawerLayout {
    let s = primitives::sanitize_scale(scale);
    MainMenuDrawerLayout {
        bounds: compute_main_menu_bounds(screen, s, is_ingame_drawer),
        width: compute_main_menu_width(screen, s),
        row_height: paint::row_height(SpMetrics::MAIN_MENU_ITEM_HEIGHT, s),
    }
}

/// Build the exact 8 permanent idle SteamOS Left Main Menu rows in official order:
/// `[Home, Library, Store, Friends & Chat, Media, Downloads, Settings, Power]`.
/// Guaranteed ZERO top profile header row and ZERO bottom "Exit Big Picture" row.
pub(crate) fn build_idle_menu_rows(model: &MainMenuModel) -> [MainMenuRow; 8] {
    let friends_badge = if model.online_friends > 0 {
        model.online_friends.to_string()
    } else {
        String::new()
    };
    let downloads_badge = if model.active_downloads > 0 {
        model.active_downloads.to_string()
    } else {
        String::new()
    };

    [
        MainMenuRow {
            id: main_menu_item_id("home"),
            icon: icons::HOUSE,
            label: t!("Home").to_owned(),
            badge: String::new(),
            active_route: model.active_route == MainMenuRoute::Home,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Home),
        },
        MainMenuRow {
            id: main_menu_item_id("library"),
            icon: icons::BOOKS,
            label: t!("Library").to_owned(),
            badge: String::new(),
            active_route: model.active_route == MainMenuRoute::Library,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Library),
        },
        MainMenuRow {
            id: main_menu_item_id("store"),
            icon: icons::STORE,
            label: t!("Store").to_owned(),
            badge: String::new(),
            active_route: model.active_route == MainMenuRoute::Store,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Store),
        },
        MainMenuRow {
            id: main_menu_item_id("friends"),
            icon: icons::USERS,
            label: t!("Friends & Chat").to_owned(),
            badge: friends_badge,
            active_route: model.active_route == MainMenuRoute::Friends,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Friends),
        },
        MainMenuRow {
            id: main_menu_item_id("media"),
            icon: icons::IMAGE,
            label: t!("Media").to_owned(),
            badge: String::new(),
            active_route: model.active_route == MainMenuRoute::Media,
            danger: false,
            target: MainMenuTarget::Media,
        },
        MainMenuRow {
            id: main_menu_item_id("downloads"),
            icon: icons::DOWNLOAD,
            label: t!("Downloads").to_owned(),
            badge: downloads_badge,
            active_route: model.active_route == MainMenuRoute::Downloads,
            danger: false,
            target: MainMenuTarget::Tab(Tab::Downloads),
        },
        MainMenuRow {
            id: main_menu_item_id("settings"),
            icon: icons::GEAR,
            label: t!("Settings").to_owned(),
            badge: String::new(),
            active_route: model.active_route == MainMenuRoute::Settings,
            danger: false,
            target: MainMenuTarget::Settings,
        },
        MainMenuRow {
            id: main_menu_item_id("power"),
            icon: icons::POWER,
            label: t!("Power").to_owned(),
            badge: String::new(),
            active_route: false,
            danger: false,
            target: MainMenuTarget::Power,
        },
    ]
}

/// Build the optional Running Game rows shown above `sp_gradient_divider` when a game is running.
pub(crate) fn build_running_game_rows(running: &MainMenuRunningGame) -> Vec<MainMenuRow> {
    let mut rows = Vec::with_capacity(if running.in_game { 4 } else { 3 });
    if running.in_game {
        rows.push(MainMenuRow {
            id: main_menu_item_id("resume-game"),
            icon: icons::PLAY,
            label: t!("Resume game").to_owned(),
            badge: String::new(),
            active_route: false,
            danger: false,
            target: MainMenuTarget::ResumeGame,
        });
    }
    rows.push(MainMenuRow {
        id: main_menu_item_id("game"),
        icon: icons::INFO,
        label: t!("Game details").to_owned(),
        badge: String::new(),
        active_route: false,
        danger: false,
        target: MainMenuTarget::GameDetails(running.app_id),
    });
    rows.push(MainMenuRow {
        id: main_menu_item_id("controller"),
        icon: icons::CONTROLLER,
        label: t!("Controller settings").to_owned(),
        badge: String::new(),
        active_route: false,
        danger: false,
        target: MainMenuTarget::ControllerSettings(running.app_id),
    });
    rows.push(MainMenuRow {
        id: main_menu_item_id("stop"),
        icon: icons::STOP,
        label: t!("Exit game").to_owned(),
        badge: String::new(),
        active_route: false,
        danger: true,
        target: MainMenuTarget::ExitGame(running.app_id),
    });
    rows
}

fn paint_menu_divider(p: &egui::Painter, band: Rect, s: f32) {
    if !primitives::rect_is_finite(band) {
        return;
    }
    let inset_x = band.width() * 0.12;
    let h = (2.0 * s).clamp(1.0, band.height());
    let div_rect = Rect::from_min_max(
        pos2(band.left() + inset_x, band.center().y - h * 0.5),
        pos2(band.right() - inset_x, band.center().y + h * 0.5),
    );
    primitives::sp_gradient_divider(p, div_rect, SpPalette::GREYNEUTRAL_8);
}

fn paint_running_game_header(ui: &Ui, rect: Rect, running: &MainMenuRunningGame, s: f32) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let p = ui.painter();
    let pad_left = 20.0 * s;
    let pad_right = 16.0 * s;

    let pill_w = (3.0 * s).max(2.0);
    let pill_h = (16.0 * s).min(rect.height() * 0.65);
    let pill = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - pill_h * 0.5),
        vec2(pill_w, pill_h),
    );
    p.rect_filled(
        pill,
        primitives::corner_radius(SpMetrics::RADIUS_MD * s),
        SpPalette::PLAY_GREEN,
    );

    let icon_cx = rect.left() + pad_left + 10.0 * s;
    p.text(
        pos2(icon_cx, rect.center().y),
        Align2::CENTER_CENTER,
        icons::PLAY,
        w::font(13.0 * s),
        SpPalette::PLAY_GREEN,
    );

    let title = if running.name.trim().is_empty() {
        t!("Running game")
    } else {
        running.name.as_str()
    };
    let text_x = rect.left() + pad_left + 30.0 * s;
    let max_w = (rect.right() - pad_right - text_x).max(1.0);
    paint::line(
        p,
        pos2(text_x, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        w::font_semibold(SpTypography::ACTIVITY_META * s),
        SpPalette::PLAY_GREEN,
        max_w,
    );
}

fn paint_menu_row(
    ui: &Ui,
    focus: &mut Focus,
    row: &MainMenuRow,
    rect: Rect,
    body_clip: Rect,
    s: f32,
    active: bool,
) -> bool {
    let clip = if active { body_clip } else { Rect::NOTHING };
    let hit = focus.item(ui, row.id, rect, clip, Place::Page);
    if hit.focused {
        focus.hide_ring();
    }
    if let Some(response) = hit.response {
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }

    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    let high_contrast = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    });

    let scale_t = if reduced_motion {
        if hit.focused { 1.0 } else { 0.0 }
    } else {
        let raw = ui.ctx().animate_bool_with_time(
            row.id.with("sp-menu-scale"),
            hit.focused,
            SpMotion::ITEM_SCALE_SECS,
        );
        ui_motion::cubic_bezier_steam_focus(raw)
    };
    let content_scale = if reduced_motion {
        1.0
    } else {
        1.0 + 0.10 * scale_t
    };

    let p = ui.painter();

    // Row focus / hover surface: verbatim `ItemFocusAnim-translucent-white-20`
    // (or solid `#ffffff` only under high-contrast; `#de3618` on focused destructive rows).
    if hit.focused {
        let bg = if high_contrast {
            SpPalette::FOCUS_BG
        } else if row.danger {
            SpPalette::DESTRUCTIVE_RED
        } else {
            SpPalette::SURFACE_TRANSLUCENT_20
        };
        p.rect_filled(rect, CornerRadius::ZERO, bg);
    } else if hit.glow > 0.01 {
        let fade_bg = if row.danger {
            SpPalette::DESTRUCTIVE_RED.gamma_multiply(0.35 * hit.glow)
        } else {
            SpPalette::SURFACE_TRANSLUCENT_20.gamma_multiply(hit.glow)
        };
        p.rect_filled(rect, CornerRadius::ZERO, fade_bg);
    }

    // Active top-level route indicator (`.ActiveDot`: 3x24px, 6px radius, `#1a9fff`).
    if row.active_route {
        let pill_w = (3.0 * s).max(2.0);
        let pill_h = (24.0 * s).min(rect.height() * 0.70);
        let pill = Rect::from_min_size(
            pos2(rect.left(), rect.center().y - pill_h * 0.5),
            vec2(pill_w, pill_h),
        );
        p.rect_filled(
            pill,
            primitives::corner_radius(SpMetrics::RADIUS_MD * s),
            SpPalette::BLUE_8,
        );
    }

    let fg = if hit.focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if hit.focused {
        SpPalette::HIGH_EMPHASIS
    } else if row.danger {
        SpPalette::DESTRUCTIVE_RED
    } else if row.active_route {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_11
    };

    let badge_fg = if hit.focused && high_contrast {
        SpPalette::FOCUS_INK
    } else if hit.focused {
        SpPalette::HIGH_EMPHASIS
    } else {
        SpPalette::GREYNEUTRAL_11
    };

    let pad_left = 20.0 * s;
    let pad_right = 16.0 * s;
    let cy = rect.center().y;

    let icon_cx = rect.left() + pad_left + 10.0 * s;
    let icon_size = SpMetrics::MAIN_MENU_ICON_SIZE * s * content_scale;
    p.text(
        pos2(icon_cx, cy),
        Align2::CENTER_CENTER,
        row.icon,
        w::font(icon_size),
        fg,
    );

    let badge_font = w::font_medium(SpTypography::ACTIVITY_META * s);
    let badge_w = if row.badge.is_empty() {
        0.0
    } else {
        paint::text_width(p, &row.badge, badge_font.clone()).min(rect.width() * 0.28)
    };
    let badge_gap = if badge_w > 0.0 { 8.0 * s } else { 0.0 };

    let label_x = rect.left() + pad_left + 30.0 * s + (content_scale - 1.0) * 6.0 * s;
    let label_max_w = (rect.right() - pad_right - badge_w - badge_gap - label_x).max(1.0);
    let label_size = SpTypography::MENU_ITEM * s * content_scale;
    paint::line(
        p,
        pos2(label_x, cy),
        Align2::LEFT_CENTER,
        &row.label,
        w::font_medium(label_size),
        fg,
        label_max_w,
    );

    if badge_w > 0.0 {
        paint::line(
            p,
            pos2(rect.right() - pad_right, cy),
            Align2::RIGHT_CENTER,
            &row.badge,
            badge_font,
            badge_fg,
            badge_w,
        );
    }

    hit.activated
}

/// Authoritative SteamOS Game Mode Left Main Menu drawer renderer.
/// Uses `primitives::sp_slide_drawer`, `primitives::sp_gradient_divider`, `primitives::sp_scroll_fades`,
/// and `menu::{clipped_child, scroll_body}`. Calls `focus.end(&[home], home)` before `scroll_body`.
/// Returns `(Option<MainMenuTarget>, dismissed_outside)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    focus: &mut Focus,
    scroll: &mut Scroller,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    extent: f32,
    stick_delta: f32,
    active: bool,
    is_ingame_drawer: bool,
    model: &MainMenuModel,
) -> (Option<MainMenuTarget>, bool) {
    let s = primitives::sanitize_scale(scale);
    let layout = compute_main_menu_layout(screen, s, is_ingame_drawer);
    if !primitives::rect_is_finite(layout.bounds) {
        return (None, false);
    }

    let (panel, dismissed_outside) = primitives::sp_slide_drawer(
        ui,
        layout.bounds,
        false,
        layout.width,
        extent,
        SpPalette::GREYNEUTRAL_2,
        "bp-menu",
        s,
    );

    let viewport = panel;
    let body_clip = viewport.intersect(layout.bounds);
    let body_ui = menu::clipped_child(ui, viewport, body_clip);

    let idle_rows = build_idle_menu_rows(model);
    let running_rows = model
        .running_game
        .as_ref()
        .map(build_running_game_rows)
        .unwrap_or_default();

    let pad_y = 12.0 * s;
    let row_h = layout.row_height;
    let row_gap = 2.0 * s;
    let divider_h = 16.0 * s;
    let running_header_h = 34.0 * s;

    let mut content_h = pad_y * 2.0
        + (idle_rows.len() as f32) * row_h
        + (idle_rows.len().saturating_sub(2) as f32) * row_gap
        + divider_h;
    if model.running_game.is_some() {
        content_h += running_header_h
            + row_gap
            + (running_rows.len() as f32) * row_h
            + (running_rows.len().saturating_sub(1) as f32) * row_gap
            + divider_h;
    }

    let top_offset = if content_h < viewport.height() {
        (viewport.height() - content_h) * 0.5
    } else {
        0.0
    };
    let scroll_pos = if scroll.pos.is_finite() { scroll.pos } else { 0.0 };
    let mut y = viewport.top() + top_offset - scroll_pos + pad_y;
    let mut activated: Option<MainMenuTarget> = None;

    if let Some(running) = &model.running_game {
        let header_rect = Rect::from_min_size(
            pos2(viewport.left(), y),
            vec2(viewport.width(), running_header_h),
        );
        paint_running_game_header(&body_ui, header_rect, running, s);
        y += running_header_h + row_gap;

        for (idx, row) in running_rows.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
            if paint_menu_row(&body_ui, focus, row, rect, body_clip, s, active) {
                activated = Some(row.target);
            }
            y += row_h;
            if idx + 1 < running_rows.len() {
                y += row_gap;
            }
        }

        let running_div = Rect::from_min_size(
            pos2(viewport.left(), y),
            vec2(viewport.width(), divider_h),
        );
        paint_menu_divider(body_ui.painter(), running_div, s);
        y += divider_h;
    }

    for (idx, row) in idle_rows.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(viewport.left(), y), vec2(viewport.width(), row_h));
        if paint_menu_row(&body_ui, focus, row, rect, body_clip, s, active) {
            activated = Some(row.target);
        }
        y += row_h;
        if idx == 5 {
            // Subtle gradient hairline between Downloads (5) and Settings (6); adds 0 focusable rows.
            let div_band = Rect::from_min_size(
                pos2(viewport.left(), y),
                vec2(viewport.width(), divider_h),
            );
            paint_menu_divider(body_ui.painter(), div_band, s);
            y += divider_h;
        } else if idx + 1 < idle_rows.len() {
            y += row_gap;
        }
    }

    primitives::sp_scroll_fades(
        body_ui.painter(),
        viewport,
        scroll_pos,
        content_h,
        SpPalette::GREYNEUTRAL_2,
        s,
    );

    let home = main_menu_item_id("home");
    focus.end(&[home], home);
    let safe_stick = if stick_delta.is_finite() { stick_delta } else { 0.0 };
    menu::scroll_body(
        &body_ui,
        focus,
        scroll,
        viewport,
        content_h,
        safe_stick,
        active,
    );

    (activated, dismissed_outside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::focus::Dir;

    fn collect_shapes<'a>(clipped: &'a [egui::epaint::ClippedShape]) -> Vec<&'a egui::Shape> {
        fn push_shape<'a>(shape: &'a egui::Shape, out: &mut Vec<&'a egui::Shape>) {
            match shape {
                egui::Shape::Vec(v) => {
                    for child in v {
                        push_shape(child, out);
                    }
                }
                other => out.push(other),
            }
        }
        let mut out = Vec::new();
        for c in clipped {
            push_shape(&c.shape, &mut out);
        }
        out
    }

    fn sample_idle_model(active_route: MainMenuRoute) -> MainMenuModel {
        MainMenuModel {
            active_route,
            running_game: None,
            online_friends: 4,
            active_downloads: 2,
        }
    }

    #[test]
    fn drawer_is_240px_between_40px_header_and_footer() {
        // Launcher/pages mode at 1280x720 (`drawer_screen` already ends above 40px footer -> y=0..680).
        let full_720 = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let drawer_720 = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        assert!((compute_main_menu_width(drawer_720, 1.0) - 240.0).abs() < 1e-4);

        let bounds_720 = compute_main_menu_bounds(drawer_720, 1.0, false);
        assert!((bounds_720.top() - 40.0).abs() < 1e-4, "drawer must start below 40px top bar");
        assert!((bounds_720.bottom() - 680.0).abs() < 1e-4, "drawer must end above 40px bottom bar");
        assert!((bounds_720.height() - 640.0).abs() < 1e-4, "expected 640px height at 1280x720");

        let top_bar = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 40.0));
        let bottom_bar = Rect::from_min_max(pos2(0.0, 680.0), pos2(1280.0, 720.0));
        assert!(!bounds_720.intersect(top_bar).is_positive(), "0 overlap with 40px top bar");
        assert!(!bounds_720.intersect(bottom_bar).is_positive(), "0 overlap with 40px bottom bar");

        // Scaled Odin 3 1920x1080 @ 1.5x (`drawer_screen` ends at 1080 - 60 = 1020).
        let drawer_1080 = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1020.0));
        let layout_1080 = compute_main_menu_layout(drawer_1080, 1.5, false);
        assert!((layout_1080.width - 360.0).abs() < 1e-4);
        assert!((layout_1080.bounds.top() - 60.0).abs() < 1e-4);
        assert!((layout_1080.bounds.bottom() - 1020.0).abs() < 1e-4);
        assert!((layout_1080.bounds.height() - 960.0).abs() < 1e-4);
        assert!((layout_1080.row_height - 72.0).abs() < 1e-4);

        // In-game PictureSurface::Drawer mode: top=0, bottom = 720 - 40 = 680.
        let bounds_ingame = compute_main_menu_bounds(full_720, 1.0, true);
        assert!((bounds_ingame.top() - 0.0).abs() < 1e-4);
        assert!((bounds_ingame.bottom() - 680.0).abs() < 1e-4);
        assert!(!bounds_ingame.intersect(bottom_bar).is_positive());

        // Narrow viewport clamp (`<= 92%` of viewport width) and 44px row_height floor.
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 400.0));
        assert!((compute_main_menu_width(narrow, 1.0) - 184.0).abs() < 1e-4);
        let compact_layout = compute_main_menu_layout(drawer_720, 0.67, false);
        assert!(compact_layout.row_height >= paint::MIN_HIT_TARGET_PX);

        // NaN guards.
        assert!((compute_main_menu_width(drawer_720, f32::NAN) - 240.0).abs() < 1e-4);
        let nan_bounds = compute_main_menu_bounds(Rect::NOTHING, f32::NAN, false);
        assert!(nan_bounds.min.x.is_finite() && nan_bounds.min.y.is_finite());
    }

    #[test]
    fn idle_menu_has_exact_8_official_items_media_not_screenshots_and_zero_exit_bar() {
        let model = sample_idle_model(MainMenuRoute::Media);
        let rows = build_idle_menu_rows(&model);
        assert_eq!(rows.len(), 8, "idle main menu must have strictly 8 focusable rows");

        let expected: [(&str, &str, &str, MainMenuTarget); 8] = [
            ("home", icons::HOUSE, t!("Home"), MainMenuTarget::Tab(Tab::Home)),
            ("library", icons::BOOKS, t!("Library"), MainMenuTarget::Tab(Tab::Library)),
            ("store", icons::STORE, t!("Store"), MainMenuTarget::Tab(Tab::Store)),
            ("friends", icons::USERS, t!("Friends & Chat"), MainMenuTarget::Tab(Tab::Friends)),
            ("media", icons::IMAGE, t!("Media"), MainMenuTarget::Media),
            ("downloads", icons::DOWNLOAD, t!("Downloads"), MainMenuTarget::Tab(Tab::Downloads)),
            ("settings", icons::GEAR, t!("Settings"), MainMenuTarget::Settings),
            ("power", icons::POWER, t!("Power"), MainMenuTarget::Power),
        ];

        for (idx, (row, (key, icon, label, target))) in rows.iter().zip(expected.iter()).enumerate() {
            assert_eq!(row.id, main_menu_item_id(key), "row {idx} id mismatch");
            assert_eq!(row.icon, *icon, "row {idx} icon mismatch");
            assert_eq!(row.label, *label, "row {idx} label mismatch");
            assert_eq!(row.target, *target, "row {idx} target mismatch");
            assert!(!row.danger, "idle row {idx} must not be marked danger");
        }

        // Item 5 is strictly "Media" / "媒体", NEVER "Screenshots" / "截图".
        assert_eq!(rows[4].label, t!("Media"));
        assert!(!rows[4].label.eq_ignore_ascii_case("Screenshots"));
        assert_ne!(rows[4].label, "截图");

        // Active route pill marks strictly the matching route.
        assert!(rows[4].active_route);
        assert_eq!(rows.iter().filter(|r| r.active_route).count(), 1);
        let other_rows = build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Other));
        assert_eq!(other_rows.iter().filter(|r| r.active_route).count(), 0);

        // Badges reflect online friends and active downloads.
        assert_eq!(rows[3].badge, "4");
        assert_eq!(rows[5].badge, "2");

        // INSTANT-FAIL REDLINE: ZERO "Exit Big Picture" / "leave" row and ZERO "user-header" profile row.
        assert!(rows.iter().all(|r| r.id != main_menu_item_id("leave")));
        assert!(rows.iter().all(|r| r.id != main_menu_item_id("user-header")));
        assert!(rows.iter().all(|r| !r.label.contains("Exit Big Picture")));
        assert!(rows.iter().all(|r| !r.label.contains("Return to game")));
    }

    #[test]
    fn running_game_section_renders_above_divider_and_emits_targets() {
        let app_id: AppId = 440;
        let running_ingame = MainMenuRunningGame {
            app_id,
            name: "Team Fortress 2".to_owned(),
            in_game: true,
        };
        let rows_ingame = build_running_game_rows(&running_ingame);
        assert_eq!(rows_ingame.len(), 4);
        assert_eq!(rows_ingame[0].label, t!("Resume game"));
        assert_eq!(rows_ingame[0].target, MainMenuTarget::ResumeGame);
        assert!(!rows_ingame[0].danger);
        assert_eq!(rows_ingame[1].label, t!("Game details"));
        assert_eq!(rows_ingame[1].target, MainMenuTarget::GameDetails(app_id));
        assert_eq!(rows_ingame[2].label, t!("Controller settings"));
        assert_eq!(rows_ingame[2].target, MainMenuTarget::ControllerSettings(app_id));
        assert_eq!(rows_ingame[3].label, t!("Exit game"));
        assert_eq!(rows_ingame[3].target, MainMenuTarget::ExitGame(app_id));
        assert!(rows_ingame[3].danger);

        // When not in-game overlay, `Resume game` is omitted while the 3 game controls remain.
        let running_launcher = MainMenuRunningGame {
            app_id,
            name: "Team Fortress 2".to_owned(),
            in_game: false,
        };
        let rows_launcher = build_running_game_rows(&running_launcher);
        assert_eq!(rows_launcher.len(), 3);
        assert_eq!(rows_launcher[0].target, MainMenuTarget::GameDetails(app_id));
        assert_eq!(rows_launcher[1].target, MainMenuTarget::ControllerSettings(app_id));
        assert_eq!(rows_launcher[2].target, MainMenuTarget::ExitGame(app_id));

        // Running game row IDs never duplicate idle row IDs.
        let idle = build_idle_menu_rows(&sample_idle_model(MainMenuRoute::Home));
        for r in &rows_ingame {
            assert!(
                idle.iter().all(|i| i.id != r.id),
                "running game row `{}` must not collide with idle row IDs",
                r.label
            );
        }

        // Verify running game section renders strictly above the running-apps divider and Home row.
        let ctx = egui::Context::default();
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        let mut focus = Focus {
            current: Some(main_menu_item_id("resume-game")),
            ..Default::default()
        };
        let mut scroll = Scroller::default();
        let model = MainMenuModel {
            active_route: MainMenuRoute::Home,
            running_game: Some(running_ingame),
            online_friends: 0,
            active_downloads: 0,
        };

        let mut activated = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let (target, _outside) = draw(
                    &mut focus,
                    &mut scroll,
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    true,
                    false,
                    &model,
                );
                activated = target;
            },
        );
        out.textures_delta.clear();
        assert_eq!(activated, Some(MainMenuTarget::ResumeGame));

        let shapes = collect_shapes(&out.shapes);
        let mut resume_y = None;
        let mut exit_y = None;
        let mut home_y = None;
        let mut divider_meshes = 0usize;
        for shape in &shapes {
            match shape {
                egui::Shape::Text(text) => {
                    let s = text.galley.job.text.trim();
                    if s == t!("Resume game") {
                        resume_y = Some(text.pos.y);
                    } else if s == t!("Exit game") {
                        exit_y = Some(text.pos.y);
                    } else if s == t!("Home") {
                        home_y = Some(text.pos.y);
                    }
                }
                egui::Shape::Mesh(m)
                    if m.vertices.len() == 6 && m.vertices[1].color == SpPalette::GREYNEUTRAL_8 =>
                {
                    divider_meshes += 1;
                }
                _ => {}
            }
        }
        assert!(
            divider_meshes >= 2,
            "expected at least 2 gradient divider meshes (running-apps + Downloads/Settings), got {divider_meshes}"
        );
        let (ry, ey, hy) = (
            resume_y.expect("Resume game painted"),
            exit_y.expect("Exit game painted"),
            home_y.expect("Home painted"),
        );
        assert!(ry < ey && ey < hy, "running game rows ({ry}, {ey}) must render above Home ({hy})");
    }

    #[test]
    fn headless_draw_emits_zero_profile_or_exit_text_and_activates_rows() {
        let ctx = egui::Context::default();
        let full_screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        let model = sample_idle_model(MainMenuRoute::Home);

        let mut focus = Focus {
            current: Some(main_menu_item_id("home")),
            ..Default::default()
        };
        let mut scroll = Scroller::default();

        // Frame 1: idle draw preserves `menu_id("home")` focus and emits zero profile/exit clutter.
        let mut out1 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, false, |_| false, true);
                let (target, outside) = draw(
                    &mut focus,
                    &mut scroll,
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    true,
                    false,
                    &model,
                );
                assert_eq!(target, None);
                assert!(!outside);
            },
        );
        out1.textures_delta.clear();
        assert_eq!(focus.current, Some(main_menu_item_id("home")));

        let shapes = collect_shapes(&out1.shapes);
        let mut saw_media = false;
        for shape in &shapes {
            if let egui::Shape::Text(text) = shape {
                let s = text.galley.job.text.trim();
                assert!(
                    !s.contains("Exit Big Picture")
                        && !s.contains("Return to game")
                        && !s.eq_ignore_ascii_case("Screenshots")
                        && s != "截图",
                    "forbidden legacy text painted in Left Steam Main Menu: `{s}`"
                );
                if s == t!("Media") {
                    saw_media = true;
                }
                assert!(
                    text.pos.y >= 40.0 - 1e-3 && text.pos.y <= 680.0 + 1e-3,
                    "menu text `{s}` at y={} escaped 40px top/bottom chrome bounds",
                    text.pos.y
                );
            }
        }
        assert!(saw_media, "Left Steam Main Menu must render `Media` item");

        // Frame 2: `A` press on focused `home` activates `Tab::Home`.
        let mut target_home = None;
        let mut out2 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let (target, _) = draw(
                    &mut focus,
                    &mut scroll,
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    true,
                    false,
                    &model,
                );
                target_home = target;
            },
        );
        out2.textures_delta.clear();
        assert_eq!(target_home, Some(MainMenuTarget::Tab(Tab::Home)));

        // Frame 3: D-pad Down moves focus from `home` -> `library`.
        let mut out3 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, Some(Dir::Down), false, |_| false, true);
                let _ = draw(
                    &mut focus,
                    &mut scroll,
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    true,
                    false,
                    &model,
                );
            },
        );
        out3.textures_delta.clear();
        assert_eq!(focus.current, Some(main_menu_item_id("library")));

        // Frame 4: `A` press activates `Tab::Library`.
        let mut target_library = None;
        let mut out4 = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(full_screen),
                ..Default::default()
            },
            |ui| {
                focus.begin_drawer(ui, None, true, |_| false, true);
                let (target, _) = draw(
                    &mut focus,
                    &mut scroll,
                    ui,
                    drawer_screen,
                    1.0,
                    1.0,
                    0.0,
                    true,
                    false,
                    &model,
                );
                target_library = target;
            },
        );
        out4.textures_delta.clear();
        assert_eq!(target_library, Some(MainMenuTarget::Tab(Tab::Library)));
    }
}
