//! Fixed, non-interactive state for the real Steam shell chrome painters.

use crate::{
    CaptureCanvas,
    capture_footer::{self, Legend},
    fixture::{BoundDetail, CAPTURED_HOME_COUNT, FixtureFonts, FixturePresentation},
    steam_skin::{SpMetrics, SpPalette, SpTypography},
};
use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Mesh, Painter,
    Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
pub(crate) use glyphs::{GlyphStyle, SteamGlyph, paint_glyph, paint_home_deck_badge};
use i18n::{Lang, tr_for_language};
pub(crate) use paint::GlyphFamily;
// The shared main-menu painter aliases the identical production glass parameters.
use crate::modal_backdrop_paint;

#[path = "../../../apps/desktop/src/bigpicture/steam_ui/controller_calibration_paint.rs"]
mod controller_calibration_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/detail_body_paint.rs"]
pub(crate) mod detail_body_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/home_hero_paint.rs"]
mod home_hero_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/library_backplate_paint.rs"]
pub(crate) mod library_backplate_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/library_material_paint.rs"]
mod library_material_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/main_menu_row_paint.rs"]
mod main_menu_row_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/game_menu_row_paint.rs"]
mod game_menu_row_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/osk_extra_paint.rs"]
mod osk_extra_paint;
// Use the same sibling module name as desktop osk.rs for shared tests.
#[cfg(test)]
use osk_extra_paint as extra_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/gap5_geometry.rs"]
mod gap5_geometry;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/gap15_rules.rs"]
mod gap15_rules;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/tab_band_paint.rs"]
mod tab_band_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/controller_overview_paint.rs"]
mod controller_overview_paint;
#[path = "real_body.rs"]
mod real_body;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/settings_paint.rs"]
mod settings_paint;
#[path = "settings_capture.rs"]
pub(crate) mod settings_capture;
#[path = "display_color_capture.rs"]
pub(crate) mod display_color_capture;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/osk_wash_paint.rs"]
mod osk_wash_paint;
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/gear_manage_paint.rs"]
mod gear_manage_paint;
#[allow(dead_code)]
#[path = "../../../apps/desktop/src/bigpicture/steam_ui/qam/panel_paint.rs"]
mod qam_panel_paint;

