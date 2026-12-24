//! SteamOS Game Mode global top bar (`40px`) and bottom action footer (`40px`).
//!
//! Matches empirical Odin 3 / SteamOS `sp.css` (`mod 30557`, `mod 61651`,
//! `mod 11555`, `mod 35552`) measurements:
//! - Strictly `40px` logical top bar with ZERO Aurora navigation tabs — left
//!   flex-grow Search / Title container + right status cluster strictly L→R:
//!   `[Download*] [Bell] [Recording*] [BT*] [Wi-Fi] [Battery Icon*] [Clock] [32×32 Square Avatar]`.
//! - Hero-page transparent-to-scrolled backdrop fade (`0.0 -> rgba(0,0,0,0.5)`),
//!   opaque `#000000` on QAM / Main Menu / Modals / High-Contrast,
//!   and forced visible backdrop when focus enters the top bar.
//! - Strictly `40px` logical bottom action bar with `1px` center-peaked gradient
//!   top hairline and crisp `25px` vector gamepad glyphs (zero leaked keyboard
//!   strings in gamepad mode).

use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Id, Painter, Pos2, Rect, Sense, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use i18n::t;
use ui::{icons, widgets as w};

use super::super::focus::Place;
use super::super::input::Press;
use super::super::paint::{self, GlyphFamily};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, Frame, Page, Tab, nav_sound, quick_access, screens};
use super::detail_body_paint;
use super::footer_wash::paint_home_footer_wash;
use super::glyphs::{self, GlyphStyle, SteamGlyph};
use super::home::HomeFooter;
use super::primitives;
use super::settings_paint;

// ---------- Canonical Focus IDs (SSoT — shared by `mod.rs::is_bar_id` and `AuroraDefault`) ----------

pub(crate) fn top_search_id() -> Id {
    Id::unique("bp-top-search")
}

pub(crate) fn top_settings_id() -> Id {
    Id::unique("bp-steam-home-settings")
}

pub(crate) fn top_download_id() -> Id {
    Id::unique("bp-top-download")
}

pub(crate) fn top_bell_id() -> Id {
    Id::unique("bp-top-bell")
}

pub(crate) fn top_avatar_id() -> Id {
    Id::unique("bp-top-avatar")
}

#[path = "chrome_backdrop.rs"]
mod chrome_backdrop;
use super::home::home_scene_paint;
use chrome_backdrop::paint as paint_home_footer_backdrop;
pub(crate) use chrome_backdrop::set_enabled as set_glow_backdrop_enabled;

include!("chrome_paint.rs");

/// Lay out the whole localized string within its own action cell. Prefer
/// wrapping at the normal font size; only fit down if height is exhausted.
pub(super) fn paint_cell_label(p: &Painter, cell: Rect, label: &str, font: FontId, ink: Color32) {
    if !cell.is_positive() || label.is_empty() { return; }
    let layout = |size: f32| {
        let mut f = font.clone();
        f.size = size;
        p.layout(label.to_owned(), f, ink, cell.width())
    };
    let fits = |size: egui::Vec2| size.x <= cell.width() && size.y <= cell.height();
    let mut galley = layout(font.size);
    if !fits(galley.size()) {
        let (mut lo, mut hi) = (0.5_f32.min(font.size), font.size);
        for _ in 0..8 {
            let mid = (lo + hi) * 0.5;
            if fits(layout(mid).size()) { lo = mid; } else { hi = mid; }
        }
        galley = layout(lo);
    }
    let origin = Align2::LEFT_CENTER.anchor_size(cell.left_center(), galley.size()).min;
    p.with_clip_rect(cell.intersect(p.clip_rect())).galley(origin, galley, ink);
}

#[cfg(test)]
#[test]
fn w33_compact_footer_reserves_touch_height_in_layout() {
    for scale in [0.67, 1.0, 1.5] {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 480.0));
        assert!(footer_height(screen, scale) >= paint::MIN_HIT_TARGET_PX);
    }
}

// ---------- Pure Top Bar Geometry & Painter (headlessly unit-testable) ----------


impl PageChrome {
    fn for_page(
        page: &Page, steam_skin: bool, covered: bool, screen: Rect, pixels_per_point: f32,
    ) -> Option<Self> {
        // The Steam skin owns this route. Layout is in logical points; output
        // density is only a validity check, never a device or resolution selector.
        if !steam_skin || covered || !primitives::rect_is_finite(screen)
            || !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
            return None;
        }
        Self::route(page)
    }

    fn route(page: &Page) -> Option<Self> {
        match page {
            Page::Tab(Tab::Home) => Some(Self::Home),
            Page::Tab(Tab::Library) => Some(Self::Library),
            Page::Game(_) => Some(Self::Detail),
            Page::Settings => Some(Self::Settings),
            Page::Market(_) => Some(Self::Community),
            Page::Embedded(name, _) if matches!(name.as_str(), "community" | "market" | "inventory") => Some(Self::Community),
            _ => None,
        }
    }

}

#[derive(Clone)]
struct DetailBackdrop {
    app_id: model::AppId,
    pass: u64,
    hero_rect: Rect,
    url: String,
}

fn detail_backdrop_id() -> Id {
    Id::unique("steam-game-detail-backdrop")
}

pub(super) fn remember_detail_backdrop(
    ui: &Ui,
    app_id: model::AppId,
    hero_rect: Rect,
    url: Option<String>,
) {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx().data_mut(|data| {
        if let Some(url) = url {
            data.insert_temp(detail_backdrop_id(), DetailBackdrop { app_id, pass, hero_rect, url });
        } else {
            data.remove::<DetailBackdrop>(detail_backdrop_id());
        }
    });
}

/// Reuse the Hero cover transform and sample only the region underneath the header.
fn detail_blur_shape(
    texture: egui::load::SizedTexture,
    hero: Rect,
    bar: Rect,
    opacity: f32,
) -> Option<egui::Shape> {
    let part = hero.intersect(bar);
    if !primitives::rect_is_finite(hero) || !primitives::rect_is_finite(bar)
        || !part.is_positive() || !opacity.is_finite() || opacity <= 0.001
        || !texture.size.x.is_finite() || !texture.size.y.is_finite()
        || texture.size.x <= 0.0 || texture.size.y <= 0.0
    {
        return None;
    }
    let scale = (hero.width() / texture.size.x).max(hero.height() / texture.size.y);
    let cover = Rect::from_center_size(hero.center(), texture.size * scale);
    let uv = |p: Pos2| pos2(
        (p.x - cover.left()) / cover.width(),
        (p.y - cover.top()) / cover.height(),
    );
    Some(egui::Shape::image(
        texture.id,
        part,
        Rect::from_min_max(uv(part.min), uv(part.max)),
        Color32::WHITE.gamma_multiply(opacity.clamp(0.0, 1.0)),
    ))
}

fn paint_detail_blur(ui: &Ui, bar: Rect, app_id: model::AppId, opacity: f32) {
    let data = ui.ctx().data(|d| d.get_temp::<DetailBackdrop>(detail_backdrop_id()));
    let Some(data) = data.filter(|d| d.app_id == app_id && d.pass == ui.ctx().cumulative_pass_nr())
    else {
        return;
    };
    if !data.hero_rect.intersect(bar).is_positive() || opacity <= 0.001 {
        return;
    }
    let px = (data.hero_rect.size() * ui.ctx().pixels_per_point() * 0.5).max(vec2(16.0, 16.0));
    let mut uri = w::sized_url(&data.url, px, false);
    if uri == data.url {
        // The sized decoder cannot blur local artwork; keep the normal scrim.
        return;
    }
    uri.push_str(w::BLUR_SUFFIX);
    if let Ok(egui::load::TexturePoll::Ready { texture }) = ui.ctx().try_load_texture(
        &uri,
        egui::TextureOptions::LINEAR,
        egui::load::SizeHint::default(),
    ) && let Some(shape) = detail_blur_shape(texture, data.hero_rect, bar, opacity) {
        ui.painter().add(shape);
    }
}

/// Determine whether SteamOS global chrome bars (`40px` top & bottom) must paint
/// solid `#000000` opaque backdrops (`GameManage` Properties modal, drawers,
/// modals, Gear menu, Library Filter drawer, or high-contrast mode).
pub(crate) fn is_chrome_opaque(
    page: &Page,
    drawer_open: bool,
    modal_open: bool,
    high_contrast: bool,
) -> bool {
    matches!(page, Page::GameManage(_)) || drawer_open || modal_open || high_contrast
}

fn properties_header_owns_fill(
    page: &Page, drawer_open: bool, modal_open: bool, high_contrast: bool,
    focus_in_bar: bool, bg_opacity: f32,
) -> bool {
    matches!(page, Page::GameManage(_))
        && !drawer_open && !modal_open && !high_contrast && !focus_in_bar
        && bg_opacity.is_finite() && bg_opacity <= 0.001
}

/// Build the pure contextual SteamOS footer prompt list for M3/M2 screens (testable headlessly).
fn steam_page_footer_prompts(
    page: &Page,
    drawer_open: bool,
    modal_open: bool,
    shortcut_picker_open: bool,
    (x_hint, y_hint): (Option<String>, Option<String>),
    back_label: &str,
    home: Option<HomeFooter>,
) -> Vec<(Press, String)> {
    if !drawer_open && !modal_open && matches!(page, Page::Tab(Tab::Home))
        && let Some(home) = home
    {
        let mut hints = vec![(Press::Guide, t!("Menu").into())];
        match home {
            HomeFooter::Carousel { options } => {
                if options {
                    hints.push((Press::Start, t!("Options").into()));
                }
                hints.push((Press::A, t!("Select").into()));
                hints.push((Press::QuickAccess, t!("Quick Access").into()));
            }
            HomeFooter::LowerTabs => {
                // Separate hit rects for each shoulder, a single label for the pair.
                hints.push((Press::Lb, String::new()));
                hints.push((Press::Rb, t!("Switch tabs|home").into()));
                hints.push((Press::A, t!("Select").into()));
                hints.push((Press::B, t!("Back to top").into()));
            }
        }
        return hints;
    }
    let mut hints: Vec<(Press, String)> = Vec::with_capacity(7);
    let is_properties = matches!(page, Page::GameManage(_));
    let show_system_left =
        !drawer_open && !modal_open && !is_properties;
    if show_system_left {
        hints.push((Press::Guide, t!("Menu").into()));
    }

    if !drawer_open && !modal_open && !is_properties {
        match page {
            Page::Tab(Tab::Library) => {
                if shortcut_picker_open {
                    if let Some(y) = y_hint {
                        hints.push((Press::Y, y));
                    }
                } else {
                    hints.push((Press::Start, t!("Sort").into()));
                    hints.push((Press::X, t!("Filters").into()));
                    hints.push((Press::Y, t!("Search").into()));
                }
            }
            Page::Game(_) => {
                hints.push((Press::Start, t!("Options").into()));
            }
            Page::Tab(Tab::Home) => {
                hints.push((Press::Start, t!("Options").into()));
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
            _ => {
                if let Some(x) = x_hint {
                    hints.push((Press::X, x));
                }
                if let Some(y) = y_hint {
                    hints.push((Press::Y, y));
                }
            }
        }
    }

    hints.push((Press::A, t!("Select").into()));
    hints.push((Press::B, back_label.into()));

    if !drawer_open && !modal_open && !matches!(page, Page::Settings) && !is_properties {
        hints.push((Press::QuickAccess, t!("Quick Access").into()));
    }
    hints
}

fn home_chrome_visible(
    is_home: bool, drawer_open: bool, modal_open: bool, osk_open: bool, high_contrast: bool,
) -> bool {
    is_home && !drawer_open && !modal_open && !osk_open && !high_contrast
}

fn use_home_chrome(bp: &BigPicture, high_contrast: bool) -> bool {
    home_chrome_visible(
        bp.is_steam_home_page(),
        bp.quick_access.is_some() || bp.menu.is_some() || bp.library_filter_drawer.is_some(),
        bp.cloud_conflict.is_open() || bp.activate_product.is_open() || bp.pin_modal_open()
            || bp.game_gear_menu.is_some(),
        bp.osk_open(),
        high_contrast,
    )
}

fn home_chrome_high_contrast(
    steam_home: bool, inherited: bool, interface: impl FnOnce() -> bool,
) -> bool {
    if steam_home { interface() } else { inherited }
}

fn launcher_detail_interface_contrast(
    page: &Page,
    steam_skin: bool,
    covered: bool,
    interface: impl FnOnce() -> bool,
) -> Option<bool> {
    (steam_skin && !covered && matches!(page, Page::Game(_) | Page::GameManage(_)))
        .then(interface)
}

/// Detail and its chrome must agree on the live interface setting, not the
/// merged Decky flag (which also includes the FPS-counter ink preference).
/// Covered routes keep their legacy contrast and existing safety paint.
pub(super) fn launcher_detail_high_contrast(
    bp: &mut BigPicture, ui: &Ui, steam_skin: bool,
) -> Option<bool> {
    let page = bp.page();
    let properties_covered = if let Page::GameManage(app) = &page {
        #[cfg(target_os = "linux")]
        let tool_sheet = bp.manage.gap5_tools.is_some();
        #[cfg(not(target_os = "linux"))]
        let tool_sheet = false;
        tool_sheet || bp.manage.confirm_uninstall
            || bp.manage.cleanup_plan.is_some()
            || bp.manage.beta_preview.is_some()
            || bp.manage.dlc_plan.is_some()
            || bp.manage.launch.is_some()
            || super::game_menus::properties_dropdown_is_open(ui, *app)
    } else {
        false
    };
    let covered = properties_covered
        || bp.in_game()
        || bp.menu.is_some()
        || bp.quick_access.is_some()
        || bp.library_filter_drawer.is_some()
        || bp.game_gear_menu.is_some()
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.osk_open()
        || bp.shortcut_picker.is_some();
    launcher_detail_interface_contrast(&page, steam_skin && bp.is_steam_skin(), covered, || {
        bp.settings.ensure_accessibility_loaded().high_contrast
    })
}

pub(super) fn home_footer_art_band(bp: &mut BigPicture, ui: &Ui, scale: f32) -> Option<Rect> {
    if !ui.is_enabled() || ui.painter().opacity() < 0.999
        || !bp.is_steam_skin() || bp.launch_dialog
        || bp.in_game() || bp.shortcut_picker.is_some()
        || super::super::settings::settings_dropdown_visible(bp)
    {
        return None;
    }
    let high_contrast = chrome_high_contrast(bp, ui, true);
    if !use_home_chrome(bp, high_contrast) { return None; }
    let screen = ui.ctx().content_rect();
    let h = footer_height(screen, scale);
    if !screen.is_finite() || h <= 0.0 { return None; }
    Some(Rect::from_min_max(pos2(screen.left(),screen.bottom()-h), screen.max))
}

fn chrome_high_contrast(bp: &mut BigPicture, ui: &Ui, steam_skin: bool) -> bool {
    if let Some(actual) = launcher_detail_high_contrast(bp, ui, steam_skin) {
        return actual;
    }
    let inherited = ui.ctx().data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast")).unwrap_or(false)
    });
    // The inherited Decky key also combines the FPS ink switch. An ordinary
    // launcher page should use actual interface contrast, not that signal.
    let page = bp.page();
    let launcher_chrome = steam_skin && !bp.in_game()
        && (use_home_chrome(bp, false)
            || launcher_qam_chrome(bp, ui, steam_skin, false)
            || launcher_file_picker_chrome(bp, ui, steam_skin, false)
            || launcher_main_menu_chrome(bp, ui, steam_skin, false)
            || (matches!(PageChrome::route(&page), Some(PageChrome::Library | PageChrome::Settings | PageChrome::Community))
                && bp.menu.is_none() && bp.quick_access.is_none()
                && bp.library_filter_drawer.is_none() && bp.game_gear_menu.is_none()
                && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
                && !bp.pin_modal_open() && !bp.osk_open()
                && bp.shortcut_picker.is_none()));
    home_chrome_high_contrast(launcher_chrome, inherited, || {
        bp.settings.ensure_accessibility_loaded().high_contrast
    })
}

/// Visual-only SteamOS unified chrome gate for the launcher Quick Access Menu
/// (including Decky plugin subpages, Decky native file/folder pickers, return
/// protection frames, preset previews, and slide-out transitions) so the top
/// and bottom bars never degrade to legacy 4-bar grey Wi-Fi / hollow outline
/// bell or drop the bottom-left dynamic controller Menu prompt.
/// Protected lock/PIN/OSK/in-game/high-contrast/AuroraDefault routes stay unchanged.
fn launcher_qam_chrome(bp: &BigPicture, ui: &Ui, steam_skin: bool, high_contrast: bool) -> bool {
    steam_skin && !high_contrast && !bp.in_game()
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && bp.quick_access.is_some()
        && bp.menu.is_none() && bp.library_filter_drawer.is_none() && bp.game_gear_menu.is_none()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.osk_open() && !bp.launch_dialog && !bp.guide_chord_sheet
        && !super::super::settings::settings_dropdown_visible(bp)
}

#[inline]
fn launcher_file_picker_chrome_eligible(
    steam_skin: bool,
    high_contrast: bool,
    in_game: bool,
    root_viewport: bool,
    picker_open: bool,
    other_overlay_or_modal: bool,
) -> bool {
    steam_skin && !high_contrast && !in_game && root_viewport && picker_open && !other_overlay_or_modal
}

/// Visual-only SteamOS unified chrome gate for the launcher shortcut / cover /
/// create-program file picker (`bp.shortcut_picker.is_some()`), keeping modern
/// fan Wi-Fi, solid bell, bright white clock, green charging lightning battery
/// (zero wattage), and dynamic bottom-left controller Menu prompt.
fn launcher_file_picker_chrome(bp: &BigPicture, ui: &Ui, steam_skin: bool, high_contrast: bool) -> bool {
    let blocked = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some()
        || bp.game_gear_menu.is_some()
        || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.is_lock_screen_active()
        || bp.osk_open()
        || bp.launch_dialog
        || bp.guide_chord_sheet
        || super::super::settings::settings_dropdown_visible(bp);
    launcher_file_picker_chrome_eligible(
        steam_skin,
        high_contrast,
        bp.in_game(),
        ui.ctx().viewport_id() == egui::ViewportId::ROOT,
        bp.shortcut_picker.is_some(),
        blocked,
    )
}

/// Ordinary launcher Left Steam Main Menu shares the modern SteamOS top/bottom
/// status chrome (fan Wi-Fi, solid bell + blue dot, green charging battery,
/// zero wattage, full-brightness status ink) instead of degrading to legacy
/// 4-bar signal / hollow outline icons. Protected Power/confirm modals,
/// in-game overlays, and high-contrast keep the protected policy.
fn launcher_main_menu_chrome(bp: &BigPicture, ui: &Ui, steam_skin: bool, high_contrast: bool) -> bool {
    steam_skin && !high_contrast && !bp.in_game()
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && PageChrome::route(&bp.page()).is_some()
        && bp.menu.as_ref().is_some_and(super::super::menu::Menu::ordinary_launcher_chrome)
        && bp.quick_access.is_none() && bp.library_filter_drawer.is_none() && bp.game_gear_menu.is_none()
        && !bp.cloud_conflict.is_open() && !bp.activate_product.is_open()
        && !bp.pin_modal_open() && !bp.is_lock_screen_active()
        && !bp.osk_open() && !bp.launch_dialog && !bp.guide_chord_sheet
        && bp.shortcut_picker.is_none() && !super::super::settings::settings_dropdown_visible(bp)
}

fn standard_launcher_chrome_scale(
    bp: &mut BigPicture,
    ui: &Ui,
    screen: Rect,
    scale: f32,
    steam_skin: bool,
    high_contrast: bool,
) -> Option<f32> {
    (steam_skin
        && !high_contrast
        && !bp.in_game()
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100)
        .then(|| steam_launcher_css_scale(screen, scale, ui.ctx().pixels_per_point()))
}

fn drawer_chrome_appearance(
    native_qam: bool,
    native_main_menu: bool,
    odin: Option<PageChrome>,
) -> ChromeAppearance {
    if native_qam {
        ChromeAppearance::ordinary_launcher_qam()
    } else if native_main_menu {
        ChromeAppearance::ordinary_launcher_main_menu()
    } else {
        odin.into()
    }
}

// Undo only the disabled-painter factor after focus registration. The
// original UI remains disabled, and any transition fade is still applied.
fn restore_covered_status_ink(ui: &mut Ui) {
    let disabled = ui.visuals().disabled_alpha();
    if !ui.is_enabled() && disabled.is_finite() && disabled > 0.0 {
        ui.set_opacity((ui.opacity() / disabled).clamp(0.0, 1.0));
    }
}