/// Explicitly synthetic, paint-only diagnostic. No fake inventory, device
/// detection, calibration or actions, and not eligible for page comparison.
fn paint_controller_layout_shell_diagnostic(p: &Painter, screen: Rect, scale: f32, language: Lang) {
    use controller_overview_paint as shared;
    let top = screen.top();
    let layout = shared::overview_layout(screen, top, scale);
    shared::paint_overview_shell(
        p, screen, top, &layout, 0.0, scale,
        tr_for_language(language, "Current Button Layout"),
    );
    shared::paint_passive_layout_plate(p, layout.current, scale);
    shared::paint_current_layout_labels(
        p, layout.current, scale, tr_for_language(language, "Current Layout"),
        tr_for_language(language, "Unavailable"), None,
        SpPalette::GREYNEUTRAL_11, SpPalette::GREYNEUTRAL_12,
    );
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scene {
    GameMenuRowDiagnostic,
    HomeChrome,
    HomeHeader,
    HomeFooter,
    HomeFooterWash,
    HomeSearch,
    HomeStatus,
    HomeLowerTabs,
    HomeRecents,
    HomeRecentsTail,
    HomeRecentsCjk,
    HomeRecentsTextured,
    LibraryChrome,
    DetailChrome,
    SettingsChrome,
    SettingsDisplayColorEntry,
    SettingsInternetPeer,
    HomeMainMenu,
    // Synthetic D01 material diagnostic; excluded from standard screenshot batches.
    PowerBackdropDiagnostic,
    /// Cached settings readback layout, synthetic values only, not a parity scene.
    ControllerCalibrationDiagnostic,
    /// Material-only synthetic probes. Never in the golden comparison batch.
    OskWashDiagnosticTop,
    OskWashDiagnosticBottom,
    QamVeilDiagnostic,
    QamPanelDiagnostic,
    ControllerLayoutShellDiagnostic,
    OskExtraLabelsDiagnostic,
    /// Synthetic side-aperture/parent/scope probe; never a parity screenshot.
    GearManageDiagnostic,
}

impl Scene {
    pub const ALL: [Self; 15] = [
        Self::HomeChrome,
        Self::HomeHeader,
        Self::HomeFooter,
        Self::HomeFooterWash,
        Self::HomeSearch,
        Self::HomeStatus,
        Self::HomeLowerTabs,
        Self::HomeRecents,
        Self::HomeRecentsTail,
        Self::HomeRecentsCjk,
        Self::HomeRecentsTextured,
        Self::LibraryChrome,
        Self::DetailChrome,
        Self::SettingsChrome,
        Self::HomeMainMenu,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        if name == Self::ControllerCalibrationDiagnostic.name() {
            Some(Self::ControllerCalibrationDiagnostic)
        } else if name == Self::PowerBackdropDiagnostic.name() {
            Some(Self::PowerBackdropDiagnostic)
        } else if name == Self::QamVeilDiagnostic.name() {
            Some(Self::QamVeilDiagnostic)
        } else if name == Self::QamPanelDiagnostic.name() {
            Some(Self::QamPanelDiagnostic)
        } else if name == Self::OskWashDiagnosticTop.name() {
            Some(Self::OskWashDiagnosticTop)
        } else if name == Self::OskWashDiagnosticBottom.name() {
            Some(Self::OskWashDiagnosticBottom)
        } else if name == Self::ControllerLayoutShellDiagnostic.name() {
            Some(Self::ControllerLayoutShellDiagnostic)
        } else if name == Self::GearManageDiagnostic.name() {
            Some(Self::GearManageDiagnostic)
        } else if name == Self::SettingsInternetPeer.name() {
            Some(Self::SettingsInternetPeer)
        } else if name == Self::SettingsDisplayColorEntry.name() {
            Some(Self::SettingsDisplayColorEntry)
        } else if name == Self::OskExtraLabelsDiagnostic.name() {
            Some(Self::OskExtraLabelsDiagnostic)
        } else {
            Self::ALL.into_iter().find(|scene| scene.name() == name)
                .or_else(|| (name == Self::GameMenuRowDiagnostic.name()).then_some(Self::GameMenuRowDiagnostic))
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::GameMenuRowDiagnostic => "game-menu-row-diagnostic",
            Self::HomeChrome => "home-chrome",
            Self::HomeHeader => "home-header",
            Self::HomeFooter => "home-footer",
            Self::HomeFooterWash => "home-footer-wash",
            Self::HomeSearch => "home-search",
            Self::HomeStatus => "home-status",
            Self::HomeLowerTabs => "home-lower-tabs",
            Self::HomeRecents => "home-recents",
            Self::HomeRecentsTail => "home-recents-tail",
            Self::HomeRecentsCjk => "home-recents-cjk",
            Self::HomeRecentsTextured => "home-recents-textured",
            Self::LibraryChrome => "library-chrome",
            Self::DetailChrome => "detail-chrome",
            Self::SettingsChrome => "settings-chrome",
            Self::SettingsDisplayColorEntry => "settings-display-color-entry",
            Self::SettingsInternetPeer => "settings-internet-peer",
            Self::HomeMainMenu => "home-main-menu",
            Self::ControllerCalibrationDiagnostic => "controller-calibration-diagnostic",
            Self::PowerBackdropDiagnostic => "power-backdrop-diagnostic",
            Self::OskWashDiagnosticTop => "osk-wash-diagnostic-top",
            Self::OskWashDiagnosticBottom => "osk-wash-diagnostic-bottom",
            Self::QamVeilDiagnostic => "qam-veil-diagnostic",
            Self::QamPanelDiagnostic => "qam-panel-diagnostic",
            Self::ControllerLayoutShellDiagnostic => "controller-layout-shell-diagnostic",
            Self::OskExtraLabelsDiagnostic => "osk-extra-labels-diagnostic",
            Self::GearManageDiagnostic => "gear-manage-diagnostic",
        }
    }

    pub(crate) fn paint(
        self,
        p: &Painter,
        screen: Rect,
        canvas: CaptureCanvas,
        language: Lang,
        textures: &[crate::FixtureTexture],
        presentation: FixturePresentation,
        settings: Option<&settings_capture::SettingsCapture>,
    ) {
        if self == Self::QamVeilDiagnostic {
            for (game, left, right) in [(false, screen.left(), screen.center().x), (true, screen.center().x, screen.right())] {
                primitives::paint_qam_veil(p, Rect::from_min_max(pos2(left, screen.top()), pos2(right, screen.bottom())), 1.0, game);
            }
            return;
        }
        if self == Self::QamPanelDiagnostic {
            let state = qam_panel_paint::QamOverlayState {
                active_tab: qam_panel_paint::QamTabIcon::QuickSettings,
                rail_tabs: &qam_panel_paint::DEFAULT_RAIL_TABS_7,
                rail_focused: true,
                decky_update_dot: false,
                unread_notifications: 0,
                unread_friends: 0,
                extent: 1.0,
                is_ingame: false,
                header_h: header_height(screen, canvas.chrome_scale),
                footer_h: canvas.footer_css.unwrap_or_else(|| footer_height(screen, canvas.chrome_scale)),
                scroll_offset_css: 0.0,
                paint_backdrop_veil: true,
                content: qam_panel_paint::QamTabContent::QuickSettings(qam_panel_paint::QuickSettingsView {
                    title: tr_for_language(language, "Quick Settings"),
                    brightness_heading: tr_for_language(language, "Brightness"),
                    brightness: 0.5,
                    brightness_focused: false,
                    audio_heading: tr_for_language(language, "Audio"),
                    volume: 0.5,
                    volume_muted: false,
                    volume_focused: false,
                    microphone: None,
                    microphone_focused: false,
                    other_heading: tr_for_language(language, "Other"),
                    airplane_label: tr_for_language(language, "Airplane Mode"),
                    airplane_on: false,
                    airplane_focused: false,
                    wifi_label: "Wi-Fi",
                    wifi_on: true,
                    wifi_focused: false,
                    bluetooth_label: tr_for_language(language, "Bluetooth"),
                    bluetooth_on: false,
                    bluetooth_focused: false,
                    night_mode_label: tr_for_language(language, "Night Mode"),
                    night_mode_on: false,
                    night_mode_focused: false,
                    display_scaling_heading: tr_for_language(language, "Display Scaling"),
                    auto_scale_label: tr_for_language(language, "Automatically Scale User Interface"),
                    auto_scale_on: true,
                    auto_scale_focused: false,
                    hardware_heading: None,
                    extra_rows: &[],
                }),
            };
            qam_panel_paint::paint_qam_overlay(p, screen, canvas.chrome_scale, &state);
            return;
        }
        if self == Self::ControllerCalibrationDiagnostic {
            let layout = controller_calibration_paint::CalibrationReadbackLayout::new(
                screen, screen.top(), canvas.chrome_scale,
            );
            let tr = |text| tr_for_language(language, text);
            let scope = format!("{} ({})", tr("Global settings"), tr("Read-only"));
            layout.paint_header(p, tr("Calibration and advanced settings"), &scope);
            // Explicitly unavailable data: no snapshot, no device calibration,
            // and no synthetic Back or writable controls.
            let rows = [
                "Left stick deadzone", "Right stick deadzone", "Trigger threshold",
                "Gyro", "Game rumble", "Gyro sensitivity", "Nintendo face-button layout (global)",
            ].map(|name| (tr(name), tr("Unavailable")));
            layout.paint_rows(p, &rows);
            return;
        }
        if self == Self::OskExtraLabelsDiagnostic {
            // Label-ink probe only, not a product page, input fixture or MAE scene.
            for i in 0..48 {
                let (emoji, r) = (i >= 24, (i % 24) / 8);
                let c = i % 8;
                let (ch, fallback) = if emoji {
                    let (ch, name) = osk_extra_paint::STEAM_EMOJI_KEYS[r][c];
                    (ch, Some(name))
                } else {
                    (osk_extra_paint::STEAM_SYMBOL_KEYS[r][c], None)
                };
                let cell = Rect::from_min_size(
                    screen.min + vec2(16.0 + c as f32 * 72.0, 16.0 + (i / 8) as f32 * 48.0),
                    vec2(64.0, 44.0),
                );
                let mut buf = [0; 4];
                osk_extra_paint::paint_label(
                    p, cell, ch.encode_utf8(&mut buf), fallback, 1.0, Color32::WHITE,
                    FontFamily::Proportional,
                );
            }
            return;
        }
        if self == Self::PowerBackdropDiagnostic {
            let rect = Rect::from_min_max(pos2(100.0, 100.0), pos2(300.0, 200.0));
            p.rect_filled(rect, 0.0, Color32::BLACK);
            p.rect_filled(Rect::from_min_max(pos2(200.0, 100.0), rect.max), 0.0, Color32::WHITE);
            crate::modal_backdrop_paint::paint_power_backdrop(p, rect, 1.0, 1.0, |marker| {
                Some(std::sync::Arc::new(marker))
            });
            p.rect_filled(Rect::from_min_max(pos2(200.0, 140.0), pos2(220.0, 160.0)), 0.0, Color32::MAGENTA);
            return;
        }
        if matches!(self, Self::OskWashDiagnosticTop | Self::OskWashDiagnosticBottom) {
            // Synthetic panel placement input for the material regression,
            // not the production keyboard layout or a SteamOS parity page.
            let h = screen.height() * 0.25;
            let y = if self == Self::OskWashDiagnosticTop { screen.top() } else { screen.bottom() - h };
            let panel = Rect::from_center_size(
                pos2(screen.center().x, y + h / 2.0), vec2(screen.width() * 0.8, h),
            );
            osk_wash_paint::paint_osk_wash(p, screen, panel, canvas.chrome_scale, false, |_, _, _, _| {});
            return;
        }
        if self == Self::ControllerLayoutShellDiagnostic {
            // Only a synthetic probe, never a measured product capture.
            if canvas.footer_css.is_none() {
                paint_controller_layout_shell_diagnostic(p, screen, canvas.chrome_scale, language);
            }
            return;
        }
        if self == Self::GearManageDiagnostic {
            paint_gear_manage_diagnostic(p, screen);
            return;
        }
        if self == Self::SettingsInternetPeer {
            if let Some(peer) = canvas.internet_peer { peer.paint(p, screen, language); }
            return; // narrow scrolled rows and selected category only
        }
        if self == Self::SettingsDisplayColorEntry {
            if let Some(entry) = canvas.display_color_entry {
                entry.paint(p, screen, language);
            }
            return; // narrow ROI only, not complete Display or /colorsettings
        }
        if self == Self::GameMenuRowDiagnostic {
            paint_game_menu_row_diagnostic(p, screen, canvas);
            return;
        }
        if let Some(projection) = presentation.tb15_projection {
            projection.paint(p, screen, canvas, language, textures);
            return;
        }
        let FixturePresentation {
            home_focus, home_captured_slots, home_news_banner, home_glow,
            library_capture, library_focus_art, detail, detail_has_blur, detail_activity, ..
        } = presentation;
        let scale = canvas.chrome_scale;
        let bottom_height = canvas
            .footer_css
            .unwrap_or_else(|| footer_height(screen, scale));
        if self == Self::HomeFooterWash {
            // Preserve the original non-Odin smoke test and the one-argument CLI.
            let footer = Rect::from_min_max(pos2(0.0, screen.bottom() - 40.0), screen.max);
            paint_home_footer_wash(&p.with_clip_rect(footer), footer);
            return;
        }
        let page = match self {
            Self::LibraryChrome => PageChrome::Library,
            Self::DetailChrome => PageChrome::Detail,
            Self::SettingsChrome => PageChrome::Settings,
            _ => PageChrome::Home,
        };
        let home = page == PageChrome::Home;
        let measured_home = self == Self::HomeRecentsTextured
            && canvas.footer_css.is_some()
            && home_captured_slots.is_some();
        let measured_main_menu = self == Self::HomeMainMenu
            && canvas.footer_css.is_some()
            && home_captured_slots.is_some();
        let opaque = page == PageChrome::Settings;
        let chrome = Some(page);
        let top = header_height(screen, scale);
        let page_body = Rect::from_min_max(
            pos2(screen.left(), screen.top() + top),
            pos2(screen.right(), screen.bottom() - bottom_height),
        );

        if matches!(
            self,
            Self::HomeRecents
                | Self::HomeRecentsTail
                | Self::HomeRecentsCjk
                | Self::HomeRecentsTextured
                | Self::HomeMainMenu
        ) {
            if let (Self::HomeRecentsTextured | Self::HomeMainMenu, Some(focused)) = (self, home_focus) {
                paint_bound_home(p, screen, canvas, textures, focused,
                    home_captured_slots.as_ref(), home_glow);
                if measured_home || measured_main_menu {
                    paint_captured_home_labels(p, screen, canvas, language);
                    if let Some(index) = home_news_banner.filter(|&i| textures.get(i).is_some()) {
                        // Real lower news art extends below the footer. The
                        // later backdrop pass samples this composited layer.
                        let news = snapshot_rect(screen, canvas, [38.0, 732.5, 1277.5, 418.0]);
                        let [w, h] = textures[index].size();
                        let footer = Rect::from_min_max(page_body.left_bottom(), screen.max);
                        let material = home_scene_paint::footer_material_painter(
                            &p.with_clip_rect(page_body), Some(footer), news);
                        home_scene_paint::paint_news_art(
                            &material, news, crate::fixture::id(index),
                            vec2(w as f32, h as f32),
                        );
                    }
                }
            } else {
                // Unbound smoke scenes may show their diagnostic portraits,
                // never a foreign Detail Hero or invented Home wallpaper.
                paint_recents_fixture(p, page_body, scale, self, language, textures);
            }
        }

        match self {
            Self::LibraryChrome if home_focus.is_some() => {
                paint_bound_library(p, screen, canvas, textures, language, library_capture, library_focus_art);
            }
            Self::LibraryChrome if textures.len() > crate::fixture::LOGO_INDEX => {
                real_body::paint_library(p, page_body, top, scale, textures);
            }
            Self::DetailChrome => match detail {
                Some(state) => paint_bound_detail(
                    p, screen, canvas, scale, language, textures, state, detail_has_blur, detail_activity,
                ),
                None => real_body::paint_detail(p, page_body, top, scale, textures),
            },
            Self::SettingsChrome => {
                if let Some(settings) = settings {
                    settings.paint(p, page_body, language);
                }
            }
            Self::HomeMainMenu => real_body::paint_main_menu(p, screen, page_body, scale, textures.len() > 1),
            _ => {}
        }

        if self != Self::HomeFooter {
            let avatar = textures.get(crate::fixture::AVATAR_INDEX);
            let rich_status = self == Self::HomeStatus;
            let search_focused = self == Self::HomeSearch;
            let measured_settings = self == Self::SettingsChrome && settings.is_some();
            let mut state = TopBarState {
                bg_opacity: if rich_status || search_focused || self == Self::HomeLowerTabs {
                    1.0
                } else {
                    0.4
                },
                opaque,
                page_title: opaque.then_some(tr_for_language(language, "Settings")),
                search_focused,
                home_edge_search: home,
                search_placeholder: tr_for_language(language, "Search games"),
                download_summary: rich_status.then_some(HeaderDownload::Task { phase: CapsulePhase::Network, progress: Some((0.42, "42%")) }),
                download_focused: false,
                unread_notifications: if rich_status { 9 } else { 1 },
                bell_focused: rich_status,
                recording: if rich_status { HeaderRecording::Recording } else { HeaderRecording::Stopped },
                bluetooth: HeaderBluetooth::Powered,
                wifi_strength: Some(if rich_status { 0 } else { 3 }),
                battery_percent: Some(if rich_status { 23 } else { 82 }),
                battery_charging: rich_status,
                clock_text: "10:09",
                avatar_initials: "A",
                presence: if rich_status {
                    UserPresence::InGame
                } else {
                    UserPresence::Online
                },
                avatar_focused: false,
                skip_avatar_fill: avatar.is_some(),
            };
            let top_appearance: ChromeAppearance = if self == Self::HomeMainMenu {
                ChromeAppearance::ordinary_launcher_main_menu()
            } else {
                chrome.into()
            };
            let mut layout = compute_top_bar_layout(
                screen,
                scale,
                state.download_summary.is_some(),
                state.recording.is_visible(),
                state.bluetooth.is_visible(),
                state.battery_percent.is_some(),
                top_appearance,
            );
            // The desktop adjusts the same pure search geometry before painting.
            layout.search_rect = home_search_area(layout.bar_rect, layout.search_rect, home);
            // The generic smoke status values are not evidence of real network,
            // radio, account, battery or clock state in the measured Settings
            // capture. Keep the precomputed chrome cells but withhold their ink.
            if self == Self::LibraryChrome && library_capture.is_some() && canvas.footer_css.is_some() {
                // The captured library's black wash is painted before the
                // rail/status ink. Do not apply a second header fill.
                state.bg_opacity = 0.0;
            }
            if self == Self::DetailChrome
                && canvas.detail_uncovered_header
                && detail == Some(BoundDetail::InstalledActivity)
            {
                // Scroll zero, body Play focus: the real Hero veil underneath
                // already supplies the recorded contrast. Feed that state to
                // the shared top-bar painter rather than drawing another wash.
                state.bg_opacity = 0.0;
            }
            if measured_settings {
                // PagedSettings retains its two full-height materials under
                // the transparent global search/status header. The measured
                // header has a search glyph, not a duplicate page title.
                let policy = settings_paint::SettingsTopBarPolicy::for_surface(true, false, false);
                if policy.transparent_backdrop {
                    let bar = layout.bar_rect;
                    let (rail, pane) = settings_paint::columns(bar, settings_paint::rail_width(bar.width(), 1.0));
                    settings_paint::paint_columns(&p.with_clip_rect(bar), rail, pane);
                    state.opaque = false;
                    state.bg_opacity = 0.0;
                }
                state.page_title = None;
                withhold_unverified_settings_status(&mut state, &mut layout);
            }
            if measured_home {
                // The captured Home is at scroll zero: continuous artwork
                // attenuation through the 40pt chrome, not a 40pt black strip.
                let s = snapshot_scale(canvas);
                layout.bar_rect = snapshot_rect(screen, canvas, [0.0, 0.0, 1353.5, 40.0]);
                let marks = home_top_marks(layout.bar_rect, s, layout.bar_rect.right());
                // Only stable control inputs are bound; device, notification
                // and account presence values remain unknown in this snapshot.
                withhold_unverified_settings_status(&mut state, &mut layout);
                state.bg_opacity = 0.0;
                layout.search_rect = Rect::NOTHING;
                layout.bell_rect = Rect::NOTHING;
                layout.avatar_rect = Rect::NOTHING;
                let header = p.with_clip_rect(layout.bar_rect);
                paint_top_bar_with_home_marks(&header, &layout, &state, chrome,
                    marks.map(|marks| (marks, false)));
                if let Some(avatar) = avatar {
                    image_cover(&header, snapshot_rect(screen, canvas, [1301.5, 4.0, 32.0, 32.0]),
                        crate::fixture::AVATAR_INDEX, avatar.size());
                }
            } else if self == Self::HomeMainMenu {
                paint_top_bar_with_home_marks(
                    &p.with_clip_rect(layout.bar_rect),
                    &layout,
                    &state,
                    top_appearance,
                    None,
                );
            } else {
                paint_top_bar_chrome(
                    &p.with_clip_rect(layout.bar_rect),
                    &layout,
                    &state,
                    scale,
                    chrome,
                );
            }
            if let Some(avatar) = avatar.filter(|_| !measured_home && layout.avatar_rect.is_positive()) {
                let p = p.with_clip_rect(layout.bar_rect);
                image_cover(
                    &p,
                    layout.avatar_rect,
                    crate::fixture::AVATAR_INDEX,
                    avatar.size(),
                );
                if !measured_settings {
                    paint_avatar_presence_border(&p, layout.avatar_rect, state.presence, scale, true);
                }
            }
        }
        if self != Self::HomeHeader && !canvas.separate_detail_footer {
            let bar = Rect::from_min_max(
                pos2(screen.left(), screen.bottom() - bottom_height),
                screen.max,
            );
            let p = p.with_clip_rect(bar);
            let reference = canvas.footer_css.is_some();
            let legend = match self {
                Self::HomeRecentsTextured if measured_home => Some(Legend::DeckHome),
                Self::HomeMainMenu if reference => Some(Legend::DeckHome),
                Self::HomeRecentsTextured | Self::HomeFooter => Some(Legend::Controller),
                Self::LibraryChrome => Some(Legend::KeyboardLibrary),
                Self::DetailChrome | Self::SettingsChrome => Some(Legend::KeyboardNavigation),
                _ => None,
            };
            // Library/Detail/Settings gold layouts were captured after keyboard input;
            // Home was controller-driven. Do not infer the input from output pixels.
            if let Some(legend) = legend.filter(|_| reference) {
                if self == Self::LibraryChrome && library_capture.is_some() {
                    library_backplate_paint::paint_library_footer_glass(&p, bar, true);
                } else {
                    if self == Self::SettingsChrome && settings.is_some() {
                        let (rail, pane) = settings_paint::columns(
                            page_body,
                            settings_paint::rail_width(page_body.width(), 1.0),
                        );
                        settings_paint::paint_footer_backdrop(&p, screen, rail, pane);
                    }
                    paint_footer_chrome_for_home(
                        &p,
                        bar,
                        &[],
                        legend.family(),
                        scale,
                        opaque,
                        home,
                        chrome,
                    );
                }
                capture_footer::paint(&p, bar, legend, language, canvas.dpr);
                return;
            }
            // Production locale keys, painted without binding input.
            use SteamGlyph::*;
            let hints: &[(SteamGlyph, &str, bool)] = match (page, self) {
                (PageChrome::Home, Self::HomeLowerTabs) => &[
                    (Steam, "Menu", true),
                    (Lb, "", false),
                    (Rb, "Switch tabs|home", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back to top", false),
                ],
                (PageChrome::Home, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Options", false),
                    (FaceConfirm, "Select", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Library, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Sort", false),
                    (FaceX, "Filters", false),
                    (FaceY, "Search", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Detail, _) => &[
                    (Steam, "Menu", true),
                    (Menu, "Options", false),
                    (FaceConfirm, "Select", false),
                    (FaceBack, "Back", false),
                    (QuickAccess, "Quick Access", false),
                ],
                (PageChrome::Settings, _) => {
                    &[(FaceConfirm, "Select", false), (FaceBack, "Back", false)]
                }
                // No headless Community scene is currently admitted.
                (PageChrome::Community, _) => &[],
            };
            let prompts = hints
                .iter()
                .enumerate()
                .map(|(hint_index, &(glyph, label, align_left))| FooterPrompt {
                    glyph,
                    label: tr_for_language(language, label),
                    align_left,
                    flashed: false,
                    hint_index,
                })
                .collect::<Vec<_>>();
            // Return values describe hit geometry only; no input is registered.
            paint_footer_chrome_for_home(
                &p,
                bar,
                &prompts,
                GlyphFamily::Xbox,
                scale,
                opaque,
                home,
                chrome,
            );
        }
    }
}

// Synthetic rectangles and states only, not a captured Gear route or parity scene.
fn paint_game_menu_row_diagnostic(p: &Painter, screen: Rect, canvas: CaptureCanvas) {
    use game_menu_row_paint::{GearRowTone, paint_gear_context_chevron, paint_gear_row_face};
    let x = screen.center().x - canvas.logical(240.0);
    let y = screen.top() + canvas.logical(300.0);
    let row = |i: f32| {
        Rect::from_min_size(
            pos2(x, y + canvas.logical(96.0 * i)),
            vec2(canvas.logical(480.0), canvas.logical(80.0)),
        )
    };
    let clip = Rect::from_min_max(screen.min, pos2(x + canvas.logical(432.0), screen.bottom()));
    paint_gear_row_face(&p.with_clip_rect(clip), row(0.0), GearRowTone::Normal, true, 0.0);
    paint_gear_row_face(p, row(1.0), GearRowTone::Destructive, true, 0.0);
    paint_gear_row_face(p, row(2.0), GearRowTone::Primary, false, 0.0);
    paint_gear_row_face(p, row(3.0), GearRowTone::ReadOnly, false, 0.0);
    paint_gear_context_chevron(p, row(3.0), canvas.logical(1.0));
}

#[cfg(test)]
#[test]
fn shared_gear_row_diagnostic_draws_states_and_respects_clip_without_entering_batch() {
    let scene = Scene::GameMenuRowDiagnostic;
    assert_eq!(Scene::from_name(scene.name()), Some(scene));
    assert!(!Scene::ALL.contains(&scene));
    let gate = crate::RenderOnly::from_flag(Some(std::ffi::OsStr::new("1"))).unwrap();
    assert!(gate.validate_fixture_request(Some(scene), None).is_err());
    let frame = gate.capture(scene).unwrap();
    let pixel = |x: usize, y: usize| &frame.rgba[(y * 1920 + x) * 4..][..4];
    let clear = [14, 20, 27, 255];
    assert_eq!(pixel(730, 310), SpPalette::FOCUS_BG.to_array());
    assert_eq!(pixel(1170, 310), clear);
    assert_eq!(pixel(730, 405), SpPalette::DESTRUCTIVE_RED.to_array());
    assert_eq!(pixel(730, 500), [63, 140, 49, 255]);
    assert_eq!(pixel(730, 600), clear);
    assert!((1181..1194).any(|x| (623..634).any(|y| pixel(x, y) != clear)));
}

/// Only measured Settings uses this redaction. The synthetic smoke and other
/// scenes retain their historical fixture states. Unknown Wi-Fi must have no
/// signal/zero/slash glyph: the native painter otherwise draws muted arcs for
/// None, which can be mistaken for a real zero-strength reading.
fn withhold_unverified_settings_status(state: &mut TopBarState<'_>, layout: &mut TopBarLayout) {
    state.unread_notifications = 0; // suppress the fabricated badge
    state.bluetooth = HeaderBluetooth::Hidden; // do not emit an unverified active glyph
    state.wifi_strength = None;
    layout.wifi_rect = Rect::NOTHING; // retain other cell bounds, suppress signal ink
    state.battery_percent = None;
    state.battery_charging = false;
    state.clock_text = "";
    state.avatar_initials = "";
    state.skip_avatar_fill = true; // manifest-bound avatar art, if any, is separate
}

#[cfg(test)]
#[test]
fn measured_settings_status_redaction_suppresses_signal_without_reflow() {
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1536.0, 864.0));
    let mut state = TopBarState {
        bg_opacity: 1.0,
        opaque: true,
        page_title: Some("Settings"),
        search_focused: false,
        home_edge_search: false,
        search_placeholder: "",
        download_summary: None,
        download_focused: false,
        unread_notifications: 1,
        bell_focused: false,
        recording: HeaderRecording::Stopped,
        bluetooth: HeaderBluetooth::Powered,
        wifi_strength: Some(3),
        battery_percent: Some(82),
        battery_charging: false,
        clock_text: "10:09",
        avatar_initials: "A",
        presence: UserPresence::Online,
        avatar_focused: false,
        skip_avatar_fill: false,
    };
    let mut layout = compute_top_bar_layout(
        screen, 1.0, false, false, true, true, Some(PageChrome::Settings),
    );
    assert!(layout.wifi_rect.is_positive());
    let mut expected = layout;
    expected.wifi_rect = Rect::NOTHING;
    withhold_unverified_settings_status(&mut state, &mut layout);
    assert_eq!(layout, expected);
    assert_eq!(state.wifi_strength, None);
    assert!(!layout.wifi_rect.is_positive());
    assert_eq!(state.bluetooth, HeaderBluetooth::Hidden);
    assert_eq!(state.battery_percent, None);
    assert!(state.clock_text.is_empty() && state.avatar_initials.is_empty());
    assert_eq!(state.unread_notifications, 0);
    assert!(state.skip_avatar_fill);
}

use crate::footer_wash::paint_home_footer_wash;
use crate::home_footer_software::enqueue_software_footer as paint_home_footer_backdrop;
use crate::home_scene_paint;

pub(crate) fn fixture_fonts(cjk: bool, external: Option<&FixtureFonts>) -> FontDefinitions {
    const REGULAR: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Regular.ttf");
    const MEDIUM: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Medium.ttf");
    const SEMIBOLD: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-SemiBold.ttf");
    const BOLD: &[u8] = include_bytes!("../../../crates/ui/assets/fonts/Inter-Bold.ttf");
    const ICONS: &[u8] = include_bytes!("../../../crates/ui/assets/Phosphor.ttf");
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        ("fixture-regular", REGULAR),
        ("medium", MEDIUM),
        ("semibold", SEMIBOLD),
        ("bold", BOLD),
        ("fixture-icons", ICONS),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(bytes).into());
    }
    if cjk || external.is_some() {
        const CJK: &[u8] = include_bytes!(
            "../../../apps/desktop/src/bigpicture/steam_ui/sort_font_w52/DroidSansFallback-W52.ttf"
        );
        let data = external
            .map(|fonts| fonts.regular.clone())
            .unwrap_or_else(|| FontData::from_static(CJK).into());
        fonts.font_data.insert("fixture-cjk".into(), data);
        fonts.families.insert(
            FontFamily::Name("fixture-cjk".into()),
            vec!["fixture-cjk".into()],
        );
    }
    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "fixture-regular".into());
    proportional.push("fixture-icons".into());
    if cjk || external.is_some() {
        proportional.push("fixture-cjk".into());
    }
    let fallback = proportional.clone();
    // The standalone egui build need not have its default mono font bundled.
    // Keep a checked-in numeric fallback for battery and status readouts.
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push("fixture-regular".into());
    let cjk_bold = external.and_then(|fonts| fonts.bold.clone());
    let has_cjk_bold = cjk_bold.is_some();
    if let Some(data) = cjk_bold {
        fonts.font_data.insert("fixture-cjk-bold".into(), data);
    }
    for name in ["medium", "semibold", "bold"] {
        let mut family = vec![name.to_owned()];
        // Noto CJK has no 600 face in this fixture. Like native Linux,
        // use its real 700 face for both requested emphasis weights.
        if matches!(name, "semibold" | "bold") && has_cjk_bold {
            family.push("fixture-cjk-bold".into());
        }
        family.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    fonts
}