#[cfg(test)]
#[test]
fn launcher_qam_status_ink_restores_only_disabled_factor() {
    let ctx = egui::Context::default();
    let mut f = ctx.run_ui(Default::default(), |ui| {
        let mut child = ui.new_child(egui::UiBuilder::new());
        child.multiply_opacity(0.6);
        child.disable();
        assert!(!child.is_enabled());
        restore_covered_status_ink(&mut child);
        assert!((child.opacity() - 0.6).abs() < 0.001);
        assert!(!child.is_enabled());
    });
    f.textures_delta.clear();
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn measured_wifi_strength(signal: Option<u8>, known_disconnected: bool) -> Option<u8> {
    if known_disconnected {
        Some(0)
    } else {
        // A zero/stale reading with unknown radio state is not a disconnect.
        signal.filter(|pct| *pct > 0).map(|pct| u16::from(pct).div_ceil(25).min(4) as u8)
    }
}

/// Stateful Top Bar entry point called from `BigPicture::top_bar()` when `self.is_steam_skin()`.
pub(crate) fn draw_top_bar(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame<'_>, screen: Rect) {
    let s = f.s;
    let dl_summary = super::super::active_download_summary(&f.app.state.downloads);
    let is_recording = super::super::system::recording::RecordingManager::global()
        .try_lock()
        .ok()
        .is_some_and(|m| m.is_recording());
    // Do not advertise a powered but idle radio as a connected peripheral.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let bt_active = bp.sys_status.bluetooth_active()
        && !bp.sys_status.health.bluetooth.connected_devices.is_empty();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let bt_active = false;
    let battery_percent = bp.sys_status.battery_percent;
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let standard_chrome_s = standard_launcher_chrome_scale(bp, ui, screen, s, steam_skin, high_contrast);
    let chrome_s = standard_chrome_s.unwrap_or(s);
    let home_edge_search = use_home_chrome(bp, high_contrast);
    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let route_page = bp.page();
    let native_qam = launcher_qam_chrome(bp, ui, steam_skin, high_contrast);
    let native_picker = launcher_file_picker_chrome(bp, ui, steam_skin, high_contrast);
    let native_main_menu = launcher_main_menu_chrome(bp, ui, steam_skin, high_contrast);
    let native_drawer = native_qam || native_main_menu;
    let sort_chrome = matches!(route_page, Page::Tab(Tab::Library))
        && bp.library_filter_drawer.as_ref().is_some_and(|d| d.is_sort_menu())
        && super::library::w201_sort_chrome_unit(ui, screen, s).is_some();
    let odin = if sort_chrome { Some(PageChrome::Library) } else { PageChrome::for_page(
        &route_page, steam_skin,
        drawer_open || modal_open || bp.osk_open() || high_contrast || bp.in_game()
            || bp.shortcut_picker.is_some() || super::super::settings::settings_dropdown_visible(bp),
        screen, ui.ctx().pixels_per_point(),
    ) };

    let mut layout = compute_top_bar_layout(
        screen,
        chrome_s,
        dl_summary.is_some(),
        is_recording,
        bt_active,
        battery_percent.is_some(),
        drawer_chrome_appearance(native_qam || native_picker, native_main_menu, odin),
    );

    layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, home_edge_search);
    // Watts remain available in QAM Performance, not global Chrome.

    // Use the real Settings route (including its family gate), never register
    // a decorative icon as a dead target or overlap a live status control.
    let home_marks = (odin == Some(PageChrome::Home) && home_edge_search && ui.is_enabled()
        && !bp.launch_dialog)
        .then(|| home_top_marks(layout.bar_rect, home_css_unit(layout.status_unit), layout.search_rect.right()))
        .flatten();
    if let Some(marks) = home_marks {
        layout.search_rect.max.x = marks.settings.left() - marks.css;
    }
    let search_hit = bp.focus.item(ui, top_search_id(), layout.search_rect, screen, Place::Bar);
    if search_hit.focused {
        bp.focus.hide_ring();
    }
    if search_hit.activated {
        bp.open(Page::Search, f.now);
    }

    let gear_focused = if let Some(marks) = home_marks {
        let hit = bp.focus.item(ui, top_settings_id(), marks.settings, screen, Place::Bar);
        if let Some(resp) = &hit.response {
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), t!("Settings")));
        }
        if hit.focused { bp.focus.hide_ring(); }
        if hit.activated && bp.page() == route_page { bp.open(Page::Settings, f.now); }
        hit.focused
    } else {
        false
    };

    let mut dl_focused = false;
    if let Some(dl_rect) = layout.download_rect {
        let dl_hit = bp.focus.item(ui, top_download_id(), dl_rect, screen, Place::Bar);
        dl_focused = dl_hit.focused;
        if dl_hit.focused {
            bp.focus.hide_ring();
        }
        if dl_hit.activated {
            bp.switch_tab(Tab::Downloads, f.now, true);
            nav_sound::play_with_policy(nav_sound::Cue::TabSwitch, bp.nav_sound_policy(f.app));
        }
    }

    let bell_hit = bp.focus.item(ui, top_bell_id(), layout.bell_rect, screen, Place::Bar);
    if bell_hit.focused {
        bp.focus.hide_ring();
    }
    if bell_hit.activated {
        bp.open_quick_access(&ui.ctx().clone(), quick_access::Section::Notifications, f.now);
    }

    // An anonymous avatar is a status icon, not a dead-end profile button.
    let avatar_focused = if f.app.state.steam_id != 0 {
        let hit = bp.focus.item(ui, top_avatar_id(), layout.avatar_rect, screen, Place::Bar);
        if hit.focused { bp.focus.hide_ring(); }
        if hit.activated { bp.open(Page::Profile(f.app.state.steam_id), f.now); }
        hit.focused
    } else {
        false
    };

    // Animate right-to-left white search expansion over `SpMotion::SEARCH_EXPAND_SECS` (`160ms`).
    let expand_secs = if paint::is_reduced_motion_ctx(ui.ctx()) {
        0.0
    } else {
        SpMotion::SEARCH_EXPAND_SECS
    };
    let expand_t = ui
        .ctx()
        .animate_bool_with_time(top_search_id().with("expand"), search_hit.focused, expand_secs)
        .clamp(0.0, 1.0);
    let mut paint_layout = layout;
    if search_hit.focused && !native_drawer && expand_t < 0.999 {
        let min_w = (36.0 * chrome_s).min(layout.search_rect.width());
        let cur_w = min_w + (layout.search_rect.width() - min_w) * expand_t;
        let rect = layout.search_rect;
        paint_layout.search_rect = if odin == Some(PageChrome::Library) {
            rect.with_max_x(rect.left() + cur_w)
        } else {
            rect.with_min_x(rect.right() - cur_w)
        };
    }

    // Focus activation can open the notification drawer or navigate in this
    // frame. Re-read the live cover state before painting the backdrop.
    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let focus_in_bar = search_hit.focused || gear_focused || dl_focused || bell_hit.focused || avatar_focused;
    let page = bp.page();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let native_qam = native_qam && launcher_qam_chrome(bp, ui, steam_skin, high_contrast);
    let native_picker = native_picker && launcher_file_picker_chrome(bp, ui, steam_skin, high_contrast);
    let native_main_menu = native_main_menu && launcher_main_menu_chrome(bp, ui, steam_skin, high_contrast);
    let native_drawer = native_qam || native_main_menu;
    let raw_bg_opacity = if focus_in_bar {
        1.0
    } else {
        (bp.header_bg_opacity / super::super::DEFAULT_HEADER_BG_OPACITY).clamp(0.0, 1.0)
    };
    let opaque = (is_chrome_opaque(&page, drawer_open, modal_open, high_contrast)
        || (matches!(page, Page::Settings) && odin != Some(PageChrome::Settings)))
        && !properties_header_owns_fill(&page, drawer_open, modal_open, high_contrast, focus_in_bar, raw_bg_opacity);
    let odin = odin.filter(|o| !matches!(o, PageChrome::Home | PageChrome::Settings)
        || (page == route_page && !opaque && !bp.osk_open()));
    // Uncovered Settings keeps a transparent top header to y=0 over its two-column
    // backdrop (#2B2D33 rail | #1A1C21 content) unless focus enters the top bar.
    let uncovered_settings = odin == Some(PageChrome::Settings) && !opaque && !focus_in_bar;
    let bg_opacity = if uncovered_settings { 0.0 } else { raw_bg_opacity };

    let appearance = drawer_chrome_appearance(native_qam || native_picker, native_main_menu, odin);
    let unread = f.app.state.notification_badge();

    // A Steam login (including Ethernet) tells us nothing about the radio.
    // Unknown stays unknown on pages and platforms without a measurement.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let wifi_strength = measured_wifi_strength(
        bp.sys_status.health.wifi_details.signal, bp.sys_status.wifi_known_disconnected(),
    );
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let wifi_strength = None;

    let me = f.app.state.me();
    let initials: String = me
        .and_then(|m| m.name.chars().find(|c| !c.is_whitespace()))
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let presence = if f.app.state.playing.is_some() || me.is_some_and(|m| m.in_game()) {
        UserPresence::InGame
    } else if let Some(m) = me {
        match m.state {
            model::PersonaState::Offline | model::PersonaState::Invisible => UserPresence::Offline,
            model::PersonaState::Away | model::PersonaState::Snooze => UserPresence::Away,
            _ => UserPresence::Online,
        }
    } else if f.app.state.online() {
        UserPresence::Online
    } else {
        UserPresence::Offline
    };

    let session_clock = (!bp.in_game() && !high_contrast && steam_skin)
        .then(|| bp.settings.gap2_session_clock()).flatten();
    let clock_text = if let Some(text) = session_clock.as_deref() {
        text
    } else if bp.sys_status.clock.is_empty() {
        ""
    } else {
        bp.sys_status.clock.as_str()
    };

    let download_summary = dl_summary.as_ref().map(|(frac, label)| (*frac, label.as_str()));
    let state = TopBarState {
        bg_opacity,
        opaque,
        page_title: (matches!(route_page, Page::Settings) && opaque && !native_drawer).then(|| t!("Settings")),
        search_focused: search_hit.focused && !native_drawer,
        home_edge_search,
        search_placeholder: t!("Search games"),
        download_summary,
        download_focused: dl_focused && !native_drawer,
        unread_notifications: unread,
        bell_focused: bell_hit.focused && !native_drawer,
        is_recording,
        bluetooth_active: bt_active,
        wifi_strength,
        battery_percent,
        battery_charging: bp.sys_status.battery_charging,
        clock_text,
        avatar_initials: &initials,
        presence,
        avatar_focused: avatar_focused && !native_drawer,
        skip_avatar_fill: true,
    };

    if !state.opaque && let Page::Game(app_id) = bp.page() {
        paint_detail_blur(ui, paint_layout.bar_rect, app_id, state.bg_opacity);
    }
    if sort_chrome {
        // The official sort modal suppresses Search but keeps the real status
        // strip bright. Undo ONLY the disabled painter factor, not disabled
        // input or transition opacity; timings/identity/radio data stay live.
        paint_layout.search_rect = Rect::NOTHING;
        restore_covered_status_ink(ui);
    } else if native_drawer || native_picker {
        // Left Menu, QAM (including Decky subpages & file pickers), and launcher
        // file-picker top-bar icons paint at full brightness (luma=255), undoing
        // only bar_ui's disabled alpha factor without altering input gating.
        restore_covered_status_ink(ui);
    }
    let p = ui.painter().clone();
    let full_top_band = Rect::from_min_size(
        screen.min,
        vec2(screen.width(), header_height(screen, s).max(paint_layout.bar_rect.height())),
    );
    if uncovered_settings && full_top_band.is_positive() {
        // Extend Settings' left rail (#2B2D33) and right pane (#1A1C21) cleanly to y=0
        // under the transparent header, eliminating the opaque #0A0D10 top strip.
        let rail_scale = standard_chrome_s
            .and_then(|_| {
                super::settings_paint::launcher_shell_metrics(
                    screen,
                    f.view,
                    s,
                    ui.ctx().pixels_per_point(),
                    f.app.prefs.bigpicture_scale,
                    1.06,
                )
            })
            .map_or(s, |m| m.rail_scale);
        let (rail, pane) = super::settings_paint::columns(
            full_top_band,
            super::settings_paint::rail_width(full_top_band.width(), rail_scale),
        );
        super::settings_paint::paint_columns(&p.with_clip_rect(full_top_band), rail, pane);
    } else if state.opaque && !native_main_menu && full_top_band.bottom() > paint_layout.bar_rect.bottom() {
        p.rect_filled(full_top_band, CornerRadius::ZERO, SpPalette::FOOTER_QAM_BG);
    }
    let passive_menu_home_marks = (native_main_menu && matches!(route_page, Page::Tab(Tab::Home)))
        .then(|| {
            home_top_marks(
                paint_layout.bar_rect,
                home_css_unit(paint_layout.status_unit),
                paint_layout.search_rect.right(),
            )
        })
        .flatten();
    let marks_to_paint = home_marks
        .map(|marks| (marks, gear_focused))
        .or_else(|| passive_menu_home_marks.map(|marks| (marks, false)));
    paint_top_bar_with_home_marks(&p, &paint_layout, &state, appearance, marks_to_paint);

    // Paint real square 32×32px avatar texture (fallback to `#2d323d` square + initials when unloaded).
    let avatar_url = me.and_then(|m| m.avatar_hash.as_deref())
        .filter(|hash| !hash.is_empty() && !hash.bytes().all(|byte| byte == b'0'))
        .map(|hash| model::art::avatar_full(Some(hash)));
    let measured_status = appearance.native_ink(state.opaque);
    let av_rect = top_avatar_ink_rect(layout.avatar_rect, paint_layout.status_unit, measured_status);
    if av_rect.is_positive() {
        let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * chrome_s);
        if !avatar_url.as_deref().is_some_and(|url| w::paint_cover(ui, av_rect, url, cr)) {
            paint_avatar_fallback(&p, av_rect, &initials, chrome_s);
        }
        paint_top_avatar_presence(
            &p, av_rect, paint_layout.bar_rect, presence, paint_layout.status_unit, appearance.native(), measured_status,
        );
    }
}

// ---------- Pure Bottom Action Bar Geometry & Painter (headlessly unit-testable) ----------


/// Logical layout gate shared by the semantic footer and its keyboard-only F9 menu.
/// Compute a readable logical unit; actual translated labels are measured before painting.
pub(in crate::bigpicture) fn gap6_keyboard_unit(bp: &mut BigPicture, ui: &Ui, screen: Rect, scale: f32, keyboard: bool) -> Option<f32> {
    let eligible = keyboard && !bp.in_game() && bp.is_steam_skin()
        && !bp.launch_dialog && bp.menu.as_ref().is_none_or(|m| m.gap6_main_root()) && bp.quick_access.is_none()
        && bp.library_filter_drawer.is_none() && !bp.cloud_conflict.is_open()
        && !bp.activate_product.is_open() && !bp.pin_modal_open() && !bp.osk_open()
        && bp.shortcut_picker.is_none() && ui.is_enabled()
        && !bp.settings.ensure_accessibility_loaded().high_contrast;
    if !eligible || !primitives::rect_is_finite(screen) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    // Use the adaptive legend when the fixed keyboard hints have no room.
    footer_flow::unit(screen.width(), footer_height(screen, scale), paint::MIN_HIT_TARGET_PX)
}

fn draw_gap6_keyboard_footer(bp: &mut BigPicture, ui: &mut Ui, f: &Frame<'_>, screen: Rect,
    page: &Page) -> bool {
    use footer_flow::Key;
    // Overlay owners still receive A/B/Guide from their existing input paths;
    // they must never reveal the covered grid's options or sort action.
    let sort = matches!(page, Page::Tab(Tab::Library))
        && bp.library_filter_drawer.as_ref().is_some_and(|d| d.is_sort_menu());
    let overlay = if let Some(gear) = &bp.game_gear_menu {
        if !gear.gap6_legend { return false; }
        true
    } else { bp.menu.is_some() || sort };
    let home = matches!(page, Page::Tab(Tab::Home));
    let library = matches!(page, Page::Tab(Tab::Library));
    if !(home || library || matches!(page, Page::Game(_))) { return false; }
    let keyboard = bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints);
    let profile = if sort {
        // Only a genuine keyboard edge/explicit keyboard preference gets keycaps;
        // the controller legend and other modals/OSK stay on their normal paths.
        if !keyboard || !ui.is_enabled() { return false; }
        super::library::w201_sort_chrome_unit(ui, screen, f.s)
    } else { gap6_keyboard_unit(bp, ui, screen, f.s, keyboard) };
    let Some(u) = profile else { return false; };
    let bar_h = footer_height(screen, f.s);
    let mut card = None;
    let options = if overlay { false } else if home {
        match bp.steam_home_navigation.footer(&bp.focus) {
            HomeFooter::Carousel { options } => options,
            HomeFooter::LowerTabs => return false,
        }
    } else if library {
        if bp.library_search_open || bp.steam_library_tab != super::library::LibraryTab::AllGames { return false; }
        let Some(painted) = super::library::gap6_footer_card(ui, bp.focus.current) else { return false; };
        card = painted;
        card.is_some()
    } else { true };
    let bar = Rect::from_min_max(pos2(screen.left(),screen.bottom()-bar_h), screen.max);
    let p = ui.painter().with_clip_rect(bar);
    let command = |key| match key {
            Key::Menu => ("Home", t!("Menu"), Some(Press::Guide)),
            Key::Filter => ("F3", t!("Filters"), Some(Press::X)),
            Key::Sort => ("F4", t!("Sort by"), Some(Press::Start)),
            Key::Options => ("F9", t!("Options"), (!library).then_some(Press::Start)),
            Key::Select => ("Enter", t!("Select"), Some(Press::A)),
            Key::Back => ("Esc", t!("Back"), Some(Press::B)),
        };
    let Some(slots) = footer_flow::fitted_slots(library && !overlay, options, bar.width() / u, |key| {
        let (cap,label,_) = command(key);
        let width = |v: &str| p.layout_no_wrap(v.to_owned(), w::font(29.0 * u), Color32::WHITE).size().x / u;
        (width(cap),width(label))
    }) else { return false; };
    let odin = Some(if home { PageChrome::Home } else if library { PageChrome::Library } else { PageChrome::Detail });
    if sort {
        // Measured bottom strip is near-neutral charcoal, not solid black.
        p.rect_filled(bar, CornerRadius::ZERO, Color32::from_gray(6));
    } else {
        paint_footer_chrome_for_home(&p, bar, &[], GlyphFamily::Keyboard, f.s, overlay, home && !overlay, if overlay { None } else { odin });
    }
    let cy = bar.center().y;
    let x = |v| screen.left() + v * u;
    let last = bp.flash.filter(|(_, at)| (0.0..0.3).contains(&(f.now - at))).map(|(press,_)| press);
    for (key,l,kw,tx,r) in slots {
        let (cap,label,press) = command(key);
        let key_rect = Rect::from_min_size(pos2(x(l),cy-22.5*u), vec2(kw*u,45.0*u));
        let hit = Rect::from_min_max(pos2(x(l),bar.top()),pos2(x(r),bar.bottom()));
        let resp = ui.interact(hit, Id::unique(("w195-gap6-footer",cap)), Sense::click());
        let active = resp.is_pointer_button_down_on() || (press.is_some() && last==press);
        let ink = Color32::from_rgb(35,38,46);
        p.rect_filled(key_rect, primitives::corner_radius(5.0*u),
            if active { Color32::from_rgb(180,210,237) } else { Color32::WHITE });
        p.text(key_rect.center(), Align2::CENTER_CENTER, cap, w::font(29.0*u), ink);
        p.with_clip_rect(hit).text(pos2(x(tx),cy), Align2::LEFT_CENTER, label,
            w::font(29.0*u), Color32::WHITE);
        if resp.clicked() {
            if let Some(press) = press { bp.pointer_hint = Some(press); }
            else if let Some(id) = card { bp.open_game_gear_menu(id, f.now); }
            ui.ctx().request_repaint();
        }
    }
    true
}