// Shared controller painter tests install the standalone crate's actual
// bundled weights and CJK fallback; the desktop hook uses its real UI fonts.
#[cfg(test)]
pub(crate) fn install_controller_test_fonts(ctx: &egui::Context) {
    ctx.set_fonts(fixture_fonts(true, None));
}

#[cfg(test)]
fn install_chrome_footer_test_fonts(ctx: &egui::Context) {
    ctx.set_fonts(fixture_fonts(false, None));
}

// The shared Home text regression uses the desktop font-install entry point.
// In this independent crate install its real bundled weights and CJK fixture.
#[cfg(test)]
mod ui {
    pub(super) mod theme {
        pub(crate) fn install_fonts(ctx: &egui::Context) {
            ctx.set_fonts(super::super::fixture_fonts(true, None));
        }
    }
}

#[cfg(test)]
use self::install_chrome_footer_test_fonts as install_main_menu_test_fonts;

include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_paint.rs");
// Mirror model::{AppId, SteamId} used by the production Home include.
// Keep the paint-only harness independent of the application/model crates.
type AppId = u32;
type SteamId = u64;
// This include retains the shared paint/geometry regressions. The two tests
// that exercise the native art loader and focus/scroller are owned by home.rs.
include!("../../../apps/desktop/src/bigpicture/steam_ui/home_recents_paint.rs");
// Keep the shared shadow/background/keyline at scene scope for existing callers.
use primitives::rect_is_finite;
include!("../../../apps/desktop/src/bigpicture/steam_ui/capsule_fallback_paint.rs");

// Validate the real localized labels as well as the synthetic Han smoke titles.
pub(crate) const LOCALIZED_KEYS: &[&str] = &[
    "Menu",
    "Options",
    "Select",
    "Quick Access",
    "Back",
    "Back to top",
    "Switch tabs|home",
    "Sort",
    "Filters",
    "Search",
    "Settings",
    "Search games",
    "Recent Games|home",
    "View more in your Library",
    "Play",
    "Your stuff",
    "Community",
    "Game Info",
    "Great On Deck",
    "All Games",
    "Installed",
    "Favorites",
    "Collections",
    "Non-Steam",
    "Soundtracks",
    capture_footer::BACK_KEY,
    capture_footer::FILTER_KEY,
    capture_footer::SORT_KEY,
];

pub(crate) const CJK_TITLES: [&str; 6] = [
    "\u{597d}\u{53cb}",
    "\u{6b63}\u{5728}\u{73a9}",
    "\u{4f60}\u{4eec}\u{597d}",
    "\u{6211}\u{5728}\u{73a9}",
    "\u{540c}\u{597d}",
    "\u{597d}\u{65f6}",
];

fn paint_recents_fixture(
    p: &Painter,
    body: Rect,
    s: f32,
    scene: Scene,
    language: Lang,
    textures: &[crate::FixtureTexture],
) {
    const TITLES: [&str; 6] = [
        "Fixture One",
        "Fixture Two",
        "Fixture Three",
        "Fixture Four",
        "Fixture Five",
        "Fixture Six",
    ];
    let textured = matches!(scene, Scene::HomeRecentsTextured | Scene::HomeMainMenu);
    let real_art = textured && textures.len() > 1;
    let localized = scene == Scene::HomeRecentsCjk || real_art;
    let titles = if localized { CJK_TITLES } else { TITLES };
    let initial = compute_home_carousel_layout(body, body.top(), titles.len(), 0.0, s);
    let scroll = if scene == Scene::HomeRecentsTail {
        (initial.content_width - initial.strip_rect.width()).max(0.0)
    } else {
        0.0
    };
    let layout = compute_home_carousel_layout(body, body.top(), titles.len(), scroll, s);
    let p = p.with_clip_rect(body);
    if !real_art {
        paint::line(
            &p,
            layout.header_rect.left_center(),
            Align2::LEFT_CENTER,
            tr_for_language(language, "Recent Games|home"),
            w::font_bold(20.0 * s),
            SpPalette::HIGH_EMPHASIS,
            layout.header_rect.width(),
        );
    }
    if let Some(separator) = layout.featured_separator {
        paint_vertical_featured_separator(&p, separator);
    }
    for card in layout.cards {
        let shown = card.rect;
        if !shown.intersects(body) {
            continue;
        }
        if card.is_go_to_library {
            paint_home_library_tail(
                &p,
                shown,
                false,
                s,
                tr_for_language(language, "View more in your Library"),
            );
        } else {
            let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
            paint_capsule_resting_shadow(&p, shown, cr, s);
            paint_unloaded_capsule_background(&p, shown, cr);
            // Fixture paths drive User texture IDs, never the desktop's live URL loader.
            // One explicit synthetic texture is retained for the smoke test.
            // Otherwise only same-slot portrait art is available; a wide card
            // without a bound Header must not crop a Hero or a portrait.
            let art = if textures.len() == 1 {
                Some(0)
            } else if card.is_featured_wide {
                None
            } else {
                Some(card.index)
            };
            if let Some((index, texture)) = art.filter(|_| textured)
                .and_then(|i| textures.get(i).map(|texture| (i, texture)))
            {
                image_cover(&p, shown, index, texture.size());
            } else {
                paint_home_capsule_placeholder(&p, shown, titles[card.index], s);
            }
            p.rect_stroke(
                shown,
                cr,
                capsule_default_keyline((1.0 * s).max(1.0)),
                StrokeKind::Inside,
            );
        }
    }
}