/// Stateful Bottom Action Bar entry point called from `BigPicture::hint_bar()` when `self.is_steam_skin()`.
/// Builds contextual prompts per screen (ignoring Aurora raw text `left` strings so 0 keyboard strings leak).
pub(crate) fn draw_footer_bar(bp: &mut BigPicture, ui: &mut Ui, f: &Frame<'_>, screen: Rect) {
    let pad_mode = bp.effective_pad_mode(f.app.prefs.bigpicture_hints);
    let drawer_open =
        bp.menu.is_some() || bp.quick_access.is_some() || bp.library_filter_drawer.is_some();
    let conflict_open = bp.cloud_conflict.is_open();
    let activate_open = bp.activate_product.is_open();
    let pin_open = bp.pin_modal_open();
    let gear_open = bp.game_gear_menu.is_some();
    let modal_open = conflict_open || activate_open || pin_open || gear_open;
    let osk_open = bp.osk_open();

    let back = if conflict_open || pin_open {
        t!("Cancel")
    } else if activate_open {
        if bp.activate_product.is_activated() {
            t!("Close")
        } else {
            t!("Cancel")
        }
    } else if let Some(gear) = &bp.game_gear_menu {
        if gear.view == super::game_menus::GearMenuView::Root {
            t!("Close")
        } else {
            t!("Back")
        }
    } else if bp.library_filter_drawer.as_ref().is_some_and(|drawer| drawer.is_sort_menu()) {
        t!("Cancel")
    } else if let Some(menu) = &bp.menu {
        menu.back_label()
    } else if drawer_open || osk_open {
        t!("Close")
    } else {
        t!("Back")
    };

    let page = bp.page();
    if draw_gap6_keyboard_footer(bp, ui, f, screen, &page) { return; }
    let hints = steam_page_footer_prompts(
        &page,
        drawer_open,
        modal_open,
        bp.shortcut_picker.is_some(),
        (screens::x_hint(bp), screens::y_hint(bp)),
        back,
        bp.is_steam_home_page().then(|| bp.steam_home_navigation.footer(&bp.focus)),
    );
    let mut hints = hints;
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    if (launcher_qam_chrome(bp, ui, steam_skin, high_contrast)
        || launcher_file_picker_chrome(bp, ui, steam_skin, high_contrast)
        || launcher_main_menu_chrome(bp, ui, steam_skin, high_contrast))
        && !hints.iter().any(|(p, _)| *p == Press::Guide)
    {
        // QAM (including Decky plugin subpages & file pickers), file pickers,
        // and Left Menu expose the dynamic bottom-left controller Menu prompt
        // without ever hardcoding a STEAM pill.
        hints.insert(0, (Press::Guide, t!("Menu").into()));
    }

    if !drawer_open && !modal_open {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if let Some(select_idx) = hints.iter().position(|(p, _)| *p == Press::A) {
            if matches!(page, Page::Broadcasts(_, Some(_))) {
                hints[select_idx].1 = t!("Play / pause").into();
                hints.insert(select_idx, (Press::X, t!("Mute / unmute").into()));
            } else if let Some(Page::CommunityNews(
                _,
                screens::community_news::View::Article {
                    alternate,
                    revealed,
                    ..
                },
            )) = bp.stack.last()
            {
                if alternate.is_some() {
                    hints[select_idx].1 = if *revealed {
                        t!("Hide spoilers")
                    } else {
                        t!("Show spoilers")
                    }
                    .into();
                } else {
                    hints.remove(select_idx);
                }
            } else if matches!(
                bp.stack.last(),
                Some(
                    Page::Broadcasts(_, None)
                        | Page::CommunityNews(_, screens::community_news::View::Headlines(_))
                )
            ) && f.app.state.online()
            {
                hints.insert(select_idx, (Press::Y, t!("Refresh").into()));
            }
        }
    }

    draw_footer_items(bp, ui, f.s, screen, pad_mode, f.now, &hints);
}