// Bound reference geometry is already CSS points, independent of raster DPR.
// Keep the legacy bound-art synthetic tests' original pixel projection.
pub(crate) fn snapshot_scale(canvas: CaptureCanvas) -> f32 {
    if canvas.footer_css.is_some() {
        1.0
    } else {
        crate::CaptureViewport::ODIN_1080P.dpr() / canvas.dpr
    }
}

fn snapshot_rect(screen: Rect, canvas: CaptureCanvas, [x, y, w, h]: [f32; 4]) -> Rect {
    let s = snapshot_scale(canvas);
    Rect::from_min_size(screen.min + vec2(x * s, y * s), vec2(w * s, h * s))
}

// BasicUI's rest state uses brightness(0.9); focused art is unfiltered.
// Multiply RGB without changing texture coverage. This is a captured CSS
// state, not a per-game correction or a change to production themes.
fn bound_capsule_tint(focused: bool) -> Color32 {
    if focused {
        Color32::WHITE
    } else {
        Color32::from_gray((0.9_f32 * 255.0).round() as u8)
    }
}

fn paint_bound_home(
    p: &Painter,
    screen: Rect,
    canvas: CaptureCanvas,
    textures: &[crate::FixtureTexture],
    focused: usize,
    captured_slots: Option<&[Option<usize>; CAPTURED_HOME_COUNT]>,
    home_glow: Option<usize>,
) {
    use crate::fixture::{COVER_COUNT, HOME_FOCUS_HEADER_INDEX, HOME_HERO_INDEX};

    let measured = captured_slots.is_some() && canvas.footer_css.is_some();
    let s = snapshot_scale(canvas);
    let stage = home_hero_paint::home_hero_bounds(screen, s);
    let hero = if measured {
        snapshot_rect(screen, canvas, [-32.0, -32.0, 1446.5, 760.0])
    } else {
        stage
    };
    // All focus indices use the same verified Hero material. Only the exact
    // measured capture has an independently observed overscan box.
    if let Some(texture) = textures.get(HOME_HERO_INDEX) {
        let [w, h] = texture.size();
        let sized = egui::load::SizedTexture::new(
            crate::fixture::id(HOME_HERO_INDEX), vec2(w as f32, h as f32));
        if let Some(mesh) = home_hero_paint::focused_hero_mesh(sized, hero, stage, screen) {
            p.add(mesh);
        }
    }
    if measured {
        if let Some(index) = home_glow.filter(|&i| textures.get(i).is_some()) {
            // M03: derived from the standard Header through the 10×30
            // element and its saturate/brightness/blur CSS filter. The
            // expanded destination is only glow; actual capsule dimensions
            // and its cover UV never change.
            let card = snapshot_rect(screen, canvas, [26.5, 406.0, 480.5, 224.5]);
            p.with_clip_rect(stage).add(
                crate::home_scene_paint::header_glow_shape(crate::fixture::id(index), card.min, s),
            );
        }
    }

    // Captured positions are valid only for the matching AppID order and focus.
    // An unstaged slot never paints pixels and never shifts a neighboring card.
    const CAPTURED_X: [f32; CAPTURED_HOME_COUNT] =
        [26.5, 511.5, 668.0, 824.5, 981.0, 1137.0, 1293.5];
    let mut packed_x = 26.5;
    let paint_card = |index: usize, x: f32| {
        let texture = &textures[index];
        let selected = index == focused;
        let (rect, slot) = if selected {
            (
                snapshot_rect(screen, canvas, [x, 406.0, 480.5, 224.5]),
                HOME_FOCUS_HEADER_INDEX,
            )
        } else {
            (
                snapshot_rect(screen, canvas, [x, 408.5, 146.0, 219.5]),
                index,
            )
        };
        let rect = if measured {
            crate::home_scene_paint::snap_measured_card_origin(rect, canvas.dpr)
        } else {
            rect
        };
        paint_capsule_resting_shadow(p, rect, CornerRadius::ZERO, snapshot_scale(canvas));
        image_cover_tinted(
            p,
            rect,
            slot,
            if selected {
                textures[slot].size()
            } else {
                texture.size()
            },
            bound_capsule_tint(selected),
        );
        if selected && !measured {
            p.rect_stroke(
                rect,
                0,
                Stroke::new(2.0, Color32::WHITE),
                StrokeKind::Outside,
            );
        }
    };
    if let Some(slots) = captured_slots {
        for (x, index) in CAPTURED_X.into_iter().zip(slots.iter().copied()) {
            if let Some(index) = index {
                paint_card(index, x);
            }
        }
    } else {
        for index in 0..COVER_COUNT {
            paint_card(index, packed_x);
            packed_x += if index == focused { 485.0 } else { 156.5 };
        }
    }
}

fn paint_captured_home_labels(p: &Painter, screen: Rect, canvas: CaptureCanvas, language: Lang) {
    // Exact captured AppID/order is already required for home_captured_slots.
    // Do not import real play duration, friends counts, or account names.
    let s = snapshot_scale(canvas);
    let title = snapshot_rect(screen, canvas, [29.5, 636.5, 477.5, 20.5]);
    paint::line(p, title.left_center(), Align2::LEFT_CENTER, "VVVVVV",
        w::font_bold(15.0 * s), SpPalette::HIGH_EMPHASIS, title.width());
    let items = match language {
        Lang::SimplifiedChinese => [(558.5, "\u{65b0}\u{60c5}\u{62a5}\u{901f}\u{9012}"), (665.0, "\u{597d}\u{53cb}"), (770.0, "\u{63a8}\u{8350}")],
        _ => [(558.5, "What's New"), (665.0, "Friends"), (770.0, "Recommended")],
    };
    for (x, label) in items {
        let cell = snapshot_rect(screen, canvas, [x, 682.0, 96.0, 26.0]);
        paint::line(p, cell.left_center(), Align2::LEFT_CENTER, label,
            w::font_semibold(12.5 * s), SpPalette::FIELD_LABEL, cell.width());
    }
}

const BOUND_LIBRARY_TABS: [&str; 7] = [
    "Great On Deck",
    "All Games",
    "Installed",
    "Favorites",
    "Collections",
    "Non-Steam",
    "Soundtracks",
];