/// Stateful entry point called from `BigPicture::draw_hint_bar_items()` when `self.is_steam_skin()`
/// (covers `login.rs:578` and any explicit hint slice caller).
pub(crate) fn draw_footer_items(
    bp: &mut BigPicture,
    ui: &mut Ui,
    s: f32,
    screen: Rect,
    pad_mode: bool,
    now: f64,
    hints: &[(Press, String)],
) {
    let steam_skin = bp.is_steam_skin();
    let high_contrast = chrome_high_contrast(bp, ui, steam_skin);
    let standard_footer_s = standard_launcher_chrome_scale(bp, ui, screen, s, steam_skin, high_contrast);
    let footer_s = standard_footer_s.unwrap_or(s);
    let bar_h = if let Some(css_s) = standard_footer_s {
        // Unified SteamOS `.BasicFooter`: 41.5 CSS px * 1.42 = 58.93px (~59px, y=1021..1080).
        standard_launcher_footer_height(screen, css_s)
    } else {
        footer_height(screen, s)
    };
    let bar_rect = Rect::from_min_max(pos2(screen.left(), screen.bottom() - bar_h), screen.max);
    let family = bp.active_glyph_family(pad_mode);
    // Preserve physical A/B labels under the existing input preference.
    let swap_face_ink = pad_mode && super::super::input::active_pad_glyph_family().is_some()
        && super::super::input::swapped_ab();
    let page = bp.page();
    let keyboard_delete = matches!(page, Page::Search | Page::Chat(_))
        || (page.library_field() && bp.library_search_open)
        || bp.profile.active_text_mut(&page).is_some();
    let flash_press = bp
        .flash
        .filter(|(_, at)| (0.0..0.3).contains(&(now - at)))
        .map(|(press, _)| press);
    let has_guide = hints.iter().any(|(p, _)| *p == Press::Guide);

    let prompts: Vec<FooterPrompt<'_>> = hints
        .iter()
        .enumerate()
        .map(|(idx, (press, label))| {
            let glyph = if !pad_mode && *press == Press::X && keyboard_delete {
                SteamGlyph::KeyCap("Backspace")
            } else {
                let display = match (*press, swap_face_ink) {
                    (Press::A, true) => Press::B,
                    (Press::B, true) => Press::A,
                    _ => *press,
                };
                SteamGlyph::from_press(display, family)
            };
            let align_left =
                matches!(press, Press::Guide) || (*press == Press::Start && !has_guide);
            FooterPrompt {
                glyph,
                label: label.as_str(),
                align_left,
                flashed: flash_press == Some(*press),
                hint_index: idx,
            }
        })
        .collect();

    let drawer_open = bp.quick_access.is_some()
        || bp.menu.is_some()
        || bp.library_filter_drawer.is_some();
    let modal_open = bp.cloud_conflict.is_open()
        || bp.activate_product.is_open()
        || bp.pin_modal_open()
        || bp.game_gear_menu.is_some();
    let odin = PageChrome::for_page(
        &page, steam_skin,
        drawer_open || modal_open || bp.osk_open() || high_contrast || bp.in_game()
            || bp.shortcut_picker.is_some() || super::super::settings::settings_dropdown_visible(bp),
        screen, ui.ctx().pixels_per_point(),
    );
    let opaque = is_chrome_opaque(&page, drawer_open, modal_open, high_contrast)
        || (matches!(page, Page::Settings) && odin != Some(PageChrome::Settings));
    let p = ui.painter().with_clip_rect(screen);
    let native_qam = launcher_qam_chrome(bp, ui, steam_skin, high_contrast);
    let native_picker = launcher_file_picker_chrome(bp, ui, steam_skin, high_contrast);
    let native_main_menu = launcher_main_menu_chrome(bp, ui, steam_skin, high_contrast);
    let home = use_home_chrome(bp, high_contrast);
    if odin == Some(PageChrome::Settings) && !opaque {
        let top = screen.bottom() - footer_height(screen, s).max(bar_h);
        if top < bar_rect.top() {
            // Paint only any narrow band above `bar_rect` (e.g. inflated scale);
            // `paint_footer_chrome_with_material` paints the shared two-column
            // backdrop inside `bar_rect` itself (`HL_DRIFT = 0`).
            let gap_band = Rect::from_min_max(
                pos2(screen.left(), top),
                pos2(screen.right(), bar_rect.top()),
            );
            let rail_scale = standard_footer_s.map_or(s, |css_s| (s * 1.06).min(css_s));
            let (rail, pane) = settings_paint::columns(
                gap_band,
                settings_paint::rail_width(gap_band.width(), rail_scale),
            );
            settings_paint::paint_columns(&p.with_clip_rect(gap_band), rail, pane);
        }
    }
    let library_material = (odin == Some(PageChrome::Library) && !opaque
        && bp.steam_library_tab == super::library::LibraryTab::Installed && !bp.library_search_open)
        .then_some(super::library_backplate_paint::paint_live_library_footer_glass as fn(&Painter, Rect));
    let hit_rects = if native_qam || native_picker || native_main_menu {
        // Translucent rgba(0,0,0,0.50) footer composite over the live drawer/backdrop
        // (solid #000000 only in high-contrast), preserving dynamic controller glyphs.
        paint_footer_chrome_with_material(
            &p,
            bar_rect,
            &prompts,
            family,
            footer_s,
            high_contrast,
            false,
            drawer_chrome_appearance(native_qam || native_picker, native_main_menu, odin),
            None,
        )
    } else if home || odin.is_some() {
        paint_footer_chrome_with_material(&p, bar_rect, &prompts, family, footer_s, opaque, home, odin, library_material)
    } else {
        paint_footer_chrome(&p, bar_rect, &prompts, family, footer_s, opaque)
    };

    let min_target = (44.0 * footer_s).max(paint::MIN_HIT_TARGET_PX);
    for (i, &(hint_index, item_rect)) in hit_rects.iter().enumerate() {
        let Some((press, label)) = hints.get(hint_index) else {
            continue;
        };
        let hit = Rect::from_center_size(
            item_rect.center(),
            vec2(item_rect.width().max(min_target), item_rect.height().max(min_target)),
        )
        .intersect(bar_rect);
        // The paint slots are ordered left-to-right; expanded touch targets
        // share the gap but never steal a neighbouring action on narrow bars.
        let left = i.checked_sub(1).map_or(bar_rect.left(), |j|
            (hit_rects[j].1.right() + item_rect.left()) * 0.5);
        let right = hit_rects.get(i + 1).map_or(bar_rect.right(), |(_, next)|
            (item_rect.right() + next.left()) * 0.5);
        let hit = hit.intersect(Rect::from_min_max(pos2(left, bar_rect.top()), pos2(right, bar_rect.bottom())));
        if !hit.is_positive() { continue; }
        let resp = ui.interact(
            hit,
            Id::unique(("bp-steam-footer", hint_index, label)),
            Sense::click(),
        );
        if resp.clicked() {
            bp.pointer_hint = Some(if bp.in_game() && *press == Press::Guide {
                Press::Start
            } else {
                *press
            });
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scrolled_detail_frost_draws_only_the_intersected_hero_with_cover_uvs() {
        let ctx = egui::Context::default();
        let bar = Rect::from_min_max(pos2(80.0, 0.0), pos2(880.0, 40.0));
        let hero = Rect::from_min_max(pos2(80.0, -100.0), pos2(880.0, 300.0));
        let mut texture_id = None;
        let mut keep_texture = None;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let handle = ui.ctx().load_texture(
                "offline-detail-hero-fixture",
                egui::ColorImage::filled([4, 3], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            let texture = egui::load::SizedTexture { id: handle.id(), size: vec2(4.0, 3.0) };
            texture_id = Some(handle.id());
            keep_texture = Some(handle);
            assert!(detail_blur_shape(texture, hero, bar, 0.0).is_none());
            assert!(detail_blur_shape(texture, hero.translate(vec2(0.0, -320.0)), bar, 1.0).is_none());
            ui.painter().add(detail_blur_shape(texture, hero, bar, 0.5).expect("blur mesh"));
        });
        out.textures_delta.clear();
        let mesh = out.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Mesh(mesh) if Some(mesh.texture_id) == texture_id => Some(mesh),
            _ => None,
        }).expect("header painter did not emit a textured mesh");
        assert_eq!(mesh.vertices.len(), 4);
        for v in &mesh.vertices {
            assert!(bar.contains(v.pos));
            assert!((v.uv.x - (v.pos.x - 80.0) / 800.0).abs() < 1e-4);
            assert!((v.uv.y - (v.pos.y + 200.0) / 600.0).abs() < 1e-4);
            assert!(v.color.a() < 255);
        }
        assert!(keep_texture.is_some());
    }

    use super::*;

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

    fn overlap_area(a: Rect, b: Rect) -> f32 {
        let inter = a.intersect(b);
        if inter.is_positive() {
            inter.width() * inter.height()
        } else {
            0.0
        }
    }

    fn sample_top_state() -> TopBarState<'static> {
        TopBarState {
            bg_opacity: 1.0,
            opaque: false,
            page_title: None,
            search_focused: false,
            home_edge_search: false,
            search_placeholder: "Search games",
            download_summary: Some((0.42, "42%")),
            download_focused: false,
            unread_notifications: 3,
            bell_focused: false,
            is_recording: true,
            bluetooth_active: true,
            wifi_strength: Some(4),
            battery_percent: Some(85),
            battery_charging: false,
            clock_text: "14:30",
            avatar_initials: "A",
            presence: UserPresence::Online,
            avatar_focused: false,
            skip_avatar_fill: false,
        }
    }




    #[test]
    fn w20_home_chrome_selects_real_room() {
        let page = Page::Tab(Tab::Home);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(768.0, 432.0));
        assert_eq!(PageChrome::for_page(&page, true, false, screen, 2.5), Some(PageChrome::Home));
        for p in [Page::Embedded("community".into(), None), Page::Embedded("inventory".into(), Some("90/440".into())),
            Page::Embedded("market".into(), None), Page::Market(super::super::super::MarketTab::Listings)] {
            assert_eq!(PageChrome::for_page(&p, true, false, screen, 1.0), Some(PageChrome::Community));
            assert_eq!(PageChrome::for_page(&p, true, true, screen, 1.0), None);
        }
        assert!(PageChrome::route(&Page::Embedded("bp-family-management".into(), None)).is_none());
        for scale in [0.0, f32::NAN, f32::INFINITY] {
            assert_eq!(PageChrome::for_page(&page, true, false, screen, scale), None);
        }
        assert_eq!(PageChrome::for_page(&page, true, true, screen, 2.5), None);
        assert_eq!(PageChrome::for_page(&page, false, false, screen, 2.5), None);
        assert_eq!(PageChrome::for_page(&Page::Tab(Tab::Library), true, false, screen, 2.5), Some(PageChrome::Library));
    }


    #[test]
    fn w26_detail_chrome_paints_only_measured_wifi_and_reuses_native_bell() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(99), true), Some(0));
        assert_eq!(measured_wifi_strength(Some(42), false), Some(2));
        assert!(solid_native_status_bell(Some(PageChrome::Detail), false));
        assert!(solid_native_status_bell(Some(PageChrome::Home), false));
        assert!(!solid_native_status_bell(Some(PageChrome::Detail), true));
        assert!(solid_native_status_bell(Some(PageChrome::Library), false));

        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bell = Rect::from_min_size(pos2(1395.0, 10.0), vec2(76.0, 52.0));
        let wifi = Rect::from_min_size(pos2(1512.0, 10.0), vec2(72.0, 52.0));
        for (i, (odin, covered, value, expected_arc, slash)) in [
            (Some(PageChrome::Detail), false, None, true, false),
            (Some(PageChrome::Detail), false, Some(2), true, false),
            (None, true, None, false, false),
            (None, true, Some(0), false, true),
        ].into_iter().enumerate() {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(1.0 + i as f64),
                ..Default::default() }, |ui| {
                paint_bell_cell(ui.painter(), bell, 1, false, 1.8, solid_native_status_bell(odin, covered));
                paint_status_wifi(ui.painter(), wifi, value, odin.is_some(), 1.8);
            });
            out.textures_delta.clear();
            // Foreground geometry only: do not claim a screenshot-pass with
            // modeled telemetry or satisfy it with a red/white fabricated icon.
            let solid = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Path(path)
                if path.closed && path.fill == SpPalette::HIGH_EMPHASIS && path.points.iter().all(|p| bell.contains(*p))));
            assert_eq!(solid, odin == Some(PageChrome::Detail) && !covered);
            let has_arcs = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::Path(path)
                if !path.closed && path.points.len() == 9 && path.points.iter().all(|p| wifi.contains(*p))));
            assert_eq!(has_arcs, expected_arc);
            let has_slash = out.shapes.iter().any(|item| matches!(&item.shape, egui::Shape::LineSegment { points, stroke }
                if stroke.color == SpPalette::DESTRUCTIVE_RED && points.iter().all(|p| wifi.contains(*p))));
            assert_eq!(has_slash, slash);
        }
    }

    #[test]
    fn w22_odin_detail_and_properties_use_real_accessibility_without_unmasking_overlays() {
        // The inherited flag is true even when only FPS ink is configured.
        let inherited = true;
        for page in [Page::Game(440), Page::GameManage(440)] {
            let normal = launcher_detail_interface_contrast(&page, true, false, || false)
                .unwrap_or(inherited);
            let accessibility = launcher_detail_interface_contrast(&page, true, false, || true)
                .unwrap_or(inherited);
            assert!(!normal);
            assert!(accessibility);
            if matches!(page, Page::Game(_)) {
                assert!(!is_chrome_opaque(&page, false, false, normal));
                assert!(is_chrome_opaque(&page, false, false, accessibility));
                assert!(is_chrome_opaque(&page, true, false, normal));
                assert!(is_chrome_opaque(&page, false, true, normal));
            } else {
                assert!(properties_header_owns_fill(&page, false, false, normal, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, false, accessibility, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, true, normal, false, 0.0));
                assert!(!properties_header_owns_fill(&page, false, false, normal, true, 0.0));
            }
            assert_eq!(
                launcher_detail_interface_contrast(&page, true, true, || panic!("covered")),
                None,
            );
            assert_eq!(
                launcher_detail_interface_contrast(&page, false, false, || panic!("non-Odin")),
                None,
            );
        }
        assert_eq!(
            launcher_detail_interface_contrast(&Page::Settings, true, false, || panic!("other route")),
            None,
        );
    }

    #[test]
    fn w20_home_uses_interface_contrast_not_fps_tint() {
        assert!(!home_chrome_high_contrast(true, true, || false), "FPS digits are not interface contrast");
        assert!(home_chrome_high_contrast(true, false, || true), "actual accessibility takes precedence");
        assert!(home_chrome_high_contrast(false, true, || panic!("other panels must not read it")));
    }

    #[test]
    fn w52t_home_header_composites_only_scroll_opacity_inside_reserved_band() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Home);
        let mut layout = compute_top_bar_layout(screen, 1.5, false, false, false, false, odin);
        assert_eq!(layout.bar_rect.height(), header_height(screen, 1.5));
        layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, true);
        assert_eq!(layout.search_rect.min, screen.min);
        assert!(layout.search_rect.right() < layout.bell_rect.left());
        assert!((layout.bell_rect.center().y - layout.bar_rect.center().y).abs() < 0.5);
        let mut state = sample_top_state();
        state.bg_opacity = 0.0;
        state.home_edge_search = true;
        state.wifi_strength = Some(2);
        state.battery_percent = None;
        state.clock_text = "07:58";
        for (focus, opaque, route, opacity, expected_fill) in [
            (false, false, odin, 0.0, None),
            (false, false, odin, 0.5, Some(Color32::from_black_alpha(64))),
            (true, false, odin, 1.0, Some(SpPalette::BAR_TRANSLUCENT_BG)),
            (false, true, None, 0.0, Some(SpPalette::FOOTER_QAM_BG)),
            (false, false, None, 0.0, None),
        ] {
            state.search_focused = focus;
            state.opaque = opaque;
            state.bg_opacity = opacity;
            state.unread_notifications = usize::from(focus);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, route),
            );
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            let bar_fill = shapes.iter().find_map(|shape| match shape {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            });
            assert_eq!(bar_fill, expected_fill);
            assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
                if m.vertices.len() == 4 && m.vertices[0].pos == layout.bar_rect.left_top()
                    && m.vertices[2].color == Color32::TRANSPARENT)));
            if route == odin {
                let font = shapes.iter().find_map(|shape| match shape {
                    egui::Shape::Text(t) if t.galley.job.text == state.clock_text =>
                        Some(&t.galley.job.sections[0].format.font_id),
                    _ => None,
                }).expect("live clock");
                assert_eq!(*font, w::font_medium(16.0 * home_css_unit(1.5)));
            }
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == layout.search_rect && r.fill == SpPalette::FOCUS_BG)), focus);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Circle(circle)
                if circle.fill == SpPalette::BLUE_8 && layout.bell_rect.contains(circle.center))), focus);
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == state.clock_text)));
            assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text.ends_with('%'))));
        }
    }

    #[test]
    fn w20_home_wifi_does_not_substitute_steam_login_for_signal() {
        assert_eq!(measured_wifi_strength(None, false), None);
        assert_eq!(measured_wifi_strength(Some(71), false), Some(3));
        assert_eq!(measured_wifi_strength(Some(0), false), None);
        assert_eq!(measured_wifi_strength(Some(100), true), Some(0));
        let ctx = egui::Context::default();
        let slot = Rect::from_min_size(pos2(30.0, 30.0), vec2(42.0, 42.0));
        for (signal, white_arcs, slash) in [(None, 0, false), (Some(0), 0, true), (Some(2), 1, false), (Some(4), 3, false)] {
            let mut out = ctx.run_ui(egui::RawInput::default(),
                |ui| paint_odin_wifi_icon(ui.painter(), slot, signal, 1.5));
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().filter(|shape| matches!(shape, egui::Shape::Path(path)
                if path.stroke.color == egui::epaint::ColorMode::Solid(SpPalette::HIGH_EMPHASIS))).count(), white_arcs);
            assert_eq!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
                if stroke.color == SpPalette::DESTRUCTIVE_RED)), slash);
        }
    }

    #[test]
    fn w20_odin_home_options_badge_does_not_turn_into_a_fictitious_back_action() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let page = Page::Tab(Tab::Home);
        let hints = steam_page_footer_prompts(
            &page, false, false, false, (None, None), t!("Back"),
            Some(HomeFooter::Carousel { options: true }),
        );
        assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(),
            [Press::Guide, Press::Start, Press::A, Press::QuickAccess]);
        for (family, odin, home, expected_arrow) in [
            (GlyphFamily::Xbox, Some(PageChrome::Home), true, true),
            (GlyphFamily::Xbox, None, true, false),
            (GlyphFamily::Keyboard, Some(PageChrome::Home), true, false),
            (GlyphFamily::Nintendo, Some(PageChrome::Home), true, false),
        ] {
            let prompts = hints.iter().enumerate().map(|(i, (press, label))| FooterPrompt {
                glyph: SteamGlyph::from_press(*press, family), label, align_left: *press == Press::Guide,
                flashed: false, hint_index: i,
            }).collect::<Vec<_>>();
            let mut hit_rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { hit_rects = paint_footer_chrome_for_home(
                    ui.painter(), bar, &prompts, family, 1.5, false, home, odin,
                ); },
            );
            out.textures_delta.clear();
            assert_eq!(hit_rects.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1, 2, 3]);
            assert!(hit_rects.iter().all(|(_, r)| r.is_positive() && bar.contains_rect(*r)));
            let options = hit_rects[1].1;
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
                if path.closed && path.points.len() == 3
                    && path.fill == SpPalette::FOCUS_INK
                    && path.points.iter().all(|pt| options.contains(*pt)))), expected_arrow);
        }
    }

#[test]
    fn w52w_home_avatar_ink_fits_reserved_hit_slot_and_only_home_uses_css_scale() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let layout = compute_top_bar_layout(screen, 1.5, false, false, false, true,
            Some(PageChrome::Home));
        let slot = layout.avatar_rect;
        let ink = top_avatar_ink_rect(slot, layout.status_unit, true);
        assert!((ink.width() - 45.44).abs() < 0.001);
        assert!((ink.height() - 45.44).abs() < 0.001);
        assert!((slot.width() - 48.0).abs() < 0.001);
        assert!((slot.right() - ink.right()).abs() < 0.001);
        assert!((slot.center().y - ink.center().y).abs() < 0.001);
        assert!(slot.contains_rect(ink));
        assert!(!ink.intersect(layout.clock_rect).is_positive());
        assert_eq!(top_avatar_ink_rect(slot, layout.status_unit, false), slot);
        let mut state = sample_top_state();
        state.opaque = false;
        state.avatar_focused = true;
        state.skip_avatar_fill = false;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, Some(PageChrome::Home)));
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == ink && r.fill == SpPalette::GREYNEUTRAL_7)));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.rect == slot.expand(2.0 * layout.status_unit).intersect(layout.bar_rect)
                && r.fill == SpPalette::FOCUS_BG)));
        let tiny = Rect::from_min_size(pos2(12.0, 8.0), vec2(18.0, 18.0));
        assert_eq!(top_avatar_ink_rect(tiny, 1.5, true), tiny);
    }

    #[test]
    fn w52x_home_avatar_has_separate_presence_ink_without_legacy_ring_regression() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        // TB-0c native status is shared by every routed page, not Home-only:
        // the measured avatar strip replaces the legacy border for Detail too.
        for (page, opaque, presence, expect_strip) in [
            (Some(PageChrome::Home), false, UserPresence::Offline, true),
            (Some(PageChrome::Home), false, UserPresence::InGame, true),
            (Some(PageChrome::Home), true, UserPresence::Offline, false),
            (Some(PageChrome::Detail), false, UserPresence::InGame, true),
            (None, false, UserPresence::Offline, false),
        ] {
            let layout = compute_top_bar_layout(screen, 1.5, false, false, false, true, page);
            let mut state = sample_top_state();
            state.opaque = opaque;
            state.presence = presence;
            state.skip_avatar_fill = false;
            let image = top_avatar_ink_rect(layout.avatar_rect, layout.status_unit, expect_strip);
            let strip = home_avatar_presence_strip(image, layout.bar_rect);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.5, page));
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            let has_strip = shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == strip && r.fill == presence.accent_color()
                    && r.corner_radius == CornerRadius::ZERO));
            let has_border = shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
                if r.rect == image && r.stroke.color == presence.accent_color()));
            assert_eq!(has_strip, expect_strip);
            assert_eq!(has_border, !expect_strip);
            if expect_strip {
                assert!((strip.width() - 4.26).abs() < 0.001);
                assert_eq!(strip.height(), image.height());
                assert_eq!(strip.left(), image.right());
                assert!(!strip.intersect(layout.avatar_rect).is_positive());
                assert!(layout.bar_rect.contains_rect(strip));
            }
        }
    }

    #[test]
    fn odin_status_cluster_is_inset_without_moving_the_home_bands_or_hit_order() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let legacy = compute_top_bar_layout(screen, 1.5, false, false, false, true, None);
        let home = compute_top_bar_layout(
            screen, 1.5, false, false, false, true, Some(PageChrome::Home),
        );
        assert_eq!(home.bar_rect, legacy.bar_rect);
        assert_eq!(home.avatar_rect.width(), SpMetrics::AVATAR_SIZE * 1.5);
        assert_eq!(home.avatar_rect.width(), home.avatar_rect.height());
        assert!((screen.right() - home.avatar_rect.right() - 28.4).abs() < 0.01);
        assert!(home.clock_rect.right() <= home.avatar_rect.left());
        let search = home_search_area(home.bar_rect, home.search_rect, true);
        assert_eq!(search.min, screen.min);
        assert!(search.right() < home.bell_rect.left());

        for (size, base) in [(vec2(1920.0, 1080.0), 1.8), (vec2(960.0, 540.0), 2.6)] {
            let view = Rect::from_min_size(pos2(12.0, 20.0), size);
            for bits in 0u8..16 {
                let l = compute_top_bar_layout(
                    view, base, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0,
                    Some(PageChrome::Library),
                );
                let slots: Vec<_> = [
                    Some(l.search_rect), l.download_rect, Some(l.bell_rect), l.recording_rect,
                    l.bt_rect, Some(l.wifi_rect), l.battery_rect, Some(l.clock_rect),
                    Some(l.avatar_rect),
                ].into_iter().flatten().collect();
                assert!(slots.iter().all(|r| r.is_positive() && l.bar_rect.contains_rect(*r)), "{l:?}");
                assert!(slots.windows(2).all(|p| p[0].right() <= p[1].left()), "{l:?}");
            }
        }
    }

    #[test]
    fn odin_reference_chrome_does_not_opt_in_overlays_compact_or_other_platforms() {
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let library = Page::Tab(Tab::Library);
        assert_eq!(PageChrome::for_page(&library, true, false, wide, 1.0), Some(PageChrome::Library));
        assert_eq!(PageChrome::for_page(&library, true, true, wide, 1.0), None);
        assert_eq!(PageChrome::for_page(&library, false, false, wide, 1.0), None);
        assert_eq!(PageChrome::for_page(&library, true, false, compact, 1.0), Some(PageChrome::Library));
        assert_eq!(PageChrome::for_page(&Page::GameManage(1), true, false, wide, 1.0), None);
    }

    #[test]
    fn odin_top_library_draws_search_at_left_and_retains_actual_status_information() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let odin = Some(PageChrome::Library);
        let layout = compute_top_bar_layout(screen, 1.8, false, false, false, true, odin);
        let mut state = sample_top_state();
        state.search_focused = false;
        state.search_placeholder = "Search games";
        state.page_title = None;
        state.clock_text = "07:58";
        state.battery_percent = Some(100);
        state.battery_charging = true;
        state.wifi_strength = Some(0);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state, 1.8, odin),
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        for expected in ["Search games", "07:58"] {
            assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
                if t.galley.job.text == expected && !t.galley.elided)), "lost {expected}");
        }
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::LineSegment { stroke, .. }
            if stroke.color == SpPalette::DESTRUCTIVE_RED)), "disconnect indicator hidden");
    }