fn paint_bound_library(
    p: &Painter,
    screen: Rect,
    canvas: CaptureCanvas,
    textures: &[crate::FixtureTexture],
    language: Lang,
    captured: Option<crate::library_capture::LibraryCapture>,
    focus_art: Option<crate::library_capture::FocusArt>,
) {
    use crate::fixture::{LIBRARY_COUNT, LIBRARY_FIRST_INDEX};
    use library_backplate_paint as gallery;
    const COLUMNS: [f32; 6] = [46.0, 264.0, 482.0, 699.5, 917.5, 1135.5];
    let measured_grid = (captured.is_some() && canvas.footer_css.is_some()).then(||
        library_material_paint::installed_recent_metrics(library_material_paint::INSTALLED_RECENT_CONTENT_WIDTH)
    ).flatten();
    let unit = snapshot_scale(canvas);
    gallery::paint_recent_backplate(p, screen, unit, captured.is_some() && canvas.footer_css.is_some());
    if let Some(state) = captured {
        if let Some(art) = focus_art {
            let resting = gallery::captured_card_rect(screen.min, unit, 0, false);
            gallery::paint_focus_glow(p, resting, unit, crate::fixture::id(art.glow));
        }
        crate::library_capture::paint_rail(p, screen, canvas, language, state);
    } else {
        // Generic artwork-only bindings retain their legacy rail.
        let tabs = BOUND_LIBRARY_TABS.map(|key| tab_band_paint::SpTabItem {
            id: egui::Id::NULL,
            label: tr_for_language(language, key),
            count: None,
            unread_dot: false,
        });
        let rail = snapshot_rect(screen, canvas, [38.0, 49.5, 1277.5, 38.0]);
        tab_band_paint::paint_tab_bar_in_viewport(
            &p.with_clip_rect(rail),
            rail,
            rail,
            &tabs,
            2,
            GlyphFamily::Keyboard,
            unit,
            None,
            tab_band_paint::SpTabStyle::Library,
            false,
            [SteamGlyph::KeyCap("Q"), SteamGlyph::KeyCap("E")],
            |_, _, _| Default::default(),
        );
    }
    for index in 0..LIBRARY_COUNT {
        let slot = if index == 0 {
            focus_art.map_or(LIBRARY_FIRST_INDEX, |art| art.capsule)
        } else {
            LIBRARY_FIRST_INDEX + index
        };
        let rect = if index == 0 {
            snapshot_rect(screen, canvas, [41.5, 141.5, 181.0, 271.5])
        } else if let Some(g) = &measured_grid {
            snapshot_rect(screen, canvas, [
                g.edge + (index % 6) as f32 * (g.width + g.gap),
                148.5 + (index / 6) as f32 * (g.height + g.row_gap), g.width, g.height,
            ])
        } else {
            snapshot_rect(
                screen,
                canvas,
                [
                    COLUMNS[index % 6],
                    148.5 + 300.0 * (index / 6) as f32,
                    172.0,
                    258.0,
                ],
            )
        };
        if index != 0 {
            // Reuse live resting-capsule elevation rather than fitting a
            // new per-image shadow or color to the reference.
            paint_capsule_resting_shadow(p, rect, CornerRadius::ZERO, unit);
        }
        let focused = index == 0;
        // The measured Installed/Recent grid now has the same continuous CSS
        // geometry as live. Use the live equal-local-raster resting material
        // rather than the generic artwork-only capture helper on these cells.
        let painted_resting = if !focused && measured_grid.is_some() {
            let [w, h] = textures[slot].size();
            let cover = egui::load::SizedTexture::new(crate::fixture::id(slot), vec2(w as f32, h as f32));
            library_material_paint::paint_resting_portrait(p, rect, cover, canvas.dpr)
        } else { false };
        if !painted_resting {
            gallery::paint_recent_card_art(p, rect, crate::fixture::id(slot), textures[slot].size(), focused);
        }
        if focused && captured.is_none() {
            p.rect_stroke(rect, 0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Outside);
        }
        let date = captured.and_then(|state| state.date_label(index, language));
        gallery::paint_recent_card_decorations(p, rect, unit, gallery::RecentCardDecor {
            focused,
            rim: (focused && captured.is_some())
                .then(|| crate::ui_motion::SteamFocusRingAnim::at_elapsed(1.0, false)),
            badges: captured.map(|state| state.badges(index, focused)).unwrap_or_default(),
            date: date.as_deref(), reserve_date_strip: true,
        });
    }
}

#[cfg(test)]
mod bound_library_strip_tests {
    use super::*;
    use library_backplate_paint::bound_library_date_rect;

    #[test]
    fn installed_recent_strip_geometry_matches_focus_and_dpr() {
        let regular = Rect::from_min_size(pos2(264.0, 148.5), vec2(172.0, 258.0));
        let focused = Rect::from_min_size(pos2(41.5, 141.5), vec2(181.0, 271.5));
        assert_eq!(
            bound_library_date_rect(regular, false, 1.0),
            Rect::from_min_size(pos2(264.0, 406.5), vec2(172.0, 24.0)),
        );
        assert_eq!(
            bound_library_date_rect(focused, true, 1.0),
            Rect::from_min_size(pos2(41.5, 417.5), vec2(181.0, 25.5)),
        );
        let scaled = bound_library_date_rect(focused, true, 1.42);
        assert!((scaled.height() - 25.5 * 1.42).abs() < 0.001);
        assert!((scaled.top() - focused.bottom() - 4.5 * 1.42).abs() < 0.001);
    }

    #[test]
    fn bound_installed_draws_twelve_surfaces_without_date_text_or_counts() {
        use crate::fixture::{LIBRARY_COUNT, LIBRARY_FIRST_INDEX};

        let ctx = egui::Context::default();
        ctx.set_fonts(fixture_fonts(true, None));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0 / 1.42, 1080.0 / 1.42));
        let textures: Vec<_> = (0..LIBRARY_FIRST_INDEX + LIBRARY_COUNT)
            .map(|_| crate::FixtureTexture::synthetic())
            .collect();
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            paint_bound_library(
                ui.painter(),
                screen,
                CaptureCanvas::new(true),
                &textures,
                Lang::SimplifiedChinese,
                None,
                None,
            );
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let surfaces = out.shapes.iter().filter(|shape| {
            matches!(&shape.shape, egui::Shape::Rect(r)
                if r.fill == SpPalette::SURFACE_TRANSLUCENT_15 && r.rect.top() > 400.0)
        }).count();
        assert_eq!(surfaces, LIBRARY_COUNT);
        let text: Vec<_> = out.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.as_str()),
            _ => None,
        }).collect();
        for key in BOUND_LIBRARY_TABS {
            let label = tr_for_language(Lang::SimplifiedChinese, key).to_uppercase();
            assert!(text.contains(&label.as_str()), "{key}: {text:?}");
        }
        assert!(text.iter().all(|s| !s.chars().any(|c| c.is_ascii_digit())), "{text:?}");
    }
}

fn paint_bound_detail(
    p: &Painter,
    screen: Rect,
    canvas: CaptureCanvas,
    scale: f32,
    language: Lang,
    textures: &[crate::FixtureTexture],
    state: BoundDetail,
    detail_has_blur: bool,
    detail_activity: Option<crate::fixture::DetailActivityCapture>,
) {
    use crate::fixture::{DETAIL_HERO_BLUR_INDEX, HERO_INDEX, LOGO_INDEX};
    let hero = snapshot_rect(screen, canvas, [0.0, 0.0, 1353.5, 350.5]);
    // The captured Detail canvas uses the shared glass colors and a centered
    // elliptical base, then adds the BasicUI body surface below the hero.
    // A missing separate same-game hero_blur retains the normal glass base.
    // Neither the sharp hero nor a golden screenshot is a substitute.
    detail_body_paint::paint_detail_canvas(p, screen);
    let blur = (detail_has_blur && textures.get(DETAIL_HERO_BLUR_INDEX).is_some())
        .then(|| crate::fixture::id(DETAIL_HERO_BLUR_INDEX));
    let [w, h] = textures[HERO_INDEX].size();
    let sharp = egui::load::SizedTexture {
        id: crate::fixture::id(HERO_INDEX), size: vec2(w as f32, h as f32),
    };
    let reflection = detail_body_paint::paint_detail_hero_art(p, hero, screen, sharp, blur);
    detail_body_paint::paint_detail_reflected_body(p, hero, screen, reflection);
    if canvas.footer_css.is_some() {
        let fade = snapshot_rect(screen, canvas, [0.0, 0.0, 1353.5, SpMetrics::DETAIL_TOP_GRADIENT_HEIGHT])
            .intersect(hero);
        detail_body_paint::paint_detail_hero_veil(&p.with_clip_rect(hero.intersect(screen)), hero, fade, false);
    }
    let logo = snapshot_rect(screen, canvas, [26.0, 89.5, 436.0, 245.5]);
    let [w, h] = textures[LOGO_INDEX].size();
    detail_body_paint::paint_detail_logo(
        p, logo, Align2::CENTER_CENTER, crate::fixture::id(LOGO_INDEX), vec2(w as f32, h as f32),
    );

    if state == BoundDetail::InstalledActivity {
        paint_bound_installed_activity(p, screen, canvas, scale, language, textures, detail_activity.as_ref());
    }
}

fn paint_bound_installed_activity(
    p: &Painter,
    screen: Rect,
    canvas: CaptureCanvas,
    scale: f32,
    language: Lang,
    textures: &[crate::FixtureTexture],
    capture: Option<&crate::fixture::DetailActivityCapture>,
) {
    // dsh44 Detail CSS bounds. The staged data does not verify account
    // metadata, posts, avatars or the compatibility badge.
    let play = snapshot_rect(screen, canvas, [38.0, 366.5, 210.0, 48.0]);
    detail_body_paint::paint_detail_installed_play_face(
        p, play, tr_for_language(language, "Play"), scale, true, false,
    );
    for (icon, x) in [(icons::CONTROLLER, 1209.5), (icons::GEAR, 1267.5)] {
        let rect = snapshot_rect(screen, canvas, [x, 366.5, 48.0, 48.0]);
        detail_body_paint::paint_detail_icon_face(
            p, rect, screen, icon, SpPalette::HIGH_EMPHASIS, scale, false, false, true,
        );
    }
    let labels = [
        if language == Lang::SimplifiedChinese {
            "\u{6d3b}\u{52a8}" // The installed native rail uses this Steam translation.
        } else {
            tr_for_language(language, "Activity")
        },
        tr_for_language(language, "Your stuff"),
        tr_for_language(language, "Community"),
        tr_for_language(language, "Game Info"),
    ];
    let tabs = labels.map(|label| tab_band_paint::SpTabItem {
        id: egui::Id::NULL,
        label,
        count: None,
        unread_dot: false,
    });
    // The production strip retains its 44-point extent; the 34-point stock
    // face is centered within it, beginning at 498.5 CSS px.
    let strip = snapshot_rect(screen, canvas, [38.0, 493.5, 1277.5, 44.0]);
    tab_band_paint::paint_detail_tab_strip(
        p, strip, screen, &tabs, 0, GlyphFamily::Keyboard,
        tab_band_paint::DetailTabStyle { scale, high_contrast: false, native_rail: true },
        None, |_, _, _| Default::default(),
    );
    // Thin data adapter only: absent independently approved source remains
    // absent. Do not infer rows, name/status, generic avatar or panel from art.
    let friends: Vec<_> = capture.into_iter().flat_map(|c| c.friends.iter().flatten())
        .map(|row| detail_body_paint::DetailFriendCard {
            name: row.name(), in_game_now: row.in_game_now, avatar: row.avatar_index,
        }).collect();
    detail_body_paint::paint_detail_activity_friends(
        p, detail_body_paint::detail_activity_body_area(strip, scale), screen, &friends,
        detail_body_paint::DetailFriendSectionText {
            friends: tr_for_language(language, "Friends"),
            playing_now: tr_for_language(language, "Playing now"),
            in_game: tr_for_language(language, "In-Game"),
        },
        scale, |index, _| {
            let [w, h] = textures.get(*index)?.size();
            Some(egui::load::SizedTexture { id: crate::fixture::id(*index), size: vec2(w as f32, h as f32) })
        },
    );
}

fn image_cover(p: &Painter, shown: Rect, index: usize, size: [usize; 2]) {
    image_cover_tinted(p, shown, index, size, Color32::WHITE);
}

fn image_cover_tinted(p: &Painter, shown: Rect, index: usize, [w, h]: [usize; 2], tint: Color32) {
    let source = w as f32 / h as f32;
    let dest = shown.width() / shown.height();
    let extent = vec2((dest / source).min(1.0), (source / dest).min(1.0));
    let uv = Rect::from_center_size(pos2(0.5, 0.5), extent);
    p.image(crate::fixture::id(index), shown, uv, tint);
}

mod primitives {
    use egui::{Color32, CornerRadius, Painter, Rect, pos2};
    pub(super) use super::paint_missing_home_capsule_title;
    use super::paint_capsule_resting_shadow;
    include!("../../../apps/desktop/src/bigpicture/steam_ui/chrome_geometry.rs");
    pub(crate) mod library_projection_paint {
        include!("../../../apps/desktop/src/bigpicture/steam_ui/library_projection_paint.rs");
    }
}
pub(crate) use primitives::library_projection_paint;

mod glyphs {
    use super::{
        paint::GlyphFamily,
        primitives::{corner_radius, rect_is_finite, sanitize_scale},
        w,
    };
    use crate::steam_skin::{SpMetrics, SpPalette, SpTypography};
    use egui::text::{LayoutJob, TextFormat};
    use egui::{
        Align2, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke,
        StrokeKind, pos2, vec2,
    };
    use std::sync::Arc;
    include!("../../../apps/desktop/src/bigpicture/steam_ui/glyph_paint.rs");
}

// Render-only counterparts of the small desktop painter facade. Font IDs refer
// only to fixture_fonts; the bounded line layout has no desktop QA recorder.
mod paint {
    use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, text::LayoutJob};

    pub const MIN_HIT_TARGET_PX: f32 = 44.0;

    pub fn text_width(p: &Painter, text: &str, font: FontId) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        p.layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum GlyphFamily {
        Xbox,
        Nintendo,
        PlayStation,
        SteamDeck,
        Keyboard,
    }

    pub fn line(
        p: &Painter,
        pos: Pos2,
        align: Align2,
        text: &str,
        font: FontId,
        color: Color32,
        max_width: f32,
    ) -> Rect {
        let galley = layout_line(p, text, font, color, max_width);
        line_galley(p, pos, align, text, galley, color)
    }

    pub(super) fn layout_line(
        p: &Painter,
        text: &str,
        font: FontId,
        color: Color32,
        max_width: f32,
    ) -> std::sync::Arc<egui::Galley> {
        let mut job = LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    }

    // Match desktop paint::wrapped_galley: wrap at word boundaries when possible,
    // retain the row budget and ellipsis, and measure without emitting a shape.
    pub(super) fn wrapped_galley(
        p: &Painter,
        text: &str,
        font: FontId,
        color: Color32,
        max_width: f32,
        rows: usize,
    ) -> std::sync::Arc<egui::Galley> {
        let mut job = LayoutJob::simple(text.to_string(), font, color, max_width.max(1.0));
        job.wrap.max_rows = rows;
        job.wrap.overflow_character = Some('…');
        p.layout_job(job)
    }

    pub fn line_galley(
        p: &Painter,
        pos: Pos2,
        align: Align2,
        _text: &str,
        galley: std::sync::Arc<egui::Galley>,
        color: Color32,
    ) -> Rect {
        let rect = align.anchor_size(pos, galley.size());
        let origin = rect.min - galley.rect.min.to_vec2();
        p.galley(origin, galley, color);
        rect
    }
}

mod w {
    use egui::{Color32, FontFamily, FontId, Mesh, Painter, Rect};

    pub fn font(size: f32) -> FontId {
        FontId::proportional(size)
    }
    pub fn font_medium(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("medium".into()))
    }
    pub fn font_semibold(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("semibold".into()))
    }
    pub fn font_bold(size: f32) -> FontId {
        FontId::new(size, FontFamily::Name("bold".into()))
    }

    // Same premultiplied channel interpolation as ui::widgets::mix.
    pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        Color32::from_rgba_premultiplied(
            l(a.r(), b.r()),
            l(a.g(), b.g()),
            l(a.b(), b.b()),
            l(a.a(), b.a()),
        )
    }

    pub fn gradient(p: &Painter, rect: Rect, a: Color32, b: Color32, horizontal: bool) {
        let mut mesh = Mesh::default();
        let (c0, c1, c2, c3) = if horizontal {
            (a, b, b, a)
        } else {
            (a, a, b, b)
        };
        mesh.colored_vertex(rect.left_top(), c0);
        mesh.colored_vertex(rect.right_top(), c1);
        mesh.colored_vertex(rect.right_bottom(), c2);
        mesh.colored_vertex(rect.left_bottom(), c3);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        p.add(mesh);
    }
}

// All shared brushes and Settings use the desktop glyph catalog, not a second mapping.
#[allow(dead_code)]
#[path = "../../../crates/ui/src/icons.rs"]
mod icons;