#[test]
    fn w52w_home_controller_footer_css_ink_edges_gaps_and_scale() {
        // A 1920x1080 1.5-scale sample maps 1 CSS px to 1.42 local units;
        // a half-size logical viewport yields exactly half every interval.
        for factor in [1.0_f32, 0.5, 2.0] {
            let (unit, pad, gap) = home_controller_footer_geometry(1920.0 * factor, 1.5 * factor, 1.35);
            let near = |actual: f32, expected: f32| (actual - expected).abs() < 0.001;
            assert!(near(unit, 1.42 * factor));
            assert!(near(pad + 1.35 * unit, 43.92 * factor)); // near 31 CSS / 44.02 px
            assert!(near(gap + 2.0 * 1.35 * unit, 22.72 * factor));
            assert!(near(25.0 * unit, 35.50 * factor));
            assert!(near(12.0 * unit, 17.04 * factor));
        }
        assert!((footer_safe_inset(1920.0, 1.5, true) - 49.92).abs() < 0.01);
    }

    #[test]
    fn odin_home_footer_centers_on_reference_and_keeps_action_indices_and_paint_band() {
        let ctx = egui::Context::default();
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), pos2(1920.0, 1080.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let family = GlyphFamily::Xbox;
        let prompts = [
            FooterPrompt { glyph: SteamGlyph::Steam, label: "Menu",
                align_left: true, flashed: false, hint_index: 3 },
            FooterPrompt { glyph: SteamGlyph::FaceConfirm, label: "Select",
                align_left: false, flashed: false, hint_index: 7 },
            FooterPrompt { glyph: SteamGlyph::QuickAccess, label: "Quick Access",
                align_left: false, flashed: false, hint_index: 9 },
        ];
        let mut hits = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), ..Default::default() },
            |ui| { hits = paint_footer_chrome_for_home(
                ui.painter(), bar, &prompts, family, 1.5, false, true, Some(PageChrome::Home),
            ); },
        );
        out.textures_delta.clear();
        assert_eq!(hits.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [3, 7, 9]);
        assert!(hits.iter().all(|(_, r)| bar.contains_rect(*r)));
        let (unit, pad, _) = home_controller_footer_geometry(bar.width(), 1.5, 1.35);
        assert!((hits[0].1.left() - bar.left() + 1.35 * unit - 43.92).abs() < 0.01);
        assert!((bar.right() - hits[2].1.right() - pad).abs() < 0.01);
        let shapes = collect_shapes(&out.shapes);
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
            if t.galley.job.text == "SELECT"
                && (t.galley.job.sections[0].format.font_id.size - 12.0 * unit).abs() < 0.01)));
        let expected_y = bar.center().y + 0.75 * unit;
        assert!((hits[1].1.center().y - expected_y).abs() < 0.001);
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(x)
            if x.fill == SpPalette::PLAY_GREEN && (x.rect.center().y - expected_y).abs() < 0.001)));
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(t)
            if t.galley.job.text == "STEAM")));
        assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Rect(r)
            if r.rect == bar && r.fill == SpPalette::BAR_TRANSLUCENT_BG)));
        assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Mesh(m)
            if m.vertices.iter().any(|v| v.pos.y < bar.top()))));
    }

    #[test]
    fn dock_skin_routing_reserves_the_correct_footer_and_keeps_status_cells_separate() {
        use crate::bigpicture::{hint_bar_height, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let page = Page::Tab(Tab::Library);
        for skin in ActiveSkin::ALL {
            bp.skin.set_skin(skin);
            for (physical_w, physical_h, dpi) in [(1280.,720.,1.),(1280.,800.,1.),(1280.,720.,1.5),(1280.,800.,1.5),(1920.,1080.,1.5),(1920.,1080.,1.),(2560.,1440.,1.),(3840.,2160.,1.)] {
                let (w,h) = (physical_w/dpi,physical_h/dpi);
                let screen = Rect::from_min_size(pos2(11.,23.), vec2(w,h));
                for zoom in [1.,1.25,1.5,1.75,2.] {
                    let s = bp.launcher_page_scale(bp.compute_scale(&ctx, screen, zoom));
                    let (_, inset) = bp.toast_metrics(&ctx, screen, zoom);
                    let chrome = PageChrome::for_page(&page,bp.is_steam_skin(),false,screen,1.);
                    let footer = if skin.is_steam_game_mode() {
                        assert_eq!(chrome,Some(PageChrome::Library));
                        for page_chrome in [chrome,None] {
                            let g = compute_top_bar_layout(screen,s,true,true,true,true,page_chrome);
                            let cells = [g.search_rect,g.download_rect.unwrap(),g.bell_rect,g.recording_rect.unwrap(),
                                g.bt_rect.unwrap(),g.wifi_rect,g.battery_rect.unwrap(),g.clock_rect,g.avatar_rect];
                            assert!(cells.iter().all(|r| r.is_positive() && g.bar_rect.contains_rect(*r)));
                            assert!(cells.windows(2).all(|r| r[0].right() <= r[1].left() + 0.001));
                        }
                        footer_height(screen,s)
                    } else {
                        assert_eq!(chrome,None);
                        hint_bar_height(screen,s)
                    };
                    assert!((inset - footer - 14.0*s).abs() < 0.001 && inset < h);
                }
            }
        }
    }

    #[test]
    fn top_bar_is_40px_zero_aurora_tabs_square_32px_avatar_and_non_overlapping() {
        // Canonical focus IDs must all be distinct.
        let ids = [
            top_search_id(),
            top_download_id(),
            top_bell_id(),
            top_avatar_id(),
        ];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "top bar focus IDs must be distinct");
            }
        }

        let cases = [
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0)), 1.0_f32),
            (Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0)), 1.5_f32),
            (Rect::from_min_size(pos2(32.0, 16.0), vec2(1920.0, 1080.0)), 1.5_f32),
        ];

        for (screen, scale) in cases {
            assert!((header_height(screen, scale) - 40.0 * scale).abs() < 1e-4);
            let layout = compute_top_bar_layout(screen, scale, true, true, true, true, None);
            assert!((layout.bar_rect.height() - 40.0 * scale).abs() < 1e-4);
            assert!(screen.contains_rect(layout.bar_rect));

            // Avatar is strictly square 32×32 * scale.
            assert!((layout.avatar_rect.width() - 32.0 * scale).abs() < 1e-4);
            assert!((layout.avatar_rect.height() - 32.0 * scale).abs() < 1e-4);

            // Strict L→R ordering and zero overlap across all 9 slots.
            let ordered: [(&str, Rect); 9] = [
                ("search", layout.search_rect),
                ("download", layout.download_rect.expect("download rect")),
                ("bell", layout.bell_rect),
                ("recording", layout.recording_rect.expect("recording rect")),
                ("bt", layout.bt_rect.expect("bt rect")),
                ("wifi", layout.wifi_rect),
                ("battery", layout.battery_rect.expect("battery rect")),
                ("clock", layout.clock_rect),
                ("avatar", layout.avatar_rect),
            ];
            for (name, r) in &ordered {
                assert!(r.is_positive(), "{name} must have positive area");
                assert!(layout.bar_rect.contains_rect(*r), "{name} must stay inside bar_rect");
            }
            for pair in ordered.windows(2) {
                let (na, ra) = pair[0];
                let (nb, rb) = pair[1];
                assert!(
                    ra.right() <= rb.left() + 1e-3,
                    "expected `{na}` (right={:.2}) strictly left of `{nb}` (left={:.2})",
                    ra.right(),
                    rb.left()
                );
                assert!(
                    overlap_area(ra, rb) <= 1e-4,
                    "`{na}` and `{nb}` must not overlap"
                );
            }
        }

        // Paint at 1280×800 @ 1.0x and inspect shapes.
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, true, true, true, true, None);
        let state = sample_top_state();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                paint_top_bar_chrome(ui.painter(), &layout, &state, 1.0, None);
            },
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);

        // Square 32×32 avatar with CornerRadius::same(2), NEVER circular.
        let has_square_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == layout.avatar_rect && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_square_avatar, "avatar must paint as 32×32 square with 2px radius");
        let has_circular_avatar = shapes.iter().any(|s| match s {
            egui::Shape::Circle(c) => {
                (c.center - layout.avatar_rect.center()).length() < 1.0 && c.radius >= 10.0
            }
            _ => false,
        });
        assert!(!has_circular_avatar, "avatar must NOT be circular");

        // Zero Aurora top nav tabs painted.
        let forbidden_tabs = [
            "Home",
            "Library",
            "Store",
            "Screenshots",
            "Downloads",
            "Friends",
            "主页",
            "库",
            "商店",
            "截图",
            "下载",
            "好友",
        ];
        for shape in &shapes {
            if let egui::Shape::Text(t) = shape {
                let txt = t.galley.job.text.trim();
                for forbidden in forbidden_tabs {
                    assert!(
                        !txt.eq_ignore_ascii_case(forbidden),
                        "Aurora nav tab `{forbidden}` must not appear in SteamOS top bar (found `{txt}`)"
                    );
                }
            }
        }
    }

    #[test]
    fn top_bar_scroll_fade_transparent_translucent_and_opaque() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let layout = compute_top_bar_layout(screen, 1.0, false, false, false, true, None);

        // 1. Hero top (bg_opacity = 0.0, opaque = false): emits NO backdrop rect.
        let mut state_hero = sample_top_state();
        state_hero.bg_opacity = 0.0;
        state_hero.opaque = false;
        let mut out_hero = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_hero, 1.0, None),
        );
        out_hero.textures_delta.clear();
        let hero_bg = collect_shapes(&out_hero.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => r.rect == layout.bar_rect,
            _ => false,
        });
        assert!(!hero_bg, "bg_opacity = 0.0 must emit no top bar backdrop rect");

        // 2. Mid-scroll (bg_opacity = 0.5, opaque = false): emits partial alpha translucent backdrop.
        let mut state_mid = sample_top_state();
        state_mid.bg_opacity = 0.5;
        state_mid.opaque = false;
        let mut out_mid = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_mid, 1.0, None),
        );
        out_mid.textures_delta.clear();
        let mid_fill = collect_shapes(&out_mid.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("mid-scroll top bar must paint partial-alpha backdrop rect");
        assert!(
            mid_fill.a() > 0 && mid_fill.a() < SpPalette::BAR_TRANSLUCENT_BG.a(),
            "mid-scroll alpha {} must sit strictly between 0 and {}",
            mid_fill.a(),
            SpPalette::BAR_TRANSLUCENT_BG.a()
        );

        // 3. Scrolled (bg_opacity = 1.0, opaque = false): emits SpPalette::BAR_TRANSLUCENT_BG.
        let mut state_scrolled = sample_top_state();
        state_scrolled.bg_opacity = 1.0;
        state_scrolled.opaque = false;
        let mut out_scrolled = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_scrolled, 1.0, None),
        );
        out_scrolled.textures_delta.clear();
        let scrolled_fill = collect_shapes(&out_scrolled.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("scrolled top bar must paint backdrop rect");
        assert_eq!(scrolled_fill, SpPalette::BAR_TRANSLUCENT_BG);

        // 3. Opaque (Settings / QAM / Menu / Modal / High-Contrast): emits #000000 even when bg_opacity = 0.0.
        let mut state_opaque = sample_top_state();
        state_opaque.bg_opacity = 0.0;
        state_opaque.opaque = true;
        let mut out_opaque = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_opaque, 1.0, None),
        );
        out_opaque.textures_delta.clear();
        let opaque_fill = collect_shapes(&out_opaque.shapes)
            .into_iter()
            .find_map(|s| match s {
                egui::Shape::Rect(r) if r.rect == layout.bar_rect => Some(r.fill),
                _ => None,
            })
            .expect("opaque top bar must paint #000000 backdrop rect");
        assert_eq!(opaque_fill, Color32::BLACK);

        // 4. Focused search emits #ffffff expanded search bar with 2px micro-radius.
        let mut state_search = sample_top_state();
        state_search.search_focused = true;
        state_search.bg_opacity = f32::NAN; // Also verifies NaN safety.
        let mut out_search = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| paint_top_bar_chrome(ui.painter(), &layout, &state_search, f32::NAN, None),
        );
        out_search.textures_delta.clear();
        let has_white_search = collect_shapes(&out_search.shapes).iter().any(|s| match s {
            egui::Shape::Rect(r) => {
                r.rect == layout.search_rect
                    && r.fill == SpPalette::FOCUS_BG
                    && r.corner_radius == CornerRadius::same(2)
            }
            _ => false,
        });
        assert!(has_white_search, "focused search must paint #ffffff expanded bar");
    }

    #[test]
    fn w13_home_search_paints_to_left_and_top_without_moving_the_status_widgets() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        for (width, scale) in [(1920.0, 1.5), (640.0, 1.0)] {
            let screen = Rect::from_min_size(pos2(17.0, 9.0), vec2(width, 720.0));
            for has_download in [false, true] {
                let base = compute_top_bar_layout(screen, scale, has_download, true, true, true, None);
                let area = home_search_area(base.bar_rect, base.search_rect, true);
                assert!(base.bar_rect.contains_rect(area));
                assert_eq!(area.min, base.bar_rect.min);
                assert_eq!(area.bottom(), base.bar_rect.bottom());
                assert_eq!(area.right(), base.search_rect.right());
                assert_eq!(home_search_area(base.bar_rect, base.search_rect, false), base.search_rect);
                for status in [base.download_rect, Some(base.bell_rect), Some(base.avatar_rect)].into_iter().flatten() {
                    assert!(!status.intersect(area).is_positive());
                }
                for (target, flush) in [(area, true), (base.search_rect, false)] {
                    let mut out = ctx.run_ui(
                        egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                        |ui| paint_search_bar(ui.painter(), target, true, "Search games", None, scale, flush, false),
                    );
                    out.textures_delta.clear();
                    let shadow = out.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Rect(r) if r.rect == target && r.fill == SpPalette::FOCUS_BG =>
                            Some((r.corner_radius, s.clip_rect)),
                        _ => None,
                    }).expect("focused highlight");
                    assert_eq!(shadow.0 == CornerRadius::ZERO, flush);
                    if flush {
                        assert_eq!(shadow.1, target);
                    }
                }
            }
        }
    }

    #[test]
    fn w13_only_uncovered_home_enables_wider_footer_pad_and_accent_wash() {
        let visible = |r: (bool, bool, bool, bool, bool)| home_chrome_visible(r.0, r.1, r.2, r.3, r.4);
        assert!(visible((true, false, false, false, false)));
        assert!(!visible((false, false, false, false, false)));
        assert!(!visible((true, true, false, false, false)));
        assert!(!visible((true, false, true, false, false)));
        assert!(!visible((true, false, false, true, false)));
        assert!(!visible((true, false, false, false, true)));
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        assert!((footer_safe_inset(screen.width(), 1.5, true) - 49.92).abs() < 0.01);
        assert!((footer_safe_inset(screen.width(), 1.5, false) - 32.88).abs() < 0.01);
        for (home, opaque) in [(true, false), (false, false), (true, true)] {
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| { paint_footer_chrome_for_home(ui.painter(), bar, &[], GlyphFamily::SteamDeck, 1.5, opaque, home, None); },
            );
            out.textures_delta.clear();
            let wash = out.shapes.iter().find_map(|c| match &c.shape {
                egui::Shape::Mesh(m) if m.vertices.len() == 6
                    && m.vertices[1].pos == bar.center_top()
                    && m.vertices[4].pos == bar.center_bottom()
                    && m.vertices[1].color.a() == 136 && m.vertices[4].color.a() == 162 => Some(m),
                _ => None,
            });
            assert_eq!(wash.is_some(), home && !opaque);
            if let Some(m) = wash {
                assert!(m.vertices.iter().all(|v| bar.contains(v.pos)));
                assert!(m.vertices[0].color == Color32::TRANSPARENT && m.vertices[5].color == Color32::TRANSPARENT);
            }
        }
    }

    #[test]
    fn steam_home_footer_paints_separate_carousel_and_lower_tab_prompts() {
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let s = 1.5;
        let bar = Rect::from_min_max(pos2(0.0, 1020.0), screen.max);
        let mut bp = BigPicture::default();
        bp.skin.set_skin(super::super::super::steam_skin_switch::ActiveSkin::SteamGameMode);
        assert!(use_home_chrome(&bp, false));
        let home = Page::Tab(Tab::Home);
        for (region, want_presses, click) in [
            (HomeFooter::Carousel { options: true }, vec![Press::Guide, Press::Start, Press::A, Press::QuickAccess], Press::Start),
            (HomeFooter::LowerTabs, vec![Press::Guide, Press::Lb, Press::Rb, Press::A, Press::B], Press::B),
        ] {
            let hints = steam_page_footer_prompts(
                &home, false, false, false, (None, Some(t!("Manage").into())), t!("Back"), Some(region),
            );
            assert_eq!(hints.iter().map(|(press, _)| *press).collect::<Vec<_>>(), want_presses);
            let mut frame = |events| {
                let mut out = ctx.run_ui(
                    egui::RawInput { focused: true, screen_rect: Some(screen), events, ..Default::default() },
                    |ui| draw_footer_items(&mut bp, ui, s, screen, true, 1.0, &hints),
                );
                out.textures_delta.clear();
                out
            };
            let out = frame(vec![]);
            let shapes = collect_shapes(&out.shapes);
            for forbidden in [t!("Manage"), t!("Back")] {
                // Back to top is a separate, working action and not a generic Back hint.
                let label = forbidden.to_uppercase();
                assert!(!shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label)));
            }
            for (_, hint) in hints.iter().filter(|(_, label)| !label.is_empty()) {
                let label = hint.to_uppercase();
                assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                    if text.galley.job.text == label
                        && bar.contains(text.visual_bounding_rect().center()))), "{hint}");
            }
            let (index, (_, label)) = hints.iter().enumerate().find(|(_, (press, _))| *press == click).unwrap();
            let id = Id::unique(("bp-steam-footer", index, label));
            let pos = ctx.read_response(id).expect("painted footer prompt hit target").rect.center();
            assert!(bar.contains(pos));
            let pointer = |pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                },
            ];
            let _ = frame(pointer(true));
            let _ = frame(pointer(false));
            assert_eq!(bp.pointer_hint.take(), Some(click));
        }
        assert_eq!(SteamGlyph::from_press(Press::Start, GlyphFamily::SteamDeck), SteamGlyph::Menu);
    }

    #[test]
    fn steam_keyboard_footer_menu_shows_the_real_home_shortcut() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let hints = steam_page_footer_prompts(
            &Page::Tab(Tab::Home), false, false, false, (None, None), "Back",
            Some(HomeFooter::Carousel { options: true }),
        );
        let keyboard = egui::Event::Key {
            key: egui::Key::Home,
            physical_key: Some(egui::Key::Home),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                events: vec![keyboard],
                ..Default::default()
            },
            |ui| {
                let presses = crate::bigpicture::input::keyboard(ui.ctx(), false);
                assert_eq!(presses, vec![Press::Guide], "Home must reach the menu action");
                draw_footer_items(&mut bp, ui, 1.0, screen, false, 0.0, &hints);
            },
        );
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        let text: Vec<&str> = shapes.iter().filter_map(|shape| match shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        }).collect();
        assert!(text.contains(&"Home"), "menu shortcut is not Home: {text:?}");
        assert!(!text.contains(&"Guide"), "controller-only wording leaked: {text:?}");
    }

    #[test]
    fn footer_bar_is_40px_25px_glyphs_and_zero_keyboard_strings_in_gamepad_mode() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let bar_h = footer_height(screen, 1.0);
        assert!((bar_h - 40.0).abs() < 1e-4, "footer bar height must be 40.0px");
        assert!((SpMetrics::FOOTER_GLYPH_HEIGHT - 25.0).abs() < 1e-4);

        let bar_rect = Rect::from_min_max(pos2(0.0, screen.bottom() - bar_h), screen.max);
        let gamepad_families = [
            GlyphFamily::SteamDeck,
            GlyphFamily::Xbox,
            GlyphFamily::PlayStation,
            GlyphFamily::Nintendo,
        ];
        let forbidden_keys = ["M", "Q", "E", "Q / E", "Enter", "Esc", "F2", "Tab", "Backspace"];

        for family in gamepad_families {
            let prompts = [
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Guide, family),
                    label: "Menu",
                    align_left: true,
                    flashed: false,
                    hint_index: 0,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::Start, family),
                    label: "Options",
                    align_left: false,
                    flashed: false,
                    hint_index: 1,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::A, family),
                    label: "Select",
                    align_left: false,
                    flashed: true,
                    hint_index: 2,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::B, family),
                    label: "Back",
                    align_left: false,
                    flashed: false,
                    hint_index: 3,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::QuickAccess, family),
                    label: "Quick Access",
                    align_left: false,
                    flashed: false,
                    hint_index: 4,
                },
            ];

            // Translucent mode (`opaque = false`).
            let mut rects = Vec::new();
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    rects = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, false);
                },
            );
            out.textures_delta.clear();
            assert_eq!(rects.len(), prompts.len());

            // Left vs right alignment + 25px glyph vertical span.
            let menu_rect = rects.iter().find(|(i, _)| *i == 0).unwrap().1;
            let select_rect = rects.iter().find(|(i, _)| *i == 2).unwrap().1;
            assert!(menu_rect.center().x < bar_rect.center().x, "Menu prompt must align left");
            assert!(select_rect.center().x > bar_rect.center().x, "Select prompt must align right");
            for (_, r) in &rects {
                assert!(
                    r.height() >= SpMetrics::FOOTER_GLYPH_HEIGHT - 1e-3
                        && r.height() <= bar_rect.height() + 1e-3,
                    "footer prompt visual rect height {:.2} must house 25px glyph inside 40px bar",
                    r.height()
                );
            }

            let shapes = collect_shapes(&out.shapes);
            let bg_fill = shapes
                .iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("translucent footer backdrop rect");
            assert_eq!(bg_fill, SpPalette::BAR_TRANSLUCENT_BG);

            let has_top_hairline_mesh = shapes.iter().any(|s| match s {
                egui::Shape::Mesh(m) => {
                    !m.vertices.is_empty()
                        && m.vertices.iter().all(|v| {
                            v.pos.y >= bar_rect.top() - 0.5 && v.pos.y <= bar_rect.top() + 2.5
                        })
                }
                _ => false,
            });
            assert!(
                has_top_hairline_mesh,
                "footer must emit 1px center-peaked top gradient hairline mesh"
            );

            // Strictly 0 raw keyboard strings in emitted Shape::Text under gamepad mode.
            for shape in &shapes {
                if let egui::Shape::Text(t) = shape {
                    let txt = t.galley.job.text.trim();
                    for key in forbidden_keys {
                        assert!(
                            !txt.eq_ignore_ascii_case(key),
                            "keyboard key `{key}` must never appear in gamepad footer for {family:?} (found `{txt}`)"
                        );
                    }
                }
            }

            // Opaque mode (`opaque = true` -> `#000000`).
            let mut out_opaque = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let _ = paint_footer_chrome(ui.painter(), bar_rect, &prompts, family, 1.0, true);
                },
            );
            out_opaque.textures_delta.clear();
            let opaque_fill = collect_shapes(&out_opaque.shapes)
                .into_iter()
                .find_map(|s| match s {
                    egui::Shape::Rect(r) if r.rect == bar_rect => Some(r.fill),
                    _ => None,
                })
                .expect("opaque footer backdrop rect");
            assert_eq!(opaque_fill, Color32::BLACK);
        }
    }

    #[test]
    fn m3_chrome_opacity_and_library_detail_properties_footer_prompts_exact() {
        // Opaque on Settings, GameManage (Properties modal), overlays, and high-contrast.
        assert!(is_chrome_opaque(&Page::GameManage(570), false, false, false));
        assert!(is_chrome_opaque(&Page::Tab(Tab::Library), true, false, false));
        assert!(is_chrome_opaque(&Page::Game(570), false, true, false));
        assert!(!is_chrome_opaque(&Page::Tab(Tab::Library), false, false, false));
        assert!(!is_chrome_opaque(&Page::Game(570), false, false, false));

        // Library footer: Menu, Sort, Filters, Search, Select, Back, Quick Access.
        let lib = steam_page_footer_prompts(
            &Page::Tab(Tab::Library),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let lib_presses: Vec<Press> = lib.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            lib_presses,
            vec![
                Press::Guide,
                Press::Start,
                Press::X,
                Press::Y,
                Press::A,
                Press::B,
                Press::QuickAccess,
            ]
        );
        assert_eq!(lib[1].1, t!("Sort"));
        assert_eq!(lib[2].1, t!("Filters"));
        assert_eq!(lib[3].1, t!("Search"));

        // Game Detail footer: Menu, Options, Select, Back, Quick Access.
        let detail = steam_page_footer_prompts(
            &Page::Game(570),
            false,
            false,
            false,
            (Some("Favorite".into()), Some("Manage".into())),
            "Back",
            None,
        );
        let detail_presses: Vec<Press> = detail.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            detail_presses,
            vec![Press::Guide, Press::Start, Press::A, Press::B, Press::QuickAccess]
        );
        assert_eq!(detail[1].1, t!("Options"));

        // Game Properties modal footer: strictly Select & Back (no Menu / Quick Access).
        let props = steam_page_footer_prompts(
            &Page::GameManage(570),
            false,
            false,
            false,
            (None, None),
            "Back",
            None,
        );
        let props_presses: Vec<Press> = props.iter().map(|(p, _)| *p).collect();
        assert_eq!(props_presses, vec![Press::A, Press::B]);
    }
    #[test]
    fn w17_properties_background_only_replaces_opaque_bar_in_its_normal_state() {
        let game = Page::GameManage(440);
        assert!(properties_header_owns_fill(&game, false, false, false, false, 0.0));
        for (drawer, modal, contrast, focus, fade) in [
            (true, false, false, false, 0.0), (false, true, false, false, 0.0),
            (false, false, true, false, 0.0), (false, false, false, true, 0.0),
            (false, false, false, false, 1.0), (false, false, false, false, f32::NAN),
        ] {
            assert!(!properties_header_owns_fill(&game, drawer, modal, contrast, focus, fade));
        }
        assert!(!properties_header_owns_fill(&Page::Settings, false, false, false, false, 0.0));
        assert!(!properties_header_owns_fill(&Page::Game(440), false, false, false, false, 0.0));
    }

    #[test]
    fn tb0c_left_menu_top_bar_never_degrades_and_restores_full_brightness_ink() {
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.menu = Some(Menu::new(0.0));
        let mut eligible = false;
        let mut disabled_restored_opacity = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            eligible = launcher_main_menu_chrome(&bp, ui, true, false);
            assert!(!launcher_main_menu_chrome(&bp, ui, false, false), "AuroraDefault must not claim Steam chrome");
            assert!(!launcher_main_menu_chrome(&bp, ui, true, true), "high-contrast keeps protected chrome");
            let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            bar_ui.disable();
            restore_covered_status_ink(&mut bar_ui);
            disabled_restored_opacity = bar_ui.opacity();
        });
        out.textures_delta.clear();
        assert!(eligible, "open Left Menu on Home must use unified SteamOS top-bar chrome");
        assert!((disabled_restored_opacity - 1.0).abs() < 0.001, "covered status ink must restore to full luma=255");
    }

    #[test]
    fn tb0c_left_menu_footer_uses_59px_translucent_bar_and_dynamic_controller_glyphs() {
        use crate::bigpicture::{menu::Menu, steam_skin_switch::ActiveSkin};
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.menu = Some(Menu::new(0.0));
        let hints = vec![
            (Press::Guide, t!("Menu").into()),
            (Press::A, t!("Select").into()),
            (Press::B, t!("Close").into()),
        ];
        // Simulate 1.7665 inflated Odin scale -> footer must still lock to ~59px (41.5 * 1.42)
        // with translucent rgba(0,0,0,0.50) fill and NEVER hardcode a "STEAM" text pill on Xbox.
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            draw_footer_items(&mut bp, ui, 1.7665, screen, true, 1.0, &hints);
        });
        out.textures_delta.clear();
        let shapes = collect_shapes(&out.shapes);
        let bg = shapes.iter().find_map(|s| match s {
            egui::Shape::Rect(r) if (r.rect.width() - 1920.0).abs() < 0.5 && r.rect.bottom() == 1080.0 => Some((r.rect, r.fill)),
            _ => None,
        }).expect("left menu footer background");
        assert!((bg.0.height() - 41.5 * 1.42).abs() < 0.1, "expected ~58.93px footer, got {}", bg.0.height());
        assert_eq!(bg.1, SpPalette::BAR_TRANSLUCENT_BG, "launcher drawer footer must composite rgba(0,0,0,0.50)");
        let has_steam = shapes.iter().any(|s| matches!(s, egui::Shape::Text(t) if t.galley.job.text == "STEAM"));
        assert_eq!(
            has_steam,
            bp.active_glyph_family(true) == GlyphFamily::SteamDeck,
            "STEAM text pill must only appear for SteamDeck family, never hardcoded"
        );
    }

    #[test]
    fn w91_b1_aurora_default_skin_unaffected_by_steam_chrome_updates() {
        use crate::bigpicture::steam_skin_switch::ActiveSkin;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::AuroraDefault);
        assert!(!bp.is_steam_skin());
        for page in [Page::Tab(Tab::Home), Page::Tab(Tab::Library), Page::Settings, Page::Game(553420)] {
            assert_eq!(PageChrome::for_page(&page, bp.is_steam_skin(), false, screen, 1.0), None);
        }
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(!launcher_qam_chrome(&bp, ui, false, false));
            assert!(!launcher_file_picker_chrome(&bp, ui, false, false));
            assert!(!launcher_main_menu_chrome(&bp, ui, false, false));
            assert!(standard_launcher_chrome_scale(&mut bp, ui, screen, 1.5, false, false).is_none());
            assert!(home_footer_art_band(&mut bp, ui, 1.5).is_none());
        });
        out.textures_delta.clear();
    }

    #[test]
    fn w92_b5_decky_subpage_and_file_picker_keep_modern_steamos_chrome_no_wattage() {
        use crate::bigpicture::{
            quick_access::{QuickAccess, Section},
            steam_skin_switch::ActiveSkin,
        };
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);

        // Simulate QAM states where `QuickAccess::ordinary_launcher_chrome()` returns false
        // (Decky plugin subpages, Decky native file picker, return-frame protection, closing).
        let mut qa = QuickAccess::new(1.0, Section::System);
        #[cfg(target_os = "linux")]
        {
            qa.section = Section::Decky;
        }
        qa.close(2.0);
        assert!(
            !qa.ordinary_launcher_chrome(),
            "test fixture must exercise the ordinary_launcher_chrome() == false regression path"
        );
        bp.quick_access = Some(qa);

        let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
        let mut restored_opacity = 0.0;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            assert!(
                launcher_qam_chrome(&bp, ui, true, false),
                "QAM Decky subpage / native file picker must retain modern SteamOS chrome"
            );
            assert!(
                !launcher_qam_chrome(&bp, ui, false, false),
                "AuroraDefault must never claim SteamOS QAM chrome"
            );
            assert!(
                !launcher_qam_chrome(&bp, ui, true, true),
                "high-contrast must stay on the protected chrome path"
            );

            // Simulate `bar_ui.disable()` from `mod.rs::frame` when overlay covers background.
            let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            bar_ui.disable();
            restore_covered_status_ink(&mut bar_ui);
            restored_opacity = bar_ui.opacity();
            assert!(!bar_ui.is_enabled(), "restoring ink must not re-enable covered input");

            let appearance = drawer_chrome_appearance(true, false, None);
            let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
            let state = TopBarState {
                bg_opacity: 1.0,
                opaque: true,
                page_title: None,
                search_focused: false,
                home_edge_search: false,
                search_placeholder: "",
                download_summary: None,
                download_focused: false,
                unread_notifications: 1,
                bell_focused: false,
                is_recording: false,
                bluetooth_active: false,
                wifi_strength: Some(4),
                battery_percent: Some(92),
                battery_charging: true,
                clock_text: "2:35 AM",
                avatar_initials: "A",
                presence: UserPresence::Online,
                avatar_focused: false,
                skip_avatar_fill: false,
            };
            paint_top_bar_with_home_marks(bar_ui.painter(), &layout, &state, appearance, None);
        });
        out.textures_delta.clear();
        assert!((restored_opacity - 1.0).abs() < 0.001, "covered status ink must restore to full brightness");

        let shapes = collect_shapes(&out.shapes);
        let appearance = drawer_chrome_appearance(true, false, None);
        let layout = compute_top_bar_layout(screen, scale, false, false, false, true, appearance);
        // 1. Quarter-circle fan Wi-Fi (10-vertex wedge mesh + 3 concentric 9-point arcs), NOT 4 vertical bars.
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(m)
            if m.vertices.len() == 10 && m.vertices.iter().all(|v| layout.wifi_rect.contains(v.pos)))));
        assert_eq!(shapes.iter().filter(|s| matches!(s, egui::Shape::Path(path)
            if !path.closed && path.points.len() == 9
                && path.points.iter().all(|pt| layout.wifi_rect.contains(*pt)))).count(), 3);
        // 2. Solid SteamOS bell silhouette (zero hollow Phosphor BELL text fallback).
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Path(path)
            if path.closed && path.fill == SpPalette::HIGH_EMPHASIS
                && path.points.iter().all(|pt| layout.bell_rect.contains(*pt)))));
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text == icons::BELL)));
        // 3. Green charging battery fill + 6-vertex white lightning bolt, ZERO wattage or % text.
        let bat = layout.battery_rect.unwrap();
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Rect(r)
            if r.fill == SpPalette::PLAY_GREEN && bat.contains_rect(r.rect))));
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Mesh(m)
            if m.vertices.len() == 6 && m.vertices.iter().all(|v| bat.contains(v.pos)))));
        assert!(!shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text.contains('W') || t.galley.job.text.contains('%'))));
        // 4. Full-brightness white clock un-elided.
        assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
            if t.galley.job.text == "2:35 AM" && !t.galley.elided)));
    }

    #[test]
    fn w92_b5_shortcut_file_picker_chrome_preserves_dynamic_controller_menu_prompt() {
        // Pure file-picker eligibility gate: active on SteamGameMode root launcher,
        // rejected on AuroraDefault, high-contrast, in-game, non-root, or modal conflict.
        assert!(launcher_file_picker_chrome_eligible(true, false, false, true, true, false));
        assert!(!launcher_file_picker_chrome_eligible(false, false, false, true, true, false));
        assert!(!launcher_file_picker_chrome_eligible(true, true, false, true, true, false));
        assert!(!launcher_file_picker_chrome_eligible(true, false, true, true, true, false));
        assert!(!launcher_file_picker_chrome_eligible(true, false, false, false, true, false));
        assert!(!launcher_file_picker_chrome_eligible(true, false, false, true, false, false));
        assert!(!launcher_file_picker_chrome_eligible(true, false, false, true, true, true));

        // Verify unified footer renders dynamic bottom-left Menu prompt across all controller
        // families (NEVER hardcoding a STEAM pill on Xbox / PlayStation / Nintendo / Keyboard).
        let ctx = egui::Context::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let scale = steam_launcher_css_scale(screen, 1.7665, 1.0);
        let bar_h = standard_launcher_footer_height(screen, scale);
        let bar = Rect::from_min_max(pos2(0.0, screen.bottom() - bar_h), screen.max);
        let appearance = drawer_chrome_appearance(true, false, None);

        for (family, expected_menu_text) in [
            (GlyphFamily::SteamDeck, Some("STEAM")),
            (GlyphFamily::Xbox, None),
            (GlyphFamily::PlayStation, Some("PS")),
            (GlyphFamily::Nintendo, Some("HOME")),
            (GlyphFamily::Keyboard, Some("Home")),
        ] {
            let menu_glyph = SteamGlyph::from_press(Press::Guide, family);
            let prompts = [
                FooterPrompt {
                    glyph: menu_glyph,
                    label: "Menu",
                    align_left: true,
                    flashed: false,
                    hint_index: 0,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::A, family),
                    label: "Select",
                    align_left: false,
                    flashed: false,
                    hint_index: 1,
                },
                FooterPrompt {
                    glyph: SteamGlyph::from_press(Press::B, family),
                    label: "Close",
                    align_left: false,
                    flashed: false,
                    hint_index: 2,
                },
            ];
            let mut hits = Vec::new();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                hits = paint_footer_chrome_with_material(
                    ui.painter(), bar, &prompts, family, scale, false, false, appearance, None,
                );
            });
            out.textures_delta.clear();
            let shapes = collect_shapes(&out.shapes);
            assert_eq!(hits.len(), 3);
            let left_slot = hits[0].1;
            assert!(left_slot.center().x < bar.center().x, "Menu prompt must align bottom-left");
            let has_steam = shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                if left_slot.contains(t.visual_bounding_rect().center()) && t.galley.job.text == "STEAM"));
            assert_eq!(
                has_steam,
                expected_menu_text == Some("STEAM"),
                "STEAM pill must never be hardcoded for {family:?}"
            );
            if let Some(expected) = expected_menu_text {
                assert!(shapes.iter().any(|s| matches!(s, egui::Shape::Text(t)
                    if left_slot.contains(t.visual_bounding_rect().center()) && t.galley.job.text == expected)),
                    "expected `{expected}` menu glyph for {family:?}"
                );
            }
            if family == GlyphFamily::Xbox {
                assert_eq!(
                    shapes.iter().filter(|s| matches!(s, egui::Shape::Path(path)
                        if !path.closed && path.points.len() == 5
                            && path.points.iter().all(|pt| left_slot.contains(*pt)))).count(),
                    2,
                    "Xbox must paint XboxGuide X arcs instead of STEAM pill"
                );
            }
        }
    }

}