#[cfg(test)]
mod controller_bridge_tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn diagnostic_is_explicit_and_renders_the_live_shell_and_card() {
        let scene = Scene::from_name("controller-layout-shell-diagnostic").unwrap();
        assert_eq!(scene, Scene::ControllerLayoutShellDiagnostic);
        assert!(!Scene::ALL.contains(&scene));
        let frame = crate::RenderOnly::from_flag(Some(OsStr::new("1"))).unwrap().capture(scene).unwrap();
        let px = |x, y| {
            let i = (y * crate::WIDTH + x) * 4;
            &frame.rgba[i..i+4]
        };
        assert_eq!(px(8, 8), &[0x0a, 0x0e, 0x13, 255]);
        assert_eq!(px(8, crate::HEIGHT - 8), &SpPalette::GREYNEUTRAL_2.to_array());
        assert_eq!(px(crate::WIDTH / 2, 145), &SpPalette::GREYNEUTRAL_5.to_array());
    }

    #[test]
    fn w46_headless_layout_uses_content_heading_without_inventing_device_or_action() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        ctx.set_fonts(fixture_fonts(false, None));
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(view), ..Default::default()
        }, |ui| {
            paint_controller_layout_shell_diagnostic(ui.painter(), view, 1.0, Lang::English);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let labels: Vec<_> = out.shapes.iter().filter_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect();
        assert!(labels.contains(&"Current Button Layout"));
        assert!(labels.contains(&"Current Layout"));
        assert!(labels.contains(&"Unavailable"));
        assert!(!labels.contains(&icons::CARET_RIGHT));
    }

    #[test]
    fn controller_toolbar_keeps_desktop_and_compact_geometry() {
        let bounds = |w| Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 720.0));
        let wide = controller_overview_paint::overview_layout(bounds(1280.0), 32.0, 1.0);
        assert_eq!(wide.current.width(), 800.0);
        // The official overview places View Layout, Edit Layout, then the gear.
        assert_eq!(wide.inspect.center().y, wide.edit.center().y);
        assert_eq!(wide.edit.center().y, wide.settings.center().y);
        assert_eq!(wide.edit.left() - wide.inspect.right(), 10.0);
        assert_eq!(wide.settings.left() - wide.edit.right(), 10.0);
        let compact_view = bounds(240.0);
        let compact = controller_overview_paint::overview_layout(compact_view, 32.0, 1.0);
        assert!(compact.inspect.bottom() < compact.edit.top());
        assert!(compact.edit.bottom() < compact.settings.top());
        for rect in [compact.current, compact.inspect, compact.edit, compact.settings] {
            assert!(compact_view.contains_rect(rect));
        }
    }
}
fn paint_gear_manage_diagnostic(p: &Painter, screen: Rect) {
    use gear_manage_paint::{ParentRow, SideMetrics, paint_parent, paint_private_scope, side_panels};
    let metrics = SideMetrics { width: 280.0, row_h: 48.0, margin: 16.0, center_bias: 3.0 };
    let centered = Rect::from_center_size(screen.center(), vec2(metrics.width, 244.0));
    if let Some((parent, child)) = side_panels(screen, centered, metrics, 96.0, 146.0) {
        // Exercise material and clipping only. There is no game, account,
        // child input target, or production fixture bound to this scene.
        paint_parent(p, screen, parent, metrics.row_h, 2.0, 1.0, [
            ParentRow { label: "Favorites", manage: false, submenu: false, gap_after: false },
            ParentRow { label: "Collections", manage: false, submenu: true, gap_after: false },
            ParentRow { label: "Manage", manage: true, submenu: true, gap_after: true },
            ParentRow { label: "Properties", manage: false, submenu: false, gap_after: true },
            ParentRow { label: "Cancel", manage: false, submenu: false, gap_after: false },
        ]);
        let row = Rect::from_min_size(child.min + vec2(0.0, metrics.row_h), vec2(child.width(), metrics.row_h));
        paint_private_scope(&p.with_clip_rect(child), row, 1.0, "Local only", w::font(12.0), false, SpPalette::GREYNEUTRAL_12);
    }
}

#[cfg(test)]
#[test]
fn qam_panel_diagnostic_shares_production_painter_without_entering_batch() {
    let scene = Scene::QamPanelDiagnostic;
    assert_eq!(Scene::from_name("qam-panel-diagnostic"), Some(scene));
    assert!(!Scene::ALL.contains(&scene));
    let gate = crate::RenderOnly::from_flag(Some(std::ffi::OsStr::new("1"))).unwrap();
    assert!(gate.validate_fixture_request(Some(scene), None).is_err());
    let frame = gate.capture(scene).unwrap();
    assert_eq!(frame.rgba.len(), crate::WIDTH * crate::HEIGHT * 4);
    let px = |x: usize, y: usize| &frame.rgba[(y * crate::WIDTH + x) * 4..][..4];
    assert_eq!(px(crate::WIDTH - 20, crate::HEIGHT / 2), &qam_panel_paint::QamPalette::PANEL_BG.to_array());
}

#[cfg(test)]
#[test]
fn gear_manage_diagnostic_shares_passive_breadcrumb_and_rejects_scoring() {
    let s = Scene::GearManageDiagnostic;
    assert_eq!(Scene::from_name("gear-manage-diagnostic"), Some(s));
    assert!(!Scene::ALL.contains(&s));
    let gate = crate::RenderOnly::from_flag(Some(std::ffi::OsStr::new("1"))).unwrap();
    assert!(gate.validate_fixture_request(Some(s), None).is_err());
    let frame = gate.capture(s).unwrap();
    let px = |x: usize, y: usize| {
        let i = (y * crate::WIDTH + x) * 4;
        &frame.rgba[i..i + 4]
    };
    assert_eq!(px(900, 440), &SpPalette::GREYNEUTRAL_6.to_array());
    assert_eq!(px(900, 536), &SpPalette::GREYNEUTRAL_7.to_array());
    assert_eq!(px(900, 563), &Color32::BLACK.to_array());
    assert_eq!(px(679, 536), px(670, 536));
    assert!((550..569).any(|y| (1160..1226).any(|x| px(x, y) != px(1250, y))));
}


#[cfg(test)]
mod m50f_controller_painter_interaction_tests {
    use super::*;
    use controller_overview_paint as shared;
    use egui::{Id, Sense};

    #[test]
    fn localized_binding_and_gear_paint_own_distinct_focus_targets_on_bank_switch() {
        let ctx = egui::Context::default();
        install_controller_test_fonts(&ctx);
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 1280.0));
        let short = ["上一页", "下一页", "主菜单", "取消"];
        let long = [
            "长按左背键切换至下一组操作并保留当前游戏的显示设置",
            "长按右背键显示上一页操作说明并保持布局预览开启",
            "长按左下背键显示控制器快捷指令及完整按键名称",
            "长按右下背键返回上一组并恢复原来的操作提示",
        ];
        let mut rows = Vec::new();
        for (bank, labels, other) in [(0, short, long[0]), (1, long, short[0]), (0, short, long[0])] {
            let mut observations = Vec::new();
            let mut measured = 0.0;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), focused: true, ..Default::default()
            }, |ui| {
                let painter = ui.painter();
                let scale = 1.5;
                // Force the narrow localized layout to exceed the minimum row height.
                let binding_width = 140.0;
                let font = w::font(16.0 * scale);
                let h = labels.iter().map(|label| {
                    shared::controller_label_galley(painter, label, font.clone(),
                        Color32::WHITE, binding_width - 12.0 * scale, Align2::CENTER_CENTER).size().y
                }).fold(60.0, f32::max) + 12.0 * scale;
                measured = h;
                observations.clear();
                for (slot, label) in labels.iter().enumerate() {
                    let left = 60.0 + (slot % 2) as f32 * 390.0;
                    let top = 100.0 + (slot / 2) as f32 * (h + 20.0);
                    let binding = Rect::from_min_size(pos2(left, top), vec2(binding_width, h));
                    let gear = Rect::from_min_size(pos2(binding.right() + 20.0, top),
                        vec2(60.0, 60.0));
                    let binding_id = Id::new(("m50f-headless-binding", bank, slot));
                    let gear_id = Id::new(("m50f-headless-gear", bank, slot));
                    let binding_response = ui.interact(binding, binding_id, Sense::click());
                    let gear_response = ui.interact(gear, gear_id, Sense::click());
                    // Real egui focus must belong to only one control;
                    // this is the standalone interaction harness, not a mock
                    // of the live controller's publication/witness authority.
                    if slot == 0 {
                        gear_response.request_focus();
                    }
                    let owned = ui.memory(|m| (m.has_focus(binding_id), m.has_focus(gear_id)));
                    shared::paint_controller_label(painter, binding.shrink2(vec2(6.0 * scale, 0.0)),
                        label, font.clone(), Color32::WHITE, Align2::CENTER_CENTER);
                    shared::paint_overview_icon(painter, gear, scale, shared::OverviewIcon::Gear,
                        Color32::WHITE, Color32::BLACK);
                    observations.push((binding_response.interact_rect, gear_response.interact_rect, owned));
                }
            });
            textures.finish(&mut output);
            assert_eq!(observations.len(), 4);
            assert_eq!(observations[0].2, (false, true));
            assert!(observations[1..].iter().all(|o| o.2 == (false, false)));
            assert!(!output.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.text() == other)));
            let targets: Vec<_> = observations.iter().flat_map(|o| [o.0, o.1]).collect();
            for (i, target) in targets.iter().enumerate() {
                assert!(screen.contains_rect(*target));
                assert!(target.width() >= 44.0 && target.height() >= 44.0);
                assert!(targets[i+1..].iter().all(|other| !target.intersects(*other)));
            }
            for (slot, label) in labels.iter().enumerate() {
                let (binding, gear, _) = observations[slot];
                assert!(binding.right() < gear.left());
                assert_eq!(output.shapes.iter().filter(|s| matches!(&s.shape,
                    egui::Shape::Text(t) if t.galley.text() == *label && !t.galley.elided &&
                    binding.expand(0.05).contains_rect(t.galley.rect.translate(t.pos.to_vec2())) &&
                    s.clip_rect.expand(0.05).contains_rect(t.galley.rect.translate(t.pos.to_vec2()))
                )).count(), 1);
                assert_eq!(output.shapes.iter().filter(|s| matches!(&s.shape,
                    egui::Shape::Mesh(m) if m.vertices.len() == 64 && m.indices.len() == 192 &&
                    m.vertices.iter().all(|v| gear.contains(v.pos))
                )).count(), 1);
            }
            rows.push((measured, targets));
        }
        assert!(rows[1].0 > rows[0].0);
        assert_eq!(rows[0], rows[2]);
    }
}
